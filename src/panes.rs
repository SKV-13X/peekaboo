//! The windows: making them, passing pointer and keys to them, and noticing which
//! app is in front.

use windows::core::{w, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, COPYDATASTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{with, App, Kind, Pane, T, WM_EVENTS, WM_TRAY};
use crate::gfx::Canvas;
use crate::island::{Tab, CANVAS};
use crate::ui::UiState;
use crate::{shelf, sys};

/// Keys and what they do, in the order of `App::shortcut`.
pub const SHORTCUTS: [(&str, &str); 7] = [
    ("Ctrl+Alt+Space", "Open or close"),
    ("Ctrl+Alt+V", "Clipboard"),
    ("Ctrl+Alt+N", "Floating note"),
    ("Ctrl+Alt+Z", "Undo last"),
    ("Ctrl+Alt+P", "Privacy mode"),
    ("Ctrl+Alt+T", "Add a task"),
    ("Ctrl+Alt+M", "Mute microphones"),
];
const KEYS: [VIRTUAL_KEY; 7] = [VK_SPACE, VK_V, VK_N, VK_Z, VK_P, VK_T, VK_M];

pub fn register_classes() -> bool {
    unsafe {
        let Ok(m) = GetModuleHandleW(None) else { return false };
        let class = |name: PCWSTR, proc: WNDPROC| WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: proc,
            hInstance: m.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(m.into()), PCWSTR(1 as *const u16)).unwrap_or_default(),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassW(&class(w!("PeekabooHost"), Some(host_proc))) != 0
            && RegisterClassW(&class(w!("PeekabooPane"), Some(pane_proc))) != 0
    }
}

/// The hidden window that hears about everything: tray, shortcuts, clipboard, power.
pub fn create_host() -> windows::core::Result<HWND> {
    unsafe { CreateWindowExW(WS_EX_TOOLWINDOW, w!("PeekabooHost"), sys::host_title(), WS_POPUP, 0, 0, 0, 0, None, None, None, None) }
}

pub fn listen(host: HWND) {
    unsafe {
        let _ = AddClipboardFormatListener(host);
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT);
    }
}

/// Registers the shortcuts. Returns the ones another app already has, and whether opening
/// the island had to move to Ctrl+Alt+I (several apps use Ctrl+Alt+Space).
pub fn hotkeys(host: HWND) -> (Vec<usize>, bool) {
    let set = |i: usize, k: VIRTUAL_KEY| unsafe {
        RegisterHotKey(Some(host), i as i32 + 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, k.0 as u32).is_ok()
    };
    let mut taken = Vec::new();
    let mut moved = false;
    for (i, k) in KEYS.iter().enumerate() {
        if !set(i, *k) {
            moved = i == 0 && set(0, VK_I);
            if !moved {
                taken.push(i);
            }
        }
    }
    (taken, moved)
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, h: HWND, _: i32, _: i32, _: u32, _: u32) {
    with(|a| a.front_changed(h));
}

unsafe extern "system" fn on_moved(_: HWINEVENTHOOK, _: u32, h: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && child == 0 && h == GetForegroundWindow() {
        with(|a| a.after(T::Fullscreen, 0.15));
    }
}

unsafe extern "system" fn on_tray_moved(_: HWINEVENTHOOK, _: u32, h: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && h.0 as isize == TRAY.get() {
        with(|a| a.follow_tray());
    }
}

thread_local! {
    /// The part of the taskbar with the system icons.
    static TRAY: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static MOVED: std::cell::Cell<Option<HWINEVENTHOOK>> = const { std::cell::Cell::new(None) };
}

// ---- the hidden window -------------------------------------------------------------

