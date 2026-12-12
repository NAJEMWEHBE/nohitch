//! The Controls tab's live "Press any button to test" strip (ADR 0007).
//!
//! The Deck may open pads only while three things hold: no Runtime is running, the Deck is
//! visible, and the strip is on screen. [`InputTestCore`] is that lifecycle as a plain state
//! machine over a [`TestBackend`] (SDL3, XInput, Raw Input) and a "Runtime is running"
//! answer the caller gives it, so the tests drive every branch with fakes and no pad.
//!
//! - **Runtime running** never comes from telemetry: the caller asks the launcher about the
//!   Deck's own child and takes a process snapshot for a Runtime started some other way. It
//!   is asked right before every open and at most every [`GUARD_PERIOD`] while open; when it
//!   turns true every pad closes at once and the strip pauses.
//! - **SDL3** is loaded once from beside the Runtime and kept loaded. One thread owns every
//!   SDL call; it sets `SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS=0` and the no-LED hints before
//!   SDL starts, and binds no rumble, LED, sensor or effect function at all.
//! - **Closing** (tab left, Deck hidden or blurred, before the Runtime spawns, the UI gone
//!   quiet for [`POLL_STALE`]) closes every pad and quits SDL's gamepad subsystem, and
//!   returns once that is done (waiting out an open still in flight; only an SDL that hangs
//!   for 15 s is given up on, so a launch is never blocked forever).
//! - **Without SDL3.dll** the strip reads XInput for live Xbox presses and the Raw Input
//!   probe for identity; a PlayStation pad then shows the `sdl_missing` hint.
//!
//! The UI pulls [`InputTestStatus`] with `poll_input_test` (the Deck's bridge is
//! invoke-only). Each press is `{family, input}`; `input` is the title's Xbox prompt name
//! (`A`, `LB`, `LS Up`, `D-Pad Left`, ...) so it matches the Controls Guide's rows.

use crate::input_probe::{InputDevices, InputPadInfo};
use serde::Serialize;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::path::PathBuf;
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How often the "Runtime is running" check runs while the strip is open.
pub const GUARD_PERIOD: Duration = Duration::from_secs(1);
/// The UI polls many times a second while the strip shows; this long without a poll means
/// the strip is gone (the page reloaded or hung), and the pads close.
pub const POLL_STALE: Duration = Duration::from_secs(3);
/// How long a read from SDL's thread may take before it counts as failed (opens and closes
/// have their own, longer waits: `SdlWaits`).
const SDL_REPLY_WAIT: Duration = Duration::from_secs(2);
/// Executable names a process snapshot treats as a running Runtime, besides the one the
/// Deck resolves (`launcher::resolve_runtime_exe`).
pub const RUNTIME_PROCESS_NAMES: [&str; 2] = ["nohitch-runtime.exe", "larp.exe"];
/// At most this many pads are opened.
const MAX_PADS: usize = 8;

/// One input that is down: the pad family (`playstation`, `xbox`) and the Xbox prompt name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputTestPress {
    pub family: String,
    pub input: String,
}

/// What `start_input_test`, `poll_input_test` and `stop_input_test` return.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputTestStatus {
    /// `stopped`, `live` or `paused_runtime_running`.
    pub state: String,
    /// How presses are read: `sdl3`, `raw_input+xinput`, or `none` when nothing reads.
    pub backend: String,
    /// SDL gamepad handles are open right now.
    pub pads_open: bool,
    /// Everything down now.
    pub held: Vec<InputTestPress>,
    /// What went down since the last poll.
    pub pressed: Vec<InputTestPress>,
    /// The pads the strip sees (family and plain name only).
    pub pads: Vec<InputPadInfo>,
    /// One hint line: `not_detected`, `remote_desktop`, `sdl_missing` or `runtime_running`.
    pub hint: Option<String>,
}

/// Where the strip reads pads from.
pub trait TestBackend: Send {
    /// `SDL3.dll` is loaded (loading it the first time; never unloaded).
    fn sdl_available(&mut self) -> bool;
    /// Starts SDL's gamepad subsystem and opens the pads there are.
    fn sdl_open(&mut self) -> Result<(), String>;
    /// The open SDL pads.
    fn sdl_pads(&mut self) -> Vec<InputPadInfo>;
    /// What is down on the open SDL pads (opening pads that came, closing those that went).
    fn sdl_held(&mut self) -> Vec<InputTestPress>;
    /// Closes every SDL pad and quits the gamepad subsystem; returns when that is done.
    fn sdl_close(&mut self);
    /// What is down on XInput's pads (no device is opened or locked).
    fn xinput_held(&mut self) -> Vec<InputTestPress>;
    /// The non-locking Raw Input + XInput device list.
    fn devices(&mut self) -> InputDevices;
}

