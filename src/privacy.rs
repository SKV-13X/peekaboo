//! Privacy mode: hides titles, notes and alerts. It turns itself on while the screen is
//! captured, shared or presented. Windows keeps a record of which apps are using the camera
//! and screen capture right now, and tells us when it changes, so nothing is polled.

use windows::core::{w, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Devices::Display::{GetDisplayConfigBufferSizes, QueryDisplayConfig, QDC_ONLY_ACTIVE_PATHS};
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_PRESENTATION_MODE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{post, App, Ev, Kind, T};
use crate::island::Peek;
use crate::sys::{self, Shared};

const STORE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore";

#[derive(Default)]
pub struct Privacy {
    pub on: bool,
    /// Why it turned itself on.
    pub reason: Option<&'static str>,
    /// The person turned it off during this, so leave it off until it ends.
    ignoring: bool,
    stop: Option<Shared<HANDLE>>,
}

impl Privacy {
    /// Starts a thread that sleeps until Windows' camera and capture records change.
    fn watch(&mut self) {
        unsafe {
            let Ok(stop) = CreateEventW(None, true, false, None) else { return };
            self.stop = Some(Shared(stop));
            let stop = Shared(stop);
            std::thread::spawn(move || {
                let stop = stop.get();
                let mut key = HKEY::default();
                let Ok(ev) = CreateEventW(None, false, false, None) else { return };
                if RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(STORE), None, KEY_NOTIFY, &mut key).is_ok() {
                    loop {
                        let what = REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET;
                        if RegNotifyChangeKeyValue(key, true, what, Some(ev), true).is_err()
                            || WaitForMultipleObjects(&[stop, ev], false, INFINITE) != WAIT_EVENT(1)
                        {
                            break;
                        }
                        post(Ev::CameraOrCapture);
                    }
                    let _ = RegCloseKey(key);
                }
                let _ = CloseHandle(ev);
                let _ = CloseHandle(stop);
            });
        }
    }
}

