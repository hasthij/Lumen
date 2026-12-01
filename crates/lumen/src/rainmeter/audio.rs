//! AudioLevel: what the default output device is playing, captured by WASAPI loopback and
//! analysed on a background thread (peak, RMS, FFT bins and log-spaced bands).

use std::sync::{Mutex, OnceLock};

/// Settings of the AudioLevel parent measure.
#[derive(Clone, Copy, PartialEq)]
pub struct Cfg {
    pub fft: usize,
    pub fmin: f32,
    pub fmax: f32,
    pub bands: usize,
    /// Smoothing time constants in milliseconds.
    pub attack: f32,
    pub decay: f32,
    /// dB range shown by band and bin values.
    pub sens: f32,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg { fft: 1024, fmin: 20.0, fmax: 20_000.0, bands: 0, attack: 300.0, decay: 300.0, sens: 35.0 }
    }
}

/// Latest analysis; every value is 0..1.
#[derive(Clone, Default)]
pub struct Levels {
    pub peak: [f32; 2],
    pub rms: [f32; 2],
    pub bands: Vec<f32>,
    pub bins: Vec<f32>,
}

struct Shared {
    cfg: Cfg,
    levels: Levels,
}

fn shared() -> &'static Mutex<Shared> {
    static S: OnceLock<Mutex<Shared>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Shared { cfg: Cfg::default(), levels: Levels::default() }))
}

static STARTED: OnceLock<()> = OnceLock::new();

/// Sets the analysis settings (the parent measure's) and starts capturing if it has not started.
pub fn configure(cfg: Cfg) {
    if let Ok(mut s) = shared().lock() {
        s.cfg = Cfg { fft: cfg.fft.clamp(64, 16_384).next_power_of_two(), ..cfg };
    }
    ensure();
}

/// Starts capturing with the current settings.
pub fn ensure() {
    if STARTED.set(()).is_ok() {
        std::thread::Builder::new().name("audio-level".into()).spawn(capture_loop).ok();
    }
}

pub fn levels() -> Levels {
    shared().lock().map(|s| s.levels.clone()).unwrap_or_default()
}

/// In-place radix-2 FFT over (re, im); length must be a power of two.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (wr, wi) = (ang.cos(), ang.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let nr = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = nr;
            }
        }
        len <<= 1;
    }
}

/// 0..1 from a normalised power: `1 + dB / sens`, clamped.
fn level(power: f32, sens: f32) -> f32 {
    (1.0 + 10.0 * power.max(1e-12).log10() / sens.max(1.0)).clamp(0.0, 1.0)
}

/// Magnitude spectrum of `mono` (Hann window), scaled so a full-scale sine is about 1.
fn spectrum(mono: &[f32]) -> Vec<f32> {
    let n = mono.len();
    let mut re: Vec<f32> = mono.iter().enumerate().map(|(i, s)| s * (0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())).collect();
    let mut im = vec![0.0; n];
    fft(&mut re, &mut im);
    (0..n / 2).map(|i| 4.0 * (re[i] * re[i] + im[i] * im[i]).sqrt() / n as f32).collect()
}

/// `count` log-spaced bands between `fmin` and `fmax`: the loudest bin in each.
fn bands_of(mags: &[f32], rate: f32, cfg: &Cfg) -> Vec<f32> {
    let hz = rate / (mags.len() * 2) as f32;
    let (lo, hi) = (cfg.fmin.max(1.0), cfg.fmax.max(cfg.fmin + 1.0));
    (0..cfg.bands)
        .map(|b| {
            let edge = |i: usize| lo * (hi / lo).powf(i as f32 / cfg.bands as f32);
            let a = ((edge(b) / hz).floor() as usize).min(mags.len() - 1);
            let z = ((edge(b + 1) / hz).ceil() as usize).clamp(a + 1, mags.len());
            let m = mags[a..z].iter().copied().fold(0.0, f32::max);
            level(m * m, cfg.sens)
        })
        .collect()
}

fn smooth(cur: f32, new: f32, dt: f32, cfg: &Cfg) -> f32 {
    let tau = if new > cur { cfg.attack } else { cfg.decay };
    if tau <= 0.0 { new } else { cur + (new - cur) * (1.0 - (-dt * 1000.0 / tau).exp()) }
}

