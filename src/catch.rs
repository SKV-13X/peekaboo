//! Catches finished downloads and new screenshots, and offers what people do with them next.
//! One thread sleeps until Windows says something changed in the Downloads or Screenshots folder.

use std::path::Path;
use std::time::Duration;

use windows::core::{GUID, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::DataExchange::{GetClipboardOwner, IsClipboardFormatAvailable};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::UI::Shell::{FOLDERID_Downloads, FOLDERID_Screenshots, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

use crate::app::{post, App, Ev, Kind, T};
use crate::island::Peek;
use crate::sys::{self, Shared};
use crate::{clipboard, gfx, icons};

#[derive(Clone, PartialEq, Debug)]
pub struct Caught {
    pub path: String,
    pub shot: bool,
    /// False for a screenshot that only exists on the clipboard and in our own folder.
    pub kept: bool,
}

#[derive(Default)]
pub struct Catch {
    pub last: Option<Caught>,
    /// What happened after a button was pressed: "Text copied".
    pub said: Option<String>,
    shot_at: f64,
    watching: (bool, bool),
    stop: Option<Shared<HANDLE>>,
}

fn known(id: &GUID) -> Option<String> {
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok().map(sys::take).filter(|p| Path::new(p).is_dir())
}

fn ext(name: &str) -> String {
    Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Browsers write to a name like this and rename it when the file is complete.
fn unfinished(name: &str) -> bool {
    matches!(ext(name).as_str(), "crdownload" | "part" | "partial" | "download" | "opdownload" | "tmp" | "aria2")
}

fn picture(name: &str) -> bool {
    matches!(ext(name).as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp")
}

/// One folder being watched. The buffer has to stay put while Windows writes to it.
struct Dir {
    path: String,
    shots: bool,
    h: HANDLE,
    ready: HANDLE,
    over: Box<OVERLAPPED>,
    buf: Box<[u32; 4096]>,
    old: Option<String>,
}

impl Dir {
    fn new(path: &str, shots: bool) -> Option<Dir> {
        unsafe {
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
            let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED;
            let h = CreateFileW(&HSTRING::from(path), FILE_LIST_DIRECTORY.0, share, None, OPEN_EXISTING, flags, None).ok()?;
            let ready = CreateEventW(None, true, false, None).ok()?;
            let mut d = Dir { path: path.into(), shots, h, ready, over: Box::default(), buf: Box::new([0; 4096]), old: None };
            d.ask().then_some(d)
        }
    }

    fn ask(&mut self) -> bool {
        *self.over = OVERLAPPED { hEvent: self.ready, ..Default::default() };
        let n = size_of_val(&*self.buf) as u32;
        unsafe { ReadDirectoryChangesW(self.h, self.buf.as_mut_ptr() as *mut _, n, false, FILE_NOTIFY_CHANGE_FILE_NAME, None, Some(&mut *self.over), None) }.is_ok()
    }

    /// The names of files that have just been finished.
    fn read(&mut self) -> Vec<String> {
        let mut n = 0;
        if unsafe { GetOverlappedResult(self.h, &*self.over, &mut n, false) }.is_err() || n == 0 {
            return Vec::new();
        }
        let mut done = Vec::new();
        let bytes = unsafe { std::slice::from_raw_parts(self.buf.as_ptr() as *const u8, (n as usize).min(size_of_val(&*self.buf))) };
        for (action, name) in entries(bytes) {
            match FILE_ACTION(action) {
                FILE_ACTION_RENAMED_OLD_NAME => self.old = Some(name),
                FILE_ACTION_RENAMED_NEW_NAME => {
                    if self.old.take().is_some_and(|o| unfinished(&o)) && !unfinished(&name) && !self.shots {
                        done.push(name);
                    }
                }
                FILE_ACTION_ADDED if self.shots && picture(&name) => done.push(name),
                _ => {}
            }
        }
        done
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        unsafe {
            // Windows must be done with the buffer before it goes.
            let _ = CancelIoEx(self.h, Some(&*self.over));
            let mut n = 0;
            let _ = GetOverlappedResult(self.h, &*self.over, &mut n, true);
            let _ = CloseHandle(self.h);
            let _ = CloseHandle(self.ready);
        }
    }
}

/// Splits what ReadDirectoryChangesW wrote into (action, name).
fn entries(b: &[u8]) -> Vec<(u32, String)> {
    let u32_at = |i: usize| b.get(i..i + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]));
    let (mut out, mut at) = (Vec::new(), 0usize);
    while let (Some(next), Some(action), Some(len)) = (u32_at(at), u32_at(at + 4), u32_at(at + 8)) {
        let Some(name) = b.get(at + 12..at + 12 + len as usize) else { break };
        let w: Vec<u16> = name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        out.push((action, String::from_utf16_lossy(&w)));
        if next == 0 {
            break;
        }
        at += next as usize;
    }
    out
}

/// Waits until whoever made the file has let go of it.
fn settled(path: &str) -> bool {
    for _ in 0..25 {
        std::thread::sleep(Duration::from_millis(80));
        if std::fs::metadata(path).is_ok_and(|m| m.len() > 0) && std::fs::File::open(path).is_ok() {
            return true;
        }
    }
    false
}

fn watch(dirs: &[(String, bool)], stop: HANDLE, send: &dyn Fn(Caught)) {
    let mut dirs: Vec<Dir> = dirs.iter().filter_map(|(p, s)| Dir::new(p, *s)).collect();
    while !dirs.is_empty() {
        let all: Vec<HANDLE> = std::iter::once(stop).chain(dirs.iter().map(|d| d.ready)).collect();
        let i = unsafe { WaitForMultipleObjects(&all, false, INFINITE) }.0 as usize;
        if i == 0 || i > dirs.len() {
            return;
        }
        let d = &mut dirs[i - 1];
        let names = d.read();
        let (path, shots, alive) = (d.path.clone(), d.shots, d.ask());
        if !alive {
            dirs.remove(i - 1);
        }
        // Several at once: the newest is the one to talk about.
        if let Some(n) = names.last() {
            let p = format!("{}\\{n}", path.trim_end_matches('\\'));
            if settled(&p) {
                send(Caught { path: p, shot: shots, kept: true });
            }
        }
    }
}

/// Where screenshots that were never saved wait. Only the last ten are kept.
fn waiting_room() -> std::path::PathBuf {
    let d = sys::data_dir().join("screenshots");
    let _ = std::fs::create_dir_all(&d);
    let mut all: Vec<_> = std::fs::read_dir(&d).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| picture(&p.to_string_lossy())).collect();
    all.sort();
    for old in all.iter().take(all.len().saturating_sub(9)) {
        let _ = std::fs::remove_file(old);
    }
    d
}

impl App {
    pub fn catch_start(&mut self) {
        let want = (self.set.catch_downloads, self.set.catch_shots);
        if want == self.catch.watching {
            return;
        }
        self.catch_stop();
        self.catch.watching = want;
        let mut dirs = Vec::new();
        if want.0 {
            dirs.extend(known(&FOLDERID_Downloads).map(|p| (p, false)));
        }
        if want.1 {
            dirs.extend(known(&FOLDERID_Screenshots).map(|p| (p, true)));
        }
        let Ok(stop) = (unsafe { CreateEventW(None, true, false, None) }) else { return };
        self.catch.stop = Some(Shared(stop));
        let stop = Shared(stop);
        std::thread::spawn(move || {
            let stop = stop.get();
            watch(&dirs, stop, &|c| post(Ev::Caught(c)));
            unsafe {
                let _ = WaitForMultipleObjects(&[stop], false, INFINITE);
                let _ = CloseHandle(stop);
            }
        });
    }

    pub fn catch_stop(&mut self) {
        self.catch.watching = (false, false);
        if let Some(s) = self.catch.stop.take() {
            unsafe {
                let _ = SetEvent(s.get());
            }
        }
    }

    pub fn caught(&mut self, c: Caught) {
        if self.privacy.on {
            return;
        }
        if c.shot {
            // The clipboard copy of the same picture isn't needed any more.
            self.catch.shot_at = sys::now();
            self.cancel(T::Shot);
        }
        let name = sys::file_name(&c.path);
        self.remember(if c.shot { "Screenshot" } else { "Downloaded" }, &name, if c.shot { "shot" } else { "download" });
        self.catch.last = Some(c);
        self.catch.said = None;
        self.peek(Peek::Caught, 7.0);
    }

    /// The clipboard changed. If a screenshot tool did it, wait a moment for the file it may save.
    pub fn shot_copied(&mut self) {
        if !self.set.catch_shots || self.privacy.on || sys::now() - self.catch.shot_at < 3.0 {
            return;
        }
        let tool = unsafe {
            let has = [8u32, 17, 2].iter().any(|f| IsClipboardFormatAvailable(*f).is_ok());
            GetClipboardOwner().ok().filter(|_| has).and_then(|h| sys::process_path(sys::window_pid(h)))
        };
        let tool = tool.map(|p| sys::file_name(&p).to_lowercase()).unwrap_or_default();
        if ["snippingtool", "screenclippinghost", "screensketch"].iter().any(|t| tool.starts_with(t)) {
            self.after(T::Shot, 1.6);
        }
    }

    /// No file came, so the picture is taken from the clipboard.
    pub fn shot_from_clipboard(&mut self) {
        std::thread::spawn(|| {
            let _com = sys::Com::mta();
            let Some(p) = clipboard::picture_now() else { return };
            let t = sys::local(sys::now(), None);
            let name = format!("Screenshot {:04}-{:02}-{:02} {:02}{:02}{:02}.png", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
            let path = waiting_room().join(name);
            if p.save_png(&path).is_ok() {
                post(Ev::Caught(Caught { path: path.to_string_lossy().into_owned(), shot: true, kept: false }));
            }
        });
    }

    pub fn catch_said(&mut self, s: String) {
        self.catch.said = Some(s);
        self.after(T::Peek, 2.0);
        self.redraw(Kind::Island);
    }

    fn catch_done(&mut self) {
        self.isl.peek = None;
        self.redraw(Kind::Island);
    }

    /// The row that peeks out, with what to do next.
    pub fn catch_row(&mut self, ui: &mut crate::ui::Ui, r: gfx::Rect) {
        use crate::ui::*;
        use gfx::*;
        let Some(c) = self.catch.last.clone() else { return };
        let pic = rect(r.x, r.cy() - 19.0, 38.0, 38.0);
        let resp = ui.zone(id("c-pic", 0), pic);
        match self.images.thumb(&c.path, 96) {
            Some(b) if c.shot => ui.g.image(&b, pic, 8.0),
            Some(b) => {
                let k = (38.0 / b.w).min(38.0 / b.h);
                ui.g.image(&b, pic.centered(b.w * k, b.h * k), 4.0);
            }
            None => ui.g.icon(if c.shot { icons::PHOTO } else { icons::DOCUMENT }, pic.cx(), pic.cy(), 22.0, ink::TERTIARY),
        }
        if resp.dragged {
            self.shelf_drag_out(vec![c.path.clone()]);
        }
        let mut x = r.right() - 14.0;
        let mut button = |ui: &mut Ui, n: usize, glyph: char, tip: &str| {
            let hit = ui.icon_button(id("c-b", n), (x, r.cy()), 30.0, glyph, 15.0, ink::PRIMARY, true, tip);
            x -= 36.0;
            hit
        };
        let shelf = button(ui, 0, icons::SHELF, "Add to shelf");
        let second = if c.kept { button(ui, 1, icons::FOLDER, "Show in folder") } else { button(ui, 1, icons::SAVE, "Save to Screenshots") };
        let third = if c.shot { button(ui, 2, icons::TEXT, "Copy the text in it") } else { button(ui, 2, icons::OPEN, "Open") };
        let title = self.catch.said.clone().unwrap_or(if c.shot { "Screenshot".into() } else { "Downloaded".into() });
        crate::cards::two_lines(ui, rect(r.x + 50.0, r.y, x + 18.0 - r.x - 58.0, r.h), &title, &sys::file_name(&c.path));
        if resp.clicked {
            sys::open(&c.path);
            self.catch_done();
        }
        if shelf {
            self.shelf_add(vec![c.path.clone()]);
            self.isl.inside = false;
            self.peek(Peek::Shelf, 2.0);
        }
        if second {
            if c.kept {
                sys::reveal(&c.path);
                self.catch_done();
            } else {
                let to = known(&FOLDERID_Screenshots).map(|d| Path::new(&d).join(sys::file_name(&c.path)));
                match to.filter(|t| !t.exists() && std::fs::copy(&c.path, t).is_ok()) {
                    Some(t) => {
                        // Our own copy shouldn't be announced as a new screenshot.
                        self.catch.shot_at = sys::now();
                        self.catch.last = Some(Caught { path: t.to_string_lossy().into_owned(), shot: true, kept: true });
                        self.catch_said("Saved".into());
                    }
                    None => self.catch_said("Couldn't save it".into()),
                }
            }
        }
        if third {
            if c.shot {
                self.catch_said("Reading…".into());
                let p = c.path.clone();
                std::thread::spawn(move || {
                    let words = {
                        let _com = sys::Com::mta();
                        clipboard::read_words(Path::new(&p))
                    };
                    let said = match &words {
                        None => "No text found",
                        Some(w) if clipboard::put(&clipboard::Put::Text(w.clone())) => "Text copied",
                        Some(_) => "The clipboard is busy",
                    };
                    post(Ev::CatchSaid(said.into()));
                });
            } else {
                sys::open(&c.path);
                self.catch_done();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn names() {
        assert!(unfinished("Unconfirmed 123.crdownload") && unfinished("a.pdf.part") && !unfinished("a.pdf"));
        assert!(picture("Screenshot 1.PNG") && !picture("notes.txt"));
        assert!(entries(&[1, 2, 3]).is_empty());
        assert!(entries(&[0, 0, 0, 0, 1, 0, 0, 0, 255, 0, 0, 0]).is_empty());
    }

    /// For real, in folders of our own.
    #[test]
    fn catches_what_finishes() {
        let base = std::env::temp_dir().join(format!("peekaboo-catch-{}", std::process::id()));
        let (down, shots) = (base.join("down"), base.join("shots"));
        std::fs::create_dir_all(&down).unwrap();
        std::fs::create_dir_all(&shots).unwrap();
        let dirs = [(down.to_string_lossy().into_owned(), false), (shots.to_string_lossy().into_owned(), true)];
        let got = Mutex::new(Vec::<Caught>::new());
        let stop = Shared(unsafe { CreateEventW(None, true, false, None) }.unwrap());
        std::thread::scope(|s| {
            let t = s.spawn(|| watch(&dirs, stop.get(), &|c| got.lock().unwrap().push(c)));
            std::thread::sleep(Duration::from_millis(200));
            std::fs::write(down.join("film.crdownload"), "abc").unwrap();
            std::fs::write(down.join("typed.txt"), "not a download").unwrap();
            std::fs::rename(down.join("film.crdownload"), down.join("film.mp4")).unwrap();
            std::fs::rename(down.join("typed.txt"), down.join("renamed.txt")).unwrap();
            std::thread::sleep(Duration::from_millis(500));
            std::fs::write(shots.join("Screenshot 1.png"), "png").unwrap();
            std::fs::write(shots.join("desktop.ini"), "x").unwrap();
            std::thread::sleep(Duration::from_millis(500));
            unsafe { SetEvent(stop.get()).unwrap() };
            t.join().unwrap();
        });
        unsafe { CloseHandle(stop.get()).unwrap() };
        let got: Vec<(String, bool)> = got.into_inner().unwrap().into_iter().map(|c| (sys::file_name(&c.path), c.shot)).collect();
        assert_eq!(got, [("film.mp4".to_string(), false), ("Screenshot 1.png".to_string(), true)]);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