unsafe extern "system" fn host_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_EVENTS => {
            with(|a| a.on_events());
        }
        WM_TIMER => {
            with(|a| a.on_timer(wp.0));
        }
        WM_HOTKEY => {
            with(|a| a.shortcut(wp.0 as i32));
        }
        WM_TRAY => match lp.0 as u32 & 0xffff {
            WM_LBUTTONUP => {
                with(|a| a.toggle());
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                with(|a| a.tray_menu());
            }
            _ => {}
        },
        WM_CLIPBOARDUPDATE => {
            with(|a| {
                a.shot_copied();
                a.clipboard_changed();
            });
        }
        WM_INPUT => {
            clicked_elsewhere(lp);
            return DefWindowProcW(h, msg, wp, lp);
        }
        WM_POWERBROADCAST => {
            match wp.0 as u32 {
                PBT_POWERSETTINGCHANGE => {
                    with(|a| a.power_setting(lp));
                }
                PBT_APMPOWERSTATUSCHANGE => {
                    with(|a| a.power_news());
                }
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                    with(|a| a.catch_up());
                }
                _ => {}
            }
            return LRESULT(1);
        }
        WM_TIMECHANGE => {
            with(|a| a.catch_up());
        }
        WM_WTSSESSION_CHANGE => {
            const LOCK: usize = 7;
            const UNLOCK: usize = 8;
            match wp.0 {
                LOCK => with(|a| a.set_locked(true)),
                UNLOCK => with(|a| a.set_locked(false)),
                _ => None,
            };
        }
        WM_DEVICECHANGE => {
            with(|a| a.after(T::Devices, 1.2));
        }
        WM_DISPLAYCHANGE => {
            with(|a| {
                a.place_island();
                a.after(T::Fullscreen, 0.5);
                a.after(T::Privacy, 1.0);
            });
        }
        WM_SETTINGCHANGE => {
            with(|a| {
                a.reduce_motion = reduced_motion();
                a.place_island(); // the taskbar may have changed size or hidden itself
                a.after(T::Fullscreen, 0.5);
            });
        }
        WM_COPYDATA => {
            // Another copy was started and passes on what it was asked to do.
            if let Some(c) = (lp.0 as *const COPYDATASTRUCT).as_ref() {
                if (c.dwData == 0x5645 || c.dwData == 0x5646) && c.cbData < 65536 && c.cbData % 2 == 0 && !c.lpData.is_null() {
                    let s = std::slice::from_raw_parts(c.lpData as *const u16, c.cbData as usize / 2);
                    let s = sys::from_wide(s);
                    crate::app::post(if c.dwData == 0x5646 { crate::app::Ev::Alert(s) } else { crate::app::Ev::Uri(s) });
                }
            }
            return LRESULT(1);
        }
        WM_ENDSESSION if wp.0 != 0 => {
            with(|a| {
                a.note_hide();
                a.set.save();
            });
        }
        WM_CLOSE => {
            with(|a| a.quit());
        }
        _ => {
            if msg == taskbar_created() && msg != 0 {
                with(|a| {
                    a.tray.lost();
                    a.tray_refresh();
                });
            }
            return DefWindowProcW(h, msg, wp, lp);
        }
    }
    LRESULT(0)
}

fn taskbar_created() -> u32 {
    use std::sync::OnceLock;
    static M: OnceLock<u32> = OnceLock::new();
    *M.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

pub fn reduced_motion() -> bool {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut BOOL as *mut _), Default::default());
    }
    !on.as_bool()
}

unsafe fn clicked_elsewhere(lp: LPARAM) {
    let mut r = RAWINPUT::default();
    let mut n = size_of::<RAWINPUT>() as u32;
    GetRawInputData(HRAWINPUT(lp.0 as *mut _), RID_INPUT, Some(&mut r as *mut _ as *mut _), &mut n, size_of::<RAWINPUTHEADER>() as u32);
    let down = RI_MOUSE_LEFT_BUTTON_DOWN | RI_MOUSE_RIGHT_BUTTON_DOWN;
    if r.header.dwType == RIM_TYPEMOUSE.0 && r.data.mouse.Anonymous.Anonymous.usButtonFlags as u32 & down != 0 {
        with(|a| {
            a.pointer_check();
            if !a.isl.inside && !a.modal && !a.isl.stay {
                a.collapse();
            }
        });
    }
}

// ---- windows we draw -----------------------------------------------------------------

fn kind_of(h: HWND) -> Option<Kind> {
    match unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) } {
        1 => Some(Kind::Island),
        2 => Some(Kind::Clip),
        3 => Some(Kind::Settings),
        _ => None,
    }
}

