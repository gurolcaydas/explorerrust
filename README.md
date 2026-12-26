# ExplorerRust

A small Windows 10 shell written in Rust: taskbar, search and file manager in one program.
It runs beside Explorer and does not change any Windows setting.

| Start it with | What you get |
|---|---|
| `explorer-rust.exe` | Taskbar at the top of the screen |
| `explorer-rust.exe --bottom` | Taskbar at the bottom, above the Windows one |
| `explorer-rust.exe --files [folder]` | Only the file manager |

To stop it, right-click the start button and choose **Quit ExplorerRust**.
To remove it, delete the file. If it ever crashes, the reason is in `%LOCALAPPDATA%\ExplorerRust\crash.log`.

## With Explorer closed

Normal programs start without Explorer. Store apps and Windows settings need it, because Windows itself runs them
through Explorer. Right-click the start button and choose **Start Windows Explorer** to bring it back.
Programs that didn't start are listed in `%LOCALAPPDATA%\ExplorerRust\launch.log`. It stays on your PC.
If the screen is ever empty: `Ctrl+Shift+Esc`, then File, Run new task, `explorer.exe`.

## Keys

- Anywhere: `Ctrl+Alt+Space` opens search
- Search: `Enter` opens, `Ctrl+Enter` shows the file in its folder, `Esc` closes
- Taskbar: click switches or minimizes, middle-click closes, right-click shows a menu
- Files: `Backspace` back, `Alt+Up` up, `Ctrl+L` address, `Ctrl+F` filter (then `Enter` searches subfolders),
  `F2` rename, `Del` recycle, `Shift+Del` delete for good, `Ctrl+Shift+N` new folder, `Ctrl+H` hidden files

## Not there yet

Tray icons, volume, pinned apps, the desktop itself, taskbars on extra monitors, thumbnails, moving files by dragging
(dragging copies), and paths longer than 259 characters for copy, move and delete.

## Build

On Windows with Rust installed: `cargo build --release`.
On Linux: `cargo build --release --target x86_64-pc-windows-gnu` (needs mingw-w64).
Tests for the matching, sorting and naming logic: `cargo test`.
