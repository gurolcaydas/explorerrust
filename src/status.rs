//! Volume and network: a background check, a volume slider and a list of known Wi-Fi networks.

use crate::util::*;
use std::cell::Cell;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::Networking::NetworkListManager::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Net {
    #[default]
    Off,
    /// Connected to a network, but not to the internet.
    Local,
    Wired,
    Wifi,
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Status {
    /// Percent and muted. None without a sound device.
    pub volume: Option<(u8, bool)>,
    pub net: Net,
}
impl Status {
    /// Small enough to travel in a window message.
    pub fn pack(self) -> usize {
        let v = self.volume.map_or(0xff, |(p, m)| p as usize | (m as usize) << 8);
        v | (self.net as usize) << 16
    }
    pub fn unpack(v: usize) -> Status {
        Status {
            volume: (v & 0xff != 0xff).then_some(((v & 0xff) as u8, v & 0x100 != 0)),
            net: [Net::Off, Net::Local, Net::Wired, Net::Wifi][v >> 16 & 3],
        }
    }
}

fn endpoint() -> windows::core::Result<IAudioEndpointVolume> {
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        all.GetDefaultAudioEndpoint(eRender, eMultimedia)?.Activate(CLSCTX_ALL, None)
    }
}

pub fn volume() -> Option<(u8, bool)> {
    unsafe {
        let e = endpoint().ok()?;
        let v = e.GetMasterVolumeLevelScalar().ok()?;
        Some(((v * 100.0).round().clamp(0.0, 100.0) as u8, e.GetMute().is_ok_and(|m| m.as_bool())))
    }
}
pub fn set_volume(percent: i32) {
    if let Ok(e) = endpoint() {
        unsafe {
            _ = e.SetMasterVolumeLevelScalar(percent.clamp(0, 100) as f32 / 100.0, std::ptr::null());
            _ = e.SetMute(percent <= 0, std::ptr::null());
        }
    }
}
pub fn toggle_mute() {
    if let Ok(e) = endpoint() {
        unsafe { _ = e.SetMute(!e.GetMute().is_ok_and(|m| m.as_bool()), std::ptr::null()) };
    }
}

fn network(list: &INetworkListManager) -> Net {
    let c = unsafe { list.GetConnectivity() }.unwrap_or_default().0;
    if c == 0 {
        return Net::Off;
    }
    if c & (NLM_CONNECTIVITY_IPV4_INTERNET.0 | NLM_CONNECTIVITY_IPV6_INTERNET.0) == 0 {
        return Net::Local;
    }
    // Looks up which adapter leads to the internet. Nothing is sent.
    const ANY_PUBLIC_ADDRESS: u32 = 0x0808_0808;
    const WIFI: u32 = 71;
    unsafe {
        let mut index = 0;
        let mut row = MIB_IF_ROW2::default();
        if GetBestInterface(ANY_PUBLIC_ADDRESS, &mut index) == 0 {
            row.InterfaceIndex = index;
            if GetIfEntry2(&mut row).is_ok() && row.Type == WIFI {
                return Net::Wifi;
            }
        }
    }
    Net::Wired
}

