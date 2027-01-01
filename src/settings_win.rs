//! The settings window: a list of pages on the left, grouped switches on the right.

use windows::core::PWSTR;
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};

use crate::app::{choice, App, Kind, T};
use crate::gfx::*;
use crate::settings::{Style, Tuck, REST, REST_H, REST_W};
use crate::ui::*;
use crate::{icons, sys};

pub const BACK: Color = Color(0.098, 0.098, 0.102, 1.0);
const W: f32 = 760.0;
const H: f32 = 580.0;
const SIDE: f32 = 196.0;

const PAGES: [(&str, char, Color); 10] = [
    ("General", icons::GEAR, Color(0.55, 0.57, 0.6, 1.0)),
    ("Island", icons::POINTER, Color(0.36, 0.72, 1.0, 1.0)),
    ("Now Playing", icons::MUSIC, Color(1.0, 0.45, 0.6, 1.0)),
    ("Today and alerts", icons::CALENDAR, Color(1.0, 0.45, 0.42, 1.0)),
    ("Clipboard and undo", icons::COPY, Color(1.0, 0.65, 0.3, 1.0)),
    ("Notes", icons::NOTE, Color(1.0, 0.83, 0.35, 1.0)),
    ("Devices and Drop", icons::SEND, Color(0.35, 0.85, 0.9, 1.0)),
    ("Privacy", icons::HIDDEN, Color(0.62, 0.58, 1.0, 1.0)),
    ("Work", icons::TASKS, Color(0.36, 0.86, 0.62, 1.0)),
    ("About", icons::INFO, Color(0.55, 0.57, 0.6, 1.0)),
];

#[derive(Default)]
pub struct Prefs {
    page: usize,
    at_login: bool,
    /// Shortcuts another app already uses.
    pub taken: Vec<usize>,
    /// Opening the island uses Ctrl+Alt+I, because another app has Ctrl+Alt+Space.
    pub moved: bool,
    message: Option<(String, bool)>,
}

/// The text on the clipboard, when a button asks for it.
fn pasted() -> Option<String> {
    unsafe {
        OpenClipboard(Some(crate::app::host())).ok()?;
        let s = GetClipboardData(13).ok().and_then(|h| {
            let g = windows::Win32::Foundation::HGLOBAL(h.0);
            let p = GlobalLock(g) as *mut u16;
            let s = (!p.is_null()).then(|| PWSTR(p).to_string().ok()).flatten();
            let _ = GlobalUnlock(g);
            s
        });
        let _ = CloseClipboard();
        s.map(|s| s.trim().chars().take(4096).collect())
    }
}

/// Places rows one under another inside rounded groups.
struct Page {
    y: f32,
    w: f32,
    n: usize,
    rows: usize,
}

const ROW: f32 = 46.0;

impl Page {
    fn title(&mut self, ui: &mut Ui, s: &str) {
        self.y += if self.y > 70.0 { 22.0 } else { 6.0 };
        ui.g.text(s, rect(4.0, self.y, self.w, 20.0), font(13.0, 600), ink::PRIMARY, Align::Left);
        self.y += 26.0;
        self.rows = 0;
    }

    fn row(&mut self, ui: &mut Ui, h: f32) -> Rect {
        let r = rect(0.0, self.y, self.w, h);
        // Rows sit a hair apart, like Windows' own settings.
        ui.g.fill_round(r, 7.0, Color::white(0.05));
        self.y += h + 3.0;
        self.n += 1;
        self.rows += 1;
        r
    }

    fn label(&self, ui: &mut Ui, r: Rect, a: &str, b: &str, right: f32, on: bool) {
        let w = r.w - 28.0 - right;
        let c = if on { ink::PRIMARY } else { ink::QUATERNARY };
        if b.is_empty() {
            ui.g.text(a, rect(r.x + 14.0, r.y, w, r.h - 1.0), font(13.0, 400), c, Align::Left);
        } else {
            ui.g.text(a, rect(r.x + 14.0, r.y + 7.0, w, 19.0), font(13.0, 400), c, Align::Left);
            ui.g.paragraph(b, rect(r.x + 14.0, r.y + 26.0, w, r.h - 28.0), font(11.5, 400), if on { ink::TERTIARY } else { ink::QUATERNARY }, Align::Left);
        }
    }

