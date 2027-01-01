//! prun: runs a command, and Peekaboo's island says when it's done.
//!
//!     prun npm run build
//!     prun --say "Backup" "All files copied"
//!     prun --claude          (for Claude Code hooks; reads the event from standard input)
//!
//! It exists only while the command runs, and passes on its exit code.

use std::io::Read;
use std::path::PathBuf;
use std::process::{exit, Command};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

use windows::core::{w, BOOL};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Console::{GetConsoleWindow, SetConsoleCtrlHandler};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Commands quicker than this aren't worth an alert.
const LONG: Duration = Duration::from_secs(8);

/// The terminal window this runs in.
fn terminal() -> i64 {
    unsafe { GetAncestor(GetConsoleWindow(), GA_ROOTOWNER).0 as i64 }
}

fn send(what: &str, id: &str, title: &str, detail: &str, ok: bool) {
    let json = serde_json::json!({ "what": what, "id": id, "title": title, "detail": detail, "ok": ok, "window": terminal() });
    let text: Vec<u16> = json.to_string().encode_utf16().chain(Some(0)).collect();
    // A test copy goes by its own name, as in `sys::host_title`.
    let title = if std::env::var_os("PEEKABOO_DATA").is_some() { w!("Peekaboo Test") } else { w!("Peekaboo") };
    unsafe {
        let Ok(h) = FindWindowW(w!("PeekabooHost"), title) else { return };
        let data = COPYDATASTRUCT { dwData: 0x5646, cbData: (text.len() * 2) as u32, lpData: text.as_ptr() as *mut _ };
        SendMessageTimeoutW(h, WM_COPYDATA, WPARAM(0), LPARAM(&data as *const _ as isize), SMTO_ABORTIFHUNG, 1000, None);
    }
}

/// Finds a command the way a shell would, including .cmd and .bat files such as npm.
fn find(name: &str) -> PathBuf {
    let p = PathBuf::from(name);
    let exts = std::env::var("PATHEXT").unwrap_or(".COM;.EXE;.BAT;.CMD".into());
    let tries = |base: PathBuf| {
        let mut all: Vec<PathBuf> = exts.split(';').map(|e| PathBuf::from(format!("{}{e}", base.display()))).collect();
        if base.extension().is_some() {
            all.insert(0, base);
        }
        all.into_iter().find(|p| p.is_file())
    };
    if p.components().count() > 1 {
        return tries(p.clone()).unwrap_or(p);
    }
    std::env::var_os("PATH").and_then(|v| std::env::split_paths(&v).find_map(|d| tries(d.join(name)))).unwrap_or(p)
}

fn took(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, s / 60 % 60),
    }
}

/// Ctrl+C goes to the command. This waits to see how it ends.
unsafe extern "system" fn carry_on(_: u32) -> BOOL {
    true.into()
}

/// A Claude Code hook sends its event as JSON.
fn claude() {
    let mut s = String::new();
    let _ = std::io::stdin().take(1 << 20).read_to_string(&mut s);
    let v: serde_json::Value = serde_json::from_str(&s).unwrap_or_default();
    let get = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let cwd = get("cwd");
    let folder = cwd.rsplit(['\\', '/']).next().unwrap_or_default();
    let id = format!("claude-{}", get("session_id"));
    if get("hook_event_name") == "Notification" {
        let m = get("message");
        send("needs", &id, "Claude needs you", if m.is_empty() { folder } else { &m }, true);
    } else {
        send("end", &id, "Claude has finished", folder, true);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("--help" | "-h") => {
            println!("prun <command>                 run it, and have Peekaboo say when it's done");
            println!("prun --say \"title\" \"detail\"    show an alert");
            println!("prun --claude                  for Claude Code hooks");
            return;
        }
        Some("--claude") => return claude(),
        Some("--say") => {
            let get = |i: usize| args.get(i).map(String::as_str).unwrap_or_default();
            return send("say", "", get(1), get(2), true);
        }
        _ => {}
    }
    let line = args.join(" ");
    let title: String = line.chars().take(60).collect();
    let id = format!("prun-{}", std::process::id());
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(carry_on), true);
    }
    let mut child = match Command::new(find(&args[0])).args(&args[1..]).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("prun: couldn't start {}: {e}", args[0]);
            exit(127);
        }
    };
    let began = Instant::now();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    let end = match rx.recv_timeout(LONG) {
        Err(RecvTimeoutError::Timeout) => {
            send("start", &id, &title, "", true);
            rx.recv().ok()
        }
        r => r.ok(),
    };
    let code = end.and_then(|r| r.ok()).and_then(|s| s.code()).unwrap_or(1);
    if began.elapsed() >= LONG {
        let t = took(began.elapsed());
        let detail = if code == 0 { format!("Finished in {t}") } else { format!("Stopped with error {code} after {t}") };
        send("end", &id, &title, &detail, code == 0);
    }
    exit(code);
}
