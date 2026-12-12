//! Host pipelines are made by workers, from the start on: listed pipelines
//! from earlier runs ([`listed`], `super::created`) and pipelines the title
//! creates are queued by priority tier, and the title is kept at its menu
//! until its essential pipelines finish ([`holding_input`]; all queued
//! pipelines in `Full` mode, none in `OnDemand`), with the count across the
//! top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! A graphics pipeline made before any draw asked for it is released as
//! soon as it is made ([`Pending::make`]): what its making leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// Holds a pre-hydrated Played Set graphics pipeline before its first draw so the
/// in-world commit safety valve can safely release un-drawn PSOs under commit pressure
/// while keeping the hot `Pending::made` (`OnceLock`) draw path completely lock-free.
struct Prehydrated<T> {
    present: AtomicBool,
    bytes: AtomicU64,
    slot: Mutex<Option<T>>,
}

impl<T> Prehydrated<T> {
    fn new() -> Self {
        Self {
            present: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            slot: Mutex::new(None),
        }
    }

    fn is_present(&self) -> bool {
        self.present.load(Ordering::SeqCst)
    }

    fn store(&self, value: T, bytes: u64) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(value);
        self.bytes.store(bytes, Ordering::Relaxed);
        self.present.store(true, Ordering::SeqCst);
    }

    fn take(&self) -> Option<(T, u64)> {
        if !self.present.load(Ordering::SeqCst) {
            return None;
        }
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let value = slot.take()?;
        let bytes = self.bytes.swap(0, Ordering::Relaxed);
        self.present.store(false, Ordering::SeqCst);
        Some((value, bytes))
    }
}

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    made: OnceLock<Option<HostPipeline>>,
    /// Pre-hydrated Played graphics PSO awaiting first draw; promoted to `made` in 0 ms
    /// on first draw, or evicted by the in-world commit safety valve if un-drawn.
    prehydrated: Prehydrated<HostPipeline>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Whether this pipeline is currently counted in `ESSENTIAL_WAITING`
    /// (cleared atomically when finished).
    essential_counted: AtomicBool,
    /// Whether the title created this pipeline after entering active in-world gameplay
    /// (`IN_WORLD == true`), so workers prioritize it in non-blocking `QUEUED` and keep
    /// it pre-hydrated under the in-world commit guard before the upcoming draw uses it.
    created_in_world: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let key = key_of(shaders.iter().map(|s| (s.stage, s.hash.as_str())), graphics.as_deref());
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            prehydrated: Prehydrated::new(),
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            essential_counted: AtomicBool::new(false),
            created_in_world: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: None,
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            prehydrated: Prehydrated::new(),
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            essential_counted: AtomicBool::new(false),
            created_in_world: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: Some(base.clone()),
        }
    }

    /// Promotes a pre-hydrated Played graphics PSO into the lock-free `made` `OnceLock`
    /// on first draw (0 ms, no D3D12 or disk call).
    fn promote_prehydrated(&self) -> bool {
        if let Some((hp, _)) = self.prehydrated.take() {
            let _ = self.made.set(Some(hp));
            return true;
        }
        false
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Makes the host pipeline, and keeps it if it is a kept compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a pre-hydrated Played graphics pipeline sits in `prehydrated`
    /// until first draw (or commit safety-valve release); other unasked pipelines are
    /// released with their blob on disk and stand as not queued again.
    fn make(self: &Arc<Self>) {
        if self.made.get().is_some() {
            return;
        }
        if self.asked.load(Ordering::Acquire) != u64::MAX && self.promote_prehydrated() {
            notify_done();
            return;
        }
        if self.asked.load(Ordering::Acquire) == u64::MAX && self.prehydrated.is_present() {
            return;
        }
        let host = || match &self.base {
            None => HostPipeline::new(&self.shaders, self.graphics.as_deref(), false),
            Some(base) => {
                let made = HostPipeline::new(&self.shaders, base.graphics.as_deref(), true);
                if let Some(p) = &made {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                made
            }
        };
        let effective_played = effective_played(self);
        let offline = OFFLINE.load(Ordering::Relaxed);
        let keep_compute = should_keep_compute(prewarm_mode(), self.computes(), effective_played, offline);
        let keep_played_gfx = keep_played_graphics_now(self.computes(), effective_played);
        let warming = !keep_compute && !keep_played_gfx && self.asked.load(Ordering::Relaxed) == u64::MAX;
        let (mut made, passed) = super::blobs::with_pending_key(&self.key, || {
            super::blobs::unless_on_disk(warming, host)
        });
        if passed {
            let released = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let asked = self.asked.load(Ordering::Acquire) != u64::MAX;
                if !asked {
                    self.warmed.store(true, Ordering::Relaxed);
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                }
                !asked
            };
            if released {
                notify_done();
                return;
            }
            made = super::blobs::with_pending_key(&self.key, host);
        }
        let blob_bytes = super::blobs::last_blob_bytes();
        let compute = made.is_some() && keep_compute;
        let keep_played = made.is_some() && keep_played_gfx;
        if made.is_none() || compute {
            if compute {
                KEPT_COMPUTE.fetch_add(1, Ordering::Relaxed);
            }
            let _ = self.made.set(made);
        } else if keep_played {
            // Re-check `asked` under `QUEUE` lock (preserving lock order QUEUE -> prehydrated):
            // if a draw already asked, store directly in `made`; otherwise store in `prehydrated`
            // and re-check `asked` after the SeqCst publication so a draw racing in the gap
            // between our first check and `prehydrated.store` always promotes to `made`.
            let stored_prehydrated = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                if self.asked.load(Ordering::SeqCst) != u64::MAX {
                    let _ = self.made.set(made);
                    false
                } else if let Some(hp) = made {
                    self.prehydrated.store(hp, blob_bytes);
                    !(self.asked.load(Ordering::SeqCst) != u64::MAX && self.promote_prehydrated())
                } else {
                    false
                }
            };
            KEPT_PLAYED_GFX.fetch_add(1, Ordering::Relaxed);
            KEPT_FOR_DRAWS.fetch_add(1, Ordering::Relaxed);
            if stored_prehydrated {
                PREHYDRATED
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Arc::downgrade(self));
            }
        } else {
            let asked = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let asked = self.asked.load(Ordering::Acquire) != u64::MAX;
                if !asked {
                    self.warmed.store(true, Ordering::Relaxed);
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                }
                asked
            };
            if asked {
                if self.computes() {
                    KEPT_COMPUTE.fetch_add(1, Ordering::Relaxed);
                } else {
                    KEPT_FOR_DRAWS.fetch_add(1, Ordering::Relaxed);
                }
                let _ = self.made.set(made);
            } else {
                RELEASED.fetch_add(1, Ordering::Relaxed);
                drop(made);
            }
        }
        notify_done();
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    fn lasting(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
    }

    /// Its shaders with the title's names for them, from their containers
    /// (diagnostics).
    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(graphics.map(|g| g.describe()).unwrap_or_default().as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it (diagnostics).
#[cfg(feature = "diagnostics")]
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    if p.prehydrated.is_present() {
        return None;
    }
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Graphics pipelines kept for the draws that asked for them, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);

/// Signalled whenever a worker has made a pipeline and at least one waiter is waiting.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
/// Active threads waiting on [`DONE`]; gates lock + `notify_all()` to avoid thundering herds.
static DONE_WAITERS: AtomicUsize = AtomicUsize::new(0);

struct DoneWaiterGuard;
impl DoneWaiterGuard {
    fn enter() -> Self {
        DONE_WAITERS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}
impl Drop for DoneWaiterGuard {
    fn drop(&mut self) {
        DONE_WAITERS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn notify_done() {
    if DONE_WAITERS.load(Ordering::SeqCst) > 0 {
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

/// Startup pre-warm policy (`LARP_PREWARM_MODE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrewarmMode {
    /// Hold menu/world-load only for cold Played Set pipelines (graphics and compute) plus cold
    /// drawn quad-mask variants; hydrate warm Played compute first, then warm Played graphics
    /// (kept live within memory bounds), then unplayed compute, then unplayed graphics gently
    /// in the background tail.
    Smart,
    /// Hold menu/world-load for all listed and created pipelines.
    Full,
    /// Never hold menu/world-load; compile pipelines on first draw/dispatch.
    OnDemand,
}

impl PrewarmMode {
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("full") => Self::Full,
            Some("on_demand") | Some("ondemand") | Some("on-demand") => Self::OnDemand,
            _ => Self::Smart,
        }
    }
}

/// Active startup pre-warm mode for this process (from `LARP_PREWARM_MODE`, default `Smart`).
pub fn prewarm_mode() -> PrewarmMode {
    static MODE: OnceLock<PrewarmMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = PrewarmMode::parse(std::env::var("LARP_PREWARM_MODE").ok().as_deref());
        tracing::info!(?mode, "pipelines: pre-warm mode selected");
        mode
    })
}

/// Optional clean-room early-pipeline seed keys supplied at startup before pipelines are created.
static EARLY_SEED: OnceLock<&'static [&'static str]> = OnceLock::new();

pub fn set_early_seed(seed: &'static [&'static str]) {
    let _ = EARLY_SEED.set(seed);
}

pub(crate) fn early_seed() -> &'static [&'static str] {
    EARLY_SEED.get().copied().unwrap_or(&[])
}

/// Most recent presented frame time, target interval, and monotonic ms timestamp of the
/// last presented frame (for gentle Background Tail auto-pause on frame spikes and full-speed
/// ramp on menus/loading/occluded states).
static LAST_FRAME_TIME_US: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static TARGET_FRAME_TIME_US: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(16_667);
static LAST_PRESENT_MS: AtomicU64 = AtomicU64::new(0);
static PRESENT_OCCLUDED: AtomicBool = AtomicBool::new(false);

fn monotonic_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Records the latest presented frame duration and target interval unconditionally on every
/// present (regardless of `NOHITCH_TELEMETRY`).
pub(crate) fn note_frame_pacing(frame_time_us: u32, target_interval_us: u32) {
    LAST_FRAME_TIME_US.store(frame_time_us, Ordering::Relaxed);
    if target_interval_us > 0 {
        TARGET_FRAME_TIME_US.store(target_interval_us, Ordering::Relaxed);
    }
    LAST_PRESENT_MS.store(monotonic_ms().max(1), Ordering::Relaxed);
}

/// Records whether the swapchain is occluded (minimized/covered) so Background Tail can
/// ramp to full normal-priority speed while gameplay is not displayed.
pub(crate) fn note_present_occluded(occluded: bool) {
    PRESENT_OCCLUDED.store(occluded, Ordering::Relaxed);
}

/// Maximum concurrent workers compiling Background Tail pipelines on the animated menu.
const TAIL_MAX_WORKERS: usize = 2;
/// Minimum and maximum guaranteed Background Tail workers while in-world (even when steady
/// gameplay frame time exceeds 115% of the frame-rate target, e.g. 20–25 fps).
const TAIL_FLOOR_MIN_WORKERS: usize = 2;
const TAIL_FLOOR_MAX_WORKERS: usize = 4;
/// Threshold for an active in-progress frame stall (`since_present_us >= 250 ms`) that
/// pauses even the guaranteed in-world Background Tail floor until frames resume presenting.
const IN_PROGRESS_HITCH_US: u64 = 250_000;
/// Maximum concurrent workers hydrating `TAIL_WARM_GFX` Played graphics PSOs while on the
/// menu (pre-world), capping driver per-thread compiler heap commit amplification.
const TAIL_WARM_GFX_MENU_MAX_WORKERS: usize = 6;
/// Active workers currently compiling a general Background Tail pipeline (reserved under `QUEUE.lock()`).
static TAIL_BUSY: AtomicUsize = AtomicUsize::new(0);
/// Active workers currently hydrating a `TAIL_WARM_GFX` Played graphics pipeline (reserved under `QUEUE.lock()`).
static WARM_GFX_BUSY: AtomicUsize = AtomicUsize::new(0);
/// Logical CPUs left free outside the title's thread-placement core mask (`placement::chosen`),
/// used to scale the guaranteed in-world Background Tail floor (`2..=4` workers).
static FREE_TAIL_CORES: AtomicUsize = AtomicUsize::new(0);

/// Records how many logical CPUs are left free outside the title's bound core mask.
pub(crate) fn set_free_tail_cores(free_cores: usize) {
    FREE_TAIL_CORES.store(free_cores, Ordering::Relaxed);
    tracing::info!(
        free_cores,
        inworld_tail_floor = inworld_tail_floor(free_cores, MOST_WORKERS),
        "pipelines: free cores outside title placement recorded for in-world tail floor"
    );
}

/// Guaranteed in-world Background Tail worker floor (`2..=4`), scaled to the logical CPUs
/// left free outside title thread placement (`free_cores / 2`, clamped to `2..=4`, capped
/// by `max_workers`). When no dedicated free cores are reported (`free_cores == 0`), keeps
/// a gentle 2-worker floor (`2.min(max_workers)`).
pub(crate) fn inworld_tail_floor(free_cores: usize, max_workers: usize) -> usize {
    let scaled = if free_cores == 0 {
        TAIL_FLOOR_MIN_WORKERS
    } else {
        (free_cores / 2).clamp(TAIL_FLOOR_MIN_WORKERS, TAIL_FLOOR_MAX_WORKERS)
    };
    scaled.min(max_workers)
}

/// OS scheduling priority for a Background Tail worker pop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TailPriority {
    /// Startup menu hold, world-load render-phase build, pre-first-frame, or occluded window.
    Normal,
    /// Guaranteed in-world Background Tail floor (runs on free cores even above target frame time).
    BelowNormal,
    /// Gentle pre-world animated menu background tail.
    Lowest,
}

/// Active Background Tail policy: whether tail pops are allowed, whether unplayed `TAIL`
/// pops are allowed, max concurrent general tail workers, max concurrent `TAIL_WARM_GFX`
/// hydration workers (capped at 6 pre-world on the menu), and the OS thread priority for
/// popped tail work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TailPolicy {
    pub allow: bool,
    pub allow_unplayed: bool,
    pub max_workers: usize,
    pub max_warm_gfx_workers: usize,
    pub priority: TailPriority,
}

/// Parses `LARP_INWORLD_TAIL_PAUSE`: strictly opt-in (`"1"`, `"true"`, `"on"`, trimmed,
/// case-insensitive -> `true`; unset, empty, `"0"`, or any other value -> `false`).
pub(crate) fn parse_inworld_tail_pause(value: Option<&str>) -> bool {
    let Some(raw) = value else {
        return false;
    };
    let trimmed = raw.trim();
    trimmed == "1" || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("on")
}

/// Whether `LARP_INWORLD_TAIL_PAUSE` is enabled for this process (strictly default OFF).
pub(crate) fn inworld_tail_pause() -> bool {
    static PAUSE: OnceLock<bool> = OnceLock::new();
    *PAUSE.get_or_init(|| {
        let on = parse_inworld_tail_pause(std::env::var("LARP_INWORLD_TAIL_PAUSE").ok().as_deref());
        if on {
            tracing::info!(
                "host pipeline workers: in-world unplayed tail shader pause enabled via LARP_INWORLD_TAIL_PAUSE"
            );
        }
        on
    })
}

/// Pure policy deciding Background Tail concurrency and priority:
/// - While any title thread is blocked waiting on a missed pipeline (`in_wait > 0`):
///   pauses Background Tail immediately so 100% of CPU and GPU compiler slots serve the
///   live `REQUESTED` pipeline.
/// - During startup menu hold, world-load phase build, pre-first-frame startup, or an
///   occluded/minimized window (`bulk_building || non_gameplay_ramp`): ramps general
///   Background Tail to `max_workers` at `TailPriority::Normal` whenever at least one
///   compile slot of commit headroom is free (`reserve + COMMIT_PER_SLOT`), while capping
///   `TAIL_WARM_GFX` at `TAIL_WARM_GFX_MENU_MAX_WORKERS` (6) pre-world to prevent
///   18-worker driver heap bloat.
/// - Tight commit headroom (`< reserve + 2 GiB`): pauses Background Tail immediately.
/// - During active in-world gameplay (`in_world`): pauses immediately during an active
///   in-progress freeze (`since_present_us >= 250 ms`), otherwise keeps a guaranteed
///   `inworld_tail_floor(free_cores, max_workers)` (`2..=4`) worker floor at
///   `TailPriority::BelowNormal` even when steady gameplay frame time exceeds 115% of
///   the frame-rate target (e.g. 20–25 fps / 40–50 ms frames) so the tail never stalls
///   indefinitely while free cores sit idle. When `inworld_pause` (`LARP_INWORLD_TAIL_PAUSE`)
///   is enabled and `active_gameplay` is true, sets `allow_unplayed = false` so only warm
///   Played hydration (`TAIL_WARM`, `TAIL_WARM_GFX`) runs alongside live `REQUESTED` and
///   `QUEUED` work during active gameplay, resuming unplayed tail when draws drop on a
///   pause menu, low-draw loading screen, or return to the title menu.
/// - During smooth animated menus (`!in_world`): caps general tail at `TAIL_MAX_WORKERS`
///   (2) and `TAIL_WARM_GFX` at `TAIL_WARM_GFX_MENU_MAX_WORKERS` (6) at
///   `TailPriority::Lowest`, pausing on frame spikes (`> 115%` of target).
#[allow(clippy::too_many_arguments)]
pub(crate) fn tail_policy(
    bulk_building: bool,
    non_gameplay_ramp: bool,
    in_world: bool,
    in_wait: u64,
    max_workers: usize,
    free_cores: usize,
    last_frame_us: u32,
    since_present_us: u64,
    target_frame_us: u32,
    avail_commit_bytes: u64,
    reserve_bytes: u64,
    active_gameplay: bool,
    inworld_pause: bool,
) -> TailPolicy {
    let paused = TailPolicy {
        allow: false,
        allow_unplayed: false,
        max_workers: 0,
        max_warm_gfx_workers: 0,
        priority: TailPriority::Lowest,
    };
    if in_wait > 0 {
        return paused;
    }
    if bulk_building || non_gameplay_ramp {
        if avail_commit_bytes >= reserve_bytes.saturating_add(COMMIT_PER_SLOT) && max_workers > 0 {
            let max_warm_gfx = if in_world {
                max_workers
            } else {
                TAIL_WARM_GFX_MENU_MAX_WORKERS.min(max_workers)
            };
            return TailPolicy {
                allow: true,
                allow_unplayed: true,
                max_workers,
                max_warm_gfx_workers: max_warm_gfx,
                priority: TailPriority::Normal,
            };
        }
        return paused;
    }
    if avail_commit_bytes < reserve_bytes.saturating_add(2 * GIB) {
        return paused;
    }
    if in_world {
        if since_present_us >= IN_PROGRESS_HITCH_US {
            return paused;
        }
        let floor = inworld_tail_floor(free_cores, max_workers);
        return TailPolicy {
            allow: floor > 0,
            allow_unplayed: !(inworld_pause && active_gameplay),
            max_workers: floor,
            max_warm_gfx_workers: floor,
            priority: TailPriority::BelowNormal,
        };
    }
    if target_frame_us > 0 {
        let ceiling = u64::from(target_frame_us) * 115 / 100;
        let worst_us = u64::from(last_frame_us).max(since_present_us);
        if worst_us > ceiling {
            return paused;
        }
    }
    let cap = TAIL_MAX_WORKERS.min(max_workers);
    let warm_gfx_cap = TAIL_WARM_GFX_MENU_MAX_WORKERS.min(max_workers);
    TailPolicy {
        allow: cap > 0,
        allow_unplayed: true,
        max_workers: cap,
        max_warm_gfx_workers: warm_gfx_cap,
        priority: TailPriority::Lowest,
    }
}

fn current_tail_policy() -> TailPolicy {
    let avail = available_commit_bytes_cached().unwrap_or(u64::MAX);
    let max_workers = usize::try_from(WORKERS.load(Ordering::Relaxed)).unwrap_or(MOST_WORKERS).max(1);
    let last_present = LAST_PRESENT_MS.load(Ordering::Relaxed);
    let pre_first_frame = last_present == 0;
    let non_gameplay_ramp = PRESENT_OCCLUDED.load(Ordering::Relaxed) || pre_first_frame;
    let since_present_us = if pre_first_frame {
        0
    } else {
        monotonic_ms().saturating_sub(last_present).saturating_mul(1_000)
    };
    tail_policy(
        bulk_building(),
        non_gameplay_ramp,
        IN_WORLD.load(Ordering::Relaxed),
        IN_WAIT.load(Ordering::Relaxed),
        max_workers,
        FREE_TAIL_CORES.load(Ordering::Relaxed),
        LAST_FRAME_TIME_US.load(Ordering::Relaxed),
        since_present_us,
        TARGET_FRAME_TIME_US.load(Ordering::Relaxed),
        avail,
        commit_reserve_bytes(),
        ACTIVE_GAMEPLAY.load(Ordering::Acquire),
        inworld_tail_pause(),
    )
}

/// RAII reservation of one Background Tail worker slot, acquired atomically under `QUEUE.lock()`.
struct TailSlotGuard<'a>(&'a AtomicUsize);

