//! Undo: apps the person closed and files they moved, renamed or deleted in File Explorer.
//!
//! Only names and places are kept, never what is inside a file, on this PC and for as long
//! as the settings say. Nothing polls. Windows tells us when a program we once saw in front
//! ends, and one thread sleeps until something in the person's own folders changes its name.

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{w, BOOL, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{post, App, Ev, Kind};
use crate::sys::{self, Shared};

/// Where Windows keeps apps from the Store, as something that can be opened.
const APPS_FOLDER: &str = "shell:AppsFolder\\";
/// Things done this close together were done in one go.
const TOGETHER: f64 = 1.5;
const MOST_MOVES: usize = 500;
const MOST_ACTIONS: usize = 200;
const MOST_APPS: usize = 64;

// ---- what is remembered -------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum What {
    Closed,
    Moved,
    Renamed,
    Deleted,
}

/// For something deleted, `to` is where it lies in the Recycle Bin.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Move {
    pub from: String,
    pub to: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Action {
    pub id: u64,
    pub what: What,
    pub name: String,
    /// Path of the program, or `shell:AppsFolder\…` for a Store app.
    pub app: Option<String>,
    pub moves: Vec<Move>,
    pub at: f64,
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self.what {
            What::Closed => "Closed",
            What::Moved => "Moved",
            What::Renamed => "Renamed",
            What::Deleted => "Deleted",
        }
    }
    pub fn undo_label(&self) -> &'static str {
        match self.what {
            What::Closed => "Reopen",
            What::Moved => "Put back",
            What::Renamed => "Rename back",
            What::Deleted => "Restore",
        }
    }
}

/// Something the file watcher saw.
pub struct Found {
    pub what: What,
    pub mv: Move,
}

/// A program that ended.
pub struct ClosedApp {
    pub app: String,
    pub name: String,
}

/// How undoing one action went. `left` is what is still out of place.
pub struct Outcome {
    pub id: u64,
    pub error: Option<String>,
    pub left: Vec<Move>,
}

pub struct Recents {
    /// Newest first.
    pub actions: Vec<Action>,
    next: u64,
    /// Being put back right now.
    undoing: Vec<Action>,
    /// Undo was pressed again before the last one finished.
    again: u32,
    /// Stops the file watcher.
    watching: Option<Arc<Event>>,
    unsaved: Arc<Mutex<Option<Vec<Action>>>>,
}

impl Recents {
    pub fn load() -> Recents {
        let list = std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok());
        Recents::new(list.unwrap_or_default())
    }

    fn new(actions: Vec<Action>) -> Recents {
        let next = actions.iter().map(|a| a.id).max().unwrap_or(0) + 1;
        Recents { actions, next, undoing: vec![], again: 0, watching: None, unsaved: Arc::default() }
    }

    fn add(&mut self, what: What, name: String, app: Option<String>, moves: Vec<Move>, at: f64) {
        self.actions.insert(0, Action { id: self.next, what, name, app, moves, at });
        self.next += 1;
        self.actions.truncate(MOST_ACTIONS);
    }

    /// Things moved together (a multiple selection) come back together.
    fn record(&mut self, found: Vec<Found>, now: f64) {
        for Found { what, mv } in found {
            let together = self.actions.first_mut().filter(|a| {
                a.what == what
                    && (0.0..TOGETHER).contains(&(now - a.at))
                    && a.moves.len() < MOST_MOVES
                    && a.moves.last().is_some_and(|last| parent(&last.to) == parent(&mv.to))
                    && !self.undoing.iter().any(|u| u.id == a.id)
            });
            if let Some(a) = together {
                a.moves.push(mv);
                a.at = now;
                a.name = name_for(what, &a.moves);
            } else {
                self.add(what, name_for(what, std::slice::from_ref(&mv)), None, vec![mv], now);
            }
        }
    }

    /// Writes the list shortly, so several changes in a row are written once.
    fn save(&self) {
        let waiting = self.unsaved.lock().unwrap().replace(self.actions.clone()).is_some();
        if !waiting {
            let unsaved = self.unsaved.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(600));
                write_out(&unsaved);
            });
        }
    }
}

impl Drop for Recents {
    fn drop(&mut self) {
        if let Some(stop) = self.watching.take() {
            stop.set();
        }
        write_out(&self.unsaved);
    }
}

fn file() -> std::path::PathBuf {
    sys::data_dir().join("undo.json")
}

fn write_out(unsaved: &Mutex<Option<Vec<Action>>>) {
    // One at a time, so an older list can't land on top of a newer one.
    static WRITING: Mutex<()> = Mutex::new(());
    let _one = WRITING.lock().unwrap();
    let list = unsaved.lock().unwrap().take();
    if let Some(b) = list.and_then(|l| serde_json::to_vec(&l).ok()) {
        let _ = sys::write_safely(&file(), &b);
    }
}

fn name_for(what: What, moves: &[Move]) -> String {
    match moves {
        [m] => sys::file_name(if what == What::Renamed { &m.to } else { &m.from }),
        _ => format!("{} items", moves.len()),
    }
}

impl App {
    /// Starts or stops watching to match the setting.
    pub fn recents_start(&mut self) {
        self.prune_undo();
        if self.set.undo == self.rec.watching.is_some() {
            return;
        }
        if let Some(stop) = self.rec.watching.take() {
            stop.set();
            forget_apps();
            return;
        }
        let Some(stop) = Event::new() else { return };
        let stop = Arc::new(stop);
        self.rec.watching = Some(stop.clone());
        TRACKED.lock().unwrap().on = true;
        self.foreground_changed(unsafe { GetForegroundWindow() });
        // Apps that were open before us count too.
        std::thread::spawn(|| {
            let _com = sys::Com::sta();
            for h in windows().into_iter().rev().filter(|h| is_app_window(*h) && !cloaked(*h)) {
                track_window(h);
            }
        });
        let _ = std::thread::Builder::new().name("undo".into()).stack_size(256 << 10).spawn(move || {
            let roots = personal_folders();
            let bins = recycle_folders(&roots);
            watch(&roots, &bins, &stop, &explorer_in_front, &|m| post(Ev::Moves(m)));
        });
    }

    /// Another window came to the front.
    pub fn foreground_changed(&mut self, hwnd: HWND) {
        if self.rec.watching.is_none() {
            return;
        }
        let path = sys::process_path(sys::window_pid(hwnd)).unwrap_or_default();
        let explorer = sys::file_name(&path).eq_ignore_ascii_case("explorer.exe");
        note_front(explorer);
        if explorer || hwnd.is_invalid() {
            return;
        }
        let Some(app) = track_window(hwnd) else { return };
        // It is open again, so there is nothing left to bring back.
        let n = self.rec.actions.len();
        self.rec.actions.retain(|a| a.app.as_ref() != Some(&app));
        if self.rec.actions.len() != n {
            self.undo_changed();
        }
    }

    pub fn app_closed(&mut self, a: ClosedApp) {
        if !self.set.undo || self.privacy.on || shutting_down() {
            return;
        }
        self.rec.actions.retain(|x| x.app.as_ref() != Some(&a.app));
        self.rec.add(What::Closed, a.name, Some(a.app), vec![], sys::now());
        self.undo_changed();
    }

    pub fn files_moved(&mut self, m: Vec<Found>) {
        if !self.set.undo || self.privacy.on || m.is_empty() {
            return;
        }
        self.rec.record(m, sys::now());
        self.undo_changed();
    }

    fn undo_changed(&mut self) {
        self.rec.save();
        self.redraw(Kind::Island);
    }

    pub fn undo_last(&mut self) {
        if !self.rec.undoing.is_empty() {
            self.rec.again += 1;
            return;
        }
        match self.rec.actions.first().map(|a| a.id) {
            Some(id) => self.undo(vec![id]),
            None if self.set.undo => {
                self.notice("Nothing to undo", "Close an app or move a file in File Explorer, and it'll wait here.", "undo")
            }
            None => self.notice("Nothing to undo", "Turn on Undo in Peekaboo settings.", "undo"),
        }
    }

    pub fn undo(&mut self, ids: Vec<u64>) {
        if !self.rec.undoing.is_empty() {
            return;
        }
        let list: Vec<Action> = self.rec.actions.iter().filter(|a| ids.contains(&a.id)).cloned().collect();
        if list.is_empty() {
            return;
        }
        self.rec.undoing = list.clone();
        self.tip_used("undo");
        std::thread::spawn(move || {
            let _com = sys::Com::sta();
            post(Ev::Undone(list.iter().map(undo_one).collect()));
        });
    }

