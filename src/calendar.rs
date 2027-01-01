//! The next meeting, read from a calendar link (ICS).
//!
//! Windows gives ordinary apps no calendar to read, so the person pastes the private link that
//! Google, Outlook or iCloud offers, or picks an .ics file. A short-lived thread reads it every
//! quarter of an hour. In between, one timer waits for the next moment something visible changes.
//!
//! Everything in the file is somebody else's text: sizes are capped, odd lines are skipped and
//! only links to known meeting services get a Join button. The calendar link itself is a secret,
//! so it never appears in an error.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{s, w, Error, Result as WinResult, PCWSTR, PWSTR};
use windows::Win32::Foundation::{FreeLibrary, SYSTEMTIME};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Time::*;

use crate::app::{post, App, Ev, Kind, T};
use crate::sys;

/// The largest calendar we read.
const MOST_BYTES: usize = 8 << 20;
/// The most meetings we keep, and the most events we look at.
const MOST_MEETINGS: usize = 500;
const MOST_EVENTS: usize = 20_000;
const DAY: i64 = 86_400;
const WEEK: f64 = 7.0 * 86_400.0;

const BAD_LINK: &str = "That link didn't work. Copy the secret iCal address again.";
const NOT_A_LINK: &str = "That isn't a calendar link. It should start with https:// or webcal://, or be an .ics file.";
const NOT_A_CALENDAR: &str = "That link isn't a calendar. Copy the secret iCal address, or the ICS link from Outlook.";
const NO_FILE: &str = "Couldn't open that calendar file.";
const TOO_BIG: &str = "That calendar is too big to read here.";
const CUT_SHORT: &str = "The calendar didn't arrive in full. Trying again soon.";
const OFFLINE: &str = "No internet connection.";
const UNREACHABLE: &str = "Couldn't reach your calendar. Trying again soon.";
const SLOW: &str = "Your calendar took too long to answer. Trying again soon.";
const UNTRUSTED: &str = "The connection to your calendar wasn't secure, so nothing was read.";

/// Times are seconds since 1970.
#[derive(Clone, Debug, PartialEq)]
pub struct Meeting {
    pub id: String,
    pub title: String,
    pub start: f64,
    pub end: f64,
    pub location: String,
    pub join: Option<String>,
    pub all_day: bool,
}

#[derive(Default)]
pub struct Calendar {
    pub next: Option<Meeting>,
    pub upcoming: Vec<Meeting>,
    pub loading: bool,
    pub error: Option<String>,
    /// A worker is reading the calendar.
    busy: bool,
    /// The link changed while that worker was away, so what it brings is no longer wanted.
    stale: bool,
    fails: i32,
    /// Meetings already announced: id and start.
    told: Vec<(String, i64)>,
}

impl Calendar {
    /// Minutes until the next meeting, once it's within half an hour. 0 means it's starting.
    pub fn minutes_away(&self) -> Option<i64> {
        minutes_away(self.next.as_ref()?.start, sys::now())
    }

    /// Brings `next` up to date. Gives the notices to show, and how long until something visible changes.
    fn tick(&mut self, now: f64) -> (Vec<(String, String)>, Option<f64>) {
        self.upcoming.retain(|m| m.end > now);
        self.next = self.upcoming.iter().find(|m| !m.all_day).cloned();
        self.told.retain(|t| t.1 as f64 > now);

        let mut news = Vec::new();
        let mut wake = f64::INFINITY;
        let mut wait_for = |at: f64| {
            if at > now {
                wake = wake.min(at);
            }
        };
        // Every meeting is announced, also one that starts while another is still on.
        for m in self.upcoming.iter().filter(|m| !m.all_day) {
            let left = m.start - now;
            if left > 300.0 {
                wait_for(m.start - 300.0);
            } else if left > 0.0 && !self.told.iter().any(|t| t.0 == m.id && t.1 == m.start as i64) {
                self.told.push((m.id.clone(), m.start as i64));
                news.push((m.title.clone(), format!("Starts in {} min", (left / 60.0).ceil())));
            }
        }
        if let Some(m) = &self.next {
            let left = m.start - now;
            wait_for(m.end);
            wait_for(match left {
                l if l > 1800.0 => m.start - 1800.0,
                l if l > 0.0 => m.start - 60.0 * ((l / 60.0).ceil() - 1.0),
                _ => m.start + 120.0,
            });
        }
        // A hair late, so that the minute has really changed when the timer fires.
        (news, wake.is_finite().then_some(wake - now + 0.05))
    }
}

fn minutes_away(start: f64, now: f64) -> Option<i64> {
    let left = start - now;
    (left > -120.0 && left <= 1800.0).then(|| (left / 60.0).ceil().max(0.0) as i64)
}

impl App {
    /// Remembers a calendar link or file and starts reading it.
    pub fn calendar_connect(&mut self, link: String) -> Result<(), String> {
        self.set.calendar = tidy(&link)?;
        self.save_soon();
        self.calendar_forget();
        self.calendar_fetch();
        Ok(())
    }

    pub fn calendar_disconnect(&mut self) {
        self.set.calendar.clear();
        self.save_soon();
        self.calendar_forget();
    }

    fn calendar_forget(&mut self) {
        let busy = self.cal.busy;
        self.cal = Calendar { busy, stale: busy, ..Default::default() };
        self.cancel(T::Calendar);
        self.cancel(T::Meeting);
        self.redraw(Kind::Island);
        self.redraw(Kind::Settings);
    }

    pub fn calendar_fetch(&mut self) {
        if self.set.calendar.is_empty() {
            return;
        }
        self.cal.loading = true;
        if self.cal.upcoming.is_empty() {
            self.redraw(Kind::Island);
            self.redraw(Kind::Settings);
        }
        if self.cal.busy {
            return;
        }
        self.cal.busy = true;
        let source = self.set.calendar.clone();
        let started = std::thread::Builder::new().name("calendar".into()).spawn(move || post(Ev::Meetings(fetch(&source))));
        if started.is_err() {
            post(Ev::Meetings(Err(UNREACHABLE.into())));
        }
    }

    pub fn calendar_news(&mut self, r: Result<Vec<Meeting>, String>) {
        self.cal.busy = false;
        self.cal.loading = false;
        if std::mem::take(&mut self.cal.stale) {
            return self.calendar_fetch();
        }
        match r {
            Ok(mut list) => {
                let now = sys::now();
                list.retain(|m| m.end > now && m.start < now + WEEK);
                self.cal.upcoming = list;
                self.cal.error = None;
                self.cal.fails = 0;
                self.after(T::Calendar, 900.0);
            }
            Err(e) => {
                // What we already know stays on show. Two minutes, then four, up to an hour.
                self.cal.error = Some(e);
                self.after(T::Calendar, (120.0 * 2f32.powi(self.cal.fails.min(8))).min(3600.0));
                self.cal.fails += 1;
            }
        }
        self.redraw(Kind::Settings);
        self.meeting_tick();
    }

    pub fn meeting_tick(&mut self) {
        let (news, wait) = self.cal.tick(sys::now());
        for (title, detail) in news {
            self.notice(&title, &detail, "calendar");
        }
        match wait {
            Some(s) => self.after(T::Meeting, s as f32),
            None => self.cancel(T::Meeting),
        }
        self.redraw(Kind::Island);
    }
}

// ---- getting the calendar ---------------------------------------------------------

/// Checks the shape of what was pasted and tidies it: a web link, or the path of an .ics file.
fn tidy(link: &str) -> Result<String, String> {
    // "Copy as path" in File Explorer puts quotes round it.
    let link = link.trim().trim_matches(['"', '\'', '<', '>']).trim();
    if link.is_empty() {
        return Err("Paste your calendar link first.".into());
    }
    if link.len() > 4096 || link.chars().any(char::is_control) {
        return Err(NOT_A_LINK.into());
    }
    let lower = link.to_ascii_lowercase();
    for scheme in ["https://", "http://", "webcals://", "webcal://"] {
        if lower.starts_with(scheme) {
            let rest = &link[scheme.len()..];
            if rest.is_empty() || rest.starts_with(['/', '?', '#', ':']) || rest.contains(char::is_whitespace) {
                return Err(NOT_A_LINK.into());
            }
            return Ok(format!("{}{rest}", if scheme == "http://" { scheme } else { "https://" }));
        }
    }
    let path = Path::new(link);
    if !lower.ends_with(".ics") || !path.is_absolute() {
        return Err(NOT_A_LINK.into());
    }
    // Asking about a file on another PC can take a while, so the worker finds out about those.
    if link.starts_with("\\\\") || path.is_file() {
        Ok(link.to_string())
    } else {
        Err("That calendar file isn't there.".into())
    }
}

/// Reads the calendar and gives the next seven days. Blocks: only for a worker thread.
pub fn fetch(source: &str) -> Result<Vec<Meeting>, String> {
    let source = tidy(source)?;
    let raw = if source.starts_with("http") { download(&source, Duration::from_secs(15))? } else { read_file(&source)? };
    let text = decode(raw);
    if !holds(text.as_bytes().iter(), "BEGIN:VCALENDAR") {
        return Err(NOT_A_CALENDAR.into());
    }
    if !holds(text.as_bytes().iter().rev(), "RADNELACV:DNE") {
        return Err(CUT_SHORT.into());
    }
    let now = sys::now();
    Ok(expand(&text, now, now + WEEK))
}

/// Looks for a word near where `bytes` begins, in any case.
fn holds<'a>(bytes: impl Iterator<Item = &'a u8>, word: &str) -> bool {
    let near: Vec<u8> = bytes.take(2048).copied().collect();
    near.windows(word.len()).any(|w| w.eq_ignore_ascii_case(word.as_bytes()))
}

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MOST_BYTES as u64 + 1).read_to_end(&mut raw))
        .map_err(|_| NO_FILE.to_string())?;
    if raw.len() > MOST_BYTES {
        return Err(TOO_BIG.into());
    }
    Ok(raw)
}

