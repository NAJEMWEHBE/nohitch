//! Frame telemetry and stall diagnostics, with no allocation on the
//! render thread.
//!
//! * [`TelemetrySample`]: one frame's figures, a plain 64-byte value
//!   (`Copy`, nothing to drop) so a frame costs one cache line.
//! * [`TelemetryRing`]: a single-producer, single-consumer ring of samples.
//!   The render thread pushes ([`TelemetryProducer::push`]) and never
//!   blocks or allocates: when the ring is full the sample is counted in
//!   [`TelemetryRing::dropped_samples`] and let go. A reporting thread pops
//!   ([`TelemetryConsumer::pop`]).
//! * Frame-time statistics: [`compute_percentile_low_fps`] (the 1% and
//!   0.1% lows, time-weighted as CapFrameX computes them) and
//!   [`compute_p95_jitter_ms`].
//! * Reports: [`TelemetrySnapshot::to_json`] (`nohitch.telemetry.v1`) and
//!   [`StallReport::to_json`] (`nohitch.stall.v1`), written by hand with
//!   fixed number formatting so the same figures always give the same
//!   bytes, and [`write_atomic_snapshot`], which never leaves a half file
//!   under the report's name.
//! * Stalls: [`classify_stall`] names the likely cause of a stall from its
//!   measurements, and [`describe_dxgi_code`] names the DXGI result codes a
//!   present or a device call returns.

use std::cell::UnsafeCell;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// The schema names written into every report.
pub const TELEMETRY_SCHEMA: &str = "nohitch.telemetry.v1";
pub const STALL_SCHEMA: &str = "nohitch.stall.v1";

/// The file names the live bridge writes each report under, in the state
/// folder ([`resolve_state_dir`]).
pub const TELEMETRY_FILE: &str = "telemetry.v1.json";
pub const STALL_FILE: &str = "stall.v1.json";

/// The environment variables the live bridge reads: the state folder, and
/// whether telemetry runs at all ([`telemetry_enabled`]).
pub const STATE_DIR_VAR: &str = "NOHITCH_STATE_DIR";
pub const TELEMETRY_VAR: &str = "NOHITCH_TELEMETRY";

/// Where reports are written: `NOHITCH_STATE_DIR` when set and not empty,
/// else `%LOCALAPPDATA%\NoHitch`; `None` when neither is known (nothing is
/// written then).
pub fn resolve_state_dir(state_dir: Option<std::ffi::OsString>, local_app_data: Option<std::ffi::OsString>) -> Option<PathBuf> {
    if let Some(dir) = state_dir.filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    local_app_data.filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join("NoHitch"))
}

/// [`resolve_state_dir`] from this process's environment.
pub fn state_dir_from_env() -> Option<PathBuf> {
    resolve_state_dir(std::env::var_os(STATE_DIR_VAR), std::env::var_os("LOCALAPPDATA"))
}

/// Whether live telemetry runs, from `NOHITCH_TELEMETRY`: on unless it says
/// `0`, `off`, `false` or `no` (any case). On by default, since an idle ring
/// costs nothing: the render thread's push is a few stores, and the
/// reporting thread writes only when frames came in.
pub fn telemetry_enabled(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        Some(v) => !["0", "off", "false", "no"].iter().any(|off| v.eq_ignore_ascii_case(off)),
        None => true,
    }
}

/// The upscaler a frame was made with.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpscalerMode {
    #[default]
    Off = 0,
    Dlss = 1,
    Fsr = 2,
    Nis = 3,
    Other = 4,
}

impl UpscalerMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            UpscalerMode::Off => "off",
            UpscalerMode::Dlss => "dlss",
            UpscalerMode::Fsr => "fsr",
            UpscalerMode::Nis => "nis",
            UpscalerMode::Other => "other",
        }
    }
}

/// How the frame was presented.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresentMode {
    #[default]
    Unknown = 0,
    /// Synchronised to the display's refresh.
    Vsync = 1,
    /// Not synchronised, without tearing allowed (a flip model swap chain).
    Immediate = 2,
    /// Not synchronised, tearing allowed (`DXGI_PRESENT_ALLOW_TEARING`).
    AllowTearing = 3,
}

impl PresentMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            PresentMode::Unknown => "unknown",
            PresentMode::Vsync => "vsync",
            PresentMode::Immediate => "immediate",
            PresentMode::AllowTearing => "allow_tearing",
        }
    }
}

/// The title watchdog's state at the frame.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatchdogState {
    /// Not armed (no title thread waits on one).
    #[default]
    Idle = 0,
    /// Armed and fed on time.
    Fed = 1,
    /// Armed and late: past half of its limit since the last feed.
    Starving = 2,
    /// It fired.
    Tripped = 3,
}

impl WatchdogState {
    pub const fn as_str(self) -> &'static str {
        match self {
            WatchdogState::Idle => "idle",
            WatchdogState::Fed => "fed",
            WatchdogState::Starving => "starving",
            WatchdogState::Tripped => "tripped",
        }
    }
}

/// Warnings raised at a frame, a plain `u32` bit mask.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct WarningFlags(pub u32);

impl WarningFlags {
    pub const NONE: WarningFlags = WarningFlags(0);
    /// The PC's commit headroom is low (pipelines compile fewer at once).
    pub const COMMIT_LOW: WarningFlags = WarningFlags(1 << 0);
    /// The card's memory in use is over the layer's target.
    pub const VRAM_OVER_TARGET: WarningFlags = WarningFlags(1 << 1);
    /// Pipelines wait in the workers' queue.
    pub const PSO_BACKLOG: WarningFlags = WarningFlags(1 << 2);
    /// Every pipeline compile slot is taken.
    pub const COMPILE_SATURATED: WarningFlags = WarningFlags(1 << 3);
    /// A present returned an error.
    pub const PRESENT_FAILED: WarningFlags = WarningFlags(1 << 4);
    /// The audio mixer missed its period.
    pub const AUDIO_LATE: WarningFlags = WarningFlags(1 << 5);
    /// Frame generation was asked for and showed one frame a present.
    pub const FRAME_GEN_STUCK: WarningFlags = WarningFlags(1 << 6);
    /// The telemetry ring was full and samples were let go.
    pub const SAMPLES_DROPPED: WarningFlags = WarningFlags(1 << 7);

    /// Every flag with its name, in bit order (the JSON's order).
    pub const NAMED: [(WarningFlags, &'static str); 8] = [
        (WarningFlags::COMMIT_LOW, "commit_low"),
        (WarningFlags::VRAM_OVER_TARGET, "vram_over_target"),
        (WarningFlags::PSO_BACKLOG, "pso_backlog"),
        (WarningFlags::COMPILE_SATURATED, "compile_saturated"),
        (WarningFlags::PRESENT_FAILED, "present_failed"),
        (WarningFlags::AUDIO_LATE, "audio_late"),
        (WarningFlags::FRAME_GEN_STUCK, "frame_gen_stuck"),
        (WarningFlags::SAMPLES_DROPPED, "samples_dropped"),
    ];

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, other: WarningFlags) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn union(self, other: WarningFlags) -> WarningFlags {
        WarningFlags(self.0 | other.0)
    }

    pub fn insert(&mut self, other: WarningFlags) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: WarningFlags) {
        self.0 &= !other.0;
    }

    /// The names of the flags set, in bit order; unknown bits are left out.
    pub fn names(self) -> impl Iterator<Item = &'static str> {
        WarningFlags::NAMED.into_iter().filter(move |(f, _)| self.contains(*f)).map(|(_, n)| n)
    }
}

