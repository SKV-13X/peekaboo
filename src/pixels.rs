//! Pictures as plain pixels (BGRA, premultiplied), and turning files, icons and
//! clipboard data into them. Safe to use from any thread.

use windows::core::{Interface, Result, HSTRING};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, SIZE};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHCreateMemStream, SIIGBF, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    SIIGBF_RESIZETOFIT,
};

use crate::gfx::Color;

#[derive(Clone)]
pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

fn wic() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

fn read(dec: IWICBitmapDecoder, f: &IWICImagingFactory, max: u32) -> Result<Pixels> {
    unsafe {
        let frame = dec.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        let mut src: IWICBitmapSource = frame.cast()?;
        if max > 0 && w.max(h) > max {
            let k = max as f32 / w.max(h) as f32;
            let (nw, nh) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
            let s = f.CreateBitmapScaler()?;
            s.Initialize(&src, nw, nh, WICBitmapInterpolationModeFant)?;
            (w, h) = (nw, nh);
            src = s.cast()?;
        }
        let conv = f.CreateFormatConverter()?;
        conv.Initialize(
            &src,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px)?;
        Ok(Pixels { w, h, px })
    }
}

impl Pixels {
    /// Reads a picture file's bytes, shrunk so neither side is over `max`.
    pub fn decode(bytes: &[u8], max: u32) -> Option<Pixels> {
        unsafe {
            let f = wic().ok()?;
            let stream = SHCreateMemStream(Some(bytes))?;
            let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
            read(dec, &f, max).ok()
        }
    }

    pub fn open(path: &str, max: u32) -> Option<Pixels> {
        unsafe {
            let f = wic().ok()?;
            let dec = f
                .CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
                .ok()?;
            read(dec, &f, max).ok()
        }
    }

    pub fn save_png(&self, path: &std::path::Path) -> Result<()> {
        unsafe {
            let f = wic()?;
            let stream = f.CreateStream()?;
            stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)?;
            let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.unwrap();
            frame.Initialize(None)?;
            frame.SetSize(self.w, self.h)?;
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut fmt)?;
            let straight = self.straight();
            frame.WritePixels(self.h, self.w * 4, &straight)?;
            frame.Commit()?;
            enc.Commit()
        }
    }

    /// Without premultiplied alpha, as files and the clipboard want it.
    fn straight(&self) -> Vec<u8> {
        let mut out = self.px.clone();
        for p in out.chunks_exact_mut(4) {
            let a = p[3] as u32;
            if a > 0 && a < 255 {
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        out
    }

    /// Takes ownership of a GDI bitmap and frees it.
    pub fn from_hbitmap(hb: HBITMAP, premultiplied: bool) -> Option<Pixels> {
        unsafe {
            let mut b = BITMAP::default();
            GetObjectW(hb.into(), size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as *mut _));
            let (w, h) = (b.bmWidth, b.bmHeight.abs());
            if w <= 0 || h <= 0 {
                let _ = DeleteObject(hb.into());
                return None;
            }
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; (w * h * 4) as usize];
            let dc = GetDC(None);
            let n = GetDIBits(dc, hb, 0, h as u32, Some(px.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            let _ = DeleteObject(hb.into());
            if n == 0 {
                return None;
            }
            let mut p = Pixels { w: w as u32, h: h as u32, px };
            if p.px.chunks_exact(4).all(|c| c[3] == 0) {
                p.px.chunks_exact_mut(4).for_each(|c| c[3] = 255);
            } else if !premultiplied || p.px.chunks_exact(4).any(|c| c[..3].iter().any(|v| *v > c[3])) {
                // A colour brighter than its alpha gives it away: Windows hands out both kinds.
                p.premultiply();
            }
            Some(p)
        }
    }

    pub fn premultiply(&mut self) {
        for p in self.px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }

    /// The icon (or, with `thumb`, a preview) that Explorer shows for a path or `shell:` name.
    pub fn shell(path: &str, size: i32, thumb: bool) -> Option<Pixels> {
        unsafe {
            let f: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
            let flags: SIIGBF = if thumb { SIIGBF_RESIZETOFIT } else { SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK };
            let hb = f.GetImage(SIZE { cx: size, cy: size }, flags).ok()?;
            Pixels::from_hbitmap(hb, true).map(|p| p.trimmed())
        }
    }

    /// Store-app icons come with wide empty margins. Cuts them off.
    fn trimmed(self) -> Pixels {
        let (w, h) = (self.w as usize, self.h as usize);
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        for y in 0..h {
            for x in 0..w {
                if self.px[(y * w + x) * 4 + 3] > 12 {
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
                }
            }
        }
        if x1 <= x0 || y1 <= y0 {
            return self;
        }
        let side = (x1 - x0).max(y1 - y0);
        if side * 10 > w.max(h) * 8 {
            return self;
        }
        let (cx, cy) = ((x0 + x1) / 2, (y0 + y1) / 2);
        let sx = cx.saturating_sub(side / 2).min(w - side.min(w));
        let sy = cy.saturating_sub(side / 2).min(h - side.min(h));
        let mut px = Vec::with_capacity(side * side * 4);
        for y in sy..sy + side {
            px.extend_from_slice(&self.px[(y * w + sx) * 4..(y * w + sx + side) * 4]);
        }
        Pixels { w: side as u32, h: side as u32, px }
    }

    /// The average colour, lifted so it stays readable on black.
    pub fn accent(&self) -> Color {
        let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
        for p in self.px.chunks_exact(4).step_by(3) {
            if p[3] > 128 {
                (b, g, r, n) = (b + p[0] as u64, g + p[1] as u64, r + p[2] as u64, n + 1);
            }
        }
        if n == 0 {
            return Color::grey(0.92);
        }
        let k = |v: u64| v as f32 / n as f32 / 255.0;
        let (h, s, v) = hsv(k(r), k(g), k(b));
        if s < 0.12 {
            return Color::grey(0.92);
        }
        let (r, g, b) = rgb(h, (s * 1.15).clamp(0.42, 0.75), v.max(0.82));
        Color(r, g, b, 1.0)
    }

    /// A small, heavily blurred copy with soft edges, for the glow behind album art.
    pub fn blurred(&self) -> Pixels {
        const N: usize = 48;
        const PAD: usize = 14;
        const S: usize = N + PAD * 2;
        let mut f = vec![0f32; S * S * 4];
        for y in 0..N {
            for x in 0..N {
                let sx = x * self.w as usize / N;
                let sy = y * self.h as usize / N;
                let i = (sy * self.w as usize + sx) * 4;
                for c in 0..4 {
                    f[((y + PAD) * S + x + PAD) * 4 + c] = self.px[i + c] as f32;
                }
            }
        }
        for _ in 0..3 {
            f = box_blur(&f, S, S, 4, 5);
        }
        Pixels { w: S as u32, h: S as u32, px: f.iter().map(|v| v.round().clamp(0.0, 255.0) as u8).collect() }
    }

    /// A blurred white rounded square, for shadows: corners of `corner + 2 * blur` and a one-pixel middle.
    pub fn soft_box(corner: u32, blur: u32) -> Pixels {
        let m = (corner + blur * 2) as usize;
        let s = m * 2 + 1;
        let (b, r) = (blur as f32, corner as f32);
        let half = s as f32 / 2.0 - b;
        let mut f = vec![0f32; s * s];
        for y in 0..s {
            for x in 0..s {
                let qx = (x as f32 + 0.5 - s as f32 / 2.0).abs() - half + r;
                let qy = (y as f32 + 0.5 - s as f32 / 2.0).abs() - half + r;
                let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
                f[y * s + x] = (0.5 - d).clamp(0.0, 1.0);
            }
        }
        let k = (blur as usize / 3).max(1);
        for _ in 0..3 {
            f = box_blur(&f, s, s, 1, k);
        }
        let mut px = Vec::with_capacity(s * s * 4);
        for v in f {
            let a = (v * 255.0).round() as u8;
            px.extend_from_slice(&[a, a, a, a]);
        }
        Pixels { w: s as u32, h: s as u32, px }
    }

    /// Raw 32-bit bottom-up DIB (with header), for putting on the clipboard.
    pub fn to_dib(&self) -> Vec<u8> {
        let head = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: self.w as i32,
            biHeight: self.h as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: self.w * self.h * 4,
            ..Default::default()
        };
        let mut out =
            unsafe { std::slice::from_raw_parts(&head as *const _ as *const u8, size_of::<BITMAPINFOHEADER>()) }.to_vec();
        let px = self.straight();
        let row = self.w as usize * 4;
        for y in (0..self.h as usize).rev() {
            out.extend_from_slice(&px[y * row..(y + 1) * row]);
        }
        out
    }
}

