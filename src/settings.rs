//! The saved settings, shared by every window of the program.

pub use crate::core::Settings;
use crate::util::*;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static NOW: RwLock<Option<Settings>> = RwLock::new(None);

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("ExplorerRust").join("settings.txt"))
}

/// Sent to all our windows, in every process, after a change.
pub fn changed_message() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("ExplorerRustSettings")) })
}

pub fn load() {
    let text = file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    let s = Settings::parse(&text);
    let c = s.accent;
    set_theme(Theme { light: s.light, accent: rgb((c >> 16) as u8, (c >> 8) as u8, c as u8) });
    *NOW.write().unwrap() = Some(s);
}

pub fn get() -> Settings {
    NOW.read().unwrap().clone().unwrap_or_default()
}

pub fn change(edit: impl FnOnce(&mut Settings)) {
    load(); // another of our windows may have saved in the meantime
    let mut s = get();
    edit(&mut s);
    let saved = file().is_some_and(|f| {
        let new = f.with_extension("new");
        _ = std::fs::create_dir_all(f.parent().unwrap());
        std::fs::write(&new, s.to_text()).and_then(|_| std::fs::rename(&new, &f)).is_ok()
    });
    if !saved {
        message(None, "The settings could not be saved.", MB_ICONWARNING);
        return;
    }
    load();
    unsafe { _ = PostMessageW(Some(HWND_BROADCAST), changed_message(), WPARAM(0), LPARAM(0)) };
}
