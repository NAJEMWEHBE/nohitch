//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! The clock is a grid on the performance counter (QPC): tick `n` of an
//! event kind is due at the clock's start plus `n` whole intervals plus
//! the offset the title scheduled for that kind ([`schedule`]), all in
//! 128-bit integer arithmetic, so a deadline never drifts from the grid
//! however long the run. A wait sleeps to its absolute deadline on a
//! high-resolution waitable timer of the thread's own (made once per
//! thread, [`sleep_until_qpc`]) and spins the last fraction of a
//! millisecond; where the system has no high-resolution timer it falls back
//! to a plain waitable timer, then to `std::thread::sleep`, with a longer
//! spin. A frame that overran several ticks ends one wait at once (on the
//! last tick that passed) and lets the others go ([`decide`]): the title is
//! never handed a burst of ticks to catch up with.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

struct Clock {
    /// The performance counter at the clock's start.
    start: u64,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(_: This, _output: This, length: u32, _period: u32, _flags: u32) -> HRESULT {
    let interval = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    tracing::info!(?interval, "frame interval: asked by the title");
    // A new interval starts from now, after the last tick handed out.
    let first = LAST.iter().map(|t| t.load(Ordering::Relaxed)).max().unwrap_or(0);
    *clock() = Some(Clock { start: qpc_now(), interval, first });
    INTERVAL_US.store(interval.as_micros() as u64, Ordering::Relaxed);
    S_OK
}

/// The clock's interval in microseconds, kept beside the clock for readers
/// that must not take its lock (the low-priority telemetry thread: one
/// preempted while holding it would stall the title's frame wait).
static INTERVAL_US: AtomicU64 = AtomicU64::new(16_667);

/// The clock's interval now (a sixtieth before the title set one).
fn clock_interval() -> Duration {
    Duration::from_micros(INTERVAL_US.load(Ordering::Relaxed))
}

/// The frame interval the title asked for, in microseconds (a sixtieth
/// before it asked): the target the live telemetry measures frames by.
/// Lock-free.
pub fn interval_us() -> u64 {
    INTERVAL_US.load(Ordering::Relaxed)
}

/// Per event kind (origin, vblank, flip and later kinds): the offset after
/// each tick the title scheduled its events at, in microseconds.
static OFFSET_US: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

/// Device method: events of `kind` happen `offset` microseconds after each
/// tick. Kept per kind; a wait for that kind ends at its tick plus the
/// offset (an offset of an interval or more is held to just under one).
pub(crate) extern "system" fn schedule(_: This, kind: u32, offset: u32, _list: *const u8, _flags: u32) -> HRESULT {
    OFFSET_US[kind_index(kind)].store(offset, Ordering::Relaxed);
    tracing::debug!(kind, offset_us = offset, "frame events: scheduled at an offset after each tick");
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn advance_for_test(frames: u64) -> u64 {
    FRAME.fetch_add(frames, Ordering::Relaxed) + frames
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn kind_index(kind: u32) -> usize {
    (kind as usize).min(LAST.len() - 1)
}

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[kind_index(kind)]
}

/// Where a wait for an event kind stands on the grid ([`plan`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The next tick of the kind that is due after now and after the last
    /// one a wait ended on.
    pub tick: u64,
    /// When it is due, in nanoseconds since the clock's start.
    pub due_ns: u128,
    /// Ticks of the kind that came and went since the last wait for it
    /// ended (a frame that took longer than a tick).
    pub missed: u64,
}

/// The next tick of an event kind after `elapsed_ns` (since the clock's
/// start) on a grid of `interval_ns` with the kind's events `offset_ns`
/// after each tick, and after `last`, the last tick a wait for the kind
/// ended on; `first` is the tick at the clock's start. Pure integer
/// arithmetic: tick `n` is due at exactly `(n - first) * interval + offset`.
pub(crate) fn plan(elapsed_ns: u128, interval_ns: u128, offset_ns: u128, first: u64, last: u64) -> Plan {
    let interval = interval_ns.max(1);
    let offset = offset_ns.min(interval - 1);
    // Ticks whose event time has passed: event `first + k` is due at
    // `k * interval + offset`; the next is the first one after now.
    // Saturating throughout: extreme inputs (a synthetic `u128::MAX` time,
    // a `u64::MAX` last tick) clamp instead of overflowing.
    let next = if elapsed_ns >= offset { ((elapsed_ns - offset) / interval).saturating_add(1) } else { 0 };
    let next = u64::try_from(next).unwrap_or(u64::MAX);
    let tick = first.saturating_add(next).max(last.saturating_add(1));
    let due_ns = u128::from(tick.saturating_sub(first)).saturating_mul(interval).saturating_add(offset);
    let missed = tick.saturating_sub(last.max(first).saturating_add(1));
    Plan { tick, due_ns, missed }
}

/// What a wait does ([`decide`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Decision {
    /// The tick the wait ends on (if it does not time out).
    pub tick: u64,
    /// How long it sleeps, in nanoseconds from now.
    pub wait_ns: u128,
    /// Its time is up before the tick: it returns the time-out.
    pub timed_out: bool,
    /// Ticks passed over and never handed out (an overrun of several).
    pub skipped: u64,
}

