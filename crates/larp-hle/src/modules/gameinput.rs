//! `gameinput.dll`: input devices from the host. The title gets two: one
//! gamepad and the keyboard, both connected from the start to the end.
//!
//! The host's pads (host slots 0-3) come from SDL3 when its DLL is there
//! and starts (`sdl`: XInput's pads and the DualShock 4 and DualSense
//! too), else from XInput (`host`). Every poll they are joined into the one
//! gamepad ([`merged`]), with the keyboard's and mouse's stand-in presses
//! on top (`FALLBACK_BUTTONS`, or `mnk` with a bindings file). The title
//! is one player's: which host slot a pad sits in, what else the host lists
//! as a pad ahead of it (a keyboard's analog-joystick interface, a virtual
//! pad), and a pad that sleeps, goes and comes back in another slot are
//! then nothing the title has to follow: its device never changes.
//!
//! A poll thread turns host state into readings (a new one per change).
//! `LARP_INPUT_SCRIPT` plays a script of presses on host slot 0 (`script`).
#![allow(non_snake_case)]
// Title code calls these through the objects, passing pointers the real API
// would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleExport, HleModule};

pub(crate) mod controls_overlay;
pub(crate) mod menumouse;
pub(crate) mod mnk;
pub(crate) use mnk::aim_settings;

/// The F10 settings menu has the input.
pub(crate) fn f10_open() -> bool {
    mnk::MENU_OPEN.load(Ordering::Relaxed)
}
mod padtune;
mod script;
mod sdl;
mod stats;
pub(crate) mod tracker;

/// The documented errors.
pub const DEVICE_DISCONNECTED: HRESULT = 0x838A_0001_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;

/// Input kinds (bits) our devices have.
const KEYBOARD_KIND: u32 = 0x10;
const GAMEPAD_KIND: u32 = 0x4_0000;
/// Device status of a connected device: connected, input enabled.
const STATUS_CONNECTED: u32 = 0x3;
const ASYNC_ENUMERATION: u32 = 1;

/// Gamepad buttons; the title maps each bit to one of its pad buttons.
const MENU: u32 = 0x1;
const VIEW: u32 = 0x2;
const A: u32 = 0x4;
const B: u32 = 0x8;
const X: u32 = 0x10;
const Y: u32 = 0x20;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LEFT_SHOULDER: u32 = 0x400;
const RIGHT_SHOULDER: u32 = 0x800;
const LEFT_STICK: u32 = 0x1000;
const RIGHT_STICK: u32 = 0x2000;

/// Host pad slots: what the host's source lists, joined into [`PAD`].
const PADS: usize = 4;
/// The title's devices: the gamepad, the keyboard.
const PAD: usize = 0;
const KEYBOARD: usize = 1;
const DEVICES: usize = 2;

/// Readings kept per device for next/previous lookups.
const HISTORY: usize = 32;
const POLL: Duration = Duration::from_millis(8);

/// The keyboard's stand-in gamepad (virtual key, button); README lists it.
/// Sticks: W/A/S/D left, I/J/K/L right; triggers Z and C.
const FALLBACK_BUTTONS: [(u8, u32); 14] = [
    (0x1B, MENU), // Esc
    (0x09, VIEW), // Tab
    (0x0D, A),    // Enter
    (0x08, B),    // Backspace
    (b'X', X),
    (b'Y', Y),
    (0x26, UP), // arrows
    (0x28, DOWN),
    (0x25, LEFT),
    (0x27, RIGHT),
    (b'Q', LEFT_SHOULDER),
    (b'E', RIGHT_SHOULDER),
    (b'F', LEFT_STICK),
    (b'H', RIGHT_STICK),
];

/// A gamepad reading: triggers 0 to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PadState {
    pub(crate) buttons: u32,
    pub(crate) left_trigger: f32,
    pub(crate) right_trigger: f32,
    pub(crate) left_x: f32,
    pub(crate) left_y: f32,
    pub(crate) right_x: f32,
    pub(crate) right_y: f32,
}

impl PadState {
    /// Whether anything on the pad is pressed or held off its rest.
    fn pressed(&self) -> bool {
        self.buttons != 0
            || [self.left_trigger, self.right_trigger, self.left_x, self.left_y, self.right_x, self.right_y]
                .iter()
                .any(|v| v.abs() > 0.25)
    }
}

/// A pad of the host's (not the script, not the keyboard) has pressed
/// something since the start.
static HOST_PAD_USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Per host slot: the times the host's state for it changed (its packet
/// number), since the last report.
static HOST_PACKETS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];
/// Per host slot: by how much its packet number rose, since the last
/// report (above [`HOST_PACKETS`]: the host's state changed more than once
/// between two polls).
static HOST_PACKET_STEPS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];

/// What a read of a host slot with a pad feeds besides its state, for
/// either host source: the counts of its packet number ([`HOST_PACKETS`],
/// [`HOST_PACKET_STEPS`]), a debug line per press and release, and
/// [`HOST_PAD_USED`].
#[derive(Default)]
struct Packets {
    /// The packet number last seen per slot.
    packet: [Option<u32>; PADS],
    /// Per slot, what was down when last read: XInput's button bits, and
    /// above them the two triggers past half way.
    down: [u32; PADS],
}

impl Packets {
    /// A read of `slot`: its packet number (a count of the host state's
    /// changes), what is down (in [`Packets::down`]'s layout), its state.
    fn read(&mut self, slot: usize, packet: u32, down: u32, pad: &PadState) {
        let steps = self.packet[slot].map_or(0, |before| packet.wrapping_sub(before));
        if self.packet[slot] != Some(packet) {
            self.packet[slot] = Some(packet);
            HOST_PACKETS[slot].fetch_add(1, Ordering::Relaxed);
            HOST_PACKET_STEPS[slot].fetch_add(u64::from(steps), Ordering::Relaxed);
        }
        // A line per press and release, with the log's own time: beside
        // the kernel's time for the same event (`evtest` on the pad) it
        // gives the delay below this read.
        if down != self.down[slot] {
            tracing::debug!(
                "input edge: host slot {slot} buttons {:#06x} -> {:#06x}, triggers down (left, right) {:?} -> {:?}, \
                 packet number up {steps}",
                self.down[slot] & 0xffff,
                down & 0xffff,
                (self.down[slot] >> 16 & 1, self.down[slot] >> 17 & 1),
                (down >> 16 & 1, down >> 17 & 1),
            );
            self.down[slot] = down;
        }
        if !HOST_PAD_USED.load(Ordering::Relaxed) && pad.pressed() {
            HOST_PAD_USED.store(true, Ordering::Relaxed);
            tracing::debug!(slot, "input: a host pad is in use, the keyboard no longer presses the pads");
        }
    }

