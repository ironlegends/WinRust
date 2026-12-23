//! While the task manager's "Game" profile is on, background programs that keep a CPU busy get efficiency mode (EcoQoS +
//! idle priority), as Windows' own efficiency mode does; the game in front never does. The profile off, or the program
//! brought to the front, gets its old priority back. topbar runs `auto_loop` on a thread.
use std::{collections::HashMap, os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}, path::PathBuf, thread, time::Duration};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE},
    System::{
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
        Threading::*,
    },
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

const TICK: Duration = Duration::from_secs(5);

/// Never touched: what keeps sound, the screen, voice chat and streaming smooth, and the shell itself.
const KEEP: &[&str] = &[
    "system", "registry", "smss.exe", "csrss.exe", "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe", "dwm.exe",
    "audiodg.exe", "fontdrvhost.exe", "svchost.exe", "msmpeng.exe", "topbar.exe", "reshell.exe", "rs-shell.exe", "task manager.exe",
    "discord.exe", "obs64.exe", "obs32.exe", "streamlabs obs.exe", "teamspeak.exe", "ts3client_win64.exe", "mumble.exe",
];

pub(crate) fn profile_file() -> Option<PathBuf> {
    Some(PathBuf::from(crate::launch::program_data_dir()).join(r"WinRust\profile.txt"))
}

/// The "Game" profile is on (rtaskmgr writes `game` as the first line of profile.txt).
pub fn game_on() -> bool {
    profile_file().and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|t| t.lines().next().map(str::trim) == Some("game"))
}

/// Used over half a core on average during the last tick (CPU time in 100 ns units).
fn hog(cpu_delta: u64) -> bool {
    cpu_delta > TICK.as_nanos() as u64 / 100 / 2
}

fn exempt(name: &str, front: &str) -> bool {
    name == front || KEEP.contains(&name)
}

fn ft(t: FILETIME) -> u64 {
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}

/// (creation time, user + kernel time) of an open process.
unsafe fn times(h: HANDLE) -> Option<(u64, u64)> {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut c, mut e, mut k, mut u) = (z, z, z, z);
    (unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) } != 0).then(|| (ft(c), ft(k) + ft(u)))
}

fn throttle(h: HANDLE, on: bool) {
    let s = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: if on { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 }, StateMask: if on { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 } };
    unsafe { SetProcessInformation(h, ProcessPowerThrottling, (&s as *const PROCESS_POWER_THROTTLING_STATE).cast(), size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32) };
}

fn processes() -> Vec<(u32, String)> {
    let mut v = vec![];
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            return v;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            v.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase()));
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    v
}

fn open(pid: u32) -> Option<OwnedHandle> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION, 0, pid) };
    (!h.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(h) })
}

// Keep the handle we used to throttle: a later open can fail, or the PID can refer to someone else.
fn restore((process, priority): &(OwnedHandle, u32)) {
    let h = process.as_raw_handle();
    throttle(h, false);
    unsafe { SetPriorityClass(h, *priority) };
}

type ProcessId = (u32, u64); // PID and creation time
fn restore_missing<T>(changed: &mut HashMap<ProcessId, T>, seen: &HashMap<ProcessId, u64>, mut restore: impl FnMut(&T)) {
    changed.retain(|id, saved| {
        let keep = seen.contains_key(id);
        if !keep { restore(saved); }
        keep
    });
}

/// Endless loop for topbar. Does nothing (one file check per tick) while the profile is off.
/// shortcut: what was changed lives in memory only, so a topbar restart mid-game leaves those programs slow until they restart; persist it if that bites.
pub fn auto_loop() {
    let mut cpu = HashMap::new();
    let mut changed = HashMap::new();
    loop {
        thread::sleep(TICK);
        if !game_on() {
            cpu.clear();
            restore_missing(&mut changed, &cpu, restore);
            continue;
        }
        let mut fg = 0u32;
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut fg) };
        let me = std::process::id();
        let procs = processes();
        let front = procs.iter().find(|p| p.0 == fg).map(|p| p.1.clone()).unwrap_or_default();
        let mut seen = HashMap::new();
        for (pid, name) in procs {
            if pid <= 4 || pid == me || pid == fg || exempt(&name, &front) {
                continue;
            }
            let Some(process) = open(pid) else { continue }; // protected, or another user's
            let h = process.as_raw_handle();
            if let Some((born, total)) = unsafe { times(h) } {
                let id = (pid, born);
                seen.insert(id, total);
                let was = cpu.get(&id).copied();
                if !changed.contains_key(&id) && was.is_some_and(|w| hog(total.saturating_sub(w))) {
                    let prio = unsafe { GetPriorityClass(h) };
                    if prio != 0 && prio != REALTIME_PRIORITY_CLASS {
                        throttle(h, true);
                        unsafe { SetPriorityClass(h, IDLE_PRIORITY_CLASS) };
                        changed.insert(id, (process, prio));
                    }
                }
            }
        }
        restore_missing(&mut changed, &seen, restore);
        cpu = seen;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule() {
        assert!(hog(30_000_000), "3 s of CPU in a 5 s tick");
        assert!(!hog(20_000_000), "2 s of 5: under half a core");
        assert!(exempt("game.exe", "game.exe") && exempt("audiodg.exe", "game.exe") && exempt("discord.exe", ""));
        assert!(!exempt("chrome.exe", "game.exe"));
        assert!(KEEP.iter().all(|k| k.to_lowercase() == *k), "names are compared in lower case");
    }

    #[test]
    fn restores_only_processes_no_longer_seen() {
        let mut changed = HashMap::from([((30, 5), "still busy"), ((40, 6), "now exempt"), ((50, 7), "old PID")]);
        let seen = HashMap::from([((30, 5), 90), ((50, 8), 20)]);
        let mut restored = vec![];
        restore_missing(&mut changed, &seen, |saved| restored.push(*saved));
        restored.sort_unstable();
        assert_eq!(restored, ["now exempt", "old PID"]);
        assert_eq!(changed, HashMap::from([((30, 5), "still busy")]));
    }

    #[test]
    fn sees_this_process() {
        let me = std::process::id();
        assert!(processes().iter().any(|p| p.0 == me));
        let h = open(me).unwrap();
        let (born, _) = unsafe { times(h.as_raw_handle()) }.unwrap();
        assert!(born > 0);
    }
}
