//! The file manager window.

use crate::core::*;
use crate::shellops::*;
use crate::launch::open;
use crate::util::*;
use crate::undo::{self, Step};
use crate::{drop, find, rename_ui, settings, zips};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const LOADED: u32 = WM_APP + 1;
const CHANGED: u32 = WM_APP + 2;
const FOUND: u32 = WM_APP + 3;
const SELECT_STEM: u32 = WM_APP + 4;
pub const OP_DONE: u32 = WM_APP + 5;
const THUMB: u32 = WM_APP + 6;
const PREVIEW: u32 = WM_APP + 7;
/// Carries work back from a background thread.
const RUN: u32 = WM_APP + 8;
const PREVIEW_TIMER: usize = 1;

const TABS: i32 = 38;
const BAR: i32 = 50;
/// Where the list starts.
const TOP: i32 = TABS + BAR;
const PANE: i32 = 290;
const THUMB_SIZE: i32 = 96;
const MOST_TEXT: u64 = 48 * 1024;
const MOST_DRAGGED: u64 = 50 << 20;
const SIDE: i32 = 210;
const FOOT: i32 = 26;
const PLACE: i32 = 32;
const SEARCH_LIMIT: usize = 10_000;
const SELECT_FOCUS: LIST_VIEW_ITEM_STATE_FLAGS = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
const COLUMNS: [(&str, i32); 4] = [("Name", 0), ("Modified", 150), ("Type", 170), ("Size", 90)];

struct Place {
    name: String,
    path: PathBuf,
    icon: HICON,
    /// Used share of a drive, for the small bar under it.
    used: Option<f64>,
}

/// An empty path stands for "This PC", the list of drives.
struct Loaded {
    id: u64,
    path: PathBuf,
    result: Result<Vec<Entry>, String>,
}
struct Found {
    id: u64,
    items: Vec<Entry>,
    done: bool,
    note: String,
}

/// What a search below the folder looks for.
#[derive(Clone, Copy, PartialEq, Default)]
enum Look {
    #[default]
    Names,
    Contents,
    Duplicates,
}

/// A folder with its own history. The one in front lives in `Files` itself.
#[derive(Clone)]
struct Tab {
    path: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    sort: (SortKey, bool),
    selected: Vec<String>,
}

/// A request for one small picture, and later its answer.
struct Thumb {
    id: u64,
    path: PathBuf,
    modified: u64,
    size: i32,
    picture: isize,
}

