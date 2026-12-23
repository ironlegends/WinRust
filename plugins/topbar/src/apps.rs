//! topbar: programs, shortcuts, package ids and their icons.
//! (split out of main.rs; shares its items through `super::*`).

use super::*;

const MAX_AUMID_RETRIES: u8 = 3;

thread_local! {
    pub(super) static EXE_CACHE: RefCell<HashMap<usize, (u32, String)>> = RefCell::new(HashMap::new()); // hwnd -> (pid, exe): refresh runs twice a second
    pub(super) static EXE_ICONS: RefCell<HashMap<String, HICON>> = RefCell::new(HashMap::new()); // crisp icons of running apps, by exe
    static AUMID_FAILS: RefCell<HashMap<(String, i32), u8>> = RefCell::new(HashMap::new()); // bounded retries for transient shell:AppsFolder failures, keyed by (aumid, px)
}

pub(super) unsafe fn exe_of(h: HWND) -> String {
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, &mut pid);
    if let Some(e) = EXE_CACHE.with_borrow(|c| c.get(&(h as usize)).filter(|(p, e)| *p == pid && !e.is_empty()).map(|(_, e)| e.clone())) {
        return e;
    }
    let p = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
    if p.is_null() {
        return String::new();
    }
    let (mut b, mut n) = ([0u16; 520], 520u32);
    let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n);
    CloseHandle(p);
    let exe = if ok == 0 { String::new() } else { String::from_utf16_lossy(&b[..n as usize]).to_lowercase() };
    EXE_CACHE.with_borrow_mut(|c| {
        if c.len() > 512 {
            c.clear(); // closed windows never leave on their own
        }
        c.insert(h as usize, (pid, exe.clone()));
    });
    exe
}

/// Full exe path of the process that owns the window, keeping the case the file system reports (for showing/copying to the user).
pub(super) unsafe fn exe_raw(h: HWND) -> String {
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, &mut pid);
    let p = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
    if p.is_null() {
        return String::new();
    }
    let (mut b, mut n) = ([0u16; 520], 520u32);
    let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n);
    CloseHandle(p);
    if ok == 0 { String::new() } else { String::from_utf16_lossy(&b[..n as usize]) }
}

pub(super) unsafe extern "system" fn collect(h: HWND, lp: LPARAM) -> i32 {
    let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
    let mut cloaked = 0u32; // UWP windows that are suspended / on another desktop are visible but cloaked
    DwmGetWindowAttribute(h, 14, &mut cloaked as *mut _ as *mut _, 4);
    let mut cls = [0u16; 32];
    let n = GetClassNameW(h, cls.as_mut_ptr(), 32) as usize;
    let ours = String::from_utf16_lossy(&cls[..n]) == "topbar";
    let skipped = SKIP.with_borrow(|s| s.contains(&h));
    if IsWindowVisible(h) != 0 && winrust_common::window_list::owner_allows(!GetWindow(h, GW_OWNER).is_null(), ex) && cloaked == 0 && !ours && winrust_common::window_list::listed(GetWindowTextLengthW(h) > 0, ex, GetWindowLongW(h, GWL_STYLE) as u32) && app_style(ex) && !skipped {
        (*(lp as *mut Vec<HWND>)).push(h);
    }
    1
}

/// Shared with `winrust_common::desktop` (Win+D) so taskbar, Alt+Tab, and Show Desktop apply one rule.
pub(super) use winrust_common::window_list::app_style;

/// Restore a single hidden app window; when several could be the main one, let the shortcut activate the app.
pub(super) unsafe fn hidden_window_of(exe: &str) -> Option<HWND> {
    if exe.is_empty() { return None; }
    struct Find<'a> { exe: &'a str, found: Option<HWND> }
    unsafe extern "system" fn find(h: HWND, lp: LPARAM) -> i32 {
        let f = &mut *(lp as *mut Find<'_>);
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        let caption_menu = WS_CAPTION | WS_SYSMENU;
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(h, 14, &mut cloaked as *mut _ as *mut _, 4);
        let skipped = SKIP.with_borrow(|s| s.contains(&h));
        if IsWindowVisible(h) == 0
            && winrust_common::window_list::owner_allows(!GetWindow(h, GW_OWNER).is_null(), ex)
            && cloaked == 0
            && !skipped
            && app_style(ex)
            // A title alone would also select a toolkit's hidden tray-message window.
            && winrust_common::window_list::listed(style & caption_menu == caption_menu && GetWindowTextLengthW(h) > 0, ex, style)
            && exe_of(h) == f.exe
        {
            let mut client: RECT = zeroed();
            if (IsIconic(h) != 0 || (GetClientRect(h, &mut client) != 0 && client.right > 0 && client.bottom > 0))
                && f.found.replace(h).is_some()
            {
                return 0;
            }
        }
        1
    }
    let mut f = Find { exe, found: None };
    if EnumWindows(Some(find), &mut f as *mut _ as LPARAM) == 0 { None } else { f.found }
}

/// "%windir%\explorer.exe" -> "C:\Windows\explorer.exe" (unknown variables stay as they are).
/// A Run-box command ("cmd", "%appdata%", "control") as a real path the shell can draw an icon for: environment
/// variables expanded, a bare name looked up on PATH like Win+R does. Anything else comes back as it was.
pub(super) unsafe fn resolve_cmd(s: &str) -> String {
    use windows_sys::Win32::Storage::FileSystem::SearchPathW;
    let e = expand_env(s);
    if e.contains(['\\', '/', ':']) {
        return e;
    }
    let mut b = [0u16; 520];
    let n = SearchPathW(null(), wide(&e).as_ptr(), wide(".exe").as_ptr(), b.len() as u32, b.as_mut_ptr(), null_mut()) as usize;
    if n > 0 && n < b.len() { String::from_utf16_lossy(&b[..n]) } else { e }
}

