//! Slides along the edges of a precision touchpad: right for volume, left for brightness, bottom to skip tracks.
//! Windows hands over the finger positions (raw input), and nothing leaves this file except how far such a slide has
//! gone. While one is under way a mouse hook holds the pointer still; the rest of the time there is no hook at all.
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering::Relaxed};
use windows::core::w;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Share of the pad's width that counts as an edge: about 7 mm on a typical laptop.
const EDGE: f32 = 0.06;
/// The same for the bottom, as a share of the height. Thumbs live there, so it is a little thinner: about 6 mm.
const LOW: f32 = 0.08;
/// How far a finger travels before it is clear what it is doing, as a share of the pad's height.
const START: f32 = 0.035;
/// A swipe along the bottom is an arc around the wrist, so it gets longer (5 mm) before its direction counts against it.
const ARC: f32 = 0.07;
/// How far a swipe along the bottom goes before it skips a track, in thousandths of the pad's height: 12 mm.
pub const SKIP: i32 = 170;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Finger {
    pub id: u32,
    /// 0..1 from the left and from the top.
    pub x: f32,
    pub y: f32,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Side {
    Left = 0,
    Right = 1,
    Bottom = 2,
}
impl Side {
    pub fn of(n: isize) -> Side {
        [Side::Left, Side::Right, Side::Bottom][n.clamp(0, 2) as usize]
    }
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Slide {
    /// No finger is down.
    Idle,
    /// One finger landed on an edge and has not gone anywhere yet.
    Maybe(Side, Finger),
    /// Sliding. `Finger` is where it began.
    On(Side, Finger),
    /// Some other gesture: wait until every finger has lifted.
    Other,
}
impl Slide {
    /// `wide` is the pad's width divided by its height, `click` whether its button is pressed.
    pub fn next(self, f: &[Finger], click: bool, wide: f32) -> Slide {
        let one = if let [a] = f { Some(*a) } else { None };
        match (self, one) {
            _ if f.is_empty() => Slide::Idle,
            _ if click => Slide::Other,
            (Slide::Idle, Some(a)) if a.x <= EDGE => Slide::Maybe(Side::Left, a),
            (Slide::Idle, Some(a)) if a.x >= 1.0 - EDGE => Slide::Maybe(Side::Right, a),
            (Slide::Idle, Some(a)) if a.y >= 1.0 - LOW => Slide::Maybe(Side::Bottom, a),
            (Slide::Maybe(s, b), Some(a)) if a.id == b.id => {
                let (dx, dy) = ((a.x - b.x).abs() * wide, (a.y - b.y).abs());
                let (along, across) = if s == Side::Bottom { (dx, dy) } else { (dy, dx) };
                if along >= START && along > 2.0 * across {
                    Slide::On(s, a) // counted from here, so the level does not jump
                } else if s == Side::Bottom && along.max(across) < ARC {
                    self
                } else if s == Side::Bottom && along > across {
                    Slide::On(s, a)
                } else if dx >= START || dy >= START {
                    Slide::Other
                } else {
                    self
                }
            }
            (Slide::On(_, b), Some(a)) if a.id == b.id => self,
            _ => Slide::Other,
        }
    }
}

/// What the slide messages carry: 1 it began, 2 it moved, 3 it ended. The other parameter is the `Side`.
pub const BEGAN: usize = 1;
pub const MOVED: usize = 2;
pub const ENDED: usize = 3;
/// How far the finger is above where the slide began, or right of it on the bottom edge, in thousandths of the pad's
/// height.
pub static UP: AtomicI32 = AtomicI32::new(0);
/// A MOVED message is waiting. The pad reports over a hundred times a second; one message at a time is plenty.
pub static QUEUED: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicIsize = AtomicIsize::new(0);

struct Pad {
    dev: isize,
    /// Windows' own description of the pad's reports; u64 for alignment.
    about: Vec<u64>,
    /// The report slots for one finger each.
    slots: Vec<u16>,
    max: (f32, f32),
    wide: f32,
    /// Fingers of a frame that may be spread over several reports, and how many slots are still to come.
    frame: Vec<Finger>,
    left: u32,
}
impl Pad {
    fn new(dev: HANDLE) -> Option<Pad> {
        unsafe {
            let mut n = 0;
            GetRawInputDeviceInfoW(Some(dev), RIDI_PREPARSEDDATA, None, &mut n);
            let mut about = vec![0u64; (n as usize).div_ceil(8)];
            if n == 0 || GetRawInputDeviceInfoW(Some(dev), RIDI_PREPARSEDDATA, Some(about.as_mut_ptr() as *mut _), &mut n) as i32 <= 0 {
                return None;
            }
            let p = PHIDP_PREPARSED_DATA(about.as_ptr() as isize);
            let mut k = 64u16;
            let mut caps = vec![HIDP_VALUE_CAPS::default(); k as usize];
            if HidP_GetValueCaps(HidP_Input, caps.as_mut_ptr(), &mut k, p) != HIDP_STATUS_SUCCESS {
                return None;
            }
            let of = |usage: u16| caps[..k as usize].iter().filter(move |c| c.UsagePage == 1 && c.Anonymous.NotRange.Usage == usage);
            let (x, y) = (of(0x30).next()?, of(0x31).next()?);
            let size = |c: &HIDP_VALUE_CAPS| (c.PhysicalMax - c.PhysicalMin) as f32;
            let wide = if size(x) > 0.0 && size(y) > 0.0 { size(x) / size(y) } else { 1.6 };
            let max = (x.LogicalMax.max(1) as f32, y.LogicalMax.max(1) as f32);
            let slots = of(0x30).map(|c| c.LinkCollection).collect();
            Some(Pad { dev: dev.0 as isize, about, slots, max, wide, frame: vec![], left: 0 })
        }
    }
    /// One report. Returns the pad's button once all fingers of the frame are in `frame`.
    fn read(&mut self, r: &mut [u8]) -> Option<bool> {
        let p = PHIDP_PREPARSED_DATA(self.about.as_ptr() as isize);
        let val = |page: u16, slot: u16, usage: u16| unsafe {
            let mut v = 0;
            (HidP_GetUsageValue(HidP_Input, page, Some(slot), usage, &mut v, p, r) == HIDP_STATUS_SUCCESS).then_some(v)
        };
        // How many fingers follow. Zero means this report continues the last one.
        let n = val(0x0D, 0, 0x54)?;
        if n > 0 {
            self.frame.clear();
            self.left = n;
        }
        let at: Vec<_> = self.slots.iter().take(self.left as usize).map(|&s| (s, val(0x0D, s, 0x51), val(1, s, 0x30), val(1, s, 0x31))).collect();
        self.left -= at.len() as u32;
        for (s, id, x, y) in at {
            let mut on = [0u16; 8];
            let mut k = 8;
            let ok = unsafe { HidP_GetUsages(HidP_Input, 0x0D, Some(s), on.as_mut_ptr(), &mut k, p, r) } == HIDP_STATUS_SUCCESS;
            // 0x42: touching. 0x47: a finger and not a palm.
            let on = &on[..if ok { k as usize } else { 0 }];
            if let (Some(id), Some(x), Some(y), true) = (id, x, y, on.contains(&0x42) && on.contains(&0x47)) {
                self.frame.push(Finger { id, x: x as f32 / self.max.0, y: y as f32 / self.max.1 });
            }
        }
        if self.left > 0 {
            return None;
        }
        let mut b = [0u16; 4];
        let mut k = 4;
        Some(unsafe { HidP_GetUsages(HidP_Input, 9, None, b.as_mut_ptr(), &mut k, p, r) } == HIDP_STATUS_SUCCESS && k > 0)
    }
}

unsafe extern "system" fn still(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == 0 && wp.0 as u32 == WM_MOUSEMOVE {
        return LRESULT(1);
    }
    CallNextHookEx(None, code, wp, lp)
}

struct Watch {
    pad: Option<Pad>,
    slide: Slide,
    hook: Option<HHOOK>,
    me: HWND,
    ui: isize,
    msg: u32,
}
impl Watch {
    /// The reports in one WM_INPUT. `seen` is called with every complete frame.
    fn input(&mut self, l: LPARAM, mut seen: impl FnMut(&mut Watch, &[Finger], bool, f32)) {
        let h = HRAWINPUT(l.0 as *mut _);
        let head = size_of::<RAWINPUTHEADER>() as u32;
        let mut n = 0;
        unsafe {
            GetRawInputData(h, RID_INPUT, None, &mut n, head);
            let mut b = vec![0u64; (n as usize).div_ceil(8)];
            if n == 0 || GetRawInputData(h, RID_INPUT, Some(b.as_mut_ptr() as *mut _), &mut n, head) != n {
                return;
            }
            let r = &*(b.as_ptr() as *const RAWINPUT);
            if r.header.dwType != RIM_TYPEHID.0 {
                return;
            }
            let (each, count) = (r.data.hid.dwSizeHid as usize, r.data.hid.dwCount as usize);
            let from = std::ptr::addr_of!(r.data.hid.bRawData) as usize - b.as_ptr() as usize;
            if each == 0 || from + each * count > n as usize {
                return;
            }
            let dev = r.header.hDevice;
            if self.pad.as_ref().map(|p| p.dev) != Some(dev.0 as isize) {
                self.pad = Pad::new(dev);
            }
            let Some(mut pad) = self.pad.take() else { return };
            let bytes = std::slice::from_raw_parts_mut((b.as_mut_ptr() as *mut u8).add(from), each * count);
            for rep in bytes.chunks_exact_mut(each) {
                if let Some(click) = pad.read(rep) {
                    seen(self, &pad.frame, click, pad.wide);
                }
            }
            self.pad = Some(pad);
        }
    }
    fn go(&mut self, new: Slide) {
        let tell = |what: usize, s: Side| unsafe {
            let _ = PostMessageW(Some(HWND(self.ui as *mut _)), self.msg, WPARAM(what), LPARAM(s as isize));
        };
        match (self.slide, new) {
            (Slide::On(s, _), Slide::Idle | Slide::Other) => tell(ENDED, s),
            (Slide::Maybe(..), Slide::On(s, _)) => {
                UP.store(0, Relaxed);
                tell(BEGAN, s);
            }
            _ => {}
        }
        // Hold the pointer from the first touch on an edge, so it has not wandered off by the time the slide is clear.
        match new {
            Slide::Maybe(..) if self.slide != new => self.hold(400),
            Slide::Maybe(..) => {}
            Slide::On(..) if self.slide != new => self.hold(1500),
            Slide::On(..) => {}
            _ => self.release(),
        }
        self.slide = new;
    }
    /// Keep the pointer still, but only for so long: a finger resting on the pad must not block a separate mouse.
    fn hold(&mut self, ms: u32) {
        unsafe {
            if self.hook.is_none() {
                self.hook = SetWindowsHookExW(WH_MOUSE_LL, Some(still), None, 0).ok();
            }
            SetTimer(Some(self.me), 1, ms, None);
        }
    }
    fn release(&mut self) {
        if let Some(h) = self.hook.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(h);
                let _ = KillTimer(Some(self.me), 1);
            }
        }
    }
    fn frame(&mut self, f: &[Finger], click: bool, wide: f32) {
        self.go(self.slide.next(f, click, wide));
        if let (Slide::On(s, b), [a]) = (self.slide, f) {
            let up = (if s == Side::Bottom { (a.x - b.x) * wide } else { b.y - a.y } * 1000.0) as i32;
            let moved = UP.swap(up, Relaxed) != up;
            if moved {
                self.hold(1500);
            }
            if moved && !QUEUED.swap(true, Relaxed) {
                unsafe {
                    if PostMessageW(Some(HWND(self.ui as *mut _)), self.msg, WPARAM(MOVED), LPARAM(s as isize)).is_err() {
                        QUEUED.store(false, Relaxed);
                    }
                }
            }
        }
    }
}