/// What the pane on the right shows.
#[derive(Default)]
struct Preview {
    id: u64,
    entry: Option<Entry>,
    picture: isize,
    text: String,
}
impl Drop for Preview {
    fn drop(&mut self) {
        unsafe { _ = DeleteObject(HBITMAP(self.picture as *mut _).into()) };
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Spot {
    Tab(usize),
    CloseTab(usize),
    NewTab,
    Thumbnails,
    Preview,
    Back,
    Forward,
    Up,
    Place(usize),
}

struct Files {
    hwnd: HWND,
    list: HWND,
    address: HWND,
    filter: HWND,
    font: Cell<HFONT>,
    small: Cell<HFONT>,
    path: RefCell<PathBuf>,
    back: RefCell<Vec<PathBuf>>,
    forward: RefCell<Vec<PathBuf>>,
    items: RefCell<Vec<Entry>>,
    view: RefCell<Vec<usize>>,
    sort: Cell<(SortKey, bool)>,
    show_hidden: Cell<bool>,
    /// Showing results of a search below this folder instead of the folder itself.
    searching: Cell<bool>,
    look: Cell<Look>,
    /// Folder sizes that were added up, and when.
    sizes: RefCell<HashMap<PathBuf, (u64, Instant)>>,
    busy: Cell<bool>,
    note: RefCell<String>,
    places: RefCell<Vec<Place>>,
    hover: Cell<Option<Spot>>,
    newest: Arc<AtomicU64>,
    /// Names to select, and whether to start renaming, once the folder has loaded.
    select_next: RefCell<Vec<String>>,
    rename_next: Cell<bool>,
    images: RefCell<HashMap<String, i32>>,
    ops: Cell<usize>,
    closing: Cell<bool>,
    tabs: RefCell<Vec<Tab>>,
    tab: Cell<usize>,
    /// Places in the list of large pictures, by file and time of its last change.
    thumbs: RefCell<HashMap<(PathBuf, u64), i32>>,
    thumb_images: Cell<HIMAGELIST>,
    thumb_id: Arc<AtomicU64>,
    thumb_ask: mpsc::Sender<Thumb>,
    preview: RefCell<Preview>,
    preview_id: Arc<AtomicU64>,
    /// The folder that files would go into if they were dropped now.
    drop_to: RefCell<Option<PathBuf>>,
    menu: RefCell<Option<IContextMenu3>>,
}

thread_local!(static F: OnceCell<Files> = const { OnceCell::new() });
fn with<R: Default>(f: impl FnOnce(&Files) -> R) -> R {
    F.with(|x| x.get().map(f).unwrap_or_default())
}

pub fn run(start: Option<PathBuf>) {
    unsafe {
        _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES,
        });
        dark_menus();
        register(w!("ExplorerRustFiles"), Some(proc), WNDCLASS_STYLES(0));
        let Ok(h) = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("ExplorerRustFiles"), w!("Files"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT, CW_USEDEFAULT, 1040, 660, None, None, Some(hinst()), None,
        ) else {
            return;
        };
        dark_frame(h);
        let child = |class: PCWSTR, style: u32| {
            CreateWindowExW(
                WINDOW_EX_STYLE(0), class, None, WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style),
                0, 0, 10, 10, Some(h), None, Some(hinst()), None,
            )
            .unwrap_or_default()
        };
        let list = child(
            w!("SysListView32"),
            LVS_REPORT | LVS_OWNERDATA | LVS_SHAREIMAGELISTS | LVS_EDITLABELS | LVS_SHOWSELALWAYS,
        );
        let address = child(w!("EDIT"), ES_AUTOHSCROLL as u32);
        let filter = child(w!("EDIT"), ES_AUTOHSCROLL as u32);
        send(filter, EM_SETCUEBANNER, 1, w!("Filter, Enter for subfolders").0 as isize);
        send(
            list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0,
            (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_HEADERDRAGDROP) as isize,
        );
        let mut info = SHFILEINFOW::default();
        let images = SHGetFileInfoW(
            w!("folder"), FILE_ATTRIBUTE_DIRECTORY, Some(&mut info), size_of::<SHFILEINFOW>() as u32,
            SHGFI_USEFILEATTRIBUTES | SHGFI_SYSICONINDEX | SHGFI_SMALLICON,
        );
        send(list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, images as isize);
        for (i, (name, _)) in COLUMNS.iter().enumerate() {
            let mut t = w(name);
            let c = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT, cx: 100, pszText: windows::core::PWSTR(t.0.as_mut_ptr()),
                fmt: if i == 3 { LVCFMT_RIGHT } else { LVCFMT_LEFT }, ..Default::default()
            };
            send(list, LVM_INSERTCOLUMNW, i, &c as *const _ as isize);
        }
        _ = SetWindowSubclass(list, Some(list_proc), 1, 0);
        let thumb_id = Arc::new(AtomicU64::new(1));
        let (thumb_ask, questions) = mpsc::channel();
        thumb_thread(raw(h), questions, thumb_id.clone());

        F.with(|f| {
            _ = f.set(Files {
                hwnd: h, list, address, filter, font: Default::default(), small: Default::default(),
                path: Default::default(), back: Default::default(), forward: Default::default(),
                items: Default::default(), view: Default::default(), sort: Cell::new((SortKey::Name, false)),
                show_hidden: Cell::new(false), searching: Cell::new(false), look: Default::default(), sizes: Default::default(), busy: Cell::new(false),
                note: Default::default(), places: Default::default(), hover: Cell::new(None),
                newest: Arc::new(AtomicU64::new(0)), select_next: Default::default(), rename_next: Cell::new(false),
                images: Default::default(), ops: Cell::new(0), closing: Cell::new(false),
                tabs: RefCell::new(vec![Tab {
                    path: PathBuf::new(), back: Vec::new(), forward: Vec::new(), sort: (SortKey::Name, false), selected: Vec::new(),
                }]),
                tab: Cell::new(0), thumbs: Default::default(), thumb_images: Default::default(), thumb_id, thumb_ask,
                preview: Default::default(), preview_id: Default::default(), drop_to: Default::default(),
                menu: Default::default(),
            });
        });
        drop::accept(h, drop::Hooks { folder: drop_folder, show: show_drop, start: start_drop });
        place_window(h);
        colors();
        with(set_fonts);
        with(set_view);
        with(load_places);
        layout();
        std::thread::spawn(zips::tidy);

        let start = start.or_else(|| known_folder(&FOLDERID_Profile)).unwrap_or_default();
        // Given a file, show its folder with the file selected.
        if start.is_file() {
            with(|f| *f.select_next.borrow_mut() = vec![file_name(&start)]);
            go(start.parent().map(Path::to_path_buf).unwrap_or_default());
        } else if start.is_dir() || start.as_os_str().is_empty() {
            go(start);
        } else {
            go(PathBuf::new());
            say(format!("Can't find {}", start.display()));
        }
        _ = ShowWindow(h, SW_SHOW);
        _ = SetForegroundWindow(h);
        _ = SetFocus(Some(list));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if rename_ui::handles(&msg) {
                continue;
            }
            let handled = match msg.message {
                WM_KEYDOWN | WM_SYSKEYDOWN => key(VIRTUAL_KEY(msg.wParam.0 as u16)),
                WM_XBUTTONDOWN => {
                    step(msg.wParam.0 >> 16 == 1);
                    true
                }
                // Enter and Esc would only make the text boxes beep.
                WM_CHAR => matches!(msg.wParam.0, 10 | 13 | 27) && with(|f| msg.hwnd == f.address || msg.hwnd == f.filter),
                _ => false,
            };
            if !handled {
                _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// Sizes a new window for its monitor and keeps it clear of taskbars.
fn place_window(h: HWND) {
    unsafe {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        _ = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi);
        let (a, mut r) = (mi.rcWork, RECT::default());
        _ = GetWindowRect(h, &mut r);
        let (cx, cy) = (scale(h, 1040).min(a.right - a.left), scale(h, 660).min(a.bottom - a.top));
        let (x, y) = (r.left.clamp(a.left, a.right - cx), r.top.clamp(a.top, a.bottom - cy));
        _ = SetWindowPos(h, None, x, y, cx, cy, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn send(h: HWND, m: u32, wp: usize, lp: isize) -> isize {
    unsafe { SendMessageW(h, m, Some(WPARAM(wp)), Some(LPARAM(lp))).0 }
}
fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}
fn set_text(h: HWND, s: &str) {
    unsafe { _ = SetWindowTextW(h, w(s).p()) };
}
fn current() -> PathBuf {
    with(|f| f.path.borrow().clone())
}
fn at_drives() -> bool {
    with(|f| f.path.borrow().as_os_str().is_empty())
}
/// Whether we are looking inside a ZIP file.
fn in_zip() -> bool {
    zips::split(&current()).is_some()
}
/// Nothing can be changed in the list of drives or inside a ZIP file.
fn fixed() -> bool {
    let zip = in_zip();
    if zip {
        say("ZIP files open read-only. Copy or extract the files first.");
    }
    zip || at_drives()
}
fn say(s: impl Into<String>) {
    with(|f| {
        *f.note.borrow_mut() = s.into();
        redraw(f.hwnd);
    });
}

fn set_fonts(f: &Files) {
    unsafe {
        for (slot, px) in [(&f.font, 13), (&f.small, 12)] {
            let old = slot.replace(make_font(f.hwnd, px, 400));
            if !old.is_invalid() {
                _ = DeleteObject(old.into());
            }
        }
    }
    for c in [f.list, f.address, f.filter] {
        send(c, WM_SETFONT, f.font.get().0 as usize, 1);
    }
}

fn load_places(f: &Files) {
    let mut v = Vec::new();
    for id in [
        &FOLDERID_Profile, &FOLDERID_Desktop, &FOLDERID_Documents, &FOLDERID_Downloads, &FOLDERID_Pictures,
        &FOLDERID_Music, &FOLDERID_Videos,
    ] {
        if let Some(path) = known_folder(id) {
            let name = shell_info(&path, true, true).name;
            v.push(Place { name: if name.is_empty() { file_name(&path) } else { name }, icon: real_icon(&path), path, used: None });
        }
    }
    v.push(Place { name: "This PC".into(), path: PathBuf::new(), icon: HICON::default(), used: None });
    for (path, kind) in drives() {
        let letter = path.display().to_string().trim_end_matches('\\').to_string();
        // Only local disks are asked for details; a missing network drive would hang the window.
        let fixed = kind == 3;
        let name = if fixed { shell_info(&path, true, true).name } else { String::new() };
        let name = if !name.is_empty() { name } else if kind == 4 { format!("Network ({letter})") } else { format!("Drive ({letter})") };
        let (mut total, mut free) = (0u64, 0u64);
        let known = fixed && unsafe { GetDiskFreeSpaceExW(w(&path).p(), None, Some(&mut total), Some(&mut free)) }.is_ok();
        let used = (known && total > 0).then(|| 1.0 - free as f64 / total as f64);
        v.push(Place { name, icon: if fixed { real_icon(&path) } else { HICON::default() }, path, used });
    }
    for old in f.places.replace(v) {
        unsafe { _ = DestroyIcon(old.icon) };
    }
    redraw(f.hwnd);
}

fn real_icon(p: &Path) -> HICON {
    let mut i = SHFILEINFOW::default();
    unsafe {
        SHGetFileInfoW(w(p).p(), Default::default(), Some(&mut i), size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_SMALLICON)
    };
    i.hIcon
}

// ---- Navigation and loading ----

/// Opens a folder and remembers where we were.
fn go(to: PathBuf) {
    with(|f| {
        let from = f.path.borrow().clone();
        if from != to && f.newest.load(Relaxed) > 0 {
            f.back.borrow_mut().push(from);
            f.forward.borrow_mut().clear();
        }
    });
    show(to);
}

fn step(back: bool) {
    let to = with(|f| {
        let (a, b) = if back { (&f.back, &f.forward) } else { (&f.forward, &f.back) };
        let to = a.borrow_mut().pop()?;
        b.borrow_mut().push(f.path.borrow().clone());
        Some(to)
    });
    if let Some(to) = to {
        let from = current();
        if from.parent() == Some(&to) {
            with(|f| *f.select_next.borrow_mut() = vec![file_name(&from)]);
        }
        show(to);
    }
}

fn up() {
    if at_drives() {
        return;
    }
    let from = current();
    with(|f| *f.select_next.borrow_mut() = vec![file_name(&from)]);
    go(from.parent().map(Path::to_path_buf).unwrap_or_default());
}

fn show(to: PathBuf) {
    forget_thumbs();
    with(|f| {
        *f.path.borrow_mut() = to.clone();
        f.note.borrow_mut().clear();
        f.items.borrow_mut().clear();
        f.view.borrow_mut().clear();
        f.searching.set(false);
        send(f.list, LVM_SETITEMCOUNT, 0, 0);
        set_text(f.filter, "");
        let (address, title) = if to.as_os_str().is_empty() {
            ("This PC".to_string(), "This PC".to_string())
        } else {
            let name = file_name(&to);
            let full = to.display().to_string();
            (full.clone(), if name.is_empty() { full } else { name })
        };
        set_text(f.address, &address);
        set_text(f.hwnd, &title);
    });
    reload();
}

/// Reads the current folder in the background, then watches it for changes.
fn reload() {
    with(|f| {
        f.searching.set(false);
        f.busy.set(true);
        let id = f.newest.fetch_add(1, Relaxed) + 1;
        let (path, hidden, newest, h) = (f.path.borrow().clone(), f.show_hidden.get(), f.newest.clone(), raw(f.hwnd));
        std::thread::spawn(move || {
            let _com = Com::new();
            // Start watching before reading, so nothing slips in between.
            let watch = if path.as_os_str().is_empty() {
                None
            } else {
                unsafe {
                    FindFirstChangeNotificationW(
                        w(long(&path)).p(), false,
                        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE
                            | FILE_NOTIFY_CHANGE_LAST_WRITE,
                    )
                    .ok()
                }
            };
            let result = if path.as_os_str().is_empty() { Ok(drive_entries()) } else {
                match zips::split(&path) {
                    Some((zip, inner)) => zips::list(&zip, &inner),
                    None => read_folder(&path, hidden),
                }
            };
            post(h, LOADED, Loaded { id, path, result });
            let Some(watch) = watch else { return };
            unsafe {
                while newest.load(Relaxed) == id {
                    if WaitForSingleObject(watch, 400) == WAIT_OBJECT_0 {
                        // Changes tend to come in bursts.
                        std::thread::sleep(Duration::from_millis(500));
                        _ = PostMessageW(Some(hwnd(h)), CHANGED, WPARAM(id as usize), LPARAM(0));
                        break;
                    }
                }
                _ = FindCloseChangeNotification(watch);
            }
        });
        redraw(f.hwnd);
    });
}

fn post<T>(h: isize, m: u32, v: T) {
    let p = Box::into_raw(Box::new(v));
    unsafe {
        if PostMessageW(Some(hwnd(h)), m, WPARAM(0), LPARAM(p as isize)).is_err() {
            drop_box(p);
        }
    }
}

fn drive_entries() -> Vec<Entry> {
    drives()
        .into_iter()
        .map(|(path, _)| {
            let i = shell_info(&path, true, true);
            let mut size = 0;
            unsafe { _ = GetDiskFreeSpaceExW(w(&path).p(), None, Some(&mut size), None) };
            let name = if i.name.is_empty() { path.display().to_string() } else { i.name };
            Entry { name, path, is_dir: true, hidden: false, size, modified: 0, kind: i.kind, copy: None }
        })
        .collect()
}

fn extension(p: &Path) -> String {
    p.extension().unwrap_or_default().to_string_lossy().to_lowercase()
}

/// Turns a directory entry into a list row. The kind text is looked up once per extension.
fn entry(e: &std::fs::DirEntry, name: String, kinds: &mut HashMap<String, String>) -> Option<Entry> {
    use std::os::windows::fs::MetadataExt;
    let m = e.metadata().ok()?;
    let path = e.path();
    // A link to a folder should open like a folder.
    let is_dir = m.is_dir() || (m.file_type().is_symlink() && path.is_dir());
    let key = if is_dir { "/".into() } else { extension(&path) };
    let kind = kinds.entry(key).or_insert_with(|| shell_info(&path, is_dir, false).kind).clone();
    Some(Entry {
        name, is_dir, kind, path, copy: None,
        hidden: m.file_attributes() & FILE_ATTRIBUTE_HIDDEN.0 != 0,
        size: if is_dir { 0 } else { m.len() },
        modified: m.last_write_time(),
    })
}

fn read_folder(path: &Path, hidden: bool) -> Result<Vec<Entry>, String> {
    let mut kinds = HashMap::new();
    let dir = std::fs::read_dir(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => "You don't have permission to open this folder.".to_string(),
        std::io::ErrorKind::NotFound => "This folder no longer exists.".to_string(),
        _ => format!("Can't open this folder: {e}"),
    })?;
    Ok(dir
        .flatten()
        .filter_map(|e| entry(&e, e.file_name().to_string_lossy().into_owned(), &mut kinds))
        .filter(|e| hidden || !e.hidden)
        .collect())
}

fn loaded(l: Loaded) {
    // Redrawing the list under someone who is typing a new name would throw their text away.
    let stale = with(|f| l.id != f.newest.load(Relaxed) || l.path != *f.path.borrow()) || renaming();
    if stale {
        return;
    }
    let mut keep = selected_names();
    let keep_was_empty = keep.is_empty();
    let mut rename = false;
    with(|f| {
        f.busy.set(false);
        let next = f.select_next.take();
        rename = f.rename_next.take();
        if !next.is_empty() {
            keep = next;
        }
        let mut items = match l.result {
            Ok(v) => v,
            Err(e) => {
                *f.note.borrow_mut() = e;
                Vec::new()
            }
        };
        for e in items.iter_mut().filter(|e| e.is_dir && e.size == 0) {
            e.size = f.sizes.borrow().get(&e.path).map_or(0, |s| s.0);
        }
        let (k, d) = f.sort.get();
        sort_entries(&mut items, k, d);
        *f.items.borrow_mut() = items;
    });
    apply_filter();
    select_names(&keep, rename || keep_was_empty);
    if rename {
        rename_selected();
    }
    add_up_folders();
}

/// Runs something on the window's own thread.
fn later(h: isize, job: impl FnOnce() + 'static) {
    post::<Box<dyn FnOnce()>>(h, RUN, Box::new(job));
}

/// Fills in the sizes of the folders in the list, one after the other.
fn add_up_folders() {
    if !settings::get().folder_sizes || at_drives() || in_zip() {
        return;
    }
    with(|f| {
        let sizes = f.sizes.borrow();
        let old = |p: &PathBuf| sizes.get(p).is_none_or(|s| s.1.elapsed() > Duration::from_secs(60));
        let todo: Vec<PathBuf> = f.items.borrow().iter().filter(|e| e.is_dir && old(&e.path)).map(|e| e.path.clone()).collect();
        let (newest, id, h) = (f.newest.clone(), f.newest.load(Relaxed), raw(f.hwnd));
        std::thread::spawn(move || {
            let go_on = || newest.load(Relaxed) == id;
            for p in todo {
                let size = find::folder_size(&p, &go_on);
                if !go_on() {
                    return;
                }
                later(h, move || size_known(p, size));
            }
            later(h, || {
                if with(|f| f.sort.get().0 == SortKey::Size) && !renaming() {
                    sort_again();
                }
            });
        });
    });
}

fn size_known(p: PathBuf, size: u64) {
    with(|f| {
        if let Some(e) = f.items.borrow_mut().iter_mut().find(|e| e.path == p) {
            e.size = size;
        }
        f.sizes.borrow_mut().insert(p, (size, Instant::now()));
        redraw(f.list);
        redraw_status(f);
    });
}

fn apply_filter() {
    with(|f| {
        let q = if f.searching.get() { String::new() } else { fold(window_text(f.filter).trim()) };
        let view: Vec<usize> = f
            .items
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, e)| q.is_empty() || fold(&e.name).contains(&q))
            .map(|(i, _)| i)
            .collect();
        let n = view.len();
        *f.view.borrow_mut() = view;
        send(f.list, LVM_SETITEMCOUNT, n, LVSICF_NOSCROLL as isize);
        unsafe { _ = InvalidateRect(Some(f.list), None, false) };
        redraw(f.hwnd);
    });
}

