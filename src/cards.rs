//! The open cards, one per tab. Each is drawn at (0, 0) and is `w` by `h` points.

use crate::app::{item, App, Kind, MenuItem};
use crate::bluetooth::Device;
use crate::gfx::*;
use crate::island::{Tab, Zone};
use crate::live::Activity;
use crate::media::{Cmd, Media};
use crate::recents::What;
use crate::ui::*;
use crate::{icons, sys};

const HELP_ROW: f32 = 25.0;

pub fn height(app: &App) -> f32 {
    if app.isl.drag.is_some() {
        return 104.0;
    }
    if app.privacy.on && matches!(app.isl.tab, Tab::Today | Tab::Undo | Tab::Tasks) {
        return 92.0;
    }
    match app.isl.tab {
        Tab::Media => {
            if app.mixer.open {
                app.mixer_height()
            } else if app.media.active {
                138.0
            } else {
                72.0
            }
        }
        Tab::Today => {
            let n = app.live.activities.len().min(2);
            let mut h = n as f32 * 60.0 + if app.cal.next.is_some() { 68.0 } else { 46.0 } + 46.0;
            let mut rows = n + 2;
            if on_call(app) {
                h += 46.0;
                rows += 1;
            }
            if !app.live.notices.is_empty() {
                h += 30.0;
                rows += 1;
            }
            h + (rows - 1) as f32 * 8.0
        }
        Tab::Focus => {
            if app.focus.on() { 104.0 } else { 88.0 }
        }
        Tab::Shelf => {
            if app.shelf.files.is_empty() { 100.0 } else { 132.0 }
        }
        Tab::Drop => {
            if app.share.link.is_some() {
                124.0
            } else if app.share.staged.is_empty() {
                100.0
            } else {
                142.0
            }
        }
        Tab::Undo => 146.0,
        Tab::Tasks => app.todo_height(),
        Tab::Spaces => app.spaces_height(),
        Tab::Devices => (device_rows(app) + if app.dev.note.is_empty() { 0.0 } else { 20.0 }).min(196.0),
        Tab::Help => 20.0 + HELP_ROW * 7.0 + if app.set.welcomed { 0.0 } else { 30.0 },
    }
}

pub fn draw(app: &mut App, ui: &mut Ui, tab: Tab, w: f32, h: f32) {
    if app.privacy.on && matches!(tab, Tab::Today | Tab::Undo | Tab::Tasks) {
        return private(app, ui, w, h);
    }
    match tab {
        Tab::Media => media(app, ui, w, h),
        Tab::Today => today(app, ui, w),
        Tab::Focus => focus(app, ui, w, h),
        Tab::Shelf => shelf(app, ui, w, h),
        Tab::Drop => drop(app, ui, w, h),
        Tab::Undo => undo(app, ui, w),
        Tab::Tasks => app.todo_draw(ui, w, h),
        Tab::Spaces => app.spaces_draw(ui, w, h),
        Tab::Devices => devices(app, ui, w, h),
        Tab::Help => help(app, ui, w),
    }
}

fn on_call(app: &App) -> bool {
    app.calls.now.is_some() || app.mic_muted()
}

// ---- shared pieces --------------------------------------------------------------

pub fn two_lines(ui: &mut Ui, r: Rect, a: &str, b: &str) {
    ui.g.text(a, rect(r.x, r.cy() - 18.0, r.w, 18.0), font(13.0, 600), ink::PRIMARY, Align::Left);
    ui.g.text(b, rect(r.x, r.cy(), r.w, 17.0), font(12.0, 400), ink::SECONDARY, Align::Left);
}

/// A symbol in a soft circle with two lines beside it.
pub fn message(ui: &mut Ui, r: Rect, glyph: char, tint: Color, a: &str, b: &str) {
    ui.g.circle(r.x + 18.0, r.cy(), 18.0, if tint == ink::PRIMARY { ink::FILL } else { tint.alpha(0.18) });
    ui.g.icon(glyph, r.x + 18.0, r.cy(), 16.0, tint);
    two_lines(ui, rect(r.x + 48.0, r.y, r.w - 48.0 - 64.0, r.h), a, b);
}

pub fn battery_ring(ui: &mut Ui, c: (f32, f32), size: f32, level: u8) {
    let tint = level_tint(level);
    ui.g.ring(c, size, 2.6, level as f32 / 100.0, tint, Color::white(0.14));
    ui.g.text(&format!("{level}%"), rect(c.0 - 22.0, c.1 + size / 2.0 + 1.0, 44.0, 15.0), font(11.0, 600), ink::PRIMARY, Align::Center);
}

fn level_tint(level: u8) -> Color {
    match level {
        0..=20 => ink::RED,
        21..=40 => ink::ALARM,
        _ => ink::FOCUS,
    }
}

pub fn file_icon(app: &mut App, ui: &mut Ui, path: &str, r: Rect) {
    match app.images.icon(path, 64) {
        Some(b) => ui.g.image(&b, r, 0.0),
        None => ui.g.icon(icons::DOCUMENT, r.cx(), r.cy(), r.w * 0.6, ink::TERTIARY),
    }
}

pub fn artwork(ui: &mut Ui, m: &Media, r: Rect, radius: f32, badge: bool) {
    match &m.art {
        Some(b) => {
            if let Some(g) = &m.glow {
                // The glow picture has soft margins of 14 on a 48 middle.
                let k = r.w / 48.0;
                ui.fade(0.55, |ui| ui.g.image(g, r.inset(-14.0 * k, -14.0 * k).offset(0.0, r.h * 0.08), 0.0));
            }
            ui.g.image(b, r, radius);
            ui.g.stroke_round(r, radius, 0.6, Color::white(0.12));
            if let Some(i) = m.app_icon.as_ref().filter(|_| badge) {
                let s = r.w * 0.36;
                ui.g.image(i, rect(r.right() - s * 0.72, r.bottom() - s * 0.72, s, s), 0.0);
            }
        }
        None => {
            let g = [(0.0, Color::white(0.16)), (1.0, Color::white(0.06))];
            ui.g.fill_gradient(r, radius, (r.x, r.y), (r.right(), r.bottom()), &g);
            match &m.app_icon {
                Some(i) => ui.g.image(i, r.centered(r.w * 0.55, r.w * 0.55), 0.0),
                None => ui.g.icon(icons::MUSIC, r.cx(), r.cy(), r.w * 0.4, ink::TERTIARY),
            }
        }
    }
}

