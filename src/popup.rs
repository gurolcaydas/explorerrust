//! Small windows that appear next to the taskbar: tooltips, window previews and notifications.

use crate::util::*;
use std::cell::{Cell, OnceCell, RefCell};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Default)]
struct Popup {
    hwnd: Cell<HWND>,
    title: RefCell<String>,
    body: RefCell<String>,
    anchor: Cell<RECT>,
    /// The window shown live, its thumbnail handle, and where it is drawn.
    source: Cell<HWND>,
    thumb: Cell<isize>,
    /// Told when the popup is clicked, with these message parameters.
    reply: Cell<Option<(HWND, u32, usize, isize)>>,
}

thread_local! {
    static TIP: OnceCell<Popup> = const { OnceCell::new() };
    static TOAST: OnceCell<Popup> = const { OnceCell::new() };
}
type Slot = std::thread::LocalKey<OnceCell<Popup>>;

fn window(slot: &'static Slot, class: PCWSTR, proc: WNDPROC) -> HWND {
    slot.with(|p| {
        let p = p.get_or_init(Popup::default);
        if p.hwnd.get().is_invalid() {
            register(class, proc, CS_DROPSHADOW);
            let h = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, class, None, WS_POPUP, 0, 0, 10, 10, None,
                    None, Some(hinst()), None,
                )
            };
            p.hwnd.set(h.unwrap_or_default());
            round_corners(p.hwnd.get());
        }
        p.hwnd.get()
    })
}

fn forget_thumb(p: &Popup) {
    let t = p.thumb.replace(0);
    if t != 0 {
        unsafe { _ = DwmUnregisterThumbnail(t) };
    }
    p.source.set(HWND::default());
}

/// How large a text is when wrapped to `width`.
fn measure(h: HWND, s: &str, font: HFONT, width: i32) -> (i32, i32) {
    let mut b: Vec<u16> = s.encode_utf16().collect();
    if b.is_empty() {
        return (0, 0);
    }
    let mut r = rect(0, 0, width, 0);
    unsafe {
        let dc = GetDC(Some(h));
        let old = SelectObject(dc, font.into());
        DrawTextW(dc, &mut b, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
        SelectObject(dc, old);
        ReleaseDC(Some(h), dc);
    }
    (r.right.min(width), r.bottom)
}

/// Shows a label, or a live preview of a window, next to a spot on the bar.
/// It closes by itself when the mouse leaves both.
pub fn show_tip(anchor: RECT, label: &str, source: Option<(HWND, HWND, u32)>) {
    let h = window(&TIP, w!("ExplorerRustTip"), Some(tip_proc));
    TIP.with(|p| unsafe {
        let p = p.get().unwrap();
        forget_thumb(p);
        // Move first: sizes depend on the monitor's scaling.
        _ = SetWindowPos(h, None, anchor.left, anchor.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        let s = |v| scale(h, v);
        let font = make_font(h, 12, 400);
        let (mut cx, mut cy) = measure(h, label, font, s(320));
        _ = DeleteObject(font.into());
        cx += s(20);
        cy += s(12);
        p.reply.set(None);
        if let Some((src, to, msg)) = source {
            if let Ok(t) = DwmRegisterThumbnail(h, src) {
                let size = DwmQueryThumbnailSourceSize(t).unwrap_or_default();
                if size.cx > 60 && size.cy > 30 && !IsIconic(src).as_bool() {
                    let k = (s(240) as f64 / size.cx as f64).min(s(150) as f64 / size.cy as f64);
                    let (w, hgt) = ((size.cx as f64 * k) as i32, (size.cy as f64 * k) as i32);
                    cx = s(256);
                    cy = s(26) + hgt + s(8);
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                        rcDestination: rect((cx - w) / 2, s(26), w, hgt), opacity: 255, fVisible: true.into(),
                        ..Default::default()
                    };
                    _ = DwmUpdateThumbnailProperties(t, &props);
                    p.thumb.set(t);
                    p.source.set(src);
                    p.reply.set(Some((to, msg, src.0 as usize, 0)));
                } else {
                    _ = DwmUnregisterThumbnail(t);
                }
            }
        }
        *p.title.borrow_mut() = label.to_string();
        p.anchor.set(anchor);
        place(h, anchor, cx, cy);
        SetTimer(Some(h), 1, 150, None);
    });
}

/// Puts a popup beside its anchor, on whichever side has room.
pub fn place(h: HWND, anchor: RECT, cx: i32, cy: i32) {
    unsafe {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        _ = GetMonitorInfoW(MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST), &mut mi);
        let m = mi.rcMonitor;
        let gap = scale(h, 6);
        let x = ((anchor.left + anchor.right - cx) / 2).clamp(m.left + gap, (m.right - cx - gap).max(m.left + gap));
        let y = if anchor.bottom + gap + cy < m.bottom { anchor.bottom + gap } else { anchor.top - gap - cy };
        _ = SetWindowPos(h, Some(HWND_TOPMOST), x, y, cx, cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        redraw(h);
    }
}

pub fn hide_tip() {
    TIP.with(|p| {
        if let Some(p) = p.get() {
            forget_thumb(p);
            unsafe {
                _ = KillTimer(Some(p.hwnd.get()), 1);
                _ = ShowWindow(p.hwnd.get(), SW_HIDE);
            }
        }
    });
}
pub fn tip_visible() -> bool {
    TIP.with(|p| p.get().is_some_and(|p| unsafe { IsWindowVisible(p.hwnd.get()) }.as_bool()))
}

extern "system" fn tip_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_PAINT => TIP.with(|p| {
                let Some(p) = p.get() else { return };
                paint(h, |dc, r| {
                    fill(dc, &r, line());
                    fill(dc, &RECT { left: 1, top: 1, right: r.right - 1, bottom: r.bottom - 1 }, panel());
                    let s = |v| scale(h, v);
                    let font = make_font(h, 12, 400);
                    let t = p.title.borrow();
                    if p.thumb.get() != 0 {
                        text(dc, font, &t, rect(s(10), s(2), r.right - s(20), s(24)), ink(), DT_LEFT);
                    } else {
                        paragraph(dc, font, &t, rect(s(10), s(6), r.right - s(16), r.bottom - s(8)), ink());
                    }
                    _ = DeleteObject(font.into());
                });
            }),
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONUP => {
                let r = TIP.with(|p| p.get().and_then(|p| p.reply.get()));
                hide_tip();
                if let Some((to, msg, a, b)) = r {
                    _ = PostMessageW(Some(to), msg, WPARAM(a), LPARAM(b));
                }
            }
            WM_TIMER => {
                let mut c = POINT::default();
                _ = GetCursorPos(&mut c);
                let mut r = RECT::default();
                _ = GetWindowRect(h, &mut r);
                let anchor = TIP.with(|p| p.get().map(|p| p.anchor.get())).unwrap_or_default();
                // The gap between the two counts as inside, so the mouse can cross it.
                let gap = scale(h, 8);
                let wide = RECT { left: r.left, right: r.right, top: r.top - gap, bottom: r.bottom + gap };
                let source_gone = TIP.with(|p| p.get().is_some_and(|p| p.thumb.get() != 0 && !IsWindow(Some(p.source.get())).as_bool()));
                if source_gone || !(inside(&wide, c.x, c.y) || inside(&anchor, c.x, c.y)) {
                    hide_tip();
                }
            }
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}

