//! Springs, pointer input and the small controls every card shares.
//!
//! The interface is drawn in one pass that also reads input: `if ui.chip(..) { act }`.
//! Nothing is drawn unless something changed, so this costs nothing at rest.

use std::collections::HashMap;
use std::time::Instant;

use crate::gfx::*;

// ---- springs ----------------------------------------------------------------

/// Response (seconds) and damping.
#[derive(Clone, Copy)]
pub struct Feel(pub f32, pub f32);

pub const GROW: Feel = Feel(0.36, 0.8);
pub const SHRINK: Feel = Feel(0.3, 0.94);
pub const MORPH: Feel = Feel(0.32, 0.86);
pub const SNAPPY: Feel = Feel(0.22, 0.86);
pub const SMOOTH: Feel = Feel(0.28, 1.0);

#[derive(Clone, Copy, Default)]
pub struct Spring {
    pub x: f32,
    v: f32,
    pub to: f32,
}

impl Spring {
    pub fn at(x: f32) -> Spring {
        Spring { x, v: 0.0, to: x }
    }
    /// Moves toward `to`. Returns true while still moving.
    pub fn step(&mut self, feel: Feel, dt: f32) -> bool {
        let w = std::f32::consts::TAU / feel.0;
        let n = ((dt * 240.0).ceil() as u32).clamp(1, 24);
        let h = dt.min(0.1) / n as f32;
        for _ in 0..n {
            let a = w * w * (self.to - self.x) - 2.0 * feel.1 * w * self.v;
            self.v += a * h;
            self.x += self.v * h;
        }
        if (self.to - self.x).abs() < 0.05 && self.v.abs() < 1.0 {
            self.x = self.to;
            self.v = 0.0;
            return false;
        }
        true
    }
    pub fn snap(&mut self, x: f32) {
        *self = Spring::at(x);
    }
}

// ---- ids --------------------------------------------------------------------

pub type Id = u64;

pub fn id(name: &str, n: usize) -> Id {
    let mut h = 0xcbf29ce484222325u64;
    for b in name.bytes().chain(n.to_le_bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    h
}

// ---- state kept between frames ------------------------------------------------

#[derive(Clone, Copy)]
struct Zone {
    id: Id,
    r: Rect,
}

struct Ease {
    x: f32,
    seen: bool,
}

#[derive(Default, Clone, Copy)]
struct Scroll {
    x: f32,
    to: f32,
    max: f32,
}

pub struct Wave {
    pub r: Rect,
    pub tint: Color,
    pub bars: usize,
}

#[derive(Default)]
pub struct UiState {
    zones: Vec<Zone>,
    pub pos: Option<(f32, f32)>,
    active: Option<Id>,
    down_at: (f32, f32),
    clicked: Option<Id>,
    double: Option<Id>,
    context: Option<Id>,
    dragging: Option<Id>,
    wheel: (f32, f32),
    eases: HashMap<Id, Ease>,
    scrolls: HashMap<Id, Scroll>,
    hot: Option<Id>,
    hot_since: Option<Instant>,
    last: Option<Instant>,
    /// Waveforms drawn last time, so they can be redrawn on their own.
    pub waves: Vec<Wave>,
    pub animating: bool,
}

impl UiState {
    fn hit(&self) -> Option<Id> {
        let p = self.pos?;
        self.zones.iter().rev().find(|z| z.r.contains(p)).map(|z| z.id)
    }
    /// Returns true if the picture needs redrawing.
    pub fn moved(&mut self, pos: Option<(f32, f32)>) -> bool {
        self.pos = pos;
        if let (Some(a), Some(p)) = (self.active, pos) {
            let (dx, dy) = (p.0 - self.down_at.0, p.1 - self.down_at.1);
            if self.dragging.is_none() && dx.hypot(dy) > 5.0 {
                self.dragging = Some(a);
            }
            return true;
        }
        self.hit() != self.hot
    }
    pub fn down(&mut self) {
        self.active = self.hit();
        self.down_at = self.pos.unwrap_or_default();
        self.dragging = None;
    }
    pub fn up(&mut self) {
        if self.active.is_some() && self.active == self.hit() {
            self.clicked = self.active;
        }
        self.active = None;
        self.dragging = None;
    }
    pub fn double(&mut self) {
        self.double = self.hit();
    }
    pub fn right(&mut self) {
        self.context = self.hit();
    }
    pub fn wheel(&mut self, dx: f32, dy: f32) {
        self.wheel.0 += dx;
        self.wheel.1 += dy;
    }
    pub fn over_anything(&self) -> bool {
        self.hit().is_some()
    }
    pub fn holding(&self) -> bool {
        self.active.is_some()
    }
    pub fn release(&mut self) {
        self.active = None;
        self.dragging = None;
    }
    pub fn scroll_to(&mut self, id: Id, y: f32) {
        self.scrolls.entry(id).or_default().to = y;
    }
    pub fn scroll_range(&self, id: Id) -> (f32, f32) {
        self.scrolls.get(&id).map_or((0.0, 0.0), |s| (s.to, s.max))
    }
}

// ---- one frame ------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
pub struct Resp {
    pub hover: bool,
    pub down: bool,
    pub clicked: bool,
    pub double: bool,
    pub context: bool,
    /// The pointer went down here and has moved: start a drag.
    pub dragged: bool,
}

pub struct Ui<'a> {
    pub g: &'a mut Gfx,
    s: &'a mut UiState,
    pub dt: f32,
    pub reduce_motion: bool,
    /// Off while something is fading out, so it can't be clicked.
    pub live: bool,
    offset: Vec<(f32, f32)>,
    clip: Vec<Rect>,
    zones: Vec<Zone>,
    tip: Option<(Rect, String)>,
    /// Seconds until this picture should be drawn again even if nothing happens.
    pub wake: Option<f32>,
}

