//! Now-playing info and controls through Windows' media session API (SMTC), for every app
//! that has a session. One worker thread lives while the island does; it sleeps unless the panel is open.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Foundation::{AsyncStatus, IAsyncOperation};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

#[derive(Clone)]
pub struct Media {
    /// The app's id; commands are addressed with it.
    pub id: String,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// Position in seconds at `at`.
    pub pos: f64,
    pub dur: f64,
    pub at: Instant,
    /// Encoded image bytes; `art_gen` changes whenever they do.
    pub art: Option<Arc<Vec<u8>>>,
    pub art_gen: u32,
}

impl Media {
    /// Position now, extrapolated while playing.
    pub fn position(&self) -> f64 {
        let p = if self.playing { self.pos + self.at.elapsed().as_secs_f64() } else { self.pos };
        if self.dur > 0.0 { p.clamp(0.0, self.dur) } else { p.max(0.0) }
    }

    fn same(&self, o: &Media) -> bool {
        self.id == o.id
            && self.title == o.title
            && self.artist == o.artist
            && self.playing == o.playing
            && self.dur == o.dur
            && self.art_gen == o.art_gen
            // Position drifts by itself while playing; only a jump counts as a change.
            && (self.position() - o.position()).abs() <= 1.5
    }
}

/// Commands name the session (app id) they act on.
pub enum Cmd {
    Refresh,
    Toggle(String),
    Next(String),
    Prev(String),
    Seek(String, f64),
    Quit,
}

impl Cmd {
    fn id(&self) -> Option<String> {
        match self {
            Cmd::Toggle(i) | Cmd::Next(i) | Cmd::Prev(i) | Cmd::Seek(i, _) => Some(i.clone()),
            _ => None,
        }
    }
}

pub struct Worker {
    pub tx: Sender<Cmd>,
    /// Sessions in the order they first appeared: the first one is the "main" one.
    pub state: Arc<Mutex<Vec<Media>>>,
    pub active: Arc<AtomicBool>,
    /// Set while Windows' own media service refuses to list players.
    pub broken: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    /// `hwnd` receives `msg` whenever the state changes.
    pub fn start(hwnd: HWND, msg: u32) -> Worker {
        let (tx, rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(Vec::new()));
        let active = Arc::new(AtomicBool::new(false));
        let broken = Arc::new(AtomicBool::new(false));
        let (s, a, b) = (state.clone(), active.clone(), broken.clone());
        let h = hwnd.0 as usize;
        let handle = std::thread::Builder::new()
            .name("lumen-media".into())
            .spawn(move || run(rx, s, a, b, h, msg))
            .map_err(|e| crate::warn!("media: could not start the worker ({e})"))
            .ok();
        Worker { tx, state, active, broken, handle }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Detached on purpose: the worker can sit in a blocking WinRT call, and joining would freeze the UI.
        let _ = self.tx.send(Cmd::Quit);
        self.handle.take();
    }
}

fn run(rx: mpsc::Receiver<Cmd>, state: Arc<Mutex<Vec<Media>>>, active: Arc<AtomicBool>, broken: Arc<AtomicBool>, hwnd: usize, msg: u32) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    // Every COM object lives inside `run_inner`, so all are released before CoUninitialize.
    run_inner(rx, state, active, broken, hwnd, msg);
    unsafe { CoUninitialize() };
}

/// Per-app art cache so a track's cover is fetched once.
#[derive(Default)]
struct Slot {
    id: String,
    key: String,
    art: Option<Arc<Vec<u8>>>,
    gen: u32,
    tries: u32,
    /// When the cover was last asked for (retries back off after the first few quick ones).
    tried_at: Option<Instant>,
    /// Previous track's cover: apps often still serve it for a moment after the title changes.
    prev: Option<Arc<Vec<u8>>>,
    /// Online cover lookup for players that publish no thumbnail (key, bytes), filled by a helper thread.
    found: Arc<Mutex<Option<(String, Arc<Vec<u8>>)>>>,
    busy: Arc<AtomicBool>,
    lookups: u32,
}

