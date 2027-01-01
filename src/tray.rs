//! The icon by the clock and its menu. During a focus session it becomes a progress ring.

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{choice, item, App, MenuItem, WM_TRAY};
use crate::gfx::*;
use crate::pixels::Pixels;

#[derive(Default)]
pub struct Tray {
    icon: Option<HICON>,
    /// Which picture is showing: None for the app icon, or how far the ring is.
    step: Option<u32>,
    added: bool,
}

fn small() -> i32 {
    unsafe { GetSystemMetrics(SM_CXSMICON).max(16) }
}

pub fn app_icon(size: i32) -> Option<HICON> {
    unsafe {
        let m = GetModuleHandleW(None).ok()?;
        LoadImageW(Some(m.into()), PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR).ok().map(|h| HICON(h.0))
    }
}

fn to_icon(p: &Pixels) -> Option<HICON> {
    unsafe {
        let mask = vec![0u8; ((p.w + 15) / 16 * 2 * p.h) as usize];
        let colour = CreateBitmap(p.w as i32, p.h as i32, 1, 32, Some(p.px.as_ptr() as *const _));
        let mask = CreateBitmap(p.w as i32, p.h as i32, 1, 1, Some(mask.as_ptr() as *const _));
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: colour };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(colour.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

impl Tray {
    fn data(&self, host: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: host, uID: 1, ..Default::default() }
    }

    fn show(&mut self, host: HWND, icon: HICON, tip: &str) {
        let mut d = self.data(host);
        d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = icon;
        for (a, b) in d.szTip.iter_mut().zip(tip.encode_utf16().take(120)) {
            *a = b;
        }
        unsafe {
            self.added = Shell_NotifyIconW(if self.added { NIM_MODIFY } else { NIM_ADD }, &d).as_bool();
            if let Some(old) = self.icon.replace(icon) {
                let _ = DestroyIcon(old);
            }
        }
    }

    /// Explorer restarted, so the icon has to be added again.
    pub fn lost(&mut self) {
        self.added = false;
        self.step = Some(u32::MAX);
    }

    pub fn remove(&mut self, host: HWND) {
        if self.added {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.data(host));
            }
            self.added = false;
        }
    }
}

impl App {
    pub fn tray_refresh(&mut self) {
        let step = (self.focus.running() || self.focus.paused()).then(|| (self.focus.progress() * 24.0) as u32);
        if step == self.tray.step && self.tray.added {
            return;
        }
        self.tray.step = step;
        let host = self.host;
        let size = small();
        match step {
            None => {
                if let Some(i) = app_icon(size) {
                    self.tray.show(host, i, "Peekaboo");
                }
            }
            Some(s) => {
                let Ok(c) = Canvas::new(size, size, size as f32 / 16.0) else { return };
                let Some(g) = self.gfx.as_mut() else { return };
                g.begin(&c, None, Color::CLEAR);
                g.circle(8.0, 8.0, 8.0, Color(0.05, 0.05, 0.05, 0.9));
                g.ring((8.0, 8.0), 13.0, 3.0, s as f32 / 24.0, ink::FOCUS, Color::white(0.3));
                g.end();
                if let Some(i) = to_icon(&c.pixels()) {
                    let tip = format!("Peekaboo · {} min left", (self.focus.remaining() / 60.0).ceil() as i64);
                    self.tray.show(host, i, &tip);
                }
            }
        }
    }

    pub fn tray_menu(&mut self) {
        let mut m = vec![item(&format!("Open island\t{}", self.keys(0)), |a| a.toggle())];
        if self.set.clipboard {
            m.push(item("Clipboard\tCtrl+Alt+V", |a| a.clip_toggle()));
        }
        m.push(item("New note\tCtrl+Alt+N", |a| a.note_open(false)));
        if self.set.undo {
            m.push(item("Undo last\tCtrl+Alt+Z", |a| a.undo_last()));
        }
        m.push(MenuItem::Line);
        m.push(choice("Privacy mode\tCtrl+Alt+P", self.privacy.on, |a| a.privacy_toggle()));
        m.push(MenuItem::Line);
        m.push(item("Settings…", |a| a.open_settings(0)));
        m.push(item("Quit Peekaboo", |a| a.quit()));
        self.menu(m);
    }
}
