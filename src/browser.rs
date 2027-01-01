//! Chrome, Edge, Brave and Vivaldi windows: which profile one belongs to, which tabs it has,
//! and opening it again. Used only when a workspace is saved or opened.
//!
//! Browsers don't share the addresses of open tabs. The names are read from the tab strip, the
//! way a screen reader does, and looked up in that profile's own history on this PC.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CString};
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::core::{s, w, PCSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker, UIA_DocumentControlTypeId, UIA_TabItemControlTypeId,
};

use crate::sys;

const KNOWN: [(&str, &str); 4] = [
    ("chrome.exe", "Google\\Chrome"),
    ("msedge.exe", "Microsoft\\Edge"),
    ("brave.exe", "BraveSoftware\\Brave-Browser"),
    ("vivaldi.exe", "Vivaldi"),
];
const MOST_TABS: usize = 100;

/// A separate browser folder, for trying this out without touching anyone's own profiles.
fn test_folder() -> Option<PathBuf> {
    if cfg!(debug_assertions) { std::env::var_os("PEEKABOO_BROWSER_DATA").map(PathBuf::from) } else { None }
}

/// Where a browser keeps its profiles. None if this isn't a browser we know.
fn folder(exe: &str) -> Option<PathBuf> {
    let name = sys::file_name(exe).to_lowercase();
    let (_, place) = KNOWN.iter().find(|k| k.0 == name)?;
    Some(test_folder().unwrap_or_else(|| PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(place).join("User Data")))
}

pub fn is_browser(exe: &str) -> bool {
    folder(exe).is_some()
}

/// Web apps installed from the browser have windows of their own.
pub fn is_web_app(window_id: &str) -> bool {
    window_id.contains("_crx_")
}

/// "Chrome.UserData.Profile1" → "Profile 1", out of the profile folders there are.
fn pick(window_id: &str, folders: &[String]) -> Option<String> {
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    let last = match window_id.rsplit_once('.') {
        Some((_, l)) => squash(l),
        None => "default".into(),
    };
    folders.iter().find(|f| squash(f) == last).cloned()
}

/// The folder name of the profile a window belongs to.
pub fn profile(exe: &str, window_id: &str) -> Option<String> {
    let all = std::fs::read_dir(folder(exe)?).ok()?;
    let folders: Vec<String> = all.flatten().filter(|e| e.path().join("Preferences").exists()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    pick(window_id, &folders)
}

/// The browser's icon with the profile's picture on it, as in the taskbar. The file may not exist.
pub fn profile_icon(exe: &str, profile: &str) -> Option<String> {
    let file = if sys::file_name(exe).eq_ignore_ascii_case("msedge.exe") { "Edge Profile.ico" } else { "Google Profile.ico" };
    Some(folder(exe)?.join(profile).join(file).to_string_lossy().into_owned())
}

/// What the person calls the profile: "Work".
pub fn profile_name(exe: &str, profile: &str) -> Option<String> {
    let b = std::fs::read(folder(exe)?.join("Local State")).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&b).ok()?;
    v["profile"]["info_cache"][profile]["name"].as_str().filter(|s| !s.is_empty()).map(|s| s.chars().take(30).collect())
}

/// The names on a window's tabs, in order. None for a private window, which is never saved.
pub fn tabs(h: HWND) -> Option<Vec<String>> {
    fn look(w: &IUIAutomationTreeWalker, e: &IUIAutomationElement, depth: usize, seen: &mut usize, out: &mut Vec<String>) {
        unsafe {
            let mut next = w.GetFirstChildElement(e).ok();
            while let Some(x) = next {
                *seen += 1;
                if *seen > 3000 || out.len() >= MOST_TABS {
                    return;
                }
                let kind = x.CurrentControlType().unwrap_or_default();
                if kind == UIA_TabItemControlTypeId {
                    out.push(x.CurrentName().map(|n| n.to_string()).unwrap_or_default());
                } else if kind != UIA_DocumentControlTypeId && depth < 14 {
                    // Pages themselves are left alone: only the browser's own frame is read.
                    look(w, &x, depth + 1, seen, out);
                }
                next = w.GetNextSiblingElement(&x).ok();
            }
        }
    }
    let read = || -> windows::core::Result<(String, Vec<String>)> {
        unsafe {
            let a: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL)?;
            let top = a.ElementFromHandle(h)?;
            let mut out = Vec::new();
            look(&a.ControlViewWalker()?, &top, 0, &mut 0, &mut out);
            Ok((top.CurrentName()?.to_string(), out))
        }
    };
    let (name, list) = read().unwrap_or_default();
    let private = name.ends_with("(Incognito)") || name.contains("[InPrivate]") || name.ends_with("(Private)") || name.ends_with("(Guest)");
    (!private).then_some(list)
}

