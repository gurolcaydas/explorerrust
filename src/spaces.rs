//! Virtual desktops while Explorer, which normally provides them, is closed.
//! Windows on the other desktops are hidden. Their list is on disk before that happens, so they
//! always come back, even if this program is ended the hard way.

use crate::bar::belongs_on_bar;
use crate::util::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::core::BOOL;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const MOST: usize = 9;

#[derive(Clone, Copy, PartialEq)]
struct Hidden {
    window: isize,
    pid: u32,
    space: usize,
    since: Instant,
}
thread_local! {
    static HIDDEN: RefCell<Vec<Hidden>> = const { RefCell::new(Vec::new()) };
    static NOW: Cell<usize> = const { Cell::new(0) };
    static COUNT: Cell<usize> = const { Cell::new(1) };
}

pub fn count() -> usize {
    COUNT.get()
}
pub fn current() -> usize {
    NOW.get()
}

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(APP_NAME).join("hidden-windows.txt"))
}
fn save() -> bool {
    let Some(p) = file() else { return false };
    let text: String = HIDDEN.with(|h| h.borrow().iter().map(|h| format!("{} {}\n", h.window, h.pid)).collect());
    if text.is_empty() {
        _ = std::fs::remove_file(p);
        return true;
    }
    _ = p.parent().map(std::fs::create_dir_all);
    std::fs::write(p, text).is_ok()
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}
/// Waits for the window, so that a quick second switch sees it. One that hangs is only told.
fn show(h: HWND, on: bool) {
    let how = if on { SW_SHOWNA } else { SW_HIDE };
    unsafe { _ = if IsHungAppWindow(h).as_bool() { ShowWindowAsync(h, how) } else { ShowWindow(h, how) } };
}
fn appear(window: isize, pid: u32) {
    // The number may belong to some other window by now.
    if pid != 0 && pid_of(hwnd(window)) == pid {
        show(hwnd(window), true);
    }
}

/// Brings back windows that an earlier run left hidden.
pub fn restore_saved() {
    let Some(p) = file() else { return };
    let Ok(text) = std::fs::read_to_string(&p) else { return };
    for l in text.lines() {
        if let Some((w, pid)) = l.split_once(' ').and_then(|(w, p)| Some((w.parse().ok()?, p.parse().ok()?))) {
            appear(w, pid);
        }
    }
    _ = std::fs::remove_file(p);
}

/// Shows everything again and goes back to one desktop.
pub fn end() {
    for h in HIDDEN.with(|h| h.take()) {
        appear(h.window, h.pid);
    }
    NOW.set(0);
    COUNT.set(1);
    save();
}

extern "system" fn collect(h: HWND, lp: LPARAM) -> BOOL {
    unsafe {
        // Dialogs and palettes go together with the window they belong to.
        if IsWindowVisible(h).as_bool() && belongs_on_bar(GetAncestor(h, GA_ROOTOWNER)) {
            (*(lp.0 as *mut Vec<HWND>)).push(h);
        }
    }
    true.into()
}
fn on_screen() -> Vec<HWND> {
    let mut v: Vec<HWND> = Vec::new();
    unsafe { _ = EnumWindows(Some(collect), LPARAM(&mut v as *mut _ as isize)) };
    // One that hangs may still be on its way out.
    let leaving = |w: HWND| HIDDEN.with(|h| h.borrow().iter().any(|x| x.window == raw(w)));
    v.retain(|h| pid_of(*h) != std::process::id() && !leaving(*h));
    v
}

fn hide(windows: Vec<HWND>, space: usize) {
    HIDDEN.with(|h| h.borrow_mut().extend(windows.iter().map(|w| Hidden { window: raw(*w), pid: pid_of(*w), space, since: Instant::now() })));
    if !save() {
        // Without the list on disk a crash could lose them, so leave them where they are.
        HIDDEN.with(|h| h.borrow_mut().retain(|x| !windows.contains(&hwnd(x.window))));
        return;
    }
    for w in windows {
        show(w, false);
    }
}

pub fn go(to: usize) {
    if to >= count() || to == current() {
        return;
    }
    sweep();
    hide(on_screen(), current());
    NOW.set(to);
    let mine: Vec<Hidden> = HIDDEN.with(|h| h.borrow().iter().filter(|x| x.space == to).copied().collect());
    // They were written down front to back, so the front one is shown last.
    for h in mine.iter().rev() {
        appear(h.window, h.pid);
    }
    HIDDEN.with(|h| h.borrow_mut().retain(|x| x.space != to));
    save();
    if let Some(h) = mine.first() {
        crate::switcher::activate(hwnd(h.window));
    }
}
pub fn step(by: isize) {
    if let Some(to) = current().checked_add_signed(by) {
        go(to);
    }
}

pub fn add() {
    if count() < MOST {
        COUNT.set(count() + 1);
        go(count() - 1);
    }
}

/// Closes a desktop. Its windows move to the one before it.
pub fn remove(space: usize) {
    if count() < 2 || space >= count() {
        return;
    }
    if space == current() {
        // Its windows are already on screen, so they simply stay while the neighbour's join them.
        let to = if space > 0 { space - 1 } else { 1 };
        let back: Vec<Hidden> = HIDDEN.with(|h| h.borrow().iter().filter(|x| x.space == to).copied().collect());
        back.iter().rev().for_each(|h| appear(h.window, h.pid));
        HIDDEN.with(|h| h.borrow_mut().retain(|x| x.space != to));
        NOW.set(to);
    } else {
        let to = if space > 0 { space - 1 } else { 1 };
        HIDDEN.with(|h| h.borrow_mut().iter_mut().filter(|x| x.space == space).for_each(|x| x.space = to));
        if to == current() {
            let here: Vec<Hidden> = HIDDEN.with(|h| h.borrow().iter().filter(|x| x.space == to).copied().collect());
            here.iter().rev().for_each(|h| appear(h.window, h.pid));
            HIDDEN.with(|h| h.borrow_mut().retain(|x| x.space != to));
        }
    }
    HIDDEN.with(|h| h.borrow_mut().iter_mut().filter(|x| x.space > space).for_each(|x| x.space -= 1));
    if NOW.get() > space {
        NOW.set(NOW.get() - 1);
    }
    COUNT.set(count() - 1);
    save();
}

/// Sends a window and its dialogs to another desktop.
pub fn send(h: HWND, to: usize) {
    if to != current() && to < count() {
        let v = on_screen().into_iter().filter(|w| unsafe { GetAncestor(*w, GA_ROOTOWNER) } == h).collect();
        hide(v, to);
    }
}

/// Forgets windows that closed, or that a program has shown again by itself.
pub fn sweep() {
    let changed = HIDDEN.with(|h| {
        let mut h = h.borrow_mut();
        let n = h.len();
        let back = |x: &Hidden| x.since.elapsed() > Duration::from_secs(1) && unsafe { IsWindowVisible(hwnd(x.window)) }.as_bool();
        h.retain(|x| pid_of(hwnd(x.window)) == x.pid && !back(x));
        h.len() != n
    });
    if changed {
        save();
    }
}