pub(super) fn expand_env(s: &str) -> String {
    let parts: Vec<&str> = s.split('%').collect();
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
        match std::env::var(p) {
            // odd pieces sit between two '%': a variable name
            Ok(v) if i % 2 == 1 && i + 1 < parts.len() => out.push_str(&v),
            _ if i % 2 == 1 && i + 1 < parts.len() => out.push_str(&format!("%{p}%")),
            _ if i % 2 == 1 => out.push_str(&format!("%{p}")), // a lone '%' with nothing to close it
            _ => out.push_str(p),
        }
    }
    out
}

/// Target exe of a shortcut, as written in the link, "" if it has none (e.g. Store apps).
pub(super) unsafe fn lnk_path(lnk: &[u16]) -> String {
    read_link(lnk, None, None)
}

/// Start needs both fields. Load the shortcut once and share the result across its list passes.
pub(super) unsafe fn read_link(lnk: &[u16], has_args: Option<&mut bool>, factory: Option<&windows::Win32::System::Com::IClassFactory>) -> String {
    (|| -> Option<String> {
        let sl: IShellLinkW = match factory {
            Some(f) => f.CreateInstance(None),
            None => CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER),
        }.ok()?;
        sl.cast::<IPersistFile>().ok()?.Load(PCWSTR(lnk.as_ptr()), STGM(0)).ok()?;
        if let Some(args) = has_args {
            let mut buf = [0u16; 2048];
            *args = sl.GetArguments(&mut buf).is_ok() && buf[0] != 0;
        }
        let mut b = [0u16; 520];
        sl.GetPath(&mut b, null_mut(), 0).ok()?;
        let path = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0)?]);
        if !path.is_empty() {
            return Some(path);
        }
        // shell links without a file target (the File Explorer pin) usually take their icon from the app's exe:
        // "%windir%\explorer.exe,0" -> match the app's windows by that exe
        let mut idx = 0;
        sl.GetIconLocation(&mut b, &mut idx).ok()?;
        let icon = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0)?]);
        let icon = expand_env(&icon);
        icon.ends_with(".exe").then_some(icon)
    })()
    .unwrap_or_default()
}

/// Target exe of a shortcut (lower-case), "" if it has none (e.g. Store apps).
pub(super) unsafe fn lnk_target(lnk: &[u16]) -> String {
    lnk_path(lnk).to_lowercase()
}

/// Like `lnk_icon`, but takes an explicit pixel size (safe from background threads) and only resolves `lnk_target`
/// via COM if `item_icon` returns null.
pub(super) unsafe fn lnk_icon_at(lnk: &[u16], px: i32) -> HICON {
    let raw = wstr_of(lnk);
    let resolved = resolve_cmd(&raw);
    let ic = item_icon(&resolved, px);
    if !ic.is_null() {
        return ic;
    }
    if resolved != raw {
        let ic = item_icon(&raw, px);
        if !ic.is_null() {
            return ic;
        }
    }
    let target = lnk_target(lnk);
    let mut icon: HICON = null_mut();
    if !target.is_empty() {
        let ic = item_icon(&target, px);
        if !ic.is_null() {
            return ic;
        }
        ExtractIconExW(wide(&target).as_ptr(), 0, &mut icon, null_mut(), 1);
    }
    if icon.is_null() {
        let mut sfi: SHFILEINFOW = zeroed();
        SHGetFileInfoW(lnk.as_ptr(), 0, &mut sfi, size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON);
        icon = sfi.hIcon;
    }
    icon
}

/// The target's own icon: SHGetFileInfo on the .lnk adds the shortcut arrow, so that is only the fallback.
pub(super) unsafe fn lnk_icon(lnk: &[u16], target: &str) -> HICON {
    let ic = msix_exe_icon(target);
    if !ic.is_null() {
        return ic;
    }
    let ic = item_icon(&resolve_cmd(&wstr_of(lnk)), icon_px());
    if !ic.is_null() {
        return ic;
    }
    let mut icon: HICON = null_mut();
    if !target.is_empty() {
        let ic = item_icon(target, icon_px());
        if !ic.is_null() {
            return ic;
        }
        ExtractIconExW(wide(target).as_ptr(), 0, &mut icon, null_mut(), 1);
    }
    if icon.is_null() {
        let mut sfi: SHFILEINFOW = zeroed();
        SHGetFileInfoW(lnk.as_ptr(), 0, &mut sfi, size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON);
        icon = sfi.hIcon;
    }
    icon
}

/// Icon of a Store (MSIX) app's exe, from its app id: the exe itself (WhatsApp.Root.exe) may embed none and the shell then
/// gives a blank one. Null if `exe` is not inside a package folder or no app id matches.
pub(super) unsafe fn msix_exe_icon(exe: &str) -> HICON {
    let Some((family, _)) = msix_family(exe) else { return null_mut() };
    let prefix = format!("{family}!");
    let Some(id) = fly::apps_folder().into_iter().map(|a| a.1).find(|id| id.to_lowercase().starts_with(&prefix)) else { return null_mut() };
    item_icon(&format!(r"shell:AppsFolder\{id}"), icon_px())
}

/// Size app icons are drawn at. Icons are loaded at exactly this size:
/// a 32 px icon stretched by DrawIconEx comes out jagged.
pub(super) fn icon_px() -> i32 {
    if mac_dock() {
        return mac::icon_load_px();
    }
    // Auto follows the bar size the way Explorer's does: 16 / 24 / 32 px (#490). The general "Icons" percentage
    // scales the bar's other symbols, not these.
    sc(app_icon::logical(i18n::style::bar_size(), i18n::style::icon_size(), opt(Opt::AppIconPx)))
}

/// The largest icon a labeled button ("never combine") draws: 20 px unless the user chose an app icon size.
pub(super) fn labeled_icon_cap() -> i32 {
    if opt(Opt::AppIconPx) == 0 { sc(if crate::win7() { 18 } else { 20 }) } else { icon_px() }
}