    pub fn undo_done(&mut self, o: Vec<Outcome>) {
        let asked = std::mem::take(&mut self.rec.undoing);
        let (mut done, mut problem, mut failed) = (vec![], None, 0);
        for out in o {
            let Some(a) = asked.iter().find(|a| a.id == out.id) else { continue };
            let keep = match out.error {
                None => {
                    done.push(a);
                    false
                }
                Some(why) => {
                    problem.get_or_insert((why, a));
                    failed += 1;
                    match &a.app {
                        Some(app) => installed(app),
                        None => !out.left.is_empty(),
                    }
                }
            };
            if !keep {
                self.rec.actions.retain(|x| x.id != out.id);
            } else if let Some(x) = self.rec.actions.iter_mut().find(|x| x.id == out.id && x.what != What::Closed) {
                x.name = name_for(x.what, &out.left);
                x.moves = out.left;
            }
        }
        self.undo_changed();

        let again = std::mem::take(&mut self.rec.again);
        match (&done[..], &problem) {
            ([], Some((why, a))) => {
                self.notice(if a.moves.len() > 1 { "Couldn't undo everything" } else { "Couldn't undo" }, why, "undo")
            }
            ([], None) => {}
            ([first, ..], _) => {
                let title = match (done.len(), first.what) {
                    (2.., _) => format!("{} things undone", done.len()),
                    (_, What::Closed) => format!("{} is back", first.name),
                    _ => "Back where it was".into(),
                };
                let detail = match (&problem, first.moves.as_slice()) {
                    (Some((why, _)), _) if failed == 1 => format!("One thing couldn't be undone. {why}"),
                    (Some((why, _)), _) => format!("{failed} things couldn't be undone. {why}"),
                    _ if done.len() > 1 => done.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "),
                    (_, []) => "Reopened".into(),
                    (_, [m]) => short(&m.from),
                    _ => first.name.clone(),
                };
                self.notice(&title, &detail, "undo");
            }
        }
        if again > 0 && problem.is_none() && !self.rec.actions.is_empty() {
            self.rec.again = again - 1;
            self.undo_last();
        }
    }

    pub fn forget(&mut self, id: u64) {
        self.rec.actions.retain(|a| a.id != id);
        self.undo_changed();
    }

    pub fn clear_undo(&mut self) {
        self.rec.actions.clear();
        self.undo_changed();
    }

    /// Drops what is too old to keep.
    pub fn prune_undo(&mut self) {
        let (n, cutoff) = (self.rec.actions.len(), self.set.history_cutoff());
        self.rec.actions.retain(|a| a.at > cutoff);
        self.rec.actions.truncate(MOST_ACTIONS);
        if self.rec.actions.len() != n {
            self.undo_changed();
        }
    }
}

/// "Documents\Work\plan.docx" rather than the whole path.
fn short(path: &str) -> String {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let rest = path.get(home.len()..).filter(|r| r.starts_with('\\') && !home.is_empty() && within(path, &home));
    rest.map_or(path, |r| &r[1..]).to_string()
}

// ---- putting things back ------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Why {
    Gone,
    Taken,
    NoFolder,
    InUse,
    Blocked,
}

impl Why {
    fn text(self) -> &'static str {
        match self {
            Why::Gone => "It's been moved or deleted since.",
            Why::Taken => "Something with the same name is already there.",
            Why::NoFolder => "The folder it came from is gone.",
            Why::InUse => "It's open in an app. Close it there and try again.",
            Why::Blocked => "Windows didn't allow it. You can move it back in File Explorer.",
        }
    }
    fn from(e: &std::io::Error) -> Why {
        match WIN32_ERROR(e.raw_os_error().unwrap_or(0) as u32) {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Why::Gone,
            ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS => Why::Taken,
            ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => Why::InUse,
            _ => Why::Blocked,
        }
    }
}

fn undo_one(a: &Action) -> Outcome {
    if a.what == What::Closed {
        return Outcome { id: a.id, error: reopen(a).err(), left: vec![] };
    }
    let (mut left, mut failed, mut why, mut folders) = (vec![], 0, None, vec![]);
    for m in a.moves.iter().rev() {
        match put_back(m) {
            Ok(()) => {
                for f in [parent(&m.from), parent(&m.to)] {
                    if !folders.contains(&f) {
                        folders.push(f);
                    }
                }
            }
            Err(e) => {
                failed += 1;
                why.get_or_insert(e);
                if e != Why::Gone {
                    left.push(m.clone());
                }
            }
        }
    }
    left.reverse();
    // Open folder windows refresh at once, and the Recycle Bin's picture stays right.
    for f in folders {
        let path = HSTRING::from(f);
        unsafe { SHChangeNotify(SHCNE_UPDATEDIR, SHCNF_PATHW, Some(path.as_ptr() as *const c_void), None) };
    }
    let error = why.map(|w| match a.moves.len() {
        1 => w.text().to_string(),
        n => format!("{failed} of {n} couldn't go back. {}", w.text()),
    });
    Outcome { id: a.id, error, left }
}

fn installed(app: &str) -> bool {
    if app.starts_with(APPS_FOLDER) {
        crate::media::shell_name(app).is_some()
    } else {
        Path::new(app).is_file()
    }
}

fn reopen(a: &Action) -> Result<(), String> {
    let app = a.app.as_deref().unwrap_or_default();
    if !installed(app) {
        Err(format!("{} isn't on this PC any more.", a.name))
    } else if !sys::open(app) {
        Err(format!("{} didn't open.", a.name))
    } else {
        Ok(())
    }
}

/// Never replaces anything: if the old place is taken, the file stays where it is.
fn put_back(m: &Move) -> Result<(), Why> {
    // Changing only capitals looks taken, because it is the same file.
    let same = m.from.to_lowercase() == m.to.to_lowercase();
    if !present(&m.to) {
        return Err(Why::Gone);
    }
    if !same && present(&m.from) {
        return Err(Why::Taken);
    }
    if !present(parent(&m.from)) {
        return Err(Why::NoFolder);
    }
    let back = Move { from: m.to.clone(), to: m.from.clone() };
    OURS.lock().unwrap().push((back.clone(), None));
    let r = move_path(&back.from, &back.to);
    // The news about it arrives a moment later.
    let until = Instant::now() + Duration::from_secs(5);
    for o in OURS.lock().unwrap().iter_mut().filter(|o| o.0 == back) {
        o.1 = Some(until);
    }
    r.map_err(|e| Why::from(&e))?;
    if let Some(record) = beside(&m.to, "$R", "$I") {
        let _ = std::fs::remove_file(record);
    }
    Ok(())
}

fn move_path(from: &str, to: &str) -> std::io::Result<()> {
    let r = unsafe { MoveFileExW(&long(from), &long(to), MOVEFILE_COPY_ALLOWED) };
    let Err(e) = r else { return Ok(()) };
    if Path::new(from).is_dir() && volume(from) != volume(to) {
        return move_folder_across(Path::new(from), Path::new(to));
    }
    Err(std::io::Error::from_raw_os_error(e.code().0 & 0xffff))
}

/// Windows won't move a folder to another drive in one go. Copy all of it, and only then
/// take the first one away, so a failure half way loses nothing.
fn move_folder_across(from: &Path, to: &Path) -> std::io::Result<()> {
    fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::create_dir(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            let (kind, target) = (e.file_type()?, to.join(e.file_name()));
            if kind.is_dir() {
                copy(&e.path(), &target)?;
            } else if kind.is_file() {
                std::fs::copy(e.path(), &target)?;
            } else {
                return Err(std::io::ErrorKind::Unsupported.into()); // a link to somewhere else
            }
        }
        Ok(())
    }
    if to.exists() {
        return Err(std::io::Error::from_raw_os_error(ERROR_ALREADY_EXISTS.0 as i32));
    }
    if let Err(e) = copy(from, to) {
        let _ = std::fs::remove_dir_all(to);
        return Err(e);
    }
    std::fs::remove_dir_all(from)
}

/// Moves Peekaboo is making itself, so they aren't taken for something the person did.
/// Without a time, it is still going on.
static OURS: Mutex<Vec<(Move, Option<Instant>)>> = Mutex::new(vec![]);

