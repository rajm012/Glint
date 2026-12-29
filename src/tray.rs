//! The system tray, hosted by Glint. Programs find the tray by looking up a window of class
//! `Shell_TrayWnd`, so a window of that class above Explorer's receives everything they send.
//! Each message is also passed on to Explorer, which keeps its own copy in step: quitting Glint
//! needs no clean-up, and notifications still pop up. Nothing is injected into any process.
use crate::gfx::{fit, Dib, Icon};
use crate::shell;
use std::sync::atomic::{AtomicI32, AtomicIsize, Ordering::Relaxed};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{WM_MOUSEHOVER, WM_MOUSELEAVE};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::*;

/// A program's icon is known by its GUID if it has one, else by window and number.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    Guid(u128),
    Win(isize, u32),
}
impl Key {
    /// Explorer's own volume, network and power entries, which Glint draws itself.
    pub fn built_in(self) -> bool {
        matches!(self, Key::Guid(g) if (0x7820_ae73..=0x7820_ae78).contains(&(g as u32)))
    }
}
pub enum Event {
    Icon { key: Key, hwnd: isize, uid: u32, callback: Option<u32>, icon: Option<Icon>, tip: Option<String>, hidden: Option<bool> },
    Version(Key, u32),
    Remove(Key),
    /// Taskbar button progress: value 0..=65534, or a TBPF state.
    Progress(isize, u32),
    State(isize, u32),
    Badge(isize, Option<Icon>),
}
pub struct Item {
    pub key: Key,
    pub hwnd: isize,
    pub uid: u32,
    pub callback: u32,
    pub version: u32,
    pub icon: Option<Icon>,
    pub tip: String,
    pub hidden: bool,
    pub exe: String,
}

static HOST: AtomicIsize = AtomicIsize::new(0);
static MAIN: AtomicIsize = AtomicIsize::new(0);
static MSG_ID: AtomicI32 = AtomicI32::new(0);
pub static ICON_PX: AtomicI32 = AtomicI32::new(16);
pub const TITLE: windows::core::PCWSTR = w!("glint:host");

