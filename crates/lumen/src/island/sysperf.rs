//! GPU load and CPU clock for the System tab, read from the Windows performance counters (PDH).

use windows::core::w;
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

/// One PDH query with the GPU engine and processor performance counters; a missing counter just reads as None.
pub struct Perf {
    query: isize,
    gpu: Option<isize>,
    clock: Option<isize>,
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
            let clock = add(w!("\\Processor Information(_Total)\\% Processor Performance"));
            let _ = PdhCollectQueryData(query);
            Some(Perf { query, gpu, clock })
        }
    }

    /// (GPU load, CPU clock as a share of base clock), each 0..1. Rates need two samples, so the first call reads None.
    pub fn sample(&mut self) -> (Option<f32>, Option<f32>) {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return (None, None);
            }
            let gpu = self.gpu.and_then(|h| array(h)).map(|a| gpu_load(&a));
            let clock = self.clock.and_then(|h| array(h)).and_then(|a| a.first().map(|e| (e.1 / 100.0).clamp(0.0, 1.0) as f32));
            (gpu, clock)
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
    use super::gpu_load;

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
}
