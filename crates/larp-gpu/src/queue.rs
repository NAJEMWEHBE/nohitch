//! Command queues. Submitted lists run on the host GPU and are waited for,
//! so fence signals complete at once.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUEUE, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const QUEUE_IIDS: [Iid; 4] = [
    guid(
        0x0ec870a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDesc {
    kind: u32,
    priority: i32,
    flags: u32,
    nodes: u32,
}

/// The title reads the list type right after the header.
#[repr(C)]
struct Queue {
    object: Object,
    kind: u32,
    desc: QueueDesc,
    /// What the queue was given after a wait for a fence that had not been
    /// reached, in order; it runs when the fence gets there.
    held: std::sync::Mutex<Vec<Held>>,
}
const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

/// A fence a held entry names, with a reference of its own while the entry
/// is held: the title may let go of the fence before the queue reaches it.
struct FenceRef(usize);

impl FenceRef {
    fn new(fence: This) -> FenceRef {
        crate::object::add_ref(fence);
        FenceRef(fence as usize)
    }

    #[cfg(test)]
    fn dummy_for_test() -> FenceRef {
        FenceRef(0)
    }

    fn this(&self) -> This {
        self.0 as This
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        #[cfg(test)]
        if self.0 == 0 {
            return;
        }
        // SAFETY: a fence of ours, alive through the reference taken in
        // `new`; its release is slot 2 of its table.
        unsafe {
            let table = *(self.0 as *const *const *const ());
            let release: extern "system" fn(This) -> u32 = std::mem::transmute(*table.add(2));
            release(self.this());
        }
    }
}

impl std::fmt::LowerHex for FenceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::LowerHex::fmt(&self.0, f)
    }
}

/// One thing a waiting queue holds back.
enum Held {
    /// The queue waits for the fence to reach the value.
    Wait(FenceRef, u64),
    /// A list of the next submission waits for a memory value.
    Value(crate::list::ValueWait),
    /// A submission: the lists' host sides, taken from the title's lists
    /// (which it may reset meanwhile), and the order they run in; per
    /// host queue (`crate::queues`) the fence value from which the card has
    /// run what came before the bottom-of-pipe write that met a wait before
    /// it ([`value_met`]; 0: none); and an optional [`crate::host::SubmitTicket`]
    /// (`None` on the default-off path, `Some` when async submit is enabled)
    /// keeping retired objects and FIFO consumers alive until this held run
    /// finishes or is cancelled.
    Run(
        Vec<crate::list::Detached>,
        Vec<usize>,
        [u64; 2],
        Option<crate::host::SubmitTicket>,
    ),
    /// A signal of the queue's, due after what it holds before it.
    Signal(FenceRef, u64),
}

/// The queues that hold something (their addresses). A queue is taken off
/// it and freed with this lock and [`RELEASING`] held ([`release`]): who
/// reads a queue through it holds one of the two.
static WAITING: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// One pass of [`release_held`] at a time. A queue's own submissions keep
/// their order without it: a pass holds the queue's `held` lock from
/// taking a submission off its front until the submission is sent, so a
/// second pass cannot send the one behind it first. What it orders is the
/// pass's last word, [`STANDS_AT_VALUE`]: each pass says whether a queue
/// is left standing at an unmet memory value, and with two passes at once
/// an older pass's "no" could land after a newer pass's "yes", and the
/// watcher ([`watch_values`]) would sleep while a queue stands at the gate.
/// It is held for the whole pass, waits for the card included, and is not
/// narrowed: every wait for the card inside a pass is also under the host's
/// submission lock (a submission sent or waited for, a settle for a value
/// wait), which any caller that could send work needs as well, so a
/// narrower lock would free no one to send. It also keeps a queue from
/// being freed while a pass reads it from its copy of [`WAITING`]
/// ([`release`]).
static RELEASING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Who waits to take [`RELEASING`] ([`RELEASE_WAITED`]'s places).
#[derive(Clone, Copy)]
pub(crate) enum Releaser {
    /// The title's queue calls: a submission, a wait, the release of a
    /// queue.
    Queue = 0,
    /// The title's present.
    Present = 1,
    /// A fence set at once by a signal (`crate::fence`): the title's
    /// signal on the fence, or a queue's that nothing holds back.
    Fence = 2,
    /// The thread that looks at the queues after a landing
    /// (`crate::host`).
    Helper = 3,
    /// The thread that watches the memory value a queue stands at
    /// ([`watch_values`]).
    Watcher = 4,
}

/// Since the last frame-rate line: microseconds spent waiting to take
/// [`RELEASING`], by [`Releaser`].
static RELEASE_WAITED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// [`RELEASING`], taken for `by`, its wait counted.
fn releasing(by: Releaser) -> std::sync::MutexGuard<'static, ()> {
    let waiting = std::time::Instant::now();
    let one = lock(&RELEASING);
    RELEASE_WAITED[by as usize].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
    one
}

/// For the frame-rate line: [`RELEASE_WAITED`] since the last one, and
/// zeroed.
pub(crate) fn release_waited() -> [u64; 5] {
    RELEASE_WAITED.each_ref().map(|w| w.swap(0, Ordering::Relaxed))
}

/// Whether a queue stands at a wait for a memory value that is not met
/// ([`release_held`] says so each time it has looked), and the word for the
/// thread that watches such memory ([`watch_values`]).
static STANDS_AT_VALUE: (std::sync::Mutex<bool>, std::sync::Condvar) =
    (std::sync::Mutex::new(false), std::sync::Condvar::new());

/// Lock-free mirror of [`STANDS_AT_VALUE`] (written only while holding
/// `STANDS_AT_VALUE.0`) so [`watch_values`] can exit its spin/yield/timer
/// waiter immediately when another thread resolves the wait.
static STANDS_FLAG: AtomicBool = AtomicBool::new(false);

/// Reusable per-thread high-resolution Windows waitable timer
/// (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) with clean fallback to a standard
/// waitable timer or `std::thread::sleep`.
struct HighResTimer {
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(test)]
    high_res: bool,
}

impl HighResTimer {
    fn new() -> Self {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CREATE_WAITABLE_TIMER_MANUAL_RESET, CreateWaitableTimerExW,
            TIMER_ALL_ACCESS,
        };
        // SAFETY: creating an unnamed local high-resolution waitable timer.
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION | CREATE_WAITABLE_TIMER_MANUAL_RESET,
                TIMER_ALL_ACCESS,
            )
        };
        if !handle.is_null() {
            return Self {
                handle,
                #[cfg(test)]
                high_res: true,
            };
        }
        // Fallback for older Windows builds without CREATE_WAITABLE_TIMER_HIGH_RESOLUTION.
        // SAFETY: creating an unnamed local waitable timer.
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_MANUAL_RESET,
                TIMER_ALL_ACCESS,
            )
        };
        Self {
            handle,
            #[cfg(test)]
            high_res: false,
        }
    }

    fn sleep(&self, duration: std::time::Duration) {
        if duration.is_zero() {
            return;
        }
        if !self.handle.is_null() {
            use windows_sys::Win32::System::Threading::{INFINITE, SetWaitableTimerEx, WaitForSingleObject};
            // Win32 relative due time is expressed in negative 100-nanosecond ticks.
            let ticks_100ns = (duration.as_nanos() / 100).max(1).min(i64::MAX as u128) as i64;
            let due_time = -ticks_100ns;
            // SAFETY: `self.handle` is a valid timer handle owned by this thread;
            // `lPeriod = 0` and `tolerabledelay = 0` are required for high-resolution timers.
            let ok = unsafe {
                SetWaitableTimerEx(
                    self.handle,
                    &due_time,
                    0,
                    None,
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                )
            };
            if ok != 0 {
                // SAFETY: waiting on our own valid timer handle.
                unsafe { WaitForSingleObject(self.handle, INFINITE) };
                return;
            }
        }
        std::thread::sleep(duration);
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: closing the timer handle owned exclusively by this struct.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

fn high_res_sleep(duration: std::time::Duration) {
    thread_local! {
        static TIMER: HighResTimer = HighResTimer::new();
    }
    TIMER.with(|timer| timer.sleep(duration));
}

/// Configuration for the tiered hybrid waiter used to poll CPU-written GPU
/// memory gates without incurring 1-2 ms Windows `Sleep(1)` stalls or burning
/// 100% CPU on long waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HybridWaitConfig {
    /// Phase 1: short `std::hint::spin_loop()` budget for sub-50 us gates.
    pub(crate) spin_budget: std::time::Duration,
    /// Phase 2: `std::thread::yield_now()` budget to yield the core to a
    /// runnable producer before falling back to a kernel timer wait.
    pub(crate) yield_budget: std::time::Duration,
    /// Phase 3: high-resolution waitable timer step for long waits.
    pub(crate) timer_step: std::time::Duration,
}

/// Default tiered wait profile for [`watch_values`].
const VALUE_WAIT_CONFIG: HybridWaitConfig = HybridWaitConfig {
    spin_budget: std::time::Duration::from_micros(50),
    yield_budget: std::time::Duration::from_micros(150),
    timer_step: std::time::Duration::from_micros(100),
};

/// Result and phase counters from [`wait_until`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WaitOutcome {
    pub(crate) ready: bool,
    pub(crate) spins: u64,
    pub(crate) yields: u64,
    pub(crate) sleeps: u64,
}

/// Waits until `ready()` returns `true` (or `timeout` expires) using a tiered
/// hybrid strategy: immediate check -> `spin_loop()` phase -> `yield_now()`
/// phase -> reusable per-thread high-resolution waitable timer sleeps.
pub(crate) fn wait_until(
    config: HybridWaitConfig,
    timeout: Option<std::time::Duration>,
    mut ready: impl FnMut() -> bool,
) -> WaitOutcome {
    let mut outcome = WaitOutcome { ready: false, spins: 0, yields: 0, sleeps: 0 };
    if ready() {
        outcome.ready = true;
        return outcome;
    }
    let start = std::time::Instant::now();
    let expired = |elapsed: std::time::Duration| timeout.is_some_and(|limit| elapsed >= limit);
    let spin_end = config.spin_budget;
    let yield_end = config.spin_budget.saturating_add(config.yield_budget);

    // Tier 1: short spin_loop() phase for sub-50 us gates.
    const SPIN_BATCH: u32 = 8;
    while !spin_end.is_zero() {
        let elapsed = start.elapsed();
        if expired(elapsed) {
            outcome.ready = ready();
            return outcome;
        }
        if elapsed >= spin_end {
            break;
        }
        for _ in 0..SPIN_BATCH {
            std::hint::spin_loop();
        }
        outcome.spins += u64::from(SPIN_BATCH);
        if ready() {
            outcome.ready = true;
            return outcome;
        }
    }

    // Tier 2: yield_now() phase so a runnable producer on this core can complete.
    while !config.yield_budget.is_zero() {
        let elapsed = start.elapsed();
        if expired(elapsed) {
            outcome.ready = ready();
            return outcome;
        }
        if elapsed >= yield_end {
            break;
        }
        std::thread::yield_now();
        outcome.yields += 1;
        if ready() {
            outcome.ready = true;
            return outcome;
        }
    }

    // Tier 3: reusable per-thread high-resolution waitable timer sleeps.
    loop {
        let elapsed = start.elapsed();
        if expired(elapsed) {
            outcome.ready = ready();
            return outcome;
        }
        let step = match timeout {
            Some(limit) => config.timer_step.min(limit.saturating_sub(elapsed)),
            None => config.timer_step,
        };
        if step.is_zero() {
            outcome.ready = ready();
            return outcome;
        }
        high_res_sleep(step);
        outcome.sleeps += 1;
        if ready() {
            outcome.ready = true;
            return outcome;
        }
    }
}

/// Non-blocking probe of whether any waiting queue currently stands at a
/// memory-value wait whose memory already holds the target value.
/// Runs with `try_lock` only (never takes [`RELEASING`], never blocks).
fn any_value_wait_met() -> bool {
    WAITING.try_lock().is_ok_and(|waiting| {
        waiting.iter().any(|&q| {
            // SAFETY: a live queue: one is freed and taken off the list with the list locked ([`release`]).
            let held = unsafe { &(*(q as *const Queue)).held };
            held.try_lock().is_ok_and(|held| matches!(held.first(), Some(Held::Value(wait)) if wait.met()))
        })
    })
}

/// The thread that reads the memory value a queue stands at, while one
/// does, and has the queues looked at once it is met.
///
/// A queue's wait for a memory value is the card's on the console: the
/// card goes on when the value is there, whoever stored it. The title
/// stores one such value with its CPU, with no call of ours behind the
/// store: its CPU gate word, by a job that nothing on its CPU waits for.
/// Everything else that
/// looks at the queues is a call of the title's or a landing of ours
/// ([`release_held`]'s callers), and the title need not make one: its
/// render thread, in a synchronous texture read-back, submits and then
/// spins on its fence's memory, the signal of which the queue holds behind
/// the gate's wait. With the store after the last look, no frame followed
/// (five runs, the first frame of the world at a cap of
/// 60).
fn watch_values() {
    crate::submitphase::mark_background_submitter();
    crate::host::background_frame_thread();
    loop {
        {
            let mut stands = lock(&STANDS_AT_VALUE.0);
            while !*stands {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                stands = STANDS_AT_VALUE.1.wait(stands).unwrap_or_else(|e| e.into_inner());
            }
        }
        // Poll outside [`RELEASING`] using the tiered hybrid waiter: fast spin
        // for sub-50 us CPU gates, yield, then high-resolution waitable timer.
        let mut met = false;
        let _ = wait_until(VALUE_WAIT_CONFIG, None, || {
            if !STANDS_FLAG.load(Ordering::Acquire) {
                return true;
            }
            if any_value_wait_met() {
                met = true;
                return true;
            }
            false
        });
        if met {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            let seen = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
            if seen <= 4 || seen.is_power_of_two() {
                tracing::debug!(
                    times = seen,
                    "queues: a memory value a queue stood at was stored with no call behind it; the queues are looked at"
                );
            }
            release_held(false, Releaser::Watcher);
        }
    }
}

/// Says whether a queue stands at an unmet wait for a memory value
/// ([`STANDS_AT_VALUE`]), and starts the thread that watches for it.
fn stands_at_value(stands: bool) {
    let mut now = lock(&STANDS_AT_VALUE.0);
    if *now == stands {
        return;
    }
    *now = stands;
    STANDS_FLAG.store(stands, Ordering::Release);
    drop(now);
    if stands {
        static WATCHER: std::sync::Once = std::sync::Once::new();
        WATCHER.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("larp-value-wait".into()).spawn(watch_values) {
                tracing::warn!(error = %e, "queues: no thread to watch the memory values they wait for");
            }
        });
        STANDS_AT_VALUE.1.notify_one();
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

// Queues wait for fences, and a list is cut into host lists at its waits
// for memory values (`crate::list::cut`): a queue runs a submission part by
// part ([`submit_cut`]), standing at each wait until the value is in
// memory, with everything recorded before the wait run and its
// bottom-of-pipe writes done, as on the console.
//
// Holding a submission whole made the title's queues wait for each other:
// a graphics submission was held for a value a compute list writes, and
// that compute list for a value an earlier list of the same graphics
// submission writes. Nothing moved until the present forced it, and the
// title reached its present only after waiting about 2.5 s, every frame
// (four runs: 2.4-2.9 s from the last submission to the present call,
// 13-32 ms before waits were honoured; the frame's main graphics
// submissions, 88 lists, ran forced, the compute lists before them).
// Held list by list a wait still held its whole list: the title's lists
// are chains of jobs, each behind a wait for a value another queue's list
// writes in the middle of its own chain (one frame: a compute
// list of 433 commands with 13 waits; graphics lists of the form "341
// dispatches, wait, draws"), so two lists each waited for a write behind
// the other's wait and only the present moved them, in the wrong order.
//
// A present runs what queues still hold: a wait is not kept across frames.

/// A submission to a queue whose lists are cut at their waits.
/// The lists before the first one that waits run at once if the queue
/// holds nothing; the rest goes behind what the queue holds, part by part
/// (`crate::list::detach_parts`): the waits of a part, then its host
/// lists. [`release_held`] runs the queue's line as far as the values are
/// there, now and whenever a submission has run.
fn submit_cut(this: This, lists: &[This]) {
    let Some(host) = crate::host::host() else {
        return;
    };
    if crate::host::late()
        && async_submit_enabled()
        && let Some(worker) = submit_worker()
    {
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || {
            let named: Vec<String> = lists
                .iter()
                .map(|&l| match crate::list::host_list(l) {
                    Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                    None => format!("title {l:?}"),
                })
                .collect();
            format!(
                "SUBMIT queue kind {:?} async lists {named:?}",
                Some(queue(this).kind),
            )
        });
        // An upscaler dispatch among them is the one the next present's frame
        // generation goes by, recorded before detaching while the title list
        // pointers are valid.
        crate::dlssfg::submitted(lists);
        // Take the host sides (and any memory-value waits) on the title thread
        // so the title may immediately reset its lists once this call returns.
        let parts = crate::list::detach_parts(lists);
        enqueue_execute(worker, this, queue(this).kind, lists.len(), parts);
        return;
    }
    let first = if crate::submitphase::lock_held(&queue(this).held).is_empty() {
        lists
            .iter()
            .position(|&l| crate::list::cut_list(l))
            .unwrap_or(lists.len())
    } else {
        0
    };
    #[cfg(feature = "diagnostics")]
    crate::capture::op(this as usize, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {:?} held {} lists {named:?} (the first {first} run at once, the rest part by part)",
            Some(queue(this).kind),
            first < lists.len()
        )
    });
    if first > 0 && crate::host::late() {
        // Sent to the card and not waited for: their host sides are taken
        // from the title's lists (which it may reset before they have run)
        // and come back, with their tables' slots, when they are settled.
        let (taken, order) = crate::list::detach(&lists[..first]);
        host.execute_late(taken, order, crate::queues::for_kind(queue(this).kind), [0; 2]);
    } else if first > 0 {
        let now: Vec<_> = lists[..first]
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&now);
        // They have run: their descriptor tables' slots are free again, as
        // on the path without cuts ([`execute`]). This path replaced that
        // one without the call, so the lists that run at once kept their
        // slots until the title's reset and the ring ran out as before
        // (one run: 3,143 of 15,942 tables refused in one frame).
        crate::list::tables_done(&lists[..first]);
    }
    // An upscaler dispatch among them is the one the next present's frame
    // generation goes by, whether its list runs now or is held at a wait:
    // the present runs what the queues still hold before it shows anything.
    crate::dlssfg::submitted(lists);
    if first < lists.len() {
        let parts = crate::list::detach_parts(&lists[first..]);
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::debug!(
                kind = queue(this).kind,
                lists = lists.len(),
                run_at_once = first,
                parts = parts.len(),
                waits = parts.iter().map(|p| p.0.len()).sum::<usize>(),
                "queues: a submission is given to its queue part by part (its lists wait for memory values)"
            );
        }
        enqueue_legacy_held_parts(this, parts);
    }
    // What ran may be what another queue waits for, and what was just
    // given to the queue may be free to run already.
    release_held(false, Releaser::Queue);
}

