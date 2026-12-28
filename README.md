# ExplorerRust

A small Windows 10 shell written in Rust: taskbar, search and file manager in one program.
It runs beside Explorer and does not register itself as the Windows shell.
Your own choices are kept in `%APPDATA%\ExplorerRust\settings.txt`.

## Installing

Run `ExplorerRust-Setup.exe`. It installs for you only, without administrator rights, into
`%LOCALAPPDATA%\Programs\ExplorerRust`, and adds **ExplorerRust** and **ExplorerRust Files** to the Start menu. Running a
newer setup replaces the older version and keeps your settings. Remove it under Windows **Settings, Apps**.
The program isn't signed, so Windows may show a blue warning: **More info**, then **Run anyway**.

The setup is the same program under another name: `explorer-rust.exe` also runs from any folder without installing.
`--install` and `--uninstall` do the same from a command line, and `--quiet` leaves out the questions.

## Starting it by hand

| Start it with | What you get |
|---|---|
| `explorer-rust.exe` | Taskbar at the top of the screen |
| `explorer-rust.exe --bottom` | Taskbar at the bottom, above the Windows one |
| `explorer-rust.exe --files [folder]` | Only the file manager |

To stop it, right-click the start button and choose **Quit ExplorerRust**.
If you didn't install it, delete the file and that settings folder to remove it. If it ever crashes, the reason is in `%LOCALAPPDATA%\ExplorerRust\crash.log`.

## What is on the taskbar

One bar per monitor, with pinned apps, open windows with live previews, tray icons (while Explorer is closed), network,
volume, battery and clock. The volume button also has play, next and previous; the clock opens a calendar. Right-click a window button or an app in search to pin it. Choose the theme, colour, position
and everything else under **ExplorerRust settings** in the start button's right-click menu.

## With Explorer closed

After about four seconds without Explorer, this program shows tray icons, apps' notifications and the desktop (wallpaper
and icons) itself, and offers its own virtual desktops: the numbers next to the tray, with **+** for a new one.
It hands them back as soon as Explorer returns.

Windows on another of these desktops are only hidden. They come back when you quit, when Explorer returns, or when the
program starts again after a crash. If Windows doesn't let the program read notifications, `launch.log` says so.

Normal programs start without Explorer. Store apps and Windows settings need it, because Windows itself runs them
through Explorer. Right-click the start button and choose **Start Windows Explorer** to bring it back.
Programs that didn't start are listed in `%LOCALAPPDATA%\ExplorerRust\launch.log`. It stays on your PC.
If the screen is ever empty: `Ctrl+Shift+Esc`, then File, Run new task, `explorer.exe`.

## Keys

- Anywhere: the Windows key or `Ctrl+Alt+Space` opens search, `Ctrl+Alt+V` opens the clipboard history
- Anywhere: `Alt+Tab` switches windows with previews. `Ctrl+Alt` and the number pad place a window: `4` and `6` are the left
  and right half, `8` and `2` top and bottom, `7 9 1 3` the corners, `5` the whole screen
- With Explorer closed: `Win+E` files, `Win+R` search, `Win+D` desktop, `Win` and arrows to place a window, `Win+Shift` and
  left or right to send it to the next monitor, `Win+Ctrl+D` new desktop, `Win+Ctrl` and left or right to change desktop,
  `Win+Ctrl+F4` to close it. While Explorer runs, Windows does these itself
- Search: `Enter` opens, `Ctrl+Enter` shows the file in its folder, `Esc` closes. Sums work too: `12,5*4+10%`
- Taskbar: click switches or minimizes, middle-click closes, right-click shows a menu
- Files: `Ctrl+T` new tab, `Ctrl+W` close tab, `Ctrl+Tab` next tab (middle-click a folder for a new tab), `Alt+P` preview,
  `Backspace` back, `Alt+Up` up, `Ctrl+L` address, `Ctrl+F` filter (then `Enter` searches names in subfolders, `Shift+Enter` searches inside files),
  `F2` rename (several files at once too), `Ctrl+Z` undo, `Del` recycle, `Shift+Del` delete for good, `Ctrl+Shift+N` new folder, `Ctrl+H` hidden files

## ZIP files

ZIP files open like folders, read-only. Copy files out with `Ctrl+C`, drag them (up to 50 MB), or right-click and extract.
Right-click normal files to compress them. Existing files are never replaced; new ones get a number. Archives with a
password can't be opened. Files taken out of a downloaded archive keep Windows' "came from the internet" mark.

## Finding things

- **Inside files**: text files up to 20 MB, Word, Excel, PowerPoint and OpenDocument files. Not PDF.
- **Duplicates**: right-click an empty spot, **Find duplicate files here**. Files are compared by their whole content. Select
  all extra copies from the same menu and delete them yourself; the oldest of each set stays unselected.
- **Folder sizes**: switch them on from the same menu or in the settings.

Files that are only in the cloud are left out of the first two, and hidden files are too unless they are shown.

## Undo

`Ctrl+Z` in the file manager or on the desktop takes back moves, copies, renames, new folders and items sent to the
Recycle Bin, up to 50 steps, until that window's program closes. Undoing a copy puts it in the Recycle Bin. Nothing is ever
overwritten, so copies and moves that replaced a file, and `Shift+Del`, can't be undone.

## Starting, crashing and updating

**Start with Windows** in the settings is off until you turn it on. It adds an ordinary startup entry for you and leaves
Windows' own shell alone. After a crash the taskbar starts again by itself; after four crashes in five minutes it stops trying
and brings Explorer back. Once a day it asks GitHub whether there is a newer release, and installs it only when you click.

## Moving files

Dragging moves files on the same disk and copies them to another one. `Ctrl` always copies, `Shift` always moves. Files can
be dropped on folders, tabs and the places on the left. Paths longer than 259 characters work too, without the Recycle Bin
and without a progress window, and an existing file is never replaced there.

## Build

On Windows with Rust installed: `cargo build --release`.
On Linux: `cargo build --release --target x86_64-pc-windows-gnu` (needs mingw-w64).
Tests for the matching, sorting and naming logic: `cargo test`.