/// Whether `path` targets the shell AppsFolder namespace (`shell:AppsFolder\...`).
fn is_apps_folder(path: &str) -> bool {
    path.get(..17).is_some_and(|p| p.eq_ignore_ascii_case(r"shell:appsfolder\"))
}

/// Icon of a file, shortcut (its target's icon, no arrow) or shell item ("shell:AppsFolder\<app id>") rendered by the
/// shell at exactly `px` pixels, the way Explorer gets its icons. Null if the shell has none.
pub(super) unsafe fn item_icon(path: &str, px: i32) -> HICON {
    use windows::Win32::{
        Foundation::SIZE,
        UI::Shell::{IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT},
    };
    if px <= 0 {
        return null_mut();
    }
    let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide(path).as_ptr()), None) else { return null_mut() };
    let Ok(f) = item.cast::<IShellItemImageFactory>() else { return null_mut() };
    let size = SIZE { cx: px, cy: px };
    let img = f.GetImage(size, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).or_else(|e| {
        if is_apps_folder(path) { f.GetImage(size, SIIGBF_RESIZETOFIT) } else { Err(e) }
    });
    let Ok(bmp) = img else { return null_mut() };
    let color = bmp.0 as HBITMAP;
    let mut bm: BITMAP = zeroed();
    let (mw, mh) = if GetObjectW(color as _, size_of::<BITMAP>() as i32, &mut bm as *mut _ as *mut _) != 0 && bm.bmWidth > 0 && bm.bmHeight > 0 {
        (bm.bmWidth, bm.bmHeight)
    } else {
        (px, px)
    };
    // An all-transparent/empty bitmap paired with an all-zero mask renders as a solid black square in
    // GDI+ (`mac::bitmap_of`); return null so callers fall back to the target or system icon (#1033).
    if let Some(byte_len) = (mw as usize).checked_mul(mh as usize).and_then(|n| n.checked_mul(4)) {
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: mw, biHeight: -mh, biPlanes: 1, biBitCount: 32, biCompression: 0, ..zeroed() };
        let mut argb = vec![0u8; byte_len];
        let dc = GetDC(null_mut());
        let got = if !dc.is_null() {
            let n = GetDIBits(dc, color, 0, mh as u32, argb.as_mut_ptr() as *mut _, &mut bi, DIB_RGB_COLORS);
            ReleaseDC(null_mut(), dc);
            n
        } else {
            0
        };
        if got > 0 && argb.iter().all(|&b| b == 0) {
            DeleteObject(color);
            return null_mut();
        }
    }
    let Some(len) = (mw as usize).div_ceil(16).checked_mul(2).and_then(|s| s.checked_mul(mh as usize)) else {
        DeleteObject(color);
        return null_mut();
    };
    let zeros = vec![0u8; len];
    let mask = CreateBitmap(mw, mh, 1, 1, zeros.as_ptr() as *const _); // match the actual colour bitmap dimensions
    if mask.is_null() {
        DeleteObject(color);
        return null_mut();
    }
    let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
    let ic = CreateIconIndirect(&ii);
    DeleteObject(mask);
    DeleteObject(color);
    ic
}

/// Recreate cached app icons after the size changes so they remain crisp.
pub(super) unsafe fn reload_icons() {
    // Shell icon resolution can pump COM messages. Keep the old icons alive until all calls have returned.
    let keys: Vec<_> = PINS.with_borrow(|pins| pins.iter().map(|p| (p.lnk.clone(), p.target.clone())).collect());
    let loaded: Vec<_> = keys.into_iter().map(|(lnk, target)| {
        let icon = lnk_icon(&lnk, &target);
        (lnk, target, icon)
    }).collect();
    mac::forget_icons();
    icon_contrast::clear_cache();
    PINS.with_borrow_mut(|pins| {
        for (lnk, target, icon) in loaded {
            if icon.is_null() { continue; }
            if let Some(pin) = pins.iter_mut().find(|p| p.lnk == lnk && p.target == target) {
                if !pin.icon.is_null() { DestroyIcon(pin.icon); }
                pin.icon = icon;
            } else {
                DestroyIcon(icon);
            }
        }
    });
    EXE_ICONS.with_borrow_mut(|icons| {
        for icon in icons.values() {
            if !icon.is_null() { DestroyIcon(*icon); }
        }
        icons.clear();
    });
    AUMID_FAILS.with_borrow_mut(|m| m.clear());
    META.with_borrow_mut(|m| m.clear());
    fly::clear_icons();
    second::clear_icons();
    refresh_buttons();
}

/// Icon of a running window for its bar button: its exe's icon at the exact size (cached), else what the window reports.
/// Whether "End process" may sweep same-image instances and descendant processes for a root process.
/// Shell (`GetShellWindow()`), File Explorer, and Rust Explorer launch unrelated user apps, so only
/// the window's own process should be ended for them.
fn may_sweep_descendants(image: &str, is_shell: bool) -> bool {
    !is_shell && !image.ends_with(r"\explorer.exe") && !image.ends_with(r"\rust-explorer.exe")
}