fn is_ours(m: &Move) -> bool {
    let mut list = OURS.lock().unwrap();
    let now = Instant::now();
    list.retain(|o| o.1.map_or(true, |until| now < until));
    list.iter().any(|(o, _)| within(&m.from, &o.from) && within(&m.to, &o.to))
}

// ---- paths --------------------------------------------------------------------------

fn parent(path: &str) -> &str {
    path.rfind('\\').map_or("", |i| &path[..if i == 2 { 3 } else { i }])
}

/// True for the folder itself and anything in it.
fn within(path: &str, folder: &str) -> bool {
    let (p, f) = (path.to_lowercase(), folder.to_lowercase());
    p.strip_prefix(f.trim_end_matches('\\')).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// Very long paths need a prefix.
fn long(path: &str) -> HSTRING {
    if path.len() >= 240 && path.as_bytes()[1] == b':' {
        HSTRING::from(format!(r"\\?\{path}"))
    } else {
        HSTRING::from(path)
    }
}

fn present(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// "C:\", or wherever the drive this is on begins.
fn volume(path: &str) -> String {
    let mut b = [0u16; 300];
    let ok = unsafe { GetVolumePathNameW(&long(path), &mut b) }.is_ok();
    if ok { sys::from_wide(&b) } else { String::new() }
}

/// The Recycle Bin keeps two files for each thing: `$R…` is the thing, `$I…` says where it was.
fn beside(path: &str, this: &str, other: &str) -> Option<String> {
    let name = path.rsplit('\\').next()?.strip_prefix(this)?;
    Some(format!("{}\\{other}{name}", parent(path).trim_end_matches('\\')))
}

/// Leaves out hidden folders, half-finished downloads, and places full of files nobody
/// put there by hand. `base` is how much of the path to take for granted.
fn personal(path: &str, base: usize) -> bool {
    const PARTIAL: [&str; 6] = [".tmp", ".crdownload", ".part", ".partial", ".download", ".opdownload"];
    path.get(base..).is_some_and(|rest| {
        rest.split('\\').all(|p| {
            let p = p.to_lowercase();
            !(p.starts_with('.') || p.starts_with("~$") || p == "node_modules" || p == "$recycle.bin")
                && !PARTIAL.iter().any(|e| p.ends_with(e))
        })
    })
}

fn is_hidden(path: &str) -> bool {
    let a = unsafe { GetFileAttributesW(&long(path)) };
    a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_HIDDEN.0 != 0
}

/// Whether the thing, or a folder it is in, is hidden.
fn tucked_away(path: &str, base: usize) -> bool {
    let mut p = path;
    while p.len() > base.max(3) {
        if is_hidden(p) {
            return true;
        }
        p = parent(p);
    }
    false
}

// ---- files --------------------------------------------------------------------------

/// Something that appeared in or vanished from a folder. A move is one of each.
#[derive(Clone, Debug)]
struct Seen {
    added: bool,
    path: String,
    base: usize,
    vol: u32,
    id: i64,
    size: i64,
    written: i64,
    dir: bool,
    at: Instant,
    /// Inside a folder that is itself arriving from another drive.
    nested: bool,
}

/// How long the two halves of a move may be apart.
const NEAR: Duration = Duration::from_secs(3);
/// Moving to another drive is a copy: the new file appears first, and the old one goes when it's done.
const FAR: Duration = Duration::from_secs(600);

/// Finds moves among things appearing and vanishing.
struct Finder {
    halves: Vec<Seen>,
    /// The folders are on more than one drive.
    drives: bool,
}

impl Finder {
    /// Returns the old and new place when `s` completes a move. While File Explorer isn't
    /// in front nothing new is waited for, but what it already started may still finish.
    fn add(&mut self, mut s: Seen, front: bool) -> Option<(Seen, Seen)> {
        let (now, drives) = (s.at, self.drives);
        self.halves.retain(|x| {
            let keep = if drives && x.added && !x.nested { FAR } else { NEAR };
            // Something just created and moved straight away isn't new any more.
            now - x.at < keep && !(x.added && !s.added && x.path == s.path)
        });
        if let Some(i) = self.halves.iter().position(|x| pair(x, &s)) {
            let other = self.halves.remove(i);
            let (from, to) = if s.added { (other, s) } else { (s, other) };
            // The folder it is part of will be found as a whole.
            let part = from.vol != to.vol && to.nested;
            return (!part && from.path != to.path).then_some((from, to));
        }
        if front {
            s.nested = drives && s.added && self.halves.iter().any(|x| x.added && x.dir && within(&s.path, &x.path));
            if self.halves.len() >= 2000 {
                self.halves.remove(0);
            }
            self.halves.push(s);
        }
        None
    }

    fn renamed(&mut self, from: &str, to: &str) {
        for x in self.halves.iter_mut().filter(|x| x.path == from) {
            x.path = to.into();
        }
    }
}

fn pair(a: &Seen, b: &Seen) -> bool {
    let (gone, new) = match (a.added, b.added) {
        (false, true) => (a, b),
        (true, false) => (b, a),
        _ => return false,
    };
    let soon = a.at.max(b.at) - a.at.min(b.at) < NEAR;
    let known = |id: i64| id != 0 && id != -1;
    if gone.vol == new.vol && known(gone.id) && known(new.id) {
        return soon && gone.id == new.id;
    }
    if gone.vol == new.vol && !soon || gone.dir != new.dir {
        return false;
    }
    if !sys::file_name(&gone.path).eq_ignore_ascii_case(&sys::file_name(&new.path)) {
        return false;
    }
    // The copy keeps the size and date. Some drives only store even seconds.
    gone.dir
        || std::fs::metadata(&new.path).is_ok_and(|m| {
            m.file_size() == gone.size as u64 && m.last_write_time().abs_diff(gone.written as u64) <= 20_000_000
        })
}

/// Where something in the Recycle Bin came from: the contents of an `$I…` file. That is a
/// version, the size, the time, and the old path, either in a fixed 260 characters (1) or
/// with its length in front (2, since Windows 10). None if it isn't all there yet.
fn old_place(b: &[u8]) -> Option<String> {
    let path = match u64::from_le_bytes(b.get(..8)?.try_into().ok()?) {
        1 => b.get(24..24 + 520)?,
        2 => {
            let n = u32::from_le_bytes(b.get(24..28)?.try_into().ok()?) as usize;
            b.get(28..28 + n.checked_mul(2).filter(|n| *n < 1 << 17)?)?
        }
        _ => return None,
    };
    let wide: Vec<u16> = path.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let s = sys::from_wide(&wide);
    (s.len() > 3).then_some(s)
}

/// A manual-reset event.
struct Event(HANDLE);
unsafe impl Send for Event {}
unsafe impl Sync for Event {}
impl Event {
    fn new() -> Option<Event> {
        unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok().map(Event)
    }
    fn set(&self) {
        let _ = unsafe { SetEvent(self.0) };
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// One folder Windows reports changes for.
struct Watch {
    dir: HANDLE,
    ready: Event,
    // Both are written to by Windows while a request is open, so they must not move.
    io: Box<OVERLAPPED>,
    buf: Box<[u64]>,
    root: String,
    vol: u32,
    bin: bool,
    open: bool,
    /// The first half of a rename.
    old: Option<String>,
}

impl Watch {
    fn new(root: &str, bin: bool) -> Option<Watch> {
        unsafe {
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
            let how = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED;
            let ready = Event::new()?;
            let dir = CreateFileW(&long(root), FILE_LIST_DIRECTORY.0, share, None, OPEN_EXISTING, how, None).ok()?;
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            let _ = GetFileInformationByHandle(dir, &mut info);
            let mut w = Watch {
                dir,
                ready,
                io: Box::default(),
                buf: vec![0; 4096].into(), // 32 KB
                root: root.trim_end_matches('\\').into(),
                vol: info.dwVolumeSerialNumber,
                bin,
                open: false,
                old: None,
            };
            w.ask().then_some(w)
        }
    }

    /// Asks for the next changes. Windows collects them between requests, so none are lost.
    fn ask(&mut self) -> bool {
        *self.io = OVERLAPPED { hEvent: self.ready.0, ..Default::default() };
        let names = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME;
        self.open = unsafe {
            ReadDirectoryChangesExW(
                self.dir,
                self.buf.as_mut_ptr() as *mut c_void,
                (self.buf.len() * 8) as u32,
                !self.bin,
                names,
                None,
                Some(&mut *self.io),
                None,
                ReadDirectoryNotifyExtendedInformation,
            )
        }
        .is_ok();
        self.open
    }

    /// The changes that just arrived and what kind each is. None if the folder is gone.
    fn read(&mut self) -> Option<Vec<(FILE_ACTION, Seen)>> {
        let mut n = 0;
        self.open = false;
        unsafe { GetOverlappedResult(self.dir, &*self.io, &mut n, false) }.ok()?;
        let bytes = unsafe { std::slice::from_raw_parts(self.buf.as_ptr() as *const u8, n as usize) };
        const HEAD: usize = std::mem::offset_of!(FILE_NOTIFY_EXTENDED_INFORMATION, FileName);
        let (mut list, mut at) = (vec![], 0);
        while let Some(head) = bytes.get(at..at + HEAD) {
            // Copied out, because Windows doesn't line the entries up for 64-bit numbers.
            let mut e = FILE_NOTIFY_EXTENDED_INFORMATION::default();
            unsafe { std::ptr::copy_nonoverlapping(head.as_ptr(), &mut e as *mut _ as *mut u8, HEAD) };
            let Some(name) = bytes.get(at + HEAD..at + HEAD + e.FileNameLength as usize) else { break };
            let name: Vec<u16> = name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let seen = Seen {
                added: e.Action == FILE_ACTION_ADDED,
                path: format!("{}\\{}", self.root, String::from_utf16_lossy(&name)),
                base: self.root.len() + 1,
                vol: self.vol,
                id: e.FileId,
                size: e.FileSize,
                written: e.LastModificationTime,
                dir: e.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
                at: Instant::now(),
                nested: false,
            };
            list.push((e.Action, seen));
            if e.NextEntryOffset == 0 {
                break;
            }
            at += e.NextEntryOffset as usize;
        }
        Some(list)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            if self.open {
                // Windows must be done with the buffer before it is freed.
                let _ = CancelIoEx(self.dir, Some(&*self.io));
                let _ = GetOverlappedResult(self.dir, &*self.io, &mut 0, true);
            }
            let _ = CloseHandle(self.dir);
        }
    }
}

/// Sleeps until something changes in `roots` or a Recycle Bin, and sends on what the person
/// did in File Explorer. Returns once `stop` is set.
fn watch(roots: &[String], bins: &[String], stop: &Event, front: &dyn Fn() -> bool, send: &dyn Fn(Vec<Found>)) {
    let mut watches: Vec<Watch> = roots.iter().filter_map(|r| Watch::new(r, false)).collect();
    let drives = watches.iter().any(|w| w.vol != watches[0].vol);
    watches.extend(bins.iter().filter_map(|b| Watch::new(b, true)));
    let mut finder = Finder { halves: vec![], drives };
    // Records of deleted things that are still being written.
    let mut binned: Vec<(String, Instant)> = vec![];
    let (mut found, mut since) = (vec![], Instant::now());

    while !watches.is_empty() {
        let handles: Vec<HANDLE> = std::iter::once(stop.0).chain(watches.iter().map(|w| w.ready.0)).collect();
        let busy = !binned.is_empty() || !found.is_empty();
        let r = unsafe { WaitForMultipleObjects(&handles, false, if busy { 60 } else { INFINITE }) };
        let i = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if i == 0 || r == WAIT_FAILED {
            return;
        }
        let had = found.len();
        if i <= watches.len() {
            let w = &mut watches[i - 1];
            let news = w.read();
            if news.is_none() || !w.ask() {
                watches.remove(i - 1);
                continue;
            }
            let news = news.unwrap_or_default();
            if news.is_empty() {
                // Too much happened at once for Windows to list it.
                finder.halves.clear();
                w.old = None;
            }
            let front = front();
            for (action, s) in news {
                if w.bin {
                    if front && s.added && beside(&s.path, "$I", "$R").is_some() {
                        binned.push((s.path, s.at));
                    }
                } else if action == FILE_ACTION_RENAMED_OLD_NAME {
                    w.old = Some(s.path);
                } else if action == FILE_ACTION_RENAMED_NEW_NAME {
                    let Some(old) = w.old.take() else { continue };
                    finder.renamed(&old, &s.path);
                    if front && personal(&old, s.base) && personal(&s.path, s.base) && !tucked_away(&s.path, s.base) {
                        found.push(changed_place(old, s.path));
                    }
                } else if (action == FILE_ACTION_ADDED || action == FILE_ACTION_REMOVED) && personal(&s.path, s.base) {
                    if let Some((from, to)) = finder.add(s, front) {
                        if !tucked_away(&to.path, to.base) && !tucked_away(parent(&from.path), from.base) {
                            found.push(changed_place(from.path, to.path));
                        }
                    }
                }
            }
        }
        binned.retain(|(record, at)| match deleted(record, roots) {
            Some(f) => {
                found.extend(f);
                false
            }
            None => at.elapsed() < Duration::from_secs(2),
        });
        found.retain(|f| !is_ours(&f.mv));
        if had == 0 {
            since = Instant::now();
        }
        // A big selection arrives in many small pieces.
        if !found.is_empty() && (r == WAIT_TIMEOUT && binned.is_empty() || since.elapsed() > Duration::from_millis(400)) {
            send(std::mem::take(&mut found));
        }
    }
}

fn changed_place(from: String, to: String) -> Found {
    let what = if parent(&from).eq_ignore_ascii_case(parent(&to)) { What::Renamed } else { What::Moved };
    Found { what, mv: Move { from, to } }
}

/// Reads a Recycle Bin record. None if it isn't finished yet, Some(None) if it's of no interest.
fn deleted(record: &str, roots: &[String]) -> Option<Option<Found>> {
    let thing = beside(record, "$I", "$R")?;
    let from = old_place(&std::fs::read(record).ok()?)?;
    if !present(&thing) {
        return None;
    }
    let base = roots.iter().find(|r| within(&from, r)).map_or(3, |r| r.trim_end_matches('\\').len() + 1);
    let fine = personal(&from, base) && !tucked_away(parent(&from), base) && !is_hidden(&thing);
    Some(fine.then_some(Found { what: What::Deleted, mv: Move { from, to: thing } }))
}

/// The person's own folders, wherever they were moved to, leaving out any inside another.
fn personal_folders() -> Vec<String> {
    let ids: [GUID; 6] = [
        FOLDERID_Desktop,
        FOLDERID_Documents,
        FOLDERID_Downloads,
        FOLDERID_Pictures,
        FOLDERID_Music,
        FOLDERID_Videos,
    ];
    let mut list: Vec<String> =
        ids.iter().filter_map(|id| unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok().map(sys::take)).collect();
    list.sort_by_key(|p| p.len());
    let mut kept: Vec<String> = vec![];
    for p in list {
        if !p.is_empty() && !kept.iter().any(|k| within(&p, k)) {
            kept.push(p);
        }
    }
    kept
}

/// This person's part of the Recycle Bin on each drive those folders are on.
fn recycle_folders(roots: &[String]) -> Vec<String> {
    let Some(sid) = my_sid() else { return vec![] };
    let mut list: Vec<String> = vec![];
    for r in roots {
        let bin = format!("{}$Recycle.Bin\\{sid}", volume(r));
        if !list.contains(&bin) && Path::new(&bin).is_dir() {
            list.push(bin);
        }
    }
    list
}

/// The person's account number, "S-1-5-21-…".
fn my_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let (mut b, mut n) = ([0u64; 32], 0);
        let ok = GetTokenInformation(token, TokenUser, Some(b.as_mut_ptr() as *mut c_void), 256, &mut n);
        let _ = CloseHandle(token);
        ok.ok()?;
        // Revision, how many parts, a 6-byte authority, then the parts.
        let p = (*(b.as_ptr() as *const TOKEN_USER)).User.Sid.0 as *const u8;
        let authority = (2..8).fold(0u64, |a, i| a << 8 | *p.add(i) as u64);
        let mut s = format!("S-{}-{authority}", *p);
        for i in 0..*p.add(1) as usize {
            s += &format!("-{}", (p.add(8 + i * 4) as *const u32).read_unaligned());
        }
        Some(s)
    }
}

// ---- apps ---------------------------------------------------------------------------

/// When File Explorer was last in front, in milliseconds since Windows started, or MAX while it is.
/// Other apps rename files all the time while saving, so only what happens then counts.
static EXPLORER: AtomicU64 = AtomicU64::new(0);

fn note_front(explorer: bool) {
    if explorer {
        EXPLORER.store(u64::MAX, Ordering::Relaxed);
    } else if EXPLORER.load(Ordering::Relaxed) == u64::MAX {
        EXPLORER.store(unsafe { GetTickCount64() }, Ordering::Relaxed);
    }
}

fn explorer_in_front() -> bool {
    match EXPLORER.load(Ordering::Relaxed) {
        0 => false,
        u64::MAX => true,
        left => unsafe { GetTickCount64() }.saturating_sub(left) < 1500,
    }
}

/// A program Windows will tell us about when it ends.
struct Tracked {
    key: usize,
    pid: u32,
    exe: String,
    app: String,
    process: Shared<HANDLE>,
    wait: Shared<HANDLE>,
}

struct Apps {
    on: bool,
    next: usize,
    /// The one used last is at the end.
    list: Vec<Tracked>,
}

static TRACKED: Mutex<Apps> = Mutex::new(Apps { on: false, next: 0, list: vec![] });

fn shutting_down() -> bool {
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

/// Parts of Windows, and programs that would come back empty because they only run others.
const NOT_APPS: [&str; 41] = [
    "applicationframehost", "consent", "credentialuibroker", "cscript", "dllhost", "dotnet", "dwm", "electron", "explorer",
    "gamebar", "java", "javaw", "lockapp", "logonui", "mmc", "msedgewebview2", "mshta", "msiexec", "node", "openwith",
    "pickerhost", "py", "python", "pythonw", "pyw", "rundll32", "searchapp", "searchhost", "searchui", "shellexperiencehost",
    "shellhost", "sihost", "startmenuexperiencehost", "svchost", "taskhostw", "textinputhost", "werfault", "widgetboard",
    "widgets", "wscript", "wsl",
];

/// Leaves out parts of Windows, installers, and what runs from a temporary folder: those
/// can't or shouldn't be opened again.
fn worth_reopening(exe: &str) -> bool {
    let l = exe.to_lowercase();
    let name = stem(&l);
    !(NOT_APPS.contains(&name)
        || name.contains("setup")
        || name.contains("install")
        || name.starts_with("unins")
        || l.contains("\\temp\\")
        || l.contains("\\tmp\\")
        || within(&l, &std::env::temp_dir().to_string_lossy())
        || l == sys::exe().to_lowercase())
}

/// "chrome" from "C:\…\chrome.exe".
fn stem(path: &str) -> &str {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let cut = name.len().saturating_sub(4);
    if name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(".exe") { &name[..cut] } else { name }
}

/// Starts waiting for the app behind a window to end. Returns what opens that app.
fn track_window(hwnd: HWND) -> Option<String> {
    if !is_app_window(hwnd) {
        return None;
    }
    if sys::class_name(hwnd) != "ApplicationFrameWindow" {
        return track(sys::window_pid(hwnd), worth_reopening);
    }
    // The frame belongs to Windows. The app inside is another program, and just after
    // opening it may not be there yet.
    if let Some(pid) = framed(hwnd) {
        return track(pid, worth_reopening);
    }
    let h = Shared(hwnd);
    std::thread::spawn(move || {
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(400));
            if let Some(pid) = framed(h.get()) {
                track(pid, worth_reopening);
                return;
            }
        }
    });
    window_id(hwnd).map(|id| format!("{APPS_FOLDER}{id}"))
}