fn resort(key: SortKey) {
    with(|f| {
        let (k, d) = f.sort.get();
        f.sort.set((key, k == key && !d));
    });
    sort_again();
}
fn sort_again() {
    let keep = selected_names();
    with(|f| {
        let (key, descending) = f.sort.get();
        sort_entries(&mut f.items.borrow_mut(), key, descending);
        redraw(HWND(send(f.list, LVM_GETHEADER, 0, 0) as *mut _));
    });
    apply_filter();
    select_names(&keep, false);
}

/// Looks for the filter text in every folder below this one.
fn search_below() {
    let look = with(|f| f.look.get());
    if in_zip() {
        return say("Searching works in normal folders. Extract the ZIP file first.");
    }
    if look != Look::Names {
        return search_slowly(look);
    }
    with(|f| {
        let q = fold(window_text(f.filter).trim());
        if q.is_empty() {
            return;
        }
        f.items.borrow_mut().clear();
        f.view.borrow_mut().clear();
        f.note.borrow_mut().clear();
        f.searching.set(true);
        f.busy.set(true);
        send(f.list, LVM_SETITEMCOUNT, 0, 0);
        let id = f.newest.fetch_add(1, Relaxed) + 1;
        let (path, hidden, newest, h) = (f.path.borrow().clone(), f.show_hidden.get(), f.newest.clone(), raw(f.hwnd));
        std::thread::spawn(move || {
            let _com = Com::new();
            let words: Vec<&str> = q.split_whitespace().collect();
            let mut stack = if path.as_os_str().is_empty() {
                drives().into_iter().filter(|d| d.1 == 3).map(|d| d.0).collect()
            } else {
                vec![path.clone()]
            };
            let (mut kinds, mut items, mut total, mut last) = (HashMap::new(), Vec::new(), 0, Instant::now());
            'walk: while let Some(dir) = stack.pop() {
                for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                    if newest.load(Relaxed) != id {
                        return;
                    }
                    let Ok(t) = e.file_type() else { continue };
                    let p = e.path();
                    // file_type() reports links as links, so this never follows one.
                    if t.is_dir() {
                        stack.push(p.clone());
                    }
                    if score(&words, &fold(&e.file_name().to_string_lossy())).is_some() {
                        let shown = p.strip_prefix(&path).unwrap_or(&p).display().to_string();
                        if let Some(e) = entry(&e, shown, &mut kinds).filter(|e| hidden || !e.hidden) {
                            items.push(e);
                            total += 1;
                        }
                    }
                    if total >= SEARCH_LIMIT {
                        break 'walk;
                    }
                }
                if last.elapsed() > Duration::from_millis(250) && !items.is_empty() {
                    post(h, FOUND, Found { id, items: std::mem::take(&mut items), done: false, note: String::new() });
                    last = Instant::now();
                }
            }
            post(h, FOUND, Found { id, items, done: true, note: String::new() });
        });
        redraw(f.hwnd);
    });
}

fn search(look: Look) {
    with(|f| f.look.set(look));
    search_below();
}

/// Looks inside files, or for files that are the same.
fn search_slowly(look: Look) {
    let text = with(|f| window_text(f.filter)).trim().to_string();
    if at_drives() || (look == Look::Contents && text.is_empty()) {
        return say("Open a folder first, then search in it.");
    }
    with(|f| {
        if look == Look::Duplicates {
            set_text(f.filter, "");
        }
        f.items.borrow_mut().clear();
        f.view.borrow_mut().clear();
        f.note.borrow_mut().clear();
        f.searching.set(true);
        f.busy.set(true);
        send(f.list, LVM_SETITEMCOUNT, 0, 0);
        let id = f.newest.fetch_add(1, Relaxed) + 1;
        let (path, hidden, newest, h) = (f.path.borrow().clone(), f.show_hidden.get(), f.newest.clone(), raw(f.hwnd));
        std::thread::spawn(move || {
            let _com = Com::new();
            let go_on = || newest.load(Relaxed) == id;
            let send = |items, done, note| post(h, FOUND, Found { id, items, done, note });
            let shown = |p: &Path| p.strip_prefix(&path).unwrap_or(p).display().to_string();
            if look == Look::Contents {
                let hits = std::sync::atomic::AtomicUsize::new(0);
                find::contents(vec![path.clone()], hidden, &text, &|| go_on() && hits.load(Relaxed) < SEARCH_LIMIT, &|e, line| {
                    // The line that was found takes the place of the file's type.
                    if let Some(mut e) = entry(&e, shown(&e.path()), &mut HashMap::from([(extension(&e.path()), String::new())])) {
                        e.kind = line;
                        hits.fetch_add(1, Relaxed);
                        send(vec![e], false, String::new());
                    }
                });
                return send(Vec::new(), true, String::new());
            }
            let mut last = Instant::now();
            let sets = find::duplicates(&path, hidden, &go_on, &mut |note| {
                if last.elapsed() > Duration::from_millis(250) {
                    last = Instant::now();
                    send(Vec::new(), false, note);
                }
            });
            use std::os::windows::fs::MetadataExt;
            let (mut items, mut waste) = (Vec::new(), 0);
            for (n, set) in sets.iter().enumerate() {
                for (i, p) in set.iter().enumerate() {
                    let Ok(m) = std::fs::metadata(long(p)) else { continue };
                    waste += if i > 0 { m.len() } else { 0 };
                    items.push(Entry {
                        name: shown(p), path: p.clone(), is_dir: false, hidden: false, size: m.len(), modified: m.last_write_time(),
                        kind: format!("Set {}, {}", n + 1, if i == 0 { "oldest".into() } else { format!("copy {i}") }),
                        copy: Some((n as u32, i > 0)),
                    });
                }
            }
            let note = if items.is_empty() {
                "No two files here are the same".into()
            } else {
                format!("{} sets, extra copies take {}. Right-click to select them", sets.len(), human_size(waste))
            };
            send(items, true, note);
        });
        redraw(f.hwnd);
    });
}

/// After deleting some results: drops what is gone, and sets of duplicates with one file left.
fn trim_results() {
    with(|f| {
        let mut items = f.items.borrow_mut();
        items.retain(|e| undo::exists(&long(&e.path)));
        let mut left: HashMap<u32, usize> = HashMap::new();
        for c in items.iter().filter_map(|e| e.copy) {
            *left.entry(c.0).or_default() += 1;
        }
        items.retain(|e| e.copy.is_none_or(|c| left[&c.0] > 1));
        // The oldest one may be the one that went, so another has to stay.
        let mut kept = std::collections::HashSet::new();
        for c in items.iter_mut().filter_map(|e| e.copy.as_mut()) {
            c.1 = !kept.insert(c.0);
        }
        f.note.borrow_mut().clear();
    });
    apply_filter();
    with(|f| set_state(f.list, usize::MAX, LIST_VIEW_ITEM_STATE_FLAGS(0)));
}

fn select_copies() {
    let rows: Vec<usize> = with(|f| {
        let items = f.items.borrow();
        f.view.borrow().iter().enumerate().filter(|(_, i)| items[**i].copy.is_some_and(|c| c.1)).map(|r| r.0).collect()
    });
    let list = hwnd(with(|f| raw(f.list)));
    set_state(list, usize::MAX, LIST_VIEW_ITEM_STATE_FLAGS(0));
    for r in rows {
        set_state(list, r, LVIS_SELECTED);
    }
}

// ---- ZIP files ----

/// Work on files in the background, counted so that closing the window waits for it.
fn work(h: isize, job: impl FnOnce() + Send + 'static) {
    with(|f| f.ops.set(f.ops.get() + 1));
    std::thread::spawn(move || {
        let _com = Com::new();
        job();
        unsafe { _ = PostMessageW(Some(hwnd(h)), OP_DONE, WPARAM(0), LPARAM(0)) };
    });
}
fn trouble(h: isize, what: &str, mut v: Vec<String>) {
    if !v.is_empty() {
        let more = if v.len() > 8 { format!("\n\u{2026} and {} more", v.len() - 8) } else { String::new() };
        v.truncate(8);
        message(Some(hwnd(h)), &format!("{what}\n\n{}{more}", v.join("\n")), MB_ICONWARNING);
    }
}

/// Unpacks whole archives, each into a new folder or straight into `to`.
fn extract_all(archives: Vec<PathBuf>, own_folder: bool) {
    let h = with(|f| raw(f.hwnd));
    say("Extracting\u{2026}");
    work(h, move || {
        let (mut bad, mut made) = (Vec::new(), Vec::new());
        for zip in archives {
            let Some(dir) = zip.parent() else { continue };
            let stem = zip.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let to = if own_folder { dir.join(unique_name(&stem, |n| undo::exists(&dir.join(n)))) } else { dir.to_path_buf() };
            match zips::extract(&zip, &[], &to) {
                Ok(u) => {
                    bad.extend(u.trouble);
                    made.extend(if own_folder { vec![to] } else { u.made });
                }
                Err(e) => bad.push(format!("{}: {e}", file_name(&zip))),
            }
        }
        extracted(h, made, bad);
    });
}

/// Unpacks the chosen files from the archive we are in, next to that archive.
fn extract_chosen(paths: Vec<PathBuf>) {
    let Some((zip, _)) = zips::split(&current()) else { return };
    let picks: Vec<String> = paths.iter().filter_map(|p| Some(zips::split(p)?.1)).collect();
    let h = with(|f| raw(f.hwnd));
    say("Extracting\u{2026}");
    work(h, move || match zips::extract(&zip, &picks, zip.parent().unwrap_or(&zip)) {
        Ok(u) => extracted(h, u.made, u.trouble),
        Err(e) => trouble(h, "Nothing was extracted.", vec![e]),
    });
}
fn extracted(h: isize, made: Vec<PathBuf>, bad: Vec<String>) {
    let names: Vec<String> = made.iter().map(|p| file_name(p)).collect();
    let note = format!("Extracted {}", if names.len() == 1 { names[0].clone() } else { format!("{} items", names.len()) });
    undo::remember("Extracted", made.into_iter().map(Step::Created).collect());
    later(h, move || {
        if !in_zip() {
            with(|f| *f.select_next.borrow_mut() = names);
        }
        say(note);
    });
    trouble(h, "Not everything could be extracted.", bad);
}

fn compress(paths: Vec<PathBuf>) {
    let dir = current();
    let base = if paths.len() == 1 { paths[0].file_stem() } else { dir.file_name() };
    let base = base.map_or("Files".into(), |n| n.to_string_lossy().into_owned());
    let base = if paths.len() == 1 && paths[0].is_dir() { file_name(&paths[0]) } else { base };
    let name = format!("{}.zip", unique_name(&base, |n| undo::exists(&dir.join(format!("{n}.zip")))));
    let h = with(|f| raw(f.hwnd));
    say(format!("Making {name}\u{2026}"));
    work(h, move || {
        let zip = dir.join(&name);
        match zips::create(&paths, &zip) {
            Ok(()) => {
                undo::remember("Compressed", vec![Step::Created(zip)]);
                later(h, move || {
                    with(|f| *f.select_next.borrow_mut() = vec![name]);
                    say("");
                });
            }
            Err(e) => trouble(h, "The ZIP file could not be made.", vec![e]),
        }
    });
}

