//! Everything you copied in the last day (or week): noticing copies, keeping them and
//! putting them back. The window that shows them is in `clip_win.rs`.
//!
//! Windows says when the clipboard changes. A short-lived thread then reads it, because
//! another app may still be holding it or making the data. Nothing here polls.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{w, Result, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Globalization::{
    FoldStringW, IdnToAscii, MultiByteToWideChar, MAP_COMPOSITE, MULTI_BYTE_TO_WIDE_CHAR_FLAGS,
};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::UrlCombineW;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::app::{host, post, App, Ev};
use crate::clip_win::View;
use crate::pixels::Pixels;
use crate::sys;

const MAX_ITEMS: usize = 500;
/// Pictures are kept as files, so there is a tighter limit on those.
const MAX_PICTURES: usize = 100;
const MAX_TEXT: usize = 200 * 1024;
const MAX_ALL_TEXT: usize = 8 << 20;
const MAX_PIXELS: u64 = 40_000_000;
const MAX_FILES: usize = 5000;
const CUT_MARK: &str = "\n\n[Cut here: this copy was longer than 200 KB]";

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum ClipKind {
    Text,
    Link,
    Colour,
    Image,
    File,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Clip {
    pub id: u64,
    pub kind: ClipKind,
    pub text: String,
    #[serde(default)]
    pub files: Vec<String>,
    /// File name of the picture in `folder()`. It is made from the picture's contents,
    /// so copying the same picture twice gives the same name.
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub size: (u32, u32),
    /// The program it was copied from.
    #[serde(default)]
    pub app: Option<String>,
    pub at: f64,
    #[serde(default)]
    pub pinned: bool,
    /// Words found inside a picture, so search can find it. Read on this PC.
    #[serde(default)]
    pub words: Option<String>,
}

impl Clip {
    pub fn picture(&self) -> Option<PathBuf> {
        self.image.as_ref().map(|n| folder().join(n))
    }
    fn same(&self, o: &Clip) -> bool {
        self.kind == o.kind
            && match self.kind {
                ClipKind::Image => self.image == o.image,
                ClipKind::File => self.files == o.files,
                _ => self.text == o.text,
            }
    }
}

/// A look at a link: what the page calls itself, and its picture.
pub struct Page {
    pub title: String,
    pub text: String,
    pub image: Option<Pixels>,
}

/// About one copied file. `size` is None for folders and anything that isn't there.
pub struct FileInfo {
    pub there: bool,
    pub size: Option<u64>,
}

#[derive(Default)]
pub struct Clipboard {
    pub items: Vec<Clip>,
    /// The clip just copied, so its row can say so.
    pub copied: Option<u64>,
    /// Everything the open window needs. Gone when it closes.
    pub view: Option<Box<View>>,
    /// Program names already looked up.
    pub names: HashMap<String, String>,
    /// The clip that is on the clipboard now, and the clipboard's change number at the time.
    /// It is still there with its formatting, which we don't keep.
    pub live: (u64, u32),
    /// Where the window was put, and where it was dragged to.
    pub placed: (i32, i32),
    pub dropped: Option<(i32, i32)>,
}

// ---- keeping ------------------------------------------------------------------

pub fn folder() -> PathBuf {
    let dir = sys::data_dir().join("clips");
    let _ = std::fs::create_dir_all(&dir);
    dir
}
fn history() -> PathBuf {
    folder().join("history.json")
}

/// The newest list waiting to be written, and whether a thread is about to write it.
struct Saver {
    next: Option<Vec<Clip>>,
    busy: bool,
}
static SAVER: Mutex<Saver> = Mutex::new(Saver { next: None, busy: false });
static WRITING: Mutex<()> = Mutex::new(());

fn write_waiting() {
    let _one = WRITING.lock().unwrap();
    let list = {
        let mut s = SAVER.lock().unwrap();
        s.busy = false;
        s.next.take()
    };
    if let Some(b) = list.and_then(|l| serde_json::to_vec(&l).ok()) {
        let _ = sys::write_safely(&history(), &b);
    }
}

fn read_history(b: &[u8]) -> Option<Vec<Clip>> {
    // One by one, so a single odd entry doesn't lose the rest.
    let list: Vec<serde_json::Value> = serde_json::from_slice(b).ok()?;
    Some(list.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

fn new_id(taken: impl Fn(u64) -> bool) -> u64 {
    let mut id = (sys::now() * 1000.0) as u64;
    while id == 0 || taken(id) {
        id += 1;
    }
    id
}

impl Clipboard {
    pub fn load() -> Clipboard {
        let mut c = Clipboard::default();
        let Some(list) = std::fs::read(history()).ok().and_then(|b| read_history(&b)) else { return c };
        c.items = list;
        c.items.sort_by(|a, b| b.at.total_cmp(&a.at));
        // Pictures nobody refers to any more, for example after a crash.
        for f in std::fs::read_dir(folder()).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            if (name.ends_with(".png") || name.ends_with(".part")) && !c.holds(&name) {
                let _ = std::fs::remove_file(f.path());
            }
        }
        c
    }

    /// How many things were copied in the last `secs`.
    pub fn recent(&self, secs: f64) -> usize {
        let from = sys::now() - secs;
        self.items.iter().filter(|c| c.at >= from).count()
    }

    pub fn get(&self, id: u64) -> Option<&Clip> {
        self.items.iter().find(|c| c.id == id)
    }
    pub fn get_mut(&mut self, id: u64) -> Option<&mut Clip> {
        self.items.iter_mut().find(|c| c.id == id)
    }

    /// Writes the list shortly, on another thread, so several changes are written once.
    pub fn save(&self) {
        let mut s = SAVER.lock().unwrap();
        s.next = Some(self.items.clone());
        if !std::mem::replace(&mut s.busy, true) {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(600));
                write_waiting();
            });
        }
    }

    /// Puts a new copy at the top. The same thing copied again only moves there.
    pub fn insert(&mut self, mut clip: Clip) -> u64 {
        if let Some(i) = self.items.iter().position(|c| c.same(&clip)) {
            let old = self.items.remove(i);
            clip = Clip { at: clip.at, app: clip.app.or(old.app.clone()), ..old };
        } else {
            clip.id = new_id(|id| self.get(id).is_some());
        }
        let id = clip.id;
        self.items.insert(0, clip);
        self.trim();
        id
    }

    /// Keeps the newest clips within the limits. Pinned ones don't count and always stay.
    fn trim(&mut self) {
        self.items.sort_by(|a, b| b.at.total_cmp(&a.at));
        let (mut n, mut pictures, mut text) = (0, 0, 0);
        self.remove_where(|c| {
            if c.pinned {
                return false;
            }
            n += 1;
            text += c.text.len();
            pictures += (c.kind == ClipKind::Image) as usize;
            n > MAX_ITEMS || (n > 1 && text > MAX_ALL_TEXT) || (c.kind == ClipKind::Image && pictures > MAX_PICTURES)
        });
    }

    /// Drops clips and their pictures. Returns true if there were any.
    pub fn remove_where(&mut self, mut gone: impl FnMut(&Clip) -> bool) -> bool {
        let (out, kept): (Vec<Clip>, Vec<Clip>) = std::mem::take(&mut self.items).into_iter().partition(|c| gone(c));
        self.items = kept;
        out.iter().for_each(|c| self.forget(c));
        !out.is_empty()
    }

    fn holds(&self, picture: &str) -> bool {
        let waiting = self.view.as_ref().and_then(|v| v.deleted.as_ref());
        self.items.iter().chain(waiting).any(|c| c.image.as_deref() == Some(picture))
    }
    /// Deletes a dropped clip's picture, unless another clip shows the same one.
    pub fn forget(&self, c: &Clip) {
        if let Some(n) = &c.image {
            if !self.holds(n) {
                let _ = std::fs::remove_file(folder().join(n));
            }
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // Closing Peekaboo right after a copy shouldn't lose it.
        write_waiting();
    }
}

// ---- news from our threads --------------------------------------------------------

/// Things our threads found. They wait here and `Ev::ClipSaved(0, None)` says to look.
pub enum News {
    /// A new copy, with the clipboard's change number.
    Copy(Box<Clip>, u32),
    /// Text to put in the search box.
    Typed(String),
    Files(u64, Vec<FileInfo>),
    /// Another app kept the clipboard to itself.
    Busy,
}
static INBOX: Mutex<Vec<News>> = Mutex::new(Vec::new());

