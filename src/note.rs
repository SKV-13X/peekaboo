//! The floating note: Ctrl+Alt+N over any app. It stays on top while you work elsewhere.
//!
//! The text is a Rich Edit control, which brings undo, IME, pictures and spelling with it.
//! The header, the list of notes and the footer around it are drawn like every other window.
//! While the note is closed there is no window, no control and no bitmap.
//!
//! Each note is one `.rtf` file. `notes.json` beside them lists titles and dates.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};

use serde::{Deserialize, Serialize};
use windows::core::{implement, w, Interface, OutRef, Ref, BOOL, GUID, HRESULT, IUnknown, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::IStorage;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryW};
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::{MODIFIERKEYS_FLAGS, RECO_DROP, RECO_FLAGS};
use windows::Win32::UI::Controls::RichEdit::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{item, with, App, Kind, MenuItem, Pane, T};
use crate::gfx::*;
use crate::icons;
use crate::pixels::Pixels;
use crate::sys;
use crate::ui::{id, Id, Ui, UiState};

const HEADER: f32 = 40.0;
const FOOTER: f32 = 26.0;
const PANEL: f32 = 150.0;
const ROW: f32 = 42.0;
/// The outer band that resizes the window. The text keeps clear of it.
const EDGE: f32 = 5.0;
const SIZE: (f32, f32) = (380.0, 300.0);
const MIN: (f32, f32) = (280.0, 200.0);
/// Away for longer than this, the next note starts empty.
const FRESH: f64 = 300.0;
const UNDO_FOR: f64 = 6.0;

/// Text and background of the control, as Windows writes colours (0xBBGGRR).
const INK: COLORREF = COLORREF(0x00F0_ECEC);
const PAPER: COLORREF = COLORREF(0x001D_1C1C);
/// The same ink in a file's colour table. Files say black, so they can be read in other apps.
const INK_RTF: &[u8] = b"\\red236\\green236\\blue240;";
const BLACK_RTF: &[u8] = b"\\red0\\green0\\blue0;";

/// A picture in the text, as Rich Edit reports it.
const PICTURE: char = '\u{FFFC}';
/// Stands in for a picture while a file is loading.
const MARK: char = '\u{F8F0}';
const MARK_RTF: &[u8] = b"{\\uc0\\u-1808 }";
const PICTURE_PX: u32 = 1200;
const PICTURE_PT: (f32, f32) = (340.0, 460.0);

const WM_ACT: u32 = WM_APP + 40;
const WM_SAVED: u32 = WM_APP + 41;
const WM_PICTURE: u32 = WM_APP + 42;
const WM_TIDY: u32 = WM_APP + 43;
const HIDE: usize = 1;
const NEW: usize = 2;
const LIST: usize = 3;

// ---- what is remembered ---------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Meta {
    id: u64,
    title: String,
    updated: f64,
    words: usize,
}

/// Where the window was: its corner in pixels and its size in points.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
struct Place {
    x: i32,
    y: i32,
    w: f32,
    h: f32,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
#[serde(default)]
struct Index {
    /// Newest first.
    notes: Vec<Meta>,
    place: Option<Place>,
    panel: bool,
    /// The note that was open last, and when it was put away.
    last: Option<u64>,
    left: f64,
}

impl Index {
    fn put(&mut self, m: Meta) {
        self.notes.retain(|n| n.id != m.id);
        self.notes.push(m);
        self.notes.sort_by(|a, b| b.updated.total_cmp(&a.updated));
    }
    fn remove(&mut self, id: u64) -> Option<Meta> {
        let i = self.notes.iter().position(|n| n.id == id)?;
        Some(self.notes.remove(i))
    }
    fn has(&self, id: u64) -> bool {
        self.notes.iter().any(|n| n.id == id)
    }
    /// The note to open, or None for an empty one.
    fn choose(&self, now: f64, resume: bool, starts_new: bool) -> Option<u64> {
        if !resume && starts_new && now - self.left > FRESH {
            return None;
        }
        match self.last {
            Some(id) if self.has(id) => Some(id),
            _ if resume || !starts_new => self.notes.first().map(|n| n.id),
            _ => None,
        }
    }
    /// An id that is also the time it was made.
    fn new_id(&self) -> u64 {
        let mut id = (sys::now() * 1000.0) as u64;
        while self.has(id) {
            id += 1;
        }
        id
    }
    fn newest_title(&self) -> String {
        self.notes.first().map(|n| n.title.clone()).unwrap_or_default()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Saved,
    Changed,
    Writing,
    Failed,
}

#[derive(Clone, Copy)]
struct Win {
    hwnd: HWND,
    edit: Edit,
}

pub struct Notes {
    /// Title of the newest note, or empty.
    pub recent_title: String,
    index: Index,
    win: Option<Win>,
    /// The open note. None until it has something worth saving.
    cur: Option<u64>,
    title: String,
    words: usize,
    blank: bool,
    state: State,
    /// A note just deleted, and until when it can be brought back.
    deleted: Option<(Meta, f64)>,
}

impl Notes {
    pub fn load() -> Notes {
        let index = read_index(&folder());
        Notes {
            recent_title: index.newest_title(),
            index,
            win: None,
            cur: None,
            title: String::new(),
            words: 0,
            blank: true,
            state: State::Saved,
            deleted: None,
        }
    }

    fn save_index(&self) {
        if let Ok(data) = serde_json::to_vec_pretty(&self.index) {
            write_later(Write { path: folder().join("notes.json"), data, tell: 0 });
        }
    }

