//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `LARP_CORES` says what is done:
//! - `fast` (also `split`), the default: the threads that run the title are
//!   bound to the host's better cores ([`better`]). On hybrid CPUs with at
//!   least [`MIN_SPLIT_SECONDARY_CORES`] secondary logical processors, the
//!   layer's background service threads (`larp_gpu::on_background_frame_thread`:
//!   `larp-relay`, `larp-land`, `larp-late-wait`, `larp-value-wait`) are bound
//!   to the remaining secondary cores (`allowed & !better`) while
//!   latency-critical layer frame threads (`larp_gpu::on_frame_thread`:
//!   `larp-frame-pacer`, `larp-wide-*`, `larp-textures`, async submit) keep
//!   the full allowed process mask so they are never trapped on lower-IPC
//!   cores. When fewer than [`MIN_SPLIT_SECONDARY_CORES`] secondary processors
//!   are available, background and frame threads stay on the better cores
//!   instead of splitting onto an undersized secondary set. The title's masks
//!   are not passed on: the host's scheduler spreads each group over its
//!   assigned cores. Every other thread runs on all the processors the process
//!   was started with, so that compiles and writes do not take processors from
//!   the title's threads while the others idle: the layer's pipeline workers,
//!   its writers and watchers, the emulated console units (storage, XMA), and
//!   the host libraries' threads (the host D3D12's, the card driver's, the
//!   host's thread pool). The process itself is not bound: a thread's mask
//!   must lie inside its process's. A new thread starts with its process's
//!   mask, not its creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's latency-critical frame threads (`larp_gpu::on_frame_thread`)
//!     and background service threads (`larp_gpu::on_background_frame_thread`)
//!     as each starts.
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores are all alike to the process binds nothing.
//! - `fast-shared`: like `fast`, except the layer's frame threads share the
//!   host's better cores alongside the title's threads (the previous behavior,
//!   kept for A/B comparison).
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where the
/// sizes of those caches differ (a processor with the stacked cache on one
/// half of its cores), else all of that class. `None` where the host does
/// not describe its cores or has several processor groups.
fn better() -> Option<u64> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    let cores = classed_cores().ok()?;
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    // (size, the processors under it) of each third-level cache over them.
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .filter(|cache| cache.1 & fast != 0)
        .collect();
    let largest = caches.iter().map(|cache| cache.0).max();
    let under = caches.iter().filter(|cache| Some(cache.0) == largest).fold(0, |all, cache| all | cache.1);
    Some(if under & fast != 0 { under & fast } else { fast })
}

/// Minimum secondary logical processors required before pinning the 4
/// background layer service threads (`larp-relay`, `larp-land`,
/// `larp-late-wait`, `larp-value-wait`) onto a secondary-only mask.
const MIN_SPLIT_SECONDARY_CORES: u32 = 4;

/// Minimum fast logical processors required before binding title threads to
/// the better-core subset (avoids pinning title, layer, and frame threads onto
/// a single logical processor under tight process affinity).
const MIN_TITLE_CORES: u32 = 2;

/// Processor masks for title threads, background layer service threads, and
/// latency-critical layer frame threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlacementMasks {
    title: usize,
    layer: usize,
    frame: usize,
}

impl PlacementMasks {
    /// Mask used for latency-critical layer frame threads (`frame_thread`).
    fn frame_mask(self) -> usize {
        self.frame
    }

    /// Whether background layer service threads are split onto secondary cores.
    fn is_split(self) -> bool {
        self.layer != self.title
    }
}

/// Counts logical CPUs outside the title's bound core mask for background
/// pipeline tail workers.
///
/// In split mode (`Mode::Fast` with `>= MIN_SPLIT_SECONDARY_CORES` secondary
/// CPUs), the background layer service threads pinned to `masks.layer` mostly
/// wait on fences and events, so excluding `masks.layer` would report `0` and
/// starve the tail floor on hybrid CPUs. `inworld_tail_floor` halves this
/// count and caps it at 4 workers. In `fast-shared` and below-floor modes,
/// `masks.layer == masks.title`, so the count is unchanged.
fn free_tail_cores(allowed: u64, masks: PlacementMasks) -> usize {
    (allowed & !(masks.title as u64)).count_ones() as usize
}

/// What `LARP_CORES` asks for (the module's text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Fast,
    FastShared,
    Title,
    Free,
}

/// Parses `LARP_CORES`, defaulting to [`Mode::Fast`] when unset or unknown.
fn parse_mode(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("title") => Mode::Title,
        Some("free") => Mode::Free,
        Some("fast-shared") => Mode::FastShared,
        Some("fast") | Some("split") | None => Mode::Fast,
        Some(_) => Mode::Fast,
    }
}

