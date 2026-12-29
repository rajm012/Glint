//! Wi-Fi networks and the Wi-Fi and Bluetooth switches. All of it can block, so it lives on a worker.
use std::sync::mpsc::{channel, Sender};
use windows::core::PCWSTR;
use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::IpHelper::GetBestInterface;
use windows::Win32::NetworkManagement::WiFi::*;

#[derive(Clone, PartialEq, Debug)]
pub struct Network {
    pub ssid: String,
    pub profile: String,
    pub signal: u32,
    pub secure: bool,
    pub connected: bool,
}
#[derive(Clone, Default, PartialEq)]
pub struct State {
    /// None when the machine has no such radio.
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub online: bool,
    pub signal: Option<(String, u32)>,
    pub list: Vec<Network>,
}
pub enum Ask {
    Status,
    Scan,
    Connect(String),
    Wifi(bool),
    Bluetooth(bool),
}

pub fn worker(h: isize, msg: u32) -> Sender<Ask> {
    let (tx, rx) = channel::<Ask>();
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let mut s = State::default();
        while let Ok(a) = rx.recv() {
            let list = !matches!(a, Ask::Status);
            match a {
                Ask::Connect(p) => with_wlan(|w, g| connect(w, g, &p)),
                Ask::Wifi(on) => switch(RadioKind::WiFi, on),
                Ask::Bluetooth(on) => switch(RadioKind::Bluetooth, on),
                Ask::Scan => with_wlan(|w, g| unsafe {
                    WlanScan(w, g, None, None, None);
                }),
                Ask::Status => {}
            }
            s.wifi = radio(RadioKind::WiFi);
            s.bluetooth = radio(RadioKind::Bluetooth);
            let mut i = 0;
            s.online = unsafe { GetBestInterface(u32::from_ne_bytes([1, 1, 1, 1]), &mut i) } == 0;
            s.signal = None;
            with_wlan(|w, g| {
                s.signal = current(w, g);
                if list {
                    s.list = networks(w, g);
                }
            });
            crate::ui::post(h, msg, Box::new(s.clone()));
        }
    });
    tx
}

fn radios(kind: RadioKind) -> Vec<Radio> {
    let all = || -> windows::core::Result<Vec<Radio>> { Ok(Radio::GetRadiosAsync()?.join()?.into_iter().collect()) };
    all().unwrap_or_default().into_iter().filter(|r| r.Kind().is_ok_and(|k| k == kind)).collect()
}
fn radio(kind: RadioKind) -> Option<bool> {
    radios(kind).first().map(|r| r.State().is_ok_and(|s| s == RadioState::On))
}
fn switch(kind: RadioKind, on: bool) {
    if let Ok(a) = Radio::RequestAccessAsync() {
        let _ = a.join();
    }
    for r in radios(kind) {
        if let Ok(a) = r.SetStateAsync(if on { RadioState::On } else { RadioState::Off }) {
            let _ = a.join();
        }
    }
}
fn with_wlan(f: impl FnOnce(HANDLE, &windows::core::GUID)) {
    unsafe {
        let (mut h, mut v) = (HANDLE::default(), 0);
        if WlanOpenHandle(2, None, &mut v, &mut h) != 0 {
            return;
        }
        let mut l = std::ptr::null_mut::<WLAN_INTERFACE_INFO_LIST>();
        if WlanEnumInterfaces(h, None, &mut l) == 0 && !l.is_null() {
            if (*l).dwNumberOfItems > 0 {
                let g = (*l).InterfaceInfo[0].InterfaceGuid;
                f(h, &g);
            }
            WlanFreeMemory(l as *const _);
        }
        WlanCloseHandle(h, None);
    }
}
fn ssid(s: &DOT11_SSID) -> String {
    String::from_utf8_lossy(&s.ucSSID[..(s.uSSIDLength as usize).min(32)]).into_owned()
}
fn wide(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}
/// Windows hides network names while location access is off; the signal may then be missing too.
fn current(h: HANDLE, g: &windows::core::GUID) -> Option<(String, u32)> {
    unsafe {
        let (mut n, mut p) = (0u32, std::ptr::null_mut());
        if WlanQueryInterface(h, g, wlan_intf_opcode_current_connection, None, &mut n, &mut p, None) != 0 || p.is_null() {
            return None;
        }
        let a = &*(p as *const WLAN_CONNECTION_ATTRIBUTES);
        let r = (a.isState == wlan_interface_state_connected)
            .then(|| (ssid(&a.wlanAssociationAttributes.dot11Ssid), a.wlanAssociationAttributes.wlanSignalQuality));
        WlanFreeMemory(p);
        r
    }
}
fn networks(h: HANDLE, g: &windows::core::GUID) -> Vec<Network> {
    let mut out: Vec<Network> = Vec::new();
    unsafe {
        let mut l = std::ptr::null_mut::<WLAN_AVAILABLE_NETWORK_LIST>();
        if WlanGetAvailableNetworkList(h, g, 0, None, &mut l) != 0 || l.is_null() {
            return out;
        }
        let v = std::slice::from_raw_parts((*l).Network.as_ptr(), (*l).dwNumberOfItems as usize);
        for n in v {
            let e = Network {
                ssid: ssid(&n.dot11Ssid),
                profile: wide(&n.strProfileName),
                signal: n.wlanSignalQuality,
                secure: n.bSecurityEnabled.as_bool(),
                connected: n.dwFlags & 1 != 0,
            };
            merge(&mut out, e);
        }
        WlanFreeMemory(l as *const _);
    }
    out.sort_by_key(|n| (!n.connected, n.profile.is_empty(), std::cmp::Reverse(n.signal)));
    out
}
/// The same network is listed once per saved profile and band; keep the most useful row.
fn merge(out: &mut Vec<Network>, e: Network) {
    if e.ssid.is_empty() {
        return;
    }
    match out.iter_mut().find(|o| o.ssid == e.ssid) {
        Some(o) => {
            o.signal = o.signal.max(e.signal);
            o.connected |= e.connected;
            if o.profile.is_empty() {
                o.profile = e.profile;
            }
        }
        None => out.push(e),
    }
}
fn connect(h: HANDLE, g: &windows::core::GUID, profile: &str) {
    let p: Vec<u16> = profile.encode_utf16().chain([0]).collect();
    let c = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: PCWSTR(p.as_ptr()),
        dot11BssType: dot11_BSS_type_any,
        ..Default::default()
    };
    unsafe {
        WlanConnect(h, g, &c, None);
    }
    std::thread::sleep(std::time::Duration::from_millis(1500)); // give it a moment before reporting back
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicates_collapse() {
        let n = |s: &str, p: &str, q, c| Network { ssid: s.into(), profile: p.into(), signal: q, secure: true, connected: c };
        let mut v = vec![];
        for e in [n("home", "", 80, false), n("home", "home", 40, true), n("", "", 99, false), n("cafe", "", 30, false)] {
            merge(&mut v, e);
        }
        assert_eq!(v, vec![n("home", "home", 80, true), n("cafe", "", 30, false)]);
    }
}