pub fn tell(n: News) {
    INBOX.lock().unwrap().push(n);
    post(Ev::ClipSaved(0, None));
}

/// The program in front at the last change, while a thread is reading.
struct Reader {
    next: Option<u32>,
    busy: bool,
}
static READER: Mutex<Reader> = Mutex::new(Reader { next: None, busy: false });
/// Held while we read or write, so we can't mistake our own copy for a new one.
static USING: Mutex<()> = Mutex::new(());
/// The clipboard's change number after we last wrote to it.
static OURS: AtomicU32 = AtomicU32::new(0);

impl App {
    /// The clipboard changed.
    pub fn clipboard_changed(&mut self) {
        if !self.set.clipboard || self.privacy.on || is_ours() {
            return;
        }
        let front = sys::window_pid(unsafe { GetForegroundWindow() });
        let mut r = READER.lock().unwrap();
        r.next = Some(front);
        if !std::mem::replace(&mut r.busy, true) {
            std::thread::spawn(read_copies);
        }
    }

    /// News from our threads. With an id, it's the picture for the open preview.
    pub fn clip_saved(&mut self, id: u64, picture: Option<Pixels>) {
        let news = std::mem::take(&mut *INBOX.lock().unwrap());
        for n in news {
            match n {
                News::Copy(clip, seq) => {
                    if !self.set.clipboard || self.privacy.on {
                        self.clip.forget(&clip);
                        continue;
                    }
                    let picture = clip.picture();
                    let known = self.clip.items.len();
                    let id = self.clip.insert(*clip);
                    self.clip.live = (id, seq);
                    self.clip.save();
                    self.clip_refresh();
                    if let (Some(p), true) = (picture, self.set.image_words && self.clip.items.len() > known) {
                        std::thread::spawn(move || {
                            if let Some(words) = read_words(&p) {
                                post(Ev::ClipWords(id, words));
                            }
                        });
                    }
                }
                News::Typed(s) => self.clip_typed(&s),
                News::Files(id, list) => self.clip_files(id, list),
                News::Busy => self.notice("Couldn't copy", "Another app is using the clipboard. Try again.", "clipboard"),
            }
        }
        if id != 0 {
            self.clip_picture(id, picture);
        }
    }

    pub fn clip_words(&mut self, id: u64, words: String) {
        if let Some(c) = self.clip.get_mut(id) {
            c.words = Some(words);
            self.clip.save();
            self.clip_refresh();
        }
    }

    /// Forgets clips past the time limit. Pinned ones stay.
    pub fn prune_clips(&mut self) {
        let from = self.set.history_cutoff();
        if self.clip.remove_where(|c| !c.pinned && c.at < from) {
            self.clip.save();
            self.clip_refresh();
        }
    }

    pub fn clear_clips(&mut self, keep_pinned: bool) {
        self.clip.remove_where(|c| !(keep_pinned && c.pinned));
        self.clip.save();
        self.clip_refresh();
    }
}

// ---- reading the clipboard ----------------------------------------------------------

/// The clipboard, open. Closes when dropped.
struct Opened;
impl Opened {
    /// Waits its turn for about half a second. Only for worker threads.
    fn wait(owner: Option<HWND>) -> Option<Opened> {
        for i in 0..10 {
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Some(Opened);
            }
            std::thread::sleep(Duration::from_millis(10 + i * 10));
        }
        None
    }
}
impl Drop for Opened {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;

fn format(name: PCWSTR) -> u32 {
    unsafe { RegisterClipboardFormatW(name) }
}

fn is_ours() -> bool {
    let n = unsafe { GetClipboardSequenceNumber() };
    n != 0 && n == OURS.load(Ordering::Relaxed)
}

/// Looks at one format's bytes. The clipboard must be open.
fn data<R>(format: u32, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    unsafe {
        let h = HGLOBAL(GetClipboardData(format).ok()?.0);
        let n = GlobalSize(h);
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let r = f(std::slice::from_raw_parts(p, n));
        let _ = GlobalUnlock(h);
        Some(r)
    }
}

fn read_copies() {
    let _com = sys::Com::mta();
    loop {
        // Some apps copy in several steps. Give them a moment to finish.
        std::thread::sleep(Duration::from_millis(40));
        let front = {
            let mut r = READER.lock().unwrap();
            let Some(front) = r.next.take() else {
                r.busy = false;
                return;
            };
            front
        };
        if let Some((clip, seq)) = read_copy(front) {
            tell(News::Copy(Box::new(clip), seq));
        }
    }
}

/// Something copied, taken off the clipboard but not saved yet.
enum Raw {
    Text(String),
    Files(Vec<String>),
    Png(Vec<u8>, (u32, u32)),
    Pixels(Pixels),
}

fn read_copy(front: u32) -> Option<(Clip, u32)> {
    let (raw, app, seq) = {
        let _one = USING.lock().unwrap();
        let _open = Opened::wait(None)?;
        if is_ours() {
            return None;
        }
        let formats = formats();
        if marked_private(&formats) {
            return None;
        }
        let owner = unsafe { GetClipboardOwner() }.ok().and_then(|h| sys::process_path(sys::window_pid(h)));
        let front = sys::process_path(front);
        if [&owner, &front].into_iter().flatten().any(|p| keeps_passwords(p)) {
            return None;
        }
        // Some programs copy through a helper that says nothing about where it came from.
        let app = owner.filter(|p| !["conhost.exe", "svchost.exe", "dllhost.exe"].contains(&&*sys::file_name(p).to_lowercase())).or(front);
        (take(&formats)?, app, unsafe { GetClipboardSequenceNumber() })
    };
    let mut clip = Clip {
        id: 0,
        kind: ClipKind::Text,
        text: String::new(),
        files: Vec::new(),
        image: None,
        size: (0, 0),
        app,
        at: sys::now(),
        pinned: false,
        words: None,
    };
    match raw {
        Raw::Text(s) => (clip.kind, clip.text) = classify(&s)?,
        Raw::Files(f) => {
            clip.kind = ClipKind::File;
            clip.text = f.iter().map(|p| sys::file_name(p)).collect::<Vec<_>>().join(", ");
            clip.files = f;
        }
        Raw::Png(b, size) => {
            clip.size = size;
            clip.image = Some(keep(hash(&b), |p| std::fs::write(p, &b).is_ok())?);
        }
        Raw::Pixels(px) => {
            clip.size = (px.w, px.h);
            clip.image = Some(keep(hash(&px.px) ^ px.w as u64, |p| px.save_png(p).is_ok())?);
        }
    }
    if clip.image.is_some() {
        clip.kind = ClipKind::Image;
        clip.text = format!("{} × {}", clip.size.0, clip.size.1);
    }
    Some((clip, seq))
}

/// Every format on the clipboard, in the order the app put them there. Ones that Windows
/// makes from others come last.
fn formats() -> Vec<u32> {
    let (mut list, mut f) = (Vec::new(), 0);
    loop {
        f = unsafe { EnumClipboardFormats(f) };
        if f == 0 || list.len() > 200 {
            return list;
        }
        list.push(f);
    }
}

/// Password managers and private windows mark what they copy.
fn marked_private(formats: &[u32]) -> bool {
    let has = |n| formats.contains(&format(n));
    let history = w!("CanIncludeInClipboardHistory");
    has(w!("ExcludeClipboardContentFromMonitorProcessing"))
        || has(w!("Clipboard Viewer Ignore"))
        || (has(history) && data(format(history), |b| b.iter().take(4).all(|&v| v == 0)).unwrap_or(true))
}

fn keeps_passwords(exe: &str) -> bool {
    const KNOWN: [&str; 10] = [
        "1password", "bitwarden", "keepass", "lastpass", "dashlane", "nordpass", "protonpass", "enpass", "roboform", "robotaskbar",
    ];
    let name: String = sys::file_name(exe).to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    KNOWN.iter().any(|k| name.starts_with(k))
}

fn take(formats: &[u32]) -> Option<Raw> {
    let has = |f: u32| formats.contains(&f);
    if has(CF_HDROP) {
        let files = data(CF_HDROP, read_drop).unwrap_or_default();
        if files.len() > MAX_FILES {
            return None;
        }
        if !files.is_empty() {
            return Some(Raw::Files(files));
        }
    }
    if has(CF_UNICODETEXT) {
        let text = data(CF_UNICODETEXT, |b| {
            // Safe: clipboard memory is aligned, and this only looks at whole characters.
            let (_, units, _) = unsafe { b.align_to::<u16>() };
            read_text(units)
        });
        if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
            return Some(Raw::Text(t));
        }
    }
    let png = format(w!("PNG"));
    if has(png) {
        let got = data(png, |b| png_size(b).map(|s| (s, fits(s).then(|| b.to_vec()))));
        if let Some((size, b)) = got.flatten() {
            return b.map(|b| Raw::Png(b, size));
        }
    }
    // The newer kind can be see-through, but one Windows made from the older kind is less reliable.
    let v5_first = formats.iter().find(|f| [CF_DIB, CF_DIBV5].contains(f)) == Some(&CF_DIBV5);
    let order = if v5_first { [CF_DIBV5, CF_DIB] } else { [CF_DIB, CF_DIBV5] };
    order.into_iter().filter(|f| has(*f)).find_map(|f| data(f, read_dib).flatten()).map(Raw::Pixels)
}

