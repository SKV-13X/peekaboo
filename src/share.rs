//! Drop: sending files from this PC.
//!
//! There are two ways out. Windows' own share window already knows nearby PCs and the apps
//! here, so we only hand it the files. A download link works on anything with a browser: a
//! small web server on the local network that exists only while the link does.
//!
//! The link has a random 128-bit token in its address, serves only the files that were
//! shared (by number, never by path) and ends by itself. It is plain HTTP, so somebody able
//! to watch the network could read it.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, TcpListener, TcpStream, UdpSocket};
use std::os::windows::io::{AsRawSocket, RawSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::{factory, w, Interface, HSTRING};
use windows::ApplicationModel::DataTransfer::*;
use windows::Foundation::TypedEventHandler;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
use windows::Win32::System::IO::CancelIoEx;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{post, with, App, Ev, Kind, T};
use crate::sys;

/// Help for when a link can't be opened. Worth showing next to it.
pub const LINK_HELP: &str =
    "The other device has to be on the same network as this PC. If Windows Firewall asks, allow Peekaboo on private networks.";

const MOST_STAGED: usize = 100;
const MOST_VISITORS: usize = 16;
/// How long a browser may take to say what it wants.
const HEAD_TIME: Duration = Duration::from_secs(10);
/// A download that takes nothing for this long (paused, or the phone went away) is dropped.
/// Browsers pick it up again where it stopped.
const STALL: Duration = Duration::from_secs(120);
const CHUNK: usize = 128 * 1024;

#[derive(Clone, PartialEq, Debug)]
pub enum Phase {
    /// Nobody has downloaded anything yet.
    Waiting,
    Sending,
    /// Something was downloaded and nothing is moving. The link still works.
    Done,
    /// The link is over, and why.
    Stopped(String),
}

#[derive(Clone)]
pub struct LinkInfo {
    pub url: String,
    /// When the link ends, in seconds since 1970.
    pub ends: f64,
    /// The QR code row by row, true for dark. Leave a light border of four squares around it.
    /// Empty once the link has stopped.
    pub qr: Vec<bool>,
    pub qr_side: usize,
    pub names: Vec<String>,
    /// Size of everything shared.
    pub total: u64,
    /// Bytes sent since downloads last started from rest, never more than `total`.
    pub sent: u64,
    pub speed: f64,
    pub downloads: u32,
    pub phase: Phase,
}

pub enum LinkEvent {
    Ready { url: String, total: u64 },
    Failed(String),
    Progress { sent: u64, speed: f64 },
    /// One file, or everything, arrived on the other device.
    Downloaded(String),
    /// Something finished in the background; look again. Downloads at rest, sizes, the share window.
    Idle,
}

#[derive(Default)]
pub struct Share {
    pub staged: Vec<String>,
    /// Grows from 0 as sizes come in.
    pub staged_bytes: u64,
    pub link: Option<LinkInfo>,
    pub error: Option<String>,
    pub preparing: bool,
    /// Adds up in the background. Replacing it makes the threads adding to it stop.
    bytes: Arc<AtomicU64>,
    prep: Option<Arc<Prep>>,
    server: Option<Server>,
    /// The link's time is up but a download is still running: what to say when it's done.
    ending: Option<String>,
    sheet: Option<Sheet>,
}

/// A link being set up on a worker thread, and where that thread leaves it.
#[derive(Default)]
struct Prep {
    off: AtomicBool,
    made: Mutex<Option<Result<Made, ()>>>,
}

struct Made {
    server: Server,
    qr: Vec<bool>,
    qr_side: usize,
    paths: Vec<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts a small thread. False if Windows won't give us one.
fn spawn(f: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new().stack_size(256 * 1024).spawn(f).is_ok()
}

impl App {
    /// Adds files dropped on the Drop zone.
    pub fn share_stage(&mut self, paths: Vec<String>) {
        let s = &mut self.share;
        let before = s.staged.len();
        s.error = None;
        for p in paths {
            if p.is_empty() || s.staged.iter().any(|q| q.to_lowercase() == p.to_lowercase()) {
                continue;
            }
            if s.staged.len() >= MOST_STAGED {
                s.error = Some(format!("Drop takes up to {MOST_STAGED} items at a time. Put them in a folder to send more."));
                break;
            }
            s.staged.push(p);
        }
        let fresh = s.staged[before..].to_vec();
        self.share_measure(fresh);
        self.redraw(Kind::Island);
    }

    /// Clears the Drop zone. A link that is already running is left alone.
    pub fn share_unstage(&mut self) {
        self.share.staged.clear();
        self.share.staged_bytes = 0;
        self.share.bytes = Default::default();
        self.share.error = None;
        self.link_abandon();
        self.sheet_close();
        self.redraw(Kind::Island);
    }

    /// Adds up sizes in the background: a big folder or a slow network drive takes a while.
    fn share_measure(&mut self, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        let sum = Arc::downgrade(&self.share.bytes);
        spawn(move || {
            for p in paths {
                let (size, _) = folder_size_and_count(Path::new(&p), &|| sum.strong_count() > 0);
                let Some(sum) = sum.upgrade() else { return };
                sum.fetch_add(size, SeqCst);
            }
            post(Ev::Link(LinkEvent::Idle));
        });
    }

    // -- download link --

    /// Starts a download link for the staged files, replacing any link there is.
    pub fn share_link(&mut self) {
        if self.share.staged.is_empty() || self.share.preparing {
            return;
        }
        self.cancel(T::LinkEnds);
        self.share.server = None;
        self.share.ending = None;
        self.share.link = None;
        self.sheet_close();
        self.tip_used("drop");
        let life = Duration::from_secs(self.set.link_minutes.clamp(1, 1440) as u64 * 60);
        let paths = self.share.staged.clone();
        let prep = Arc::new(Prep::default());
        self.share.prep = Some(prep.clone());
        self.share.error = None;
        self.share.preparing = spawn(move || {
            let made = make_link(paths, life, &prep.off);
            let news = match &made {
                Ok(m) => LinkEvent::Ready { url: m.server.url.clone(), total: m.server.hub.total },
                Err(e) => LinkEvent::Failed(e.clone()),
            };
            let mut slot = lock(&prep.made);
            if prep.off.load(SeqCst) {
                return; // nobody wants it any more; dropping the server stops it
            }
            *slot = Some(made.map_err(drop));
            drop(slot);
            post(Ev::Link(news));
        });
        self.redraw(Kind::Island);
    }

    pub fn link_news(&mut self, e: LinkEvent) {
        match e {
            LinkEvent::Ready { url, total } => {
                // News about a link that was cancelled meanwhile no longer matches.
                let Some(prep) = &self.share.prep else { return };
                let mut slot = lock(&prep.made);
                if !matches!(&*slot, Some(Ok(m)) if m.server.url == url) {
                    return;
                }
                let Some(Ok(made)) = slot.take() else { return };
                drop(slot);
                self.link_ready(made, total);
            }
            LinkEvent::Failed(why) => {
                let ours = self.share.prep.as_ref().is_some_and(|p| matches!(&*lock(&p.made), Some(Err(()))));
                if ours {
                    self.link_abandon();
                    self.share.error = Some(why);
                }
            }
            LinkEvent::Progress { sent, speed } => {
                if let (Some(l), true) = (&mut self.share.link, self.share.server.is_some()) {
                    l.sent = sent.min(l.total);
                    l.speed = speed;
                    l.phase = Phase::Sending;
                }
            }
            LinkEvent::Downloaded(name) => {
                if let (Some(l), true) = (&mut self.share.link, self.share.server.is_some()) {
                    l.downloads += 1;
                    self.notice("Downloaded", &name, "drop");
                }
            }
            LinkEvent::Idle => {
                self.share.staged_bytes = self.share.bytes.load(SeqCst);
                self.link_rest();
                self.sheet_news();
            }
        }
        self.redraw(Kind::Island);
    }

    fn link_ready(&mut self, made: Made, total: u64) {
        let hub = &made.server.hub;
        self.share.link = Some(LinkInfo {
            url: made.server.url.clone(),
            ends: hub.ends,
            qr: made.qr,
            qr_side: made.qr_side,
            names: made.paths.iter().map(|p| title(p)).collect(),
            total,
            sent: 0,
            speed: 0.0,
            downloads: 0,
            phase: Phase::Waiting,
        });
        let left = hub.until.saturating_duration_since(Instant::now()).as_secs_f32();
        self.share.server = Some(made.server);
        self.link_abandon();
        self.after(T::LinkEnds, left);
        // The link has these now. Anything dropped in the meantime stays.
        self.share.staged.retain(|p| !made.paths.contains(p));
        self.share.staged_bytes = 0;
        self.share.bytes = Default::default();
        let rest = self.share.staged.clone();
        self.share_measure(rest);
    }

    /// Downloads may have come to rest.
    fn link_rest(&mut self) {
        let Some(s) = &self.share.server else { return };
        if s.busy() {
            return;
        }
        let sent = s.hub.sent();
        if let Some(why) = self.share.ending.take() {
            return self.link_stop(&why);
        }
        if let Some(l) = &mut self.share.link {
            l.sent = sent.min(l.total);
            l.speed = 0.0;
            l.phase = if l.downloads > 0 { Phase::Done } else { Phase::Waiting };
        }
    }

    /// Forgets a link that is still being set up.
    fn link_abandon(&mut self) {
        if let Some(p) = self.share.prep.take() {
            let mut slot = lock(&p.made);
            p.off.store(true, SeqCst);
            slot.take();
        }
        self.share.preparing = false;
    }

    /// Ends the link: the address stops working and nothing of it stays behind.
    ///
    /// With a reason, the card stays for a minute as `Phase::Stopped`, or until this is called
    /// again. With an empty one it goes at once. When the time is simply up, downloads that are
    /// still running may finish first; calling this again ends those too.
    pub fn link_stop(&mut self, why: &str) {
        self.cancel(T::LinkEnds);
        self.link_abandon();
        if let Some(s) = &mut self.share.server {
            if self.share.ending.is_none() && s.time_up() && s.busy() {
                s.shut_door();
                self.share.ending = Some(why.into());
                return self.redraw(Kind::Island);
            }
        }
        self.share.ending = None;
        let was_on = self.share.server.take().is_some();
        match &mut self.share.link {
            Some(l) if was_on && !why.is_empty() => {
                l.phase = Phase::Stopped(why.into());
                l.speed = 0.0;
                l.qr = Vec::new();
                l.qr_side = 0;
                self.after(T::LinkEnds, 60.0);
            }
            _ => self.share.link = None,
        }
        self.redraw(Kind::Island);
    }

    /// Puts the address on the clipboard, while it still works.
    pub fn link_copy(&mut self) {
        let Some(url) = self.share.server.as_ref().map(|s| s.url.clone()) else { return };
        let host = self.host;
        // Emptying the clipboard can call back into our windows.
        self.later(move || {
            let ok = copy_text(host, &url);
            with(|app| {
                if ok {
                    app.notice("Link copied", "Open it on a device on the same network.", "drop");
                } else {
                    app.share.error = Some("Another app is using the clipboard. Try again.".into());
                }
                app.redraw(Kind::Island);
            });
        });
    }

    // -- Windows' share window --

    /// Opens Windows' share window for the staged files: nearby PCs, and apps on this one.
    pub fn share_nearby(&mut self) {
        if self.share.staged.is_empty() || self.share.preparing {
            return;
        }
        self.sheet_close();
        self.tip_used("drop");
        self.share.error = None;
        let paths = self.share.staged.clone();
        let name = match paths.as_slice() {
            [one] => title(one),
            more => format!("{} items", more.len()),
        };
        let found = Arc::new(Mutex::new(None));
        let serial = SERIAL.fetch_add(1, SeqCst) + 1;
        self.share.sheet = Some(Sheet { serial, name, owner: HWND::default(), found: found.clone(), manager: None });
        self.share.preparing = spawn(move || {
            let _com = sys::Com::sta();
            let items = shell_ids(&paths);
            *lock(&found) = Some(items);
            post(Ev::Link(LinkEvent::Idle));
        });
        // Take the keyboard now, while the click still gives us the right to.
        self.later(move || {
            let owner = sheet_owner(serial, true);
            let kept = with(|app| match &mut app.share.sheet {
                Some(s) if s.serial == serial => {
                    s.owner = owner;
                    true
                }
                _ => false,
            });
            if kept != Some(true) {
                unsafe {
                    let _ = DestroyWindow(owner);
                }
            }
        });
        self.redraw(Kind::Island);
    }

    fn sheet_news(&mut self) {
        let Some(s) = &self.share.sheet else { return };
        if OVER.load(SeqCst) >= s.serial {
            return self.sheet_close();
        }
        let Some(items) = lock(&s.found).take() else { return };
        self.share.preparing = false;
        let (serial, owner, name) = (s.serial, s.owner, s.name.clone());
        match items {
            Err(why) => {
                self.sheet_close();
                self.share.error = Some(why);
            }
            Ok(items) => self.later(move || {
                let shown = offer(owner, serial, items, name).and_then(|m| {
                    interop()?.show(owner)?;
                    Ok(m)
                });
                with(|app| {
                    match (shown, &mut app.share.sheet) {
                        (Ok(m), Some(s)) if s.serial == serial => s.manager = Some(m),
                        (Err(_), Some(s)) if s.serial == serial => {
                            app.sheet_close();
                            app.share.error = Some("Windows couldn't open its share window. A download link works instead.".into());
                        }
                        _ => {}
                    }
                    app.redraw(Kind::Island);
                });
            }),
        }
    }

    fn sheet_close(&mut self) {
        let Some(s) = self.share.sheet.take() else { return };
        if s.manager.is_none() {
            self.share.preparing = false;
        }
        self.later(move || unsafe {
            if let Some((m, token)) = s.manager {
                let _ = m.RemoveDataRequested(token);
            }
            if !s.owner.is_invalid() {
                let _ = DestroyWindow(s.owner);
            }
        });
    }
}

// ---- getting a link ready ---------------------------------------------------------

/// One thing that was shared: a file, or a folder that goes out as a ZIP.
struct Item {
    path: PathBuf,
    /// The name it is saved under.
    name: String,
    /// The name it has inside "Download all".
    inside: String,
    folder: bool,
    size: u64,
}

fn make_link(paths: Vec<String>, life: Duration, off: &AtomicBool) -> Result<Made, String> {
    let items = look(&paths, &|| !off.load(SeqCst))?;
    let ip = if cfg!(test) { Some(Ipv4Addr::LOCALHOST) } else { lan_address() };
    let ip = ip.ok_or("Connect this PC to Wi-Fi or a wired network to share a link.")?;
    let pc = std::env::var("COMPUTERNAME").ok().filter(|n| !n.is_empty()).unwrap_or("this PC".into());
    let server = Server::start(items, pc, ip.into(), life, |e| post(Ev::Link(e))).map_err(|e| {
        format!("Windows wouldn't start the link ({e}). {LINK_HELP}")
    })?;
    let qr = qrcodegen::QrCode::encode_text(&server.url, qrcodegen::QrCodeEcc::Medium)
        .map_err(|_| "The link is too long for a QR code.".to_string())?;
    let n = qr.size();
    let dots = (0..n * n).map(|i| qr.get_module(i % n, i / n)).collect();
    Ok(Made { server, qr: dots, qr_side: n as usize, paths })
}

/// Checks that everything is still there, measures it and gives each a name of its own.
fn look(paths: &[String], go: &dyn Fn() -> bool) -> Result<Vec<Item>, String> {
    let mut items = Vec::new();
    for p in paths {
        let name = title(p);
        let path = PathBuf::from(p);
        let meta = std::fs::metadata(&path).map_err(|_| format!("{name} was moved or deleted."))?;
        let folder = meta.is_dir();
        if !folder && File::open(&path).is_err() {
            return Err(format!("{name} can't be opened. Another app may be using it."));
        }
        let size = if folder { folder_size_and_count(&path, go).0 } else { meta.len() };
        items.push(Item { path, name: if folder { format!("{name}.zip") } else { name.clone() }, inside: name, folder, size });
    }
    let names = unique(items.iter().map(|i| i.name.clone()).collect());
    let inside = unique(items.iter().map(|i| i.inside.clone()).collect());
    for ((it, n), i) in items.iter_mut().zip(names).zip(inside) {
        (it.name, it.inside) = (n, i);
    }
    Ok(items)
}

/// What to call a path: its last part, or "Drive D" for a whole drive.
fn title(path: &str) -> String {
    match Path::new(path).file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => match path.chars().next() {
            Some(c) if c.is_ascii_alphabetic() => format!("Drive {}", c.to_ascii_uppercase()),
            _ => "Files".into(),
        },
    }
}

/// Makes names differ the way Explorer does: "a.txt", "a (2).txt".
fn unique(names: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        let mut name = n.clone();
        let mut i = 2;
        while !seen.insert(name.to_lowercase()) {
            let p = Path::new(&n);
            name = match (p.file_stem(), p.extension()) {
                (Some(s), Some(e)) => format!("{} ({i}).{}", s.to_string_lossy(), e.to_string_lossy()),
                _ => format!("{n} ({i})"),
            };
            i += 1;
        }
        out.push(name);
    }
    out
}

