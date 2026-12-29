//! The surfaces themselves. Every visible piece is one `Surface`: a small window plus a canvas.
//! Drawing records hit areas as it goes, so what you see and what you can click never disagree.
use crate::config::{self, hotkey, Config, Theme, LOOK};
use crate::gfx::*;
use crate::search::{calc, cutoff, fmt_num, mmss, score, timer, EXACT};
use crate::shell::{self, AppEntry};
use crate::sys::{self, Media, Sampler, Stats};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::time::SystemTime;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

mod fly;
use fly::wifi_glyph;

pub const CLASS: PCWSTR = w!("GlintSurface");
/// Browsers and other Chromium apps stop painting a window that is fully covered, and start again while a window of
/// this class (the Windows taskbar's own previews) is showing. Without it their previews would be blank.
const LIVE: PCWSTR = w!("TaskListThumbnailWnd");
const PILL: usize = 0;
const DOCK: usize = 1;
const STATUS: usize = 2;
const LAUNCH: usize = 3;
const PANEL: usize = 4;
const EDGE: usize = 5;
const SWITCH: usize = 6;
const TIP: usize = 7;
const PREV: usize = 8;
const TRAY: usize = 9;
const CAL: usize = 10;
const HUD: usize = 11;
/// These take focus and close when they lose it.
const POPUPS: [usize; 5] = [LAUNCH, PANEL, SWITCH, TRAY, CAL];
const TITLES: [&str; 12] = ["pill", "dock", "status", "launcher", "panel", "edge", "switcher", "label", "preview", "tray", "calendar", "level"];
/// The bar, left to right. These come first in the list above, so they also index `slide`, `want` and `away`.
const BAR: [usize; 3] = [PILL, DOCK, STATUS];
const COLS: usize = 6;
const ROWS: usize = 4;

const M_APPS: u32 = WM_APP + 1;
const M_MEDIA: u32 = WM_APP + 2;
const M_APPBAR: u32 = WM_APP + 3;
const M_ICON: u32 = WM_APP + 4;
const M_TRAY: u32 = WM_APP + 5;
const M_NET: u32 = WM_APP + 6;
const M_PAD: u32 = WM_APP + 7;
const M_SKIP: u32 = WM_APP + 8;
const T_TICK: usize = 1;
const T_ANIM: usize = 2;
const T_REFRESH: usize = 3;
const T_LEAVE: usize = 4;
const T_PILL: usize = 5;
const T_ALT: usize = 6;
const T_TIP: usize = 7;
const T_PREV: usize = 8;
const T_TRAY: usize = 9;
const T_HUD: usize = 10;

const SPEAKER: [&str; 4] = ["\u{E992}", "\u{E993}", "\u{E994}", "\u{E995}"];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    // the bar
    Launcher,
    TaskView,
    App(usize),
    ShowDesk,
    Chevron,
    Tray(usize),
    Net,
    Volume,
    Battery,
    Clock,
    Pill,
    // popups
    Win(usize),
    Row(usize),
    Card(usize),
    CardX(usize),
    CalPrev,
    CalNext,
    Notif,
    // control panel
    VolBar,
    BriBar,
    AppVol(usize),
    Prev,
    Play,
    Next,
    Tile(Tl),
    More(Page),
    Back,
    Join(usize),
    Out(usize),
    NetSettings,
    Settings,
    Power(Cmd),
}
impl Hit {
    fn slides(self) -> bool {
        matches!(self, Hit::VolBar | Hit::BriBar | Hit::AppVol(_))
    }
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Tl {
    Wifi,
    Bluetooth,
    Sound,
    Mic,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    Main,
    Wifi,
    Sound,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cmd {
    Lock,
    Sleep,
    Restart,
    Shutdown,
    Tile,
    Settings,
    Clipboard,
    StopTimer,
    Native,
    Quit,
}
impl Cmd {
    /// Asks "Sure?" first: these interrupt whatever is running.
    fn risky(self) -> bool {
        matches!(self, Cmd::Sleep | Cmd::Restart | Cmd::Shutdown)
    }
}

enum Res {
    App(usize),
    Win(isize, String),
    Clip(usize),
    Timer(u32, String),
    Calc(String),
    Cmd(Cmd, String, &'static str),
    Web(String),
}

/// Work that must run after the app state is released, because it can re-enter the message loop.
enum Act {
    Open(String),
    Menu(usize),
    BarMenu,
    Chord(Vec<VIRTUAL_KEY>),
    Paste,
    Lock,
    Sleep,
    Quit,
}

/// Extracting an icon can take 100 ms, so it never happens on the UI thread.
struct IconJob {
    key: (String, i32),
    fallback: String,
    win: isize,
}
type IconDone = ((String, i32), Option<Icon>);

fn icon_loader(h: isize) -> Sender<IconJob> {
    let (tx, rx) = channel::<IconJob>();
    let _ = std::thread::Builder::new().stack_size(512 << 10).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let mut jobs = Vec::new();
        while let Ok(j) = rx.recv() {
            jobs.push(j);
            // Newest first: while typing, only the latest results matter.
            while let Some(j) = jobs.pop() {
                let ic = shell::icon_for(&j.key.0, j.key.1).or_else(|| shell::icon_for(&j.fallback, j.key.1)).or_else(|| {
                    if j.win != 0 { shell::icon_of_window(HWND(j.win as *mut _), j.key.1) } else { None }
                });
                post(h, M_ICON, Box::new((j.key, ic)));
                jobs.extend(rx.try_iter());
            }
        }
    });
    tx
}

/// Send it None to ask what is playing, or Some(true) and Some(false) for the next and the previous track.
fn media_loader(h: isize) -> Sender<Option<bool>> {
    let (tx, rx) = channel::<Option<bool>>();
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let p = sys::player();
        let now = || p.as_ref().and_then(sys::media);
        let mut early = None; // a request that came while waiting for a title
        while let Some(j) = early.take().or_else(|| rx.recv().ok()) {
            // Several questions need only one answer.
            let skips: Vec<bool> = std::iter::once(j).chain(rx.try_iter()).flatten().collect();
            for next in skips {
                let old = now();
                let ok = p.as_ref().is_some_and(|p| sys::skip(p, next));
                post(h, M_SKIP, Box::new((next, ok)));
                // The new title takes the player a moment.
                for _ in 0..if ok { 12 } else { 0 } {
                    if let Ok(j @ Some(_)) = rx.recv_timeout(std::time::Duration::from_millis(150)) {
                        early = Some(j); // the next swipe does not have to wait
                        break;
                    }
                    if now().map(|m| m.title) != old.as_ref().map(|m| m.title.clone()) {
                        break;
                    }
                }
            }
            post(h, M_MEDIA, Box::new(now()));
        }
    });
    tx
}

struct Surface {
    hwnd: HWND,
    canvas: Option<Canvas>,
    hits: Vec<(R, Hit)>,
    hover: Option<Hit>,
    pos: R,
    shown: bool,
    layered: bool,
}

struct Group {
    key: String,
    name: String,
    launch: String,
    pinned: bool,
    wins: Vec<HWND>,
    attention: bool,
}

pub struct App {
    cfg: Config,
    th: Theme,
    mtime: Option<SystemTime>,
    scale: f32,
    mon: R,
    s: Vec<Surface>,
    text: Text,
    sampler: Sampler,
    stats: Stats,
    cpu: Vec<f32>,
    mem: Vec<f32>,
    vol: Option<(f32, bool)>,
    bri: Option<f32>,
    media: Option<Media>,
    groups: Vec<Group>,
    owner: HashMap<isize, String>,
    /// None while loading, or if the app has no icon at all.
    icons: HashMap<(String, i32), Option<Icon>>,
    loader: Option<Sender<IconJob>>,
    fg: HWND,
    label: String,
    apps: Vec<AppEntry>,
    /// When the list was last read.
    apps_at: u64,
    query: String,
    /// The launcher is showing clipboard history instead of apps.
    clip_mode: bool,
    /// First visible row of the app grid.
    top: usize,
    clips: Vec<String>,
    /// A short-lived pill message: glyph, text, expiry tick.
    note: Option<(&'static str, String, u64)>,
    timer: Option<(u64, String)>,
    player: Option<Sender<Option<bool>>>,
    sw: Vec<HWND>,
    thumbs: Vec<isize>,
    mouse: POINT,
    results: Vec<Res>,
    sel: usize,
    armed: Option<Cmd>,
    drag: Option<Hit>,
    undo: Vec<(isize, WINDOWPLACEMENT)>,
    fullscreen: bool,
    tip: Option<(usize, Hit)>,
    tip_last: u64,
    /// The app being previewed, its windows and their live thumbnails.
    prev: Option<String>,
    pwins: Vec<HWND>,
    pthumbs: Vec<isize>,
    pmiss: u32,
    tray: Vec<crate::tray::Item>,
    /// Programs whose tray icon stays on the bar.
    inline: Vec<String>,
    tray_click: Option<(crate::tray::Key, u64)>,
    progress: HashMap<isize, (u32, u32)>,
    badges: HashMap<isize, Icon>,
    net: crate::net::State,
    asker: Option<Sender<crate::net::Ask>>,
    page: Page,
    /// The part of the bar the control panel opens above.
    from: usize,
    /// The level a touchpad slide is at, and how much of the slide it already includes.
    pad: Option<(f32, i32)>,
    /// The level display shows a skipped track instead: forward or back, whether it worked, and the title before.
    skip: Option<(bool, bool, String)>,
    outs: Vec<sys::Output>,
    vols: Vec<sys::AppVolume>,
    mic: Option<bool>,
    cal: (i32, u32),
    /// An app icon held by the pointer: index, where it started, whether it has moved.
    grab: Option<(usize, i32, bool)>,
    native: isize,
    ticks: u32,
    guarded: bool,
    reserved: bool,
    /// For each part of the bar, in `BAR` order: 0 = fully visible, 1 = fully off screen.
    slide: [f32; 3],
    want: [f32; 3],
    away: [u32; 3],
    /// Keep the pill out until this tick, whatever the pointer does.
    stay: u64,
    minute: u16,
    failed_keys: Vec<String>,
    original: u32,
    m_shell: u32,
    m_created: u32,
}

thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
/// Where the three parts of the bar start on a screen `total` wide: left edge, middle, right edge. The middle one
/// moves aside when a neighbour needs the room.
fn spread(total: i32, m: i32, gap: i32, w: [i32; 3]) -> [i32; 3] {
    let right = total - m - w[2];
    [m, ((total - w[1]) / 2).min(right - gap - w[1]).max(m + w[0] + gap), right]
}
/// Which of three spans, left to right, `x` is in or closest to.
fn nearest(x: i32, s: [(i32, i32); 3]) -> usize {
    if x < (s[0].1 + s[1].0) / 2 { 0 } else if x < (s[1].1 + s[2].0) / 2 { 1 } else { 2 }
}
fn now_text(h24: bool) -> (String, String, u16) {
    const D: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    let t = sys::local_time();
    let clock = if h24 {
        format!("{:02}:{:02}", t.wHour, t.wMinute)
    } else {
        format!("{}:{:02} {}", (t.wHour + 11) % 12 + 1, t.wMinute, if t.wHour < 12 { "AM" } else { "PM" })
    };
    (clock, format!("{}, {} {}", D[t.wDayOfWeek as usize % 7], t.wDay, MONTHS[(t.wMonth as usize + 11) % 12]), t.wMinute)
}

impl App {
    fn new() -> App {
        let cfg = Config::load().unwrap_or_default();
        App {
            mtime: std::fs::metadata(config::path()).and_then(|m| m.modified()).ok(),
            cfg,
            th: LOOK,
            scale: 1.0,
            mon: shell::primary().0,
            s: Vec::new(),
            text: Text::new(),
            sampler: Sampler::default(),
            stats: Stats::default(),
            cpu: vec![0.0; 40],
            mem: vec![0.0; 40],
            vol: None,
            bri: None,
            media: None,
            groups: Vec::new(),
            owner: HashMap::new(),
            icons: HashMap::new(),
            loader: None,
            fg: HWND::default(),
            label: String::new(),
            apps: Vec::new(),
            apps_at: 0,
            query: String::new(),
            clip_mode: false,
            top: 0,
            clips: Vec::new(),
            note: None,
            timer: None,
            player: None,
            sw: Vec::new(),
            thumbs: Vec::new(),
            mouse: POINT::default(),
            results: Vec::new(),
            sel: 0,
            armed: None,
            drag: None,
            undo: Vec::new(),
            fullscreen: false,
            tip: None,
            tip_last: 0,
            prev: None,
            pwins: Vec::new(),
            pthumbs: Vec::new(),
            pmiss: 0,
            tray: Vec::new(),
            inline: Vec::new(),
            tray_click: None,
            progress: HashMap::new(),
            badges: HashMap::new(),
            net: Default::default(),
            asker: None,
            page: Page::Main,
            from: PILL,
            pad: None,
            skip: None,
            outs: Vec::new(),
            vols: Vec::new(),
            mic: None,
            cal: (2000, 1),
            grab: None,
            native: 0,
            ticks: 0,
            guarded: false,
            reserved: false,
            slide: [1.0; 3],
            want: [1.0; 3],
            away: [0; 3],
            stay: 0,
            minute: 99,
            failed_keys: Vec::new(),
            original: 0,
            m_shell: 0,
            m_created: 0,
        }
    }
    fn p(&self, v: i32) -> i32 {
        (v as f32 * self.scale).round() as i32
    }
    fn main(&self) -> HWND {
        self.s[EDGE].hwnd
    }

