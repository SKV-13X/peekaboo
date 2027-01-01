//! The clipboard window: your copies on the left, the chosen one in full on the right, and
//! what you can do with it along the bottom. Hover to look, click to copy. Or type to
//! search, Up and Down to choose, Enter to paste.
//!
//! Everything it needs is in `View`, which goes away with the window.

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MonitorFromWindow, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, PROCESS_QUERY_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{item, post, with, App, Ev, Kind, MenuItem, T};
use crate::clipboard::*;
use crate::gfx::*;
use crate::icons;
use crate::images::Images;
use crate::pixels::Pixels;
use crate::sys;
use crate::ui::*;

const W: f32 = 780.0;
const H: f32 = 500.0;
/// Room round the card for its shadow.
const EDGE: f32 = 20.0;
const TOP: f32 = 95.0;
const FOOT: f32 = 48.0;
const LIST_W: f32 = 312.0;
const BODY_H: f32 = H - FOOT - TOP;
const ROW: f32 = 48.0;
const GLOBE: char = '\u{E774}';
const BOARD: char = '\u{F0E3}';

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Pinned,
    Only(ClipKind),
}

const FILTERS: [(&str, Filter); 7] = [
    ("All", Filter::All),
    ("Text", Filter::Only(ClipKind::Text)),
    ("Links", Filter::Only(ClipKind::Link)),
    ("Images", Filter::Only(ClipKind::Image)),
    ("Files", Filter::Only(ClipKind::File)),
    ("Colours", Filter::Only(ClipKind::Colour)),
    ("Pinned", Filter::Pinned),
];

/// What the open window shows.
pub struct View {
    query: String,
    filter: Filter,
    /// The chosen row.
    sel: usize,
    rows: Vec<Row>,
    /// Group names and where they go.
    heads: Vec<(f32, String)>,
    length: f32,
    /// Goes up with every new search, so each starts at the top.
    list: usize,
    shown: Option<Shown>,
    pages: Vec<(String, Visit)>,
    /// A picture is being read for this clip.
    loading: Option<u64>,
    /// The window to go back to, and what to call it when we can paste there.
    back: isize,
    into: Option<Target>,
    /// The last clip deleted, until the window closes, so Ctrl+Z can bring it back.
    pub deleted: Option<Clip>,
    toast: Option<(&'static str, Instant)>,
    /// Something was copied: say so for a moment, then close.
    leaving: bool,
    /// The row the pointer is resting on, and where the pointer was when it last chose one.
    rest: Option<(u64, Instant)>,
    pointer: (i32, i32),
    typed: Instant,
}

struct Row {
    id: u64,
    at: usize,
    y: f32,
}

struct Target {
    name: String,
    /// It runs as administrator, so Windows won't let us press keys for you there.
    locked: bool,
}

/// The chosen clip, ready to draw.
struct Shown {
    id: u64,
    since: Instant,
    /// Long text is laid out in pieces, only the ones in view.
    parts: Vec<Part>,
    code: bool,
    words: usize,
    picture: Option<Bmp>,
    files: Vec<FileInfo>,
}

struct Part {
    range: Range<usize>,
    /// Zero until it has been drawn once.
    h: f32,
}

/// What came of looking at a link.
enum Visit {
    Loading,
    Nothing,
    Page { title: String, text: String, image: Option<Bmp> },
}

/// What a click asks for. Carried out after the frame is drawn.
enum Act {
    Select(usize),
    Copy(u64),
    Value(String),
    Paste(u64),
    Pin(u64),
    Delete(u64),
    Undo,
    Filter(Filter),
    ClearSearch,
    Menu(u64),
    More,
    Open(u64),
    Reveal(u64),
    Load(String),
    Settings,
    Move,
}

// ---- opening, closing and choosing ----------------------------------------------------

impl App {
    /// Ctrl+Alt+V: opens the window, or puts it away.
    pub fn clip_toggle(&mut self) {
        if self.clip.view.is_some() {
            return self.clip_close(true);
        }
        self.clip_open(unsafe { GetForegroundWindow() });
    }

    /// Opens over `before`, which is where a paste will go.
    pub fn clip_open(&mut self, before: HWND) {
        self.tip_used("clipboard");
        self.prune_clips();
        if !self.pane_open(Kind::Clip, W + EDGE * 2.0, H + EDGE * 2.0, "Clipboard") {
            return;
        }
        let into = self.clip_target(before);
        self.clip.copied = None;
        self.clip.view = Some(Box::new(View::new(before.0 as isize, into)));
        self.clip.refilter(None);
        self.clip_place();
        self.pane_show(Kind::Clip, true);
        self.redraw(Kind::Clip);
    }

