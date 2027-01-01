//! What's playing, from the same Windows service as the media flyout. A thread sleeps
//! until Windows says something changed, then sends a summary.

use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use windows::core::{Result, HSTRING};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::*;
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};

use crate::app::{post, App, Ev, Kind, T};
use crate::gfx::{Bmp, Color};
use crate::island::Peek;
use crate::pixels::Pixels;
use crate::sys;

pub enum Cmd {
    Changed,
    /// A player said what time it is at, which may be nothing new.
    Time,
    Toggle,
    Next,
    Previous,
    Seek(f64),
    Refresh,
    Quit,
}

/// One reading of the current player.
#[derive(Default)]
pub struct Snap {
    pub active: bool,
    pub source: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    pub duration: f64,
    pub position: f64,
    pub age: f64,
    pub rate: f64,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_seek: bool,
    /// Some when the artwork changed: the picture, its glow and its colour, or None if there isn't any.
    pub art: Option<Option<(Pixels, Pixels, Color)>>,
}

pub struct Media {
    tx: Sender<Cmd>,
    pub active: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source: String,
    pub app: String,
    pub app_icon: Option<Bmp>,
    pub art: Option<Bmp>,
    pub glow: Option<Bmp>,
    pub accent: Color,
    pub duration: f64,
    base: f64,
    stamp: Instant,
    rate: f64,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_seek: bool,
    peeked: String,
    pub scrubbing: Option<f64>,
}

impl Media {
    pub fn start() -> Media {
        let (tx, rx) = channel();
        let back = tx.clone();
        std::thread::spawn(move || {
            let _com = sys::Com::mta();
            // The service can be missing right after sign-in, so try for a while.
            for wait in [0, 2, 5, 15, 60] {
                std::thread::sleep(Duration::from_secs(wait));
                if run(&rx, &back).is_ok() {
                    return;
                }
            }
        });
        Media {
            tx,
            active: false,
            playing: false,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            source: String::new(),
            app: String::new(),
            app_icon: None,
            art: None,
            glow: None,
            accent: Color::grey(0.92),
            duration: 0.0,
            base: 0.0,
            stamp: Instant::now(),
            rate: 1.0,
            can_next: false,
            can_previous: false,
            can_seek: false,
            peeked: String::new(),
            scrubbing: None,
        }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }

    pub fn elapsed(&self) -> f64 {
        let run = if self.playing { self.stamp.elapsed().as_secs_f64() * self.rate } else { 0.0 };
        (self.base + run).clamp(0.0, if self.duration > 0.0 { self.duration } else { f64::MAX })
    }

    pub fn seek(&mut self, to: f64) {
        self.base = to;
        self.stamp = Instant::now();
        self.send(Cmd::Seek(to));
    }

    pub fn shown_title(&self) -> &str {
        if self.title.is_empty() { "Now Playing" } else { &self.title }
    }
    pub fn shown_artist(&self) -> &str {
        if self.artist.is_empty() { &self.app } else { &self.artist }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        self.send(Cmd::Quit);
    }
}

type Mgr = GlobalSystemMediaTransportControlsSessionManager;
type Session = GlobalSystemMediaTransportControlsSession;
const PLAYING: GlobalSystemMediaTransportControlsSessionPlaybackStatus =
    GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;

fn is_playing(s: &Session) -> bool {
    s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|p| p == PLAYING)
}

/// The player Windows would show, unless it's paused and another one is playing.
fn pick(mgr: &Mgr) -> Option<Session> {
    let current = mgr.GetCurrentSession().ok();
    if current.as_ref().is_some_and(is_playing) {
        return current;
    }
    let all = mgr.GetSessions().ok()?;
    all.into_iter().find(is_playing).or(current)
}

/// Where a player that isn't playing stands. None while it plays.
fn resting(s: &Session) -> Option<(HSTRING, i64, i64)> {
    if is_playing(s) {
        return None;
    }
    let t = s.GetTimelineProperties().ok()?;
    Some((s.SourceAppUserModelId().ok()?, t.Position().ok()?.Duration, t.EndTime().ok()?.Duration))
}

/// Asks to be told when a player changes. Dropping it stops the news.
struct Watch {
    s: Session,
    a: i64,
    b: i64,
    c: i64,
}
impl Watch {
    fn new(s: &Session, tx: &Sender<Cmd>) -> Result<Watch> {
        let (x, y, z) = (tx.clone(), tx.clone(), tx.clone());
        Ok(Watch {
            s: s.clone(),
            a: s.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
                let _ = x.send(Cmd::Changed);
                Ok(())
            }))?,
            b: s.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
                let _ = y.send(Cmd::Changed);
                Ok(())
            }))?,
            c: s.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
                let _ = z.send(Cmd::Time);
                Ok(())
            }))?,
        })
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.s.RemoveMediaPropertiesChanged(self.a);
        let _ = self.s.RemovePlaybackInfoChanged(self.b);
        let _ = self.s.RemoveTimelinePropertiesChanged(self.c);
    }
}

