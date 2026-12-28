//! Installing for one person, and removing it again. No administrator rights are needed.
//! The setup program is this same program under a name with "setup" in it.

use crate::launch::{explorer_running, start_explorer};
use crate::util::*;
use crate::{bar, update, watch};
use std::ffi::OsStr;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use windows::core::{w, Interface, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where Windows' list of installed apps looks.
const ENTRY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\ExplorerRust");
const LINKS: [(&str, &str, &str); 2] = [
    ("ExplorerRust.lnk", "", "Taskbar, search and file manager"),
    ("ExplorerRust Files.lnk", "--files", "The file manager of ExplorerRust"),
];

fn home() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs").join(APP_NAME))
}
fn program() -> Option<PathBuf> {
    Some(home()?.join("explorer-rust.exe"))
}
fn same(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// Whether this copy was started under the setup program's name.
pub fn is_setup() -> bool {
    std::env::current_exe().is_ok_and(|e| e.file_stem().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("setup")))
}

// ---- Windows' list of installed apps ----

fn set(name: PCWSTR, value: impl AsRef<OsStr>) -> bool {
    let v = w(value);
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, ENTRY, name, REG_SZ.0, Some(v.0.as_ptr() as *const _), (v.0.len() * 2) as u32) }.is_ok()
}
fn set_number(name: PCWSTR, value: u32) {
    unsafe { _ = RegSetKeyValueW(HKEY_CURRENT_USER, ENTRY, name, REG_DWORD.0, Some(&value as *const _ as *const _), 4) };
}
fn installed_version() -> Option<String> {
    let mut b = [0u16; 64];
    let mut n = size_of_val(&b) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, ENTRY, w!("DisplayVersion"), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as *mut _), Some(&mut n))
    };
    r.is_ok().then(|| from_wide(&b))
}

fn register(exe: &Path) -> bool {
    let run = |args: &str| format!("\"{}\" {args}", exe.display());
    let size = std::fs::metadata(exe).map_or(0, |m| m.len() / 1024) as u32;
    set_number(w!("EstimatedSize"), size);
    set_number(w!("NoModify"), 1);
    set_number(w!("NoRepair"), 1);
    set(w!("DisplayName"), APP_NAME)
        && set(w!("DisplayVersion"), VERSION)
        && set(w!("Publisher"), APP_NAME)
        && set(w!("DisplayIcon"), exe)
        && set(w!("InstallLocation"), exe.parent().unwrap_or(exe))
        && set(w!("URLInfoAbout"), "https://github.com/gurolcaydas/explorerrust")
        && set(w!("UninstallString"), run("--uninstall"))
        && set(w!("QuietUninstallString"), run("--uninstall --quiet"))
}

/// An automatic update replaces only the program file, so the listed version follows at the next start.
pub fn refresh() {
    let Ok(me) = std::env::current_exe() else { return };
    if program().is_some_and(|p| same(&p, &me)) && installed_version().is_some_and(|v| v != VERSION) {
        register(&me);
    }
}

// ---- Start menu ----

fn add_links(exe: &Path) -> windows::core::Result<()> {
    let Some(menu) = known_folder(&FOLDERID_Programs) else { return Ok(()) };
    for (name, args, about) in LINKS {
        unsafe {
            let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            l.SetPath(w(exe).p())?;
            l.SetArguments(w(args).p())?;
            l.SetDescription(w(about).p())?;
            // Not the program's own folder: apps started from here would keep it in use.
            if let Some(d) = known_folder(&FOLDERID_Profile) {
                l.SetWorkingDirectory(w(d).p())?;
            }
            l.cast::<IPersistFile>()?.Save(w(menu.join(name)).p(), true)?;
        }
    }
    Ok(())
}
fn remove_links() {
    if let Some(menu) = known_folder(&FOLDERID_Programs) {
        LINKS.iter().for_each(|l| _ = std::fs::remove_file(menu.join(l.0)));
    }
}

// ---- Closing what is running ----

extern "system" fn collect(h: HWND, lp: LPARAM) -> BOOL {
    let mut name = [0u16; 64];
    unsafe {
        let n = GetClassNameW(h, &mut name) as usize;
        if String::from_utf16_lossy(&name[..n]) == "ExplorerRustFiles" {
            (*(lp.0 as *mut Vec<HWND>)).push(h);
        }
    }
    true.into()
}

