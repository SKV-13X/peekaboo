//! A small to-do list. The first open task can sit in the island while you work on it.

use serde::{Deserialize, Serialize};

use crate::app::{App, Kind, T};
use crate::entry::Field;
use crate::gfx::*;
use crate::ui::*;
use crate::{icons, sys};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Task {
    pub id: u64,
    pub text: String,
    /// When it was ticked off.
    #[serde(default)]
    pub done: Option<f64>,
}

#[derive(Default)]
pub struct Todo {
    /// In the order they're shown: open ones first.
    pub list: Vec<Task>,
}

const ROW: f32 = 34.0;
const MOST: usize = 200;

fn file() -> std::path::PathBuf {
    sys::data_dir().join("tasks.json")
}

impl Todo {
    pub fn load() -> Todo {
        Todo { list: std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() }
    }
    pub fn current(&self) -> Option<&Task> {
        self.list.iter().find(|t| t.done.is_none())
    }
    pub fn open(&self) -> usize {
        self.list.iter().filter(|t| t.done.is_none()).count()
    }

    fn add(&mut self, text: &str) -> bool {
        let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
        if text.is_empty() || self.list.len() >= MOST {
            return false;
        }
        let id = self.list.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        let at = self.open();
        self.list.insert(at, Task { id, text, done: None });
        true
    }

    fn tick(&mut self, id: u64) {
        let Some(i) = self.list.iter().position(|t| t.id == id) else { return };
        let mut t = self.list.remove(i);
        t.done = if t.done.is_some() { None } else { Some(sys::now()) };
        let at = self.open();
        self.list.insert(at, t);
    }

    fn first(&mut self, id: u64) {
        if let Some(i) = self.list.iter().position(|t| t.id == id) {
            let t = self.list.remove(i);
            self.list.insert(0, t);
        }
    }

    /// Ticked tasks go after a day.
    fn tidy(&mut self) {
        let old = sys::now() - 86400.0;
        self.list.retain(|t| t.done.is_none_or(|d| d > old));
    }
}

impl App {
    fn todo_changed(&mut self) {
        self.after(T::Todo, 0.5);
        self.redraw(Kind::Island);
    }

    pub fn todo_save(&mut self) {
        self.todo.tidy();
        self.cancel(T::Todo);
        if let Ok(b) = serde_json::to_vec_pretty(&self.todo.list) {
            let _ = sys::write_safely(&file(), &b);
        }
    }

    pub fn todo_add(&mut self, text: &str) {
        if self.todo.add(text) {
            self.todo_changed();
        }
    }

    pub fn todo_height(&self) -> f32 {
        44.0 + if self.todo.list.is_empty() { 46.0 } else { self.todo.list.len().min(5) as f32 * ROW }
    }

    pub fn todo_draw(&mut self, ui: &mut Ui, w: f32, h: f32) {
        self.entry_draw(ui, rect(0.0, 0.0, w, 34.0), Field::Task, icons::PLUS, "Add a task, then press Enter");
        if self.todo.list.is_empty() {
            let r = rect(0.0, 48.0, w, 20.0);
            ui.g.text("Nothing to do yet. Tick a task when it's done, or move one to the top.", r, font(12.0, 400), ink::SECONDARY, Align::Center);
            return;
        }
        let list = self.todo.list.clone();
        let mut act: Option<(u64, u8)> = None;
        ui.scroll(id("todo", 0), rect(0.0, 44.0, w, h - 44.0), false, |ui, seen| {
            for (i, t) in list.iter().enumerate() {
                let r = rect(0.0, i as f32 * ROW, w - 6.0, ROW - 2.0);
                if r.bottom() < seen.y || r.y > seen.bottom() {
                    continue;
                }
                let k = t.id as usize;
                let resp = ui.zone(id("td", k), r);
                let over = ui.over(r);
                let hot = ui.ease(id("td", k), if over { 1.0 } else { 0.0 }, 0.14);
                ui.g.fill_round(r, 10.0, ink::FILL.alpha(hot));
                let done = t.done.is_some();
                let c = (18.0, r.cy());
                if done {
                    ui.g.circle(c.0, c.1, 8.5, ink::FOCUS);
                    ui.g.icon(icons::CHECK, c.0, c.1, 10.0, Color::BLACK);
                } else {
                    ui.g.ring(c, 17.0, 1.6, 0.0, ink::FOCUS, if resp.hover { ink::FOCUS } else { Color::white(0.4) });
                }
                let f = font(13.0, if i == 0 && !done { 600 } else { 400 });
                let tw = r.w - 40.0 - if over { 60.0 } else { 8.0 };
                let tint = if done { ink::QUATERNARY } else { ink::PRIMARY };
                ui.g.text(&t.text, rect(38.0, r.y, tw, r.h - 1.0), f, tint, Align::Left);
                if done {
                    let l = ui.g.width(&t.text, f).min(tw);
                    ui.g.fill(rect(38.0, r.cy() + 0.5, l, 1.0), ink::QUATERNARY);
                }
                if resp.clicked {
                    act = Some((t.id, 0));
                }
                // Drawn all the time, so their places are known when the pointer arrives.
                ui.fade(hot, |ui| {
                    if ui.icon_button(id("td-x", k), (r.right() - 14.0, c.1), 22.0, icons::CLOSE, 8.0, ink::SECONDARY, false, "Delete") {
                        act = Some((t.id, 2));
                    }
                    if !done && i > 0 && ui.icon_button(id("td-1", k), (r.right() - 38.0, c.1), 22.0, icons::UP, 11.0, ink::SECONDARY, false, "Do this first") {
                        act = Some((t.id, 1));
                    }
                });
            }
            list.len() as f32 * ROW
        });
        if let Some((id, what)) = act {
            match what {
                0 => self.todo.tick(id),
                1 => self.todo.first(id),
                _ => self.todo.list.retain(|t| t.id != id),
            }
            self.todo_changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_and_ticking() {
        let mut t = Todo::default();
        assert!(!t.add("   "));
        for s in ["a", " b  c ", "d"] {
            assert!(t.add(s));
        }
        let texts = |t: &Todo| t.list.iter().map(|x| x.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&t), ["a", "b c", "d"]);
        t.tick(1);
        assert_eq!((texts(&t), t.current().unwrap().text.as_str()), (vec!["b c".into(), "d".into(), "a".into()], "b c"));
        t.first(3);
        assert_eq!(t.current().unwrap().text, "d");
        t.add("e");
        assert_eq!(texts(&t), ["d", "b c", "e", "a"]);
        t.tick(1);
        assert_eq!(t.open(), 4);
        t.list[0].done = Some(1.0);
        t.tidy();
        assert_eq!(t.list.len(), 3);
    }
}
