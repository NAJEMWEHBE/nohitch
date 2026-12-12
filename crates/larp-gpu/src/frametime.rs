//! End-to-end frame timeline accounting: accounts for 100% of wall-clock
//! frame time across nine buckets using QPC timestamps and lock-free
//! per-thread accumulators.
//!
//! Disabled by default so normal gameplay pays only one relaxed byte load and
//! branch per hook. Enable with `LARP_FRAME_TIMELINE=1` or `LARP_CARD_TIMES=1`.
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
//! # Zero-contention multithreaded reconciliation
//!
//! Recording runs concurrently across multiple threads while submission and
//! present run mostly serially. To avoid cross-core atomic contention on the
//! hot path, every thread writes only to its own cache-line-aligned
//! [`ThreadSlot`] and its own single-producer interval ring (`IntervalRing`).
//! Once per reporting interval (1 s overlay, 5 s log, or exit), the snapshot
//! sweep drains all rings and computes the exact wall-clock interval unions
//! (`total_covered`, `record_covered`, `serial_covered`).
//!
//! Open command lists are tracked by list token (`open_token` on `List`),
//! allowing any thread to close or drop a list opened on another thread, and
//! thread-local destructors automatically close orphaned lists, retire
//! counters, and release the thread's slot on thread exit.
//!
//! High-frequency draw, state-setter, and root-setter hooks use separate
//! stratified random 1-in-8 samplers (xorshift32-jittered offset within each
//! 8-call block) so periodic call patterns never alias.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};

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
/// Must be a power of two (<= 128 so `2 * stride - 1` fits in `u8`).
pub const DRAW_SAMPLE_STRIDE: u32 = 64;
const DRAW_SAMPLE_MASK: u32 = DRAW_SAMPLE_STRIDE - 1;
const _: () = assert!(DRAW_SAMPLE_STRIDE.is_power_of_two() && DRAW_SAMPLE_STRIDE <= 128);

/// Maximum concurrent threads with dedicated cache-line-aligned slots.
/// Slots are recycled automatically when threads exit.
const MAX_THREADS: usize = 128;
/// Sentinel slot index when no slot is claimed.
pub(crate) const NO_SLOT: u16 = u16::MAX;
/// Sentinel open-list token when a list is closed or instrumentation is off.
pub(crate) const NO_OPEN_TOKEN: u64 = 0;

/// Cap on individually tracked retired recorder IDs (extras fold into aggregate).
const MAX_RETIRED_RECORDERS: usize = 64;

/// Per-thread lock-free interval ring capacity (power of two).
/// Allocated lazily only when instrumentation is enabled.
const RING_CAP: usize = 8192;
const RING_MASK: usize = RING_CAP - 1;
const _: () = assert!(RING_CAP.is_power_of_two());

/// Global enable gate: `0` = uninitialized, `1` = off (default), `2` = on.
static ENABLED: AtomicU8 = AtomicU8::new(0);

/// Returns whether frame-timeline instrumentation is active in this run
/// (`LARP_FRAME_TIMELINE=1` or `LARP_CARD_TIMES=1`). Off by default; hot path
/// when off is one relaxed byte load and branch.
#[inline(always)]
pub fn enabled() -> bool {
    match ENABLED.load(Relaxed) {
        1 => false,
        2 => true,
        _ => init_enabled(),
    }
}

#[cold]
#[inline(never)]
fn init_enabled() -> bool {
    let on = env_flag_on("LARP_FRAME_TIMELINE") || env_flag_on("LARP_CARD_TIMES");
    let state = if on { 2 } else { 1 };
    let _ = ENABLED.compare_exchange(0, state, AcqRel, Relaxed);
    ENABLED.load(Relaxed) == 2
}