    fn tall(&self, ui: &mut Ui, b: &str, right: f32) -> f32 {
        if b.is_empty() {
            ROW - 4.0
        } else {
            (ui.g.paragraph_height(b, self.w - 28.0 - right, font(11.5, 400)) + 35.0).max(ROW + 6.0)
        }
    }

    /// A switch. Returns true if it was flipped.
    fn switch(&mut self, ui: &mut Ui, a: &str, b: &str, v: &mut bool, enabled: bool) -> bool {
        let h = self.tall(ui, b, 60.0);
        let r = self.row(ui, h);
        self.label(ui, r, a, b, 60.0, enabled);
        let hit = ui.switch(id("set-sw", self.n), r.right() - 14.0, r.cy(), *v, enabled);
        if hit {
            *v = !*v;
        }
        hit
    }

    fn choose(&mut self, ui: &mut Ui, a: &str, b: &str, options: &[&str], v: usize, wide: f32) -> Option<usize> {
        let h = self.tall(ui, b, wide + 14.0);
        let r = self.row(ui, h);
        self.label(ui, r, a, b, wide + 14.0, true);
        let s = rect(r.right() - 12.0 - wide, r.cy() - 14.0, wide, 28.0);
        ui.segments(a, s, options, v)
    }

    fn button(&mut self, ui: &mut Ui, a: &str, b: &str, label: &str, look: Look) -> bool {
        let bw = ui.chip_width(label);
        let h = self.tall(ui, b, bw + 14.0);
        let r = self.row(ui, h);
        self.label(ui, r, a, b, bw + 14.0, true);
        ui.chip(id("set-b", self.n), r.right() - 12.0 - bw, r.cy(), label, look)
    }

    /// A slider in whole steps. Returns the new value while it is moved.
    fn slider(&mut self, ui: &mut Ui, a: &str, b: &str, v: f32, (least, most): (f32, f32)) -> Option<f32> {
        let h = self.tall(ui, b, 270.0);
        let r = self.row(ui, h);
        self.label(ui, r, a, b, 270.0, true);
        ui.g.text(&format!("{v:.0}"), rect(r.right() - 48.0, r.y, 34.0, r.h - 1.0), font(12.5, 400), ink::SECONDARY, Align::Right);
        let s = rect(r.right() - 262.0, r.cy() - 11.0, 206.0, 22.0);
        let (t, _) = ui.slider(id("set-sl", self.n), s, (v - least) / (most - least), ink::FOCUS)?;
        Some((least + t * (most - least)).round()).filter(|n| *n != v)
    }

    fn fact(&mut self, ui: &mut Ui, a: &str, value: &str) {
        let r = self.row(ui, ROW - 6.0);
        self.label(ui, r, a, "", 220.0, true);
        ui.g.text(value, rect(r.right() - 234.0, r.y, 220.0, r.h - 1.0), font(12.5, 400), ink::SECONDARY, Align::Right);
    }

    fn note(&mut self, ui: &mut Ui, s: &str) {
        self.y += 3.0;
        self.y += ui.g.paragraph(s, rect(4.0, self.y, self.w - 8.0, 400.0), font(11.5, 400), ink::TERTIARY, Align::Left) + 4.0;
    }
}

impl App {
    pub fn open_settings(&mut self, page: usize) {
        self.prefs.page = page.min(PAGES.len() - 1);
        self.prefs.message = None;
        self.prefs.at_login = sys::opens_at_login();
        self.pane_open(Kind::Settings, W, H, "Peekaboo settings");
        self.pane_show(Kind::Settings, true);
    }

