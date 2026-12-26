//! The taskbar: start button, open windows, battery and clock.

use crate::launch::{explorer_running, open};
use crate::launcher::{self, Action};
use crate::util::*;
use std::cell::{Cell, OnceCell, RefCell};
use windows::core::{w, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Power::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("ExplorerRustBar");
const TITLE: &str = concat!("ExplorerRust taskbar ", env!("CARGO_PKG_VERSION"));
const APPBAR: u32 = WM_APP + 1;
const TOGGLE: u32 = WM_APP + 2;
const HOTKEY: i32 = 1;
const HEIGHT: i32 = 42;

enum Icon {
    None,
    Icon(HICON),
    Bitmap(HBITMAP),
}
impl Drop for Icon {
    fn drop(&mut self) {
        unsafe {
            match self {
                Icon::Icon(i) => _ = DestroyIcon(*i),
                Icon::Bitmap(b) => _ = DeleteObject((*b).into()),
                Icon::None => {}
            }
        }
    }
}

struct Win {
    hwnd: HWND,
    title: String,
    icon: Icon,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Spot {
    Start,
    Files,
    Window(usize),
    Clock,
}

struct Bar {
    hwnd: HWND,
    bottom: bool,
    font: Cell<HFONT>,
    small: Cell<HFONT>,
    folder: HICON,
    wins: RefCell<Vec<Win>>,
    active: Cell<HWND>,
    hover: Cell<Option<Spot>>,
    clock: RefCell<[String; 3]>,
    shell_hook: u32,
    explorer_restarted: u32,
    /// Whether Explorer was running when the bar was last placed.
    with_explorer: Cell<bool>,
}

thread_local!(static B: OnceCell<Bar> = const { OnceCell::new() });
fn with(f: impl FnOnce(&Bar)) {
    B.with(|b| {
        if let Some(b) = b.get() {
            f(b)
        }
    });
}

pub fn run(bottom: bool) {
    unsafe {
        // A second start opens the panel of the bar that is already running.
        let _one = CreateMutexW(None, false, w!("Local\\ExplorerRustBar"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Some(h) = FindWindowW(CLASS, None).ok().filter(|h| window_text(*h) != TITLE) {
                // Another version is running: ask it to close, then take its place.
                _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                for _ in 0..100 {
                    if !IsWindow(Some(h)).as_bool() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            } else if let Ok(h) = FindWindowW(CLASS, None) {
                let mut pid = 0;
                GetWindowThreadProcessId(h, Some(&mut pid));
                _ = AllowSetForegroundWindow(pid);
                _ = PostMessageW(Some(h), TOGGLE, WPARAM(0), LPARAM(0));
                return;
            }
        }
        register(CLASS, Some(proc), WNDCLASS_STYLES(0));
        let h = match CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, CLASS, w(TITLE).p(), WS_POPUP,
            0, 0, 100, 40, None, None, Some(hinst()), None,
        ) {
            Ok(h) => h,
            Err(e) => {
                message(None, &format!("The taskbar could not start.\n\n{e}"), MB_ICONERROR);
                return;
            }
        };
        B.with(|b| {
            _ = b.set(Bar {
                hwnd: h, bottom, font: Default::default(), small: Default::default(),
                folder: type_icon(std::path::Path::new("folder"), true, false),
                wins: Default::default(), active: Default::default(), hover: Default::default(),
                clock: Default::default(),
                shell_hook: RegisterWindowMessageW(w!("SHELLHOOK")),
                explorer_restarted: RegisterWindowMessageW(w!("TaskbarCreated")),
                with_explorer: Cell::new(true),
            });
        });
        _ = RegisterShellHookWindow(h);
        crate::shellops::dark_menus();
        dock(true);
        tick();
        _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        SetTimer(Some(h), 1, 1000, None);
        // Fails harmlessly when another program already owns the shortcut.
        _ = RegisterHotKey(Some(h), HOTKEY, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_SPACE.0 as u32);
        launcher::create();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub fn quit() {
    with(|b| unsafe { _ = PostMessageW(Some(b.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) });
}

fn appbar(h: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: h, uCallbackMessage: APPBAR, ..Default::default() }
}

/// Reserves a strip of the screen, so maximized windows don't go under the bar.
fn dock(register: bool) {
    with(|b| unsafe {
        for (slot, px) in [(&b.font, 13), (&b.small, 11)] {
            let old = slot.replace(make_font(b.hwnd, px, 400));
            if !old.is_invalid() {
                _ = DeleteObject(old.into());
            }
        }
        let mut d = appbar(b.hwnd);
        if register {
            SHAppBarMessage(ABM_NEW, &mut d);
        }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        _ = GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY), &mut mi);
        let cy = scale(b.hwnd, HEIGHT);
        d.rc = mi.rcMonitor;
        let trim = |r: &mut RECT| {
            if b.bottom {
                r.top = r.bottom - cy
            } else {
                r.bottom = r.top + cy
            }
        };
        d.uEdge = if b.bottom { ABE_BOTTOM } else { ABE_TOP };
        trim(&mut d.rc);
        SHAppBarMessage(ABM_QUERYPOS, &mut d);
        trim(&mut d.rc);
        SHAppBarMessage(ABM_SETPOS, &mut d);
        let r = d.rc;
        b.with_explorer.set(explorer_running());
        if !b.with_explorer.get() {
            reserve(b.bottom, mi.rcMonitor, cy);
        }
        _ = SetWindowPos(b.hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
        redraw(b.hwnd);
    });
}

/// Explorer normally keeps windows clear of taskbars and hides minimized ones.
/// While it is closed, ask Windows for the same directly. Nothing is saved: it lasts until sign-out
/// or until Explorer starts again and takes over.
fn reserve(bottom: bool, mut area: RECT, cy: i32) {
    if bottom {
        area.bottom -= cy
    } else {
        area.top += cy
    }
    let no_save = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    unsafe {
        let mut now = RECT::default();
        _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut now as *mut _ as *mut _), no_save);
        if now != area {
            _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut area as *mut _ as *mut _), no_save);
        }
        let size = size_of::<MINIMIZEDMETRICS>() as u32;
        let mut m = MINIMIZEDMETRICS { cbSize: size, ..Default::default() };
        if SystemParametersInfoW(SPI_GETMINIMIZEDMETRICS, size, Some(&mut m as *mut _ as *mut _), no_save).is_ok() {
            m.iArrange = MINIMIZEDMETRICS_ARRANGE(m.iArrange.0 | ARW_HIDE);
            _ = SystemParametersInfoW(SPI_SETMINIMIZEDMETRICS, size, Some(&mut m as *mut _ as *mut _), no_save);
        }
    }
}

