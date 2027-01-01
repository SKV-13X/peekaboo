//! Living light: a glow that runs along the top edge into the island when you plug in,
//! and a halo round it when you wake the PC, connect headphones or run low on battery.
//! The strip's window exists only while the light is moving, a second or so.

use std::time::Instant;

use windows::core::w;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{with, App, Kind, Pane, T};
use crate::gfx::*;
use crate::ui::{Ui, UiState};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Glow {
    Plug,
    Unplug,
    Wake,
    Headphones,
    Low,
}

#[derive(Default)]
pub struct Light {
    now: Option<(Glow, Instant)>,
}

const STRIP: f32 = 16.0;
const LONG: f32 = 1.25;

impl Glow {
    fn tint(self) -> Color {
        match self {
            Glow::Plug => Color(0.36, 0.98, 0.68, 1.0),
            Glow::Unplug => Color(0.9, 0.95, 1.0, 1.0),
            Glow::Wake => Color(0.86, 0.93, 1.0, 1.0),
            Glow::Headphones => Color(0.42, 0.7, 1.0, 1.0),
            Glow::Low => Color(1.0, 0.55, 0.2, 1.0),
        }
    }
    /// How strong the halo is, `t` seconds in.
    fn halo(self, t: f32) -> f32 {
        let bump = |t: f32, rise: f32, fall: f32| if t < 0.0 { 0.0 } else { (1.0 - (-t / rise).exp()) * (-(t - rise).max(0.0) / fall).exp() };
        match self {
            Glow::Plug => bump(t - 0.5, 0.05, 0.28),
            Glow::Unplug => 0.6 * bump(t, 0.05, 0.25),
            Glow::Wake => bump(t, 0.12, 0.35),
            Glow::Headphones => bump(t, 0.1, 0.35),
            Glow::Low => bump(t, 0.08, 0.2) + bump(t - 0.55, 0.08, 0.25),
        }
    }
    fn runs(self) -> bool {
        matches!(self, Glow::Plug | Glow::Unplug | Glow::Wake)
    }
}

impl App {
    pub fn light_play(&mut self, g: Glow) {
        if !self.set.light || self.isl.hidden() {
            return;
        }
        self.light.now = Some((g, Instant::now()));
        self.after(T::LightDone, LONG + 0.35);
        self.redraw(Kind::Island);
        // Reduced motion keeps only the soft halo.
        if g.runs() && self.island_spot().1 <= self.isl.monitor.top && !self.reduce_motion && !self.panes.contains_key(&Kind::Light) {
            let (m, scale) = (self.isl.monitor, self.isl.scale);
            self.later(move || unsafe {
                let (w, h) = (m.right - m.left, (STRIP * scale) as i32);
                let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
                let Ok(hwnd) = CreateWindowExW(style, w!("PeekabooPane"), w!(""), WS_POPUP, m.left, m.top, w, h, None, None, None, None) else { return };
                let Ok(canvas) = Canvas::new(w, h, scale) else {
                    let _ = DestroyWindow(hwnd);
                    return;
                };
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                with(|a| {
                    let mut ui = UiState::default();
                    ui.animating = true;
                    a.panes.insert(Kind::Light, Pane { hwnd, canvas, ui, dirty: true, layered: true, tracking: false });
                });
            });
        }
    }

    pub fn light_done(&mut self) {
        self.light.now = None;
        self.pane_close(Kind::Light);
        self.redraw(Kind::Island);
    }

    /// The glow round the island, drawn behind it.
    pub fn light_halo(&mut self, ui: &mut Ui, body: Rect, radius: f32) {
        let Some((g, at)) = self.light.now else { return };
        let a = g.halo(at.elapsed().as_secs_f32()).min(1.0);
        ui.animate();
        if a > 0.01 {
            let r = radius.min(body.h / 2.0);
            ui.g.glow(body.inset(-3.0, -3.0), r + 3.0, 26.0, g.tint().alpha(0.55 * a));
            ui.g.glow(body.inset(-1.0, -1.0), r + 1.0, 7.0, g.tint().alpha(0.8 * a));
        }
    }

    /// The light running along the top edge.
    pub fn light_draw(&mut self) {
        let Some((g, at)) = self.light.now else { return };
        let half = self.island_rect().w / 2.0;
        let middle = (self.island_spot().0 - self.isl.monitor.left) as f32 / self.isl.scale;
        let (Some(p), Some(gfx)) = (self.panes.get_mut(&Kind::Light), self.gfx.as_mut()) else { return };
        let t = at.elapsed().as_secs_f32();
        let (w, h) = p.canvas.size_pt();
        gfx.begin(&p.canvas, None, Color::CLEAR);
        let from = 0.0;
        // Inward speeds up as it arrives. Outward slows down as it leaves.
        let k = if g == Glow::Plug { (t / 0.52).min(1.0).powf(1.7) } else { 1.0 - (1.0 - (t / 0.8).min(1.0)).powi(3) };
        let fade = if g == Glow::Plug { 1.0 - ((t - 0.5) / 0.2).clamp(0.0, 1.0) } else { 1.0 - ((t - 0.3) / 0.55).clamp(0.0, 1.0) };
        let tint = g.tint().alpha(fade);
        let tail = 300.0f32;
        for side in [false, true] {
            let to = (if side { w - middle } else { middle } - half + 6.0).max(0.0);
            let mirror = |x: f32| if side { w - x } else { x };
            let (head, end) = if g == Glow::Plug {
                let x = from + (to - from) * k;
                (x, (x - tail).max(0.0))
            } else {
                let x = to - (to - from) * k;
                (x, (x + tail).min(to))
            };
            let (a, b) = (mirror(head), mirror(end));
            let span = rect(a.min(b), 0.0, (a - b).abs(), h);
            if span.w > 1.0 && fade > 0.0 {
                for (height, strength) in [(h, 0.10), (7.0, 0.28), (2.2, 1.0)] {
                    let stops = [(0.0, tint.alpha(strength)), (0.35, tint.alpha(strength * 0.35)), (1.0, tint.alpha(0.0))];
                    gfx.fill_gradient(rect(span.x, -height, span.w, height * 2.0), height, (a, 0.0), (b, 0.0), &stops);
                }
                gfx.glow(rect(a - 4.0, -4.0, 8.0, 8.0), 4.0, 10.0, tint.alpha(0.9));
            }
        }
        gfx.end();
        p.canvas.present(p.hwnd, None::<POINT>, 255, None);
        p.dirty = false;
        p.ui.animating = t < LONG;
    }
}