    pub fn prefs_draw(&mut self, ui: &mut Ui, w: f32, h: f32) {
        // Pages
        for (i, (name, glyph, tint)) in PAGES.iter().enumerate() {
            let r = rect(10.0, 12.0 + i as f32 * 39.0, SIDE - 18.0, 36.0);
            let resp = ui.zone(id("page", i), r);
            let on = i == self.prefs.page;
            let t = ui.ease(id("page", i), if on { 1.0 } else if resp.hover { 0.6 } else { 0.0 }, 0.14);
            ui.g.fill_round(r, 7.0, Color::white(0.075 * t));
            let s = ui.ease(id("page-on", i), if on { 1.0 } else { 0.0 }, 0.18);
            ui.g.capsule(rect(r.x + 1.0, r.cy() - 8.0 * s, 3.0, 16.0 * s), ink::FOCUS.alpha(s));
            ui.g.icon(*glyph, r.x + 21.0, r.cy(), 15.0, *tint);
            ui.g.text(name, rect(r.x + 40.0, r.y, r.w - 44.0, 35.0), font(13.0, if on { 600 } else { 400 }), ink::PRIMARY, Align::Left);
            if resp.clicked && !on {
                self.prefs.page = i;
                self.prefs.message = None;
                self.redraw(Kind::Settings);
            }
        }

        let page = self.prefs.page;
        let (x, cw) = (SIDE + 14.0, w - SIDE - 38.0);
        ui.scroll(id("set-scroll", page), rect(x, 0.0, cw + 14.0, h), false, |ui, _| {
            let mut p = Page { y: 20.0, w: cw, n: page * 100, rows: 0 };
            ui.g.text(PAGES[page].0, rect(4.0, p.y, cw, 32.0), font(24.0, 600), ink::PRIMARY, Align::Left);
            p.y += 44.0;
            match page {
                0 => self.page_general(ui, &mut p),
                1 => self.page_island(ui, &mut p),
                2 => self.page_media(ui, &mut p),
                3 => self.page_today(ui, &mut p),
                4 => self.page_clipboard(ui, &mut p),
                5 => self.page_notes(ui, &mut p),
                6 => self.page_devices(ui, &mut p),
                7 => self.page_privacy(ui, &mut p),
                8 => self.page_work(ui, &mut p),
                _ => self.page_about(ui, &mut p),
            }
            p.y + 24.0
        });
    }

    /// Something was changed: keep it, and show it.
    fn changed(&mut self) {
        self.save_soon();
        self.redraw(Kind::Settings);
        self.redraw(Kind::Island);
    }

    fn page_general(&mut self, ui: &mut Ui, p: &mut Page) {
        let mut on = self.prefs.at_login;
        if p.switch(ui, "Open Peekaboo when I sign in", "", &mut on, true) {
            sys::set_open_at_login(on);
            self.prefs.at_login = on;
            self.changed();
        }
        if p.switch(ui, "Show a tip now and then", "", &mut self.set.tips, true) {
            self.changed();
        }
        p.title(ui, "Shortcuts");
        for (i, (_, name)) in crate::panes::SHORTCUTS.iter().enumerate() {
            let keys = self.keys(i);
            let taken = self.prefs.taken.contains(&i);
            p.fact(ui, name, &if taken { format!("{keys} · used by another app") } else { keys.to_string() });
        }
        if !self.prefs.taken.is_empty() {
            p.note(ui, "A shortcut that another app uses can't work here until that app lets go of it. Everything is also in the menu by the clock.");
        }
        p.title(ui, "From other programs");
        if p.switch(ui, "Let links post alerts, progress and notes", "Scripts and automations can use peekaboo://notify?title=Done and peekaboo://activity?id=build&title=Building&progress=0.5", &mut self.set.allow_links, true) {
            self.changed();
        }
    }