/// Undoes `reserve` when the bar goes away and Explorer isn't there to do it.
fn release() {
    if explorer_running() {
        return;
    }
    unsafe {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        _ = GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY), &mut mi);
        _ = SystemParametersInfoW(
            SPI_SETWORKAREA, 0, Some(&mut mi.rcMonitor as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
}

fn belongs_on_bar(h: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
        if !ex.contains(WS_EX_APPWINDOW) {
            let owned = GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            if owned || ex.contains(WS_EX_TOOLWINDOW) || ex.contains(WS_EX_NOACTIVATE) {
                return false;
            }
        }
        // "Cloaked" windows are suspended Store apps or live on another virtual desktop.
        let mut cloaked = 0u32;
        _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        cloaked == 0 && GetWindowTextLengthW(h) > 0
    }
}

extern "system" fn collect(h: HWND, lp: LPARAM) -> BOOL {
    if belongs_on_bar(h) {
        unsafe { (*(lp.0 as *mut Vec<HWND>)).push(h) };
    }
    true.into()
}

/// Brings the window list and clock up to date. `renew` also reloads that window's icon.
fn sync(renew: HWND) {
    with(|b| unsafe {
        let mut now: Vec<HWND> = Vec::new();
        _ = EnumWindows(Some(collect), LPARAM(&mut now as *mut _ as isize));
        // Icons first: fetching one can let other messages in, so nothing may be borrowed yet.
        let known: Vec<HWND> = b.wins.borrow().iter().map(|w| w.hwnd).collect();
        let mut icons: Vec<(HWND, Icon)> =
            now.iter().filter(|h| **h == renew || !known.contains(h)).map(|h| (*h, icon_of(*h))).collect();
        let mut changed = !icons.is_empty();
        let mut wins = b.wins.borrow_mut();
        let before = wins.len();
        wins.retain(|w| now.contains(&w.hwnd));
        changed |= wins.len() != before;
        // EnumWindows goes front to back; new windows join on the right in opening order.
        for h in now.into_iter().rev() {
            let title = window_text(h);
            let icon = icons.iter().position(|i| i.0 == h).map(|i| icons.swap_remove(i).1);
            match wins.iter_mut().find(|w| w.hwnd == h) {
                Some(w) => {
                    if w.title != title {
                        w.title = title;
                        changed = true;
                    }
                    if let Some(i) = icon {
                        w.icon = i;
                    }
                }
                None => wins.push(Win { hwnd: h, title, icon: icon.unwrap_or(Icon::None) }),
            }
        }
        drop(wins);
        let front = GetForegroundWindow();
        changed |= b.active.replace(front) != front;
        let clock = clock_text();
        if *b.clock.borrow() != clock {
            *b.clock.borrow_mut() = clock;
            changed = true;
        }
        if changed {
            redraw(b.hwnd);
        }
    });
}
fn tick() {
    sync(HWND::default());
}

