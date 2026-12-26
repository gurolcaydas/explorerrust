//! Small helpers over the Windows API shared by every window.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const APP_NAME: &str = "ExplorerRust";

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
pub const BG: COLORREF = rgb(28, 28, 32);
pub const PANEL: COLORREF = rgb(36, 36, 41);
pub const FIELD: COLORREF = rgb(48, 48, 55);
pub const HOVER: COLORREF = rgb(55, 55, 63);
pub const SELECTED: COLORREF = rgb(74, 58, 52);
pub const LINE: COLORREF = rgb(62, 62, 70);
pub const TEXT: COLORREF = rgb(236, 236, 240);
pub const MUTED: COLORREF = rgb(160, 160, 170);
pub const ACCENT: COLORREF = rgb(226, 112, 62);

/// A NUL-terminated UTF-16 string that lives long enough to be passed to Windows.
pub struct W(pub Vec<u16>);
impl W {
    pub fn p(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
}
pub fn w(s: impl AsRef<OsStr>) -> W {
    W(s.as_ref().encode_wide().chain([0]).collect())
}
pub fn from_wide(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())])
}

pub fn hinst() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).unwrap_or_default().into() }
}
pub fn app_icon() -> HICON {
    unsafe { LoadIconW(Some(hinst()), PCWSTR(1 as *const u16)).unwrap_or_default() }
}

/// Handles cross threads as plain numbers.
pub fn raw(h: HWND) -> isize {
    h.0 as isize
}
pub fn hwnd(v: isize) -> HWND {
    HWND(v as *mut _)
}

pub fn lo(l: isize) -> i32 {
    l as i16 as i32
}
pub fn hi(l: isize) -> i32 {
    (l >> 16) as i16 as i32
}

/// Scales a size designed for 96 DPI to the window's monitor.
pub fn scale(h: HWND, v: i32) -> i32 {
    let dpi = unsafe { GetDpiForWindow(h) }.max(96) as i32;
    (v * dpi + 48) / 96
}

pub fn make_font(h: HWND, px: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -scale(h, px), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"),
        )
    }
}

pub fn client(h: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe { _ = GetClientRect(h, &mut r) };
    r
}
pub fn rect(x: i32, y: i32, cx: i32, cy: i32) -> RECT {
    RECT { left: x, top: y, right: x + cx, bottom: y + cy }
}
pub fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}
pub fn redraw(h: HWND) {
    unsafe { _ = InvalidateRect(Some(h), None, false) };
}

pub fn fill(dc: HDC, r: &RECT, c: COLORREF) {
    unsafe {
        SetDCBrushColor(dc, c);
        FillRect(dc, r, HBRUSH(GetStockObject(DC_BRUSH).0));
    }
}
pub fn round(dc: HDC, r: &RECT, radius: i32, c: COLORREF) {
    unsafe {
        SetDCBrushColor(dc, c);
        SetDCPenColor(dc, c);
        let b = SelectObject(dc, GetStockObject(DC_BRUSH));
        let p = SelectObject(dc, GetStockObject(DC_PEN));
        _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(dc, b);
        SelectObject(dc, p);
    }
}
pub fn text(dc: HDC, font: HFONT, s: &str, r: RECT, c: COLORREF, flags: DRAW_TEXT_FORMAT) {
    let mut buf: Vec<u16> = s.encode_utf16().collect();
    if buf.is_empty() {
        return;
    }
    let mut r = r;
    unsafe {
        let old = SelectObject(dc, font.into());
        SetTextColor(dc, c);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(dc, &mut buf, &mut r, flags | DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        SelectObject(dc, old);
    }
}

/// Paints through an off-screen bitmap, so nothing flickers.
pub fn paint(h: HWND, draw: impl FnOnce(HDC, RECT)) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        let r = client(h);
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, r.right.max(1), r.bottom.max(1));
        let old = SelectObject(mem, bmp.into());
        draw(mem, r);
        _ = BitBlt(dc, 0, 0, r.right, r.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        _ = DeleteObject(bmp.into());
        _ = DeleteDC(mem);
        _ = EndPaint(h, &ps);
    }
}

