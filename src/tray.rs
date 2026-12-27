//! Tray icons. While Explorer is closed this window stands in for its taskbar, so programs
//! send their tray icons here. While Explorer is open the icons stay in Explorer's taskbar.

use crate::core::{parse_tray, TrayRequest};
use crate::util::*;
use std::cell::{Cell, RefCell};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::*;

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIN_SELECT: u32 = WM_USER;
const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;

struct TrayIcon {
    window: HWND,
    id: u32,
    guid: Option<[u8; 16]>,
    callback: u32,
    icon: HICON,
    tip: String,
    hidden: bool,
    version: u32,
}
impl Drop for TrayIcon {
    fn drop(&mut self) {
        if !self.icon.is_invalid() {
            unsafe { _ = DestroyIcon(self.icon) };
        }
    }
}

thread_local! {
    static HOST: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static ICONS: RefCell<Vec<TrayIcon>> = const { RefCell::new(Vec::new()) };
}

pub fn active() -> bool {
    !HOST.get().is_invalid()
}

pub fn start() {
    if active() {
        return;
    }
    unsafe {
        register(w!("Shell_TrayWnd"), Some(proc), WNDCLASS_STYLES(0));
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("Shell_TrayWnd"), None, WS_POPUP, 0, 0, 0, 0, None, None,
            Some(hinst()), None,
        );
        HOST.set(h.unwrap_or_default());
        // Asks every running program to add its icon again.
        _ = SendNotifyMessageW(HWND_BROADCAST, RegisterWindowMessageW(w!("TaskbarCreated")), WPARAM(0), LPARAM(0));
    }
}

pub fn stop() {
    let h = HOST.take();
    if !h.is_invalid() {
        unsafe { _ = DestroyWindow(h) };
    }
    drop(ICONS.take());
}

/// Icon and tooltip of everything that should be drawn.
pub fn visible() -> Vec<(usize, HICON, String)> {
    ICONS.with_borrow(|v| {
        v.iter().enumerate().filter(|(_, i)| !i.hidden && !i.icon.is_invalid()).map(|(n, i)| (n, i.icon, i.tip.clone())).collect()
    })
}

/// Drops icons whose program has gone without saying goodbye. True if any went.
pub fn sweep() -> bool {
    let gone = ICONS.with_borrow_mut(|v| {
        let (keep, gone): (Vec<_>, Vec<_>) = v.drain(..).partition(|i| unsafe { IsWindow(Some(i.window)) }.as_bool());
        *v = keep;
        gone
    });
    !gone.is_empty()
}

/// Passes a mouse event on to the program that owns the icon.
pub fn mouse(index: usize, message: u32) {
    let Some((window, id, callback, version)) =
        ICONS.with_borrow(|v| v.get(index).map(|i| (i.window, i.id, i.callback, i.version)))
    else {
        return;
    };
    let mut at = POINT::default();
    unsafe {
        _ = GetCursorPos(&mut at);
        let send = |event: u32| {
            let (w, l) = if version >= 4 {
                ((at.x as u16 as usize) | (at.y as u16 as usize) << 16, (event as isize & 0xffff) | (id as isize & 0xffff) << 16)
            } else {
                (id as usize, event as isize)
            };
            _ = PostMessageW(Some(window), callback, WPARAM(w), LPARAM(l));
        };
        if message != WM_MOUSEMOVE {
            // Lets the program bring its own window or menu to the front.
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            _ = AllowSetForegroundWindow(pid);
        }
        if message != WM_MOUSELEAVE {
            send(message);
        }
        if version >= 3 {
            match message {
                WM_LBUTTONUP => send(NIN_SELECT),
                WM_RBUTTONUP => send(WM_CONTEXTMENU),
                _ => {}
            }
        }
    }
}

/// A copy of the icon, or the program's own one if it can't be read.
fn copy_icon(h: u32, window: HWND) -> HICON {
    unsafe {
        if let Some(i) = CopyIcon(HICON(h as i32 as isize as *mut _)).ok().filter(|i| h != 0 && !i.is_invalid()) {
            return i;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let mut small = HICON::default();
        windows::Win32::UI::Shell::ExtractIconExW(w(process_path(pid)).p(), 0, None, Some(&mut small), 1);
        if small.is_invalid() { CopyIcon(app_icon()).unwrap_or_default() } else { small }
    }
}

fn handle(r: TrayRequest) -> bool {
    let window = HWND(r.window as i32 as isize as *mut _);
    let mut icon = r.icon.map(|h| copy_icon(h, window));
    let mut balloon = None;
    let ok = ICONS.with_borrow_mut(|v| {
        let at = v.iter().position(|i| match (r.guid, i.guid) {
            (Some(a), Some(b)) => a == b,
            _ => i.window == window && i.id == r.id,
        });
        let at = match (r.action, at) {
            (NIM_ADD, None) => {
                v.push(TrayIcon {
                    window, id: r.id, guid: r.guid, callback: 0, icon: HICON::default(), tip: String::new(), hidden: false, version: 0,
                });
                v.len() - 1
            }
            (NIM_ADD | NIM_MODIFY | NIM_SETVERSION, Some(at)) => at,
            (NIM_DELETE, Some(at)) => {
                v.remove(at);
                return true;
            }
            (3, Some(_)) => return true, // focus request
            _ => return false,
        };
        let i = &mut v[at];
        if r.action == NIM_SETVERSION {
            i.version = r.version;
            return true;
        }
        if r.action == NIM_ADD {
            i.window = window;
            i.id = r.id;
        }
        if let Some(c) = r.callback {
            i.callback = c;
        }
        if let Some(new) = icon.take() {
            let old = std::mem::replace(&mut i.icon, new);
            if !old.is_invalid() {
                unsafe { _ = DestroyIcon(old) };
            }
        }
        if let Some(t) = r.tip {
            i.tip = t;
        }
        if let Some(h) = r.hidden {
            i.hidden = h;
        }
        balloon = r.balloon.map(|b| (b, i.callback, i.version, i.id));
        true
    });
    if let Some(i) = icon {
        unsafe { _ = DestroyIcon(i) }; // the request was refused
    }
    if let Some(((title, body), callback, version, id)) = balloon {
        if !body.is_empty() {
            let (w, l) = if version >= 4 {
                (0, NIN_BALLOONUSERCLICK as isize | (id as isize & 0xffff) << 16)
            } else {
                (id as usize, NIN_BALLOONUSERCLICK as isize)
            };
            crate::bar::toast(&title, &body, Some((window, callback, w, l)));
        }
    }
    ok
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if m == WM_COPYDATA && lp.0 != 0 {
            let d = &*(lp.0 as *const COPYDATASTRUCT);
            if d.dwData == 1 && !d.lpData.is_null() {
                let bytes = std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize);
                let ok = parse_tray(bytes).is_some_and(handle);
                crate::bar::redraw_all();
                return LRESULT(ok as isize);
            }
            return LRESULT(0);
        }
        DefWindowProcW(h, m, wp, lp)
    }
}