    fn page_island(&mut self, ui: &mut Ui, p: &mut Page) {
        // Style, with small pictures of each
        let r = p.row(ui, 112.0);
        let styles = [(Style::Notch, "Notch"), (Style::Glass, "Glass"), (Style::Floating, "Floating")];
        let tw = (r.w - 24.0 - 16.0) / 3.0;
        for (i, (s, name)) in styles.into_iter().enumerate() {
            let t = rect(r.x + 12.0 + i as f32 * (tw + 8.0), r.y + 12.0, tw, 62.0);
            let resp = ui.zone(id("style", i), t);
            let on = self.set.style == s;
            let g = [(0.0, Color(0.25, 0.36, 0.55, 1.0)), (1.0, Color(0.5, 0.32, 0.5, 1.0))];
            ui.g.fill_gradient(t, 9.0, (t.x, t.y), (t.right(), t.bottom()), &g);
            let shape = match s {
                Style::Floating => rect(t.cx() - 32.0, t.y + 7.0, 64.0, 16.0),
                Style::Glass => rect(t.cx() - 42.0, t.y, 84.0, 36.0),
                Style::Notch => rect(t.cx() - 36.0, t.y, 72.0, 16.0),
            };
            let path = ui.g.island_path(shape, if s == Style::Floating { 0.0 } else { 4.0 }, if s == Style::Notch { 7.0 } else { 9.0 });
            if let Some(path) = path {
                ui.g.fill_path(&path, if s == Style::Notch { Color::BLACK } else { Color(0.03, 0.03, 0.04, 0.78) });
            }
            if on {
                ui.g.stroke_round(t.inset(-2.5, -2.5), 11.0, 2.0, ink::FOCUS);
            } else if resp.hover {
                ui.g.stroke_round(t.inset(-2.5, -2.5), 11.0, 1.5, Color::white(0.3));
            }
            ui.g.text(name, rect(t.x, t.bottom() + 5.0, tw, 20.0), font(12.0, if on { 600 } else { 400 }), if on { ink::PRIMARY } else { ink::SECONDARY }, Align::Center);
            if resp.clicked {
                self.set.style = s;
                self.place_island();
                self.changed();
            }
        }
        let shows = crate::panes::displays();
        if shows.len() > 1 {
            let now = shows.iter().find(|d| d.0 == self.set.display).map(|d| d.1.clone()).unwrap_or("Main display".into());
            if p.button(ui, "Show it on", &now, "Change…", Look::Plain) {
                let mut m = vec![choice("Main display", self.set.display.is_empty(), |a| a.use_display(String::new()))];
                for d in shows {
                    let dev = d.0.clone();
                    m.push(choice(&d.1, d.0 == self.set.display, move |a| a.use_display(dev)));
                }
                self.menu(m);
            }
        }
        let v = if self.set.on_taskbar && self.set.by_tray { 0 } else if !self.set.on_taskbar && self.set.at_x == 0.5 && self.set.at_y == 0.0 { 1 } else { 2 };
        let names: &[&str] = if v == 2 { &["Taskbar", "Top centre", "Your own"] } else { &["Taskbar", "Top centre"] };
        match p.choose(ui, "Position", "Or drag it. In the taskbar it sits beside the clock and system icons.", names, v, names.len() as f32 * 92.0) {
            Some(0) => {
                self.island_to_tray();
                self.changed();
            }
            Some(1) => {
                self.island_home();
                self.changed();
            }
            _ => {}
        }
        p.title(ui, "Resting size");
        let (w, h) = self.set.rest();
        if let Some(w) = p.slider(ui, "Width", "Timers, calls and volume widen it if they need the room.", w, REST_W) {
            self.set.rest_w = w;
            self.changed();
        }
        if let Some(h) = p.slider(ui, "Height", "How far it comes down into the screen.", h, REST_H) {
            self.set.rest_h = h;
            self.changed();
        }
        if (w, h) != REST && p.button(ui, "Original size", "", "Reset", Look::Plain) {
            (self.set.rest_w, self.set.rest_h) = REST;
            self.changed();
        }
        p.title(ui, "When nothing is happening");
        let v = self.set.shrink as usize;
        if let Some(i) = p.choose(ui, "Shrink to a thin line", "Keeps title bars and browser tabs clear.", &["If maximised", "Always", "Never"], v, 270.0) {
            self.set.shrink = [Tuck::Maximised, Tuck::Idle, Tuck::Never][i];
            self.changed();
        }
        if p.switch(ui, "Show the time", "", &mut self.set.idle_clock, true) {
            self.changed();
        }
        p.title(ui, "Opening");
        if p.switch(ui, "Open when the pointer rests on it", "Off: click it instead.", &mut self.set.hover_open, true) {
            self.changed();
        }
        if p.switch(ui, "Swipe and scroll", "Swipe sideways to change song, scroll to open or close.", &mut self.set.gestures, true) {
            self.changed();
        }
        if p.switch(ui, "Stay visible over full-screen apps", "Off is better for games: Windows can show them directly.", &mut self.set.over_fullscreen, true) {
            self.update_visibility();
            self.changed();
        }
        p.title(ui, "Living light");
        if p.switch(ui, "Let light react to your PC", "", &mut self.set.light, true) {
            self.changed();
        }
        let on = self.set.light;
        let mut c = p.switch(ui, "Plugging in and unplugging", "", &mut self.set.light_power, on);
        c |= p.switch(ui, "Waking and unlocking", "", &mut self.set.light_wake, on);
        c |= p.switch(ui, "Headphones connecting and low battery", "", &mut self.set.light_moments, on);
        if c {
            self.changed();
        }
        if on && p.button(ui, "See it", "", "Play", Look::Plain) {
            self.light_play(crate::light::Glow::Plug);
        }
    }

