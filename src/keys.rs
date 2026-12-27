//! The Windows key on its own opens search. Combinations such as Win+L keep working.

use crate::util::*;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static TARGET: AtomicIsize = AtomicIsize::new(0);
static MESSAGE: AtomicIsize = AtomicIsize::new(0);
static ENABLED: AtomicBool = AtomicBool::new(false);
static ALONE: AtomicBool = AtomicBool::new(false);
static HELD: AtomicBool = AtomicBool::new(false);
/// Marks key presses we send ourselves.
const OURS: usize = 0x4552_5354;

pub fn enable(on: bool) {
    ENABLED.store(on, Relaxed);
}

/// The hook lives on its own thread, so a busy taskbar never slows typing down.
pub fn start(target: HWND, message: u32) {
    TARGET.store(raw(target), Relaxed);
    MESSAGE.store(message as isize, Relaxed);
    std::thread::spawn(|| unsafe {
        _ = windows::Win32::System::Threading::SetThreadPriority(
            windows::Win32::System::Threading::GetCurrentThread(),
            windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST,
        );
        let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(hinst()), 0) else { return };
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
        _ = UnhookWindowsHookEx(hook);
    });
}

fn press(k: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if k == VK_LWIN || k == VK_RWIN {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: k, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: OURS } },
    }
}
pub fn send(keys: &[(VIRTUAL_KEY, bool)]) {
    let v: Vec<INPUT> = keys.iter().map(|(k, up)| press(*k, *up)).collect();
    unsafe { SendInput(&v, size_of::<INPUT>() as i32) };
}

extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 && ENABLED.load(Relaxed) {
            let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
            let key = VIRTUAL_KEY(k.vkCode as u16);
            let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            if k.dwExtraInfo != OURS {
                if key == VK_LWIN || key == VK_RWIN {
                    if down {
                        // Repeats arrive while the key is held; only a fresh press counts.
                        if !HELD.swap(true, Relaxed) || GetAsyncKeyState(key.0 as i32) >= 0 {
                            let others = [VK_CONTROL, VK_MENU, VK_SHIFT].iter().any(|o| GetAsyncKeyState(o.0 as i32) < 0);
                            ALONE.store(!others, Relaxed);
                        }
                        return CallNextHookEx(None, code, wp, lp);
                    }
                    HELD.store(false, Relaxed);
                    if ALONE.swap(false, Relaxed) {
                        // An unused key in between keeps Explorer's own Start menu closed.
                        const UNUSED: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
                        send(&[(UNUSED, false), (UNUSED, true), (key, true)]);
                        _ = PostMessageW(
                            Some(hwnd(TARGET.load(Relaxed))), MESSAGE.load(Relaxed) as u32, WPARAM(1), LPARAM(0),
                        );
                        return LRESULT(1);
                    }
                } else if down {
                    ALONE.store(false, Relaxed);
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}