/// The size of a file, or of everything in a folder, and how many files that is.
/// Gives up when `go` says so. Links to other places aren't followed.
pub fn folder_size_and_count(path: &Path, go: &dyn Fn() -> bool) -> (u64, u64) {
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => {}
        Ok(m) => return (m.len(), 1),
        Err(_) => return (0, 0),
    }
    let (mut size, mut count) = (0, 0);
    let mut todo = vec![path.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if !go() {
                return (size, count);
            }
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.push(e.path()),
                Ok(t) if t.is_file() => {
                    size += e.metadata().map_or(0, |m| m.len());
                    count += 1;
                }
                _ => {}
            }
        }
    }
    (size, count)
}

/// This PC's address on the network it reaches the world through. Connecting a UDP socket
/// sends nothing, it only makes Windows pick a route. The first address is reserved for
/// examples; the second is for networks that lead nowhere else.
fn lan_address() -> Option<Ipv4Addr> {
    ["192.0.2.1:9", "224.0.0.251:5353"].iter().find_map(|to| {
        let s = UdpSocket::bind("0.0.0.0:0").ok()?;
        s.connect(to).ok()?;
        match s.local_addr().ok()?.ip() {
            IpAddr::V4(a) if !a.is_loopback() && !a.is_unspecified() && !a.is_link_local() => Some(a),
            _ => None,
        }
    })
}

#[link(name = "bcryptprimitives", kind = "raw-dylib")]
extern "system" {
    /// Windows' random number generator. Documented never to fail.
    fn ProcessPrng(data: *mut u8, len: usize) -> i32;
}

/// 128 random bits in 22 characters that are safe in an address.
fn random_token() -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut raw = [0u8; 16];
    unsafe { ProcessPrng(raw.as_mut_ptr(), raw.len()) };
    let n = u128::from_be_bytes(raw);
    (0..22).map(|i| SET[(n >> (i * 6)) as usize & 63] as char).collect()
}

/// Compares without giving away, through timing, how much was right.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && std::hint::black_box(a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y))) == 0
}

// ---- the server ---------------------------------------------------------------------

/// The web server behind a link. One thread sleeps until a browser connects, and each
/// connection gets a thread of its own. Dropping this ends all of them.
struct Server {
    hub: Arc<Hub>,
    door: Option<Door>,
    url: String,
}

type Door = (Arc<TcpListener>, JoinHandle<()>);

/// What the server's threads share.
struct Hub {
    token: String,
    pc: String,
    items: Vec<Item>,
    total: u64,
    until: Instant,
    ends: f64,
    /// Nobody new gets in.
    shut: AtomicBool,
    /// Stop now, downloads included.
    cut: AtomicBool,
    visitors: Mutex<Vec<(u64, Arc<TcpStream>)>>,
    room: Condvar,
    flow: Mutex<Flow>,
    /// How much of a file each device has so far, for downloads that break off and resume.
    got: Mutex<HashMap<(IpAddr, usize), u64>>,
    tell: Box<dyn Fn(LinkEvent) + Send + Sync>,
}

/// Bytes on the move, all downloads together.
#[derive(Default)]
struct Flow {
    running: u32,
    sent: u64,
    /// The last time we said something, and how much had been sent by then.
    told: Option<(Instant, u64)>,
    speed: f64,
}