    fn want_icon(&mut self, key: &(String, i32), fallback: &str, win: isize) {
        if !self.icons.contains_key(key) {
            self.icons.insert(key.clone(), None);
            if let Some(l) = &self.loader {
                let _ = l.send(IconJob { key: key.clone(), fallback: fallback.into(), win });
            }
        }
    }

    // ---------- windows ----------

    fn create(&mut self) {
        unsafe {
            let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            for (i, t) in TITLES.iter().enumerate() {
                let layered = i == EDGE || i == TIP || i == HUD || BAR.contains(&i);
                let mut ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
                if !POPUPS.contains(&i) {
                    ex |= WS_EX_NOACTIVATE;
                }
                if layered {
                    ex |= WS_EX_LAYERED;
                }
                if i == TIP || i == HUD {
                    ex |= WS_EX_TRANSPARENT; // clicks fall through
                }
                let class = if i == PREV || i == SWITCH { LIVE } else { CLASS };
                let hwnd = CreateWindowExW(ex, class, &HSTRING::from(format!("glint:{t}")), WS_POPUP, 0, 0, 1, 1, None, None, Some(inst), None)
                    .expect("CreateWindowEx");
                self.s.push(Surface { hwnd, canvas: None, hits: vec![], hover: None, pos: R::default(), shown: false, layered });
            }
        }
        self.style();
    }
    /// Blur, corner rounding and hairline, all done by the compositor.
    fn style(&self) {
        for s in self.s.iter().filter(|s| !s.layered) {
            let set = |a: DWMWINDOWATTRIBUTE, v: u32| unsafe {
                let _ = DwmSetWindowAttribute(s.hwnd, a, &v as *const u32 as *const _, 4);
            };
            unsafe {
                let m = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
                let _ = DwmExtendFrameIntoClientArea(s.hwnd, &m);
            }
            set(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
            set(DWMWA_WINDOW_CORNER_PREFERENCE, 2);
            set(DWMWA_SYSTEMBACKDROP_TYPE, if self.cfg.blur { 3 } else { 1 });
            set(DWMWA_BORDER_COLOR, 0x3A3A3A);
        }
    }
    fn place(&mut self, i: usize, r: R, show: bool) {
        let s = &mut self.s[i];
        if s.pos == r && s.shown == show {
            return;
        }
        let mut f = SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        if show && !s.shown {
            f |= SWP_SHOWWINDOW;
        } else if !show {
            f |= SWP_HIDEWINDOW;
        }
        (s.pos, s.shown) = (r, show);
        unsafe {
            let _ = SetWindowPos(s.hwnd, Some(HWND_TOPMOST), r.x, r.y, r.w, r.h, f);
        }
    }
    /// Start a frame: a cleared canvas of the right size, tinted with the theme background.
    fn begin(&mut self, i: usize, w: i32, h: i32) -> Canvas {
        let s = &mut self.s[i];
        s.hits.clear();
        let mut c = match s.canvas.take() {
            Some(c) if c.dib.w == w && c.dib.h == h => c,
            _ => Canvas::new(w, h),
        };
        let op = if s.layered { 0.0 } else if self.cfg.blur { self.cfg.opacity } else { self.cfg.opacity.max(0.96) };
        c.clear(self.th.bg.a(op));
        c
    }
    fn end(&mut self, i: usize, c: Canvas) {
        self.s[i].canvas = Some(c);
        self.present(i);
    }
    fn present(&self, i: usize) {
        let s = &self.s[i];
        let Some(c) = &s.canvas else { return };
        unsafe {
            if s.layered {
                let sz = SIZE { cx: c.dib.w, cy: c.dib.h };
                let bf = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
                let _ = UpdateLayeredWindow(s.hwnd, None, None, Some(&sz), Some(c.dib.dc), Some(&POINT::default()), COLORREF(0), Some(&bf), ULW_ALPHA);
            } else {
                let dc = GetDC(Some(s.hwnd));
                let _ = BitBlt(dc, 0, 0, c.dib.w, c.dib.h, Some(c.dib.dc), 0, 0, SRCCOPY);
                ReleaseDC(Some(s.hwnd), dc);
            }
        }
    }
    fn hot(&self, i: usize, h: Hit) -> bool {
        self.s[i].hover == Some(h) || self.drag == Some(h)
    }

    // ---------- bar ----------

    fn bar_y(&self, i: usize) -> i32 {
        let (h, m) = (self.p(self.cfg.size), self.p(self.cfg.margin));
        let off = (self.slide[i] * (h + m) as f32) as i32;
        if self.cfg.top { self.mon.y + m - off } else { self.mon.y + self.mon.h - m - h + off }
    }
    /// Whether any of this part of the bar is on screen.
    fn out(&self, i: usize) -> bool {
        self.slide[i] < 1.0 && !self.fullscreen
    }
    fn any_out(&self) -> bool {
        BAR.iter().any(|&i| self.out(i))
    }
    fn draw_bar(&mut self) {
        self.draw_status();
        self.draw_dock();
        self.draw_pill();
        self.arrange();
    }
    /// Control panel at the far left, apps in the middle of the screen, everything else at the far right.
    fn arrange(&mut self) {
        let x = spread(self.mon.w, self.p(self.cfg.margin), self.p(8), BAR.map(|i| self.wide(i)));
        let h = self.p(self.cfg.size);
        for (i, x) in BAR.into_iter().zip(x) {
            self.place(i, R::new(self.mon.x + x, self.bar_y(i), self.wide(i), h), self.out(i));
        }
    }
    fn wide(&self, i: usize) -> i32 {
        self.s[i].canvas.as_ref().map_or(0, |c| c.dib.w)
    }
    fn glass(&mut self, i: usize, w: i32) -> Canvas {
        let h = self.p(self.cfg.size);
        let mut c = self.begin(i, w, h);
        let r = R::new(0, 0, w, h);
        // Nothing blurs behind these, so they carry a little more tint to stay readable over any window.
        c.fill(r, h / 2, self.th.bg.a((self.cfg.opacity + 0.12).min(1.0)));
        c.rim(r, h / 2, self.scale, Col::hex(0xFFFFFF));
        c
    }
    fn zone(&mut self, i: usize, c: &mut Canvas, x: i32, w: i32, hit: Hit) {
        let m = self.p(6);
        let r = R::new(x, m, w, c.dib.h - 2 * m);
        if self.hot(i, hit) {
            c.fill(r, r.h / 2, self.th.fg.a(0.10));
        }
        self.s[i].hits.push((r, hit));
    }
    /// What the pill has to say, most urgent first: glyph, headline, detail.
    fn pill_text(&self) -> (&'static str, String, String) {
        if let Some((g, t, _)) = &self.note {
            return (g, t.clone(), String::new());
        }
        if let Some((end, l)) = &self.timer {
            let left = end.saturating_sub(unsafe { GetTickCount64() }).div_ceil(1000) as u32;
            return ("\u{E916}", mmss(left), if l.is_empty() { "Timer".into() } else { l.clone() });
        }
        if let Some(m) = self.media.as_ref().filter(|m| m.playing && !m.title.is_empty()) {
            return ("\u{E8D6}", m.title.clone(), m.artist.clone());
        }
        if self.label.is_empty() { ("\u{E80F}", "Desktop".into(), String::new()) } else { ("\u{E737}", self.label.clone(), String::new()) }
    }
    fn draw_pill(&mut self) {
        let h = self.p(self.cfg.size);
        // The pill gives way when the bar gets crowded.
        let (m, gap) = (self.p(self.cfg.margin), self.p(8));
        let apps = spread(self.mon.w, m, gap, [0, self.wide(DOCK), self.wide(STATUS)])[1];
        let w = (apps - gap - m).clamp(self.p(110), self.p(236));
        let (glyph, a, b) = self.pill_text();
        let mut c = self.glass(PILL, w);
        if self.hot(PILL, Hit::Pill) || self.s[PANEL].shown {
            c.fill(R::new(0, 0, w, h).inset(self.p(5)), h, self.th.fg.a(0.08));
        }
        let d = h - self.p(14);
        let gr = R::new(self.p(7), self.p(7), d, d);
        c.fill(gr, d, self.th.accent.a(0.20));
        c.text(&self.text, glyph, gr, Face::Icon, self.p(15), Al::C, self.th.accent);
        let live = self.media.as_ref().is_some_and(|m| m.playing) && glyph == "\u{E8D6}";
        let x = gr.x + d + self.p(10);
        let tw = w - x - self.p(if live { 44 } else { 18 });
        let fg = self.th.fg.a(0.94);
        if b.is_empty() {
            c.text(&self.text, &a, R::new(x, 0, tw, h), Face::Semi, self.p(13), Al::L, fg);
        } else {
            c.text(&self.text, &a, R::new(x, h / 2 - self.p(17), tw, self.p(18)), Face::Semi, self.p(13), Al::L, fg);
            c.text(&self.text, &b, R::new(x, h / 2, tw, self.p(16)), Face::Text, self.p(11), Al::L, self.th.fg.a(0.6));
        }
        if live {
            for (k, v) in [8, 16, 11, 19, 9].into_iter().enumerate() {
                let bh = self.p(v);
                c.fill(R::new(w - self.p(38) + k as i32 * self.p(5), (h - bh) / 2, self.p(3), bh), self.p(2), self.th.accent);
            }
        }
        self.s[PILL].hits.push((R::new(0, 0, w, h), Hit::Pill));
        self.end(PILL, c);
    }
    fn draw_dock(&mut self) {
        let h = self.p(self.cfg.size);
        let (cell, isz) = (h - self.p(4), self.p(self.cfg.size - 22));
        let (pad, desk) = (self.p(8), self.p(18));
        let max = ((self.mon.w * 4 / 10) / cell).max(1) as usize;
        let n = self.groups.len().min(max);
        let w = pad * 2 + cell * (n as i32 + 2) + desk;
        let mut c = self.glass(DOCK, w);
        for (k, hit) in [Hit::Launcher, Hit::TaskView].into_iter().enumerate() {
            let b = R::new(pad + cell * k as i32, 0, cell, h);
            if self.hot(DOCK, hit) || (k == 0 && self.s[LAUNCH].shown) {
                c.fill(b.inset(self.p(5)), self.p(12), self.th.fg.a(0.12));
            }
            self.s[DOCK].hits.push((b, hit));
        }
        // Start: a four-dot grid with one dot lit.
        let (d, g) = (self.p(7), self.p(4));
        let (ox, oy) = (pad + (cell - 2 * d - g) / 2, (h - 2 * d - g) / 2);
        for k in 0..4 {
            let col = if k == 1 { self.th.accent } else { self.th.fg.a(0.75) };
            c.fill(R::new(ox + (k % 2) * (d + g), oy + (k / 2) * (d + g), d, d), self.p(2), col);
        }
        c.text(&self.text, "\u{E7C4}", R::new(pad + cell, 0, cell, h), Face::Icon, self.p(17), Al::C, self.th.fg.a(0.85));
        for i in 0..n {
            let r = R::new(pad + cell * (i as i32 + 2), 0, cell, h);
            let g = &self.groups[i];
            let active = g.wins.contains(&self.fg);
            let key = (if g.key.starts_with("lnk:") { g.launch.clone() } else { g.key.clone() }, isz);
            let (fb, win) = (g.launch.clone(), g.wins.first().map_or(0, |w| w.0 as isize));
            self.want_icon(&key, &fb, win);
            let hot = self.hot(DOCK, Hit::App(i)) || self.grab.is_some_and(|g| g.2 && g.0 == i);
            if active || hot {
                c.fill(r.inset(self.p(5)), self.p(12), self.th.fg.a(if active { 0.13 } else { 0.07 }));
            }
            let g = &self.groups[i];
            // Icons rise slightly under the pointer.
            let (ix, iy) = (r.x + (cell - isz) / 2, (h - isz) / 2 - self.p(if hot { 4 } else { 2 }));
            match self.icons.get(&key).and_then(|i| i.as_ref()) {
                Some(ic) => c.icon(ic, ix, iy, if g.wins.is_empty() { 0.85 } else { 1.0 }),
                None => {
                    let l = g.name.chars().next().unwrap_or('?').to_uppercase().to_string();
                    c.fill(R::new(ix, iy, isz, isz), self.p(6), self.th.fg.a(0.14));
                    c.text(&self.text, &l, R::new(ix, iy, isz, isz), Face::Semi, isz / 2, Al::C, self.th.fg);
                }
            }
            if let Some(b) = g.wins.iter().find_map(|w| self.badges.get(&(w.0 as isize))) {
                c.icon(b, ix + isz - b.size * 2 / 3, iy - b.size / 5, 1.0);
            }
            if let Some((state, v)) = g.wins.iter().find_map(|w| self.progress.get(&(w.0 as isize))) {
                // A running job: a track that fills, solid when the total is unknown.
                let t = R::new(r.x + self.p(8), h - self.p(8), cell - self.p(16), self.p(3));
                c.fill(t, self.p(2), self.th.fg.a(0.22));
                let k = if *state & 1 != 0 { 1.0 } else { (*v as f32 / 65534.0).min(1.0) };
                c.fill(R { w: ((t.w as f32 * k) as i32).max(t.h), ..t }, self.p(2), self.th.accent);
            } else if !g.wins.is_empty() {
                let lw = self.p(if active { 16 } else if g.wins.len() > 1 { 9 } else { 4 });
                let col = if active || g.attention { self.th.accent } else { self.th.fg.a(0.5) };
                c.fill(R::new(r.x + (cell - lw) / 2, h - self.p(8), lw, self.p(3)), self.p(2), col);
            }
            self.s[DOCK].hits.push((r, Hit::App(i)));
        }
        let r = R::new(w - pad - desk, 0, desk + pad, h);
        let on = self.hot(DOCK, Hit::ShowDesk);
        c.fill(R::new(r.x + desk / 2, h / 2 - self.p(9), self.p(2).max(1), self.p(18)), self.p(1), if on { self.th.accent } else { self.th.fg.a(0.3) });
        self.s[DOCK].hits.push((r, Hit::ShowDesk));
        self.end(DOCK, c);
    }
    fn draw_status(&mut self) {
        let h = self.p(self.cfg.size);
        let (px, ip, gap) = (self.p(13), self.p(16), self.p(9));
        let (clock, date, _) = now_text(self.cfg.clock_24h);
        // "Tuesday, 29 December" -> "Tue 29"
        let short = {
            let mut it = date.split(' ');
            let (d, n) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
            format!("{} {}", &d[..3.min(d.len())], n)
        };
        let (fg, dim) = (self.th.fg.a(0.94), self.th.fg.a(0.62));
        let mut parts: Vec<(Hit, String, String, Col)> = Vec::new(); // what, glyph, text, glyph colour
        parts.push((Hit::Chevron, if self.cfg.top { "\u{E70D}" } else { "\u{E70E}" }.into(), String::new(), dim));
        for i in self.tray_split().0 {
            parts.push((Hit::Tray(i), String::new(), String::new(), fg));
        }
        let net = match &self.net.signal {
            Some((_, q)) => wifi_glyph(*q),
            None if self.net.online => "\u{E839}",
            None => "\u{F384}",
        };
        parts.push((Hit::Net, net.into(), String::new(), fg));
        let (v, mute) = self.vol.unwrap_or((0.0, true));
        let glyph = if mute { "\u{E74F}" } else { SPEAKER[((v * 3.99) as usize).min(3)] };
        parts.push((Hit::Volume, glyph.into(), if mute { String::new() } else { format!("{:.0}%", v * 100.0) }, fg));
        if let Some(b) = self.stats.battery {
            let base = if self.stats.charging { 0xE85A } else { 0xE850 };
            let g = char::from_u32(if b >= 95 { if self.stats.charging { 0xEBB5 } else { 0xE83F } } else { base + b as u32 / 10 }).unwrap_or(' ');
            parts.push((Hit::Battery, g.into(), format!("{b}%"), if b <= 20 && !self.stats.charging { self.th.accent } else { fg }));
        }
        parts.push((Hit::Notif, "\u{EA8F}".into(), String::new(), fg));
        let tw = |s: &str, f| if s.is_empty() { 0 } else { self.text.width(s, f, px) + self.p(2) };
        let widths: Vec<i32> = parts
            .iter()
            .map(|(_, g, t, _)| {
                let t = tw(t, Face::Text);
                let g = if g.is_empty() && t > 0 { 0 } else { ip };
                g + t + if g > 0 && t > 0 { self.p(5) } else { 0 } + gap * 2
            })
            .collect();
        let (dw, cw) = (tw(&short, Face::Text), tw(&clock, Face::Semi));
        let kw = dw + self.p(8) + cw + gap * 2;
        let edge = self.p(8);
        let mut c = self.glass(STATUS, edge * 2 + widths.iter().sum::<i32>() + kw);
        let mut x = edge;
        for ((hit, g, t, col), w) in parts.into_iter().zip(widths) {
            self.zone(STATUS, &mut c, x, w, hit);
            let mut at = x + gap;
            if let (Hit::Tray(i), true) = (hit, g.is_empty()) {
                if let Some(ic) = &self.tray[i].icon {
                    c.icon(ic, x + (w - ic.size) / 2, (h - ic.size) / 2, 1.0);
                }
            } else if !g.is_empty() {
                c.text(&self.text, &g, R::new(at, 0, ip + self.p(2), h), Face::Icon, if hit == Hit::Chevron { self.p(12) } else { ip }, Al::L, col);
                at += ip + self.p(5);
            }
            c.text(&self.text, &t, R::new(at, 0, x + w - at, h), Face::Text, px, Al::L, fg);
            x += w;
        }
        self.zone(STATUS, &mut c, x, kw, Hit::Clock);
        c.text(&self.text, &short, R::new(x + gap, 0, dw, h), Face::Text, px, Al::L, dim);
        c.text(&self.text, &clock, R::new(x + gap + dw + self.p(8), 0, cw, h), Face::Semi, px, Al::L, fg);
        self.end(STATUS, c);
    }
    fn say(&mut self, glyph: &'static str, text: String) {
        self.note = Some((glyph, text, unsafe { GetTickCount64() } + 3500));
        unsafe {
            SetTimer(Some(self.main()), T_PILL, 1000, None);
        }
        self.draw_pill();
    }
    /// One-second heartbeat that exists only while a timer or a message is showing.
    fn pill_tick(&mut self) {
        let now = unsafe { GetTickCount64() };
        if self.note.as_ref().is_some_and(|n| n.2 <= now) {
            self.note = None;
        }
        if self.timer.as_ref().is_some_and(|t| t.0 <= now) {
            let (_, l) = self.timer.take().unwrap();
            unsafe {
                let _ = MessageBeep(MB_ICONASTERISK);
            }
            self.stay = now + 8000;
            self.show_bar(&[PILL]);
            self.say("\u{E916}", if l.is_empty() { "Time is up".into() } else { format!("Time is up: {l}") });
            if let Some(n) = &mut self.note {
                n.2 += 5000;
            }
        }
        if self.note.is_none() && self.timer.is_none() {
            unsafe {
                let _ = KillTimer(Some(self.main()), T_PILL);
            }
        }
        if self.out(PILL) {
            self.draw_pill();
        }
    }
    fn clip_changed(&mut self) {
        match read_clip(self.main()) {
            Clip::Text(s) => {
                let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
                self.clips.retain(|c| *c != s);
                self.clips.insert(0, s);
                self.clips.truncate(30);
                if self.s[LAUNCH].shown && self.clip_mode {
                    self.search(); // rows refer to places in the history, which just moved
                    self.draw_launcher();
                }
                self.say("\u{E8C8}", format!("Copied: {one}"));
            }
            Clip::Image => self.say("\u{E91B}", "Picture copied".into()),
            Clip::Skip => {}
        }
    }

    // ---------- Alt+Tab ----------

    fn switch(&mut self, back: bool) {
        if !self.s[SWITCH].shown {
            self.close_popups();
            self.refresh();
            self.sw = shell::windows();
            self.sw.truncate(12);
            if self.sw.is_empty() {
                return;
            }
            unsafe {
                let _ = GetCursorPos(&mut self.mouse);
            }
            // Second in line is the previous window, unless nothing of the list is in front now.
            self.sel = if self.sw[0] == self.fg { 0 } else { self.sw.len() - 1 };
            let h = self.s[SWITCH].hwnd;
            self.thumbs = self.sw.iter().map(|w| unsafe { DwmRegisterThumbnail(h, *w).unwrap_or(0) }).collect();
            unsafe {
                SetTimer(Some(self.main()), T_ALT, 15, None);
            }
        }
        let n = self.sw.len();
        self.sel = (self.sel + if back { n - 1 } else { 1 }) % n;
        self.draw_switcher();
        unsafe {
            let _ = SetForegroundWindow(self.s[SWITCH].hwnd);
        }
    }
    fn commit(&mut self, i: usize) {
        unsafe {
            let _ = KillTimer(Some(self.main()), T_ALT);
        }
        if self.s[SWITCH].shown {
            if let Some(h) = self.sw.get(i) {
                shell::focus(*h);
            }
            self.close_popups();
        }
    }
    fn draw_switcher(&mut self) {
        let n = self.sw.len() as i32;
        let (cw, th, head, pad) = (self.p(248), self.p(140), self.p(34), self.p(14));
        let cols = n.min(((self.mon.w * 9 / 10) / cw).clamp(1, 5));
        let rows = (n + cols - 1) / cols;
        let ch = head + th + self.p(12);
        let (w, h) = (pad * 2 + cw * cols, pad * 2 + ch * rows);
        let isz = self.p(18);
        let mut c = self.begin(SWITCH, w, h);
        for i in 0..self.sw.len() {
            let r = R::new(pad + i as i32 % cols * cw, pad + i as i32 / cols * ch, cw, ch).inset(self.p(3));
            if i == self.sel {
                c.fill(r, self.p(8), self.th.fg.a(0.12));
                c.stroke(r, self.p(8), self.scale * 1.8, self.th.accent);
            }
            let win = self.sw[i];
            let app = self.owner.get(&(win.0 as isize)).cloned().unwrap_or_default();
            let key = (app.to_lowercase(), isz);
            self.want_icon(&key, &app, win.0 as isize);
            if let Some(Some(ic)) = self.icons.get(&key) {
                c.icon(ic, r.x + self.p(10), r.y + (head - isz) / 2, 1.0);
            }
            let tx = r.x + self.p(10) + isz + self.p(8);
            c.text(&self.text, &shell::title(win), R::new(tx, r.y, r.x + r.w - tx - self.p(8), head), Face::Text, self.p(12), Al::L, self.th.fg);
            // The compositor paints a live preview here; nothing is captured or copied.
            let area = R::new(r.x + self.p(10), r.y + head, r.w - self.p(20), r.h - head - self.p(10));
            self.thumb(&mut c, area, win, self.thumbs.get(i).copied().unwrap_or(0));
            self.s[SWITCH].hits.push((r, Hit::Win(i)));
        }
        self.place(SWITCH, R::new(self.mon.x + (self.mon.w - w) / 2, self.mon.y + (self.mon.h - h) / 2, w, h), true);
        self.end(SWITCH, c);
    }

    // ---------- launcher ----------

    fn grid(&self) -> bool {
        self.query.trim().is_empty() && !self.clip_mode
    }
    fn search(&mut self) {
        let q = self.query.trim().to_string();
        (self.sel, self.top, self.armed) = (0, 0, None);
        if self.clip_mode {
            let l = q.to_lowercase();
            self.results = self.clips.iter().enumerate().filter(|(_, c)| c.to_lowercase().contains(&l)).take(9).map(|(i, _)| Res::Clip(i)).collect();
            return;
        }
        if q.is_empty() {
            // Start: pinned apps first, then everything alphabetically.
            let pin = |a: &AppEntry| self.groups.iter().position(|g| g.pinned && g.name == a.name).unwrap_or(usize::MAX);
            let mut v: Vec<usize> = (0..self.apps.len()).collect();
            v.sort_by_key(|i| pin(&self.apps[*i]));
            self.results = v.into_iter().map(Res::App).collect();
            return;
        }
        let mut v: Vec<(i32, Res)> = Vec::new();
        if let Some(n) = calc(&q) {
            v.push((EXACT, Res::Calc(fmt_num(n))));
        }
        if let Some((s, l)) = timer(&q) {
            v.push((EXACT, Res::Timer(s, l)));
        }
        for (i, a) in self.apps.iter().enumerate() {
            if let Some(s) = score(&q, &a.name) {
                v.push((s + 20, Res::App(i)));
            }
        }
        for h in self.groups.iter().flat_map(|g| &g.wins) {
            let t = shell::title(*h);
            if let Some(s) = score(&q, &t) {
                v.push((s, Res::Win(h.0 as isize, t)));
            }
        }
        let mut cmds = vec![
            (Cmd::Lock, "Lock".to_string(), "\u{E72E}"),
            (Cmd::Sleep, "Sleep".into(), "\u{E708}"),
            (Cmd::Restart, "Restart".into(), "\u{E777}"),
            (Cmd::Shutdown, "Shut down".into(), "\u{E7E8}"),
            (Cmd::Tile, if self.undo.is_empty() { "Tile windows" } else { "Undo tiling" }.into(), "\u{ECA5}"),
            (Cmd::Clipboard, "Clipboard history".into(), "\u{E8C8}"),
            (Cmd::Settings, "Glint settings".into(), "\u{E713}"),
            (Cmd::Native, if self.cfg.replace_taskbar { "Windows taskbar: bring back" } else { "Windows taskbar: hide" }.into(), "\u{E90E}"),
            (Cmd::Quit, "Quit Glint".into(), "\u{E711}"),
        ];
        if self.timer.is_some() {
            cmds.push((Cmd::StopTimer, "Timer: stop".into(), "\u{E916}"));
        }
        for (c, n, g) in cmds {
            if let Some(s) = score(&q, &n) {
                v.push((s, Res::Cmd(c, n, g)));
            }
        }
        v.sort_by(|a, b| b.0.cmp(&a.0));
        let cut = cutoff(v.iter().map(|r| r.0));
        v.retain(|r| r.0 >= cut);
        v.truncate(7);
        if v.len() < 7 {
            v.push((0, Res::Web(q)));
        }
        self.results = v.into_iter().map(|r| r.1).collect();
    }
    fn draw_launcher(&mut self) {
        let (w, head, row, pad) = (self.p(640), self.p(60), self.p(46), self.p(8));
        let (tile_w, tile_h) = ((w - pad * 2) / COLS as i32, self.p(94));
        let n = self.results.len();
        let grid = self.grid() && n > 0;
        let body = if grid { tile_h * n.div_ceil(COLS).min(ROWS) as i32 } else { row * n.max(self.clip_mode as usize) as i32 };
        let h = head + if body > 0 { body + pad * 2 } else { 0 };
        let mut c = self.begin(LAUNCH, w, h);
        let fg = self.th.fg;
        let mark = if self.clip_mode { "\u{E8C8}" } else { "\u{E721}" };
        c.text(&self.text, mark, R::new(self.p(20), 0, self.p(24), head), Face::Icon, self.p(17), Al::L, self.th.accent);
        let qx = self.p(54);
        let qr = R::new(qx, 0, w - qx - self.p(20), head);
        if self.query.is_empty() {
            let hint = if self.clip_mode { "Search what you copied" } else { "Search, do a sum, or try \u{201C}timer 10\u{201D}" };
            c.text(&self.text, hint, R { x: qx + self.p(5), ..qr }, Face::Text, self.p(18), Al::L, fg.a(0.45));
        } else {
            c.text(&self.text, &self.query, qr, Face::Text, self.p(18), Al::L, fg);
        }
        let cx = qx + self.text.width(&self.query, Face::Text, self.p(18)).min(qr.w) + self.p(1);
        c.fill(R::new(cx, head / 2 - self.p(11), self.p(2).max(1), self.p(22)), 0, self.th.accent);
        if body > 0 {
            c.fill(R::new(0, head, w, self.p(1).max(1)), 0, fg.a(0.10));
        }
        if grid {
            self.draw_grid(&mut c, R::new(pad, head + pad, tile_w, tile_h));
        } else if self.clip_mode && n == 0 {
            let t = if self.clips.is_empty() { "Nothing copied yet" } else { "No match" };
            c.text(&self.text, t, R::new(self.p(24), head + pad, w - self.p(48), row), Face::Text, self.p(15), Al::L, fg.a(0.55));
        } else {
            self.draw_rows(&mut c, R::new(pad, head + pad, w - 2 * pad, row));
        }
        let r = R::new(self.mon.x + (self.mon.w - w) / 2, self.mon.y + self.mon.h * 18 / 100, w, h);
        self.place(LAUNCH, r, true);
        self.end(LAUNCH, c);
    }
    fn draw_grid(&mut self, c: &mut Canvas, t: R) {
        let isz = self.p(32);
        let first = self.top * COLS;
        for i in first..(first + ROWS * COLS).min(self.results.len()) {
            let Res::App(a) = self.results[i] else { continue };
            let k = (i - first) as i32;
            let r = R::new(t.x + k % COLS as i32 * t.w, t.y + k / COLS as i32 * t.h, t.w, t.h);
            if i == self.sel {
                c.fill(r.inset(self.p(2)), self.p(8), self.th.fg.a(0.10));
            }
            let key = (self.apps[a].id.clone(), isz);
            self.want_icon(&key, "", 0);
            let (ix, iy) = (r.x + (r.w - isz) / 2, r.y + self.p(16));
            if let Some(Some(ic)) = self.icons.get(&key) {
                c.icon(ic, ix, iy, 1.0);
            }
            let tr = R::new(r.x + self.p(8), iy + isz + self.p(8), r.w - self.p(16), self.p(20));
            c.text(&self.text, &self.apps[a].name, tr, Face::Text, self.p(12), Al::C, self.th.fg.a(0.88));
            self.s[LAUNCH].hits.push((r, Hit::Row(i)));
        }
        let rows = self.results.len().div_ceil(COLS);
        if rows > ROWS {
            let track = (ROWS as i32 * t.h) as f32;
            let len = (track * ROWS as f32 / rows as f32).max(self.p(20) as f32);
            let y = t.y + ((track - len) * self.top as f32 / (rows - ROWS) as f32) as i32;
            c.fill(R::new(c.dib.w - self.p(5), y, self.p(3), len as i32), self.p(2), self.th.fg.a(0.25));
        }
    }
    fn draw_rows(&mut self, c: &mut Canvas, t: R) {
        let (row, isz) = (t.h, self.p(24));
        let (fg, dim) = (self.th.fg, self.th.fg.a(0.55));
        let results = std::mem::take(&mut self.results);
        for (i, res) in results.iter().enumerate() {
            let r = R { y: t.y + row * i as i32, ..t };
            if i == self.sel {
                c.fill(r, self.p(6), fg.a(0.10));
                c.fill(R::new(r.x, r.y + row / 2 - self.p(8), self.p(3), self.p(16)), self.p(2), self.th.accent);
            }
            let ir = R::new(r.x + self.p(14), r.y + (row - isz) / 2, isz, isz);
            let mut glyph = String::new();
            let mut icon = None;
            let (name, hint) = match res {
                Res::App(a) => {
                    let a = &self.apps[*a];
                    icon = Some((a.id.clone(), String::new(), 0));
                    (a.name.clone(), "App")
                }
                Res::Win(win, t) => {
                    icon = Some((self.owner.get(win).cloned().unwrap_or_default(), String::new(), *win));
                    (t.clone(), "Open window")
                }
                Res::Clip(k) => {
                    glyph = "\u{E8A4}".into();
                    let one: Vec<&str> = self.clips[*k].split_whitespace().take(40).collect();
                    (one.join(" "), "Enter to paste")
                }
                Res::Calc(v) => {
                    glyph = "\u{E8EF}".into();
                    (v.clone(), "Enter to copy")
                }
                Res::Timer(s, l) => {
                    glyph = "\u{E916}".into();
                    (format!("Start a {} timer{}", mmss(*s), if l.is_empty() { String::new() } else { format!(": {l}") }), "Timer")
                }
                Res::Cmd(k, t, g) => {
                    glyph = g.to_string();
                    (t.clone(), if self.armed == Some(*k) { "Press Enter again to confirm" } else { "Command" })
                }
                Res::Web(q) => {
                    glyph = "\u{E774}".into();
                    (format!("Search the web for \u{201C}{q}\u{201D}"), "Browser")
                }
            };
            if let Some((id, fb, win)) = icon {
                // Window icons are keyed by lower-case path, the same as the dock's.
                let key = (if win != 0 { id.to_lowercase() } else { id }, isz);
                self.want_icon(&key, &fb, win);
                if let Some(Some(ic)) = self.icons.get(&key) {
                    c.icon(ic, ir.x, ir.y, 1.0);
                }
            } else {
                c.text(&self.text, &glyph, ir, Face::Icon, self.p(17), Al::C, fg.a(0.85));
            }
            let hw = self.text.width(hint, Face::Text, self.p(12)) + self.p(4);
            let tx = ir.x + isz + self.p(14);
            c.text(&self.text, &name, R::new(tx, r.y, r.x + r.w - tx - hw - self.p(26), row), Face::Text, self.p(15), Al::L, fg);
            let hc = if hint.starts_with("Press") { self.th.accent } else { dim };
            c.text(&self.text, hint, R::new(r.x + r.w - hw - self.p(14), r.y, hw, row), Face::Text, self.p(12), Al::Rt, hc);
            self.s[LAUNCH].hits.push((r, Hit::Row(i)));
        }
        self.results = results;
    }
    /// Read the list of installed apps in the background, so new ones appear without a restart.
    fn find_apps(&mut self) {
        let now = unsafe { GetTickCount64() };
        if self.apps_at != 0 && now - self.apps_at < 30_000 {
            return;
        }
        self.apps_at = now;
        let h = self.main().0 as isize;
        std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            post(h, M_APPS, Box::new(shell::installed()));
            unsafe { CoUninitialize() };
        });
    }
    fn toggle_launcher(&mut self) {
        if self.s[LAUNCH].shown { self.close_popups() } else { self.open_launcher(false) }
    }
    fn open_launcher(&mut self, clip: bool) {
        self.close_popups();
        if !clip {
            self.find_apps();
        }
        self.query.clear();
        self.clip_mode = clip;
        self.refresh();
        self.search();
        unsafe {
            let _ = GetCursorPos(&mut self.mouse);
        }
        self.draw_launcher();
        unsafe {
            let _ = SetForegroundWindow(self.s[LAUNCH].hwnd);
        }
        self.draw_dock();
    }
    fn close_popups(&mut self) {
        self.close_preview();
        let any = POPUPS.iter().any(|i| self.s[*i].shown);
        for t in self.thumbs.drain(..) {
            unsafe {
                let _ = DwmUnregisterThumbnail(t);
            }
        }
        for i in POPUPS {
            if self.s[i].shown {
                let r = self.s[i].pos;
                self.place(i, r, false);
                // Closed popups keep no pixels in memory.
                self.s[i].canvas = None;
                self.s[i].hover = None;
            }
        }
        if any {
            (self.armed, self.drag) = (None, None);
            // Keep a grid's worth of icons so Start reopens instantly; drop the rest.
            if self.icons.len() > 90 {
                let keep = self.p(self.cfg.size - 22);
                self.icons.retain(|k, _| k.1 == keep);
            }
            self.draw_bar();
        }
    }
    fn run(&mut self, i: usize) -> Vec<Act> {
        let Some(r) = self.results.get(i) else { return vec![] };
        let act = match r {
            Res::App(a) => vec![Act::Open(self.apps[*a].id.clone())],
            Res::Win(h, _) => {
                shell::focus(HWND(*h as *mut _));
                vec![]
            }
            Res::Clip(k) => {
                let ok = self.clips.get(*k).is_some_and(|s| copy(self.main(), s));
                shell::focus(self.fg);
                // Another program had the clipboard: pasting now would insert something else.
                if ok { vec![Act::Paste] } else { vec![] }
            }
            Res::Timer(s, l) => {
                self.timer = Some((unsafe { GetTickCount64() } + *s as u64 * 1000, l.clone()));
                unsafe {
                    SetTimer(Some(self.main()), T_PILL, 1000, None);
                }
                vec![]
            }
            Res::Calc(v) => {
                copy(self.main(), v);
                vec![]
            }
            Res::Web(q) => {
                let enc: String = q.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
                vec![Act::Open(format!("https://www.google.com/search?q={enc}"))]
            }
            Res::Cmd(c, ..) => {
                let c = *c;
                if c.risky() && self.armed != Some(c) {
                    self.armed = Some(c);
                    self.draw_launcher();
                    return vec![];
                }
                self.close_popups();
                return self.command(c);
            }
        };
        self.close_popups();
        act
    }
    fn command(&mut self, c: Cmd) -> Vec<Act> {
        match c {
            Cmd::Lock => vec![Act::Lock],
            Cmd::Sleep => vec![Act::Sleep],
            Cmd::Restart => vec![Act::Open("restart".into())],
            Cmd::Shutdown => vec![Act::Open("shutdown".into())],
            Cmd::Settings => {
                shell::edit(&config::path());
                vec![]
            }
            Cmd::Quit => vec![Act::Quit],
            Cmd::Clipboard => {
                self.open_launcher(true);
                vec![]
            }
            Cmd::StopTimer => {
                self.timer = None;
                self.draw_pill();
                vec![]
            }
            Cmd::Native => {
                Config::save("replace_taskbar", if self.cfg.replace_taskbar { "false" } else { "true" });
                self.reload();
                vec![]
            }
            Cmd::Tile => {
                if self.undo.is_empty() {
                    let mut a = shell::primary().1;
                    if self.cfg.autohide || !self.cfg.replace_taskbar {
                        a = R { h: a.h.min(self.mon.h), ..a };
                    }
                    self.undo = shell::tile(shell::tileable(), a, self.p(8));
                } else {
                    shell::untile(&std::mem::take(&mut self.undo));
                }
                vec![]
            }
        }
    }

