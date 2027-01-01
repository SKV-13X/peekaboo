//! Small Windows helpers: time, files, registry, opening things.

use std::path::{Path, PathBuf};

use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx, TzSpecificLocalTimeToSystemTimeEx, DYNAMIC_TIME_ZONE_INFORMATION};
use windows::Win32::UI::Shell::{SHOpenFolderAndSelectItems, ILCreateFromPathW, ILFree, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn from_wide(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())])
}

/// Copies a string Windows allocated, and frees it.
pub fn take(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

// ---- time ---------------------------------------------------------------------

/// Seconds since 1970.
pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

const EPOCH: i64 = 116_444_736_000_000_000;

fn to_ft(unix: f64) -> FILETIME {
    let t = (unix * 1e7) as i64 + EPOCH;
    FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 }
}
fn from_ft(f: FILETIME) -> f64 {
    (((f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64) - EPOCH) as f64 / 1e7
}

/// From how Windows counts time, in tenths of a microsecond since 1601.
pub fn from_filetime(t: u64) -> f64 {
    (t as i64 - EPOCH) as f64 / 1e7
}

/// Clock time here (or in `zone`) for a moment.
pub fn local(unix: f64, zone: Option<&DYNAMIC_TIME_ZONE_INFORMATION>) -> SYSTEMTIME {
    let (mut utc, mut out) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        let _ = FileTimeToSystemTime(&to_ft(unix), &mut utc);
        let _ = SystemTimeToTzSpecificLocalTimeEx(zone.map(|z| z as *const _), &utc, &mut out);
    }
    out
}

/// The moment a clock showed `t` here, or in `zone`.
pub fn moment(t: &SYSTEMTIME, zone: Option<&DYNAMIC_TIME_ZONE_INFORMATION>) -> f64 {
    let mut utc = SYSTEMTIME::default();
    unsafe {
        let _ = TzSpecificLocalTimeToSystemTimeEx(zone.map(|z| z as *const _), t, &mut utc);
    }
    utc_moment(&utc)
}

pub fn utc_moment(t: &SYSTEMTIME) -> f64 {
    let mut f = FILETIME::default();
    unsafe {
        let _ = SystemTimeToFileTime(t, &mut f);
    }
    from_ft(f)
}

/// "14:30" or "2:30 PM", as Windows is set.
pub fn clock(unix: f64) -> String {
    clock_st(&local(unix, None))
}
pub fn clock_st(t: &SYSTEMTIME) -> String {
    let mut b = [0u16; 64];
    unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(t), PCWSTR::null(), Some(&mut b)) };
    from_wide(&b)
}
pub fn date(unix: f64, format: PCWSTR) -> String {
    let mut b = [0u16; 80];
    let t = local(unix, None);
    unsafe { GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), Some(&t), format, Some(&mut b), PCWSTR::null()) };
    from_wide(&b)
}
/// A number that is the same for every moment of one local day.
pub fn day(unix: f64) -> i64 {
    let t = local(unix, None);
    t.wYear as i64 * 10000 + t.wMonth as i64 * 100 + t.wDay as i64
}

pub fn ago(unix: f64) -> String {
    let s = (now() - unix).max(0.0);
    if s < 60.0 {
        "Now".into()
    } else if s < 3600.0 {
        format!("{}m", (s / 60.0) as i64)
    } else if s < 86400.0 {
        format!("{}h", (s / 3600.0) as i64)
    } else {
        format!("{}d", (s / 86400.0) as i64)
    }
}

/// "3:07" or "1:02:09".
pub fn duration(secs: f64) -> String {
    let n = if secs.is_finite() { secs.max(0.0) as i64 } else { 0 };
    if n >= 3600 {
        format!("{}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60)
    } else {
        format!("{}:{:02}", n / 60, n % 60)
    }
}

pub fn bytes(n: u64) -> String {
    let v = n as f64;
    match n {
        0..=999 => format!("{n} bytes"),
        1_000..=999_999 => format!("{:.0} KB", v / 1e3),
        1_000_000..=999_999_999 => format!("{:.1} MB", v / 1e6),
        _ => format!("{:.2} GB", v / 1e9),
    }
}

// ---- files ----------------------------------------------------------------------

/// Where Peekaboo keeps its things. `PEEKABOO_DATA` moves it, for testing.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("PEEKABOO_DATA").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Peekaboo")
    });
    let _ = std::fs::create_dir_all(&base);
    base
}

/// The name of the hidden window that messages go to. A test copy has its own, so neither
/// copy gets what was meant for the other. `prun` uses the same names.
pub fn host_title() -> PCWSTR {
    if std::env::var_os("PEEKABOO_DATA").is_some() { w!("Peekaboo Test") } else { w!("Peekaboo") }
}