fn capture_loop() {
    loop {
        if run_capture().is_none() {
            // No device or format we understand: show silence and retry.
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
}

/// Captures until the device goes away; `None` when it could not start.
fn run_capture() -> Option<()> {
    use windows::Win32::Media::Audio::{eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    // SAFETY: COM calls on this thread only; every pointer is used while its owner is alive.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        let fmt = client.GetMixFormat().ok()?;
        let (channels, rate, bits) = (usize::from({ (*fmt).nChannels }), { (*fmt).nSamplesPerSec } as f32, { (*fmt).wBitsPerSample });
        if bits != 32 || channels == 0 {
            return None;
        }
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 1_000_000, 0, fmt, None).ok()?;
        let cap: IAudioCaptureClient = client.GetService().ok()?;
        client.Start().ok()?;
        let mut window: Vec<f32> = Vec::new();
        let mut last = std::time::Instant::now();
        let (mut peak, mut rms) = ([0f32; 2], [0f32; 2]);
        let (mut bands, mut bins): (Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new());
        loop {
            std::thread::sleep(std::time::Duration::from_millis(15));
            let cfg = shared().lock().ok()?.cfg;
            let (mut pk, mut sq, mut count) = ([0f32; 2], [0f32; 2], 0usize);
            // Loopback sends nothing while the output is silent, so no packet means silence.
            loop {
                if cap.GetNextPacketSize().ok()? == 0 {
                    break;
                }
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None).ok()?;
                let samples = std::slice::from_raw_parts(data.cast::<f32>(), frames as usize * channels);
                for frame in samples.chunks_exact(channels) {
                    let silent = flags & 2 != 0;
                    let (l, r) = if silent { (0.0, 0.0) } else { (frame[0], frame[channels.min(2) - 1]) };
                    pk = [pk[0].max(l.abs()), pk[1].max(r.abs())];
                    sq = [sq[0] + l * l, sq[1] + r * r];
                    count += 1;
                    window.push((l + r) * 0.5);
                }
                cap.ReleaseBuffer(frames).ok()?;
            }
            let dt = last.elapsed().as_secs_f32();
            last = std::time::Instant::now();
            if count == 0 {
                window.extend(std::iter::repeat(0.0).take((rate * dt) as usize));
            }
            if window.len() > cfg.fft {
                window.drain(..window.len() - cfg.fft);
            }
            let rms_now = [(sq[0] / count.max(1) as f32).sqrt(), (sq[1] / count.max(1) as f32).sqrt()];
            for c in 0..2 {
                peak[c] = smooth(peak[c], pk[c], dt, &cfg);
                rms[c] = smooth(rms[c], rms_now[c], dt, &cfg);
            }
            if window.len() == cfg.fft {
                let mags = spectrum(&window);
                let raw = bands_of(&mags, rate, &Cfg { bands: cfg.bands, ..cfg });
                bands.resize(raw.len(), 0.0);
                for (b, r) in bands.iter_mut().zip(&raw) {
                    *b = smooth(*b, *r, dt, &cfg);
                }
                let raw: Vec<f32> = mags.iter().map(|m| level(m * m, cfg.sens)).collect();
                bins.resize(raw.len(), 0.0);
                for (b, r) in bins.iter_mut().zip(&raw) {
                    *b = smooth(*b, *r, dt, &cfg);
                }
            }
            if let Ok(mut s) = shared().lock() {
                s.levels = Levels { peak, rms, bands: bands.clone(), bins: bins.clone() };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, bin: usize) -> Vec<f32> {
        (0..n).map(|i| (2.0 * std::f32::consts::PI * (bin * i) as f32 / n as f32).sin()).collect()
    }

    #[test]
    fn fft_puts_a_sine_in_its_bin_at_full_scale() {
        let m = spectrum(&sine(1024, 64));
        let top = m.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        assert_eq!(top, 64);
        assert!((m[64] - 1.0).abs() < 0.1, "{}", m[64]);
    }

    #[test]
    fn bands_follow_frequency_and_silence_is_zero() {
        // 48 kHz, 1024 samples: bin 64 is 3 kHz.
        let cfg = Cfg { bands: 10, ..Cfg::default() };
        let loud = bands_of(&spectrum(&sine(1024, 64)), 48_000.0, &cfg);
        let top = loud.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        // 3 kHz of 20 Hz..20 kHz on a log scale sits in band 7.
        assert_eq!(top, 7);
        assert!(bands_of(&spectrum(&vec![0.0; 1024]), 48_000.0, &cfg).iter().all(|v| *v == 0.0));
    }
}
