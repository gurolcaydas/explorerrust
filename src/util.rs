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

#[derive(Clone, Copy)]
pub struct Theme {
    pub light: bool,
    pub accent: COLORREF,
}
static THEME: std::sync::RwLock<Theme> = std::sync::RwLock::new(Theme { light: false, accent: rgb(226, 112, 62) });

pub fn set_theme(t: Theme) {
    *THEME.write().unwrap() = t;
}
pub fn theme() -> Theme {
    *THEME.read().unwrap()
}
fn pick(dark: COLORREF, light: COLORREF) -> COLORREF {
    if theme().light { light } else { dark }
}
pub fn bg() -> COLORREF {
    pick(rgb(28, 28, 32), rgb(250, 250, 251))
}
pub fn panel() -> COLORREF {
    pick(rgb(36, 36, 41), rgb(238, 238, 241))
}
pub fn field() -> COLORREF {
    pick(rgb(48, 48, 55), rgb(255, 255, 255))
}
pub fn hover() -> COLORREF {
    pick(rgb(55, 55, 63), rgb(224, 224, 230))
}
pub fn line() -> COLORREF {
    pick(rgb(62, 62, 70), rgb(208, 208, 214))
}
pub fn ink() -> COLORREF {
    pick(rgb(236, 236, 240), rgb(28, 28, 32))
}
pub fn muted() -> COLORREF {
    pick(rgb(160, 160, 170), rgb(98, 98, 108))
}
pub fn accent() -> COLORREF {
    theme().accent
}
/// The accent color, thinned out over the background.
pub fn chosen() -> COLORREF {
    mix(bg(), accent(), if theme().light { 26 } else { 24 })
}
/// `percent` of the second color over the first.
pub fn mix(a: COLORREF, b: COLORREF, percent: u32) -> COLORREF {
    let part = |shift: u32| {
        let (x, y) = (a.0 >> shift & 255, b.0 >> shift & 255);
        ((x * (100 - percent) + y * percent) / 100) << shift
    };
    COLORREF(part(0) | part(8) | part(16))
}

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

/// Text over several lines.
pub fn paragraph(dc: HDC, font: HFONT, s: &str, r: RECT, c: COLORREF) {
    let mut buf: Vec<u16> = s.encode_utf16().collect();
    if buf.is_empty() {
        return;
    }
    let mut r = r;
    unsafe {
        let old = SelectObject(dc, font.into());
        SetTextColor(dc, c);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(dc, &mut buf, &mut r, DT_NOPREFIX | DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS);
        SelectObject(dc, old);
    }
}

/// The font with Windows 10's own symbols, when this PC has it.
pub fn symbol_font(h: HWND, px: i32) -> Option<HFONT> {
    unsafe {
        let name = w!("Segoe MDL2 Assets");
        let f = CreateFontW(
            -scale(h, px), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY, 0, name,
        );
        let dc = GetDC(Some(h));
        let old = SelectObject(dc, f.into());
        let mut face = [0u16; 64];
        GetTextFaceW(dc, Some(&mut face));
        SelectObject(dc, old);
        ReleaseDC(Some(h), dc);
        if from_wide(&face).eq_ignore_ascii_case(&name.to_string().unwrap_or_default()) {
            return Some(f);
        }
        _ = DeleteObject(f.into());
        None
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

/// Lays a see-through color over an area.
pub fn shade(dc: HDC, r: &RECT, c: COLORREF, alpha: u8) {
    unsafe {
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, 1, 1);
        let old = SelectObject(mem, bmp.into());
        SetPixel(mem, 0, 0, c);
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: 0 };
        _ = AlphaBlend(dc, r.left, r.top, r.right - r.left, r.bottom - r.top, mem, 0, 0, 1, 1, blend);
        SelectObject(mem, old);
        _ = DeleteObject(bmp.into());
        _ = DeleteDC(mem);
    }
}

/// Draws a 32-bit bitmap with transparency, scaled into a square.
pub fn draw_bitmap(dc: HDC, bmp: HBITMAP, x: i32, y: i32, size: i32) {
    blend(dc, bmp, &rect(x, y, size, size));
}
fn blend(dc: HDC, bmp: HBITMAP, r: &RECT) {
    unsafe {
        let mut info = BITMAP::default();
        if GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as *mut _)) == 0 {
            return;
        }
        let mem = CreateCompatibleDC(Some(dc));
        let old = SelectObject(mem, bmp.into());
        SetStretchBltMode(dc, HALFTONE);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8,
        };
        _ = AlphaBlend(dc, r.left, r.top, r.right - r.left, r.bottom - r.top, mem, 0, 0, info.bmWidth, info.bmHeight.abs(), blend);
        SelectObject(mem, old);
        _ = DeleteDC(mem);
    }
}