/// Unpacks things from the archive we are in to a passing folder, then does something with them.
fn take_out(paths: Vec<PathBuf>, then: impl FnOnce(Vec<PathBuf>) + Send + 'static) {
    let Some((zip, _)) = zips::split(&current()) else { return };
    let picks: Vec<String> = paths.iter().filter_map(|p| Some(zips::split(p)?.1)).collect();
    if picks.is_empty() {
        return;
    }
    let h = with(|f| raw(f.hwnd));
    say("Extracting\u{2026}");
    work(h, move || match zips::extract(&zip, &picks, &zips::passing_folder()) {
        Ok(u) => {
            let ok = u.trouble.is_empty();
            trouble(h, "Not everything could be extracted.", u.trouble);
            if ok {
                later(h, move || {
                    say("");
                    then(u.made);
                });
            }
        }
        Err(e) => trouble(h, "The files could not be taken out.", vec![e]),
    });
}

fn found(r: Found) {
    let fresh = with(|f| {
        if r.id != f.newest.load(Relaxed) {
            return false;
        }
        f.items.borrow_mut().extend(r.items);
        if !r.note.is_empty() || r.done {
            *f.note.borrow_mut() = r.note;
        }
        if r.done {
            f.busy.set(false);
            if f.items.borrow().len() >= SEARCH_LIMIT {
                *f.note.borrow_mut() = format!("Showing the first {SEARCH_LIMIT}");
            }
        }
        true
    });
    if fresh {
        apply_filter();
    }
}

// ---- Tabs ----

fn save_tab() {
    let selected = selected_names();
    with(|f| {
        if let Some(t) = f.tabs.borrow_mut().get_mut(f.tab.get()) {
            *t = Tab {
                path: f.path.borrow().clone(), back: f.back.borrow().clone(), forward: f.forward.borrow().clone(),
                sort: f.sort.get(), selected,
            };
        }
    });
}

fn load_tab(i: usize) {
    let to = with(|f| {
        let t = f.tabs.borrow().get(i).cloned()?;
        f.tab.set(i);
        *f.back.borrow_mut() = t.back;
        *f.forward.borrow_mut() = t.forward;
        *f.select_next.borrow_mut() = t.selected;
        f.sort.set(t.sort);
        Some(t.path)
    });
    if let Some(to) = to {
        show(to);
        with(|f| unsafe { _ = SetFocus(Some(f.list)) });
    }
}

fn switch_tab(i: usize) {
    if with(|f| i != f.tab.get() && i < f.tabs.borrow().len()) {
        save_tab();
        load_tab(i);
    }
}

fn new_tab(path: PathBuf, in_front: bool) {
    let at = with(|f| {
        let at = f.tab.get() + 1;
        let t = Tab { path, back: Vec::new(), forward: Vec::new(), sort: f.sort.get(), selected: Vec::new() };
        f.tabs.borrow_mut().insert(at, t);
        redraw(f.hwnd);
        at
    });
    if in_front {
        switch_tab(at);
    }
}

fn close_tab(i: usize) {
    let (n, now) = with(|f| (f.tabs.borrow().len(), f.tab.get()));
    if n < 2 {
        return with(|f| unsafe { _ = PostMessageW(Some(f.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) });
    }
    with(|f| {
        f.tabs.borrow_mut().remove(i);
        redraw(f.hwnd);
    });
    if i == now {
        load_tab(i.min(n - 2));
    } else if i < now {
        with(|f| f.tab.set(now - 1));
    }
}

fn tab_name(p: &Path) -> String {
    let name = file_name(p);
    if !name.is_empty() { name } else if p.as_os_str().is_empty() { "This PC".into() } else { p.display().to_string() }
}

// ---- Looks ----

fn colors() {
    let light = theme().light;
    with(|f| unsafe {
        dark_frame(f.hwnd);
        let header = HWND(send(f.list, LVM_GETHEADER, 0, 0) as *mut _);
        _ = SetWindowTheme(f.list, if light { w!("Explorer") } else { w!("DarkMode_Explorer") }, None);
        _ = SetWindowTheme(header, if light { w!("ItemsView") } else { w!("DarkMode_ItemsView") }, None);
        for m in [LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR] {
            send(f.list, m, 0, bg().0 as isize);
        }
        send(f.list, LVM_SETTEXTCOLOR, 0, ink().0 as isize);
        for h in [f.hwnd, f.list, header, f.address, f.filter] {
            redraw(h);
        }
    });
}

fn thumbs_on() -> bool {
    settings::get().thumbnails
}

/// Switches between the list with columns and large pictures.
fn set_view(f: &Files) {
    let on = thumbs_on();
    if on {
        let s = |v| scale(f.hwnd, v);
        unsafe {
            let new = ImageList_Create(s(THUMB_SIZE), s(THUMB_SIZE), ILC_COLOR32, 64, 64);
            let old = f.thumb_images.replace(new);
            send(f.list, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, new.0);
            if !old.is_invalid() {
                _ = ImageList_Destroy(Some(old));
            }
        }
        f.thumbs.borrow_mut().clear();
        add_picture(f, HBITMAP::default()); // the empty one, shown while waiting
        send(f.list, LVM_SETICONSPACING, 0, (s(THUMB_SIZE + 32) | s(THUMB_SIZE + 48) << 16) as isize);
    }
    send(f.list, LVM_SETVIEW, if on { LV_VIEW_ICON } else { LV_VIEW_DETAILS } as usize, 0);
    redraw(f.list);
    redraw(f.hwnd);
}

fn settings_changed() {
    let before = (thumbs_on(), settings::get().preview_pane, settings::get().folder_sizes);
    settings::load();
    apply_look(before);
}
fn apply_look((thumbs, pane, sizes): (bool, bool, bool)) {
    let now = settings::get();
    if sizes != now.folder_sizes {
        with(|f| f.sizes.borrow_mut().clear());
        if !with(|f| f.searching.get()) {
            reload();
        }
    }
    colors();
    if thumbs != now.thumbnails || now.thumbnails {
        with(|f| _ = f.thumb_id.fetch_add(1, Relaxed));
        with(set_view);
    }
    if thumbs != now.thumbnails || pane != now.preview_pane {
        layout(); // columns only take a width while they show
    }
    if pane != now.preview_pane {
        ask_preview();
    }
}
fn toggle(change: impl FnOnce(&mut settings::Settings)) {
    let before = (thumbs_on(), settings::get().preview_pane, settings::get().folder_sizes);
    settings::change(change);
    apply_look(before);
}

// ---- Small pictures ----

fn forget_thumbs() {
    with(|f| {
        f.thumb_id.fetch_add(1, Relaxed);
        f.thumbs.borrow_mut().clear();
        unsafe { _ = ImageList_SetImageCount(f.thumb_images.get(), 1) };
    });
}

/// Makes the pictures one by one, the last one asked for first: that is what is on screen now.
fn thumb_thread(h: isize, questions: mpsc::Receiver<Thumb>, newest: Arc<AtomicU64>) {
    std::thread::spawn(move || {
        let _com = Com::new();
        let mut waiting: Vec<Thumb> = Vec::new();
        loop {
            if waiting.is_empty() {
                match questions.recv() {
                    Ok(t) => waiting.push(t),
                    Err(_) => return,
                }
            }
            waiting.extend(questions.try_iter());
            let now = newest.load(Relaxed);
            waiting.retain(|t| t.id == now);
            let Some(mut t) = waiting.pop() else { continue };
            t.picture = picture_of(&t.path, t.size).map_or(0, |b| b.0 as isize);
            let p = Box::into_raw(Box::new(t));
            unsafe {
                if PostMessageW(Some(hwnd(h)), THUMB, WPARAM(0), LPARAM(p as isize)).is_err() {
                    drop_box(p);
                    return;
                }
            }
        }
    });
}
fn drop_box<T>(p: *mut T) {
    unsafe { std::mem::drop(Box::from_raw(p)) };
}

/// Files that live only in the cloud keep their plain icon; a picture would download them.
fn in_cloud(p: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & OFFLINE != 0)
}
fn picture_of(p: &Path, size: i32) -> Option<HBITMAP> {
    if in_cloud(p) { item_bitmap(&p.to_string_lossy(), size.min(64)) } else { thumbnail(p, size) }
}

/// Puts a picture on a tile of the window's colour and adds it to the list. Returns its place.
fn add_picture(f: &Files, b: HBITMAP) -> i32 {
    let s = scale(f.hwnd, THUMB_SIZE);
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let tile = CreateCompatibleBitmap(screen, s, s);
        ReleaseDC(None, screen);
        let old = SelectObject(dc, tile.into());
        fill(dc, &rect(0, 0, s, s), bg());
        if !b.is_invalid() {
            draw_fit(dc, b, &rect(0, 0, s, s));
        }
        SelectObject(dc, old);
        _ = DeleteDC(dc);
        let i = ImageList_Add(f.thumb_images.get(), tile, None);
        _ = DeleteObject(tile.into());
        i
    }
}

fn thumb_ready(t: Thumb) {
    let b = HBITMAP(t.picture as *mut _);
    with(|f| {
        if t.id == f.thumb_id.load(Relaxed) && !b.is_invalid() {
            let i = add_picture(f, b);
            f.thumbs.borrow_mut().insert((t.path.clone(), t.modified), i.max(0));
            let row = {
                let items = f.items.borrow();
                f.view.borrow().iter().position(|&i| items.get(i).is_some_and(|e| e.path == t.path))
            };
            if let Some(r) = row {
                send(f.list, LVM_REDRAWITEMS, r, r as isize);
            }
        }
    });
    unsafe { _ = DeleteObject(b.into()) };
}

fn thumb_index(f: &Files, e: &Entry) -> i32 {
    let key = (e.path.clone(), e.modified);
    if let Some(i) = f.thumbs.borrow().get(&key) {
        return *i;
    }
    let ask = Thumb { id: f.thumb_id.load(Relaxed), path: key.0.clone(), modified: key.1, size: scale(f.hwnd, THUMB_SIZE), picture: 0 };
    _ = f.thumb_ask.send(ask);
    f.thumbs.borrow_mut().insert(key, 0);
    0
}

// ---- Preview ----

/// Waits a moment, so holding an arrow key down doesn't load every file on the way.
fn ask_preview() {
    if settings::get().preview_pane {
        with(|f| unsafe { _ = SetTimer(Some(f.hwnd), PREVIEW_TIMER, 150, None) });
    }
}

fn load_preview() {
    let sel = selected();
    let entry = if sel.len() == 1 { sel.into_iter().next() } else { None };
    with(|f| {
        if f.preview.borrow().entry == entry {
            return;
        }
        let id = f.preview_id.fetch_add(1, Relaxed) + 1;
        *f.preview.borrow_mut() = Preview { id, entry: entry.clone(), picture: 0, text: String::new() };
        redraw(f.hwnd);
        let Some(e) = entry else { return };
        let (h, newest, size) = (raw(f.hwnd), f.preview_id.clone(), scale(f.hwnd, PANE - 40));
        std::thread::spawn(move || {
            let _com = Com::new();
            let text = if e.is_dir || in_cloud(&e.path) {
                None
            } else if zips::split(&e.path).is_some_and(|z| !z.1.is_empty()) {
                zips::start_of(&e.path, MOST_TEXT).and_then(|b| text_of(&b))
            } else {
                start_of_text(&e.path)
            };
            if newest.load(Relaxed) != id {
                return;
            }
            let picture = if text.is_none() { picture_of(&e.path, size).map_or(0, |b| b.0 as isize) } else { 0 };
            let p = Box::into_raw(Box::new(Preview { id, entry: Some(e), picture, text: text.unwrap_or_default() }));
            unsafe {
                if PostMessageW(Some(hwnd(h)), PREVIEW, WPARAM(0), LPARAM(p as isize)).is_err() {
                    drop_box(p);
                }
            }
        });
    });
}

