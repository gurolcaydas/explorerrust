//! File operations, clipboard and menus that go through the Windows shell,
//! so they work together with Explorer and other programs.

use crate::files::OP_DONE;
use crate::launch::open;
use crate::undo::{self, Step};
use crate::util::*;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows::core::{s, w, Interface, Result, PCSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, IDropSource};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Op {
    Copy,
    /// Copy into the same folder, under a new name.
    Duplicate,
    Move,
    Recycle,
    DeleteForever,
}

/// Runs in the background. The window gets OP_DONE at the end.
pub fn run_op(window: isize, op: Op, from: Vec<PathBuf>, to: Option<PathBuf>) {
    std::thread::spawn(move || {
        let _com = Com::new();
        run_op_now(window, op, from, to);
    });
}

/// Uses Windows' own progress, conflict and confirmation dialogs, except for very long paths.
pub fn run_op_now(window: isize, op: Op, from: Vec<PathBuf>, to: Option<PathBuf>) {
    let done = |code: i32| unsafe { _ = PostMessageW(Some(hwnd(window)), OP_DONE, WPARAM(code as usize), LPARAM(0)) };
    if crate::longops::needed(&from, to.as_deref()) {
        let mut steps = Vec::new();
        let r = crate::longops::run(hwnd(window), op, &from, to.as_deref(), &mut steps);
        undo::remember(verb(op), steps);
        if let Err(e) = r {
            message(Some(hwnd(window)), &e, MB_ICONWARNING);
        }
        return done(0);
    }
    let list = |v: &[PathBuf]| -> Vec<u16> {
        v.iter().flat_map(|p| p.as_os_str().encode_wide().chain([0])).chain([0]).collect()
    };
    let to = match (op, &to) {
        (Op::Duplicate, Some(dir)) => copy_names(&from, dir),
        _ => to.into_iter().collect(),
    };
    // Where everything should end up, leaving out names that are taken: what Windows does with
    // those depends on the answer the person gives, so they can't be taken back safely.
    let started = undo::now();
    let expected: Vec<(PathBuf, PathBuf)> = match op {
        Op::Duplicate => from.iter().cloned().zip(to.iter().cloned()).collect(),
        _ => from.iter().flat_map(|p| to.first().map(|t| (p.clone(), t.join(p.file_name().unwrap_or_default())))).collect(),
    };
    let expected: Vec<_> = expected.into_iter().filter(|(_, t)| !undo::exists(t)).collect();
    let sources = from;
    let (from, to) = (list(&sources), list(&to));
    let (func, flags) = match op {
        Op::Copy => (FO_COPY, FOF_NOCONFIRMMKDIR),
        Op::Duplicate => (FO_COPY, FOF_NOCONFIRMMKDIR | FOF_MULTIDESTFILES),
        Op::Move => (FO_MOVE, FOF_NOCONFIRMMKDIR),
        // Warns first if something is too big for the Recycle Bin.
        Op::Recycle => (FO_DELETE, FOF_ALLOWUNDO | FOF_WANTNUKEWARNING),
        Op::DeleteForever => (FO_DELETE, FILEOPERATION_FLAGS(0)),
    };
    let mut f = SHFILEOPSTRUCTW {
        hwnd: hwnd(window),
        wFunc: func,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: if matches!(op, Op::Recycle | Op::DeleteForever) { PCWSTR::null() } else { PCWSTR(to.as_ptr()) },
        fFlags: flags.0 as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut f) };
    let steps = match op {
        Op::DeleteForever => Vec::new(),
        Op::Recycle => {
            let gone: Vec<PathBuf> = sources.into_iter().filter(|p| !undo::exists(p)).collect();
            undo::find_in_bin(&gone, started)
        }
        Op::Move => expected.into_iter().filter(|(f, t)| undo::exists(t) && !undo::exists(f)).map(|(f, t)| Step::Moved(f, t)).collect(),
        _ => expected.into_iter().filter(|(_, t)| undo::exists(t)).map(|(_, t)| Step::Created(t)).collect(),
    };
    undo::remember(verb(op), steps);
    // 1223 and 0x75 both mean the person pressed Cancel.
    let code = if f.fAnyOperationsAborted.as_bool() || r == 1223 || r == 0x75 { 0 } else { r };
    done(code);
}

fn verb(op: Op) -> &'static str {
    match op {
        Op::Copy | Op::Duplicate => "Copied",
        Op::Move => "Moved",
        _ => "Deleted",
    }
}

/// "photo.jpg" becomes "photo - Copy.jpg", then "photo - Copy (2).jpg".
pub fn copy_names(from: &[PathBuf], dir: &Path) -> Vec<PathBuf> {
    from.iter()
        .map(|p| {
            let ext = p.extension().filter(|_| !p.is_dir()).map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            let base = format!("{} - Copy", name.strip_suffix(&*ext).unwrap_or(&name));
            let free = crate::core::unique_name(&base, |n| dir.join(format!("{n}{ext}")).exists());
            dir.join(format!("{free}{ext}"))
        })
        .collect()
}

