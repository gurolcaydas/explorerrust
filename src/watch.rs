//! A second, sleeping copy of the program that starts the taskbar again if it crashes.
//! Closing the taskbar or ending it in Task Manager is not a crash.

use crate::launch::{explorer_running, start_explorer};
use crate::util::*;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Times of recent crashes, handed from one copy to the next.
const CRASHES: &str = "EXPLORER_RUST_CRASHES";
const FIVE_MINUTES: u64 = 300;

pub fn start(bottom: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut c = Command::new(exe);
    c.arg("--watch").arg(std::process::id().to_string());
    if bottom {
        c.arg("--bottom");
    }
    _ = c.spawn();
}

pub fn restarted() -> bool {
    std::env::var_os(CRASHES).is_some()
}

fn seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn run(pid: u32, bottom: bool) {
    let mut code = 0;
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return };
        WaitForSingleObject(p, INFINITE);
        _ = GetExitCodeProcess(p, &mut code);
        _ = CloseHandle(p);
    }
    // However it ended, windows on its other desktops must not stay hidden.
    crate::spaces::restore_saved();
    // Crashes end with an error status such as 0xC0000005, everything else with a small number.
    if code < 0xC000_0000 {
        return;
    }
    let now = seconds();
    let mut times: Vec<u64> = std::env::var(CRASHES).unwrap_or_default().split(',').filter_map(|t| t.parse().ok()).collect();
    times.retain(|t| now.saturating_sub(*t) < FIVE_MINUTES);
    times.push(now);
    if times.len() > 3 {
        if !explorer_running() {
            start_explorer();
        }
        message(
            None,
            "ExplorerRust stopped several times in a few minutes, so it was not started again.\n\nThe reason is in %LOCALAPPDATA%\\ExplorerRust\\crash.log.",
            MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND,
        );
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut c = Command::new(exe);
    c.env(CRASHES, times.iter().map(u64::to_string).collect::<Vec<_>>().join(",")).creation_flags(0);
    if bottom {
        c.arg("--bottom");
    }
    _ = c.spawn();
}

// ---- Start with Windows ----

const RUN: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub fn starts_with_windows() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, w!("ExplorerRust"), RRF_RT_REG_SZ, None, None, None) }.is_ok()
}

/// The program that Windows starts for us, which may be another copy than this one.
pub fn startup_program() -> Option<PathBuf> {
    let mut b = [0u16; 1024];
    let mut n = size_of_val(&b) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN, w!("ExplorerRust"), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as *mut _), Some(&mut n))
    };
    r.is_ok().then(|| from_wide(&b).trim_matches('"').into())
}

/// An ordinary startup entry for this person only, or none. Windows' own shell stays as it is.
pub fn start_with_windows(program: Option<&Path>) {
    let r = unsafe {
        if let Some(exe) = program {
            let v = w(format!("\"{}\"", exe.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("ExplorerRust"), REG_SZ.0, Some(v.0.as_ptr() as *const _), (v.0.len() * 2) as u32)
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("ExplorerRust"))
        }
    };
    if r.is_err() && r != ERROR_FILE_NOT_FOUND {
        message(None, "Windows did not accept the startup setting.", MB_ICONWARNING);
    }
}
