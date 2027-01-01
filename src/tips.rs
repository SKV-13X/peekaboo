//! One quiet line under what you're doing, at most once a day, never for something
//! you already use, and never more than twice each.

use crate::app::App;
use crate::{icons, sys};

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Tip {
    pub id: &'static str,
    pub glyph: char,
    pub text: &'static str,
}

const ALL: [Tip; 5] = [
    Tip { id: "clipboard", glyph: icons::COPY, text: "Ctrl+Alt+V shows everything you copied" },
    Tip { id: "note", glyph: icons::NOTE, text: "Ctrl+Alt+N opens a floating note over any window" },
    Tip { id: "undo", glyph: icons::UNDO, text: "Ctrl+Alt+Z brings back the last thing you closed or moved" },
    Tip { id: "swipe", glyph: icons::SWIPE_X, text: "Swipe sideways here with two fingers to change song" },
    Tip { id: "drop", glyph: icons::SEND, text: "Drag a file up here to send it to your phone or another PC" },
];

#[derive(Default)]
pub struct Tips {
    pub current: Option<Tip>,
}

impl App {
    pub fn tips_consider(&mut self) {
        if !self.set.tips || self.privacy.on || !self.set.welcomed || sys::now() - self.set.tip_last < 86400.0 {
            return;
        }
        let copies = self.clip.recent(300.0);
        let fits = |id: &str| match id {
            "clipboard" | "note" => copies >= 3,
            "undo" => self.set.undo && !self.rec.actions.is_empty(),
            "swipe" => self.set.gestures && self.media.playing,
            "drop" => self.set.drop,
            _ => false,
        };
        let tip = ALL.into_iter().find(|t| {
            fits(t.id) && !self.set.tips_used.contains_key(t.id) && self.set.tips_shown.get(t.id).copied().unwrap_or(0) < 2
        });
        if let Some(t) = tip {
            self.set.tip_last = sys::now();
            *self.set.tips_shown.entry(t.id.into()).or_default() += 1;
            self.tips.current = Some(t);
            self.save_soon();
        }
    }

    /// Stops teaching something once it has been used.
    pub fn tip_used(&mut self, id: &str) {
        if self.set.tips_used.insert(id.into(), true).is_none() {
            self.save_soon();
        }
        if self.tips.current.is_some_and(|t| t.id == id) {
            self.tips.current = None;
        }
    }

    /// The shortcuts card stayed open long enough to be read.
    pub fn welcome_seen(&mut self) {
        if self.isl.open && self.isl.tab == crate::island::Tab::Help && !self.set.welcomed {
            self.set.welcomed = true;
            self.save_soon();
        }
    }
}
