//! Renames many files at once, showing every new name before anything happens.

use crate::logic::{plan_rename, RenameRule};
use crate::undo::{self, Step};
use crate::util::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::EM_SETCUEBANNER;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const ROW: i32 = 22;
const TOP: i32 = 150;
const FOOT: i32 = 56;
const LABELS: [&str; 4] = ["New name", "Find", "Replace with", "First number"];

#[derive(Default)]
struct Ui {
    hwnd: Cell<HWND>,
    edits: Cell<[HWND; 4]>,
    fonts: Cell<[HFONT; 2]>,
    files: RefCell<Vec<(PathBuf, String, bool)>>,
    plan: RefCell<Vec<Result<String, &'static str>>>,
    scroll: Cell<usize>,
    done: Cell<Option<fn(Vec<String>)>>,
}
thread_local!(static U: Ui = Ui::default());

/// Lets Tab, Enter and Esc work. True when the message was meant for this window.
pub fn handles(msg: &MSG) -> bool {
    let h = U.with(|u| u.hwnd.get());
    !h.is_invalid() && unsafe { IsDialogMessageW(h, msg) }.as_bool()
}

/// `done` gets the new names afterwards.
pub fn show(owner: HWND, files: Vec<(PathBuf, bool)>, done: fn(Vec<String>)) {
    if U.with(|u| !u.hwnd.get().is_invalid()) {
        return;
    }
    let files: Vec<_> = files
        .into_iter()
        .map(|(p, d)| {
            let n = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            (p, n, d)
        })
        .collect();
    unsafe {
        register(w!("ExplorerRustRename"), Some(proc), WNDCLASS_STYLES(0));
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
        let mut o = RECT::default();
        _ = GetWindowRect(owner, &mut o);
        let title = w(format!("Rename {} items", files.len()));
        let Ok(h) = CreateWindowExW(
            WS_EX_CONTROLPARENT, w!("ExplorerRustRename"), title.p(), style, o.left, o.top, 100, 100, Some(owner), None, Some(hinst()), None,
        ) else {
            return;
        };
        dark_frame(h);
        let s = |v| scale(h, v);
        let mut r = rect(0, 0, s(640), s(520));
        _ = AdjustWindowRectEx(&mut r, style, false, WS_EX_CONTROLPARENT);
        let (cx, cy) = (r.right - r.left, r.bottom - r.top);
        _ = SetWindowPos(
            h, None, (o.left + o.right - cx) / 2, ((o.top + o.bottom - cy) / 2).max(o.top), cx, cy, SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let fonts = [make_font(h, 13, 400), make_font(h, 12, 400)];
        let mut edits = [HWND::default(); 4];
        for (i, e) in edits.iter_mut().enumerate() {
            let b = field_box(h, i);
            let number = if i == 3 { ES_NUMBER } else { 0 };
            *e = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("EDIT"), None, WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE((ES_AUTOHSCROLL | number) as u32),
                b.left + s(8), b.top + s(7), b.right - b.left - s(16), s(18), Some(h), None, Some(hinst()), None,
            )
            .unwrap_or_default();
            SendMessageW(*e, WM_SETFONT, Some(WPARAM(fonts[0].0 as usize)), Some(LPARAM(1)));
        }
        SendMessageW(edits[1], EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(w!("Nothing").0 as isize)));
        U.with(|u| {
            u.hwnd.set(h);
            u.edits.set(edits);
            u.fonts.set(fonts);
            *u.files.borrow_mut() = files;
            u.scroll.set(0);
            u.done.set(Some(done));
        });
        _ = SetWindowTextW(edits[0], w!("*"));
        _ = SetWindowTextW(edits[3], w!("1"));
        plan();
        _ = EnableWindow(owner, false);
        _ = ShowWindow(h, SW_SHOW);
        _ = SetFocus(Some(edits[0]));
        SendMessageW(edits[0], windows::Win32::UI::Controls::EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }
}

fn field_box(h: HWND, i: usize) -> RECT {
    let s = |v| scale(h, v);
    match i {
        0 => rect(s(18), s(32), s(464), s(32)),
        3 => rect(s(494), s(32), s(128), s(32)),
        1 => rect(s(18), s(90), s(297), s(32)),
        _ => rect(s(325), s(90), s(297), s(32)),
    }
}
fn buttons(h: HWND) -> [RECT; 2] {
    let s = |v| scale(h, v);
    let r = client(h);
    [rect(r.right - s(118), r.bottom - s(44), s(100), s(32)), rect(r.right - s(226), r.bottom - s(44), s(100), s(32))]
}

fn plan() {
    U.with(|u| {
        let t = u.edits.get().map(window_text);
        let rule = RenameRule { pattern: t[0].clone(), find: t[1].clone(), replace: t[2].clone(), start: t[3].parse().unwrap_or(1) };
        let files = u.files.borrow();
        let old: Vec<(String, bool)> = files.iter().map(|f| (f.1.clone(), f.2)).collect();
        let ours: std::collections::HashSet<String> = files.iter().map(|f| f.0.to_string_lossy().to_lowercase()).collect();
        let p = plan_rename(&old, &rule, |i, n| {
            let to = files[i].0.with_file_name(n);
            !ours.contains(&to.to_string_lossy().to_lowercase()) && undo::exists(&to)
        });
        drop(files);
        *u.plan.borrow_mut() = p;
        redraw(u.hwnd.get());
    });
}