/// Some calendars fold their lines in the middle of a letter. Those are joined before the
/// letters are read, or the letter would be lost.
fn decode(raw: Vec<u8>) -> String {
    String::from_utf8(raw).unwrap_or_else(|e| {
        let raw = e.into_bytes();
        let mut out = Vec::with_capacity(raw.len());
        for (i, line) in raw.split(|&b| b == b'\n').enumerate() {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            match line.first() {
                Some(b' ' | b'\t') => out.extend_from_slice(&line[1..]),
                _ => {
                    if i > 0 {
                        out.push(b'\n');
                    }
                    out.extend_from_slice(line);
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    })
}

/// A WinHTTP handle, closed when dropped.
struct Handle(*mut c_void);
impl Handle {
    fn new(h: *mut c_void) -> WinResult<Handle> {
        if h.is_null() {
            Err(Error::from_win32())
        } else {
            Ok(Handle(h))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn download(url: &str, patience: Duration) -> Result<Vec<u8>, String> {
    let started = Instant::now();
    let sent = request(url, patience).map_err(|e| trouble(&e))?;
    match sent.status {
        200 => {}
        429 | 500..=599 => return Err(UNREACHABLE.into()),
        _ => return Err(BAD_LINK.into()),
    }
    let mut out = Vec::new();
    loop {
        // Reading waits until the whole buffer is full, so only ask for what has arrived.
        let (at, mut ready, mut n) = (out.len(), 0, 0);
        unsafe { WinHttpQueryDataAvailable(sent.request.0, &mut ready) }.map_err(|e| trouble(&e))?;
        let ready = ready.min(1 << 20);
        out.resize(at + ready as usize, 0);
        if ready > 0 {
            unsafe { WinHttpReadData(sent.request.0, out[at..].as_mut_ptr().cast(), ready, &mut n) }.map_err(|e| trouble(&e))?;
        }
        out.truncate(at + n as usize);
        if n == 0 {
            return Ok(out);
        }
        // Counted after unzipping, so a small file can't grow without end.
        if out.len() > MOST_BYTES {
            return Err(TOO_BIG.into());
        }
        // The timeouts below are for each step. This one is for a server that drips.
        if started.elapsed() > patience * 4 {
            return Err(SLOW.into());
        }
    }
}

/// Fields are dropped in this order, which is the order WinHTTP wants.
struct Sent {
    request: Handle,
    _server: Handle,
    _session: Handle,
    status: u32,
}

fn request(url: &str, patience: Duration) -> WinResult<Sent> {
    let url: Vec<u16> = url.split('#').next().unwrap_or_default().encode_utf16().collect();
    // A length without a pointer asks for a pointer into our own text.
    let mut part = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        dwHostNameLength: u32::MAX,
        dwUrlPathLength: u32::MAX,
        dwExtraInfoLength: u32::MAX,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&url, 0, &mut part)?;
        let copy = |p: PWSTR, n: u32| -> Vec<u16> {
            let text = if p.is_null() { &[][..] } else { std::slice::from_raw_parts(p.0, n as usize) };
            text.iter().copied().chain(Some(0)).collect()
        };
        let host = copy(part.lpszHostName, part.dwHostNameLength);
        // The part after the question mark follows the path directly.
        let path = copy(part.lpszUrlPath, part.dwUrlPathLength + part.dwExtraInfoLength);

        let session = Handle::new(WinHttpOpen(w!("Peekaboo"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0))?;
        let ms = patience.as_millis() as i32;
        WinHttpSetTimeouts(session.0, ms, ms, ms, ms)?;
        let server = Handle::new(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), part.nPort, 0))?;
        let secure = if part.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS { WINHTTP_FLAG_SECURE } else { Default::default() };
        let request = Handle::new(WinHttpOpenRequest(server.0, w!("GET"), PCWSTR(path.as_ptr()), None, None, std::ptr::null(), secure))?;
        let option = |o: u32, v: u32| WinHttpSetOption(Some(request.0), o, Some(&v.to_ne_bytes()));
        option(WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES)?;
        option(WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, ms as u32)?;
        // Fine without: the answer is just larger. Redirects are followed already, though never
        // from https to http.
        let _ = option(WINHTTP_OPTION_DECOMPRESSION, WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE);
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
        let (mut status, mut n, mut index) = (0u32, 4u32, 0u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some((&mut status as *mut u32).cast()),
            &mut n,
            &mut index,
        )?;
        Ok(Sent { request, _server: server, _session: session, status })
    }
}

fn trouble(e: &Error) -> String {
    match e.code().0 as u32 & 0xffff {
        ERROR_WINHTTP_TIMEOUT => SLOW,
        ERROR_WINHTTP_SECURE_FAILURE => UNTRUSTED,
        ERROR_WINHTTP_INVALID_URL | ERROR_WINHTTP_UNRECOGNIZED_SCHEME | ERROR_WINHTTP_REDIRECT_FAILED => BAD_LINK,
        _ if !online() => OFFLINE,
        ERROR_WINHTTP_NAME_NOT_RESOLVED => BAD_LINK,
        _ => UNREACHABLE,
    }
    .into()
}

/// Whether Windows knows a way out to the internet. Nothing is sent: "connecting" a UDP socket
/// only looks up the route.
fn online() -> bool {
    [("0.0.0.0:0", "1.1.1.1:53"), ("[::]:0", "[2606:4700:4700::1111]:53")]
        .iter()
        .any(|(from, to)| std::net::UdpSocket::bind(from).and_then(|s| s.connect(to)).is_ok())
}

// ---- dates ------------------------------------------------------------------------

/// Days since 1970 of a date (Howard Hinnant's method).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Year, month and day.
fn date(day: i64) -> (i64, i64, i64) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, doy - (153 * mp + 2) / 5 + 1)
}

/// Monday is 0.
fn weekday(day: i64) -> i64 {
    (day + 3).rem_euclid(7)
}

fn month_len(y: i64, m: i64) -> i64 {
    match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// What a clock on the wall shows, as if it were UTC, and which clock that is. Repeating
/// meetings are worked out like this, so they stay at nine o'clock when summer time starts.
#[derive(Clone, Copy, Debug, PartialEq)]
struct When {
    wall: i64,
    /// A whole day.
    date: bool,
    /// Which of the calendar's clocks: UTC, the one on this PC, then the zones it names.
    zone: usize,
}

const UTC: usize = 0;
const HERE: usize = 1;

enum Clock {
    Utc,
    Here,
    /// A zone Windows knows, with its rules for every year.
    Known(Box<DYNAMIC_TIME_ZONE_INFORMATION>),
    /// A zone only this calendar knows.
    Made(Box<TIME_ZONE_INFORMATION>),
}

impl Clock {
    /// The moment this clock shows `wall`. A time skipped in spring counts on from before the
    /// change, and of a time that comes twice in autumn it's the first.
    fn moment(&self, wall: i64) -> f64 {
        let (y, m, d) = date(wall.div_euclid(DAY));
        let s = wall.rem_euclid(DAY);
        let t = SYSTEMTIME {
            wYear: y.clamp(1601, 30_000) as u16,
            wMonth: m as u16,
            wDay: d as u16,
            wHour: (s / 3600) as u16,
            wMinute: (s / 60 % 60) as u16,
            wSecond: (s % 60) as u16,
            ..Default::default()
        };
        match self {
            Clock::Utc => wall as f64,
            Clock::Here => sys::moment(&t, None),
            Clock::Known(z) => sys::moment(&t, Some(z)),
            Clock::Made(z) => {
                let mut utc = SYSTEMTIME::default();
                match unsafe { TzSpecificLocalTimeToSystemTime(Some(&**z), &t, &mut utc) } {
                    Ok(()) => sys::utc_moment(&utc),
                    Err(_) => sys::moment(&t, None),
                }
            }
        }
    }

    /// What this clock shows at a moment.
    fn wall(&self, unix: f64) -> i64 {
        let t = match self {
            Clock::Utc => return unix as i64,
            Clock::Here => sys::local(unix, None),
            Clock::Known(z) => sys::local(unix, Some(z)),
            Clock::Made(z) => {
                let (y, m, d) = date((unix as i64).div_euclid(DAY));
                let s = (unix as i64).rem_euclid(DAY);
                let utc = SYSTEMTIME {
                    wYear: y.clamp(1601, 30_000) as u16,
                    wMonth: m as u16,
                    wDay: d as u16,
                    wHour: (s / 3600) as u16,
                    wMinute: (s / 60 % 60) as u16,
                    wSecond: (s % 60) as u16,
                    ..Default::default()
                };
                let mut out = SYSTEMTIME::default();
                match unsafe { SystemTimeToTzSpecificLocalTime(Some(&**z), &utc, &mut out) } {
                    Ok(()) => out,
                    Err(_) => return unix as i64,
                }
            }
        };
        days(t.wYear as i64, t.wMonth as i64, t.wDay as i64) * DAY + t.wHour as i64 * 3600 + t.wMinute as i64 * 60 + t.wSecond as i64
    }
}

/// Zones already looked up, because asking Windows for its whole list takes a while.
static ZONES: Mutex<Vec<(String, Option<DYNAMIC_TIME_ZONE_INFORMATION>)>> = Mutex::new(Vec::new());

/// Windows' rules for a zone, by its Windows name ("Romance Standard Time", from Outlook) or the
/// usual one ("Europe/Paris", from nearly everyone else).
fn windows_zone(name: &str, all: &mut Vec<DYNAMIC_TIME_ZONE_INFORMATION>) -> Option<DYNAMIC_TIME_ZONE_INFORMATION> {
    let mut seen = ZONES.lock().ok()?;
    if let Some(z) = seen.iter().find(|z| z.0 == name) {
        return z.1;
    }
    if all.is_empty() {
        let mut z = DYNAMIC_TIME_ZONE_INFORMATION::default();
        while all.len() < 1000 && unsafe { EnumDynamicTimeZoneInformation(all.len() as u32, &mut z) } == 0 {
            all.push(z);
        }
    }
    // Some calendars put more in front, like "/mozilla.org/20050126_1/Europe/Berlin".
    let (mut found, mut rest) = (None, name);
    for _ in 0..6 {
        let key = windows_name(rest).unwrap_or_else(|| rest.to_string());
        found = all.iter().find(|z| sys::from_wide(&z.TimeZoneKeyName).eq_ignore_ascii_case(&key)).copied();
        match rest.split_once('/') {
            Some((_, r)) if found.is_none() => rest = r,
            _ => break,
        }
    }
    if seen.len() >= 64 {
        seen.clear();
    }
    seen.push((name.to_string(), found));
    found
}

/// "Europe/Paris" to "Romance Standard Time". Windows' ICU library knows this. It is large and
/// needed once for each new zone, so it is loaded just for the question.
fn windows_name(iana: &str) -> Option<String> {
    type Ask = unsafe extern "C" fn(id: *const u16, len: i32, out: *mut u16, room: i32, status: *mut i32) -> i32;
    let id: Vec<u16> = iana.encode_utf16().collect();
    let mut out = [0u16; 128];
    unsafe {
        let icu = LoadLibraryExW(w!("icu.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let mut n = 0;
        if let Some(ask) = GetProcAddress(icu, s!("ucal_getWindowsTimeZoneID")) {
            let (ask, mut status): (Ask, i32) = (std::mem::transmute(ask), 0);
            n = ask(id.as_ptr(), id.len() as i32, out.as_mut_ptr(), out.len() as i32 - 1, &mut status);
            if status > 0 {
                n = 0;
            }
        }
        let _ = FreeLibrary(icu);
        (n > 0).then(|| sys::from_wide(&out))
    }
}

// ---- reading ICS --------------------------------------------------------------------

/// The lines of a calendar, with folded ones joined again.
struct Lines<'a>(&'a str);

impl<'a> Lines<'a> {
    fn cut(&mut self) -> &'a str {
        let (line, rest) = self.0.split_once('\n').unwrap_or((self.0, ""));
        self.0 = rest;
        line.strip_suffix('\r').unwrap_or(line)
    }
}

impl<'a> Iterator for Lines<'a> {
    type Item = Cow<'a, str>;
    fn next(&mut self) -> Option<Cow<'a, str>> {
        if self.0.is_empty() {
            return None;
        }
        let mut line = Cow::Borrowed(self.cut());
        while self.0.starts_with([' ', '\t']) {
            let more = &self.cut()[1..];
            // Pictures and the like can be huge, and nothing we want is.
            if line.len() < 65_536 {
                line.to_mut().push_str(more);
            }
        }
        Some(line)
    }
}

/// `NAME;PARAMETER=VALUE:VALUE`
struct Prop<'a> {
    name: String,
    params: &'a str,
    value: &'a str,
}