    fn fetch_media(&self) {
        if let Some(p) = &self.player {
            let _ = p.send(None);
        }
    }

    // ---------- state ----------

    fn refresh(&mut self) {
        let ws = shell::windows();
        self.owner.retain(|h, _| ws.iter().any(|w| w.0 as isize == *h));
        for g in &mut self.groups {
            g.wins.clear();
        }
        for h in ws {
            let app = self.owner.entry(h.0 as isize).or_insert_with(|| shell::app_of(h)).clone();
            let key = app.to_lowercase();
            if let Some(g) = self.groups.iter_mut().find(|g| g.key == key) {
                g.wins.push(h);
                continue;
            }
            let name = if app.starts_with("shell:") { shell::title(h) } else { shell::pretty(&app) };
            self.groups.push(Group { key, name, launch: app, pinned: false, wins: vec![h], attention: false });
        }
        self.groups.retain(|g| g.pinned || !g.wins.is_empty());
        self.progress.retain(|h, _| self.owner.contains_key(h));
        self.badges.retain(|h, _| self.owner.contains_key(h));
        self.refresh_fg();
        if self.s[PREV].shown {
            match self.groups.iter().position(|g| Some(&g.key) == self.prev.as_ref()) {
                Some(i) => self.open_preview(i),
                None => self.close_preview(),
            }
        }
    }
    fn refresh_fg(&mut self) {
        let h = unsafe { GetForegroundWindow() };
        if self.s.iter().any(|s| s.hwnd == h) {
            return;
        }
        if h != self.fg && self.cfg.border {
            shell::border(self.fg, None);
            if self.owner.contains_key(&(h.0 as isize)) {
                let a = self.th.accent;
                shell::border(h, Some((a.0 as u32) << 16 | (a.1 as u32) << 8 | a.2 as u32));
            }
        }
        self.fg = h;
        self.label = if self.owner.contains_key(&(h.0 as isize)) { shell::title(h) } else { String::new() };
        if let Some(g) = self.groups.iter_mut().find(|g| g.wins.contains(&h)) {
            g.attention = false;
        }
        let fs = shell::is_fullscreen(h);
        if fs != self.fullscreen {
            self.fullscreen = fs;
            let e = self.s[EDGE].pos;
            self.place(EDGE, e, !fs);
            self.arrange(); // a bar that never hides must still get out of the way
        }
    }
    fn tick(&mut self) {
        let m = std::fs::metadata(config::path()).and_then(|m| m.modified()).ok();
        if m != self.mtime {
            self.reload();
        }
        if self.cfg.replace_taskbar {
            shell::hide_taskbar(); // Explorer sometimes brings it back
        }
        crate::tray::raise();
        let n = self.tray.len();
        self.tray.retain(|t| unsafe { IsWindow(Some(HWND(t.hwnd as *mut _))) }.as_bool()); // programs that died without tidying up
        if self.tray.len() != n {
            self.tray_changed();
        }
        self.refresh_fg();
        if self.fullscreen {
            return; // nothing of ours is visible: do no work under a game or a film
        }
        self.stats = self.sampler.sample();
        if self.minute == 99 {
            // First real sample: start the graphs flat instead of climbing from zero.
            self.cpu.fill(self.stats.cpu);
            self.mem.fill(self.stats.mem);
        }
        self.cpu.rotate_left(1);
        self.mem.rotate_left(1);
        *self.cpu.last_mut().unwrap() = self.stats.cpu;
        *self.mem.last_mut().unwrap() = self.stats.mem;
        let min = now_text(true).2;
        self.minute = min;
        if self.any_out() {
            self.vol = sys::volume();
            self.fetch_media();
            if self.ticks % 5 == 0 {
                self.ask(crate::net::Ask::Status);
            }
            self.ticks += 1;
            self.draw_status();
            self.arrange();
        }
        if self.s[PANEL].shown && self.drag.is_none() {
            self.draw_panel();
        }
    }
    fn reload(&mut self) {
        let at = std::fs::metadata(config::path()).and_then(|m| m.modified()).ok();
        let Some(new) = Config::load() else { return }; // busy: the next tick tries again
        self.mtime = at;
        let old = std::mem::replace(&mut self.cfg, new);
        if old == self.cfg {
            return;
        }
        if old.border {
            shell::border(self.fg, None);
        }
        self.fg = HWND::default();
        if old.replace_taskbar != self.cfg.replace_taskbar {
            if self.cfg.replace_taskbar { self.replace() } else { shell::restore(self.original) }
        }
        if old.clipboard != self.cfg.clipboard {
            self.listen();
        }
        self.bind_keys();
        self.style();
        self.relayout();
    }
    /// Start or stop following the clipboard. Stopping also forgets what was copied.
    fn listen(&mut self) {
        let h = self.main();
        unsafe {
            if self.cfg.clipboard {
                let _ = AddClipboardFormatListener(h);
            } else {
                let _ = RemoveClipboardFormatListener(h);
            }
        }
        if !self.cfg.clipboard {
            self.close_popups(); // the list on screen may point into the history
            self.results.clear();
            self.clips.clear();
        }
    }
    /// Put the Windows taskbar away, with a guard that brings it back if this process dies.
    fn replace(&mut self) {
        self.original = shell::original_state();
        if !std::mem::replace(&mut self.guarded, true) {
            crate::spawn_guard(self.original);
        }
        shell::take_over();
    }
    fn bind_keys(&mut self) {
        self.failed_keys.clear();
        let h = Some(self.main());
        let keys = [&self.cfg.key_launcher, &self.cfg.key_panel, &self.cfg.key_tile, &self.cfg.key_quit, &self.cfg.key_clipboard].map(|s| s.clone());
        for (i, k) in keys.into_iter().enumerate() {
            unsafe {
                let _ = UnregisterHotKey(h, i as i32 + 1);
                let ok = hotkey(&k).is_some_and(|(m, vk)| RegisterHotKey(h, i as i32 + 1, HOT_KEY_MODIFIERS(m) | MOD_NOREPEAT, vk).is_ok());
                if !ok {
                    self.failed_keys.push(k);
                }
            }
        }
        crate::keys::ALT_TAB.store(self.cfg.alt_tab, std::sync::atomic::Ordering::Relaxed);
        crate::keys::WIN.store(self.cfg.win_key, std::sync::atomic::Ordering::Relaxed);
        if self.cfg.alt_tab || self.cfg.win_key {
            crate::keys::start();
        }
        crate::pad::follow(self.cfg.touchpad, self.main().0 as isize, M_PAD);
        for (id, m, on) in [(6, MOD_ALT, self.cfg.alt_tab), (7, MOD_ALT | MOD_SHIFT, self.cfg.alt_tab), (8, MOD_WIN, self.cfg.win_key)] {
            unsafe {
                let _ = UnregisterHotKey(h, id);
                if on && RegisterHotKey(h, id, m, VK_F17.0 as u32).is_err() {
                    self.failed_keys.push(if id == 8 { "win" } else { "alt+tab" }.into());
                }
            }
        }
    }
    fn relayout(&mut self) {
        let scale = unsafe { GetDpiForWindow(self.main()) } as f32 / 96.0;
        if scale != self.scale {
            self.scale = scale;
            crate::tray::ICON_PX.store(self.p(16), std::sync::atomic::Ordering::Relaxed);
            self.icons.clear();
            self.text.reset();
        }
        if self.reserved {
            shell::reserve(self.main(), false, false, R::default(), 0, 0);
            self.reserved = false;
        }
        let (mon, work) = shell::primary();
        self.mon = if self.cfg.replace_taskbar { mon } else { work };
        if self.cfg.replace_taskbar && !self.cfg.autohide && self.cfg.reserve_space {
            shell::reserve(self.main(), true, self.cfg.top, mon, self.p(self.cfg.size + 2 * self.cfg.margin) , M_APPBAR);
            self.reserved = true;
        }
        // The edge strip is what wakes a hidden bar, so nothing has to poll the pointer.
        let t = self.p(2);
        let mut c = self.begin(EDGE, self.mon.w, t);
        c.fill(R::new(0, 0, self.mon.w, t), 0, Col(0, 0, 0, 1));
        let y = if self.cfg.top { self.mon.y } else { self.mon.y + self.mon.h - t };
        self.place(EDGE, R::new(self.mon.x, y, self.mon.w, t), !self.fullscreen);
        self.end(EDGE, c);
        // The apps say hello when Glint starts; the rest waits to be asked for.
        self.show_bar(if self.cfg.autohide { &[DOCK] } else { &BAR });
        self.refresh();
        self.draw_bar();
        if self.cfg.replace_taskbar {
            shell::hold(true);
        }
    }
    /// Bring out some parts of the bar. The others keep doing what they were doing.
    fn show_bar(&mut self, parts: &[usize]) {
        for &k in parts {
            (self.away[k], self.want[k]) = (0, 0.0);
        }
        unsafe {
            if self.slide != self.want {
                SetTimer(Some(self.main()), T_ANIM, 10, None);
            }
            if self.cfg.autohide {
                SetTimer(Some(self.main()), T_LEAVE, 150, None);
            }
        }
    }
    /// The pointer touched the screen edge at `x`: that part comes out and the others make way.
    fn touch(&mut self, x: i32) {
        let k = self.part(x);
        if self.want[k] == 0.0 {
            return;
        }
        for i in BAR {
            if i != k && self.cfg.autohide && !self.held(i) {
                self.want[i] = 1.0;
            }
        }
        self.show_bar(&[k]);
    }
    /// The part of the bar that `x` belongs to.
    fn part(&self, x: i32) -> usize {
        nearest(x, BAR.map(|i| (self.s[i].pos.x, self.s[i].pos.x + self.s[i].pos.w)))
    }
    /// A part stays out while something it opened is showing.
    fn held(&self, i: usize) -> bool {
        let open = |k: usize| self.s[k].shown;
        open(PANEL) && self.from == i
            || match i {
                PILL => self.stay > unsafe { GetTickCount64() },
                DOCK => open(PREV) || self.grab.is_some(),
                _ => open(TRAY) || open(CAL),
            }
    }
    fn animate(&mut self) {
        let waking = BAR.iter().any(|&i| self.slide[i] >= 1.0 && self.want[i] < 1.0);
        for i in BAR {
            self.slide[i] += (self.want[i] - self.slide[i]) * 0.34;
            if (self.want[i] - self.slide[i]).abs() < 0.02 {
                self.slide[i] = self.want[i];
            }
        }
        if self.slide == self.want {
            unsafe {
                let _ = KillTimer(Some(self.main()), T_ANIM);
            }
        }
        if waking {
            self.vol = sys::volume();
            self.ask(crate::net::Ask::Status);
            self.draw_bar();
        }
        for i in BAR {
            let r = R { y: self.bar_y(i), ..self.s[i].pos };
            self.place(i, r, self.out(i) && r.w > 0);
            if self.slide[i] >= 1.0 {
                self.s[i].hover = None;
            }
        }
    }
    /// Runs only while part of an auto-hiding bar is out: it slides away once the pointer has left for ~0.6 s.
    fn leave_check(&mut self) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        let t = self.p(self.cfg.size + 2 * self.cfg.margin);
        let near = p.x >= self.mon.x && p.x < self.mon.x + self.mon.w
            && if self.cfg.top { p.y < self.mon.y + t } else { p.y >= self.mon.y + self.mon.h - t };
        let over = near.then(|| self.part(p.x));
        for i in BAR {
            if over == Some(i) || self.held(i) {
                self.away[i] = 0;
            } else if self.want[i] == 0.0 {
                self.away[i] += 1;
                if self.away[i] >= 4 {
                    self.want[i] = 1.0;
                }
            }
        }
        unsafe {
            if self.slide != self.want {
                SetTimer(Some(self.main()), T_ANIM, 10, None);
            }
            if self.want == [1.0; 3] {
                let _ = KillTimer(Some(self.main()), T_LEAVE);
            }
        }
    }
    fn shutdown(&mut self) {
        shell::border(self.fg, None);
        if self.reserved {
            shell::reserve(self.main(), false, false, R::default(), 0, 0);
        }
        if self.cfg.replace_taskbar {
            shell::restore(self.original);
        }
    }

    // ---------- input ----------

    fn slider(&mut self, hit: Hit, x: i32) {
        let Some(r) = self.s[PANEL].hits.iter().find(|h| h.1 == hit).map(|h| h.0) else { return };
        let v = ((x - r.x) as f32 / r.w as f32).clamp(0.0, 1.0);
        match hit {
            Hit::VolBar => {
                sys::set_volume(v);
                self.vol = Some((v, false));
            }
            Hit::AppVol(k) => {
                if let Some(a) = self.vols.get_mut(k) {
                    a.level = v;
                    sys::set_app_volume(&a.name, v);
                }
            }
            _ => {
                sys::set_brightness(v);
                self.bri = Some(v.max(0.05));
            }
        }
        self.draw_panel();
        self.draw_status();
    }
    fn redraw(&mut self, i: usize) {
        match i {
            DOCK => self.draw_dock(),
            PREV => self.draw_preview(),
            TRAY => self.draw_tray(),
            CAL => self.draw_calendar(),
            STATUS => self.draw_status(),
            PILL => self.draw_pill(),
            SWITCH => self.draw_switcher(),
            LAUNCH => self.draw_launcher(),
            PANEL => self.draw_panel(),
            _ => {}
        }
    }
    fn click(&mut self, hit: Hit) -> Vec<Act> {
        if !matches!(hit, Hit::Power(_) | Hit::Row(_)) {
            self.armed = None;
        }
        match hit {
            Hit::Launcher => self.toggle_launcher(),
            Hit::Pill => self.toggle_panel(Page::Main, PILL),
            Hit::Battery => self.toggle_panel(Page::Main, STATUS),
            Hit::Net => self.toggle_panel(Page::Wifi, STATUS),
            Hit::TaskView => return vec![Act::Chord(vec![VK_LWIN, VK_TAB])],
            Hit::ShowDesk => return vec![Act::Chord(vec![VK_LWIN, VK_D])],
            Hit::Chevron => {
                let open = self.s[TRAY].shown;
                self.close_popups();
                if !open {
                    self.draw_tray();
                    self.front(TRAY);
                }
            }
            Hit::Tray(i) => self.tray_press(i, crate::tray::Press::Left),
            Hit::Card(i) => {
                if let Some(w) = self.pwins.get(i) {
                    shell::focus(*w);
                }
                self.close_preview();
            }
            Hit::CardX(i) => {
                if let Some(w) = self.pwins.get(i) {
                    shell::close(*w);
                }
            }
            Hit::CalPrev => self.turn_month(-1),
            Hit::CalNext => self.turn_month(1),
            Hit::Notif => {
                self.close_popups();
                return vec![Act::Chord(vec![VK_LWIN, VK_N])];
            }
            Hit::Tile(t) => self.press_tile(t),
            Hit::More(p) => self.turn_page(p),
            Hit::Back => self.turn_page(Page::Main),
            Hit::Out(i) => {
                if let Some(o) = self.outs.get(i) {
                    sys::set_output(&o.id);
                }
                self.turn_page(Page::Sound);
                self.vol = sys::volume();
                self.draw_status();
            }
            Hit::Join(i) => match self.net.list.get(i).cloned() {
                Some(n) if n.connected => {}
                Some(n) if !n.profile.is_empty() => {
                    self.say("\u{E701}", format!("Connecting to {}", n.ssid));
                    self.ask(crate::net::Ask::Connect(n.profile));
                }
                // Windows asks for the password itself; Glint never handles one.
                _ => {
                    self.close_popups();
                    return vec![Act::Open("ms-availablenetworks:".into())];
                }
            },
            Hit::NetSettings => {
                self.close_popups();
                return vec![Act::Open("ms-settings:network".into())];
            }
            Hit::Settings => {
                self.close_popups();
                return vec![Act::Open("ms-settings:".into())];
            }
            Hit::Win(i) => self.commit(i),
            Hit::Volume => {
                sys::toggle_mute();
                self.vol = sys::volume();
                self.draw_status();
                if self.s[PANEL].shown {
                    self.draw_panel();
                }
            }
            Hit::Clock => self.toggle_calendar(),
            Hit::Prev | Hit::Play | Hit::Next => {
                let k = match hit {
                    Hit::Prev => VK_MEDIA_PREV_TRACK,
                    Hit::Next => VK_MEDIA_NEXT_TRACK,
                    _ => VK_MEDIA_PLAY_PAUSE,
                };
                if let (Hit::Play, Some(m)) = (hit, &mut self.media) {
                    m.playing = !m.playing;
                }
                self.draw_panel();
                return vec![Act::Chord(vec![k])];
            }
            Hit::Power(c) => {
                if c.risky() && self.armed != Some(c) {
                    self.armed = Some(c);
                    self.draw_panel();
                } else {
                    self.close_popups();
                    return self.command(c);
                }
            }
            Hit::Row(i) => return self.run(i),
            Hit::App(i) => {
                if POPUPS.iter().any(|p| self.s[*p].shown) {
                    self.close_popups();
                }
                let Some(g) = self.groups.get(i) else { return vec![] };
                if g.wins.is_empty() {
                    return vec![Act::Open(g.launch.clone())];
                }
                match g.wins.iter().position(|w| *w == self.fg) {
                    Some(_) if g.wins.len() == 1 => shell::minimize(self.fg),
                    Some(_) => shell::focus(*g.wins.last().unwrap()), // back-most first, so clicks cycle
                    None => shell::focus(g.wins[0]),
                }
            }
            Hit::VolBar | Hit::BriBar | Hit::AppVol(_) => {}
        }
        vec![]
    }
    fn key(&mut self, vk: VIRTUAL_KEY) -> Vec<Act> {
        let n = self.results.len();
        match vk {
            VK_ESCAPE => self.close_popups(),
            _ if self.s[SWITCH].shown => match vk {
                VK_LEFT | VK_UP => self.switch(true),
                VK_RIGHT | VK_DOWN => self.switch(false),
                VK_RETURN => self.commit(self.sel),
                _ => {}
            },
            _ if !self.s[LAUNCH].shown => {}
            VK_RETURN => return self.run(self.sel),
            _ if n == 0 => {}
            VK_DOWN | VK_TAB | VK_UP | VK_LEFT | VK_RIGHT => {
                self.armed = None;
                self.sel = if self.grid() {
                    match vk {
                        VK_UP => self.sel.checked_sub(COLS).unwrap_or(self.sel),
                        VK_DOWN if self.sel + COLS < n => self.sel + COLS,
                        VK_DOWN => n - 1,
                        VK_LEFT => self.sel.saturating_sub(1),
                        _ => (self.sel + 1).min(n - 1),
                    }
                } else {
                    match vk {
                        VK_UP => (self.sel + n - 1) % n,
                        VK_DOWN | VK_TAB => (self.sel + 1) % n,
                        _ => self.sel,
                    }
                };
                let row = self.sel / COLS;
                self.top = self.top.clamp((row + 1).saturating_sub(ROWS), row);
                self.draw_launcher();
            }
            _ => {}
        }
        vec![]
    }
    fn typed(&mut self, u: u32) {
        match u {
            8 => {
                self.query.pop();
            }
            0x7F => self.query.clear(), // Ctrl+Backspace
            _ => match char::from_u32(u) {
                Some(ch) if !ch.is_control() && self.query.len() < 200 => self.query.push(ch),
                _ => return,
            },
        }
        self.search();
        self.draw_launcher();
    }

    fn on(&mut self, h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<(isize, Vec<Act>)> {
        let i = self.s.iter().position(|s| s.hwnd == h)?;
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, (lp.0 >> 16 & 0xFFFF) as i16 as i32);
        let done = Some((0, vec![]));
        if msg == self.m_created && msg != 0 {
            // Either our own announcement, or Explorer restarted and drew a fresh taskbar.
            let now = shell::native_taskbar().map_or(0, |h| h.0 as isize);
            if i == EDGE && std::mem::replace(&mut self.native, now) != now {
                shell::watch_taskbar();
                if self.cfg.replace_taskbar {
                    shell::take_over();
                }
                self.relayout();
            }
            return done;
        }
        if msg == self.m_shell && msg != 0 {
            let target = HWND(lp.0 as *mut _);
            if wp.0 as u32 == 0x8006 {
                if let Some(g) = self.groups.iter_mut().find(|g| g.wins.contains(&target)) {
                    g.attention = target != self.fg;
                }
            }
            unsafe {
                SetTimer(Some(self.main()), T_REFRESH, 60, None); // bursts collapse into one refresh
            }
            return done;
        }
        match msg {
            WM_TIMER => {
                match wp.0 {
                    T_TICK => self.tick(),
                    T_ANIM => self.animate(),
                    T_LEAVE => self.leave_check(),
                    T_PILL => self.pill_tick(),
                    T_TIP => self.show_tip(),
                    T_PREV => self.check_preview(),
                    T_HUD => self.hide_level(),
                    T_TRAY => self.tray_changed(),
                    T_ALT => {
                        // Letting go of Alt picks the highlighted window.
                        if unsafe { GetAsyncKeyState(VK_MENU.0 as i32) } >= 0 {
                            self.commit(self.sel);
                        }
                    }
                    T_REFRESH => {
                        unsafe {
                            let _ = KillTimer(Some(h), T_REFRESH);
                        }
                        self.refresh();
                        if self.any_out() {
                            self.draw_dock();
                            self.draw_pill();
                            self.arrange();
                        }
                    }
                    _ => {}
                }
                done
            }
            WM_PAINT => {
                unsafe {
                    let mut ps = PAINTSTRUCT::default();
                    let dc = BeginPaint(h, &mut ps);
                    if let (Some(c), false) = (&self.s[i].canvas, self.s[i].layered) {
                        let _ = BitBlt(dc, 0, 0, c.dib.w, c.dib.h, Some(c.dib.dc), 0, 0, SRCCOPY);
                    }
                    let _ = EndPaint(h, &ps);
                }
                done
            }
            WM_MOUSEMOVE if cfg!(feature = "probe") && wp.0 & 0x8000 == 0 => done,
            WM_MOUSEMOVE => {
                if i == EDGE {
                    let at = self.s[EDGE].pos.x + x;
                    self.touch(at);
                    return done;
                }
                if let Some(d) = self.drag {
                    self.slider(d, x);
                    return done;
                }
                if i == DOCK && self.grab.is_some() {
                    self.drag_app(x);
                    if self.grab.is_some_and(|g| g.2) {
                        return done;
                    }
                }
                // Windows also sends this when a window opens under a resting pointer; that is not a choice.
                let mut p = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                }
                if !cfg!(feature = "probe") && (i == LAUNCH || i == SWITCH) && std::mem::replace(&mut self.mouse, p) == p {
                    return done;
                }
                let hv = self.s[i].hits.iter().rev().find(|t| t.0.has(x, y)).map(|t| t.1);
                if hv != self.s[i].hover {
                    if self.s[i].hover.is_none() {
                        let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                        unsafe {
                            let _ = TrackMouseEvent(&mut t);
                        }
                    }
                    self.s[i].hover = hv;
                    if let (LAUNCH, Some(Hit::Row(r))) | (SWITCH, Some(Hit::Win(r))) = (i, hv) {
                        self.sel = r;
                    }
                    self.redraw(i);
                    self.hovered(i, hv);
                }
                done
            }
            WM_MOUSELEAVE if cfg!(feature = "probe") => done,
            WM_MOUSELEAVE => {
                if self.s[i].hover.take().is_some() {
                    self.hovered(i, None);
                    if self.s[i].shown {
                        self.redraw(i);
                    }
                }
                done
            }
            WM_LBUTTONDOWN => {
                match self.s[i].hits.iter().rev().find(|t| t.0.has(x, y)).map(|t| t.1) {
                    Some(hit) if hit.slides() => {
                        self.drag = Some(hit);
                        unsafe {
                            SetCapture(h);
                        }
                        self.slider(hit, x);
                    }
                    Some(Hit::App(k)) => {
                        self.grab = Some((k, x, false));
                        unsafe {
                            SetCapture(h);
                        }
                    }
                    _ => {}
                }
                done
            }
            WM_LBUTTONUP => {
                if self.drag.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    self.draw_panel();
                    return done;
                }
                if let Some((_, _, moved)) = self.grab.take() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if moved {
                        self.save_pins();
                        self.draw_dock();
                        return done;
                    }
                }
                let hit = self.s[i].hits.iter().rev().find(|t| t.0.has(x, y)).map(|t| t.1);
                self.hovered(i, None); // a click has answered the question the label would
                Some((0, hit.map(|t| self.click(t)).unwrap_or_default()))
            }
            WM_MBUTTONUP => match self.s[i].hits.iter().find(|t| t.0.has(x, y)).map(|t| t.1) {
                Some(Hit::App(g)) => Some((0, self.groups.get(g).map(|g| Act::Open(g.launch.clone())).into_iter().collect())),
                Some(Hit::Tray(k)) => {
                    self.tray_press(k, crate::tray::Press::Middle);
                    done
                }
                Some(Hit::Card(k)) => Some((0, self.click(Hit::CardX(k)))),
                _ => done,
            },
            WM_RBUTTONUP => match self.s[i].hits.iter().find(|t| t.0.has(x, y)).map(|t| t.1) {
                Some(Hit::App(g)) => {
                    self.hovered(i, None);
                    self.close_preview();
                    Some((0, vec![Act::Menu(g)]))
                }
                Some(Hit::Tray(k)) => {
                    self.hovered(i, None);
                    self.tray_press(k, crate::tray::Press::Right);
                    done
                }
                _ if BAR.contains(&i) => Some((0, vec![Act::BarMenu])),
                _ => done,
            },
            WM_MOUSEWHEEL if i == LAUNCH => {
                if self.grid() {
                    let up = (wp.0 >> 16) as u16 as i16 > 0;
                    self.top = if up { self.top.saturating_sub(1) } else { (self.top + 1).min(self.results.len().div_ceil(COLS).saturating_sub(ROWS)) };
                    self.sel = self.sel.clamp(self.top * COLS, ((self.top + ROWS) * COLS).min(self.results.len()).max(1) - 1);
                    self.draw_launcher();
                }
                done
            }
            WM_MOUSEWHEEL if i == STATUS || i == PANEL => {
                let d = (wp.0 >> 16) as u16 as i16 as f32 / 120.0;
                if let Some((v, _)) = sys::volume() {
                    let v = (v + d * 0.02).clamp(0.0, 1.0);
                    sys::set_volume(v);
                    self.vol = Some((v, false));
                    self.draw_status();
                    if self.s[PANEL].shown {
                        self.draw_panel();
                    }
                }
                done
            }
            WM_CLIPBOARDUPDATE => {
                self.clip_changed();
                done
            }
            // With Alt held, keys arrive as system keys; swallow them so no window menu opens.
            WM_SYSKEYDOWN | WM_SYSKEYUP | WM_SYSCHAR if i == SWITCH => Some((0, if msg == WM_SYSKEYDOWN { self.key(VIRTUAL_KEY(wp.0 as u16)) } else { vec![] })),
            WM_KEYDOWN => Some((0, self.key(VIRTUAL_KEY(wp.0 as u16)))),
            WM_CHAR if i == LAUNCH => {
                self.typed(wp.0 as u32);
                done
            }
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 && POPUPS.contains(&i) => {
                self.close_popups();
                done
            }
            // Report "active" to the compositor always, or it swaps the blur for flat grey.
            WM_NCACTIVATE => Some((unsafe { DefWindowProcW(h, msg, WPARAM(1), LPARAM(-1)) }.0, vec![])),
            WM_ERASEBKGND => Some((1, vec![])),
            WM_MOUSEACTIVATE if !POPUPS.contains(&i) => Some((MA_NOACTIVATE as isize, vec![])),
            WM_HOTKEY => match wp.0 {
                1 => {
                    self.toggle_launcher();
                    done
                }
                2 => {
                    self.toggle_panel(Page::Main, PILL);
                    done
                }
                3 => Some((0, self.command(Cmd::Tile))),
                4 => Some((0, vec![Act::Quit])),
                5 => {
                    if self.s[LAUNCH].shown { self.close_popups() } else { self.open_launcher(true) }
                    done
                }
                8 => match crate::keys::CODE.swap(0, std::sync::atomic::Ordering::Relaxed) {
                    0 => {
                        self.toggle_launcher();
                        done
                    }
                    10 => {
                        self.toggle_panel(Page::Main, PILL);
                        done
                    }
                    n if (n as usize) <= self.groups.len() => Some((0, self.click(Hit::App(n as usize - 1)))),
                    _ => done,
                },
                6 | 7 => {
                    self.switch(wp.0 == 7);
                    done
                }
                _ => done,
            },
            M_APPS => {
                let apps = *unsafe { Box::from_raw(lp.0 as *mut Vec<AppEntry>) };
                if apps.is_empty() || apps == self.apps {
                    return done;
                }
                self.apps = apps;
                if self.s[LAUNCH].shown {
                    self.search();
                    self.draw_launcher();
                }
                done
            }
            M_TRAY => {
                let e = *unsafe { Box::from_raw(lp.0 as *mut crate::tray::Event) };
                self.tray_event(e);
                done
            }
            M_PAD => {
                if cfg!(feature = "probe") {
                    crate::pad::UP.store((lp.0 >> 2) as i32, std::sync::atomic::Ordering::Relaxed);
                }
                self.edge_slide(wp.0, crate::pad::Side::of(lp.0 & 3));
                done
            }
            M_SKIP => {
                let (next, ok) = *unsafe { Box::from_raw(lp.0 as *mut (bool, bool)) };
                self.skip = Some((next, ok, self.media.as_ref().map(|m| m.title.clone()).unwrap_or_default()));
                self.draw_skip();
                done
            }
            M_NET => {
                let n = *unsafe { Box::from_raw(lp.0 as *mut crate::net::State) };
                if n != self.net {
                    self.net = n;
                    if self.any_out() {
                        self.draw_status();
                        self.arrange();
                    }
                    if self.s[PANEL].shown && self.drag.is_none() {
                        self.draw_panel();
                    }
                }
                done
            }
            M_ICON => {
                let (key, ic) = *unsafe { Box::from_raw(lp.0 as *mut IconDone) };
                let dock = key.1 == self.p(self.cfg.size - 22);
                if ic.is_some() {
                    // Kept even if the popup that wanted it has closed: it is not asked for twice.
                    self.icons.insert(key, ic);
                    if dock {
                        self.draw_dock();
                    } else if self.s[LAUNCH].shown {
                        self.draw_launcher();
                    } else if self.s[SWITCH].shown {
                        self.draw_switcher();
                    }
                }
                done
            }
            M_MEDIA => {
                let m = *unsafe { Box::from_raw(lp.0 as *mut Option<Media>) };
                if m != self.media {
                    self.media = m;
                    if self.skip.is_some() {
                        self.draw_skip();
                    }
                    if self.any_out() {
                        self.draw_pill();
                    }
                    if self.s[PANEL].shown {
                        self.draw_panel();
                    }
                }
                done
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED if i == EDGE => {
                self.relayout();
                done
            }
            WM_ENDSESSION if i == EDGE && wp.0 != 0 => {
                self.shutdown();
                done
            }
            // Alt+F4 on a popup closes that popup; only `--quit`, which asks the edge strip, ends Glint.
            WM_CLOSE if i == EDGE => Some((0, vec![Act::Quit])),
            WM_CLOSE => {
                self.close_popups();
                done
            }
            _ => None,
        }
    }
}

