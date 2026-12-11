//! End-to-end frame timeline accounting: accounts for 100% of wall-clock
//! frame time across nine buckets using QPC timestamps and lock-free
//! per-thread accumulators.
//!
//! Buckets (the first eight are active work/wait buckets, the ninth is
//! uninstrumented wall-clock time):
//! - `title_record`: title CPU work while a command list is open
//!   (`list::reset`..`list::close`), minus time inside our layer calls,
//!   tracked per recording thread (`R0`, `R1`, ...).
//! - `translation`: our command-list translation/recording work (excluding
//!   nested descriptor binding, barriers, and pipeline waits).
//! - `descriptors`: descriptor and root-signature binding (`draw::State::bind`,
//!   table/constant/view setters, descriptor creation/copy).
//! - `barriers`: barriers and resource-state work (`barrier_groups`,
//!   `barrier`, `barriers::title_groups`, `barriers::wait`, `sync_wait`,
//!   `record_textures`).
//! - `submission`: queue submission and preparation (`queue::execute`,
//!   `Host::submit`, `queue::release_held`, `queue::signal`).
//! - `present_pacing`: frame pacing waits (`frame::wait`) and present work
//!   (`queue::present`, `Host::present`, `swap_chain.Present`, frame-gen
//!   present).
//! - `fence_wait`: GPU/fence completion waits (`relay_wait`, `Host::settle`,
//!   `settle_for_fence`, synchronous GPU wait, `queue::wait`,
//!   `fence::set_event_on_completion`).
//! - `pipeline_wait`: blocking waits for host pipeline compilation
//!   (`pipeline::make::ready`).
//! - `unknown`: wall-clock frame time during which no instrumented thread
//!   was active (title simulation, uninstrumented waits, OS scheduling, GPU
//!   bubbles outside layer waits).
//!
//! # Multithreaded wall-clock reconciliation
//!
//! Recording runs concurrently on up to nine threads (the render thread and
//! sub-render workers), while submission and present run mostly serially.
//! Summing raw CPU thread time across parallel threads would exceed
//! wall-clock frame time and hide genuine uninstrumented gaps. Instead, we
//! track three lock-free active-interval unions (`ActiveSpan`, one 64-bit
//! atomic packing `(active_threads: u16, start_tick_low48: u64)`):
//! - `TOTAL_SPAN`: wall-clock time when at least one instrumented thread is
//!   active (`wall_covered`). `unknown = frame_wall - wall_covered` is exact.
//! - `SERIAL_SPAN`: wall-clock time when any submit/present/fence bucket is
//!   active. Serial buckets keep their unshrunk wall-clock share.
//! - `RECORD_SPAN`: wall-clock time when any recording-domain bucket is
//!   active. Recording buckets partition `wall_covered - wall_serial`
//!   proportionally to their per-thread CPU work, while the log also prints
//!   raw `record_wall`, `overlap`, and each recording thread's CPU ms/frame.
//!
//! By construction, the nine buckets always sum to `frame_ms` (within
//! floating-point epsilon, well under 1%).
//!
//! # Low overhead (< 0.2 ms/frame)
//!
//! Each thread writes only to its own cache-line-aligned slot (`store`, no
//! `LOCK XADD`), `ActiveSpan` updates only on coarse domain entry/exit (list
//! reset/close, submit, present, waits — ~100–300 times/frame), and
//! ultra-hot per-draw/state-setter calls sample 1 in [`DRAW_SAMPLE_STRIDE`]
//! draws with QPC while keeping list-open time and rare waits exact.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed};

/// The nine end-to-end frame timeline buckets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Bucket {
    TitleRecord = 0,
    Translation = 1,
    Descriptors = 2,
    Barriers = 3,
    Submission = 4,
    PresentPacing = 5,
    FenceWait = 6,
    PipelineWait = 7,
    Unknown = 8,
}

/// Active buckets measured directly on threads (all except [`Bucket::Unknown`]).
pub const ACTIVE_BUCKETS: usize = 8;
/// Total buckets in the frame breakdown (active buckets + [`Bucket::Unknown`]).
pub const TOTAL_BUCKETS: usize = 9;

/// Sampling stride for high-frequency per-draw / state-setter calls.
/// Must be a power of two so the fast path is a single bitmask test.
pub const DRAW_SAMPLE_STRIDE: u32 = 8;
const DRAW_SAMPLE_MASK: u32 = DRAW_SAMPLE_STRIDE - 1;
const _: () = assert!(DRAW_SAMPLE_STRIDE.is_power_of_two());

/// Maximum distinct threads with dedicated cache-line-aligned slots.
const MAX_THREADS: usize = 128;
/// Overflow slot index if more than [`MAX_THREADS`] threads ever touch the layer.
pub(crate) const NO_SLOT: u16 = u16::MAX;

impl Bucket {
    pub const ALL: [Bucket; TOTAL_BUCKETS] = [
        Bucket::TitleRecord,
        Bucket::Translation,
        Bucket::Descriptors,
        Bucket::Barriers,
        Bucket::Submission,
        Bucket::PresentPacing,
        Bucket::FenceWait,
        Bucket::PipelineWait,
        Bucket::Unknown,
    ];

    pub const fn from_u8(v: u8) -> Option<Bucket> {
        match v {
            0 => Some(Bucket::TitleRecord),
            1 => Some(Bucket::Translation),
            2 => Some(Bucket::Descriptors),
            3 => Some(Bucket::Barriers),
            4 => Some(Bucket::Submission),
            5 => Some(Bucket::PresentPacing),
            6 => Some(Bucket::FenceWait),
            7 => Some(Bucket::PipelineWait),
            8 => Some(Bucket::Unknown),
            _ => None,
        }
    }