/// Every process of the app these windows belong to, the windows' own first. "End process" ended only the process
/// that owns the window, and much of an app is often elsewhere: a Store app's window belongs to ApplicationFrameHost
/// (ending that left the app running and took the frames of every other Store app), a browser or an Electron app
/// keeps helpers and a tray process going, and some start again from a helper that was left.
/// So: the app behind a Store frame instead of the frame host; everything those processes started; and every other
/// process of the same program file in this session. Programs that belong to Windows get no same-image sweep, and
/// the shell (`GetShellWindow()` / `explorer.exe`) and `rust-explorer.exe` get neither same-image nor descendant sweeps.
///
/// Returns per-root descendant-sweep flags (length = number of window-owning roots) and the process list.
unsafe fn app_processes(wins: &[HWND]) -> (Vec<bool>, Vec<u32>) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    }
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetProcessTimes};
    // when a process began (0: not to be asked)
    let born = |pid: u32| -> u64 {
        let p = OpenProcess(0x1000, 0, pid);
        if p.is_null() {
            return 0;
        }
        let mut t: [FILETIME; 4] = zeroed();
        let ok = GetProcessTimes(p, &mut t[0], &mut t[1], &mut t[2], &mut t[3]);
        CloseHandle(p);
        if ok == 0 { 0 } else { (t[0].dwHighDateTime as u64) << 32 | t[0].dwLowDateTime as u64 }
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let image = |pid: u32| -> String {
        let p = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if p.is_null() {
            return String::new();
        }
        let (mut b, mut n) = ([0u16; 520], 520u32);
        let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n);
        CloseHandle(p);
        if ok == 0 { String::new() } else { String::from_utf16_lossy(&b[..n as usize]).to_lowercase() }
    };
    let mut roots: Vec<u32> = vec![];
    for &w in wins {
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, &mut pid);
        if image(pid).ends_with(r"\applicationframehost.exe") {
            // the app is the process of the CoreWindow inside the frame
            let core = FindWindowExW(w, null_mut(), wide("Windows.UI.Core.CoreWindow").as_ptr(), null());
            let mut app = 0u32;
            if !core.is_null() {
                GetWindowThreadProcessId(core, &mut app);
            }
            if app == 0 || app == pid {
                continue; // an empty frame: nothing of the app to end, and the host is not ours to end
            }
            pid = app;
        }
        if pid != 0 && pid != GetCurrentProcessId() && !roots.contains(&pid) {
            roots.push(pid);
        }
    }
    // every process: (id, parent id)
    let mut all: Vec<(u32, u32)> = vec![];
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    let mut e: PROCESSENTRY32W = zeroed();
    e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut ok = Process32FirstW(snap, &mut e) != 0;
    while ok {
        all.push((e.th32ProcessID, e.th32ParentProcessID));
        ok = Process32NextW(snap, &mut e) != 0;
    }
    CloseHandle(snap);
    let mut shell_pid = 0u32;
    let shell_hwnd = GetShellWindow();
    if !shell_hwnd.is_null() {
        GetWindowThreadProcessId(shell_hwnd, &mut shell_pid);
    }
    let root_images: Vec<String> = roots.iter().map(|&p| image(p)).collect();
    let root_sweep: Vec<bool> = roots
        .iter()
        .zip(&root_images)
        .map(|(&p, img)| may_sweep_descendants(img, shell_pid != 0 && p == shell_pid))
        .collect();
    let mut out = roots.clone();
    // Only sweep same-image and descendant processes for roots allowed to sweep (never the shell or file managers).
    const HOSTS: [&str; 16] = ["python.exe", "pythonw.exe", "java.exe", "javaw.exe", "node.exe", "electron.exe", "dotnet.exe", "powershell.exe", "pwsh.exe", "cmd.exe", "conhost.exe", "wscript.exe", "cscript.exe", "mshta.exe", "rundll32.exe", "msiexec.exe"];
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()).to_lowercase() + r"\";
    let files: Vec<String> = root_images
        .iter()
        .zip(&root_sweep)
        .filter(|(f, allow)| **allow && !f.is_empty() && !f.starts_with(&windir) && !HOSTS.iter().any(|h| f.ends_with(&format!(r"\{h}"))))
        .map(|(f, _)| f.clone())
        .collect();
    let mut sweep_queue: Vec<u32> = roots
        .iter()
        .zip(&root_sweep)
        .filter(|(_, allow)| **allow)
        .map(|(&p, _)| p)
        .collect();
    let (mut mine, mut theirs) = (0u32, 0u32);
    ProcessIdToSessionId(GetCurrentProcessId(), &mut mine);
    if !files.is_empty() {
        for &(pid, _) in &all {
            if pid > 4 && pid != GetCurrentProcessId() && !out.contains(&pid) && ProcessIdToSessionId(pid, &mut theirs) != 0 && theirs == mine && files.contains(&image(pid)) {
                out.push(pid);
                sweep_queue.push(pid);
            }
        }
    }
    // what sweepable processes started, and what those started. A parent id may be the number of a process long gone that one of
    // ours now has: a child is one that began after its parent. Never this bar.
    let mut i = 0;
    while i < sweep_queue.len() {
        let parent = sweep_queue[i];
        let since = born(parent);
        for &(pid, pp) in &all {
            if pp == parent && pid > 4 && pid != GetCurrentProcessId() && !out.contains(&pid) && since != 0 && born(pid) >= since {
                out.push(pid);
                sweep_queue.push(pid);
            }
        }
        i += 1;
    }
    (root_sweep, out)
}

unsafe fn confirm_end(n: usize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW};
    let text = tf!("Завершить все процессы приложения и всё, что они запустили ({})? Несохранённые данные пропадут.", "End all processes of this app and everything they started ({})? Unsaved data will be lost.", ja: "このアプリと、そこから起動されたすべてのプロセス ({}) を終了しますか? 保存していないデータは失われます。", pt: "Finalizar todos os processos deste app e tudo o que eles iniciaram ({})? Dados não salvos serão perdidos.", zh: "结束此应用及其启动的所有进程（{}）？未保存的数据将丢失。", es: "¿Finalizar todos los procesos de esta app y todo lo que iniciaron ({})? Se perderán los datos sin guardar.", de: "Alle Prozesse dieser App und alles, was sie gestartet haben ({}), beenden? Nicht gespeicherte Daten gehen verloren.", fr: "Terminer tous les processus de cette application et tout ce qu’ils ont lancé ({}) ? Les données non enregistrées seront perdues.", tr: "Bu uygulamanın tüm işlemleri ve başlattıkları her şey ({}) sonlandırılsın mı? Kaydedilmemiş veriler kaybolur.", tw: "結束此應用程式及其啟動的所有處理程序（{}）？未儲存的資料將遺失。", uk: "Завершити всі процеси програми та все, що вони запустили ({})? Незбережені дані буде втрачено.", n);
    MessageBoxW(null_mut(), wide(&text).as_ptr(), wide("WinRust").as_ptr(), MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND) == IDYES
}

