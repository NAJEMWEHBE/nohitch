//! Measure-first `Host::submit` sub-phase, contended-lock, and async-drain
//! telemetry gated behind `LARP_FRAME_TIMELINE=1` (or `LARP_CARD_TIMES=1`).
//!
//! When [`crate::frametime::enabled()`] is false, every hook returns
//! immediately after a single relaxed byte load with zero locks, zero clock
//! reads, and zero allocations.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};

/// Every stage of `Host::submit` (plus `execute_late_homogeneous` around it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum SubPhase {
    LockWait = 0,
    Plan = 1,
    Blocked = 2,
    Sweep = 3,
    Begin = 4,
    ObjectSend = 5,
    WriteWatch = 6,
    ShadowRefresh = 7,
    Preludes = 8,
    Flush = 9,
    Snapshots = 10,
    CardSettle = 11,
    PiecesSend = 12,
    TextureSend = 13,
    BufObjScan = 14,
    SmallSend = 15,
    HeapFeed = 16,
    Sparse = 17,
    SendPlan = 18,
    Touches = 19,
    CmdExecute = 20,
    After = 21,
    Join = 22,
    MostWait = 23,
}

impl SubPhase {
    pub(crate) const COUNT: usize = 24;

    /// The phases the submit-phases line rolls into `other=` (no bucket of
    /// their own there), in phase order.
    pub(crate) const OTHER: [SubPhase; 14] = [
        Self::Plan,
        Self::Blocked,
        Self::Sweep,
        Self::Begin,
        Self::ObjectSend,
        Self::Preludes,
        Self::Flush,
        Self::CardSettle,
        Self::BufObjScan,
        Self::Sparse,
        Self::Touches,
        Self::After,
        Self::Join,
        Self::MostWait,
    ];

    /// The phase's name on the submit-phases line.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::LockWait => "lock_wait",
            Self::Plan => "plan",
            Self::Blocked => "blocked",
            Self::Sweep => "sweep",
            Self::Begin => "begin",
            Self::ObjectSend => "object_send",
            Self::WriteWatch => "write_watch",
            Self::ShadowRefresh => "shadow_refresh",
            Self::Preludes => "preludes",
            Self::Flush => "flush",
            Self::Snapshots => "snapshots",
            Self::CardSettle => "card_settle",
            Self::PiecesSend => "pieces",
            Self::TextureSend => "textures",
            Self::BufObjScan => "bufobj_scan",
            Self::SmallSend => "small",
            Self::HeapFeed => "heapfeed",
            Self::Sparse => "sparse",
            Self::SendPlan => "send_plan",
            Self::Touches => "touches",
            Self::CmdExecute => "cmd_execute",
            Self::After => "after",
            Self::Join => "join",
            Self::MostWait => "most_wait",
        }
    }

    #[inline]
    pub(crate) const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::LockWait),
            1 => Some(Self::Plan),
            2 => Some(Self::Blocked),
            3 => Some(Self::Sweep),
            4 => Some(Self::Begin),
            5 => Some(Self::ObjectSend),
            6 => Some(Self::WriteWatch),
            7 => Some(Self::ShadowRefresh),
            8 => Some(Self::Preludes),
            9 => Some(Self::Flush),
            10 => Some(Self::Snapshots),
            11 => Some(Self::CardSettle),
            12 => Some(Self::PiecesSend),
            13 => Some(Self::TextureSend),
            14 => Some(Self::BufObjScan),
            15 => Some(Self::SmallSend),
            16 => Some(Self::HeapFeed),
            17 => Some(Self::Sparse),
            18 => Some(Self::SendPlan),
            19 => Some(Self::Touches),
            20 => Some(Self::CmdExecute),
            21 => Some(Self::After),
            22 => Some(Self::Join),
            23 => Some(Self::MostWait),
            _ => None,
        }
    }

    #[inline]
    pub(crate) const fn from_place(place: crate::submitzones::Place) -> Option<Self> {
        use crate::submitzones::Place;
        match place {
            Place::Plan => Some(Self::Plan),
            Place::Blocked => Some(Self::Blocked),
            Place::Sweep => Some(Self::Sweep),
            Place::Begin => Some(Self::Begin),
            Place::ObjectSend => Some(Self::ObjectSend),
            Place::AskOnce => Some(Self::WriteWatch),
            Place::Steps => Some(Self::ShadowRefresh),
            Place::Preludes => Some(Self::Preludes),
            Place::Flush => Some(Self::Flush),
            Place::Snapshots => Some(Self::Snapshots),
            Place::PiecesSend => Some(Self::PiecesSend),
            Place::TextureSend => Some(Self::TextureSend),
            Place::SmallSend => Some(Self::SmallSend),
            Place::HeapFeed => Some(Self::HeapFeed),
            Place::CardBefore => Some(Self::SendPlan),
            Place::Execute | Place::Sync => Some(Self::CmdExecute),
            Place::After => Some(Self::After),
            Place::Join => Some(Self::Join),
            Place::Most => Some(Self::MostWait),
            Place::Lock
            | Place::Queue
            | Place::Land
            | Place::Release
            | Place::Present
            | Place::Signal
            | Place::Wait
            | Place::FrameWait => None,
        }
    }
}