/// Pushes cut parts onto `this.held` on the synchronous / legacy path.
/// On the default-off path (`LARP_ASYNC_SUBMIT` unset), `reserve_if_active()`
/// returns `None` so no lifetime reservation, lock, or counter update runs.
fn enqueue_legacy_held_parts(this: This, parts: crate::list::Parts) {
    {
        let mut held = crate::submitphase::lock_held(&queue(this).held);
        for (waits, taken, order) in parts {
            held.extend(waits.into_iter().map(Held::Value));
            held.push(Held::Run(
                taken,
                order,
                [0; 2],
                crate::host::SubmitTicket::reserve_if_active(),
            ));
        }
    }
    let mut waiting = lock(&WAITING);
    if !waiting.contains(&(this as usize)) {
        waiting.push(this as usize);
    }
}

/// Adds `what()` to what the queue holds, if it holds anything (it waits
/// for a fence): whether it was added.
fn hold(this: This, what: impl FnOnce() -> Held) -> bool {
    if this.is_null() {
        return false;
    }
    let mut held = crate::submitphase::lock_held(&queue(this).held);
    if held.is_empty() {
        return false;
    }
    held.push(what());
    true
}

/// Runs what waiting queues hold as far as their fences have been reached
/// (`all`: all of it), each queue's in the order it was given. Called
/// where a fence may have moved: after a signal and after a submission (a
/// list's bottom-of-pipe write may be into a fence), never from inside
/// one. `by` says who calls, for the count of waits to take
/// [`RELEASING`].
pub(crate) fn release_held(all: bool, by: Releaser) {
    release_held_with(all, by, |kind, lists, order, after| {
        if crate::host::late()
            && let Some(host) = crate::host::host()
        {
            // Not waited for: the host keeps the lists
            // until they are settled.
            host.execute_late(lists, order, crate::queues::for_kind(kind), after);
        } else {
            let _ = after;
            let ran = {
                let runs: Vec<&crate::host::HostList> =
                    order.iter().map(|&i| lists[i].host()).collect();
                match crate::host::host() {
                    Some(host) => {
                        host.execute(&runs);
                        true
                    }
                    None => false,
                }
            };
            // They have run: their host lists are used again.
            if ran {
                crate::list::recycle(lists, &order);
            }
        }
    });
}

fn release_held_with(
    all: bool,
    by: Releaser,
    mut run_part: impl FnMut(u32, Vec<crate::list::Detached>, Vec<usize>, [u64; 2]),
) {
    if lock(&WAITING).is_empty() {
        return;
    }
    let _ft = crate::frametime::enter(crate::frametime::Bucket::Submission);
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Release);
    let _one = releasing(by);
    let _in_release = InReleaseHeldGuard::enter();
    // Whether a queue is left standing at a memory value: the last pass
    // over the queues says (it moves nothing).
    let mut at_value;
    loop {
        at_value = false;
        let queues = lock(&WAITING).clone();
        let mut moved = false;
        for q in queues {
            // SAFETY: a live queue: one is freed and taken off the list
            // only with `RELEASING` held, which this pass holds
            // ([`release`]).
            let held = unsafe { &(*(q as *const Queue)).held };
            let mut held = crate::submitphase::lock_held(held);
            loop {
                let met = match held.first() {
                    None => break,
                    Some(Held::Wait(fence, value))
                        if !all && crate::fence::value(fence.this()) < *value =>
                    {
                        break;
                    }
                    Some(Held::Value(wait)) => match value_met(wait) {
                        None if !all => {
                            at_value = true;
                            break;
                        }
                        met => met,
                    },
                    Some(_) => None,
                };
                match held.remove(0) {
                    Held::Wait(..) => {}
                    Held::Value(wait) => {
                        // The part behind the wait goes behind the write
                        // that meets it, on whichever host queue.
                        if let Some(after) = met
                            && let Some(Held::Run(_, _, behind, _)) = held.iter_mut().find(|h| matches!(h, Held::Run(..)))
                        {
                            for (b, a) in behind.iter_mut().zip(after) {
                                *b = (*b).max(a);
                            }
                        }
                        // Passed at a present without being met: what the
                        // queue stood at.
                        if all && met.is_none() {
                            static SEEN: AtomicU64 = AtomicU64::new(0);
                            if SEEN.fetch_add(1, Ordering::Relaxed) < 16 {
                                tracing::warn!(
                                    queue = format_args!("{q:#x}"),
                                    ?wait,
                                    "queues: a wait for a memory value was not met at a present; the queue runs on"
                                );
                            }
                        }
                    }
                    Held::Run(lists, order, after, ticket) => {
                        let _active = ticket.map(crate::host::SubmitTicket::activate);
                        // Diagnostics: the fed heap's check names the
                        // lists a released part (`crate::heapfeed::Released`).
                        #[cfg(feature = "diagnostics")]
                        let _released = crate::heapfeed::Released::part();
                        #[cfg(feature = "diagnostics")]
                        crate::capture::op(q, || {
                            format!(
                                "RUN held submission of {} lists (forced {all})",
                                order.len()
                            )
                        });
                        // Diagnostics: the part behind this one stands at
                        // waits that are met already, so the two could have
                        // been one host submission (one wait for the card,
                        // each range shaders write compared once).
                        #[cfg(feature = "diagnostics")]
                        {
                            let waits = held.iter().take_while(|h| matches!(h, Held::Value(_))).count();
                            if waits > 0
                                && matches!(held.get(waits), Some(Held::Run(..)))
                                && held[..waits].iter().all(|h| matches!(h, Held::Value(w) if w.met()))
                            {
                                crate::copystat::add(crate::copystat::C::PartsTogether, 1);
                            }
                        }
                        // SAFETY: a live queue, as above.
                        let kind = unsafe { (*(q as *const Queue)).kind };
                        run_part(kind, lists, order, after);
                        if all {
                            #[cfg(feature = "diagnostics")]
                            crate::copystat::add(crate::copystat::C::Forced, 1);
                            static ONCE: AtomicBool = AtomicBool::new(false);
                            if !ONCE.swap(true, Ordering::Relaxed) {
                                tracing::warn!(
                                    "queues: a queue still held a submission at a present; its fence was not reached"
                                );
                            }
                        }
                    }
                    // Behind what was sent to the card and not waited
                    // for, if anything was.
                    Held::Signal(fence, value) => {
                        if !crate::host::late_signal(fence.0, value) {
                            crate::fence::set(fence.this(), value);
                        }
                    }
                }
                moved = true;
            }
            if held.is_empty() {
                lock(&WAITING).retain(|&w| w != q);
            }
        }
        if !moved {
            break;
        }
    }
    stands_at_value(at_value);
}

/// What each waiting queue holds, for the stall report (`crate::stall`):
/// its kind, what it stands at with the value there now, and what is
/// behind that. A title thread that waits for a fence a queue holds a
/// signal of, before the present that would run the queue on, waits for
/// good (the title's synchronous texture read-back does, in three runs).
/// Looks without waiting: a lock found held is said.
pub(crate) fn held_report() -> Vec<String> {
    held_report_with_worker(SUBMIT_WORKER.get().and_then(Option::as_ref))
}

fn held_report_with_worker(worker: Option<&SubmitWorker<SubmitOp>>) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(worker) = worker {
        lines.push(worker.status_report());
    }
    let Ok(waiting) = WAITING.try_lock() else {
        lines.push("queues: the list of waiting queues is locked".into());
        return lines;
    };
    for &q in waiting.iter() {
        // SAFETY: a live queue: one is freed and taken off the list with the list locked ([`release`]).
        let queue = unsafe { &*(q as *const Queue) };
        let Ok(held) = queue.held.try_lock() else {
            lines.push(format!("queue {q:#x} kind {}: what it holds is locked", queue.kind));
            continue;
        };
        let stands = match held.first() {
            None => "nothing".to_string(),
            Some(Held::Wait(fence, value)) => {
                format!("a wait for the fence {fence:#x} to reach {value} (now {})", crate::fence::value(fence.this()))
            }
            Some(Held::Value(wait)) => format!("{wait:?} (in memory now: {:?})", wait.now()),
            Some(Held::Run(_, order, _, _)) => format!("a submission of {} lists", order.len()),
            Some(Held::Signal(fence, value)) => format!("a signal of the fence {fence:#x} to {value}"),
        };
        let count = |f: fn(&Held) -> bool| held.iter().filter(|h| f(h)).count();
        let signals: Vec<String> = held
            .iter()
            .filter_map(|h| match h {
                Held::Signal(fence, value) => {
                    Some(format!("{fence:#x} to {value} (now {})", crate::fence::value(fence.this())))
                }
                _ => None,
            })
            .take(4)
            .collect();
        lines.push(format!(
            "queue {q:#x} kind {} stands at {stands}; behind it {} fence waits, {} value waits, {} submissions, {} signals {signals:?}",
            queue.kind,
            count(|h| matches!(h, Held::Wait(..))),
            count(|h| matches!(h, Held::Value(_))),
            count(|h| matches!(h, Held::Run(..))),
            count(|h| matches!(h, Held::Signal(..))),
        ));
    }
    lines
}

/// Whether a queue may pass `wait`: memory holds the value, or, with
/// submissions sent to the card without a wait (`crate::host::late`), it
/// will once those in the air have run. If it may, per host queue the
/// fence value from which the card has run what came before the
/// bottom-of-pipe write that meets it (0: none), which the part behind the
/// wait goes behind.
fn value_met(wait: &crate::list::ValueWait) -> Option<[u64; 2]> {
    if wait.met() {
        return Some([0; 2]);
    }
    if crate::host::late() { crate::host::late_met(wait) } else { None }
}

fn queue<'a>(this: This) -> &'a Queue {
    // SAFETY: called from queue methods only.
    unsafe { &*this.cast::<Queue>() }
}

pub(crate) extern "system" fn create(
    _: This,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "queues: command queue made");
    let queue = Box::new(Queue {
        object: if crate::device::newer() {
            Object::new(&NEWER_FUNCTIONS)
        } else {
            Object::new(&FUNCTIONS)
        },
        kind: desc.kind,
        desc,
        held: Default::default(),
    });
    object::hand_out(QUEUE, queue, iid, &QUEUE_IIDS, out)
}

/// The console's queue description: an engine or pipe and a queue on it
/// in place of PC's priority and node mask.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDescX {
    kind: u32,
    flags: u32,
    engine_or_pipe: u32,
    queue: u32,
}

/// Device method `CreateCommandQueueX`. The host picks engines itself, so
/// the queue is created as on PC.
pub(crate) extern "system" fn create_x(
    this: This,
    desc: *const QueueDescX,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&x) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(desc = ?x, "queues: console command queue made");
    let desc = QueueDesc {
        kind: x.kind,
        priority: 0,
        flags: x.flags,
        nodes: 1,
    };
    create(this, &desc, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUEUE,
        iid,
        object::is(iid, &QUEUE_IIDS).then_some(this),
        out,
    )
}
/// The title's release of a queue reference. The last one frees the queue,
/// which may still be in [`WAITING`]; whoever reads a queue through that
/// list holds [`RELEASING`] (a pass of [`release_held`], from its copy of
/// the list to its end) or the list's own lock (the memory value watcher,
/// the stall report). So the last release takes both, in a pass's order,
/// takes the queue off the list and frees it before either is let go: no
/// one finds it there freed. A release that leaves a reference takes
/// neither.
extern "system" fn release(this: This) -> u32 {
    object::release_boxed_held::<Queue, _>(this, || {
        // Flush any queued async operations that reference `this` before
        // taking `RELEASING` or freeing the `Queue` (no locks held here).
        drain_submit_worker_for(Drainer::QueueRelease);
        let one = releasing(Releaser::Queue);
        // Dropping `Queue.held` below may drop the last `FenceRef` on a held
        // fence while `RELEASING` is held; prevent `fence::release`'s
        // `drain_submit_worker()` from AB-BA deadlocking against `larp-submit`
        // (no queued `SubmitOp` can still reference a fence whose refs hit 0
        // because queued `Signal`/`Wait` ops hold their own `FenceRef`).
        let in_release = InReleaseHeldGuard::enter();
        let mut waiting = lock(&WAITING);
        waiting.retain(|&q| q != this as usize);
        (one, waiting, in_release)
    })
}

/// Runs the lists' host lists and waits for them (decision 0007). A queue
/// that waits for a fence keeps them until the fence is reached.
extern "system" fn execute(this: This, count: u32, lists: *const This) {
    if lists.is_null() {
        return;
    }
    let _ft = crate::frametime::enter(crate::frametime::Bucket::Submission);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Execute);
    if let Some(host) = crate::host::host() {
        // SAFETY: the title passes `count` lists.
        let lists = unsafe { std::slice::from_raw_parts(lists, count as usize) };
        larp_tracy::title_thread_name("title: submits");
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Queue);
        #[cfg(feature = "diagnostics")]
        crate::passes::submitted(
            this as usize,
            if this.is_null() { u32::MAX } else { queue(this).kind },
            lists.iter().flat_map(|&l| crate::list::host_parts(l)),
        );
        if !this.is_null() {
            submit_cut(this, lists);
            return;
        }
        let kept = hold(this, || {
            let (taken, order) = crate::list::detach(lists);
            Held::Run(
                taken,
                order,
                [0; 2],
                crate::host::SubmitTicket::reserve_if_active(),
            )
        });
        // Diagnostics: the order submissions are made in, next to the
        // commands of the frame's `ops` file (which are in recording order).
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || {
            let kind = (!this.is_null()).then(|| queue(this).kind);
            // The lists as the frame's other lines name them (their host sides).
            let named: Vec<String> = lists
                .iter()
                .map(|&l| match crate::list::host_list(l) {
                    Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                    None => format!("title {l:?}"),
                })
                .collect();
            format!("SUBMIT queue kind {kind:?} held {kept} lists {named:?}")
        });
        if kept {
            return;
        }
        let host_lists: Vec<_> = lists
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&host_lists);
        crate::list::tables_done(lists);
        // What the lists wrote at the bottom of the pipe may be a fence
        // another queue waits for.
        release_held(false, Releaser::Queue);
        return;
    }
    let _ = this;
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::warn!(count, "queues: command lists submitted with no host device to run them");
    }
}

/// A present's plane as the title fills it (`frame_submit_thread_main`,
/// 72 bytes each): frame token, the plane's resources, then the part of
/// each that is shown and where on the screen (the title gives the whole
/// of one resource over the whole screen, `crate::planes`) and its colour
/// space.
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const This,
    _source: *const u8,
    _placement: *const u8,
    _colour_space: u32,
    _rest: [u32; 7],
}
const _: () = assert!(std::mem::size_of::<Plane>() == 72);
/// Submission tagged with the frame it belongs to `(count, lists, frame
/// token, flags)`; frames are paced elsewhere, so it runs as a plain one.
extern "system" fn execute_x(this: This, count: u32, lists: *const This, _token: u64, _flags: u32) {
    execute(this, count, lists);
}
/// Signal with sync settings for the top and bottom of the pipe; our
/// submissions are complete when they return, so it signals at once.
extern "system" fn signal2_x(
    this: This,
    fence: This,
    value: u64,
    _bottom: *const u8,
    _top: *const u8,
) -> HRESULT {
    signal(this, fence, value)
}
/// Markers and events only matter to profilers.
extern "system" fn marker(_: This) {}
extern "system" fn signal(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _ft = crate::frametime::enter(crate::frametime::Bucket::Submission);
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Signal);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Signal);
    crate::framewaits::signalled(fence as usize, value);
    if !this.is_null()
        && let Some(worker) = active_submit_worker()
    {
        worker.enqueue(SubmitOp::Signal {
            queue: this as usize,
            fence: FenceRef::new(fence),
            value,
        });
        return S_OK;
    }
    execute_signal_now(this, fence, value)
}

fn execute_signal_now(this: This, fence: This, value: u64) -> HRESULT {
    // A queue that waits signals after what it holds.
    if hold(this, || Held::Signal(FenceRef::new(fence), value)) {
        return S_OK;
    }
    // Behind the submissions sent to the card and not waited for: the
    // fence is set when they are settled.
    if crate::host::late_signal(fence as usize, value) {
        return S_OK;
    }
    let _ = this;
    crate::fence::signal(fence, value)
}
/// From here on the queue runs nothing it is given until `fence` reaches
/// `value`: how the console orders work between queues (the title's
/// compute queue waits for the depth the graphics queue draws). Our
/// submissions run when they are made, so a wait for a value already
/// reached is nothing; otherwise what the queue is given next is held
/// ([`Held`]) until a signal or a list's bottom-of-pipe write gets the
/// fence there.
extern "system" fn wait(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _ft = crate::frametime::enter(crate::frametime::Bucket::FenceWait);
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Wait);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Wait);
    if !this.is_null() {
        if let Some(worker) = active_submit_worker() {
            worker.enqueue(SubmitOp::Wait {
                queue: this as usize,
                fence: FenceRef::new(fence),
                value,
            });
            return S_OK;
        }
        execute_wait_now(this, fence, value);
    }
    let _ = (this, value);
    S_OK
}

fn execute_wait_now(this: This, fence: This, value: u64) {
    let now = crate::fence::value(fence);
    // Whether the title uses this at all (the first calls).
    {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        if CALLS.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::debug!(kind = queue(this).kind, now, value, "queues: a queue is told to wait for a fence");
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::capture::op(this as usize, || format!("WAIT queue kind {} for fence {fence:?} value {value} (now {now})", queue(this).kind));
    let behind = {
        let mut held = crate::submitphase::lock_held(&queue(this).held);
        let behind = !held.is_empty() || now < value;
        if behind {
            held.push(Held::Wait(FenceRef::new(fence), value));
        }
        behind
    };
    if behind {
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::debug!(
                kind = queue(this).kind,
                now,
                value,
                "queues: a queue waits for a fence not reached yet"
            );
        }
    }
    if behind {
        {
            let mut waiting = lock(&WAITING);
            if !waiting.contains(&(this as usize)) {
                waiting.push(this as usize);
            }
        }
        // The fence may have got there meanwhile.
        release_held(false, Releaser::Queue);
    }
}
/// Ticks per second of GPU timestamps (see [`Written::GpuTimestamp`]).
extern "system" fn timestamp_frequency(_: This, out: *mut u64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    unsafe { out.write(TIMESTAMP_FREQUENCY) };
    S_OK
}
const TIMESTAMP_FREQUENCY: u64 = 100_000_000;

/// What a list's bottom-of-pipe write stores when the list has run.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Written {
    Value(u64),
    /// The GPU clock: [`TIMESTAMP_FREQUENCY`] ticks per second since the
    /// process started (our GPU work is done on the CPU's timeline).
    GpuTimestamp,
    /// The CPU's performance counter.
    SystemTimestamp,
    /// The qword at this address of a mapped host buffer the list keeps,
    /// as the list's work left it (a host structure's compacted size).
    Mapped(usize),
    /// The answer of a title query at this address (`crate::query`), as
    /// the lists that counted it left it.
    Answer(usize),
    /// Into the layer's own memory, not the title's (`crate::query`'s
    /// answers): this value.
    Own(u64),
    /// Into the layer's own memory: the qword there plus the one at this
    /// address of a mapped host buffer the list keeps (a host query's
    /// count).
    Add(usize),
}