pub fn activity_row(ui: &mut Ui, r: Rect, a: &Activity) {
    ui.g.circle(r.x + 18.0, r.cy(), 18.0, ink::FOCUS.alpha(0.16));
    ui.g.icon(icons::BOLT, r.x + 18.0, r.cy(), 15.0, ink::FOCUS);
    let t = rect(r.x + 48.0, r.y, r.w - 48.0 - 60.0, r.h);
    let line = if a.detail.is_empty() || (a.progress.is_none() && a.value() == a.detail) { a.app.clone() } else { format!("{} · {}", a.app, a.detail) };
    two_lines(ui, t, &a.title, &line);
    match a.progress {
        Some(p) => {
            let p = ui.ease(id("act", 0) ^ id(&a.id, 0), p, 0.3);
            ui.g.ring((r.right() - 13.0, r.cy()), 26.0, 3.0, p, ink::FOCUS, Color::white(0.12));
        }
        None => ui.g.text(&a.value(), rect(r.right() - 60.0, r.y, 60.0, r.h), font(15.0, 600), ink::FOCUS, Align::Right),
    }
}

/// A dashed box that says what to drop here.
fn empty_box(ui: &mut Ui, w: f32, h: f32, glyph: char, a: &str, b: &str) {
    let r = rect(0.0, 0.0, w, h);
    ui.g.fill_round(r, 16.0, Color::white(0.02));
    ui.g.stroke_dashed(r, 16.0, Color::white(0.2));
    ui.g.icon(glyph, w / 2.0, h / 2.0 - 24.0, 22.0, ink::SECONDARY);
    ui.g.text(a, rect(0.0, h / 2.0 - 7.0, w, 20.0), font(14.0, 600), ink::PRIMARY, Align::Center);
    ui.g.text(b, rect(8.0, h / 2.0 + 13.0, w - 16.0, 18.0), font(12.0, 400), ink::SECONDARY, Align::Center);
}

fn private(app: &mut App, ui: &mut Ui, w: f32, h: f32) {
    let t = app.privacy.reason.map(|r| format!("Hidden during {}", r.to_lowercase())).unwrap_or("Hidden while Privacy is on".into());
    ui.g.icon(icons::HIDDEN, w / 2.0, 16.0, 20.0, ink::TERTIARY);
    ui.g.text(&t, rect(0.0, 30.0, w, 20.0), font(13.0, 600), ink::PRIMARY, Align::Center);
    let bw = ui.chip_width("Show");
    if ui.chip(id("private", 0), w / 2.0 - bw / 2.0, h - 20.0, "Show", Look::Plain) {
        app.privacy_set(false);
    }
}

// ---- Now Playing ------------------------------------------------------------------

fn media(app: &mut App, ui: &mut Ui, w: f32, h: f32) {
    if app.mixer.open {
        return app.mixer_draw(ui, w, h);
    }
    if !app.media.active {
        ui.g.fill_round(rect(0.0, h / 2.0 - 26.0, 52.0, 52.0), 15.0, ink::FILL);
        ui.g.icon(icons::MUSIC, 26.0, h / 2.0, 22.0, ink::SECONDARY);
        ui.g.text("Nothing playing", rect(68.0, h / 2.0 - 20.0, 260.0, 20.0), font(14.0, 600), ink::PRIMARY, Align::Left);
        ui.g.text("Play something in Spotify, a browser or any player.", rect(68.0, h / 2.0, w - 68.0, 18.0), font(12.0, 400), ink::SECONDARY, Align::Left);
        let bw = ui.chip_width("App volumes");
        if ui.chip(id("mix-open", 1), w - bw, h / 2.0, "App volumes", Look::Plain) {
            app.mixer_open(true);
        }
        return;
    }
    // Artwork, title and artist
    let art = rect(0.0, 0.0, 60.0, 60.0);
    let resp = ui.zone(id("art", 0), art);
    let lift = ui.ease(id("art", 1), if resp.down { 0.0 } else if resp.hover { 1.0 } else { 0.4 }, 0.15);
    ui.g.push_scale(0.985 + 0.035 * lift, 30.0, 30.0);
    artwork(ui, &app.media, art, 13.0, true);
    ui.g.pop();
    ui.tip(art, resp, &format!("Open {}", app.media.app));
    if resp.clicked {
        app.media_open_app();
    }
    let tw = w - 74.0 - 34.0;
    ui.g.text(app.media.shown_title(), rect(74.0, 9.0, tw, 22.0), font(15.0, 600), ink::PRIMARY, Align::Left);
    let f = font(13.0, 400);
    let artist = app.media.shown_artist().to_string();
    let aw = ui.g.width(&artist, f).min(tw);
    ui.g.text(&artist, rect(74.0, 31.0, aw + 1.0, 19.0), f, ink::SECONDARY, Align::Left);
    if !app.media.album.is_empty() && app.media.album != app.media.title && tw - aw > 40.0 {
        ui.g.text(&format!("· {}", app.media.album), rect(74.0 + aw + 5.0, 31.0, tw - aw - 5.0, 19.0), f, ink::TERTIARY, Align::Left);
    }
    ui.waveform(rect(w - 20.0, 22.0, 20.0, 16.0), 4, app.media.playing, app.media.accent.alpha(if app.media.playing { 1.0 } else { 0.45 }));

    // Time
    let y = 81.0;
    let small = font(11.0, 500);
    if app.media.duration > 0.0 {
        let d = app.media.duration;
        let at = app.media.scrubbing.unwrap_or_else(|| app.media.elapsed());
        ui.g.text(&sys::duration(at), rect(0.0, y - 8.0, 44.0, 16.0), small, ink::TERTIARY, Align::Left);
        ui.g.text(&format!("−{}", sys::duration(d - at)), rect(w - 50.0, y - 8.0, 50.0, 16.0), small, ink::TERTIARY, Align::Right);
        let bar = rect(48.0, y - 8.0, w - 104.0, 16.0);
        if app.media.can_seek {
            match ui.slider(id("scrub", 0), bar, (at / d) as f32, Color::WHITE) {
                Some((v, true)) => {
                    app.media.scrubbing = None;
                    app.media.seek(v as f64 * d);
                    app.redraw(Kind::Island);
                }
                Some((v, false)) => app.media.scrubbing = Some(v as f64 * d),
                None => {
                    // Let go outside the bar: still take the last place shown.
                    if let Some(t) = app.media.scrubbing.take() {
                        app.media.seek(t);
                        app.redraw(Kind::Island);
                    }
                }
            }
        } else {
            let b = rect(bar.x, y - 2.0, bar.w, 4.0);
            ui.g.capsule(b, Color::white(0.18));
            ui.g.capsule(rect(b.x, b.y, (b.w * (at / d) as f32).max(4.0), 4.0), Color::white(0.8));
        }
    } else {
        ui.g.circle(4.0, y, 3.0, ink::RED);
        ui.g.text("LIVE", rect(12.0, y - 8.0, 60.0, 16.0), font(11.0, 700), ink::SECONDARY, Align::Left);
    }

    // Controls: volume on the left, transport in the middle, output on the right
    let cy = 119.0;
    let look = |on: bool| if on { ink::PRIMARY } else { ink::QUATERNARY };
    let (p, n) = (app.media.can_previous, app.media.can_next);
    if ui.icon_button(id("prev", 0), (w / 2.0 - 50.0, cy), 34.0, '\u{F8AC}', 17.0, look(p), false, "") && p {
        app.media.send(Cmd::Previous);
    }
    if ui.icon_button(id("play", 0), (w / 2.0, cy), 40.0, if app.media.playing { '\u{F8AE}' } else { '\u{F5B0}' }, 24.0, ink::PRIMARY, false, "") {
        // Show it at once. Windows confirms a moment later.
        let at = app.media.elapsed();
        app.media.set_playing(!app.media.playing, at);
        app.media.send(Cmd::Toggle);
        app.redraw(Kind::Island);
    }
    if ui.icon_button(id("next", 0), (w / 2.0 + 50.0, cy), 34.0, '\u{F8AD}', 17.0, look(n), false, "") && n {
        app.media.send(Cmd::Next);
    }
    if app.audio.available() {
        let v = app.audio.shown();
        if ui.icon_button(id("mute", 0), (13.0, cy), 28.0, app.audio.glyph(), 15.0, ink::SECONDARY, false, if app.audio.muted { "Unmute" } else { "Mute" }) {
            app.audio.toggle_mute();
            app.redraw(Kind::Island);
        }
        if let Some((v, _)) = ui.slider(id("vol", 0), rect(32.0, cy - 9.0, 84.0, 18.0), v, Color::white(0.9)) {
            app.audio.set_level(v);
        }
    }
    let tip = format!("Playing on {}", app.audio.device_name);
    let glyph = if app.dev.headphones().is_some_and(|d| app.audio.device_name.contains(&d.name)) { icons::HEADPHONES } else { icons::SPEAKER };
    if ui.icon_button(id("out", 0), (w - 13.0, cy), 28.0, glyph, 15.0, ink::SECONDARY, false, &tip) {
        app.output_menu();
    }
    if ui.icon_button(id("mix-open", 0), (w - 43.0, cy), 28.0, icons::MIXER, 15.0, ink::SECONDARY, false, "App volumes") {
        app.mixer_open(true);
    }
}