/// Caller identity for `drain_submit_worker_for`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Drainer {
    Present = 0,
    ResourceRelease = 1,
    HeapRelease = 2,
    DescHeapRelease = 3,
    FenceRelease = 4,
    QueueRelease = 5,
    Settle = 6,
    Sync = 7,
    Other = 8,
}

impl Drainer {
    pub(crate) const COUNT: usize = 9;
}

/// Swapped 5-second telemetry snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) phases_ns: [[u64; SubPhase::COUNT]; 2],
    pub(crate) held_wait_ns: u64,
    pub(crate) feed_lock_wait_ns: u64,
    pub(crate) backpressure_ns: u64,
    pub(crate) drain_wait_ns: [u64; Drainer::COUNT],
}

static PHASE_NS: [[AtomicU64; SubPhase::COUNT]; 2] =
    [const { [const { AtomicU64::new(0) }; SubPhase::COUNT] }; 2];
static HELD_WAIT_NS: AtomicU64 = AtomicU64::new(0);
static FEED_LOCK_WAIT_NS: AtomicU64 = AtomicU64::new(0);
static BACKPRESSURE_NS: AtomicU64 = AtomicU64::new(0);
static DRAIN_WAIT_NS: [AtomicU64; Drainer::COUNT] =
    [const { AtomicU64::new(0) }; Drainer::COUNT];

static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();

thread_local! {
    /// Active phase on this thread: `(phase_idx, thread_class, start_ns)`.
    static CUR: Cell<Option<(u8, u8, u64)>> = const { Cell::new(None) };
    /// True on the `larp-late-wait` helper thread (`host::late_helper`).
    static IN_LATE_HELPER: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    static TEST_CLOCK_NS: Cell<Option<u64>> = const { Cell::new(None) };
}

#[inline]
pub(crate) fn now_ns() -> u64 {
    #[cfg(test)]
    if let Some(ns) = TEST_CLOCK_NS.with(Cell::get) {
        return ns;
    }
    let epoch = EPOCH.get_or_init(std::time::Instant::now);
    epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}

pub(crate) fn mark_background_submitter() {
    IN_LATE_HELPER.with(|f| f.set(true));
}

#[inline]
pub(crate) fn current_thread_class() -> usize {
    if crate::queue::in_submit_worker() || IN_LATE_HELPER.with(Cell::get) {
        1
    } else {
        0
    }
}

impl Snapshot {
    /// Sum of all `SubPhase` buckets rolled into `other=` for `class` (`0` = title, `1` = worker).
    pub(crate) fn other_ns(&self, class: usize) -> u64 {
        let p = &self.phases_ns[class];
        SubPhase::OTHER
            .iter()
            .fold(0u64, |sum, &phase| sum.saturating_add(p[phase as usize]))
    }

    /// The three [`SubPhase::OTHER`] phases with the most time for `class`,
    /// largest first (a tie keeps phase order); a phase with no time is
    /// left out, so fewer than three may be `Some`.
    pub(crate) fn top_other(&self, class: usize) -> [Option<(SubPhase, u64)>; 3] {
        let p = &self.phases_ns[class];
        let mut top: [Option<(SubPhase, u64)>; 3] = [None; 3];
        for &phase in &SubPhase::OTHER {
            let ns = p[phase as usize];
            if ns == 0 {
                continue;
            }
            // First slot it beats (strictly: an earlier phase wins a tie).
            if let Some(at) = top
                .iter()
                .position(|slot| slot.is_none_or(|(_, held)| ns > held))
            {
                top[at..].rotate_right(1);
                top[at] = Some((phase, ns));
            }
        }
        top
    }
}

