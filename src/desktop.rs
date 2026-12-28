//! The desktop while Explorer is closed: wallpaper, icons and their menus.

use crate::core::{name_problem, natural_cmp, unique_name};
use crate::launch::open;
use crate::shellops::*;
use crate::undo::{self, Step};
use crate::util::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{WaitForMultipleObjects, WaitForSingleObject};
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const ITEMS: u32 = WM_APP + 1;
const ICON: u32 = WM_APP + 2;
const CHANGED: u32 = WM_APP + 3;
const RELOAD_TIMER: usize = 1;
const CELL_W: i32 = 92;
const CELL_H: i32 = 98;
const ICON_SIZE: i32 = 48;

struct Item {
    name: String,
    path: PathBuf,
    is_dir: bool,
    bin: bool,
    icon: HBITMAP,
    selected: bool,
}
impl Drop for Item {
    fn drop(&mut self) {
        if !self.icon.is_invalid() {
            unsafe { _ = DeleteObject(self.icon.into()) };
        }
    }
}

struct Desktop {
    hwnd: HWND,
    wallpaper: Cell<HBITMAP>,
    items: RefCell<Vec<Item>>,
    focus: Cell<Option<usize>>,
    press: Cell<Option<POINT>>,
    /// The far corner while a selection box is being drawn.
    band: Cell<Option<POINT>>,
    edit: Cell<HWND>,
    editing: RefCell<PathBuf>,
    newest: Arc<AtomicU64>,
    menu: RefCell<Option<IContextMenu3>>,
}

thread_local!(static D: OnceCell<Desktop> = const { OnceCell::new() });
fn with<R: Default>(f: impl FnOnce(&Desktop) -> R) -> R {
    D.with(|d| d.get().map(f).unwrap_or_default())
}

pub fn visible() -> bool {
    with(|d| unsafe { IsWindowVisible(d.hwnd) }.as_bool())
}

pub fn show() {
    if D.with(|d| d.get().is_none()) {
        register(w!("ExplorerRustDesktop"), Some(proc), WNDCLASS_STYLES(0));
        let h = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW, w!("ExplorerRustDesktop"), w!("Desktop"), WS_POPUP | WS_CLIPCHILDREN, 0, 0, 10, 10,
                None, None, Some(hinst()), None,
            )
        };
        let std::result::Result::Ok(h) = h else { return };
        crate::drop::accept(h, crate::drop::Hooks {
            folder: drop_folder,
            show: |_| {},
            start: |op, files, to, now| {
                let h = with(|d| raw(d.hwnd));
                if now { run_op_now(h, op, files, Some(to)) } else { run_op(h, op, files, Some(to)) }
            },
        });
        D.with(|d| {
            _ = d.set(Desktop {
                hwnd: h, wallpaper: Default::default(), items: Default::default(), focus: Cell::new(None),
                press: Cell::new(None), band: Cell::new(None), edit: Default::default(), editing: Default::default(),
                newest: Arc::new(AtomicU64::new(0)), menu: Default::default(),
            });
        });
    }
    cover();
    load();
    with(|d| unsafe { _ = ShowWindow(d.hwnd, SW_SHOWNOACTIVATE) });
}

/// A folder under the mouse takes dropped files, otherwise the desktop itself does.
fn drop_folder(at: POINT) -> Option<PathBuf> {
    let mut at = at;
    let over = with(|d| {
        unsafe { _ = ScreenToClient(d.hwnd, &mut at) };
        let i = item_at(d, at.x, at.y)?;
        d.items.borrow().get(i).filter(|i| i.is_dir && !i.bin).map(|i| i.path.clone())
    });
    over.or_else(|| folders().into_iter().next())
}

pub fn hide() {
    with(|d| {
        d.newest.fetch_add(1, Relaxed); // also ends the folder watch
        unsafe { _ = ShowWindow(d.hwnd, SW_HIDE) };
    });
}

/// Stretches over all monitors and draws the wallpaper for them.
fn cover() {
    with(|d| unsafe {
        let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let (cx, cy) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
        _ = SetWindowPos(d.hwnd, Some(HWND_BOTTOM), x, y, cx, cy, SWP_NOACTIVATE);
        let old = d.wallpaper.replace(wallpaper(d.hwnd, x, y, cx, cy));
        if !old.is_invalid() {
            _ = DeleteObject(old.into());
        }
        redraw(d.hwnd);
    });
}

