//! The settings window. Every change applies at once.

use crate::core::Settings;
use crate::settings;
use crate::util::*;
use crate::watch;
use std::cell::{Cell, OnceCell};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

type Switch = (&'static str, &'static str, fn(&mut Settings) -> &mut bool);

const SWITCHES: [Switch; 16] = [
    ("Taskbar at the bottom", "Otherwise it sits at the top", |s| &mut s.bottom),
    ("Taskbar on every monitor", "Otherwise only on the main one", |s| &mut s.all_monitors),
    ("Each taskbar shows its own windows", "Only matters with several monitors", |s| &mut s.own_windows),
    ("Window previews", "Shown when the mouse rests on a window button", |s| &mut s.previews),
    ("Windows key opens search", "Win+other key combinations keep working", |s| &mut s.win_key),
    ("Clipboard history", "Last 50 texts, Ctrl+Alt+V. Never saved to disk", |s| &mut s.clipboard),
    ("Wallpaper and desktop", "Only while Windows Explorer is closed", |s| &mut s.desktop),
    ("Desktop icons", "On that desktop", |s| &mut s.desktop_icons),
    ("Thumbnails in the file manager", "Large pictures instead of a list", |s| &mut s.thumbnails),
    ("Preview pane in the file manager", "Alt+P switches it too", |s| &mut s.preview_pane),
    ("Window switcher with previews", "On Alt+Tab, instead of the one in Windows", |s| &mut s.alt_tab),
    ("Place windows with the number pad", "Ctrl+Alt+4 is the left half, 7 the top left corner\u{2026}", |s| &mut s.snap_keys),
    ("Notifications from apps", "Only while Windows Explorer is closed", |s| &mut s.notifications),
    ("Virtual desktops", "Only while Windows Explorer is closed", |s| &mut s.spaces),
    ("Folder sizes in the file manager", "Added up in the background", |s| &mut s.folder_sizes),
    ("Look for new versions", "Once a day, on GitHub. You choose when to install", |s| &mut s.updates),
];
const ACCENTS: [u32; 7] = [0xE2703E, 0xD9A521, 0x3FA66B, 0x2B9FA8, 0x3B82F6, 0x8B5CF6, 0xD9487D];

const WIDTH: i32 = 900;
const COLUMN: i32 = 440;
/// The switches, plus the one for starting with Windows.
const LINES: usize = SWITCHES.len() + 1;
const TOP: i32 = 112;
const ROW: i32 = 46;

#[derive(Clone, Copy, PartialEq)]
enum Item {
    Light(bool),
    Accent(usize),
    Custom,
    Switch(usize),
    Startup,
}

struct Ui {
    hwnd: Cell<HWND>,
    focus: Cell<usize>,
    keys: Cell<bool>,
    fonts: Cell<[HFONT; 3]>,
}
thread_local!(static U: OnceCell<Ui> = const { OnceCell::new() });
fn with(f: impl FnOnce(&Ui)) {
    U.with(|u| {
        f(u.get_or_init(|| Ui {
            hwnd: Default::default(), focus: Cell::new(0), keys: Cell::new(false), fonts: Default::default(),
        }))
    });
}

pub fn show() {
    let mut open = HWND::default();
    with(|u| open = u.hwnd.get());
    unsafe {
        if open.is_invalid() {
            register(w!("ExplorerRustSettings"), Some(proc), WNDCLASS_STYLES(0));
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let mut p = POINT::default();
            _ = GetCursorPos(&mut p);
            let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            _ = GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut m);
            let a = m.rcWork;
            let Ok(h) = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("ExplorerRustSettings"), w!("ExplorerRust settings"), style, a.left, a.top, 100, 100, None,
                None, Some(hinst()), None,
            ) else {
                return;
            };
            open = h;
            let mut r = rect(0, 0, scale(h, WIDTH), scale(h, TOP + ROW * LINES.div_ceil(2) as i32 + 12));
            _ = AdjustWindowRectEx(&mut r, style, false, WINDOW_EX_STYLE(0));
            let (cx, cy) = (r.right - r.left, r.bottom - r.top);
            let (x, y) = ((a.left + a.right - cx) / 2, ((a.top + a.bottom - cy) / 2).max(a.top));
            _ = SetWindowPos(h, None, x, y, cx, cy, SWP_NOZORDER | SWP_NOACTIVATE);
            dark_frame(h);
            with(|u| {
                u.hwnd.set(h);
                u.fonts.set([make_font(h, 14, 400), make_font(h, 12, 400), make_font(h, 14, 600)]);
            });
        }
        _ = ShowWindow(open, SW_SHOWNORMAL);
        _ = SetForegroundWindow(open);
    }
}

/// Follows a change made elsewhere, such as the theme.
pub fn refresh() {
    with(|u| {
        let h = u.hwnd.get();
        if !h.is_invalid() {
            dark_frame(h);
            redraw(h);
        }
    });
}

fn items(h: HWND) -> Vec<(Item, RECT)> {
    let s = |v| scale(h, v);
    let mut v = vec![
        (Item::Light(false), rect(s(150), s(16), s(90), s(32))),
        (Item::Light(true), rect(s(246), s(16), s(90), s(32))),
    ];
    for i in 0..ACCENTS.len() {
        v.push((Item::Accent(i), rect(s(150 + 36 * i as i32), s(62), s(30), s(30))));
    }
    v.push((Item::Custom, rect(s(150 + 36 * ACCENTS.len() as i32), s(62), s(74), s(30))));
    let half = LINES.div_ceil(2);
    for i in 0..LINES {
        let r = rect(s(10 + COLUMN * (i / half) as i32), s(TOP + ROW * (i % half) as i32), s(COLUMN), s(ROW - 2));
        v.push((if i < SWITCHES.len() { Item::Switch(i) } else { Item::Startup }, r));
    }
    v
}

