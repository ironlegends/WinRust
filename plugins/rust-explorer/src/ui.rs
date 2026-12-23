//! The look of the file manager window, in the same palette as topbar: the top part (tabs, back / forward / up / reload,
//! address pill) and the status line are painted by hand (double buffered, eased hover, click flash); the file list is the
//! native list themed dark with taller rows. Its metrics follow the window DPI.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use std::{cell::{Cell, RefCell}, collections::HashMap, path::Path};
use windows_sys::Win32::{Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*}, System::{LibraryLoader::{GetProcAddress, LoadLibraryW}, SystemInformation::GetTickCount64}, UI::Input::KeyboardAndMouse::{GetFocus, TRACKMOUSEEVENT, TME_LEAVE, TrackMouseEvent}};

// The colours come from the WinRust style the topbar gear picks (normal, terminal, dock, tiling): the same palette as the bar.
pub use winrust_common::style::{pal, ui_face};
use winrust_common::{lang, Lang, t, tf};
// sunk surfaces: darker than the window on the dark styles, white on the light one
// a background the user picked is used as is: darkened, a white one turned grey (#355)
fn own_bg() -> bool { winrust_common::style::custom_colors().is_some_and(|c| c[0] != u32::MAX) }
pub fn listbg() -> u32 { if own_bg() { pal().bg } else if winrust_common::style::style().light() { winrust_common::style::card() } else { mix(pal().bg, 0, 0.22) } }
pub fn pill() -> u32 { if own_bg() { mix(pal().bg, pal().text, 0.06) } else if winrust_common::style::style().light() { mix(pal().bg, pal().text, 0.06) } else { mix(pal().bg, 0, 0.35) } }
pub fn off() -> u32 { mix(pal().dim, pal().bg, 0.45) }

pub const CHROME_H: i32 = 88;
pub const STATUS_H: i32 = 26;
const LIST_MARGIN: i32 = 32; // before Name and after Size, inside the scrollbar

use crate::wm::WM_UI;
const WM_MOUSELEAVE: u32 = 0x02A3; // not exported under the enabled features

// what the pointer is over / what a click does
const NONE: i32 = -1;
const BACK: i32 = 1;
const FWD: i32 = 2;
const UP: i32 = 3;
const RELOAD: i32 = 4;
const SEARCH: i32 = 5;
const VIEW: i32 = 6;
const PLUS: i32 = 7;
const MORE: i32 = 8; // the folder menu
const NEW: i32 = 9; // the New button with its drop-down
const SCOPE: i32 = 20; // search scope chip inside the address pill
const SIDE: i32 = 16; // the details pane on / off
const CMD: i32 = 30; // + 0..7: cut, copy, paste, rename, delete (Windows 11 command buttons), PowerShell, PowerShell as administrator
const CMD_GLYPHS: [&str; 7] = ["\u{E8C6}", "\u{E8C8}", "\u{E77F}", "\u{E8AC}", "\u{E74D}", "\u{E756}", "\u{E7EF}"];
const CMD_END: i32 = CMD + CMD_GLYPHS.len() as i32;
const TAB: i32 = 100; // + index
const CLOSE: i32 = 200; // + index
const CRUMB: i32 = 400; // + index: a part of the path in the address pill

thread_local! {
    static CRUMBS: RefCell<Vec<(RECT, PathBuf)>> = const { RefCell::new(Vec::new()) }; // where each path part was painted
    static SEARCHING: RefCell<Option<String>> = const { RefCell::new(None) }; // the list shows hits for this query
}

/// The list shows search hits for `q` (None: a folder again); the pill says so instead of showing the path.
pub fn set_search(q: Option<String>) { SEARCHING.set(q); }
pub fn searching() -> bool { SEARCHING.with_borrow(|query| query.is_some()) }

thread_local! {
    static ASKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SEARCH_SCOPE: std::cell::Cell<crate::finding::SearchScope> = const { std::cell::Cell::new(crate::finding::SearchScope::Folder) };
    static SCOPE_RECT: std::cell::Cell<RECT> = const { std::cell::Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) };
}
/// The address box is taking a search (Ctrl+F, the magnifier button): what is typed is a query, not a path.
pub fn set_asking(on: bool) { ASKING.set(on); }
pub fn asking() -> bool { ASKING.get() }
pub fn search_query() -> Option<String> { SEARCHING.with_borrow(|q| q.clone()) }
pub(crate) fn search_scope() -> crate::finding::SearchScope { SEARCH_SCOPE.get() }
pub(crate) fn set_search_scope(s: crate::finding::SearchScope) { SEARCH_SCOPE.set(s); }

unsafe fn scope_chip_metrics(chrome: HWND, dir: &Path) -> Option<(String, i32)> {
    if !(asking() || searching()) { return None; }
    let label = crate::finding::scope_chip_label(search_scope(), dir);
    let dc = GetDC(chrome);
    if dc.is_null() { return None; }
    let f = font(12, 400, ui_face()) as HFONT;
    let of = SelectObject(dc, f);
    let mut tr = rc(0, 0, 0, 0);
    DrawTextW(dc, w(&label).as_ptr(), -1, &mut tr, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(dc, of);
    DeleteObject(f);
    ReleaseDC(chrome, dc);
    Some((label, (tr.right + sc(18)).min(sc(150))))
}

/// Folder of the path part `i` of the address pill.
pub fn crumb_path(i: usize) -> Option<PathBuf> { CRUMBS.with_borrow(|c| c.get(i).map(|x| x.1.clone())) }

fn crumb_at(x: i32, y: i32) -> Option<usize> { CRUMBS.with_borrow(|c| c.iter().position(|(r, _)| inside(r, x, y))) }

/// Path parts with the folder each one opens: C:\Users\me -> [("C:", C:\), ("Users", C:\Users), ("me", C:\Users\me)].
fn crumbs_of(dir: &Path) -> Vec<(String, PathBuf)> {
    if this_pc(dir) { return vec![(pc_label().into(), dir.to_path_buf())]; }
    let mut acc = PathBuf::new();
    dir.components().filter_map(|c| {
        acc.push(c.as_os_str());
        match c {
            std::path::Component::RootDir => None, // folded into the drive part
            std::path::Component::Prefix(p) => { acc.push("\\"); Some((p.as_os_str().to_string_lossy().into_owned(), acc.clone())) }
            _ => Some((c.as_os_str().to_string_lossy().into_owned(), acc.clone())),
        }
    }).collect()
}

#[derive(Clone, Copy)]
struct TabDrag { from: usize, x0: i32, y0: i32, x: i32, moved: bool, slot: usize, outside: bool, target: HWND }

thread_local! {
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static HV: RefCell<HashMap<i32, (f32, u64)>> = RefCell::new(HashMap::new()); // eased hover per element: (0..1, last update)
    static BUSY: Cell<bool> = const { Cell::new(false) }; // something is still easing: paint another frame
    static HOT: Cell<i32> = const { Cell::new(NONE) };
    static PRESS: Cell<(i32, u64)> = const { Cell::new((i32::MIN, 0)) };
    static BRUSH: Cell<isize> = const { Cell::new(0) }; // address box background
    static TIPWND: Cell<isize> = const { Cell::new(0) }; // the toolbar tooltip popup
    static TIPTEXT: RefCell<String> = const { RefCell::new(String::new()) };
    static TIPSIZE: Cell<(i32, i32)> = const { Cell::new((0, 0)) }; // size of the tooltip popup's last text
    static NEW_W: Cell<i32> = const { Cell::new(0) }; // width of the New button at this DPI and font
    static TABDRAG: Cell<Option<TabDrag>> = const { Cell::new(None) }; // a tab pressed on the bar: dragging reorders it, dragging out opens a window
    static REMOTE_HOVER: Cell<Option<usize>> = const { Cell::new(None) }; // slot shown while a tab dragged from another explorer window is over this one

}

pub fn init_scale() {
    unsafe {
        let dc = GetDC(ptr::null_mut());
        set_dpi(GetDeviceCaps(dc, LOGPIXELSX as i32) as u32);
        ReleaseDC(ptr::null_mut(), dc);
    }
}

pub fn set_dpi(dpi: u32) {
    if dpi != 0 { SCALE.set(dpi as f32 / 96.0); NEW_W.set(0); }
}

pub fn sc(v: i32) -> i32 { (v as f32 * SCALE.get()).round() as i32 }
/// The gap between the navigation pane and the file list (and after the last column), in pixels.
pub(super) fn list_margin() -> i32 { sc(LIST_MARGIN) }
/// The window's DPI scale factor (1.0 at 96 DPI).
pub(crate) fn scale() -> f32 { SCALE.get() }

fn now() -> u64 { unsafe { GetTickCount64() } }

fn ease(t: f32) -> f32 { t * t * (3.0 - 2.0 * t) }

pub(crate) fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 255) as f32, ((b >> s) & 255) as f32);
        (x + (y - x) * t) as u32
    };
    ch(0) | ch(8) << 8 | ch(16) << 16
}

/// Eased 0..1 hover value of one element; keeps the painter running while it moves. With Windows' animation effects
/// off it is simply the target value (no frames scheduled).
fn hv(key: i32, on: bool) -> f32 {
    let target = if on { 1.0 } else { 0.0 };
    if !winrust_common::motion::enabled() {
        return target;
    }
    let t = now();
    let v = HV.with_borrow_mut(|m| {
        let e = m.entry(key).or_insert((0.0, t));
        let dt = t.saturating_sub(e.1).min(50) as f32;
        e.1 = t;
        e.0 = if e.0 < target { (e.0 + dt / 120.0).min(target) } else { (e.0 - dt / 200.0).max(target) };
        e.0
    });
    if v != target { BUSY.set(true); }
    ease(v)
}

/// 1.0 right after a click, easing to 0 over 320 ms. No flash when Windows' animation effects are off.
fn press_t(key: i32) -> f32 {
    if !winrust_common::motion::enabled() {
        return 0.0;
    }
    let (k, t0) = PRESS.get();
    let t = now().saturating_sub(t0) as f32 / 320.0;
    if k != key || t >= 1.0 { return 0.0; }
    BUSY.set(true);
    (1.0 - t) * (1.0 - t)
}

/// Starts a paint pass of another child window that shares the hover / press easing (details pane).
pub(crate) fn frame_begin() { BUSY.set(false); }
/// Ends such a pass: another frame while something still eases.
pub(crate) fn frame_end(h: HWND) { unsafe { if BUSY.get() { SetTimer(h, 4, 16, None); } else { KillTimer(h, 4); } } }
/// Flashes `key` like a toolbar button click (the press easing).
pub(crate) fn press(key: i32) { PRESS.set((key, now())); }
/// Eased hover (0..1) of an element of another child window sharing this easing.
pub(crate) fn hover_amt(key: i32, on: bool) -> f32 { hv(key, on) }
/// Press flash (1..0) of such an element.
pub(crate) fn press_amt(key: i32) -> f32 { press_t(key) }

pub fn font(px: i32, weight: i32, face: &str) -> isize {
    font_px(sc(px), weight, face)
}

pub(super) fn font_px(height: i32, weight: i32, face: &str) -> isize {
    unsafe { CreateFontW(-height, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, w(face).as_ptr()) as isize }
}

// ---------- window frame ----------

/// Dark title bar in the bar's colours, rounded corners.
pub fn dark_title(h: HWND) {
    unsafe {
        let set = |attr: u32, v: i32| { DwmSetWindowAttribute(h, attr, &v as *const _ as _, 4); };
        set(20, !winrust_common::style::style().light() as i32); // immersive dark mode, except on the light style
        set(33, if winrust_common::style::style().square() { 1 } else { 2 }); // round corners, square in the terminal and tiling styles
        set(35, pal().bg as i32); // caption
        set(36, pal().text as i32); // caption text
        set(34, pal().line as i32); // border
    }
}

/// Dark context menus / scrollbars for the whole process (uxtheme's unnamed exports 135 and 136). Missing = stays light.
pub fn dark_mode() {
    unsafe {
        let m = LoadLibraryW(w("uxtheme.dll").as_ptr());
        if m.is_null() { return; }
        if let Some(f) = GetProcAddress(m, 135usize as *const u8) { std::mem::transmute::<_, extern "system" fn(i32) -> i32>(f)(if winrust_common::style::style().light() { 3 } else { 2 }); } // SetPreferredAppMode: ForceLight on the light style, else ForceDark (#547)
        if let Some(f) = GetProcAddress(m, 136usize as *const u8) { std::mem::transmute::<_, extern "system" fn()>(f)(); } // FlushMenuThemes
    }
}

/// The WinRust style changed (the topbar's broadcast): the lists take the new colours and font, everything repaints.
pub unsafe fn restyle(h: HWND) {
    unsafe extern "system" fn each(c: HWND, _: LPARAM) -> i32 {
        let mut cls = [0u16; 32];
        let n = GetClassNameW(c, cls.as_mut_ptr(), 32).max(0) as usize;
        if String::from_utf16_lossy(&cls[..n]) == "SysListView32" {
            style_list(c);
        }
        1
    }
    NEW_W.set(0); // the New button is measured again with the new style's font
    let old_brush = BRUSH.replace(0);
    if old_brush != 0 { DeleteObject(old_brush as HGDIOBJ); }
    let (a, b) = FONTS.replace((0, 0)); // keep old fonts alive until the controls switch to their replacements
    let (list, glist, edit) = ST.with_borrow(|s| (s.main_list, s.glist, s.edit));
    if list.is_null() { EnumChildWindows(h, Some(each), 0); } // Recycle Bin owns its controls
    else {
        style_browser_list(list, edit);
        measure_columns(list, false);
        if !glist.is_null() {
            style_browser_list(glist, edit);
            // a new style or DPI changes the row height (and the border's colour): re-fit the date group boxes
            resize_group_images();
            if ST.with_borrow(|s| s.grouped_icons) { thumb_spacing(glist); fit_group_metrics(glist); InvalidateRect(glist, ptr::null(), 0); }
        }
    }
    for f in [a, b].into_iter().filter(|&f| f != 0) {
        DeleteObject(f as HGDIOBJ);
    }
    dark_title(h);
    dark_mode();
    // the window class was registered with the old background brush (shows while a pane resizes)
    let old = SetClassLongPtrW(h, GCLP_HBRBACKGROUND, CreateSolidBrush(pal().bg) as isize);
    DeleteObject(old as HGDIOBJ);
    RedrawWindow(h, ptr::null(), ptr::null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
}

/// Dark list: themed scrollbars and header, own colours and font, taller rows.
pub fn style_list(list: HWND) {
    style_list_with_font(list, font(14, 400, ui_face()));
}

pub fn style_browser_list(list: HWND, edit: HWND) {
    let (body, _) = list_fonts();
    style_list_with_font(list, body);
    unsafe {
        SendMessageW(edit, WM_SETFONT, body as usize, 1);
        let hdr = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
        if !hdr.is_null() { SetWindowSubclass(hdr, Some(hdr_sub), 2, 0); } // divider drags go through `resize_column`
    }
}

/// The column dividers are dragged here, not by the header itself: the header's own drag draws a tracking line and
/// sets the widths too, which ghosts on fast moves. The header's own hit test (HDM_HITTEST) says what is a divider,
/// so no press on a divider, however close to it, falls through to the header; a drag moves the divider right of
/// column `k` through `resize_column`; the right edge of the last column does not move, so the columns always fill
/// the list.
unsafe extern "system" fn hdr_sub(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match m {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let mut ht: HDHITTESTINFO = std::mem::zeroed();
            ht.pt = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
            SendMessageW(h, HDM_HITTEST, 0, &mut ht as *mut _ as isize);
            if ht.flags & HHT_ONDIVIDER != 0 {
                let list = GetParent(h);
                let k = ht.iItem;
                if m == WM_LBUTTONDOWN && (0..3).contains(&k) && columns_resizable(list) {
                    let kleft: i32 = (0..k).map(|j| SendMessageW(list, LVM_GETCOLUMNWIDTH, j as usize, 0) as i32).sum();
                    COLDIM.set(Some((k as usize, kleft)));
                    SetCapture(h);
                }
                return 0; // a divider: the header itself must not start a drag
            }
        }
        WM_MOUSEMOVE => {
            if let Some((k, kleft)) = COLDIM.get() {
                resize_column(GetParent(h), k, (lp & 0xFFFF) as i16 as i32 - kleft);
                SetCursor(LoadCursorW(ptr::null_mut(), IDC_SIZEWE));
                return 0;
            }
        }
        WM_LBUTTONUP => {
            if COLDIM.replace(None).is_some() {
                ReleaseCapture();
                return 0;
            }
        }
        WM_CAPTURECHANGED => { COLDIM.set(None); }
        WM_SETCURSOR if COLDIM.get().is_some() => {
            SetCursor(LoadCursorW(ptr::null_mut(), IDC_SIZEWE));
            return 1;
        }
        _ => {}
    }
    DefSubclassProc(h, m, wp, lp)
}

fn style_list_with_font(list: HWND, body: isize) {
    unsafe {
        let light = winrust_common::style::style().light(); // the dark scrollbar theme on a light list was #547
        SetWindowTheme(list, w(if light { "Explorer" } else { "DarkMode_Explorer" }).as_ptr(), ptr::null());
        let hdr = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
        SetWindowTheme(hdr, w(if light { "ItemsView" } else { "DarkMode_ItemsView" }).as_ptr(), ptr::null());
        for (m, c) in [(LVM_SETBKCOLOR, listbg()), (LVM_SETTEXTBKCOLOR, listbg()), (LVM_SETTEXTCOLOR, pal().text)] { SendMessageW(list, m, 0, c as isize); }
        SendMessageW(list, WM_SETFONT, body as usize, 1);
        row_height(list, SendMessageW(list, LVM_GETVIEW, 0, 0) == LV_VIEW_DETAILS as isize);
        SetWindowSubclass(list, Some(list_sub), 1, 0); // paints the column header (the theme alone leaves it dim)
    }
}

pub const ROW_H: i32 = 36;
pub const DETAILS_ROW_H: i32 = 40; // details row pitch: the row card plus its top and bottom margins
const CARD_X: i32 = 6; // inset of a details row card from the left edge and from the last column
const CARD_TOP: i32 = 6; // margin above each details row card, also under the header
const CARD_BOTTOM: i32 = 2; // margin below each details row card (8 px between two cards)
const GRID_GAP_X: i32 = 12; // extra margin between thumbnail grid cells
const GRID_GAP_Y: i32 = 6; // extra margin between thumbnail grid rows
const GRID_CARD_X: i32 = 6; // margin between a grid item card and its cell side
const GRID_CARD_TOP: i32 = 2; // margin above a grid item card
const GRID_CARD_BOTTOM: i32 = 2; // margin below a grid item card

/// Details rows get DETAILS_ROW_H tall through an empty 1 px wide state image list (a row is as tall as its tallest image).
/// The thumbnail view instead gets icon cells sized by `thumb_spacing`, which always leaves room for two lines.
pub fn row_height(list: HWND, on: bool) {
    unsafe {
        let il = if on { ImageList_Create(1, sc(DETAILS_ROW_H), ILC_COLOR32, 1, 1) as isize } else { 0 };
        let old = SendMessageW(list, LVM_SETIMAGELIST, LVSIL_STATE as usize, il);
        if old != 0 { ImageList_Destroy(old as _); }
        if !on && !desk() { thumb_spacing(list); }
    }
}

/// Room per thumbnail across: the picture plus a margin, never narrower than a short name needs.
fn thumb_cell_w() -> i32 { (thumb() + sc(24)).max(sc(88)) }

/// Thumbnail cells of the grouped icon view: thumb() px for the picture plus `GROUP_HEAD_PAD` blank pixels above it
/// for the date heading, and room for two lines of the list's current font, at any DPI.
/// Labels are built on demand by `thumb_label` and cut to two lines, so the list never draws a selected item's
/// label over the row below.
pub(crate) unsafe fn thumb_spacing(list: HWND) {
    // the plain thumbnail grid gets a gap between its cells; labels keep their own wrap width
    let grid = ST.with(|c| c.try_borrow().is_ok_and(|st| st.thumbs && st.main_list == list && st.glist != list));
    let cx = thumb_cell_w() + if grid { sc(GRID_GAP_X) } else { 0 };
    let dc = GetDC(list);
    let old = SelectObject(dc, SendMessageW(list, WM_GETFONT, 0, 0) as HGDIOBJ);
    let mut tm: TEXTMETRICW = std::mem::zeroed();
    GetTextMetricsW(dc, &mut tm);
    SelectObject(dc, old);
    ReleaseDC(list, dc);
    let line_h = (tm.tmHeight + tm.tmExternalLeading).max(1);
    ST.with(|c| {
        if let Ok(mut st) = c.try_borrow_mut() {
            // labels are refilled lazily when the list asks for a visible item; empty = not built yet
            let n = st.rows.len();
            st.labels.clear();
            st.labels.resize(n, String::new());
        }
    });
    // the grouped icon view's pictures carry extra top padding for its date heading rows
    let pad = if ST.with(|c| c.try_borrow().is_ok_and(|st| st.glist == list)) { sc(GROUP_HEAD_PAD) } else { 0 };
    let cy = thumb() + pad + line_h * 2 + sc(6) + if grid { sc(GRID_GAP_Y) } else { 0 };
    let want = ((cy as isize) << 16) | cx as isize;
    if put(list, LVM_GETITEMSPACING, 0, 0) != want { put(list, LVM_SETICONSPACING, 0, want); }
}

/// Label under a thumbnail: `name` wrapped to at most two lines of the list font, with a trailing ellipsis when it
/// does not fit. Called for visible items only.
pub(crate) unsafe fn thumb_label(list: HWND, name: &str) -> String {
    let cx = thumb_cell_w();
    let dc = GetDC(list);
    let old = SelectObject(dc, SendMessageW(list, WM_GETFONT, 0, 0) as HGDIOBJ);
    let mut tm: TEXTMETRICW = std::mem::zeroed();
    GetTextMetricsW(dc, &mut tm);
    let line_h = (tm.tmHeight + tm.tmExternalLeading).max(1);
    let (label, _) = fit_label(dc, name, cx - 4, line_h);
    SelectObject(dc, old);
    ReleaseDC(list, dc);
    label
}

/// Rows `s` takes at `width`, wrapped by the list's own rule (DrawText with DT_WORDBREAK). DrawText does not split a
/// word with no break in it: `label_width` tells whether such a line overflows the cell.
unsafe fn label_lines(dc: HDC, s: &str, width: i32, line_h: i32) -> i32 {
    let mut r = RECT { left: 0, top: 0, right: width.max(1), bottom: 0 };
    DrawTextW(dc, w(s).as_ptr(), -1, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
    ((r.bottom - r.top + line_h / 2) / line_h).max(1)
}

/// Width `s` takes on a single line.
unsafe fn label_width(dc: HDC, s: &str) -> i32 {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    DrawTextW(dc, w(s).as_ptr(), -1, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    r.right - r.left
}

/// Longest prefix of `chars` whose width fits `width` (binary search: a prefix is never wider than a longer one).
unsafe fn fit_prefix(dc: HDC, chars: &[char], width: i32, ellipsis: bool) -> usize {
    let build = |k: usize| { let mut t: String = chars[..k].iter().collect(); if ellipsis { t.push('…'); } t };
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if label_width(dc, &build(mid)) <= width { lo = mid; } else { hi = mid - 1; }
    }
    lo
}

/// `(label under the thumbnail, takes two lines)`: `s` itself while it wraps into at most two lines, else its longest
/// prefix that still fits with a trailing ellipsis. A single word wider than the cell is split over two lines with a
/// hard line break (the list breaks only at spaces), with an ellipsis when even two lines are not enough.
unsafe fn fit_label(dc: HDC, s: &str, width: i32, line_h: i32) -> (String, bool) {
    let n = label_lines(dc, s, width, line_h);
    if n == 1 {
        if label_width(dc, s) <= width { return (s.to_string(), false); }
        let chars: Vec<char> = s.chars().collect();
        let k = fit_prefix(dc, &chars, width, false);
        let rest = &chars[k..];
        let mut t: String = chars[..k].iter().collect();
        t.push('\n');
        if label_width(dc, &rest.iter().collect::<String>()) <= width {
            t.extend(rest);
        } else {
            let k2 = fit_prefix(dc, rest, width, true);
            t.extend(&rest[..k2]);
            t.push('…');
        }
        return (t, true);
    }
    if n <= 2 { return (s.to_string(), true); }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut t: String = chars[..mid].iter().collect();
        t.push('…');
        if label_lines(dc, &t, width, line_h) <= 2 { lo = mid; } else { hi = mid - 1; }
    }
    let mut t: String = chars[..lo].iter().collect();
    t.push('…');
    (t, true)
}

thread_local! {
    static ROWHOT: Cell<isize> = const { Cell::new(-1) }; // list row under the pointer
    static HDRHOT: Cell<isize> = const { Cell::new(-1) }; // date heading under the pointer in the grouped icon view
    static HDR_H: Cell<i32> = const { Cell::new(0) }; // height of a system group heading band, learned from the layout
    static FONTS: Cell<(isize, isize)> = const { Cell::new((0, 0)) }; // (name, details) fonts of the list rows
    static EDIT_ROW: Cell<isize> = const { Cell::new(-1) }; // row currently being renamed inline
    static EDIT_RECT: Cell<RECT> = const { Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) }; // clamped rect for the rename EDIT control
}

/// UTF-16 code-unit length of the stem to pre-select on rename (keeps file extensions unselected).
pub(crate) fn stem_utf16_len(name: &str, is_dir: bool) -> usize {
    if is_dir { return name.encode_utf16().count(); }
    match name.rfind('.') {
        Some(dot) if dot > 0 => name[..dot].encode_utf16().count(),
        _ => name.encode_utf16().count(),
    }
}

/// The name to rename `from` to: a shortcut's `.lnk` / `.url` / `.pif` is never shown by Windows, so a typed name
/// without it keeps it; the Shell's rename drops it otherwise and the shortcut no longer opens (#986).
pub(crate) fn keep_link_ext(from: &std::path::Path, new: String) -> String {
    let Some(ext) = from.extension().and_then(|e| e.to_str()).filter(|e| ["lnk", "url", "pif"].iter().any(|x| e.eq_ignore_ascii_case(x))) else { return new };
    if std::path::Path::new(&new).extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) { new } else { format!("{new}.{ext}") }
}