// ---- Clipboard ----

struct Clipboard;
impl Clipboard {
    fn open(h: HWND) -> Option<Clipboard> {
        // Other programs hold it for a moment now and then.
        for _ in 0..10 {
            if unsafe { OpenClipboard(Some(h)) }.is_ok() {
                return Some(Clipboard);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        None
    }
    fn put(&self, format: u32, bytes: &[u8]) -> bool {
        unsafe {
            let Ok(m) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else { return false };
            let p = GlobalLock(m) as *mut u8;
            if p.is_null() {
                return false;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            _ = GlobalUnlock(m);
            SetClipboardData(format, Some(HANDLE(m.0))).is_ok()
        }
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe { _ = CloseClipboard() }
    }
}

fn drop_effect_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}
fn wide_bytes(v: impl Iterator<Item = u16>) -> Vec<u8> {
    v.flat_map(u16::to_le_bytes).collect()
}

/// Puts files on the clipboard in the format Explorer uses.
pub fn clipboard_set(h: HWND, files: &[PathBuf], cut: bool) -> bool {
    let Some(c) = Clipboard::open(h) else { return false };
    // DROPFILES header: offset of the list, a point, a flag, then "names are UTF-16".
    let mut b: Vec<u8> = [20u32, 0, 0, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
    b.extend(wide_bytes(files.iter().flat_map(|p| p.as_os_str().encode_wide().chain([0])).chain([0])));
    unsafe { _ = EmptyClipboard() };
    let effect: u32 = if cut { 2 } else { 5 };
    c.put(CF_HDROP.0 as u32, &b) && c.put(drop_effect_format(), &effect.to_le_bytes())
}

/// Files on the clipboard, and whether they were cut rather than copied.
pub fn clipboard_get(h: HWND) -> Option<(Vec<PathBuf>, bool)> {
    let _c = Clipboard::open(h)?;
    unsafe {
        let files = names(HDROP(GetClipboardData(CF_HDROP.0 as u32).ok()?.0));
        let mut cut = false;
        if let Ok(d) = GetClipboardData(drop_effect_format()) {
            let m = HGLOBAL(d.0);
            let p = GlobalLock(m) as *const u32;
            if !p.is_null() {
                cut = p.read_unaligned() & 2 != 0;
                _ = GlobalUnlock(m);
            }
        }
        (!files.is_empty()).then_some((files, cut))
    }
}

/// Pastes files into a folder. Returns a message when there is something to say.
pub fn paste_into(h: HWND, to: &Path) -> Option<&'static str> {
    let (v, cut) = clipboard_get(h)?;
    let same = v.iter().all(|p| p.parent() == Some(to));
    // One operation can't mix files from here with files from elsewhere.
    if !same && v.iter().any(|p| p.parent() == Some(to)) {
        return Some("Some of these files are already in this folder.");
    }
    if cut {
        if same {
            return None;
        }
        clipboard_clear(h);
    }
    run_op(raw(h), if cut { Op::Move } else if same { Op::Duplicate } else { Op::Copy }, v, Some(to.to_path_buf()));
    None
}

pub fn clipboard_clear(h: HWND) {
    if let Some(_c) = Clipboard::open(h) {
        unsafe { _ = EmptyClipboard() };
    }
}

pub fn clipboard_text(h: HWND, text: &str) {
    if let Some(c) = Clipboard::open(h) {
        unsafe { _ = EmptyClipboard() };
        c.put(CF_UNICODETEXT.0 as u32, &wide_bytes(text.encode_utf16().chain([0])));
    }
}

pub fn names(d: HDROP) -> Vec<PathBuf> {
    unsafe {
        (0..DragQueryFileW(d, u32::MAX, None))
            .map(|i| {
                let mut b = vec![0u16; DragQueryFileW(d, i, None) as usize + 1];
                let n = DragQueryFileW(d, i, Some(&mut b)) as usize;
                PathBuf::from(OsString::from_wide(&b[..n]))
            })
            .collect()
    }
}

// ---- Shell items ----

fn item_array(paths: &[PathBuf]) -> Result<IShellItemArray> {
    unsafe {
        let mut ids: Vec<*const ITEMIDLIST> = Vec::new();
        for p in paths {
            let mut id = std::ptr::null_mut();
            if SHParseDisplayName(w(p).p(), None, &mut id, 0, None).is_ok() {
                ids.push(id);
            }
        }
        let r = if ids.is_empty() { Err(E_INVALIDARG.into()) } else { SHCreateShellItemArrayFromIDLists(&ids) };
        for id in ids {
            CoTaskMemFree(Some(id as *const _));
        }
        r
    }
}

/// The same files as their folder describes them. Works for files from one folder.
fn folder_data(h: HWND, paths: &[PathBuf]) -> Result<IDataObject> {
    unsafe {
        let mut ids: Vec<*mut ITEMIDLIST> = Vec::new();
        for p in paths {
            let mut id = std::ptr::null_mut();
            if p.parent() == paths[0].parent() && SHParseDisplayName(w(p).p(), None, &mut id, 0, None).is_ok() {
                ids.push(id);
            }
        }
        let r = match ids.first() {
            Some(first) if ids.len() == paths.len() => SHBindToParent::<IShellFolder>(*first, None).and_then(|f| {
                let last: Vec<*const ITEMIDLIST> = ids.iter().map(|i| ILFindLastID(*i) as *const _).collect();
                f.GetUIObjectOf(h, &last, None)
            }),
            _ => Err(E_INVALIDARG.into()),
        };
        for id in ids {
            CoTaskMemFree(Some(id as *const _));
        }
        r
    }
}

thread_local!(static DRAGGING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

/// Whether the files being dragged over us are our own.
pub fn dragging() -> bool {
    DRAGGING.get()
}

/// Whoever receives the files does the moving. We never delete anything here, whatever they report.
pub fn drag_out(h: HWND, paths: &[PathBuf]) {
    DRAGGING.set(true);
    unsafe {
        if let Ok(d) = item_array(paths).and_then(|a| a.BindToHandler::<_, IDataObject>(None, &BHID_DataObject)).or_else(|_| folder_data(h, paths)) {
            let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
            let r = SHDoDragDrop(Some(h), &d, None, all);
            if r.is_err_and(|e| e.code() == E_INVALIDARG) {
                let source: IDropSource = crate::drop::Source.into();
                _ = SHDoDragDrop(Some(h), &d, &source, all);
            }
        }
    }
    DRAGGING.set(false);
}

pub fn show_properties(h: HWND, paths: &[PathBuf]) {
    unsafe {
        match paths {
            [] => {}
            [p] => _ = SHObjectProperties(Some(h), SHOP_FILEPATH, w(p).p(), None),
            many => {
                if let Ok(d) = item_array(many).and_then(|a| a.BindToHandler::<_, IDataObject>(None, &BHID_DataObject)) {
                    _ = SHMultiFileProperties(&d, 0);
                }
            }
        }
    }
}

/// The full classic Windows menu, including entries added by other programs.
pub fn shell_menu(h: HWND, paths: &[PathBuf], at: POINT, active: impl Fn(Option<IContextMenu3>)) -> Result<()> {
    unsafe {
        let menu: IContextMenu = item_array(paths)?.BindToHandler(None, &BHID_SFUIObject)?;
        let m = CreatePopupMenu()?;
        let r = menu.QueryContextMenu(m, 0, 1, 0x7fff, CMF_NORMAL).ok();
        if r.is_ok() {
            active(menu.cast().ok());
            let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, h, None).0;
            active(None);
            if id > 0 {
                let info = CMINVOKECOMMANDINFO {
                    cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                    hwnd: h,
                    lpVerb: PCSTR((id - 1) as usize as *const u8),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                };
                // The program behind the entry reports its own problems.
                _ = menu.InvokeCommand(&info);
            }
        }
        _ = DestroyMenu(m);
        r
    }
}

pub fn popup(h: HWND, at: POINT, items: &[(usize, &str)]) -> usize {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return 0 };
        for (id, label) in items {
            _ = if *id == 0 && !label.is_empty() {
                AppendMenuW(m, MF_STRING | MF_GRAYED, 0, w(label).p())
            } else if label.is_empty() { AppendMenuW(m, MF_SEPARATOR, 0, None) } else { AppendMenuW(m, MF_STRING, *id, w(label).p()) };
        }
        // Without this the menu would stay open after a click elsewhere.
        _ = SetForegroundWindow(h);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, h, None).0 as usize;
        _ = DestroyMenu(m);
        id
    }
}

