//! Starting programs, with or without Explorer running.
//!
//! Items under shell:AppsFolder are started by Explorer itself. When it isn't running they
//! fail with "Class not registered", so desktop programs are started from their own shortcut
//! or program file and AppsFolder is only the last resort.

use crate::core::{fill_command, App};
use crate::util::*;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use windows::core::{w, Error, Interface, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Whether Explorer's own taskbar is there. Ours, while it stands in, doesn't count.
pub fn explorer_running() -> bool {
    #[cfg(debug_assertions)]
    if std::env::var_os("EXPLORER_RUST_PRETEND_CLOSED").is_some() {
        return false;
    }
    let mut last = None;
    while let Ok(h) = unsafe { FindWindowExW(None, last, w!("Shell_TrayWnd"), None) } {
        if h.is_invalid() {
            break;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if process_path(pid).to_ascii_lowercase().ends_with("\\explorer.exe") {
            return true;
        }
        last = Some(h);
    }
    false
}

pub fn start_explorer() {
    // Our stand-in taskbar and desktop must be gone first, or Explorer may think it is already running.
    unsafe {
        if let Ok(h) = FindWindowW(crate::bar::CLASS, None) {
            _ = SendMessageTimeoutW(h, crate::bar::STEP_ASIDE, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 3000, None);
        }
    }
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    if let Err(e) = std::process::Command::new(PathBuf::from(root).join("explorer.exe")).spawn() {
        message(None, &format!("Windows Explorer didn't start.\n\n{e}"), MB_ICONWARNING);
    }
}

fn cancelled(e: &Error) -> bool {
    e.code() == ERROR_CANCELLED.to_hresult()
}

/// True for COM failures such as "Class not registered", as opposed to "file not found".
fn shell_is_missing(e: &Error) -> bool {
    const FACILITY_WIN32: i32 = 7;
    e.code().0 < 0 && (e.code().0 >> 16) & 0x1fff != FACILITY_WIN32
}

/// `quiet` stops Windows from showing its own error, so that we can try something else.
fn shell_execute(target: &OsStr, args: &OsStr, dir: Option<&Path>, quiet: bool) -> Result<(), Error> {
    let (t, a, d) = (w(target), w(args), dir.map(w));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: if quiet { SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI } else { SEE_MASK_NOASYNC },
        lpFile: t.p(),
        lpParameters: if args.is_empty() { PCWSTR::null() } else { a.p() },
        lpDirectory: d.as_ref().map_or(PCWSTR::null(), |d| d.p()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
}

fn has_extension(p: &OsStr, ext: &str) -> bool {
    Path::new(p).extension().is_some_and(|x| x.eq_ignore_ascii_case(ext))
}

/// Files that run code. Windows checks downloaded ones as part of the shell route.
const RUNS_CODE: [&str; 13] =
    ["exe", "com", "scr", "bat", "cmd", "msi", "ps1", "vbs", "vbe", "js", "jse", "wsf", "hta"];

fn downloaded_code(p: &OsStr) -> bool {
    let mut mark = p.to_os_string();
    mark.push(":Zone.Identifier");
    RUNS_CODE.iter().any(|x| has_extension(p, x)) && std::fs::metadata(&mark).is_ok()
}

/// Starts something without any help from the shell. None means this route doesn't fit.
fn without_shell(target: &OsStr, args: &OsStr, dir: Option<&Path>) -> Option<Result<(), Error>> {
    let path = Path::new(target);
    let text = target.to_string_lossy();
    let (program, args) = if path.is_dir() {
        open_file_manager(Some(path));
        return Some(Ok(()));
    } else if path.is_absolute() {
        if downloaded_code(target) {
            note(&format!("downloaded file, needs the Windows check: {text}"));
            return None;
        }
        if has_extension(target, "exe") || has_extension(target, "com") {
            (target.to_os_string(), args.to_os_string())
        } else {
            let ext = format!(".{}", path.extension()?.to_string_lossy());
            let (p, mut a) = fill_command(&open_command(&ext, false)?, &text)?;
            if !args.is_empty() {
                a = format!("{a} {}", args.to_string_lossy());
            }
            (p.into(), a.into())
        }
    } else if let Some((scheme, _)) = text.split_once(':').filter(|s| s.0.len() > 1) {
        let (p, a) = fill_command(&open_command(scheme, true)?, &text)?;
        (p.into(), a.into())
    } else if text.starts_with("www.") {
        let (p, a) = fill_command(&open_command("https", true)?, &format!("https://{text}"))?;
        (p.into(), a.into())
    } else {
        (find_program(&text)?.into_os_string(), args.to_os_string())
    };
    Some(start_directly(&program, &args, dir).map_err(|e| {
        note(&format!("direct start of {} failed: {e}", program.to_string_lossy()));
        Error::from(WIN32_ERROR(e.raw_os_error().unwrap_or(0) as u32).to_hresult())
    }))
}

/// The registered command for a file type or a link type. Store apps don't have one.
fn open_command(what: &str, link: bool) -> Option<String> {
    let flags = if link { ASSOCF_IS_PROTOCOL } else { ASSOCF_INIT_IGNOREUNKNOWN };
    let mut buf = [0u16; 2048];
    let mut n = buf.len() as u32;
    unsafe {
        AssocQueryStringW(flags, ASSOCSTR_COMMAND, w(what).p(), None, Some(PWSTR(buf.as_mut_ptr())), &mut n).ok().ok()?;
    }
    let s = crate::shellops::expand_variables(&from_wide(&buf)).to_string_lossy().into_owned();
    (!s.is_empty()).then_some(s)
}

/// Finds "notepad" or "chrome" the way the Run box does: system folders, PATH, then App Paths.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let file = if Path::new(name).extension().is_some() { name.to_string() } else { format!("{name}.exe") };
    let system = system_tool("");
    let folders = [Some(system.clone()), system.parent().and_then(|p| p.parent()).map(Path::to_path_buf)];
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = folders.into_iter().flatten().chain(std::env::split_paths(&path)).map(|d| d.join(&file)).find(|p| p.is_absolute() && p.is_file());
    found.or_else(|| {
        [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().find_map(|root| {
            let key = w(format!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{file}"));
            let mut buf = [0u16; 1024];
            let mut n = size_of_val(&buf) as u32;
            let r = unsafe { RegGetValueW(root, key.p(), None, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut n)) };
            let p = PathBuf::from(from_wide(&buf).trim_matches('"'));
            (r.is_ok() && p.is_file()).then_some(p)
        })
    })
}

/// Opens anything. Goes around the shell when Explorer is closed or the shell fails.
fn start(target: &OsStr, args: &OsStr, dir: Option<&Path>) -> Result<(), Error> {
    let closed = !explorer_running();
    if closed {
        match without_shell(target, args, dir) {
            // Programs that ask for administrator rights can only start through the shell.
            Some(Err(e)) if e.code() != ERROR_ELEVATION_REQUIRED.to_hresult() => return Err(e),
            Some(Err(_)) | None => {}
            Some(Ok(())) => return Ok(()),
        }
    }
    let r = shell_execute(target, args, dir, true);
    if let Err(e) = &r {
        note(&format!("Windows could not open {}: {:#010x} {}", target.to_string_lossy(), e.code().0, e.message()));
        if !closed && shell_is_missing(e) {
            if let Some(Ok(())) = without_shell(target, args, dir) {
                return Ok(());
            }
        }
    }
    r
}

/// Keeps a short local record, because these failures depend on the PC they happen on.
pub fn note_failure(line: &str) {
    note(line);
}
fn note(line: &str) {
    use std::io::Write;
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else { return };
    let file = Path::new(&dir).join("ExplorerRust").join("launch.log");
    _ = std::fs::create_dir_all(file.parent().unwrap());
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > 200_000) {
        _ = std::fs::remove_file(&file);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let state = if explorer_running() { "open" } else { "closed" };
        _ = writeln!(f, "{} explorer {state}: {line}", env!("CARGO_PKG_VERSION"));
    }
}

fn start_directly(exe: &OsStr, args: &OsStr, dir: Option<&Path>) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new(exe);
    c.raw_arg(args);
    if let Some(d) = dir {
        c.current_dir(d);
    }
    c.spawn().map(drop)
}

/// Program, arguments and working folder stored in a shortcut, if it can be started directly.
fn read_shortcut(lnk: &OsStr) -> Option<(OsString, OsString, Option<PathBuf>)> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(w(lnk).p(), STGM_READ).ok()?;
        // "Run as administrator" shortcuts have to go through the shell.
        let flags = link.cast::<IShellLinkDataList>().and_then(|l| l.GetFlags()).unwrap_or(0);
        if flags & SLDF_RUNAS_USER.0 as u32 != 0 {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut args = [0u16; 4096];
        let mut dir = [0u16; 1024];
        link.GetPath(&mut path, std::ptr::null_mut(), 0).ok()?;
        _ = link.GetArguments(&mut args);
        _ = link.GetWorkingDirectory(&mut dir);
        let path = from_wide(&path);
        // Some installers' shortcuts name an icon file here instead of the program.
        if path.is_empty() || path.to_ascii_lowercase().contains("\\windows\\installer\\") {
            return None;
        }
        let dir = PathBuf::from(crate::shellops::expand_variables(&from_wide(&dir)));
        Some((path.into(), from_wide(&args).into(), dir.is_dir().then_some(dir)))
    }
}

