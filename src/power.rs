//! Battery, charging, brightness, sleep and lock.

use windows::core::GUID;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Power::*;
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_WINDOW_HANDLE;

use crate::app::{App, Kind};
use crate::island::Hud;
use crate::light::Glow;

const ACDC: GUID = GUID::from_u128(0x5d3e9a59_e9d5_4b00_a6bd_ff34ff516548);
const PERCENT: GUID = GUID::from_u128(0xa7ad8041_b45a_4cae_87a3_eecbb468a9e1);
const DISPLAY: GUID = GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);
const BRIGHTNESS: GUID = GUID::from_u128(0xaded5e82_b909_4619_9949_f5d71dac0bcb);

#[derive(Default)]
pub struct Power {
    pub has_battery: bool,
    pub percent: i32,
    pub plugged: bool,
    pub charging: bool,
    pub display_off: bool,
    warned: bool,
    seen_brightness: Option<u32>,
    ready: bool,
}

impl Power {
    pub fn start(host: HWND) -> Power {
        unsafe {
            for g in [&ACDC, &PERCENT, &DISPLAY, &BRIGHTNESS] {
                let _ = RegisterPowerSettingNotification(host.into(), g, DEVICE_NOTIFY_WINDOW_HANDLE);
            }
            let _ = WTSRegisterSessionNotification(host, NOTIFY_FOR_THIS_SESSION);
        }
        let mut p = Power::default();
        p.read();
        p.ready = true;
        p
    }

    fn read(&mut self) {
        let mut s = SYSTEM_POWER_STATUS::default();
        if unsafe { GetSystemPowerStatus(&mut s) }.is_ok() {
            self.has_battery = s.BatteryFlag & 128 == 0 && s.BatteryFlag != 255;
            self.percent = if s.BatteryLifePercent <= 100 { s.BatteryLifePercent as i32 } else { 100 };
            self.plugged = s.ACLineStatus == 1;
            self.charging = s.BatteryFlag & 8 != 0;
        }
    }

    pub fn glyph(&self) -> char {
        crate::icons::battery(self.percent, self.plugged)
    }
}

impl App {
    pub fn power_news(&mut self) {
        let was = self.power.plugged;
        self.power.read();
        let p = &self.power;
        if p.has_battery && p.ready {
            let (level, plugged) = (p.percent as f32 / 100.0, p.plugged);
            if plugged != was {
                if self.set.hud_battery {
                    self.hud(Hud::Battery, level, plugged);
                }
                if self.set.light_power {
                    self.light_play(if plugged { Glow::Plug } else { Glow::Unplug });
                }
            }
            let low = !plugged && self.power.percent <= 20;
            if low && !self.power.warned {
                self.notice("Battery low", &format!("{}% left. Plug in soon.", self.power.percent), "battery");
                if self.set.light_moments {
                    self.light_play(Glow::Low);
                }
            }
            self.power.warned = low;
        }
        self.redraw(Kind::Island);
    }

    /// Something Windows told us about power settings: brightness, the display turning off or on.
    pub fn power_setting(&mut self, l: LPARAM) {
        let Some(s) = (unsafe { (l.0 as *const POWERBROADCAST_SETTING).as_ref() }) else { return };
        let value = unsafe { std::ptr::read_unaligned(s.Data.as_ptr() as *const u32) };
        match s.PowerSetting {
            ACDC | PERCENT => self.power_news(),
            DISPLAY => {
                let was = self.power.display_off;
                self.power.display_off = value == 0;
                if was && value == 1 && !self.isl.locked && self.set.light_wake {
                    self.light_play(Glow::Wake);
                }
                self.redraw(Kind::Island);
            }
            BRIGHTNESS => {
                // The first message only says what it is now.
                let first = self.power.seen_brightness.is_none();
                if self.power.seen_brightness.replace(value) != Some(value) && !first && self.set.hud_brightness {
                    self.hud(Hud::Brightness, value as f32 / 100.0, false);
                }
            }
            _ => {}
        }
    }
}