/// True when `name` cannot be a file name: \ / : * ? " < > | or a control character (a rename to it is refused with an explanation, #683).
pub(crate) fn has_invalid_name_chars(name: &str) -> bool {
    name.chars().any(|c| c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
}

/// Preselect only the name stem of the label being renamed; the list view sets its own selection after
/// LVN_BEGINLABELEDIT returns, so post EM_SETSEL instead of sending it now (#682).
pub(crate) unsafe fn select_rename_stem(edit: HWND, is_dir: bool, name: &str) {
    PostMessageW(edit, EM_SETSEL, 0, stem_utf16_len(name, is_dir) as isize);
}

/// Aligns and styles the native SysListView32 rename EDIT control to match list_draw's custom row layout.
pub unsafe fn begin_rename(list: HWND, edit: HWND, item: usize, is_dir: bool, name: &str) {
    let (drives, thumbs) = ST.with(|c| c.try_borrow().map_or((false, true), |s| (this_pc(&s.dir) && !searching(), s.thumbs)));
    if thumbs && !drives {
        // the thumbnail view hands the list a shortened label: once the list has filled the box, put the full display name back
        let _ = crate::wm::LABEL_FULL.post(edit as isize, (w(&crate::shown_name(name, false)), stem_utf16_len(name, is_dir)));
        return;
    }
    PostMessageW(edit, EM_SETSEL, 0, stem_utf16_len(name, is_dir) as isize);
    let mut r = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    if SendMessageW(list, LVM_GETITEMRECT, item, &mut r as *mut _ as isize) == 0 { return; }
    let cw0 = SendMessageW(list, LVM_GETCOLUMNWIDTH, 0, 0) as i32;
    let himl = SendMessageW(list, LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0);
    let (mut iw, mut ih) = (0, 0);
    ImageList_GetIconSize(himl as _, &mut iw, &mut ih);
    let left = r.left + sc(16) + iw + sc(12);
    let right = (r.left + cw0 - sc(12)).max(left + sc(48));
    let eh = sc(20).min((r.bottom - r.top - sc(8)).max(sc(16)));
    let top = (r.top + r.bottom - eh) / 2;
    let er = rc(left, top, right, top + eh);
    EDIT_ROW.set(item as isize);
    EDIT_RECT.set(er);
    SendMessageW(edit, WM_SETFONT, list_fonts().0 as usize, 1);
    let style = GetWindowLongPtrW(edit, GWL_STYLE);
    SetWindowLongPtrW(edit, GWL_STYLE, style & !(WS_BORDER as isize));
    SetWindowPos(edit, ptr::null_mut(), er.left, er.top, er.right - er.left, er.bottom - er.top, SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    redraw_row(list, item as isize);
}

/// Prevents SysListView32 from shrinking or shifting the rename EDIT control while typing.
pub unsafe fn clamp_rename_pos(lp: LPARAM) {
    if EDIT_ROW.get() < 0 { return; }
    let wp = &mut *(lp as *mut WINDOWPOS);
    if (wp.flags & SWP_HIDEWINDOW) != 0 { return; }
    let r = EDIT_RECT.get();
    wp.x = r.left;
    wp.y = r.top;
    wp.cx = r.right - r.left;
    wp.cy = r.bottom - r.top;
}

/// Clears inline rename state and repaints the row when editing ends or cancels.
pub unsafe fn end_rename(list: HWND) {
    let prev = EDIT_ROW.replace(-1);
    if prev >= 0 { redraw_row(list, prev); }
}

fn list_fonts() -> (isize, isize) {
    if FONTS.get().0 == 0 { FONTS.set((font(14, 400, ui_face()), font(13, 400, ui_face()))); }
    FONTS.get()
}

/// "Today, 09:48" / "Yesterday, 21:50" for recent files, the plain date otherwise.
pub(crate) fn friendly_date(ft: u64) -> String {
    let s = date_text(ft);
    let mut now: windows_sys::Win32::Foundation::FILETIME = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime(&mut now) };
    let now = (now.dwHighDateTime as u64) << 32 | now.dwLowDateTime as u64;
    let (today, yest) = (date_text(now), date_text(now.saturating_sub(864_000_000_000))); // 24 h in 100 ns ticks
    match s.get(..10) {
        Some(d) if s.len() >= 16 && today.get(..10) == Some(d) => tf!("Сегодня, {}", "Today, {}", ja: "今日 {}", pt: "Hoje, {}", zh: "今天 {}", es: "Hoy, {}", de: "Heute, {}", fr: "Aujourd’hui, {}", tr: "Bugün, {}", tw: "今天 {}", uk: "Сьогодні, {}", &s[11..]),
        Some(d) if s.len() >= 16 && yest.get(..10) == Some(d) => tf!("Вчера, {}", "Yesterday, {}", ja: "昨日 {}", pt: "Ontem, {}", zh: "昨天 {}", es: "Ayer, {}", de: "Gestern, {}", fr: "Hier, {}", tr: "Dün, {}", tw: "昨天 {}", uk: "Учора, {}", &s[11..]),
        _ => s,
    }
}

/// "3 items" with the right plural: the status line counts rows and the selection.
fn items_text(k: usize) -> String {
    match lang!() {
        Lang::Ru => match (k % 10, k % 100) {
            (1, x) if x != 11 => format!("{k} объект"),
            (2..=4, x) if !(12..=14).contains(&x) => format!("{k} объекта"),
            _ => format!("{k} объектов"),
        },
        Lang::Uk => match (k % 10, k % 100) {
            (1, x) if x != 11 => format!("{k} об'єкт"),
            (2..=4, x) if !(12..=14).contains(&x) => format!("{k} об'єкти"),
            _ => format!("{k} об'єктів"),
        },
        Lang::Ja => format!("{k} 個の項目"),
        Lang::Pt => format!("{k} ite{}", if k == 1 { "m" } else { "ns" }),
        Lang::Zh => format!("{k} 个项目"),
        Lang::ZhTw => format!("{k} 個項目"),
        Lang::Tr => format!("{k} öğe"),
        Lang::Ko => format!("{k}개 항목"),
        Lang::Fr => format!("{k} élément{}", if k == 1 { "" } else { "s" }),
        Lang::De => format!("{k} Element{}", if k == 1 { "" } else { "e" }),
        Lang::Es => format!("{k} elemento{}", if k == 1 { "" } else { "s" }),
        Lang::En | Lang::Cs => format!("{k} item{}", if k == 1 { "" } else { "s" }),
    }
}

/// Top of the empty area below the last details row, or `None` when rows fill the view.
fn empty_below_top(hdr_h: i32, last_bottom: Option<i32>, client_bottom: i32) -> Option<i32> {
    let top = last_bottom.unwrap_or(hdr_h).max(hdr_h);
    (top < client_bottom).then_some(top)
}

/// Paints over comctl32's themed `LVP_COLUMNDETAIL` divider lines below the last row in Details view.
pub(crate) unsafe fn clear_below_rows(list: HWND, dc: HDC, cr: RECT, count: isize) {
    let hdr = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
    let mut hr: RECT = std::mem::zeroed();
    let hdr_h = if !hdr.is_null() && GetWindowRect(hdr, &mut hr) != 0 { hr.bottom - hr.top } else { 0 };
    let last_bottom = if count > 0 {
        let mut r = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
        if SendMessageW(list, LVM_GETITEMRECT, (count - 1) as usize, &mut r as *mut _ as isize) != 0 { Some(r.bottom) } else { Some(cr.bottom) }
    } else {
        None
    };
    if let Some(top) = empty_below_top(hdr_h, last_bottom, cr.bottom) {
        let b = CreateSolidBrush(listbg());
        FillRect(dc, &rc(0, top, cr.right, cr.bottom), b);
        DeleteObject(b);
    }
}

/// The details rows, painted by hand (NM_CUSTOMDRAW of the list): a rounded accent pill with a marker for the selection,
/// a soft one under the pointer, the name bright and the rest dimmed. The thumbnail view keeps the list's own drawing.
pub unsafe fn list_draw(lp: LPARAM) -> LRESULT {
    let cd = &*(lp as *const NMLVCUSTOMDRAW);
    let list = cd.nmcd.hdr.hwndFrom;
    let (drives, thumbs, grouped_icons) = ST.with(|c| c.try_borrow().map_or((false, true, false), |s| (this_pc(&s.dir) && !searching(), s.thumbs, s.grouped_icons && s.glist == list)));
    if grouped_icons { return grouped_icons_draw(lp); } // the system list's date headings, repainted like the details ones
    if thumbs && !drives {
        // the list paints the pictures and labels; the drag box sits above them
        return match cd.nmcd.dwDrawStage {
            CDDS_PREPAINT => CDRF_NOTIFYPOSTPAINT as isize,
            CDDS_POSTPAINT => {
                let list = cd.nmcd.hdr.hwndFrom;
                let mut cr: RECT = std::mem::zeroed();
                GetClientRect(list, &mut cr);
                if let Some(mr) = marquee_rect_for(list) { draw_marquee(cd.nmcd.hdc, cr, mr); }
                CDRF_DODEFAULT as isize
            }
            _ => CDRF_DODEFAULT as isize,
        };
    }
    let dc = cd.nmcd.hdc;
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(list, &mut cr);
    match cd.nmcd.dwDrawStage {
        CDDS_PREPAINT => (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as isize,
        CDDS_POSTPAINT => {
            let hdr = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
            let mut hr: RECT = std::mem::zeroed();
            let mut top = 0;
            if !hdr.is_null() { GetClientRect(hdr, &mut hr); top = hr.bottom; }
            let n = SendMessageW(list, LVM_GETITEMCOUNT, 0, 0);
            clear_below_rows(list, dc, cr, n);
            // The Explorer list theme draws column lines in the body, but the rows painted above cover them. Draw the
            // dividers over the whole body so they pass over the rows too, aligned with the header separators.
            let mut x = 0;
            for k in 0..4 {
                x += SendMessageW(list, LVM_GETCOLUMNWIDTH, k, 0) as i32;
                if x > 1 && x <= cr.right { fill(dc, rc(x - 1, top, x, cr.bottom), pal().line, 0); }
            }
            if n == 0 {
                // an empty folder says so instead of showing a blank list
                let (f_big, f_txt) = (font(40, 400, winrust_common::style::icon_face()) as HFONT, font(14, 400, ui_face()) as HFONT);
                SetBkMode(dc, TRANSPARENT as i32);
                let mid = cr.bottom / 3;
                let of = SelectObject(dc, f_big);
                text(dc, "\u{E8B7}", rc(0, mid - sc(40), cr.right, mid + sc(10)), mix(listbg(), pal().dim, 0.5), DT_CENTER);
                SelectObject(dc, f_txt);
                let msg = if SEARCHING.with_borrow(|s| s.is_some()) {
                    if crate::finding::search_live() {
                        t!("Поиск…", "Searching…", ja: "検索中…", pt: "Procurando…", zh: "正在搜索…", es: "Buscando…", de: "Suche…", fr: "Recherche en cours…", tr: "Aranıyor…", tw: "搜尋中…", ko: "검색 중…", uk: "Пошук…")
                    } else {
                        t!("Ничего не найдено", "Nothing found", ja: "何も見つかりません", pt: "Nada encontrado", zh: "未找到任何内容", es: "No se encontró nada", de: "Nichts gefunden", fr: "Aucun résultat", tr: "Bir şey bulunamadı", tw: "找不到任何項目", ko: "검색 결과가 없습니다", uk: "Нічого не знайдено")
                    }
                } else {
                    t!("Эта папка пуста", "This folder is empty", ja: "このフォルダーは空です", pt: "Esta pasta está vazia", zh: "此文件夹为空", es: "Esta carpeta está vacía", de: "Dieser Ordner ist leer", fr: "Ce dossier est vide", tr: "Bu klasör boş", tw: "此資料夾是空的", ko: "이 폴더는 비어 있습니다", uk: "Ця тека порожня")
                };
                text(dc, msg, rc(0, mid + sc(14), cr.right, mid + sc(40)), pal().dim, DT_CENTER);
                SelectObject(dc, of);
                DeleteObject(f_big);
                DeleteObject(f_txt);
            }
            if let Some(mr) = marquee_rect_for(list) {
                draw_marquee(dc, rc(0, top, cr.right, cr.bottom), mr); // the drag box sits above the margins and the rows
            }
            CDRF_DODEFAULT as isize
        }
        CDDS_ITEMPREPAINT => {
            let i = cd.nmcd.dwItemSpec;
            let row = ST.with(|c| {
                let st = c.try_borrow().ok()?;
                let r = st.rows.get(i)?;
                let fetch = (r.icon < 0 && !r.hdr).then(|| (st.dir.clone(), r.name.clone(), r.dir));
                Some((r.name.clone(), r.dir, r.time, r.size, r.icon, r.hdr, r.grp, fetch))
            });
            let Some((name, is_dir, time, size, mut icon, hdr, grp, fetch)) = row else { return CDRF_DODEFAULT as isize };
            if let Some((dir, fname, fdir)) = fetch {
                icon = icon_soon(GetParent(list), &dir, i, &fname, fdir);
            }
            let clip = if hdr || !clipcue::any() { clipcue::NONE } else { clipcue::state(&ST.with_borrow(|st| st.dir.join(&name))) };
            let mut r = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
            SendMessageW(list, LVM_GETITEMRECT, i, &mut r as *mut _ as isize);
            let right = columns_right(cr.right);
            let row_r = rc(0, r.top, cr.right, r.bottom);
            let b = CreateSolidBrush(listbg());
            FillRect(dc, &row_r, b);
            DeleteObject(b);
            if hdr {
                // a date heading: a chevron (folded / unfolded) and its name in the accent colour, never highlighted
                let folded = ST.with_borrow(|st| (st.collapsed >> (grp.clamp(0, 7) as u8)) & 1 != 0);
                draw_group_heading(dc, rc(r.left, r.top, right, r.bottom), &name[1..], folded, ROWHOT.get() == i as isize);
                return CDRF_SKIPDEFAULT as isize;
            }
            let sel = SendMessageW(list, LVM_GETITEMSTATE, i, (LVIS_SELECTED | LVIS_DROPHILITED) as isize) as u32 & (LVIS_SELECTED | LVIS_DROPHILITED) != 0; // or a drag is over it
            let hot = ROWHOT.get() == i as isize;
            let focus = GetFocus() == list;
            let pill = rc(sc(CARD_X), r.top + sc(CARD_TOP), right - sc(CARD_X), r.bottom - sc(CARD_BOTTOM));
            let bg = match (sel, focus) {
                (true, true) => mix(listbg(), pal().accent, if hot { 0.26 } else { 0.20 }),
                (true, false) => mix(listbg(), pal().text, 0.10),
                _ if hot => mix(listbg(), pal().text, 0.055),
                _ => listbg(),
            };
            if clip == clipcue::COPY {
                // a copied file waiting to be pasted: a thin accent outline round the row
                fill(dc, pill, mix(listbg(), pal().accent, 0.55), sc(10));
                fill(dc, rc(pill.left + 1, pill.top + 1, pill.right - 1, pill.bottom - 1), bg, sc(10) - 2);
            } else if bg != listbg() { fill(dc, pill, bg, sc(10)); }
            if sel { fill(dc, rc(pill.left, pill.top + sc(8), pill.left + sc(3), pill.bottom - sc(8)), if focus { pal().accent } else { pal().dim }, sc(3)); }
            // columns from the header widths (left of the row = minus the horizontal scroll)
            let cw: Vec<i32> = (0..4).map(|k| SendMessageW(list, LVM_GETCOLUMNWIDTH, k, 0) as i32).collect();
            let x: Vec<i32> = (0..4).map(|k| r.left + cw[..k].iter().sum::<i32>()).collect();
            let himl = SendMessageW(list, LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0);
            let (mut iw, mut ih) = (0, 0);
            ImageList_GetIconSize(himl as _, &mut iw, &mut ih);
            if icon >= 0 && clip == clipcue::CUT { draw_dimmed(himl, icon, dc, x[0] + sc(16), (pill.top + pill.bottom - ih) / 2, iw, ih); } // a cut file waits half-faded, like in Explorer
            else if icon >= 0 { ImageList_Draw(himl as _, icon, dc, x[0] + sc(16), (pill.top + pill.bottom - ih) / 2, ILD_TRANSPARENT); }
            let (f_name, f_det) = list_fonts();
            SetBkMode(dc, TRANSPARENT as i32);
            let of = SelectObject(dc, f_name as HFONT);
            let p = Path::new(&name);
            let hit_of_search = p.is_absolute(); // search hits are absolute paths: the name column shows only the file name
            let shown = if drives { drive_text(&name, 0) } else {
                let raw = if hit_of_search { p.file_name().map_or(name.clone(), |n| n.to_string_lossy().into_owned()) } else { name.clone() };
                crate::shown_name(&raw, false)
            };
            if EDIT_ROW.get() == i as isize {
                let er = EDIT_RECT.get();
                let frame = rc(er.left - sc(5), er.top - sc(3), er.right + sc(5), er.bottom + sc(3));
                fill(dc, frame, pal().line, sc(5));
                fill(dc, rc(frame.left + 1, frame.top + 1, frame.right - 1, frame.bottom - 1), self::pill(), sc(4));
                fill(dc, rc(frame.left + 1, frame.bottom - sc(2), frame.right - 1, frame.bottom), pal().accent, sc(2));
            } else {
                text(dc, &shown, rc(x[0] + sc(16) + iw + sc(12), pill.top, x[1] - sc(8), pill.bottom), pal().text, DT_LEFT);
            }
            SelectObject(dc, f_det as HFONT);
            let dim = if sel { mix(pal().dim, pal().text, 0.45) } else { pal().dim };
            let details = if drives { drive_text(&name, 1) } else { friendly_date(time) };
            text(dc, &details, rc(x[1] + sc(10), pill.top, x[2] - sc(8), pill.bottom), dim, DT_LEFT);
            let kind = if drives { drive_text(&name, 2) } else { type_text(&name, is_dir) };
            text(dc, &kind, rc(x[2] + sc(10), pill.top, x[3] - sc(8), pill.bottom), dim, DT_LEFT | DT_PATH_ELLIPSIS);
            if drives || size != SIZE_UNKNOWN { // folders show their size once the background walk has found it
                let capacity = if drives { drive_text(&name, 3) } else { size_text(size) };
                text(dc, &capacity, rc(x[3] + sc(10), pill.top, x[3] + cw[3] - sc(14), pill.bottom), dim, DT_LEFT);
            }
            SelectObject(dc, of);
            CDRF_SKIPDEFAULT as isize
        }
        _ => CDRF_DODEFAULT as isize,
    }
}

/// The grouped view's pictures are padded by a DPI-scaled amount, so its image list follows the DPI. A new list
/// replaces the old one: the rows are marked to be asked for again.
unsafe fn resize_group_images() {
    let (himl, glist) = ST.with_borrow(|s| (s.ghiml, s.glist));
    let (mut cx, mut cy) = (0, 0);
    let (w, h) = (thumb(), thumb() + sc(GROUP_HEAD_PAD));
    if himl == 0 || ImageList_GetIconSize(himl as _, &mut cx, &mut cy) == 0 || (cx, cy) == (w, h) { return; }
    let new = crate::replace_normal_imagelist(glist, himl, w, h);
    ST.with_borrow_mut(|s| {
        s.ghiml = new;
        s.rows.iter_mut().for_each(|r| r.thumb = -2);
    });
    reset_thumbs();
}

/// Sizes the native group boxes so a heading row is one ROW_H tall in every state, folded or not, like the details
/// view's rows. The control's heading band is shorter than ROW_H; the difference is added as a blank bottom border
/// (`LVM_SETGROUPMETRICS`), which is the one group height knob the list view offers. It applies to every group, so an
/// unfolded group simply gets that much blank space under its last row; the border draws no line.
pub(crate) unsafe fn fit_group_metrics(list: HWND) {
    let mut band = 0;
    for b in 0..8usize {
        let mut g: LVGROUP = std::mem::zeroed();
        g.cbSize = size_of::<LVGROUP>() as u32;
        g.mask = LVGF_ITEMS;
        g.iGroupId = b as i32 + 1;
        if SendMessageW(list, LVM_GETGROUPINFO, b + 1, &mut g as *mut _ as isize) < 0 || g.cItems == 0 { continue; }
        let mut r: RECT = std::mem::zeroed();
        if SendMessageW(list, LVM_GETGROUPRECT, b + 1, &mut r as *mut _ as isize) == 0 { continue; }
        let mut ir = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
        if SendMessageW(list, LVM_GETITEMRECT, g.iFirstItem as usize, &mut ir as *mut _ as isize) != 0 && ir.top > r.top {
            band = ir.top - r.top;
            break;
        }
    }
    if band <= 0 { band = HDR_H.get(); }
    if band <= 0 { return; }
    HDR_H.set(band);
    let bg = listbg();
    let mut gm: LVGROUPMETRICS = std::mem::zeroed();
    gm.cbSize = size_of::<LVGROUPMETRICS>() as u32;
    gm.mask = LVGMF_BORDERSIZE | LVGMF_BORDERCOLOR;
    gm.Bottom = (sc(ROW_H) - band).max(0) as u32;
    (gm.crLeft, gm.crTop, gm.crRight, gm.crBottom) = (bg, bg, bg, bg);
    SendMessageW(list, LVM_SETGROUPMETRICS, 0, &gm as *const _ as isize);
}

/// The grouped icon view is the system list view with real groups; its date headings sit in a band at the top of each
/// group. Returns each present heading as (bucket, heading row rect, folded), reading the real layout from the list.
/// After `fit_group_metrics` every group, folded or not, is at least one ROW_H tall, so every heading row is ROW_H
/// tall too (never past the next heading or the bottom of the view).
unsafe fn icon_heading_bands(list: HWND) -> Vec<(usize, RECT, bool)> {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(list, &mut cr);
    let mut header_h = HDR_H.get();
    let fallback = if header_h > 0 { header_h } else { sc(26) };
    let mut found: Vec<(usize, i32, bool, i32)> = Vec::new(); // bucket, top, folded, band bottom
    for b in 0..8usize {
        let mut g: LVGROUP = std::mem::zeroed();
        g.cbSize = size_of::<LVGROUP>() as u32;
        g.mask = LVGF_STATE | LVGF_ITEMS;
        g.stateMask = LVGS_COLLAPSED;
        g.iGroupId = b as i32 + 1;
        if SendMessageW(list, LVM_GETGROUPINFO, b + 1, &mut g as *mut _ as isize) < 0 { continue; }
        let mut r: RECT = std::mem::zeroed();
        if SendMessageW(list, LVM_GETGROUPRECT, b + 1, &mut r as *mut _ as isize) == 0 { continue; }
        let folded = g.state & LVGS_COLLAPSED != 0;
        let mut item_top = None;
        if !folded && g.cItems > 0 {
            // an unfolded group's first item sits right under its heading: the gap is the heading band
            let mut ir = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
            if SendMessageW(list, LVM_GETITEMRECT, g.iFirstItem as usize, &mut ir as *mut _ as isize) != 0 && ir.bottom > ir.top && ir.top > r.top {
                item_top = Some(ir.top);
                header_h = ir.top - r.top;
            }
        }
        let bottom = item_top.unwrap_or(r.top + fallback);
        if bottom > r.top { found.push((b, r.top, folded, bottom)); }
    }
    if header_h <= 0 { header_h = sc(26); }
    HDR_H.set(header_h);
    // small icons have no blank strip above their first row, as the pictures do: the heading keeps to its own band
    heading_rows(found, columns_right(cr.right), cr.bottom, if viewmode::small() { header_h } else { sc(ROW_H) })
}

/// Builds the heading rows from the groups' boxes: `found` holds (bucket, group top, folded, band bottom) in any order.
/// Each row starts at its group's top and is one `row_h` tall, clamped by the next group and the view's bottom.
fn heading_rows(mut found: Vec<(usize, i32, bool, i32)>, right: i32, client_bottom: i32, row_h: i32) -> Vec<(usize, RECT, bool)> {
    found.sort_by_key(|f| f.1);
    let mut out = Vec::with_capacity(found.len());
    for i in 0..found.len() {
        let (b, top, folded, natural) = found[i];
        let limit = found.get(i + 1).map_or(client_bottom, |n| n.1).min(client_bottom);
        let bottom = (top + row_h).min(limit).max(natural.min(limit));
        if bottom > top { out.push((b, rc(0, top, right, bottom), folded)); }
    }
    out
}

/// Bucket of the date heading at client point (x, y) of the grouped icon list, if any.
unsafe fn heading_at(list: HWND, x: i32, y: i32) -> Option<usize> {
    icon_heading_bands(list).into_iter().find(|(_, band, _)| y >= band.top && y < band.bottom && x < band.right).map(|(b, _, _)| b)
}

/// Paints a date heading in one style for both views: a chevron (folded / unfolded), the title in the accent colour,
/// a hairline underneath and the soft hover tint; the chevron and title sit exactly like the details view's rows.
unsafe fn draw_group_heading(dc: HDC, area: RECT, title: &str, folded: bool, hot: bool) {
    let bg = listbg();
    let b = CreateSolidBrush(bg);
    FillRect(dc, &area, b);
    DeleteObject(b);
    if hot { fill(dc, area, mix(bg, pal().text, 0.055), 0); }
    SetBkMode(dc, TRANSPARENT as i32);
    let x0 = area.left + sc(14);
    let glyph = font(11, 400, winrust_common::style::icon_face()) as HFONT;
    let ofg = SelectObject(dc, glyph);
    text(dc, if folded { "\u{E76C}" } else { "\u{E70D}" }, rc(x0, area.top + sc(7).min((area.bottom - area.top - sc(23)).max(0)), x0 + sc(18), area.bottom), pal().dim, DT_LEFT);
    SelectObject(dc, ofg);
    DeleteObject(glyph);
    let of = SelectObject(dc, list_fonts().0 as HFONT);
    text(dc, title, rc(x0 + sc(20), area.top + sc(8).min((area.bottom - area.top - sc(22)).max(0)), area.right, area.bottom), pal().accent, DT_LEFT);
    SelectObject(dc, of);
    fill(dc, rc(area.left + sc(16), area.bottom - 1, area.right - sc(16), area.bottom), pal().line, 0);
}

/// Custom draw of the grouped icon list: the list paints groups and items; its date headings are painted over in the
/// same style as the details view's heading rows once the list is done.
unsafe fn grouped_icons_draw(lp: LPARAM) -> LRESULT {
    let cd = &*(lp as *const NMLVCUSTOMDRAW);
    match cd.nmcd.dwDrawStage {
        CDDS_PREPAINT => CDRF_NOTIFYPOSTPAINT as isize,
        CDDS_POSTPAINT => {
            let (list, dc) = (cd.nmcd.hdr.hwndFrom, cd.nmcd.hdc);
            let hot = HDRHOT.get();
            for (b, band, folded) in icon_heading_bands(list) {
                draw_group_heading(dc, band, bucket_name(b), folded, hot == b as isize);
            }
            CDRF_DODEFAULT as isize
        }
        _ => CDRF_DODEFAULT as isize,
    }
}

/// An image-list icon at about 45 % strength over what is already painted (the row's background).
unsafe fn draw_dimmed(himl: isize, icon: i32, dc: HDC, x: i32, y: i32, w: i32, h: i32) {
    let (mdc, bmp) = (CreateCompatibleDC(dc), CreateCompatibleBitmap(dc, w, h));
    let old = SelectObject(mdc, bmp);
    BitBlt(mdc, 0, 0, w, h, dc, x, y, SRCCOPY);
    ImageList_Draw(himl as _, icon, mdc, 0, 0, ILD_TRANSPARENT);
    let bf = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 115, AlphaFormat: 0 };
    AlphaBlend(dc, x, y, w, h, mdc, 0, 0, w, h, bf);
    SelectObject(mdc, old);
    DeleteObject(bmp);
    DeleteDC(mdc);
}

thread_local! {
    static COL_W: Cell<[i32; 3]> = const { Cell::new([0; 3]) }; // current widths of Date modified, Type, Size (0: not measured yet)
    static COL_MIN: Cell<[i32; 3]> = const { Cell::new([0; 3]) }; // their smallest widths: the header and the widest value must fit
    static COLDIM: Cell<Option<(usize, i32)>> = const { Cell::new(None) }; // divider drag: column and its left edge
}

/// Splits `total` px across three columns in proportion to `base`; the parts sum to `total` exactly.
fn share(base: [i32; 3], total: i32) -> [i32; 3] {
    let sum: i32 = base.iter().sum();
    if sum <= 0 || total <= 0 { return [0; 3]; }
    let mut out = base.map(|b| b * total / sum);
    let mut left = total - out.iter().sum::<i32>();
    for k in 0..3 {
        if left <= 0 { break; }
        out[k] += 1;
        left -= 1;
    }
    out
}

/// Column widths for a list `avail` px wide (`want` is never below `min`): Name keeps at least `min_name` while the
/// list has that much room and takes what the other three leave; the other three keep their current widths while
/// there is room, else shrink together toward their minimums (the header and widest value they must show), and
/// below that share what room is left. Rounding is settled so the four widths always sum to `avail`: the list
/// never gets a horizontal scrollbar.
fn column_widths(avail: i32, want: [i32; 3], min: [i32; 3], min_name: i32) -> [i32; 4] {
    let avail = avail.max(0);
    let sum: i32 = want.iter().sum();
    let (name, room) = if avail - sum >= min_name {
        (avail - sum, sum)
    } else if avail >= min_name {
        (min_name, avail - min_name)
    } else {
        (avail, 0)
    };
    let floor: i32 = min.iter().sum();
    let rest = if room >= sum {
        want
    } else if room >= floor {
        let spare = sum - floor;
        let take = room - floor;
        let mut r = [0i32; 3];
        for k in 0..3 {
            r[k] = min[k] + ((want[k] - min[k]) * take + spare / 2) / spare;
        }
        // rounding can leave the three a pixel over (or under) their room: move that pixel to a column with room
        let mut diff = room - r.iter().sum::<i32>();
        while diff != 0 {
            let step = diff.signum();
            let Some(k) = (0..3).find(|&k| if step > 0 { r[k] < want[k] } else { r[k] > min[k] }) else { break };
            r[k] += step;
            diff -= step;
        }
        r
    } else {
        share(min, room)
    };
    [name, rest[0], rest[1], rest[2]]
}

/// Name column takes what the other three leave, so the list never needs a horizontal scrollbar (Recycle Bin).
pub unsafe fn fit_columns(list: HWND) {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(list, &mut cr);
    let rest: i32 = (1..4).map(|k| SendMessageW(list, LVM_GETCOLUMNWIDTH, k, 0) as i32).sum();
    SendMessageW(list, LVM_SETCOLUMNWIDTH, 0, (cr.right - rest).max(sc(200)) as isize);
}

/// The list's client width already excludes the scrollbar. Leave the margin between it and the last divider.
fn columns_right(client_width: i32) -> i32 { (client_width - sc(LIST_MARGIN)).max(0) }

/// Fits the browser list's columns to its width: Name takes what the other three leave; the other three never get
/// narrower than the header and widest value they must show, and the user can make them wider by dragging.
pub unsafe fn fit_browser_columns(list: HWND) {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(list, &mut cr);
    if cr.right > 0 { fit_browser_columns_w(list, cr.right); }
}

unsafe fn fit_browser_columns_w(list: HWND, client_width: i32) {
    if client_width <= 0 { return; } // not sized yet: the columns wait for the first WM_SIZE
    let (mut want, mut min) = (COL_W.with(|c| c.get()), COL_MIN.with(|c| c.get()));
    if want == [0; 3] {
        want = [1, 2, 3].map(|k| SendMessageW(list, LVM_GETCOLUMNWIDTH, k, 0) as i32);
        min = want;
    }
    let widths = column_widths(columns_right(client_width), want, min, sc(200));
    let cur: [i32; 4] = [0, 1, 2, 3].map(|k| SendMessageW(list, LVM_GETCOLUMNWIDTH, k, 0) as i32);
    if widths == cur { return; }
    // all changed widths at once, then one complete repaint: a drag or a folder-size arrival never paints a column
    // beside an old layout or leaves an old divider line behind (that looked like ghosting on fast moves)
    SendMessageW(list, WM_SETREDRAW, 0, 0);
    for k in 0..4 {
        if widths[k] != cur[k] { SendMessageW(list, LVM_SETCOLUMNWIDTH, k, widths[k] as isize); }
    }
    SendMessageW(list, WM_SETREDRAW, 1, 0);
    let hdr = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
    if !hdr.is_null() { InvalidateRect(hdr, ptr::null(), 0); }
    InvalidateRect(list, ptr::null(), 0);
}

/// Column widths after the user drags the divider right of column `k` to `target` px. A column never goes below
/// its minimum; a growing column takes the room from the columns to its right, which stop at their minimums (the
/// divider stops there); a shrinking column gives the freed room to the column right of the divider. The four
/// widths keep summing to the list width. None = nothing changes.
fn resized(cur: [i32; 4], mins: [i32; 4], k: usize, target: i32) -> Option<[i32; 4]> {
    if k >= 3 { return None; }
    let old = cur[k];
    let new = target.max(mins[k]);
    if new == old { return None; }
    let mut next = cur;
    if new > old {
        let (mut need, mut taken) = (new - old, 0);
        for j in k + 1..4 {
            let t = need.min(next[j] - mins[j]);
            next[j] -= t;
            need -= t;
            taken += t;
        }
        if taken == 0 { return None; } // everything to the right is at its minimum
        next[k] += taken;
    } else {
        next[k] = new;
        next[k + 1] += old - new;
    }
    Some(next)
}

/// The list is wide enough for every column minimum, so the user can resize the columns.
unsafe fn columns_resizable(list: HWND) -> bool {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(list, &mut cr);
    let min = COL_MIN.with(|c| c.get());
    min != [0; 3] && columns_right(cr.right) >= sc(200) + min.iter().sum::<i32>()
}

/// Applies a divider drag on the list: column `k` goes to `target` px within the limits (see `resized`).
pub unsafe fn resize_column(list: HWND, k: usize, target: i32) {
    if k > 2 || !columns_resizable(list) { return; }
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(list, &mut cr);
    let min_name = sc(200);
    let (want, min) = (COL_W.with(|c| c.get()), COL_MIN.with(|c| c.get()));
    let cur = column_widths(columns_right(cr.right), want, min, min_name);
    let mins = [min_name, min[0], min[1], min[2]];
    if let Some(next) = resized(cur, mins, k, target) {
        COL_W.set([next[1], next[2], next[3]]);
        fit_browser_columns(list);
    }
}

/// Measures the header and the widest value of the Date modified, Type and Size columns: those widths are each
/// column's minimum, so a column never shrinks below the text it shows. With `keep` the widths the user dragged
/// stay (a sort, or a reload of the same folder); without it they fit the content again (another folder, another
/// style). Call after a load, a search, a sort, or a style / DPI change.
pub unsafe fn measure_columns(list: HWND, keep: bool) {
    let hdr = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
    if hdr.is_null() { return; }
    let dc = GetDC(list);
    let (f_reg, f_bold) = (list_fonts().1 as HFONT, font(13, 600, ui_face()) as HFONT); // the detail font is cached
    let search = searching();
    let drives = ST.with_borrow(|st| this_pc(&st.dir)) && !search;
    let sorted = if drives { 4 } else { SORT_COL.load(Relaxed).min(3) }; // This PC draws no sort arrow
    let mut min = [0i32; 3];
    for (k, m) in min.iter_mut().enumerate() {
        let i = k + 1;
        let mut buf = [0u16; 128];
        let mut it: HDITEMW = std::mem::zeroed();
        it.mask = HDI_TEXT;
        it.pszText = buf.as_mut_ptr();
        it.cchTextMax = 128;
        SendMessageW(hdr, HDM_GETITEMW, i, &mut it as *mut _ as isize);
        let mut label = wstr(buf.as_ptr());
        if sorted == i { label.push_str(if SORT_ASC.load(Relaxed) { "  \u{2191}" } else { "  \u{2193}" }); }
        let old = SelectObject(dc, if sorted == i { f_bold } else { f_reg } as HGDIOBJ);
        *m = label_width(dc, &label) + sc(22);
        SelectObject(dc, old);
    }
    let old = SelectObject(dc, f_reg as HGDIOBJ);
    let mut fit = |k: usize, s: &str, pad: i32| {
        let width = label_width(dc, s) + sc(pad);
        min[k] = min[k].max(width.min(sc(280)));
    };
    ST.with_borrow(|st| {
        for r in st.rows.iter().filter(|r| !r.hdr).take(2000) {
            if drives {
                fit(0, &drive_text(&r.name, 1), 18);
                fit(1, &drive_text(&r.name, 2), 18);
                fit(2, &drive_text(&r.name, 3), 24);
            } else {
                fit(0, &friendly_date(r.time), 18);
                let kind = if search && Path::new(&r.name).is_absolute() {
                    Path::new(&r.name).parent().map_or(String::new(), |p| p.to_string_lossy().into_owned())
                } else { type_text(&r.name, r.dir) };
                fit(1, &kind, 18);
                if r.size != SIZE_UNKNOWN { fit(2, &size_text(r.size), 24); }
            }
        }
    });
    SelectObject(dc, old);
    ReleaseDC(list, dc);
    DeleteObject(f_bold as HGDIOBJ);
    let prev = COL_W.with(|c| c.get());
    COL_MIN.set(min);
    COL_W.set(if keep { [prev[0].max(min[0]), prev[1].max(min[1]), prev[2].max(min[2])] } else { min });
    fit_browser_columns(list);
}

/// A folder size arrived from the background walk: widen the Size column (and its minimum) when the new value
/// needs more room than any value before it, so folder sizes are never cut off.
pub unsafe fn folder_size_fits(list: HWND, size: u64) {
    if list.is_null() || COL_MIN.with(|c| c.get()) == [0; 3] { return; }
    let dc = GetDC(list);
    let f = list_fonts().1 as HFONT; // the cached detail font: one of these arrives per folder
    let old = SelectObject(dc, f as HGDIOBJ);
    let width = (label_width(dc, &size_text(size)) + sc(24)).min(sc(280));
    SelectObject(dc, old);
    ReleaseDC(list, dc);
    let mut min = COL_MIN.with(|c| c.get());
    if width <= min[2] { return; }
    min[2] = width;
    let mut want = COL_W.with(|c| c.get());
    want[2] = want[2].max(width);
    COL_MIN.set(min);
    COL_W.set(want);
    fit_browser_columns(list);
}

/// This PC shows free and total space where a folder shows date and size.
pub fn drive_columns(list: HWND, drives: bool) {
    let date = t!("Дата изменения", "Date modified", ja: "更新日時", pt: "Data de modificação", zh: "修改日期", es: "Fecha de modificación", de: "Änderungsdatum", fr: "Date de modification", tr: "Değiştirilme tarihi", tw: "修改日期", uk: "Дата змінення");
    let free = t!("Свободно", "Free space", ja: "空き領域", pt: "Espaço livre", zh: "可用空间", tw: "可用空間", uk: "Вільно");
    let size = t!("Размер", "Size", ja: "サイズ", pt: "Tamanho", zh: "大小", es: "Tamaño", de: "Größe", fr: "Taille", tr: "Boyut", tw: "大小", ko: "크기", uk: "Розмір");
    let cap = t!("Ёмкость", "Capacity", ja: "容量", pt: "Capacidade", zh: "容量", tw: "容量", uk: "Місткість");
    for (i, txt) in [(1, if drives { free } else { date }), (3, if drives { cap } else { size })] {
        let mut text = w(txt);
        let col = LVCOLUMNW { mask: LVCF_TEXT, pszText: text.as_mut_ptr(), ..Default::default() };
        put(list, LVM_SETCOLUMNW, i, &col as *const _ as isize);
    }
}

/// True when the point (x, y) is inside list rectangle `r` or within `margin` pixels left of it.
fn in_list_area(r: RECT, x: i32, y: i32, margin: i32) -> bool {
    x >= r.left - margin && x < r.right && y >= r.top && y < r.bottom
}

/// True when a wheel message at the screen point in `lp` lies over the folder area: the list itself, its empty space
/// and its margins (the strip left of the list belongs to the parent window).
pub unsafe fn over_list_area(list: HWND, lp: LPARAM) -> bool {
    if list.is_null() { return false; }
    let mut r: RECT = std::mem::zeroed();
    if GetWindowRect(list, &mut r) == 0 { return false; }
    let margin = if desk() { 0 } else { sc(LIST_MARGIN) };
    in_list_area(r, lp as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32, margin)
}

/// A left press in the list margins (the gap left of the list and the strip right of the last column) is sent to the
/// list, so a drag from a margin selects rows the same way as a drag inside the list.
pub unsafe fn forward_margin_press(h: HWND, wp: WPARAM, lp: LPARAM) -> bool {
    let list = ST.with(|c| c.try_borrow().ok().map_or(ptr::null_mut(), |s| s.list));
    if list.is_null() { return false; }
    let mut pt = POINT { x: lp as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
    MapWindowPoints(h, list, &mut pt as *mut POINT, 1);
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(list, &mut cr);
    if pt.y < 0 || pt.y >= cr.bottom { return false; }
    let grid = grid_view(list);
    if !grid {
        // the header band beside the margins is not part of the row area
        let hdr: HWND = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
        if !hdr.is_null() {
            let mut hr: RECT = std::mem::zeroed();
            if GetWindowRect(hdr, &mut hr) != 0 && pt.y < hr.bottom - hr.top { return false; }
        }
    }
    if custom_rows(list) {
        if point_on_row(list, cr, pt) { return false; }
        start_margin_drag(list, pt);
        return true;
    }
    if grid {
        if point_on_grid(list, cr, pt) { return false; }
        start_margin_drag(list, pt);
        return true;
    }
    let left_margin = pt.x < 0;
    let right_margin = pt.x >= columns_right(cr.right) && pt.x < cr.right;
    if !left_margin && !right_margin { return false; }
    let l = (((pt.y & 0xFFFF) as isize) << 16) | ((pt.x & 0xFFFF) as isize);
    SendMessageW(list, WM_LBUTTONDOWN, wp | 1, l);
    true
}

struct Marquee {
    hwnd: HWND,
    start: POINT,
    cur: POINT,
    base: Vec<usize>,
    applied: Vec<bool>,
}

thread_local! {
    static MARQUEE: RefCell<Option<Marquee>> = const { RefCell::new(None) };
}

fn norm_rect(a: POINT, b: POINT) -> RECT {
    rc(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y))
}

/// True when the list paints its own detail row cards (details views, This PC; not thumbnails or grouped icons).
unsafe fn custom_rows(h: HWND) -> bool {
    ST.with(|c| c.try_borrow().ok().is_some_and(|s| s.main_list == h && (!s.thumbs || (this_pc(&s.dir) && !searching()))))
}

/// True when the list is the plain thumbnail grid (not details, This PC or the grouped icon list).
unsafe fn grid_view(h: HWND) -> bool {
    ST.with(|c| c.try_borrow().ok().is_some_and(|s| (searching() || !this_pc(&s.dir)) && !s.grouped_icons && s.thumbs && s.main_list == h))
}

/// The visible card of a detail row; the space around it is a margin.
fn card_rect(item: RECT, cr: RECT) -> RECT {
    rc(sc(CARD_X), item.top + sc(CARD_TOP), columns_right(cr.right) - sc(CARD_X), item.bottom - sc(CARD_BOTTOM))
}

/// The visible card of a thumbnail grid item; the space around it is a margin.
fn grid_card_rect(item: RECT) -> RECT {
    rc(item.left + sc(GRID_CARD_X), item.top + sc(GRID_CARD_TOP), item.right - sc(GRID_CARD_X), item.bottom - sc(GRID_CARD_BOTTOM))
}

/// True when the client point is on a detail row card, or on a date heading row (which is still a clickable row).
unsafe fn point_on_row(h: HWND, cr: RECT, pt: POINT) -> bool {
    if pt.y < 0 || pt.y >= cr.bottom { return false; }
    let mut ht: LVHITTESTINFO = std::mem::zeroed();
    ht.pt = pt;
    let i = SendMessageW(h, LVM_HITTEST, 0, &mut ht as *mut _ as isize);
    let Some(i) = usize::try_from(i).ok() else { return false };
    let hdr = ST.with(|c| c.try_borrow().ok().and_then(|s| s.rows.get(i).map(|r| r.hdr)).unwrap_or(false));
    if hdr { return pt.x >= 0 && pt.x < columns_right(cr.right); }
    let mut r = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    if SendMessageW(h, LVM_GETITEMRECT, i, &mut r as *mut _ as isize) == 0 { return false; }
    let card = card_rect(r, cr);
    pt.x >= card.left && pt.x < card.right && pt.y >= card.top && pt.y < card.bottom
}

/// True when the client point is on a thumbnail grid item card; the gaps between the cards are margins.
unsafe fn point_on_grid(h: HWND, cr: RECT, pt: POINT) -> bool {
    if pt.x < 0 || pt.y < 0 || pt.x >= cr.right || pt.y >= cr.bottom { return false; }
    let mut ht: LVHITTESTINFO = std::mem::zeroed();
    ht.pt = pt;
    let i = SendMessageW(h, LVM_HITTEST, 0, &mut ht as *mut _ as isize);
    let Some(i) = usize::try_from(i).ok() else { return false };
    let mut r = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    if SendMessageW(h, LVM_GETITEMRECT, i, &mut r as *mut _ as isize) == 0 { return false; }
    let card = grid_card_rect(r);
    pt.x >= card.left && pt.x < card.right && pt.y >= card.top && pt.y < card.bottom
}

fn marquee_rect_for(h: HWND) -> Option<RECT> {
    MARQUEE.with_borrow(|m| m.as_ref().filter(|m| m.hwnd == h).map(|m| norm_rect(m.start, m.cur)))
}

fn marquee_active(h: HWND) -> bool {
    MARQUEE.with_borrow(|m| m.as_ref().is_some_and(|m| m.hwnd == h))
}

unsafe fn invalidate_marquee(h: HWND, r: RECT) {
    if (r.right > r.left || r.bottom > r.top) && r.right >= r.left && r.bottom >= r.top {
        let d = RECT { left: r.left - 2, top: r.top - 2, right: r.right + 2, bottom: r.bottom + 2 };
        InvalidateRect(h, &d, 0);
        // the strip left of the list belongs to the main window: repaint the part of the box that lies in it
        let parent = GetParent(h);
        if !parent.is_null() {
            let mut o = POINT { x: 0, y: 0 };
            MapWindowPoints(h, parent, &mut o, 1);
            let mut m = r;
            MapWindowPoints(h, parent, &mut m as *mut RECT as *mut POINT, 2);
            let strip = rc(o.x - sc(LIST_MARGIN), m.top, o.x, m.bottom);
            let inter = rc(m.left.max(strip.left), m.top.max(strip.top), m.right.min(strip.right), m.bottom.min(strip.bottom));
            if inter.right > inter.left && inter.bottom > inter.top {
                let ir = RECT { left: inter.left - 2, top: inter.top - 2, right: inter.right + 2, bottom: inter.bottom + 2 };
                InvalidateRect(parent, &ir, 0);
            }
        }
    }
}

/// Starts a marquee drag from a margin of the details list. The press clears the old selection (Ctrl keeps and adds to
/// it), takes the mouse so the drag stays on the list, and lets the moves select the rows the box crosses.
pub unsafe fn start_margin_drag(list: HWND, pt: POINT) {
    if !(custom_rows(list) || grid_view(list)) || marquee_active(list) { return; }
    SetFocus(list);
    SetCapture(list);
    let ctrl = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL as i32) < 0;
    let n = ST.with(|c| c.try_borrow().map_or(0, |s| s.rows.len()));
    let mut applied = vec![false; n];
    let mut selected = vec![];
    if ctrl {
        let mut i = -1isize;
        loop {
            i = SendMessageW(list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
            let Some(u) = usize::try_from(i).ok() else { break };
            if u < n { applied[u] = true; selected.push(u); }
        }
    } else {
        let mut old = vec![];
        let mut i = -1isize;
        loop {
            i = SendMessageW(list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
            let Some(u) = usize::try_from(i).ok() else { break };
            old.push(u);
        }
        let mut it: LVITEMW = std::mem::zeroed();
        it.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
        SendMessageW(list, LVM_SETITEMSTATE, usize::MAX, &it as *const _ as isize);
        if custom_rows(list) { for u in old { redraw_row(list, u as isize); } }
    }
    let hot = ROWHOT.replace(-1);
    if hot >= 0 && custom_rows(list) { redraw_row(list, hot); }
    MARQUEE.with_borrow_mut(|m| *m = Some(Marquee { hwnd: list, start: pt, cur: pt, base: selected, applied }));
}

/// Moves the margin drag to `pt`: selects the rows whose cards the box crosses (plus the Ctrl base rows) and repaints
/// the old and new box regions.
unsafe fn move_margin_drag(h: HWND, pt: POINT) {
    let Some((start, old_cur, base)) = MARQUEE.with_borrow(|m| m.as_ref().filter(|m| m.hwnd == h).map(|m| (m.start, m.cur, m.base.clone()))) else { return };
    let old_r = norm_rect(start, old_cur);
    let new_r = norm_rect(start, pt);
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(h, &mut cr);
    let (n, hdrs) = ST.with(|c| c.try_borrow().map_or((0, vec![]), |s| (s.rows.len(), s.rows.iter().map(|r| r.hdr).collect::<Vec<_>>())));
    let mut wanted = vec![false; n];
    if n > 0 && grid_view(h) {
        let sp = SendMessageW(h, LVM_GETITEMSPACING, viewmode::small() as usize, 0) as u32;
        let (cx, cy) = ((sp & 0xFFFF) as i32, ((sp >> 16) & 0xFFFF) as i32);
        let mut r0 = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
        if cx > 0 && cy > 0 && SendMessageW(h, LVM_GETITEMRECT, 0, &mut r0 as *mut _ as isize) != 0 {
            let cols = ((cr.right / cx).max(1)) as usize;
            let slack = sc(8); // a card can sit a few pixels past its cell
            for i in 0..n {
                if hdrs.get(i).copied().unwrap_or(false) { continue; }
                let (col, row) = (i % cols, i / cols);
                let cell = rc(r0.left + col as i32 * cx, r0.top + row as i32 * cy, r0.left + (col as i32 + 1) * cx, r0.top + (row as i32 + 1) * cy);
                if cell.right < new_r.left - slack || cell.left > new_r.right + slack || cell.bottom < new_r.top - slack || cell.top > new_r.bottom + slack { continue; }
                let mut r = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
                if SendMessageW(h, LVM_GETITEMRECT, i, &mut r as *mut _ as isize) == 0 { continue; }
                let card = grid_card_rect(r);
                wanted[i] = card.right > new_r.left && card.left < new_r.right && card.bottom > new_r.top && card.top < new_r.bottom;
            }
        }
    } else if n > 0 {
        let (left, right) = (sc(CARD_X), columns_right(cr.right) - sc(CARD_X));
        let x_hit = new_r.left < right && new_r.right > left;
        if x_hit {
            let row_h = sc(DETAILS_ROW_H).max(1);
            let top_idx = (SendMessageW(h, LVM_GETTOPINDEX, 0, 0) as i32).max(0);
            let mut tr = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
            let top_top = if SendMessageW(h, LVM_GETITEMRECT, top_idx as usize, &mut tr as *mut _ as isize) != 0 { tr.top } else {
                let hdr: HWND = SendMessageW(h, LVM_GETHEADER, 0, 0) as HWND;
                let mut hr: RECT = std::mem::zeroed();
                if !hdr.is_null() && GetClientRect(hdr, &mut hr) != 0 { hr.bottom } else { 0 }
            };
            let i0 = (top_idx + (new_r.top - top_top) / row_h - 2).max(0) as usize;
            let i1 = ((top_idx + (new_r.bottom - top_top) / row_h + 2).max(0) as usize).min(n);
            for i in i0..i1 {
                if hdrs.get(i).copied().unwrap_or(false) { continue; }
                let y = top_top + (i as i32 - top_idx) * row_h;
                let (ctop, cbot) = (y + sc(CARD_TOP), y + row_h - sc(CARD_BOTTOM));
                wanted[i] = cbot > new_r.top && ctop < new_r.bottom;
            }
        }
    }
    for i in base { if let Some(want) = wanted.get_mut(i) { *want = true; } }
    // Rows outside today's box can have been selected by an earlier, larger box.
    let changed = MARQUEE.with_borrow_mut(|m| {
        let Some(m) = m.as_mut().filter(|m| m.hwnd == h) else { return Vec::new(); };
        m.applied.resize(n, false);
        m.applied.iter_mut().zip(wanted).enumerate().filter_map(|(i, (was, want))| {
            (std::mem::replace(was, want) != want).then_some((i, want))
        }).collect::<Vec<_>>()
    });
    for (i, want) in changed {
        let mut it: LVITEMW = std::mem::zeroed();
        it.stateMask = LVIS_SELECTED;
        it.state = if want { LVIS_SELECTED } else { 0 };
        SendMessageW(h, LVM_SETITEMSTATE, i, &it as *const _ as isize);
        if custom_rows(h) { redraw_row(h, i as isize); }
    }
    MARQUEE.with_borrow_mut(|m| if let Some(m) = m.as_mut() { if m.hwnd == h { m.cur = pt; } });
    let mut dirty = old_r;
    if new_r.right > new_r.left || new_r.bottom > new_r.top {
        if dirty.right <= dirty.left && dirty.bottom <= dirty.top { dirty = new_r; } else {
            dirty = rc(dirty.left.min(new_r.left), dirty.top.min(new_r.top), dirty.right.max(new_r.right), dirty.bottom.max(new_r.bottom));
        }
    }
    invalidate_marquee(h, dirty);
}


#[test]
fn shrinking_a_details_marquee_deselects_rows_outside_the_box() {
    unsafe {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES });
        let inst = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(ptr::null());
        let host = CreateWindowExW(0, w("STATIC").as_ptr(), ptr::null(), WS_POPUP, 0, 0, 360, 400, ptr::null_mut(), ptr::null_mut(), inst, ptr::null());
        assert!(!host.is_null());
        struct Window(HWND);
        impl Drop for Window { fn drop(&mut self) { unsafe { DestroyWindow(self.0); } } }
        let _host = Window(host);
        let list = CreateWindowExW(0, w("SysListView32").as_ptr(), ptr::null(), WS_CHILD | LVS_REPORT | LVS_OWNERDATA, 0, 0, 340, 380, host, ptr::null_mut(), inst, ptr::null());
        assert!(!list.is_null());
        col(list, 0, "Name", 250);
        put(list, LVM_SETITEMCOUNT, 8, 0);
        ST.with_borrow_mut(|s| {
            s.main_list = list;
            s.rows = (0..8).map(|i| row(i.to_string(), None)).collect();
        });
        let base = LVITEMW { state: LVIS_SELECTED, stateMask: LVIS_SELECTED, ..std::mem::zeroed() };
        put(list, LVM_SETITEMSTATE, 7, &base as *const _ as isize);
        let mut top: RECT = std::mem::zeroed();
        assert_ne!(put(list, LVM_GETITEMRECT, 0, &mut top as *mut _ as isize), 0);
        let start = POINT { x: 0, y: top.top + 1 };
        let mut applied = vec![false; 8];
        applied[7] = true;
        MARQUEE.with_borrow_mut(|m| *m = Some(Marquee { hwnd: list, start, cur: start, base: vec![7], applied }));
        let selected = || (0..8).filter(|&i| put(list, LVM_GETITEMSTATE, i, LVIS_SELECTED as isize) != 0).collect::<Vec<_>>();
        move_margin_drag(list, POINT { x: 200, y: top.top + sc(DETAILS_ROW_H) * 3 + sc(CARD_TOP) + 3 });
        assert_eq!(selected(), [0, 1, 2, 3, 7]);
        move_margin_drag(list, POINT { x: 200, y: top.top + sc(CARD_TOP) + 3 });
        assert_eq!(selected(), [0, 7]);
        move_margin_drag(list, POINT { x: 0, y: top.top + sc(DETAILS_ROW_H) });
        assert_eq!(selected(), [7]);
        MARQUEE.with_borrow_mut(|m| *m = None);
    }
}