/// The program inside a Store app's frame.
fn framed(hwnd: HWND) -> Option<u32> {
    let inner = unsafe { FindWindowExW(Some(hwnd), None, w!("Windows.UI.Core.CoreWindow"), PCWSTR::null()) }.ok()?;
    Some(sys::window_pid(inner)).filter(|p| *p != 0)
}

fn track(pid: u32, wanted: fn(&str) -> bool) -> Option<String> {
    let mut t = TRACKED.lock().unwrap();
    if !t.on || pid == 0 || pid == std::process::id() {
        return None;
    }
    // Windows doesn't give a number to another program while we hold on to this one.
    if let Some(i) = t.list.iter().position(|x| x.pid == pid) {
        let x = t.list.remove(i);
        let app = x.app.clone();
        t.list.push(x);
        return Some(app);
    }
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let exe = sys::process_path(pid).filter(|e| wanted(e));
        t.next += 1;
        let (key, mut wait) = (t.next, HANDLE::default());
        // The callback needs the list, so it can't get ahead of us while we hold it.
        let how = WT_EXECUTEONLYONCE | WT_EXECUTELONGFUNCTION;
        let ok = exe.is_some()
            && RegisterWaitForSingleObject(&mut wait, process, Some(ended), Some(key as *const c_void), INFINITE, how).is_ok();
        let Some(exe) = exe.filter(|_| ok) else {
            let _ = CloseHandle(process);
            return None;
        };
        let app = process_id_name(process).map_or_else(|| exe.clone(), |id| format!("{APPS_FOLDER}{id}"));
        t.list.push(Tracked { key, pid, exe, app: app.clone(), process: Shared(process), wait: Shared(wait) });
        if t.list.len() > MOST_APPS {
            let oldest = t.list.remove(0);
            let_go(vec![oldest]);
        }
        Some(app)
    }
}