impl Written {
    /// Stores the low `bytes` (4 or 8) of the value at `at`.
    pub(crate) fn write(self, at: *mut u8, bytes: usize) {
        // The layer's own words: an aligned qword held while the list that
        // writes it is.
        let own = || {
            // SAFETY: as above.
            unsafe { &*at.cast::<std::sync::atomic::AtomicU64>() }
        };
        match self {
            Written::Own(v) => {
                own().store(v, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            Written::Add(from) => {
                // SAFETY: a qword of a mapping the list keeps.
                let n = unsafe { std::ptr::read_volatile(from as *const u64) };
                own().fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            _ => {}
        }
        let value = match self {
            Written::Value(v) => v,
            Written::GpuTimestamp => {
                static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                let elapsed = START.get_or_init(std::time::Instant::now).elapsed();
                (elapsed.as_nanos() / (1_000_000_000 / u128::from(TIMESTAMP_FREQUENCY))) as u64
            }
            Written::SystemTimestamp => system_timestamp(),
            // SAFETY: a mapped buffer the list keeps until its reset.
            Written::Mapped(from) => unsafe { std::ptr::read_volatile(from as *const u64) },
            Written::Answer(from) => crate::query::landed(from),
            Written::Own(_) | Written::Add(_) => return,
        };
        // SAFETY: the title names writable GPU memory (unified with ours).
        unsafe {
            if bytes == 4 {
                at.cast::<u32>().write_unaligned(value as u32);
            } else {
                at.cast::<u64>().write_unaligned(value);
            }
        }
        // Into a live piece's system copy: the piece does not see it
        // (counted).
        #[cfg(feature = "diagnostics")]
        crate::pieces::ours(at as usize, bytes, crate::pieces::Ours::BottomOfPipe);
        // Into the heap fed in the card's memory: likewise.
        crate::heapfeed::layer_wrote(at as usize, bytes);
    }
}

fn system_timestamp() -> u64 {
    let mut count = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut count) };
    count as u64
}

/// Frames presented so far.
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// What runs after each present, on the presenting thread, once the host's
/// Present has returned (`larp-hle` gameinput: the time from a change of
/// pad state to the presents after it).
static ON_PRESENT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Sets what runs after each present.
pub fn on_present(hook: fn()) {
    let _ = ON_PRESENT.set(hook);
}

/// Frames presented so far ([`FRAMES`]).
pub(crate) fn presented() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

/// Shows the planes' first resources in our window, the later planes laid
/// over the first (`crate::planes`).
///
/// shortcut: every plane whole over the whole window, whatever part and
/// placement its parameters give; the sources expected in the common
/// state.
extern "system" fn present(
    _: This,
    planes: u32,
    plane_parameters: *const Plane,
    _parameters: *const u8,
) -> HRESULT {
    larp_tracy::title_thread_name("title: presents");
    let _ft = crate::frametime::enter(crate::frametime::Bucket::PresentPacing);
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Present);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Present);
    drain_submit_worker_for(Drainer::Present);
    #[cfg(feature = "diagnostics")]
    crate::copystat::present_begins();
    #[cfg(feature = "diagnostics")]
    crate::passrec::present_begins();
    // The present is sent ahead too: what waits for a value a flight will
    // write runs behind that flight, and nothing is settled here; what a
    // queue holds runs in its own order before anything is forced.
    if crate::host::late() {
        release_held(false, Releaser::Present);
    }
    // shortcut: what a queue still holds at a present runs now, whatever
    // its fence or memory value: a wait is not kept across frames.
    //
    // On the console the queue that stands at a wait stays there, and the
    // present, posted behind it on the same queue, waits with it. The one
    // wait the title leaves to time is its CPU gate:
    // the frame's
    // graphics lists wait on the GPU for the gate word, which a write-back
    // job stores, and nothing on the title's CPU waits for that job before
    // the present of the same frame is posted. So only time orders the
    // gate's store before the present; on the console the present simply
    // runs once the queue has passed the gate. Serving that faithfully
    // means a present held in the queue behind the wait and made by another
    // thread once the queue reaches it. The layer instead runs, at the
    // present, everything a queue still holds, the wait passed unmet. A
    // run's log shows when it happens: "a wait for a memory value was not
    // met at a present" (each wait passed so, the first 16) and "a queue
    // still held a submission at a present" (once).
    release_held(true, Releaser::Present);
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if frame.is_power_of_two() {
        let (draws, dispatches) = crate::list::take_counts();
        let (drawn, dispatched) = {
            static DRAWN: AtomicU64 = AtomicU64::new(0);
            static DISPATCHED: AtomicU64 = AtomicU64::new(0);
            let since = |last: &AtomicU64, now: u64| now - last.swap(now, Ordering::Relaxed);
            (
                since(&DRAWN, crate::draw::drawn()),
                since(&DISPATCHED, crate::draw::dispatched()),
            )
        };
        tracing::debug!(
            frame,
            draws,
            drawn,
            dispatches,
            dispatched,
            "present: draws and dispatches since the last line, and those run on the host"
        );
        if frame >= 256 {
            let (hits, misses) = crate::shader_cache::counts();
            tracing::debug!(hits, misses, "shaders: from the cache and translated so far");
        }
    }
    crate::capture::frame_drew(frame, crate::draw::drawn());
    #[cfg(feature = "diagnostics")]
    if crate::capture::listed(frame) {
        crate::capture::dump_targets(frame);
    }
    if planes > 0
        // SAFETY: the title passes `planes` plane descriptions.
        && let Some(plane) = unsafe { plane_parameters.as_ref() }
        && plane.count > 0
        && !plane.resources.is_null()
        // SAFETY: the plane lists `count` resources.
        && let resource = unsafe { *plane.resources }
        && let Some((texture, _)) = crate::resource::host_side(resource)
        && let Some(host) = crate::host::host()
    {
        #[cfg(feature = "diagnostics")]
        if crate::capture::listed(frame) {
            tracing::debug!(frame, resource = ?resource, layouts = ?texture.layouts(), "present: a captured frame's picture");
        }
        // The planes after the first, each by its first resource.
        let over: Vec<_> = (1..planes as usize)
            // SAFETY: the title passes `planes` plane descriptions; each
            // lists `count` resources.
            .filter_map(|i| unsafe {
                let plane = &*plane_parameters.add(i);
                (plane.count > 0 && !plane.resources.is_null())
                    .then(|| crate::resource::host_copy(*plane.resources))
                    .flatten()
            })
            .collect();
        let reflex = crate::reflex::present_begin();
        let shown = host.present(&texture, &over, frame);
        crate::reflex::present_end(reflex);
        #[cfg(feature = "diagnostics")]
        blinks(frame, resource, shown);
        #[cfg(not(feature = "diagnostics"))]
        let _ = shown;
    }
    // Diagnostics: the pass recorder's frame, triggers and saves.
    #[cfg(feature = "diagnostics")]
    crate::passrec::presented(frame);
    if let Some(hook) = ON_PRESENT.get() {
        hook();
    }
    // The profiler's frame: from present to present.
    larp_tracy::frame_mark();
    S_OK
}
/// Diagnostics: logs a presented frame that is black after one that was
/// not, with what was presented and how many draws ran since.
#[cfg(feature = "diagnostics")]
fn blinks(frame: u64, resource: This, shown: Option<bool>) {
    static LAST: std::sync::Mutex<(bool, u64, u64)> = std::sync::Mutex::new((false, 0, 0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let drawn = crate::draw::drawn();
    let black = shown.unwrap_or(false);
    let draws = crate::draw::take_frame();
    if black && !last.0 {
        last.2 += 1;
        tracing::debug!(
            frame,
            resource = ?resource,
            draws = drawn - last.1,
            copied = shown.is_some(),
            black_frames = last.2,
            levels = ?crate::capture::recent_levels(),
            "present: a black frame after a frame that was not"
        );
        for d in draws {
            tracing::trace!("present: black frame {frame}, draw: {d}");
        }
        AFTER.store(frame + 6, Ordering::Relaxed);
    }
    // Six frames on: the levels around it (a fade or a single drop).
    static AFTER: AtomicU64 = AtomicU64::new(0);
    if AFTER.load(Ordering::Relaxed) == frame {
        tracing::debug!(frame, levels = ?crate::capture::recent_levels(), "present: levels six frames after the black frame");
    }
    *last = (black, drawn, last.2);
}

extern "system" fn desc(this: This, out: *mut QueueDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(queue(this).desc) };
    }
}

/// The queue methods by their slot in older titles' queues (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, queue 26 (12 as on PC,
/// then console ones).
const METHODS: [(usize, *const ()); 14] = [
    (0, query as *const ()),
    (2, release as *const ()),
    (7, object::parent_device as *const ()), // 0x38
    (10, execute as *const ()),              // 0x50
    (11, marker as *const ()),               // 0x58 set marker
    (12, marker as *const ()),               // 0x60 begin event
    (13, marker as *const ()),               // 0x68 end event
    (14, signal as *const ()),               // 0x70
    (15, wait as *const ()),                 // 0x78
    (16, timestamp_frequency as *const ()),  // 0x80
    (26, desc as *const ()),                 // 0xd0
    // 29 (0xe8) `CopyPageMappingsBatchX`: the title's streaming pager calls
    // it, and it does not run (`crate::pager`); a call is said by the
    // slot's report.
    (30, present as *const ()),              // 0xf0
    (33, execute_x as *const ()),            // 0x108
    (32, signal2_x as *const ()),            // 0x100
];

/// Newer titles' queues have two more methods before Signal, which moved
/// from 0x70 to 0x80: every slot from 0x70 on is two later (taken here as
/// starting exactly at 0x70, the methods before it kept in place).
/// Inferred from the title's calls: Signal 0x80 `(fence,
/// value)`, timestamp frequency 0x90 (title+0x24841a6), suspend and resume
/// 0xb8/0xc0, PresentX 0x100, the frame-token submission 0x118 `(count,
/// lists, token, flags)` (title+0x24821dd).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 14 { slot + 2 } else { slot }
}

/// The table has the newer queues' length, 38 methods (to 0x128): a call of
/// one we do not have is answered and said, not a jump past the table.
const fn queue_table(newer: bool) -> [*const (); 38] {
    let mut f = object::d3d12_object(object::missing_table::<QUEUE, 38>());
    let mut i = 0;
    while i < METHODS.len() {
        let (slot, method) = METHODS[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    f
}

static FUNCTIONS: Table<38> = Table(queue_table(false));
static NEWER_FUNCTIONS: Table<38> = Table(queue_table(true));

thread_local! {
    /// True on a [`SubmitWorker`] thread so re-entrant [`SubmitWorker::drain`]
    /// calls (for example when the worker invokes `settle_now`) return
    /// immediately instead of deadlocking.
    static IN_SUBMIT_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// True while this thread holds [`RELEASING`] inside [`release_held`] or
    /// [`release`]: draining the submit worker while holding `RELEASING` would
    /// AB-BA deadlock because `larp-submit` calls `release_held`.
    static IN_RELEASE_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// True on the host relay lander thread (`host::relay_worker`): draining
    /// `larp-submit` from the relay thread (for example when a landed
    /// `Late::Signal` drops the last reference to a fence) would AB-BA
    /// deadlock when `larp-submit` is waiting inside `Host::settle`.
    static IN_RELAY_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) use crate::submitphase::Drainer;

/// Marks the calling thread as `host::relay_worker` so `drain_submit_worker`
/// never blocks it on `larp-submit`.
pub(crate) fn mark_relay_worker() {
    IN_RELAY_WORKER.with(|flag| flag.set(true));
}

/// Returns whether the calling thread is the `larp-submit` async worker thread.
#[inline]
pub(crate) fn in_submit_worker() -> bool {
    IN_SUBMIT_WORKER.with(std::cell::Cell::get)
}

struct InSubmitWorkerGuard {
    prev: bool,
}

impl InSubmitWorkerGuard {
    fn enter() -> Self {
        let prev = IN_SUBMIT_WORKER.with(|flag| flag.replace(true));
        Self { prev }
    }
}

impl Drop for InSubmitWorkerGuard {
    fn drop(&mut self) {
        IN_SUBMIT_WORKER.with(|flag| flag.set(self.prev));
    }
}

struct InReleaseHeldGuard {
    prev: bool,
}

impl InReleaseHeldGuard {
    fn enter() -> Self {
        let prev = IN_RELEASE_HELD.with(|flag| flag.replace(true));
        Self { prev }
    }
}

impl Drop for InReleaseHeldGuard {
    fn drop(&mut self) {
        IN_RELEASE_HELD.with(|flag| flag.set(self.prev));
    }
}

/// Parses `LARP_ASYNC_SUBMIT`: disabled by default (opt-in); `"1"`, `"true"`, or `"on"` enables it.
fn parse_async_submit_env(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        Some("1") => true,
        Some(v) if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on") => true,
        _ => false,
    }
}

/// Whether offloading queue submissions onto `larp-submit` is enabled
/// (off by default; set `LARP_ASYNC_SUBMIT=1` to opt in).
pub(crate) fn async_submit_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_async_submit_env(std::env::var("LARP_ASYNC_SUBMIT").ok().as_deref()))
}

/// Returns the active `larp-submit` worker if it has already been started by a
/// submission and has not panicked (does not lazily create a host D3D12 device
/// from `Signal`/`Wait`). If the worker previously panicked, drains any
/// leftover ops synchronously before falling back to the legacy path.
fn active_submit_worker() -> Option<&'static SubmitWorker<SubmitOp>> {
    let worker = SUBMIT_WORKER.get().and_then(Option::as_ref)?;
    if worker.has_panicked() {
        worker.drain();
        return None;
    }
    Some(worker)
}

struct WorkerState<Op> {
    /// Queued `(op, weight)` entries in FIFO order (`weight` is the op's
    /// backpressure cost: detached host list count for `Execute`, 1 for
    /// `Signal`/`Wait`).
    queue: std::collections::VecDeque<(Op, usize)>,
    queued_weight: usize,
    in_flight_weight: usize,
    enqueued: u64,
    completed: u64,
    sleeping: bool,
    drain_waiters: usize,
    space_waiters: usize,
    closed: bool,
    panicked: bool,
}

struct WorkerShared<Op> {
    name: String,
    max_queued: usize,
    state: std::sync::Mutex<WorkerState<Op>>,
    handler: std::sync::Mutex<Box<dyn FnMut(Op) + Send>>,
    has_work: std::sync::Condvar,
    drained: std::sync::Condvar,
    space_available: std::sync::Condvar,
    enqueued: AtomicU64,
    completed: AtomicU64,
    panicked: AtomicBool,
    #[cfg(test)]
    record_telemetry: AtomicBool,
}