/// Draws a 32-bit bitmap with transparency, scaled into a square.
pub fn draw_bitmap(dc: HDC, bmp: HBITMAP, x: i32, y: i32, size: i32) {
    unsafe {
        let mut info = BITMAP::default();
        if GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as *mut _)) == 0 {
            return;
        }
        let mem = CreateCompatibleDC(Some(dc));
        let old = SelectObject(mem, bmp.into());
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8,
        };
        _ = AlphaBlend(dc, x, y, size, size, mem, 0, 0, info.bmWidth, info.bmHeight.abs(), blend);
        SelectObject(mem, old);
        _ = DeleteDC(mem);
    }
}

pub fn dark_frame(h: HWND) {
    let on: i32 = 1;
    unsafe {
        if DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as *const _, 4).is_err() {
            // Windows 10 before version 2004 used another number for the same setting.
            _ = DwmSetWindowAttribute(h, DWMWINDOWATTRIBUTE(19), &on as *const _ as *const _, 4);
        }
    }
}
/// Only Windows 11 has this; Windows 10 ignores it.
pub fn round_corners(h: HWND) {
    let v = DWMWCP_ROUND.0;
    unsafe { _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &v as *const _ as *const _, 4) };
}

pub fn register(class: PCWSTR, proc: WNDPROC, extra: WNDCLASS_STYLES) {
    unsafe {
        RegisterClassW(&WNDCLASSW {
            style: CS_DBLCLKS | extra,
            lpfnWndProc: proc,
            hInstance: hinst(),
            hIcon: app_icon(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        });
    }
}

pub fn message(owner: Option<HWND>, body: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(owner, w(body).p(), w(APP_NAME).p(), style) }
}

pub fn window_text(h: HWND) -> String {
    unsafe {
        let mut b = vec![0u16; GetWindowTextLengthW(h) as usize + 1];
        let n = GetWindowTextW(h, &mut b) as usize;
        String::from_utf16_lossy(&b[..n])
    }
}

/// COM for a background thread, released when dropped.
pub struct Com;
impl Com {
    pub fn new() -> Com {
        unsafe { _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Com
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

pub fn open_file_manager(path: Option<&Path>) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut c = std::process::Command::new(exe);
    c.arg("--files");
    if let Some(p) = path {
        c.arg(p);
    }
    if let Err(e) = c.spawn() {
        message(None, &format!("Could not open the file manager.\n\n{e}"), MB_ICONWARNING);
    }
}

pub fn system_tool(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    PathBuf::from(root).join("System32").join(name)
}

/// What the shell calls a path, plus its small icon.
pub struct ShellInfo {
    pub name: String,
    pub kind: String,
    pub image: i32,
}
/// With `real` false only the name's extension is looked at and the disk is not touched.
pub fn shell_info(path: &Path, is_dir: bool, real: bool) -> ShellInfo {
    let mut i = SHFILEINFOW::default();
    let mut f = SHGFI_DISPLAYNAME | SHGFI_TYPENAME | SHGFI_SYSICONINDEX | SHGFI_SMALLICON;
    if !real {
        f |= SHGFI_USEFILEATTRIBUTES;
    }
    let attr = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    unsafe { SHGetFileInfoW(w(path).p(), attr, Some(&mut i), size_of::<SHFILEINFOW>() as u32, f) };
    ShellInfo { name: from_wide(&i.szDisplayName), kind: from_wide(&i.szTypeName), image: i.iIcon }
}
pub fn type_icon(path: &Path, is_dir: bool, small: bool) -> HICON {
    let mut i = SHFILEINFOW::default();
    let attr = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    let size = if small { SHGFI_SMALLICON } else { SHGFI_LARGEICON };
    unsafe {
        SHGetFileInfoW(
            w(path).p(), attr, Some(&mut i), size_of::<SHFILEINFOW>() as u32,
            SHGFI_USEFILEATTRIBUTES | SHGFI_ICON | size,
        )
    };
    i.hIcon
}

/// The icon the Start menu would show for an app or shortcut.
pub fn item_bitmap(parsing_name: &str, px: i32) -> Option<HBITMAP> {
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(w(parsing_name).p(), None).ok()?;
        f.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY).ok()
    }
}

pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

pub fn drives() -> Vec<(PathBuf, u32)> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let p = PathBuf::from(format!("{}:\\", (b'A' + i) as char));
            let t = unsafe { GetDriveTypeW(w(&p).p()) };
            (p, t)
        })
        .collect()
}
