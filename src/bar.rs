//! The taskbars, one per monitor, and the program's hidden control window.

use crate::core::{fold, App};
use crate::desktop::{self, monitors};
use crate::launch::{explorer_running, launch, open};
use crate::launcher::{self, Action};
use crate::popup::*;
use crate::status::{self, Status};
use crate::util::*;
use crate::logic::{Arrow, Zone};
use crate::{calendar, keys, notify, settings, snap, spaces, switcher, tray, update, watch};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::DataExchange::AddClipboardFormatListener;
use windows::Win32::System::Power::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The control window. A newer version finds and closes an older one by this name.
pub const CLASS: PCWSTR = w!("ExplorerRustBar");
const STRIP: PCWSTR = w!("ExplorerRustStrip");
const TITLE: &str = concat!("ExplorerRust taskbar ", env!("CARGO_PKG_VERSION"));
const APPBAR: u32 = WM_APP + 1;
const TOGGLE: u32 = WM_APP + 2;
/// Explorer is about to start: hand the tray and desktop back.
pub const STEP_ASIDE: u32 = WM_APP + 3;
const STATUS: u32 = WM_APP + 4;
const PREVIEW_CLICKED: u32 = WM_APP + 5;
const PIN_ICON: u32 = WM_APP + 6;
const UPDATE_FOUND: u32 = WM_APP + 7;
const UPDATE_GO: u32 = WM_APP + 8;
const SWITCH: u32 = WM_APP + 9;
const NOTES: u32 = WM_APP + 10;
const NOTE_CLICKED: u32 = WM_APP + 11;
/// Set on PIN_ICON when it carries an icon instead of a bitmap.
const PLAIN_ICON: usize = 1 << 31;
const TICK: usize = 1;
const REBUILD: usize = 2;
const HOVER: usize = 3;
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
    program: String,
    id: String,
    monitor: HMONITOR,
    /// Asking for attention.
    flash: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Spot {
    Start,
    Files,
    Pin(usize),
    Window(isize),
    /// A virtual desktop, and the button that adds one.
    Space(usize),
    AddSpace,
    Tray(usize),
    Network,
    Volume,
    Battery,
    Clock,
}

struct Bar {
    hwnd: HWND,
    monitor: HMONITOR,
    area: RECT,
    primary: bool,
    font: HFONT,
    small: HFONT,
    hover: Cell<Option<Spot>>,
    behind: Cell<bool>,
}
impl Drop for Bar {
    fn drop(&mut self) {
        unsafe {
            _ = DeleteObject(self.font.into());
            _ = DeleteObject(self.small.into());
        }
    }
}

struct Shared {
    control: HWND,
    force_bottom: bool,
    folder: HICON,
    bars: RefCell<Vec<Rc<Bar>>>,
    wins: RefCell<Vec<Win>>,
    active: Cell<HWND>,
    clock: RefCell<[String; 3]>,
    status: Cell<Status>,
    pins: RefCell<Vec<(App, Icon)>>,
    pins_version: Cell<usize>,
    /// The settings that the bars show now.
    applied: RefCell<settings::Settings>,
    /// Whether Explorer was running when the bars were last placed.
    with_explorer: Cell<bool>,
    /// Seconds without Explorer. We take over its tray and desktop only once it stays away.
    away: Cell<i32>,
    minimized: RefCell<Vec<isize>>,
    /// The apps behind the latest notifications.
    notes: RefCell<Vec<String>>,
    shell_hook: u32,
    explorer_restarted: u32,
}

thread_local!(static S: OnceCell<Shared> = const { OnceCell::new() });
fn with<R: Default>(f: impl FnOnce(&Shared) -> R) -> R {
    S.with(|b| b.get().map(f).unwrap_or_default())
}
fn bar_of(h: HWND) -> Option<Rc<Bar>> {
    with(|s| s.bars.borrow().iter().find(|b| b.hwnd == h).cloned())
}
fn bars() -> Vec<Rc<Bar>> {
    with(|s| s.bars.borrow().clone())
}
pub fn redraw_all() {
    bars().iter().for_each(|b| redraw(b.hwnd));
}
fn at_bottom() -> bool {
    with(|s| s.force_bottom) || settings::get().bottom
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
        register(CLASS, Some(control_proc), WNDCLASS_STYLES(0));
        register(STRIP, Some(proc), WNDCLASS_STYLES(0));
        let control = match CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, CLASS, w(TITLE).p(), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst()), None,
        ) {
            Ok(h) => h,
            Err(e) => {
                message(None, &format!("The taskbar could not start.\n\n{e}"), MB_ICONERROR);
                return;
            }
        };
        S.with(|s| {
            _ = s.set(Shared {
                control, force_bottom: bottom, folder: type_icon(std::path::Path::new("folder"), true, false),
                bars: Default::default(), wins: Default::default(), active: Default::default(),
                clock: Default::default(), status: Default::default(), pins: Default::default(),
                pins_version: Cell::new(0), applied: RefCell::new(settings::get()), with_explorer: Cell::new(true), away: Cell::new(0),
                minimized: Default::default(), notes: Default::default(), shell_hook: RegisterWindowMessageW(w!("SHELLHOOK")),
                explorer_restarted: RegisterWindowMessageW(w!("TaskbarCreated")),
            });
        });
        _ = RegisterShellHookWindow(control);
        crate::shellops::dark_menus();
        build();
        tick();
        load_pins();
        SetTimer(Some(control), TICK, 1000, None);
        // These fail harmlessly when another program already owns the shortcut.
        let ours = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        _ = RegisterHotKey(Some(control), 1, ours, VK_SPACE.0 as u32);
        _ = RegisterHotKey(Some(control), 2, ours, VK_V.0 as u32);
        spaces::restore_saved();
        snap_keys(settings::get().snap_keys);
        _ = AddClipboardFormatListener(control);
        launcher::create();
        status::watch(control, STATUS);
        keys::enable(settings::get().win_key, settings::get().alt_tab);
        keys::start(control, TOGGLE, SWITCH);
        update::watch(control, UPDATE_FOUND);
        watch::start(bottom);
        crate::install::refresh();
        if watch::restarted() {
            toast("ExplorerRust was restarted", "It had stopped unexpectedly. The reason is in crash.log.", None);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub fn quit() {
    with(|s| unsafe { _ = PostMessageW(Some(s.control), WM_CLOSE, WPARAM(0), LPARAM(0)) });
}

// ---- Bars and screen space ----

fn appbar(h: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: h, uCallbackMessage: APPBAR, ..Default::default() }
}