fn registry_text(name: PCWSTR) -> String {
    let mut b = [0u16; 32];
    let mut n = size_of_val(&b) as u32;
    unsafe {
        _ = RegGetValueW(
            HKEY_CURRENT_USER, w!("Control Panel\\Desktop"), name, RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as *mut _), Some(&mut n),
        );
    }
    from_wide(&b)
}

extern "system" fn collect(m: HMONITOR, _: HDC, r: *mut RECT, lp: LPARAM) -> windows::core::BOOL {
    unsafe { (*(lp.0 as *mut Vec<(HMONITOR, RECT)>)).push((m, *r)) };
    true.into()
}
pub fn monitors() -> Vec<(HMONITOR, RECT)> {
    let mut v = Vec::new();
    unsafe { _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut v as *mut _ as isize)) };
    v
}

fn wallpaper(h: HWND, x: i32, y: i32, cx: i32, cy: i32) -> HBITMAP {
    unsafe {
        let screen = GetDC(Some(h));
        let dc = CreateCompatibleDC(Some(screen));
        let out = CreateCompatibleBitmap(screen, cx.max(1), cy.max(1));
        ReleaseDC(Some(h), screen);
        let old = SelectObject(dc, out.into());
        fill(dc, &rect(0, 0, cx, cy), COLORREF(GetSysColor(COLOR_DESKTOP)));

        thread_local!(static GDIPLUS: usize = {
            let mut token = 0;
            let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
            unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
            token
        });
        GDIPLUS.with(|_| {});
        let mut path = [0u16; 1024];
        _ = SystemParametersInfoW(SPI_GETDESKWALLPAPER, path.len() as u32, Some(path.as_mut_ptr() as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        // Windows keeps its own converted copy, for pictures that have moved or formats we can't read.
        let copy = std::env::var_os("APPDATA").map(|a| Path::new(&a).join("Microsoft\\Windows\\Themes\\TranscodedWallpaper"));
        let mut image: *mut GpBitmap = std::ptr::null_mut();
        let original = PathBuf::from(from_wide(&path));
        if !original.as_os_str().is_empty() {
            for p in [Some(original), copy].into_iter().flatten().filter(|p| p.is_file()) {
                if GdipCreateBitmapFromFile(w(&p).p(), &mut image).0 == 0 && !image.is_null() {
                    break;
                }
                image = std::ptr::null_mut();
            }
        }
        if !image.is_null() {
            let image = image as *mut GpImage;
            let (mut iw, mut ih) = (0u32, 0u32);
            GdipGetImageWidth(image, &mut iw);
            GdipGetImageHeight(image, &mut ih);
            let mut g = std::ptr::null_mut();
            GdipCreateFromHDC(dc, &mut g);
            GdipSetInterpolationMode(g, InterpolationMode(7)); // high quality
            let (iw, ih) = (iw.max(1) as i32, ih.max(1) as i32);
            let style = registry_text(w!("WallpaperStyle"));
            let tile = registry_text(w!("TileWallpaper")) == "1";
            let put = |r: RECT| {
                GdipDrawImageRectRectI(g, image, r.left, r.top, r.right - r.left, r.bottom - r.top, 0, 0, iw, ih, Unit(2), std::ptr::null(), 0, std::ptr::null_mut());
            };
            let areas: Vec<RECT> = if style == "22" { vec![rect(0, 0, cx, cy)] } else {
                monitors().into_iter().map(|(_, m)| rect(m.left - x, m.top - y, m.right - m.left, m.bottom - m.top)).collect()
            };
            for a in areas {
                let (aw, ah) = (a.right - a.left, a.bottom - a.top);
                GdipSetClipRectI(g, a.left, a.top, aw, ah, CombineMode(0));
                let (kx, ky) = (aw as f64 / iw as f64, ah as f64 / ih as f64);
                let k = match style.as_str() {
                    "2" => {
                        put(a);
                        continue;
                    }
                    "6" => kx.min(ky),
                    "0" if tile => {
                        // A tiny picture would otherwise take thousands of steps.
                        let (tw, th) = (iw.max(8), ih.max(8));
                        for ty in (0..ah).step_by(th as usize) {
                            for tx in (0..aw).step_by(tw as usize) {
                                put(rect(a.left + tx, a.top + ty, tw, th));
                            }
                        }
                        continue;
                    }
                    "0" => 1.0,
                    _ => kx.max(ky),
                };
                let (w2, h2) = ((iw as f64 * k).round() as i32, (ih as f64 * k).round() as i32);
                put(rect(a.left + (aw - w2) / 2, a.top + (ah - h2) / 2, w2, h2));
            }
            GdipDeleteGraphics(g);
            GdipDisposeImage(image);
        }
        SelectObject(dc, old);
        _ = DeleteDC(dc);
        out
    }
}

// ---- Icons ----

fn folders() -> Vec<PathBuf> {
    [&FOLDERID_Desktop, &FOLDERID_PublicDesktop].into_iter().filter_map(known_folder).collect()
}

/// Reads both desktop folders in the background, then watches them.
fn load() {
    if !crate::settings::get().desktop_icons {
        with(|d| {
            d.newest.fetch_add(1, Relaxed);
            drop(d.items.take());
            redraw(d.hwnd);
        });
        return;
    }
    with(|d| {
        let id = d.newest.fetch_add(1, Relaxed) + 1;
        let (h, newest, px) = (raw(d.hwnd), d.newest.clone(), scale(d.hwnd, ICON_SIZE));
        std::thread::spawn(move || {
            use std::os::windows::fs::MetadataExt;
            let _com = Com::new();
            let folders = folders();
            let watches: Vec<HANDLE> = folders
                .iter()
                .filter_map(|f| unsafe {
                    FindFirstChangeNotificationW(w(f).p(), false, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE).ok()
                })
                .collect();
            let mut v: Vec<Item> = folders
                .iter()
                .filter_map(|f| std::fs::read_dir(f).ok())
                .flat_map(|d| d.flatten())
                .filter(|e| e.metadata().is_ok_and(|m| m.file_attributes() & 6 == 0)) // neither hidden nor system
                .map(|e| {
                    let path = e.path();
                    let is_dir = path.is_dir();
                    let mut name = e.file_name().to_string_lossy().into_owned();
                    if let Some(s) = [".lnk", ".url"].iter().find_map(|x| name.strip_suffix(x)) {
                        name = s.to_string();
                    }
                    Item { name, path, is_dir, bin: false, icon: HBITMAP::default(), selected: false }
                })
                .collect();
            v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| natural_cmp(&a.name, &b.name)));
            let bin = PathBuf::from("shell:RecycleBinFolder");
            v.insert(0, Item { name: "Recycle Bin".into(), path: bin, is_dir: true, bin: true, icon: HBITMAP::default(), selected: false });
            let paths: Vec<PathBuf> = v.iter().map(|i| i.path.clone()).collect();
            let list = Box::into_raw(Box::new(v));
            unsafe {
                if PostMessageW(Some(hwnd(h)), ITEMS, WPARAM(id as usize), LPARAM(list as isize)).is_err() {
                    drop(Box::from_raw(list));
                    return;
                }
                for (i, p) in paths.iter().enumerate() {
                    if newest.load(Relaxed) != id {
                        break;
                    }
                    if let Some(b) = item_bitmap(&p.to_string_lossy(), px) {
                        if PostMessageW(Some(hwnd(h)), ICON, WPARAM((id as usize) << 32 | i), LPARAM(b.0 as isize)).is_err() {
                            _ = DeleteObject(b.into());
                        }
                    }
                }
                while newest.load(Relaxed) == id {
                    let r = if watches.is_empty() { break } else { WaitForMultipleObjects(&watches, false, 500) };
                    if r.0 < watches.len() as u32 {
                        _ = PostMessageW(Some(hwnd(h)), CHANGED, WPARAM(0), LPARAM(0));
                        // Wait for this list to be replaced, rather than reporting the same change again.
                        for _ in 0..20 {
                            if newest.load(Relaxed) != id {
                                break;
                            }
                            _ = WaitForSingleObject(watches[0], 0);
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        break;
                    }
                }
                for w in watches {
                    _ = FindCloseChangeNotification(w);
                }
            }
        });
    });
}

/// Icons fill columns from the top left of the main monitor, clear of taskbars.
fn cell(d: &Desktop, i: usize) -> RECT {
    let s = |v| scale(d.hwnd, v);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { _ = GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY), &mut mi) };
    let (ox, oy) = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)) };
    let a = mi.rcWork;
    let rows = ((a.bottom - a.top - s(16)) / s(CELL_H)).max(1) as usize;
    rect(
        a.left - ox + s(8) + s(CELL_W) * (i / rows) as i32, a.top - oy + s(8) + s(CELL_H) * (i % rows) as i32, s(CELL_W), s(CELL_H),
    )
}