fn run(rx: &std::sync::mpsc::Receiver<Cmd>, tx: &Sender<Cmd>) -> Result<()> {
    let mgr = Mgr::RequestAsync()?.get()?;
    let (a, b) = (tx.clone(), tx.clone());
    mgr.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        let _ = a.send(Cmd::Changed);
        Ok(())
    }))?;
    mgr.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        let _ = b.send(Cmd::Changed);
        Ok(())
    }))?;

    let mut watches: Vec<Watch> = Vec::new();
    let mut art_sum = 0u64;
    let mut first = true;
    let mut stood = None;
    loop {
        let mut only_time = !first;
        if !first {
            let Ok(mut cmd) = rx.recv() else { return Ok(()) };
            loop {
                only_time &= matches!(cmd, Cmd::Time);
                if let Some(s) = pick(&mgr).filter(|_| !matches!(cmd, Cmd::Time)) {
                    let _ = match cmd {
                        Cmd::Toggle => s.TryTogglePlayPauseAsync().and_then(|o| o.get()),
                        Cmd::Next => s.TrySkipNextAsync().and_then(|o| o.get()),
                        Cmd::Previous => s.TrySkipPreviousAsync().and_then(|o| o.get()),
                        Cmd::Seek(t) => s.TryChangePlaybackPositionAsync((t * 1e7) as i64).and_then(|o| o.get()),
                        _ => Ok(true),
                    };
                }
                if matches!(cmd, Cmd::Quit) {
                    return Ok(());
                }
                if matches!(cmd, Cmd::Refresh) {
                    art_sum = 0;
                }
                // Changes come in bursts. Take them all, then read once.
                match rx.recv_timeout(Duration::from_millis(60)) {
                    Ok(c) => cmd = c,
                    Err(_) => break,
                }
            }
        }
        first = false;
        // A paused player may repeat the same time every few seconds, as Spotify does.
        let stands = pick(&mgr).as_ref().and_then(resting);
        if only_time && stands.is_some() && stands == stood {
            continue;
        }
        stood = stands;

        // Watch every player, so one starting in the background is noticed.
        let all: Vec<Session> = mgr.GetSessions().map(|v| v.into_iter().collect()).unwrap_or_default();
        watches.retain(|w| all.contains(&w.s));
        for s in &all {
            if !watches.iter().any(|w| w.s == *s) {
                if let Ok(w) = Watch::new(s, tx) {
                    watches.push(w);
                }
            }
        }
        let snap = pick(&mgr).and_then(|s| read(&s, &mut art_sum).ok()).unwrap_or_else(|| {
            art_sum = 0;
            stood = None; // so the next word from the player is read in full
            Snap::default()
        });
        post(Ev::Media(Box::new(snap)));
    }
}

fn read(s: &Session, art_sum: &mut u64) -> Result<Snap> {
    let p = s.TryGetMediaPropertiesAsync()?.get()?;
    let info = s.GetPlaybackInfo()?;
    let c = info.Controls()?;
    let t = s.GetTimelineProperties()?;
    let secs = |d: windows::Foundation::TimeSpan| d.Duration as f64 / 1e7;
    let start = t.StartTime().map(secs).unwrap_or(0.0);
    let mut snap = Snap {
        active: true,
        source: s.SourceAppUserModelId()?.to_string(),
        title: p.Title()?.to_string(),
        artist: p.Artist().unwrap_or_default().to_string(),
        album: p.AlbumTitle().unwrap_or_default().to_string(),
        playing: info.PlaybackStatus()? == PLAYING,
        duration: (t.EndTime().map(secs).unwrap_or(0.0) - start).max(0.0),
        position: (t.Position().map(secs).unwrap_or(0.0) - start).max(0.0),
        rate: info.PlaybackRate().and_then(|r| r.Value()).ok().filter(|r| *r > 0.0).unwrap_or(1.0),
        can_next: c.IsNextEnabled().unwrap_or(false),
        can_previous: c.IsPreviousEnabled().unwrap_or(false),
        can_seek: c.IsPlaybackPositionEnabled().unwrap_or(false),
        ..Default::default()
    };
    if snap.artist.is_empty() {
        snap.artist = p.AlbumArtist().unwrap_or_default().to_string();
    }
    if let Ok(at) = t.LastUpdatedTime() {
        let age = sys::now() - (at.UniversalTime as f64 / 1e7 - 11_644_473_600.0);
        if snap.playing && age > 0.0 && age < 86400.0 {
            snap.age = age;
        }
    }
    let raw = p.Thumbnail().ok().and_then(|t| bytes(&t).ok()).filter(|b| !b.is_empty());
    let sum = raw.as_ref().map_or(1, |b| {
        b.iter().fold(0xcbf29ce484222325u64, |h, x| (h ^ *x as u64).wrapping_mul(0x100000001b3)) | 2
    });
    if sum != *art_sum {
        *art_sum = sum;
        snap.art = Some(raw.and_then(|b| Pixels::decode(&b, 256)).map(|p| {
            let (glow, accent) = (p.blurred(), p.accent());
            (p, glow, accent)
        }));
    }
    Ok(snap)
}