// ---- Today -------------------------------------------------------------------------

fn today(app: &mut App, ui: &mut Ui, w: f32) {
    let mut y = 0.0;
    for a in app.live.activities.iter().take(2) {
        let r = rect(0.0, y, w, 60.0);
        ui.well(id(&a.id, 7), r);
        activity_row(ui, r.inset(12.0, 0.0), a);
        y += 68.0;
    }

    // The call going on, or a reminder that the microphones are off
    if on_call(app) {
        let r = rect(0.0, y, w, 46.0);
        ui.well(id("call", 0), r);
        let muted = app.mic_muted();
        ui.g.icon(if muted { icons::MIC_OFF } else { icons::MIC }, 23.0, r.cy(), 16.0, if muted { ink::RED } else { ink::FOCUS });
        let (a, b) = match &app.calls.now {
            Some(c) => (c.app.clone(), format!("{}{}", c.time(), if muted { " · you're muted" } else { "" })),
            None => ("Microphones muted".into(), "Until you unmute them".into()),
        };
        two_lines(ui, rect(46.0, y, w - 200.0, 46.0), &a, &b);
        let label = if muted { "Unmute" } else { "Mute" };
        let bw = ui.chip_width(label);
        if ui.chip(id("call", 1), w - 12.0 - bw, r.cy(), label, if muted { Look::Tinted(ink::RED) } else { Look::Plain }) {
            app.mic_toggle();
        }
        if app.calls.now.is_some() && ui.icon_button(id("call", 2), (w - 28.0 - bw, r.cy()), 24.0, icons::CLOSE, 7.0, ink::TERTIARY, false, "Don't show this app") {
            app.call_ignore();
        }
        y += 54.0;
    }

    // Next meeting
    if let Some(m) = app.cal.next.clone() {
        let r = rect(0.0, y, w, 68.0);
        ui.well(id("meet", 0), r);
        let now = sys::now();
        let tint = Color(1.0, 0.45, 0.42, 1.0);
        ui.g.fill_round(rect(12.0, y + 14.0, 4.0, 40.0), 2.0, tint);
        let left = |s: f64| {
            let m = (s / 60.0).ceil().max(0.0) as i64;
            match m {
                1440.. => format!("{}d", m / 1440),
                60.. => format!("{}h {}m", m / 60, m % 60),
                _ => format!("{m}m"),
            }
        };
        let head = if m.start <= now { format!("Now · {} left", left(m.end - now)) } else { format!("Up next · in {}", left(m.start - now)) };
        let tw = w - 28.0 - 96.0;
        ui.g.text(&head, rect(28.0, y + 9.0, tw, 15.0), font(11.0, 600), tint, Align::Left);
        ui.g.text(&m.title, rect(28.0, y + 24.0, tw, 20.0), font(14.0, 600), ink::PRIMARY, Align::Left);
        let day = if sys::day(m.start) == sys::day(now) { String::new() } else { format!("{} ", sys::date(m.start, windows::core::w!("ddd d MMM"))) };
        let mut when = format!("{day}{} – {}", sys::clock(m.start), sys::clock(m.end));
        if !m.location.is_empty() && !m.location.starts_with("http") {
            when += &format!(" · {}", m.location);
        }
        ui.g.text(&when, rect(28.0, y + 43.0, tw, 16.0), font(11.0, 400), ink::TERTIARY, Align::Left);
        if let Some(link) = &m.join {
            let soon = m.start - now < 900.0;
            let bw = ui.chip_width("Join") + 18.0;
            let b = rect(w - 12.0 - bw, y + 21.0, bw, 26.0);
            if ui.chip_in(id("join", 0), b, "    Join", if soon { Look::Main(ink::FOCUS) } else { Look::Plain }) {
                sys::open_link(link);
                app.collapse();
            }
            ui.g.icon(icons::VIDEO, b.x + 18.0, b.cy(), 13.0, if soon { Color::BLACK } else { ink::PRIMARY });
        }
        y += 76.0;
    } else {
        let r = rect(0.0, y, w, 46.0);
        ui.well(id("meet", 1), r);
        ui.g.icon(icons::CALENDAR, 23.0, r.cy(), 16.0, ink::SECONDARY);
        let on = !app.set.calendar.is_empty();
        let text = if let Some(e) = &app.cal.error {
            e.clone()
        } else if app.cal.loading && on {
            "Checking your calendar…".into()
        } else if on {
            "No more meetings this week".into()
        } else {
            "See your next meeting here".into()
        };
        ui.g.text(&text, rect(46.0, y, w - 150.0, 45.0), font(13.0, 500), if on { ink::SECONDARY } else { ink::PRIMARY }, Align::Left);
        if !on || app.cal.error.is_some() {
            let bw = ui.chip_width("Connect");
            if ui.chip(id("cal", 0), w - 12.0 - bw, r.cy(), "Connect", Look::Plain) {
                app.open_settings(3);
                app.collapse();
            }
        }
        y += 54.0;
    }

    // Alarm
    let r = rect(0.0, y, w, 46.0);
    ui.well(id("alarm", 0), r);
    let cy = r.cy();
    let semi = font(13.0, 600);
    ui.g.icon(icons::BELL, 23.0, cy, 15.0, ink::ALARM);
    if app.live.ringing {
        ui.g.text("Time's up", rect(46.0, y, 200.0, 45.0), semi, ink::PRIMARY, Align::Left);
        let sw = ui.chip_width("Stop");
        if ui.chip(id("alarm", 1), w - 12.0 - sw, cy, "Stop", Look::Main(ink::ALARM)) {
            app.alarm_stop();
        }
        let zw = ui.chip_width("Snooze");
        if ui.chip(id("alarm", 2), w - 20.0 - sw - zw, cy, "Snooze", Look::Plain) {
            app.alarm_snooze();
        }
    } else if app.set.alarm > 0.0 {
        let left = ((app.set.alarm - sys::now()) / 60.0).ceil().max(0.0) as i64;
        let t = sys::clock(app.set.alarm);
        let tw = ui.g.width(&t, semi);
        ui.g.text(&t, rect(46.0, y, tw + 2.0, 45.0), semi, ink::PRIMARY, Align::Left);
        let s = if left >= 60 { format!("in {}h {}m", left / 60, left % 60) } else { format!("in {left}m") };
        ui.g.text(&s, rect(54.0 + tw, y, 120.0, 45.0), font(12.0, 400), ink::TERTIARY, Align::Left);
        let cw = ui.chip_width("Cancel");
        if ui.chip(id("alarm", 3), w - 12.0 - cw, cy, "Cancel", Look::Plain) {
            app.alarm_stop();
        }
    } else {
        ui.g.text("Alarm", rect(46.0, y, 100.0, 45.0), semi, ink::PRIMARY, Align::Left);
        let sw = ui.chip_width("Set");
        if ui.chip(id("alarm", 4), w - 12.0 - sw, cy, "Set", Look::Tinted(ink::ALARM)) {
            app.alarm_set_clock();
        }
        // Buttons move a quarter of an hour, the wheel one minute.
        let x = w - 24.0 - sw - 126.0;
        ui.g.capsule(rect(x, cy - 13.0, 126.0, 26.0), ink::FILL);
        if ui.icon_button(id("alarm", 5), (x + 13.0, cy), 24.0, icons::MINUS, 10.0, ink::PRIMARY, false, "") {
            app.live.shift_alarm(-15);
            app.redraw(Kind::Island);
        }
        if ui.icon_button(id("alarm", 6), (x + 113.0, cy), 24.0, icons::PLUS, 10.0, ink::PRIMARY, false, "") {
            app.live.shift_alarm(15);
            app.redraw(Kind::Island);
        }
        let t = rect(x + 26.0, cy - 13.0, 74.0, 26.0);
        let resp = ui.zone(id("alarm", 7), t);
        if resp.hover && ui.wheel_y() != 0.0 {
            app.live.shift_alarm(if ui.wheel_y() > 0.0 { 1 } else { -1 });
            app.redraw(Kind::Island);
        }
        ui.tip(t, resp, "Scroll for exact minutes");
        ui.g.text(&app.live.alarm_label(), t, semi, ink::PRIMARY, Align::Center);
    }
    y += 54.0;

    // Latest alert
    if let Some(n) = app.live.notices.first().cloned() {
        let cy = y + 15.0;
        let (glyph, tint) = n.look();
        if n.window != 0 {
            let line = rect(0.0, y, w - 28.0, 29.0);
            let resp = ui.zone(id("notice", 0), line);
            ui.tip(line, resp, "Go to it");
            if resp.clicked {
                app.go_to(n.window);
            }
        }
        ui.g.icon(glyph, 14.0, cy, 12.0, tint);
        let f = font(12.0, 600);
        let tw = ui.g.width(&n.title, f).min(w * 0.5);
        ui.g.text(&n.title, rect(28.0, y, tw + 1.0, 29.0), f, ink::PRIMARY, Align::Left);
        ui.g.text(&n.detail, rect(36.0 + tw, y, w - 36.0 - tw - 86.0, 29.0), font(12.0, 400), ink::TERTIARY, Align::Left);
        ui.g.text(&sys::clock(n.at), rect(w - 90.0, y, 62.0, 29.0), font(11.0, 400), ink::QUATERNARY, Align::Right);
        if ui.icon_button(id("clear", 0), (w - 12.0, cy), 20.0, icons::CLOSE, 7.0, ink::SECONDARY, false, "Clear alerts") {
            app.live.notices.clear();
            app.redraw(Kind::Island);
        }
    }
}

