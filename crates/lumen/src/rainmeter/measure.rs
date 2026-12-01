//! Numeric Rainmeter measures (Calc, CPU, memory, swap, disk, uptime) and the way Rainmeter
//! turns their numbers into text (NumOfDecimals, Percentual, AutoScale, Scale).

use std::time::{Duration, Instant};

/// How a measure's number is shown as text (`Measure::GetFormattedValue`).
#[derive(Debug, Clone, PartialEq)]
pub struct Fmt {
    pub decimals: i32,
    pub percentual: bool,
    /// AutoScale: `Some(1024.0)` or `Some(1000.0)`.
    pub auto_scale: Option<f64>,
    pub scale: f64,
}

impl Default for Fmt {
    fn default() -> Self {
        Self { decimals: 0, percentual: false, auto_scale: None, scale: 1.0 }
    }
}

impl Fmt {
    /// `autoscale` is the raw option value: 0 off, 1 = 1024 base, 2 = 1000 base (others as 1).
    pub fn new(decimals: i32, percentual: bool, autoscale: i32, scale: f64) -> Self {
        let auto_scale = match autoscale {
            0 => None,
            2 | 4 => Some(1000.0),
            _ => Some(1024.0),
        };
        Self { decimals, percentual, auto_scale, scale: if scale == 0.0 { 1.0 } else { scale } }
    }

    pub fn text(&self, value: f64, relative: f64) -> String {
        if self.percentual {
            return fixed(100.0 * relative, self.decimals.max(0));
        }
        if let Some(base) = self.auto_scale {
            return scaled(value, base, self.decimals);
        }
        let v = value / self.scale;
        if self.decimals == -1 {
            let s = format!("{v:.5}");
            let s = s.trim_end_matches('0').trim_end_matches('.');
            return if s.is_empty() || s == "-" { "0".into() } else { s.to_string() };
        }
        fixed(v, self.decimals)
    }
}

fn fixed(v: f64, decimals: i32) -> String {
    format!("{:.*}", decimals.clamp(0, 15) as usize, v)
}

/// `GetScaledValue`: 1 536 -> "1.5 k" style, with the suffix after a space.
fn scaled(value: f64, base: f64, decimals: i32) -> String {
    const SUFFIX: [&str; 5] = ["", " k", " M", " G", " T"];
    let neg = value < 0.0;
    let mut v = value.abs();
    let mut i = 0;
    while v >= base && i < SUFFIX.len() - 1 {
        v /= base;
        i += 1;
    }
    let body = if decimals == -1 {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        fixed(v, decimals)
    };
    format!("{}{}{}", if neg { "-" } else { "" }, body, SUFFIX[i])
}

