//! Dock: a Mac-style dock.
//!
//! It runs on a thread of its own, so nothing the rest of Lumen does can hold it up, and it
//! sleeps completely while nothing in it moves. Everything on screen is put together by the
//! Windows compositor on the graphics card; a frame here only sets a few positions.

mod apps;
mod art;
mod caption;
mod capture;
mod clicks;
pub mod config;
mod drop;
mod fan;
mod genie;
mod geo;
mod items;
mod keys;
pub mod launchpad;
mod layout;
mod login;
mod menu;
mod overlay;
mod panel;
mod peek;
mod previews;
mod render;
mod stack;
mod stage;
mod system;
mod tray;
mod window;
mod work;

pub(crate) use apps::{covers, press_keys, press_win, reduced_motion, reduced_transparency, release_keys};
pub(crate) use tray::open_below as open_tray_below;
pub(crate) use work::{is_app_window, program_name};

use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::vsync::{FrameClock, FRAME};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, PostMessageW};

use config::DockConfig;
use stage::Stage;
pub use system::restore_taskbar;
use window::Event;

/// What the Dock wants from the rest of Lumen.
#[derive(Debug)]
pub enum Out {
    /// The user changed something in the Dock itself.
    Config(Box<DockConfig>),
    Launcher,
    Settings,
    /// An app of this name was started from Launchpad.
    Launched(String),
    /// Turn only the Dock off.
    QuitDock,
    QuitLumen,
}

/// The way between the Dock's thread and its owner.
pub struct Shared {
    out: Mutex<Vec<Out>>,
    config: Mutex<Option<DockConfig>>,
    /// The window that gets `msg` when there is something in `out`; 0 when the owner asks by itself.
    notify: isize,
    msg: u32,
    /// Set for `--dock-snapshot`: the windows must never appear.
    offscreen: bool,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Only whole values are ever put in, so a panic elsewhere leaves nothing half done.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn send(&self, out: Out) {
        locked(&self.out).push(out);
        if self.notify != 0 {
            post(self.notify, self.msg);
        }
    }

    fn take_config(&self) -> Option<DockConfig> {
        locked(&self.config).take()
    }
}

fn post(hwnd: isize, msg: u32) {
    unsafe {
        if let Err(e) = PostMessageW(HWND(hwnd as *mut _), msg, WPARAM(0), LPARAM(0)) {
            crate::warn!("dock message was not delivered: {e}");
        }
    }
}

/// The running Dock. It closes when this is dropped.
pub struct Dock {
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
}

impl Dock {
    pub fn start(cfg: DockConfig, notify: HWND, msg: u32) -> Option<Self> {
        let shared = Arc::new(Shared { out: Mutex::default(), config: Mutex::default(), notify: notify.0 as isize, msg, offscreen: false });
        let (ready, started) = sync_channel(1);
        let theirs = shared.clone();
        let thread = match std::thread::Builder::new().name("lumen-dock".into()).spawn(move || run(cfg, theirs, ready)) {
            Ok(t) => t,
            Err(e) => {
                crate::error!("dock could not start: {e}");
                return None;
            }
        };
        match started.recv() {
            Ok(hwnd) => Some(Self { hwnd, thread: Some(thread), shared }),
            // The thread said why in the log.
            Err(_) => None,
        }
    }

    pub fn set_config(&self, cfg: DockConfig) {
        *locked(&self.shared.config) = Some(cfg);
        post(self.hwnd, window::WM_CONFIG);
    }

    /// Opens or closes Launchpad.
    pub fn launchpad(&self) {
        post(self.hwnd, window::WM_LAUNCHPAD);
    }

    /// What the Dock asked for since the last time.
    pub fn take(&self) -> Vec<Out> {
        std::mem::take(&mut locked(&self.shared.out))
    }
}

impl Drop for Dock {
    fn drop(&mut self) {
        post(self.hwnd, window::WM_QUIT_DOCK);
        if self.thread.take().is_some_and(|t| t.join().is_err()) {
            crate::error!("dock stopped with a panic");
            // It could not clean up after itself.
            restore_taskbar();
        }
    }
}