#[inline]
fn enter_phase_enabled(phase: SubPhase) {
    let now = now_ns();
    let cls = current_thread_class() as u8;
    let prev = CUR.with(|c| c.replace(Some((phase as u8, cls, now))));
    if let Some((prev_idx, prev_cls, start_ns)) = prev {
        let elapsed = now.saturating_sub(start_ns);
        PHASE_NS[prev_cls as usize][prev_idx as usize].fetch_add(elapsed, Ordering::Relaxed);
    }
}

#[inline]
fn finish_enabled() -> Option<SubPhase> {
    let prev = CUR.with(|c| c.take());
    if let Some((prev_idx, prev_cls, start_ns)) = prev {
        let now = now_ns();
        let elapsed = now.saturating_sub(start_ns);
        PHASE_NS[prev_cls as usize][prev_idx as usize].fetch_add(elapsed, Ordering::Relaxed);
        SubPhase::from_u8(prev_idx)
    } else {
        None
    }
}

/// Transitions the current thread to the [`SubPhase`] corresponding to `place`
/// (or closes any active sub-phase if `place` is outside `Host::submit`).
#[inline]
pub(crate) fn enter(place: crate::submitzones::Place) {
    if !crate::frametime::enabled() {
        return;
    }
    match SubPhase::from_place(place) {
        Some(phase) => enter_phase_enabled(phase),
        None => {
            let _ = finish_enabled();
        }
    }
}

/// Transitions the current thread directly to `phase`.
#[inline]
pub(crate) fn enter_phase(phase: SubPhase) {
    if !crate::frametime::enabled() {
        return;
    }
    enter_phase_enabled(phase);
}

/// Closes any active sub-phase on the current thread and returns it so a nested
/// guard (such as `Host::submit` inside `Place::Join`) can resume it on drop.
#[inline]
pub(crate) fn suspend() -> Option<SubPhase> {
    if !crate::frametime::enabled() {
        return None;
    }
    finish_enabled()
}

/// Closes any active sub-phase on the current thread and attributes its elapsed
/// nanoseconds to `PHASE_NS`.
#[inline]
pub(crate) fn finish() {
    if !crate::frametime::enabled() {
        return;
    }
    let _ = finish_enabled();
}

#[inline]
fn record_phase_ns(phase: SubPhase, ns: u64) {
    let cls = current_thread_class();
    PHASE_NS[cls][phase as usize].fetch_add(ns, Ordering::Relaxed);
}

/// Records blocking condvar wait time spent draining `larp-submit` for `by`.
#[inline]
pub(crate) fn record_drain_wait(by: Drainer, ns: u64) {
    if !crate::frametime::enabled() {
        return;
    }
    DRAIN_WAIT_NS[by as usize].fetch_add(ns, Ordering::Relaxed);
}

/// Records blocking condvar wait time spent on `larp-submit` backpressure.
#[inline]
pub(crate) fn record_backpressure(ns: u64) {
    if !crate::frametime::enabled() {
        return;
    }
    BACKPRESSURE_NS.fetch_add(ns, Ordering::Relaxed);
}

/// Acquires `mutex` using try-lock first; only when contended AND
/// `frametime::enabled()` does it time the blocking wait into `phase`.
#[inline]
pub(crate) fn lock_phase<'a, T>(mutex: &'a Mutex<T>, phase: SubPhase) -> MutexGuard<'a, T> {
    match mutex.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => lock_phase_contended(mutex, phase),
    }
}

#[cold]
#[inline(never)]
fn lock_phase_contended<'a, T>(mutex: &'a Mutex<T>, phase: SubPhase) -> MutexGuard<'a, T> {
    if !crate::frametime::enabled() {
        return mutex.lock().unwrap_or_else(|e| e.into_inner());
    }
    let t0 = now_ns();
    let guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    record_phase_ns(phase, now_ns().saturating_sub(t0));
    guard
}

/// Acquires a `Queue.held` mutex using try-lock first; only when contended AND
/// `frametime::enabled()` does it time the blocking wait into `HELD_WAIT_NS`.
#[inline]
pub(crate) fn lock_held<'a, T>(mutex: &'a Mutex<T>) -> MutexGuard<'a, T> {
    match mutex.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => lock_held_contended(mutex),
    }
}

