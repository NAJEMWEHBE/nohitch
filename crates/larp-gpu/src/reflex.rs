//! Reflex (NVIDIA's low latency mode): the driver holds the title's update
//! thread at the start of a game tick until the card can take the frame that
//! tick makes, so the frame's input is read as late as it can be and no
//! frame waits in the queue behind another.
//!
//! The driver needs two things from an application: a call in which it may
//! sleep, just before a frame's simulation reads its input, and markers that
//! say where a frame's simulation, its submission and its present begin and
//! end, each with the frame's number. The title has neither (a console has
//! no such driver), so the layer gives both from what it knows of the
//! title's frame:
//!
//! - The sleep and the simulation's markers stand around the title's
//!   in-game tick (`larp_game::hooks::Hooks::ingame_tick`), on its update
//!   thread: the tick runs the job graph that reads the pads, updates the
//!   game, then waits for the render thread and builds the frame's draws.
//! - The submission begins where the title's submit thread begins a frame
//!   (the origin event, [`crate::frame`]) and ends at its present; the
//!   present's markers stand around the layer's present of it. With frame
//!   generation that is where the frame is handed over: the driver puts the
//!   number on the swap chain's next present, whichever picture that shows.
//!
//! A frame's number is given at its tick and has to stand on its present,
//! which another thread makes a tick or two later. It goes there with the
//! frame, by the three places where the title hands a frame on:
//!
//! - The update thread flips the frame heaps once in the tick, when the
//!   render thread has finished the frame before and before it is let into
//!   this one ([`frame_built`]): the tick's number waits there for the
//!   render thread. A number still waiting from an earlier flip is of a
//!   frame the render thread never began.
//! - The render thread begins a frame by posting its token item to the
//!   submit thread ([`frame_posted`], `Hooks::post_frame_token`): the
//!   number joins a queue in the items' order, or with no number waiting
//!   (a frame no tick built: the loading screen) a new one does.
//! - The submit thread runs that item as the origin event and takes the
//!   queue's oldest number; the present that follows carries it.
//!
//! A tick that builds no frame (a change of the game's state) marks a
//! simulation whose number no present takes.
//!
//! The calls are NVAPI's (`nvapi64.dll`): the driver's own on Windows, and
//! under Proton dxvk-nvapi's, which hands them to vkd3d-proton's low latency
//! device (`VK_NV_low_latency2`). dxvk-nvapi numbers the frames anew in the
//! order it first sees each; vkd3d-proton takes the number 0 as none,
//! expects the presents' numbers to rise, and gives each submission the
//! lowest number of a simulation start above the last present's end. Numbers
//! from one counter, first marked at their ticks and presented in the ticks'
//! order, meet all of it; where frames of ticks and frames of none mix (into
//! and out of the loading screen) a present can come out of order, and
//! vkd3d-proton then leaves it without a number.
//!
//! The mode is asked for ([`set`]: off, on, or on with boost, which also
//! holds the card at its highest clock whatever the load) by the layer's
//! settings, at the start and from its menu while the title runs. What is
//! asked for is given to the driver by the title's thread that next comes
//! to a tick, an origin event or a present, so these calls are first made
//! where the host device is sure to be there. Under Proton NVAPI is not
//! loaded at all while the mode stays off; on Windows the driver profile
//! has loaded it before the device (`crate::nvprofile`).

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use windows::core::Interface;

/// NVAPI's functions, by their numbers for `nvapi_QueryInterface`.
const INITIALIZE: u32 = 0x0150_E828;
const SET_SLEEP_MODE: u32 = 0xAC1C_A9E0;
const SLEEP: u32 = 0x852C_D1D2;
const SET_LATENCY_MARKER: u32 = 0xD998_4C05;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    /// The shortest frame the driver's sleep allows, 0 for no limit.
    minimum_interval_us: u32,
    use_markers: u8,
    use_min_queue_time: u8,
    reserved: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    reserved0: u64,
    reserved: [u8; 56],
}

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);

/// A structure's version word: its size, and version 1 above it.
pub(crate) const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

/// `NV_LATENCY_MARKER_TYPE`.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Kind {
    SimulationStart = 0,
    SimulationEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
}

struct Api {
    /// The host device (it lives as long as the process), as NVAPI takes it.
    device: usize,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
}

/// What the driver's low latency mode is asked to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    On = 1,
    /// On, and the card held at its highest clock.
    Boost = 2,
}

