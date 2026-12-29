//! Volume mixer: master endpoint + per-app audio sessions, and per-monitor brightness
//! (DDC/CI for external screens, WMI for laptop panels). All calls need COM on the calling thread.

use std::sync::Mutex;

use windows::core::{w, Interface, BSTR, GUID, HRESULT, HSTRING, PCWSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT, S_OK};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, MonitorFromWindow, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eCapture, eCommunications, eConsole, eMultimedia, eRender, AudioSessionStateActive, EDataFlow, ERole, IAudioSessionControl2, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, DEVICE_STATE_ACTIVE};
use windows::Win32::System::Com::{CoCreateInstance, CoSetProxyBlanket, CoTaskMemFree, CLSCTX_ALL, CLSCTX_INPROC_SERVER, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, STGM_READ};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::System::Wmi::{IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE};

/// One app in the mixer. `key` is the lowercase exe stem; all its sessions move together.
#[derive(Clone, PartialEq)]
pub struct Chan {
    pub key: String,
    pub name: String,
    pub path: String,
    pub vol: f32,
    pub mute: bool,
}

unsafe fn device() -> Option<IMMDevice> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    en.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()
}

pub(crate) unsafe fn endpoint() -> Option<IAudioEndpointVolume> {
    device()?.Activate(CLSCTX_ALL, None).ok()
}

/// Master volume 0..1 and mute.
pub fn master() -> Option<(f32, bool)> {
    unsafe {
        let ep = endpoint()?;
        Some((ep.GetMasterVolumeLevelScalar().ok()?, ep.GetMute().ok()?.as_bool()))
    }
}

pub fn set_master(v: Option<f32>, mute: Option<bool>) {
    unsafe {
        let Some(ep) = endpoint() else { return };
        if let Some(v) = v {
            let _ = ep.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null());
        }
        if let Some(m) = mute {
            let _ = ep.SetMute(m, std::ptr::null());
        }
    }
}

/// The default microphones: the everyday one and the one calls use (often the same device).
unsafe fn mic_endpoints() -> Vec<IAudioEndpointVolume> {
    let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return Vec::new() };
    [eMultimedia, eCommunications].into_iter().filter_map(|role| en.GetDefaultAudioEndpoint(eCapture, role).ok()?.Activate(CLSCTX_ALL, None).ok()).collect()
}

/// Microphone level 0..1 and mute; None without a microphone. Muted only when every default mic is.
pub fn mic() -> Option<(f32, bool)> {
    unsafe {
        let eps = mic_endpoints();
        let v = eps.first()?.GetMasterVolumeLevelScalar().ok()?;
        Some((v, eps.iter().all(|ep| ep.GetMute().is_ok_and(|m| m.as_bool()))))
    }
}

/// Sets the default microphones for the whole system, so every app hears the change.
pub fn set_mic(v: Option<f32>, mute: Option<bool>) {
    unsafe {
        for ep in mic_endpoints() {
            if let Some(Err(e)) = v.map(|v| ep.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null())) {
                crate::warn!("island: could not set the microphone level: {e}");
            }
            if let Some(Err(e)) = mute.map(|m| ep.SetMute(m, std::ptr::null())) {
                crate::warn!("island: could not change the microphone mute: {e}");
            }
        }
    }
}

/// A connected speaker or microphone. `on` marks the one Windows uses now.
#[derive(Clone, PartialEq, Debug)]
pub struct Dev {
    pub id: String,
    pub name: String,
    pub on: bool,
}

/// PKEY_Device_FriendlyName: "Speakers (Realtek Audio)".
const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

/// "Speakers (Realtek(R) Audio)" as "Speakers · Realtek Audio".
fn pretty_dev(name: &str) -> String {
    let n = name.replace("(R)", "").replace("(TM)", "").replace("(r)", "").replace("(tm)", "");
    let n = n.trim();
    match n.strip_suffix(')').and_then(|s| s.split_once(" (")) {
        Some((a, b)) if !a.trim().is_empty() && !b.trim().is_empty() => format!("{} \u{b7} {}", a.trim(), b.trim()),
        _ => n.to_string(),
    }
}