/// Runs on one of Windows' own threads when a tracked program ends.
unsafe extern "system" fn ended(key: *mut c_void, _: bool) {
    let mine = {
        let mut t = TRACKED.lock().unwrap();
        // Not there: it was let go at the same moment, and is cleaned up over there.
        let Some(i) = t.list.iter().position(|x| x.key == key as usize) else { return };
        t.list.remove(i)
    };
    unsafe {
        let _ = UnregisterWaitEx(mine.wait.get(), None);
        let _ = CloseHandle(mine.process.get());
    }
    if shutting_down() {
        return;
    }
    // It may be restarting itself, or have another window open in a second process.
    std::thread::sleep(Duration::from_millis(700));
    if shutting_down() || !TRACKED.lock().unwrap().on || has_window(&mine.exe) {
        return;
    }
    let name = if mine.app.starts_with(APPS_FOLDER) {
        let _com = sys::Com::mta();
        crate::media::shell_name(&mine.app)
    } else {
        None
    };
    post(Ev::Closed(ClosedApp { name: name.unwrap_or_else(|| app_name(&mine.exe)), app: mine.app }));
}

/// Stops waiting. On a thread, because a callback that is just running has to finish first.
fn let_go(list: Vec<Tracked>) {
    if list.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for x in list {
            unsafe {
                let _ = UnregisterWaitEx(x.wait.get(), Some(INVALID_HANDLE_VALUE));
                let _ = CloseHandle(x.process.get());
            }
        }
    });
}

fn forget_apps() {
    let mut t = TRACKED.lock().unwrap();
    t.on = false;
    let_go(std::mem::take(&mut t.list));
}

// A single function, not worth switching on another part of the windows crate for.
#[link(name = "kernel32")]
extern "system" {
    fn GetApplicationUserModelId(process: HANDLE, len: *mut u32, id: PWSTR) -> WIN32_ERROR;
}

/// The name Windows knows a Store app by. None for ordinary programs.
fn process_id_name(process: HANDLE) -> Option<String> {
    let mut b = [0u16; 256];
    let mut n = b.len() as u32;
    let r = unsafe { GetApplicationUserModelId(process, &mut n, PWSTR(b.as_mut_ptr())) };
    (r == ERROR_SUCCESS).then(|| sys::from_wide(&b))
}

/// The app a window says it belongs to.
pub fn window_id(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let id = store.GetValue(&PKEY_AppUserModel_ID).ok()?.to_string();
        (!id.is_empty()).then_some(id)
    }
}

/// Every open window, front to back.
pub fn windows() -> Vec<HWND> {
    unsafe extern "system" fn each(h: HWND, list: LPARAM) -> BOOL {
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(h) };
        TRUE
    }
    let mut list: Vec<HWND> = vec![];
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut list as *mut _ as isize)) };
    list
}

pub fn is_app_window(h: HWND) -> bool {
    unsafe { IsWindowVisible(h).as_bool() && GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0 }
}

/// Windows hides some windows without saying so: sleeping Store apps, other desktops.
pub fn cloaked(h: HWND) -> bool {
    let mut v = 0u32;
    let _ = unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut v as *mut u32 as *mut c_void, 4) };
    v != 0
}

