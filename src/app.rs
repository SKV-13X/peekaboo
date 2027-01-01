//! The heart of the app: one struct, one thread, one timer.
//!
//! Windows and worker threads send events here. Nothing polls. `App::timers` holds the
//! next few moments something has to happen and a single Windows timer is set for the
//! earliest; with nothing to wait for there is no timer at all.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::{rect, Bmp, Canvas, Color, Gfx};
use crate::pixels::Pixels;
use crate::settings::Settings;
use crate::ui::{Ui, UiState};
use crate::*;

pub const WM_EVENTS: u32 = WM_APP + 1;
pub const WM_TRAY: u32 = WM_APP + 2;
const CLOCK: usize = 1;
const MODAL: usize = 2;
/// Time between two pictures of the music bars.
pub const WAVE: f32 = 0.06;

/// News from Windows or a worker thread.
pub enum Ev {
    Media(Box<media::Snap>),
    MediaApp(String, String, Option<Pixels>),
    Volume(f32, bool, bool),
    AudioDevices,
    Devices(Vec<bluetooth::Device>),
    DeviceNote(String),
    Image(String, Option<Pixels>),
    Moves(Vec<recents::Found>),
    Closed(recents::ClosedApp),
    Undone(Vec<recents::Outcome>),
    Meetings(Result<Vec<calendar::Meeting>, String>),
    CameraOrCapture,
    Caught(catch::Caught),
    CatchSaid(String),
    Alert(String),
    SpaceSeen(spaces::Space),
    SpaceReady(String, Vec<String>),
    Link(share::LinkEvent),
    Uri(String),
    ClipSaved(u64, Option<Pixels>),
    ClipWords(u64, String),
    ClipPreview(String, Option<clipboard::Page>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum T {
    Hud,
    Peek,
    Notice,
    Expand,
    Collapse,
    Focus,
    Alarm,
    AlarmSound,
    Meeting,
    Calendar,
    Wave,
    Scrub,
    ClearShelf,
    Prune,
    Save,
    Clock,
    Fullscreen,
    Devices,
    LinkEnds,
    Copied,
    HelpSeen,
    IslandTip,
    ClipTip,
    SettingsTip,
    NoteTip,
    NoteSave,
    LightDone,
    Privacy,
    WheelRest,
    Activities,
    Shot,
    Call,
    Mixer,
    Todo,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Island,
    Clip,
    Settings,
    Note,
    Light,
}

/// A window Peekaboo draws itself.
pub struct Pane {
    pub hwnd: HWND,
    pub canvas: Canvas,
    pub ui: UiState,
    pub dirty: bool,
    pub layered: bool,
    pub tracking: bool,
}

pub struct App {
    pub host: HWND,
    pub gfx: Option<Gfx>,
    pub set: Settings,
    pub reduce_motion: bool,
    pub panes: HashMap<Kind, Pane>,
    pub isl: island::Island,
    pub media: media::Media,
    pub audio: audio::Audio,
    pub power: power::Power,
    pub focus: focus::Focus,
    pub live: live::Live,
    pub cal: calendar::Calendar,
    pub shelf: shelf::Shelf,
    pub share: share::Share,
    pub rec: recents::Recents,
    pub dev: bluetooth::Devices,
    pub clip: clipboard::Clipboard,
    pub note: note::Notes,
    pub privacy: privacy::Privacy,
    pub light: light::Light,
    pub tray: tray::Tray,
    pub prefs: settings_win::Prefs,
    pub tips: tips::Tips,
    pub catch: catch::Catch,
    pub calls: calls::Calls,
    pub mixer: mixer::Mixer,
    pub todo: todo::Todo,
    pub entry: entry::Entry,
    pub spaces: spaces::Spaces,
    pub images: images::Images,
    /// The window being drawn, and whether it asked to be drawn again meanwhile.
    pub drawing: Option<(Kind, bool)>,
    /// A menu or a drag is running its own message loop.
    pub modal: bool,
    pub timers: Vec<(Instant, T)>,
    pub jobs: Vec<Box<dyn FnOnce()>>,
}

thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }
static HOST: AtomicIsize = AtomicIsize::new(0);
static EVENTS: Mutex<VecDeque<Ev>> = Mutex::new(VecDeque::new());

pub fn host() -> HWND {
    HWND(HOST.load(Ordering::Relaxed) as *mut _)
}
pub fn set_host(h: HWND) {
    HOST.store(h.0 as isize, Ordering::Relaxed);
}

/// Sends news to the app, from any thread.
pub fn post(ev: Ev) {
    EVENTS.lock().unwrap().push_back(ev);
    unsafe {
        let _ = PostMessageW(Some(host()), WM_EVENTS, WPARAM(0), LPARAM(0));
    }
}

pub fn install(app: App) {
    APP.with(|a| *a.borrow_mut() = Some(app));
}
pub fn uninstall() {
    let app = APP.with(|a| a.borrow_mut().take());
    drop(app);
}

/// Runs `f` with the app, then anything it deferred. Returns None if the app is busy
/// (Windows called back in the middle of something) or gone.
pub fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    let (r, jobs) = APP.with(|a| {
        let mut a = a.try_borrow_mut().ok()?;
        let app = a.as_mut()?;
        let r = f(app);
        Some((r, std::mem::take(&mut app.jobs)))
    })?;
    for j in jobs {
        j();
    }
    Some(r)
}