unsafe fn dev_id(d: &IMMDevice) -> Option<String> {
    let p = d.GetId().ok()?;
    let id = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const _));
    id
}

unsafe fn devices(flow: EDataFlow) -> windows::core::Result<Vec<Dev>> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let now = en.GetDefaultAudioEndpoint(flow, eMultimedia).ok().and_then(|d| dev_id(&d));
    let list = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
    let mut out = Vec::new();
    for i in 0..list.GetCount()? {
        // A device unplugged halfway through the list is simply not in it.
        let Ok(d) = list.Item(i) else { continue };
        let Some(id) = dev_id(&d) else { continue };
        let name = d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&FRIENDLY_NAME)).ok().and_then(|v| BSTR::try_from(&v).ok());
        let name = name.map(|n| pretty_dev(&n.to_string())).filter(|n| !n.is_empty()).unwrap_or_else(|| "Unknown device".into());
        out.push(Dev { on: now.as_ref() == Some(&id), id, name });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

/// Connected speakers and headphones, by name.
pub fn outputs() -> Vec<Dev> {
    unsafe { devices(eRender) }.unwrap_or_else(|e| {
        crate::warn!("island: could not list the output devices: {e}");
        Vec::new()
    })
}

/// Connected microphones, by name.
pub fn inputs() -> Vec<Dev> {
    unsafe { devices(eCapture) }.unwrap_or_else(|e| {
        crate::warn!("island: could not list the input devices: {e}");
        Vec::new()
    })
}

/// CLSID of the policy object behind the Sound control panel. Windows has no public call for
/// choosing the default device; this interface is undocumented but unchanged since Windows 7.
const POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Only `set_default_endpoint` is called; the slots before it keep its vtable position (13).
#[windows::core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: windows::core::IUnknown {
    unsafe fn slot3(&self) -> HRESULT;
    unsafe fn slot4(&self) -> HRESULT;
    unsafe fn slot5(&self) -> HRESULT;
    unsafe fn slot6(&self) -> HRESULT;
    unsafe fn slot7(&self) -> HRESULT;
    unsafe fn slot8(&self) -> HRESULT;
    unsafe fn slot9(&self) -> HRESULT;
    unsafe fn slot10(&self) -> HRESULT;
    unsafe fn slot11(&self) -> HRESULT;
    unsafe fn slot12(&self) -> HRESULT;
    unsafe fn set_default_endpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
}

unsafe fn set_default_role(id: &str, role: ERole) -> windows::core::Result<()> {
    let cfg: IPolicyConfig = CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_ALL)?;
    let id = HSTRING::from(id);
    cfg.set_default_endpoint(PCWSTR(id.as_ptr()), role).ok()
}

/// Makes a speaker or microphone the Windows default, for calls too.
pub fn set_default(id: &str) {
    for role in [eConsole, eMultimedia, eCommunications] {
        if let Err(e) = unsafe { set_default_role(id, role) } {
            crate::warn!("island: could not change the default audio device: {e}");
        }
    }
}

/// Calls `f(pid, active, volume)` for every non-system app session.
unsafe fn each(mut f: impl FnMut(u32, bool, &ISimpleAudioVolume)) -> Option<()> {
    let mgr: IAudioSessionManager2 = device()?.Activate(CLSCTX_ALL, None).ok()?;
    let list = mgr.GetSessionEnumerator().ok()?;
    for i in 0..list.GetCount().ok()? {
        let Ok(s) = list.GetSession(i) else { continue };
        let active = s.GetState().ok() == Some(AudioSessionStateActive);
        let Ok(s2) = s.cast::<IAudioSessionControl2>() else { continue };
        if s2.IsSystemSoundsSession() == S_OK {
            continue;
        }
        let pid = s2.GetProcessId().unwrap_or(0);
        if pid == 0 {
            continue;
        }
        if let Ok(v) = s.cast::<ISimpleAudioVolume>() {
            f(pid, active, &v);
        }
    }
    Some(())
}

