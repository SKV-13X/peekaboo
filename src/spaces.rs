//! Workspaces: remembers which apps are open and where their windows are, and brings them
//! back. Nothing is ever closed. Runs only when asked to.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::Interface;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{IShellWindows, IWebBrowser2, ShellWindows};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{item, post, App, Ev, Kind, MenuItem};
use crate::entry::Field;
use crate::gfx::*;
use crate::ui::*;
use crate::{browser, icons, recents, sys};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Win {
    /// A program, or a Store app as "shell:AppsFolder\…".
    app: String,
    title: String,
    /// For File Explorer: the folder it shows.
    #[serde(default)]
    folder: Option<String>,
    maximised: bool,
    minimised: bool,
    /// left, top, right, bottom when neither
    at: [i32; 4],
    /// For a browser: whose window it is and what's in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    web: Option<Web>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Web {
    /// The profile's folder, such as "Profile 1".
    profile: String,
    /// What the person calls it.
    #[serde(default)]
    called: String,
    tabs: Vec<Tab>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Tab {
    name: String,
    /// None when the address couldn't be found.
    url: Option<String>,
}

/// A window that is open now, with what's needed to recognise it.
struct Open {
    h: isize,
    app: String,
    title: String,
    folder: Option<String>,
    profile: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Space {
    pub id: u64,
    pub name: String,
    pub windows: Vec<Win>,
}

#[derive(Default)]
pub struct Spaces {
    pub list: Vec<Space>,
    /// The one being brought back.
    pub busy: Option<u64>,
}

const ROW: f32 = 48.0;

fn file() -> std::path::PathBuf {
    sys::data_dir().join("workspaces.json")
}

impl Spaces {
    pub fn load() -> Spaces {
        Spaces { list: std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(), busy: None }
    }
}

fn unescape(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// "file:///D:/My%20files" → "D:\My files"; "file://server/share" → "\\server\share"
fn folder_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file:")?;
    let path = unescape(rest).replace('/', "\\");
    Some(path.strip_prefix("\\\\\\").map(str::to_string).unwrap_or(path))
}

/// The folder each File Explorer window shows.
fn folders() -> Vec<(isize, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(all) = CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL) else { return out };
        for i in 0..all.Count().unwrap_or(0) {
            let Ok(b) = all.Item(&VARIANT::from(i)).and_then(|d| d.cast::<IWebBrowser2>()) else { continue };
            if let (Ok(h), Some(f)) = (b.HWND(), b.LocationURL().ok().and_then(|u| folder_of(&u.to_string()))) {
                out.push((h.0, f));
            }
        }
    }
    out
}

/// Windows a person would say are open, front to back, with the app each belongs to.
fn open_windows() -> Vec<(HWND, String)> {
    let me = std::process::id();
    recents::windows()
        .into_iter()
        .filter(|h| {
            recents::is_app_window(*h)
                && !recents::cloaked(*h)
                && !sys::window_title(*h).is_empty()
                && unsafe { GetWindow(*h, GW_OWNER) }.map_or(true, |o| o.is_invalid())
                && !matches!(sys::class_name(*h).as_str(), "Progman" | "Shell_TrayWnd" | "Windows.UI.Core.CoreWindow")
                && sys::window_pid(*h) != me
        })
        .filter_map(|h| recents::app_of(h).map(|a| (h, a)))
        .collect()
}

