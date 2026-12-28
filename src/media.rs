//! What is playing, and the buttons for it. Works with every player that shows up in Windows' own
//! volume pop-up; for the others the buttons act like the media keys on a keyboard.

use crate::keys;
use crate::util::*;
use std::sync::{mpsc, Mutex, OnceLock};
use windows::Media::Control::*;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

#[derive(Clone, Default, PartialEq)]
pub struct Playing {
    pub title: String,
    pub artist: String,
    pub on: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Ask {
    Look,
    PlayPause,
    Next,
    Previous,
}

static NOW: Mutex<Option<Playing>> = Mutex::new(None);
static QUEUE: OnceLock<Mutex<mpsc::Sender<Ask>>> = OnceLock::new();

pub fn now() -> Option<Playing> {
    NOW.lock().unwrap().clone()
}

fn session() -> windows::core::Result<GlobalSystemMediaTransportControlsSession> {
    GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.join()?.GetCurrentSession()
}

fn look() -> windows::core::Result<Playing> {
    let s = session()?;
    let p = s.TryGetMediaPropertiesAsync()?.join()?;
    let on = s.GetPlaybackInfo()?.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    Ok(Playing { title: from_wide(&p.Title()?), artist: from_wide(&p.Artist()?), on })
}

fn act(ask: Ask) -> windows::core::Result<bool> {
    let s = session()?;
    match ask {
        Ask::PlayPause => s.TryTogglePlayPauseAsync()?.join(),
        Ask::Next => s.TrySkipNextAsync()?.join(),
        Ask::Previous => s.TrySkipPreviousAsync()?.join(),
        Ask::Look => Ok(true),
    }
}

/// Works in the background, since a player may take its time. The window gets `msg` after changes.
pub fn ask(what: Ask, to: HWND, msg: u32) {
    let to = raw(to);
    let queue = QUEUE.get_or_init(|| {
        let (send, questions) = mpsc::channel::<Ask>();
        std::thread::spawn(move || {
            let _com = Com::new();
            while let Ok(mut q) = questions.recv() {
                // Looking twice in a row is no use.
                while q == Ask::Look {
                    match questions.try_recv() {
                        Ok(next) => q = next,
                        Err(_) => break,
                    }
                }
                if q != Ask::Look {
                    if !act(q).unwrap_or(false) {
                        let k = match q {
                            Ask::Next => VK_MEDIA_NEXT_TRACK,
                            Ask::Previous => VK_MEDIA_PREV_TRACK,
                            _ => VK_MEDIA_PLAY_PAUSE,
                        };
                        keys::send(&[(k, false), (k, true)]);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                let new = look().ok().filter(|p| !p.title.is_empty() || p.on);
                let changed = {
                    let mut now = NOW.lock().unwrap();
                    let changed = *now != new;
                    *now = new;
                    changed
                };
                if changed {
                    unsafe { _ = PostMessageW(Some(hwnd(to)), msg, WPARAM(0), LPARAM(0)) };
                }
            }
        });
        Mutex::new(send)
    });
    _ = queue.lock().unwrap().send(what);
}