    /// Goes back to where it was last dragged to, if that's on the same screen.
    fn clip_place(&mut self) {
        let Some(hwnd) = self.panes.get(&Kind::Clip).map(|p| p.hwnd) else { return };
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut r);
            self.clip.placed = (r.left, r.top);
            let Some((x, y)) = self.clip.dropped else { return };
            let middle = POINT { x: x + (r.right - r.left) / 2, y: y + (r.bottom - r.top) / 2 };
            if MonitorFromPoint(middle, MONITOR_DEFAULTTONULL) == MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) {
                let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                self.clip.placed = (x, y);
            }
        }
    }

    /// `back` returns the keyboard to the window you came from.
    fn clip_close(&mut self, back: bool) {
        let Some(v) = self.clip.view.take() else { return };
        if let Some(d) = &v.deleted {
            self.clip.forget(d);
        }
        self.clip.copied = None;
        self.cancel(T::Copied);
        self.images.trim();
        let to = v.back;
        self.later(move || {
            if back && to != 0 {
                // While we are still in front, Windows lets us choose who is next.
                unsafe {
                    let _ = SetForegroundWindow(HWND(to as *mut _));
                }
            }
            with(|a| {
                if let Some(p) = a.panes.get(&Kind::Clip) {
                    let mut r = RECT::default();
                    if unsafe { GetWindowRect(p.hwnd, &mut r) }.is_ok() && (r.left, r.top) != a.clip.placed {
                        a.clip.dropped = Some((r.left, r.top));
                    }
                }
                a.pane_close(Kind::Clip);
            });
        });
    }

    /// Another window took the keyboard. A click elsewhere puts the window away; our own menus don't.
    pub fn clip_deactivated(&mut self) {
        if !self.modal {
            self.clip_close(false);
        }
    }

    /// The list changed.
    pub fn clip_refresh(&mut self) {
        let keep = self.clip.chosen().map(|c| c.id);
        self.clip.refilter(keep);
        self.redraw(Kind::Clip);
    }

    /// The search or the filter changed: start again from the top.
    fn clip_search(&mut self, change: impl FnOnce(&mut View)) {
        let Some(v) = self.clip.view.as_mut() else { return };
        change(v);
        v.typed = Instant::now();
        v.sel = 0;
        v.list += 1;
        v.keys_took_over();
        self.clip.refilter(None);
        self.redraw(Kind::Clip);
    }

    pub fn clip_typed(&mut self, s: &str) {
        let line = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
        let line: String = line.chars().filter(|c| !c.is_control()).take(200).collect();
        self.clip_search(|v| v.query.push_str(&line));
    }

    /// Typing anywhere in the window searches.
    pub fn clip_char(&mut self, c: char) {
        let empty = self.clip.view.as_ref().map_or(true, |v| v.query.is_empty());
        if !c.is_control() && !(c == ' ' && empty) {
            self.clip_search(|v| v.query.push(c));
        }
    }

    pub fn clip_key(&mut self, vk: u16, ctrl: bool, shift: bool) -> bool {
        // AltGr counts as Ctrl and Alt together, and types letters.
        let ctrl = ctrl && unsafe { GetKeyState(VK_MENU.0 as i32) } >= 0;
        let Some(v) = self.clip.view.as_mut() else { return false };
        let (sel, last) = (v.sel, v.rows.len().saturating_sub(1));
        let chosen = v.rows.get(sel).map(|r| r.id);
        let page = (BODY_H / (ROW + 2.0)) as usize - 1;
        match VIRTUAL_KEY(vk) {
            VK_ESCAPE if !v.query.is_empty() => self.clip_search(|v| v.query.clear()),
            VK_ESCAPE => self.clip_close(true),
            VK_UP => self.clip_choose(sel.saturating_sub(1)),
            VK_DOWN => self.clip_choose((sel + 1).min(last)),
            VK_PRIOR => self.clip_choose(sel.saturating_sub(page)),
            VK_NEXT => self.clip_choose((sel + page).min(last)),
            VK_HOME => self.clip_choose(0),
            VK_END => self.clip_choose(last),
            VK_TAB => {
                let n = FILTERS.len();
                let at = FILTERS.iter().position(|f| f.1 == v.filter).unwrap_or(0);
                let next = FILTERS[(at + if shift { n - 1 } else { 1 }) % n].1;
                self.clip_search(|v| v.filter = next);
            }
            VK_BACK if !v.query.is_empty() => self.clip_search(|v| {
                if ctrl {
                    let kept = v.query.trim_end();
                    let at = kept.rfind(char::is_whitespace).map_or(0, |i| i + kept[i..].chars().next().map_or(1, char::len_utf8));
                    v.query.truncate(at);
                } else {
                    v.query.pop();
                }
            }),
            VK_BACK => {}
            VK_RETURN => {
                if let Some(id) = chosen {
                    if ctrl {
                        self.clip_copy(id);
                    } else {
                        self.clip_paste(id, shift);
                    }
                }
            }
            VK_DELETE => chosen.into_iter().for_each(|id| self.clip_delete(id)),
            VK_C if ctrl => chosen.into_iter().for_each(|id| self.clip_copy(id)),
            VK_P if ctrl => chosen.into_iter().for_each(|id| self.clip_pin(id)),
            VK_Z if ctrl => self.clip_undo(),
            VK_V if ctrl => {
                std::thread::spawn(|| text_now().into_iter().for_each(|t| tell(News::Typed(t))));
            }
            k if ctrl && (VK_1.0..=VK_9.0).contains(&k.0) || ctrl && (VK_NUMPAD1.0..=VK_NUMPAD9.0).contains(&k.0) => {
                let n = if k.0 >= VK_NUMPAD1.0 { k.0 - VK_NUMPAD1.0 } else { k.0 - VK_1.0 };
                if let Some(id) = v.rows.get(n as usize).map(|r| r.id) {
                    self.clip_paste(id, false);
                }
            }
            _ => return false,
        }
        true
    }

    fn clip_choose(&mut self, i: usize) {
        if let Some(v) = self.clip.view.as_mut() {
            v.keys_took_over();
            v.sel = i;
        }
        self.clip.show();
        self.clip_scroll();
        self.redraw(Kind::Clip);
    }

    /// Brings the chosen row into view.
    fn clip_scroll(&mut self) {
        let Some(v) = self.clip.view.as_deref() else { return };
        let Some(r) = v.rows.get(v.sel) else { return };
        // With its group's name, when it's the first of the group.
        let head = v.heads.iter().map(|h| h.0).find(|y| (0.0..ROW).contains(&(r.y - y)));
        let (top, bottom, list) = (head.unwrap_or(r.y) - 8.0, r.y + ROW + 8.0, v.list_id());
        let Some(p) = self.panes.get_mut(&Kind::Clip) else { return };
        let (at, max) = p.ui.scroll_range(list);
        let to = if top < at { top } else { at.max(bottom - BODY_H) };
        p.ui.scroll_to(list, to.clamp(0.0, max));
    }

    // -- doing things with a clip --

    fn clip_touch(&mut self, id: u64) {
        if let Some(c) = self.clip.get_mut(id) {
            c.at = sys::now();
            self.clip.save();
        }
    }

    fn clip_copy(&mut self, id: u64) {
        let Some(c) = self.clip.get(id) else { return };
        let what = put_for(c, false);
        // What is there already may have formatting we didn't keep, so leave it alone.
        if !self.clip.still_there(id) {
            std::thread::spawn(move || {
                if !put(&what) {
                    tell(News::Busy);
                }
            });
        }
        self.clip_touch(id);
        self.clip.copied = Some(id);
        if let Some(v) = self.clip.view.as_mut() {
            v.toast = Some(("Copied", Instant::now()));
            v.leaving = true;
        }
        // Long enough to read, and to notice a double click.
        self.after(T::Copied, unsafe { GetDoubleClickTime() } as f32 / 1000.0 + 0.05);
        self.redraw(Kind::Clip);
    }

    /// Puts the clip on the clipboard, goes back to the app you came from and presses Ctrl+V there.
    fn clip_paste(&mut self, id: u64, plain: bool) {
        let Some(c) = self.clip.get(id) else { return };
        let what = put_for(c, plain);
        let ready = !plain && self.clip.still_there(id);
        let Some((to, into)) = self.clip.view.as_mut().map(|v| (v.back, v.into.take())) else { return };
        self.clip_touch(id);
        self.clip_close(true);
        let press = into.as_ref().is_some_and(|t| !t.locked);
        if !press {
            let why = match into {
                Some(t) => format!("Press Ctrl+V to paste. {} runs as administrator, so Peekaboo can't do it for you.", t.name),
                None => "Press Ctrl+V where you want it.".into(),
            };
            self.notice("Copied", &why, "clipboard");
        }
        std::thread::spawn(move || {
            if !ready && !put(&what) {
                tell(News::Busy);
            } else if press {
                press_paste(to);
            }
        });
    }

    fn clip_pin(&mut self, id: u64) {
        if let Some(c) = self.clip.get_mut(id) {
            c.pinned = !c.pinned;
            self.clip.save();
            self.clip_refresh();
            self.later(|| {
                with(|a| {
                    a.clip_scroll();
                    a.redraw(Kind::Clip);
                });
            });
        }
    }

    fn clip_delete(&mut self, id: u64) {
        let Some(i) = self.clip.items.iter().position(|c| c.id == id) else { return };
        let gone = self.clip.items.remove(i);
        let before = self.clip.view.as_mut().and_then(|v| v.deleted.replace(gone));
        if let Some(b) = before {
            self.clip.forget(&b);
        }
        self.clip.save();
        self.clip.refilter(None);
        self.redraw(Kind::Clip);
    }

    fn clip_undo(&mut self) {
        let Some(c) = self.clip.view.as_mut().and_then(|v| v.deleted.take()) else { return };
        let id = c.id;
        self.clip.items.push(c);
        self.clip.save();
        self.clip.refilter(Some(id));
        self.redraw(Kind::Clip);
    }

    fn clip_act(&mut self, act: Act) {
        match act {
            Act::Select(i) => {
                if let Some(v) = self.clip.view.as_mut() {
                    v.sel = i;
                }
                self.clip.show();
            }
            Act::Copy(id) => self.clip_copy(id),
            Act::Paste(id) => self.clip_paste(id, false),
            Act::Pin(id) => self.clip_pin(id),
            Act::Delete(id) => self.clip_delete(id),
            Act::Undo => self.clip_undo(),
            Act::Filter(f) => self.clip_search(|v| v.filter = f),
            Act::ClearSearch => self.clip_search(|v| v.query.clear()),
            Act::Value(s) => {
                std::thread::spawn(move || {
                    if !put(&Put::Text(s)) {
                        tell(News::Busy);
                    }
                });
                if let Some(v) = self.clip.view.as_mut() {
                    v.toast = Some(("Copied", Instant::now()));
                }
            }
            Act::Open(id) => {
                if let Some(link) = self.clip.get(id).map(|c| full_link(&c.text)) {
                    self.clip_close(false);
                    self.later(move || {
                        sys::open_link(&link);
                    });
                }
            }
            Act::Reveal(id) => {
                if let Some(path) = self.clip.get(id).and_then(|c| c.files.first().cloned()) {
                    self.clip_close(false);
                    sys::reveal(&path);
                }
            }
            Act::Load(link) => {
                if let Some(v) = self.clip.view.as_mut() {
                    v.visit(link, Visit::Loading);
                }
            }
            Act::Settings => {
                self.clip_close(false);
                self.open_settings(4);
            }
            Act::More => self.clip_menu(vec![
                item("Clear history (keep pinned)", |a| a.clear_clips(true)),
                item("Clear everything", |a| a.clear_clips(false)),
                MenuItem::Line,
                item("Clipboard settings", |a| a.clip_act(Act::Settings)),
            ]),
            Act::Menu(id) => {
                let Some(c) = self.clip.get(id) else { return };
                let mut m = vec![item("Paste\tEnter", move |a| a.clip_paste(id, false))];
                if c.kind == ClipKind::File {
                    m.push(item("Paste as path\tShift+Enter", move |a| a.clip_paste(id, true)));
                } else if c.kind != ClipKind::Image {
                    m.push(item("Paste as plain text\tShift+Enter", move |a| a.clip_paste(id, true)));
                }
                m.push(item("Copy\tCtrl+Enter", move |a| a.clip_copy(id)));
                m.push(item(if c.pinned { "Unpin\tCtrl+P" } else { "Pin\tCtrl+P" }, move |a| a.clip_pin(id)));
                if let Some(words) = c.words.clone() {
                    m.push(item("Copy words in picture", move |a| a.clip_act(Act::Value(words))));
                }
                if c.kind == ClipKind::Link {
                    m.push(item("Open link", move |a| a.clip_act(Act::Open(id))));
                }
                if c.kind == ClipKind::File {
                    m.push(item("Show in File Explorer", move |a| a.clip_act(Act::Reveal(id))));
                }
                m.push(MenuItem::Line);
                m.push(item("Delete\tDel", move |a| a.clip_delete(id)));
                self.clip_menu(m);
            }
            Act::Move => self.later(|| unsafe {
                let hwnd = with(|a| {
                    a.panes.get_mut(&Kind::Clip).map(|p| {
                        p.ui.release();
                        p.hwnd
                    })
                });
                if let Some(Some(h)) = hwnd {
                    let _ = ReleaseCapture();
                    SendMessageW(h, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
                }
            }),
        }
        self.redraw(Kind::Clip);
    }

    fn clip_menu(&mut self, items: Vec<MenuItem>) {
        self.menu(items);
        // A click in another app closes the menu but doesn't tell us about the window.
        self.later(|| {
            with(|a| {
                let ours = a.panes.get(&Kind::Clip).map(|p| p.hwnd);
                if ours.is_some_and(|h| h != unsafe { GetForegroundWindow() }) {
                    a.clip_close(false);
                }
            });
        });
    }

    // -- news for the preview --

    /// The picture of the chosen clip was read.
    pub fn clip_picture(&mut self, id: u64, picture: Option<Pixels>) {
        let bmp = picture.and_then(|p| self.upload(&p));
        if let Some(v) = self.clip.view.as_mut() {
            v.loading = None;
            if let Some(s) = v.shown.as_mut().filter(|s| s.id == id) {
                s.picture = bmp;
            }
        }
        self.clip.load_picture(id);
        self.redraw(Kind::Clip);
    }

    pub fn clip_files(&mut self, id: u64, list: Vec<FileInfo>) {
        if let Some(s) = self.clip.view.as_mut().and_then(|v| v.shown.as_mut()).filter(|s| s.id == id) {
            s.files = list;
            self.redraw(Kind::Clip);
        }
    }

    pub fn clip_preview(&mut self, url: String, page: Option<Page>) {
        let state = match page {
            None => Visit::Nothing,
            Some(p) => Visit::Page { title: p.title, text: p.text, image: p.image.and_then(|i| self.upload(&i)) },
        };
        if let Some(v) = self.clip.view.as_mut() {
            v.visit(url, state);
            self.redraw(Kind::Clip);
        }
    }

    /// What to call the window we'd paste into. None when there is nowhere to paste.
    fn clip_target(&mut self, hwnd: HWND) -> Option<Target> {
        let pid = sys::window_pid(hwnd);
        if hwnd.is_invalid() || pid == 0 {
            return None;
        }
        if pid == unsafe { GetCurrentProcessId() } {
            let note = self.panes.get(&Kind::Note).is_some_and(|p| p.hwnd == hwnd);
            return note.then(|| Target { name: "Note".into(), locked: false });
        }
        let name = match sys::class_name(hwnd).as_str() {
            "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" => return None,
            "Progman" | "WorkerW" => "Desktop".into(),
            // Store apps live in a shared frame, but its title is the app's.
            "ApplicationFrameWindow" => sys::window_title(hwnd),
            _ => self.clip.name_of(&sys::process_path(pid)?),
        };
        Some(Target { name, locked: out_of_reach(pid) })
    }

    // -- drawing --

    pub fn clip_draw(&mut self, ui: &mut Ui, _w: f32, _h: f32) {
        if self.clip.view.as_ref().is_some_and(|v| v.leaving) && self.clip.copied.is_none() {
            self.clip_close(true);
        }
        let Clipboard { items, view: Some(v), names, copied, .. } = &mut self.clip else { return };
        let mut b = Board {
            items,
            v,
            images: &mut self.images,
            names,
            copied: *copied,
            recording: self.set.clipboard,
            private: self.privacy.on,
            words: self.set.image_words,
            previews: self.set.link_previews,
            acts: Vec::new(),
        };
        b.draw(ui);
        for a in b.acts {
            self.clip_act(a);
        }
    }
}