// ---- Focus -------------------------------------------------------------------------

fn focus(app: &mut App, ui: &mut Ui, w: f32, h: f32) {
    if app.focus.completed {
        let cy = h / 2.0;
        ui.g.circle(22.0, cy, 22.0, ink::FOCUS);
        ui.g.icon(icons::CHECK, 22.0, cy, 22.0, Color::BLACK);
        ui.g.text("Session complete", rect(60.0, cy - 21.0, 220.0, 22.0), font(16.0, 600), ink::PRIMARY, Align::Left);
        ui.g.text("Nice work. Take a short break.", rect(60.0, cy + 1.0, 220.0, 18.0), font(12.0, 400), ink::SECONDARY, Align::Left);
        let dw = ui.chip_width("Done");
        if ui.chip(id("f-done", 0), w - dw, cy, "Done", Look::Plain) {
            app.focus_reset();
        }
        let aw = ui.chip_width("Again");
        if ui.chip(id("f-again", 0), w - dw - aw - 8.0, cy, "Again", Look::Main(ink::FOCUS)) {
            app.focus_start((app.focus.total / 60.0).round().max(1.0) as u32);
        }
        return;
    }
    if app.focus.on() {
        let paused = app.focus.paused();
        let cy = h / 2.0;
        let p = ui.ease(id("f-ring", 0), app.focus.progress(), 0.3);
        ui.g.ring((46.0, cy), 92.0, 6.0, p, if paused { ink::SECONDARY } else { ink::FOCUS }, Color::white(0.12));
        let t = app.focus.text();
        let size = if t.len() > 5 { 15.0 } else { 19.0 };
        ui.g.text(&t, rect(4.0, cy - 14.0, 84.0, 27.0), font(size, 600), ink::PRIMARY, Align::Center);
        let x = 112.0;
        ui.g.text(if paused { "Paused" } else { "Focusing" }, rect(x, cy - 44.0, 200.0, 22.0), font(16.0, 600), ink::PRIMARY, Align::Left);
        let s = if paused {
            format!("{} min left", (app.focus.remaining() / 60.0).ceil() as i64)
        } else {
            format!("Ends at {}", sys::clock(app.focus.end))
        };
        ui.g.text(&s, rect(x, cy - 22.0, 200.0, 18.0), font(12.0, 400), ink::SECONDARY, Align::Left);
        let by = cy + 27.0;
        if ui.icon_button(id("f-pause", 0), (x + 16.0, by), 32.0, if paused { '\u{F5B0}' } else { '\u{F8AE}' }, 14.0, ink::PRIMARY, true, "") {
            app.focus_pause();
        }
        let ew = ui.chip_width("+5 min");
        if ui.chip(id("f-more", 0), x + 40.0, by, "+5 min", Look::Plain) {
            app.focus_extend();
        }
        if ui.chip(id("f-end", 0), x + 48.0 + ew, by, "End", Look::Plain) {
            app.focus_reset();
        }
        let on = app.focus.awake;
        let tip = if on { "Keeping your PC awake" } else { "Keep the PC awake during the session" };
        if ui.icon_button(id("f-awake", 0), (w - 16.0, by), 30.0, icons::COFFEE, 15.0, if on { ink::FOCUS } else { ink::SECONDARY }, on, tip) {
            app.focus_awake(!on);
        }
        return;
    }
    ui.g.circle(17.0, 19.0, 17.0, ink::FOCUS.alpha(0.15));
    ui.g.icon(icons::TIMER, 17.0, 19.0, 17.0, ink::FOCUS);
    ui.g.text("Start a focus session", rect(46.0, 0.0, 300.0, 20.0), font(14.0, 600), ink::PRIMARY, Align::Left);
    ui.g.text("The time stays up here while you work.", rect(46.0, 19.0, 320.0, 18.0), font(12.0, 400), ink::SECONDARY, Align::Left);
    let cy = 66.0;
    let mut x = 0.0;
    for m in [15u32, 25, 50] {
        let label = format!("{m} min");
        let cw = ui.chip_width(&label);
        if ui.chip(id("f", m as usize), x, cy, &label, Look::Plain) {
            app.focus_start(m);
        }
        x += cw + 6.0;
    }
    let sw = ui.chip_width("Start");
    if ui.chip(id("f-start", 0), w - sw, cy, "Start", Look::Main(ink::FOCUS)) {
        app.focus_start(app.focus.custom);
    }
    let x = w - sw - 8.0 - 84.0;
    ui.g.capsule(rect(x, cy - 13.0, 84.0, 26.0), ink::FILL);
    if ui.icon_button(id("f-less", 0), (x + 13.0, cy), 24.0, icons::MINUS, 10.0, ink::PRIMARY, false, "") {
        app.focus.custom = app.focus.custom.saturating_sub(5).max(5);
        app.redraw(Kind::Island);
    }
    if ui.icon_button(id("f-plus", 0), (x + 71.0, cy), 24.0, icons::PLUS, 10.0, ink::PRIMARY, false, "") {
        app.focus.custom = (app.focus.custom + 5).min(180);
        app.redraw(Kind::Island);
    }
    ui.g.text(&app.focus.custom.to_string(), rect(x + 26.0, cy - 13.0, 32.0, 26.0), font(13.0, 600), ink::PRIMARY, Align::Center);
}

