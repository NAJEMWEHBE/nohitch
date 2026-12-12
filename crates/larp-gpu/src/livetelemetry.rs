//! The live telemetry bridge: each present of the title's frames pushes one
//! [`TelemetrySample`] into a static single-producer ring
//! ([`larp_core::telemetry::TelemetryRing`], 1024 samples), and a thread of
//! ours at the lowest priority drains it and writes the reports.
//!
//! The render thread's side ([`Producer::push`]) is a handful of atomic
//! loads and one slot store: no lock, no allocation, no system call. The
//! one producer is handed to the presenter when it is made
//! ([`Producer::take`]) and lives in it, behind the presenter's own lock.
//!
//! The reporting thread ([`Emitter`]) wakes four times a second. When
//! samples came in it writes `telemetry.v1.json` (`nohitch.telemetry.v1`:
//! the statistics of the last [`WINDOW`] frames and the newest sample) and,
//! for a frame over [`STALL_MS`], `stall.v1.json` (`nohitch.stall.v1`: the
//! frame and what the stall most likely is), each replaced whole
//! ([`write_atomic_snapshot`]), into `NOHITCH_STATE_DIR` or
//! `%LOCALAPPDATA%\NoHitch`. When none came in (the ring idle: a title in a
//! menu that does not present, a paused run) it writes nothing, unless the
//! input poll has published what it sees ([`publish_input`]): then the
//! report is written each period with the window as it was and the
//! optional `input` fields as they are now, frames or not. At the
//! run's end [`shutdown`] wakes it at once for a last flush and joins it.
//!
//! On by default; `NOHITCH_TELEMETRY=0` turns it off (no producer is handed
//! out, no thread is started).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use larp_core::telemetry::{InputFamily, InputPad, InputTelemetry, SdlTypes};
use larp_core::telemetry::{
    STALL_FILE, StallInputs, StallReport, TELEMETRY_FILE, TelemetryConsumer, TelemetryProducer, TelemetryRing,
    TelemetrySample, TelemetrySnapshot, WarningFlags, write_atomic_snapshot,
};

/// What the Runtime's input sees, for the reports: written by `larp-hle`'s
/// input poll when it changes ([`publish_input`]), read by the reporting
/// thread each period. `larp-gpu` does not depend on `larp-hle`; this cell
/// is the bridge.
pub struct InputCell(Mutex<Option<InputTelemetry>>);

impl InputCell {
    pub const fn new() -> Self {
        InputCell(Mutex::new(None))
    }

    /// Stores `state` unless the reader holds the cell right now: never
    /// waits. False when not stored (the caller tries again next poll).
    pub fn publish(&self, state: InputTelemetry) -> bool {
        match self.0.try_lock() {
            Ok(mut cell) => {
                *cell = Some(state);
                true
            }
            Err(std::sync::TryLockError::Poisoned(e)) => {
                *e.into_inner() = Some(state);
                true
            }
            Err(std::sync::TryLockError::WouldBlock) => false,
        }
    }