/// Hand a heap value to the UI thread through its message queue.
pub fn post<T>(h: isize, msg: u32, v: Box<T>) {
    let p = Box::into_raw(v);
    unsafe {
        if PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(0), LPARAM(p as isize)).is_err() {
            drop(Box::from_raw(p));
        }
    }
}

fn copy(h: HWND, s: &str) -> bool {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    let u: Vec<u16> = s.encode_utf16().chain([0]).collect();
    unsafe {
        // Programs hold the clipboard for a few milliseconds at a time.
        if !(0..10).any(|_| OpenClipboard(Some(h)).is_ok() || { std::thread::sleep(std::time::Duration::from_millis(10)); false }) {
            return false;
        }
        let _ = EmptyClipboard();
        let mut ok = false;
        if let Ok(m) = GlobalAlloc(GMEM_MOVEABLE, u.len() * 2) {
            let p = GlobalLock(m) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(u.as_ptr(), p, u.len());
                let _ = GlobalUnlock(m);
                ok = SetClipboardData(13, Some(HANDLE(m.0))).is_ok();
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

enum Clip {
    Text(String),
    Image,
    Skip,
}
/// Password managers tag what they copy; anything tagged is never read.
fn read_clip(h: HWND) -> Clip {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    unsafe {
        let fmt = |n: PCWSTR| RegisterClipboardFormatW(n);
        let has = |f: u32| IsClipboardFormatAvailable(f).is_ok();
        let mine = GetClipboardOwner().is_ok_and(|o| o == h);
        if mine || has(fmt(w!("ExcludeClipboardContentFromMonitorProcessing"))) || has(fmt(w!("Clipboard Viewer Ignore"))) {
            return Clip::Skip;
        }
        if OpenClipboard(Some(h)).is_err() {
            return Clip::Skip;
        }
        let read = |f: u32| -> Option<Vec<u8>> {
            let m = HGLOBAL(GetClipboardData(f).ok()?.0);
            let n = GlobalSize(m);
            if n > 200_000 {
                return None;
            }
            let p = GlobalLock(m) as *const u8;
            if p.is_null() {
                return None;
            }
            let v = std::slice::from_raw_parts(p, n).to_vec();
            let _ = GlobalUnlock(m);
            Some(v)
        };
        let private = fmt(w!("CanIncludeInClipboardHistory"));
        let r = if has(private) && read(private).is_some_and(|v| v.iter().take(4).all(|b| *b == 0)) {
            Clip::Skip
        } else if has(13) {
            let u: Vec<u16> = read(13).unwrap_or_default().chunks_exact(2).map(|b| u16::from_ne_bytes([b[0], b[1]])).take_while(|c| *c != 0).collect();
            let s = String::from_utf16_lossy(&u);
            if s.trim().is_empty() { Clip::Skip } else { Clip::Text(s) }
        } else if has(2) || has(8) {
            Clip::Image
        } else {
            Clip::Skip
        };
        let _ = CloseClipboard();
        r
    }
}

fn track(m: HMENU, owner: HWND) -> usize {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(owner);
        let r = TrackPopupMenu(m, TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_CENTERALIGN | TPM_RIGHTBUTTON, p.x, p.y, None, owner, None).0 as usize;
        let _ = DestroyMenu(m);
        r
    }
}
fn item(m: HMENU, id: usize, text: &str) {
    unsafe {
        let _ = if text.is_empty() {
            AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null())
        } else {
            let t: String = text.replace('&', "&&").chars().take(60).collect();
            AppendMenuW(m, MF_STRING, id, &HSTRING::from(t))
        };
    }
}
/// An app's menu: its windows, what it opened recently, and the usual actions.
fn menu(i: usize) {
    let Some((owner, wins, launch, key, pinned, id)) = APP.with_borrow(|a| {
        let a = a.as_ref()?;
        let g = a.groups.get(i)?;
        let id = a.apps.iter().find(|x| x.name == g.name).map(|x| x.id.trim_start_matches(r"shell:AppsFolder\").to_string());
        Some((a.s[DOCK].hwnd, g.wins.clone(), g.launch.clone(), g.key.clone(), g.pinned, id))
    }) else { return };
    let id = id.or_else(|| wins.first().and_then(|w| shell::app_id_of(*w)));
    let recent = id.map(|i| shell::recent(&i)).unwrap_or_default();
    let Ok(m) = (unsafe { CreatePopupMenu() }) else { return };
    for (k, w) in wins.iter().take(12).enumerate() {
        item(m, 10 + k, &shell::title(*w));
    }
    if !wins.is_empty() {
        item(m, 0, "");
    }
    for (k, (name, _)) in recent.iter().enumerate() {
        item(m, 40 + k, &format!("Recent: {name}"));
    }
    if !recent.is_empty() {
        item(m, 0, "");
    }
    item(m, 1, if wins.is_empty() { "Open" } else { "New window" });
    item(m, 3, if pinned { "Unpin from the bar" } else { "Pin to the bar" });
    if !wins.is_empty() {
        item(m, 2, if wins.len() > 1 { "Close all windows" } else { "Close window" });
    }
    match track(m, owner) {
        1 => shell::open(&launch),
        2 => wins.iter().for_each(|w| shell::close(*w)),
        3 => APP.with_borrow_mut(|a| {
            if let Some(a) = a {
                a.toggle_pin(&key);
            }
        }),
        r if (10..40).contains(&r) => shell::focus(wins[r - 10]),
        r if r >= 40 => shell::open(&recent[r - 40].1),
        _ => {}
    }
}
/// Right-click on the bar itself.
fn bar_menu() {
    let Some((owner, replacing)) = APP.with_borrow(|a| a.as_ref().map(|a| (a.s[DOCK].hwnd, a.cfg.replace_taskbar))) else { return };
    let Ok(m) = (unsafe { CreatePopupMenu() }) else { return };
    item(m, 1, "Task Manager");
    item(m, 2, "Glint settings");
    item(m, 0, "");
    item(m, 3, if replacing { "Bring back the Windows taskbar" } else { "Hide the Windows taskbar" });
    item(m, 4, "Quit Glint");
    match track(m, owner) {
        1 => shell::open("taskmgr.exe"),
        2 => shell::edit(&config::path()),
        3 => Config::save("replace_taskbar", if replacing { "false" } else { "true" }), // picked up within two seconds
        4 => unsafe { PostQuitMessage(0) },
        _ => {}
    }
}

fn perform(a: Act) {
    match a {
        Act::Open(t) if t == "restart" => power("/r"),
        Act::Open(t) if t == "shutdown" => power("/s"),
        Act::Open(t) => shell::open(&t),
        Act::Menu(i) => menu(i),
        Act::BarMenu => bar_menu(),
        Act::Chord(k) => sys::chord(&k),
        Act::Paste => {
            std::thread::sleep(std::time::Duration::from_millis(70)); // let focus land first
            sys::chord(&[VK_CONTROL, VK_V]);
        }
        Act::Lock => unsafe {
            let _ = LockWorkStation();
        },
        Act::Sleep => unsafe {
            let _ = SetSuspendState(false, false, false);
        },
        Act::Quit => unsafe { PostQuitMessage(0) },
    }
}
/// Windows still asks apps to save: no /f, so unsaved work can block it.
fn power(flag: &str) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("shutdown").args([flag, "/t", "0"]).creation_flags(0x0800_0000).spawn();
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Calls that re-enter while state is borrowed fall through to the default handler.
    let r = APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().and_then(|a| a.on(h, msg, wp, lp))));
    match r {
        Some((v, acts)) => {
            acts.into_iter().for_each(perform);
            LRESULT(v)
        }
        None => DefWindowProcW(h, msg, wp, lp),
    }
}