fn look() -> Vec<Win> {
    let folders = folders();
    let mut out = Vec::new();
    for (h, app) in open_windows() {
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if unsafe { GetWindowPlacement(h, &mut p) }.is_err() {
            continue;
        }
        let folder = folders.iter().find(|f| f.0 == h.0 as isize).map(|f| f.1.clone());
        // An Explorer window showing something that isn't a folder can't be brought back.
        if sys::file_name(&app).eq_ignore_ascii_case("explorer.exe") && folder.is_none() {
            continue;
        }
        let mut web = None;
        if browser::is_browser(&app) {
            let id = recents::window_id(h).unwrap_or_default();
            // Private windows aren't written down. Web apps can't be told apart from the browser.
            let Some(names) = browser::tabs(h).filter(|_| !browser::is_web_app(&id)) else { continue };
            web = browser::profile(&app, &id).map(|profile| {
                let urls = browser::addresses(&app, &profile, &names);
                let called = browser::profile_name(&app, &profile).unwrap_or_default();
                Web { profile, called, tabs: names.into_iter().zip(urls).map(|(name, url)| Tab { name, url }).collect() }
            });
        }
        let r = p.rcNormalPosition;
        let show = SHOW_WINDOW_CMD(p.showCmd as i32);
        out.push(Win {
            app,
            title: sys::window_title(h),
            folder,
            maximised: show == SW_SHOWMAXIMIZED || (show == SW_SHOWMINIMIZED && p.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0),
            minimised: show == SW_SHOWMINIMIZED,
            at: [r.left, r.top, r.right, r.bottom],
            web,
        });
        if out.len() == 60 {
            break;
        }
    }
    out
}

fn place(h: HWND, w: &Win) {
    let [left, top, right, bottom] = w.at;
    let mut r = RECT { left, top, right, bottom };
    unsafe {
        if MonitorFromRect(&r, MONITOR_DEFAULTTONULL).is_invalid() {
            // That display isn't connected any more.
            r = RECT { left: 80, top: 80, right: 80 + (right - left).min(1200), bottom: 80 + (bottom - top).min(800) };
        }
        let show = if w.minimised { SW_SHOWMINNOACTIVE } else if w.maximised { SW_SHOWMAXIMIZED } else { SW_SHOWNOACTIVATE };
        let mut flags = WPF_ASYNCWINDOWPLACEMENT;
        if w.minimised && w.maximised {
            flags |= WPF_RESTORETOMAXIMIZED;
        }
        let p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, flags, showCmd: show.0 as u32, rcNormalPosition: r, ..Default::default() };
        let _ = SetWindowPlacement(h, &p);
    }
}

/// Pairs saved windows with open ones of the same app: first by folder or title, then any that's left.
/// A browser window has to be the same profile's and, by `same`, hold the same tabs.
fn pair(want: &[Win], open: &[Open], same: &dyn Fn(&Web, isize) -> bool) -> Vec<Option<isize>> {
    let mut used: Vec<isize> = Vec::new();
    let mut out = vec![None; want.len()];
    for exact in [true, false] {
        for (i, w) in want.iter().enumerate() {
            if out[i].is_some() {
                continue;
            }
            let hit = open.iter().find(|o| {
                !used.contains(&o.h)
                    && o.app.eq_ignore_ascii_case(&w.app)
                    && match &w.web {
                        Some(web) => o.profile.as_deref() == Some(&web.profile) && (!exact || o.title == w.title) && same(web, o.h),
                        None if w.folder.is_some() => o.folder == w.folder,
                        None => !exact || o.title == w.title,
                    }
            });
            if let Some(o) = hit {
                used.push(o.h);
                out[i] = Some(o.h);
            }
        }
    }
    out
}