/// Chooses thread-affinity masks for title threads and layer frame threads
/// from `mode`, the host's better-core mask `better`, and the process's
/// allowed processor mask `allowed`.
///
/// Returns `None` when `mode` does not bind threads, when the process's
/// allowed cores are all alike (`better & allowed` equals `allowed`), or when
/// `better & allowed` has fewer than [`MIN_TITLE_CORES`] logical processors.
fn choose_masks(mode: Mode, better: u64, allowed: u64) -> Option<PlacementMasks> {
    if !matches!(mode, Mode::Fast | Mode::FastShared) {
        return None;
    }
    // (Inside what the process was started with.)
    let title_mask = better & allowed;
    if title_mask.count_ones() < MIN_TITLE_CORES || title_mask == allowed {
        return None;
    }
    let secondary_mask = allowed & !title_mask;
    let (layer_mask, frame_mask) = match mode {
        Mode::Fast if secondary_mask.count_ones() >= MIN_SPLIT_SECONDARY_CORES => {
            (secondary_mask, allowed)
        }
        Mode::Fast | Mode::FastShared => (title_mask, title_mask),
        Mode::Title | Mode::Free => return None,
    };
    Some(PlacementMasks {
        title: title_mask as usize,
        layer: layer_mask as usize,
        frame: frame_mask as usize,
    })
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("LARP_CORES").ok();
        let mode = parse_mode(raw.as_deref());
        if let Some(other) = raw.as_deref().map(str::trim)
            && !matches!(other, "fast" | "split" | "fast-shared" | "title" | "free")
        {
            tracing::warn!(
                "thread placement: LARP_CORES={other} is none of fast, split, fast-shared, title and free; fast is used"
            );
        }
        if mode == Mode::Free {
            tracing::info!("thread placement: LARP_CORES=free; nothing is bound");
        }
        mode
    })
}

/// Reads the mode and, in [`Mode::Fast`] or [`Mode::FastShared`], which
/// processors threads are bound to, and has the layer's frame threads bound
/// as they start. Called once, before any title code runs.
pub fn start() {
    if bound_to().is_some() {
        larp_gpu::on_frame_thread(frame_thread);
        larp_gpu::on_background_frame_thread(background_frame_thread);
        #[cfg(feature = "diagnostics")]
        larp_gpu::on_report(report);
    }
}

/// The processors the title's threads, background layer service threads, and
/// latency-critical layer frame threads are bound to (the module's text): in
/// [`Mode::Fast`] with at least [`MIN_SPLIT_SECONDARY_CORES`] secondary
/// processors, the host's better cores for title threads, the remaining
/// secondary cores for background service threads, and all allowed processors
/// for latency-critical frame threads; in [`Mode::FastShared`] (or when fewer
/// secondary processors exist), the host's better cores for all three;
/// otherwise none, and nothing is bound.
fn bound_to() -> Option<PlacementMasks> {
    static BOUND: OnceLock<Option<PlacementMasks>> = OnceLock::new();
    *BOUND.get_or_init(|| {
        let m = mode();
        if matches!(m, Mode::Fast | Mode::FastShared) {
            chosen(m)
        } else {
            None
        }
    })
}

fn chosen(mode: Mode) -> Option<PlacementMasks> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    let Some(better) = better() else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    let Some(masks) = choose_masks(mode, better, allowed as u64) else {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process or fewer than {MIN_TITLE_CORES} fast \
             processors are allowed; nothing is bound"
        );
        return None;
    };
    match mode {
        Mode::Fast if masks.is_split() => tracing::info!(
            title = listed(masks.title as u64),
            layer = listed(masks.layer as u64),
            frame = listed(masks.frame_mask() as u64),
            free = listed(allowed as u64),
            "thread placement: title threads are bound to the host's better cores, background layer service threads \
             to the remaining secondary cores, and latency-critical frame threads to all of the process's processors \
             as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
             libraries' threads) runs on all of the process's processors"
        ),
        Mode::Fast => tracing::info!(
            title = listed(masks.title as u64),
            layer = listed(masks.layer as u64),
            frame = listed(masks.frame_mask() as u64),
            free = listed(allowed as u64),
            "thread placement: fewer than {MIN_SPLIT_SECONDARY_CORES} secondary processors available; title and \
             layer frame threads share the host's better cores as each starts; every other thread (pipeline compiles, \
             the layer's writers, storage and XMA, the host libraries' threads) runs on all of the process's processors"
        ),
        Mode::FastShared => tracing::info!(
            title = listed(masks.title as u64),
            layer = listed(masks.layer as u64),
            frame = listed(masks.frame_mask() as u64),
            free = listed(allowed as u64),
            "thread placement: LARP_CORES=fast-shared; title threads and layer frame threads share the host's better \
             cores as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the \
             host libraries' threads) runs on all of the process's processors"
        ),
        Mode::Title | Mode::Free => {}
    }
    let free_cores = free_tail_cores(allowed as u64, masks);
    larp_gpu::pipeline::set_free_tail_cores(free_cores);
    Some(masks)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Frame,
    Background,
}