/// Uptime `Format`: FormatMessage tokens `%1`..`%4` (sec, min, hours, days) with `!i!` / `!02i!`.
pub fn uptime_text(format: &str, total_secs: u64, add_days_to_hours: bool) -> String {
    let hours = if add_days_to_hours { total_secs / 3600 } else { (total_secs / 3600) % 24 };
    let parts = [total_secs % 60, (total_secs / 60) % 60, hours, total_secs / 86400];
    let b: Vec<char> = format.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == '%' && i + 1 < b.len() && b[i + 1].is_ascii_digit() && b[i + 1] != '0' {
            let n = (b[i + 1] as usize) - ('1' as usize);
            i += 2;
            let mut spec = String::new();
            if i < b.len() && b[i] == '!' {
                if let Some(end) = b[i + 1..].iter().position(|&c| c == '!') {
                    spec = b[i + 1..i + 1 + end].iter().collect();
                    i += end + 2;
                }
            }
            let v = parts.get(n).copied().unwrap_or(0);
            let digits: String = spec.chars().filter(char::is_ascii_digit).collect();
            let width = digits.parse::<usize>().unwrap_or(0);
            if spec.starts_with('0') {
                out.push_str(&format!("{v:0width$}"));
            } else {
                out.push_str(&format!("{v:width$}"));
            }
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// One reading of the machine, refreshed at most once a second (CPU needs two samples).
#[derive(Debug, Clone, Copy, Default)]
pub struct Sys {
    pub cpu: f64,
    pub phys_used: f64,
    pub phys_total: f64,
    pub swap_used: f64,
    pub swap_total: f64,
    pub uptime_secs: u64,
    /// Bytes per second received / sent over all non-loopback adapters.
    pub net_in: f64,
    pub net_out: f64,
}

pub struct Sampler {
    last: Option<Instant>,
    prev: (u64, u64),
    net_prev: Option<(u64, u64, Instant)>,
    pub sys: Sys,
}

impl Sampler {
    pub fn new() -> Self {
        Self { last: None, prev: (0, 0), net_prev: None, sys: Sys::default() }
    }

    pub fn refresh(&mut self) -> Sys {
        if self.last.is_some_and(|t| t.elapsed() < Duration::from_millis(900)) {
            return self.sys;
        }
        self.last = Some(Instant::now());
        // SAFETY: plain Win32 queries into local structs.
        unsafe {
            use windows::Win32::Foundation::FILETIME;
            use windows::Win32::System::SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX};
            use windows::Win32::System::Threading::GetSystemTimes;
            let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
            let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
            if GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)).is_ok() {
                // Kernel time includes idle time.
                let (idle, total) = (ft(i), ft(k) + ft(u));
                if self.prev.1 > 0 && total > self.prev.1 {
                    self.sys.cpu = (100.0 * (1.0 - idle.saturating_sub(self.prev.0) as f64 / (total - self.prev.1) as f64)).clamp(0.0, 100.0);
                }
                self.prev = (idle, total);
            }
            let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if GlobalMemoryStatusEx(&mut m).is_ok() {
                self.sys.phys_total = m.ullTotalPhys as f64;
                self.sys.phys_used = m.ullTotalPhys.saturating_sub(m.ullAvailPhys) as f64;
                // Page file includes physical memory; Rainmeter's swap is the part beyond it.
                let total = m.ullTotalPageFile.saturating_sub(m.ullTotalPhys);
                let avail = m.ullAvailPageFile.saturating_sub(m.ullAvailPhys);
                self.sys.swap_total = total as f64;
                self.sys.swap_used = total.saturating_sub(avail) as f64;
            }
            self.sys.uptime_secs = GetTickCount64() / 1000;
        }
        if let Some((rx, tx)) = net_octets() {
            let now = Instant::now();
            if let Some((prx, ptx, at)) = self.net_prev {
                let dt = now.duration_since(at).as_secs_f64().max(0.001);
                self.sys.net_in = rx.saturating_sub(prx) as f64 / dt;
                self.sys.net_out = tx.saturating_sub(ptx) as f64 / dt;
            }
            self.net_prev = Some((rx, tx, now));
        }
        self.sys
    }
}

/// Total (received, sent) octets over every non-loopback adapter.
fn net_octets() -> Option<(u64, u64)> {
    use windows::Win32::NetworkManagement::IpHelper::{GetIfTable, MIB_IFTABLE};
    const LOOPBACK: u32 = 24;
    let mut size = 0u32;
    // SAFETY: first call only reports the needed size; the second fills a buffer of that size.
    unsafe {
        let _ = GetIfTable(None, &mut size, false);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let table = buf.as_mut_ptr() as *mut MIB_IFTABLE;
        if GetIfTable(Some(table), &mut size, false) != 0 {
            return None;
        }
        let rows = std::slice::from_raw_parts((*table).table.as_ptr(), (*table).dwNumEntries as usize);
        Some(rows.iter().filter(|r| r.dwType != LOOPBACK).fold((0, 0), |(a, b), r| (a + r.dwInOctets as u64, b + r.dwOutOctets as u64)))
    }
}

