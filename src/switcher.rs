//! Alt+Tab with live pictures of the windows. The key hook in `keys` tells it what to do.

use crate::logic::tiles;
use crate::util::*;
use std::cell::{Cell, OnceCell, RefCell};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const HEAD: i32 = 30;
const EDGE: i32 = 12;

struct Tile {
    window: HWND,
    title: String,
    thumb: isize,
}
#[derive(Default)]
struct Switcher {
    hwnd: Cell<HWND>,
    tiles: RefCell<Vec<Tile>>,
    chosen: Cell<usize>,
    columns: Cell<usize>,
    width: Cell<i32>,
}
thread_local!(static W: OnceCell<Switcher> = const { OnceCell::new() });
fn with<R: Default>(f: impl FnOnce(&Switcher) -> R) -> R {
    W.with(|x| x.get().map(f).unwrap_or_default())
}

pub const NEXT: usize = 0;
pub const PREVIOUS: usize = 1;
pub const TAKE: usize = 2;
pub const CANCEL: usize = 3;

fn visible() -> bool {
    with(|w| unsafe { IsWindowVisible(w.hwnd.get()) }.as_bool())
}

pub fn command(what: usize) {
    match what {
        NEXT | PREVIOUS => {
            if !visible() {
                open(what == PREVIOUS);
            } else {
                with(|w| {
                    let n = w.tiles.borrow().len().max(1);
                    w.chosen.set((w.chosen.get() + if what == NEXT { 1 } else { n - 1 }) % n);
                    redraw(w.hwnd.get());
                });
            }
        }
        TAKE => take(),
        _ => close(),
    }
}

fn open(backwards: bool) {
    let list = crate::bar::windows_in_order();
    if list.is_empty() {
        return;
    }
    W.with(|w| {
        let w = w.get_or_init(Switcher::default);
        if w.hwnd.get().is_invalid() {
            register(w!("ExplorerRustSwitcher"), Some(proc), CS_DROPSHADOW);
            let h = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, w!("ExplorerRustSwitcher"), None, WS_POPUP, 0, 0, 10, 10,
                    None, None, Some(hinst()), None,
                )
            };
            w.hwnd.set(h.unwrap_or_default());
            round_corners(w.hwnd.get());
        }
    });
    with(|w| unsafe {
        let h = w.hwnd.get();
        let mut p = POINT::default();
        _ = GetCursorPos(&mut p);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        _ = GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut mi);
        let a = mi.rcWork;
        // Move first: sizes depend on the monitor's scaling.
        _ = SetWindowPos(h, None, a.left, a.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        let s = |v| scale(h, v);
        let (most_x, most_y) = ((a.right - a.left) * 9 / 10 - 2 * s(EDGE), (a.bottom - a.top) * 9 / 10 - 2 * s(EDGE));
        let (columns, width) = tiles(list.len(), most_x, most_y, &[s(280), s(230), s(180), s(140)]);
        let room = columns * (most_y / (width * 3 / 4)).max(1) as usize;
        w.columns.set(columns);
        w.width.set(width);
        // The current window comes first, so the next one is what the person wants.
        let front = GetForegroundWindow();
        let first = usize::from(list.first() == Some(&front));
        let shown: Vec<HWND> = list.into_iter().take(room).collect();
        w.chosen.set(if backwards { shown.len() - 1 } else { first.min(shown.len() - 1) });
        let rows = shown.len().div_ceil(columns) as i32;
        let (cx, cy) = (columns as i32 * width + 2 * s(EDGE), rows * (width * 3 / 4) + 2 * s(EDGE));
        let mut v = Vec::new();
        for (i, src) in shown.into_iter().enumerate() {
            let mut thumb = 0;
            if let Ok(t) = DwmRegisterThumbnail(h, src) {
                let size = DwmQueryThumbnailSourceSize(t).unwrap_or_default();
                if size.cx > 0 && size.cy > 0 && !IsIconic(src).as_bool() {
                    let r = tile(w, i);
                    let space = RECT { left: r.left + s(10), top: r.top + s(HEAD), right: r.right - s(10), bottom: r.bottom - s(10) };
                    let (sx, sy) = (space.right - space.left, space.bottom - space.top);
                    let k = (sx as f64 / size.cx as f64).min(sy as f64 / size.cy as f64).min(1.0);
                    let (tx, ty) = ((size.cx as f64 * k) as i32, (size.cy as f64 * k) as i32);
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                        rcDestination: rect(space.left + (sx - tx) / 2, space.top + (sy - ty) / 2, tx, ty), opacity: 255,
                        fVisible: true.into(), ..Default::default()
                    };
                    _ = DwmUpdateThumbnailProperties(t, &props);
                    thumb = t;
                } else {
                    _ = DwmUnregisterThumbnail(t);
                }
            }
            v.push(Tile { window: src, title: window_text(src), thumb });
        }
        *w.tiles.borrow_mut() = v;
        let (x, y) = ((a.left + a.right - cx) / 2, (a.top + a.bottom - cy) / 2);
        _ = SetWindowPos(h, Some(HWND_TOPMOST), x, y, cx, cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        redraw(h);
        SetTimer(Some(h), 1, 150, None);
    });
}

