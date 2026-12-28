//! ZIP files: looking inside, unpacking and packing. Nothing that exists is ever replaced.

use crate::core::{unique_name, Entry};
use crate::logic::safe_parts;
use crate::util::*;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::WindowsProgramming::{FileTimeToDosDateTime, DosDateTimeToFileTime};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

type Archive = ZipArchive<BufReader<File>>;

pub fn is_zip(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// Splits "C:\a.zip\folder\x" into the archive and the place inside it.
pub fn split(p: &Path) -> Option<(PathBuf, String)> {
    let zip = p.ancestors().find(|a| is_zip(a) && long(a).is_file())?;
    Some((zip.to_path_buf(), p.strip_prefix(zip).ok()?.to_string_lossy().into_owned()))
}

/// One thing in an archive. `path` uses backslashes and is safe to create.
struct Item {
    index: usize,
    path: String,
    is_dir: bool,
    size: u64,
    modified: u64,
}

fn open(zip: &Path) -> Result<Archive, String> {
    let f = File::open(long(zip)).map_err(|e| format!("Can't open this ZIP file: {e}"))?;
    ZipArchive::new(BufReader::new(f)).map_err(|_| "This ZIP file is damaged, or is not really a ZIP file.".into())
}

/// Older programs store names in the computer's own alphabet without saying so.
fn name_of(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    unsafe {
        let mut b = vec![0u16; raw.len() * 2];
        let n = MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), raw, Some(&mut b));
        String::from_utf16_lossy(&b[..n.max(0) as usize])
    }
}

fn items(z: &mut Archive) -> Vec<Item> {
    (0..z.len())
        .filter_map(|index| {
            let f = z.by_index_raw(index).ok()?;
            let name = name_of(f.name_raw());
            let path = safe_parts(&name)?.join("\\");
            let modified = f.last_modified().map_or(0, |d| ticks_of(d.datepart(), d.timepart()));
            Some(Item { index, path, is_dir: name.ends_with(['/', '\\']), size: f.size(), modified })
        })
        .collect()
}

/// ZIP files keep local time, Windows keeps universal time.
fn ticks_of(date: u16, time: u16) -> u64 {
    let (mut local, mut utc) = (FILETIME::default(), FILETIME::default());
    unsafe {
        if DosDateTimeToFileTime(date, time, &mut local).is_err() || LocalFileTimeToFileTime(&local, &mut utc).is_err() {
            return 0;
        }
    }
    (utc.dwHighDateTime as u64) << 32 | utc.dwLowDateTime as u64
}
fn dos_time(ticks: u64) -> Option<zip::DateTime> {
    let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut local, mut d, mut t) = (FILETIME::default(), 0, 0);
    unsafe {
        FileTimeToLocalFileTime(&utc, &mut local).ok()?;
        FileTimeToDosDateTime(&local, &mut d, &mut t).ok()?;
    }
    zip::DateTime::try_from_msdos(d, t).ok()
}

/// What a folder inside an archive holds.
pub fn list(zip: &Path, inner: &str) -> Result<Vec<Entry>, String> {
    let mut z = open(zip)?;
    let start = if inner.is_empty() { String::new() } else { format!("{inner}\\") };
    let mut kinds = HashMap::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Entry> = Vec::new();
    for i in items(&mut z) {
        let Some(rest) = i.path.strip_prefix(&start) else { continue };
        let (name, deeper) = rest.split_once('\\').map_or((rest, false), |r| (r.0, true));
        // Folders often have no line of their own, only files that mention them.
        let is_dir = deeper || i.is_dir;
        if name.is_empty() || at.contains_key(name) {
            continue;
        }
        at.insert(name.to_string(), out.len());
        let path = zip.join(&start).join(name);
        let key = if is_dir { "/".into() } else { path.extension().unwrap_or_default().to_string_lossy().to_lowercase() };
        out.push(Entry {
            name: name.to_string(), is_dir, hidden: false, copy: None,
            kind: kinds.entry(key).or_insert_with(|| shell_info(&path, is_dir, false).kind).clone(),
            size: if is_dir { 0 } else { i.size }, modified: if deeper { 0 } else { i.modified }, path,
        });
    }
    Ok(out)
}

/// The beginning of a file in an archive.
pub fn start_of(p: &Path, most: u64) -> Option<Vec<u8>> {
    let (zip, inner) = split(p)?;
    let mut z = open(&zip).ok()?;
    let i = items(&mut z).into_iter().find(|i| i.path == inner && !i.is_dir)?.index;
    let mut b = Vec::new();
    z.by_index(i).ok()?.take(most).read_to_end(&mut b).ok()?;
    Some(b)
}

pub struct Unpacked {
    /// The files and folders that now stand directly in the target folder.
    pub made: Vec<PathBuf>,
    pub trouble: Vec<String>,
}