impl<T: TestBackend + ?Sized> TestBackend for Box<T> {
    fn sdl_available(&mut self) -> bool {
        (**self).sdl_available()
    }
    fn sdl_open(&mut self) -> Result<(), String> {
        (**self).sdl_open()
    }
    fn sdl_pads(&mut self) -> Vec<InputPadInfo> {
        (**self).sdl_pads()
    }
    fn sdl_held(&mut self) -> Vec<InputTestPress> {
        (**self).sdl_held()
    }
    fn sdl_close(&mut self) {
        (**self).sdl_close()
    }
    fn xinput_held(&mut self) -> Vec<InputTestPress> {
        (**self).xinput_held()
    }
    fn devices(&mut self) -> InputDevices {
        (**self).devices()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Stopped,
    Live { sdl: bool },
    Paused,
}

/// The strip's lifecycle.
pub struct InputTestCore<B> {
    backend: B,
    phase: Phase,
    sdl_open: bool,
    prev_held: Vec<InputTestPress>,
    last_guard: Option<Instant>,
    last_poll: Option<Instant>,
    devices: Option<(InputDevices, Instant)>,
}

impl<B: TestBackend> InputTestCore<B> {
    pub fn new(backend: B) -> Self {
        InputTestCore {
            backend,
            phase: Phase::Stopped,
            sdl_open: false,
            prev_held: Vec::new(),
            last_guard: None,
            last_poll: None,
            devices: None,
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// SDL gamepad handles are open.
    pub fn pads_open(&self) -> bool {
        self.sdl_open
    }

    fn guard_due(&self, now: Instant) -> bool {
        self.last_guard.is_none_or(|at| now.saturating_duration_since(at) >= GUARD_PERIOD)
    }

    /// Closes every SDL pad and quits the gamepad subsystem, if open.
    fn close_pads(&mut self) {
        if self.sdl_open {
            self.backend.sdl_close();
            self.sdl_open = false;
        }
        self.prev_held.clear();
    }

    /// The strip shows (`start_input_test`): opens pads unless a Runtime runs, asked now.
    pub fn start(&mut self, now: Instant, runtime_running: impl FnOnce() -> bool) -> InputTestStatus {
        self.last_poll = Some(now);
        self.prev_held.clear();
        // Asked right before opening, never from an earlier answer.
        let running = runtime_running();
        self.last_guard = Some(now);
        if running {
            self.close_pads();
            self.phase = Phase::Paused;
            return self.status(Vec::new(), Vec::new(), now);
        }
        self.open_live(now)
    }

    /// Opens SDL when it loads and starts, else the XInput fallback, and reads once.
    fn open_live(&mut self, now: Instant) -> InputTestStatus {
        let sdl = if self.sdl_open {
            true
        } else if self.backend.sdl_available() {
            match self.backend.sdl_open() {
                Ok(()) => {
                    self.sdl_open = true;
                    true
                }
                Err(_) => {
                    // Whatever a half start left open is closed again.
                    self.backend.sdl_close();
                    false
                }
            }
        } else {
            false
        };
        self.phase = Phase::Live { sdl };
        self.read(now)
    }

    /// What is down now and what went down since the last read.
    fn read(&mut self, now: Instant) -> InputTestStatus {
        let Phase::Live { sdl } = self.phase else {
            return self.status(Vec::new(), Vec::new(), now);
        };
        let mut held = if sdl { self.backend.sdl_held() } else { self.backend.xinput_held() };
        dedup(&mut held);
        let pressed: Vec<InputTestPress> =
            held.iter().filter(|p| !self.prev_held.contains(p)).cloned().collect();
        self.prev_held = held.clone();
        self.status(held, pressed, now)
    }

    /// One read while the strip shows.
    pub fn poll(&mut self, now: Instant, runtime_running: impl FnOnce() -> bool) -> InputTestStatus {
        if self.phase == Phase::Stopped {
            return self.status(Vec::new(), Vec::new(), now);
        }
        self.last_poll = Some(now);
        if self.guard_due(now) {
            let running = runtime_running();
            self.last_guard = Some(now);
            match (self.phase, running) {
                (Phase::Live { .. }, true) => {
                    self.close_pads();
                    self.phase = Phase::Paused;
                }
                (Phase::Paused, false) => return self.open_live(now),
                _ => {}
            }
        }
        self.read(now)
    }

    /// The strip went away (`stop_input_test`, tab left): closes everything.
    pub fn stop(&mut self) -> InputTestStatus {
        self.close_pads();
        self.phase = Phase::Stopped;
        self.devices = None;
        InputTestStatus {
            state: "stopped".into(),
            backend: "none".into(),
            pads_open: false,
            held: Vec::new(),
            pressed: Vec::new(),
            pads: Vec::new(),
            hint: None,
        }
    }

    /// The Deck was hidden, minimised or blurred: closes everything until the UI starts again.
    pub fn hide(&mut self) {
        self.stop();
    }

    /// The launcher is about to spawn the Runtime: closes every pad now and pauses.
    pub fn close_for_launch(&mut self, now: Instant) {
        self.close_pads();
        if self.phase != Phase::Stopped {
            self.phase = Phase::Paused;
            // The Runtime starts now: the next check is a full period away.
            self.last_guard = Some(now);
        }
    }

    /// The backend's own 1-second check, independent of the UI polling: closes the pads when
    /// a Runtime started, and stops a strip the UI stopped polling.
    pub fn watchdog(&mut self, now: Instant, runtime_running: impl FnOnce() -> bool) {
        if self.phase == Phase::Stopped {
            return;
        }
        if self.last_poll.is_none_or(|at| now.saturating_duration_since(at) > POLL_STALE) {
            self.stop();
            return;
        }
        if matches!(self.phase, Phase::Live { .. }) && self.guard_due(now) {
            let running = runtime_running();
            self.last_guard = Some(now);
            if running {
                self.close_pads();
                self.phase = Phase::Paused;
            }
        }
    }

    /// The device list, read at most once a [`GUARD_PERIOD`].
    fn devices(&mut self, now: Instant) -> InputDevices {
        match &self.devices {
            Some((list, at)) if now.saturating_duration_since(*at) < GUARD_PERIOD => list.clone(),
            _ => {
                let list = self.backend.devices();
                self.devices = Some((list.clone(), now));
                list
            }
        }
    }

    fn status(&mut self, held: Vec<InputTestPress>, pressed: Vec<InputTestPress>, now: Instant) -> InputTestStatus {
        let (state, backend, pads, hint) = match self.phase {
            Phase::Stopped => return self.stop(),
            Phase::Paused => ("paused_runtime_running", "none", Vec::new(), Some("runtime_running")),
            Phase::Live { sdl: true } => {
                let pads = self.backend.sdl_pads();
                let hint = if pads.is_empty() {
                    Some(if self.devices(now).remote_desktop { "remote_desktop" } else { "not_detected" })
                } else {
                    None
                };
                ("live", "sdl3", pads, hint)
            }
            Phase::Live { sdl: false } => {
                let list = self.devices(now);
                let hint = if list.remote_desktop {
                    Some("remote_desktop")
                } else if list.pads.iter().any(|p| p.family == "playstation") {
                    Some("sdl_missing")
                } else if list.pads.is_empty() {
                    Some("not_detected")
                } else {
                    None
                };
                ("live", "raw_input+xinput", list.pads, hint)
            }
        };
        InputTestStatus {
            state: state.into(),
            backend: backend.into(),
            pads_open: self.sdl_open,
            held,
            pressed,
            pads,
            hint: hint.map(str::to_string),
        }
    }
}

/// Drops repeats (two pads holding the same input), keeping the first.
fn dedup(presses: &mut Vec<InputTestPress>) {
    let mut seen = Vec::with_capacity(presses.len());
    presses.retain(|p| {
        if seen.contains(p) {
            false
        } else {
            seen.push(p.clone());
            true
        }
    });
}

/// The strip's lifecycle behind a lock, shared by the commands, the launcher's pre-spawn
/// hook, the window events and the watchdog thread.
pub struct InputTestManager {
    core: Mutex<InputTestCore<Box<dyn TestBackend>>>,
}

impl InputTestManager {
    pub fn new(backend: Box<dyn TestBackend>) -> Self {
        InputTestManager { core: Mutex::new(InputTestCore::new(backend)) }
    }

    fn core(&self) -> std::sync::MutexGuard<'_, InputTestCore<Box<dyn TestBackend>>> {
        self.core.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn start(&self, runtime_running: impl FnOnce() -> bool) -> InputTestStatus {
        self.core().start(Instant::now(), runtime_running)
    }

    pub fn poll(&self, runtime_running: impl FnOnce() -> bool) -> InputTestStatus {
        self.core().poll(Instant::now(), runtime_running)
    }

    pub fn stop(&self) -> InputTestStatus {
        self.core().stop()
    }

    pub fn hide(&self) {
        self.core().hide()
    }

    pub fn close_for_launch(&self) {
        self.core().close_for_launch(Instant::now())
    }

    pub fn watchdog(&self, runtime_running: impl FnOnce() -> bool) {
        self.core().watchdog(Instant::now(), runtime_running)
    }

    pub fn pads_open(&self) -> bool {
        self.core().pads_open()
    }
}

// ---------------------------------------------------------------------------
// Pure mappings: SDL and XInput state to the Controls Guide's Xbox prompt names.
// ---------------------------------------------------------------------------

/// `SDL_GamepadType` PS3, PS4, PS5 (`SDL_gamepad.h`): a PlayStation pad. Every other type
/// gets the Xbox prompts, as the Runtime gives them (`gameinput::sdl::family_of`).
pub fn sdl_family(sdl_type: c_int) -> &'static str {
    match sdl_type {
        4..=6 => "playstation",
        _ => "xbox",
    }
}

/// `SDL_GamepadButton` by position and its Xbox prompt name.
pub const SDL_BUTTON_INPUTS: [(c_int, &str); 16] = [
    (0, "A"), // south: PlayStation cross
    (1, "B"), // east: circle
    (2, "X"), // west: square
    (3, "Y"), // north: triangle
    (4, "View"),
    (5, "Guide"),
    (6, "Menu"),
    (7, "LS"),
    (8, "RS"),
    (9, "LB"),
    (10, "RB"),
    (11, "D-Pad Up"),
    (12, "D-Pad Down"),
    (13, "D-Pad Left"),
    (14, "D-Pad Right"),
    (20, "Touchpad"),
];

/// A stick at least this far out (of 32767) counts as pushed: half way, so a resting stick's
/// drift never lights a row.
const STICK_PUSHED: i32 = 16_384;
/// An SDL trigger (0..32767) at least half down counts as down.
const SDL_TRIGGER_DOWN: i16 = 16_384;
/// An XInput trigger (0..255) at least half down counts as down.
const XINPUT_TRIGGER_DOWN: u8 = 128;

/// SDL's six axes (left x, y, right x, y, left, right trigger; y positive down) as inputs.
pub fn sdl_axis_inputs(axes: [i16; 6]) -> Vec<&'static str> {
    let [left_x, left_y, right_x, right_y, left_trigger, right_trigger] = axes;
    let mut out = Vec::new();
    // SDL's y grows downwards: up is negative.
    stick_inputs(&mut out, left_x, -i32::from(left_y), ["LS Up", "LS Down", "LS Left", "LS Right"]);
    stick_inputs(&mut out, right_x, -i32::from(right_y), ["RS Up", "RS Down", "RS Left", "RS Right"]);
    if left_trigger >= SDL_TRIGGER_DOWN {
        out.push("LT");
    }
    if right_trigger >= SDL_TRIGGER_DOWN {
        out.push("RT");
    }
    out
}

/// A stick's pushed directions, `up` positive upwards.
fn stick_inputs(out: &mut Vec<&'static str>, x: i16, up: i32, [u, d, l, r]: [&'static str; 4]) {
    let x = i32::from(x);
    if up >= STICK_PUSHED {
        out.push(u);
    }
    if up <= -STICK_PUSHED {
        out.push(d);
    }
    if x <= -STICK_PUSHED {
        out.push(l);
    }
    if x >= STICK_PUSHED {
        out.push(r);
    }
}