fn run_inner(rx: mpsc::Receiver<Cmd>, state: Arc<Mutex<Vec<Media>>>, active: Arc<AtomicBool>, broken: Arc<AtomicBool>, hwnd: usize, msg: u32) {
    let mut windows_media = Sessions::default();
    windows_media.ask();
    let notify = || unsafe {
        let _ = PostMessageW(HWND(hwnd as *mut _), msg, WPARAM(0), LPARAM(0));
    };
    let mut slots: Vec<Slot> = Vec::new();
    let mut last_n = usize::MAX;
    let mut last_track: Option<(String, String)> = None;
    let mut last_playing;
    let mut last_primary = String::new();
    let mut sp_pid = 0u32;
    let mut sp_next = Instant::now();
    // Cover for the Spotify stand-in, looked up on a helper thread once per track.
    let fb_art: Arc<Mutex<Option<(String, Arc<Vec<u8>>, f64)>>> = Arc::new(Mutex::new(None));
    // Spotify exposes no timeline: count playing time ourselves (seeks are not seen).
    let mut fb_pos = 0.0f64;
    let mut fb_tick = Instant::now();
    let mut fb_prev_playing = false;
    let mut fb_key = String::new();
    let mut fb_gen = 0u32;
    let mut fb_have = false;
    let fb_busy = Arc::new(AtomicBool::new(false));
    let mut fb_tries = 0u32;
    let mut fb_retry = Instant::now();
    loop {
        let cmd = if active.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        };
        windows_media.take_answer();
        if broken.swap(windows_media.failing, Ordering::Relaxed) != windows_media.failing {
            notify();
        }
        let mut sessions = windows_media.manager.as_ref().map(list).unwrap_or_default();
        if sessions.is_empty() {
            // A manager made before any app registered can stay empty, so a fresh one is asked
            // for now and then, and this one is asked for its current session.
            windows_media.ask();
            if let Some(m) = &windows_media.manager {
                if let Ok(s) = m.GetCurrentSession() {
                    let id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
                    sessions.push((id, s));
                }
            }
        }
        if sessions.len() != last_n {
            crate::info!("island media: manager={} sessions={:?}", windows_media.manager.is_some(), sessions.iter().map(|(i, _)| i.as_str()).collect::<Vec<_>>());
            last_n = sessions.len();
        }
        let cmd_was_some = cmd.is_some();
        match cmd {
            Some(Cmd::Quit) => break,
            Some(Cmd::Refresh) | None => {}
            Some(other) => {
                let id = other.id();
                match sessions.iter().find(|(i, _)| Some(i) == id.as_ref()) {
                    Some((_, s)) => {
                        if let Err(e) = control(s, other) {
                            crate::warn!("island media command failed: {e}");
                        }
                    }
                    None if id.as_deref() == Some(FALLBACK) => media_key(&other),
                    None => crate::warn!("island media command: session {:?} not found", id),
                }
            }
        }
        // Keep first-seen order; drop apps that left, append new ones.
        slots.retain(|sl| sessions.iter().any(|(i, _)| *i == sl.id));
        for (i, _) in &sessions {
            if !slots.iter().any(|sl| sl.id == *i) {
                slots.push(Slot { id: i.clone(), ..Default::default() });
            }
        }
        let mut fresh = Vec::new();
        for sl in slots.iter_mut() {
            if let Some((_, s)) = sessions.iter().find(|(i, _)| *i == sl.id) {
                if let Some(m) = read(s, sl) {
                    fresh.push(m);
                }
            }
        }
        // Spotify often registers no Windows media session; read its window unless it has one.
        if !sessions.iter().any(|(i, _)| i.to_ascii_lowercase().contains("spotify")) {
            let scan = if scan_due(sp_pid, Instant::now(), sp_next) {
                let r = spotify_title(&mut sp_pid);
                if sp_pid == 0 {
                    sp_next = Instant::now() + SPOTIFY_RESCAN;
                }
                r
            } else {
                None
            };
            if let Some(t) = scan {
                if let Some(tr) = t {
                    last_track = Some(tr);
                    last_playing = true;
                } else {
                    // Tray-minimised Spotify has no track window: judge by whether it makes sound.
                    last_playing = spotify_audible();
                }
                // A paused Spotify names no track, but it still gets a card with a play button.
                {
                    let known = last_track.is_some();
                    let (title, artist) = shown_track(last_track.as_ref());
                    let key = format!("{artist}\u{1}{title}");
                    if key != fb_key {
                        fb_key = key.clone();
                        fb_have = false;
                        fb_gen += 1;
                        fb_pos = 0.0;
                        fb_tries = 0;
                        fb_retry = Instant::now();
                    }
                    let (art, dur) = match fb_art.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                        Some((k, b, d)) if *k == fb_key => (Some(b.clone()), *d),
                        _ => (None, 0.0),
                    };
                    // A failed lookup (network blip, no match) is retried every 4 s, up to 8 times.
                    if known && art.is_none() && fb_tries < 8 && Instant::now() >= fb_retry && !fb_busy.swap(true, Ordering::AcqRel) {
                        fb_tries += 1;
                        fb_retry = Instant::now() + Duration::from_secs(4);
                        let (slot, busy, key, q) = (fb_art.clone(), fb_busy.clone(), fb_key.clone(), format!("{artist} {title}"));
                        std::thread::spawn(move || {
                            if let Some((bytes, dur)) = fetch_cover(&q) {
                                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, Arc::new(bytes), dur));
                            }
                            busy.store(false, Ordering::Release);
                        });
                    }
                    if fb_prev_playing {
                        fb_pos += fb_tick.elapsed().as_secs_f64();
                    }
                    fb_tick = Instant::now();
                    fb_prev_playing = last_playing;
                    if art.is_some() && !fb_have {
                        fb_have = true;
                        fb_gen += 1;
                    }
                    fresh.push(Media { id: FALLBACK.into(), title, artist, playing: last_playing, pos: fb_pos.min(if dur > 0.0 { dur } else { f64::MAX }), dur, at: Instant::now(), art, art_gen: fb_gen });
                }
            }
        }
        // Playing first; when nothing plays, the source that played last stays on top.
        fresh.sort_by_key(|m| (!m.playing, m.id != last_primary));
        if let Some(m) = fresh.first().filter(|m| m.playing) {
            last_primary.clone_from(&m.id);
        }
        let changed = {
            let mut m = state.lock().unwrap_or_else(|e| e.into_inner());
            let same = m.len() == fresh.len() && m.iter().zip(&fresh).all(|(a, b)| a.same(b));
            if !same {
                *m = fresh;
            }
            !same
        };
        if changed || cmd_was_some {
            notify();
        }
    }
}