fn item_at(d: &Desktop, x: i32, y: i32) -> Option<usize> {
    (0..d.items.borrow().len()).find(|i| inside(&cell(d, *i), x, y))
}

fn select_only(d: &Desktop, i: Option<usize>) {
    for (n, item) in d.items.borrow_mut().iter_mut().enumerate() {
        item.selected = Some(n) == i;
    }
    d.focus.set(i);
    redraw(d.hwnd);
}

/// Selected files. The Recycle Bin isn't one.
fn selection() -> Vec<PathBuf> {
    with(|d| d.items.borrow().iter().filter(|i| i.selected && !i.bin).map(|i| i.path.clone()).collect())
}

fn open_item(i: usize) {
    let found = with(|d| d.items.borrow().get(i).map(|i| (i.path.clone(), i.is_dir, i.bin)));
    match found {
        Some((_, _, true)) => empty_bin(),
        Some((p, true, _)) => open_file_manager(Some(&p)),
        Some((p, _, _)) => open(&p, "", p.parent()),
        None => {}
    }
}

fn empty_bin() {
    let mut info = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe { _ = SHQueryRecycleBinW(None, &mut info) };
    let (count, size) = (info.i64NumItems, info.i64Size);
    if count == 0 {
        message(None, "The Recycle Bin is empty.", MB_TOPMOST);
        return;
    }
    let q = format!(
        "The Recycle Bin holds {count} items, {}.\n\nDelete them for good? To restore something instead, choose No and start Windows Explorer.",
        crate::core::human_size(size as u64)
    );
    if message(None, &q, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST) == IDYES {
        unsafe { _ = SHEmptyRecycleBinW(None, None, SHERB_NOCONFIRMATION) };
        load();
    }
}