/// XInput's `wButtons` bits and their Xbox prompt names (`XINPUT_GAMEPAD_*`).
pub const XINPUT_BUTTON_INPUTS: [(u16, &str); 14] = [
    (0x0001, "D-Pad Up"),
    (0x0002, "D-Pad Down"),
    (0x0004, "D-Pad Left"),
    (0x0008, "D-Pad Right"),
    (0x0010, "Menu"),
    (0x0020, "View"),
    (0x0040, "LS"),
    (0x0080, "RS"),
    (0x0100, "LB"),
    (0x0200, "RB"),
    (0x1000, "A"),
    (0x2000, "B"),
    (0x4000, "X"),
    (0x8000, "Y"),
];

/// One XInput pad's state (`XINPUT_GAMEPAD`; y positive up) as inputs.
pub fn xinput_inputs(
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    sticks: [i16; 4],
) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    // Sticks and triggers first, then buttons in bit order (as the action table groups them).
    let [left_x, left_y, right_x, right_y] = sticks;
    stick_inputs(&mut out, left_x, i32::from(left_y), ["LS Up", "LS Down", "LS Left", "LS Right"]);
    stick_inputs(&mut out, right_x, i32::from(right_y), ["RS Up", "RS Down", "RS Left", "RS Right"]);
    if left_trigger >= XINPUT_TRIGGER_DOWN {
        out.push("LT");
    }
    if right_trigger >= XINPUT_TRIGGER_DOWN {
        out.push("RT");
    }
    out.extend(XINPUT_BUTTON_INPUTS.iter().filter(|(bit, _)| buttons & bit != 0).map(|(_, name)| *name));
    out
}

/// The image names a snapshot treats as a Runtime: the shipped ones and `runtime_exe`'s.
pub fn runtime_process_names(runtime_exe: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = RUNTIME_PROCESS_NAMES.iter().map(|n| n.to_string()).collect();
    let text = runtime_exe.to_string_lossy();
    let own = text.rsplit(['\\', '/']).next().unwrap_or_default();
    if !own.is_empty() && !is_runtime_process_name(own, &names) {
        names.push(own.to_string());
    }
    names
}

/// The process image name `exe_name` is a Runtime: one of `names`, any case.
pub fn is_runtime_process_name(exe_name: &str, names: &[String]) -> bool {
    !exe_name.is_empty() && names.iter().any(|n| n.eq_ignore_ascii_case(exe_name))
}

// ---------------------------------------------------------------------------
// SDL3: the exports bound and the hints set (shared by the real thread and the tests).
// ---------------------------------------------------------------------------

/// `SDL_INIT_GAMEPAD` (implies the joystick and events subsystems).
const SDL_INIT_GAMEPAD: u32 = 0x2000;

/// Hints set before SDL's gamepads start (names checked against the shipped `SDL3.dll`'s
/// strings). Background events off: the Deck never reads a pad meant for another window.
/// Enhanced reports and player LEDs off: opening a pad writes no report-mode switch and no
/// LED. The home-LED hints stay unset: SDL writes those only when they are set.
pub const SDL_HINTS: [(&CStr, &CStr); 7] = [
    (c"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", c"0"),
    (c"SDL_JOYSTICK_ENHANCED_REPORTS", c"0"),
    (c"SDL_JOYSTICK_HIDAPI_PS5_PLAYER_LED", c"0"),
    (c"SDL_JOYSTICK_HIDAPI_XBOX_360_PLAYER_LED", c"0"),
    (c"SDL_JOYSTICK_HIDAPI_SWITCH_PLAYER_LED", c"0"),
    (c"SDL_TIMER_RESOLUTION", c"0"),
    (c"SDL_NO_SIGNAL_HANDLERS", c"1"),
];

type Gamepad = *mut c_void;
type Export = unsafe extern "system" fn() -> isize;

/// The SDL functions the Deck binds, with their SDL 3 signatures. No rumble, LED, sensor,
/// effect or haptic function is among them, so none can be called.
macro_rules! sdl_api {
    ($($field:ident: $name:literal => $ty:ty,)*) => {
        /// Every export bound, by name (a test checks none writes to a pad).
        pub const SDL_EXPORTS: &[&CStr] = &[$($name,)*];

        #[allow(dead_code)]
        struct SdlApi {
            $($field: $ty,)*
            /// `SDL_GetRealGamepadType`, optional: older SDL builds lack it.
            get_real_gamepad_type: Option<unsafe extern "C" fn(Gamepad) -> c_int>,
        }

        impl SdlApi {
            #[allow(dead_code)]
            fn bind(find: impl Fn(&CStr) -> Result<Export, String>) -> Result<SdlApi, String> {
                Ok(SdlApi {
                    $($field: {
                        let f = find($name)?;
                        // SAFETY: SDL's export of that name, of that signature.
                        unsafe { std::mem::transmute::<Export, $ty>(f) }
                    },)*
                    get_real_gamepad_type: find(c"SDL_GetRealGamepadType").ok().map(|f| {
                        // SAFETY: SDL's export of that name, of that signature.
                        unsafe { std::mem::transmute::<Export, unsafe extern "C" fn(Gamepad) -> c_int>(f) }
                    }),
                })
            }
        }
    };
}

sdl_api! {
    set_main_ready: c"SDL_SetMainReady" => unsafe extern "C" fn(),
    set_hint: c"SDL_SetHint" => unsafe extern "C" fn(*const c_char, *const c_char) -> bool,
    init_sub_system: c"SDL_InitSubSystem" => unsafe extern "C" fn(u32) -> bool,
    quit_sub_system: c"SDL_QuitSubSystem" => unsafe extern "C" fn(u32),
    get_error: c"SDL_GetError" => unsafe extern "C" fn() -> *const c_char,
    free: c"SDL_free" => unsafe extern "C" fn(*mut c_void),
    set_joystick_events_enabled: c"SDL_SetJoystickEventsEnabled" => unsafe extern "C" fn(bool),
    set_gamepad_events_enabled: c"SDL_SetGamepadEventsEnabled" => unsafe extern "C" fn(bool),
    update_gamepads: c"SDL_UpdateGamepads" => unsafe extern "C" fn(),
    get_gamepads: c"SDL_GetGamepads" => unsafe extern "C" fn(*mut c_int) -> *mut u32,
    open_gamepad: c"SDL_OpenGamepad" => unsafe extern "C" fn(u32) -> Gamepad,
    close_gamepad: c"SDL_CloseGamepad" => unsafe extern "C" fn(Gamepad),
    get_gamepad_type: c"SDL_GetGamepadType" => unsafe extern "C" fn(Gamepad) -> c_int,
    get_gamepad_button: c"SDL_GetGamepadButton" => unsafe extern "C" fn(Gamepad, c_int) -> bool,
    get_gamepad_axis: c"SDL_GetGamepadAxis" => unsafe extern "C" fn(Gamepad, c_int) -> i16,
}

// ---------------------------------------------------------------------------
// The real backend: one thread owns SDL; XInput and Raw Input open nothing.
// ---------------------------------------------------------------------------

/// The PC's pads: `SDL3.dll` beside the Runtime, XInput, and the Raw Input probe.
pub struct SystemBackend {
    dll: PathBuf,
    sdl: Option<SdlThread>,
    /// The DLL is there but did not load or bind: not tried again (no load churn).
    load_error: Option<String>,
    /// The pads the last SDL read saw.
    sdl_pads: Vec<InputPadInfo>,
}

impl SystemBackend {
    /// `sdl_dll` is the `SDL3.dll` shipped beside the Runtime (a full path; no search).
    pub fn new(sdl_dll: PathBuf) -> Self {
        SystemBackend { dll: sdl_dll, sdl: None, load_error: None, sdl_pads: Vec::new() }
    }
}