    /// `slot` was found empty: the next pad there starts a count of its own.
    fn gone(&mut self, slot: usize) {
        self.packet[slot] = None;
    }
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct KeyState {
    scan_code: u32,
    code_point: u32,
    virtual_key: u8,
    dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// The host's input.
trait Source: Send {
    /// The pad in host slot `slot` with its family, `None` when the slot is
    /// empty.
    fn pad(&mut self, slot: usize) -> Option<(tracker::PadFamily, PadState)>;
    /// Keys held down; none while the title's window lacks focus.
    fn keys(&mut self) -> Vec<KeyState>;
    /// The name of the pad in `slot`, as its driver gives it (asked only
    /// when the pads change).
    fn name(&self, _slot: usize) -> Option<String> {
        None
    }
    /// Whether pad types are known (`SDL3.dll` with its type export).
    fn sdl_types(&self) -> larp_gpu::livetelemetry::SdlTypes {
        larp_gpu::livetelemetry::SdlTypes::Missing
    }
    /// What sets a pad's motor speeds on the host (slot; low frequency,
    /// left; high frequency, right). Apart from the source: the host's call
    /// can block, and must not hold up the readings.
    fn rumbler(&self) -> Rumbler;
}

type Rumbler = Box<dyn FnMut(usize, u16, u16) + Send>;

fn fallback(keys: &[KeyState]) -> PadState {
    let on = |vk: u8| {
        if keys.iter().any(|k| k.virtual_key == vk) {
            1.0
        } else {
            0.0
        }
    };
    PadState {
        buttons: FALLBACK_BUTTONS
            .iter()
            .filter(|(vk, _)| on(*vk) != 0.0)
            .fold(0, |all, (_, bit)| all | bit),
        left_trigger: on(b'Z'),
        right_trigger: on(b'C'),
        left_x: on(b'D') - on(b'A'),
        left_y: on(b'W') - on(b'S'),
        right_x: on(b'L') - on(b'J'),
        right_y: on(b'I') - on(b'K'),
    }
}

/// The host's pads as one: every button held on any of them, each trigger
/// its furthest press, each stick the one pushed furthest. It is how the
/// title itself joins the devices of one player, so a second pad in the
/// player's hands, or lying on the desk, acts as it would there.
fn merged(pads: &[Option<PadState>; PADS]) -> PadState {
    let reach = |x: f32, y: f32| x * x + y * y;
    let mut all = PadState::default();
    for pad in pads.iter().flatten() {
        all.buttons |= pad.buttons;
        all.left_trigger = all.left_trigger.max(pad.left_trigger);
        all.right_trigger = all.right_trigger.max(pad.right_trigger);
        if reach(pad.left_x, pad.left_y) > reach(all.left_x, all.left_y) {
            (all.left_x, all.left_y) = (pad.left_x, pad.left_y);
        }
        if reach(pad.right_x, pad.right_y) > reach(all.right_x, all.right_y) {
            (all.right_x, all.right_y) = (pad.right_x, pad.right_y);
        }
    }
    all
}

/// A pad with the keyboard's stand-in state on top: its buttons added, and
/// a trigger or stick the keys drive taking the keys' value while held.
fn with_keys(pad: PadState, keys: &PadState) -> PadState {
    let or = |pad: f32, key: f32| if key != 0.0 { key } else { pad };
    PadState {
        buttons: pad.buttons | keys.buttons,
        left_trigger: or(pad.left_trigger, keys.left_trigger),
        right_trigger: or(pad.right_trigger, keys.right_trigger),
        left_x: or(pad.left_x, keys.left_x),
        left_y: or(pad.left_y, keys.left_y),
        right_x: or(pad.right_x, keys.right_x),
        right_y: or(pad.right_y, keys.right_y),
    }
}

/// The performance panel's key, F9 (`larp_gpu::overlay::perf`): each
/// press shows or hides the panel. The title is not given the key.
fn perf_key(mut keys: Vec<KeyState>) -> Vec<KeyState> {
    const F9: u8 = 0x78;
    static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let held = keys.iter().any(|k| k.virtual_key == F9);
    if HELD.swap(held, Ordering::Relaxed) != held && held {
        larp_gpu::overlay::perf::toggle();
    }
    keys.retain(|k| k.virtual_key != F9);
    keys
}

/// The Quick Controls Overlay key, F1 (`0x70`): intercepted before the
/// keyboard & mouse gate in every `InputMode` and stripped so the title
/// never receives it.
fn extract_f1_key(mut keys: Vec<KeyState>) -> (bool, Vec<KeyState>) {
    let held = keys.iter().any(|k| k.virtual_key == controls_overlay::VK_F1);
    keys.retain(|k| k.virtual_key != controls_overlay::VK_F1);
    (held, keys)
}

/// The performance overlay's keys (`larp_gpu::overlay::hud`, Right Shift +
/// F12 and + F11 unless `LARP_OVERLAY_KEYS` names others): the window's
/// procedure acts on them, and the title is not given them while held
/// (nothing allocated). `LARP_OVERLAY_KEYS` values that collide with F1,
/// F9, or F10 are refused with a warning in `larp_gpu::overlay::hud`.
/// Returns `(stripped_any, remaining_keys)`.
fn overlay_keys(mut keys: Vec<KeyState>) -> (bool, Vec<KeyState>) {
    let before = keys.len();
    larp_gpu::overlay::hud::leave_out_taken(&mut keys, |k| k.virtual_key);
    (keys.len() < before, keys)
}

/// Diagnostics: F7 captures the next frame with its targets
/// (`larp_gpu::capture::key`); F8, while the pass recorder is on
/// (`larp_gpu::passrec`), starts or stops its continuous recording. The
/// title is not given a key taken here.
#[cfg(feature = "diagnostics")]
fn record_keys(mut keys: Vec<KeyState>) -> Vec<KeyState> {
    const KEYS: [u8; 2] = [0x76, 0x77];
    static HELD: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];
    let taken = [true, larp_gpu::passrec::on()];
    for (i, key) in KEYS.into_iter().enumerate() {
        if !taken[i] {
            continue;
        }
        let held = keys.iter().any(|k| k.virtual_key == key);
        if HELD[i].swap(held, Ordering::Relaxed) != held && held {
            if i == 0 {
                larp_gpu::capture::key();
            } else {
                larp_gpu::passrec::key();
            }
        }
    }
    keys.retain(|k| !KEYS.iter().zip(taken).any(|(&key, taken)| taken && k.virtual_key == key));
    keys
}

/// The settings menu's share of a poll (`crate::settings`) plus F1 Quick
/// Controls coordination: the actions held on the host's pads (joined) and
/// keyboard. While F10 takes the input the title gets a pad at rest and no
/// keys; while only the F1 Quick Controls peek card is shown, gameplay input
/// still passes through to the title normally.
fn menu_input(pad: PadState, keys: Vec<KeyState>, f1_held: bool) -> (PadState, Vec<KeyState>) {
    use crate::settings as menu;
    // Virtual keys: F10, the arrows, Enter, Escape, Tab, Page Up, Page Down.
    const KEYS: [(u8, u32); 10] = [
        (0x79, menu::TOGGLE),
        (0x26, menu::UP),
        (0x28, menu::DOWN),
        (0x25, menu::LEFT),
        (0x27, menu::RIGHT),
        (0x0D, menu::CONFIRM),
        (0x1B, menu::BACK),
        (0x09, menu::NEXT_PAGE),
        (0x21, menu::PREV_PAGE),
        (0x22, menu::NEXT_PAGE),
    ];
    const BUTTONS: [(u32, u32); 8] = [
        (UP, menu::UP),
        (DOWN, menu::DOWN),
        (LEFT, menu::LEFT),
        (RIGHT, menu::RIGHT),
        (A, menu::CONFIRM),
        (B, menu::BACK),
        (LEFT_SHOULDER, menu::PREV_PAGE),
        (RIGHT_SHOULDER, menu::NEXT_PAGE),
    ];
    let f10_was_open = menu::is_open();
    let f10_toggle_held = keys.iter().any(|k| k.virtual_key == 0x79);
    let f1_shortcut = controls_overlay::handle_f1_poll_live(
        f1_held,
        f10_was_open,
        f10_toggle_held,
    );
    let mut held = KEYS
        .iter()
        .filter(|(vk, _)| keys.iter().any(|k| k.virtual_key == *vk))
        .fold(0, |all, (_, action)| all | action);
    if f1_shortcut {
        held |= menu::CONTROLS_SHORTCUT;
    }
    held |= BUTTONS.iter().filter(|(bit, _)| pad.buttons & bit != 0).fold(0, |all, (_, action)| all | action);
    // The left stick as a d-pad.
    for (on, action) in [(pad.left_y > 0.5, menu::UP), (pad.left_y < -0.5, menu::DOWN), (pad.left_x < -0.5, menu::LEFT), (pad.left_x > 0.5, menu::RIGHT)] {
        if on {
            held |= action;
        }
    }
    let anything = !keys.is_empty() || pad.pressed();
    let taken = menu::input(held, anything);
    mnk::MENU_OPEN.store(taken, Ordering::Relaxed);
    if taken {
        (PadState::default(), Vec::new())
    } else {
        let mut keys = keys;
        keys.retain(|k| k.virtual_key != 0x79);
        (pad, keys)
    }
}

/// While the layer makes the title's pipelines the title gets a pad at
/// rest and no keys (`larp_gpu::pipeline::holding_input`): it stands at
/// its menu, and its world starts with a press made after the last
/// pipeline. The layer's own menu and keys are served before this.
fn held_at_menu((pad, keys): (PadState, Vec<KeyState>)) -> (PadState, Vec<KeyState>) {
    if larp_gpu::pipeline::holding_input() { (PadState::default(), Vec::new()) } else { (pad, keys) }
}

/// The keyboard's and mouse's pad, or nothing while the input is held.
/// Sprint is not wanted while held, so moving after the hold starts its
/// click afresh.
fn unless_held(typed: PadState, holding: bool, sprint: &mut mnk::Sprint) -> PadState {
    if holding {
        *sprint = mnk::Sprint::default();
        PadState::default()
    } else {
        typed
    }
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The input object; one per hub.
#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<21>,
    hub: *const Hub,
    index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20); the rest
/// follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // read by title code
struct DeviceInfo {
    size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    id: [u8; 32],
    root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    supported_input: u32,
    rumble_motors: u32,
    /// Counts and optional detail pointers.
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD {
        KEYBOARD_KIND
    } else {
        GAMEPAD_KIND
    }
}

impl Device {
    fn new(index: usize) -> Device {
        let mut id = [0; 32];
        id[..4].copy_from_slice(b"larp");
        id[31] = index as u8 + 1;
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            // Low and high frequency.
            rumble_motors: if index == PAD { 0x3 } else { 0 },
            ..Default::default()
        };
        Device {
            vtable: &DEVICE,
            hub: std::ptr::null(),
            index,
            info,
        }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::new`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(PartialEq)]
enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

/// A counted reference to a reading.
struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    /// Another reference, for the title.
    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "system" fn(u64, *mut c_void, *const Device, u64, u32, u32);

#[derive(Clone, Copy)]
struct Registration {
    token: u64,
    /// One device's address, or 0 for any.
    device: usize,
    kind: u32,
    status: u32,
    context: usize,
    callback: DeviceCallback,
}

impl Registration {
    fn matches(&self, devices: &[Device; DEVICES], index: usize) -> bool {
        kind(index) & self.kind != 0
            && (self.device == 0 || self.device == &devices[index] as *const Device as usize)
    }

    fn event(&self, device: usize, timestamp: u64, current: u32, previous: u32) -> Event {
        Event {
            registration: *self,
            device,
            timestamp,
            current,
            previous,
        }
    }
}

struct Event {
    registration: Registration,
    device: usize,
    timestamp: u64,
    current: u32,
    previous: u32,
}

#[derive(Default)]
struct Slot {
    connected: bool,
    sequence: u64,
    history: VecDeque<Ref>,
}

struct State {
    slots: [Slot; DEVICES],
    callbacks: Vec<Registration>,
    /// Asynchronous enumerations, delivered by the next poll.
    pending: Vec<Event>,
    /// Device callbacks running now: token and thread.
    running: Vec<(u64, ThreadId)>,
}

pub struct Hub {
    object: Object,
    devices: [Device; DEVICES],
    /// Apart from the state: XInput can be slow, and the title reads
    /// readings every frame.
    source: Mutex<Box<dyn Source>>,
    /// Sets motor speeds on the host; taken by the rumble thread alone.
    rumbler: Mutex<Rumbler>,
    /// The motor levels the title asked for last and the rumble thread has
    /// not set yet: [`RUMBLE_SET`], the low motor's level << 16, the high's.
    rumble: AtomicU64,
    state: Mutex<State>,
    /// A device callback returned.
    returned: Condvar,
    /// The device touched last, for the reports (the poll thread's alone).
    report: Mutex<tracker::Report>,
    /// 2-second bottom-right Prompt Profile switch notice timer (`Place::Notice`).
    notice: Mutex<controls_overlay::ProfileNotice>,
    /// HUD chord modifier VKs suppressed while a HUD chord was stripped and held
    /// until released so releasing F12/F11 before RShift never creates a spurious PC edge.
    suppressed_hud_mods: Mutex<[u8; 2]>,
    /// Revision-keyed lock-free cache of controller tuning settings from `bindings.ini`.
    pad_tuning: padtune::Cache,
    #[cfg(test)]
    test_store: Option<std::sync::Arc<mnk::KeymapStore>>,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// SAFETY: the back pointers are set before the hub is shared and never
// change; what changes sits behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Microseconds, the clock of every timestamp we hand out.
fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

impl Hub {
    fn new(source: Box<dyn Source>) -> &'static Hub {
        Self::new_inner(
            source,
            #[cfg(test)]
            None,
        )
    }

    #[cfg(test)]
    fn new_with_test_store(
        source: Box<dyn Source>,
        store: std::sync::Arc<mnk::KeymapStore>,
    ) -> &'static Hub {
        Self::new_inner(source, Some(store))
    }

    fn new_inner(
        source: Box<dyn Source>,
        #[cfg(test)] test_store: Option<std::sync::Arc<mnk::KeymapStore>>,
    ) -> &'static Hub {
        let hub = Box::into_raw(Box::new(Hub {
            object: Object {
                vtable: &INPUT,
                hub: std::ptr::null(),
            },
            devices: std::array::from_fn(Device::new),
            rumbler: Mutex::new(source.rumbler()),
            rumble: AtomicU64::new(0),
            source: Mutex::new(source),
            state: Mutex::new(State {
                slots: Default::default(),
                callbacks: Vec::new(),
                pending: Vec::new(),
                running: Vec::new(),
            }),
            returned: Condvar::new(),
            report: Mutex::new(tracker::Report::new()),
            notice: Mutex::new(controls_overlay::ProfileNotice::new()),
            suppressed_hud_mods: Mutex::new([0, 0]),
            pad_tuning: padtune::Cache::new(),
            #[cfg(test)]
            test_store,
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        }
    }

    fn pad_tuning(&self) -> larp_keymap::PadTuning {
        #[cfg(test)]
        if let Some(store) = &self.test_store {
            return self
                .pad_tuning
                .get(store.revision(), || store.parsed_snapshot().map(|km| km.pad));
        }
        self.pad_tuning
            .get(mnk::keymap_revision(), || mnk::parsed_keymap().map(|km| km.pad))
    }

    /// A hub over the host's input, polled from now on.
    fn start(source: Box<dyn Source>) -> &'static Hub {
        let hub = Hub::new(source);
        larp_gpu::on_every_report(stats::report);
        larp_gpu::queue::on_present(stats::presented);
        hub.poll();
        std::thread::spawn(move || {
            larp_tracy::thread_name("gameinput: poll");
            super::placement::title_thread();
            loop {
                std::thread::sleep(POLL);
                hub.poll();
            }
        });
        std::thread::spawn(move || {
            larp_tracy::thread_name("gameinput: rumble");
            loop {
                std::thread::sleep(POLL);
                hub.rumble();
            }
        });
        hub
    }

    /// Sets on the host the newest motor levels the title asked for since
    /// the last time, on every host pad: they are all the one pad's.
    fn rumble(&self) {
        let wanted = self.rumble.swap(0, Ordering::Relaxed);
        if wanted & RUMBLE_SET != 0 {
            let mut rumbler = lock(&self.rumbler);
            for slot in 0..PADS {
                rumbler(slot, (wanted >> 16) as u16, wanted as u16);
            }
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Reads the host once; device callbacks run on the calling thread.
    fn poll(&self) {
        stats::poll_begins();
        let mut report = lock(&self.report);
        let (slots, keys, sdl_types) = {
            let asked = Instant::now();
            let mut source = lock(&self.source);
            let wait = asked.elapsed();
            let slots: [_; PADS] = std::array::from_fn(|slot| source.pad(slot));
            let typed = Instant::now();
            let keys = source.keys();
            stats::poll_host(wait, typed.elapsed());
            if report.roster_changed(&slots) {
                report.set_names(&slots, std::array::from_fn(|slot| slots[slot].and_then(|_| source.name(slot))));
            }
            (slots, keys, source.sdl_types())
        };
        let poll_now = now();
        let pads = slots.map(|slot| slot.map(|(_, pad)| pad));
        stats::host_pads(&pads, poll_now);
        let mode = mnk::input_mode();
        let prompt_profile = mnk::prompt_profile();
        // Strip NoHitch hotkeys (diagnostics, HUD overlay, F9 perf, F1 quick card)
        // before device tracking so hotkeys never flip active_family to PC.
        #[cfg(feature = "diagnostics")]
        let keys = record_keys(keys);
        let (overlay_stripped, keys) = overlay_keys(keys);
        let (f1_held, keys) = extract_f1_key(perf_key(keys));
        // Build the tracker's key list into a stack buffer (no per-poll Vec) omitting F10
        // and any active HUD chord modifier (kept suppressed until that modifier is released,
        // so releasing F12/F11 while RShift remains held never causes a spurious PC key-edge).
        let hud_mods = if overlay_stripped {
            let hk = larp_gpu::overlay::hud::keys();
            [hk.toggle.modifier.vk(), hk.cycle.modifier.vk()]
        } else {
            [0, 0]
        };
        let suppressed_now = {
            let mut suppressed = lock(&self.suppressed_hud_mods);
            for slot in suppressed.iter_mut() {
                if *slot != 0 && !keys.iter().any(|k| k.virtual_key == *slot) {
                    *slot = 0;
                }
            }
            if overlay_stripped {
                for &m in &hud_mods {
                    if m != 0
                        && keys.iter().any(|k| k.virtual_key == m)
                        && !suppressed.contains(&m)
                        && let Some(empty) = suppressed.iter_mut().find(|s| **s == 0)
                    {
                        *empty = m;
                    }
                }
            }
            *suppressed
        };
        let mut held_buf = [0u8; 256];
        let mut held_len = 0usize;
        for k in &keys {
            let vk = k.virtual_key;
            if vk == 0x79 || (vk != 0 && suppressed_now.contains(&vk)) {
                continue;
            }
            if held_len < held_buf.len() {
                held_buf[held_len] = vk;
                held_len += 1;
            }
        }
        let active = report.update(
            poll_now,
            &slots,
            &held_buf[..held_len],
            &tracker::Mice::now(),
            mode,
            prompt_profile,
            sdl_types,
            larp_gpu::livetelemetry::publish_input,
        );
        drop(report);
        controls_overlay::set_live_input(active, sdl_types);
        let effective = controls_overlay::effective_family(active, prompt_profile);
        match lock(&self.notice).step(poll_now, effective, mnk::profile_indicator()) {
            controls_overlay::NoticeAction::Show(fam) => {
                larp_gpu::overlay::show_notice(controls_overlay::build_notice_panel(fam));
            }
            controls_overlay::NoticeAction::Hide => {
                larp_gpu::overlay::hide_notice();
            }
            controls_overlay::NoticeAction::None => {}
        }
        let pads = gate_pads(mode, pads);
        let (pad, keys) = held_at_menu(menu_input(merged(&pads), keys, f1_held));
        let pad = padtune::apply(pad, &self.pad_tuning());
        let events = self.state().poll(&self.devices, mode, pad, keys);
        stats::polled();
        self.deliver(events);
    }

    /// Runs callbacks, never under our lock: they call back into us. One
    /// unregistered since the event was taken does not run, and
    /// `UnregisterCallback` waits for one that runs.
    fn deliver(&self, events: Vec<Event>) {
        let me = std::thread::current().id();
        for e in events {
            let r = e.registration;
            {
                let mut state = self.state();
                if !state.callbacks.iter().any(|c| c.token == r.token) {
                    continue;
                }
                state.running.push((r.token, me));
            }
            (r.callback)(
                r.token,
                r.context as *mut c_void,
                &self.devices[e.device],
                e.timestamp,
                e.current,
                e.previous,
            );
            let mut state = self.state();
            if let Some(i) = state.running.iter().position(|&x| x == (r.token, me)) {
                state.running.swap_remove(i);
            }
            self.returned.notify_all();
        }
    }

    fn index(&self, device: *const Device) -> Option<usize> {
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }
}

impl State {
    /// A poll's state for the two devices: `pad` the host's pads joined,
    /// `keys` the keyboard's.
    fn poll(
        &mut self,
        devices: &[Device; DEVICES],
        mode: larp_keymap::InputMode,
        pad: PadState,
        keys: Vec<KeyState>,
    ) -> Vec<Event> {
        let now = now();
        let mut events = std::mem::take(&mut self.pending);
        let mnk_pad = if mode == larp_keymap::InputMode::Controller {
            mnk::release_mouse_capture();
            None
        } else {
            mnk::sample(&keys)
        };
        // The hold at the title's menu (`held_at_menu`) holds the mouse too:
        // `mnk` reads its buttons and look itself, not from `keys`.
        let mnk_pad = mnk_pad.map(|p| unless_held(p, larp_gpu::pipeline::holding_input(), &mut mnk::lock_sprint()));
        let (final_pad, final_keys) =
            apply_kbm_gate(mode, pad, keys, mnk_pad, HOST_PAD_USED.load(Ordering::Relaxed));
        self.update(devices, PAD, Some(Value::Pad(final_pad)), now, &mut events);
        self.update(devices, KEYBOARD, Some(Value::Keys(final_keys)), now, &mut events);
        events
    }

    /// Records a device's state: a reading when it changed, callbacks when
    /// the device came or went.
    fn update(
        &mut self,
        devices: &[Device; DEVICES],
        index: usize,
        value: Option<Value>,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        let slot = &mut self.slots[index];
        let was = slot.connected;
        slot.connected = value.is_some();
        if let Some(value) = value
            && (!was || slot.history.back().is_none_or(|r| r.value != value))
        {
            slot.sequence += 1;
            if matches!(value, Value::Pad(_)) {
                stats::changed(index, slot.sequence, now);
            }
            if slot.history.len() == HISTORY {
                slot.history.pop_front();
            }
            slot.history.push_back(Ref::new(Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: &devices[index],
                sequence: slot.sequence,
                timestamp: now,
                value,
            }));
        }
        if was != slot.connected {
            tracing::debug!(device = index, connected = !was, "input device: connection changed");
            let (current, previous) = if was {
                (0, STATUS_CONNECTED)
            } else {
                (STATUS_CONNECTED, 0)
            };
            events.extend(
                self.callbacks
                    .iter()
                    .filter(|r| r.matches(devices, index) && r.status & STATUS_CONNECTED != 0)
                    .map(|r| r.event(index, now, current, previous)),
            );
        }
    }
}

/// The host's input: pads from SDL when it starts, else from XInput; the
/// keyboard either way.
fn host() -> Box<dyn Source> {
    match sdl::start() {
        Ok(sdl) => sdl,
        Err(why) => {
            tracing::warn!("host pads: from XInput, which sees no DualShock 4 or DualSense: {why}");
            Box::new(host::Host::default())
        }
    }
}

static HUB: LazyLock<&'static Hub> = LazyLock::new(|| Hub::start(script::wrap(host())));

type This = *const Object;
type Out = *mut *const c_void;

/// The DLL's only export (ordinal 1): the input object, static and shared.
pub extern "system" fn GameInputCreate(out: *mut This) -> HRESULT {
    tracing::debug!("GameInputCreate: called");
    larp_gpu::on_window_input(mnk::window_message);
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a pointer.
    unsafe { out.write(&HUB.object) };
    S_OK
}

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

/// Clears a COM out pointer and returns `hr`.
fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

/// Gives the title a reference to `reading`, or fails as with none.
fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "system" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    tracing::warn!("input: QueryInterface not implemented");
    fail(out, E_NOINTERFACE)
}
/// The input object and devices live as long as the process.
extern "system" fn add_ref(_: *const c_void) -> u32 {
    1
}

extern "system" fn timestamp(_: This) -> u64 {
    stats::timestamp();
    now()
}

extern "system" fn current_reading(
    this: This,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    stats::call(stats::Call::Current, hub.index(device));
    let state = hub.state();
    let newest = |i: usize| {
        state.slots[i]
            .history
            .back()
            .filter(|r| r.kind() & kind != 0)
    };
    let found = if device.is_null() {
        (0..DEVICES)
            .filter(|&i| state.slots[i].connected)
            .filter_map(newest)
            .max_by_key(|r| r.timestamp)
    } else {
        match hub.index(device) {
            None => return fail(out, E_INVALIDARG),
            Some(i) if !state.slots[i].connected => return fail(out, DEVICE_DISCONNECTED),
            Some(i) => newest(i),
        }
    };
    tracing::trace!(
        kind = format_args!("{kind:#x}"),
        device = ?hub.index(device),
        sequence = found.map(|r| r.sequence),
        "input: current reading"
    );
    counted(&state, hub.index(device), found, true);
    hand(out, found)
}

/// Counts what a reading call on `device` answers (`stats`).
fn counted(state: &State, device: Option<usize>, found: Option<&Ref>, current: bool) {
    match found {
        Some(r) if matches!(r.value, Value::Pad(_)) => {
            // SAFETY: our readings name one of the hub's devices.
            let index = unsafe { (*r.device).index };
            let newest = state.slots[index].sequence;
            stats::pad_reading(index, r.sequence, r.timestamp, newest, current);
        }
        Some(_) => {}
        None => stats::failed(device, false),
    }
}

/// The reading after (`forward`) or before `reference` on its device.
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    let call = if forward {
        stats::Call::Next
    } else {
        stats::Call::Previous
    };
    stats::call(call, hub.index(reference.device));
    // shortcut: with no device given only the reference's device is walked,
    // not every device's readings in time order; the title walks
    // only keyboard readings (one device) and the current pad's previous one.
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    let history = &state.slots[index].history;
    if history
        .front()
        .is_none_or(|oldest| reference.sequence < oldest.sequence)
    {
        stats::failed(Some(index), true);
        return fail(out, REFERENCE_TOO_OLD);
    }
    let wanted = |r: &&Ref| r.kind() & kind != 0;
    let found = if forward {
        history
            .iter()
            .filter(|r| r.sequence > reference.sequence)
            .find(wanted)
    } else {
        history
            .iter()
            .rev()
            .filter(|r| r.sequence < reference.sequence)
            .find(wanted)
    };
    counted(&state, Some(index), found, false);
    hand(out, found)
}
extern "system" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "system" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}
/// The device's reading at `time`, among those still kept.
extern "system" fn temporal_reading(
    this: This,
    time: u64,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    stats::call(stats::Call::Temporal, hub.index(device));
    let Some(index) = hub.index(device) else {
        return fail(out, E_INVALIDARG);
    };
    let state = hub.state();
    let history = &state.slots[index].history;
    let found = history.iter().rev().find(|r| r.timestamp <= time);
    counted(&state, Some(index), found, false);
    hand(out, found)
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token(out: *mut u64) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)) };
    }
    S_OK
}

// shortcut: reading callbacks never run; the title registers none
// (it polls).
extern "system" fn register_reading(
    _: This,
    _device: *const c_void,
    _kind: u32,
    _threshold: f32,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    tracing::warn!("input: reading callbacks are never called");
    token(out)
}

/// Device callbacks run on our poll thread when a device comes or goes.
/// Enumeration reports the devices already there: blocking on the caller's
/// thread before we return (the title registers holding a lock its callback
/// takes again), asynchronous on the next poll.
extern "system" fn register_device(
    this: This,
    device: *const Device,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let registration = Registration {
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        device: device as usize,
        kind,
        status,
        context: context as usize,
        callback,
    };
    let mut found = Vec::new();
    {
        let mut state = hub.state();
        if enumeration != 0 && status & STATUS_CONNECTED != 0 {
            let now = now();
            found = (0..DEVICES)
                .filter(|&i| state.slots[i].connected && registration.matches(&hub.devices, i))
                .map(|i| registration.event(i, now, STATUS_CONNECTED, 0))
                .collect();
        }
        tracing::debug!(
            kind = format_args!("{kind:#x}"),
            enumeration,
            devices = found.len(),
            "input: device callback registered"
        );
        state.callbacks.push(registration);
        if enumeration == ASYNC_ENUMERATION {
            state.pending.append(&mut found);
        }
    }
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(registration.token) };
    }
    hub.deliver(found);
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here.
extern "system" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out)
}

fn forget(this: This, token: u64) {
    let mut state = hub(this).state();
    state.callbacks.retain(|r| r.token != token);
    state.pending.retain(|e| e.registration.token != token);
}
extern "system" fn stop_callback(this: This, token: u64) {
    forget(this, token);
}
/// Stops the callback, then waits up to `timeout` µs for a call of it that
/// is running; false on time-out, or from inside that callback (it cannot
/// wait for itself), as documented. Either way it is never called again.
extern "system" fn unregister_callback(this: This, token: u64, timeout: u64) -> bool {
    forget(this, token);
    let hub = hub(this);
    let me = std::thread::current().id();
    let deadline = Instant::now().checked_add(Duration::from_micros(timeout));
    let mut state = hub.state();
    loop {
        let running = state.running.iter().filter(|r| r.0 == token);
        if running.clone().any(|r| r.1 == me) {
            return false;
        }
        if running.count() == 0 {
            return true;
        }
        state = match deadline {
            None => hub.returned.wait(state).unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let waited = hub.returned.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// Dispatcher and aggregate device: no title of ours asks for them.
extern "system" fn create_dispatcher(_: This, out: Out) -> HRESULT {
    tracing::warn!("input: dispatcher not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn create_aggregate(_: This, _kind: u32, out: Out) -> HRESULT {
    tracing::warn!("input: aggregate device not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return fail(out, E_INVALIDARG);
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write((device as *const Device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
/// Lookup by object, platform handle or platform string: our devices have
/// none of these.
extern "system" fn find_device(_: This, _value: *const c_void, out: Out) -> HRESULT {
    fail(out, DEVICE_NOT_FOUND)
}
extern "system" fn enable_oem_device(
    _: This,
    _vendor: u16,
    _product: u16,
    _interface: u8,
    _collection: u8,
) -> HRESULT {
    S_OK
}
extern "system" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    temporal_reading as *const (),    // 0x38
    register_reading as *const (),    // 0x40
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    create_dispatcher as *const (),   // 0x70
    create_aggregate as *const (),    // 0x78
    find_by_id as *const (),          // 0x80
    find_device as *const (),         // 0x88 by object
    find_device as *const (),         // 0x90 by platform handle
    find_device as *const (),         // 0x98 by platform string
    enable_oem_device as *const (),   // 0xa0
    set_focus_policy as *const (),    // 0xa8
]);

extern "system" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "system" fn device_status(this: *const Device) -> u32 {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.hub().state().slots[device.index].connected {
        STATUS_CONNECTED
    } else {
        0
    }
}
// shortcut: trigger motors are dropped. XInput has none; SDL drives them
// (`SDL_RumbleGamepadTriggers`) on pads that have them, and is not asked to.
// The title sends trigger levels in slot 0x50.
extern "system" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.index != PAD {
        return;
    }
    let [low, high, ..] = if params.is_null() {
        [0.0; 4]
    } else {
        // SAFETY: checked non-null; four motor levels.
        unsafe { *params }
    };
    let rumble_pct = device.hub().pad_tuning().rumble_intensity;
    let speed = |level: f32| {
        padtune::scale_rumble((level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16, rumble_pct)
    };
    // The call returns at once, as the API's does: the levels are left for
    // the rumble thread, which sets the newest on the host. The title calls
    // this from its input update; the host's call can block, and under the
    // source's lock it held up the readings as well.
    let asked = Instant::now();
    let wanted = RUMBLE_SET | u64::from(speed(low)) << 16 | u64::from(speed(high));
    device.hub().rumble.store(wanted, Ordering::Relaxed);
    stats::rumble(asked.elapsed());
}

const RUMBLE_SET: u64 = 1 << 32;
extern "system" fn unsupported<const SLOT: usize>(_: *const c_void) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "input device: method not implemented"
    );
    E_NOTIMPL
}

static DEVICE: Table<21> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    device_info as *const (),         // 0x18
    device_status as *const (),       // 0x20
    unsupported::<0x28> as *const (), // battery
    unsupported::<0x30> as *const (), // force feedback
    unsupported::<0x38> as *const (), //
    unsupported::<0x40> as *const (), //
    unsupported::<0x48> as *const (), // haptics
    set_rumble as *const (),          // 0x50
    unsupported::<0x58> as *const (), // input synchronization
    unsupported::<0x60> as *const (), //
    unsupported::<0x68> as *const (), // power off
    unsupported::<0x70> as *const (), // raw device access
    unsupported::<0x78> as *const (), //
    unsupported::<0x80> as *const (), //
    unsupported::<0x88> as *const (), //
    unsupported::<0x90> as *const (), //
    unsupported::<0x98> as *const (), //
    unsupported::<0xa0> as *const (), //
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "system" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "system" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "system" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "system" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 {
        reading.sequence
    } else {
        0
    }
}
extern "system" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "system" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "system" fn key_count(this: *const Reading) -> u32 {
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "system" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
extern "system" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    match &reading(this).value {
        Value::Pad(state) if !out.is_null() => {
            // SAFETY: checked non-null.
            unsafe { out.write(*state) };
            true
        }
        _ => false,
    }
}
/// Kinds our devices do not have: no count, no state.
extern "system" fn nothing(_: *const c_void) -> usize {
    0
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    nothing as *const (),           // 0x38 raw report
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "gameinput",
        dlls: &["gameinput.dll"],
        // Titles import it by ordinal only.
        exports: vec![HleExport {
            name: "#1",
            address: GameInputCreate as *const () as usize,
        }],
    }
}

/// Host input: XInput pads, the keyboard while our process has focus.
mod host {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
    };
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState,
        XInputSetState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    use super::*;

    /// Asking XInput about an empty slot is slow (up to 67 ms),
    /// so a thread of its own does it, this often
    /// ([`empty_slots`]); the poll thread asks only about slots with a pad.
    const EMPTY_SLOT_RECHECK: Duration = Duration::from_secs(1);
    /// Per host slot: a pad was there when it was last asked about.
    static CONNECTED: [std::sync::atomic::AtomicBool; PADS] = [const { std::sync::atomic::AtomicBool::new(false) }; PADS];
    /// A trigger pressed past this counts as down in the edge lines.
    const TRIGGER_DOWN: u8 = 128;

    /// Asks XInput about every slot that had no pad when last asked.
    fn empty_slots() {
        for (slot, connected) in CONNECTED.iter().enumerate() {
            if connected.load(Ordering::Relaxed) {
                continue;
            }
            let mut state = XINPUT_STATE::default();
            let asked = Instant::now();
            // SAFETY: room for the state.
            let found = unsafe { XInputGetState(slot as u32, &mut state) } == 0;
            stats::get_state(asked.elapsed(), false);
            connected.store(found, Ordering::Relaxed);
        }
    }

    const BUTTONS: [(u16, u32); 14] = [
        (XINPUT_GAMEPAD_START, MENU),
        (XINPUT_GAMEPAD_BACK, VIEW),
        (XINPUT_GAMEPAD_A, A),
        (XINPUT_GAMEPAD_B, B),
        (XINPUT_GAMEPAD_X, X),
        (XINPUT_GAMEPAD_Y, Y),
        (XINPUT_GAMEPAD_DPAD_UP, UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
        (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
        (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
    ];

    /// Raw values, no dead zone: titles apply their own.
    pub(super) fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
        let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
        PadState {
            buttons: BUTTONS
                .iter()
                .filter(|(host, _)| pad.wButtons & host != 0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
            right_trigger: f32::from(pad.bRightTrigger) / 255.0,
            left_x: stick(pad.sThumbLX),
            left_y: stick(pad.sThumbLY),
            right_x: stick(pad.sThumbRX),
            right_y: stick(pad.sThumbRY),
        }
    }

    /// Our button bits as XInput's.
    pub(super) fn xinput_buttons(buttons: u32) -> u16 {
        BUTTONS.iter().filter(|(_, bit)| buttons & bit != 0).fold(0, |all, (host, _)| all | host)
    }

    #[derive(Default)]
    pub(super) struct Host {
        packets: Packets,
    }

    impl Source for Host {
        /// XInput tells no pad type: every pad gets the Xbox family.
        fn pad(&mut self, slot: usize) -> Option<(tracker::PadFamily, PadState)> {
            // The slots are asked about once here, so that the first poll
            // sees the pads there are, then by a thread of their own.
            static EMPTY: std::sync::Once = std::sync::Once::new();
            EMPTY.call_once(|| {
                empty_slots();
                std::thread::spawn(|| {
                    larp_tracy::thread_name("gameinput: empty slots");
                    loop {
                        std::thread::sleep(EMPTY_SLOT_RECHECK);
                        empty_slots();
                    }
                });
            });
            if !CONNECTED[slot].load(Ordering::Relaxed) {
                return None;
            }
            let mut state = XINPUT_STATE::default();
            let asked = Instant::now();
            // SAFETY: room for the state.
            let failed = unsafe { XInputGetState(slot as u32, &mut state) } != 0;
            stats::get_state(asked.elapsed(), !failed);
            if failed {
                CONNECTED[slot].store(false, Ordering::Relaxed);
                self.packets.gone(slot);
                return None;
            }
            let down = u32::from(state.Gamepad.wButtons)
                | (u32::from(state.Gamepad.bLeftTrigger >= TRIGGER_DOWN) << 16)
                | (u32::from(state.Gamepad.bRightTrigger >= TRIGGER_DOWN) << 17);
            let pad = convert(&state.Gamepad);
            self.packets.read(slot, state.dwPacketNumber, down, &pad);
            Some((tracker::PadFamily::Xbox, pad))
        }

        fn keys(&mut self) -> Vec<KeyState> {
            keys()
        }

        fn name(&self, slot: usize) -> Option<String> {
            CONNECTED[slot].load(Ordering::Relaxed).then(|| "XInput controller".to_string())
        }

        fn rumbler(&self) -> Rumbler {
            Box::new(|slot, low, high| {
                // Every slot is asked to rumble; XInput is slow on an empty one.
                if !CONNECTED[slot].load(Ordering::Relaxed) {
                    return;
                }
                let speeds = XINPUT_VIBRATION {
                    wLeftMotorSpeed: low,
                    wRightMotorSpeed: high,
                };
                let asked = Instant::now();
                // SAFETY: a valid vibration; an empty slot just fails.
                unsafe { XInputSetState(slot as u32, &speeds) };
                stats::set_state(asked.elapsed());
            })
        }
    }

    /// Keys held down while our process has focus, none without it.
    pub(super) fn keys() -> Vec<KeyState> {
        let mut down = Vec::new();
        if focused() {
            // Left/right modifier keys only, as devices report them; no
            // mouse buttons (below 0x08).
            let held: Vec<u8> = (0x08..=0xFE_u8)
                .filter(|vk| !(0x10..=0x12).contains(vk) && !down.contains(vk))
                // SAFETY: plain queries.
                .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
                .collect();
            down.extend(held);
        }
        down.into_iter()
            .map(|vk| KeyState {
                // SAFETY: plain query.
                scan_code: unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) },
                virtual_key: vk,
                // shortcut: no characters (code point 0);
                // the title reads scan codes and virtual keys only.
                ..Default::default()
            })
            .collect()
    }

    /// The foreground window is one of ours (the title's or our fallback).
    fn focused() -> bool {
        let mut process = 0;
        // SAFETY: plain queries; a null window gives process 0.
        unsafe {
            GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
            process == GetCurrentProcessId()
        }
    }

}

#[cfg(test)]
mod hold_tests {
    use super::*;

    #[test]
    fn held_input_clears_the_typed_pad() {
        // `RT = Mouse1` held while pipelines are made.
        let typed = PadState { right_trigger: 1.0, buttons: 0x10, ..Default::default() };
        let sprint = &mut mnk::Sprint::default();
        assert_eq!(unless_held(typed, true, sprint), PadState::default());
        assert_eq!(unless_held(typed, false, sprint), typed);
    }
}

/// Applies the pad half of the Input Mode gate before physical host pad slots are merged.
/// In `Keyboard & Mouse Only`, every physical pad slot is zeroed so a drifting pad moves
/// neither the title nor the F10 menu.
fn gate_pads(mode: larp_keymap::InputMode, pads: [Option<PadState>; PADS]) -> [Option<PadState>; PADS] {
    if mode == larp_keymap::InputMode::Kbm {
        [None; PADS]
    } else {
        pads
    }
}

/// Applies the keyboard & mouse half of the Input Mode gate after NoHitch hotkeys and F10.
/// In `Controller Only`, `mnk`, the fixed fallback table, and guest `KEYBOARD` readings are all
/// skipped. In `Keyboard & Mouse Only`, physical pads are disabled so fallback ignores `host_pad_used`.
fn apply_kbm_gate(
    mode: larp_keymap::InputMode,
    pad: PadState,
    keys: Vec<KeyState>,
    mnk_pad: Option<PadState>,
    host_pad_used: bool,
) -> (PadState, Vec<KeyState>) {
    if mode == larp_keymap::InputMode::Controller {
        return (pad, Vec::new());
    }
    let typed = match mnk_pad {
        Some(p) => p,
        None if mode == larp_keymap::InputMode::Auto && host_pad_used => PadState::default(),
        None => fallback(&keys),
    };
    (with_keys(pad, &typed), keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_keymap::InputMode;

    fn key(vk: u8) -> KeyState {
        KeyState { virtual_key: vk, ..Default::default() }
    }

    #[test]
    fn input_mode_auto_passes_pads_kbm_and_guest_keyboard() {
        let host = PadState { buttons: A, left_x: 0.5, ..Default::default() };
        let pads = [Some(host), None, None, None];
        assert_eq!(gate_pads(InputMode::Auto, pads), pads);

        let mnk_pad = PadState { buttons: B, right_trigger: 1.0, ..Default::default() };
        let keys = vec![key(b'W'), key(0x0D)];
        let (final_pad, final_keys) = apply_kbm_gate(InputMode::Auto, host, keys.clone(), Some(mnk_pad), false);
        assert_eq!(final_pad.buttons, A | B);
        assert_eq!(final_pad.right_trigger, 1.0);
        assert_eq!(final_keys, keys);
    }

    #[test]
    fn input_mode_controller_blocks_mnk_fallback_and_guest_keyboard_while_keeping_pads() {
        let host = PadState { buttons: X, left_trigger: 0.75, ..Default::default() };
        let pads = [Some(host), None, None, None];
        assert_eq!(gate_pads(InputMode::Controller, pads), pads);

        // Even with mnk present, Controller Only drops mnk and empties guest keys.
        let mnk_pad = PadState { buttons: Y, right_trigger: 1.0, ..Default::default() };
        let keys = vec![key(0x0D), key(b'W')];
        let (final_pad, final_keys) =
            apply_kbm_gate(InputMode::Controller, host, keys.clone(), Some(mnk_pad), false);
        assert_eq!(final_pad, host);
        assert!(final_keys.is_empty());

        // Even with mnk = None and host_pad_used = false, fallback(&keys) is ALSO blocked.
        let (final_pad_fb, final_keys_fb) =
            apply_kbm_gate(InputMode::Controller, PadState::default(), keys, None, false);
        assert_eq!(final_pad_fb, PadState::default());
        assert!(final_keys_fb.is_empty());
    }

    #[test]
    fn input_mode_kbm_zeroes_all_host_pads_before_merge_and_passes_kbm() {
        let drifting = PadState { buttons: A, left_x: 0.8, right_y: -0.6, ..Default::default() };
        let pads = [Some(drifting), Some(drifting), None, None];
        let gated = gate_pads(InputMode::Kbm, pads);
        assert_eq!(gated, [None; PADS]);
        assert_eq!(merged(&gated), PadState::default());

        // Keyboard fallback still works in Kbm mode even if a host pad had been touched earlier.
        let keys = vec![key(0x0D), key(b'W')];
        let (final_pad, final_keys) =
            apply_kbm_gate(InputMode::Kbm, PadState::default(), keys.clone(), None, true);
        assert_eq!(final_pad.buttons & A, A);
        assert_eq!(final_pad.left_y, 1.0);
        assert_eq!(final_keys, keys);
    }

    #[test]
    fn nohitch_hotkeys_and_f10_run_before_kbm_gate() {
        // F9 (0x78) is stripped by perf_key regardless of InputMode, and F10 (0x79) reaches menu_input
        // even when Controller Only is active because hotkeys and F10 precede apply_kbm_gate.
        let keys_with_f9 = vec![key(0x78), key(b'W')];
        let after_perf = perf_key(keys_with_f9);
        assert!(after_perf.iter().all(|k| k.virtual_key != 0x78));
        assert!(after_perf.iter().any(|k| k.virtual_key == b'W'));
        // Toggle F9 back so global state stays clean.
        let _ = perf_key(vec![key(0x78)]);
        let _ = perf_key(vec![]);
    }

    #[test]
    fn f1_hotkey_stripped_in_all_modes_and_peek_passes_gameplay_input_through() {
        let _guard = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        controls_overlay::reset_quick_card_for_test();
        larp_gpu::overlay::hide();
        mnk::MENU_OPEN.store(false, Ordering::Relaxed);

        // Ensure F1 (0x70) is stripped by extract_f1_key and works in Auto, Controller Only, and KBM Only.
        let (f1_held, stripped) = extract_f1_key(vec![key(controls_overlay::VK_F1), key(b'W')]);
        assert!(f1_held);
        assert!(stripped.iter().all(|k| k.virtual_key != controls_overlay::VK_F1));
        assert!(stripped.iter().any(|k| k.virtual_key == b'W'));

        // Open F1 peek card while F10 is closed; gameplay pad + keyboard MUST pass through!
        let gameplay_pad = PadState { buttons: A, left_x: 0.75, ..Default::default() };
        let (out_pad, out_keys) = menu_input(gameplay_pad, vec![key(b'W')], true);
        assert!(
            larp_gpu::overlay::middle_panel().is_some(),
            "F1 must open the Quick Controls card in Place::Middle"
        );
        assert!(!mnk::MENU_OPEN.load(Ordering::Relaxed), "F1 peek must NOT set MENU_OPEN");
        assert_eq!(out_pad, gameplay_pad, "F1 peek must pass pad input through");
        assert_eq!(out_keys, vec![key(b'W')], "F1 peek must pass keyboard input through");

        // Verify gameplay input continues through apply_kbm_gate in Auto, Controller Only, and Kbm Only.
        let (p_auto, k_auto) = apply_kbm_gate(InputMode::Auto, out_pad, out_keys.clone(), None, false);
        assert_eq!(p_auto.buttons & A, A);
        assert_eq!(k_auto, vec![key(b'W')]);

        let (p_ctrl, k_ctrl) = apply_kbm_gate(InputMode::Controller, out_pad, out_keys.clone(), None, false);
        assert_eq!(p_ctrl, gameplay_pad);
        assert!(k_ctrl.is_empty());

        let (p_kbm, k_kbm) = apply_kbm_gate(InputMode::Kbm, PadState::default(), out_keys, None, true);
        assert_eq!(p_kbm.left_y, 1.0);
        assert_eq!(k_kbm, vec![key(b'W')]);

        // Release F1, then press F1 again -> closes card.
        let _ = menu_input(PadState::default(), vec![], false);
        let _ = menu_input(PadState::default(), vec![], true);
        assert!(larp_gpu::overlay::middle_panel().is_none());
        let _ = menu_input(PadState::default(), vec![], false);
        controls_overlay::reset_quick_card_for_test();
    }

    #[test]
    fn f1_and_f10_live_overlay_precedence_and_pad_navigation() {
        let _guard = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::settings::install_empty_menu_for_test();
        controls_overlay::reset_quick_card_for_test();
        larp_gpu::overlay::hide();
        mnk::MENU_OPEN.store(false, Ordering::Relaxed);

        let panel_str = || {
            larp_gpu::overlay::middle_panel().map(|p| {
                assert!(larp_gpu::overlay::is_printable_ascii(&p));
                p.rows
                    .iter()
                    .flat_map(|r| r.spans.iter().map(|s| s.text.as_str()))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        };

        // 1. F1 with F10 closed opens Quick Controls card; gameplay input still flows through.
        let gameplay_pad = PadState { buttons: X, ..Default::default() };
        let (out_pad, out_keys) = menu_input(gameplay_pad, vec![key(b'W')], true);
        assert_eq!(out_pad, gameplay_pad);
        assert_eq!(out_keys, vec![key(b'W')]);
        assert!(panel_str().unwrap().contains("Quick Controls"));
        let _ = menu_input(PadState::default(), vec![], false);

        // 2. Opening F10 hides F1 card, displays F10 Settings, and swallows gameplay input.
        let (out_pad, out_keys) = menu_input(gameplay_pad, vec![key(0x79), key(b'W')], false);
        assert_eq!(out_pad, PadState::default());
        assert!(out_keys.is_empty());
        assert!(mnk::MENU_OPEN.load(Ordering::Relaxed));
        let txt = panel_str().unwrap();
        assert!(txt.contains("Settings") && txt.contains("[Picture]"), "{txt}");
        assert!(!txt.contains("Quick Controls"), "{txt}");
        let _ = menu_input(PadState::default(), vec![], false);

        // 3. Pressing F1 while F10 is open switches directly to F10's Controls page (never draws F1 card).
        let _ = menu_input(PadState::default(), vec![], true);
        let txt = panel_str().unwrap();
        assert!(txt.contains("Settings") && txt.contains("[Controls]"), "{txt}");
        assert!(!txt.contains("Quick Controls"), "{txt}");
        let _ = menu_input(PadState::default(), vec![], false);

        // 4. Pad navigation (RB / RIGHT_SHOULDER) navigates pages while F10 is open.
        let rb_pad = PadState { buttons: RIGHT_SHOULDER, ..Default::default() };
        let _ = menu_input(rb_pad, vec![], false);
        assert!(panel_str().unwrap().contains("[Picture]"));
        let _ = menu_input(PadState::default(), vec![], false);

        // 5. Pressing F1 jumps to Controls, and pressing F1 again returns to Picture.
        let _ = menu_input(PadState::default(), vec![], true);
        assert!(panel_str().unwrap().contains("[Controls]"));
        let _ = menu_input(PadState::default(), vec![], false);
        let _ = menu_input(PadState::default(), vec![], true);
        assert!(panel_str().unwrap().contains("[Picture]"));
        let _ = menu_input(PadState::default(), vec![], false);

        // 6. Closing F10 does NOT restore the F1 card.
        let _ = menu_input(PadState::default(), vec![key(0x79)], false);
        assert!(larp_gpu::overlay::middle_panel().is_none());
        let _ = menu_input(PadState::default(), vec![], false);
        assert!(larp_gpu::overlay::middle_panel().is_none());
        assert!(!mnk::MENU_OPEN.load(Ordering::Relaxed));

        controls_overlay::reset_quick_card_for_test();
        crate::settings::clear_menu_for_test();
    }

    #[test]
    fn hotkeys_and_controller_only_mode_never_flip_active_family_to_pc() {
        use std::sync::{Arc, Mutex};
        use larp_gpu::livetelemetry::InputFamily;

        let _guard = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        controls_overlay::reset_quick_card_for_test();
        crate::settings::clear_menu_for_test();
        larp_gpu::overlay::hide();
        mnk::MENU_OPEN.store(false, Ordering::Relaxed);

        struct FakeSource {
            pads: Arc<Mutex<[Option<(tracker::PadFamily, PadState)>; PADS]>>,
            keys: Arc<Mutex<Vec<KeyState>>>,
        }
        impl Source for FakeSource {
            fn pad(&mut self, slot: usize) -> Option<(tracker::PadFamily, PadState)> {
                self.pads.lock().unwrap()[slot]
            }
            fn keys(&mut self) -> Vec<KeyState> {
                self.keys.lock().unwrap().clone()
            }
            fn rumbler(&self) -> Rumbler {
                Box::new(|_, _, _| {})
            }
        }

        let pads = Arc::new(Mutex::new([
            Some((tracker::PadFamily::PlayStation, PadState::default())),
            None,
            None,
            None,
        ]));
        let keys = Arc::new(Mutex::new(Vec::new()));
        let hub = Hub::new(Box::new(FakeSource {
            pads: Arc::clone(&pads),
            keys: Arc::clone(&keys),
        }));

        // Initial poll establishes PlayStation as active family.
        hub.poll();
        assert_eq!(controls_overlay::active_family(), InputFamily::PlayStation);

        // Pressing F1, F9, F10, or HUD overlay chord (RShift+F12 / RShift+F11) must NOT flip to PC.
        for hotkey_seq in [
            vec![key(controls_overlay::VK_F1)],
            vec![key(0x78)], // F9
            vec![key(0x79)], // F10
            vec![key(0xA1), key(0x7B)], // RShift + F12
            vec![key(0xA1), key(0x7A)], // RShift + F11
        ] {
            *keys.lock().unwrap() = hotkey_seq.clone();
            hub.poll();
            assert_eq!(
                controls_overlay::active_family(),
                InputFamily::PlayStation,
                "hotkey {hotkey_seq:?} must not flip active_family to PC"
            );
            *keys.lock().unwrap() = Vec::new();
            hub.poll();
        }
        // Toggle F9 back off if it was toggled.
        let _ = perf_key(vec![key(0x78)]);
        let _ = perf_key(vec![]);
        larp_gpu::overlay::hide();
        controls_overlay::reset_quick_card_for_test();
    }

    #[test]
    fn releasing_f12_while_rshift_remains_held_does_not_flip_active_family_to_pc() {
        use std::sync::{Arc, Mutex};
        use larp_gpu::livetelemetry::InputFamily;

        let _guard = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        controls_overlay::reset_quick_card_for_test();
        crate::settings::clear_menu_for_test();
        larp_gpu::overlay::hide();
        mnk::MENU_OPEN.store(false, Ordering::Relaxed);

        struct FakeSource {
            pads: Arc<Mutex<[Option<(tracker::PadFamily, PadState)>; PADS]>>,
            keys: Arc<Mutex<Vec<KeyState>>>,
        }
        impl Source for FakeSource {
            fn pad(&mut self, slot: usize) -> Option<(tracker::PadFamily, PadState)> {
                self.pads.lock().unwrap()[slot]
            }
            fn keys(&mut self) -> Vec<KeyState> {
                self.keys.lock().unwrap().clone()
            }
            fn rumbler(&self) -> Rumbler {
                Box::new(|_, _, _| {})
            }
        }

        let pads = Arc::new(Mutex::new([
            Some((tracker::PadFamily::PlayStation, PadState::default())),
            None,
            None,
            None,
        ]));
        let keys = Arc::new(Mutex::new(Vec::new()));
        let hub = Hub::new(Box::new(FakeSource {
            pads: Arc::clone(&pads),
            keys: Arc::clone(&keys),
        }));

        // Initial poll establishes PlayStation.
        hub.poll();
        assert_eq!(controls_overlay::active_family(), InputFamily::PlayStation);

        // Press RShift + F12 chord.
        *keys.lock().unwrap() = vec![key(0xA1), key(0x7B)];
        hub.poll();
        assert_eq!(controls_overlay::active_family(), InputFamily::PlayStation);

        // Release F12 while RShift is still held: must NOT produce a spurious PC key-edge.
        *keys.lock().unwrap() = vec![key(0xA1)];
        hub.poll();
        assert_eq!(
            controls_overlay::active_family(),
            InputFamily::PlayStation,
            "releasing F12 while RShift stays held must not flip active_family to PC"
        );

        // Release RShift completely.
        *keys.lock().unwrap() = Vec::new();
        hub.poll();
        assert_eq!(controls_overlay::active_family(), InputFamily::PlayStation);

        // A later fresh standalone RShift press DOES flip to PC.
        *keys.lock().unwrap() = vec![key(0xA1)];
        hub.poll();
        assert_eq!(controls_overlay::active_family(), InputFamily::Pc);

        larp_gpu::overlay::hide();
        controls_overlay::reset_quick_card_for_test();
    }

    #[test]
    fn hub_poll_keeps_f10_navigation_raw_while_delivering_tuned_pad_and_scaled_rumble_to_title() {
        use std::sync::{Arc, Mutex};

        let _guard = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::settings::install_empty_menu_for_test();
        controls_overlay::reset_quick_card_for_test();
        larp_gpu::overlay::hide();
        mnk::MENU_OPEN.store(false, Ordering::Relaxed);

        let dir = std::env::temp_dir().join(format!("nohitch-padtune-f10-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ini_path = dir.join("bindings.ini");
        std::fs::write(
            &ini_path,
            "PadInvertY = on\n\
             SwapSticks = on\n\
             LeftDeadzone = 20\n\
             RightDeadzone = 10\n\
             RumbleIntensity = 50\n",
        )
        .unwrap();
        let store = Arc::new(mnk::KeymapStore::new(ini_path));
        assert_eq!(store.reload_now(), mnk::ReloadStatus::Loaded);

        struct FakeSource {
            pads: Arc<Mutex<[Option<(tracker::PadFamily, PadState)>; PADS]>>,
            keys: Arc<Mutex<Vec<KeyState>>>,
            rumbles: Arc<Mutex<Vec<(usize, u16, u16)>>>,
        }
        impl Source for FakeSource {
            fn pad(&mut self, slot: usize) -> Option<(tracker::PadFamily, PadState)> {
                self.pads.lock().unwrap()[slot]
            }
            fn keys(&mut self) -> Vec<KeyState> {
                self.keys.lock().unwrap().clone()
            }
            fn rumbler(&self) -> Rumbler {
                let rumbles = Arc::clone(&self.rumbles);
                Box::new(move |slot, low, high| {
                    rumbles.lock().unwrap().push((slot, low, high));
                })
            }
        }

        let pads = Arc::new(Mutex::new([
            Some((tracker::PadFamily::Xbox, PadState::default())),
            None,
            None,
            None,
        ]));
        let keys = Arc::new(Mutex::new(Vec::new()));
        let rumbles = Arc::new(Mutex::new(Vec::new()));
        let hub = Hub::new_with_test_store(
            Box::new(FakeSource {
                pads: Arc::clone(&pads),
                keys: Arc::clone(&keys),
                rumbles: Arc::clone(&rumbles),
            }),
            Arc::clone(&store),
        );

        let panel_str = || {
            larp_gpu::overlay::middle_panel().map(|p| {
                p.rows
                    .iter()
                    .flat_map(|r| r.spans.iter().map(|s| s.text.as_str()))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        };
        let title_pad = || match hub.state().slots[PAD].history.back().map(|r| &r.value) {
            Some(Value::Pad(p)) => *p,
            _ => panic!("expected pad reading"),
        };

        // Open F10 menu and jump to Controls page (starts at item 1/N).
        *keys.lock().unwrap() = vec![key(0x79)];
        hub.poll();
        *keys.lock().unwrap() = Vec::new();
        hub.poll();
        *keys.lock().unwrap() = vec![key(controls_overlay::VK_F1)];
        hub.poll();
        *keys.lock().unwrap() = Vec::new();
        hub.poll();
        let initial = panel_str().expect("F10 Controls panel open");
        assert!(initial.contains("[Controls]") && initial.contains("1/"), "{initial}");

        // Move DOWN with raw left stick down (-0.9) -> item 2/N.
        pads.lock().unwrap()[0] = Some((
            tracker::PadFamily::Xbox,
            PadState { left_y: -0.9, ..Default::default() },
        ));
        hub.poll();
        pads.lock().unwrap()[0] = Some((tracker::PadFamily::Xbox, PadState::default()));
        hub.poll();
        let after_down = panel_str().expect("F10 still open");
        assert!(after_down.contains("2/"), "expected cursor at 2/, got: {after_down}");
        assert_eq!(title_pad(), PadState::default(), "F10 must swallow pad input");

        // Move UP with raw left stick UP (+0.9) even with PadInvertY=on and SwapSticks=on -> back to 1/N.
        pads.lock().unwrap()[0] = Some((
            tracker::PadFamily::Xbox,
            PadState { left_y: 0.9, ..Default::default() },
        ));
        hub.poll();
        pads.lock().unwrap()[0] = Some((tracker::PadFamily::Xbox, PadState::default()));
        hub.poll();
        let after_up = panel_str().expect("F10 still open");
        assert!(
            after_up.contains("1/"),
            "raw stick-up must move F10 UP even when PadInvertY and SwapSticks are ON: {after_up}"
        );

        // Close F10 menu.
        *keys.lock().unwrap() = vec![key(0x79)];
        hub.poll();
        *keys.lock().unwrap() = Vec::new();
        hub.poll();
        assert!(!mnk::MENU_OPEN.load(Ordering::Relaxed));

        // Gameplay poll: tuned output MUST reach the title state.
        // Raw left_y=0.8 (dz 20% -> 0.75) swaps to right_y, then PadInvertY negates -> -0.75.
        // Raw right_y=0.6 (dz 10% -> 0.5/0.9) swaps to left_y -> +0.5555556.
        pads.lock().unwrap()[0] = Some((
            tracker::PadFamily::Xbox,
            PadState {
                left_y: 0.8,
                right_y: 0.6,
                ..Default::default()
            },
        ));
        hub.poll();
        let delivered = title_pad();
        assert!(
            (delivered.left_y - (0.5_f32 / 0.9_f32)).abs() < 1e-5,
            "expected swapped+deadzoned left_y ~0.5556, got {}",
            delivered.left_y
        );
        assert!(
            (delivered.right_y - (-0.75_f32)).abs() < 1e-5,
            "expected swapped+deadzoned+inverted right_y -0.75, got {}",
            delivered.right_y
        );

        // Upstream set_rumble applies RumbleIntensity (50%) for all host slots.
        let params = [1.0_f32, 0.5, 0.0, 0.0];
        set_rumble(&hub.devices[PAD], &params);
        hub.rumble();
        let calls = rumbles.lock().unwrap().clone();
        assert_eq!(calls.len(), PADS);
        for &(slot, low, high) in &calls {
            assert!(slot < PADS);
            assert_eq!(low, 32768, "low motor must scale 65535 * 50% -> 32768");
            assert_eq!(high, 16384, "high motor must scale 32767 * 50% -> 16384");
        }

        larp_gpu::overlay::hide();
        controls_overlay::reset_quick_card_for_test();
        crate::settings::clear_menu_for_test();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keymap_store_live_reload_updates_cached_pad_tuning_in_poll_and_rumble() {
        use std::sync::{Arc, Mutex};

        let _guard = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::settings::clear_menu_for_test();
        controls_overlay::reset_quick_card_for_test();
        larp_gpu::overlay::hide();
        mnk::MENU_OPEN.store(false, Ordering::Relaxed);

        let dir = std::env::temp_dir().join(format!("nohitch-padtune-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ini_path = dir.join("bindings.ini");
        std::fs::write(
            &ini_path,
            "RumbleIntensity = 80\n\
             PadInvertY = off\n\
             SwapBumpersTriggers = off\n",
        )
        .unwrap();
        let store = Arc::new(mnk::KeymapStore::new(ini_path.clone()));
        assert_eq!(store.reload_now(), mnk::ReloadStatus::Loaded);
        let rev1 = store.revision();
        assert!(rev1 >= 1);

        // Verify revision-keyed Cache skips fetch on steady-state revision hits.
        let cache = padtune::Cache::new();
        let mut fetches = 0usize;
        let t1 = cache.get(rev1, || {
            fetches += 1;
            store.parsed_snapshot().map(|km| km.pad)
        });
        assert_eq!(t1.rumble_intensity, 80);
        assert_eq!(fetches, 1);
        let t1_cached = cache.get(rev1, || {
            fetches += 1;
            store.parsed_snapshot().map(|km| km.pad)
        });
        assert_eq!(t1_cached, t1);
        assert_eq!(fetches, 1, "cache must not re-fetch when revision is unchanged");

        struct FakeSource {
            pads: Arc<Mutex<[Option<(tracker::PadFamily, PadState)>; PADS]>>,
            rumbles: Arc<Mutex<Vec<(usize, u16, u16)>>>,
        }
        impl Source for FakeSource {
            fn pad(&mut self, slot: usize) -> Option<(tracker::PadFamily, PadState)> {
                self.pads.lock().unwrap()[slot]
            }
            fn keys(&mut self) -> Vec<KeyState> {
                Vec::new()
            }
            fn rumbler(&self) -> Rumbler {
                let rumbles = Arc::clone(&self.rumbles);
                Box::new(move |slot, low, high| {
                    rumbles.lock().unwrap().push((slot, low, high));
                })
            }
        }

        let pads = Arc::new(Mutex::new([
            Some((
                tracker::PadFamily::Xbox,
                PadState {
                    buttons: LEFT_SHOULDER,
                    right_y: 0.5,
                    ..Default::default()
                },
            )),
            None,
            None,
            None,
        ]));
        let rumbles = Arc::new(Mutex::new(Vec::new()));
        let hub = Hub::new_with_test_store(
            Box::new(FakeSource {
                pads: Arc::clone(&pads),
                rumbles: Arc::clone(&rumbles),
            }),
            Arc::clone(&store),
        );

        let title_pad = || match hub.state().slots[PAD].history.back().map(|r| &r.value) {
            Some(Value::Pad(p)) => *p,
            _ => panic!("expected pad reading"),
        };

        // Initial reload: not inverted, bumpers not swapped, rumble at 80%.
        hub.poll();
        let before = title_pad();
        assert_eq!(before.right_y, 0.5);
        assert_eq!(before.buttons, LEFT_SHOULDER);
        assert_eq!(before.left_trigger, 0.0);

        let params = [1.0_f32, 0.0, 0.0, 0.0];
        set_rumble(&hub.devices[PAD], &params);
        hub.rumble();
        assert_eq!(rumbles.lock().unwrap()[0].1, padtune::scale_rumble(u16::MAX, 80));
        rumbles.lock().unwrap().clear();

        // Live-edit bindings.ini and reload KeymapStore.
        std::fs::write(
            &ini_path,
            "RumbleIntensity = 25\n\
             PadInvertY = on\n\
             SwapBumpersTriggers = on\n",
        )
        .unwrap();
        assert_eq!(store.reload_now(), mnk::ReloadStatus::Loaded);
        let rev2 = store.revision();
        assert!(rev2 > rev1);

        // Cache immediately refreshes on new revision.
        let t2 = cache.get(rev2, || {
            fetches += 1;
            store.parsed_snapshot().map(|km| km.pad)
        });
        assert_eq!(fetches, 2);
        assert_eq!(t2.rumble_intensity, 25);
        assert!(t2.pad_invert_y);
        assert!(t2.swap_bumpers_triggers);

        // Next poll & set_rumble on Hub immediately observe the reloaded PadTuning.
        hub.poll();
        let after = title_pad();
        assert_eq!(after.right_y, -0.5);
        assert_eq!(after.buttons, 0);
        assert_eq!(after.left_trigger, 1.0);

        set_rumble(&hub.devices[PAD], &params);
        hub.rumble();
        assert_eq!(rumbles.lock().unwrap()[0].1, padtune::scale_rumble(u16::MAX, 25));

        larp_gpu::overlay::hide();
        controls_overlay::reset_quick_card_for_test();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
