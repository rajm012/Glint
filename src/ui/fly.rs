//! What opens from the bar: hover labels, window previews, the tray, the calendar, the control panel.
use super::*;
use crate::net::Ask;
use crate::tray::{Event, Item, Press};

pub fn days(y: i32, m: u32) -> u32 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}
/// 0 = Sunday.
pub fn weekday(y: i32, m: u32, d: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    (y + y / 4 - y / 100 + y / 400 + T[m as usize - 1] + d as i32).rem_euclid(7) as u32
}
/// 0 = Sunday, from the user's regional settings.
fn first_day() -> u32 {
    use windows::Win32::Globalization::*;
    let mut b = [0u16; 4];
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IFIRSTDAYOFWEEK, Some(&mut b)) };
    if n > 0 { ((b[0] as u32).wrapping_sub(48) + 1) % 7 } else { 0 }
}

impl App {
    /// A popup centred on `cx`, just off the bar, kept on screen.
    pub(super) fn by_bar(&self, cx: i32, w: i32, h: i32) -> R {
        let m = self.p(self.cfg.margin);
        let bar = self.p(self.cfg.size) + 2 * m;
        let y = if self.cfg.top { self.mon.y + bar } else { self.mon.y + self.mon.h - bar - h };
        R::new((cx - w / 2).clamp(self.mon.x + m, (self.mon.x + self.mon.w - m - w).max(self.mon.x + m)), y, w, h)
    }
    /// Where something clickable is on screen.
    fn at(&self, i: usize, hit: Hit) -> Option<R> {
        let s = &self.s[i];
        s.hits.iter().find(|h| h.1 == hit).map(|h| R::new(h.0.x + s.pos.x, h.0.y + s.pos.y, h.0.w, h.0.h))
    }
    pub(super) fn front(&self, i: usize) {
        unsafe {
            let _ = SetForegroundWindow(self.s[i].hwnd);
        }
    }

    // ---------- hover labels ----------

