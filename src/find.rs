//! Slow looks through many folders: text inside files, equal files, and folder sizes.
//! They never follow links and never open files that live only in the cloud.

use crate::core::{fold, text_of};
use crate::logic::{line_with, text_of_xml};
use crate::util::*;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, DirEntry, File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};

const HIDDEN: u32 = 2;
const CLOUD: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
/// Larger files are hardly ever something a person wrote.
const MOST: u64 = 20 << 20;
const PART: u64 = 64 << 10;

/// Visits every file below a folder until `go_on` says stop.
pub fn walk(roots: Vec<PathBuf>, hidden: bool, go_on: &dyn Fn() -> bool, visit: &mut dyn FnMut(&DirEntry, &Metadata)) {
    let mut stack = roots;
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(long(&dir)).into_iter().flatten().flatten() {
            if !go_on() {
                return;
            }
            let Ok(m) = e.metadata() else { continue };
            if m.file_type().is_symlink() || (!hidden && m.file_attributes() & HIDDEN != 0) {
                continue;
            }
            if m.is_dir() {
                stack.push(e.path());
            } else {
                visit(&e, &m);
            }
        }
    }
}

/// Everything in a folder, hidden files too, because they take space as well.
pub fn folder_size(dir: &Path, go_on: &dyn Fn() -> bool) -> u64 {
    let mut total = 0;
    walk(vec![dir.to_path_buf()], true, go_on, &mut |_, m| total += m.len());
    total
}

/// The line in a file that has the text, if any.
fn look_inside(p: &Path, size: u64, folded: &str) -> Option<String> {
    let ext = p.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let office = matches!(ext.as_str(), "docx" | "docm" | "xlsx" | "xlsm" | "pptx" | "pptm" | "odt" | "ods" | "odp");
    if size == 0 || size > MOST {
        return None;
    }
    let mut f = File::open(p).ok()?;
    if office {
        let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).ok()?;
        let wanted = |n: &str| {
            n.ends_with(".xml")
                && (n == "content.xml"
                    || n == "xl/sharedStrings.xml"
                    || ["word/document", "word/footnotes", "word/header", "word/footer", "word/comments", "xl/worksheets/sheet", "ppt/slides/slide", "ppt/notesSlides/"]
                        .iter()
                        .any(|s| n.starts_with(s)))
        };
        for i in 0..z.len() {
            let Ok(part) = z.by_index(i) else { continue };
            if part.name().is_ok_and(|n| wanted(&n)) {
                let mut xml = Vec::new();
                _ = part.take(4 * MOST).read_to_end(&mut xml);
                if let Some(l) = line_with(&text_of_xml(&String::from_utf8_lossy(&xml)), folded) {
                    return Some(l);
                }
            }
        }
        return None;
    }
    // Most files that aren't text show it at once.
    let mut b = Vec::new();
    f.by_ref().take(8 << 10).read_to_end(&mut b).ok()?;
    text_of(&b)?;
    f.read_to_end(&mut b).ok()?;
    line_with(&text_of(&b)?, folded)
}

/// Calls `hit` with each file that has the text, and the line it is in.
pub fn contents(roots: Vec<PathBuf>, hidden: bool, text: &str, go_on: &(dyn Fn() -> bool + Sync), hit: &(dyn Fn(DirEntry, String) + Sync)) {
    let folded = fold(text);
    let (ask, files) = mpsc::sync_channel::<(DirEntry, u64)>(256);
    let files = Mutex::new(files);
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 6)) {
            s.spawn(|| loop {
                let next = files.lock().unwrap().recv();
                let Ok((e, size)) = next else { return };
                if !go_on() {
                    continue; // empties the queue, so the walk can end
                }
                if let Some(l) = look_inside(&e.path(), size, &folded) {
                    hit(e, l);
                }
            });
        }
        // DirEntry can't be cloned, so the walk is done here rather than through walk().
        let mut stack = roots;
        while let Some(dir) = stack.pop() {
            for e in fs::read_dir(long(&dir)).into_iter().flatten().flatten() {
                if !go_on() {
                    break;
                }
                let Ok(m) = e.metadata() else { continue };
                if m.file_type().is_symlink() || (!hidden && m.file_attributes() & HIDDEN != 0) {
                    continue;
                }
                if m.is_dir() {
                    stack.push(e.path());
                } else if m.file_attributes() & CLOUD == 0 {
                    _ = ask.send((e, m.len()));
                }
            }
        }
        drop(ask);
    });
}

/// The same file can have two names on one disk. Deleting one of them would free nothing.
fn identity(f: &File) -> Option<(u32, u32, u32)> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut i) }.ok()?;
    Some((i.dwVolumeSerialNumber, i.nFileIndexHigh, i.nFileIndexLow))
}