pub fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // Dark context menus: exported by ordinal only, so absent on some builds.
        if let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) {
            if let Some(f) = GetProcAddress(ux, windows::core::PCSTR(135 as *const u8)) {
                let f: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
                f(1);
            }
        }
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        RegisterClassW(&WNDCLASSW { lpszClassName: LIVE, ..wc });
    }
    let mut a = App::new();
    a.create();
    let main = a.main();
    unsafe {
        a.m_shell = RegisterWindowMessageW(w!("SHELLHOOK"));
        a.m_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let _ = RegisterShellHookWindow(main);
    }
    if a.cfg.replace_taskbar {
        a.replace();
    }
    a.load_pins();
    a.native = shell::native_taskbar().map_or(0, |h| h.0 as isize);
    a.inline = match std::fs::read_to_string(config::dir().join("glint.tray")) {
        Ok(s) => s.lines().map(str::to_string).collect(),
        Err(_) => shell::promoted(),
    };
    a.asker = Some(crate::net::worker(main.0 as isize, M_NET));
    a.ask(crate::net::Ask::Status);
    a.loader = Some(icon_loader(main.0 as isize));
    a.player = Some(media_loader(main.0 as isize));
    shell::watch_taskbar();
    if a.cfg.clipboard {
        a.listen();
    }
    a.stats = a.sampler.sample();
    a.mem.fill(a.stats.mem);
    a.vol = sys::volume();
    a.bind_keys();
    if !a.failed_keys.is_empty() {
        let _ = std::fs::write(config::dir().join("glint.log"), format!("Hotkeys already taken by another app: {}\n", a.failed_keys.join(", ")));
    }
    a.relayout();
    crate::tray::start(main, M_TRAY);
    unsafe {
        SetCoalescableTimer(Some(main), T_TICK, 2000, None, 400);
    }
    a.find_apps();
    APP.set(Some(a));
    unsafe {
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    APP.with_borrow_mut(|a| {
        if let Some(a) = a {
            a.shutdown();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_bar_spreads_without_overlap() {
        assert_eq!(spread(2560, 14, 14, [413, 520, 600]), [14, 1020, 1946]);
        // Many apps on a small screen: they give up the exact middle before touching anything.
        for apps in (100..620).step_by(20) {
            let w = [110, apps, 400];
            let x = spread(1200, 8, 8, w);
            assert!(x[0] + w[0] + 8 <= x[1] && x[1] + w[1] + 8 <= x[2] && x[2] + w[2] <= 1192, "{apps}: {x:?}");
        }
    }
    #[test]
    fn each_stretch_of_the_edge_has_one_part() {
        let s = [(14, 427), (1019, 1541), (1965, 2546)];
        let at = |x| nearest(x, s);
        assert_eq!([0, 427, 722, 723, 1280, 1752, 1753, 2559].map(at), [0, 0, 0, 1, 1, 1, 2, 2]);
    }
    #[test]
    fn whatever_stops_work_asks_first() {
        assert!([Cmd::Sleep, Cmd::Restart, Cmd::Shutdown].into_iter().all(Cmd::risky));
        assert!(!Cmd::Lock.risky());
    }
}
