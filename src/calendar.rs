//! The month that opens from the clock.

use crate::logic::{add_months, days_in_month, weekday};
use crate::util::*;
use std::cell::Cell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CELL: i32 = 38;
const TOP: i32 = 108;
const WIDTH: i32 = 7 * CELL + 24;
const HEIGHT: i32 = TOP + 6 * CELL + 42;

thread_local! {
    static WINDOW: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static MONTH: Cell<(i32, i32)> = const { Cell::new((2000, 1)) };
}

fn today() -> (i32, i32, i32) {
    let t = unsafe { GetLocalTime() };
    (t.wYear as i32, t.wMonth as i32, t.wDay as i32)
}

pub fn toggle(anchor: RECT) {
    unsafe {
        let mut h = WINDOW.get();
        if h.is_invalid() {
            register(w!("ExplorerRustCalendar"), Some(proc), CS_DROPSHADOW);
            h = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST, w!("ExplorerRustCalendar"), w!("Calendar"), WS_POPUP, 0, 0, 10, 10, None, None,
                Some(hinst()), None,
            )
            .unwrap_or_default();
            WINDOW.set(h);
            round_corners(h);
        }
        if IsWindowVisible(h).as_bool() {
            _ = ShowWindow(h, SW_HIDE);
            return;
        }
        let t = today();
        MONTH.set((t.0, t.1));
        _ = SetWindowPos(h, None, anchor.left, anchor.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        crate::popup::place(h, anchor, scale(h, WIDTH), scale(h, HEIGHT));
        _ = SetForegroundWindow(h);
    }
}

fn locale(what: u32) -> String {
    let mut b = [0u16; 80];
    unsafe { GetLocaleInfoEx(PCWSTR::null(), what, Some(&mut b)) };
    from_wide(&b)
}
/// 0 when weeks start on Monday.
fn first_day() -> i32 {
    locale(LOCALE_IFIRSTDAYOFWEEK).parse().unwrap_or(0)
}
fn long_date((y, m, d): (i32, i32, i32), format: Option<PCWSTR>) -> String {
    let t = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDay: d as u16, ..Default::default() };
    let mut b = [0u16; 120];
    let flags = if format.is_some() { ENUM_DATE_FORMATS_FLAGS(0) } else { DATE_LONGDATE };
    unsafe { GetDateFormatEx(PCWSTR::null(), flags, Some(&t), format.unwrap_or(PCWSTR::null()), Some(&mut b), PCWSTR::null()) };
    from_wide(&b)
}

fn arrows(h: HWND) -> [RECT; 2] {
    let s = |v| scale(h, v);
    let r = client(h);
    [rect(r.right - s(80), s(44), s(32), s(30)), rect(r.right - s(44), s(44), s(32), s(30))]
}

fn draw(h: HWND, dc: HDC, r: RECT) {
    let s = |v| scale(h, v);
    fill(dc, &r, line());
    fill(dc, &RECT { left: 1, top: 1, right: r.right - 1, bottom: r.bottom - 1 }, panel());
    let (font, bold, small) = (make_font(h, 13, 400), make_font(h, 14, 600), make_font(h, 11, 400));
    let now = today();
    let (y, m) = MONTH.get();
    text(dc, font, &long_date(now, None), rect(s(18), s(12), r.right - s(30), s(26)), accent(), DT_LEFT);
    let name = long_date((y, m, 1), Some(w!("MMMM yyyy")));
    text(dc, bold, &name, rect(s(18), s(44), r.right - s(110), s(30)), ink(), DT_LEFT);
    for (a, t) in arrows(h).iter().zip(["\u{2190}", "\u{2192}"]) {
        round(dc, a, s(8), hover());
        text(dc, font, t, *a, ink(), DT_CENTER);
    }
    let first = first_day();
    let cell = |column: i32, row: i32| rect(s(12) + s(CELL) * column, s(TOP) + s(CELL) * row, s(CELL), s(CELL));
    for c in 0..7 {
        let day = (first + c) % 7;
        text(dc, small, &locale(LOCALE_SSHORTESTDAYNAME1 + day as u32), RECT { top: s(TOP - 24), bottom: s(TOP), ..cell(c, 0) }, muted(), DT_CENTER);
    }
    let lead = (weekday(y, m, 1) - first + 7) % 7;
    let (before, days) = (add_months(y, m, -1), days_in_month(y, m));
    for i in 0..42 {
        let r = cell(i % 7, i / 7);
        let day = i - lead + 1;
        let (shown, own) = if day < 1 {
            (days_in_month(before.0, before.1) + day, false)
        } else if day > days {
            (day - days, false)
        } else {
            (day, true)
        };
        let is_today = own && (y, m, day) == now;
        if is_today {
            round(dc, &RECT { left: r.left + s(3), top: r.top + s(3), right: r.right - s(3), bottom: r.bottom - s(3) }, s(10), accent());
        }
        let c = if is_today { rgb(255, 255, 255) } else if own { ink() } else { mix(panel(), muted(), 50) };
        text(dc, font, &shown.to_string(), r, c, DT_CENTER);
    }
    text(dc, small, "Date and time settings", rect(s(18), r.bottom - s(36), r.right - s(36), s(28)), muted(), DT_LEFT);
    for f in [font, bold, small] {
        unsafe { _ = DeleteObject(f.into()) };
    }
}

fn turn(h: HWND, by: i32) {
    let (y, m) = MONTH.get();
    MONTH.set(add_months(y, m, by));
    redraw(h);
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_PAINT => paint(h, |dc, r| draw(h, dc, r)),
            WM_ERASEBKGND => return LRESULT(1),
            WM_LBUTTONUP => {
                let (x, y) = (lo(lp.0), hi(lp.0));
                let [left, right] = arrows(h);
                if inside(&left, x, y) {
                    turn(h, -1);
                } else if inside(&right, x, y) {
                    turn(h, 1);
                } else if y > client(h).bottom - scale(h, 38) {
                    _ = ShowWindow(h, SW_HIDE);
                    crate::launch::open("ms-settings:dateandtime", "", None);
                } else if y < scale(h, 76) {
                    let t = today();
                    MONTH.set((t.0, t.1));
                    redraw(h);
                }
            }
            WM_MOUSEWHEEL => turn(h, if hi(wp.0 as isize) > 0 { -1 } else { 1 }),
            WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
                VK_LEFT | VK_PRIOR => turn(h, -1),
                VK_RIGHT | VK_NEXT => turn(h, 1),
                VK_UP => turn(h, -12),
                VK_DOWN => turn(h, 12),
                VK_ESCAPE => _ = ShowWindow(h, SW_HIDE),
                _ => {}
            },
            WM_ACTIVATE if (wp.0 & 0xffff) as u32 == WA_INACTIVE => _ = ShowWindow(h, SW_HIDE),
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