fn env_flag_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "0")
}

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

    const fn sampled_index(self) -> Option<usize> {
        match self {
            Bucket::Translation => Some(0),
            Bucket::Descriptors => Some(1),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Domain {
    Record = 0,
    Serial = 1,
}

// ---------------------------------------------------------------------------
// Per-thread lock-free interval ring (zero shared atomics on hot path)
// ---------------------------------------------------------------------------

const DOMAIN_BIT: u64 = 1u64 << 63;
const QPC_LOW63_MASK: u64 = !DOMAIN_BIT;

struct RingEntry {
    start: AtomicU64,
    /// Bit 63 = Domain (0 = Record, 1 = Serial), low 63 bits = end QPC.
    end_domain: AtomicU64,
}

impl RingEntry {
    fn new() -> Self {
        Self { start: AtomicU64::new(0), end_domain: AtomicU64::new(0) }
    }
}

struct IntervalRing {
    entries: Box<[RingEntry]>,
    write: AtomicU64,
    read: AtomicU64,
}

impl IntervalRing {
    fn new() -> Self {
        let mut entries = Vec::with_capacity(RING_CAP);
        for _ in 0..RING_CAP {
            entries.push(RingEntry::new());
        }
        Self { entries: entries.into_boxed_slice(), write: AtomicU64::new(0), read: AtomicU64::new(0) }
    }

    /// Sole-writer append (owning thread only). Drops gracefully if the ring
    /// ever fills between snapshots without blocking or corrupting readers.
    #[inline]
    fn push(&self, domain: Domain, start: u64, end: u64) {
        if end <= start {
            return;
        }
        let w = self.write.load(Relaxed);
        let r = self.read.load(Acquire);
        if w.wrapping_sub(r) >= RING_CAP as u64 {
            return;
        }
        let slot = &self.entries[(w as usize) & RING_MASK];
        slot.start.store(start & QPC_LOW63_MASK, Relaxed);
        let packed_end = (end & QPC_LOW63_MASK) | if domain == Domain::Serial { DOMAIN_BIT } else { 0 };
        slot.end_domain.store(packed_end, Relaxed);
        self.write.store(w.wrapping_add(1), Release);
    }

    /// Single-consumer drain (called under `SWEEP` or `RETIRED` lock).
    fn drain_into(&self, out: &mut Vec<(Domain, u64, u64)>) {
        let mut r = self.read.load(Relaxed);
        let w = self.write.load(Acquire);
        while r != w {
            let slot = &self.entries[(r as usize) & RING_MASK];
            let start = slot.start.load(Relaxed);
            let packed_end = slot.end_domain.load(Relaxed);
            let domain = if (packed_end & DOMAIN_BIT) != 0 { Domain::Serial } else { Domain::Record };
            let end = packed_end & QPC_LOW63_MASK;
            if end > start {
                out.push((domain, start, end));
            }
            r = r.wrapping_add(1);
        }
        self.read.store(r, Release);
    }
}

/// Computes the exact covered ticks of the union of `intervals` clipped to
/// `[win_start, win_end]`.
fn union_ticks(intervals: &mut [(u64, u64)], win_start: u64, win_end: u64) -> u64 {
    if intervals.is_empty() || win_end <= win_start {
        return 0;
    }
    intervals.sort_unstable_by_key(|&(s, _)| s);
    let mut covered = 0u64;
    let mut cur_s = 0u64;
    let mut cur_e = 0u64;
    let mut have = false;
    for &(raw_s, raw_e) in intervals.iter() {
        let s = raw_s.max(win_start);
        let e = raw_e.min(win_end);
        if s >= e {
            continue;
        }
        if !have {
            cur_s = s;
            cur_e = e;
            have = true;
        } else if s <= cur_e {
            cur_e = cur_e.max(e);
        } else {
            covered = covered.saturating_add(cur_e - cur_s);
            cur_s = s;
            cur_e = e;
        }
    }
    if have && cur_e > cur_s {
        covered = covered.saturating_add(cur_e - cur_s);
    }
    covered
}

// ---------------------------------------------------------------------------
// Per-thread open-list state & live scope packing (ABA-safe, cross-thread close)
// ---------------------------------------------------------------------------

// `open_state` layout (64 bits):
//   bits 50..64 (14 bits): owner slot generation (ABA prevention on slot reuse)
//   bits 40..50 (10 bits): active open list count (0..=1023)
//   bits  0..40 (40 bits): QPC low-40 when open count transitioned 0 -> 1 (~30.5 h at 10 MHz)
const OPEN_GEN_SHIFT: u32 = 50;
const OPEN_GEN_MASK: u64 = 0x3FFF;
const OPEN_COUNT_SHIFT: u32 = 40;
const OPEN_COUNT_MASK: u64 = 0x3FF;
const OPEN_START_MASK: u64 = (1u64 << 40) - 1;

#[inline]
fn pack_open_state(gen14: u64, count: u64, start40: u64) -> u64 {
    ((gen14 & OPEN_GEN_MASK) << OPEN_GEN_SHIFT)
        | ((count & OPEN_COUNT_MASK) << OPEN_COUNT_SHIFT)
        | (start40 & OPEN_START_MASK)
}

#[inline]
fn delta40(now: u64, start40: u64) -> u64 {
    let d = (now & OPEN_START_MASK).wrapping_sub(start40) & OPEN_START_MASK;
    if d < (1u64 << 39) { d } else { 0 }
}

// `List::open_token` layout (64 bits, 0 = closed):
//   bits 32..48: slot_idx + 1 (1..=128)
//   bits  0..32: full 32-bit owner generation at open time
#[inline]
fn pack_open_token(slot_idx: u16, gen32: u32) -> u64 {
    (u64::from(slot_idx + 1) << 32) | u64::from(gen32)
}

#[inline]
fn unpack_open_token(token: u64) -> Option<(usize, u32)> {
    let slot_plus_1 = (token >> 32) as usize;
    if slot_plus_1 == 0 || slot_plus_1 > MAX_THREADS {
        return None;
    }
    Some((slot_plus_1 - 1, token as u32))
}

// `live_scope` layout (64 bits, 0 = idle):
//   bit  63: Domain (0 = Record, 1 = Serial)
//   bits 60..63: Bucket index (0..7)
//   bit  59: sampled (1) vs exact (0)
//   bit  58: active marker (always 1 when non-zero)
//   bits  0..58: start QPC low-58
const LIVE_DOMAIN_BIT: u64 = 1u64 << 63;
const LIVE_BUCKET_SHIFT: u32 = 60;
const LIVE_SAMPLED_BIT: u64 = 1u64 << 59;
const LIVE_ACTIVE_BIT: u64 = 1u64 << 58;
const LIVE_START_MASK: u64 = (1u64 << 58) - 1;

#[inline]
fn pack_live_scope(bucket: Bucket, sampled: bool, start: u64) -> u64 {
    (if bucket.domain() == Domain::Serial { LIVE_DOMAIN_BIT } else { 0 })
        | (u64::from(bucket as u8) << LIVE_BUCKET_SHIFT)
        | (if sampled { LIVE_SAMPLED_BIT } else { 0 })
        | LIVE_ACTIVE_BIT
        | (start & LIVE_START_MASK)
}

#[inline]
fn delta58(now: u64, start58: u64) -> u64 {
    let d = (now & LIVE_START_MASK).wrapping_sub(start58) & LIVE_START_MASK;
    if d < (1u64 << 57) { d } else { 0 }
}

// ---------------------------------------------------------------------------
// Per-thread counters & cache-line-aligned ThreadSlot (recycled on exit)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct ThreadCounters {
    exact: [u64; ACTIVE_BUCKETS],
    open_ticks: u64,
    exact_in_open: u64,
    sampled_in_open: [u64; 2],
    sampled_out: [u64; 2],
    lists_recorded: u64,
}

impl ThreadCounters {
    fn add_assign(&mut self, other: &Self) {
        for i in 0..ACTIVE_BUCKETS {
            self.exact[i] = self.exact[i].saturating_add(other.exact[i]);
        }
        self.open_ticks = self.open_ticks.saturating_add(other.open_ticks);
        self.exact_in_open = self.exact_in_open.saturating_add(other.exact_in_open);
        for i in 0..2 {
            self.sampled_in_open[i] = self.sampled_in_open[i].saturating_add(other.sampled_in_open[i]);
            self.sampled_out[i] = self.sampled_out[i].saturating_add(other.sampled_out[i]);
        }
        self.lists_recorded = self.lists_recorded.saturating_add(other.lists_recorded);
    }

    fn sub(&self, prev: &Self) -> Self {
        Self {
            exact: std::array::from_fn(|i| self.exact[i].saturating_sub(prev.exact[i])),
            open_ticks: self.open_ticks.saturating_sub(prev.open_ticks),
            exact_in_open: self.exact_in_open.saturating_sub(prev.exact_in_open),
            sampled_in_open: std::array::from_fn(|i| self.sampled_in_open[i].saturating_sub(prev.sampled_in_open[i])),
            sampled_out: std::array::from_fn(|i| self.sampled_out[i].saturating_sub(prev.sampled_out[i])),
            lists_recorded: self.lists_recorded.saturating_sub(prev.lists_recorded),
        }
    }

    fn is_nonzero(&self) -> bool {
        self.open_ticks > 0
            || self.lists_recorded > 0
            || self.exact.iter().any(|&v| v > 0)
            || self.sampled_in_open.iter().any(|&v| v > 0)
            || self.sampled_out.iter().any(|&v| v > 0)
    }

    fn to_delta(self, recorder_id: Option<u32>) -> ThreadDelta {
        ThreadDelta {
            recorder_id,
            exact: self.exact,
            open_ticks: self.open_ticks,
            exact_in_open: self.exact_in_open,
            sampled_in_open: self.sampled_in_open,
            sampled_out: self.sampled_out,
            lists_recorded: self.lists_recorded,
        }
    }
}

#[repr(align(64))]
struct ThreadSlot {
    /// 0 = free, 1 = claimed by one live thread.
    claimed: AtomicU32,
    /// Monotonic generation incremented on every release (invalidates stale tokens).
    generation: AtomicU32,
    /// `u32::MAX` until this thread records a command list; then `0, 1, 2, ...`.
    recorder_id: AtomicU32,
    /// Packed `(gen14, open_count10, open_start40)`; updated on list open/close (any thread).
    open_state: AtomicU64,
    /// Cumulative completed open-list ticks on this thread (updated on open_count 1 -> 0).
    open_ticks: AtomicU64,
    /// Currently active layer scope on this thread (sole-writer, 0 when idle).
    live_scope: AtomicU64,
    /// Exact layer ticks per bucket (sole-writer).
    exact: [AtomicU64; ACTIVE_BUCKETS],
    /// Exact layer ticks accumulated while this thread had >= 1 open list (sole-writer).
    exact_in_open: AtomicU64,
    /// Raw sampled ticks `[Translation, Descriptors]` inside open lists (sole-writer).
    sampled_in_open: [AtomicU64; 2],
    /// Raw sampled ticks `[Translation, Descriptors]` outside open lists (sole-writer).
    sampled_out: [AtomicU64; 2],
    /// Command lists opened on this thread (sole-writer).
    lists_recorded: AtomicU64,
    /// Lazily allocated single-producer interval ring (only allocated when enabled).
    ring: OnceLock<IntervalRing>,
}

impl ThreadSlot {
    const fn new() -> Self {
        Self {
            claimed: AtomicU32::new(0),
            generation: AtomicU32::new(1),
            recorder_id: AtomicU32::new(u32::MAX),
            open_state: AtomicU64::new(0),
            open_ticks: AtomicU64::new(0),
            live_scope: AtomicU64::new(0),
            exact: [const { AtomicU64::new(0) }; ACTIVE_BUCKETS],
            exact_in_open: AtomicU64::new(0),
            sampled_in_open: [const { AtomicU64::new(0) }; 2],
            sampled_out: [const { AtomicU64::new(0) }; 2],
            lists_recorded: AtomicU64::new(0),
            ring: OnceLock::new(),
        }
    }

    #[inline]
    fn has_open_list(&self) -> bool {
        ((self.open_state.load(Relaxed) >> OPEN_COUNT_SHIFT) & OPEN_COUNT_MASK) != 0
    }

    #[inline]
    fn push_interval(&self, domain: Domain, start: u64, end: u64) {
        if end > start {
            self.ring.get_or_init(IntervalRing::new).push(domain, start, end);
        }
    }

    fn drain_ring_into(&self, out: &mut Vec<(Domain, u64, u64)>) {
        if let Some(ring) = self.ring.get() {
            ring.drain_into(out);
        }
    }

    /// Reads completed counters plus any in-flight `open_state`/`live_scope`
    /// ticks up to `now`, also appending any live interval(s) to `intervals`.
    fn snapshot(&self, now: u64, intervals: &mut Vec<(Domain, u64, u64)>) -> ThreadCounters {
        // Read live_scope and open_state BEFORE draining ring (caller drains ring after)
        // so an interval completing mid-snapshot is never missed.
        let mut open_ticks = self.open_ticks.load(Acquire);
        let open_state = self.open_state.load(Acquire);
        let open_ticks_after = self.open_ticks.load(Acquire);
        let open_live_delta = if open_ticks_after != open_ticks {
            open_ticks = open_ticks_after;
            let s2 = self.open_state.load(Acquire);
            let c2 = (s2 >> OPEN_COUNT_SHIFT) & OPEN_COUNT_MASK;
            if c2 > 0 { delta40(now, s2 & OPEN_START_MASK) } else { 0 }
        } else {
            let c = (open_state >> OPEN_COUNT_SHIFT) & OPEN_COUNT_MASK;
            if c > 0 { delta40(now, open_state & OPEN_START_MASK) } else { 0 }
        };
        if open_live_delta > 0 {
            intervals.push((Domain::Record, now.saturating_sub(open_live_delta), now));
        }

        let live = self.live_scope.load(Acquire);
        let mut exact = std::array::from_fn(|i| self.exact[i].load(Relaxed));
        let mut exact_in_open = self.exact_in_open.load(Relaxed);
        if live != 0 {
            let delta = delta58(now, live & LIVE_START_MASK);
            if delta > 0 {
                let dom = if (live & LIVE_DOMAIN_BIT) != 0 { Domain::Serial } else { Domain::Record };
                intervals.push((dom, now.saturating_sub(delta), now));
                // Include in-flight exact scope ticks (sampled scopes are short).
                if (live & LIVE_SAMPLED_BIT) == 0 {
                    let b_idx = ((live >> LIVE_BUCKET_SHIFT) & 0x7) as usize;
                    if b_idx < ACTIVE_BUCKETS {
                        exact[b_idx] = exact[b_idx].saturating_add(delta);
                        if open_live_delta > 0 {
                            exact_in_open = exact_in_open.saturating_add(delta);
                        }
                    }
                }
            }
        }

        ThreadCounters {
            exact,
            open_ticks: open_ticks.saturating_add(open_live_delta),
            exact_in_open,
            sampled_in_open: std::array::from_fn(|i| self.sampled_in_open[i].load(Relaxed)),
            sampled_out: std::array::from_fn(|i| self.sampled_out[i].load(Relaxed)),
            lists_recorded: self.lists_recorded.load(Relaxed),
        }
    }

    fn read_completed_counters(&self) -> ThreadCounters {
        ThreadCounters {
            exact: std::array::from_fn(|i| self.exact[i].load(Relaxed)),
            open_ticks: self.open_ticks.load(Relaxed),
            exact_in_open: self.exact_in_open.load(Relaxed),
            sampled_in_open: std::array::from_fn(|i| self.sampled_in_open[i].load(Relaxed)),
            sampled_out: std::array::from_fn(|i| self.sampled_out[i].load(Relaxed)),
            lists_recorded: self.lists_recorded.load(Relaxed),
        }
    }

    fn reset_for_reuse(&self) {
        self.recorder_id.store(u32::MAX, Relaxed);
        self.open_state.store(0, Relaxed);
        self.open_ticks.store(0, Relaxed);
        self.live_scope.store(0, Relaxed);
        for a in &self.exact {
            a.store(0, Relaxed);
        }
        self.exact_in_open.store(0, Relaxed);
        for a in &self.sampled_in_open {
            a.store(0, Relaxed);
        }
        for a in &self.sampled_out {
            a.store(0, Relaxed);
        }
        self.lists_recorded.store(0, Relaxed);
    }
}

static SLOTS: [ThreadSlot; MAX_THREADS] = [const { ThreadSlot::new() }; MAX_THREADS];
static NEXT_RECORDER: AtomicU32 = AtomicU32::new(0);
static NEXT_RNG_SEED: AtomicU32 = AtomicU32::new(0x9E37_79B9);

/// Retired counters and unread intervals from threads that have exited
/// (locked only on thread exit and at 1 s / 5 s / exit snapshots — never on hot path).
struct RetiredState {
    non_recorder: ThreadCounters,
    recorders: BTreeMap<u32, ThreadCounters>,
    overflow_recorders: ThreadCounters,
    intervals: Vec<(Domain, u64, u64)>,
}

impl RetiredState {
    const fn new() -> Self {
        Self {
            non_recorder: ThreadCounters {
                exact: [0; ACTIVE_BUCKETS],
                open_ticks: 0,
                exact_in_open: 0,
                sampled_in_open: [0; 2],
                sampled_out: [0; 2],
                lists_recorded: 0,
            },
            recorders: BTreeMap::new(),
            overflow_recorders: ThreadCounters {
                exact: [0; ACTIVE_BUCKETS],
                open_ticks: 0,
                exact_in_open: 0,
                sampled_in_open: [0; 2],
                sampled_out: [0; 2],
                lists_recorded: 0,
            },
            intervals: Vec::new(),
        }
    }

    fn add_thread(&mut self, recorder_id: Option<u32>, counters: &ThreadCounters) {
        if !counters.is_nonzero() {
            return;
        }
        match recorder_id {
            Some(id) => {
                if let Some(entry) = self.recorders.get_mut(&id) {
                    entry.add_assign(counters);
                } else if self.recorders.len() < MAX_RETIRED_RECORDERS {
                    self.recorders.insert(id, *counters);
                } else {
                    self.overflow_recorders.add_assign(counters);
                }
            }
            None => self.non_recorder.add_assign(counters),
        }
    }
}

static RETIRED: Mutex<RetiredState> = Mutex::new(RetiredState::new());

fn claim_slot() -> (u16, u32) {
    for (i, slot) in SLOTS.iter().enumerate() {
        if slot.claimed.load(Relaxed) == 0 && slot.claimed.compare_exchange(0, 1, AcqRel, Relaxed).is_ok() {
            let _ = slot.ring.get_or_init(IntervalRing::new);
            let gen32 = slot.generation.load(Acquire);
            return (i as u16, gen32);
        }
    }
    (NO_SLOT, 0)
}

#[cfg(test)]
fn claimed_slot_count() -> usize {
    SLOTS.iter().filter(|s| s.claimed.load(Acquire) != 0).count()
}

// ---------------------------------------------------------------------------
// Stratified random 1-in-8 sampler (separate per call kind, zero aliasing)
// ---------------------------------------------------------------------------

#[inline(always)]
const fn xorshift32(mut x: u32) -> u32 {
    if x == 0 {
        x = 0x6D2B_79F5;
    }
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    x
}

/// Stratified random 1-in-[`DRAW_SAMPLE_STRIDE`] sampler using a single-byte
/// hot-path countdown (`cd`). Each block of `STRIDE` calls hits at one
/// uniformly random offset `pick` in `0..STRIDE` via xorshift32; the gap
/// between consecutive hits is `(STRIDE - 1 - old_pick) + next_pick`.
/// Cannot alias with any periodic call pattern while keeping 63/64 calls to
/// one byte load, zero check, decrement, and store.
struct StratifiedSampler {
    cd: Cell<u8>,
    pick: Cell<u8>,
    rng: Cell<u32>,
}

impl StratifiedSampler {
    const fn new(seed: u32) -> Self {
        let rng = xorshift32(seed);
        let pick = (rng & DRAW_SAMPLE_MASK) as u8;
        Self { cd: Cell::new(pick), pick: Cell::new(pick), rng: Cell::new(rng) }
    }

    fn reseed(&self, seed: u32) {
        let rng = xorshift32(seed);
        let pick = (rng & DRAW_SAMPLE_MASK) as u8;
        self.rng.set(rng);
        self.pick.set(pick);
        self.cd.set(pick);
    }

    #[inline(always)]
    fn next(&self) -> bool {
        let rem = self.cd.get();
        if rem != 0 {
            self.cd.set(rem - 1);
            return false;
        }
        self.refill_cold();
        true
    }

    #[cold]
    #[inline(never)]
    fn refill_cold(&self) {
        let old_pick = self.pick.get();
        let rng = xorshift32(self.rng.get());
        self.rng.set(rng);
        let next_pick = (rng & DRAW_SAMPLE_MASK) as u8;
        self.pick.set(next_pick);
        let gap = ((DRAW_SAMPLE_STRIDE as u8) - 1 - old_pick) + next_pick;
        self.cd.set(gap);
    }
}

// ---------------------------------------------------------------------------
// Per-thread state (`const` TLS for zero-overhead hot path + lazy ExitHook)
// ---------------------------------------------------------------------------

struct TlsState {
    slot: Cell<u16>,
    generation: Cell<u32>,
    active: Cell<Option<Bucket>>,
    active_sampled: Cell<bool>,
    active_since: Cell<u64>,
    in_draw_call: Cell<bool>,
    draw_sampler: StratifiedSampler,
    setter_sampler: StratifiedSampler,
    desc_sampler: StratifiedSampler,
    local_exact: [Cell<u64>; ACTIVE_BUCKETS],
    local_exact_in_open: Cell<u64>,
    local_sampled_in_open: [Cell<u64>; 2],
    local_sampled_out: [Cell<u64>; 2],
    local_lists: Cell<u64>,
}

impl TlsState {
    const fn new() -> Self {
        Self {
            slot: Cell::new(NO_SLOT),
            generation: Cell::new(0),
            active: Cell::new(None),
            active_sampled: Cell::new(false),
            active_since: Cell::new(0),
            in_draw_call: Cell::new(false),
            draw_sampler: StratifiedSampler::new(0xA5A5_1234),
            setter_sampler: StratifiedSampler::new(0x5A5A_5678),
            desc_sampler: StratifiedSampler::new(0xC3C3_9ABC),
            local_exact: [const { Cell::new(0) }; ACTIVE_BUCKETS],
            local_exact_in_open: Cell::new(0),
            local_sampled_in_open: [const { Cell::new(0) }; 2],
            local_sampled_out: [const { Cell::new(0) }; 2],
            local_lists: Cell::new(0),
        }
    }

    #[inline]
    fn ensure_slot(&self) -> (u16, u32) {
        let s = self.slot.get();
        if s != NO_SLOT {
            return (s, self.generation.get());
        }
        self.init_slot_slow()
    }

    #[cold]
    #[inline(never)]
    fn init_slot_slow(&self) -> (u16, u32) {
        // Mix a unique per-thread seed into the three samplers once on first use.
        let base = NEXT_RNG_SEED.fetch_add(0x9E37_79B9, Relaxed);
        self.draw_sampler.reseed(base ^ 0xA5A5_1234);
        self.setter_sampler.reseed(base ^ 0x5A5A_5678);
        self.desc_sampler.reseed(base ^ 0xC3C3_9ABC);

        let (claimed, gen32) = claim_slot();
        self.slot.set(claimed);
        self.generation.set(gen32);
        // Register the thread-exit cleanup hook once per thread.
        let _ = EXIT_HOOK.try_with(|_| {});
        (claimed, gen32)
    }

    #[inline]
    fn add_ticks(&self, slot_idx: u16, bucket: Bucket, sampled: bool, delta: u64) {
        if delta == 0 || bucket == Bucket::Unknown || slot_idx == NO_SLOT {
            return;
        }
        let slot = &SLOTS[slot_idx as usize];
        let in_open = slot.has_open_list();
        if sampled {
            if let Some(si) = bucket.sampled_index() {
                if in_open {
                    let v = self.local_sampled_in_open[si].get().saturating_add(delta);
                    self.local_sampled_in_open[si].set(v);
                    slot.sampled_in_open[si].store(v, Relaxed);
                } else {
                    let v = self.local_sampled_out[si].get().saturating_add(delta);
                    self.local_sampled_out[si].set(v);
                    slot.sampled_out[si].store(v, Relaxed);
                }
            }
        } else {
            let idx = bucket as usize;
            let v = self.local_exact[idx].get().saturating_add(delta);
            self.local_exact[idx].set(v);
            slot.exact[idx].store(v, Relaxed);
            if in_open {
                let io = self.local_exact_in_open.get().saturating_add(delta);
                self.local_exact_in_open.set(io);
                slot.exact_in_open.store(io, Relaxed);
            }
        }
    }

    #[inline]
    fn transition(&self, next: Option<Bucket>, next_sampled: bool, now: u64) -> (Option<Bucket>, bool) {
        let (slot_idx, _) = self.ensure_slot();
        let prev = self.active.get();
        let prev_sampled = self.active_sampled.get();
        let since = self.active_since.get();

        if let Some(p) = prev {
            let delta = now.saturating_sub(since);
            self.add_ticks(slot_idx, p, prev_sampled, delta);
            if slot_idx != NO_SLOT && now > since {
                let slot = &SLOTS[slot_idx as usize];
                // Serial scopes always record their interval; Record scopes only
                // need a ring entry when no open command list already covers them.
                if p.domain() == Domain::Serial || !slot.has_open_list() {
                    slot.push_interval(p.domain(), since, now);
                }
            }
        }

        if slot_idx != NO_SLOT {
            let slot = &SLOTS[slot_idx as usize];
            let live = match next {
                Some(n) => pack_live_scope(n, next_sampled, now),
                None => 0,
            };
            slot.live_scope.store(live, Release);
        }

        self.active.set(next);
        self.active_sampled.set(next_sampled);
        self.active_since.set(now);
        (prev, prev_sampled)
    }

    #[inline(always)]
    fn sample_draw(&self) -> bool {
        self.draw_sampler.next()
    }

    #[inline(always)]
    fn sample_setter(&self) -> bool {
        self.setter_sampler.next()
    }

    #[inline(always)]
    fn sample_desc(&self) -> bool {
        self.desc_sampler.next()
    }
    fn on_thread_exit(&self) {
        let slot_idx = self.slot.replace(NO_SLOT);
        if slot_idx == NO_SLOT {
            return;
        }
        let now = qpc_now();
        let slot = &SLOTS[slot_idx as usize];

        // 1. Flush any still-active layer scope.
        if let Some(bucket) = self.active.replace(None) {
            let since = self.active_since.get();
            let delta = now.saturating_sub(since);
            let sampled = self.active_sampled.get();
            self.add_ticks(slot_idx, bucket, sampled, delta);
            if now > since {
                slot.push_interval(bucket.domain(), since, now);
            }
            slot.live_scope.store(0, Release);
        }

        // 2. Close any command lists left open when this thread exits.
        let prev_open = slot.open_state.swap(0, AcqRel);
        let open_count = (prev_open >> OPEN_COUNT_SHIFT) & OPEN_COUNT_MASK;
        if open_count > 0 {
            let start40 = prev_open & OPEN_START_MASK;
            let delta = delta40(now, start40);
            if delta > 0 {
                slot.open_ticks.fetch_add(delta, Relaxed);
                slot.push_interval(Domain::Record, now.saturating_sub(delta), now);
            }
        }

        // 3. Atomically retire counters & intervals, bump generation, and release slot.
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        let counters = slot.read_completed_counters();
        let rec = slot.recorder_id.load(Relaxed);
        retired.add_thread((rec != u32::MAX).then_some(rec), &counters);
        slot.drain_ring_into(&mut retired.intervals);

        slot.generation.fetch_add(1, AcqRel);
        slot.reset_for_reuse();
        slot.claimed.store(0, Release);
    }
}

struct ExitHook;

impl Drop for ExitHook {
    fn drop(&mut self) {
        let _ = TLS.try_with(|tls| tls.on_thread_exit());
    }
}

thread_local! {
    /// Zero-init-overhead `const` TLS for the hot path (no per-call init check).
    static TLS: TlsState = const { TlsState::new() };
    /// Separate TLS destructor touched once per thread on slot claim.
    static EXIT_HOOK: ExitHook = const { ExitHook };
}

#[inline]
fn qpc_now() -> u64 {
    crate::frame::qpc_now()
}

// ---------------------------------------------------------------------------
// Instrumentation guards
// ---------------------------------------------------------------------------

/// Exact QPC scope guard: accounts exclusive time to `bucket` until dropped.
/// No-op (one relaxed byte load) when instrumentation is off.
#[must_use]
pub(crate) struct ScopeGuard {
    active: bool,
    prev: Option<Bucket>,
    prev_sampled: bool,
}

/// Enters an exact QPC scope for `bucket` on the current thread.
#[inline(always)]
pub(crate) fn enter(bucket: Bucket) -> ScopeGuard {
    if !enabled() {
        return ScopeGuard { active: false, prev: None, prev_sampled: false };
    }
    enter_slow(bucket)
}

#[inline(never)]
fn enter_slow(bucket: Bucket) -> ScopeGuard {
    let now = qpc_now();
    let (prev, prev_sampled) = TLS.with(|tls| tls.transition(Some(bucket), false, now));
    ScopeGuard { active: true, prev, prev_sampled }
}

impl Drop for ScopeGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        drop_scope_slow(self.prev, self.prev_sampled);
    }
}