/// Unpacks into a folder. `picks` are places inside the archive; none means everything.
pub fn extract(zip: &Path, picks: &[String], to: &Path) -> Result<Unpacked, String> {
    let mut z = open(zip)?;
    let mut all = items(&mut z);
    // Paths start at the chosen things themselves, not at the top of the archive.
    let base = picks.first().and_then(|p| p.rsplit_once('\\')).map_or(0, |b| b.0.len() + 1);
    if !picks.is_empty() {
        let inside = |i: &Item| picks.iter().any(|p| i.path.strip_prefix(p.as_str()).is_some_and(|r| r.is_empty() || r.starts_with('\\')));
        all.retain(inside);
    }
    fs::create_dir_all(long(to)).map_err(|e| format!("Can't write to this folder: {e}"))?;
    let total: u64 = all.iter().map(|i| i.size).fold(0, u64::saturating_add);
    let mut free = u64::MAX;
    unsafe { _ = GetDiskFreeSpaceExW(w(long(to)).p(), Some(&mut free), None, None) };
    if total > free {
        return Err(format!("There is not enough space: {} needed, {} free.", crate::core::human_size(total), crate::core::human_size(free)));
    }
    // Files from the internet stay marked, so Windows still warns before running them.
    let mark = fs::read(stream(&long(zip))).ok().filter(|m| m.len() < 64 << 10);
    let mut tops: HashMap<String, PathBuf> = HashMap::new();
    let mut out = Unpacked { made: Vec::new(), trouble: Vec::new() };
    let mut b = vec![0u8; 256 << 10];
    for i in all {
        let rest = &i.path[base..];
        let (top, below) = rest.split_once('\\').map_or((rest, None), |r| (r.0, Some(r.1)));
        let top = tops.entry(top.to_lowercase()).or_insert_with(|| {
            let (stem, ext) = if i.is_dir || below.is_some() { (top, "") } else { stem_ext(top) };
            let p = to.join(format!("{}{ext}", unique_name(stem, |n| crate::undo::exists(&long(&to.join(format!("{n}{ext}")))))));
            out.made.push(p.clone());
            p
        });
        let target = long(&below.map_or(top.clone(), |b| top.join(b)));
        let made = if i.is_dir {
            fs::create_dir_all(&target).map_err(|e| e.to_string())
        } else {
            write_one(&mut z, &i, &target, mark.as_deref(), &mut b)
        };
        if let Err(e) = made {
            out.trouble.push(format!("{rest}: {e}"));
        }
    }
    out.made.retain(|p| crate::undo::exists(&long(p)));
    Ok(out)
}

fn stem_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    }
}
fn stream(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(":Zone.Identifier");
    s.into()
}

fn write_one(z: &mut Archive, i: &Item, target: &Path, mark: Option<&[u8]>, b: &mut [u8]) -> Result<(), String> {
    let mut from = z.by_index(i.index).map_err(|e| match e {
        zip::result::ZipError::UnsupportedArchive(m) if m.to_lowercase().contains("password") => "it has a password, which isn't supported".to_string(),
        e => e.to_string(),
    })?;
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut to = File::create_new(target).map_err(|e| e.to_string())?;
    let mut copy = || -> Result<(), String> {
        let mut left = i.size;
        loop {
            let n = from.read(b).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            // An archive that lies about its sizes could fill the disk.
            left = left.checked_sub(n as u64).ok_or("the archive is damaged")?;
            to.write_all(&b[..n]).map_err(|e| e.to_string())?;
        }
        if i.modified > 0 {
            _ = to.set_modified(UNIX_EPOCH + Duration::from_nanos(i.modified.saturating_sub(116_444_736_000_000_000).saturating_mul(100)));
        }
        Ok(())
    };
    let r = copy();
    drop(to);
    if r.is_err() {
        _ = fs::remove_file(target);
    } else if let Some(m) = mark {
        _ = fs::write(stream(target), m);
    }
    r
}

/// Packs files and folders. The archive only gets its name once it is complete.
pub fn create(from: &[PathBuf], zip: &Path) -> Result<(), String> {
    let part = zip.with_extension("zip.part");
    let r = pack(from, &part).and_then(|_| crate::undo::rename_all(&[(part.clone(), zip.to_path_buf())]));
    if r.is_err() {
        _ = fs::remove_file(long(&part));
    }
    r
}