/// NVAPI's calls, or why there are none; looked for when the mode is first
/// asked to be on.
static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// The mode asked for, the one last given to the driver (`NONE` before the
/// first), whether DLSS-G currently requires Reflex active, and whether the
/// driver has the mode on.
static WANTED: AtomicU8 = AtomicU8::new(Mode::On as u8);
static GIVEN: AtomicU8 = AtomicU8::new(NONE);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static DLSSG_NEEDS_REFLEX: AtomicBool = AtomicBool::new(false);
static LOW_LATENCY_AVAILABLE: AtomicU8 = AtomicU8::new(NONE);
const NONE: u8 = u8::MAX;

/// Called by [`crate::dlssfg`] when DLSS-G starts or stops: while DLSS-G is
/// active on Streamline, NVIDIA requires Reflex to be on (at least `Mode::On`;
/// `Mode::Boost` stays `Mode::Boost`).
pub(crate) fn set_dlssg_active(on: bool) {
    let was = DLSSG_NEEDS_REFLEX.swap(on, Relaxed);
    if !crate::streamline::active() {
        return;
    }
    let effective = effective_streamline_mode(WANTED.load(Relaxed), on);
    if was != on || GIVEN.load(Relaxed) != effective {
        give(effective);
    }
}

/// Re-sends the active Reflex mode to Streamline (e.g. if `DLSSGStatus`
/// reported `eFailReflexNotDetectedAtRuntime`).
pub(crate) fn refresh_streamline_mode() {
    if !crate::streamline::active() {
        return;
    }
    let effective = effective_streamline_mode(WANTED.load(Relaxed), DLSSG_NEEDS_REFLEX.load(Relaxed));
    GIVEN.store(NONE, Relaxed);
    give(effective);
}

/// Name of the Reflex mode actually active right now, for log lines.
pub(crate) fn active_mode_name() -> &'static str {
    if !ACTIVE.load(Relaxed) {
        return "Off";
    }
    match GIVEN.load(Relaxed) {
        1 => "On",
        2 => "Boost",
        _ => "Off",
    }
}

