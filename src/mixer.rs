//! A volume for each app that has sound open. Read when the mixer is opened, and now and
//! then while it's on screen. Nothing is kept once it closes.

use windows::core::Interface;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use crate::app::{App, Kind, T};
use crate::gfx::*;
use crate::ui::*;
use crate::{icons, recents, sys};

pub struct Channel {
    pub name: String,
    pub exe: String,
    pub level: f32,
    pub muted: bool,
    /// An app can have several sounds open. They move together.
    parts: Vec<ISimpleAudioVolume>,
}

#[derive(Default)]
pub struct Mixer {
    pub open: bool,
    pub list: Vec<Channel>,
}

pub const ROW: f32 = 38.0;

fn read() -> windows::core::Result<Vec<Channel>> {
    let mut out: Vec<Channel> = Vec::new();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let d = en.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let all = d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)?.GetSessionEnumerator()?;
        for i in 0..all.GetCount()? {
            let Ok(s) = all.GetSession(i) else { continue };
            let (Ok(c), Ok(v)) = (s.cast::<IAudioSessionControl2>(), s.cast::<ISimpleAudioVolume>()) else { continue };
            if s.GetState().is_ok_and(|s| s == AudioSessionStateExpired) {
                continue;
            }
            let system = c.IsSystemSoundsSession() == windows::Win32::Foundation::S_OK;
            let exe = if system { String::new() } else { sys::process_path(c.GetProcessId().unwrap_or(0)).unwrap_or_default() };
            if !system && exe.is_empty() {
                continue;
            }
            let (level, muted) = (v.GetMasterVolume().unwrap_or(1.0), v.GetMute().is_ok_and(|m| m.as_bool()));
            match out.iter_mut().find(|x| x.exe.eq_ignore_ascii_case(&exe)) {
                Some(x) => x.parts.push(v),
                None => out.push(Channel {
                    name: if system { "System sounds".into() } else { recents::app_name(&exe) },
                    exe,
                    level,
                    muted,
                    parts: vec![v],
                }),
            }
        }
    }
    // System sounds last, the rest by name, so rows don't jump about.
    out.sort_by_key(|c| (c.exe.is_empty(), c.name.to_lowercase()));
    Ok(out)
}

impl App {
    pub fn mixer_open(&mut self, on: bool) {
        self.mixer.open = on;
        self.mixer_read();
        self.redraw(Kind::Island);
    }

    /// Looks again while it's on screen, and lets go of everything when it isn't.
    pub fn mixer_read(&mut self) {
        if self.mixer.open && self.isl.open {
            if !self.panes.get(&Kind::Island).is_some_and(|p| p.ui.holding()) {
                self.mixer.list = read().unwrap_or_default();
            }
            self.after(T::Mixer, 1.5);
            self.redraw(Kind::Island);
        } else {
            self.mixer = Mixer::default();
        }
    }

    pub fn mixer_height(&self) -> f32 {
        40.0 + (self.mixer.list.len().clamp(1, 5) as f32) * ROW
    }

    pub fn mixer_draw(&mut self, ui: &mut Ui, w: f32, h: f32) {
        ui.g.text("App volumes", rect(4.0, 0.0, 200.0, 26.0), font(14.0, 600), ink::PRIMARY, Align::Left);
        let bw = ui.chip_width("Done");
        if ui.chip(id("mix-done", 0), w - bw, 13.0, "Done", Look::Plain) {
            self.mixer_open(false);
            return;
        }
        if self.mixer.list.is_empty() {
            ui.g.text("No app has sound open right now.", rect(4.0, 40.0, w, 30.0), font(12.5, 400), ink::SECONDARY, Align::Left);
            return;
        }
        let mut again = false;
        let Mixer { list, .. } = &mut self.mixer;
        let images = &mut self.images;
        ui.scroll(id("mix", 0), rect(0.0, 36.0, w, h - 36.0), false, |ui, _| {
            for (i, c) in list.iter_mut().enumerate() {
                let cy = i as f32 * ROW + ROW / 2.0;
                let pic = rect(4.0, cy - 11.0, 22.0, 22.0);
                match (!c.exe.is_empty()).then(|| images.icon(&c.exe, 64)).flatten() {
                    Some(b) => ui.g.image(&b, pic, 0.0),
                    None => ui.g.icon(icons::SPEAKER, pic.cx(), cy, 15.0, ink::SECONDARY),
                }
                ui.g.text(&c.name, rect(38.0, cy - 10.0, 150.0, 20.0), font(13.0, 500), ink::PRIMARY, Align::Left);
                let glyph = if c.muted || c.level < 0.005 { icons::MUTE } else { icons::VOLUME_2 };
                if ui.icon_button(id("mix-m", i), (210.0, cy), 28.0, glyph, 15.0, ink::SECONDARY, false, "") {
                    c.muted = !c.muted;
                    for p in &c.parts {
                        unsafe {
                            let _ = p.SetMute(c.muted, std::ptr::null());
                        }
                    }
                    again = true;
                }
                let shown = if c.muted { 0.0 } else { c.level };
                if let Some((v, _)) = ui.slider(id("mix-s", i), rect(232.0, cy - 9.0, w - 232.0 - 58.0, 18.0), shown, Color::white(0.9)) {
                    (c.level, c.muted) = (v, false);
                    for p in &c.parts {
                        unsafe {
                            let _ = p.SetMasterVolume(v, std::ptr::null());
                            let _ = p.SetMute(false, std::ptr::null());
                        }
                    }
                    again = true;
                }
                ui.g.text(&format!("{}%", (shown * 100.0).round()), rect(w - 54.0, cy - 10.0, 44.0, 20.0), font(12.0, 500), ink::TERTIARY, Align::Right);
            }
            list.len() as f32 * ROW
        });
        if again {
            self.redraw(Kind::Island);
        }
    }
}
