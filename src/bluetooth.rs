//! Bluetooth devices, their battery, and connecting headphones.

use std::collections::HashMap;

use windows::core::{Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Properties::{DEVPKEY_Device_ContainerId, DEVPKEY_Device_FriendlyName, DEVPROPTYPE};
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{IKsControl, KSIDENTIFIER, KSIDENTIFIER_0, KSIDENTIFIER_0_0};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use crate::app::{post, App, Ev, Kind};
use crate::icons;
use crate::island::Peek;
use crate::light::Glow;
use crate::sys;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Class {
    Headphones,
    Speaker,
    Mouse,
    Keyboard,
    Gamepad,
    Phone,
    Other,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Device {
    /// Windows' id for the physical thing.
    pub id: String,
    pub name: String,
    pub class: Class,
    pub connected: bool,
    pub battery: Option<u8>,
}

impl Device {
    pub fn audio(&self) -> bool {
        matches!(self.class, Class::Headphones | Class::Speaker)
    }
    pub fn glyph(&self) -> char {
        match self.class {
            Class::Headphones => icons::HEADPHONES,
            Class::Speaker => icons::SPEAKER,
            Class::Mouse => icons::MOUSE,
            Class::Keyboard => icons::KEYBOARD,
            Class::Gamepad => icons::GAMEPAD,
            Class::Phone => icons::PHONE,
            Class::Other => icons::BLUETOOTH,
        }
    }
}

#[derive(Default)]
pub struct Devices {
    pub list: Vec<Device>,
    pub last: Option<Device>,
    pub note: String,
    known: bool,
    scanning: bool,
}

impl Devices {
    pub fn connected(&self) -> impl Iterator<Item = &Device> {
        self.list.iter().filter(|d| d.connected)
    }
    pub fn others(&self) -> impl Iterator<Item = &Device> {
        self.list.iter().filter(|d| !d.connected && d.audio())
    }
    pub fn headphones(&self) -> Option<&Device> {
        self.connected().find(|d| d.class == Class::Headphones).or_else(|| self.connected().find(|d| d.audio()))
    }
}

const BATTERY: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5), pid: 2 };
const CONNECTED: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0x83da6326_97a6_4088_9453_a1923f573b29), pid: 15 };
const COD: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a), pid: 10 };

unsafe fn prop(set: HDEVINFO, info: &SP_DEVINFO_DATA, key: &DEVPROPKEY) -> Option<Vec<u8>> {
    let mut kind = DEVPROPTYPE::default();
    let mut buf = vec![0u8; 512];
    let mut size = 0u32;
    SetupDiGetDevicePropertyW(set, info, key, &mut kind, Some(&mut buf), Some(&mut size), 0).ok()?;
    buf.truncate(size as usize);
    Some(buf)
}

fn text(b: &[u8]) -> String {
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    sys::from_wide(&w)
}

fn guid(b: &[u8]) -> Option<String> {
    let b: [u8; 16] = b.get(..16)?.try_into().ok()?;
    let g = GUID {
        data1: u32::from_le_bytes(b[0..4].try_into().ok()?),
        data2: u16::from_le_bytes([b[4], b[5]]),
        data3: u16::from_le_bytes([b[6], b[7]]),
        data4: b[8..].try_into().ok()?,
    };
    Some(format!("{g:?}"))
}

