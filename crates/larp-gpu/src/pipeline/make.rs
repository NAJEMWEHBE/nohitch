//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! across the top of the picture ([`progress`]). Translating a shader and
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
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    made: OnceLock<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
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
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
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
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: Some(base.clone()),
        }
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(&self) {
        if self.made.get().is_some() {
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
        // A graphics pipeline nothing has asked for is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        let warming = !self.computes() && self.asked.load(Ordering::Relaxed) == u64::MAX;
        let (mut made, passed) = super::blobs::unless_on_disk(warming, host);
        if passed {
            let released = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
                if !asked {
                    self.warmed.store(true, Ordering::Relaxed);
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                }
                !asked
            };
            if released {
                let (lock, done) = &DONE;
                let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                done.notify_all();
                return;
            }
            made = host();
        }
        let compute = made.is_some() && self.computes();
        let keep = made.is_none() || compute || {
            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
            if !asked {
                self.warmed.store(true, Ordering::Relaxed);
                self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            }
            asked
        };
        if keep {
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            let _ = self.made.set(made);
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(made);
        }
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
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

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    if p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        && let Some(base) = &p.base
    {
        // The next start makes the variant with its pipeline ([`listed`]).
        super::created::note_quad(&base.key);
    }
    if p.made.get().is_none() {
        let stood = Instant::now();
        start(p, REQUESTED);
        let waited = if waits_for_all() {
            wait_for(p, frame);
            true
        } else {
            let mut waited = wait(p, frame);
            if p.made.get().is_none() && p.lasting() && p.asked.load(Ordering::Relaxed) == frame {
                waited |= wait_lasting(p, frame);
            }
            waited
        };
        note_stood(waited, stood.elapsed().as_micros() as u64, p.made.get().is_none());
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
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() {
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
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("larp-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                if at != 0
                    && (WAITING.load(Ordering::Relaxed) != 0
                        || IN_WAIT.load(Ordering::Relaxed) != 0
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
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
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
///   decoration bake's first draw (`PS_BakeDecorations`) waited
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
    if state != QUEUED && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
fn make_here(p: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    p.make();
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    STOOD[2].fetch_add(1, Ordering::Relaxed);
    finished();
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
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
fn quad_key(key: &str) -> String {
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

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`LARP_SKIP_PIPELINES`).
fn queue(p: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it.
    if p.warmed.load(Ordering::Relaxed) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, QUEUED);
    }
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    queue(&p);
    p
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// With each listed pipeline the quad mask variant ([`Pending::quad_of`])
/// if it draws to a target set a variant was drawn with. The title sets a
/// quad sample mask for the fading draws of its G-buffer draw lists, LOD
/// cross-fades and entity alpha, and one title pipeline serves its masked
/// and unmasked draws:
/// which pipelines fade is said only at the draw, but a creation
/// says what it draws to. In one run 382 of the 451 pipelines with a
/// variant drew to the two six-target sets, which 6,924 of the listed
/// creations do.
fn listed() {
    HOLD.store(true, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("larp-pipelines-listed".into()).spawn(|| {
        let began = Instant::now();
        let list = super::created::list();
        let containers = super::created::containers();
        let with_variant = super::created::quads();
        let target_sets: HashSet<String> = list
            .iter()
            .filter(|listed| with_variant.contains(&listed.key()))
            .filter_map(|listed| Some(listed.graphics()?.target_set()))
            .collect();
        let [mut queued, mut variants, mut without_shader] = [0u64; 3];
        for listed in &list {
            let shaders: Option<Vec<Arc<Shader>>> = listed
                .shaders
                .iter()
                .map(|(stage, hash)| containers.get(hash).map(|container| super::shader(stage, container)))
                .collect();
            let Some(shaders) = shaders else {
                without_shader += 1;
                continue;
            };
            let graphics = listed.graphics();
            let variant = graphics.as_ref().is_some_and(|g| target_sets.contains(&g.target_set()));
            let p = shared(Pending::new(shaders, graphics));
            queue(&p);
            queued += 1;
            if variant {
                queue(&shared(Pending::quad_of(&p)));
                variants += 1;
            }
        }
        tracing::info!(
            listed = list.len(),
            queued,
            quad_mask_variants = variants,
            their_target_sets = target_sets.len(),
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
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
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued. The title's menu shows and its world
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

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Returns when no pipeline is queued or being made: called on the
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
    let began = Instant::now();
    let waiting = WAITING.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    while WAITING.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    tracing::info!(
        queued_at_its_start = waiting,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// [`FINISHED`] (the performance overlay's rate of making).
pub(crate) fn finished_total() -> u64 {
    FINISHED.load(Ordering::Relaxed)
}

/// One left the queue made.
fn finished() {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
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
        // What was finished when the batch began, and since when the queue is empty.
        let mut batch_from = FINISHED.load(Ordering::Relaxed);
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<(u64, u64)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let waiting = WAITING.load(Ordering::Relaxed);
            let made = FINISHED.load(Ordering::Relaxed).saturating_sub(batch_from);
            let of = made + waiting;
            let hold = HOLD.load(Ordering::Relaxed);
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                if hold && LISTED_QUEUED.load(Ordering::Relaxed) && since.elapsed() >= HOLD_EMPTY {
                    HOLD.store(false, Ordering::Relaxed);
                    tracing::info!(made, "pipelines: every queued one is made, the title gets its input");
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = FINISHED.load(Ordering::Relaxed);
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
fn wait(p: &Pending, frame: u64) -> bool {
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
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

struct Queue {
    queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            queued: VecDeque::new(),
            requested: VecDeque::new(),
        }
    }

    /// Queues a pipeline, or puts a queued one among those asked for.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else {
            self.queued.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self) -> Option<Arc<Pending>> {
        // A requested entry can have been claimed by a title thread ([`claim`]).
        let requested = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED);
        // A queued entry can have been asked for since, and claimed.
        let p = requested.or_else(|| {
            std::iter::from_fn(|| self.queued.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
        })?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }

    /// Whether [`Queue::pop`] would give a pipeline now; takes nothing a
    /// title thread could still [`claim`]. Entries `pop` would pass over at
    /// the fronts (claimed, or asked for since and queued again ahead) are let
    /// go here as `pop` lets them go.
    fn has_work(&mut self) -> bool {
        while self.requested.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != REQUESTED) {
            self.requested.pop_front();
        }
        while self.queued.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != QUEUED) {
            self.queued.pop_front();
        }
        !self.requested.is_empty() || !self.queued.is_empty()
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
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
        AVAILABLE.notify_one();
    }
}

/// A worker's next pipeline, with the compile slot it is made under and
/// whether the worker waited for that slot.
///
/// The worker waits for work first, holding no slot ([`wait_for_work`]): a
/// worker that held its slot while it slept on an empty queue counted as a
/// compile, and with the slots held to fewer than the workers by a low commit
/// headroom ([`compile_slots`]) the idle ones held every slot and the rest
/// waited for one with nothing compiling. With work there it takes a slot,
/// the pipeline still in the queue for a title thread to [`claim`]
/// meanwhile, and then the pipeline ([`try_take`]); if one was claimed from
/// under it, the slot goes back at once and the worker waits again.
fn take_work<'g>(
    queue: &Mutex<Queue>,
    available: &Condvar,
    gate: &'g CompileGate,
    slots: impl Fn() -> usize,
) -> (CompileTicket<'g>, bool, Arc<Pending>) {
    loop {
        wait_for_work(queue, available);
        if let Some(taken) = try_take(queue, gate, &slots) {
            return taken;
        }
    }
}

/// Waits until the queue has a pipeline for a worker; pops nothing.
fn wait_for_work(queue: &Mutex<Queue>, available: &Condvar) {
    let mut held = queue.lock().unwrap_or_else(|e| e.into_inner());
    while !held.has_work() {
        held = available.wait(held).unwrap_or_else(|e| e.into_inner());
    }
}

/// Takes a compile slot, then the next pipeline under it; `None`, with the
/// slot given back, when there is none any more (a title thread claimed it,
/// or another worker took it, while this one waited for its slot).
fn try_take<'g>(
    queue: &Mutex<Queue>,
    gate: &'g CompileGate,
    slots: impl Fn() -> usize,
) -> Option<(CompileTicket<'g>, bool, Arc<Pending>)> {
    let (ticket, waited) = gate.enter(slots);
    let p = queue.lock().unwrap_or_else(|e| e.into_inner()).pop();
    // (dropped here, the ticket frees its slot when there is no pipeline)
    p.map(|p| (ticket, waited, p))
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
    tracing::info!(
        workers,
        asked = asked.is_some(),
        commit_headroom_gb = format_args!("{:.1}", commit_gb.unwrap_or(f64::NAN)),
        "host pipeline workers: started (compiles at once held to one per GiB of commit headroom over 2 GiB)"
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

/// The commit headroom no pipeline compile may take: below this much the
/// workers compile one at a time.
const COMMIT_RESERVE: u64 = 2 * GIB;

/// What the PC can still commit, in bytes (`GlobalMemoryStatusEx`'s
/// `ullAvailPageFile`: the commit limit less the commit charge). A driver's
/// compile commits hundreds of MB while it runs; with every worker
/// compiling at once on a PC near its commit limit, a cold start took the
/// charge to the limit, and the driver's allocations then fail
/// (`E_OUTOFMEMORY`) or the system refuses to grow the pagefile.
pub fn available_commit_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some(m.ullAvailPageFile)
}

/// How many pipelines may compile at once with `avail_commit_bytes` of
/// commit headroom: one per whole GiB above [`COMMIT_RESERVE`], at most
/// `max_workers`, at least one (so the queue always moves).
pub fn effective_compile_slots(max_workers: usize, avail_commit_bytes: u64) -> usize {
    let above = avail_commit_bytes.saturating_sub(COMMIT_RESERVE) / GIB;
    usize::try_from(above).unwrap_or(usize::MAX).min(max_workers).max(1)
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
/// started and the commit headroom (all of them when it is not known).
fn compile_slots() -> usize {
    let workers = usize::try_from(WORKERS.load(Ordering::Relaxed)).unwrap_or(MOST_WORKERS).max(1);
    let slots = available_commit_bytes().map_or(workers, |avail| effective_compile_slots(workers, avail));
    if slots < workers && !THROTTLE_SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            slots,
            workers,
            commit_headroom_gb = format_args!(
                "{:.1}",
                available_commit_bytes().unwrap_or(0) as f64 / GIB as f64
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
                    // Below the title's own threads (loading, recording).
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        use windows::Win32::System::Threading::*;
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    }
                    loop {
                        let asked = Instant::now();
                        let (_slot, waited, p) = take_work(&QUEUE, &AVAILABLE, &COMPILE_GATE, compile_slots);
                        if waited {
                            SLOT_WAITS.fetch_add(1, Ordering::Relaxed);
                        }
                        let began = Instant::now();
                        BUSY.fetch_add(1, Ordering::Relaxed);
                        p.make();
                        BUSY.fetch_sub(1, Ordering::Relaxed);
                        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                        WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
                        WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
                        finished();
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
        assert_eq!(compile_slots_of(12, 5 * GIB), 3);
    }

    #[test]
    fn compile_slots_follow_commit_headroom() {
        // At or under the 2 GiB reserve: one at a time.
        assert_eq!(effective_compile_slots(15, 0), 1);
        assert_eq!(effective_compile_slots(15, GIB), 1);
        assert_eq!(effective_compile_slots(15, 2 * GIB), 1);
        // A part of a GiB over the reserve is not a slot.
        assert_eq!(effective_compile_slots(15, 3 * GIB - 1), 1);
        assert_eq!(effective_compile_slots(15, 3 * GIB), 1);
        assert_eq!(effective_compile_slots(15, 4 * GIB), 2);
        assert_eq!(effective_compile_slots(15, 10 * GIB + GIB / 2), 8);
        // Never more than the workers, never fewer than one.
        assert_eq!(effective_compile_slots(15, 64 * GIB), 15);
        assert_eq!(effective_compile_slots(24, u64::MAX), 24);
        assert_eq!(effective_compile_slots(0, 64 * GIB), 1);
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
    fn bulk_building_is_hold_or_phases() {
        // The two flags are process-wide: this is the only test that sets them.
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
        std::thread::scope(|s| {
            s.spawn(|| {
                let (_c, waited) = gate.enter(|| 2);
                assert!(waited);
                entered.store(true, Ordering::SeqCst);
            });
            std::thread::sleep(Duration::from_millis(150));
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
        std::thread::scope(|s| {
            let waiter = s.spawn(|| gate.enter(|| slots.load(Ordering::SeqCst)).1);
            std::thread::sleep(Duration::from_millis(50));
            slots.store(2, Ordering::SeqCst);
            assert!(waiter.join().unwrap());
        });
        drop(first);
        assert_eq!(gate.busy(), 0);
    }
}