/// "End process": ends every process of the app (see app_processes). `dry`: only says which, in the trace.
pub(super) unsafe fn end_app(wins: &[HWND], dry: bool) {
    let (root_sweep, pids) = app_processes(wins);
    let own = root_sweep.len();
    liquid::note(&format!("end app: {own} own the windows, all: {pids:?}"));
    // more than the window's own processes (helpers, everything they started): say how many and ask first
    if dry || (pids.len() > own && !confirm_end(pids.len())) {
        return;
    }
    for (i, pid) in pids.into_iter().enumerate() {
        let p = OpenProcess(1, 0, pid); // PROCESS_TERMINATE; works on elevated apps when the bar itself runs elevated
        // Windows asks for rights only for the processes that own the windows (one prompt an app, as before). The
        // rest of the app is ended where that is allowed: a helper that is gone already, or one this bar may not
        // end, is passed over without a prompt each.
        if (p.is_null() || TerminateProcess(p, 1) == 0) && i < own {
            let args = if root_sweep[i] { format!("/F /T /PID {pid}") } else { format!("/F /PID {pid}") };
            ShellExecuteW(null_mut(), wide("runas").as_ptr(), wide("taskkill.exe").as_ptr(), wide(&args).as_ptr(), null(), SW_HIDE);
        }
        if !p.is_null() {
            CloseHandle(p);
        }
    }
}

/// Whether a window's AppUserModelID names an app of its own rather than the program that runs it: an installed web
/// app (a Chrome PWA runs in chrome.exe) or a profile of one app. Its button then shows that app's icon, not the exe's
/// (#684). Pure, tested.
pub(super) fn own_app_id(win_aumid: &str, proc_aumid: &str) -> bool {
    !win_aumid.is_empty() && !win_aumid.eq_ignore_ascii_case(proc_aumid)
}

/// Whether `exe` is Windows' UWP frame host (`ApplicationFrameHost.exe`).
pub(super) fn is_app_frame(exe: &str) -> bool {
    exe.ends_with(r"\applicationframehost.exe")
}

/// Apps run by a generic host (Store apps in ApplicationFrameHost, Java games in javaw, scripts in python...) would all
/// get the host's icon: those keep the window's own icon.
pub(super) unsafe fn win_icon(w: HWND, aumid: &str) -> HICON {
    // A window that names its own icon (PKEY_AppUserModel_RelaunchIconResource, as Explorer's taskbar honours) keeps it:
    // two profiles of one app (Claude Desktop, browser profiles) then look apart, without a pin for each
    let res = win_relaunch_icon(w);
    if !res.is_empty() {
        let ic = cached_exe_icon(&format!("relaunch:{res}"), || relaunch_icon(&res, icon_px()));
        if !ic.is_null() {
            return ic;
        }
    }
    let exe = exe_of(w);
    let own = |w| {
        let i = icon_of(w);
        if i.is_null() { LoadIconW(null_mut(), IDI_APPLICATION) } else { i } // never a blank button (#91)
    };
    if is_app_frame(&exe) {
        // a Store app lives in ApplicationFrameHost: resolve its package icon before falling back to the window icon (#518)
        let ic = store_icon(w, aumid);
        if !ic.is_null() {
            return ic;
        }
    }
    if exe.is_empty() || is_host(&exe) {
        return own(w);
    }
    // A window that names an app of its own (an installed web app runs in its browser's exe, #684) is drawn by that
    // app's Start menu entry, as Explorer's taskbar does: the window's own icon is often just the browser's.
    if !aumid.is_empty() {
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, &mut pid);
        if own_app_id(aumid, &proc_aumid(pid)) {
            // no Start menu entry: the exe's icon as before (the window's own is small and, for a web app, the browser's)
            let ic = app_aumid_icon(aumid);
            if !ic.is_null() {
                return ic;
            }
        }
    }
    // A packaged app whose exe carries no icon of its own (WinUI apps: WhatsApp) would get the shell's blank
    // "application" picture: its logo is in the package, the shell draws it for the app id.
    if exe.contains(r"\windowsapps\") && windows_sys::Win32::UI::Shell::ExtractIconExW(wide(&exe).as_ptr(), -1, null_mut(), null_mut(), 0) == 0 {
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, &mut pid);
        let ic = app_id_icon(pid);
        if !ic.is_null() {
            return ic;
        }
    }
    let ic = cached_exe_icon(&exe, || {
        let ic = msix_exe_icon(&exe);
        if ic.is_null() { item_icon(&exe, icon_px()) } else { ic }
    });
    if ic.is_null() { own(w) } else { ic }
}

/// Inserts a loaded icon into `cache` without holding a `RefCell` borrow across `load()`,
/// destroying a duplicate value if a re-entrant call populated the same key first.
fn cached_icon_with<V: Copy + PartialEq>(
    cache: &RefCell<HashMap<String, V>>,
    key: &str,
    load: impl FnOnce() -> V,
    is_null: impl Fn(V) -> bool,
    destroy: impl Fn(V),
) -> V {
    if let Some(v) = cache.borrow().get(key).copied() {
        return v;
    }
    let v = load();
    let mut m = cache.borrow_mut();
    if let Some(&existing) = m.get(key) {
        if !is_null(v) && existing != v {
            destroy(v);
        }
        existing
    } else {
        m.insert(key.to_string(), v);
        v
    }
}

unsafe fn cached_exe_icon(key: &str, load: impl FnOnce() -> HICON) -> HICON {
    EXE_ICONS.with(|c| cached_icon_with(c, key, load, |ic| ic.is_null(), |ic| { DestroyIcon(ic); }))
}

/// Cached AUMID icon lookup in `EXE_ICONS` with bounded retries on null so transient shell/startup failures
/// recover without hammering the shell forever, and without leaking an `HICON` on STA COM re-entrancy.
unsafe fn cached_aumid_icon(key: &str, px: i32, load: impl FnOnce() -> HICON) -> HICON {
    if let Some(ic) = EXE_ICONS.with_borrow(|m| m.get(key).copied()) {
        return ic;
    }
    let fail_key = (key.to_string(), px);
    if AUMID_FAILS.with_borrow(|m| m.get(&fail_key).copied().unwrap_or(0)) >= MAX_AUMID_RETRIES {
        return null_mut();
    }
    let ic = load();
    if ic.is_null() {
        AUMID_FAILS.with_borrow_mut(|m| {
            if m.len() > 512 {
                m.clear();
            }
            let n = m.entry(fail_key).or_insert(0);
            *n = n.saturating_add(1);
        });
        return null_mut();
    }
    AUMID_FAILS.with_borrow_mut(|m| { m.remove(&fail_key); });
    EXE_ICONS.with_borrow_mut(|m| {
        if let Some(&existing) = m.get(key) {
            if existing != ic {
                DestroyIcon(ic);
            }
            existing
        } else {
            m.insert(key.to_string(), ic);
            ic
        }
    })
}