pub fn expand_variables(s: &str) -> OsString {
    unsafe {
        let src = w(s);
        let mut b = vec![0u16; ExpandEnvironmentStringsW(src.p(), None) as usize + 1];
        let n = ExpandEnvironmentStringsW(src.p(), Some(&mut b)) as usize;
        OsString::from_wide(&b[..n.saturating_sub(1)])
    }
}

/// Windows Terminal when installed, otherwise a plain command prompt.
pub fn open_terminal(dir: &Path) {
    let terminal = std::env::var_os("LOCALAPPDATA").map(|l| Path::new(&l).join("Microsoft\\WindowsApps\\wt.exe"));
    match terminal.filter(|t| t.symlink_metadata().is_ok()) {
        Some(t) => open(t, "-d .", Some(dir)),
        None => open(system_tool("cmd.exe"), "", Some(dir)),
    }
}

/// Asks Windows to draw this program's menus dark. The call is not officially documented,
/// so a Windows version without it simply shows light menus.
pub fn dark_menus() {
    unsafe {
        let Ok(lib) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        // Wine answers for the number but has nothing behind it.
        let wine = GetModuleHandleW(w!("ntdll.dll")).is_ok_and(|n| GetProcAddress(n, s!("wine_get_version")).is_some());
        if let (false, Some(f)) = (wine, GetProcAddress(lib, PCSTR(135 as *const u8))) {
            let set_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            const FORCE_DARK: i32 = 2;
            set_mode(FORCE_DARK);
        }
    }
}
