<p align="center"><img src="assets/AppIcon.png" width="96" alt="The Peekaboo icon: two eyes peeking out of a black island"></p>

<p align="center"><img src="docs/images/banner.png" alt="Peekaboo: the island open at the top of the screen, showing the song that is playing"></p>

<p align="center">
Peekaboo puts a small island at the top of your Windows screen. It rests out of the way, peeks out when something<br>
happens, and opens when you point at it: music, meetings, timers, files, clipboard and more.
</p>

<p align="center"><a href="https://github.com/SKV-13X/peekaboo/releases/latest/download/Peekaboo-setup.exe"><b>Download Peekaboo for Windows</b></a></p>

<p align="center">Windows 10 and 11 · Written in Rust · MIT licence</p>

![The island resting, peeking out with a song, and fully open](docs/images/states.png)

## Why it's light

- **One program of about 1.6 MB.** No web engine and no runtime to install.
- **Almost nothing at rest.** It waits for Windows to say that something changed instead of checking over and over. With
  music paused it used about 0.02% of one processor core and 19 MB of memory on an Intel Core Ultra X7 laptop.
- **Private.** No accounts, no ads and no usage counts. Your data stays on your PC.

## What it does

| | |
|---|---|
| **Now Playing** | Artwork, scrubbing, volume and an output picker for anything Windows' media controls can see |
| **Today** | Your next meeting with one-click Join, an alarm and the latest alert |
| **Focus** | A timer that stays in the island and the tray, with an option to keep the PC awake |
| **Shelf** | Drag files in, drag them out anywhere. The originals never move |
| **Drop** | Send files with Windows' sharing, or with a link and QR code for any phone or browser on your network |
| **Undo** | Reopen the app you just closed, or put back a file you moved, renamed or deleted |
| **Clipboard** | Everything you copied in the last day or week, searchable |
| **Notes** | A small floating note over any window |
| **Devices** | Bluetooth devices, their battery, and one-click connect for headphones |
| **Downloads and screenshots** | Peek out when they're ready: open, show, copy the text in a picture, or keep on the shelf |
| **Calls** | Which app is using the microphone and for how long, and one shortcut that mutes every microphone |
| **App volumes** | A volume for each app, in Now Playing |
| **Tasks** | A small to-do list. The top one can sit in the island while you work |
| **Workspaces** | Saves which apps are open and where their windows are, and brings them back in one click. Chrome, Edge, Brave and Vivaldi windows come back in their own profile with their tabs |
| **Task alerts** | Says when a long command or Claude Code finishes, fails or needs you |
| **Privacy** | Hides titles, notes and alerts, by itself while the screen is captured or shared |

![Four cards: Today, Tasks, Focus and Drop](docs/images/cards.png)

**Clipboard history** opens with Ctrl+Alt+V:

![The clipboard history window](docs/images/clipboard.png)

## Install