/// A tab's name can carry extras: "Inbox - Memory usage - 80 MB". Every shorter form it could be.
fn forms(tab: &str) -> Vec<String> {
    let mut out = vec![tab.to_string()];
    for (i, _) in tab.rmatch_indices(" - ").take(4) {
        out.push(tab[..i].to_string());
    }
    out
}

/// "(3) Messages" → "Messages": the count changes all the time.
fn uncounted(t: &str) -> &str {
    t.strip_prefix('(').and_then(|r| r.split_once(") ")).filter(|(n, _)| n.trim_end_matches('+').chars().all(|c| c.is_ascii_digit())).map_or(t, |x| x.1)
}

fn fine(url: &str) -> bool {
    let l = url.to_ascii_lowercase();
    ["https://", "http://", "file:///"].iter().any(|p| l.starts_with(p)) && url.len() < 4000 && !url.chars().any(|c| c.is_control() || c == '"')
}

/// The address of each tab, by its name, from the profile's history. The latest visit wins.
pub fn addresses(exe: &str, profile: &str, tabs: &[String]) -> Vec<Option<String>> {
    let mut found = vec![None; tabs.len()];
    let Some(file) = folder(exe).map(|f| f.join(profile).join("History")) else { return found };
    // name → (tab, how much of it was cut off); fewer cuts are a better match
    let mut want: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
    for (i, t) in tabs.iter().enumerate() {
        for (cut, f) in forms(t).into_iter().enumerate().filter(|(_, f)| !f.trim().is_empty()) {
            want.entry(uncounted(&f).to_string()).or_default().push((i, cut));
        }
    }
    let mut best = vec![usize::MAX; tabs.len()];
    history(&file, |title, url| {
        if let Some(list) = want.get(uncounted(title)).filter(|_| fine(url)) {
            for (i, cut) in list {
                if *cut < best[*i] {
                    (best[*i], found[*i]) = (*cut, Some(url.to_string()));
                }
            }
        }
        best.iter().any(|b| *b > 0)
    });
    found
}