    /// Log label for this bucket.
    pub const fn label(self) -> &'static str {
        match self {
            Bucket::TitleRecord => "title_record",
            Bucket::Translation => "translation",
            Bucket::Descriptors => "descriptors",
            Bucket::Barriers => "barriers",
            Bucket::Submission => "submission",
            Bucket::PresentPacing => "present_pacing",
            Bucket::FenceWait => "fence_wait",
            Bucket::PipelineWait => "pipeline_wait",
            Bucket::Unknown => "unknown",
        }
    }

    /// Compact label for the Detailed overlay (fits 3 buckets in 32 columns).
    pub const fn short_label(self) -> &'static str {
        match self {
            Bucket::TitleRecord => "rec",
            Bucket::Translation => "xlat",
            Bucket::Descriptors => "desc",
            Bucket::Barriers => "bar",
            Bucket::Submission => "sub",
            Bucket::PresentPacing => "pres",
            Bucket::FenceWait => "fnce",
            Bucket::PipelineWait => "pso",
            Bucket::Unknown => "unk",
        }
    }

    const fn domain(self) -> Domain {
        match self {
            Bucket::TitleRecord
            | Bucket::Translation
            | Bucket::Descriptors
            | Bucket::Barriers
            | Bucket::PipelineWait => Domain::Record,
            Bucket::Submission | Bucket::PresentPacing | Bucket::FenceWait | Bucket::Unknown => Domain::Serial,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Domain {
    Record,
    Serial,
}

// ---------------------------------------------------------------------------
// Lock-free wall-clock active-span union
// ---------------------------------------------------------------------------

const MASK48: u64 = (1u64 << 48) - 1;
const COUNT_SHIFT: u32 = 48;

/// Lock-free union of wall-clock QPC intervals during which at least one
/// thread is active. Packs `(active_count: u16, start_low48: u64)` in a
/// single `AtomicU64` so concurrent `0 -> 1` and `1 -> 0` transitions never
/// lose an interval.
struct ActiveSpan {
    state: AtomicU64,
    covered_ticks: AtomicU64,
}

impl ActiveSpan {
    const fn new() -> Self {
        Self { state: AtomicU64::new(0), covered_ticks: AtomicU64::new(0) }
    }

    #[inline]
    fn enter(&self, now: u64) {
        let now48 = now & MASK48;
        let mut cur = self.state.load(Relaxed);
        loop {
            let count = cur >> COUNT_SHIFT;
            let next = if count == 0 {
                (1u64 << COUNT_SHIFT) | now48
            } else {
                // Saturate count at u16::MAX (never reached in practice).
                let next_count = (count + 1).min(u64::from(u16::MAX));
                (next_count << COUNT_SHIFT) | (cur & MASK48)
            };
            match self.state.compare_exchange_weak(cur, next, AcqRel, Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn exit(&self, now: u64) {
        let now48 = now & MASK48;
        let mut cur = self.state.load(Relaxed);
        loop {
            let count = cur >> COUNT_SHIFT;
            if count == 0 {
                return;
            }
            let next = if count == 1 {
                0
            } else {
                ((count - 1) << COUNT_SHIFT) | (cur & MASK48)
            };
            match self.state.compare_exchange_weak(cur, next, AcqRel, Relaxed) {
                Ok(_) => {
                    if count == 1 {
                        let start48 = cur & MASK48;
                        let delta = now48.wrapping_sub(start48) & MASK48;
                        // Guard against tiny cross-core QPC skew where start > now.
                        if delta < (1u64 << 47) {
                            self.covered_ticks.fetch_add(delta, Relaxed);
                        }
                    }
                    return;
                }
                Err(actual) => cur = actual,
            }
        }
    }

    /// Flushes any currently open span up to `now` into `covered_ticks` and
    /// returns the monotonic cumulative covered ticks.
    fn sample(&self, now: u64) -> u64 {
        let now48 = now & MASK48;
        let mut cur = self.state.load(Acquire);
        loop {
            let count = cur >> COUNT_SHIFT;
            if count == 0 {
                break;
            }
            let start48 = cur & MASK48;
            let delta = now48.wrapping_sub(start48) & MASK48;
            if delta == 0 || delta >= (1u64 << 47) {
                break;
            }
            let next = (count << COUNT_SHIFT) | now48;
            match self.state.compare_exchange_weak(cur, next, AcqRel, Acquire) {
                Ok(_) => {
                    self.covered_ticks.fetch_add(delta, Relaxed);
                    break;
                }
                Err(actual) => cur = actual,
            }
        }
        self.covered_ticks.load(Relaxed)
    }
}

static TOTAL_SPAN: ActiveSpan = ActiveSpan::new();
static RECORD_SPAN: ActiveSpan = ActiveSpan::new();
static SERIAL_SPAN: ActiveSpan = ActiveSpan::new();

#[inline]
fn domain_span(domain: Domain) -> &'static ActiveSpan {
    match domain {
        Domain::Record => &RECORD_SPAN,
        Domain::Serial => &SERIAL_SPAN,
    }
}

// ---------------------------------------------------------------------------
// Lock-free per-thread accumulators (sole-writer, cache-line padded)
// ---------------------------------------------------------------------------

#[repr(align(64))]
struct ThreadSlot {
    /// 0 = unclaimed, 1 = claimed by one thread for its lifetime.
    claimed: AtomicU32,
    /// `u32::MAX` until this thread records a command list; then `0, 1, 2, ...`.
    recorder_id: AtomicU32,
    /// Monotonic exact QPC ticks per active bucket (written only by the owning thread).
    exact: [AtomicU64; ACTIVE_BUCKETS],
    /// Monotonic raw sampled QPC ticks per active bucket (stride = [`DRAW_SAMPLE_STRIDE`]).
    sampled: [AtomicU64; ACTIVE_BUCKETS],
    /// Raw sampled QPC ticks taken while a command list was open on this thread.
    sampled_in_open: AtomicU64,
    /// Command lists opened on this thread.
    lists_recorded: AtomicU64,
}

impl ThreadSlot {
    const fn new() -> Self {
        Self {
            claimed: AtomicU32::new(0),
            recorder_id: AtomicU32::new(u32::MAX),
            exact: [const { AtomicU64::new(0) }; ACTIVE_BUCKETS],
            sampled: [const { AtomicU64::new(0) }; ACTIVE_BUCKETS],
            sampled_in_open: AtomicU64::new(0),
            lists_recorded: AtomicU64::new(0),
        }
    }
}

static SLOTS: [ThreadSlot; MAX_THREADS] = [const { ThreadSlot::new() }; MAX_THREADS];
static NEXT_RECORDER: AtomicU32 = AtomicU32::new(0);

fn claim_slot() -> u16 {
    for (i, slot) in SLOTS.iter().enumerate() {
        if slot.claimed.load(Relaxed) == 0 && slot.claimed.compare_exchange(0, 1, AcqRel, Relaxed).is_ok() {
            return i as u16;
        }
    }
    NO_SLOT
}

struct TlsState {
    slot: Cell<u16>,
    active: Cell<Option<Bucket>>,
    active_sampled: Cell<bool>,
    active_since: Cell<u64>,
    open_lists: Cell<u32>,
    in_draw_call: Cell<bool>,
    draw_counter: Cell<u32>,
    local_exact: [Cell<u64>; ACTIVE_BUCKETS],
    local_sampled: [Cell<u64>; ACTIVE_BUCKETS],
    local_sampled_in_open: Cell<u64>,
    local_lists: Cell<u64>,
}

impl TlsState {
    const fn new() -> Self {
        Self {
            slot: Cell::new(NO_SLOT),
            active: Cell::new(None),
            active_sampled: Cell::new(false),
            active_since: Cell::new(0),
            open_lists: Cell::new(0),
            in_draw_call: Cell::new(false),
            draw_counter: Cell::new(0),
            local_exact: [const { Cell::new(0) }; ACTIVE_BUCKETS],
            local_sampled: [const { Cell::new(0) }; ACTIVE_BUCKETS],
            local_sampled_in_open: Cell::new(0),
            local_lists: Cell::new(0),
        }
    }

    #[inline]
    fn ensure_slot(&self) -> u16 {
        let s = self.slot.get();
        if s != NO_SLOT {
            return s;
        }
        let claimed = claim_slot();
        self.slot.set(claimed);
        claimed
    }

    #[inline]
    fn add_ticks(&self, bucket: Bucket, sampled: bool, delta: u64) {
        if delta == 0 || bucket == Bucket::Unknown {
            return;
        }
        let idx = bucket as usize;
        let slot_idx = self.ensure_slot();
        if sampled {
            let v = self.local_sampled[idx].get().saturating_add(delta);
            self.local_sampled[idx].set(v);
            if slot_idx != NO_SLOT {
                SLOTS[slot_idx as usize].sampled[idx].store(v, Relaxed);
            }
            if self.open_lists.get() > 0 {
                let s = self.local_sampled_in_open.get().saturating_add(delta);
                self.local_sampled_in_open.set(s);
                if slot_idx != NO_SLOT {
                    SLOTS[slot_idx as usize].sampled_in_open.store(s, Relaxed);
                }
            }
        } else {
            let v = self.local_exact[idx].get().saturating_add(delta);
            self.local_exact[idx].set(v);
            if slot_idx != NO_SLOT {
                SLOTS[slot_idx as usize].exact[idx].store(v, Relaxed);
            }
        }
    }

    #[inline]
    fn transition(&self, next: Option<Bucket>, next_sampled: bool, now: u64) -> (Option<Bucket>, bool) {
        let prev = self.active.get();
        let prev_sampled = self.active_sampled.get();
        if let Some(p) = prev {
            let delta = now.saturating_sub(self.active_since.get());
            self.add_ticks(p, prev_sampled, delta);
        }
        match (prev, next) {
            (None, Some(n)) => {
                TOTAL_SPAN.enter(now);
                domain_span(n.domain()).enter(now);
            }
            (Some(p), None) => {
                domain_span(p.domain()).exit(now);
                TOTAL_SPAN.exit(now);
            }
            (Some(p), Some(n)) if p.domain() != n.domain() => {
                domain_span(p.domain()).exit(now);
                domain_span(n.domain()).enter(now);
            }
            _ => {}
        }
        self.active.set(next);
        self.active_sampled.set(next_sampled);
        self.active_since.set(now);
        (prev, prev_sampled)
    }
}

thread_local! {
    static TLS: TlsState = const { TlsState::new() };
}

#[inline]
fn qpc_now() -> u64 {
    crate::frame::qpc_now()
}

// ---------------------------------------------------------------------------
// Instrumentation guards
// ---------------------------------------------------------------------------

/// Exact QPC scope guard: accounts exclusive time to `bucket` until dropped.
#[must_use]
pub(crate) struct ScopeGuard {
    prev: Option<Bucket>,
    prev_sampled: bool,
}

/// Enters an exact QPC scope for `bucket` on the current thread.
#[inline]
pub(crate) fn enter(bucket: Bucket) -> ScopeGuard {
    let now = qpc_now();
    let (prev, prev_sampled) = TLS.with(|tls| tls.transition(Some(bucket), false, now));
    ScopeGuard { prev, prev_sampled }
}

impl Drop for ScopeGuard {
    #[inline]
    fn drop(&mut self) {
        let now = qpc_now();
        let (prev, prev_sampled) = (self.prev, self.prev_sampled);
        let _ = TLS.try_with(|tls| tls.transition(prev, prev_sampled, now));
    }
}

/// Sampled QPC guard for high-frequency per-draw calls (`draw`, `draw_indexed`,
/// `dispatch`, `dispatch_mesh`, `execute_indirect`). Samples 1 in
/// [`DRAW_SAMPLE_STRIDE`] calls; the remaining calls do zero QPC reads.
#[must_use]
pub(crate) struct DrawGuard {
    sampled: bool,
    prev_in_draw: bool,
    prev: Option<Bucket>,
    prev_sampled: bool,
}

/// Enters a high-frequency draw/dispatch translation scope (sampled 1 in 8).
#[inline]
pub(crate) fn enter_draw() -> DrawGuard {
    TLS.with(|tls| {
        let prev_in_draw = tls.in_draw_call.replace(true);
        let c = tls.draw_counter.get();
        tls.draw_counter.set(c.wrapping_add(1));
        if (c & DRAW_SAMPLE_MASK) != 0 {
            return DrawGuard { sampled: false, prev_in_draw, prev: None, prev_sampled: false };
        }
        let now = qpc_now();
        let (prev, prev_sampled) = tls.transition(Some(Bucket::Translation), true, now);
        DrawGuard { sampled: true, prev_in_draw, prev, prev_sampled }
    })
}

impl Drop for DrawGuard {
    #[inline]
    fn drop(&mut self) {
        let sampled = self.sampled;
        let prev_in_draw = self.prev_in_draw;
        let (prev, prev_sampled) = (self.prev, self.prev_sampled);
        let _ = TLS.try_with(|tls| {
            if sampled {
                let now = qpc_now();
                tls.transition(prev, prev_sampled, now);
            }
            tls.in_draw_call.set(prev_in_draw);
        });
    }
}

/// Sampled QPC guard for high-frequency state setters (`targets`,
/// `set_pipeline`, `vertex_buffers`, `index_buffer`, `viewports`, `scissors`).
/// Samples 1 in [`DRAW_SAMPLE_STRIDE`] calls without modifying `in_draw_call`.
#[must_use]
pub(crate) struct TranslationSampledGuard {
    sampled: bool,
    prev: Option<Bucket>,
    prev_sampled: bool,
}

#[inline]
pub(crate) fn enter_translation_sampled() -> TranslationSampledGuard {
    TLS.with(|tls| {
        let c = tls.draw_counter.get();
        tls.draw_counter.set(c.wrapping_add(1));
        if (c & DRAW_SAMPLE_MASK) != 0 {
            return TranslationSampledGuard { sampled: false, prev: None, prev_sampled: false };
        }
        let now = qpc_now();
        let (prev, prev_sampled) = tls.transition(Some(Bucket::Translation), true, now);
        TranslationSampledGuard { sampled: true, prev, prev_sampled }
    })
}

impl Drop for TranslationSampledGuard {
    #[inline]
    fn drop(&mut self) {
        if !self.sampled {
            return;
        }
        let (prev, prev_sampled) = (self.prev, self.prev_sampled);
        let _ = TLS.try_with(|tls| {
            let now = qpc_now();
            tls.transition(prev, prev_sampled, now);
        });
    }
}

/// Sampled QPC guard for descriptor/root-signature binding (`draw::State::bind`,
/// root setters). Inside a [`DrawGuard`], follows the draw's sampling decision
/// (so every sampled draw gets its exact `Translation` vs `Descriptors` split
/// and unsampled draws take zero QPC calls). Outside a draw, samples 1 in 8.
#[must_use]
pub(crate) struct DescriptorGuard {
    active: bool,
    prev: Option<Bucket>,
    prev_sampled: bool,
}

#[inline]
pub(crate) fn enter_descriptors() -> DescriptorGuard {
    TLS.with(|tls| {
        let should_sample = if tls.in_draw_call.get() {
            // Follow the enclosing draw's sampling decision.
            tls.active_sampled.get()
        } else {
            let c = tls.draw_counter.get();
            tls.draw_counter.set(c.wrapping_add(1));
            (c & DRAW_SAMPLE_MASK) == 0
        };
        if !should_sample {
            return DescriptorGuard { active: false, prev: None, prev_sampled: false };
        }
        let now = qpc_now();
        let (prev, prev_sampled) = tls.transition(Some(Bucket::Descriptors), true, now);
        DescriptorGuard { active: true, prev, prev_sampled }
    })
}

impl Drop for DescriptorGuard {
    #[inline]
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let (prev, prev_sampled) = (self.prev, self.prev_sampled);
        let _ = TLS.try_with(|tls| {
            let now = qpc_now();
            tls.transition(prev, prev_sampled, now);
        });
    }
}

/// Marks this thread as having opened a command list (`list::reset`),
/// activating [`Bucket::TitleRecord`] while the list remains open. Returns
/// the thread's slot id (to pass back to [`list_closed`]).
#[inline]
pub(crate) fn list_opened(prev_owner: u16) -> u16 {
    TLS.with(|tls| {
        let slot_idx = tls.ensure_slot();
        if slot_idx != NO_SLOT {
            let slot = &SLOTS[slot_idx as usize];
            if slot.recorder_id.load(Relaxed) == u32::MAX {
                let id = NEXT_RECORDER.fetch_add(1, Relaxed);
                let _ = slot.recorder_id.compare_exchange(u32::MAX, id, AcqRel, Relaxed);
            }
            let lists = tls.local_lists.get().saturating_add(1);
            tls.local_lists.set(lists);
            slot.lists_recorded.store(lists, Relaxed);
        }
        if prev_owner != slot_idx || slot_idx == NO_SLOT {
            let prev_open = tls.open_lists.get();
            tls.open_lists.set(prev_open.saturating_add(1));
            if prev_open == 0 && tls.active.get().is_none() {
                let now = qpc_now();
                tls.transition(Some(Bucket::TitleRecord), false, now);
            }
        }
        slot_idx
    })
}

/// Marks a command list as closed (`list::close`). If it was opened on this
/// thread and this was its last open list, stops [`Bucket::TitleRecord`].
#[inline]
pub(crate) fn list_closed(owner_slot: u16) {
    if owner_slot == NO_SLOT {
        return;
    }
    let _ = TLS.try_with(|tls| {
        if tls.slot.get() != owner_slot {
            return;
        }
        let open = tls.open_lists.get();
        if open == 0 {
            return;
        }
        let next = open - 1;
        tls.open_lists.set(next);
        if next == 0 && tls.active.get() == Some(Bucket::TitleRecord) {
            let now = qpc_now();
            tls.transition(None, false, now);
        }
    });
}

// ---------------------------------------------------------------------------
// Pure accounting / reconciliation math (tested directly)
// ---------------------------------------------------------------------------

/// Delta of one thread's counters over a reporting window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadDelta {
    pub recorder_id: Option<u32>,
    pub exact: [u64; ACTIVE_BUCKETS],
    pub sampled: [u64; ACTIVE_BUCKETS],
    pub sampled_in_open: u64,
    pub lists_recorded: u64,
}

/// Per-thread recording summary in milliseconds per frame.
#[derive(Clone, Debug, PartialEq)]
pub struct RecorderThreadMs {
    pub recorder_id: u32,
    pub total_ms: f64,
    pub title_ms: f64,
    pub translation_ms: f64,
    pub descriptors_ms: f64,
    pub barriers_ms: f64,
    pub lists_per_frame: f64,
}

/// Reconciled end-to-end frame timeline breakdown over `frames` frames.
#[derive(Clone, Debug, PartialEq)]
pub struct Breakdown {
    pub frames: u64,
    pub frame_ms: f64,
    /// Wall-clock ms/frame for each of the 9 buckets; sums to `frame_ms`.
    pub buckets_ms: [f64; TOTAL_BUCKETS],
    /// Wall-clock ms/frame spent in any recording-domain bucket.
    pub record_wall_ms: f64,
    /// Wall-clock ms/frame spent in any serial-domain bucket.
    pub serial_wall_ms: f64,
    /// Wall-clock ms/frame where recording and serial domains overlapped.
    pub overlap_ms: f64,
    /// Total summed CPU-thread ms/frame across all active buckets/threads.
    pub cpu_sum_ms: f64,
    /// Per-thread recording breakdown (sorted by `total_ms` descending).
    pub recorders: Vec<RecorderThreadMs>,
}

impl Breakdown {
    /// Sum of all nine buckets (ms/frame).
    pub fn bucket_sum_ms(&self) -> f64 {
        self.buckets_ms.iter().sum()
    }

    /// Top 3 buckets sorted descending by ms/frame.
    pub fn top3(&self) -> [(Bucket, f64); 3] {
        let mut pairs: [(Bucket, f64); TOTAL_BUCKETS] = std::array::from_fn(|i| (Bucket::ALL[i], self.buckets_ms[i]));
        pairs.sort_by(|a, b| b.1.total_cmp(&a.1));
        [pairs[0], pairs[1], pairs[2]]
    }

    /// Formats the single 5-second or exit breakdown log line.
    pub fn format_log_line(&self, kind: &str) -> String {
        let sum = self.bucket_sum_ms();
        let pct = if self.frame_ms > 0.0 { sum * 100.0 / self.frame_ms } else { 100.0 };
        let b = &self.buckets_ms;
        let rec_part = if self.recorders.is_empty() {
            "rec_threads(0) none".to_owned()
        } else {
            let items: Vec<String> = self
                .recorders
                .iter()
                .take(12)
                .map(|r| {
                    format!(
                        "R{}:{:.1}(t{:.1}/x{:.1}/d{:.1}/b{:.1})",
                        r.recorder_id, r.total_ms, r.title_ms, r.translation_ms, r.descriptors_ms, r.barriers_ms
                    )
                })
                .collect();
            format!("rec_threads({}) {} ms", self.recorders.len(), items.join(" "))
        };
        format!(
            "frame timeline ({kind}, {} frames, {:.1} ms/frame): title_record {:.1} ms, translation {:.1} ms, \
             descriptors {:.1} ms, barriers {:.1} ms, submission {:.1} ms, present_pacing {:.1} ms, \
             fence_wait {:.1} ms, pipeline_wait {:.1} ms, unknown {:.1} ms | sum {:.1} ms ({:.1}%) | \
             record_wall {:.1} ms, serial_wall {:.1} ms, overlap {:.1} ms, cpu_sum {:.1} ms | {rec_part}",
            self.frames,
            self.frame_ms,
            b[Bucket::TitleRecord as usize],
            b[Bucket::Translation as usize],
            b[Bucket::Descriptors as usize],
            b[Bucket::Barriers as usize],
            b[Bucket::Submission as usize],
            b[Bucket::PresentPacing as usize],
            b[Bucket::FenceWait as usize],
            b[Bucket::PipelineWait as usize],
            b[Bucket::Unknown as usize],
            sum,
            pct,
            self.record_wall_ms,
            self.serial_wall_ms,
            self.overlap_ms,
            self.cpu_sum_ms,
        )
    }
}

/// Formats top-3 buckets for the Detailed overlay's 32-column width.
pub fn format_top3_overlay(top: [(Bucket, f32); 3]) -> String {
    let detailed = format!(
        "{} {:.1} · {} {:.1} · {} {:.1}",
        top[0].0.short_label(),
        top[0].1,
        top[1].0.short_label(),
        top[1].1,
        top[2].0.short_label(),
        top[2].1,
    );
    if detailed.chars().count() <= 32 {
        return detailed;
    }
    format!(
        "{} {:.0} · {} {:.0} · {} {:.0}",
        top[0].0.short_label(),
        top[0].1,
        top[1].0.short_label(),
        top[1].1,
        top[2].0.short_label(),
        top[2].1,
    )
}

/// Aggregated QPC tick counts for one measurement window.
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowTicks {
    pub frames: u64,
    pub frame_wall: u64,
    pub total_covered: u64,
    pub record_covered: u64,
    pub serial_covered: u64,
}

/// Reconciles raw QPC tick deltas into a [`Breakdown`] whose 9 buckets sum
/// to `frame_ms` (within floating-point precision, << 1%).
pub fn reconcile(window: WindowTicks, threads: &[ThreadDelta], sample_stride: u64, qpc_freq: u64) -> Breakdown {
    let frames_safe = window.frames.max(1);
    let freq_safe = qpc_freq.max(1) as f64;
    let to_ms = |ticks: f64| ticks * 1_000.0 / freq_safe / (frames_safe as f64);
    let stride = sample_stride.max(1);
    let frame_wall_ticks = window.frame_wall;
    let total_covered_ticks = window.total_covered;
    let record_covered_ticks = window.record_covered;
    let serial_covered_ticks = window.serial_covered;

    let mut cpu = [0u64; ACTIVE_BUCKETS];
    let mut recorders = Vec::new();

    for t in threads {
        let mut eff = [0u64; ACTIVE_BUCKETS];
        for i in 0..ACTIVE_BUCKETS {
            eff[i] = t.exact[i].saturating_add(t.sampled[i].saturating_mul(stride));
        }
        // Unsampled draws inside an open command list sat in `TitleRecord`;
        // credit the extrapolated `(stride - 1) * sampled_in_open` out of
        // `TitleRecord` so the per-thread open-list sum stays exact.
        let extra_sampled = t.sampled_in_open.saturating_mul(stride.saturating_sub(1));
        eff[Bucket::TitleRecord as usize] = eff[Bucket::TitleRecord as usize].saturating_sub(extra_sampled);

        for i in 0..ACTIVE_BUCKETS {
            cpu[i] = cpu[i].saturating_add(eff[i]);
        }

        if let Some(id) = t.recorder_id {
            let rec_total = eff[Bucket::TitleRecord as usize]
                .saturating_add(eff[Bucket::Translation as usize])
                .saturating_add(eff[Bucket::Descriptors as usize])
                .saturating_add(eff[Bucket::Barriers as usize])
                .saturating_add(eff[Bucket::PipelineWait as usize]);
            if rec_total > 0 || t.lists_recorded > 0 {
                recorders.push(RecorderThreadMs {
                    recorder_id: id,
                    total_ms: to_ms(rec_total as f64),
                    title_ms: to_ms(eff[Bucket::TitleRecord as usize] as f64),
                    translation_ms: to_ms(eff[Bucket::Translation as usize] as f64),
                    descriptors_ms: to_ms(eff[Bucket::Descriptors as usize] as f64),
                    barriers_ms: to_ms(eff[Bucket::Barriers as usize] as f64),
                    lists_per_frame: t.lists_recorded as f64 / frames_safe as f64,
                });
            }
        }
    }

    recorders.sort_by(|a, b| b.total_ms.total_cmp(&a.total_ms));

    let frame_wall = frame_wall_ticks as f64;
    let cpu_record = (cpu[Bucket::TitleRecord as usize]
        .saturating_add(cpu[Bucket::Translation as usize])
        .saturating_add(cpu[Bucket::Descriptors as usize])
        .saturating_add(cpu[Bucket::Barriers as usize])
        .saturating_add(cpu[Bucket::PipelineWait as usize])) as f64;
    let cpu_serial = (cpu[Bucket::Submission as usize]
        .saturating_add(cpu[Bucket::PresentPacing as usize])
        .saturating_add(cpu[Bucket::FenceWait as usize])) as f64;
    let total_cpu = cpu_record + cpu_serial;

    // Clamp wall-clock unions against frame wall time and active CPU work.
    let wall_covered = if total_cpu <= 0.0 || frame_wall <= 0.0 {
        0.0
    } else {
        (total_covered_ticks as f64).min(frame_wall)
    };
    let mut wall_serial = if cpu_serial <= 0.0 {
        0.0
    } else {
        (serial_covered_ticks as f64).min(wall_covered)
    };
    let wall_record_raw = if cpu_record <= 0.0 {
        0.0
    } else {
        (record_covered_ticks as f64).min(wall_covered)
    };
    if cpu_serial > 0.0 && cpu_record <= 0.0 {
        wall_serial = wall_covered;
    }
    // If both domains ran, ensure serial does not starve record when serial
    // ticks slightly exceeded covered ticks, and compute overlap cleanly.
    let wall_record_effective = if cpu_record <= 0.0 {
        0.0
    } else {
        (wall_covered - wall_serial).max(0.0)
    };
    let effective_covered = wall_serial + wall_record_effective;
    let overlap = (wall_record_raw + wall_serial - effective_covered).max(0.0);

    let mut bucket_ticks = [0.0f64; TOTAL_BUCKETS];
    if cpu_record > 0.0 {
        for b in [
            Bucket::TitleRecord,
            Bucket::Translation,
            Bucket::Descriptors,
            Bucket::Barriers,
            Bucket::PipelineWait,
        ] {
            bucket_ticks[b as usize] = wall_record_effective * (cpu[b as usize] as f64 / cpu_record);
        }
    }
    if cpu_serial > 0.0 {
        for b in [Bucket::Submission, Bucket::PresentPacing, Bucket::FenceWait] {
            bucket_ticks[b as usize] = wall_serial * (cpu[b as usize] as f64 / cpu_serial);
        }
    }
    bucket_ticks[Bucket::Unknown as usize] = (frame_wall - effective_covered).max(0.0);

    let buckets_ms = std::array::from_fn(|i| to_ms(bucket_ticks[i]));
    Breakdown {
        frames: frames_safe,
        frame_ms: to_ms(frame_wall),
        buckets_ms,
        record_wall_ms: to_ms(wall_record_raw),
        serial_wall_ms: to_ms(wall_serial),
        overlap_ms: to_ms(overlap),
        cpu_sum_ms: to_ms(total_cpu),
        recorders,
    }
}

// ---------------------------------------------------------------------------
// Live snapshot state (1s overlay update, 5s log line, exit summary)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct RawSnapshot {
    at_qpc: u64,
    frames: u64,
    total_covered: u64,
    record_covered: u64,
    serial_covered: u64,
    threads: Vec<ThreadSnapshot>,
}

#[derive(Clone, Copy, Default)]
struct ThreadSnapshot {
    recorder_id: Option<u32>,
    exact: [u64; ACTIVE_BUCKETS],
    sampled: [u64; ACTIVE_BUCKETS],
    sampled_in_open: u64,
    lists_recorded: u64,
}

fn capture_raw(now: u64, frames: u64) -> RawSnapshot {
    let total_covered = TOTAL_SPAN.sample(now);
    let record_covered = RECORD_SPAN.sample(now);
    let serial_covered = SERIAL_SPAN.sample(now);
    let mut threads = Vec::with_capacity(16);
    for slot in SLOTS.iter() {
        if slot.claimed.load(Acquire) == 0 {
            threads.push(ThreadSnapshot::default());
            continue;
        }
        let rec = slot.recorder_id.load(Relaxed);
        threads.push(ThreadSnapshot {
            recorder_id: (rec != u32::MAX).then_some(rec),
            exact: std::array::from_fn(|i| slot.exact[i].load(Relaxed)),
            sampled: std::array::from_fn(|i| slot.sampled[i].load(Relaxed)),
            sampled_in_open: slot.sampled_in_open.load(Relaxed),
            lists_recorded: slot.lists_recorded.load(Relaxed),
        });
    }
    RawSnapshot { at_qpc: now, frames, total_covered, record_covered, serial_covered, threads }
}

fn diff_snapshots(prev: &RawSnapshot, cur: &RawSnapshot) -> Option<Breakdown> {
    let frames = cur.frames.saturating_sub(prev.frames);
    let wall = cur.at_qpc.saturating_sub(prev.at_qpc);
    if frames == 0 || wall == 0 {
        return None;
    }
    let deltas: Vec<ThreadDelta> = cur
        .threads
        .iter()
        .zip(&prev.threads)
        .filter_map(|(c, p)| {
            let exact = std::array::from_fn(|i| c.exact[i].saturating_sub(p.exact[i]));
            let sampled = std::array::from_fn(|i| c.sampled[i].saturating_sub(p.sampled[i]));
            let sampled_in_open = c.sampled_in_open.saturating_sub(p.sampled_in_open);
            let lists_recorded = c.lists_recorded.saturating_sub(p.lists_recorded);
            let any = exact.iter().any(|&v| v > 0)
                || sampled.iter().any(|&v| v > 0)
                || lists_recorded > 0;
            any.then_some(ThreadDelta {
                recorder_id: c.recorder_id,
                exact,
                sampled,
                sampled_in_open,
                lists_recorded,
            })
        })
        .collect();
    Some(reconcile(
        WindowTicks {
            frames,
            frame_wall: wall,
            total_covered: cur.total_covered.saturating_sub(prev.total_covered),
            record_covered: cur.record_covered.saturating_sub(prev.record_covered),
            serial_covered: cur.serial_covered.saturating_sub(prev.serial_covered),
        },
        &deltas,
        u64::from(DRAW_SAMPLE_STRIDE),
        crate::frame::qpc_frequency(),
    ))
}

struct Windows {
    session_start: Option<RawSnapshot>,
    last_1s: Option<RawSnapshot>,
    last_5s: Option<RawSnapshot>,
}

static WINDOWS: Mutex<Windows> = Mutex::new(Windows { session_start: None, last_1s: None, last_5s: None });
static TOTAL_FRAMES: AtomicU64 = AtomicU64::new(0);
static EXIT_LOGGED: AtomicBool = AtomicBool::new(false);

/// Packed top-3 buckets for the Detailed overlay: `(bucket_u8 << 32) | f32_bits`,
/// `u64::MAX` before the first sample.
static OVERLAY_TOP3: [AtomicU64; 3] = [const { AtomicU64::new(u64::MAX) }; 3];

fn publish_overlay_top3(b: &Breakdown) {
    let top = b.top3();
    for (slot, (bucket, ms)) in OVERLAY_TOP3.iter().zip(top) {
        let packed = (u64::from(bucket as u8) << 32) | u64::from((ms as f32).to_bits());
        slot.store(packed, Relaxed);
    }
}

/// Lock-free read of the current top-3 frame timeline buckets for the
/// Detailed overlay, formatted to fit within 32 columns.
pub(crate) fn overlay_top3() -> Option<String> {
    let mut top = [(Bucket::Unknown, 0.0f32); 3];
    for (i, slot) in OVERLAY_TOP3.iter().enumerate() {
        let packed = slot.load(Relaxed);
        if packed == u64::MAX {
            return None;
        }
        let bucket = Bucket::from_u8((packed >> 32) as u8)?;
        let ms = f32::from_bits(packed as u32);
        if !ms.is_finite() {
            return None;
        }
        top[i] = (bucket, ms);
    }
    Some(format_top3_overlay(top))
}

/// Called once per presented frame on the presenting thread (`Meter::frame`).
pub(crate) fn frame_presented() {
    let frames = TOTAL_FRAMES.fetch_add(1, Relaxed) + 1;
    if frames == 1 {
        let snap = capture_raw(qpc_now(), frames);
        let mut w = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        if w.session_start.is_none() {
            w.session_start = Some(snap.clone());
            w.last_1s = Some(snap.clone());
            w.last_5s = Some(snap);
        }
    }
}

/// Called every ~1 s from `Meter::frame` to refresh the overlay's top-3 buckets.
pub(crate) fn update_overlay_1s() {
    let frames = TOTAL_FRAMES.load(Relaxed);
    if frames < 2 {
        return;
    }
    let cur = capture_raw(qpc_now(), frames);
    let mut w = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = &w.last_1s
        && let Some(b) = diff_snapshots(prev, &cur)
    {
        publish_overlay_top3(&b);
        w.last_1s = Some(cur);
    }
}

/// Called every ~5 s from `Meter::frame` to log the one frame-timeline
/// breakdown line.
pub(crate) fn report_5s() {
    let frames = TOTAL_FRAMES.load(Relaxed);
    if frames < 2 {
        return;
    }
    let cur = capture_raw(qpc_now(), frames);
    let breakdown = {
        let mut w = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        let b = w.last_5s.as_ref().and_then(|prev| diff_snapshots(prev, &cur));
        if b.is_some() {
            w.last_5s = Some(cur);
        }
        b
    };
    if let Some(b) = breakdown {
        publish_overlay_top3(&b);
        tracing::info!("{}", b.format_log_line("5s"));
    }
}

/// Logs the session-wide frame-timeline summary at exit (and the
/// `LARP_CARD_TIMES=1` GPU pass summary if enabled). Safe to call more than
/// once; only logs once.
pub fn log_exit_summary() {
    if EXIT_LOGGED.swap(true, AcqRel) {
        return;
    }
    let frames = TOTAL_FRAMES.load(Relaxed);
    if frames >= 2 {
        let cur = capture_raw(qpc_now(), frames);
        let breakdown = {
            let w = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
            w.session_start.as_ref().and_then(|start| diff_snapshots(start, &cur))
        };
        if let Some(b) = breakdown {
            tracing::info!("{}", b.format_log_line("exit"));
        }
    }
    crate::cardzones::report_exit();
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREQ: u64 = 10_000_000; // 10 MHz QPC (10,000 ticks = 1 ms)
    const MS: u64 = 10_000;

    fn assert_sums_within_1pct(b: &Breakdown) {
        let sum = b.bucket_sum_ms();
        let diff = (sum - b.frame_ms).abs();
        let tol = (b.frame_ms * 0.01).max(1e-6);
        assert!(
            diff <= tol,
            "buckets sum {sum:.6} ms != frame_ms {:.6} ms (diff {diff:.6} > 1% tol {tol:.6}): {:?}",
            b.frame_ms,
            b.buckets_ms
        );
        for (i, &v) in b.buckets_ms.iter().enumerate() {
            assert!(v >= 0.0 && v.is_finite(), "bucket {i} negative or NaN: {v}");
        }
    }

    #[test]
    fn serial_frame_all_buckets_sum_exact_within_1pct() {
        // One 44 ms frame, single thread, zero overlap:
        // title_record 6, translation 4, descriptors 3, barriers 2,
        // submission 9, present_pacing 2, fence_wait 1.5, pipeline_wait 0.5 -> 28 ms covered, 16 ms unknown.
        let mut t = ThreadDelta { recorder_id: Some(0), lists_recorded: 40, ..Default::default() };
        t.exact[Bucket::TitleRecord as usize] = 6 * MS;
        t.exact[Bucket::Translation as usize] = 4 * MS;
        t.exact[Bucket::Descriptors as usize] = 3 * MS;
        t.exact[Bucket::Barriers as usize] = 2 * MS;
        t.exact[Bucket::Submission as usize] = 9 * MS;
        t.exact[Bucket::PresentPacing as usize] = 2 * MS;
        t.exact[Bucket::FenceWait as usize] = 15_000; // 1.5 ms
        t.exact[Bucket::PipelineWait as usize] = 5_000; // 0.5 ms

        let b = reconcile(
            WindowTicks {
                frames: 1,
                frame_wall: 44 * MS,
                total_covered: 28 * MS,
                record_covered: 155_000,
                serial_covered: 125_000,
            },
            &[t],
            8,
            FREQ,
        );
        assert_sums_within_1pct(&b);
        assert!((b.frame_ms - 44.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::TitleRecord as usize] - 6.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Translation as usize] - 4.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Descriptors as usize] - 3.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Barriers as usize] - 2.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Submission as usize] - 9.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::PresentPacing as usize] - 2.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::FenceWait as usize] - 1.5).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::PipelineWait as usize] - 0.5).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Unknown as usize] - 16.0).abs() < 1e-6);
    }

    #[test]
    fn eight_parallel_recorders_do_not_hide_unknown_or_shrink_serial_submission() {
        // 44 ms frame:
        // - 8 recording workers run in parallel during a 12 ms wall window,
        //   burning 8 * 10 ms = 80 ms of CPU time (5 title, 2.5 xlat, 2 desc, 0.5 bar each).
        // - 1 submit/present thread runs serially for 12 ms (8.6 sub, 2.0 present, 1.4 fence),
        //   non-overlapping with recording.
        // - Remaining 20 ms of the 44 ms frame is truly unknown!
        let mut threads = Vec::new();
        for id in 0..8u32 {
            let mut r = ThreadDelta { recorder_id: Some(id), lists_recorded: 10, ..Default::default() };
            r.exact[Bucket::TitleRecord as usize] = 5 * MS;
            r.exact[Bucket::Translation as usize] = 25_000;
            r.exact[Bucket::Descriptors as usize] = 2 * MS;
            r.exact[Bucket::Barriers as usize] = 5_000;
            threads.push(r);
        }
        let mut sub = ThreadDelta::default();
        sub.exact[Bucket::Submission as usize] = 86_000; // 8.6 ms
        sub.exact[Bucket::PresentPacing as usize] = 20_000; // 2.0 ms
        sub.exact[Bucket::FenceWait as usize] = 14_000; // 1.4 ms
        threads.push(sub);

        let b = reconcile(
            WindowTicks {
                frames: 1,
                frame_wall: 44 * MS,
                total_covered: 24 * MS,
                record_covered: 12 * MS,
                serial_covered: 12 * MS,
            },
            &threads,
            8,
            FREQ,
        );
        assert_sums_within_1pct(&b);
        // Serial buckets MUST stay exact (not diluted by 8x recording parallelism).
        assert!((b.buckets_ms[Bucket::Submission as usize] - 8.6).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::PresentPacing as usize] - 2.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::FenceWait as usize] - 1.4).abs() < 1e-6);
        // Unknown MUST show the real 20 ms gap (not clamped to 0 by 80 ms CPU sum!).
        assert!((b.buckets_ms[Bucket::Unknown as usize] - 20.0).abs() < 1e-6);
        // Recording wall-clock share = 12 ms split 50%/25%/20%/5% = 6.0/3.0/2.4/0.6 ms.
        assert!((b.buckets_ms[Bucket::TitleRecord as usize] - 6.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Translation as usize] - 3.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Descriptors as usize] - 2.4).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Barriers as usize] - 0.6).abs() < 1e-6);
        assert_eq!(b.recorders.len(), 8);
        assert!((b.recorders[0].total_ms - 10.0).abs() < 1e-6);
    }

    #[test]
    fn overlapping_record_and_serial_domains_still_sum_within_1pct() {
        // 44 ms frame: record_wall = 18 ms, serial_wall = 12 ms, overlap = 4 ms -> total_covered = 26 ms, unknown = 18 ms.
        let mut r = ThreadDelta { recorder_id: Some(0), lists_recorded: 12, ..Default::default() };
        r.exact[Bucket::TitleRecord as usize] = 10 * MS;
        r.exact[Bucket::Translation as usize] = 5 * MS;
        r.exact[Bucket::Descriptors as usize] = 3 * MS;
        let mut s = ThreadDelta::default();
        s.exact[Bucket::Submission as usize] = 10 * MS;
        s.exact[Bucket::PresentPacing as usize] = 2 * MS;

        let b = reconcile(
            WindowTicks {
                frames: 1,
                frame_wall: 44 * MS,
                total_covered: 26 * MS,
                record_covered: 18 * MS,
                serial_covered: 12 * MS,
            },
            &[r, s],
            8,
            FREQ,
        );
        assert_sums_within_1pct(&b);
        assert!((b.overlap_ms - 4.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Unknown as usize] - 18.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Submission as usize] - 10.0).abs() < 1e-6);
    }

    #[test]
    fn sampled_draws_subtract_extrapolated_credit_from_title_record_and_keep_exact_waits() {
        // Command list open for 10 ms total:
        // - 800 draws took 4 ms total (2 ms Translation, 2 ms Descriptors) -> 1-in-8 sampled sees 0.25 ms each = 0.5 ms.
        // - 1 exact PipelineWait of 1 ms happened inside a draw (NOT sampled -> NOT multiplied by 8!).
        // - TitleRecord raw exact accumulated: 10 - 0.5 - 1.0 = 8.5 ms.
        // After stride=8 extrapolation:
        // - Translation = 0.25 * 8 = 2.0 ms
        // - Descriptors = 0.25 * 8 = 2.0 ms
        // - PipelineWait = 1.0 ms (exact!)
        // - TitleRecord = 8.5 - 7 * 0.5 = 5.0 ms
        // Sum = 5 + 2 + 2 + 1 = 10.0 ms!
        let mut t = ThreadDelta { recorder_id: Some(0), lists_recorded: 1, ..Default::default() };
        t.exact[Bucket::TitleRecord as usize] = 85_000;
        t.exact[Bucket::PipelineWait as usize] = 10_000;
        t.sampled[Bucket::Translation as usize] = 2_500;
        t.sampled[Bucket::Descriptors as usize] = 2_500;
        t.sampled_in_open = 5_000;

        let b = reconcile(
            WindowTicks {
                frames: 1,
                frame_wall: 10 * MS,
                total_covered: 10 * MS,
                record_covered: 10 * MS,
                serial_covered: 0,
            },
            &[t],
            8,
            FREQ,
        );
        assert_sums_within_1pct(&b);
        assert!((b.buckets_ms[Bucket::TitleRecord as usize] - 5.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Translation as usize] - 2.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Descriptors as usize] - 2.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::PipelineWait as usize] - 1.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Unknown as usize] - 0.0).abs() < 1e-6);
    }

    #[test]
    fn edge_cases_zero_work_and_clock_skew_clamp_within_1pct() {
        // Completely idle frame: 100% unknown.
        let idle = reconcile(
            WindowTicks { frames: 10, frame_wall: 440 * MS, total_covered: 0, record_covered: 0, serial_covered: 0 },
            &[],
            8,
            FREQ,
        );
        assert_sums_within_1pct(&idle);
        assert!((idle.buckets_ms[Bucket::Unknown as usize] - 44.0).abs() < 1e-6);

        // Cross-core skew where covered slightly exceeds frame_wall: still sums to frame_ms.
        let mut s = ThreadDelta::default();
        s.exact[Bucket::Submission as usize] = 50 * MS;
        let skewed = reconcile(
            WindowTicks {
                frames: 1,
                frame_wall: 44 * MS,
                total_covered: 45 * MS,
                record_covered: 0,
                serial_covered: 45 * MS,
            },
            &[s],
            8,
            FREQ,
        );
        assert_sums_within_1pct(&skewed);
        assert!((skewed.buckets_ms[Bucket::Unknown as usize] - 0.0).abs() < 1e-6);
        assert!((skewed.buckets_ms[Bucket::Submission as usize] - 44.0).abs() < 1e-6);
    }

    #[test]
    fn active_span_tracks_overlapping_intervals_accurately() {
        let span = ActiveSpan::new();
        // Thread A: [100, 300], Thread B: [200, 500] -> union is [100, 500] = 400 ticks.
        span.enter(100);
        span.enter(200);
        span.exit(300);
        assert_eq!(span.covered_ticks.load(Relaxed), 0, "still active while B runs");
        span.exit(500);
        assert_eq!(span.covered_ticks.load(Relaxed), 400);
        // Separate interval [700, 850] -> +150 = 550.
        span.enter(700);
        assert_eq!(span.sample(800), 500, "mid-span sample flushes 100");
        span.exit(850);
        assert_eq!(span.sample(900), 550);
    }

    #[test]
    fn top3_overlay_string_fits_detailed_32_column_width() {
        let normal = format_top3_overlay([(Bucket::Unknown, 16.3), (Bucket::Submission, 8.6), (Bucket::TitleRecord, 6.2)]);
        assert_eq!(normal, "unk 16.3 · sub 8.6 · rec 6.2");
        assert!(normal.chars().count() <= 32);

        let huge = format_top3_overlay([(Bucket::Unknown, 1234.5), (Bucket::Submission, 234.6), (Bucket::PresentPacing, 123.4)]);
        assert!(huge.chars().count() <= 32, "too wide: {huge}");
    }

    /// Serializes the two tests that exercise the process-global QPC accumulators
    /// so `instrumentation_overhead_is_under_0_2_ms_per_frame` does not hold
    /// `TOTAL_SPAN` active during `live_qpc_multithreaded_accounting_sums_within_1pct`'s
    /// idle tail.
    static LIVE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn live_qpc_multithreaded_accounting_sums_within_1pct() {
        let _serial = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let start = capture_raw(qpc_now(), 0);
        std::thread::scope(|scope| {
            // 2 recording threads running concurrently with 1 submit thread.
            for _ in 0..2 {
                scope.spawn(|| {
                    let owner = list_opened(NO_SLOT);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    for _ in 0..32 {
                        let _d = enter_draw();
                        let _b = enter_descriptors();
                    }
                    {
                        let _bar = enter(Bucket::Barriers);
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    list_closed(owner);
                });
            }
            scope.spawn(|| {
                let _s = enter(Bucket::Submission);
                std::thread::sleep(std::time::Duration::from_millis(4));
                let _f = enter(Bucket::FenceWait);
                std::thread::sleep(std::time::Duration::from_millis(2));
            });
        });
        std::thread::sleep(std::time::Duration::from_millis(10));
        let end = capture_raw(qpc_now(), 1);
        let b = diff_snapshots(&start, &end).expect("non-empty window");
        assert_sums_within_1pct(&b);
        assert!(b.buckets_ms[Bucket::Unknown as usize] > 1.0, "idle tail should appear in unknown: {:?}", b.buckets_ms);
        assert!(b.buckets_ms[Bucket::Submission as usize] > 1.0, "submission measured: {:?}", b.buckets_ms);
        assert!(b.buckets_ms[Bucket::FenceWait as usize] > 0.5, "fence wait measured: {:?}", b.buckets_ms);
        let line = b.format_log_line("5s");
        assert!(line.contains("frame timeline (5s,"), "{line}");
        assert!(line.contains("rec_threads("), "{line}");
    }

    /// Measures real single-threaded instrumentation overhead for a heavy frame
    /// (10,000 draws + 500 barriers + 60 list resets/closes + 30 submits + 1 present)
    /// and verifies it stays well under 0.2 ms/frame.
    #[test]
    fn instrumentation_overhead_is_under_0_2_ms_per_frame() {
        let _serial = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Warm up TLS slot and QPC.
        let owner = list_opened(NO_SLOT);
        list_closed(owner);

        const FRAMES: u32 = 20;
        const LISTS: u32 = 60;
        const DRAWS_PER_LIST: u32 = 167; // ~10,020 draws/frame
        const BARRIERS_PER_LIST: u32 = 8; // ~480 barriers/frame
        const SUBMITS: u32 = 30;

        let t0 = qpc_now();
        for _ in 0..FRAMES {
            for _ in 0..LISTS {
                let owner = list_opened(NO_SLOT);
                for _ in 0..DRAWS_PER_LIST {
                    let _d = enter_draw();
                    let _b = enter_descriptors();
                }
                for _ in 0..BARRIERS_PER_LIST {
                    let _bar = enter(Bucket::Barriers);
                }
                list_closed(owner);
            }
            for _ in 0..SUBMITS {
                let _s = enter(Bucket::Submission);
            }
            let _p = enter(Bucket::PresentPacing);
        }
        let elapsed_ns = crate::frame::qpc_to_ns(qpc_now().saturating_sub(t0));
        let ms_per_frame = (elapsed_ns as f64 / 1e6) / f64::from(FRAMES);
        eprintln!("frametime instrumentation overhead (10k draws, 480 barriers, 60 lists, 30 submits): {ms_per_frame:.4} ms/frame");
        // In debug builds, Rust checks add extra overhead; in release/opt builds
        // this is well below 0.2 ms. Enforce < 0.2 ms in release/optimized runs
        // and a generous debug sanity bound (< 2.0 ms) under unoptimized debug.
        let limit = if cfg!(debug_assertions) { 2.0 } else { 0.2 };
        assert!(ms_per_frame < limit, "overhead {ms_per_frame:.4} ms/frame exceeded {limit} ms/frame");
    }
}