/// Plugin=SysInfo text for types that need no network lookup.
pub fn sys_info(kind: &str) -> String {
    // `TYPE|SysInfoData`: the data picks a network adapter (a number, or Best = first up).
    let (kind, data) = kind.split_once('|').unwrap_or((kind, ""));
    let adapter = |f: fn(&Adapter) -> String| adapters().get(data.trim().parse::<usize>().unwrap_or(0)).map(f).unwrap_or_default();
    match kind.trim().to_ascii_uppercase().as_str() {
        "IP_ADDRESS" => adapter(|a| a.ip.clone()),
        "NET_MASK" => adapter(|a| a.mask.clone()),
        "GATEWAY_ADDRESS" => adapter(|a| a.gateway.clone()),
        "DNS_SERVER" => adapter(|a| a.dns.clone()),
        "ADAPTER_DESCRIPTION" => adapter(|a| a.desc.clone()),
        "HOST_NAME" => std::env::var("COMPUTERNAME").unwrap_or_default(),
        "COMPUTER_NAME" => std::env::var("COMPUTERNAME").unwrap_or_default(),
        "USER_NAME" => std::env::var("USERNAME").unwrap_or_default(),
        "OS_BITS" => if cfg!(target_pointer_width = "64") { "64" } else { "32" }.into(),
        "OS_VERSION" => "Windows".into(),
        "NUM_MONITORS" => {
            use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS};
            // SAFETY: plain metric query.
            unsafe { GetSystemMetrics(SM_CMONITORS) }.to_string()
        }
        _ => String::new(),
    }
}

/// An up, non-loopback IPv4 network adapter.
pub struct Adapter {
    pub desc: String,
    pub ip: String,
    pub mask: String,
    pub gateway: String,
    pub dns: String,
}

fn v4(sa: *const windows::Win32::Networking::WinSock::SOCKADDR) -> Option<[u8; 4]> {
    // SAFETY: sa comes from an adapter list entry and is non-null when checked.
    let sa = unsafe { sa.as_ref()? };
    (sa.sa_family.0 == 2).then(|| [sa.sa_data[2] as u8, sa.sa_data[3] as u8, sa.sa_data[4] as u8, sa.sa_data[5] as u8])
}

fn dotted(b: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
}

/// Up IPv4 adapters, loopback excluded; index 0 is the one SysInfoData=Best picks.
pub fn adapters() -> Vec<Adapter> {
    use windows::Win32::NetworkManagement::IpHelper::{GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, IP_ADAPTER_ADDRESSES_LH};
    let mut size = 0u32;
    // SAFETY: first call only reports the needed buffer size.
    unsafe { GetAdaptersAddresses(2, GAA_FLAG_INCLUDE_GATEWAYS, None, None, &mut size) };
    if size == 0 {
        return Vec::new();
    }
    // u64 backing keeps the buffer 8-byte aligned for the adapter structs.
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let head = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: buf is at least `size` bytes; every pointer read below lives inside it.
    if unsafe { GetAdaptersAddresses(2, GAA_FLAG_INCLUDE_GATEWAYS, None, Some(head), &mut size) } != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cur = head;
    // SAFETY: the list is a NULL-terminated chain inside buf.
    unsafe {
        while let Some(a) = cur.as_ref() {
            cur = a.Next;
            if a.OperStatus.0 != 1 || a.IfType == 24 {
                continue;
            }
            let Some(u) = a.FirstUnicastAddress.as_ref() else { continue };
            let Some(ip) = v4(u.Address.lpSockaddr) else { continue };
            let bits = u32::from(u.OnLinkPrefixLength.min(32));
            let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
            out.push(Adapter {
                desc: a.Description.to_string().unwrap_or_default(),
                ip: dotted(ip),
                mask: dotted(mask.to_be_bytes()),
                gateway: a.FirstGatewayAddress.as_ref().and_then(|g| v4(g.Address.lpSockaddr)).map(dotted).unwrap_or_default(),
                dns: a.FirstDnsServerAddress.as_ref().and_then(|d| v4(d.Address.lpSockaddr)).map(dotted).unwrap_or_default(),
            });
        }
    }
    out
}

/// (free, total) bytes of a drive such as `C:`.
pub fn disk_space(drive: &str) -> Option<(f64, f64)> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut root: Vec<u16> = drive.trim().trim_end_matches(['\\', '/']).encode_utf16().collect();
    root.extend("\\".encode_utf16());
    root.push(0);
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: root is NUL-terminated and outlives the call.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), Some(&mut free), Some(&mut total), None).ok()? };
    Some((free as f64, total as f64))
}