/// Picks the Store app id for an ApplicationFrameHost window: the CoreWindow's process id first,
/// falling back to the frame window's own AppUserModelID when CoreWindow is detached or suspended (#518).
fn store_aumid<'a>(core_aumid: &'a str, win_aumid: &'a str) -> Option<&'a str> {
    if !core_aumid.is_empty() {
        Some(core_aumid)
    } else if !win_aumid.is_empty() {
        Some(win_aumid)
    } else {
        None
    }
}

pub(super) unsafe fn store_frame_aumid(frame: HWND, aumid: &str) -> Option<String> {
    let mut frame_pid = 0u32;
    GetWindowThreadProcessId(frame, &mut frame_pid);
    let core = FindWindowExW(frame, null_mut(), wide("Windows.UI.Core.CoreWindow").as_ptr(), null());
    let core_id = if core.is_null() {
        String::new()
    } else {
        let mut pid = 0u32;
        GetWindowThreadProcessId(core, &mut pid);
        if pid != 0 && pid != frame_pid { proc_aumid(pid) } else { String::new() }
    };
    store_aumid(&core_id, aumid).map(str::to_string)
}

/// Icon of the Store app behind an ApplicationFrameHost window (cached by app id), null if it cannot be found.
unsafe fn store_icon(frame: HWND, aumid: &str) -> HICON {
    if !aumid.is_empty() {
        let ic = app_aumid_icon(aumid);
        if !ic.is_null() {
            return ic;
        }
    }
    store_frame_aumid(frame, "")
        .filter(|app| !app.eq_ignore_ascii_case(aumid))
        .map_or(null_mut(), |app| app_aumid_icon(&app))
}

/// Owned icon of the Store app behind an ApplicationFrameHost window at `px` pixels (for preview cards).
pub(super) unsafe fn store_icon_at(frame: HWND, aumid: &str, px: i32) -> HICON {
    store_frame_aumid(frame, aumid).map_or(null_mut(), |app| item_icon(&format!(r"shell:AppsFolder\{app}"), px))
}

/// Icon of the packaged app that process `pid` runs (cached by app id), null if it is not one.
unsafe fn app_id_icon(pid: u32) -> HICON {
    let app = proc_aumid(pid);
    if app.is_empty() {
        return null_mut();
    }
    app_aumid_icon(&app)
}

/// Icon of the app a window's AppUserModelID names, from its Start menu entry, cached by id: null if the shell has none.
unsafe fn app_aumid_icon(aumid: &str) -> HICON {
    let px = icon_px();
    let key = format!("aumid:{}", aumid.to_lowercase());
    cached_aumid_icon(&key, px, || item_icon(&format!(r"shell:AppsFolder\{aumid}"), px))
}

/// The app id of a store app's process ("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App"), "" for any other program.
pub(super) unsafe fn proc_aumid(pid: u32) -> String {
    use windows_sys::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
    let p = OpenProcess(windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if p.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let ok = GetApplicationUserModelId(p, &mut len, buf.as_mut_ptr()) == 0;
    CloseHandle(p);
    if ok { wstr_of(&buf) } else { String::new() }
}

/// "c:\program files\windowsapps\claude_5.1.0.0_x64__pzs8\app\claude.exe" -> ("claude_pzs8", "app\claude.exe"):
/// the package family (name + publisher id, the same across versions) and the path inside the package folder.
pub(super) fn msix_family(target: &str) -> Option<(String, String)> {
    let l = target.to_lowercase();
    let (_, tail) = l.split_once(r"\windowsapps\")?;
    let (folder, rest) = tail.split_once('\\')?;
    let parts: Vec<&str> = folder.split('_').collect(); // name_version_arch_resourceid_publisherid
    (parts.len() == 5).then(|| (format!("{}_{}", parts[0], parts[4]), rest.to_string()))
}

/// A pin of a Store (MSIX) app points into its versioned package folder, which is gone after every app update
/// ("Windows cannot find ...\Claude_5.11492.5.0_x64__...\claude.exe"). Re-points the .lnk to the installed version.
/// Returns the new target (lower-case), None if the target exists or is not in a package.
pub(super) unsafe fn fix_msix_pin(lnk: &[u16], target: &str) -> Option<String> {
    if target.is_empty() || std::path::Path::new(target).exists() {
        return None;
    }
    let (family, rest) = msix_family(target)?;
    let new = package_dir(&family)?.join(rest);
    if !new.exists() {
        return None;
    }
    let new = new.to_string_lossy().to_lowercase();
    let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
    let pf = sl.cast::<IPersistFile>().ok()?;
    pf.Load(PCWSTR(lnk.as_ptr()), STGM(0)).ok()?;
    sl.SetPath(PCWSTR(wide(&new).as_ptr())).ok()?;
    pf.Save(PCWSTR(lnk.as_ptr()), true).ok()?;
    Some(new)
}

pub(super) unsafe fn package_dir(family: &str) -> Option<PathBuf> {
    use windows_sys::Win32::Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily};
    let fam = wide(family);
    let (mut count, mut len) = (0u32, 0u32);
    GetPackagesByPackageFamily(fam.as_ptr(), &mut count, null_mut(), &mut len, null_mut()); // sizes only
    if count == 0 {
        return None; // the app was uninstalled
    }
    let (mut names, mut buf) = (vec![null_mut::<u16>(); count as usize], vec![0u16; len as usize]);
    if GetPackagesByPackageFamily(fam.as_ptr(), &mut count, names.as_mut_ptr(), &mut len, buf.as_mut_ptr()) != 0 {
        return None;
    }
    let mut path = [0u16; 520];
    let mut plen = path.len() as u32;
    if GetPackagePathByFullName(names[0], &mut plen, path.as_mut_ptr()) != 0 {
        return None;
    }
    Some(PathBuf::from(wstr_of(&path)))
}

pub(super) fn pin_order_file() -> PathBuf {
    appdata_file("topbar-pin-order.txt")
}

/// The pins' current order, one per line: the pin's key (target and arguments) when it has one, else its .lnk file
/// name - so a shortcut Windows renames, recreates or duplicates keeps its place after a restart.
pub(super) unsafe fn save_pin_order() {
    let text: String = PINS.with_borrow(|p| p.iter().map(|x| {
        let k = pin_key(&x.lnk);
        let line = if k.0.is_empty() { std::path::Path::new(&wstr_of(&x.lnk)).file_name().unwrap_or_default().to_string_lossy().into_owned() } else { crate::pins::key_line(&k) };
        format!("{line}\n")
    }).collect());
    let _ = std::fs::write(pin_order_file(), text);
}

/// What makes two pins the same app: the target exe and its arguments, or the app id of a Store app (no file target).
/// ("", "") when neither is known.
pub(super) unsafe fn pin_key(lnk: &[u16]) -> (String, String) {
    let target = lnk_target(lnk);
    if !target.is_empty() {
        return (target, lnk_args(lnk).to_lowercase());
    }
    let id = lnk_aumid(lnk).to_lowercase();
    (if id.is_empty() { id } else { format!("aumid:{id}") }, String::new())
}

/// The AppUserModelID a shortcut carries (Store and web app pins), "" if none.
pub(super) unsafe fn lnk_aumid(lnk: &[u16]) -> String {
    use windows::{core::GUID, Win32::{Foundation::PROPERTYKEY, System::Com::{CoTaskMemFree, StructuredStorage::PropVariantToStringAlloc}, UI::Shell::PropertiesSystem::IPropertyStore}};
    (|| -> Option<String> {
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        sl.cast::<IPersistFile>().ok()?.Load(PCWSTR(lnk.as_ptr()), STGM(0)).ok()?;
        let ps: IPropertyStore = sl.cast().ok()?;
        let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 }; // PKEY_AppUserModel_ID
        let v = ps.GetValue(&key).ok()?;
        let p = PropVariantToStringAlloc(&v).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    })()
    .unwrap_or_default()
}