/// Text up to the first zero, cut (and saying so) if it's very long.
fn read_text(units: &[u16]) -> String {
    let part = &units[..units.len().min(MAX_TEXT + 1)];
    let end = part.iter().position(|&c| c == 0).unwrap_or(part.len());
    let mut s = String::from_utf16_lossy(&part[..end]);
    if s.len() > MAX_TEXT {
        let mut at = MAX_TEXT;
        while !s.is_char_boundary(at) {
            at -= 1;
        }
        s.truncate(at);
        s.push_str(CUT_MARK);
    }
    s
}

/// The files in a CF_HDROP block: an offset to a list of names, each ending in a zero.
fn read_drop(b: &[u8]) -> Vec<String> {
    let Some(list) = u32_at(b, 0).and_then(|at| b.get(at as usize..)) else { return Vec::new() };
    let units: Vec<u16> = if u32_at(b, 16) != Some(0) {
        list.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
    } else {
        // An old program, with names in the PC's own code page.
        let end = list.windows(2).position(|w| w == [0, 0]).unwrap_or(list.len());
        from_code_page(&list[..end], 0).encode_utf16().chain([0, 0]).collect()
    };
    units.split(|&c| c == 0).take_while(|n| !n.is_empty()).take(MAX_FILES + 1).map(String::from_utf16_lossy).collect()
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn fits((w, h): (u32, u32)) -> bool {
    w > 0 && h > 0 && w as u64 * h as u64 <= MAX_PIXELS
}

fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") || b.get(12..16)? != b"IHDR" {
        return None;
    }
    let n = |at: usize| Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?));
    Some((n(16)?, n(20)?))
}

/// A clipboard bitmap: a header, then rows of pixels from the bottom up.
fn read_dib(b: &[u8]) -> Option<Pixels> {
    let head = u32_at(b, 0)? as usize;
    let (w, h) = (u32_at(b, 4)? as i32, u32_at(b, 8)? as i32);
    if head < 40 || w <= 0 || h == 0 || h == i32::MIN || !fits((w as u32, h.unsigned_abs())) {
        return None;
    }
    let (bits, kind, used) = (u32_at(b, 12)? >> 16, u32_at(b, 16)?, u32_at(b, 32)?.min(256) as usize);
    let palette = if bits <= 8 && used == 0 { 1 << bits } else { used } * 4;
    let masks = match (head, kind) {
        (40, 3) => 12,
        (40, 6) => 16,
        _ => 0,
    };
    let start = head + masks + palette;
    let mask = if kind == 0 {
        [0xff0000, 0xff00, 0xff, 0]
    } else {
        let alpha = if head >= 56 || kind == 6 { u32_at(b, 52)? } else { 0 };
        [u32_at(b, 40)?, u32_at(b, 44)?, u32_at(b, 48)?, alpha]
    };
    let plain = (bits == 24 && kind == 0) || (bits == 32 && [0, 3, 6].contains(&kind));
    if !plain || mask[..3].iter().any(|m| *m == 0) {
        // Palettes, 16-bit colour and packed kinds: Windows can read those as a .bmp file.
        let mut file = b"BM".to_vec();
        file.extend_from_slice(&(b.len() as u32 + 14).to_le_bytes());
        file.extend_from_slice(&[0; 4]);
        file.extend_from_slice(&(start as u32 + 14).to_le_bytes());
        file.extend_from_slice(b);
        return Pixels::decode(&file, 0);
    }
    let (w, rows, step) = (w as usize, h.unsigned_abs() as usize, bits as usize / 8);
    let line = (w * bits as usize).div_ceil(32) * 4;
    let body = b.get(start..start + line * rows)?;
    let mut px = Vec::with_capacity(w * rows * 4);
    let part = |v: u32, m: u32| {
        let m0 = m >> m.trailing_zeros();
        (((v & m) >> m.trailing_zeros()) as u64 * 255 / m0 as u64) as u8
    };
    let usual = mask[..3] == [0xff0000, 0xff00, 0xff];
    let mut clear = true;
    for y in 0..rows {
        let y = if h > 0 { rows - 1 - y } else { y };
        for p in body[y * line..].chunks_exact(step).take(w) {
            if usual && mask[3] == 0 {
                px.extend_from_slice(&[p[0], p[1], p[2], 255]);
                continue;
            }
            let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            let a = if mask[3] == 0 { 255 } else { part(v, mask[3]) };
            clear &= a == 0;
            px.extend_from_slice(&[part(v, mask[2]), part(v, mask[1]), part(v, mask[0]), a]);
        }
    }
    let mut p = Pixels { w: w as u32, h: rows as u32, px };
    if mask[3] != 0 {
        if clear {
            // It says it can be see-through but never filled that in.
            p.px.chunks_exact_mut(4).for_each(|c| c[3] = 255);
        } else {
            p.premultiply();
        }
    }
    Some(p)
}

fn hash(b: &[u8]) -> u64 {
    let mut h = b.len() as u64 ^ 0xcbf29ce484222325;
    let mut parts = b.chunks_exact(8);
    for c in &mut parts {
        h = (h.rotate_left(23) ^ u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]])).wrapping_mul(0x9e3779b97f4a7c15);
    }
    for &c in parts.remainder() {
        h = (h ^ c as u64).wrapping_mul(0x100000001b3);
    }
    h ^ h >> 29
}

/// Saves a picture under a name made from its contents, whole or not at all.
fn keep(hash: u64, save: impl FnOnce(&Path) -> bool) -> Option<String> {
    let name = format!("{hash:016x}.png");
    let path = folder().join(&name);
    if !path.exists() {
        let part = path.with_extension("part");
        if !save(&part) || std::fs::rename(&part, &path).is_err() {
            let _ = std::fs::remove_file(&part);
            return None;
        }
    }
    Some(name)
}

/// Reads the words in a picture, with the text reader that comes with Windows.
pub fn read_words(path: &Path) -> Option<String> {
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap();
    let _com = sys::Com::mta();
    let mut p = Pixels::open(path.to_str()?, OcrEngine::MaxImageDimension().ok()?.min(4000))?;
    // Dark letters on nothing would vanish, so see-through pictures go on white.
    for c in p.px.chunks_exact_mut(4) {
        let rest = 255 - c[3];
        c.iter_mut().for_each(|v| *v = v.saturating_add(rest));
    }
    let read = || -> Result<String> {
        let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
        let data = DataWriter::new()?;
        data.WriteBytes(&p.px)?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(&data.DetachBuffer()?, BitmapPixelFormat::Bgra8, p.w as i32, p.h as i32)?;
        let mut out = String::new();
        for l in engine.RecognizeAsync(&bmp)?.get()?.Lines()? {
            out.push_str(&l.Text()?.to_string_lossy());
            out.push('\n');
            if out.len() > 5000 {
                break;
            }
        }
        Ok(out.trim_end().to_string())
    };
    read().ok().filter(|s| !s.is_empty())
}

// ---- writing to the clipboard ----------------------------------------------------------

pub enum Put {
    Text(String),
    Files(Vec<String>),
    Picture(PathBuf),
}

