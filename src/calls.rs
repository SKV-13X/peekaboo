//! Calls: which app is using the microphone, for how long, and one shortcut that mutes it
//! everywhere. Windows records microphone use, and tells us when that changes.

use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use crate::app::{App, Kind, T};
use crate::island::Hud;
use crate::{privacy, recents, sys};

pub struct Call {
    pub app: String,
    key: String,
    since: f64,
}

#[derive(Default)]
pub struct Calls {
    pub now: Option<Call>,
}

impl Call {
    pub fn time(&self) -> String {
        sys::duration(sys::now() - self.since)
    }
}

/// "C:#Apps#Discord#Discord.exe" → "Discord"; "MSTeams_8wekyb3d8bbwe" → "Teams".
fn name_of(u: &privacy::User) -> String {
    if !u.packaged {
        return recents::app_name(&u.key.replace('#', "\\"));
    }
    let family = u.key.split('_').next().unwrap_or(&u.key);
    let last = family.rsplit('.').next().unwrap_or(family);
    match last {
        "MSTeams" | "MicrosoftTeams" => "Teams".into(),
        "WindowsSoundRecorder" => "Sound Recorder".into(),
        "WhatsAppDesktop" => "WhatsApp".into(),
        "SkypeApp" => "Skype".into(),
        "WindowsCamera" => "Camera".into(),
        l => l.to_string(),
    }
}

/// Mutes or unmutes every working microphone. When muting, returns the ones that weren't already.
fn mute_all(mute: bool, only: &[String]) -> windows::core::Result<Vec<String>> {
    let mut changed = Vec::new();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        for i in 0..all.GetCount()? {
            let Ok(d) = all.Item(i) else { continue };
            let Ok(id) = d.GetId().map(sys::take) else { continue };
            if !mute && !only.contains(&id) {
                continue;
            }
            let Ok(v) = d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) else { continue };
            if v.GetMute()?.as_bool() != mute && v.SetMute(mute, std::ptr::null()).is_ok() {
                changed.push(id);
            }
        }
    }
    Ok(changed)
}

impl App {
    /// Something changed about who uses the microphone.
    pub fn calls_check(&mut self) {
        let user = if self.set.calls {
            privacy::users("microphone").into_iter().find(|u| !self.set.calls_ignored.contains(&u.key))
        } else {
            None
        };
        self.calls.now = user.map(|u| Call { app: name_of(&u), since: u.since, key: u.key });
        self.call_tick();
        self.redraw(Kind::Island);
    }

    /// Keeps the call's time moving while it can be seen.
    pub fn call_tick(&mut self) {
        match &self.calls.now {
            Some(c) if !self.isl.hidden() => {
                let part = (sys::now() - c.since).fract() as f32;
                self.after(T::Call, (1.0 - part).clamp(0.02, 1.0) + 0.005);
                self.redraw(Kind::Island);
            }
            _ => self.cancel(T::Call),
        }
    }

    pub fn call_ignore(&mut self) {
        if let Some(c) = self.calls.now.take() {
            self.set.calls_ignored.push(c.key);
            self.save_soon();
            self.calls_check();
        }
    }

    pub fn mic_muted(&self) -> bool {
        !self.set.mics_muted.is_empty()
    }

    pub fn mic_toggle(&mut self) {
        let muted = self.mic_muted();
        if muted {
            let ours = std::mem::take(&mut self.set.mics_muted);
            let _ = mute_all(false, &ours);
        } else {
            self.set.mics_muted = mute_all(true, &[]).unwrap_or_default();
            if self.set.mics_muted.is_empty() {
                return self.notice("No microphone to mute", "It's off already, or none is connected.", "mic");
            }
        }
        // Written at once: after a crash the microphones must not stay muted.
        self.set.save();
        self.hud(Hud::Mic, 0.0, false);
        self.redraw(Kind::Island);
    }

    /// A microphone was plugged in while they're muted: that one too.
    pub fn mic_keep_muted(&mut self) {
        if self.mic_muted() {
            let more = mute_all(true, &[]).unwrap_or_default();
            if !more.is_empty() {
                self.set.mics_muted.extend(more);
                self.set.save();
            }
        }
    }

    /// Gives the microphones back when Peekaboo starts or quits.
    pub fn mic_release(&mut self) {
        if self.mic_muted() {
            let ours = std::mem::take(&mut self.set.mics_muted);
            let _ = mute_all(false, &ours);
            self.set.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let u = |key: &str, packaged| privacy::User { key: key.into(), since: 0.0, packaged };
        assert_eq!(name_of(&u("MSTeams_8wekyb3d8bbwe", true)), "Teams");
        assert_eq!(name_of(&u("5319275A.WhatsAppDesktop_cv1g1gvanyjgm", true)), "WhatsApp");
        assert_eq!(name_of(&u("C:#nowhere#Zoomy.exe", false)), "Zoomy");
    }
}
