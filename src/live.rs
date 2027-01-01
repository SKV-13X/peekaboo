//! Alerts, the alarm, live activities, and `peekaboo://` links from other programs.

use windows::Win32::Foundation::SYSTEMTIME;

use crate::app::{App, Kind, T};
use crate::gfx::{ink, Color};
use crate::island::{Peek, Tab};
use crate::{icons, sys};

#[derive(Clone)]
pub struct Notice {
    pub title: String,
    pub detail: String,
    pub kind: String,
    pub at: f64,
    /// The window it came from, or 0.
    pub window: i64,
}

impl Notice {
    pub fn look(&self) -> (char, Color) {
        match self.kind.as_str() {
            "alarm" => (icons::BELL, ink::ALARM),
            "focus" => (icons::CHECK, ink::FOCUS),
            "calendar" => (icons::CALENDAR, Color(1.0, 0.45, 0.42, 1.0)),
            "battery" => (icons::battery(20, false), ink::RED),
            "undo" => (icons::UNDO, ink::PRIMARY),
            "clipboard" => (icons::COPY, ink::PRIMARY),
            "drop" => (icons::SEND, ink::DROP),
            "download" => (icons::DOWNLOAD, ink::DROP),
            "shot" => (icons::PHOTO, ink::DROP),
            "done" => (icons::CHECK, ink::FOCUS),
            "failed" => (icons::CLOSE, ink::RED),
            "needs" => (icons::BELL, ink::ALARM),
            "mic" => (icons::MIC_OFF, ink::RED),
            "space" => (icons::SPACES, ink::FOCUS),
            _ => (icons::BELL, ink::PRIMARY),
        }
    }
}

/// Something under way in another program, sent with `peekaboo://activity`.
#[derive(Clone)]
pub struct Activity {
    pub id: String,
    pub app: String,
    pub title: String,
    pub detail: String,
    pub progress: Option<f32>,
    pub updated: f64,
}

impl Activity {
    pub fn value(&self) -> String {
        match self.progress {
            Some(p) => format!("{}%", (p * 100.0).round()),
            None => Some(&self.detail).filter(|d| d.chars().count() <= 8).cloned().unwrap_or_default(),
        }
    }
}

pub struct Live {
    /// Newest first.
    pub notices: Vec<Notice>,
    pub visible: Option<Notice>,
    pub activities: Vec<Activity>,
    pub ringing: bool,
    rang_at: f64,
    /// The alarm time being picked, in minutes after midnight.
    pick: i32,
}

impl Default for Live {
    fn default() -> Self {
        // Half an hour from now, on a five-minute mark.
        let t = sys::local(sys::now() + 1800.0, None);
        let pick = (t.wHour as i32 * 60 + t.wMinute as i32) / 5 * 5;
        Live { notices: Vec::new(), visible: None, activities: Vec::new(), ringing: false, rang_at: 0.0, pick }
    }
}

impl Live {
    pub fn shift_alarm(&mut self, by: i32) {
        // The buttons land on quarter hours.
        let from = if by.abs() == 15 && self.pick % 15 != 0 {
            if by > 0 { self.pick / 15 * 15 } else { self.pick / 15 * 15 + 15 }
        } else {
            self.pick
        };
        self.pick = (from + by).rem_euclid(1440);
    }
    pub fn alarm_label(&self) -> String {
        let t = SYSTEMTIME { wYear: 2026, wMonth: 1, wDay: 1, wHour: (self.pick / 60) as u16, wMinute: (self.pick % 60) as u16, ..Default::default() };
        sys::clock_st(&t)
    }
}

/// The next time a clock here shows this many minutes after midnight.
fn next_at(minutes: i32, now: f64) -> f64 {
    let mut t = sys::local(now, None);
    (t.wHour, t.wMinute, t.wSecond, t.wMilliseconds) = ((minutes / 60) as u16, (minutes % 60) as u16, 0, 0);
    let at = sys::moment(&t, None);
    if at > now {
        return at;
    }
    let mut t = sys::local(at + 86400.0 + 3600.0, None); // an hour of slack for clock changes
    (t.wHour, t.wMinute, t.wSecond, t.wMilliseconds) = ((minutes / 60) as u16, (minutes % 60) as u16, 0, 0);
    sys::moment(&t, None)
}

