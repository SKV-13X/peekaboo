//! The island: one black shape that is compact, peeks out to say something, or opens
//! into a card. This file decides which, how big it is, and draws the shape and the
//! two small states. The open cards are in `cards.rs`.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, RECT};

use crate::app::{App, Kind, T};
use crate::gfx::*;
use crate::settings::{Style, Tuck};
use crate::ui::*;
use crate::{cards, icons, sys};

/// Points. The window is this big all the time; the island moves inside it.
pub const CANVAS: (f32, f32) = (640.0, 500.0);
pub const OPEN_W: f32 = 540.0;
const SLIVER: f32 = 4.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Compact,
    Peek,
    Open,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tab {
    Media,
    Today,
    Focus,
    Shelf,
    Drop,
    Undo,
    Tasks,
    Spaces,
    Devices,
    Help,
}

impl Tab {
    pub const BAR: [Tab; 8] = [Tab::Media, Tab::Today, Tab::Tasks, Tab::Focus, Tab::Shelf, Tab::Drop, Tab::Undo, Tab::Spaces];
    pub fn title(self) -> &'static str {
        match self {
            Tab::Media => "Now Playing",
            Tab::Today => "Today",
            Tab::Focus => "Focus",
            Tab::Shelf => "Shelf",
            Tab::Drop => "Drop",
            Tab::Undo => "Undo",
            Tab::Tasks => "Tasks",
            Tab::Spaces => "Workspaces",
            Tab::Devices => "Devices",
            Tab::Help => "Shortcuts",
        }
    }
    pub fn glyph(self) -> char {
        match self {
            Tab::Media => icons::PLAY_TAB,
            Tab::Today => icons::CALENDAR,
            Tab::Focus => icons::TIMER,
            Tab::Shelf => icons::SHELF,
            Tab::Drop => icons::SEND,
            Tab::Undo => icons::UNDO,
            Tab::Tasks => icons::TASKS,
            Tab::Spaces => icons::SPACES,
            Tab::Devices => icons::HEADPHONES,
            Tab::Help => icons::HELP,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hud {
    Volume,
    Brightness,
    Battery,
    /// Microphones were just muted or given back.
    Mic,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Peek {
    Track,
    Shelf,
    Device,
    Privacy,
    Activity,
    /// A finished download or a new screenshot, with buttons.
    Caught,
}

/// Where a file being dragged over the island would land.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Zone {
    Shelf,
    Drop,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Compact {
    Idle,
    Privacy,
    Alarm,
    Hud,
    Drop,
    Call,
    Activity,
    Timer,
    Media,
    Meeting,
    Task,
    Shelf,
}

/// The island is held with the pointer, to be moved.
#[derive(Clone, Copy)]
pub struct Grab {
    /// From the island's own place to the pointer, in pixels.
    pub off: (i32, i32),
    pub from: (i32, i32),
    /// It has really moved, so this isn't a click.
    pub moved: bool,
}

pub struct Island {
    /// Its window. Kept here because the pane is out of `App::panes` while it draws itself.
    pub hwnd: HWND,
    pub grab: Option<Grab>,
    /// The display without the taskbar, and the window's top centre, in pixels.
    pub area: RECT,
    pub anchor: (i32, i32),
    /// How far the island is from the middle of its window.
    dx: Spring,
    pub open: bool,
    /// Opened on purpose: stays until a click somewhere else.
    pub pinned: bool,
    /// The pin button: stays until unpinned.
    pub stay: bool,
    /// Listening for clicks elsewhere.
    pub listening: bool,
    pub tab: Tab,
    /// The person picked this tab, so don't change it for them.
    pub chose_tab: bool,
    pub inside: bool,
    pub hud: Option<Hud>,
    pub hud_value: f32,
    pub hud_charging: bool,
    pub peek: Option<Peek>,
    pub drag: Option<Zone>,
    pub nudge: Spring,
    pub wheel: (f32, f32),
    pub wheel_used: bool,
    pub locked: bool,
    /// An app covers the whole screen, taskbar and all.
    pub fullscreen: bool,
    /// The window in front is maximised, so its title bar is under the island.
    pub maximised: bool,
    /// The island has the keyboard because a shortcut opened it.
    pub before: Option<HWND>,
    pub monitor: RECT,
    pub scale: f32,
    /// Where the system icons begin on the main display.
    pub tray_left: Option<i32>,
    /// Width of the small island, in points.
    pub pill_w: f32,
    hidden: bool,
    w: Spring,
    h: Spring,
    radius: Spring,
    top: Spring,
    hover: Spring,
    placed: bool,
    shown: Mode,
    fading: Option<(Mode, f32)>,
    arriving: f32,
    old_tab: Option<(Tab, f32)>,
    tab_way: f32,
    kind: Compact,
    kind_t: f32,
    calm_until: Instant,
    glass_now: bool,
}

impl Default for Island {
    fn default() -> Self {
        Island {
            hwnd: HWND::default(),
            grab: None,
            area: RECT::default(),
            anchor: (0, 0),
            dx: Spring::at(0.0),
            open: false,
            pinned: false,
            stay: false,
            listening: false,
            tab: Tab::Media,
            chose_tab: false,
            inside: false,
            hud: None,
            hud_value: 0.0,
            hud_charging: false,
            peek: None,
            drag: None,
            nudge: Spring::at(0.0),
            wheel: (0.0, 0.0),
            wheel_used: false,
            locked: false,
            fullscreen: false,
            maximised: false,
            before: None,
            monitor: RECT::default(),
            scale: 1.0,
            tray_left: None,
            pill_w: 52.0,
            hidden: false,
            w: Spring::at(120.0),
            h: Spring::at(crate::settings::REST.1),
            radius: Spring::at(12.0),
            top: Spring::at(0.0),
            hover: Spring::at(0.0),
            placed: false,
            shown: Mode::Compact,
            fading: None,
            arriving: 1.0,
            old_tab: None,
            tab_way: 1.0,
            kind: Compact::Idle,
            kind_t: 1.0,
            calm_until: Instant::now(),
            glass_now: false,
        }
    }
}

struct Size {
    w: f32,
    h: f32,
    radius: f32,
    top: f32,
}

impl Island {
    pub fn hidden(&self) -> bool {
        self.hidden
    }
    pub fn surface_is_glass(&self) -> bool {
        self.glass_now
    }
}

impl App {
    /// A free pill, rather than a shape that grows out of the screen's top edge.
    pub fn floats(&self) -> bool {
        self.set.style == Style::Floating || self.on_bar()
    }

    /// Sitting in the taskbar. Without one along the bottom it goes to its place on the screen.
    pub fn on_bar(&self) -> bool {
        self.set.on_taskbar && self.isl.area.bottom < self.isl.monitor.bottom
    }

    /// Beside the system icons: the furthest right the island may reach, in pixels.
    pub fn tray_edge(&self) -> Option<i32> {
        let m = self.isl.monitor;
        // Other displays have only a clock there.
        let icons = self.isl.tray_left.filter(|l| *l > m.left && *l < m.right).unwrap_or(m.right - (110.0 * self.isl.scale) as i32);
        (self.on_bar() && self.set.by_tray).then_some(icons - (10.0 * self.isl.scale) as i32)
    }

    fn flare(&self) -> f32 {
        if self.floats() { 0.0 } else { 7.0 }
    }

    pub fn island_mode(&self) -> Mode {
        if self.isl.open || self.isl.drag.is_some() {
            return Mode::Open;
        }
        if self.isl.peek == Some(Peek::Privacy) {
            return Mode::Peek;
        }
        if self.privacy.on {
            return Mode::Compact;
        }
        if self.isl.peek.is_some() || self.live.visible.is_some() {
            Mode::Peek
        } else {
            Mode::Compact
        }
    }

    pub fn compact_kind(&self) -> Compact {
        if self.isl.hud == Some(Hud::Mic) {
            Compact::Hud
        } else if self.calls.now.is_some() && self.privacy.on {
            Compact::Call
        } else if self.privacy.on {
            Compact::Privacy
        } else if self.live.ringing {
            Compact::Alarm
        } else if self.isl.hud.is_some() {
            Compact::Hud
        } else if self.share.link.as_ref().is_some_and(|l| !matches!(l.phase, crate::share::Phase::Stopped(_))) {
            Compact::Drop
        } else if self.calls.now.is_some() || self.mic_muted() {
            Compact::Call
        } else if !self.live.activities.is_empty() {
            Compact::Activity
        } else if self.focus.on() {
            Compact::Timer
        } else if self.media.active && self.media.playing {
            Compact::Media
        } else if self.set.meeting_in_island && self.cal.minutes_away().is_some() {
            Compact::Meeting
        } else if self.media.active {
            Compact::Media // paused, but still what they were listening to
        } else if !self.task_line().is_empty() {
            Compact::Task
        } else if !self.shelf.files.is_empty() {
            Compact::Shelf
        } else {
            Compact::Idle
        }
    }

    /// Nothing to show, so it gets out of the way of the window below.
    fn tucked(&self, kind: Compact) -> bool {
        kind == Compact::Idle
            && !self.floats()
            && !self.set.idle_clock
            && !self.isl.inside
            && match self.set.shrink {
                Tuck::Maximised => self.isl.maximised,
                Tuck::Idle => true,
                Tuck::Never => false,
            }
    }

    /// Text in the middle of the compact island. There is no camera to leave room for here.
    fn compact_text(&self, kind: Compact) -> String {
        match kind {
            Compact::Meeting => self.cal.next.as_ref().map(|m| m.title.clone()).unwrap_or_default(),
            Compact::Task => self.task_line(),
            Compact::Hud if self.isl.hud == Some(Hud::Mic) => (if self.mic_muted() { "Mic muted" } else { "Mic on" }).into(),
            // Sharing a screen often comes with a call. The app's name stays out of it.
            Compact::Call if self.privacy.on => "On a call".into(),
            Compact::Call => self.calls.now.as_ref().map(|c| c.app.clone()).unwrap_or("Mic muted".into()),
            Compact::Activity => self.live.activities.first().map(|a| a.title.clone()).unwrap_or_default(),
            Compact::Alarm => "Alarm".into(),
            Compact::Drop => "Link ready".into(),
            Compact::Idle if self.set.idle_clock => sys::clock(sys::now()),
            _ => String::new(),
        }
    }

    /// The pinned line of a note, or the first open task.
    fn task_line(&self) -> String {
        if !self.set.task.is_empty() {
            self.set.task.clone()
        } else if self.set.show_task {
            self.todo.current().map(|t| t.text.clone()).unwrap_or_default()
        } else {
            String::new()
        }
    }

    /// How big the contents of the small island are drawn. They follow its height, up to full size.
    fn rest_scale(&self) -> f32 {
        (self.set.rest().1 * 0.0515).min(1.0)
    }

    /// Width of the middle and of each side, before scaling, at the width the person chose or more.
    fn compact_layout(&self, g: &mut Gfx, kind: Compact) -> (f32, f32) {
        let (mid, wing) = self.compact_parts(g, kind);
        // Icons are precious in the taskbar.
        if kind == Compact::Idle && self.on_bar() {
            return (mid, wing);
        }
        (mid.max(self.set.rest().0 / self.rest_scale() - wing * 2.0), wing)
    }

    /// The least room the middle and each side need.
    fn compact_parts(&self, g: &mut Gfx, kind: Compact) -> (f32, f32) {
        let text = self.compact_text(kind);
        let t = if text.is_empty() { 0.0 } else { g.width(&text, font(12.0, 600)).ceil() + 4.0 };
        match kind {
            Compact::Idle if self.set.idle_clock => (t.max(60.0), 14.0),
            Compact::Idle => (52.0, 0.0),
            Compact::Privacy => (40.0, 0.0),
            Compact::Media => (6.0, 38.0),
            Compact::Meeting => (t.clamp(60.0, 190.0), 48.0),
            Compact::Alarm => (t, 38.0),
            Compact::Hud if self.isl.hud == Some(Hud::Mic) => (t, 34.0),
            Compact::Hud => (50.0, 60.0),
            Compact::Call => (t.clamp(40.0, 150.0), if self.calls.now.is_some() { 58.0 } else { 34.0 }),
            Compact::Timer => (24.0, if self.focus.text().len() > 5 { 62.0 } else { 48.0 }),
            Compact::Drop => (t, 50.0),
            Compact::Activity => (t.clamp(40.0, 170.0), 54.0),
            Compact::Task => (t.clamp(40.0, 200.0), 32.0),
            Compact::Shelf => (30.0, 36.0),
        }
    }

    fn island_size(&mut self, g: &mut Gfx, mode: Mode) -> Size {
        let f = self.flare();
        let floating = self.floats();
        let above = if floating { 6.0 } else { 0.0 };
        match mode {
            Mode::Compact => {
                let kind = self.compact_kind();
                if self.tucked(kind) {
                    return Size { w: 110.0, h: SLIVER, radius: 3.0, top: 0.0 };
                }
                let (mid, wing) = self.compact_layout(g, kind);
                let h = self.set.rest().1;
                Size { w: (mid + wing * 2.0) * self.rest_scale() + f * 2.0, h, radius: if floating { h / 2.0 } else { 12.0 }, top: above }
            }
            Mode::Peek => {
                let top = if floating { 0.0 } else { 6.0 };
                Size { w: 372.0 + f * 2.0, h: top + 60.0, radius: 24.0, top: above }
            }
            Mode::Open => {
                let tip = if self.tips.current.is_some() { 26.0 } else { 0.0 };
                Size {
                    w: OPEN_W + f * 2.0,
                    h: 42.0 + 10.0 + cards::height(self) + tip + 18.0,
                    radius: if floating { 28.0 } else { 32.0 },
                    top: above,
                }
            }
        }
    }

    /// Where the island was put, in screen pixels: its middle, and its top.
    pub fn island_spot(&self) -> (i32, i32) {
        let m = self.isl.monitor;
        let x = m.left + ((m.right - m.left) as f32 * self.set.at_x.clamp(0.0, 1.0)) as i32;
        if self.on_bar() {
            // Beside the icons its right end stays put, and it grows to the left.
            let x = self.tray_edge().map_or(x, |e| e - (self.isl.pill_w / 2.0 * self.isl.scale) as i32);
            // In the middle of the bar's height. The usual gap at the top is added later.
            let bar = m.bottom - self.isl.area.bottom;
            return (x, m.bottom - (bar as f32 / 2.0 + (self.set.rest().1 / 2.0 + 6.0) * self.isl.scale) as i32);
        }
        let y = if self.floats() { self.set.at_y.clamp(0.0, 1.0) } else { 0.0 };
        (x, m.top + ((m.bottom - m.top) as f32 * y) as i32)
    }

    /// Offsets inside the window that keep something `w` by `h` fully on the display.
    fn island_offset(&self, w: f32, h: f32, top: f32) -> (f32, f32) {
        let s = self.panes.get(&Kind::Island).map_or(self.isl.scale, |p| p.canvas.scale).max(0.5);
        let (m, a, (cx, wy), (x, y)) = (self.isl.monitor, self.isl.area, self.isl.anchor, self.island_spot());
        let gap = if self.floats() { 6.0 } else { 0.0 };
        let half = (w / 2.0 + gap) * s;
        let edge = self.tray_edge();
        let (lo, hi) = (m.left as f32 + half, edge.map_or(m.right as f32 - half, |e| e as f32 - w / 2.0 * s));
        let x = if edge.is_some() { m.right } else { x };
        let dx = ((x as f32).clamp(lo.min(hi), hi.max(lo)) - cx as f32) / s;
        let dy = (y - wy) as f32 / s + top;
        // Cards near the bottom grow upwards. From the taskbar they keep covering the pill,
        // so the pointer that opened them is still on them.
        let floor = if self.on_bar() { (y - wy) as f32 / s + top + self.set.rest().1 } else { (a.bottom - wy) as f32 / s - gap };
        let room = floor - h;
        (dx, if gap > 0.0 { dy.min(room).max(0.0) } else { 0.0 })
    }

    /// Where the island is heading, in window points. Used for the pointer, so it responds at once.
    pub fn island_rect(&mut self) -> Rect {
        let Some(mut g) = self.gfx.take() else { return Rect::default() };
        let mode = self.island_mode();
        let s = self.island_size(&mut g, mode);
        self.gfx = Some(g);
        let (dx, top) = self.island_offset(s.w, s.h, s.top);
        // The small gap above a floating island at the top of the screen counts as part of it.
        let up = if top <= 8.0 { top } else { 0.0 };
        rect(CANVAS.0 / 2.0 - s.w / 2.0 + dx, top - up, s.w, s.h + up)
    }

    // -- drawing --

    pub fn island_draw(&mut self, ui: &mut Ui, w: f32, _h: f32) {
        let mode = self.island_mode();
        let kind = self.compact_kind();
        let to = self.island_size(ui.g, mode);
        let feel = if mode == Mode::Compact {
            if self.isl.shown == Mode::Compact { MORPH } else { SHRINK }
        } else {
            GROW
        };

        // Content changes: the old fades out quickly, the new comes in.
        if mode != self.isl.shown {
            self.isl.fading = Some((self.isl.shown, 1.0));
            self.isl.arriving = 0.0;
            self.isl.shown = mode;
        }
        if kind != self.isl.kind {
            self.isl.kind = kind;
            self.isl.kind_t = 0.0;
        }

        let dt = ui.dt;
        let instant = ui.reduce_motion || !self.isl.placed;
        self.isl.placed = true;
        let hover_to = if self.isl.inside && mode == Mode::Compact { 1.0 } else { 0.0 };
        let mut moving = false;
        // While it's dragged it stays right under the pointer.
        let held = self.isl.grab.is_some_and(|g| g.moved);
        let (dx, top) = self.island_offset(to.w, to.h, to.top);
        {
            let i = &mut self.isl;
            for (n, (s, to)) in [(&mut i.w, to.w), (&mut i.h, to.h), (&mut i.radius, to.radius), (&mut i.top, top), (&mut i.dx, dx)].into_iter().enumerate() {
                s.to = to;
                if instant || (held && n > 2) {
                    s.snap(to);
                } else {
                    moving |= s.step(feel, dt);
                }
            }
            moving |= i.nudge.step(SMOOTH, dt);
            // The hover spring runs 0..100 so "settled" means the same as for points.
            i.hover.to = hover_to * 100.0;
            moving |= i.hover.step(SNAPPY, dt);
            i.arriving = (i.arriving + dt / 0.2).min(1.0);
            i.kind_t = (i.kind_t + dt / 0.2).min(1.0);
            if let Some((_, a)) = &mut i.fading {
                *a -= dt / 0.09;
            }
            if i.fading.is_some_and(|f| f.1 <= 0.0) || ui.reduce_motion {
                i.fading = None;
            }
            if let Some((_, t)) = &mut i.old_tab {
                *t += dt / 0.22;
            }
            if i.old_tab.is_some_and(|t| t.1 >= 1.0) {
                i.old_tab = None;
            }
            moving |= i.arriving < 1.0 || i.kind_t < 1.0 || i.fading.is_some() || i.old_tab.is_some();
        }
        if moving {
            ui.animate();
        }

        if mode == Mode::Compact {
            self.isl.pill_w = to.w;
        }
        let i = &self.isl;
        let flare = self.flare();
        let r = rect(w / 2.0 - i.w.x / 2.0 + i.nudge.x + i.dx.x, i.top.x, i.w.x.max(8.0), i.h.x.max(1.0));
        let body = r.inset(flare, 0.0);
        let radius = i.radius.x.max(0.0);
        let glass = self.floats() || match self.set.style {
            Style::Notch => false,
            Style::Glass => mode != Mode::Compact,
            Style::Floating => true,
        };
        self.isl.glass_now = glass;
        let grow = 1.0 + 0.05 * (self.isl.hover.x / 100.0) * if ui.reduce_motion { 0.0 } else { 1.0 };
        ui.g.push_scale(grow, r.cx(), 0.0);

        // Light and shadow behind the shape.
        self.light_halo(ui, body, radius);
        let open = ((r.h - self.set.rest().1) / 40.0).clamp(0.0, 1.0);
        let shade = if self.floats() { 0.28 + 0.2 * open } else { 0.48 * open };
        if shade > 0.01 {
            ui.g.glow(body.offset(0.0, 5.0), radius.min(body.h / 2.0), 22.0, Color(0.0, 0.0, 0.0, shade));
        }

        if let Some(shape) = ui.g.island_path(r, flare, radius) {
            if glass {
                // Smoky glass. Windows can't blur behind an odd shape, so it stays dark enough to read on.
                ui.g.fill_path(&shape, Color(0.035, 0.035, 0.045, if mode == Mode::Compact { 0.92 } else { 0.965 }));
                let sheen = [
                    (0.0, Color::white(0.11)),
                    (0.32, Color::white(0.03)),
                    (0.6, Color::white(0.0)),
                    (1.0, Color::white(0.04)),
                ];
                ui.g.fill_path_gradient(&shape, (r.x, r.y), (r.right(), r.bottom()), &sheen);
                if self.set.style == Style::Glass && !self.floats() {
                    let melt = [(0.0, Color::BLACK), (1.0, Color::CLEAR)];
                    ui.g.fill_path_gradient(&shape, (0.0, 0.0), (0.0, self.set.rest().1 + 14.0), &melt);
                }
            } else {
                ui.g.fill_path(&shape, Color::BLACK);
            }

            // The level fills the island like liquid while charging.
            if mode == Mode::Compact && kind == Compact::Hud && self.isl.hud == Some(Hud::Battery) && self.isl.hud_charging {
                let v = self.isl.hud_value * (1.0 - (1.0 - self.isl.kind_t).powi(3));
                let (on, off) = (ink::FOCUS.alpha(0.24), ink::FOCUS.alpha(0.0));
                let level = [(0.0, on), (v, on), ((v + 0.004).min(1.0), off), (1.0, off)];
                ui.g.fill_path_gradient(&shape, (body.x, 0.0), (body.right(), 0.0), &level);
            }

            ui.clip(body, |ui| {
                ui.offset(r.cx() - w / 2.0, r.y, |ui| {
                    if let Some((old, a)) = self.isl.fading {
                        ui.live = false;
                        ui.fade(a, |ui| self.content(ui, old, w));
                        ui.live = true;
                    }
                    let t = self.isl.arriving;
                    let ease = 1.0 - (1.0 - t).powi(3);
                    ui.g.push_scale(0.96 + 0.04 * ease, w / 2.0, 0.0);
                    ui.fade(ease, |ui| self.content(ui, mode, w));
                    ui.g.pop();
                });
            });

            // Flush styles have no rim along the screen's edge.
            let cut = if flare > 0.0 { 1.2 } else { 0.0 };
            ui.g.push_clip(rect(0.0, cut, w, r.bottom() + 4.0));
            if self.isl.drag.is_some() {
                ui.g.stroke_path(&shape, 1.5, Color::white(0.5));
            } else if glass {
                let top = if self.set.style == Style::Glass && !self.floats() { 0.04 } else { 0.28 };
                let rim = [(0.0, Color::white(top)), (0.5, Color::white(0.1)), (1.0, Color::white(0.05))];
                ui.g.stroke_path_gradient(&shape, 1.0, (0.0, r.y), (0.0, r.bottom()), &rim);
            } else if open > 0.0 {
                ui.g.stroke_path(&shape, 0.8, Color::white(0.09 * open));
            }
            ui.g.pop_clip();
        }
        // Shrunk to a line, it needs a light edge to be found on a dark window.
        if mode == Mode::Compact && self.isl.h.x < SLIVER + 3.0 {
            ui.g.capsule(rect(body.cx() - 22.0, 0.8, 44.0, 2.4), Color::white(0.55));
        }
        ui.g.pop();
    }

    fn content(&mut self, ui: &mut Ui, mode: Mode, w: f32) {
        match mode {
            Mode::Compact => self.compact(ui, w),
            Mode::Peek => self.peek_row(ui, w),
            Mode::Open => self.open_card(ui, w),
        }
    }

    fn compact(&mut self, ui: &mut Ui, w: f32) {
        let kind = self.isl.kind;
        if self.isl.h.x < self.set.rest().1 * 0.6 {
            return; // tucked away
        }
        let (mid, wing) = self.compact_layout(ui.g, kind);
        let k = self.rest_scale();
        let cy = self.isl.h.to.min(self.set.rest().1) / 2.0 / k;
        let left = w / 2.0 - mid / 2.0 - wing;
        let right = w / 2.0 + mid / 2.0 + wing;
        let pop = {
            let t = self.isl.kind_t;
            1.0 - (1.0 - t).powi(3)
        };
        let semi = font(12.0, 600);

        // The moving bars are painted on their own between pictures, so they are placed at their real size.
        let real = |r: Rect| rect(w / 2.0 + (r.x - w / 2.0) * k, r.y * k, r.w * k, r.h * k);
        let mut bars = None;

        ui.g.push_alpha(pop);
        ui.g.push_scale(k, w / 2.0, 0.0);
        ui.g.push_scale(0.6 + 0.4 * pop, left + 18.0, cy);
        let (lx, glyph) = (left + 10.0, 13.0);
        let icon = |ui: &mut Ui, c: char, tint: Color| ui.g.icon(c, lx + 8.0, cy, glyph, tint);
        match kind {
            Compact::Media => {
                let r = rect(lx, cy - 8.5, 17.0, 17.0);
                match (&self.media.app_icon, &self.media.art) {
                    (Some(b), _) => ui.g.image(b, r, 0.0),
                    (None, Some(b)) => ui.g.image(b, r, 4.0),
                    _ => icon(ui, icons::MUSIC, ink::SECONDARY),
                }
            }
            Compact::Hud => {
                let c = match self.isl.hud {
                    Some(Hud::Volume) => self.audio.glyph(),
                    Some(Hud::Brightness) => icons::SUN,
                    Some(Hud::Mic) if self.mic_muted() => icons::MIC_OFF,
                    Some(Hud::Mic) => icons::MIC,
                    _ if self.isl.hud_charging => icons::BOLT,
                    _ => self.power.glyph(),
                };
                let off = self.isl.hud == Some(Hud::Mic) && self.mic_muted();
                icon(ui, c, if off { ink::RED } else { ink::PRIMARY });
            }
            Compact::Call if self.mic_muted() => icon(ui, icons::MIC_OFF, ink::RED),
            Compact::Call => icon(ui, icons::MIC, ink::FOCUS),
            Compact::Timer => {
                let tint = if self.focus.paused() { ink::SECONDARY } else { ink::FOCUS };
                ui.g.ring((lx + 8.0, cy), 15.0, 2.4, self.focus.progress(), tint, Color::white(0.14));
            }
            Compact::Activity => {
                let p = self.live.activities.first().and_then(|a| a.progress);
                match p {
                    Some(p) => ui.g.ring((lx + 8.0, cy), 15.0, 2.4, p, ink::FOCUS, Color::white(0.14)),
                    None => icon(ui, icons::BOLT, ink::FOCUS),
                }
            }
            Compact::Alarm => icon(ui, icons::BELL, ink::ALARM),
            Compact::Drop => icon(ui, icons::LINK, ink::DROP),
            Compact::Meeting => icon(ui, icons::CALENDAR, ink::RED),
            Compact::Task => icon(ui, icons::TASKS, ink::FOCUS),
            Compact::Shelf => icon(ui, icons::SHELF, ink::SECONDARY),
            Compact::Privacy | Compact::Idle => {}
        }
        ui.g.pop();

        // Middle
        let m = rect(w / 2.0 - mid / 2.0, cy - 10.0, mid, 20.0);
        if kind == Compact::Privacy {
            ui.g.icon(icons::HIDDEN, w / 2.0, cy, 13.0, ink::TERTIARY);
        } else {
            let tint = if matches!(kind, Compact::Idle) { ink::SECONDARY } else { ink::PRIMARY };
            let text = self.compact_text(kind);
            ui.g.text(&text, m, semi, tint, Align::Center);
        }

        // Right side
        let rr = rect(right - 10.0 - wing, cy - 10.0, wing, 20.0);
        match kind {
            Compact::Media => bars = Some((rect(right - 27.0, cy - 6.0, 17.0, 12.0), 4, self.media.playing, self.media.accent)),
            Compact::Hud if self.isl.hud == Some(Hud::Battery) => {
                let tint = if self.isl.hud_charging { ink::FOCUS } else { ink::PRIMARY };
                ui.g.text(&format!("{}%", (self.isl.hud_value * 100.0).round()), rr, semi, tint, Align::Right);
            }
            Compact::Hud if self.isl.hud == Some(Hud::Mic) => {}
            Compact::Call => {
                let t = self.calls.now.as_ref().map(|c| c.time()).unwrap_or_default();
                ui.g.text(&t, rr, semi, ink::FOCUS, Align::Right);
            }
            Compact::Hud => {
                let v = ui.ease(id("hud", 0), self.isl.hud_value, 0.12);
                let bar = rect(right - 74.0, cy - 2.0, 62.0, 4.0);
                ui.g.capsule(bar, Color::white(0.2));
                ui.g.capsule(rect(bar.x, bar.y, (bar.w * v).max(4.0), 4.0), Color::WHITE);
            }
            Compact::Timer => {
                let tint = if self.focus.paused() { ink::SECONDARY } else { ink::FOCUS };
                ui.g.text(&self.focus.text(), rr, semi, tint, Align::Right);
            }
            Compact::Activity => {
                let v = self.live.activities.first().map(|a| a.value()).unwrap_or_default();
                ui.g.text(&v, rr, semi, ink::FOCUS, Align::Right);
            }
            Compact::Alarm => bars = Some((rect(right - 25.0, cy - 6.0, 15.0, 12.0), 3, true, ink::ALARM)),
            Compact::Drop => {
                let p = self.share.link.as_ref().map(|l| (l.sent as f64 / l.total.max(1) as f64).min(1.0) as f32);
                let p = p.unwrap_or(0.0);
                if p > 0.0 {
                    ui.g.ring((right - 18.0, cy), 15.0, 2.4, p, ink::DROP, Color::white(0.14));
                } else {
                    ui.g.icon(icons::QR, right - 18.0, cy, 13.0, ink::SECONDARY);
                }
            }
            Compact::Meeting => {
                let t = match self.cal.minutes_away() {
                    Some(0) => "Now".to_string(),
                    Some(m) => format!("{m}m"),
                    None => String::new(),
                };
                ui.g.text(&t, rr, semi, ink::SECONDARY, Align::Right);
            }
            Compact::Shelf => {
                ui.g.text(&self.shelf.files.len().to_string(), rr, semi, ink::SECONDARY, Align::Right)
            }
            _ => {}
        }
        ui.g.pop();
        if let Some((r, n, playing, tint)) = bars {
            ui.waveform(real(r), n, playing, tint);
        }
        ui.g.pop_alpha();
    }

    fn peek_row(&mut self, ui: &mut Ui, w: f32) {
        let top = if self.floats() { 0.0 } else { 6.0 };
        let r = rect(w / 2.0 - 186.0 + 20.0, top, 372.0 - 40.0, 60.0);
        let peek = self.isl.peek;
        if peek == Some(Peek::Privacy) {
            let (t, d) = if self.privacy.on {
                let why = self.privacy.reason.map(|r| format!("{r} · titles and notes hidden"));
                ("Privacy on", why.unwrap_or("Titles and notes hidden".into()))
            } else {
                ("Privacy off", "Everything is showing again".into())
            };
            return cards::message(ui, r, icons::HIDDEN, ink::PRIMARY, t, &d);
        }
        if let Some(n) = self.live.visible.clone() {
            let (glyph, tint) = n.look();
            cards::message(ui, r, glyph, tint, &n.title, &n.detail);
            if n.kind == "alarm" {
                let bw = ui.chip_width("Stop");
                if ui.chip(id("peek-stop", 0), r.right() - bw, r.cy(), "Stop", Look::Main(ink::ALARM)) {
                    self.alarm_stop();
                }
            } else if n.window != 0 {
                let bw = ui.chip_width("Show");
                if ui.chip(id("peek-show", 0), r.right() - bw, r.cy(), "Show", Look::Plain) {
                    self.go_to(n.window);
                }
            }
            return;
        }
        match peek {
            Some(Peek::Caught) => self.catch_row(ui, r),
            Some(Peek::Device) => {
                if let Some(d) = self.dev.last.clone() {
                    cards::message(ui, r, d.glyph(), ink::PRIMARY, &d.name, "Connected");
                    if let Some(b) = d.battery {
                        cards::battery_ring(ui, (r.right() - 14.0, r.cy() - 7.0), 24.0, b);
                    }
                }
            }
            Some(Peek::Activity) => {
                if let Some(a) = self.live.activities.first().cloned() {
                    cards::activity_row(ui, r, &a);
                }
            }
            Some(Peek::Shelf) => {
                let last = self.shelf.files.last().cloned().unwrap_or_default();
                cards::file_icon(self, ui, &last, rect(r.x, r.cy() - 17.0, 34.0, 34.0));
                cards::two_lines(ui, rect(r.x + 46.0, r.y, r.w - 46.0, r.h), "Added to Shelf", &sys::file_name(&last));
            }
            _ => {
                let m = &self.media;
                cards::artwork(ui, m, rect(r.x, r.cy() - 19.0, 38.0, 38.0), 9.0, false);
                let (t, a) = (m.shown_title().to_string(), m.shown_artist().to_string());
                cards::two_lines(ui, rect(r.x + 50.0, r.y, r.w - 82.0, r.h), &t, &a);
                ui.waveform(rect(r.right() - 20.0, r.cy() - 8.0, 20.0, 16.0), 4, m.playing, m.accent);
            }
        }
    }

    fn open_card(&mut self, ui: &mut Ui, w: f32) {
        let x = w / 2.0 - OPEN_W / 2.0 + 20.0;
        let cw = OPEN_W - 40.0;
        ui.offset(x, 0.0, |ui| self.header(ui, cw));
        let h = cards::height(self);
        let y = 52.0;
        if self.isl.drag.is_some() {
            return ui.offset(x, y, |ui| cards::drag_targets(self, ui, cw, h));
        }
        // Tabs slide past each other.
        let way = self.isl.tab_way;
        let area = rect(x - 6.0, y - 4.0, cw + 12.0, h + 8.0);
        let tab = self.isl.tab;
        let old = self.isl.old_tab;
        ui.clip(area, |ui| {
            if let Some((old, t)) = old {
                let e = 1.0 - (1.0 - t).powi(3);
                ui.live = false;
                ui.offset(x - way * 40.0 * e, y, |ui| ui.fade(1.0 - (t * 2.0).min(1.0), |ui| cards::draw(self, ui, old, cw, h)));
                ui.live = true;
                ui.offset(x + way * 40.0 * (1.0 - e), y, |ui| ui.fade(e, |ui| cards::draw(self, ui, tab, cw, h)));
            } else {
                ui.offset(x, y, |ui| cards::draw(self, ui, tab, cw, h));
            }
        });
        if let Some(tip) = self.tips.current {
            let ty = y + h + 6.0;
            let f = font(12.0, 400);
            let tw = ui.g.width(tip.text, f).min(cw - 50.0);
            let sx = w / 2.0 - (tw + 46.0) / 2.0;
            ui.g.icon(tip.glyph, sx + 7.0, ty + 11.0, 12.0, ink::FOCUS);
            ui.g.text(tip.text, rect(sx + 21.0, ty, tw + 2.0, 22.0), f, ink::SECONDARY, Align::Left);
            if ui.icon_button(id("tip-x", 0), (sx + tw + 36.0, ty + 11.0), 18.0, icons::CLOSE, 7.0, ink::TERTIARY, false, "") {
                self.tips.current = None;
                self.redraw(Kind::Island);
            }
        }
    }

    fn header(&mut self, ui: &mut Ui, w: f32) {
        let cy = 23.0;
        let semi = font(12.0, 600);
        // Tabs. The chosen one shows its name.
        let tabs: Vec<Tab> = Tab::BAR
            .into_iter()
            .filter(|t| match t {
                Tab::Drop => self.set.drop,
                Tab::Undo => self.set.undo,
                _ => true,
            })
            .collect();
        let mut widths = Vec::new();
        for t in &tabs {
            let full = ui.g.width(t.title(), semi) + 43.0;
            let on = ui.ease(id("tab-w", *t as usize), if *t == self.isl.tab { 1.0 } else { 0.0 }, 0.18);
            widths.push(26.0 + (full - 26.0) * on);
        }
        let total: f32 = widths.iter().sum::<f32>() + 2.0 * (tabs.len() - 1) as f32 + 6.0;
        ui.g.capsule(rect(0.0, cy - 15.0, total, 30.0), ink::WELL);
        let mut x = 3.0;
        for (t, tw) in tabs.iter().zip(&widths) {
            let r = rect(x, cy - 12.0, *tw, 24.0);
            let on = *t == self.isl.tab;
            let resp = ui.zone(id("tab", *t as usize), r);
            let sel = ((tw - 26.0) / 30.0).clamp(0.0, 1.0);
            if sel > 0.0 {
                ui.g.capsule(r, ink::SELECTED.alpha(sel));
            } else if resp.hover {
                ui.g.capsule(r, ink::FILL);
            }
            let tint = if on || resp.hover { ink::PRIMARY } else { ink::SECONDARY };
            ui.g.icon(t.glyph(), r.x + 13.0 + 4.0 * sel, cy, 13.0, tint);
            if sel > 0.05 {
                ui.clip(r, |ui| {
                    ui.fade(sel, |ui| ui.g.text(t.title(), rect(r.x + 30.0, r.y, 120.0, 23.0), semi, tint, Align::Left))
                });
            }
            if let Some(dot) = self.tab_dot(*t).filter(|_| !on) {
                ui.g.circle(r.right() - 5.0, r.y + 5.0, 2.5, dot);
            }
            if !on {
                ui.tip(r, resp, t.title());
            }
            if resp.clicked {
                self.select(*t);
            }
            x += tw + 2.0;
        }

        // Buttons on the right.
        let mut rx = w - 13.0;
        let mut button = |ui: &mut Ui, n: usize, glyph: char, on: bool, tip: &str| {
            let tint = if on { ink::PRIMARY } else { ink::SECONDARY };
            let c = ui.icon_button(id("head", n), (rx, cy), 26.0, glyph, 13.0, tint, false, tip);
            rx -= 28.0;
            c
        };
        if button(ui, 0, icons::GEAR, false, "Settings") {
            self.open_settings(0);
            self.collapse();
        }
        if button(ui, 1, icons::HELP, self.isl.tab == Tab::Help, "Shortcuts and gestures") {
            let to = if self.isl.tab == Tab::Help { self.left_tab() } else { Tab::Help };
            self.select(to);
        }
        let pinned = self.isl.stay;
        if button(ui, 2, if pinned { icons::PINNED } else { icons::PIN }, pinned, if pinned { "Unpin" } else { "Keep open" }) {
            self.isl.stay = !pinned;
            self.isl.pinned = true;
            self.watch_clicks();
        }
        if button(ui, 3, icons::NOTE, false, "New note (Ctrl+Alt+N)") {
            self.note_open(false);
            self.collapse();
        }

        // Battery and headphones.
        let phones = self.dev.headphones().cloned();
        let text = if self.power.has_battery { format!("{}%", self.power.percent) } else { String::new() };
        let glyph = phones.as_ref().map(|d| d.glyph()).unwrap_or(if self.power.has_battery { self.power.glyph() } else { icons::BLUETOOTH });
        let tw = if text.is_empty() { 0.0 } else { ui.g.width(&text, font(11.0, 600)) + 5.0 };
        let r = rect(rx + 13.0 - (32.0 + tw), cy - 15.0, 30.0 + tw, 30.0);
        if r.x > total + 2.0 {
            let on = self.isl.tab == Tab::Devices;
            let resp = ui.zone(id("status", 0), r);
            ui.g.capsule(r, if on { ink::SELECTED } else if resp.hover { ink::FILL_HOVER } else { ink::WELL });
            let low = self.power.has_battery && self.power.percent <= 20 && !self.power.plugged;
            let tint = if low { ink::RED } else if on { ink::PRIMARY } else { ink::SECONDARY };
            ui.g.icon(glyph, r.x + 15.0, cy, 14.0, tint);
            ui.g.text(&text, rect(r.x + 26.0, r.y, tw, 29.0), font(11.0, 600), tint, Align::Left);
            ui.tip(r, resp, "Devices and battery");
            if resp.clicked {
                let to = if on { self.left_tab() } else { Tab::Devices };
                self.select(to);
            }
        }
    }

    fn tab_dot(&self, t: Tab) -> Option<Color> {
        match t {
            Tab::Focus => self.focus.on().then_some(ink::FOCUS),
            Tab::Shelf => (!self.shelf.files.is_empty()).then_some(ink::FOCUS),
            Tab::Drop => self.share.link.is_some().then_some(ink::DROP),
            Tab::Today if self.live.ringing => Some(ink::ALARM),
            Tab::Today => (!self.live.activities.is_empty() || self.set.alarm > 0.0).then_some(ink::FOCUS),
            Tab::Media => self.media.playing.then_some(self.media.accent),
            Tab::Tasks => (self.todo.open() > 0).then_some(ink::FOCUS),
            _ => None,
        }
    }

    // -- opening and closing --

    /// The tab the island was left on. Only a ringing alarm comes before it.
    pub fn left_tab(&self) -> Tab {
        if self.live.ringing {
            return Tab::Today;
        }
        let shown = |t: &Tab| (*t != Tab::Drop || self.set.drop) && (*t != Tab::Undo || self.set.undo);
        Tab::BAR.into_iter().filter(shown).find(|t| t.title() == self.set.last_tab).unwrap_or(Tab::Media)
    }

    /// Remembers the tab, unless it's one that opens from a button on the side.
    fn keep_tab(&mut self) {
        let t = self.isl.tab;
        if Tab::BAR.contains(&t) && self.set.last_tab != t.title() {
            self.set.last_tab = t.title().into();
            self.save_soon();
        }
    }

    pub fn select(&mut self, t: Tab) {
        if t == self.isl.tab {
            return;
        }
        self.isl.tab_way = if (t as i32) > self.isl.tab as i32 { 1.0 } else { -1.0 };
        self.isl.old_tab = Some((self.isl.tab, 0.0));
        self.isl.tab = t;
        self.isl.chose_tab = true;
        self.entry.typing = false;
        self.keep_tab();
        self.tab_shown();
        self.redraw(Kind::Island);
    }

    /// Things that only need to be fresh while they're looked at.
    fn tab_shown(&mut self) {
        if self.isl.tab == Tab::Devices {
            self.after(T::Devices, 0.05);
        }
        if self.isl.tab == Tab::Help {
            self.after(T::HelpSeen, 2.0);
        }
    }

    pub fn expand(&mut self, pinned: bool) {
        if self.isl.locked {
            return;
        }
        self.cancel(T::Expand);
        self.cancel(T::Collapse);
        if !self.isl.open {
            if !self.isl.chose_tab {
                self.isl.tab = match self.isl.peek {
                    Some(Peek::Device) => Tab::Devices,
                    Some(Peek::Activity) => Tab::Today,
                    Some(Peek::Shelf) => Tab::Shelf,
                    _ if !self.set.welcomed && !self.privacy.on => Tab::Help,
                    _ => self.left_tab(),
                };
            }
            self.isl.peek = None;
            self.live.visible = None;
            self.isl.open = true;
            if self.isl.tab != Tab::Help {
                self.tips_consider();
            }
            self.tab_shown();
        }
        self.isl.pinned |= pinned;
        self.watch_clicks();
        self.update_visibility();
        self.redraw(Kind::Island);
    }

    /// Opens on a tab and stays open, from a shortcut or a link.
    pub fn open_tab(&mut self, t: Tab) {
        self.isl.old_tab = None;
        self.isl.tab = t;
        self.isl.chose_tab = true;
        self.keep_tab();
        self.expand(true);
        self.tab_shown();
    }

    pub fn collapse(&mut self) {
        self.cancel(T::Expand);
        self.cancel(T::Collapse);
        if !self.isl.open {
            return;
        }
        self.isl.open = false;
        self.entry.typing = false;
        self.mixer = Default::default();
        self.isl.pinned = false;
        self.isl.stay = false;
        self.isl.chose_tab = false;
        self.isl.old_tab = None;
        self.tips.current = None;
        self.isl.calm_until = Instant::now() + Duration::from_millis(500);
        self.watch_clicks();
        self.give_back_keyboard();
        self.update_visibility();
        self.redraw(Kind::Island);
    }

    pub fn toggle(&mut self) {
        if self.isl.open {
            return self.collapse();
        }
        let t = if !self.set.welcomed { Tab::Help } else { self.left_tab() };
        self.open_tab(t);
        self.take_keyboard();
    }

    pub fn expand_from_hover(&mut self) {
        if self.isl.inside {
            self.expand(false);
        }
    }
    pub fn collapse_from_hover(&mut self) {
        if !self.isl.inside && !self.isl.pinned && !self.isl.stay && self.isl.drag.is_none() && !self.modal {
            self.collapse();
        }
    }

    /// Springs start from the island's new place after its window moved, so it doesn't jump.
    pub fn island_shifted(&mut self, by: (f32, f32)) {
        self.isl.dx.x -= by.0;
        self.isl.top.x -= by.1;
    }

    /// The pointer came onto the island or left it.
    pub fn pointer(&mut self, inside: bool) {
        if self.isl.grab.is_some() {
            return;
        }
        if inside == self.isl.inside {
            return;
        }
        let tucked = self.tucked(self.compact_kind());
        self.isl.inside = inside;
        // A peek with buttons waits for them to be used, and doesn't turn into the full card.
        let caught = self.isl.peek == Some(Peek::Caught);
        if !self.isl.open && (caught || self.live.visible.as_ref().is_some_and(|n| n.window != 0 || n.kind == "alarm")) {
            let t = if caught { T::Peek } else { T::Notice };
            if inside {
                self.cancel(t);
            } else {
                self.after(t, 1.5);
            }
            return self.redraw(Kind::Island);
        }
        if inside {
            self.cancel(T::Collapse);
            if self.set.hover_open && !self.isl.open && Instant::now() > self.isl.calm_until {
                // A little slower than on a Mac: here it sits above title bars people click.
                let wait = if tucked {
                    0.3
                } else if self.island_mode() == Mode::Peek {
                    0.06
                } else {
                    0.16
                };
                self.after(T::Expand, wait);
            }
        } else {
            self.cancel(T::Expand);
            if self.isl.open && !self.isl.pinned && !self.modal {
                self.after(T::Collapse, 0.32);
            }
        }
        self.redraw(Kind::Island);
    }

    pub fn island_clicked_empty(&mut self) {
        if !self.isl.open || self.isl.inside {
            self.expand(true);
        } else if !self.isl.stay {
            self.collapse();
        }
    }

    /// Two-finger swipes and the wheel over the island.
    pub fn island_wheel(&mut self, dx: f32, dy: f32) {
        self.after(T::WheelRest, 0.25);
        let scrolls = matches!(self.isl.tab, Tab::Undo | Tab::Shelf | Tab::Today | Tab::Devices | Tab::Drop | Tab::Tasks | Tab::Spaces) || self.mixer.open;
        if !self.set.gestures || self.isl.wheel_used || (self.isl.open && scrolls) {
            return;
        }
        self.isl.wheel.0 += dx;
        self.isl.wheel.1 += dy;
        let (x, y) = self.isl.wheel;
        if x.abs() > y.abs() * 1.4 && self.media.active {
            let pull = -x;
            self.isl.nudge.to = pull * 18.0 / (18.0 + pull.abs() * 0.35);
            if x.abs() > 80.0 {
                self.isl.wheel_used = true;
                self.isl.nudge.to = 0.0;
                self.tip_used("swipe");
                self.media_skip(x > 0.0);
            }
            self.redraw(Kind::Island);
        } else if y.abs() > 50.0 && y.abs() > x.abs() * 1.4 {
            self.isl.wheel_used = true;
            if y < 0.0 {
                self.expand(true);
            } else {
                self.collapse();
            }
        }
    }

    pub fn hud(&mut self, kind: Hud, value: f32, charging: bool) {
        if self.isl.open || (self.privacy.on && kind != Hud::Mic) {
            return;
        }
        self.isl.hud = Some(kind);
        self.isl.hud_value = value;
        self.isl.hud_charging = charging;
        self.after(T::Hud, if kind == Hud::Battery { 2.6 } else { 1.6 });
        self.redraw(Kind::Island);
    }

    pub fn peek(&mut self, kind: Peek, secs: f32) {
        if self.isl.open || self.isl.inside || (self.privacy.on && kind != Peek::Privacy) {
            return;
        }
        self.isl.peek = Some(kind);
        self.after(T::Peek, secs);
        self.redraw(Kind::Island);
    }

    /// After each picture: decide what has to keep ticking.
    pub fn after_island_draw(&mut self) {
        let Some(p) = self.panes.get(&Kind::Island) else { return };
        let waves = !p.ui.waves.is_empty() && !p.ui.animating && !self.isl.hidden;
        if waves && !self.waiting(T::Wave) {
            self.after(T::Wave, crate::app::WAVE);
        }
        self.media_schedule();
        if self.set.idle_clock && !self.isl.hidden && self.compact_kind() == Compact::Idle {
            self.after(T::Clock, 60.0 - (sys::now() % 60.0) as f32 + 0.05);
        } else {
            self.cancel(T::Clock);
        }
    }

    pub fn set_island_hidden(&mut self, hidden: bool) {
        self.isl.hidden = hidden;
    }
}