/// A text property of a window's property store (PKEY_AppUserModel_*: 3 icon, 4 name, 5 app id), "" if none.
unsafe fn win_text_prop(h: HWND, pid: u32) -> String {
    use windows::{core::GUID, Win32::{Foundation::{HWND as WHWND, PROPERTYKEY}, System::Com::{CoTaskMemFree, StructuredStorage::PropVariantToStringAlloc}, UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow}}};
    (|| -> Option<String> {
        let ps: IPropertyStore = SHGetPropertyStoreForWindow(WHWND(h)).ok()?;
        let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid };
        let p = PropVariantToStringAlloc(&ps.GetValue(&key).ok()?).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    })()
    .unwrap_or_default()
}

/// The icon resource ("file,index") a window names in PKEY_AppUserModel_RelaunchIconResource, "" if none.
pub(super) unsafe fn win_relaunch_icon(h: HWND) -> String {
    win_text_prop(h, 3)
}

/// The app name a window names in PKEY_AppUserModel_RelaunchDisplayNameResource, "" if none.
pub(super) unsafe fn win_relaunch_name(h: HWND) -> String {
    win_text_prop(h, 4)
}

/// "C:\x\app.ico,0" or "app.exe,-101" rendered at `px` pixels; null if it cannot be loaded.
pub(super) unsafe fn relaunch_icon(res: &str, px: i32) -> HICON {
    use windows_sys::Win32::UI::Shell::SHDefExtractIconW;
    let (file, idx) = match res.rsplit_once(',') {
        Some((f, i)) if i.trim().parse::<i32>().is_ok() => (f, i.trim().parse::<i32>().unwrap_or(0)),
        _ => (res, 0),
    };
    let file = expand_env(file.trim().trim_matches('"'));
    if file.is_empty() {
        return null_mut();
    }
    let mut big: HICON = null_mut();
    let hr = SHDefExtractIconW(wide(&file).as_ptr(), idx, 0, &mut big, null_mut(), px as u32 & 0xFFFF);
    if hr != 0 { null_mut() } else { big }
}