/// A wait at `elapsed_ns` with a time-out of `limit_ns`, on the grid of
/// [`plan`]. A blocking wait for an event that has happened since the last
/// wait for it ended (a frame took longer than a tick) ends at once, on
/// the last tick that passed: sleeping on to the next one cost 17 ms of
/// every 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Only
/// that one tick is handed out: the ones before it are skipped, so the next
/// wait sleeps to the next tick on the grid rather than ending at once again
/// (no burst of catch-up frames). Polls (a time-out shorter than the wait)
/// time out as before.
pub(crate) fn decide(
    elapsed_ns: u128,
    interval_ns: u128,
    offset_ns: u128,
    first: u64,
    last: u64,
    limit_ns: u128,
) -> Decision {
    let p = plan(elapsed_ns, interval_ns, offset_ns, first, last);
    let wait = p.due_ns.saturating_sub(elapsed_ns);
    if limit_ns >= wait && p.missed > 0 {
        return Decision { tick: p.tick - 1, wait_ns: 0, timed_out: false, skipped: p.missed - 1 };
    }
    if wait > limit_ns {
        return Decision { tick: p.tick, wait_ns: limit_ns, timed_out: true, skipped: 0 };
    }
    Decision { tick: p.tick, wait_ns: wait, timed_out: false, skipped: 0 }
}

/// Ticks skipped by overruns since the start ([`Decision::skipped`]).
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// Ticks the title's frames overran and were never handed out, since the
/// start.
pub fn skipped_ticks() -> u64 {
    SKIPPED.load(Ordering::Relaxed)
}

