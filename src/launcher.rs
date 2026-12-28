//! The panel behind the start button: apps, files and commands from one box.

use crate::core::{calculate, fold, score, split_command, App};
use crate::index;
use crate::launch::*;
use crate::util::*;
use crate::{bar, keys, settings, settings_ui};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::UI::Controls::EM_SETCUEBANNER;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

const APPS_READY: u32 = WM_APP + 1;
const ICON_READY: u32 = WM_APP + 2;
const FILES_READY: u32 = WM_APP + 3;
const INDEX_DONE: u32 = WM_APP + 4;
/// How many copied texts are remembered, and the longest one kept.
const CLIPS: usize = 50;
const CLIP_LENGTH: usize = 200_000;
const STATUS_TIMER: usize = 1;

const WIDTH: i32 = 620;
const HEAD: i32 = 64;
const ROW: i32 = 46;
const ROWS: i32 = 10;
const FOOT: i32 = 30;
const ICON: i32 = 28;

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Files,
    Clipboard,
    Options,
    Updates,
    Settings,
    TaskManager,
    Explorer,
    Lock,
    SignOut,
    Restart,
    ShutDown,
    Quit,
}

pub const ACTIONS: [(Action, &str); 12] = [
    (Action::Files, "File manager"),
    (Action::Clipboard, "Clipboard history"),
    (Action::Options, "ExplorerRust settings"),
    (Action::Updates, "Check for updates"),
    (Action::Settings, "Windows settings"),
    (Action::TaskManager, "Task Manager"),
    (Action::Explorer, "Start Windows Explorer"),
    (Action::Lock, "Lock"),
    (Action::SignOut, "Sign out"),
    (Action::Restart, "Restart"),
    (Action::ShutDown, "Shut down"),
    (Action::Quit, "Quit ExplorerRust"),
];

/// Starting Explorer only makes sense while it is closed.
pub fn offered(a: Action) -> bool {
    match a {
        Action::Explorer => !explorer_running(),
        Action::Clipboard => settings::get().clipboard,
        _ => true,
    }
}

#[derive(Clone)]
enum Hit {
    App(usize),
    Action(Action, &'static str),
    File(PathBuf, bool),
    Run(String),
    /// The result of a sum.
    Answer(String),
    /// A text copied earlier.
    Clip(String),
}

struct Launcher {
    hwnd: HWND,
    edit: Cell<HWND>,
    big: Cell<HFONT>,
    font: Cell<HFONT>,
    small: Cell<HFONT>,
    dpi: Cell<i32>,
    apps: RefCell<Vec<(App, HBITMAP)>>,
    epoch: Cell<usize>,
    hits: RefCell<Vec<Hit>>,
    selected: Cell<usize>,
    scroll: Cell<usize>,
    /// The typed text is a program Windows knows, so it goes above the files.
    run_first: Cell<bool>,
    pending: Cell<bool>,
    enter_when_ready: Cell<bool>,
    icons: RefCell<HashMap<String, HICON>>,
    newest: Arc<AtomicU64>,
    ask: mpsc::Sender<(u64, String)>,
    /// Newest first. Kept in memory only.
    clips: RefCell<Vec<String>>,
    /// The panel shows copied texts instead of search results.
    clip_mode: Cell<bool>,
    /// Where the person was working when the panel opened.
    before: Cell<HWND>,
}

thread_local!(static L: OnceCell<Launcher> = const { OnceCell::new() });

fn with(f: impl FnOnce(&Launcher)) {
    L.with(|l| {
        if let Some(l) = l.get() {
            f(l)
        }
    });
}

pub fn create() {
    unsafe {
        register(w!("ExplorerRustLauncher"), Some(proc), CS_DROPSHADOW);
        let Ok(h) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST, w!("ExplorerRustLauncher"), w!("ExplorerRust search"),
            WS_POPUP | WS_CLIPCHILDREN, 0, 0, 100, 100, None, None, Some(hinst()), None,
        ) else {
            return;
        };
        dark_frame(h);
        round_corners(h);
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("EDIT"), None,
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32), 0, 0, 10, 10, Some(h), None, Some(hinst()), None,
        )
        .unwrap_or_default();
        hint(edit, false);
        _ = SetWindowSubclass(edit, Some(edit_proc), 1, 0);

        let newest = Arc::new(AtomicU64::new(0));
        let (ask, questions) = mpsc::channel();
        search_thread(raw(h), questions, newest.clone());
        L.with(|l| {
            _ = l.set(Launcher {
                hwnd: h, edit: Cell::new(edit), big: Default::default(), font: Default::default(),
                small: Default::default(), dpi: Cell::new(0), apps: Default::default(), epoch: Cell::new(0),
                hits: Default::default(), selected: Cell::new(0), scroll: Cell::new(0), run_first: Cell::new(false), pending: Cell::new(false),
                enter_when_ready: Cell::new(false), icons: Default::default(), newest, ask,
                clips: Default::default(), clip_mode: Cell::new(false), before: Default::default(),
            });
        });
        load_apps(h);
        refresh_index(h);
    }
}