fn owner() -> HWND {
    hwnd(with(|d| raw(d.hwnd)))
}

fn paste() {
    let Some(to) = folders().into_iter().next() else { return };
    paste_into(owner(), &to);
}

fn start_rename() {
    let one = with(|d| {
        let items = d.items.borrow();
        let mut chosen = items.iter().enumerate().filter(|(_, i)| i.selected && !i.bin);
        match (chosen.next(), chosen.next()) {
            (Some((n, i)), None) => Some((n, i.path.clone())),
            _ => None,
        }
    });
    let Some((n, path)) = one else { return };
    with(|d| unsafe {
        let c = cell(d, n);
        let s = |v| scale(d.hwnd, v);
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("EDIT"), None, WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE((ES_AUTOHSCROLL | ES_CENTER) as u32),
            c.left, c.top + s(60), c.right - c.left, s(22), Some(d.hwnd), None, Some(hinst()), None,
        )
        .unwrap_or_default();
        thread_local!(static FONT: Cell<HFONT> = const { Cell::new(HFONT(std::ptr::null_mut())) });
        if FONT.get().is_invalid() {
            FONT.set(make_font(d.hwnd, 12, 400));
        }
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(FONT.get().0 as usize)), None);
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        _ = SetWindowTextW(edit, w(&name).p());
        let stem = if path.is_dir() { name.len() } else { Path::new(&name).file_stem().map_or(0, |s| s.to_string_lossy().encode_utf16().count()) };
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(stem as isize)));
        _ = SetWindowSubclass(edit, Some(edit_proc), 1, 0);
        *d.editing.borrow_mut() = path;
        d.edit.set(edit);
        _ = SetFocus(Some(edit));
    });
}

