//! Looks for a newer version among this project's GitHub releases and installs it when asked.
//! The request carries nothing but the program's name and version.

use crate::logic::{newer, parse_release};
use crate::util::*;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/gurolcaydas/explorerrust/releases/latest";
const DOWNLOADS: &str = "https://github.com/gurolcaydas/explorerrust/releases/download/";
const MOST: usize = 64 << 20;

#[derive(Clone)]
struct Release {
    version: String,
    url: String,
    hash: String,
}
static FOUND: Mutex<Option<Release>> = Mutex::new(None);

/// Tests may look somewhere else; the real program never does.
fn addresses() -> (String, String) {
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("EXPLORER_RUST_UPDATE_TEST") {
        return (format!("{base}latest"), base);
    }
    (LATEST.into(), DOWNLOADS.into())
}

struct Handle(*mut core::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { _ = WinHttpCloseHandle(self.0) };
    }
}

fn download(url: &str) -> Result<Vec<u8>, String> {
    let offline = || "GitHub can't be reached right now.".to_string();
    let fail = |_: windows::core::Error| offline();
    unsafe {
        let wide = w(url);
        let (mut host, mut path) = ([0u16; 256], [0u16; 2048]);
        let mut u = URL_COMPONENTS {
            dwStructSize: size_of::<URL_COMPONENTS>() as u32, lpszHostName: PWSTR(host.as_mut_ptr()), dwHostNameLength: 256,
            lpszUrlPath: PWSTR(path.as_mut_ptr()), dwUrlPathLength: 2048, ..Default::default()
        };
        WinHttpCrackUrl(&wide.0[..wide.0.len() - 1], 0, &mut u).map_err(fail)?;
        let open = |h: *mut core::ffi::c_void| if h.is_null() { Err(offline()) } else { Ok(Handle(h)) };
        let agent = w(format!("ExplorerRust/{VERSION}"));
        let session = open(WinHttpOpen(agent.p(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))
            .or_else(|_| open(WinHttpOpen(agent.p(), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, PCWSTR::null(), PCWSTR::null(), 0)))?;
        let server = open(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), u.nPort, 0))?;
        let secure = if url.starts_with("https:") { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let ask = open(WinHttpOpenRequest(server.0, w!("GET"), PCWSTR(path.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), secure))?;
        WinHttpSendRequest(ask.0, None, None, 0, 0, 0).map_err(fail)?;
        WinHttpReceiveResponse(ask.0, std::ptr::null_mut()).map_err(fail)?;
        let (mut code, mut n) = (0u32, 4u32);
        WinHttpQueryHeaders(
            ask.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut code as *mut _ as *mut _), &mut n,
            std::ptr::null_mut(),
        )
        .map_err(fail)?;
        if code == 404 {
            return Ok(Vec::new()); // nothing published yet
        }
        if code != 200 {
            return Err(format!("GitHub answered with error {code}."));
        }
        let mut out = Vec::new();
        let mut b = vec![0u8; 64 << 10];
        loop {
            let mut got = 0;
            WinHttpReadData(ask.0, b.as_mut_ptr() as *mut _, b.len() as u32, &mut got).map_err(fail)?;
            if got == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&b[..got as usize]);
            if out.len() > MOST {
                return Err("The download is larger than it should be.".into());
            }
        }
    }
}

/// The version to update to, if there is a later one.
pub fn check() -> Result<Option<String>, String> {
    let (latest, home) = addresses();
    let found = parse_release(&download(&latest)?, &home)
        .filter(|r| newer(&r.0, VERSION))
        .map(|(version, url, hash)| Release { version, url, hash });
    *FOUND.lock().unwrap() = found.clone();
    Ok(found.map(|r| r.version))
}

fn program_in(zip: Vec<u8>) -> Option<Vec<u8>> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(zip)).ok()?;
    let name = z.file_names().flatten().find(|n| n.ends_with("explorer-rust.exe"))?.to_string();
    let mut out = Vec::new();
    z.by_name(&name).ok()?.take(MOST as u64).read_to_end(&mut out).ok()?;
    out.starts_with(b"MZ").then_some(out)
}

/// Swaps the program file. A running program can be renamed but not replaced, so it steps aside first.
pub fn swap(exe: &Path, new: &[u8]) -> std::io::Result<()> {
    let (fresh, old) = (exe.with_extension("new.exe"), exe.with_extension("old.exe"));
    std::fs::write(&fresh, new)?;
    if old.exists() {
        std::fs::remove_file(&old)?;
    }
    std::fs::rename(exe, &old)?;
    if let Err(e) = std::fs::rename(&fresh, exe) {
        _ = std::fs::rename(&old, exe);
        return Err(e);
    }
    Ok(())
}

/// Removes what the last update left behind.
pub fn clean_up(exe: &Path) {
    _ = std::fs::remove_file(exe.with_extension("old.exe"));
    _ = std::fs::remove_file(exe.with_extension("new.exe"));
}

fn install(bottom: bool) -> Result<(), String> {
    let Some(r) = FOUND.lock().unwrap().clone() else { return Ok(()) };
    let zip = download(&r.url)?;
    let hash: String = Sha256::digest(&zip).iter().map(|b| format!("{b:02x}")).collect();
    if hash != r.hash {
        return Err("The download was damaged on the way, so nothing was changed.".into());
    }
    let new = program_in(zip).ok_or("The download doesn't contain the program.")?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    swap(&exe, &new).map_err(|e| format!("The program file could not be replaced: {e}"))?;
    // The new version asks this one to close and takes its place.
    let mut c = std::process::Command::new(&exe);
    if bottom {
        c.arg("--bottom");
    }
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

pub fn install_in_background(bottom: bool) {
    std::thread::spawn(move || {
        if let Err(e) = install(bottom) {
            message(None, &format!("The update was not installed.\n\n{e}"), MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND);
        }
    });
}

/// Looks once a day while the setting is on, and tells the window when there is something.
pub fn watch(to: HWND, msg: u32) {
    let to = raw(to);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(if cfg!(debug_assertions) { 5 } else { 60 }));
        // The version this one replaced has closed by now.
        _ = std::env::current_exe().map(|e| clean_up(&e));
        loop {
            if crate::settings::get().updates && matches!(check(), Ok(Some(_))) {
                unsafe { _ = PostMessageW(Some(hwnd(to)), msg, WPARAM(0), LPARAM(0)) };
            }
            std::thread::sleep(Duration::from_secs(24 * 3600));
        }
    });
}
pub fn found() -> Option<String> {
    FOUND.lock().unwrap().as_ref().map(|r| r.version.clone())
}

/// Asked for by hand, so it always answers.
pub fn ask_now(to: HWND, msg: u32) {
    let to = raw(to);
    std::thread::spawn(move || match check() {
        Ok(Some(_)) => unsafe { _ = PostMessageW(Some(hwnd(to)), msg, WPARAM(0), LPARAM(0)) },
        Ok(None) => _ = message(None, &format!("ExplorerRust {VERSION} is the latest version."), MB_TOPMOST | MB_SETFOREGROUND),
        Err(e) => _ = message(None, &e, MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND),
    });
}
