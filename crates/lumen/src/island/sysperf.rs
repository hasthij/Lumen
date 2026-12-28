//! GPU load, CPU clock and network traffic for the System tab, read from the Windows performance counters (PDH),
//! plus the GPU temperature from the display driver.

use windows::core::w;
use windows::Win32::Foundation::LUID;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W,
    PDH_FMT_DOUBLE, PDH_MORE_DATA,
};

/// GPU load (0..1) from per-engine utilisation instances: engines of one type on one adapter add up, and the
/// busiest (adapter, type) wins, which is how Task Manager's headline GPU figure behaves.
pub fn gpu_load(items: &[(String, f64)]) -> f32 {
    let mut by_type: Vec<(String, f64)> = Vec::new();
    for (name, v) in items {
        let ty = name.rsplit_once("engtype_").map_or("", |(_, t)| t);
        let adapter = name.split_once("luid_").and_then(|(_, r)| r.split_once("_eng_")).map_or("", |(a, _)| a);
        let key = format!("{adapter}/{ty}");
        match by_type.iter_mut().find(|(t, _)| *t == key) {
            Some(e) => e.1 += v,
            None => by_type.push((key, *v)),
        }
    }
    let top = by_type.iter().map(|e| e.1).fold(0.0, f64::max);
    (top / 100.0).clamp(0.0, 1.0) as f32
}

/// Traffic of the busiest network interface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Net {
    pub mbps: f32,
    /// Share of the link speed, 0..1.
    pub load: f32,
}

/// Pairs `Bytes Total/sec` with `Current Bandwidth` per interface and keeps the busiest one: a VPN or virtual switch
/// carries the same bytes again, so adding interfaces up would count them twice.
pub fn net_load(bytes: &[(String, f64)], bandwidth: &[(String, f64)]) -> Net {
    let (name, rate) = bytes.iter().map(|(n, v)| (n.as_str(), *v)).fold(("", 0.0), |a, b| if b.1 > a.1 { b } else { a });
    let bits = rate * 8.0;
    let link = bandwidth.iter().find(|(n, _)| n == name).map_or(0.0, |e| e.1);
    Net { mbps: (bits / 1e6) as f32, load: if link > 0.0 { (bits / link).clamp(0.0, 1.0) as f32 } else { 0.0 } }
}

/// One reading; a value without a working counter or sensor on this machine is None.
#[derive(Clone, Copy, Default)]
pub struct Reading {
    /// GPU load, 0..1.
    pub gpu: Option<f32>,
    /// Current CPU clock in GHz, averaged over the cores.
    pub ghz: Option<f32>,
    pub net: Option<Net>,
}

/// One PDH query with the GPU engine, processor clock and network counters; a missing counter just reads as None.
pub struct Perf {
    query: isize,
    gpu: Option<isize>,
    clock: Option<isize>,
    net: Option<isize>,
    link: Option<isize>,
}

impl Perf {
    pub fn new() -> Option<Perf> {
        unsafe {
            let mut query = 0isize;
            if PdhOpenQueryW(None, 0, &mut query) != 0 {
                return None;
            }
            let add = |path: windows::core::PCWSTR| {
                let mut h = 0isize;
                (PdhAddEnglishCounterW(query, path, 0, &mut h) == 0).then_some(h)
            };
            let gpu = add(w!("\\GPU Engine(*)\\Utilization Percentage"));
            let clock = add(w!("\\Processor Information(_Total)\\Actual Frequency"));
            let net = add(w!("\\Network Interface(*)\\Bytes Total/sec"));
            let link = add(w!("\\Network Interface(*)\\Current Bandwidth"));
            let _ = PdhCollectQueryData(query);
            Some(Perf { query, gpu, clock, net, link })
        }
    }

    /// Rates need two samples, so the first call reads None.
    pub fn sample(&mut self) -> Reading {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return Reading::default();
            }
            let gpu = self.gpu.and_then(|h| array(h)).map(|a| gpu_load(&a));
            let ghz = self.clock.and_then(|h| array(h)).and_then(|a| a.first().map(|e| (e.1 / 1000.0) as f32)).filter(|g| *g > 0.0);
            let net = self.net.and_then(|h| array(h)).map(|b| net_load(&b, &self.link.and_then(|h| array(h)).unwrap_or_default()));
            Reading { gpu, ghz, net }
        }
    }
}