fn key_of(path: &str) -> String {
    std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn pretty(key: &str) -> String {
    let mut c = key.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Apps playing audio now, plus pinned apps that have a session (playing or not).
/// Pinned apps come first in pin order, the rest sorted by name.
pub fn apps(pins: &[String]) -> Vec<Chan> {
    let mut out: Vec<Chan> = Vec::new();
    let mut seen: Vec<(u32, String)> = Vec::new();
    unsafe {
        each(|pid, active, v| {
            let key = match seen.iter().find(|s| s.0 == pid) {
                Some(s) => s.1.clone(),
                None => {
                    let path = exe(pid).unwrap_or_default();
                    let k = key_of(&path);
                    seen.push((pid, k.clone()));
                    if !k.is_empty() && !out.iter().any(|c| c.key == k) && (active || pins.contains(&k)) {
                        out.push(Chan { name: pretty(&k), key: k.clone(), path, vol: v.GetMasterVolume().unwrap_or(1.0), mute: v.GetMute().map(|b| b.as_bool()).unwrap_or(false) });
                    }
                    return;
                }
            };
            // A later playing session of an already-seen process can still add it.
            if active && !key.is_empty() && !out.iter().any(|c| c.key == key) {
                let path = exe(pid).unwrap_or_default();
                out.push(Chan { name: pretty(&key), key, path, vol: v.GetMasterVolume().unwrap_or(1.0), mute: v.GetMute().map(|b| b.as_bool()).unwrap_or(false) });
            }
        });
    }
    let rank = |c: &Chan| pins.iter().position(|p| *p == c.key).unwrap_or(usize::MAX);
    out.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.key.cmp(&b.key)));
    out
}

/// Every app with an audio session (any state), as (name, key): candidates for pinning.
pub fn sessions() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut pids = Vec::new();
    unsafe {
        each(|pid, _, _| {
            if pids.contains(&pid) {
                return;
            }
            pids.push(pid);
            let k = key_of(&exe(pid).unwrap_or_default());
            if !k.is_empty() && !out.iter().any(|o| o.1 == k) {
                out.push((pretty(&k), k));
            }
        });
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// Sets volume/mute on every session belonging to the app `key`.
pub fn set_app(key: &str, v: Option<f32>, mute: Option<bool>) {
    let mut keys: Vec<(u32, bool)> = Vec::new();
    unsafe {
        each(|pid, _, s| {
            let hit = match keys.iter().find(|k| k.0 == pid) {
                Some(k) => k.1,
                None => {
                    let h = key_of(&exe(pid).unwrap_or_default()) == key;
                    keys.push((pid, h));
                    h
                }
            };
            if !hit {
                return;
            }
            if let Some(v) = v {
                let _ = s.SetMasterVolume(v.clamp(0.0, 1.0), std::ptr::null());
            }
            if let Some(m) = mute {
                let _ = s.SetMute(m, std::ptr::null());
            }
        });
    }
}

unsafe fn exe(pid: u32) -> Option<String> {
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 512];
    let mut n = buf.len() as u32;
    let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
    let _ = CloseHandle(h);
    r.ok()?;
    Some(String::from_utf16_lossy(&buf[..n as usize]))
}

// ---- brightness -------------------------------------------------------------------------

/// Which monitor (by index) is driven through WMI, learned by `brightness_all`.
static WMI_MON: Mutex<Option<usize>> = Mutex::new(None);

/// Monitors left to right.
fn monitors() -> Vec<HMONITOR> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, r: *mut RECT, l: LPARAM) -> BOOL {
        let v = &mut *(l.0 as *mut Vec<(i32, HMONITOR)>);
        v.push(((*r).left, h));
        true.into()
    }
    let mut v: Vec<(i32, HMONITOR)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| m.0);
    v.into_iter().map(|m| m.1).collect()
}