/// Threads bound so far: title, latency-critical layer frame, background layer
/// service; and binds the host refused.
static BOUND_THREADS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Binds `thread` to [`bound_to`]'s processors for `side`, if any.
fn bind(thread: *mut c_void, side: Side) {
    let Some(masks) = bound_to() else { return };
    let mask = match side {
        Side::Title => masks.title,
        Side::Frame => masks.frame_mask(),
        Side::Background => masks.layer,
    };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[3].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text). Called first by such a thread.
pub fn title_thread() {
    bind(current_thread(), Side::Title);
}

/// [`title_thread`] for a latency-critical frame thread of the layer's
/// (`larp_gpu::on_frame_thread`).
fn frame_thread() {
    bind(current_thread(), Side::Frame);
}

/// [`title_thread`] for a background service thread of the layer's
/// (`larp_gpu::on_background_frame_thread`).
fn background_frame_thread() {
    bind(current_thread(), Side::Background);
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 4]> = Mutex::new([0; 4]);
    let now: [u64; 4] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    let (title_cores, frame_cores, layer_cores) = bound_to()
        .map(|m| (listed(m.title as u64), listed(m.frame_mask() as u64), listed(m.layer as u64)))
        .unwrap_or_else(|| ("none".to_owned(), "none".to_owned(), "none".to_owned()));
    tracing::debug!(
        title = %title_cores,
        frame = %frame_cores,
        layer = %layer_cores,
        "thread placement: bound so far: {} title threads (cores {}), {} latency-critical frame threads (cores {}), \
         {} background layer threads (cores {}); {} binds refused",
        now[0],
        title_cores,
        now[1],
        frame_cores,
        now[2],
        layer_cores,
        now[3]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    if bound_to().is_none() {
        return create(attributes, stack, start, parameter, flags, id);
    }
    let thread = create(attributes, stack, start, parameter, flags | CREATE_SUSPENDED, id);
    if thread.is_null() {
        return thread;
    }
    bind(thread, Side::Title);
    if flags & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

/// A title image's mask for a thread: in [`Mode::Fast`], [`Mode::FastShared`],
/// and [`Mode::Free`] not passed on (the module's text; the answer is the mask
/// the thread is taken to have: the title's core mask, or the process's own
/// when nothing is bound); in [`Mode::Title`] the host's call as it is.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: std::sync::Once = std::sync::Once::new();
    let kept = match mask_answer(mode(), bound_to().map(|m| m.title)) {
        MaskAnswer::Host => {
            return host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(thread, mask);
        }
        MaskAnswer::Bound(bound) => bound,
        MaskAnswer::Kept => process_mask(),
    };
    SAID.call_once(|| {
        tracing::debug!(
            asked = listed(mask as u64),
            "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
        )
    });
    kept
}

/// What [`SetThreadAffinityMask`] does with a title's mask.
enum MaskAnswer {
    /// The host's call, as it is (`title`).
    Host,
    /// Not passed on; the thread is bound to these processors (`fast`, `fast-shared`).
    Bound(usize),
    /// Not passed on; the thread keeps the process's processors.
    Kept,
}

fn mask_answer(mode: Mode, bound: Option<usize>) -> MaskAnswer {
    match (mode, bound) {
        (_, Some(bound)) => MaskAnswer::Bound(bound),
        (Mode::Title, None) => MaskAnswer::Host,
        (Mode::Fast | Mode::FastShared | Mode::Free, None) => MaskAnswer::Kept,
    }
}