    fn page_media(&mut self, ui: &mut Ui, p: &mut Page) {
        p.note(ui, "Works with Spotify, browsers, the Media Player and anything else that shows up in Windows' own media controls.");
        p.y += 6.0;
        let mut c = p.switch(ui, "Peek when a new song starts", "", &mut self.set.track_peek, true);
        p.title(ui, "Show in the island as it changes");
        c |= p.switch(ui, "Volume", "", &mut self.set.hud_volume, true);
        c |= p.switch(ui, "Brightness", "For built-in laptop displays.", &mut self.set.hud_brightness, true);
        c |= p.switch(ui, "Charging", "", &mut self.set.hud_battery, true);
        if c {
            self.changed();
        }
        p.note(ui, "Windows still shows its own volume and brightness bars too. Apps aren't allowed to replace them.");
    }

    fn page_today(&mut self, ui: &mut Ui, p: &mut Page) {
        let linked = !self.set.calendar.is_empty();
        let b = "Copy your calendar's private iCal link, then press Paste link. In Google Calendar it's under Settings › your calendar › Secret address in iCal format. In Outlook on the web: Settings › Calendar › Shared calendars › Publish.";
        if linked {
            let state = match (&self.cal.error, self.cal.loading, self.cal.upcoming.len()) {
                (Some(e), ..) => e.clone(),
                (_, true, _) => "Checking…".into(),
                (_, _, 0) => "Connected. Nothing in the next week.".into(),
                (_, _, 1) => "Connected. One event in the next week.".into(),
                (_, _, n) => format!("Connected. {n} events in the next week."),
            };
            if p.button(ui, "Calendar", &state, "Disconnect", Look::Plain) {
                self.calendar_disconnect();
                self.changed();
            }
        } else if p.button(ui, "Connect a calendar", b, "Paste link", Look::Main(ink::FOCUS)) {
            let r = pasted().ok_or("The clipboard has no text.".to_string()).and_then(|l| self.calendar_connect(l));
            self.prefs.message = r.err().map(|e| (e, false));
            self.changed();
        }
        if let Some((m, _)) = self.prefs.message.clone() {
            p.note(ui, &m);
        }
        p.note(ui, "The link stays on this PC and is only used to fetch your calendar, every 15 minutes.");
        p.y += 6.0;
        if p.switch(ui, "Show the next meeting in the island", "From half an hour before it starts.", &mut self.set.meeting_in_island, true) {
            self.meeting_tick();
            self.changed();
        }
    }

    fn page_clipboard(&mut self, ui: &mut Ui, p: &mut Page) {
        let mut c = p.switch(ui, "Keep clipboard history", "Ctrl+Alt+V shows everything you copied. Passwords from password managers and anything marked private are never kept.", &mut self.set.clipboard, true);
        let on = self.set.clipboard;
        c |= p.switch(ui, "Preview copied links", "When you pick a link, Peekaboo visits it once to show its title and picture. No cookies, and it asks first for links that look private.", &mut self.set.link_previews, on);
        c |= p.switch(ui, "Find words inside pictures", "Reads text in copied pictures on this PC, so search can find it. Uses a little more power.", &mut self.set.image_words, on);
        p.title(ui, "Undo");
        if p.switch(ui, "Remember what I close and move", "Ctrl+Alt+Z reopens the last app you closed, or puts back the last file you moved, renamed or deleted in File Explorer.", &mut self.set.undo, true) {
            self.recents_start();
            c = true;
        }
        p.title(ui, "History");
        let v = if self.set.history_hours > 24 { 1 } else { 0 };
        if let Some(i) = p.choose(ui, "Keep for", "", &["24 hours", "7 days"], v, 180.0) {
            self.set.history_hours = [24, 168][i];
            self.after(T::Prune, 0.1);
            c = true;
        }
        let (n, u) = (self.clip.items.len(), self.rec.actions.len());
        let s = format!("{n} {} and {u} {} saved, only on this PC.", if n == 1 { "copy" } else { "copies" }, if u == 1 { "undo step" } else { "undo steps" });
        if p.button(ui, "Clear history", &s, "Clear", Look::Tinted(ink::RED)) {
            self.clear_clips(true);
            self.clear_undo();
            c = true;
        }
        p.note(ui, "Pinned copies are kept when you clear the history.");
        if c {
            self.changed();
        }
    }

