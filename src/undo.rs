//! Remembers what was done to files, so Ctrl+Z can take it back. Nothing is ever replaced or
//! deleted for good on the way back: copies go to the Recycle Bin.

use crate::files::OP_DONE;
use crate::logic::parse_bin_info;
use crate::longops::move_one;
use crate::util::*;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Something moved from the first place to the second.
    Moved(PathBuf, PathBuf),
    /// An item in the Recycle Bin: its old place, its place now, and the bin's note about it.
    Binned(PathBuf, PathBuf, PathBuf),
    Created(PathBuf),
    /// Several files renamed together, old and new.
    Renamed(Vec<(PathBuf, PathBuf)>),
}

struct Entry {
    label: String,
    steps: Vec<Step>,
}
static LOG: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

pub fn remember(verb: &str, steps: Vec<Step>) {
    if steps.is_empty() {
        return;
    }
    let n = steps.iter().map(|s| if let Step::Renamed(v) = s { v.len() } else { 1 }).sum::<usize>();
    let mut log = LOG.lock().unwrap();
    log.push(Entry { label: format!("{verb} {n} {}", if n == 1 { "item" } else { "items" }), steps });
    if log.len() > 50 {
        log.remove(0);
    }
}

pub fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// Renames without ever replacing anything. On trouble the finished part is put back.
pub fn rename_all(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    let olds: std::collections::HashSet<String> = pairs.iter().map(|p| lower(&p.0)).collect();
    let tangled = pairs.iter().any(|(a, b)| lower(a) != lower(b) && olds.contains(&lower(b)));
    // When names trade places, everything steps aside first.
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    if tangled {
        let aside = |i: usize, p: &Path| p.with_file_name(format!("~rename-{}-{i}", std::process::id()));
        moves.extend(pairs.iter().enumerate().map(|(i, (a, _))| (a.clone(), aside(i, a))));
        moves.extend(pairs.iter().enumerate().map(|(i, (a, b))| (aside(i, a), b.clone())));
    } else {
        moves.extend_from_slice(pairs);
    }
    let go = |a: &Path, b: &Path| unsafe { MoveFileExW(w(long(a)).p(), w(long(b)).p(), MOVE_FILE_FLAGS(0)) };
    for (i, (a, b)) in moves.iter().enumerate() {
        if let Err(e) = go(a, b) {
            for (a, b) in moves[..i].iter().rev() {
                _ = go(b, a);
            }
            let name = a.file_name().unwrap_or_default().to_string_lossy();
            return Err(format!("{name}: {}", e.message()));
        }
    }
    Ok(())
}

pub fn now() -> u64 {
    let t = unsafe { GetSystemTimeAsFileTime() };
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}

/// Finds files that were just sent to the Recycle Bin, by the notes it keeps next to them.
pub fn find_in_bin(gone: &[PathBuf], since: u64) -> Vec<Step> {
    // Every disk has its own bin.
    let disks: std::collections::BTreeSet<&Path> = gone.iter().filter_map(|p| p.ancestors().last()).collect();
    disks.into_iter().flat_map(|d| find_notes(&d.join("$Recycle.Bin"), gone, since)).collect()
}

fn find_notes(bin: &Path, gone: &[PathBuf], since: u64) -> Vec<Step> {
    use std::os::windows::fs::MetadataExt;
    let since = since.saturating_sub(20_000_000); // two seconds, for disks with coarse clocks
    let mut wanted: std::collections::HashMap<String, &PathBuf> = gone.iter().map(|p| (p.to_string_lossy().to_lowercase(), p)).collect();
    let mut out = Vec::new();
    // Each person has a folder of their own in there; the others can't be read.
    for dir in fs::read_dir(bin).into_iter().flatten().flatten() {
        for e in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix("$I") else { continue };
            if e.metadata().map_or(true, |m| m.last_write_time() < since) {
                continue;
            }
            let Some((from, when)) = fs::read(e.path()).ok().and_then(|b| parse_bin_info(&b)) else { continue };
            let item = dir.path().join(format!("$R{rest}"));
            if when >= since && exists(&item) {
                if let Some(p) = wanted.remove(&from.to_lowercase()) {
                    out.push(Step::Binned(p.clone(), item, e.path()));
                }
            }
        }
    }
    out
}