fn run(cfg: DockConfig, shared: Arc<Shared>, ready: SyncSender<isize>) {
    unsafe {
        if let Err(e) = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) {
            crate::warn!("dock runs at normal priority: {e}");
        }
        if let Err(e) = OleInitialize(None) {
            crate::error!("dock could not start: {e}");
            return;
        }
        if let Err(e) = open(cfg, shared, ready) {
            crate::error!("dock could not start: {e}");
        }
        OleUninitialize();
    }
}

fn open(cfg: DockConfig, shared: Arc<Shared>, ready: SyncSender<isize>) -> windows::core::Result<()> {
    // The compositor only takes changes from a thread that has one of these.
    let _queue = render::dispatcher_queue()?;
    let display = window::create_display()?;
    let input = window::create_input()?;
    let files = drop::Registration::new(input).map_err(|e| crate::warn!("dock takes no files: {e}"));
    let hooks = window::Hooks::new();
    let mut stage = Stage::new(cfg, display, input, shared)?;
    // Fails when the owner has given up already; the Dock then gets no messages and must end.
    if ready.send(input.0 as isize).is_ok() {
        turn(&mut stage);
    }
    stage.stop_watching();
    drop_in_order(stage, hooks, files.ok());
    for h in [input, display] {
        if let Err(e) = unsafe { DestroyWindow(h) } {
            crate::warn!("dock window could not be closed: {e}");
        }
    }
    Ok(())
}

/// Pictures, hooks and registrations need the windows they belong to.
fn drop_in_order(stage: Stage, hooks: window::Hooks, files: Option<drop::Registration>) {
    std::mem::drop(stage);
    std::mem::drop(hooks);
    std::mem::drop(files);
}

/// A frame this slow is seen as a freeze and is worth a line in the log.
const STALL: Duration = Duration::from_millis(100);

/// A mouse reports less often than a fast screen draws, so frames without news come up in the
/// middle of a movement. Sleeping on one would tie the next frame to the mouse, not the screen.
const LINGER: Duration = Duration::from_millis(100);

/// Whether the loop draws the next frame of the screen or sleeps.
#[derive(Default)]
struct Motion {
    last: Option<Instant>,
}

impl Motion {
    fn goes_on(&mut self, moving: bool, now: Instant) -> bool {
        if moving {
            self.last = Some(now);
        }
        self.last.is_some_and(|at| now.duration_since(at) < LINGER)
    }
}

/// How often at most a Dock that goes to sleep gives back its drawing caches. Doing it after
/// every movement would make the next one pay for filling them again.
const TRIM_EVERY: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Trim {
    last: Option<Instant>,
}

impl Trim {
    /// Called each time the Dock comes to rest. `None`: give the caches back now. `Some`: the
    /// last time was too recent, so sleep no longer than this and ask again.
    fn wait(&mut self, now: Instant) -> Option<Duration> {
        let left = self.last.map(|at| TRIM_EVERY.saturating_sub(now.duration_since(at))).filter(|left| !left.is_zero());
        if left.is_none() {
            self.last = Some(now);
        }
        left
    }
}

/// The Dock's loop: one pass per frame of the screen while something moves, asleep otherwise.
fn turn(stage: &mut Stage) {
    let mut pace = Pace::default();
    let mut clock = FrameClock::new();
    let mut motion = Motion::default();
    let mut trim = Trim::default();
    loop {
        window::pump();
        while let Some(e) = window::next() {
            if e == Event::Quit {
                return;
            }
            stage.handle(e);
        }
        let start = Instant::now();
        let moving = stage.frame();
        let took = start.elapsed();
        if took > STALL {
            crate::warn!("dock stood still for {} ms while drawing", took.as_millis());
        }
        pace.drew(took);
        if motion.goes_on(moving, start) {
            // The compositor sends the changes off from a message of its own.
            window::pump();
            clock.wait();
            pace.next();
        } else {
            clock.rest();
            pace.rest();
            let owed = trim.wait(start);
            if owed.is_none() {
                stage.trim();
            }
            if !window::wait(owed) {
                return;
            }
            stage.wake();
        }
    }
}