fn end_rename(save: bool) {
    let (edit, path) = with(|d| (raw(d.edit.take()), d.editing.take()));
    if edit == 0 {
        return;
    }
    let new = window_text(hwnd(edit));
    unsafe { _ = DestroyWindow(hwnd(edit)) };
    if !save || new == path.file_name().unwrap_or_default().to_string_lossy() {
        return;
    }
    if let Some(p) = name_problem(&new) {
        message(None, p, MB_TOPMOST);
    } else {
        let to = path.with_file_name(&new);
        match unsafe { MoveFileW(w(&path).p(), w(&to).p()) } {
            std::result::Result::Ok(()) => undo::remember("Renamed", vec![Step::Moved(path, to)]),
            Err(e) => _ = message(None, &format!("Can't rename: {}", e.message()), MB_TOPMOST),
        }
    }
}

extern "system" fn edit_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    match (m, wp.0 as u16) {
        (WM_KEYDOWN, 13) => end_rename(true),
        (WM_KEYDOWN, 27) => end_rename(false),
        (WM_CHAR, 13 | 27) => {}
        (WM_KILLFOCUS, _) => end_rename(true),
        _ => return unsafe { DefSubclassProc(h, m, wp, lp) },
    }
    LRESULT(0)
}

fn context_menu(at: POINT) {
    let h = owner();
    let files = selection();
    let bin = with(|d| d.items.borrow().iter().any(|i| i.selected && i.bin));
    let mut items: Vec<(usize, &str)> = Vec::new();
    if bin && files.is_empty() {
        items.push((1, "Empty Recycle Bin\u{2026}"));
    } else if files.is_empty() {
        items.extend([(2, "New folder"), (3, "Paste\tCtrl+V"), (8, "Undo\tCtrl+Z"), (4, "Refresh\tF5"), (0, ""), (5, "Open in Terminal"), (6, "ExplorerRust settings"), (0, ""), (7, "Start Windows Explorer")]);
    } else {
        items.extend([(10, "Open\tEnter"), (0, ""), (11, "Cut\tCtrl+X"), (12, "Copy\tCtrl+C"), (0, "")]);
        if files.len() == 1 {
            items.push((13, "Rename\tF2"));
        }
        items.extend([(14, "Delete\tDel"), (0, ""), (15, "More Windows options\u{2026}"), (16, "Properties")]);
    }
    let folder = folders().into_iter().next().unwrap_or_default();
    match popup(h, at, &items) {
        1 => empty_bin(),
        2 => {
            let new = folder.join(unique_name("New folder", |n| folder.join(n).exists()));
            if std::fs::create_dir(&new).is_ok() {
                undo::remember("Created", vec![Step::Created(new)]);
            }
        }
        8 => _ = undo::undo(h),
        3 => paste(),
        4 => load(),
        5 => open_terminal(&folder),
        6 => crate::settings_ui::show(),
        7 => crate::launch::start_explorer(),
        10 => files.iter().take(15).for_each(|p| if p.is_dir() { open_file_manager(Some(p)) } else { open(p, "", p.parent()) }),
        11 => _ = clipboard_set(h, &files, true),
        12 => _ = clipboard_set(h, &files, false),
        13 => start_rename(),
        14 => run_op(raw(h), Op::Recycle, files, None),
        15 => _ = shell_menu(h, &files, at, |m| with(|d| *d.menu.borrow_mut() = m)),
        16 => show_properties(h, &files),
        _ => {}
    }
}