unsafe extern "system" fn pane_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(kind) = kind_of(h) else { return DefWindowProcW(h, msg, wp, lp) };
    let at = || ((lp.0 & 0xffff) as i16 as f32, ((lp.0 >> 16) & 0xffff) as i16 as f32);
    match msg {
        WM_MOUSEMOVE => {
            let (x, y) = at();
            with(|a| a.pane_moved(kind, Some((x, y))));
        }
        WM_MOUSELEAVE => {
            with(|a| a.pane_moved(kind, None));
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            SetCapture(h);
            let (x, y) = at();
            with(|a| {
                a.pane_moved(kind, Some((x, y)));
                a.pane_pressed(kind, msg == WM_LBUTTONDBLCLK);
            });
        }
        WM_LBUTTONUP => {
            let (x, y) = at();
            with(|a| {
                a.pane_moved(kind, Some((x, y)));
                if let Some(p) = a.panes.get_mut(&kind) {
                    p.ui.up();
                    p.dirty = true;
                }
                if kind == Kind::Island {
                    a.island_dropped();
                }
            });
            let _ = ReleaseCapture();
        }
        WM_CAPTURECHANGED => {
            with(|a| {
                if kind == Kind::Island && a.isl.grab.take().is_some_and(|g| g.moved) {
                    a.save_soon();
                }
                if let Some(p) = a.panes.get_mut(&kind).filter(|p| p.ui.holding()) {
                    p.ui.release();
                    p.dirty = true;
                }
            });
        }
        WM_RBUTTONUP => {
            with(|a| {
                if let Some(p) = a.panes.get_mut(&kind) {
                    p.ui.right();
                    p.dirty = true;
                }
            });
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let d = (wp.0 >> 16) as i16 as f32 / 120.0 * 56.0;
            let (dx, dy) = if msg == WM_MOUSEHWHEEL { (d, 0.0) } else { (0.0, d) };
            with(|a| {
                if let Some(p) = a.panes.get_mut(&kind) {
                    p.ui.wheel(dx, dy);
                    p.dirty = true;
                }
                if kind == Kind::Island {
                    a.island_wheel(dx, dy);
                }
            });
        }
        WM_MOUSEACTIVATE if kind == Kind::Island => return LRESULT(MA_NOACTIVATE as isize),
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let held = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
            let (ctrl, shift) = (held(VK_CONTROL), held(VK_SHIFT));
            let used = with(|a| a.pane_key(kind, wp.0 as u16, ctrl, shift)).unwrap_or(false);
            if !used {
                return DefWindowProcW(h, msg, wp, lp);
            }
        }
        WM_CHAR if kind != Kind::Settings => {
            // Emoji arrive as two halves.
            thread_local! { static HIGH: std::cell::Cell<u16> = const { std::cell::Cell::new(0) }; }
            let c = wp.0 as u16;
            if (0xD800..0xDC00).contains(&c) {
                HIGH.set(c);
            } else {
                let pair = [HIGH.replace(0), c];
                let from = if pair[0] == 0 { 1 } else { 0 };
                for ch in char::decode_utf16(pair[from..].iter().copied()).flatten() {
                    with(|a| match kind {
                        Kind::Clip => a.clip_char(ch),
                        _ => {
                            a.entry_char(ch);
                        }
                    });
                }
            }
        }
        WM_ACTIVATE if wp.0 as u32 & 0xffff == WA_INACTIVE => {
            with(|a| a.pane_left(kind));
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            with(|a| {
                if let Some(p) = a.panes.get(&kind) {
                    p.canvas.blit(dc);
                }
            });
            let _ = EndPaint(h, &ps);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_DPICHANGED if kind == Kind::Settings => {
            if let Some(r) = (lp.0 as *const RECT).as_ref() {
                let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                with(|a| a.pane_resized(kind));
            }
        }
        WM_CLOSE => {
            with(|a| a.pane_close(kind));
        }
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

fn monitor_info(m: HMONITOR) -> (MONITORINFOEXW, f32) {
    let mut i = MONITORINFOEXW::default();
    i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let (mut x, mut y) = (96, 96);
    unsafe {
        let _ = GetMonitorInfoW(m, &mut i as *mut _ as *mut MONITORINFO);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    (i, x as f32 / 96.0)
}

/// Every display: its device name, a name to show, and whether it is the main one.
pub fn displays() -> Vec<(String, String, HMONITOR, bool)> {
    unsafe extern "system" fn add(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        (*(out.0 as *mut Vec<HMONITOR>)).push(m);
        true.into()
    }
    let mut all: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut all as *mut _ as isize));
    }
    all.into_iter()
        .enumerate()
        .map(|(n, m)| {
            let (i, _) = monitor_info(m);
            let r = i.monitorInfo.rcMonitor;
            let main = i.monitorInfo.dwFlags & 1 != 0;
            let name = format!("Display {} · {} × {}", n + 1, r.right - r.left, r.bottom - r.top);
            (sys::from_wide(&i.szDevice), name, m, main)
        })
        .collect()
}