fn run_shortcut(lnk: &OsStr) -> Result<(), Error> {
    let nothing = OsStr::new("");
    if !explorer_running() {
        return match read_shortcut(lnk) {
            Some((target, args, dir)) => start(&target, &args, dir.as_deref()),
            None => shell_execute(lnk, nothing, None, true),
        };
    }
    match shell_execute(lnk, nothing, None, true) {
        Err(e) if shell_is_missing(&e) => match read_shortcut(lnk) {
            Some((target, args, dir)) => start(&target, &args, dir.as_deref()),
            None => Err(e),
        },
        r => r,
    }
}

fn start_app(app: &App) -> Result<(), Error> {
    let mut first = None;
    if let Some(s) = &app.shortcut {
        match run_shortcut(s.as_ref()) {
            Err(e) if !cancelled(&e) => first = Some(e),
            r => return r,
        }
    }
    if let Some((exe, args)) = &app.program {
        match start(exe.as_ref(), args.as_ref(), Path::new(exe).parent()) {
            Err(e) if !cancelled(&e) => first = first.or(Some(e)),
            r => return r,
        }
    }
    if let Some(id) = app.target.strip_prefix("shell:AppsFolder\\").filter(|_| app.program.is_none()) {
        let store = unsafe {
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_ALL)
                .and_then(|m: IApplicationActivationManager| m.ActivateApplication(w(id).p(), None, AO_NONE))
        };
        match store {
            Ok(_) => return Ok(()),
            Err(e) => note(&format!("Store activation of {id} failed: {:#010x} {}", e.code().0, e.message())),
        }
    }
    shell_execute(app.target.as_ref(), OsStr::new(""), None, true).map_err(|e| if cancelled(&e) { e } else { first.unwrap_or(e) })
}

