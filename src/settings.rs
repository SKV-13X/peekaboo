//! What the person chose, and the little state that must survive a restart.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::sys;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Default, Debug)]
pub enum Style {
    /// Black and flush with the top edge.
    #[default]
    Notch,
    /// Black at rest, smoky glass when open.
    Glass,
    /// A glass capsule that hovers below the edge.
    Floating,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Default, Debug)]
pub enum Tuck {
    /// Shrinks to a sliver when nothing is happening and a window fills the screen.
    Maximised,
    /// Shrinks whenever nothing is happening.
    Idle,
    #[default]
    Never,
}

/// The size of the resting island to begin with, and the least and most it can be, in points.
pub const REST: (f32, f32) = (84.0, 14.0);
pub const REST_W: (f32, f32) = (60.0, 300.0);
pub const REST_H: (f32, f32) = (10.0, 32.0);

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub style: Style,
    /// When to shrink to a thin line. (Called `tuck` in 1.1.0, which hid the island by default.)
    pub shrink: Tuck,
    /// Device name of the display to use, or empty for the main one.
    pub display: String,
    /// Where the island sits on its display, from 0 to 1 each way. Only Floating leaves the top.
    pub at_x: f32,
    pub at_y: f32,
    /// It sits in the taskbar, and opens upwards.
    pub on_taskbar: bool,
    /// Right beside the clock and system icons.
    pub by_tray: bool,
    /// Width and height of the resting island. Read them with `rest`.
    pub rest_w: f32,
    pub rest_h: f32,
    pub over_fullscreen: bool,
    pub hover_open: bool,
    pub track_peek: bool,
    pub gestures: bool,
    pub tips: bool,
    pub meeting_in_island: bool,
    pub idle_clock: bool,

    pub light: bool,
    pub light_power: bool,
    pub light_wake: bool,
    pub light_moments: bool,

    pub hud_volume: bool,
    pub hud_brightness: bool,
    pub hud_battery: bool,

    pub calendar: String,
    pub allow_links: bool,
    pub clear_shelf: bool,
    pub devices: bool,

    pub drop: bool,
    pub link_minutes: u32,

    pub clipboard: bool,
    pub image_words: bool,
    pub link_previews: bool,
    pub undo: bool,
    pub history_hours: u32,

    pub note_starts_new: bool,

    pub privacy_share: bool,
    pub privacy_mirror: bool,
    pub privacy_camera: bool,
    pub hide_from_capture: bool,

    pub catch_downloads: bool,
    pub catch_shots: bool,
    pub calls: bool,
    /// Apps that use the microphone all the time, by Windows' name for them.
    pub calls_ignored: Vec<String>,
    pub task_alerts: bool,
    /// The top task takes the island when there's no music. (Called `task_in_island`, and on, before 1.3.2.)
    pub show_task: bool,

    // State
    /// Microphones Peekaboo muted, to be given back.
    pub mics_muted: Vec<String>,
    /// The tab the island was left on, by its title.
    pub last_tab: String,
    pub focus_end: f64,
    pub focus_paused: f64,
    pub focus_total: f64,
    pub alarm: f64,
    pub task: String,
    pub welcomed: bool,
    pub tip_last: f64,
    pub tips_shown: HashMap<String, u32>,
    pub tips_used: HashMap<String, bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            style: Style::Notch,
            shrink: Tuck::Never,
            display: String::new(),
            at_x: 0.5,
            at_y: 0.0,
            on_taskbar: false,
            by_tray: false,
            rest_w: REST.0,
            rest_h: REST.1,
            over_fullscreen: false,
            hover_open: true,
            track_peek: true,
            gestures: true,
            tips: true,
            meeting_in_island: true,
            idle_clock: false,
            light: true,
            light_power: true,
            light_wake: true,
            light_moments: true,
            hud_volume: true,
            hud_brightness: true,
            hud_battery: true,
            calendar: String::new(),
            allow_links: false,
            clear_shelf: true,
            devices: true,
            drop: true,
            link_minutes: 30,
            clipboard: true,
            image_words: false,
            link_previews: true,
            undo: true,
            history_hours: 24,
            note_starts_new: true,
            privacy_share: true,
            privacy_mirror: true,
            privacy_camera: false,
            hide_from_capture: false,
            catch_downloads: true,
            catch_shots: true,
            calls: true,
            calls_ignored: Vec::new(),
            task_alerts: true,
            show_task: false,
            mics_muted: Vec::new(),
            last_tab: String::new(),
            focus_end: 0.0,
            focus_paused: 0.0,
            focus_total: 0.0,
            alarm: 0.0,
            task: String::new(),
            welcomed: false,
            tip_last: 0.0,
            tips_shown: HashMap::new(),
            tips_used: HashMap::new(),
        }
    }
}

impl Settings {
    fn path() -> std::path::PathBuf {
        sys::data_dir().join("settings.json")
    }
    pub fn load() -> Settings {
        std::fs::read(Self::path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            let _ = sys::write_safely(&Self::path(), &b);
        }
    }
    /// Width and height of the resting island, within what it can be.
    pub fn rest(&self) -> (f32, f32) {
        (self.rest_w.clamp(REST_W.0, REST_W.1), self.rest_h.clamp(REST_H.0, REST_H.1))
    }
    /// Copies and undo history older than this are dropped.
    pub fn history_cutoff(&self) -> f64 {
        sys::now() - self.history_hours as f64 * 3600.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_or_partial_files_still_load() {
        let s: Settings = serde_json::from_str(r#"{"style":"Glass","unknown":1}"#).unwrap();
        assert_eq!(s.style, Style::Glass);
        assert!(s.hover_open);
        // Without a saved place it sits at the top centre.
        assert!(!s.on_taskbar && !s.by_tray);
        assert_eq!((s.at_x, s.at_y), (0.5, 0.0));
    }

    #[test]
    fn resting_size_stays_sensible() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.rest(), REST);
        let s: Settings = serde_json::from_str(r#"{"rest_w":-5,"rest_h":9000}"#).unwrap();
        assert_eq!(s.rest(), (REST_W.0, REST_H.1));
    }
}