pub fn dark_frame(h: HWND) {
    let on: i32 = !theme().light as i32;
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
    let mut path = path;
    if !real {
        f |= SHGFI_USEFILEATTRIBUTES;
        // Only the name matters then, and a very long path would fail.
        path = path.file_name().map_or(path, Path::new);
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

/// The large icon of an existing program or file.
pub fn file_icon(path: &str) -> HICON {
    let mut i = SHFILEINFOW::default();
    unsafe {
        SHGetFileInfoW(
            w(path).p(), Default::default(), Some(&mut i), size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    i.hIcon
}

/// The icon the Start menu would show for an app or shortcut.
pub fn item_bitmap(parsing_name: &str, px: i32) -> Option<HBITMAP> {
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(w(parsing_name).p(), None).ok()?;
        f.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY).ok().and_then(usable)
    }
    .or_else(|| {
        let i = file_icon(parsing_name);
        let b = icon_bitmap(i, px);
        unsafe { _ = DestroyIcon(i) };
        b
    })
}

/// A small picture of a file's contents, or its icon when it has none.
pub fn thumbnail(path: &Path, px: i32) -> Option<HBITMAP> {
    let picture = unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(w(path).p(), None)
            .and_then(|f| f.GetImage(SIZE { cx: px, cy: px }, SIIGBF_RESIZETOFIT))
    };
    picture.ok().and_then(usable).or_else(|| item_bitmap(&path.to_string_lossy(), px.min(64)))
}

fn header(cx: i32, cy: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: cx, biHeight: -cy, biPlanes: 1, biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Some pictures come without transparency information, which would draw them as ghosts, and some come empty.
fn usable(b: HBITMAP) -> Option<HBITMAP> {
    unsafe {
        let mut m = BITMAP::default();
        GetObjectW(b.into(), size_of::<BITMAP>() as i32, Some(&mut m as *mut _ as *mut _));
        let (cx, cy) = (m.bmWidth, m.bmHeight.abs());
        let mut px = vec![0u32; (cx * cy).max(0) as usize];
        let dc = CreateCompatibleDC(None);
        GetDIBits(dc, b, 0, cy as u32, Some(px.as_mut_ptr() as *mut _), &mut header(cx, cy), DIB_RGB_COLORS);
        _ = DeleteDC(dc);
        if px.iter().any(|p| p >> 24 != 0) {
            return Some(b);
        }
        _ = DeleteObject(b.into());
        if px.iter().all(|p| *p == 0) {
            return None;
        }
        px.iter_mut().for_each(|p| *p |= 0xff00_0000);
        let (new, bits) = blank_bitmap(cx, cy)?;
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits, px.len());
        Some(new)
    }
}

/// A transparent bitmap and its pixels.
fn blank_bitmap(cx: i32, cy: i32) -> Option<(HBITMAP, *mut u32)> {
    let mut bits = std::ptr::null_mut();
    let b = unsafe { CreateDIBSection(None, &header(cx, cy), DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    (!bits.is_null()).then_some((b, bits as *mut u32))
}

fn icon_bitmap(i: HICON, px: i32) -> Option<HBITMAP> {
    if i.is_invalid() {
        return None;
    }
    unsafe {
        let (b, bits) = blank_bitmap(px, px)?;
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, b.into());
        _ = DrawIconEx(dc, 0, 0, i, px, px, 0, None, DI_NORMAL);
        _ = GdiFlush();
        SelectObject(dc, old);
        _ = DeleteDC(dc);
        // Old icons have a mask instead of transparency.
        let v = std::slice::from_raw_parts_mut(bits, (px * px) as usize);
        if v.iter().all(|p| p >> 24 == 0) {
            v.iter_mut().filter(|p| **p != 0).for_each(|p| *p |= 0xff00_0000);
        }
        Some(b)
    }
}

/// Draws a picture in the middle of a space, made smaller if it has to be.
pub fn draw_fit(dc: HDC, bmp: HBITMAP, r: &RECT) {
    let mut m = BITMAP::default();
    if unsafe { GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some(&mut m as *mut _ as *mut _)) } == 0 {
        return;
    }
    let (cx, cy) = (m.bmWidth.max(1), m.bmHeight.abs().max(1));
    let (sx, sy) = (r.right - r.left, r.bottom - r.top);
    let k = (sx as f64 / cx as f64).min(sy as f64 / cy as f64).min(1.0);
    let (tx, ty) = (((cx as f64 * k) as i32).max(1), ((cy as f64 * k) as i32).max(1));
    blend(dc, bmp, &rect(r.left + (sx - tx) / 2, r.top + (sy - ty) / 2, tx, ty));
}

/// Windows needs this form for paths longer than 259 characters.
pub fn long(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s.encode_utf16().count() < 248 || s.starts_with("\\\\?\\") {
        p.to_path_buf()
    } else if let Some(share) = s.strip_prefix("\\\\") {
        PathBuf::from(format!("\\\\?\\UNC\\{share}"))
    } else {
        PathBuf::from(format!("\\\\?\\{s}"))
    }
}

/// The old 8.3 name of a long path, for programs that can't open the long one.
pub fn short_path(p: &Path) -> PathBuf {
    let mut b = vec![0u16; 4096];
    let n = unsafe { GetShortPathNameW(w(long(p)).p(), Some(&mut b)) } as usize;
    if n == 0 || n >= b.len() {
        return p.to_path_buf();
    }
    let s = from_wide(&b);
    PathBuf::from(s.strip_prefix("\\\\?\\").unwrap_or(&s))
}

pub fn process_path(pid: u32) -> String {
    use windows::Win32::System::Threading::*;
    let mut buf = [0u16; 1024];
    let mut n = buf.len() as u32;
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        _ = CloseHandle(p);
        if ok { from_wide(&buf) } else { String::new() }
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