fn box_blur(src: &[f32], w: usize, h: usize, ch: usize, r: usize) -> Vec<f32> {
    let norm = 1.0 / (r * 2 + 1) as f32;
    let mut tmp = vec![0f32; src.len()];
    let mut out = vec![0f32; src.len()];
    let pass = |a: &[f32], b: &mut [f32], n: usize, lines: usize, step: usize, line: usize| {
        for l in 0..lines {
            for c in 0..ch {
                let at = |i: isize| if i < 0 || i >= n as isize { 0.0 } else { a[l * line + i as usize * step + c] };
                let mut sum: f32 = (-(r as isize)..=r as isize).map(at).sum();
                for i in 0..n as isize {
                    b[l * line + i as usize * step + c] = sum * norm;
                    sum += at(i + r as isize + 1) - at(i - r as isize);
                }
            }
        }
    };
    pass(src, &mut tmp, w, h, ch, w * ch);
    pass(&tmp, &mut out, h, w, w * ch, ch);
    out
}

pub fn hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let h = if d <= 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h / 6.0, if max > 0.0 { d / max } else { 0.0 }, max)
}

pub fn rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let f = |n: f32| {
        let k = (n + h * 6.0).rem_euclid(6.0);
        v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
    };
    (f(5.0), f(3.0), f(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_round_trip() {
        for (r, g, b) in [(1.0, 0.0, 0.0), (0.2, 0.7, 0.4), (0.9, 0.8, 0.1), (0.3, 0.3, 0.9)] {
            let (h, s, v) = hsv(r, g, b);
            let (x, y, z) = rgb(h, s, v);
            assert!((x - r).abs() < 0.01 && (y - g).abs() < 0.01 && (z - b).abs() < 0.01, "{r} {g} {b} -> {x} {y} {z}");
        }
    }

    #[test]
    fn shadow_is_solid_inside_and_clear_outside() {
        let p = Pixels::soft_box(10, 12);
        let mid = ((p.h / 2 * p.w + p.w / 2) * 4 + 3) as usize;
        assert!(p.px[mid] > 240);
        assert_eq!(p.px[3], 0);
    }
}
