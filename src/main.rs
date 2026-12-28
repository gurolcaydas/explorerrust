#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg_attr(not(windows), allow(dead_code))]
mod core;
#[cfg_attr(not(windows), allow(dead_code))]
mod logic;

#[cfg(windows)]
mod bar;
#[cfg(windows)]
mod drop;
#[cfg(windows)]
mod files;
#[cfg(windows)]
mod index;
#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod launcher;
#[cfg(windows)]
mod shellops;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod keys;
#[cfg(windows)]
mod longops;
#[cfg(windows)]
mod popup;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod settings_ui;
#[cfg(windows)]
mod status;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod rename_ui;
#[cfg(windows)]
mod undo;
#[cfg(windows)]
mod update;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod find;
#[cfg(windows)]
mod zips;
#[cfg(windows)]
mod calendar;
#[cfg(windows)]
mod media;
#[cfg(windows)]
mod notify;
#[cfg(windows)]
mod snap;
#[cfg(windows)]
mod spaces;
#[cfg(windows)]
mod switcher;
#[cfg(windows)]
mod util;

#[cfg(not(windows))]
fn main() {
    eprintln!("ExplorerRust only runs on Windows. Build it with --target x86_64-pc-windows-gnu.");
}

#[cfg(windows)]
fn main() {
    use windows::Win32::System::Ole::OleInitialize;
    log_crashes();
    unsafe { _ = OleInitialize(None) };
    settings::load();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|a| a.to_str()) {
        Some("--files") => files::run(args.get(1).map(Into::into)),
        Some("--bottom") => bar::run(true),
        Some("--watch") => {
            let pid = args.get(1).and_then(|a| a.to_str()?.parse().ok());
            watch::run(pid.unwrap_or(0), args.get(2).is_some_and(|a| a == "--bottom"))
        }
        Some("--install") => install::install(args.iter().any(|a| a == "--quiet")),
        Some("--uninstall") => install::uninstall(args.iter().any(|a| a == "--quiet")),
        None if install::is_setup() => install::install(false),
        None => bar::run(false),
        Some(_) => {
            util::message(
                None,
                "Usage:\n\nexplorer-rust.exe\tTaskbar at the top of the screen\nexplorer-rust.exe --bottom\tTaskbar at the bottom\nexplorer-rust.exe --files [folder]\tFile manager",
                Default::default(),
            );
        }
    }
}

/// There is no console to print to, so a crash leaves its reason in a file.
#[cfg(windows)]
fn log_crashes() {
    std::panic::set_hook(Box::new(|info| {
        use std::io::Write;
        let Some(dir) = std::env::var_os("LOCALAPPDATA") else { return };
        let dir = std::path::Path::new(&dir).join("ExplorerRust");
        _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
            _ = writeln!(f, "{} {info}", env!("CARGO_PKG_VERSION"));
        }
    }));
}