impl App {
    /// Runs something later in this same turn, when the app isn't borrowed. For calls
    /// that run their own message loop or call back into our windows.
    pub fn later(&mut self, f: impl FnOnce() + 'static) {
        self.jobs.push(Box::new(f));
    }

    // -- timers --

    pub fn after(&mut self, t: T, secs: f32) {
        self.timers.retain(|x| x.1 != t);
        self.timers.push((Instant::now() + Duration::from_secs_f32(secs.max(0.0)), t));
        self.arm();
    }
    pub fn cancel(&mut self, t: T) {
        self.timers.retain(|x| x.1 != t);
        self.arm();
    }
    pub fn waiting(&self, t: T) -> bool {
        self.timers.iter().any(|x| x.1 == t)
    }
    fn arm(&self) {
        unsafe {
            match self.timers.iter().map(|t| t.0).min() {
                None => {
                    let _ = KillTimer(Some(self.host), CLOCK);
                }
                Some(at) => {
                    let ms = at.saturating_duration_since(Instant::now()).as_millis().clamp(1, 86_400_000) as u32;
                    // Far-off moments may be a little late, so Windows can wake once for several apps.
                    let slack = if ms > 2000 { (ms / 20).min(1000) } else { TIMERV_NO_COALESCING };
                    SetCoalescableTimer(Some(self.host), CLOCK, ms, None, slack);
                }
            }
        }
    }

    pub fn on_timer(&mut self, id: usize) {
        if id == MODAL {
            self.draw_all();
            return;
        }
        let now = Instant::now() + Duration::from_millis(2);
        let due: Vec<T> = self.timers.iter().filter(|t| t.0 <= now).map(|t| t.1).collect();
        self.timers.retain(|t| t.0 > now);
        for t in due {
            self.fire(t);
        }
        self.arm();
    }

    fn fire(&mut self, t: T) {
        match t {
            T::Hud => {
                self.isl.hud = None;
                self.redraw(Kind::Island);
            }
            T::Peek => {
                self.isl.peek = None;
                self.redraw(Kind::Island);
            }
            T::Notice => {
                self.live.visible = None;
                self.redraw(Kind::Island);
            }
            T::Expand => self.expand_from_hover(),
            T::Collapse => self.collapse_from_hover(),
            T::Focus => self.focus_tick(),
            T::Alarm => self.alarm_due(),
            T::AlarmSound => self.alarm_sound(),
            T::Meeting => self.meeting_tick(),
            T::Calendar => self.calendar_fetch(),
            T::Wave => self.wave_tick(),
            T::Scrub | T::Clock | T::IslandTip => self.redraw(Kind::Island),
            T::ClearShelf => self.shelf_clear(),
            T::Prune => self.prune_history(),
            T::Save => self.set.save(),
            T::Fullscreen => self.check_fullscreen(),
            T::Devices => self.devices_scan(),
            T::LinkEnds => self.link_stop("The link ended."),
            T::Copied => {
                self.clip.copied = None;
                self.redraw(Kind::Clip);
            }
            T::HelpSeen => self.welcome_seen(),
            T::ClipTip => self.redraw(Kind::Clip),
            T::SettingsTip => self.redraw(Kind::Settings),
            T::NoteTip => self.redraw(Kind::Note),
            T::NoteSave => self.note_save(),
            T::LightDone => self.light_done(),
            T::Privacy => {
                self.privacy_check();
                self.calls_check();
            }
            T::WheelRest => {
                self.isl.wheel = (0.0, 0.0);
                self.isl.wheel_used = false;
                self.isl.nudge.to = 0.0;
                self.redraw(Kind::Island);
            }
            T::Activities => self.activities_expire(),
            T::Shot => self.shot_from_clipboard(),
            T::Call => self.call_tick(),
            T::Mixer => self.mixer_read(),
            T::Todo => self.todo_save(),
        }
    }

    /// Saves settings shortly, so several changes in a row are written once.
    pub fn save_soon(&mut self) {
        self.after(T::Save, 0.6);
    }

    // -- events --

