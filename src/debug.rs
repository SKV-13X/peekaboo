//! For developers, in debug builds only: made-up content and pictures of our own windows.
//! `peekaboo://debug?do=demo`, `?do=tab&tab=focus`, `?do=snap&pane=island&path=C:\x.png`

use std::path::Path;

use crate::app::{App, Kind};
use crate::bluetooth::{Class, Device};
use crate::calendar::Meeting;
use crate::island::{Hud, Peek, Tab, Zone};
use crate::settings::Style;
use crate::sys;

impl App {
    pub fn debug(&mut self, q: &[(String, String)]) {
        let get = |k: &str| q.iter().find(|x| x.0 == k).map(|x| x.1.as_str()).unwrap_or_default();
        match get("do") {
            "demo" => {
                let now = sys::now();
                self.set.welcomed = true;
                self.set.tips = false;
                self.cal.next = Some(Meeting {
                    id: "1".into(),
                    title: "Design review".into(),
                    start: now + 720.0,
                    end: now + 2520.0,
                    location: "Room 4".into(),
                    join: Some("https://meet.google.com/abc".into()),
                    all_day: false,
                });
                let d = |n: &str, class, connected, battery| Device { id: n.into(), name: n.into(), class, connected, battery };
                self.dev.list = vec![
                    d("Headphones", Class::Headphones, true, Some(80)),
                    d("Mouse", Class::Mouse, true, Some(15)),
                    d("Earbuds", Class::Headphones, false, None),
                    d("Kitchen speaker", Class::Speaker, false, None),
                ];
                self.dev.last = self.dev.list.first().cloned();
                self.notice("Build finished", "peekaboo · 0 errors", "");
                self.live.visible = None;
                // The artwork then stands in for the icon of the program that plays.
                self.media.app_icon = None;
            }
            "tab" => {
                let t = match get("tab") {
                    "today" => Tab::Today,
                    "focus" => Tab::Focus,
                    "shelf" => Tab::Shelf,
                    "drop" => Tab::Drop,
                    "undo" => Tab::Undo,
                    "devices" => Tab::Devices,
                    "tasks" => Tab::Tasks,
                    "spaces" => Tab::Spaces,
                    "help" => Tab::Help,
                    _ => Tab::Media,
                };
                self.open_tab(t);
                self.isl.stay = true;
                self.watch_clicks();
            }
            "close" => self.collapse(),
            "drag" => self.isl.drag = Some(Zone::Drop),
            "nodrag" => self.isl.drag = None,
            "focus" => self.focus_start(25),
            "nofocus" => self.focus_reset(),
            "privacy" => self.privacy_toggle(),
            "hud" => self.hud(Hud::Volume, 0.62, false),
            "charge" => self.hud(Hud::Battery, 0.7, true),
            "peek" => {
                self.peek(
                    match get("what") {
                        "device" => Peek::Device,
                        "privacy" => Peek::Privacy,
                        _ => Peek::Track,
                    },
                    6.0,
                );
            }
            "light" => self.light_play(crate::light::Glow::Plug),
            "style" => {
                self.set.style = match get("style") {
                    "glass" => Style::Glass,
                    "floating" => Style::Floating,
                    _ => Style::Notch,
                }
            }
            "settings" => self.open_settings(get("page").parse().unwrap_or(0)),
            "closesettings" => self.pane_close(Kind::Settings),
            "shelf" => self.shelf_add(q.iter().filter(|x| x.0 == "path").map(|x| x.1.replace('/', "\\")).collect()),
            "stage" => self.share_stage(q.iter().filter(|x| x.0 == "path").map(|x| x.1.replace('/', "\\")).collect()),
            "link" => self.share_link(),
            // The card only, with no server behind it.
            "fakelink" => {
                let url = "http://192.168.1.20:52814/k3Jx9QmZr2vT7wYb1LcN8A/".to_string();
                if let Ok(q) = qrcodegen::QrCode::encode_text(&url, qrcodegen::QrCodeEcc::Medium) {
                    let n = q.size();
                    self.share.link = Some(crate::share::LinkInfo {
                        url,
                        ends: sys::now() + 1700.0,
                        qr: (0..n * n).map(|i| q.get_module(i % n, i / n)).collect(),
                        qr_side: n as usize,
                        names: vec!["Holiday photos.zip".into()],
                        total: 48_000_000,
                        sent: if get("sent").is_empty() { 0 } else { 21_000_000 },
                        speed: 12_400_000.0,
                        downloads: 0,
                        phase: if get("sent").is_empty() { crate::share::Phase::Waiting } else { crate::share::Phase::Sending },
                    });
                }
            }
            "note" => self.note_open(true),
            "hidenote" => self.note_hide(),
            "clip" => self.clip_toggle(),
            "caught" => self.caught(crate::catch::Caught {
                path: get("path").replace('/', "\\"),
                shot: get("shot") == "1",
                kept: get("kept") != "0",
            }),
            "type" => {
                self.shortcut(6);
                for c in get("text").chars() {
                    self.entry_char(c);
                }
            }
            "enter" => {
                self.entry_char('\r');
            }
            "hover" => self.pointer(true),
            "leave" => self.pointer(false),
            "line" => (self.set.shrink, self.isl.maximised) = (crate::settings::Tuck::Idle, true),
            "at" => {
                self.set.at_x = get("x").parse().unwrap_or(0.5);
                self.set.at_y = get("y").parse().unwrap_or(0.0);
                self.set.on_taskbar = get("y") == "bar" || get("y") == "tray";
                self.set.by_tray = get("y") == "tray";
                self.place_island();
            }
            "size" => (self.set.rest_w, self.set.rest_h) = (get("w").parse().unwrap_or(84.0), get("h").parse().unwrap_or(14.0)),
            // Picks the island up by its middle and carries it, in pixels, without the real pointer.
            "carry" => {
                let n = |k: &str| get(k).parse::<i32>().unwrap_or(0);
                let s = self.island_spot();
                let c = |x, y| windows::Win32::Foundation::POINT { x, y };
                self.isl.grab = Some(crate::island::Grab { off: (0, 10), from: (s.0, s.1 + 10), moved: false });
                for i in 1..=8 {
                    self.island_dragged(c(s.0 + (n("x") - s.0) * i / 8, s.1 + 10 + (n("y") - s.1 - 10) * i / 8));
                }
                self.island_dropped();
                let _ = std::fs::write(sys::data_dir().join("spot.txt"), format!("{:?} x={} y={} bar={} tray={}", self.island_spot(), self.set.at_x, self.set.at_y, self.set.on_taskbar, self.set.by_tray));
            }
            "icons" => {
                self.isl.tray_left = get("x").parse().ok();
                self.place_island();
            }
            "mic" => self.mic_toggle(),
            "space" => self.space_open(get("id").parse().unwrap_or(1)),
            "savespace" => self.space_save(get("name")),
            "mixer" => self.mixer_open(true),
            "quit" => self.quit(),
            "snap" => {
                let k = match get("pane") {
                    "settings" => Kind::Settings,
                    "clip" => Kind::Clip,
                    "note" => Kind::Note,
                    "light" => Kind::Light,
                    _ => Kind::Island,
                };
                if let Some(p) = self.panes.get(&k) {
                    let mut px = p.canvas.pixels();
                    // With clear=1 they stay see-through.
                    if p.layered && get("clear") != "1" {
                        // Over a mid grey-blue, so shadows and see-through parts show.
                        for c in px.px.chunks_exact_mut(4) {
                            let a = 255 - c[3] as u32;
                            for (v, b) in c.iter_mut().zip([110u32, 90, 80]) {
                                *v = (*v as u32 + b * a / 255).min(255) as u8;
                            }
                            c[3] = 255;
                        }
                    }
                    let _ = px.save_png(Path::new(get("path")));
                }
                let state = format!(
                    "hidden={} full={} max={} inside={} open={} timers={:?} anim={}\n",
                    self.isl.hidden(), self.isl.fullscreen, self.isl.maximised, self.isl.inside, self.isl.open,
                    self.timers.iter().map(|t| t.1).collect::<Vec<_>>(), self.animating()
                );
                let _ = std::fs::write(Path::new(get("path")).with_extension("txt"), state);
            }
            _ => {}
        }
        self.redraw(Kind::Island);
        self.redraw(Kind::Settings);
    }
}