/// Looks a cover up on the iTunes Search API (no key) with the system curl. Only the track text
/// leaves the machine. Blocking: call from a helper thread.
fn fetch_cover(query: &str) -> Option<(Vec<u8>, f64)> {
    use std::os::windows::process::CommandExt;
    let run = |args: &[&str]| -> Option<Vec<u8>> {
        let out = std::process::Command::new("curl.exe").args(args).creation_flags(0x0800_0000).output().ok()?;
        (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
    };
    let term = format!("term={query}");
    let json = run(&["-s", "-m", "8", "-G", "https://itunes.apple.com/search", "--data-urlencode", &term, "-d", "entity=song", "-d", "limit=1"])?;
    let json = String::from_utf8_lossy(&json);
    let dur = json
        .find("\"trackTimeMillis\":")
        .and_then(|i| json[i + 18..].trim_start().split(|c: char| !c.is_ascii_digit()).next()?.parse::<f64>().ok())
        .unwrap_or(0.0)
        / 1000.0;
    let at = json.find("\"artworkUrl100\"")? + "\"artworkUrl100\"".len();
    let rest = &json[at..];
    let start = rest.find('"')? + 1;
    let end = start + rest[start..].find('"')?;
    let url = rest[start..end].replace("100x100", "600x600");
    if !url.starts_with("https://") {
        return None;
    }
    let bytes = run(&["-s", "-m", "10", &url])?;
    // An error page is not a cover: only JPEG/PNG count, anything else is retried.
    if !(bytes.starts_with(&[0xFF, 0xD8]) || bytes.starts_with(&[0x89, b'P', b'N', b'G'])) {
        return None;
    }
    crate::info!("island media: cover fetched ({} bytes)", bytes.len());
    Some((bytes, dur))
}

/// Readable app name for a session id (AUMID or exe path). Browsers registered under a random
/// id (e.g. "2PXGTUECDQ...") show as "Browser".
pub fn app_name(id: &str) -> String {
    let l = id.to_ascii_lowercase();
    for (k, n) in [("spotify", "Spotify"), ("brave", "Brave"), ("chrome", "Chrome"), ("msedge", "Edge"), ("firefox", "Firefox"), ("opera", "Opera"), ("vivaldi", "Vivaldi"), ("zunemusic", "Media Player"), ("vlc", "VLC"), ("discord", "Discord")] {
        if l.contains(k) {
            return n.into();
        }
    }
    let last = id.rsplit(['!', '\\', '.']).find(|p| !p.is_empty() && !p.eq_ignore_ascii_case("exe")).unwrap_or("");
    let random = last.len() >= 16 && last.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    if last.is_empty() {
        "Media".into()
    } else if random {
        "Browser".into()
    } else {
        last.into()
    }
}

/// Minimum gap between rebuilding the session manager while no app has a media session.
const MANAGER_REBUILD: Duration = Duration::from_secs(3);
/// Windows' media service can stop answering; a question this old is given up on.
const FAILING_REBUILD: Duration = Duration::from_secs(60);
const ANSWER_WITHIN: Duration = Duration::from_secs(30);

/// The system's list of players, asked for without ever waiting on it.
#[derive(Default)]
struct Sessions {
    manager: Option<Manager>,
    question: Option<IAsyncOperation<Manager>>,
    asked: Option<Instant>,
    failing: bool,
}

impl Sessions {
    fn ask(&mut self) {
        if self.question.is_some() || self.asked.is_some_and(|at| !ask_due(at.elapsed(), self.failing)) {
            return;
        }
        self.asked = Some(Instant::now());
        match Manager::RequestAsync() {
            Ok(question) => self.question = Some(question),
            Err(e) => self.failed(&e),
        }
    }

    fn take_answer(&mut self) {
        let Some(question) = &self.question else { return };
        match question.Status() {
            Ok(AsyncStatus::Started) if self.asked.is_some_and(|at| at.elapsed() < ANSWER_WITHIN) => return,
            // GetResults also carries the error of a question that failed.
            Ok(_) => match question.GetResults() {
                Ok(manager) => {
                    self.manager = Some(manager);
                    self.failing = false;
                }
                Err(e) => self.failed(&e),
            },
            Err(e) => self.failed(&e),
        }
        self.question = None;
    }

    /// Said once, not at every try.
    fn failed(&mut self, e: &windows::core::Error) {
        if !self.failing {
            crate::warn!("island media: Windows did not give its media sessions: {e}");
            self.failing = true;
        }
    }
}
/// Gap between full-window scans while Spotify is not running.
const SPOTIFY_RESCAN: Duration = Duration::from_secs(5);

fn rebuild_due(since_last: Duration) -> bool {
    since_last >= MANAGER_REBUILD
}

/// Every try against a broken service holds a system thread for seconds, so it is asked far less often.
fn ask_due(since_last: Duration, failing: bool) -> bool {
    if failing { since_last >= FAILING_REBUILD } else { rebuild_due(since_last) }
}

/// A known Spotify process is cheap to check every poll; hunting for it walks every window.
fn scan_due(pid: u32, now: Instant, next: Instant) -> bool {
    pid != 0 || now >= next
}

/// What the Spotify stand-in names: the last track its window showed, else just the app.
fn shown_track(last: Option<&(String, String)>) -> (String, String) {
    last.cloned().unwrap_or_else(|| ("Spotify".into(), "Press play to see the track".into()))
}

/// What the empty Now Playing panel says, as (heading, hint).
pub fn empty_text(broken: bool) -> (&'static str, &'static str) {
    if broken {
        ("Windows media service is not responding", "Restart your PC to bring your players back")
    } else {
        ("Nothing playing", "Play music or video in any app or browser")
    }
}

/// Id of the stand-in session used when Windows lists no media session but Spotify is running.
const FALLBACK: &str = "spotify:window";

/// Spotify's window title is "Artist - Song" while playing and "Spotify ..." otherwise.
/// Returns (title, artist) when playing, Some(None) when Spotify runs but is idle, None when it does not run.
/// `pid` caches Spotify's process so later ticks skip opening every window's process.
fn spotify_title(pid: &mut u32) -> Option<Option<(String, String)>> {
    if *pid != 0 {
        if let r @ Some(_) = scan_impl(*pid, &mut 0) {
            return r;
        }
    }
    *pid = 0;
    scan_impl(0, pid)
}

/// `want` != 0: only windows of that process. Otherwise matches by exe name and stores the pid in `found_pid`.
fn scan_impl(want: u32, found_pid: &mut u32) -> Option<Option<(String, String)>> {
    use windows::Win32::Foundation::{CloseHandle, BOOL, TRUE};
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId};
    struct Acc {
        want: u32,
        pid: u32,
        running: bool,
        found: Option<String>,
    }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let acc = &mut *(lp.0 as *mut Acc);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if acc.want != 0 {
            if pid != acc.want {
                return TRUE;
            }
        } else {
            // Cheap title check first: Spotify's top windows always have a title.
            if GetWindowTextLengthW(h) == 0 {
                return TRUE;
            }
            let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return TRUE };
            let mut buf = [0u16; 520];
            let mut n = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
            let _ = CloseHandle(p);
            if !ok || !String::from_utf16_lossy(&buf[..n as usize]).to_ascii_lowercase().ends_with("\\spotify.exe") {
                return TRUE;
            }
        }
        let mut t = [0u16; 512];
        let len = GetWindowTextW(h, &mut t).max(0) as usize;
        let title = String::from_utf16_lossy(&t[..len]);
        if !title.is_empty() {
            acc.running = true;
            acc.pid = pid;
            if title.contains(" - ") && acc.found.is_none() {
                acc.found = Some(title);
            }
        }
        TRUE
    }
    let mut acc = Acc { want, pid: 0, running: false, found: None };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut acc as *mut Acc as isize));
    }
    if !acc.running {
        return None;
    }
    *found_pid = acc.pid;
    Some(acc.found.and_then(|t| t.split_once(" - ").map(|(a, s)| (s.trim().to_string(), a.trim().to_string()))))
}

