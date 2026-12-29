//! A tiny software canvas. No Direct2D/Direct3D: loading a GPU driver costs tens of MB,
//! and a dock redraws a few small rectangles at a time.
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use windows::core::HSTRING;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Col(pub u8, pub u8, pub u8, pub u8);

impl Col {
    pub const fn hex(v: u32) -> Col {
        Col((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)
    }
    /// Same colour, scaled opacity (0.0..=1.0).
    pub fn a(self, f: f32) -> Col {
        Col(self.0, self.1, self.2, (self.3 as f32 * f.clamp(0.0, 1.0)) as u8)
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct R {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}
impl R {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> R {
        R { x, y, w, h }
    }
    pub fn has(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn inset(&self, d: i32) -> R {
        R::new(self.x + d, self.y + d, self.w - 2 * d, self.h - 2 * d)
    }
}

/// Premultiplied BGRA pixels, square.
pub struct Icon {
    pub size: i32,
    pub px: Vec<u32>,
}

/// A 32-bit top-down DIB selected into its own memory DC.
pub struct Dib {
    pub w: i32,
    pub h: i32,
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
}
impl Dib {
    pub fn new(w: i32, h: i32) -> Dib {
        let (w, h) = (w.max(1), h.max(1));
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0).expect("CreateDIBSection");
            let old = SelectObject(dc, bmp.into());
            Dib { w, h, dc, bmp, old, bits: bits as *mut u32 }
        }
    }
    pub fn px(&mut self) -> &mut [u32] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize)
        }
    }
}
impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Al {
    L,
    C,
    Rt,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    Text,
    Semi,
    Icon,
}