    /// A copy of the newest state, the lock released before it is used.
    pub fn read(&self) -> Option<InputTelemetry> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Default for InputCell {
    fn default() -> Self {
        InputCell::new()
    }
}

static INPUT: InputCell = InputCell::new();

/// The input poll's state for the reports (see [`InputCell::publish`]).
pub fn publish_input(state: InputTelemetry) -> bool {
    INPUT.publish(state)
}

fn live_input() -> Option<InputTelemetry> {
    INPUT.read()
}

/// The ring's capacity: four seconds of frames at 240 Hz, sixteen at 60.
pub(crate) const RING: usize = 1024;

/// The frames the report's statistics cover (the newest).
pub(crate) const WINDOW: usize = 1024;

/// A frame longer than this is a stall: reported on its own.
pub(crate) const STALL_MS: u32 = 50;

/// How often the reporting thread looks at the ring.
const PERIOD: Duration = Duration::from_millis(250);

static SAMPLES: TelemetryRing<RING> = TelemetryRing::new();

/// When the bridge started: sample times count from here.
static START: OnceLock<Instant> = OnceLock::new();

/// The last present's result (0: S_OK), for the samples' warnings and the
/// stall report ([`note_present`]).
static LAST_HR: AtomicU32 = AtomicU32::new(0);

/// Whether the presented window still exists, as the last present found.
static WINDOW_ALIVE: AtomicBool = AtomicBool::new(true);

/// A present returned `hr` (as `u32`) on a window that is (or is not)
/// still there: kept for the next sample and stall report. Two stores.
pub(crate) fn note_present(hr: u32, window_alive: bool) {
    LAST_HR.store(hr, Relaxed);
    WINDOW_ALIVE.store(window_alive, Relaxed);
}

/// The render thread's handle on the ring.
pub(crate) struct Producer {
    tx: TelemetryProducer<'static, RING>,
    start: Instant,
    frame: u64,
}

impl Producer {
    /// The ring's one producer, and the reporting thread started, where
    /// telemetry is on (`NOHITCH_TELEMETRY`) and a state folder is known;
    /// `None` otherwise or once handed out.
    pub(crate) fn take() -> Option<Producer> {
        let enabled = larp_core::telemetry::telemetry_enabled(
            std::env::var(larp_core::telemetry::TELEMETRY_VAR).ok().as_deref(),
        );
        if !enabled {
            tracing::info!("telemetry: off (NOHITCH_TELEMETRY)");
            return None;
        }
        let Some(dir) = larp_core::telemetry::state_dir_from_env() else {
            tracing::info!("telemetry: off (no NOHITCH_STATE_DIR and no LOCALAPPDATA)");
            return None;
        };
        let (tx, rx) = SAMPLES.split()?;
        let start = *START.get_or_init(Instant::now);
        let spawned = spawn_reporter(&STOP, PERIOD, Emitter::new(dir, rx, start), Context::live, true);
        match spawned {
            Ok(handle) => {
                *REPORTER.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                tracing::info!("telemetry: live, written every {PERIOD:?} while frames come in");
            }
            Err(e) => {
                tracing::warn!(%e, "telemetry: no reporting thread; off");
                return None;
            }
        }
        Some(Producer { tx, start, frame: 0 })
    }