    fn undo_left(&self) -> Option<f64> {
        self.deleted.as_ref().map(|d| d.1 - sys::now()).filter(|s| *s > 0.0)
    }
}

fn folder() -> PathBuf {
    sys::data_dir().join("notes")
}
fn file(id: u64) -> PathBuf {
    folder().join(format!("{id}.rtf"))
}

fn read_index(dir: &Path) -> Index {
    let mut index: Index = std::fs::read(dir.join("notes.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    // Notes the list doesn't know, for example after the list was lost.
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = f.path();
        let Some(id) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok()) else { continue };
        if path.extension().and_then(|e| e.to_str()) != Some("rtf") || index.has(id) {
            continue;
        }
        let text = std::fs::read(&path).map(|b| text_of(&b)).unwrap_or_default();
        let updated = f.metadata().and_then(|m| m.modified()).ok();
        let updated = updated.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64());
        index.put(Meta { id, title: title_of(&text), updated, words: words(&text) });
    }
    index
}

// ---- saving ------------------------------------------------------------------------

/// A file to write. Written in order on a thread that ends when there is nothing left.
struct Write {
    path: PathBuf,
    data: Vec<u8>,
    /// Window to tell when it is done, or 0.
    tell: isize,
}

static QUEUE: Mutex<(VecDeque<Write>, bool)> = Mutex::new((VecDeque::new(), false));
static IDLE: Condvar = Condvar::new();
/// The open note couldn't be written.
static LOST: AtomicBool = AtomicBool::new(false);

fn write_later(w: Write) {
    let mut q = QUEUE.lock().unwrap();
    q.0.retain(|x| x.path != w.path);
    q.0.push_back(w);
    if q.1 {
        return;
    }
    q.1 = true;
    drop(q);
    if std::thread::Builder::new().spawn(write_all).is_err() {
        write_all();
    }
}

fn write_all() {
    loop {
        let mut q = QUEUE.lock().unwrap();
        let Some(w) = q.0.pop_front() else {
            q.1 = false;
            IDLE.notify_all();
            return;
        };
        drop(q);
        let dir = w.path.parent().map_or(Ok(()), std::fs::create_dir_all);
        // A virus scanner or backup may hold the file for a moment.
        let ok = dir.is_ok()
            && (0..4).any(|n| {
                std::thread::sleep(std::time::Duration::from_millis(n * 60));
                sys::write_safely(&w.path, &w.data).is_ok()
            });
        if w.tell != 0 {
            LOST.store(!ok, Ordering::Relaxed);
            unsafe {
                let _ = PostMessageW(Some(HWND(w.tell as *mut _)), WM_SAVED, WPARAM(ok as usize), LPARAM(0));
            }
        }
    }
}

/// Waits until everything is on disk.
fn settle() {
    let mut q = QUEUE.lock().unwrap();
    while q.1 {
        q = IDLE.wait(q).unwrap();
    }
}

/// Moves a note into the `deleted` folder, or back out of it.
fn move_file(id: u64, delete: bool) -> bool {
    settle();
    let bin = folder().join("deleted");
    let away = bin.join(format!("{id}.rtf"));
    if std::fs::create_dir_all(&bin).is_err() {
        return false;
    }
    let (from, to) = if delete { (file(id), away) } else { (away, file(id)) };
    std::fs::rename(from, to).is_ok()
}

// ---- words and RTF -------------------------------------------------------------------

/// The first line with something on it.
fn title_of(text: &str) -> String {
    let line = text.split(['\r', '\n', '\u{b}']).map(|l| l.replace(PICTURE, "")).find(|l| !l.trim().is_empty());
    match line {
        Some(l) => l.trim().chars().take(80).collect(),
        None if text.contains(PICTURE) => "Picture".into(),
        None => String::new(),
    }
}

/// Links with words of their own carry a hidden `HYPERLINK "address"` in front of them.
fn unlinked(mut text: String) -> String {
    const CODE: &str = "HYPERLINK \"";
    while let Some(at) = text.find(CODE) {
        let from = at + CODE.len();
        let to = text[from..].find('"').map_or(text.len(), |i| from + i + 1);
        text.replace_range(at..to, "");
    }
    text
}

fn words(text: &str) -> usize {
    text.split(|c: char| c.is_whitespace() || c == PICTURE).filter(|w| w.contains(char::is_alphanumeric)).count()
}

fn pin_line(title: &str) -> String {
    title.chars().take(60).collect::<String>().trim_end().to_string()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Swaps our light ink for black in a file's colour table.
fn to_black(rtf: &mut Vec<u8>) {
    // The table is near the top. No need to look through the pictures.
    let head = rtf.len().min(8192);
    if let Some(at) = find(&rtf[..head], INK_RTF) {
        rtf.splice(at..at + INK_RTF.len(), BLACK_RTF.iter().copied());
    }
}

/// Plain text as a small RTF file.
fn rtf_from(text: &str) -> Vec<u8> {
    use std::fmt::Write;
    let mut out = String::from("{\\rtf1\\ansi\\uc1{\\fonttbl{\\f0 Segoe UI;}}\\f0\\fs22 ");
    for c in text.replace("\r\n", "\n").chars() {
        match c {
            '\\' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            '\n' | '\r' => out.push_str("\\par\n"),
            '\t' => out.push_str("\\tab "),
            ' '..='~' => out.push(c),
            '\0'..='\u{1f}' => {}
            _ => {
                for u in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{}?", *u as i16);
                }
            }
        }
    }
    out.push('}');
    out.into_bytes()
}

/// Where the group that starts here ends.
fn group_len(rtf: &[u8]) -> usize {
    let (mut depth, mut i) = (0, 0);
    while i < rtf.len() {
        match rtf[i] {
            b'\\' => i += 1, // what follows is escaped
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        i += 1;
        if depth <= 0 {
            break;
        }
    }
    i.min(rtf.len())
}

/// Takes the pictures out of a note's file and leaves a mark where each was.
/// Rich Edit never frees pictures it reads from RTF, so ours are put back with
/// `Edit::put_picture`, which doesn't have that problem.
fn lift_pictures(rtf: &[u8]) -> (Vec<u8>, Vec<Pic>) {
    let (mut out, mut pics, mut rest) = (Vec::new(), Vec::new(), rtf);
    while let Some(at) = find(rest, b"{\\pict") {
        let (before, from) = rest.split_at(at);
        let (group, after) = from.split_at(group_len(from));
        out.extend_from_slice(before);
        let size = |name: &[u8]| -> Option<i32> {
            let digits = &group[find(group, name)? + name.len()..];
            let n = digits.iter().take_while(|c| c.is_ascii_digit()).count();
            std::str::from_utf8(&digits[..n]).ok()?.parse().ok().filter(|v| (1..30_000).contains(v))
        };
        match (rtf_picture(group), size(b"\\picwgoal"), size(b"\\pichgoal")) {
            (Some(data), Some(w), Some(h)) => {
                out.extend_from_slice(MARK_RTF);
                pics.push(Pic { data, w, h });
            }
            _ => out.extend_from_slice(group),
        }
        rest = after;
    }
    out.extend_from_slice(rest);
    (out, pics)
}

/// The bytes of the first picture in some RTF.
fn rtf_picture(rtf: &[u8]) -> Option<Vec<u8>> {
    let at = [&b"\\pngblip"[..], b"\\jpegblip"].iter().filter_map(|t| find(rtf, t)).min()?;
    // Sizes follow, each a word starting with a backslash, then the data.
    let mut i = at;
    while *rtf.get(i)? == b'\\' {
        while !matches!(*rtf.get(i + 1)?, b'\\' | b' ' | b'\r' | b'\n') {
            i += 1;
        }
        i += 1;
        while matches!(*rtf.get(i)?, b' ' | b'\r' | b'\n') {
            i += 1;
        }
    }
    let hex: Vec<u8> = rtf[i..].iter().take_while(|c| **c != b'}').filter_map(|c| (*c as char).to_digit(16)).map(|d| d as u8).collect();
    (hex.len() > 16).then(|| hex.chunks_exact(2).map(|p| p[0] << 4 | p[1]).collect())
}

// ---- pictures ---------------------------------------------------------------------------

/// Clipboard bitmaps are BMP files without the first 14 bytes.
fn bmp_file(dib: &[u8]) -> Option<Vec<u8>> {
    let u32_at = |i: usize| dib.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let head = u32_at(0)?;
    if head < 40 || dib.len() < head as usize {
        return None;
    }
    let bits = u32_at(12)? >> 16;
    let (compression, used) = (u32_at(16)?, u32_at(32)?);
    let palette = if bits <= 8 && used == 0 { 1 << bits } else { used.min(256) };
    let masks = if head == 40 && compression == 3 { 12 } else { 0 };
    let start = 14 + head + masks + palette * 4;
    let mut out = b"BM".to_vec();
    out.extend((14 + dib.len() as u32).to_le_bytes());
    out.extend([0; 4]);
    out.extend(start.to_le_bytes());
    out.extend_from_slice(dib);
    Some(out)
}

/// A picture in a note: a PNG or JPEG file, and its size on the page in twips (15 to a point).
struct Pic {
    data: Vec<u8>,
    w: i32,
    h: i32,
}

/// PNG keeps screenshots sharp. Photos would be huge that way, so those become JPEG.
fn encode(p: &Pixels) -> Option<Vec<u8>> {
    let solid = p.px.chunks_exact(4).all(|c| c[3] == 255);
    let png = encode_as(p, &GUID_ContainerFormatPng, solid)?;
    if solid && png.len() > 400_000 {
        if let Some(jpg) = encode_as(p, &GUID_ContainerFormatJpeg, true).filter(|j| j.len() < png.len()) {
            return Some(jpg);
        }
    }
    Some(png)
}

fn encode_as(p: &Pixels, kind: &GUID, solid: bool) -> Option<Vec<u8>> {
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let src = f.CreateBitmapFromMemory(p.w, p.h, &GUID_WICPixelFormat32bppPBGRA, p.w * 4, &p.px).ok()?;
        // Rich Edit shows a JPEG without a resolution but silently leaves it out when saving.
        src.SetResolution(96.0, 96.0).ok()?;
        let fmt = if solid { GUID_WICPixelFormat24bppBGR } else { GUID_WICPixelFormat32bppBGRA };
        let src = WICConvertBitmapSource(&fmt, &src).ok()?;
        let stream = SHCreateMemStream(None)?;
        let enc = f.CreateEncoder(kind, std::ptr::null()).ok()?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache).ok()?;
        let mut frame = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut()).ok()?;
        let frame = frame?;
        frame.Initialize(None).ok()?;
        frame.WriteSource(&src, std::ptr::null()).ok()?;
        frame.Commit().ok()?;
        enc.Commit().ok()?;
        let mut st = STATSTG::default();
        stream.Stat(&mut st, STATFLAG_NONAME).ok()?;
        let mut out = vec![0u8; st.cbSize as usize];
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut got = 0;
        stream.Read(out.as_mut_ptr() as *mut _, out.len() as u32, Some(&mut got)).ok().ok()?;
        out.truncate(got as usize);
        Some(out)
    }
}

/// A picture at its real size, but no wider than the note.
fn prepare(p: &Pixels, scale: f32) -> Option<Pic> {
    let (w, h) = (p.w as f32 / scale, p.h as f32 / scale);
    let k = 1f32.min(PICTURE_PT.0 / w).min(PICTURE_PT.1 / h) * 15.0;
    Some(Pic { data: encode(p)?, w: (w * k).max(15.0) as i32, h: (h * k).max(15.0) as i32 })
}

enum Raw {
    File(String),
    Bytes(Vec<u8>),
}

/// Pictures that are ready, and the note they were meant for.
static READY: Mutex<Vec<(u32, Pic)>> = Mutex::new(Vec::new());
/// Changes whenever another note is shown.
static SHOWN: AtomicU32 = AtomicU32::new(0);

/// Shrinks pictures on a worker thread, then hands them to the note window.
fn bring_in(hwnd: HWND, list: Vec<Raw>) {
    let scale = scale_of(hwnd);
    let hwnd = hwnd.0 as isize;
    let note = SHOWN.load(Ordering::Relaxed);
    std::thread::spawn(move || unsafe {
        let _com = sys::Com::mta();
        let mut any = false;
        for raw in list.into_iter().take(20) {
            let p = match raw {
                Raw::File(path) => Pixels::open(&path, PICTURE_PX),
                Raw::Bytes(b) => Pixels::decode(&b, PICTURE_PX),
            };
            if let Some(pic) = p.and_then(|p| prepare(&p, scale)) {
                READY.lock().unwrap().push((note, pic));
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_PICTURE, WPARAM(0), LPARAM(0));
                any = true;
            }
        }
        if !any {
            sys::sound("Windows Ding.wav");
        }
    });
}

fn is_picture(path: &str) -> bool {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    ["png", "jpg", "jpeg", "jfif", "gif", "bmp", "webp", "heic", "avif", "tif", "tiff", "ico"].contains(&ext.as_str())
}

// ---- the text control ----------------------------------------------------------------------

/// The Rich Edit control, and the few things we ask of it.
#[derive(Clone, Copy, PartialEq)]
struct Edit(HWND);

unsafe extern "system" fn stream_out(cookie: usize, buf: *mut u8, n: i32, done: *mut i32) -> u32 {
    let out = &mut *(cookie as *mut Vec<u8>);
    out.extend_from_slice(std::slice::from_raw_parts(buf, n.max(0) as usize));
    *done = n;
    0
}
unsafe extern "system" fn stream_in(cookie: usize, buf: *mut u8, n: i32, done: *mut i32) -> u32 {
    let src = &mut *(cookie as *mut &[u8]);
    let k = src.len().min(n.max(0) as usize);
    std::ptr::copy_nonoverlapping(src.as_ptr(), buf, k);
    *src = &src[k..];
    *done = k as i32;
    0
}