/// How to start the app a window belongs to: a program, or a Store app's place in the Apps folder.
pub fn app_of(h: HWND) -> Option<String> {
    let pid = sys::window_pid(h);
    let exe = sys::process_path(pid)?;
    let store = exe.to_lowercase().contains("\\windowsapps\\") || sys::file_name(&exe).eq_ignore_ascii_case("ApplicationFrameHost.exe");
    if !store {
        return Some(exe);
    }
    let own = || unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let id = process_id_name(p);
        let _ = CloseHandle(p);
        id
    };
    own().or_else(|| window_id(h)).map(|id| format!("{APPS_FOLDER}{id}"))
}

fn has_window(exe: &str) -> bool {
    windows().into_iter().any(|h| {
        is_app_window(h) && sys::process_path(sys::window_pid(h)).is_some_and(|p| p.eq_ignore_ascii_case(exe))
    })
}

/// What a program calls itself, or else the name of its file.
pub fn app_name(exe_path: &str) -> String {
    static NAMES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
    if let Some(n) = NAMES.lock().unwrap().as_ref().and_then(|m| m.get(exe_path)) {
        return n.clone();
    }
    let name = description(exe_path).unwrap_or_else(|| stem(exe_path).to_string());
    NAMES.lock().unwrap().get_or_insert_with(HashMap::new).insert(exe_path.into(), name.clone());
    name
}

fn description(exe: &str) -> Option<String> {
    unsafe {
        let path = HSTRING::from(exe);
        let n = GetFileVersionInfoSizeW(&path, None);
        if n == 0 {
            return None;
        }
        let mut info = vec![0u8; n as usize];
        GetFileVersionInfoW(&path, None, n, info.as_mut_ptr() as *mut c_void).ok()?;
        let look = |what: &str| {
            let (mut p, mut n) = (std::ptr::null_mut(), 0);
            let ok = VerQueryValueW(info.as_ptr() as *const c_void, &HSTRING::from(what), &mut p, &mut n).as_bool();
            (ok && n > 0 && !p.is_null()).then_some((p, n as usize))
        };
        // The language it is written in, then the usual two.
        let mut tongues = vec![(0x409u16, 0x4b0u16), (0x409, 0x4e4)];
        if let Some((p, _)) = look("\\VarFileInfo\\Translation").filter(|t| t.1 >= 4) {
            tongues.insert(0, (p as *const (u16, u16)).read_unaligned());
        }
        tongues.iter().find_map(|(lang, page)| {
            let (p, n) = look(&format!("\\StringFileInfo\\{lang:04x}{page:04x}\\FileDescription"))?;
            let s = sys::from_wide(std::slice::from_raw_parts(p as *const u16, n));
            let s = stem(s.trim());
            (!s.is_empty()).then(|| s.to_string())
        })
    }
}

/// The full path of a running program, from the name of its file.
pub fn find_running(exe_name: &str) -> Option<String> {
    let (mut pids, mut n) = (vec![0u32; 4096], 0);
    unsafe { EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut n) }.ok()?;
    pids.truncate(n as usize / 4);
    pids.into_iter().filter(|p| *p != 0).find_map(|p| sys::process_path(p).filter(|e| sys::file_name(e).eq_ignore_ascii_case(exe_name)))
}