impl TestBackend for SystemBackend {
    fn sdl_available(&mut self) -> bool {
        if self.sdl.is_some() {
            return true;
        }
        // A missing DLL is looked for again next time: the player may copy it in.
        if self.load_error.is_some() || !self.dll.is_file() {
            return false;
        }
        match SdlThread::spawn(self.dll.clone()) {
            Ok(thread) => {
                self.sdl = Some(thread);
                true
            }
            Err(why) => {
                self.load_error = Some(why);
                false
            }
        }
    }

    fn sdl_open(&mut self) -> Result<(), String> {
        let thread = self.sdl.as_ref().ok_or("SDL3.dll is not loaded")?;
        match thread.ask(SdlRequest::Open) {
            Some(SdlReply::Opened(result)) => result,
            _ => Err("SDL's thread did not answer".into()),
        }
    }

    fn sdl_pads(&mut self) -> Vec<InputPadInfo> {
        self.sdl_pads.clone()
    }

    fn sdl_held(&mut self) -> Vec<InputTestPress> {
        let Some(thread) = &self.sdl else {
            return Vec::new();
        };
        match thread.ask(SdlRequest::Read) {
            Some(SdlReply::Read { pads, held }) => {
                self.sdl_pads = pads;
                held
            }
            _ => Vec::new(),
        }
    }

    fn sdl_close(&mut self) {
        self.sdl_pads.clear();
        if let Some(thread) = &self.sdl {
            // Waits (up to `SdlWaits::close`, longer than any open in flight) for SDL's thread
            // to close every pad and quit the gamepad subsystem. Past that SDL itself hangs;
            // the launch then goes on rather than never starting the game.
            let _ = thread.ask(SdlRequest::Close);
        }
    }

    fn xinput_held(&mut self) -> Vec<InputTestPress> {
        xinput_held_now()
    }

    fn devices(&mut self) -> InputDevices {
        crate::input_probe::list_input_devices()
    }
}

enum SdlRequest {
    Open,
    Read,
    Close,
}

enum SdlReply {
    Opened(Result<(), String>),
    Read { pads: Vec<InputPadInfo>, held: Vec<InputTestPress> },
    Closed,
}

/// How long each request to SDL's thread may take.
#[derive(Clone, Copy, Debug)]
struct SdlWaits {
    /// Loading and binding the DLL, and starting SDL's gamepads (the Runtime gives SDL 10 s).
    open: Duration,
    read: Duration,
    /// Longer than an open still in flight plus a read: requests run in order, so a close
    /// queued behind them returns only once the pads are really closed.
    close: Duration,
}

impl Default for SdlWaits {
    fn default() -> Self {
        SdlWaits {
            open: Duration::from_secs(10),
            read: SDL_REPLY_WAIT,
            close: Duration::from_secs(15),
        }
    }
}

type SdlWorker = Box<dyn FnOnce(SyncSender<Result<(), String>>, Receiver<(SdlRequest, SyncSender<SdlReply>)>) + Send>;

/// The thread that owns every SDL call (SDL's Windows device discovery answers on the thread
/// that started it). It lives as long as the Deck, so `SDL3.dll` is loaded once and never
/// freed.
struct SdlThread {
    tx: Sender<(SdlRequest, SyncSender<SdlReply>)>,
    waits: SdlWaits,
}

impl SdlThread {
    fn spawn(dll: PathBuf) -> Result<SdlThread, String> {
        SdlThread::spawn_with(move |ready, requests| sdl_thread_main(dll, ready, requests), SdlWaits::default())
    }

    fn spawn_with(
        worker: impl FnOnce(SyncSender<Result<(), String>>, Receiver<(SdlRequest, SyncSender<SdlReply>)>) + Send + 'static,
        waits: SdlWaits,
    ) -> Result<SdlThread, String> {
        let worker: SdlWorker = Box::new(worker);
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = sync_channel(1);
        std::thread::Builder::new()
            .name("deck-input-test-sdl".into())
            .spawn(move || worker(ready_tx, rx))
            .map_err(|e| format!("SDL's thread did not start: {e}"))?;
        match ready_rx.recv_timeout(waits.open) {
            Ok(Ok(())) => Ok(SdlThread { tx, waits }),
            Ok(Err(why)) => Err(why),
            Err(_) => Err("SDL3.dll did not load in time".into()),
        }
    }

    fn ask(&self, request: SdlRequest) -> Option<SdlReply> {
        let wait = match request {
            SdlRequest::Open => self.waits.open,
            SdlRequest::Read => self.waits.read,
            SdlRequest::Close => self.waits.close,
        };
        let (reply_tx, reply_rx) = sync_channel(1);
        self.tx.send((request, reply_tx)).ok()?;
        reply_rx.recv_timeout(wait).ok()
    }
}

#[cfg(windows)]
fn sdl_thread_main(
    dll: PathBuf,
    ready: SyncSender<Result<(), String>>,
    requests: Receiver<(SdlRequest, SyncSender<SdlReply>)>,
) {
    let api = match load_sdl(&dll) {
        Ok(api) => api,
        Err(why) => {
            let _ = ready.send(Err(why));
            return;
        }
    };
    // SAFETY: SDL's call, on the one thread that calls SDL. SDL_Init refuses a process whose
    // entry point is not SDL's without it.
    unsafe { (api.set_main_ready)() };
    if ready.send(Ok(())).is_err() {
        return;
    }
    let mut sdl = SdlPads { api, open: false, pads: Vec::new() };
    while let Ok((request, reply)) = requests.recv() {
        let answer = match request {
            SdlRequest::Open => SdlReply::Opened(sdl.open()),
            SdlRequest::Read => {
                let (pads, held) = sdl.read();
                SdlReply::Read { pads, held }
            }
            SdlRequest::Close => {
                sdl.close();
                SdlReply::Closed
            }
        };
        let _ = reply.send(answer);
    }
    sdl.close();
}

#[cfg(not(windows))]
fn sdl_thread_main(
    _dll: PathBuf,
    ready: SyncSender<Result<(), String>>,
    _requests: Receiver<(SdlRequest, SyncSender<SdlReply>)>,
) {
    let _ = ready.send(Err("SDL3.dll is Windows only".into()));
}

/// `SDL3.dll` from its full path (no search order), bound. Never freed.
#[cfg(windows)]
fn load_sdl(dll: &std::path::Path) -> Result<SdlApi, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let wide: Vec<u16> = dll.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a terminated full path.
    let module = unsafe { LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        return Err(format!("SDL3.dll did not load ({})", std::io::Error::last_os_error()));
    }
    SdlApi::bind(|name: &CStr| {
        // SAFETY: a loaded module and a terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .ok_or_else(|| format!("SDL3.dll has no {}", name.to_string_lossy()))
    })
}

/// SDL's gamepads on SDL's thread.
#[cfg(windows)]
struct SdlPads {
    api: SdlApi,
    open: bool,
    /// (SDL id, open gamepad, family)
    pads: Vec<(u32, Gamepad, &'static str)>,
}

#[cfg(windows)]
impl SdlPads {
    /// Sets the hints, starts SDL's gamepad subsystem and opens the pads there are.
    fn open(&mut self) -> Result<(), String> {
        if self.open {
            return Ok(());
        }
        // SAFETY: SDL's calls on its thread, with terminated strings.
        unsafe {
            for (name, value) in SDL_HINTS {
                (self.api.set_hint)(name.as_ptr(), value.as_ptr());
            }
            if !(self.api.init_sub_system)(SDL_INIT_GAMEPAD) {
                let why = text((self.api.get_error)());
                return Err(format!("SDL's gamepads did not start: {why}"));
            }
            // Nothing reads SDL's event queue: the state is read from the pads.
            (self.api.set_joystick_events_enabled)(false);
            (self.api.set_gamepad_events_enabled)(false);
        }
        self.open = true;
        self.plug();
        Ok(())
    }

