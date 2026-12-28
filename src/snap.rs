//! Places windows on halves and corners of the screen from the keyboard.

use crate::desktop::monitors;
use crate::logic::{next_zone, zone_rect, Arrow, Zone};
use crate::util::*;
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

thread_local! {
    /// Where windows were before they were placed for the first time.
    static BEFORE: RefCell<HashMap<isize, RECT>> = Default::default();
}

type Area = (i32, i32, i32, i32);
fn area(r: &RECT) -> Area {
    (r.left, r.top, r.right, r.bottom)
}

/// A monitor's space without taskbars.
fn free_space(m: HMONITOR) -> RECT {
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { _ = GetMonitorInfoW(m, &mut mi) };
    mi.rcWork
}

/// The outline a window claims and the smaller one a person sees. Windows 10 adds invisible edges.
fn frames(h: HWND) -> (RECT, RECT) {
    let (mut all, mut seen) = (RECT::default(), RECT::default());
    unsafe {
        _ = GetWindowRect(h, &mut all);
        let ok = DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut seen as *mut _ as *mut _, size_of::<RECT>() as u32);
        if ok.is_err() || seen.right <= seen.left {
            seen = all;
        }
    }
    (all, seen)
}

/// The window to act on, if it is one that can be placed.
fn target() -> Option<HWND> {
    unsafe {
        let h = GetAncestor(GetForegroundWindow(), GA_ROOT);
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        (crate::bar::belongs_on_bar(h) && style & WS_THICKFRAME.0 != 0).then_some(h)
    }
}

fn zone_of(h: HWND, m: HMONITOR) -> Zone {
    unsafe {
        if IsIconic(h).as_bool() {
            return Zone::Min;
        }
        if IsZoomed(h).as_bool() {
            return Zone::Max;
        }
    }
    let (now, free) = (area(&frames(h).1), area(&free_space(m)));
    let near = |a: Area, b: Area| [a.0 - b.0, a.1 - b.1, a.2 - b.2, a.3 - b.3].iter().all(|d| d.abs() <= 12);
    use Zone::*;
    [Left, Right, TopLeft, TopRight, BottomLeft, BottomRight, Top, Bottom].into_iter().find(|z| near(zone_rect(*z, free), now)).unwrap_or(Free)
}

fn put(h: HWND, z: Zone, m: HMONITOR) {
    unsafe {
        match z {
            Zone::Min => {
                _ = ShowWindowAsync(h, SW_MINIMIZE);
                return;
            }
            Zone::Max => {
                _ = ShowWindowAsync(h, SW_MAXIMIZE);
                return;
            }
            _ if IsZoomed(h).as_bool() || IsIconic(h).as_bool() => _ = ShowWindow(h, SW_RESTORE),
            _ => {}
        }
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        if z == Zone::Free {
            if let Some(r) = BEFORE.with(|b| b.borrow_mut().remove(&raw(h))) {
                _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, flags);
            }
            return;
        }
        if zone_of(h, MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST)) == Zone::Free {
            BEFORE.with(|b| {
                let mut b = b.borrow_mut();
                b.retain(|w, _| IsWindow(Some(hwnd(*w))).as_bool());
                b.insert(raw(h), frames(h).0);
            });
        }
        let (l, t, r, b) = zone_rect(z, area(&free_space(m)));
        // Twice, because a monitor with other scaling changes the size of the invisible edges.
        for _ in 0..2 {
            let (all, seen) = frames(h);
            let (x, y) = (l - (seen.left - all.left), t - (seen.top - all.top));
            let (cx, cy) = (r + (all.right - seen.right) - x, b + (all.bottom - seen.bottom) - y);
            _ = SetWindowPos(h, None, x, y, cx, cy, flags);
        }
    }
}

/// The monitor that many places to the right.
fn beside(m: HMONITOR, by: i32) -> Option<HMONITOR> {
    let mut all = monitors();
    all.sort_by_key(|a| (a.1.left, a.1.top));
    let i = all.iter().position(|a| a.0 == m)? as i32 + by;
    all.get(usize::try_from(i).ok()?).map(|a| a.0)
}

/// Win and an arrow.
pub fn arrow(key: Arrow) {
    let Some(h) = target() else { return };
    let m = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
    let (z, by) = next_zone(zone_of(h, m), key);
    if by == 0 {
        put(h, z, m);
    } else if let Some(m) = beside(m, by) {
        put(h, z, m);
    }
}

pub fn place(z: Zone) {
    if let Some(h) = target() {
        put(h, z, unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) });
    }
}

/// Win+Shift and an arrow: the same place on the next monitor.
pub fn to_monitor(by: i32) {
    let h = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    if !crate::bar::belongs_on_bar(h) {
        return;
    }
    let from = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
    let Some(to) = beside(from, by) else { return };
    let z = zone_of(h, from);
    if z != Zone::Free && z != Zone::Max {
        return put(h, z, to);
    }
    unsafe {
        if z == Zone::Max {
            _ = ShowWindow(h, SW_RESTORE);
        }
        let (a, b, r) = (free_space(from), free_space(to), frames(h).0);
        let (cx, cy) = ((r.right - r.left).min(b.right - b.left), (r.bottom - r.top).min(b.bottom - b.top));
        let x = (b.left + r.left - a.left).clamp(b.left, b.right - cx);
        let y = (b.top + r.top - a.top).clamp(b.top, b.bottom - cy);
        _ = SetWindowPos(h, None, x, y, cx, cy, SWP_NOZORDER | SWP_NOACTIVATE);
        if z == Zone::Max {
            _ = ShowWindow(h, SW_MAXIMIZE);
        }
    }
}