    /// A frame was presented at `now`, `frame_time` after the one before
    /// (`None` for the first): its sample goes into the ring, or is counted
    /// as dropped when the ring is full. No lock, no allocation.
    pub(crate) fn push(&mut self, now: Instant, frame_time: Option<Duration>) {
        self.frame += 1;
        let sample = sample(self.frame, now.saturating_duration_since(self.start), frame_time);
        self.tx.push(sample);
    }
}

/// How the reporting thread is told to stop: a flag and a condition
/// variable, so a stop wakes it at once rather than after its period.
pub(crate) struct Stopper {
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl Stopper {
    pub(crate) const fn new() -> Self {
        Stopper { stopped: Mutex::new(false), wake: Condvar::new() }
    }

    /// Waits up to `period`, or until stopped: true once stopped.
    fn wait(&self, period: Duration) -> bool {
        let guard = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = self.wake.wait_timeout_while(guard, period, |stopped| !*stopped).unwrap_or_else(|e| e.into_inner());
        *guard
    }

    fn stop(&self) {
        *self.stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.wake.notify_all();
    }
}

/// The process's reporting thread's stop, and its handle once started.
static STOP: Stopper = Stopper::new();
static REPORTER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// What [`shutdown`] waits for the reporting thread's last flush, at most.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(2);

/// Starts the reporting thread: every `period` (or at once when `stop`
/// says so) it flushes `emitter` with `context()`; stopped, it flushes one
/// last time (the samples of the last period are written whole) and ends.
pub(crate) fn spawn_reporter<const N: usize>(
    stop: &'static Stopper,
    period: Duration,
    mut emitter: Emitter<'static, N>,
    context: fn() -> Context,
    lowest: bool,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("nohitch-telemetry".into()).spawn(move || {
        if lowest {
            lower_priority();
        }
        loop {
            let stopped = stop.wait(period);
            emitter.flush(&context());
            if stopped {
                break;
            }
        }
    })
}

/// Stops the reporting thread of `stop`, lets it flush one last time and
/// joins it, waiting `limit` at most (then it is left to the process's
/// end). True if it ended in time (or there was none).
pub(crate) fn stop_reporter(stop: &Stopper, handle: Option<JoinHandle<()>>, limit: Duration) -> bool {
    stop.stop();
    let Some(handle) = handle else {
        return true;
    };
    let until = Instant::now() + limit;
    while !handle.is_finished() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    handle.join().is_ok()
}

/// At the run's end: the reporting thread is woken, writes what came in
/// since its last flush (each report replaced whole, no temporary file
/// left), and is joined ([`SHUTDOWN_LIMIT`] at most). Later calls do
/// nothing; with telemetry off, nothing at all.
pub fn shutdown() -> bool {
    let handle = REPORTER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let ended = stop_reporter(&STOP, handle, SHUTDOWN_LIMIT);
    if !ended {
        tracing::warn!("telemetry: the reporting thread did not end in time; left to the process's end");
    }
    ended
}

/// The sample of frame `frame` presented `at` after the bridge's start:
/// the frame's time and what the layer knows of it now (each an atomic
/// load).
fn sample(frame: u64, at: Duration, frame_time: Option<Duration>) -> TelemetrySample {
    let mut warnings = WarningFlags::NONE;
    // Failure codes have the top bit set; success codes (occluded) do not.
    if (LAST_HR.load(Relaxed) as i32) < 0 {
        warnings.insert(WarningFlags::PRESENT_FAILED);
    }
    if SAMPLES.dropped_samples() > 0 {
        warnings.insert(WarningFlags::SAMPLES_DROPPED);
    }
    let generated = crate::dlssfg::generated_each();
    let frame_time_us = frame_time.map_or(0, |t| t.as_micros().min(u128::from(u32::MAX)) as u32);
    TelemetrySample {
        frame,
        timestamp_us: at.as_micros().min(u128::from(u64::MAX)) as u64,
        frame_time_us,
        pso_queue: crate::pipeline::making().min(u64::from(u32::MAX)) as u32,
        warnings,
        upscaler: match crate::dlss::upscaler() {
            crate::dlss::OWN => larp_core::telemetry::UpscalerMode::Off,
            crate::dlss::DLSS => larp_core::telemetry::UpscalerMode::Dlss,
            crate::dlss::FSR => larp_core::telemetry::UpscalerMode::Fsr,
            _ => larp_core::telemetry::UpscalerMode::Other,
        },
        present: if crate::host::tearing() {
            larp_core::telemetry::PresentMode::AllowTearing
        } else {
            larp_core::telemetry::PresentMode::Immediate
        },
        generated_frames: generated.min(u32::from(u8::MAX)) as u8,
        ..TelemetrySample::ZERO
    }
}

/// What the reporting thread reads besides the samples: for the stall
/// report and the target frame time. [`Context::live`] reads the layer's.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Context {
    pub target_ms: f64,
    pub last_hr: u32,
    pub window_alive: bool,
    pub compiles_queued: u32,
    /// Pipelines compiling now, by workers and title threads.
    pub compiles_in_flight: u32,
    /// How many may compile at once now (0 before any worker started).
    pub compile_slots: u32,
    pub commit_avail_bytes: u64,
}

impl Context {
    fn live() -> Context {
        let commit = commit_available();
        Context::from_counts(
            crate::frame::interval_us() as f64 / 1000.0,
            LAST_HR.load(Relaxed),
            WINDOW_ALIVE.load(Relaxed),
            crate::pipeline::host_counts(),
            crate::pipeline::compile_slots_now(commit),
            commit,
        )
    }

    /// From the pipeline counts `counts` ([`crate::pipeline::host_counts`]:
    /// made, loaded, compiling now, queued) and the compile slots `slots`:
    /// each an atomic load, no lock.
    pub(crate) fn from_counts(
        target_ms: f64,
        last_hr: u32,
        window_alive: bool,
        counts: [u64; 4],
        slots: u64,
        commit_avail_bytes: u64,
    ) -> Context {
        let narrow = |n: u64| n.min(u64::from(u32::MAX)) as u32;
        Context {
            target_ms,
            last_hr,
            window_alive,
            compiles_queued: narrow(counts[3]),
            compiles_in_flight: narrow(counts[2]),
            compile_slots: narrow(slots),
            commit_avail_bytes,
        }
    }
}

/// What the PC can still commit, in bytes (`ullAvailPageFile`); `u64::MAX`
/// if the system does not say.
fn commit_available() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a plain query into our structure, its size set.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut status) != 0 { status.ullAvailPageFile } else { u64::MAX }
    }
}