    fn page_notes(&mut self, ui: &mut Ui, p: &mut Page) {
        let v = if self.set.note_starts_new { 0 } else { 1 };
        if let Some(i) = p.choose(ui, "Start with", "Come back within five minutes and you carry on where you were.", &["A new note", "My last note"], v, 210.0) {
            self.set.note_starts_new = i == 0;
            self.changed();
        }
        if p.button(ui, "Notes folder", "Each note is a normal .rtf file you can open in Word or WordPad.", "Open", Look::Plain) {
            let d = sys::data_dir().join("notes");
            let _ = std::fs::create_dir_all(&d);
            sys::open(&d.to_string_lossy());
        }
        if !self.set.task.is_empty() && p.button(ui, "Pinned in the island", &self.set.task.clone(), "Unpin", Look::Plain) {
            self.set.task.clear();
            self.changed();
        }
    }

    fn page_devices(&mut self, ui: &mut Ui, p: &mut Page) {
        if p.switch(ui, "Show Bluetooth devices when they connect", "With their battery, if they report it.", &mut self.set.devices, true) {
            self.changed();
        }
        p.title(ui, "Shelf");
        if p.switch(ui, "Clear the shelf after an hour", "The files themselves are never touched.", &mut self.set.clear_shelf, true) {
            self.changed();
        }
        p.title(ui, "Drop");
        if p.switch(ui, "Send files from the island", "", &mut self.set.drop, true) {
            self.changed();
        }
        let times = [10u32, 30, 60, 240];
        let v = times.iter().position(|t| *t == self.set.link_minutes).unwrap_or(1);
        if let Some(i) = p.choose(ui, "Links stop after", "", &["10 min", "30 min", "1 hour", "4 hours"], v, 280.0) {
            self.set.link_minutes = times[i];
            self.changed();
        }
        p.note(ui, "Links work for devices on the same network. Nothing is uploaded: they download straight from this PC. The connection isn't encrypted, so avoid links on public Wi-Fi. If Windows Firewall asks, allow private networks.");
        if p.button(ui, "Nearby sharing", "Lets other PCs send files here, and shows them when you share.", "Windows settings", Look::Plain) {
            sys::open("ms-settings:crossdevice");
        }
    }

    fn page_privacy(&mut self, ui: &mut Ui, p: &mut Page) {
        p.note(ui, "Privacy mode hides song titles, meetings, notes and alerts, and pauses clipboard and undo history.");
        p.y += 6.0;
        let mut on = self.privacy.on;
        if p.switch(ui, "Privacy mode", &self.privacy.reason.map(|r| format!("On because of: {}", r.to_lowercase())).unwrap_or("Ctrl+Alt+P".into()), &mut on, true) {
            self.privacy_set(on);
            self.changed();
        }
        p.title(ui, "Turn it on by itself when");
        let mut c = p.switch(ui, "My screen is captured or shared", "Works with apps that use Windows' screen capture, and with Zoom, Chrome and Edge sharing.", &mut self.set.privacy_share, true);
        c |= p.switch(ui, "I'm presenting", "A second screen mirrors this one, or presentation mode is on.", &mut self.set.privacy_mirror, true);
        c |= p.switch(ui, "My camera is on", "", &mut self.set.privacy_camera, true);
        if c {
            self.privacy_start();
            self.changed();
        }
        p.title(ui, "Screenshots");
        if p.switch(ui, "Hide Peekaboo from screenshots and shared screens", "You still see it. Everyone else sees what's behind it.", &mut self.set.hide_from_capture, true) {
            for k in [Kind::Island, Kind::Clip, Kind::Note] {
                self.shield(k);
            }
            self.changed();
        }
    }