impl App {
    /// The keys for a shortcut, as they are on this PC.
    pub fn keys(&self, i: usize) -> &'static str {
        if i == 0 && self.prefs.moved { "Ctrl+Alt+I" } else { SHORTCUTS[i].0 }
    }

    // -- the island's window --

    pub fn create_island(&mut self) {
        unsafe {
            let style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let Ok(hwnd) = CreateWindowExW(style, w!("PeekabooPane"), w!("Peekaboo island"), WS_POPUP, 0, 0, 10, 10, None, None, None, None) else {
                return;
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 1);
            self.isl.hwnd = hwnd;
            shelf::accept_drops(hwnd);
            let Ok(canvas) = Canvas::new(1, 1, 1.0) else { return };
            self.panes.insert(Kind::Island, Pane { hwnd, canvas, ui: UiState::default(), dirty: true, layered: true, tracking: false });
        }
        self.shield(Kind::Island);
        self.place_island();
        // It starts out visible as far as `update_visibility` knows, so nothing else would show it.
        if let Some(h) = self.panes.get(&Kind::Island).map(|p| p.hwnd) {
            self.later(move || unsafe {
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            });
        }
    }

    /// Puts the island at the top centre of its display.
    pub fn place_island(&mut self) {
        let all = displays();
        let Some(m) = all.iter().find(|d| d.0 == self.set.display).or(all.iter().find(|d| d.3)).or(all.first()) else { return };
        let (info, scale) = monitor_info(m.2);
        let r = info.monitorInfo.rcMonitor;
        (self.isl.monitor, self.isl.area, self.isl.scale) = (r, info.monitorInfo.rcWork, scale);
        let (w, h) = ((CANVAS.0 * scale).round() as i32, (CANVAS.1 * scale).round() as i32);
        let Some(p) = self.panes.get_mut(&Kind::Island) else { return };
        if p.canvas.w != w || p.canvas.h != h || p.canvas.scale != scale {
            if let Ok(c) = Canvas::new(w, h, scale) {
                p.canvas = c;
            }
        }
        p.dirty = true;
        let hwnd = p.hwnd;
        // The window goes where the open card fits on the display. The small island sits
        // off its middle when it's near an edge.
        let (x, y) = self.island_spot();
        // Beside the icons the card lines up with the island's right end.
        let x = self.tray_edge().map_or(x, |e| e - (crate::island::OPEN_W / 2.0 * scale) as i32);
        let half = ((crate::island::OPEN_W / 2.0 + 16.0) * scale) as i32;
        let cx = x.clamp((r.left + half).min(r.right - half), (r.right - half).max(r.left + half));
        let y = y.min(r.bottom - h).max(r.top);
        let was = std::mem::replace(&mut self.isl.anchor, (cx, y));
        self.island_shifted(((cx - was.0) as f32 / scale, (y - was.1) as f32 / scale));
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), cx - w / 2, y, w, h, SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        }
    }

    /// Hides the island over full-screen apps and while the PC is locked.
    pub fn update_visibility(&mut self) {
        let away = self.isl.locked
            || self.power.display_off
            || (self.isl.fullscreen && !self.set.over_fullscreen && !self.isl.open && self.isl.drag.is_none());
        if away == self.isl.hidden() {
            return;
        }
        self.set_island_hidden(away);
        let h = self.isl.hwnd;
        self.redraw(Kind::Island);
        self.later(move || unsafe {
            if away {
                let _ = ShowWindow(h, SW_HIDE);
            } else {
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
        });
        if !away {
            self.focus_tick();
        }
        self.call_tick();
    }

    pub fn set_locked(&mut self, on: bool) {
        self.isl.locked = on;
        if on {
            self.collapse();
            self.clip_deactivated();
        }
        self.update_visibility();
        if !on {
            self.catch_up();
            if self.set.light_wake {
                self.light_play(crate::light::Glow::Wake);
            }
        }
    }

    /// After sleep or a clock change, everything timed is worked out again.
    pub fn catch_up(&mut self) {
        self.alarm_due();
        self.focus_tick();
        self.meeting_tick();
        self.after(T::Calendar, 3.0);
        self.media.send(crate::media::Cmd::Refresh);
    }

    // -- which app is in front --

    fn front_changed(&mut self, h: HWND) {
        self.stay_on_taskbar();
        self.after(T::Fullscreen, 0.1);
        if self.set.privacy_share || self.set.privacy_mirror {
            self.after(T::Privacy, 1.0);
        }
        // Follow the front window as it moves, so full screen inside an app is noticed.
        let ours = sys::window_pid(h) == std::process::id();
        let thread = unsafe { GetWindowThreadProcessId(h, None) };
        let pid = sys::window_pid(h);
        self.later(move || unsafe {
            if let Some(old) = MOVED.take() {
                let _ = UnhookWinEvent(old);
            }
            if !ours && pid != 0 {
                let k = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_moved), pid, thread, WINEVENT_OUTOFCONTEXT);
                MOVED.set(Some(k));
            }
        });
        if !ours {
            self.foreground_changed(h);
        }
    }

    /// The taskbar comes to the front when it's used. An island sitting in it goes back on top.
    fn stay_on_taskbar(&mut self) {
        if self.on_bar() && !self.isl.hidden() {
            unsafe {
                let _ = SetWindowPos(self.isl.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            }
        }
    }

    pub fn check_fullscreen(&mut self) {
        self.follow_tray();
        self.stay_on_taskbar();
        let (mut full, mut max) = (false, false);
        unsafe {
            let h = GetForegroundWindow();
            let class = sys::class_name(h);
            let shell = matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "XamlExplorerHostIslandWindow" | "ForegroundStaging");
            if !h.is_invalid() && sys::window_pid(h) != std::process::id() {
                if shell {
                    // Keep what was there before while the taskbar is in front.
                    if class != "Progman" && class != "WorkerW" {
                        max = self.isl.maximised;
                    }
                } else {
                    let mut r = RECT::default();
                    let _ = GetWindowRect(h, &mut r);
                    let m = self.isl.monitor;
                    let covers = r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
                    let zoomed = IsZoomed(h).as_bool();
                    let caption = GetWindowLongPtrW(h, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
                    full = covers && !(zoomed && caption);
                    let here = MonitorFromPoint(POINT { x: (m.left + m.right) / 2, y: m.top }, MONITOR_DEFAULTTONEAREST);
                    let same = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) == here;
                    full &= same;
                    // Snapped windows reach the top as well.
                    max = same && (zoomed || r.top <= m.top + 2);
                }
            } else {
                (full, max) = (self.isl.fullscreen, self.isl.maximised);
            }
        }
        if (full, max) != (self.isl.fullscreen, self.isl.maximised) {
            (self.isl.fullscreen, self.isl.maximised) = (full, max);
            self.update_visibility();
            self.redraw(Kind::Island);
        }
    }

    // -- pointer and keys --

    /// The island follows the pointer that holds it.
    pub fn island_dragged(&mut self, c: POINT) {
        let Some(mut g) = self.isl.grab else { return };
        if !g.moved && ((c.x - g.from.0) as f32).hypot((c.y - g.from.1) as f32) < 6.0 * self.isl.scale {
            return;
        }
        g.moved = true;
        self.isl.grab = Some(g);
        let m = self.isl.monitor;
        if c.x < m.left || c.x >= m.right || c.y < m.top || c.y >= m.bottom {
            // Carried onto another display.
            let to = unsafe { MonitorFromPoint(c, MONITOR_DEFAULTTONEAREST) };
            if let Some(d) = displays().into_iter().find(|d| d.2 == to) {
                self.set.display = if d.3 { String::new() } else { d.0 };
                self.place_island();
            }
        }
        let m = self.isl.monitor;
        let (w, h) = ((m.right - m.left).max(1) as f32, (m.bottom - m.top).max(1) as f32);
        let s = self.isl.scale;
        let x = (c.x - g.off.0 - m.left) as f32 / w;
        let y = (c.y - g.off.1 - m.top) as f32;
        self.set.at_x = x.clamp(0.0, 1.0);
        // Over the taskbar it settles into it. (Only when there is one along the bottom.)
        self.set.on_taskbar = self.isl.area.bottom < m.bottom && c.y >= self.isl.area.bottom;
        if self.floats() && !self.set.on_taskbar {
            let lowest = (self.isl.area.bottom - m.top) as f32 - 34.0 * s;
            let y = y.clamp(0.0, lowest);
            self.set.at_y = if y < 8.0 * s { 0.0 } else { y / h };
        }
        // Its first place, the top centre, pulls it in. Everywhere else it moves freely.
        // So does its place beside the system icons.
        self.set.by_tray = false;
        if self.set.on_taskbar {
            self.set.by_tray = true;
            let home = self.tray_edge().unwrap_or(m.right) as f32 - self.isl.pill_w / 2.0 * s;
            let here = m.left as f32 + self.set.at_x * w;
            self.set.by_tray = here > home - 70.0 * s;
        }
        let near_top = !self.floats() || y < 48.0 * s;
        if !self.set.on_taskbar && near_top && ((x - 0.5) * w).abs() < 64.0 * s {
            (self.set.at_x, self.set.at_y) = (0.5, 0.0);
        }
        self.place_island();
    }

    /// Let go: either it was moved, or it was only a click.
    pub fn island_dropped(&mut self) {
        let Some(g) = self.isl.grab.take() else { return };
        if g.moved {
            self.isl.nudge.to = 0.0;
            self.save_soon();
            self.pointer_check();
        } else {
            self.island_clicked_empty();
        }
        self.redraw(Kind::Island);
    }

    /// Back to the top centre.
    pub fn island_home(&mut self) {
        (self.set.at_x, self.set.at_y, self.set.on_taskbar) = (0.5, 0.0, false);
        self.save_soon();
        self.place_island();
    }

    /// Beside the clock and system icons.
    pub fn island_to_tray(&mut self) {
        (self.set.on_taskbar, self.set.by_tray) = (true, true);
        self.save_soon();
        self.place_island();
    }

    /// Notes where the system icons begin, and follows them as they come and go.
    pub fn follow_tray(&mut self) {
        let find = || unsafe {
            let bar = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
            FindWindowExW(Some(bar), None, w!("TrayNotifyWnd"), None).ok()
        };
        let Some(h) = find() else { return };
        let mut r = RECT::default();
        if unsafe { GetWindowRect(h, &mut r) }.is_err() || r.right <= r.left {
            return;
        }
        if TRAY.get() != h.0 as isize {
            TRAY.set(h.0 as isize);
            let (pid, thread) = (sys::window_pid(h), unsafe { GetWindowThreadProcessId(h, None) });
            unsafe {
                SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_tray_moved), pid, thread, WINEVENT_OUTOFCONTEXT);
            }
        }
        if self.isl.tray_left.replace(r.left) != Some(r.left) && self.set.by_tray && self.isl.grab.is_none() {
            self.place_island();
        }
    }

    fn pane_moved(&mut self, k: Kind, px: Option<(f32, f32)>) {
        if k == Kind::Island && self.isl.grab.is_some() {
            let mut c = POINT::default();
            return if px.is_some() && unsafe { GetCursorPos(&mut c) }.is_ok() {
                self.island_dragged(c)
            };
        }
        let Some(p) = self.panes.get_mut(&k) else { return };
        let s = p.canvas.scale;
        let pos = px.map(|(x, y)| (x / s, y / s));
        if px.is_some() && !p.tracking {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: p.hwnd, dwHoverTime: 0 };
            p.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
        }
        if px.is_none() {
            p.tracking = false;
        }
        if p.ui.moved(pos) || px.is_none() {
            p.dirty = true;
        }
        if k == Kind::Clip {
            p.dirty = true; // its list follows the pointer
        }
        if k == Kind::Island {
            let holding = p.ui.holding();
            let inside = pos.is_some_and(|p| self.island_rect().inset(-4.0, -4.0).contains(p));
            if !holding || inside {
                self.pointer(inside);
            }
        }
    }

    /// Looks where the pointer really is, after a menu or a drag.
    pub fn pointer_check(&mut self) {
        let mut c = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut c);
        }
        let Some((h, s)) = self.panes.get(&Kind::Island).map(|p| (p.hwnd, p.canvas.scale)) else { return };
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(h, &mut r);
        }
        let at = ((c.x - r.left) as f32 / s, (c.y - r.top) as f32 / s);
        let inside = self.island_rect().inset(-4.0, -4.0).contains(at);
        if !inside && self.isl.open && !self.isl.pinned && !self.isl.stay {
            self.after(T::Collapse, 0.32);
        }
        self.pointer(inside);
    }

    fn pane_pressed(&mut self, k: Kind, double: bool) {
        let Some(p) = self.panes.get_mut(&k) else { return };
        p.ui.down();
        if double {
            p.ui.double();
        }
        p.dirty = true;
        if k == Kind::Island && !p.ui.over_anything() {
            // A click or the start of a move. Which one is known when it's let go.
            let mut c = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut c);
            }
            let spot = self.island_spot();
            self.cancel(T::Expand);
            self.isl.grab = Some(crate::island::Grab { off: (c.x - spot.0, c.y - spot.1), from: (c.x, c.y), moved: false });
        }
    }

    fn pane_key(&mut self, k: Kind, vk: u16, ctrl: bool, shift: bool) -> bool {
        let key = VIRTUAL_KEY(vk);
        match k {
            Kind::Clip => self.clip_key(vk, ctrl, shift),
            Kind::Settings if key == VK_ESCAPE => {
                self.pane_close(k);
                true
            }
            Kind::Island => {
                if self.entry.typing && matches!(key, VK_LEFT | VK_RIGHT | VK_HOME | VK_END) {
                    self.entry.selected = false;
                    self.redraw(Kind::Island);
                }
                // While something is typed, only Esc and Tab mean anything else.
                if self.entry.typing && !matches!(key, VK_ESCAPE | VK_TAB) {
                    return false;
                }
                match key {
                    // Esc leaves the old name, and the card open.
                    VK_ESCAPE if self.entry.typing && matches!(self.entry.on, Some(crate::entry::Field::Rename(_))) => {
                        self.entry = Default::default();
                        self.redraw(Kind::Island);
                    }
                    VK_ESCAPE => self.collapse(),
                    VK_SPACE if self.media.active => self.media.send(crate::media::Cmd::Toggle),
                    VK_LEFT | VK_RIGHT | VK_TAB => {
                        let tabs: Vec<Tab> = Tab::BAR
                            .into_iter()
                            .filter(|t| (*t != Tab::Drop || self.set.drop) && (*t != Tab::Undo || self.set.undo))
                            .collect();
                        let n = tabs.len();
                        let i = tabs.iter().position(|t| *t == self.isl.tab).unwrap_or(0);
                        let back = key == VK_LEFT || (key == VK_TAB && shift);
                        self.select(tabs[if back { (i + n - 1) % n } else { (i + 1) % n }]);
                    }
                    _ => return false,
                }
                true
            }
            _ => false,
        }
    }

    /// Another window took the keyboard.
    fn pane_left(&mut self, k: Kind) {
        match k {
            Kind::Clip => self.clip_deactivated(),
            Kind::Island if self.isl.before.is_some() && !self.modal => {
                self.isl.before = None;
                self.entry.typing = false;
                if !self.isl.stay {
                    self.collapse();
                }
            }
            _ => {}
        }
    }

    /// Lets the arrow keys and Esc work after a shortcut opened the island.
    pub fn take_keyboard(&mut self) {
        let h = self.isl.hwnd;
        let front = unsafe { GetForegroundWindow() };
        if front != h || self.isl.before.is_none() {
            self.isl.before = Some(front);
        }
        self.later(move || unsafe {
            let _ = SetForegroundWindow(h);
        });
    }

    pub fn give_back_keyboard(&mut self) {
        let Some(before) = self.isl.before.take() else { return };
        let h = self.isl.hwnd;
        self.later(move || unsafe {
            if GetForegroundWindow() == h && !before.is_invalid() {
                let _ = SetForegroundWindow(before);
            }
        });
    }

    /// While the island is held open by a click, listens for a click somewhere else.
    pub fn watch_clicks(&mut self) {
        let on = self.isl.open && self.isl.pinned && !self.isl.stay;
        if on == self.isl.listening {
            return;
        }
        self.isl.listening = on;
        let d = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 2,
            dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
            hwndTarget: if on { self.host } else { HWND::default() },
        };
        unsafe {
            let _ = RegisterRawInputDevices(&[d], size_of::<RAWINPUTDEVICE>() as u32);
        }
    }

    pub fn shortcut(&mut self, n: i32) {
        if self.isl.locked {
            return;
        }
        match n {
            1 => self.toggle(),
            2 => {
                self.tip_used("clipboard");
                self.collapse();
                self.clip_toggle()
            }
            3 => {
                self.tip_used("note");
                self.collapse();
                self.note_toggle()
            }
            4 => {
                self.tip_used("undo");
                self.undo_last()
            }
            5 => self.privacy_toggle(),
            6 => {
                if self.isl.open && self.isl.tab == Tab::Tasks && self.isl.before.is_some() {
                    return self.collapse();
                }
                self.open_tab(Tab::Tasks);
                self.entry_start(crate::entry::Field::Task);
            }
            7 => self.mic_toggle(),
            _ => {}
        }
    }

    // -- other windows --

    pub fn pane_open(&mut self, k: Kind, w_pt: f32, h_pt: f32, title: &str) -> bool {
        if self.panes.contains_key(&k) {
            return false;
        }
        unsafe {
            let mut c = POINT::default();
            let _ = GetCursorPos(&mut c);
            let (info, scale) = monitor_info(MonitorFromPoint(c, MONITOR_DEFAULTTOPRIMARY));
            let area = info.monitorInfo.rcWork;
            let (w, h) = ((w_pt * scale).round() as i32, (h_pt * scale).round() as i32);
            let layered = k != Kind::Settings;
            let (ex, style) = if layered {
                (WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW, WS_POPUP)
            } else {
                (WS_EX_APPWINDOW, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX)
            };
            let mut r = RECT { left: 0, top: 0, right: w, bottom: h };
            if !layered {
                let _ = windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi(&mut r, style, false, ex, (scale * 96.0) as u32);
            }
            let (ow, oh) = (r.right - r.left, r.bottom - r.top);
            let x = (area.left + area.right - ow) / 2;
            let y = area.top + ((area.bottom - area.top - oh) / if layered { 3 } else { 2 }).max(0);
            let Ok(hwnd) = CreateWindowExW(ex, w!("PeekabooPane"), &HSTRING::from(title), style, x, y, ow, oh, None, None, None, None) else {
                return false;
            };
            if !layered {
                let dark = BOOL(1);
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
                // The title bar takes the page's colour on Windows 11.
                let caption = COLORREF(0x001a1919);
                let _ = DwmSetWindowAttribute(hwnd, windows::Win32::Graphics::Dwm::DWMWA_CAPTION_COLOR, &caption as *const _ as *const _, 4);
            }
            let Ok(canvas) = Canvas::new(w, h, scale) else {
                let _ = DestroyWindow(hwnd);
                return false;
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, if k == Kind::Clip { 2 } else { 3 });
            self.panes.insert(k, Pane { hwnd, canvas, ui: UiState::default(), dirty: true, layered, tracking: false });
        }
        self.shield(k);
        true
    }

    pub fn pane_show(&mut self, k: Kind, focus: bool) {
        let Some(h) = self.panes.get(&k).map(|p| p.hwnd) else { return };
        self.redraw(k);
        self.draw_all();
        self.later(move || unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = ShowWindow(h, if focus { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if focus {
                let _ = SetForegroundWindow(h);
            }
        });
    }

    pub fn pane_close(&mut self, k: Kind) {
        self.later(move || {
            if let Some(p) = with(|a| {
                let p = a.panes.remove(&k);
                if matches!(k, Kind::Clip | Kind::Settings) {
                    a.images.trim();
                }
                p
            })
            .flatten()
            {
                unsafe {
                    let _ = DestroyWindow(p.hwnd);
                }
            }
        });
    }

    fn pane_resized(&mut self, k: Kind) {
        let Some(p) = self.panes.get_mut(&k) else { return };
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(p.hwnd, &mut r);
            let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(p.hwnd).max(96);
            if let Ok(c) = Canvas::new(r.right, r.bottom, dpi as f32 / 96.0) {
                p.canvas = c;
            }
        }
        p.dirty = true;
    }

    /// Keeps a window out of screenshots and shared screens, if asked to.
    pub fn shield(&mut self, k: Kind) {
        if let Some(p) = self.panes.get(&k) {
            let how = if self.set.hide_from_capture { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
            unsafe {
                let _ = SetWindowDisplayAffinity(p.hwnd, how);
            }
        }
    }

    pub fn prune_history(&mut self) {
        self.prune_clips();
        self.prune_undo();
        self.after(T::Prune, 1800.0);
    }

    pub fn quit(&mut self) {
        self.set.save();
        unsafe { PostQuitMessage(0) };
    }
}