impl std::ops::BitOr for WarningFlags {
    type Output = WarningFlags;
    fn bitor(self, rhs: WarningFlags) -> WarningFlags {
        self.union(rhs)
    }
}

impl std::ops::BitOrAssign for WarningFlags {
    fn bitor_assign(&mut self, rhs: WarningFlags) {
        self.insert(rhs);
    }
}

/// One frame's figures: one cache line, nothing to drop.
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TelemetrySample {
    /// The layer's frame number.
    pub frame: u64,
    /// When the frame was presented, in microseconds since the session's start.
    pub timestamp_us: u64,
    /// The time since the previous present, in microseconds.
    pub frame_time_us: u32,
    /// CPU time spent submitting the frame's lists, in microseconds.
    pub cpu_submit_us: u32,
    /// GPU time the frame's work kept the card busy, in microseconds.
    pub gpu_busy_us: u32,
    /// Pipelines waiting to be compiled, and being compiled now.
    pub pso_queue: u32,
    pub pso_in_flight: u32,
    /// The card's memory in use and the budget, in MiB.
    pub vram_used_mib: u32,
    pub vram_budget_mib: u32,
    /// The PC's commit headroom (what can still be committed), in MiB.
    pub commit_avail_mib: u32,
    pub warnings: WarningFlags,
    pub upscaler: UpscalerMode,
    pub present: PresentMode,
    pub watchdog: WatchdogState,
    /// Frames generated to this one by frame generation (0: none).
    pub generated_frames: u8,
}

impl TelemetrySample {
    /// All zero: the value a ring's slots start with.
    pub const ZERO: TelemetrySample = TelemetrySample {
        frame: 0,
        timestamp_us: 0,
        frame_time_us: 0,
        cpu_submit_us: 0,
        gpu_busy_us: 0,
        pso_queue: 0,
        pso_in_flight: 0,
        vram_used_mib: 0,
        vram_budget_mib: 0,
        commit_avail_mib: 0,
        warnings: WarningFlags::NONE,
        upscaler: UpscalerMode::Off,
        present: PresentMode::Unknown,
        watchdog: WatchdogState::Idle,
        generated_frames: 0,
    };

    /// The frame time in milliseconds.
    pub fn frame_ms(&self) -> f64 {
        f64::from(self.frame_time_us) / 1000.0
    }
}

/// A value on a cache line of its own, so the producer's and the
/// consumer's indices never share one.
#[repr(align(64))]
struct Padded<T>(T);

/// A single-producer, single-consumer ring of [`TelemetrySample`]s; `N` is
/// a power of two. [`split`](TelemetryRing::split) hands out its one
/// producer and its one consumer.
pub struct TelemetryRing<const N: usize> {
    /// Samples pushed, ever (the producer's index; wraps).
    head: Padded<AtomicUsize>,
    /// Samples popped, ever (the consumer's index; wraps).
    tail: Padded<AtomicUsize>,
    /// Samples let go because the ring was full.
    dropped: Padded<AtomicU64>,
    /// Whether the producer and consumer have been handed out.
    split: AtomicBool,
    slots: [UnsafeCell<TelemetrySample>; N],
}

// SAFETY: a slot is written only by the one producer while it is outside
// the consumer's range (head - tail < N, read with Acquire), and read only
// by the one consumer once the producer's Release store of `head` covers
// it; the consumer gives it back with a Release store of `tail` that the
// producer reads with Acquire. `split` hands out one producer and one
// consumer, each usable through `&mut` only.
unsafe impl<const N: usize> Sync for TelemetryRing<N> {}

impl<const N: usize> Default for TelemetryRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> TelemetryRing<N> {
    /// An empty ring; usable in a `static`.
    pub const fn new() -> Self {
        const { assert!(N.is_power_of_two(), "TelemetryRing capacity must be a power of two") };
        TelemetryRing {
            head: Padded(AtomicUsize::new(0)),
            tail: Padded(AtomicUsize::new(0)),
            dropped: Padded(AtomicU64::new(0)),
            split: AtomicBool::new(false),
            slots: [const { UnsafeCell::new(TelemetrySample::ZERO) }; N],
        }
    }

    pub const fn capacity(&self) -> usize {
        N
    }

    /// Samples in the ring now (a snapshot: either side may move on).
    ///
    /// `tail` is read first: it never passes `head`, and `head` only moves on,
    /// so the `head` read after it is at least that `tail`. Read the other way
    /// round, a push and a pop between the two reads leave the `tail` read
    /// past the `head` read, and `head - tail` wraps below zero.
    pub fn len(&self) -> usize {
        let tail = self.tail.0.load(Ordering::Acquire);
        let head = self.head.0.load(Ordering::Acquire);
        head.wrapping_sub(tail).min(N)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Samples let go because the ring was full, since its start.
    pub fn dropped_samples(&self) -> u64 {
        self.dropped.0.load(Ordering::Relaxed)
    }

    /// The ring's one producer and one consumer; `None` once handed out.
    pub fn split(&self) -> Option<(TelemetryProducer<'_, N>, TelemetryConsumer<'_, N>)> {
        if self.split.swap(true, Ordering::AcqRel) {
            return None;
        }
        Some((TelemetryProducer { ring: self, _not_sync: std::marker::PhantomData }, TelemetryConsumer {
            ring: self,
            _not_sync: std::marker::PhantomData,
        }))
    }

    const MASK: usize = N - 1;
}

/// A marker that keeps a handle `Send` but not `Sync`.
type NotSync = std::marker::PhantomData<std::cell::Cell<()>>;

/// The ring's one writer: the render thread.
pub struct TelemetryProducer<'a, const N: usize> {
    ring: &'a TelemetryRing<N>,
    _not_sync: NotSync,
}

impl<const N: usize> TelemetryProducer<'_, N> {
    /// Adds `sample`, or counts it as dropped when the ring is full.
    /// Whether it went in. Never blocks, never allocates.
    pub fn push(&mut self, sample: TelemetrySample) -> bool {
        let ring = self.ring;
        let head = ring.head.0.load(Ordering::Relaxed);
        let tail = ring.tail.0.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= N {
            ring.dropped.0.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        // SAFETY: the slot is outside the consumer's range (checked above),
        // and this is the ring's only producer.
        unsafe { *ring.slots[head & TelemetryRing::<N>::MASK].get() = sample };
        ring.head.0.store(head.wrapping_add(1), Ordering::Release);
        true
    }
}

/// The ring's one reader.
pub struct TelemetryConsumer<'a, const N: usize> {
    ring: &'a TelemetryRing<N>,
    _not_sync: NotSync,
}

impl<const N: usize> TelemetryConsumer<'_, N> {
    /// The oldest sample, if any.
    pub fn pop(&mut self) -> Option<TelemetrySample> {
        let ring = self.ring;
        let tail = ring.tail.0.load(Ordering::Relaxed);
        let head = ring.head.0.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        // SAFETY: the producer published this slot (Release on `head`, read
        // with Acquire above) and does not write it again until `tail`
        // passes it; this is the ring's only consumer.
        let sample = unsafe { *ring.slots[tail & TelemetryRing::<N>::MASK].get() };
        ring.tail.0.store(tail.wrapping_add(1), Ordering::Release);
        Some(sample)
    }

    /// Pops every sample there is into `out`; how many.
    pub fn drain_into(&mut self, out: &mut Vec<TelemetrySample>) -> usize {
        let mut n = 0;
        while let Some(s) = self.pop() {
            out.push(s);
            n += 1;
        }
        n
    }
}