fn put_for(c: &Clip, plain: bool) -> Put {
    match (c.kind, c.picture()) {
        (ClipKind::File, _) if !plain => Put::Files(c.files.clone()),
        (ClipKind::File, _) => Put::Text(c.files.join("\r\n")),
        (_, Some(p)) => Put::Picture(p),
        _ => Put::Text(c.text.clone()),
    }
}

/// Windows ignores key presses sent to apps that run as administrator, without saying so.
fn out_of_reach(pid: u32) -> bool {
    unsafe {
        match OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) {
            Ok(h) => {
                let _ = windows::Win32::Foundation::CloseHandle(h);
                false
            }
            Err(_) => true,
        }
    }
}

/// Waits for the window to have the keyboard, then presses Ctrl+V. Never types anywhere else.
fn press_paste(to: isize) {
    let front = || unsafe { GetForegroundWindow() }.0 as isize == to;
    for _ in 0..30 {
        if front() {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    std::thread::sleep(Duration::from_millis(60));
    if !front() {
        return;
    }
    let key = |vk: VIRTUAL_KEY, up: bool| {
        let far = [VK_RMENU, VK_RCONTROL, VK_LWIN, VK_RWIN].contains(&vk);
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        if far {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
        INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
    };
    // Shift or Ctrl may still be down from the shortcut that got us here.
    let held = [VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_RMENU, VK_LCONTROL, VK_RCONTROL, VK_LWIN, VK_RWIN];
    let mut keys: Vec<INPUT> =
        held.into_iter().filter(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0).map(|k| key(k, true)).collect();
    keys.extend([key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)]);
    unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };
}

/// "Google Chrome" for ...\chrome.exe, as the program itself says.
fn app_name(exe: &str) -> String {
    let stem = sys::file_name(exe);
    let stem = stem.strip_suffix(".exe").or(stem.strip_suffix(".EXE")).unwrap_or(&stem).to_string();
    if stem.eq_ignore_ascii_case("explorer") {
        return "File Explorer".into();
    }
    let read = || unsafe {
        let path = HSTRING::from(exe);
        let n = GetFileVersionInfoSizeW(&path, None);
        if n == 0 {
            return None;
        }
        let mut b = vec![0u8; n as usize];
        GetFileVersionInfoW(&path, None, n, b.as_mut_ptr() as *mut _).ok()?;
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        let mut lang = 0x040904B0u32;
        if VerQueryValueW(b.as_ptr() as *const _, w!("\\VarFileInfo\\Translation"), &mut p, &mut len).as_bool() && len >= 4 {
            lang = (p as *const u32).read_unaligned().rotate_left(16);
        }
        let key = HSTRING::from(format!("\\StringFileInfo\\{lang:08x}\\FileDescription"));
        if !VerQueryValueW(b.as_ptr() as *const _, &key, &mut p, &mut len).as_bool() || len == 0 {
            return None;
        }
        Some(sys::from_wide(std::slice::from_raw_parts(p as *const u16, len as usize)))
    };
    let name = read().unwrap_or_default();
    let name = name.trim().trim_end_matches(".exe").trim_end_matches(".EXE");
    if name.is_empty() || name.chars().count() > 40 { stem } else { name.into() }
}

// ---- what the window shows ----------------------------------------------------------------

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

impl View {
    fn new(back: isize, into: Option<Target>) -> View {
        View {
            query: String::new(),
            filter: Filter::All,
            sel: 0,
            rows: Vec::new(),
            heads: Vec::new(),
            length: 0.0,
            list: 0,
            shown: None,
            pages: Vec::new(),
            loading: None,
            back,
            into,
            deleted: None,
            toast: None,
            leaving: false,
            rest: None,
            pointer: cursor(),
            typed: Instant::now(),
        }
    }
    fn list_id(&self) -> Id {
        id("clip-list", self.list)
    }
    /// Rows sliding under a still pointer don't count as pointing at them.
    fn keys_took_over(&mut self) {
        self.pointer = cursor();
        self.rest = None;
    }
    /// Remembers what came of a link, and goes to look when it isn't known yet.
    fn visit(&mut self, link: String, state: Visit) {
        self.pages.retain(|p| p.0 != link);
        if self.pages.len() >= 12 {
            self.pages.remove(0);
        }
        if let Visit::Loading = state {
            let link = link.clone();
            std::thread::spawn(move || {
                let page = look(&link, false);
                post(Ev::ClipPreview(link, page));
            });
        }
        self.pages.push((link, state));
    }
}

/// Pinned first, then by day.
fn group(c: &Clip, today: i64, yesterday: i64) -> String {
    match sys::day(c.at) {
        _ if c.pinned => "Pinned".into(),
        d if d == today => "Today".into(),
        d if d == yesterday => "Yesterday".into(),
        _ => sys::date(c.at, w!("dddd d MMMM")),
    }
}

impl Clipboard {
    fn chosen(&self) -> Option<&Clip> {
        let v = self.view.as_ref()?;
        v.rows.get(v.sel).and_then(|r| self.items.get(r.at)).filter(|c| v.rows[v.sel].id == c.id)
    }

    /// This clip is what's on the clipboard, put there by the app it came from.
    fn still_there(&self, id: u64) -> bool {
        self.live == (id, unsafe { GetClipboardSequenceNumber() })
            // Files that were cut would be moved. History only ever copies.
            && self.get(id).is_some_and(|c| c.kind != ClipKind::File)
    }

    fn name_of(&mut self, exe: &str) -> String {
        self.names.entry(exe.into()).or_insert_with(|| app_name(exe)).clone()
    }

    /// Works out the rows. Done once per change, not on every redraw.
    fn refilter(&mut self, keep: Option<u64>) {
        let Some(v) = self.view.as_deref_mut() else { return };
        let query = plain(&v.query);
        let wanted: Vec<&str> = query.split_whitespace().collect();
        let mut list: Vec<(usize, &Clip)> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, c)| match v.filter {
                Filter::All => true,
                Filter::Pinned => c.pinned,
                Filter::Only(k) => c.kind == k,
            })
            .filter(|(_, c)| {
                wanted.is_empty() || {
                    let all: Vec<String> = c.files.iter().chain(&c.words).chain([&c.text]).map(|s| plain(s)).collect();
                    wanted.iter().all(|w| all.iter().any(|s| s.contains(w)))
                }
            })
            .collect();
        list.sort_by(|a, b| b.1.pinned.cmp(&a.1.pinned).then(b.1.at.total_cmp(&a.1.at)));
        let (today, yesterday) = (sys::day(sys::now()), sys::day(sys::now() - 86400.0));
        v.rows.clear();
        v.heads.clear();
        let mut y = 8.0;
        for (at, c) in list {
            let g = group(c, today, yesterday);
            if v.heads.last().map_or(true, |h| h.1 != g) {
                y += if v.heads.is_empty() { 2.0 } else { 10.0 };
                v.heads.push((y, g));
                y += 20.0;
            }
            v.rows.push(Row { id: c.id, at, y });
            y += ROW + 2.0;
        }
        v.length = y + 6.0;
        let kept = keep.and_then(|id| v.rows.iter().position(|r| r.id == id));
        v.sel = kept.unwrap_or(v.sel).min(v.rows.len().saturating_sub(1));
        self.show();
    }

    /// Gets the chosen clip ready for the preview.
    fn show(&mut self) {
        let Some(c) = self.chosen() else {
            if let Some(v) = self.view.as_mut() {
                v.shown = None;
            }
            return;
        };
        if self.view.as_ref().and_then(|v| v.shown.as_ref()).is_some_and(|s| s.id == c.id) {
            return;
        }
        let id = c.id;
        let is_text = c.kind == ClipKind::Text;
        let shown = Shown {
            id,
            since: Instant::now(),
            parts: if is_text { split(&c.text) } else { Vec::new() },
            code: is_text && is_code(&c.text),
            words: if is_text { c.text.split_whitespace().count() } else { 0 },
            picture: None,
            files: Vec::new(),
        };
        if c.kind == ClipKind::File {
            let files = c.files.clone();
            std::thread::spawn(move || {
                let about = |p: &String| {
                    let m = std::fs::metadata(p).ok();
                    FileInfo { there: m.is_some(), size: m.filter(|m| m.is_file()).map(|m| m.len()) }
                };
                tell(News::Files(id, files.iter().map(about).collect()));
            });
        }
        if let Some(v) = self.view.as_mut() {
            v.shown = Some(shown);
        }
        self.load_picture(0);
    }

    /// Reads the chosen picture, one at a time, however fast you go through them.
    /// `tried` is one that was just read, so a broken picture isn't tried for ever.
    fn load_picture(&mut self, tried: u64) {
        let Some(c) = self.chosen().filter(|c| c.id != tried) else { return };
        let (id, path) = (c.id, c.picture());
        let Some(v) = self.view.as_mut() else { return };
        let have = v.shown.as_ref().is_some_and(|s| s.picture.is_some());
        if let (Some(path), None, false) = (path, v.loading, have) {
            v.loading = Some(id);
            std::thread::spawn(move || {
                let _com = sys::Com::mta();
                post(Ev::ClipSaved(id, path.to_str().and_then(|p| Pixels::open(p, 900))));
            });
        }
    }
}

