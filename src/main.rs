//! Peekaboo. One process, one window that matters, nothing running at rest.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod alerts;
mod app;
mod audio;
mod bluetooth;
mod browser;
mod calendar;
mod calls;
mod cards;
mod catch;
mod clip_win;
mod clipboard;
#[cfg(debug_assertions)]
mod debug;
mod entry;
mod focus;
mod gfx;
mod icons;
mod images;
mod island;
mod light;
mod live;
mod media;
mod mixer;
mod note;
mod panes;
mod pixels;
mod power;
mod privacy;
mod recents;
mod settings;
mod settings_win;
mod share;
mod shelf;
mod spaces;
mod sys;
mod tips;
mod todo;
mod tray;
mod ui;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::*;

use app::{with, App, T};
use settings::Settings;

/// If Peekaboo is already running, passes on what was asked and returns true.
fn hand_over(ask: &str) -> bool {
    unsafe {
        let name = if std::env::var_os("PEEKABOO_DATA").is_some() { w!("Local\\Peekaboo.Test") } else { w!("Local\\Peekaboo") };
        // Kept open for as long as this process lives.
        let Ok(_mutex) = CreateMutexW(None, true, name) else { return false };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return false;
        }
        if ask.is_empty() {
            return true;
        }
        if let Ok(h) = FindWindowW(w!("PeekabooHost"), sys::host_title()) {
            let _ = AllowSetForegroundWindow(sys::window_pid(h));
            let text = sys::wide(ask);
            let data = COPYDATASTRUCT { dwData: 0x5645, cbData: (text.len() * 2) as u32, lpData: text.as_ptr() as *mut _ };
            SendMessageTimeoutW(h, WM_COPYDATA, WPARAM(0), LPARAM(&data as *const _ as isize), SMTO_ABORTIFHUNG, 2000, None);
        }
        true
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let uri = args.iter().find(|a| a.to_ascii_lowercase().starts_with("peekaboo:")).cloned();
    let quiet = args.iter().any(|a| a == "--quiet");
    if hand_over(uri.as_deref().unwrap_or(if quiet { "" } else { "peekaboo://" })) {
        return;
    }
    if let Err(e) = run(uri) {
        unsafe {
            let text = windows::core::HSTRING::from(format!("Peekaboo couldn't start.\n\n{e}"));
            MessageBoxW(None, &text, w!("Peekaboo"), MB_ICONERROR);
        }
    }
}

fn run(uri: Option<String>) -> windows::core::Result<()> {
    unsafe {
        OleInitialize(None)?;
        if !panes::register_classes() {
            return Err(windows::core::Error::from_win32());
        }
        let host = panes::create_host()?;
        app::set_host(host);
        let set = Settings::load();
        app::install(App::new(host, set)?);
        with(|a| a.begin());
        panes::listen(host);
        if let Some(u) = uri {
            with(|a| a.open_uri(&u));
        }

        let mut m = MSG::default();
        'run: loop {
            if with(|a| a.animating()).unwrap_or(false) {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    if m.message == WM_QUIT {
                        break 'run;
                    }
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
                let t = Instant::now();
                with(|a| a.draw_all());
                // Wait for the screen, so there is one picture per refresh.
                let _ = DwmFlush();
                if t.elapsed() < Duration::from_millis(3) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            } else {
                if GetMessageW(&mut m, None, 0, 0).0 <= 0 {
                    break;
                }
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
                with(|a| a.draw_all());
            }
        }

        with(|a| {
            let host = a.host;
            a.tray.remove(host);
            a.link_stop("");
            a.note_hide();
            a.catch_stop();
            a.mic_release();
            a.todo_save();
            a.set.save();
        });
        app::uninstall();
        OleUninitialize();
    }
    Ok(())
}

impl App {
    fn new(host: HWND, set: Settings) -> windows::core::Result<App> {
        Ok(App {
            host,
            gfx: Some(gfx::Gfx::new()?),
            reduce_motion: panes::reduced_motion(),
            panes: HashMap::new(),
            isl: Default::default(),
            media: media::Media::start(),
            audio: audio::Audio::start(),
            power: power::Power::start(host),
            focus: focus::Focus::new(&set),
            live: Default::default(),
            cal: Default::default(),
            shelf: Default::default(),
            share: Default::default(),
            rec: recents::Recents::load(),
            dev: Default::default(),
            clip: clipboard::Clipboard::load(),
            note: note::Notes::load(),
            privacy: Default::default(),
            light: Default::default(),
            tray: Default::default(),
            prefs: Default::default(),
            tips: Default::default(),
            catch: Default::default(),
            calls: Default::default(),
            mixer: Default::default(),
            todo: todo::Todo::load(),
            entry: Default::default(),
            spaces: spaces::Spaces::load(),
            images: Default::default(),
            drawing: None,
            modal: false,
            timers: Vec::new(),
            jobs: Vec::new(),
            set,
        })
    }

    fn begin(&mut self) {
        self.follow_tray();
        self.create_island();
        (self.prefs.taken, self.prefs.moved) = panes::hotkeys(self.host);
        self.tray_refresh();
        self.recents_start();
        self.privacy_start();
        self.catch_start();
        self.mic_release();
        self.focus_tick();
        self.alarm_due();
        self.after(T::Calendar, 1.0);
        self.after(T::Devices, 2.0);
        self.after(T::Prune, 30.0);
        self.after(T::Fullscreen, 0.2);
        if !self.set.welcomed {
            // Say hello once.
            self.later(|| {
                with(|a| a.open_tab(island::Tab::Help));
            });
        }
    }
}
