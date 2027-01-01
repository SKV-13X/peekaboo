//! The focus timer. It wakes once a second only while its time can be seen.

use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};

use crate::app::{App, Kind, T};
use crate::island::Tab;
use crate::settings::Settings;
use crate::sys;

pub struct Focus {
    pub end: f64,
    paused_left: f64,
    pub total: f64,
    pub completed: bool,
    pub awake: bool,
    /// Minutes picked with − and +.
    pub custom: u32,
}

impl Focus {
    pub fn new(s: &Settings) -> Focus {
        Focus { end: s.focus_end, paused_left: s.focus_paused, total: s.focus_total, completed: false, awake: false, custom: 30 }
    }
    pub fn paused(&self) -> bool {
        self.paused_left > 0.0
    }
    pub fn running(&self) -> bool {
        self.end > 0.0 && !self.paused()
    }
    pub fn on(&self) -> bool {
        self.end > 0.0 || self.paused() || self.completed
    }
    pub fn remaining(&self) -> f64 {
        if self.paused() { self.paused_left } else { (self.end - sys::now()).max(0.0) }
    }
    pub fn progress(&self) -> f32 {
        if self.total > 0.0 { (1.0 - self.remaining() / self.total).clamp(0.0, 1.0) as f32 } else { 0.0 }
    }
    pub fn text(&self) -> String {
        if self.completed { "Done".into() } else { sys::duration(self.remaining().ceil()) }
    }
}

impl App {
    pub fn focus_start(&mut self, minutes: u32) {
        let total = minutes.clamp(1, 180) as f64 * 60.0;
        self.focus.total = total;
        self.focus.end = sys::now() + total;
        self.focus.paused_left = 0.0;
        self.focus.completed = false;
        self.focus_changed();
    }

    pub fn focus_pause(&mut self) {
        let f = &mut self.focus;
        if f.paused() {
            f.end = sys::now() + f.paused_left;
            f.paused_left = 0.0;
        } else if f.running() {
            f.paused_left = f.remaining().max(1.0);
            f.end = 0.0;
        }
        self.focus_changed();
    }

    pub fn focus_extend(&mut self) {
        let f = &mut self.focus;
        f.total += 300.0;
        if f.paused() {
            f.paused_left += 300.0;
        } else {
            f.end = f.end.max(sys::now()) + 300.0;
        }
        self.focus_changed();
    }

    pub fn focus_reset(&mut self) {
        let f = &mut self.focus;
        (f.end, f.paused_left, f.total, f.completed) = (0.0, 0.0, 0.0, false);
        self.focus_changed();
    }

    pub fn focus_awake(&mut self, on: bool) {
        self.focus.awake = on;
        self.focus_changed();
    }

    fn focus_changed(&mut self) {
        (self.set.focus_end, self.set.focus_paused, self.set.focus_total) = (self.focus.end, self.focus.paused_left, self.focus.total);
        self.save_soon();
        let keep = self.focus.awake && self.focus.running();
        unsafe {
            SetThreadExecutionState(if keep { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS });
        }
        self.focus_tick();
    }

    pub fn focus_tick(&mut self) {
        if self.focus.running() {
            let left = self.focus.remaining();
            if left <= 0.0 {
                self.focus.end = 0.0;
                self.focus.completed = true;
                self.notice("Focus session complete", "Nice work. Take a breath.", "focus");
                if !self.privacy.on {
                    sys::sound("Windows Notify Calendar.wav");
                }
                return self.focus_changed();
            }
            // On the second while it's visible, otherwise just now and then for the tray ring.
            let seen = !self.isl.hidden() || (self.isl.open && self.isl.tab == Tab::Focus);
            let wait = if seen { left.fract() + 0.005 } else { left.min(20.0) + 0.005 };
            self.after(T::Focus, wait.max(0.02) as f32);
        } else {
            self.cancel(T::Focus);
        }
        self.tray_refresh();
        self.redraw(Kind::Island);
    }
}