// ---- Shelf ---------------------------------------------------------------------------

fn shelf(app: &mut App, ui: &mut Ui, w: f32, h: f32) {
    if app.shelf.files.is_empty() {
        return empty_box(ui, w, h - 2.0, icons::SHELF, "Drag files here", "Keep them close while you work. The originals stay where they are.");
    }
    let files = app.shelf.files.clone();
    ui.scroll(id("shelf", 0), rect(-4.0, -4.0, w + 8.0, 100.0), true, |ui, seen| {
        let mut x = 4.0;
        for (i, f) in files.iter().enumerate() {
            let r = rect(x, 4.0, 84.0, 90.0);
            x += 92.0;
            if r.right() < seen.x || r.x > seen.right() {
                continue;
            }
            let resp = ui.zone(id(f, 1), r);
            let hot = ui.ease(id(f, 2), if ui.over(r) { 1.0 } else { 0.0 }, 0.14);
            ui.g.fill_round(r, 14.0, ink::FILL.mix(ink::FILL_HOVER, hot));
            let pic = rect(r.cx() - 21.0, r.y + 9.0, 42.0, 42.0);
            match app.images.thumb(f, 96) {
                Some(b) => {
                    let k = (42.0 / b.w).min(42.0 / b.h);
                    ui.g.image(&b, pic.centered(b.w * k, b.h * k), 4.0);
                }
                None => ui.g.icon(icons::DOCUMENT, pic.cx(), pic.cy(), 24.0, ink::TERTIARY),
            }
            let name = sys::file_name(f);
            ui.g.text(&name, rect(r.x + 6.0, r.y + 58.0, r.w - 12.0, 24.0), font(11.0, 500), ink::SECONDARY, Align::Center);
            if resp.dragged {
                app.shelf_drag_out(vec![f.clone()]);
            } else if resp.double {
                sys::open(f);
            }
            if resp.context {
                app.shelf_menu(f.clone());
            }
            if resp.hover && !resp.down {
                ui.tip(r, resp, &name);
            }
            if hot > 0.3 && ui.icon_button(id(f, 3), (r.right() - 9.0, r.y + 9.0), 20.0, icons::CLOSE, 7.0, ink::PRIMARY, true, "") {
                app.shelf.files.remove(i.min(app.shelf.files.len() - 1));
                app.redraw(Kind::Island);
            }
        }
        x
    });
    let cy = h - 14.0;
    let n = files.len();
    let note = if app.shelf.note.is_empty() {
        format!("{n} item{} · drag out to use", if n == 1 { "" } else { "s" })
    } else {
        app.shelf.note.clone()
    };
    let cw = ui.chip_width("Clear");
    let sw = ui.chip_width("Send…");
    ui.g.text(&note, rect(0.0, cy - 9.0, w - cw - sw - 20.0, 18.0), font(11.0, 400), if app.shelf.note.is_empty() { ink::TERTIARY } else { ink::ALARM }, Align::Left);
    if ui.chip(id("sh-clear", 0), w - cw, cy, "Clear", Look::Plain) {
        app.shelf_clear();
    }
    if app.set.drop && ui.chip(id("sh-send", 0), w - cw - sw - 8.0, cy, "Send…", Look::Plain) {
        app.share_stage(files);
        app.select(Tab::Drop);
    }
}