impl Server {
    fn start(items: Vec<Item>, pc: String, ip: IpAddr, life: Duration, tell: impl Fn(LinkEvent) + Send + Sync + 'static) -> io::Result<Server> {
        let listener = Arc::new(TcpListener::bind((ip, 0))?);
        let token = random_token();
        let url = format!("http://{}/{token}/", listener.local_addr()?);
        let hub = Arc::new(Hub {
            token,
            pc,
            total: items.iter().map(|i| i.size).sum(),
            items,
            until: Instant::now() + life,
            ends: sys::now() + life.as_secs_f64(),
            shut: AtomicBool::new(false),
            cut: AtomicBool::new(false),
            visitors: Mutex::default(),
            room: Condvar::new(),
            flow: Mutex::default(),
            got: Mutex::default(),
            tell: Box::new(tell),
        });
        let (h, l) = (hub.clone(), listener.clone());
        let thread = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || h.greet(l))?;
        Ok(Server { hub, door: Some((listener, thread)), url })
    }

    /// True when the link has had its time. Timers may be a hair early.
    fn time_up(&self) -> bool {
        Instant::now() + Duration::from_millis(50) >= self.hub.until
    }

    /// True while something is being downloaded.
    fn busy(&self) -> bool {
        lock(&self.hub.flow).running > 0
    }

    /// Lets nobody else in, but leaves running downloads alone.
    fn shut_door(&mut self) {
        let Some(door) = self.door.take() else { return };
        self.hub.shut.store(true, SeqCst);
        self.hub.room.notify_all();
        spawn(move || {
            while !knock(&door) {
                std::thread::sleep(Duration::from_millis(2));
            }
        });
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let (hub, door) = (self.hub.clone(), self.door.take());
        hub.shut.store(true, SeqCst);
        hub.cut.store(true, SeqCst);
        hub.room.notify_all();
        hub.hang_up();
        // A thread may be busy reading from a slow disk, so the UI thread doesn't wait for it.
        spawn(move || {
            let mut pause = 1;
            while !(door.as_ref().map_or(true, knock) & hub.hang_up()) {
                std::thread::sleep(Duration::from_millis(pause));
                pause = (pause * 2).min(50);
            }
        });
    }
}

/// Wakes a thread that is waiting on this socket.
fn wake(s: RawSocket) {
    unsafe {
        let _ = CancelIoEx(HANDLE(s as *mut _), None);
    }
}

/// Wakes the thread at the door. True once it has gone.
fn knock(door: &Door) -> bool {
    if !door.1.is_finished() {
        wake(door.0.as_raw_socket());
    }
    door.1.is_finished()
}

impl Hub {
    /// No new requests are answered.
    fn closed(&self) -> bool {
        self.shut.load(SeqCst) || Instant::now() >= self.until
    }

    fn say(&self, e: LinkEvent) {
        if !self.cut.load(SeqCst) {
            (self.tell)(e);
        }
    }

    /// Ends every connection. True when none are left.
    fn hang_up(&self) -> bool {
        let v = lock(&self.visitors);
        for (_, s) in v.iter() {
            let _ = s.shutdown(Shutdown::Both);
            wake(s.as_raw_socket());
        }
        v.is_empty()
    }

    fn greet(self: Arc<Hub>, door: Arc<TcpListener>) {
        for id in 0.. {
            // With every seat taken, newcomers wait in Windows' own queue.
            let mut v = lock(&self.visitors);
            while v.len() >= MOST_VISITORS && !self.closed() {
                let left = self.until.saturating_duration_since(Instant::now());
                v = self.room.wait_timeout(v, left).map_or_else(|e| e.into_inner().0, |r| r.0);
            }
            drop(v);
            if self.closed() {
                return;
            }
            let guest = door.accept();
            if self.closed() {
                return;
            }
            let Ok((stream, who)) = guest else {
                std::thread::sleep(Duration::from_millis(100)); // it hung up already, or we're out of something
                continue;
            };
            let stream = Arc::new(stream);
            lock(&self.visitors).push((id, stream.clone()));
            let hub = self.clone();
            if !spawn(move || {
                let _ = hub.serve(&stream, who.ip());
                hub.leave(id);
            }) {
                self.leave(id);
            }
        }
    }

    fn leave(&self, id: u64) {
        lock(&self.visitors).retain(|v| v.0 != id);
        self.room.notify_all();
    }

    // -- progress --

    fn sent(&self) -> u64 {
        lock(&self.flow).sent
    }

    fn start_flow(&self) {
        let mut f = lock(&self.flow);
        if f.running == 0 {
            *f = Flow { told: Some((Instant::now(), 0)), ..Default::default() };
        }
        f.running += 1;
    }

    /// Reports at most eight times a second, and only when something moved.
    fn moved(&self, n: u64) {
        let mut f = lock(&self.flow);
        f.sent += n;
        let Some((at, before)) = f.told else { return };
        let gap = at.elapsed().as_secs_f64();
        if gap < 0.125 {
            return;
        }
        let now = (f.sent - before) as f64 / gap;
        // Smoothed over about a second.
        f.speed = if before == 0 { now } else { f.speed + (now - f.speed) * (1.0 - (-gap).exp()) };
        f.told = Some((Instant::now(), f.sent));
        let news = LinkEvent::Progress { sent: f.sent, speed: f.speed };
        drop(f);
        self.say(news);
    }

    fn end_flow(&self) {
        let mut f = lock(&self.flow);
        f.running -= 1;
        let rest = f.running == 0;
        drop(f);
        if rest {
            self.say(LinkEvent::Idle);
        }
    }

    /// Notes what a device received. True when it now has the whole file, in one go or in parts.
    fn received(&self, who: IpAddr, item: usize, from: u64, to: u64, size: u64) -> bool {
        let mut got = lock(&self.got);
        let have = got.entry((who, item)).or_insert(0);
        if from <= *have {
            *have = to.max(*have);
        }
        let all = *have >= size;
        if all {
            got.remove(&(who, item));
        }
        all
    }

    // -- answering --

    fn serve(&self, s: &TcpStream, who: IpAddr) -> io::Result<()> {
        s.set_nodelay(true)?;
        s.set_write_timeout(Some(STALL))?;
        let Some(head) = read_head(s) else { return Ok(()) };
        let ask = match Ask::read(&head) {
            Ok(a) => a,
            Err(status) => {
                let extra = if status.starts_with("405") { "Allow: GET, HEAD\r\n" } else { "" };
                return message(s, false, status, extra, "Peekaboo only hands out files.");
            }
        };
        let Some(want) = self.route(ask.path) else {
            return message(s, ask.head, "404 Not Found", "", "There's nothing here. Check the link, or ask for a new one.");
        };
        if self.closed() {
            return message(s, ask.head, "410 Gone", "", "This link has ended. Ask for a new one.");
        }
        match want {
            Want::Page => {
                let nonce = random_token();
                let page = self.page(&nonce);
                let extra = format!("Content-Length: {}\r\n", page.len());
                head_out(s, "200 OK", "text/html; charset=utf-8", &format!("; style-src 'nonce-{nonce}'"), &extra)?;
                if !ask.head {
                    (&*s).write_all(page.as_bytes())?;
                }
                goodbye(s);
                Ok(())
            }
            Want::One(i) if !self.items[i].folder => self.send_file(s, &ask, i, who),
            Want::One(i) => self.send_zip(s, &ask, Some(i), &self.items[i].name),
            Want::All => self.send_zip(s, &ask, None, &format!("Files from {}.zip", self.pc)),
        }
    }

    /// `/token/`, `/token/3` or `/token/all`. Anything else is nothing.
    fn route(&self, path: &str) -> Option<Want> {
        let path = path.split('?').next()?; // some apps add things of their own to links
        let mut parts = path.strip_prefix('/')?.split('/');
        if !same(parts.next()?, &self.token) {
            return None;
        }
        match (parts.next(), parts.next()) {
            (None | Some(""), None) => Some(Want::Page),
            (Some("all"), None) if self.items.len() > 1 => Some(Want::All),
            (Some(n), None) => (0..self.items.len()).find(|i| i.to_string() == n).map(Want::One),
            _ => None,
        }
    }

    fn send_file(&self, s: &TcpStream, ask: &Ask, i: usize, who: IpAddr) -> io::Result<()> {
        let item = &self.items[i];
        let Ok((file, meta)) = File::open(&item.path).and_then(|f| f.metadata().map(|m| (f, m))) else {
            return message(s, ask.head, "404 Not Found", "", "This file isn't there any more. Ask for a new link.");
        };
        // The size it has now, which may not be what it had when it was shared.
        let size = meta.len();
        let changed = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        let tag = format!("\"{size:x}-{changed:x}\"");
        let (mut from, mut to, mut status, mut range) = (0, size, "200 OK", String::new());
        // A download that resumes after the file changed has to start over.
        if let Some(r) = ask.range.filter(|_| ask.if_range.map_or(true, |t| t == tag)) {
            match span(r, size) {
                Span::Whole => {}
                Span::Part(a, b) => {
                    (from, to, status) = (a, b, "206 Partial Content");
                    range = format!("Content-Range: bytes {a}-{}/{size}\r\n", b - 1);
                }
                Span::Outside => {
                    let extra = format!("Content-Range: bytes */{size}\r\n");
                    return message(s, ask.head, "416 Range Not Satisfiable", &extra, "The file isn't that long.");
                }
            }
        }
        let extra = format!(
            "Content-Length: {}\r\nAccept-Ranges: bytes\r\nETag: {tag}\r\n{range}Content-Disposition: {}\r\n",
            to - from,
            disposition(&item.name)
        );
        head_out(s, status, "application/octet-stream", "", &extra)?;
        if ask.head {
            goodbye(s);
            return Ok(());
        }
        self.start_flow();
        stay_awake();
        let mut wire = Wire::new(self, s);
        let r = wire.read_from(&file, from, to - from, false).and_then(|_| wire.flush());
        let arrived = r.is_ok() && goodbye(s);
        if self.received(who, i, from, from + wire.sent, size) && arrived {
            self.say(LinkEvent::Downloaded(item.name.clone()));
        }
        self.end_flow();
        r
    }

    fn send_zip(&self, s: &TcpStream, ask: &Ask, only: Option<usize>, name: &str) -> io::Result<()> {
        let mut extra = format!("Accept-Ranges: none\r\nContent-Disposition: {}\r\n", disposition(name));
        if ask.head {
            head_out(s, "200 OK", "application/zip", "", &extra)?;
            goodbye(s);
            return Ok(());
        }
        self.start_flow();
        stay_awake();
        let r = (|| {
            let mut list = self.contents(only);
            // A dry run gives the exact length, so browsers can show how far along they are.
            let mut size = Measure(0);
            write_zip(&mut list, &self.items, &mut size)?;
            extra += &format!("Content-Length: {}\r\n", size.0);
            head_out(s, "200 OK", "application/zip", "", &extra)?;
            let mut wire = Wire::new(self, s);
            write_zip(&mut list, &self.items, &mut wire)?;
            wire.flush()
        })();
        if r.is_ok() && goodbye(s) {
            self.say(LinkEvent::Downloaded(name.into()));
        }
        self.end_flow();
        r
    }
}

enum Want {
    Page,
    One(usize),
    All,
}

/// Keeps the PC from dozing off in the middle of a download. Ends with the thread.
fn stay_awake() {
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
}

// ---- HTTP -----------------------------------------------------------------------------