/// Ends the margin drag: applies the last point, removes the box and releases the mouse capture.
unsafe fn finish_margin_drag(h: HWND, release: bool, pt: Option<POINT>) {
    if !marquee_active(h) { return; }
    if let Some(p) = pt { move_margin_drag(h, p); }
    if let Some(m) = MARQUEE.with_borrow_mut(|m| m.take()) {
        if m.hwnd == h { invalidate_marquee(h, norm_rect(m.start, m.cur)); }
    }
    if release && GetCapture() == h { ReleaseCapture(); }
}

/// Paints the drag box above the list: a translucent accent fill (the rows stay visible) and a crisp 1 px border,
/// clipped to `clip`.
unsafe fn draw_marquee(dc: HDC, clip: RECT, mut mr: RECT) {
    if mr.right == mr.left && mr.bottom > mr.top { mr.right += 1; } // a straight vertical drag still shows a 1 px box
    if mr.bottom == mr.top && mr.right > mr.left { mr.bottom += 1; }
    if mr.right <= mr.left || mr.bottom <= mr.top { return; }
    if mr.right <= clip.left || mr.left >= clip.right || mr.bottom <= clip.top || mr.top >= clip.bottom { return; }
    let saved = SaveDC(dc);
    IntersectClipRect(dc, clip.left, clip.top, clip.right, clip.bottom);
    let (w, h) = (mr.right - mr.left, mr.bottom - mr.top);
    let mdc = CreateCompatibleDC(dc);
    let bmp = CreateCompatibleBitmap(dc, w, h);
    let old = SelectObject(mdc, bmp);
    let b = CreateSolidBrush(pal().accent);
    FillRect(mdc, &rc(0, 0, w, h), b);
    DeleteObject(b);
    let bf = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 30, AlphaFormat: 0 };
    AlphaBlend(dc, mr.left, mr.top, w, h, mdc, 0, 0, w, h, bf);
    SelectObject(mdc, old);
    DeleteObject(bmp);
    DeleteDC(mdc);
    let line = mix(pal().accent, pal().text, 0.12);
    let t = sc(1).max(1);
    fill(dc, rc(mr.left, mr.top, mr.right, mr.top + t), line, 0);
    fill(dc, rc(mr.left, mr.bottom - t, mr.right, mr.bottom), line, 0);
    fill(dc, rc(mr.left, mr.top, mr.left + t, mr.bottom), line, 0);
    fill(dc, rc(mr.right - t, mr.top, mr.right, mr.bottom), line, 0);
    RestoreDC(dc, saved);
}