/// Shown while files are dragged over the island.
pub fn drag_targets(app: &mut App, ui: &mut Ui, w: f32, h: f32) {
    let both = app.set.drop;
    let bw = if both { w / 2.0 - 5.0 } else { w };
    let target = |ui: &mut Ui, x: f32, on: bool, glyph: char, tint: Color, a: &str, b: &str| {
        let t = ui.ease(id("zone", x as usize), if on { 1.0 } else { 0.0 }, 0.14);
        let r = rect(x, 0.0, bw, h - 2.0);
        ui.g.fill_round(r, 16.0, Color::white(0.03).mix(tint.alpha(0.16), t));
        if on {
            ui.g.stroke_round(r, 16.0, 1.5, tint.alpha(0.8));
        } else {
            ui.g.stroke_dashed(r, 16.0, Color::white(0.2));
        }
        ui.g.icon(glyph, r.cx(), r.y + 28.0, 22.0 + 3.0 * t, ink::SECONDARY.mix(tint, t));
        ui.g.text(a, rect(x, 45.0, bw, 20.0), font(14.0, 600), ink::PRIMARY, Align::Center);
        ui.g.text(b, rect(x + 6.0, 65.0, bw - 12.0, 18.0), font(12.0, 400), ink::SECONDARY, Align::Center);
    };
    target(ui, 0.0, app.isl.drag == Some(Zone::Shelf), icons::SHELF, ink::FOCUS, "Shelf", "Keep it close");
    if both {
        target(ui, w / 2.0 + 5.0, app.isl.drag == Some(Zone::Drop), icons::SEND, ink::DROP, "Drop", "Send it to another device");
    }
}

// ---- Drop -----------------------------------------------------------------------------

fn drop(app: &mut App, ui: &mut Ui, w: f32, h: f32) {
    use crate::share::Phase;
    if let Some(Phase::Stopped(why)) = app.share.link.as_ref().map(|l| l.phase.clone()) {
        empty_box(ui, w, h - 2.0, icons::LINK, "Sharing stopped", &why);
        if ui.icon_button(id("d-gone", 0), (w - 18.0, 18.0), 24.0, icons::CLOSE, 8.0, ink::SECONDARY, false, "Close") {
            app.link_stop("");
        }
        return;
    }
    if let Some(l) = &app.share.link {
        // The code, on white so any phone can read it.
        let side = 116.0;
        let q = rect(0.0, 2.0, side, side);
        ui.g.fill_round(q, 12.0, Color::WHITE);
        let n = l.qr_side.max(1);
        let cell = (side - 14.0) / n as f32;
        for y in 0..l.qr_side {
            // Runs of dark squares, so there are no hairlines between them.
            let mut x = 0;
            while x < l.qr_side {
                let from = x;
                while x < l.qr_side && l.qr[y * l.qr_side + x] {
                    x += 1;
                }
                if x > from {
                    ui.g.fill(rect(q.x + 7.0 + from as f32 * cell, q.y + 7.0 + y as f32 * cell, (x - from) as f32 * cell, cell + 0.3), Color::BLACK);
                }
                x += 1;
            }
        }
        let x = side + 18.0;
        let tw = w - x;
        let name = if l.names.len() == 1 { l.names[0].clone() } else { format!("{} items", l.names.len()) };
        ui.g.text(&name, rect(x, 4.0, tw, 20.0), font(14.0, 600), ink::PRIMARY, Align::Left);
        let left = ((l.ends - sys::now()) / 60.0).ceil().max(0.0) as i64;
        let status = match &l.phase {
            Phase::Waiting => format!("Scan the code, or open the link in any browser · {left} min left"),
            Phase::Sending => format!("{} of {} · {}/s", sys::bytes(l.sent), sys::bytes(l.total), sys::bytes(l.speed as u64)),
            Phase::Done => format!("Downloaded{} · {left} min left", if l.downloads > 1 { format!(" {} times", l.downloads) } else { String::new() }),
            Phase::Stopped(s) => s.clone(),
        };
        ui.g.text(&status, rect(x, 24.0, tw, 18.0), font(12.0, 400), if l.phase == Phase::Done { ink::FOCUS } else { ink::SECONDARY }, Align::Left);
        if l.phase == Phase::Sending {
            let p = ui.ease(id("d-bar", 0), (l.sent as f64 / l.total.max(1) as f64).min(1.0) as f32, 0.15);
            ui.g.capsule(rect(x, 47.0, tw, 4.0), Color::white(0.12));
            ui.g.capsule(rect(x, 47.0, (tw * p).max(4.0), 4.0), ink::DROP);
        }
        let box_r = rect(x, 56.0, tw, 26.0);
        ui.g.fill_round(box_r, 8.0, ink::WELL);
        ui.g.text(&l.url, box_r.inset(10.0, 0.0), font(12.0, 500), ink::SECONDARY, Align::Left);
        let cw = ui.chip_width("Copy link");
        let copy = ui.chip(id("d-copy", 0), x, 104.0, "Copy link", Look::Main(ink::DROP));
        let stop = ui.chip(id("d-stop", 0), x + cw + 8.0, 104.0, "Stop sharing", Look::Plain);
        if copy {
            app.link_copy();
        }
        if stop {
            app.link_stop("");
        }
        return;
    }
    if app.share.staged.is_empty() {
        let b = app.share.error.clone().unwrap_or("Send to a nearby PC, or to any phone or computer with a link.".into());
        return empty_box(ui, w, h - 2.0, icons::SEND, "Drag files here to send them", &b);
    }
    // What will be sent
    let n = app.share.staged.len();
    let first = app.share.staged[0].clone();
    for k in (0..n.min(3)).rev() {
        let f = app.share.staged[k].clone();
        file_icon(app, ui, &f, rect(k as f32 * 7.0, 4.0, 32.0, 32.0));
    }
    let title = if n == 1 { sys::file_name(&first) } else { format!("{n} items") };
    let size = if app.share.staged_bytes > 0 { sys::bytes(app.share.staged_bytes) } else { "Ready to send".into() };
    two_lines(ui, rect(58.0, 0.0, w - 100.0, 40.0), &title, &size);
    if ui.icon_button(id("d-clear", 0), (w - 13.0, 20.0), 26.0, icons::CLOSE, 9.0, ink::PRIMARY, true, "Clear") {
        app.share_unstage();
        app.redraw(Kind::Island);
        return;
    }
    // Two ways to send
    let bw = w / 2.0 - 5.0;
    let way = |ui: &mut Ui, x: f32, glyph: char, tint: Color, a: &str, b: &str| {
        let r = rect(x, 50.0, bw, 64.0);
        let resp = ui.well(id("way", x as usize), r);
        let rr = r.inset(12.0, 0.0);
        ui.g.circle(rr.x + 18.0, r.cy(), 18.0, tint.alpha(0.18));
        ui.g.icon(glyph, rr.x + 18.0, r.cy(), 16.0, tint);
        two_lines(ui, rect(rr.x + 46.0, r.y, rr.w - 46.0, r.h), a, b);
        resp.clicked
    };
    let near = way(ui, 0.0, icons::NEARBY, ink::DROP, "Nearby PC or app", "Windows sharing");
    let link = way(ui, w / 2.0 + 5.0, icons::QR, ink::FOCUS, "Link", "Any phone or browser");
    if near {
        app.share_nearby();
    }
    if link && !app.share.preparing {
        app.share_link();
    }
    let line = app.share.error.clone().unwrap_or(if app.share.preparing {
        "Making the link…".into()
    } else {
        "Links work on the same network. If Windows Firewall asks, allow private networks.".into()
    });
    ui.g.text(&line, rect(0.0, 121.0, w, 18.0), font(11.0, 400), if app.share.error.is_some() { ink::ALARM } else { ink::TERTIARY }, Align::Left);
}