/// The beginning of a text file, or None when it is something else.
fn start_of_text(p: &Path) -> Option<String> {
    use std::io::Read;
    let mut b = Vec::new();
    std::fs::File::open(p).ok()?.take(MOST_TEXT).read_to_end(&mut b).ok()?;
    text_of(&b)
}

fn draw_preview(f: &Files, dc: HDC, r: RECT) {
    let s = |v| scale(f.hwnd, v);
    fill(dc, &r, bg());
    fill(dc, &RECT { right: r.left + 1, ..r }, line());
    let p = f.preview.borrow();
    let inner = RECT { left: r.left + s(18), right: r.right - s(18), top: r.top + s(16), bottom: r.bottom - s(8) };
    let Some(e) = &p.entry else {
        text(dc, f.font.get(), "Select one file to see it here", RECT { bottom: inner.top + s(40), ..inner }, muted(), DT_CENTER);
        return;
    };
    let facts = [e.kind.clone(), if e.is_dir { String::new() } else { human_size(e.size) }, date_text(e.modified)];
    let mut y = inner.top;
    let mut line_of = |t: &str, font, c, cy: i32| {
        text(dc, font, t, rect(inner.left, y, inner.right - inner.left, s(cy)), c, DT_LEFT);
        y += s(cy);
    };
    line_of(&file_name(&e.path), f.font.get(), ink(), 22);
    for t in facts.iter().filter(|t| !t.is_empty()) {
        line_of(t, f.small.get(), muted(), 18);
    }
    let rest = RECT { top: y + s(12), ..inner };
    if !p.text.is_empty() {
        paragraph(dc, f.small.get(), &p.text, rest, ink());
    } else if p.picture != 0 {
        let side = (rest.right - rest.left).min(rest.bottom - rest.top).max(1);
        draw_fit(dc, HBITMAP(p.picture as *mut _), &rect(rest.left, rest.top, rest.right - rest.left, side));
    }
}

// ---- Dropped files ----

fn drop_folder(at: POINT) -> Option<PathBuf> {
    drop_place(at).filter(|p| zips::split(p).is_none())
}
fn drop_place(at: POINT) -> Option<PathBuf> {
    with(|f| unsafe {
        let mut p = at;
        _ = ScreenToClient(f.hwnd, &mut p);
        match spots(f).into_iter().find(|(_, r)| inside(r, p.x, p.y)).map(|s| s.0) {
            Some(Spot::Place(i)) => return f.places.borrow().get(i).map(|p| p.path.clone()).filter(|p| !p.as_os_str().is_empty()),
            Some(Spot::Tab(i)) if i != f.tab.get() => return f.tabs.borrow().get(i).map(|t| t.path.clone()),
            _ => {}
        }
        let mut hit = LVHITTESTINFO { pt: at, ..Default::default() };
        _ = ScreenToClient(f.list, &mut hit.pt);
        let row = if inside(&client(f.list), hit.pt.x, hit.pt.y) {
            send(f.list, LVM_HITTEST, 0, &mut hit as *mut _ as isize)
        } else {
            -1
        };
        let items = f.items.borrow();
        let over = usize::try_from(row).ok().and_then(|r| items.get(*f.view.borrow().get(r)?)).filter(|e| e.is_dir).map(|e| e.path.clone());
        over.or_else(|| (!f.searching.get()).then(|| f.path.borrow().clone())).filter(|p| !p.as_os_str().is_empty())
    })
}

fn show_drop(plan: Option<(Op, &Path)>) {
    let to = plan.map(|p| p.1.to_path_buf());
    if with(|f| Some(*f.drop_to.borrow() == to)) == Some(true) {
        return;
    }
    with(|f| {
        *f.drop_to.borrow_mut() = to;
        redraw(f.list);
        redraw(f.hwnd);
    });
}

fn start_drop(op: Op, files: Vec<PathBuf>, to: PathBuf, now: bool) {
    let h = with(|f| {
        f.ops.set(f.ops.get() + 1);
        if to == *f.path.borrow() {
            *f.select_next.borrow_mut() = files.iter().map(|p| file_name(p)).collect();
        }
        raw(f.hwnd)
    });
    if now {
        run_op_now(h, op, files, Some(to));
    } else {
        run_op(h, op, files, Some(to));
    }
}

// ---- Selection ----