/// Reads up to the empty line that ends a request. None if it never came.
fn read_head(mut s: &TcpStream) -> Option<String> {
    let by = Instant::now() + HEAD_TIME;
    let mut all = Vec::new();
    let mut part = [0u8; 2048];
    loop {
        let left = by.saturating_duration_since(Instant::now());
        s.set_read_timeout(Some(left)).ok()?; // refuses zero, so this ends
        let n = s.read(&mut part).ok()?;
        if n == 0 {
            return None;
        }
        let from = all.len().saturating_sub(3);
        all.extend_from_slice(&part[..n]);
        if let Some(i) = all[from..].windows(4).position(|w| w == b"\r\n\r\n") {
            all.truncate(from + i);
            return Some(String::from_utf8_lossy(&all).into_owned());
        }
        if all.len() > 16 * 1024 {
            return Some(String::new()); // nothing we could want; answered as a bad request
        }
    }
}

struct Ask<'a> {
    head: bool,
    path: &'a str,
    range: Option<&'a str>,
    if_range: Option<&'a str>,
}

impl<'a> Ask<'a> {
    fn read(text: &'a str) -> Result<Ask<'a>, &'static str> {
        let mut lines = text.split("\r\n");
        let first: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
        let [method, path, version] = first[..] else { return Err("400 Bad Request") };
        if !version.starts_with("HTTP/1.") {
            return Err("400 Bad Request");
        }
        if method != "GET" && method != "HEAD" {
            return Err("405 Method Not Allowed");
        }
        let mut a = Ask { head: method == "HEAD", path, range: None, if_range: None };
        for (name, value) in lines.filter_map(|l| l.split_once(':')) {
            if name.eq_ignore_ascii_case("range") {
                a.range = Some(value.trim());
            } else if name.eq_ignore_ascii_case("if-range") {
                a.if_range = Some(value.trim());
            }
        }
        Ok(a)
    }
}

#[derive(PartialEq, Debug)]
enum Span {
    Whole,
    Part(u64, u64),
    Outside,
}

/// Reads "bytes=100-199", "bytes=100-" or "bytes=-500". Anything fancier gets the whole
/// file, which is always a correct answer.
fn span(range: &str, size: u64) -> Span {
    let Some((a, b)) = range.strip_prefix("bytes=").and_then(|r| r.split_once('-')) else { return Span::Whole };
    let num = |s: &str| s.bytes().all(|c| c.is_ascii_digit()).then(|| s.parse::<u64>().ok()).flatten();
    let (from, to) = match (num(a), num(b)) {
        (Some(a), _) if b.is_empty() => (a, size),
        (Some(a), Some(b)) if a <= b => (a, size.min(b.saturating_add(1))),
        (None, Some(n)) if a.is_empty() => (size - n.min(size), size),
        _ => return Span::Whole,
    };
    if from < to {
        Span::Part(from, to)
    } else {
        Span::Outside
    }
}

fn head_out(mut s: &TcpStream, status: &str, kind: &str, policy: &str, extra: &str) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n\
         Content-Security-Policy: default-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'{policy}\r\n\
         {extra}\r\n"
    );
    s.write_all(head.as_bytes())
}

/// A few plain words, for when there's no file to give.
fn message(mut s: &TcpStream, head_only: bool, status: &str, extra: &str, text: &str) -> io::Result<()> {
    head_out(s, status, "text/plain; charset=utf-8", "", &format!("Content-Length: {}\r\n{extra}", text.len()))?;
    if !head_only {
        s.write_all(text.as_bytes())?;
    }
    goodbye(s);
    Ok(())
}

/// Says we're done and lets the other side hang up first, so nothing still under way is
/// lost. False if it broke off instead.
fn goodbye(mut s: &TcpStream) -> bool {
    let by = Instant::now() + Duration::from_secs(2);
    let mut bin = [0u8; 2048];
    if s.shutdown(Shutdown::Write).is_err() {
        return false;
    }
    while s.set_read_timeout(Some(by.saturating_duration_since(Instant::now()))).is_ok() {
        match s.read(&mut bin) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e) => return matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock),
        }
    }
    true
}

/// "Save as this": the exact name, and a plain one for old browsers.
fn disposition(name: &str) -> String {
    let plain: String = name.chars().map(|c| if matches!(c, ' '..='~') && !matches!(c, '"' | '\\' | '%') { c } else { '_' }).collect();
    let mut exact = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            exact.push(b as char);
        } else {
            exact += &format!("%{b:02X}");
        }
    }
    format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{exact}")
}

fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o += "&amp;",
            '<' => o += "&lt;",
            '>' => o += "&gt;",
            '"' => o += "&quot;",
            '\'' => o += "&#39;",
            c => o.push(c),
        }
    }
    o
}

const CSS: &str = "\
*{box-sizing:border-box;margin:0}\
body{min-height:100vh;padding:max(9vh,28px) 16px 32px;color:#f4f4f6;background:#0a0a0c radial-gradient(60rem 26rem at 50% -8rem,#1b2a44,#0a0a0c) no-repeat;\
font:16px/1.4 'Segoe UI Variable Text','Segoe UI',system-ui,-apple-system,Roboto,sans-serif}\
main{max-width:35rem;margin:auto}\
h1{font-size:1.75rem;line-height:1.2;font-weight:650;letter-spacing:-.02em;overflow-wrap:anywhere}\
p,small,footer{color:#a2a2ab}p{margin:.35rem 0 1.5rem}\
a{color:#04101f;background:#4d9eff;border-radius:99px;font-weight:600;text-decoration:none;white-space:nowrap}\
a:hover{background:#74b3ff}a:focus-visible{outline:3px solid #fff;outline-offset:2px}\
.all{display:block;text-align:center;padding:.85rem;margin-bottom:1rem}\
ul{list-style:none;padding:0;background:#17171b;border:1px solid #26262c;border-radius:20px;overflow:hidden}\
li{display:flex;align-items:center;gap:.8rem;padding:.8rem .9rem}li+li{border-top:1px solid #26262c}\
li a{padding:.6rem 1rem;font-size:.9rem}.all~ul a{background:#25303f;color:#9cc8ff}.all~ul a:hover{background:#30415a}\
i{flex:none;width:2.7rem;height:2.7rem;display:grid;place-items:center;border-radius:12px;background:#24242b;color:#a9cdff;font-size:.68rem;font-weight:700;font-style:normal;letter-spacing:.03em}\
div{flex:1;min-width:0}b{display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden;font-weight:550;line-height:1.3;overflow-wrap:anywhere}\
small{font-size:.85rem}footer{margin-top:1.2rem;font-size:.85rem;text-align:center}";

impl Hub {
    fn page(&self, nonce: &str) -> String {
        let (token, n) = (&self.token, self.items.len());
        let mut rows = String::new();
        for (i, it) in self.items.iter().enumerate() {
            let kind = Path::new(&it.name).extension().map(|e| e.to_string_lossy().to_uppercase());
            let kind = kind.filter(|k| k.len() <= 4 && k.bytes().all(|b| b.is_ascii_alphanumeric())).unwrap_or("FILE".into());
            let (name, note) = (escape(&it.name), if it.folder { "Folder, " } else { "" });
            rows += &format!(
                "<li><i aria-hidden=\"true\">{kind}</i><div><b><bdi>{name}</bdi></b><small>{note}{}</small></div>\
                 <a href=\"/{token}/{i}\" download aria-label=\"Download {name}\">Download</a></li>",
                sys::bytes(it.size)
            );
        }
        let all = if n > 1 { format!("<a class=\"all\" href=\"/{token}/all\" download>Download all as a ZIP</a>") } else { String::new() };
        let what = match (n, self.items.iter().any(|i| i.folder)) {
            (1, _) => String::new(),
            (n, true) => format!("{n} items, "),
            (n, false) => format!("{n} files, "),
        };
        format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
             <meta name=\"color-scheme\" content=\"dark\"><meta name=\"theme-color\" content=\"#0a0a0c\"><link rel=\"icon\" href=\"data:,\">\
             <title>Files from {pc}</title><style nonce=\"{nonce}\">{CSS}</style></head><body><main><h1>Files from {pc}</h1><p>{what}{size}</p>\
             {all}<ul>{rows}</ul><footer>Straight from the PC over your own network, with Peekaboo.<br>The link ends at {ends}.</footer></main></body></html>",
            pc = escape(&self.pc),
            size = sys::bytes(self.total),
            ends = sys::clock(self.ends),
        )
    }
}

// ---- sending bytes ------------------------------------------------------------------------

/// Where a ZIP goes: to a browser, or nowhere when we only want its length.
trait Sink {
    fn at(&self) -> u64;
    fn put(&mut self, b: &[u8]) -> io::Result<()>;
    /// Passes on exactly `size` bytes of a file and returns their checksum.
    fn file(&mut self, path: &Path, size: u64) -> io::Result<u32>;
}

struct Measure(u64);

impl Sink for Measure {
    fn at(&self) -> u64 {
        self.0
    }
    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.0 += b.len() as u64;
        Ok(())
    }
    fn file(&mut self, _: &Path, size: u64) -> io::Result<u32> {
        self.0 += size;
        Ok(0)
    }
}

/// Sends to one browser through one buffer, so memory stays flat however big the files are.
struct Wire<'a> {
    hub: &'a Hub,
    to: &'a TcpStream,
    buf: Vec<u8>,
    full: usize,
    sent: u64,
}

impl<'a> Wire<'a> {
    fn new(hub: &'a Hub, to: &'a TcpStream) -> Self {
        Wire { hub, to, buf: vec![0; CHUNK], full: 0, sent: 0 }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.hub.cut.load(SeqCst) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if self.full > 0 {
            self.to.write_all(&self.buf[..self.full])?;
            self.sent += self.full as u64;
            self.hub.moved(self.full as u64);
            self.full = 0;
        }
        Ok(())
    }

    fn read_from(&mut self, mut file: &File, from: u64, size: u64, sum: bool) -> io::Result<u32> {
        if from > 0 {
            io::Seek::seek(&mut file, io::SeekFrom::Start(from))?;
        }
        let (mut left, mut crc) = (size, !0);
        while left > 0 {
            if self.full == CHUNK {
                self.flush()?;
            }
            let room = (CHUNK - self.full).min(left.min(CHUNK as u64) as usize);
            let n = file.read(&mut self.buf[self.full..self.full + room])?;
            if n == 0 {
                // It got shorter. We promised a length, so breaking off is the honest thing to do.
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if sum {
                crc = crc32(crc, &self.buf[self.full..self.full + n]);
            }
            self.full += n;
            left -= n as u64;
        }
        Ok(!crc)
    }
}

impl Sink for Wire<'_> {
    fn at(&self) -> u64 {
        self.sent + self.full as u64
    }
    fn put(&mut self, mut b: &[u8]) -> io::Result<()> {
        while !b.is_empty() {
            if self.full == CHUNK {
                self.flush()?;
            }
            let n = b.len().min(CHUNK - self.full);
            self.buf[self.full..self.full + n].copy_from_slice(&b[..n]);
            self.full += n;
            b = &b[n..];
        }
        Ok(())
    }
    fn file(&mut self, path: &Path, size: u64) -> io::Result<u32> {
        self.read_from(&File::open(path)?, 0, size, true)
    }
}