impl<'a> Ui<'a> {
    pub fn begin(g: &'a mut Gfx, s: &'a mut UiState, reduce_motion: bool) -> Ui<'a> {
        let now = Instant::now();
        // After a rest, the first step is one ordinary frame long.
        let dt = match s.last {
            Some(t) if s.animating => (now - t).as_secs_f32().clamp(0.001, 0.05),
            _ => 1.0 / 60.0,
        };
        s.last = Some(now);
        s.animating = false;
        let hot = s.hit();
        if hot != s.hot {
            s.hot = hot;
            s.hot_since = Some(now);
        }
        s.waves.clear();
        s.eases.values_mut().for_each(|e| e.seen = false);
        Ui {
            g,
            s,
            dt,
            reduce_motion,
            live: true,
            offset: vec![(0.0, 0.0)],
            clip: vec![rect(-1e5, -1e5, 2e5, 2e5)],
            zones: Vec::new(),
            tip: None,
            wake: None,
        }
    }

    /// Ends the frame. Returns the time to the next wanted redraw, if any.
    pub fn finish(mut self, bounds: Rect) -> Option<f32> {
        if let Some((r, text)) = self.tip.take() {
            let f = font(11.0, 600);
            let w = self.g.width(&text, f) + 16.0;
            let x = (r.cx() - w / 2.0).clamp(bounds.x + 4.0, (bounds.right() - w - 4.0).max(bounds.x + 4.0));
            let below = r.bottom() + 4.0;
            let y = if below + 20.0 > bounds.bottom() { r.y - 23.0 } else { below };
            let t = rect(x, y, w, 19.0);
            self.g.capsule(t, Color::white(0.94));
            self.g.text(&text, t, f, Color::BLACK, Align::Center);
        }
        self.s.zones = std::mem::take(&mut self.zones);
        self.s.eases.retain(|_, e| e.seen);
        self.s.clicked = None;
        self.s.double = None;
        self.s.context = None;
        self.s.wheel = (0.0, 0.0);
        if self.s.hit() != self.s.hot && self.s.active.is_none() {
            self.s.animating = true; // something new is under the pointer
        }
        self.wake
    }

    pub fn animate(&mut self) {
        self.s.animating = true;
    }

    // -- layout helpers --

    pub fn offset(&mut self, x: f32, y: f32, f: impl FnOnce(&mut Ui)) {
        let o = *self.offset.last().unwrap();
        self.offset.push((o.0 + x, o.1 + y));
        self.g.push_offset(x, y);
        f(self);
        self.g.pop();
        self.offset.pop();
    }

    pub fn clip(&mut self, r: Rect, f: impl FnOnce(&mut Ui)) {
        let o = *self.offset.last().unwrap();
        let abs = r.offset(o.0, o.1).intersect(self.clip.last().unwrap());
        self.clip.push(abs);
        self.g.push_clip(r);
        f(self);
        self.g.pop_clip();
        self.clip.pop();
    }

    pub fn fade(&mut self, a: f32, f: impl FnOnce(&mut Ui)) {
        self.g.push_alpha(a);
        f(self);
        self.g.pop_alpha();
    }

    // -- input --

    pub fn zone(&mut self, id: Id, r: Rect) -> Resp {
        if !self.live {
            return Resp::default();
        }
        let o = *self.offset.last().unwrap();
        let abs = r.offset(o.0, o.1).intersect(self.clip.last().unwrap());
        self.zones.push(Zone { id, r: abs });
        let s = &self.s;
        let hover = s.hot == Some(id) && (s.active.is_none() || s.active == Some(id));
        Resp {
            hover,
            down: s.active == Some(id),
            clicked: s.clicked == Some(id),
            double: s.double == Some(id),
            context: s.context == Some(id),
            dragged: s.dragging == Some(id),
        }
    }

    /// The pointer is inside this area, even if on top of something else in it.
    pub fn over(&self, r: Rect) -> bool {
        let o = *self.offset.last().unwrap();
        let abs = r.offset(o.0, o.1).intersect(self.clip.last().unwrap());
        self.live && self.s.pos.is_some_and(|p| abs.contains(p))
    }

    /// Shows a label after the pointer rests here.
    pub fn tip(&mut self, r: Rect, resp: Resp, text: &str) {
        if !resp.hover || resp.down {
            return;
        }
        let rested = self.s.hot_since.map_or(0.0, |t| t.elapsed().as_secs_f32());
        if rested > 0.45 {
            let o = *self.offset.last().unwrap();
            self.tip = Some((r.offset(o.0, o.1), text.to_string()));
        } else {
            self.wake_in(0.46 - rested);
        }
    }

    /// Wheel movement this frame, for controls that scroll a value.
    pub fn wheel_y(&self) -> f32 {
        self.s.wheel.1
    }

    pub fn wake_in(&mut self, secs: f32) {
        self.wake = Some(self.wake.map_or(secs, |w| w.min(secs)));
    }

    /// Pointer position inside a control being held, 0 to 1 from left to right.
    fn along(&self, r: Rect) -> f32 {
        let o = *self.offset.last().unwrap();
        self.s.pos.map_or(0.0, |p| ((p.0 - o.0 - r.x) / r.w.max(1.0)).clamp(0.0, 1.0))
    }

    /// Glides toward `to` in about `secs`. For hover and other small changes.
    pub fn ease(&mut self, id: Id, to: f32, secs: f32) -> f32 {
        let k = if self.reduce_motion { 1.0 } else { 1.0 - (-self.dt * 4.0 / secs.max(0.01)).exp() };
        let e = self.s.eases.entry(id).or_insert(Ease { x: to, seen: true });
        e.seen = true;
        e.x += (to - e.x) * k;
        if (e.x - to).abs() < 0.004 {
            e.x = to;
        } else {
            self.s.animating = true;
        }
        e.x
    }

    /// Like `ease`, but starts from `from` the first time it's seen.
    pub fn enter(&mut self, id: Id, from: f32, to: f32, secs: f32) -> f32 {
        self.s.eases.entry(id).or_insert(Ease { x: from, seen: true });
        self.ease(id, to, secs)
    }

    // -- scrolling --

    /// A scrolling area. `f` draws the content at the top left and returns its length.
    pub fn scroll(&mut self, id: Id, r: Rect, sideways: bool, f: impl FnOnce(&mut Ui, Rect) -> f32) {
        let o = *self.offset.last().unwrap();
        let over = self.live && self.s.pos.is_some_and(|p| r.offset(o.0, o.1).contains(p));
        let wheel = self.s.wheel;
        let mut sc = self.s.scrolls.get(&id).copied().unwrap_or_default();
        if over && (wheel.0 != 0.0 || wheel.1 != 0.0) {
            let d = if sideways && wheel.0 != 0.0 { wheel.0 } else { -wheel.1 };
            sc.to += d;
        }
        sc.to = sc.to.clamp(0.0, sc.max);
        let k = if self.reduce_motion { 1.0 } else { 1.0 - (-self.dt * 18.0).exp() };
        sc.x += (sc.to - sc.x) * k;
        if (sc.x - sc.to).abs() < 0.3 {
            sc.x = sc.to;
        } else {
            self.s.animating = true;
        }
        let at = (sc.x * 4.0).round() / 4.0;
        let mut len = 0.0;
        self.clip(r, |ui| {
            let (dx, dy) = if sideways { (r.x - at, r.y) } else { (r.x, r.y - at) };
            let seen = if sideways { rect(at, 0.0, r.w, r.h) } else { rect(0.0, at, r.w, r.h) };
            ui.offset(dx, dy, |ui| len = f(ui, seen));
        });
        let view = if sideways { r.w } else { r.h };
        sc.max = (len - view).max(0.0);
        if sc.max > 0.0 && over && !sideways {
            let h = (view * view / len).max(24.0);
            let y = r.y + (view - h) * (sc.x / sc.max).clamp(0.0, 1.0);
            self.g.capsule(rect(r.right() - 4.0, y, 3.0, h), Color::white(0.22));
        }
        self.s.scrolls.insert(id, sc);
    }

    // -- controls --

    fn press(&mut self, id: Id, resp: Resp, small: f32) -> f32 {
        1.0 - (1.0 - small) * self.ease(id ^ 0x51, if resp.down { 1.0 } else { 0.0 }, 0.12)
    }

    /// Round button with a symbol.
    pub fn icon_button(&mut self, id: Id, c: (f32, f32), size: f32, glyph: char, glyph_size: f32, tint: Color, filled: bool, tip: &str) -> bool {
        let r = rect(c.0 - size / 2.0, c.1 - size / 2.0, size, size);
        let resp = self.round_base(id, r, filled);
        let s = self.press(id, resp, 0.92);
        self.g.push_scale(s, c.0, c.1);
        self.g.icon(glyph, c.0, c.1, glyph_size, tint);
        self.g.pop();
        if !tip.is_empty() {
            self.tip(r, resp, tip);
        }
        resp.clicked
    }

    pub fn round_base(&mut self, id: Id, r: Rect, filled: bool) -> Resp {
        let resp = self.zone(id, r);
        let h = self.ease(id, if resp.hover { 1.0 } else { 0.0 }, 0.14);
        let rest = if filled { ink::FILL } else { Color::white(0.0) };
        let fill = if resp.down { ink::FILL_PRESSED } else { rest.mix(ink::FILL_HOVER, h) };
        if fill.3 > 0.0 {
            self.g.circle(r.cx(), r.cy(), r.w / 2.0, fill);
        }
        resp
    }

    pub fn chip_width(&mut self, label: &str) -> f32 {
        self.g.width(label, font(12.0, 600)).ceil() + 24.0
    }

    /// Capsule text button. Returns true when clicked.
    pub fn chip(&mut self, id: Id, x: f32, cy: f32, label: &str, look: Look) -> bool {
        let w = self.chip_width(label);
        self.chip_in(id, rect(x, cy - 13.0, w, 26.0), label, look)
    }

    pub fn chip_in(&mut self, id: Id, r: Rect, label: &str, look: Look) -> bool {
        let resp = if look == Look::Off { Resp::default() } else { self.zone(id, r) };
        let h = self.ease(id, if resp.hover { 1.0 } else { 0.0 }, 0.14);
        let (fill, text) = match look {
            Look::Plain => (if resp.down { ink::FILL_PRESSED } else { ink::FILL.mix(ink::FILL_HOVER, h) }, ink::PRIMARY),
            Look::Tinted(t) => (t.alpha(if resp.down { 0.34 } else { 0.18 + 0.08 * h }), t),
            Look::Main(t) => (t.alpha(if resp.down { 0.75 } else { 1.0 - 0.1 * h }), Color::BLACK),
            Look::Off => (ink::FILL.alpha(0.5), ink::QUATERNARY),
        };
        let s = self.press(id, resp, 0.96);
        self.g.push_scale(s, r.cx(), r.cy());
        self.g.capsule(r, fill);
        self.g.text(label, r, font(12.0, 600), text, Align::Center);
        self.g.pop();
        resp.clicked
    }

    /// A soft rounded box that groups content and lights up a little under the pointer.
    pub fn well(&mut self, id: Id, r: Rect) -> Resp {
        let resp = self.zone(id, r);
        let h = self.ease(id, if resp.hover { 1.0 } else { 0.0 }, 0.15);
        self.g.fill_round(r, 16.0, ink::WELL.mix(ink::FILL_HOVER.alpha(0.75), h));
        resp
    }

    /// A capsule slider that thickens under the pointer. Returns (value, released) while held.
    pub fn slider(&mut self, id: Id, r: Rect, value: f32, tint: Color) -> Option<(f32, bool)> {
        let resp = self.zone(id, r.inset(-2.0, 0.0));
        let held = resp.down;
        let v = if held { self.along(r) } else { value.clamp(0.0, 1.0) };
        let t = self.ease(id, if resp.hover || held { 1.0 } else { 0.0 }, 0.16);
        let h = 4.0 + 3.0 * t;
        let bar = rect(r.x, r.cy() - h / 2.0, r.w, h);
        self.g.capsule(bar, Color::white(0.18));
        self.g.capsule(rect(bar.x, bar.y, (bar.w * v).max(h), h), tint);
        if held {
            Some((v, false))
        } else if resp.clicked {
            Some((self.along(r), true))
        } else {
            None
        }
    }

    /// An on/off switch. Returns true when clicked.
    pub fn switch(&mut self, id: Id, right: f32, cy: f32, on: bool, enabled: bool) -> bool {
        let r = rect(right - 38.0, cy - 11.0, 38.0, 22.0);
        let resp = if enabled { self.zone(id, r) } else { Resp::default() };
        let t = self.ease(id, if on { 1.0 } else { 0.0 }, 0.16);
        self.g.push_alpha(if enabled { 1.0 } else { 0.4 });
        self.g.capsule(r, Color::white(0.18).mix(ink::FOCUS, t));
        self.g.circle(r.x + 11.0 + 16.0 * t, cy, 8.5, Color::WHITE);
        self.g.pop_alpha();
        resp.clicked
    }

    /// Choice of a few options side by side. Returns the one clicked.
    pub fn segments(&mut self, name: &str, r: Rect, options: &[&str], chosen: usize) -> Option<usize> {
        self.g.capsule(r, ink::WELL);
        let w = (r.w - 4.0) / options.len() as f32;
        let at = self.ease(id(name, 999), chosen as f32, 0.18);
        self.g.capsule(rect(r.x + 2.0 + at * w, r.y + 2.0, w, r.h - 4.0), ink::SELECTED);
        let mut picked = None;
        for (i, o) in options.iter().enumerate() {
            let c = rect(r.x + 2.0 + i as f32 * w, r.y, w, r.h);
            let resp = self.zone(id(name, i), c);
            let tint = if i == chosen || resp.hover { ink::PRIMARY } else { ink::SECONDARY };
            self.g.text(o, c, font(12.0, 600), tint, Align::Center);
            if resp.clicked && i != chosen {
                picked = Some(i);
            }
        }
        picked
    }

    /// Bars that move while sound plays.
    pub fn waveform(&mut self, r: Rect, bars: usize, playing: bool, tint: Color) {
        if playing && !self.reduce_motion {
            let o = *self.offset.last().unwrap();
            self.s.waves.push(Wave { r: r.offset(o.0, o.1), tint, bars });
            draw_wave(self.g, r, bars, tint, Some(wave_clock()));
        } else {
            draw_wave(self.g, r, bars, tint, None);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    Plain,
    Tinted(Color),
    Main(Color),
    Off,
}

pub fn wave_clock() -> f32 {
    use std::sync::OnceLock;
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f32()
}

/// `t` is the time in seconds, or None when paused.
pub fn draw_wave(g: &mut Gfx, r: Rect, bars: usize, tint: Color, t: Option<f32>) {
    const P: [[f32; 4]; 5] =
        [[0.35, 1.0, 0.5, 0.85], [0.6, 0.3, 0.95, 0.45], [0.3, 0.75, 0.4, 1.0], [0.8, 0.45, 0.7, 0.3], [0.4, 0.9, 0.3, 0.6]];
    let n = bars as f32;
    let w = (r.w / (n * 2.0)).clamp(2.0, 3.0);
    let gap = (r.w - w * n) / (n - 1.0).max(1.0);
    for i in 0..bars {
        let k = t.map_or(0.3, |t| {
            let len = 0.95 + i as f32 * 0.18;
            let u = ((t + i as f32 * 0.21) / len).fract() * 4.0;
            let (a, f) = (u as usize % 4, u.fract());
            let s = f * f * (3.0 - 2.0 * f);
            P[i % 5][a] * (1.0 - s) + P[i % 5][(a + 1) % 4] * s
        });
        let h = (r.h * k).max(w);
        g.fill_round(rect(r.x + i as f32 * (w + gap), r.cy() - h / 2.0, w, h), w / 2.0, tint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn springs_settle_on_target() {
        for feel in [GROW, SHRINK, MORPH, SNAPPY, SMOOTH] {
            let mut s = Spring::at(0.0);
            s.to = 500.0;
            let mut frames = 0;
            while s.step(feel, 1.0 / 60.0) {
                frames += 1;
                assert!(frames < 120, "took too long");
                assert!(s.x < 560.0, "overshot to {}", s.x);
            }
            assert_eq!(s.x, 500.0);
        }
    }

    #[test]
    fn springs_survive_slow_frames() {
        let mut s = Spring::at(0.0);
        s.to = 100.0;
        for _ in 0..100 {
            s.step(SNAPPY, 0.1);
            assert!(s.x.is_finite() && s.x.abs() < 300.0);
        }
    }

    #[test]
    fn ids_differ() {
        assert_ne!(id("a", 0), id("a", 1));
        assert_ne!(id("a", 0), id("b", 0));
    }
}