/// The frame rate of the slowest frames, time-weighted as CapFrameX's
/// percentile lows are: the frame times are sorted, and the one at which
/// the running sum of the faster frames reaches `percentile` of the total
/// time is the low's frame time. `percentile` is `0.99` for the 1% low,
/// `0.999` for the 0.1% low. `None` with no frames, a total of zero, or a
/// percentile outside `(0, 1)`.
pub fn compute_percentile_low_fps(samples: &[TelemetrySample], percentile: f64) -> Option<f64> {
    if !(percentile > 0.0 && percentile < 1.0) {
        return None;
    }
    let mut us: Vec<u32> = samples.iter().map(|s| s.frame_time_us).filter(|&t| t > 0).collect();
    if us.is_empty() {
        return None;
    }
    us.sort_unstable();
    let total: u64 = us.iter().map(|&t| u64::from(t)).sum();
    let target = percentile * total as f64;
    let mut sum = 0u64;
    for &t in &us {
        sum += u64::from(t);
        if sum as f64 >= target {
            return Some(1e6 / f64::from(t));
        }
    }
    us.last().map(|&t| 1e6 / f64::from(t))
}

/// The 95th percentile (nearest rank) of how far each frame time lies from
/// `target_ms`, in ms. Frames with no time are left out, as in every
/// statistic here. `None` with no timed frames or a target that is not a
/// positive finite number.
pub fn compute_p95_jitter_ms(samples: &[TelemetrySample], target_ms: f64) -> Option<f64> {
    if !(target_ms.is_finite() && target_ms > 0.0) {
        return None;
    }
    let mut off: Vec<f64> =
        samples.iter().filter(|s| s.frame_time_us > 0).map(|s| (s.frame_ms() - target_ms).abs()).collect();
    if off.is_empty() {
        return None;
    }
    off.sort_unstable_by(f64::total_cmp);
    let rank = (0.95 * off.len() as f64).ceil() as usize;
    Some(off[rank.clamp(1, off.len()) - 1])
}

/// The average frame rate over `samples`: timed frames over their total
/// time (frames with no time are left out, as in every statistic here).
pub fn compute_average_fps(samples: &[TelemetrySample]) -> Option<f64> {
    let (frames, total) = samples
        .iter()
        .filter(|s| s.frame_time_us > 0)
        .fold((0u64, 0u64), |(n, total), s| (n + 1, total + u64::from(s.frame_time_us)));
    (total > 0).then(|| frames as f64 * 1e6 / total as f64)
}

/// A summary of a run of frames, the `nohitch.telemetry.v1` report.
#[derive(Debug, Clone, PartialEq)]
pub struct TelemetrySnapshot {
    /// Microseconds since the session's start when it was taken.
    pub taken_us: u64,
    pub frames: u64,
    pub avg_fps: Option<f64>,
    pub low_1pct_fps: Option<f64>,
    pub low_01pct_fps: Option<f64>,
    pub target_ms: f64,
    pub p95_jitter_ms: Option<f64>,
    pub dropped_samples: u64,
    /// The newest sample, if any.
    pub last: Option<TelemetrySample>,
    /// What the Runtime's input sees, when it has said (written as the
    /// optional `input` object after `last`; absent, the report is the same
    /// bytes as before the field existed, so older readers keep parsing).
    pub input: Option<InputTelemetry>,
}

/// At most this many pads go into a report's `input.pads`: the host's slots.
pub const MAX_INPUT_PADS: usize = 4;
/// A pad's name is cut to this many characters in a report.
pub const MAX_PAD_NAME_CHARS: usize = 64;

/// The kind of device whose prompts fit the player's hands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputFamily {
    PlayStation,
    #[default]
    Xbox,
    /// Keyboard and mouse.
    Pc,
}

impl InputFamily {
    pub const fn as_str(self) -> &'static str {
        match self {
            InputFamily::PlayStation => "playstation",
            InputFamily::Xbox => "xbox",
            InputFamily::Pc => "pc",
        }
    }
}

/// Whether the Runtime can tell pad types apart: `SDL3.dll` loaded with
/// `SDL_GetRealGamepadType` (`Ok`), no `SDL3.dll` (pads from XInput,
/// `Missing`), or one too old to have that export (`Old`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SdlTypes {
    Ok,
    #[default]
    Missing,
    Old,
}

impl SdlTypes {
    pub const fn as_str(self) -> &'static str {
        match self {
            SdlTypes::Ok => "ok",
            SdlTypes::Missing => "missing",
            SdlTypes::Old => "old",
        }
    }
}

/// A connected pad as a report names it: its family and the name its
/// driver gives (never a serial number or a device path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputPad {
    pub family: InputFamily,
    pub name: String,
}

/// The input part of a `nohitch.telemetry.v1` report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputTelemetry {
    /// The family of the device touched last.
    pub active_family: InputFamily,
    /// The Input Mode setting (`auto`, `controller`, `kbm`).
    pub mode: &'static str,
    /// The Prompt Profile setting (`auto` or a locked profile).
    pub prompt_profile: &'static str,
    pub pads: Vec<InputPad>,
    pub sdl_types: SdlTypes,
}

impl InputTelemetry {
    /// As a JSON object: at most [`MAX_INPUT_PADS`] pads, each name cut to
    /// [`MAX_PAD_NAME_CHARS`] characters.
    pub fn to_json(&self) -> String {
        let mut j = Json::object();
        j.str("active_family", self.active_family.as_str());
        j.str("mode", self.mode);
        j.str("prompt_profile", self.prompt_profile);
        let pads: Vec<String> = self
            .pads
            .iter()
            .take(MAX_INPUT_PADS)
            .map(|p| {
                let mut pad = Json::object();
                pad.str("family", p.family.as_str());
                pad.str("name", &p.name.chars().take(MAX_PAD_NAME_CHARS).collect::<String>());
                pad.finish()
            })
            .collect();
        j.raw("pads", &format!("[{}]", pads.join(",")));
        j.str("sdl_types", self.sdl_types.as_str());
        j.finish()
    }
}

impl TelemetrySnapshot {
    /// The summary of `samples` against a frame time of `target_ms`.
    pub fn from_samples(samples: &[TelemetrySample], target_ms: f64, dropped_samples: u64, taken_us: u64) -> Self {
        TelemetrySnapshot {
            taken_us,
            frames: samples.len() as u64,
            avg_fps: compute_average_fps(samples),
            low_1pct_fps: compute_percentile_low_fps(samples, 0.99),
            low_01pct_fps: compute_percentile_low_fps(samples, 0.999),
            target_ms,
            p95_jitter_ms: compute_p95_jitter_ms(samples, target_ms),
            dropped_samples,
            last: samples.last().copied(),
            input: None,
        }
    }

    /// The report as one line of JSON, keys in a fixed order.
    pub fn to_json(&self) -> String {
        let mut j = Json::object();
        j.str("schema", TELEMETRY_SCHEMA);
        j.u64("taken_us", self.taken_us);
        j.u64("frames", self.frames);
        j.f64("avg_fps", self.avg_fps);
        j.f64("low_1pct_fps", self.low_1pct_fps);
        j.f64("low_01pct_fps", self.low_01pct_fps);
        j.f64("target_ms", Some(self.target_ms));
        j.f64("p95_jitter_ms", self.p95_jitter_ms);
        j.u64("dropped_samples", self.dropped_samples);
        match &self.last {
            Some(s) => j.raw("last", &sample_json(s)),
            None => j.raw("last", "null"),
        }
        if let Some(input) = &self.input {
            j.raw("input", &input.to_json());
        }
        j.finish()
    }
}