/// The processors the process may run on (an unbound thread's), or all of
/// the first 64 if the host will not say.
fn process_mask() -> usize {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 || allowed == 0 {
        return usize::MAX;
    }
    allowed
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: vec![hle_export!(SetThreadGroupAffinity), hle_export!(SetThreadAffinityMask), hle_export!(CreateThread)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affinity_mask_passes_only_in_title_mode() {
        // fast / fast-shared with nothing bound (a host whose cores are all alike), and free:
        // the title's mask of one console processor is not passed on.
        assert!(matches!(mask_answer(Mode::Fast, None), MaskAnswer::Kept));
        assert!(matches!(mask_answer(Mode::FastShared, None), MaskAnswer::Kept));
        assert!(matches!(mask_answer(Mode::Free, None), MaskAnswer::Kept));
        assert!(matches!(mask_answer(Mode::Fast, Some(0b1100)), MaskAnswer::Bound(0b1100)));
        assert!(matches!(mask_answer(Mode::FastShared, Some(0b1100)), MaskAnswer::Bound(0b1100)));
        assert!(matches!(mask_answer(Mode::Title, None), MaskAnswer::Host));
    }

    #[test]
    fn choose_masks_splits_fast_and_secondary_cores_in_fast_mode() {
        let fast = 0x000Fu64; // 4 fast logical processors
        let allowed = 0x00FFu64; // 8 total logical processors (4 fast, 4 secondary)
        let masks = choose_masks(Mode::Fast, fast, allowed).expect("hybrid CPU should produce split masks");
        assert_eq!(masks.title, 0x000F);
        assert_eq!(masks.layer, 0x00F0);
        assert_eq!(masks.title & masks.layer, 0, "title and background layer masks must not overlap");
        assert_eq!((masks.title | masks.layer) as u64, allowed);

        // LARP_CORES=split maps to the same split placement.
        assert_eq!(choose_masks(parse_mode(Some("split")), fast, allowed), Some(masks));
    }

    #[test]
    fn choose_masks_keeps_latency_critical_frame_threads_off_secondary_only_mask() {
        let fast = 0x000Fu64;
        let allowed = 0x00FFu64;
        let split = choose_masks(Mode::Fast, fast, allowed).expect("split masks");
        assert_eq!(
            split.frame_mask(),
            allowed as usize,
            "latency-critical frame threads must get the full allowed mask, not secondary-only"
        );

        let shared = choose_masks(Mode::FastShared, fast, allowed).expect("fast-shared masks");
        assert_eq!(shared.frame_mask(), fast as usize);
    }

    #[test]
    fn choose_masks_does_not_split_below_minimum_secondary_core_floor() {
        // 12 fast logical processors + only 1 secondary logical processor (< 4 floor):
        // must not pin background layer threads onto a single secondary core.
        let masks = choose_masks(Mode::Fast, 0x0FFF, 0x1FFF).expect("should still bind title to fast cores");
        assert_eq!(masks.title, 0x0FFF);
        assert_eq!(
            masks.layer, 0x0FFF,
            "must not split onto secondary-only mask when fewer than 4 secondary cores exist"
        );
        assert_eq!(masks.frame_mask(), 0x0FFF);

        // 2 and 3 secondary logical processors also stay below the floor.
        for allowed in [0x003Fu64, 0x007Fu64] {
            let m = choose_masks(Mode::Fast, 0x000F, allowed).expect("title still bound to fast cores");
            assert_eq!(m.title, 0x000F);
            assert_eq!(m.layer, 0x000F);
            assert_eq!(m.frame_mask(), 0x000F);
        }

        // At the 4-secondary-core floor, splitting activates.
        let at_floor = choose_masks(Mode::Fast, 0x000F, 0x00FF).expect("4 secondary cores meets split floor");
        assert_eq!(at_floor.title, 0x000F);
        assert_eq!(at_floor.layer, 0x00F0);
    }

    #[test]
    fn free_tail_cores_excludes_only_title_cores() {
        let fast = 0x000Fu64;
        let allowed = 0x00FFu64;
        let split = choose_masks(Mode::Fast, fast, allowed).expect("split masks");
        assert_eq!(
            free_tail_cores(allowed, split),
            4,
            "split mode counts secondary cores outside title placement because pinned layer service threads mostly \
             wait on fences/events and inworld_tail_floor halves and caps the count"
        );

        let shared = choose_masks(Mode::FastShared, fast, allowed).expect("shared masks");
        assert_eq!(
            free_tail_cores(allowed, shared),
            4,
            "fast-shared leaves secondary cores free for background tail compiles"
        );

        let below_floor = choose_masks(Mode::Fast, 0x0FFF, 0x1FFF).expect("below-floor masks");
        assert_eq!(
            free_tail_cores(0x1FFF, below_floor),
            1,
            "unsplit secondary core below floor remains free for background tail compiles"
        );
    }

    #[test]
    fn free_tail_cores_counts_secondary_cores_in_split_mode() {
        let split_small = choose_masks(Mode::Fast, 0x000F, 0x00FF).expect("split masks for 4 fast + 4 secondary");
        assert_eq!(
            free_tail_cores(0x00FF, split_small),
            4,
            "split mode must count the 4 secondary logical CPUs outside title placement"
        );

        let split_wide =
            choose_masks(Mode::Fast, 0xFFFF, 0xFFFF_FFFF).expect("split masks for 16 fast + 16 secondary");
        assert_eq!(
            free_tail_cores(0xFFFF_FFFF, split_wide),
            16,
            "split mode must count the 16 secondary logical CPUs outside title placement"
        );
    }

    #[test]
    fn choose_masks_keeps_both_on_fast_cores_in_fast_shared_mode() {
        let fast = 0x000Fu64;
        let allowed = 0x00FFu64;
        let masks = choose_masks(parse_mode(Some("fast-shared")), fast, allowed)
            .expect("fast-shared should produce masks on hybrid CPU");
        assert_eq!(masks.title, 0x000F);
        assert_eq!(masks.layer, 0x000F);
        assert_eq!(masks.frame_mask(), 0x000F);
    }

    #[test]
    fn choose_masks_returns_none_on_uniform_cpu_or_non_fast_modes() {
        let all = 0x00FFu64;
        assert_eq!(choose_masks(Mode::Fast, all, all), None);
        assert_eq!(choose_masks(Mode::FastShared, all, all), None);
        assert_eq!(choose_masks(Mode::Fast, 0, all), None);
        assert_eq!(choose_masks(Mode::Fast, 0x0F00, 0x00FF), None);

        let fast = 0x000Fu64;
        let allowed = 0x00FFu64;
        assert_eq!(choose_masks(Mode::Free, fast, allowed), None);
        assert_eq!(choose_masks(Mode::Title, fast, allowed), None);
    }

    #[test]
    fn choose_masks_respects_restricted_process_affinity() {
        let fast = 0x00FFu64;
        // Process restricted to 4 fast processors (4-7) and 4 secondary processors (8-11).
        let allowed = 0x0FF0u64;
        let split = choose_masks(Mode::Fast, fast, allowed).expect("restricted hybrid split");
        assert_eq!(split.title, 0x00F0);
        assert_eq!(split.layer, 0x0F00);
        assert_eq!(split.frame_mask(), allowed as usize);

        let shared = choose_masks(Mode::FastShared, fast, allowed).expect("restricted fast-shared");
        assert_eq!(shared.title, 0x00F0);
        assert_eq!(shared.layer, 0x00F0);
        assert_eq!(shared.frame_mask(), 0x00F0);

        // Process restricted exclusively to fast cores -> all allowed cores are alike -> None.
        assert_eq!(choose_masks(Mode::Fast, fast, 0x000F), None);
    }

    #[test]
    fn choose_masks_returns_none_when_title_mask_has_fewer_than_two_lps() {
        // Single fast logical processor under Mode::Fast or Mode::FastShared must
        // stay unbound instead of pinning title/layer/frame threads to one LP.
        assert_eq!(choose_masks(Mode::Fast, 0x01, 0x0F), None);
        assert_eq!(choose_masks(Mode::Fast, 0x01, 0x1F), None);
        assert_eq!(choose_masks(Mode::FastShared, 0x01, 0x0F), None);
        assert_eq!(choose_masks(Mode::Fast, 0x08, 0xFF), None);

        // At 2 fast logical processors, binding is allowed (split when >= 4 secondary LPs).
        let split = choose_masks(Mode::Fast, 0x03, 0x3F).expect("2 fast + 4 secondary should bind and split");
        assert_eq!(split.title, 0x03);
        assert_eq!(split.layer, 0x3C);
        assert_eq!(split.frame_mask(), 0x3F);

        let unsplit = choose_masks(Mode::Fast, 0x03, 0x0F).expect("2 fast + 2 secondary should bind unsplit");
        assert_eq!(unsplit.title, 0x03);
        assert_eq!(unsplit.layer, 0x03);
        assert_eq!(unsplit.frame_mask(), 0x03);
    }

    #[test]
    fn parse_mode_handles_all_values_and_unknown_fallback() {
        assert_eq!(parse_mode(None), Mode::Fast);
        assert_eq!(parse_mode(Some("fast")), Mode::Fast);
        assert_eq!(parse_mode(Some(" fast ")), Mode::Fast);
        assert_eq!(parse_mode(Some("split")), Mode::Fast);
        assert_eq!(parse_mode(Some("fast-shared")), Mode::FastShared);
        assert_eq!(parse_mode(Some("title")), Mode::Title);
        assert_eq!(parse_mode(Some("free")), Mode::Free);
        assert_eq!(parse_mode(Some("bogus")), Mode::Fast);
    }
}