/// Everything to put on the clipboard for one clip, as (format, bytes).
fn blocks(what: &Put) -> Vec<(u32, Vec<u8>)> {
    match what {
        Put::Text(s) => vec![(CF_UNICODETEXT, bytes(&sys::wide(s)))],
        Put::Files(f) => {
            // DROPFILES: where the names start, a point, a flag we don't use, and "names are wide".
            let mut b = Vec::new();
            for v in [20u32, 0, 0, 0, 1] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            f.iter().for_each(|p| b.extend_from_slice(&bytes(&sys::wide(p))));
            b.extend_from_slice(&[0, 0]);
            // Always a copy, even if the files were once cut.
            vec![(CF_HDROP, b), (format(w!("Preferred DropEffect")), 1u32.to_le_bytes().to_vec())]
        }
        Put::Picture(path) => {
            let mut out = Vec::new();
            if let Ok(b) = std::fs::read(path) {
                out.push((format(w!("PNG")), b));
            }
            if let Some(p) = path.to_str().and_then(|p| Pixels::open(p, 0)) {
                out.push((CF_DIB, p.to_dib()));
            }
            out
        }
    }
}

fn bytes(units: &[u16]) -> Vec<u8> {
    units.iter().flat_map(|u| u.to_le_bytes()).collect()
}

/// Puts something on the clipboard. For worker threads: another app may be using it.
pub fn put(what: &Put) -> bool {
    let _com = sys::Com::mta();
    let blocks = blocks(what);
    if blocks.is_empty() {
        return false;
    }
    let _one = USING.lock().unwrap();
    let mut ok = false;
    {
        let Some(_open) = Opened::wait(Some(host())) else { return false };
        unsafe {
            if EmptyClipboard().is_err() {
                return false;
            }
            for (f, b) in blocks {
                let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, b.len()) else { continue };
                let p = GlobalLock(h) as *mut u8;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(b.as_ptr(), p, b.len());
                    let _ = GlobalUnlock(h);
                    if SetClipboardData(f, Some(HANDLE(h.0))).is_ok() {
                        ok = true; // it belongs to Windows now
                        continue;
                    }
                }
                let _ = GlobalFree(Some(h));
            }
        }
    }
    OURS.store(unsafe { GetClipboardSequenceNumber() }, Ordering::Relaxed);
    ok
}

/// The picture on the clipboard, at full size. For worker threads.
pub fn picture_now() -> Option<Pixels> {
    let raw = {
        let _one = USING.lock().unwrap();
        let _open = Opened::wait(None)?;
        take(&formats())?
    };
    match raw {
        Raw::Png(b, _) => Pixels::decode(&b, 0),
        Raw::Pixels(p) => Some(p),
        _ => None,
    }
}

/// The clipboard's text, for the search box.
pub fn text_now() -> Option<String> {
    let _open = Opened::wait(None)?;
    data(CF_UNICODETEXT, |b| read_text(unsafe { b.align_to::<u16>() }.1))
}

// ---- what a copy is ----------------------------------------------------------------------

/// Links and colours lose the spaces round them. Other text stays exactly as it was copied.
pub fn classify(raw: &str) -> Option<(ClipKind, String)> {
    let t = raw.trim();
    if t.is_empty() {
        None
    } else if colour(t).is_some() {
        Some((ClipKind::Colour, t.into()))
    } else if is_link(t) {
        Some((ClipKind::Link, t.into()))
    } else {
        Some((ClipKind::Text, raw.into()))
    }
}

/// "#F80", "#FF8800", "rgb(255, 136, 0)" or "rgba(255 136 0 / 50%)".
pub fn colour(t: &str) -> Option<(u8, u8, u8)> {
    if t.len() > 40 || !t.is_ascii() {
        return None;
    }
    if let Some(hex) = t.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(hex, 16).ok()?;
        return match hex.len() {
            3 => Some(((v >> 8 & 15) as u8 * 17, (v >> 4 & 15) as u8 * 17, (v & 15) as u8 * 17)),
            6 => Some(((v >> 16) as u8, (v >> 8) as u8, v as u8)),
            _ => None,
        };
    }
    let low = t.to_ascii_lowercase();
    let inner = low.strip_prefix("rgba(").or(low.strip_prefix("rgb("))?.strip_suffix(')')?;
    let parts: Vec<&str> = inner.split([',', ' ', '/']).filter(|p| !p.is_empty()).collect();
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    Some((parts[0].parse().ok()?, parts[1].parse().ok()?, parts[2].parse().ok()?))
}

/// Capitals and accents don't matter when searching.
pub fn plain(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    // Splits "é" into "e" and its accent, then drops the accent.
    let wide: Vec<u16> = s.encode_utf16().collect();
    let n = unsafe { FoldStringW(MAP_COMPOSITE, &wide, None) };
    let mut out = vec![0u16; n.max(0) as usize];
    let n = unsafe { FoldStringW(MAP_COMPOSITE, &wide, Some(&mut out)) };
    let split = if n > 0 { String::from_utf16_lossy(&out[..n as usize]) } else { s.to_string() };
    split.replace('ß', "ss").chars().filter(|c| !('\u{300}'..='\u{36f}').contains(c)).flat_map(char::to_lowercase).collect()
}

// ---- links -------------------------------------------------------------------------------------

/// The parts of a web link. We read links ourselves, so what we check is what we visit.
pub struct Url {
    pub https: bool,
    pub user: bool,
    /// Lower case, and without the brackets of an IPv6 address.
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

pub fn parse_url(text: &str) -> Option<Url> {
    let t = text.trim();
    let starts = |p: &str| t.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p));
    let (https, rest) = if starts("https://") {
        (true, &t[8..])
    } else if starts("http://") {
        (false, &t[7..])
    } else if starts("www.") {
        (true, t)
    } else {
        return None;
    };
    if t.len() > 4096 || t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (address, tail) = rest.split_at(rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len()));
    let (user, place) = address.rsplit_once('@').map_or((false, address), |(_, h)| (true, h));
    let (host, port) = if let Some(v6) = place.strip_prefix('[') {
        let (h, after) = v6.split_once(']')?;
        h.parse::<Ipv6Addr>().ok()?;
        (h.to_string(), after.strip_prefix(':'))
    } else {
        let (h, p) = place.split_once(':').map_or((place, None), |(h, p)| (h, Some(p)));
        if h.is_empty() || !h.chars().all(|c| c.is_alphanumeric() || "-._".contains(c)) {
            return None;
        }
        (h.to_lowercase(), p)
    };
    let port = match port {
        Some(p) if !p.is_empty() => Some(p.parse().ok()?),
        _ => None,
    };
    let (tail, fragment) = tail.split_once('#').unwrap_or((tail, ""));
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    Some(Url { https, user, host, port, path: path.into(), query: query.into(), fragment: fragment.into() })
}

/// One web link and nothing else.
fn is_link(t: &str) -> bool {
    let www = t.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("www."));
    parse_url(t).is_some_and(|u| !www || (u.host.split('.').filter(|p| !p.is_empty()).count() > 2 && !u.user))
}

/// The link with "https://" in front, if it was copied without.
pub fn full_link(text: &str) -> String {
    let t = text.trim();
    if t.contains("://") {
        t.into()
    } else {
        format!("https://{t}")
    }
}

/// The site's name, without "www.".
pub fn site(text: &str) -> String {
    parse_url(text).map_or_else(|| "Link".into(), |u| u.host.strip_prefix("www.").unwrap_or(&u.host).into())
}

fn is_local(host: &str) -> bool {
    !host.contains('.')
        || host.contains(':')
        || host.chars().all(|c| c.is_ascii_digit() || c == '.')
        || [".local", ".internal", ".lan", ".home", ".test", ".localhost", ".corp", ".intranet"].iter().any(|e| host.ends_with(e))
}