/// What the system media session (any player) is playing right now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    pub artist: String,
    pub title: String,
    pub album: String,
    /// 0 stopped, 1 playing, 2 paused.
    pub state: u8,
    pub pos: f64,
    pub dur: f64,
}

impl Track {
    /// Value of a NowPlaying `PlayerType`; the text types are empty for the number types.
    pub fn text(&self, kind: &str) -> String {
        match kind.to_ascii_uppercase().as_str() {
            "ARTIST" => self.artist.clone(),
            "TITLE" => self.title.clone(),
            "ALBUM" => self.album.clone(),
            _ => String::new(),
        }
    }

    /// Number types: (value, max). `None` for text types.
    pub fn number(&self, kind: &str) -> Option<(f64, f64)> {
        match kind.to_ascii_uppercase().as_str() {
            "DURATION" => Some((self.dur, 1.0)),
            "POSITION" => Some((self.pos, self.dur.max(1.0))),
            "PROGRESS" => Some((if self.dur > 0.0 { 100.0 * self.pos / self.dur } else { 0.0 }, 100.0)),
            "STATE" => Some((self.state as f64, 2.0)),
            _ => None,
        }
    }
}

pub fn is_now_playing_number(kind: &str) -> bool {
    Track::default().number(kind).is_some()
}

static TRACK: std::sync::Mutex<Option<Track>> = std::sync::Mutex::new(None);
static TRACK_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TRACK_THREAD: std::sync::Once = std::sync::Once::new();

fn clock_secs() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs()
}

/// Latest track. A background thread polls once a second while a skin keeps asking, and
/// goes quiet (10 s) when nobody does, so a skin without NowPlaying costs nothing.
pub fn now_playing() -> Track {
    TRACK_ASKED.store(clock_secs() + 1, std::sync::atomic::Ordering::Relaxed);
    TRACK_THREAD.call_once(|| {
        let _ = std::thread::Builder::new().name("now-playing".into()).spawn(|| loop {
            let t = query_track();
            *TRACK.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
            let idle = clock_secs() > TRACK_ASKED.load(std::sync::atomic::Ordering::Relaxed) + 10;
            std::thread::sleep(Duration::from_secs(if idle { 10 } else { 1 }));
        });
    });
    TRACK.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

fn query_track() -> Track {
    use windows::Media::Control::{GlobalSystemMediaTransportControlsSessionManager as Manager, GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status};
    let go = || -> windows::core::Result<Track> {
        let session = Manager::RequestAsync()?.get()?.GetCurrentSession()?;
        let props = session.TryGetMediaPropertiesAsync()?.get()?;
        let line = session.GetTimelineProperties()?;
        let secs = |t: windows::Foundation::TimeSpan| t.Duration as f64 / 1e7;
        let state = match session.GetPlaybackInfo()?.PlaybackStatus()? {
            Status::Playing => 1,
            Status::Paused => 2,
            _ => 0,
        };
        Ok(Track {
            artist: props.Artist()?.to_string(),
            title: props.Title()?.to_string(),
            album: props.AlbumTitle()?.to_string(),
            state,
            pos: secs(line.Position()?),
            dur: (secs(line.EndTime()?) - secs(line.StartTime()?)).max(0.0),
        })
    };
    go().unwrap_or_default()
}

/// Splits an http(s) URL into (secure, host, port, path). Anything else is refused.
pub fn split_url(url: &str) -> Option<(bool, String, u16, String)> {
    let url = url.trim();
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else {
        (false, url.strip_prefix("http://")?)
    };
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) if rest.as_bytes()[i] == b'/' => (&rest[..i], rest[i..].to_string()),
        Some(i) => (&rest[..i], format!("/{}", &rest[i..])),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return None;
    }
    Some((secure, host.to_string(), port, path))
}