/// Closes every taskbar of ours, and the file manager windows of the installed copy.
fn close_running(exe: &Path) -> Result<(), String> {
    let mut v: Vec<HWND> = Vec::new();
    unsafe {
        _ = EnumWindows(Some(collect), LPARAM(&mut v as *mut _ as isize));
        v.retain(|h| {
            let mut pid = 0;
            GetWindowThreadProcessId(*h, Some(&mut pid));
            same(Path::new(&process_path(pid)), exe)
        });
        v.extend(FindWindowW(bar::CLASS, None).ok().filter(|h| !h.is_invalid()));
        v.iter().for_each(|h| _ = PostMessageW(Some(*h), WM_CLOSE, WPARAM(0), LPARAM(0)));
        for _ in 0..100 {
            if !v.iter().any(|h| IsWindow(Some(*h)).as_bool()) {
                // The windows go a moment before their programs do.
                std::thread::sleep(Duration::from_millis(400));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Err("ExplorerRust is still busy, perhaps copying files. Try again when it has finished.".into())
}

// ---- Asking ----

/// One question with a tick box. The answer is whether the box was ticked, or None for Cancel.
fn ask(title: &str, body: &str, yes: &str, tick: &str, ticked: bool) -> Option<bool> {
    let (head, title, body, yes, tick) = (HSTRING::from("ExplorerRust"), w(title), w(body), w(yes), w(tick));
    let buttons = [TASKDIALOG_BUTTON { nButtonID: IDOK.0, pszButtonText: yes.p() }];
    let mut c = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hInstance: hinst(),
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_USE_HICON_MAIN | if ticked { TDF_VERIFICATION_FLAG_CHECKED } else { Default::default() },
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: PCWSTR(head.as_ptr()),
        pszMainInstruction: title.p(),
        pszContent: body.p(),
        cButtons: 1,
        pButtons: buttons.as_ptr(),
        nDefaultButton: IDOK.0,
        pszVerificationText: tick.p(),
        ..Default::default()
    };
    let (mut button, mut on) = (0, BOOL(0));
    unsafe {
        c.Anonymous1.hMainIcon = LoadIconW(Some(hinst()), PCWSTR(1 as _)).unwrap_or_default();
        TaskDialogIndirect(&c, Some(&mut button), None, Some(&mut on)).ok()?;
    }
    (button == IDOK.0).then_some(on.as_bool())
}

fn failed(what: &str, quiet: bool) -> ! {
    if !quiet {
        message(None, what, MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND);
    }
    std::process::exit(1)
}

// ---- Installing ----

fn place(exe: &Path) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if same(&me, exe) {
        return Ok(());
    }
    let new = std::fs::read(&me).map_err(|e| e.to_string())?;
    let put = || {
        std::fs::create_dir_all(exe.parent().unwrap_or(exe))?;
        if exe.exists() {
            update::swap(exe, &new)?;
            update::clean_up(exe);
            Ok(())
        } else {
            std::fs::write(exe, &new)
        }
    };
    put().map_err(|e: std::io::Error| format!("The program could not be copied to {}.\n\n{e}", exe.display()))
}

pub fn install(quiet: bool) {
    let Some(exe) = program() else { return };
    let mut startup = watch::starts_with_windows();
    if !quiet {
        let title = match installed_version() {
            Some(v) if v == VERSION => format!("Install ExplorerRust {VERSION} again?"),
            Some(v) => format!("Replace ExplorerRust {v} with {VERSION}?"),
            None => format!("Install ExplorerRust {VERSION}?"),
        };
        let body = "It is installed for you only and added to the Start menu. Windows Explorer stays as it is, and your settings are \
                    kept.\n\nYou can remove it under Settings, Apps.";
        match ask(&title, body, "Install", "Start with Windows", startup) {
            Some(on) => startup = on,
            None => return,
        }
    }
    if let Err(e) = close_running(&exe).and_then(|_| place(&exe)) {
        failed(&format!("ExplorerRust was not installed.\n\n{e}"), quiet);
    }
    watch::start_with_windows(startup.then_some(&*exe));
    let listed = register(&exe);
    let linked = add_links(&exe).is_ok();
    let mut c = Command::new(&exe);
    if let Some(d) = known_folder(&FOLDERID_Profile) {
        c.current_dir(d);
    }
    if let Err(e) = c.spawn() {
        failed(&format!("ExplorerRust is installed but didn't start.\n\n{e}"), quiet);
    }
    if !(listed && linked) {
        failed("ExplorerRust is installed and running, but Windows did not accept its Start menu or Apps entry.", quiet);
    }
}

// ---- Removing ----

/// Deletes the program after this process has ended, because a running program can't delete itself.
fn delete_later(exe: &Path) {
    const NO_WINDOW: u32 = 0x0800_0000;
    // Only the program's own files. The folder goes only if nothing else is in it.
    let script = "/d /v:off /c \"(for /l %i in (1,1,20) do @if exist \"%ER_EXE%\" (ping -n 2 127.0.0.1 >nul & del /f /q \"%ER_EXE%\")) & rd \"%ER_DIR%\"\"";
    _ = Command::new(system_tool("cmd.exe"))
        .raw_arg(script)
        .env("ER_EXE", exe)
        .env("ER_DIR", exe.parent().unwrap_or(exe))
        .current_dir(std::env::temp_dir())
        .creation_flags(NO_WINDOW)
        .spawn();
}

pub fn uninstall(quiet: bool) {
    let (Some(exe), Ok(me)) = (program(), std::env::current_exe()) else { return };
    if !same(&exe, &me) {
        failed("This copy of ExplorerRust is not installed. To remove it, quit it and delete its file.", quiet);
    }
    let mut settings = false;
    if !quiet {
        let body = "The program, its Start menu entries and its startup entry are removed.";
        match ask("Uninstall ExplorerRust?", body, "Uninstall", "Also delete my settings and pinned apps", false) {
            Some(on) => settings = on,
            None => return,
        }
    }
    // Without either taskbar the screen would be empty.
    if !explorer_running() {
        start_explorer();
    }
    if let Err(e) = close_running(&exe) {
        failed(&format!("ExplorerRust was not removed.\n\n{e}"), quiet);
    }
    if watch::startup_program().is_some_and(|p| same(&p, &exe)) {
        watch::start_with_windows(None);
    }
    remove_links();
    if settings {
        for place in ["APPDATA", "LOCALAPPDATA"] {
            if let Some(d) = std::env::var_os(place).filter(|d| !d.is_empty()) {
                _ = std::fs::remove_dir_all(PathBuf::from(d).join(APP_NAME));
            }
        }
    }
    unsafe { _ = RegDeleteTreeW(HKEY_CURRENT_USER, ENTRY) };
    update::clean_up(&exe);
    if !quiet {
        message(None, "ExplorerRust has been removed.", MB_ICONINFORMATION | MB_SETFOREGROUND);
    }
    delete_later(&exe);
}
