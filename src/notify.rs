//! Shows apps' notifications while Explorer, which normally draws them, is closed.
//! Windows still collects them; we ask for the list and show what is new.

use crate::util::*;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::UI::Notifications::Management::*;
use windows::UI::Notifications::*;

pub struct Note {
    pub app: String,
    /// The app's id, to open it with.
    pub id: String,
    pub text: String,
}

static ON: AtomicBool = AtomicBool::new(false);
static NEW: Mutex<Vec<Note>> = Mutex::new(Vec::new());

/// Notes that came in since the last call.
pub fn take() -> Vec<Note> {
    std::mem::take(&mut NEW.lock().unwrap())
}

pub fn stop() {
    ON.store(false, Relaxed);
}

/// When Windows last wrote down a notification.
fn stamp() -> Option<SystemTime> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Microsoft\\Windows\\Notifications");
    ["wpndatabase.db-wal", "wpndatabase.db"].iter().filter_map(|n| dir.join(n).metadata().ok()?.modified().ok()).max()
}

fn read(n: &UserNotification) -> windows::core::Result<Note> {
    let info = n.AppInfo();
    let app = from_wide(&info.as_ref().ok().and_then(|i| i.DisplayInfo().ok()?.DisplayName().ok()).unwrap_or_default());
    let id = from_wide(&info.as_ref().ok().and_then(|i| i.AppUserModelId().ok()).unwrap_or_default());
    let texts = n.Notification()?.Visual()?.GetBinding(&KnownNotificationBindings::ToastGeneric()?)?.GetTextElements()?;
    let mut lines = Vec::new();
    for i in 0..texts.Size()? {
        let t = from_wide(&texts.GetAt(i)?.Text()?);
        if !t.trim().is_empty() {
            lines.push(t.trim().to_string());
        }
    }
    Ok(Note { app, id, text: lines.join("\n") })
}

/// Starts looking. Notifications from before that are left alone.
pub fn start(to: HWND, msg: u32) {
    if ON.swap(true, Relaxed) {
        return;
    }
    let to = raw(to);
    std::thread::spawn(move || {
        let _com = Com::new();
        let r = follow(to, msg);
        ON.store(false, Relaxed);
        if let Err(e) = r {
            crate::launch::note_failure(&format!("Notifications: {e}"));
        }
    });
}

fn follow(to: isize, msg: u32) -> windows::core::Result<()> {
    let listener = UserNotificationListener::Current()?;
    if listener.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed {
        let answer = listener.RequestAccessAsync()?.join()?;
        if answer != UserNotificationListenerAccessStatus::Allowed {
            return Err(windows::core::Error::new(E_ACCESSDENIED, "Windows doesn't allow reading notifications. See Settings, Privacy, Notifications."));
        }
    }
    let mut known: Option<HashSet<u32>> = None;
    let (mut last, mut read_at) = (None, Instant::now());
    while ON.load(Relaxed) {
        // Reading the list is slow, so only do it when something was written, or now and then to be sure.
        let now = stamp();
        if known.is_none() || now != last || now.is_none() || read_at.elapsed() > Duration::from_secs(15) {
            last = now;
            read_at = Instant::now();
            let all = listener.GetNotificationsAsync(NotificationKinds::Toast)?.join()?;
            let mut ids = HashSet::new();
            let mut fresh = Vec::new();
            for i in 0..all.Size()? {
                let Ok(n) = all.GetAt(i) else { continue };
                let id = n.Id()?;
                ids.insert(id);
                if known.as_ref().is_some_and(|k| !k.contains(&id)) {
                    fresh.extend(read(&n).ok().filter(|n| !n.text.is_empty() || !n.app.is_empty()));
                }
            }
            known = Some(ids);
            if !fresh.is_empty() {
                NEW.lock().unwrap().extend(fresh);
                unsafe { _ = PostMessageW(Some(hwnd(to)), msg, WPARAM(0), LPARAM(0)) };
            }
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
    Ok(())
}