impl Drop for TailSlotGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet (all tiers).
static WAITING: AtomicU64 = AtomicU64::new(0);
/// Essential + requested pipelines queued and not made yet (gates menu/world-load holds).
static ESSENTIAL_WAITING: AtomicU64 = AtomicU64::new(0);
/// Essential + requested pipelines finished.
static ESSENTIAL_FINISHED: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    if p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::SeqCst, Ordering::Relaxed).is_ok()
    {
        ensure_played_loaded();
        super::played::note(&p.key);
        if let Some(base) = &p.base {
            super::played::note(&base.key);
            // The next start makes the variant with its pipeline ([`listed`]).
            super::created::note_quad(&base.key);
        }
    }
    if p.made.get().is_none() && !p.promote_prehydrated() {
        let _ft = crate::frametime::enter(crate::frametime::Bucket::PipelineWait);
        let stood = Instant::now();
        start(p, REQUESTED);
        if p.made.get().is_none() && !p.promote_prehydrated() {
            let waited = if waits_for_all() {
                wait_for(p, frame);
                true
            } else {
                let mut waited = wait(p, frame);
                if p.made.get().is_none()
                    && !p.promote_prehydrated()
                    && p.lasting()
                    && p.asked.load(Ordering::Relaxed) == frame
                {
                    waited |= wait_lasting(p, frame);
                }
                waited
            };
            note_stood(waited, stood.elapsed().as_micros() as u64, p.made.get().is_none());
        }
    }
    p.made.get()?.as_ref()
}

/// Since the frame line last took them ([`title_stood`]), in every build:
/// draws and dispatches that waited for their pipeline ([`ready`]: it was
/// not made when they asked, and the frame's budget or the waits past it
/// had time left), the microseconds they waited, the pipelines the asking
/// threads made themselves ([`make_here`]), and the draws and dispatches
/// dropped with their pipeline not made (after a wait or with no time
/// left to wait). A stall's report notes a making or a wait only while it
/// lasts: a title thread that made one pipeline after another from its
/// blob stood "between submissions" for seconds with nothing noted at the
/// moment the report looked.
static STOOD: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A draw or dispatch whose pipeline was not made when it asked: it
/// `waited` (for `us` microseconds) or not, and is dropped if the
/// pipeline is still `unmade` ([`STOOD`]).
fn note_stood(waited: bool, us: u64, unmade: bool) {
    if waited {
        STOOD[0].fetch_add(1, Ordering::Relaxed);
        STOOD[1].fetch_add(us, Ordering::Relaxed);
    }
    if unmade {
        STOOD[3].fetch_add(1, Ordering::Relaxed);
    }
}

/// [`STOOD`], taken.
pub(crate) fn title_stood() -> [u64; 4] {
    std::array::from_fn(|i| STOOD[i].swap(0, Ordering::Relaxed))
}