/// Cuts long text into pieces at line ends, so only the ones in view are laid out.
fn split(s: &str) -> Vec<Part> {
    const LONG: usize = 1200;
    let edge = |mut i: usize| {
        i = i.min(s.len());
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    // Empty lines at the start and end would only look like nothing was copied.
    let last = s.trim_end().len();
    let mut from = s[..s.len() - s.trim_start().len()].rfind('\n').map_or(0, |i| i + 1);
    let mut out = Vec::new();
    while from < last {
        let (mut end, mut next) = (last, last);
        if last - from > LONG * 3 / 2 {
            let at = edge(from + LONG);
            let near = &s[at..edge(at + LONG).min(last)];
            (end, next) = match near.find('\n').or_else(|| near.find([' ', '\t'])) {
                Some(n) => (at + n, at + n + 1),
                None => (at, at),
            };
        }
        let line = s[from..end].strip_suffix('\r').map_or(end, |t| from + t.len());
        out.push(Part { range: from..line, h: 0.0 });
        from = next;
    }
    out
}

/// Code reads better in a fixed-width font. Needs a few clear signs, so ordinary writing never flips.
fn is_code(s: &str) -> bool {
    const STARTS: [&str; 30] = [
        "func ", "let ", "const ", "var ", "import ", "def ", "class ", "return ", "if (", "for (", "#include", "public ",
        "private ", "<div", "</", "SELECT ", "npm ", "git ", "sudo ", "cd ", "winget ", "$ ", "//", "export ", "fn ", "use ",
        "using ", "PS ", "pip ", "function ",
    ];
    let head: String = s.chars().take(4000).collect();
    let lines: Vec<&str> = head.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let Some(first) = lines.first() else { return false };
    if first.starts_with(['{', '[']) && serde_json::from_str::<serde::de::IgnoredAny>(s).is_ok() {
        return true;
    }
    let looks = |l: &&&str| STARTS.iter().any(|p| l.starts_with(p)) || l.ends_with(['{', ';']) || **l == "}";
    match lines.iter().filter(looks).count() {
        0 => false,
        1 => lines.len() == 1 && first.contains(|c| "(){}=;<>/-".contains(c)),
        hits => hits * 10 >= lines.len() * 3,
    }
}

fn hsl(r: u8, g: u8, b: u8) -> (u32, u32, u32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let (h, _, max) = crate::pixels::hsv(r, g, b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let s = if max > min { (max - min) / (1.0 - (2.0 * l - 1.0).abs()) } else { 0.0 };
    ((h * 360.0).round() as u32 % 360, (s * 100.0).round() as u32, (l * 100.0).round() as u32)
}

/// "just now", "5 minutes ago", "yesterday".
fn when(at: f64) -> String {
    let (now, many) = (sys::now(), |n: f64, s: &str| format!("{} {s}{} ago", n as i64, if n < 2.0 { "" } else { "s" }));
    let secs = (now - at).max(0.0);
    if secs < 60.0 {
        "just now".into()
    } else if secs < 3600.0 {
        many(secs / 60.0, "minute")
    } else if sys::day(at) == sys::day(now) || secs < 6.0 * 3600.0 {
        many(secs / 3600.0, "hour")
    } else if sys::day(at) == sys::day(now - 86400.0) {
        "yesterday".into()
    } else {
        many((secs / 86400.0).max(2.0), "day")
    }
}

/// One line for the list.
fn label(c: &Clip) -> String {
    match c.kind {
        ClipKind::Link => parse_url(&c.text).map_or_else(
            || c.text.clone(),
            |u| site(&c.text) + u.path.trim_end_matches('/') + if u.query.is_empty() { "" } else { "?" } + &u.query,
        ),
        ClipKind::Image => c.words.as_ref().and_then(|w| w.lines().next()).unwrap_or(&c.text).into(),
        _ => {
            let line = c.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            line.chars().take(200).map(|c| if c.is_control() { ' ' } else { c }).collect()
        }
    }
}

fn tint(c: &Clip) -> Color {
    match c.kind {
        ClipKind::Text => Color(0.45, 0.66, 1.0, 1.0),
        ClipKind::Link => Color(0.35, 0.86, 0.82, 1.0),
        ClipKind::Image => Color(1.0, 0.55, 0.72, 1.0),
        ClipKind::File => Color(1.0, 0.72, 0.36, 1.0),
        ClipKind::Colour => colour(&c.text).map_or(Color::grey(0.5), solid),
    }
}
fn solid((r, g, b): (u8, u8, u8)) -> Color {
    Color(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
}

// ---- one frame ---------------------------------------------------------------------------------

struct Board<'a> {
    items: &'a [Clip],
    v: &'a mut View,
    images: &'a mut Images,
    names: &'a mut HashMap<String, String>,
    copied: Option<u64>,
    recording: bool,
    private: bool,
    words: bool,
    previews: bool,
    acts: Vec<Act>,
}

impl Board<'_> {
    fn draw(&mut self, ui: &mut Ui) {
        let t = ui.enter(id("clip-in", 0), 0.0, 1.0, 0.2);
        ui.g.push_scale(0.97 + 0.03 * t, EDGE + W / 2.0, EDGE + H / 2.0);
        ui.g.push_alpha(t);
        ui.offset(EDGE, EDGE, |ui| {
            let card = rect(0.0, 0.0, W, H);
            ui.g.glow(card.offset(0.0, 5.0).inset(3.0, 3.0), 16.0, 17.0, Color(0.0, 0.0, 0.0, 0.5));
            ui.g.fill_round(card, 16.0, Color(0.075, 0.075, 0.08, 0.985));
            // The parts with no controls move the window. Whatever is drawn later is on top.
            for (n, r) in [rect(0.0, 0.0, W, TOP), rect(0.0, H - FOOT, W, FOOT)].into_iter().enumerate() {
                if ui.zone(id("clip-move", n), r).dragged {
                    self.acts.push(Act::Move);
                }
            }
            self.search(ui);
            self.filters(ui);
            ui.g.fill(rect(0.0, TOP - 1.0, W, 1.0), ink::HAIRLINE);
            match self.v.rows.get(self.v.sel).map(|r| r.at) {
                Some(at) => {
                    self.list(ui);
                    ui.g.fill(rect(LIST_W, TOP, 1.0, BODY_H), ink::HAIRLINE);
                    self.preview(ui, &self.items[at]);
                }
                None => self.empty(ui),
            }
            ui.g.fill(rect(0.0, H - FOOT, W, 1.0), ink::HAIRLINE);
            self.footer(ui);
            ui.g.stroke_round(card, 16.0, 1.0, Color::white(0.13));
        });
        ui.g.pop_alpha();
        ui.g.pop();
    }

    fn search(&mut self, ui: &mut Ui) {
        let f = font(18.0, 400);
        let q = self.v.query.clone();
        ui.g.icon(icons::SEARCH, 29.0, 28.0, 17.0, ink::SECONDARY);
        let box_ = rect(50.0, 8.0, W - 50.0 - if q.is_empty() { 60.0 } else { 94.0 }, 40.0);
        let long = ui.g.width(&q, f);
        // A long search slides left, so what you're typing stays in view.
        let x = box_.x - (long + 4.0 - box_.w).max(0.0);
        ui.clip(box_, |ui| {
            if q.is_empty() {
                ui.g.text("Search everything you copied", box_.offset(4.0, 0.0), f, ink::TERTIARY, Align::Left);
            } else {
                ui.g.text(&q, rect(x, box_.y, long + 8.0, box_.h), f, ink::PRIMARY, Align::Left);
            }
            // The caret blinks for a few seconds after a key press and then rests, as Windows' own does.
            let t = self.v.typed.elapsed().as_secs_f32();
            let on = t > 5.0 || (t / 0.53) as u32 % 2 == 0;
            if t <= 5.0 {
                ui.wake_in(0.54 - t % 0.53);
            }
            if on {
                ui.g.fill(rect((x + long).round(), box_.cy() - 11.0, 1.5, 22.0), Color::white(0.9));
            }
        });
        if !q.is_empty() && ui.icon_button(id("clip-clear", 0), (W - 64.0, 28.0), 24.0, icons::CLOSE, 9.0, ink::SECONDARY, true, "Clear search") {
            self.acts.push(Act::ClearSearch);
        }
        if ui.icon_button(id("clip-more", 0), (W - 30.0, 28.0), 28.0, icons::MORE, 15.0, ink::SECONDARY, false, "More") {
            self.acts.push(Act::More);
        }
    }

    fn filters(&mut self, ui: &mut Ui) {
        let f = font(12.5, 500);
        let mut x = 16.0;
        let pills: Vec<Rect> = FILTERS
            .iter()
            .map(|(name, _)| {
                let r = rect(x, 56.0, ui.g.width(name, f).ceil() + 22.0, 26.0);
                x = r.right() + 4.0;
                r
            })
            .collect();
        let on = FILTERS.iter().position(|p| p.1 == self.v.filter).unwrap_or(0);
        let at = ui.ease(id("clip-pill", 0), pills[on].x, 0.18);
        let w = ui.ease(id("clip-pill", 1), pills[on].w, 0.18);
        ui.g.capsule(rect(at, 56.0, w, 26.0), Color::white(0.92));
        for (i, (name, filter)) in FILTERS.iter().enumerate() {
            let resp = ui.zone(id("clip-filter", i), pills[i]);
            let h = ui.ease(id("clip-filter", i), if resp.hover && i != on { 1.0 } else { 0.0 }, 0.14);
            if h > 0.0 {
                ui.g.capsule(pills[i], ink::FILL.alpha(h));
            }
            // Dark where the light pill is now, on its way too.
            let under = (1.0 - (at - pills[i].x).abs() / 40.0).clamp(0.0, 1.0);
            ui.g.text(name, pills[i], f, ink::SECONDARY.mix(Color::WHITE, h).mix(Color::BLACK, under), Align::Center);
            if resp.clicked && i != on {
                self.acts.push(Act::Filter(*filter));
            }
        }
    }

    // -- list --

    fn list(&mut self, ui: &mut Ui) {
        ui.scroll(self.v.list_id(), rect(0.0, TOP, LIST_W, BODY_H), false, |ui, seen| {
            for (y, name) in &self.v.heads {
                if y + 16.0 > seen.y && *y < seen.bottom() {
                    ui.g.text(name, rect(18.0, *y, LIST_W - 36.0, 16.0), font(11.0, 600), ink::SECONDARY, Align::Left);
                }
            }
            let first = self.v.rows.partition_point(|r| r.y + ROW < seen.y);
            let mut over = false;
            for n in first..self.v.rows.len() {
                if self.v.rows[n].y > seen.bottom() {
                    break;
                }
                over |= self.row(ui, n);
            }
            if !over {
                self.v.rest = None;
            }
            self.v.length
        });
    }

    /// Returns true if the pointer is on it.
    fn row(&mut self, ui: &mut Ui, n: usize) -> bool {
        let Row { id: cid, at, y } = self.v.rows[n];
        let c = &self.items[at];
        let chosen = n == self.v.sel;
        let r = rect(8.0, y, LIST_W - 16.0, ROW);
        let resp = ui.zone(id("clip-row", cid as usize), r);
        let h = ui.ease(id("clip-row", cid as usize), if chosen { 0.15 } else if resp.hover { 0.06 } else { 0.0 }, 0.12);
        if h > 0.0 {
            ui.g.fill_round(r, 11.0, Color::white(h));
        }

        self.thumb(ui, c, rect(r.x + 10.0, y + 8.0, 32.0, 32.0));
        let mut right = r.right() - 10.0;
        let small = font(11.0, 600);
        if self.copied == Some(cid) {
            let w = ui.g.width("Copied", small).ceil();
            right -= w + 17.0;
            ui.g.icon(icons::CHECK, right + 6.0, r.cy(), 11.0, ink::FOCUS);
            ui.g.text("Copied", rect(right + 16.0, y, w + 2.0, ROW), small, ink::FOCUS, Align::Left);
        } else if n < 9 {
            let keys = format!("Ctrl+{}", n + 1);
            let f = font(11.0, 500);
            let w = ui.g.width(&keys, f).ceil();
            right -= w;
            ui.g.text(&keys, rect(right, y, w + 1.0, ROW), f, if chosen { ink::SECONDARY } else { ink::QUATERNARY }, Align::Left);
        }
        if c.pinned {
            right -= 17.0;
            ui.g.icon(icons::PINNED, right + 6.0, r.cy(), 11.0, ink::ALARM);
        }
        let x = r.x + 52.0;
        ui.g.text(&label(c), rect(x, y + 5.0, right - x - 8.0, 20.0), font(13.5, 400), ink::PRIMARY, Align::Left);
        let icon = c.app.as_ref().and_then(|a| self.images.icon(a, 32));
        if let Some(b) = &icon {
            ui.g.image(b, rect(x, y + 27.0, 12.0, 12.0), 0.0);
        }
        let time = if sys::now() - c.at < 60.0 { "Just now".into() } else { sys::clock(c.at) };
        let tx = if icon.is_some() { x + 17.0 } else { x };
        ui.g.text(&time, rect(tx, y + 25.0, right - tx, 16.0), font(11.0, 400), ink::SECONDARY, Align::Left);

        if resp.double {
            self.acts.push(Act::Paste(cid));
        } else if resp.clicked {
            self.acts.push(Act::Select(n));
            self.acts.push(Act::Copy(cid));
        } else if resp.context {
            self.acts.push(Act::Select(n));
            self.acts.push(Act::Menu(cid));
        } else if resp.hover && !chosen && self.copied.is_none() {
            self.hover(ui, n, cid);
        }
        resp.hover
    }

    /// Chooses the row after a short rest, so crossing the list on the way to the preview
    /// doesn't change it. Only when the pointer really moved.
    fn hover(&mut self, ui: &mut Ui, n: usize, cid: u64) {
        const REST: f32 = 0.09;
        let rested = match self.v.rest {
            Some((i, t)) if i == cid => t.elapsed().as_secs_f32(),
            _ => {
                self.v.rest = Some((cid, Instant::now()));
                0.0
            }
        };
        if rested < REST {
            return ui.wake_in(REST - rested + 0.005);
        }
        let (now, was) = (cursor(), self.v.pointer);
        if (now.0 - was.0).abs().max((now.1 - was.1).abs()) > 2 {
            self.v.pointer = now;
            self.acts.push(Act::Select(n));
        }
    }

    fn thumb(&mut self, ui: &mut Ui, c: &Clip, r: Rect) {
        let t = tint(c);
        let glyph = match c.kind {
            ClipKind::Colour => {
                ui.g.fill_round(r, 8.0, t);
                return ui.g.stroke_round(r, 8.0, 1.0, Color::white(0.16));
            }
            ClipKind::Image => {
                if let Some(b) = c.picture().and_then(|p| self.images.picture(p.to_str()?, 96)) {
                    ui.g.fill_round(r, 8.0, Color::white(0.1));
                    return ui.g.image(&b, r, 8.0);
                }
                icons::PHOTO
            }
            ClipKind::File => {
                if let Some(b) = c.files.first().and_then(|p| self.images.icon(p, 64)) {
                    return ui.g.image(&b, fit(&b, r), 0.0);
                }
                icons::DOCUMENT
            }
            ClipKind::Link => icons::LINK,
            ClipKind::Text => icons::TEXT,
        };
        ui.g.fill_round(r, 8.0, t.alpha(0.14));
        ui.g.icon(glyph, r.cx(), r.cy(), 14.0, t);
    }

    fn empty(&mut self, ui: &mut Ui) {
        let searching = !self.v.query.trim().is_empty();
        let name = FILTERS.iter().find(|f| f.1 == self.v.filter).map_or("", |f| f.0).to_lowercase();
        let title = if searching {
            format!("Nothing matches “{}”", self.v.query.trim())
        } else if self.v.filter == Filter::All {
            "Nothing copied yet".into()
        } else if self.v.filter == Filter::Pinned {
            "Nothing pinned yet".into()
        } else {
            format!("No {name} here")
        };
        let hint = if !self.recording {
            "Clipboard history is off. You can turn it on in Settings."
        } else if searching && self.words {
            "Try fewer letters. Words inside pictures count too."
        } else if searching {
            "Try fewer letters."
        } else if self.private {
            "Privacy mode is on, so nothing you copy is kept."
        } else if self.v.filter == Filter::Pinned {
            "Pin a clip with Ctrl+P and it stays here."
        } else {
            "Copy something with Ctrl+C and it will wait here."
        };
        let y = TOP + BODY_H / 2.0;
        ui.g.icon(if searching { icons::SEARCH } else { BOARD }, W / 2.0, y - 42.0, 30.0, ink::SECONDARY);
        ui.g.text(&title, rect(60.0, y - 16.0, W - 120.0, 22.0), font(15.0, 600), ink::PRIMARY, Align::Center);
        ui.g.text(hint, rect(60.0, y + 8.0, W - 120.0, 20.0), font(13.0, 400), ink::SECONDARY, Align::Center);
        if !self.recording {
            let w = ui.chip_width("Open settings");
            if ui.chip(id("clip-settings", 0), (W - w) / 2.0, y + 50.0, "Open settings", Look::Plain) {
                self.acts.push(Act::Settings);
            }
        }
    }

    // -- preview --

    fn preview(&mut self, ui: &mut Ui, c: &Clip) {
        let area = rect(LIST_W + 1.0, TOP, W - LIST_W - 1.0, BODY_H - 38.0);
        let inner = area.inset(16.0, 16.0);
        match c.kind {
            ClipKind::Text => self.text(ui, c, area),
            ClipKind::Image => self.picture(ui, c, inner),
            ClipKind::Colour => self.colour(ui, c, inner),
            ClipKind::Link => self.link(ui, c, inner),
            ClipKind::File if c.files.len() > 1 => self.files(ui, c, area),
            ClipKind::File => self.file(ui, c, inner),
        }
        ui.g.fill(rect(inner.x, area.bottom(), inner.w, 1.0), ink::HAIRLINE);
        let line = rect(inner.x, area.bottom() + 1.0, inner.w, 37.0);
        let words = self.v.shown.as_ref().map_or(0, |s| s.words);
        let detail = match c.kind {
            ClipKind::Text => format!("{words} {} · {}", if words == 1 { "word" } else { "words" }, when(c.at)),
            ClipKind::Image => format!("{} · {}", c.text, when(c.at)),
            ClipKind::File if c.files.len() > 1 => format!("{} files · {}", c.files.len(), when(c.at)),
            _ => when(c.at),
        };
        let f = font(12.0, 400);
        let right = ui.g.width(&detail, f).ceil() + 1.0;
        ui.g.text(&detail, rect(line.right() - right, line.y, right, line.h), f, ink::SECONDARY, Align::Right);
        if let Some(app) = &c.app {
            let mut x = line.x;
            if let Some(b) = self.images.icon(app, 32) {
                ui.g.image(&b, rect(x, line.cy() - 8.0, 16.0, 16.0), 0.0);
                x += 22.0;
            }
            let name = self.names.entry(app.clone()).or_insert_with(|| app_name(app));
            ui.g.text(name, rect(x, line.y, line.right() - right - 12.0 - x, line.h), f, ink::PRIMARY, Align::Left);
        }
    }

    fn text(&mut self, ui: &mut Ui, c: &Clip, area: Rect) {
        let Some(s) = self.v.shown.as_mut() else { return };
        let (f, line) = if s.code { (mono(12.5), 15.0) } else { (font(14.0, 400), 18.6) };
        let w = area.w - 34.0;
        ui.scroll(id("clip-text", s.id as usize), area, false, |ui, seen| {
            let mut y = 14.0;
            for p in &mut s.parts {
                let t = &c.text[p.range.clone()];
                // A guess is good enough for the scroll bar until the piece comes into view.
                let guess = || t.split('\n').map(|l| (l.chars().count() as f32 * f.size * 0.52 / w).ceil().max(1.0)).sum::<f32>() * line;
                let h = if p.h > 0.0 { p.h } else { guess() };
                if y + h > seen.y && y < seen.bottom() {
                    p.h = ui.g.paragraph(t, rect(16.0, y, w, 1e5), f, Color::white(0.94), Align::Left).max(1.0);
                    y += p.h;
                } else {
                    y += h;
                }
            }
            y + 14.0
        });
    }

    fn picture(&mut self, ui: &mut Ui, c: &Clip, r: Rect) {
        let full = self.v.shown.as_ref().and_then(|s| s.picture.clone());
        // The small one from the list stands in while the real one is read.
        let small = || c.picture().and_then(|p| self.images.picture(p.to_str()?, 96));
        let Some(b) = full.or_else(small) else {
            return ui.g.icon(icons::PHOTO, r.cx(), r.cy(), 40.0, ink::TERTIARY);
        };
        let (w, h) = (c.size.0.max(1) as f32, c.size.1.max(1) as f32);
        let k = (r.w / w).min(r.h / h).min(1.0);
        let at = r.centered((w * k).max(1.0), (h * k).max(1.0));
        let radius = 8f32.min(at.w / 4.0).min(at.h / 4.0);
        ui.g.fill_round(at, radius, Color::white(0.05));
        ui.g.image(&b, at, radius);
    }

    fn colour(&mut self, ui: &mut Ui, c: &Clip, r: Rect) {
        let (red, green, blue) = colour(&c.text).unwrap_or_default();
        let base = solid((red, green, blue));
        let swatch = rect(r.x, r.y, r.w, 112.0);
        ui.g.fill_round(swatch, 14.0, base);
        ui.g.stroke_round(swatch, 14.0, 1.0, Color::white(0.1));
        let light = 0.299 * red as f32 + 0.587 * green as f32 + 0.114 * blue as f32 > 150.0;
        let face = Font { size: 18.0, weight: 600, face: Face::Mono };
        ui.g.text(&c.text, rect(swatch.x + 14.0, swatch.bottom() - 36.0, swatch.w - 28.0, 26.0), face, if light { Color::BLACK } else { Color::WHITE }, Align::Left);
        // Lighter to darker, ready to eyeball.
        let w = (r.w - 24.0) / 5.0;
        for (i, t) in [0.6, 0.3, 0.0, -0.25, -0.5f32].into_iter().enumerate() {
            let shade = base.mix(if t > 0.0 { Color::WHITE } else { Color::BLACK }, t.abs());
            ui.g.fill_round(rect(r.x + i as f32 * (w + 6.0), swatch.bottom() + 10.0, w, 30.0), 8.0, shade);
        }
        let (h, s, l) = hsl(red, green, blue);
        let values = [
            ("HEX", format!("#{red:02X}{green:02X}{blue:02X}")),
            ("RGB", format!("rgb({red}, {green}, {blue})")),
            ("HSL", format!("hsl({h}, {s}%, {l}%)")),
        ];
        let mut y = swatch.bottom() + 52.0;
        for (i, (name, value)) in values.into_iter().enumerate() {
            let row = rect(r.x, y, r.w, 32.0);
            let resp = ui.zone(id("clip-value", i), row);
            let t = ui.ease(id("clip-value", i), if resp.hover { 1.0 } else { 0.0 }, 0.14);
            ui.g.fill_round(row, 9.0, Color::white(0.05 + if resp.down { 0.1 } else { 0.05 * t }));
            ui.g.text(name, rect(row.x + 12.0, y, 40.0, row.h), font(11.0, 600), ink::SECONDARY, Align::Left);
            ui.g.text(&value, rect(row.x + 54.0, y, row.w - 90.0, row.h), mono(13.0), ink::PRIMARY, Align::Left);
            ui.g.icon(icons::COPY, row.right() - 18.0, row.cy(), 13.0, ink::TERTIARY.mix(Color::WHITE, t));
            ui.tip(row, resp, "Copy");
            if resp.clicked {
                self.acts.push(Act::Value(value));
            }
            y += 36.0;
        }
    }

    fn link(&mut self, ui: &mut Ui, c: &Clip, r: Rect) {
        let state = self.v.pages.iter().find(|p| p.0 == c.text).map(|p| &p.1);
        let (title, text, image) = match state {
            Some(Visit::Page { title, text, image }) => (title.as_str(), text.as_str(), image.as_ref()),
            _ => ("", "", None),
        };
        let about = if text.is_empty() { 0.0 } else { ui.g.paragraph_height(text, r.w, font(12.0, 400)).min(33.0) + 8.0 };
        let stage = rect(r.x, r.y, r.w, r.h - 46.0 - about);
        ui.g.fill_round(stage, 12.0, Color(0.0, 0.0, 0.0, 0.35));
        let (x, y) = (stage.cx(), stage.cy());
        let quiet = |ui: &mut Ui, s: &str, y: f32| ui.g.text(s, rect(stage.x, y - 9.0, stage.w, 18.0), font(12.0, 400), ink::SECONDARY, Align::Center);
        if let Some(b) = image {
            // Small pictures (icons, logos) are shown whole instead of blown up.
            if b.w < stage.w * 0.6 {
                ui.g.image(b, fit(b, stage.inset(24.0, 24.0)), 10.0);
            } else {
                ui.g.image(b, stage, 12.0);
            }
        } else {
            ui.g.icon(GLOBE, x, y - 16.0, 28.0, tint(c));
            let hidden = looks_private(&c.text);
            match state {
                Some(Visit::Loading) => quiet(ui, "Loading preview…", y + 18.0),
                Some(Visit::Nothing) => quiet(ui, "No preview for this one", y + 18.0),
                Some(_) => {}
                None if self.previews && !hidden && !self.private => {
                    // Going through the list quickly loads nothing. Resting on a link does.
                    let rested = self.v.shown.as_ref().map_or(0.0, |s| s.since.elapsed().as_secs_f32());
                    if rested >= 0.35 {
                        self.acts.push(Act::Load(c.text.clone()));
                    } else {
                        ui.wake_in(0.355 - rested);
                    }
                }
                None => {
                    let w = ui.chip_width("Load preview");
                    if ui.chip(id("clip-load", 0), x - w / 2.0, y + 24.0, "Load preview", Look::Plain) {
                        self.acts.push(Act::Load(c.text.clone()));
                    }
                    if hidden {
                        quiet(ui, "This link may be private, so Peekaboo hasn't opened it.", y + 54.0);
                    }
                }
            }
        }
        ui.g.stroke_round(stage, 12.0, 1.0, ink::HAIRLINE);
        let w = ui.chip_width("Open");
        let y = stage.bottom() + 10.0;
        if ui.chip(id("clip-open", 0), r.right() - w, y + 18.0, "Open", Look::Plain) {
            self.acts.push(Act::Open(c.id));
        }
        let host = site(&c.text);
        let room = r.w - w - 12.0;
        ui.g.text(if title.is_empty() { &host } else { title }, rect(r.x, y, room, 19.0), font(14.0, 600), ink::PRIMARY, Align::Left);
        ui.g.text(&c.text, rect(r.x, y + 19.0, room, 17.0), font(12.0, 400), ink::SECONDARY, Align::Left);
        if about > 0.0 {
            let box_ = rect(r.x, y + 42.0, r.w, about - 6.0);
            ui.clip(box_, |ui| {
                ui.g.paragraph(text, box_, font(12.0, 400), ink::SECONDARY, Align::Left);
            });
        }
    }

    fn file(&mut self, ui: &mut Ui, c: &Clip, r: Rect) {
        let Some(path) = c.files.first() else { return };
        let info = self.v.shown.as_ref().and_then(|s| s.files.first());
        let (there, size) = info.map_or((true, None), |i| (i.there, i.size));
        let stage = rect(r.x, r.y, r.w, r.h - 92.0);
        let picture = if there { self.images.thumb(path, 480) } else { None };
        match picture.or_else(|| self.images.icon(path, 64)) {
            Some(b) => {
                let big = b.w > 200.0 || b.h > 200.0;
                let at = fit(&b, if big { stage } else { stage.centered(96.0, 96.0) });
                ui.g.image(&b, at, if big { 8.0 } else { 0.0 });
            }
            None => ui.g.icon(icons::DOCUMENT, stage.cx(), stage.cy(), 56.0, ink::TERTIARY),
        }
        let y = stage.bottom() + 12.0;
        ui.g.text(&c.text, rect(r.x, y, r.w, 20.0), font(14.0, 600), ink::PRIMARY, Align::Center);
        let dir = std::path::Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let line = size.map_or(dir.clone(), |n| format!("{} · {dir}", sys::bytes(n)));
        ui.g.text(&line, rect(r.x, y + 21.0, r.w, 18.0), font(12.0, 400), ink::SECONDARY, Align::Center);
        self.reveal(ui, c, r, there);
    }

    fn reveal(&mut self, ui: &mut Ui, c: &Clip, r: Rect, there: bool) {
        let y = r.bottom() - 15.0;
        if !there {
            return ui.g.text("Moved or deleted", rect(r.x, y - 13.0, r.w, 26.0), font(12.0, 500), ink::ALARM, Align::Center);
        }
        let w = ui.chip_width("Show in File Explorer");
        if ui.chip(id("clip-reveal", 0), r.cx() - w / 2.0, y, "Show in File Explorer", Look::Plain) {
            self.acts.push(Act::Reveal(c.id));
        }
    }

    fn files(&mut self, ui: &mut Ui, c: &Clip, area: Rect) {
        const STEP: f32 = 42.0;
        let list = rect(area.x, area.y, area.w, area.h - 50.0);
        let about = self.v.shown.as_ref().map_or(&[][..], |s| &s.files);
        ui.scroll(id("clip-files", c.id as usize), list, false, |ui, seen| {
            let first = ((seen.y - 10.0) / STEP).max(0.0) as usize;
            let last = ((seen.bottom() / STEP) as usize + 1).min(c.files.len());
            for (i, path) in c.files.iter().enumerate().take(last).skip(first) {
                let row = rect(16.0, 10.0 + i as f32 * STEP, list.w - 32.0, STEP);
                let slot = rect(row.x, row.cy() - 15.0, 30.0, 30.0);
                let info = about.get(i);
                let gone = info.is_some_and(|i| !i.there);
                let small = if gone { None } else { self.images.thumb(path, 64) };
                match small {
                    Some(b) => ui.g.image(&b, fit(&b, slot), 3.0),
                    None => ui.g.icon(icons::DOCUMENT, slot.cx(), slot.cy(), 20.0, ink::TERTIARY),
                }
                let size = if gone { "Moved or deleted".into() } else { info.and_then(|i| i.size).map_or(String::new(), sys::bytes) };
                let f = font(12.0, 400);
                let w = ui.g.width(&size, f).ceil() + 1.0;
                ui.g.text(&size, rect(row.right() - w, row.y, w, row.h), f, if gone { ink::ALARM } else { ink::SECONDARY }, Align::Right);
                ui.g.text(&sys::file_name(path), rect(row.x + 42.0, row.y, row.w - 54.0 - w, row.h), font(13.5, 400), ink::PRIMARY, Align::Left);
            }
            20.0 + c.files.len() as f32 * STEP
        });
        let there = about.is_empty() || about.iter().any(|i| i.there);
        self.reveal(ui, c, area.inset(16.0, 10.0), there);
    }

    // -- along the bottom --

    fn footer(&mut self, ui: &mut Ui) {
        let y = H - FOOT / 2.0 + 0.5;
        if let Some((toast, at)) = self.v.toast {
            let left = 1.4 - at.elapsed().as_secs_f32();
            if left > 0.0 {
                ui.g.icon(icons::CHECK, 27.0, y, 13.0, ink::FOCUS);
                ui.g.text(toast, rect(40.0, y - 12.0, 120.0, 24.0), font(12.0, 600), ink::FOCUS, Align::Left);
                ui.wake_in(left + 0.01);
            } else {
                self.v.toast = None;
            }
        }
        if self.v.toast.is_none() && self.v.deleted.is_some() {
            ui.g.text("Deleted", rect(20.0, y - 12.0, 60.0, 24.0), font(12.0, 400), ink::SECONDARY, Align::Left);
            let w = action_width(ui, "Undo", "Ctrl+Z");
            if action(ui, id("clip-undo", 0), rect(68.0, y - 15.0, w, 30.0), "Undo", "Ctrl+Z", false) {
                self.acts.push(Act::Undo);
            }
        }
        let Some(r) = self.v.rows.get(self.v.sel) else { return };
        let (cid, pinned) = (r.id, self.items[r.at].pinned);
        let paste = self.v.into.as_ref().map_or("Paste".into(), |t| format!("Paste into {}", t.name));
        let mut right = W - 12.0;
        let buttons = [
            (paste.as_str(), "Enter", Act::Paste(cid)),
            ("Copy", "Ctrl+Enter", Act::Copy(cid)),
            (if pinned { "Unpin" } else { "Pin" }, "Ctrl+P", Act::Pin(cid)),
            ("Delete", "Del", Act::Delete(cid)),
        ];
        for (i, (title, keys, act)) in buttons.into_iter().enumerate() {
            let w = action_width(ui, title, keys);
            right -= w;
            if action(ui, id("clip-action", i), rect(right, y - 15.0, w, 30.0), title, keys, i == 0) {
                self.acts.push(act);
            }
            right -= 4.0;
        }
    }
}

/// The largest box of the picture's shape inside `r`, never blown up more than it can take.
fn fit(b: &Bmp, r: Rect) -> Rect {
    let k = (r.w / b.w).min(r.h / b.h).min(1.5);
    r.centered(b.w * k, b.h * k)
}

fn action_width(ui: &mut Ui, title: &str, keys: &str) -> f32 {
    ui.g.width(title, font(12.5, 600)).ceil().min(210.0) + ui.g.width(keys, font(11.0, 600)).ceil() + 31.0
}

/// A button that also teaches its key.
fn action(ui: &mut Ui, bid: Id, r: Rect, title: &str, keys: &str, main: bool) -> bool {
    let resp = ui.zone(bid, r);
    let h = ui.ease(bid, if resp.hover { 1.0 } else { 0.0 }, 0.14);
    let press = ui.ease(bid ^ 0x51, if resp.down { 1.0 } else { 0.0 }, 0.12);
    let (fill, ink, soft) = if main {
        (Color::white(0.9 + 0.1 * h), Color::BLACK, Color(0.0, 0.0, 0.0, 0.55))
    } else {
        (Color::white(0.12 * h), ink::PRIMARY, ink::SECONDARY)
    };
    ui.g.push_scale(1.0 - 0.04 * press, r.cx(), r.cy());
    if fill.3 > 0.0 {
        ui.g.fill_round(r, 9.0, fill);
    }
    let kw = ui.g.width(keys, font(11.0, 600)).ceil() + 1.0;
    ui.g.text(title, rect(r.x + 11.0, r.y, r.w - 29.0 - kw + 1.0, r.h), font(12.5, if main { 600 } else { 500 }), ink, Align::Left);
    ui.g.text(keys, rect(r.right() - 11.0 - kw, r.y + 0.5, kw, r.h), font(11.0, 600), soft, Align::Right);
    ui.g.pop();
    resp.clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: u64, kind: ClipKind, text: &str, ago: f64) -> Clip {
        Clip { id, kind, text: text.into(), files: vec![], image: None, size: (0, 0), app: None, at: sys::now() - ago, pinned: false, words: None }
    }
    fn open(items: Vec<Clip>) -> Clipboard {
        let mut c = Clipboard::default();
        c.items = items;
        c.view = Some(Box::new(View::new(0, None)));
        c.refilter(None);
        c
    }
    fn found(c: &mut Clipboard, query: &str, filter: Filter) -> Vec<u64> {
        let v = c.view.as_mut().unwrap();
        (v.query, v.filter) = (query.into(), filter);
        c.refilter(None);
        c.view.as_ref().unwrap().rows.iter().map(|r| r.id).collect()
    }

    #[test]
    fn finds_and_orders_clips() {
        let mut c = open(vec![
            clip(1, ClipKind::Text, "Café in Zürich", 10.0),
            clip(2, ClipKind::Link, "https://example.com/cafe", 5.0),
            Clip { pinned: true, ..clip(3, ClipKind::Text, "Old but pinned", 9e5) },
            Clip { words: Some("Total 42 euros".into()), ..clip(4, ClipKind::Image, "10 × 10", 20.0) },
            Clip { files: vec!["C:\\Reports\\June.docx".into()], ..clip(5, ClipKind::File, "June.docx", 4e5) },
        ]);
        assert_eq!(found(&mut c, "", Filter::All), [3, 2, 1, 4, 5]);
        assert_eq!(c.view.as_ref().unwrap().heads[0].1, "Pinned");
        assert_eq!(found(&mut c, "CAFE", Filter::All), [2, 1]);
        assert_eq!(found(&mut c, "zurich cafe", Filter::All), [1]);
        assert_eq!(found(&mut c, "42", Filter::All), [4]);
        assert_eq!(found(&mut c, "reports", Filter::All), [5]);
        assert_eq!(found(&mut c, "", Filter::Only(ClipKind::Link)), [2]);
        assert_eq!(found(&mut c, "", Filter::Pinned), [3]);
        assert!(found(&mut c, "nothing like it", Filter::All).is_empty() && c.chosen().is_none());
        // The chosen clip stays chosen when others arrive.
        found(&mut c, "", Filter::All);
        c.items.insert(0, clip(6, ClipKind::Text, "new", 0.0));
        c.refilter(Some(1));
        assert_eq!(c.chosen().unwrap().id, 1);
        assert_eq!(c.view.as_ref().unwrap().shown.as_ref().unwrap().id, 1);
    }

    #[test]
    fn long_text_splits_without_losing_any() {
        let lines: String = (0..500).map(|i| format!("  line {i} é\r\n")).collect();
        let one = "a日😀".repeat(5000);
        for s in [lines.as_str(), &one, "short", "\n\n  indented\nend\n\n"] {
            let parts = split(s);
            let got: String = parts.iter().map(|p| &s[p.range.clone()]).collect();
            let bare = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            assert_eq!(bare(&got), bare(s));
            assert!(parts.iter().all(|p| p.range.len() < 2500));
        }
        assert_eq!(split("\n\n  indented\nend\n\n")[0].range, 2..16);
        assert!(split("").is_empty() && split(" \n ").is_empty());
    }

    #[test]
    fn tells_code_from_writing() {
        assert!(is_code("fn main() {\n    run();\n}"));
        assert!(is_code("{\"a\": 1}"));
        assert!(is_code("git commit -m \"x\""));
        assert!(!is_code("Let me know when you're free.\nThanks!"));
        assert!(!is_code("[see the notes]"));
        assert!(!is_code(""));
    }

    #[test]
    fn labels_and_values() {
        assert_eq!(label(&clip(1, ClipKind::Link, "https://www.Example.com/a/", 0.0)), "example.com/a");
        assert_eq!(label(&clip(1, ClipKind::Text, "\n\n  two\twords\nmore", 0.0)), "two words");
        assert_eq!(hsl(255, 0, 0), (0, 100, 50));
        assert_eq!(hsl(58, 123, 255), (220, 100, 61));
        assert_eq!(hsl(128, 128, 128), (0, 0, 50));
        assert_eq!(when(sys::now() - 300.0), "5 minutes ago");
        assert_eq!(when(sys::now() - 65.0), "1 minute ago");
        assert_eq!(when(sys::now() - 5.0 * 86400.0), "5 days ago");
    }
}