fn tear_down() {
    let old = with(|s| s.bars.take());
    for b in old {
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut appbar(b.hwnd));
            _ = DestroyWindow(b.hwnd);
        }
    }
}

/// Makes one bar for each monitor that should have one.
fn build() {
    hide_tip();
    tear_down();
    let all = settings::get().all_monitors;
    for (monitor, area) in monitors() {
        // The main monitor always starts at 0,0.
        let primary = area.left == 0 && area.top == 0;
        if !primary && !all {
            continue;
        }
        unsafe {
            let Ok(h) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, STRIP, w!("ExplorerRust taskbar"), WS_POPUP, area.left,
                area.top, 100, 40, None, None, Some(hinst()), None,
            ) else {
                continue;
            };
            let bar = Bar {
                hwnd: h, monitor, area, primary, font: make_font(h, 13, 400), small: make_font(h, 11, 400),
                hover: Cell::new(None), behind: Cell::new(false),
            };
            with(|s| s.bars.borrow_mut().push(Rc::new(bar)));
            SHAppBarMessage(ABM_NEW, &mut appbar(h));
        }
    }
    with(|s| s.with_explorer.set(explorer_running()));
    dock();
}

/// Reserves a strip of each screen, so maximized windows don't go under the bars.
fn dock() {
    let bottom = at_bottom();
    for b in bars() {
        let cy = scale(b.hwnd, HEIGHT);
        let mut d = appbar(b.hwnd);
        d.rc = b.area;
        let trim = |r: &mut RECT| {
            if bottom {
                r.top = r.bottom - cy
            } else {
                r.bottom = r.top + cy
            }
        };
        d.uEdge = if bottom { ABE_BOTTOM } else { ABE_TOP };
        trim(&mut d.rc);
        unsafe {
            if with(|s| s.with_explorer.get()) {
                SHAppBarMessage(ABM_QUERYPOS, &mut d);
                trim(&mut d.rc);
                SHAppBarMessage(ABM_SETPOS, &mut d);
            } else {
                reserve(bottom, b.area, cy);
            }
            let r = d.rc;
            _ = SetWindowPos(
                b.hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            redraw(b.hwnd);
        }
    }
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
        _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut area as *mut _ as *mut _), no_save);
        let size = size_of::<MINIMIZEDMETRICS>() as u32;
        let mut m = MINIMIZEDMETRICS { cbSize: size, ..Default::default() };
        if SystemParametersInfoW(SPI_GETMINIMIZEDMETRICS, size, Some(&mut m as *mut _ as *mut _), no_save).is_ok() {
            m.iArrange = MINIMIZEDMETRICS_ARRANGE(m.iArrange.0 | ARW_HIDE);
            _ = SystemParametersInfoW(SPI_SETMINIMIZEDMETRICS, size, Some(&mut m as *mut _ as *mut _), no_save);
        }
    }
}