fn cut(s: &str, n: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(n).collect()
}

impl App {
    /// Adds to the list in Today without showing it.
    pub fn remember(&mut self, title: &str, detail: &str, kind: &str) -> Notice {
        let n = Notice { title: cut(title, 100), detail: cut(detail, 240), kind: kind.into(), at: sys::now(), window: 0 };
        self.live.notices.insert(0, n.clone());
        self.live.notices.truncate(12);
        n
    }

    pub fn notice(&mut self, title: &str, detail: &str, kind: &str) {
        let n = self.remember(title, detail, kind);
        if !self.privacy.on && !self.isl.open {
            self.live.visible = Some(n);
            self.after(T::Notice, if kind == "alarm" { 12.0 } else { 5.0 });
        }
        self.redraw(Kind::Island);
    }

    // -- alarm --

    pub fn alarm_set_clock(&mut self) {
        self.alarm_set(next_at(self.live.pick, sys::now()));
    }
    fn alarm_set(&mut self, at: f64) {
        self.set.alarm = at;
        self.live.ringing = false;
        self.save_soon();
        self.alarm_due();
        self.redraw(Kind::Island);
    }
    pub fn alarm_snooze(&mut self) {
        self.alarm_stop();
        self.alarm_set(sys::now() + 300.0);
    }
    pub fn alarm_stop(&mut self) {
        self.set.alarm = 0.0;
        self.live.ringing = false;
        self.save_soon();
        self.cancel(T::Alarm);
        self.cancel(T::AlarmSound);
        if self.live.visible.as_ref().is_some_and(|n| n.kind == "alarm") {
            self.live.visible = None;
        }
        self.redraw(Kind::Island);
    }

    /// Rings if it's time, otherwise waits for it.
    pub fn alarm_due(&mut self) {
        if self.set.alarm <= 0.0 {
            return;
        }
        let left = self.set.alarm - sys::now();
        if left > 0.0 {
            return self.after(T::Alarm, left as f32 + 0.02);
        }
        self.set.alarm = 0.0;
        self.save_soon();
        if left < -3600.0 {
            // The PC was off when it should have rung.
            return self.notice("Missed alarm", "The PC was off or asleep.", "alarm");
        }
        self.live.ringing = true;
        self.live.rang_at = sys::now();
        self.notice("Alarm", "Stop it, or open Today to snooze.", "alarm");
        self.alarm_sound();
    }

    pub fn alarm_sound(&mut self) {
        if self.live.ringing && sys::now() - self.live.rang_at < 120.0 {
            sys::sound("Alarm01.wav");
            self.after(T::AlarmSound, 8.0);
        }
    }

    // -- activities --

    pub fn activity(&mut self, a: Activity) {
        match self.live.activities.iter_mut().find(|x| x.id == a.id) {
            Some(x) => *x = a,
            None => {
                self.live.activities.insert(0, a);
                self.live.activities.truncate(8);
                self.peek(Peek::Activity, 3.6);
            }
        }
        self.activities_expire();
    }

    /// Drops the ones nobody has updated for two hours.
    pub fn activities_expire(&mut self) {
        let old = sys::now() - 7200.0;
        self.live.activities.retain(|a| a.updated > old);
        if let Some(first) = self.live.activities.iter().map(|a| a.updated).reduce(f64::min) {
            self.after(T::Activities, (first - old) as f32 + 1.0);
        }
        self.redraw(Kind::Island);
    }

    // -- links --