impl Edit {
    fn send(&self, msg: u32, w: usize, l: isize) -> isize {
        unsafe { SendMessageW(self.0, msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
    }

    fn doc(&self) -> Option<ITextDocument> {
        let mut ole: Option<IUnknown> = None;
        self.send(EM_GETOLEINTERFACE, 0, &mut ole as *mut _ as isize);
        ole?.cast().ok()
    }

    /// Runs `f` as one step for undo.
    fn as_one(&self, f: impl FnOnce()) {
        let doc = self.doc();
        if let Some(d) = &doc {
            let _ = unsafe { d.BeginEditCollection() };
        }
        f();
        if let Some(d) = &doc {
            let _ = unsafe { d.EndEditCollection() };
        }
    }

    fn selection(&self) -> (i32, i32) {
        let mut r = CHARRANGE::default();
        self.send(EM_EXGETSEL, 0, &mut r as *mut _ as isize);
        (r.cpMin, r.cpMax)
    }
    fn select(&self, from: i32, to: i32) {
        let r = CHARRANGE { cpMin: from, cpMax: to };
        self.send(EM_EXSETSEL, 0, &r as *const _ as isize);
    }

    /// Characters `from` to `to`.
    fn range(&self, from: i32, to: i32) -> String {
        let mut b = vec![0u16; (to - from).max(0) as usize + 1];
        let mut r = TEXTRANGEW { chrg: CHARRANGE { cpMin: from, cpMax: to }, lpstrText: PWSTR(b.as_mut_ptr()) };
        let n = self.send(EM_GETTEXTRANGE, 0, &mut r as *mut _ as isize);
        String::from_utf16_lossy(&b[..(n.max(0) as usize).min(b.len())])
    }

    /// All of the text, with a character for each picture and `\r` between lines.
    fn text(&self) -> String {
        unlinked(self.raw())
    }
    /// The same with nothing left out, so that positions match.
    fn raw(&self) -> String {
        let q = GETTEXTLENGTHEX { flags: GTL_NUMCHARS, codepage: 1200 };
        let len = self.send(EM_GETTEXTLENGTHEX, &q as *const _ as usize, 0).max(0) as usize;
        let mut b = vec![0u16; len + 1];
        let g = GETTEXTEX { cb: (b.len() * 2) as u32, flags: GT_RAWTEXT, codepage: 1200, ..Default::default() };
        let n = self.send(EM_GETTEXTEX, &g as *const _ as usize, b.as_mut_ptr() as isize);
        String::from_utf16_lossy(&b[..(n.max(0) as usize).min(len)])
    }

    /// The selected words, as other apps expect them.
    fn picked(&self) -> String {
        let (from, to) = self.selection();
        let mut b = vec![0u16; (to - from).max(0) as usize * 2 + 1];
        let flags = GETTEXTEX_FLAGS(GT_SELECTION.0 | GT_USECRLF.0 | GT_NOHIDDENTEXT.0);
        let g = GETTEXTEX { cb: (b.len() * 2) as u32, flags, codepage: 1200, ..Default::default() };
        let n = self.send(EM_GETTEXTEX, &g as *const _ as usize, b.as_mut_ptr() as isize);
        String::from_utf16_lossy(&b[..(n.max(0) as usize).min(b.len())])
    }

    /// Puts plain text in place of the selection.
    fn put(&self, text: &str) {
        let s = sys::wide(text);
        self.send(EM_REPLACESEL, 1, s.as_ptr() as isize);
    }

    fn rtf(&self, flags: u32) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        let mut es = EDITSTREAM { dwCookie: &mut out as *mut _ as usize, dwError: 0, pfnCallback: Some(stream_out) };
        self.send(EM_STREAMOUT, (SF_RTF | flags) as usize, &mut es as *mut _ as isize);
        to_black(&mut out);
        out
    }
    fn put_rtf(&self, rtf: &[u8], flags: u32) {
        let mut src = rtf;
        let mut es = EDITSTREAM { dwCookie: &mut src as *mut _ as usize, dwError: 0, pfnCallback: Some(stream_in) };
        self.send(EM_STREAMIN, (SF_RTF | flags) as usize, &mut es as *mut _ as isize);
    }

    /// Reads a note's file.
    fn load(&self, rtf: &[u8]) {
        let (lean, pics) = lift_pictures(rtf);
        self.put_rtf(&lean, 0);
        let marks: Vec<i32> = self.raw().encode_utf16().zip(0..).filter(|c| c.0 == MARK as u16).map(|c| c.1).collect();
        for (at, pic) in marks.iter().zip(&pics).rev() {
            self.select(*at, at + 1);
            self.put_picture(pic);
        }
    }

    /// Puts a picture in place of the selection, and the caret after it.
    fn put_picture(&self, p: &Pic) {
        let at = self.selection().0;
        let Some(stream) = (unsafe { SHCreateMemStream(Some(&p.data)) }) else { return };
        let unit = |twips: i32| twips * 2540 / 1440; // to hundredths of a millimetre
        let i = RICHEDIT_IMAGE_PARAMETERS {
            xWidth: unit(p.w),
            yHeight: unit(p.h),
            Ascent: unit(p.h),
            Type: TA_BASELINE.0 as i32,
            pwszAlternateText: w!("Picture"),
            // Lent, not given: `stream` lets go of it when this ends.
            pIStream: unsafe { std::mem::transmute_copy::<IStream, ManuallyDrop<Option<IStream>>>(&stream) },
        };
        self.send(EM_INSERTIMAGE, 0, &i as *const _ as isize);
        self.select(at + 1, at + 1);
    }

    /// Our font, size, colour and spacing for the whole note or the selection.
    /// Keeps bold, italic, lists and links. Black text from a web page would be invisible here.
    fn style(&self, scope: u32) {
        let mut c = CHARFORMAT2W::default();
        c.Base.cbSize = size_of::<CHARFORMAT2W>() as u32;
        c.Base.dwMask = CFM_COLOR | CFM_SIZE | CFM_FACE | CFM_BACKCOLOR;
        c.Base.dwEffects = CFE_AUTOBACKCOLOR;
        c.Base.yHeight = 11 * 20;
        c.Base.crTextColor = INK;
        for (to, ch) in c.Base.szFaceName.iter_mut().zip(face().encode_utf16()) {
            *to = ch;
        }
        // SMARTFONT leaves emoji and other scripts in the fonts that have them.
        self.send(EM_SETCHARFORMAT, (scope | SCF_SMARTFONT) as usize, &c as *const _ as isize);
        let mut p = PARAFORMAT2::default();
        p.Base.cbSize = size_of::<PARAFORMAT2>() as u32;
        p.Base.dwMask = PFM_LINESPACING | PFM_SPACEAFTER | PFM_SPACEBEFORE;
        p.bLineSpacingRule = 3; // at least this many twips, so pictures get no gap below them
        p.dyLineSpacing = 352;
        p.dySpaceAfter = 40;
        self.send(EM_SETPARAFORMAT, 0, &p as *const _ as isize);
    }
    fn style_all(&self) {
        let at = self.selection();
        self.send(WM_SETREDRAW, 0, 0);
        self.select(0, -1);
        self.style(SCF_ALL);
        self.select(at.0, at.1);
        self.send(WM_SETREDRAW, 1, 0);
        self.repaint();
    }

    fn toggle(&self, mask: CFM_MASK, on: CFE_EFFECTS) {
        let mut c = CHARFORMAT2W::default();
        c.Base.cbSize = size_of::<CHARFORMAT2W>() as u32;
        self.send(EM_GETCHARFORMAT, SCF_SELECTION as usize, &mut c as *mut _ as isize);
        let has = c.Base.dwMask.contains(mask) && c.Base.dwEffects.contains(on);
        c.Base.dwMask = mask;
        c.Base.dwEffects = if has { CFE_EFFECTS(0) } else { on };
        self.send(EM_SETCHARFORMAT, SCF_SELECTION as usize, &c as *const _ as isize);
    }

    /// Notes and pictures loaded into the control aren't always painted fully the first time.
    fn repaint(&self) {
        unsafe {
            let _ = RedrawWindow(Some(self.0), None, None, RDW_INVALIDATE | RDW_ERASE);
        }
    }

    fn listen(&self, on: bool) {
        let mask = if on { ENM_CHANGE | ENM_LINK } else { ENM_NONE };
        self.send(EM_SETEVENTMASK, 0, mask as isize);
    }
}

/// Reads a note's file with a control nobody sees, for the rare times its words are needed while it is closed.
fn text_of(rtf: &[u8]) -> String {
    unsafe {
        let _ = LoadLibraryW(w!("Msftedit.dll"));
        let style = WINDOW_STYLE(ES_MULTILINE as u32);
        let made = CreateWindowExW(WINDOW_EX_STYLE(0), w!("RICHEDIT50W"), w!(""), style, 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None);
        let Ok(h) = made else { return String::new() };
        let e = Edit(h);
        e.send(EM_EXLIMITTEXT, 0, 0x7FFF_FFFE);
        e.put_rtf(&lift_pictures(rtf).0, 0);
        let text = e.text().replace(MARK, "\u{FFFC}");
        let _ = DestroyWindow(h);
        text
    }
}

/// The interface font, or the older one on Windows 10.
fn face() -> &'static str {
    use std::sync::OnceLock;
    static FACE: OnceLock<&str> = OnceLock::new();
    FACE.get_or_init(|| unsafe {
        const NAME: &str = "Segoe UI Variable Text";
        let mut lf = LOGFONTW::default();
        for (to, c) in lf.lfFaceName.iter_mut().zip(NAME.encode_utf16()) {
            *to = c;
        }
        let font = CreateFontIndirectW(&lf);
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, font.into());
        let mut b = [0u16; 64];
        GetTextFaceW(dc, Some(&mut b));
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(font.into());
        if sys::from_wide(&b).eq_ignore_ascii_case(NAME) {
            NAME
        } else {
            "Segoe UI"
        }
    })
}