    fn tip_text(&self, i: usize, hit: Hit) -> Option<String> {
        let pct = |v: f32| format!("{:.0}%", v * 100.0);
        Some(match hit {
            Hit::Launcher => "Start".into(),
            Hit::TaskView => "Task view and desktops".into(),
            Hit::App(k) => self.groups.get(k)?.name.clone(),
            Hit::ShowDesk => "Show desktop".into(),
            Hit::Chevron => "Background apps".into(),
            Hit::Tray(k) => {
                let t = self.tray.get(k)?;
                if t.tip.trim().is_empty() { shell::pretty(&t.exe) } else { t.tip.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("  \u{B7}  ") }
            }
            Hit::Net => self.net_text(),
            Hit::Volume => match self.vol {
                Some((_, true)) => "Muted. Click to unmute".into(),
                Some((v, _)) => format!("Volume {}. Scroll to change, click to mute", pct(v)),
                None => "No speakers".into(),
            },
            Hit::Battery => {
                let b = self.stats.battery?;
                match self.stats.left {
                    _ if self.stats.charging => format!("Battery {b}%, plugged in"),
                    Some(s) => format!("Battery {b}%, {} h {:02} min left", s / 3600, s / 60 % 60),
                    None => format!("Battery {b}%"),
                }
            }
            Hit::Clock => now_text(self.cfg.clock_24h).1,
            Hit::Pill => "Control panel".into(),
            Hit::VolBar => "Volume".into(),
            Hit::BriBar => "Brightness".into(),
            Hit::Prev => "Previous track".into(),
            Hit::Play => "Play or pause".into(),
            Hit::Next => "Next track".into(),
            Hit::Power(Cmd::Lock) => "Lock".into(),
            Hit::Power(Cmd::Sleep) => "Sleep".into(),
            Hit::Power(Cmd::Restart) => "Restart".into(),
            Hit::Power(_) => "Shut down".into(),
            Hit::Settings => "Windows settings".into(),
            Hit::Tile(Tl::Wifi) => "Turn Wi-Fi on or off".into(),
            Hit::Tile(Tl::Bluetooth) => "Turn Bluetooth on or off".into(),
            Hit::Tile(Tl::Sound) | Hit::More(Page::Sound) => "Choose speakers, set app volumes".into(),
            Hit::Tile(Tl::Mic) => "Mute or unmute the microphone".into(),
            Hit::More(Page::Wifi) => "Choose a network".into(),
            Hit::Back => "Back".into(),
            Hit::Notif => "Notifications".into(),
            Hit::CalPrev => "Previous month".into(),
            Hit::CalNext => "Next month".into(),
            Hit::CardX(_) => "Close window".into(),
            // App names in Start that did not fit under their icon.
            Hit::Row(k) if i == LAUNCH && self.grid() => match self.results.get(k)? {
                Res::App(a) if self.text.width(&self.apps[*a].name, Face::Text, self.p(12)) > self.p(88) => self.apps[*a].name.clone(),
                _ => return None,
            },
            _ => return None,
        })
    }
    fn net_text(&self) -> String {
        match &self.net.signal {
            Some((n, q)) if !n.is_empty() => format!("{n}, signal {q}%"),
            Some((_, q)) => format!("Wi-Fi connected, signal {q}%"),
            None if self.net.online => "Connected".into(),
            None => "Not connected".into(),
        }
    }
    /// The pointer moved to something new (or to nothing).
    pub(super) fn hovered(&mut self, i: usize, hit: Option<Hit>) {
        if self.s[TIP].shown {
            self.tip_last = unsafe { GetTickCount64() };
            let r = self.s[TIP].pos;
            self.place(TIP, r, false);
        }
        if let Some((TRAY | STATUS, Hit::Tray(k))) = self.tip {
            if let Some(t) = self.tray.get(k) {
                t.tell(Press::Leave, 0, 0);
            }
        }
        self.tip = hit.map(|h| (i, h));
        unsafe {
            if self.tip.is_none() {
                let _ = KillTimer(Some(self.main()), T_TIP);
                return;
            }
            // Once one label has shown, the next ones follow at once.
            let warm = self.s[PREV].shown || GetTickCount64().saturating_sub(self.tip_last) < 500;
            SetTimer(Some(self.main()), T_TIP, if warm { 40 } else { 350 }, None);
        }
    }
    pub(super) fn show_tip(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.main()), T_TIP);
        }
        let Some((i, hit)) = self.tip else { return };
        if !self.s[i].shown || self.s[i].hover != Some(hit) || self.drag.is_some() || self.grab.is_some_and(|g| g.2) {
            return;
        }
        if let Hit::App(k) = hit {
            if self.groups.get(k).is_some_and(|g| !g.wins.is_empty()) {
                return self.open_preview(k);
            }
        }
        if i == DOCK {
            self.close_preview();
        }
        if let Hit::Tray(k) = hit {
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
            }
            if let Some(t) = self.tray.get(k) {
                t.tell(Press::Enter, p.x, p.y);
            }
        }
        let (Some(t), Some(r)) = (self.tip_text(i, hit), self.at(i, hit)) else { return };
        let (px, pad, h) = (self.p(12), self.p(11), self.p(28));
        let w = (self.text.width(&t, Face::Text, px) + pad * 2 + 2).min(self.p(520));
        let mut c = self.begin(TIP, w, h);
        let full = R::new(0, 0, w, h);
        c.fill(full, h / 2, self.th.bg.a(0.97));
        c.rim(full, h / 2, self.scale, Col::hex(0xFFFFFF));
        c.text(&self.text, &t, R::new(pad, 0, w - pad * 2, h), Face::Text, px, Al::C, self.th.fg);
        let on_bar = BAR.contains(&i);
        let edge = if on_bar { self.s[i].pos } else { r };
        let gap = self.p(7);
        let above = edge.y - gap - h;
        let y = if above < self.mon.y || (on_bar && self.cfg.top) { edge.y + edge.h + gap } else { above };
        let x = (r.x + r.w / 2 - w / 2).clamp(self.mon.x + gap, self.mon.x + self.mon.w - gap - w);
        self.place(TIP, R::new(x, y, w, h), true);
        self.end(TIP, c);
    }

    // ---------- touchpad edges ----------

    /// A finger slides along an edge of the touchpad: right for volume, left for brightness, bottom to skip tracks.
    pub(super) fn edge_slide(&mut self, what: usize, side: crate::pad::Side) {
        use crate::pad::*;
        use std::sync::atomic::Ordering::Relaxed;
        if side == Side::Bottom {
            match what {
                BEGAN => self.pad = Some((0.0, 0)),
                MOVED => {
                    QUEUED.store(false, Relaxed);
                    let far = UP.load(Relaxed);
                    // One swipe is one track, however long it gets.
                    if far.abs() >= SKIP && self.pad.take().is_some() {
                        if let Some(p) = &self.player {
                            let _ = p.send(Some(far > 0));
                        }
                    }
                }
                _ => self.pad = None,
            }
            return;
        }
        let right = side == Side::Right;
        match what {
            BEGAN => {
                self.vol = sys::volume();
                self.pad = if right { self.vol.map(|v| v.0) } else { sys::brightness() }.map(|v| (v, 0));
            }
            MOVED => {
                QUEUED.store(false, Relaxed);
                let Some((was, seen)) = self.pad else { return };
                let up = UP.load(Relaxed);
                // Most of the pad's height covers the whole range. Going past an end does not have to be undone first.
                let v = (was + (up - seen) as f32 / 850.0).clamp(if right { 0.0 } else { 0.05 }, 1.0);
                let new = (v * 100.0).round() != (was * 100.0).round();
                self.pad = Some((v, up));
                if new && right {
                    sys::set_volume((v * 100.0).round() / 100.0);
                    self.vol = sys::volume();
                    if self.out(STATUS) {
                        self.draw_status();
                        self.arrange();
                    }
                } else if new {
                    sys::set_brightness(v);
                    self.bri = Some(v);
                }
                if new && self.s[PANEL].shown && self.drag.is_none() {
                    self.draw_panel();
                }
            }
            _ => {}
        }
        self.draw_level(right);
    }
    fn draw_level(&mut self, right: bool) {
        let Some((v, _)) = self.pad else { return };
        self.skip = None;
        let mute = right && self.vol.is_none_or(|v| v.1);
        let glyph = if !right { "\u{E706}" } else if mute { "\u{E74F}" } else { SPEAKER[((v * 3.99) as usize).min(3)] };
        let (w, h, pad) = (self.p(240), self.p(44), self.p(16));
        let (gw, nw) = (self.p(26), self.p(42));
        let mut c = self.hud(w, h, glyph);
        let t = R::new(pad + gw, h / 2 - self.p(2), w - pad * 2 - gw - nw, self.p(4));
        c.fill(t, t.h, self.th.fg.a(0.18));
        c.fill(R { w: ((t.w as f32 * v) as i32).max(t.h), ..t }, t.h, self.th.accent);
        c.text(&self.text, &format!("{:.0}%", v * 100.0), R::new(w - pad - nw, 0, nw, h), Face::Semi, self.p(13), Al::Rt, self.th.fg);
        self.show_hud(c, 1100);
    }
    /// What a swipe along the bottom edge did. The title follows once the player has it.
    pub(super) fn draw_skip(&mut self) {
        let Some((next, ok, old)) = &self.skip else { return };
        let title = self.media.as_ref().map(|m| m.title.clone()).filter(|t| !t.is_empty() && t != old);
        let t = match (ok, next) {
            (false, true) => "No next track here".to_string(),
            (false, false) => "No previous track here".to_string(),
            (true, true) => title.unwrap_or("Next track".into()),
            (true, false) => title.unwrap_or("Previous track".into()),
        };
        let (glyph, h, pad, gw) = (if *next { "\u{E893}" } else { "\u{E892}" }, self.p(44), self.p(16), self.p(28));
        let tw = (self.text.width(&t, Face::Semi, self.p(13)) + self.p(2)).min(self.p(340));
        let w = pad * 2 + gw + tw;
        let mut c = self.hud(w, h, glyph);
        c.text(&self.text, &t, R::new(pad + gw, 0, tw, h), Face::Semi, self.p(13), Al::L, self.th.fg);
        self.show_hud(c, 2200);
    }
    fn hud(&mut self, w: i32, h: i32, glyph: &str) -> Canvas {
        let mut c = self.begin(HUD, w, h);
        let full = R::new(0, 0, w, h);
        c.fill(full, h / 2, self.th.bg.a(0.97));
        c.rim(full, h / 2, self.scale, Col::hex(0xFFFFFF));
        c.text(&self.text, glyph, R::new(self.p(16), 0, self.p(26), h), Face::Icon, self.p(16), Al::L, self.th.accent);
        c
    }
    fn show_hud(&mut self, c: Canvas, ms: u32) {
        let (w, h) = (c.dib.w, c.dib.h);
        let off = self.p(self.cfg.size) + 2 * self.p(self.cfg.margin);
        let y = if self.cfg.top { self.mon.y + off } else { self.mon.y + self.mon.h - off - h };
        self.place(HUD, R::new(self.mon.x + (self.mon.w - w) / 2, y, w, h), true);
        self.end(HUD, c);
        unsafe {
            SetTimer(Some(self.main()), T_HUD, ms, None);
        }
    }
    pub(super) fn hide_level(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.main()), T_HUD);
        }
        let r = self.s[HUD].pos;
        self.place(HUD, r, false);
        self.s[HUD].canvas = None;
        self.skip = None;
    }

    // ---------- window previews ----------

    pub(super) fn open_preview(&mut self, i: usize) {
        let Some(g) = self.groups.get(i) else { return };
        let mut wins = g.wins.clone();
        // A fixed order: the cards must not shuffle as clicks bring windows forward.
        wins.sort_by_key(|w| w.0 as isize);
        wins.truncate(((self.mon.w - self.p(40)) / self.p(216)).max(1) as usize);
        if wins.is_empty() {
            return self.close_preview();
        }
        if self.prev.as_ref() != Some(&g.key) || wins != self.pwins || !self.s[PREV].shown {
            self.prev = Some(g.key.clone());
            self.drop_previews();
            let h = self.s[PREV].hwnd;
            self.pthumbs = wins.iter().map(|w| unsafe { DwmRegisterThumbnail(h, *w).unwrap_or(0) }).collect();
            self.pwins = wins;
            self.pmiss = 0;
            unsafe {
                SetTimer(Some(self.main()), T_PREV, 100, None);
            }
        }
        self.draw_preview();
    }
    fn drop_previews(&mut self) {
        for t in self.pthumbs.drain(..) {
            unsafe {
                let _ = DwmUnregisterThumbnail(t);
            }
        }
    }
    pub(super) fn close_preview(&mut self) {
        if self.prev.take().is_some() {
            self.drop_previews();
            self.pwins.clear();
            let r = self.s[PREV].pos;
            self.place(PREV, r, false);
            self.s[PREV].canvas = None;
            self.s[PREV].hover = None;
            unsafe {
                let _ = KillTimer(Some(self.main()), T_PREV);
            }
        }
    }
    /// Close once the pointer has left both the icon and the preview; the gap between them is fine.
    pub(super) fn check_preview(&mut self) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        let g = self.p(self.cfg.margin + 4);
        let over = self.s[PREV].pos.inset(-g).has(p.x, p.y);
        let icon = matches!(self.s[DOCK].hover, Some(Hit::App(i)) if self.groups.get(i).is_some_and(|x| Some(&x.key) == self.prev.as_ref()));
        self.pmiss = if over || icon { 0 } else { self.pmiss + 1 };
        if self.pmiss >= 3 || !self.out(DOCK) {
            self.close_preview();
        }
    }
    pub(super) fn draw_preview(&mut self) {
        let Some(i) = self.groups.iter().position(|g| Some(&g.key) == self.prev.as_ref()) else { return self.close_preview() };
        let n = self.pwins.len() as i32;
        let (cw, head, th, pad) = (self.p(208), self.p(30), self.p(116), self.p(8));
        let top = self.p(28);
        let (w, h) = (pad * 2 + cw * n, pad + top + head + th + self.p(10));
        let mut c = self.begin(PREV, w, h);
        let (fg, dim) = (self.th.fg, self.th.fg.a(0.6));
        let name = &self.groups[i].name;
        let count = if n == 1 { "1 window".to_string() } else { format!("{n} windows. Click the icon to go through them") };
        let nw = self.text.width(name, Face::Semi, self.p(12)) + self.p(2);
        let line = R::new(pad + self.p(8), self.p(4), w - pad * 2 - self.p(16), top);
        c.text(&self.text, name, line, Face::Semi, self.p(12), Al::L, fg);
        c.text(&self.text, &count, R { x: line.x + nw + self.p(8), w: line.w - nw - self.p(8), ..line }, Face::Text, self.p(12), Al::L, dim);
        for k in 0..self.pwins.len() {
            let win = self.pwins[k];
            let r = R::new(pad + k as i32 * cw, pad + top - self.p(4), cw, head + th + self.p(6)).inset(self.p(2));
            let hot = matches!(self.s[PREV].hover, Some(Hit::Card(j) | Hit::CardX(j)) if j == k);
            if hot || win == self.fg {
                c.fill(r, self.p(8), fg.a(if hot { 0.14 } else { 0.08 }));
            }
            if win == self.fg {
                c.stroke(r, self.p(8), self.scale * 1.4, self.th.accent);
            }
            let x = R::new(r.x + r.w - self.p(28), r.y + self.p(3), self.p(24), self.p(24));
            let tw = r.w - self.p(20) - if hot { self.p(20) } else { 0 };
            c.text(&self.text, &shell::title(win), R::new(r.x + self.p(10), r.y, tw, head), Face::Text, self.p(12), Al::L, fg);
            self.s[PREV].hits.push((r, Hit::Card(k)));
            if hot {
                let on = self.s[PREV].hover == Some(Hit::CardX(k));
                if on {
                    c.fill(x, self.p(6), self.th.accent);
                }
                c.text(&self.text, "\u{E711}", x, Face::Icon, self.p(10), Al::C, if on { self.th.bg } else { fg });
                self.s[PREV].hits.push((x, Hit::CardX(k)));
            }
            let area = R::new(r.x + self.p(8), r.y + head, r.w - self.p(16), r.h - head - self.p(8));
            self.thumb(&mut c, area, win, self.pthumbs.get(k).copied().unwrap_or(0));
        }
        let cx = self.at(DOCK, Hit::App(i)).map_or(self.mon.x + self.mon.w / 2, |r| r.x + r.w / 2);
        let r = self.by_bar(cx, w, h);
        self.place(PREV, r, true);
        self.end(PREV, c);
    }
    /// The compositor paints the live picture; nothing is captured or copied. It keeps the last picture of a minimised
    /// window too. A few have none, only a title bar's worth of pixels: those show their icon.
    pub(super) fn thumb(&self, c: &mut Canvas, area: R, win: HWND, t: isize) {
        let src = unsafe { DwmQueryThumbnailSourceSize(t) }.unwrap_or_default();
        let live = t != 0 && src.cx > 0 && src.cy > if unsafe { IsIconic(win) }.as_bool() { self.p(48) } else { 0 };
        let (mut x, mut y, mut w, mut h) = (0, 0, 0, 0);
        if live {
            let k = (area.w as f32 / src.cx as f32).min(area.h as f32 / src.cy as f32);
            (w, h) = ((src.cx as f32 * k) as i32, (src.cy as f32 * k) as i32);
            (x, y) = (area.x + (area.w - w) / 2, area.y + (area.h - h) / 2);
        } else {
            c.fill(area, self.p(6), self.th.fg.a(0.06));
            let n = self.p(self.cfg.size - 22);
            let key = (self.owner.get(&(win.0 as isize)).map(|s| s.to_lowercase()).unwrap_or_default(), n);
            match self.icons.get(&key).and_then(|i| i.as_ref()) {
                Some(ic) => c.icon(ic, area.x + (area.w - n) / 2, area.y + (area.h - n) / 2, 0.8),
                None => c.text(&self.text, "\u{E737}", area, Face::Icon, self.p(26), Al::C, self.th.fg.a(0.4)),
            }
        }
        let p = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE,
            rcDestination: RECT { left: x, top: y, right: x + w, bottom: y + h },
            fVisible: live.into(),
            ..Default::default()
        };
        unsafe {
            let _ = DwmUpdateThumbnailProperties(t, &p);
        }
    }

    // ---------- the tray ----------

    /// Icons kept on the bar, and the rest.
    pub(super) fn tray_split(&self) -> (Vec<usize>, Vec<usize>) {
        let name = |t: &Item| t.exe.rsplit('\\').next().unwrap_or("").to_lowercase();
        (0..self.tray.len()).filter(|i| !self.tray[*i].hidden && !self.tray[*i].key.built_in() && self.tray[*i].icon.is_some()).partition(|i| self.inline.contains(&name(&self.tray[*i])))
    }
    pub(super) fn tray_event(&mut self, e: Event) {
        match e {
            Event::Icon { key, hwnd, uid, callback, icon, tip, hidden } => {
                let i = self.tray.iter().position(|t| t.key == key).unwrap_or_else(|| {
                    let exe = shell::exe_of(HWND(hwnd as *mut _)).unwrap_or_default();
                    self.tray.push(Item { key, hwnd, uid, callback: 0, version: 0, icon: None, tip: String::new(), hidden: false, exe });
                    self.tray.len() - 1
                });
                let t = &mut self.tray[i];
                (t.hwnd, t.uid) = (hwnd, uid);
                t.callback = callback.unwrap_or(t.callback);
                t.icon = icon.or(t.icon.take());
                t.tip = tip.unwrap_or(std::mem::take(&mut t.tip));
                t.hidden = hidden.unwrap_or(t.hidden);
            }
            Event::Version(key, v) => {
                if let Some(t) = self.tray.iter_mut().find(|t| t.key == key) {
                    t.version = v;
                }
                return;
            }
            Event::Remove(key) => self.tray.retain(|t| t.key != key),
            Event::Progress(h, v) => {
                self.progress.entry(h).or_insert((2, 0)).1 = v;
            }
            Event::State(h, 0) => {
                self.progress.remove(&h);
            }
            Event::State(h, s) => self.progress.entry(h).or_insert((s, 0)).0 = s,
            Event::Badge(h, Some(i)) => {
                self.badges.insert(h, i);
            }
            Event::Badge(h, None) => {
                self.badges.remove(&h);
            }
        }
        // Many icons change several times a second (meters, animations): one redraw covers a burst.
        unsafe {
            SetTimer(Some(self.main()), T_TRAY, 120, None);
        }
    }
    pub(super) fn tray_changed(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.main()), T_TRAY);
        }
        if self.any_out() {
            self.draw_status();
            self.draw_dock();
            self.draw_pill();
            self.arrange();
        }
        if self.s[TRAY].shown {
            self.draw_tray();
        }
    }
    pub(super) fn draw_tray(&mut self) {
        let rest = self.tray_split().1;
        let (cell, pad) = (self.p(42), self.p(10));
        let cols = (rest.len() as i32).clamp(5, 6);
        let rows = (rest.len() as i32 + cols - 1) / cols;
        let foot = self.p(26);
        let (w, h) = (pad * 2 + cell * cols, pad * 2 + cell * rows.max(1) + foot);
        let mut c = self.begin(TRAY, w, h);
        if rest.is_empty() {
            c.text(&self.text, "Nothing is running here", R::new(0, pad, w, cell), Face::Text, self.p(13), Al::C, self.th.fg.a(0.6));
        }
        for (k, i) in rest.into_iter().enumerate() {
            let r = R::new(pad + k as i32 % cols * cell, pad + k as i32 / cols * cell, cell, cell);
            if self.hot(TRAY, Hit::Tray(i)) {
                c.fill(r.inset(self.p(2)), self.p(8), self.th.fg.a(0.12));
            }
            if let Some(ic) = &self.tray[i].icon {
                c.icon(ic, r.x + (cell - ic.size) / 2, r.y + (cell - ic.size) / 2, 1.0);
            }
            self.s[TRAY].hits.push((r, Hit::Tray(i)));
        }
        c.text(&self.text, "Middle-click: keep on the bar", R::new(0, h - foot - self.p(4), w, foot), Face::Text, self.p(11), Al::C, self.th.fg.a(0.5));
        let cx = self.at(STATUS, Hit::Chevron).map_or(self.mon.x + self.mon.w / 2, |r| r.x + r.w / 2);
        let r = self.by_bar(cx, w, h);
        self.place(TRAY, r, true);
        self.end(TRAY, c);
    }
    pub(super) fn tray_press(&mut self, i: usize, p: Press) {
        let mut at = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut at);
        }
        let Some(t) = self.tray.get(i) else { return };
        if p == Press::Middle {
            let name = t.exe.rsplit('\\').next().unwrap_or("").to_lowercase();
            match self.inline.iter().position(|n| *n == name) {
                Some(k) => {
                    self.inline.remove(k);
                }
                None => self.inline.push(name),
            }
            let _ = std::fs::write(config::dir().join("glint.tray"), self.inline.join("\n"));
            return self.tray_changed();
        }
        let now = unsafe { GetTickCount64() };
        if p == Press::Left && self.tray_click.is_some_and(|(k, w)| k == t.key && now - w < crate::tray::double_time()) {
            t.double(at.x, at.y);
            self.tray_click = None;
        } else {
            t.tell(p, at.x, at.y);
            self.tray_click = (p == Press::Left).then_some((t.key, now));
        }
    }

    // ---------- calendar ----------

    pub(super) fn toggle_calendar(&mut self) {
        if self.s[CAL].shown {
            return self.close_popups();
        }
        self.close_popups();
        let t = sys::local_time();
        self.cal = (t.wYear as i32, t.wMonth as u32);
        self.draw_calendar();
        self.front(CAL);
    }
    pub(super) fn turn_month(&mut self, by: i32) {
        let n = self.cal.0 * 12 + self.cal.1 as i32 - 1 + by;
        self.cal = (n.div_euclid(12), n.rem_euclid(12) as u32 + 1);
        self.draw_calendar();
    }
    pub(super) fn draw_calendar(&mut self) {
        let (cell, pad) = (self.p(38), self.p(14));
        let (w, head, foot) = (pad * 2 + cell * 7, self.p(40), self.p(38));
        let h = pad * 2 + head + cell * 7 + foot;
        let mut c = self.begin(CAL, w, h);
        let (fg, dim) = (self.th.fg, self.th.fg.a(0.55));
        let (y, m) = self.cal;
        c.text(&self.text, &format!("{} {y}", MONTHS[m as usize - 1]), R::new(pad + self.p(8), pad, w, head), Face::Semi, self.p(15), Al::L, fg);
        for (k, (g, hit)) in [("\u{E70E}", Hit::CalPrev), ("\u{E70D}", Hit::CalNext)].into_iter().enumerate() {
            let r = R::new(w - pad - self.p(72) + k as i32 * self.p(36), pad + self.p(4), self.p(34), self.p(32));
            if self.hot(CAL, hit) {
                c.fill(r, self.p(8), fg.a(0.10));
            }
            c.text(&self.text, g, r, Face::Icon, self.p(12), Al::C, fg);
            self.s[CAL].hits.push((r, hit));
        }
        let first = first_day();
        let top = pad + head;
        for k in 0..7 {
            let d = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"][((first + k) % 7) as usize];
            c.text(&self.text, d, R::new(pad + k as i32 * cell, top, cell, cell), Face::Text, self.p(12), Al::C, dim);
        }
        let t = sys::local_time();
        let skip = (weekday(y, m, 1) + 7 - first) % 7;
        for d in 1..=days(y, m) {
            let k = (skip + d - 1) as i32;
            let r = R::new(pad + k % 7 * cell, top + cell + k / 7 * cell, cell, cell);
            let today = (t.wYear as i32, t.wMonth as u32, t.wDay as u32) == (y, m, d);
            if today {
                c.fill(r.inset(self.p(3)), cell, self.th.accent);
            }
            c.text(&self.text, &d.to_string(), r, if today { Face::Semi } else { Face::Text }, self.p(13), Al::C, if today { self.th.bg } else { fg });
        }
        let r = R::new(pad, h - pad - foot + self.p(4), w - pad * 2, foot - self.p(4));
        c.fill(r, self.p(8), fg.a(if self.hot(CAL, Hit::Notif) { 0.14 } else { 0.06 }));
        c.text(&self.text, "Notifications", r, Face::Text, self.p(13), Al::C, fg);
        self.s[CAL].hits.push((r, Hit::Notif));
        let cx = self.at(STATUS, Hit::Clock).map_or(self.mon.x + self.mon.w / 2, |r| r.x + r.w / 2);
        let r = self.by_bar(cx, w, h);
        self.place(CAL, r, true);
        self.end(CAL, c);
    }

    // ---------- control panel ----------

    pub(super) fn ask(&self, a: Ask) {
        if let Some(n) = &self.asker {
            let _ = n.send(a);
        }
    }
    pub(super) fn toggle_panel(&mut self, page: Page, from: usize) {
        if self.s[PANEL].shown {
            return self.close_popups();
        }
        self.close_popups();
        self.from = from;
        (self.vol, self.bri, self.mic) = (sys::volume(), sys::brightness(), sys::mic());
        self.outs = sys::outputs();
        self.ask(Ask::Status);
        self.turn_page(page);
        self.fetch_media();
        self.front(PANEL);
        self.show_bar(&[from]);
        self.draw_bar();
    }
    pub(super) fn turn_page(&mut self, page: Page) {
        self.page = page;
        match page {
            Page::Wifi => self.ask(Ask::Scan),
            Page::Sound => (self.outs, self.vols) = (sys::outputs(), sys::app_volumes()),
            Page::Main => {}
        }
        self.draw_panel();
    }
    pub(super) fn draw_panel(&mut self) {
        match self.page {
            Page::Main => self.draw_home(),
            Page::Wifi => self.draw_wifi(),
            Page::Sound => self.draw_sound(),
        }
    }
    fn finish_panel(&mut self, c: Canvas) {
        let cx = self.s[self.from].pos.x + self.s[self.from].pos.w / 2;
        let r = self.by_bar(cx, c.dib.w, c.dib.h);
        self.place(PANEL, r, true);
        self.end(PANEL, c);
    }
    /// Icon, track, knob, number. The icon is a button when `press` is given.
    fn draw_slider(&mut self, c: &mut Canvas, y: i32, glyph: &str, v: f32, hit: Hit, press: Option<Hit>) {
        let (pad, sh, iw) = (self.p(16), self.p(38), self.p(316));
        let (fg, ac) = (self.th.fg, self.th.accent);
        let gr = R::new(pad, y, self.p(28), sh);
        c.text(&self.text, glyph, gr, Face::Icon, self.p(17), Al::L, fg);
        if let Some(p) = press {
            self.s[PANEL].hits.push((gr, p));
        }
        let t = R::new(pad + self.p(34), y, iw - self.p(78), sh);
        let line = R::new(t.x, y + sh / 2 - self.p(2), t.w, self.p(4));
        c.fill(line, self.p(2), fg.a(0.18));
        let k = (t.w as f32 * v) as i32;
        c.fill(R { w: k.max(self.p(4)), ..line }, self.p(2), ac);
        let d = self.p(if self.hot(PANEL, hit) { 16 } else { 12 });
        c.fill(R::new(t.x + k - d / 2, y + (sh - d) / 2, d, d), d, fg);
        c.text(&self.text, &format!("{:.0}", v * 100.0), R::new(pad + iw - self.p(40), y, self.p(40), sh), Face::Text, self.p(13), Al::Rt, fg.a(0.6));
        self.s[PANEL].hits.push((t, hit));
    }
    fn volume_row(&mut self, c: &mut Canvas, y: i32) {
        let (v, mute) = self.vol.unwrap_or((0.0, true));
        let g = if mute { "\u{E74F}" } else { SPEAKER[((v * 3.99) as usize).min(3)] };
        self.draw_slider(c, y, g, if mute { 0.0 } else { v }, Hit::VolBar, Some(Hit::Volume));
    }
    fn draw_home(&mut self) {
        let (w, pad, gap) = (self.p(348), self.p(16), self.p(12));
        let iw = w - 2 * pad;
        let media = self.media.clone().filter(|m| !m.title.is_empty());
        let (mh, sh, th, nh, ch) = (self.p(60), self.p(38), self.p(84), self.p(40), self.p(54));
        let bars = 1 + self.bri.is_some() as i32;
        let g8 = self.p(8);
        let h = pad * 2 + media.as_ref().map_or(0, |_| mh + gap) + sh * bars + gap + ch * 2 + g8 + gap + th + gap + nh;
        let mut c = self.begin(PANEL, w, h);
        let (fg, dim, ac, rad) = (self.th.fg, self.th.fg.a(0.6), self.th.accent, self.p(8));
        let mut y = pad;
        if let Some(m) = media {
            let tw = iw - self.p(120);
            c.text(&self.text, &m.title, R::new(pad, y + self.p(8), tw, self.p(22)), Face::Semi, self.p(14), Al::L, fg);
            c.text(&self.text, &m.artist, R::new(pad, y + self.p(30), tw, self.p(20)), Face::Text, self.p(12), Al::L, dim);
            for (k, (g, hit)) in [("\u{E892}", Hit::Prev), (if m.playing { "\u{E769}" } else { "\u{E768}" }, Hit::Play), ("\u{E893}", Hit::Next)].into_iter().enumerate() {
                let r = R::new(pad + iw - self.p(114) + k as i32 * self.p(38), y + self.p(11), self.p(38), self.p(38));
                if self.hot(PANEL, hit) {
                    c.fill(r, rad, fg.a(0.10));
                }
                c.text(&self.text, g, r, Face::Icon, self.p(16), Al::C, if hit == Hit::Play { ac } else { fg });
                self.s[PANEL].hits.push((r, hit));
            }
            y += mh + gap;
        }
        self.volume_row(&mut c, y);
        y += sh;
        if let Some(b) = self.bri {
            self.draw_slider(&mut c, y, "\u{E706}", b, Hit::BriBar, None);
            y += sh;
        }
        y += gap;
        // Four switches. Those with an arrow open a page of choices.
        let cw = (iw - g8) / 2;
        let onoff = |v: Option<bool>, on: &str, off: &str| match v { Some(true) => on.to_string(), Some(false) => off.into(), None => "Not available".into() };
        let wifi = match &self.net.signal { Some((n, _)) if !n.is_empty() => n.clone(), Some(_) => "Connected".into(), None => onoff(self.net.wifi, "On", "Off") };
        let out = self.outs.iter().find(|o| o.current).map_or("No speakers".into(), |o| o.name.clone());
        let tiles = [
            (Tl::Wifi, "\u{E701}", "Wi-Fi", wifi, self.net.wifi == Some(true), Some(Page::Wifi)),
            (Tl::Bluetooth, "\u{E702}", "Bluetooth", onoff(self.net.bluetooth, "On", "Off"), self.net.bluetooth == Some(true), None),
            (Tl::Sound, "\u{E7F5}", "Speakers", out, false, Some(Page::Sound)),
            (Tl::Mic, if self.mic == Some(true) { "\u{F781}" } else { "\u{E720}" }, "Microphone", onoff(self.mic.map(|m| !m), "On", "Muted"), self.mic == Some(false), None),
        ];
        for (k, (tl, g, name, sub, on, page)) in tiles.into_iter().enumerate() {
            let r = R::new(pad + (k as i32 % 2) * (cw + g8), y + (k as i32 / 2) * (ch + g8), cw, ch);
            let hot = self.hot(PANEL, Hit::Tile(tl)) || page.is_some_and(|p| self.hot(PANEL, Hit::More(p)));
            c.fill(r, rad, if on { ac.a(if hot { 0.34 } else { 0.24 }) } else { fg.a(if hot { 0.12 } else { 0.06 }) });
            c.text(&self.text, g, R::new(r.x + self.p(12), r.y, self.p(24), ch), Face::Icon, self.p(17), Al::L, if on { ac } else { fg });
            let tx = r.x + self.p(42);
            let tw = r.x + r.w - tx - self.p(if page.is_some() { 28 } else { 10 });
            c.text(&self.text, name, R::new(tx, r.y + self.p(8), tw, self.p(20)), Face::Semi, self.p(13), Al::L, fg);
            c.text(&self.text, &sub, R::new(tx, r.y + self.p(27), tw, self.p(18)), Face::Text, self.p(11), Al::L, dim);
            self.s[PANEL].hits.push((r, Hit::Tile(tl)));
            if let Some(p) = page {
                let m = R::new(r.x + r.w - self.p(30), r.y, self.p(30), ch);
                c.text(&self.text, "\u{E76C}", m, Face::Icon, self.p(11), Al::C, dim);
                self.s[PANEL].hits.push((m, Hit::More(p)));
            }
        }
        y += ch * 2 + g8 + gap;
        let cw = (iw - gap) / 2;
        for (k, (name, val, hist)) in [
            ("Processor", format!("{:.0}%", self.stats.cpu * 100.0), &self.cpu),
            ("Memory", format!("{:.1} of {:.0} GB", self.stats.mem_used_gb, self.stats.mem_total_gb), &self.mem),
        ].into_iter().enumerate() {
            let r = R::new(pad + k as i32 * (cw + gap), y, cw, th);
            c.fill(r, rad, fg.a(0.06));
            let tr = R::new(r.x + self.p(10), r.y + self.p(8), cw - self.p(20), self.p(16));
            c.text(&self.text, name, tr, Face::Text, self.p(12), Al::L, dim);
            c.text(&self.text, &val, R { y: tr.y + self.p(16), h: self.p(20), ..tr }, Face::Semi, self.p(14), Al::L, fg);
            c.spark(R::new(tr.x, r.y + self.p(50), tr.w, th - self.p(58)), hist, self.scale * 1.5, if k == 0 { ac } else { fg.a(0.75) });
        }
        y += th + gap;
        let bw = (iw - g8 * 4) / 5;
        for (k, (g, hit)) in [
            ("\u{E713}", Hit::Settings),
            ("\u{E72E}", Hit::Power(Cmd::Lock)),
            ("\u{E708}", Hit::Power(Cmd::Sleep)),
            ("\u{E777}", Hit::Power(Cmd::Restart)),
            ("\u{E7E8}", Hit::Power(Cmd::Shutdown)),
        ].into_iter().enumerate() {
            let r = R::new(pad + k as i32 * (bw + g8), y, bw, nh);
            let armed = matches!(hit, Hit::Power(p) if self.armed == Some(p));
            c.fill(r, rad, if armed { ac } else { fg.a(if self.hot(PANEL, hit) { 0.14 } else { 0.06 }) });
            if armed {
                c.text(&self.text, "Sure?", r, Face::Semi, self.p(13), Al::C, self.th.bg);
            } else {
                c.text(&self.text, g, r, Face::Icon, self.p(16), Al::C, fg);
            }
            self.s[PANEL].hits.push((r, hit));
        }
        self.finish_panel(c);
    }
    fn page_head(&mut self, c: &mut Canvas, title: &str) {
        let r = R::new(self.p(12), self.p(12), self.p(32), self.p(32));
        if self.hot(PANEL, Hit::Back) {
            c.fill(r, self.p(8), self.th.fg.a(0.10));
        }
        c.text(&self.text, "\u{E72B}", r, Face::Icon, self.p(14), Al::C, self.th.fg);
        c.text(&self.text, title, R::new(self.p(54), self.p(12), self.p(260), self.p(32)), Face::Semi, self.p(15), Al::L, self.th.fg);
        self.s[PANEL].hits.push((r, Hit::Back));
    }
    /// A line in a list: icon, name, note on the right.
    fn page_row(&mut self, c: &mut Canvas, y: i32, glyph: &str, name: &str, note: &str, on: bool, hit: Hit) {
        let r = R::new(self.p(8), y, c.dib.w - self.p(16), self.p(42));
        if self.hot(PANEL, hit) || on {
            c.fill(r, self.p(8), if on { self.th.accent.a(0.22) } else { self.th.fg.a(0.08) });
        }
        c.text(&self.text, glyph, R::new(r.x + self.p(12), y, self.p(24), r.h), Face::Icon, self.p(16), Al::L, if on { self.th.accent } else { self.th.fg });
        let nw = if note.is_empty() { 0 } else { self.text.width(note, Face::Text, self.p(12)) + self.p(4) };
        c.text(&self.text, name, R::new(r.x + self.p(44), y, r.w - self.p(62) - nw, r.h), Face::Text, self.p(14), Al::L, self.th.fg);
        c.text(&self.text, note, R::new(r.x + r.w - nw - self.p(12), y, nw, r.h), Face::Text, self.p(12), Al::Rt, self.th.fg.a(0.6));
        self.s[PANEL].hits.push((r, hit));
    }
    fn draw_wifi(&mut self) {
        let list: Vec<_> = self.net.list.iter().take(8).cloned().collect();
        let (row, top) = (self.p(42), self.p(54));
        let h = top + row * (list.len().max(1) as i32 + 1) + self.p(16);
        let mut c = self.begin(PANEL, self.p(348), h);
        self.page_head(&mut c, "Wi-Fi");
        if list.is_empty() {
            let t = if self.net.wifi == Some(false) { "Wi-Fi is off" } else { "Windows lists networks only while Location is on" };
            c.text(&self.text, t, R::new(self.p(20), top, self.p(316), row), Face::Text, self.p(13), Al::L, self.th.fg.a(0.6));
        }
        for (k, n) in list.iter().enumerate() {
            let note = if n.connected { "Connected" } else if !n.profile.is_empty() { "Saved" } else if n.secure { "Needs a password" } else { "Open" };
            self.page_row(&mut c, top + row * k as i32, wifi_glyph(n.signal), &n.ssid, note, n.connected, Hit::Join(k));
        }
        let y = top + row * list.len().max(1) as i32 + self.p(4);
        self.page_row(&mut c, y, "\u{E713}", "Network settings", "", false, Hit::NetSettings);
        self.finish_panel(c);
    }
    fn draw_sound(&mut self) {
        let (outs, vols) = (self.outs.clone(), self.vols.clone());
        let (row, top, sh, gap) = (self.p(42), self.p(54), self.p(38), self.p(10));
        let label = self.p(24);
        let h = top + row * outs.len().max(1) as i32 + gap + sh + if vols.is_empty() { 0 } else { gap + (label + sh) * vols.len() as i32 } + self.p(14);
        let mut c = self.begin(PANEL, self.p(348), h);
        self.page_head(&mut c, "Sound");
        if outs.is_empty() {
            c.text(&self.text, "No speakers connected", R::new(self.p(20), top, self.p(316), row), Face::Text, self.p(13), Al::L, self.th.fg.a(0.6));
        }
        for (k, o) in outs.iter().enumerate() {
            self.page_row(&mut c, top + row * k as i32, "\u{E7F5}", &o.name, "", o.current, Hit::Out(k));
        }
        let mut y = top + row * outs.len().max(1) as i32 + gap;
        self.volume_row(&mut c, y);
        y += sh + gap;
        for (k, v) in vols.iter().enumerate() {
            c.text(&self.text, &v.name, R::new(self.p(16), y, self.p(316), label), Face::Text, self.p(12), Al::L, self.th.fg.a(0.75));
            self.draw_slider(&mut c, y + label, "\u{E8D6}", v.level, Hit::AppVol(k), None);
            y += label + sh;
        }
        self.finish_panel(c);
    }
    pub(super) fn press_tile(&mut self, t: Tl) {
        match t {
            Tl::Wifi => {
                if let Some(on) = self.net.wifi {
                    self.net.wifi = Some(!on); // answer the click at once; the worker corrects it if needed
                    self.ask(Ask::Wifi(!on));
                }
            }
            Tl::Bluetooth => {
                if let Some(on) = self.net.bluetooth {
                    self.net.bluetooth = Some(!on);
                    self.ask(Ask::Bluetooth(!on));
                }
            }
            Tl::Sound => return self.turn_page(Page::Sound),
            Tl::Mic => {
                sys::toggle_mic();
                self.mic = sys::mic();
            }
        }
        self.draw_panel();
    }

    // ---------- pins ----------

    pub(super) fn load_pins(&mut self) {
        let saved = std::fs::read_to_string(config::dir().join("glint.pins")).ok();
        let list: Vec<(String, String, String)> = match saved {
            Some(s) => s
                .lines()
                .filter_map(|l| {
                    let mut p = l.split('\t').map(str::to_string);
                    Some((p.next()?, p.next()?, p.next()?))
                })
                .collect(),
            // First start: take over the apps already pinned to the Windows taskbar.
            None => shell::pins()
                .into_iter()
                .map(|p| {
                    let key = if p.target.is_empty() { format!("lnk:{}", p.launch) } else { p.target.to_lowercase() };
                    (p.name, p.launch, key)
                })
                .collect(),
        };
        for (name, launch, key) in list {
            if !self.groups.iter().any(|g| g.key == key) {
                self.groups.push(Group { key, name, launch, pinned: true, wins: vec![], attention: false });
            }
        }
    }
    pub(super) fn save_pins(&self) {
        let s: Vec<String> = self.groups.iter().filter(|g| g.pinned).map(|g| format!("{}\t{}\t{}", g.name, g.launch, g.key)).collect();
        let _ = std::fs::write(config::dir().join("glint.pins"), s.join("\n"));
    }
    pub(super) fn toggle_pin(&mut self, key: &str) {
        if let Some(g) = self.groups.iter_mut().find(|g| g.key == key) {
            g.pinned = !g.pinned;
        }
        self.groups.retain(|g| g.pinned || !g.wins.is_empty());
        self.save_pins();
        self.draw_bar();
    }
    /// Dragging along the bar: the held app trades places with whatever it is over.
    pub(super) fn drag_app(&mut self, x: i32) {
        let Some((from, start, moved)) = self.grab else { return };
        if !moved && (x - start).abs() < self.p(8) {
            return;
        }
        self.grab = Some((from, start, true));
        self.close_preview();
        let over = self.s[DOCK].hits.iter().find_map(|h| match h.1 {
            Hit::App(k) if x >= h.0.x && x < h.0.x + h.0.w => Some(k),
            _ => None,
        });
        if let Some(to) = over.filter(|t| *t != from && (*t).max(from) < self.groups.len()) {
            let g = self.groups.remove(from);
            self.groups.insert(to, g);
            self.grab = Some((to, start, true));
            self.s[DOCK].hover = Some(Hit::App(to));
            self.draw_dock();
        }
    }
}

pub fn wifi_glyph(q: u32) -> &'static str {
    match q {
        0..=25 => "\u{E872}",
        26..=50 => "\u{E873}",
        51..=75 => "\u{E874}",
        _ => "\u{E701}",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates() {
        assert_eq!((days(2024, 2), days(2026, 2), days(1900, 2), days(2000, 2), days(2026, 12)), (29, 28, 28, 29, 31));
        assert_eq!((weekday(2026, 12, 29), weekday(2000, 1, 1), weekday(2024, 2, 29)), (2, 6, 4));
    }
}