/// Measures the Dock when `LUMEN_DOCK_PACE` is set: how long frames took and how far apart
/// they were, written to the log after every movement.
#[derive(Default)]
struct Pace {
    on: std::cell::OnceCell<bool>,
    work: Vec<f32>,
    apart: Vec<f32>,
    last: Option<Instant>,
}

impl Pace {
    fn enabled(&self) -> bool {
        *self.on.get_or_init(|| std::env::var_os("LUMEN_DOCK_PACE").is_some())
    }

    fn drew(&mut self, took: Duration) {
        if self.enabled() {
            self.work.push(took.as_secs_f32() * 1000.0);
        }
    }

    fn next(&mut self) {
        if self.enabled() {
            let now = Instant::now();
            if let Some(last) = self.last.replace(now) {
                self.apart.push((now - last).as_secs_f32() * 1000.0);
            }
        }
    }

    fn rest(&mut self) {
        /// Shorter movements say nothing.
        const WORTH_IT: usize = 30;
        self.last = None;
        if self.apart.len() >= WORTH_IT {
            let (work, apart) = (summary(&mut self.work), summary(&mut self.apart));
            crate::info!("dock pace over {} frames: work {work}, apart {apart}", self.apart.len());
            self.work.clear();
            self.apart.clear();
        }
    }
}

fn summary(ms: &mut [f32]) -> String {
    ms.sort_by(f32::total_cmp);
    let at = |part: f32| ms.get(((ms.len().saturating_sub(1)) as f32 * part) as usize).copied().unwrap_or(0.0);
    format!("median {:.2} p99 {:.2} max {:.2} ms", at(0.5), at(0.99), at(1.0))
}

/// Opens the search of Windows itself.
pub fn windows_search() {
    apps::press_win(Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_S));
}

/// Shows only the Dock, for trying it out next to a running Lumen. Ends when standard input does.
/// The Dock at rest as `(width, height, premultiplied BGRA)`, drawn without showing a window.
pub fn snapshot(mut cfg: DockConfig) -> windows::core::Result<(u32, u32, Vec<u8>)> {
    /// Long enough for the workers to send the app icons.
    const SETTLE: Duration = Duration::from_secs(4);
    // Nothing of the desktop may change for a picture.
    cfg.hide_taskbar = false;
    cfg.reserve_space = false;
    unsafe { OleInitialize(None)? };
    let _queue = render::dispatcher_queue()?;
    let (mut stage, windows) = offscreen(cfg)?;
    stage.hold_still();
    let start = Instant::now();
    while start.elapsed() < SETTLE {
        window::pump();
        while let Some(e) = window::next() {
            // Only the pictures matter; anything else would react to the desktop.
            if e == Event::Worker {
                stage.handle(e);
            }
        }
        stage.frame();
        std::thread::sleep(FRAME);
    }
    let shot = stage.shot(&window::pump);
    std::mem::drop(stage);
    for h in windows {
        unsafe { DestroyWindow(h)? };
    }
    shot
}

/// Launchpad as it looks once open, drawn without showing a window or saving its arrangement.
pub fn launchpad_snapshot(mut cfg: DockConfig) -> windows::core::Result<(u32, u32, Vec<u8>)> {
    /// Long enough for the list of apps and their icons to arrive.
    const SETTLE: Duration = Duration::from_secs(8);
    cfg.hide_taskbar = false;
    cfg.reserve_space = false;
    cfg.launchpad = true;
    cfg.launchpad_animate = false;
    unsafe { OleInitialize(None)? };
    let _queue = render::dispatcher_queue()?;
    let (mut stage, windows) = offscreen(cfg)?;
    stage.toggle_launchpad();
    if let Some(pad) = stage.launchpad.as_mut() {
        pad.forget();
    }
    let start = Instant::now();
    while start.elapsed() < SETTLE {
        window::pump();
        while let Some(e) = window::next() {
            if matches!(e, Event::Worker | Event::Apps) {
                stage.handle(e);
            }
        }
        stage.frame();
        std::thread::sleep(FRAME);
    }
    let shot = stage.launchpad_shot(&window::pump);
    std::mem::drop(stage);
    for h in windows {
        unsafe { DestroyWindow(h)? };
    }
    shot
}

