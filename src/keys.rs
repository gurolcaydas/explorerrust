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
static TAB: AtomicBool = AtomicBool::new(false);
/// Alt+Tab is open.
static SWITCHING: AtomicBool = AtomicBool::new(false);
static SWITCH: AtomicIsize = AtomicIsize::new(0);
/// An unused key. Pressing it keeps menus from opening when Alt or Windows is let go.
const UNUSED: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
/// Marks key presses we send ourselves.
const OURS: usize = 0x4552_5354;

pub fn enable(windows_key: bool, alt_tab: bool) {
    ENABLED.store(windows_key, Relaxed);
    TAB.store(alt_tab, Relaxed);
}
pub fn stop_switching() {
    SWITCHING.store(false, Relaxed);
}
pub fn tap_unused() {
    send(&[(UNUSED, false), (UNUSED, true)]);
}

/// The hook lives on its own thread, so a busy taskbar never slows typing down.
pub fn start(target: HWND, message: u32, switch: u32) {
    SWITCH.store(switch as isize, Relaxed);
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

/// Alt+Tab and what follows. True when the key press ends here.
fn alt_tab(key: VIRTUAL_KEY, down: bool, alt: bool) -> bool {
    use crate::switcher::{CANCEL, NEXT, PREVIOUS, TAKE};
    let held = |k: VIRTUAL_KEY| unsafe { GetAsyncKeyState(k.0 as i32) } < 0;
    let tell = |what: usize| unsafe {
        _ = PostMessageW(Some(hwnd(TARGET.load(Relaxed))), SWITCH.load(Relaxed) as u32, WPARAM(what), LPARAM(0));
    };
    let on = SWITCHING.load(Relaxed);
    if key == VK_TAB && (on || (down && alt && !held(VK_CONTROL))) {
        if down {
            if !SWITCHING.swap(true, Relaxed) {
                tap_unused();
            }
            tell(if held(VK_SHIFT) { PREVIOUS } else { NEXT });
        }
        return true;
    }
    if !on {
        return false;
    }
    match key {
        VK_MENU | VK_LMENU | VK_RMENU if !down => {
            SWITCHING.store(false, Relaxed);
            tell(TAKE);
            return false; // the program in front has to see Alt go up
        }
        VK_ESCAPE if down => {
            SWITCHING.store(false, Relaxed);
            tell(CANCEL);
        }
        VK_LEFT | VK_UP if down => tell(PREVIOUS),
        VK_RIGHT | VK_DOWN if down => tell(NEXT),
        VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN => {}
        _ => return false,
    }
    true
}

extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 && TAB.load(Relaxed) {
            let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
            let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let alt = k.flags.contains(LLKHF_ALTDOWN) || GetAsyncKeyState(VK_MENU.0 as i32) < 0;
            if k.dwExtraInfo != OURS && alt_tab(VIRTUAL_KEY(k.vkCode as u16), down, alt) {
                return LRESULT(1);
            }
        }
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