/// The list row under the pointer (-1: none), kept by the list's subclass.
pub fn row_hot() -> isize { ROWHOT.get() }

/// Repaints one row (hover moved on or off it).
unsafe fn redraw_row(list: HWND, i: isize) {
    if i < 0 { return; }
    let mut r = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
    if SendMessageW(list, LVM_GETITEMRECT, i as usize, &mut r as *mut _ as isize) != 0 {
        let mut cr: RECT = std::mem::zeroed();
        GetClientRect(list, &mut cr);
        InvalidateRect(list, &rc(0, r.top, cr.right, r.bottom), 0);
    }
}

/// Column header, drawn by hand: bar colour, white / dim title, a sort arrow on the sorted column. The header reports its
/// custom draw to its parent, the list, so the hook sits on the list.
unsafe extern "system" fn list_sub(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    if m == WM_PAINT && viewmode::small() { crate::listing::small_columns(h); } // a new size reset them some messages ago
    if matches!(m, LVM_SETITEMCOUNT | WM_NCHITTEST) && ST.with(|c| c.try_borrow().is_ok_and(|s| s.main_list == h || s.glist == h)) {
        if m == LVM_SETITEMCOUNT && marquee_active(h) { finish_margin_drag(h, true, None); }
        let result = DefSubclassProc(h, m, wp, lp);
        if m == LVM_SETITEMCOUNT {
            crate::listing::small_columns(h); // a new row count resets them
            if SendMessageW(h, LVM_GETVIEW, 0, 0) == LV_VIEW_DETAILS as isize { fit_browser_columns(h); } // the new row count may have added or removed the scrollbar
        } else if result == HTCLIENT as isize {
            // Margins do not belong to a row: they pass through to the window, which starts the margin drag or opens
            // the folder menu. The grouped icon view keeps the right margin only.
            let mut pt = POINT { x: lp as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
            ScreenToClient(h, &mut pt);
            let mut cr: RECT = std::mem::zeroed();
            GetClientRect(h, &mut cr);
            if custom_rows(h) {
                if !point_on_row(h, cr, pt) { return HTTRANSPARENT as isize; }
            } else if grid_view(h) {
                if !point_on_grid(h, cr, pt) { return HTTRANSPARENT as isize; }
            } else if pt.x >= columns_right(cr.right) { return HTTRANSPARENT as isize; }
        }
        return result;
    }
    if (m == WM_MOUSEMOVE || m == WM_LBUTTONUP || m == WM_CAPTURECHANGED) && marquee_active(h) {
        let pt = POINT { x: lp as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
        match m {
            WM_MOUSEMOVE => { move_margin_drag(h, pt); }
            WM_LBUTTONUP => { finish_margin_drag(h, true, Some(pt)); }
            _ => { finish_margin_drag(h, false, None); }
        }
        return 0;
    }
    if m == WM_ERASEBKGND && NAV_DRAG.get().is_some() {
        return 1; // LVS_EX_DOUBLEBUFFER paints the full background; skipping erase eliminates resize flicker
    }
    if m == WM_STYLECHANGING && wp == GWL_STYLE as usize && NAV_DRAG.get().is_some() {
        (*(lp as *mut STYLESTRUCT)).styleNew &= !WS_HSCROLL;
    }
    if m == WM_CTLCOLOREDIT {
        let dc = wp as HDC;
        SetTextColor(dc, pal().text);
        SetBkColor(dc, pill());
        if BRUSH.get() == 0 { BRUSH.set(CreateSolidBrush(pill()) as isize); }
        return BRUSH.get();
    }
    if m == WM_LBUTTONDOWN || m == WM_LBUTTONDBLCLK || m == WM_LBUTTONUP {
        // grouped icon view: a date heading (chevron, name or the rest of its band) folds its group on one click
        let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
        if ST.with(|c| c.try_borrow().is_ok_and(|st| st.grouped_icons && st.glist == h)) {
            if let Some(b) = heading_at(h, x, y) {
                if m == WM_LBUTTONDOWN { SetFocus(h); toggle_icon_group(h, b); }
                return 0; // the second press of a double click must not fold it back
            }
        }
        // touch double-taps in margins/gaps can still reach SysListView32; ignore if outside every card (#1292)
        if m == WM_LBUTTONDBLCLK {
            let mut cr: RECT = std::mem::zeroed();
            GetClientRect(h, &mut cr);
            let pt = POINT { x, y };
            let grouped = ST.with(|c| c.try_borrow().is_ok_and(|st| st.grouped_icons && st.glist == h));
            let miss = if custom_rows(h) {
                !point_on_row(h, cr, pt)
            } else if grid_view(h) {
                !point_on_grid(h, cr, pt)
            } else if grouped {
                let mut ht: LVHITTESTINFO = std::mem::zeroed();
                ht.pt = pt;
                SendMessageW(h, LVM_HITTEST, 0, &mut ht as *mut _ as isize) < 0
            } else {
                false
            };
            if miss { return 0; }
        }
    }
    if m == WM_MOUSEMOVE {
        // hover row for list_draw
        let mut ht: LVHITTESTINFO = std::mem::zeroed();
        let (mx, my) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
        let pt = POINT { x: mx, y: my };
        ht.pt = pt;
        let mut i = SendMessageW(h, LVM_HITTEST, 0, &mut ht as *mut _ as isize);
        if custom_rows(h) {
            let mut cr: RECT = std::mem::zeroed();
            GetClientRect(h, &mut cr);
            if !point_on_row(h, cr, pt) { i = -1; } // the space around the cards is margin, not a row
        }
        let old = ROWHOT.replace(i);
        let mut moved = old != i;
        if moved {
            redraw_row(h, old);
            redraw_row(h, i);
        }
        // date heading under the pointer in the grouped icon view (same soft highlight as the details headings)
        let hb = if ST.with(|c| c.try_borrow().is_ok_and(|st| st.grouped_icons && st.glist == h)) { heading_at(h, mx, my).map_or(-1, |b| b as isize) } else { -1 };
        if HDRHOT.replace(hb) != hb {
            moved = true;
            InvalidateRect(h, ptr::null(), 0);
        }
        if moved {
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
        }
    } else if m == WM_MOUSELEAVE {
        redraw_row(h, ROWHOT.replace(-1));
        if HDRHOT.replace(-1) != -1 { InvalidateRect(h, ptr::null(), 0); }
    } else if m == WM_SETFOCUS || m == WM_KILLFOCUS {
        InvalidateRect(h, ptr::null(), 0); // the selection is accent-coloured only while the list has the focus
    }
    if m == WM_NOTIFY {
        let nm = &*(lp as *const NMCUSTOMDRAW);
        let hdr = SendMessageW(h, LVM_GETHEADER, 0, 0) as HWND;
        if nm.hdr.hwndFrom == hdr && nm.hdr.code == NM_CUSTOMDRAW {
            return match nm.dwDrawStage {
                CDDS_PREPAINT => {
                    let b = CreateSolidBrush(pal().bg); // the bar behind the columns too
                    FillRect(nm.hdc, &nm.rc, b);
                    DeleteObject(b);
                    CDRF_NOTIFYITEMDRAW as isize
                }
                CDDS_ITEMPREPAINT => {
                    let (dc, r, i) = (nm.hdc, nm.rc, nm.dwItemSpec);
                    let b = CreateSolidBrush(pal().bg);
                    FillRect(dc, &r, b);
                    DeleteObject(b);
                    fill(dc, rc(r.right - 1, r.top + sc(8), r.right, r.bottom - sc(8)), pal().line, 0);
                    let mut buf = [0u16; 128];
                    let mut it: HDITEMW = std::mem::zeroed();
                    it.mask = HDI_TEXT;
                    it.pszText = buf.as_mut_ptr();
                    it.cchTextMax = 128;
                    SendMessageW(hdr, HDM_GETITEMW, i, &mut it as *mut _ as isize);
                    let drives = ST.with(|s| s.try_borrow().is_ok_and(|s| this_pc(&s.dir))) && !searching();
                    let sorted = !drives && SORT_COL.load(Relaxed) == i;
                    let arrow = if !sorted { "" } else if SORT_ASC.load(Relaxed) { "  \u{2191}" } else { "  \u{2193}" };
                    let f = font(13, if sorted { 600 } else { 400 }, ui_face()) as HFONT;
                    let of = SelectObject(dc, f);
                    SetBkMode(dc, TRANSPARENT as i32);
                    text(dc, &format!("{}{arrow}", wstr(buf.as_ptr())), rc(r.left + sc(10), r.top, r.right - sc(12), r.bottom), if sorted { pal().text } else { pal().dim }, DT_LEFT);
                    SelectObject(dc, of);
                    DeleteObject(f);
                    CDRF_SKIPDEFAULT as isize
                }
                _ => 0,
            };
        }
    }
    DefSubclassProc(h, m, wp, lp)
}

// ---------- layout and hit testing ----------

struct Layout { tabs: Vec<RECT>, close: Vec<RECT>, plus: RECT, back: RECT, fwd: RECT, up: RECT, reload: RECT, new: RECT, pill: RECT, search: RECT, view: RECT, side: RECT, more: RECT, cmds: Vec<RECT> }

fn rc(l: i32, t: i32, r: i32, b: i32) -> RECT { RECT { left: l, top: t, right: r, bottom: b } }

/// Width of the New button: glyph, the translated label and the drop-down chevron at the window DPI.
fn new_button_w() -> i32 {
    NEW_W.with(|c| {
        if c.get() > 0 { return c.get(); }
        let text_w = unsafe {
            let dc = GetDC(ptr::null_mut());
            let f = font(13, 400, ui_face()) as HFONT;
            let old = SelectObject(dc, f);
            let label = w(new_label());
            let mut sz: SIZE = std::mem::zeroed();
            GetTextExtentPoint32W(dc, label.as_ptr(), label.len() as i32 - 1, &mut sz);
            SelectObject(dc, old);
            DeleteObject(f);
            ReleaseDC(ptr::null_mut(), dc);
            sz.cx
        };
        let width = (text_w + sc(54)).max(sc(74));
        c.set(width);
        width
    })
}

fn layout(cw: i32, n: usize) -> Layout {
    let (ty0, ty1) = (sc(8), sc(36));
    let tw = ((cw - sc(12) * 2 - sc(36)) / n.max(1) as i32 - sc(4)).clamp(sc(90), sc(220));
    let tabs: Vec<RECT> = (0..n as i32).map(|i| { let l = sc(12) + i * (tw + sc(4)); rc(l, ty0, l + tw, ty1) }).collect();
    let close = tabs.iter().map(|t| rc(t.right - sc(26), (t.top + t.bottom) / 2 - sc(10), t.right - sc(6), (t.top + t.bottom) / 2 + sc(10))).collect();
    let px = tabs.last().map_or(sc(12), |t| t.right + sc(4));
    let plus = rc(px, ty0 + sc(2), px + sc(26), ty1 - sc(2));
    let (by0, by1, bs) = (sc(44), sc(80), sc(36));
    let btn = |i: i32| rc(sc(12) + i * (bs + sc(4)), by0, sc(12) + i * (bs + sc(4)) + bs, by1);
    // the right-hand buttons: the details pane toggle sits between View and the folder menu, so the address pill
    // (which ends where Search begins) gets shorter by its width
    let more = rc(cw - sc(12) - bs, by0, cw - sc(12), by1);
    let side = rc(more.left - sc(4) - bs, by0, more.left - sc(4), by1);
    let view = rc(side.left - sc(4) - bs, by0, side.left - sc(4), by1);
    let search = rc(view.left - sc(4) - bs, by0, view.left - sc(4), by1);
    let reload = btn(3);
    let (can_new, drives) = ST.with(|s| s.try_borrow().map_or((false, false), |s| (can_create(&s.dir), this_pc(&s.dir))));
    let new = if can_new { let l = reload.right + sc(6); rc(l, by0, l + new_button_w(), by1) } else { rc(0, 0, 0, 0) };
    let start = if can_new { new.right } else { reload.right } + sc(8);
    // command buttons only while the address pill keeps a usable width
    let cmds: Vec<RECT> = if cw >= sc(900) && !drives {
        (0..if cw >= sc(980) { CMD_GLYPHS.len() as i32 } else { 5 }).map(|i| { let l = start + i * (bs + sc(4)); rc(l, by0, l + bs, by1) }).collect()
    } else { vec![] };
    let pill = rc(cmds.last().map_or(start, |r| r.right + sc(8)), by0, search.left - sc(8), by1);
    Layout { tabs, close, plus, back: btn(0), fwd: btn(1), up: btn(2), reload, new, pill, search, view, side, more, cmds }
}

fn inside(r: &RECT, x: i32, y: i32) -> bool { x >= r.left && x < r.right && y >= r.top && y < r.bottom }

/// The tab under (x, y), the chrome's client coordinates: files dragged over the tabs go there.
pub unsafe fn tab_at(chrome: HWND, x: i32, y: i32) -> Option<usize> {
    let mut r: RECT = std::mem::zeroed();
    GetClientRect(chrome, &mut r);
    let n = ST.with(|c| c.try_borrow().map_or(1, |s| s.tabs.len()));
    layout(r.right, n).tabs.iter().position(|t| inside(t, x, y))
}

/// The gap between the tabs (0..=len) nearest to client x: where a dragged tab lands.
fn tab_gap(tabs: &[RECT], x: i32) -> usize {
    tabs.iter().position(|t| x < (t.left + t.right) / 2).unwrap_or(tabs.len())
}

/// The other explorer window under the screen point `sp` (None: empty desktop, another app, or this same window).
unsafe fn other_explorer_at(sp: POINT, own: HWND) -> HWND {
    let hit = WindowFromPoint(sp);
    if hit.is_null() { return ptr::null_mut(); }
    let root = GetAncestor(hit, GA_ROOT);
    if root.is_null() || root == own { return ptr::null_mut(); }
    let mut cls = [0u16; 32];
    let n = GetClassNameW(root, cls.as_mut_ptr(), cls.len() as i32).max(0) as usize;
    if String::from_utf16_lossy(&cls[..n.min(cls.len())]) == "RustExplorer" { root } else { ptr::null_mut() }
}

/// Tells another explorer window that a dragged tab is over it at screen point `sp`; Some(slot) = it accepted the drop.
unsafe fn send_tab_hover(target: HWND, sp: POINT) -> Option<usize> {
    if target.is_null() { return None; }
    let mut res = 0usize;
    let ok = SendMessageTimeoutW(target, WM_TAB_DRAG, sp.x as isize as usize, sp.y as isize, SMTO_ABORTIFHUNG, 500, &mut res) != 0 && res > 0;
    ok.then(|| res - 1)
}

unsafe fn send_tab_leave(target: HWND) {
    if target.is_null() { return; }
    let mut res = 0usize;
    let _ = SendMessageTimeoutW(target, WM_TAB_DRAG_LEAVE, 0, 0, SMTO_ABORTIFHUNG, 300, &mut res);
}

/// Hands `dir` to the other window `target`, to become its tab at `slot`; true when it took it.
unsafe fn send_tab_move(target: HWND, slot: usize, dir: &Path) -> bool {
    use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
    let text = format!("{slot}\0{}", dir.to_string_lossy());
    let wide: Vec<u16> = text.encode_utf16().collect();
    let c = COPYDATASTRUCT { dwData: TAB_MOVE_MAGIC, cbData: (wide.len() * 2) as u32, lpData: wide.as_ptr() as *mut _ };
    let mut res = 0usize;
    SendMessageTimeoutW(target, WM_COPYDATA, 0, &c as *const _ as isize, SMTO_ABORTIFHUNG, 3000, &mut res) != 0 && res == 1
}

/// Hover of a dragged tab from another explorer window: marks the gap in this window's tab bar (or the end when over the
/// list). Returns the insert slot, or None when the point is outside this window.
pub unsafe fn remote_tab_drag(h: HWND, sx: i32, sy: i32) -> Option<usize> {
    let (chrome, n) = ST.with_borrow(|st| (st.tab, st.tabs.len()));
    if chrome.is_null() { return None; }
    let mut wr: RECT = std::mem::zeroed();
    GetWindowRect(h, &mut wr);
    if sx < wr.left || sx >= wr.right || sy < wr.top || sy >= wr.bottom {
        clear_remote_tab_drag(h);
        return None;
    }
    let mut p = POINT { x: sx, y: sy };
    ScreenToClient(chrome, &mut p);
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(chrome, &mut cr);
    let slot = if p.y >= 0 && p.y < sc(40) { tab_gap(&layout(cr.right, n).tabs, p.x) } else { n };
    if REMOTE_HOVER.replace(Some(slot)) != Some(slot) { InvalidateRect(chrome, ptr::null(), 0); }
    Some(slot)
}

pub unsafe fn clear_remote_tab_drag(_h: HWND) {
    if REMOTE_HOVER.replace(None).is_some() {
        let chrome = ST.with_borrow(|st| st.tab);
        if !chrome.is_null() { InvalidateRect(chrome, ptr::null(), 0); }
    }
}

fn hit(l: &Layout, x: i32, y: i32) -> i32 {
    for (i, c) in l.close.iter().enumerate() { if inside(c, x, y) && l.tabs.len() > 1 { return CLOSE + i as i32; } }
    for (i, t) in l.tabs.iter().enumerate() { if inside(t, x, y) { return TAB + i as i32; } }
    for (k, r) in [(BACK, &l.back), (FWD, &l.fwd), (UP, &l.up), (RELOAD, &l.reload), (NEW, &l.new), (SEARCH, &l.search), (VIEW, &l.view), (SIDE, &l.side), (MORE, &l.more), (PLUS, &l.plus)] {
        if inside(r, x, y) { return k; }
    }
    for (i, r) in l.cmds.iter().enumerate() { if inside(r, x, y) { return CMD + i as i32; } }
    let sr = SCOPE_RECT.get();
    if (asking() || searching()) && sr.right > sr.left && inside(&sr, x, y) { return SCOPE; }
    NONE
}

/// Screen point under the New button: where its drop-down opens.
pub fn new_menu_anchor() -> Option<POINT> {
    let (chrome, n) = ST.with_borrow(|st| (st.tab, st.tabs.len()));
    if chrome.is_null() { return None; }
    unsafe {
        let mut wr: RECT = std::mem::zeroed();
        let mut cr: RECT = std::mem::zeroed();
        GetWindowRect(chrome, &mut wr);
        GetClientRect(chrome, &mut cr);
        let l = layout(cr.right, n);
        (l.new.right > l.new.left).then(|| POINT { x: wr.left + l.new.left, y: wr.bottom + sc(2) })
    }
}

/// Where the View button's menu opens.
pub fn view_menu_anchor() -> Option<POINT> {
    let (chrome, n) = ST.with_borrow(|st| (st.tab, st.tabs.len()));
    if chrome.is_null() { return None; }
    unsafe {
        let (mut wr, mut cr): (RECT, RECT) = (std::mem::zeroed(), std::mem::zeroed());
        GetWindowRect(chrome, &mut wr);
        GetClientRect(chrome, &mut cr);
        let v = layout(cr.right, n).view;
        (v.right > v.left).then(|| POINT { x: wr.left + v.left, y: wr.bottom + sc(2) })
    }
}

/// Puts the address box inside the pill.
pub fn place_edit(chrome: HWND) {
    unsafe {
        let Some((edit, dir)) = ST.with(|c| c.try_borrow().ok().map(|s| (s.edit, s.dir.clone()))) else { return };
        if edit.is_null() { return; }
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(chrome, &mut r);
        let p = layout(r.right, 1).pill;
        let eh = sc(20);
        let right_pad = if asking() || searching() {
            scope_chip_metrics(chrome, &dir).map_or(sc(16), |(_, w)| w + sc(16))
        } else {
            sc(16)
        };
        MoveWindow(edit, p.left + sc(40), (p.top + p.bottom - eh) / 2, (p.right - p.left - sc(40) - right_pad).max(0), eh, 1);
        if GetFocus() != edit { ShowWindow(edit, SW_HIDE); } // the path parts are painted instead until the pill is clicked
    }
}

// ---------- painting ----------

/// GDI+ for anti-aliased rounded shapes (started once in main); fill() falls back to plain GDI without it.
pub fn gdiplus_start() {
    use windows_sys::Win32::Graphics::GdiPlus::{GdiplusStartup, GdiplusStartupInput};
    unsafe {
        let (mut tok, mut inp): (usize, GdiplusStartupInput) = (0, std::mem::zeroed());
        inp.GdiplusVersion = 1;
        GdiplusStartup(&mut tok, &inp, ptr::null_mut());
    }
}

/// Fills `r` (right / bottom exclusive) in `c`; `rad` > 0 rounds the corners (rad = corner diameter), anti-aliased.
pub(crate) unsafe fn fill(dc: HDC, r: RECT, c: u32, rad: i32) {
    let rad = if winrust_common::style::style().square() { 0 } else { rad };
    use windows_sys::Win32::Graphics::GdiPlus::*;
    let (wd, ht) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
    if wd <= 0.0 || ht <= 0.0 { return; }
    let mut g: *mut GpGraphics = ptr::null_mut();
    if rad <= 0 || GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() {
        let b = CreateSolidBrush(c);
        if rad <= 0 {
            FillRect(dc, &r, b);
        } else {
            let (ob, op) = (SelectObject(dc, b), SelectObject(dc, GetStockObject(NULL_PEN)));
            RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, rad, rad);
            SelectObject(dc, ob);
            SelectObject(dc, op);
        }
        DeleteObject(b);
        return;
    }
    GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
    GdipSetPixelOffsetMode(g, PixelOffsetModeHalf); // pixel i spans [i, i+1): straight edges stay crisp
    let (x, y, d) = (r.left as f32, r.top as f32, (rad as f32).min(wd).min(ht));
    let mut path: *mut GpPath = ptr::null_mut();
    GdipCreatePath(FillModeAlternate, &mut path);
    GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(path, x + wd - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(path, x + wd - d, y + ht - d, d, d, 0.0, 90.0);
    GdipAddPathArc(path, x, y + ht - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(path);
    let mut br: *mut GpSolidFill = ptr::null_mut();
    GdipCreateSolidFill(0xFF00_0000 | (c & 255) << 16 | (c & 0xFF00) | (c >> 16 & 255), &mut br); // COLORREF -> ARGB
    GdipFillPath(g, br as *mut GpBrush, path);
    GdipDeleteBrush(br as *mut GpBrush);
    GdipDeletePath(path);
    GdipDeleteGraphics(g);
}

pub(crate) unsafe fn text(dc: HDC, s: &str, mut r: RECT, c: u32, flags: u32) {
    SetTextColor(dc, c);
    DrawTextW(dc, w(s).as_ptr(), -1, &mut r, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
}

/// A rounded highlight that eases in on hover and flashes in the accent colour on click; `base` is what it sits on.
pub(crate) unsafe fn glow(dc: HDC, key: i32, r: RECT, base: u32, to: u32, rad: i32, on: bool) {
    let (t, p) = (hv(key, on), press_t(key));
    if t > 0.01 || p > 0.0 { fill(dc, r, mix(mix(base, to, t), pal().accent, 0.45 * p), rad); }
}

unsafe fn paint_chrome(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let wdc = BeginPaint(hwnd, &mut ps);
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut cr);
    // everything painting needs from the window state, copied out so nothing is borrowed while drawing
    let snap = ST.with(|c| c.try_borrow().ok().map(|s| (s.tabs.iter().map(|t| label(&t.dir)).collect::<Vec<_>>(), s.active, s.hist.pos > 0, s.hist.pos + 1 < s.hist.v.len(), s.thumbs, s.edit, s.dir.clone())));
    let Some((labels, active, can_back, can_fwd, thumbs, edit, dir)) = snap else { EndPaint(hwnd, &ps); return };
    BUSY.set(false);
    let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, cr.right, cr.bottom));
    let old = SelectObject(dc, bmp);
    let bg = CreateSolidBrush(pal().bg);
    FillRect(dc, &cr, bg);
    DeleteObject(bg);
    winrust_common::style::backdrop(dc, cr, sc(100) as f32 / 100.0);
    SetBkMode(dc, TRANSPARENT as i32);
    let l = layout(cr.right, labels.len());
    let hot = HOT.get();
    let (f_txt, f_glyph, f_small, f_chip) = (font(13, 400, ui_face()) as HFONT, font(16, 400, winrust_common::style::icon_face()) as HFONT, font(12, 400, winrust_common::style::icon_face()) as HFONT, font(12, 400, ui_face()) as HFONT);
    let of = SelectObject(dc, f_txt);

    // tabs
    let drag = TABDRAG.get().filter(|d| d.moved);
    for (i, t) in l.tabs.iter().enumerate() {
        let on = i == active;
        let (th, ta) = (hv(TAB + i as i32, hot == TAB + i as i32 || hot == CLOSE + i as i32), hv(1000 + i as i32, on));
        let p = press_t(TAB + i as i32);
        let base = mix(mix(mix(pal().bg, pal().hover, th), pal().active, ta), pal().accent, 0.35 * p);
        let (picked, pulled) = drag.map_or((false, false), |d| (d.from == i, d.from == i && d.outside && (l.tabs.len() > 1 || !d.target.is_null())));
        // the dragged tab is dimmed in its old place (or lit while it is being pulled out into a new window)
        fill(dc, *t, if pulled { mix(base, pal().accent, 0.45) } else if picked { mix(base, pal().bg, 0.55) } else { base }, sc(8));
        if ta > 0.01 { fill(dc, rc(t.left + (t.right - t.left) / 2 - sc(12), t.bottom - sc(3), t.left + (t.right - t.left) / 2 + sc(12), t.bottom), mix(pal().active, pal().accent, ta), sc(3)); }
        SelectObject(dc, f_txt);
        text(dc, &labels[i], rc(t.left + sc(14), t.top, t.right - sc(if labels.len() > 1 { 30 } else { 10 }), t.bottom), mix(pal().dim, pal().text, ta.max(th)), DT_LEFT);
        if labels.len() > 1 && (on || th > 0.05) {
            let c = l.close[i];
            glow(dc, CLOSE + i as i32, c, mix(pal().bg, pal().active, ta), pal().hover, sc(6), hot == CLOSE + i as i32);
            SelectObject(dc, f_small);
            text(dc, "\u{E711}", c, mix(pal().dim, pal().text, if hot == CLOSE + i as i32 { 1.0 } else { 0.4 }), DT_CENTER);
        }
    }
    // where a dragged tab would land: the halo in that gap (also while a tab from another explorer is over this window),
    // and a ghost of a locally dragged tab following the pointer
    let local = drag.filter(|d| !d.outside && l.tabs.len() > 1);
    if let Some(slot) = local.map(|d| d.slot).or(REMOTE_HOVER.get()) {
        let n = l.tabs.len();
        let gx = if slot == 0 {
            l.tabs.first().map_or(sc(12), |t| t.left - sc(2))
        } else if slot >= n {
            l.tabs.last().map_or(sc(12), |t| t.right + sc(2))
        } else {
            l.tabs[slot].left - sc(2)
        };
        fill(dc, rc(gx - sc(5), sc(12), gx + sc(5), sc(32)), mix(pal().bg, pal().accent, 0.28), sc(5));
    }
    if let Some(d) = local {
        if let Some(from_t) = l.tabs.get(d.from) {
            let gw = (from_t.right - from_t.left).clamp(sc(76), sc(180));
            let gl = (d.x - gw / 2).clamp(sc(8), (cr.right - sc(8) - gw).max(sc(8)));
            let g = rc(gl, sc(11), gl + gw, sc(33));
            fill(dc, g, pal().accent, sc(8));
            fill(dc, rc(g.left + 1, g.top + 1, g.right - 1, g.bottom - 1), mix(pal().active, pal().accent, 0.10), sc(7));
            SelectObject(dc, f_txt);
            text(dc, &labels[d.from], rc(g.left + sc(10), g.top, g.right - sc(10), g.bottom), pal().text, DT_LEFT);
        }
    }
    glow(dc, PLUS, l.plus, pal().bg, pal().hover, sc(6), hot == PLUS);
    SelectObject(dc, f_small);
    text(dc, "\u{E710}", l.plus, pal().dim, DT_CENTER);

    // toolbar buttons
    SelectObject(dc, f_glyph);
    for (k, r, g, enabled) in [(BACK, l.back, "\u{E72B}", can_back), (FWD, l.fwd, "\u{E72A}", can_fwd), (UP, l.up, "\u{E74A}", true), (RELOAD, l.reload, "\u{E72C}", true), (SEARCH, l.search, "\u{E721}", true), (VIEW, l.view, if thumbs { "\u{E80A}" } else { "\u{E8FD}" }, true), (MORE, l.more, "\u{E712}", true)] {
        if enabled { glow(dc, k, r, pal().bg, pal().hover, sc(8), hot == k); }
        text(dc, g, r, if enabled { pal().text } else { off() }, DT_CENTER);
    }
    // the details pane toggle: lit while the pane is shown
    let side_on = crate::details::enabled();
    let side_base = if side_on { mix(pal().bg, pal().accent, 0.16) } else { pal().bg };
    if side_on { fill(dc, l.side, side_base, sc(8)); }
    glow(dc, SIDE, l.side, side_base, pal().hover, sc(8), hot == SIDE);
    text(dc, "\u{E946}", l.side, if side_on { pal().accent } else { pal().text }, DT_CENTER);

    // New button with its drop-down chevron
    if l.new.right > l.new.left {
        glow(dc, NEW, l.new, pal().bg, pal().hover, sc(8), hot == NEW);
        SelectObject(dc, f_glyph);
        text(dc, "\u{E710}", rc(l.new.left + sc(10), l.new.top, l.new.left + sc(26), l.new.bottom), pal().text, DT_CENTER);
        SelectObject(dc, f_txt);
        text(dc, new_label(), rc(l.new.left + sc(30), l.new.top, l.new.right - sc(20), l.new.bottom), pal().text, DT_LEFT);
        SelectObject(dc, f_small);
        text(dc, "\u{E70D}", rc(l.new.right - sc(20), l.new.top, l.new.right - sc(6), l.new.bottom), pal().dim, DT_CENTER);
        SelectObject(dc, f_glyph);
    }

    for (i, r) in l.cmds.iter().enumerate() {
        glow(dc, CMD + i as i32, *r, pal().bg, pal().hover, sc(8), hot == CMD + i as i32);
        text(dc, CMD_GLYPHS[i], *r, pal().text, DT_CENTER);
    }

    // address pill: accent outline while it is being edited
    let focused = !edit.is_null() && GetFocus() == edit;
    let f = hv(2000, focused);
    fill(dc, l.pill, mix(pal().line, pal().accent, f), sc(18));
    fill(dc, rc(l.pill.left + 1, l.pill.top + 1, l.pill.right - 1, l.pill.bottom - 1), pill(), sc(17));
    SelectObject(dc, f_glyph);
    let searching = SEARCHING.with_borrow(|s| s.clone());
    text(dc, if searching.is_some() || asking() { "\u{E721}" } else { "\u{E838}" }, rc(l.pill.left + sc(10), l.pill.top, l.pill.left + sc(38), l.pill.bottom), mix(pal().dim, pal().accent, f), DT_CENTER);
    let sr = if let Some((chip_label, chip_w)) = scope_chip_metrics(hwnd, &dir) {
        let sr = rc((l.pill.right - sc(6) - chip_w).max(l.pill.left + sc(44)), l.pill.top + sc(5), l.pill.right - sc(6), l.pill.bottom - sc(5));
        SCOPE_RECT.set(sr);
        let chip_base = mix(pill(), pal().text, 0.08);
        fill(dc, sr, chip_base, sc(8));
        glow(dc, SCOPE, sr, chip_base, pal().hover, sc(8), hot == SCOPE);
        SelectObject(dc, f_chip);
        text(dc, &chip_label, sr, if hot == SCOPE { pal().text } else { pal().accent }, DT_CENTER);
        sr
    } else {
        let empty = rc(0, 0, 0, 0);
        SCOPE_RECT.set(empty);
        empty
    };
    // not being edited: the path as clickable parts, like Windows 11 Explorer ("C: > Users > me"); the edit box is hidden
    let mut crumbs = vec![];
    if !focused {
        let (x0, x1) = (l.pill.left + sc(40), if sr.right > sr.left { sr.left - sc(8) } else { l.pill.right - sc(12) });
        let (t, b) = (l.pill.top + sc(5), l.pill.bottom - sc(5));
        if let Some(q) = &searching {
            SelectObject(dc, f_txt);
            text(dc, &format!("Results for \u{201C}{q}\u{201D}"), rc(x0 + sc(6), l.pill.top, x1.max(x0 + sc(6)), l.pill.bottom), pal().accent, DT_LEFT);
        } else {
            let parts = crumbs_of(&dir);
            let width = |s: &str| { let mut r = rc(0, 0, 0, 0); DrawTextW(dc, w(s).as_ptr(), -1, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX); r.right + sc(16) };
            let chev = sc(18);
            SelectObject(dc, f_txt);
            let ws: Vec<i32> = parts.iter().map(|p| width(&p.0)).collect();
            // too long: drop parts from the left; a "..." part then opens the last one dropped
            let mut first = 0;
            while first + 1 < parts.len() && ws[first..].iter().sum::<i32>() + chev * (parts.len() - first) as i32 + width("\u{2026}") > x1 - x0 { first += 1; }
            let mut shown: Vec<(String, PathBuf, i32)> = vec![];
            if first > 0 { shown.push(("\u{2026}".into(), parts[first - 1].1.clone(), width("\u{2026}"))); }
            shown.extend(parts[first..].iter().zip(&ws[first..]).map(|(p, &wd)| (p.0.clone(), p.1.clone(), wd)));
            let mut x = x0;
            let last = shown.len().saturating_sub(1);
            for (i, (label, path, wd)) in shown.into_iter().enumerate() {
                let r = rc(x, t, (x + wd).min(x1), b);
                glow(dc, CRUMB + i as i32, r, pill(), pal().hover, sc(8), hot == CRUMB + i as i32);
                SelectObject(dc, f_txt);
                text(dc, &label, r, if i == last { pal().text } else { mix(pal().dim, pal().text, if hot == CRUMB + i as i32 { 1.0 } else { 0.35 }) }, DT_CENTER);
                crumbs.push((r, path));
                x = r.right;
                if i < last {
                    SelectObject(dc, f_small);
                    text(dc, "\u{E76C}", rc(x, t, x + chev, b), mix(pal().dim, pill(), 0.3), DT_CENTER);
                    x += chev;
                }
            }
        }
    }
    CRUMBS.set(crumbs);

    fill(dc, rc(0, cr.bottom - 1, cr.right, cr.bottom), pal().line, 0); // hairline under the chrome
    BitBlt(wdc, 0, 0, cr.right, cr.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, of);
    for f in [f_txt, f_glyph, f_small, f_chip] { DeleteObject(f); }
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    if BUSY.get() { SetTimer(hwnd, 4, 16, None); } else { KillTimer(hwnd, 4); }
    EndPaint(hwnd, &ps);
}

/// Item / selection counts and the sort order, along the bottom edge.
pub unsafe fn paint_status(h: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let dc = BeginPaint(h, &mut ps);
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(h, &mut cr);
    // The window paints the left margin. The list and its header paint the right one, before the scrollbar.
    let (top, bottom) = (sc(CHROME_H), cr.bottom - sc(STATUS_H));
    let nav = NAVWND.get() as HWND;
    let mut nw = if cr.right > sc(760) { sc(clamp_nav_w(nav_w_vis().round() as i32, cr.right, SCALE.get())) } else { 0 };
    if !nav.is_null() {
        let mut nr: RECT = std::mem::zeroed();
        if GetWindowRect(nav, &mut nr) != 0 {
            let mut p = POINT { x: nr.right, y: 0 };
            ScreenToClient(h, &mut p);
            nw = p.x.max(0);
        }
    }
    if bottom > top {
        let right = nw + sc(LIST_MARGIN);
        fill(dc, rc(nw, top, right, bottom), listbg(), 0);
        let list = ST.with(|c| c.try_borrow().ok().map_or(ptr::null_mut(), |s| s.list));
        let hdr: HWND = if list.is_null() { ptr::null_mut() } else { SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND };
        let mut hr: RECT = std::mem::zeroed();
        if !hdr.is_null() && IsWindowVisible(hdr) != 0 && GetClientRect(hdr, &mut hr) != 0 && hr.bottom > 0 {
            let hg = rc(nw, top, right, (top + hr.bottom).min(bottom));
            fill(dc, hg, pal().bg, 0);
            winrust_common::style::backdrop(dc, hg, sc(100) as f32 / 100.0);
        }
        // the drag box of a margin drag also covers the margin strip between the pane and the list
        if let Some(mr) = marquee_rect_for(list) {
            let mut m = mr;
            MapWindowPoints(list, h, &mut m as *mut RECT as *mut POINT, 2);
            draw_marquee(dc, rc(nw, top, right, bottom), m);
        }
    }

    let strip = rc(0, cr.bottom - sc(STATUS_H), cr.right, cr.bottom);
    let bg = CreateSolidBrush(pal().bg);
    FillRect(dc, &strip, bg);
    DeleteObject(bg);
    winrust_common::style::backdrop(dc, strip, sc(100) as f32 / 100.0);
    fill(dc, rc(0, strip.top, cr.right, strip.top + 1), pal().line, 0); // hairline above the status line
    let snap = ST.with(|c| {
        c.try_borrow().ok().map(|s| {
            // selected count and the total size of the selected files
            let (mut n, mut bytes, mut i) = (0usize, 0u64, -1isize);
            loop {
                i = SendMessageW(s.list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
                let Some(r) = usize::try_from(i).ok().and_then(|i| s.rows.get(i)) else { break };
                if r.hdr { continue; }
                n += 1;
                if r.size != SIZE_UNKNOWN { bytes += r.size; } // folders count once their size is known
            }
            let total = s.rows.iter().filter(|r| !r.hdr).count() + s.hidden.iter().map(Vec::len).sum::<usize>();
            (total, n, bytes, this_pc(&s.dir) && !searching())
        })
    });
    if let Some((n, sel, bytes, drives)) = snap {
        let selected = |s: usize| tf!("выбрано: {}", "{} selected", ja: "{} 個選択", pt: "{} selecionado(s)", zh: "已选择 {} 项", es: "{} seleccionados", de: "{} ausgewählt", fr: "{} élément(s) sélectionné(s)", tr: "{} seçili", tw: "已選取 {} 個項目", uk: "вибрано: {}", s);
        let left = match (sel, bytes) {
            (0, _) => items_text(n),
            (s, 0) => format!("{}  \u{00B7}  {}", items_text(n), selected(s)),
            (s, b) => format!("{}  \u{00B7}  {}  \u{00B7}  {}", items_text(n), selected(s), size_text(b)),
        };
        let left = crate::jobs::status_text().unwrap_or(left); // a copy, packing or unpacking in progress
        let by = [
            t!("Имя", "Name", ja: "名前", pt: "Nome", zh: "名称", es: "Nombre", fr: "Nom", tr: "Ad", tw: "名稱", ko: "이름", uk: "Ім'я"),
            t!("Дата", "Date", ja: "日付", pt: "Data", zh: "日期", es: "Fecha", de: "Datum", tr: "Tarih", tw: "日期", ko: "날짜", uk: "Дата"),
            t!("Тип", "Type", ja: "種類", pt: "Tipo", zh: "类型", es: "Tipo", de: "Typ", tr: "Tür", tw: "類型", ko: "유형", uk: "Тип"),
            t!("Размер", "Size", ja: "サイズ", pt: "Tamanho", zh: "大小", es: "Tamaño", de: "Größe", fr: "Taille", tr: "Boyut", tw: "大小", ko: "크기", uk: "Розмір"),
        ][SORT_COL.load(Relaxed).min(3)];
        let right = format!("{by} {}", if SORT_ASC.load(Relaxed) { "\u{2191}" } else { "\u{2193}" });
        let f = font(12, 400, ui_face()) as HFONT;
        let of = SelectObject(dc, f);
        SetBkMode(dc, TRANSPARENT as i32);
        text(dc, &left, rc(strip.left + sc(14), strip.top, strip.right / 2, strip.bottom), pal().dim, DT_LEFT);
        if !drives {
            text(dc, &right, rc(strip.right / 2, strip.top, strip.right - sc(14), strip.bottom), pal().dim, DT_RIGHT);
        }
        SelectObject(dc, of);
        DeleteObject(f);
    }
    EndPaint(h, &ps);
}

pub unsafe fn status_dirty(h: HWND) {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(h, &mut cr);
    let strip = rc(0, cr.bottom - sc(STATUS_H), cr.right, cr.bottom);
    InvalidateRect(h, &strip, 0);
}

// ---------- toolbar tooltips ----------

const TIP_TIMER: usize = 5;
const TIP_DELAY: u32 = 450; // how long the pointer rests on a button before its tooltip shows
const TIP_GAP: i32 = 6;

/// Tooltip text of a toolbar element ("" = none), so every button says what it does.
fn tip_text(k: i32) -> &'static str {
    match k {
        BACK => t!("Назад", "Back", ja: "戻る", pt: "Voltar", zh: "后退", es: "Atrás", de: "Zurück", fr: "Précédent", tr: "Geri", tw: "上一頁", uk: "Назад"),
        FWD => t!("Вперёд", "Forward", ja: "進む", pt: "Avançar", zh: "前进", es: "Adelante", de: "Vorwärts", fr: "Suivant", tr: "İleri", tw: "下一頁", uk: "Уперед"),
        UP => t!("Вверх", "Up", ja: "上へ", pt: "Acima", zh: "向上一级", es: "Subir", de: "Nach oben", fr: "Monter", tr: "Yukarı", tw: "上一層", uk: "Угору"),
        RELOAD => t!("Обновить", "Refresh", ja: "最新の情報に更新", pt: "Atualizar", zh: "刷新", es: "Actualizar", de: "Aktualisieren", fr: "Actualiser", tr: "Yenile", tw: "重新整理", uk: "Оновити"),
        NEW => new_label(),
        SEARCH => t!("Поиск", "Search", ja: "検索", pt: "Pesquisar", zh: "搜索", es: "Buscar", de: "Suchen", fr: "Rechercher", tr: "Ara", tw: "搜尋", uk: "Пошук"),
        VIEW => viewmode::title(),
        MORE => t!("Меню папки", "Folder menu", ja: "フォルダー メニュー", pt: "Menu da pasta", zh: "文件夹菜单", es: "Menú de carpeta", de: "Ordner-Menü", fr: "Menu du dossier", tr: "Klasör menüsü", tw: "資料夾功能表", uk: "Меню теки"),
        SCOPE => t!("Область поиска (нажмите для смены)", "Search scope (click to switch)", ja: "検索範囲（クリックして切替）", pt: "Escopo da pesquisa (clique para alternar)", zh: "搜索范围（点击切换）", es: "Ámbito de búsqueda (clic para cambiar)", de: "Suchbereich (Klick zum Wechseln)", fr: "Portée de recherche (cliquer pour changer)", tr: "Arama kapsamı (değiştirmek için tıkla)", tw: "搜尋範圍（按一下即可切換）", ko: "검색 범위 (클릭하여 전환)", uk: "Область пошуку (натисніть для зміни)"),
        SIDE => t!("Панель сведений", "Details pane", ja: "詳細ウィンドウ", pt: "Painel de detalhes", zh: "详细信息窗格", es: "Panel de detalles", de: "Detailbereich", fr: "Volet Détails", tr: "Ayrıntılar bölmesi", tw: "詳細資料窗格", ko: "세부 정보 창", uk: "Панель відомостей"),
        PLUS => t!("Новая вкладка", "New tab", ja: "新しいタブ", pt: "Nova guia", zh: "新建标签页", es: "Nueva pestaña", de: "Neuer Tab", fr: "Nouvel onglet", tr: "Yeni sekme", tw: "新增分頁", uk: "Нова вкладка"),
        k if (CMD..CMD_END).contains(&k) => [
            t!("Вырезать", "Cut", ja: "切り取り", pt: "Recortar", zh: "剪切", es: "Cortar", de: "Ausschneiden", fr: "Couper", tw: "剪下", uk: "Вирізати"),
            t!("Копировать", "Copy", ja: "コピー", pt: "Copiar", zh: "复制", es: "Copiar", de: "Kopieren", fr: "Copier", tr: "Kopyala", tw: "複製", uk: "Копіювати"),
            t!("Вставить", "Paste", ja: "貼り付け", pt: "Colar", zh: "粘贴", es: "Pegar", de: "Einfügen", fr: "Coller", tr: "Yapıştır", tw: "貼上", uk: "Вставити"),
            t!("Переименовать", "Rename", ja: "名前の変更", pt: "Renomear", zh: "重命名", es: "Cambiar nombre", de: "Umbenennen", fr: "Renommer", tr: "Yeniden adlandır", tw: "重新命名", ko: "이름 바꾸기", uk: "Перейменувати"),
            t!("Удалить", "Delete", ja: "削除", pt: "Excluir", zh: "删除", es: "Eliminar", de: "Löschen", fr: "Supprimer", tr: "Sil", tw: "刪除", uk: "Видалити"),
            ps_label(),
            ps_admin_label(),
        ][(k - CMD) as usize],
        _ => "",
    }
}

/// The box of toolbar element `k` in the chrome's client coordinates.
fn key_rect(l: &Layout, k: i32) -> Option<RECT> {
    match k {
        BACK => Some(l.back), FWD => Some(l.fwd), UP => Some(l.up), RELOAD => Some(l.reload), NEW => Some(l.new),
        SEARCH => Some(l.search), VIEW => Some(l.view), SIDE => Some(l.side), MORE => Some(l.more), PLUS => Some(l.plus),
        SCOPE => { let r = SCOPE_RECT.get(); (r.right > r.left).then_some(r) }
        k if (CMD..CMD_END).contains(&k) => l.cmds.get((k - CMD) as usize).copied(),
        _ => None,
    }
}

/// Top-left of a `w` x `h` tooltip centered under the screen rect `anchor`, inside `area` (the monitor's work area).
/// Below the button; above it when there is no room below.
fn tip_pos(anchor: RECT, (tw, th): (i32, i32), area: RECT, gap: i32) -> (i32, i32) {
    let x = (anchor.left + (anchor.right - anchor.left - tw) / 2).min(area.right - tw).max(area.left);
    let y = if anchor.bottom + gap + th <= area.bottom { anchor.bottom + gap } else { (anchor.top - gap - th).max(area.top) };
    (x, y)
}

unsafe extern "system" fn tip_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m != WM_PAINT { return DefWindowProcW(h, m, wp, lp); }
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let dc = BeginPaint(h, &mut ps);
    let mut r: RECT = std::mem::zeroed();
    GetClientRect(h, &mut r);
    fill(dc, r, pal().line, sc(8));
    fill(dc, rc(1, 1, r.right - 1, r.bottom - 1), pal().bg, sc(7));
    let f = font(12, 400, ui_face()) as HFONT;
    let of = SelectObject(dc, f);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, pal().text); // the tip follows the current style, so its label stays readable in dark and light themes
    let mut tr = rc(sc(10), sc(5), r.right - sc(9), r.bottom - sc(5));
    TIPTEXT.with_borrow(|s| { DrawTextW(dc, w(s).as_ptr(), -1, &mut tr, DT_LEFT | DT_NOPREFIX | DT_WORDBREAK); });
    SelectObject(dc, of);
    DeleteObject(f);
    EndPaint(h, &ps);
    0
}

