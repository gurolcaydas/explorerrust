//! Copy, move and delete for paths beyond the 259 characters that Windows' own file dialogs handle.
//! Nothing here ever replaces an existing file.

use crate::shellops::{copy_names, Op};
use crate::undo::Step;
use crate::util::*;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Folders hit their limit a little before files do.
const LIMIT: usize = 247;

fn length(p: &Path) -> usize {
    p.as_os_str().encode_wide().count()
}

/// Length of the longest path in a tree, without following links.
fn longest(p: &Path) -> usize {
    let mut most = length(p);
    let is_dir = fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if is_dir {
        for e in fs::read_dir(p).into_iter().flatten().flatten() {
            most = most.max(match e.file_type() {
                Ok(t) if t.is_dir() => longest(&e.path()),
                _ => length(&e.path()),
            });
        }
    }
    most
}

/// Whether this job touches a path that is too long for Windows' own file operations.
pub fn needed(from: &[PathBuf], to: Option<&Path>) -> bool {
    from.iter().any(|p| {
        let most = longest(p);
        let parent = p.parent().map_or(0, length);
        most > LIMIT || to.is_some_and(|t| length(t) + most.saturating_sub(parent) + 8 > LIMIT)
    })
}

/// Copies a file or a whole folder to a name that isn't taken. Returns how many links were left out.
fn copy_tree(from: &Path, to: &Path) -> io::Result<usize> {
    let kind = fs::symlink_metadata(from)?.file_type();
    if kind.is_symlink() {
        return Ok(1);
    }
    if !kind.is_dir() {
        fs::copy(from, to)?;
        return Ok(0);
    }
    fs::create_dir(to)?;
    let mut links = 0;
    for e in fs::read_dir(from)? {
        let e = e?;
        links += copy_tree(&e.path(), &to.join(e.file_name()))?;
    }
    Ok(links)
}

fn remove(p: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(p)?.file_type();
    if kind.is_dir() {
        fs::remove_dir_all(p) // doesn't follow links
    } else {
        fs::remove_file(p).or_else(|_| fs::remove_dir(p)) // a link to a folder goes as a folder
    }
}

pub fn move_one(from: &Path, to: &Path) -> Result<(), String> {
    match unsafe { MoveFileExW(w(long(from)).p(), w(long(to)).p(), MOVE_FILE_FLAGS(0)) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_NOT_SAME_DEVICE.to_hresult() => {
            // The originals go only once everything has arrived.
            match copy_tree(from, to).map_err(|e| e.to_string())? {
                0 => remove(from).map_err(|e| format!("Copied, but the original could not be removed: {e}")),
                n => Err(format!("Copied without {n} link(s), so the original was kept.")),
            }
        }
        Err(e) => Err(e.message().to_string()),
    }
}

/// Does the whole job. The error is a sentence for the person.
pub fn run(window: HWND, op: Op, from: &[PathBuf], to: Option<&Path>, steps: &mut Vec<Step>) -> Result<(), String> {
    if matches!(op, Op::Recycle | Op::DeleteForever) {
        let n = from.len();
        let why = if op == Op::Recycle { "Some of these paths are too long for the Recycle Bin.\n\n" } else { "" };
        let q = format!("{why}Delete {n} {} for good?", if n == 1 { "item" } else { "items" });
        if message(Some(window), &q, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
            return Ok(());
        }
    }
    work(op, from, to, steps)
}

fn work(op: Op, from: &[PathBuf], to: Option<&Path>, steps: &mut Vec<Step>) -> Result<(), String> {
    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    for p in from {
        let r = match (op, to) {
            (Op::Recycle | Op::DeleteForever, _) => remove(p).map_err(|e| e.to_string()),
            (_, None) => return Ok(()),
            (_, Some(dir)) if dir.starts_with(p) => Err("A folder can't go inside itself.".into()),
            (_, Some(dir)) => {
                let plain = dir.join(p.file_name().unwrap_or_default());
                let target = if fs::symlink_metadata(&plain).is_ok() {
                    copy_names(std::slice::from_ref(p), dir).remove(0)
                } else {
                    plain
                };
                if op == Op::Move {
                    move_one(p, &target).inspect(|_| steps.push(Step::Moved(p.clone(), target.clone())))
                } else {
                    steps.push(Step::Created(target.clone()));
                    copy_tree(p, &target).map_err(|e| e.to_string()).and_then(|n| match n {
                        0 => Ok(()),
                        n => Err(format!("{n} link(s) were left out of the copy.")),
                    })
                }
            }
        };
        r.map_err(|e| format!("{}\n\n{e}", name(p)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_paths_copy_move_delete() {
        let root = std::env::temp_dir().join(format!("explorer-rust-long-{}", std::process::id()));
        _ = fs::remove_dir_all(&root);
        let mut deep = root.join("from");
        for i in 0..8 {
            deep = deep.join(format!("{i}{}", "x".repeat(45)));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("file.txt"), "hello").unwrap();
        let (from, to) = (root.join("from"), root.join("to"));
        fs::create_dir(&to).unwrap();
        assert!(needed(std::slice::from_ref(&from), Some(&to)));
        assert!(!needed(std::slice::from_ref(&to), None));

        let inside = |top: &Path| top.join(deep.strip_prefix(&from).unwrap()).join("file.txt");
        work(Op::Copy, std::slice::from_ref(&from), Some(&to), &mut Vec::new()).unwrap();
        assert_eq!(fs::read_to_string(inside(&to.join("from"))).unwrap(), "hello");
        // A second copy gets its own name instead of replacing the first.
        work(Op::Copy, std::slice::from_ref(&from), Some(&to), &mut Vec::new()).unwrap();
        assert!(inside(&to.join("from - Copy")).exists());
        // One long file on its own.
        work(Op::Move, &[deep.join("file.txt")], Some(&to), &mut Vec::new()).unwrap();
        assert!(to.join("file.txt").exists() && !deep.join("file.txt").exists());
        assert!(work(Op::Move, std::slice::from_ref(&from), Some(&deep), &mut Vec::new()).is_err());
        work(Op::DeleteForever, std::slice::from_ref(&from), None, &mut Vec::new()).unwrap();
        assert!(!from.exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