static TABLE: [[u32; 256]; 8] = {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let (mut c, mut k) = (i as u32, 0);
        while k < 8 {
            c = if c & 1 == 1 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut n = 1;
    while n < 8 {
        let mut i = 0;
        while i < 256 {
            t[n][i] = t[n - 1][i] >> 8 ^ t[0][(t[n - 1][i] & 255) as usize];
            i += 1;
        }
        n += 1;
    }
    t
};

/// The checksum ZIP uses, eight bytes at a time.
fn crc32(mut c: u32, data: &[u8]) -> u32 {
    let mut words = data.chunks_exact(8);
    for w in &mut words {
        let x = c ^ u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        c = TABLE[7][(x & 255) as usize]
            ^ TABLE[6][(x >> 8 & 255) as usize]
            ^ TABLE[5][(x >> 16 & 255) as usize]
            ^ TABLE[4][(x >> 24) as usize]
            ^ TABLE[3][w[4] as usize]
            ^ TABLE[2][w[5] as usize]
            ^ TABLE[1][w[6] as usize]
            ^ TABLE[0][w[7] as usize];
    }
    for b in words.remainder() {
        c = c >> 8 ^ TABLE[0][((c ^ *b as u32) & 255) as usize];
    }
    c
}

// ---- ZIP ------------------------------------------------------------------------------------

/// One file in a ZIP. Kept small, since a folder can hold a great many.
struct Entry {
    /// Its name in the ZIP. For something inside a shared folder, the part after `skip` is
    /// also where to find it.
    name: String,
    from: Source,
    size: u64,
    time: u32,
    crc: u32,
    at: u64,
}

enum Source {
    Item(u32, u32),
    Folder,
    Text(String),
}

impl Hub {
    /// Lists what a ZIP will hold: one shared folder, or everything. Each file is opened once
    /// to see that we can, because the length of the ZIP is promised before it is sent.
    fn contents(&self, only: Option<usize>) -> Vec<Entry> {
        let (mut list, mut left_out) = (Vec::new(), Vec::new());
        for (i, it) in self.items.iter().enumerate().filter(|(i, _)| only.map_or(true, |o| o == *i)) {
            let mut todo = vec![];
            if it.folder {
                todo.push((it.path.clone(), it.inside.clone()));
            } else {
                match self.entry(i, it.inside.clone()) {
                    Ok(e) => list.push(e),
                    Err(name) => left_out.push(name),
                }
            }
            while let Some((dir, name)) = todo.pop() {
                let Ok(inner) = std::fs::read_dir(&dir) else {
                    left_out.push(name);
                    continue;
                };
                let mut empty = true;
                for e in inner.flatten() {
                    if self.cut.load(SeqCst) {
                        return Vec::new();
                    }
                    empty = false;
                    let name = format!("{name}/{}", e.file_name().to_string_lossy());
                    match e.file_type() {
                        Ok(t) if t.is_dir() => todo.push((e.path(), name)),
                        Ok(t) if t.is_file() => match self.entry(i, name) {
                            Ok(e) => list.push(e),
                            Err(name) => left_out.push(name),
                        },
                        // Links to other places aren't followed, so a folder can't loop or lead elsewhere.
                        _ => left_out.push(name),
                    }
                }
                if empty {
                    let time = dos_time(std::fs::metadata(&dir).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH));
                    list.push(Entry { name: name + "/", from: Source::Folder, size: 0, time, crc: 0, at: 0 });
                }
            }
        }
        if !left_out.is_empty() {
            let text = format!(
                "These couldn't be read, or are links to somewhere else, so they aren't in this ZIP:\r\n\r\n{}\r\n",
                left_out.join("\r\n")
            );
            let mut names: Vec<String> = self.items.iter().map(|i| i.inside.clone()).collect();
            names.push("Left out.txt".into());
            let name = unique(names).pop().unwrap_or_default();
            list.push(Entry { name, size: text.len() as u64, from: Source::Text(text), time: dos_time(SystemTime::now()), crc: 0, at: 0 });
        }
        list
    }

    /// One file, or its name back if it can't be opened.
    fn entry(&self, item: usize, name: String) -> Result<Entry, String> {
        let skip = self.items[item].inside.len();
        match File::open(inner_path(&self.items[item].path, &name[skip..])).and_then(|f| f.metadata()) {
            Ok(m) if m.is_file() && name.len() < 0xFFFF => {
                let time = dos_time(m.modified().unwrap_or(UNIX_EPOCH));
                Ok(Entry { name, from: Source::Item(item as u32, skip as u32), size: m.len(), time, crc: 0, at: 0 })
            }
            _ => Err(name),
        }
    }
}

/// `rest` is empty for a shared file, or "/a/b.txt" for something inside a shared folder.
fn inner_path(base: &Path, rest: &str) -> PathBuf {
    match rest.strip_prefix('/') {
        Some(r) => base.join(r.replace('/', "\\")),
        None => base.to_path_buf(),
    }
}

/// Date and time the way ZIP stores them: local, in steps of two seconds.
fn dos_time(t: SystemTime) -> u32 {
    let t = sys::local(t.duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()), None);
    if !(1980..=2107).contains(&t.wYear) {
        return 1 << 21 | 1 << 16; // 1 January 1980
    }
    let n = |v: u16, by: u32| (v as u32) << by;
    n(t.wYear - 1980, 25) | n(t.wMonth, 21) | n(t.wDay, 16) | n(t.wHour, 11) | n(t.wMinute, 5) | n(t.wSecond / 2, 0)
}

/// Sizes and places from here on need the 64-bit fields.
const BIG: u64 = 0xFFFF_FFFF;

/// Little-endian fields, one after another.
struct Fields(Vec<u8>);
impl Fields {
    fn w16(mut self, v: &[u16]) -> Self {
        v.iter().for_each(|x| self.0.extend(x.to_le_bytes()));
        self
    }
    fn w32(mut self, v: &[u32]) -> Self {
        v.iter().for_each(|x| self.0.extend(x.to_le_bytes()));
        self
    }
    fn w64(mut self, v: &[u64]) -> Self {
        v.iter().for_each(|x| self.0.extend(x.to_le_bytes()));
        self
    }
    fn bytes(mut self, b: &[u8]) -> Self {
        self.0.extend_from_slice(b);
        self
    }
}

/// Writes a ZIP from front to back without ever going back: files are stored as they are,
/// each checksum follows its file, and the list of files comes last.
fn write_zip(list: &mut [Entry], items: &[Item], out: &mut impl Sink) -> io::Result<()> {
    let small = |v: u64| v.min(BIG) as u32;
    // Names are UTF-8; the checksum follows the data only when there is data.
    let flags = |e: &Entry| if e.size > 0 { 0x0808 } else { 0x0800 };
    for e in list.iter_mut() {
        e.at = out.at();
        let big = e.size >= BIG;
        let hole = if big { BIG as u32 } else { 0 };
        let extra = if big { Fields(vec![]).w16(&[1, 16]).w64(&[0, 0]).0 } else { vec![] };
        let head = Fields(Vec::with_capacity(64 + e.name.len()))
            .w32(&[0x0403_4B50])
            .w16(&[if big { 45 } else { 20 }, flags(e), 0])
            .w32(&[e.time, 0, hole, hole])
            .w16(&[e.name.len() as u16, extra.len() as u16])
            .bytes(e.name.as_bytes())
            .bytes(&extra);
        out.put(&head.0)?;
        if e.size == 0 {
            continue;
        }
        e.crc = match &e.from {
            Source::Item(i, skip) => out.file(&inner_path(&items[*i as usize].path, &e.name[*skip as usize..]), e.size)?,
            Source::Text(t) => {
                out.put(t.as_bytes())?;
                !crc32(!0, t.as_bytes())
            }
            Source::Folder => 0,
        };
        let tail = Fields(Vec::with_capacity(24)).w32(&[0x0807_4B50, e.crc]);
        let tail = if big { tail.w64(&[e.size, e.size]) } else { tail.w32(&[e.size as u32, e.size as u32]) };
        out.put(&tail.0)?;
    }
    let start = out.at();
    for e in list.iter() {
        let (big, far) = (e.size >= BIG, e.at >= BIG);
        let mut wide = Vec::new();
        if big {
            wide.extend([e.size, e.size]);
        }
        if far {
            wide.push(e.at);
        }
        let extra = if wide.is_empty() { vec![] } else { Fields(vec![]).w16(&[1, wide.len() as u16 * 8]).w64(&wide).0 };
        let kind = if matches!(e.from, Source::Folder) { 0x10 } else { 0x20 };
        let head = Fields(Vec::with_capacity(80 + e.name.len()))
            .w32(&[0x0201_4B50])
            .w16(&[45, if big || far { 45 } else { 20 }, flags(e), 0])
            .w32(&[e.time, e.crc, small(e.size), small(e.size)])
            .w16(&[e.name.len() as u16, extra.len() as u16, 0, 0, 0])
            .w32(&[kind, small(e.at)])
            .bytes(e.name.as_bytes())
            .bytes(&extra);
        out.put(&head.0)?;
    }
    let (end, count) = (out.at(), list.len() as u64);
    let size = end - start;
    let mut tail = Fields(Vec::with_capacity(98));
    if count >= 0xFFFF || size >= BIG || start >= BIG {
        tail = tail
            .w32(&[0x0606_4B50])
            .w64(&[44])
            .w16(&[45, 45])
            .w32(&[0, 0])
            .w64(&[count, count, size, start])
            .w32(&[0x0706_4B50, 0])
            .w64(&[end])
            .w32(&[1]);
    }
    let few = count.min(0xFFFF) as u16;
    tail = tail.w32(&[0x0605_4B50]).w16(&[0, 0, few, few]).w32(&[small(size), small(start)]).w16(&[0]);
    out.put(&tail.0)
}

// ---- Windows' share window --------------------------------------------------------------------

type Items = Result<Vec<ShellId>, String>;

/// Windows' own name for a file or folder. Finding it can be slow, using it isn't.
struct ShellId(*mut ITEMIDLIST);
unsafe impl Send for ShellId {} // plain memory that nobody changes
impl Drop for ShellId {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) }
    }
}

/// Windows' share window while it is up. It needs an ordinary window to belong to, and the
/// island isn't one, so it gets an invisible window of its own that goes when it's done.
struct Sheet {
    serial: u32,
    name: String,
    owner: HWND,
    found: Arc<Mutex<Option<Items>>>,
    manager: Option<(DataTransferManager, i64)>,
}