fn bytes(r: &IRandomAccessStreamReference) -> Result<Vec<u8>> {
    let s = r.OpenReadAsync()?.get()?;
    let n = s.Size()?.min(16 << 20) as u32;
    let reader = DataReader::CreateDataReader(&s.GetInputStreamAt(0)?)?;
    let n = reader.LoadAsync(n)?.get()?;
    let mut b = vec![0u8; n as usize];
    reader.ReadBytes(&mut b)?;
    Ok(b)
}

/// The name and icon of the app behind a media session.
fn find_app(id: &str) -> (String, Option<Pixels>) {
    let _com = sys::Com::sta();
    let shell = format!("shell:AppsFolder\\{id}");
    if let Some(name) = shell_name(&shell) {
        if let Some(icon) = Pixels::shell(&shell, 64, false) {
            return (name, Some(icon));
        }
    }
    // A plain program: find it among the ones running.
    let exe = id.rsplit(['\\', '/']).next().unwrap_or(id);
    let exe = if exe.to_lowercase().ends_with(".exe") { exe.to_string() } else { format!("{exe}.exe") };
    let path = crate::recents::find_running(&exe);
    let icon = path.as_deref().and_then(|p| Pixels::shell(p, 64, false));
    let name = path.as_deref().map(crate::recents::app_name).unwrap_or_else(|| {
        let n = exe.trim_end_matches(".exe").trim_end_matches(".EXE");
        n[..1].to_uppercase() + &n[1..]
    });
    (name, icon)
}

pub fn shell_name(path: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY};
    unsafe {
        let it: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        it.GetDisplayName(SIGDN_NORMALDISPLAY).ok().map(sys::take)
    }
}

impl App {
    pub fn media_news(&mut self, s: Snap) {
        let new_source = s.source != self.media.source;
        let art = s.art.map(|a| {
            a.map(|(p, glow, accent)| (self.upload(&p), self.upload(&glow), accent))
        });
        let m = &mut self.media;
        let was = (m.active, m.playing);
        (m.active, m.playing) = (s.active, s.playing);
        (m.title, m.artist, m.album) = (s.title, s.artist, s.album);
        // Windows repeats old positions. Only believe one that moved.
        (m.duration, m.base, m.rate) = (s.duration, s.position + s.age * s.rate, s.rate);
        m.stamp = Instant::now();
        (m.can_next, m.can_previous, m.can_seek) = (s.can_next, s.can_previous, s.can_seek);
        match art {
            Some(Some((a, g, c))) => (m.art, m.glow, m.accent) = (a, g, c),
            Some(None) => (m.art, m.glow, m.accent) = (None, None, Color::grey(0.92)),
            None => {}
        }
        if !m.active {
            (m.art, m.glow) = (None, None);
        }
        if new_source {
            m.source = s.source.clone();
            m.app_icon = None;
            m.app = String::new();
            if !s.source.is_empty() {
                let id = s.source;
                std::thread::spawn(move || {
                    let (name, icon) = find_app(&id);
                    post(Ev::MediaApp(id, name, icon));
                });
            }
        }
        let key = format!("{}\n{}", self.media.title, self.media.artist);
        if self.media.playing && !self.media.title.is_empty() && key != self.media.peeked {
            let first = self.media.peeked.is_empty() && !was.1;
            self.media.peeked = key;
            if self.set.track_peek && !first {
                self.peek(Peek::Track, 3.2);
            }
        }
        self.redraw(Kind::Island);
    }

    pub fn media_app(&mut self, id: String, name: String, icon: Option<Pixels>) {
        if id == self.media.source {
            self.media.app = name;
            self.media.app_icon = icon.and_then(|p| self.upload(&p));
            self.redraw(Kind::Island);
        }
    }

    pub fn media_open_app(&mut self) {
        let id = self.media.source.clone();
        self.later(move || {
            if !crate::recents::focus_app(&id) {
                sys::open(&format!("shell:AppsFolder\\{id}"));
            }
        });
        self.collapse();
    }

    pub fn media_skip(&mut self, forward: bool) {
        self.media.send(if forward { Cmd::Next } else { Cmd::Previous });
    }

    /// Keeps the time and the bars moving while they can be seen.
    pub fn media_schedule(&mut self) {
        if self.isl.open && self.isl.tab == crate::island::Tab::Media && self.media.playing && self.media.duration > 0.0 {
            if !self.waiting(T::Scrub) {
                let part = self.media.elapsed().fract() as f32;
                self.after(T::Scrub, (1.0 - part).clamp(0.05, 1.0) + 0.01);
            }
        } else {
            self.cancel(T::Scrub);
        }
    }
}


impl Media {
    /// Shows a change before Windows confirms it.
    pub fn set_playing(&mut self, on: bool, at: f64) {
        self.playing = on;
        self.base = at;
        self.stamp = Instant::now();
    }
}
