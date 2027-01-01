//! One line of typing inside the island. It takes the keyboard only after a click or a shortcut.

use crate::app::{App, Kind};
use crate::gfx::*;
use crate::ui::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Field {
    Task,
    Space,
    /// A new name for this workspace.
    Rename(u64),
}

impl Field {
    fn key(self) -> usize {
        match self {
            Field::Task => 0,
            Field::Space => 1,
            Field::Rename(id) => 2 + id as usize,
        }
    }
    fn button(self) -> &'static str {
        match self {
            Field::Task => "Add",
            Field::Space => "",
            Field::Rename(_) => "Save",
        }
    }
}

#[derive(Default)]
pub struct Entry {
    pub on: Option<Field>,
    /// What's typed so far. Kept if the island closes before Enter.
    pub text: String,
    pub typing: bool,
    /// All of it is selected, so typing replaces it.
    pub selected: bool,
}

impl App {
    pub fn entry_start(&mut self, f: Field) {
        if self.entry.on != Some(f) {
            self.entry = Entry { on: Some(f), ..Default::default() };
        }
        self.entry.typing = true;
        // The pointer may wander off while typing. A click elsewhere still closes the card.
        self.isl.pinned = true;
        self.watch_clicks();
        self.take_keyboard();
        self.redraw(Kind::Island);
    }

    pub fn entry_draw(&mut self, ui: &mut Ui, r: Rect, f: Field, glyph: char, hint: &str) {
        let resp = ui.zone(id("entry", f.key()), r);
        let on = self.entry.on == Some(f) && self.entry.typing;
        ui.g.fill_round(r, 11.0, if on || resp.hover { ink::FILL_HOVER } else { ink::WELL });
        if on {
            ui.g.stroke_round(r, 11.0, 1.2, ink::FOCUS.alpha(0.7));
        }
        ui.g.icon(glyph, r.x + 18.0, r.cy(), 12.0, if on { ink::FOCUS } else { ink::SECONDARY });
        let ft = font(13.0, 400);
        let text = if self.entry.on == Some(f) { self.entry.text.as_str() } else { "" };
        let label = f.button();
        let add = !label.is_empty() && !text.trim().is_empty();
        let bw = if add { ui.chip_width(label) + 4.0 } else { 0.0 };
        let line = rect(r.x + 38.0, r.y, r.w - 50.0 - bw, r.h);
        // Long text slides left, so the end stays in view.
        let tw = ui.g.width(text, ft);
        let slide = (tw - line.w + 4.0).max(0.0);
        ui.clip(line, |ui| {
            if on && self.entry.selected && !text.is_empty() {
                ui.g.fill_round(rect(line.x - slide - 2.0, line.cy() - 10.0, tw + 4.0, 20.0), 4.0, ink::FOCUS.alpha(0.35));
            }
            if text.is_empty() {
                ui.g.text(hint, line, ft, ink::TERTIARY, Align::Left);
            } else {
                ui.g.text(text, rect(line.x - slide, line.y, tw + 4.0, line.h - 1.0), ft, ink::PRIMARY, Align::Left);
            }
            if on && (!self.entry.selected || text.is_empty()) {
                ui.g.fill(rect(line.x + tw - slide + 0.5, line.cy() - 8.5, 1.3, 17.0), ink::FOCUS);
            }
        });
        if add && ui.chip(id("entry-add", 0), r.right() - bw, r.cy(), label, Look::Main(ink::FOCUS)) {
            self.entry_enter();
            if f == Field::Task {
                self.entry_start(f); // ready for the next one
            }
            return;
        }
        if resp.clicked {
            self.entry_start(f);
            self.entry.selected = false;
        }
    }

    fn entry_enter(&mut self) {
        let text = std::mem::take(&mut self.entry.text);
        match self.entry.on {
            Some(Field::Task) => self.todo_add(&text),
            Some(Field::Space) => self.space_save(&text),
            Some(Field::Rename(id)) => {
                self.space_rename(id, &text);
                self.entry = Entry::default();
            }
            None => {}
        }
    }

    /// A typed character. Returns false if nothing is being typed.
    pub fn entry_char(&mut self, c: char) -> bool {
        if self.entry.on.is_none() || !self.entry.typing {
            return false;
        }
        if c == '\u{1}' {
            self.entry.selected = true; // Ctrl+A
            self.redraw(Kind::Island);
            return true;
        }
        // Typing, pasting or deleting replaces what's selected. Enter keeps it.
        if c != '\r' && std::mem::take(&mut self.entry.selected) {
            self.entry.text.clear();
        }
        match c {
            '\u{7f}' => {
                // Ctrl+Backspace takes a whole word.
                let t = self.entry.text.trim_end();
                let cut = t.rfind(' ').map_or(0, |i| i + 1);
                self.entry.text.truncate(cut);
            }
            '\u{8}' => {
                self.entry.text.pop();
            }
            '\r' => self.entry_enter(),
            '\u{16}' => {
                if let Some(s) = crate::clipboard::text_now() {
                    let room = 200usize.saturating_sub(self.entry.text.chars().count());
                    self.entry.text.extend(s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(room));
                }
            }
            c if !c.is_control() && self.entry.text.chars().count() < 200 => self.entry.text.push(c),
            _ => return false,
        }
        self.redraw(Kind::Island);
        true
    }
}