struct Toast {
    title: String,
    body: String,
    corner: POINT,
    bottom: bool,
    reply: Option<(HWND, u32, usize, isize)>,
}
thread_local!(static WAITING: RefCell<Vec<Toast>> = const { RefCell::new(Vec::new()) });

/// A notification from a program, in the corner next to the bar. Several are shown one after the other.
pub fn show_toast(title: &str, body: &str, corner: POINT, bottom: bool, reply: Option<(HWND, u32, usize, isize)>) {
    let showing = TOAST.with(|p| p.get().is_some_and(|p| unsafe { IsWindowVisible(p.hwnd.get()) }.as_bool()));
    if showing {
        return WAITING.with(|w| {
            let mut w = w.borrow_mut();
            if w.len() < 10 {
                w.push(Toast { title: title.into(), body: body.into(), corner, bottom, reply });
            }
        });
    }
    toast_now(title, body, corner, bottom, reply);
}

fn toast_now(title: &str, body: &str, corner: POINT, bottom: bool, reply: Option<(HWND, u32, usize, isize)>) {
    let h = window(&TOAST, w!("ExplorerRustToast"), Some(toast_proc));
    TOAST.with(|p| unsafe {
        let p = p.get().unwrap();
        _ = SetWindowPos(h, None, corner.x - 10, corner.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        let s = |v| scale(h, v);
        let font = make_font(h, 13, 400);
        let (_, th) = measure(h, body, font, s(290));
        _ = DeleteObject(font.into());
        let (cx, cy) = (s(320), s(38) + th.min(s(120)) + s(12));
        *p.title.borrow_mut() = title.to_string();
        *p.body.borrow_mut() = body.to_string();
        p.reply.set(reply);
        let y = if bottom { corner.y - cy - s(10) } else { corner.y + s(10) };
        _ = SetWindowPos(h, Some(HWND_TOPMOST), corner.x - cx - s(10), y, cx, cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        SetTimer(Some(h), 1, if WAITING.with(|w| w.borrow().is_empty()) { 7000 } else { 4000 }, None);
        redraw(h);
    });
}

extern "system" fn toast_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_PAINT => TOAST.with(|p| {
                let Some(p) = p.get() else { return };
                paint(h, |dc, r| {
                    fill(dc, &r, line());
                    fill(dc, &RECT { left: 1, top: 1, right: r.right - 1, bottom: r.bottom - 1 }, panel());
                    let s = |v| scale(h, v);
                    fill(dc, &rect(0, 0, s(4), r.bottom), accent());
                    let (bold, font) = (make_font(h, 13, 600), make_font(h, 13, 400));
                    text(dc, bold, &p.title.borrow(), rect(s(16), s(8), r.right - s(26), s(24)), ink(), DT_LEFT);
                    paragraph(dc, font, &p.body.borrow(), rect(s(16), s(36), r.right - s(30), r.bottom - s(44)), muted());
                    _ = DeleteObject(bold.into());
                    _ = DeleteObject(font.into());
                });
            }),
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONUP | WM_RBUTTONUP | WM_TIMER => {
                _ = KillTimer(Some(h), 1);
                _ = ShowWindow(h, SW_HIDE);
                if m == WM_LBUTTONUP {
                    if let Some((to, msg, a, b)) = TOAST.with(|p| p.get().and_then(|p| p.reply.get())) {
                        let mut pid = 0;
                        GetWindowThreadProcessId(to, Some(&mut pid));
                        _ = AllowSetForegroundWindow(pid);
                        _ = PostMessageW(Some(to), msg, WPARAM(a), LPARAM(b));
                    }
                }
                let next = WAITING.with(|w| (!w.borrow().is_empty()).then(|| w.borrow_mut().remove(0)));
                if let Some(t) = next {
                    toast_now(&t.title, &t.body, t.corner, t.bottom, t.reply);
                }
            }
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