/// Tells the person why something didn't start, and offers Explorer if that is what's missing.
fn explain(name: &str, e: Error) {
    if cancelled(&e) {
        return;
    }
    note(&format!("{name} did not start: {:#010x} {}", e.code().0, e.message()));
    let top = MB_TOPMOST | MB_SETFOREGROUND;
    let not_found = [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].iter().any(|x| e.code() == x.to_hresult());
    if !explorer_running() && !not_found {
        let q = format!(
            "{name} can't start while Windows Explorer is closed. Store apps, Windows settings and a few other items need it.\n\nStart Windows Explorer now?"
        );
        if message(None, &q, MB_YESNO | MB_ICONQUESTION | top) == IDYES {
            start_explorer();
        }
        return;
    }
    let HRESULT(code) = e.code();
    message(None, &format!("{name} didn't start.\n\n{} ({code:#010x})", e.message()), MB_ICONWARNING | top);
}

pub fn launch(app: App) {
    std::thread::spawn(move || {
        let _com = Com::new();
        if let Err(e) = start_app(&app) {
            explain(&app.name, e);
        }
    });
}

/// Opens a file, folder, program or link the way a double-click would.
/// Runs on its own thread because the target may take a while to respond.
pub fn open(target: impl AsRef<OsStr>, args: &str, dir: Option<&Path>) {
    let mut target = target.as_ref().to_os_string();
    if target.len() >= 259 {
        target = short_path(Path::new(&target)).into_os_string();
    }
    let args = OsString::from(args);
    let dir = dir.map(Path::to_path_buf);
    std::thread::spawn(move || {
        let _com = Com::new();
        let name = target.to_string_lossy().into_owned();
        let r = if has_extension(&target, "lnk") {
            run_shortcut(&target)
        } else if explorer_running() && !RUNS_CODE.iter().any(|x| has_extension(&target, x)) && !name.starts_with("ms-settings:") {
            // Windows shows its own messages here, such as the choice of app for a file.
            _ = shell_execute(&target, &args, dir.as_deref(), false);
            Ok(())
        } else {
            start(&target, &args, dir.as_deref())
        };
        if let Err(e) = r {
            let short = if name.starts_with("ms-settings:") { "Windows settings".into() } else { Path::new(&target).file_name().unwrap_or(&target).to_string_lossy().into_owned() };
            explain(&short, e);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_missing_shell_from_a_missing_file() {
        assert!(shell_is_missing(&Error::from(REGDB_E_CLASSNOTREG)));
        for e in [ERROR_FILE_NOT_FOUND, ERROR_CANCELLED, ERROR_ACCESS_DENIED, ERROR_ELEVATION_REQUIRED] {
            assert!(!shell_is_missing(&Error::from(e.to_hresult())));
        }
        assert!(cancelled(&Error::from(ERROR_CANCELLED.to_hresult())));
    }

    #[test]
    fn opens_things_without_the_shell() {
        assert!(find_program("cmd").unwrap().ends_with("cmd.exe"));
        assert!(find_program("no-such-program").is_none());
        let r = without_shell(OsStr::new("cmd"), OsStr::new("/c exit"), None);
        assert!(matches!(r, Some(Ok(()))));
        assert!(open_command(".txt", false).unwrap().to_lowercase().contains(".exe"));
    }

    #[test]
    fn shortcut_starts_without_the_shell() {
        let _com = Com::new();
        let dir = std::env::temp_dir().join(format!("er-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lnk = dir.join("t.lnk");
        unsafe {
            let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            l.SetPath(w(system_tool("cmd.exe")).p()).unwrap();
            l.SetArguments(w!("/c echo ok> \"with space.txt\"")).unwrap();
            l.SetWorkingDirectory(w(&dir).p()).unwrap();
            l.cast::<IPersistFile>().unwrap().Save(w(&lnk).p(), true).unwrap();
        }
        let (exe, args, cwd) = read_shortcut(lnk.as_ref()).unwrap();
        start_directly(&exe, &args, cwd.as_deref()).unwrap();
        let made = dir.join("with space.txt");
        for _ in 0..50 {
            if made.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(made.exists());
        _ = std::fs::remove_dir_all(&dir);
    }
}