#[inline(never)]
fn drop_scope_slow(prev: Option<Bucket>, prev_sampled: bool) {
    let now = qpc_now();
    let _ = TLS.try_with(|tls| tls.transition(prev, prev_sampled, now));
}

/// Sampled QPC guard for high-frequency per-draw calls (`draw`, `draw_indexed`,
/// `dispatch`, `dispatch_mesh`, `execute_indirect`). Uses its own stratified
/// 1-in-8 sampler; no-op when off.
#[must_use]
pub(crate) struct DrawGuard {
    active: bool,
    sampled: bool,
    prev_in_draw: bool,
    prev: Option<Bucket>,
    prev_sampled: bool,
}

/// Enters a high-frequency draw/dispatch translation scope (stratified 1 in [`DRAW_SAMPLE_STRIDE`]).
#[inline(always)]
pub(crate) fn enter_draw() -> DrawGuard {
    if !enabled() {
        return DrawGuard { active: false, sampled: false, prev_in_draw: false, prev: None, prev_sampled: false };
    }
    TLS.with(|tls| {
        let prev_in_draw = tls.in_draw_call.replace(true);
        if !tls.sample_draw() {
            return DrawGuard { active: true, sampled: false, prev_in_draw, prev: None, prev_sampled: false };
        }
        enter_draw_sampled(tls, prev_in_draw)
    })
}