impl Drop for Perf {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AdapterInfo {
    handle: u32,
    luid: LUID,
    sources: u32,
    precise: i32,
}

#[repr(C)]
struct EnumAdapters2 {
    count: u32,
    adapters: *mut AdapterInfo,
}

#[repr(C)]
struct QueryAdapterInfo {
    handle: u32,
    kind: i32,
    data: *mut core::ffi::c_void,
    size: u32,
}

/// D3DKMT_ADAPTER_PERFDATA, the block Task Manager reads its GPU temperature from.
#[repr(C)]
#[derive(Default)]
struct AdapterPerf {
    physical: u32,
    mem_freq: u64,
    mem_freq_max: u64,
    mem_freq_max_oc: u64,
    mem_bandwidth: u64,
    pcie_bandwidth: u64,
    fan_rpm: u32,
    power: u32,
    /// Tenths of a degree Celsius.
    temperature: u32,
    power_override: u8,
}

/// KMTQAITYPE_ADAPTERPERFDATA
const QUERY_PERF: i32 = 62;

#[link(name = "gdi32")]
extern "system" {
    fn D3DKMTEnumAdapters2(p: *mut EnumAdapters2) -> i32;
    fn D3DKMTQueryAdapterInfo(p: *mut QueryAdapterInfo) -> i32;
    fn D3DKMTCloseAdapter(handle: *const u32) -> i32;
}

/// Temperature of the hottest graphics adapter in degrees Celsius; None when no driver reports one.
pub fn gpu_temp() -> Option<f32> {
    unsafe {
        let mut e = EnumAdapters2 { count: 0, adapters: std::ptr::null_mut() };
        if D3DKMTEnumAdapters2(&mut e) != 0 || e.count == 0 {
            return None;
        }
        let mut list = vec![AdapterInfo::default(); e.count as usize];
        e.adapters = list.as_mut_ptr();
        if D3DKMTEnumAdapters2(&mut e) != 0 {
            return None;
        }
        let mut top = 0u32;
        for a in list.iter().take(e.count as usize) {
            let mut perf = AdapterPerf::default();
            let mut q = QueryAdapterInfo { handle: a.handle, kind: QUERY_PERF, data: &mut perf as *mut AdapterPerf as *mut _, size: std::mem::size_of::<AdapterPerf>() as u32 };
            if D3DKMTQueryAdapterInfo(&mut q) == 0 {
                top = top.max(perf.temperature);
            }
            let _ = D3DKMTCloseAdapter(&a.handle);
        }
        (top > 0).then_some(top as f32 / 10.0)
    }
}

/// Reads every instance of a wildcard counter as (instance name, value).
unsafe fn array(counter: isize) -> Option<Vec<(String, f64)>> {
    let (mut bytes, mut count) = (0u32, 0u32);
    if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None) != PDH_MORE_DATA || bytes == 0 {
        return None;
    }
    // u64 backing keeps the item structs aligned.
    let mut buf = vec![0u64; bytes as usize / 8 + 1];
    let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
    if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, Some(items)) != 0 {
        return None;
    }
    let out = (0..count as usize)
        .filter_map(|i| {
            let it = &*items.add(i);
            (it.FmtValue.CStatus == 0).then(|| (it.szName.to_string().unwrap_or_default(), it.FmtValue.Anonymous.doubleValue))
        })
        .collect();
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{gpu_load, net_load, Net};

    fn inst(name: &str, v: f64) -> (String, f64) {
        (name.to_string(), v)
    }

    #[test]
    fn gpu_load_empty_is_zero() {
        assert_eq!(gpu_load(&[]), 0.0);
    }

    #[test]
    fn gpu_load_sums_per_engine_type_and_takes_busiest() {
        let items = [
            inst("pid_1_luid_0x0_phys_0_eng_0_engtype_3D", 30.0),
            inst("pid_2_luid_0x0_phys_0_eng_0_engtype_3D", 25.0),
            inst("pid_2_luid_0x0_phys_0_eng_1_engtype_VideoDecode", 40.0),
        ];
        assert!((gpu_load(&items) - 0.55).abs() < 1e-6);
    }

    #[test]
    fn gpu_load_keeps_adapters_apart() {
        let items = [inst("pid_1_luid_0xA_phys_0_eng_0_engtype_3D", 50.0), inst("pid_1_luid_0xB_phys_0_eng_0_engtype_3D", 50.0)];
        assert!((gpu_load(&items) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn gpu_load_clamps_to_one() {
        assert_eq!(gpu_load(&[inst("a_engtype_3D", 80.0), inst("b_engtype_3D", 70.0)]), 1.0);
    }
    #[test]
    fn net_load_uses_the_busiest_interface_and_its_link() {
        let bytes = [inst("Ethernet", 3_000_000.0), inst("VPN", 2_900_000.0)];
        let link = [inst("VPN", 1e10), inst("Ethernet", 3e8)];
        let n = net_load(&bytes, &link);
        assert!((n.mbps - 24.0).abs() < 1e-3 && (n.load - 0.08).abs() < 1e-4);
    }

    #[test]
    fn net_load_without_traffic_or_link_speed_is_zero() {
        assert_eq!(net_load(&[], &[]), Net { mbps: 0.0, load: 0.0 });
        assert_eq!(net_load(&[inst("Wi-Fi", 1e6)], &[inst("Wi-Fi", 0.0)]).load, 0.0);
    }
}