/// The AppUserModelID a window carries (Store apps, installed web apps), "" if none.
pub(super) unsafe fn win_aumid(h: HWND) -> String {
    win_text_prop(h, 5).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_pin_restores_one_app_window_but_never_guesses_between_two() {
        unsafe {
            const EXE: &str = "hidden-pin-fixture.exe";
            let create = |ex, style, height, owner| {
                let w = CreateWindowExW(ex, wide("STATIC").as_ptr(), wide("Fixture").as_ptr(), style,
                    0, 0, 200, height, owner, null_mut(), GetModuleHandleW(null()), null());
                assert!(!w.is_null());
                EXE_CACHE.with_borrow_mut(|c| c.insert(w as usize, (tray::window_pid(w), EXE.into())));
                w
            };
            let helper = create(0, WS_POPUP, 100, null_mut());
            let collapsed = create(WS_EX_APPWINDOW, WS_POPUP, 0, null_mut());
            assert_eq!(hidden_window_of(EXE), None);
            let main = create(0, WS_CAPTION | WS_SYSMENU, 140, null_mut());
            let owned = create(0, WS_OVERLAPPEDWINDOW, 140, main);
            let tool = create(WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, 140, null_mut());
            assert_eq!(hidden_window_of(EXE), Some(main));
            let viewer = create(0, WS_OVERLAPPEDWINDOW, 140, null_mut());
            assert_eq!(hidden_window_of(EXE), None);
            for h in [viewer, tool, owned, main, collapsed, helper] {
                EXE_CACHE.with_borrow_mut(|c| c.remove(&(h as usize)));
                DestroyWindow(h);
            }
        }
    }

    /// A web app installed from a browser runs in the browser's exe but names the app: its button must not take the
    /// browser's icon (#684).
    #[test]
    fn an_installed_web_app_is_an_app_of_its_own() {
        assert!(own_app_id("chrome._crx_abcdef", "chrome"));
        assert!(own_app_id("brave.profile2", "brave"), "a second profile of one browser");
        assert!(own_app_id("chrome._crx_abcdef", ""), "a process with no app id still runs an app");
    }

    /// A Store app's window id is its process's: nothing of its own to resolve.
    #[test]
    fn a_window_named_like_its_process_is_the_process() {
        assert!(!own_app_id("microsoft.windowscalculator_8wekyb3d8bbwe!app", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(!own_app_id("", "chrome"), "a window with no id has nothing to tell");
    }

    #[test]
    fn is_apps_folder_matches_case_insensitively() {
        assert!(is_apps_folder(r"shell:AppsFolder\Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App"));
        assert!(is_apps_folder(r"SHELL:APPSFOLDER\app"));
        assert!(!is_apps_folder(r"C:\Windows\notepad.exe"));
        assert!(!is_apps_folder(r"shell:AppsFolder"));
        assert!(!is_apps_folder(r"C:\Users\日本語フォルダ\app.exe"));
    }

    #[test]
    fn store_aumid_falls_back_to_window_id() {
        assert_eq!(store_aumid("Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App", "fallback"), Some("Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App"));
        assert_eq!(store_aumid("", "microsoft.microsoftstickynotes_8wekyb3d8bbwe!app"), Some("microsoft.microsoftstickynotes_8wekyb3d8bbwe!app"));
        assert_eq!(store_aumid("", ""), None);
    }

    #[test]
    fn is_app_frame_requires_path_separator() {
        assert!(is_app_frame(r"c:\windows\system32\applicationframehost.exe"));
        assert!(!is_app_frame("applicationframehost.exe"));
        assert!(!is_app_frame(r"c:\apps\myapplicationframehost.exe"));
    }

    #[test]
    fn cached_aumid_icon_retries_up_to_limit_per_size_and_caches_non_null() {
        let key = "test:sticky-notes-icon";
        EXE_ICONS.with_borrow_mut(|m| { m.remove(key); });
        AUMID_FAILS.with_borrow_mut(|m| { m.remove(&(key.to_string(), 24)); });

        let mut calls = 0;
        let first = unsafe { cached_aumid_icon(key, 24, || { calls += 1; null_mut() }) };
        assert!(first.is_null());
        assert_eq!(calls, 1);

        let (mut a, mut b) = (1u8, 2u8);
        let fake: HICON = std::ptr::from_mut(&mut a).cast();
        let other: HICON = std::ptr::from_mut(&mut b).cast();
        let second = unsafe { cached_aumid_icon(key, 24, || { calls += 1; fake }) };
        assert_eq!(second, fake);
        assert_eq!(calls, 2, "a transient null must retry");

        let third = unsafe { cached_aumid_icon(key, 24, || { calls += 1; other }) };
        assert_eq!(third, fake);
        assert_eq!(calls, 2, "a loaded icon should be served from cache");

        EXE_ICONS.with_borrow_mut(|m| { m.remove(key); });
        AUMID_FAILS.with_borrow_mut(|m| { m.remove(&(key.to_string(), 24)); });

        let fail_key = "test:sticky-notes-fail-cap";
        EXE_ICONS.with_borrow_mut(|m| { m.remove(fail_key); });
        AUMID_FAILS.with_borrow_mut(|m| {
            m.remove(&(fail_key.to_string(), 24));
            m.remove(&(fail_key.to_string(), 36));
        });
        let mut fail_calls = 0;
        for _ in 0..(MAX_AUMID_RETRIES + 2) {
            assert!(unsafe { cached_aumid_icon(fail_key, 24, || { fail_calls += 1; null_mut() }) }.is_null());
        }
        assert_eq!(fail_calls, MAX_AUMID_RETRIES as usize, "persistent failures must stop retrying after the cap");
        let mut other_scale_calls = 0;
        assert!(unsafe { cached_aumid_icon(fail_key, 36, || { other_scale_calls += 1; null_mut() }) }.is_null());
        assert_eq!(other_scale_calls, 1, "failures at one icon size must not lock out another size");
        AUMID_FAILS.with_borrow_mut(|m| {
            m.remove(&(fail_key.to_string(), 24));
            m.remove(&(fail_key.to_string(), 36));
        });
    }

    #[test]
    fn shell_and_file_manager_roots_skip_descendant_sweep() {
        assert!(!may_sweep_descendants(r"c:\windows\explorer.exe", false));
        assert!(!may_sweep_descendants(r"c:\program files\winrust\rust-explorer.exe", false));
        assert!(!may_sweep_descendants(r"c:\custom\shell.exe", true));
        assert!(may_sweep_descendants(r"c:\program files\google\chrome\application\chrome.exe", false));
        assert!(may_sweep_descendants(r"c:\windows\system32\notepad.exe", false));
        assert!(may_sweep_descendants(r"c:\users\dev\appdata\local\programs\microsoft vs code\code.exe", false));
    }

    #[test]
    fn exe_icon_cache_releases_borrow_across_reentrant_load() {
        let cache = RefCell::new(HashMap::<String, usize>::new());
        let destroyed = RefCell::new(Vec::<usize>::new());
        let got = cached_icon_with(
            &cache,
            "a.exe",
            || {
                let inner_other = cached_icon_with(&cache, "b.exe", || 20, |v| v == 0, |v| destroyed.borrow_mut().push(v));
                assert_eq!(inner_other, 20);
                let inner_same = cached_icon_with(&cache, "a.exe", || 10, |v| v == 0, |v| destroyed.borrow_mut().push(v));
                assert_eq!(inner_same, 10);
                11
            },
            |v| v == 0,
            |v| destroyed.borrow_mut().push(v),
        );
        assert_eq!(got, 10);
        assert_eq!(*destroyed.borrow(), vec![11]);
        assert_eq!(cache.borrow().get("a.exe").copied(), Some(10));
        assert_eq!(cache.borrow().get("b.exe").copied(), Some(20));
    }
}