1. Download [Peekaboo-setup.exe](https://github.com/SKV-13X/peekaboo/releases/latest/download/Peekaboo-setup.exe).
2. Open it. It needs no administrator rights and nothing else installed.
3. Windows may say it protected your PC, because the app isn't code-signed yet. Click **More info**, then **Run anyway**.

Peekaboo is for 64-bit Windows. It's made on Windows 11 and should work on Windows 10, but hasn't been tested there. To remove
it, use Windows' **Settings › Apps**. Your settings and notes are kept. You can also [build it yourself](#build).

## Moving and resizing it

It starts at the top centre. Drag it by any empty part. Floating goes anywhere on the screen; Notch and Glass slide along the
top edge. Drop any style on the taskbar and it becomes a small pill there that opens upwards. It snaps to the top centre, and
to a place beside the clock and system icons. **Settings › Island › Position** has both.

**Settings › Island › Resting size** sets how wide and how tall it is when nothing is open.

![Settings, with the three styles and the resting size](docs/images/settings.png)

## Shortcuts

| Keys | |
|---|---|
| Ctrl+Alt+Space | Open or close (Ctrl+Alt+I if another app has it) |
| Ctrl+Alt+V | Clipboard |
| Ctrl+Alt+N | Floating note |
| Ctrl+Alt+Z | Undo last |
| Ctrl+Alt+P | Privacy mode |
| Ctrl+Alt+T | Add a task |
| Ctrl+Alt+M | Mute or unmute every microphone |

## When long tasks finish

`prun.exe` sits next to `Peekaboo.exe`. Put it in front of any command, and the island says when it's done, with the time it
took. It passes on the exit code, and commands under 8 seconds stay quiet.

```powershell
prun npm run build
prun --say "Backup" "All files copied"
```

**Settings › Work** has buttons that copy a line for your PowerShell profile and the hooks for Claude Code.

## For scripts

Turn on **Settings › General › Let links post alerts, progress and notes**, then:
(The installer sets up `peekaboo://` links.)

```powershell
start "peekaboo://notify?title=Build%20finished&body=0%20errors"
start "peekaboo://activity?id=build&app=Cargo&title=Building&progress=0.5"
start "peekaboo://activity?id=build&end=1"
```

Always available: `peekaboo://timer`, `today`, `shelf`, `clipboard`, `note`, `undo`, `tasks`, `workspaces`, `privacy`, `settings`, `drop?path=C:\file`.

## Build

Needs [Rust](https://rustup.rs) (MSVC) and the Visual Studio C++ Build Tools. NSIS is only needed for the installer.

```powershell
cargo test
cargo build --release
powershell -ExecutionPolicy Bypass -File scripts\package.ps1   # dist\Peekaboo.exe and the installer
```

Set `PEEKABOO_DATA` to a folder to run a test copy with its own settings and history.

## Source map

| File | |
|---|---|
| `app.rs`, `main.rs` | The core: events, one timer, drawing, start-up |
| `gfx.rs`, `pixels.rs`, `ui.rs` | Software Direct2D, pictures, springs and controls |
| `island.rs`, `cards.rs`, `panes.rs` | The island, its cards, windows and input |
| `media.rs`, `audio.rs`, `power.rs`, `bluetooth.rs` | Windows' media, sound, power and devices |
| `calendar.rs`, `live.rs`, `focus.rs` | Meetings, alerts and links, the timer |
| `shelf.rs`, `share.rs`, `recents.rs` | Files in and out, sending, undo |
| `clipboard.rs`, `clip_win.rs`, `note.rs`, `settings_win.rs` | The other windows |
| `catch.rs`, `calls.rs`, `mixer.rs` | Downloads and screenshots, calls and muting, app volumes |
| `todo.rs`, `entry.rs`, `spaces.rs` | Tasks, typing in the island, workspaces |
| `browser.rs` | Browser profiles and tabs for workspaces |
| `alerts.rs`, `bin/prun.rs` | Task alerts and their helper program |
| `privacy.rs`, `light.rs`, `tray.rs`, `tips.rs` | Automatic privacy, light effects, tray, tips |

Why it is built this way: [docs/PLAN.md](docs/PLAN.md).

## Good to know

- Everything stays on this PC, in `%LOCALAPPDATA%\Peekaboo`. Peekaboo goes online only to fetch a calendar you connect and to
  preview a copied link you select.
- Browsers don't share the addresses of open tabs. When you save a workspace, Peekaboo reads the tab names and looks them up in
  that profile's history on this PC. The addresses are kept in `workspaces.json`. Private windows are never saved.
- Drop links are plain HTTP on your own network. Avoid them on public Wi-Fi.
- The island draws itself, so screen readers can't read it yet.
- The app isn't code-signed, so SmartScreen may warn the first time.
- Not possible on Windows: a lock-screen card, iPhone Live Activities, and blur behind the glass styles.

## Licence

MIT licensed. See [LICENSE](LICENSE). Dynamic Island is Apple's name for its iPhone feature. Peekaboo has
no connection with Apple. The song, people and files in the pictures are made up.
