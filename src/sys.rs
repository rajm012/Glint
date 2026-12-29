//! Machine state: CPU, memory, network, battery, volume, brightness, media, power.
use std::ffi::c_void;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;

use windows::Media::Control::*;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Power::*;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Stats {
    pub cpu: f32,
    pub mem: f32,
    pub mem_used_gb: f32,
    pub mem_total_gb: f32,
    /// None on machines without a battery.
    pub battery: Option<u8>,
    pub charging: bool,
    /// Seconds of battery left, when Windows has an estimate.
    pub left: Option<u32>,
}

#[derive(Default)]
pub struct Sampler {
    idle: u64,
    total: u64,
}

fn ft(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

impl Sampler {
    pub fn sample(&mut self) -> Stats {
        let mut s = Stats::default();
        unsafe {
            let (mut i, mut k, mut u) = Default::default();
            if GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)).is_ok() {
                let (idle, total) = (ft(i), ft(k) + ft(u)); // kernel time already includes idle
                let dt = total.saturating_sub(self.total);
                if self.total > 0 && dt > 0 {
                    s.cpu = 1.0 - (idle.saturating_sub(self.idle) as f32 / dt as f32).min(1.0);
                }
                (self.idle, self.total) = (idle, total);
            }
            let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if GlobalMemoryStatusEx(&mut m).is_ok() {
                const GB: f32 = 1073741824.0;
                s.mem = m.dwMemoryLoad as f32 / 100.0;
                s.mem_total_gb = m.ullTotalPhys as f32 / GB;
                s.mem_used_gb = (m.ullTotalPhys - m.ullAvailPhys) as f32 / GB;
            }
            let mut p = SYSTEM_POWER_STATUS::default();
            if GetSystemPowerStatus(&mut p).is_ok() && p.BatteryFlag & 128 == 0 && p.BatteryLifePercent <= 100 {
                s.battery = Some(p.BatteryLifePercent);
                s.charging = p.ACLineStatus == 1;
                s.left = (p.BatteryLifeTime != u32::MAX).then_some(p.BatteryLifeTime);
            }
        }
        s
    }
}

fn devices() -> Option<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() }
}
/// Default speaker or microphone. Re-resolved on every call so switching to headphones just works.
fn endpoint_of(flow: EDataFlow) -> Option<IAudioEndpointVolume> {
    unsafe { devices()?.GetDefaultAudioEndpoint(flow, eMultimedia).ok()?.Activate(CLSCTX_ALL, None).ok() }
}
fn endpoint() -> Option<IAudioEndpointVolume> {
    endpoint_of(eRender)
}
/// None without a microphone, else whether it is muted.
pub fn mic() -> Option<bool> {
    unsafe { Some(endpoint_of(eCapture)?.GetMute().ok()?.as_bool()) }
}
pub fn toggle_mic() {
    if let (Some(e), Some(m)) = (endpoint_of(eCapture), mic()) {
        unsafe {
            let _ = e.SetMute(!m, std::ptr::null());
        }
    }
}

#[derive(Clone)]
pub struct Output {
    pub id: String,
    pub name: String,
    pub current: bool,
}
pub fn outputs() -> Vec<Output> {
    let get = || -> windows::core::Result<Vec<Output>> {
        unsafe {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let id = |d: &IMMDevice| d.GetId().map(|p| { let s = p.to_string().unwrap_or_default(); CoTaskMemFree(Some(p.0 as *const _)); s });
            let cur = e.GetDefaultAudioEndpoint(eRender, eMultimedia).and_then(|d| id(&d)).unwrap_or_default();
            let l = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let name = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
            (0..l.GetCount()?).map(|i| {
                let d = l.Item(i)?;
                let i = id(&d)?;
                Ok(Output { name: d.OpenPropertyStore(STGM_READ)?.GetValue(&name)?.to_string(), current: i == cur, id: i })
            }).collect()
        }
    };
    get().unwrap_or_default()
}
/// Windows has no documented call for this. Every volume tool uses this one: PolicyConfig's
/// SetDefaultEndpoint, the eleventh method after IUnknown's three.
pub fn set_output(id: &str) {
    unsafe {
        let clsid = windows::core::GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
        let iid = windows::core::GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
        let Ok(u) = CoCreateInstance::<_, windows::core::IUnknown>(&clsid, None, CLSCTX_ALL) else { return };
        let mut p: *mut c_void = std::ptr::null_mut();
        if u.query(&iid, &mut p).is_err() || p.is_null() {
            return;
        }
        let keep = windows::core::IUnknown::from_raw(p); // releases it when done
        let table = *(p as *const *const usize);
        let set: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> windows::core::HRESULT = std::mem::transmute(*table.add(13));
        let id = windows::core::HSTRING::from(id);
        for role in 0..3 {
            let _ = set(p, PCWSTR(id.as_ptr()), role);
        }
        drop(keep);
    }
}