fn selected() -> Vec<Entry> {
    with(|f| {
        let (items, view) = (f.items.borrow(), f.view.borrow());
        let mut out = Vec::new();
        let mut i = -1isize;
        loop {
            i = send(f.list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
            if i < 0 {
                return out;
            }
            if let Some(e) = view.get(i as usize).and_then(|&i| items.get(i)) {
                out.push(e.clone());
            }
        }
    })
}
fn selected_names() -> Vec<String> {
    selected().into_iter().map(|e| e.name).collect()
}

fn set_state(list: HWND, i: usize, state: LIST_VIEW_ITEM_STATE_FLAGS) {
    let it = LVITEMW { state, stateMask: SELECT_FOCUS, ..Default::default() };
    send(list, LVM_SETITEMSTATE, i, &it as *const _ as isize);
}

fn select_names(names: &[String], scroll: bool) {
    let names: std::collections::HashSet<&String> = names.iter().collect();
    let (list, rows) = with(|f| {
        let items = f.items.borrow();
        let rows: Vec<usize> =
            f.view.borrow().iter().enumerate().filter(|(_, &i)| names.contains(&items[i].name)).map(|(r, _)| r).collect();
        (raw(f.list), rows)
    });
    let list = hwnd(list);
    set_state(list, usize::MAX, LIST_VIEW_ITEM_STATE_FLAGS(0));
    for (n, r) in rows.iter().enumerate() {
        set_state(list, *r, if n == 0 { SELECT_FOCUS } else { LVIS_SELECTED });
    }
    if let (Some(r), true) = (rows.first(), scroll) {
        send(list, LVM_ENSUREVISIBLE, *r, 0);
    }
}

fn renaming() -> bool {
    with(|f| send(f.list, LVM_GETEDITCONTROL, 0, 0) != 0)
}
fn rename_selected() {
    if fixed() {
        return;
    }
    let sel = selected();
    if sel.len() > 1 {
        let h = hwnd(with(|f| raw(f.hwnd)));
        return rename_ui::show(h, sel.into_iter().map(|e| (e.path, e.is_dir)).collect(), |names| {
            with(|f| *f.select_next.borrow_mut() = names);
            refresh();
        });
    }
    let list = with(|f| raw(f.list));
    let i = send(hwnd(list), LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
    if i >= 0 && !at_drives() {
        unsafe { _ = SetFocus(Some(hwnd(list))) };
        send(hwnd(list), LVM_EDITLABELW, i as usize, 0);
    }
}

// ---- Commands ----

fn open_entry(e: &Entry) {
    let packed = zips::split(&e.path).is_some_and(|z| !z.1.is_empty());
    if e.is_dir || (!packed && zips::is_zip(&e.path)) {
        go(e.path.clone());
    } else if packed {
        take_out(vec![e.path.clone()], |v| match v.first() {
            Some(p) if zips::is_zip(p) => go(p.clone()),
            Some(p) => open(p, "", p.parent()),
            None => {}
        });
    } else {
        open(&e.path, "", e.path.parent());
    }
}

fn open_address() {
    let typed = with(|f| window_text(f.address));
    let typed = typed.trim().trim_matches('"');
    if typed.is_empty() || typed.eq_ignore_ascii_case("this pc") {
        return go(PathBuf::new());
    }
    let mut p = PathBuf::from(expand_variables(typed));
    if typed.len() == 2 && typed.ends_with(':') {
        p = PathBuf::from(format!("{typed}\\")); // "D:" alone would mean something else
    }
    if !p.is_absolute() {
        p = current().join(p);
    }
    if p.is_dir() || zips::split(&p).is_some() {
        go(p);
        with(|f| unsafe { _ = SetFocus(Some(f.list)) });
    } else if p.is_file() {
        open(&p, "", p.parent());
    } else {
        say(format!("Can't find {typed}"));
    }
}

fn start_op(op: Op, from: Vec<PathBuf>, to: Option<PathBuf>) {
    if from.is_empty() {
        return;
    }
    with(|f| {
        f.ops.set(f.ops.get() + 1);
        run_op(raw(f.hwnd), op, from, to);
    });
}

fn copy(cut: bool) {
    if at_drives() {
        return;
    }
    let v: Vec<PathBuf> = selected().into_iter().map(|e| e.path).collect();
    if v.is_empty() {
        return;
    }
    if in_zip() {
        return take_out(v, |v| to_clipboard(&v, false));
    }
    to_clipboard(&v, cut);
}
fn to_clipboard(v: &[PathBuf], cut: bool) {
    let ok = with(|f| Some(clipboard_set(f.hwnd, v, cut))) == Some(true);
    say(if !ok {
        "The clipboard is in use by another program. Try again.".to_string()
    } else {
        format!("{} {} ready to paste", v.len(), if v.len() == 1 { "item" } else { "items" })
    });
}

fn paste() {
    if fixed() {
        return;
    }
    let to = current();
    let Some((v, cut)) = with(|f| clipboard_get(f.hwnd)) else { return };
    let same = v.iter().all(|p| p.parent() == Some(&to));
    // One operation can't mix files from here with files from elsewhere.
    if !same && v.iter().any(|p| p.parent() == Some(&to)) {
        return say("Some of these files are already in this folder.");
    }
    if cut {
        if same {
            return;
        }
        with(|f| clipboard_clear(f.hwnd));
    }
    if !same {
        with(|f| *f.select_next.borrow_mut() = v.iter().map(|p| file_name(p)).collect());
    }
    start_op(if cut { Op::Move } else if same { Op::Duplicate } else { Op::Copy }, v, Some(to));
}

fn delete(forever: bool) {
    if fixed() {
        return;
    }
    let v = selected().into_iter().map(|e| e.path).collect();
    start_op(if forever { Op::DeleteForever } else { Op::Recycle }, v, None);
}

fn new_folder() {
    if fixed() || with(|f| f.searching.get()) {
        return;
    }
    let dir = current();
    let name = unique_name("New folder", |n| dir.join(n).exists());
    match std::fs::create_dir(dir.join(&name)) {
        Ok(()) => {
            undo::remember("Created", vec![Step::Created(dir.join(&name))]);
            with(|f| {
                *f.select_next.borrow_mut() = vec![name];
                f.rename_next.set(true);
                set_text(f.filter, "");
            });
            reload();
        }
        Err(e) => say(format!("Can't create a folder here: {e}")),
    }
}

fn finish_rename(row: usize, new: String) {
    let e = with(|f| f.view.borrow().get(row).and_then(|&i| f.items.borrow().get(i).cloned()));
    let Some(e) = e else { return };
    let new = new.trim_start().to_string();
    if new == file_name(&e.path) {
        return;
    }
    if let Some(problem) = name_problem(&new) {
        return say(problem);
    }
    let to = e.path.with_file_name(&new);
    // MoveFile, unlike Rust's rename, never replaces an existing file.
    match unsafe { MoveFileW(w(long(&e.path)).p(), w(long(&to)).p()) } {
        Ok(()) => {
            undo::remember("Renamed", vec![Step::Moved(e.path, to)]);
            with(|f| *f.select_next.borrow_mut() = vec![new])
        }
        Err(x) if x.code() == ERROR_ALREADY_EXISTS.to_hresult() => say(format!("\u{201c}{new}\u{201d} already exists here.")),
        Err(x) => say(format!("Can't rename: {}", x.message())),
    }
}

fn undo_last() {
    let h = hwnd(with(|f| raw(f.hwnd)));
    match undo::undo(h) {
        Some(what) => {
            with(|f| f.ops.set(f.ops.get() + 1));
            say(format!("Undoing: {what}"));
        }
        None => say("Nothing to undo"),
    }
}

/// Reads the folder, or runs the search, again.
fn refresh() {
    if with(|f| f.searching.get()) {
        search_below();
    } else {
        reload();
    }
}

fn toggle_hidden() {
    let on = with(|f| {
        f.show_hidden.set(!f.show_hidden.get());
        f.show_hidden.get()
    });
    reload();
    say(if on { "Showing hidden files" } else { "" });
}

fn focus_box(address: bool) {
    with(|f| unsafe {
        let h = if address { f.address } else { f.filter };
        _ = SetFocus(Some(h));
        send(h, EM_SETSEL, 0, -1);
    });
}

fn properties() {
    let mut v: Vec<PathBuf> = selected().into_iter().map(|e| e.path).collect();
    if let Some((zip, _)) = zips::split(&current()) {
        v = vec![zip]; // Windows knows nothing about what is inside
    }
    if v.is_empty() && !at_drives() {
        v.push(current());
    }
    with(|f| show_properties(f.hwnd, &v));
}

fn key(k: VIRTUAL_KEY) -> bool {
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
    // AltGr types characters on Turkish keyboards and must not trigger shortcuts.
    if renaming() || (ctrl && alt) {
        return false;
    }
    let focus = unsafe { GetFocus() };
    let (in_address, in_filter) = with(|f| (focus == f.address, focus == f.filter));
    let in_list = !in_address && !in_filter;
    match k {
        VK_LEFT if alt => step(true),
        VK_RIGHT if alt => step(false),
        VK_UP if alt => up(),
        VK_D if alt => focus_box(true),
        VK_RETURN if alt => properties(),
        VK_P if alt => toggle(|s| s.preview_pane = !s.preview_pane),
        _ if alt => return false,
        VK_L if ctrl => focus_box(true),
        VK_F if ctrl => focus_box(false),
        VK_H if ctrl => toggle_hidden(),
        VK_N if ctrl && shift => new_folder(),
        VK_N if ctrl => open_file_manager(Some(&current())),
        VK_T if ctrl => new_tab(current(), true),
        VK_W if ctrl => close_tab(with(|f| f.tab.get())),
        VK_TAB if ctrl => {
            let (n, i) = with(|f| (f.tabs.borrow().len(), f.tab.get()));
            switch_tab((i + if shift { n - 1 } else { 1 }) % n);
        }
        VIRTUAL_KEY(0x31..=0x39) if ctrl => switch_tab(k.0 as usize - 0x31),
        VK_F5 => {
            with(|f| f.sizes.borrow_mut().clear());
            refresh();
        }
        VK_F4 => focus_box(true),
        VK_TAB => with(|f| unsafe {
            let ring = [f.address, f.filter, f.list];
            let i = ring.iter().position(|h| *h == focus).unwrap_or(2);
            _ = SetFocus(Some(ring[(i + if shift { 2 } else { 1 }) % 3]));
        }),
        VK_RETURN if in_address => open_address(),
        VK_RETURN if in_filter => search(if shift { Look::Contents } else { Look::Names }),
        VK_DOWN if in_filter => with(|f| unsafe { _ = SetFocus(Some(f.list)) }),
        VK_ESCAPE => {
            let was_searching = with(|f| {
                set_text(f.filter, "");
                set_text(f.address, &if at_drives() { "This PC".into() } else { f.path.borrow().display().to_string() });
                unsafe { _ = SetFocus(Some(f.list)) };
                f.searching.get()
            });
            if was_searching {
                reload();
            }
        }
        VK_BACK if in_list => step(true),
        VK_F2 if in_list => rename_selected(),
        VK_DELETE if in_list => delete(shift),
        VK_C if ctrl && in_list => copy(false),
        VK_X if ctrl && in_list => copy(true),
        VK_V if ctrl && in_list => paste(),
        VK_Z if ctrl && in_list => undo_last(),
        VK_A if ctrl && in_list => with(|f| set_state(f.list, usize::MAX, LVIS_SELECTED)),
        _ => return false,
    }
    true
}

fn context_menu(at: POINT) {
    let sel = selected();
    let drives = at_drives();
    let zip = in_zip();
    let all_zips = !zip && sel.iter().all(|e| !e.is_dir && zips::is_zip(&e.path));
    let copies = with(|f| f.searching.get() && f.look.get() == Look::Duplicates);
    let mut items: Vec<(usize, &str)> = Vec::new();
    if sel.is_empty() {
        if copies {
            items.extend([(30, "Select all extra copies"), (0, "")]);
        }
        if !drives && !zip {
            items.extend([(20, "New folder\tCtrl+Shift+N"), (21, "Paste\tCtrl+V"), (26, "Undo\tCtrl+Z"), (0, ""), (22, "Open in Terminal")]);
        }
        items.extend([(25, "New tab\tCtrl+T"), (23, "Refresh\tF5"), (24, "Show or hide hidden files\tCtrl+H")]);
        if !zip {
            items.push((28, "Show or hide folder sizes"));
        }
        if !drives && !zip {
            items.push((29, "Find duplicate files here"));
        }
        if !drives {
            items.extend([(0, ""), (9, "Properties\tAlt+Enter")]);
        }
    } else {
        items.push((1, "Open\tEnter"));
        if sel.len() == 1 && sel[0].is_dir {
            items.extend([(11, "Open in new tab"), (2, "Open in new window")]);
        }
        if with(|f| f.searching.get()) {
            items.push((10, "Show in its folder"));
        }
        if copies {
            items.push((30, "Select all extra copies"));
        }
        if zip {
            items.extend([(0, ""), (4, "Copy\tCtrl+C"), (31, "Extract next to the ZIP file")]);
        } else if !drives {
            if all_zips {
                items.extend([(0, ""), (32, "Extract to a new folder"), (33, "Extract here")]);
            }
            items.extend([(0, ""), (3, "Cut\tCtrl+X"), (4, "Copy\tCtrl+C"), (5, "Copy path"), (0, "")]);
            items.push((6, if sel.len() == 1 { "Rename\tF2" } else { "Rename all\u{2026}\tF2" }));
            items.push((7, "Delete\tDel"));
            items.push((34, "Compress to a ZIP file"));
        }
        if zip {
            // Windows' own menu can't work with files inside an archive.
            items.extend([(0, ""), (9, "Properties of the ZIP file\tAlt+Enter")]);
        } else {
            items.extend([(0, ""), (8, "More Windows options\u{2026}"), (9, "Properties\tAlt+Enter")]);
        }
    }
    let h = hwnd(with(|f| raw(f.hwnd)));
    // The list may reload while the menu is open, so act on what was selected when it opened.
    let paths: Vec<PathBuf> = sel.iter().map(|e| e.path.clone()).collect();
    let choice = popup(h, at, &items);
    match choice {
        1 if sel.len() == 1 => open_entry(&sel[0]),
        1 => sel.iter().filter(|e| !e.is_dir).take(15).for_each(open_entry),
        2 => open_file_manager(Some(&paths[0])),
        3 => copy(true),
        4 => copy(false),
        5 => {
            let text: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            clipboard_text(h, &text.join("\r\n"));
        }
        6 => rename_selected(),
        7 => start_op(Op::Recycle, paths, None),
        8 => {
            let r = shell_menu(h, &paths, at, |m| with(|f| *f.menu.borrow_mut() = m));
            if let Err(e) = r {
                say(format!("Windows has no menu for this: {}", e.message()));
            }
        }
        9 => properties(),
        11 => new_tab(paths[0].clone(), true),
        25 => new_tab(current(), true),
        26 => undo_last(),
        28 => toggle(|s| s.folder_sizes = !s.folder_sizes),
        29 => search(Look::Duplicates),
        30 => select_copies(),
        31 => extract_chosen(paths),
        32 | 33 => extract_all(paths, choice == 32),
        34 => compress(paths),
        10 => {
            with(|f| *f.select_next.borrow_mut() = vec![file_name(&paths[0])]);
            go(paths[0].parent().map(Path::to_path_buf).unwrap_or_default());
        }
        20 => new_folder(),
        21 => paste(),
        22 => open_terminal(&current()),
        23 => reload(),
        24 => toggle_hidden(),
        _ => {}
    }
}

// ---- Drawing ----

fn layout() {
    with(|f| unsafe {
        let s = |v| scale(f.hwnd, v);
        let r = client(f.hwnd);
        let filter = s(230);
        let pane = if settings::get().preview_pane { s(PANE) } else { 0 };
        _ = MoveWindow(f.list, s(SIDE), s(TOP), (r.right - s(SIDE) - pane).max(0), (r.bottom - s(TOP) - s(FOOT)).max(0), true);
        let left = s(132);
        _ = MoveWindow(f.address, left + s(10), s(TABS + 17), (r.right - filter - s(28) - left - s(20)).max(0), s(18), true);
        _ = MoveWindow(f.filter, r.right - filter - s(2), s(TABS + 17), filter - s(20), s(18), true);
        columns(f);
        redraw(f.hwnd);
    });
}

fn columns(f: &Files) {
    let s = |v| scale(f.hwnd, v);
    // In a narrow list the type goes first, then the date, so the names stay readable.
    let mut rest = client(f.list).right - s(COLUMNS[3].1);
    let mut widths = [0; 4];
    widths[3] = s(COLUMNS[3].1);
    for i in [1, 2] {
        if rest - s(COLUMNS[i].1) >= s(180) {
            widths[i] = s(COLUMNS[i].1);
            rest -= widths[i];
        }
    }
    widths[0] = rest.max(s(120));
    for (i, cx) in widths.iter().enumerate() {
        send(f.list, LVM_SETCOLUMNWIDTH, i, *cx as isize);
    }
}

fn spots(f: &Files) -> Vec<(Spot, RECT)> {
    let s = |v| scale(f.hwnd, v);
    let mut v = vec![
        (Spot::Back, rect(s(8), s(TABS + 9), s(36), s(33))),
        (Spot::Forward, rect(s(48), s(TABS + 9), s(36), s(33))),
        (Spot::Up, rect(s(88), s(TABS + 9), s(36), s(33))),
    ];
    // The buttons at the right end first, then the tabs share what is left.
    let end = client(f.hwnd).right;
    v.push((Spot::Preview, rect(end - s(86), s(6), s(76), s(27))));
    v.push((Spot::Thumbnails, rect(end - s(188), s(6), s(98), s(27))));
    let n = f.tabs.borrow().len() as i32;
    let each = ((end - s(188 + 8 + 40)) / n.max(1)).clamp(s(24), s(190));
    for i in 0..n {
        let r = rect(s(8) + each * i, s(6), each - s(4), s(TABS - 6));
        if each > s(70) {
            v.push((Spot::CloseTab(i as usize), rect(r.right - s(24), r.top + s(5), s(20), s(20))));
        }
        v.push((Spot::Tab(i as usize), r));
    }
    v.push((Spot::NewTab, rect(s(8) + each * n, s(6), s(30), s(27))));
    for i in 0..f.places.borrow().len() {
        v.push((Spot::Place(i), rect(s(8), s(TOP + 4) + s(PLACE) * i as i32, s(SIDE - 16), s(PLACE - 2))));
    }
    v
}

fn draw(f: &Files, dc: HDC, r: RECT) {
    let s = |v| scale(f.hwnd, v);
    fill(dc, &r, panel());
    fill(dc, &RECT { bottom: s(TABS), ..r }, bg());
    let filter = s(230);
    round(dc, &RECT { left: s(132), top: s(TABS + 9), right: r.right - filter - s(20), bottom: s(TABS + 42) }, s(8), field());
    round(dc, &RECT { left: r.right - filter - s(12), top: s(TABS + 9), right: r.right - s(10), bottom: s(TABS + 42) }, s(8), field());
    let places = f.places.borrow();
    let here = f.path.borrow();
    let drop_to = f.drop_to.borrow();
    let tabs = f.tabs.borrow();
    // Tabs are drawn before the close buttons that sit on them.
    let mut all = spots(f);
    all.sort_by_key(|(s, _)| matches!(s, Spot::CloseTab(_)));
    for (spot, r) in all {
        let hot = f.hover.get() == Some(spot);
        match spot {
            Spot::Tab(i) => {
                let on = i == f.tab.get();
                let path = if on { &*here } else { &tabs[i].path };
                if on {
                    round(dc, &RECT { bottom: r.bottom + s(8), ..r }, s(10), panel());
                } else if hot || drop_to.as_ref() == Some(path) {
                    round(dc, &RECT { bottom: r.bottom - s(4), ..r }, s(10), hover());
                }
                let label = RECT { left: r.left + s(12), right: r.right - s(26), bottom: r.bottom - s(2), ..r };
                text(dc, f.font.get(), &tab_name(path), label, if on { ink() } else { muted() }, DT_LEFT);
                continue;
            }
            Spot::CloseTab(_) | Spot::NewTab => {
                if hot {
                    round(dc, &r, s(6), line());
                }
                text(dc, f.font.get(), if spot == Spot::NewTab { "+" } else { "\u{00d7}" }, r, muted(), DT_CENTER);
                continue;
            }
            Spot::Thumbnails | Spot::Preview => {
                let (label, on) = if spot == Spot::Preview { ("Preview", settings::get().preview_pane) } else { ("Thumbnails", thumbs_on()) };
                if on || hot {
                    round(dc, &r, s(8), if on { chosen() } else { hover() });
                }
                text(dc, f.small.get(), label, r, if on { ink() } else { muted() }, DT_CENTER);
                continue;
            }
            _ => {}
        }
        if let Spot::Place(i) = spot {
            let p = &places[i];
            let on = p.path == *here;
            let hot = hot || (!p.path.as_os_str().is_empty() && drop_to.as_ref() == Some(&p.path));
            if on || hot {
                round(dc, &r, s(8), if on { chosen() } else { hover() });
            }
            let mid = (r.top + r.bottom - s(16)) / 2;
            if p.icon.is_invalid() {
                round(dc, &rect(r.left + s(10), mid + s(2), s(16), s(12)), s(3), accent());
            } else {
                unsafe { _ = DrawIconEx(dc, r.left + s(10), mid, p.icon, s(16), s(16), 0, None, DI_NORMAL) };
            }
            let label = RECT { left: r.left + s(36), right: r.right - s(6), bottom: r.bottom - if p.used.is_some() { s(5) } else { 0 }, ..r };
            text(dc, f.font.get(), &p.name, label, ink(), DT_LEFT);
            if let Some(u) = p.used {
                let track = rect(r.left + s(36), r.bottom - s(6), s(130), s(3));
                fill(dc, &track, line());
                fill(dc, &RECT { right: track.left + (s(130) as f64 * u) as i32, ..track }, if u > 0.9 { rgb(220, 60, 60) } else { muted() });
            }
        } else {
            let (label, on) = match spot {
                Spot::Back => ("\u{2190}", !f.back.borrow().is_empty()),
                Spot::Forward => ("\u{2192}", !f.forward.borrow().is_empty()),
                _ => ("\u{2191}", !here.as_os_str().is_empty()),
            };
            if hot && on {
                round(dc, &r, s(8), hover());
            }
            text(dc, f.font.get(), label, r, if on { ink() } else { line() }, DT_CENTER);
        }
    }
    std::mem::drop((places, here, tabs, drop_to));
    if settings::get().preview_pane {
        draw_preview(f, dc, RECT { left: r.right - s(PANE), top: s(TOP), right: r.right, bottom: r.bottom - s(FOOT) });
    }

    let n = f.view.borrow().len();
    let mut status = if f.searching.get() {
        format!("{n} found{}", if f.busy.get() { ", still searching\u{2026}" } else { "" })
    } else if f.busy.get() {
        "Loading\u{2026}".into()
    } else {
        format!("{n} {}", if n == 1 { "item" } else { "items" })
    };
    if f.ops.get() > 0 {
        status += "   \u{00b7}   Working on files\u{2026}";
    }
    if send(f.list, LVM_GETSELECTEDCOUNT, 0, 0) > 0 {
        let (mut count, mut bytes, mut folders) = (0, 0, false);
        let (items, view) = (f.items.borrow(), f.view.borrow());
        let mut i = -1isize;
        loop {
            i = send(f.list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
            let Some(e) = usize::try_from(i).ok().and_then(|i| items.get(*view.get(i)?)) else { break };
            count += 1;
            bytes += e.size;
            folders |= e.is_dir && e.size == 0;
        }
        status += &format!("   \u{00b7}   {count} selected");
        if !folders {
            status += &format!(", {}", human_size(bytes));
        }
    }
    let note = f.note.borrow();
    if !note.is_empty() {
        status += &format!("   \u{00b7}   {note}");
    }
    let foot = RECT { left: s(SIDE) + s(10), top: r.bottom - s(FOOT), right: r.right - s(10), bottom: r.bottom };
    text(dc, f.small.get(), &status, foot, muted(), DT_LEFT);
}

fn redraw_status(f: &Files) {
    let mut r = client(f.hwnd);
    r.top = r.bottom - scale(f.hwnd, FOOT);
    unsafe { _ = InvalidateRect(Some(f.hwnd), Some(&r), false) };
}

fn date_text(ticks: u64) -> String {
    if ticks == 0 {
        return String::new();
    }
    unsafe {
        let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        let (mut d, mut t) = ([0u16; 80], [0u16; 80]);
        GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&local), PCWSTR::null(), Some(&mut d), PCWSTR::null());
        GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&local), PCWSTR::null(), Some(&mut t));
        format!("{} {}", from_wide(&d), from_wide(&t))
    }
}