/// Device method: blocks until the next tick of `kind` (or the time-out);
/// an origin wait then hands out the new frame's token. Other events keep
/// the token the title passes. Ticks are absolute (start plus whole
/// intervals plus the kind's offset), so lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    larp_tracy::title_thread_name("title: waits for frame events");
    let _ft = crate::frametime::enter(crate::frametime::Bucket::PresentPacing);
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let (decision, start) = {
        let mut clock = clock();
        let c = clock.get_or_insert_with(|| Clock { start: qpc_now(), interval: SIXTIETH, first: 0 });
        let now = qpc_now();
        let elapsed = qpc_to_ns(now.saturating_sub(c.start));
        let offset = u128::from(OFFSET_US[kind_index(kind)].load(Ordering::Relaxed)) * 1_000;
        let d = decide(
            elapsed,
            c.interval.as_nanos(),
            offset,
            c.first,
            last(kind).load(Ordering::Relaxed),
            limit.as_nanos(),
        );
        // The absolute deadline on the counter: now plus the wait, which
        // `decide` took from the grid (or the time-out).
        (d, now)
    };
    // A poll: its time is up before the clock's next tick can come.
    let _timed = crate::framewaits::call(if limit < clock_interval() {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    let slept_us = (decision.wait_ns / 1_000) as u64;
    crate::framewaits::slept(slept_us);
    if decision.wait_ns > 0 {
        let deadline = start.saturating_add(ns_to_qpc(decision.wait_ns));
        if decision.timed_out {
            // A time-out needs no precision: slept, never spun.
            sleep_coarse_until_qpc(deadline);
        } else {
            sleep_until_qpc(deadline);
        }
    }
    let hr = if decision.timed_out {
        TIMEOUT
    } else {
        last(kind).fetch_max(decision.tick, Ordering::Relaxed);
        if decision.skipped > 0 {
            SKIPPED.fetch_add(decision.skipped, Ordering::Relaxed);
        }
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, slept_us);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // The title's frame as it begins one: the origin event's new token.
        larp_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::stall::start();
        crate::reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick = decision.tick,
        skipped = decision.skipped,
        wait_us = slept_us,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(_: This, _token: u64, _kinds: u32, count: *mut u32, _out: *mut u8) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

// --- The high-resolution clock and sleeper -------------------------------

/// The performance counter's ticks per second (fixed at boot).
pub(crate) fn qpc_frequency() -> u64 {
    static FREQUENCY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FREQUENCY.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: writes the frequency into `f`.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
        // Never 0 on any system since Windows XP; 10 MHz is the usual figure.
        if f > 0 { f as u64 } else { 10_000_000 }
    })
}

/// The performance counter now.
pub(crate) fn qpc_now() -> u64 {
    let mut c = 0i64;
    // SAFETY: writes the counter into `c`.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut c) };
    c.max(0) as u64
}

/// Counter ticks as nanoseconds (128-bit: no overflow for any run).
pub(crate) fn qpc_to_ns(ticks: u64) -> u128 {
    counter_to_ns(ticks, qpc_frequency())
}

/// Nanoseconds as counter ticks, rounded up (a deadline is never early).
pub(crate) fn ns_to_qpc(ns: u128) -> u64 {
    ns_to_counter(ns, qpc_frequency())
}

fn counter_to_ns(ticks: u64, frequency: u64) -> u128 {
    u128::from(ticks) * 1_000_000_000 / u128::from(frequency.max(1))
}

fn ns_to_counter(ns: u128, frequency: u64) -> u64 {
    let ticks = (ns * u128::from(frequency.max(1))).div_ceil(1_000_000_000);
    ticks.min(u128::from(u64::MAX)) as u64
}

/// How a thread sleeps: the kind of waitable timer it got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimerKind {
    /// `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` (Windows 10 1803 and later).
    HighResolution,
    /// A plain waitable timer, at the system's timer resolution.
    Plain,
    /// No timer: `std::thread::sleep`.
    None,
}

impl TimerKind {
    /// What is spun rather than slept at the end of a wait, in
    /// nanoseconds: a little over the timer's lateness.
    pub(crate) const fn spin_tail_ns(self) -> u128 {
        match self {
            TimerKind::HighResolution => 1_000_000,
            TimerKind::Plain | TimerKind::None => 2_000_000,
        }
    }
}

/// A thread's own waitable timer, made at its first sleep and closed when
/// the thread ends.
struct Sleeper {
    timer: windows_sys::Win32::Foundation::HANDLE,
    kind: TimerKind,
}