// ---- copying and pasting -----------------------------------------------------------------------

fn format_id(name: PCWSTR) -> u16 {
    unsafe { RegisterClipboardFormatW(name) as u16 }
}
fn rtf_id() -> u16 {
    format_id(w!("Rich Text Format"))
}
fn png_id() -> u16 {
    format_id(w!("PNG"))
}

fn wants(cf: u16) -> FORMATETC {
    FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}
fn offers(d: &IDataObject, cf: u16) -> bool {
    unsafe { d.QueryGetData(&wants(cf)) == S_OK }
}
fn grab(d: &IDataObject, cf: u16) -> Option<Vec<u8>> {
    unsafe {
        let mut m = d.GetData(&wants(cf)).ok()?;
        let mut out = None;
        if m.tymed == TYMED_HGLOBAL.0 as u32 {
            let g = m.u.hGlobal;
            let p = GlobalLock(g) as *const u8;
            if !p.is_null() {
                out = Some(std::slice::from_raw_parts(p, GlobalSize(g)).to_vec());
                let _ = GlobalUnlock(g);
            }
        }
        ReleaseStgMedium(&mut m);
        out.filter(|b| !b.is_empty())
    }
}

fn dropped_files(d: &IDataObject) -> Vec<String> {
    unsafe {
        let Ok(mut m) = d.GetData(&wants(CF_HDROP.0)) else { return Vec::new() };
        let h = HDROP(m.u.hGlobal.0);
        let files = (0..DragQueryFileW(h, u32::MAX, None))
            .map(|i| {
                let mut b = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
                DragQueryFileW(h, i, Some(&mut b));
                sys::from_wide(&b)
            })
            .collect();
        ReleaseStgMedium(&mut m);
        files
    }
}

/// Files and pictures, which Rich Edit wouldn't take well by itself. Returns false for anything else.
fn take_picture(win: Win, d: &IDataObject) -> bool {
    if offers(d, CF_HDROP.0) {
        let files = dropped_files(d);
        let pictures: Vec<Raw> = files.iter().filter(|f| is_picture(f)).cloned().map(Raw::File).collect();
        if !pictures.is_empty() {
            bring_in(win.hwnd, pictures);
        } else if !files.is_empty() {
            win.edit.put(&files.join("\r"));
        }
        return true;
    }
    if offers(d, CF_UNICODETEXT.0) {
        return false;
    }
    let bytes = grab(d, png_id()).or_else(|| bmp_file(&grab(d, CF_DIB.0)?));
    let Some(bytes) = bytes else { return false };
    bring_in(win.hwnd, vec![Raw::Bytes(bytes)]);
    true
}

/// Puts what was copied in place of the selection.
fn take(win: Win, d: &IDataObject, plain: bool) {
    if take_picture(win, d) {
        return;
    }
    let e = win.edit;
    if let Some(rtf) = grab(d, rtf_id()).filter(|r| !plain && r.starts_with(b"{\\rtf")) {
        e.as_one(|| {
            let from = e.selection().0;
            e.put_rtf(&rtf, SFF_SELECTION);
            let to = e.selection().1;
            e.select(from, to);
            e.style(SCF_SELECTION);
            e.select(to, to);
        });
        e.repaint();
    } else if let Some(b) = grab(d, CF_UNICODETEXT.0) {
        let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        e.put(&sys::from_wide(&u));
    }
}

fn paste(win: Win, plain: bool) {
    // Asking another app for its data can take a moment and lets messages through,
    // so this never runs while the app is borrowed.
    if let Ok(d) = unsafe { OleGetClipboard() } {
        take(win, &d, plain);
    }
}

/// The selection as clipboard formats, in black rather than our light ink.
fn copied(e: Edit) -> Vec<(u16, Vec<u8>)> {
    let (from, to) = e.selection();
    if from == to {
        return Vec::new();
    }
    let rtf = e.rtf(SFF_SELECTION);
    let mut out = Vec::new();
    let text = e.picked().replace(PICTURE, "");
    if to - from == 1 {
        // A picture on its own goes out as a picture, so it can be pasted anywhere.
        if let Some(data) = rtf_picture(&rtf) {
            if let Some(p) = Pixels::decode(&data, 0) {
                out.push((CF_DIB.0, p.to_dib()));
            }
            if data.starts_with(b"\x89PNG") {
                out.push((png_id(), data));
            }
        }
    }
    if !text.trim().is_empty() || out.is_empty() {
        out.push((CF_UNICODETEXT.0, sys::wide(&text).iter().flat_map(|c| c.to_le_bytes()).collect()));
    }
    let mut rtf = rtf;
    rtf.push(0);
    out.push((rtf_id(), rtf));
    out
}

fn copy(win: Win, cut: bool) {
    let list = copied(win.edit);
    if list.is_empty() {
        return;
    }
    unsafe {
        if OpenClipboard(Some(win.hwnd)).is_err() {
            return; // another app has it
        }
        let _ = EmptyClipboard();
        for (cf, data) in list {
            let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else { continue };
            let p = GlobalLock(g) as *mut u8;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                let _ = GlobalUnlock(g);
            }
            if SetClipboardData(cf as u32, Some(HANDLE(g.0))).is_err() {
                let _ = GlobalFree(Some(g));
            }
        }
        let _ = CloseClipboard();
    }
    if cut {
        win.edit.put("");
    }
}

/// Lets Rich Edit accept dropped files and pictures, and keeps embedded objects out.
#[implement(IRichEditOleCallback)]
struct Drops {
    hwnd: HWND,
    /// The thing over the window is a file or picture, which must be copied and never moved.
    copy: std::cell::Cell<bool>,
}

#[allow(non_snake_case)]
impl IRichEditOleCallback_Impl for Drops_Impl {
    fn GetNewStorage(&self) -> windows::core::Result<IStorage> {
        Err(E_NOTIMPL.into())
    }
    fn GetInPlaceContext(&self, _: OutRef<IOleInPlaceFrame>, _: OutRef<IOleInPlaceUIWindow>, _: *mut OLEINPLACEFRAMEINFO) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn ShowContainerUI(&self, _: BOOL) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryInsertObject(&self, _: *mut GUID, _: Ref<IStorage>, _: i32) -> windows::core::Result<()> {
        Ok(()) // asked for pictures in RTF too
    }
    fn DeleteObject(&self, _: Ref<IOleObject>) -> windows::core::Result<()> {
        Ok(())
    }
    fn QueryAcceptData(&self, data: Ref<IDataObject>, _: *mut u16, why: RECO_FLAGS, really: BOOL, _: HGLOBAL) -> windows::core::Result<()> {
        let Some(d) = data.as_ref() else { return Ok(()) };
        let text = offers(d, CF_UNICODETEXT.0);
        let ours = offers(d, CF_HDROP.0) || (!text && (offers(d, png_id()) || offers(d, CF_DIB.0)));
        self.copy.set(ours);
        if !really.as_bool() {
            return if ours || text { Ok(()) } else { Err(E_FAIL.into()) };
        }
        if ours {
            let win = Win { hwnd: self.hwnd, edit: edit_of(self.hwnd) };
            take_picture(win, d);
            return Err(HRESULT(S_FALSE.0).into()); // done here
        }
        if why == RECO_DROP {
            // Text from another app may be black on white. Tidied once it has landed.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_TIDY, WPARAM(0), LPARAM(0));
            }
        }
        Ok(())
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetClipboardData(&self, _: *mut CHARRANGE, _: u32, _: OutRef<IDataObject>) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetDragDropEffect(&self, _: BOOL, _: MODIFIERKEYS_FLAGS, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        if self.copy.get() && !effect.is_null() {
            // A "move" would make File Explorer delete the file.
            unsafe { *effect = DROPEFFECT_COPY };
        }
        Ok(())
    }
    fn GetContextMenu(&self, _: RICH_EDIT_GET_CONTEXT_MENU_SEL_TYPE, _: Ref<IOleObject>, _: *mut CHARRANGE, _: *mut HMENU) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

// ---- the window ---------------------------------------------------------------------------------

fn scale_of(hwnd: HWND) -> f32 {
    unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0
}
fn edit_of(hwnd: HWND) -> Edit {
    Edit(unsafe { GetWindow(hwnd, GW_CHILD) }.unwrap_or_default())
}

/// The remembered rectangle, moved and shrunk to fit a screen.
fn fit(x: i32, y: i32, w: i32, h: i32, area: RECT) -> RECT {
    let (w, h) = (w.min(area.right - area.left), h.min(area.bottom - area.top));
    let x = x.clamp(area.left, area.right - w);
    let y = y.clamp(area.top, area.bottom - h);
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// Where to open: where it was, or the bottom right of the screen with the pointer.
fn where_to(place: Option<Place>) -> RECT {
    unsafe {
        let m = match place {
            Some(p) => MonitorFromRect(&RECT { left: p.x, top: p.y, right: p.x + p.w as i32, bottom: p.y + p.h as i32 }, MONITOR_DEFAULTTONEAREST),
            None => {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)
            }
        };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut info);
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let px = |pt: f32| (pt * dx as f32 / 96.0).round() as i32;
        let area = info.rcWork;
        match place {
            Some(p) => fit(p.x, p.y, px(p.w.max(MIN.0)), px(p.h.max(MIN.1)), area),
            None => {
                let (w, h) = (px(SIZE.0), px(SIZE.1));
                fit(area.right - px(24.0) - w, area.bottom - px(24.0) - h, w, h, area)
            }
        }
    }
}