fn draw(d: &Desktop, dc: HDC, r: RECT) {
    let s = |v| scale(d.hwnd, v);
    unsafe {
        let mem = CreateCompatibleDC(Some(dc));
        let old = SelectObject(mem, d.wallpaper.get().into());
        _ = BitBlt(dc, 0, 0, r.right, r.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        _ = DeleteDC(mem);
    }
    let font = make_font(d.hwnd, 12, 400);
    for (n, i) in d.items.borrow().iter().enumerate() {
        let c = cell(d, n);
        if i.selected {
            shade(dc, &RECT { left: c.left + s(2), top: c.top, right: c.right - s(2), bottom: c.bottom - s(4) }, accent(), 110);
        }
        let size = s(ICON_SIZE);
        let x = (c.left + c.right - size) / 2;
        if !i.icon.is_invalid() {
            draw_bitmap(dc, i.icon, x, c.top + s(6), size);
        }
        // Labels sit on any wallpaper, so they get a dark edge.
        let label = rect(c.left + s(3), c.top + s(58), c.right - c.left - s(6), s(34));
        for (dx, dy, color) in [(1, 1, rgb(0, 0, 0)), (-1, 0, rgb(0, 0, 0)), (0, 0, rgb(255, 255, 255))] {
            let mut b: Vec<u16> = i.name.encode_utf16().collect();
            let mut l = RECT { left: label.left + dx, top: label.top + dy, right: label.right + dx, bottom: label.bottom + dy };
            unsafe {
                let old = SelectObject(dc, font.into());
                SetTextColor(dc, color);
                SetBkMode(dc, TRANSPARENT);
                DrawTextW(dc, &mut b, &mut l, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL | DT_END_ELLIPSIS);
                SelectObject(dc, old);
            }
        }
    }
    unsafe { _ = DeleteObject(font.into()) };
    if let (Some(a), Some(b)) = (d.press.get(), d.band.get()) {
        shade(dc, &corners(a, b), accent(), 90);
    }
}

fn corners(a: POINT, b: POINT) -> RECT {
    RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) }
}

fn key(k: VIRTUAL_KEY) {
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let ctrl = down(VK_CONTROL);
    let h = owner();
    let go = |by: isize| {
        with(|d| {
            let n = d.items.borrow().len();
            if n > 0 {
                select_only(d, Some(d.focus.get().map_or(0, |f| f.saturating_add_signed(by).min(n - 1))));
            }
        })
    };
    let rows = with(|d| (1..d.items.borrow().len()).find(|i| cell(d, *i).left != cell(d, 0).left).unwrap_or(1)) as isize;
    match k {
        VK_DOWN => go(1),
        VK_UP => go(-1),
        VK_RIGHT => go(rows),
        VK_LEFT => go(-rows),
        VK_RETURN => {
            let chosen: Vec<usize> = with(|d| d.items.borrow().iter().enumerate().filter(|i| i.1.selected).map(|i| i.0).take(15).collect());
            chosen.into_iter().for_each(open_item);
        }
        VK_F2 => start_rename(),
        VK_F5 => load(),
        VK_DELETE => {
            let v = selection();
            if !v.is_empty() {
                run_op(raw(h), if down(VK_SHIFT) { Op::DeleteForever } else { Op::Recycle }, v, None);
            }
        }
        VK_C | VK_X if ctrl => {
            let v = selection();
            if !v.is_empty() {
                clipboard_set(h, &v, k == VK_X);
            }
        }
        VK_V if ctrl => paste(),
        VK_Z if ctrl => _ = undo::undo(h),
        VK_A if ctrl => with(|d| {
            d.items.borrow_mut().iter_mut().for_each(|i| i.selected = !i.bin);
            redraw(h);
        }),
        _ => {}
    }
}