static SERIAL: AtomicU32 = AtomicU32::new(0);
/// The latest share window that has closed.
static OVER: AtomicU32 = AtomicU32::new(0);

fn sheet_over(serial: u32) {
    OVER.fetch_max(serial, SeqCst);
    post(Ev::Link(LinkEvent::Idle));
}

/// Finds the files. Not on the UI thread, because a network drive may have to wake up first.
fn shell_ids(paths: &[String]) -> Items {
    let find = |p: &String| {
        let id = unsafe { ILCreateFromPathW(&HSTRING::from(p.as_str())) };
        if id.is_null() {
            return Err(format!("{} was moved or deleted.", title(p)));
        }
        Ok(ShellId(id))
    };
    paths.iter().map(find).collect()
}

struct Interop(IDataTransferManagerInterop);
fn interop() -> windows::core::Result<Interop> {
    factory::<DataTransferManager, IDataTransferManagerInterop>().map(Interop)
}
impl Interop {
    fn show(&self, owner: HWND) -> windows::core::Result<()> {
        unsafe { self.0.ShowShareUIForWindow(owner) }
    }
}

/// Gets the files ready to hand over the moment the share window asks for them.
fn offer(owner: HWND, serial: u32, items: Vec<ShellId>, name: String) -> windows::core::Result<(DataTransferManager, i64)> {
    let manager: DataTransferManager = unsafe { interop()?.0.GetForWindow(owner)? };
    let token = manager.DataRequested(&TypedEventHandler::<DataTransferManager, DataRequestedEventArgs>::new(move |_, args| {
        match args.as_ref() {
            Some(a) => fill(&a.Request()?.Data()?, &items, &name, serial),
            None => Ok(()),
        }
    }))?;
    Ok((manager, token))
}

/// Packs the files the way Explorer does for drag and drop. Windows unpacks that by itself.
fn fill(data: &DataPackage, items: &[ShellId], name: &str, serial: u32) -> windows::core::Result<()> {
    let ids: Vec<*const ITEMIDLIST> = items.iter().map(|i| i.0 as *const _).collect();
    unsafe {
        let files: IDataObject = SHCreateShellItemArrayFromIDLists(&ids)?.BindToHandler(None, &BHID_DataObject)?;
        data.cast::<IDataObjectProvider>()?.SetDataObject(&files)?;
    }
    data.Properties()?.SetTitle(&HSTRING::from(name))?;
    let _ = data.SetRequestedOperation(DataPackageOperation::Copy);
    // Older versions of Windows 10 don't tell. The owner window notices as well.
    let _ = data.ShareCompleted(&TypedEventHandler::new(move |_, _| {
        sheet_over(serial);
        Ok(())
    }));
    let _ = data.ShareCanceled(&TypedEventHandler::new(move |_, _| {
        sheet_over(serial);
        Ok(())
    }));
    Ok(())
}

/// A one-pixel, fully transparent window in the middle of the screen with the pointer.
fn sheet_owner(serial: u32, focus: bool) -> HWND {
    unsafe {
        let class = w!("PeekabooShare");
        let me: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW { lpfnWndProc: Some(owner_proc), hInstance: me, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc); // fails harmlessly the second time
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut m);
        let (x, y) = ((m.rcWork.left + m.rcWork.right) / 2, (m.rcWork.top + m.rcWork.bottom) / 2);
        let style = WS_EX_TOOLWINDOW | WS_EX_LAYERED;
        let Ok(h) = CreateWindowExW(style, class, w!("Peekaboo"), WS_POPUP, x, y, 1, 1, None, None, Some(me), None) else {
            return HWND::default();
        };
        SetWindowLongPtrW(h, GWLP_USERDATA, serial as isize * 2);
        let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
        let _ = ShowWindow(h, if focus { SW_SHOW } else { SW_SHOWNOACTIVATE });
        if focus {
            let _ = SetForegroundWindow(h);
        }
        h
    }
}

/// The owner loses the keyboard when the share window opens and gets it back when that closes.
/// If it still has it a moment later, sharing is over.
extern "system" fn owner_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let state = GetWindowLongPtrW(h, GWLP_USERDATA);
        match msg {
            WM_ACTIVATE if wp.0 as u32 & 0xFFFF == WA_INACTIVE => {
                SetWindowLongPtrW(h, GWLP_USERDATA, state | 1);
                let _ = KillTimer(Some(h), 1);
            }
            WM_ACTIVATE if state & 1 == 1 => {
                SetTimer(Some(h), 1, 1500, None);
            }
            WM_TIMER => {
                let _ = KillTimer(Some(h), 1);
                sheet_over((state / 2) as u32);
            }
            _ => {}
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}