/// Makes the window and the control in it, fills it and shows it. Runs while the app isn't borrowed.
fn create(resume: bool) {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    let Some((open, place, unseen)) = with(|a| (a.note.win.is_some(), a.note.index.place, a.set.hide_from_capture)) else { return };
    if open {
        return;
    }
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        ONCE.call_once(|| {
            let _ = LoadLibraryW(w!("Msftedit.dll"));
            let _ = OleInitialize(None);
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(note_proc),
                hInstance: inst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("PeekabooNote"),
                ..Default::default()
            });
        });
        let r = where_to(place);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("PeekabooNote"),
            w!("Note"),
            WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(inst.into()),
            None,
        ) else {
            return;
        };
        let attr = |a: DWMWINDOWATTRIBUTE, v: u32| {
            let _ = DwmSetWindowAttribute(hwnd, a, &v as *const _ as *const _, 4);
        };
        attr(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        attr(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32);
        attr(DWMWA_BORDER_COLOR, 0x0045_4343);
        if unseen {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }

        let style = WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL) as u32);
        let edit = CreateWindowExW(WINDOW_EX_STYLE(0), w!("RICHEDIT50W"), w!(""), style, 0, 0, 0, 0, Some(hwnd), None, Some(inst.into()), None);
        let Ok(child) = edit else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        let e = Edit(child);
        let _ = SetWindowTheme(child, w!("DarkMode_Explorer"), None);
        let _ = SetWindowSubclass(child, Some(edit_proc), 1, 0);
        e.send(EM_SETBKGNDCOLOR, 0, PAPER.0 as isize);
        e.send(EM_EXLIMITTEXT, 0, 0x7FFF_FFFE);
        e.send(EM_AUTOURLDETECT, (AURL_ENABLEURL | AURL_ENABLEEMAILADDR) as usize, 0);
        let spell = SES_USECTF | SES_CTFALLOWPROOFING;
        e.send(EM_SETEDITSTYLE, spell as usize, spell as isize);
        e.send(EM_SETLANGOPTIONS, 0, e.send(EM_GETLANGOPTIONS, 0, 0) | IMF_SPELLCHECKING as isize);
        let drops: IRichEditOleCallback = Drops { hwnd, copy: Default::default() }.into();
        e.send(EM_SETOLECALLBACK, 0, drops.as_raw() as isize);

        let ready = with(|a| a.note_ready(Win { hwnd, edit: e }, resume));
        if ready != Some(true) {
            let _ = DestroyWindow(hwnd);
            return;
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(child));
        e.repaint();
    }
}

unsafe extern "system" fn note_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // What must work even while the app is busy.
    match msg {
        WM_NCCALCSIZE if w.0 != 0 => return LRESULT(0), // no frame: the picture is the whole window
        WM_ERASEBKGND => return LRESULT(1),
        WM_NCACTIVATE => return DefWindowProcW(hwnd, msg, w, LPARAM(-1)), // don't draw a frame either
        WM_SETFOCUS => {
            let e = edit_of(hwnd);
            e.send(EM_SETOPTIONS, ECOOP_AND as usize, !(ECO_NOHIDESEL as isize));
            let _ = SetFocus(Some(e.0));
            return LRESULT(0);
        }
        WM_GETMINMAXINFO => {
            let s = scale_of(hwnd);
            let info = &mut *(l.0 as *mut MINMAXINFO);
            info.ptMinTrackSize = POINT { x: (MIN.0 * s) as i32, y: (MIN.1 * s) as i32 };
            return LRESULT(0);
        }
        _ => {}
    }
    match with(|a| a.note_message(hwnd, msg, w, l)) {
        Some(Some(r)) => r,
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

/// Keys and clipboard, before Rich Edit sees them.
unsafe extern "system" fn edit_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    let held = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
    let hwnd = GetParent(h).unwrap_or_default();
    let win = Win { hwnd, edit: Edit(h) };
    // Posted, because hiding destroys the control we're inside.
    let act = |what: usize| {
        let _ = PostMessageW(Some(hwnd), WM_ACT, WPARAM(what), LPARAM(0));
    };
    match msg {
        WM_KEYDOWN => {
            let (ctrl, shift) = (held(VK_CONTROL) && !held(VK_MENU), held(VK_SHIFT));
            match VIRTUAL_KEY(w.0 as u16) {
                VK_ESCAPE => act(HIDE),
                VK_W if ctrl => act(HIDE),
                VK_N if ctrl => act(NEW),
                VK_B if ctrl => win.edit.toggle(CFM_BOLD, CFE_BOLD),
                VK_I if ctrl => win.edit.toggle(CFM_ITALIC, CFE_ITALIC),
                VK_U if ctrl => win.edit.toggle(CFM_UNDERLINE, CFE_UNDERLINE),
                VK_V if ctrl => paste(win, shift),
                VK_INSERT if shift && !ctrl => paste(win, false),
                VK_C if ctrl => copy(win, false),
                VK_INSERT if ctrl => copy(win, false),
                VK_X if ctrl => copy(win, true),
                VK_DELETE if shift && !ctrl => copy(win, true),
                _ => return DefSubclassProc(h, msg, w, l),
            }
            return LRESULT(0);
        }
        // The characters those keys also produce.
        WM_CHAR if w.0 == 0x1B => return LRESULT(0),
        WM_CHAR if w.0 < 0x20 && held(VK_CONTROL) && !held(VK_MENU) => {
            if w.0 == 0x1C {
                act(LIST); // Ctrl+\, wherever the keyboard has it
            }
            return LRESULT(0);
        }
        WM_PASTE => {
            paste(win, false);
            return LRESULT(0);
        }
        WM_COPY | WM_CUT => {
            copy(win, msg == WM_CUT);
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(h, Some(edit_proc), 1);
        }
        _ => {}
    }
    DefSubclassProc(h, msg, w, l)
}

// ---- layout, shared by drawing and hit testing ------------------------------------------------------

/// Panel, new, more, close.
fn buttons(w: f32) -> [Rect; 4] {
    let b = |x: f32| rect(x, 6.0, 28.0, 28.0);
    [b(8.0), b(w - 96.0), b(w - 66.0), b(w - 36.0)]
}
fn undo_button(w: f32, h: f32) -> Rect {
    rect(w - 56.0, h - FOOTER + 2.0, 46.0, 20.0)
}
fn text_area(w: f32, h: f32, panel: bool) -> Rect {
    let left = if panel { PANEL } else { 0.0 };
    rect(left + EDGE, HEADER + 2.0, w - left - EDGE * 2.0, h - HEADER - FOOTER - 2.0)
}

/// What part of the window a point is, for Windows.
fn hit(x: f32, y: f32, w: f32, h: f32, panel: bool, undo: bool) -> u32 {
    let corner = EDGE * 2.0;
    let (l, r) = (x < EDGE, x >= w - EDGE);
    let (t, b) = (y < EDGE, y >= h - EDGE);
    let (nl, nr) = (x < corner, x >= w - corner);
    let (nt, nb) = (y < corner, y >= h - corner);
    match () {
        _ if (t && nl) || (l && nt) => HTTOPLEFT,
        _ if (t && nr) || (r && nt) => HTTOPRIGHT,
        _ if (b && nl) || (l && nb) => HTBOTTOMLEFT,
        _ if (b && nr) || (r && nb) => HTBOTTOMRIGHT,
        _ if l => HTLEFT,
        _ if r => HTRIGHT,
        _ if t => HTTOP,
        _ if b => HTBOTTOM,
        _ if buttons(w).iter().any(|r| r.contains((x, y))) => HTCLIENT,
        _ if undo && undo_button(w, h).contains((x, y)) => HTCLIENT,
        _ if panel && x < PANEL && y >= HEADER => HTCLIENT,
        _ if y < HEADER || y >= h - FOOTER => HTCAPTION,
        _ => HTCLIENT,
    }
}

fn day_or_time(unix: f64) -> String {
    let now = sys::now();
    if sys::day(unix) == sys::day(now) {
        sys::clock(unix)
    } else if sys::day(unix) / 10000 == sys::day(now) / 10000 {
        sys::date(unix, w!("d MMM"))
    } else {
        sys::date(unix, w!("d MMM yyyy"))
    }
}

// ---- the app's side ----------------------------------------------------------------------------------

impl App {
    /// Ctrl+Alt+N: opens the note, brings the keyboard to it, or puts it away if it has it.
    pub fn note_toggle(&mut self) {
        match self.note.win {
            Some(win) if unsafe { GetForegroundWindow() } == win.hwnd => self.note_hide(),
            _ => self.note_open(false),
        }
    }

    pub fn note_open(&mut self, resume: bool) {
        self.tip_used("note");
        match self.note.win {
            Some(win) => self.later(move || unsafe {
                let _ = SetForegroundWindow(win.hwnd);
                let _ = SetFocus(Some(win.edit.0));
            }),
            None => self.later(move || create(resume)),
        }
    }