/// The renames to do, or None while some name can't be used.
fn ready() -> Option<Vec<(PathBuf, PathBuf)>> {
    U.with(|u| {
        let mut v = Vec::new();
        for ((path, old, _), new) in u.files.borrow().iter().zip(u.plan.borrow().iter()) {
            let new = new.as_ref().ok()?;
            if new != old {
                v.push((path.clone(), path.with_file_name(new)));
            }
        }
        (!v.is_empty()).then_some(v)
    })
}

fn apply(h: HWND) {
    let Some(v) = ready() else { return };
    match undo::rename_all(&v) {
        Ok(()) => {
            let names = v.iter().map(|p| p.1.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
            undo::remember("Renamed", vec![Step::Renamed(v)]);
            let done = U.with(|u| u.done.get());
            close(h);
            if let Some(d) = done {
                d(names);
            }
        }
        Err(e) => _ = message(Some(h), &format!("Nothing was renamed.\n\n{e}"), MB_ICONWARNING),
    }
}

fn close(h: HWND) {
    unsafe {
        // The owner has to wake up first, or Windows would bring some other program forward.
        if let Ok(o) = GetWindow(h, GW_OWNER) {
            _ = EnableWindow(o, true);
        }
        _ = DestroyWindow(h);
    }
}

fn rows(h: HWND) -> usize {
    ((client(h).bottom - scale(h, TOP + FOOT)) / scale(h, ROW)).max(1) as usize
}

fn draw(u: &Ui, dc: HDC, r: RECT) {
    let h = u.hwnd.get();
    let s = |v| scale(h, v);
    let [font, small] = u.fonts.get();
    fill(dc, &r, panel());
    for (i, l) in LABELS.iter().enumerate() {
        let b = field_box(h, i);
        text(dc, small, l, RECT { top: b.top - s(20), bottom: b.top - s(2), ..b }, muted(), DT_LEFT);
        round(dc, &b, s(8), field());
    }
    let list = RECT { left: 0, top: s(TOP - 16), right: r.right, bottom: r.bottom - s(FOOT) };
    fill(dc, &list, bg());
    let (files, plan) = (u.files.borrow(), u.plan.borrow());
    let half = r.right / 2;
    for (n, ((_, old, _), new)) in files.iter().zip(plan.iter()).skip(u.scroll.get()).take(rows(h)).enumerate() {
        let y = s(TOP - 8) + s(ROW) * n as i32;
        text(dc, small, old, rect(s(18), y, half - s(36), s(ROW)), muted(), DT_LEFT);
        text(dc, small, "\u{2192}", rect(half - s(16), y, s(20), s(ROW)), muted(), DT_LEFT);
        let (t, c) = match new {
            Ok(t) if t == old => (t.as_str(), muted()),
            Ok(t) => (t.as_str(), ink()),
            Err(e) => (*e, rgb(226, 90, 90)),
        };
        text(dc, small, t, rect(half + s(8), y, half - s(26), s(ROW)), c, DT_LEFT);
    }
    let bad = plan.iter().filter(|p| p.is_err()).count();
    let hint = if bad > 0 { format!("{bad} of {} can't be renamed like this", plan.len()) } else { "* is the old name, ## counts 01, 02\u{2026}".into() };
    text(dc, small, &hint, RECT { left: s(18), top: r.bottom - s(44), right: r.right - s(240), bottom: r.bottom - s(12) }, muted(), DT_LEFT);
    drop((files, plan));
    let on = ready().is_some();
    let [go, no] = buttons(h);
    round(dc, &go, s(8), if on { accent() } else { hover() });
    text(dc, font, "Rename", go, if on { rgb(255, 255, 255) } else { muted() }, DT_CENTER);
    round(dc, &no, s(8), hover());
    text(dc, font, "Cancel", no, ink(), DT_CENTER);
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_PAINT => U.with(|u| paint(h, |dc, r| if u.hwnd.get() == h { draw(u, dc, r) })),
            WM_ERASEBKGND => return LRESULT(1),
            WM_CTLCOLOREDIT => {
                let dc = HDC(wp.0 as *mut _);
                SetTextColor(dc, ink());
                SetBkColor(dc, field());
                SetDCBrushColor(dc, field());
                return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE && U.with(|u| u.hwnd.get() == h) => plan(),
            WM_COMMAND if wp.0 & 0xffff == 1 => apply(h),
            WM_COMMAND if wp.0 & 0xffff == 2 => close(h),
            WM_LBUTTONUP => {
                let [go, no] = buttons(h);
                if inside(&go, lo(lp.0), hi(lp.0)) {
                    apply(h);
                } else if inside(&no, lo(lp.0), hi(lp.0)) {
                    close(h);
                }
            }
            WM_MOUSEWHEEL => U.with(|u| {
                let most = u.files.borrow().len().saturating_sub(rows(h));
                let step = if hi(wp.0 as isize) > 0 { -3 } else { 3 };
                u.scroll.set(u.scroll.get().saturating_add_signed(step).min(most));
                redraw(h);
            }),
            WM_CLOSE => close(h),
            WM_DESTROY => U.with(|u| {
                u.hwnd.set(HWND::default());
                for f in u.fonts.take() {
                    _ = DeleteObject(f.into());
                }
            }),
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
