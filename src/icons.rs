//! Symbols from Segoe Fluent Icons (Windows 11) and Segoe MDL2 Assets (Windows 10).
//! Every one here exists in both.

pub const CALENDAR: char = '\u{E787}';
pub const TIMER: char = '\u{E916}';
pub const SHELF: char = '\u{E7B8}';
pub const SEND: char = '\u{E724}';
pub const UNDO: char = '\u{E7A7}';
pub const PLAY_TAB: char = '\u{E768}';
pub const HELP: char = '\u{E897}';
pub const PIN: char = '\u{E718}';
pub const PINNED: char = '\u{E840}';
pub const GEAR: char = '\u{E713}';
pub const NOTE: char = '\u{E70F}';
pub const CLOSE: char = '\u{E8BB}';
pub const CHECK: char = '\u{E73E}';
pub const PLUS: char = '\u{E710}';
pub const MINUS: char = '\u{E738}';
pub const LINK: char = '\u{E71B}';
pub const DOCUMENT: char = '\u{E8A5}';
pub const PHOTO: char = '\u{E91B}';
pub const SEARCH: char = '\u{E721}';
pub const MORE: char = '\u{E712}';
pub const DELETE: char = '\u{E74D}';
pub const RENAME: char = '\u{E8AC}';
pub const MOVE: char = '\u{E8DE}';
pub const BELL: char = '\u{EA8F}';
pub const BOLT: char = '\u{E945}';
pub const SUN: char = '\u{E706}';
pub const BLUETOOTH: char = '\u{E702}';
pub const PC: char = '\u{E977}';
pub const LAPTOP: char = '\u{E7F8}';
pub const PHONE: char = '\u{E8EA}';
pub const MOUSE: char = '\u{E962}';
pub const KEYBOARD: char = '\u{E765}';
pub const GAMEPAD: char = '\u{E7FC}';
pub const HEADPHONES: char = '\u{E7F6}';
pub const SPEAKER: char = '\u{E7F5}';
pub const QR: char = '\u{ED14}';
pub const HIDDEN: char = '\u{ED1A}';
pub const VIDEO: char = '\u{E714}';
pub const MUSIC: char = '\u{EC4F}';
pub const COPY: char = '\u{E8C8}';
pub const TEXT: char = '\u{E8E4}';
pub const POINTER: char = '\u{E8B0}';
pub const SWIPE_X: char = '\u{E8AB}';
pub const SWIPE_Y: char = '\u{E8CB}';
pub const NEARBY: char = '\u{E72D}';
pub const INFO: char = '\u{E946}';
pub const PANEL: char = '\u{E8A0}';
pub const COFFEE: char = '\u{EC32}';
pub const MUTE: char = '\u{E74F}';
pub const VOLUME_1: char = '\u{E993}';
pub const VOLUME_2: char = '\u{E994}';
pub const VOLUME_3: char = '\u{E995}';

pub const MOVE_ALL: char = '\u{E7C2}';
pub const FOLDER: char = '\u{E8B7}';
pub const SAVE: char = '\u{E74E}';
pub const OPEN: char = '\u{E8A7}';
pub const SPACES: char = '\u{E7C4}';
pub const TASKS: char = '\u{E9D5}';
pub const UP: char = '\u{E74A}';
pub const MIC: char = '\u{E720}';
pub const MIC_OFF: char = '\u{EC54}';
pub const MIXER: char = '\u{E9E9}';
pub const DOWNLOAD: char = '\u{E896}';

pub fn battery(percent: i32, charging: bool) -> char {
    let step = ((percent.clamp(0, 100) + 5) / 10) as u32;
    let base = if charging { 0xE85A } else { 0xE850 };
    char::from_u32(match (charging, step) {
        (false, 10) => 0xE83F,
        (true, 9) => 0xE83E,
        (true, 10) => 0xEA93,
        (_, s) => base + s,
    })
    .unwrap_or('\u{E83F}')
}