/// Last `slReflexGetState::lowLatencyAvailable` reported by Streamline, if queried.
pub(crate) fn low_latency_available() -> Option<bool> {
    match LOW_LATENCY_AVAILABLE.load(Relaxed) {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// Asks for `mode`, from any thread at any time.
pub fn set(mode: Mode) {
    WANTED.store(mode as u8, Relaxed);
}

/// For the settings menu: how the mode stands now.
pub fn status() -> String {
    let wanted = WANTED.load(Relaxed);
    let expected = if crate::streamline::active() {
        effective_streamline_mode(wanted, DLSSG_NEEDS_REFLEX.load(Relaxed))
    } else {
        wanted
    };
    if let Some(said) = pending_or_forced(wanted, GIVEN.load(Relaxed), expected) {
        return said;
    }
    match API.get() {
        Some(Err(why)) if wanted != Mode::Off as u8 => format!("Not there: {why}."),
        _ if wanted != Mode::Off as u8 && !ACTIVE.load(Relaxed) => "The driver refused the mode.".to_owned(),
        _ => String::new(),
    }
}

/// Where the calls go: Streamline's where it is set up
/// (`crate::streamline`: DLSS frame generation needs Reflex to go through
/// it), else NVAPI's.
#[derive(Clone, Copy)]
enum Backend {
    Nvapi(&'static Api),
    Streamline,
}

/// The calls while the mode is on. A change of what is asked for is given
/// to the driver first.
fn api() -> Option<Backend> {
    let wanted = WANTED.load(Relaxed);
    let target = if crate::streamline::active() {
        effective_streamline_mode(wanted, DLSSG_NEEDS_REFLEX.load(Relaxed))
    } else {
        wanted
    };
    if GIVEN.load(Relaxed) != target {
        give(target);
    }
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    if crate::streamline::active() {
        return Some(Backend::Streamline);
    }
    API.get()?.as_ref().ok().map(Backend::Nvapi)
}

/// The frame the present being made carries (0: none), for its constants
/// (`crate::dlssfg`, with Streamline).
static PRESENTING: AtomicU64 = AtomicU64::new(0);

pub(crate) fn presenting_frame() -> u64 {
    PRESENTING.load(Relaxed)
}

/// Gives the mode asked for to the driver: one thread at a time.
#[cold]
fn give(wanted: u8) {
    static GIVING: Mutex<()> = Mutex::new(());
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if GIVEN.load(Relaxed) == wanted {
        return;
    }
    let on = wanted != Mode::Off as u8;
    if crate::streamline::active() {
        // Through Streamline, whose markers DLSS-G needs whatever the mode:
        // they are given with the mode off too. While DLSS-G is active,
        // `effective_streamline_mode` promotes `Off` to `On`.
        let effective = effective_streamline_mode(WANTED.load(Relaxed), DLSSG_NEEDS_REFLEX.load(Relaxed));
        if GIVEN.load(Relaxed) == effective {
            return;
        }
        let given = crate::streamline::reflex_mode(u32::from(effective));
        let ll_avail = crate::streamline::reflex_low_latency_available();
        if let Some(avail) = ll_avail {
            LOW_LATENCY_AVAILABLE.store(u8::from(avail), Relaxed);
        }
        let requested_mode = [Mode::Off, Mode::On, Mode::Boost][usize::from(WANTED.load(Relaxed).min(2))];
        let active_mode = [Mode::Off, Mode::On, Mode::Boost][usize::from(effective.min(2))];
        let forced_for_dlssg = effective != WANTED.load(Relaxed);
        if given {
            tracing::info!(
                mode = ?active_mode,
                requested = ?requested_mode,
                forced_for_dlssg,
                low_latency_available = ?ll_avail,
                "Reflex: through Streamline; the update thread sleeps before each game tick as it says"
            );
        } else {
            tracing::warn!(
                mode = ?active_mode,
                low_latency_available = ?ll_avail,
                "Reflex: Streamline refused the mode; no sleep and no markers"
            );
        }
        ACTIVE.store(given, Relaxed);
        GIVEN.store(effective, Relaxed);
        return;
    }
    // Off with NVAPI never loaded: nothing to tell the driver.
    let api = if on { Some(API.get_or_init(load)) } else { API.get() };
    let active = match api {
        None => false,
        Some(Err(why)) => {
            if on {
                tracing::info!("Reflex: not available: {why}");
            }
            false
        }
        Some(Ok(api)) => {
            let boost = wanted == Mode::Boost as u8;
            let mut mode = SleepMode {
                version: version::<SleepMode>(),
                low_latency: u8::from(on),
                boost: u8::from(boost),
                minimum_interval_us: 0,
                use_markers: 1,
                use_min_queue_time: 0,
                reserved: [0; 30],
            };
            // SAFETY: the host device and a structure of the version it
            // names. The mode is the device's: a swap chain made later
            // takes it.
            let status = unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) };
            if status != 0 {
                tracing::warn!(status, "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode (status -3: the driver has none)");
                false
            } else if on {
                tracing::info!(
                    boost,
                    "Reflex: low latency mode on; the update thread sleeps before each game tick for as long as the driver says"
                );
                true
            } else {
                tracing::info!("Reflex: low latency mode off");
                false
            }
        }
    };
    ACTIVE.store(active, Relaxed);
    GIVEN.store(wanted, Relaxed);
}

/// NVAPI's one export, which takes a function's number and returns the
/// function or null.
pub(crate) type Query = unsafe extern "C" fn(u32) -> *mut c_void;

/// NVAPI (`nvapi64.dll`), loaded and initialised: its export, for this
/// module's calls and the driver profile's (`crate::nvprofile`). `Err`
/// where the library or its driver is not there.
pub(crate) fn interface() -> Result<Query, String> {
    static QUERY: OnceLock<Result<Query, String>> = OnceLock::new();
    QUERY
        .get_or_init(|| {
            use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
            let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
            // SAFETY: a terminated name.
            let module = unsafe { LoadLibraryW(name.as_ptr()) };
            if module.is_null() {
                return Err("no nvapi64.dll: the card's driver is not NVIDIA's".into());
            }
            // SAFETY: a loaded module and a terminated name.
            let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
                .ok_or("nvapi64.dll has no nvapi_QueryInterface")?;
            // SAFETY: the export is of that signature.
            let query: Query = unsafe { std::mem::transmute(query) };
            // SAFETY: as above.
            let initialize = unsafe { query(INITIALIZE) };
            if initialize.is_null() {
                return Err("NVAPI has no NvAPI_Initialize".into());
            }
            // SAFETY: NVAPI's initialisation, which takes nothing.
            let status = unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(initialize)() };
            if status != 0 {
                return Err(format!("NvAPI_Initialize: status {status}"));
            }
            Ok(query)
        })
        .clone()
}