fn icon_of(h: HWND) -> Icon {
    unsafe {
        let mut class = [0u16; 64];
        let n = GetClassNameW(h, &mut class) as usize;
        if String::from_utf16_lossy(&class[..n]) == "ApplicationFrameWindow" {
            // Store apps share one host program, so ask the shell which app this is.
            let id = SHGetPropertyStoreForWindow::<IPropertyStore>(h)
                .and_then(|s| s.GetValue(&PKEY_AppUserModel_ID))
                .map(|v| v.to_string())
                .unwrap_or_default();
            if let Some(b) = (!id.is_empty()).then(|| item_bitmap(&format!("shell:AppsFolder\\{id}"), 32)).flatten() {
                return Icon::Bitmap(b);
            }
        }
        for kind in [ICON_BIG, ICON_SMALL2, ICON_SMALL] {
            let mut got = 0usize;
            let ok = SendMessageTimeoutW(
                h, WM_GETICON, WPARAM(kind as usize), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 60, Some(&mut got),
            );
            if ok.0 == 0 {
                break; // not responding
            }
            if got != 0 {
                if let Ok(i) = CopyIcon(HICON(got as *mut _)) {
                    return Icon::Icon(i);
                }
            }
        }
        for slot in [GCLP_HICON, GCLP_HICONSM] {
            let i = GetClassLongPtrW(h, slot);
            if i != 0 {
                if let Ok(i) = CopyIcon(HICON(i as *mut _)) {
                    return Icon::Icon(i);
                }
            }
        }
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buf = [0u16; 1024];
            let mut n = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
            _ = CloseHandle(p);
            if ok {
                let mut i = SHFILEINFOW::default();
                SHGetFileInfoW(
                    PCWSTR(buf.as_ptr()), Default::default(), Some(&mut i), size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_LARGEICON,
                );
                if !i.hIcon.is_invalid() {
                    return Icon::Icon(i.hIcon);
                }
            }
        }
        Icon::None
    }
}

/// Time, date and battery, in the user's own regional format.
fn clock_text() -> [String; 3] {
    unsafe {
        let (mut t, mut d) = ([0u16; 80], [0u16; 80]);
        GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, None, PCWSTR::null(), Some(&mut t));
        GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, None, PCWSTR::null(), Some(&mut d), PCWSTR::null());
        let mut p = SYSTEM_POWER_STATUS::default();
        let battery = if GetSystemPowerStatus(&mut p).is_ok() && p.BatteryFlag & 128 == 0 && p.BatteryLifePercent <= 100 {
            format!("{}{}%", if p.ACLineStatus == 1 { "+" } else { "" }, p.BatteryLifePercent)
        } else {
            String::new()
        };
        [from_wide(&t), from_wide(&d), battery]
    }
}

fn spots(b: &Bar) -> Vec<(Spot, RECT)> {
    let s = |v| scale(b.hwnd, v);
    let r = client(b.hwnd);
    let pad = s(4);
    let cy = r.bottom - 2 * pad;
    let mut v = vec![(Spot::Start, rect(s(6), pad, s(42), cy)), (Spot::Files, rect(s(50), pad, s(42), cy))];
    let clock = s(if b.clock.borrow()[2].is_empty() { 92 } else { 138 });
    v.push((Spot::Clock, rect(r.right - clock, 0, clock, r.bottom)));
    let n = b.wins.borrow().len() as i32;
    if n > 0 {
        let left = s(102);
        let each = ((r.right - clock - s(8) - left) / n).clamp(1, s(190));
        v.extend((0..n).map(|i| (Spot::Window(i as usize), rect(left + each * i, pad, (each - s(3)).max(1), cy))));
    }
    v
}