/// The reporting thread at the lowest priority: it never takes time from
/// the title's threads.
fn lower_priority() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
    // SAFETY: this thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
}

/// What one [`Emitter::flush`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Flushed {
    /// Samples taken from the ring.
    pub samples: usize,
    pub telemetry_written: bool,
    pub stall_written: bool,
}

/// The reporting side: the ring's consumer, the last [`WINDOW`] samples,
/// and where the reports go.
pub(crate) struct Emitter<'a, const N: usize> {
    dir: PathBuf,
    rx: TelemetryConsumer<'a, N>,
    ring: &'a TelemetryRing<N>,
    start: Instant,
    window: VecDeque<TelemetrySample>,
    /// Reused for each drain.
    drained: Vec<TelemetrySample>,
    /// The folder was made (or found).
    made_dir: bool,
    /// Reports that could not be written, said once.
    warned: bool,
    /// The latest telemetry and stall reports not written yet: tried again
    /// at every flush until written or replaced by a newer one.
    unwritten: [Option<String>; 2],
    /// What input sees now, `None` until it has said: with a state, a
    /// report is written every period, frames or not.
    input: fn() -> Option<InputTelemetry>,
}

impl Emitter<'static, RING> {
    fn new(dir: PathBuf, rx: TelemetryConsumer<'static, RING>, start: Instant) -> Self {
        Emitter::with_ring(dir, rx, &SAMPLES, start).with_input(live_input)
    }
}

impl<'a, const N: usize> Emitter<'a, N> {
    pub(crate) fn with_ring(dir: PathBuf, rx: TelemetryConsumer<'a, N>, ring: &'a TelemetryRing<N>, start: Instant) -> Self {
        Emitter {
            dir,
            rx,
            ring,
            start,
            window: VecDeque::with_capacity(WINDOW),
            drained: Vec::with_capacity(N),
            made_dir: false,
            warned: false,
            unwritten: [None, None],
            input: || None,
        }
    }

    /// Reads the input state for each report from `input`.
    pub(crate) fn with_input(mut self, input: fn() -> Option<InputTelemetry>) -> Self {
        self.input = input;
        self
    }

    /// Takes what came into the ring; with anything, writes the telemetry
    /// report, and the stall report for the longest frame over
    /// [`STALL_MS`] among them. A report that could not be written is
    /// tried again at the next flush, new samples or not. With nothing new
    /// and nothing left unwritten, nothing at all, unless input has said
    /// what it sees: then the report is written again with the window's
    /// frames as they were and the input as it is now (so the Control
    /// Deck's device badge follows loading screens and pauses, and a
    /// report exists before the first frame).
    pub(crate) fn flush(&mut self, context: &Context) -> Flushed {
        self.drained.clear();
        let samples = self.rx.drain_into(&mut self.drained);
        let input = (self.input)();
        if samples == 0 {
            if let Some(input) = input {
                let taken_us = self.start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                let window: Vec<TelemetrySample> = self.window.iter().copied().collect();
                let mut snapshot =
                    TelemetrySnapshot::from_samples(&window, context.target_ms, self.ring.dropped_samples(), taken_us);
                snapshot.input = Some(input);
                self.unwritten[0] = Some(snapshot.to_json());
            } else if self.unwritten.iter().all(Option::is_none) {
                return Flushed::default();
            }
            let [telemetry_written, stall_written] = self.write_unwritten();
            return Flushed { samples, telemetry_written, stall_written };
        }
        let mut longest: Option<TelemetrySample> = None;
        for s in &self.drained {
            if self.window.len() == WINDOW {
                self.window.pop_front();
            }
            self.window.push_back(*s);
            if s.frame_time_us > STALL_MS * 1000 && longest.is_none_or(|l| s.frame_time_us > l.frame_time_us) {
                longest = Some(*s);
            }
        }
        let taken_us = self.start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        let window: Vec<TelemetrySample> = self.window.iter().copied().collect();
        let mut snapshot =
            TelemetrySnapshot::from_samples(&window, context.target_ms, self.ring.dropped_samples(), taken_us);
        snapshot.input = input;
        self.unwritten[0] = Some(snapshot.to_json());
        if let Some(s) = longest {
            let report = StallReport {
                taken_us,
                frame: s.frame,
                stalled_ms: u64::from(s.frame_time_us) / 1000,
                inputs: StallInputs {
                    fence_stuck_ms: 0,
                    last_hr: context.last_hr,
                    compiles_in_flight: context.compiles_in_flight,
                    compile_slots: context.compile_slots,
                    compiles_queued: context.compiles_queued,
                    window_alive: context.window_alive,
                    commit_avail_bytes: context.commit_avail_bytes,
                    audio_idle_ms: 0,
                },
            };
            self.unwritten[1] = Some(report.to_json());
        }
        let [telemetry_written, stall_written] = self.write_unwritten();
        Flushed { samples, telemetry_written, stall_written }
    }