/// Puts text on the clipboard. Tries a few times, since other apps may be reading it.
fn copy_text(owner: HWND, text: &str) -> bool {
    let text = sys::wide(text);
    unsafe {
        for _ in 0..5 {
            if OpenClipboard(Some(owner)).is_err() {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let _ = EmptyClipboard();
            let mut ok = false;
            if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2) {
                let p = GlobalLock(mem) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(text.as_ptr(), p, text.len());
                    let _ = GlobalUnlock(mem);
                    ok = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))).is_ok();
                }
                if !ok {
                    let _ = GlobalFree(Some(mem));
                }
            }
            let _ = CloseClipboard();
            return ok;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::Weak;

    const LONG: Duration = Duration::from_secs(600);

    /// A folder of our own that goes away afterwards.
    struct Place(PathBuf);
    impl Place {
        fn new(name: &str) -> Place {
            let p = std::env::temp_dir().join(format!("peekaboo-share-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Place(p)
        }
        fn file(&self, name: &str, data: &[u8]) -> String {
            let p = self.0.join(name.replace('/', "\\"));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            p.to_string_lossy().into_owned()
        }
    }
    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Link {
        server: Server,
        news: Receiver<LinkEvent>,
        to: SocketAddr,
        token: String,
    }

    fn link(paths: &[String], life: Duration) -> Link {
        let (tx, news) = channel();
        let tx = Mutex::new(tx);
        let items = look(paths, &|| true).unwrap();
        let server = Server::start(items, "Test <PC>".into(), Ipv4Addr::LOCALHOST.into(), life, move |e| {
            let _ = tx.lock().unwrap().send(e);
        })
        .unwrap();
        let (to, token) = server.url["http://".len()..].trim_end_matches('/').split_once('/').unwrap();
        Link { to: to.parse().unwrap(), token: token.into(), server, news }
    }

    struct Answer {
        status: u16,
        head: String,
        body: Vec<u8>,
    }
    impl Answer {
        fn field(&self, name: &str) -> Option<&str> {
            self.head.lines().find_map(|l| l.split_once(": ").filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v))
        }
    }

    impl Link {
        fn open(&self, method: &str, path: &str, extra: &str) -> TcpStream {
            let mut s = TcpStream::connect(self.to).unwrap();
            write!(s, "{method} {path} HTTP/1.1\r\nHost: x\r\n{extra}\r\n").unwrap();
            s
        }
        fn ask(&self, method: &str, path: &str, extra: &str) -> Answer {
            read_answer(self.open(method, path, extra))
        }
        fn get(&self, rest: &str) -> Answer {
            self.ask("GET", &format!("/{}/{rest}", self.token), "")
        }
        fn part(&self, rest: &str, range: &str) -> Answer {
            self.ask("GET", &format!("/{}/{rest}", self.token), &format!("Range: {range}\r\n"))
        }
        /// News until downloads come to rest.
        fn until_idle(&self) -> Vec<LinkEvent> {
            let mut all = vec![];
            loop {
                match self.news.recv_timeout(Duration::from_secs(20)).expect("no news") {
                    LinkEvent::Idle => return all,
                    e => all.push(e),
                }
            }
        }
        fn stop(self) -> Weak<Hub> {
            Arc::downgrade(&self.server.hub)
        }
    }

    fn read_answer(mut s: TcpStream) -> Answer {
        let mut all = vec![];
        s.read_to_end(&mut all).unwrap();
        let i = all.windows(4).position(|w| w == b"\r\n\r\n").expect("no headers");
        let head = String::from_utf8(all[..i].to_vec()).unwrap();
        Answer { status: head[9..12].parse().unwrap(), head, body: all.split_off(i + 4) }
    }

    /// Every thread holds the hub, so when it is gone they are too.
    fn gone(hub: &Weak<Hub>, within: u64) -> bool {
        let end = Instant::now() + Duration::from_millis(within);
        while hub.strong_count() > 0 {
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    fn downloads(news: &[LinkEvent]) -> Vec<&str> {
        news.iter().filter_map(|e| if let LinkEvent::Downloaded(n) = e { Some(n.as_str()) } else { None }).collect()
    }

    #[test]
    fn only_the_right_address_works() {
        let p = Place::new("routes");
        let l = link(&[p.file("a.txt", b"hello"), p.file("b.txt", b"there")], LONG);
        assert_eq!(l.token.len(), 22);
        assert_ne!(l.token, random_token());
        assert_eq!(l.get("0").body, b"hello");
        assert_eq!(l.get("1?utm_source=chat").body, b"there");
        assert_eq!(l.get("").status, 200);
        assert_eq!(l.ask("GET", &format!("/{}", l.token), "").status, 200);
        let wrong = format!("{}A", &l.token[..21]);
        let wrong = if wrong == l.token { format!("{}B", &l.token[..21]) } else { wrong };
        for path in ["/", "", "//", "/favicon.ico", "/0", &format!("/{wrong}/"), &format!("/{wrong}/0"), &format!("/{}", &l.token[..21]), &format!("//{}/0", l.token)] {
            assert_eq!(l.ask("GET", path, "").status, 404, "{path}");
        }
        for rest in [
            "2", "-1", "+1", "00", "01", " 0", "0/", "0/a.txt", "99999999999999999999", "a.txt", "all/", "All", "..", "../0", "0/../1", "..%2f..%2fWindows%2fwin.ini",
            "..\\..\\Windows\\win.ini", "C:/Windows/win.ini", "0%00", "%30",
        ] {
            assert!(matches!(l.get(rest).status, 400 | 404), "{rest}");
        }
    }

    #[test]
    fn only_get_and_head() {
        let p = Place::new("methods");
        let l = link(&[p.file("a.txt", b"hello")], LONG);
        let path = format!("/{}/0", l.token);
        for m in ["POST", "PUT", "DELETE", "OPTIONS", "get"] {
            let a = l.ask(m, &path, "Content-Length: 0\r\n");
            assert_eq!((a.status, a.field("Allow")), (405, Some("GET, HEAD")));
        }
        // A body we never asked for doesn't upset the answer.
        let mut s = l.open("POST", &path, "Content-Length: 30000\r\n");
        s.write_all(&[b'x'; 30000]).unwrap();
        assert_eq!(read_answer(s).status, 405);
        let a = l.ask("HEAD", &path, "");
        assert_eq!((a.status, a.field("Content-Length"), a.body.len()), (200, Some("5"), 0));
        let a = l.ask("HEAD", &format!("/{}/", l.token), "");
        assert!(a.status == 200 && a.body.is_empty() && a.field("Content-Length").unwrap().parse::<usize>().unwrap() > 1000);
        // Nonsense, and headers without end.
        let mut s = TcpStream::connect(l.to).unwrap();
        s.write_all(b"\x16\x03\x01 hello\r\n\r\n").unwrap();
        assert_eq!(read_answer(s).status, 400);
        let a = l.ask("GET", "/", &format!("X: {}\r\n", "y".repeat(40_000)));
        assert_eq!(a.status, 400);
        assert_eq!(l.get("0").body, b"hello");
    }

    #[test]
    fn parts_of_a_file() {
        let p = Place::new("range");
        let data: Vec<u8> = (0..=255).cycle().take(300_000).collect();
        let l = link(&[p.file("a.bin", &data)], LONG);
        for (range, a, b) in [("bytes=0-0", 0, 1), ("bytes=100-199", 100, 200), ("bytes=299990-", 299_990, 300_000), ("bytes=-10", 299_990, 300_000), ("bytes=5-9999999", 5, 300_000), ("bytes=-9999999", 0, 300_000)] {
            let r = l.part("0", range);
            assert_eq!(r.status, 206, "{range}");
            assert_eq!(r.field("Content-Range"), Some(format!("bytes {a}-{}/300000", b - 1).as_str()));
            assert_eq!(r.field("Content-Length"), Some((b - a).to_string().as_str()));
            assert!(r.body == data[a..b]);
        }
        for range in ["bytes=300000-", "bytes=300000-300001", "bytes=-0"] {
            let r = l.part("0", range);
            assert_eq!((r.status, r.field("Content-Range")), (416, Some("bytes */300000")), "{range}");
        }
        for range in ["bytes=9-5", "bytes=0-1,5-6", "lines=1-2", "bytes=", "bytes=a-b", "bytes=+1-2"] {
            assert_eq!(l.part("0", range).status, 200, "{range}");
        }
        // Resuming works while the file is the same, and starts over once it isn't.
        let tag = l.get("0").field("ETag").unwrap().to_string();
        let resume = |tag: &str| l.ask("GET", &format!("/{}/0", l.token), &format!("Range: bytes=10-\r\nIf-Range: {tag}\r\n")).status;
        assert_eq!(resume(&tag), 206);
        p.file("a.bin", b"something else entirely");
        assert_eq!(resume(&tag), 200);
        assert_eq!(l.get("0").body, b"something else entirely");
        std::fs::remove_file(p.0.join("a.bin")).unwrap();
        assert_eq!(l.get("0").status, 404);
    }

    #[test]
    fn a_resumed_download_counts_once() {
        let p = Place::new("resume");
        let l = link(&[p.file("a.bin", &[7; 1000])], LONG);
        l.part("0", "bytes=0-399");
        assert!(downloads(&l.until_idle()).is_empty());
        l.part("0", "bytes=700-");
        assert!(downloads(&l.until_idle()).is_empty(), "there is a hole in it");
        l.part("0", "bytes=300-");
        assert_eq!(downloads(&l.until_idle()), ["a.bin"]);
        l.part("0", "bytes=900-");
        assert!(downloads(&l.until_idle()).is_empty());
    }

    #[test]
    fn names_from_anywhere() {
        let p = Place::new("names");
        let odd = "Grüße, 日本語 & 100% 'ok' 🎉.txt";
        let l = link(&[p.file("one/a.txt", b"1"), p.file("two/A.txt", b"2"), p.file(odd, b"3"), p.file("empty.bin", b"")], LONG);
        let a = l.get("1");
        assert!(a.body == b"2" && a.field("Content-Disposition").unwrap().contains("filename=\"A (2).txt\""));
        let d = l.get("2").field("Content-Disposition").unwrap().to_string();
        assert!(d.contains("filename=\"Gr__e, ___ & 100_ 'ok' _.txt\""), "{d}");
        assert!(d.ends_with("filename*=UTF-8''Gr%C3%BC%C3%9Fe%2C%20%E6%97%A5%E6%9C%AC%E8%AA%9E%20%26%20100%25%20%27ok%27%20%F0%9F%8E%89.txt"), "{d}");
        while !l.news.try_iter().any(|e| matches!(e, LinkEvent::Downloaded(n) if n == odd)) {}
        let e = l.get("3");
        assert_eq!((e.status, e.field("Content-Length"), e.body.len()), (200, Some("0"), 0));
        assert_eq!(l.part("3", "bytes=0-").status, 416);

        let page = l.get("");
        let html = String::from_utf8(page.body.clone()).unwrap();
        assert!(html.contains("Files from Test &lt;PC&gt;") && !html.contains("<PC>"));
        assert!(html.contains("Grüße, 日本語 &amp; 100% &#39;ok&#39; 🎉.txt"));
        assert!(html.contains(&format!("href=\"/{}/all\"", l.token)) && html.contains("A (2).txt"));
        assert!(!html.contains("<script") && !html.contains("http") && !html.contains("style=\""));
        let policy = page.field("Content-Security-Policy").unwrap();
        let nonce = policy.split("'nonce-").nth(1).unwrap().split('\'').next().unwrap();
        assert!(policy.starts_with("default-src 'none'") && html.contains(&format!("<style nonce=\"{nonce}\">")));
        assert_ne!(l.get("").field("Content-Security-Policy").unwrap(), policy);
        for (name, value) in [("X-Content-Type-Options", "nosniff"), ("Cache-Control", "no-store"), ("Referrer-Policy", "no-referrer")] {
            for a in [&page, &l.get("0"), &l.get("nope"), &l.ask("GET", "/", "")] {
                assert_eq!(a.field(name), Some(value));
            }
        }
    }

    /// Bytes that are different everywhere but easy to make again.
    fn noise(i: u64) -> [u8; 8] {
        let x = (i + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (x ^ x >> 29).to_le_bytes()
    }

    fn peak_memory() -> usize {
        use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
        let mut m = PROCESS_MEMORY_COUNTERS::default();
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut m, size_of::<PROCESS_MEMORY_COUNTERS>() as u32).unwrap() };
        m.PeakWorkingSetSize
    }

    #[test]
    fn a_big_file_arrives_whole_without_filling_memory() {
        const SIZE: u64 = 300 << 20;
        let p = Place::new("big");
        let path = p.0.join("big.bin");
        let mut f = io::BufWriter::with_capacity(1 << 20, File::create(&path).unwrap());
        (0..SIZE / 8).for_each(|i| f.write_all(&noise(i)).unwrap());
        f.flush().unwrap();
        drop(f);
        let l = link(&[path.to_string_lossy().into_owned()], LONG);
        let before = peak_memory();
        let start = Instant::now();
        let mut s = io::BufReader::with_capacity(1 << 16, l.open("GET", &format!("/{}/0", l.token), ""));
        let mut line = String::new();
        while line != "\r\n" {
            line.clear();
            io::BufRead::read_line(&mut s, &mut line).unwrap();
        }
        let mut b = [0; 8];
        for i in 0..SIZE / 8 {
            s.read_exact(&mut b).unwrap();
            assert!(b == noise(i), "byte {}", i * 8);
        }
        assert_eq!(s.read(&mut b).unwrap(), 0);
        drop(s);
        let secs = start.elapsed().as_secs_f64();
        let grew = peak_memory().saturating_sub(before);
        let news = l.until_idle();
        assert_eq!(downloads(&news), ["big.bin"]);
        let told = news.iter().filter(|e| matches!(e, LinkEvent::Progress { .. })).count();
        println!("300 MB in {secs:.2} s, memory grew {} KB, {told} progress reports", grew >> 10);
        assert!(told as f64 <= secs * 8.0 + 1.0);
        assert_eq!(l.server.hub.sent(), SIZE);
        assert!(grew < 24 << 20, "grew {grew}");
    }

    #[test]
    fn zip_opens_elsewhere() {
        let p = Place::new("zip");
        let deep = "Album/Sub/".to_string() + &"a very long name/".repeat(16) + "x.txt";
        for (name, data) in [("Album/one.txt", &b"one"[..]), ("Album/Sub/two.bin", &[9; 200_000]), ("Album/empty.txt", b""), (&deep, b"deep"), ("names/日本 ü.txt", b"odd"), ("other/Album", b"a file with the folder's name"), ("solo.txt", b"solo")] {
            p.file(name, data);
        }
        std::fs::create_dir_all(p.0.join("Album/Nothing here")).unwrap();
        // Something another app has locked is left out, and the ZIP says so.
        let locked = p.file("Album/locked.txt", b"secret");
        let hold = std::os::windows::fs::OpenOptionsExt::share_mode(File::options().read(true), 0).open(&locked).unwrap();
        let at = |n: &str| p.0.join(n).to_string_lossy().into_owned();
        let l = link(&[at("Album"), at("other/Album"), at("solo.txt")], LONG);
        assert_eq!(l.server.hub.items[0].size, 3 + 200_000 + 4 + 6);

        let all = l.get("all");
        assert_eq!((all.status, all.field("Content-Type")), (200, Some("application/zip")));
        assert_eq!(all.field("Content-Length"), Some(all.body.len().to_string().as_str()));
        assert_eq!(downloads(&l.until_idle()), ["Files from Test <PC>.zip"]);
        let head = l.ask("HEAD", &format!("/{}/all", l.token), "");
        assert!(head.status == 200 && head.body.is_empty());
        let one = l.get("0");
        assert!(one.field("Content-Disposition").unwrap().contains("filename=\"Album.zip\""));
        assert_eq!(l.part("0", "bytes=5-").status, 200, "ZIPs are always sent whole");
        drop(hold);

        let unzip = |data: &[u8], to: &str| {
            let zip = p.0.join(format!("{to}.zip"));
            std::fs::write(&zip, data).unwrap();
            let out = p.0.join(to);
            std::fs::create_dir(&out).unwrap();
            let tar = PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("System32/tar.exe");
            let r = std::process::Command::new(tar).arg("-xf").arg(&zip).arg("-C").arg(&out).output().unwrap();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
            out
        };
        let out = unzip(&all.body, "all");
        let read = |n: &str| std::fs::read(out.join(n)).unwrap_or_else(|e| panic!("{n}: {e}"));
        assert_eq!(read("Album/one.txt"), b"one");
        assert_eq!(read("Album/Sub/two.bin"), [9; 200_000]);
        assert_eq!(read(&deep), b"deep");
        assert_eq!(read("Album/empty.txt"), b"");
        assert!(out.join("Album/Nothing here").is_dir());
        assert_eq!(read("Album (2)"), b"a file with the folder's name");
        assert_eq!(read("solo.txt"), b"solo");
        assert!(!out.join("Album/locked.txt").exists());
        assert!(String::from_utf8(read("Left out.txt")).unwrap().contains("Album/locked.txt"));
        let out = unzip(&one.body, "one");
        // tar only copes with names from this PC's own code page, so look for these ourselves.
        let odd = link(&[at("names")], LONG).get("0").body;
        assert_eq!(String::from_utf8_lossy(&odd).matches("names/日本 ü.txt").count(), 2);
        assert_eq!(odd[6..8], 0x0808u16.to_le_bytes(), "marked as UTF-8");
        assert!(out.join("Album/one.txt").exists() && !out.join("solo.txt").exists());
    }

    #[test]
    fn huge_zips_use_the_wide_fields() {
        /// Keeps everything but the contents of files.
        struct Bones(Vec<u8>, u64);
        impl Sink for Bones {
            fn at(&self) -> u64 {
                self.1
            }
            fn put(&mut self, b: &[u8]) -> io::Result<()> {
                self.0.extend_from_slice(b);
                self.1 += b.len() as u64;
                Ok(())
            }
            fn file(&mut self, _: &Path, size: u64) -> io::Result<u32> {
                self.1 += size;
                Ok(0x1234_5678)
            }
        }
        let items = [Item { path: "x".into(), name: "x".into(), inside: "x".into(), folder: true, size: 0 }];
        let entry = |name: &str, size| Entry { name: name.into(), from: Source::Item(0, 1), size, time: 0, crc: 0, at: 0 };
        let mut list = [entry("x/big", 5 << 30), entry("x/small", 7)];
        let mut b = Bones(vec![], 0);
        write_zip(&mut list, &items, &mut b).unwrap();
        let mut m = Measure(0);
        write_zip(&mut list, &items, &mut m).unwrap();
        assert_eq!(m.0, b.1);
        let has = |f: Fields| b.0.windows(f.0.len()).any(|w| w == f.0);
        let after = (30 + 5 + 20 + 24) + (5u64 << 30);
        assert!(has(Fields(vec![]).w32(&[0x0807_4B50, 0x1234_5678]).w64(&[5 << 30, 5 << 30])), "the first tail is wide");
        assert!(has(Fields(vec![]).w32(&[0x0807_4B50, 0x1234_5678, 7, 7])), "the second isn't");
        assert!(has(Fields(vec![]).w16(&[1, 16]).w64(&[5 << 30, 5 << 30])));
        assert!(has(Fields(vec![]).w16(&[1, 8]).w64(&[after])));
        assert!(has(Fields(vec![]).w32(&[0x0606_4B50])) && has(Fields(vec![]).w32(&[0x0706_4B50])));
        // Many small files need them too.
        let mut list: Vec<Entry> = (0..70_000).map(|i| entry(&format!("x/{i}"), 0)).collect();
        let mut b = Bones(vec![], 0);
        write_zip(&mut list, &items, &mut b).unwrap();
        let end = b.0.len() - 98;
        assert_eq!(b.0[end..end + 4], 0x0606_4B50u32.to_le_bytes());
        assert_eq!(b.0[end + 24..end + 32], 70_000u64.to_le_bytes());
    }

    #[test]
    fn stopping_cuts_downloads_off_at_once() {
        let p = Place::new("stop");
        let big = p.0.join("big.bin");
        File::create(&big).unwrap().set_len(64 << 20).unwrap();
        let l = link(&[big.to_string_lossy().into_owned()], LONG);
        let mut s = l.open("GET", &format!("/{}/0", l.token), ""); // reads a little, then nothing
        let mut b = [0; 1000];
        s.read_exact(&mut b).unwrap();
        let idle = TcpStream::connect(l.to).unwrap(); // never says what it wants
        std::thread::sleep(Duration::from_millis(100));
        assert!(l.server.busy());
        let to = l.to;
        let start = Instant::now();
        let hub = l.stop();
        println!("the caller waited {:?}", start.elapsed());
        assert!(start.elapsed() < Duration::from_millis(100)); // well under one, on a quiet PC
        assert!(gone(&hub, 1000));
        println!("everything gone after {:?}", start.elapsed());
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(TcpStream::connect_timeout(&to, Duration::from_secs(3)).is_err());
        drop((s, idle));
        // And with nobody there.
        let hub = link(&[p.file("a.txt", b"a")], LONG).stop();
        assert!(gone(&hub, 500));
    }

    #[test]
    fn expiry_lets_running_downloads_finish() {
        let p = Place::new("expiry");
        let big = p.0.join("big.bin");
        File::create(&big).unwrap().set_len(64 << 20).unwrap();
        let mut l = link(&[big.to_string_lossy().into_owned()], Duration::from_millis(400));
        let mut s = l.open("GET", &format!("/{}/0", l.token), "");
        let mut b = vec![0; 1000];
        s.read_exact(&mut b).unwrap();
        let late = TcpStream::connect(l.to).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!l.server.time_up() && l.server.busy());
        std::thread::sleep(Duration::from_millis(350));
        assert!(l.server.time_up() && l.server.busy());
        // Somebody who connected in time but asks too late.
        (&late).write_all(format!("GET /{}/ HTTP/1.1\r\n\r\n", l.token).as_bytes()).unwrap();
        assert_eq!(read_answer(late).status, 410);
        l.server.shut_door();
        std::thread::sleep(Duration::from_millis(150));
        assert!(TcpStream::connect_timeout(&l.to, Duration::from_secs(3)).is_err());
        let mut rest = vec![];
        s.read_to_end(&mut rest).unwrap();
        assert!(rest.len() + 1000 > 64 << 20);
        drop(s);
        assert_eq!(downloads(&l.until_idle()), ["big.bin"]);
        assert!(!l.server.busy());
        assert!(gone(&l.stop(), 500));
    }

    #[test]
    fn sixteen_at_a_time() {
        let p = Place::new("seats");
        let l = link(&[p.file("a.txt", b"hello")], LONG);
        let mut seats: Vec<TcpStream> = (0..MOST_VISITORS).map(|_| TcpStream::connect(l.to).unwrap()).collect();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(lock(&l.server.hub.visitors).len(), MOST_VISITORS);
        let mut s = l.open("GET", &format!("/{}/0", l.token), "");
        s.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        assert!(s.read(&mut [0; 10]).is_err(), "the seventeenth waits");
        assert_eq!(lock(&l.server.hub.visitors).len(), MOST_VISITORS);
        seats.pop();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(read_answer(s).body, b"hello");
        // Full, and stopped while full.
        seats.push(TcpStream::connect(l.to).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        assert!(gone(&l.stop(), 500));
    }

    #[test]
    fn small_helpers() {
        assert_eq!(!crc32(!0, b"123456789"), 0xCBF4_3926);
        assert_eq!(!crc32(!0, b"The quick brown fox jumps over the lazy dog"), 0x414F_A339);
        let names = ["a.txt", "A.TXT", "a (2).txt", "b", "b", ".env", ".env"].map(String::from).to_vec();
        assert_eq!(unique(names), ["a.txt", "A (2).TXT", "a (2) (2).txt", "b", "b (2)", ".env", ".env (2)"]);
        assert_eq!((title("C:\\x\\Report.pdf"), title("d:\\")), ("Report.pdf".into(), "Drive D".into()));
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
        assert_eq!(span("bytes=0-", 0), Span::Outside);
        assert_eq!(dos_time(UNIX_EPOCH), 0x0021_0000);
        assert!(lan_address().map_or(true, |a| !a.is_loopback()));
        assert!(look(&["Z:\\not here\\at all.txt".into()], &|| true).is_err_and(|e| e == "at all.txt was moved or deleted."));
    }

    #[test]
    fn sizes_of_folders() {
        let p = Place::new("sizes");
        p.file("a/one", &[0; 100]);
        p.file("a/b/two", &[0; 50]);
        assert_eq!(folder_size_and_count(&p.0, &|| true), (150, 2));
        assert_eq!(folder_size_and_count(&p.0.join("a/one"), &|| true), (100, 1));
        assert_eq!(folder_size_and_count(&p.0.join("nope"), &|| true), (0, 0));
        assert_eq!(folder_size_and_count(&p.0, &|| false), (0, 0));
    }

    /// Everything about the share window except showing it.
    #[test]
    fn the_share_window_gets_the_files() {
        let _com = sys::Com::sta();
        let p = Place::new("sheet");
        let paths = [p.file("a/one.txt", b"1"), p.file("b/two ü.txt", b"2"), p.0.join("a").to_string_lossy().into_owned()];
        let ids = std::thread::scope(|s| {
            s.spawn(|| {
                let _com = sys::Com::sta();
                shell_ids(&paths)
            })
            .join()
            .unwrap()
            .unwrap()
        });
        assert!(shell_ids(&["Z:\\gone.txt".into()]).is_err_and(|e| e.contains("gone.txt was moved")));
        let data = DataPackage::new().unwrap();
        fill(&data, &ids, "3 files", 1).unwrap();
        let view = data.GetView().unwrap();
        assert_eq!(view.Properties().unwrap().Title().unwrap(), "3 files");
        let job = view.GetStorageItemsAsync().unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while job.Status().unwrap().0 == 0 && Instant::now() < end {
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let items = job.GetResults().unwrap();
        let got: Vec<String> = (0..items.Size().unwrap()).map(|i| items.GetAt(i).unwrap().Path().unwrap().to_string()).collect();
        assert_eq!(got, paths);

        let owner = sheet_owner(900, false); // without taking the keyboard
        assert!(!owner.is_invalid());
        let (m, token) = offer(owner, 900, ids, "3 files".into()).unwrap();
        m.RemoveDataRequested(token).unwrap();
        unsafe {
            // Getting the keyboard only means it's over after having lost it.
            let tell = |msg, w| SendMessageW(owner, msg, Some(WPARAM(w as usize)), None);
            tell(WM_ACTIVATE, WA_ACTIVE);
            assert!(KillTimer(Some(owner), 1).is_err());
            tell(WM_ACTIVATE, WA_INACTIVE);
            tell(WM_ACTIVATE, WA_ACTIVE);
            assert!(OVER.load(SeqCst) < 900 && KillTimer(Some(owner), 1).is_ok());
            tell(WM_TIMER, 1);
            assert_eq!(OVER.load(SeqCst), 900);
            DestroyWindow(owner).unwrap();
            assert!(!IsWindow(Some(owner)).as_bool());
        }
    }
}