impl Sleeper {
    fn new() -> Sleeper {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };
        for (flags, kind) in [(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TimerKind::HighResolution), (0, TimerKind::Plain)] {
            // SAFETY: an unnamed timer with default security.
            let timer = unsafe { CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), flags, TIMER_ALL_ACCESS) };
            if !timer.is_null() {
                return Sleeper { timer, kind };
            }
        }
        Sleeper { timer: std::ptr::null_mut(), kind: TimerKind::None }
    }

    /// Sleeps `ns` on the timer (at most: the timer may be late, never
    /// early); false if it could not, and nothing was slept.
    fn sleep_ns(&self, ns: u128) -> bool {
        use windows_sys::Win32::System::Threading::{INFINITE, SetWaitableTimer, WaitForSingleObject};
        if self.timer.is_null() {
            return false;
        }
        // Relative due times are negative, in 100 ns units.
        let due = -((ns / 100).clamp(1, i64::MAX as u128) as i64);
        // SAFETY: our own timer; no completion routine.
        unsafe {
            if SetWaitableTimer(self.timer, &due, 0, None, std::ptr::null(), 0) == 0 {
                return false;
            }
            WaitForSingleObject(self.timer, INFINITE);
        }
        true
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        if !self.timer.is_null() {
            // SAFETY: our own handle, closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.timer) };
        }
    }
}

thread_local! {
    static SLEEPER: Sleeper = Sleeper::new();
}

/// The kind of timer this thread sleeps on.
#[cfg(test)]
pub(crate) fn timer_kind() -> TimerKind {
    SLEEPER.with(|s| s.kind)
}

/// Sleeps until the performance counter reaches `deadline`: on the
/// thread's waitable timer to within its spin tail, then spinning (with a
/// yield while more than 200 µs is left). Never returns before the
/// deadline; returns at once if it has passed.
pub(crate) fn sleep_until_qpc(deadline: u64) {
    SLEEPER.with(|sleeper| {
        let tail = sleeper.kind.spin_tail_ns();
        loop {
            let now = qpc_now();
            if now >= deadline {
                return;
            }
            let left = qpc_to_ns(deadline - now);
            if left > tail {
                if !sleeper.sleep_ns(left - tail) {
                    std::thread::sleep(Duration::from_nanos((left - tail).min(u128::from(u64::MAX)) as u64));
                }
                continue;
            }
            if left > 200_000 {
                std::thread::yield_now();
            } else {
                std::hint::spin_loop();
            }
        }
    });
}

/// Sleeps until about `deadline` on the thread's timer with no spin tail
/// (for time-outs, where a little lateness costs nothing and spinning
/// would burn a core): never before it.
pub(crate) fn sleep_coarse_until_qpc(deadline: u64) {
    SLEEPER.with(|sleeper| {
        loop {
            let now = qpc_now();
            if now >= deadline {
                return;
            }
            let left = qpc_to_ns(deadline - now);
            if !sleeper.sleep_ns(left) {
                std::thread::sleep(Duration::from_nanos(left.min(u128::from(u64::MAX)) as u64));
            }
        }
    });
}