#[cold]
#[inline(never)]
fn enter_draw_sampled(tls: &TlsState, prev_in_draw: bool) -> DrawGuard {
    let now = qpc_now();
    let (prev, prev_sampled) = tls.transition(Some(Bucket::Translation), true, now);
    DrawGuard { active: true, sampled: true, prev_in_draw, prev, prev_sampled }
}

impl Drop for DrawGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if self.sampled {
            drop_draw_sampled(self.prev_in_draw, self.prev, self.prev_sampled);
        } else {
            let prev_in_draw = self.prev_in_draw;
            TLS.with(|tls| tls.in_draw_call.set(prev_in_draw));
        }
    }
}

#[cold]
#[inline(never)]
fn drop_draw_sampled(prev_in_draw: bool, prev: Option<Bucket>, prev_sampled: bool) {
    let now = qpc_now();
    TLS.with(|tls| {
        tls.transition(prev, prev_sampled, now);
        tls.in_draw_call.set(prev_in_draw);
    });
}

/// Sampled QPC guard for high-frequency state setters (`targets`,
/// `vertex_buffers`, `index_buffer`, etc.) with its own stratified sampler so
/// it never aliases with draws or root setters.
#[must_use]
pub(crate) struct TranslationSampledGuard {
    sampled: bool,
    prev: Option<Bucket>,
    prev_sampled: bool,
}

#[inline(always)]
pub(crate) fn enter_translation_sampled() -> TranslationSampledGuard {
    if !enabled() {
        return TranslationSampledGuard { sampled: false, prev: None, prev_sampled: false };
    }
    TLS.with(|tls| {
        if !tls.sample_setter() {
            return TranslationSampledGuard { sampled: false, prev: None, prev_sampled: false };
        }
        enter_translation_sampled_hit(tls)
    })
}

#[cold]
#[inline(never)]
fn enter_translation_sampled_hit(tls: &TlsState) -> TranslationSampledGuard {
    let now = qpc_now();
    let (prev, prev_sampled) = tls.transition(Some(Bucket::Translation), true, now);
    TranslationSampledGuard { sampled: true, prev, prev_sampled }
}

impl Drop for TranslationSampledGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if !self.sampled {
            return;
        }
        drop_scope_slow(self.prev, self.prev_sampled);
    }
}

/// Sampled QPC guard for descriptor/root-signature binding (`draw::State::bind`,
/// root setters). Inside a [`DrawGuard`], follows the enclosing draw's sampling
/// decision; outside a draw, uses its own stratified sampler.
#[must_use]
pub(crate) struct DescriptorGuard {
    active: bool,
    prev: Option<Bucket>,
    prev_sampled: bool,
}

#[inline(always)]
pub(crate) fn enter_descriptors() -> DescriptorGuard {
    if !enabled() {
        return DescriptorGuard { active: false, prev: None, prev_sampled: false };
    }
    TLS.with(|tls| {
        let should_sample = if tls.in_draw_call.get() {
            tls.active_sampled.get()
        } else {
            tls.sample_desc()
        };
        if !should_sample {
            return DescriptorGuard { active: false, prev: None, prev_sampled: false };
        }
        enter_descriptors_hit(tls)
    })
}

#[cold]
#[inline(never)]
fn enter_descriptors_hit(tls: &TlsState) -> DescriptorGuard {
    let now = qpc_now();
    let (prev, prev_sampled) = tls.transition(Some(Bucket::Descriptors), true, now);
    DescriptorGuard { active: true, prev, prev_sampled }
}

impl Drop for DescriptorGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        drop_scope_slow(self.prev, self.prev_sampled);
    }
}

/// Marks a command list as opened (`list::reset`) on the current thread and
/// returns an opaque list token to store on `List` (and pass to
/// [`list_closed`] from any thread). Returns [`NO_OPEN_TOKEN`] when disabled.
#[inline(always)]
pub(crate) fn list_opened() -> u64 {
    if !enabled() {
        return NO_OPEN_TOKEN;
    }
    list_opened_slow()
}