/// What `Shell_NotifyIcon` puts on the wire. Handles travel as 32 bits, so offsets are fixed.
pub fn parse(b: &[u8]) -> Option<(u32, Key, Raw)> {
    let u = |o: usize| b.get(o..o + 4).map(|s| u32::from_ne_bytes(s.try_into().unwrap()));
    if u(0)? != 0x3475_3423 {
        return None;
    }
    let (hwnd, uid, flags) = (u(12)? as i32 as isize, u(16)?, u(20)?);
    let text: Vec<u16> = b.get(32..288)?.chunks_exact(2).map(|c| u16::from_ne_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
    let guid = b.get(944..960).map(|g| u128::from_ne_bytes(g.try_into().unwrap())).filter(|g| flags & 0x20 != 0 && *g != 0);
    Some((
        u(4)?,
        guid.map_or(Key::Win(hwnd, uid), Key::Guid),
        Raw {
            hwnd,
            uid,
            callback: (flags & 1 != 0).then_some(u(24)?),
            hicon: (flags & 2 != 0).then_some(u(28)?),
            tip: (flags & 4 != 0).then(|| String::from_utf16_lossy(&text)),
            hidden: (flags & 8 != 0 && u(292)? & 1 != 0).then_some(u(288)? & 1 != 0),
            version: u(808).unwrap_or(0),
        },
    ))
}
#[derive(Debug)]
pub struct Raw {
    pub hwnd: isize,
    pub uid: u32,
    pub callback: Option<u32>,
    pub hicon: Option<u32>,
    pub tip: Option<String>,
    pub hidden: Option<bool>,
    pub version: u32,
}

/// Copy the pixels at once: the sender may destroy its icon as soon as we return.
fn pixels(h: u32) -> Option<Icon> {
    if h == 0 {
        return None;
    }
    let n = ICON_PX.load(Relaxed);
    let mut d = Dib::new(n, n);
    d.px().fill(0);
    unsafe { DrawIconEx(d.dc, 0, 0, HICON(h as i32 as isize as *mut _), n, n, 0, None, DI_NORMAL).ok()? };
    Some(fit(d.px().to_vec(), n, n, n))
}
fn emit(e: Event) {
    crate::ui::post(MAIN.load(Relaxed), MSG_ID.load(Relaxed) as u32, Box::new(e));
}

unsafe extern "system" fn host(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let forward = || {
        let mut r = 0usize;
        if let Some(n) = shell::native_taskbar() {
            SendMessageTimeoutW(n, msg, wp, lp, SMTO_ABORTIFHUNG, 800, Some(&mut r));
        }
        LRESULT(r as isize)
    };
    match msg {
        WM_COPYDATA if lp.0 != 0 => {
            let c = &*(lp.0 as *const COPYDATASTRUCT);
            if c.dwData != 1 || c.lpData.is_null() {
                return forward();
            }
            let Some((what, key, r)) = parse(std::slice::from_raw_parts(c.lpData as *const u8, c.cbData as usize)) else { return forward() };
            match what {
                0 | 1 => emit(Event::Icon { key, hwnd: r.hwnd, uid: r.uid, callback: r.callback, icon: r.hicon.and_then(pixels), tip: r.tip, hidden: r.hidden }),
                2 => emit(Event::Remove(key)),
                4 => emit(Event::Version(key, r.version)),
                _ => {}
            }
            forward();
            LRESULT(1)
        }
        WM_ACTIVATEAPP | WM_COMMAND => forward(),
        m if (WM_USER..0xC000).contains(&m) => forward(),
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
/// Receives what programs say about their own taskbar button: progress and badge.
unsafe extern "system" fn band(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg.wrapping_sub(WM_USER) {
        64 => emit(Event::Progress(wp.0 as isize, lp.0 as u32)),
        65 => emit(Event::State(wp.0 as isize, lp.0 as u32)),
        79 => emit(Event::Badge(wp.0 as isize, pixels(lp.0 as u32))),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

/// Runs on its own thread: programs wait for the answer, so it must never wait for drawing.
pub fn start(main: HWND, msg: u32) {
    MAIN.store(main.0 as isize, Relaxed);
    MSG_ID.store(msg as i32, Relaxed);
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(|| unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = |name, f| {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(f), hInstance: inst, lpszClassName: name, ..Default::default() });
        };
        class(w!("Shell_TrayWnd"), host);
        class(w!("TrayNotifyWnd"), host);
        class(w!("GlintBand"), band);
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let Ok(h) = CreateWindowExW(ex, w!("Shell_TrayWnd"), TITLE, WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None) else { return };
        let _ = CreateWindowExW(WINDOW_EX_STYLE(0), w!("TrayNotifyWnd"), None, WS_CHILD, 0, 0, 0, 0, Some(h), None, Some(inst), None);
        if let Ok(b) = CreateWindowExW(WS_EX_TOOLWINDOW, w!("GlintBand"), None, WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None) {
            let _ = SetPropW(h, w!("TaskbandHWND"), Some(HANDLE(b.0)));
        }
        // Programs at lower privilege may use the tray too.
        let _ = ChangeWindowMessageFilterEx(h, WM_COPYDATA, MSGFLT_ALLOW, None);
        HOST.store(h.0 as isize, Relaxed);
        raise();
        // The documented signal for "there is a new taskbar": programs answer by adding their icons.
        let _ = SendNotifyMessageW(HWND_BROADCAST, RegisterWindowMessageW(w!("TaskbarCreated")), WPARAM(0), LPARAM(0));
        let button = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
        for a in shell::windows() {
            let _ = SendNotifyMessageW(a, button, WPARAM(0), LPARAM(0));
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    });
}
/// Lookups return the frontmost match, so stay in front of Explorer's.
pub fn raise() {
    let h = HWND(HOST.load(Relaxed) as *mut _);
    unsafe {
        if !h.is_invalid() && FindWindowW(w!("Shell_TrayWnd"), None).ok() != Some(h) {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Press {
    Left,
    Right,
    Middle,
    Enter,
    Leave,
}
impl Item {
    /// Tell the program about the mouse exactly as Explorer would.
    pub fn tell(&self, p: Press, x: i32, y: i32) {
        const SELECT: u32 = WM_USER;
        let list: &[u32] = match (p, self.version) {
            (Press::Left, 0..=2) => &[WM_LBUTTONDOWN, WM_LBUTTONUP],
            (Press::Left, _) => &[WM_LBUTTONDOWN, WM_LBUTTONUP, SELECT],
            (Press::Right, 0..=2) => &[WM_RBUTTONDOWN, WM_RBUTTONUP],
            (Press::Right, _) => &[WM_RBUTTONDOWN, WM_RBUTTONUP, WM_CONTEXTMENU],
            (Press::Middle, _) => &[WM_MBUTTONDOWN, WM_MBUTTONUP],
            (Press::Enter, 4..) => &[WM_MOUSEMOVE, WM_MOUSEHOVER, WM_USER + 6],
            (Press::Enter, _) => &[WM_MOUSEMOVE, WM_MOUSEHOVER],
            (Press::Leave, 4..) => &[WM_MOUSELEAVE, WM_USER + 7],
            (Press::Leave, _) => &[WM_MOUSELEAVE],
        };
        self.send(list, x, y);
    }
    pub fn double(&self, x: i32, y: i32) {
        self.send(&[WM_LBUTTONDBLCLK, WM_LBUTTONUP], x, y);
    }
    fn send(&self, list: &[u32], x: i32, y: i32) {
        if self.callback == 0 {
            return;
        }
        let h = HWND(self.hwnd as *mut _);
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let _ = AllowSetForegroundWindow(pid); // so its menu can open and close properly
            for m in list {
                let (w, l) = pack(self.version, self.uid, *m, x, y);
                let _ = SendNotifyMessageW(h, self.callback, WPARAM(w), LPARAM(l));
            }
        }
    }
}
fn pack(version: u32, uid: u32, msg: u32, x: i32, y: i32) -> (usize, isize) {
    if version >= 4 {
        ((x as u16 as usize) | (y as u16 as usize) << 16, (msg & 0xFFFF | uid << 16) as i32 as isize)
    } else {
        (uid as usize, msg as isize)
    }
}
pub fn double_time() -> u64 {
    unsafe { GetDoubleClickTime() as u64 }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wire(cb: usize, set: &[(usize, u32)]) -> Vec<u8> {
        let mut b = vec![0u8; cb];
        b[..4].copy_from_slice(&0x3475_3423u32.to_ne_bytes());
        for (o, v) in set {
            b[*o..o + 4].copy_from_slice(&v.to_ne_bytes());
        }
        b
    }
    #[test]
    fn reads_an_icon() {
        let mut b = wire(964, &[(4, 0), (12, 0x1234), (16, 7), (20, 1 | 2 | 4), (24, 0x500), (28, 99)]);
        b[32] = b'H';
        b[34] = b'i';
        let (what, key, r) = parse(&b).unwrap();
        assert_eq!((what, key), (0, Key::Win(0x1234, 7)));
        assert_eq!((r.callback, r.hicon, r.tip.as_deref(), r.hidden), (Some(0x500), Some(99), Some("Hi"), None));
    }
    #[test]
    fn guid_names_the_icon_and_junk_is_refused() {
        assert_eq!(parse(&wire(964, &[(20, 0x20), (944, 5)])).unwrap().1, Key::Guid(5));
        assert!(!Key::Guid(5).built_in() && parse(&wire(964, &[(20, 0x20), (944, 0x7820_ae73)])).unwrap().1.built_in());
        assert!(parse(&wire(40, &[])).is_none());
        assert!(parse(&[]).is_none());
        assert!(parse(&vec![0; 964]).is_none());
    }
    #[test]
    fn packing_by_version() {
        assert_eq!(pack(0, 9, WM_LBUTTONUP, 5, 6), (9, WM_LBUTTONUP as isize));
        assert_eq!(pack(4, 9, WM_CONTEXTMENU, 5, 6), (5 | 6 << 16, (WM_CONTEXTMENU | 9 << 16) as isize));
    }
}