fn load() -> Result<Api, String> {
    let host = crate::host::host().ok_or("no host device")?;
    let query = interface()?;
    let find = |id: u32, name: &str| {
        // SAFETY: NVAPI's export ([`Query`]).
        let f = unsafe { query(id) };
        if f.is_null() { Err(format!("NVAPI has no {name}")) } else { Ok(f) }
    };
    // SAFETY: each is NVAPI's function of that number, with its signature
    // from NVAPI's header.
    let (set_sleep_mode, sleep, marker) = unsafe {
        (
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32>(find(
                SET_SLEEP_MODE,
                "NvAPI_D3D_SetSleepMode",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> i32>(find(SLEEP, "NvAPI_D3D_Sleep")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32>(find(
                SET_LATENCY_MARKER,
                "NvAPI_D3D_SetLatencyMarker",
            )?),
        )
    };
    Ok(Api { device: host.device.as_raw() as usize, set_sleep_mode, sleep, marker })
}

/// How many contiguous fallback IDs a single reservation carves out strictly
/// below `next_tick`. Strictly larger than the maximum in-flight pipeline depth
/// (`POSTED + 3`) so draining stale frames after an unticked present never
/// advances `next_tick` again.
const FALLBACK_RESERVE: u64 = 16;

/// Sequences Reflex frame IDs across the update, render, and submit/present
/// threads so presented IDs stay strictly monotonic and never collide with
/// ticked IDs, while self-healing back to exact `SimulationStart ==
/// PresentStart` matching after any unticked or out-of-order present.
struct FrameSequencer {
    next_tick: u64,
    last_presented: u64,
    fallback_next: u64,
    fallback_end: u64,
}

impl FrameSequencer {
    const fn new() -> Self {
        Self { next_tick: 1, last_presented: 0, fallback_next: 1, fallback_end: 0 }
    }

    fn alloc_tick(&mut self) -> u64 {
        let id = self.next_tick;
        self.next_tick = self.next_tick.saturating_add(1);
        id
    }

    fn alloc_fallback(&mut self) -> u64 {
        if self.fallback_next <= self.fallback_end && self.fallback_next > self.last_presented {
            let id = self.fallback_next;
            self.fallback_next = self.fallback_next.saturating_add(1);
            return id;
        }
        let start = self.next_tick.max(self.last_presented.saturating_add(1));
        self.next_tick = start.saturating_add(FALLBACK_RESERVE);
        self.fallback_next = start.saturating_add(1);
        self.fallback_end = start.saturating_add(FALLBACK_RESERVE - 1);
        start
    }

    /// An ID for a frame the render or submit thread starts with no tick
    /// (`frame_posted`, `submit_begin`): its SubmitStart marker must not go
    /// backwards past a tick already issued.
    fn alloc_unticked(&mut self) -> u64 {
        // The next number in the tick sequence: above every tick issued, and
        // it leaves the present-side fallback block alone (a fresh block here
        // made later present-side fallbacks jump over in-flight ticks).
        // If this unticked post overtakes a tick that was already numbered
        // but not yet posted, the fallback block is carved only when that
        // stale tick presents, which can cost one extra missed tick (bounded
        // by the single fallback block; never latches).
        self.alloc_tick()
    }

    fn present(&mut self, candidate: Option<u64>) -> (u64, bool) {
        let (frame, matched) = match candidate {
            Some(c) if c > self.last_presented => (c, true),
            _ => (self.alloc_fallback(), false),
        };
        self.last_presented = frame;
        (frame, matched)
    }
}

fn sequencer() -> std::sync::MutexGuard<'static, FrameSequencer> {
    static SEQUENCER: Mutex<FrameSequencer> = Mutex::new(FrameSequencer::new());
    SEQUENCER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the present currently in flight (`PRESENTING`) matched a ticked frame.
static PRESENTING_TICKED: AtomicBool = AtomicBool::new(false);

pub(crate) fn presenting_ticked() -> bool {
    PRESENTING_TICKED.load(Relaxed)
}

pub(crate) fn diag_counts() -> (u64, u64) {
    (OF_A_TICK.load(Relaxed), OF_THEIR_OWN.load(Relaxed))
}

/// The frame of the tick being run (only the update thread ticks), and the
/// last one whose heaps flipped.
static TICK: AtomicU64 = AtomicU64::new(0);
static FLIPPED: AtomicU64 = AtomicU64::new(0);

/// The frame the update thread has built and the render thread has not
/// begun, 0 for none.
static BUILT: AtomicU64 = AtomicU64::new(0);

/// A frame's number, and whether a tick gave it.
type Frame = (u64, bool);

/// Frames whose token item the render thread has posted and the submit
/// thread has not run, oldest first, and the frame the submit thread is in.
#[derive(Default)]
struct Submitting {
    posted: VecDeque<Frame>,
    current: Option<Frame>,
}

/// The render thread ends a frame only when the submit thread has made the
/// present before last (one present is in flight), so more posted frames
/// than this are of items that did not come to the origin event.
const POSTED: usize = 4;

fn submitting() -> std::sync::MutexGuard<'static, Submitting> {
    static SUBMITTING: OnceLock<Mutex<Submitting>> = OnceLock::new();
    SUBMITTING.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

/// Since the last line: sleeps, their microseconds and the longest; presents
/// that carried a tick's number and those that carried their own; built
/// frames the render thread did not begin and posted ones the submit thread
/// did not; calls NVAPI refused.
static SLEEPS: AtomicU64 = AtomicU64::new(0);
static SLEPT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static OF_A_TICK: AtomicU64 = AtomicU64::new(0);
static OF_THEIR_OWN: AtomicU64 = AtomicU64::new(0);
static NOT_BEGUN: AtomicU64 = AtomicU64::new(0);
static NOT_RUN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn mark(api: Backend, frame: u64, kind: Kind) {
    let given = match api {
        Backend::Streamline => crate::streamline::marker(kind as u32, frame),
        Backend::Nvapi(api) => {
            let mut marker = Marker { version: version::<Marker>(), frame, kind: kind as u32, reserved0: 0, reserved: [0; 56] };
            // SAFETY: the host device and a structure of the version it names.
            unsafe { (api.marker)(api.device as *mut c_void, &mut marker) == 0 }
        }
    };
    if !given {
        REFUSED.fetch_add(1, Relaxed);
    }
}

/// The title's update thread is about to run a game tick: the driver's
/// sleep, then the simulation of a new frame begins.
pub fn tick_begin() {
    let Some(api) = api() else { return };
    // Numbered first: Streamline's sleep is for the frame about to begin.
    let frame = sequencer().alloc_tick();
    {
        let _zone = larp_tracy::zone!("Reflex: the driver's sleep before the game tick");
        let before = Instant::now();
        let slept_ok = match api {
            Backend::Streamline => crate::streamline::reflex_sleep(frame),
            // SAFETY: the host device.
            Backend::Nvapi(api) => unsafe { (api.sleep)(api.device as *mut c_void) == 0 },
        };
        if !slept_ok {
            REFUSED.fetch_add(1, Relaxed);
        }
        let slept = before.elapsed().as_micros() as u64;
        SLEEPS.fetch_add(1, Relaxed);
        SLEPT_US.fetch_add(slept, Relaxed);
        LONGEST_US.fetch_max(slept, Relaxed);
    }
    TICK.store(frame, Relaxed);
    mark(api, frame, Kind::SimulationStart);
}

/// The game tick [`tick_begin`] opened has returned.
pub fn tick_end() {
    let frame = TICK.swap(0, Relaxed);
    if frame != 0
        && let Some(api) = api()
    {
        mark(api, frame, Kind::SimulationEnd);
    }
}

/// The update thread flips the frame heaps: the tick it is in has a frame
/// for the render thread. Outside a tick (the title's start and end) and at
/// a tick's second flip, nothing.
pub fn frame_built() {
    let frame = TICK.load(Relaxed);
    if frame != 0 && FLIPPED.swap(frame, Relaxed) != frame && BUILT.swap(frame, Relaxed) != 0 {
        NOT_BEGUN.fetch_add(1, Relaxed);
    }
}

/// The render thread posts a frame's token item, with the token the frame's
/// record has: 0 for a new frame, whose item the submit thread runs as the
/// origin event. A record that has its token is shown again with no origin
/// event; its present takes a number of its own.
pub fn frame_posted(token: u64) {
    let built = BUILT.swap(0, Relaxed);
    if token != 0 {
        NOT_BEGUN.fetch_add(u64::from(built != 0), Relaxed);
        return;
    }
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let frame = if built != 0 { (built, true) } else { (sequencer().alloc_unticked(), false) };
    let mut submitting = submitting();
    submitting.posted.push_back(frame);
    while submitting.posted.len() > POSTED {
        submitting.posted.pop_front();
        NOT_RUN.fetch_add(1, Relaxed);
    }
}

/// The title's submit thread begins a frame at the origin event: the oldest
/// posted one, or with none posted one of its own.
pub(crate) fn submit_begin() {
    let Some(api) = api() else { return };
    let frame = {
        let mut submitting = submitting();
        let frame = submitting.posted.pop_front().unwrap_or_else(|| (sequencer().alloc_unticked(), false));
        submitting.current = Some(frame);
        frame.0
    };
    mark(api, frame, Kind::SubmitStart);
}

/// The title presents: the frame its submission ends and its present
/// begins with, for [`present_end`]; 0 without the mode.
pub(crate) fn present_begin() -> u64 {
    let Some(api) = api() else { return 0 };
    let (candidate, ticked) = match submitting().current.take() {
        Some((frame, ticked)) => (Some(frame), ticked),
        None => (None, false),
    };
    let (frame, matched) = {
        let mut seq = sequencer();
        let prev_presented = seq.last_presented;
        let (frame, matched) = seq.present(candidate);
        if crate::dlssfg::diag_enabled() {
            static WAS_FALLBACK: AtomicBool = AtomicBool::new(false);
            if !(ticked && matched) {
                WAS_FALLBACK.store(true, Relaxed);
                tracing::info!(
                    candidate = ?candidate,
                    ticked,
                    prev_presented,
                    assigned = frame,
                    "DLSS-FG diag: reflex present used fallback frame ID"
                );
            } else if WAS_FALLBACK.swap(false, Relaxed) {
                tracing::info!(
                    frame,
                    prev_presented,
                    "DLSS-FG diag: reflex present resynced to ticked frame ID"
                );
            }
        }
        (frame, matched)
    };
    let is_ticked = ticked && matched;
    if is_ticked { &OF_A_TICK } else { &OF_THEIR_OWN }.fetch_add(1, Relaxed);
    PRESENTING_TICKED.store(is_ticked, Relaxed);
    mark(api, frame, Kind::SubmitEnd);
    mark(api, frame, Kind::PresentStart);
    PRESENTING.store(frame, Relaxed);
    frame
}

/// The present [`present_begin`] opened has been made.
pub(crate) fn present_end(frame: u64) {
    PRESENTING.store(0, Relaxed);
    PRESENTING_TICKED.store(false, Relaxed);
    if frame != 0
        && let Some(api) = api()
    {
        mark(api, frame, Kind::PresentEnd);
    }
}

/// The Reflex mode given to Streamline when `wanted` is asked and DLSS-G
/// is `dlssg_on`: NVIDIA DLSS-G requires Reflex on (at least `Mode::On`;
/// `Mode::Boost` is preserved).
pub(crate) const fn effective_streamline_mode(wanted: u8, dlssg_on: bool) -> u8 {
    if dlssg_on && wanted == Mode::Off as u8 {
        Mode::On as u8
    } else {
        wanted
    }
}

/// The menu's line while the mode given differs from the one `expected`
/// (not given yet), or while DLSS-G holds an asked-for Off at On.
fn pending_or_forced(wanted: u8, given: u8, expected: u8) -> Option<String> {
    if given != expected {
        Some("Given to the driver at the title's next frame.".to_owned())
    } else if expected != wanted {
        Some("On while DLSS frame generation runs (it needs Reflex).".to_owned())
    } else {
        None
    }
}

/// Ensures presented frame numbers are strictly monotonic even when ticked
/// and unticked frames mix (Streamline's present-side tracking breaks if a
/// presented frame index repeats or goes backwards).
#[cfg(test)]
pub(crate) fn monotonic_present_frame(candidate: u64, last_presented: u64, next_fresh: impl FnOnce() -> u64) -> u64 {
    if candidate > last_presented {
        candidate
    } else {
        next_fresh()
    }
}

/// The log's line of what was counted since the last, while the mode is on.
pub(crate) fn line() {
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let sleeps = SLEEPS.swap(0, Relaxed);
    let slept = SLEPT_US.swap(0, Relaxed);
    tracing::debug!(
        "Reflex since the last line: {} sleeps before a game tick, {:.1} ms on average, the longest {:.1} ms; presents with a tick's frame number {} and with one of their own {}; built frames the render thread did not begin {} and posted ones the submit thread did not {}; calls refused {}",
        sleeps,
        slept as f64 / 1e3 / sleeps.max(1) as f64,
        LONGEST_US.swap(0, Relaxed) as f64 / 1e3,
        OF_A_TICK.swap(0, Relaxed),
        OF_THEIR_OWN.swap(0, Relaxed),
        NOT_BEGUN.swap(0, Relaxed),
        NOT_RUN.swap(0, Relaxed),
        REFUSED.swap(0, Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dlssg_active_promotes_off_to_on_and_preserves_on_and_boost() {
        assert_eq!(effective_streamline_mode(Mode::Off as u8, false), Mode::Off as u8);
        assert_eq!(effective_streamline_mode(Mode::Off as u8, true), Mode::On as u8);
        assert_eq!(effective_streamline_mode(Mode::On as u8, true), Mode::On as u8);
        assert_eq!(effective_streamline_mode(Mode::Boost as u8, true), Mode::Boost as u8);
    }

    #[test]
    fn the_menu_says_reflex_is_held_on_for_dlss_g_instead_of_pending() {
        let (off, on) = (Mode::Off as u8, Mode::On as u8);
        // Off asked, DLSS-G forced On and it was given: not "pending".
        assert_eq!(pending_or_forced(off, on, on).as_deref(), Some("On while DLSS frame generation runs (it needs Reflex)."));
        // Off asked and given, nothing forced: nothing to say here.
        assert_eq!(pending_or_forced(off, off, off), None);
        // Not yet given: pending.
        assert_eq!(
            pending_or_forced(on, Mode::Off as u8, on).as_deref(),
            Some("Given to the driver at the title's next frame.")
        );
        assert_eq!(pending_or_forced(off, off, on).as_deref(), Some("Given to the driver at the title's next frame."));
    }

    #[test]
    fn present_frame_numbers_never_go_backwards_when_ticked_and_unticked_mix() {
        assert_eq!(monotonic_present_frame(105, 102, || 106), 105);
        assert_eq!(monotonic_present_frame(100, 102, || 103), 103);
        assert_eq!(monotonic_present_frame(102, 102, || 103), 103);
        assert_eq!(monotonic_present_frame(1, 0, || 2), 1);
    }

    #[test]
    fn pipelined_frames_recover_tick_matching_after_an_unticked_present() {
        for depth in [1usize, 2, 3] {
            let mut seq = FrameSequencer::new();
            let mut pipeline: VecDeque<u64> = VecDeque::new();
            let mut prev_presented = 0u64;

            // Warm up steady pipelined gameplay.
            for _ in 0..depth {
                pipeline.push_back(seq.alloc_tick());
            }
            for _ in 0..5 {
                let candidate = pipeline.pop_front().unwrap();
                let (frame, matched) = seq.present(Some(candidate));
                assert!(frame > prev_presented, "depth={depth}: monotonic");
                assert!(matched, "depth={depth}: steady state must match tick");
                prev_presented = frame;
                pipeline.push_back(seq.alloc_tick());
            }

            // One unticked present (e.g. re-present with token != 0 during brief no_inputs).
            let (unticked_frame, matched) = seq.present(None);
            assert!(unticked_frame > prev_presented, "depth={depth}: unticked monotonic");
            assert!(!matched);
            prev_presented = unticked_frame;

            // Subsequent pipelined gameplay must recover exact tick matching within `depth` frames
            // and never stay latched in SimulationStart != PresentStart desync.
            let mut recovered_at = None;
            for step in 0..20 {
                pipeline.push_back(seq.alloc_tick());
                let candidate = pipeline.pop_front().unwrap();
                let (frame, matched) = seq.present(Some(candidate));
                assert!(frame > prev_presented, "depth={depth} step={step}: monotonic");
                prev_presented = frame;
                if matched && recovered_at.is_none() {
                    recovered_at = Some(step);
                }
                if recovered_at.is_some() {
                    assert!(matched, "depth={depth} step={step}: stayed matched after recovery");
                }
            }
            assert!(
                recovered_at.is_some_and(|s| s <= depth),
                "depth={depth}: expected recovery within {depth} frames, got {recovered_at:?}"
            );
        }
    }

    #[test]
    fn unticked_submit_ids_never_go_below_a_tick_already_issued() {
        let mut seq = FrameSequencer::new();
        // An unticked present carves a fallback block and leaves part of it.
        let _ = seq.alloc_tick();
        let (_, matched) = seq.present(None);
        assert!(!matched);
        let mut last_submit = 0u64;
        for _ in 0..40 {
            // A tick is issued, then the render or submit thread starts a frame of its own.
            let tick = seq.alloc_tick();
            let unticked = seq.alloc_unticked();
            assert!(unticked > tick, "unticked submit ID {unticked} went below tick {tick}");
            assert!(unticked > last_submit, "unticked submit IDs went backwards: {last_submit} then {unticked}");
            last_submit = unticked;
            let _ = seq.present(Some(unticked));
        }
    }

    /// Pipeline depth `depth`, one present with no frame at frame 10, every
    /// `k`-th posted frame unticked: the longest run of ticked presents that
    /// miss their tick.
    fn longest_ticked_miss_run(depth: usize, k: usize) -> usize {
        let mut seq = FrameSequencer::new();
        let mut q: VecDeque<(u64, bool)> = VecDeque::new();
        let (mut run, mut longest) = (0usize, 0usize);
        for frame in 0..400usize {
            if frame > 10 && frame % k == 0 {
                q.push_back((seq.alloc_unticked(), false));
            } else {
                q.push_back((seq.alloc_tick(), true));
            }
            while q.len() > depth {
                let (c, ticked) = q.pop_front().unwrap();
                let (_, matched) = seq.present(Some(c));
                if ticked {
                    if matched {
                        run = 0;
                    } else {
                        run += 1;
                        longest = longest.max(run);
                    }
                }
            }
            if frame == 10 {
                let _ = seq.present(None);
            }
        }
        longest
    }

    #[test]
    fn unticked_posts_never_latch_ticked_presents_into_misses() {
        for depth in [1usize, 2, 3] {
            for k in [2usize, 3, 4, 5, 8, 16, 50] {
                let longest = longest_ticked_miss_run(depth, k);
                assert!(longest <= depth, "depth {depth}, every {k}th post unticked: {longest} ticked presents in a row missed");
            }
        }
    }

    #[test]
    fn pipelined_frames_recover_after_unticked_frame_posted_while_tick_in_flight() {
        let mut seq = FrameSequencer::new();
        let mut posted: VecDeque<(u64, bool)> = VecDeque::new();

        // Update thread starts tick T1, render thread posts an unticked frame before T1 flips,
        // then T1 flips and posts behind the unticked frame.
        let t1 = seq.alloc_tick();
        let unticked = seq.alloc_unticked();
        assert!(unticked > t1, "unticked submit ID {unticked} went below in-flight tick {t1}");
        posted.push_back((unticked, false));
        posted.push_back((t1, true));

        let (p0, matched0) = seq.present(Some(posted.pop_front().unwrap().0));
        assert!(matched0);
        assert_eq!(p0, unticked);
        let mut prev = p0;

        // Resume steady gameplay with 2-frame pipeline: T1 is stale behind `unticked`
        // and the next tick numbered before T1's fallback also drains through that
        // same fallback block, then every later ticked frame matches and stays matched.
        let mut matched_after_drain = 0usize;
        let mut recovered_at = None;
        for step in 0..10 {
            let t = seq.alloc_tick();
            posted.push_back((t, true));
            let (cand, ticked) = posted.pop_front().unwrap();
            let (frame, matched) = seq.present(Some(cand));
            assert!(frame > prev, "step={step}: presented IDs must stay strictly monotonic");
            prev = frame;
            if ticked && matched {
                assert_eq!(frame, cand, "step={step}: matched present must keep its ticked ID");
                matched_after_drain += 1;
                if recovered_at.is_none() {
                    recovered_at = Some(step);
                }
            } else if recovered_at.is_some() {
                panic!("step={step}: lost tick match after resync (cand={cand}, frame={frame})");
            }
        }
        assert!(recovered_at.is_some_and(|s| s <= 2), "expected resync within 2 steps, got {recovered_at:?}");
        assert!(matched_after_drain >= 8, "expected rapid resync, only {matched_after_drain}/10 matched");
    }

    #[test]
    fn long_unticked_menu_stretch_stays_monotonic_unique_and_resyncs_on_gameplay() {
        use std::collections::HashSet;

        let mut seq = FrameSequencer::new();
        let mut seen_ticks = HashSet::new();
        let mut seen_fallbacks = HashSet::new();
        let mut prev_presented = 0u64;

        // Two in-flight ticks before menu opens.
        let mut pipeline = VecDeque::new();
        for _ in 0..2 {
            let t = seq.alloc_tick();
            assert!(seen_ticks.insert(t));
            pipeline.push_back(t);
        }

        // 200 unticked menu presents (interleaved with occasional ticks that get dropped).
        for i in 0..200 {
            if i % 10 == 0 {
                let t = seq.alloc_tick();
                assert!(seen_ticks.insert(t));
                assert!(!seen_fallbacks.contains(&t), "tick collided with fallback {t}");
            }
            let (frame, matched) = seq.present(None);
            assert!(!matched);
            assert!(frame > prev_presented);
            assert!(!seen_ticks.contains(&frame), "fallback collided with tick {frame}");
            seen_fallbacks.insert(frame);
            prev_presented = frame;
        }

        // Gameplay resumes with depth-2 pipeline: must recover exact tick matching within 2 frames.
        let mut recovered = false;
        for step in 0..10 {
            let t = seq.alloc_tick();
            assert!(seen_ticks.insert(t));
            assert!(!seen_fallbacks.contains(&t), "tick collided with fallback {t}");
            pipeline.push_back(t);
            let cand = pipeline.pop_front().unwrap();
            let (frame, matched) = seq.present(Some(cand));
            assert!(frame > prev_presented);
            prev_presented = frame;
            if step >= 2 {
                assert!(matched, "step {step} should match tick {cand}, got {frame}");
                recovered = true;
            }
        }
        assert!(recovered);
    }
}