fn hint(edit: HWND, clips: bool) {
    let s = if clips { w!("Search copied texts") } else { w!("Search apps, files and commands") };
    unsafe { SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(s.0 as isize))) };
}

fn load_apps(h: HWND) {
    let h = raw(h);
    std::thread::spawn(move || {
        let _com = Com::new();
        let apps = Box::into_raw(Box::new(index::find_apps()));
        unsafe {
            if PostMessageW(Some(hwnd(h)), APPS_READY, WPARAM(0), LPARAM(apps as isize)).is_err() {
                drop(Box::from_raw(apps));
            }
        }
    });
}

fn load_icons(h: HWND, epoch: usize, targets: Vec<String>, px: i32) {
    let h = raw(h);
    std::thread::spawn(move || {
        let _com = Com::new();
        for (i, t) in targets.iter().enumerate() {
            if let Some(b) = item_bitmap(t, px) {
                unsafe { _ = PostMessageW(Some(hwnd(h)), ICON_READY, WPARAM(epoch << 32 | i), LPARAM(b.0 as isize)) };
            }
        }
    });
}

fn refresh_index(h: HWND) {
    let h = raw(h);
    index::refresh(move || unsafe { _ = PostMessageW(Some(hwnd(h)), INDEX_DONE, WPARAM(0), LPARAM(0)) });
}

fn search_thread(h: isize, questions: mpsc::Receiver<(u64, String)>, newest: Arc<AtomicU64>) {
    std::thread::spawn(move || {
        while let Ok((id, q)) = questions.recv() {
            let stale = || newest.load(Relaxed) != id;
            if stale() {
                continue;
            }
            let found = match index::FILES.read().unwrap().as_ref() {
                Some(ix) => ix.search(&q, 60, stale),
                None => Some(Vec::new()),
            };
            let Some(found) = found else { continue };
            let p = Box::into_raw(Box::new((id, found)));
            unsafe {
                if PostMessageW(Some(hwnd(h)), FILES_READY, WPARAM(0), LPARAM(p as isize)).is_err() {
                    drop(Box::from_raw(p));
                }
            }
        }
    });
}

pub fn visible() -> bool {
    let mut v = false;
    with(|l| v = unsafe { IsWindowVisible(l.hwnd) }.as_bool());
    v
}

pub fn hide() {
    with(|l| unsafe { _ = ShowWindow(l.hwnd, SW_HIDE) });
}