/// Settings that this window shows have changed.
pub fn refresh() {
    if visible() {
        load();
    }
}

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if D.with(|d| d.get().is_none()) {
            return DefWindowProcW(h, m, wp, lp);
        }
        if matches!(m, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
            if let Some(menu) = with(|d| d.menu.borrow().clone()) {
                let mut r = LRESULT(0);
                if menu.HandleMenuMsg2(m, wp, lp, Some(&mut r)).is_ok() {
                    return r;
                }
            }
        }
        let at = POINT { x: lo(lp.0), y: hi(lp.0) };
        match m {
            WM_PAINT => with(|d| paint(h, |dc, r| draw(d, dc, r))),
            WM_ERASEBKGND => return LRESULT(1),
            WM_WINDOWPOSCHANGING => {
                // Stays behind every other window, even while it has the focus.
                let p = &mut *(lp.0 as *mut WINDOWPOS);
                p.hwndInsertAfter = HWND_BOTTOM;
                p.flags &= !SWP_NOZORDER;
            }
            WM_LBUTTONDOWN => {
                _ = SetFocus(Some(h));
                with(|d| {
                    let hit = item_at(d, at.x, at.y);
                    let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                    match hit {
                        Some(i) if ctrl => {
                            let v = &mut d.items.borrow_mut()[i];
                            v.selected = !v.selected;
                            d.focus.set(Some(i));
                        }
                        Some(i) if d.items.borrow()[i].selected => d.focus.set(Some(i)),
                        _ => select_only(d, hit),
                    }
                    d.press.set(Some(at));
                    d.band.set(None);
                    redraw(h);
                });
                SetCapture(h);
            }
            WM_MOUSEMOVE => {
                let Some(from) = with(|d| d.press.get()) else { return LRESULT(0) };
                let far = (at.x - from.x).abs().max((at.y - from.y).abs()) > GetSystemMetrics(SM_CXDRAG).max(4);
                if with(|d| d.band.get().is_some() || (far && item_at(d, from.x, from.y).is_none())) {
                    with(|d| {
                        d.band.set(Some(at));
                        let b = corners(from, at);
                        let hits: Vec<bool> = (0..d.items.borrow().len())
                            .map(|i| {
                                let c = cell(d, i);
                                c.left < b.right && c.right > b.left && c.top < b.bottom && c.bottom > b.top
                            })
                            .collect();
                        d.items.borrow_mut().iter_mut().zip(hits).for_each(|(i, s)| i.selected = s);
                        redraw(h);
                    });
                } else if far {
                    let v = selection();
                    with(|d| d.press.set(None));
                    _ = ReleaseCapture();
                    if !v.is_empty() {
                        drag_out(h, &v);
                    }
                }
            }
            WM_LBUTTONUP => {
                _ = ReleaseCapture();
                with(|d| {
                    let banded = d.band.take().is_some();
                    let from = d.press.take();
                    if let (false, Some(p)) = (banded, from) {
                        if GetKeyState(VK_CONTROL.0 as i32) >= 0 {
                            select_only(d, item_at(d, p.x, p.y));
                        }
                    }
                    redraw(h);
                });
            }
            WM_LBUTTONDBLCLK => {
                if let Some(i) = with(|d| item_at(d, at.x, at.y)) {
                    open_item(i);
                }
            }
            WM_RBUTTONUP => {
                with(|d| {
                    let hit = item_at(d, at.x, at.y);
                    if !hit.is_some_and(|i| d.items.borrow()[i].selected) {
                        select_only(d, hit);
                    }
                });
                let mut p = at;
                _ = ClientToScreen(h, &mut p);
                context_menu(p);
            }
            WM_KEYDOWN => key(VIRTUAL_KEY(wp.0 as u16)),
            ITEMS => {
                let v = *Box::from_raw(lp.0 as *mut Vec<Item>);
                with(|d| {
                    if wp.0 as u64 != d.newest.load(Relaxed) {
                        return;
                    }
                    // Keep the selection and the icons already drawn, so nothing blinks.
                    let mut v = v;
                    for o in d.items.borrow_mut().iter_mut() {
                        if let Some(n) = v.iter_mut().find(|n| n.path == o.path) {
                            n.selected = o.selected;
                            n.icon = std::mem::take(&mut o.icon);
                        }
                    }
                    let old = d.items.replace(v);
                    d.focus.set(None);
                    drop(old);
                    redraw(h);
                });
            }
            ICON => with(|d| {
                let b = HBITMAP(lp.0 as *mut _);
                let mut items = d.items.borrow_mut();
                match items.get_mut(wp.0 & 0xffff_ffff) {
                    Some(i) if (wp.0 >> 32) as u64 == d.newest.load(Relaxed) => {
                        let old = std::mem::replace(&mut i.icon, b);
                        if !old.is_invalid() {
                            _ = DeleteObject(old.into());
                        }
                        redraw(h);
                    }
                    _ => _ = DeleteObject(b.into()),
                }
            }),
            CHANGED => _ = SetTimer(Some(h), RELOAD_TIMER, 400, None),
            WM_TIMER => {
                _ = KillTimer(Some(h), RELOAD_TIMER);
                if visible() {
                    load();
                }
            }
            crate::files::OP_DONE => {
                if wp.0 != 0 {
                    message(None, &format!("Windows could not finish that (error {}).", wp.0), MB_ICONWARNING | MB_TOPMOST);
                }
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_DPICHANGED if visible() => cover(),
            WM_CLOSE => {}
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