/// Icon position in the system's icon list. Most files share one per extension.
fn image(f: &Files, e: &Entry) -> i32 {
    if thumbs_on() {
        return thumb_index(f, e);
    }
    let drive = e.is_dir && e.path.parent().is_none();
    let ext = extension(&e.path);
    let packed = zips::split(&e.path).is_some_and(|z| !z.1.is_empty());
    let own = drive || !packed && (!e.is_dir && matches!(ext.as_str(), "exe" | "lnk" | "ico" | "url" | "msi" | "scr"));
    let key = if own { e.path.display().to_string() } else if e.is_dir { "/".into() } else { ext };
    if let Some(i) = f.images.borrow().get(&key) {
        return *i;
    }
    let i = shell_info(&e.path, e.is_dir, own).image;
    f.images.borrow_mut().insert(key, i);
    i
}

fn fill_cell(f: &Files, it: &mut LVITEMW) {
    let e = {
        let (items, view) = (f.items.borrow(), f.view.borrow());
        match view.get(it.iItem as usize).and_then(|&i| items.get(i)) {
            Some(e) => e.clone(),
            None => return,
        }
    };
    if it.mask.contains(LVIF_TEXT) && it.cchTextMax > 0 && !it.pszText.is_null() {
        let s = match it.iSubItem {
            0 => e.name.clone(),
            1 => date_text(e.modified),
            2 => e.kind.clone(),
            _ if e.is_dir && e.size == 0 => String::new(),
            _ => human_size(e.size),
        };
        let max = it.cchTextMax as usize - 1;
        let text: Vec<u16> = s.encode_utf16().take(max).chain([0]).collect();
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), it.pszText.0, text.len()) };
    }
    if it.mask.contains(LVIF_IMAGE) {
        it.iImage = image(f, &e);
    }
}

fn notify(lp: LPARAM) -> LRESULT {
    unsafe {
        let head = &*(lp.0 as *const NMHDR);
        if with(|f| head.hwndFrom != f.list) {
            return LRESULT(0);
        }
        match head.code {
            LVN_GETDISPINFOW => with(|f| fill_cell(f, &mut (*(lp.0 as *mut NMLVDISPINFOW)).item)),
            LVN_ITEMCHANGED | LVN_ODSTATECHANGED => {
                with(redraw_status);
                ask_preview();
            }
            LVN_COLUMNCLICK => {
                let c = (*(lp.0 as *const NMLISTVIEW)).iSubItem as usize;
                resort([SortKey::Name, SortKey::Modified, SortKey::Kind, SortKey::Size][c.min(3)]);
            }
            LVN_ITEMACTIVATE => {
                let i = (*(lp.0 as *const NMITEMACTIVATE)).iItem;
                let mut sel = selected();
                let e = if sel.len() == 1 {
                    sel.pop()
                } else {
                    with(|f| f.view.borrow().get(i as usize).and_then(|&i| f.items.borrow().get(i).cloned()))
                };
                if let Some(e) = e {
                    open_entry(&e);
                }
            }
            LVN_BEGINLABELEDITW => {
                if at_drives() || in_zip() {
                    return LRESULT(1);
                }
                with(|f| _ = PostMessageW(Some(f.hwnd), SELECT_STEM, WPARAM(0), LPARAM(0)));
            }
            LVN_ENDLABELEDITW => {
                let it = &(*(lp.0 as *const NMLVDISPINFOW)).item;
                if !it.pszText.is_null() {
                    finish_rename(it.iItem as usize, it.pszText.to_string().unwrap_or_default());
                }
                // Also picks up changes that were held back while the name was being typed.
                if !with(|f| f.searching.get()) {
                    with(|f| _ = PostMessageW(Some(f.hwnd), CHANGED, WPARAM(0), LPARAM(0)));
                } else if !it.pszText.is_null() {
                    search_below();
                }
            }
            LVN_ODFINDITEMW => {
                let q = &*(lp.0 as *const NMLVFINDITEMW);
                if q.lvfi.flags.0 & (LVFI_STRING.0 | LVFI_PARTIAL.0 | LVFI_SUBSTRING.0) == 0 {
                    return LRESULT(-1);
                }
                let want = fold(&q.lvfi.psz.to_string().unwrap_or_default());
                let hit = with(|f| {
                    let (items, view) = (f.items.borrow(), f.view.borrow());
                    let n = view.len();
                    let from = q.iStart.max(0) as usize;
                    Some((0..n).map(|i| (from + i) % n).find(|&i| fold(&items[view[i]].name).starts_with(&want)).map_or(-1, |i| i as isize))
                });
                return LRESULT(hit.unwrap_or(-1));
            }
            LVN_BEGINDRAG if !at_drives() => {
                let sel = selected();
                let small = sel.iter().all(|e| !e.is_dir) && sel.iter().map(|e| e.size).sum::<u64>() < MOST_DRAGGED;
                let mut v: Vec<PathBuf> = sel.into_iter().map(|e| e.path).collect();
                if let Some((zip, _)) = zips::split(&current()) {
                    // The drag has to start at once, so only what unpacks at once can be dragged.
                    let picks: Vec<String> = v.iter().filter_map(|p| Some(zips::split(p)?.1)).collect();
                    match small.then(|| zips::extract(&zip, &picks, &zips::passing_folder())) {
                        Some(Ok(u)) if u.trouble.is_empty() => v = u.made,
                        _ => {
                            say("These can't be dragged out. Use Ctrl+C or Extract instead.");
                            return LRESULT(0);
                        }
                    }
                }
                drag_out(hwnd(with(|f| raw(f.hwnd))), &v);
            }
            NM_CUSTOMDRAW => {
                let d = &mut *(lp.0 as *mut NMLVCUSTOMDRAW);
                if d.nmcd.dwDrawStage == CDDS_PREPAINT {
                    return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
                }
                if d.nmcd.dwDrawStage == CDDS_ITEMPREPAINT {
                    let dim = with(|f| {
                        let items = f.items.borrow();
                        f.view.borrow().get(d.nmcd.dwItemSpec).and_then(|&i| items.get(i)).is_some_and(|e| e.hidden)
                    });
                    d.clrText = if dim { muted() } else { ink() };
                    let target = with(|f| {
                        let (items, to) = (f.items.borrow(), f.drop_to.borrow());
                        let e = f.view.borrow().get(d.nmcd.dwItemSpec).and_then(|&i| items.get(i));
                        e.is_some_and(|e| Some(&e.path) == to.as_ref())
                    });
                    // Every other set of duplicates gets its own shade.
                    let shaded = with(|f| {
                        let items = f.items.borrow();
                        f.view.borrow().get(d.nmcd.dwItemSpec).and_then(|&i| items.get(i)?.copy).is_some_and(|c| c.0 % 2 == 0)
                    });
                    d.clrTextBk = if target { chosen() } else if shaded { panel() } else { bg() };
                }
            }
            _ => {}
        }
        LRESULT(0)
    }
}