/// Brings an open window of an app to the front. False if it has none.
pub fn focus_app(aumid_or_exe: &str) -> bool {
    let id = aumid_or_exe.strip_prefix(APPS_FOLDER).unwrap_or(aumid_or_exe);
    if id.is_empty() {
        return false;
    }
    let belongs = |h: HWND| {
        let pid = sys::window_pid(h);
        let exe = sys::process_path(pid).unwrap_or_default();
        if stem(&exe).eq_ignore_ascii_case(stem(id)) || window_id(h).is_some_and(|w| w.eq_ignore_ascii_case(id)) {
            return true;
        }
        let Ok(p) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { return false };
        let same = process_id_name(p).is_some_and(|n| n.eq_ignore_ascii_case(id));
        let _ = unsafe { CloseHandle(p) };
        same
    };
    let all = windows().into_iter().filter(|h| is_app_window(*h) && !sys::window_title(*h).is_empty());
    // A window on this desktop first.
    let (near, far): (Vec<HWND>, Vec<HWND>) = all.partition(|h| !cloaked(*h));
    let Some(h) = near.into_iter().chain(far).find(|h| belongs(*h)) else { return false };
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    /// A folder of our own, removed again at the end.
    struct Place(String);
    impl Place {
        fn new(name: &str) -> Place {
            let p = std::env::temp_dir().join(format!("peekaboo-undo-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            // Without short names, as Windows reports them.
            let p = std::fs::canonicalize(p).unwrap();
            Place(p.to_string_lossy().trim_start_matches(r"\\?\").to_string())
        }
        fn at(&self, s: &str) -> String {
            format!("{}\\{s}", self.0)
        }
        fn dir(&self, s: &str) -> String {
            std::fs::create_dir_all(self.at(s)).unwrap();
            self.at(s)
        }
        fn write(&self, s: &str, text: &str) -> String {
            std::fs::write(self.at(s), text).unwrap();
            self.at(s)
        }
    }
    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn mv(from: &str, to: &str) -> Move {
        Move { from: from.into(), to: to.into() }
    }

    fn record_v1(path: &str) -> Vec<u8> {
        let mut b = [1u64.to_le_bytes(), 1234u64.to_le_bytes(), 0x1db_0000_0000_0000u64.to_le_bytes()].concat();
        let mut wide: Vec<u16> = path.encode_utf16().collect();
        wide.resize(260, 0);
        b.extend(wide.iter().flat_map(|c| c.to_le_bytes()));
        b
    }
    fn record_v2(path: &str) -> Vec<u8> {
        let wide = sys::wide(path);
        let mut b = [2u64.to_le_bytes(), 1234u64.to_le_bytes(), 0x1db_0000_0000_0000u64.to_le_bytes()].concat();
        b.extend((wide.len() as u32).to_le_bytes());
        b.extend(wide.iter().flat_map(|c| c.to_le_bytes()));
        b
    }

    #[test]
    fn reads_recycle_bin_records() {
        let p = "C:\\Users\\x\\Desktop\\räksmörgås.txt";
        let (v1, v2) = (record_v1(p), record_v2(p));
        assert_eq!(v1.len(), 544);
        assert_eq!(old_place(&v1).as_deref(), Some(p));
        assert_eq!(old_place(&v2).as_deref(), Some(p));
        // Still being written, or nonsense.
        for n in [0, 7, 20, 26, 40, v2.len() - 1] {
            assert_eq!(old_place(&v2[..n]), None);
        }
        assert_eq!(old_place(&v1[..300]), None);
        assert_eq!(old_place(&[9; 600]), None);
        let mut silly = v2.clone();
        silly[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(old_place(&silly), None);
    }

    #[test]
    fn leaves_out_what_nobody_did_by_hand() {
        let base = "C:\\Users\\x\\Documents\\".len();
        for bad in [".hidden", "~$report.docx", "film.mp4.crdownload", "a\\node_modules\\y.js", "repo\\.git\\HEAD", "x.TMP", "x.part\\y", "$RECYCLE.BIN\\z"] {
            assert!(!personal(&format!("C:\\Users\\x\\Documents\\{bad}"), base), "{bad}");
        }
        for good in ["a.txt", "My folder\\b.docx", "party.pdf", "temporary.txt"] {
            assert!(personal(&format!("C:\\Users\\x\\Documents\\{good}"), base), "{good}");
        }
    }

    #[test]
    fn paths() {
        assert_eq!(parent("C:\\a\\b.txt"), "C:\\a");
        assert_eq!(parent("C:\\b.txt"), "C:\\");
        assert!(within("c:\\A\\b", "C:\\a") && within("C:\\a", "C:\\a") && within("D:\\x", "D:\\") && !within("C:\\ab", "C:\\a"));
        assert_eq!(beside("C:\\bin\\$RAB12.txt", "$R", "$I").as_deref(), Some("C:\\bin\\$IAB12.txt"));
        assert_eq!(beside("C:\\bin\\a.txt", "$R", "$I"), None);
        assert_eq!(stem("C:\\Program Files\\x\\Chrome.EXE"), "Chrome");
        assert_eq!(stem("é"), "é");
    }

    fn seen(added: bool, path: &str, vol: u32, id: i64, at: Instant) -> Seen {
        Seen { added, path: path.into(), base: 3, vol, id, size: 0, written: 0, dir: false, at, nested: false }
    }

    #[test]
    fn finds_moves() {
        let t = Instant::now();
        let mut f = Finder { halves: vec![], drives: false };
        assert!(f.add(seen(false, "C:\\a\\1", 1, 7, t), true).is_none());
        assert!(f.add(seen(true, "C:\\b\\2", 1, 8, t), true).is_none(), "another file");
        let (a, b) = f.add(seen(true, "C:\\b\\1", 1, 7, t), true).unwrap();
        assert_eq!((a.path.as_str(), b.path.as_str()), ("C:\\a\\1", "C:\\b\\1"));
        // The other way round, as when two folders report at once.
        f.add(seen(true, "C:\\b\\3", 1, 9, t), true);
        assert_eq!(f.add(seen(false, "C:\\a\\3", 1, 9, t), true).unwrap().0.path, "C:\\a\\3");
        // Too late.
        f.add(seen(false, "C:\\a\\4", 1, 10, t), true);
        assert!(f.add(seen(true, "C:\\b\\4", 1, 10, t + Duration::from_secs(4)), true).is_none());
        // Not started in File Explorer.
        let mut f = Finder { halves: vec![], drives: false };
        f.add(seen(false, "C:\\a\\5", 1, 11, t), false);
        assert!(f.add(seen(true, "C:\\b\\5", 1, 11, t), true).is_none());
    }

    #[test]
    fn follows_new_files() {
        let t = Instant::now();
        let mut f = Finder { halves: vec![], drives: false };
        // Created, renamed and moved within a moment.
        f.add(seen(true, "C:\\a\\new", 1, 7, t), true);
        f.renamed("C:\\a\\new", "C:\\a\\named");
        assert!(f.add(seen(false, "C:\\a\\named", 1, 7, t), true).is_none());
        let (a, b) = f.add(seen(true, "C:\\b\\named", 1, 7, t), true).unwrap();
        assert_eq!((a.path.as_str(), b.path.as_str()), ("C:\\a\\named", "C:\\b\\named"));
    }

    #[test]
    fn finds_moves_to_another_drive() {
        let p = Place::new("drives");
        let new = p.write("film.mp4", "12345");
        let m = std::fs::metadata(&new).unwrap();
        let t = Instant::now();
        let later = t + Duration::from_secs(60);
        let gone = |size: i64| Seen { size, written: m.last_write_time() as i64, ..seen(false, "D:\\x\\film.mp4", 2, 5, later) };
        let mut f = Finder { halves: vec![], drives: true };
        f.add(seen(true, &new, 1, 7, t), true);
        assert!(f.add(gone(6), false).is_none(), "another size");
        assert_eq!(f.add(gone(5), false).unwrap().1.path, new);

        // A whole folder comes back as one thing, not file by file.
        let mut f = Finder { halves: vec![], drives: true };
        f.add(Seen { dir: true, ..seen(true, "C:\\y\\trip", 1, 1, t) }, true);
        f.add(Seen { path: p.write("a", "1"), ..seen(true, "", 1, 2, t) }, true);
        f.halves[1].path = "C:\\y\\trip\\a".into();
        f.halves[1].nested = true;
        assert!(f.add(seen(false, "D:\\x\\trip\\a", 2, 3, t), true).is_none());
        let (a, _) = f.add(Seen { dir: true, ..seen(false, "D:\\x\\trip", 2, 4, later) }, true).unwrap();
        assert_eq!(a.path, "D:\\x\\trip");
    }

    #[test]
    fn puts_back_without_replacing() {
        let p = Place::new("back");
        p.dir("a");
        p.dir("b");
        let read = |s: &str| std::fs::read_to_string(p.at(s)).unwrap();
        p.write("b\\one.txt", "one");
        assert_eq!(put_back(&mv(&p.at("a\\one.txt"), &p.at("b\\one.txt"))), Ok(()));
        assert_eq!(read("a\\one.txt"), "one");
        p.write("a\\two.txt", "original");
        p.write("b\\two.txt", "moved");
        assert_eq!(put_back(&mv(&p.at("a\\two.txt"), &p.at("b\\two.txt"))), Err(Why::Taken));
        assert_eq!((read("a\\two.txt"), read("b\\two.txt")), ("original".into(), "moved".into()));
        // Even if it turns up at the last moment.
        assert!(move_path(&p.at("b\\two.txt"), &p.at("a\\two.txt")).is_err());
        assert_eq!(read("a\\two.txt"), "original");
        assert_eq!(put_back(&mv(&p.at("a\\x"), &p.at("b\\none"))), Err(Why::Gone));
        assert_eq!(put_back(&mv(&p.at("zz\\two.txt"), &p.at("b\\two.txt"))), Err(Why::NoFolder));
        p.write("a\\Photo.txt", "x");
        assert_eq!(put_back(&mv(&p.at("a\\photo.txt"), &p.at("a\\Photo.txt"))), Ok(()));
        assert!(std::fs::read_dir(p.at("a")).unwrap().flatten().any(|e| e.file_name() == "photo.txt"));
        // Open in another app.
        use std::os::windows::fs::OpenOptionsExt;
        let busy = std::fs::OpenOptions::new().read(true).share_mode(0).open(p.at("b\\two.txt")).unwrap();
        assert_eq!(put_back(&mv(&p.at("a\\three.txt"), &p.at("b\\two.txt"))), Err(Why::InUse));
        drop(busy);
    }

    #[test]
    fn moves_a_folder_by_copying() {
        let p = Place::new("folder");
        p.dir("from\\deep\\er");
        p.write("from\\1.txt", "1");
        p.write("from\\deep\\er\\2.txt", "2");
        let (from, to) = (p.at("from"), p.at("to"));
        move_folder_across(Path::new(&from), Path::new(&to)).unwrap();
        assert_eq!(std::fs::read_to_string(p.at("to\\deep\\er\\2.txt")).unwrap(), "2");
        assert!(!present(&from));
        p.dir("from");
        assert!(move_folder_across(Path::new(&from), Path::new(&to)).is_err(), "never into one that exists");
        assert!(present(&p.at("to\\1.txt")));
    }

    #[test]
    fn restores_from_the_bin() {
        let p = Place::new("bin");
        p.dir("bin");
        p.write("bin\\$RABC.txt", "text");
        p.write("bin\\$RDEF.txt", "other");
        std::fs::write(p.at("bin\\$IABC.txt"), record_v2(&p.at("a.txt"))).unwrap();
        std::fs::write(p.at("bin\\$IDEF.txt"), record_v1(&p.at("b.txt"))).unwrap();
        p.write("b.txt", "in the way");
        let roots = [p.0.clone()];
        let moves: Vec<Move> = ["bin\\$IABC.txt", "bin\\$IDEF.txt"].iter().map(|r| deleted(&p.at(r), &roots).unwrap().unwrap().mv).collect();
        assert_eq!(moves[0], mv(&p.at("a.txt"), &p.at("bin\\$RABC.txt")));
        let a = Action { id: 1, what: What::Deleted, name: "2 items".into(), app: None, moves: moves.clone(), at: 0.0 };
        let o = undo_one(&a);
        assert_eq!(o.left, moves[1..]);
        assert_eq!(o.error.as_deref(), Some("1 of 2 couldn't go back. Something with the same name is already there."));
        assert_eq!(std::fs::read_to_string(p.at("a.txt")).unwrap(), "text");
        assert!(!present(&p.at("bin\\$IABC.txt")) && !present(&p.at("bin\\$RABC.txt")), "nothing left behind");
        assert!(present(&p.at("bin\\$IDEF.txt")) && present(&p.at("bin\\$RDEF.txt")), "the other is still in the bin");
        assert_eq!(std::fs::read_to_string(p.at("b.txt")).unwrap(), "in the way");
    }

    #[test]
    fn groups_and_names() {
        let mut r = Recents::new(vec![]);
        let one = |what, a: &str, b: &str| vec![Found { what, mv: mv(a, b) }];
        r.record(one(What::Moved, "C:\\a\\1", "C:\\b\\1"), 100.0);
        assert_eq!(r.actions[0].name, "1");
        r.record(one(What::Moved, "C:\\a\\2", "C:\\b\\2"), 101.0);
        r.record(one(What::Moved, "C:\\a\\3", "C:\\b\\3"), 102.0);
        assert_eq!((r.actions.len(), r.actions[0].name.as_str(), r.actions[0].moves.len()), (1, "3 items", 3));
        r.record(one(What::Moved, "C:\\a\\4", "C:\\c\\4"), 102.1); // another folder
        r.record(one(What::Moved, "C:\\a\\5", "C:\\c\\5"), 110.0); // later
        r.record(one(What::Renamed, "C:\\a\\old", "C:\\a\\new"), 110.1);
        assert_eq!(r.actions.len(), 4);
        assert_eq!((r.actions[0].name.as_str(), r.actions[0].undo_label()), ("new", "Rename back"));
        let many = (0..620).map(|i| Found { what: What::Deleted, mv: mv(&format!("C:\\a\\{i}"), &format!("C:\\bin\\{i}")) }).collect();
        r.record(many, 120.0);
        assert_eq!((r.actions[0].moves.len(), r.actions[1].moves.len()), (120, 500));
        for i in 0..300 {
            r.record(one(What::Moved, "C:\\a\\1", "C:\\b\\1"), 200.0 + i as f64 * 5.0);
        }
        assert_eq!(r.actions.len(), 200);
        let ids: std::collections::HashSet<u64> = r.actions.iter().map(|a| a.id).collect();
        assert_eq!(ids.len(), 200);
        // Saved and loaded, it is the same, and new ones get new numbers.
        let back: Vec<Action> = serde_json::from_slice(&serde_json::to_vec(&r.actions).unwrap()).unwrap();
        assert_eq!(back, r.actions);
        assert_eq!(Recents::new(back).next, r.next);
    }

    /// The real thing, on folders of our own.
    #[test]
    fn watches_folders() {
        let p = Place::new("watch");
        let roots = [p.dir("Desktop"), p.dir("Documents")];
        p.dir("Desktop\\sub");
        let bins = [p.dir("bin")];
        let found = Mutex::new(Vec::<Found>::new());
        let (front, stop) = (AtomicBool::new(true), Event::new().unwrap());
        let next = || {
            let t = Instant::now();
            loop {
                if let Some(f) = found.lock().unwrap().pop() {
                    return Some((f.what, f.mv));
                }
                if t.elapsed() > Duration::from_millis(900) {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let rename = |a: &str, b: &str| std::fs::rename(p.at(a), p.at(b)).unwrap();
        std::thread::scope(|s| {
            let t = s.spawn(|| watch(&roots, &bins, &stop, &|| front.load(Ordering::Relaxed), &|m| found.lock().unwrap().extend(m)));
            std::thread::sleep(Duration::from_millis(200));

            p.write("Desktop\\a.txt", "a");
            assert_eq!(next(), None, "making a file is not a move");
            rename("Desktop\\a.txt", "Desktop\\b.txt");
            assert_eq!(next(), Some((What::Renamed, mv(&p.at("Desktop\\a.txt"), &p.at("Desktop\\b.txt")))));
            rename("Desktop\\b.txt", "Desktop\\sub\\b.txt");
            assert_eq!(next(), Some((What::Moved, mv(&p.at("Desktop\\b.txt"), &p.at("Desktop\\sub\\b.txt")))));
            rename("Desktop\\sub\\b.txt", "Documents\\b.txt");
            let m = next().unwrap();
            assert_eq!(m, (What::Moved, mv(&p.at("Desktop\\sub\\b.txt"), &p.at("Documents\\b.txt"))));

            // Our own undo isn't news.
            assert_eq!(put_back(&m.1), Ok(()));
            assert_eq!(next(), None);
            assert!(present(&p.at("Desktop\\sub\\b.txt")));
            // A folder with things in it is one move.
            rename("Desktop\\sub", "Documents\\sub");
            assert_eq!(next(), Some((What::Moved, mv(&p.at("Desktop\\sub"), &p.at("Documents\\sub")))));
            assert_eq!(next(), None);

            // How apps save, and how browsers download.
            p.write("Documents\\~$doc.docx", "x");
            rename("Documents\\~$doc.docx", "Documents\\doc.docx");
            p.write("Documents\\film.crdownload", "x");
            rename("Documents\\film.crdownload", "Documents\\film.mp4");
            p.dir("Documents\\.git");
            rename("Documents\\film.mp4", "Documents\\.git\\film.mp4");
            p.dir("Documents\\secret");
            unsafe { SetFileAttributesW(&long(&p.at("Documents\\secret")), FILE_ATTRIBUTE_HIDDEN).unwrap() };
            rename("Documents\\doc.docx", "Documents\\secret\\doc.docx");
            assert_eq!(next(), None);

            // Not in File Explorer.
            front.store(false, Ordering::Relaxed);
            rename("Documents\\sub\\b.txt", "Documents\\c.txt");
            assert_eq!(next(), None);
            front.store(true, Ordering::Relaxed);

            // Deleting: the record first, written in two goes, then the file.
            let (record, bytes) = (p.at("bin\\$IQWE.txt"), record_v2(&p.at("Documents\\c.txt")));
            std::fs::write(&record, &bytes[..30]).unwrap();
            std::thread::sleep(Duration::from_millis(150));
            std::fs::write(&record, &bytes).unwrap();
            rename("Documents\\c.txt", "bin\\$RQWE.txt");
            let m = next().unwrap();
            assert_eq!(m, (What::Deleted, mv(&p.at("Documents\\c.txt"), &p.at("bin\\$RQWE.txt"))));
            assert_eq!(put_back(&m.1), Ok(()));
            assert_eq!(next(), None);
            assert!(present(&p.at("Documents\\c.txt")) && !present(&record));

            // Many at once.
            for i in 0..300 {
                p.write(&format!("Desktop\\{i}.txt"), "x");
            }
            assert_eq!(next(), None);
            for i in 0..300 {
                rename(&format!("Desktop\\{i}.txt"), &format!("Documents\\sub\\{i}.txt"));
            }
            std::thread::sleep(Duration::from_millis(1000));
            let all = std::mem::take(&mut *found.lock().unwrap());
            assert_eq!(all.len(), 300);
            let mut r = Recents::new(vec![]);
            r.record(all, 1.0);
            assert_eq!(r.actions[0].name, "300 items");
            assert!(undo_one(&r.actions[0]).error.is_none());
            assert!(present(&p.at("Desktop\\299.txt")));
            assert_eq!(next(), None);

            let asked = Instant::now();
            stop.set();
            t.join().unwrap();
            assert!(asked.elapsed() < Duration::from_millis(200), "stops quickly");
        });
    }

    #[test]
    fn notices_a_program_end() {
        use std::os::windows::process::CommandExt;
        TRACKED.lock().unwrap().on = true;
        // Waits for a key that never comes.
        let start = || {
            let mut c = std::process::Command::new("cmd.exe");
            c.args(["/c", "pause"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null());
            c.creation_flags(CREATE_NO_WINDOW.0).spawn().unwrap()
        };
        let tracked = |pid| TRACKED.lock().unwrap().list.iter().any(|x| x.pid == pid);
        let (mut a, mut b) = (start(), start());
        let app = track(a.id(), |_| true).unwrap();
        assert!(app.to_lowercase().ends_with("cmd.exe"));
        assert_eq!(track(a.id(), |_| true), Some(app), "only once");
        assert!(track(b.id(), |_| true).is_some());
        assert_eq!(TRACKED.lock().unwrap().list.iter().filter(|x| x.pid == a.id()).count(), 1);
        assert!(track(b.id(), |_| false).is_some(), "already known");
        let _ = a.kill();
        let _ = a.wait();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!tracked(a.id()) && tracked(b.id()));
        forget_apps();
        assert!(!tracked(b.id()) && track(b.id(), |_| true).is_none(), "switched off");
        let _ = b.kill();
        let _ = b.wait();
    }

    #[test]
    fn picks_apps() {
        assert!(worth_reopening("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"));
        for bad in [
            "C:\\Windows\\explorer.exe",
            "C:\\Users\\x\\Downloads\\ThingSetup-1.2.exe",
            "C:\\Program Files\\x\\unins000.exe",
            "C:\\Users\\x\\AppData\\Local\\Temp\\is-1\\thing.exe",
            &sys::exe(),
        ] {
            assert!(!worth_reopening(bad), "{bad}");
        }
    }

    #[test]
    fn names_programs() {
        assert_eq!(app_name("C:\\nowhere\\Some Thing.exe"), "Some Thing");
        let shell = find_running("EXPLORER.exe");
        if let Some(p) = shell {
            assert!(!app_name(&p).is_empty());
        }
        assert_eq!(find_running("no such program.exe"), None);
        assert!(!focus_app("") && !focus_app("no such program.exe"));
        assert!(my_sid().unwrap().starts_with("S-1-"));
    }
}