    /// Updates SDL's pads, closing those that went and opening those that came.
    fn plug(&mut self) {
        pump_messages();
        // SAFETY: SDL's calls on its thread; SDL's id array is freed with SDL_free.
        let ids: Vec<u32> = unsafe {
            (self.api.update_gamepads)();
            let mut count: c_int = 0;
            let list = (self.api.get_gamepads)(&mut count);
            if list.is_null() {
                Vec::new()
            } else {
                let ids = std::slice::from_raw_parts(list, count.max(0) as usize).to_vec();
                (self.api.free)(list.cast());
                ids
            }
        };
        let api = &self.api;
        self.pads.retain(|(id, gamepad, _)| {
            let keep = ids.contains(id);
            if !keep {
                // SAFETY: an open gamepad, closed once.
                unsafe { (api.close_gamepad)(*gamepad) };
            }
            keep
        });
        for id in ids {
            if self.pads.len() >= MAX_PADS {
                break;
            }
            if self.pads.iter().any(|(open, _, _)| *open == id) {
                continue;
            }
            // SAFETY: an id SDL just listed.
            let gamepad = unsafe { (self.api.open_gamepad)(id) };
            if gamepad.is_null() {
                continue;
            }
            // SAFETY: an open gamepad.
            let sdl_type = unsafe {
                match self.api.get_real_gamepad_type {
                    Some(real) => real(gamepad),
                    None => (self.api.get_gamepad_type)(gamepad),
                }
            };
            self.pads.push((id, gamepad, sdl_family(sdl_type)));
        }
    }

    /// The open pads and everything down on them.
    fn read(&mut self) -> (Vec<InputPadInfo>, Vec<InputTestPress>) {
        if !self.open {
            return (Vec::new(), Vec::new());
        }
        self.plug();
        let mut held = Vec::new();
        for &(_, gamepad, family) in &self.pads {
            // SAFETY: an open gamepad and SDL's button and axis numbers.
            let (buttons, axes) = unsafe {
                let buttons: Vec<&'static str> = SDL_BUTTON_INPUTS
                    .iter()
                    .filter(|&&(button, _)| (self.api.get_gamepad_button)(gamepad, button))
                    .map(|&(_, name)| name)
                    .collect();
                let axes: [i16; 6] = std::array::from_fn(|axis| (self.api.get_gamepad_axis)(gamepad, axis as c_int));
                (buttons, axes)
            };
            for name in sdl_axis_inputs(axes).into_iter().chain(buttons) {
                held.push(InputTestPress { family: family.into(), input: name.into() });
            }
        }
        let pads = self.pads.iter().map(|&(_, _, family)| pad_info(family)).collect();
        (pads, held)
    }

    /// Closes every pad and quits SDL's gamepad subsystem.
    fn close(&mut self) {
        for (_, gamepad, _) in self.pads.drain(..) {
            // SAFETY: an open gamepad, closed once.
            unsafe { (self.api.close_gamepad)(gamepad) };
        }
        if self.open {
            // SAFETY: SDL's call on the thread that started the subsystem.
            unsafe { (self.api.quit_sub_system)(SDL_INIT_GAMEPAD) };
            self.open = false;
        }
        pump_messages();
    }
}

/// A pad's plain name from its family (no product table).
fn pad_info(family: &str) -> InputPadInfo {
    let name = if family == "playstation" { "PlayStation controller" } else { "Xbox controller" };
    InputPadInfo { family: family.into(), name: name.into() }
}

/// A C string of SDL's, or "" for none.
///
/// # Safety
/// `s` is null or a terminated string.
#[cfg(windows)]
unsafe fn text(s: *const c_char) -> String {
    if s.is_null() {
        String::new()
    } else {
        // SAFETY: the caller's.
        unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
    }
}

/// The messages of SDL's thread's windows (SDL's joystick code makes message-only ones).
#[cfg(windows)]
fn pump_messages() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
    // SAFETY: room for a message; a message taken is handed on as is.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// What is down on XInput's four slots. `XInputGetState` opens and locks nothing.
#[cfg(windows)]
fn xinput_held_now() -> Vec<InputTestPress> {
    use windows_sys::Win32::UI::Input::XboxController::{XInputGetState, XINPUT_STATE};
    let mut held = Vec::new();
    for slot in 0..4u32 {
        // SAFETY: plain data, filled by the call.
        let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
        // SAFETY: room for the state; an empty slot just fails.
        if unsafe { XInputGetState(slot, &mut state) } != 0 {
            continue;
        }
        let g = state.Gamepad;
        let inputs = xinput_inputs(
            g.wButtons as u16,
            g.bLeftTrigger,
            g.bRightTrigger,
            [g.sThumbLX, g.sThumbLY, g.sThumbRX, g.sThumbRY],
        );
        held.extend(inputs.into_iter().map(|name| InputTestPress { family: "xbox".into(), input: name.into() }));
    }
    held
}

#[cfg(not(windows))]
fn xinput_held_now() -> Vec<InputTestPress> {
    Vec::new()
}

/// A process snapshot finds a Runtime by its image name (one started outside this Deck).
#[cfg(windows)]
pub fn runtime_process_found(names: &[String]) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    // SAFETY: plain Toolhelp calls on a snapshot handle we own and close.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            // Unknown counts as running: never open pads on a failed check.
            return true;
        }
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut entry);
        let mut found = false;
        while ok != 0 {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            if is_runtime_process_name(&String::from_utf16_lossy(&entry.szExeFile[..len]), names) {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
        found
    }
}

