//! Drawing. One software Direct2D target draws every window into plain bitmaps,
//! so the app never loads a graphics driver. All sizes are in points (1/96 inch).

use std::collections::HashMap;

use windows::core::{w, Interface, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindowIndirect, ULW_ALPHA, UPDATELAYEREDWINDOWINFO};
use windows_numerics::{Matrix3x2, Vector2};

use crate::pixels::Pixels;

// ---- colour ---------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Color(pub f32, pub f32, pub f32, pub f32);

impl Color {
    pub const WHITE: Color = Color(1.0, 1.0, 1.0, 1.0);
    pub const BLACK: Color = Color(0.0, 0.0, 0.0, 1.0);
    pub const CLEAR: Color = Color(0.0, 0.0, 0.0, 0.0);
    pub const fn white(a: f32) -> Color {
        Color(1.0, 1.0, 1.0, a)
    }
    pub const fn grey(v: f32) -> Color {
        Color(v, v, v, 1.0)
    }
    pub fn alpha(self, a: f32) -> Color {
        Color(self.0, self.1, self.2, self.3 * a)
    }
    pub fn mix(self, o: Color, t: f32) -> Color {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Color(m(self.0, o.0), m(self.1, o.1), m(self.2, o.2), m(self.3, o.3))
    }
}

/// The palette.
pub mod ink {
    use super::Color;
    pub const PRIMARY: Color = Color::WHITE;
    pub const SECONDARY: Color = Color::white(0.68);
    pub const TERTIARY: Color = Color::white(0.5);
    pub const QUATERNARY: Color = Color::white(0.3);
    pub const FILL: Color = Color::white(0.08);
    pub const FILL_HOVER: Color = Color::white(0.13);
    pub const FILL_PRESSED: Color = Color::white(0.2);
    pub const HAIRLINE: Color = Color::white(0.08);
    pub const WELL: Color = Color::white(0.07);
    pub const SELECTED: Color = Color::white(0.17);
    pub const FOCUS: Color = Color(0.36, 0.86, 0.62, 1.0);
    pub const ALARM: Color = Color(1.0, 0.62, 0.24, 1.0);
    pub const DROP: Color = Color(0.36, 0.72, 1.0, 1.0);
    pub const RED: Color = Color(1.0, 0.33, 0.3, 1.0);
}

// ---- geometry -------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    pub fn inset(&self, dx: f32, dy: f32) -> Rect {
        rect(self.x + dx, self.y + dy, (self.w - dx * 2.0).max(0.0), (self.h - dy * 2.0).max(0.0))
    }
    pub fn offset(&self, dx: f32, dy: f32) -> Rect {
        rect(self.x + dx, self.y + dy, self.w, self.h)
    }
    pub fn contains(&self, p: (f32, f32)) -> bool {
        p.0 >= self.x && p.0 < self.right() && p.1 >= self.y && p.1 < self.bottom()
    }
    pub fn intersect(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        rect(x, y, (self.right().min(o.right()) - x).max(0.0), (self.bottom().min(o.bottom()) - y).max(0.0))
    }
    /// A `w` by `h` box in the middle of this one.
    pub fn centered(&self, w: f32, h: f32) -> Rect {
        rect(self.cx() - w / 2.0, self.cy() - h / 2.0, w, h)
    }
    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
}

// ---- text styles ----------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    Text,
    Mono,
    Icon,
}

#[derive(Clone, Copy)]
pub struct Font {
    pub size: f32,
    pub weight: u16,
    pub face: Face,
}