    pub fn on_events(&mut self) {
        loop {
            let Some(ev) = EVENTS.lock().unwrap().pop_front() else { return };
            match ev {
                Ev::Media(s) => self.media_news(*s),
                Ev::MediaApp(id, name, icon) => self.media_app(id, name, icon),
                Ev::Volume(v, muted, ours) => self.volume_news(v, muted, ours),
                Ev::AudioDevices => {
                    self.audio.attach();
                    self.mic_keep_muted();
                    self.redraw(Kind::Island);
                    self.after(T::Devices, 0.8);
                }
                Ev::Devices(list) => self.devices_news(list),
                Ev::DeviceNote(s) => {
                    self.dev.note = s;
                    self.after(T::Devices, 1.5);
                    self.redraw(Kind::Island);
                }
                Ev::Image(key, px) => {
                    let bmp = px.and_then(|p| self.upload(&p));
                    self.images.arrived(key, bmp);
                    for k in [Kind::Island, Kind::Clip, Kind::Settings] {
                        self.redraw(k);
                    }
                }
                Ev::Moves(m) => self.files_moved(m),
                Ev::Closed(a) => self.app_closed(a),
                Ev::Undone(o) => self.undo_done(o),
                Ev::Meetings(r) => self.calendar_news(r),
                Ev::CameraOrCapture => self.after(T::Privacy, 0.3),
                Ev::Caught(c) => self.caught(c),
                Ev::CatchSaid(s) => self.catch_said(s),
                Ev::Alert(s) => self.alert(&s),
                Ev::SpaceSeen(s) => self.space_seen(s),
                Ev::SpaceReady(n, m) => self.space_ready(n, m),
                Ev::Link(e) => self.link_news(e),
                Ev::Uri(u) => self.open_uri(&u),
                Ev::ClipSaved(id, thumb) => self.clip_saved(id, thumb),
                Ev::ClipWords(id, words) => self.clip_words(id, words),
                Ev::ClipPreview(url, page) => self.clip_preview(url, page),
            }
        }
    }

    pub fn upload(&self, p: &Pixels) -> Option<Bmp> {
        self.gfx.as_ref()?.upload(p)
    }

    // -- drawing --

    pub fn redraw(&mut self, k: Kind) {
        if let Some(p) = self.panes.get_mut(&k) {
            p.dirty = true;
        } else if let Some((now, again)) = &mut self.drawing {
            // It's out of the map while it draws itself. A click changes things halfway through.
            *again |= *now == k;
        }
    }

    /// True while something is moving, or was changed by the last picture itself.
    pub fn animating(&self) -> bool {
        self.panes.values().any(|p| p.ui.animating || p.dirty)
    }

    pub fn draw_all(&mut self) {
        for k in [Kind::Island, Kind::Clip, Kind::Settings, Kind::Note, Kind::Light] {
            if self.panes.get(&k).is_some_and(|p| p.dirty || p.ui.animating) {
                self.draw(k, None);
            }
        }
    }

    /// Draws a window. With `part` (in pixels) only that area is painted and handed over.
    fn draw(&mut self, k: Kind, part: Option<RECT>) {
        if k == Kind::Light {
            return self.light_draw();
        }
        let Some(mut p) = self.panes.remove(&k) else { return };
        let Some(mut gfx) = self.gfx.take() else {
            self.panes.insert(k, p);
            return;
        };
        p.dirty = false;
        self.drawing = Some((k, false));
        let hidden = k == Kind::Island && self.isl.hidden();
        if hidden {
            p.ui.animating = false;
        } else {
            let (w, h) = p.canvas.size_pt();
            let back = if p.layered { Color::CLEAR } else { settings_win::BACK };
            gfx.begin(&p.canvas, part, back);
            let mut ui = Ui::begin(&mut gfx, &mut p.ui, self.reduce_motion);
            match k {
                Kind::Island => self.island_draw(&mut ui, w, h),
                Kind::Clip => self.clip_draw(&mut ui, w, h),
                Kind::Settings => self.prefs_draw(&mut ui, w, h),
                Kind::Note => self.note_draw(&mut ui, w, h),
                Kind::Light => {}
            }
            let wake = ui.finish(rect(0.0, 0.0, w, h));
            gfx.end();
            if p.layered {
                p.canvas.present(p.hwnd, None, 255, part);
            } else {
                unsafe {
                    let dc = windows::Win32::Graphics::Gdi::GetDC(Some(p.hwnd));
                    p.canvas.blit(dc);
                    windows::Win32::Graphics::Gdi::ReleaseDC(Some(p.hwnd), dc);
                }
            }
            if let Some(s) = wake {
                let t = match k {
                    Kind::Clip => T::ClipTip,
                    Kind::Settings => T::SettingsTip,
                    Kind::Note => T::NoteTip,
                    _ => T::IslandTip,
                };
                self.after(t, s);
            }
        }
        self.gfx = Some(gfx);
        p.dirty |= self.drawing.take().is_some_and(|d| d.1);
        self.panes.insert(k, p);
        if k == Kind::Island {
            self.after_island_draw();
        }
    }