/// A sample as a JSON object.
pub fn sample_json(s: &TelemetrySample) -> String {
    let mut j = Json::object();
    j.u64("frame", s.frame);
    j.u64("timestamp_us", s.timestamp_us);
    j.u64("frame_time_us", u64::from(s.frame_time_us));
    j.u64("cpu_submit_us", u64::from(s.cpu_submit_us));
    j.u64("gpu_busy_us", u64::from(s.gpu_busy_us));
    j.u64("pso_queue", u64::from(s.pso_queue));
    j.u64("pso_in_flight", u64::from(s.pso_in_flight));
    j.u64("vram_used_mib", u64::from(s.vram_used_mib));
    j.u64("vram_budget_mib", u64::from(s.vram_budget_mib));
    j.u64("commit_avail_mib", u64::from(s.commit_avail_mib));
    j.u64("warning_bits", u64::from(s.warnings.bits()));
    let names: Vec<String> = s.warnings.names().map(json_string).collect();
    j.raw("warnings", &format!("[{}]", names.join(",")));
    j.str("upscaler", s.upscaler.as_str());
    j.str("present", s.present.as_str());
    j.str("watchdog", s.watchdog.as_str());
    j.u64("generated_frames", u64::from(s.generated_frames));
    j.finish()
}

/// What a stall most likely is ([`classify_stall`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallKind {
    /// The card stopped: a device removed or hung, or a fence that has not
    /// moved past [`StallInputs::GPU_HANG_MS`].
    GpuHang,
    /// Every pipeline compile slot is taken with more waiting.
    ShaderCompileSaturation,
    /// The window is gone while the title still sleeps in its frame loop.
    DeadHwndSleep,
    /// The PC's commit headroom is under [`StallInputs::COMMIT_FLOOR`].
    CommitBudgetExhaustion,
    /// The audio mixer has not ticked for [`StallInputs::AUDIO_STALL_MS`].
    AudioHleStall,
}

impl StallKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            StallKind::GpuHang => "gpu_hang",
            StallKind::ShaderCompileSaturation => "shader_compile_saturation",
            StallKind::DeadHwndSleep => "dead_hwnd_sleep",
            StallKind::CommitBudgetExhaustion => "commit_budget_exhaustion",
            StallKind::AudioHleStall => "audio_hle_stall",
        }
    }

    pub const fn describe(self) -> &'static str {
        match self {
            StallKind::GpuHang => "the GPU stopped making progress (device removed or hung, or a fence stuck)",
            StallKind::ShaderCompileSaturation => {
                "every pipeline compile slot is busy and more pipelines wait: the frame waits on shader compiles"
            }
            StallKind::DeadHwndSleep => "the window is gone and the title sleeps in its frame loop",
            StallKind::CommitBudgetExhaustion => "the PC's commit charge is nearly at its limit",
            StallKind::AudioHleStall => "the audio mixer stopped ticking",
        }
    }
}

/// The measurements [`classify_stall`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StallInputs {
    /// How long the newest GPU fence has not moved, in ms.
    pub fence_stuck_ms: u64,
    /// The last present's or device call's result (0: S_OK).
    pub last_hr: u32,
    /// Pipeline compiles in flight, the slots for them, and pipelines waiting.
    pub compiles_in_flight: u32,
    pub compile_slots: u32,
    pub compiles_queued: u32,
    /// Whether the title's window still exists (`IsWindow`).
    pub window_alive: bool,
    /// What the PC can still commit, in bytes (`ullAvailPageFile`).
    pub commit_avail_bytes: u64,
    /// How long since the audio mixer last ticked, in ms.
    pub audio_idle_ms: u64,
}

impl StallInputs {
    pub const GPU_HANG_MS: u64 = 2_000;
    pub const COMMIT_FLOOR: u64 = 512 << 20;
    pub const AUDIO_STALL_MS: u64 = 500;
}

/// The likely cause of a stall, checked in a fixed order (the first that
/// holds): a GPU hang, a dead window, commit exhaustion, compile
/// saturation, an audio stall. `None` when none holds.
pub fn classify_stall(i: &StallInputs) -> Option<StallKind> {
    let device_lost = matches!(
        i.last_hr,
        DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_HUNG | DXGI_ERROR_DEVICE_RESET | DXGI_ERROR_DRIVER_INTERNAL_ERROR
    );
    if device_lost || i.fence_stuck_ms >= StallInputs::GPU_HANG_MS {
        return Some(StallKind::GpuHang);
    }
    if !i.window_alive {
        return Some(StallKind::DeadHwndSleep);
    }
    if i.commit_avail_bytes < StallInputs::COMMIT_FLOOR {
        return Some(StallKind::CommitBudgetExhaustion);
    }
    if i.compile_slots > 0 && i.compiles_in_flight >= i.compile_slots && i.compiles_queued > 0 {
        return Some(StallKind::ShaderCompileSaturation);
    }
    if i.audio_idle_ms >= StallInputs::AUDIO_STALL_MS {
        return Some(StallKind::AudioHleStall);
    }
    None
}

pub const DXGI_ERROR_INVALID_CALL: u32 = 0x887A_0001;
pub const DXGI_ERROR_DEVICE_REMOVED: u32 = 0x887A_0005;
pub const DXGI_ERROR_DEVICE_HUNG: u32 = 0x887A_0006;
pub const DXGI_ERROR_DEVICE_RESET: u32 = 0x887A_0007;
pub const DXGI_ERROR_DRIVER_INTERNAL_ERROR: u32 = 0x887A_0020;
pub const DXGI_STATUS_OCCLUDED: u32 = 0x087A_0001;

/// The name of a DXGI result code; `None` for one not listed here.
pub const fn describe_dxgi_code(hr: u32) -> Option<&'static str> {
    Some(match hr {
        0 => "S_OK",
        DXGI_ERROR_INVALID_CALL => "DXGI_ERROR_INVALID_CALL",
        DXGI_ERROR_DEVICE_REMOVED => "DXGI_ERROR_DEVICE_REMOVED",
        DXGI_ERROR_DEVICE_HUNG => "DXGI_ERROR_DEVICE_HUNG",
        DXGI_ERROR_DEVICE_RESET => "DXGI_ERROR_DEVICE_RESET",
        DXGI_ERROR_DRIVER_INTERNAL_ERROR => "DXGI_ERROR_DRIVER_INTERNAL_ERROR",
        DXGI_STATUS_OCCLUDED => "DXGI_STATUS_OCCLUDED",
        _ => return None,
    })
}

/// A stall, the `nohitch.stall.v1` report.
#[derive(Debug, Clone, PartialEq)]
pub struct StallReport {
    pub taken_us: u64,
    pub frame: u64,
    /// How long the stall had lasted when it was reported, in ms.
    pub stalled_ms: u64,
    pub inputs: StallInputs,
}

impl StallReport {
    /// The report as one line of JSON, keys in a fixed order.
    pub fn to_json(&self) -> String {
        let kind = classify_stall(&self.inputs);
        let mut j = Json::object();
        j.str("schema", STALL_SCHEMA);
        j.u64("taken_us", self.taken_us);
        j.u64("frame", self.frame);
        j.u64("stalled_ms", self.stalled_ms);
        match kind {
            Some(k) => {
                j.str("kind", k.as_str());
                j.str("reason", k.describe());
            }
            None => {
                j.raw("kind", "null");
                j.raw("reason", "null");
            }
        }
        j.str("hresult", &format!("0x{:08X}", self.inputs.last_hr));
        match describe_dxgi_code(self.inputs.last_hr) {
            Some(name) => j.str("hresult_name", name),
            None => j.raw("hresult_name", "null"),
        }
        j.u64("fence_stuck_ms", self.inputs.fence_stuck_ms);
        j.u64("compiles_in_flight", u64::from(self.inputs.compiles_in_flight));
        j.u64("compile_slots", u64::from(self.inputs.compile_slots));
        j.u64("compiles_queued", u64::from(self.inputs.compiles_queued));
        j.raw("window_alive", if self.inputs.window_alive { "true" } else { "false" });
        j.u64("commit_avail_bytes", self.inputs.commit_avail_bytes);
        j.u64("audio_idle_ms", self.inputs.audio_idle_ms);
        j.finish()
    }
}