/// Writes a file so that a crash can't leave half of it.
pub fn write_safely(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    unsafe {
        MoveFileExW(
            &HSTRING::from(tmp.as_os_str()),
            &HSTRING::from(path.as_os_str()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xffff))
    }
}

pub fn file_name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned())
}

/// Opens a file, folder, link or settings page with whatever Windows uses for it.
pub fn open(what: &str) -> bool {
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(what), None, None, SW_SHOWNORMAL).0 as isize > 32 }
}

/// Opens a web or mail link, and nothing else.
pub fn open_link(url: &str) -> bool {
    let l = url.trim().to_ascii_lowercase();
    ["https://", "http://", "mailto:"].iter().any(|p| l.starts_with(p)) && open(url.trim())
}

pub fn reveal(path: &str) {
    let path = path.to_string();
    std::thread::spawn(move || unsafe {
        let _com = Com::sta();
        let id = ILCreateFromPathW(&HSTRING::from(path));
        if !id.is_null() {
            let _ = SHOpenFolderAndSelectItems(id, None, 0);
            ILFree(Some(id));
        }
    });
}

pub fn exe() -> String {
    std::env::current_exe().unwrap_or_default().to_string_lossy().into_owned()
}

pub fn sound(file: &str) {
    let path = format!("{}\\Media\\{file}", std::env::var("WINDIR").unwrap_or("C:\\Windows".into()));
    unsafe {
        if !PlaySoundW(&HSTRING::from(path), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT).as_bool() {
            let _ = PlaySoundW(w!("SystemAsterisk"), None, SND_ALIAS | SND_ASYNC);
        }
    }
}

// ---- processes --------------------------------------------------------------------

pub fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut b = [0u16; 1024];
        let mut n = b.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| from_wide(&b))
    }
}

pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

pub fn class_name(hwnd: HWND) -> String {
    let mut b = [0u16; 128];
    unsafe { GetClassNameW(hwnd, &mut b) };
    from_wide(&b)
}

pub fn window_title(hwnd: HWND) -> String {
    let mut b = [0u16; 256];
    unsafe { GetWindowTextW(hwnd, &mut b) };
    from_wide(&b)
}

// ---- registry -----------------------------------------------------------------------

pub fn reg_string(root: HKEY, key: &str, value: &str) -> Option<String> {
    let mut b = vec![0u16; 2048];
    let mut n = (b.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(root, &HSTRING::from(key), &HSTRING::from(value), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as *mut _), Some(&mut n))
    };
    ok.is_ok().then(|| from_wide(&b))
}

pub fn reg_set(key: &str, value: &str, data: Option<&str>) {
    unsafe {
        let (k, v) = (HSTRING::from(key), HSTRING::from(value));
        match data {
            Some(d) => {
                let d = wide(d);
                let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &k, &v, REG_SZ.0, Some(d.as_ptr() as *const _), (d.len() * 2) as u32);
            }
            None => {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &k, &v);
            }
        }
    }
}

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

pub fn opens_at_login() -> bool {
    reg_string(HKEY_CURRENT_USER, RUN, "Peekaboo").is_some_and(|v| v.to_lowercase().contains(&exe().to_lowercase()))
}
pub fn set_open_at_login(on: bool) {
    let cmd = format!("\"{}\" --quiet", exe());
    reg_set(RUN, "Peekaboo", on.then_some(cmd.as_str()));
}

// ---- COM ------------------------------------------------------------------------------

/// Starts COM on a worker thread and stops it again when dropped.
pub struct Com;
impl Com {
    pub fn sta() -> Com {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        Com
    }
    pub fn mta() -> Com {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        Com
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::Com::CoUninitialize() }
    }
}

/// A handle that may be used from another thread.
#[derive(Clone, Copy)]
pub struct Shared<T>(pub T);
unsafe impl<T> Send for Shared<T> {}
unsafe impl<T> Sync for Shared<T> {}
impl<T: Copy> Shared<T> {
    pub fn get(&self) -> T {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_time_round_trip() {
        let t = 1_766_600_000.0;
        assert!((moment(&local(t, None), None) - t).abs() < 1.0);
    }

    #[test]
    fn formats() {
        assert_eq!(duration(67.0), "1:07");
        assert_eq!(duration(3661.0), "1:01:01");
        assert_eq!(duration(f64::NAN), "0:00");
        assert_eq!(bytes(1_500_000), "1.5 MB");
    }

    #[test]
    fn only_web_links_open() {
        assert!(!open_link("file:///C:/Windows/notepad.exe"));
        assert!(!open_link("C:\\Windows\\notepad.exe"));
        assert!(!open_link("ms-settings:"));
    }
}