    fn page_work(&mut self, ui: &mut Ui, p: &mut Page) {
        let mut c = p.switch(ui, "Catch finished downloads", "Offers Open, Show in folder and Add to shelf when a browser finishes one.", &mut self.set.catch_downloads, true);
        c |= p.switch(ui, "Catch screenshots", "Offers Copy text, Save and Add to shelf after Win+Shift+S. Text is read on this PC.", &mut self.set.catch_shots, true);
        if c {
            self.catch_start();
        }
        if p.switch(ui, "Show calls", "Which app is using the microphone, and for how long. Ctrl+Alt+M mutes every microphone.", &mut self.set.calls, true) {
            self.privacy_start();
            c = true;
        }
        if !self.set.calls_ignored.is_empty() {
            let n = self.set.calls_ignored.len();
            if p.button(ui, "Apps left out of calls", &format!("{n} app{} you asked not to see", if n == 1 { "" } else { "s" }), "Show again", Look::Plain) {
                self.set.calls_ignored.clear();
                self.calls_check();
                c = true;
            }
        }
        c |= p.switch(ui, "Show my top task in the island", "When no music is playing or paused.", &mut self.set.show_task, true);
        p.title(ui, "When long tasks finish");
        c |= p.switch(ui, "Alerts from prun and Claude Code", "The island says when a command is done, failed or needs you.", &mut self.set.task_alerts, true);
        let helper = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("prun.exe"))).unwrap_or_default();
        let helper = helper.to_string_lossy().into_owned();
        let on = self.set.task_alerts;
        if on && p.button(ui, "In PowerShell", "Copies one line. Paste it into your PowerShell profile, then put prun in front of any command: prun npm run build", "Copy line", Look::Plain) {
            self.prefs_copy(format!("function prun {{ & '{}' @args }}", helper.replace('\'', "''")));
        }
        if on && p.button(ui, "In Claude Code", "Copies hooks to add to the settings.json in your .claude folder. Then the island says when Claude finishes or needs you.", "Copy hooks", Look::Plain) {
            let run = format!("\"{}\" --claude", helper.replace('\\', "/"));
            let hook = serde_json::json!([{ "hooks": [{ "type": "command", "command": run }] }]);
            let all = serde_json::json!({ "hooks": { "Stop": hook, "Notification": hook } });
            self.prefs_copy(serde_json::to_string_pretty(&all).unwrap_or_default());
        }
        if let Some((m, _)) = self.prefs.message.clone() {
            p.note(ui, &m);
        }
        if c {
            self.changed();
        }
    }

    fn prefs_copy(&mut self, text: String) {
        std::thread::spawn(move || crate::clipboard::put(&crate::clipboard::Put::Text(text)));
        self.prefs.message = Some(("Copied. Nothing has been changed for you: paste it where it says above.".into(), true));
        self.redraw(Kind::Settings);
    }

    fn page_about(&mut self, ui: &mut Ui, p: &mut Page) {
        p.fact(ui, "Peekaboo", concat!("Version ", env!("CARGO_PKG_VERSION")));
        p.note(ui, "A light, native Dynamic Island for Windows. Written in Rust, and MIT licensed.");
        p.title(ui, "What leaves this PC");
        p.note(ui, "No accounts, no ads and no usage counts. Peekaboo goes online only for two things you control: fetching the calendar you connect, and previewing a copied link when you select it.");
        p.y += 6.0;
        if p.button(ui, "Your data", &sys::data_dir().to_string_lossy(), "Open folder", Look::Plain) {
            sys::open(&sys::data_dir().to_string_lossy());
        }
        if p.button(ui, "Quit Peekaboo", "", "Quit", Look::Plain) {
            self.quit();
        }
    }

    fn use_display(&mut self, device: String) {
        self.set.display = device;
        self.place_island();
        self.changed();
    }
}