fn hash(p: &Path, size: u64, whole: bool, go_on: &dyn Fn() -> bool) -> Option<[u8; 32]> {
    let mut f = File::open(long(p)).ok()?;
    let mut h = Sha256::new();
    let mut b = vec![0u8; PART as usize];
    if whole {
        loop {
            let n = f.read(&mut b).ok()?;
            if n == 0 {
                break;
            }
            if !go_on() {
                return None;
            }
            h.update(&b[..n]);
        }
    } else {
        for at in [0, size.saturating_sub(PART)] {
            f.seek(SeekFrom::Start(at)).ok()?;
            let n = f.read(&mut b).ok()?;
            h.update(&b[..n]);
        }
    }
    Some(h.finalize().into())
}

/// Sets of files with exactly the same content, the ones that waste the most space first.
/// In each set the oldest file comes first.
pub fn duplicates(root: &Path, hidden: bool, go_on: &dyn Fn() -> bool, tell: &mut dyn FnMut(String)) -> Vec<Vec<PathBuf>> {
    let mut by_size: HashMap<u64, Vec<(u64, PathBuf)>> = HashMap::new();
    walk(vec![root.to_path_buf()], hidden, go_on, &mut |e, m| {
        if m.len() > 0 && m.file_attributes() & CLOUD == 0 {
            by_size.entry(m.len()).or_default().push((m.last_write_time(), e.path()));
        }
    });
    let mut groups: Vec<_> = by_size.into_iter().filter(|g| g.1.len() > 1).collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.0));
    let n = groups.len();
    let mut out: Vec<(u64, Vec<PathBuf>)> = Vec::new();
    for (i, (size, files)) in groups.into_iter().enumerate() {
        if !go_on() {
            return Vec::new();
        }
        tell(format!("Comparing {} of {n}\u{2026}", i + 1));
        let mut seen = HashSet::new();
        let files: Vec<_> = files
            .into_iter()
            .filter(|f| File::open(long(&f.1)).ok().and_then(|h| identity(&h)).is_some_and(|id| seen.insert(id)))
            .collect();
        let mut sets = vec![files];
        for whole in [false, true] {
            if whole && size <= PART {
                continue; // read in full the first time
            }
            sets = sets
                .into_iter()
                .filter(|s| s.len() > 1)
                .flat_map(|s| {
                    let mut m: HashMap<[u8; 32], Vec<_>> = HashMap::new();
                    for f in s {
                        if let Some(h) = hash(&f.1, size, whole, go_on) {
                            m.entry(h).or_default().push(f);
                        }
                    }
                    m.into_values()
                })
                .collect();
        }
        for mut s in sets.into_iter().filter(|s| s.len() > 1) {
            s.sort();
            out.push((size * (s.len() as u64 - 1), s.into_iter().map(|f| f.1).collect()));
        }
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.0));
    out.into_iter().map(|s| s.1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_equal_files_text_and_sizes() {
        let d = std::env::temp_dir().join(format!("explorer-rust-find-{}", std::process::id()));
        _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("a/b")).unwrap();
        let big = vec![1u8; 300_000];
        let mut other = big.clone();
        other[150_000] = 2; // same start and end, different middle
        fs::write(d.join("1.bin"), &big).unwrap();
        fs::write(d.join("a/2.bin"), &big).unwrap();
        fs::write(d.join("a/b/3.bin"), &other).unwrap();
        fs::write(d.join("x.txt"), "Merhaba\nDÜNYA burada").unwrap();
        fs::write(d.join("a/y.txt"), "Merhaba\nDÜNYA burada").unwrap();
        fs::hard_link(d.join("x.txt"), d.join("link.txt")).unwrap();
        for n in ["e1", "e2"] {
            fs::write(d.join(n), "").unwrap();
        }
        let sets = duplicates(&d, false, &|| true, &mut |_| ());
        let names: Vec<Vec<String>> = sets
            .iter()
            .map(|s| {
                let mut v: Vec<String> = s.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
                v.sort();
                v
            })
            .collect();
        assert_eq!(names[0], ["1.bin", "2.bin"]);
        assert_eq!((names.len(), names[1].len()), (2, 2), "{names:?}");
        let hits = Mutex::new(Vec::new());
        contents(vec![d.join("a")], false, "dünya BUR", &|| true, &|e, l| hits.lock().unwrap().push((e.file_name(), l)));
        assert_eq!(hits.into_inner().unwrap(), [("y.txt".into(), "DÜNYA burada".to_string())]);
        assert_eq!(folder_size(&d.join("a/b"), &|| true), 300_000);
        fs::remove_dir_all(&d).unwrap();
    }
}