#[cfg(not(windows))]
pub fn runtime_process_found(_names: &[String]) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    fn press(family: &str, input: &str) -> InputTestPress {
        InputTestPress { family: family.into(), input: input.into() }
    }

    fn pad(family: &str, name: &str) -> InputPadInfo {
        InputPadInfo { family: family.into(), name: name.into() }
    }

    fn devices(pads: Vec<InputPadInfo>, remote: bool) -> InputDevices {
        InputDevices {
            pads,
            keyboard: true,
            mouse: true,
            remote_desktop: remote,
            likely_family: "pc".into(),
            source: "raw_input+xinput".into(),
        }
    }

    /// What the fake backend saw, shared with the test.
    #[derive(Default)]
    struct Log {
        calls: Vec<&'static str>,
        open: bool,
    }

    struct Fake {
        log: Arc<StdMutex<Log>>,
        sdl_dll: bool,
        sdl_open_fails: bool,
        sdl_pads: Vec<InputPadInfo>,
        sdl_held: Vec<InputTestPress>,
        xinput_held: Vec<InputTestPress>,
        devices: InputDevices,
    }

    impl Fake {
        fn new() -> (Fake, Arc<StdMutex<Log>>) {
            let log = Arc::new(StdMutex::new(Log::default()));
            (
                Fake {
                    log: log.clone(),
                    sdl_dll: true,
                    sdl_open_fails: false,
                    sdl_pads: vec![pad("playstation", "PlayStation controller")],
                    sdl_held: Vec::new(),
                    xinput_held: Vec::new(),
                    devices: devices(Vec::new(), false),
                },
                log,
            )
        }
        fn note(&self, call: &'static str) {
            self.log.lock().unwrap().calls.push(call);
        }
    }

    impl TestBackend for Fake {
        fn sdl_available(&mut self) -> bool {
            self.note("sdl_available");
            self.sdl_dll
        }
        fn sdl_open(&mut self) -> Result<(), String> {
            self.note("sdl_open");
            if self.sdl_open_fails {
                return Err("SDL's gamepads did not start".into());
            }
            self.log.lock().unwrap().open = true;
            Ok(())
        }
        fn sdl_pads(&mut self) -> Vec<InputPadInfo> {
            assert!(self.log.lock().unwrap().open, "SDL pads listed while SDL is closed");
            self.sdl_pads.clone()
        }
        fn sdl_held(&mut self) -> Vec<InputTestPress> {
            assert!(self.log.lock().unwrap().open, "SDL read while SDL is closed");
            self.note("sdl_held");
            self.sdl_held.clone()
        }
        fn sdl_close(&mut self) {
            self.note("sdl_close");
            self.log.lock().unwrap().open = false;
        }
        fn xinput_held(&mut self) -> Vec<InputTestPress> {
            self.note("xinput_held");
            self.xinput_held.clone()
        }
        fn devices(&mut self) -> InputDevices {
            self.note("devices");
            self.devices.clone()
        }
    }

    fn calls(log: &Arc<StdMutex<Log>>) -> Vec<&'static str> {
        log.lock().unwrap().calls.clone()
    }
    fn is_open(log: &Arc<StdMutex<Log>>) -> bool {
        log.lock().unwrap().open
    }
    fn count(log: &Arc<StdMutex<Log>>, call: &str) -> usize {
        calls(log).iter().filter(|c| **c == call).count()
    }

    const NOT_RUNNING: fn() -> bool = || false;
    const RUNNING: fn() -> bool = || true;

    fn ms(t: Instant, millis: u64) -> Instant {
        t + Duration::from_millis(millis)
    }

    #[test]
    fn start_with_no_runtime_opens_sdl_pads_and_goes_live() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let s = core.start(Instant::now(), NOT_RUNNING);
        assert_eq!(s.state, "live");
        assert_eq!(s.backend, "sdl3");
        assert!(s.pads_open && core.pads_open() && is_open(&log));
        assert_eq!(s.pads, vec![pad("playstation", "PlayStation controller")]);
        assert_eq!(s.hint, None);
    }

    #[test]
    fn the_runtime_check_runs_right_before_sdl_opens() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let log_in_guard = log.clone();
        core.start(Instant::now(), move || {
            assert!(!is_open(&log_in_guard), "the guard ran after SDL opened");
            log_in_guard.lock().unwrap().calls.push("guard");
            false
        });
        let c = calls(&log);
        let guard = c.iter().position(|c| *c == "guard").expect("guard asked");
        let open = c.iter().position(|c| *c == "sdl_open").expect("SDL opened");
        assert!(guard < open, "{c:?}");
    }

    #[test]
    fn a_running_runtime_blocks_every_pad_handle_and_pauses() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let s = core.start(Instant::now(), RUNNING);
        assert_eq!(s.state, "paused_runtime_running");
        assert_eq!(s.backend, "none");
        assert_eq!(s.hint.as_deref(), Some("runtime_running"));
        assert!(!s.pads_open && !is_open(&log));
        assert_eq!(count(&log, "sdl_open"), 0, "no SDL handle while the Runtime runs");
        assert_eq!(count(&log, "xinput_held"), 0, "no XInput read while the Runtime runs");
        assert!(s.held.is_empty() && s.pads.is_empty());
    }

    #[test]
    fn a_runtime_that_starts_while_open_closes_pads_within_one_guard_period() {
        let (mut fake, log) = Fake::new();
        fake.sdl_held = vec![press("playstation", "A")];
        let mut core = InputTestCore::new(fake);
        let t0 = Instant::now();
        core.start(t0, NOT_RUNNING);
        // Inside the period the check is not asked again.
        let s = core.poll(ms(t0, 500), || panic!("guard asked inside its period"));
        assert_eq!(s.state, "live");
        // At the period it is, and it closes everything at once.
        let s = core.poll(ms(t0, 1000), RUNNING);
        assert_eq!(s.state, "paused_runtime_running");
        assert!(!s.pads_open && !is_open(&log));
        assert!(s.held.is_empty() && s.pressed.is_empty());
        assert_eq!(count(&log, "sdl_close"), 1);
    }

    #[test]
    fn paused_reopens_only_after_the_runtime_is_gone() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let t0 = Instant::now();
        core.start(t0, RUNNING);
        let s = core.poll(ms(t0, 1000), RUNNING);
        assert_eq!(s.state, "paused_runtime_running");
        assert_eq!(count(&log, "sdl_open"), 0);
        let s = core.poll(ms(t0, 2000), NOT_RUNNING);
        assert_eq!(s.state, "live");
        assert!(is_open(&log));
    }

    #[test]
    fn presses_are_the_edges_and_held_is_what_is_down() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let t0 = Instant::now();
        let s = core.start(t0, NOT_RUNNING);
        assert!(s.held.is_empty() && s.pressed.is_empty());
        let _ = log;

        core.backend.sdl_held = vec![press("playstation", "A"), press("playstation", "LS Up")];
        let s = core.poll(ms(t0, 30), NOT_RUNNING);
        assert_eq!(s.pressed, vec![press("playstation", "A"), press("playstation", "LS Up")]);
        assert_eq!(s.held.len(), 2);

        // Still held: no new press.
        let s = core.poll(ms(t0, 60), NOT_RUNNING);
        assert!(s.pressed.is_empty());
        assert_eq!(s.held.len(), 2);

        // Released and pressed again: a new press.
        core.backend.sdl_held = Vec::new();
        core.poll(ms(t0, 90), NOT_RUNNING);
        core.backend.sdl_held = vec![press("playstation", "A")];
        let s = core.poll(ms(t0, 120), NOT_RUNNING);
        assert_eq!(s.pressed, vec![press("playstation", "A")]);
    }

    #[test]
    fn stop_closes_pads_and_quits_sdl_and_later_polls_read_nothing() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let t0 = Instant::now();
        core.start(t0, NOT_RUNNING);
        let s = core.stop();
        assert_eq!(s.state, "stopped");
        assert!(!s.pads_open && !is_open(&log));
        assert_eq!(count(&log, "sdl_close"), 1);
        let before = calls(&log).len();
        let s = core.poll(ms(t0, 30), || panic!("no guard while stopped"));
        assert_eq!(s.state, "stopped");
        assert_eq!(calls(&log).len(), before, "a stopped strip touches no device");
    }

    #[test]
    fn hiding_the_deck_closes_pads_until_the_ui_starts_again() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let t0 = Instant::now();
        core.start(t0, NOT_RUNNING);
        core.hide();
        assert!(!is_open(&log) && !core.pads_open());
        assert_eq!(core.poll(ms(t0, 30), NOT_RUNNING).state, "stopped");
        assert_eq!(core.start(ms(t0, 60), NOT_RUNNING).state, "live");
        assert!(is_open(&log));
        // Hiding twice closes once (nothing open the second time).
        core.hide();
        core.hide();
        assert_eq!(count(&log, "sdl_close"), 2);
    }

    #[test]
    fn close_for_launch_closes_synchronously_and_pauses() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let t0 = Instant::now();
        core.start(t0, NOT_RUNNING);
        core.close_for_launch(ms(t0, 10));
        assert!(!is_open(&log), "pads still open when the launcher spawns");
        assert!(!core.pads_open());
        // The launch is under way: a poll inside the guard period stays paused, no reopen.
        let s = core.poll(ms(t0, 500), || panic!("guard asked inside its period"));
        assert_eq!(s.state, "paused_runtime_running");
        assert_eq!(count(&log, "sdl_open"), 1);
    }

    #[test]
    fn close_for_launch_while_stopped_stays_stopped() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        core.close_for_launch(Instant::now());
        assert_eq!(core.poll(Instant::now(), NOT_RUNNING).state, "stopped");
        assert_eq!(count(&log, "sdl_close"), 0);
    }

    #[test]
    fn the_watchdog_closes_pads_when_the_runtime_starts_even_without_ui_polls() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let t0 = Instant::now();
        core.start(t0, NOT_RUNNING);
        core.watchdog(ms(t0, 400), || panic!("guard asked inside its period"));
        assert!(is_open(&log));
        core.watchdog(ms(t0, 1000), RUNNING);
        assert!(!is_open(&log) && !core.pads_open());
    }

    #[test]
    fn the_watchdog_stops_a_strip_the_ui_no_longer_polls() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        let t0 = Instant::now();
        core.start(t0, NOT_RUNNING);
        core.poll(ms(t0, 900), NOT_RUNNING);
        core.watchdog(ms(t0, 1100), NOT_RUNNING);
        assert!(is_open(&log), "a polled strip stays open");
        core.watchdog(ms(t0, 900) + POLL_STALE + Duration::from_millis(1), NOT_RUNNING);
        assert!(!is_open(&log));
        assert_eq!(core.poll(ms(t0, 5000), NOT_RUNNING).state, "stopped");
    }

    #[test]
    fn the_watchdog_on_a_stopped_strip_does_nothing() {
        let (fake, log) = Fake::new();
        let mut core = InputTestCore::new(fake);
        core.watchdog(Instant::now(), || panic!("no guard while stopped"));
        assert!(calls(&log).is_empty());
    }

    #[test]
    fn without_sdl3_dll_xbox_presses_come_from_xinput_and_identity_from_raw_input() {
        let (mut fake, log) = Fake::new();
        fake.sdl_dll = false;
        fake.xinput_held = vec![press("xbox", "B")];
        fake.devices = devices(vec![pad("xbox", "Xbox controller")], false);
        let mut core = InputTestCore::new(fake);
        let s = core.start(Instant::now(), NOT_RUNNING);
        assert_eq!(s.state, "live");
        assert_eq!(s.backend, "raw_input+xinput");
        assert!(!s.pads_open);
        assert_eq!(s.pressed, vec![press("xbox", "B")]);
        assert_eq!(s.pads, vec![pad("xbox", "Xbox controller")]);
        assert_eq!(s.hint, None, "an Xbox pad without SDL3.dll still tests fully");
        assert_eq!(count(&log, "sdl_open"), 0);
    }

    #[test]
    fn without_sdl3_dll_a_playstation_pad_shows_the_sdl_missing_hint() {
        let (mut fake, _log) = Fake::new();
        fake.sdl_dll = false;
        fake.devices = devices(vec![pad("playstation", "PlayStation controller")], false);
        let mut core = InputTestCore::new(fake);
        let s = core.start(Instant::now(), NOT_RUNNING);
        assert_eq!(s.backend, "raw_input+xinput");
        assert_eq!(s.hint.as_deref(), Some("sdl_missing"));
        assert_eq!(s.pads, vec![pad("playstation", "PlayStation controller")]);
    }

    #[test]
    fn an_sdl_that_fails_to_start_falls_back_and_leaves_nothing_open() {
        let (mut fake, log) = Fake::new();
        fake.sdl_open_fails = true;
        fake.devices = devices(vec![pad("playstation", "PlayStation controller")], false);
        let mut core = InputTestCore::new(fake);
        let s = core.start(Instant::now(), NOT_RUNNING);
        assert_eq!(s.backend, "raw_input+xinput");
        assert!(!s.pads_open && !is_open(&log));
        assert_eq!(s.hint.as_deref(), Some("sdl_missing"));
    }

    #[test]
    fn no_pad_says_not_detected_and_remote_desktop_says_so() {
        let (mut fake, _log) = Fake::new();
        fake.sdl_pads = Vec::new();
        let mut core = InputTestCore::new(fake);
        assert_eq!(core.start(Instant::now(), NOT_RUNNING).hint.as_deref(), Some("not_detected"));

        let (mut fake, _log) = Fake::new();
        fake.sdl_pads = Vec::new();
        fake.devices = devices(Vec::new(), true);
        let mut core = InputTestCore::new(fake);
        assert_eq!(core.start(Instant::now(), NOT_RUNNING).hint.as_deref(), Some("remote_desktop"));

        let (mut fake, _log) = Fake::new();
        fake.sdl_dll = false;
        fake.devices = devices(Vec::new(), true);
        let mut core = InputTestCore::new(fake);
        assert_eq!(core.start(Instant::now(), NOT_RUNNING).hint.as_deref(), Some("remote_desktop"));
    }

    #[test]
    fn the_device_list_is_read_at_most_once_a_second_while_live() {
        let (mut fake, log) = Fake::new();
        fake.sdl_dll = false;
        let mut core = InputTestCore::new(fake);
        let t0 = Instant::now();
        core.start(t0, NOT_RUNNING);
        for i in 1..30 {
            core.poll(ms(t0, i * 30), NOT_RUNNING);
        }
        assert_eq!(count(&log, "devices"), 1);
        core.poll(ms(t0, 1000), NOT_RUNNING);
        assert_eq!(count(&log, "devices"), 2);
    }

    #[test]
    fn the_manager_shares_one_lifecycle_across_threads() {
        let (fake, log) = Fake::new();
        let manager = Arc::new(InputTestManager::new(Box::new(fake)));
        assert_eq!(manager.start(NOT_RUNNING).state, "live");
        let other = manager.clone();
        std::thread::spawn(move || other.close_for_launch()).join().unwrap();
        assert!(!manager.pads_open() && !is_open(&log));
        assert_eq!(manager.stop().state, "stopped");
    }

    #[test]
    fn playstation_sdl_types_are_playstation_and_every_other_type_is_xbox() {
        for t in [4, 5, 6] {
            assert_eq!(sdl_family(t), "playstation", "type {t}");
        }
        for t in [0, 1, 2, 3, 7, 11, 12, 13, 99, -1] {
            assert_eq!(sdl_family(t), "xbox", "type {t}");
        }
    }

    #[test]
    fn sdl_axes_map_to_stick_directions_and_triggers_with_a_dead_zone() {
        assert!(sdl_axis_inputs([0; 6]).is_empty());
        assert!(sdl_axis_inputs([8000, -8000, 8000, -8000, 8000, 8000]).is_empty(), "drift lights nothing");
        // SDL's y is positive down.
        assert_eq!(sdl_axis_inputs([0, -32768, 0, 0, 0, 0]), ["LS Up"]);
        assert_eq!(sdl_axis_inputs([0, 32767, 0, 0, 0, 0]), ["LS Down"]);
        assert_eq!(sdl_axis_inputs([-32768, 0, 0, 0, 0, 0]), ["LS Left"]);
        assert_eq!(sdl_axis_inputs([32767, 0, 0, 0, 0, 0]), ["LS Right"]);
        assert_eq!(sdl_axis_inputs([0, 0, 0, -32768, 0, 0]), ["RS Up"]);
        assert_eq!(sdl_axis_inputs([0, 0, 32767, 0, 0, 0]), ["RS Right"]);
        assert_eq!(sdl_axis_inputs([0, 0, 0, 0, 32767, 0]), ["LT"]);
        assert_eq!(sdl_axis_inputs([0, 0, 0, 0, 0, 20000]), ["RT"]);
    }

    #[test]
    fn xinput_buttons_triggers_and_sticks_map_to_prompt_names() {
        assert!(xinput_inputs(0, 0, 0, [0; 4]).is_empty());
        assert_eq!(xinput_inputs(0x1000 | 0x0100, 0, 0, [0; 4]), ["LB", "A"]);
        assert_eq!(xinput_inputs(0, 200, 10, [0; 4]), ["LT"]);
        // XInput's y is positive up.
        assert_eq!(xinput_inputs(0, 0, 0, [0, 32767, 0, 0]), ["LS Up"]);
        assert_eq!(xinput_inputs(0, 0, 0, [0, 0, -32768, 0]), ["RS Left"]);
        assert_eq!(xinput_inputs(0, 0, 0, [0, 0, 0, -32768]), ["RS Down"]);
    }

    #[test]
    fn every_pad_input_name_but_guide_and_touchpad_is_a_controls_guide_xbox_prompt() {
        // The Xbox prompts of the action table (app/src/contracts/controls.ts).
        const PROMPTS: [&str; 26] = [
            "LS Up", "LS Down", "LS Left", "LS Right", "LS", "LT", "RT", "RS", "RS Up", "RS Down",
            "RS Left", "RS Right", "A", "B", "X", "Y", "LB", "RB", "Menu", "View", "D-Pad Up",
            "D-Pad Down", "D-Pad Left", "D-Pad Right", "LS", "RS",
        ];
        let mut names: Vec<&str> = SDL_BUTTON_INPUTS.iter().map(|(_, n)| *n).collect();
        names.extend(XINPUT_BUTTON_INPUTS.iter().map(|(_, n)| *n));
        names.extend(sdl_axis_inputs([-32768, -32768, -32768, -32768, 32767, 32767]));
        names.extend(sdl_axis_inputs([32767, 32767, 32767, 32767, 0, 0]));
        for name in names {
            if name == "Guide" || name == "Touchpad" {
                continue;
            }
            assert!(PROMPTS.contains(&name), "{name} is no Controls Guide prompt");
        }
        let ts = include_str!("../../src/contracts/controls.ts");
        for prompt in PROMPTS {
            assert!(ts.contains(&format!("xboxPrompt: '{prompt}'")), "{prompt} not in controls.ts");
        }
    }

    #[test]
    fn runtime_process_names_match_in_any_case_and_nothing_else() {
        let names: Vec<String> = RUNTIME_PROCESS_NAMES.iter().map(|s| s.to_string()).collect();
        assert!(is_runtime_process_name("nohitch-runtime.exe", &names));
        assert!(is_runtime_process_name("NoHitch-Runtime.EXE", &names));
        assert!(is_runtime_process_name("LARP.exe", &names));
        assert!(!is_runtime_process_name("nohitch-control-deck.exe", &names));
        assert!(!is_runtime_process_name("larp.exe.bak", &names));
        assert!(!is_runtime_process_name("", &names));
    }

    #[test]
    fn the_snapshot_looks_for_both_shipped_names_and_the_resolved_runtime() {
        let names = runtime_process_names(std::path::Path::new(r"E:\dev\custom-larp.exe"));
        assert!(is_runtime_process_name("nohitch-runtime.exe", &names));
        assert!(is_runtime_process_name("larp.exe", &names));
        assert!(is_runtime_process_name("CUSTOM-LARP.EXE", &names));
        let shipped = runtime_process_names(std::path::Path::new(r"D:\Apps\NoHitch\nohitch-runtime.exe"));
        assert_eq!(shipped.len(), 2, "no duplicate name: {shipped:?}");
    }

    #[test]
    fn the_deck_binds_no_sdl_function_that_writes_to_a_pad() {
        for name in SDL_EXPORTS {
            let name = name.to_string_lossy().to_lowercase();
            for banned in [
                "rumble",
                "setgamepadled",
                "setjoystickled",
                "sensor",
                "effect",
                "haptic",
                "playerindex",
            ] {
                assert!(!name.contains(banned), "{name} writes to a pad");
            }
        }
    }

    #[test]
    fn background_events_are_off_and_led_hints_are_off_before_sdl_starts() {
        let hint = |n: &str| {
            SDL_HINTS
                .iter()
                .find(|(name, _)| name.to_str() == Ok(n))
                .map(|(_, v)| v.to_str().unwrap())
        };
        assert_eq!(hint("SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS"), Some("0"));
        assert_eq!(hint("SDL_JOYSTICK_ENHANCED_REPORTS"), Some("0"));
        assert_eq!(hint("SDL_JOYSTICK_HIDAPI_PS5_PLAYER_LED"), Some("0"));
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nohitch-input-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_sdl3_dll_is_not_available_and_is_looked_for_again() {
        let dir = scratch_dir("missing");
        let mut backend = SystemBackend::new(dir.join("SDL3.dll"));
        assert!(!backend.sdl_available());
        assert!(backend.load_error.is_none(), "a missing file is looked for again later");
        assert!(backend.sdl_open().is_err());
        assert!(backend.sdl_held().is_empty());
        backend.sdl_close(); // nothing open: nothing to do, no panic
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Close queued behind a slow Open (SDL may take seconds to start) must not return
    /// before the pads are really closed: the launcher spawns the Runtime right after it.
    #[test]
    fn close_waits_for_an_open_still_in_flight_and_returns_only_when_closed() {
        let events = Arc::new(StdMutex::new(Vec::<&'static str>::new()));
        let seen = events.clone();
        let thread = SdlThread::spawn_with(
            move |ready, requests| {
                let _ = ready.send(Ok(()));
                while let Ok((request, reply)) = requests.recv() {
                    let answer = match request {
                        SdlRequest::Open => {
                            std::thread::sleep(Duration::from_millis(300));
                            seen.lock().unwrap().push("opened");
                            SdlReply::Opened(Ok(()))
                        }
                        SdlRequest::Read => SdlReply::Read { pads: Vec::new(), held: Vec::new() },
                        SdlRequest::Close => {
                            seen.lock().unwrap().push("closed");
                            SdlReply::Closed
                        }
                    };
                    let _ = reply.send(answer);
                }
            },
            SdlWaits { open: Duration::from_millis(50), read: Duration::from_millis(50), close: Duration::from_secs(5) },
        )
        .unwrap();
        let mut backend = SystemBackend::new(PathBuf::from("unused"));
        backend.sdl = Some(thread);
        assert!(backend.sdl_open().is_err(), "the open outlived its wait");
        let started = Instant::now();
        backend.sdl_close();
        assert_eq!(*events.lock().unwrap(), ["opened", "closed"], "close returned before the pads closed");
        assert!(started.elapsed() >= Duration::from_millis(150));
    }

    #[test]
    fn close_may_wait_longer_than_open_and_open_as_long_as_sdl_may_take_to_start() {
        let waits = SdlWaits::default();
        assert!(waits.open >= Duration::from_secs(10), "SDL may take up to 10 s to start its pads");
        assert!(waits.close > waits.open + waits.read, "a close must outwait an open in flight");
    }

    /// A Runtime started outside the Deck is found by a real process snapshot (a uniquely
    /// named copy of PING.EXE stands in for it), and no longer once it has ended.
    #[cfg(windows)]
    #[test]
    fn a_process_snapshot_finds_a_runtime_started_elsewhere() {
        let dir = scratch_dir("snapshot");
        let name = format!("nohitch-snapshot-{}.exe", std::process::id());
        let exe = dir.join(&name);
        let system32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join("System32");
        std::fs::copy(system32.join("PING.EXE"), &exe).unwrap();
        let names = vec![name.to_uppercase()];
        assert!(!runtime_process_found(&names), "found before it started");
        let mut child = std::process::Command::new(&exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let found = runtime_process_found(&names);
        let _ = child.kill();
        let _ = child.wait();
        assert!(found, "a running stand-in Runtime was not found");
        assert!(!runtime_process_found(&names), "found after it ended");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_broken_sdl3_dll_fails_once_and_is_never_loaded_again() {
        let dir = scratch_dir("broken");
        std::fs::write(dir.join("SDL3.dll"), b"not a library").unwrap();
        let mut backend = SystemBackend::new(dir.join("SDL3.dll"));
        assert!(!backend.sdl_available());
        let first = backend.load_error.clone();
        assert!(first.is_some());
        assert!(!backend.sdl_available());
        assert_eq!(backend.load_error, first, "the load was tried again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The real `SDL3.dll` (path in `NOHITCH_TEST_SDL3`) loads and every export binds. No
    /// subsystem starts and no pad opens. `cargo test -- --ignored real_sdl3_binds`.
    #[test]
    #[ignore = "needs a real SDL3.dll"]
    fn real_sdl3_binds() {
        let dll = std::env::var_os("NOHITCH_TEST_SDL3").expect("set NOHITCH_TEST_SDL3 to an SDL3.dll");
        let mut backend = SystemBackend::new(PathBuf::from(dll));
        assert!(backend.sdl_available(), "{:?}", backend.load_error);
    }

    /// The real `SDL3.dll` (path in `NOHITCH_TEST_SDL3`): loads, binds, starts the gamepad
    /// subsystem, reads, closes and quits, twice, on one thread. Run by hand with
    /// `cargo test -- --ignored --nocapture real_sdl3`.
    #[test]
    #[ignore = "needs a real SDL3.dll; opens any pad plugged in"]
    fn real_sdl3_opens_reads_and_closes() {
        let dll = std::env::var_os("NOHITCH_TEST_SDL3").expect("set NOHITCH_TEST_SDL3 to an SDL3.dll");
        let mut backend = SystemBackend::new(PathBuf::from(dll));
        assert!(backend.sdl_available(), "{:?}", backend.load_error);
        for round in 0..2 {
            backend.sdl_open().expect("SDL's gamepads start");
            let held = backend.sdl_held();
            println!("round {round}: pads {:?}, held {held:?}", backend.sdl_pads());
            backend.sdl_close();
            assert!(backend.sdl_pads().is_empty());
        }
        println!("XInput held: {:?}", backend.xinput_held());
    }

    #[test]
    fn an_sdl_without_the_real_type_export_still_binds() {
        unsafe extern "system" fn never_called() -> isize {
            0
        }
        let old = |name: &CStr| {
            if name == c"SDL_GetRealGamepadType" {
                Err("no such export".to_string())
            } else {
                Ok(never_called as Export)
            }
        };
        let api = SdlApi::bind(old).expect("required exports bind");
        assert!(api.get_real_gamepad_type.is_none());
        let missing = |name: &CStr| {
            if name == c"SDL_InitSubSystem" {
                Err("no such export".to_string())
            } else {
                Ok(never_called as Export)
            }
        };
        assert!(SdlApi::bind(missing).is_err());
    }
}
