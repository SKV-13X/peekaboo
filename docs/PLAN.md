# Peekaboo: plan

How Peekaboo is built, and why.

## Goals, in order

1. **Light.** One process, one small `.exe`, no web engine, no runtime, no GPU context. Zero timers when idle.
2. **Calm.** Three states (compact, peek, expanded), moved by springs.
3. **Native.** Use what Windows already has instead of rebuilding it.

## Why not Tauri, Electron or a GPU toolkit

| Option | Processes | Why not |
|---|---|---|
| Tauri / WebView2 | 1 + about 6 browser processes | Too heavy for something that is always running |
| Electron | 4+ | Heavier still |
| egui / iced / wgpu | 1 | Loads the graphics driver into the process and tends to redraw constantly |
| **Win32 + Direct2D (software) + layered windows** | **1** | Chosen |

Direct2D draws in software into a small bitmap that `UpdateLayeredWindow` hands to Windows. The island is tiny, so
this costs little while something moves and nothing at all when it is still. Transparent pixels let clicks through
to the app below with no mouse hook.

## Rules that keep it light

- No polling. Everything is a Windows event: media sessions, volume, power, clipboard, foreground app, file changes,
  registry changes for camera and screen capture.
- One timer, set for the next moment something has to happen, and off when there is no such moment.
- Frames are drawn only while a spring is moving.
- Windows other than the island (clipboard, note, settings, light) are created when opened and destroyed when closed.
- Worker threads exist only while they have work, except the ones that sleep on a Windows event.

## Feature map

| Feature | How |
|---|---|
| Now Playing | `GlobalSystemMediaTransportControlsSessionManager`, a public API |
| Volume, output picker | Core Audio; default output through `IPolicyConfig` |
| Volume / brightness / charging HUDs | Endpoint volume callback, power setting notifications |
| Today: next meeting with Join | Calendar link (ICS) from Google, Outlook or iCloud |
| Alarm, alerts, live activities | `peekaboo://` links, `prun` |
| Focus timer, keep awake | `SetThreadExecutionState`; progress ring in the tray |
| Shelf, drag in and out | OLE drag and drop |
| Drop | Windows' own Nearby sharing through the share sheet, plus download links with a QR code |
| Undo closed apps, moved, renamed and deleted files | Process waits, `ReadDirectoryChangesExW`, Recycle Bin records |
| Clipboard history window | Clipboard listener |
| Floating note | Rich Edit, saved as files on this PC |
| Bluetooth devices and battery | Windows device properties |
| Automatic privacy | Registry events for screen capture and camera, display duplication |
| Living light | Light strip along the top edge and a glow round the island |

## Not possible or not useful on Windows

- **Lock-screen card:** Windows lets no app draw there. It already shows its own media controls.
- **iPhone Live Activities:** they are only relayed to Macs.
- **Blur behind the glass styles:** Windows has no way to blur behind an odd-shaped window, so glass is tinted instead.

## Source map

See the table in the README.