#[cold]
#[inline(never)]
fn lock_held_contended<'a, T>(mutex: &'a Mutex<T>) -> MutexGuard<'a, T> {
    if !crate::frametime::enabled() {
        return mutex.lock().unwrap_or_else(|e| e.into_inner());
    }
    let t0 = now_ns();
    let guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    HELD_WAIT_NS.fetch_add(now_ns().saturating_sub(t0), Ordering::Relaxed);
    guard
}

/// Acquires the fed graphics heap's `FEED` mutex using try-lock first; only
/// when contended AND `frametime::enabled()` does it time the blocking wait
/// into `FEED_LOCK_WAIT_NS`.
#[inline]
pub(crate) fn lock_feed<'a, T>(mutex: &'a Mutex<T>) -> MutexGuard<'a, T> {
    match mutex.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => lock_feed_contended(mutex),
    }
}

#[cold]
#[inline(never)]
fn lock_feed_contended<'a, T>(mutex: &'a Mutex<T>) -> MutexGuard<'a, T> {
    if !crate::frametime::enabled() {
        return mutex.lock().unwrap_or_else(|e| e.into_inner());
    }
    let t0 = now_ns();
    let guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    FEED_LOCK_WAIT_NS.fetch_add(now_ns().saturating_sub(t0), Ordering::Relaxed);
    guard
}