/// Reads titles and addresses, newest first, until `each` returns false. Uses the SQLite that
/// comes with Windows, loaded only for this.
fn history(file: &Path, mut each: impl FnMut(&str, &str) -> bool) -> Option<()> {
    struct Lib(HMODULE);
    impl Drop for Lib {
        fn drop(&mut self) {
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
    type Db = *mut c_void;
    if !file.is_file() {
        return None;
    }
    unsafe {
        let lib = Lib(LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?);
        let get = |n: PCSTR| GetProcAddress(lib.0, n);
        let open: extern "system" fn(*const c_char, *mut Db, c_int, *const c_char) -> c_int = std::mem::transmute(get(s!("sqlite3_open_v2"))?);
        let close: extern "system" fn(Db) -> c_int = std::mem::transmute(get(s!("sqlite3_close"))?);
        let prepare: extern "system" fn(Db, *const c_char, c_int, *mut Db, *mut *const c_char) -> c_int = std::mem::transmute(get(s!("sqlite3_prepare_v2"))?);
        let step: extern "system" fn(Db) -> c_int = std::mem::transmute(get(s!("sqlite3_step"))?);
        let text: extern "system" fn(Db, c_int) -> *const u8 = std::mem::transmute(get(s!("sqlite3_column_text"))?);
        let size: extern "system" fn(Db, c_int) -> c_int = std::mem::transmute(get(s!("sqlite3_column_bytes"))?);
        let finish: extern "system" fn(Db) -> c_int = std::mem::transmute(get(s!("sqlite3_finalize"))?);

        // "immutable" reads it as it is, without waiting for the browser to let go of it.
        let path: String = file.to_string_lossy().replace('\\', "/").chars().map(|c| match c {
            '%' => "%25".into(),
            '?' => "%3f".into(),
            '#' => "%23".into(),
            c => c.to_string(),
        }).collect();
        let uri = CString::new(format!("file:///{path}?immutable=1")).ok()?;
        const READ_ONLY: c_int = 0x1;
        const URI: c_int = 0x40;
        const ROW: c_int = 100;
        let (mut db, mut q): (Db, Db) = (std::ptr::null_mut(), std::ptr::null_mut());
        if open(uri.as_ptr(), &mut db, READ_ONLY | URI, std::ptr::null()) == 0 {
            let sql = c"SELECT title, url FROM urls ORDER BY last_visit_time DESC LIMIT 30000";
            if prepare(db, sql.as_ptr(), -1, &mut q, std::ptr::null_mut()) == 0 {
                let read = |i| {
                    let p = text(q, i);
                    let n = size(q, i).max(0) as usize;
                    if p.is_null() { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned() }
                };
                while step(q) == ROW {
                    if !each(&read(0), &read(1)) {
                        break;
                    }
                }
                finish(q);
            }
        }
        close(db);
    }
    Some(())
}

/// Opens a new window of a profile with these pages.
pub fn open(exe: &str, profile: &str, urls: &[String]) -> bool {
    let Some(f) = folder(exe).filter(|f| f.join(profile).is_dir()) else { return false };
    // Windows limits how long a command can be, so very many tabs go in several.
    let mut groups: Vec<Vec<&String>> = vec![vec![]];
    let mut long = 0;
    for u in urls.iter().filter(|u| fine(u)).take(MOST_TABS) {
        if long + u.len() > 24_000 {
            groups.push(vec![]);
            long = 0;
        }
        long += u.len() + 3;
        if let Some(g) = groups.last_mut() {
            g.push(u);
        }
    }
    for (i, g) in groups.iter().enumerate() {
        let mut c = Command::new(exe);
        c.arg(format!("--profile-directory={profile}"));
        if test_folder().is_some() {
            c.arg(format!("--user-data-dir={}", f.display())).arg("--no-first-run");
        }
        if i == 0 {
            c.arg("--new-window");
        } else {
            std::thread::sleep(std::time::Duration::from_millis(1500));
        }
        let quiet = std::process::Stdio::null;
        if c.args(g).stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn().is_err() {
            return false;
        }
    }
    true
}

/// Whether an open window already has most of these tabs.
pub fn same_tabs(want: &[String], have: &[String]) -> bool {
    let key = |t: &String| uncounted(t).split(" - ").next().unwrap_or_default().to_string();
    let have: Vec<String> = have.iter().map(key).collect();
    let hits = want.iter().filter(|t| have.contains(&key(t))).count();
    if want.is_empty() { have.is_empty() } else { hits * 2 > want.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_profile() {
        let f = ["Default", "Profile 1", "Profile 12", "Guest Profile"].map(String::from);
        assert_eq!(pick("Chrome", &f).unwrap(), "Default");
        assert_eq!(pick("Chrome.UserData.Profile1", &f).unwrap(), "Profile 1");
        assert_eq!(pick("Chrome.UserData.Profile12", &f).unwrap(), "Profile 12");
        assert!(pick("Chrome.UserData.Profile9", &f).is_none());
    }

    #[test]
    fn tab_names() {
        assert_eq!(forms("Inbox - me - Memory usage - 80 MB")[2], "Inbox - me");
        assert_eq!(uncounted("(3) Messages"), "Messages");
        assert_eq!(uncounted("(99+) Messages"), "Messages");
        assert_eq!(uncounted("(old) Notes"), "(old) Notes");
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(same_tabs(&v(&["(2) A", "B", "C"]), &v(&["C - Memory usage - 9 MB", "(5) A", "X"])));
        assert!(!same_tabs(&v(&["A", "B"]), &v(&["A", "X"])));
        assert!(!same_tabs(&[], &v(&["A"])));
    }

    #[test]
    fn only_pages_are_opened() {
        assert!(fine("https://example.com/a?b=c") && !fine("--proxy-server=x") && !fine("javascript:alert(1)") && !fine("https://a\" --x"));
    }
}