    pub fn note_hide(&mut self) {
        let Some(win) = self.note.win else { return };
        self.note_leave();
        self.note_place(win.hwnd);
        self.note.index.last = self.note.cur;
        self.note.index.left = sys::now();
        self.note.save_index();
        self.note.win = None;
        self.note.cur = None;
        self.note.deleted = None;
        self.cancel(T::NoteSave);
        self.cancel(T::NoteTip);
        SHOWN.fetch_add(1, Ordering::Relaxed);
        READY.lock().unwrap().clear();
        self.later(move || {
            let pane = with(|a| a.panes.remove(&Kind::Note));
            unsafe {
                let _ = DestroyWindow(win.hwnd);
            }
            drop(pane);
            // The window is gone already, so waiting for the disk isn't noticeable,
            // and nothing is lost if Peekaboo is closing.
            settle();
            if LOST.swap(false, Ordering::Relaxed) {
                with(|a| a.notice("Your note couldn't be saved", "The disk may be full.", ""));
            }
        });
    }

    /// Adds a note without opening the window.
    pub fn note_add(&mut self, text: &str) {
        let text: String = text.trim().chars().take(100_000).collect();
        if text.is_empty() {
            return;
        }
        let id = self.note.index.new_id();
        let m = Meta { id, title: title_of(&text), updated: sys::now(), words: words(&text) };
        write_later(Write { path: file(id), data: rtf_from(&text), tell: 0 });
        self.note.recent_title = m.title.clone();
        let shown = if self.privacy.on { String::new() } else { m.title.clone() };
        self.note.index.put(m);
        self.note.save_index();
        self.notice("Note added", &shown, "");
        self.redraw(Kind::Note);
    }

    // -- the open note --