/// What a device is, from its Bluetooth class and, failing that, its name.
pub fn classify(name: &str, cod: Option<u32>) -> Class {
    let n = name.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| n.contains(x));
    if let Some(c) = cod.filter(|c| *c != 0) {
        let (major, minor) = ((c >> 8) & 0x1f, (c >> 2) & 0x3f);
        match major {
            2 => return Class::Phone,
            4 if minor == 5 && !has(&["bud", "headphone", "head", "tune"]) => return Class::Speaker,
            4 if has(&["speaker", "soundbar", "boom", "select", "flip", "charge"]) => return Class::Speaker,
            4 => return Class::Headphones,
            5 if minor & 0x0f == 2 || minor & 0x0f == 1 => return Class::Gamepad,
            5 if minor & 0x20 != 0 => return Class::Mouse,
            5 if minor & 0x10 != 0 => return Class::Keyboard,
            _ => {}
        }
    }
    if has(&["bud", "pods", "headphone", "headset", "earphone", "wh-1000", "wf-1000"]) {
        Class::Headphones
    } else if has(&["speaker", "soundbar", "boom"]) {
        Class::Speaker
    } else if has(&["mouse", "mx master", "mx anywhere", "trackball"]) {
        Class::Mouse
    } else if has(&["keyboard", "keys", "keychron"]) {
        Class::Keyboard
    } else if has(&["controller", "gamepad", "dualsense", "joy-con"]) {
        Class::Gamepad
    } else if has(&["phone", "galaxy", "pixel"]) {
        Class::Phone
    } else {
        Class::Other
    }
}

/// Reads every paired device from Windows' device list. Takes tens of milliseconds.
pub fn scan() -> Vec<Device> {
    #[derive(Default)]
    struct Found {
        name: String,
        root: bool,
        connected: bool,
        battery: Option<u8>,
        cod: Option<u32>,
    }
    let mut found: HashMap<String, Found> = HashMap::new();
    unsafe {
        for bus in ["BTHENUM", "BTHLE", "BTHLEDEVICE", "BTHHFENUM"] {
            let Ok(set) = SetupDiGetClassDevsW(None, &HSTRING::from(bus), None, DIGCF_PRESENT | DIGCF_ALLCLASSES) else {
                continue;
            };
            for i in 0.. {
                let mut info = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
                if SetupDiEnumDeviceInfo(set, i, &mut info).is_err() {
                    break;
                }
                let Some(box_id) = prop(set, &info, &DEVPKEY_Device_ContainerId).and_then(|b| guid(&b)) else { continue };
                let mut id = [0u16; 512];
                let _ = SetupDiGetDeviceInstanceIdW(set, &info, Some(&mut id), None);
                let id = sys::from_wide(&id).to_uppercase();
                let f = found.entry(box_id).or_default();
                if let Some(b) = prop(set, &info, &BATTERY).and_then(|b| b.first().copied()).filter(|b| *b <= 100) {
                    f.battery = Some(b);
                }
                // The device itself, not one of its services.
                if id.starts_with("BTHENUM\\DEV_") || id.starts_with("BTHLE\\DEV_") {
                    f.root = true;
                    if let Some(n) = prop(set, &info, &DEVPKEY_Device_FriendlyName).map(|b| text(&b)).filter(|n| !n.is_empty()) {
                        f.name = n;
                    }
                    f.connected |= prop(set, &info, &CONNECTED).is_some_and(|b| b.first().is_some_and(|v| *v != 0));
                    if let Some(c) = prop(set, &info, &COD).filter(|b| b.len() >= 4) {
                        f.cod = Some(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                    }
                }
            }
            let _ = SetupDiDestroyDeviceInfoList(set);
        }
    }
    let mut out: Vec<Device> = found
        .into_iter()
        .filter(|(_, f)| f.root && !f.name.is_empty())
        .map(|(id, f)| Device {
            id,
            class: classify(&f.name, f.cod),
            name: f.name.trim().to_string(),
            connected: f.connected,
            // Windows keeps the last level it saw. It only means something while connected.
            battery: f.battery.filter(|_| f.connected),
        })
        .collect();
    out.sort_by(|a, b| b.connected.cmp(&a.connected).then(a.name.cmp(&b.name)));
    out
}

const BT_AUDIO: GUID = GUID::from_u128(0x7fa06c40_b8f6_4c7e_8556_e8c33a12e54d);
const CONTAINER: windows::Win32::Foundation::PROPERTYKEY = windows::Win32::Foundation::PROPERTYKEY {
    fmtid: GUID::from_u128(0x8c7ed206_3f8a_4827_b3ab_ae9e1faefc6c),
    pid: 2,
};

/// Asks the Bluetooth audio driver to connect or let go of a device, as Windows' own
/// Connect button does. Returns how many of its outputs took the request.
fn switch(device: &str, connect: bool) -> windows::core::Result<u32> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = en.EnumAudioEndpoints(eAll, DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0))?;
        let mut asked = 0;
        for i in 0..all.GetCount()? {
            let d = all.Item(i)?;
            let same = d
                .OpenPropertyStore(windows::Win32::System::Com::STGM_READ)
                .and_then(|s| s.GetValue(&CONTAINER))
                .ok()
                .and_then(|v| {
                    let p = &v.Anonymous.Anonymous;
                    // VT_CLSID holds a pointer to the GUID.
                    (p.vt.0 == 72 && !p.Anonymous.puuid.is_null()).then(|| *p.Anonymous.puuid)
                })
                .is_some_and(|g| format!("{g:?}") == device);
            if !same {
                continue;
            }
            let ask = || -> windows::core::Result<()> {
                let topo: IDeviceTopology = d.Activate(CLSCTX_ALL, None)?;
                let part: IPart = topo.GetConnector(0)?.GetConnectedTo()?.cast()?;
                let far = part.GetTopologyObject()?.GetDeviceId()?;
                let filter = en.GetDevice(PCWSTR(far.0))?;
                let _ = sys::take(far);
                let ks: IKsControl = filter.Activate(CLSCTX_ALL, None)?;
                let p = KSIDENTIFIER {
                    Anonymous: KSIDENTIFIER_0 {
                        Anonymous: KSIDENTIFIER_0_0 { Set: BT_AUDIO, Id: if connect { 0 } else { 1 }, Flags: 1 },
                    },
                };
                let mut n = 0;
                ks.KsProperty(&p, size_of::<KSIDENTIFIER>() as u32, std::ptr::null_mut(), 0, &mut n)
            };
            if ask().is_ok() {
                asked += 1;
            }
        }
        Ok(asked)
    }
}