    /// Redraws only the little bars, about twenty times a second while music plays.
    fn wave_tick(&mut self) {
        let glassy = self.isl.surface_is_glass();
        let Some(p) = self.panes.get_mut(&Kind::Island) else { return };
        if self.isl.hidden() || p.ui.waves.is_empty() || p.ui.animating || p.dirty {
            return;
        }
        if glassy {
            // The surface behind the bars isn't one colour, so it's painted again, but only there.
            let s = p.canvas.scale;
            let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, 0f32, 0f32);
            for w in &p.ui.waves {
                (l, t, r, b) = (l.min(w.r.x), t.min(w.r.y), r.max(w.r.right()), b.max(w.r.bottom()));
            }
            let part = RECT {
                left: ((l - 2.0) * s).max(0.0) as i32,
                top: ((t - 2.0) * s).max(0.0) as i32,
                right: (((r + 2.0) * s).ceil() as i32).min(p.canvas.w),
                bottom: (((b + 2.0) * s).ceil() as i32).min(p.canvas.h),
            };
            self.draw(Kind::Island, Some(part));
            if self.animating() {
                self.redraw(Kind::Island); // something else began to move meanwhile
            }
            return self.after(T::Wave, WAVE);
        }
        let Some(gfx) = self.gfx.as_mut() else { return };
        let s = p.canvas.scale;
        for w in &p.ui.waves {
            let r = RECT {
                left: ((w.r.x - 1.0) * s).floor().max(0.0) as i32,
                top: ((w.r.y - 1.0) * s).floor().max(0.0) as i32,
                right: (((w.r.right() + 1.0) * s).ceil() as i32).min(p.canvas.w),
                bottom: (((w.r.bottom() + 1.0) * s).ceil() as i32).min(p.canvas.h),
            };
            gfx.begin(&p.canvas, Some(r), Color::BLACK);
            ui::draw_wave(gfx, w.r, w.bars, w.tint, Some(ui::wave_clock()));
            gfx.end();
            p.canvas.present(p.hwnd, None, 255, Some(r));
        }
        self.after(T::Wave, WAVE);
    }

    // -- menus --

    /// Shows a Windows menu at the pointer, then runs the chosen item.
    pub fn menu(&mut self, items: Vec<MenuItem>) {
        self.later(move || run_menu(items));
    }

    /// While Windows runs its own loop, a plain timer keeps our animations going.
    pub fn set_modal(&mut self, on: bool) {
        self.modal = on;
        unsafe {
            if on {
                SetTimer(Some(self.host), MODAL, 15, None);
            } else {
                let _ = KillTimer(Some(self.host), MODAL);
            }
        }
    }
}

pub type Action = Box<dyn FnOnce(&mut App)>;

pub enum MenuItem {
    Do(String, Action),
    Checked(String, bool, Action),
    Label(String),
    Line,
}

pub fn item(label: &str, f: impl FnOnce(&mut App) + 'static) -> MenuItem {
    MenuItem::Do(label.replace('&', "&&"), Box::new(f))
}
pub fn choice(label: &str, on: bool, f: impl FnOnce(&mut App) + 'static) -> MenuItem {
    MenuItem::Checked(label.replace('&', "&&"), on, Box::new(f))
}

fn run_menu(items: Vec<MenuItem>) {
    use windows::core::HSTRING;
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, it) in items.iter().enumerate() {
            let id = i + 1;
            let _ = match it {
                MenuItem::Do(s, _) => AppendMenuW(menu, MF_STRING, id, &HSTRING::from(s.as_str())),
                MenuItem::Checked(s, on, _) => {
                    AppendMenuW(menu, if *on { MF_STRING | MF_CHECKED } else { MF_STRING }, id, &HSTRING::from(s.as_str()))
                }
                MenuItem::Label(s) => AppendMenuW(menu, MF_STRING | MF_GRAYED, id, &HSTRING::from(s.as_str())),
                MenuItem::Line => AppendMenuW(menu, MF_SEPARATOR, 0, None),
            };
        }
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let before = GetForegroundWindow();
        let owner = host();
        with(|a| a.set_modal(true));
        // Without this the menu wouldn't close when clicking elsewhere.
        let _ = SetForegroundWindow(owner);
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, owner, None).0 as usize;
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if GetForegroundWindow() == owner && !before.is_invalid() {
            let _ = SetForegroundWindow(before);
        }
        with(|a| {
            a.set_modal(false);
            a.pointer_check();
        });
        if picked > 0 {
            if let Some(MenuItem::Do(_, f) | MenuItem::Checked(_, _, f)) = items.into_iter().nth(picked - 1) {
                with(f);
            }
        }
    }
}