// ---- Undo -------------------------------------------------------------------------------

fn undo(app: &mut App, ui: &mut Ui, w: f32) {
    let list: Vec<_> = app.rec.actions.iter().take(60).cloned().collect();
    if list.is_empty() {
        ui.g.icon(icons::UNDO, w / 2.0, 32.0, 20.0, ink::SECONDARY);
        ui.g.text("Nothing to undo", rect(0.0, 48.0, w, 19.0), font(13.0, 600), ink::PRIMARY, Align::Center);
        ui.g.text("Apps you close, and files you move, rename or delete in File Explorer, wait here.", rect(0.0, 67.0, w, 18.0), font(12.0, 400), ink::SECONDARY, Align::Center);
    }
    let mut act: Option<Vec<u64>> = None;
    ui.scroll(id("undo", 0), rect(-4.0, -3.0, w + 8.0, 114.0), true, |ui, seen| {
        let mut x = 4.0;
        for a in &list {
            let r = rect(x, 5.0, 112.0, 100.0);
            x += 120.0;
            if r.right() < seen.x || r.x > seen.right() {
                continue;
            }
            let k = a.id as usize;
            let resp = ui.zone(id("un", k), r);
            let t = ui.ease(id("un-h", k), if resp.hover { 1.0 } else { 0.0 }, 0.15);
            ui.g.fill_round(r, 14.0, ink::FILL.mix(ink::FILL_HOVER, t));
            ui.g.stroke_round(r, 14.0, 0.6, Color::white(0.06 + 0.12 * t));
            let pic = rect(r.cx() - 18.0, r.y + 9.0, 36.0, 36.0);
            let from = a.app.clone().or_else(|| a.moves.first().map(|m| m.to.clone())).unwrap_or_default();
            file_icon(app, ui, &from, pic);
            ui.g.circle(pic.right(), pic.bottom() - 3.0, 8.5, Color::grey(0.28));
            let g = match a.what {
                What::Closed => icons::CLOSE,
                What::Moved => icons::MOVE,
                What::Renamed => icons::RENAME,
                What::Deleted => icons::DELETE,
            };
            ui.g.icon(g, pic.right(), pic.bottom() - 3.0, if a.what == What::Closed { 6.5 } else { 9.0 }, Color::WHITE);
            ui.g.text(&a.name, rect(r.x + 8.0, r.y + 51.0, r.w - 16.0, 18.0), font(11.0, 600), ink::PRIMARY, Align::Center);
            let foot = rect(r.x + 8.0, r.bottom() - 25.0, r.w - 16.0, 18.0);
            let small = font(10.0, 500);
            ui.fade(1.0 - t, |ui| {
                ui.g.text(a.label(), foot, small, ink::SECONDARY, Align::Left);
                ui.g.text(&sys::ago(a.at), foot, small, ink::SECONDARY, Align::Right);
            });
            if t > 0.01 {
                ui.fade(t, |ui| {
                    let b = rect(r.x + 5.0, r.bottom() - 27.0 + 6.0 * (1.0 - t), r.w - 10.0, 22.0);
                    ui.g.capsule(b, Color::white(0.94));
                    ui.g.text(a.undo_label(), b, font(11.0, 600), Color::BLACK, Align::Center);
                });
            }
            if resp.clicked {
                act = Some(vec![a.id]);
            }
            if resp.context {
                undo_menu(app, a.id);
            }
        }
        x
    });
    let cy = 133.0;
    let note = if !list.is_empty() {
        "Click anything to bring it back".to_string()
    } else {
        format!("Kept for {}, only on this PC", if app.set.history_hours > 24 { "7 days" } else { "24 hours" })
    };
    ui.g.text(&note, rect(0.0, cy - 9.0, 300.0, 18.0), font(11.0, 400), ink::SECONDARY, Align::Left);
    let label = "Undo last   Ctrl+Alt+Z";
    let bw = ui.chip_width(label);
    if ui.chip(id("undo-last", 0), w - bw, cy, label, if list.is_empty() { Look::Off } else { Look::Plain }) {
        app.undo_last();
    }
    if let Some(ids) = act {
        app.undo(ids);
    }
}

fn undo_menu(app: &mut App, which: u64) {
    let Some(i) = app.rec.actions.iter().position(|a| a.id == which) else { return };
    let a = app.rec.actions[i].clone();
    let all: Vec<u64> = app.rec.actions[..=i].iter().map(|a| a.id).collect();
    let mut m = vec![item(a.undo_label(), move |app| app.undo(vec![which]))];
    if all.len() > 1 {
        m.push(item(&format!("Undo everything back to here ({})", all.len()), move |app| app.undo(all)));
    }
    if let (true, Some(p)) = (matches!(a.what, What::Moved | What::Renamed), a.moves.first().map(|m| m.to.clone())) {
        m.push(item("Show in folder", move |_| sys::reveal(&p)));
    }
    m.push(MenuItem::Line);
    m.push(item("Forget this", move |app| app.forget(which)));
    app.menu(m);
}

// ---- Devices -----------------------------------------------------------------------------

fn device_rows(app: &App) -> f32 {
    let (a, b) = (app.dev.connected().count(), app.dev.others().count());
    46.0 * (1 + a + b) as f32 + if b > 0 { 24.0 } else { 0.0 } - 4.0
}