/// True when a spotify.exe audio session is active and has a non-silent peak.
fn spotify_audible() -> bool {
    use windows::core::Interface;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{eMultimedia, eRender, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let run = || -> windows::core::Result<bool> {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
            let list = mgr.GetSessionEnumerator()?;
            for i in 0..list.GetCount()? {
                let ctl = list.GetSession(i)?;
                if ctl.GetState()? != AudioSessionStateActive {
                    continue;
                }
                let pid = ctl.cast::<IAudioSessionControl2>()?.GetProcessId()?;
                let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { continue };
                let mut buf = [0u16; 520];
                let mut n = buf.len() as u32;
                let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
                let _ = CloseHandle(p);
                if ok && String::from_utf16_lossy(&buf[..n as usize]).to_ascii_lowercase().ends_with("\\spotify.exe") && ctl.cast::<IAudioMeterInformation>()?.GetPeakValue()? > 0.0005 {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        run().unwrap_or(false)
    }
}

/// MediaKey measure commands (`PlayPause`, `NextTrack`, `VolumeUp`, ...): sends the matching key.
pub fn send_media_key(cmd: &str) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP};
    let vk = match cmd.to_ascii_lowercase().as_str() {
        "playpause" => VK_MEDIA_PLAY_PAUSE,
        "nexttrack" => VK_MEDIA_NEXT_TRACK,
        "prevtrack" | "previoustrack" => VK_MEDIA_PREV_TRACK,
        "stop" => VK_MEDIA_STOP,
        "volumeup" => VK_VOLUME_UP,
        "volumedown" => VK_VOLUME_DOWN,
        "mute" => VK_VOLUME_MUTE,
        _ => return,
    };
    unsafe {
        keybd_event(vk.0 as u8, 0, Default::default(), 0);
        keybd_event(vk.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// Global media key: Spotify (and most players) react to it even without a Windows media session.
fn media_key(c: &Cmd) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK};
    let vk = match c {
        Cmd::Toggle(_) => VK_MEDIA_PLAY_PAUSE,
        Cmd::Next(_) => VK_MEDIA_NEXT_TRACK,
        Cmd::Prev(_) => VK_MEDIA_PREV_TRACK,
        _ => return,
    };
    unsafe {
        keybd_event(vk.0 as u8, 0, Default::default(), 0);
        keybd_event(vk.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

fn control(s: &Session, c: Cmd) -> windows::core::Result<bool> {
    match c {
        // Explicit play/pause: many apps ignore the toggle command.
        Cmd::Toggle(_) => {
            let playing = s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).map(|p| p == Status::Playing).unwrap_or(false);
            if playing { s.TryPauseAsync() } else { s.TryPlayAsync() }.and_then(|o| o.get())
        }
        Cmd::Next(_) => s.TrySkipNextAsync().and_then(|o| o.get()),
        Cmd::Prev(_) => s.TrySkipPreviousAsync().and_then(|o| o.get()),
        Cmd::Seek(_, secs) => {
            let start = s.GetTimelineProperties().and_then(|t| t.StartTime()).map(|d| d.Duration).unwrap_or(0);
            s.TryChangePlaybackPositionAsync(start + (secs * 1e7) as i64).and_then(|o| o.get())
        }
        _ => Ok(false),
    }
}

fn list(m: &Manager) -> Vec<(String, Session)> {
    let mut out = Vec::new();
    if let Ok(l) = m.GetSessions() {
        for s in l {
            let id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
            out.push((id, s));
        }
    }
    out
}

/// Reads one session; None when it has no title/artist (nothing to show).
fn read(s: &Session, slot: &mut Slot) -> Option<Media> {
    let props = s.TryGetMediaPropertiesAsync().ok()?.get().ok()?;
    let mut title = props.Title().map(|t| t.to_string()).unwrap_or_default();
    let artist = props.Artist().map(|a| a.to_string()).unwrap_or_default();
    if title.is_empty() && artist.is_empty() {
        // Still show the app so the panel binds to it and its controls work.
        title = app_name(&slot.id);
    }
    let playing = s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).map(|p| p == Status::Playing).unwrap_or(false);
    let (mut pos, mut dur) = (0.0, 0.0);
    if let Ok(t) = s.GetTimelineProperties() {
        let start = t.StartTime().map(|d| d.Duration).unwrap_or(0);
        let end = t.EndTime().map(|d| d.Duration).unwrap_or(0);
        pos = (t.Position().map(|d| d.Duration).unwrap_or(0) - start) as f64 / 1e7;
        dur = (end - start) as f64 / 1e7;
        if playing {
            // SMTC only refreshes the position on events; add the time since it did.
            if let Ok(u) = t.LastUpdatedTime() {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
                let last = u.UniversalTime as f64 / 1e7 - 11_644_473_600.0;
                if now > last && now - last < 86_400.0 {
                    pos += now - last;
                }
            }
        }
    }
    // Art often shows up after the title; retry a few times while it is missing.
    let key = format!("{title}\u{1}{artist}");
    let new_track = slot.key != key;
    // Quick retries first, then every 3 s for about a minute (Spotify can post the cover late).
    let due = slot.art.is_none() && slot.tries < 30 && slot.tried_at.map_or(true, |t| slot.tries < 6 || t.elapsed() >= Duration::from_secs(3));
    if new_track || due {
        if new_track {
            // Never keep the previous track's cover while the new one loads.
            slot.key = key;
            slot.tries = 0;
            slot.lookups = 0;
            slot.prev = slot.art.take();
            slot.gen = slot.gen.wrapping_add(1);
        }
        slot.tried_at = Some(Instant::now());
        // The same bytes as the last track's cover are probably stale; accept them (same album) only after a few tries.
        let art = thumbnail(&props).map(Arc::new).filter(|a| slot.tries >= 3 || slot.prev.as_ref() != Some(a));
        slot.tries += 1;
        if art.is_some() {
            slot.art = art;
            slot.gen = slot.gen.wrapping_add(1);
        }
    }
    if slot.art.is_none() && !artist.is_empty() {
        let hit = slot.found.lock().unwrap_or_else(|e| e.into_inner()).take();
        match hit {
            Some((k, bytes)) if k == slot.key => {
                slot.art = Some(bytes);
                slot.gen = slot.gen.wrapping_add(1);
            }
            // Cover for a track that is already gone: drop it.
            Some(_) => {}
            None if slot.tries >= 6 && slot.lookups < 3 && !slot.busy.swap(true, Ordering::AcqRel) => {
                slot.lookups += 1;
                let (found, busy, key) = (slot.found.clone(), slot.busy.clone(), slot.key.clone());
                // YouTube Music style channel names: "Artist - Topic".
                let q = format!("{} {}", artist.trim_end_matches(" - Topic"), title);
                std::thread::spawn(move || {
                    if let Some((bytes, _)) = fetch_cover(&q) {
                        *found.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, Arc::new(bytes)));
                    }
                    busy.store(false, Ordering::Release);
                });
            }
            None => {}
        }
    }
    Some(Media { id: slot.id.clone(), title, artist, playing, pos, dur, at: Instant::now(), art: slot.art.clone(), art_gen: slot.gen })
}

fn thumbnail(props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties) -> Option<Vec<u8>> {
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()? as usize;
    if size == 0 || size > 8 << 20 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    let n = (reader.LoadAsync(size as u32).ok()?.get().ok()? as usize).min(size);
    if n == 0 {
        return None;
    }
    let mut buf = vec![0u8; n];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_media_service_is_asked_less_often() {
        assert!(super::ask_due(super::MANAGER_REBUILD, false));
        assert!(!super::ask_due(super::MANAGER_REBUILD, true));
        assert!(super::ask_due(super::FAILING_REBUILD, true));
    }

    #[test]
    fn a_broken_media_service_is_not_reported_as_silence() {
        assert_eq!(super::empty_text(false).0, "Nothing playing");
        assert!(super::empty_text(true).0.contains("not responding"));
    }

    #[test]
    fn a_paused_spotify_with_no_known_track_still_gets_a_card() {
        assert_eq!(shown_track(None).0, "Spotify");
        let last = ("Song".to_string(), "Artist".to_string());
        assert_eq!(shown_track(Some(&last)), last);
    }

    #[test]
    fn manager_is_rebuilt_at_most_every_few_seconds() {
        assert!(!rebuild_due(Duration::from_millis(500)));
        assert!(rebuild_due(MANAGER_REBUILD));
    }

    #[test]
    fn spotify_hunt_is_throttled_but_known_pid_is_not() {
        let now = Instant::now();
        let later = now + Duration::from_secs(5);
        assert!(!scan_due(0, now, later));
        assert!(scan_due(0, later, later));
        assert!(scan_due(4242, now, later));
    }
}