fn youtube(u: &Url) -> Option<String> {
    let site = ["www.", "m.", "music."].iter().find_map(|p| u.host.strip_prefix(p)).unwrap_or(&u.host);
    let path: Vec<&str> = u.path.split('/').filter(|p| !p.is_empty()).collect();
    let id = match (site, path.as_slice()) {
        ("youtu.be", [id, ..]) => id,
        ("youtube.com", ["watch", ..]) => u.query.split('&').find_map(|p| p.strip_prefix("v="))?,
        ("youtube.com", ["shorts" | "embed" | "live", id, ..]) => id,
        _ => return None,
    };
    (id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then(|| id.to_string())
}

/// Links that may sign you in, use something up or carry a secret. Visiting one could spend
/// it, so these wait for a click.
pub fn looks_private(text: &str) -> bool {
    const RISKY: &[&str] = &[
        "token", "auth", "oauth", "oauth2", "apikey", "sig", "signature", "secret", "password", "passwd", "reset", "verify",
        "verification", "confirm", "confirmation", "activate", "invite", "invitation", "magic", "login", "signin", "logout",
        "signout", "pwd", "pass", "meet", "zoom", "sso", "session", "otp", "unsubscribe", "optout", "accept", "approve", "decline",
        "rsvp", "delete", "remove", "cancel", "pay", "payment", "checkout", "credential", "credentials", "callback", "logon",
        "signup", "register", "magiclink", "onetime", "webhook", "webhooks",
    ];
    // Ordinary words too, so these only count as a whole step of the address or a named value.
    const NAMES: [&str; 9] = ["code", "access", "share", "join", "key", "k", "id_token", "ticket", "hash"];
    let Some(u) = parse_url(text) else { return true };
    if is_local(&u.host) || u.user || u.port.is_some() {
        return true;
    }
    if youtube(&u).is_some() {
        return false;
    }
    let all = format!("{}/{}?{}#{}", u.host, u.path, u.query, u.fragment).to_lowercase();
    if all.split(|c: char| !c.is_alphanumeric()).any(|w| RISKY.contains(&w)) {
        return true;
    }
    let steps = u.path.split(['/', '\\']);
    let pairs = || u.query.split('&').map(|p| p.split_once('=').unwrap_or((p, "")));
    if steps.clone().chain(pairs().map(|p| p.0)).any(|n| NAMES.contains(&&*n.to_lowercase())) {
        return true;
    }
    // A long run of letters and digits is usually a one-of-a-kind code.
    let code = |w: &str| w.chars().count() >= 20 && w.chars().any(|c| c.is_ascii_digit());
    let mut values = steps.chain(pairs().map(|p| p.1)).chain([u.fragment.as_str()]);
    values.any(|v| v.split(|c: char| !c.is_alphanumeric()).any(code))
}

/// False for this PC, the local network and every other address that isn't on the open internet.
fn is_public(ip: IpAddr) -> bool {
    let v4 = |a: Ipv4Addr| {
        let o = a.octets();
        !(a.is_private()
            || a.is_loopback()
            || a.is_link_local()
            || a.is_broadcast()
            || a.is_documentation()
            || a.is_multicast()
            || o[0] == 0
            || o[0] >= 240
            || (o[0] == 100 && (64..128).contains(&o[1]))
            || (o[0] == 192 && o[1] == 0 && o[2] == 0)
            || (o[0] == 198 && (18..20).contains(&o[1])))
    };
    match ip {
        IpAddr::V4(a) => v4(a),
        IpAddr::V6(a) => {
            let s = a.segments();
            let tail = Ipv4Addr::from(((s[6] as u32) << 16) | s[7] as u32);
            match s {
                // An IPv4 address in disguise, or one reached through a translator.
                [0, 0, 0, 0, 0, 0xffff, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..] => v4(tail),
                [0x2002, hi, lo, ..] => v4(Ipv4Addr::from(((hi as u32) << 16) | lo as u32)),
                [0x2001, 0 | 0xdb8, ..] => false,
                // Only 2000::/3 is given out for the internet.
                [first, ..] => first & 0xe000 == 0x2000,
            }
        }
    }
}

// ---- looking at a link ----------------------------------------------------------------------------

const MAX_PAGE: usize = 512 * 1024;
const MAX_PICTURE: usize = 3 << 20;
const PATIENCE: Duration = Duration::from_secs(8);

struct Got {
    url: String,
    kind: String,
    body: Vec<u8>,
}

/// Visits a link and says what's there. No cookies, no sign-in, a small part of the page only.
/// `local_ok` lets the tests use a server on this PC.
pub fn look(text: &str, local_ok: bool) -> Option<Page> {
    let _com = sys::Com::mta();
    let link = full_link(text);
    if let Some(id) = youtube(&parse_url(&link)?) {
        // YouTube's own card for a video is much smaller than its page.
        let got = fetch(&format!("https://www.youtube.com/oembed?format=json&url=https://www.youtube.com/watch?v={id}"), local_ok)?;
        let j: serde_json::Value = serde_json::from_slice(&got.body).ok()?;
        let s = |k: &str| j[k].as_str().unwrap_or_default().to_string();
        return Some(Page { title: s("title"), text: s("author_name"), image: picture(&s("thumbnail_url"), local_ok) });
    }
    let got = fetch(&link, local_ok)?;
    if got.kind.starts_with("image/") {
        let image = decode(&got.body)?;
        return Some(Page { title: String::new(), text: String::new(), image: Some(image) });
    }
    let page = read_page(&to_text(&got.body, &got.kind));
    let image = page.image.and_then(|i| join(&got.url, &i)).and_then(|i| picture(&i, local_ok));
    (!page.title.is_empty() || image.is_some()).then_some(Page { title: page.title, text: page.text, image })
}

fn picture(url: &str, local_ok: bool) -> Option<Pixels> {
    let got = fetch(url, local_ok)?;
    decode(&got.body)
}
fn decode(b: &[u8]) -> Option<Pixels> {
    // A tiny file can claim to be an enormous picture.
    if png_size(b).is_some_and(|s| !fits(s)) {
        return None;
    }
    Pixels::decode(b, 640)
}

fn join(base: &str, link: &str) -> Option<String> {
    let mut b = [0u16; 4200];
    let mut n = b.len() as u32;
    unsafe { UrlCombineW(&HSTRING::from(base), &HSTRING::from(link), Some(PWSTR(b.as_mut_ptr())), &mut n, 0) }.ok()?;
    let url = sys::from_wide(&b);
    // Only web addresses, never "file:" or anything else a page might point at.
    url.contains("://").then(|| parse_url(&url).map(|_| url.clone())).flatten()
}

enum Reply {
    Body(String, Vec<u8>),
    Moved(String),
}

fn fetch(url: &str, local_ok: bool) -> Option<Got> {
    let until = Instant::now() + PATIENCE;
    let mut url = url.to_string();
    for _ in 0..6 {
        match get(&url, until, local_ok)? {
            Reply::Body(kind, body) => return Some(Got { url, kind, body }),
            Reply::Moved(to) => url = join(&url, &to)?,
        }
    }
    None
}

struct Net(*mut core::ffi::c_void);
impl Net {
    fn new(h: *mut core::ffi::c_void) -> Option<Net> {
        (!h.is_null()).then_some(Net(h))
    }
    fn set(&self, option: u32, value: &[u8]) -> bool {
        unsafe { WinHttpSetOption(Some(self.0), option, Some(value)) }.is_ok()
    }
    fn header(&self, which: u32) -> String {
        let mut b = [0u16; 4200];
        let mut n = size_of_val(&b) as u32;
        let ok = unsafe { WinHttpQueryHeaders(self.0, which, PCWSTR::null(), Some(b.as_mut_ptr() as *mut _), &mut n, std::ptr::null_mut()) };
        if ok.is_ok() { sys::from_wide(&b) } else { String::new() }
    }
    /// The address that was really connected to.
    fn remote(&self) -> Option<IpAddr> {
        // WINHTTP_CONNECTION_INFO: a size, our address and theirs, 128 bytes each.
        let mut b = [0u64; 33];
        let mut n = size_of_val(&b) as u32;
        b[0] = n as u64;
        unsafe { WinHttpQueryOption(self.0, WINHTTP_OPTION_CONNECTION_INFO, Some(b.as_mut_ptr() as *mut _), &mut n) }.ok()?;
        let raw: Vec<u8> = b.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let a = &raw[136..];
        match u16::from_ne_bytes([a[0], a[1]]) {
            2 => Some(IpAddr::V4(Ipv4Addr::new(a[4], a[5], a[6], a[7]))),
            23 => Some(IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&a[8..24]).ok()?))),
            _ => None,
        }
    }
}
impl Drop for Net {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn get(url: &str, until: Instant, local_ok: bool) -> Option<Reply> {
    let u = parse_url(url)?;
    let host = ascii_host(&u.host)?;
    let port = u.port.unwrap_or(if u.https { 443 } else { 80 });
    let ips: Vec<IpAddr> = (host.as_str(), port).to_socket_addrs().ok()?.map(|a| a.ip()).collect();
    if !local_ok && !ips.iter().all(|ip| is_public(*ip)) {
        return None;
    }
    ips.into_iter().take(3).find_map(|ip| get_from(&u, &host, port, ip, until, local_ok))
}

/// One request to one address. Redirects come back to us, so the next address is checked too.
fn get_from(u: &Url, host: &str, port: u16, ip: IpAddr, until: Instant, local_ok: bool) -> Option<Reply> {
    let left = until.checked_duration_since(Instant::now())?.as_millis().max(1) as i32;
    unsafe {
        let agent = w!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Peekaboo/1.0 (link preview)");
        let session = Net::new(WinHttpOpen(agent, WINHTTP_ACCESS_TYPE_NO_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(session.0, left, left.min(4000), left, left).ok()?;
        session.set(WINHTTP_OPTION_DECOMPRESSION, &3u32.to_ne_bytes());
        let site = Net::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
        let flags = if u.https { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let verb = w!("GET");
        let r = Net::new(WinHttpOpenRequest(site.0, verb, &HSTRING::from(request_path(u)), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags))?;
        let off = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_KEEP_ALIVE;
        if !r.set(WINHTTP_OPTION_DISABLE_FEATURE, &off.to_ne_bytes()) {
            return None;
        }
        // Go to the address we checked, whatever the name points to a moment later.
        let pinned = r.set(WINHTTP_OPTION_RESOLUTION_HOSTNAME, &bytes(&sys::wide(&ip.to_string())));
        let accept: Vec<u16> = "Accept: text/html,application/xhtml+xml,image/*;q=0.8,*/*;q=0.5".encode_utf16().collect();
        WinHttpSendRequest(r.0, Some(&accept), None, 0, 0, 0).ok()?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).ok()?;
        // Older Windows can't do that, so at least check where we ended up.
        if !local_ok && !pinned && !r.remote().is_some_and(is_public) {
            return None;
        }
        match r.header(WINHTTP_QUERY_STATUS_CODE).parse::<u32>().ok()? {
            301 | 302 | 303 | 307 | 308 => return Some(Reply::Moved(r.header(WINHTTP_QUERY_LOCATION))),
            200 => {}
            _ => return None,
        }
        let kind = r.header(WINHTTP_QUERY_CONTENT_TYPE).to_lowercase();
        let is_picture = kind.starts_with("image/");
        if !is_picture && !["", "text/html", "application/xhtml", "application/json"].iter().any(|k| if k.is_empty() { kind.is_empty() } else { kind.starts_with(k) }) {
            return None;
        }
        let limit = if is_picture { MAX_PICTURE } else { MAX_PAGE };
        let mut body = Vec::new();
        let mut part = vec![0u8; 16 * 1024];
        loop {
            let mut n = 0;
            WinHttpReadData(r.0, part.as_mut_ptr() as *mut _, part.len() as u32, &mut n).ok()?;
            body.extend_from_slice(&part[..n as usize]);
            if n == 0 {
                break;
            }
            if body.len() >= limit || Instant::now() > until {
                if is_picture {
                    return None; // half a picture is no use; the start of a page is all we need
                }
                body.truncate(limit);
                break;
            }
        }
        Some(Reply::Body(kind, body))
    }
}

/// "bücher.de" as the address book of the internet knows it.
fn ascii_host(host: &str) -> Option<String> {
    if host.is_ascii() {
        return Some(host.into());
    }
    let wide: Vec<u16> = host.encode_utf16().collect();
    let mut b = [0u16; 256];
    let n = unsafe { IdnToAscii(0, &wide, Some(&mut b)) };
    (n > 0).then(|| String::from_utf16_lossy(&b[..n as usize]))
}

fn request_path(u: &Url) -> String {
    let mut s = String::from(if u.path.starts_with('/') { "" } else { "/" });
    let q = if u.query.is_empty() { String::new() } else { format!("?{}", u.query) };
    for b in u.path.replace('\\', "/").bytes().chain(q.bytes()) {
        if b.is_ascii_graphic() && !b"\"<>`{}".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

// ---- reading a page -----------------------------------------------------------------------------------

/// Page bytes as text, using the character set the page says it uses.
fn to_text(b: &[u8], content_type: &str) -> String {
    if let Ok(s) = std::str::from_utf8(b) {
        return s.into();
    }
    let head = String::from_utf8_lossy(&b[..b.len().min(2048)]).to_lowercase();
    let named = |s: &str| {
        let (_, after) = s.split_once("charset=")?;
        let name: String = after.trim_start_matches(['"', '\'', ' ']).chars().take_while(|c| c.is_alphanumeric() || "-_".contains(*c)).collect();
        Some(name)
    };
    let name = named(&content_type.to_lowercase()).or_else(|| named(&head)).unwrap_or_else(|| "utf-8".into());
    let digits = |p: &str| name.strip_prefix(p).and_then(|n| n.parse::<u32>().ok());
    let page = match name.as_str() {
        "iso-8859-1" | "latin1" => 1252,
        "shift_jis" | "shift-jis" | "sjis" | "windows-31j" => 932,
        "gb2312" | "gbk" => 936,
        "gb18030" => 54936,
        "euc-kr" | "ks_c_5601-1987" => 949,
        "big5" => 950,
        "euc-jp" => 20932,
        "koi8-r" => 20866,
        _ => digits("windows-").or(digits("iso-8859-").map(|n| 28590 + n)).unwrap_or(65001),
    };
    // The page may be cut in the middle of a character, so UTF-8 can end up here as well.
    if page == 65001 { String::from_utf8_lossy(b).into_owned() } else { from_code_page(b, page) }
}

fn from_code_page(b: &[u8], page: u32) -> String {
    if b.is_empty() {
        return String::new();
    }
    let mut wide = vec![0u16; b.len() * 2];
    let n = unsafe { MultiByteToWideChar(page, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b, Some(&mut wide)) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

#[derive(Default, Debug, PartialEq)]
struct Meta {
    title: String,
    text: String,
    image: Option<String>,
}

/// What a page says about itself: its title, description and picture.
fn read_page(html: &str) -> Meta {
    let b = html.as_bytes();
    let starts = |at: usize, s: &str| b.get(at..at + s.len()).is_some_and(|p| p.eq_ignore_ascii_case(s.as_bytes()));
    let find = |from: usize, s: &str| (from..b.len()).find(|&i| b[i] == s.as_bytes()[0] && starts(i, s));
    let mut found: HashMap<String, String> = HashMap::new();
    let mut title = String::new();
    let mut i = 0;
    while let Some(at) = b[i..].iter().position(|&c| c == b'<').map(|n| n + i) {
        i = at + 1;
        // Scripts and comments can hold text that looks like tags.
        let skip = [("<!--", "-->"), ("<script", "</script"), ("<style", "</style"), ("<svg", "</svg")];
        if let Some((_, end)) = skip.iter().find(|s| starts(at, s.0)) {
            match find(i, end) {
                Some(e) => i = e + end.len(),
                None => break,
            }
        } else if starts(at, "<title") && title.is_empty() {
            let Some(open) = find(i, ">") else { break };
            let end = find(open, "</title").unwrap_or(b.len());
            title = tidy(html.get(open + 1..end).unwrap_or_default(), 200);
            i = end;
        } else if starts(at, "<meta") && b.get(at + 5).is_some_and(|c| c.is_ascii_whitespace() || *c == b'/') {
            let (attrs, end) = attributes(html, at + 5);
            i = end;
            let get = |n: &str| attrs.iter().find(|a| a.0 == n).map(|a| a.1.as_str());
            if let (Some(name), Some(value)) = (get("property").or(get("name")), get("content")) {
                if !value.trim().is_empty() {
                    found.entry(name.trim().to_ascii_lowercase()).or_insert_with(|| value.into());
                }
            }
        }
    }
    let first = |names: &[&str]| names.iter().find_map(|n| found.get(*n)).cloned();
    Meta {
        title: first(&["og:title", "twitter:title"]).map(|t| tidy(&t, 200)).filter(|t| !t.is_empty()).unwrap_or(title),
        text: first(&["og:description", "twitter:description", "description"]).map(|t| tidy(&t, 400)).unwrap_or_default(),
        image: first(&["og:image:secure_url", "og:image", "og:image:url", "twitter:image", "twitter:image:src"])
            .map(|i| unescape(i.trim())),
    }
}

/// The `name="value"` pairs of a tag, and where the tag ends.
fn attributes(html: &str, from: usize) -> (Vec<(String, String)>, usize) {
    let b = html.as_bytes();
    let mut out = Vec::new();
    let mut i = from;
    let until = |mut i: usize, stop: &dyn Fn(u8) -> bool| {
        while i < b.len() && !stop(b[i]) {
            i += 1;
        }
        i
    };
    loop {
        i = until(i, &|c| !c.is_ascii_whitespace() && c != b'/');
        if i >= b.len() || b[i] == b'>' {
            return (out, (i + 1).min(b.len()));
        }
        let end = until(i, &|c| c.is_ascii_whitespace() || matches!(c, b'=' | b'>' | b'/')).max(i + 1);
        let name = html.get(i..end).unwrap_or_default().to_ascii_lowercase();
        i = until(end, &|c| !c.is_ascii_whitespace());
        let mut value = String::new();
        if b.get(i) == Some(&b'=') {
            i = until(i + 1, &|c| !c.is_ascii_whitespace());
            let (start, end) = match b.get(i) {
                Some(&q @ (b'"' | b'\'')) => (i + 1, until(i + 1, &|c| c == q)),
                _ => (i, until(i, &|c| c.is_ascii_whitespace() || c == b'>')),
            };
            value = html.get(start..end).unwrap_or_default().into();
            i = if start > i { (end + 1).min(b.len()) } else { end };
        }
        out.push((name, value));
    }
}

/// Plain words on one line.
fn tidy(s: &str, max: usize) -> String {
    let s = unescape(s);
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).collect();
    if one.chars().count() <= max {
        return one;
    }
    one.chars().take(max).chain(['…']).collect()
}

/// Turns "&amp;" and friends into the characters they stand for.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.bytes().take(12).position(|b| b == b';');
        let c = end.and_then(|e| {
            let name = &rest[1..e];
            if let Some(n) = name.strip_prefix('#') {
                let v = match n.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16),
                    None => n.parse(),
                };
                return char::from_u32(v.ok()?);
            }
            Some(match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                "ndash" => '–',
                "mdash" => '—',
                "hellip" => '…',
                "lsquo" => '‘',
                "rsquo" => '’',
                "ldquo" => '“',
                "rdquo" => '”',
                "laquo" => '«',
                "raquo" => '»',
                "middot" => '·',
                "bull" => '•',
                "copy" => '©',
                "reg" => '®',
                "trade" => '™',
                _ => return None,
            })
        });
        match (c, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn clip(kind: ClipKind, text: &str, at: f64) -> Clip {
        Clip { id: 0, kind, text: text.into(), files: vec![], image: None, size: (0, 0), app: None, at, pinned: false, words: None }
    }

    #[test]
    fn tells_kinds_apart() {
        let kind = |s: &str| classify(s).map(|c| c.0);
        for s in ["https://example.com", " http://example.com/a?b#c\r\n", "www.example.com/x", "HTTPS://Example.com", "http://localhost:3000/a"] {
            assert_eq!(kind(s), Some(ClipKind::Link), "{s}");
        }
        for s in ["#fff", "#FF8800", "rgb(1, 2, 3)", "rgba(1 2 3 / 50%)", "RGB(255,255,255)"] {
            assert_eq!(kind(s), Some(ClipKind::Colour), "{s}");
        }
        for s in ["hello", "see https://example.com", "https://", "www.", "www.hello", "ftp://a.b", "#ggg", "#1234", "#+12", "rgb(256,0,0)", "rgb(1,2)", "https://a b.com", "file:///C:/a"] {
            assert_eq!(kind(s), Some(ClipKind::Text), "{s}");
        }
        assert_eq!(kind(" \r\n\t"), None);
        assert_eq!(classify("  indented\r\n").unwrap().1, "  indented\r\n");
        assert_eq!(colour("#f80"), Some((255, 136, 0)));
    }

    #[test]
    fn same_copy_moves_up() {
        let mut c = Clipboard::default();
        let a = c.insert(clip(ClipKind::Text, "a", 1.0));
        c.get_mut(a).unwrap().pinned = true;
        let b = c.insert(clip(ClipKind::Text, "b", 2.0));
        assert_ne!(a, b);
        assert_eq!(c.insert(Clip { app: Some("x.exe".into()), ..clip(ClipKind::Text, "a", 3.0) }), a);
        assert_eq!(c.items.len(), 2);
        assert!(c.items[0].id == a && c.items[0].pinned && c.items[0].app.is_some() && c.items[0].at == 3.0);
    }

    #[test]
    fn keeps_within_limits() {
        let mut c = Clipboard::default();
        let first = c.insert(clip(ClipKind::Text, "pinned", 0.0));
        c.get_mut(first).unwrap().pinned = true;
        for i in 0..MAX_ITEMS + 20 {
            c.insert(clip(ClipKind::Text, &i.to_string(), 1.0 + i as f64));
        }
        assert_eq!(c.items.len(), MAX_ITEMS + 1);
        assert!(c.get(first).is_some() && !c.items.iter().any(|c| c.text == "0"));
        let big = "x".repeat(MAX_TEXT);
        for i in 0..60 {
            c.insert(clip(ClipKind::Text, &format!("{i}{big}"), 1000.0 + i as f64));
        }
        assert!(c.items.iter().map(|c| c.text.len()).sum::<usize>() <= MAX_ALL_TEXT + 10);
    }

    #[test]
    fn long_text_is_cut_between_letters() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(read_text(&wide("abc\0def")), "abc");
        assert_eq!(read_text(&wide(&"a".repeat(MAX_TEXT))).len(), MAX_TEXT);
        for s in ["a", "é", "日", "😀", "a😀"] {
            let t = read_text(&wide(&s.repeat(MAX_TEXT + 5)));
            assert!(t.ends_with(CUT_MARK) && t.len() <= MAX_TEXT + CUT_MARK.len() && !t.contains('\u{fffd}'), "{s}");
        }
    }

    #[test]
    fn history_survives_a_round_trip() {
        let c = Clip { files: vec!["C:\\é.txt".into()], image: Some("a.png".into()), size: (3, 4), app: Some("a.exe".into()), pinned: true, words: Some("w".into()), id: 9, ..clip(ClipKind::File, "é\"\n", 1.5) };
        let back = read_history(&serde_json::to_vec(&vec![c.clone()]).unwrap()).unwrap();
        assert_eq!(format!("{c:?}"), format!("{:?}", back[0]));
        // An odd entry doesn't lose the others, and newer fields may be missing.
        let list = read_history(br#"[{"id":1,"kind":"Hologram","text":"","at":1},{"id":2,"kind":"Text","text":"ok","at":1}]"#).unwrap();
        assert!(list.len() == 1 && list[0].text == "ok");
        assert!(read_history(b"{").is_none());
    }

    #[test]
    fn clipboard_blocks() {
        let files = vec!["C:\\a b.txt".to_string(), "\\\\pc\\é".to_string()];
        assert_eq!(read_drop(&blocks(&Put::Files(files.clone()))[0].1), files);
        let mut old = 20u32.to_le_bytes().to_vec();
        old.extend_from_slice(&[0; 16]);
        old.extend_from_slice(b"C:\\a\0C:\\b\0\0");
        assert_eq!(read_drop(&old), ["C:\\a", "C:\\b"]);
        assert!(read_drop(&[]).is_empty() && read_drop(&[255; 20]).is_empty());

        let p = Pixels { w: 2, h: 2, px: vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255] };
        assert_eq!(read_dib(&p.to_dib()).unwrap().px, p.px);
        let mut huge = p.to_dib();
        huge[4..8].copy_from_slice(&100_000i32.to_le_bytes());
        huge[8..12].copy_from_slice(&100_000i32.to_le_bytes());
        assert!(read_dib(&huge).is_none() && read_dib(&p.to_dib()[..50]).is_none() && read_dib(&[1, 2]).is_none());
        assert!(!fits((8000, 5001)) && fits((8000, 5000)) && !fits((0, 5)));
    }

    #[test]
    fn password_managers_are_known() {
        for p in ["C:\\x\\1Password.exe", "C:\\KeePassXC.exe", "C:\\Proton Pass.exe", "Bitwarden.exe"] {
            assert!(keeps_passwords(p), "{p}");
        }
        assert!(!keeps_passwords("C:\\Windows\\notepad.exe"));
    }

    #[test]
    fn capitals_and_accents_dont_matter() {
        assert_eq!(plain("Café STRASSE"), plain("cafe Straße"));
        assert_eq!(plain("ABC"), "abc");
    }

    #[test]
    fn private_links_wait() {
        for l in [
            "https://example.com/reset?x=1", "https://example.com/login", "https://example.com/a?token=x", "https://me:pw@example.com/",
            "https://example.com:8443/", "http://192.168.1.1/", "http://printer/", "https://nas.local/", "https://us02.zoom.us/j/123",
            "https://example.com/i/a8f3k29dk20fj3k2l1m9", "https://example.com/magic/abc", "https://example.com/share/x",
            "https://example.com/#aaaaaaaaaa1111111111", "https://[::1]/", "not a link",
        ] {
            assert!(looks_private(l), "{l}");
        }
        for l in ["https://example.com/articles/how-to-make-a-light-app", "www.example.com", "https://youtu.be/dQw4w9WgXcQ?si=aaaaaaaaaa1111111111", "https://en.wikipedia.org/wiki/Clipboard_(computing)"] {
            assert!(!looks_private(l), "{l}");
        }
    }

    #[test]
    fn only_the_open_internet_is_public() {
        for a in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.0.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "255.255.255.255", "224.0.0.1",
            "198.18.0.1", "::1", "::", "fe80::1", "fc00::1", "fd12::1", "ff02::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "64:ff9b::c0a8:1",
            "2002:7f00:1::", "2001:db8::1", "::127.0.0.1",
        ] {
            assert!(!is_public(a.parse().unwrap()), "{a}");
        }
        for a in ["8.8.8.8", "172.32.0.1", "100.128.0.1", "2606:4700::1111", "::ffff:8.8.8.8", "64:ff9b::808:808"] {
            assert!(is_public(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn reads_what_a_page_says_about_itself() {
        let m = read_page(
            r#"<!doctype html><!-- <title>No</title> --><script>var a = "<title>No</title>";</script>
            <TITLE lang=en> Plain &amp; simple </TITLE><meta charset=utf-8>
            <META content='A &quot;good&quot; day &#8212; really' property="og:title"/>
            <meta name=description content="Ordinary"><meta property=og:description content="Better
              one"><meta property="og:image" content="/pic.png?a=1&amp;b=2">"#,
        );
        assert_eq!(m, Meta { title: "A \"good\" day — really".into(), text: "Better one".into(), image: Some("/pic.png?a=1&b=2".into()) });
        assert_eq!(read_page("<title>Only this</title>").title, "Only this");
        // Broken pages must not hang or panic.
        for s in ["", "<", "<meta", "<meta ", "<meta a=\"", "<title>é", "<!--", "<script>", "<meta content=>", "<meta é='x' =>", "&#xffffffff;&"] {
            read_page(s);
            unescape(s);
        }
        assert_eq!(to_text(b"caf\xe9", "text/html; charset=ISO-8859-1"), "café");
    }

    #[test]
    fn addresses_join() {
        assert_eq!(join("https://a.com/x/y", "../p.png").as_deref(), Some("https://a.com/p.png"));
        assert_eq!(join("https://a.com/x", "//b.com/p").as_deref(), Some("https://b.com/p"));
        for bad in ["file:///C:/a", "javascript:alert(1)", "\\\\pc\\share"] {
            assert!(join("https://a.com/", bad).map_or(true, |u| parse_url(&u).is_some_and(|u| u.host == "a.com" || u.host == "pc")), "{bad}");
        }
        assert_eq!(request_path(&parse_url("http://a.com/é x".replace(' ', "%20").as_str()).unwrap()), "/%C3%A9%20x");
    }

    /// A tiny web server on this PC. Nothing here goes out to the internet.
    fn serve(times: usize, reply: impl Fn(&str) -> Vec<u8> + Send + 'static) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            (0..times)
                .map(|_| {
                    let (mut s, _) = l.accept().unwrap();
                    let (mut got, mut b) = (Vec::new(), [0u8; 4096]);
                    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut b) {
                            Ok(n) if n > 0 => got.extend_from_slice(&b[..n]),
                            _ => break,
                        }
                    }
                    let ask = String::from_utf8_lossy(&got).into_owned();
                    let _ = s.write_all(&reply(&ask));
                    ask
                })
                .collect()
        });
        (port, t)
    }
    fn page(kind: &str, body: &[u8]) -> Vec<u8> {
        [format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nSet-Cookie: a=b\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes(), body].concat()
    }

    #[test]
    fn looks_at_a_link() {
        let (port, t) = serve(3, |ask| {
            let _com = sys::Com::mta();
            if ask.starts_with("GET /old") {
                b"HTTP/1.1 302 Found\r\nLocation: /new\r\nSet-Cookie: a=b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else if ask.starts_with("GET /new") {
                page("text/html", b"<title>x</title><meta property=og:title content='Hello'><meta property=og:image content='pic.bmp'>")
            } else {
                let dib = Pixels { w: 4, h: 2, px: vec![255; 32] }.to_dib();
                let mut b = b"BM".to_vec();
                b.extend_from_slice(&(dib.len() as u32 + 14).to_le_bytes());
                b.extend_from_slice(&[0, 0, 0, 0, 54, 0, 0, 0]);
                page("image/bmp", &[b, dib].concat())
            }
        });
        let p = look(&format!("http://127.0.0.1:{port}/old"), true).expect("no page");
        assert_eq!(p.title, "Hello");
        assert_eq!(p.image.map(|i| (i.w, i.h)), Some((4, 2)));
        let asked = t.join().unwrap();
        assert!(asked[2].starts_with("GET /pic.bmp "), "{}", asked[2]);
        assert!(asked.iter().all(|a| !a.to_lowercase().contains("cookie:") && !a.to_lowercase().contains("referer:")));
    }

    #[test]
    fn never_visits_this_pc_or_the_local_network() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let port = l.local_addr().unwrap().port();
        for host in ["127.0.0.1", "localhost", "[::1]", "[::ffff:127.0.0.1]", "0x7f.1", "2130706433"] {
            assert!(look(&format!("http://{host}:{port}/"), false).is_none(), "{host}");
        }
        assert!(l.accept().is_err(), "something connected");
    }