/// Index of the monitor under `hwnd`.
pub fn monitor_of(hwnd: HWND) -> usize {
    let h = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    monitors().iter().position(|m| *m == h).unwrap_or(0)
}

/// DDC/CI: reads (and if `set`, writes) brightness 0..1.
unsafe fn ddc(h: HMONITOR, set: Option<f32>) -> Option<f32> {
    use windows::Win32::Devices::Display::{DestroyPhysicalMonitors, GetMonitorBrightness, GetPhysicalMonitorsFromHMONITOR, SetMonitorBrightness, PHYSICAL_MONITOR};
    let mut m = [PHYSICAL_MONITOR::default()];
    GetPhysicalMonitorsFromHMONITOR(h, &mut m).ok()?;
    let (mut lo, mut cur, mut hi) = (0u32, 0u32, 0u32);
    let mut out = None;
    if GetMonitorBrightness(m[0].hPhysicalMonitor, &mut lo, &mut cur, &mut hi) != 0 && hi > lo {
        out = Some((cur.saturating_sub(lo)) as f32 / (hi - lo) as f32);
        if let Some(v) = set {
            SetMonitorBrightness(m[0].hPhysicalMonitor, lo + (v.clamp(0.0, 1.0) * (hi - lo) as f32).round() as u32);
            out = Some(v.clamp(0.0, 1.0));
        }
    }
    let _ = DestroyPhysicalMonitors(&m);
    out
}

unsafe fn wmi() -> Option<IWbemServices> {
    let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
    let svc = loc.ConnectServer(&BSTR::from(r"ROOT\WMI"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None).ok()?;
    let _ = CoSetProxyBlanket(&svc, 10, 0, None, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE);
    Some(svc)
}

unsafe fn wmi_first(svc: &IWbemServices, class: &str) -> Option<IWbemClassObject> {
    let flags = WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);
    let en = svc.ExecQuery(&BSTR::from("WQL"), &BSTR::from(format!("SELECT * FROM {class}")), flags, None).ok()?;
    let mut row = [None];
    let mut n = 0u32;
    let _ = en.Next(-1, &mut row, &mut n);
    row[0].take()
}

/// Laptop panel via WMI: reads (and if `set`, writes) brightness 0..1.
unsafe fn wmi_bri(set: Option<f32>) -> Option<f32> {
    let svc = wmi()?;
    if let Some(v) = set {
        let v = v.clamp(0.0, 1.0);
        let inst = wmi_first(&svc, "WmiMonitorBrightnessMethods")?;
        let mut path = VARIANT::default();
        inst.Get(w!("__PATH"), 0, &mut path, None, None).ok()?;
        let path = BSTR::try_from(&path).ok()?;
        let mut class: Option<IWbemClassObject> = None;
        svc.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None).ok()?;
        let mut sig: Option<IWbemClassObject> = None;
        class?.GetMethod(w!("WmiSetBrightness"), 0, &mut sig, std::ptr::null_mut()).ok()?;
        let args = sig?.SpawnInstance(0).ok()?;
        args.Put(w!("Timeout"), 0, &VARIANT::from(0i32), 0).ok()?;
        args.Put(w!("Brightness"), 0, &VARIANT::from((v * 100.0).round() as u8), 0).ok()?;
        svc.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &args, None, None).ok()?;
        return Some(v);
    }
    let obj = wmi_first(&svc, "WmiMonitorBrightness")?;
    let mut v = VARIANT::default();
    obj.Get(w!("CurrentBrightness"), 0, &mut v, None, None).ok()?;
    Some(i32::try_from(&v).ok()? as f32 / 100.0)
}

/// Brightness of every monitor, left to right; None where it can't be controlled.
/// The first monitor without DDC/CI is assumed to be the laptop panel and tried via WMI.
pub fn brightness_all() -> Vec<Option<f32>> {
    let mut wmi_mon = None;
    let out = monitors()
        .into_iter()
        .enumerate()
        .map(|(i, h)| unsafe {
            ddc(h, None).or_else(|| {
                if wmi_mon.is_some() {
                    return None;
                }
                let r = wmi_bri(None);
                if r.is_some() {
                    wmi_mon = Some(i);
                }
                r
            })
        })
        .collect();
    if let Ok(mut m) = WMI_MON.lock() {
        *m = wmi_mon;
    }
    out
}