impl<'a> Prop<'a> {
    fn parse(line: &'a str) -> Option<Prop<'a>> {
        let end = line.find([';', ':'])?;
        let name = line[..end].trim().to_ascii_uppercase();
        let colon = match name.as_str() {
            // A date holds no colon, but some calendars name zones like "(UTC+01:00) Berlin" without quotes.
            "DTSTART" | "DTEND" | "RECURRENCE-ID" | "EXDATE" => line.rfind(':')?,
            _ => {
                let mut quoted = false;
                line.bytes()
                    .position(|b| {
                        quoted ^= b == b'"';
                        b == b':' && !quoted
                    })
                    .or_else(|| line.find(':'))?
            }
        };
        Some(Prop { name, params: line.get(end..colon)?, value: &line[colon + 1..] })
    }

    fn param(&self, name: &str) -> Option<&'a str> {
        let mut quoted = false;
        self.params
            .split(move |c| {
                quoted ^= c == '"';
                c == ';' && !quoted
            })
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().trim_matches('"'))
    }
}

/// At most `n` bytes, without cutting a letter in half.
fn clip(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut n = n;
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// Undoes the escapes of ICS text.
fn unescape(s: &str) -> String {
    let s = clip(s, 65_536);
    let mut out = String::with_capacity(s.len());
    let mut letters = s.chars();
    while let Some(c) = letters.next() {
        match c {
            '\\' => match letters.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(c) => out.push(c),
                None => {}
            },
            c => out.push(c),
        }
    }
    out
}

/// One tidy line, for a title or a place.
fn one_line(s: &str) -> String {
    let s = unescape(clip(s, 2000));
    let words: Vec<&str> = s.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect();
    clip(&words.join(" "), 300).to_string()
}

/// `20240131`, `20240131T090000` or `20240131T090000Z`: the time, whether it's a whole day, and whether it's UTC.
fn stamp(s: &str) -> Option<(i64, bool, bool)> {
    let b = s.trim().as_bytes();
    let number = |from: usize, to: usize| -> Option<i64> {
        b.get(from..to)?.iter().try_fold(0, |n, c| c.is_ascii_digit().then(|| n * 10 + (c - b'0') as i64))
    };
    let (y, m, d) = (number(0, 4)?, number(4, 6)?, number(6, 8)?);
    if !(1601..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=month_len(y, m)).contains(&d) {
        return None;
    }
    let day = days(y, m, d) * DAY;
    match b.get(8) {
        None => return Some((day, true, false)),
        Some(b'T' | b't') => {}
        Some(_) => return None,
    }
    let (h, min) = (number(9, 11)?, number(11, 13)?);
    let (sec, end) = number(13, 15).map_or((0, 13), |s| (s, 15));
    if h > 23 || min > 59 {
        return None;
    }
    Some((day + h * 3600 + min * 60 + sec.min(59), false, matches!(b.get(end), Some(b'Z' | b'z'))))
}

/// `PT1H30M`, `P1D`, `P2W`, in seconds.
fn duration(s: &str) -> Option<i64> {
    let s = s.trim();
    let rest = s.trim_start_matches(['+', '-']).strip_prefix(['P', 'p'])?;
    let (mut total, mut n) = (0i64, 0i64);
    for c in rest.chars() {
        n = match c.to_ascii_uppercase() {
            c @ '0'..='9' => {
                n = (n * 10 + (c as i64 - '0' as i64)).min(1_000_000_000);
                continue;
            }
            'W' => n * 7 * DAY,
            'D' => n * DAY,
            'T' => 0,
            'H' => n * 3600,
            'M' => n * 60,
            'S' => n,
            _ => return None,
        };
        total += std::mem::take(&mut n);
    }
    Some(if s.starts_with('-') { -total } else { total })
}

/// How long an event lasts. By the wall clock, so that a shift from eleven to seven still ends
/// at seven when the clocks change in the night, unless it was given in hours.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Length {
    Wall(i64),
    Exact(i64),
}

/// Nothing lasts longer than this, so that odd dates can't run away.
const LONGEST: i64 = 10_000 * DAY;

#[derive(Default)]
struct Event {
    uid: String,
    title: String,
    place: String,
    /// Where the link was found, best first, and the link.
    join: Option<(usize, String)>,
    start: Option<When>,
    end: Option<When>,
    lasts: Option<i64>,
    rule: Option<Rule>,
    extra: Vec<(When, Option<Length>)>,
    except: Vec<When>,
    replaces: Option<When>,
    all_day: bool,
    cancelled: bool,
}

/// Fields that may hold the link, best first.
const LINK_FIELDS: [&str; 9] = [
    "X-GOOGLE-CONFERENCE",
    "X-MICROSOFT-SKYPETEAMSMEETINGURL",
    "X-MICROSOFT-ONLINEMEETINGEXTERNALLINK",
    "CONFERENCE",
    "URL",
    "LOCATION",
    "DESCRIPTION",
    "X-ALT-DESC",
    "SUMMARY",
];

impl Event {
    fn read(&mut self, p: &Prop, zones: &mut Vec<String>) {
        if let Some(rank) = LINK_FIELDS.iter().position(|f| *f == p.name) {
            let better = self.join.as_ref().is_some_and(|j| j.0 <= rank);
            if !better && p.value.contains("://") {
                self.join = join_link(&unescape(p.value)).map(|l| (rank, l)).or(self.join.take());
            }
        }
        let mut when = |v: &str| p.when(v, zones);
        match p.name.as_str() {
            "UID" => self.uid = clip(p.value.trim(), 512).to_string(),
            "SUMMARY" => self.title = one_line(p.value),
            "LOCATION" => self.place = one_line(p.value),
            "DTSTART" => self.start = when(p.value),
            "DTEND" => self.end = when(p.value),
            "DURATION" => self.lasts = duration(p.value),
            "RRULE" => self.rule = Rule::parse(p.value),
            "EXDATE" => self.except.extend(p.value.split(',').filter_map(when)),
            "RDATE" => {
                for v in p.value.split(',') {
                    // Either a start, or a start and an end or length.
                    let (from, to) = v.split_once('/').map_or((v, None), |(a, b)| (a, Some(b)));
                    if let Some(start) = when(from) {
                        let length = to.and_then(|to| {
                            duration(to).map(Length::Exact).or_else(|| Some(Length::Wall(when(to)?.wall - start.wall)))
                        });
                        self.extra.push((start, length));
                    }
                }
            }
            "RECURRENCE-ID" => self.replaces = when(p.value),
            "STATUS" => self.cancelled |= p.value.trim().eq_ignore_ascii_case("CANCELLED"),
            "X-MICROSOFT-CDO-ALLDAYEVENT" => self.all_day = p.value.trim().eq_ignore_ascii_case("TRUE"),
            _ => {}
        }
    }

    /// Longest it can last, roughly, before the zones are known.
    fn reach(&self) -> i64 {
        let end = self.end.zip(self.start).map(|(e, s)| e.wall - s.wall);
        end.or(self.lasts).unwrap_or(DAY).clamp(DAY, LONGEST)
    }

    fn length(&self, start: When, clocks: &[Clock]) -> Length {
        let n = match (self.end, self.lasts) {
            (Some(e), _) if e.zone == start.zone => Length::Wall(e.wall - start.wall),
            (Some(e), _) => Length::Exact((clocks[e.zone].moment(e.wall) - clocks[start.zone].moment(start.wall)) as i64),
            (None, Some(n)) if start.date => Length::Wall(n),
            (None, Some(n)) => Length::Exact(n),
            (None, None) => Length::Wall(0),
        };
        n.limit(if start.date { DAY } else { 0 })
    }
}

impl Length {
    fn limit(self, least: i64) -> Length {
        match self {
            Length::Wall(n) => Length::Wall(n.clamp(least, LONGEST)),
            Length::Exact(n) => Length::Exact(n.clamp(least, LONGEST)),
        }
    }
}

impl Prop<'_> {
    fn when(&self, v: &str, zones: &mut Vec<String>) -> Option<When> {
        let (wall, date, utc) = stamp(v)?;
        if date || self.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE")) {
            return Some(When { wall: wall - wall.rem_euclid(DAY), date: true, zone: HERE });
        }
        let zone = match self.param("TZID") {
            _ if utc => UTC,
            None | Some("") => HERE,
            Some(name) => {
                let name = clip(name, 200);
                match zones.iter().position(|z| z == name) {
                    Some(i) => i + 2,
                    None if zones.len() < 64 => {
                        zones.push(name.to_string());
                        zones.len() + 1
                    }
                    None => HERE,
                }
            }
        };
        Some(When { wall, date: false, zone })
    }
}

/// One change of the clocks in a zone the calendar describes itself.
#[derive(Default)]
struct Shift {
    summer: bool,
    from: i64,
    /// Seconds ahead of UTC once it has happened.
    offset: i64,
    rule: Option<Rule>,
}

#[derive(Default)]
struct OwnZone {
    name: String,
    /// The usual name for it, if the calendar says.
    usual: String,
    shifts: Vec<Shift>,
}

impl OwnZone {
    /// The same as Windows writes it: two changes a year, each like "the last Sunday of March".
    fn rules(&self) -> Option<TIME_ZONE_INFORMATION> {
        let latest = |summer: bool| self.shifts.iter().filter(|s| s.summer == summer).max_by_key(|s| s.from);
        let (winter, summer) = (latest(false), latest(true));
        let goes_on = |s: &&Shift| s.rule.as_ref().is_some_and(|r| r.until.is_none() && r.count.is_none());
        if let (Some(w), Some(s)) = (winter.filter(goes_on), summer.filter(goes_on)) {
            return Some(TIME_ZONE_INFORMATION {
                Bias: -(w.offset / 60) as i32,
                DaylightBias: -((s.offset - w.offset) / 60) as i32,
                StandardDate: w.each_year(),
                DaylightDate: s.each_year(),
                ..Default::default()
            });
        }
        let last = self.shifts.iter().max_by_key(|s| s.from)?;
        Some(TIME_ZONE_INFORMATION { Bias: -(last.offset / 60) as i32, ..Default::default() })
    }
}

impl Shift {
    fn read(&mut self, p: &Prop) {
        match p.name.as_str() {
            "DTSTART" => self.from = stamp(p.value).map_or(0, |s| s.0),
            "TZOFFSETTO" => {
                let v = p.value.trim();
                let n: i64 = v.trim_start_matches(['+', '-']).get(..4).and_then(|n| n.parse().ok()).unwrap_or(0);
                let secs = (n / 100 * 60 + n % 100).min(18 * 60) * 60;
                self.offset = if v.starts_with('-') { -secs } else { secs };
            }
            "RRULE" => self.rule = Rule::parse(p.value),
            _ => {}
        }
    }

    fn each_year(&self) -> SYSTEMTIME {
        let (_, month, day) = date(self.from.div_euclid(DAY));
        let time = self.from.rem_euclid(DAY);
        let rule = self.rule.as_ref();
        let nth = |day: i64| (day - 1) / 7 + 1;
        let (week, wday) = match rule.and_then(|r| r.weekdays.first().map(|d| (d.0, d.1, r.month_days.iter().min()))) {
            Some((n, d, _)) if n < 0 => (5, d),
            Some((0, d, Some(&first))) if first > 0 => (nth(first), d),
            Some((0, d, _)) => (nth(day), d),
            Some((n, d, _)) => (n, d),
            None => (nth(day), weekday(self.from.div_euclid(DAY))),
        };
        SYSTEMTIME {
            wMonth: rule.and_then(|r| r.months.first().copied()).unwrap_or(month) as u16,
            wDayOfWeek: ((wday + 1) % 7) as u16,
            wDay: week.clamp(1, 5) as u16,
            wHour: (time / 3600) as u16,
            wMinute: (time / 60 % 60) as u16,
            ..Default::default()
        }
    }
}