/// [`sleep_until_qpc`] for an [`Instant`] (which is the same counter on
/// Windows): sleeps until `at`, never returning before it.
pub(crate) fn sleep_until(at: Instant) {
    let now = Instant::now();
    if at <= now {
        return;
    }
    let deadline = qpc_now().saturating_add(ns_to_qpc((at - now).as_nanos()));
    sleep_until_qpc(deadline);
    // The two clocks are read a moment apart: make sure of `at` itself.
    while Instant::now() < at {
        std::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u128 = 1_000_000;
    const I60: u128 = 16_666_667;

    #[test]
    fn plan_saturates_on_extreme_inputs() {
        // A synthetic u128::MAX time at a 1 ns grid: the tick clamps to u64::MAX.
        let p = plan(u128::MAX, 1, 0, 0, 0);
        assert_eq!(p.tick, u64::MAX);
        assert_eq!(p.due_ns, u128::from(u64::MAX));
        // The last tick at u64::MAX: no overflow on `last + 1`.
        let p = plan(0, I60, 0, 0, u64::MAX);
        assert_eq!(p.tick, u64::MAX);
        assert_eq!(p.missed, 0);
        // A first tick at u64::MAX with a huge time: no overflow on `first + next`.
        let p = plan(u128::MAX, u128::MAX, u128::MAX, u64::MAX, u64::MAX);
        assert_eq!(p.tick, u64::MAX);
        // An enormous interval with an enormous tick: due time saturates.
        let p = plan(0, u128::MAX, 0, 0, u64::MAX - 1);
        assert_eq!(p.due_ns, u128::MAX);
    }

    #[test]
    fn plan_is_the_next_grid_tick_after_now() {
        // At the start: tick 1, one interval away.
        assert_eq!(plan(0, I60, 0, 0, 0), Plan { tick: 1, due_ns: I60, missed: 0 });
        // Just before and just after a tick.
        assert_eq!(plan(I60 - 1, I60, 0, 0, 0).tick, 1);
        assert_eq!(plan(I60, I60, 0, 0, 0).tick, 2);
        // After the last tick a wait ended on, even if now is earlier (a
        // wait woken a little early never lets the next end on the same tick).
        assert_eq!(plan(0, I60, 0, 0, 5).tick, 6);
        assert_eq!(plan(0, I60, 0, 0, 5).due_ns, 6 * I60);
        // Ticks go on across a new interval's start (`first`).
        let p = plan(MS, 8 * MS, 0, 100, 100);
        assert_eq!((p.tick, p.due_ns, p.missed), (101, 8 * MS, 0));
    }

    #[test]
    fn deadlines_never_drift_over_a_long_run() {
        // A million ticks of 59.94 Hz (16,683,350 ns): the deadline of tick n
        // is exactly n intervals, with no rounding piling up.
        let interval = 16_683_350u128;
        let n = 1_000_000u64;
        let p = plan(u128::from(n - 1) * interval + 5, interval, 0, 0, n - 1);
        assert_eq!(p.tick, n);
        assert_eq!(p.due_ns, u128::from(n) * interval);
        // Counter round trips never come back early.
        for f in [10_000_000u64, 3_579_545, 24_000_000, 1_000_000_000] {
            for ns in [0u128, 1, 999, 16_666_667, 3_600 * 1_000_000_000] {
                assert!(counter_to_ns(ns_to_counter(ns, f), f) >= ns, "{f} {ns}");
            }
        }
    }

    #[test]
    fn schedule_offsets_move_each_kind_off_the_tick() {
        // Events 4 ms after each tick: at 1 ms the event of tick 0 has not
        // happened yet... but tick 0 is the start, already handed out
        // (`last`), so tick 1 at 16.67 + 4 ms.
        let p = plan(MS, I60, 4 * MS, 0, 0);
        assert_eq!((p.tick, p.due_ns), (1, I60 + 4 * MS));
        // Between a tick and its offset event: the event is still to come.
        let p = plan(I60 + MS, I60, 4 * MS, 0, 0);
        assert_eq!((p.tick, p.due_ns), (1, I60 + 4 * MS));
        // Past it: the next one.
        let p = plan(I60 + 5 * MS, I60, 4 * MS, 0, 1);
        assert_eq!((p.tick, p.due_ns), (2, 2 * I60 + 4 * MS));
        // An offset of an interval or more is held to just under one.
        let p = plan(0, I60, 10 * I60, 0, 0);
        assert_eq!(p.due_ns, I60 + I60 - 1);
    }

    #[test]
    fn an_overrun_of_many_ticks_ends_one_wait_at_once_then_paces_again() {
        // The last wait ended on tick 10; the frame then took 5.5 intervals.
        let elapsed = 15 * I60 + I60 / 2;
        let blocking = 1_000 * MS;
        let d = decide(elapsed, I60, 0, 0, 10, blocking);
        // Ends at once on the last tick that passed (15), skipping 11..14.
        assert_eq!(d, Decision { tick: 15, wait_ns: 0, timed_out: false, skipped: 4 });
        // The next wait (now `last` = 15, a moment later) sleeps to tick 16:
        // no second immediate return, no burst.
        let d = decide(elapsed + 1_000, I60, 0, 0, 15, blocking);
        assert_eq!(d.tick, 16);
        assert!(!d.timed_out && d.skipped == 0);
        assert_eq!(d.wait_ns, 16 * I60 - (elapsed + 1_000));
        // A one-tick overrun skips nothing.
        let d = decide(11 * I60 + 1, I60, 0, 0, 10, blocking);
        assert_eq!(d, Decision { tick: 11, wait_ns: 0, timed_out: false, skipped: 0 });
    }

    #[test]
    fn a_poll_times_out_without_taking_a_tick() {
        // A 0 ms poll in the middle of an interval.
        let d = decide(I60 / 2, I60, 0, 0, 0, 0);
        assert!(d.timed_out);
        assert_eq!(d.wait_ns, 0);
        // A 5 ms poll sleeps its 5 ms and times out.
        let d = decide(I60 / 2, I60, 0, 0, 0, 5 * MS);
        assert_eq!((d.timed_out, d.wait_ns), (true, 5 * MS));
        // A time-out that covers the wait: it ends on the tick.
        let d = decide(I60 / 2, I60, 0, 0, 0, 20 * MS);
        assert_eq!((d.timed_out, d.tick, d.wait_ns), (false, 1, I60 - I60 / 2));
    }

    #[test]
    fn a_lagging_kind_after_a_new_interval_does_not_count_old_ticks_as_missed() {
        // The origin reached tick 50 and a new interval started there; the
        // vblank kind last ended on 10, under the old clock.
        let d = decide(MS, I60, 0, 50, 10, 1_000 * MS);
        assert_eq!(d.tick, 51);
        assert!(d.wait_ns > 0 && d.skipped == 0);
    }

    #[test]
    fn the_thread_has_a_timer_and_sleeps_are_never_early() {
        // Windows 10 1803+ (every supported system) has the high-resolution
        // timer; a plain one is the fallback.
        assert_ne!(timer_kind(), TimerKind::None);
        // Never early, whatever the load (how late depends on the machine:
        // a contended core is not this test's business).
        for ms in [0u64, 1, 3] {
            let target = qpc_now() + ns_to_qpc(u128::from(ms) * MS);
            sleep_until_qpc(target);
            let now = qpc_now();
            assert!(now >= target, "woke {} ticks early", target - now);
            let target = qpc_now() + ns_to_qpc(u128::from(ms) * MS);
            sleep_coarse_until_qpc(target);
            let now = qpc_now();
            assert!(now >= target, "coarse: woke {} ticks early", target - now);
        }
        // A deadline already past returns without sleeping.
        sleep_until_qpc(qpc_now().saturating_sub(1_000));
        sleep_coarse_until_qpc(0);
        let at = Instant::now() + Duration::from_millis(2);
        sleep_until(at);
        assert!(Instant::now() >= at);
    }

    #[test]
    fn a_grid_of_sleeps_keeps_to_the_grid_after_a_late_wake() {
        // Absolute deadlines: a wake-up held up by a long stall (here a
        // 20 ms stall after frame 5 of a 4 ms grid) lets the following
        // deadlines pass at once, so the run ends on the grid, not 20 ms
        // past it as relative sleeps would; and no wake is ever early.
        let interval = 4 * MS;
        let start = qpc_now();
        let mut already_past = 0;
        for n in 1..=30u128 {
            if n == 6 {
                std::thread::sleep(Duration::from_millis(20));
            }
            let deadline = start + ns_to_qpc(n * interval);
            // The deadline is on the grid, not "now plus an interval": after
            // the stall, the next ones have already passed and are not slept.
            if qpc_now() >= deadline {
                already_past += 1;
            }
            sleep_until_qpc(deadline);
            assert!(qpc_now() >= deadline, "frame {n} woke early");
        }
        // The 20 ms stall covers about five 4 ms deadlines: at least the
        // first after it had passed (relative sleeps never have one).
        assert!(already_past >= 1, "no deadline was already past after a 20 ms stall");
        assert!(qpc_to_ns(qpc_now() - start) >= 30 * interval);
    }
}