fn back(from: &Path, to: &Path) -> Result<(), String> {
    let name = from.file_name().unwrap_or_default().to_string_lossy();
    if !exists(to) {
        Err(format!("{name} is no longer where it was put."))
    } else if exists(from) {
        Err(format!("{name}: something else has that name now."))
    } else if !from.parent().is_some_and(Path::is_dir) {
        Err(format!("{name}: its old folder is gone."))
    } else {
        move_one(to, from).map_err(|e| format!("{name}: {e}"))
    }
}

fn to_bin(window: HWND, p: &Path) -> Result<(), String> {
    if !exists(p) {
        return Ok(());
    }
    let from: Vec<u16> = p.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut f = SHFILEOPSTRUCTW {
        hwnd: window, wFunc: FO_DELETE, pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_WANTNUKEWARNING | FOF_NOCONFIRMATION).0 as u16, ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut f) };
    if r != 0 || exists(p) {
        return Err(format!("{} could not be removed.", p.file_name().unwrap_or_default().to_string_lossy()));
    }
    Ok(())
}

fn take_back(window: HWND, s: &Step) -> Result<(), String> {
    match s {
        Step::Moved(from, to) => back(from, to),
        Step::Binned(from, item, note) => back(from, item).map(|_| _ = fs::remove_file(note)),
        Step::Created(p) => to_bin(window, p),
        Step::Renamed(v) => rename_all(&v.iter().map(|(a, b)| (b.clone(), a.clone())).collect::<Vec<_>>()),
    }
}

/// Takes the last change back in the background. Returns what it was, or None when there is nothing left.
pub fn undo(window: HWND) -> Option<String> {
    let e = LOG.lock().unwrap().pop()?;
    let label = e.label.clone();
    let h = raw(window);
    std::thread::spawn(move || {
        let _com = Com::new();
        let (mut left, mut trouble) = (Vec::new(), Vec::new());
        for s in e.steps.iter().rev() {
            if let Err(t) = take_back(hwnd(h), s) {
                left.insert(0, s.clone());
                trouble.push(t);
            }
        }
        if !trouble.is_empty() {
            // What could not be taken back stays on the list for another try.
            LOG.lock().unwrap().push(Entry { label: e.label, steps: left });
            let more = if trouble.len() > 8 { format!("\n\u{2026} and {} more", trouble.len() - 8) } else { String::new() };
            trouble.truncate(8);
            message(Some(hwnd(h)), &format!("Not everything could be undone.\n\n{}{more}", trouble.join("\n")), MB_ICONWARNING);
        }
        unsafe { _ = PostMessageW(Some(hwnd(h)), OP_DONE, WPARAM(0), LPARAM(0)) };
    });
    Some(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("explorer-rust-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn renames_can_trade_places_and_come_back() {
        let d = folder("rename");
        let p = |n: &str| d.join(n);
        fs::write(p("a"), "A").unwrap();
        fs::write(p("b"), "B").unwrap();
        let swap = vec![(p("a"), p("b")), (p("b"), p("a"))];
        rename_all(&swap).unwrap();
        assert_eq!(fs::read_to_string(p("a")).unwrap(), "B");
        take_back(HWND::default(), &Step::Renamed(swap)).unwrap();
        assert_eq!(fs::read_to_string(p("a")).unwrap(), "A");
        // The second target is taken, so the first rename is put back as well.
        fs::write(p("c"), "C").unwrap();
        assert!(rename_all(&[(p("a"), p("x")), (p("b"), p("c"))]).is_err());
        assert!(exists(&p("a")) && !exists(&p("x")) && fs::read_to_string(p("c")).unwrap() == "C");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn restores_from_the_bin_without_replacing() {
        let d = folder("bin");
        let old = d.join("Not.txt");
        let bin = d.join("bin").join("S-1-5-21");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("$RABC.txt"), "text").unwrap();
        let mut note = [2u64, 4, now()].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        note.extend((old.as_os_str().encode_wide().count() as u32 + 1).to_le_bytes());
        note.extend(old.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes));
        fs::write(bin.join("$IABC.txt"), note).unwrap();
        let found = find_notes(&d.join("bin"), std::slice::from_ref(&old), now());
        assert_eq!(found.len(), 1);
        fs::write(&old, "newer").unwrap();
        assert!(take_back(HWND::default(), &found[0]).is_err());
        assert_eq!(fs::read_to_string(&old).unwrap(), "newer");
        fs::remove_file(&old).unwrap();
        take_back(HWND::default(), &found[0]).unwrap();
        assert_eq!(fs::read_to_string(&old).unwrap(), "text");
        assert!(!exists(&bin.join("$IABC.txt")));
        fs::remove_dir_all(&d).unwrap();
    }
}