pub const fn font(size: f32, weight: u16) -> Font {
    Font { size, weight, face: Face::Text }
}
pub const fn mono(size: f32) -> Font {
    Font { size, weight: 400, face: Face::Mono }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

// ---- bitmap the windows are drawn into -------------------------------------

pub struct Canvas {
    pub hdc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pub w: i32,
    pub h: i32,
    pub scale: f32,
}

impl Canvas {
    pub fn new(w: i32, h: i32, scale: f32) -> Result<Canvas> {
        unsafe {
            let (w, h) = (w.max(1), h.max(1));
            let hdc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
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
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old = SelectObject(hdc, bmp.into());
            Ok(Canvas { hdc, bmp, old, bits: bits as *mut u32, w, h, scale })
        }
    }

    pub fn size_pt(&self) -> (f32, f32) {
        (self.w as f32 / self.scale, self.h as f32 / self.scale)
    }

    /// Hands the picture to a layered window. `dirty` limits the update to a part of it.
    pub fn present(&self, hwnd: HWND, pos: Option<POINT>, alpha: u8, dirty: Option<RECT>) {
        unsafe {
            let size = SIZE { cx: self.w, cy: self.h };
            let src = POINT::default();
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let info = UPDATELAYEREDWINDOWINFO {
                cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                hdcDst: HDC::default(),
                pptDst: pos.as_ref().map_or(std::ptr::null(), |p| p),
                psize: &size,
                hdcSrc: self.hdc,
                pptSrc: &src,
                crKey: COLORREF(0),
                pblend: &blend,
                dwFlags: ULW_ALPHA,
                prcDirty: dirty.as_ref().map_or(std::ptr::null(), |r| r),
            };
            let _ = UpdateLayeredWindowIndirect(hwnd, &info);
        }
    }

    /// Copies the picture into a normal window that is being painted.
    pub fn blit(&self, to: HDC) {
        unsafe {
            let _ = BitBlt(to, 0, 0, self.w, self.h, Some(self.hdc), 0, 0, SRCCOPY);
        }
    }

    pub fn pixels(&self) -> Pixels {
        let len = (self.w * self.h) as usize;
        let px = unsafe { std::slice::from_raw_parts(self.bits as *const u8, len * 4) }.to_vec();
        Pixels { w: self.w as u32, h: self.h as u32, px }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.hdc);
        }
    }
}

// ---- pictures ---------------------------------------------------------------

#[derive(Clone)]
pub struct Bmp {
    raw: ID2D1Bitmap,
    pub w: f32,
    pub h: f32,
}

// ---- renderer ---------------------------------------------------------------

pub struct Gfx {
    factory: ID2D1Factory,
    rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    dw: IDWriteFactory,
    ellipsis: HashMap<(u32, u16, Face), (IDWriteTextFormat, IDWriteInlineObject)>,
    round: ID2D1StrokeStyle,
    dashed: ID2D1StrokeStyle,
    shadows: HashMap<(u32, u32), Bmp>,
    text_face: HSTRING,
    icon_face: HSTRING,
    base: Matrix3x2,
    tf: Vec<Matrix3x2>,
    alpha: Vec<f32>,
}

fn installed(dw: &IDWriteFactory, name: PCWSTR) -> bool {
    unsafe {
        let mut all = None;
        if dw.GetSystemFontCollection(&mut all, false).is_err() {
            return false;
        }
        let (mut i, mut found) = (0u32, Default::default());
        all.is_some_and(|c| c.FindFamilyName(name, &mut i, &mut found).is_ok() && found.as_bool())
    }
}