/// The microseconds of [`STOOD`] as they stand, not taken (the performance
/// overlay's look at each frame; the frame line takes them to 0).
pub(crate) fn stood_us_now() -> u64 {
    STOOD[1].load(Ordering::Relaxed)
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`larp_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`LARP_D3D12_GBV` with the debug layer; `crate::host`). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("LARP_D3D12_DEBUG").is_some()
            && std::env::var_os("LARP_D3D12_GBV").is_some()
    })
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    if claim(p) {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        let _waiter = DoneWaiterGuard::enter();
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() && !p.promote_prehydrated() {
            held = done.wait_timeout(held, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While essential pipelines are queued ([`ESSENTIAL_WAITING`]), during the
/// startup menu hold ([`HOLD`]) or render-phase load ([`AT_PHASES`]), or while
/// a title thread waits on a missed pipeline ([`IN_WAIT`]), keep the title's
/// watchdog alive. Smart Pre-warm's Background Tail alone never feeds the
/// watchdog during normal gameplay so genuine gameplay hangs are never masked.
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("larp-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                if at != 0
                    && (ESSENTIAL_WAITING.load(Ordering::Relaxed) != 0
                        || IN_WAIT.load(Ordering::Relaxed) != 0
                        || HOLD.load(Ordering::Relaxed)
                        || AT_PHASES.load(Ordering::Relaxed)
                        || feeds_always())
                {
                    // SAFETY: the heartbeat of this build of the title
                    // (`larp_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (an imposter-transform pass: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(p.clone());
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (a decoration-bake pixel shader) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != TAIL && state != TAIL_WARM_GFX && state != TAIL_WARM && state != QUEUED && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Duration threshold above which a synchronous title-thread [`make_here`] call logs
/// an `INFO` diagnostic line showing whether the stall was a cache miss, blob refusal, or load.
const SLOW_MAKE_HERE_MS: u64 = 250;

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
fn make_here(p: &Arc<Pending>) {
    let was_warmed = p.warmed.load(Ordering::Relaxed);
    super::blobs::reset_last_blob_info();
    let began = Instant::now();
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    p.make();
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    let ms = began.elapsed().as_millis() as u64;
    if ms >= SLOW_MAKE_HERE_MS {
        tracing::info!(
            ms,
            key = %p.key,
            is_compute = p.computes(),
            is_quad_variant = p.base.is_some(),
            in_played = super::played::is_played(&p.key),
            was_warmed,
            created_in_world = p.created_in_world.load(Ordering::Relaxed),
            blob_outcome = super::blobs::last_blob_outcome().as_str(),
            blob_bytes = super::blobs::last_blob_bytes(),
            "pipeline: slow title-thread PipelineMake"
        );
    }
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    STOOD[2].fetch_add(1, Ordering::Relaxed);
    finished_pending(p);
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `larp-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end. False: nothing was left to wait.
fn wait_lasting(p: &Arc<Pending>, frame: u64) -> bool {
    let _zone = larp_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return false;
    }
    let started = Instant::now();
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
    true
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed.
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let _waiter = DoneWaiterGuard::enter();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() && !p.promote_prehydrated() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
pub(crate) fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.get_or_insert_with(HashMap::new).entry(p.key.clone()).or_insert_with(|| Arc::new(p)).clone()
}

/// Hands `p` to the workers at `priority` unless it is already queued at that
/// priority or higher, made, or one of its shaders is skipped (`LARP_SKIP_PIPELINES`).
fn queue_at(p: &Arc<Pending>, priority: u8) {
    // One made and released already has its blob: its first draw makes it.
    if p.warmed.load(Ordering::Relaxed) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, priority);
    }
}

/// Maximum number of Played Set graphics pipelines kept pre-hydrated live in memory
/// (eliminates world-entry synchronous `PipelineMake` freezes while bounding RAM usage).
const PLAYED_GFX_KEEP_CAP: u64 = 4_096;

/// Pre-world (menu/loading) Windows commit headroom required above `commit_reserve_bytes()`
/// to keep pre-hydrated Played Set graphics pipelines live in memory, reserving ~10 GiB
/// for the upcoming world load so in-world commit headroom stays safely above 4 GiB.
const PLAYED_GFX_PREWORLD_HEADROOM: u64 = 10 * GIB;

/// In-world Windows commit headroom required above `commit_reserve_bytes()` to keep
/// newly hydrated Played Set graphics pipelines live in memory.
const PLAYED_GFX_INWORLD_HEADROOM: u64 = 2 * GIB;

/// In-world safety-valve threshold: if commit headroom falls below `commit_reserve_bytes() + 1 GiB`
/// while in-world, release pre-hydrated Played graphics PSOs that have not been drawn yet.
const PLAYED_GFX_EVICT_HEADROOM: u64 = GIB;

/// Average draws/frame threshold distinguishing active in-world gameplay (thousands of draws)
/// from the menu and loading screens (1–20 draws).
const IN_WORLD_DRAW_THRESHOLD: u64 = 250;

/// Whether the title has entered active world rendering (`draws/frame >= IN_WORLD_DRAW_THRESHOLD`).
static IN_WORLD: AtomicBool = AtomicBool::new(false);
/// Live indicator of whether the latest 1-second draw average is active gameplay
/// (`draws/frame >= IN_WORLD_DRAW_THRESHOLD`); drops back to `false` on pause menus,
/// low-draw loading screens, or returning to the title menu while [`IN_WORLD`] stays latched.
static ACTIVE_GAMEPLAY: AtomicBool = AtomicBool::new(false);

/// Live Played Set graphics pipelines kept pre-hydrated (in `Pending::prehydrated` or `Pending::made`).
static KEPT_PLAYED_GFX: AtomicU64 = AtomicU64::new(0);
/// Whether the memory guard has logged once that Played graphics hydration paused.
static PLAYED_GFX_GUARD_SAID: AtomicBool = AtomicBool::new(false);
/// Registry of pre-hydrated Played graphics `Pending` entries eligible for in-world
/// safety-valve eviction if still un-drawn under commit pressure.
static PREHYDRATED: Mutex<Vec<Weak<Pending>>> = Mutex::new(Vec::new());
/// Whether the in-world commit safety valve has logged its one-time release summary.
static SAFETY_VALVE_SAID: AtomicBool = AtomicBool::new(false);

/// Updates the one-way [`IN_WORLD`] latch and live [`ACTIVE_GAMEPLAY`] flag from the latest
/// 1-second average draws/frame, waking paused workers immediately when leaving active gameplay
/// while `LARP_INWORLD_TAIL_PAUSE` is enabled.
fn update_world_draws_state(draws_per_frame: u64, inworld_pause: impl FnOnce() -> bool, available: &Condvar) {
    if draws_per_frame >= IN_WORLD_DRAW_THRESHOLD {
        IN_WORLD.store(true, Ordering::Relaxed);
    }
    let active = draws_per_frame >= IN_WORLD_DRAW_THRESHOLD;
    let prev = ACTIVE_GAMEPLAY.swap(active, Ordering::Release);
    if prev && !active && inworld_pause() {
        available.notify_all();
    }
}

/// Records the host's 1-second average draws/frame so commit guards distinguish menu/loading
/// from in-world gameplay, track live gameplay vs. pause/loading/menu transitions for
/// `LARP_INWORLD_TAIL_PAUSE`, and run the in-world commit safety valve.
pub(crate) fn note_world_draws(draws_per_frame: u64) {
    update_world_draws_state(draws_per_frame, inworld_tail_pause, &AVAILABLE);
    if IN_WORLD.load(Ordering::Relaxed) {
        check_commit_safety_valve();
    }
}

/// Pure policy: commit headroom floor required to keep pre-hydrated Played graphics PSOs.
pub(crate) fn played_gfx_headroom_floor(in_world: bool, reserve_bytes: u64) -> u64 {
    reserve_bytes.saturating_add(if in_world {
        PLAYED_GFX_INWORLD_HEADROOM
    } else {
        PLAYED_GFX_PREWORLD_HEADROOM
    })
}

/// Pure policy: whether the in-world safety valve should release un-drawn kept Played
/// graphics PSOs (`in_world && avail_commit < reserve + 1 GiB`).
pub(crate) fn should_evict_prehydrated(in_world: bool, avail_commit: u64, reserve_bytes: u64) -> bool {
    in_world && avail_commit < reserve_bytes.saturating_add(PLAYED_GFX_EVICT_HEADROOM)
}

/// Pure eviction primitive shared by the in-world safety valve and unit tests (preserving
/// strict lock order `queue_lock -> prehydrated`): evicts an un-drawn pre-hydrated PSO
/// (`asked == u64::MAX`), resets `warmed = true` and `queue_state = NOT_QUEUED` so any
/// subsequent draw cleanly reloads it from its cached blob on disk, and returns `(value, bytes)`
/// to be dropped OUTSIDE `queue_lock`. Never evicts an already-drawn (`asked != u64::MAX`) PSO.
fn evict_prehydrated_slot<T>(
    queue_lock: &Mutex<Queue>,
    asked: &AtomicU64,
    warmed: &AtomicBool,
    queue_state: &AtomicU8,
    prehydrated: &Prehydrated<T>,
) -> Option<(T, u64)> {
    if !prehydrated.is_present() || asked.load(Ordering::Acquire) != u64::MAX {
        return None;
    }
    let _queue = queue_lock.lock().unwrap_or_else(|e| e.into_inner());
    if asked.load(Ordering::Acquire) != u64::MAX {
        return None;
    }
    let taken = prehydrated.take()?;
    warmed.store(true, Ordering::Relaxed);
    queue_state.store(NOT_QUEUED, Ordering::Relaxed);
    Some(taken)
}

/// Runs the in-world commit safety valve: if in-world and commit headroom falls below
/// `commit_reserve_bytes() + 1 GiB`, releases all pre-hydrated Played graphics PSOs
/// that have not been drawn yet (`asked == u64::MAX`) so they reload from disk if needed,
/// and logs the release once with count and MB.
pub(crate) fn check_commit_safety_valve() {
    let in_world = IN_WORLD.load(Ordering::Relaxed);
    if !in_world {
        return;
    }
    let Some(avail) = available_commit_bytes_cached() else { return };
    let reserve = commit_reserve_bytes();
    if !should_evict_prehydrated(in_world, avail, reserve) {
        return;
    }
    let candidates: Vec<Arc<Pending>> = {
        let mut reg = PREHYDRATED.lock().unwrap_or_else(|e| e.into_inner());
        if reg.is_empty() {
            return;
        }
        reg.drain(..)
            .filter_map(|w| w.upgrade())
            .filter(|p| p.prehydrated.is_present())
            .collect()
    };
    let mut released_count: u64 = 0;
    let mut released_bytes: u64 = 0;
    for p in candidates {
        if let Some((hp, bytes)) =
            evict_prehydrated_slot(&QUEUE, &p.asked, &p.warmed, &p.queue_state, &p.prehydrated)
        {
            drop(hp);
            released_count += 1;
            released_bytes += bytes;
        }
    }
    if released_count > 0 {
        let _ = KEPT_PLAYED_GFX.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
            Some(cur.saturating_sub(released_count))
        });
        RELEASED.fetch_add(released_count, Ordering::Relaxed);
        if !SAFETY_VALVE_SAID.swap(true, Ordering::Relaxed) {
            tracing::info!(
                released_count,
                released_mb = released_bytes >> 20,
                commit_headroom_gb = format_args!("{:.1}", avail as f64 / GIB as f64),
                commit_reserve_gb = reserve / GIB,
                "pipelines: safety valve released un-drawn kept Played graphics PSOs under commit pressure"
            );
        }
    }
}

/// Pure policy: whether a compute pipeline should be kept live in `Pending::made` without
/// having been asked yet.
/// - In `Smart` mode: ONLY Played Set compute pipelines stay live (hydrated in `TAIL_WARM`
///   so world entry never stalls); unplayed compute pipelines are released/warm-skipped and
///   reload from their cached blob on first dispatch.
/// - In `Full` / `OnDemand` modes: all compute pipelines stay live (unless offline prewarm).
pub(crate) fn should_keep_compute(
    mode: PrewarmMode,
    is_compute: bool,
    in_played_set: bool,
    offline: bool,
) -> bool {
    is_compute && !offline && (mode != PrewarmMode::Smart || in_played_set)
}

/// Pure policy: whether a Played Set graphics/mesh pipeline should be pre-hydrated and
/// kept live in `Pending::prehydrated` rather than warm-skipped/released until first draw.
#[allow(clippy::too_many_arguments)]
pub(crate) fn should_keep_played_graphics(
    mode: PrewarmMode,
    is_compute: bool,
    in_played_set: bool,
    offline: bool,
    in_world: bool,
    kept_so_far: u64,
    avail_commit: u64,
    reserve_bytes: u64,
) -> bool {
    mode == PrewarmMode::Smart
        && !is_compute
        && in_played_set
        && !offline
        && kept_so_far < PLAYED_GFX_KEEP_CAP
        && avail_commit >= played_gfx_headroom_floor(in_world, reserve_bytes)
}

fn keep_played_graphics_now(is_compute: bool, in_played_set: bool) -> bool {
    let mode = prewarm_mode();
    let offline = OFFLINE.load(Ordering::Relaxed);
    let in_world = IN_WORLD.load(Ordering::Relaxed);
    let kept = KEPT_PLAYED_GFX.load(Ordering::Relaxed);
    let avail = available_commit_bytes_cached().unwrap_or(u64::MAX);
    let reserve = commit_reserve_bytes();
    let ok = should_keep_played_graphics(mode, is_compute, in_played_set, offline, in_world, kept, avail, reserve);
    if !ok
        && mode == PrewarmMode::Smart
        && !is_compute
        && in_played_set
        && !offline
        && !PLAYED_GFX_GUARD_SAID.swap(true, Ordering::Relaxed)
    {
        let floor = played_gfx_headroom_floor(in_world, reserve);
        tracing::info!(
            played_gfx_kept = kept,
            played_gfx_keep_cap = PLAYED_GFX_KEEP_CAP,
            played_gfx_mb = super::blobs::loaded_graphics_blob_bytes() >> 20,
            in_world,
            floor_gb = floor / GIB,
            commit_headroom_gb = format_args!("{:.1}", avail as f64 / GIB as f64),
            commit_reserve_gb = reserve / GIB,
            "pipelines: Played graphics hydration paused by memory guard (already-kept PSOs stay live)"
        );
    }
    ok
}

/// Decides which queue tier a newly listed or created pipeline enters under `mode`.
/// Returns `None` in `OnDemand` mode (wait for first draw/dispatch).
///
/// In `Smart` mode:
/// - Cold Played Set pipelines (graphics or compute) enter blocking `QUEUED` (Essential).
/// - Warm Played Set compute pipelines (`is_compute && is_warm`) enter non-blocking `TAIL_WARM`
///   (hydrated first in Background Tail without holding menu input).
/// - Warm Played Set graphics pipelines (`!is_compute && is_warm`) enter non-blocking
///   `TAIL_WARM_GFX` (hydrated right behind warm Played compute and kept live in memory so
///   world entry does not stall title recording threads).
/// - Unplayed compute and graphics pipelines enter `TAIL` (unplayed compute popped ahead of
///   unplayed graphics).
pub(crate) fn initial_priority(mode: PrewarmMode, is_compute: bool, in_played_set: bool, is_warm: bool) -> Option<u8> {
    match mode {
        PrewarmMode::OnDemand => None,
        PrewarmMode::Full => Some(QUEUED),
        PrewarmMode::Smart => {
            if in_played_set {
                if !is_warm {
                    Some(QUEUED)
                } else if is_compute {
                    Some(TAIL_WARM)
                } else {
                    Some(TAIL_WARM_GFX)
                }
            } else {
                Some(TAIL)
            }
        }
    }
}

/// Whether a listed base pipeline counts toward blocking `essential_queued` (gating
/// `HOLD` and `hold_empty_duration`).
#[cfg(test)]
pub(crate) fn counts_as_essential(mode: PrewarmMode, is_compute: bool, in_played_set: bool, is_warm: bool) -> bool {
    let keep_in_memory = should_keep_compute(mode, is_compute, in_played_set, false)
        || (mode == PrewarmMode::Smart && !is_compute && in_played_set);
    !can_pre_skip_warm(is_warm, keep_in_memory)
        && initial_priority(mode, is_compute, in_played_set, is_warm) == Some(QUEUED)
}

/// Whether `listed()` should pre-create the quad-mask variant for a graphics pipeline.
///
/// In `Full` mode, keeps target-set expansion for exhaustive pre-warming.
/// In `Smart` mode, restricts quad-mask pre-warming to pipelines actually recorded in
/// `quad-pipelines.txt` (`base_in_quads`) or whose quad-mask key is in the Played Set
/// (`quad_in_played`), avoiding target-set fan-out into thousands of uncached variants.
pub(crate) fn should_prewarm_quad_variant(
    mode: PrewarmMode,
    base_in_quads: bool,
    quad_in_played: bool,
    target_set_matches: bool,
) -> bool {
    match mode {
        PrewarmMode::OnDemand => false,
        PrewarmMode::Full => target_set_matches,
        PrewarmMode::Smart => base_in_quads || quad_in_played,
    }
}

/// Queue tier for a pre-warmed quad-mask variant once [`should_prewarm_quad_variant`] is true.
pub(crate) fn quad_variant_priority(mode: PrewarmMode, base_in_quads: bool, quad_in_played: bool) -> Option<u8> {
    match mode {
        PrewarmMode::OnDemand => None,
        PrewarmMode::Full => Some(QUEUED),
        PrewarmMode::Smart => (base_in_quads || quad_in_played).then_some(QUEUED),
    }
}

/// Whether a listed/created pipeline can skip allocation and queueing completely on a warm-index hit.
/// Pipelines that stay live in memory (`keep_in_memory`: Played compute in Smart mode, all compute in
/// Full mode, or Played graphics while under cap & headroom floor) are hydrated instead of skipped;
/// all other warm pipelines (unplayed graphics, over-guard Played graphics, and unplayed compute in
/// Smart mode) skip in 0 ms and reload from their cached blob if ever used.
pub(crate) fn can_pre_skip_warm(is_warm: bool, keep_in_memory: bool) -> bool {
    is_warm && !keep_in_memory
}

/// Zero-allocation pre-queue warm skip for `created()`: if an unasked, unqueued pipeline
/// not kept pre-hydrated in memory (`!keep_in_memory`) is already indexed in the active
/// Pipeline Pack warm index, mark it warmed immediately without pushing into `QUEUE` or
/// waking worker threads.
fn pre_skip_warm_pending(p: &Pending, keep_in_memory: bool, has_warm: impl FnOnce(&str) -> bool) -> bool {
    if keep_in_memory
        || p.made.get().is_some()
        || p.prehydrated.is_present()
        || p.asked.load(Ordering::Relaxed) != u64::MAX
    {
        return false;
    }
    if p.warmed.load(Ordering::Relaxed) {
        return true;
    }
    if p.queue_state.load(Ordering::Relaxed) != NOT_QUEUED {
        return false;
    }
    if !has_warm(&p.key) {
        return false;
    }
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.asked.load(Ordering::Relaxed) != u64::MAX || p.queue_state.load(Ordering::Relaxed) != NOT_QUEUED {
        return false;
    }
    if !p.warmed.swap(true, Ordering::Relaxed) {
        super::blobs::PASSED_OVER.fetch_add(1, Ordering::Relaxed);
    }
    true
}

/// Returns `(primary_shader_hash, secondary_shader_hash)` for shader-group batch ordering
/// so GPU drivers compile related permutations consecutively with minimal lock contention.
pub(crate) fn shader_group_key(p: &Pending) -> (&str, &str) {
    let first = p.shaders.first().map_or("", |s| s.hash.as_str());
    let second = p.shaders.get(1).map_or("", |s| s.hash.as_str());
    (first, second)
}

/// Sorts a batch of pipelines by shared shader hashes so workers feed related PSOs
/// consecutively to the GPU driver compiler.
pub(crate) fn sort_by_shader_group(batch: &mut [Arc<Pending>]) {
    batch.sort_by(|a, b| shader_group_key(a).cmp(&shader_group_key(b)).then_with(|| a.key.cmp(&b.key)));
}

/// Sorts Background Tail pipelines with unplayed compute pipelines ahead of unplayed
/// graphics permutations (since a late compute miss is costlier than a graphics miss),
/// then clustered by shared shader hashes.
pub(crate) fn sort_tail_by_compute_then_shader_group(batch: &mut [Arc<Pending>]) {
    batch.sort_by(|a, b| {
        (!a.computes())
            .cmp(&(!b.computes()))
            .then_with(|| shader_group_key(a).cmp(&shader_group_key(b)))
            .then_with(|| a.key.cmp(&b.key))
    });
}

/// Whether this process is the offline pre-compile ([`super::prewarm`]): no
/// title draws or dispatches, so no pipeline is kept alive once made.
static OFFLINE: AtomicBool = AtomicBool::new(false);

/// This process pre-compiles pipelines offline: none is kept once made, its
/// blob on disk is what the run is for.
pub(crate) fn set_offline() {
    OFFLINE.store(true, Ordering::Relaxed);
}

/// Hands `p` to the workers for the offline pre-compile, ahead of nothing but
/// what was handed before it (one tier, in order); whether it was taken (one
/// with a shader skipped by `LARP_SKIP_PIPELINES` is not, and never settles).
pub(crate) fn queue_offline(p: &Arc<Pending>) -> bool {
    if p.shaders.is_empty() || super::skipped_shader(&p.shaders).is_some() {
        return false;
    }
    start(p, QUEUED);
    true
}

/// How a pipeline handed to [`queue_offline`] stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Offline {
    Waiting,
    Made,
    /// The host refused it or its shaders do not translate.
    Failed,
}

/// Where `p` stands: made and released (its blob is on disk), kept as made
/// with no pipeline, or still queued or being made.
pub(crate) fn offline_state(p: &Pending) -> Offline {
    match p.made.get() {
        Some(None) => Offline::Failed,
        Some(Some(_)) => Offline::Made,
        None if p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED => Offline::Made,
        None => Offline::Waiting,
    }
}

/// Queue tier for a pipeline created dynamically by the title (`created()`).
/// While pre-world (`!in_world`), delegates directly to [`initial_priority`] so startup holds
/// and warm menu unlock (`HOLD_EMPTY_WARM`) never change. Once in-world (`in_world == true`)
/// in `Smart` mode, newly created pipelines enter non-blocking `QUEUED` (since `HOLD` and
/// `AT_PHASES` are already false) so workers compile/hydrate them at `BelowNormal` priority
/// ahead of `TAIL` before the upcoming area or fight draws with them.
pub(crate) fn inworld_created_priority(
    mode: PrewarmMode,
    is_compute: bool,
    in_played_set: bool,
    is_warm: bool,
    in_world: bool,
) -> Option<u8> {
    if mode == PrewarmMode::Smart && in_world {
        return Some(QUEUED);
    }
    initial_priority(mode, is_compute, in_played_set, is_warm)
}

/// Hands `p` to the workers according to the active [`PrewarmMode`] and world state.
fn queue(p: &Arc<Pending>, in_played_set: bool, is_warm: bool, in_world: bool) {
    if let Some(prio) = inworld_created_priority(prewarm_mode(), p.computes(), in_played_set, is_warm, in_world) {
        queue_at(p, prio);
    }
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    if p.made.get().is_some() || p.prehydrated.is_present() || p.warmed.load(Ordering::Relaxed) {
        return p;
    }
    let in_world = IN_WORLD.load(Ordering::Relaxed);
    if in_world {
        p.created_in_world.store(true, Ordering::Relaxed);
    }
    let in_played = is_in_seed_or_played(&p.key);
    let effective_played = in_played || in_world;
    let keep_in_memory = should_keep_compute(prewarm_mode(), p.computes(), effective_played, false)
        || keep_played_graphics_now(p.computes(), effective_played);
    let is_warm = super::blobs::warm_has_key(&p.key, crate::shader_cache::build_stamp());
    if pre_skip_warm_pending(&p, keep_in_memory, |_| is_warm) {
        return p;
    }
    queue(&p, in_played, is_warm, in_world);
    p
}

/// Loads the Played Set once from `<cache>/pipelines/played-pipelines.txt` (seeding
/// from the clean-room early-pipeline list on first run when no saved file exists).
pub(crate) fn ensure_played_loaded() {
    static LOADED: std::sync::Once = std::sync::Once::new();
    LOADED.call_once(|| {
        let dir = super::blobs::dir().map(|d| d.as_path());
        let loaded = super::played::load_initial(dir, early_seed());
        tracing::info!(played_keys = loaded.len(), "pipelines: Played Set initialized");
    });
}

fn is_in_seed_or_played(key: &str) -> bool {
    ensure_played_loaded();
    super::played::is_played(key)
}

/// Zero-work warm-start skip checked BEFORE `pretranslate_shaders` and BEFORE
/// `CompileGate::enter`: if an unasked pipeline not kept live in memory (`!keep_in_memory`)
/// is already indexed in the active Pipeline Pack warm index for `build_stamp`, mark it
/// warmed and release immediately with zero shader decode, root-signature creation, or NTFS syscalls.
fn try_warm_skip_with(p: &Pending, keep_in_memory: bool, has_warm: impl FnOnce(&str) -> bool) -> bool {
    if keep_in_memory || p.asked.load(Ordering::Relaxed) != u64::MAX {
        return false;
    }
    if !has_warm(&p.key) {
        return false;
    }
    let released = {
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let asked = p.asked.load(Ordering::Relaxed) != u64::MAX;
        if !asked {
            p.warmed.store(true, Ordering::Relaxed);
            p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        }
        !asked
    };
    if released {
        super::blobs::PASSED_OVER.fetch_add(1, Ordering::Relaxed);
        notify_done();
    }
    released
}

fn effective_played(p: &Pending) -> bool {
    super::played::is_played(&p.key) || p.created_in_world.load(Ordering::Relaxed)
}

fn try_warm_skip(p: &Pending) -> bool {
    let played = effective_played(p);
    let keep_in_memory =
        should_keep_compute(prewarm_mode(), p.computes(), played, OFFLINE.load(Ordering::Relaxed))
            || keep_played_graphics_now(p.computes(), played);
    try_warm_skip_with(p, keep_in_memory, |key| {
        super::blobs::warm_has_key(key, crate::shader_cache::build_stamp())
    })
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// With each listed pipeline, in `Full` mode also queues the quad mask variant
/// ([`Pending::quad_of`]) if it draws to a target set a variant was drawn with;
/// in `Smart` mode queues only the exact quad mask variants recorded in
/// `quad-pipelines.txt` or present in the Played Set (avoiding target-set
/// fan-out into thousands of uncached clones). The title sets a quad sample
/// mask for the fading draws of its G-buffer draw lists, LOD cross-fades and
/// entity alpha, and one title pipeline serves its masked and unmasked draws:
/// which pipelines fade is said only at the draw, so any brand-new quad draw
/// records itself via `created::note_quad` and waits on demand.
fn listed() {
    let mode = prewarm_mode();
    if mode == PrewarmMode::OnDemand {
        LISTED_QUEUED.store(true, Ordering::Relaxed);
        progress();
        return;
    }
    HOLD.store(true, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("larp-pipelines-listed".into()).spawn(move || {
        let began = Instant::now();
        let list = super::created::list();
        // Only the index of the stored containers is read here; a container is
        // read from the file when a pipeline needs compiling, none for a warm one.
        let store = super::created::ShaderStore::open();
        let with_variant = super::created::quads();
        let stamp = crate::shader_cache::build_stamp();
        ensure_played_loaded();
        let target_sets: HashSet<String> = if mode == PrewarmMode::Full {
            list.iter()
                .filter(|listed| with_variant.contains(&listed.key()))
                .filter_map(|listed| Some(listed.graphics()?.target_set()))
                .collect()
        } else {
            HashSet::new()
        };
        let [
            mut essential_count,
            mut warm_compute_count,
            mut warm_gfx_count,
            mut tail_count,
            mut variants,
            mut without_shader,
            mut pre_skipped,
        ] = [0u64; 7];
        let mut essential_batch: Vec<Arc<Pending>> = Vec::new();
        let mut warm_compute_batch: Vec<Arc<Pending>> = Vec::new();
        let mut warm_gfx_batch: Vec<Arc<Pending>> = Vec::new();
        let mut tail_batch: Vec<Arc<Pending>> = Vec::new();
        for listed in &list {
            if !listed.shaders.iter().all(|(_, hash)| store.contains(hash)) {
                without_shader += 1;
                continue;
            }
            let listed_is_compute = matches!(listed.shaders.as_slice(), [("compute", _)]);
            let graphics = listed.graphics();
            let base_key = key_of(
                listed.shaders.iter().map(|(stage, hash)| (*stage, hash.as_str())),
                graphics.as_deref(),
            );
            let base_in_played = super::played::is_played(&base_key);
            let base_in_warm = super::blobs::warm_has_key(&base_key, stamp);
            let keep_base = should_keep_compute(mode, listed_is_compute, base_in_played, false)
                || keep_played_graphics_now(listed_is_compute, base_in_played);
            let base_warm = can_pre_skip_warm(base_in_warm, keep_base);
            let base_in_quads = with_variant.contains(&base_key);
            let target_set_matches = mode == PrewarmMode::Full
                && graphics.as_ref().is_some_and(|g| target_sets.contains(&g.target_set()));
            let q_key = graphics.as_ref().map(|_| quad_key(&base_key));
            let quad_in_played = q_key.as_deref().is_some_and(super::played::is_played);
            let want_quad = q_key.is_some()
                && should_prewarm_quad_variant(mode, base_in_quads, quad_in_played, target_set_matches);
            let quad_in_warm = want_quad
                && super::blobs::warm_has_key(q_key.as_deref().unwrap_or(""), stamp);
            let keep_quad_gfx = want_quad && keep_played_graphics_now(false, quad_in_played);
            let quad_warm = want_quad && can_pre_skip_warm(quad_in_warm, keep_quad_gfx);

            if base_warm {
                pre_skipped += 1;
            }
            if want_quad && quad_warm {
                pre_skipped += 1;
            }
            let need_base = !base_warm;
            let need_quad = want_quad && !quad_warm;
            if !need_base && !need_quad {
                continue;
            }

            // The containers are read only now: an unplayed warm pipeline, which needs
            // neither its base nor its quad variant made, read none of them.
            let Some(shaders) = listed
                .shaders
                .iter()
                .map(|(stage, hash)| store.read(hash).map(|container| super::shader(stage, &container)))
                .collect::<Option<Vec<Arc<Shader>>>>()
            else {
                without_shader += 1;
                continue;
            };
            let p = shared(Pending::new(shaders, graphics));
            if need_base {
                match initial_priority(mode, p.computes(), base_in_played, base_in_warm) {
                    Some(QUEUED) => {
                        essential_batch.push(p.clone());
                        essential_count += 1;
                    }
                    Some(TAIL_WARM) => {
                        warm_compute_batch.push(p.clone());
                        warm_compute_count += 1;
                    }
                    Some(TAIL_WARM_GFX) => {
                        warm_gfx_batch.push(p.clone());
                        warm_gfx_count += 1;
                    }
                    Some(TAIL) => {
                        tail_batch.push(p.clone());
                        tail_count += 1;
                    }
                    _ => {}
                }
            } else if !p.warmed.swap(true, Ordering::Relaxed) {
                super::blobs::PASSED_OVER.fetch_add(1, Ordering::Relaxed);
            }
            if need_quad {
                let q = shared(Pending::quad_of(&p));
                if mode == PrewarmMode::Smart && quad_in_warm && quad_in_played {
                    warm_gfx_batch.push(q);
                    warm_gfx_count += 1;
                    variants += 1;
                } else {
                    match quad_variant_priority(mode, base_in_quads, quad_in_played) {
                        Some(QUEUED) => {
                            essential_batch.push(q);
                            variants += 1;
                        }
                        Some(TAIL) => {
                            tail_batch.push(q);
                            variants += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
        sort_by_shader_group(&mut essential_batch);
        sort_by_shader_group(&mut warm_compute_batch);
        sort_by_shader_group(&mut warm_gfx_batch);
        sort_tail_by_compute_then_shader_group(&mut tail_batch);
        for p in &essential_batch {
            queue_at(p, QUEUED);
        }
        for p in &warm_compute_batch {
            queue_at(p, TAIL_WARM);
        }
        for p in &warm_gfx_batch {
            queue_at(p, TAIL_WARM_GFX);
        }
        for p in &tail_batch {
            queue_at(p, TAIL);
        }
        tracing::info!(
            ?mode,
            listed = list.len(),
            essential = essential_count,
            warm_compute_tail = warm_compute_count,
            warm_graphics_tail = warm_gfx_count,
            played_gfx_keep_cap = PLAYED_GFX_KEEP_CAP,
            tail = tail_count,
            pre_skipped,
            quad_mask_variants = variants,
            their_target_sets = target_sets.len(),
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: those of the title's creations in earlier runs are queued (grouped by shader)"
        );
        LISTED_HAD_ENTRIES.store(!list.is_empty(), Ordering::Relaxed);
        LISTED_ESSENTIAL_QUEUED.store(essential_batch.len() as u64, Ordering::Relaxed);
        LISTED_WARM_GFX_QUEUED.store(warm_gfx_count, Ordering::Relaxed);
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    }
    progress();
}

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until essential pipelines ([`ESSENTIAL_WAITING`]; all queued
/// pipelines in `Full` mode) have stayed at zero for [`HOLD_EMPTY`] with
/// the listed pipelines queued. The title's menu shows and its world
/// does not start; the menu's own first batch is created within 4 s of
/// the first creation (58,003 graphics pipelines), far
/// faster than the workers make it, so a queue that long empty has no
/// more coming before a button is pressed. Held once: the pipelines the title creates
/// later (the second batch of a first run, with no list; tens in play)
/// are made beside the title.
pub fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

/// Whether pipelines are being made in bulk with the title waiting for
/// them: held at its menu ([`HOLD`]) or standing in [`wait_until_all_made`]
/// ([`AT_PHASES`]). The blob writer runs at normal priority meanwhile
/// (`super::blobs`), since the title has little else to do.
pub(crate) fn bulk_building() -> bool {
    HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// The shorter empty hold of a warm start: the list of earlier runs was
/// there and queued no essential pipeline (all of them have their blobs), so
/// the menu has nothing to wait for but the title's own first creations.
const HOLD_EMPTY_WARM: Duration = Duration::from_millis(500);

/// How long the essential queue stays empty before the title gets its input
/// ([`HOLD_EMPTY`], or [`HOLD_EMPTY_WARM`] on a warm start): `had_saved_list`
/// is whether the list of earlier runs had creations, `essential_queued`
/// how many essential pipelines [`listed`] queued from it.
pub(crate) fn hold_empty_duration(had_saved_list: bool, essential_queued: u64) -> Duration {
    if had_saved_list && essential_queued == 0 { HOLD_EMPTY_WARM } else { HOLD_EMPTY }
}

/// Whether the list [`listed`] read had creations, and how many essential
/// pipelines it queued; set before [`LISTED_QUEUED`].
static LISTED_HAD_ENTRIES: AtomicBool = AtomicBool::new(false);
static LISTED_ESSENTIAL_QUEUED: AtomicU64 = AtomicU64::new(0);
static LISTED_WARM_GFX_QUEUED: AtomicU64 = AtomicU64::new(0);

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Returns when no essential pipeline is queued or being made
/// (`ESSENTIAL_WAITING == 0`, or immediately in `OnDemand` mode): called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
/// That routine's constructors create the
/// title's second batch, some 23,500 pipelines, after the start is
/// pressed, and then wait with no limit for the console's compiles; here
/// a creation returns at once, so that wait is over at once and the world
/// started 23 s later with the batch still being made. In a run whose
/// list named the batch ([`listed`]) the queue is empty by then, and this
/// returns at once; in a first run the title stands on its loading screen
/// until the batch is made, the count at the top ([`progress`]).
pub fn wait_until_all_made() {
    // The title builds its render phases as it loads a world: a load request.
    crate::loading::requested("the title built its render phases (a world load)");
    if prewarm_mode() == PrewarmMode::OnDemand {
        return;
    }
    let began = Instant::now();
    let waiting = ESSENTIAL_WAITING.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    while ESSENTIAL_WAITING.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    tracing::info!(
        essential_queued_at_start = waiting,
        tail_remaining = WAITING.load(Ordering::Relaxed),
        played_gfx_hydrated = KEPT_PLAYED_GFX.load(Ordering::Relaxed),
        played_gfx_queued = LISTED_WARM_GFX_QUEUED.load(Ordering::Relaxed),
        played_gfx_keep_cap = PLAYED_GFX_KEEP_CAP,
        played_gfx_mb = super::blobs::loaded_graphics_blob_bytes() >> 20,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: render phases ready (essential pipelines finished)"
    );
}

/// What a load that lasts too long says of the pipelines (`crate::loading`):
/// queued, essential, being made, and the two holds a load can stand in.
pub(crate) fn loading_line() -> String {
    format!(
        "pipelines: {} queued ({} essential), {} being made now, {} made so far; the title {} in its render-phase \
         wait for essential pipelines; its input {} held at the menu",
        WAITING.load(Ordering::Relaxed),
        ESSENTIAL_WAITING.load(Ordering::Relaxed),
        making_now(),
        FINISHED.load(Ordering::Relaxed),
        if AT_PHASES.load(Ordering::Relaxed) { "stands" } else { "does not stand" },
        if HOLD.load(Ordering::Relaxed) { "is" } else { "is not" },
    )
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// [`FINISHED`] (the performance overlay's rate of making).
pub(crate) fn finished_total() -> u64 {
    FINISHED.load(Ordering::Relaxed)
}

/// When the queue last emptied: microseconds after [`EPOCH`], and one (0:
/// never).
static EMPTIED_AT: AtomicU64 = AtomicU64::new(0);
static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// When the queue last emptied, its last pipeline made (the performance
/// overlay's shader line holds from then).
pub(crate) fn emptied_at() -> Option<Instant> {
    let at = EMPTIED_AT.load(Ordering::Relaxed);
    let epoch = EPOCH.get()?;
    (at != 0).then(|| *epoch + Duration::from_micros(at - 1))
}

/// One left the queue made.
fn finished_pending(p: &Pending) {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if p.essential_counted.swap(false, Ordering::Relaxed) {
        ESSENTIAL_FINISHED.fetch_add(1, Ordering::Relaxed);
        ESSENTIAL_WAITING.fetch_sub(1, Ordering::Relaxed);
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        let epoch = EPOCH.get_or_init(Instant::now);
        EMPTIED_AT.store(epoch.elapsed().as_micros() as u64 + 1, Ordering::Relaxed);
        say_drained();
    }
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// later for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
fn progress() {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    let spawned = std::thread::Builder::new().name("larp-pipelines-progress".into()).spawn(|| {
        // What was finished when the batch began, and since when the essential queue is empty.
        let mut batch_from = ESSENTIAL_FINISHED.load(Ordering::Relaxed);
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<(u64, u64)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let waiting = ESSENTIAL_WAITING.load(Ordering::Relaxed);
            let made = ESSENTIAL_FINISHED.load(Ordering::Relaxed).saturating_sub(batch_from);
            let of = made + waiting;
            let hold = HOLD.load(Ordering::Relaxed);
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                if hold
                    && LISTED_QUEUED.load(Ordering::Relaxed)
                    && since.elapsed()
                        >= hold_empty_duration(
                            LISTED_HAD_ENTRIES.load(Ordering::Relaxed),
                            LISTED_ESSENTIAL_QUEUED.load(Ordering::Relaxed),
                        )
                {
                    HOLD.store(false, Ordering::Relaxed);
                    // Wake workers so Background Tail can begin gently after menu hold ends.
                    AVAILABLE.notify_all();
                    tracing::info!(
                        made,
                        tail_queued = WAITING.load(Ordering::Relaxed),
                        "pipelines: essential pipelines made, the title gets its input"
                    );
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = ESSENTIAL_FINISHED.load(Ordering::Relaxed);
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            if (hold || of >= SHOWN_FROM) && shown != Some((made, of)) {
                shown = Some((made, of));
                crate::overlay::show_at_top(progress_panel(made, of));
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        HOLD.store(false, Ordering::Relaxed);
    }
}

/// The progress panel: the count, and a bar under it.
fn progress_panel(made: u64, of: u64) -> crate::overlay::Panel {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    const COLUMNS: u16 = 40;
    let count = format!("{made} / {of}");
    let filled = if of == 0 { u16::MAX } else { (made * u64::from(u16::MAX) / of) as u16 };
    Panel {
        columns: COLUMNS,
        rows: vec![
            Row {
                band: Band::Plain,
                spans: vec![
                    Span { column: 0, text: "Compiling pipelines".into(), tone: Tone::Text },
                    Span { column: COLUMNS - count.len() as u16, text: count, tone: Tone::Value },
                ],
            },
            Row { band: Band::Meter { parts: vec![(filled, [120, 170, 255])], mark: None, thick: 4 }, spans: Vec::new() },
        ],
    }
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame). False: the budget
/// was spent, and nothing was waited for.
fn wait(p: &Arc<Pending>, frame: u64) -> bool {
    let _zone = larp_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = WAIT_BUDGET.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return false;
    }
    let started = Instant::now();
    // (A graphics pipeline takes a driver well under the budget mostly;
    // one made here can take longer, and the frame's budget is spent then.)
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        until_made(p, left);
    }
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
    true
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Unplayed compute or graphics/mesh pipeline queued for the gentle Background Tail
/// (Smart Pre-warm; unplayed compute is always popped ahead of unplayed graphics).
const TAIL: u8 = 1;
/// Warm Played Set graphics/mesh pipeline (or played quad-mask variant) whose compiled
/// blob is already on disk: hydrated gently in Background Tail right behind warm Played
/// compute and kept live in memory (bounded by `PLAYED_GFX_KEEP_CAP` + commit headroom)
/// so world entry does not stall title recording threads, without blocking `HOLD`.
const TAIL_WARM_GFX: u8 = 2;
/// Warm Played Set compute pipeline whose compiled blob is already on disk: hydrated
/// gently in Background Tail ahead of warm Played graphics and unplayed tail, without
/// blocking `HOLD`.
const TAIL_WARM: u8 = 3;
/// Essential pipeline (cold Played Set compute/graphics and cold drawn quad-mask variants
/// in Smart Pre-warm, or all listed/created pipelines in Full Pre-warm).
const QUEUED: u8 = 4;
/// A draw or dispatch asks for it now ([`ready`]): ahead of essential and tail.
const REQUESTED: u8 = 5;
const MAKING: u8 = 6;

struct Queue {
    /// Warm Played Set compute pipelines in Background Tail (always popped first in tail).
    tail_warm_compute: VecDeque<Arc<Pending>>,
    /// Warm Played Set graphics pipelines in Background Tail (popped after `tail_warm_compute`, before unplayed tail).
    tail_warm_gfx: VecDeque<Arc<Pending>>,
    /// Unplayed compute pipelines in Background Tail (always popped before `tail`).
    tail_compute: VecDeque<Arc<Pending>>,
    /// Unplayed graphics/mesh pipelines in Background Tail.
    tail: VecDeque<Arc<Pending>>,
    queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TailPop {
    NonTail,
    Tail,
    WarmGfx,
}

impl Queue {
    const fn new() -> Self {
        Self {
            tail_warm_compute: VecDeque::new(),
            tail_warm_gfx: VecDeque::new(),
            tail_compute: VecDeque::new(),
            tail: VecDeque::new(),
            queued: VecDeque::new(),
            requested: VecDeque::new(),
        }
    }

    /// Queues a pipeline, or promotes a queued/tail one to a higher tier.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        match priority {
            REQUESTED => self.requested.push_back(p.clone()),
            QUEUED => self.queued.push_back(p.clone()),
            TAIL_WARM => self.tail_warm_compute.push_back(p.clone()),
            TAIL_WARM_GFX => self.tail_warm_gfx.push_back(p.clone()),
            _ if p.computes() => self.tail_compute.push_back(p.clone()),
            _ => self.tail.push_back(p.clone()),
        }
        Some(prev == NOT_QUEUED)
    }

    /// Pops the highest-priority pending pipeline with independent gates for general tail
    /// (`allow_tail`), `TAIL_WARM_GFX` (`allow_warm_gfx`), and unplayed tail (`allow_unplayed`),
    /// preserving strict tier order: Requested -> Essential -> warm Played compute -> warm
    /// Played graphics -> unplayed compute -> unplayed graphics. When `tail_warm_gfx` is
    /// non-empty and `allow_warm_gfx` is false (menu 6-worker cap reached), holds extra
    /// workers rather than jumping ahead into unplayed tail.
    fn pop_with_tail_limits(
        &mut self,
        allow_tail: bool,
        allow_warm_gfx: bool,
        allow_unplayed: bool,
    ) -> Option<(Arc<Pending>, TailPop)> {
        if let Some(p) = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED)
        {
            p.queue_state.store(MAKING, Ordering::Relaxed);
            return Some((p, TailPop::NonTail));
        }
        if let Some(p) = std::iter::from_fn(|| self.queued.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
        {
            p.queue_state.store(MAKING, Ordering::Relaxed);
            return Some((p, TailPop::NonTail));
        }
        if allow_tail || allow_warm_gfx {
            if allow_tail
                && let Some(p) = std::iter::from_fn(|| self.tail_warm_compute.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == TAIL_WARM)
            {
                p.queue_state.store(MAKING, Ordering::Relaxed);
                return Some((p, TailPop::Tail));
            }
            while self.tail_warm_gfx.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != TAIL_WARM_GFX) {
                self.tail_warm_gfx.pop_front();
            }
            if !self.tail_warm_gfx.is_empty() {
                if allow_warm_gfx && let Some(p) = self.tail_warm_gfx.pop_front() {
                    p.queue_state.store(MAKING, Ordering::Relaxed);
                    return Some((p, TailPop::WarmGfx));
                }
                return None;
            }
            if allow_tail && allow_unplayed {
                if let Some(p) = std::iter::from_fn(|| self.tail_compute.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == TAIL)
                {
                    p.queue_state.store(MAKING, Ordering::Relaxed);
                    return Some((p, TailPop::Tail));
                }
                if let Some(p) = std::iter::from_fn(|| self.tail.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == TAIL)
                {
                    p.queue_state.store(MAKING, Ordering::Relaxed);
                    return Some((p, TailPop::Tail));
                }
            }
        }
        None
    }

    /// Convenience wrapper for tests that gate all tail tiers together.
    #[cfg(test)]
    fn pop_with_tail(&mut self, allow_tail: bool) -> Option<(Arc<Pending>, bool)> {
        self.pop_with_tail_limits(allow_tail, allow_tail, true)
            .map(|(p, kind)| (p, kind != TailPop::NonTail))
    }

    /// Whether [`Queue::pop_with_tail`] would give a pipeline now; takes nothing a
    /// title thread could still [`claim`].
    #[cfg(test)]
    fn has_work_with_tail(&mut self, allow_tail: bool) -> bool {
        while self.requested.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != REQUESTED) {
            self.requested.pop_front();
        }
        while self.queued.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != QUEUED) {
            self.queued.pop_front();
        }
        if !self.requested.is_empty() || !self.queued.is_empty() {
            return true;
        }
        if allow_tail {
            return self.has_tail_work();
        }
        false
    }

    fn has_tail_work(&mut self) -> bool {
        while self.tail_warm_compute.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != TAIL_WARM) {
            self.tail_warm_compute.pop_front();
        }
        while self.tail_warm_gfx.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != TAIL_WARM_GFX) {
            self.tail_warm_gfx.pop_front();
        }
        while self.tail_compute.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != TAIL) {
            self.tail_compute.pop_front();
        }
        while self.tail.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != TAIL) {
            self.tail.pop_front();
        }
        !self.tail_warm_compute.is_empty()
            || !self.tail_warm_gfx.is_empty()
            || !self.tail_compute.is_empty()
            || !self.tail.is_empty()
    }

    #[cfg(test)]
    fn has_work(&mut self) -> bool {
        self.has_work_with_tail(true)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Whether queueing `p` at `priority` increments `ESSENTIAL_WAITING` (which gates
/// `HOLD`, `wait_until_all_made`, the top progress overlay, and the watchdog feeder).
/// In-world newly created pipelines (`created_in_world == true`) enter `QUEUED` so workers
/// build them ahead of `TAIL`, but do NOT count toward `ESSENTIAL_WAITING` unless a live
/// draw or dispatch actively requests them (`REQUESTED`).
fn counts_for_essential_waiting(priority: u8, created_in_world: bool) -> bool {
    priority >= REQUESTED || (priority == QUEUED && !created_in_world)
}

/// Queues `p`, or promotes it to a higher tier. Queue changes and worker claims
/// happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED && p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        if counts_for_essential_waiting(priority, p.created_in_world.load(Ordering::Relaxed))
            && !p.essential_counted.swap(true, Ordering::Relaxed)
        {
            ESSENTIAL_WAITING.fetch_add(1, Ordering::Relaxed);
        }
        AVAILABLE.notify_one();
    }
}

/// How long a worker pauses when only Background Tail work exists and tail is temporarily
/// throttled (e.g. during a gameplay frame-time spike, live pipeline wait, or tight commit budget).
const TAIL_RECHECK: Duration = Duration::from_millis(100);

/// A worker's next pipeline, with the compile slot it is made under, whether the worker
/// waited for that slot, and whether the item came from the Background Tail tier.
#[cfg(test)]
fn take_work_with_tail<'g>(
    queue: &Mutex<Queue>,
    available: &Condvar,
    gate: &'g CompileGate,
    slots: impl Fn() -> usize,
    allow_tail: impl Fn() -> bool,
) -> (CompileTicket<'g>, bool, Arc<Pending>, bool) {
    loop {
        wait_for_work_with_tail(queue, available, &allow_tail);
        if let Some(taken) = try_take_with_tail(queue, gate, &slots, &allow_tail) {
            return taken;
        }
    }
}

#[cfg(test)]
fn take_work<'g>(
    queue: &Mutex<Queue>,
    available: &Condvar,
    gate: &'g CompileGate,
    slots: impl Fn() -> usize,
) -> (CompileTicket<'g>, bool, Arc<Pending>) {
    let (ticket, waited, p, _) = take_work_with_tail(queue, available, gate, slots, || true);
    (ticket, waited, p)
}

/// Waits until the queue has eligible work for a worker; pops nothing.
#[cfg(test)]
fn wait_for_work_with_tail(queue: &Mutex<Queue>, available: &Condvar, allow_tail: impl Fn() -> bool) {
    let mut held = queue.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let tail_ok = allow_tail();
        if held.has_work_with_tail(tail_ok) {
            return;
        }
        if !tail_ok && held.has_tail_work() {
            held = available.wait_timeout(held, TAIL_RECHECK).unwrap_or_else(|e| e.into_inner()).0;
        } else {
            held = available.wait(held).unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[cfg(test)]
fn wait_for_work(queue: &Mutex<Queue>, available: &Condvar) {
    wait_for_work_with_tail(queue, available, || true);
}

/// Pops the next eligible pipeline from `queue` without holding a compile slot yet.
/// For Background Tail items, enforces BOTH `tail_busy + warm_gfx_busy < policy.max_workers`
/// (for general tail) AND `warm_gfx_busy < policy.max_warm_gfx_workers` (for `TAIL_WARM_GFX`,
/// capped at 6 on the menu), reserving a [`TailSlotGuard`] atomically under `queue.lock()`.
fn pop_work_with_tail<'b>(
    queue: &Mutex<Queue>,
    available: &Condvar,
    tail_busy: &'b AtomicUsize,
    warm_gfx_busy: &'b AtomicUsize,
    policy_fn: impl Fn() -> TailPolicy,
) -> (Arc<Pending>, Option<TailSlotGuard<'b>>, TailPriority) {
    let mut held = queue.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let policy = policy_fn();
        let tb = tail_busy.load(Ordering::Relaxed);
        let gb = warm_gfx_busy.load(Ordering::Relaxed);
        let total_tail = tb.saturating_add(gb);
        let allow_tail = policy.allow && total_tail < policy.max_workers;
        let allow_warm_gfx = policy.allow
            && gb < policy.max_warm_gfx_workers
            && total_tail < policy.max_workers.max(policy.max_warm_gfx_workers);
        if let Some((p, pop)) = held.pop_with_tail_limits(allow_tail, allow_warm_gfx, policy.allow_unplayed) {
            let guard = match pop {
                TailPop::NonTail => None,
                TailPop::Tail => {
                    tail_busy.fetch_add(1, Ordering::Relaxed);
                    Some(TailSlotGuard(tail_busy))
                }
                TailPop::WarmGfx => {
                    warm_gfx_busy.fetch_add(1, Ordering::Relaxed);
                    Some(TailSlotGuard(warm_gfx_busy))
                }
            };
            return (p, guard, policy.priority);
        }
        if (!allow_tail || !allow_warm_gfx || !policy.allow_unplayed) && held.has_tail_work() {
            held = available.wait_timeout(held, TAIL_RECHECK).unwrap_or_else(|e| e.into_inner()).0;
        } else {
            held = available.wait(held).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Takes a compile slot, then the next eligible pipeline under it; `None`, with the
/// slot given back, when none is eligible anymore.
#[cfg(test)]
fn try_take_with_tail<'g>(
    queue: &Mutex<Queue>,
    gate: &'g CompileGate,
    slots: impl Fn() -> usize,
    allow_tail: impl Fn() -> bool,
) -> Option<(CompileTicket<'g>, bool, Arc<Pending>, bool)> {
    let (ticket, waited) = gate.enter(slots);
    let tail_ok = allow_tail();
    let got = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_with_tail(tail_ok);
    // (dropped here, the ticket frees its slot when there is no eligible pipeline)
    got.map(|(p, is_tail)| (ticket, waited, p, is_tail))
}

#[cfg(test)]
fn try_take<'g>(
    queue: &Mutex<Queue>,
    gate: &'g CompileGate,
    slots: impl Fn() -> usize,
) -> Option<(CompileTicket<'g>, bool, Arc<Pending>)> {
    try_take_with_tail(queue, gate, slots, || true).map(|(t, w, p, _)| (t, w, p))
}

/// How many workers make pipelines: three quarters of the logical
/// processors, 2 to 24. A worker is busy for the whole of a compile (the
/// driver's compiler runs on the calling thread), and the whole set is
/// made while the title stands at its menu ([`holding_input`]), where it
/// has little to do itself. On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
///
/// `LARP_PIPELINE_WORKERS=<n>` sets the count for the run, 1 to 24
/// ([`workers_override`]).
fn worker_count() -> usize {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let asked = workers_override(std::env::var("LARP_PIPELINE_WORKERS").ok().as_deref());
    let workers = asked.unwrap_or((logical * 3 / 4).clamp(2, MOST_WORKERS));
    let commit_gb = available_commit_bytes().map(|b| b as f64 / GIB as f64);
    let reserve_gb = commit_reserve_bytes() / GIB;
    tracing::info!(
        workers,
        asked = asked.is_some(),
        commit_reserve_gb = reserve_gb,
        commit_headroom_gb = format_args!("{:.1}", commit_gb.unwrap_or(f64::NAN)),
        "host pipeline workers: started (compiles at once held to one per 512 MiB of commit headroom above commit_reserve_gb)"
    );
    workers
}

/// The most pipeline workers, and the most `LARP_PIPELINE_WORKERS` asks for.
const MOST_WORKERS: usize = 24;

/// The worker count `LARP_PIPELINE_WORKERS` asks for (`value`): a whole
/// number, held to 1 to [`MOST_WORKERS`]; `None` when unset or not a number.
pub(crate) fn workers_override(value: Option<&str>) -> Option<usize> {
    value?.trim().parse::<usize>().ok().map(|n| n.clamp(1, MOST_WORKERS))
}

const GIB: u64 = 1 << 30;
/// Transient Windows commit budget allocated per concurrent driver PSO compile (512 MiB).
const COMMIT_PER_SLOT: u64 = 512 * 1024 * 1024;
/// Default commit headroom reserve when `LARP_COMMIT_RESERVE_GB` is unset.
const DEFAULT_COMMIT_RESERVE_GB: u64 = 2;
const MIN_COMMIT_RESERVE_GB: u64 = 1;
const MAX_COMMIT_RESERVE_GB: u64 = 32;

/// Parses `LARP_COMMIT_RESERVE_GB` (`1..=32` GiB), clamping out-of-range whole numbers.
pub fn commit_reserve_override(value: Option<&str>) -> Option<u64> {
    value?.trim().parse::<u64>().ok().map(|n| n.clamp(MIN_COMMIT_RESERVE_GB, MAX_COMMIT_RESERVE_GB))
}

/// Active commit headroom reserve in bytes (from `LARP_COMMIT_RESERVE_GB`, default 2 GiB).
pub fn commit_reserve_bytes() -> u64 {
    static RESERVE: OnceLock<u64> = OnceLock::new();
    *RESERVE.get_or_init(|| {
        let gb = commit_reserve_override(std::env::var("LARP_COMMIT_RESERVE_GB").ok().as_deref())
            .unwrap_or(DEFAULT_COMMIT_RESERVE_GB);
        tracing::info!(commit_reserve_gb = gb, "host pipeline workers: commit reserve configured");
        gb * GIB
    })
}

/// What the PC can still commit, in bytes (`GlobalMemoryStatusEx`'s
/// `ullAvailPageFile`: the commit limit less the commit charge).
pub fn available_commit_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some(m.ullAvailPageFile)
}

/// Cached `available_commit_bytes()` refreshed at most once every 100 ms to avoid
/// per-pipeline OS syscall overhead during bulk startup.
fn available_commit_bytes_cached() -> Option<u64> {
    const TTL_MS: u64 = 100;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    static LAST_VAL: AtomicU64 = AtomicU64::new(u64::MAX);
    let now_ms = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let prev_ms = LAST_MS.load(Ordering::Relaxed);
    let cached = LAST_VAL.load(Ordering::Relaxed);
    if cached != u64::MAX && now_ms.saturating_sub(prev_ms) < TTL_MS {
        return Some(cached);
    }
    let fresh = available_commit_bytes()?;
    LAST_VAL.store(fresh, Ordering::Relaxed);
    LAST_MS.store(now_ms, Ordering::Relaxed);
    Some(fresh)
}

/// How many pipelines may compile at once with `avail_commit_bytes` of commit headroom
/// and an explicit `reserve_bytes`: one slot per 512 MiB above `reserve_bytes`, clamped
/// to `[1, max_workers]`.
pub fn effective_compile_slots_with_reserve(
    max_workers: usize,
    avail_commit_bytes: u64,
    reserve_bytes: u64,
) -> usize {
    let above = avail_commit_bytes.saturating_sub(reserve_bytes) / COMMIT_PER_SLOT;
    usize::try_from(above).unwrap_or(usize::MAX).min(max_workers).max(1)
}

/// How many pipelines may compile at once with `avail_commit_bytes` of commit headroom
/// using the active [`commit_reserve_bytes`].
pub fn effective_compile_slots(max_workers: usize, avail_commit_bytes: u64) -> usize {
    effective_compile_slots_with_reserve(max_workers, avail_commit_bytes, commit_reserve_bytes())
}

/// Pipeline workers started ([`workers`]).
pub(crate) fn workers_started() -> u64 {
    WORKERS.load(Ordering::Relaxed)
}

/// The compile slots of `workers` started with `avail_commit_bytes` of
/// commit headroom: [`effective_compile_slots`], 0 with no worker.
pub(crate) fn compile_slots_of(workers: u64, avail_commit_bytes: u64) -> u64 {
    if workers == 0 {
        return 0;
    }
    let workers = usize::try_from(workers).unwrap_or(MOST_WORKERS);
    effective_compile_slots(workers, avail_commit_bytes) as u64
}

/// The compile slots now: [`effective_compile_slots`] of the workers
/// started and the cached commit headroom (all of them when it is not known).
fn compile_slots() -> usize {
    let workers = usize::try_from(WORKERS.load(Ordering::Relaxed)).unwrap_or(MOST_WORKERS).max(1);
    let slots = available_commit_bytes_cached().map_or(workers, |avail| effective_compile_slots(workers, avail));
    if slots < workers && !THROTTLE_SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            slots,
            workers,
            commit_headroom_gb = format_args!(
                "{:.1}",
                available_commit_bytes_cached().unwrap_or(0) as f64 / GIB as f64
            ),
            "host pipeline workers: the PC's commit headroom is low, fewer pipelines compile at once"
        );
    }
    slots
}

/// Whether [`compile_slots`] has said it holds the workers back.
static THROTTLE_SAID: AtomicBool = AtomicBool::new(false);
/// Times a worker waited for a compile slot.
static SLOT_WAITS: AtomicU64 = AtomicU64::new(0);

/// A counting gate: at most a given number of holders at once, the number
/// asked again at every turn (it follows the commit headroom).
pub(crate) struct CompileGate {
    busy: Mutex<usize>,
    freed: Condvar,
}

/// How often a waiter on [`CompileGate`] looks at the slots again when
/// none is freed: the headroom may have grown.
const GATE_RECHECK: Duration = Duration::from_millis(100);

impl CompileGate {
    pub(crate) const fn new() -> CompileGate {
        CompileGate { busy: Mutex::new(0), freed: Condvar::new() }
    }

    /// Waits until fewer than `slots()` hold the gate (at least one may),
    /// then holds it until the ticket is dropped. Whether it waited.
    pub(crate) fn enter(&self, slots: impl Fn() -> usize) -> (CompileTicket<'_>, bool) {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        let mut waited = false;
        while *busy >= slots().max(1) {
            waited = true;
            busy = self.freed.wait_timeout(busy, GATE_RECHECK).unwrap_or_else(|e| e.into_inner()).0;
        }
        *busy += 1;
        (CompileTicket(self), waited)
    }

    /// Holders now.
    #[cfg(test)]
    pub(crate) fn busy(&self) -> usize {
        *self.busy.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A hold on a [`CompileGate`], let go when dropped.
pub(crate) struct CompileTicket<'a>(&'a CompileGate);

impl Drop for CompileTicket<'_> {
    fn drop(&mut self) {
        let mut busy = self.0.busy.lock().unwrap_or_else(|e| e.into_inner());
        *busy -= 1;
        self.0.freed.notify_one();
    }
}

/// The workers' gate: a worker takes a slot before it takes a pipeline
/// from the queue, so a pipeline no slot is free for stays queued, where a
/// title thread that waits for it can still [`claim`] it.
static COMPILE_GATE: CompileGate = CompileGate::new();

thread_local! {
    /// Whether this thread is one of the pipeline workers ([`on_worker`]).
    static ON_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the calling thread is a pipeline worker: one that may wait for
/// room in the blob writer's queue (`super::blobs`), where a title thread
/// lets its blob go rather than stall.
pub(crate) fn on_worker() -> bool {
    ON_WORKER.get()
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count();
        // The count is there before the first worker runs: a worker's first
        // compile slots ([`compile_slots`]) are of all the workers, not of the
        // few started so far.
        WORKERS.store(workers as u64, Ordering::Relaxed);
        for i in 0..workers {
            let spawned = std::thread::Builder::new()
                .name(format!("larp-pipelines-{i}"))
                .spawn(|| {
                    ON_WORKER.set(true);
                    let mut current_prio: i32 = i32::MIN;
                    let mut set_prio = |want: i32| {
                        if current_prio != want {
                            current_prio = want;
                            // SAFETY: plain call on our own thread.
                            unsafe {
                                use windows::Win32::System::Threading::*;
                                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(want));
                            }
                        }
                    };
                    loop {
                        let asked = Instant::now();
                        let (p, tail_guard, tail_prio) =
                            pop_work_with_tail(&QUEUE, &AVAILABLE, &TAIL_BUSY, &WARM_GFX_BUSY, current_tail_policy);
                        let is_tail = tail_guard.is_some();
                        // Zero-work warm-start skip BEFORE shader pre-translation and BEFORE
                        // acquiring a Commit Budget slot.
                        if try_warm_skip(&p) {
                            drop(tail_guard);
                            if is_tail {
                                AVAILABLE.notify_one();
                            }
                            finished_pending(&p);
                            continue;
                        }
                        {
                            use windows::Win32::System::Threading::*;
                            let want = if is_tail {
                                match tail_prio {
                                    TailPriority::Normal => THREAD_PRIORITY_NORMAL.0,
                                    TailPriority::BelowNormal => THREAD_PRIORITY_BELOW_NORMAL.0,
                                    TailPriority::Lowest => THREAD_PRIORITY_LOWEST.0,
                                }
                            } else if bulk_building() {
                                THREAD_PRIORITY_NORMAL.0
                            } else {
                                THREAD_PRIORITY_BELOW_NORMAL.0
                            };
                            set_prio(want);
                        }
                        // Pre-translate unique shaders OUTSIDE CompileGate so shared-shader
                        // OnceLock waits never starve scarce GPU driver compile slots.
                        super::pretranslate_shaders(&p.shaders, p.base.is_some());
                        let (_slot, waited) = COMPILE_GATE.enter(compile_slots);
                        if waited {
                            SLOT_WAITS.fetch_add(1, Ordering::Relaxed);
                        }
                        let began = Instant::now();
                        BUSY.fetch_add(1, Ordering::Relaxed);
                        p.make();
                        BUSY.fetch_sub(1, Ordering::Relaxed);
                        drop(_slot);
                        drop(tail_guard);
                        if is_tail {
                            AVAILABLE.notify_one();
                        }
                        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                        WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
                        WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
                        finished_pending(&p);
                    }
                });
            if let Err(e) = spawned {
                WORKERS.fetch_sub(1, Ordering::Relaxed);
                tracing::warn!(error = %e, "host pipeline workers: one not started");
            } else {
                running = true;
            }
        }
        running
    })
}

/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            compile_slot_waits = SLOT_WAITS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frame line counts a draw that waited for its pipeline as a
    /// wait, and one dropped with its pipeline not made apart: a draw
    /// dropped with no time left to wait is no wait.
    #[test]
    fn only_real_waits_are_counted_as_waits_and_drops_apart() {
        let _ = title_stood();
        note_stood(true, 700, false);
        note_stood(true, 300, true);
        note_stood(false, 50, true);
        // (No other test asks for a pipeline: [`ready`] needs the host.)
        assert_eq!(title_stood(), [2, 1000, 0, 2]);
        assert_eq!(title_stood(), [0; 4]);
    }

    #[test]
    fn telemetry_compile_slots_are_zero_without_workers() {
        assert_eq!(compile_slots_of(0, u64::MAX), 0);
        assert_eq!(compile_slots_of(12, u64::MAX), 12);
        assert_eq!(compile_slots_of(12, 0), 1);
        // 5 GiB avail with default 2 GiB reserve = 3 GiB above / 512 MiB = 6 slots.
        assert_eq!(compile_slots_of(12, 5 * GIB), 6);
    }

    #[test]
    fn compile_slots_follow_commit_headroom() {
        let r2 = 2 * GIB;
        // At or under the 2 GiB reserve: one at a time.
        assert_eq!(effective_compile_slots_with_reserve(15, 0, r2), 1);
        assert_eq!(effective_compile_slots_with_reserve(15, GIB, r2), 1);
        assert_eq!(effective_compile_slots_with_reserve(15, 2 * GIB, r2), 1);
        // 512 MiB per slot above reserve.
        assert_eq!(effective_compile_slots_with_reserve(15, 2 * GIB + COMMIT_PER_SLOT - 1, r2), 1);
        assert_eq!(effective_compile_slots_with_reserve(15, 2 * GIB + COMMIT_PER_SLOT, r2), 1);
        assert_eq!(effective_compile_slots_with_reserve(15, 3 * GIB, r2), 2);
        assert_eq!(effective_compile_slots_with_reserve(15, 4 * GIB, r2), 4);
        assert_eq!(effective_compile_slots_with_reserve(24, 14 * GIB, 4 * GIB), 20);
        // Tight 16 GB PC with 6 GiB reserve stays OOM-safe.
        assert_eq!(effective_compile_slots_with_reserve(12, 6 * GIB + 400 * 1024 * 1024, 6 * GIB), 1);
        assert_eq!(effective_compile_slots_with_reserve(12, 8 * GIB, 6 * GIB), 4);
        // Never more than the workers, never fewer than one.
        assert_eq!(effective_compile_slots_with_reserve(15, 64 * GIB, r2), 15);
        assert_eq!(effective_compile_slots_with_reserve(24, u64::MAX, r2), 24);
        assert_eq!(effective_compile_slots_with_reserve(0, 64 * GIB, r2), 1);
    }

    #[test]
    fn commit_reserve_override_parses_and_clamps() {
        assert_eq!(commit_reserve_override(None), None);
        assert_eq!(commit_reserve_override(Some("")), None);
        assert_eq!(commit_reserve_override(Some("abc")), None);
        assert_eq!(commit_reserve_override(Some("-2")), None);
        assert_eq!(commit_reserve_override(Some("0")), Some(1));
        assert_eq!(commit_reserve_override(Some("1")), Some(1));
        assert_eq!(commit_reserve_override(Some(" 6 ")), Some(6));
        assert_eq!(commit_reserve_override(Some("32")), Some(32));
        assert_eq!(commit_reserve_override(Some("99")), Some(32));
    }

    #[test]
    fn prewarm_mode_parses_all_variants_and_defaults_to_smart() {
        assert_eq!(PrewarmMode::parse(None), PrewarmMode::Smart);
        assert_eq!(PrewarmMode::parse(Some("")), PrewarmMode::Smart);
        assert_eq!(PrewarmMode::parse(Some("smart")), PrewarmMode::Smart);
        assert_eq!(PrewarmMode::parse(Some(" FULL ")), PrewarmMode::Full);
        assert_eq!(PrewarmMode::parse(Some("on_demand")), PrewarmMode::OnDemand);
        assert_eq!(PrewarmMode::parse(Some("on-demand")), PrewarmMode::OnDemand);
        assert_eq!(PrewarmMode::parse(Some("unknown_value")), PrewarmMode::Smart);
    }

    #[test]
    fn initial_priority_splits_essential_from_tail_in_smart_mode() {
        // In Smart mode, cold Played Set pipelines (compute or graphics) block startup;
        // warm Played Set compute pipelines hydrate non-blocking in TAIL_WARM;
        // warm Played Set graphics pipelines hydrate non-blocking in TAIL_WARM_GFX;
        // unplayed compute and unplayed graphics route to Background Tail.
        assert_eq!(initial_priority(PrewarmMode::Smart, true, true, false), Some(QUEUED));
        assert_eq!(initial_priority(PrewarmMode::Smart, true, true, true), Some(TAIL_WARM));
        assert_eq!(initial_priority(PrewarmMode::Smart, true, false, false), Some(TAIL));
        assert_eq!(initial_priority(PrewarmMode::Smart, true, false, true), Some(TAIL));
        assert_eq!(initial_priority(PrewarmMode::Smart, false, true, false), Some(QUEUED));
        assert_eq!(initial_priority(PrewarmMode::Smart, false, true, true), Some(TAIL_WARM_GFX));
        assert_eq!(initial_priority(PrewarmMode::Smart, false, false, false), Some(TAIL));
        assert_eq!(initial_priority(PrewarmMode::Full, false, false, false), Some(QUEUED));
        assert_eq!(initial_priority(PrewarmMode::Full, true, true, true), Some(QUEUED));
        assert_eq!(initial_priority(PrewarmMode::OnDemand, true, true, false), None);
        assert_eq!(initial_priority(PrewarmMode::OnDemand, false, false, false), None);
    }

    #[test]
    fn warm_played_graphics_never_counts_as_essential_and_keeps_warm_hold() {
        // Warm Played graphics pipelines hydrate in TAIL_WARM_GFX and NEVER count toward
        // essential_queued, preserving HOLD_EMPTY_WARM (500 ms) on warm starts.
        assert!(!counts_as_essential(PrewarmMode::Smart, false, true, true));
        assert_eq!(initial_priority(PrewarmMode::Smart, false, true, true), Some(TAIL_WARM_GFX));
        // Cold Played graphics still block startup in QUEUED.
        assert!(counts_as_essential(PrewarmMode::Smart, false, true, false));
        assert_eq!(initial_priority(PrewarmMode::Smart, false, true, false), Some(QUEUED));
        assert_eq!(hold_empty_duration(true, 0), HOLD_EMPTY_WARM);
    }

    #[test]
    fn played_graphics_keep_policy_respects_mode_cap_offline_and_commit_headroom() {
        let reserve = 2 * GIB;
        let preworld_floor = reserve + PLAYED_GFX_PREWORLD_HEADROOM; // 12 GiB
        let inworld_floor = reserve + PLAYED_GFX_INWORLD_HEADROOM; // 4 GiB
        assert_eq!(played_gfx_headroom_floor(false, reserve), preworld_floor);
        assert_eq!(played_gfx_headroom_floor(true, reserve), inworld_floor);

        // Pre-world (menu/loading): requires reserve + 10 GiB to leave headroom for world load.
        assert!(should_keep_played_graphics(
            PrewarmMode::Smart, false, true, false, false, 0, preworld_floor, reserve
        ));
        assert!(should_keep_played_graphics(
            PrewarmMode::Smart, false, true, false, false, PLAYED_GFX_KEEP_CAP - 1, preworld_floor, reserve
        ));
        assert!(!should_keep_played_graphics(
            PrewarmMode::Smart, false, true, false, false, 0, preworld_floor - 1, reserve
        ));

        // In-world: requires reserve + 2 GiB.
        assert!(should_keep_played_graphics(
            PrewarmMode::Smart, false, true, false, true, 0, inworld_floor, reserve
        ));
        assert!(!should_keep_played_graphics(
            PrewarmMode::Smart, false, true, false, true, 0, inworld_floor - 1, reserve
        ));

        // Cap reached -> stop keeping additional graphics PSOs.
        assert!(!should_keep_played_graphics(
            PrewarmMode::Smart, false, true, false, true, PLAYED_GFX_KEEP_CAP, preworld_floor, reserve
        ));
        // Offline pre-compile keeps nothing.
        assert!(!should_keep_played_graphics(
            PrewarmMode::Smart, false, true, true, false, 0, preworld_floor, reserve
        ));
        // Unplayed graphics never kept pre-hydrated.
        assert!(!should_keep_played_graphics(
            PrewarmMode::Smart, false, false, false, false, 0, preworld_floor, reserve
        ));
        // Full / OnDemand modes and compute pipelines do not use the Played-graphics keep path.
        assert!(!should_keep_played_graphics(
            PrewarmMode::Full, false, true, false, false, 0, preworld_floor, reserve
        ));
        assert!(!should_keep_played_graphics(
            PrewarmMode::OnDemand, false, true, false, false, 0, preworld_floor, reserve
        ));
        assert!(!should_keep_played_graphics(
            PrewarmMode::Smart, true, true, false, false, 0, preworld_floor, reserve
        ));
    }

    #[test]
    fn smart_mode_does_not_keep_unplayed_compute_but_keeps_played_compute_live() {
        // In Smart mode, Played compute stays live in Pending::made (via TAIL_WARM) so world
        // entry never stalls, whereas unplayed compute is NOT kept live and reloads from its
        // cached blob if ever dispatched.
        assert!(should_keep_compute(PrewarmMode::Smart, true, true, false));
        assert!(!should_keep_compute(PrewarmMode::Smart, true, false, false));
        // Offline prewarm keeps nothing; Full mode keeps all compute; graphics never uses compute keep.
        assert!(!should_keep_compute(PrewarmMode::Smart, true, true, true));
        assert!(should_keep_compute(PrewarmMode::Full, true, false, false));
        assert!(!should_keep_compute(PrewarmMode::Smart, false, true, false));

        // Warm unplayed compute pre-skips cleanly in Smart mode, while warm Played compute never does.
        assert!(can_pre_skip_warm(true, should_keep_compute(PrewarmMode::Smart, true, false, false)));
        assert!(!can_pre_skip_warm(true, should_keep_compute(PrewarmMode::Smart, true, true, false)));
        assert_eq!(initial_priority(PrewarmMode::Smart, true, true, true), Some(TAIL_WARM));

        // Unasked warm unplayed compute pre-skips in created()/worker; once asked, it is NOT skipped
        // so ready() reloads it from its cached blob and keeps it live.
        let cs = super::super::shader("compute", b"w5-unplayed-cs-reload");
        let unasked = Pending::new(vec![cs.clone()], None);
        assert!(pre_skip_warm_pending(&unasked, false, |_| true));
        assert!(unasked.warmed.load(Ordering::Relaxed));

        let asked = Pending::new(vec![cs], None);
        asked.asked.store(99, Ordering::Relaxed);
        asked.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!pre_skip_warm_pending(&asked, false, |_| true));
        assert!(!try_warm_skip_with(&asked, false, |_| true));
    }

    #[test]
    fn in_world_commit_safety_valve_evicts_only_undrawn_kept_graphics_psos() {
        let reserve = 2 * GIB;
        let evict_floor = reserve + PLAYED_GFX_EVICT_HEADROOM; // 3 GiB

        // Policy: never evict pre-world; in-world evicts strictly below reserve + 1 GiB.
        assert!(!should_evict_prehydrated(false, 0, reserve));
        assert!(!should_evict_prehydrated(true, evict_floor, reserve));
        assert!(should_evict_prehydrated(true, evict_floor - 1, reserve));

        // Un-drawn pre-hydrated PSO is evicted with exact bytes, marked warmed + NOT_QUEUED
        // so a subsequent draw reloads it cleanly from disk.
        let q = Mutex::new(Queue::new());
        let undrawn_asked = AtomicU64::new(u64::MAX);
        let undrawn_warmed = AtomicBool::new(false);
        let undrawn_state = AtomicU8::new(MAKING);
        let undrawn_slot = Prehydrated::<u64>::new();
        undrawn_slot.store(0xDEAD_BEEF, 96 * 1024);

        let evicted = evict_prehydrated_slot(&q, &undrawn_asked, &undrawn_warmed, &undrawn_state, &undrawn_slot);
        assert_eq!(evicted, Some((0xDEAD_BEEF, 96 * 1024)));
        assert!(!undrawn_slot.is_present());
        assert!(undrawn_warmed.load(Ordering::Relaxed));
        assert_eq!(undrawn_state.load(Ordering::Relaxed), NOT_QUEUED);
        // Second call is a clean no-op.
        assert_eq!(evict_prehydrated_slot(&q, &undrawn_asked, &undrawn_warmed, &undrawn_state, &undrawn_slot), None);

        // Already-drawn PSO (`asked != u64::MAX`) is NEVER evicted by the safety valve.
        let drawn_asked = AtomicU64::new(123);
        let drawn_warmed = AtomicBool::new(false);
        let drawn_state = AtomicU8::new(MAKING);
        let drawn_slot = Prehydrated::<u64>::new();
        drawn_slot.store(0xCAFE_BABE, 128 * 1024);
        assert_eq!(evict_prehydrated_slot(&q, &drawn_asked, &drawn_warmed, &drawn_state, &drawn_slot), None);
        assert!(drawn_slot.is_present());
        assert!(!drawn_warmed.load(Ordering::Relaxed));
        assert_eq!(drawn_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn draw_ask_racing_with_prehydrated_store_always_promotes_and_never_hangs() {
        // Reproduces R1 Important 1: worker checks `asked == MAX`, draw runs `asked` CAS +
        // `promote_prehydrated()` (finds empty) while state is `MAKING`, then worker stores
        // into `prehydrated`. Both the worker's post-store `asked` re-check AND the waiter's
        // retry of `promote_prehydrated()` must promote cleanly into `made` with zero hang.
        let asked = AtomicU64::new(u64::MAX);
        let prehydrated = Prehydrated::<u64>::new();
        let made = OnceLock::<Option<u64>>::new();
        let promote = || {
            if let Some((v, _)) = prehydrated.take() {
                let _ = made.set(Some(v));
                true
            } else {
                false
            }
        };

        // 1. Worker sees `asked == MAX` initially.
        assert_eq!(asked.load(Ordering::SeqCst), u64::MAX);
        // 2. Draw races in: sets `asked`, tries initial promote (empty), enters wait.
        assert!(asked.compare_exchange(u64::MAX, 42, Ordering::SeqCst, Ordering::Relaxed).is_ok());
        assert!(!promote());
        // 3. Worker stores into `prehydrated` and re-checks `asked` (exact make.rs sequence).
        prehydrated.store(0x1234, 64 * 1024);
        let kept_prehydrated = !(asked.load(Ordering::SeqCst) != u64::MAX && promote());
        assert!(!kept_prehydrated, "worker post-store re-check must promote immediately when draw raced in");
        assert_eq!(made.get(), Some(&Some(0x1234)));
        assert!(!prehydrated.is_present());

        // 4. Belt-and-suspenders: even if a value is in `prehydrated` when a waiter loops,
        // `made.get().is_none() && !promote()` terminates immediately and promotes it.
        let prehydrated2 = Prehydrated::<u64>::new();
        let made2 = OnceLock::<Option<u64>>::new();
        prehydrated2.store(0x5678, 32 * 1024);
        let promote2 = || {
            if let Some((v, _)) = prehydrated2.take() {
                let _ = made2.set(Some(v));
                true
            } else {
                false
            }
        };
        assert!(made2.get().is_none());
        assert!(promote2(), "waiter retry of promote_prehydrated must promote and exit wait loop");
        assert_eq!(made2.get(), Some(&Some(0x5678)));
    }

    #[test]
    fn queue_pops_warm_played_compute_then_warm_played_graphics_then_unplayed_tail() {
        let vs_unplayed = super::super::shader("vertex", b"w5-gfx-unplayed");
        let vs_warm_played = super::super::shader("vertex", b"w5-gfx-warm-played");
        let cs_unplayed = super::super::shader("compute", b"w5-cs-unplayed");
        let cs_warm_played = super::super::shader("compute", b"w5-cs-warm-played");

        let unplayed_g = Arc::new(Pending::new(vec![vs_unplayed], None));
        let warm_played_g = Arc::new(Pending::new(vec![vs_warm_played], None));
        let unplayed_c = Arc::new(Pending::new(vec![cs_unplayed], None));
        let warm_played_c = Arc::new(Pending::new(vec![cs_warm_played], None));

        let mut q = Queue::new();
        // Push in worst-case reverse order.
        assert_eq!(q.push(&unplayed_g, TAIL), Some(true));
        assert_eq!(q.push(&unplayed_c, TAIL), Some(true));
        assert_eq!(q.push(&warm_played_g, TAIL_WARM_GFX), Some(true));
        assert_eq!(q.push(&warm_played_c, TAIL_WARM), Some(true));

        assert!(!q.has_work_with_tail(false));
        assert!(q.pop_with_tail(false).is_none());
        assert!(q.has_tail_work());

        let (p1, t1) = q.pop_with_tail(true).unwrap();
        let (p2, t2) = q.pop_with_tail(true).unwrap();
        let (p3, t3) = q.pop_with_tail(true).unwrap();
        let (p4, t4) = q.pop_with_tail(true).unwrap();
        assert!(t1 && t2 && t3 && t4);
        assert!(Arc::ptr_eq(&p1, &warm_played_c), "warm Played compute must pop first");
        assert!(Arc::ptr_eq(&p2, &warm_played_g), "warm Played graphics must pop second");
        assert!(Arc::ptr_eq(&p3, &unplayed_c), "unplayed compute must pop third");
        assert!(Arc::ptr_eq(&p4, &unplayed_g), "unplayed graphics must pop last");
        assert!(!q.has_tail_work());

        // Promotion & direct claim for TAIL_WARM_GFX.
        let p_promo = Arc::new(Pending::new(vec![super::super::shader("vertex", b"w5-promo")], None));
        assert_eq!(q.push(&p_promo, TAIL_WARM_GFX), Some(true));
        assert_eq!(q.push(&p_promo, REQUESTED), Some(false));
        let (got, is_tail) = q.pop_with_tail(false).unwrap();
        assert!(Arc::ptr_eq(&got, &p_promo) && !is_tail);
        assert!(q.pop_with_tail(true).is_none());

        let p_claim = Arc::new(Pending::new(vec![super::super::shader("vertex", b"w5-claim")], None));
        p_claim.queue_state.store(TAIL_WARM_GFX, Ordering::Relaxed);
        assert!(claim(&p_claim), "title thread must be able to claim a TAIL_WARM_GFX pipeline");
        assert_eq!(p_claim.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn warm_played_compute_does_not_count_as_essential_while_cold_played_compute_does() {
        // Warm Played compute does not block startup (does not count toward essential_queued),
        // so a warm start where every Played pipeline has its blob on disk reaches essential_queued == 0
        // and unlocks the menu after HOLD_EMPTY_WARM (500 ms).
        assert!(!counts_as_essential(PrewarmMode::Smart, true, true, true));
        assert!(counts_as_essential(PrewarmMode::Smart, true, true, false));
        assert!(!counts_as_essential(PrewarmMode::Smart, false, true, true));
        assert!(counts_as_essential(PrewarmMode::Smart, false, true, false));
        assert!(!counts_as_essential(PrewarmMode::Smart, true, false, false));

        // Full mode still holds for every pipeline regardless of warm state.
        assert!(counts_as_essential(PrewarmMode::Full, true, true, true));

        let warm_run_essential: u64 = [
            (true, true, true),   // warm Played compute
            (false, true, true),  // warm Played graphics
            (true, false, true),  // warm unplayed compute
            (false, false, true), // warm unplayed graphics
        ]
        .into_iter()
        .filter(|&(is_compute, in_played, is_warm)| {
            counts_as_essential(PrewarmMode::Smart, is_compute, in_played, is_warm)
        })
        .count() as u64;
        assert_eq!(warm_run_essential, 0);
        assert_eq!(hold_empty_duration(true, warm_run_essential), HOLD_EMPTY_WARM);

        let cold_compute_essential: u64 = [(true, true, false)]
            .into_iter()
            .filter(|&(is_compute, in_played, is_warm)| {
                counts_as_essential(PrewarmMode::Smart, is_compute, in_played, is_warm)
            })
            .count() as u64;
        assert_eq!(cold_compute_essential, 1);
        assert_eq!(hold_empty_duration(true, cold_compute_essential), HOLD_EMPTY);
    }

    #[test]
    fn queue_pops_warm_played_compute_ahead_of_unplayed_tail_compute_and_graphics() {
        let vs = super::super::shader("vertex", b"w4-gfx");
        let cs_unplayed = super::super::shader("compute", b"w4-cs-unplayed");
        let cs_warm_played = super::super::shader("compute", b"w4-cs-warm-played");

        let gfx = Arc::new(Pending::new(vec![vs], None));
        let unplayed_c = Arc::new(Pending::new(vec![cs_unplayed], None));
        let warm_played_c = Arc::new(Pending::new(vec![cs_warm_played], None));

        let mut q = Queue::new();
        // Push in worst-case reverse order: graphics, unplayed compute, then warm Played compute.
        assert_eq!(q.push(&gfx, TAIL), Some(true));
        assert_eq!(q.push(&unplayed_c, TAIL), Some(true));
        assert_eq!(q.push(&warm_played_c, TAIL_WARM), Some(true));

        // While tail is paused (gameplay hitch or active PipelineWait), none of the tail tiers pop.
        assert!(!q.has_work_with_tail(false));
        assert!(q.pop_with_tail(false).is_none());
        assert!(q.has_tail_work());

        // When tail is allowed, warm Played compute ALWAYS pops first, ahead of unplayed compute and graphics.
        let (p1, t1) = q.pop_with_tail(true).unwrap();
        let (p2, t2) = q.pop_with_tail(true).unwrap();
        let (p3, t3) = q.pop_with_tail(true).unwrap();
        assert!(t1 && t2 && t3);
        assert!(Arc::ptr_eq(&p1, &warm_played_c), "warm Played compute must pop before unplayed compute");
        assert!(Arc::ptr_eq(&p2, &unplayed_c), "unplayed compute must pop before unplayed graphics");
        assert!(Arc::ptr_eq(&p3, &gfx));
        assert!(!q.has_tail_work());
    }

    #[test]
    fn warm_played_compute_in_tail_promotes_to_requested_and_is_claimable_by_title_thread() {
        let cs_a = super::super::shader("compute", b"w4-promote-a");
        let cs_b = super::super::shader("compute", b"w4-claim-b");
        let p_promote = Arc::new(Pending::new(vec![cs_a], None));
        let p_claim = Arc::new(Pending::new(vec![cs_b], None));

        // Promotion path: live dispatch bumps TAIL_WARM -> REQUESTED and preempts even when allow_tail is false.
        let mut q = Queue::new();
        assert_eq!(q.push(&p_promote, TAIL_WARM), Some(true));
        assert_eq!(q.push(&p_promote, REQUESTED), Some(false));
        let (got, is_tail) = q.pop_with_tail(false).unwrap();
        assert!(Arc::ptr_eq(&got, &p_promote) && !is_tail);
        assert!(q.pop_with_tail(true).is_none());

        // Direct claim path (`wait_for` -> `claim`): a title thread can claim a TAIL_WARM compute
        // pipeline directly so it loads its cached blob immediately without waiting behind workers.
        p_claim.queue_state.store(TAIL_WARM, Ordering::Relaxed);
        assert!(claim(&p_claim), "title thread must be able to claim a TAIL_WARM compute pipeline");
        assert_eq!(p_claim.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(!claim(&p_claim), "already-claimed pipeline cannot be claimed twice");
    }

    #[test]
    fn smart_mode_prewarms_only_exact_quad_variants_not_target_set_clones() {
        // Smart mode ignores target_set_matches fan-out and pre-warms only known-drawn or played quad variants.
        assert!(!should_prewarm_quad_variant(PrewarmMode::Smart, false, false, true));
        assert!(should_prewarm_quad_variant(PrewarmMode::Smart, true, false, false));
        assert!(should_prewarm_quad_variant(PrewarmMode::Smart, false, true, false));
        assert_eq!(quad_variant_priority(PrewarmMode::Smart, false, false), None);
        assert_eq!(quad_variant_priority(PrewarmMode::Smart, true, false), Some(QUEUED));
        assert_eq!(quad_variant_priority(PrewarmMode::Smart, false, true), Some(QUEUED));

        // Full mode preserves target-set expansion; OnDemand never pre-warms.
        assert!(should_prewarm_quad_variant(PrewarmMode::Full, false, false, true));
        assert!(!should_prewarm_quad_variant(PrewarmMode::Full, true, true, false));
        assert_eq!(quad_variant_priority(PrewarmMode::Full, false, false), Some(QUEUED));
        assert!(!should_prewarm_quad_variant(PrewarmMode::OnDemand, true, true, true));
        assert_eq!(quad_variant_priority(PrewarmMode::OnDemand, true, true), None);
    }

    #[test]
    fn tail_batch_sorts_unplayed_compute_before_graphics_and_groups_by_shader() {
        let vs_a = super::super::shader("vertex", b"tail-vs-a");
        let vs_b = super::super::shader("vertex", b"tail-vs-b");
        let cs_a = super::super::shader("compute", b"tail-cs-a");
        let cs_b = super::super::shader("compute", b"tail-cs-b");

        let g1 = Arc::new(Pending::new(vec![vs_b], None));
        let g2 = Arc::new(Pending::new(vec![vs_a], None));
        let c1 = Arc::new(Pending::new(vec![cs_b], None));
        let c2 = Arc::new(Pending::new(vec![cs_a], None));
        let mut batch = vec![g1, c1, g2, c2];
        sort_tail_by_compute_then_shader_group(&mut batch);

        assert!(batch[0].computes(), "compute pipeline must sort first in Background Tail");
        assert!(batch[1].computes(), "second compute pipeline must precede graphics in Background Tail");
        assert!(!batch[2].computes());
        assert!(!batch[3].computes());
    }

    #[test]
    fn queue_tail_always_pops_unplayed_compute_before_unplayed_graphics_regardless_of_push_order() {
        // Reproduces cold first run (no listed() sort) and created()-vs-listed() race:
        // even when graphics pipelines are pushed into TAIL before compute pipelines,
        // Queue::pop_with_tail must always drain unplayed compute ahead of graphics.
        let vs_a = super::super::shader("vertex", b"q-tail-vs-a");
        let vs_b = super::super::shader("vertex", b"q-tail-vs-b");
        let cs = super::super::shader("compute", b"q-tail-cs");

        let g1 = Arc::new(Pending::new(vec![vs_a], None));
        let g2 = Arc::new(Pending::new(vec![vs_b], None));
        let c1 = Arc::new(Pending::new(vec![cs], None));

        let mut q = Queue::new();
        assert_eq!(q.push(&g1, TAIL), Some(true));
        assert_eq!(q.push(&g2, TAIL), Some(true));
        assert_eq!(q.push(&c1, TAIL), Some(true));
        // Even if a second push arrives from listed() for already-queued items, compute still pops first.
        assert_eq!(q.push(&g1, TAIL), None);
        assert_eq!(q.push(&c1, TAIL), None);

        // Tail gate still protects gameplay when allow_tail is false.
        assert!(!q.has_work_with_tail(false));
        assert!(q.pop_with_tail(false).is_none());
        assert!(q.has_tail_work());

        let (p1, t1) = q.pop_with_tail(true).unwrap();
        let (p2, t2) = q.pop_with_tail(true).unwrap();
        let (p3, t3) = q.pop_with_tail(true).unwrap();
        assert!(t1 && t2 && t3);
        assert!(Arc::ptr_eq(&p1, &c1), "compute tail item must pop first");
        assert!(Arc::ptr_eq(&p2, &g1));
        assert!(Arc::ptr_eq(&p3, &g2));
        assert!(!q.has_tail_work());
        assert!(q.pop_with_tail(true).is_none());
    }

    #[test]
    fn can_pre_skip_warm_only_skips_warm_non_kept() {
        assert!(can_pre_skip_warm(true, false));
        assert!(!can_pre_skip_warm(true, true));
        assert!(!can_pre_skip_warm(false, false));
        assert!(!can_pre_skip_warm(false, true));
    }

    #[test]
    fn pre_skip_warm_pending_skips_unasked_non_kept_once_and_never_kept_or_asked() {
        let vs = super::super::shader("vertex", b"pre-skip-vs");
        let cs = super::super::shader("compute", b"pre-skip-cs");

        let gfx = Pending::new(vec![vs.clone()], None);
        let before = super::super::blobs::PASSED_OVER.load(Ordering::Relaxed);
        assert!(pre_skip_warm_pending(&gfx, false, |_| true));
        assert!(gfx.warmed.load(Ordering::Relaxed));
        assert_eq!(gfx.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let after_first = super::super::blobs::PASSED_OVER.load(Ordering::Relaxed);
        assert!(after_first > before);
        // Second call on already-warmed pipeline returns true without calling has_warm or double-counting.
        assert!(pre_skip_warm_pending(&gfx, false, |_| panic!("must not re-query warm index once warmed")));

        // Kept pipeline (Played graphics or Played compute) is never pre-skipped.
        let gfx_played = Pending::new(vec![vs.clone()], None);
        assert!(!pre_skip_warm_pending(&gfx_played, true, |_| true));
        assert!(!gfx_played.warmed.load(Ordering::Relaxed));

        // Warm miss stays un-warmed.
        let gfx_miss = Pending::new(vec![vs.clone()], None);
        assert!(!pre_skip_warm_pending(&gfx_miss, false, |_| false));
        assert!(!gfx_miss.warmed.load(Ordering::Relaxed));

        // Already-asked graphics pipeline is never pre-skipped.
        let gfx_asked = Pending::new(vec![vs.clone()], None);
        gfx_asked.asked.store(7, Ordering::Relaxed);
        assert!(!pre_skip_warm_pending(&gfx_asked, false, |_| true));
        assert!(!gfx_asked.warmed.load(Ordering::Relaxed));

        // Already-queued graphics pipeline is never pre-skipped.
        let gfx_queued = Pending::new(vec![vs], None);
        gfx_queued.queue_state.store(REQUESTED, Ordering::Relaxed);
        assert!(!pre_skip_warm_pending(&gfx_queued, false, |_| true));
        assert!(!gfx_queued.warmed.load(Ordering::Relaxed));

        // Played compute pipeline (`keep_in_memory = true`) is never pre-skipped;
        // unplayed compute in Smart mode (`keep_in_memory = false`) pre-skips cleanly.
        let comp_played = Pending::new(vec![cs.clone()], None);
        assert!(!pre_skip_warm_pending(&comp_played, true, |_| true));
        assert!(!comp_played.warmed.load(Ordering::Relaxed));
        let comp_unplayed = Pending::new(vec![cs], None);
        assert!(pre_skip_warm_pending(&comp_unplayed, false, |_| true));
        assert!(comp_unplayed.warmed.load(Ordering::Relaxed));
    }

    #[test]
    fn three_tier_queue_prefers_requested_then_essential_then_tail_and_respects_tail_gate() {
        let mut q = Queue::new();
        let tail_p = Arc::new(Pending::new(Vec::new(), None));
        let ess_p = Arc::new(Pending::new(Vec::new(), None));
        let req_p = Arc::new(Pending::new(Vec::new(), None));
        assert_eq!(q.push(&tail_p, TAIL), Some(true));
        assert_eq!(q.push(&ess_p, QUEUED), Some(true));
        assert_eq!(q.push(&req_p, REQUESTED), Some(true));

        let (p1, t1) = q.pop_with_tail(false).unwrap();
        assert!(Arc::ptr_eq(&p1, &req_p) && !t1);
        let (p2, t2) = q.pop_with_tail(false).unwrap();
        assert!(Arc::ptr_eq(&p2, &ess_p) && !t2);
        // With tail disallowed, tail entry stays untouched.
        assert!(!q.has_work_with_tail(false));
        assert!(q.pop_with_tail(false).is_none());
        assert!(q.has_tail_work());
        // Once tail is allowed, tail entry pops with is_tail == true.
        let (p3, t3) = q.pop_with_tail(true).unwrap();
        assert!(Arc::ptr_eq(&p3, &tail_p) && t3);
    }

    #[test]
    fn promoting_tail_to_requested_preempts_and_deduplicates() {
        let mut q = Queue::new();
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert_eq!(q.push(&p, TAIL), Some(true));
        // Promoting an already-queued tail item returns Some(false) (not new to queue).
        assert_eq!(q.push(&p, REQUESTED), Some(false));
        let (got, is_tail) = q.pop_with_tail(false).unwrap();
        assert!(Arc::ptr_eq(&got, &p) && !is_tail);
        // Stale copy in tail queue is skipped cleanly.
        assert!(q.pop_with_tail(true).is_none());
    }

    #[test]
    fn tail_policy_ramps_on_holds_and_occluded_and_pauses_on_gameplay_hitches() {
        let reserve = 4 * GIB;
        // Startup menu hold / pre-first-frame (pre-world): general tail ramps to 16, while
        // TAIL_WARM_GFX is capped at TAIL_WARM_GFX_MENU_MAX_WORKERS (6).
        let hold_p = tail_policy(true, false, false, 0, 16, 8, 16_000, 0, 16_667, 10 * GIB, reserve, false, false);
        assert_eq!(
            hold_p,
            TailPolicy {
                allow: true,
                allow_unplayed: true,
                max_workers: 16,
                max_warm_gfx_workers: TAIL_WARM_GFX_MENU_MAX_WORKERS,
                priority: TailPriority::Normal,
            }
        );
        // Occluded window while already in-world: full speed for both.
        let occ_p = tail_policy(false, true, true, 0, 16, 8, 0, 0, 16_667, 10 * GIB, reserve, true, false);
        assert_eq!(
            occ_p,
            TailPolicy {
                allow: true,
                allow_unplayed: true,
                max_workers: 16,
                max_warm_gfx_workers: 16,
                priority: TailPriority::Normal,
            }
        );
        // Still respects reserve + 1 slot floor.
        let oom_menu = tail_policy(true, false, false, 0, 16, 8, 0, 0, 16_667, reserve, reserve, false, false);
        assert!(!oom_menu.allow);

        // Any active title thread waiting on a missed pipeline (in_wait > 0) -> paused immediately,
        // even if bulk_building/occluded were set, so live REQUESTED work gets 100% of resources.
        let wait_p = tail_policy(false, false, true, 1, 16, 8, 16_000, 0, 16_667, 10 * GIB, reserve, true, false);
        assert!(!wait_p.allow);

        // Smooth animated menu (pre-world): general tail capped at 2, TAIL_WARM_GFX capped at 6.
        let menu_p = tail_policy(false, false, false, 0, 16, 8, 16_000, 8_000, 16_667, 10 * GIB, reserve, false, false);
        assert_eq!(
            menu_p,
            TailPolicy {
                allow: true,
                allow_unplayed: true,
                max_workers: TAIL_MAX_WORKERS,
                max_warm_gfx_workers: TAIL_WARM_GFX_MENU_MAX_WORKERS,
                priority: TailPriority::Lowest,
            }
        );
        // Pre-world menu frame-time spike (> 115% of 16,667 us) -> auto-paused.
        let menu_spike =
            tail_policy(false, false, false, 0, 16, 8, 22_000, 5_000, 16_667, 10 * GIB, reserve, false, false);
        assert!(!menu_spike.allow);

        // Active in-world gameplay with 0 reported free cores -> 2-worker guaranteed floor at BelowNormal.
        let play_p = tail_policy(false, false, true, 0, 16, 0, 16_000, 8_000, 16_667, 10 * GIB, reserve, true, false);
        assert_eq!(
            play_p,
            TailPolicy {
                allow: true,
                allow_unplayed: true,
                max_workers: TAIL_FLOOR_MIN_WORKERS,
                max_warm_gfx_workers: TAIL_FLOOR_MIN_WORKERS,
                priority: TailPriority::BelowNormal,
            }
        );
        // In-progress 300 ms gameplay hitch (no present for 300 ms after frames started) -> auto-paused, NEVER ramped!
        let hitch_p = tail_policy(false, false, true, 0, 16, 8, 16_000, 300_000, 16_667, 10 * GIB, reserve, true, false);
        assert!(!hitch_p.allow && hitch_p.priority != TailPriority::Normal);
        // Tight commit (< reserve + 2 GiB) -> auto-paused.
        let tight_p = tail_policy(false, false, true, 0, 16, 8, 16_000, 8_000, 16_667, 5 * GIB, reserve, true, false);
        assert!(!tight_p.allow);
    }

    #[test]
    fn inworld_tail_floor_halves_free_cores_and_caps_at_four() {
        assert_eq!(inworld_tail_floor(0, 24), 2);
        assert_eq!(inworld_tail_floor(4, 24), 2);
        assert_eq!(inworld_tail_floor(8, 24), 4);
        assert_eq!(inworld_tail_floor(16, 24), 4);
        assert_eq!(inworld_tail_floor(16, 1), 1);
    }

    #[test]
    fn inworld_tail_floor_holds_at_50ms_frames_scales_to_free_cores_and_preserves_warm_unlock() {
        let reserve = 2 * GIB;

        // Scaling helper maps free logical CPUs (e.g. cores 16–23 = 8 free) to 2..=4 workers.
        assert_eq!(inworld_tail_floor(0, 18), 2);
        assert_eq!(inworld_tail_floor(2, 18), 2);
        assert_eq!(inworld_tail_floor(4, 18), 2);
        assert_eq!(inworld_tail_floor(6, 18), 3);
        assert_eq!(inworld_tail_floor(8, 18), 4);
        assert_eq!(inworld_tail_floor(16, 18), 4);
        assert_eq!(inworld_tail_floor(8, 1), 1);
        assert_eq!(inworld_tail_floor(8, 0), 0);

        // Steady 20 fps (50 ms frames) in-world with 8 free cores -> guaranteed 4-worker
        // BelowNormal floor keeps running instead of pausing forever at >115% of 16.7 ms.
        let floor_50ms =
            tail_policy(false, false, true, 0, 18, 8, 50_000, 20_000, 16_667, 10 * GIB, reserve, true, false);
        assert_eq!(
            floor_50ms,
            TailPolicy {
                allow: true,
                allow_unplayed: true,
                max_workers: 4,
                max_warm_gfx_workers: 4,
                priority: TailPriority::BelowNormal,
            }
        );

        // Steady 20 fps (50 ms frames) with 6 free cores -> 3 workers; with 0 free cores -> 2 workers.
        let floor_6 = tail_policy(false, false, true, 0, 18, 6, 50_000, 20_000, 16_667, 10 * GIB, reserve, true, false);
        assert_eq!(floor_6.max_workers, 3);
        assert_eq!(floor_6.priority, TailPriority::BelowNormal);
        let floor_0 = tail_policy(false, false, true, 0, 18, 0, 50_000, 20_000, 16_667, 10 * GIB, reserve, true, false);
        assert_eq!(floor_0.max_workers, 2);
        assert_eq!(floor_0.priority, TailPriority::BelowNormal);

        // Safety guards still pause the floor immediately:
        // 1. Active in-progress freeze (>= 250 ms without a present).
        assert!(
            !tail_policy(false, false, true, 0, 18, 8, 50_000, 250_000, 16_667, 10 * GIB, reserve, true, false).allow
        );
        // 2. Active PipelineWait on any title thread.
        assert!(
            !tail_policy(false, false, true, 1, 18, 8, 50_000, 20_000, 16_667, 10 * GIB, reserve, true, false).allow
        );
        // 3. Tight commit headroom (< reserve + 2 GiB).
        assert!(
            !tail_policy(
                false,
                false,
                true,
                0,
                18,
                8,
                50_000,
                20_000,
                16_667,
                reserve + 2 * GIB - 1,
                reserve,
                true,
                false
            )
            .allow
        );

        // Warm menu unlock invariant is untouched: warm Played pipelines never count as essential,
        // so essential_queued remains 0 and hold_empty_duration stays HOLD_EMPTY_WARM (500 ms).
        assert!(!counts_as_essential(PrewarmMode::Smart, true, true, true));
        assert!(!counts_as_essential(PrewarmMode::Smart, false, true, true));
        assert_eq!(hold_empty_duration(true, 0), HOLD_EMPTY_WARM);
    }

    #[test]
    fn inworld_created_pipelines_queue_non_blocking_without_affecting_startup() {
        // Pre-world (`in_world = false`): Smart mode routes unplayed pipelines to TAIL and warm
        // Played pipelines to TAIL_WARM / TAIL_WARM_GFX, never changing startup essential counts.
        assert_eq!(inworld_created_priority(PrewarmMode::Smart, false, false, false, false), Some(TAIL));
        assert_eq!(inworld_created_priority(PrewarmMode::Smart, true, false, false, false), Some(TAIL));
        assert_eq!(inworld_created_priority(PrewarmMode::Smart, false, true, true, false), Some(TAIL_WARM_GFX));
        assert_eq!(inworld_created_priority(PrewarmMode::Smart, true, true, true, false), Some(TAIL_WARM));

        // In-world (`in_world = true`): newly created pipelines in Smart mode route to QUEUED
        // (non-blocking once HOLD/AT_PHASES are false) so workers build/hydrate them ahead of TAIL.
        assert_eq!(inworld_created_priority(PrewarmMode::Smart, false, false, false, true), Some(QUEUED));
        assert_eq!(inworld_created_priority(PrewarmMode::Smart, true, false, false, true), Some(QUEUED));
        assert_eq!(inworld_created_priority(PrewarmMode::Smart, false, false, true, true), Some(QUEUED));
        assert_eq!(inworld_created_priority(PrewarmMode::Smart, true, true, true, true), Some(QUEUED));

        // OnDemand never queues; Full always queues.
        assert_eq!(inworld_created_priority(PrewarmMode::OnDemand, false, false, false, true), None);
        assert_eq!(inworld_created_priority(PrewarmMode::Full, false, false, false, true), Some(QUEUED));

        // In-world newly created pipelines do NOT increment ESSENTIAL_WAITING (so bursts
        // never flash the top progress overlay, feed the watchdog, or block wait_until_all_made),
        // while pre-world QUEUED and live REQUESTED draws still count normally.
        assert!(!counts_for_essential_waiting(QUEUED, true));
        assert!(counts_for_essential_waiting(QUEUED, false));
        assert!(counts_for_essential_waiting(REQUESTED, true));
        assert!(counts_for_essential_waiting(REQUESTED, false));
        assert!(!counts_for_essential_waiting(TAIL, false));
        assert!(!counts_for_essential_waiting(TAIL_WARM, false));
        assert!(!counts_for_essential_waiting(TAIL_WARM_GFX, false));

        // Setting `created_in_world` makes an unplayed Pending count as `effective_played`
        // across `Pending::make` and `try_warm_skip`.
        let vs = super::super::shader("vertex", b"w7-inworld-created-vs");
        let p = Pending::new(vec![vs], None);
        assert!(!effective_played(&p));
        p.created_in_world.store(true, Ordering::Relaxed);
        assert!(effective_played(&p));

        // In-world newly created graphics pipelines keep under the in-world commit guard
        // (`reserve + 2 GiB`) and stop keeping if headroom falls below it.
        let reserve = 2 * GIB;
        assert!(should_keep_played_graphics(
            PrewarmMode::Smart,
            false,
            true,
            false,
            true,
            0,
            reserve + PLAYED_GFX_INWORLD_HEADROOM,
            reserve,
        ));
        assert!(!should_keep_played_graphics(
            PrewarmMode::Smart,
            false,
            true,
            false,
            true,
            0,
            reserve + PLAYED_GFX_INWORLD_HEADROOM - 1,
            reserve,
        ));
    }

    #[test]
    fn tail_cap_holds_strictly_when_many_workers_pop_together() {
        use std::sync::Barrier;
        const THREADS: usize = 8;
        for _round in 0..4 {
            let q = Mutex::new(Queue::new());
            let cv = Condvar::new();
            let busy = AtomicUsize::new(0);
            let warm_gfx_busy = AtomicUsize::new(0);
            let peak = AtomicUsize::new(0);
            let items: Vec<Arc<Pending>> = (0..THREADS).map(|_| Arc::new(Pending::new(Vec::new(), None))).collect();
            for p in &items {
                q.lock().unwrap().push(p, TAIL);
            }
            let barrier = Barrier::new(THREADS);
            std::thread::scope(|s| {
                for _ in 0..THREADS {
                    s.spawn(|| {
                        barrier.wait();
                        let policy =
                            || tail_policy(false, false, true, 0, THREADS, 0, 16_000, 5_000, 16_667, u64::MAX, 0, true, false);
                        let (_p, guard, prio) = pop_work_with_tail(&q, &cv, &busy, &warm_gfx_busy, policy);
                        assert_eq!(prio, TailPriority::BelowNormal);
                        assert!(guard.is_some());
                        let now = busy.load(Ordering::Relaxed);
                        peak.fetch_max(now, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(25));
                        drop(guard);
                        cv.notify_all();
                    });
                }
            });
            let peak = peak.load(Ordering::Relaxed);
            assert!(
                peak <= TAIL_MAX_WORKERS,
                "{peak} Background Tail compiles ran at once (cap {TAIL_MAX_WORKERS})"
            );
            assert_eq!(busy.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn warm_gfx_tail_cap_holds_strictly_at_six_on_menu() {
        use std::sync::Barrier;
        const THREADS: usize = 12;
        for _round in 0..3 {
            let q = Mutex::new(Queue::new());
            let cv = Condvar::new();
            let tail_busy = AtomicUsize::new(0);
            let warm_gfx_busy = AtomicUsize::new(0);
            let peak = AtomicUsize::new(0);
            let items: Vec<Arc<Pending>> = (0..THREADS).map(|_| Arc::new(Pending::new(Vec::new(), None))).collect();
            for p in &items {
                q.lock().unwrap().push(p, TAIL_WARM_GFX);
            }
            let barrier = Barrier::new(THREADS);
            std::thread::scope(|s| {
                for _ in 0..THREADS {
                    s.spawn(|| {
                        barrier.wait();
                        // Menu hold (bulk_building = true, in_world = false, 12 workers):
                        // TAIL_WARM_GFX must never exceed TAIL_WARM_GFX_MENU_MAX_WORKERS (6).
                        let policy =
                            || tail_policy(true, false, false, 0, THREADS, 8, 16_000, 0, 16_667, u64::MAX, 0, false, false);
                        let (_p, guard, prio) =
                            pop_work_with_tail(&q, &cv, &tail_busy, &warm_gfx_busy, policy);
                        assert_eq!(prio, TailPriority::Normal);
                        assert!(guard.is_some());
                        let now = warm_gfx_busy.load(Ordering::Relaxed);
                        peak.fetch_max(now, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(25));
                        drop(guard);
                        cv.notify_all();
                    });
                }
            });
            let peak = peak.load(Ordering::Relaxed);
            assert!(
                peak <= TAIL_WARM_GFX_MENU_MAX_WORKERS,
                "{peak} TAIL_WARM_GFX hydrations ran at once on the menu (cap {TAIL_WARM_GFX_MENU_MAX_WORKERS})"
            );
            assert_eq!(warm_gfx_busy.load(Ordering::Relaxed), 0);
            assert_eq!(tail_busy.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn inworld_mixed_tail_and_warm_gfx_never_exceed_tail_max_workers() {
        // Reproduces R1 Important 2: when in-world with 0 reported free cores
        // (`max_workers = 2, max_warm_gfx_workers = 2`) and BOTH general `TAIL` and
        // `TAIL_WARM_GFX` items are queued, combined active workers (`tail_busy + warm_gfx_busy`)
        // must never exceed `TAIL_MAX_WORKERS` (2).
        use std::sync::Barrier;
        const THREADS: usize = 8;
        for _round in 0..4 {
            let q = Mutex::new(Queue::new());
            let cv = Condvar::new();
            let tail_busy = AtomicUsize::new(0);
            let warm_gfx_busy = AtomicUsize::new(0);
            let peak_total = AtomicUsize::new(0);
            for i in 0..THREADS {
                let p = Arc::new(Pending::new(Vec::new(), None));
                let prio = if i % 2 == 0 { TAIL } else { TAIL_WARM_GFX };
                q.lock().unwrap().push(&p, prio);
            }
            let barrier = Barrier::new(THREADS);
            std::thread::scope(|s| {
                for _ in 0..THREADS {
                    s.spawn(|| {
                        barrier.wait();
                        let policy =
                            || tail_policy(false, false, true, 0, THREADS, 0, 16_000, 5_000, 16_667, u64::MAX, 0, true, false);
                        let (_p, guard, prio) =
                            pop_work_with_tail(&q, &cv, &tail_busy, &warm_gfx_busy, policy);
                        assert_eq!(prio, TailPriority::BelowNormal);
                        assert!(guard.is_some());
                        let total = tail_busy.load(Ordering::Relaxed) + warm_gfx_busy.load(Ordering::Relaxed);
                        peak_total.fetch_max(total, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(25));
                        drop(guard);
                        cv.notify_all();
                    });
                }
            });
            let peak = peak_total.load(Ordering::Relaxed);
            assert!(
                peak <= TAIL_MAX_WORKERS,
                "{peak} combined in-world tail + warm_gfx workers ran at once (cap {TAIL_MAX_WORKERS})"
            );
            assert_eq!(tail_busy.load(Ordering::Relaxed), 0);
            assert_eq!(warm_gfx_busy.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn inworld_tail_floor_mixed_concurrency_holds_at_four_with_eight_free_cores() {
        // At 50 ms frames (20 fps) with 8 free logical CPUs, combined in-world `TAIL` +
        // `TAIL_WARM_GFX` concurrency holds strictly at the 4-worker BelowNormal floor.
        use std::sync::Barrier;
        const THREADS: usize = 12;
        for _round in 0..3 {
            let q = Mutex::new(Queue::new());
            let cv = Condvar::new();
            let tail_busy = AtomicUsize::new(0);
            let warm_gfx_busy = AtomicUsize::new(0);
            let peak_total = AtomicUsize::new(0);
            for i in 0..THREADS {
                let p = Arc::new(Pending::new(Vec::new(), None));
                let prio = if i % 2 == 0 { TAIL } else { TAIL_WARM_GFX };
                q.lock().unwrap().push(&p, prio);
            }
            let barrier = Barrier::new(THREADS);
            std::thread::scope(|s| {
                for _ in 0..THREADS {
                    s.spawn(|| {
                        barrier.wait();
                        let policy =
                            || tail_policy(false, false, true, 0, THREADS, 8, 50_000, 20_000, 16_667, u64::MAX, 0, true, false);
                        let (_p, guard, prio) =
                            pop_work_with_tail(&q, &cv, &tail_busy, &warm_gfx_busy, policy);
                        assert_eq!(prio, TailPriority::BelowNormal);
                        assert!(guard.is_some());
                        let total = tail_busy.load(Ordering::Relaxed) + warm_gfx_busy.load(Ordering::Relaxed);
                        peak_total.fetch_max(total, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(25));
                        drop(guard);
                        cv.notify_all();
                    });
                }
            });
            let peak = peak_total.load(Ordering::Relaxed);
            assert!(
                peak <= TAIL_FLOOR_MAX_WORKERS,
                "{peak} combined in-world floor workers ran at once (cap {TAIL_FLOOR_MAX_WORKERS})"
            );
            assert_eq!(tail_busy.load(Ordering::Relaxed), 0);
            assert_eq!(warm_gfx_busy.load(Ordering::Relaxed), 0);
        }
    }

    /// Serializes unit tests that touch the process-wide `HOLD` / `AT_PHASES` atomics.
    static PROCESS_FLAGS_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn gameplay_hitch_never_ramps_background_tail() {
        let _lock = PROCESS_FLAGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Reproduces the Round 2 break test: once frames are presenting, a 300 ms stall
        // (with or without IN_WAIT) must pause Background Tail, never ramp it to full speed.
        let prev_workers = WORKERS.swap(16, Ordering::Relaxed);
        let prev_free = FREE_TAIL_CORES.swap(8, Ordering::Relaxed);
        let prev_wait = IN_WAIT.load(Ordering::Relaxed);
        let prev_occ = PRESENT_OCCLUDED.swap(false, Ordering::Relaxed);
        let prev_hold = HOLD.swap(false, Ordering::Relaxed);
        let prev_phases = AT_PHASES.swap(false, Ordering::Relaxed);
        let prev_in_world = IN_WORLD.swap(true, Ordering::Relaxed);
        let prev_active_gameplay = ACTIVE_GAMEPLAY.swap(true, Ordering::Release);
        note_frame_pacing(50_000, 16_667);
        let steady = current_tail_policy();
        assert!(
            steady.max_workers <= TAIL_FLOOR_MAX_WORKERS
                && steady.max_warm_gfx_workers <= TAIL_FLOOR_MAX_WORKERS
                && steady.priority != TailPriority::Normal
        );

        // Simulate a 300 ms in-game hitch without presenting.
        std::thread::sleep(Duration::from_millis(300));
        let hitch = current_tail_policy();
        assert!(
            !hitch.allow && hitch.priority != TailPriority::Normal,
            "Background Tail must pause during an in-game hitch, got: {hitch:?}"
        );

        // Simulate active pipeline wait (IN_WAIT > 0).
        IN_WAIT.store(1, Ordering::Relaxed);
        note_frame_pacing(16_667, 16_667);
        let during_wait = current_tail_policy();
        assert!(!during_wait.allow, "Background Tail must pause while a title thread waits on a pipeline");

        // Restore process-wide atomics cleanly.
        IN_WAIT.store(prev_wait, Ordering::Relaxed);
        PRESENT_OCCLUDED.store(prev_occ, Ordering::Relaxed);
        HOLD.store(prev_hold, Ordering::Relaxed);
        AT_PHASES.store(prev_phases, Ordering::Relaxed);
        IN_WORLD.store(prev_in_world, Ordering::Relaxed);
        ACTIVE_GAMEPLAY.store(prev_active_gameplay, Ordering::Release);
        FREE_TAIL_CORES.store(prev_free, Ordering::Relaxed);
        WORKERS.store(prev_workers, Ordering::Relaxed);
    }

    #[test]
    fn sort_by_shader_group_clusters_matching_shaders_consecutively() {
        let s_a = super::super::shader("vertex", b"shader-alpha");
        let s_b = super::super::shader("vertex", b"shader-beta");
        let p1 = Arc::new(Pending::new(vec![s_b.clone()], None));
        let p2 = Arc::new(Pending::new(vec![s_a.clone()], None));
        let p3 = Arc::new(Pending::new(vec![s_b.clone()], None));
        let p4 = Arc::new(Pending::new(vec![s_a.clone()], None));
        let mut batch = vec![p1, p2, p3, p4];
        sort_by_shader_group(&mut batch);
        let hashes: Vec<&str> = batch.iter().map(|p| p.shaders[0].hash.as_str()).collect();
        assert_eq!(hashes[0], hashes[1]);
        assert_eq!(hashes[2], hashes[3]);
        assert_ne!(hashes[1], hashes[2]);
    }

    #[test]
    fn warm_skip_releases_unasked_graphics_only_when_indexed() {
        let vs = super::super::shader("vertex", b"warm-skip-vs");
        let cs = super::super::shader("compute", b"warm-skip-cs");

        // Unasked unplayed graphics pipeline with warm-index hit -> skipped with zero CompileGate/host work.
        let gfx = Pending::new(vec![vs.clone()], None);
        gfx.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(try_warm_skip_with(&gfx, false, |_| true));
        assert!(gfx.warmed.load(Ordering::Relaxed));
        assert_eq!(gfx.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        // Played graphics pipeline marked keep_played_gfx -> NEVER skipped (hydrates live PSO).
        let gfx_played = Pending::new(vec![vs.clone()], None);
        gfx_played.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!try_warm_skip_with(&gfx_played, true, |_| true));
        assert!(!gfx_played.warmed.load(Ordering::Relaxed));
        assert_eq!(gfx_played.queue_state.load(Ordering::Relaxed), MAKING);

        // Unasked graphics pipeline with warm-index miss -> NOT skipped.
        let gfx_miss = Pending::new(vec![vs.clone()], None);
        gfx_miss.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!try_warm_skip_with(&gfx_miss, false, |_| false));
        assert!(!gfx_miss.warmed.load(Ordering::Relaxed));
        assert_eq!(gfx_miss.queue_state.load(Ordering::Relaxed), MAKING);

        // Asked graphics pipeline -> NEVER skipped (must build live PSO for draw).
        let gfx_asked = Pending::new(vec![vs], None);
        gfx_asked.asked.store(42, Ordering::Relaxed);
        gfx_asked.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!try_warm_skip_with(&gfx_asked, false, |_| true));
        assert!(!gfx_asked.warmed.load(Ordering::Relaxed));

        // Compute pipeline: kept (Played / Full) is never skipped; unplayed in Smart mode skips cleanly.
        let comp_kept = Pending::new(vec![cs.clone()], None);
        comp_kept.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!try_warm_skip_with(&comp_kept, true, |_| true));
        assert!(!comp_kept.warmed.load(Ordering::Relaxed));

        let comp_unplayed = Pending::new(vec![cs], None);
        comp_unplayed.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(try_warm_skip_with(&comp_unplayed, false, |_| true));
        assert!(comp_unplayed.warmed.load(Ordering::Relaxed));
        assert_eq!(comp_unplayed.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
    }

    #[test]
    fn pipeline_workers_override_is_clamped() {
        assert_eq!(workers_override(None), None);
        assert_eq!(workers_override(Some("")), None);
        assert_eq!(workers_override(Some("many")), None);
        assert_eq!(workers_override(Some("-3")), None);
        assert_eq!(workers_override(Some("0")), Some(1));
        assert_eq!(workers_override(Some("1")), Some(1));
        assert_eq!(workers_override(Some(" 8 ")), Some(8));
        assert_eq!(workers_override(Some("24")), Some(24));
        assert_eq!(workers_override(Some("200")), Some(24));
    }

    #[test]
    fn warm_start_with_nothing_essential_releases_the_menu_in_half_a_second() {
        assert_eq!(hold_empty_duration(true, 0), HOLD_EMPTY_WARM);
        assert_eq!(HOLD_EMPTY_WARM, Duration::from_millis(500));
    }

    #[test]
    fn a_first_run_or_queued_essentials_keep_the_full_empty_hold() {
        // No saved list: the title's menu creates its first batch within seconds.
        assert_eq!(hold_empty_duration(false, 0), HOLD_EMPTY);
        // A saved list that queued essentials is not a warm start.
        assert_eq!(hold_empty_duration(true, 1), HOLD_EMPTY);
        assert_eq!(hold_empty_duration(true, 21_984), HOLD_EMPTY);
        assert_eq!(hold_empty_duration(false, 5), HOLD_EMPTY);
        assert_eq!(HOLD_EMPTY, Duration::from_secs(3));
    }

    #[test]
    fn the_warm_hold_is_shorter_than_the_full_one() {
        assert!(HOLD_EMPTY_WARM < HOLD_EMPTY);
    }

    #[test]
    fn bulk_building_is_hold_or_phases() {
        let _lock = PROCESS_FLAGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (hold, phases) = (HOLD.load(Ordering::Relaxed), AT_PHASES.load(Ordering::Relaxed));
        for (h, a, bulk) in [(false, false, false), (true, false, true), (false, true, true), (true, true, true)] {
            HOLD.store(h, Ordering::Relaxed);
            AT_PHASES.store(a, Ordering::Relaxed);
            assert_eq!(bulk_building(), bulk);
        }
        HOLD.store(hold, Ordering::Relaxed);
        AT_PHASES.store(phases, Ordering::Relaxed);
    }

    #[test]
    fn worker_flag_is_per_thread() {
        assert!(!on_worker());
        std::thread::spawn(|| {
            ON_WORKER.set(true);
            assert!(on_worker());
        })
        .join()
        .unwrap();
        assert!(!on_worker());
    }

    #[test]
    fn compile_gate_holds_to_its_slots() {
        let gate = CompileGate::new();
        let (a, waited) = gate.enter(|| 2);
        assert!(!waited);
        let (b, _) = gate.enter(|| 2);
        assert_eq!(gate.busy(), 2);
        let entered = AtomicBool::new(false);
        // Set once the third has read the count with both slots held: it
        // waits from then on (a fixed sleep let a late third come after
        // `drop(a)` and go in without waiting).
        let asked = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                let (_c, waited) = gate.enter(|| {
                    asked.store(true, Ordering::SeqCst);
                    2
                });
                assert!(waited);
                entered.store(true, Ordering::SeqCst);
            });
            while !asked.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            assert!(!entered.load(Ordering::SeqCst), "a third entered a gate of two slots");
            drop(a);
        });
        assert!(entered.load(Ordering::SeqCst));
        drop(b);
        assert_eq!(gate.busy(), 0);
    }

    /// A pipeline with nothing to make it from: only its place in a queue is used.
    fn queued_pipeline(queue: &Mutex<Queue>, available: &Condvar) -> Arc<Pending> {
        let p = Arc::new(Pending::new(Vec::new(), None));
        let mut held = queue.lock().unwrap();
        assert_eq!(held.push(&p, QUEUED), Some(true));
        available.notify_one();
        p
    }

    #[test]
    fn idle_workers_hold_no_compile_slot_and_never_wait_for_one() {
        // Four workers and one compile slot (a low commit headroom). Workers that
        // took their slot before looking at the queue held it asleep on an empty
        // queue: one held the only slot, three waited for it with nothing compiling.
        const IDLE: usize = 4;
        let queue = Mutex::new(Queue::new());
        let available = Condvar::new();
        let gate = CompileGate::new();
        let slot_waits = AtomicUsize::new(0);
        let (tx, rx) = std::sync::mpsc::channel();
        let (idle_holders, mut taken) = std::thread::scope(|s| {
            for _ in 0..IDLE {
                let tx = tx.clone();
                let (queue, available, gate, slot_waits) = (&queue, &available, &gate, &slot_waits);
                s.spawn(move || {
                    let (ticket, waited, p) = take_work(queue, available, gate, || 1);
                    if waited {
                        slot_waits.fetch_add(1, Ordering::SeqCst);
                    }
                    drop(ticket);
                    tx.send(p).unwrap();
                });
            }
            drop(tx);
            std::thread::sleep(Duration::from_millis(200));
            let idle_holders = gate.busy();
            // One pipeline at a time, each taken (and its slot freed) before the
            // next is queued: no worker ever finds the one slot taken.
            let mut taken = Vec::new();
            for _ in 0..IDLE {
                let p = queued_pipeline(&queue, &available);
                let got = rx.recv().unwrap();
                taken.push((Arc::ptr_eq(&p, &got), got.queue_state.load(Ordering::Relaxed)));
            }
            (idle_holders, taken)
        });
        assert_eq!(idle_holders, 0, "workers asleep on an empty queue held compile slots");
        assert_eq!(slot_waits.load(Ordering::SeqCst), 0, "workers waited for a compile slot with nothing compiling");
        taken.dedup();
        assert_eq!(taken, [(true, MAKING)], "each worker took the pipeline just queued, as being made");
        assert_eq!(gate.busy(), 0);
    }

    #[test]
    fn a_worker_gives_its_slot_back_when_its_pipeline_was_claimed() {
        let queue = Mutex::new(Queue::new());
        let available = Condvar::new();
        let gate = CompileGate::new();
        let p = queued_pipeline(&queue, &available);
        // The worker saw work, then a title thread claimed it (`claim`) before
        // the worker had its slot.
        wait_for_work(&queue, &available);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(try_take(&queue, &gate, || 1).is_none());
        assert_eq!(gate.busy(), 0, "a slot kept for a pipeline the worker did not get");
        // The claimed entry is passed over: the queue has no work for a worker.
        assert!(!queue.lock().unwrap().has_work());
        // A pipeline queued later is taken under a slot.
        let q = queued_pipeline(&queue, &available);
        let (ticket, waited, got) = take_work(&queue, &available, &gate, || 1);
        assert!(Arc::ptr_eq(&q, &got) && !waited);
        assert_eq!(gate.busy(), 1);
        drop(ticket);
        assert_eq!(gate.busy(), 0);
    }

    #[test]
    fn compile_gate_lets_one_in_with_no_slots_and_follows_a_growing_count() {
        let gate = CompileGate::new();
        // Zero slots still lets one through: the queue always moves.
        let (first, _) = gate.enter(|| 0);
        // The count is asked again while waiting: when it grows, a waiter
        // goes in without anyone leaving.
        let slots = AtomicUsize::new(1);
        // Set once the waiter has read a count of one: it waits from then on.
        let asked = AtomicBool::new(false);
        std::thread::scope(|s| {
            let waiter = s.spawn(|| {
                gate.enter(|| {
                    let n = slots.load(Ordering::SeqCst);
                    asked.store(true, Ordering::SeqCst);
                    n
                })
                .1
            });
            while !asked.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            slots.store(2, Ordering::SeqCst);
            assert!(waiter.join().unwrap());
        });
        drop(first);
        assert_eq!(gate.busy(), 0);
    }

    #[test]
    fn parse_inworld_tail_pause_accepts_only_on_values() {
        for off in [None, Some(""), Some("   "), Some("0"), Some("false"), Some("off"), Some("yes"), Some("2"), Some("junk")] {
            assert!(!parse_inworld_tail_pause(off), "expected false for {off:?}");
        }
        for on in [Some("1"), Some(" 1 "), Some("true"), Some("TRUE"), Some(" True "), Some("on"), Some("ON"), Some(" On\t")] {
            assert!(parse_inworld_tail_pause(on), "expected true for {on:?}");
        }
    }

    #[test]
    fn tail_policy_inworld_pause_blocks_unplayed_only() {
        let reserve = 2 * GIB;
        let off = tail_policy(false, false, true, 0, 18, 8, 50_000, 20_000, 16_667, 10 * GIB, reserve, true, false);
        let on_active = tail_policy(false, false, true, 0, 18, 8, 50_000, 20_000, 16_667, 10 * GIB, reserve, true, true);
        let on_paused_menu =
            tail_policy(false, false, true, 0, 18, 8, 50_000, 20_000, 16_667, 10 * GIB, reserve, false, true);
        assert_eq!(
            off,
            TailPolicy {
                allow: true,
                allow_unplayed: true,
                max_workers: 4,
                max_warm_gfx_workers: 4,
                priority: TailPriority::BelowNormal,
            }
        );
        assert_eq!(
            on_active,
            TailPolicy {
                allow: true,
                allow_unplayed: false,
                max_workers: 4,
                max_warm_gfx_workers: 4,
                priority: TailPriority::BelowNormal,
            }
        );
        assert_eq!(on_paused_menu, off);
    }

    #[test]
    fn tail_policy_inworld_pause_never_touches_menu_loading_or_occluded() {
        let reserve = 2 * GIB;
        // Startup menu hold (pre-world bulk build).
        let menu_hold_off =
            tail_policy(true, false, false, 0, 16, 8, 16_000, 0, 16_667, 10 * GIB, reserve, false, false);
        let menu_hold_on =
            tail_policy(true, false, false, 0, 16, 8, 16_000, 0, 16_667, 10 * GIB, reserve, false, true);
        assert_eq!(menu_hold_on, menu_hold_off);
        assert!(menu_hold_on.allow && menu_hold_on.allow_unplayed);

        // World-load phase build while in-world.
        let loading_off = tail_policy(true, false, true, 0, 16, 8, 16_000, 0, 16_667, 10 * GIB, reserve, true, false);
        let loading_on = tail_policy(true, false, true, 0, 16, 8, 16_000, 0, 16_667, 10 * GIB, reserve, true, true);
        assert_eq!(loading_on, loading_off);
        assert!(loading_on.allow && loading_on.allow_unplayed);

        // Occluded or pre-first-frame window (in-world and pre-world).
        let occ_in_off = tail_policy(false, true, true, 0, 16, 8, 0, 0, 16_667, 10 * GIB, reserve, true, false);
        let occ_in_on = tail_policy(false, true, true, 0, 16, 8, 0, 0, 16_667, 10 * GIB, reserve, true, true);
        assert_eq!(occ_in_on, occ_in_off);
        assert!(occ_in_on.allow && occ_in_on.allow_unplayed);

        let pre_frame_off = tail_policy(false, true, false, 0, 16, 8, 0, 0, 16_667, 10 * GIB, reserve, false, false);
        let pre_frame_on = tail_policy(false, true, false, 0, 16, 8, 0, 0, 16_667, 10 * GIB, reserve, false, true);
        assert_eq!(pre_frame_on, pre_frame_off);
        assert!(pre_frame_on.allow && pre_frame_on.allow_unplayed);

        // Smooth animated menu (!in_world).
        let menu_off = tail_policy(false, false, false, 0, 16, 8, 16_000, 8_000, 16_667, 10 * GIB, reserve, false, false);
        let menu_on = tail_policy(false, false, false, 0, 16, 8, 16_000, 8_000, 16_667, 10 * GIB, reserve, false, true);
        assert_eq!(menu_on, menu_off);
        assert!(menu_on.allow && menu_on.allow_unplayed);
    }

    #[test]
    fn tail_policy_inworld_pause_still_yields_to_live_waits() {
        let reserve = 2 * GIB;
        let during_wait = tail_policy(false, false, true, 1, 18, 8, 16_000, 5_000, 16_667, 10 * GIB, reserve, true, true);
        assert!(!during_wait.allow && !during_wait.allow_unplayed);
        assert_eq!(during_wait.max_workers, 0);
        assert_eq!(during_wait.max_warm_gfx_workers, 0);

        let during_hitch =
            tail_policy(false, false, true, 0, 18, 8, 16_000, 250_000, 16_667, 10 * GIB, reserve, true, true);
        assert!(!during_hitch.allow && !during_hitch.allow_unplayed);

        let tight_commit = tail_policy(
            false,
            false,
            true,
            0,
            18,
            8,
            16_000,
            5_000,
            16_667,
            reserve + 2 * GIB - 1,
            reserve,
            true,
            true,
        );
        assert!(!tight_commit.allow && !tight_commit.allow_unplayed);
    }

    #[test]
    fn pop_with_unplayed_paused_serves_requested_essential_and_played_only() {
        let cs = super::super::shader("compute", b"inworld-pause-cs");
        let vs = super::super::shader("vertex", b"inworld-pause-vs");

        let req = Arc::new(Pending::new(vec![vs.clone()], None));
        let ess = Arc::new(Pending::new(vec![vs.clone()], None));
        let warm_cs = Arc::new(Pending::new(vec![cs.clone()], None));
        let warm_gfx = Arc::new(Pending::new(vec![vs.clone()], None));
        let unplayed_cs = Arc::new(Pending::new(vec![cs], None));
        let unplayed_gfx = Arc::new(Pending::new(vec![vs], None));

        let mut q = Queue::new();
        q.push(&unplayed_gfx, TAIL);
        q.push(&unplayed_cs, TAIL);
        q.push(&warm_gfx, TAIL_WARM_GFX);
        q.push(&warm_cs, TAIL_WARM);
        q.push(&ess, QUEUED);
        q.push(&req, REQUESTED);

        // With allow_unplayed = false: serves Requested -> Essential -> Played compute -> Played graphics,
        // then returns None while unplayed compute & graphics remain queued.
        let (p1, k1) = q.pop_with_tail_limits(true, true, false).unwrap();
        assert!(Arc::ptr_eq(&p1, &req) && k1 == TailPop::NonTail);
        let (p2, k2) = q.pop_with_tail_limits(true, true, false).unwrap();
        assert!(Arc::ptr_eq(&p2, &ess) && k2 == TailPop::NonTail);
        let (p3, k3) = q.pop_with_tail_limits(true, true, false).unwrap();
        assert!(Arc::ptr_eq(&p3, &warm_cs) && k3 == TailPop::Tail);
        let (p4, k4) = q.pop_with_tail_limits(true, true, false).unwrap();
        assert!(Arc::ptr_eq(&p4, &warm_gfx) && k4 == TailPop::WarmGfx);
        assert!(q.pop_with_tail_limits(true, true, false).is_none());
        assert!(q.has_tail_work());

        // Once allow_unplayed flips true: unplayed compute then unplayed graphics drain in order.
        let (p5, k5) = q.pop_with_tail_limits(true, true, true).unwrap();
        assert!(Arc::ptr_eq(&p5, &unplayed_cs) && k5 == TailPop::Tail);
        let (p6, k6) = q.pop_with_tail_limits(true, true, true).unwrap();
        assert!(Arc::ptr_eq(&p6, &unplayed_gfx) && k6 == TailPop::Tail);
        assert!(q.pop_with_tail_limits(true, true, true).is_none());
    }

    #[test]
    fn worker_wakes_when_unplayed_pause_lifts() {
        let q = Mutex::new(Queue::new());
        let cv = Condvar::new();
        let tail_busy = AtomicUsize::new(0);
        let warm_gfx_busy = AtomicUsize::new(0);
        let unplayed = Arc::new(Pending::new(Vec::new(), None));
        q.lock().unwrap().push(&unplayed, TAIL);

        let active_gameplay = AtomicBool::new(true);
        let saw_paused = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();

        std::thread::scope(|s| {
            struct Unblock<'a>(&'a AtomicBool, &'a Condvar);
            impl Drop for Unblock<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::SeqCst);
                    self.1.notify_all();
                }
            }
            let _unblock = Unblock(&active_gameplay, &cv);

            s.spawn(|| {
                let (p, guard, _prio) = pop_work_with_tail(&q, &cv, &tail_busy, &warm_gfx_busy, || {
                    // IN_WORLD stays latched true; only active_gameplay drops when leaving gameplay.
                    let policy = tail_policy(
                        false,
                        false,
                        true,
                        0,
                        8,
                        8,
                        16_000,
                        5_000,
                        16_667,
                        u64::MAX,
                        0,
                        active_gameplay.load(Ordering::SeqCst),
                        true,
                    );
                    if !policy.allow_unplayed {
                        saw_paused.store(true, Ordering::SeqCst);
                    }
                    policy
                });
                drop(guard);
                tx.send(p).unwrap();
            });

            let deadline = Instant::now() + Duration::from_secs(2);
            while !saw_paused.load(Ordering::SeqCst) {
                assert!(Instant::now() < deadline, "worker never observed paused unplayed policy");
                std::thread::sleep(Duration::from_millis(5));
            }
            // Still paused while in active gameplay: unplayed item must not pop yet.
            std::thread::sleep(Duration::from_millis(30));
            assert!(rx.try_recv().is_err(), "unplayed tail popped while in-world pause was active");

            // Lift pause (e.g. pause menu / loading / title menu) WITHOUT notifying the condvar:
            // worker must wake via TAIL_RECHECK timeout even while IN_WORLD remains true.
            active_gameplay.store(false, Ordering::SeqCst);
            let got = rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker stayed parked indefinitely after unplayed pause lifted");
            assert!(Arc::ptr_eq(&got, &unplayed));
        });
        assert_eq!(tail_busy.load(Ordering::Relaxed), 0);
        assert_eq!(warm_gfx_busy.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn note_world_draws_lifts_unplayed_pause_on_menu_or_loading_while_keeping_in_world_latched() {
        let _lock = PROCESS_FLAGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct Restore {
            in_world: bool,
            active_gameplay: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                IN_WORLD.store(self.in_world, Ordering::Relaxed);
                ACTIVE_GAMEPLAY.store(self.active_gameplay, Ordering::Release);
            }
        }
        let _restore = Restore {
            in_world: IN_WORLD.swap(false, Ordering::Relaxed),
            active_gameplay: ACTIVE_GAMEPLAY.swap(false, Ordering::Release),
        };

        let reserve = 2 * GIB;
        // 1. Enter active gameplay: draws/frame >= IN_WORLD_DRAW_THRESHOLD.
        note_world_draws(IN_WORLD_DRAW_THRESHOLD + 500);
        assert!(IN_WORLD.load(Ordering::Relaxed));
        assert!(ACTIVE_GAMEPLAY.load(Ordering::Acquire));
        let during_gameplay_on = tail_policy(
            false,
            false,
            IN_WORLD.load(Ordering::Relaxed),
            0,
            18,
            8,
            50_000,
            20_000,
            16_667,
            10 * GIB,
            reserve,
            ACTIVE_GAMEPLAY.load(Ordering::Acquire),
            true,
        );
        assert!(during_gameplay_on.allow);
        assert!(!during_gameplay_on.allow_unplayed);
        // Default-OFF safety: with inworld_pause == false, allow_unplayed stays true.
        let during_gameplay_off = tail_policy(
            false,
            false,
            IN_WORLD.load(Ordering::Relaxed),
            0,
            18,
            8,
            50_000,
            20_000,
            16_667,
            10 * GIB,
            reserve,
            ACTIVE_GAMEPLAY.load(Ordering::Acquire),
            false,
        );
        assert!(during_gameplay_off.allow && during_gameplay_off.allow_unplayed);

        // 2. Player opens pause menu / enters low-draw loading screen / returns to title menu.
        note_world_draws(12);
        assert!(IN_WORLD.load(Ordering::Relaxed), "IN_WORLD must stay latched for commit guards");
        assert!(!ACTIVE_GAMEPLAY.load(Ordering::Acquire), "ACTIVE_GAMEPLAY must drop on low-draw frames");
        let during_pause_menu = tail_policy(
            false,
            false,
            IN_WORLD.load(Ordering::Relaxed),
            0,
            18,
            8,
            16_000,
            5_000,
            16_667,
            10 * GIB,
            reserve,
            ACTIVE_GAMEPLAY.load(Ordering::Acquire),
            true,
        );
        assert!(during_pause_menu.allow);
        assert!(
            during_pause_menu.allow_unplayed,
            "unplayed tail pause must lift when draws drop below IN_WORLD_DRAW_THRESHOLD"
        );

        // 3. Returning to active gameplay at exact threshold re-engages the unplayed pause.
        note_world_draws(IN_WORLD_DRAW_THRESHOLD);
        assert!(IN_WORLD.load(Ordering::Relaxed));
        assert!(ACTIVE_GAMEPLAY.load(Ordering::Acquire));
        let back_in_gameplay = tail_policy(
            false,
            false,
            IN_WORLD.load(Ordering::Relaxed),
            0,
            18,
            8,
            16_000,
            5_000,
            16_667,
            10 * GIB,
            reserve,
            ACTIVE_GAMEPLAY.load(Ordering::Acquire),
            true,
        );
        assert!(back_in_gameplay.allow && !back_in_gameplay.allow_unplayed);
    }

    #[test]
    fn note_world_draws_notifies_paused_workers_on_leaving_gameplay() {
        let _lock = PROCESS_FLAGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct Restore {
            in_world: bool,
            active_gameplay: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                IN_WORLD.store(self.in_world, Ordering::Relaxed);
                ACTIVE_GAMEPLAY.store(self.active_gameplay, Ordering::Release);
            }
        }
        let _restore = Restore {
            in_world: IN_WORLD.swap(false, Ordering::Relaxed),
            active_gameplay: ACTIVE_GAMEPLAY.swap(false, Ordering::Release),
        };

        let q = Mutex::new(Queue::new());
        let cv = Condvar::new();
        let tail_busy = AtomicUsize::new(0);
        let warm_gfx_busy = AtomicUsize::new(0);
        let unplayed = Arc::new(Pending::new(Vec::new(), None));
        q.lock().unwrap().push(&unplayed, TAIL);

        update_world_draws_state(IN_WORLD_DRAW_THRESHOLD + 100, || true, &cv);
        assert!(IN_WORLD.load(Ordering::Relaxed) && ACTIVE_GAMEPLAY.load(Ordering::Acquire));

        let saw_paused = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            struct Unblock<'a>(&'a Condvar);
            impl Drop for Unblock<'_> {
                fn drop(&mut self) {
                    ACTIVE_GAMEPLAY.store(false, Ordering::Release);
                    self.0.notify_all();
                }
            }
            let _unblock = Unblock(&cv);

            s.spawn(|| {
                let (p, guard, _prio) = pop_work_with_tail(&q, &cv, &tail_busy, &warm_gfx_busy, || {
                    let policy = tail_policy(
                        false,
                        false,
                        IN_WORLD.load(Ordering::Relaxed),
                        0,
                        8,
                        8,
                        16_000,
                        5_000,
                        16_667,
                        u64::MAX,
                        0,
                        ACTIVE_GAMEPLAY.load(Ordering::Acquire),
                        true,
                    );
                    if !policy.allow_unplayed {
                        saw_paused.store(true, Ordering::SeqCst);
                    }
                    policy
                });
                drop(guard);
                tx.send(p).unwrap();
            });

            let deadline = Instant::now() + Duration::from_secs(2);
            while !saw_paused.load(Ordering::SeqCst) {
                assert!(Instant::now() < deadline, "worker never observed paused unplayed policy");
                std::thread::sleep(Duration::from_millis(5));
            }
            // Transition out of gameplay: update_world_draws_state drops ACTIVE_GAMEPLAY
            // while keeping IN_WORLD latched and notifies cv immediately.
            update_world_draws_state(10, || true, &cv);
            assert!(IN_WORLD.load(Ordering::Relaxed));
            assert!(!ACTIVE_GAMEPLAY.load(Ordering::Acquire));
            let got = rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker did not wake after leaving active gameplay");
            assert!(Arc::ptr_eq(&got, &unplayed));
        });
        assert_eq!(tail_busy.load(Ordering::Relaxed), 0);
        assert_eq!(warm_gfx_busy.load(Ordering::Relaxed), 0);
    }
}