    /// `peekaboo://…`. Any web page can offer one, so they only open things. Posting alerts,
    /// activities and notes has to be allowed in Settings first.
    pub fn open_uri(&mut self, uri: &str) {
        let Some((what, q)) = parse_uri(uri) else {
            return self.open_tab(self.left_tab());
        };
        let get = |k: &str| q.iter().find(|x| x.0 == k).map(|x| x.1.as_str()).filter(|v| !v.is_empty());
        let allowed = self.set.allow_links;
        match what.as_str() {
            "timer" | "focus" => self.open_tab(Tab::Focus),
            "today" => self.open_tab(Tab::Today),
            "tasks" => self.open_tab(Tab::Tasks),
            "workspaces" => self.open_tab(Tab::Spaces),
            "shelf" => self.open_tab(Tab::Shelf),
            "clipboard" => self.clip_toggle(),
            "settings" => self.open_settings(0),
            "undo" => self.open_tab(Tab::Undo),
            "privacy" => self.privacy_toggle(),
            "note" => match get("text").filter(|_| allowed) {
                Some(t) => self.note_add(&t.chars().take(20_000).collect::<String>()),
                None => self.note_open(true),
            },
            "drop" => {
                // Network paths are left out: just looking at one signs in to that server.
                let files: Vec<String> = q
                    .iter()
                    .filter(|x| x.0 == "path" && !x.1.starts_with(['\\', '/']) && std::path::Path::new(&x.1).exists())
                    .map(|x| x.1.replace('/', "\\"))
                    .collect();
                if !files.is_empty() {
                    self.share_stage(files);
                }
                self.open_tab(Tab::Drop);
            }
            #[cfg(debug_assertions)]
            "debug" => self.debug(&q),
            "notify" if allowed => {
                if let Some(t) = get("title") {
                    let (t, b) = (t.to_string(), get("body").unwrap_or_default().to_string());
                    self.notice(&t, &b, "");
                }
            }
            "activity" if allowed => {
                let id = get("id").or(get("app")).unwrap_or("link").to_string();
                if get("end") == Some("1") {
                    self.live.activities.retain(|a| a.id != id);
                    return self.redraw(Kind::Island);
                }
                if let Some(t) = get("title") {
                    let a = Activity {
                        id,
                        app: cut(get("app").unwrap_or("Activity"), 40),
                        title: cut(t, 80),
                        detail: cut(get("detail").unwrap_or_default(), 60),
                        progress: get("progress").and_then(|p| p.parse::<f32>().ok()).filter(|p| p.is_finite()).map(|p| p.clamp(0.0, 1.0)),
                        updated: sys::now(),
                    };
                    self.activity(a);
                }
            }
            _ => {}
        }
    }
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// "peekaboo://notify?title=Hi" → ("notify", [("title", "Hi")])
fn parse_uri(uri: &str) -> Option<(String, Vec<(String, String)>)> {
    const SCHEME: &str = "peekaboo://";
    let uri = uri.trim();
    let rest = uri.get(..SCHEME.len()).filter(|p| p.eq_ignore_ascii_case(SCHEME)).map(|_| &uri[SCHEME.len()..])?;
    let (what, query) = rest.split_once('?').unwrap_or((rest, ""));
    let what = what.trim_matches('/').to_ascii_lowercase();
    if what.is_empty() {
        return None;
    }
    let q = query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .take(200)
        .map(|(k, v)| (k.to_ascii_lowercase(), decode(v)))
        .collect();
    Some((what, q))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let (w, q) = parse_uri("peekaboo://notify?title=Build%20done&body=a+b%E2%9C%93&x=100%").unwrap();
        assert_eq!(w, "notify");
        assert_eq!(q[0], ("title".into(), "Build done".into()));
        assert_eq!(q[1].1, "a b✓");
        assert_eq!(q[2].1, "100%");
        assert_eq!(parse_uri("peekaboo://timer/").unwrap().0, "timer");
        assert!(parse_uri("peekaboo://").is_none());
        assert!(parse_uri("https://x").is_none());
        assert_eq!(decode("%4"), "%4");
        assert_eq!(decode("%41"), "A");
    }

    #[test]
    fn next_alarm_is_within_a_day() {
        let now = sys::now();
        for m in [0, 1, 420, 1439] {
            let at = next_at(m, now);
            assert!(at > now && at - now <= 90_000.0);
            let t = sys::local(at, None);
            assert_eq!(t.wHour as i32 * 60 + t.wMinute as i32, m);
        }
    }

    #[test]
    fn alarm_buttons_land_on_quarters() {
        let mut l = Live { pick: 425, ..Default::default() };
        l.shift_alarm(15);
        assert_eq!(l.pick, 435);
        l.pick = 425;
        l.shift_alarm(-15);
        assert_eq!(l.pick, 420);
        l.pick = 0;
        l.shift_alarm(-15);
        assert_eq!(l.pick, 1425);
        l.shift_alarm(1);
        assert_eq!(l.pick, 1426);
    }
}