impl App {
    pub fn devices_scan(&mut self) {
        if self.dev.scanning {
            return self.after(crate::app::T::Devices, 0.5);
        }
        self.dev.scanning = true;
        std::thread::spawn(|| post(Ev::Devices(scan())));
    }

    pub fn devices_news(&mut self, list: Vec<Device>) {
        self.dev.scanning = false;
        let new = list
            .iter()
            .find(|d| {
                d.connected
                    && (d.audio() || d.battery.is_some())
                    && !self.dev.list.iter().any(|o| o.id == d.id && o.connected)
            })
            .cloned();
        let had = std::mem::replace(&mut self.dev.known, true);
        self.dev.list = list;
        if let Some(d) = new.filter(|_| had && self.set.devices) {
            let audio = d.audio();
            self.dev.last = Some(d);
            self.peek(Peek::Device, 4.0);
            if audio && self.set.light_moments {
                self.light_play(Glow::Headphones);
            }
        }
        self.redraw(Kind::Island);
    }

    pub fn device_switch(&mut self, id: &str, connect: bool) {
        let name = self.dev.list.iter().find(|d| d.id == id).map(|d| d.name.clone()).unwrap_or_default();
        self.dev.note = if connect { format!("Connecting to {name}…") } else { format!("Disconnecting {name}…") };
        let id = id.to_string();
        std::thread::spawn(move || {
            let _com = sys::Com::mta();
            let note = match switch(&id, connect) {
                Ok(n) if n > 0 => String::new(),
                _ if connect => format!("Couldn't reach {name}. Is it nearby and switched on?"),
                _ => format!("Couldn't disconnect {name}."),
            };
            post(Ev::DeviceNote(note));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(classify("realme Buds T500 Pro", Some(0x240404)), Class::Headphones);
        assert_eq!(classify("JBL TUNE760NC", Some(0x240418)), Class::Headphones);
        assert_eq!(classify("soundcore Select 4 Go", Some(0x240414)), Class::Speaker);
        assert_eq!(classify("MX Master 3", None), Class::Mouse);
        assert_eq!(classify("Xbox Wireless Controller", Some(0x000508)), Class::Gamepad);
        assert_eq!(classify("Thing", None), Class::Other);
    }
}