/// Checks once a second and reports only changes.
pub fn watch(to: HWND, message: u32) {
    let to = raw(to);
    std::thread::spawn(move || {
        let _com = Com::new();
        let list: Option<INetworkListManager> = unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL) }.ok();
        let mut last = None;
        loop {
            let now = Status { volume: volume(), net: list.as_ref().map_or(Net::Off, network) };
            if last != Some(now) {
                last = Some(now);
                if unsafe { PostMessageW(Some(hwnd(to)), message, WPARAM(now.pack()), LPARAM(0)) }.is_err() {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
}

// ---- Volume slider ----

thread_local!(static SLIDER: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) });

pub fn show_slider(anchor: RECT) {
    unsafe {
        let mut h = SLIDER.get();
        if h.is_invalid() {
            register(w!("ExplorerRustVolume"), Some(slider_proc), CS_DROPSHADOW);
            h = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST, w!("ExplorerRustVolume"), w!("Volume"), WS_POPUP, 0, 0, 10, 10, None,
                None, Some(hinst()), None,
            )
            .unwrap_or_default();
            SLIDER.set(h);
            round_corners(h);
        }
        if IsWindowVisible(h).as_bool() {
            _ = ShowWindow(h, SW_HIDE);
            return;
        }
        _ = SetWindowPos(h, None, anchor.left, anchor.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        crate::popup::place(h, anchor, scale(h, 280), scale(h, 56));
        _ = SetForegroundWindow(h);
    }
}

fn track(h: HWND) -> RECT {
    let r = client(h);
    let s = |v| scale(h, v);
    RECT { left: s(50), right: r.right - s(58), top: r.bottom / 2 - s(2), bottom: r.bottom / 2 + s(2) }
}

extern "system" fn slider_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let s = |v| scale(h, v);
    let drag = |x: i32| {
        let t = track(h);
        set_volume(((x - t.left) * 100 + (t.right - t.left) / 2) / (t.right - t.left).max(1));
        redraw(h);
    };
    unsafe {
        match m {
            WM_PAINT => paint(h, |dc, r| {
                fill(dc, &r, line());
                fill(dc, &RECT { left: 1, top: 1, right: r.right - 1, bottom: r.bottom - 1 }, panel());
                let font = make_font(h, 13, 400);
                match volume() {
                    Some((v, mute)) => {
                        draw_volume(dc, h, rect(0, 0, s(50), r.bottom), Some((v, mute)), ink());
                        let t = track(h);
                        round(dc, &t, s(4), line());
                        let x = t.left + (t.right - t.left) * v as i32 / 100;
                        round(dc, &RECT { right: x, ..t }, s(4), if mute { muted() } else { accent() });
                        let k = s(7);
                        round(dc, &rect(x - k, r.bottom / 2 - k, 2 * k, 2 * k), 2 * k, if mute { muted() } else { accent() });
                        text(dc, font, &format!("{v}%"), rect(r.right - s(52), 0, s(42), r.bottom), ink(), DT_RIGHT);
                    }
                    None => text(dc, font, "No sound device", RECT { left: s(16), ..r }, muted(), DT_LEFT),
                }
                _ = DeleteObject(font.into());
            }),
            WM_ERASEBKGND => return LRESULT(1),
            WM_LBUTTONDOWN if lo(lp.0) < s(42) => {
                toggle_mute();
                redraw(h);
            }
            WM_LBUTTONDOWN => {
                SetCapture(h);
                drag(lo(lp.0));
            }
            WM_MOUSEMOVE if GetCapture() == h => drag(lo(lp.0)),
            WM_LBUTTONUP => _ = ReleaseCapture(),
            WM_MOUSEWHEEL => {
                step_volume(hi(wp.0 as isize) > 0);
                redraw(h);
            }
            WM_KEYDOWN => {
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_LEFT | VK_DOWN => step_volume(false),
                    VK_RIGHT | VK_UP => step_volume(true),
                    VK_SPACE => toggle_mute(),
                    VK_ESCAPE => _ = ShowWindow(h, SW_HIDE),
                    _ => {}
                }
                redraw(h);
            }
            WM_ACTIVATE if (wp.0 & 0xffff) as u32 == WA_INACTIVE => _ = ShowWindow(h, SW_HIDE),
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}

pub fn step_volume(up: bool) {
    if let Some((v, _)) = volume() {
        set_volume(v as i32 + if up { 2 } else { -2 });
    }
}

// ---- Drawing ----

fn symbol(dc: HDC, h: HWND, r: RECT, glyph: &str, fallback: &str, c: COLORREF) {
    let (font, t) = match symbol_font(h, 15) {
        Some(f) => (f, glyph),
        None => (make_font(h, 11, 400), fallback),
    };
    text(dc, font, t, r, c, DT_CENTER);
    unsafe { _ = DeleteObject(font.into()) };
}

pub fn draw_volume(dc: HDC, h: HWND, r: RECT, v: Option<(u8, bool)>, c: COLORREF) {
    let glyph = match v {
        None | Some((_, true)) => "\u{e74f}",
        Some((0, _)) => "\u{e992}",
        Some((1..=33, _)) => "\u{e993}",
        Some((34..=66, _)) => "\u{e994}",
        Some(_) => "\u{e995}",
    };
    symbol(dc, h, r, glyph, if matches!(v, None | Some((_, true))) { "mute" } else { "vol" }, c);
}
pub fn draw_network(dc: HDC, h: HWND, r: RECT, n: Net, c: COLORREF) {
    let (glyph, fallback) = match n {
        Net::Off => ("\u{f384}", "off"),
        Net::Local => ("\u{e839}", "net?"),
        Net::Wired => ("\u{e839}", "net"),
        Net::Wifi => ("\u{e701}", "wifi"),
    };
    symbol(dc, h, r, glyph, fallback, if n == Net::Off || n == Net::Local { muted() } else { c });
}

// ---- Wi-Fi ----

struct Wifi {
    handle: HANDLE,
}
impl Drop for Wifi {
    fn drop(&mut self) {
        unsafe { WlanCloseHandle(self.handle, None) };
    }
}

struct Network {
    adapter: windows::core::GUID,
    name: String,
    profile: [u16; 256],
    signal: u32,
    connected: bool,
}

fn networks(w: &Wifi) -> Vec<Network> {
    const CONNECTED: u32 = 1;
    const HAS_PROFILE: u32 = 2;
    let mut out: Vec<Network> = Vec::new();
    unsafe {
        let mut adapters = std::ptr::null_mut();
        if WlanEnumInterfaces(w.handle, None, &mut adapters) != 0 || adapters.is_null() {
            return out;
        }
        let a = std::slice::from_raw_parts((*adapters).InterfaceInfo.as_ptr(), (*adapters).dwNumberOfItems as usize);
        for a in a {
            let mut list = std::ptr::null_mut();
            if WlanGetAvailableNetworkList(w.handle, &a.InterfaceGuid, 0, None, &mut list) != 0 || list.is_null() {
                continue;
            }
            for n in std::slice::from_raw_parts((*list).Network.as_ptr(), (*list).dwNumberOfItems as usize) {
                let ssid = &n.dot11Ssid.ucSSID[..(n.dot11Ssid.uSSIDLength as usize).min(32)];
                // Networks without a saved password can't be joined from here.
                if n.dwFlags & HAS_PROFILE == 0 || ssid.is_empty() {
                    continue;
                }
                let name = String::from_utf8_lossy(ssid).into_owned();
                if !out.iter().any(|o| o.name == name && o.adapter == a.InterfaceGuid) {
                    out.push(Network {
                        adapter: a.InterfaceGuid, name, profile: n.strProfileName, signal: n.wlanSignalQuality,
                        connected: n.dwFlags & CONNECTED != 0,
                    });
                }
            }
            WlanFreeMemory(list as *const _);
        }
        WlanFreeMemory(adapters as *const _);
    }
    out.sort_by_key(|n| (!n.connected, std::cmp::Reverse(n.signal)));
    out
}

pub fn network_menu(owner: HWND, at: POINT) {
    let explorer = crate::launch::explorer_running();
    let mut handle = HANDLE::default();
    let mut version = 0;
    let wifi = (unsafe { WlanOpenHandle(2, None, &mut version, &mut handle) } == 0).then_some(Wifi { handle });
    let list = wifi.as_ref().map(networks).unwrap_or_default();
    let labels: Vec<String> = list
        .iter()
        .take(20)
        .map(|n| format!("{}{}\t{}%", if n.connected { "\u{2713} " } else { "" }, n.name.replace('&', "&&"), n.signal))
        .collect();
    let mut items: Vec<(usize, &str)> = labels.iter().enumerate().map(|(i, l)| (i + 1, l.as_str())).collect();
    if list.is_empty() {
        items.push((0, if wifi.is_some() { "No saved Wi-Fi network in range" } else { "No Wi-Fi adapter" }));
    }
    items.push((0, ""));
    if list.iter().any(|n| n.connected) {
        items.push((100, "Disconnect Wi-Fi"));
    }
    items.push((101, if explorer { "Network settings" } else { "Network settings (needs Explorer)" }));
    let id = crate::shellops::popup(owner, at, &items);
    let failed = match (id, &wifi) {
        (1..=20, Some(w)) => {
            let n = &list[id - 1];
            let p = WLAN_CONNECTION_PARAMETERS {
                wlanConnectionMode: wlan_connection_mode_profile,
                strProfile: windows::core::PCWSTR(n.profile.as_ptr()),
                dot11BssType: dot11_BSS_type_any,
                ..Default::default()
            };
            unsafe { WlanConnect(w.handle, &n.adapter, &p, None) }
        }
        (100, Some(w)) => list.iter().find(|n| n.connected).map_or(0, |n| unsafe { WlanDisconnect(w.handle, &n.adapter, None) }),
        (101, _) => {
            crate::launch::open("ms-settings:network", "", None);
            0
        }
        _ => 0,
    };
    if failed != 0 {
        message(None, &format!("Windows could not change the Wi-Fi connection (error {failed})."), MB_ICONWARNING | MB_TOPMOST);
    }
}