/// `s` as a JSON string, quoted and escaped.
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A number as JSON: three decimals, `null` when absent or not finite
/// (JSON has no NaN or infinity).
pub fn json_f64(v: Option<f64>) -> String {
    match v {
        Some(v) if v.is_finite() => format!("{v:.3}"),
        _ => "null".to_owned(),
    }
}

/// A JSON object written key by key, in the order given.
struct Json {
    out: String,
    first: bool,
}

impl Json {
    fn object() -> Json {
        Json { out: String::from("{"), first: true }
    }

    fn key(&mut self, key: &str) {
        if !self.first {
            self.out.push(',');
        }
        self.first = false;
        self.out.push_str(&json_string(key));
        self.out.push(':');
    }

    fn raw(&mut self, key: &str, value: &str) {
        self.key(key);
        self.out.push_str(value);
    }

    fn str(&mut self, key: &str, value: &str) {
        self.raw(key, &json_string(value));
    }

    fn u64(&mut self, key: &str, value: u64) {
        self.key(key);
        let _ = write!(self.out, "{value}");
    }

    fn f64(&mut self, key: &str, value: Option<f64>) {
        self.raw(key, &json_f64(value));
    }

    fn finish(mut self) -> String {
        self.out.push('}');
        self.out
    }
}

/// Writes `contents` to `path` so that a reader of `path` sees either the
/// old file or the whole new one: written to a temporary file beside it,
/// flushed to disk, then renamed over it (which replaces it on Windows as
/// elsewhere). The temporary file is removed when anything fails.
pub fn write_atomic_snapshot(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let tmp = temp_beside(path);
    let written = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()
    })()
    .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// A temporary name beside `path`, unique in this process.