#[derive(Default)]
struct Feed {
    events: Vec<Event>,
    zones: Vec<String>,
    own: Vec<OwnZone>,
}

impl Feed {
    /// Reads what matters between two wall-clock times. A calendar can hold many years, so
    /// events outside are dropped at once.
    fn read(ics: &str, lo: i64, hi: i64) -> Feed {
        let mut feed = Feed::default();
        let mut event: Option<Event> = None;
        let mut own: Option<OwnZone> = None;
        // Alarms sit inside events and have titles and notes of their own.
        let mut inside = 0;
        for line in Lines(ics) {
            let Some(p) = Prop::parse(&line) else { continue };
            let (begin, end, what) = (p.name == "BEGIN", p.name == "END", p.value.trim());
            if begin && what.eq_ignore_ascii_case("VEVENT") {
                (event, own, inside) = (Some(Event::default()), None, 0);
            } else if begin && what.eq_ignore_ascii_case("VTIMEZONE") {
                (event, own) = (None, Some(OwnZone::default()));
            } else if let Some(e) = &mut event {
                if end && what.eq_ignore_ascii_case("VEVENT") {
                    feed.keep(event.take(), lo, hi);
                } else if begin {
                    inside += 1;
                } else if end {
                    inside -= 1;
                } else if inside <= 0 {
                    e.read(&p, &mut feed.zones);
                }
            } else if let Some(z) = &mut own {
                if end && what.eq_ignore_ascii_case("VTIMEZONE") {
                    if feed.own.len() < 200 {
                        feed.own.extend(own.take());
                    }
                    own = None;
                } else if begin {
                    if z.shifts.len() < 1000 {
                        z.shifts.push(Shift { summer: what.eq_ignore_ascii_case("DAYLIGHT"), ..Default::default() });
                    }
                } else if let Some(s) = z.shifts.last_mut() {
                    s.read(&p);
                } else if p.name == "TZID" {
                    z.name = clip(what.trim_matches('"'), 200).to_string();
                } else if p.name == "X-LIC-LOCATION" {
                    z.usual = clip(what, 200).to_string();
                }
            }
        }
        feed
    }

    fn keep(&mut self, event: Option<Event>, lo: i64, hi: i64) {
        let Some(mut e) = event else { return };
        let Some(start) = e.start else { return };
        let reach = e.reach();
        let near = |w: &When| w.wall < hi && w.wall + reach >= lo;
        e.extra.retain(|x| near(&x.0));
        e.except.retain(near);
        let wanted = e.rule.is_some() || !e.extra.is_empty() || near(&start) || e.replaces.is_some_and(|r| near(&r));
        if !wanted || self.events.len() >= MOST_EVENTS {
            return;
        }
        // How Outlook marks them.
        e.cancelled |= ["Canceled:", "Cancelled:"]
            .iter()
            .any(|w| e.title.as_bytes().get(..w.len()).is_some_and(|t| t.eq_ignore_ascii_case(w.as_bytes())));
        if e.title.is_empty() {
            e.title = "Calendar event".into();
        }
        if e.uid.is_empty() {
            e.uid = format!("{} {}", e.title, start.wall);
        }
        self.events.push(e);
    }

    fn clocks(&self) -> Vec<Clock> {
        let mut all = Vec::new();
        let mut out = vec![Clock::Utc, Clock::Here];
        for name in &self.zones {
            let own = self.own.iter().find(|z| z.name == *name);
            let known = windows_zone(name, &mut all).or_else(|| {
                let usual = &own?.usual;
                if usual.is_empty() { None } else { windows_zone(usual, &mut all) }
            });
            out.push(match (known, own.and_then(OwnZone::rules)) {
                (Some(z), _) => Clock::Known(Box::new(z)),
                (None, Some(z)) => Clock::Made(Box::new(z)),
                _ => Clock::Here,
            });
        }
        out
    }
}

/// Every meeting that touches the time between `from` and `to`, first one first.
pub fn expand(ics: &str, from: f64, to: f64) -> Vec<Meeting> {
    if !(from < to && from > 0.0 && to < 1e11) {
        return Vec::new();
    }
    // Two days to spare, as no clock is further than that from another.
    let (lo, hi) = (from as i64 - 2 * DAY, to as i64 + 2 * DAY);
    let feed = Feed::read(ics, lo, hi);
    let clocks = feed.clocks();

    // A changed or cancelled date of a series is an event of its own that replaces the usual one.
    let mut changed: HashMap<&str, Vec<When>> = HashMap::new();
    for e in &feed.events {
        if let Some(w) = e.replaces {
            changed.entry(&e.uid).or_default().push(w);
        }
    }

    let mut out: Vec<Meeting> = Vec::new();
    let mut effort = 5_000_000;
    for e in &feed.events {
        let Some(first) = e.start else { continue };
        if e.cancelled {
            continue;
        }
        let repeats = e.replaces.is_none() && (e.rule.is_some() || !e.extra.is_empty());
        // Dates to leave out: whole days, and exact moments.
        let (mut no_days, mut no_moments) = (HashSet::new(), HashSet::new());
        if repeats {
            for x in e.except.iter().chain(changed.get(e.uid.as_str()).into_iter().flatten()).take(5000) {
                if x.date || first.date {
                    no_days.insert(x.wall.div_euclid(DAY));
                } else {
                    no_moments.insert(clocks[x.zone].moment(x.wall) as i64);
                }
            }
        }
        let mut add = |w: When, length: Length| {
            if out.len() >= MOST_MEETINGS * 4 || no_days.contains(&w.wall.div_euclid(DAY)) {
                return;
            }
            let clock = &clocks[w.zone];
            let start = clock.moment(w.wall);
            let end = match length {
                Length::Wall(n) => clock.moment(w.wall + n).max(start),
                Length::Exact(n) => start + n as f64,
            };
            if start >= to || (end <= from && start < from) || no_moments.contains(&(start as i64)) {
                return;
            }
            let id = match e.replaces {
                Some(r) => format!("{}/{}", e.uid, clocks[r.zone].moment(r.wall) as i64),
                None if repeats => format!("{}/{}", e.uid, start as i64),
                None => e.uid.clone(),
            };
            out.push(Meeting {
                id,
                title: e.title.clone(),
                start,
                end,
                location: e.place.clone(),
                join: e.join.as_ref().map(|j| j.1.clone()),
                all_day: first.date || e.all_day,
            });
        };

        let length = e.length(first, &clocks);
        match &e.rule {
            Some(r) if repeats => {
                let until = match r.until {
                    None => i64::MAX,
                    Some(u) if u.date => u.wall + DAY - 1,
                    // Given in UTC, but we count on the meeting's own clock.
                    Some(u) if u.zone == UTC && !first.date && (lo - LONGEST..hi + DAY).contains(&u.wall) => {
                        clocks[first.zone].wall(u.wall as f64)
                    }
                    Some(u) => u.wall,
                };
                r.dates(first.wall, until, (lo - e.reach(), hi), &mut effort, |wall| add(When { wall, ..first }, length));
            }
            _ => add(first, length),
        }
        for (w, own) in &e.extra {
            if repeats {
                add(*w, own.map_or(length, |l| l.limit(0)));
            }
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
    out.dedup_by(|a, b| a.start == b.start && a.id == b.id);
    out.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)));
    out.truncate(MOST_MEETINGS);
    out
}

// ---- repeating ------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Every {
    Day,
    Week,
    Month,
    Year,
}

#[derive(Debug)]
struct Rule {
    every: Every,
    step: i64,
    count: Option<i64>,
    until: Option<When>,
    months: Vec<i64>,
    /// From the end of the month when negative.
    month_days: Vec<i64>,
    /// Which one (0 for all of them, -1 for the last) and the day, Monday being 0.
    weekdays: Vec<(i64, i64)>,
    /// Which of the dates found in each period count.
    pick: Vec<i64>,
    week_start: i64,
}

fn day_name(s: &str) -> Option<i64> {
    ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].iter().position(|d| s.eq_ignore_ascii_case(d)).map(|i| i as i64)
}

impl Rule {
    /// None for what calendars don't offer (every hour, week numbers): then only the first date shows.
    fn parse(s: &str) -> Option<Rule> {
        let mut r = Rule {
            every: Every::Day,
            step: 1,
            count: None,
            until: None,
            months: Vec::new(),
            month_days: Vec::new(),
            weekdays: Vec::new(),
            pick: Vec::new(),
            week_start: 0,
        };
        let numbers = |v: &str, most: i64| -> Vec<i64> {
            let mut n: Vec<i64> = v.split(',').filter_map(|n| n.trim().parse().ok()).filter(|n: &i64| *n != 0 && n.abs() <= most).collect();
            n.sort_unstable();
            n.dedup();
            n
        };
        let mut every = None;
        for (k, v) in s.split(';').filter_map(|p| p.split_once('=')) {
            let v = v.trim();
            match k.trim().to_ascii_uppercase().as_str() {
                "FREQ" => {
                    every = Some(match v.to_ascii_uppercase().as_str() {
                        "DAILY" => Every::Day,
                        "WEEKLY" => Every::Week,
                        "MONTHLY" => Every::Month,
                        "YEARLY" => Every::Year,
                        _ => return None,
                    })
                }
                "INTERVAL" => r.step = v.parse().unwrap_or(1).clamp(1, 100_000),
                "COUNT" => r.count = v.parse().ok(),
                "UNTIL" => r.until = stamp(v).map(|(wall, date, utc)| When { wall, date, zone: if utc { UTC } else { HERE } }),
                "WKST" => r.week_start = day_name(v).unwrap_or(0),
                "BYMONTH" => r.months = numbers(v, 12).into_iter().filter(|m| *m > 0).collect(),
                "BYMONTHDAY" => r.month_days = numbers(v, 31),
                "BYSETPOS" => r.pick = numbers(v, 366),
                "BYDAY" => {
                    for d in v.split(',').map(str::trim) {
                        let Some((n, name)) = d.len().checked_sub(2).and_then(|i| d.split_at_checked(i)) else { continue };
                        let n = if n.is_empty() { Some(0) } else { n.parse().ok() };
                        if let (Some(n @ -53..=53), Some(day)) = (n, day_name(name)) {
                            r.weekdays.push((n, day));
                        }
                    }
                    r.weekdays.sort_unstable();
                    r.weekdays.dedup();
                }
                "BYWEEKNO" | "BYYEARDAY" => return None,
                _ => {}
            }
        }
        r.every = every?;
        Some(r)
    }