/// Draws the column headings to match the window, and opens folders in a new tab with the middle button.
extern "system" fn list_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        if m == WM_MBUTTONUP {
            let mut hit = LVHITTESTINFO { pt: POINT { x: lo(lp.0), y: hi(lp.0) }, ..Default::default() };
            let row = send(h, LVM_HITTEST, 0, &mut hit as *mut _ as isize);
            let e = with(|f| f.view.borrow().get(usize::try_from(row).ok()?).and_then(|&i| f.items.borrow().get(i).cloned()));
            if let Some(e) = e.filter(|e| e.is_dir) {
                new_tab(e.path, false);
            }
            return LRESULT(0);
        }
        if m == WM_SIZE {
            // Also when the scroll bar comes or goes.
            let r = DefSubclassProc(h, m, wp, lp);
            with(columns);
            return r;
        }
        if m == WM_NOTIFY {
            let d = &*(lp.0 as *const NMCUSTOMDRAW);
            if d.hdr.code == NM_CUSTOMDRAW && d.hdr.hwndFrom.0 as isize == send(h, LVM_GETHEADER, 0, 0) {
                if d.dwDrawStage == CDDS_PREPAINT {
                    fill(d.hdc, &client(d.hdr.hwndFrom), panel());
                    return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
                }
                if d.dwDrawStage == CDDS_ITEMPREPAINT {
                    let i = d.dwItemSpec;
                    let s = |v| scale(h, v);
                    fill(d.hdc, &d.rc, if d.uItemState.contains(CDIS_SELECTED) { hover() } else { panel() });
                    fill(d.hdc, &RECT { left: d.rc.right - 1, ..d.rc }, line());
                    with(|f| {
                        let (k, desc) = f.sort.get();
                        let on = [SortKey::Name, SortKey::Modified, SortKey::Kind, SortKey::Size].get(i) == Some(&k);
                        let arrow = if !on { "" } else if desc { "  \u{2193}" } else { "  \u{2191}" };
                        let r = RECT { left: d.rc.left + s(8), right: d.rc.right - s(8), ..d.rc };
                        let label = format!("{}{arrow}", COLUMNS.get(i).map_or("", |c| c.0));
                        text(d.hdc, f.small.get(), &label, r, muted(), if i == 3 { DT_RIGHT } else { DT_LEFT });
                    });
                    return LRESULT(CDRF_SKIPDEFAULT as isize);
                }
            }
        }
        DefSubclassProc(h, m, wp, lp)
    }
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if F.with(|f| f.get().is_none()) {
            return DefWindowProcW(h, m, wp, lp);
        }
        // Windows' own menu fills its submenus (Open with, Send to) through these messages.
        if matches!(m, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
            if let Some(menu) = with(|f| f.menu.borrow().clone()) {
                let mut r = LRESULT(0);
                if menu.HandleMenuMsg2(m, wp, lp, Some(&mut r)).is_ok() {
                    return r;
                }
            }
        }
        let at = |lp: LPARAM| with(|f| spots(f).into_iter().find(|(_, r)| inside(r, lo(lp.0), hi(lp.0))).map(|s| s.0));
        match m {
            WM_PAINT => with(|f| paint(h, |dc, r| draw(f, dc, r))),
            WM_ERASEBKGND => return LRESULT(1),
            WM_SIZE => layout(),
            WM_GETMINMAXINFO => {
                let i = &mut *(lp.0 as *mut MINMAXINFO);
                i.ptMinTrackSize = POINT { x: scale(h, 640), y: scale(h, 360) };
            }
            WM_DPICHANGED => {
                let r = *(lp.0 as *const RECT);
                with(set_fonts);
                with(set_view);
                _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                layout();
            }
            WM_SETFOCUS => with(|f| _ = SetFocus(Some(f.list))),
            WM_CTLCOLOREDIT => {
                let dc = HDC(wp.0 as *mut _);
                SetTextColor(dc, ink());
                SetBkColor(dc, field());
                SetDCBrushColor(dc, field());
                return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE && with(|f| lp.0 == raw(f.filter)) => {
                // Typing during a search goes back to filtering the folder itself.
                if with(|f| f.searching.get()) {
                    reload();
                } else {
                    apply_filter();
                }
                let typed = with(|f| send(f.filter, WM_GETTEXTLENGTH, 0, 0) > 0);
                if typed && !in_zip() {
                    say("Enter searches names in subfolders, Shift+Enter searches inside files");
                } else if with(|f| f.note.borrow().starts_with("Enter ")) {
                    say("");
                }
            }
            WM_NOTIFY => return notify(lp),
            WM_MOUSEMOVE => {
                let spot = at(lp);
                if with(|f| f.hover.replace(spot) != spot) {
                    redraw(h);
                }
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0,
                };
                _ = TrackMouseEvent(&mut t);
            }
            WM_MOUSELEAVE => {
                with(|f| f.hover.set(None));
                redraw(h);
            }
            WM_LBUTTONUP => match at(lp) {
                Some(Spot::Back) => step(true),
                Some(Spot::Forward) => step(false),
                Some(Spot::Up) => up(),
                Some(Spot::Tab(i)) => switch_tab(i),
                Some(Spot::CloseTab(i)) => close_tab(i),
                Some(Spot::NewTab) => new_tab(current(), true),
                Some(Spot::Thumbnails) => toggle(|s| s.thumbnails = !s.thumbnails),
                Some(Spot::Preview) => toggle(|s| s.preview_pane = !s.preview_pane),
                Some(Spot::Place(i)) => {
                    if let Some(p) = with(|f| f.places.borrow().get(i).map(|p| p.path.clone())) {
                        go(p);
                    }
                }
                None => {}
            },
            WM_MBUTTONUP => match at(lp) {
                Some(Spot::Tab(i) | Spot::CloseTab(i)) => close_tab(i),
                Some(Spot::Place(i)) => {
                    if let Some(p) = with(|f| f.places.borrow().get(i).map(|p| p.path.clone())) {
                        new_tab(p, false);
                    }
                }
                _ => {}
            },
            WM_TIMER if wp.0 == PREVIEW_TIMER => {
                _ = KillTimer(Some(h), PREVIEW_TIMER);
                load_preview();
            }
            THUMB => thumb_ready(*Box::from_raw(lp.0 as *mut Thumb)),
            PREVIEW => {
                let p = *Box::from_raw(lp.0 as *mut Preview);
                with(|f| {
                    if p.id == f.preview_id.load(Relaxed) {
                        *f.preview.borrow_mut() = p;
                        redraw(h);
                    }
                });
            }
            _ if m == settings::changed_message() => settings_changed(),
            WM_CONTEXTMENU if with(|f| wp.0 as isize == raw(f.list)) => {
                let mut p = POINT { x: lo(lp.0), y: hi(lp.0) };
                if lp.0 == -1 {
                    // Opened from the keyboard
                    p = POINT { x: scale(h, SIDE + 40), y: scale(h, TOP + 50) };
                    _ = ClientToScreen(h, &mut p);
                }
                context_menu(p);
            }
            WM_DEVICECHANGE => {
                with(load_places);
                if at_drives() {
                    reload();
                }
            }
            LOADED => loaded(*Box::from_raw(lp.0 as *mut Loaded)),
            RUN => (*Box::from_raw(lp.0 as *mut Box<dyn FnOnce()>))(),
            FOUND => found(*Box::from_raw(lp.0 as *mut Found)),
            CHANGED => {
                let ours = with(|f| wp.0 == 0 || wp.0 as u64 == f.newest.load(Relaxed));
                if ours && !renaming() {
                    reload();
                }
            }
            SELECT_STEM => {
                let (edit, e) = with(|f| (send(f.list, LVM_GETEDITCONTROL, 0, 0), selected().into_iter().next()));
                if let (true, Some(e)) = (edit != 0, e) {
                    let name = file_name(&e.path);
                    let stem = if e.is_dir { &name } else { name.rsplit_once('.').map_or(&*name, |s| if s.0.is_empty() { &*name } else { s.0 }) };
                    if with(|f| f.searching.get()) {
                        set_text(hwnd(edit), &name); // results show a longer, relative path
                    }
                    send(hwnd(edit), EM_SETSEL, 0, stem.encode_utf16().count() as isize);
                }
            }
            OP_DONE => {
                with(|f| f.ops.set(f.ops.get().saturating_sub(1)));
                if with(|f| f.closing.get() && f.ops.get() == 0) {
                    _ = DestroyWindow(h);
                    return LRESULT(0);
                }
                // Looking at every file again after each deletion would take ages.
                if with(|f| f.searching.get() && f.look.get() != Look::Names) {
                    trim_results();
                } else {
                    refresh();
                }
                if wp.0 != 0 {
                    say(format!("Windows could not finish that (error {}).", wp.0));
                }
            }
            WM_CLOSE => {
                if with(|f| f.ops.get() > 0) {
                    // Let a running copy finish before the program goes away.
                    with(|f| f.closing.set(true));
                    _ = ShowWindow(h, SW_HIDE);
                } else {
                    _ = DestroyWindow(h);
                }
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