/// Sets monitor `i` to `v` (0..1), or reads it when `v` is None. Slow: call off the UI thread.
pub fn brightness(i: usize, v: Option<f32>) -> Option<f32> {
    let h = *monitors().get(i)?;
    unsafe {
        if WMI_MON.lock().ok().and_then(|m| *m) == Some(i) {
            return wmi_bri(v);
        }
        ddc(h, v).or_else(|| {
            // Not probed yet (e.g. wheel HUD before the Sound tab was opened).
            let mut m = WMI_MON.lock().ok()?;
            if m.is_none() {
                let r = wmi_bri(v);
                if r.is_some() {
                    *m = Some(i);
                }
                return r;
            }
            None
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_read_like_labels() {
        assert_eq!(pretty_dev("Speakers (Realtek(R) Audio)"), "Speakers \u{b7} Realtek Audio");
        assert_eq!(pretty_dev("Microphone (2- USB Audio (Pro))"), "Microphone \u{b7} 2- USB Audio (Pro)");
        assert_eq!(pretty_dev("CABLE Output"), "CABLE Output");
        assert_eq!(pretty_dev(" (X)"), "(X)");
        assert_eq!(pretty_dev("Speakers ()"), "Speakers ()");
        assert_eq!(pretty_dev(""), "");
    }

    /// Sets every current default device to itself, so nothing changes on the PC:
    /// `cargo test -p lumen default_device_to_itself -- --ignored`.
    #[test]
    #[ignore = "talks to the real audio devices"]
    fn default_device_to_itself() {
        unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            for (flow, list) in [(eRender, outputs()), (eCapture, inputs())] {
                assert!(list.iter().all(|d| !d.name.is_empty() && d.name != "Unknown device"), "{list:?}");
                assert_eq!(list.iter().filter(|d| d.on).count(), 1, "{list:?}");
                for role in [eConsole, eMultimedia, eCommunications] {
                    let id = || dev_id(&en.GetDefaultAudioEndpoint(flow, role).unwrap()).unwrap();
                    let was = id();
                    set_default_role(&was, role).unwrap();
                    assert_eq!(id(), was);
                }
            }
            assert!(set_default_role("no such device", eMultimedia).is_err());
        }
    }

    /// Touches the real microphone for a moment and puts every device back as it was:
    /// `cargo test -p lumen mic_round_trip -- --ignored`.
    #[test]
    #[ignore = "changes the real microphone briefly"]
    fn mic_round_trip() {
        unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let eps = mic_endpoints();
            let before: Vec<(f32, bool)> = eps.iter().map(|e| (e.GetMasterVolumeLevelScalar().unwrap(), e.GetMute().unwrap().as_bool())).collect();
            set_mic(None, Some(true));
            let muted = mic();
            set_mic(Some(0.4), None);
            let moved = mic();
            for (e, (v, m)) in eps.iter().zip(&before) {
                e.SetMasterVolumeLevelScalar(*v, std::ptr::null()).unwrap();
                e.SetMute(*m, std::ptr::null()).unwrap();
            }
            let after: Vec<(f32, bool)> = eps.iter().map(|e| (e.GetMasterVolumeLevelScalar().unwrap(), e.GetMute().unwrap().as_bool())).collect();
            assert!(!before.is_empty(), "no microphone");
            assert!(muted.unwrap().1, "mute did not take");
            let (v, m) = moved.unwrap();
            assert!((v - 0.4).abs() < 0.02 && m, "level {v}, muted {m}: moving the level must keep the mute");
            for ((v, m), (v0, m0)) in after.iter().zip(&before) {
                assert!((v - v0).abs() < 0.02 && m == m0, "microphone not restored");
            }
        }
    }
}