    /// The window exists: gives it a bitmap and a note, and draws it before it is shown.
    fn note_ready(&mut self, win: Win, resume: bool) -> bool {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(win.hwnd, &mut r);
        }
        let Ok(canvas) = Canvas::new(r.right, r.bottom, scale_of(win.hwnd)) else { return false };
        let pane = Pane { hwnd: win.hwnd, canvas, ui: UiState::default(), dirty: true, layered: false, tracking: false };
        self.panes.insert(Kind::Note, pane);
        self.note.win = Some(win);
        self.note_layout();
        let which = self.note.index.choose(sys::now(), resume, self.set.note_starts_new);
        self.note_fill(which);
        self.draw_all();
        true
    }

    /// Puts the text control where the drawing leaves room for it.
    fn note_layout(&mut self) {
        let Some(win) = self.note.win else { return };
        let Some(p) = self.panes.get(&Kind::Note) else { return };
        let s = p.canvas.scale;
        let (w, h) = p.canvas.size_pt();
        let r = text_area(w, h, self.note.index.panel);
        let px = |v: f32| (v * s).round() as i32;
        let (x, y) = (px(r.x), px(r.y));
        unsafe {
            let _ = SetWindowPos(win.edit.0, None, x, y, px(r.right()) - x, px(r.bottom()) - y, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS);
        }
        let side = px(14.0 - EDGE) as isize;
        win.edit.send(EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, side << 16 | side);
    }

    /// Loads a note into the control, or empties it.
    fn note_fill(&mut self, id: Option<u64>) {
        let Some(win) = self.note.win else { return };
        let e = win.edit;
        settle();
        let data = id.and_then(|id| std::fs::read(file(id)).ok());
        if let (Some(id), None) = (id, &data) {
            if !file(id).exists() {
                self.note.index.remove(id); // someone deleted the file
            }
        }
        SHOWN.fetch_add(1, Ordering::Relaxed);
        e.listen(false);
        e.send(WM_SETTEXT, 0, w!("").as_ptr() as isize);
        if let Some(d) = &data {
            e.load(d);
        }
        e.style_all();
        e.send(EM_EMPTYUNDOBUFFER, 0, 0);
        e.select(-1, -1);
        e.send(EM_SCROLLCARET, 0, 0);
        e.listen(true);
        let text = e.text();
        self.note.cur = id.filter(|_| data.is_some());
        self.note.title = title_of(&text);
        self.note.words = words(&text);
        self.note.blank = self.note.title.is_empty();
        self.note.state = State::Saved;
        self.redraw(Kind::Note);
    }

    /// Something was typed. Called for every key, so it only looks at the top of the note.
    fn note_changed(&mut self) {
        let Some(win) = self.note.win else { return };
        let title = title_of(&unlinked(win.edit.range(0, 400)));
        if title != self.note.title {
            let was = pin_line(&self.note.title);
            if !was.is_empty() && self.set.task == was {
                self.set.task = pin_line(&title);
                self.save_soon();
                self.redraw(Kind::Island);
            }
            self.note.title = title;
            self.redraw(Kind::Note);
        }
        let blank = win.edit.send(WM_GETTEXTLENGTH, 0, 0) == 0;
        if self.note.state != State::Changed || self.note.blank != blank {
            self.note.state = State::Changed;
            self.note.blank = blank;
            self.redraw(Kind::Note);
        }
        self.after(T::NoteSave, 0.8);
    }

    pub fn note_save(&mut self) {
        let Some(win) = self.note.win else { return };
        if !matches!(self.note.state, State::Changed | State::Failed) {
            return;
        }
        self.cancel(T::NoteSave);
        let text = win.edit.text();
        let title = title_of(&text);
        self.note.words = words(&text);
        self.note.blank = title.is_empty();
        self.redraw(Kind::Note);
        if title.is_empty() {
            return; // nothing to save. An older version stays until the note is left, in case of an undo
        }
        let id = self.note.cur.unwrap_or_else(|| self.note.index.new_id());
        self.note.cur = Some(id);
        self.note.title = title.clone();
        self.note.recent_title = title.clone();
        self.note.index.put(Meta { id, title, updated: sys::now(), words: self.note.words });
        self.note.state = State::Writing;
        write_later(Write { path: file(id), data: win.edit.rtf(0), tell: win.hwnd.0 as isize });
        self.note.save_index();
    }

    /// Before showing another note or closing: saves this one, or drops it if it was emptied.
    fn note_leave(&mut self) {
        self.note_save();
        if self.note.state == State::Changed {
            if let Some(id) = self.note.cur.take() {
                move_file(id, true);
                self.note.index.remove(id);
                self.note.recent_title = self.note.index.newest_title();
            }
            self.note.state = State::Saved;
        }
    }

    fn note_switch(&mut self, id: Option<u64>) {
        if id.is_some() && id == self.note.cur {
            return;
        }
        self.note_leave();
        self.note_fill(id);
        self.note.save_index();
    }

    fn note_delete(&mut self, id: u64) {
        let open = self.note.cur == Some(id);
        if open {
            self.note_save(); // so undo brings back the last word too
        }
        if !move_file(id, true) && file(id).exists() {
            self.notice("Couldn't delete the note", "Another app may be using it.", "");
            return;
        }
        if let Some(m) = self.note.index.remove(id) {
            self.note.deleted = Some((m, sys::now() + UNDO_FOR));
        }
        self.note.recent_title = self.note.index.newest_title();
        if open {
            self.note.cur = None;
            self.note_fill(None);
        }
        self.note.save_index();
        self.redraw(Kind::Note);
    }

    fn note_undelete(&mut self) {
        let Some((m, _)) = self.note.deleted.take() else { return };
        let id = m.id;
        if move_file(id, false) {
            self.note.index.put(m);
            self.note.recent_title = self.note.index.newest_title();
            self.note_switch(Some(id));
        }
        self.redraw(Kind::Note);
    }

    fn note_panel(&mut self) {
        self.note.index.panel = !self.note.index.panel;
        self.note_layout();
        self.note.save_index();
        self.redraw(Kind::Note);
    }

    fn note_place(&mut self, hwnd: HWND) {
        let mut r = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut r) }.is_ok() {
            let s = scale_of(hwnd);
            let (w, h) = ((r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s);
            self.note.index.place = Some(Place { x: r.left, y: r.top, w, h });
        }
    }

    fn note_pin(&mut self) {
        let line = pin_line(&self.note.title);
        self.set.task = if self.set.task == line { String::new() } else { line };
        self.save_soon();
        self.redraw(Kind::Island);
    }

    fn note_more(&mut self) {
        let mut m = Vec::new();
        let line = pin_line(&self.note.title);
        if !line.is_empty() {
            let pinned = self.set.task == line;
            m.push(item(if pinned { "Unpin first line from the island" } else { "Pin first line in the island" }, |a| a.note_pin()));
            m.push(MenuItem::Line);
        }
        m.push(item("Open notes folder", |_| {
            std::thread::spawn(|| {
                let _com = sys::Com::sta();
                let _ = std::fs::create_dir_all(folder());
                sys::open(&folder().to_string_lossy());
            });
        }));
        m.push(item("Note settings", |a| a.open_settings(5)));
        if !self.note.title.is_empty() {
            m.push(MenuItem::Line);
            m.push(item("Delete note", |a| {
                a.note_save();
                if let Some(id) = a.note.cur {
                    a.note_delete(id);
                }
            }));
        }
        self.menu(m);
    }

    /// Right-click in the text.
    fn note_context(&mut self, win: Win) {
        let e = win.edit;
        e.send(EM_SETOPTIONS, ECOOP_OR as usize, ECO_NOHIDESEL as isize); // keep it visible behind the menu
        let (from, to) = e.selection();
        // Run once the app is free again: they talk to the clipboard.
        let go = |label: &str, f: fn(Win)| item(label, move |a: &mut App| a.later(move || f(win)));
        let mut m = Vec::new();
        if e.send(EM_CANUNDO, 0, 0) != 0 {
            m.extend([go("Undo", |w| _ = w.edit.send(EM_UNDO, 0, 0)), MenuItem::Line]);
        }
        if from != to {
            m.extend([go("Cut", |w| copy(w, true)), go("Copy", |w| copy(w, false))]);
        }
        m.extend([go("Paste", |w| paste(w, false)), go("Paste as plain text", |w| paste(w, true)), MenuItem::Line]);
        m.push(go("Select all", |w| w.edit.select(0, -1)));
        self.menu(m);
    }

    fn note_insert_picture(&mut self, pic: &Pic) {
        let Some(win) = self.note.win else { return };
        let e = win.edit;
        e.as_one(|| {
            let at = e.selection().0;
            // Pictures get a line of their own.
            if at > 0 && !e.range(at - 1, at).ends_with('\r') {
                e.put("\r");
            }
            e.put_picture(pic);
            e.put("\r");
            let end = e.selection().1;
            e.select(at, end);
            e.style(SCF_SELECTION);
            e.select(end, end);
        });
        e.send(EM_SCROLLCARET, 0, 0);
        e.repaint();
        self.note_changed(); // the control's own news can't reach us from here
    }

    /// Called first for every message of the note window.
    pub fn note_message(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let done = Some(LRESULT(0));
        let win = self.note.win.filter(|x| x.hwnd == hwnd)?;
        let p = self.panes.get_mut(&Kind::Note)?;
        let s = p.canvas.scale;
        let (lx, ly) = (l.0 as i16 as i32, (l.0 >> 16) as i16 as i32);
        let at = Some((lx as f32 / s, ly as f32 / s));
        match msg {
            WM_PAINT => unsafe {
                let mut ps = PAINTSTRUCT::default();
                p.canvas.blit(BeginPaint(hwnd, &mut ps));
                let _ = EndPaint(hwnd, &ps);
            },
            WM_SIZE if w.0 as u32 != SIZE_MINIMIZED => {
                if let Ok(c) = Canvas::new(lx.max(1), ly.max(1), scale_of(hwnd)) {
                    p.canvas = c;
                    p.dirty = true;
                    self.note_layout();
                    self.draw_all(); // at once, as Windows runs its own loop while resizing
                }
            }
            WM_DPICHANGED => {
                let r = unsafe { *(l.0 as *const RECT) };
                self.later(move || unsafe {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                    let mut c = RECT::default();
                    let _ = GetClientRect(hwnd, &mut c);
                    let _ = SendMessageW(hwnd, WM_SIZE, None, Some(LPARAM((c.bottom << 16 | c.right) as isize)));
                });
            }
            WM_NCHITTEST => {
                let mut pt = POINT { x: lx, y: ly };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let (w, h) = p.canvas.size_pt();
                let undo = self.note.undo_left().is_some();
                return Some(LRESULT(hit(pt.x as f32 / s, pt.y as f32 / s, w, h, self.note.index.panel, undo) as isize));
            }
            WM_ENTERSIZEMOVE => self.set_modal(true),
            WM_EXITSIZEMOVE => {
                self.set_modal(false);
                self.note_place(hwnd);
                self.note.save_index();
            }

            WM_MOUSEMOVE => {
                if !p.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    p.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
                }
                if p.ui.moved(at) {
                    p.dirty = true;
                }
            }
            WM_MOUSELEAVE => {
                p.tracking = false;
                p.ui.moved(None);
                p.dirty = true;
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                p.ui.moved(at);
                p.ui.down();
                p.dirty = true;
                unsafe { SetCapture(hwnd) };
            }
            WM_LBUTTONUP => {
                p.ui.moved(at);
                p.ui.up();
                p.dirty = true;
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            WM_RBUTTONUP => {
                p.ui.moved(at);
                p.ui.right();
                p.dirty = true;
            }
            WM_MOUSEWHEEL => {
                p.ui.wheel(0.0, (w.0 >> 16) as i16 as f32 / 120.0 * 60.0);
                p.dirty = true;
            }

            WM_COMMAND if l.0 == win.edit.0 .0 as isize && (w.0 >> 16) as u32 == EN_CHANGE => self.note_changed(),
            WM_NOTIFY => {
                let head = unsafe { &*(l.0 as *const NMHDR) };
                if head.hwndFrom != win.edit.0 || head.code != EN_LINK {
                    return None;
                }
                let link = unsafe { std::ptr::read_unaligned(l.0 as *const ENLINK) };
                let (from, to) = win.edit.selection();
                if link.msg != WM_LBUTTONUP || from != to {
                    return done;
                }
                let r = link.chrg;
                let url = link_target(&win.edit.range(r.cpMin, r.cpMax));
                std::thread::spawn(move || {
                    let _com = sys::Com::sta();
                    sys::open_link(&url);
                });
            }
            WM_CONTEXTMENU if w.0 == win.edit.0 .0 as usize => self.note_context(win),

            WM_ACT => match w.0 {
                HIDE => self.note_hide(),
                NEW => self.note_switch(None),
                LIST => self.note_panel(),
                _ => {}
            },
            WM_PICTURE => {
                let ready = std::mem::take(&mut *READY.lock().unwrap());
                for (note, pic) in ready {
                    if note == SHOWN.load(Ordering::Relaxed) {
                        self.note_insert_picture(&pic);
                    }
                }
            }
            WM_TIDY => {
                let doc = win.edit.doc();
                const SUSPEND: i32 = -9999995;
                const RESUME: i32 = -9999994;
                if let Some(d) = &doc {
                    let _ = unsafe { d.Undo(SUSPEND) }; // so one undo takes the drop back
                }
                win.edit.style_all();
                if let Some(d) = &doc {
                    let _ = unsafe { d.Undo(RESUME) };
                }
                self.note_changed();
            }
            WM_SAVED if self.note.state == State::Writing => {
                if w.0 != 0 {
                    self.note.state = State::Saved;
                } else {
                    self.note.state = State::Failed;
                    self.after(T::NoteSave, 5.0);
                }
                self.redraw(Kind::Note);
            }

            WM_CLOSE => self.note_hide(),
            WM_QUERYENDSESSION => {
                self.note_save();
                settle();
                return Some(LRESULT(1));
            }
            _ => return None,
        }
        done
    }

    // -- drawing --

    pub fn note_draw(&mut self, ui: &mut Ui, w: f32, h: f32) {
        let panel = self.note.index.panel;
        let left = if panel { PANEL } else { 0.0 };
        let [b_list, b_new, b_more, b_close] = buttons(w);

        // Header. Its buttons say what they do where the title is: a label below would be
        // hidden by the text control.
        let mut hint = "";
        let mut tool = |ui: &mut Ui, name: Id, r: Rect, glyph: char, size: f32, tip: &'static str| {
            let resp = ui.round_base(name, r, false);
            ui.g.icon(glyph, r.cx(), r.cy(), size, if resp.hover { ink::PRIMARY } else { ink::SECONDARY });
            if resp.hover {
                hint = tip;
            }
            resp.clicked
        };
        let list = tool(ui, id("note-list", 0), b_list, icons::PANEL, 14.0, "Your notes (Ctrl+\\)");
        let new = tool(ui, id("note-new", 0), b_new, icons::PLUS, 13.0, "New note (Ctrl+N)");
        let more = tool(ui, id("note-more", 0), b_more, icons::MORE, 14.0, "More");
        let close = tool(ui, id("note-close", 0), b_close, icons::CLOSE, 11.0, "Close (Esc)");
        let title = match hint {
            "" if self.note.title.is_empty() => "New note",
            "" => &self.note.title,
            h => h,
        };
        let tint = if hint.is_empty() { ink::TERTIARY } else { ink::SECONDARY };
        ui.g.text(title, rect(b_list.right() + 6.0, 0.0, b_new.x - b_list.right() - 14.0, HEADER), font(12.0, 600), tint, Align::Left);

        // The list of notes.
        let mut open = None;
        let mut menu = None;
        if panel {
            let r = rect(0.0, HEADER, PANEL, h - HEADER);
            ui.g.fill(r, Color::white(0.03));
            ui.g.fill(rect(PANEL - 1.0, HEADER, 1.0, r.h), ink::HAIRLINE);
            let notes = &self.note.index.notes;
            if self.privacy.on || notes.is_empty() {
                let say = if self.privacy.on { "Hidden while privacy is on" } else { "Your notes will be listed here" };
                ui.g.paragraph(say, rect(12.0, HEADER + 12.0, PANEL - 24.0, 60.0), font(11.0, 400), ink::TERTIARY, Align::Left);
            } else {
                let cur = self.note.cur;
                ui.scroll(id("note-rows", 0), rect(0.0, HEADER, PANEL - 1.0, h - HEADER), false, |ui, seen| {
                    for (i, n) in notes.iter().enumerate() {
                        let row = rect(6.0, 4.0 + i as f32 * ROW, PANEL - 13.0, ROW - 2.0);
                        if row.bottom() < seen.y || row.y > seen.bottom() {
                            continue;
                        }
                        let resp = ui.zone(id("note-row", n.id as usize), row);
                        let fill = if cur == Some(n.id) { ink::SELECTED.alpha(0.8) } else { ink::FILL };
                        if cur == Some(n.id) || resp.hover {
                            ui.g.fill_round(row, 7.0, fill);
                        }
                        let t = row.inset(9.0, 0.0);
                        ui.g.text(if n.title.is_empty() { "Untitled" } else { &n.title }, rect(t.x, t.y + 4.0, t.w, 17.0), font(12.0, 600), ink::PRIMARY, Align::Left);
                        ui.g.text(&day_or_time(n.updated), rect(t.x, t.y + 21.0, t.w, 14.0), font(10.5, 400), ink::TERTIARY, Align::Left);
                        if resp.clicked {
                            open = Some(n.id);
                        }
                        if resp.context {
                            menu = Some(n.id);
                        }
                    }
                    notes.len() as f32 * ROW + 8.0
                });
            }
        }

        // Footer.
        let line = rect(left + 14.0, h - FOOTER, w - left - 28.0, FOOTER - 4.0);
        let small = font(11.0, 400);
        let mut undo = false;
        if let Some(secs) = self.note.undo_left() {
            ui.wake_in(secs as f32 + 0.05);
            ui.g.text("Note deleted", line, small, ink::SECONDARY, Align::Left);
            let r = undo_button(w, h);
            let resp = ui.zone(id("note-undo", 0), r);
            ui.g.capsule(r, if resp.hover { ink::FILL_HOVER } else { ink::FILL });
            ui.g.text("Undo", r, font(11.0, 600), ink::PRIMARY, Align::Center);
            undo = resp.clicked;
        } else {
            self.note.deleted = None;
            let say = match self.note.state {
                _ if self.note.blank => "Type, or paste a picture",
                State::Saved => "Saved",
                State::Failed => "Couldn't save. Trying again soon.",
                _ => "Saving…",
            };
            ui.g.text(say, line, small, ink::TERTIARY, Align::Left);
            let count = match self.note.words {
                0 => String::new(),
                1 => "1 word".into(),
                n => format!("{n} words"),
            };
            if !self.note.blank && self.note.state != State::Failed {
                ui.g.text(&count, line, small, ink::TERTIARY, Align::Right);
            }
        }

        // Acting last, and only once this window is back in its place.
        let mut act = |yes: bool, f: fn(&mut App)| {
            if yes {
                self.later(move || _ = with(f));
            }
        };
        act(list, App::note_panel);
        act(new, |a| a.note_switch(None));
        act(more, App::note_more);
        act(undo, App::note_undelete);
        act(close, App::note_hide);
        if let Some(id) = open {
            self.later(move || _ = with(|a| a.note_switch(Some(id))));
        }
        if let Some(id) = menu {
            self.menu(vec![item("Delete note", move |a| a.note_delete(id))]);
        }
    }
}