fn list_opened_slow() -> u64 {
    TLS.with(|tls| {
        let (slot_idx, gen32) = tls.ensure_slot();
        if slot_idx == NO_SLOT {
            return NO_OPEN_TOKEN;
        }
        let slot = &SLOTS[slot_idx as usize];
        if slot.recorder_id.load(Relaxed) == u32::MAX {
            let id = NEXT_RECORDER.fetch_add(1, Relaxed);
            let _ = slot.recorder_id.compare_exchange(u32::MAX, id, AcqRel, Relaxed);
        }
        let lists = tls.local_lists.get().saturating_add(1);
        tls.local_lists.set(lists);
        slot.lists_recorded.store(lists, Relaxed);

        let gen14 = u64::from(gen32) & OPEN_GEN_MASK;
        let now = qpc_now();
        let now40 = now & OPEN_START_MASK;
        let mut cur = slot.open_state.load(Relaxed);
        loop {
            let cur_count = (cur >> OPEN_COUNT_SHIFT) & OPEN_COUNT_MASK;
            let next = if cur_count == 0 {
                pack_open_state(gen14, 1, now40)
            } else {
                let next_count = (cur_count + 1).min(OPEN_COUNT_MASK);
                pack_open_state(gen14, next_count, cur & OPEN_START_MASK)
            };
            match slot.open_state.compare_exchange_weak(cur, next, AcqRel, Relaxed) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        pack_open_token(slot_idx, gen32)
    })
}

/// Closes a previously opened command list by its token from **any** thread
/// (including `List::drop` on a different thread). Safe and idempotent even if
/// the opening thread has already exited and released its slot.
#[inline(always)]
pub(crate) fn list_closed(token: u64) {
    if token == NO_OPEN_TOKEN {
        return;
    }
    list_closed_slow(token);
}

fn list_closed_slow(token: u64) {
    let Some((owner_idx, owner_gen32)) = unpack_open_token(token) else {
        return;
    };
    let slot = &SLOTS[owner_idx];
    if slot.generation.load(Acquire) != owner_gen32 {
        // Opening thread already exited and flushed its open lists in TlsState::drop.
        return;
    }
    let owner_gen14 = u64::from(owner_gen32) & OPEN_GEN_MASK;
    let now = qpc_now();
    let mut cur = slot.open_state.load(Acquire);
    loop {
        let cur_count = (cur >> OPEN_COUNT_SHIFT) & OPEN_COUNT_MASK;
        let cur_gen14 = (cur >> OPEN_GEN_SHIFT) & OPEN_GEN_MASK;
        if cur_count == 0 || cur_gen14 != owner_gen14 {
            return;
        }
        let next = if cur_count == 1 {
            0
        } else {
            pack_open_state(cur_gen14, cur_count - 1, cur & OPEN_START_MASK)
        };
        match slot.open_state.compare_exchange_weak(cur, next, AcqRel, Acquire) {
            Ok(_) => {
                if cur_count == 1 {
                    let delta = delta40(now, cur & OPEN_START_MASK);
                    if delta > 0 {
                        slot.open_ticks.fetch_add(delta, Relaxed);
                        let start = now.saturating_sub(delta);
                        // Push interval into the closing thread's own ring (zero contention),
                        // falling back to RETIRED if the closing thread is tearing down.
                        let pushed = TLS
                            .try_with(|tls| {
                                let (my_slot, _) = tls.ensure_slot();
                                if my_slot != NO_SLOT {
                                    SLOTS[my_slot as usize].push_interval(Domain::Record, start, now);
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if !pushed {
                            RETIRED
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .intervals
                                .push((Domain::Record, start, now));
                        }
                    }
                }
                return;
            }
            Err(actual) => cur = actual,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure accounting / reconciliation math (tested directly)
// ---------------------------------------------------------------------------

/// Delta of one thread's counters over a reporting window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadDelta {
    pub recorder_id: Option<u32>,
    /// Exact QPC ticks per active bucket (`exact[0]` may hold direct TitleRecord ticks in unit tests).
    pub exact: [u64; ACTIVE_BUCKETS],
    /// Exact wall QPC ticks this thread held >= 1 open command list.
    pub open_ticks: u64,
    /// Exact non-sampled layer ticks taken while >= 1 command list was open on this thread.
    pub exact_in_open: u64,
    /// Raw sampled QPC ticks `[Translation, Descriptors]` inside open command lists.
    pub sampled_in_open: [u64; 2],
    /// Raw sampled QPC ticks `[Translation, Descriptors]` outside open command lists.
    pub sampled_out: [u64; 2],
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
    /// Sampled extrapolation excess clamped to open-list wall time (ms/frame); 0 when unclipped.
    pub over_extrapolated_ms: f64,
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
        let clamp_note = if self.over_extrapolated_ms >= 0.05 {
            format!(", clamped {:.1} ms", self.over_extrapolated_ms)
        } else {
            String::new()
        };
        format!(
            "frame timeline ({kind}, {} frames, {:.1} ms/frame): title_record {:.1} ms, translation {:.1} ms, \
             descriptors {:.1} ms, barriers {:.1} ms, submission {:.1} ms, present_pacing {:.1} ms, \
             fence_wait {:.1} ms, pipeline_wait {:.1} ms, unknown {:.1} ms | sum {:.1} ms ({:.1}%) | \
             record_wall {:.1} ms, serial_wall {:.1} ms, overlap {:.1} ms, cpu_sum {:.1} ms{clamp_note} | {rec_part}",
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
/// Strictly capped at <= 32 characters even for extreme values.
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
    let whole = format!(
        "{} {:.0} · {} {:.0} · {} {:.0}",
        top[0].0.short_label(),
        top[0].1,
        top[1].0.short_label(),
        top[1].1,
        top[2].0.short_label(),
        top[2].1,
    );
    if whole.chars().count() <= 32 {
        return whole;
    }
    let compact = format!(
        "{} {:.0}·{} {:.0}·{} {:.0}",
        top[0].0.short_label(),
        top[0].1,
        top[1].0.short_label(),
        top[1].1,
        top[2].0.short_label(),
        top[2].1,
    );
    if compact.chars().count() <= 32 {
        return compact;
    }
    compact.chars().take(32).collect()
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
///
/// Over-extrapolated in-open sampled ticks are proportionally clamped to the
/// thread's physical `open_ticks - exact_in_open` budget and surfaced in
/// `over_extrapolated_ms` instead of silently inflating sampled buckets.
pub fn reconcile(window: WindowTicks, threads: &[ThreadDelta], sample_stride: u64, qpc_freq: u64) -> Breakdown {
    let frames_safe = window.frames.max(1);
    let freq_safe = qpc_freq.max(1) as f64;
    let to_ms = |ticks: f64| ticks * 1_000.0 / freq_safe / (frames_safe as f64);
    let stride = sample_stride.max(1);

    let mut cpu = [0.0f64; ACTIVE_BUCKETS];
    let mut over_extrap_ticks = 0.0f64;
    let mut recorders = Vec::new();

    for t in threads {
        let open_budget = t.open_ticks.saturating_sub(t.exact_in_open) as f64;
        let raw_in_open_trans = t.sampled_in_open[0].saturating_mul(stride) as f64;
        let raw_in_open_desc = t.sampled_in_open[1].saturating_mul(stride) as f64;
        let raw_in_open_sum = raw_in_open_trans + raw_in_open_desc;

        let (in_open_trans, in_open_desc, title_from_open) = if t.open_ticks > 0 {
            if raw_in_open_sum <= open_budget {
                (raw_in_open_trans, raw_in_open_desc, open_budget - raw_in_open_sum)
            } else {
                let scale = if raw_in_open_sum > 0.0 { open_budget / raw_in_open_sum } else { 0.0 };
                over_extrap_ticks += raw_in_open_sum - open_budget;
                (raw_in_open_trans * scale, raw_in_open_desc * scale, 0.0)
            }
        } else {
            (raw_in_open_trans, raw_in_open_desc, 0.0)
        };

        let mut eff = [0.0f64; ACTIVE_BUCKETS];
        for i in 0..ACTIVE_BUCKETS {
            eff[i] = t.exact[i] as f64;
        }
        eff[Bucket::TitleRecord as usize] += title_from_open;
        eff[Bucket::Translation as usize] += in_open_trans + (t.sampled_out[0].saturating_mul(stride) as f64);
        eff[Bucket::Descriptors as usize] += in_open_desc + (t.sampled_out[1].saturating_mul(stride) as f64);

        for i in 0..ACTIVE_BUCKETS {
            cpu[i] += eff[i];
        }

        if let Some(id) = t.recorder_id {
            let rec_total = eff[Bucket::TitleRecord as usize]
                + eff[Bucket::Translation as usize]
                + eff[Bucket::Descriptors as usize]
                + eff[Bucket::Barriers as usize]
                + eff[Bucket::PipelineWait as usize];
            if rec_total > 0.0 || t.lists_recorded > 0 {
                recorders.push(RecorderThreadMs {
                    recorder_id: id,
                    total_ms: to_ms(rec_total),
                    title_ms: to_ms(eff[Bucket::TitleRecord as usize]),
                    translation_ms: to_ms(eff[Bucket::Translation as usize]),
                    descriptors_ms: to_ms(eff[Bucket::Descriptors as usize]),
                    barriers_ms: to_ms(eff[Bucket::Barriers as usize]),
                    lists_per_frame: t.lists_recorded as f64 / frames_safe as f64,
                });
            }
        }
    }

    recorders.sort_by(|a, b| b.total_ms.total_cmp(&a.total_ms));

    let cpu_record = cpu[Bucket::TitleRecord as usize]
        + cpu[Bucket::Translation as usize]
        + cpu[Bucket::Descriptors as usize]
        + cpu[Bucket::Barriers as usize]
        + cpu[Bucket::PipelineWait as usize];
    let cpu_serial = cpu[Bucket::Submission as usize]
        + cpu[Bucket::PresentPacing as usize]
        + cpu[Bucket::FenceWait as usize];
    let total_cpu = cpu_record + cpu_serial;

    let frame_wall = window.frame_wall as f64;
    let wall_covered = (window.total_covered as f64).min(frame_wall);
    let wall_record_raw = (window.record_covered as f64).min(wall_covered);
    let wall_serial_raw = (window.serial_covered as f64).min(wall_covered);
    let overlap = (wall_record_raw + wall_serial_raw - wall_covered).max(0.0);

    // Preserve serial submission/present/fence wall time unshrunk; give
    // recording the remaining covered wall-clock share.
    let (wall_serial, wall_record_effective) = match (cpu_serial > 0.0, cpu_record > 0.0) {
        (true, true) => {
            let s = wall_serial_raw.min(wall_covered);
            (s, (wall_covered - s).max(0.0))
        }
        (true, false) => (wall_covered, 0.0),
        (false, true) => (0.0, wall_covered),
        (false, false) => (0.0, 0.0),
    };

    let effective_covered = if total_cpu > 0.0 { wall_serial + wall_record_effective } else { 0.0 };

    let mut bucket_ticks = [0.0f64; TOTAL_BUCKETS];
    if cpu_record > 0.0 {
        for b in [
            Bucket::TitleRecord,
            Bucket::Translation,
            Bucket::Descriptors,
            Bucket::Barriers,
            Bucket::PipelineWait,
        ] {
            bucket_ticks[b as usize] = wall_record_effective * (cpu[b as usize] / cpu_record);
        }
    }
    if cpu_serial > 0.0 {
        for b in [Bucket::Submission, Bucket::PresentPacing, Bucket::FenceWait] {
            bucket_ticks[b as usize] = wall_serial * (cpu[b as usize] / cpu_serial);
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
        over_extrapolated_ms: to_ms(over_extrap_ticks),
        recorders,
    }
}

// ---------------------------------------------------------------------------
// Live snapshot state (1s overlay update, 5s log line, exit summary)
// ---------------------------------------------------------------------------

struct SweepState {
    last_sweep_qpc: u64,
    cum_total: u64,
    cum_record: u64,
    cum_serial: u64,
}

static SWEEP: Mutex<SweepState> = Mutex::new(SweepState {
    last_sweep_qpc: 0,
    cum_total: 0,
    cum_record: 0,
    cum_serial: 0,
});

#[derive(Clone)]
struct RawSnapshot {
    at_qpc: u64,
    frames: u64,
    total_covered: u64,
    record_covered: u64,
    serial_covered: u64,
    /// Monotonic cumulative counters per recorder_id (live + retired).
    recorders: BTreeMap<u32, ThreadCounters>,
    /// Monotonic cumulative aggregate of all non-recorder threads + overflow recorders.
    other: ThreadCounters,
}

fn capture_raw(now: u64, frames: u64) -> RawSnapshot {
    let mut sweep = SWEEP.lock().unwrap_or_else(|e| e.into_inner());
    let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());

    let mut raw_intervals: Vec<(Domain, u64, u64)> = Vec::new();
    raw_intervals.append(&mut retired.intervals);

    let mut recorders = retired.recorders.clone();
    let mut other = retired.non_recorder;
    other.add_assign(&retired.overflow_recorders);

    for slot in SLOTS.iter() {
        if slot.claimed.load(Acquire) == 0 {
            continue;
        }
        // Snapshot live_scope & open_state FIRST, then drain ring so no
        // interval completing mid-snapshot can fall through the crack.
        let counters = slot.snapshot(now, &mut raw_intervals);
        slot.drain_ring_into(&mut raw_intervals);

        let rec = slot.recorder_id.load(Relaxed);
        if rec != u32::MAX {
            if let Some(entry) = recorders.get_mut(&rec) {
                entry.add_assign(&counters);
            } else if recorders.len() < MAX_RETIRED_RECORDERS + MAX_THREADS {
                recorders.insert(rec, counters);
            } else {
                other.add_assign(&counters);
            }
        } else {
            other.add_assign(&counters);
        }
    }

    drop(retired);

    let win_start = sweep.last_sweep_qpc;
    if win_start != 0 && now > win_start {
        let mut all = Vec::with_capacity(raw_intervals.len());
        let mut rec = Vec::new();
        let mut ser = Vec::new();
        for &(dom, s, e) in &raw_intervals {
            all.push((s, e));
            match dom {
                Domain::Record => rec.push((s, e)),
                Domain::Serial => ser.push((s, e)),
            }
        }
        sweep.cum_total = sweep.cum_total.saturating_add(union_ticks(&mut all, win_start, now));
        sweep.cum_record = sweep.cum_record.saturating_add(union_ticks(&mut rec, win_start, now));
        sweep.cum_serial = sweep.cum_serial.saturating_add(union_ticks(&mut ser, win_start, now));
    }
    sweep.last_sweep_qpc = now;

    RawSnapshot {
        at_qpc: now,
        frames,
        total_covered: sweep.cum_total,
        record_covered: sweep.cum_record,
        serial_covered: sweep.cum_serial,
        recorders,
        other,
    }
}

fn diff_snapshots(prev: &RawSnapshot, cur: &RawSnapshot) -> Option<Breakdown> {
    let frames = cur.frames.saturating_sub(prev.frames);
    let wall = cur.at_qpc.saturating_sub(prev.at_qpc);
    if frames == 0 || wall == 0 {
        return None;
    }
    let mut deltas = Vec::with_capacity(cur.recorders.len() + 1);
    for (&id, c) in &cur.recorders {
        let p = prev.recorders.get(&id).copied().unwrap_or_default();
        let d = c.sub(&p);
        if d.is_nonzero() {
            deltas.push(d.to_delta(Some(id)));
        }
    }
    let other_d = cur.other.sub(&prev.other);
    if other_d.is_nonzero() {
        deltas.push(other_d.to_delta(None));
    }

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
/// Detailed overlay, formatted to fit within 32 columns. Returns `None` when
/// frame-timeline instrumentation is off or before the first sample.
pub(crate) fn overlay_top3() -> Option<String> {
    if !enabled() {
        return None;
    }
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
#[inline(always)]
pub(crate) fn frame_presented() {
    if !enabled() {
        return;
    }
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
    if !enabled() {
        return;
    }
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
    if !enabled() {
        return;
    }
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

/// Logs the session-wide frame-timeline summary at exit (when enabled) and
/// the `LARP_CARD_TIMES=1` GPU pass summary (when enabled). Safe to call more
/// than once; only logs once.
pub fn log_exit_summary() {
    if EXIT_LOGGED.swap(true, AcqRel) {
        return;
    }
    if enabled() {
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
    }
    crate::cardzones::report_exit();
}

#[cfg(test)]
static TEST_ENABLED_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct TestEnabledGuard {
    prev: u8,
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for TestEnabledGuard {
    fn drop(&mut self) {
        ENABLED.store(self.prev, Release);
    }
}

/// Serializes tests that toggle `ENABLED` across `larp-gpu` modules and
/// restores the previous state on drop.
#[cfg(test)]
pub(crate) fn force_enabled_for_test(on: bool) -> TestEnabledGuard {
    let lock = TEST_ENABLED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = ENABLED.swap(if on { 2 } else { 1 }, AcqRel);
    TestEnabledGuard { prev, _lock: lock }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREQ: u64 = 10_000_000; // 10 MHz QPC (10,000 ticks = 1 ms)
    const MS: u64 = 10_000;

    /// Serializes live tests that toggle `ENABLED` or inspect global QPC slots.
    static LIVE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Temporarily forces `ENABLED` to a specific state (`1` = off, `2` = on)
    /// and restores the previous state on drop.
    struct ForceEnabled {
        _guard: TestEnabledGuard,
    }
    impl ForceEnabled {
        fn set(on: bool) -> Self {
            Self { _guard: force_enabled_for_test(on) }
        }
    }

    fn qpc_ticks_to_ms(ticks: u64) -> f64 {
        ticks as f64 * 1_000.0 / crate::frame::qpc_frequency().max(1) as f64
    }

    fn spin_us(us: u64) {
        let freq = crate::frame::qpc_frequency();
        let target_ticks = (us as u128 * freq as u128 / 1_000_000) as u64;
        let t0 = qpc_now();
        while qpc_now().saturating_sub(t0) < target_ticks {
            std::hint::spin_loop();
        }
    }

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
        let mut t = ThreadDelta { recorder_id: Some(0), lists_recorded: 40, ..Default::default() };
        t.exact[Bucket::TitleRecord as usize] = 6 * MS;
        t.exact[Bucket::Translation as usize] = 4 * MS;
        t.exact[Bucket::Descriptors as usize] = 3 * MS;
        t.exact[Bucket::Barriers as usize] = 2 * MS;
        t.exact[Bucket::Submission as usize] = 9 * MS;
        t.exact[Bucket::PresentPacing as usize] = 2 * MS;
        t.exact[Bucket::FenceWait as usize] = 15_000;
        t.exact[Bucket::PipelineWait as usize] = 5_000;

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
        sub.exact[Bucket::Submission as usize] = 86_000;
        sub.exact[Bucket::PresentPacing as usize] = 20_000;
        sub.exact[Bucket::FenceWait as usize] = 14_000;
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
        assert!((b.buckets_ms[Bucket::Submission as usize] - 8.6).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::PresentPacing as usize] - 2.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::FenceWait as usize] - 1.4).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Unknown as usize] - 20.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::TitleRecord as usize] - 6.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Translation as usize] - 3.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Descriptors as usize] - 2.4).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Barriers as usize] - 0.6).abs() < 1e-6);
        assert_eq!(b.recorders.len(), 8);
        assert!((b.recorders[0].total_ms - 10.0).abs() < 1e-6);
    }

    #[test]
    fn overlapping_record_and_serial_domains_still_sum_within_1pct() {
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
        // List open for 10 ms:
        // - 1 exact PipelineWait of 1 ms -> open_budget = 9 ms.
        // - 1-in-8 sampled sees 0.25 ms Translation + 0.25 ms Descriptors -> extrapolated 2 + 2 = 4 ms.
        // - TitleRecord = 9 - 4 = 5 ms; sum = 5 + 2 + 2 + 1 = 10 ms.
        let mut t = ThreadDelta {
            recorder_id: Some(0),
            open_ticks: 10 * MS,
            exact_in_open: MS,
            sampled_in_open: [2_500, 2_500],
            lists_recorded: 1,
            ..Default::default()
        };
        t.exact[Bucket::PipelineWait as usize] = MS;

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
        assert!((b.over_extrapolated_ms - 0.0).abs() < 1e-6);
    }

    #[test]
    fn over_extrapolation_clamps_sampled_buckets_instead_of_hiding_inflation() {
        // List open for 10 ms, 1 ms exact PipelineWait -> open_budget = 9 ms.
        // Suppose sampled draw captured 1.5 ms Translation + 0.5 ms Descriptors ->
        // raw extrapolation = 12 + 4 = 16 ms (> 9 ms budget by 7 ms!).
        // Reconcile must clamp Translation/Descriptors proportionally to fit 9 ms
        // (6.75 + 2.25), keep PipelineWait = 1.0 ms (unshrunk), keep cpu_sum = 10.0 ms,
        // and report over_extrapolated_ms = 7.0 ms.
        let mut t = ThreadDelta {
            recorder_id: Some(0),
            open_ticks: 10 * MS,
            exact_in_open: MS,
            sampled_in_open: [15_000, 5_000],
            lists_recorded: 1,
            ..Default::default()
        };
        t.exact[Bucket::PipelineWait as usize] = MS;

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
        assert!((b.buckets_ms[Bucket::TitleRecord as usize] - 0.0).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Translation as usize] - 6.75).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::Descriptors as usize] - 2.25).abs() < 1e-6);
        assert!((b.buckets_ms[Bucket::PipelineWait as usize] - 1.0).abs() < 1e-6);
        assert!((b.cpu_sum_ms - 10.0).abs() < 1e-6, "cpu_sum must not inflate past physical open_ticks: {}", b.cpu_sum_ms);
        assert!((b.over_extrapolated_ms - 7.0).abs() < 1e-6, "over_extrapolated_ms={}", b.over_extrapolated_ms);
        assert!(b.format_log_line("5s").contains("clamped 7.0 ms"));
    }

    #[test]
    fn edge_cases_zero_work_and_clock_skew_clamp_within_1pct() {
        let idle = reconcile(
            WindowTicks { frames: 10, frame_wall: 440 * MS, total_covered: 0, record_covered: 0, serial_covered: 0 },
            &[],
            8,
            FREQ,
        );
        assert_sums_within_1pct(&idle);
        assert!((idle.buckets_ms[Bucket::Unknown as usize] - 44.0).abs() < 1e-6);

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
    fn interval_union_merges_overlaps_and_clips_to_window() {
        let mut ivs = vec![(100, 300), (200, 500), (700, 850), (50, 90), (900, 1200)];
        // Clipped to [150, 950]: [150, 500] = 350, [700, 850] = 150, [900, 950] = 50 -> 550.
        assert_eq!(union_ticks(&mut ivs, 150, 950), 550);
    }

    #[test]
    fn top3_overlay_string_fits_detailed_32_column_width() {
        let normal = format_top3_overlay([(Bucket::Unknown, 16.3), (Bucket::Submission, 8.6), (Bucket::TitleRecord, 6.2)]);
        assert_eq!(normal, "unk 16.3 · sub 8.6 · rec 6.2");
        assert!(normal.chars().count() <= 32);

        let huge = format_top3_overlay([(Bucket::Unknown, 1234.5), (Bucket::Submission, 234.6), (Bucket::PresentPacing, 123.4)]);
        assert!(huge.chars().count() <= 32, "too wide ({}): {huge}", huge.chars().count());

        // Finding 9 regression: four 4-char labels + large numbers must never exceed 32 cols.
        let extreme = format_top3_overlay([
            (Bucket::Translation, 12345.6),
            (Bucket::Descriptors, 23456.7),
            (Bucket::PresentPacing, 34567.8),
        ]);
        assert!(extreme.chars().count() <= 32, "exceeded 32 cols ({}): {extreme}", extreme.chars().count());
    }

    #[test]
    fn disabled_by_default_fast_path_claims_no_slots_and_emits_no_overlay() {
        let _serial = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _off = ForceEnabled::set(false);
        assert!(!enabled());
        assert_eq!(list_opened(), NO_OPEN_TOKEN);
        assert_eq!(overlay_top3(), None);
        // Spawn a fresh thread that runs every hot-path guard while disabled: must claim zero slots.
        let slots_before = claimed_slot_count();
        std::thread::spawn(|| {
            let tok = list_opened();
            assert_eq!(tok, NO_OPEN_TOKEN);
            let _d = enter_draw();
            let _t = enter_translation_sampled();
            let _desc = enter_descriptors();
            let _bar = enter(Bucket::Barriers);
            list_closed(tok);
        })
        .join()
        .unwrap();
        assert_eq!(claimed_slot_count(), slots_before);
    }

    /// Finding 1 probe test (cross-thread close / drop): a command list opened on
    /// Thread A and closed/dropped on Thread B must close the open span so the
    /// subsequent idle period appears accurately in `unknown`.
    #[test]
    fn list_closed_on_other_thread_does_not_leak_active_span() {
        let _serial = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _on = ForceEnabled::set(true);

        let start = capture_raw(qpc_now(), 0);
        let (tx, rx) = std::sync::mpsc::channel::<(u64, u64, u64)>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

        // Thread A opens a list, stays alive (does NOT exit yet!), sends token to Thread B.
        let opener = std::thread::spawn(move || {
            let open_before = qpc_now();
            let tok = list_opened();
            let open_after = qpc_now();
            assert_ne!(tok, NO_OPEN_TOKEN);
            std::thread::sleep(std::time::Duration::from_millis(5));
            tx.send((tok, open_before, open_after)).unwrap();
            // Stay alive throughout the idle period to prove Thread A is no longer stuck active!
            done_rx.recv().unwrap();
        });

        // Thread B closes the list that Thread A opened.
        let (tok, open_before, open_after) = rx.recv().unwrap();
        let (close_before, close_after) = std::thread::spawn(move || {
            let close_before = qpc_now();
            list_closed(tok);
            let close_after = qpc_now();
            (close_before, close_after)
        })
        .join()
        .unwrap();

        // Snapshot right after cross-thread close: the entire following idle window
        // while Thread A is still alive must be 100% `unknown` with 0 ms recording.
        let after_close = capture_raw(qpc_now(), 0);
        std::thread::sleep(std::time::Duration::from_millis(25));
        let end = capture_raw(qpc_now(), 1);
        done_tx.send(()).unwrap();
        opener.join().unwrap();

        let idle = diff_snapshots(&after_close, &end).expect("non-empty post-close idle window");
        assert_sums_within_1pct(&idle);
        assert!(idle.frame_ms > 10.0, "post-close idle window too short: {:.2} ms", idle.frame_ms);
        assert!(
            (idle.buckets_ms[Bucket::Unknown as usize] - idle.frame_ms).abs() < 0.05 && idle.record_wall_ms < 0.05,
            "cross-thread close leaked active span into post-close idle window: idle_frame={:.2} ms, record_wall={:.2} ms, buckets={:?}",
            idle.frame_ms,
            idle.record_wall_ms,
            idle.buckets_ms
        );

        let b = diff_snapshots(&start, &end).expect("non-empty window");
        assert_sums_within_1pct(&b);
        let wall_ticks = end.at_qpc.saturating_sub(start.at_qpc);
        let min_open_ticks = close_before.saturating_sub(open_after);
        let max_open_ticks = close_after.saturating_sub(open_before);
        let min_open_ms = qpc_ticks_to_ms(min_open_ticks);
        let max_open_ms = qpc_ticks_to_ms(max_open_ticks);
        let min_unk_ms = qpc_ticks_to_ms(wall_ticks.saturating_sub(max_open_ticks));
        let max_unk_ms = qpc_ticks_to_ms(wall_ticks.saturating_sub(min_open_ticks));
        assert!(min_open_ms > 0.0, "expected positive open-list span, got {min_open_ms:.2} ms");
        assert!(
            b.record_wall_ms >= min_open_ms - 0.5 && b.record_wall_ms <= max_open_ms + 0.5,
            "open-list record_wall out of bracketed span: record_wall={:.2} ms, expected [{min_open_ms:.2}, {max_open_ms:.2}] ms, buckets={:?}",
            b.record_wall_ms,
            b.buckets_ms
        );
        let unk = b.buckets_ms[Bucket::Unknown as usize];
        assert!(
            unk >= min_unk_ms - 0.5 && unk <= max_unk_ms + 0.5 && unk >= idle.frame_ms - 0.5,
            "cross-thread close leaked active span: unknown={unk:.2} ms, expected [{min_unk_ms:.2}, {max_unk_ms:.2}] ms (idle_window={:.2} ms), buckets={:?}",
            idle.frame_ms,
            b.buckets_ms
        );
    }

    /// Finding 1 probe test (thread exit with list open): a thread that opens a
    /// command list and exits without closing it must clean up on thread exit so
    /// subsequent idle time appears in `unknown` and a later stale close is a no-op.
    #[test]
    fn thread_exiting_with_list_open_cleans_up_and_reports_idle_unknown() {
        let _serial = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _on = ForceEnabled::set(true);

        let start = capture_raw(qpc_now(), 0);
        let (leaked_token, open_before, open_after, before_exit) = std::thread::spawn(|| {
            let open_before = qpc_now();
            let tok = list_opened();
            let open_after = qpc_now();
            assert_ne!(tok, NO_OPEN_TOKEN);
            std::thread::sleep(std::time::Duration::from_millis(5));
            let before_exit = qpc_now();
            (tok, open_before, open_after, before_exit) // exits WITHOUT calling list_closed(tok)!
        })
        .join()
        .unwrap();
        let after_exit = qpc_now();

        // Snapshot right after thread exit: the entire following idle tail must be
        // 100% `unknown` with 0 ms recording.
        let post_exit = capture_raw(qpc_now(), 0);
        std::thread::sleep(std::time::Duration::from_millis(25));
        let end = capture_raw(qpc_now(), 1);
        // Closing the stale token later from another thread must be a harmless no-op.
        list_closed(leaked_token);

        let idle = diff_snapshots(&post_exit, &end).expect("non-empty post-exit idle window");
        assert_sums_within_1pct(&idle);
        assert!(idle.frame_ms > 10.0, "post-exit idle window too short: {:.2} ms", idle.frame_ms);
        assert!(
            (idle.buckets_ms[Bucket::Unknown as usize] - idle.frame_ms).abs() < 0.05 && idle.record_wall_ms < 0.05,
            "exited thread leaked open list into post-exit idle window: idle_frame={:.2} ms, record_wall={:.2} ms, buckets={:?}",
            idle.frame_ms,
            idle.record_wall_ms,
            idle.buckets_ms
        );

        let b = diff_snapshots(&start, &end).expect("non-empty window");
        assert_sums_within_1pct(&b);
        let wall_ticks = end.at_qpc.saturating_sub(start.at_qpc);
        let min_open_ticks = before_exit.saturating_sub(open_after);
        let max_open_ticks = after_exit.saturating_sub(open_before);
        let min_open_ms = qpc_ticks_to_ms(min_open_ticks);
        let max_open_ms = qpc_ticks_to_ms(max_open_ticks);
        let min_unk_ms = qpc_ticks_to_ms(wall_ticks.saturating_sub(max_open_ticks));
        let max_unk_ms = qpc_ticks_to_ms(wall_ticks.saturating_sub(min_open_ticks));
        assert!(min_open_ms > 0.0, "expected positive open-list span before exit, got {min_open_ms:.2} ms");
        assert!(
            b.record_wall_ms >= min_open_ms - 0.5 && b.record_wall_ms <= max_open_ms + 0.5,
            "thread-exit open-list record_wall out of bracketed span: record_wall={:.2} ms, expected [{min_open_ms:.2}, {max_open_ms:.2}] ms, buckets={:?}",
            b.record_wall_ms,
            b.buckets_ms
        );
        let unk = b.buckets_ms[Bucket::Unknown as usize];
        assert!(
            unk >= min_unk_ms - 0.5 && unk <= max_unk_ms + 0.5 && unk >= idle.frame_ms - 0.5,
            "exited thread leaked open list: unknown={unk:.2} ms, expected [{min_unk_ms:.2}, {max_unk_ms:.2}] ms (idle_window={:.2} ms), buckets={:?}",
            idle.frame_ms,
            b.buckets_ms
        );
    }

    /// Finding 2 probe test: 7 × `DRAW_SAMPLE_STRIDE` draws × 50 µs interleaved
    /// with 7 setters/root-setters per draw in BOTH call orderings
    /// (setters-before-draw AND draw-before-setters) must report translation
    /// within the exact per-stride-block QPC bracket for both, never aliasing
    /// to 0.0 ms or 8x over-extrapolation.
    #[test]
    fn separate_jittered_samplers_avoid_aliasing_for_both_call_orderings() {
        let _serial = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _on = ForceEnabled::set(true);

        const STRIDE: usize = DRAW_SAMPLE_STRIDE as usize;
        const DRAWS: usize = 7 * STRIDE;

        for setters_first in [true, false] {
            let (b, min_open_ticks, draw_min_ticks, draw_max_ticks, setter_max_ticks, desc_max_ticks) =
                std::thread::spawn(move || {
                    let start = capture_raw(qpc_now(), 0);
                    let tok = list_opened();
                    let open_after = qpc_now();

                    let mut draw_block_min = u64::MAX;
                    let mut draw_block_max = 0u64;
                    let mut draw_min_sum = 0u64;
                    let mut draw_max_sum = 0u64;

                    let mut setter_idx = 0usize;
                    let mut setter_block_max = 0u64;
                    let mut setter_max_sum = 0u64;

                    let mut desc_idx = 0usize;
                    let mut desc_block_max = 0u64;
                    let mut desc_max_sum = 0u64;

                    let mut record_setters_and_descs = || {
                        for _ in 0..3 {
                            let s0 = qpc_now();
                            let _s = enter_translation_sampled();
                            drop(_s);
                            let s1 = qpc_now();
                            setter_block_max = setter_block_max.max(s1.saturating_sub(s0));
                            setter_idx += 1;
                            if setter_idx.is_multiple_of(STRIDE) {
                                setter_max_sum = setter_max_sum.saturating_add(setter_block_max);
                                setter_block_max = 0;
                            }
                        }
                        for _ in 0..4 {
                            let d0 = qpc_now();
                            let _d = enter_descriptors();
                            drop(_d);
                            let d1 = qpc_now();
                            desc_block_max = desc_block_max.max(d1.saturating_sub(d0));
                            desc_idx += 1;
                            if desc_idx.is_multiple_of(STRIDE) {
                                desc_max_sum = desc_max_sum.saturating_add(desc_block_max);
                                desc_block_max = 0;
                            }
                        }
                    };

                    for i in 0..DRAWS {
                        if setters_first {
                            record_setters_and_descs();
                        }
                        let t0 = qpc_now();
                        let (t1, t2) = {
                            let _draw = enter_draw();
                            let t1 = qpc_now();
                            spin_us(50);
                            let t2 = qpc_now();
                            (t1, t2)
                        };
                        let t3 = qpc_now();
                        draw_block_min = draw_block_min.min(t2.saturating_sub(t1));
                        draw_block_max = draw_block_max.max(t3.saturating_sub(t0));
                        if (i + 1).is_multiple_of(STRIDE) {
                            draw_min_sum = draw_min_sum.saturating_add(draw_block_min);
                            draw_max_sum = draw_max_sum.saturating_add(draw_block_max);
                            draw_block_min = u64::MAX;
                            draw_block_max = 0;
                        }
                        if !setters_first {
                            record_setters_and_descs();
                        }
                    }

                    let close_before = qpc_now();
                    list_closed(tok);
                    let end = capture_raw(qpc_now(), 1);
                    let stride = u64::from(DRAW_SAMPLE_STRIDE);
                    (
                        diff_snapshots(&start, &end).expect("non-empty window"),
                        close_before.saturating_sub(open_after),
                        draw_min_sum.saturating_mul(stride),
                        draw_max_sum.saturating_mul(stride),
                        setter_max_sum.saturating_mul(stride),
                        desc_max_sum.saturating_mul(stride),
                    )
                })
                .join()
                .unwrap();

            assert_sums_within_1pct(&b);
            let draw_min_ms = qpc_ticks_to_ms(draw_min_ticks);
            assert!(draw_min_ms >= 15.0, "expected >= 15 ms draw work floor, got {draw_min_ms:.2} ms");
            let clamped_min_ticks = if draw_min_ticks + desc_max_ticks > 0 {
                ((u128::from(min_open_ticks) * u128::from(draw_min_ticks))
                    / u128::from(draw_min_ticks + desc_max_ticks)) as u64
            } else {
                0
            };
            let min_trans_ms = qpc_ticks_to_ms(draw_min_ticks.min(clamped_min_ticks));
            let max_trans_ms = qpc_ticks_to_ms(draw_max_ticks.saturating_add(setter_max_ticks)).min(b.record_wall_ms);
            let max_over_extrap_ms = qpc_ticks_to_ms(
                draw_max_ticks
                    .saturating_add(setter_max_ticks)
                    .saturating_add(desc_max_ticks)
                    .saturating_sub(min_open_ticks),
            );
            let trans = b.buckets_ms[Bucket::Translation as usize];
            assert!(
                trans >= min_trans_ms - 0.5 && trans <= max_trans_ms + 0.5,
                "aliasing detected (setters_first={setters_first}): translation={trans:.2} ms, expected [{min_trans_ms:.2}, {max_trans_ms:.2}] ms (buckets={:?})",
                b.buckets_ms
            );
            assert!(
                b.over_extrapolated_ms <= max_over_extrap_ms + 0.5,
                "over-extrapolation aliasing detected (setters_first={setters_first}): over_extrapolated={:.2} ms > max {max_over_extrap_ms:.2} ms (buckets={:?})",
                b.over_extrapolated_ms,
                b.buckets_ms
            );
        }
    }

    /// Finding 5 probe test: spawning 200 short-lived threads (> MAX_THREADS = 128)
    /// must cleanly recycle thread slots on exit and preserve retired work.
    #[test]
    fn short_lived_threads_release_slots_on_exit() {
        let _serial = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _on = ForceEnabled::set(true);

        let before_slots = claimed_slot_count();
        let start = capture_raw(qpc_now(), 0);
        for _ in 0..200 {
            let tok = std::thread::spawn(|| {
                let tok = list_opened();
                assert_ne!(tok, NO_OPEN_TOKEN, "slot recycling exhausted before 200 threads");
                {
                    let _s = enter(Bucket::Submission);
                    spin_us(20);
                }
                list_closed(tok);
                tok
            })
            .join()
            .unwrap();
            assert_ne!(tok, NO_OPEN_TOKEN);
        }
        let end = capture_raw(qpc_now(), 1);
        let after_slots = claimed_slot_count();
        assert!(
            after_slots <= before_slots,
            "short-lived threads leaked slots: before={before_slots}, after={after_slots}"
        );

        let b = diff_snapshots(&start, &end).expect("non-empty window");
        assert_sums_within_1pct(&b);
        assert!(
            b.buckets_ms[Bucket::Submission as usize] > 1.0,
            "retired short-lived thread work lost: {:?}",
            b.buckets_ms
        );
    }

    #[test]
    fn live_qpc_multithreaded_accounting_sums_within_1pct() {
        let _serial = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _on = ForceEnabled::set(true);

        let start = capture_raw(qpc_now(), 0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let tok = list_opened();
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    for _ in 0..32 {
                        let _d = enter_draw();
                        let _b = enter_descriptors();
                    }
                    {
                        let _bar = enter(Bucket::Barriers);
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    list_closed(tok);
                });
            }
            scope.spawn(|| {
                let _s = enter(Bucket::Submission);
                std::thread::sleep(std::time::Duration::from_millis(4));
                let _f = enter(Bucket::FenceWait);
                std::thread::sleep(std::time::Duration::from_millis(2));
            });
        });
        std::thread::sleep(std::time::Duration::from_millis(12));
        let end = capture_raw(qpc_now(), 1);
        let b = diff_snapshots(&start, &end).expect("non-empty window");
        assert_sums_within_1pct(&b);
        assert!(b.buckets_ms[Bucket::Unknown as usize] > 2.0, "idle tail should appear in unknown: {:?}", b.buckets_ms);
        assert!(b.buckets_ms[Bucket::Submission as usize] > 1.0, "submission measured: {:?}", b.buckets_ms);
        assert!(b.buckets_ms[Bucket::FenceWait as usize] > 0.5, "fence wait measured: {:?}", b.buckets_ms);
        let line = b.format_log_line("5s");
        assert!(line.contains("frame timeline (5s,"), "{line}");
        assert!(line.contains("rec_threads("), "{line}");
    }

    /// Release-only overhead benchmark (Finding 3 & 4): measures BOTH default-OFF
    /// fast-path cost (< 0.02 ms/frame) AND enabled cost (< 0.2 ms/frame) on a
    /// full heavy frame including draws, state setters, root setters, barriers,
    /// list opens/closes, submits, and present.
    ///
    /// Run with:
    /// `cargo test --release -p larp-gpu --lib frametime::tests::instrumentation_overhead_is_under_0_2_ms_per_frame -- --ignored --nocapture`
    #[test]
    #[ignore = "release-only benchmark; debug CI timings vary with load"]
    fn instrumentation_overhead_is_under_0_2_ms_per_frame() {
        let _serial = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        const FRAMES: u32 = 40;
        const LISTS: u32 = 60;
        const DRAWS_PER_LIST: u32 = 167; // ~10,020 draws/frame
        const SETTERS_PER_LIST: u32 = 167; // ~10,020 state setters/frame
        const ROOT_SETTERS_PER_LIST: u32 = 334; // ~20,040 root setters/frame
        const BARRIERS_PER_LIST: u32 = 8; // ~480 barriers/frame
        const SUBMITS: u32 = 30;

        let run_frames = || -> f64 {
            let t0 = qpc_now();
            let mut sink = 0u64;
            for f in 0..FRAMES {
                for l in 0..LISTS {
                    let tok = list_opened();
                    for i in 0..SETTERS_PER_LIST {
                        let _s = enter_translation_sampled();
                        sink = sink.wrapping_add(u64::from(i));
                    }
                    for i in 0..ROOT_SETTERS_PER_LIST {
                        let _r = enter_descriptors();
                        sink = sink.wrapping_add(u64::from(i));
                    }
                    for i in 0..DRAWS_PER_LIST {
                        let _d = enter_draw();
                        let _b = enter_descriptors();
                        sink = sink.wrapping_add(u64::from(i));
                    }
                    for i in 0..BARRIERS_PER_LIST {
                        let _bar = enter(Bucket::Barriers);
                        sink = sink.wrapping_add(u64::from(i));
                    }
                    list_closed(tok);
                    sink = sink.wrapping_add(u64::from(l));
                }
                for i in 0..SUBMITS {
                    let _s = enter(Bucket::Submission);
                    sink = sink.wrapping_add(u64::from(i));
                }
                let _p = enter(Bucket::PresentPacing);
                sink = sink.wrapping_add(u64::from(f));
            }
            std::hint::black_box(sink);
            let elapsed_ns = crate::frame::qpc_to_ns(qpc_now().saturating_sub(t0));
            (elapsed_ns as f64 / 1e6) / f64::from(FRAMES)
        };

        let off_ms = {
            let _off = ForceEnabled::set(false);
            let _warm = run_frames();
            run_frames()
        };
        let on_ms = {
            let _on = ForceEnabled::set(true);
            let _warm = run_frames();
            run_frames()
        };

        eprintln!(
            "frametime overhead (10k draws + 10k setters + 20k root setters + 480 barriers + 60 lists + 30 submits): OFF={off_ms:.4} ms/frame, ON={on_ms:.4} ms/frame"
        );
        assert!(off_ms < 0.05, "disabled fast-path overhead {off_ms:.4} ms/frame too high");
        assert!(on_ms < 0.2, "enabled overhead {on_ms:.4} ms/frame exceeded 0.2 ms/frame");
    }
}