    /// Writes the reports not written yet: which of the two were written now.
    fn write_unwritten(&mut self) -> [bool; 2] {
        if !self.made_dir {
            self.made_dir = std::fs::create_dir_all(&self.dir).is_ok();
        }
        let mut written = [false; 2];
        for (i, name) in [TELEMETRY_FILE, STALL_FILE].into_iter().enumerate() {
            if let Some(json) = self.unwritten[i].take() {
                written[i] = self.write(name, &json);
                if !written[i] {
                    self.unwritten[i] = Some(json);
                }
            }
        }
        written
    }

    fn write(&mut self, name: &str, json: &str) -> bool {
        let path: PathBuf = Path::new(&self.dir).join(name);
        match write_atomic_snapshot(&path, json.as_bytes()) {
            Ok(()) => true,
            Err(e) => {
                if !std::mem::replace(&mut self.warned, true) {
                    tracing::warn!(%e, path = %path.display(), "telemetry: a report could not be written (said once)");
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nohitch-live-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn timed(frame: u64, us: u32) -> TelemetrySample {
        TelemetrySample { frame, frame_time_us: us, ..TelemetrySample::ZERO }
    }

    fn calm() -> Context {
        Context {
            target_ms: 16.667,
            last_hr: 0,
            window_alive: true,
            compiles_queued: 0,
            compiles_in_flight: 0,
            compile_slots: 0,
            commit_avail_bytes: 8 << 30,
        }
    }

    #[test]
    fn saturated_compiles_name_the_stall_from_real_counts() {
        let ring = TelemetryRing::<16>::new();
        let (mut tx, rx) = ring.split().unwrap();
        let dir = temp_dir("saturation");
        let mut e = Emitter::with_ring(dir.clone(), rx, &ring, Instant::now());
        // The pipeline counts as `host_counts` gives them: 100 made, 20
        // loaded, 6 compiling now, 40 queued; 6 slots: every slot busy.
        let ctx = Context::from_counts(16.667, 0, true, [100, 20, 6, 40], 6, 8 << 30);
        assert_eq!((ctx.compiles_in_flight, ctx.compile_slots, ctx.compiles_queued), (6, 6, 40));
        tx.push(timed(1, 80_000));
        assert!(e.flush(&ctx).stall_written);
        let stall = std::fs::read_to_string(dir.join("stall.v1.json")).unwrap();
        assert!(stall.contains(r#""kind":"shader_compile_saturation""#), "{stall}");
        assert!(stall.contains(r#""compiles_in_flight":6"#) && stall.contains(r#""compile_slots":6"#), "{stall}");
        // A free slot: no saturation.
        let ctx = Context::from_counts(16.667, 0, true, [100, 20, 5, 40], 6, 8 << 30);
        tx.push(timed(2, 80_000));
        assert!(e.flush(&ctx).stall_written);
        let stall = std::fs::read_to_string(dir.join("stall.v1.json")).unwrap();
        assert!(!stall.contains("shader_compile_saturation"), "{stall}");
        // Counts past u32 are held to it.
        let ctx = Context::from_counts(0.0, 0, true, [0, 0, u64::MAX, u64::MAX], u64::MAX, 0);
        assert_eq!((ctx.compiles_in_flight, ctx.compile_slots, ctx.compiles_queued), (u32::MAX, u32::MAX, u32::MAX));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shutdown_wakes_at_once_flushes_last_samples_and_joins() {
        static RING_T: TelemetryRing<64> = TelemetryRing::new();
        static STOP_T: Stopper = Stopper::new();
        let (mut tx, rx) = RING_T.split().unwrap();
        let dir = temp_dir("shutdown");
        let emitter = Emitter::with_ring(dir.clone(), rx, &RING_T, Instant::now());
        // A period far longer than the test: only the stop can wake it.
        let handle = spawn_reporter(&STOP_T, Duration::from_secs(600), emitter, calm, false).unwrap();
        for k in 1..=5 {
            assert!(tx.push(timed(k, 16_667)));
        }
        let asked = Instant::now();
        assert!(stop_reporter(&STOP_T, Some(handle), Duration::from_secs(5)), "not joined");
        assert!(asked.elapsed() < Duration::from_secs(2), "woke late: {:?}", asked.elapsed());
        // The last samples were written, whole, and nothing temporary left.
        let json = std::fs::read_to_string(dir.join("telemetry.v1.json")).unwrap();
        assert!(json.contains(r#""frames":5,"#) && json.contains(r#""last":{"frame":5,"#), "{json}");
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|d| d.file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from("telemetry.v1.json")]);
        assert!(!names.iter().any(|n| n.to_string_lossy().ends_with(".tmp")));
        // A second stop, with no thread: at once.
        assert!(stop_reporter(&STOP_T, None, Duration::ZERO));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shutdown_without_a_thread_returns_at_once() {
        // Telemetry never started in tests: no handle, nothing to join.
        assert!(shutdown());
        assert!(shutdown());
    }

    #[test]
    fn an_idle_ring_writes_nothing() {
        let ring = TelemetryRing::<16>::new();
        let (_tx, rx) = ring.split().unwrap();
        let dir = temp_dir("idle");
        let mut e = Emitter::with_ring(dir.clone(), rx, &ring, Instant::now());
        assert_eq!(e.flush(&calm()), Flushed::default());
        // Not even the folder.
        assert!(!dir.exists());
    }

    fn pad_input() -> InputTelemetry {
        InputTelemetry {
            active_family: InputFamily::PlayStation,
            mode: "auto",
            prompt_profile: "auto",
            pads: vec![InputPad { family: InputFamily::PlayStation, name: "DualSense Wireless Controller".into() }],
            sdl_types: SdlTypes::Ok,
        }
    }

    #[test]
    fn input_state_is_written_before_the_first_frame() {
        let ring = TelemetryRing::<16>::new();
        let (_tx, rx) = ring.split().unwrap();
        let dir = temp_dir("input-first");
        let mut e = Emitter::with_ring(dir.clone(), rx, &ring, Instant::now()).with_input(|| Some(pad_input()));
        let f = e.flush(&calm());
        assert_eq!(f, Flushed { samples: 0, telemetry_written: true, stall_written: false });
        let json = std::fs::read_to_string(dir.join("telemetry.v1.json")).unwrap();
        assert!(json.contains(r#""frames":0,"#) && json.contains(r#""last":null,"#), "{json}");
        assert!(json.contains(r#""input":{"active_family":"playstation","#), "{json}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_period_with_no_frame_keeps_the_frames_and_updates_the_input() {
        let ring = TelemetryRing::<16>::new();
        let (mut tx, rx) = ring.split().unwrap();
        let dir = temp_dir("input-idle");
        static FAMILY: AtomicU32 = AtomicU32::new(0);
        let read = || {
            let mut s = pad_input();
            if FAMILY.load(Relaxed) == 1 {
                s.active_family = InputFamily::Xbox;
            }
            Some(s)
        };
        let mut e = Emitter::with_ring(dir.clone(), rx, &ring, Instant::now()).with_input(read);
        for k in 1..=3 {
            tx.push(timed(k, 16_667));
        }
        assert!(e.flush(&calm()).telemetry_written);
        // No frame came in (a loading screen); the player picked up the Xbox pad.
        FAMILY.store(1, Relaxed);
        let f = e.flush(&calm());
        assert_eq!(f, Flushed { samples: 0, telemetry_written: true, stall_written: false });
        let json = std::fs::read_to_string(dir.join("telemetry.v1.json")).unwrap();
        // The frames are those of the window, not a reset: the Deck's graph does not drop out.
        assert!(json.contains(r#""frames":3,"#) && json.contains(r#""last":{"frame":3,"#), "{json}");
        assert!(json.contains(r#""input":{"active_family":"xbox","#), "{json}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_input_cell_holds_the_newest_state() {
        let cell = InputCell::new();
        assert_eq!(cell.read(), None);
        assert!(cell.publish(pad_input()));
        assert_eq!(cell.read(), Some(pad_input()));
        let mut xbox = pad_input();
        xbox.active_family = InputFamily::Xbox;
        // Held by the reader: the poll thread does not wait, and says so.
        {
            let _held = cell.0.lock().unwrap();
            assert!(!cell.publish(xbox.clone()));
        }
        assert!(cell.publish(xbox.clone()));
        assert_eq!(cell.read(), Some(xbox));
    }

    #[test]
    fn frames_write_the_telemetry_report_whole() {
        let ring = TelemetryRing::<64>::new();
        let (mut tx, rx) = ring.split().unwrap();
        let dir = temp_dir("telemetry");
        let mut e = Emitter::with_ring(dir.clone(), rx, &ring, Instant::now());
        for k in 1..=10 {
            assert!(tx.push(timed(k, 16_667)));
        }
        let f = e.flush(&calm());
        assert_eq!(f, Flushed { samples: 10, telemetry_written: true, stall_written: false });
        let json = std::fs::read_to_string(dir.join("telemetry.v1.json")).unwrap();
        assert!(json.starts_with(r#"{"schema":"nohitch.telemetry.v1","#), "{json}");
        assert!(json.contains(r#""frames":10,"#), "{json}");
        assert!(json.contains(r#""target_ms":16.667"#), "{json}");
        assert!(json.contains(r#""last":{"frame":10,"#), "{json}");
        assert!(!dir.join("stall.v1.json").exists());
        // Nothing new: the report is left as it was.
        assert_eq!(e.flush(&calm()).samples, 0);
        assert_eq!(std::fs::read_to_string(dir.join("telemetry.v1.json")).unwrap(), json);
        // No temporary files left beside it.
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|d| d.file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from("telemetry.v1.json")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_frame_over_50_ms_writes_the_stall_report() {
        let ring = TelemetryRing::<64>::new();
        let (mut tx, rx) = ring.split().unwrap();
        let dir = temp_dir("stall");
        let mut e = Emitter::with_ring(dir.clone(), rx, &ring, Instant::now());
        // Exactly 50 ms is no stall.
        tx.push(timed(1, 16_667));
        tx.push(timed(2, 50_000));
        assert!(!e.flush(&calm()).stall_written);
        // 51 ms and 120 ms: the longest is reported.
        tx.push(timed(3, 51_000));
        tx.push(timed(4, 120_000));
        tx.push(timed(5, 16_667));
        let ctx = Context { window_alive: false, ..calm() };
        let f = e.flush(&ctx);
        assert!(f.telemetry_written && f.stall_written, "{f:?}");
        let stall = std::fs::read_to_string(dir.join("stall.v1.json")).unwrap();
        assert!(stall.starts_with(r#"{"schema":"nohitch.stall.v1","#), "{stall}");
        assert!(stall.contains(r#""frame":4,"stalled_ms":120,"#), "{stall}");
        assert!(stall.contains(r#""kind":"dead_hwnd_sleep""#), "{stall}");
        assert!(stall.contains(r#""window_alive":false"#), "{stall}");
        // A removed device names a GPU hang.
        tx.push(timed(6, 2_000_000));
        let ctx = Context { last_hr: larp_core::telemetry::DXGI_ERROR_DEVICE_REMOVED, ..calm() };
        assert!(e.flush(&ctx).stall_written);
        let stall = std::fs::read_to_string(dir.join("stall.v1.json")).unwrap();
        assert!(stall.contains(r#""kind":"gpu_hang""#) && stall.contains("DXGI_ERROR_DEVICE_REMOVED"), "{stall}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_window_keeps_the_newest_frames() {
        let ring = TelemetryRing::<2048>::new();
        let (mut tx, rx) = ring.split().unwrap();
        let dir = temp_dir("window");
        let mut e = Emitter::with_ring(dir.clone(), rx, &ring, Instant::now());
        for k in 1..=(WINDOW as u64 + 500) {
            tx.push(timed(k, 10_000));
        }
        assert_eq!(e.flush(&calm()).samples, WINDOW + 500);
        assert_eq!(e.window.len(), WINDOW);
        assert_eq!(e.window.front().unwrap().frame, 501);
        let json = std::fs::read_to_string(dir.join("telemetry.v1.json")).unwrap();
        assert!(json.contains(&format!(r#""frames":{WINDOW},"#)), "{json}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unwritable_folder_is_said_once_and_does_not_panic() {
        let ring = TelemetryRing::<8>::new();
        let (mut tx, rx) = ring.split().unwrap();
        // A file where the folder should be.
        let blocker = temp_dir("blocked");
        std::fs::write(&blocker, b"x").unwrap();
        let mut e = Emitter::with_ring(blocker.join("sub"), rx, &ring, Instant::now());
        tx.push(timed(1, 100_000));
        let f = e.flush(&calm());
        assert_eq!(f, Flushed { samples: 1, telemetry_written: false, stall_written: false });
        assert!(e.warned);
        std::fs::remove_file(&blocker).unwrap();
    }

    #[test]
    fn samples_carry_the_frame_its_time_and_present_warnings() {
        note_present(0, true);
        let s = sample(7, Duration::from_millis(1500), Some(Duration::from_micros(16_667)));
        assert_eq!((s.frame, s.timestamp_us, s.frame_time_us), (7, 1_500_000, 16_667));
        assert!(!s.warnings.contains(WarningFlags::PRESENT_FAILED));
        // The first frame has no time.
        assert_eq!(sample(1, Duration::ZERO, None).frame_time_us, 0);
        // A failed present is flagged; occluded (a success code) is not.
        note_present(larp_core::telemetry::DXGI_ERROR_DEVICE_HUNG, true);
        assert!(sample(8, Duration::ZERO, None).warnings.contains(WarningFlags::PRESENT_FAILED));
        note_present(larp_core::telemetry::DXGI_STATUS_OCCLUDED, true);
        assert!(!sample(9, Duration::ZERO, None).warnings.contains(WarningFlags::PRESENT_FAILED));
        note_present(0, true);
    }

    #[test]
    fn pushing_never_allocates_or_blocks_and_counts_drops() {
        // The producer's push is a store into a fixed slot: a full ring only
        // counts. (The process-wide ring is not used here.)
        let ring = TelemetryRing::<4>::new();
        let (mut tx, _rx) = ring.split().unwrap();
        for k in 0..10 {
            tx.push(timed(k, 1));
        }
        assert_eq!(ring.dropped_samples(), 6);
        assert_eq!(ring.len(), 4);
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn a_stall_report_that_could_not_be_written_is_written_at_a_later_flush() {
        let ring = TelemetryRing::<16>::new();
        let (mut tx, rx) = ring.split().unwrap();
        let dir = std::env::temp_dir().join(format!("nohitch-live-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&dir);
        // A file where the folder goes: every write fails.
        std::fs::write(&dir, b"in the way").unwrap();
        let mut e = Emitter::with_ring(dir.clone(), rx, &ring, Instant::now());
        let ctx = Context::from_counts(16.667, 0, true, [0, 0, 0, 0], 6, 8 << 30);
        tx.push(TelemetrySample { frame: 1, frame_time_us: 80_000, ..TelemetrySample::ZERO });
        let first = e.flush(&ctx);
        assert!(!first.stall_written && !first.telemetry_written);
        // The way is clear; no new frame comes.
        std::fs::remove_file(&dir).unwrap();
        let second = e.flush(&ctx);
        assert!(second.stall_written, "the stall of frame 1 was lost");
        assert!(second.telemetry_written, "the telemetry report was lost");
        let stall = std::fs::read_to_string(dir.join("stall.v1.json")).unwrap();
        assert!(stall.contains(r#""frame":1"#), "{stall}");
        // Written once: nothing more to retry.
        assert_eq!(e.flush(&ctx), Flushed::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