/// The address behind a link in the text.
fn link_target(text: &str) -> String {
    let url = text.trim();
    match url {
        _ if url.contains("://") || url.starts_with("mailto:") => url.into(),
        _ if url.contains('@') => format!("mailto:{url}"),
        _ => format!("https://{url}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A text control nobody sees.
    fn control() -> Edit {
        unsafe {
            let _ = OleInitialize(None);
            let _ = LoadLibraryW(w!("Msftedit.dll"));
            let style = WS_POPUP | WINDOW_STYLE(ES_MULTILINE as u32);
            let e = Edit(CreateWindowExW(WINDOW_EX_STYLE(0), w!("RICHEDIT50W"), w!(""), style, 0, 0, 400, 300, None, None, None, None).unwrap());
            let drops: IRichEditOleCallback = Drops { hwnd: HWND::default(), copy: Default::default() }.into();
            e.send(EM_SETOLECALLBACK, 0, drops.as_raw() as isize);
            e.send(EM_EXLIMITTEXT, 0, 0x7FFF_FFFE);
            e.style_all();
            e
        }
    }

    fn photo(w: u32, h: u32, noisy: bool) -> Pixels {
        let mut seed = 1u32;
        let px = (0..w * h).flat_map(|i| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = if noisy { (seed >> 24) as u8 } else { 0 };
            [(i % w) as u8 ^ n, (i / w) as u8 ^ n, 120 ^ n, 255]
        });
        Pixels { w, h, px: px.collect() }
    }

    #[test]
    fn a_note_comes_back_as_it_was() {
        let e = control();
        e.put("Plan é中😀 {a}\\b\rBold here\r");
        e.select(e.text().encode_utf16().count() as i32 - 10, -1);
        e.toggle(CFM_BOLD, CFE_BOLD);
        e.select(-1, -1);
        e.put_picture(&prepare(&photo(300, 200, false), 1.0).unwrap());
        let (text, file) = (e.text(), e.rtf(0));
        assert!(text.contains(PICTURE) && find(&file, b"\\pngblip").is_some());
        assert!(find(&file, INK_RTF).is_none() && find(&file, BLACK_RTF).is_some());

        let again = control();
        again.load(&file);
        again.style_all();
        assert_eq!(again.text().trim_end(), text.trim_end());
        again.select(20, 22);
        let mut c = CHARFORMAT2W::default();
        c.Base.cbSize = size_of::<CHARFORMAT2W>() as u32;
        again.send(EM_GETCHARFORMAT, SCF_SELECTION as usize, &mut c as *mut _ as isize);
        assert!(c.Base.dwEffects.contains(CFE_BOLD));
        assert_eq!(c.Base.crTextColor, INK);
    }

    #[test]
    fn photos_are_saved_too() {
        let _com = sys::Com::sta();
        let p = photo(900, 600, true);
        let pic = prepare(&p, 1.25).unwrap();
        assert!(pic.data.starts_with(&[0xFF, 0xD8]), "a noisy picture should become a JPEG");
        assert_eq!(pic.w, 340 * 15);
        let e = control();
        e.put_picture(&pic);
        let back = Pixels::decode(&rtf_picture(&e.rtf(0)).unwrap(), 0).unwrap();
        assert_eq!((back.w, back.h), (900, 600));
    }

    #[test]
    fn plain_text_becomes_rtf_and_back() {
        let text = "One {two} \\three\n\tcafé 中 😀\nend";
        assert_eq!(text_of(&rtf_from(text)).trim_end(), text.replace('\n', "\r"));
        text_of(b"}}{\\"); // broken files don't matter
    }

    #[test]
    fn titles_and_words() {
        assert_eq!(title_of("\r  \r Hello there \rmore"), "Hello there");
        assert_eq!(title_of("\u{FFFC}\r"), "Picture");
        assert_eq!(title_of(" \r\n"), "");
        assert_eq!(words("one, two - three\r\u{FFFC}four"), 4);
        assert_eq!(unlinked("see HYPERLINK \"https://a.b\"this page".into()), "see this page");
        assert!(pin_line(&"long ".repeat(30)).chars().count() <= 60);
    }

    #[test]
    fn links_get_an_address() {
        assert_eq!(link_target("https://a.b/c?d=1"), "https://a.b/c?d=1");
        assert_eq!(link_target("www.a.b"), "https://www.a.b");
        assert_eq!(link_target("me@a.b"), "mailto:me@a.b");
        assert_eq!(link_target("file://c:/x.exe"), "file://c:/x.exe"); // which open_link refuses
    }

    #[test]
    fn clipboard_bitmaps_decode() {
        let _com = sys::Com::sta();
        let p = photo(31, 17, false);
        let back = Pixels::decode(&bmp_file(&p.to_dib()).unwrap(), 0).unwrap();
        assert_eq!((back.w, back.h), (31, 17));
        assert_eq!(back.px[..3], p.px[..3]);
        assert!(bmp_file(&[1, 2, 3]).is_none());
    }

    #[test]
    fn which_note_opens() {
        let note = |id, updated| Meta { id, title: String::new(), updated, words: 1 };
        let mut i = Index { last: Some(1), left: 1000.0, ..Default::default() };
        i.put(note(1, 10.0));
        i.put(note(2, 20.0));
        assert_eq!(i.notes[0].id, 2);
        assert_eq!(i.choose(1100.0, false, true), Some(1)); // back soon
        assert_eq!(i.choose(2000.0, false, true), None); // been away
        assert_eq!(i.choose(2000.0, true, true), Some(1)); // asked to resume
        assert_eq!(i.choose(2000.0, false, false), Some(1)); // setting off
        i.last = None;
        assert_eq!(i.choose(1100.0, false, true), None); // an empty one stays empty
        assert_eq!(i.choose(1100.0, false, false), Some(2));
        assert_eq!(i.remove(2).map(|n| n.id), Some(2));
        assert!(!i.has(2));
    }

    #[test]
    fn a_lost_list_is_rebuilt() {
        let dir = std::env::temp_dir().join(format!("peekaboo-note-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.json"), "{ broken").unwrap();
        std::fs::write(dir.join("42.rtf"), rtf_from("Found again\nmore")).unwrap();
        std::fs::write(dir.join("other.rtf"), "x").unwrap();
        let i = read_index(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(i.notes.len(), 1);
        assert_eq!((i.notes[0].id, i.notes[0].title.as_str(), i.notes[0].words), (42, "Found again", 3));
    }

    #[test]
    fn stays_on_a_screen() {
        let area = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        assert_eq!(fit(5000, -300, 400, 300, area), RECT { left: 1520, top: 0, right: 1920, bottom: 300 });
        assert_eq!(fit(100, 100, 4000, 3000, area), area);
    }

    #[test]
    fn edges_resize_and_the_header_drags() {
        let at = |x, y| hit(x, y, 380.0, 300.0, true, false);
        assert_eq!(at(1.0, 150.0), HTLEFT);
        assert_eq!(at(379.0, 299.0), HTBOTTOMRIGHT);
        assert_eq!(at(150.0, 20.0), HTCAPTION);
        assert_eq!(at(buttons(380.0)[3].cx(), 20.0), HTCLIENT);
        assert_eq!(at(60.0, 290.0), HTCLIENT); // the list
        assert_eq!(at(250.0, 285.0), HTCAPTION);
        let u = undo_button(380.0, 300.0);
        assert_eq!(hit(u.cx(), u.cy(), 380.0, 300.0, false, true), HTCLIENT);
    }
}