/// Single-consumer FIFO worker that offloads host submissions off the title's
/// submit thread while preserving strict call order, applying backpressure at
/// `LATE_MOST`, falling back synchronously if the worker ever panics, and
/// providing a fast lock-free [`drain`](Self::drain) barrier.
struct SubmitWorker<Op: Send + 'static> {
    shared: std::sync::Arc<WorkerShared<Op>>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl<Op: Send + 'static> SubmitWorker<Op> {
    fn spawn<F>(
        name: &str,
        on_start: impl FnOnce() + Send + 'static,
        handle: F,
    ) -> std::io::Result<Self>
    where
        F: FnMut(Op) + Send + 'static,
    {
        Self::spawn_bounded(name, crate::host::LATE_MOST, on_start, handle)
    }

    fn spawn_bounded<F>(
        name: &str,
        max_queued: usize,
        on_start: impl FnOnce() + Send + 'static,
        handle: F,
    ) -> std::io::Result<Self>
    where
        F: FnMut(Op) + Send + 'static,
    {
        let shared = std::sync::Arc::new(WorkerShared {
            name: name.to_owned(),
            max_queued: max_queued.max(1),
            state: std::sync::Mutex::new(WorkerState {
                queue: std::collections::VecDeque::new(),
                queued_weight: 0,
                in_flight_weight: 0,
                enqueued: 0,
                completed: 0,
                sleeping: false,
                drain_waiters: 0,
                space_waiters: 0,
                closed: false,
                panicked: false,
            }),
            handler: std::sync::Mutex::new(Box::new(handle)),
            has_work: std::sync::Condvar::new(),
            drained: std::sync::Condvar::new(),
            space_available: std::sync::Condvar::new(),
            enqueued: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            panicked: AtomicBool::new(false),
            #[cfg(test)]
            record_telemetry: AtomicBool::new(name == "larp-submit"),
        });
        let worker_shared = shared.clone();
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || {
            struct ExitGuard<T> {
                shared: std::sync::Arc<WorkerShared<T>>,
                in_flight: std::sync::Arc<AtomicBool>,
            }
            impl<T> Drop for ExitGuard<T> {
                fn drop(&mut self) {
                    IN_SUBMIT_WORKER.with(|flag| flag.set(false));
                    let panicking = std::thread::panicking();
                    let mut state = lock(&self.shared.state);
                    let already_panicked = state.panicked;
                    state.closed = true;
                    if panicking {
                        state.panicked = true;
                        self.shared.panicked.store(true, Ordering::Release);
                        if self.in_flight.swap(false, Ordering::AcqRel) {
                            state.in_flight_weight = 0;
                            state.completed += 1;
                            self.shared
                                .completed
                                .store(state.completed, Ordering::Release);
                        }
                    }
                    let remaining = state.queue.len();
                    drop(state);
                    if panicking && !already_panicked {
                        tracing::error!(
                            worker = %self.shared.name,
                            remaining,
                            "submissions: async submit worker panicked; falling back to synchronous execution on the calling thread"
                        );
                    }
                    self.shared.drained.notify_all();
                    self.shared.space_available.notify_all();
                }
            }

            let drain_remaining_on_panic = |shared: &WorkerShared<Op>,
                                            in_flight: &AtomicBool,
                                            handle: &mut Box<dyn FnMut(Op) + Send>| {
                loop {
                    let next = {
                        let mut state = lock(&shared.state);
                        match state.queue.pop_front() {
                            Some((op, weight)) => {
                                state.queued_weight = state.queued_weight.saturating_sub(weight);
                                state.in_flight_weight = weight;
                                in_flight.store(true, Ordering::Release);
                                Some(op)
                            }
                            None => None,
                        }
                    };
                    let Some(next_op) = next else {
                        break;
                    };
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        (**handle)(next_op);
                    }));
                    in_flight.store(false, Ordering::Release);
                    let mut state = lock(&shared.state);
                    state.in_flight_weight = 0;
                    state.completed += 1;
                    shared.completed.store(state.completed, Ordering::Release);
                }
            };

            let in_flight = std::sync::Arc::new(AtomicBool::new(false));
            IN_SUBMIT_WORKER.with(|flag| flag.set(true));
            let _exit = ExitGuard {
                shared: worker_shared.clone(),
                in_flight: in_flight.clone(),
            };
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(on_start)).is_err() {
                let mut handle = lock(&worker_shared.handler);
                let remaining = {
                    let mut state = lock(&worker_shared.state);
                    state.panicked = true;
                    state.closed = true;
                    worker_shared.panicked.store(true, Ordering::Release);
                    state.queue.len()
                };
                tracing::error!(
                    worker = %worker_shared.name,
                    remaining,
                    "submissions: async submit worker panicked during startup; draining queued ops and falling back to synchronous execution"
                );
                worker_shared.drained.notify_all();
                worker_shared.space_available.notify_all();
                drain_remaining_on_panic(&worker_shared, &in_flight, &mut handle);
                drop(handle);
                return;
            }
            loop {
                let op = {
                    let mut state = lock(&worker_shared.state);
                    loop {
                        if let Some((op, weight)) = state.queue.pop_front() {
                            state.queued_weight = state.queued_weight.saturating_sub(weight);
                            state.in_flight_weight = weight;
                            in_flight.store(true, Ordering::Release);
                            break Some(op);
                        }
                        if state.closed {
                            break None;
                        }
                        state.sleeping = true;
                        let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                        state = worker_shared
                            .has_work
                            .wait(state)
                            .unwrap_or_else(|e| e.into_inner());
                        state.sleeping = false;
                    }
                };
                let Some(op) = op else {
                    break;
                };
                let mut handle = lock(&worker_shared.handler);
                let op_panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    (*handle)(op);
                }))
                .is_err();
                in_flight.store(false, Ordering::Release);
                if op_panicked {
                    let remaining = {
                        let mut state = lock(&worker_shared.state);
                        state.in_flight_weight = 0;
                        state.completed += 1;
                        worker_shared
                            .completed
                            .store(state.completed, Ordering::Release);
                        state.panicked = true;
                        state.closed = true;
                        worker_shared.panicked.store(true, Ordering::Release);
                        state.queue.len()
                    };
                    tracing::error!(
                        worker = %worker_shared.name,
                        remaining,
                        "submissions: async submit worker panicked; draining queued ops and falling back to synchronous execution"
                    );
                    worker_shared.drained.notify_all();
                    worker_shared.space_available.notify_all();
                    drain_remaining_on_panic(&worker_shared, &in_flight, &mut handle);
                    drop(handle);
                    break;
                }
                drop(handle);
                let (notify_drain, notify_space) = {
                    let mut state = lock(&worker_shared.state);
                    state.in_flight_weight = 0;
                    state.completed += 1;
                    worker_shared
                        .completed
                        .store(state.completed, Ordering::Release);
                    (state.drain_waiters > 0, state.space_waiters > 0)
                };
                if notify_drain {
                    worker_shared.drained.notify_all();
                }
                if notify_space {
                    worker_shared.space_available.notify_all();
                }
            }
        })?;
        Ok(Self {
            shared,
            thread: std::sync::Mutex::new(Some(thread)),
        })
    }

    #[cfg(test)]
    fn enable_telemetry_for_test(&self) {
        self.shared.record_telemetry.store(true, Ordering::Release);
    }

    #[inline]
    fn telemetry_enabled(&self) -> bool {
        #[cfg(test)]
        if !self.shared.record_telemetry.load(Ordering::Acquire) {
            return false;
        }
        crate::frametime::enabled()
    }

    fn has_panicked(&self) -> bool {
        self.shared.panicked.load(Ordering::Acquire)
    }

    fn enqueue(&self, op: Op) {
        self.enqueue_weighted(op, 1);
    }

    fn enqueue_weighted(&self, op: Op, weight: usize) {
        let weight = weight.max(1);
        let reentrant = IN_SUBMIT_WORKER.with(std::cell::Cell::get)
            || IN_RELEASE_HELD.with(std::cell::Cell::get);
        let (wake, run_sync) = {
            let mut state = lock(&self.shared.state);
            if !reentrant
                && !state.panicked
                && !state.closed
                && (state.queued_weight + state.in_flight_weight) > 0
                && state.queued_weight + state.in_flight_weight + weight > self.shared.max_queued
            {
                state.space_waiters += 1;
                let _noted = crate::stall::doing(
                    crate::stall::Doing::SubmitWait,
                    (state.queued_weight + state.in_flight_weight) as u64,
                );
                let timed_start = self.telemetry_enabled().then(crate::submitphase::now_ns);
                while !state.panicked
                    && !state.closed
                    && (state.queued_weight + state.in_flight_weight) > 0
                    && state.queued_weight + state.in_flight_weight + weight > self.shared.max_queued
                {
                    state = self
                        .shared
                        .space_available
                        .wait(state)
                        .unwrap_or_else(|e| e.into_inner());
                }
                if let Some(t0) = timed_start {
                    crate::submitphase::record_backpressure(
                        crate::submitphase::now_ns().saturating_sub(t0),
                    );
                }
                state.space_waiters -= 1;
            }
            state.queue.push_back((op, weight));
            state.queued_weight += weight;
            state.enqueued += 1;
            self.shared.enqueued.store(state.enqueued, Ordering::Release);
            let run_sync = state.panicked || state.closed;
            let wake = !run_sync && state.sleeping;
            (wake, run_sync)
        };
        if run_sync {
            self.drain_sync_after_panic();
        } else if wake {
            self.shared.has_work.notify_one();
        }
    }

    fn drain_sync_after_panic(&self) {
        if IN_SUBMIT_WORKER.with(std::cell::Cell::get) {
            return;
        }
        let mut handle = lock(&self.shared.handler);
        let _guard = InSubmitWorkerGuard::enter();
        loop {
            let op = {
                let mut state = lock(&self.shared.state);
                match state.queue.pop_front() {
                    Some((op, weight)) => {
                        state.queued_weight = state.queued_weight.saturating_sub(weight);
                        state.in_flight_weight = weight;
                        Some(op)
                    }
                    None => None,
                }
            };
            let Some(op) = op else {
                break;
            };
            struct CompleteGuard<'a, T>(&'a WorkerShared<T>);
            impl<T> Drop for CompleteGuard<'_, T> {
                fn drop(&mut self) {
                    let (notify_drain, notify_space) = {
                        let mut state = lock(&self.0.state);
                        state.in_flight_weight = 0;
                        state.completed += 1;
                        self.0.completed.store(state.completed, Ordering::Release);
                        (state.drain_waiters > 0, state.space_waiters > 0)
                    };
                    if notify_drain {
                        self.0.drained.notify_all();
                    }
                    if notify_space {
                        self.0.space_available.notify_all();
                    }
                }
            }
            let _complete = CompleteGuard(&self.shared);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (*handle)(op);
            }));
        }
    }

    fn drain(&self) {
        self.drain_for(Drainer::Other);
    }

    fn drain_for(&self, by: Drainer) {
        if IN_SUBMIT_WORKER.with(std::cell::Cell::get)
            || IN_RELEASE_HELD.with(std::cell::Cell::get)
            || IN_RELAY_WORKER.with(std::cell::Cell::get)
        {
            return;
        }
        let target = self.shared.enqueued.load(Ordering::Acquire);
        if !self.shared.panicked.load(Ordering::Acquire)
            && self.shared.completed.load(Ordering::Acquire) >= target
        {
            return;
        }
        let need_sync = {
            let mut state = lock(&self.shared.state);
            if state.completed < target && !state.closed {
                state.drain_waiters += 1;
                let pending = target.saturating_sub(state.completed);
                let _noted = crate::stall::doing(crate::stall::Doing::SubmitWait, pending);
                let timed_start = self.telemetry_enabled().then(crate::submitphase::now_ns);
                while state.completed < target && !state.closed {
                    state = self
                        .shared
                        .drained
                        .wait(state)
                        .unwrap_or_else(|e| e.into_inner());
                }
                if let Some(t0) = timed_start {
                    crate::submitphase::record_drain_wait(
                        by,
                        crate::submitphase::now_ns().saturating_sub(t0),
                    );
                }
                state.drain_waiters -= 1;
            }
            state.panicked && (!state.queue.is_empty() || state.completed < target)
        };
        if need_sync {
            self.drain_sync_after_panic();
        }
    }

    fn status_report(&self) -> String {
        let enqueued = self.shared.enqueued.load(Ordering::Acquire);
        let completed = self.shared.completed.load(Ordering::Acquire);
        let pending = enqueued.saturating_sub(completed);
        let panicked = self.shared.panicked.load(Ordering::Acquire);
        match self.shared.state.try_lock() {
            Ok(state) => format!(
                "submit worker `{}`: pending {} (queued {} ops, weight {} + in_flight {}, max {}; enqueued {}, completed {}, drain waiters {}, panicked {})",
                self.shared.name,
                pending,
                state.queue.len(),
                state.queued_weight,
                state.in_flight_weight,
                self.shared.max_queued,
                enqueued,
                completed,
                state.drain_waiters,
                panicked,
            ),
            Err(_) => format!(
                "submit worker `{}`: pending {} (state locked; enqueued {}, completed {}, panicked {})",
                self.shared.name, pending, enqueued, completed, panicked,
            ),
        }
    }
}

impl<Op: Send + 'static> Drop for SubmitWorker<Op> {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.shared.state);
            state.closed = true;
        }
        self.shared.has_work.notify_one();
        if let Some(handle) = lock(&self.thread).take()
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

/// One queued operation for the dedicated `larp-submit` worker thread.
enum SubmitOp {
    Execute {
        queue: usize,
        kind: u32,
        list_count: usize,
        parts: crate::list::Parts,
        ticket: crate::host::SubmitTicket,
    },
    Signal {
        queue: usize,
        fence: FenceRef,
        value: u64,
    },
    Wait {
        queue: usize,
        fence: FenceRef,
        value: u64,
    },
}

// SAFETY: `parts` holds detached host lists and draw states exclusively owned
// after `crate::list::detach_parts` (same free-threaded invariant as
// `list::Idle` and `host::Line`); `queue` addresses remain live until
// `drain_submit_worker()` completes in `queue::release`, and queued `Signal`
// and `Wait` ops keep their fence alive via [`FenceRef`] until executed or
// dropped.
unsafe impl Send for SubmitOp {}

static SUBMIT_WORKER: std::sync::OnceLock<Option<SubmitWorker<SubmitOp>>> =
    std::sync::OnceLock::new();

fn submit_worker_start() {
    crate::host::frame_thread();
    #[cfg(feature = "diagnostics")]
    crate::copystat::own_thread();
}

fn enqueue_execute(
    worker: &SubmitWorker<SubmitOp>,
    this: This,
    kind: u32,
    list_count: usize,
    parts: crate::list::Parts,
) {
    let weight = parts
        .iter()
        .map(|(_, taken, _)| taken.len())
        .sum::<usize>()
        .max(1);
    let ticket = crate::host::SubmitTicket::reserve();
    worker.enqueue_weighted(
        SubmitOp::Execute {
            queue: this as usize,
            kind,
            list_count,
            parts,
            ticket,
        },
        weight,
    );
}

fn submit_worker() -> Option<&'static SubmitWorker<SubmitOp>> {
    let worker = SUBMIT_WORKER
        .get_or_init(|| match SubmitWorker::spawn("larp-submit", submit_worker_start, run_submit_op) {
            Ok(worker) => {
                tracing::info!(
                    "submissions: async submit worker on (enabled via LARP_ASYNC_SUBMIT=1; default is off)"
                );
                Some(worker)
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "submissions: could not start async submit worker; running on the calling thread"
                );
                None
            }
        })
        .as_ref()?;
    if worker.has_panicked() {
        worker.drain();
        return None;
    }
    Some(worker)
}

/// Runs one queued queue operation on the `larp-submit` worker thread in strict
/// FIFO order.
fn run_submit_op(op: SubmitOp) {
    match op {
        SubmitOp::Execute {
            queue: q,
            kind,
            list_count,
            parts,
            ticket,
        } => {
            let Some(host) = crate::host::host() else {
                return;
            };
            run_submit_execute_with(
                q,
                kind,
                list_count,
                parts,
                ticket,
                |taken, order, host_queue| {
                    host.execute_late(taken, order, host_queue, [0; 2]);
                },
                || release_held(false, Releaser::Queue),
            );
        }
        SubmitOp::Signal {
            queue: q,
            fence,
            value,
        } => {
            let _ = execute_signal_now(q as This, fence.this(), value);
        }
        SubmitOp::Wait {
            queue: q,
            fence,
            value,
        } => {
            execute_wait_now(q as This, fence.this(), value);
        }
    }
}

fn run_submit_execute_with(
    q: usize,
    kind: u32,
    list_count: usize,
    mut parts: crate::list::Parts,
    ticket: crate::host::SubmitTicket,
    run_immediate: impl FnOnce(Vec<crate::list::Detached>, Vec<usize>, usize),
    run_release: impl FnOnce(),
) {
    let this = q as This;
    let immediate = {
        let held = crate::submitphase::lock_held(&queue(this).held);
        if held.is_empty() && !parts.is_empty() && parts[0].0.is_empty() {
            Some(parts.remove(0))
        } else {
            None
        }
    };
    let mut run_at_once = 0usize;
    if let Some((_, taken, order)) = immediate {
        run_at_once = order.len();
        let _active = ticket.clone_part().activate();
        run_immediate(taken, order, crate::queues::for_kind(kind));
    }
    if !parts.is_empty() {
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::debug!(
                kind,
                lists = list_count,
                run_at_once,
                parts = parts.len(),
                waits = parts.iter().map(|p| p.0.len()).sum::<usize>(),
                "queues: a submission is given to its queue part by part (its lists wait for memory values)"
            );
        }
        {
            let mut held = crate::submitphase::lock_held(&queue(this).held);
            for (waits, taken, order) in parts {
                held.extend(waits.into_iter().map(Held::Value));
                held.push(Held::Run(taken, order, [0; 2], Some(ticket.clone_part())));
            }
        }
        let mut waiting = lock(&WAITING);
        if !waiting.contains(&q) {
            waiting.push(q);
        }
    }
    // Drop the op-level reference now that immediate/held parts own their own
    // references. For an empty Execute this completes the sequence as a no-op
    // and advances the lifetime watermark immediately without affecting any
    // earlier open sequence.
    drop(ticket);
    // What ran may be what another queue waits for, and what was just
    // given to the queue may be free to run already.
    run_release();
}

#[cfg(test)]
pub(crate) static DRAIN_SUBMIT_WORKER_CALLS: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
type TestDrainHook = std::sync::Arc<dyn Fn(Drainer) + Send + Sync>;

#[cfg(test)]
static TEST_DRAIN_HOOK: std::sync::Mutex<Option<TestDrainHook>> = std::sync::Mutex::new(None);

/// Waits until every queue operation enqueued on `larp-submit` so far has
/// finished, attributing any blocking wait to `by` when `LARP_FRAME_TIMELINE=1`.
pub(crate) fn drain_submit_worker_for(by: Drainer) {
    #[cfg(test)]
    {
        DRAIN_SUBMIT_WORKER_CALLS.fetch_add(1, Ordering::AcqRel);
        let hook = TEST_DRAIN_HOOK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(by);
        }
    }
    if let Some(Some(worker)) = SUBMIT_WORKER.get() {
        worker.drain_for(by);
    }
}