    #[test]
    fn goes_only_to_the_checked_address() {
        let (port, t) = serve(1, |_| page("text/html", b"ok"));
        let u = parse_url(&format!("http://name.invalid:{port}/")).unwrap();
        let until = Instant::now() + PATIENCE;
        assert!(get_from(&u, &u.host, port, "127.0.0.1".parse().unwrap(), until, true).is_some());
        assert!(t.join().unwrap()[0].contains("Host: name.invalid"));
    }

    #[test]
    fn stops_at_the_limits() {
        let (port, t) = serve(2, |ask| {
            if ask.starts_with("GET /page") { page("text/html", &vec![b'a'; MAX_PAGE * 3]) } else { page("image/png", &vec![0; MAX_PICTURE + 1]) }
        });
        assert_eq!(fetch(&format!("http://127.0.0.1:{port}/page"), true).unwrap().body.len(), MAX_PAGE);
        assert!(fetch(&format!("http://127.0.0.1:{port}/picture"), true).is_none());
        t.join().unwrap();
        let (port, t) = serve(1, |_| page("application/zip", b"PK"));
        assert!(fetch(&format!("http://127.0.0.1:{port}/"), true).is_none());
        t.join().unwrap();
        let (port, t) = serve(6, |_| b"HTTP/1.1 302 Found\r\nLocation: /\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec());
        assert!(fetch(&format!("http://127.0.0.1:{port}/"), true).is_none());
        t.join().unwrap();
    }
}