/// A Dock whose windows are never shown. The windows are the caller's to destroy.
fn offscreen(cfg: DockConfig) -> windows::core::Result<(Stage, [HWND; 2])> {
    let display = window::create_display()?;
    let input = window::create_input()?;
    let shared = Arc::new(Shared { out: Mutex::default(), config: Mutex::default(), notify: 0, msg: 0, offscreen: true });
    Ok((Stage::new(cfg, display, input, shared)?, [input, display]))
}

pub fn stand_alone(cfg: crate::config::Config) {
    /// How often the Dock is asked what it wants.
    const ASK: Duration = Duration::from_millis(50);
    let Some(dock) = Dock::start(cfg.dock, HWND::default(), 0) else { return };
    let input = std::thread::spawn(|| std::io::copy(&mut std::io::stdin(), &mut std::io::sink()));
    while !input.is_finished() {
        for out in dock.take() {
            match out {
                Out::Launcher => windows_search(),
                Out::Config(_) | Out::Settings | Out::Launched(_) => println!("{out:?}"),
                Out::QuitDock | Out::QuitLumen => return,
            }
        }
        std::thread::sleep(ASK);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn caches_are_given_back_only_now_and_then() {
        let start = Instant::now();
        let mut trim = Trim::default();
        assert_eq!(trim.wait(start), None);
        assert_eq!(trim.wait(start + TRIM_EVERY / 4), Some(TRIM_EVERY * 3 / 4));
        assert_eq!(trim.wait(start + TRIM_EVERY), None);
    }

    #[test]
    fn pace_summary_finds_the_slow_frame() {
        let mut ms: Vec<f32> = (0..100).map(|i| if i == 50 { 40.0 } else { 7.0 }).collect();
        assert_eq!(summary(&mut ms), "median 7.00 p99 7.00 max 40.00 ms");
        assert_eq!(summary(&mut []), "median 0.00 p99 0.00 max 0.00 ms");
    }

    /// CPU time and private memory of this process so far.
    pub(crate) fn usage() -> (Duration, usize) {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        unsafe {
            let mut t = [FILETIME::default(); 4];
            let [created, exited, kernel, user] = &mut t;
            GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user).expect("times");
            let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
            let size = std::mem::size_of_val(&mem) as u32;
            GetProcessMemoryInfo(GetCurrentProcess(), &mut mem as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size).expect("memory");
            // A FILETIME tick is 100 ns.
            (Duration::from_nanos((ticks(*kernel) + ticks(*user)) * 100), mem.PrivateUsage)
        }
    }

    /// `cargo test --release -p lumen -- --ignored --nocapture dock_footprint`
    #[test]
    #[ignore = "prints this machine's numbers; shows no window"]
    fn dock_footprint() {
        const SETTLE: Duration = Duration::from_secs(5);
        const IDLE: Duration = Duration::from_secs(20);
        /// Coarse, so the measuring loop itself costs next to nothing.
        const NAP: Duration = Duration::from_millis(100);
        const MB: f32 = 1024.0 * 1024.0;
        unsafe { OleInitialize(None).expect("OLE") };
        let _queue = render::dispatcher_queue().expect("queue");
        let before = usage().1;
        let cfg = DockConfig { hide_taskbar: false, reserve_space: false, ..DockConfig::default() };
        let (mut stage, windows) = offscreen(cfg).expect("dock");
        let run = |stage: &mut Stage, time: Duration| {
            let start = Instant::now();
            while start.elapsed() < time {
                window::pump();
                while let Some(e) = window::next() {
                    // Anything else would react to the desktop.
                    if matches!(e, Event::Worker | Event::Timer(window::TIMER_SECOND)) {
                        stage.handle(e);
                    }
                }
                stage.frame();
                std::thread::sleep(NAP);
            }
        };
        run(&mut stage, SETTLE);
        let (cpu, memory) = usage();
        run(&mut stage, IDLE);
        let spent = usage().0 - cpu;
        println!("memory: {:.1} MB private, {:.1} MB of it the Dock", memory as f32 / MB, (memory - before) as f32 / MB);
        println!("idle CPU: {spent:?} in {IDLE:?} ({:.3}% of one core)", spent.as_secs_f32() / IDLE.as_secs_f32() * 100.0);
        std::mem::drop(stage);
        for h in windows {
            unsafe { DestroyWindow(h).expect("window") };
        }
    }

    /// `cargo test --release -p lumen -- --ignored --nocapture dock_frame_cost`, best run while
    /// the machine is busy.
    #[test]
    #[ignore = "prints this machine's numbers; shows no window"]
    fn dock_frame_cost() {
        const SETTLE: Duration = Duration::from_secs(4);
        const FRAMES: usize = 1440;
        /// Frames for the mouse to cross the row once.
        const SWEEP: usize = 144;
        unsafe {
            OleInitialize(None).expect("OLE");
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL).expect("priority");
        }
        let _queue = render::dispatcher_queue().expect("queue");
        let cfg = DockConfig { hide_taskbar: false, reserve_space: false, ..DockConfig::default() };
        let (mut stage, windows) = offscreen(cfg).expect("dock");
        stage.hold_still();
        let start = Instant::now();
        while start.elapsed() < SETTLE {
            window::pump();
            while let Some(e) = window::next() {
                if e == Event::Worker {
                    stage.handle(e);
                }
            }
            stage.frame();
            std::thread::sleep(FRAME);
        }
        let (mut work, mut apart) = (Vec::with_capacity(FRAMES), Vec::with_capacity(FRAMES));
        let mut last = Instant::now();
        let mut clock = FrameClock::new();
        for n in 0..FRAMES {
            let start = Instant::now();
            stage.draw_hovered((n % SWEEP) as f32 / SWEEP as f32).expect("frame");
            window::pump();
            work.push(start.elapsed().as_secs_f32() * 1000.0);
            clock.wait();
            let now = Instant::now();
            apart.push((now - std::mem::replace(&mut last, now)).as_secs_f32() * 1000.0);
        }
        // The first crossing paints labels and large icons; later ones reuse them.
        let (first, later) = work.split_at_mut(SWEEP);
        println!("magnify: first pass work {}", summary(first));
        println!("magnify: then work {}, apart {}", summary(later), summary(&mut apart[SWEEP..]));
        std::mem::drop(stage);
        for h in windows {
            unsafe { DestroyWindow(h).expect("window") };
        }
    }

    #[test]
    fn a_frame_without_news_does_not_end_a_movement() {
        let (mut motion, start) = (Motion::default(), Instant::now());
        assert!(!motion.goes_on(false, start), "nothing has moved yet");
        assert!(motion.goes_on(true, start));
        assert!(motion.goes_on(false, start + Duration::from_millis(7)));
        assert!(motion.goes_on(true, start + Duration::from_millis(14)));
        assert!(motion.goes_on(false, start + Duration::from_millis(14) + LINGER / 2));
        assert!(!motion.goes_on(false, start + Duration::from_millis(14) + LINGER));
    }

    #[test]
    fn requests_reach_the_owner_in_order() {
        let shared = Arc::new(Shared { out: Mutex::default(), config: Mutex::default(), notify: 0, msg: 0, offscreen: false });
        let dock = Dock { hwnd: 0, thread: None, shared: shared.clone() };
        locked(&shared.out).extend([Out::Launcher, Out::Settings]);
        assert!(matches!(dock.take()[..], [Out::Launcher, Out::Settings]));
        assert!(dock.take().is_empty());
    }
}