/// Waits until every queue operation enqueued on `larp-submit` so far has
/// finished. Lock-free fast path when caught up, and an immediate no-op when
/// called re-entrantly from `larp-submit` or from inside [`release_held`].
#[allow(dead_code)]
pub(crate) fn drain_submit_worker() {
    drain_submit_worker_for(Drainer::Other);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn hybrid_wait_immediate_ready_does_zero_sleeps_or_spins() {
        let outcome = wait_until(VALUE_WAIT_CONFIG, Some(Duration::from_millis(5)), || true);
        assert_eq!(
            outcome,
            WaitOutcome { ready: true, spins: 0, yields: 0, sleeps: 0 }
        );
    }

    #[test]
    fn hybrid_wait_sub_50us_gate_completes_without_sleeping() {
        let mut polls = 0u32;
        let outcome = wait_until(VALUE_WAIT_CONFIG, Some(Duration::from_millis(50)), || {
            polls += 1;
            polls >= 3
        });
        assert!(outcome.ready);
        assert!(outcome.spins > 0 || outcome.yields > 0 || outcome.sleeps > 0);

        // Deterministic per-tier verification independent of scheduler load:
        let mut spin_polls = 0u32;
        let spin_only = wait_until(
            HybridWaitConfig {
                spin_budget: Duration::from_secs(1),
                yield_budget: Duration::ZERO,
                timer_step: Duration::from_millis(1),
            },
            Some(Duration::from_secs(1)),
            || {
                spin_polls += 1;
                spin_polls >= 3
            },
        );
        assert_eq!(spin_only, WaitOutcome { ready: true, spins: 16, yields: 0, sleeps: 0 });

        let mut yield_polls = 0u32;
        let yield_only = wait_until(
            HybridWaitConfig {
                spin_budget: Duration::ZERO,
                yield_budget: Duration::from_secs(1),
                timer_step: Duration::from_millis(1),
            },
            Some(Duration::from_secs(1)),
            || {
                yield_polls += 1;
                yield_polls >= 3
            },
        );
        assert_eq!(yield_only, WaitOutcome { ready: true, spins: 0, yields: 2, sleeps: 0 });

        let mut timer_polls = 0u32;
        let timer_only = wait_until(
            HybridWaitConfig {
                spin_budget: Duration::ZERO,
                yield_budget: Duration::ZERO,
                timer_step: Duration::from_micros(100),
            },
            Some(Duration::from_secs(1)),
            || {
                timer_polls += 1;
                timer_polls >= 3
            },
        );
        assert_eq!(timer_only, WaitOutcome { ready: true, spins: 0, yields: 0, sleeps: 2 });
    }

    #[test]
    fn hybrid_wait_delayed_wake_within_1ms_completes_promptly() {
        let flag = Arc::new(AtomicBool::new(false));
        let producer_flag = flag.clone();
        let started = Arc::new(AtomicBool::new(false));
        let producer_started = started.clone();

        let producer = std::thread::spawn(move || {
            producer_started.store(true, Ordering::Release);
            let timer = HighResTimer::new();
            timer.sleep(Duration::from_micros(400));
            producer_flag.store(true, Ordering::Release);
        });

        while !started.load(Ordering::Acquire) {
            std::hint::spin_loop();
        }
        let t0 = Instant::now();
        let outcome = wait_until(VALUE_WAIT_CONFIG, Some(Duration::from_millis(250)), || {
            flag.load(Ordering::Acquire)
        });
        let elapsed = t0.elapsed();
        producer.join().unwrap();

        assert!(outcome.ready, "delayed gate should wake before timeout");
        // Generous ceiling so loaded CI/workstations never flake while catching real hangs.
        assert!(
            elapsed < Duration::from_millis(200),
            "expected prompt wake for 400 us gate, got {elapsed:?} ({outcome:?})"
        );
    }

    #[test]
    fn hybrid_wait_respects_timeout_and_uses_timer_tier() {
        let cfg = HybridWaitConfig {
            spin_budget: Duration::from_micros(30),
            yield_budget: Duration::from_micros(50),
            timer_step: Duration::from_micros(100),
        };
        let t0 = Instant::now();
        // 50 ms against 80 us of spinning and yielding: a thread put off for
        // the whole timeout inside those tiers (a loaded machine) would
        // return with no sleep; at 3 ms that happened.
        let outcome = wait_until(cfg, Some(Duration::from_millis(50)), || false);
        let elapsed = t0.elapsed();

        assert!(!outcome.ready);
        assert!(outcome.sleeps >= 1, "long wait should enter high-res timer tier: {outcome:?}");
        assert!(
            elapsed >= Duration::from_millis(45),
            "timeout returned too early: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(250),
            "timeout overshot excessively: {elapsed:?}"
        );
    }

    #[test]
    fn high_res_timer_creates_handle_and_sleeps_cleanly() {
        let timer = HighResTimer::new();
        assert!(!timer.handle.is_null(), "expected valid Win32 waitable timer handle");
        assert!(timer.high_res, "expected CREATE_WAITABLE_TIMER_HIGH_RESOLUTION on Windows 10/11");
        let t0 = Instant::now();
        timer.sleep(Duration::from_micros(200));
        let elapsed = t0.elapsed();
        assert!(elapsed < Duration::from_millis(200), "timer sleep stalled: {elapsed:?}");
    }

    #[test]
    fn queue_fence_wait_preserves_fifo_signal_order_and_cleans_up_on_release() {
        // Serialize tests that touch process-wide WAITING/RELEASING/STARTED/FINISHED/LIFETIME globals.
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q1: This = std::ptr::null_mut();
        let mut q2: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q1), S_OK);
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q2), S_OK);

        let mut gate_fence: This = std::ptr::null_mut();
        let mut out_fence_a: This = std::ptr::null_mut();
        let mut out_fence_b: This = std::ptr::null_mut();
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut gate_fence),
            S_OK
        );
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut out_fence_a),
            S_OK
        );
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut out_fence_b),
            S_OK
        );

        // q1 waits for gate_fence >= 1, then queues two ordered signals behind it:
        // out_fence_a = 10, then Wait(gate_fence >= 2), then out_fence_b = 20.
        assert_eq!(wait(q1, gate_fence, 1), S_OK);
        assert_eq!(signal(q1, out_fence_a, 10), S_OK);
        assert_eq!(wait(q1, gate_fence, 2), S_OK);
        assert_eq!(signal(q1, out_fence_b, 20), S_OK);

        // q2 waits on out_fence_a >= 10, then signals out_fence_b = 15 (cross-queue dependency).
        assert_eq!(wait(q2, out_fence_a, 10), S_OK);
        assert_eq!(signal(q2, out_fence_b, 15), S_OK);

        // Nothing should have fired yet because gate_fence is still 0.
        assert_eq!(crate::fence::value(out_fence_a), 0);
        assert_eq!(crate::fence::value(out_fence_b), 0);

        // Signal gate_fence = 1 -> q1 emits out_fence_a = 10 (stopping at gate_fence >= 2),
        // which then unblocks q2 in the same release_held loop so out_fence_b reaches 15!
        assert_eq!(crate::fence::signal(gate_fence, 1), S_OK);
        assert_eq!(crate::fence::value(out_fence_a), 10);
        assert_eq!(crate::fence::value(out_fence_b), 15);

        // Signal gate_fence = 2 -> q1 finishes and emits out_fence_b = 20.
        assert_eq!(crate::fence::signal(gate_fence, 2), S_OK);
        assert_eq!(crate::fence::value(out_fence_b), 20);

        // Both queues are now drained and removed from WAITING.
        {
            let waiting = lock(&WAITING);
            assert!(!waiting.contains(&(q1 as usize)));
            assert!(!waiting.contains(&(q2 as usize)));
        }

        // Releasing a queue that is still waiting must remove it from WAITING cleanly.
        assert_eq!(wait(q1, gate_fence, 99), S_OK);
        assert!(lock(&WAITING).contains(&(q1 as usize)));
        assert_eq!(release(q1), 0);
        assert!(!lock(&WAITING).contains(&(q1 as usize)));
        assert_eq!(release(q2), 0);

        // Clean up fences via their COM vtable release (slot 2).
        for f in [gate_fence, out_fence_a, out_fence_b] {
            // SAFETY: valid Fence COM objects created above.
            unsafe {
                let vtbl = *(f as *const *const *const ());
                let rel: extern "system" fn(This) -> u32 = std::mem::transmute(*vtbl.add(2));
                assert_eq!(rel(f), 0);
            }
        }
    }

    #[test]
    fn async_submit_env_defaults_disabled_and_requires_opt_in() {
        assert!(!parse_async_submit_env(None), "default must disable async submit");
        assert!(!parse_async_submit_env(Some("")), "empty value must disable async submit");
        assert!(!parse_async_submit_env(Some("   ")), "whitespace value must disable async submit");
        assert!(!parse_async_submit_env(Some("0")), "0 must disable async submit");
        assert!(!parse_async_submit_env(Some(" 0 ")), "whitespace-padded 0 must disable async submit");
        assert!(!parse_async_submit_env(Some("false")), "false must disable async submit");
        assert!(!parse_async_submit_env(Some("OFF")), "OFF must disable async submit");
        assert!(parse_async_submit_env(Some("1")), "1 must enable async submit");
        assert!(parse_async_submit_env(Some(" 1 ")), "whitespace-padded 1 must enable async submit");
        assert!(parse_async_submit_env(Some("true")), "true must enable async submit");
        assert!(parse_async_submit_env(Some("TRUE")), "TRUE must enable async submit");
        assert!(parse_async_submit_env(Some("on")), "on must enable async submit");
        assert!(parse_async_submit_env(Some("ON")), "ON must enable async submit");
    }

    #[test]
    fn submit_worker_returns_immediately_while_worker_is_blocked() {
        let entered_first = Arc::new(AtomicBool::new(false));
        let completed = Arc::new(AtomicU64::new(0));

        let entered_clone = entered_first.clone();
        let completed_clone = completed.clone();

        let worker = SubmitWorker::spawn("test-submit-async", || {}, move |op: u32| {
            if op == 1 {
                entered_clone.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(50));
            }
            completed_clone.fetch_add(1, Ordering::AcqRel);
        })
        .expect("worker thread should spawn");

        let t0 = Instant::now();
        worker.enqueue(1);
        let first_enqueue = t0.elapsed();
        assert!(
            first_enqueue < Duration::from_millis(5),
            "first enqueue blocked caller for {first_enqueue:?}"
        );

        // Wait until the worker is actively blocked inside op 1's 50 ms sleep.
        let wait_start = Instant::now();
        while !entered_first.load(Ordering::Acquire) {
            assert!(
                wait_start.elapsed() < Duration::from_secs(2),
                "worker never started processing op 1"
            );
            std::thread::sleep(Duration::from_millis(1));
        }

        let t1 = Instant::now();
        worker.enqueue(2);
        let second_enqueue = t1.elapsed();
        assert!(
            second_enqueue < Duration::from_millis(5),
            "second enqueue blocked while worker was busy: {second_enqueue:?}"
        );

        worker.drain();
        assert_eq!(completed.load(Ordering::Acquire), 2);
    }

    #[test]
    fn submit_worker_preserves_strict_fifo_order_across_interleaved_ops() {
        #[derive(Debug, PartialEq, Eq)]
        enum MockOp {
            Execute(u32),
            Wait(u32),
            Signal(u32),
        }

        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log_clone = log.clone();
        let started_on_other_thread = Arc::new(AtomicBool::new(false));
        let caller_tid = std::thread::current().id();
        let other_clone = started_on_other_thread.clone();

        let worker = SubmitWorker::spawn(
            "test-submit-fifo",
            move || {
                other_clone.store(std::thread::current().id() != caller_tid, Ordering::Release);
            },
            move |op: MockOp| {
                log_clone.lock().unwrap().push(op);
            },
        )
        .expect("worker thread should spawn");

        let expected = vec![
            MockOp::Execute(1),
            MockOp::Signal(1),
            MockOp::Wait(1),
            MockOp::Execute(2),
            MockOp::Wait(2),
            MockOp::Signal(2),
            MockOp::Execute(3),
            MockOp::Signal(3),
        ];

        worker.enqueue(MockOp::Execute(1));
        worker.enqueue(MockOp::Signal(1));
        worker.enqueue(MockOp::Wait(1));
        worker.enqueue(MockOp::Execute(2));
        worker.enqueue(MockOp::Wait(2));
        worker.enqueue(MockOp::Signal(2));
        worker.enqueue(MockOp::Execute(3));
        worker.enqueue(MockOp::Signal(3));

        worker.drain();
        assert!(
            started_on_other_thread.load(Ordering::Acquire),
            "on_start must run on the dedicated worker thread"
        );
        assert_eq!(*log.lock().unwrap(), expected);
    }

    #[test]
    fn submit_worker_drain_waits_for_pending_work_and_is_fast_noop_when_caught_up() {
        let done = Arc::new(AtomicU64::new(0));
        let done_clone = done.clone();

        let worker = SubmitWorker::spawn("test-submit-drain", || {}, move |delay_ms: u64| {
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            done_clone.fetch_add(1, Ordering::AcqRel);
        })
        .expect("worker thread should spawn");

        // Fast no-op before any work is enqueued.
        let t_empty = Instant::now();
        worker.drain();
        assert!(
            t_empty.elapsed() < Duration::from_millis(5),
            "empty drain was slow: {:?}",
            t_empty.elapsed()
        );

        worker.enqueue(35);
        worker.enqueue(0);
        // Should still be in flight right after enqueue.
        let t_drain = Instant::now();
        worker.drain();
        let drain_elapsed = t_drain.elapsed();
        assert_eq!(done.load(Ordering::Acquire), 2, "drain returned before all ops finished");
        assert!(
            drain_elapsed >= Duration::from_millis(20),
            "drain did not wait for the 35 ms op ({drain_elapsed:?})"
        );

        // Once caught up, repeated drain calls hit the fast atomic path.
        let t_fast = Instant::now();
        for _ in 0..1000 {
            worker.drain();
        }
        assert!(
            t_fast.elapsed() < Duration::from_millis(5),
            "1000 caught-up drains should be a fast atomic no-op, took {:?}",
            t_fast.elapsed()
        );
    }

    #[test]
    fn submit_worker_reentrant_drain_from_inside_worker_does_not_deadlock() {
        let holder: Arc<std::sync::OnceLock<SubmitWorker<u32>>> = Arc::new(std::sync::OnceLock::new());
        let holder_clone = holder.clone();
        let ran_reentrant = Arc::new(AtomicBool::new(false));
        let ran_clone = ran_reentrant.clone();
        let caller_tid = std::thread::current().id();
        let ran_off_thread = Arc::new(AtomicBool::new(false));
        let off_thread_clone = ran_off_thread.clone();

        let worker = SubmitWorker::spawn("test-submit-reentrant", || {}, move |op: u32| {
            if op == 1 {
                off_thread_clone.store(std::thread::current().id() != caller_tid, Ordering::Release);
                // Re-entrant drain while an op is actively running (and op 2 is queued behind it).
                if let Some(w) = holder_clone.get() {
                    w.drain();
                }
                ran_clone.store(true, Ordering::Release);
            }
        })
        .expect("worker thread should spawn");

        assert!(holder.set(worker).is_ok());
        let w = holder.get().unwrap();
        w.enqueue(1);
        w.enqueue(2);

        // Drain from the caller thread with a watchdog check via a helper thread so
        // a real deadlock fails loudly instead of hanging forever.
        let finished = Arc::new(AtomicBool::new(false));
        let finished_clone = finished.clone();
        let holder_drain = holder.clone();
        let drain_thread = std::thread::spawn(move || {
            holder_drain.get().unwrap().drain();
            finished_clone.store(true, Ordering::Release);
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while !finished.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "re-entrant drain inside worker deadlocked!"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        drain_thread.join().unwrap();

        assert!(ran_reentrant.load(Ordering::Acquire), "op 1 should have completed re-entrant drain");
        assert!(ran_off_thread.load(Ordering::Acquire), "op 1 must execute on the worker thread");
    }

    #[test]
    fn submit_worker_drain_inside_release_held_does_not_deadlock() {
        let release_worker = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicBool::new(false));
        let rw_clone = release_worker.clone();
        let entered_clone = entered.clone();

        let worker = SubmitWorker::spawn("test-submit-release-held", || {}, move |_: u32| {
            entered_clone.store(true, Ordering::Release);
            while !rw_clone.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(2));
            }
        })
        .expect("worker thread should spawn");

        worker.enqueue(1);
        let wait_start = Instant::now();
        while !entered.load(Ordering::Acquire) {
            assert!(wait_start.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(1));
        }

        // Calling drain() while inside release_held must return immediately instead of waiting on a
        // worker that might be blocked trying to acquire RELEASING.
        let t0 = Instant::now();
        {
            let _guard = InReleaseHeldGuard::enter();
            worker.drain();
        }
        assert!(
            t0.elapsed() < Duration::from_millis(5),
            "drain inside release_held should skip waiting, took {:?}",
            t0.elapsed()
        );

        release_worker.store(true, Ordering::Release);
        worker.drain();
    }

    #[test]
    fn probe_43_retire_must_not_drop_while_submit_op_pending() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let base = crate::host::test_advance_idle_submission();
        let _async_guard = crate::host::test_enable_async_lifetime();

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        let entered_gate = Arc::new(AtomicBool::new(false));
        let release_gate = Arc::new(AtomicBool::new(false));
        let ran_sub = Arc::new(AtomicU64::new(0));
        let entered_clone = entered_gate.clone();
        let release_clone = release_gate.clone();
        let ran_clone = ran_sub.clone();

        let worker = SubmitWorker::spawn("probe-43-retire", || {}, move |op: SubmitOp| match op {
            SubmitOp::Signal { .. } => {
                entered_clone.store(true, Ordering::Release);
                while !release_clone.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            SubmitOp::Execute { ticket, .. } => {
                let _active = ticket.activate();
                let n = crate::host::test_start_submission();
                ran_clone.store(n, Ordering::Release);
            }
            SubmitOp::Wait { .. } => {}
        })
        .expect("worker should spawn");

        // Block worker on gate op so the following Execute stays queued before STARTED advances.
        worker.enqueue(SubmitOp::Signal { queue: 0, fence: FenceRef::dummy_for_test(), value: 0 });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered_gate.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker did not enter gate");
            std::thread::sleep(Duration::from_millis(1));
        }

        // Enqueue SubmitOp::Execute while STARTED == FINISHED == base.
        enqueue_execute(&worker, std::ptr::null_mut(), 0, 1, Vec::new());

        let dropped = Arc::new(AtomicBool::new(false));
        crate::host::retire(DropFlag(dropped.clone()));

        let dropped_while_pending = dropped.load(Ordering::Acquire);
        release_gate.store(true, Ordering::Release);
        worker.drain();

        assert!(
            !dropped_while_pending,
            "host::retire dropped object immediately while SubmitOp::Execute was still pending in larp-submit"
        );
        let sub = ran_sub.load(Ordering::Acquire);
        assert_eq!(sub, base + 1);
        assert!(
            !dropped.load(Ordering::Acquire),
            "retired object must stay alive until submission {sub} finishes"
        );
        crate::host::test_finish_submission(sub);
        assert!(
            dropped.load(Ordering::Acquire),
            "retired object should drop once pending submission {sub} finishes"
        );

        // Second scenario: an earlier submission (sub + 1) is already in flight while another
        // SubmitOp::Execute is queued behind it. Finishing (sub + 1) must NOT drop an object
        // retired while the queued op is pending; it must wait for (sub + 2).
        let in_flight = crate::host::test_start_submission();
        assert_eq!(in_flight, sub + 1);
        entered_gate.store(false, Ordering::Release);
        release_gate.store(false, Ordering::Release);
        worker.enqueue(SubmitOp::Signal { queue: 0, fence: FenceRef::dummy_for_test(), value: 0 });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered_gate.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker did not re-enter gate");
            std::thread::sleep(Duration::from_millis(1));
        }

        enqueue_execute(&worker, std::ptr::null_mut(), 0, 1, Vec::new());
        let dropped2 = Arc::new(AtomicBool::new(false));
        crate::host::retire(DropFlag(dropped2.clone()));

        // Earlier flight completes while the queued Execute is still waiting on the gate.
        crate::host::test_finish_submission(in_flight);
        let dropped_after_earlier = dropped2.load(Ordering::Acquire);

        release_gate.store(true, Ordering::Release);
        worker.drain();

        assert!(
            !dropped_after_earlier,
            "completing earlier submission {in_flight} dropped object still needed by queued Execute"
        );
        let sub2 = ran_sub.load(Ordering::Acquire);
        assert_eq!(sub2, in_flight + 1);
        assert!(
            !dropped2.load(Ordering::Acquire),
            "retired object must stay alive until queued submission {sub2} finishes"
        );
        crate::host::test_finish_submission(sub2);
        assert!(
            dropped2.load(Ordering::Acquire),
            "retired object should drop once queued submission {sub2} finishes"
        );

        // Cancelled reservation (e.g., empty/no-host Execute) must complete as a no-op and
        // bury retired objects cleanly without leaking.
        let dropped3 = Arc::new(AtomicBool::new(false));
        {
            let _cancelled = crate::host::SubmitTicket::reserve();
            crate::host::retire(DropFlag(dropped3.clone()));
            assert!(!dropped3.load(Ordering::Acquire), "must stay alive while reservation is held");
        }
        assert!(
            dropped3.load(Ordering::Acquire),
            "cancelling an unused reservation must release and bury objects retired solely for it"
        );
    }

    #[test]
    fn probe_43_slotfree_must_not_push_while_submit_op_pending() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let base = crate::host::test_advance_idle_submission();
        let _async_guard = crate::host::test_enable_async_lifetime();

        static PUSHED_SLOT: AtomicU64 = AtomicU64::new(0);
        PUSHED_SLOT.store(0, Ordering::SeqCst);

        extern "system" fn fake_push(slot: u64) -> u64 {
            PUSHED_SLOT.store(slot, Ordering::SeqCst);
            0
        }

        struct ResetPush;
        impl Drop for ResetPush {
            fn drop(&mut self) {
                crate::slotfree::placed(0);
            }
        }
        crate::slotfree::placed(fake_push as *const () as usize);
        let _reset = ResetPush;

        let mut slot_word = 0x1234_5678u32;
        let slot_addr = (&mut slot_word as *mut u32) as u64;
        crate::slotfree::defer(slot_addr);
        // Advance past slotfree::FRAMES (3) so send() is ready to stamp and push.
        crate::frame::advance_for_test(4);

        let entered_gate = Arc::new(AtomicBool::new(false));
        let release_gate = Arc::new(AtomicBool::new(false));
        let ran_sub = Arc::new(AtomicU64::new(0));
        let entered_clone = entered_gate.clone();
        let release_clone = release_gate.clone();
        let ran_clone = ran_sub.clone();

        let worker = SubmitWorker::spawn("probe-43-slotfree", || {}, move |op: SubmitOp| match op {
            SubmitOp::Signal { .. } => {
                entered_clone.store(true, Ordering::Release);
                while !release_clone.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            SubmitOp::Execute { ticket, .. } => {
                let _active = ticket.activate();
                let n = crate::host::test_start_submission();
                ran_clone.store(n, Ordering::Release);
            }
            SubmitOp::Wait { .. } => {}
        })
        .expect("worker should spawn");

        worker.enqueue(SubmitOp::Signal { queue: 0, fence: FenceRef::dummy_for_test(), value: 0 });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered_gate.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker did not enter gate");
            std::thread::sleep(Duration::from_millis(1));
        }

        enqueue_execute(&worker, std::ptr::null_mut(), 0, 1, Vec::new());
        crate::slotfree::send();

        let pushed_while_pending = PUSHED_SLOT.load(Ordering::SeqCst);
        release_gate.store(true, Ordering::Release);
        worker.drain();

        assert_eq!(
            pushed_while_pending, 0,
            "slotfree::send pushed freed slot back to title pool while SubmitOp::Execute was still pending"
        );
        let sub = ran_sub.load(Ordering::Acquire);
        assert_eq!(sub, base + 1);
        crate::slotfree::send();
        assert_eq!(
            PUSHED_SLOT.load(Ordering::SeqCst),
            0,
            "slot must stay held until pending submission {sub} finishes"
        );
        crate::host::test_finish_submission(sub);
        crate::slotfree::send();
        assert_eq!(
            PUSHED_SLOT.load(Ordering::SeqCst),
            slot_addr,
            "slot must be pushed once pending submission {sub} finishes"
        );
    }

    #[test]
    fn probe_43_worker_panic_must_not_silently_lose_and_leak_subsequent_ops() {
        let entered_gate = Arc::new(AtomicBool::new(false));
        let release_gate = Arc::new(AtomicBool::new(false));
        let ran = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
        let entered_clone = entered_gate.clone();
        let release_clone = release_gate.clone();
        let ran_clone = ran.clone();

        let worker = SubmitWorker::spawn("probe-43-panic", || {}, move |op: u32| {
            if op == 0 {
                entered_clone.store(true, Ordering::Release);
                while !release_clone.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            } else if op == 1 {
                panic!("probe_43 intentional worker panic");
            }
            ran_clone.lock().unwrap_or_else(|e| e.into_inner()).push(op);
        })
        .expect("worker should spawn");

        worker.enqueue(0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered_gate.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker did not enter op 0");
            std::thread::sleep(Duration::from_millis(1));
        }

        // Queue op 1 (will panic) and op 2 (queued behind the panicking op).
        worker.enqueue(1);
        worker.enqueue(2);
        release_gate.store(true, Ordering::Release);

        // Wait until worker has panicked and marked itself closed, then drain.
        let panic_deadline = Instant::now() + Duration::from_secs(2);
        while !lock(&worker.shared.state).closed {
            assert!(Instant::now() < panic_deadline, "worker did not close after panic");
            std::thread::sleep(Duration::from_millis(1));
        }
        worker.drain();

        // Enqueue subsequent ops AFTER the worker panicked.
        worker.enqueue(3);
        worker.enqueue(4);
        worker.drain();

        let executed = ran.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let leaked = lock(&worker.shared.state).queue.len();
        assert_eq!(
            executed,
            vec![0, 2, 3, 4],
            "ops queued behind panic and subsequent ops must run synchronously in FIFO order, not be lost"
        );
        assert_eq!(leaked, 0, "no ops may remain leaked in VecDeque after worker panic");
        assert!(worker.has_panicked(), "worker must record panicked state for caller fallback");
    }

    #[test]
    fn probe_43_worker_panic_wakes_backpressure_waiter_and_runs_fifo() {
        let entered_gate = Arc::new(AtomicBool::new(false));
        let release_gate = Arc::new(AtomicBool::new(false));
        let ran = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
        let entered_clone = entered_gate.clone();
        let release_clone = release_gate.clone();
        let ran_clone = ran.clone();

        let worker = Arc::new(
            SubmitWorker::spawn_bounded("probe-43-panic-bp", 2, || {}, move |op: u32| {
                if op == 0 {
                    entered_clone.store(true, Ordering::Release);
                    while !release_clone.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                } else if op == 1 {
                    panic!("probe_43 intentional panic under backpressure");
                }
                ran_clone.lock().unwrap_or_else(|e| e.into_inner()).push(op);
            })
            .expect("worker should spawn"),
        );

        worker.enqueue(0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered_gate.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker did not enter op 0");
            std::thread::sleep(Duration::from_millis(1));
        }

        // Fill the remaining slot (in_flight=1 + queued=1 == max_queued=2).
        worker.enqueue(1);

        // Producer trying to enqueue op 2 must block on backpressure until op 1 panics, then wake and run op 2.
        let producer_done = Arc::new(AtomicBool::new(false));
        let producer_done_clone = producer_done.clone();
        let worker_prod = worker.clone();
        let producer = std::thread::spawn(move || {
            worker_prod.enqueue(2);
            worker_prod.enqueue(3);
            producer_done_clone.store(true, Ordering::Release);
        });

        let bp_deadline = Instant::now() + Duration::from_secs(2);
        while lock(&worker.shared.state).space_waiters == 0 {
            assert!(
                Instant::now() < bp_deadline,
                "producer should block on backpressure before gate opens"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !producer_done.load(Ordering::Acquire),
            "producer must still be blocked on backpressure before gate opens"
        );

        release_gate.store(true, Ordering::Release);
        producer.join().expect("producer must wake cleanly on worker panic");
        worker.drain();

        assert!(worker.has_panicked());
        assert_eq!(*ran.lock().unwrap_or_else(|e| e.into_inner()), vec![0, 2, 3]);
        assert!(lock(&worker.shared.state).queue.is_empty());
    }

    #[test]
    fn probe_43_enqueue_must_apply_backpressure_above_late_most() {
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let completed = Arc::new(AtomicU64::new(0));
        let entered_clone = entered.clone();
        let release_clone = release.clone();
        let completed_clone = completed.clone();

        let worker = Arc::new(
            SubmitWorker::spawn("probe-43-backpressure", || {}, move |op: usize| {
                if op == 0 {
                    entered_clone.store(true, Ordering::Release);
                    while !release_clone.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                completed_clone.fetch_add(1, Ordering::AcqRel);
            })
            .expect("worker should spawn"),
        );

        worker.enqueue(0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker never started op 0");
            std::thread::sleep(Duration::from_millis(1));
        }

        let total_extra = crate::host::LATE_MOST + 16;
        let pushed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pushed_clone = pushed.clone();
        let worker_clone = worker.clone();
        let producer = std::thread::spawn(move || {
            for i in 1..=total_extra {
                worker_clone.enqueue(i);
                pushed_clone.fetch_add(1, Ordering::Release);
            }
        });

        // Wait deterministically until the producer hits backpressure and blocks in `space_available`.
        let bp_deadline = Instant::now() + Duration::from_secs(2);
        while lock(&worker.shared.state).space_waiters == 0 {
            if pushed.load(Ordering::Acquire) == total_extra {
                break;
            }
            assert!(
                Instant::now() < bp_deadline,
                "producer neither blocked on backpressure nor finished within 2s"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let pushed_while_blocked = pushed.load(Ordering::Acquire);

        // Always unblock the worker before asserting so the test cannot leak a blocked thread.
        release.store(true, Ordering::Release);
        producer.join().expect("producer thread should finish once unblocked");
        worker.drain();

        assert!(
            pushed_while_blocked <= crate::host::LATE_MOST,
            "enqueue accepted {pushed_while_blocked} ops while worker was blocked, bypassing LATE_MOST={}",
            crate::host::LATE_MOST
        );
        assert_eq!(completed.load(Ordering::Acquire), (total_extra + 1) as u64);

        // Weighted backpressure (multi-list Execute ops) and single oversized op (> LATE_MOST) must not deadlock.
        let w_entered = Arc::new(AtomicBool::new(false));
        let w_release = Arc::new(AtomicBool::new(false));
        let w_done = Arc::new(AtomicU64::new(0));
        let w_entered_c = w_entered.clone();
        let w_release_c = w_release.clone();
        let w_done_c = w_done.clone();
        let weighted_worker = Arc::new(
            SubmitWorker::spawn("probe-43-weighted", || {}, move |op: usize| {
                if op == 0 {
                    w_entered_c.store(true, Ordering::Release);
                    while !w_release_c.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                w_done_c.fetch_add(1, Ordering::AcqRel);
            })
            .expect("worker should spawn"),
        );

        weighted_worker.enqueue_weighted(0, 64);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !w_entered.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "weighted worker never started op 0");
            std::thread::sleep(Duration::from_millis(1));
        }

        let w_pushed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w_pushed_c = w_pushed.clone();
        let ww = weighted_worker.clone();
        let w_prod = std::thread::spawn(move || {
            // 3 more ops of weight 64 fill 64 + 3*64 = 256 (LATE_MOST); 4th (op 4) must block;
            // then an oversized op (> LATE_MOST) must succeed once the queue empties.
            for i in 1..=5 {
                ww.enqueue_weighted(i, 64);
                w_pushed_c.fetch_add(1, Ordering::Release);
            }
            ww.enqueue_weighted(6, crate::host::LATE_MOST + 100);
            w_pushed_c.fetch_add(1, Ordering::Release);
        });

        let w_bp_deadline = Instant::now() + Duration::from_secs(2);
        while lock(&weighted_worker.shared.state).space_waiters == 0 {
            if w_pushed.load(Ordering::Acquire) == 6 {
                break;
            }
            assert!(
                Instant::now() < w_bp_deadline,
                "weighted producer neither blocked on backpressure nor finished within 2s"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let w_pushed_blocked = w_pushed.load(Ordering::Acquire);
        w_release.store(true, Ordering::Release);
        w_prod.join().expect("weighted producer should finish");
        weighted_worker.drain();

        assert_eq!(
            w_pushed_blocked, 3,
            "weighted enqueue should hold at 4*64=256 (3 queued + 1 in flight), got {w_pushed_blocked}"
        );
        assert_eq!(w_done.load(Ordering::Acquire), 7);
    }

    #[test]
    fn probe_43_host_execute_drains_submit_worker_unless_on_worker() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        struct ClearDrainHook;
        impl Drop for ClearDrainHook {
            fn drop(&mut self) {
                *TEST_DRAIN_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }

        let entered = Arc::new(AtomicBool::new(false));
        let release_gate = Arc::new(AtomicBool::new(false));
        let events = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
        let entered_c = entered.clone();
        let release_c = release_gate.clone();
        let events_c = events.clone();

        let worker = Arc::new(
            SubmitWorker::spawn("probe-43-sync-exec", || {}, move |op: u32| {
                if op == 1 {
                    entered_c.store(true, Ordering::Release);
                    while !release_c.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    events_c.lock().unwrap_or_else(|e| e.into_inner()).push("worker_op");
                }
            })
            .expect("worker should spawn"),
        );

        let hook_worker = worker.clone();
        *TEST_DRAIN_HOOK.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Arc::new(move |by| hook_worker.drain_for(by)));
        let _clear = ClearDrainHook;

        worker.enqueue(1);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker never started op 1");
            std::thread::sleep(Duration::from_millis(1));
        }

        // Calling the real Host::execute seam from another thread must block until
        // the queued worker op finishes, preserving strict ordering before submit.
        let sync_started = Arc::new(AtomicBool::new(false));
        let sync_finished = Arc::new(AtomicBool::new(false));
        let sync_started_c = sync_started.clone();
        let sync_finished_c = sync_finished.clone();
        let events_sync = events.clone();
        let caller = std::thread::spawn(move || {
            sync_started_c.store(true, Ordering::Release);
            crate::host::execute_sync_with(&[], |_| {
                events_sync.lock().unwrap_or_else(|e| e.into_inner()).push("host_submit");
            });
            sync_finished_c.store(true, Ordering::Release);
        });

        let start_deadline = Instant::now() + Duration::from_secs(2);
        while !sync_started.load(Ordering::Acquire) {
            assert!(Instant::now() < start_deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(20));
        let ran_before_drain = sync_finished.load(Ordering::Acquire);

        release_gate.store(true, Ordering::Release);
        caller.join().expect("caller thread must finish once worker drains");
        worker.drain();

        assert!(
            !ran_before_drain,
            "Host::execute seam ran submit body without waiting for larp-submit to drain"
        );
        assert_eq!(
            *events.lock().unwrap_or_else(|e| e.into_inner()),
            vec!["worker_op", "host_submit"],
            "Host::execute seam must drain queued worker ops before running host submit"
        );

        // When already on the submit worker thread (IN_SUBMIT_WORKER) or inside
        // release_held (IN_RELEASE_HELD), Host::execute must not deadlock.
        entered.store(false, Ordering::Release);
        release_gate.store(false, Ordering::Release);
        worker.enqueue(1);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }

        let t0 = Instant::now();
        let mut ran_in_worker = false;
        {
            let _in_worker = InSubmitWorkerGuard::enter();
            crate::host::execute_sync_with(&[], |_| {
                ran_in_worker = true;
            });
        }
        let mut ran_in_release = false;
        {
            let _in_release = InReleaseHeldGuard::enter();
            crate::host::execute_sync_with(&[], |_| {
                ran_in_release = true;
            });
        }
        let reentrant_elapsed = t0.elapsed();

        release_gate.store(true, Ordering::Release);
        worker.drain();

        assert!(ran_in_worker && ran_in_release);
        assert!(
            reentrant_elapsed < Duration::from_millis(20),
            "Host::execute seam on IN_SUBMIT_WORKER / IN_RELEASE_HELD must not block ({reentrant_elapsed:?})"
        );
    }

    #[test]
    fn probe_43_worker_panic_drains_queued_signal_and_wakes_fence_waiter() {
        // `fence::signal` runs `release_held` over the process-wide `WAITING`
        // list, so it must not interleave with tests that park synthetic
        // entries there.
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        struct FenceGuard(This);
        impl Drop for FenceGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: valid Fence COM object created in this test.
                    unsafe {
                        let vtbl = *(self.0 as *const *const *const ());
                        let rel: extern "system" fn(This) -> u32 = std::mem::transmute(*vtbl.add(2));
                        let _ = rel(self.0);
                    }
                }
            }
        }

        struct EventGuard(windows_sys::Win32::Foundation::HANDLE);
        impl Drop for EventGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: valid Win32 event handle created in this test.
                    unsafe { CloseHandle(self.0) };
                }
            }
        }

        let mut fence: This = std::ptr::null_mut();
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut fence),
            S_OK
        );
        let _fence_guard = FenceGuard(fence);

        // SAFETY: creating an unnamed manual-reset Win32 event.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!event.is_null(), "CreateEventW must succeed");
        let _event_guard = EventGuard(event);

        // Register the Win32 event on the fence via SetEventOnCompletion (vtable slot 9).
        // SAFETY: valid Fence COM object and valid Win32 event handle.
        let hr = unsafe {
            let vtbl = *(fence as *const *const *const ());
            let set_ev: extern "system" fn(This, u64, *mut std::ffi::c_void) -> HRESULT =
                std::mem::transmute(*vtbl.add(9));
            set_ev(fence, 1, event)
        };
        assert_eq!(hr, S_OK);

        enum MockTitleOp {
            Gate,
            PanicExecute(&'static str),
            SignalFence(usize, u64),
        }

        let entered_gate = Arc::new(AtomicBool::new(false));
        let release_gate = Arc::new(AtomicBool::new(false));
        let entered_c = entered_gate.clone();
        let release_c = release_gate.clone();

        let worker = SubmitWorker::spawn("probe-43-panic-fence", || {}, move |op: MockTitleOp| match op {
            MockTitleOp::Gate => {
                entered_c.store(true, Ordering::Release);
                while !release_c.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            MockTitleOp::PanicExecute(msg) => panic!("{msg}"),
            MockTitleOp::SignalFence(f, v) => {
                let _ = crate::fence::signal(f as This, v);
            }
        })
        .expect("worker should spawn");

        worker.enqueue(MockTitleOp::Gate);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered_gate.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker did not enter gate");
            std::thread::sleep(Duration::from_millis(1));
        }

        // Title submits ExecuteCommandLists (panics), a second panicking op, then Signal(fence, 1),
        // then blocks on WaitForSingleObject without ever calling drain() or enqueue() again.
        worker.enqueue(MockTitleOp::PanicExecute("probe_43 primary worker panic"));
        worker.enqueue(MockTitleOp::PanicExecute("probe_43 secondary drain panic"));
        worker.enqueue(MockTitleOp::SignalFence(fence as usize, 1));
        release_gate.store(true, Ordering::Release);

        // SAFETY: waiting on our own valid Win32 event handle with a finite timeout.
        let wait_rc = unsafe { WaitForSingleObject(event, 1500) };
        assert_eq!(
            wait_rc, WAIT_OBJECT_0,
            "queued SubmitOp::Signal behind a panicking op must drain on the worker and wake WaitForSingleObject without another thread calling drain/enqueue"
        );
        assert_eq!(crate::fence::value(fence), 1);
        assert!(worker.has_panicked(), "worker must still record panicked state");
    }

    #[test]
    fn probe_43_empty_execute_must_not_drop_retired_object_for_held_run() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let base = crate::host::test_advance_idle_submission();
        let _async_guard = crate::host::test_enable_async_lifetime();

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        struct QueueGuard(This);
        impl Drop for QueueGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    let _ = release(self.0);
                }
            }
        }
        struct FenceGuard(This);
        impl Drop for FenceGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: valid Fence COM object created in this test.
                    unsafe {
                        let vtbl = *(self.0 as *const *const *const ());
                        let rel: extern "system" fn(This) -> u32 = std::mem::transmute(*vtbl.add(2));
                        let _ = rel(self.0);
                    }
                }
            }
        }

        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q1: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q1), S_OK);
        let _q1_guard = QueueGuard(q1);

        let mut gate_fence: This = std::ptr::null_mut();
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut gate_fence),
            S_OK
        );
        let _fence_guard = FenceGuard(gate_fence);

        // Queue q1 waits on gate_fence >= 1 so Op 1 becomes a Held::Run in q1.held.
        execute_wait_now(q1, gate_fence, 1);

        let ticket1 = crate::host::SubmitTicket::reserve();
        let dropped1 = Arc::new(AtomicBool::new(false));
        crate::host::retire(DropFlag(dropped1.clone()));

        run_submit_execute_with(
            q1 as usize,
            0,
            1,
            vec![(Vec::new(), Vec::new(), vec![0])],
            ticket1,
            |_, _, _| panic!("op 1 must be held while q1 waits on gate_fence"),
            || {
                release_held_with(false, Releaser::Queue, |_, _, _, _| {
                    panic!("held op 1 must not run while gate_fence is 0");
                })
            },
        );
        assert!(
            !dropped1.load(Ordering::Acquire),
            "retired object must remain alive after op 1 moves into q1.held"
        );

        // An empty SubmitOp::Execute runs while op 1's Held::Run is still waiting in q1.held.
        let ticket_empty = crate::host::SubmitTicket::reserve();
        run_submit_execute_with(
            q1 as usize,
            0,
            0,
            Vec::new(),
            ticket_empty,
            |_, _, _| {},
            || {
                release_held_with(false, Releaser::Queue, |_, _, _, _| {
                    panic!("held op 1 must still wait on gate_fence");
                })
            },
        );
        assert!(
            !dropped1.load(Ordering::Acquire),
            "empty SubmitOp::Execute must not clamp/drop retired objects while an earlier Held::Run still waits in queue.held"
        );

        // Also verify an immediate SubmitOp::Execute whose order is empty (mirroring
        // Host::execute_late returning early on order.is_empty()) does not wipe stamps
        // for q1's waiting Held::Run either.
        let mut q_empty: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q_empty), S_OK);
        let _q_empty_guard = QueueGuard(q_empty);
        let ticket_empty_order = crate::host::SubmitTicket::reserve();
        run_submit_execute_with(
            q_empty as usize,
            0,
            0,
            vec![(Vec::new(), Vec::new(), Vec::new())],
            ticket_empty_order,
            |_taken, order, _q| {
                // Mirrors Host::execute_late returning early when order.is_empty().
                assert!(order.is_empty());
            },
            || {
                release_held_with(false, Releaser::Queue, |_, _, _, _| {
                    panic!("held op 1 must still wait on gate_fence");
                })
            },
        );
        assert!(
            !dropped1.load(Ordering::Acquire),
            "empty-order immediate Execute must not drop retired objects while an earlier Held::Run still waits"
        );

        // An object retired AFTER op 1 is in q1.held must also survive an overtaking
        // submission finishing on another queue while op 1 is still blocked.
        let dropped2 = Arc::new(AtomicBool::new(false));
        crate::host::retire(DropFlag(dropped2.clone()));
        let overtake = crate::host::test_start_submission();
        assert_eq!(overtake, base + 1);
        crate::host::test_finish_submission(overtake);
        assert!(
            !dropped1.load(Ordering::Acquire) && !dropped2.load(Ordering::Acquire),
            "overtaking submission finishing must not drop objects still needed by Held::Run"
        );

        // Now unblock gate_fence so op 1 runs, then finish op 1's submission.
        crate::fence::set(gate_fence, 1);
        let mut ran_sub = 0u64;
        release_held_with(false, Releaser::Fence, |_, _, _, _| {
            ran_sub = crate::host::test_start_submission();
        });
        assert_eq!(ran_sub, overtake + 1);
        assert!(
            !dropped1.load(Ordering::Acquire) && !dropped2.load(Ordering::Acquire),
            "objects must stay alive until Held::Run submission {ran_sub} finishes"
        );
        crate::host::test_finish_submission(ran_sub);
        assert!(
            dropped1.load(Ordering::Acquire) && dropped2.load(Ordering::Acquire),
            "objects must drop cleanly once Held::Run submission {ran_sub} finishes"
        );

        // Releasing a queue that still holds an unrun Held::Run must complete its
        // SubmitTicket cleanly without leaking open sequences or stranding retired objects.
        let mut q_drop: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q_drop), S_OK);
        execute_wait_now(q_drop, gate_fence, 99);
        run_submit_execute_with(
            q_drop as usize,
            0,
            1,
            vec![(Vec::new(), Vec::new(), vec![0])],
            crate::host::SubmitTicket::reserve(),
            |_, _, _| panic!("q_drop must hold while gate_fence < 99"),
            || {},
        );
        let dropped_on_q_release = Arc::new(AtomicBool::new(false));
        crate::host::retire(DropFlag(dropped_on_q_release.clone()));
        assert!(!dropped_on_q_release.load(Ordering::Acquire));
        assert_eq!(release(q_drop), 0);
        assert!(
            dropped_on_q_release.load(Ordering::Acquire),
            "releasing a queue with an unrun Held::Run must complete its SubmitTicket and bury retired objects"
        );
        let (issued, done) = crate::host::submissions();
        assert_eq!(
            issued, done,
            "lifetime watermark must catch up after all Held::Run entries are finished or released"
        );
        assert_eq!(
            crate::host::lifetime_open_count(),
            0,
            "no open lifetime sequence may remain after all Held::Run entries are finished or released"
        );
    }

    #[test]
    fn probe_43_release_held_must_not_steal_active_pending_token_from_other_queue() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let base = crate::host::test_advance_idle_submission();
        let _async_guard = crate::host::test_enable_async_lifetime();

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        struct QueueGuard(This);
        impl Drop for QueueGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    let _ = release(self.0);
                }
            }
        }
        struct FenceGuard(This);
        impl Drop for FenceGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: valid Fence COM object created in this test.
                    unsafe {
                        let vtbl = *(self.0 as *const *const *const ());
                        let rel: extern "system" fn(This) -> u32 = std::mem::transmute(*vtbl.add(2));
                        let _ = rel(self.0);
                    }
                }
            }
        }

        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q1: This = std::ptr::null_mut();
        let mut q2: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q1), S_OK);
        let _q1_guard = QueueGuard(q1);
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q2), S_OK);
        let _q2_guard = QueueGuard(q2);

        let mut f1: This = std::ptr::null_mut();
        let mut f2: This = std::ptr::null_mut();
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut f1),
            S_OK
        );
        let _f1_guard = FenceGuard(f1);
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut f2),
            S_OK
        );
        let _f2_guard = FenceGuard(f2);

        // Place an unrelated Held::Run on q2 waiting on f2 >= 1, and make q1 wait on
        // f1 >= 1 (stays 0) before advancing f2 to 1 so q2's Held::Run fires inside
        // q1's release_held() rather than during execute_wait_now(q1, ...).
        execute_wait_now(q2, f2, 1);
        run_submit_execute_with(
            q2 as usize,
            0,
            1,
            vec![(Vec::new(), Vec::new(), vec![0])],
            crate::host::SubmitTicket::reserve(),
            |_, _, _| panic!("q2 must hold while f2 == 0"),
            || {},
        );

        // q1 waits on f1 >= 1 (stays 0) so q1's op must stay held while q2 runs in release_held.
        execute_wait_now(q1, f1, 1);
        crate::fence::set(f2, 1);
        let ticket_q1 = crate::host::SubmitTicket::reserve();
        let dropped_q1 = Arc::new(AtomicBool::new(false));
        crate::host::retire(DropFlag(dropped_q1.clone()));

        let mut q2_sub = 0u64;
        run_submit_execute_with(
            q1 as usize,
            0,
            1,
            vec![(Vec::new(), Vec::new(), vec![0])],
            ticket_q1,
            |_, _, _| panic!("q1 must hold while f1 == 0"),
            || {
                release_held_with(false, Releaser::Queue, |_, _, _, _| {
                    q2_sub = crate::host::test_start_submission();
                })
            },
        );
        assert_eq!(q2_sub, base + 1, "q2's ready Held::Run should run during release_held");

        // Finishing q2's submission MUST NOT bury q1's retired object because q1's Held::Run has not started yet.
        crate::host::test_finish_submission(q2_sub);
        assert!(
            !dropped_q1.load(Ordering::Acquire),
            "unrelated queue's Held::Run inside release_held stole q1's pending token and buried q1's retired object early"
        );

        // Now unblock f1 so q1's Held::Run starts and finishes.
        crate::fence::set(f1, 1);
        let mut q1_sub = 0u64;
        release_held_with(false, Releaser::Fence, |_, _, _, _| {
            q1_sub = crate::host::test_start_submission();
        });
        assert_eq!(q1_sub, q2_sub + 1);
        assert!(
            !dropped_q1.load(Ordering::Acquire),
            "q1's retired object must wait until q1's submission {q1_sub} finishes"
        );
        crate::host::test_finish_submission(q1_sub);
        assert!(
            dropped_q1.load(Ordering::Acquire),
            "q1's retired object must drop once q1's submission {q1_sub} finishes"
        );
    }

    #[test]
    fn probe_43_drain_notes_stall_doing_and_held_report_shows_worker_depth() {
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let entered_clone = entered.clone();
        let release_clone = release.clone();

        let worker = Arc::new(
            SubmitWorker::spawn("probe-43-stall", || {}, move |op: SubmitOp| {
                if matches!(op, SubmitOp::Signal { .. }) {
                    entered_clone.store(true, Ordering::Release);
                    while !release_clone.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            })
            .expect("worker should spawn"),
        );

        worker.enqueue(SubmitOp::Signal { queue: 0, fence: FenceRef::dummy_for_test(), value: 0 });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker did not enter signal op");
            std::thread::sleep(Duration::from_millis(1));
        }
        worker.enqueue(SubmitOp::Wait { queue: 0, fence: FenceRef::dummy_for_test(), value: 1 });
        worker.enqueue(SubmitOp::Wait { queue: 0, fence: FenceRef::dummy_for_test(), value: 2 });

        let report = held_report_with_worker(Some(&worker));

        let waiter_tid = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let waiter_tid_clone = waiter_tid.clone();
        let worker_drain = worker.clone();
        let waiter = std::thread::spawn(move || {
            waiter_tid_clone.store(crate::stall::current_tid(), Ordering::Release);
            worker_drain.drain();
        });

        let mut observed = crate::stall::Doing::Nothing;
        let observe_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < observe_deadline {
            let tid = waiter_tid.load(Ordering::Acquire);
            if tid != 0 {
                let d = crate::stall::doing_of_thread(tid);
                if d != crate::stall::Doing::Nothing && d != crate::stall::Doing::Idle {
                    observed = d;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        release.store(true, Ordering::Release);
        waiter.join().expect("waiter thread should finish");
        worker.drain();

        assert!(
            report
                .iter()
                .any(|line| line.contains("submit worker") && line.contains("pending 3") && line.contains("queued 2 ops")),
            "held_report must include the submit worker's pending and queued depth; got {report:?}"
        );
        assert_eq!(
            observed,
            crate::stall::Doing::SubmitWait,
            "SubmitWorker::drain must record stall::Doing::SubmitWait while waiting on the worker"
        );
        let final_tid = waiter_tid.load(Ordering::Acquire);
        assert_ne!(
            crate::stall::doing_of_thread(final_tid),
            crate::stall::Doing::SubmitWait,
            "SubmitWorker::drain must restore stall::doing after returning"
        );
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn probe_43_submit_worker_sets_copystat_own_thread_under_diagnostics() {
        let is_own = Arc::new(AtomicBool::new(false));
        let is_own_clone = is_own.clone();
        let worker = SubmitWorker::spawn("probe-43-copystat", submit_worker_start, move |_: u32| {
            is_own_clone.store(crate::copystat::is_own_thread(), Ordering::Release);
        })
        .expect("worker should spawn");
        worker.enqueue(1);
        worker.drain();
        assert!(
            is_own.load(Ordering::Acquire),
            "larp-submit worker must call copystat::own_thread() under diagnostics"
        );
    }

    #[test]
    fn probe_43_default_path_equals_dev_fps_accounting() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(!async_submit_enabled(), "LARP_ASYNC_SUBMIT must be off by default");
        assert!(
            !crate::host::async_lifetime_active(),
            "async lifetime tracking must stay inactive when LARP_ASYNC_SUBMIT is unset"
        );
        let _default_guard = crate::host::test_force_default_lifetime();
        let base = crate::host::test_advance_idle_submission();

        struct QueueGuard(This);
        impl Drop for QueueGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    let _ = release(self.0);
                }
            }
        }

        let assert_dev_fps = |step: &str| {
            assert!(
                !crate::host::async_lifetime_active(),
                "async lifetime tracking must stay inactive on default path at {step}"
            );
            assert_eq!(
                crate::host::lifetime_open_count(),
                0,
                "default-off path must never allocate open lifetime sequences at {step}"
            );
            assert_eq!(
                crate::host::submissions(),
                (crate::host::started(), crate::host::finished()),
                "default-off path diverged from dev/fps submissions() at {step}"
            );
        };

        assert_dev_fps("idle baseline");

        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q), S_OK);
        let _q_guard = QueueGuard(q);

        // 1. Legacy submit_cut enqueuing held parts behind an unmet memory-value wait.
        let gate_word = Box::new(0u64);
        let gate_addr = (&*gate_word as *const u64) as u64;
        enqueue_legacy_held_parts(
            q,
            vec![
                (
                    vec![crate::list::ValueWait::for_test_ge(gate_addr, 1)],
                    Vec::new(),
                    Vec::new(),
                ),
                (Vec::new(), Vec::new(), vec![0]),
            ],
        );
        assert_dev_fps("after legacy submit_cut held parts with memory-value wait");

        // 2. Forced release_held runs an empty-order cancelled part followed by a real part.
        let mut ran = 0usize;
        release_held_with(true, Releaser::Present, |_, _, order, _| {
            if order.is_empty() {
                // Mirrors Host::execute_late returning early on empty order.
                return;
            }
            let sub = crate::host::test_start_submission();
            assert_eq!(sub, base + 1);
            assert_eq!(crate::host::submissions(), (base + 1, base));
            assert_eq!(crate::host::lifetime_open_count(), 0);
            crate::host::test_finish_submission(sub);
            ran += 1;
        });
        assert_eq!(ran, 1);
        assert_dev_fps("after cancelled empty-order run and real held run");

        // 3. Queue release while holding an unrun legacy held part behind an unmet memory-value wait.
        let mut q_drop: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q_drop), S_OK);
        enqueue_legacy_held_parts(
            q_drop,
            vec![(
                vec![crate::list::ValueWait::for_test_ge(gate_addr, 99)],
                Vec::new(),
                vec![0],
            )],
        );
        assert_dev_fps("while unrun legacy held part sits on queue before release");
        assert_eq!(release(q_drop), 0);
        assert_dev_fps("after releasing queue with unrun legacy held part");
    }

    #[test]
    fn probe_43_r3_1_activated_held_run_survives_overtaking_immediate_execute() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let base = crate::host::test_advance_idle_submission();
        let _async_guard = crate::host::test_enable_async_lifetime();

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        struct QueueGuard(This);
        impl Drop for QueueGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    let _ = release(self.0);
                }
            }
        }
        struct FenceGuard(This);
        impl Drop for FenceGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: valid Fence COM object created in this test.
                    unsafe {
                        let vtbl = *(self.0 as *const *const *const ());
                        let rel: extern "system" fn(This) -> u32 = std::mem::transmute(*vtbl.add(2));
                        let _ = rel(self.0);
                    }
                }
            }
        }

        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q1: This = std::ptr::null_mut();
        let mut q2: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q1), S_OK);
        let _q1_guard = QueueGuard(q1);
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q2), S_OK);
        let _q2_guard = QueueGuard(q2);

        let mut gate_fence: This = std::ptr::null_mut();
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut gate_fence),
            S_OK
        );
        let _fence_guard = FenceGuard(gate_fence);

        // q1 waits on gate_fence >= 1; async Op 1 moves into q1.held.
        execute_wait_now(q1, gate_fence, 1);
        let worker_hold = SubmitWorker::spawn("probe-43-r3-1-hold", || {}, |op: SubmitOp| {
            if let SubmitOp::Execute { queue, kind, list_count, parts, ticket } = op {
                run_submit_execute_with(
                    queue,
                    kind,
                    list_count,
                    parts,
                    ticket,
                    |_, _, _| panic!("op 1 must be held while q1 waits"),
                    || {},
                );
            }
        })
        .expect("hold worker should spawn");
        enqueue_execute(&worker_hold, q1, 0, 1, vec![(Vec::new(), Vec::new(), vec![0])]);
        worker_hold.drain();

        let dropped = Arc::new(AtomicBool::new(false));
        crate::host::retire(DropFlag(dropped.clone()));
        assert!(!dropped.load(Ordering::Acquire), "retired object must stay alive while held");

        // Unblock q1. Inside release_held_with's run_part (AFTER q1's Held::Run has been
        // activated, BEFORE q1 calls start_submission), an overtaking immediate Execute
        // starts and finishes on q2 on another thread.
        crate::fence::set(gate_fence, 1);
        let overtaking_sub = Arc::new(AtomicU64::new(0));
        let overtaking_sub_c = overtaking_sub.clone();
        let q2_addr = q2 as usize;
        let mut held_sub = 0u64;
        let mut dropped_after_overtake = false;

        release_held_with(false, Releaser::Fence, |_, _, _, _| {
            let overtake_done = Arc::new(AtomicBool::new(false));
            let overtake_done_c = overtake_done.clone();
            let worker_overtake = SubmitWorker::spawn("probe-43-r3-1-overtake", || {}, {
                let overtaking_sub_c = overtaking_sub_c.clone();
                move |op: SubmitOp| {
                    if let SubmitOp::Execute { queue, kind, list_count, parts, ticket } = op {
                        run_submit_execute_with(
                            queue,
                            kind,
                            list_count,
                            parts,
                            ticket,
                            |_, _, _| {
                                let sub = crate::host::test_start_submission();
                                overtaking_sub_c.store(sub, Ordering::Release);
                                crate::host::test_finish_submission(sub);
                            },
                            || {},
                        );
                        overtake_done_c.store(true, Ordering::Release);
                    }
                }
            })
            .expect("overtake worker should spawn");
            enqueue_execute(&worker_overtake, q2_addr as This, 0, 1, vec![(Vec::new(), Vec::new(), vec![0])]);
            let deadline = Instant::now() + Duration::from_secs(2);
            while !overtake_done.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline, "overtaking immediate Execute did not finish");
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(worker_overtake);

            dropped_after_overtake = dropped.load(Ordering::Acquire);
            held_sub = crate::host::test_start_submission();
        });

        assert_eq!(overtaking_sub.load(Ordering::Acquire), base + 1);
        assert_eq!(held_sub, base + 2);
        assert!(
            !dropped_after_overtake,
            "R3-1 UAF: overtaking immediate Execute finishing after Held::Run activate() dropped held run's retired object"
        );
        assert!(
            !dropped.load(Ordering::Acquire),
            "retired object must stay alive until held submission {held_sub} finishes"
        );
        crate::host::test_finish_submission(held_sub);
        assert!(
            dropped.load(Ordering::Acquire),
            "retired object must drop once held submission {held_sub} finishes"
        );
    }

    #[test]
    fn probe_43_r3_2a_cancelled_held_run_must_not_strand_slotfree_fifo() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _base = crate::host::test_advance_idle_submission();

        static PUSHED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
        PUSHED.lock().unwrap_or_else(|e| e.into_inner()).clear();

        extern "system" fn fake_push(slot: u64) -> u64 {
            PUSHED.lock().unwrap_or_else(|e| e.into_inner()).push(slot);
            0
        }
        struct ResetPush;
        impl Drop for ResetPush {
            fn drop(&mut self) {
                crate::slotfree::placed(0);
            }
        }
        struct FenceGuard(This);
        impl Drop for FenceGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: valid Fence COM object created in this test.
                    unsafe {
                        let vtbl = *(self.0 as *const *const *const ());
                        let rel: extern "system" fn(This) -> u32 = std::mem::transmute(*vtbl.add(2));
                        let _ = rel(self.0);
                    }
                }
            }
        }

        crate::slotfree::placed(fake_push as *const () as usize);
        let _reset = ResetPush;

        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut gate_fence: This = std::ptr::null_mut();
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut gate_fence),
            S_OK
        );
        let _fence_guard = FenceGuard(gate_fence);

        // Part 1 (default-off path): a cancelled legacy held run must not strand slotfree's FIFO head.
        {
            let _default_guard = crate::host::test_force_default_lifetime();
            let mut slot_default_word = 0x1111_2222u32;
            let slot_default = (&mut slot_default_word as *mut u32) as u64;
            crate::slotfree::defer(slot_default);
            crate::frame::advance_for_test(4);

            let mut q_default: This = std::ptr::null_mut();
            assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q_default), S_OK);
            execute_wait_now(q_default, gate_fence, 1);
            enqueue_legacy_held_parts(q_default, vec![(Vec::new(), Vec::new(), Vec::new())]);
            crate::slotfree::send();
            assert_eq!(release(q_default), 0);
            crate::slotfree::send();

            let pushed_default = PUSHED.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert!(
                pushed_default.contains(&slot_default),
                "R3-2a: cancelled held run on default path stranded slotfree FIFO head ({pushed_default:?})"
            );
        }

        // Part 2 (async path): a cancelled async held run must also not strand slotfree's FIFO head.
        {
            let _async_guard = crate::host::test_enable_async_lifetime();
            PUSHED.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let mut slot_async_word = 0x3333_4444u32;
            let slot_async = (&mut slot_async_word as *mut u32) as u64;
            crate::slotfree::defer(slot_async);
            crate::frame::advance_for_test(4);

            let mut q_async: This = std::ptr::null_mut();
            assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q_async), S_OK);
            execute_wait_now(q_async, gate_fence, 2);
            let worker = SubmitWorker::spawn("probe-43-r3-2a", || {}, |op: SubmitOp| {
                if let SubmitOp::Execute { queue, kind, list_count, parts, ticket } = op {
                    run_submit_execute_with(
                        queue,
                        kind,
                        list_count,
                        parts,
                        ticket,
                        |_, _, _| panic!("op must be held while q_async waits"),
                        || {},
                    );
                }
            })
            .expect("worker should spawn");
            enqueue_execute(&worker, q_async, 0, 1, vec![(Vec::new(), Vec::new(), vec![0])]);
            worker.drain();

            crate::slotfree::send();
            assert!(
                PUSHED.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
                "slot must stay held while async Held::Run is pending"
            );
            assert_eq!(release(q_async), 0);
            crate::slotfree::send();

            let pushed_async = PUSHED.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert!(
                pushed_async.contains(&slot_async),
                "R3-2a: cancelled async held run stranded slotfree FIFO head ({pushed_async:?})"
            );
        }
    }

    #[test]
    fn probe_43_r3_2b_overtaking_submission_must_not_let_slotfree_or_pieces_recycle_early() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let base = crate::host::test_advance_idle_submission();
        let _async_guard = crate::host::test_enable_async_lifetime();

        static PUSHED_SLOT: AtomicU64 = AtomicU64::new(0);
        PUSHED_SLOT.store(0, Ordering::SeqCst);

        extern "system" fn fake_push(slot: u64) -> u64 {
            PUSHED_SLOT.store(slot, Ordering::SeqCst);
            0
        }
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                crate::slotfree::placed(0);
                crate::pieces::test_clear_resting();
            }
        }
        struct QueueGuard(This);
        impl Drop for QueueGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    let _ = release(self.0);
                }
            }
        }
        struct FenceGuard(This);
        impl Drop for FenceGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: valid Fence COM object created in this test.
                    unsafe {
                        let vtbl = *(self.0 as *const *const *const ());
                        let rel: extern "system" fn(This) -> u32 = std::mem::transmute(*vtbl.add(2));
                        let _ = rel(self.0);
                    }
                }
            }
        }

        crate::slotfree::placed(fake_push as *const () as usize);
        crate::pieces::test_clear_resting();
        let _reset = ResetGuard;

        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q1: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q1), S_OK);
        let _q1_guard = QueueGuard(q1);

        let mut gate_fence: This = std::ptr::null_mut();
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut gate_fence),
            S_OK
        );
        let _fence_guard = FenceGuard(gate_fence);

        // q1 waits on gate_fence >= 1; async Op 1 moves into q1.held.
        execute_wait_now(q1, gate_fence, 1);
        let worker = SubmitWorker::spawn("probe-43-r3-2b", || {}, |op: SubmitOp| {
            if let SubmitOp::Execute { queue, kind, list_count, parts, ticket } = op {
                run_submit_execute_with(
                    queue,
                    kind,
                    list_count,
                    parts,
                    ticket,
                    |_, _, _| panic!("op 1 must be held while q1 waits"),
                    || {},
                );
            }
        })
        .expect("worker should spawn");
        enqueue_execute(&worker, q1, 0, 1, vec![(Vec::new(), Vec::new(), vec![0])]);
        worker.drain();

        // Stamp both a freed view slot (slotfree) and a released buffer piece (pieces)
        // while q1's Held::Run is waiting.
        let mut slot_word = 0x5555_6666u32;
        let slot_addr = (&mut slot_word as *mut u32) as u64;
        crate::slotfree::defer(slot_addr);
        crate::frame::advance_for_test(4);
        crate::slotfree::send();
        assert_eq!(PUSHED_SLOT.load(Ordering::SeqCst), 0);

        assert_eq!(crate::pieces::test_push_resting_unit(), 1);
        assert_eq!(crate::pieces::test_settle_resting_len(), 1);

        // An overtaking submission on another queue starts and finishes while q1 still waits.
        let overtake = crate::host::test_start_submission();
        assert_eq!(overtake, base + 1);
        crate::host::test_finish_submission(overtake);

        crate::slotfree::send();
        let slot_pushed_early = PUSHED_SLOT.load(Ordering::SeqCst);
        let pieces_left_after_overtake = crate::pieces::test_settle_resting_len();

        // Unblock and finish q1's Held::Run before asserting so no state leaks on failure.
        crate::fence::set(gate_fence, 1);
        let mut held_sub = 0u64;
        release_held_with(false, Releaser::Fence, |_, _, _, _| {
            held_sub = crate::host::test_start_submission();
        });
        assert_eq!(held_sub, overtake + 1);
        let pieces_left_while_held_running = crate::pieces::test_settle_resting_len();
        crate::host::test_finish_submission(held_sub);
        crate::slotfree::send();
        let slot_pushed_after_held = PUSHED_SLOT.load(Ordering::SeqCst);
        let pieces_left_after_held = crate::pieces::test_settle_resting_len();

        assert_eq!(
            slot_pushed_early, 0,
            "R3-2b: overtaking submission finishing while Held::Run waits recycled slotfree slot early"
        );
        assert_eq!(
            pieces_left_after_overtake, 1,
            "R3-2b: overtaking submission finishing while Held::Run waits recycled pieces units early"
        );
        assert_eq!(
            pieces_left_while_held_running, 1,
            "pieces units must stay resting while Held::Run submission {held_sub} is still running"
        );
        assert_eq!(
            slot_pushed_after_held, slot_addr,
            "slotfree slot must be pushed once Held::Run submission {held_sub} finishes"
        );
        assert_eq!(
            pieces_left_after_held, 0,
            "pieces units must settle once Held::Run submission {held_sub} finishes"
        );
    }

    #[test]
    fn probe_43_r4_multipart_async_execute_tracks_immediate_overtaken_and_cancelled_parts() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let base = crate::host::test_advance_idle_submission();
        let _async_guard = crate::host::test_enable_async_lifetime();

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        struct ResetPieces;
        impl Drop for ResetPieces {
            fn drop(&mut self) {
                crate::pieces::test_clear_resting();
            }
        }
        crate::pieces::test_clear_resting();
        let _reset_pieces = ResetPieces;

        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q1: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q1), S_OK);

        let gate_word = Box::new(0u64);
        let gate_addr = (&*gate_word as *const u64) as u64;

        // Multi-part async Execute:
        // - part 0: no wait -> runs immediately and finishes on GPU right away.
        // - part 1: waits on gate >= 1 -> becomes Held::Run #1.
        // - part 2: waits on gate >= 2 -> becomes Held::Run #2.
        let ticket = crate::host::SubmitTicket::reserve();
        let dropped = Arc::new(AtomicBool::new(false));
        crate::host::retire(DropFlag(dropped.clone()));
        assert_eq!(crate::pieces::test_push_resting_unit(), 1);

        let mut immediate_sub = 0u64;
        run_submit_execute_with(
            q1 as usize,
            0,
            3,
            vec![
                (Vec::new(), Vec::new(), vec![0]),
                (vec![crate::list::ValueWait::for_test_ge(gate_addr, 1)], Vec::new(), vec![0]),
                (vec![crate::list::ValueWait::for_test_ge(gate_addr, 2)], Vec::new(), vec![0]),
            ],
            ticket,
            |_, _, _| {
                immediate_sub = crate::host::test_start_submission();
                crate::host::test_finish_submission(immediate_sub);
            },
            || {},
        );
        assert_eq!(immediate_sub, base + 1);
        assert!(
            !dropped.load(Ordering::Acquire) && crate::pieces::test_settle_resting_len() == 1,
            "finishing part 0 must not free objects while parts 1 and 2 are still held"
        );

        // An overtaking submission starts and finishes while parts 1 and 2 wait.
        let overtake = crate::host::test_start_submission();
        crate::host::test_finish_submission(overtake);
        assert!(
            !dropped.load(Ordering::Acquire) && crate::pieces::test_settle_resting_len() == 1,
            "overtaking submission must not free objects while multi-part Held::Run entries wait"
        );

        // Releasing q1 cancels both remaining Held::Run parts -> completes the sequence cleanly.
        assert_eq!(release(q1), 0);
        assert!(
            dropped.load(Ordering::Acquire),
            "cancelling remaining held parts must bury retired object cleanly"
        );
        assert_eq!(
            crate::pieces::test_settle_resting_len(),
            0,
            "cancelling remaining held parts must settle resting pieces without stranding"
        );
    }

    /// A fence's release through its table (slot 2): its references left.
    fn release_fence(f: This) -> u32 {
        // SAFETY: a live fence of ours.
        unsafe {
            let vtbl = *(f as *const *const *const ());
            let rel: extern "system" fn(This) -> u32 = std::mem::transmute(*vtbl.add(2));
            rel(f)
        }
    }

    #[test]
    fn a_held_wait_or_signal_keeps_its_fence_alive() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q), S_OK);
        let mut gate: This = std::ptr::null_mut();
        let mut out: This = std::ptr::null_mut();
        for f in [&mut gate, &mut out] {
            assert_eq!(crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], f), S_OK);
        }
        assert_eq!(wait(q, gate, 1), S_OK);
        assert_eq!(signal(q, out, 5), S_OK);
        // The title lets go of the signalled fence while the queue holds its
        // signal: the held signal keeps it. (The test keeps one more, so the
        // fence is read below while alive.)
        assert_eq!(crate::object::add_ref(out), 3);
        assert_eq!(release_fence(out), 2, "a held signal does not keep its fence");
        assert_eq!(crate::fence::signal(gate, 1), S_OK);
        assert_eq!(crate::fence::value(out), 5);
        // Delivered: the held entries' references are let go.
        assert_eq!(release_fence(out), 0);
        assert_eq!(release_fence(gate), 0);
        // A queue freed while it holds a wait lets go of the wait's fence.
        let mut late: This = std::ptr::null_mut();
        assert_eq!(crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut late), S_OK);
        assert_eq!(wait(q, late, 1), S_OK);
        assert_eq!(release(q), 0);
        assert_eq!(release_fence(late), 0);
    }

    #[test]
    fn probe_43_async_submit_op_keeps_fence_alive_and_reports_held_entries() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q), S_OK);
        let mut gate: This = std::ptr::null_mut();
        let mut out: This = std::ptr::null_mut();
        let mut title_dropped: This = std::ptr::null_mut();
        for f in [&mut gate, &mut out, &mut title_dropped] {
            assert_eq!(
                crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], f),
                S_OK
            );
        }

        let entered_gate = Arc::new(AtomicBool::new(false));
        let release_gate = Arc::new(AtomicBool::new(false));
        let entered_c = entered_gate.clone();
        let release_c = release_gate.clone();

        let worker = SubmitWorker::spawn("probe-43-fence-ref", || {}, move |op: SubmitOp| {
            if matches!(&op, SubmitOp::Signal { queue: 0, .. }) {
                entered_c.store(true, Ordering::Release);
                while !release_c.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                return;
            }
            run_submit_op(op);
        })
        .expect("worker should spawn");
        // Declared after `worker`, so it drops first: a failed assertion below
        // opens the gate before `SubmitWorker::drop` joins the worker.
        struct OpenGateOnDrop(Arc<AtomicBool>);
        impl Drop for OpenGateOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _open_gate = OpenGateOnDrop(release_gate.clone());

        // Block the worker so queued Wait and Signal ops stay pending while the title releases fences.
        worker.enqueue(SubmitOp::Signal {
            queue: 0,
            fence: FenceRef::dummy_for_test(),
            value: 0,
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered_gate.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "worker did not enter gate");
            std::thread::sleep(Duration::from_millis(1));
        }

        worker.enqueue(SubmitOp::Wait {
            queue: q as usize,
            fence: FenceRef::new(gate),
            value: 1,
        });
        worker.enqueue(SubmitOp::Signal {
            queue: q as usize,
            fence: FenceRef::new(out),
            value: 5,
        });
        worker.enqueue(SubmitOp::Signal {
            queue: q as usize,
            fence: FenceRef::new(title_dropped),
            value: 9,
        });

        // Queued SubmitOp::Wait and SubmitOp::Signal must hold their own COM references
        // so releasing the title's reference while queued does not free the fence.
        assert_eq!(crate::object::add_ref(out), 3);
        assert_eq!(release_fence(out), 2, "queued SubmitOp::Signal must keep its fence alive");
        assert_eq!(
            release_fence(title_dropped),
            1,
            "releasing title's last ref while SubmitOp::Signal is queued must leave worker's FenceRef"
        );

        release_gate.store(true, Ordering::Release);
        worker.drain();

        // After the worker runs Wait/Signal, q holds Held::Wait(gate, 1) and Held::Signal(out/title_dropped).
        // Verify held_report_with_worker formats FenceRef-backed entries cleanly alongside worker depth.
        let report = held_report_with_worker(Some(&worker));
        assert!(
            report.iter().any(|l| l.contains("stands at a wait for the fence") && l.contains("2 signals")),
            "expected held_report to format FenceRef wait and signals; got {report:?}"
        );

        // Also check held_report when a queue stands directly at Held::Signal and 4-field Held::Run.
        let mut q_sig: This = std::ptr::null_mut();
        assert_eq!(create(std::ptr::null_mut(), &desc, &QUEUE_IIDS[0], &mut q_sig), S_OK);
        {
            // Hold `RELEASING` while `q_sig` carries synthetic entries in
            // `WAITING`, so no `release_held` pass (a fence signal, the late
            // helper, the value watcher) can run them; `held_report` only
            // try-locks `WAITING`. Take `q_sig` back off before letting go.
            let _one = releasing(Releaser::Queue);
            {
                let mut held = lock(&queue(q_sig).held);
                held.push(Held::Signal(FenceRef::new(out), 7));
            }
            lock(&WAITING).push(q_sig as usize);
            let report_sig = held_report_with_worker(None);
            let report_run = {
                {
                    let mut held = lock(&queue(q_sig).held);
                    held.clear();
                    held.push(Held::Run(Vec::new(), vec![0], [0; 2], None));
                }
                held_report_with_worker(None)
            };
            lock(&queue(q_sig).held).clear();
            lock(&WAITING).retain(|&w| w != q_sig as usize);
            assert!(
                report_sig.iter().any(|l| l.contains("stands at a signal of the fence") && l.contains("to 7")),
                "expected held_report to format leading Held::Signal(FenceRef); got {report_sig:?}"
            );
            assert!(
                report_run.iter().any(|l| l.contains("stands at a submission of 1 lists")),
                "expected held_report to format leading 4-field Held::Run; got {report_run:?}"
            );
        }
        assert_eq!(release(q_sig), 0);

        // Delivering gate = 1 sets both held signals and releases their FenceRefs cleanly.
        assert_eq!(crate::fence::signal(gate, 1), S_OK);
        assert_eq!(crate::fence::value(out), 5);
        assert_eq!(release_fence(out), 0);
        assert_eq!(release_fence(gate), 0);

        // Releasing a queue holding the last reference to a wait fence drops it cleanly.
        let mut last_ref: This = std::ptr::null_mut();
        assert_eq!(
            crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut last_ref),
            S_OK
        );
        assert_eq!(wait(q, last_ref, 1), S_OK);
        assert_eq!(release_fence(last_ref), 1, "Held::Wait must keep last_ref alive");
        assert_eq!(release(q), 0);
    }

    #[test]
    fn drain_wait_attributed_to_caller() {
        let _guard = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _on = crate::frametime::force_enabled_for_test(true);
        let _ = crate::submitphase::swap_snapshot();

        struct ClearDrainHook;
        impl Drop for ClearDrainHook {
            fn drop(&mut self) {
                *TEST_DRAIN_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }

        let started = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let started_w = started.clone();
        let release_w = release.clone();

        let worker = Arc::new(
            SubmitWorker::spawn_bounded("test-drain-wait", 4, || {}, move |op: u32| {
                if op == 1 {
                    assert!(in_submit_worker(), "worker thread must report in_submit_worker()");
                    assert_eq!(
                        crate::submitphase::current_thread_class(),
                        1,
                        "larp-submit worker must map to thread class 1"
                    );
                    started_w.wait();
                    release_w.wait();
                }
            })
            .expect("worker should spawn"),
        );
        worker.enable_telemetry_for_test();

        let hook_worker = worker.clone();
        *TEST_DRAIN_HOOK.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Arc::new(move |by| hook_worker.drain_for(by)));
        let _clear = ClearDrainHook;

        worker.enqueue(1);
        started.wait();

        let drainer = std::thread::spawn(|| {
            drain_submit_worker_for(Drainer::ResourceRelease);
        });

        // Wait until the drainer is actually blocked in the condvar wait.
        let deadline = Instant::now() + Duration::from_secs(2);
        while lock(&worker.shared.state).drain_waiters == 0 {
            assert!(Instant::now() < deadline, "drainer never entered condvar wait");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(8));
        release.wait();
        drainer.join().expect("drainer thread should finish");

        let snap = crate::submitphase::swap_snapshot();
        assert!(
            snap.drain_wait_ns[Drainer::ResourceRelease as usize] > 0,
            "ResourceRelease drain wait must be > 0, got {:?}",
            snap.drain_wait_ns
        );
        for (i, &ns) in snap.drain_wait_ns.iter().enumerate() {
            if i != Drainer::ResourceRelease as usize {
                assert_eq!(
                    ns, 0,
                    "unrelated Drainer bucket {i} must be 0, got {ns} (all: {:?})",
                    snap.drain_wait_ns
                );
            }
        }

        // An already-idle drain must add 0 ns.
        drain_submit_worker_for(Drainer::ResourceRelease);
        drain_submit_worker_for(Drainer::Present);
        drain_submit_worker();
        let idle_snap = crate::submitphase::swap_snapshot();
        assert_eq!(
            idle_snap.drain_wait_ns,
            [0u64; Drainer::COUNT],
            "idle drain must add 0 ns"
        );
    }
}