/// Undoes `reserve` when the bars go away and Explorer isn't there to do it.
fn release_space() {
    if explorer_running() {
        return;
    }
    for (_, mut r) in monitors() {
        unsafe {
            _ = SystemParametersInfoW(
                SPI_SETWORKAREA, 0, Some(&mut r as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
    }
}

// ---- Standing in for Explorer ----

const EXPLORER_KEYS: [(i32, HOT_KEY_MODIFIERS, VIRTUAL_KEY); 13] = [
    (10, MOD_WIN, VK_E), (11, MOD_WIN, VK_R), (12, MOD_WIN, VK_D),
    (20, MOD_WIN, VK_LEFT), (21, MOD_WIN, VK_RIGHT), (22, MOD_WIN, VK_UP), (23, MOD_WIN, VK_DOWN),
    (24, WIN_SHIFT, VK_LEFT), (25, WIN_SHIFT, VK_RIGHT),
    (30, WIN_CTRL, VK_LEFT), (31, WIN_CTRL, VK_RIGHT), (32, WIN_CTRL, VK_D), (33, WIN_CTRL, VK_F4),
];
const WIN_SHIFT: HOT_KEY_MODIFIERS = HOT_KEY_MODIFIERS(MOD_WIN.0 | MOD_SHIFT.0);
const WIN_CTRL: HOT_KEY_MODIFIERS = HOT_KEY_MODIFIERS(MOD_WIN.0 | MOD_CONTROL.0);
/// Where Ctrl+Alt and the keys 1 to 9 of the number pad put a window.
const PAD: [Zone; 9] = [
    Zone::BottomLeft, Zone::Bottom, Zone::BottomRight, Zone::Left, Zone::Max, Zone::Right, Zone::TopLeft, Zone::Top, Zone::TopRight,
];

fn snap_keys(on: bool) {
    let control = with(|s| Some(s.control)).unwrap_or_default();
    for i in 0..PAD.len() {
        unsafe {
            _ = if on {
                RegisterHotKey(Some(control), 41 + i as i32, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_NUMPAD1.0 as u32 + i as u32)
            } else {
                UnregisterHotKey(Some(control), 41 + i as i32)
            };
        }
    }
}

fn spaces_on() -> bool {
    standing_in() && settings::get().spaces
}

fn standing_in() -> bool {
    tray::active()
}

fn take_over() {
    tray::start();
    if settings::get().desktop {
        desktop::show();
        // The desktop has just covered the screen; put the bars back on top of it.
        for b in bars() {
            put_behind(&b, true);
            put_behind(&b, false);
        }
    }
    let control = with(|s| Some(s.control)).unwrap_or_default();
    for (id, with, k) in EXPLORER_KEYS {
        unsafe { _ = RegisterHotKey(Some(control), id, with | MOD_NOREPEAT, k.0 as u32) };
    }
    if settings::get().notifications {
        notify::start(control, NOTES);
    }
    redraw_all();
}

fn step_aside() {
    if standing_in() {
        tray::stop();
        desktop::hide();
        spaces::end();
        notify::stop();
        let control = with(|s| Some(s.control)).unwrap_or_default();
        for (id, _, _) in EXPLORER_KEYS {
            unsafe { _ = UnregisterHotKey(Some(control), id) };
        }
        redraw_all();
    }
}

/// Follows Explorer coming and going.
fn follow_explorer() {
    let here = explorer_running();
    let (was_here, away) = with(|s| (s.with_explorer.replace(here), s.away.get()));
    if here {
        with(|s| s.away.set(0));
        if standing_in() {
            step_aside();
        }
        if !was_here {
            build();
        }
        return;
    }
    if was_here {
        dock();
    }
    with(|s| s.away.set(away + 1));
    // Windows often restarts Explorer by itself, so give it a moment first.
    if away + 1 >= 4 && !standing_in() {
        take_over();
    }
}

/// Win+D: minimizes everything, or brings the same windows back.
fn show_desktop() {
    let back = with(|s| s.minimized.take());
    if !back.is_empty() {
        for h in back {
            unsafe { _ = ShowWindowAsync(hwnd(h), SW_SHOWNOACTIVATE) };
        }
        return;
    }
    let open: Vec<isize> = with(|s| s.wins.borrow().iter().filter(|w| !unsafe { IsIconic(w.hwnd) }.as_bool()).map(|w| raw(w.hwnd)).collect());
    for h in &open {
        unsafe { _ = ShowWindowAsync(hwnd(*h), SW_MINIMIZE) };
    }
    with(|s| *s.minimized.borrow_mut() = open);
}

pub fn toast(title: &str, body: &str, reply: Option<(HWND, u32, usize, isize)>) {
    if let Some(b) = bars().into_iter().find(|b| b.primary) {
        let mut r = RECT::default();
        unsafe { _ = GetWindowRect(b.hwnd, &mut r) };
        let bottom = at_bottom();
        show_toast(title, body, POINT { x: r.right, y: if bottom { r.top } else { r.bottom } }, bottom, reply);
    }
}

/// Shows what apps have to say, unless something fills the whole screen.
fn show_notes(control: HWND) {
    let new = notify::take();
    if !standing_in() || bars().iter().any(|b| b.primary && b.behind.get()) {
        return;
    }
    for n in new {
        let at = with(|s| {
            let mut v = s.notes.borrow_mut();
            v.push(n.id.clone());
            v.len() - 1
        });
        let (title, body) = match (n.app.is_empty(), n.text.split_once('\n')) {
            (true, Some((t, b))) => (t.to_string(), b.to_string()),
            _ => (n.app.clone(), n.text.clone()),
        };
        toast(&title, &body, Some((control, NOTE_CLICKED, at, 0)));
    }
}
/// Opens the app that a notification came from.
fn open_note(at: usize) {
    let Some(id) = with(|s| s.notes.borrow().get(at).cloned()).filter(|i| !i.is_empty()) else { return };
    let open = with(|s| s.wins.borrow().iter().find(|w| w.id == id).map(|w| w.hwnd));
    match (open, launcher::find_app("", &id)) {
        (Some(h), _) => switcher::activate(h),
        (None, Some(a)) => {
            let running = with(|s| s.wins.borrow().iter().find(|w| belongs_to(w, &a)).map(|w| w.hwnd));
            running.map_or_else(|| launch(a), switcher::activate);
        }
        _ => {}
    }
}

// ---- Windows ----

pub fn belongs_on_bar(h: HWND) -> bool {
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

/// Every window a person can switch to, the front one first.
pub fn windows_in_order() -> Vec<HWND> {
    let mut v: Vec<HWND> = Vec::new();
    unsafe { _ = EnumWindows(Some(collect), LPARAM(&mut v as *mut _ as isize)) };
    v
}

fn draw_icon(dc: HDC, i: &Icon, x: i32, y: i32, size: i32) {
    match i {
        Icon::Icon(h) => unsafe { _ = DrawIconEx(dc, x, y, *h, size, size, 0, None, DI_NORMAL) },
        Icon::Bitmap(h) => draw_bitmap(dc, *h, x, y, size),
        Icon::None => round(dc, &rect(x, y, size, size), size / 5, line()),
    }
}
pub fn draw_window_icon(dc: HDC, h: HWND, x: i32, y: i32, size: i32) {
    with(|s| draw_icon(dc, s.wins.borrow().iter().find(|w| w.hwnd == h).map_or(&Icon::None, |w| &w.icon), x, y, size));
}

/// Brings the window list and clock up to date. `renew` also reloads that window's icon.
fn sync(renew: HWND) {
    unsafe {
        let mut now: Vec<HWND> = Vec::new();
        _ = EnumWindows(Some(collect), LPARAM(&mut now as *mut _ as isize));
        // Slow parts first: they can let other messages in, so nothing may be borrowed yet.
        let known: Vec<HWND> = with(|s| s.wins.borrow().iter().map(|w| w.hwnd).collect());
        let mut icons: Vec<(HWND, Icon, String, String)> = now
            .iter()
            .filter(|h| **h == renew || !known.contains(h))
            .map(|h| (*h, icon_of(*h), program_of(*h), app_id(*h)))
            .collect();
        let front = GetForegroundWindow();
        let clock = clock_text();
        with(|s| {
            let mut changed = !icons.is_empty();
            let mut wins = s.wins.borrow_mut();
            let before = wins.len();
            wins.retain(|w| now.contains(&w.hwnd));
            changed |= wins.len() != before;
            // EnumWindows goes front to back; new windows join on the right in opening order.
            for h in now.into_iter().rev() {
                let title = window_text(h);
                let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
                let new = icons.iter().position(|i| i.0 == h).map(|i| icons.swap_remove(i));
                match wins.iter_mut().find(|w| w.hwnd == h) {
                    Some(w) => {
                        changed |= w.title != title || w.monitor != monitor || (h == front && w.flash);
                        w.title = title;
                        // A minimized window has no place of its own; it stays where it was.
                        if !IsIconic(h).as_bool() {
                            w.monitor = monitor;
                        }
                        w.flash &= h != front;
                        if let Some(n) = new {
                            w.icon = n.1;
                        }
                    }
                    None => {
                        let (icon, program, id) = new.map_or((Icon::None, String::new(), String::new()), |n| (n.1, n.2, n.3));
                        wins.push(Win { hwnd: h, title, icon, program, id, monitor, flash: false });
                    }
                }
            }
            drop(wins);
            changed |= s.active.replace(front) != front;
            changed |= s.clock.replace(clock.clone()) != clock;
            if changed {
                redraw_all();
            }
        });
    }
}

fn tick() {
    spaces::sweep();
    sync(HWND::default());
    if tray::sweep() {
        redraw_all();
    }
    step_behind_full_screen();
}

/// Explorer reports full-screen games and videos. While it is closed we look for ourselves.
fn step_behind_full_screen() {
    if with(|s| s.with_explorer.get()) {
        return;
    }
    unsafe {
        let front = GetForegroundWindow();
        let mut r = RECT::default();
        _ = GetWindowRect(front, &mut r);
        let mut class = [0u16; 64];
        GetClassNameW(front, &mut class);
        let class = from_wide(&class);
        // The bare desktop fills the screen too, but it isn't a full-screen program.
        let ours = class.starts_with("ExplorerRust") || matches!(class.as_str(), "Progman" | "WorkerW" | "#32769") || front == GetDesktopWindow();
        for b in bars() {
            let a = b.area;
            let covers = !ours && r.left <= a.left && r.top <= a.top && r.right >= a.right && r.bottom >= a.bottom
                && GetWindowLongPtrW(front, GWL_STYLE) as u32 & WS_CAPTION.0 != WS_CAPTION.0;
            put_behind(&b, covers);
        }
    }
}
fn put_behind(b: &Bar, behind: bool) {
    if b.behind.replace(behind) != behind {
        let z = if behind { HWND_BOTTOM } else { HWND_TOPMOST };
        unsafe { _ = SetWindowPos(b.hwnd, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
    }
}

/// The id Windows uses for a Store app's window, or for a program that sets its own.
fn app_id(h: HWND) -> String {
    unsafe {
        SHGetPropertyStoreForWindow::<IPropertyStore>(h)
            .and_then(|s| s.GetValue(&PKEY_AppUserModel_ID))
            .map(|v| v.to_string())
            .unwrap_or_default()
    }
}

fn program_of(h: HWND) -> String {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    process_path(pid)
}

fn icon_of(h: HWND) -> Icon {
    unsafe {
        let mut class = [0u16; 64];
        let n = GetClassNameW(h, &mut class) as usize;
        if String::from_utf16_lossy(&class[..n]) == "ApplicationFrameWindow" {
            // Store apps share one host program, so ask the shell which app this is.
            let id = app_id(h);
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
        let path = program_of(h);
        if !path.is_empty() {
            let i = file_icon(&path);
            if !i.is_invalid() {
                return Icon::Icon(i);
            }
        }
        Icon::None
    }
}

// ---- Pinned apps ----

fn load_pins() {
    let pins = settings::get().pins;
    let version = with(|s| {
        let old: std::collections::HashMap<String, Icon> = s.pins.take().into_iter().map(|(a, i)| (a.target, i)).collect();
        let mut old = old;
        *s.pins.borrow_mut() = pins.iter().map(|a| (a.clone(), old.remove(&a.target).unwrap_or(Icon::None))).collect();
        s.pins_version.set(s.pins_version.get() + 1);
        s.pins_version.get()
    });
    redraw_all();
    let control = with(|s| raw(s.control));
    std::thread::spawn(move || {
        let _com = Com::new();
        for (i, a) in pins.iter().enumerate() {
            let icon = item_bitmap(&a.target, 32).or_else(|| item_bitmap(a.shortcut.as_deref()?, 32));
            let (kind, icon) = match (icon, &a.program) {
                (Some(b), _) => (0, b.0 as isize),
                (None, Some((exe, _))) => (PLAIN_ICON, file_icon(exe).0 as isize),
                _ => continue,
            };
            unsafe { _ = PostMessageW(Some(hwnd(control)), PIN_ICON, WPARAM(version << 32 | kind | i), LPARAM(icon)) };
        }
    });
}

pub fn is_pinned(a: &App) -> bool {
    settings::get().pins.iter().any(|p| p.target == a.target)
}
pub fn toggle_pin(a: &App) {
    settings::change(|s| {
        let before = s.pins.len();
        s.pins.retain(|p| p.target != a.target);
        if s.pins.len() == before {
            s.pins.push(a.clone());
        }
    });
}

fn belongs_to(w: &Win, a: &App) -> bool {
    let same_program = a.program.as_ref().is_some_and(|(p, _)| p.eq_ignore_ascii_case(&w.program)) && !w.program.is_empty();
    same_program || (!w.id.is_empty() && a.target.strip_prefix("shell:AppsFolder\\") == Some(w.id.as_str()))
}

/// The app behind a window: the launcher's own entry when there is one, else the program file.
fn app_of(h: HWND) -> Option<App> {
    let (program, id) = with(|s| s.wins.borrow().iter().find(|w| w.hwnd == h).map(|w| (w.program.clone(), w.id.clone())))?;
    launcher::find_app(&program, &id).or_else(|| {
        let name = std::path::Path::new(&program).file_stem()?.to_string_lossy().into_owned();
        Some(App { folded: fold(&name), name, target: program.clone(), shortcut: None, program: Some((program, String::new())) })
    })
}

fn use_pin(i: usize, new: bool) {
    let found = with(|s| {
        let pins = s.pins.borrow();
        let a = &pins.get(i)?.0;
        let open = s.wins.borrow().iter().find(|w| belongs_to(w, a)).map(|w| w.hwnd);
        Some((a.clone(), open))
    });
    match found {
        Some((_, Some(h))) if !new => switch_to(h),
        Some((a, _)) => launch(a),
        None => {}
    }
}

fn move_pin(i: usize, by: isize) {
    settings::change(|s| {
        let to = i.saturating_add_signed(by);
        if i < s.pins.len() && to < s.pins.len() {
            s.pins.swap(i, to);
        }
    });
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

// ---- Layout and drawing ----

fn spots(b: &Bar) -> Vec<(Spot, RECT)> {
    let s = |v| scale(b.hwnd, v);
    let r = client(b.hwnd);
    let pad = s(4);
    let cy = r.bottom - 2 * pad;
    let mut v = vec![(Spot::Start, rect(s(6), pad, s(42), cy)), (Spot::Files, rect(s(50), pad, s(42), cy))];
    // From the right: clock, battery, volume, network, tray icons.
    let mut right = r.right;
    let mut take = |spot: Spot, cx: i32| {
        right -= cx;
        v.push((spot, rect(right, pad, cx, cy)));
        right
    };
    take(Spot::Clock, s(88));
    if with(|x| !x.clock.borrow()[2].is_empty()) {
        take(Spot::Battery, s(46));
    }
    take(Spot::Volume, s(32));
    take(Spot::Network, s(32));
    if b.primary {
        for (i, _, _) in tray::visible().iter().rev() {
            if take(Spot::Tray(*i), s(26)) < r.right / 2 {
                break;
            }
        }
    }
    if b.primary && spaces_on() {
        if spaces::count() < spaces::MOST {
            take(Spot::AddSpace, s(24));
        }
        for i in (0..spaces::count()).rev() {
            take(Spot::Space(i), s(24));
        }
    }
    let right = right - s(8);
    let mut left = s(96);
    for i in 0..with(|x| x.pins.borrow().len()) {
        if left + s(40) > right / 2 {
            break;
        }
        v.push((Spot::Pin(i), rect(left, pad, s(38), cy)));
        left += s(40);
    }
    left += s(8);
    let own = settings::get().own_windows && bars().len() > 1;
    let shown: Vec<isize> = with(|x| x.wins.borrow().iter().filter(|w| !own || w.monitor == b.monitor).map(|w| raw(w.hwnd)).collect());
    if !shown.is_empty() {
        let each = ((right - left) / shown.len() as i32).clamp(1, s(190));
        v.extend(shown.iter().enumerate().map(|(i, h)| (Spot::Window(*h), rect(left + each * i as i32, pad, (each - s(3)).max(1), cy))));
    }
    v
}

fn spot_at(b: &Bar, x: i32, y: i32) -> Option<(Spot, RECT)> {
    // The bar's outer edge belongs to the buttons too, so a mouse thrown at it still hits.
    let r = client(b.hwnd);
    let pad = scale(b.hwnd, 4);
    let y = y.clamp(pad, (r.bottom - pad - 1).max(pad));
    let x = x.max(scale(b.hwnd, 6));
    spots(b).into_iter().find(|(_, r)| inside(r, x, y))
}

fn draw(b: &Bar, dc: HDC, r: RECT) {
    let s = |v| scale(b.hwnd, v);
    fill(dc, &r, bg());
    let edge = if at_bottom() { 0 } else { r.bottom - 1 };
    fill(dc, &rect(0, edge, r.right, 1), line());
    let trays = tray::visible();
    with(|x| {
        let wins = x.wins.borrow();
        let pins = x.pins.borrow();
        let clock = x.clock.borrow();
        let picture = |i: &Icon, px: i32, y: i32, size: i32| draw_icon(dc, i, px, y, size);
        for (spot, r) in spots(b) {
            let hot = b.hover.get() == Some(spot);
            let mid = |size: i32| (r.top + r.bottom - size) / 2;
            let center = |size: i32| (r.left + r.right - size) / 2;
            if hot && !matches!(spot, Spot::Window(_)) || (spot == Spot::Start && launcher::visible()) {
                round(dc, &r, s(8), hover());
            }
            match spot {
                Spot::Start => {
                    let (q, gap) = (s(8), s(2));
                    let (x, y) = (center(2 * q + gap), mid(2 * q + gap));
                    for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        round(dc, &rect(x + i * (q + gap), y + j * (q + gap), q, q), s(3), accent());
                    }
                }
                Spot::Files => unsafe { _ = DrawIconEx(dc, center(s(22)), mid(s(22)), x.folder, s(22), s(22), 0, None, DI_NORMAL) },
                Spot::Pin(i) => {
                    if let Some((a, icon)) = pins.get(i) {
                        picture(icon, center(s(22)), mid(s(22)), s(22));
                        if wins.iter().any(|w| belongs_to(w, a)) {
                            round(dc, &rect(center(s(10)), r.bottom - s(3), s(10), s(3)), s(2), accent());
                        }
                    }
                }
                Spot::Window(h) => {
                    let Some(w) = wins.iter().find(|w| raw(w.hwnd) == h) else { continue };
                    let active = w.hwnd == x.active.get();
                    if active || hot || w.flash {
                        round(dc, &r, s(8), if w.flash { mix(bg(), accent(), 60) } else if active { field() } else { hover() });
                    }
                    if active {
                        round(dc, &rect(r.left + s(10), r.bottom - s(3), (r.right - r.left - s(20)).max(s(4)), s(3)), s(2), accent());
                    }
                    let isz = s(18);
                    let ix = r.left + s(9).min((r.right - r.left - isz).max(0) / 2);
                    picture(&w.icon, ix, mid(isz), isz);
                    let tx = ix + isz + s(8);
                    if r.right - tx > s(24) {
                        let c = if unsafe { IsIconic(w.hwnd) }.as_bool() { muted() } else { ink() };
                        text(dc, b.font, &w.title, RECT { left: tx, right: r.right - s(6), ..r }, c, DT_LEFT);
                    }
                }
                Spot::Tray(i) => {
                    if let Some((_, icon, _)) = trays.iter().find(|t| t.0 == i) {
                        unsafe { _ = DrawIconEx(dc, center(s(16)), mid(s(16)), *icon, s(16), s(16), 0, None, DI_NORMAL) };
                    }
                }
                Spot::Space(i) => {
                    let on = i == spaces::current();
                    let r = rect(r.left + s(1), mid(s(22)), s(22), s(22));
                    round(dc, &r, s(6), if on { accent() } else if hot { hover() } else { field() });
                    text(dc, b.small, &(i + 1).to_string(), r, if on { rgb(255, 255, 255) } else { ink() }, DT_CENTER);
                }
                Spot::AddSpace => text(dc, b.font, "+", r, muted(), DT_CENTER),
                Spot::Network => status::draw_network(dc, b.hwnd, r, x.status.get().net, ink()),
                Spot::Volume => status::draw_volume(dc, b.hwnd, r, x.status.get().volume, ink()),
                Spot::Battery => text(dc, b.small, &clock[2], r, muted(), DT_CENTER),
                Spot::Clock => {
                    let half = (r.top + r.bottom) / 2;
                    let right = RECT { right: r.right - s(12), ..r };
                    text(dc, b.font, &clock[0], RECT { bottom: half + s(1), ..right }, ink(), DT_RIGHT);
                    text(dc, b.small, &clock[1], RECT { top: half, ..right }, muted(), DT_RIGHT);
                }
            }
        }
    });
}

// ---- Mouse ----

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
    hide_tip();
    let mut p = POINT::default();
    unsafe { _ = GetCursorPos(&mut p) };
    crate::shellops::popup(owner, p, items)
}

fn screen_rect(h: HWND, r: RECT) -> RECT {
    let mut p = POINT { x: r.left, y: r.top };
    unsafe { _ = ClientToScreen(h, &mut p) };
    rect(p.x, p.y, r.right - r.left, r.bottom - r.top)
}

/// Opens search on the monitor the person is working on.
fn toggle_launcher(on: Option<HWND>) {
    hide_tip();
    let all = bars();
    let bar = on.and_then(|h| all.iter().find(|b| b.hwnd == h)).or_else(|| {
        let mut p = POINT::default();
        unsafe { _ = GetCursorPos(&mut p) };
        let m = unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST) };
        all.iter().find(|b| b.monitor == m).or(all.first())
    });
    if let Some(b) = bar {
        let mut r = RECT::default();
        unsafe { _ = GetWindowRect(b.hwnd, &mut r) };
        launcher::toggle(r, at_bottom());
        redraw_all();
    }
}

pub fn check_for_updates() {
    let control = with(|s| Some(s.control)).unwrap_or_default();
    update::ask_now(control, UPDATE_FOUND);
}

pub fn open_clipboard() {
    launcher::hide();
    toggle_launcher(None);
    launcher::show_clipboard();
}

fn show_hover_tip(b: &Bar) {
    let Some(spot) = b.hover.get() else { return };
    let Some((_, r)) = spots(b).into_iter().find(|s| s.0 == spot) else { return };
    let anchor = screen_rect(b.hwnd, r);
    let label = match spot {
        Spot::Window(h) => {
            let title = with(|s| s.wins.borrow().iter().find(|w| raw(w.hwnd) == h).map(|w| w.title.clone())).unwrap_or_default();
            let live = settings::get().previews.then(|| (hwnd(h), with(|s| Some(s.control)).unwrap_or_default(), PREVIEW_CLICKED));
            return show_tip(anchor, &title, live);
        }
        Spot::Start => "Search and apps".into(),
        Spot::Files => "File manager".into(),
        Spot::Pin(i) => with(|s| s.pins.borrow().get(i).map(|p| p.0.name.clone())).unwrap_or_default(),
        Spot::Space(i) => format!("Desktop {}", i + 1),
        Spot::AddSpace => "New desktop".into(),
        Spot::Tray(i) => tray::visible().into_iter().find(|t| t.0 == i).map(|t| t.2).unwrap_or_default(),
        Spot::Network => match with(|s| s.status.get()).net {
            status::Net::Off => "Not connected".into(),
            status::Net::Local => "Connected, no internet".into(),
            status::Net::Wired => "Connected".into(),
            status::Net::Wifi => "Connected over Wi-Fi".into(),
        },
        Spot::Volume => match with(|s| s.status.get()).volume {
            Some((v, muted)) => format!("Volume {v}%{}", if muted { ", muted" } else { "" }),
            None => "No sound device".into(),
        },
        Spot::Battery => "Battery".into(),
        Spot::Clock => unsafe {
            let mut d = [0u16; 120];
            GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, None, PCWSTR::null(), Some(&mut d), PCWSTR::null());
            from_wide(&d)
        },
    };
    if !label.is_empty() {
        show_tip(anchor, &label, None);
    }
}

/// Does something with the virtual desktops, then shows the result.
fn space(change: impl FnOnce()) {
    if spaces_on() {
        change();
        tick();
        redraw_all();
    }
}

fn click(b: &Bar, spot: Spot, r: RECT) {
    hide_tip();
    match spot {
        Spot::Start => toggle_launcher(Some(b.hwnd)),
        Spot::Files => open_file_manager(None),
        Spot::Pin(i) => use_pin(i, false),
        Spot::Window(h) => {
            switch_to(hwnd(h));
            tick();
        }
        Spot::Tray(_) => {}
        Spot::Space(i) => space(|| spaces::go(i)),
        Spot::AddSpace => space(spaces::add),
        Spot::Network => {
            let mut p = POINT::default();
            unsafe { _ = GetCursorPos(&mut p) };
            status::network_menu(b.hwnd, p);
        }
        Spot::Volume => status::show_slider(screen_rect(b.hwnd, r)),
        Spot::Battery => open("ms-settings:batterysaver", "", None),
        Spot::Clock => calendar::toggle(screen_rect(b.hwnd, r)),
    }
}

fn right_click(b: &Bar, spot: Option<Spot>) {
    let h = b.hwnd;
    match spot {
        Some(Spot::Window(w)) => {
            let w = hwnd(w);
            let small = unsafe { IsIconic(w) }.as_bool();
            let app = app_of(w);
            let pin = match &app {
                Some(a) if is_pinned(a) => "Unpin from the taskbar",
                _ => "Pin to the taskbar",
            };
            let places: Vec<(usize, String)> = if spaces_on() {
                (0..spaces::count()).filter(|i| *i != spaces::current()).map(|i| (100 + i, format!("Move to desktop {}", i + 1))).collect()
            } else {
                Vec::new()
            };
            let mut items = vec![(1, if small { "Restore" } else { "Minimize" }), (3, pin)];
            items.extend(places.iter().map(|p| (p.0, p.1.as_str())));
            items.extend([(0, ""), (2, "Close")]);
            match menu(h, &items) {
                i @ 100.. => space(|| spaces::send(w, i - 100)),
                1 => unsafe { _ = ShowWindowAsync(w, if small { SW_RESTORE } else { SW_MINIMIZE }) },
                2 => unsafe { _ = PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0)) },
                3 => app.iter().for_each(toggle_pin),
                _ => {}
            }
        }
        Some(Spot::Pin(i)) => {
            let Some(a) = with(|s| s.pins.borrow().get(i).map(|p| p.0.clone())) else { return };
            match menu(h, &[(1, "Open a new window"), (0, ""), (2, "Move left"), (3, "Move right"), (4, "Unpin from the taskbar")]) {
                1 => use_pin(i, true),
                2 => move_pin(i, -1),
                3 => move_pin(i, 1),
                4 => toggle_pin(&a),
                _ => {}
            }
        }
        Some(Spot::Volume) => match menu(h, &[(1, "Mute or unmute"), (2, "Sound settings")]) {
            1 => status::toggle_mute(),
            2 => open("ms-settings:sound", "", None),
            _ => {}
        },
        Some(Spot::Tray(_)) => {}
        Some(Spot::Space(i)) => {
            let last = spaces::count() < 2;
            if menu(h, &[(if last { 0 } else { 1 }, "Close this desktop, keep its windows")]) == 1 {
                space(|| spaces::remove(i));
            }
        }
        _ => {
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
    }
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(b) = bar_of(h) else { return unsafe { DefWindowProcW(h, m, wp, lp) } };
    let at = || spot_at(&b, lo(lp.0), hi(lp.0));
    // Tray icons get every mouse event themselves.
    if matches!(m, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MOUSEMOVE) {
        if let Some((Spot::Tray(i), _)) = at() {
            if m != WM_MOUSEMOVE {
                hide_tip();
            }
            tray::mouse(i, m);
        }
    }
    unsafe {
        match m {
            WM_PAINT => paint(h, |dc, r| draw(&b, dc, r)),
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEMOVE => {
                let spot = at().map(|s| s.0);
                if b.hover.replace(spot) != spot {
                    redraw(h);
                    // With a tip already open, the next one follows at once.
                    SetTimer(Some(h), HOVER, if tip_visible() { 60 } else { 450 }, None);
                }
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0,
                };
                _ = TrackMouseEvent(&mut t);
            }
            WM_MOUSELEAVE => {
                b.hover.set(None);
                _ = KillTimer(Some(h), HOVER);
                redraw(h);
            }
            WM_TIMER => {
                _ = KillTimer(Some(h), HOVER);
                show_hover_tip(&b);
            }
            WM_LBUTTONUP => {
                _ = KillTimer(Some(h), HOVER);
                if let Some((s, r)) = at() {
                    click(&b, s, r);
                }
            }
            WM_MBUTTONUP => match at().map(|s| s.0) {
                Some(Spot::Window(w)) => _ = PostMessageW(Some(hwnd(w)), WM_CLOSE, WPARAM(0), LPARAM(0)),
                Some(Spot::Pin(i)) => use_pin(i, true),
                Some(Spot::Volume) => status::toggle_mute(),
                _ => {}
            },
            WM_RBUTTONUP => {
                _ = KillTimer(Some(h), HOVER);
                right_click(&b, at().map(|s| s.0));
            }
            WM_MOUSEWHEEL => {
                let mut p = POINT { x: lo(lp.0), y: hi(lp.0) };
                _ = ScreenToClient(h, &mut p);
                if matches!(spot_at(&b, p.x, p.y), Some((Spot::Volume, _))) {
                    status::step_volume(hi(wp.0 as isize) > 0);
                }
            }
            APPBAR => match wp.0 as u32 {
                ABN_POSCHANGED => dock(),
                ABN_FULLSCREENAPP => put_behind(&b, lp.0 != 0),
                _ => {}
            },
            WM_ACTIVATE => _ = SHAppBarMessage(ABM_ACTIVATE, &mut appbar(h)),
            WM_WINDOWPOSCHANGED => {
                SHAppBarMessage(ABM_WINDOWPOSCHANGED, &mut appbar(h));
                return DefWindowProcW(h, m, wp, lp);
            }
            WM_CLOSE => {}
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}

/// Applies changed settings to everything this process shows.
fn apply_settings() {
    settings::load();
    let new = settings::get();
    let mut old = with(|s| Some(s.applied.replace(new.clone()))).unwrap_or_default();
    // These only matter to the file manager.
    (old.thumbnails, old.preview_pane, old.folder_sizes) = (new.thumbnails, new.preview_pane, new.folder_sizes);
    crate::settings_ui::refresh();
    if old == new {
        return;
    }
    keys::enable(new.win_key, new.alt_tab);
    if old.snap_keys != new.snap_keys {
        snap_keys(new.snap_keys);
    }
    if !new.spaces {
        spaces::end();
    }
    if !new.notifications {
        notify::stop();
    } else if standing_in() {
        notify::start(with(|s| Some(s.control)).unwrap_or_default(), NOTES);
    }
    if standing_in() {
        if settings::get().desktop && desktop::visible() {
            desktop::refresh();
        } else if settings::get().desktop {
            desktop::show();
        } else {
            desktop::hide();
        }
    }
    hide_tip();
    load_pins(); // also redraws the bars
    if (old.bottom, old.all_monitors) != (new.bottom, new.all_monitors) {
        build();
    }
    launcher::refresh();
}

extern "system" fn control_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (hook, restarted) = with(|s| (s.shell_hook, s.explorer_restarted));
    if hook == 0 {
        return unsafe { DefWindowProcW(h, m, wp, lp) };
    }
    unsafe {
        match m {
            WM_TIMER if wp.0 == REBUILD => {
                _ = KillTimer(Some(h), REBUILD);
                build();
            }
            WM_TIMER => {
                follow_explorer();
                tick();
            }
            WM_HOTKEY => match wp.0 {
                1 => toggle_launcher(None),
                2 if settings::get().clipboard => open_clipboard(),
                10 => open_file_manager(None),
                11 => toggle_launcher(None),
                12 => show_desktop(),
                20..=23 => snap::arrow([Arrow::Left, Arrow::Right, Arrow::Up, Arrow::Down][wp.0 - 20]),
                24 => snap::to_monitor(-1),
                25 => snap::to_monitor(1),
                30 => space(|| spaces::step(-1)),
                31 => space(|| spaces::step(1)),
                32 => space(spaces::add),
                33 => space(|| spaces::remove(spaces::current())),
                41..=49 => snap::place(PAD[wp.0 - 41]),
                _ => {}
            },
            TOGGLE => toggle_launcher(None),
            SWITCH => switcher::command(wp.0),
            NOTES => show_notes(h),
            NOTE_CLICKED => open_note(wp.0),
            STATUS => {
                with(|s| s.status.set(Status::unpack(wp.0)));
                redraw_all();
            }
            PREVIEW_CLICKED => {
                let w = hwnd(wp.0 as isize);
                if IsIconic(w).as_bool() || GetForegroundWindow() != w {
                    switch_to(w);
                }
            }
            PIN_ICON => {
                let icon = if wp.0 & PLAIN_ICON != 0 { Icon::Icon(HICON(lp.0 as *mut _)) } else { Icon::Bitmap(HBITMAP(lp.0 as *mut _)) };
                with(|s| {
                    if wp.0 >> 32 == s.pins_version.get() {
                        if let Some(p) = s.pins.borrow_mut().get_mut(wp.0 & 0xffff) {
                            p.1 = icon;
                        }
                    }
                });
                redraw_all();
            }
            UPDATE_FOUND => {
                if let Some(v) = update::found() {
                    toast(&format!("ExplorerRust {v} is available"), "Click here to install it now.", Some((h, UPDATE_GO, 0, 0)));
                }
            }
            UPDATE_GO => {
                toast("Installing the update", "The taskbar will restart in a moment.", None);
                update::install_in_background(with(|s| s.force_bottom));
            }
            STEP_ASIDE => {
                step_aside();
                with(|s| s.away.set(-15)); // time for Explorer to start
            }
            WM_CLIPBOARDUPDATE => launcher::clipboard_changed(h),
            WM_DISPLAYCHANGE => _ = SetTimer(Some(h), REBUILD, 700, None),
            WM_CLOSE => _ = DestroyWindow(h),
            WM_ENDSESSION if wp.0 != 0 => tear_down(),
            WM_DESTROY => {
                // Gives the reserved strips of screen back.
                step_aside();
                tear_down();
                release_space();
                PostQuitMessage(0);
            }
            _ if m == hook => {
                let code = wp.0 as u32; // 0x8006 is HSHELL_FLASH
                if code == 0x8006 {
                    with(|s| {
                        for w in s.wins.borrow_mut().iter_mut().filter(|w| raw(w.hwnd) == lp.0) {
                            w.flash = w.hwnd != GetForegroundWindow();
                        }
                    });
                    redraw_all();
                } else {
                    sync(if code & 0x7fff == HSHELL_REDRAW { HWND(lp.0 as *mut _) } else { HWND::default() });
                }
            }
            // Our own stand-in tray sends this message too; only Explorer's counts.
            _ if m == restarted => {
                if explorer_running() {
                    step_aside();
                    with(|s| s.with_explorer.set(true));
                    build();
                }
            }
            _ if m == settings::changed_message() => apply_settings(),
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