    /// Gives every date of the series between `lo` and `hi`, up to `until`, as wall-clock times.
    fn dates(&self, first: i64, until: i64, (lo, hi): (i64, i64), effort: &mut i64, mut found: impl FnMut(i64)) {
        let (day0, time) = (first.div_euclid(DAY), first.rem_euclid(DAY));
        let (y0, m0, d0) = date(day0);
        let week0 = day0 - (weekday(day0) - self.week_start).rem_euclid(7);
        let last = until.min(hi);
        let mut left = self.count.unwrap_or(i64::MAX);
        if first > last || left < 1 {
            return;
        }
        // The first date always counts, also when it doesn't fit the rule.
        left -= 1;
        if first >= lo {
            found(first);
        }
        // Unless we have to count them, years of old dates are skipped in one go.
        let skip = lo.div_euclid(DAY).max(day0);
        let mut n = if self.count.is_some() {
            0
        } else {
            let (y, m, _) = date(skip);
            match self.every {
                Every::Day => (skip - day0) / self.step,
                Every::Week => (skip - week0) / (7 * self.step),
                Every::Month => (y * 12 + m - y0 * 12 - m0) / self.step,
                Every::Year => (y - y0) / self.step,
            }
        };
        let mut set = Vec::new();
        while left > 0 && *effort > 0 {
            set.clear();
            let by = n * self.step;
            n += 1;
            let begins = match self.every {
                Every::Day => {
                    let day = day0 + by;
                    let (y, m, d) = date(day);
                    let from_end = d - month_len(y, m) - 1;
                    if self.in_month(m)
                        && (self.month_days.is_empty() || self.month_days.contains(&d) || self.month_days.contains(&from_end))
                        && self.on_weekday(day)
                    {
                        set.push(day);
                    }
                    day
                }
                Every::Week => {
                    let week = week0 + 7 * by;
                    if self.weekdays.is_empty() {
                        set.push(day0 + 7 * by);
                    }
                    set.extend(self.weekdays.iter().map(|d| week + (d.1 - self.week_start).rem_euclid(7)));
                    set.retain(|d| self.in_month(date(*d).1));
                    week
                }
                Every::Month => {
                    let month = y0 * 12 + m0 - 1 + by;
                    let (y, m) = (month.div_euclid(12), month.rem_euclid(12) + 1);
                    if self.in_month(m) {
                        self.month(y, m, d0, &mut set);
                    }
                    days(y, m, 1)
                }
                Every::Year => {
                    let y = y0 + by;
                    if !self.months.is_empty() {
                        for &m in &self.months {
                            self.month(y, m, d0, &mut set);
                        }
                    } else if !self.month_days.is_empty() {
                        for m in 1..=12 {
                            self.month(y, m, d0, &mut set);
                        }
                    } else if !self.weekdays.is_empty() {
                        self.weekdays_in(days(y, 1, 1), days(y + 1, 1, 1), &mut set);
                    } else {
                        self.month(y, m0, d0, &mut set);
                    }
                    days(y, 1, 1)
                }
            };
            if begins * DAY > last {
                return;
            }
            *effort -= 1 + set.len() as i64;
            set.sort_unstable();
            set.dedup();
            for (i, day) in set.iter().enumerate() {
                let i = i as i64;
                if !self.pick.is_empty() && !self.pick.contains(&(i + 1)) && !self.pick.contains(&(i - set.len() as i64)) {
                    continue;
                }
                let at = day * DAY + time;
                if at > last || left == 0 {
                    return;
                }
                if at > first {
                    left -= 1;
                    if at >= lo {
                        found(at);
                    }
                }
            }
        }
    }

    fn in_month(&self, m: i64) -> bool {
        self.months.is_empty() || self.months.contains(&m)
    }

    fn on_weekday(&self, day: i64) -> bool {
        self.weekdays.is_empty() || self.weekdays.iter().any(|d| d.1 == weekday(day))
    }

    /// The dates of one month. `usual` is the day of the first meeting, for a rule that names none.
    fn month(&self, y: i64, m: i64, usual: i64, out: &mut Vec<i64>) {
        let (first, len) = (days(y, m, 1), month_len(y, m));
        if !self.month_days.is_empty() {
            let all = self.month_days.iter().map(|&d| if d > 0 { d } else { len + 1 + d });
            out.extend(all.filter(|d| (1..=len).contains(d)).map(|d| first + d - 1).filter(|d| self.on_weekday(*d)));
        } else if !self.weekdays.is_empty() {
            self.weekdays_in(first, first + len, out);
        } else if usual <= len {
            out.push(first + usual - 1);
        }
    }

    /// Days like "the second Tuesday" or "every Friday" from `first` up to `end`.
    fn weekdays_in(&self, first: i64, end: i64, out: &mut Vec<i64>) {
        for &(n, day) in &self.weekdays {
            let start = first + (day - weekday(first)).rem_euclid(7);
            let last = end - 1 - (weekday(end - 1) - day).rem_euclid(7);
            match n {
                0 => out.extend((start..end).step_by(7)),
                n => {
                    let at = if n > 0 { start + 7 * (n - 1) } else { last + 7 * (n + 1) };
                    if (first..end).contains(&at) {
                        out.push(at);
                    }
                }
            }
        }
    }
}

// ---- the Join link ----------------------------------------------------------------------

/// The first link to a video meeting in some text, which may be HTML.
fn join_link(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (before, after) = rest.split_at(i);
        rest = &after[3..];
        if !before.get(i.wrapping_sub(5)..).is_some_and(|s| s.eq_ignore_ascii_case("https")) {
            continue;
        }
        let end = rest.find(|c: char| !c.is_ascii_graphic() || "<>\"'`\\^{}|".contains(c)).unwrap_or(rest.len());
        let mut link = &rest[..end];
        for mark in ["&lt;", "&gt;", "&quot;", "&nbsp;", "&#"] {
            link = link.split(mark).next().unwrap_or_default();
        }
        let link = format!("https://{}", link.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '*']).replace("&amp;", "&"));
        let link = unwrap_link(&link).unwrap_or(link);
        if link.len() <= 2048 && is_meeting(&link) {
            return Some(link);
        }
    }
    None
}

