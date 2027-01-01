//! Alerts from `prun`, the small helper that runs a command and says when it's done,
//! and from Claude Code hooks. They arrive as a window message, so nothing listens on a port.

use serde::Deserialize;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindow, SetForegroundWindow, ShowWindowAsync, SW_RESTORE};

use crate::app::{App, Kind};
use crate::live::Activity;
use crate::sys;

#[derive(Deserialize, Default, Debug)]
#[serde(default)]
pub struct Alert {
    /// "start", "end", "needs" or "say"
    pub what: String,
    pub id: String,
    pub title: String,
    pub detail: String,
    pub ok: bool,
    /// The terminal it came from, to go back to.
    pub window: i64,
}

fn alive(window: i64) -> Option<HWND> {
    let h = HWND(window as isize as *mut _);
    (window != 0 && unsafe { IsWindow(Some(h)) }.as_bool()).then_some(h)
}

impl App {
    pub fn alert(&mut self, json: &str) {
        let Ok(a) = serde_json::from_str::<Alert>(json) else { return };
        if !self.set.task_alerts {
            return;
        }
        if a.what == "start" {
            let act = Activity { id: a.id, app: "Running".into(), title: a.title, detail: sys::clock(sys::now()), progress: None, updated: sys::now() };
            return self.activity(act);
        }
        self.live.activities.retain(|x| x.id != a.id);
        let kind = match (a.what.as_str(), a.ok) {
            ("needs", _) => "needs",
            ("end", false) => "failed",
            _ => "done",
        };
        let window = alive(a.window);
        if window.is_some_and(|h| h == unsafe { GetForegroundWindow() }) && a.what != "say" {
            // They're looking at it. Just keep it in the list.
            self.remember(&a.title, &a.detail, kind);
        } else {
            self.notice(&a.title, &a.detail, kind);
            if let Some(n) = self.live.notices.first_mut() {
                n.window = window.map_or(0, |_| a.window);
            }
            self.live.visible = self.live.visible.take().and(self.live.notices.first().cloned());
        }
        self.redraw(Kind::Island);
    }

    /// Goes to the window an alert came from.
    pub fn go_to(&mut self, window: i64) {
        self.live.visible = None;
        self.collapse();
        self.later(move || unsafe {
            if let Some(h) = alive(window) {
                if IsIconic(h).as_bool() {
                    let _ = ShowWindowAsync(h, SW_RESTORE);
                }
                let _ = SetForegroundWindow(h);
            }
        });
    }
}