pub(crate) fn swap_snapshot() -> Snapshot {
    Snapshot {
        phases_ns: PHASE_NS.each_ref().map(|row| row.each_ref().map(|c| c.swap(0, Ordering::Relaxed))),
        held_wait_ns: HELD_WAIT_NS.swap(0, Ordering::Relaxed),
        feed_lock_wait_ns: FEED_LOCK_WAIT_NS.swap(0, Ordering::Relaxed),
        backpressure_ns: BACKPRESSURE_NS.swap(0, Ordering::Relaxed),
        drain_wait_ns: DRAIN_WAIT_NS.each_ref().map(|c| c.swap(0, Ordering::Relaxed)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::submitzones::Place;
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    struct TestClockGuard;

    impl TestClockGuard {
        fn start(initial_ns: u64) -> Self {
            TEST_CLOCK_NS.with(|c| c.set(Some(initial_ns)));
            Self
        }

        fn set(&self, ns: u64) {
            TEST_CLOCK_NS.with(|c| c.set(Some(ns)));
        }
    }

    impl Drop for TestClockGuard {
        fn drop(&mut self) {
            CUR.with(|c| c.set(None));
            TEST_CLOCK_NS.with(|c| c.set(None));
        }
    }

    struct LateHelperGuard(bool);

    impl LateHelperGuard {
        fn set(on: bool) -> Self {
            let prev = IN_LATE_HELPER.with(|f| f.replace(on));
            Self(prev)
        }
    }

    impl Drop for LateHelperGuard {
        fn drop(&mut self) {
            IN_LATE_HELPER.with(|f| f.set(self.0));
        }
    }

    #[test]
    fn submitphase_off_counters_stay_zero() {
        let _sub_lock = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _off = crate::frametime::force_enabled_for_test(false);
        let _ = swap_snapshot();

        {
            let _join = crate::submitzones::enter(Place::Join);
            let _sub = crate::submitzones::submission();
            crate::submitzones::to(Place::Plan);
            crate::submitzones::to(Place::AskOnce);
            crate::submitzones::to(Place::Steps);
            crate::submitzones::to(Place::HeapFeed);
            crate::submitzones::to(Place::Execute);
        }
        enter_phase(SubPhase::Sparse);
        finish();
        record_drain_wait(Drainer::ResourceRelease, 123_456);
        record_backpressure(789_012);

        // Contended lock_phase, lock_held & lock_feed while disabled must stay 0.
        let m1 = Arc::new(Mutex::new(()));
        let m2 = Arc::new(Mutex::new(()));
        let m3 = Arc::new(Mutex::new(()));
        let ready = Arc::new(Barrier::new(2));
        let m1_bg = m1.clone();
        let m2_bg = m2.clone();
        let m3_bg = m3.clone();
        let ready_bg = ready.clone();
        let holder = std::thread::spawn(move || {
            let _g1 = m1_bg.lock().unwrap();
            let _g2 = m2_bg.lock().unwrap();
            let _g3 = m3_bg.lock().unwrap();
            ready_bg.wait();
            std::thread::sleep(Duration::from_millis(8));
        });
        ready.wait();
        let _g1 = lock_phase(&m1, SubPhase::LockWait);
        let _g2 = lock_held(&m2);
        let _g3 = lock_feed(&m3);
        drop((_g1, _g2, _g3));
        holder.join().unwrap();

        let snap = swap_snapshot();
        assert_eq!(snap, Snapshot::default(), "all counters must stay 0 when frametime is off");
    }

    #[test]
    fn submitphase_partitions_wall_time() {
        let _sub_lock = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _on = crate::frametime::force_enabled_for_test(true);
        let _ = swap_snapshot();
        let clock = TestClockGuard::start(1_000_000);

        // Title thread (class 0): 3 transitions via submitzones + drop.
        {
            let _join = crate::submitzones::enter(Place::Join);
            clock.set(1_050_000); // Join: 50_000 ns
            {
                let _sub = crate::submitzones::submission();
                clock.set(1_100_000); // Lock wait gap (not double-counted into Join)
                crate::submitzones::to(Place::AskOnce); // WriteWatch starts at 1_100_000
                clock.set(1_350_000); // WriteWatch: 250_000 ns
                crate::submitzones::to(Place::Steps); // ShadowRefresh starts at 1_350_000
                clock.set(1_750_000); // ShadowRefresh: 400_000 ns
                crate::submitzones::to(Place::HeapFeed); // HeapFeed starts at 1_750_000
                clock.set(1_900_000); // HeapFeed: 150_000 ns
                crate::submitzones::to(Place::Execute); // CmdExecute starts at 1_900_000
                clock.set(2_000_000); // CmdExecute: 100_000 ns
            } // submission() drops -> resumes Join at 2_000_000
            clock.set(2_025_000); // Join: +25_000 ns (total 75_000 ns)
            crate::submitzones::to(Place::Most); // MostWait starts at 2_025_000
            clock.set(2_075_000); // MostWait: 50_000 ns
        } // enter(Join) drops -> finishes MostWait, CUR becomes None

        // Worker thread class (class 1): 2 transitions via late-helper flag.
        {
            let _worker = LateHelperGuard::set(true);
            clock.set(3_000_000);
            let _sub = crate::submitzones::submission();
            crate::submitzones::to(Place::ObjectSend); // ObjectSend starts at 3_000_000
            clock.set(3_120_000); // ObjectSend: 120_000 ns
            crate::submitzones::to(Place::Snapshots); // Snapshots starts at 3_120_000
            clock.set(3_420_000); // Snapshots: 300_000 ns
        }

        // Advance clock after drop and verify finish closed cleanly (no extra ns).
        clock.set(9_000_000);
        finish();

        let snap = swap_snapshot();
        assert_eq!(snap.phases_ns[0][SubPhase::Join as usize], 75_000);
        assert_eq!(snap.phases_ns[0][SubPhase::WriteWatch as usize], 250_000);
        assert_eq!(snap.phases_ns[0][SubPhase::ShadowRefresh as usize], 400_000);
        assert_eq!(snap.phases_ns[0][SubPhase::HeapFeed as usize], 150_000);
        assert_eq!(snap.phases_ns[0][SubPhase::CmdExecute as usize], 100_000);
        assert_eq!(snap.phases_ns[0][SubPhase::MostWait as usize], 50_000);
        assert_eq!(snap.phases_ns[0][SubPhase::LockWait as usize], 0);
        assert_eq!(snap.phases_ns[1][SubPhase::ObjectSend as usize], 120_000);
        assert_eq!(snap.phases_ns[1][SubPhase::Snapshots as usize], 300_000);
        assert_eq!(snap.phases_ns[1][SubPhase::WriteWatch as usize], 0);
    }

    #[test]
    fn held_wait_counted_only_on_contention() {
        let _sub_lock = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _on = crate::frametime::force_enabled_for_test(true);
        let _ = swap_snapshot();

        // Uncontended try-lock must add 0 ns.
        let m = Arc::new(Mutex::new(0u32));
        {
            let mut g = lock_held(&m);
            *g += 1;
        }
        assert_eq!(
            swap_snapshot().held_wait_ns,
            0,
            "uncontended lock_held must record 0 ns"
        );

        // Contended lock held by another thread must record > 0 ns.
        let ready = Arc::new(Barrier::new(2));
        let m_bg = m.clone();
        let ready_bg = ready.clone();
        let holder = std::thread::spawn(move || {
            let _g = m_bg.lock().unwrap();
            ready_bg.wait();
            std::thread::sleep(Duration::from_millis(12));
        });
        ready.wait();
        let _g = lock_held(&m);
        drop(_g);
        holder.join().unwrap();

        let waited = swap_snapshot().held_wait_ns;
        assert!(
            waited > 0,
            "contended lock_held must record > 0 ns, got {waited}"
        );
    }

    #[test]
    fn feed_lock_wait_counted_only_on_contention() {
        let _sub_lock = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _on = crate::frametime::force_enabled_for_test(true);
        let _ = swap_snapshot();

        // Uncontended try-lock must add 0 ns.
        let m = Arc::new(Mutex::new(0u32));
        {
            let mut g = lock_feed(&m);
            *g += 1;
        }
        assert_eq!(
            swap_snapshot().feed_lock_wait_ns,
            0,
            "uncontended lock_feed must record 0 ns"
        );

        // Contended lock held by another thread must record > 0 ns.
        let ready = Arc::new(Barrier::new(2));
        let m_bg = m.clone();
        let ready_bg = ready.clone();
        let holder = std::thread::spawn(move || {
            let _g = m_bg.lock().unwrap();
            ready_bg.wait();
            std::thread::sleep(Duration::from_millis(12));
        });
        ready.wait();
        let _g = lock_feed(&m);
        drop(_g);
        holder.join().unwrap();

        let waited = swap_snapshot().feed_lock_wait_ns;
        assert!(
            waited > 0,
            "contended lock_feed must record > 0 ns, got {waited}"
        );
    }

    #[test]
    fn other_phases_are_exactly_the_fourteen_summed_into_other() {
        use SubPhase::*;
        let mut snap = Snapshot::default();
        for (i, slot) in snap.phases_ns[1].iter_mut().enumerate() {
            *slot = 1u64 << i;
        }
        let listed = [
            Plan, Blocked, Sweep, Begin, ObjectSend, Preludes, Flush, CardSettle, BufObjScan,
            Sparse, Touches, After, Join, MostWait,
        ];
        let bits = |phases: &[SubPhase]| phases.iter().map(|&p| 1u64 << p as usize).sum::<u64>();
        assert_eq!(SubPhase::OTHER.len(), 14);
        assert_eq!(bits(&SubPhase::OTHER), bits(&listed));
        assert_eq!(snap.other_ns(1), bits(&listed));
        assert_eq!(snap.other_ns(0), 0);
    }

    #[test]
    fn top_other_ranks_three_largest_ties_in_phase_order_skips_zero() {
        use SubPhase::*;
        let mut snap = Snapshot::default();
        // Worker: a phase outside `other` (HeapFeed) is never ranked, however large.
        snap.phases_ns[1][HeapFeed as usize] = 10_000;
        snap.phases_ns[1][Sweep as usize] = 100;
        snap.phases_ns[1][Flush as usize] = 500;
        snap.phases_ns[1][Begin as usize] = 500;
        snap.phases_ns[1][Touches as usize] = 900;
        assert_eq!(
            snap.top_other(1),
            [Some((Touches, 900)), Some((Begin, 500)), Some((Flush, 500))],
            "largest first; a tie keeps phase order (Begin before Flush)"
        );
        // Title: one phase with time, the rest of the three empty.
        snap.phases_ns[0][After as usize] = 7;
        assert_eq!(snap.top_other(0), [Some((After, 7)), None, None]);
        assert_eq!(Snapshot::default().top_other(1), [None, None, None]);
    }

    #[test]
    fn other_phase_names_are_distinct_snake_case() {
        let names: Vec<&str> = SubPhase::OTHER.iter().map(|p| p.name()).collect();
        assert_eq!(
            names,
            [
                "plan",
                "blocked",
                "sweep",
                "begin",
                "object_send",
                "preludes",
                "flush",
                "card_settle",
                "bufobj_scan",
                "sparse",
                "touches",
                "after",
                "join",
                "most_wait",
            ]
        );
    }

    #[test]
    fn background_submitter_classifies_as_worker() {
        let (title_cls, worker_cls) = std::thread::spawn(|| {
            let before = current_thread_class();
            mark_background_submitter();
            let after = current_thread_class();
            (before, after)
        })
        .join()
        .unwrap();
        assert_eq!(title_cls, 0, "unmarked thread should default to title class 0");
        assert_eq!(
            worker_cls, 1,
            "thread marked via mark_background_submitter (e.g. larp-value-wait / larp-late-wait) must classify as worker class 1"
        );
    }
}