fn tile(w: &Switcher, i: usize) -> RECT {
    let (n, cx) = (w.columns.get().max(1), w.width.get());
    let edge = scale(w.hwnd.get(), EDGE);
    rect(edge + (i % n) as i32 * cx, edge + (i / n) as i32 * (cx * 3 / 4), cx, cx * 3 / 4)
}

fn close() {
    with(|w| unsafe {
        _ = KillTimer(Some(w.hwnd.get()), 1);
        _ = ShowWindow(w.hwnd.get(), SW_HIDE);
        for t in w.tiles.take() {
            if t.thumb != 0 {
                _ = DwmUnregisterThumbnail(t.thumb);
            }
        }
    });
}

fn take() {
    if !visible() {
        return;
    }
    let h = with(|w| w.tiles.borrow().get(w.chosen.get()).map(|t| t.window));
    close();
    if let Some(h) = h {
        activate(h);
    }
}

/// Windows only lets a program bring a window forward right after it had some input itself.
pub fn activate(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            _ = ShowWindowAsync(h, SW_RESTORE);
        }
        crate::keys::tap_unused();
        _ = SetForegroundWindow(h);
        if GetForegroundWindow() != h {
            SwitchToThisWindow(h, true);
        }
    }
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let at = || with(|w| (0..w.tiles.borrow().len()).find(|i| inside(&tile(w, *i), lo(lp.0), hi(lp.0))));
    unsafe {
        match m {
            WM_PAINT => with(|w| {
                paint(h, |dc, r| {
                    let s = |v| scale(h, v);
                    fill(dc, &r, line());
                    fill(dc, &RECT { left: 1, top: 1, right: r.right - 1, bottom: r.bottom - 1 }, panel());
                    let font = make_font(h, 12, 400);
                    for (i, t) in w.tiles.borrow().iter().enumerate() {
                        let r = tile(w, i);
                        let inner = RECT { left: r.left + s(3), top: r.top + s(3), right: r.right - s(3), bottom: r.bottom - s(3) };
                        let on = i == w.chosen.get();
                        if on {
                            round(dc, &inner, s(10), accent());
                            let e = s(2);
                            let hole = RECT { left: inner.left + e, top: inner.top + e, right: inner.right - e, bottom: inner.bottom - e };
                            round(dc, &hole, s(8), chosen());
                        }
                        crate::bar::draw_window_icon(dc, t.window, r.left + s(12), r.top + s(8), s(16));
                        text(dc, font, &t.title, rect(r.left + s(34), r.top + s(4), w.width.get() - s(44), s(24)), ink(), DT_LEFT);
                        if t.thumb == 0 {
                            crate::bar::draw_window_icon(dc, t.window, (r.left + r.right) / 2 - s(20), (r.top + s(HEAD) + r.bottom) / 2 - s(20), s(40));
                        }
                    }
                    _ = DeleteObject(font.into());
                })
            }),
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONDOWN => {
                if let Some(i) = at() {
                    with(|w| w.chosen.set(i));
                    crate::keys::stop_switching();
                    take();
                }
            }
            // Alt can be let go where the hook doesn't see it, such as in a program run as administrator.
            WM_TIMER if GetAsyncKeyState(VK_MENU.0 as i32) >= 0 => {
                crate::keys::stop_switching();
                take();
            }
            WM_TIMER => {}
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