fn temp_beside(path: &Path) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().map_or_else(|| "snapshot".into(), |n| n.to_string_lossy().into_owned());
    path.with_file_name(format!(".{name}.tmp-{}-{n}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(us: u32) -> TelemetrySample {
        TelemetrySample { frame_time_us: us, ..TelemetrySample::ZERO }
    }

    #[test]
    fn sample_is_one_cache_line_and_plain() {
        assert_eq!(std::mem::size_of::<TelemetrySample>(), 64);
        assert_eq!(std::mem::align_of::<TelemetrySample>(), 64);
        assert!(!std::mem::needs_drop::<TelemetrySample>());
        assert_eq!(TelemetrySample::default(), TelemetrySample::ZERO);
    }

    #[test]
    fn warning_flags_are_a_plain_mask() {
        let mut f = WarningFlags::COMMIT_LOW | WarningFlags::PRESENT_FAILED;
        assert_eq!(f.bits(), 0b1_0001);
        assert!(f.contains(WarningFlags::COMMIT_LOW));
        assert!(!f.contains(WarningFlags::PSO_BACKLOG));
        f.insert(WarningFlags::PSO_BACKLOG);
        f.remove(WarningFlags::COMMIT_LOW);
        assert_eq!(f.names().collect::<Vec<_>>(), ["pso_backlog", "present_failed"]);
        assert!(WarningFlags::NONE.is_empty());
        assert_eq!(std::mem::size_of::<WarningFlags>(), 4);
    }

    #[test]
    fn ring_hands_out_one_producer_and_one_consumer() {
        let ring = TelemetryRing::<4>::new();
        assert!(ring.split().is_some());
        assert!(ring.split().is_none());
    }

    #[test]
    fn ring_keeps_order_and_wraps_around() {
        let ring = TelemetryRing::<4>::new();
        let (mut tx, mut rx) = ring.split().unwrap();
        // Many times round the ring: indices wrap past the capacity.
        let mut next = 0u64;
        for round in 0..10u64 {
            for k in 0..3 {
                assert!(tx.push(TelemetrySample { frame: round * 3 + k, ..TelemetrySample::ZERO }));
            }
            assert_eq!(ring.len(), 3);
            for _ in 0..3 {
                assert_eq!(rx.pop().unwrap().frame, next);
                next += 1;
            }
            assert!(rx.pop().is_none());
        }
        assert_eq!(ring.dropped_samples(), 0);
    }

    #[test]
    fn ring_drops_when_full_and_counts_it() {
        let ring = TelemetryRing::<4>::new();
        let (mut tx, mut rx) = ring.split().unwrap();
        for k in 0..4 {
            assert!(tx.push(TelemetrySample { frame: k, ..TelemetrySample::ZERO }));
        }
        assert!(!tx.push(TelemetrySample { frame: 99, ..TelemetrySample::ZERO }));
        assert!(!tx.push(TelemetrySample { frame: 100, ..TelemetrySample::ZERO }));
        assert_eq!(ring.dropped_samples(), 2);
        assert_eq!(ring.len(), 4);
        // The oldest are kept, the new ones were let go.
        let mut out = Vec::new();
        assert_eq!(rx.drain_into(&mut out), 4);
        assert_eq!(out.iter().map(|s| s.frame).collect::<Vec<_>>(), [0, 1, 2, 3]);
        // Room again after draining.
        assert!(tx.push(TelemetrySample { frame: 5, ..TelemetrySample::ZERO }));
        assert_eq!(rx.pop().unwrap().frame, 5);
    }

    #[test]
    fn ring_passes_samples_between_threads() {
        static RING: TelemetryRing<64> = TelemetryRing::new();
        let (mut tx, mut rx) = RING.split().unwrap();
        const N: u64 = 100_000;
        std::thread::scope(|s| {
            s.spawn(move || {
                let mut k = 0;
                while k < N {
                    if tx.push(TelemetrySample { frame: k, ..TelemetrySample::ZERO }) {
                        k += 1;
                    } else {
                        std::hint::spin_loop();
                    }
                }
            });
            let mut expect = 0;
            while expect < N {
                if let Some(s) = rx.pop() {
                    assert_eq!(s.frame, expect);
                    expect += 1;
                }
            }
        });
        assert!(RING.is_empty());
    }

    #[test]
    fn ring_len_never_underflows_under_concurrent_push_and_pop() {
        // One thread pushes and pops in turn, so the ring holds 0 or 1 sample and
        // `tail` keeps catching up with `head`; another reads `len()` meanwhile.
        // Fewer push/pop pairs than the capacity in all: a reading at or over the
        // capacity can only be `head - tail` wrapping below zero (the newer `tail`
        // read after an older `head`), clamped to N.
        const N: usize = 1 << 14;
        static RING: TelemetryRing<N> = TelemetryRing::new();
        let (mut tx, mut rx) = RING.split().unwrap();
        let pairs = N - 1;
        let done = AtomicBool::new(false);
        let worst = std::thread::scope(|s| {
            let reader = s.spawn(|| {
                let mut worst = 0;
                while !done.load(Ordering::Acquire) {
                    worst = worst.max(RING.len());
                }
                worst.max(RING.len())
            });
            for k in 0..pairs {
                // Let the reader start before the first pair.
                if k == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                assert!(tx.push(TelemetrySample { frame: k as u64, ..TelemetrySample::ZERO }));
                assert_eq!(rx.pop().map(|s| s.frame), Some(k as u64));
            }
            done.store(true, Ordering::Release);
            reader.join().unwrap()
        });
        assert!(worst < N, "len() read {worst}, at or over the capacity {N}: head - tail wrapped below zero");
        assert!(RING.is_empty());
    }

    #[test]
    fn zero_frame_times_are_left_out_of_every_statistic() {
        // Frames with no time (a first sample, a skipped present) are not frames
        // for any statistic: the average, the lows and the jitter agree on that.
        let timed: Vec<_> = (0..20).map(|_| frame(16_000)).collect();
        let mut with_zeros = timed.clone();
        with_zeros.extend((0..20).map(|_| frame(0)));
        assert_eq!(compute_average_fps(&with_zeros), compute_average_fps(&timed));
        assert!((compute_average_fps(&with_zeros).unwrap() - 62.5).abs() < 1e-9);
        assert_eq!(compute_p95_jitter_ms(&with_zeros, 16.0), Some(0.0));
        assert_eq!(compute_p95_jitter_ms(&with_zeros, 16.0), compute_p95_jitter_ms(&timed, 16.0));
        assert_eq!(compute_percentile_low_fps(&with_zeros, 0.99), compute_percentile_low_fps(&timed, 0.99));
        // Only zero frames: no answer from any of them.
        let zeros = [frame(0), frame(0)];
        assert_eq!(compute_average_fps(&zeros), None);
        assert_eq!(compute_p95_jitter_ms(&zeros, 16.0), None);
        assert_eq!(compute_percentile_low_fps(&zeros, 0.99), None);
    }

    #[test]
    fn driver_internal_error_is_a_gpu_hang() {
        let internal = StallInputs { last_hr: DXGI_ERROR_DRIVER_INTERNAL_ERROR, ..calm() };
        assert_eq!(classify_stall(&internal), Some(StallKind::GpuHang));
        // It names the stall over anything else that holds, as a removed device does.
        let all = StallInputs { window_alive: false, commit_avail_bytes: 0, ..internal };
        assert_eq!(classify_stall(&all), Some(StallKind::GpuHang));
    }

    #[test]
    fn percentile_lows_are_time_weighted() {
        // 990 frames of 10 ms and 10 of 50 ms: 10,400 ms in all. The slowest
        // 1% of the time (104 ms) and 0.1% (10.4 ms) lie in the 50 ms frames.
        let mut s: Vec<_> = (0..990).map(|_| frame(10_000)).collect();
        s.extend((0..10).map(|_| frame(50_000)));
        let low1 = compute_percentile_low_fps(&s, 0.99).unwrap();
        let low01 = compute_percentile_low_fps(&s, 0.999).unwrap();
        assert!((low1 - 20.0).abs() < 1e-9, "{low1}");
        assert!((low01 - 20.0).abs() < 1e-9, "{low01}");
        // 1000 frames: 995 of 10 ms, 5 of 20 ms (10,050 ms). The 20 ms
        // frames are 100 ms, less than 1% of the time (100.5 ms): the 1% low
        // reaches into the 10 ms frames, the 0.1% low (10.05 ms) does not.
        let mut s: Vec<_> = (0..995).map(|_| frame(10_000)).collect();
        s.extend((0..5).map(|_| frame(20_000)));
        assert!((compute_percentile_low_fps(&s, 0.99).unwrap() - 100.0).abs() < 1e-9);
        assert!((compute_percentile_low_fps(&s, 0.999).unwrap() - 50.0).abs() < 1e-9);
        // Order does not matter.
        s.reverse();
        assert!((compute_percentile_low_fps(&s, 0.999).unwrap() - 50.0).abs() < 1e-9);
        assert!((compute_average_fps(&s).unwrap() - 1000.0 / 10.05).abs() < 1e-9);
    }

    #[test]
    fn percentile_lows_refuse_what_has_no_answer() {
        assert_eq!(compute_percentile_low_fps(&[], 0.99), None);
        assert_eq!(compute_percentile_low_fps(&[frame(0)], 0.99), None);
        assert_eq!(compute_percentile_low_fps(&[frame(10_000)], 1.0), None);
        assert_eq!(compute_percentile_low_fps(&[frame(10_000)], f64::NAN), None);
        assert!((compute_percentile_low_fps(&[frame(16_667)], 0.99).unwrap() - 1e6 / 16_667.0).abs() < 1e-9);
    }

    #[test]
    fn p95_jitter_is_nearest_rank() {
        // 100 frames: 95 on target, 5 off by 1..5 ms. The 95th of the sorted
        // offsets is still 0; with 6 off it is the smallest of them.
        let mut s: Vec<_> = (0..95).map(|_| frame(16_000)).collect();
        s.extend((1..=5).map(|k| frame(16_000 + k * 1000)));
        assert_eq!(compute_p95_jitter_ms(&s, 16.0), Some(0.0));
        s[0] = frame(15_500);
        assert_eq!(compute_p95_jitter_ms(&s, 16.0), Some(0.5));
        assert_eq!(compute_p95_jitter_ms(&[], 16.0), None);
        assert_eq!(compute_p95_jitter_ms(&s, 0.0), None);
        assert_eq!(compute_p95_jitter_ms(&s, f64::INFINITY), None);
    }

    #[test]
    fn dxgi_codes_are_named_exactly() {
        assert_eq!(describe_dxgi_code(0x887A_0001), Some("DXGI_ERROR_INVALID_CALL"));
        assert_eq!(describe_dxgi_code(0x887A_0005), Some("DXGI_ERROR_DEVICE_REMOVED"));
        assert_eq!(describe_dxgi_code(0x887A_0006), Some("DXGI_ERROR_DEVICE_HUNG"));
        assert_eq!(describe_dxgi_code(0x887A_0007), Some("DXGI_ERROR_DEVICE_RESET"));
        assert_eq!(describe_dxgi_code(0x887A_0020), Some("DXGI_ERROR_DRIVER_INTERNAL_ERROR"));
        assert_eq!(describe_dxgi_code(0x087A_0001), Some("DXGI_STATUS_OCCLUDED"));
        assert_eq!(describe_dxgi_code(0), Some("S_OK"));
        assert_eq!(describe_dxgi_code(0x8007_000E), None);
        // A windows-rs HRESULT is an i32: the same bits.
        assert_eq!(describe_dxgi_code(-2_005_270_523_i32 as u32), Some("DXGI_ERROR_DEVICE_REMOVED"));
    }

    fn calm() -> StallInputs {
        StallInputs {
            fence_stuck_ms: 0,
            last_hr: 0,
            compiles_in_flight: 0,
            compile_slots: 8,
            compiles_queued: 0,
            window_alive: true,
            commit_avail_bytes: 8 << 30,
            audio_idle_ms: 0,
        }
    }

    #[test]
    fn stalls_are_classified() {
        assert_eq!(classify_stall(&calm()), None);
        let hang = StallInputs { fence_stuck_ms: 2_000, ..calm() };
        assert_eq!(classify_stall(&hang), Some(StallKind::GpuHang));
        for hr in [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_RESET] {
            assert_eq!(classify_stall(&StallInputs { last_hr: hr, ..calm() }), Some(StallKind::GpuHang));
        }
        // An occluded window is no hang.
        assert_eq!(classify_stall(&StallInputs { last_hr: DXGI_STATUS_OCCLUDED, ..calm() }), None);
        let saturated = StallInputs { compiles_in_flight: 8, compiles_queued: 40, ..calm() };
        assert_eq!(classify_stall(&saturated), Some(StallKind::ShaderCompileSaturation));
        // Busy slots with nothing waiting, or no slots known, are not saturation.
        assert_eq!(classify_stall(&StallInputs { compiles_in_flight: 8, ..calm() }), None);
        assert_eq!(classify_stall(&StallInputs { compile_slots: 0, compiles_queued: 5, ..calm() }), None);
        let dead = StallInputs { window_alive: false, ..calm() };
        assert_eq!(classify_stall(&dead), Some(StallKind::DeadHwndSleep));
        let commit = StallInputs { commit_avail_bytes: (512 << 20) - 1, ..calm() };
        assert_eq!(classify_stall(&commit), Some(StallKind::CommitBudgetExhaustion));
        let audio = StallInputs { audio_idle_ms: 500, ..calm() };
        assert_eq!(classify_stall(&audio), Some(StallKind::AudioHleStall));
        // The order: a hang names the stall whatever else holds.
        let all = StallInputs {
            fence_stuck_ms: 5_000,
            window_alive: false,
            commit_avail_bytes: 0,
            compiles_in_flight: 8,
            compiles_queued: 1,
            audio_idle_ms: 9_999,
            ..calm()
        };
        assert_eq!(classify_stall(&all), Some(StallKind::GpuHang));
        assert_eq!(classify_stall(&StallInputs { fence_stuck_ms: 0, ..all }), Some(StallKind::DeadHwndSleep));
        assert_eq!(
            classify_stall(&StallInputs { fence_stuck_ms: 0, window_alive: true, ..all }),
            Some(StallKind::CommitBudgetExhaustion)
        );
        assert_eq!(
            classify_stall(&StallInputs { fence_stuck_ms: 0, window_alive: true, commit_avail_bytes: 8 << 30, ..all }),
            Some(StallKind::ShaderCompileSaturation)
        );
    }

    /// A strict JSON checker (RFC 8259) for the tests: whether `s` is one
    /// JSON value and nothing else.
    fn valid_json(s: &str) -> bool {
        fn ws(b: &[u8], i: &mut usize) {
            while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\n' | b'\r') {
                *i += 1;
            }
        }
        fn lit(b: &[u8], i: &mut usize, l: &[u8]) -> bool {
            if b[*i..].starts_with(l) {
                *i += l.len();
                true
            } else {
                false
            }
        }
        fn string(b: &[u8], i: &mut usize) -> bool {
            if b.get(*i) != Some(&b'"') {
                return false;
            }
            *i += 1;
            while let Some(&c) = b.get(*i) {
                *i += 1;
                match c {
                    b'"' => return true,
                    b'\\' => match b.get(*i) {
                        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => *i += 1,
                        Some(b'u') => {
                            if b.len() < *i + 5 || !b[*i + 1..*i + 5].iter().all(u8::is_ascii_hexdigit) {
                                return false;
                            }
                            *i += 5;
                        }
                        _ => return false,
                    },
                    c if c < 0x20 => return false,
                    _ => {}
                }
            }
            false
        }
        fn number(b: &[u8], i: &mut usize) -> bool {
            let start = *i;
            if b.get(*i) == Some(&b'-') {
                *i += 1;
            }
            match b.get(*i) {
                Some(b'0') => *i += 1,
                Some(b'1'..=b'9') => {
                    while b.get(*i).is_some_and(u8::is_ascii_digit) {
                        *i += 1;
                    }
                }
                _ => return false,
            }
            if b.get(*i) == Some(&b'.') {
                *i += 1;
                if !b.get(*i).is_some_and(u8::is_ascii_digit) {
                    return false;
                }
                while b.get(*i).is_some_and(u8::is_ascii_digit) {
                    *i += 1;
                }
            }
            if matches!(b.get(*i), Some(b'e' | b'E')) {
                *i += 1;
                if matches!(b.get(*i), Some(b'+' | b'-')) {
                    *i += 1;
                }
                if !b.get(*i).is_some_and(u8::is_ascii_digit) {
                    return false;
                }
                while b.get(*i).is_some_and(u8::is_ascii_digit) {
                    *i += 1;
                }
            }
            *i > start
        }
        fn value(b: &[u8], i: &mut usize) -> bool {
            ws(b, i);
            let ok = match b.get(*i) {
                Some(b'{') => {
                    *i += 1;
                    ws(b, i);
                    if b.get(*i) == Some(&b'}') {
                        *i += 1;
                        true
                    } else {
                        loop {
                            ws(b, i);
                            if !string(b, i) {
                                break false;
                            }
                            ws(b, i);
                            if b.get(*i) != Some(&b':') {
                                break false;
                            }
                            *i += 1;
                            if !value(b, i) {
                                break false;
                            }
                            ws(b, i);
                            match b.get(*i) {
                                Some(b',') => *i += 1,
                                Some(b'}') => {
                                    *i += 1;
                                    break true;
                                }
                                _ => break false,
                            }
                        }
                    }
                }
                Some(b'[') => {
                    *i += 1;
                    ws(b, i);
                    if b.get(*i) == Some(&b']') {
                        *i += 1;
                        true
                    } else {
                        loop {
                            if !value(b, i) {
                                break false;
                            }
                            ws(b, i);
                            match b.get(*i) {
                                Some(b',') => *i += 1,
                                Some(b']') => {
                                    *i += 1;
                                    break true;
                                }
                                _ => break false,
                            }
                        }
                    }
                }
                Some(b'"') => string(b, i),
                Some(b't') => lit(b, i, b"true"),
                Some(b'f') => lit(b, i, b"false"),
                Some(b'n') => lit(b, i, b"null"),
                Some(_) => number(b, i),
                None => false,
            };
            ws(b, i);
            ok
        }
        let b = s.as_bytes();
        let mut i = 0;
        value(b, &mut i) && i == b.len()
    }

    #[test]
    fn the_json_checker_itself_refuses_bad_json() {
        assert!(valid_json(r#"{"a":[1,-2.5e3,"x\n",true,null],"b":{}}"#));
        for bad in ["{", r#"{"a":NaN}"#, r#"{"a":inf}"#, "[1,]", r#"{"a" 1}"#, "01", "\"\u{1}\"", "{} {}"] {
            assert!(!valid_json(bad), "{bad}");
        }
    }

    #[test]
    fn telemetry_json_is_valid_and_exact() {
        let mut s: Vec<_> = (0..99).map(|k| TelemetrySample { frame: k, ..frame(16_667) }).collect();
        s.push(TelemetrySample {
            frame: 99,
            timestamp_us: 1_650_033,
            frame_time_us: 50_000,
            cpu_submit_us: 2_100,
            gpu_busy_us: 14_000,
            pso_queue: 12,
            pso_in_flight: 6,
            vram_used_mib: 7_900,
            vram_budget_mib: 9_216,
            commit_avail_mib: 1_024,
            warnings: WarningFlags::COMMIT_LOW | WarningFlags::PSO_BACKLOG,
            upscaler: UpscalerMode::Dlss,
            present: PresentMode::AllowTearing,
            watchdog: WatchdogState::Fed,
            generated_frames: 1,
        });
        let snap = TelemetrySnapshot::from_samples(&s, 16.667, 3, 2_000_000);
        let json = snap.to_json();
        assert!(valid_json(&json), "{json}");
        assert!(json.starts_with(r#"{"schema":"nohitch.telemetry.v1","taken_us":2000000,"frames":100,"#), "{json}");
        assert!(json.contains(r#""low_1pct_fps":20.000"#), "{json}");
        assert!(json.contains(r#""target_ms":16.667"#), "{json}");
        assert!(json.contains(r#""dropped_samples":3"#), "{json}");
        assert!(json.contains(r#""warnings":["commit_low","pso_backlog"]"#), "{json}");
        assert!(json.contains(r#""upscaler":"dlss","present":"allow_tearing","watchdog":"fed""#), "{json}");
        // The same figures give the same bytes.
        assert_eq!(json, TelemetrySnapshot::from_samples(&s, 16.667, 3, 2_000_000).to_json());
        // No frames: the statistics are null, still valid JSON.
        let empty = TelemetrySnapshot::from_samples(&[], 16.667, 0, 0).to_json();
        assert!(valid_json(&empty), "{empty}");
        assert!(empty.contains(r#""avg_fps":null"#) && empty.contains(r#""last":null"#), "{empty}");
        // Not-finite numbers are null.
        assert_eq!(json_f64(Some(f64::NAN)), "null");
        assert_eq!(json_f64(Some(f64::INFINITY)), "null");
        assert_eq!(json_string("a\"b\\c\u{1}"), r#""a\"b\\c\u0001""#);
    }

    #[test]
    fn schema_names_are_the_nohitch_v1_ones() {
        assert_eq!(TELEMETRY_SCHEMA, "nohitch.telemetry.v1");
        assert_eq!(STALL_SCHEMA, "nohitch.stall.v1");
        // The file names the live bridge writes carry the schema's version.
        assert_eq!(TELEMETRY_FILE, "telemetry.v1.json");
        assert_eq!(STALL_FILE, "stall.v1.json");
    }

    #[test]
    fn state_dir_prefers_nohitch_state_dir_then_local_app_data() {
        use std::ffi::OsString;
        let own = Some(OsString::from("D:/state"));
        let local_root = ["C:", "Users", "x", "AppData", "Local"].join("/");
        let local = Some(OsString::from(&local_root));
        assert_eq!(resolve_state_dir(own.clone(), local.clone()), Some(PathBuf::from("D:/state")));
        assert_eq!(resolve_state_dir(None, local.clone()), Some(Path::new(&local_root).join("NoHitch")));
        // An empty NOHITCH_STATE_DIR is not set.
        assert_eq!(resolve_state_dir(Some(OsString::new()), local), Some(Path::new(&local_root).join("NoHitch")));
        assert_eq!(resolve_state_dir(None, Some(OsString::new())), None);
        assert_eq!(resolve_state_dir(None, None), None);
    }

    #[test]
    fn telemetry_is_on_unless_turned_off() {
        assert!(telemetry_enabled(None));
        for on in ["1", "on", "true", "yes", " 1 "] {
            assert!(telemetry_enabled(Some(on)), "{on}");
        }
        for off in ["0", "off", "false", "no", "OFF", " 0 "] {
            assert!(!telemetry_enabled(Some(off)), "{off}");
        }
    }

    #[test]
    fn stall_json_is_valid_and_names_the_cause() {
        let report = StallReport {
            taken_us: 9,
            frame: 1234,
            stalled_ms: 2500,
            inputs: StallInputs { last_hr: DXGI_ERROR_DEVICE_HUNG, ..calm() },
        };
        let json = report.to_json();
        assert!(valid_json(&json), "{json}");
        assert!(json.starts_with(r#"{"schema":"nohitch.stall.v1","taken_us":9,"frame":1234,"stalled_ms":2500,"kind":"gpu_hang","#));
        assert!(json.contains(r#""hresult":"0x887A0006","hresult_name":"DXGI_ERROR_DEVICE_HUNG""#), "{json}");
        let none = StallReport { inputs: StallInputs { last_hr: 0x1234_5678, ..calm() }, ..report }.to_json();
        assert!(valid_json(&none), "{none}");
        assert!(none.contains(r#""kind":null,"reason":null"#) && none.contains(r#""hresult_name":null"#), "{none}");
    }

    #[test]
    fn atomic_snapshot_writes_and_replaces_whole() {
        let dir = std::env::temp_dir().join(format!("kerosene-telemetry-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("telemetry.json");
        write_atomic_snapshot(&path, b"{\"n\":1}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"n\":1}");
        // Replaced over an existing file, with a shorter one too.
        write_atomic_snapshot(&path, b"{\"n\":22222}").unwrap();
        write_atomic_snapshot(&path, b"{}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
        // No temporary file is left beside it.
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, [std::ffi::OsString::from("telemetry.json")]);
        // A folder that does not exist: an error, and nothing left behind.
        assert!(write_atomic_snapshot(&dir.join("missing").join("t.json"), b"x").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn input_state(pads: Vec<InputPad>) -> InputTelemetry {
        InputTelemetry {
            active_family: InputFamily::PlayStation,
            mode: "auto",
            prompt_profile: "auto",
            pads,
            sdl_types: SdlTypes::Ok,
        }
    }

    #[test]
    fn a_snapshot_without_input_writes_no_input_key() {
        let snap = TelemetrySnapshot::from_samples(&[frame(16_667)], 16.667, 0, 1);
        assert!(snap.input.is_none());
        let json = snap.to_json();
        assert!(!json.contains("\"input\""), "{json}");
        assert!(json.ends_with("}}"), "{json}");
    }

    #[test]
    fn input_fields_follow_last_with_family_mode_profile_pads_and_sdl_types() {
        let mut snap = TelemetrySnapshot::from_samples(&[], 16.667, 0, 250_000);
        snap.input = Some(input_state(vec![
            InputPad { family: InputFamily::PlayStation, name: "DualSense Wireless Controller".into() },
            InputPad { family: InputFamily::Xbox, name: "Xbox Series X Controller".into() },
        ]));
        let json = snap.to_json();
        assert!(json.starts_with(r#"{"schema":"nohitch.telemetry.v1","taken_us":250000,"frames":0,"#), "{json}");
        assert!(
            json.ends_with(
                r#""last":null,"input":{"active_family":"playstation","mode":"auto","prompt_profile":"auto","pads":[{"family":"playstation","name":"DualSense Wireless Controller"},{"family":"xbox","name":"Xbox Series X Controller"}],"sdl_types":"ok"}}"#
            ),
            "{json}"
        );
    }

    #[test]
    fn input_pad_names_are_escaped_and_capped_and_the_list_holds_four() {
        let long = "P\"ad\\".to_string() + &"x".repeat(200);
        let pads = (0..6).map(|_| InputPad { family: InputFamily::Xbox, name: long.clone() }).collect();
        let mut snap = TelemetrySnapshot::from_samples(&[], 16.667, 0, 1);
        snap.input = Some(input_state(pads));
        let json = snap.to_json();
        assert_eq!(json.matches(r#"{"family":"xbox""#).count(), MAX_INPUT_PADS, "{json}");
        let expected_name = json_string(&long.chars().take(MAX_PAD_NAME_CHARS).collect::<String>());
        assert!(json.contains(&format!(r#""name":{expected_name}}}"#)), "{json}");
        assert!(!json.contains(&"x".repeat(MAX_PAD_NAME_CHARS)), "{json}");
    }

    #[test]
    fn input_families_and_sdl_type_states_have_stable_names() {
        assert_eq!(
            [InputFamily::PlayStation, InputFamily::Xbox, InputFamily::Pc].map(InputFamily::as_str),
            ["playstation", "xbox", "pc"]
        );
        assert_eq!([SdlTypes::Ok, SdlTypes::Missing, SdlTypes::Old].map(SdlTypes::as_str), ["ok", "missing", "old"]);
    }
}