/// GDI rasterises glyph coverage into a one-line scratch buffer, which is then tinted onto the canvas.
pub struct Text {
    dib: RefCell<Dib>,
    fonts: RefCell<HashMap<(Face, i32), HFONT>>,
}
impl Text {
    pub fn new() -> Text {
        let dib = Dib::new(64, 16);
        unsafe {
            SetBkMode(dib.dc, TRANSPARENT);
            SetTextColor(dib.dc, COLORREF(0x00FF_FFFF));
        }
        Text { dib: RefCell::new(dib), fonts: RefCell::new(HashMap::new()) }
    }
    fn font(&self, face: Face, px: i32) -> HFONT {
        *self.fonts.borrow_mut().entry((face, px)).or_insert_with(|| unsafe {
            let (name, weight) = match face {
                Face::Text => ("Segoe UI Variable Text", 400),
                Face::Semi => ("Segoe UI Variable Text Semibold", 600),
                Face::Icon => ("Segoe Fluent Icons", 400),
            };
            CreateFontW(-px, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY, 0, &HSTRING::from(name))
        })
    }
    /// Drop cached fonts (after a DPI change).
    pub fn reset(&self) {
        for (_, f) in self.fonts.borrow_mut().drain() {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
    pub fn width(&self, s: &str, face: Face, px: i32) -> i32 {
        let f = self.font(face, px);
        let w: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        let dc = self.dib.borrow().dc;
        unsafe {
            let old = SelectObject(dc, f.into());
            let _ = GetTextExtentPoint32W(dc, &w, &mut sz);
            SelectObject(dc, old);
        }
        sz.cx
    }
}

pub struct Canvas {
    pub dib: Dib,
}

/// Source-over for premultiplied destination; `cov` is 0..=255 extra coverage.
#[inline]
fn blend(dst: &mut u32, c: Col, cov: u32) {
    let a = c.3 as u32 * cov / 255;
    if a == 0 {
        return;
    }
    let ia = 255 - a;
    let d = *dst;
    let ch = |sh: u32, v: u32| -> u32 { (v * a + ((d >> sh) & 255) * ia + 127) / 255 };
    *dst = (ch(24, 255) << 24) | (ch(16, c.0 as u32) << 16) | (ch(8, c.1 as u32) << 8) | ch(0, c.2 as u32);
}

/// Signed distance from a pixel centre to a rounded rectangle's edge.
#[inline]
fn sdf(px: f32, py: f32, r: R, rad: f32) -> f32 {
    let (hw, hh) = (r.w as f32 / 2.0, r.h as f32 / 2.0);
    let qx = (px - (r.x as f32 + hw)).abs() - hw + rad;
    let qy = (py - (r.y as f32 + hh)).abs() - hh + rad;
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Canvas {
        Canvas { dib: Dib::new(w, h) }
    }
    /// Reset every pixel to one colour. A plain memory fill, unlike `fill`.
    pub fn clear(&mut self, c: Col) {
        let mut p = 0;
        blend(&mut p, c, 255);
        self.dib.px().fill(p);
    }
    fn shade(&mut self, area: R, c: Col, cov: impl Fn(f32, f32) -> f32) {
        let (w, h) = (self.dib.w, self.dib.h);
        let px = self.dib.px();
        for y in area.y.max(0)..(area.y + area.h).min(h) {
            for x in area.x.max(0)..(area.x + area.w).min(w) {
                let k = cov(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                if k > 0.0 {
                    blend(&mut px[(y * w + x) as usize], c, (k * 255.0) as u32);
                }
            }
        }
    }
    pub fn fill(&mut self, r: R, rad: i32, c: Col) {
        let rad = (rad as f32).min(r.w.min(r.h) as f32 / 2.0);
        self.shade(r, c, |x, y| 0.5 - sdf(x, y, r, rad));
    }
    pub fn stroke(&mut self, r: R, rad: i32, th: f32, c: Col) {
        let rad = (rad as f32).min(r.w.min(r.h) as f32 / 2.0);
        self.shade(r, c, |x, y| {
            let d = sdf(x, y, r, rad);
            (0.5 - d).min(d + th + 0.5)
        });
    }
    /// Glass edge: a hairline that catches light at the top and faintly at the bottom.
    pub fn rim(&mut self, r: R, rad: i32, th: f32, c: Col) {
        let rad = (rad as f32).min(r.w.min(r.h) as f32 / 2.0);
        self.shade(r, c, |x, y| {
            let d = sdf(x, y, r, rad);
            let t = (y - r.y as f32) / r.h as f32;
            let light = 0.12 + 0.38 * (1.0 - t * 2.2).max(0.0) + 0.12 * (t * 3.0 - 2.0).max(0.0);
            (0.5 - d).min(d + th + 0.5).clamp(0.0, 1.0) * light
        });
    }
    /// Sparkline of 0..=1 samples, newest last, with a soft fill under it.
    pub fn spark(&mut self, r: R, v: &[f32], th: f32, c: Col) {
        if v.len() < 2 {
            return;
        }
        let at = |x: f32| -> (f32, f32) {
            let t = ((x - r.x as f32) / r.w as f32 * (v.len() - 1) as f32).clamp(0.0, (v.len() - 1) as f32);
            let i = (t as usize).min(v.len() - 2);
            let f = t - i as f32;
            let y = |s: f32| r.y as f32 + th + (1.0 - s.clamp(0.0, 1.0)) * (r.h as f32 - 2.0 * th);
            let slope = (y(v[i + 1]) - y(v[i])) / (r.w as f32 / (v.len() - 1) as f32);
            (y(v[i]) + (y(v[i + 1]) - y(v[i])) * f, slope)
        };
        self.shade(r, c.a(0.16), |x, y| y - at(x).0);
        self.shade(r, c, |x, y| {
            let (cy, m) = at(x);
            th / 2.0 + 0.5 - (y - cy).abs() / (1.0 + m * m).sqrt()
        });
    }
    pub fn icon(&mut self, ic: &Icon, x0: i32, y0: i32, op: f32) {
        let (w, h) = (self.dib.w, self.dib.h);
        let k = (op * 255.0) as u32;
        let px = self.dib.px();
        for y in 0..ic.size {
            for x in 0..ic.size {
                let (dx, dy) = (x + x0, y + y0);
                if dx < 0 || dy < 0 || dx >= w || dy >= h {
                    continue;
                }
                let s = ic.px[(y * ic.size + x) as usize];
                let sa = (s >> 24) * k / 255;
                if sa == 0 {
                    continue;
                }
                let d = &mut px[(dy * w + dx) as usize];
                let ch = |sh: u32| (((s >> sh) & 255) * k / 255 + ((*d >> sh) & 255) * (255 - sa) / 255).min(255);
                *d = (ch(24) << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0);
            }
        }
    }
    /// One line of text, vertically centred in `r`, ellipsised to fit.
    pub fn text(&mut self, t: &Text, s: &str, r: R, face: Face, px: i32, al: Al, c: Col) {
        if r.w <= 0 || r.h <= 0 || s.is_empty() {
            return;
        }
        let f = t.font(face, px);
        let mut td = t.dib.borrow_mut();
        if td.w < r.w || td.h < r.h {
            *td = Dib::new(td.w.max(r.w), td.h.max(r.h));
            unsafe {
                SetBkMode(td.dc, TRANSPARENT);
                SetTextColor(td.dc, COLORREF(0x00FF_FFFF));
            }
        }
        let tw = td.w;
        for row in td.px().chunks_mut(tw as usize).take(r.h as usize) {
            row[..r.w as usize].fill(0);
        }
        let mut u: Vec<u16> = s.encode_utf16().collect();
        let mut rc = RECT { left: 0, top: 0, right: r.w, bottom: r.h };
        let mut fl = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
        if face != Face::Icon {
            fl |= DT_END_ELLIPSIS;
        }
        fl |= match al {
            Al::L => DT_LEFT,
            Al::C => DT_CENTER,
            Al::Rt => DT_RIGHT,
        };
        unsafe {
            let old = SelectObject(td.dc, f.into());
            DrawTextW(td.dc, &mut u, &mut rc, fl);
            SelectObject(td.dc, old);
        }
        let (w, h) = (self.dib.w, self.dib.h);
        let src = td.px();
        let dst = self.dib.px();
        for y in 0..r.h {
            for x in 0..r.w {
                let cov = (src[(y * tw + x) as usize] >> 8) & 255;
                let (dx, dy) = (x + r.x, y + r.y);
                if cov > 0 && dx >= 0 && dy >= 0 && dx < w && dy < h {
                    blend(&mut dst[(dy * w + dx) as usize], c, cov);
                }
            }
        }
    }
}

/// Convert any HBITMAP to a premultiplied square icon of exactly `size` pixels.
pub fn icon_from_bitmap(bmp: HBITMAP, size: i32) -> Option<Icon> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 {
            return None;
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u32; (w * h) as usize];
        let dc = CreateCompatibleDC(None);
        let n = GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        if n == 0 {
            return None;
        }
        Some(fit(px, w, h, size))
    }
}

/// Area-average resample onto a centred square; also repairs icons that carry no alpha.
pub fn fit(mut px: Vec<u32>, w: i32, h: i32, size: i32) -> Icon {
    if px.iter().all(|p| p >> 24 == 0) {
        px.iter_mut().for_each(|p| *p |= 0xFF00_0000);
    }
    // The shell hands out straight alpha for some icons and premultiplied for others. A colour channel
    // brighter than its alpha can only be straight.
    if px.iter().any(|p| (0..3).any(|c| (p >> (c * 8)) & 255 > (p >> 24) + 1)) {
        for p in &mut px {
            let a = *p >> 24;
            let m = |sh: u32| (((*p >> sh) & 255) * a / 255) << sh;
            *p = (a << 24) | m(16) | m(8) | m(0);
        }
    }
    if w == size && h == size {
        return Icon { size, px };
    }
    let k = w.max(h) as f32 / size as f32;
    let (ox, oy) = ((w.max(h) - w) as f32 / 2.0, (w.max(h) - h) as f32 / 2.0);
    let mut out = vec![0u32; (size * size) as usize];
    let n = (k.ceil() as i32).max(1);
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0u32; 4];
            for j in 0..n {
                for i in 0..n {
                    let sx = ((x as f32 + (i as f32 + 0.5) / n as f32) * k - ox).floor() as i32;
                    let sy = ((y as f32 + (j as f32 + 0.5) / n as f32) * k - oy).floor() as i32;
                    if sx >= 0 && sy >= 0 && sx < w && sy < h {
                        let p = px[(sy * w + sx) as usize];
                        for (c, a) in acc.iter_mut().enumerate() {
                            *a += (p >> (c * 8)) & 255;
                        }
                    }
                }
            }
            let d = (n * n) as u32;
            out[(y * size + x) as usize] =
                (acc[0] / d) | ((acc[1] / d) << 8) | ((acc[2] / d) << 16) | ((acc[3] / d) << 24);
        }
    }
    Icon { size, px: out }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rounded_fill_leaves_corner_clear_and_centre_solid() {
        let mut c = Canvas::new(40, 40);
        c.clear(Col(0, 0, 0, 0));
        c.fill(R::new(0, 0, 40, 40), 16, Col::hex(0x336699));
        let px = c.dib.px();
        assert_eq!(px[0], 0);
        assert_eq!(px[20 * 40 + 20], 0xFF336699);
    }
    #[test]
    fn blending_never_exceeds_alpha() {
        let mut d = 0u32;
        for _ in 0..20 {
            blend(&mut d, Col(255, 255, 255, 40), 200);
            assert!((d & 255) <= (d >> 24));
        }
    }
    #[test]
    fn straight_alpha_icons_are_premultiplied() {
        let i = fit(vec![0x80FF_FFFF, 0xFF10_2030, 0x00FF_FFFF, 0x8000_0000], 2, 2, 2);
        assert_eq!(i.px, vec![0x8080_8080, 0xFF10_2030, 0, 0x8000_0000]);
    }
    #[test]
    fn resample_keeps_solid_colour() {
        let i = fit(vec![0xFF10_2030; 64 * 64], 64, 64, 20);
        assert!(i.px.iter().all(|p| *p == 0xFF10_2030));
    }
}