fn devices(app: &mut App, ui: &mut Ui, w: f32, h: f32) {
    let connected: Vec<Device> = app.dev.connected().cloned().collect();
    let others: Vec<Device> = app.dev.others().cloned().collect();
    let note = app.dev.note.clone();
    let list = if note.is_empty() { h } else { h - 20.0 };
    let mut act: Option<(String, bool)> = None;
    let pc = std::env::var("COMPUTERNAME").unwrap_or("This PC".into());
    let p = &app.power;
    let state = match (p.has_battery, p.plugged, p.charging) {
        (false, ..) => "This PC".to_string(),
        (_, true, true) => format!("Charging · {}%", p.percent),
        (_, true, false) => format!("Plugged in · {}%", p.percent),
        _ => format!("On battery · {}%", p.percent),
    };
    let glyph = if p.has_battery { icons::LAPTOP } else { icons::PC };
    ui.scroll(id("devs", 0), rect(0.0, 0.0, w, list), false, |ui, _| {
        let mut y = 0.0;
        let mut row = |ui: &mut Ui, n: usize, glyph: char, name: &str, detail: &str, dim: bool| {
            let r = rect(0.0, y, w - 6.0, 42.0);
            let resp = ui.zone(id("dev", n), r);
            let t = ui.ease(id("dev", n), if resp.hover { 1.0 } else { 0.0 }, 0.14);
            ui.g.fill_round(r, 12.0, ink::FILL.alpha(t));
            ui.g.push_alpha(if dim { 0.8 } else { 1.0 });
            ui.g.circle(24.0, r.cy(), 16.0, ink::FILL);
            ui.g.icon(glyph, 24.0, r.cy(), 16.0, ink::PRIMARY);
            ui.g.text(name, rect(52.0, y + 3.0, w - 190.0, 19.0), font(13.0, 600), ink::PRIMARY, Align::Left);
            ui.g.text(detail, rect(52.0, y + 21.0, w - 190.0, 16.0), font(11.0, 400), ink::TERTIARY, Align::Left);
            ui.g.pop_alpha();
            y += 46.0;
            r
        };
        row(ui, 0, glyph, &pc, &state, false);
        for (i, d) in connected.iter().enumerate() {
            let r = row(ui, 1 + i, d.glyph(), &d.name, if d.audio() { "Connected · audio" } else { "Connected" }, false);
            let mut x = r.right() - 14.0;
            if d.audio() {
                if ui.icon_button(id("dev-x", i), (x, r.cy()), 24.0, icons::CLOSE, 8.0, ink::SECONDARY, false, "Disconnect") {
                    act = Some((d.id.clone(), false));
                }
                x -= 18.0;
            }
            if let Some(b) = d.battery {
                let pill = rect(x - 46.0, r.cy() - 11.0, 46.0, 22.0);
                ui.g.capsule(pill, ink::FILL);
                ui.g.text(&format!("{b}%"), pill, font(11.0, 600), if b <= 20 { ink::RED } else { ink::PRIMARY }, Align::Center);
            }
        }
        let mut shift = 0.0;
        if !others.is_empty() {
            let y0 = 46.0 * (1 + connected.len()) as f32;
            ui.g.text("Other devices", rect(8.0, y0 + 2.0, 200.0, 18.0), font(11.0, 600), ink::TERTIARY, Align::Left);
            shift = 24.0;
        }
        ui.offset(0.0, shift, |ui| {
            for (i, d) in others.iter().enumerate() {
                let r = row(ui, 100 + i, d.glyph(), &d.name, "Not connected", true);
                let bw = ui.chip_width("Connect");
                if ui.chip(id("dev-c", i), r.right() - bw - 6.0, r.cy(), "Connect", Look::Plain) {
                    act = Some((d.id.clone(), true));
                }
            }
        });
        46.0 * (1 + connected.len() + others.len()) as f32 + shift - 4.0
    });
    ui.g.text(&note, rect(8.0, h - 18.0, w - 16.0, 18.0), font(11.0, 400), ink::SECONDARY, Align::Left);
    if let Some((which, on)) = act {
        app.device_switch(&which, on);
        app.redraw(Kind::Island);
    }
}

// ---- Shortcuts -----------------------------------------------------------------------------

fn help(app: &mut App, ui: &mut Ui, w: f32) {
    let mut y = 0.0;
    if !app.set.welcomed {
        ui.g.text("Welcome to Peekaboo. Here's how to get around.", rect(0.0, 0.0, w, 22.0), font(14.0, 600), ink::PRIMARY, Align::Left);
        y = 30.0;
    }
    let head = font(11.0, 600);
    ui.g.text("Shortcuts", rect(0.0, y, 100.0, 15.0), head, ink::TERTIARY, Align::Left);
    ui.g.text("On the island", rect(250.0, y, 150.0, 15.0), head, ink::TERTIARY, Align::Left);
    y += 20.0;
    let f = font(12.0, 400);
    for (i, (_, name)) in crate::panes::SHORTCUTS.iter().enumerate() {
        let keys = app.keys(i);
        let r = rect(-6.0, y + i as f32 * HELP_ROW, 238.0, HELP_ROW);
        let resp = ui.zone(id("key", i), r);
        if resp.hover {
            ui.g.fill_round(r, 8.0, ink::FILL);
        }
        ui.g.text(name, rect(0.0, r.y, 130.0, HELP_ROW - 1.0), f, ink::PRIMARY, Align::Left);
        let kf = font(11.0, 500);
        let kw = ui.g.width(keys, kf) + 14.0;
        let k = rect(226.0 - kw, r.y + 3.0, kw, 19.0);
        ui.g.fill_round(k, 6.0, ink::FILL);
        ui.g.text(keys, k, kf, if resp.hover { ink::PRIMARY } else { ink::SECONDARY }, Align::Center);
        if resp.clicked {
            app.later(move || {
                crate::app::with(|app| app.shortcut(i as i32 + 1));
            });
        }
    }
    let mut rows = Vec::new();
    if app.set.hover_open {
        rows.push((icons::POINTER, "Rest the pointer here to open it"));
    }
    if app.set.gestures {
        rows.push((icons::SWIPE_X, "Swipe sideways to change song"));
        rows.push((icons::SWIPE_Y, "Scroll to open or close"));
    }
    rows.push((icons::SHELF, "Drag files in to keep or send"));
    rows.push((icons::MOVE_ALL, "Drag it to move it"));
    rows.push((icons::PIN, "Pin it to keep it open"));
    rows.push((icons::MIXER, "Set each app's volume in Now Playing"));
    for (i, (g, t)) in rows.iter().enumerate() {
        let ry = y + i as f32 * HELP_ROW;
        ui.g.icon(*g, 258.0, ry + 12.0, 13.0, ink::SECONDARY);
        ui.g.text(t, rect(276.0, ry, w - 276.0, HELP_ROW - 1.0), f, ink::PRIMARY, Align::Left);
    }
}