fn register(h: HWND, on: bool) -> bool {
    let d = RAWINPUTDEVICE {
        usUsagePage: 0x0D,
        usUsage: 5,
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { h } else { HWND::default() },
    };
    unsafe { RegisterRawInputDevices(&[d], size_of::<RAWINPUTDEVICE>() as u32).is_ok() }
}
fn window() -> Option<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("glint:pad"), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(inst.into()), None).ok()
    }
}

/// Follow the touchpad, or stop. It has a thread of its own, so the pointer never waits for Glint to finish drawing.
pub fn follow(on: bool, ui: isize, msg: u32) {
    let h = WINDOW.load(Relaxed);
    if h > 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP, WPARAM(on as usize), LPARAM(0));
        }
        return;
    }
    if !on || WINDOW.swap(-1, Relaxed) != 0 {
        return;
    }
    let _ = std::thread::Builder::new().stack_size(128 << 10).spawn(move || {
        let Some(h) = window() else { return };
        register(h, true);
        WINDOW.store(h.0 as isize, Relaxed);
        let mut w = Watch { pad: None, slide: Slide::Idle, hook: None, me: h, ui, msg };
        let mut m = MSG::default();
        unsafe {
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                match m.message {
                    WM_INPUT => w.input(m.lParam, |w, f, click, wide| w.frame(f, click, wide)),
                    WM_TIMER => w.release(),
                    WM_APP => {
                        register(h, m.wParam.0 != 0);
                        w.go(Slide::Idle);
                    }
                    _ => {}
                }
                DispatchMessageW(&m); // also lets Windows clean up after WM_INPUT
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run(path: &[&[(u32, f32, f32)]]) -> Vec<Slide> {
        let mut s = Slide::Idle;
        path.iter()
            .map(|f| {
                let f: Vec<Finger> = f.iter().map(|&(id, x, y)| Finger { id, x, y }).collect();
                s = s.next(&f, false, 1.6);
                s
            })
            .collect()
    }
    fn end(path: &[&[(u32, f32, f32)]]) -> Slide {
        *run(path).last().unwrap()
    }
    #[test]
    fn a_slide_along_an_edge_counts() {
        let r = run(&[&[(1, 0.98, 0.5)], &[(1, 0.98, 0.49)], &[(1, 0.97, 0.45)], &[(1, 0.90, 0.2)], &[]]);
        assert!(matches!(r[1], Slide::Maybe(Side::Right, _)));
        assert!(matches!(r[2], Slide::On(Side::Right, b) if b.y == 0.45));
        assert_eq!(r[3], r[2], "drifting off the edge is fine once it has begun");
        assert_eq!(r[4], Slide::Idle);
        assert!(matches!(end(&[&[(3, 0.02, 0.2)], &[(3, 0.02, 0.3)]]), Slide::On(Side::Left, _)));
        assert!(matches!(end(&[&[(4, 0.3, 0.96)], &[(4, 0.35, 0.96)]]), Slide::On(Side::Bottom, _)));
        // Real swipes to the left start with a curve.
        assert!(matches!(end(&[&[(4, 0.52, 0.95)], &[(4, 0.50, 0.915)], &[(4, 0.47, 0.90)]]), Slide::On(Side::Bottom, _)));
        // The corners belong to the sides.
        assert!(matches!(end(&[&[(5, 0.98, 0.97)], &[(5, 0.98, 0.9)]]), Slide::On(Side::Right, _)));
    }
    #[test]
    fn everything_else_is_left_alone() {
        // From the middle to the edge, in from the edge, diagonally, and with two fingers.
        assert_eq!(end(&[&[(1, 0.5, 0.5)], &[(1, 0.98, 0.5)], &[(1, 0.98, 0.2)]]), Slide::Other);
        assert_eq!(end(&[&[(1, 0.99, 0.5)], &[(1, 0.93, 0.5)], &[(1, 0.93, 0.2)]]), Slide::Other);
        assert_eq!(end(&[&[(1, 0.99, 0.5)], &[(1, 0.95, 0.44)]]), Slide::Other);
        assert_eq!(end(&[&[(1, 0.99, 0.5), (2, 0.8, 0.5)], &[(1, 0.99, 0.3), (2, 0.8, 0.3)]]), Slide::Other);
        // Up from the bottom edge, and along it while another finger points.
        assert_eq!(end(&[&[(1, 0.5, 0.97)], &[(1, 0.5, 0.9)], &[(1, 0.7, 0.9)]]), Slide::Other);
        assert_eq!(end(&[&[(1, 0.4, 0.97)], &[(1, 0.4, 0.97), (2, 0.6, 0.4)], &[(1, 0.5, 0.97), (2, 0.7, 0.4)]]), Slide::Other);
        // A second finger ends a slide, and one of the two lifting does not start another.
        assert_eq!(end(&[&[(1, 0.99, 0.5)], &[(1, 0.99, 0.4)], &[(1, 0.99, 0.4), (2, 0.5, 0.5)], &[(1, 0.99, 0.2)]]), Slide::Other);
        // Pressing the pad down is a click or a drag.
        assert_eq!(Slide::Idle.next(&[Finger { id: 1, x: 0.99, y: 0.5 }], true, 1.6), Slide::Other);
    }
    #[test]
    fn a_resting_finger_does_nothing() {
        assert!(matches!(end(&[&[(1, 0.99, 0.5)], &[(1, 0.985, 0.51)], &[(1, 0.99, 0.505)]]), Slide::Maybe(..)));
    }
    /// Nudges the real pointer: cargo test pointer_is_held -- --ignored
    #[test]
    #[ignore]
    fn pointer_is_held() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{mouse_event, MOUSEEVENTF_MOVE};
        let h = window().unwrap();
        let mut w = Watch { pad: None, slide: Slide::Idle, hook: None, me: h, ui: 0, msg: 0 };
        let nudge = |w: &mut Watch, by: i32| unsafe {
            let (mut a, mut b, mut m) = (POINT::default(), POINT::default(), MSG::default());
            let _ = GetCursorPos(&mut a);
            let t = std::thread::spawn(move || (0..5).for_each(|_| mouse_event(MOUSEEVENTF_MOVE, by, 0, 0, 0)));
            let until = std::time::Instant::now() + std::time::Duration::from_millis(200);
            while std::time::Instant::now() < until {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    if m.message == WM_TIMER {
                        w.release();
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            t.join().unwrap();
            let _ = GetCursorPos(&mut b);
            (b.x - a.x).abs()
        };
        w.go(Slide::Maybe(Side::Right, Finger { id: 1, x: 0.99, y: 0.5 }));
        assert_eq!(nudge(&mut w, 8), 0, "held while a slide may be starting");
        nudge(&mut w, 0);
        nudge(&mut w, 0);
        assert!(w.hook.is_none(), "a finger that only rests lets go by itself");
        assert!(nudge(&mut w, 8) > 0, "free again");
        w.hold(1500);
        w.go(Slide::Idle);
        assert!(nudge(&mut w, -8) > 0, "free as soon as the finger lifts");
    }
    /// Reads the real touchpad for 30 seconds: cargo test touchpad_live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn touchpad_live() {
        let h = window().unwrap();
        assert!(register(h, true));
        let mut w = Watch { pad: None, slide: Slide::Idle, hook: None, me: h, ui: 0, msg: 0 };
        let (mut frames, mut most, mut lifts, mut lo, mut hi, mut slides) = (0, 0, 0, (9.0f32, 9.0f32), (-1.0f32, -1.0f32), 0);
        let mut m = MSG::default();
        unsafe {
            SetTimer(Some(h), 2, 30_000, None);
            while GetMessageW(&mut m, None, 0, 0).as_bool() && m.message != WM_TIMER {
                if m.message == WM_INPUT {
                    w.input(m.lParam, |w, f, click, wide| {
                        let new = w.slide.next(f, click, wide);
                        slides += (matches!(new, Slide::On(..)) && !matches!(w.slide, Slide::On(..))) as i32;
                        w.slide = new;
                        (frames, most, lifts) = (frames + 1, most.max(f.len()), lifts + f.is_empty() as i32);
                        for a in f {
                            (lo, hi) = ((lo.0.min(a.x), lo.1.min(a.y)), (hi.0.max(a.x), hi.1.max(a.y)));
                        }
                    });
                }
                DispatchMessageW(&m);
            }
        }
        println!("frames {frames}, most fingers {most}, lifts {lifts}, from {lo:?} to {hi:?}, edge slides {slides}");
    }
}