fn subkeys(root: HKEY, path: &str) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ, &mut key).is_err() {
            return out;
        }
        for i in 0.. {
            let mut b = [0u16; 256];
            let mut n = b.len() as u32;
            if RegEnumKeyExW(key, i, Some(PWSTR(b.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                break;
            }
            out.push(sys::from_wide(&b));
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// An app using the camera, the microphone or screen capture at this moment.
pub struct User {
    /// Windows' name for it: a package, or a program's path with # for \\.
    pub key: String,
    pub since: f64,
    pub packaged: bool,
}

/// Who is using something right now: they have a start time and no stop time.
pub fn users(what: &str) -> Vec<User> {
    let base = format!("{STORE}\\{what}");
    let time = |path: &str, name: PCWSTR| -> Option<u64> {
        let (mut v, mut n) = (0u64, 8u32);
        unsafe {
            RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(path), name, RRF_RT_REG_QWORD, None, Some(&mut v as *mut u64 as *mut _), Some(&mut n))
        }
        .is_ok()
        .then_some(v)
    };
    // A crash or power cut leaves a record open for good, so it only counts if it began
    // since Windows started and its app is still running.
    let boot = sys::now() - unsafe { GetTickCount64() } as f64 / 1000.0;
    let mut out = Vec::new();
    for packaged in [true, false] {
        let folder = if packaged { base.clone() } else { format!("{base}\\NonPackaged") };
        for key in subkeys(HKEY_CURRENT_USER, &folder) {
            let path = format!("{folder}\\{key}");
            let Some(from) = time(&path, w!("LastUsedTimeStart")).filter(|_| time(&path, w!("LastUsedTimeStop")) == Some(0)) else { continue };
            let since = sys::from_filetime(from);
            if since > boot && (packaged || crate::recents::find_running(key.rsplit('#').next().unwrap_or(&key)).is_some()) {
                out.push(User { key, since, packaged });
            }
        }
    }
    out
}

/// Taking a screenshot isn't sharing the screen.
fn in_use(what: &str) -> bool {
    users(what).iter().any(|u| !u.key.starts_with("Microsoft.ScreenSketch"))
}

/// Meeting apps and browsers show a small bar while they share the screen.
fn sharing_bar() -> bool {
    unsafe extern "system" fn look(h: HWND, found: LPARAM) -> BOOL {
        if IsWindowVisible(h).as_bool() {
            let class = sys::class_name(h);
            let bar = class.starts_with("ZPFloatToolbar")
                || (class.starts_with("Chrome_WidgetWin") && {
                    let t = sys::window_title(h);
                    t.ends_with("is sharing your screen.") || t.ends_with("is sharing a window.") || t.starts_with("Sharing control bar")
                });
            if bar {
                *(found.0 as *mut bool) = true;
                return false.into();
            }
        }
        true.into()
    }
    let mut found = false;
    unsafe {
        let _ = EnumWindows(Some(look), LPARAM(&mut found as *mut bool as isize));
    }
    found
}

/// Two displays showing the same picture, or Windows' presentation mode.
fn presenting() -> bool {
    unsafe {
        if SHQueryUserNotificationState().is_ok_and(|s| s == QUNS_PRESENTATION_MODE) {
            return true;
        }
        let (mut np, mut nm) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() || np < 2 {
            return false;
        }
        let mut paths = vec![Default::default(); np as usize];
        let mut modes = vec![Default::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return false;
        }
        paths.truncate(np as usize);
        let src = |i: usize| (paths[i].sourceInfo.adapterId.LowPart, paths[i].sourceInfo.adapterId.HighPart, paths[i].sourceInfo.id);
        (0..paths.len()).any(|a| (a + 1..paths.len()).any(|b| src(a) == src(b)))
    }
}

impl App {
    pub fn privacy_start(&mut self) {
        let want = self.set.privacy_share || self.set.privacy_camera || self.set.calls;
        if want && self.privacy.stop.is_none() {
            self.privacy.watch();
        } else if !want {
            if let Some(s) = self.privacy.stop.take() {
                unsafe {
                    let _ = SetEvent(s.get());
                }
            }
        }
        self.after(T::Privacy, 0.5);
    }

    pub fn privacy_check(&mut self) {
        let why = if self.set.privacy_share && (in_use("graphicsCaptureProgrammatic") || in_use("graphicsCaptureWithoutBorder")) {
            Some("Screen capture")
        } else if self.set.privacy_share && sharing_bar() {
            Some("Screen sharing")
        } else if self.set.privacy_mirror && presenting() {
            Some("Presenting")
        } else if self.set.privacy_camera && in_use("webcam") {
            Some("Camera on")
        } else {
            None
        };
        match why {
            None => {
                self.privacy.ignoring = false;
                if self.privacy.reason.take().is_some() {
                    self.privacy.on = false;
                    self.redraw(Kind::Island);
                }
            }
            Some(why) if !self.privacy.on && !self.privacy.ignoring => {
                self.privacy.on = true;
                self.privacy.reason = Some(why);
                self.privacy_started();
            }
            Some(why) => {
                if self.privacy.reason.is_some() {
                    self.privacy.reason = Some(why);
                }
                // Windows doesn't say when a sharing bar closes, so look again in a while.
                if why == "Screen sharing" || why == "Presenting" {
                    self.after(T::Privacy, 4.0);
                }
            }
        }
        if self.privacy.reason == Some("Screen sharing") {
            self.after(T::Privacy, 4.0);
        }
    }

    fn privacy_started(&mut self) {
        self.note_hide();
        self.clip_deactivated();
        self.live.visible = None;
        self.collapse();
        self.isl.inside = false;
        self.peek(Peek::Privacy, 2.6);
        self.redraw(Kind::Island);
    }

    /// Turned on or off by hand. That always wins over the automatic side.
    pub fn privacy_set(&mut self, on: bool) {
        self.privacy.ignoring = !on && self.privacy.reason.is_some();
        self.privacy.reason = None;
        self.privacy.on = on;
        if on {
            self.privacy_started();
        } else {
            self.peek(Peek::Privacy, 1.8);
        }
        self.redraw(Kind::Island);
    }

    pub fn privacy_toggle(&mut self) {
        self.privacy_set(!self.privacy.on);
    }
}