/// Opens the panel next to the bar, or closes it when it is already open.
pub fn toggle(bar: RECT, bar_at_bottom: bool) {
    if visible() {
        return hide();
    }
    with(|l| unsafe {
        let h = l.hwnd;
        let front = GetForegroundWindow();
        let mut class = [0u16; 32];
        GetClassNameW(front, &mut class);
        l.before.set(if from_wide(&class).starts_with("ExplorerRust") { HWND::default() } else { front });
        l.clip_mode.set(false);
        hint(l.edit.get(), false);
        // Move first: the size depends on the monitor's scaling.
        _ = SetWindowPos(h, None, bar.left, bar.top, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
        fonts(l);
        let s = |v| scale(h, v);
        let (cx, cy) = (s(WIDTH), s(HEAD + ROW * ROWS + FOOT));
        let y = if bar_at_bottom { bar.top - cy - s(8) } else { bar.bottom + s(8) };
        _ = SetWindowPos(h, Some(HWND_TOPMOST), bar.left + s(8), y, cx, cy, SWP_NOACTIVATE);
        _ = MoveWindow(l.edit.get(), s(28), s(20), cx - s(56), s(26), true);
        _ = SetWindowTextW(l.edit.get(), w!(""));
        update();
        _ = ShowWindow(h, SW_SHOW);
        _ = SetForegroundWindow(h);
        _ = SetFocus(Some(l.edit.get()));
        SetTimer(Some(h), STATUS_TIMER, 500, None);
        load_apps(h);
        refresh_index(h);
    });
}

/// Switches the open panel to the copied texts.
pub fn show_clipboard() {
    with(|l| {
        l.clip_mode.set(true);
        hint(l.edit.get(), true);
    });
    update();
}

/// Remembers newly copied text, unless its owner (a password manager, say) asks not to.
pub fn clipboard_changed(owner: HWND) {
    if !settings::get().clipboard {
        with(|l| l.clips.borrow_mut().clear());
        return;
    }
    let Some(t) = copied_text(owner) else { return };
    with(|l| {
        let mut c = l.clips.borrow_mut();
        c.retain(|x| *x != t);
        c.insert(0, t);
        c.truncate(CLIPS);
    });
    let mut showing = false;
    with(|l| showing = l.clip_mode.get());
    if showing && visible() {
        update();
    }
}

fn copied_text(owner: HWND) -> Option<String> {
    unsafe {
        let secret = [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("Clipboard Viewer Ignore")];
        if secret.iter().any(|f| IsClipboardFormatAvailable(RegisterClipboardFormatW(*f)).is_ok()) {
            return None;
        }
        // The program that just copied may still have the clipboard open.
        let mut tries = 0;
        while OpenClipboard(Some(owner)).is_err() {
            tries += 1;
            if tries == 5 {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let read = |format: u32, most: usize| {
            let m = HGLOBAL(GetClipboardData(format).ok()?.0);
            let p = GlobalLock(m) as *const u16;
            if p.is_null() {
                return None;
            }
            let v = std::slice::from_raw_parts(p, (GlobalSize(m) / 2).min(most)).to_vec();
            _ = GlobalUnlock(m);
            Some(v)
        };
        let allowed = read(RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")), 2).is_none_or(|v| v != [0, 0]);
        let text = if allowed { read(13, CLIP_LENGTH + 1) } else { None };
        _ = CloseClipboard();
        // A cut-off text would be worse than none.
        text.filter(|t| t.len() <= CLIP_LENGTH).map(|t| from_wide(&t)).filter(|t| !t.trim().is_empty())
    }
}

/// Puts a copied text back on the clipboard and types it where the person was.
fn paste(clip: &str, to: HWND) {
    let mut h = HWND::default();
    with(|l| h = l.hwnd);
    crate::shellops::clipboard_text(h, clip);
    let to = raw(to);
    if to == 0 {
        return;
    }
    std::thread::spawn(move || unsafe {
        for _ in 0..8 {
            std::thread::sleep(std::time::Duration::from_millis(60));
            if raw(GetForegroundWindow()) == to {
                keys::send(&[(VK_CONTROL, false), (VK_V, false), (VK_V, true), (VK_CONTROL, true)]);
                return;
            }
            _ = SetForegroundWindow(hwnd(to));
        }
    });
}

/// The installed app that a window belongs to.
pub fn find_app(program: &str, id: &str) -> Option<App> {
    let mut found = None;
    let by_id = format!("shell:AppsFolder\\{id}");
    with(|l| {
        let apps = l.apps.borrow();
        let same = |a: &App| a.program.as_ref().is_some_and(|(p, args)| args.is_empty() && p.eq_ignore_ascii_case(program));
        found = apps.iter().find(|a| !id.is_empty() && a.0.target == by_id).or_else(|| apps.iter().find(|a| same(&a.0))).map(|a| a.0.clone());
    });
    found
}

/// Follows a theme change.
pub fn refresh() {
    with(|l| {
        dark_frame(l.hwnd);
        redraw(l.hwnd);
        redraw(l.edit.get());
    });
}

fn fonts(l: &Launcher) {
    let dpi = scale(l.hwnd, 96);
    if l.dpi.replace(dpi) == dpi {
        return;
    }
    unsafe {
        for (slot, px, weight) in [(&l.big, 18, 400), (&l.font, 14, 400), (&l.small, 12, 400)] {
            let old = slot.replace(make_font(l.hwnd, px, weight));
            if !old.is_invalid() {
                _ = DeleteObject(old.into());
            }
        }
        SendMessageW(l.edit.get(), WM_SETFONT, Some(WPARAM(l.big.get().0 as usize)), Some(LPARAM(1)));
    }
}

/// Rebuilds the results for whatever is typed now. File results follow a moment later.
fn update() {
    with(|l| {
        let query = window_text(l.edit.get());
        let query = query.trim();
        let folded = fold(query);
        let words: Vec<&str> = folded.split_whitespace().collect();
        let mut hits = Vec::new();
        let clips = l.clip_mode.get();
        if clips {
            let c = l.clips.borrow();
            hits.extend(c.iter().filter(|c| words.is_empty() || score(&words, &fold(c)).is_some()).cloned().map(Hit::Clip));
        } else if words.is_empty() {
            hits.extend((0..l.apps.borrow().len()).map(Hit::App));
        } else {
            hits.extend(calculate(query).map(Hit::Answer));
            let mut found: Vec<(i32, Hit)> = Vec::new();
            for (i, (a, _)) in l.apps.borrow().iter().enumerate() {
                if let Some(s) = score(&words, &a.folded) {
                    found.push((s, Hit::App(i)));
                }
            }
            for (a, name) in ACTIONS.into_iter().filter(|a| offered(a.0)) {
                if let Some(s) = score(&words, &fold(name)) {
                    found.push((s - 1, Hit::Action(a, name)));
                }
            }
            found.sort_by_key(|f| -f.0);
            hits.extend(found.into_iter().take(8).map(|f| f.1));
            l.run_first.set(words.len() == 1 && find_program(query).is_some());
            hits.push(Hit::Run(query.to_string()));
        }
        *l.hits.borrow_mut() = hits;
        l.selected.set(0);
        l.scroll.set(0);
        l.enter_when_ready.set(false);
        let search = !clips && !words.is_empty();
        l.pending.set(search);
        let id = l.newest.fetch_add(1, Relaxed) + 1;
        if search {
            _ = l.ask.send((id, query.to_string()));
        }
        redraw(l.hwnd);
    });
}

fn files_ready(id: u64, found: Vec<(String, bool)>) {
    let mut go = false;
    with(|l| {
        if id != l.newest.load(Relaxed) {
            return;
        }
        let mut hits = l.hits.borrow_mut();
        let run = if l.run_first.get() { None } else { hits.pop() };
        let was_on_run = run.is_some() && l.selected.get() == hits.len() && !hits.is_empty();
        hits.extend(found.into_iter().map(|(p, d)| Hit::File(p.into(), d)));
        hits.extend(run);
        if was_on_run {
            l.selected.set(hits.len() - 1);
            drop(hits);
            select(l, 0);
        }
        l.pending.set(false);
        go = l.enter_when_ready.take();
        redraw(l.hwnd);
    });
    if go {
        activate(false);
    }
}

fn select(l: &Launcher, by: isize) {
    let n = l.hits.borrow().len();
    if n == 0 {
        return;
    }
    let s = l.selected.get().saturating_add_signed(by).min(n - 1);
    l.selected.set(s);
    let rows = ROWS as usize;
    if s < l.scroll.get() {
        l.scroll.set(s);
    } else if s >= l.scroll.get() + rows {
        l.scroll.set(s + 1 - rows);
    }
    redraw(l.hwnd);
}

fn activate(reveal: bool) {
    let mut hit = None;
    with(|l| {
        let hits = l.hits.borrow();
        hit = hits.get(l.selected.get()).cloned();
        // Someone who types and hits Enter fast means the file, not a command.
        if matches!(hit, Some(Hit::Run(_))) && l.pending.get() && !l.run_first.get() {
            l.enter_when_ready.set(true);
            hit = None;
        }
    });
    let Some(hit) = hit else { return };
    let mut before = HWND::default();
    with(|l| before = l.before.get());
    if matches!(hit, Hit::Clip(_)) && !before.is_invalid() {
        // Only the window in front may pass that place on, so this comes before hiding.
        unsafe { _ = SetForegroundWindow(before) };
    }
    hide();
    match hit {
        Hit::App(i) => with(|l| {
            if let Some((a, _)) = l.apps.borrow().get(i) {
                launch(a.clone());
            }
        }),
        Hit::Action(a, _) => run_action(a),
        Hit::Answer(s) => {
            let mut h = HWND::default();
            with(|l| h = l.hwnd);
            crate::shellops::clipboard_text(h, &s);
        }
        Hit::Clip(s) => paste(&s, before),
        Hit::File(p, dir) => {
            if reveal || dir {
                // Given a file, the file manager opens its folder and selects it.
                open_file_manager(Some(&p));
            } else {
                open(&p, "", p.parent());
            }
        }
        Hit::Run(s) => {
            let s = crate::shellops::expand_variables(&s).to_string_lossy().into_owned();
            let whole = Path::new(s.trim_matches('"'));
            if whole.is_dir() {
                open_file_manager(Some(whole));
            } else if whole.is_file() {
                open(whole, "", whole.parent());
            } else {
                let (program, args) = split_command(&s);
                open(program, args, known_folder(&windows::Win32::UI::Shell::FOLDERID_Profile).as_deref());
            }
        }
    }
}

pub fn run_action(a: Action) {
    let confirm = |q: &str| message(None, q, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_TOPMOST | MB_SETFOREGROUND) == IDYES;
    let shutdown = |args: &[&str]| {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        if let Err(e) = std::process::Command::new(system_tool("shutdown.exe")).args(args).creation_flags(NO_WINDOW).spawn() {
            message(None, &format!("That didn't work.\n\n{e}"), MB_ICONWARNING);
        }
    };
    match a {
        Action::Files => open_file_manager(None),
        Action::Clipboard => bar::open_clipboard(),
        Action::Options => settings_ui::show(),
        Action::Updates => bar::check_for_updates(),
        Action::Settings => open("ms-settings:", "", None),
        Action::TaskManager => open(system_tool("Taskmgr.exe"), "", None),
        Action::Explorer => start_explorer(),
        Action::Lock => unsafe { _ = windows::Win32::System::Shutdown::LockWorkStation() },
        Action::SignOut if confirm("Sign out? Unsaved work in open apps may be lost.") => shutdown(&["/l"]),
        Action::Restart if confirm("Restart the computer?") => shutdown(&["/r", "/t", "0"]),
        Action::ShutDown if confirm("Shut down the computer?") => shutdown(&["/s", "/t", "0"]),
        Action::Quit => {
            // Quitting with Explorer closed would leave an empty screen.
            if !explorer_running() {
                let q = "Windows Explorer is closed, so quitting leaves you without a taskbar.\n\nStart Windows Explorer first?";
                match message(None, q, MB_YESNOCANCEL | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND) {
                    IDYES => start_explorer(),
                    IDNO => {}
                    _ => return,
                }
            }
            crate::bar::quit()
        }
        _ => {}
    }
}

fn row_at(l: &Launcher, x: i32, y: i32) -> Option<usize> {
    let (top, row) = (scale(l.hwnd, HEAD), scale(l.hwnd, ROW));
    if x < 0 || y < top || y >= top + row * ROWS {
        return None;
    }
    let i = l.scroll.get() + ((y - top) / row) as usize;
    (i < l.hits.borrow().len()).then_some(i)
}

fn draw(l: &Launcher, dc: HDC, r: RECT) {
    let s = |v| scale(l.hwnd, v);
    fill(dc, &r, bg());
    round(dc, &rect(s(14), s(12), r.right - s(28), s(42)), s(10), field());
    let apps = l.apps.borrow();
    let hits = l.hits.borrow();
    for (n, hit) in hits.iter().skip(l.scroll.get()).take(ROWS as usize).enumerate() {
        let y = s(HEAD) + s(ROW) * n as i32;
        if n + l.scroll.get() == l.selected.get() {
            round(dc, &rect(s(8), y, r.right - s(16), s(ROW) - s(2)), s(8), chosen());
        }
        let (ix, iy, isz) = (s(20), y + (s(ROW) - s(ICON)) / 2 - s(1), s(ICON));
        let (title, sub) = match hit {
            Hit::App(i) => {
                let Some((a, bmp)) = apps.get(*i) else { continue };
                if !bmp.is_invalid() {
                    draw_bitmap(dc, *bmp, ix, iy, isz);
                }
                (a.name.clone(), String::new())
            }
            Hit::Action(_, name) => (name.to_string(), "Command".into()),
            Hit::Run(q) => (format!("Run \u{201c}{q}\u{201d}"), "Program, folder or web address".into()),
            Hit::Answer(s) => (format!("= {s}"), "Enter copies the result".into()),
            Hit::Clip(c) => {
                let short: String = c.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
                let lines = c.trim().lines().count();
                (short, format!("{} characters{}", c.chars().count(), if lines > 1 { format!(", {lines} lines") } else { String::new() }))
            }
            Hit::File(p, dir) => {
                let ext = if *dir { "/".into() } else { p.extension().unwrap_or_default().to_string_lossy().to_lowercase() };
                let icon = *l.icons.borrow_mut().entry(ext).or_insert_with(|| type_icon(p, *dir, false));
                unsafe { _ = DrawIconEx(dc, ix, iy, icon, isz, isz, 0, None, DI_NORMAL) };
                (
                    p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    p.parent().map(|p| p.display().to_string()).unwrap_or_default(),
                )
            }
        };
        if let Some(sign) = match hit {
            Hit::Action(..) | Hit::Run(_) => Some("\u{203a}"),
            Hit::Answer(_) => Some("="),
            Hit::Clip(_) => Some("\u{201d}"),
            _ => None,
        } {
            round(dc, &rect(ix, iy, isz, isz), s(8), accent());
            text(dc, l.font.get(), sign, rect(ix, iy - s(1), isz, isz), rgb(255, 255, 255), DT_CENTER);
        }
        let (tx, tw) = (s(62), r.right - s(62) - s(20));
        if sub.is_empty() {
            text(dc, l.font.get(), &title, rect(tx, y, tw, s(ROW) - s(2)), ink(), DT_LEFT);
        } else {
            text(dc, l.font.get(), &title, rect(tx, y + s(3), tw, s(20)), ink(), DT_LEFT);
            text(dc, l.small.get(), &sub, rect(tx, y + s(22), tw, s(17)), muted(), DT_LEFT | DT_PATH_ELLIPSIS);
        }
    }
    if hits.is_empty() && l.clip_mode.get() {
        let r = rect(0, s(HEAD), r.right, s(ROW) * 2);
        text(dc, l.font.get(), "Texts you copy will show up here", r, muted(), DT_CENTER);
    }
    // Scroll position
    let (n, rows) = (hits.len() as i32, ROWS);
    if n > rows {
        let track = s(ROW) * rows;
        let len = (track * rows / n).max(s(24));
        let y = s(HEAD) + (track - len) * l.scroll.get() as i32 / (n - rows);
        round(dc, &rect(r.right - s(6), y, s(3), len), s(3), line());
    }
    let count = index::count();
    let status = if index::building() { format!("Reading file names\u{2026} {count}") } else { format!("{count} files and folders") };
    let status = format!("{}   \u{00b7}   {status}", env!("CARGO_PKG_VERSION"));
    let f = rect(s(20), r.bottom - s(FOOT), r.right - s(40), s(FOOT) - s(4));
    let help = if l.clip_mode.get() { "Enter pastes   Esc closes" } else { "Enter opens   Ctrl+Enter shows the folder   Right-click pins" };
    text(dc, l.small.get(), &status, f, muted(), DT_LEFT);
    text(dc, l.small.get(), help, f, muted(), DT_RIGHT);
}

extern "system" fn edit_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        match m {
            WM_KEYDOWN => {
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                let page = ROWS as isize;
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_DOWN => with(|l| select(l, 1)),
                    VK_UP => with(|l| select(l, -1)),
                    VK_NEXT => with(|l| select(l, page)),
                    VK_PRIOR => with(|l| select(l, -page)),
                    VK_RETURN => activate(ctrl),
                    VK_ESCAPE => hide(),
                    _ => return DefSubclassProc(h, m, wp, lp),
                }
                LRESULT(0)
            }
            // Enter and Esc would only make the box beep.
            WM_CHAR if matches!(wp.0, 10 | 13 | 27) => LRESULT(0),
            _ => DefSubclassProc(h, m, wp, lp),
        }
    }
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_PAINT => {
                let mut ready = false;
                with(|l| {
                    ready = true;
                    paint(h, |dc, r| draw(l, dc, r))
                });
                if !ready {
                    return DefWindowProcW(h, m, wp, lp);
                }
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_CTLCOLOREDIT => {
                let dc = HDC(wp.0 as *mut _);
                SetTextColor(dc, ink());
                SetBkColor(dc, field());
                SetDCBrushColor(dc, field());
                return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE => update(),
            WM_ACTIVATE if (wp.0 & 0xffff) as u32 == WA_INACTIVE => hide(),
            WM_SHOWWINDOW if wp.0 == 0 => _ = KillTimer(Some(h), STATUS_TIMER),
            WM_TIMER if index::building() => redraw(h),
            WM_MOUSEMOVE => with(|l| {
                if let Some(i) = row_at(l, lo(lp.0), hi(lp.0)) {
                    if l.selected.replace(i) != i {
                        redraw(h);
                    }
                }
            }),
            WM_LBUTTONUP => {
                let mut hit = false;
                with(|l| {
                    if let Some(i) = row_at(l, lo(lp.0), hi(lp.0)) {
                        l.selected.set(i);
                        hit = true;
                    }
                });
                if hit {
                    activate(GetKeyState(VK_CONTROL.0 as i32) < 0);
                }
            }
            WM_RBUTTONUP => {
                let mut app = None;
                with(|l| {
                    if let Some(i) = row_at(l, lo(lp.0), hi(lp.0)) {
                        l.selected.set(i);
                        if let Some(Hit::App(a)) = l.hits.borrow().get(i) {
                            app = l.apps.borrow().get(*a).map(|a| a.0.clone());
                        }
                    }
                });
                if let Some(a) = app {
                    let mut p = POINT::default();
                    _ = GetCursorPos(&mut p);
                    let pin = if bar::is_pinned(&a) { "Unpin from the taskbar" } else { "Pin to the taskbar" };
                    match crate::shellops::popup(h, p, &[(1, "Open"), (2, pin)]) {
                        1 => activate(false),
                        2 => bar::toggle_pin(&a),
                        _ => {}
                    }
                }
            }
            WM_MOUSEWHEEL => with(|l| {
                let most = l.hits.borrow().len().saturating_sub(ROWS as usize);
                let step = if hi(wp.0 as isize) > 0 { -3 } else { 3 };
                l.scroll.set(l.scroll.get().saturating_add_signed(step).min(most));
                let top = l.scroll.get();
                l.selected.set(l.selected.get().clamp(top, top + ROWS as usize - 1));
                redraw(h);
            }),
            APPS_READY => {
                let apps = *Box::from_raw(lp.0 as *mut Vec<App>);
                with(|l| {
                    let same = {
                        let old = l.apps.borrow();
                        old.len() == apps.len() && old.iter().zip(&apps).all(|(a, b)| a.0.target == b.target)
                    };
                    if same || apps.is_empty() {
                        return;
                    }
                    l.epoch.set(l.epoch.get() + 1);
                    load_icons(h, l.epoch.get(), apps.iter().map(|a| a.target.clone()).collect(), scale(h, ICON));
                    let new = apps.into_iter().map(|a| (a, HBITMAP::default())).collect();
                    for (_, b) in l.apps.replace(new) {
                        if !b.is_invalid() {
                            _ = DeleteObject(b.into());
                        }
                    }
                    update();
                });
            }
            ICON_READY => with(|l| {
                let bmp = HBITMAP(lp.0 as *mut _);
                let mut apps = l.apps.borrow_mut();
                match apps.get_mut(wp.0 & 0xffff_ffff) {
                    Some(a) if wp.0 >> 32 == l.epoch.get() => {
                        a.1 = bmp;
                        redraw(h);
                    }
                    _ => _ = DeleteObject(bmp.into()),
                }
            }),
            FILES_READY => {
                let (id, found) = *Box::from_raw(lp.0 as *mut (u64, Vec<(String, bool)>));
                files_ready(id, found);
            }
            INDEX_DONE => redraw(h),
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