impl Gfx {
    pub fn new() -> Result<Gfx> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = factory.CreateDCRenderTarget(&props)?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let stroke = |dash: D2D1_DASH_STYLE, dashes: Option<&[f32]>| {
                factory.CreateStrokeStyle(
                    &D2D1_STROKE_STYLE_PROPERTIES {
                        startCap: D2D1_CAP_STYLE_ROUND,
                        endCap: D2D1_CAP_STYLE_ROUND,
                        dashCap: D2D1_CAP_STYLE_FLAT,
                        lineJoin: D2D1_LINE_JOIN_ROUND,
                        miterLimit: 10.0,
                        dashStyle: dash,
                        dashOffset: 0.0,
                    },
                    dashes,
                )
            };
            let round = stroke(D2D1_DASH_STYLE_SOLID, None)?;
            let dashed = stroke(D2D1_DASH_STYLE_CUSTOM, Some(&[5.0, 4.0]))?;
            let text_face = if installed(&dw, w!("Segoe UI Variable Text")) {
                HSTRING::from("Segoe UI Variable Text")
            } else {
                HSTRING::from("Segoe UI")
            };
            let icon_face = if installed(&dw, w!("Segoe Fluent Icons")) {
                HSTRING::from("Segoe Fluent Icons")
            } else {
                HSTRING::from("Segoe MDL2 Assets")
            };
            Ok(Gfx {
                factory,
                rt,
                brush,
                dw,
                ellipsis: HashMap::new(),
                round,
                dashed,
                shadows: HashMap::new(),
                text_face,
                icon_face,
                base: Matrix3x2::identity(),
                tf: Vec::new(),
                alpha: vec![1.0],
            })
        }
    }

    /// Starts drawing on a canvas. With `part`, only that area (in pixels) is touched.
    pub fn begin(&mut self, c: &Canvas, part: Option<RECT>, clear: Color) {
        unsafe {
            let r = part.unwrap_or(RECT { left: 0, top: 0, right: c.w, bottom: c.h });
            let _ = self.rt.BindDC(c.hdc, &r);
            self.rt.SetDpi(96.0 * c.scale, 96.0 * c.scale);
            self.rt.BeginDraw();
            self.base = Matrix3x2::translation(-r.left as f32 / c.scale, -r.top as f32 / c.scale);
            self.tf.clear();
            self.alpha.clear();
            self.alpha.push(1.0);
            self.apply();
            self.rt.Clear(Some(&d2d_color(clear, 1.0)));
        }
    }

    pub fn end(&mut self) {
        unsafe {
            let _ = self.rt.EndDraw(None, None);
            let _ = GdiFlush();
        }
    }

    fn apply(&self) {
        let m = self.tf.iter().rev().fold(Matrix3x2::identity(), |acc, t| acc * *t) * self.base;
        unsafe { self.rt.SetTransform(&m) };
    }

    // -- state --

    pub fn push_offset(&mut self, x: f32, y: f32) {
        self.tf.push(Matrix3x2::translation(x, y));
        self.apply();
    }
    pub fn push_scale(&mut self, s: f32, cx: f32, cy: f32) {
        self.push_scale_xy(s, s, cx, cy);
    }
    pub fn push_scale_xy(&mut self, sx: f32, sy: f32, cx: f32, cy: f32) {
        self.tf.push(Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: cx - cx * sx, M32: cy - cy * sy });
        self.apply();
    }
    pub fn pop(&mut self) {
        self.tf.pop();
        self.apply();
    }
    pub fn push_alpha(&mut self, a: f32) {
        let top = *self.alpha.last().unwrap_or(&1.0);
        self.alpha.push(top * a.clamp(0.0, 1.0));
    }
    pub fn pop_alpha(&mut self) {
        if self.alpha.len() > 1 {
            self.alpha.pop();
        }
    }
    fn a(&self) -> f32 {
        *self.alpha.last().unwrap_or(&1.0)
    }
    pub fn push_clip(&mut self, r: Rect) {
        unsafe { self.rt.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) }
    }
    pub fn pop_clip(&mut self) {
        unsafe { self.rt.PopAxisAlignedClip() }
    }

    fn ink(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&d2d_color(c, self.a())) };
        &self.brush
    }

    // -- shapes --

    pub fn fill(&mut self, r: Rect, c: Color) {
        unsafe { self.rt.FillRectangle(&r.d2d(), self.ink(c)) }
    }
    pub fn fill_round(&mut self, r: Rect, radius: f32, c: Color) {
        let radius = radius.min(r.w / 2.0).min(r.h / 2.0);
        let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.rt.FillRoundedRectangle(&rr, self.ink(c)) }
    }
    pub fn capsule(&mut self, r: Rect, c: Color) {
        self.fill_round(r, r.h.min(r.w) / 2.0, c)
    }
    pub fn stroke_round(&mut self, r: Rect, radius: f32, width: f32, c: Color) {
        let r = r.inset(width / 2.0, width / 2.0);
        let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.rt.DrawRoundedRectangle(&rr, self.ink(c), width, None) }
    }
    pub fn stroke_dashed(&mut self, r: Rect, radius: f32, c: Color) {
        let rr = D2D1_ROUNDED_RECT { rect: r.inset(0.5, 0.5).d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.rt.DrawRoundedRectangle(&rr, self.ink(c), 1.0, &self.dashed) }
    }
    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: Color) {
        let e = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: r, radiusY: r };
        unsafe { self.rt.FillEllipse(&e, self.ink(c)) }
    }

    /// A ring with its first `progress` (0 to 1) filled, clockwise from the top.
    pub fn ring(&mut self, center: (f32, f32), size: f32, width: f32, progress: f32, tint: Color, track: Color) {
        let (cx, cy, r) = (center.0, center.1, (size - width) / 2.0);
        let e = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: r, radiusY: r };
        unsafe {
            if track.3 > 0.0 {
                self.rt.DrawEllipse(&e, self.ink(track), width, None);
            }
            let p = progress.clamp(0.0, 1.0);
            if p >= 0.999 {
                self.rt.DrawEllipse(&e, self.ink(tint), width, None);
            } else if p > 0.001 {
                let ang = p * std::f32::consts::TAU;
                let end = (cx + r * ang.sin(), cy - r * ang.cos());
                let path = self.path(false, |s| {
                    s.BeginFigure(Vector2 { X: cx, Y: cy - r }, D2D1_FIGURE_BEGIN_HOLLOW);
                    s.AddArc(&D2D1_ARC_SEGMENT {
                        point: Vector2 { X: end.0, Y: end.1 },
                        size: D2D_SIZE_F { width: r, height: r },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                        arcSize: if p > 0.5 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
                    });
                    s.EndFigure(D2D1_FIGURE_END_OPEN);
                });
                if let Some(path) = path {
                    self.rt.DrawGeometry(&path, self.ink(tint), width, &self.round);
                }
            }
        }
    }

    fn path(&self, _closed: bool, build: impl FnOnce(&ID2D1GeometrySink)) -> Option<ID2D1PathGeometry> {
        unsafe {
            let g = self.factory.CreatePathGeometry().ok()?;
            let sink = g.Open().ok()?;
            build(&sink);
            sink.Close().ok()?;
            Some(g)
        }
    }

    /// The island: flush with the top edge and flared like a notch, with smooth lower corners.
    /// With no flare it is a plain rounded card.
    pub fn island_path(&self, r: Rect, flare: f32, radius: f32) -> Option<ID2D1Geometry> {
        if flare < 0.5 {
            let rad = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
            let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: rad, radiusY: rad };
            return unsafe { self.factory.CreateRoundedRectangleGeometry(&rr) }.ok()?.cast().ok();
        }
        let f = flare.min(r.w / 4.0).min(r.h / 2.0).max(0.0);
        let body = r.w - f * 2.0;
        let rad = radius.min(body / 2.0).min((r.h - f) / 1.05).max(0.0);
        let reach = (rad * 1.18).min(body / 2.0).min(r.h - f);
        let c = rad * 0.34;
        let (l, t, rt, b) = (r.x, r.y, r.right(), r.bottom());
        let v = |x: f32, y: f32| Vector2 { X: x, Y: y };
        let path = self.path(true, |s| unsafe {
            s.BeginFigure(v(l, t), D2D1_FIGURE_BEGIN_FILLED);
            s.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: v(l + f, t), point2: v(l + f, t + f) });
            s.AddLine(v(l + f, b - reach));
            s.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v(l + f, b - c), point2: v(l + f + c, b), point3: v(l + f + reach, b) });
            s.AddLine(v(rt - f - reach, b));
            s.AddBezier(&D2D1_BEZIER_SEGMENT { point1: v(rt - f - c, b), point2: v(rt - f, b - c), point3: v(rt - f, b - reach) });
            s.AddLine(v(rt - f, t + f));
            s.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: v(rt - f, t), point2: v(rt, t) });
            s.EndFigure(D2D1_FIGURE_END_CLOSED);
        })?;
        path.cast().ok()
    }

    pub fn fill_path(&mut self, g: &ID2D1Geometry, c: Color) {
        unsafe { self.rt.FillGeometry(g, self.ink(c), None) }
    }
    pub fn stroke_path(&mut self, g: &ID2D1Geometry, width: f32, c: Color) {
        unsafe { self.rt.DrawGeometry(g, self.ink(c), width, None) }
    }
    /// Fills a shape with a gradient running from `a` to `b`.
    pub fn fill_path_gradient(&mut self, g: &ID2D1Geometry, a: (f32, f32), b: (f32, f32), stops: &[(f32, Color)]) {
        if let Some(brush) = self.gradient(a, b, stops) {
            unsafe { self.rt.FillGeometry(g, &brush, None) }
        }
    }
    pub fn stroke_path_gradient(&mut self, g: &ID2D1Geometry, width: f32, a: (f32, f32), b: (f32, f32), stops: &[(f32, Color)]) {
        if let Some(brush) = self.gradient(a, b, stops) {
            unsafe { self.rt.DrawGeometry(g, &brush, width, None) }
        }
    }
    pub fn fill_gradient(&mut self, r: Rect, radius: f32, a: (f32, f32), b: (f32, f32), stops: &[(f32, Color)]) {
        if let Some(brush) = self.gradient(a, b, stops) {
            let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
            unsafe { self.rt.FillRoundedRectangle(&rr, &brush) }
        }
    }
    fn gradient(&self, a: (f32, f32), b: (f32, f32), stops: &[(f32, Color)]) -> Option<ID2D1LinearGradientBrush> {
        let alpha = self.a();
        let stops: Vec<_> =
            stops.iter().map(|(p, c)| D2D1_GRADIENT_STOP { position: *p, color: d2d_color(*c, alpha) }).collect();
        unsafe {
            let col = self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
            self.rt
                .CreateLinearGradientBrush(
                    &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: Vector2 { X: a.0, Y: a.1 },
                        endPoint: Vector2 { X: b.0, Y: b.1 },
                    },
                    None,
                    &col,
                )
                .ok()
        }
    }

    /// A soft shadow or glow for a rounded box. The blurred picture is made once per size and stretched.
    pub fn glow(&mut self, r: Rect, corner: f32, blur: f32, c: Color) {
        let key = (corner.round().max(1.0) as u32, blur.round().max(1.0) as u32);
        if !self.shadows.contains_key(&key) {
            let px = Pixels::soft_box(key.0, key.1);
            if let Some(b) = self.upload(&px) {
                if self.shadows.len() > 24 {
                    self.shadows.clear();
                }
                self.shadows.insert(key, b);
            }
        }
        let Some(b) = self.shadows.get(&key).cloned() else { return };
        // The picture is white with alpha. Used as a mask, so it can be any colour.
        let m = (key.0 + key.1 * 2) as f32; // size of a corner piece
        let out = r.inset(-(blur.round() * 1.0), -(blur.round() * 1.0));
        let edge = m.min(out.w / 2.0).min(out.h / 2.0);
        let xs = [(0.0, edge, out.x, edge), (m, 1.0, out.x + edge, out.w - edge * 2.0), (m + 1.0 + (m - edge), edge, out.right() - edge, edge)];
        let ys = [(0.0, edge, out.y, edge), (m, 1.0, out.y + edge, out.h - edge * 2.0), (m + 1.0 + (m - edge), edge, out.bottom() - edge, edge)];
        unsafe {
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED); // FillOpacityMask needs it
            for (sx, sw, dx, dw) in xs {
                for (sy, sh, dy, dh) in ys {
                    if dw <= 0.0 || dh <= 0.0 {
                        continue;
                    }
                    let dst = rect(dx, dy, dw, dh).d2d();
                    let src = rect(sx, sy, sw, sh).d2d();
                    self.rt.FillOpacityMask(&b.raw, self.ink(c), D2D1_OPACITY_MASK_CONTENT_GRAPHICS, Some(&dst), Some(&src));
                }
            }
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
    }

    // -- pictures --

    pub fn upload(&self, p: &Pixels) -> Option<Bmp> {
        if p.w == 0 || p.h == 0 || p.px.len() < (p.w * p.h * 4) as usize {
            return None;
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let raw = unsafe {
            self.rt.CreateBitmap(
                D2D_SIZE_U { width: p.w, height: p.h },
                Some(p.px.as_ptr() as *const _),
                p.w * 4,
                &props,
            )
        }
        .ok()?;
        Some(Bmp { raw, w: p.w as f32, h: p.h as f32 })
    }

    /// Draws a picture filling `r`, cropped to keep its shape, with rounded corners.
    pub fn image(&mut self, b: &Bmp, r: Rect, radius: f32) {
        let s = (r.w / b.w).max(r.h / b.h);
        let (ox, oy) = (r.cx() - b.w * s / 2.0, r.cy() - b.h * s / 2.0);
        if radius <= 0.0 && (r.w / b.w - r.h / b.h).abs() < 0.01 {
            unsafe {
                self.rt.DrawBitmap(&b.raw, Some(&r.d2d()), self.a(), D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None)
            };
            return;
        }
        unsafe {
            let props = D2D1_BITMAP_BRUSH_PROPERTIES {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            };
            let m = Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: ox, M32: oy };
            let bp = D2D1_BRUSH_PROPERTIES { opacity: self.a(), transform: m };
            if let Ok(brush) = self.rt.CreateBitmapBrush(&b.raw, Some(&props), Some(&bp)) {
                let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
                self.rt.FillRoundedRectangle(&rr, &brush);
            }
        }
    }

    // -- text --

    fn format(&mut self, f: Font) -> Option<(IDWriteTextFormat, IDWriteInlineObject)> {
        let key = ((f.size * 100.0) as u32, f.weight, f.face);
        if let Some(v) = self.ellipsis.get(&key) {
            return Some(v.clone());
        }
        let face = match f.face {
            Face::Text => self.text_face.clone(),
            Face::Icon => self.icon_face.clone(),
            Face::Mono => HSTRING::from("Consolas"),
        };
        unsafe {
            let fmt = self
                .dw
                .CreateTextFormat(
                    &face,
                    None,
                    DWRITE_FONT_WEIGHT(f.weight as i32),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    f.size,
                    w!(""),
                )
                .ok()?;
            let dots = self.dw.CreateEllipsisTrimmingSign(&fmt).ok()?;
            self.ellipsis.insert(key, (fmt.clone(), dots.clone()));
            Some((fmt, dots))
        }
    }

    fn layout(&mut self, s: &str, f: Font, w: f32, h: f32, wrap: bool) -> Option<IDWriteTextLayout> {
        let (fmt, dots) = self.format(f)?;
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let l = self.dw.CreateTextLayout(&wide, &fmt, w.max(0.0), h.max(0.0)).ok()?;
            let _ = l.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
            let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
            let _ = l.SetTrimming(&trim, &dots);
            Some(l)
        }
    }

    /// One line, centred vertically in `r`, cut with "…" when it doesn't fit.
    pub fn text(&mut self, s: &str, r: Rect, f: Font, c: Color, align: Align) {
        if s.is_empty() || r.w <= 0.0 {
            return;
        }
        let Some(l) = self.layout(s, f, r.w, r.h, false) else { return };
        unsafe {
            let _ = l.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            self.rt.DrawTextLayout(Vector2 { X: r.x, Y: r.y }, &l, self.ink(c), D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
    }

    /// Wrapped text from the top of `r`. Returns the height it needs.
    pub fn paragraph(&mut self, s: &str, r: Rect, f: Font, c: Color, align: Align) -> f32 {
        let Some(l) = self.layout(s, f, r.w, r.h, true) else { return 0.0 };
        unsafe {
            if align == Align::Center {
                let _ = l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            }
            self.rt.DrawTextLayout(Vector2 { X: r.x, Y: r.y }, &l, self.ink(c), D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = l.GetMetrics(&mut m);
            m.height
        }
    }

    pub fn paragraph_height(&mut self, s: &str, w: f32, f: Font) -> f32 {
        let Some(l) = self.layout(s, f, w, 1e6, true) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = l.GetMetrics(&mut m);
        }
        m.height
    }

    pub fn width(&mut self, s: &str, f: Font) -> f32 {
        let Some(l) = self.layout(s, f, 1e5, 100.0, false) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = l.GetMetrics(&mut m);
        }
        m.widthIncludingTrailingWhitespace
    }

    /// A symbol from the Windows icon font, centred on a point.
    pub fn icon(&mut self, glyph: char, cx: f32, cy: f32, size: f32, c: Color) {
        let f = Font { size, weight: 400, face: Face::Icon };
        let mut buf = [0u8; 4];
        let r = rect(cx - size, cy - size, size * 2.0, size * 2.0);
        self.text(glyph.encode_utf8(&mut buf), r, f, c, Align::Center);
    }
}

fn d2d_color(c: Color, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c.0, g: c.1, b: c.2, a: c.3 * a }
}