fn spot_at(b: &Bar, x: i32, y: i32) -> Option<Spot> {
    spots(b).into_iter().find(|(_, r)| inside(r, x, y)).map(|s| s.0)
}

fn draw(b: &Bar, dc: HDC, r: RECT) {
    let s = |v| scale(b.hwnd, v);
    fill(dc, &r, BG);
    let edge = if b.bottom { 0 } else { r.bottom - 1 };
    fill(dc, &rect(0, edge, r.right, 1), LINE);
    let wins = b.wins.borrow();
    for (spot, r) in spots(b) {
        let hot = b.hover.get() == Some(spot);
        let mid = |size: i32| (r.top + r.bottom - size) / 2;
        match spot {
            Spot::Start => {
                if hot || launcher::visible() {
                    round(dc, &r, s(8), HOVER);
                }
                let (q, gap) = (s(8), s(2));
                let (x, y) = ((r.left + r.right - 2 * q - gap) / 2, mid(2 * q + gap));
                for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    round(dc, &rect(x + i * (q + gap), y + j * (q + gap), q, q), s(3), ACCENT);
                }
            }
            Spot::Files => {
                if hot {
                    round(dc, &r, s(8), HOVER);
                }
                let i = s(22);
                unsafe { _ = DrawIconEx(dc, (r.left + r.right - i) / 2, mid(i), b.folder, i, i, 0, None, DI_NORMAL) };
            }
            Spot::Window(i) => {
                let Some(w) = wins.get(i) else { continue };
                let active = w.hwnd == b.active.get();
                if active || hot {
                    round(dc, &r, s(8), if active { FIELD } else { HOVER });
                }
                let small = unsafe { IsIconic(w.hwnd) }.as_bool();
                if active {
                    round(dc, &rect(r.left + s(10), r.bottom - s(3), (r.right - r.left - s(20)).max(s(4)), s(3)), s(2), ACCENT);
                }
                let isz = s(18);
                let ix = r.left + s(9).min((r.right - r.left - isz).max(0) / 2);
                match &w.icon {
                    Icon::Icon(h) => unsafe { _ = DrawIconEx(dc, ix, mid(isz), *h, isz, isz, 0, None, DI_NORMAL) },
                    Icon::Bitmap(h) => draw_bitmap(dc, *h, ix, mid(isz), isz),
                    Icon::None => round(dc, &rect(ix, mid(isz), isz, isz), s(4), LINE),
                }
                let tx = ix + isz + s(8);
                if r.right - tx > s(24) {
                    let c = if small { MUTED } else { TEXT };
                    text(dc, b.font.get(), &w.title, RECT { left: tx, right: r.right - s(6), ..r }, c, DT_LEFT);
                }
            }
            Spot::Clock => {
                let [time, date, battery] = &*b.clock.borrow();
                let half = r.bottom / 2;
                let right = RECT { right: r.right - s(12), ..r };
                text(dc, b.font.get(), time, RECT { top: s(4), bottom: half + s(1), ..right }, TEXT, DT_RIGHT);
                text(dc, b.small.get(), date, RECT { top: half, bottom: r.bottom - s(4), ..right }, MUTED, DT_RIGHT);
                text(dc, b.small.get(), battery, RECT { right: r.left + s(42), ..r }, MUTED, DT_LEFT);
            }
        }
    }
}

fn window_at(i: usize) -> Option<HWND> {
    let mut h = None;
    with(|b| h = b.wins.borrow().get(i).map(|w| w.hwnd));
    h
}

/// Restores, brings forward, or minimizes the window, depending on its state.
fn switch_to(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            _ = ShowWindowAsync(h, SW_RESTORE);
            _ = SetForegroundWindow(h);
        } else if GetForegroundWindow() == h {
            _ = ShowWindowAsync(h, SW_MINIMIZE);
        } else {
            _ = SetForegroundWindow(h);
        }
    }
}

fn menu(owner: HWND, items: &[(usize, &str)]) -> usize {
    let mut p = POINT::default();
    unsafe { _ = GetCursorPos(&mut p) };
    crate::shellops::popup(owner, p, items)
}