/// Opens what's missing and puts every window where it was. Returns the apps that never showed up.
fn bring_back(space: &Space) -> Vec<String> {
    let now = || {
        let folders = folders();
        open_windows()
            .into_iter()
            .map(|(h, app)| Open {
                h: h.0 as isize,
                title: sys::window_title(h),
                folder: folders.iter().find(|f| f.0 == h.0 as isize).map(|f| f.1.clone()),
                profile: browser::is_browser(&app).then(|| browser::profile(&app, &recents::window_id(h).unwrap_or_default())).flatten(),
                app,
            })
            .collect::<Vec<_>>()
    };
    let same = |web: &Web, h: isize| {
        let want: Vec<String> = web.tabs.iter().map(|t| t.name.clone()).collect();
        browser::tabs(HWND(h as *mut _)).is_some_and(|have| browser::same_tabs(&want, &have))
    };
    let first = pair(&space.windows, &now(), &same);
    let mut placed = vec![false; space.windows.len()];
    // Browser windows one at a time, so each new window is known to be the one just asked for.
    for (i, w) in space.windows.iter().enumerate().filter(|(i, _)| first[*i].is_none()) {
        let Some(web) = &w.web else { continue };
        let before: Vec<isize> = now().iter().map(|o| o.h).collect();
        let urls: Vec<String> = web.tabs.iter().filter_map(|t| t.url.clone()).collect();
        if !browser::open(&w.app, &web.profile, &urls) {
            continue;
        }
        let until = Instant::now() + Duration::from_secs(12);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(250));
            if let Some(o) = now().into_iter().find(|o| !before.contains(&o.h) && o.profile.as_deref() == Some(&web.profile)) {
                std::thread::sleep(Duration::from_millis(300));
                place(HWND(o.h as *mut _), w);
                placed[i] = true;
                break;
            }
        }
    }
    let mut started: Vec<&str> = Vec::new();
    for (w, _) in space.windows.iter().zip(&first).filter(|(w, h)| h.is_none() && w.web.is_none()) {
        match &w.folder {
            Some(f) => {
                sys::open(f);
            }
            // Once per app: browsers and editors reopen their own windows.
            None if !started.contains(&w.app.as_str()) => {
                started.push(&w.app);
                sys::open(&w.app);
            }
            None => {}
        }
    }
    let until = Instant::now() + Duration::from_secs(15);
    // Browser windows are settled by now, one way or the other.
    let done = |i: usize, placed: &[bool]| placed[i] || (space.windows[i].web.is_some() && first[i].is_none());
    loop {
        let mut found = first.clone();
        for (f, n) in found.iter_mut().zip(pair(&space.windows, &now(), &|_, _| false)) {
            *f = f.or(n);
        }
        // Back to front, so the stacking comes out right too.
        for i in (0..found.len()).rev() {
            if let (Some(h), false) = (found[i], placed[i]) {
                if first[i].is_none() {
                    std::thread::sleep(Duration::from_millis(150)); // new windows place themselves first
                }
                place(HWND(h as *mut _), &space.windows[i]);
                placed[i] = true;
            }
        }
        if (0..placed.len()).all(|i| done(i, &placed)) || Instant::now() > until {
            break;
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    let mut missing: Vec<String> = Vec::new();
    for (w, _) in space.windows.iter().zip(&placed).filter(|(_, p)| !**p) {
        let n = name(&w.app);
        // A second window of an app that did open isn't worth mentioning.
        let came = space.windows.iter().zip(&placed).any(|(x, p)| *p && x.app == w.app);
        if !came && !missing.contains(&n) {
            missing.push(n);
        }
    }
    missing
}

fn name(app: &str) -> String {
    if app.starts_with("shell:") {
        crate::media::shell_name(app).unwrap_or("App".into())
    } else {
        recents::app_name(app)
    }
}

impl App {
    fn spaces_write(&mut self) {
        if let Ok(b) = serde_json::to_vec_pretty(&self.spaces.list) {
            let _ = sys::write_safely(&file(), &b);
        }
        self.redraw(Kind::Island);
    }

    /// Remembers what's open now, under a name.
    pub fn space_save(&mut self, called: &str) {
        let called: String = called.trim().chars().take(40).collect();
        let id = self.spaces.list.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        let name = if called.is_empty() { format!("Workspace {id}") } else { called };
        std::thread::spawn(move || {
            let _com = sys::Com::sta();
            post(Ev::SpaceSeen(Space { id, name, windows: look() }));
        });
    }

    pub fn space_seen(&mut self, s: Space) {
        if s.windows.is_empty() {
            return self.notice("Nothing to save", "Open the apps you want in it first.", "space");
        }
        match self.spaces.list.iter_mut().find(|x| x.id == s.id) {
            Some(x) => *x = s,
            None => self.spaces.list.insert(0, s),
        }
        self.spaces_write();
    }

    pub fn space_open(&mut self, id: u64) {
        if self.spaces.busy.is_some() {
            return;
        }
        let Some(s) = self.spaces.list.iter().find(|s| s.id == id).cloned() else { return };
        self.spaces.busy = Some(id);
        self.redraw(Kind::Island);
        std::thread::spawn(move || {
            let _com = sys::Com::sta();
            let missing = bring_back(&s);
            post(Ev::SpaceReady(s.name, missing));
        });
    }

    pub fn space_ready(&mut self, name: String, missing: Vec<String>) {
        self.spaces.busy = None;
        let (t, d) = if missing.is_empty() {
            (format!("{name} is ready"), "Everything is back in place.".to_string())
        } else {
            (format!("{name} is mostly ready"), format!("Didn't open: {}", missing.join(", ")))
        };
        self.notice(&t, &d, "space");
    }

    /// Turns the workspace's row into a box with its name in it.
    fn space_rename_start(&mut self, id: u64) {
        let Some(name) = self.spaces.list.iter().find(|s| s.id == id).map(|s| s.name.clone()) else { return };
        self.entry_start(Field::Rename(id));
        (self.entry.text, self.entry.selected) = (name, true);
    }

    pub fn space_rename(&mut self, id: u64, name: &str) {
        let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect();
        if let Some(s) = self.spaces.list.iter_mut().find(|s| s.id == id).filter(|_| !name.is_empty()) {
            s.name = name;
            self.spaces_write();
        }
    }

    fn space_menu(&mut self, id: u64) {
        let Some(s) = self.spaces.list.iter().find(|s| s.id == id) else { return };
        let name = s.name.clone();
        self.menu(vec![
            item("Open", move |a| a.space_open(id)),
            item("Rename", move |a| a.space_rename_start(id)),
            item("Update to what's open now", move |_| {
                std::thread::spawn(move || {
                    let _com = sys::Com::sta();
                    post(Ev::SpaceSeen(Space { id, name, windows: look() }));
                });
            }),
            MenuItem::Line,
            item("Delete", move |a| {
                a.spaces.list.retain(|s| s.id != id);
                a.spaces_write();
            }),
        ]);
    }

    pub fn spaces_height(&self) -> f32 {
        44.0 + if self.spaces.list.is_empty() { 46.0 } else { self.spaces.list.len().min(4) as f32 * ROW }
    }

    pub fn spaces_draw(&mut self, ui: &mut Ui, w: f32, h: f32) {
        let bw = ui.chip_width("Save what's open");
        self.entry_draw(ui, rect(0.0, 0.0, w - bw - 10.0, 34.0), Field::Space, icons::SPACES, "Name a workspace");
        if ui.chip(id("sp-save", 0), w - bw, 17.0, "Save what's open", Look::Main(ink::FOCUS)) {
            let t = if self.entry.on == Some(Field::Space) { std::mem::take(&mut self.entry.text) } else { String::new() };
            self.space_save(&t);
        }
        if self.spaces.list.is_empty() {
            let r = rect(0.0, 48.0, w, 20.0);
            ui.g.text("Saves your open apps and where their windows are. One click brings them back.", r, font(12.0, 400), ink::SECONDARY, Align::Center);
            return;
        }
        let list = self.spaces.list.clone();
        let mut act = None;
        ui.scroll(id("spaces", 0), rect(0.0, 44.0, w, h - 44.0), false, |ui, _| {
            for (i, s) in list.iter().enumerate() {
                let k = s.id as usize;
                let r = rect(0.0, i as f32 * ROW, w - 6.0, ROW - 6.0);
                if self.entry.typing && self.entry.on == Some(Field::Rename(s.id)) {
                    self.entry_draw(ui, r, Field::Rename(s.id), icons::NOTE, "Name this workspace");
                    continue;
                }
                let resp = ui.well(id("sp", k), r);
                // Each browser profile counts on its own, with its own picture.
                let mut apps: Vec<(&str, Option<&str>)> = Vec::new();
                for x in &s.windows {
                    let one = (x.app.as_str(), x.web.as_ref().map(|w| w.profile.as_str()));
                    if !apps.contains(&one) {
                        apps.push(one);
                    }
                }
                let n = s.windows.len();
                let line = if self.spaces.busy == Some(s.id) {
                    "Opening…".to_string()
                } else {
                    let tabs: usize = s.windows.iter().filter_map(|x| x.web.as_ref()).map(|x| x.tabs.len()).sum();
                    let mut who: Vec<&str> = Vec::new();
                    for x in s.windows.iter().filter_map(|x| x.web.as_ref()).map(|x| if x.called.is_empty() { &x.profile } else { &x.called }) {
                        if !who.contains(&x.as_str()) {
                            who.push(x);
                        }
                    }
                    let windows = format!("{n} window{}", if n == 1 { "" } else { "s" });
                    if tabs > 0 {
                        format!("{windows}, {tabs} tab{} · {}", if tabs == 1 { "" } else { "s" }, who.join(", "))
                    } else {
                        format!("{windows} in {} app{}", apps.len(), if apps.len() == 1 { "" } else { "s" })
                    }
                };
                crate::cards::two_lines(ui, rect(14.0, r.y, 230.0, r.h), &s.name, &line);
                let hot = ui.ease(id("sp-h", k), if ui.over(r) { 1.0 } else { 0.0 }, 0.14);
                let nw = ui.g.width(&s.name, font(13.0, 600)).min(200.0);
                let mut rename = false;
                ui.fade(hot, |ui| {
                    rename = ui.icon_button(id("sp-name", k), (14.0 + nw + 17.0, r.cy() - 9.0), 22.0, icons::NOTE, 11.0, ink::SECONDARY, false, "Rename");
                });
                let mut x = r.right() - 44.0;
                for (a, profile) in apps.iter().take(6).rev() {
                    let pic = rect(x - 22.0, r.cy() - 11.0, 22.0, 22.0);
                    let badged = profile.and_then(|p| browser::profile_icon(a, p)).and_then(|f| self.images.icon(&f, 64));
                    match badged.or_else(|| self.images.icon(a, 64)) {
                        Some(b) => ui.g.image(&b, pic, 0.0),
                        None => ui.g.icon(icons::DOCUMENT, pic.cx(), pic.cy(), 14.0, ink::TERTIARY),
                    }
                    x -= 28.0;
                }
                if ui.icon_button(id("sp-more", k), (r.right() - 20.0, r.cy()), 26.0, icons::MORE, 13.0, ink::SECONDARY, false, "") || resp.context {
                    act = Some((s.id, 1));
                } else if rename {
                    act = Some((s.id, 2));
                } else if resp.clicked {
                    act = Some((s.id, 0));
                }
            }
            list.len() as f32 * ROW - 6.0
        });
        match act {
            Some((id, 1)) => self.space_menu(id),
            Some((id, 2)) => self.space_rename_start(id),
            Some((id, _)) => self.space_open(id),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_links() {
        assert_eq!(folder_of("file:///D:/My%20files/a").unwrap(), "D:\\My files\\a");
        assert_eq!(folder_of("file://server/share").unwrap(), "\\\\server\\share");
        assert_eq!(folder_of("file:///C:/100%25%zz").unwrap(), "C:\\100%%zz");
        assert!(folder_of("").is_none());
    }

    #[test]
    fn pairs_by_title_then_app() {
        let w = |app: &str, title: &str, folder: Option<&str>| Win {
            app: app.into(),
            title: title.into(),
            folder: folder.map(Into::into),
            maximised: false,
            minimised: false,
            at: [0; 4],
            web: None,
        };
        let o = |h, app: &str, title: &str, folder: Option<&str>| Open { h, app: app.into(), title: title.into(), folder: folder.map(Into::into), profile: None };
        let want = [w("a", "one", None), w("a", "two", None), w("E", "x", Some("D:\\")), w("b", "gone", None)];
        let open = [o(1, "A", "two", None), o(2, "a", "other", None), o(3, "E", "C", Some("C:\\"))];
        assert_eq!(pair(&want, &open, &|_, _| true), [Some(2), Some(1), None, None]);

        // A browser window only matches one of its own profile.
        let b = |p: &str| Win { web: Some(Web { profile: p.into(), called: String::new(), tabs: vec![] }), ..w("c", "Page", None) };
        let c = |h, p: &str| Open { profile: Some(p.into()), ..o(h, "c", "Page", None) };
        assert_eq!(pair(&[b("Profile 1"), b("Default")], &[c(1, "Default"), c(2, "Profile 2")], &|_, _| true), [None, Some(1)]);
        assert_eq!(pair(&[b("Default")], &[c(1, "Default")], &|_, _| false), [None]);
    }
}