unsafe fn hide_tip(hwnd: HWND) {
    KillTimer(hwnd, TIP_TIMER);
    let tw = TIPWND.get() as HWND;
    if !tw.is_null() && IsWindowVisible(tw) != 0 { ShowWindow(tw, SW_HIDE); }
}

/// Shows the tooltip of toolbar element `k` right under its button.
unsafe fn show_tip(hwnd: HWND, k: i32) {
    let text = tip_text(k);
    if text.is_empty() { return; }
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut cr);
    let l = layout(cr.right, ST.with(|c| c.try_borrow().map_or(1, |s| s.tabs.len())));
    let Some(r) = key_rect(&l, k) else { return };
    let mut tw = TIPWND.get() as HWND;
    if tw.is_null() {
        let inst = GetModuleHandleW(ptr::null());
        let class = w("RxTip");
        let wc = WNDCLASSW { lpfnWndProc: Some(tip_proc), hInstance: inst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        tw = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT, class.as_ptr(), ptr::null(), WS_POPUP, 0, 0, 1, 1, GetAncestor(hwnd, GA_ROOT), ptr::null_mut(), inst, ptr::null());
        TIPWND.set(tw as isize);
    }
    if tw.is_null() { return; }
    // measure the text at 12 px, the same font the painter uses
    let dc = GetDC(tw);
    let f = font(12, 400, ui_face()) as HFONT;
    let of = SelectObject(dc, f);
    let mut tr = rc(0, 0, 0, 0);
    DrawTextW(dc, w(text).as_ptr(), -1, &mut tr, DT_CALCRECT | DT_NOPREFIX | DT_SINGLELINE);
    SelectObject(dc, of);
    DeleteObject(f);
    ReleaseDC(tw, dc);
    let (t_w, t_h) = (tr.right + sc(20), tr.bottom + sc(10));
    let mut at = POINT { x: r.left, y: r.top };
    ClientToScreen(hwnd, &mut at);
    let bw = r.right - r.left;
    let anchor = rc(at.x, at.y, at.x + bw, at.y + (r.bottom - r.top));
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    let area = if GetMonitorInfoW(MonitorFromPoint(POINT { x: at.x + bw / 2, y: at.y }, MONITOR_DEFAULTTONEAREST), &mut mi) != 0 {
        mi.rcWork
    } else {
        rc(0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
    };
    let (x, y) = tip_pos(anchor, (t_w, t_h), area, sc(TIP_GAP));
    TIPTEXT.replace(text.to_owned());
    SetWindowRgn(tw, CreateRoundRectRgn(0, 0, t_w + 1, t_h + 1, sc(8), sc(8)), 1);
    SetWindowPos(tw, HWND_TOPMOST, x, y, t_w, t_h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    InvalidateRect(tw, ptr::null(), 1);
}

/// Floating hint that follows the pointer while a dragged tab is outside the tab bar.
unsafe fn show_drag_hint(hwnd: HWND, x: i32, y: i32, text: &str) {
    let mut tw = TIPWND.get() as HWND;
    if tw.is_null() {
        let inst = GetModuleHandleW(ptr::null());
        let class = w("RxTip");
        let wc = WNDCLASSW { lpfnWndProc: Some(tip_proc), hInstance: inst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        tw = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT, class.as_ptr(), ptr::null(), WS_POPUP, 0, 0, 1, 1, GetAncestor(hwnd, GA_ROOT), ptr::null_mut(), inst, ptr::null());
        TIPWND.set(tw as isize);
    }
    if tw.is_null() { return; }
    let fresh = TIPTEXT.with_borrow(|s| s.as_str() != text);
    if fresh {
        let dc = GetDC(tw);
        let f = font(12, 400, ui_face()) as HFONT;
        let of = SelectObject(dc, f);
        let mut tr = rc(0, 0, 0, 0);
        DrawTextW(dc, w(text).as_ptr(), -1, &mut tr, DT_CALCRECT | DT_NOPREFIX | DT_SINGLELINE);
        SelectObject(dc, of);
        DeleteObject(f);
        ReleaseDC(tw, dc);
        let (t_w, t_h) = (tr.right + sc(20), tr.bottom + sc(10));
        TIPSIZE.set((t_w, t_h));
        TIPTEXT.replace(text.to_owned());
        SetWindowRgn(tw, CreateRoundRectRgn(0, 0, t_w + 1, t_h + 1, sc(8), sc(8)), 1);
        InvalidateRect(tw, ptr::null(), 1);
    }
    let (t_w, t_h) = TIPSIZE.get();
    let mut pt = POINT { x, y };
    ClientToScreen(hwnd, &mut pt);
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    let area = if GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi) != 0 {
        mi.rcWork
    } else {
        rc(0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
    };
    let px = (pt.x + sc(16)).clamp(area.left, (area.right - t_w).max(area.left));
    let py = if pt.y + sc(18) + t_h <= area.bottom { pt.y + sc(18) } else { (pt.y - t_h - sc(12)).max(area.top) };
    SetWindowPos(tw, HWND_TOPMOST, px, py, t_w, t_h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
}

/// Hides the toolbar tooltip now (the window went inactive while the pointer still rested on a button).
pub unsafe fn dismiss_tip() {
    let tab = ST.with(|c| c.try_borrow().map_or(ptr::null_mut(), |s| s.tab));
    if !tab.is_null() { hide_tip(tab); }
}

// ---------- chrome window ----------

pub unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
    let layout_now = || {
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(h, &mut r);
        layout(r.right, ST.with(|c| c.try_borrow().map_or(1, |s| s.tabs.len())))
    };
    match m {
        WM_PAINT => paint_chrome(h),
        WM_ERASEBKGND => return 1,
        WM_SIZE => { hide_tip(h); place_edit(h); InvalidateRect(h, ptr::null(), 0); } // the pill and the tabs re-flow: repaint it all
        WM_TIMER if wp == 4 => { InvalidateRect(h, ptr::null(), 0); }
        WM_TIMER if wp == TIP_TIMER => { KillTimer(h, TIP_TIMER); show_tip(h, HOT.get()); }
        WM_MOUSEMOVE => {
            if let Some(mut d) = TABDRAG.get() {
                if !d.moved && (x - d.x0).abs().max((y - d.y0).abs()) > sc(6) { d.moved = true; }
                if d.moved {
                    let l = layout_now();
                    let mut cr: RECT = std::mem::zeroed();
                    GetClientRect(h, &mut cr);
                    d.x = x;
                    d.slot = tab_gap(&l.tabs, x);
                    d.outside = x < 0 || x >= cr.right || y < 0 || y >= sc(40);
                    // over another explorer window? then that window shows the gap and takes the tab on release
                    let mut sp = POINT { x, y };
                    ClientToScreen(h, &mut sp);
                    let hit = other_explorer_at(sp, GetAncestor(h, GA_ROOT));
                    if hit != d.target {
                        send_tab_leave(d.target);
                        d.target = ptr::null_mut();
                    }
                    if !hit.is_null() && send_tab_hover(hit, sp).is_some() { d.target = hit; }
                    TABDRAG.set(Some(d));
                    if d.outside {
                        if !d.target.is_null() {
                            let hint = t!("Отпустите, чтобы перенести в это окно", "Release to move to this window", ja: "離すとこのウィンドウに移動します", pt: "Solte para mover para esta janela", zh: "松开以移动到该窗口", es: "Suelta para mover a esta ventana", de: "Loslassen, um in dieses Fenster zu verschieben", fr: "Relâchez pour déplacer dans cette fenêtre", tr: "Bırakınca bu pencereye taşınır", tw: "放開即可移到此視窗", ko: "놓으면 이 창으로 이동합니다", uk: "Відпустіть, щоб перемістити в це вікно");
                            show_drag_hint(h, x, y, hint);
                        } else if l.tabs.len() > 1 {
                            let hint = t!("Отпустите, чтобы открыть в новом окне", "Release to open in a new window", ja: "離すと新しいウィンドウで開きます", pt: "Solte para abrir em uma nova janela", zh: "松开以在新窗口中打开", es: "Suelta para abrir en una ventana nueva", de: "Loslassen, um in einem neuen Fenster zu öffnen", fr: "Relâchez pour ouvrir dans une nouvelle fenêtre", tr: "Bırakınca yeni bir pencerede açılır", tw: "放開即可在新視窗中開啟", ko: "놓으면 새 창에서 열립니다", uk: "Відпустіть, щоб відкрити в новому вікні");
                            show_drag_hint(h, x, y, hint);
                        } else {
                            hide_tip(h);
                        }
                    } else {
                        hide_tip(h);
                    }
                    InvalidateRect(h, ptr::null(), 0);
                    return 0;
                }
            }
            let l = layout_now();
            let k = match hit(&l, x, y) { NONE => crumb_at(x, y).map_or(NONE, |i| CRUMB + i as i32), k => k };
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if HOT.replace(k) != k {
                hide_tip(h);
                if key_rect(&l, k).is_some() && !tip_text(k).is_empty() { SetTimer(h, TIP_TIMER, TIP_DELAY, None); }
                InvalidateRect(h, ptr::null(), 0);
            }
        }
        WM_MOUSELEAVE => {
            hide_tip(h);
            HOT.set(NONE);
            InvalidateRect(h, ptr::null(), 0);
        }
        WM_LBUTTONDOWN | WM_MBUTTONDOWN => {
            hide_tip(h);
            let l = layout_now();
            let k = hit(&l, x, y);
            if k == NONE {
                if let Some(i) = crumb_at(x, y) {
                    PRESS.set((CRUMB + i as i32, now()));
                    PostMessageW(GetParent(h), WM_UI, 21, i as isize); // a path part: go there
                } else if inside(&l.pill, x, y) {
                    // the rest of the pill: type a path (or refine the active search)
                    if searching() {
                        set_asking(true);
                        crate::edits::update_search_hint();
                    }
                    let edit = ST.with(|c| c.try_borrow().map_or(ptr::null_mut(), |s| s.edit));
                    SetFocus(edit);
                    SendMessageW(edit, EM_SETSEL, 0, -1);
                }
                InvalidateRect(h, ptr::null(), 0);
                return 0;
            }
            PRESS.set((k, now()));
            InvalidateRect(h, ptr::null(), 0);
            // a tab pressed can be dragged along the bar, pulled out into a window of its own, or dropped on another explorer
            if m == WM_LBUTTONDOWN && (TAB..CLOSE).contains(&k) {
                let from = (k - TAB) as usize;
                TABDRAG.set(Some(TabDrag { from, x0: x, y0: y, x, moved: false, slot: from, outside: false, target: ptr::null_mut() }));
                SetCapture(h);
            }
            let (act, idx) = match k {
                k if (CMD..CMD_END).contains(&k) => (k as usize - CMD as usize + 10, 0), NEW => (24, 0), BACK => (4, 0), FWD => (5, 0), UP => (6, 0), RELOAD => (7, 0), SEARCH => (9, 0), VIEW => (8, 0), MORE => (23, 0), SCOPE => (25, 0), SIDE => (26, 0), PLUS => (3, 0),
                k if k >= CLOSE => (2, (k - CLOSE) as isize),
                k => (if m == WM_MBUTTONDOWN { 2 } else { 1 }, (k - TAB) as isize), // middle click on a tab closes it
            };
            PostMessageW(GetParent(h), WM_UI, act, idx);
        }
        WM_LBUTTONUP => {
            if let Some(d) = TABDRAG.take() {
                if GetCapture() == h { ReleaseCapture(); }
                HOT.set(NONE);
                hide_tip(h);
                InvalidateRect(h, ptr::null(), 0);
                if !d.moved { return 0; }
                if !d.target.is_null() {
                    // dropped on another explorer window: hand the folder over, then drop the tab here (the last tab closes this window)
                    let mut sp = POINT { x, y };
                    ClientToScreen(h, &mut sp);
                    let slot = send_tab_hover(d.target, sp);
                    let dir = ST.with_borrow(|st| st.tabs.get(d.from).map(|t| t.dir.clone()));
                    if let (Some(slot), Some(dir)) = (slot, dir) {
                        if send_tab_move(d.target, slot, &dir) {
                            PostMessageW(GetParent(h), WM_UI, 29, d.from as isize);
                            return 0;
                        }
                    }
                    send_tab_leave(d.target);
                    return 0;
                }
                let l = layout_now();
                let mut cr: RECT = std::mem::zeroed();
                GetClientRect(h, &mut cr);
                let outside = x < 0 || x >= cr.right || y < 0 || y >= sc(40);
                if outside {
                    // pulled out of the tab bar: the tab opens in a new explorer window
                    if l.tabs.len() > 1 { PostMessageW(GetParent(h), WM_UI, 28, d.from as isize); }
                } else {
                    let to = crate::navigate::tab_drop_index(d.from, tab_gap(&l.tabs, x));
                    if to != d.from && to < l.tabs.len() { PostMessageW(GetParent(h), WM_UI, 27, (d.from | (to << 16)) as isize); }
                }
            }
            return 0;
        }
        // the capture went elsewhere (Alt+Tab, a popup): the drag is called off
        WM_CAPTURECHANGED => {
            if let Some(d) = TABDRAG.take() {
                send_tab_leave(d.target);
                hide_tip(h);
                InvalidateRect(h, ptr::null(), 0);
            }
            return 0;
        }
        WM_RBUTTONDOWN => return 0, // handled on the release; the painted chrome has no default menu
        WM_RBUTTONUP => {
            // unused toolbar space (not a button, a tab or the address pill): the current folder's own menu
            let l = layout_now();
            if y >= sc(40) && hit(&l, x, y) == NONE && !inside(&l.pill, x, y) {
                PostMessageW(GetParent(h), WM_UI, 23, 0);
            }
        }
        WM_COMMAND if (wp >> 16) == 0x0100 || (wp >> 16) == 0x0200 => {
            // edit got / lost focus: shown only while typing (the path parts otherwise), outline colour
            ShowWindow(lp as HWND, if (wp >> 16) == 0x0100 { SW_SHOW } else { SW_HIDE });
            if (wp >> 16) == 0x0200 {
                set_asking(false); // left without a search: the box is an address again
                SendMessageW(lp as HWND, 0x1501, 0, w("").as_ptr() as isize); // EM_SETCUEBANNER: no hint
            }
            InvalidateRect(h, ptr::null(), 0);
        }
        WM_CTLCOLOREDIT => {
            // the address box: white text on the pill's colour
            let dc = wp as HDC;
            SetTextColor(dc, pal().text);
            SetBkColor(dc, pill());
            if BRUSH.get() == 0 { BRUSH.set(CreateSolidBrush(pill()) as isize); }
            return BRUSH.get();
        }
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    0
}


// ---------- navigation pane (left): quick access folders and the drives, like Explorer's ----------

pub const NAV_W: i32 = 232;
const NAV_MIN_W: i32 = 140;
const NAV_MAX_W: i32 = 480;
const NAV_GRIP: i32 = 6; // right-edge drag zone in DIP
const NAV_ROW: i32 = 34;
const NAV_HEAD: i32 = 32;

fn clamp_nav_w(dip: i32, cw: i32, scale: f32) -> i32 {
    let max_for_win = if scale > 0.0 { ((cw as f32 / scale).round() as i32 - 320).clamp(NAV_MIN_W, NAV_MAX_W) } else { NAV_MAX_W };
    dip.clamp(NAV_MIN_W, max_for_win)
}

#[derive(PartialEq)]
struct NavItem { title: String, path: PathBuf, glyph: &'static str, cap: Option<(u64, u64)> } // empty path = section heading; cap = (free, total) bytes of a drive

const NAV_DRIVE: i32 = 52; // a drive row also shows how full it is

fn nav_h(it: &NavItem) -> i32 {
    sc(if it.path.as_os_str().is_empty() { NAV_HEAD } else if it.cap.is_some() { NAV_DRIVE } else { NAV_ROW })
}

thread_local! {
    static NAV: RefCell<Vec<NavItem>> = const { RefCell::new(Vec::new()) };
    static NAVWND: Cell<isize> = const { Cell::new(0) };
    static NAVHOT: Cell<i32> = const { Cell::new(-1) };
    static NAVPINHOT: Cell<bool> = const { Cell::new(false) }; // a folder is dragged over the pane: light "Quick access"
    static NAVSCROLL: Cell<i32> = const { Cell::new(0) }; // px the pane is scrolled down (many drives, #326)
    static KNOWN_FOLDERS: std::cell::OnceCell<Vec<pins::KnownFolder>> = const { std::cell::OnceCell::new() };
    static PIN_COUNT: Cell<usize> = const { Cell::new(0) };
    static NAVDRAG: Cell<Option<(usize, i32, bool)>> = const { Cell::new(None) }; // a pin pressed: (its row, y at the press, being dragged)
    static NAVGAP: Cell<Option<usize>> = const { Cell::new(None) }; // the gap between pins a dragged one would land in
    static NAV_W_CUR: Cell<i32> = const { Cell::new(-1) };
    static NAV_W_VIS: Cell<f32> = const { Cell::new(-1.0) };
    static NAV_ANIM_ON: Cell<bool> = const { Cell::new(false) };
    static NAV_ANIM_T: Cell<u64> = const { Cell::new(0) };
    static NAV_LAST_NW: Cell<i32> = const { Cell::new(-1) };
    static NAV_LAST_DW: Cell<i32> = const { Cell::new(-1) };
    static NAV_DRAG: Cell<Option<(i32, i32)>> = const { Cell::new(None) }; // (screen x at drag start, nav width px at drag start)
    static NAV_GRIP_HOT: Cell<bool> = const { Cell::new(false) };
}

#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

/// Raises the timer resolution while a drag runs, so its 8 ms layout timer ticks smoothly; pair every call with `false`.
pub(super) unsafe fn timer_precise(on: bool) {
    if on { timeBeginPeriod(1); } else { timeEndPeriod(1); }
}

fn nav_w_cur() -> i32 {
    let w = NAV_W_CUR.get();
    if w >= 0 { return w; }
    let loaded = places::load_nav_w().unwrap_or(NAV_W).clamp(NAV_MIN_W, NAV_MAX_W);
    NAV_W_CUR.set(loaded);
    loaded
}

fn nav_w_vis() -> f32 {
    let v = NAV_W_VIS.get();
    if v >= 0.0 { return v; }
    let init = nav_w_cur() as f32;
    NAV_W_VIS.set(init);
    init
}

unsafe fn nav_on_grip(h: HWND, x: i32) -> bool {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(h, &mut cr);
    cr.right > 0 && x >= cr.right - sc(NAV_GRIP)
}

/// The Home row: its menu offers "Show OneDrive in Quick access" while that row is hidden.
pub const HOME_ROW: usize = 1;
const FIRST_PIN: usize = HOME_ROW + 1; // after the Quick access heading and Home
/// The fixed OneDrive row's glyph; pinned rows never use it, so it tells that row apart from a pin of the same folder.
const ONEDRIVE_GLYPH: &str = "\u{E753}";

fn is_pin(i: usize) -> bool {
    (FIRST_PIN..FIRST_PIN + PIN_COUNT.get()).contains(&i)
}

/// The rows were read again (another window changed the pins, a drive came or went): a drag's row index means nothing now.
fn cancel_nav_drag() {
    if NAVDRAG.take().is_some() {
        NAVGAP.set(None);
        unsafe { ReleaseCapture() };
    }
}

/// `x` (client) is over the pane: a pin let go elsewhere goes back where it was.
unsafe fn in_pane(h: HWND, x: i32) -> bool {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(h, &mut cr);
    x >= 0 && x < cr.right
}

/// The gap between the pins nearest to height `y`: 0 above the first pin, PIN_COUNT below the last.
fn pin_gap(y: i32) -> usize {
    let mut top = sc(8) - NAVSCROLL.get();
    NAV.with_borrow(|n| {
        let mut gap = 0;
        for (i, it) in n.iter().enumerate().take(FIRST_PIN + PIN_COUNT.get()) {
            let hgt = nav_h(it);
            if is_pin(i) && y >= top + hgt / 2 { gap += 1; }
            top += hgt;
        }
        gap
    })
}

fn pin_rows() -> Vec<NavItem> {
    KNOWN_FOLDERS.with(|cell| {
        let folders = cell.get_or_init(pins::known_folders);
        pins::load(folders).into_iter().map(|path| {
            let known = folders.iter().find(|f| pins::same_path(&f.path, &path));
            let (title, glyph) = match known {
                Some(f) => (f.label.into(), f.glyph),
                None => (path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned(),
                    if path.to_string_lossy().starts_with(r"\\") { "\u{E8CE}" } else { "\u{E718}" }),
            };
            NavItem { title, path, glyph, cap: None }
        }).collect()
    })
}

pub fn pin_action(path: &Path) -> Option<pins::Action> {
    KNOWN_FOLDERS.with(|cell| {
        let folders = cell.get_or_init(pins::known_folders);
        pins::Action::for_path(path, &pins::load(folders))
    })
}

pub fn save_pin(path: &Path, action: pins::Action) -> std::io::Result<()> {
    KNOWN_FOLDERS.with(|cell| pins::edit(path, action, cell.get_or_init(pins::known_folders)))
}

pub fn save_pin_place(path: &Path, to: usize) -> std::io::Result<()> {
    KNOWN_FOLDERS.with(|cell| pins::move_to(path, to, cell.get_or_init(pins::known_folders)))
}

/// The OneDrive folder, when OneDrive is set up for this user.
pub fn onedrive() -> Option<PathBuf> { env::var_os("OneDrive").map(PathBuf::from).filter(|p| p.is_dir()) }

/// "Hide from Quick access" on the OneDrive row is a marker file, shared by every window and kept across restarts.
fn onedrive_marker() -> PathBuf {
    PathBuf::from(env::var_os("APPDATA").unwrap_or_default()).join(r"WinRust\quick-access-onedrive-hidden.txt")
}
pub fn onedrive_hidden() -> bool { onedrive_marker().exists() }

/// Hides or shows the OneDrive row in this window. The caller broadcasts pins::changed_msg so that other windows follow
/// (they also check when activated).
pub fn set_onedrive_hidden(hide: bool) -> std::io::Result<()> {
    let m = onedrive_marker();
    if hide {
        if let Some(d) = m.parent() { std::fs::create_dir_all(d)?; }
        std::fs::write(&m, "hidden\r\n")?;
    } else if m.exists() {
        std::fs::remove_file(&m)?;
    }
    nav_refresh();
    Ok(())
}

/// Update pins without rescanning the drives and portable devices.
pub fn nav_refresh_pins() {
    if NAVWND.get() == 0 { return; }
    // another window hid or showed the OneDrive row: rebuild the pane (only the fixed row counts, not a pin of that folder)
    let shown = NAV.with_borrow(|nav| nav.iter().any(|x| x.glyph == ONEDRIVE_GLYPH));
    if shown != (onedrive().is_some() && !onedrive_hidden()) { nav_refresh(); return; }
    let rows = pin_rows();
    let changed = NAV.with_borrow_mut(|nav| {
        let range = FIRST_PIN..FIRST_PIN + PIN_COUNT.get();
        let Some(old) = nav.get(range.clone()) else { return false; };
        if old == rows { return false; }
        PIN_COUNT.set(rows.len());
        nav.splice(range, rows);
        true
    });
    if changed {
        cancel_nav_drag();
        NAVHOT.set(-1);
        unsafe { nav_scroll(NAVWND.get() as HWND, 0); }
        nav_dirty();
    }
}

/// Reads the drives again: one was plugged in or removed (#186).
pub fn nav_refresh() {
    let h = NAVWND.get() as HWND;
    if !h.is_null() { cancel_nav_drag(); nav_init(h); nav_dirty(); }
}

pub fn nav_window() -> isize { NAVWND.get() }

/// The pane's item at height `y` and the folder it opens (for a drop onto it).
pub fn nav_at(y: i32) -> Option<(usize, PathBuf)> { nav_hit(y).and_then(|i| nav_path(i).map(|p| (i, p))) }

/// A folder dropped on an empty part of the pane (the Quick access heading, the space around the items) is pinned there.
pub fn nav_pin_zone(y: i32) -> bool { y >= 0 && nav_hit(y).is_none() }

/// Lights the Quick access heading while a folder is dragged over the pane.
pub fn nav_pin_hot(on: bool) {
    if NAVPINHOT.replace(on) != on { nav_dirty(); }
}

/// Lights the item a drag is over (-1: none).
pub fn nav_hot(i: i32) {
    if NAVHOT.replace(i) != i { nav_dirty(); }
}

/// The installed Linux distributions, from the registry: asking the \\wsl.localhost share would start them.
fn wsl_distros() -> Vec<String> {
    use windows_sys::Win32::System::Registry::*;
    const LXSS: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";
    let (mut out, mut k) = (vec![], ptr::null_mut());
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, w(LXSS).as_ptr(), 0, KEY_READ, &mut k) != 0 { return out; }
        for i in 0.. {
            let (mut name, mut n) = ([0u16; 64], 64u32);
            if RegEnumKeyExW(k, i, name.as_mut_ptr(), &mut n, ptr::null(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) != 0 { break; }
            let key = format!(r"HKCU\{LXSS}\{}", String::from_utf16_lossy(&name[..n as usize]));
            out.extend(winrust_common::reg::get_text(&key, "DistributionName").filter(|d| !d.starts_with("docker-desktop")));
        }
        RegCloseKey(k);
    }
    out
}

struct Drive { root: String, title: String, kind: &'static str, cap: Option<(u64, u64)>, icon: SHSTOCKICONID, sys: i32 } // sys: the row's icon in the system image list (the drive's own, else the stock one), -1 = none

thread_local! { static DRIVES: RefCell<Vec<Drive>> = const { RefCell::new(Vec::new()) }; }

fn drive_inventory() -> Vec<Drive> {
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    let mut drives = Vec::new();
    unsafe {
        let mask = GetLogicalDrives();
        for i in 0..26u32 {
            if mask & (1 << i) == 0 { continue; }
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            let path = w(&root);
            let (kind, icon) = match GetDriveTypeW(path.as_ptr()) {
                2 => (t!("Съёмный диск", "Removable drive", ja: "リムーバブル ドライブ", pt: "Unidade removível", zh: "可移动驱动器", tw: "卸除式磁碟機", uk: "Знімний диск"), SIID_DRIVEREMOVE),
                3 => (t!("Локальный диск", "Local disk", ja: "ローカル ディスク", pt: "Disco local", zh: "本地磁盘", es: "Disco local", de: "Lokaler Datenträger", fr: "Disque local", tr: "Yerel disk", tw: "本機磁碟", uk: "Локальний диск"), SIID_DRIVEFIXED),
                4 => (t!("Сетевой диск", "Network drive", ja: "ネットワーク ドライブ", pt: "Unidade de rede", zh: "网络驱动器", tw: "網路磁碟機", uk: "Мережевий диск"), SIID_DRIVENET),
                5 => (t!("Оптический диск", "Optical drive", ja: "光学ドライブ", pt: "Unidade ótica", zh: "光驱", tw: "光碟機", uk: "Оптичний дисковод"), SIID_DRIVECD),
                6 => (t!("RAM-диск", "RAM disk", ja: "RAM ディスク", pt: "Disco RAM", zh: "内存盘", tw: "RAM 磁碟", uk: "RAM-диск"), SIID_DRIVEFIXED),
                _ => continue,
            };
            // Do not query a network share's metadata: an unavailable share can stall the UI.
            let mut label = [0u16; 64];
            let mut cap = None;
            if icon != SIID_DRIVENET && GetVolumeInformationW(path.as_ptr(), label.as_mut_ptr(), label.len() as u32,
                ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0) != 0
            {
                let (mut free, mut total) = (0u64, 0u64);
                if GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, ptr::null_mut()) != 0 && total > 0 {
                    cap = Some((free, total));
                }
            }
            let mut label = wstr(label.as_ptr());
            if icon == SIID_DRIVENET {
                // the local redirector's table, not the server: a dead share answers at once (#1109)
                let (local, mut remote) = (w(&format!("{letter}:")), [0u16; 300]);
                let mut len = remote.len() as u32;
                if windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW(local.as_ptr(), remote.as_mut_ptr(), &mut len) == 0 {
                    label = share_title(&wstr(remote.as_ptr())).unwrap_or_default();
                }
            }
            let name = if label.is_empty() { kind } else { &label };
            // The drive's own icon, as Explorer shows it (Windows logo on the system drive, Google Drive, a stick's autorun icon).
            // A network drive keeps the stock icon: asking the shell about a dead share can stall the UI.
            let sys = if icon == SIID_DRIVENET { -1 } else { own_icon(&path) };
            let sys = if sys >= 0 { sys } else { stock_icon(icon) };
            drives.push(Drive { root, title: format!("{name} ({letter}:)"), kind, cap, icon, sys });
        }
    }
    drives
}

/// `\\server\share` as Explorer names a mapped drive: `share (\\server)`.
fn share_title(remote: &str) -> Option<String> {
    let (server, share) = remote.strip_prefix(r"\\")?.trim_end_matches('\\').split_once('\\')?;
    (!server.is_empty() && !share.is_empty()).then(|| format!(r"{share} (\\{server})"))
}

#[cfg(test)]
mod share_title_tests {
    #[test]
    fn a_mapped_drive_is_named_like_in_explorer() {
        assert_eq!(super::share_title(r"\\nas\leo").as_deref(), Some(r"leo (\\nas)"));
        assert_eq!(super::share_title(r"\\nas"), None);
    }
}

/// System image-list index of a drive root's own icon (`root` is a NUL-terminated wide string); -1 = the shell has none.
fn own_icon(root: &[u16]) -> i32 {
    let mut fi: SHFILEINFOW = unsafe { std::mem::zeroed() };
    let ok = unsafe { SHGetFileInfoW(root.as_ptr(), 0, &mut fi, size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_SMALLICON) };
    if ok != 0 { fi.iIcon } else { -1 }
}

/// System image-list index of a stock icon; -1 = none.
pub(super) fn stock_icon(id: SHSTOCKICONID) -> i32 {
    let mut info = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
    if unsafe { SHGetStockIconInfo(id, SHGSI_SYSICONINDEX, &mut info) } >= 0 { info.iSysImageIndex } else { -1 }
}

/// The icon a drive row shows: its own, else the stock icon of its kind (both looked up once, in drive_inventory).
fn drive_icon(d: &Drive) -> i32 { d.sys }

/// The system image list's small icons (the same list the file list draws from).
pub(crate) fn small_icons() -> isize {
    thread_local! { static IL: Cell<isize> = const { Cell::new(0) }; }
    if IL.get() == 0 {
        let mut fi: SHFILEINFOW = unsafe { std::mem::zeroed() };
        IL.set(unsafe { SHGetFileInfoW(w("C:\\").as_ptr(), 0, &mut fi, size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_SMALLICON) } as isize);
    }
    IL.get()
}

pub fn drive_rows() -> Vec<Row> {
    DRIVES.with_borrow(|drives| drives.iter().map(|d| {
        Row { name: d.root.clone(), dir: true, size: 0, time: 0, icon: drive_icon(d), thumb: -1, hdr: false, grp: -1 }
    }).collect())
}

/// Title, kind and (free, total) bytes of the drive with root `root`, from the last drive_inventory.
pub(super) fn drive_info(root: &str) -> Option<(String, &'static str, Option<(u64, u64)>)> {
    DRIVES.with_borrow(|drives| drives.iter().find(|d| d.root == root).map(|d| (d.title.clone(), d.kind, d.cap)))
}

pub fn drive_text(root: &str, column: i32) -> String {
    DRIVES.with_borrow(|drives| drives.iter().find(|d| d.root == root).map_or_else(String::new, |d| match column {
        0 => d.title.clone(),
        1 => d.cap.map_or_else(String::new, |(free, _)| size_text(free)),
        2 => d.kind.into(),
        _ => d.cap.map_or_else(String::new, |(_, total)| size_text(total)),
    }))
}

pub fn nav_init(h: HWND) {
    NAVWND.set(h as isize);
    NAVPINHOT.set(false);
    let home = PathBuf::from(env::var_os("USERPROFILE").unwrap_or_default());
    let head = |lbl: &str| NavItem { title: lbl.into(), path: PathBuf::new(), glyph: "", cap: None };
    let mut v = vec![head(t!("Быстрый доступ", "Quick access", ja: "クイック アクセス", pt: "Acesso rápido", zh: "快速访问", es: "Acceso rápido", de: "Schnellzugriff", fr: "Accès rapide", tr: "Hızlı erişim", tw: "快速存取", ko: "빠른 액세스", uk: "Швидкий доступ")), NavItem { title: t!("Главная", "Home", ja: "ホーム", pt: "Início", zh: "主页", es: "Inicio", de: "Start", fr: "Accueil", tr: "Ana sayfa", tw: "首頁", ko: "홈", uk: "Головна").into(), path: home.clone(), glyph: "\u{E80F}", cap: None }];
    let rows = pin_rows();
    let pin_count = rows.len();
    v.extend(rows);
    if let Some(p) = onedrive().filter(|_| !onedrive_hidden()) {
        v.push(NavItem { title: "OneDrive".into(), path: p, glyph: ONEDRIVE_GLYPH, cap: None });
    }
    v.push(NavItem { title: t!("Корзина", "Recycle Bin", ja: "ごみ箱", pt: "Lixeira", zh: "回收站", es: "Papelera de reciclaje", de: "Papierkorb", fr: "Corbeille", tr: "Geri Dönüşüm Kutusu", tw: "資源回收筒", ko: "휴지통", uk: "Кошик").into(), path: PathBuf::from(crate::BIN), glyph: "\u{E74D}", cap: None });
    v.push(NavItem { title: pc_label().into(), path: THIS_PC.into(), glyph: "\u{E7F4}", cap: None });
    let drives = drive_inventory();
    v.extend(drives.iter().map(|d| NavItem {
        title: d.title.clone(), path: PathBuf::from(&d.root), glyph: if d.icon == SIID_DRIVENET { "\u{E8CE}" } else { "\u{EDA2}" }, cap: d.cap,
    }));
    DRIVES.set(drives);
    v.push(NavItem { title: t!("Подключить сетевой диск…", "Map network drive…", ja: "ネットワーク ドライブの割り当て…", pt: "Mapear unidade de rede…", zh: "映射网络驱动器…", es: "Conectar a unidad de red…", fr: "Connecter un lecteur réseau…", ko: "네트워크 드라이브 연결…", tw: "連線網路磁碟機…", uk: "Підключити мережевий диск…").into(), path: PathBuf::from(MAPDRIVE), glyph: "\u{E710}", cap: None });
    for d in wsl_distros() {
        v.push(NavItem { path: PathBuf::from(format!(r"\\wsl.localhost\{d}\")), title: d, glyph: "\u{E756}", cap: None });
    }
    if !crate::sh::portable_devices().is_empty() {
        v.push(NavItem { title: crate::sh::PORTABLE.into(), path: PathBuf::from(crate::sh::PORTABLE), glyph: "\u{E8EA}", cap: None }); // cell phone glyph
    }
    NAV.with_borrow_mut(|n| *n = v);
    PIN_COUNT.set(pin_count);
}


/// Not a folder: the left-pane row that opens the "Map network drive" dialog.
pub const MAPDRIVE: &str = "::mapdrive";

pub fn nav_path(i: usize) -> Option<PathBuf> {
    NAV.with_borrow(|n| n.get(i).map(|x| x.path.clone()).filter(|p| !p.as_os_str().is_empty()))
}

pub fn nav_dirty() {
    let h = NAVWND.get() as HWND;
    if !h.is_null() { unsafe { InvalidateRect(h, ptr::null(), 0) }; }
}

/// Moves only `nav` and the file list views atomically (used during sidebar drag without repainting `chrome`).
unsafe fn layout_nav_and_list(cw: i32, ch: i32) {
    let (active_list, main_list, glist) = ST.with(|c| c.try_borrow().map_or((ptr::null_mut(), ptr::null_mut(), ptr::null_mut()), |s| (s.list, s.main_list, s.glist)));
    let nav = NAVWND.get() as HWND;
    let (top, status) = (sc(CHROME_H), sc(STATUS_H));
    let (mut nc_w, mut rest, mut old_client_w) = (0, 0, 0);
    if !main_list.is_null() {
        let mut wr: RECT = std::mem::zeroed();
        let mut lr: RECT = std::mem::zeroed();
        GetWindowRect(main_list, &mut wr);
        GetClientRect(main_list, &mut lr);
        nc_w = ((wr.right - wr.left) - lr.right).max(0);
        rest = (1..4).map(|k| SendMessageW(main_list, LVM_GETCOLUMNWIDTH, k, 0) as i32).sum();
        old_client_w = lr.right;
    }
    let mut nw = if cw > sc(760) { sc(clamp_nav_w(nav_w_vis().round() as i32, cw, SCALE.get())) } else { 0 };
    if nw > 0 && !main_list.is_null() {
        let max_nw = (cw - rest - nc_w - sc(80) - sc(LIST_MARGIN)).max(sc(NAV_MIN_W));
        nw = nw.min(max_nw);
    }
    let h = (ch - top - status).max(0);
    let lx = nw + sc(LIST_MARGIN);
    let side = crate::details::window();
    let dw = crate::details::pane_w((cw - sc(LIST_MARGIN)).max(0), nw);
    let new_list_w = (cw - lx - dw).max(0);
    let new_client_w = (new_list_w - nc_w).max(0);
    let live = NAV_DRAG.get().is_some() || NAV_ANIM_ON.get() || crate::details::dragging();
    let (prev_nw, prev_dw) = (NAV_LAST_NW.get(), NAV_LAST_DW.get());
    if live && prev_nw == nw && prev_dw == dw {
        return;
    }
    NAV_LAST_NW.set(nw);
    NAV_LAST_DW.set(dw);
    // Live resize (drag / animation): the list moves sideways by the same amount its Name column changes, so Date, Type and
    // Size stay put on screen. Two blits used to break that: SetWindowPos copied the old picture to the new origin (the
    // columns jumped by the move) and LVM_SETCOLUMNWIDTH scrolled them back. Freeze the list, move it without copying its
    // bits, fix the column, then paint it once.
    if live && !active_list.is_null() { SendMessageW(active_list, WM_SETREDRAW, 0, 0); }
    if !main_list.is_null() && new_client_w < old_client_w { fit_browser_columns_w(main_list, new_client_w); }
    let list_flags = SWP_NOZORDER | SWP_NOACTIVATE | if live { SWP_NOCOPYBITS } else { 0 };
    let count = 1 + (!main_list.is_null() as i32) + (!glist.is_null() as i32) + (!side.is_null() as i32);
    let mut hdwp = BeginDeferWindowPos(count);
    if !hdwp.is_null() {
        hdwp = DeferWindowPos(hdwp, nav, ptr::null_mut(), 0, top, nw, h, SWP_NOZORDER | SWP_NOACTIVATE);
        if !hdwp.is_null() && !side.is_null() {
            hdwp = DeferWindowPos(hdwp, side, ptr::null_mut(), cw - dw, top, dw, h, SWP_NOZORDER | SWP_NOACTIVATE | if live { SWP_NOCOPYBITS } else { 0 });
        }
        if !hdwp.is_null() && !main_list.is_null() {
            hdwp = DeferWindowPos(hdwp, main_list, ptr::null_mut(), lx, top, new_list_w, h, list_flags);
        }
        if !hdwp.is_null() && !glist.is_null() {
            hdwp = DeferWindowPos(hdwp, glist, ptr::null_mut(), lx, top, new_list_w, h, list_flags);
        }
        if !hdwp.is_null() { EndDeferWindowPos(hdwp); }
    } else {
        MoveWindow(nav, 0, top, nw, h, 1);
        if !side.is_null() { MoveWindow(side, cw - dw, top, dw, h, 1); }
        if !main_list.is_null() { MoveWindow(main_list, lx, top, new_list_w, h, 1); }
        if !glist.is_null() { MoveWindow(glist, lx, top, new_list_w, h, 1); }
    }
    if !main_list.is_null() && new_client_w >= old_client_w { fit_browser_columns_w(main_list, new_client_w); }
    if live {
        if !active_list.is_null() {
            SendMessageW(active_list, WM_SETREDRAW, 1, 0);
            RedrawWindow(active_list, ptr::null(), ptr::null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_NOERASE | RDW_UPDATENOW);
        }
        // repaint only what moved, in the same frame as the list: the navigation pane stays put during a details pane drag,
        // and the pane repaints right away instead of waiting behind the pointer messages
        if prev_nw != nw { RedrawWindow(nav, ptr::null(), ptr::null_mut(), RDW_INVALIDATE | RDW_NOERASE | RDW_UPDATENOW); }
        if prev_dw != dw && !side.is_null() { RedrawWindow(side, ptr::null(), ptr::null_mut(), RDW_INVALIDATE | RDW_NOERASE | RDW_UPDATENOW); }
    }
}

/// Lays out the navigation pane, the file list views and the details pane again (used while the details pane is dragged).
pub(super) unsafe fn relayout_pane(h: HWND) {
    let mut pr: RECT = std::mem::zeroed();
    GetClientRect(GetParent(h), &mut pr);
    layout_nav_and_list(pr.right, pr.bottom);
}

/// Chrome on top, the pane on the left (hidden when the window is narrow), the list takes the rest.
pub unsafe fn layout_children(cw: i32, ch: i32) {
    let chrome = ST.with(|c| c.try_borrow().map_or(ptr::null_mut(), |s| s.tab));
    MoveWindow(chrome, 0, 0, cw, sc(CHROME_H), 1);
    layout_nav_and_list(cw, ch);
}

/// The pane's scroll offset after moving by `by` px: never past the first or the last item.
fn nav_clamp(cur: i32, by: i32, content: i32, view: i32) -> i32 {
    (cur + by).min(content - view).max(0)
}

unsafe fn nav_scroll(hwnd: HWND, by: i32) {
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut cr);
    let content = NAV.with_borrow(|n| n.iter().map(nav_h).sum::<i32>()) + sc(16);
    let s = nav_clamp(NAVSCROLL.get(), by, content, cr.bottom);
    if NAVSCROLL.replace(s) != s { InvalidateRect(hwnd, ptr::null(), 0); }
}

/// Item under y (None over headings or empty space).
fn nav_hit(y: i32) -> Option<usize> {
    let mut top = sc(8) - NAVSCROLL.get();
    NAV.with_borrow(|n| {
        for (i, it) in n.iter().enumerate() {
            let hgt = nav_h(it);
            if y >= top && y < top + hgt { return (!it.path.as_os_str().is_empty()).then_some(i); }
            top += hgt;
        }
        None
    })
}

unsafe fn paint_nav(hwnd: HWND) {
    nav_scroll(hwnd, 0); // the window grew or a drive left: back inside the list
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let wdc = BeginPaint(hwnd, &mut ps);
    let mut cr: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut cr);
    BUSY.set(false);
    let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, cr.right.max(1), cr.bottom.max(1)));
    let old = SelectObject(dc, bmp);
    let bg = CreateSolidBrush(pal().bg);
    FillRect(dc, &cr, bg);
    DeleteObject(bg);
    winrust_common::style::backdrop(dc, cr, sc(100) as f32 / 100.0);
    SetBkMode(dc, TRANSPARENT as i32);
    let (f_txt, f_head, f_glyph, f_small) = (font(13, 400, ui_face()) as HFONT, font(12, 600, ui_face()) as HFONT, font(16, 400, winrust_common::style::icon_face()) as HFONT, font(11, 400, ui_face()) as HFONT);
    let of = SelectObject(dc, f_txt);
    // where we are = the deepest item that contains the current folder
    let cur = ST.with(|c| c.try_borrow().ok().map(|s| s.dir.to_string_lossy().to_lowercase())).unwrap_or_default();
    let dragged = NAVDRAG.get().filter(|d| d.2).map(|d| d.0);
    let hot = dragged.map_or(NAVHOT.get(), |d| d as i32); // the dragged pin stays lit
    let pin_hot = NAVPINHOT.get();
    // where a dragged pin would land: a line in that gap
    let gap = NAVGAP.get().filter(|_| dragged.is_some());
    let gap_line = |dc: HDC, y: i32| fill(dc, rc(sc(24), y - sc(1), cr.right - sc(24), y + sc(1)), pal().accent, sc(1));
    NAV.with_borrow(|n| {
        let here = n.iter().enumerate().filter(|(_, it)| !it.path.as_os_str().is_empty() && cur.starts_with(&it.path.to_string_lossy().to_lowercase())).max_by_key(|(_, it)| it.path.as_os_str().len()).map(|(i, _)| i);
        let mut y = sc(8) - NAVSCROLL.get();
        for (i, it) in n.iter().enumerate() {
            if it.path.as_os_str().is_empty() {
                let drop = pin_hot && i == 0; // the Quick access heading is the drop target for pinning
                if drop { fill(dc, rc(sc(8), y, cr.right - sc(8), y + sc(NAV_HEAD)), pal().hover, sc(8)); }
                SelectObject(dc, f_head);
                text(dc, &it.title.to_uppercase(), rc(sc(18), y + sc(6), cr.right - sc(8), y + sc(NAV_HEAD)), if drop { pal().accent } else { pal().dim }, DT_LEFT);
                y += sc(NAV_HEAD);
                continue;
            }
            let hgt = nav_h(it);
            let r = rc(sc(8), y, cr.right - sc(8), y + hgt);
            let (th, ta) = (hv(5000 + i as i32, hot == i as i32), hv(6000 + i as i32, here == Some(i)));
            let p = press_t(5000 + i as i32);
            if th.max(ta) > 0.01 || p > 0.0 { fill(dc, r, mix(mix(mix(pal().bg, pal().hover, th), pal().active, ta), pal().accent, 0.3 * p), sc(10)); }
            if ta > 0.01 { fill(dc, rc(r.left, y + sc(10), r.left + sc(3), y + hgt - sc(10)), mix(pal().active, pal().accent, ta), sc(3)); }
            let line = rc(r.left, y, r.right, y + sc(NAV_ROW)); // the title line (a drive has its usage bar below it)
            // a drive shows its own coloured icon, as in Explorer; other rows keep their glyph
            let icon = DRIVES.with_borrow(|d| d.iter().find(|d| Path::new(&d.root) == it.path).map_or(-1, drive_icon));
            let himl = if icon >= 0 { small_icons() } else { 0 };
            if himl != 0 {
                let (mut iw, mut ih) = (0, 0);
                ImageList_GetIconSize(himl as _, &mut iw, &mut ih);
                ImageList_Draw(himl as _, icon, dc, r.left + sc(25) - iw / 2, (line.top + line.bottom - ih) / 2, ILD_TRANSPARENT);
            } else {
                SelectObject(dc, f_glyph);
                text(dc, it.glyph, rc(r.left + sc(10), line.top, r.left + sc(40), line.bottom), mix(pal().dim, pal().accent, ta), DT_CENTER);
            }
            SelectObject(dc, f_txt);
            text(dc, &it.title, rc(r.left + sc(48), line.top, r.right - sc(8), line.bottom), mix(pal().dim, pal().text, ta.max(th)), DT_LEFT);
            if let Some((free, total)) = it.cap {
                // usage bar like Windows' "This PC": accent, red once the drive is more than 90 % full
                let used = 1.0 - free as f32 / total as f32;
                let bar = rc(r.left + sc(48), y + sc(30), r.right - sc(14), y + sc(34));
                fill(dc, bar, mix(pal().bg, pal().text, 0.12), sc(4));
                let fw = ((bar.right - bar.left) as f32 * used) as i32;
                fill(dc, rc(bar.left, bar.top, bar.left + fw.max(sc(4)), bar.bottom), if used > 0.9 { winrust_common::style::BAD } else { pal().accent }, sc(4));
                SelectObject(dc, f_small);
                let gb = |b: u64| b as f64 / 1_073_741_824.0;
                text(dc, &tf!("Свободно {} ГБ из {} ГБ", "{} GB free of {} GB", ja: "空き {} GB / {} GB", pt: "{} GB livres de {} GB", zh: "可用 {} GB，共 {} GB", es: "{} GB libres de {} GB", de: "{} GB frei von {} GB", fr: "{} Go libres sur {} Go", tr: "{} GB boş / {} GB", tw: "可用 {} GB，共 {} GB", uk: "Вільно {} ГБ із {} ГБ", format!("{:.0}", gb(free)), format!("{:.0}", gb(total))), rc(bar.left, bar.bottom + sc(1), r.right - sc(8), y + hgt - sc(2)), pal().dim, DT_LEFT);
            }
            if is_pin(i) && gap == Some(i - FIRST_PIN) { gap_line(dc, y); }
            if is_pin(i) && gap == Some(i + 1 - FIRST_PIN) && !is_pin(i + 1) { gap_line(dc, y + hgt); } // below the last pin
            y += hgt;
        }
    });
    let grip = hv(4999, NAV_DRAG.get().is_some() || NAV_GRIP_HOT.get());
    let gw = if grip > 0.05 { sc(2).max(2) } else { 1 };
    fill(dc, rc(cr.right - gw, 0, cr.right, cr.bottom), mix(pal().line, pal().accent, grip), 0); // hairline/splitter between the pane and the list
    BitBlt(wdc, 0, 0, cr.right, cr.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, of);
    for f in [f_txt, f_head, f_glyph, f_small] { DeleteObject(f); }
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    if BUSY.get() { SetTimer(hwnd, 4, 16, None); } else { KillTimer(hwnd, 4); }
    EndPaint(hwnd, &ps);
}

unsafe fn stop_nav_anim(h: HWND) {
    NAV_ANIM_T.set(0);
    if NAV_ANIM_ON.replace(false) {
        KillTimer(h, 5);
        timeEndPeriod(1);
    }
}

unsafe fn step_nav_anim(h: HWND) {
    let t = now();
    let prev = NAV_ANIM_T.replace(t);
    let dt = if prev == 0 { 0.008 } else { ((t.saturating_sub(prev)) as f32 / 1000.0).clamp(0.002, 0.05) };
    let target = nav_w_cur() as f32;
    let cur = nav_w_vis();
    let diff = target - cur;
    if diff.abs() <= 0.6 {
        NAV_W_VIS.set(target);
        stop_nav_anim(h);
    } else {
        let alpha = 1.0 - (-dt * 42.0).exp();
        NAV_W_VIS.set(cur + diff * alpha);
    }
    let mut pr: RECT = std::mem::zeroed();
    GetClientRect(GetParent(h), &mut pr);
    layout_nav_and_list(pr.right, pr.bottom);
}

pub unsafe extern "system" fn nav_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let x = (lp & 0xFFFF) as i16 as i32;
    let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
    match m {
        WM_PAINT => paint_nav(h),
        WM_ERASEBKGND => return 1,
        WM_DESTROY => stop_nav_anim(h),
        WM_TIMER if wp == 4 => { InvalidateRect(h, ptr::null(), 0); }
        WM_TIMER if wp == 5 => step_nav_anim(h),
        WM_SETCURSOR => {
            if (lp & 0xFFFF) as u32 == HTCLIENT {
                let mut pt: POINT = std::mem::zeroed();
                GetCursorPos(&mut pt);
                ScreenToClient(h, &mut pt);
                if NAV_DRAG.get().is_some() || nav_on_grip(h, pt.x) {
                    SetCursor(LoadCursorW(ptr::null_mut(), IDC_SIZEWE));
                    return 1;
                }
            }
            return DefWindowProcW(h, m, wp, lp);
        }
        WM_MOUSEMOVE => {
            if let Some((start_x, start_w)) = NAV_DRAG.get() {
                let mut pt: POINT = std::mem::zeroed();
                GetCursorPos(&mut pt);
                let mut pr: RECT = std::mem::zeroed();
                GetClientRect(GetParent(h), &mut pr);
                let new_w = ((start_w + (pt.x - start_x)) as f32 / SCALE.get().max(0.01)).round() as i32;
                let clamped = clamp_nav_w(new_w, pr.right, SCALE.get());
                if NAV_W_CUR.replace(clamped) != clamped && !NAV_ANIM_ON.replace(true) {
                    timeBeginPeriod(1);
                    NAV_ANIM_T.set(now());
                    SetTimer(h, 5, 8, None);
                    step_nav_anim(h);
                }
                return 0;
            }
            let grip = NAVDRAG.get().is_none() && nav_on_grip(h, x);
            let k = if grip { -1 } else { nav_hit(y).map_or(-1, |i| i as i32) };
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if NAVHOT.replace(k) != k || NAV_GRIP_HOT.replace(grip) != grip { InvalidateRect(h, ptr::null(), 0); }
            // a pressed pin that moves past the drag distance is being dragged to another place in the list
            if let Some((i, y0, moving)) = NAVDRAG.get() {
                if moving || (y - y0).abs() >= GetSystemMetrics(SM_CYDRAG) {
                    NAVDRAG.set(Some((i, y0, true)));
                    let gap = in_pane(h, x).then(|| pin_gap(y)); // off the pane: no gap, a release there cancels
                    if NAVGAP.replace(gap) != gap || !moving { InvalidateRect(h, ptr::null(), 0); }
                }
            }
        }
        WM_MOUSELEAVE => {
            NAVHOT.set(-1);
            NAV_GRIP_HOT.set(false);
            InvalidateRect(h, ptr::null(), 0);
        }
        // one wheel notch (120) = two rows
        WM_MOUSEWHEEL => {
            nav_scroll(h, -i32::from((wp >> 16) as u16 as i16) * sc(NAV_ROW * 2) / 120);
            if NAVDRAG.get().is_some_and(|d| d.2) {
                // the rows moved under a dragged pin: its gap follows (the wheel gives screen coordinates)
                let mut pt = POINT { x, y };
                ScreenToClient(h, &mut pt);
                NAVGAP.set(in_pane(h, pt.x).then(|| pin_gap(pt.y)));
                InvalidateRect(h, ptr::null(), 0);
            }
        }
        winrust_common::touch::WM_GESTURENOTIFY => {
            winrust_common::touch::allow_vertical_pan(h);
            return DefWindowProcW(h, m, wp, lp);
        }
        winrust_common::touch::WM_GESTURE => {
            if let Some(dy) = winrust_common::touch::vertical_pan(h, lp) {
                if dy != 0 { nav_scroll(h, dy); }
                return 0;
            }
            return DefWindowProcW(h, m, wp, lp);
        }
        WM_RBUTTONUP => {
            if NAV_DRAG.get().is_none() && !nav_on_grip(h, x) {
                if let Some((i, path)) = nav_at(y).filter(|(_, p)| p.as_os_str() != MAPDRIVE) {
                    let mut at = POINT { x, y };
                    ClientToScreen(h, &mut at);
                    crate::nav_menu(GetParent(h), path, (FIRST_PIN..FIRST_PIN + PIN_COUNT.get()).contains(&i), i, at);
                }
            }
        }
        WM_LBUTTONDOWN => {
            if nav_on_grip(h, x) {
                let mut pt: POINT = std::mem::zeroed();
                GetCursorPos(&mut pt);
                let mut cr: RECT = std::mem::zeroed();
                GetClientRect(h, &mut cr);
                NAV_DRAG.set(Some((pt.x, cr.right)));
                SetCapture(h);
                SetCursor(LoadCursorW(ptr::null_mut(), IDC_SIZEWE));
                InvalidateRect(h, ptr::null(), 0);
            } else if let Some(i) = nav_hit(y) {
                PRESS.set((5000 + i as i32, now()));
                InvalidateRect(h, ptr::null(), 0);
                if is_pin(i) && PIN_COUNT.get() > 1 {
                    // a pin can be dragged to another place: it opens on the release unless it moved
                    NAVDRAG.set(Some((i, y, false)));
                    SetCapture(h);
                } else {
                    PostMessageW(GetParent(h), WM_UI, 20, i as isize);
                }
            }
        }
        WM_LBUTTONUP => {
            if NAV_DRAG.take().is_some() {
                ReleaseCapture();
                places::save_nav_w(nav_w_cur());
                InvalidateRect(h, ptr::null(), 0);
            } else if let Some((i, _, moving)) = NAVDRAG.take() {
                let gap = NAVGAP.take().filter(|_| in_pane(h, x));
                ReleaseCapture();
                InvalidateRect(h, ptr::null(), 0);
                if !moving {
                    // a click: the pin opens, as other rows do on the press
                    if nav_hit(y) == Some(i) { PostMessageW(GetParent(h), WM_UI, 20, i as isize); }
                } else if let (Some(gap), Some(path)) = (gap, nav_path(i)) {
                    let (from, to) = (i - FIRST_PIN, pins::drop_place(i - FIRST_PIN, gap));
                    if to != from { crate::move_pin(GetParent(h), &path, to); }
                }
            }
        }
        // the capture went elsewhere (Alt+Tab, a popup): the drag is called off
        WM_CAPTURECHANGED => {
            if NAV_DRAG.take().is_some() {
                places::save_nav_w(nav_w_cur());
                InvalidateRect(h, ptr::null(), 0);
            }
            if NAVDRAG.take().is_some() {
                NAVGAP.set(None);
                InvalidateRect(h, ptr::null(), 0);
            }
        }
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    0
}

#[cfg(test)]
mod nav_tests {
    #[test]
    fn pane_scroll_stays_inside_the_list() {
        use super::nav_clamp;
        assert_eq!(nav_clamp(0, -50, 900, 400), 0);
        assert_eq!(nav_clamp(0, 50, 900, 400), 50);
        assert_eq!(nav_clamp(480, 50, 900, 400), 500);
        assert_eq!(nav_clamp(500, 0, 300, 400), 0); // everything fits
    }

    #[test]
    fn pane_width_clamps_to_min_max_and_window() {
        use super::{clamp_nav_w, NAV_MAX_W, NAV_MIN_W, NAV_W};
        assert_eq!(clamp_nav_w(NAV_W, 1200, 1.0), NAV_W);
        assert_eq!(clamp_nav_w(50, 1200, 1.0), NAV_MIN_W);
        assert_eq!(clamp_nav_w(900, 1200, 1.0), NAV_MAX_W);
        assert_eq!(clamp_nav_w(480, 761, 1.0), 441); // leaves 320 DIP for the file list
        assert_eq!(clamp_nav_w(400, 1522, 2.0), 400); // 1522px at 200% DPI = 761 DIP
    }
}

#[cfg(test)]
mod rename_tests {
    use super::{has_invalid_name_chars, stem_utf16_len};

    #[test]
    fn selects_stem_for_files_and_full_name_for_dirs_and_dotfiles() {
        assert_eq!(stem_utf16_len("WORD1.exe", false), 5);
        assert_eq!(stem_utf16_len("archive.tar.gz", false), 11);
        assert_eq!(stem_utf16_len(".gitignore", false), 10);
        assert_eq!(stem_utf16_len("README", false), 6);
        assert_eq!(stem_utf16_len("v0.8.3", true), 6);
        assert_eq!(stem_utf16_len("新建文档.txt", false), 4);
    }

    #[test]
    fn refuses_windows_reserved_name_characters() {
        for bad in ["a\\b", "a/b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", "a\tb", "a\u{1f}b"] {
            assert!(has_invalid_name_chars(bad), "{bad:?}");
        }
        assert!(!has_invalid_name_chars("a file (copy) [1].txt"));
        assert!(!has_invalid_name_chars("新建文档.txt"));
        assert!(!has_invalid_name_chars(""));
    }
}

#[cfg(test)]
mod column_tests {
    use super::*;

    #[test]
    fn detail_columns_fit_their_content_and_name_takes_the_rest() {
        // a wide list: the detail columns keep their wanted widths, Name gets the rest
        assert_eq!(column_widths(900, [120, 80, 60], [100, 60, 50], 200), [640, 120, 80, 60]);
        // a narrow list: the detail columns shrink toward their header widths, Name stays usable
        let w = column_widths(420, [120, 80, 60], [100, 60, 50], 200);
        assert_eq!(w[0], 200);
        assert!(w[1] >= 100 && w[1] <= 120);
        assert!(w[2] >= 60 && w[2] <= 80);
        assert!(w[3] >= 50 && w[3] <= 60);
        assert_eq!(w.iter().sum::<i32>(), 420, "the columns fit the list exactly");
        // rounding up: both detail columns round up and would be one pixel too wide without settling
        let w = column_widths(411, [101, 61, 50], [100, 60, 50], 200);
        assert_eq!(w, [200, 100, 61, 50]);
        assert_eq!(w.iter().sum::<i32>(), 411, "rounding never makes the columns wider than the list");
        // narrower than Name plus the headers: Name keeps its minimum, the headers share the room left
        let w = column_widths(300, [120, 80, 60], [100, 60, 50], 200);
        assert_eq!(w, [200, 48, 29, 23]);
        assert_eq!(w.iter().sum::<i32>(), 300);
        // narrower than Name itself: Name takes the whole list
        let w = column_widths(150, [120, 80, 60], [100, 60, 50], 200);
        assert_eq!(w, [150, 0, 0, 0]);
        // room left for Name below its minimum: Name keeps that room, the headers share the rest
        let w = column_widths(150, [120, 80, 60], [100, 60, 50], 100);
        assert_eq!(w, [100, 24, 15, 11]);
        assert_eq!(w.iter().sum::<i32>(), 150);
    }

    #[test]
    fn a_drag_stops_at_the_column_minimums_and_the_neighbours_follow() {
        let mins = [200, 130, 90, 70];
        // all detail columns are at their minimums: Name cannot grow
        assert_eq!(resized([500, 130, 90, 70], mins, 0, 520), None);
        // Name shrinks toward its minimum and Date modified takes the room
        assert_eq!(resized([500, 130, 90, 70], mins, 0, 450), Some([450, 180, 90, 70]));
        assert_eq!(resized([500, 130, 90, 70], mins, 0, 100), Some([200, 430, 90, 70]));
        // Date modified is at its minimum already: a drag left changes nothing
        assert_eq!(resized([500, 130, 90, 70], mins, 1, 100), None);
        // Name grows: Date modified shrinks first, then Type, then Size, and the drag stops
        assert_eq!(resized([500, 200, 150, 100], mins, 0, 600), Some([600, 130, 120, 100]));
        assert_eq!(resized([500, 200, 150, 100], mins, 0, 700), Some([660, 130, 90, 70]));
        // Date modified grows: Type gives the room; Type grows: Size gives it; Size is the last column
        assert_eq!(resized([500, 200, 150, 100], mins, 1, 250), Some([500, 250, 100, 100]));
        assert_eq!(resized([500, 200, 150, 100], mins, 2, 300), Some([500, 200, 180, 70]));
        assert_eq!(resized([500, 200, 150, 100], mins, 2, 400), Some([500, 200, 180, 70]));
        assert_eq!(resized([500, 200, 150, 100], mins, 3, 300), None);
        // a shrink below the minimum stops at the minimum and gives the rest to the next column
        assert_eq!(resized([500, 200, 150, 100], mins, 1, 50), Some([500, 130, 220, 100]));
        // whatever the drag, the four widths still sum to the list width
        for k in 0..3 {
            for target in [0, 50, 100, 150, 200, 300, 500, 900] {
                if let Some(w) = resized([500, 200, 150, 100], mins, k, target) {
                    assert_eq!(w.iter().sum::<i32>(), 950, "drag {k} to {target}");
                    assert!(w.iter().zip(mins).all(|(a, b)| *a >= b), "drag {k} to {target}: {w:?}");
                }
            }
        }
    }
}

#[cfg(test)]
mod heading_tests {
    use super::*;

    #[test]
    fn heading_rows_are_one_height_folded_or_not() {
        // after fit_group_metrics a folded group's box (native band + bottom border) is already one row tall
        let rows = heading_rows(vec![(1, 0, true, 26), (0, 45, false, 71)], 800, 600, 45);
        assert_eq!(rows.len(), 2);
        assert!((rows[0].1.top, rows[0].1.bottom, rows[0].1.left, rows[0].1.right, rows[0].2) == (0, 45, 0, 800, true));
        assert!((rows[1].1.top, rows[1].1.bottom, rows[1].2) == (45, 90, false));
    }

    #[test]
    fn heading_rows_never_overlap_a_shorter_next_group() {
        // a group sits closer than one row (e.g. a folded band without the bottom border): the row stops there
        let rows = heading_rows(vec![(0, 0, false, 26), (2, 126, false, 152), (1, 100, true, 126)], 800, 600, 45);
        assert_eq!((rows[0].1.top, rows[0].1.bottom), (0, 45));
        assert_eq!((rows[1].1.top, rows[1].1.bottom), (100, 126));
        assert_eq!((rows[2].1.top, rows[2].1.bottom), (126, 171));
    }

    #[test]
    fn heading_rows_stay_inside_the_view() {
        let rows = heading_rows(vec![(0, 0, true, 26)], 800, 30, 45);
        assert_eq!((rows[0].1.top, rows[0].1.bottom), (0, 30));
        assert!(heading_rows(vec![], 800, 600, 45).is_empty());
    }

    /// A reload of the grouped icon view keeps the scroll, and only the painted items ask for their pictures.
    #[test]
    fn grouped_icons_reload_in_place_and_load_pictures_lazily() {
        thread_local!(static ASKED: Cell<usize> = const { Cell::new(0) });
        unsafe extern "system" fn count(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if m == WM_NOTIFY && (*(lp as *const NMHDR)).code == LVN_GETDISPINFOW && (*(lp as *const NMLVDISPINFOW)).item.mask & LVIF_IMAGE != 0 {
                ASKED.set(ASKED.get() + 1);
            }
            DefWindowProcW(h, m, wp, lp)
        }
        unsafe {
            init_scale();
            let inst = GetModuleHandleW(ptr::null());
            let cls = w("RustExplorerReloadTest");
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(count);
            wc.hInstance = inst;
            wc.lpszClassName = cls.as_ptr();
            RegisterClassW(&wc);
            let h = CreateWindowExW(0, cls.as_ptr(), ptr::null(), WS_POPUP, 0, 0, 900, 600, ptr::null_mut(), ptr::null_mut(), inst, ptr::null());
            let list = CreateWindowExW(0, w("SysListView32").as_ptr(), ptr::null(), WS_CHILD | WS_VISIBLE | LVS_ICON, 0, 0, 800, 500, h, ptr::null_mut(), inst, ptr::null());
            let gl = ImageList_Create(thumb(), thumb(), ILC_COLOR32, 4, 4);
            SendMessageW(list, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, gl as isize);
            ST.with_borrow_mut(|st| st.rows = (0..400).map(|i| crate::Row { name: format!("f{i}"), dir: false, size: 0, time: 0, icon: -1, thumb: -2, hdr: false, grp: (i / 200) as i8 }).collect());
            let paint = || {
                let screen = GetDC(ptr::null_mut());
                let dc = CreateCompatibleDC(screen);
                let bmp = CreateCompatibleBitmap(screen, 800, 500);
                let old = SelectObject(dc, bmp as _);
                SendMessageW(list, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
                SelectObject(dc, old);
                DeleteObject(bmp as _);
                DeleteDC(dc);
                ReleaseDC(ptr::null_mut(), screen);
            };
            let origin = || { let mut p = POINT { x: 0, y: 0 }; SendMessageW(list, LVM_GETORIGIN, 0, &mut p as *mut _ as isize); p.y };
            fill_icon_groups(list, false);
            paint();
            let asked = ASKED.get();
            assert!(asked > 0 && asked < 200, "{asked} pictures asked for, of 400");
            SendMessageW(list, LVM_SCROLL, 0, 900);
            let was = origin();
            assert!(was > 0);
            let mark = |set: Option<isize>| {
                let mut it: LVITEMW = std::mem::zeroed();
                (it.mask, it.iItem) = (LVIF_PARAM, 5);
                if let Some(v) = set { it.lParam = v; SendMessageW(list, LVM_SETITEMW, 0, &it as *const _ as isize); }
                SendMessageW(list, LVM_GETITEMW, 0, &mut it as *mut _ as isize);
                it.lParam
            };
            mark(Some(7));
            fill_icon_groups(list, true);
            assert_eq!((origin(), mark(None)), (was, 7), "the same items stay");
            ST.with_borrow_mut(|st| st.rows[399].name = "new".into());
            fill_icon_groups(list, true);
            assert_eq!((origin(), mark(None)), (was, 0), "a changed folder is filled again, in place");
            fill_icon_groups(list, false);
            assert_eq!(origin(), 0);
            DestroyWindow(h);
            ImageList_Destroy(gl);
            ST.with_borrow_mut(|st| st.rows.clear());
        }
    }

    /// A real grouped SysListView32 laid out like the grouped icon view: LVM_SETGROUPMETRICS must give a folded
    /// group the same heading row height as an unfolded one. Needs the common controls v6 manifest of the binary.
    #[test]
    fn group_metrics_make_folded_headings_as_tall_as_unfolded_ones() {
        unsafe fn group(list: HWND, id: usize, state: u32, state_mask: u32) {
            let mut g: LVGROUP = std::mem::zeroed();
            g.cbSize = size_of::<LVGROUP>() as u32;
            g.mask = LVGF_STATE;
            g.iGroupId = id as i32;
            g.stateMask = state_mask;
            g.state = state;
            SendMessageW(list, LVM_SETGROUPINFO, id, &g as *const _ as isize);
        }
        unsafe {
            init_scale();
            let inst = GetModuleHandleW(ptr::null());
            let cls = w("RustExplorerHeadingTest");
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(DefWindowProcW);
            wc.hInstance = inst;
            wc.lpszClassName = cls.as_ptr();
            RegisterClassW(&wc);
            let h = CreateWindowExW(0, cls.as_ptr(), ptr::null(), WS_OVERLAPPEDWINDOW, 0, 0, 900, 600, ptr::null_mut(), ptr::null_mut(), inst, ptr::null());
            assert!(!h.is_null());
            let list = CreateWindowExW(0, w("SysListView32").as_ptr(), ptr::null(), WS_CHILD | WS_VISIBLE | LVS_ICON | LVS_SHAREIMAGELISTS, 0, 0, 860, 560, h, ptr::null_mut(), inst, ptr::null());
            assert!(!list.is_null());
            let f = font(14, 400, ui_face());
            SendMessageW(list, WM_SETFONT, f as usize, 1);
            for (i, title) in ["Today", "Yesterday", "Last week"].iter().enumerate() {
                let mut text = w(title);
                let mut g: LVGROUP = std::mem::zeroed();
                g.cbSize = size_of::<LVGROUP>() as u32;
                g.mask = LVGF_HEADER | LVGF_GROUPID | LVGF_STATE;
                g.pszHeader = text.as_mut_ptr();
                g.cchHeader = title.encode_utf16().count() as i32;
                g.iGroupId = i as i32 + 1;
                g.stateMask = LVGS_COLLAPSIBLE;
                g.state = LVGS_COLLAPSIBLE;
                SendMessageW(list, LVM_INSERTGROUP, usize::MAX, &g as *const _ as isize);
            }
            for i in 0..6usize {
                let mut text = w(&format!("item {i}"));
                let mut it: LVITEMW = std::mem::zeroed();
                it.mask = LVIF_TEXT | LVIF_GROUPID | LVIF_IMAGE;
                it.iItem = i as i32;
                it.pszText = text.as_mut_ptr();
                it.iGroupId = (i / 2) as i32 + 1;
                it.iImage = I_IMAGENONE;
                SendMessageW(list, LVM_INSERTITEMW, 0, &it as *const _ as isize);
            }
            SendMessageW(list, LVM_ENABLEGROUPVIEW, 1, 0);
            fit_group_metrics(list);
            let row = sc(ROW_H);
            let open = icon_heading_bands(list);
            assert_eq!(open.len(), 3);
            for &(_, r, folded) in &open {
                assert_eq!(r.bottom - r.top, row, "unfolded heading");
                assert!(!folded);
            }
            group(list, 2, LVGS_COLLAPSIBLE | LVGS_COLLAPSED, LVGS_COLLAPSED);
            let folded = icon_heading_bands(list);
            assert_eq!(folded.len(), 3);
            for &(_, r, _) in &folded {
                assert_eq!(r.bottom - r.top, row, "folded heading");
            }
            assert!(folded[1].2, "second heading is the folded one");
            assert_eq!((folded[1].1.top, folded[1].1.bottom), (open[1].1.top, open[1].1.bottom), "folded heading keeps its place and height");
            // a click anywhere in the folded row folds/unfolds that group, not its neighbour
            assert_eq!(heading_at(list, 10, folded[1].1.top + row / 2), Some(1));
            DestroyWindow(h);
        }
    }
}

#[cfg(test)]
mod tip_tests {
    use super::*;

    #[test]
    fn every_toolbar_button_has_a_tooltip() {
        // unit tests read Russian (lang!() in t!)
        assert_eq!(tip_text(BACK), "Назад");
        assert_eq!(tip_text(FWD), "Вперёд");
        assert_eq!(tip_text(UP), "Вверх");
        assert_eq!(tip_text(RELOAD), "Обновить");
        assert_eq!(tip_text(NEW), "Создать");
        assert_eq!(tip_text(SEARCH), "Поиск");
        assert_eq!(tip_text(VIEW), "Просмотр");
        assert_eq!(tip_text(SIDE), "Панель сведений");
        assert_eq!(tip_text(MORE), "Меню папки");
        assert_eq!(tip_text(PLUS), "Новая вкладка");
        assert_eq!(tip_text(CMD), "Вырезать");
        assert_eq!(tip_text(CMD + 1), "Копировать");
        assert_eq!(tip_text(CMD + 2), "Вставить");
        assert_eq!(tip_text(CMD + 3), "Переименовать");
        assert_eq!(tip_text(CMD + 4), "Удалить");
        assert_eq!(tip_text(CMD + 5), "Открыть PowerShell здесь");
        assert_eq!(tip_text(CMD + 6), "Открыть PowerShell от имени администратора");
        assert_eq!(tip_text(TAB), "");
        assert_eq!(tip_text(CRUMB), "");
        assert_eq!(tip_text(CLOSE), "");
    }

    #[test]
    fn tooltip_sits_under_the_button_and_stays_on_screen() {
        let area = RECT { left: 0, top: 0, right: 1000, bottom: 800 };
        let btn = RECT { left: 100, top: 40, right: 136, bottom: 76 };
        // centered under the button
        assert_eq!(tip_pos(btn, (80, 30), area, 6), (78, 82));
        // near the right edge it shifts left, and near the bottom it flips above the button
        let edge = RECT { left: 960, top: 780, right: 996, bottom: 790 };
        assert_eq!(tip_pos(edge, (80, 30), area, 6), (920, 744));
        // never left of the work area
        assert_eq!(tip_pos(RECT { left: 0, top: 40, right: 20, bottom: 76 }, (120, 30), area, 6), (0, 82));
    }

    #[test]
    fn toolbar_keys_map_to_their_boxes() {
        let l = layout(1200, 1);
        let box_of = |r: Option<RECT>| r.map(|r| (r.left, r.top, r.right, r.bottom));
        assert_eq!(box_of(key_rect(&l, BACK)), box_of(Some(l.back)));
        assert_eq!(box_of(key_rect(&l, NEW)), box_of(Some(l.new)));
        assert_eq!(box_of(key_rect(&l, MORE)), box_of(Some(l.more)));
        assert_eq!(box_of(key_rect(&l, CMD + 2)), box_of(l.cmds.get(2).copied()));
        assert_eq!(box_of(key_rect(&l, TAB)), None);
        assert_eq!(box_of(key_rect(&l, CMD_END)), None);
    }

    /// WCAG 2.x relative luminance of a COLORREF (0x00BBGGRR).
    fn luminance(c: u32) -> f64 {
        let lin = |v: u32| {
            let s = v as f64 / 255.0;
            if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(c & 0xFF) + 0.7152 * lin((c >> 8) & 0xFF) + 0.0722 * lin((c >> 16) & 0xFF)
    }

    /// The tooltip paints its label with `pal().text` on `pal().bg`. That pair must stay legible in every style,
    /// otherwise a fix for one theme (e.g. forcing white for dark mode) would break the light ones.
    #[test]
    fn tooltip_label_contrasts_with_its_background_in_every_theme() {
        use winrust_common::style::{PALS, MAC_LIGHT};
        let mut palettes: Vec<(String, u32, u32)> = PALS.iter().enumerate()
            .map(|(i, p)| (format!("PALS[{i}]"), p.bg, p.text)).collect();
        palettes.push(("MAC_LIGHT".into(), MAC_LIGHT.bg, MAC_LIGHT.text));
        for (name, bg, text) in palettes {
            let (a, b) = (luminance(bg), luminance(text));
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(ratio >= 4.5, "{name}: tooltip text {text:#08X} on {bg:#08X} has only {ratio:.2}:1 contrast");
        }
    }
}

#[cfg(test)]
mod new_button_tests {
    use super::*;

    #[test]
    fn new_button_sits_between_reload_and_the_command_buttons() {
        set_dpi(96);
        ST.with_borrow_mut(|st| st.dir = PathBuf::from(r"C:\Users"));
        let l = layout(sc(900), 1);
        assert!(l.new.right > l.new.left, "the New button is shown in a folder");
        assert!(l.new.left >= l.reload.right);
        assert_eq!(l.cmds.len(), 5);
        assert!(l.new.right <= l.cmds[0].left);
        assert!(l.cmds.windows(2).all(|p| p[0].right <= p[1].left));
        assert!(l.cmds[4].right <= l.pill.left);
        assert!(l.pill.right - l.pill.left >= sc(120), "the address pill keeps a usable width");
        let wide = layout(sc(980), 1);
        assert_eq!(wide.cmds.len(), 7, "the PowerShell buttons need a wider window");
        assert!(wide.cmds[6].right <= wide.pill.left && wide.pill.right - wide.pill.left >= l.pill.right - l.pill.left);
        let narrow = layout(sc(700), 1);
        assert!(narrow.cmds.is_empty() && narrow.new.right > narrow.new.left);
        assert!(narrow.pill.left >= narrow.new.right);
        ST.with_borrow_mut(|st| st.dir = PathBuf::from(THIS_PC));
        let pc = layout(sc(1000), 1);
        assert_eq!((pc.new.left, pc.new.right), (0, 0), "no New button in This PC");
    }
}

#[cfg(test)]
mod wheel_area_tests {
    use super::{in_list_area, RECT};
    #[test]
    fn ctrl_wheel_area_includes_the_list_and_its_left_margin() {
        let r = RECT { left: 100, top: 50, right: 500, bottom: 400 };
        assert!(in_list_area(r, 100, 50, 14));
        assert!(in_list_area(r, 499, 399, 14));
        assert!(in_list_area(r, 90, 200, 14), "the left margin strip belongs to the folder area");
        assert!(in_list_area(r, 86, 200, 14));
        assert!(!in_list_area(r, 85, 200, 14));
        assert!(!in_list_area(r, 500, 200, 14));
        assert!(!in_list_area(r, 200, 400, 14));
        assert!(!in_list_area(r, 200, 49, 14));
    }
}

#[cfg(test)]
mod link_ext_tests {
    use super::{empty_below_top, keep_link_ext};
    #[test]
    fn a_renamed_shortcut_stays_a_shortcut() {
        let f = |from: &str, new: &str| keep_link_ext(std::path::Path::new(from), new.into());
        assert_eq!(f(r"C:\d\a.lnk", "new"), "new.lnk");
        assert_eq!(f(r"C:\d\a.LNK", "new.lnk"), "new.lnk");
        assert_eq!(f(r"C:\d\a.url", "v1.2"), "v1.2.url");
        assert_eq!(f(r"C:\d\a.txt", "b"), "b");
    }
    #[test]
    fn empty_below_top_covers_only_the_gap_below_the_last_row() {
        assert_eq!(empty_below_top(28, None, 400), Some(28));
        assert_eq!(empty_below_top(28, Some(180), 400), Some(180));
        assert_eq!(empty_below_top(28, Some(10), 400), Some(28));
        assert_eq!(empty_below_top(28, Some(400), 400), None);
        assert_eq!(empty_below_top(28, Some(460), 400), None);
    }
}