fn pack(from: &[PathBuf], part: &Path) -> Result<(), String> {
    let file = File::create(long(part)).map_err(|e| format!("Can't write here: {e}"))?;
    let mut z = ZipWriter::new(BufWriter::new(file));
    let mut used = HashSet::new();
    let mut b = vec![0u8; 256 << 10];
    let mut stack: Vec<(PathBuf, String)> = Vec::new();
    for p in from.iter().rev() {
        // Search results can hold files with the same name from different folders.
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let (stem, ext) = stem_ext(&name);
        let name = format!("{}{ext}", unique_name(stem, |n| used.contains(&format!("{n}{ext}").to_lowercase())));
        used.insert(name.to_lowercase());
        stack.push((p.clone(), name));
    }
    while let Some((p, name)) = stack.pop() {
        let bad = |e: std::io::Error| format!("{}: {e}\n\nNo ZIP file was made.", p.display());
        let m = fs::symlink_metadata(long(&p)).map_err(bad)?;
        if m.file_type().is_symlink() {
            continue;
        }
        let mut how = SimpleFileOptions::default().large_file(m.len() > 0xF000_0000);
        if let Some(t) = dos_time(m.last_write_time()) {
            how = how.last_modified_time(t);
        }
        if m.is_dir() {
            z.add_directory(format!("{name}/"), how).map_err(|e| e.to_string())?;
            for e in fs::read_dir(long(&p)).map_err(bad)? {
                let n = e.map_err(bad)?.file_name();
                stack.push((p.join(&n), format!("{name}/{}", n.to_string_lossy())));
            }
            continue;
        }
        let mut f = File::open(long(&p)).map_err(bad)?;
        z.start_file(name.as_str(), how).map_err(|e| e.to_string())?;
        loop {
            let n = f.read(&mut b).map_err(bad)?;
            if n == 0 {
                break;
            }
            z.write_all(&b[..n]).map_err(|e| format!("Can't write the ZIP file: {e}"))?;
        }
    }
    let mut out = z.finish().map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())
}

/// A new folder for files that only pass through, such as one opened from inside an archive.
pub fn passing_folder() -> PathBuf {
    let base = std::env::temp_dir().join("ExplorerRust");
    let name = unique_name(&format!("zip-{}", std::process::id()), |n| base.join(n).exists());
    base.join(name)
}
/// Forgets the ones from earlier days.
pub fn tidy() {
    for e in fs::read_dir(std::env::temp_dir().join("ExplorerRust")).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > Duration::from_secs(48 * 3600)));
        if old && e.file_name().to_string_lossy().starts_with("zip-") {
            _ = fs::remove_dir_all(e.path());
        }
    }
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
    fn packs_and_unpacks() {
        let d = folder("zip");
        fs::create_dir_all(d.join("Klasör/boş")).unwrap();
        fs::write(d.join("Klasör/ş.txt"), "içerik").unwrap();
        fs::write(d.join("a.bin"), vec![7u8; 700_000]).unwrap();
        let zip = d.join("x.zip");
        create(&[d.join("Klasör"), d.join("a.bin")], &zip).unwrap();
        assert!(create(&[d.join("missing")], &d.join("y.zip")).is_err() && !d.join("y.zip.part").exists());
        assert_eq!(split(&zip.join("Klasör\\boş")), Some((zip.clone(), "Klasör\\boş".into())));
        let mut top: Vec<_> = list(&zip, "").unwrap().into_iter().map(|e| (e.name, e.is_dir, e.size)).collect();
        top.sort();
        assert_eq!(top, [("Klasör".into(), true, 0), ("a.bin".into(), false, 700_000)]);
        assert_eq!(list(&zip, "Klasör").unwrap().len(), 2);
        assert_eq!(start_of(&zip.join("Klasör\\ş.txt"), 100).unwrap(), "içerik".as_bytes());
        // Next to the originals, so everything needs a new name.
        fs::write(d.join("x.zip:Zone.Identifier"), "mark").unwrap();
        let u = extract(&zip, &[], &d).unwrap();
        assert!(u.trouble.is_empty(), "{:?}", u.trouble);
        assert_eq!(fs::read_to_string(d.join("Klasör (2)/ş.txt")).unwrap(), "içerik");
        assert_eq!(fs::read(d.join("a (2).bin")).unwrap().len(), 700_000);
        assert!(d.join("Klasör (2)/boş").is_dir());
        let u = extract(&zip, &["Klasör\\ş.txt".into()], &d.join("only")).unwrap();
        assert_eq!(u.made, [d.join("only").join("ş.txt")]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn stays_inside_its_folder() {
        let d = folder("zipslip");
        let zip = d.join("bad.zip");
        let mut z = ZipWriter::new(File::create(&zip).unwrap());
        for n in ["../out.txt", "ok/../../out2.txt", "C:\\out3.txt", "nul", "fine.txt"] {
            z.start_file(n, SimpleFileOptions::default()).unwrap();
            z.write_all(b"x").unwrap();
        }
        z.finish().unwrap();
        extract(&zip, &[], &d.join("to")).unwrap();
        let mut v: Vec<String> = fs::read_dir(d.join("to")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        assert_eq!(v, ["C_", "_nul", "fine.txt"]);
        assert_eq!(fs::read_dir(&d).unwrap().count(), 2);
        fs::remove_dir_all(&d).unwrap();
    }
}