fn draw(u: &Ui, dc: HDC, r: RECT) {
    let h = u.hwnd.get();
    let s = |v| scale(h, v);
    let [font, small, bold] = u.fonts.get();
    let mut now = settings::get();
    fill(dc, &r, bg());
    text(dc, bold, "Theme", rect(s(22), s(16), s(120), s(32)), ink(), DT_LEFT);
    text(dc, bold, "Colour", rect(s(22), s(62), s(120), s(30)), ink(), DT_LEFT);
    fill(dc, &rect(0, s(TOP - 8), r.right, 1), line());
    let own = !ACCENTS.contains(&now.accent);
    for (i, (item, r)) in items(h).into_iter().enumerate() {
        if u.keys.get() && u.focus.get() == i {
            round(dc, &RECT { left: r.left - s(3), top: r.top - s(3), right: r.right + s(3), bottom: r.bottom + s(3) }, s(10), muted());
            round(dc, &RECT { left: r.left - s(1), top: r.top - s(1), right: r.right + s(1), bottom: r.bottom + s(1) }, s(9), bg());
        }
        match item {
            Item::Light(l) => {
                let on = now.light == l;
                round(dc, &r, s(8), if on { chosen() } else { panel() });
                text(dc, if on { bold } else { font }, if l { "Light" } else { "Dark" }, r, ink(), DT_CENTER);
            }
            Item::Accent(i) => {
                let c = ACCENTS[i];
                round(dc, &r, r.right - r.left, rgb((c >> 16) as u8, (c >> 8) as u8, c as u8));
                if now.accent == c {
                    let d = s(10);
                    round(dc, &rect((r.left + r.right - d) / 2, (r.top + r.bottom - d) / 2, d, d), d, rgb(255, 255, 255));
                }
            }
            Item::Custom => {
                round(dc, &r, s(8), if own { accent() } else { panel() });
                text(dc, font, "Other\u{2026}", r, if own { rgb(255, 255, 255) } else { ink() }, DT_CENTER);
            }
            Item::Switch(_) | Item::Startup => {
                let (title, sub, on) = match item {
                    Item::Switch(i) => (SWITCHES[i].0, SWITCHES[i].1, *SWITCHES[i].2(&mut now)),
                    _ => ("Start with Windows", "Beside Windows Explorer, for you only", watch::starts_with_windows()),
                };
                text(dc, font, title, rect(r.left + s(12), r.top + s(3), s(350), s(20)), ink(), DT_LEFT);
                text(dc, small, sub, rect(r.left + s(12), r.top + s(22), s(350), s(18)), muted(), DT_LEFT);
                let (cx, cy) = (s(38), s(20));
                let t = rect(r.right - s(12) - cx, (r.top + r.bottom - cy) / 2, cx, cy);
                round(dc, &t, cy, if on { accent() } else { line() });
                let k = cy - s(6);
                let x = if on { t.right - s(3) - k } else { t.left + s(3) };
                round(dc, &rect(x, t.top + s(3), k, k), k, rgb(255, 255, 255));
            }
        }
    }
}

fn use_item(item: Item) {
    match item {
        Item::Light(l) => settings::change(|s| s.light = l),
        Item::Accent(i) => settings::change(|s| s.accent = ACCENTS[i]),
        Item::Switch(i) => settings::change(|s| {
            let v = SWITCHES[i].2(s);
            *v = !*v;
        }),
        Item::Startup if watch::starts_with_windows() => watch::start_with_windows(None),
        Item::Startup => _ = std::env::current_exe().map(|e| watch::start_with_windows(Some(&e))),
        Item::Custom => {
            let mut h = HWND::default();
            with(|u| h = u.hwnd.get());
            let mut own = [COLORREF(0xffffff); 16];
            let mut c = CHOOSECOLORW {
                lStructSize: size_of::<CHOOSECOLORW>() as u32, hwndOwner: h, rgbResult: accent(), lpCustColors: own.as_mut_ptr(),
                Flags: CC_RGBINIT | CC_FULLOPEN, ..Default::default()
            };
            if unsafe { ChooseColorW(&mut c) }.as_bool() {
                let v = c.rgbResult.0;
                settings::change(|s| s.accent = (v & 255) << 16 | (v & 0xff00) | v >> 16 & 255);
            }
        }
    }
    refresh();
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_PAINT => with(|u| paint(h, |dc, r| if !u.hwnd.get().is_invalid() { draw(u, dc, r) })),
            WM_ERASEBKGND => return LRESULT(1),
            WM_LBUTTONUP => {
                let hit = items(h).into_iter().position(|(_, r)| inside(&r, lo(lp.0), hi(lp.0)));
                if let Some(i) = hit {
                    with(|u| {
                        u.focus.set(i);
                        u.keys.set(false);
                    });
                    use_item(items(h)[i].0);
                }
            }
            WM_KEYDOWN => {
                let all = items(h);
                let mut now = 0;
                with(|u| now = u.focus.get());
                let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let n = all.len();
                let to = match VIRTUAL_KEY(wp.0 as u16) {
                    VK_TAB if back => (now + n - 1) % n,
                    VK_UP | VK_LEFT => (now + n - 1) % n,
                    VK_TAB | VK_DOWN | VK_RIGHT => (now + 1) % n,
                    VK_SPACE | VK_RETURN => {
                        use_item(all[now].0);
                        now
                    }
                    VK_ESCAPE => {
                        _ = DestroyWindow(h);
                        return LRESULT(0);
                    }
                    _ => return DefWindowProcW(h, m, wp, lp),
                };
                with(|u| {
                    u.focus.set(to);
                    u.keys.set(true);
                });
                redraw(h);
            }
            WM_DESTROY => with(|u| {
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
