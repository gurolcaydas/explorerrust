//! Finds installed apps and keeps a list of file names for instant search.

use crate::core::{fold, FileIndex, NO_PARENT};
use crate::util::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Storage::EnhancedStorage::{PKEY_Link_Arguments, PKEY_Link_TargetParsingPath};
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;

#[derive(Clone)]
pub struct App {
    pub name: String,
    pub folded: String,
    /// Something the shell can both open and draw an icon for.
    pub target: String,
    /// Its Start menu shortcut, when exactly one has this name.
    pub shortcut: Option<String>,
    /// The program file and arguments behind it. Store apps have none.
    pub program: Option<(String, String)>,
}

/// Apps from the Start menu, including Store apps, in name order.
pub fn find_apps() -> Vec<App> {
    let shortcuts = start_menu_shortcuts();
    let mut v = apps_folder().unwrap_or_default();
    if v.is_empty() {
        v = shortcuts;
    } else {
        for a in v.iter_mut().filter(|a| a.program.is_some()) {
            let mut same = shortcuts.iter().filter(|s| s.folded == a.folded);
            if let (Some(s), None) = (same.next(), same.next()) {
                a.shortcut = Some(s.target.clone());
            }
        }
    }
    v.sort_by(|a, b| crate::core::natural_cmp(&a.name, &b.name));
    v.dedup_by(|a, b| a.name == b.name && a.target == b.target);
    v
}

fn take(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn apps_folder() -> Result<Vec<App>> {
    let mut out = Vec::new();
    unsafe {
        let folder: IShellItem = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut one = [None];
            if items.Next(&mut one, None).is_err() {
                break;
            }
            let Some(item) = one[0].take() else { break };
            let (Ok(name), Ok(id)) =
                (item.GetDisplayName(SIGDN_NORMALDISPLAY), item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING))
            else {
                continue;
            };
            let name = take(name);
            let program = item.cast::<IShellItem2>().ok().and_then(|i| {
                let exe = take(i.GetString(&PKEY_Link_TargetParsingPath).ok()?);
                let args = i.GetString(&PKEY_Link_Arguments).map(take).unwrap_or_default();
                Path::new(&exe).is_file().then_some((exe, args))
            });
            let target = format!("shell:AppsFolder\\{}", take(id));
            out.push(App { folded: fold(&name), name, target, shortcut: None, program });
        }
    }
    Ok(out)
}

fn start_menu_shortcuts() -> Vec<App> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> =
        [&FOLDERID_Programs, &FOLDERID_CommonPrograms].into_iter().filter_map(known_folder).collect();
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk") || x.eq_ignore_ascii_case("url")) {
                let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                let target = p.to_string_lossy().into_owned();
                out.push(App { folded: fold(&name), name, shortcut: Some(target.clone()), target, program: None });
            }
        }
    }
    out
}

pub static FILES: RwLock<Option<FileIndex>> = RwLock::new(None);
static BUILDING: AtomicBool = AtomicBool::new(false);
static FINISHED: Mutex<Option<Instant>> = Mutex::new(None);
const REFRESH_AFTER: Duration = Duration::from_secs(180);
const MAX_ITEMS: usize = 3_000_000;
const DRIVE_FIXED: u32 = 3;

pub fn building() -> bool {
    BUILDING.load(Relaxed)
}
pub fn count() -> usize {
    FILES.read().unwrap().as_ref().map_or(0, |f| f.len())
}

/// Starts a background scan unless one is running or the last one is recent.
pub fn refresh(done: impl Fn() + Send + 'static) {
    if FINISHED.lock().unwrap().is_some_and(|t| t.elapsed() < REFRESH_AFTER) || BUILDING.swap(true, Relaxed) {
        return;
    }
    std::thread::spawn(move || {
        unsafe { _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        let first = FILES.read().unwrap().is_none();
        if first {
            // Fill the shared list as we go, so early searches already find something.
            *FILES.write().unwrap() = Some(FileIndex::default());
            scan(|f| f(FILES.write().unwrap().as_mut().unwrap()));
        } else {
            let mut fresh = FileIndex::default();
            scan(|f| f(&mut fresh));
            *FILES.write().unwrap() = Some(fresh);
        }
        *FINISHED.lock().unwrap() = Some(Instant::now());
        BUILDING.store(false, Relaxed);
        done();
    });
}

fn scan(mut with: impl FnMut(&mut dyn FnMut(&mut FileIndex))) {
    let home = known_folder(&FOLDERID_Profile);
    let mut roots: Vec<PathBuf> = home.iter().cloned().collect();
    roots.extend(drives().into_iter().filter(|d| d.1 == DRIVE_FIXED).map(|d| d.0));
    for root in roots {
        let Some(name) = root.to_str() else { continue };
        let is_drive = root.parent().is_none();
        let mut id = 0;
        with(&mut |ix| id = ix.add(NO_PARENT, name, true));
        let mut stack = vec![(root.clone(), id)];
        while let Some((dir, id)) = stack.pop() {
            let found = list(&dir, is_drive && dir == root, home.as_deref().filter(|_| is_drive));
            let mut full = false;
            with(&mut |ix| {
                for (name, enter) in &found {
                    let child = ix.add(id, name, enter.is_some());
                    if *enter == Some(true) {
                        stack.push((dir.join(name), child));
                    }
                }
                full = ix.len() >= MAX_ITEMS;
            });
            if full {
                return;
            }
        }
    }
}

/// Names in a folder. Some(true) is a folder to look inside, Some(false) one to list only.
fn list(dir: &Path, drive_root: bool, skip: Option<&Path>) -> Vec<(String, Option<bool>)> {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 2;
    const REPARSE: u32 = 0x400;
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let Ok(m) = e.metadata() else { continue };
        if m.file_attributes() & HIDDEN != 0 {
            continue;
        }
        if !m.is_dir() {
            out.push((name, None));
            continue;
        }
        let system = drive_root
            && ["Windows", "Program Files", "Program Files (x86)", "ProgramData"].iter().any(|s| name.eq_ignore_ascii_case(s));
        if system || skip.is_some_and(|s| s == e.path()) {
            continue;
        }
        // Links can loop, so list them but don't follow them. OneDrive folders are also
        // reparse points but are not links, and those are followed.
        let link = m.file_attributes() & REPARSE != 0 && e.file_type().is_ok_and(|t| t.is_symlink());
        let enter = !link && name != "node_modules" && !name.starts_with('.');
        out.push((name, Some(enter)));
    }
    out
}