fn toggle_launcher() {
    let (mut r, mut bottom) = (RECT::default(), false);
    with(|b| {
        unsafe { _ = GetWindowRect(b.hwnd, &mut r) };
        bottom = b.bottom;
        redraw(b.hwnd);
    });
    launcher::toggle(r, bottom);
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let (mut hook, mut restarted) = (0, 0);
        with(|b| (hook, restarted) = (b.shell_hook, b.explorer_restarted));
        let at = |lp: LPARAM| {
            let mut s = None;
            with(|b| s = spot_at(b, lo(lp.0), hi(lp.0)));
            s
        };
        match m {
            WM_PAINT if hook != 0 => with(|b| paint(h, |dc, r| draw(b, dc, r))),
            WM_ERASEBKGND => return LRESULT(1),
            WM_TIMER => {
                // Explorer was closed: reserve the bar's space ourselves. Its return is announced separately.
                let mut closed = false;
                with(|b| closed = b.with_explorer.get() && !explorer_running());
                if closed {
                    dock(false);
                }
                tick()
            }
            WM_HOTKEY | TOGGLE => toggle_launcher(),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEMOVE => {
                let spot = at(lp);
                with(|b| {
                    if b.hover.replace(spot) != spot {
                        redraw(h);
                    }
                });
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0,
                };
                _ = TrackMouseEvent(&mut t);
            }
            WM_MOUSELEAVE => with(|b| {
                b.hover.set(None);
                redraw(h);
            }),
            WM_LBUTTONUP => match at(lp) {
                Some(Spot::Start) => toggle_launcher(),
                Some(Spot::Files) => open_file_manager(None),
                Some(Spot::Window(i)) => {
                    if let Some(w) = window_at(i) {
                        switch_to(w);
                        tick();
                    }
                }
                Some(Spot::Clock) => open("ms-settings:dateandtime", "", None),
                None => {}
            },
            WM_MBUTTONUP => {
                if let Some(w) = at(lp).and_then(|s| if let Spot::Window(i) = s { window_at(i) } else { None }) {
                    _ = PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            WM_RBUTTONUP => match at(lp).and_then(|s| if let Spot::Window(i) = s { window_at(i) } else { None }) {
                Some(w) => {
                    let first = if IsIconic(w).as_bool() { "Restore" } else { "Minimize" };
                    match menu(h, &[(1, first), (0, ""), (2, "Close")]) {
                        1 => _ = ShowWindowAsync(w, if IsIconic(w).as_bool() { SW_RESTORE } else { SW_MINIMIZE }),
                        2 => _ = PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0)),
                        _ => {}
                    }
                }
                None => {
                    let mut items: Vec<(usize, &str)> = Vec::new();
                    for (i, (a, name)) in launcher::ACTIONS.iter().enumerate().filter(|a| launcher::offered(a.1 .0)) {
                        if matches!(a, Action::Lock | Action::Quit) {
                            items.push((0, ""));
                        }
                        items.push((i + 1, name));
                    }
                    let id = menu(h, &items);
                    if id > 0 {
                        launcher::run_action(launcher::ACTIONS[id - 1].0);
                    }
                }
            },
            APPBAR => match wp.0 as u32 {
                ABN_POSCHANGED => dock(false),
                ABN_FULLSCREENAPP => {
                    // Step behind full-screen games and videos.
                    let z = if lp.0 != 0 { HWND_BOTTOM } else { HWND_TOPMOST };
                    _ = SetWindowPos(h, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                _ => {}
            },
            WM_DISPLAYCHANGE | WM_DPICHANGED => dock(false),
            WM_ACTIVATE => _ = SHAppBarMessage(ABM_ACTIVATE, &mut appbar(h)),
            WM_WINDOWPOSCHANGED => {
                SHAppBarMessage(ABM_WINDOWPOSCHANGED, &mut appbar(h));
                return DefWindowProcW(h, m, wp, lp);
            }
            WM_CLOSE => _ = DestroyWindow(h),
            WM_ENDSESSION if wp.0 != 0 => _ = SHAppBarMessage(ABM_REMOVE, &mut appbar(h)),
            WM_DESTROY => {
                // Gives the reserved strip of screen back.
                SHAppBarMessage(ABM_REMOVE, &mut appbar(h));
                release();
                PostQuitMessage(0);
            }
            _ if hook != 0 && m == hook => {
                let code = wp.0 as u32 & 0x7fff;
                sync(if code == HSHELL_REDRAW { HWND(lp.0 as *mut _) } else { HWND::default() });
            }
            _ if restarted != 0 && m == restarted => dock(true),
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