/// What a WebParser measure reads out of a page: capture group `index` of the first match
/// (0, or no pattern, is the whole page).
pub fn web_extract(body: &str, pattern: Option<&regex::Regex>, index: usize) -> String {
    match pattern {
        Some(re) if index > 0 => re
            .captures(body)
            .and_then(|c| c.get(index))
            .map(|m| m.as_str().to_string())
            .unwrap_or_default(),
        _ => body.to_string(),
    }
}

const WEB_LIMIT: usize = 2 << 20;

fn http_get(url: &str) -> Option<String> {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;
    let (secure, host, port, path) = split_url(url)?;
    // SAFETY: plain WinHTTP calls; every handle is closed before returning.
    unsafe {
        let session = WinHttpOpen(w!("Lumen"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() {
            return None;
        }
        let _ = WinHttpSetTimeouts(session, 5000, 5000, 10000, 10000);
        let mut body = None;
        let conn = WinHttpConnect(session, &HSTRING::from(host.as_str()), port, 0);
        if !conn.is_null() {
            let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
            let req = WinHttpOpenRequest(conn, w!("GET"), &HSTRING::from(path.as_str()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags);
            if !req.is_null() {
                if WinHttpSendRequest(req, None, None, 0, 0, 0).is_ok() && WinHttpReceiveResponse(req, std::ptr::null_mut()).is_ok() {
                    let mut data = Vec::new();
                    let mut buf = [0u8; 8192];
                    loop {
                        let mut got = 0u32;
                        if WinHttpReadData(req, buf.as_mut_ptr().cast(), buf.len() as u32, &mut got).is_err() || got == 0 {
                            break;
                        }
                        data.extend_from_slice(&buf[..got as usize]);
                        if data.len() > WEB_LIMIT {
                            break;
                        }
                    }
                    body = Some(String::from_utf8_lossy(&data).into_owned());
                }
                let _ = WinHttpCloseHandle(req);
            }
            let _ = WinHttpCloseHandle(conn);
        }
        let _ = WinHttpCloseHandle(session);
        body
    }
}

static WEB_ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// The global switch for skins that download pages.
pub fn allow_web(on: bool) {
    WEB_ALLOWED.store(on, std::sync::atomic::Ordering::Relaxed);
}

struct Page {
    body: Option<String>,
    fetched: Option<Instant>,
    busy: bool,
}

static PAGES: std::sync::Mutex<Option<std::collections::HashMap<String, Page>>> = std::sync::Mutex::new(None);

/// The last downloaded page for `url`. The first call (and each time `every` seconds have
/// passed) starts a background download, so a slow server never stalls a skin.
pub fn web_page(url: &str, every: u64) -> Option<String> {
    if !WEB_ALLOWED.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let page = pages.get_or_insert_with(Default::default).entry(url.to_string()).or_insert(Page { body: None, fetched: None, busy: false });
    let stale = page.fetched.map_or(true, |t| t.elapsed().as_secs() >= every);
    if stale && !page.busy {
        page.busy = true;
        let url = url.to_string();
        let _ = std::thread::Builder::new().name("web-parser".into()).spawn(move || {
            let got = http_get(&url);
            let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = pages.as_mut().and_then(|m| m.get_mut(&url)) {
                if got.is_some() {
                    p.body = got;
                }
                p.fetched = Some(Instant::now());
                p.busy = false;
            }
        });
    }
    page.body.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_values_round_to_decimals() {
        assert_eq!(Fmt::default().text(42.6, 0.0), "43");
        assert_eq!(Fmt::new(2, false, 0, 1.0).text(1.005, 0.0), "1.00");
        assert_eq!(Fmt::new(0, false, 0, 1024.0).text(2048.0, 0.0), "2");
    }

    #[test]
    fn minus_one_decimals_trims_zeros() {
        let f = Fmt::new(-1, false, 0, 1.0);
        assert_eq!(f.text(3.0, 0.0), "3");
        assert_eq!(f.text(2.5, 0.0), "2.5");
    }

    #[test]
    fn percentual_uses_relative_value() {
        assert_eq!(Fmt::new(0, true, 0, 1.0).text(5.0, 0.256), "26");
    }

    #[test]
    fn autoscale_picks_suffix() {
        let f = Fmt::new(1, false, 1, 1.0);
        assert_eq!(f.text(512.0, 0.0), "512.0");
        assert_eq!(f.text(1536.0, 0.0), "1.5 k");
        assert_eq!(f.text(3.0 * 1024.0 * 1024.0 * 1024.0, 0.0), "3.0 G");
        assert_eq!(Fmt::new(1, false, 2, 1.0).text(2500.0, 0.0), "2.5 k");
    }

    #[test]
    fn uptime_format_tokens() {
        let secs = 2 * 86400 + 3 * 3600 + 7 * 60 + 9;
        assert_eq!(uptime_text("%4!i!d %3!i!:%2!02i!", secs, false), "2d 3:07");
        assert_eq!(uptime_text("%3!i!:%2!02i!:%1!02i!", secs, true), "51:07:09");
        assert_eq!(uptime_text("%3!i!:%2!02i!:%1!02i!", secs, false), "3:07:09");
    }

    #[test]
    fn web_switch_off_starts_no_download() {
        allow_web(false);
        let got = web_page("http://127.0.0.1:9/never", 30);
        allow_web(true);
        assert!(got.is_none());
        let started = PAGES.lock().unwrap().as_ref().is_some_and(|m| m.contains_key("http://127.0.0.1:9/never"));
        assert!(!started);
    }

    #[test]
    fn splits_urls_and_refuses_other_schemes() {
        assert_eq!(split_url("https://a.b/x?y=1"), Some((true, "a.b".into(), 443, "/x?y=1".into())));
        assert_eq!(split_url("http://a.b:8080"), Some((false, "a.b".into(), 8080, "/".into())));
        assert_eq!(split_url("http://a.b?q=1"), Some((false, "a.b".into(), 80, "/?q=1".into())));
        assert!(split_url("file:///c:/x").is_none() && split_url("ftp://a").is_none() && split_url("http://").is_none());
    }

    #[test]
    fn web_extract_picks_capture_groups() {
        let re = regex::Regex::new(r#"temp":(\d+).*?city":"(\w+)""#).unwrap();
        let page = r#"{"temp":21,"x":1,"city":"Oslo"}"#;
        assert_eq!(web_extract(page, Some(&re), 1), "21");
        assert_eq!(web_extract(page, Some(&re), 2), "Oslo");
        assert_eq!(web_extract(page, Some(&re), 3), "");
        assert_eq!(web_extract(page, Some(&re), 0), page);
        assert_eq!(web_extract(page, None, 1), page);
    }

    #[test]
    fn track_exposes_text_and_number_types() {
        let t = Track { artist: "A".into(), title: "T".into(), album: "L".into(), state: 1, pos: 30.0, dur: 120.0 };
        assert_eq!((t.text("artist"), t.text("TITLE"), t.text("Album")), ("A".into(), "T".into(), "L".into()));
        assert_eq!(t.number("PROGRESS"), Some((25.0, 100.0)));
        assert_eq!(t.number("state"), Some((1.0, 2.0)));
        assert!(t.number("ARTIST").is_none() && is_now_playing_number("Duration"));
    }

    #[test]
    fn sampler_reports_memory_and_uptime() {
        let s = Sampler::new().refresh();
        assert!(s.phys_total > 0.0 && s.phys_used <= s.phys_total);
        assert!(s.uptime_secs > 0);
    }

    #[test]
    fn disk_space_reads_system_drive() {
        let (free, total) = disk_space("C:").expect("C: exists");
        assert!(total > 0.0 && free <= total);
    }
}

#[cfg(test)]
mod net_tests {
    use super::*;

    #[test]
    fn adapter_fields_are_dotted_quads_and_sysinfo_routes() {
        let all = adapters();
        for a in &all {
            assert!(a.ip.parse::<std::net::Ipv4Addr>().is_ok());
            assert!(a.mask.parse::<std::net::Ipv4Addr>().is_ok());
        }
        assert_eq!(sys_info("IP_ADDRESS|Best"), all.first().map(|a| a.ip.clone()).unwrap_or_default());
        assert_eq!(sys_info("IP_ADDRESS|99"), "");
    }
}