#[derive(Clone)]
pub struct AppVolume {
    pub name: String,
    pub level: f32,
}
fn sessions(mut f: impl FnMut(u32, &ISimpleAudioVolume)) {
    let mut go = || -> windows::core::Result<()> {
        unsafe {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let m: IAudioSessionManager2 = e.GetDefaultAudioEndpoint(eRender, eMultimedia)?.Activate(CLSCTX_ALL, None)?;
            let l = m.GetSessionEnumerator()?;
            for i in 0..l.GetCount()? {
                let c: IAudioSessionControl2 = l.GetSession(i)?.cast()?;
                let pid = c.GetProcessId().unwrap_or(0);
                if pid != 0 && c.GetState()? != AudioSessionStateExpired {
                    f(pid, &c.cast()?);
                }
            }
            Ok(())
        }
    };
    let _ = go();
}
/// One row per program that is using the speakers.
pub fn app_volumes() -> Vec<AppVolume> {
    let mut v: Vec<AppVolume> = Vec::new();
    sessions(|pid, s| {
        let name = crate::shell::exe_of_pid(pid).map(|e| crate::shell::pretty(&e)).unwrap_or_default();
        if !name.is_empty() && !v.iter().any(|a| a.name == name) {
            v.push(AppVolume { name, level: unsafe { s.GetMasterVolume().unwrap_or(1.0) } });
        }
    });
    v.truncate(6);
    v
}
pub fn set_app_volume(name: &str, level: f32) {
    sessions(|pid, s| {
        if crate::shell::exe_of_pid(pid).is_some_and(|e| crate::shell::pretty(&e) == name) {
            unsafe {
                let _ = s.SetMasterVolume(level.clamp(0.0, 1.0), std::ptr::null());
            }
        }
    });
}
pub fn volume() -> Option<(f32, bool)> {
    let e = endpoint()?;
    unsafe { Some((e.GetMasterVolumeLevelScalar().ok()?, e.GetMute().ok()?.as_bool())) }
}
pub fn set_volume(v: f32) {
    if let Some(e) = endpoint() {
        unsafe {
            let _ = e.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null());
            let _ = e.SetMute(false, std::ptr::null());
        }
    }
}
pub fn toggle_mute() {
    if let Some(e) = endpoint() {
        unsafe {
            let m = e.GetMute().map(|m| m.as_bool()).unwrap_or(false);
            let _ = e.SetMute(!m, std::ptr::null());
        }
    }
}

/// Laptop panel brightness through the display driver's own ioctl, which avoids loading WMI.
fn lcd<T>(f: impl FnOnce(HANDLE) -> Option<T>) -> Option<T> {
    unsafe {
        let h = CreateFileW(windows::core::w!(r"\\.\LCD"), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0), None).ok()?;
        let r = f(h);
        let _ = CloseHandle(h);
        r
    }
}
pub fn brightness() -> Option<f32> {
    lcd(|h| unsafe {
        let mut b = [0u8; 3]; // policy, AC level, battery level
        let mut n = 0;
        DeviceIoControl(h, 0x0023_0498, None, 0, Some(b.as_mut_ptr() as *mut c_void), 3, Some(&mut n), None).ok()?;
        let mut p = SYSTEM_POWER_STATUS::default();
        let _ = GetSystemPowerStatus(&mut p);
        Some(if p.ACLineStatus == 1 { b[1] } else { b[2] } as f32 / 100.0)
    })
}
pub fn set_brightness(v: f32) {
    // Never fully dark: a black panel is hard to recover from.
    let l = (v.clamp(0.05, 1.0) * 100.0).round() as u8;
    lcd(|h| unsafe {
        let b = [3u8, l, l];
        DeviceIoControl(h, 0x0023_049C, Some(b.as_ptr() as *const c_void), 3, None, 0, None, None).ok()
    });
}

#[derive(Clone, Default, PartialEq)]
pub struct Media {
    pub title: String,
    pub artist: String,
    pub playing: bool,
}
pub type Player = GlobalSystemMediaTransportControlsSessionManager;
pub fn player() -> Option<Player> {
    Player::RequestAsync().ok()?.join().ok()
}
/// Blocking; call from a worker thread.
pub fn media(m: &Player) -> Option<Media> {
    let s = m.GetCurrentSession().ok()?;
    let p = s.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let playing = s.GetPlaybackInfo().ok()?.PlaybackStatus().ok()?
        == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    Some(Media { title: p.Title().ok()?.to_string(), artist: p.Artist().ok()?.to_string(), playing })
}

/// Next or previous track, in the first player that can: the current one, else any other that is playing.
/// Blocking; call from a worker thread.
pub fn skip(m: &Player, next: bool) -> bool {
    let can = |s: &GlobalSystemMediaTransportControlsSession| {
        s.GetPlaybackInfo().and_then(|i| i.Controls()).and_then(|c| if next { c.IsNextEnabled() } else { c.IsPreviousEnabled() }).unwrap_or(false)
    };
    let playing = |s: &GlobalSystemMediaTransportControlsSession| {
        s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|p| p == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
    };
    let s = m.GetCurrentSession().ok().filter(can).or_else(|| m.GetSessions().ok()?.into_iter().find(|s| playing(s) && can(s)));
    let go = |s: GlobalSystemMediaTransportControlsSession| if next { s.TrySkipNextAsync() } else { s.TrySkipPreviousAsync() }?.join();
    s.is_some_and(|s| go(s).unwrap_or(false))
}

/// Press and release a chord, e.g. Win+A for the native quick settings.
pub fn chord(keys: &[VIRTUAL_KEY]) {
    let ev = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() },
        },
    };
    let v: Vec<INPUT> = keys.iter().map(|k| ev(*k, false)).chain(keys.iter().rev().map(|k| ev(*k, true))).collect();
    unsafe {
        SendInput(&v, size_of::<INPUT>() as i32);
    }
}

pub fn local_time() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn samples_are_sane() {
        let mut s = Sampler::default();
        s.sample();
        std::thread::sleep(std::time::Duration::from_millis(120));
        let v = s.sample();
        assert!((0.0..=1.0).contains(&v.cpu) && v.mem > 0.0 && v.mem_total_gb > 1.0);
    }
}