/// Host in lower case, and the rest.
fn split_link(link: &str) -> Option<(String, &str)> {
    let rest = link.get(..8).filter(|s| s.eq_ignore_ascii_case("https://")).map(|_| &link[8..])?;
    let (host, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    // Refuses "https://zoom.us@example.com", which only looks like Zoom.
    let plain = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    plain.then(|| (host.to_ascii_lowercase(), path))
}

/// Outlook and Google sometimes wrap links in one of their own that leads to the real one.
fn unwrap_link(link: &str) -> Option<String> {
    let (host, path) = split_link(link)?;
    let key = match host.as_str() {
        h if h.ends_with(".safelinks.protection.outlook.com") => "url=",
        "www.google.com" if path.starts_with("/url?") => "q=",
        _ => return None,
    };
    let wrapped = path.split_once('?')?.1.split('&').find_map(|p| p.strip_prefix(key))?;
    let mut out = Vec::with_capacity(wrapped.len());
    let mut b = wrapped.bytes();
    while let Some(c) = b.next() {
        out.push(match c {
            b'%' => {
                let hex = [b.next()?, b.next()?];
                u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
            }
            c => c,
        });
    }
    String::from_utf8(out).ok().filter(|s| s.bytes().all(|b| b.is_ascii_graphic()))
}

fn is_meeting(link: &str) -> bool {
    let Some((host, path)) = split_link(link) else { return false };
    let path = path.to_ascii_lowercase();
    let on = |site: &str| host.strip_suffix(site).is_some_and(|h| h.is_empty() || h.ends_with('.'));
    let page = |start: &str| path.len() > start.len() && path.starts_with(start);
    match () {
        _ if on("zoom.us") || on("zoomgov.com") => page("/j/") || page("/my/") || page("/w/"),
        _ if host == "meet.google.com" => page("/"),
        _ if host == "teams.microsoft.com" || host == "teams.cloud.microsoft" => path.contains("/l/meetup-join/") || page("/meet/"),
        _ if host == "teams.live.com" => page("/meet/"),
        _ if on("webex.com") => ["/j.php", "/meet/", "/join", "/m/"].iter().any(|p| path.contains(p)),
        _ if on("whereby.com") => page("/"),
        _ if on("gotomeeting.com") => path.contains("/join/"),
        _ if on("gotomeet.me") || host == "meet.goto.com" => page("/"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    fn at(s: &str) -> f64 {
        stamp(s).unwrap().0 as f64
    }
    fn wrap(body: &str) -> String {
        let body = body.trim().lines().map(str::trim_start).collect::<Vec<_>>().join("\r\n");
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{body}\r\nEND:VCALENDAR\r\n")
    }
    fn event(body: &str) -> String {
        wrap(&format!("BEGIN:VEVENT\nUID:u1\nSUMMARY:Sync\n{}\nEND:VEVENT", body.trim()))
    }
    fn show(unix: f64) -> String {
        let (y, m, d) = date((unix as i64).div_euclid(DAY));
        let s = (unix as i64).rem_euclid(DAY);
        format!("{y}{m:02}{d:02}T{:02}{:02}", s / 3600, s / 60 % 60)
    }
    /// The starts found, as UTC times.
    fn starts(ics: &str, from: &str, to: &str) -> Vec<String> {
        expand(ics, at(from), at(to)).iter().map(|m| show(m.start)).collect()
    }
    /// The dates of a rule at nine in the morning UTC.
    fn rule(start: &str, rule: &str, from: &str, to: &str) -> Vec<String> {
        let ics = event(&format!("DTSTART:{start}T090000Z\nDTEND:{start}T093000Z\nRRULE:{rule}"));
        starts(&ics, from, to).iter().map(|s| s[..8].to_string()).collect()
    }

    #[test]
    fn dates_and_back() {
        for (y, m, d) in [(1601, 1, 1), (1970, 1, 1), (2000, 2, 29), (2024, 12, 31), (2100, 3, 1)] {
            assert_eq!(date(days(y, m, d)), (y, m, d));
        }
        assert_eq!(days(1970, 1, 1), 0);
        assert_eq!(weekday(days(2026, 12, 24)), 3);
        assert_eq!((month_len(2024, 2), month_len(1900, 2), month_len(2000, 2)), (29, 28, 29));
    }

    #[test]
    fn stamps_and_durations() {
        assert_eq!(stamp("19700102"), Some((DAY, true, false)));
        assert_eq!(stamp("19700101T010203Z"), Some((3723, false, true)));
        assert_eq!(stamp("19700101T0102"), Some((3720, false, false)));
        for bad in ["", "2024", "20241301", "20240230", "20240101T250000", "20240101X", "2024010\u{e9}", "-0240101"] {
            assert_eq!(stamp(bad), None, "{bad}");
        }
        assert_eq!(duration("PT1H30M"), Some(5400));
        assert_eq!(duration("P1W"), Some(7 * DAY));
        assert_eq!(duration("P1DT12H"), Some(DAY + 43200));
        assert_eq!(duration("-PT5M"), Some(-300));
        assert!(duration("PT99999999999999999999H").unwrap() > 0);
        assert_eq!(duration("1H"), None);
    }

    #[test]
    fn folded_lines_and_escapes() {
        let ics = event("DTSTART:20250106T090000Z\nDTEND:20250106T100000Z\nLOCATION:Room 1\\nFloor 2")
            .replace("SUMMARY:Sync", "SUMMARY;LANGUAGE=en:Plan\\, dra\r\n ft\\; and\r\n\t re\\nview \\\\o/");
        let m = &expand(&ics, at("20250106"), at("20250107"))[0];
        assert_eq!(m.title, "Plan, draft; and re view \\o/");
        assert_eq!(m.location, "Room 1 Floor 2");
        // Unix line ends, and a fold in the middle of a letter.
        let raw = "BEGIN:VEVENT\nUID:a\nSUMMARY:Caf\u{e9} \u{1f600}\nDTSTART:20250106T090000Z\nEND:VEVENT\n".as_bytes().to_vec();
        let cut = raw.windows(2).position(|w| w == [0xc3, 0xa9]).unwrap() + 1;
        let mut folded = raw.clone();
        folded.splice(cut..cut, *b"\r\n ");
        assert_eq!(expand(&decode(folded), at("20250106"), at("20250107"))[0].title, "Caf\u{e9} \u{1f600}");
        assert_eq!(decode(raw.clone()).as_bytes(), raw);
    }

    #[test]
    fn times_in_every_form() {
        let one = |body: &str| expand(&event(body), at("20250601"), at("20250901")).remove(0);
        let m = one("DTSTART:20250707T090000Z\nDTEND:20250707T094500Z");
        assert_eq!((m.start, m.end, m.all_day), (at("20250707T090000Z"), at("20250707T094500Z"), false));
        let m = one("DTSTART;TZID=Europe/London:20250707T090000\nDURATION:PT45M");
        assert_eq!((m.start, m.end), (at("20250707T080000Z"), at("20250707T084500Z")));
        // Outlook: a Windows zone, quoted or not.
        let m = one("DTSTART;TZID=\"Pacific Standard Time\":20250707T090000\nDTEND;TZID=Pacific Standard Time:20250707T093000");
        assert_eq!((m.start, m.end), (at("20250707T160000Z"), at("20250707T163000Z")));
        // A flight: leaves on one clock and lands on another.
        let m = one("DTSTART;TZID=Asia/Tokyo:20250707T170000\nDTEND;TZID=America/Los_Angeles:20250707T110000");
        assert_eq!((m.start, m.end), (at("20250707T080000Z"), at("20250707T180000Z")));
        // Floating: whatever the clock here says.
        let m = one("DTSTART:20250707T090000\nDTEND:20250707T100000");
        assert_eq!(m.start, Clock::Here.moment(at("20250707T090000Z") as i64));
        assert_eq!(m.end - m.start, 3600.0);
        // Whole days, with and without an end.
        let m = one("DTSTART;VALUE=DATE:20250707");
        assert_eq!((m.start, m.all_day), (Clock::Here.moment(at("20250707") as i64), true));
        assert_eq!(m.end, Clock::Here.moment(at("20250708") as i64));
        assert!(one("DTSTART:20250707T000000Z\nDTEND:20250708T000000Z\nX-MICROSOFT-CDO-ALLDAYEVENT:TRUE").all_day);
        // No end at all.
        let m = one("DTSTART:20250707T090000Z");
        assert_eq!(m.start, m.end);
    }

    #[test]
    fn zones_with_odd_names() {
        let start = |tzid: &str| starts(&event(&format!("DTSTART;TZID={tzid}:20250707T090000")), "20250601", "20250901");
        assert_eq!(start("/mozilla.org/20050126_1/Europe/Berlin"), ["20250707T0700"]);
        assert_eq!(start("tzone://Microsoft/Utc"), ["20250707T0900"]);
        assert_eq!(start("Asia/Calcutta"), ["20250707T0330"]);
        assert_eq!(start("Etc/GMT+5"), ["20250707T1400"]);
        assert_eq!(start("Nowhere/Land"), [show(Clock::Here.moment(at("20250707T090000Z") as i64))]);
        // The calendar describes a zone of its own, once with a colon in the name.
        for (name, usual) in [("(UTC+01:00) My place", ""), ("Custom", "X-LIC-LOCATION:Europe/Berlin")] {
            let ics = wrap(&format!(
                "BEGIN:VTIMEZONE\nTZID:{name}\n{usual}
                BEGIN:DAYLIGHT\nTZOFFSETFROM:+0100\nTZOFFSETTO:+0200\nDTSTART:19810329T020000\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\nEND:DAYLIGHT
                BEGIN:STANDARD\nTZOFFSETFROM:+0200\nTZOFFSETTO:+0100\nDTSTART:19961027T030000\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\nEND:STANDARD
                END:VTIMEZONE
                BEGIN:VEVENT\nUID:z\nDTSTART;TZID={name}:20250320T090000\nRRULE:FREQ=WEEKLY;UNTIL=20250403T070000Z\nEND:VEVENT"
            ));
            assert_eq!(starts(&ics, "20250301", "20250501"), ["20250320T0800", "20250327T0800", "20250403T0700"], "{name}");
        }
        // One that stopped changing its clocks.
        let ics = wrap(
            "BEGIN:VEVENT\nUID:z\nDTSTART;TZID=Still:20250707T090000\nEND:VEVENT
            BEGIN:VTIMEZONE\nTZID:Still
            BEGIN:DAYLIGHT\nTZOFFSETTO:+0400\nDTSTART:20100328T020000\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU;UNTIL=20110327T000000Z\nEND:DAYLIGHT
            BEGIN:STANDARD\nTZOFFSETTO:+0330\nDTSTART:20141026T020000\nEND:STANDARD
            END:VTIMEZONE",
        );
        assert_eq!(starts(&ics, "20250601", "20250901"), ["20250707T0530"]);
    }

    #[test]
    fn repeats_keep_their_clock_time_when_the_clocks_change() {
        let weekly = |tz: &str, first: &str, from: &str, to: &str| {
            starts(&event(&format!("DTSTART;TZID={tz}:{first}T090000\nDTEND;TZID={tz}:{first}T093000\nRRULE:FREQ=WEEKLY")), from, to)
        };
        // New York changes on 9 March and 2 November 2025.
        assert_eq!(weekly("America/New_York", "20200106", "20250303", "20250318"), ["20250303T1400", "20250310T1300", "20250317T1300"]);
        assert_eq!(weekly("Eastern Standard Time", "20200106", "20251027", "20251104"), ["20251027T1300", "20251103T1400"]);
        // Sydney on 6 April and 5 October 2025, the other way round.
        assert_eq!(weekly("Australia/Sydney", "20200106", "20250330", "20250408"), ["20250330T2200", "20250406T2300"]);
        assert_eq!(weekly("AUS Eastern Standard Time", "20200106", "20250928", "20251007"), ["20250928T2300", "20251005T2200"]);
        // The rules of the year itself: America's summer began in April until 2007.
        assert_eq!(weekly("America/New_York", "20060320", "20060320", "20060321"), ["20060320T1400"]);
        assert_eq!(weekly("America/New_York", "20060320", "20080317", "20080318"), ["20080317T1300"]);
        // A time that is skipped, and one that comes twice.
        let night = |start: &str| starts(&event(&format!("DTSTART;TZID=America/New_York:{start}")), "20250101", "20260101");
        assert_eq!(night("20250309T023000"), ["20250309T0730"]);
        assert_eq!(night("20251102T013000"), ["20251102T0530"]);
        // A night shift ends at six by the clock.
        let shift = event("DTSTART;TZID=Europe/Paris:20250101T220000\nDTEND;TZID=Europe/Paris:20250102T060000\nRRULE:FREQ=DAILY");
        let m = &expand(&shift, at("20250330T000000Z"), at("20250330T010000Z"))[0];
        assert_eq!((show(m.start), show(m.end)), ("20250329T2100".into(), "20250330T0400".into()));
    }

    #[test]
    fn daily() {
        assert_eq!(rule("20250101", "FREQ=DAILY", "20250310", "20250313"), ["20250310", "20250311", "20250312"]);
        assert_eq!(rule("20250101", "FREQ=DAILY;INTERVAL=3", "20250110", "20250118"), ["20250110", "20250113", "20250116"]);
        assert_eq!(rule("20250101", "FREQ=DAILY;COUNT=3", "20250102", "20250201"), ["20250102", "20250103"]);
        assert_eq!(rule("20250103", "FREQ=DAILY;BYDAY=MO,TU,WE,TH,FR", "20250103", "20250108"), ["20250103", "20250106", "20250107"]);
        assert_eq!(rule("20250101", "FREQ=DAILY;BYMONTH=2;BYMONTHDAY=-1", "20250102", "20260401"), ["20250228", "20260228"]);
    }

    #[test]
    fn until_in_every_form() {
        assert_eq!(rule("20250101", "FREQ=DAILY;UNTIL=20250103", "20250101", "20250201").len(), 3);
        assert_eq!(rule("20250101", "FREQ=DAILY;UNTIL=20250103T090000Z", "20250101", "20250201").len(), 3);
        assert_eq!(rule("20250101", "FREQ=DAILY;UNTIL=20250103T085959Z", "20250101", "20250201").len(), 2);
        assert_eq!(rule("20250101", "FREQ=DAILY;UNTIL=99991231T235959Z", "20250105", "20250106").len(), 1);
        assert_eq!(rule("20250101", "FREQ=DAILY;UNTIL=20240101", "20250101", "20250201").len(), 0);
        // UTC is hours ahead of New York: this is how Google writes "until 3 January" there.
        let ics = event("DTSTART;TZID=America/New_York:20250101T200000\nRRULE:FREQ=DAILY;UNTIL=20250104T045959Z");
        assert_eq!(starts(&ics, "20250101", "20250201"), ["20250102T0100", "20250103T0100", "20250104T0100"]);
        let ics = event("DTSTART;VALUE=DATE:20250101\nRRULE:FREQ=DAILY;UNTIL=20250103T000000Z");
        assert_eq!(expand(&ics, at("20241230"), at("20250201")).len(), 3);
    }

    #[test]
    fn weekly() {
        assert_eq!(rule("20250106", "FREQ=WEEKLY", "20250301", "20250318"), ["20250303", "20250310", "20250317"]);
        assert_eq!(rule("20250107", "FREQ=WEEKLY;BYDAY=TU,TH", "20250107", "20250117"), ["20250107", "20250109", "20250114", "20250116"]);
        // The two examples from the standard: the day the week starts on matters.
        let two = |wkst: &str| rule("19970805", &format!("FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=TU,SU;WKST={wkst}"), "19970801", "19971001");
        assert_eq!(two("MO"), ["19970805", "19970810", "19970819", "19970824"]);
        assert_eq!(two("SU"), ["19970805", "19970817", "19970819", "19970831"]);
        // Every other week, skipping ahead years without losing its place.
        assert_eq!(rule("20150105", "FREQ=WEEKLY;INTERVAL=2", "20250101", "20250201"), ["20250106", "20250120"]);
        // The first date counts, also when it isn't one of the days.
        assert_eq!(rule("20250108", "FREQ=WEEKLY;BYDAY=MO;COUNT=3", "20250101", "20250201"), ["20250108", "20250113", "20250120"]);
    }

    #[test]
    fn monthly() {
        assert_eq!(rule("20250131", "FREQ=MONTHLY", "20250101", "20250601"), ["20250131", "20250331", "20250531"]);
        assert_eq!(rule("20250114", "FREQ=MONTHLY;BYDAY=2TU", "20250101", "20250401"), ["20250114", "20250211", "20250311"]);
        assert_eq!(rule("20250131", "FREQ=MONTHLY;BYDAY=-1FR", "20250101", "20250401"), ["20250131", "20250228", "20250328"]);
        assert_eq!(rule("20250131", "FREQ=MONTHLY;BYDAY=5FR", "20250101", "20250901"), ["20250131", "20250530", "20250829"]);
        assert_eq!(rule("20250101", "FREQ=MONTHLY;BYMONTHDAY=1,-1", "20250101", "20250302"), ["20250101", "20250131", "20250201", "20250228", "20250301"]);
        // The last working day, and the second and the last but one.
        assert_eq!(rule("20250131", "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1", "20250201", "20250601"), ["20250228", "20250331", "20250430", "20250530"]);
        assert_eq!(rule("20250102", "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=2,-2", "20250101", "20250301"), ["20250102", "20250130", "20250204", "20250227"]);
        assert_eq!(rule("20250613", "FREQ=MONTHLY;BYDAY=FR;BYMONTHDAY=13", "20250601", "20260401"), ["20250613", "20260213", "20260313"]);
        assert_eq!(rule("20150115", "FREQ=MONTHLY;INTERVAL=5", "20250101", "20260101"), ["20250115", "20250615", "20251115"]);
    }

    #[test]
    fn yearly() {
        assert_eq!(rule("20200229", "FREQ=YEARLY", "20210101", "20290101"), ["20240229", "20280229"]);
        assert_eq!(rule("20201126", "FREQ=YEARLY;BYMONTH=11;BYDAY=4TH", "20250101", "20270101"), ["20251127", "20261126"]);
        assert_eq!(rule("20200101", "FREQ=YEARLY;BYDAY=1MO,-1MO", "20250101", "20260101"), ["20250106", "20251229"]);
        assert_eq!(rule("20200101", "FREQ=YEARLY;INTERVAL=2;BYMONTH=6,1", "20220101", "20250101"), ["20220101", "20220601", "20240101", "20240601"]);
        assert_eq!(rule("20200115", "FREQ=YEARLY;BYMONTHDAY=15;BYSETPOS=1", "20250101", "20260101"), ["20250115"]);
        // Not offered by calendars: just the first date.
        assert_eq!(rule("20250105", "FREQ=HOURLY", "20250101", "20260101"), ["20250105"]);
        assert_eq!(rule("20250105", "FREQ=YEARLY;BYWEEKNO=20", "20250101", "20260101"), ["20250105"]);
    }

    #[test]
    fn dates_left_out_and_added() {
        let base = "DTSTART;TZID=Europe/London:20250707T090000\nDTEND;TZID=Europe/London:20250707T100000\nRRULE:FREQ=DAILY;COUNT=5";
        let ics = event(&format!(
            "{base}\nEXDATE;TZID=Europe/London:20250708T090000,20250709T090000\nEXDATE:20250710T080000Z
            RDATE;TZID=Europe/London:20250715T120000\nRDATE;VALUE=PERIOD:20250716T120000Z/PT2H,20250717T120000Z/20250717T123000Z"
        ));
        let all = expand(&ics, at("20250701"), at("20250801"));
        let got: Vec<_> = all.iter().map(|m| (show(m.start), (m.end - m.start) as i64 / 60)).collect();
        let want = [("20250707T0800", 60), ("20250711T0800", 60), ("20250715T1100", 60), ("20250716T1200", 120), ("20250717T1200", 30)];
        assert_eq!(got, want.map(|(s, n)| (s.to_string(), n)));
        // A whole day left out of a timed series, and a timed one out of a whole-day series.
        assert_eq!(starts(&event(&format!("{base}\nEXDATE;VALUE=DATE:20250708")), "20250701", "20250801").len(), 4);
        let days = event("DTSTART;VALUE=DATE:20250707\nRRULE:FREQ=DAILY;COUNT=3\nEXDATE:20250708T000000");
        assert_eq!(expand(&days, at("20250701"), at("20250801")).len(), 2);
    }

    #[test]
    fn changed_dates_replace_the_usual_ones() {
        let series = "BEGIN:VEVENT\nUID:s\nSUMMARY:Stand-up\nDTSTART;TZID=Europe/London:20250707T090000\nDTEND;TZID=Europe/London:20250707T091500\nRRULE:FREQ=DAILY;COUNT=5\nEND:VEVENT";
        let one = |which: &str, body: &str| format!("BEGIN:VEVENT\nUID:s\nSUMMARY:Stand-up\nRECURRENCE-ID{which}\n{body}\nEND:VEVENT\n");
        let ics = wrap(&format!(
            "{}{}{}{}{series}",
            // Moved two hours, with its place in the series given in UTC.
            one(":20250708T080000Z", "SUMMARY:Stand-up (late)\nDTSTART;TZID=Europe/London:20250708T110000\nDTEND;TZID=Europe/London:20250708T111500"),
            // Cancelled two ways.
            one(";TZID=Europe/London:20250709T090000", "DTSTART;TZID=Europe/London:20250709T090000\nSTATUS:CANCELLED"),
            one(";TZID=Europe/London:20250710T090000", "SUMMARY:Canceled: Stand-up\nDTSTART;TZID=Europe/London:20250710T090000"),
            // Moved to a week later.
            one(";TZID=Europe/London:20250711T090000", "DTSTART;TZID=Europe/London:20250718T090000"),
        ));
        let all = expand(&ics, at("20250701"), at("20250801"));
        let got: Vec<_> = all.iter().map(|m| (show(m.start), m.title.as_str())).collect();
        let want = [("20250707T0800", "Stand-up"), ("20250708T1000", "Stand-up (late)"), ("20250718T0800", "Stand-up")];
        assert_eq!(got, want.map(|(s, t)| (s.to_string(), t)));
        // The moved one keeps its name, so it's the same meeting at another time.
        assert_eq!(all[1].id, format!("s/{}", at("20250708T080000Z")));
        // Moved out of sight: neither the old nor the new time shows.
        assert_eq!(starts(&ics, "20250711", "20250712"), Vec::<String>::new());
        assert_eq!(starts(&ics, "20250718", "20250719").len(), 1);
    }

    #[test]
    fn cancelled_events_and_alarms() {
        let ev = |uid: &str, body: &str| format!("BEGIN:VEVENT\nUID:{uid}\nDTSTART:20250707T090000Z\n{body}\nEND:VEVENT\n");
        let alarm = "BEGIN:VALARM\nUID:x\nSUMMARY:Alarm\nDURATION:PT5M\nDESCRIPTION:https://zoom.us/j/1\nEND:VALARM";
        let ics = wrap(
            &[
                ev("a", "SUMMARY:Canceled: Lunch"),
                ev("b", "SUMMARY:CANCELLED: \u{e9}t\u{e9}"),
                ev("c", "SUMMARY:Gone\nSTATUS:cancelled"),
                ev("d", &format!("SUMMARY:Kept\n{alarm}\nSTATUS:CONFIRMED")),
            ]
            .concat(),
        );
        let all = expand(&ics, at("20250701"), at("20250801"));
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].title.as_str(), all[0].id.as_str(), all[0].join.clone()), ("Kept", "d", None));
    }

    #[test]
    fn old_series_are_quick() {
        let one = "BEGIN:VEVENT\nUID:#\nSUMMARY:Old\nDTSTART;TZID=Europe/London:20150105T090000\nRRULE:FREQ=DAILY\nEND:VEVENT\n";
        let ics = wrap(&(0..100).map(|i| one.replace('#', &i.to_string())).collect::<String>());
        let began = Instant::now();
        let all = expand(&ics, at("20250707T083000Z"), at("20250709T083000Z"));
        assert_eq!(all.len(), 200);
        assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
    }

    #[test]
    fn events_already_under_way_show() {
        let ics = event("DTSTART:20250707T090000Z\nDTEND:20250710T090000Z");
        assert_eq!(starts(&ics, "20250709", "20250710").len(), 1);
        assert_eq!(starts(&ics, "20250711", "20250712").len(), 0);
        let ics = event("DTSTART:20200601T090000Z\nDTEND:20200611T090000Z\nRRULE:FREQ=MONTHLY");
        assert_eq!(starts(&ics, "20250605", "20250606"), ["20250601T0900"]);
    }

    #[test]
    fn broken_calendars_do_no_harm() {
        let look = |ics: &str| expand(ics, at("20250701"), at("20250801"));
        let good = event("DTSTART:20250707T090000Z\nDTEND:20250707T100000Z\nRRULE:FREQ=WEEKLY;BYDAY=MO;COUNT=9\nEXDATE:20250714T090000Z\nDESCRIPTION:https://zoom.us/j/1");
        assert_eq!(look(&good).len(), 3);
        // Cut anywhere, and with any letter changed.
        for i in 0..good.len() {
            look(&good[..i]);
            for c in ["", ":", ";", "9", "\n", "\u{e9}", "-"] {
                look(&format!("{}{c}{}", &good[..i], &good[i + 1..]));
            }
        }
        for r in [
            "",
            "FREQ=",
            "FREQ=DAILY;INTERVAL=0",
            "FREQ=DAILY;INTERVAL=99999999999999",
            "FREQ=YEARLY;INTERVAL=99999999999999",
            "FREQ=MONTHLY;BYDAY=99MO,XX,\u{e9},-",
            "FREQ=MONTHLY;BYMONTHDAY=31;BYMONTH=2",
            "FREQ=YEARLY;BYSETPOS=400",
            "FREQ=DAILY;COUNT=-1",
            "FREQ=DAILY;COUNT=99999999999",
            "FREQ=DAILY;UNTIL=soon",
        ] {
            rule("16010101", r, "20250101", "20250108");
        }
        assert!(expand("", 1.0, 2.0).is_empty());
        assert!(expand(&good, f64::NAN, 2.0).is_empty());
        assert!(expand(&good, 5.0, 2.0).is_empty());
        expand(&good, 1.0, 9e10);
        for end in ["DTEND:99991231T235959Z", "DTEND:16010101T000000Z", "DURATION:P999999999W", "DURATION:-P9W"] {
            for m in look(&event(&format!("DTSTART:20250707T090000Z\n{end}"))) {
                assert!(m.end >= m.start);
            }
        }
        // A great many events with a great many dates.
        let many = wrap(&"BEGIN:VEVENT\nDTSTART:16010101T090000Z\nRRULE:FREQ=DAILY;COUNT=9999999\nEND:VEVENT\n".repeat(30_000));
        let began = Instant::now();
        assert!(look(&many).len() <= MOST_MEETINGS);
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    }

    #[test]
    fn join_links() {
        let find = |s: &str| join_link(s).unwrap_or_default();
        for good in [
            "https://zoom.us/j/123456?pwd=abc.1",
            "https://us02web.zoom.us/my/someone",
            "https://meet.google.com/abc-defg-hij",
            "https://teams.microsoft.com/l/meetup-join/19%3ameeting_x%40thread.v2/0?context=%7b%22Tid%22%3a%221%22%7d",
            "https://teams.microsoft.com/meet/123?p=x",
            "https://teams.live.com/meet/9876",
            "https://acme.webex.com/acme/j.php?MTID=m1",
            "https://whereby.com/room",
            "https://global.gotomeeting.com/join/123",
        ] {
            assert_eq!(find(good), good);
            assert_eq!(find(&format!("Join here: <{good}>, or call.")), good);
            assert_eq!(find(&format!("First https://example.com/a then {good}.\nBye")), good);
        }
        for bad in [
            "http://zoom.us/j/1",
            "https://zoom.us/pricing",
            "https://zoom.us/j/",
            "https://zoom.us@evil.example/j/1",
            "https://evilzoom.us/j/1",
            "https://zoom.us.evil.example/j/1",
            "https://zoom.us:8443/j/1",
            "https://meet.google.com/",
            "https://www.webex.com/",
            "https://example.com/?https://",
            "javascript://zoom.us/j/1",
            "://",
            "https://",
            "\u{e9}://zoom.us/j/1",
        ] {
            assert_eq!(find(bad), "", "{bad}");
        }
        // HTML, and links wrapped by Outlook and Google.
        assert_eq!(find("<a href=\"https://zoom.us/j/1?pwd=a&amp;uname=b\">Join</a>"), "https://zoom.us/j/1?pwd=a&uname=b");
        assert_eq!(find("&lt;https://zoom.us/j/1&gt;"), "https://zoom.us/j/1");
        assert_eq!(
            find("https://nam02.safelinks.protection.outlook.com/?url=https%3A%2F%2Fteams.microsoft.com%2Fl%2Fmeetup-join%2F19%253ameeting&amp;data=05"),
            "https://teams.microsoft.com/l/meetup-join/19%3ameeting"
        );
        assert_eq!(find("https://www.google.com/url?q=https://zoom.us/j/5&sa=D"), "https://zoom.us/j/5");
        assert_eq!(find("https://www.google.com/url?q=file:///C:/x&sa=D https://www.google.com/url?q=%"), "");
    }

    #[test]
    fn the_best_field_wins() {
        let zoom = "DESCRIPTION:Dial in\\n<b>https://zoom.us/j/1</b>\\nor write";
        let teams = "https://teams.microsoft.com/l/meetup-join/x";
        let join = |body: String| {
            let ics = event(&format!("DTSTART:20250707T090000Z\n{body}"));
            expand(&ics, at("20250701"), at("20250801")).remove(0).join.unwrap_or_default()
        };
        assert_eq!(join(zoom.into()), "https://zoom.us/j/1");
        assert_eq!(join(format!("{zoom}\nLOCATION:https://whereby.com/a")), "https://whereby.com/a");
        assert_eq!(join(format!("X-GOOGLE-CONFERENCE:https://meet.google.com/abc\n{zoom}")), "https://meet.google.com/abc");
        assert_eq!(join(format!("{zoom}\nX-MICROSOFT-SKYPETEAMSMEETINGURL:{teams}")), teams);
        assert_eq!(join(format!("URL:https://example.com\n{zoom}")), "https://zoom.us/j/1");
        assert_eq!(join("LOCATION:Room 5".into()), "");
    }

    fn meeting(id: &str, start: f64, minutes: f64) -> Meeting {
        Meeting { id: id.into(), title: id.into(), start, end: start + minutes * 60.0, location: String::new(), join: None, all_day: false }
    }

    #[test]
    fn minutes() {
        let away = |left: f64| minutes_away(10_000.0, 10_000.0 - left);
        assert_eq!([1801.0, 1800.0, 61.0, 60.0, 59.0, 0.0, -119.0, -120.0].map(away), [None, Some(30), Some(2), Some(1), Some(1), Some(0), Some(0), None]);
    }

    #[test]
    fn wakes_only_when_something_changes() {
        let t = 1_000_000.0;
        let mut c = Calendar { upcoming: vec![Meeting { all_day: true, ..meeting("day", t - 100.0, 9e4) }], ..Default::default() };
        assert_eq!(c.tick(t), (vec![], None));
        assert!(c.next.is_none());

        // Two meetings back to back, an hour from now.
        c.upcoming.extend([meeting("one", t + 3600.0, 30.0), meeting("two", t + 5400.0, 30.0)]);
        let (mut now, mut log, mut wakes) = (t, Vec::new(), 0);
        loop {
            let (news, wait) = c.tick(now);
            log.extend(news.into_iter().map(|n| (((now - t) / 60.0) as i64, n.0, n.1)));
            let Some(wait) = wait else { break };
            assert!(wait > 0.0);
            now += wait;
            wakes += 1;
        }
        let five = "Starts in 5 min".to_string();
        assert_eq!(log, [(55, "one".into(), five.clone()), (85, "two".into(), five)]);
        assert_eq!((now - t) as i64 / 60, 120);
        // Thirty minutes counted down, and a handful of moments more.
        assert!(wakes <= 40, "{wakes}");
        assert!(c.next.is_none() && c.told.is_empty());
    }

    #[test]
    fn told_once_but_again_when_moved() {
        let t = 1_000_000.0;
        let mut c = Calendar { upcoming: vec![meeting("a", t + 170.0, 30.0)], ..Default::default() };
        assert_eq!(c.tick(t).0, [("a".to_string(), "Starts in 3 min".to_string())]);
        c.upcoming = vec![meeting("a", t + 170.0, 30.0)];
        assert!(c.tick(t + 1.0).0.is_empty());
        c.upcoming = vec![meeting("a", t + 290.0, 30.0)];
        assert_eq!(c.tick(t + 2.0).0.len(), 1);
        // Already begun: the island says so, no notice.
        c.upcoming = vec![meeting("b", t - 30.0, 30.0)];
        assert!(c.tick(t).0.is_empty());
    }

    #[test]
    fn links_are_checked() {
        assert_eq!(tidy(" webcal://p01.example.com/a?b=C ").unwrap(), "https://p01.example.com/a?b=C");
        assert_eq!(tidy("WEBCAL://x.com/a").unwrap(), "https://x.com/a");
        assert_eq!(tidy("<https://x.com/A.ics>").unwrap(), "https://x.com/A.ics");
        assert_eq!(tidy("http://localhost:8080/x").unwrap(), "http://localhost:8080/x");
        for bad in [
            "", "  ", "hello", "https://", "https:///x", "https://a b", "https://x\n.com", "file:///C:/x.ics", "ftp://x/y.ics", "x.ics", "C:\\no\\such.ics",
            "C:\\Windows\\win.ini",
        ] {
            assert!(tidy(bad).is_err(), "{bad}");
        }
        assert!(tidy(&format!("https://x.com/{}", "a".repeat(5000))).is_err());
    }

    // -- the network, against a small server on this PC --

    /// Answers each request in turn, and gives back what was asked.
    fn serve(answers: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let job = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for a in answers {
                let (mut s, _) = server.accept().unwrap();
                let (mut text, mut b) = (Vec::new(), [0u8; 1024]);
                while !text.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut b) {
                        Ok(n) if n > 0 => text.extend_from_slice(&b[..n]),
                        _ => break,
                    }
                }
                asked.push(String::from_utf8_lossy(&text).into_owned());
                let _ = s.write_all(&a);
            }
            asked
        });
        (base, job)
    }
    fn answer(head: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {head}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        out.extend_from_slice(body);
        out
    }
    /// Gzip without squeezing anything: one stored block.
    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255, 1];
        let n = data.len() as u16;
        out.extend(n.to_le_bytes());
        out.extend((!n).to_le_bytes());
        out.extend_from_slice(data);
        let crc = !data.iter().fold(!0u32, |mut c, b| {
            c ^= *b as u32;
            for _ in 0..8 {
                c = if c & 1 == 1 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
            }
            c
        });
        out.extend(crc.to_le_bytes());
        out.extend((data.len() as u32).to_le_bytes());
        out
    }
    /// A calendar with one meeting in two hours.
    fn soon() -> String {
        event(&format!("DTSTART:{}00Z\nDURATION:PT30M", show(sys::now() + 7200.0)))
    }

    #[test]
    fn reads_over_http() {
        let (base, job) = serve(vec![
            answer("302 Found\r\nSet-Cookie: a=b\r\nLocation: /moved?x=1", b""),
            answer("200 OK\r\nSet-Cookie: c=d\r\nContent-Encoding: gzip\r\nContent-Type: text/calendar", &gzip(soon().as_bytes())),
            answer("200 OK", soon().as_bytes()),
        ]);
        for path in ["/a.ics?key=1#part", "/b"] {
            let got = fetch(&format!("{base}{path}")).unwrap();
            assert_eq!((got.len(), got[0].title.as_str()), (1, "Sync"));
        }
        let asked = job.join().unwrap();
        assert!(asked[0].starts_with("GET /a.ics?key=1 HTTP/1.1\r\n"), "{}", asked[0]);
        assert!(asked[1].starts_with("GET /moved?x=1 "), "{}", asked[1]);
        assert!(asked[2].starts_with("GET /b "));
        for a in &asked {
            assert!(a.contains("User-Agent: Peekaboo\r\n") && a.contains("gzip") && !a.contains("Cookie"), "{a}");
        }
    }

    #[test]
    fn web_troubles_are_told_plainly() {
        let ask = |a: Vec<u8>| {
            let (base, job) = serve(vec![a]);
            let r = fetch(&format!("{base}/my-key.ics")).unwrap_err();
            job.join().unwrap();
            assert!(!r.contains("my-key") && !r.contains("127.0.0.1"));
            r
        };
        assert_eq!(ask(answer("404 Not Found", b"")), BAD_LINK);
        assert_eq!(ask(answer("401 Unauthorized", b"")), BAD_LINK);
        assert_eq!(ask(answer("503 Busy", b"")), UNREACHABLE);
        assert_eq!(ask(answer("200 OK", b"<html>Sign in</html>")), NOT_A_CALENDAR);
        assert_eq!(ask(answer("200 OK", b"")), NOT_A_CALENDAR);
        assert_eq!(ask(answer("200 OK", &soon().as_bytes()[..60])), CUT_SHORT);
        let mut endless = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nBEGIN:VCALENDAR\r\n".to_vec();
        endless.resize(MOST_BYTES + 100_000, b'x');
        assert_eq!(ask(endless), TOO_BIG);
        // Nobody listens.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let r = fetch(&format!("http://127.0.0.1:{port}/x")).unwrap_err();
        assert!(r == UNREACHABLE || r == OFFLINE, "{r}");
    }

    #[test]
    fn gives_up_on_a_silent_server() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", server.local_addr().unwrap());
        let began = Instant::now();
        assert_eq!(download(&url, Duration::from_millis(400)).unwrap_err(), SLOW);
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
        // And on one that never stops dripping.
        let drip = std::thread::spawn(move || {
            let (_quiet, _) = server.accept().unwrap();
            let (mut s, _) = server.accept().unwrap();
            // Answering before the request arrives would count as a broken connection.
            let _ = std::io::Read::read(&mut s, &mut [0u8; 1024]);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
            while s.write_all(b"x").is_ok() {
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        assert_eq!(download(&url, Duration::from_millis(400)).unwrap_err(), SLOW);
        assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
        drip.join().unwrap();
    }

    #[test]
    fn reads_a_file() {
        let dir = std::env::temp_dir().join(format!("peekaboo-calendar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("My calendar.ics");
        std::fs::write(&path, soon()).unwrap();
        assert_eq!(fetch(&format!("\"{}\"", path.display())).unwrap().len(), 1);
        std::fs::write(&path, vec![b'x'; MOST_BYTES + 1]).unwrap();
        assert_eq!(fetch(&path.to_string_lossy()).unwrap_err(), TOO_BIG);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(fetch(&path.to_string_lossy()).is_err());
    }
}
