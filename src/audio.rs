//! Volume and where sound plays.
#![allow(non_snake_case)] // COM method names must match the interfaces

use std::ffi::c_void;

use windows::core::{implement, interface, Result, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL, STGM_READ};
use windows_core::{IUnknown, IUnknown_Vtbl, HRESULT};

use crate::app::{choice, item, post, App, Ev, Kind, MenuItem};
use crate::icons;
use crate::island::Hud;
use crate::sys;

/// Marks volume changes made here, so they don't come back as news.
const OURS: GUID = GUID::from_u128(0x5e1f7c1a_54c8_4b3f_9a66_2f0d6d0c7a11);
const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
const DEVICE_DESC: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 2 };
const ADAPTER_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x026e516e_b814_414b_83cd_856d6fef4822), pid: 2 };

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeNews;
impl IAudioEndpointVolumeCallback_Impl for VolumeNews_Impl {
    fn OnNotify(&self, p: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        if let Some(d) = unsafe { p.as_ref() } {
            post(Ev::Volume(d.fMasterVolume, d.bMuted.as_bool(), d.guidEventContext == OURS));
        }
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceNews;
impl IMMNotificationClient_Impl for DeviceNews_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        post(Ev::AudioDevices);
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        post(Ev::AudioDevices);
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eMultimedia {
            post(Ev::AudioDevices);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
pub struct Output {
    pub id: String,
    pub name: String,
}

#[derive(Default)]
pub struct Audio {
    en: Option<IMMDeviceEnumerator>,
    vol: Option<IAudioEndpointVolume>,
    on_volume: Option<IAudioEndpointVolumeCallback>,
    on_device: Option<IMMNotificationClient>,
    pub level: f32,
    pub muted: bool,
    pub device: String,
    pub device_name: String,
}

fn name_of(d: &IMMDevice) -> String {
    unsafe {
        let Ok(store) = d.OpenPropertyStore(STGM_READ) else { return "Speakers".into() };
        let get = |k: &PROPERTYKEY| store.GetValue(k).map(|v| v.to_string()).unwrap_or_default();
        let (desc, adapter) = (get(&DEVICE_DESC), get(&ADAPTER_NAME));
        // "realme Buds T500 Pro" says more than "Headphones (realme Buds T500 Pro)".
        if !adapter.is_empty() && !["Realtek", "High Definition", "USB Audio", "NVIDIA", "AMD"].iter().any(|g| adapter.contains(g)) {
            return adapter;
        }
        if !desc.is_empty() {
            return desc;
        }
        get(&FRIENDLY_NAME)
    }
}

impl Audio {
    pub fn start() -> Audio {
        let mut a = Audio::default();
        unsafe {
            a.en = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
            if let Some(en) = &a.en {
                let news: IMMNotificationClient = DeviceNews.into();
                let _ = en.RegisterEndpointNotificationCallback(&news);
                a.on_device = Some(news);
            }
        }
        a.attach();
        a
    }

    /// Follows the default output, after it changes.
    pub fn attach(&mut self) {
        unsafe {
            if let (Some(v), Some(cb)) = (self.vol.take(), self.on_volume.take()) {
                let _ = v.UnregisterControlChangeNotify(&cb);
            }
            let Some(d) = self.en.as_ref().and_then(|e| e.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()) else {
                self.device.clear();
                self.device_name.clear();
                return;
            };
            self.device = d.GetId().map(sys::take).unwrap_or_default();
            self.device_name = name_of(&d);
            if let Ok(v) = d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                self.level = v.GetMasterVolumeLevelScalar().unwrap_or(0.5);
                self.muted = v.GetMute().is_ok_and(|m| m.as_bool());
                let cb: IAudioEndpointVolumeCallback = VolumeNews.into();
                let _ = v.RegisterControlChangeNotify(&cb);
                (self.vol, self.on_volume) = (Some(v), Some(cb));
            }
        }
    }

    pub fn set_level(&mut self, v: f32) {
        self.level = v.clamp(0.0, 1.0);
        if let Some(e) = &self.vol {
            unsafe {
                let _ = e.SetMasterVolumeLevelScalar(self.level, &OURS);
                if self.muted && v > 0.0 {
                    self.muted = false;
                    let _ = e.SetMute(false, &OURS);
                }
            }
        }
    }

    pub fn toggle_mute(&mut self) {
        if let Some(e) = &self.vol {
            self.muted = !self.muted;
            unsafe {
                let _ = e.SetMute(self.muted, &OURS);
            }
        }
    }

    pub fn available(&self) -> bool {
        self.vol.is_some()
    }

    pub fn outputs(&self) -> Vec<Output> {
        let mut out = Vec::new();
        unsafe {
            let Some(all) = self.en.as_ref().and_then(|e| e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()) else {
                return out;
            };
            for i in 0..all.GetCount().unwrap_or(0) {
                if let Ok(d) = all.Item(i) {
                    if let Ok(id) = d.GetId() {
                        out.push(Output { id: sys::take(id), name: name_of(&d) });
                    }
                }
            }
        }
        out
    }

    /// 0 (silent) to 1, as shown.
    pub fn shown(&self) -> f32 {
        if self.muted { 0.0 } else { self.level }
    }
    pub fn glyph(&self) -> char {
        match self.shown() {
            v if v < 0.005 => icons::MUTE,
            v if v < 0.34 => icons::VOLUME_1,
            v if v < 0.67 => icons::VOLUME_2,
            _ => icons::VOLUME_3,
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        unsafe {
            if let (Some(v), Some(cb)) = (&self.vol, &self.on_volume) {
                let _ = v.UnregisterControlChangeNotify(cb);
            }
            if let (Some(e), Some(cb)) = (&self.en, &self.on_device) {
                let _ = e.UnregisterEndpointNotificationCallback(cb);
            }
        }
    }
}

// ---- default device ---------------------------------------------------------------

/// The undocumented but long-stable interface every output switcher uses.
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn GetMixFormat(&self, id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
    fn GetDeviceFormat(&self, id: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
    fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
    fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
    fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, def: *mut i64, min: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, id: PCWSTR, period: *mut i64) -> HRESULT;
    fn GetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn SetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn GetPropertyValue(&self, id: PCWSTR, fx: i32, key: *const c_void, value: *mut c_void) -> HRESULT;
    fn SetPropertyValue(&self, id: PCWSTR, fx: i32, key: *const c_void, value: *mut c_void) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
}
const POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

fn set_default(id: &str) -> Result<()> {
    unsafe {
        let p: IPolicyConfig = CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_ALL)?;
        let id = HSTRING::from(id);
        for role in [eConsole, eMultimedia, eCommunications] {
            p.SetDefaultEndpoint(PCWSTR(id.as_ptr()), role).ok()?;
        }
    }
    Ok(())
}

impl App {
    pub fn volume_news(&mut self, level: f32, muted: bool, ours: bool) {
        let same = (level - self.audio.level).abs() < 0.001 && muted == self.audio.muted;
        (self.audio.level, self.audio.muted) = (level, muted);
        if !ours && !same && self.set.hud_volume {
            let v = self.audio.shown();
            self.hud(Hud::Volume, v, false);
        }
        self.redraw(Kind::Island);
    }

    pub fn output_menu(&mut self) {
        let current = self.audio.device.clone();
        let mut items = vec![MenuItem::Label("Play sound on".into())];
        for o in self.audio.outputs() {
            let id = o.id.clone();
            items.push(choice(&o.name, o.id == current, move |_| {
                let _ = set_default(&id);
            }));
        }
        items.push(MenuItem::Line);
        items.push(item("Sound settings…", |_| {
            sys::open("ms-settings:sound");
        }));
        self.menu(items);
    }
}
