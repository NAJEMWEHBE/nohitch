//! Mouse and keyboard as a pad, from `bindings.ini` (`LARP_MNK_BINDINGS`,
//! the file's path; unset or a file that does not read: off). Ported from
//! Darner's `mnk.rs` (v2026.12.04.01): keys and mouse buttons press the
//! pad's buttons, triggers and left stick as the file binds them; the
//! mouse's motion is the right stick (the cursor kept at the window's
//! centre and hidden while the game window has the focus); each wheel notch
//! is a short press of `WheelUp` or `WheelDown`.
//!
//! Keys are read from the keyboard state the poll already has, so the F10
//! menu, which takes the keys while open, takes these too; the mouse's look
//! rests while it is open.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

pub(crate) use larp_keymap::{AimSettings, InputMode, PromptProfile, SprintMode};
use larp_keymap::{WHEEL_DOWN_VK, WHEEL_UP_VK};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::menumouse::UiMode;
use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP,
    VIEW, X, Y,
};

/// The settings menu (F10) takes the input: the mouse rests and the cursor
/// is left free. Set by the poll (`menu_input`).
pub(super) static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// Whether `vk` names a mouse button (`Mouse1`..`Mouse5` are the virtual
/// keys 1, 2, 4, 5 and 6).
fn is_mouse_button(vk: u8) -> bool {
    matches!(vk, 1..=6)
}

/// The mouse buttons the window's message loop has seen down, a bit per
/// virtual key: a press the 8 ms poll races with is still seen, and a
/// release is the real button-up.
static LATCHED: AtomicU32 = AtomicU32::new(0);

fn latched(vk: u8) -> bool {
    LATCHED.load(Relaxed) & (1 << vk) != 0
}

/// Forgets every button: the focus is gone, so no button-up is coming.
pub(crate) fn forget_buttons() {
    LATCHED.store(0, Relaxed);
}

/// A mouse message from the window's loop. Returns whether it was a button's.
pub(crate) fn note_button(message: u32, wparam: usize) -> bool {
    let (vk, held) = match message {
        wm::WM_LBUTTONDOWN => (1u8, true),
        wm::WM_LBUTTONUP => (1u8, false),
        wm::WM_RBUTTONDOWN => (2, true),
        wm::WM_RBUTTONUP => (2, false),
        wm::WM_MBUTTONDOWN => (4, true),
        wm::WM_MBUTTONUP => (4, false),
        // The high word of `wparam`: XBUTTON1 is Mouse4, XBUTTON2 Mouse5.
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let which = ((wparam >> 16) & 0xffff) as u16;
            (if which == 2 { 6 } else { 5 }, message == wm::WM_XBUTTONDOWN)
        }
        _ => return false,
    };
    if held {
        super::tracker::STICK_MOUSE.click();
        LATCHED.fetch_or(1 << vk, Relaxed);
    } else {
        LATCHED.fetch_and(!(1 << vk), Relaxed);
    }
    true
}

/// Button bit order matching `larp_keymap::BUTTON_NAMES`.
const BUTTON_BITS: [u32; 14] = [
    A, B, X, Y, LEFT_SHOULDER, RIGHT_SHOULDER, LEFT_STICK, RIGHT_STICK, MENU, VIEW, UP, DOWN, LEFT, RIGHT,
];
/// The wheel as two pseudo virtual keys (`0x0E` and `0x0F`, shared with `larp_keymap`).
const WHEEL_UP: u8 = WHEEL_UP_VK;
const WHEEL_DOWN: u8 = WHEEL_DOWN_VK;
/// One notch, as `WM_MOUSEWHEEL` counts.
const WHEEL_DELTA: i32 = 120;
/// A notch presses its key this long, then lets go this long.
const WHEEL_PULSE_MS: u64 = 70;
const WHEEL_GAP_MS: u64 = 40;
/// Notches waiting, at most.
const WHEEL_QUEUE_MAX: usize = 16;

/// Wheel deltas as presses: each whole notch one short press, one after
/// another.
#[derive(Default)]
struct Wheel {
    /// Delta short of a whole notch.
    rest: i32,
    queue: VecDeque<u8>,
    /// The key being pressed, and until when (ms).
    now: Option<(u8, u64)>,
    /// No new press before this (ms).
    free_at: u64,
}

impl Wheel {
    /// A delta (positive: up); a turn the other way drops what was left.
    fn scroll(&mut self, delta: i32) {
        if delta != 0 && self.rest != 0 && (delta < 0) != (self.rest < 0) {
            self.rest = 0;
        }
        self.rest = self.rest.saturating_add(delta);
        let key = if self.rest > 0 { WHEEL_UP } else { WHEEL_DOWN };
        let n = (self.rest / WHEEL_DELTA).unsigned_abs() as usize;
        self.rest %= WHEEL_DELTA;
        for _ in 0..n {
            if self.queue.len() < WHEEL_QUEUE_MAX {
                self.queue.push_back(key);
            }
        }
    }

    /// The pseudo key pressed at `ms`, if any.
    fn poll(&mut self, ms: u64) -> Option<u8> {
        if let Some((key, until)) = self.now {
            if ms < until {
                return Some(key);
            }
            // This poll shows the release, however late it comes; the gap
            // runs from here, so the next notch is a press of its own.
            self.now = None;
            self.free_at = ms.max(until) + WHEEL_GAP_MS;
            return None;
        }
        if ms >= self.free_at
            && let Some(key) = self.queue.pop_front()
        {
            self.now = Some((key, ms + WHEEL_PULSE_MS));
            return Some(key);
        }
        None
    }
}

fn wheel() -> MutexGuard<'static, Wheel> {
    static WHEEL: OnceLock<Mutex<Wheel>> = OnceLock::new();
    WHEEL.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// A `WM_MOUSEWHEEL` delta from the window procedure: counted while mouse
/// and keyboard is on and allowed by Input Mode, the window has focus, and F10 is closed.
pub(crate) fn wheel_scroll(hwnd: HWND, delta: i32) {
    // Which device the player touches, before any gate (`tracker`).
    super::tracker::STICK_MOUSE.wheel((delta.unsigned_abs() / WHEEL_DELTA as u32).into());
    if kbm_allowed() && !MENU_OPEN.load(Relaxed) && unsafe { wm::GetForegroundWindow() } == hwnd {
        wheel().scroll(delta);
    }
}

/// The native look's settings; `None` while mouse and keyboard is off.
pub(crate) fn aim_settings() -> Option<AimSettings> {
    config().map(|b| b.aim)
}

pub(super) struct Bindings {
    buttons: Vec<(u8, u32)>,
    axes: [Vec<u8>; 10],
    sensitivity: f32,
    /// Keys that sprint: the left stick clicked as the player starts moving with one held.
    sprint: Vec<u8>,
    sprint_mode: SprintMode,
    aim: AimSettings,
    input_mode: InputMode,
    prompt_profile: PromptProfile,
    profile_indicator: bool,
    parsed: Arc<larp_keymap::ParsedKeymap>,
}

fn parse(file: &str) -> Result<Bindings, String> {
    let km = larp_keymap::parse_keymap(file).map_err(|e| e.to_string())?;
    let mut buttons = Vec::new();
    for (keys, bit) in km.buttons.iter().zip(BUTTON_BITS) {
        buttons.extend(keys.iter().copied().map(|vk| (vk, bit)));
    }
    Ok(Bindings {
        buttons,
        axes: km.axes.clone(),
        sensitivity: km.sensitivity,
        sprint: km.sprint.clone(),
        sprint_mode: km.sprint_mode,
        aim: km.aim,
        input_mode: km.input_mode,
        prompt_profile: km.prompt_profile,
        profile_indicator: km.profile_indicator,
        parsed: Arc::new(km),
    })
}

/// Global live-reloading Keymap store (`LARP_MNK_BINDINGS`, else `%LOCALAPPDATA%\NoHitch\bindings.ini`).
fn global_store() -> Option<&'static Arc<KeymapStore>> {
    static STORE: OnceLock<Option<Arc<KeymapStore>>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let source = resolve_keymap_source(
                std::env::var_os(larp_keymap::BINDINGS_ENV_VAR),
                larp_keymap::state_dir_from_env(),
            )?;
            let path = source.path().to_path_buf();
            let store = Arc::new(KeymapStore::new(path.clone()).with_runtime_publish());
            match store.reload_now() {
                ReloadStatus::Loaded => {
                    if let Some(b) = store.snapshot() {
                        tracing::info!(
                            file = %path.display(),
                            buttons = b.buttons.len(),
                            sensitivity = b.sensitivity,
                            sprint = ?b.sprint_mode,
                            input_mode = b.input_mode.as_str(),
                            "mouse and keyboard: on, as bindings.ini binds them"
                        );
                    }
                }
                ReloadStatus::NotFound => {
                    tracing::debug!(
                        file = %path.display(),
                        "mouse and keyboard: off at boot (bindings.ini not present yet; watching for it)"
                    );
                }
                ReloadStatus::ParseFailed(e) => {
                    tracing::warn!(
                        file = %path.display(),
                        "mouse and keyboard: off, bindings.ini does not read: {e}"
                    );
                }
                ReloadStatus::TransientError => {
                    tracing::warn!(
                        file = %path.display(),
                        "mouse and keyboard: off at boot, bindings.ini temporarily locked; watching for reload"
                    );
                }
            }
            let stop = Arc::new(AtomicBool::new(false));
            let _ = store.spawn_watcher(stop);
            Some(store)
        })
        .as_ref()
}

/// Active global `KeymapStore`, if a Keymap path is configured.
pub(crate) fn active_store() -> Option<&'static Arc<KeymapStore>> {
    global_store()
}

/// Current snapshot of the active Keymap (`None` while off).
fn config() -> Option<Arc<Bindings>> {
    global_store()?.snapshot()
}

/// Current parsed Keymap snapshot (`None` while off), shared via `Arc` without deep-cloning.
pub(crate) fn parsed_keymap() -> Option<Arc<larp_keymap::ParsedKeymap>> {
    config().map(|b| Arc::clone(&b.parsed))
}

/// Monotonic revision of the active Keymap store (increments on every reload).
pub(crate) fn keymap_revision() -> u64 {
    global_store().map_or(0, |s| s.revision())
}

/// Current Input Mode (`auto`, `controller`, or `kbm`), read from an atomic with no locks.
pub(crate) fn input_mode() -> InputMode {
    global_store().map_or(InputMode::Auto, |s| s.input_mode())
}

/// Current Prompt Profile (`auto`, `playstation`, `xbox`, or `pc`), read from an atomic.
pub(crate) fn prompt_profile() -> PromptProfile {
    global_store().map_or(PromptProfile::Auto, |s| s.prompt_profile())
}

/// Whether the bottom-right Prompt Profile switch notice is enabled.
pub(crate) fn profile_indicator() -> bool {
    global_store().is_none_or(|s| s.profile_indicator())
}

pub(crate) fn enabled() -> bool {
    global_store().is_some_and(|s| s.enabled())
}

/// True when a Keymap is loaded AND the active Input Mode permits keyboard & mouse.
/// Shared atomic hook for `mouselook` and `menumouse` (Ticket 02).
pub(crate) fn kbm_allowed() -> bool {
    enabled() && input_mode() != InputMode::Controller
}

/// Live stick/wheel mouse sensitivity (`Sensitivity`), read from an atomic.
pub(crate) fn sensitivity() -> f32 {
    global_store().map_or(0.045, |s| s.sensitivity())
}

/// Live `InvertY` setting, read from an atomic.
pub(crate) fn invert_y() -> bool {
    global_store().is_some_and(|s| s.invert_y())
}

/// Releases mouse look capture and clears buffered mouse/wheel/sprint state (used when
/// switching into `Controller Only` mode so the cursor is never left trapped).
pub(super) fn release_mouse_capture() {
    if crate::mouselook::captured() {
        crate::mouselook::set_captured(std::ptr::null_mut(), false);
    }
    super::menumouse::clear_all();
    let mut m = mouse();
    if m.centered || m.stick != [0.0; 2] || m.velocity != [0.0; 2] {
        *m = Mouse::default();
    }
    forget_buttons();
    *wheel() = Wheel::default();
    *lock_sprint() = Sprint::default();
}

/// The cursor is hidden: mouse and keyboard allowed, F10 closed, the cursor held
/// at the window's centre for the look.
pub(crate) fn hides_cursor() -> bool {
    kbm_allowed() && !MENU_OPEN.load(Relaxed) && (crate::mouselook::captured() || mouse().centered)
}

#[derive(Default)]
struct Mouse {
    window: usize,
    velocity: [f32; 2],
    stick: [f32; 2],
    last: Option<Instant>,
    last_motion: Option<Instant>,
    centered: bool,
}

fn mouse() -> MutexGuard<'static, Mouse> {
    static STATE: OnceLock<Mutex<Mouse>> = OnceLock::new();
    STATE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The cursor's displacement from the client area's centre, and the cursor
/// put back there; `None` without the focus, or with the cursor outside
/// the client area before the look has it.
fn recenter(hwnd: HWND, centered: bool) -> Option<[i32; 2]> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut cursor = POINT { x: 0, y: 0 };
    // SAFETY: plain Win32 queries on a window of this process.
    unsafe {
        if wm::GetClientRect(hwnd, &mut rect) == 0 || rect.right <= 0 || rect.bottom <= 0 {
            return None;
        }
        let mut top_left = POINT { x: 0, y: 0 };
        let mut bottom_right = POINT { x: rect.right, y: rect.bottom };
        if windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut top_left) == 0
            || windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut bottom_right) == 0
            || wm::GetCursorPos(&mut cursor) == 0
            || wm::GetForegroundWindow() != hwnd
        {
            return None;
        }
        // Not pulled from the title bar or outside before the look has it.
        if !centered
            && (cursor.x < top_left.x || cursor.x >= bottom_right.x || cursor.y < top_left.y || cursor.y >= bottom_right.y)
        {
            return None;
        }
        let center = POINT {
            x: top_left.x + (bottom_right.x - top_left.x) / 2,
            y: top_left.y + (bottom_right.y - top_left.y) / 2,
        };
        let delta = [cursor.x - center.x, cursor.y - center.y];
        if delta != [0, 0] && wm::SetCursorPos(center.x, center.y) == 0 {
            return None;
        }
        Some(delta)
    }
}

impl Mouse {
    fn update_look(&mut self, delta: [i32; 2], now: Instant, elapsed: Duration, sensitivity: f32, invert_y: bool) {
        if delta != [0, 0] {
            self.last_motion = Some(now);
        }
        if self.last_motion.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(40)) {
            self.velocity = [0.0; 2];
            self.stick = [0.0; 2];
            return;
        }
        let seconds = elapsed.as_secs_f32().max(0.001);
        let weight = 1.0 - (-seconds / 0.020).exp();
        // Velocity filtered before it is limited: clamping bursts first
        // loses motion at low frame rates.
        let dy = if invert_y { delta[1] as f32 } else { -(delta[1] as f32) };
        for (v, d) in self.velocity.iter_mut().zip([delta[0] as f32, dy]) {
            let target = d * sensitivity * 0.008 / seconds;
            *v += weight * (target - *v);
        }
        let length = self.velocity[0].hypot(self.velocity[1]);
        if length <= 0.001 {
            self.stick = [0.0; 2];
        } else {
            // Small movements past the controller's dead zone, direction kept.
            let gain = (0.24 + 0.76 * length.min(1.0)) / length;
            self.stick = self.velocity.map(|v| v * gain);
        }
    }
}

fn suspend_input_state(m: &mut Mouse) {
    // Pass null instead of a possibly foreign foreground HWND when releasing capture.
    crate::mouselook::set_captured(std::ptr::null_mut(), false);
    *m = Mouse::default();
    forget_buttons();
    *wheel() = Wheel::default();
    *lock_sprint() = Sprint::default();
}

/// The pad mouse and keyboard make now, `keys` the keyboard's held keys as
/// the poll has them; `None` while off or blocked by `InputMode`.
pub(super) fn sample(keys: &[KeyState]) -> Option<PadState> {
    if !kbm_allowed() {
        release_mouse_capture();
        return None;
    }
    let b = config()?;
    let mut m = mouse();
    // SAFETY: plain Win32 queries.
    let hwnd = unsafe { wm::GetForegroundWindow() };
    let mut pid = 0;
    unsafe { wm::GetWindowThreadProcessId(hwnd, &mut pid) };
    if MENU_OPEN.load(Relaxed) || hwnd.is_null() || pid != std::process::id() {
        suspend_input_state(&mut m);
        return Some(PadState::default());
    }
    if m.window != hwnd as usize {
        *m = Mouse { window: hwnd as usize, ..Default::default() };
    }
    // The title's look takes the mouse 1:1 in the world; on its menus the
    // cursor is free, and on the weapon wheel the mouse is the stick.
    let native_world = crate::mouselook::should_capture(
        crate::mouselook::installed(),
        kbm_allowed(),
        crate::mouselook::menu_or_paused().is_some(),
    );
    crate::mouselook::set_captured(hwnd, native_world);
    let wheel_active = native_world && crate::mouselook::radial_wheel_active();
    let native = native_world && !wheel_active;
    let now = Instant::now();
    let elapsed = m.last.map_or(Duration::from_millis(8), |last| now.duration_since(last));
    if native {
        m.velocity = [0.0; 2];
        m.stick = [0.0; 2];
        m.centered = false;
        m.last = Some(now);
    } else if crate::mouselook::installed() && !crate::mouselook::captured() {
        // A menu: the cursor is the title's and the player's, not the look's.
        *m = Mouse { window: hwnd as usize, ..Default::default() };
    } else if elapsed >= Duration::from_millis(8) {
        let displacement = recenter(hwnd, m.centered);
        let delta = if m.centered { displacement.unwrap_or_default() } else { [0, 0] };
        if delta != [0, 0] {
            super::tracker::STICK_MOUSE.motion(u64::from(delta[0].unsigned_abs() + delta[1].unsigned_abs()));
        }
        m.centered = displacement.is_some();
        let stick_invert_y = !wheel_active && invert_y();
        m.update_look(delta, now, elapsed, sensitivity(), stick_invert_y);
        m.last = Some(now);
    }
    // The mouse buttons held now, a bit per virtual key.
    // SAFETY: plain Win32 queries.
    let physical = [1u8, 2, 4, 5, 6]
        .into_iter()
        .filter(|vk| unsafe { GetAsyncKeyState((*vk).into()) } < 0)
        .fold(0u32, |v, vk| v | 1 << vk);
    // On the title's menus and map the mouse is theirs (`menumouse`): its
    // buttons and wheel are not the bindings'. Back in the world, a button
    // still held from a menu's click does nothing until let go.
    let ui = crate::mouselook::ui_mode();
    let was_ui = UI_WAS_ON.swap(ui != UiMode::None, Relaxed);
    if ui != UiMode::None && !was_ui {
        forget_buttons();
        *wheel() = Wheel::default();
    } else if ui == UiMode::None && was_ui {
        SWALLOWED.store(physical, Relaxed);
        forget_buttons();
    }
    let swallowed = SWALLOWED.fetch_and(physical, Relaxed) & physical;
    let ui_pad = super::menumouse::pad(ui, physical);
    static START: OnceLock<Instant> = OnceLock::new();
    let ms = now.duration_since(*START.get_or_init(|| now)).as_millis() as u64;
    let wheel_key = wheel().poll(ms);
    let held = |vk: u8| match vk {
        _ if ui != UiMode::None && (is_mouse_button(vk) || vk == WHEEL_UP || vk == WHEEL_DOWN) => false,
        WHEEL_UP | WHEEL_DOWN => wheel_key == Some(vk),
        _ if is_mouse_button(vk) => swallowed & (1 << vk) == 0 && (latched(vk) || physical & (1 << vk) != 0),
        _ => key_held(keys, vk),
    };
    let axes = b.axes.each_ref().map(|keys| u8::from(keys.iter().copied().any(held)) as f32);
    let moving = moves(&axes);
    let sprint_wanted = ui == UiMode::None && moving && b.sprint.iter().copied().any(held);
    let sprint_buttons = lock_sprint().step(sprint_wanted, now, b.sprint_mode);
    Some(PadState {
        buttons: b.buttons.iter().filter(|(vk, _)| held(*vk)).fold(ui_pad.buttons, |v, (_, bit)| v | bit)
            | sprint_buttons,
        left_trigger: axes[0].max(ui_pad.left_trigger),
        right_trigger: axes[1].max(ui_pad.right_trigger),
        left_x: axes[3] - axes[2],
        left_y: axes[5] - axes[4],
        // The look keys over the mouse while one is held.
        right_x: if axes[7] - axes[6] != 0.0 { axes[7] - axes[6] } else { m.stick[0] },
        right_y: if axes[9] - axes[8] != 0.0 { axes[9] - axes[8] } else { m.stick[1] },
    })
}

/// Whether the movement keys move the left stick: by the stick they make,
/// so two opposite keys held together are standing still.
fn moves(axes: &[f32]) -> bool {
    axes[3] - axes[2] != 0.0 || axes[5] - axes[4] != 0.0
}


/// Whether `vk` is held in `keys`. The poll reports Shift, Ctrl and Alt by
/// side only (`0xA0`..=`0xA5`, as devices do), so their generic keys
/// (`0x10`..=`0x12`, the names Shift, Ctrl and Alt) are either side's.
fn key_held(keys: &[KeyState], vk: u8) -> bool {
    let sides = match vk {
        0x10 => [0xA0, 0xA1],
        0x11 => [0xA2, 0xA3],
        0x12 => [0xA4, 0xA5],
        _ => [vk, vk],
    };
    keys.iter().any(|k| sides.contains(&k.virtual_key))
}

/// A sprint click starts this long after the player starts moving (the
/// stick already pushed when the game sees it in), and holds this long.
const SPRINT_DELAY: Duration = Duration::from_millis(60);
const SPRINT_CLICK: Duration = Duration::from_millis(120);
/// `tap`: A pressed this long, then let go this long, over and over.
const SPRINT_TAP_ON: Duration = Duration::from_millis(70);
const SPRINT_TAP_OFF: Duration = Duration::from_millis(90);

/// Sprint as the pad does it, while the player moves with a sprint key held
/// (never standing still, where the stick's click is another action).
#[derive(Default)]
pub(super) struct Sprint {
    /// Since when sprint has been wanted.
    since: Option<Instant>,
}

impl Sprint {
    /// The pad buttons sprint presses now.
    fn step(&mut self, wanted: bool, now: Instant, mode: SprintMode) -> u32 {
        if !wanted {
            self.since = None;
            return 0;
        }
        let since = *self.since.get_or_insert(now);
        let t = now.duration_since(since);
        match mode {
            SprintMode::Click => {
                if t >= SPRINT_DELAY && t < SPRINT_DELAY + SPRINT_CLICK {
                    LEFT_STICK
                } else {
                    0
                }
            }
            SprintMode::HoldLs => LEFT_STICK,
            SprintMode::HoldA => A,
            SprintMode::TapA => {
                let period = (SPRINT_TAP_ON + SPRINT_TAP_OFF).as_micros();
                if t.as_micros() % period < SPRINT_TAP_ON.as_micros() { A } else { 0 }
            }
        }
    }
}

pub(super) fn lock_sprint() -> MutexGuard<'static, Sprint> {
    static SPRINT: OnceLock<Mutex<Sprint>> = OnceLock::new();
    SPRINT.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The mouse was the menus' at the last poll.
static UI_WAS_ON: AtomicBool = AtomicBool::new(false);
/// Mouse buttons held since a menu let the mouse go: ignored until let go.
static SWALLOWED: AtomicU32 = AtomicU32::new(0);

/// The windows' message handler (`larp_gpu::on_window_input`): mouse
/// buttons and the wheel noted, the buttons forgotten with the focus, and
/// the cursor hidden over the client area while the look holds it. Every
/// message but a hidden cursor's goes on to the window as before.
pub(crate) fn window_message(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    if !kbm_allowed() {
        return None;
    }
    crate::mouselook::window_message(hwnd, message, lparam);
    // The title's menus and map: the cursor shows and is theirs.
    let ui = crate::mouselook::ui_mode();
    if ui != UiMode::None {
        match message {
            wm::WM_SETCURSOR if (lparam & 0xFFFF) as u32 == wm::HTCLIENT => {
                // SAFETY: plain Win32 calls on the window's thread; a system cursor.
                unsafe { wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW)) };
                return Some(1);
            }
            wm::WM_KILLFOCUS => forget_buttons(),
            _ => {
                super::menumouse::window_message(ui, hwnd, message, wparam, lparam);
            }
        }
        return None;
    }
    match message {
        wm::WM_MOUSEWHEEL => wheel_scroll(hwnd, i32::from((wparam >> 16) as u16 as i16)),
        wm::WM_KILLFOCUS => forget_buttons(),
        wm::WM_SETCURSOR if (lparam & 0xFFFF) as u32 == wm::HTCLIENT && hides_cursor() => {
            // SAFETY: a plain Win32 call on the window's thread.
            unsafe { wm::SetCursor(std::ptr::null_mut()) };
            return Some(1);
        }
        _ => {
            note_button(message, wparam);
        }
    }
    None
}

/// Where the active Keymap path came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeymapSource {
    /// Player-set `LARP_MNK_BINDINGS` (read-only to F10 and the Control Deck).
    Override(PathBuf),
    /// Per-user state-folder `bindings.ini` (`%LOCALAPPDATA%\NoHitch\bindings.ini`).
    DefaultUser(PathBuf),
}

impl KeymapSource {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Override(p) | Self::DefaultUser(p) => p,
        }
    }
}

/// Whether F10 may write to the active Keymap (`bindings.ini` in the per-user
/// state folder) or must stay strictly read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeymapAccess {
    /// Active Keymap is the per-user state-folder `bindings.ini` and exists on disk.
    Writable(PathBuf),
    /// `LARP_MNK_BINDINGS` points to a player-set or shipped path outside the state folder.
    ReadOnlyOverride(PathBuf),
    /// No writable per-user Keymap exists yet.
    NoKeymap,
}

fn normalize_path_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let mut parts: Vec<&str> = Vec::new();
    for seg in stripped.split(['\\', '/']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            let _ = parts.pop();
        } else {
            parts.push(seg);
        }
    }
    let joined = parts.join("\\");
    if cfg!(windows) {
        joined.to_ascii_lowercase()
    } else {
        joined
    }
}

/// Determines F10's write permission for `active_path` given `state_dir`.
/// F10 writes ONLY when `active_path` is `<state_dir>/bindings.ini` and exists on disk.
pub(crate) fn keymap_access_for(active_path: Option<&Path>, state_dir: Option<&Path>) -> KeymapAccess {
    let Some(path) = active_path else {
        return KeymapAccess::NoKeymap;
    };
    if let Some(dir) = state_dir {
        let per_user = larp_keymap::default_keymap_path(dir);
        if normalize_path_key(path) == normalize_path_key(&per_user) {
            return if path.is_file() {
                KeymapAccess::Writable(path.to_path_buf())
            } else {
                KeymapAccess::NoKeymap
            };
        }
    }
    KeymapAccess::ReadOnlyOverride(path.to_path_buf())
}

/// Resolves the Keymap path: `LARP_MNK_BINDINGS` if non-empty, else `<state_dir>/bindings.ini`.
pub(crate) fn resolve_keymap_source(
    env_override: Option<OsString>,
    state_dir: Option<PathBuf>,
) -> Option<KeymapSource> {
    if let Some(val) = env_override.filter(|v| !v.is_empty()) {
        return Some(KeymapSource::Override(PathBuf::from(val)));
    }
    state_dir.map(|dir| KeymapSource::DefaultUser(larp_keymap::default_keymap_path(&dir)))
}

/// Outcome of one Keymap reload attempt.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReloadStatus {
    Loaded,
    NotFound,
    ParseFailed(String),
    TransientError,
}

enum ReadOutcome {
    Ok(Vec<u8>, String),
    NotFound,
    InvalidUtf8(String),
    TransientError(std::io::Error),
}

fn is_transient_io(err: &std::io::Error) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    matches!(
        err.raw_os_error(),
        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
    ) || matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
    )
}

fn read_with_retry(path: &Path) -> ReadOutcome {
    for attempt in 0..8 {
        match larp_keymap::read_keymap_bytes_bounded(path) {
            Ok(bytes) => {
                return match String::from_utf8(bytes.clone()) {
                    Ok(text) => ReadOutcome::Ok(bytes, text),
                    Err(e) => ReadOutcome::InvalidUtf8(format!("invalid UTF-8: {e}")),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ReadOutcome::NotFound,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                return ReadOutcome::InvalidUtf8(e.to_string());
            }
            Err(e) if is_transient_io(&e) && attempt < 7 => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return ReadOutcome::TransientError(e),
        }
    }
    unreachable!()
}

type FileStamp = (u64, Option<std::time::SystemTime>, Instant);

fn file_meta(path: &Path) -> Option<(u64, Option<std::time::SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

/// Hot-reloadable store for a single Keymap file path.
pub(crate) struct KeymapStore {
    path: PathBuf,
    snapshot: RwLock<Option<Arc<Bindings>>>,
    input_mode: AtomicU8,
    prompt_profile: AtomicU8,
    profile_indicator: AtomicBool,
    sensitivity_bits: AtomicU32,
    aim_sensitivity_bits: AtomicU32,
    invert_y: AtomicBool,
    menu_mouse: AtomicBool,
    loaded: AtomicBool,
    revision: AtomicU64,
    publish_runtime: bool,
    last_bytes: Mutex<Option<Vec<u8>>>,
    last_meta: Mutex<Option<FileStamp>>,
    #[cfg(test)]
    file_reads: AtomicU64,
}

impl KeymapStore {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            snapshot: RwLock::new(None),
            input_mode: AtomicU8::new(InputMode::Auto.to_u8()),
            prompt_profile: AtomicU8::new(PromptProfile::Auto.to_u8()),
            profile_indicator: AtomicBool::new(true),
            sensitivity_bits: AtomicU32::new(0.045_f32.to_bits()),
            aim_sensitivity_bits: AtomicU32::new(crate::mouselook::DEFAULT_SENS.to_bits()),
            invert_y: AtomicBool::new(false),
            menu_mouse: AtomicBool::new(true),
            loaded: AtomicBool::new(false),
            revision: AtomicU64::new(0),
            publish_runtime: false,
            last_bytes: Mutex::new(None),
            last_meta: Mutex::new(None),
            #[cfg(test)]
            file_reads: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    fn file_read_count(&self) -> u64 {
        self.file_reads.load(Relaxed)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn parsed_snapshot(&self) -> Option<Arc<larp_keymap::ParsedKeymap>> {
        self.snapshot().map(|b| Arc::clone(&b.parsed))
    }

    /// Enables live publishing of aim settings and `InputMode` gating into
    /// `mouselook` and `menumouse` atomics on every successful reload.
    pub(crate) fn with_runtime_publish(mut self) -> Self {
        self.publish_runtime = true;
        self
    }

    pub(crate) fn reload_now(&self) -> ReloadStatus {
        match read_with_retry(&self.path) {
            ReadOutcome::Ok(bytes, text) => match parse(&text) {
                Ok(b) => {
                    let norm_aim_sens = crate::mouselook::normalize_aim_sensitivity(b.aim.sensitivity);
                    let aim = b.aim;
                    let kbm_ok = b.input_mode != InputMode::Controller;
                    self.input_mode.store(b.input_mode.to_u8(), Relaxed);
                    self.prompt_profile.store(b.prompt_profile.to_u8(), Relaxed);
                    self.profile_indicator.store(b.profile_indicator, Relaxed);
                    self.sensitivity_bits.store(b.sensitivity.to_bits(), Relaxed);
                    self.aim_sensitivity_bits.store(norm_aim_sens.to_bits(), Relaxed);
                    self.invert_y.store(aim.invert_y, Relaxed);
                    self.menu_mouse.store(aim.menus, Relaxed);
                    let next = Arc::new(b);
                    *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = Some(next);
                    self.loaded.store(true, Relaxed);
                    self.revision.fetch_add(1, Relaxed);
                    *self.last_bytes.lock().unwrap_or_else(|e| e.into_inner()) = Some(bytes);
                    *self.last_meta.lock().unwrap_or_else(|e| e.into_inner()) =
                        file_meta(&self.path).map(|(len, mtime)| (len, mtime, Instant::now()));
                    if self.publish_runtime {
                        crate::mouselook::apply_keymap_state(aim, kbm_ok);
                    }
                    ReloadStatus::Loaded
                }
                Err(msg) => {
                    tracing::warn!(
                        file = %self.path.display(),
                        "bindings.ini reload failed ({msg}); keeping previous layout"
                    );
                    *self.last_bytes.lock().unwrap_or_else(|e| e.into_inner()) = Some(bytes);
                    *self.last_meta.lock().unwrap_or_else(|e| e.into_inner()) =
                        file_meta(&self.path).map(|(len, mtime)| (len, mtime, Instant::now()));
                    ReloadStatus::ParseFailed(msg)
                }
            },
            ReadOutcome::InvalidUtf8(msg) => {
                tracing::warn!(
                    file = %self.path.display(),
                    "bindings.ini reload failed ({msg}); keeping previous layout"
                );
                ReloadStatus::ParseFailed(msg)
            }
            ReadOutcome::NotFound => ReloadStatus::NotFound,
            ReadOutcome::TransientError(e) => {
                tracing::warn!(
                    file = %self.path.display(),
                    "bindings.ini transient read error ({e}); keeping previous layout"
                );
                ReloadStatus::TransientError
            }
        }
    }

    pub(super) fn snapshot(&self) -> Option<Arc<Bindings>> {
        self.snapshot.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn input_mode(&self) -> InputMode {
        InputMode::from_u8(self.input_mode.load(Relaxed))
    }

    pub(crate) fn prompt_profile(&self) -> PromptProfile {
        PromptProfile::from_u8(self.prompt_profile.load(Relaxed))
    }

    pub(crate) fn profile_indicator(&self) -> bool {
        self.profile_indicator.load(Relaxed)
    }

    pub(crate) fn sensitivity(&self) -> f32 {
        f32::from_bits(self.sensitivity_bits.load(Relaxed))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn aim_sensitivity(&self) -> f32 {
        f32::from_bits(self.aim_sensitivity_bits.load(Relaxed))
    }

    pub(crate) fn invert_y(&self) -> bool {
        self.invert_y.load(Relaxed)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn menu_mouse(&self) -> bool {
        self.menu_mouse.load(Relaxed)
    }

    pub(crate) fn enabled(&self) -> bool {
        self.loaded.load(Relaxed)
    }

    fn reload_if_changed(&self) {
        let Some((len, mtime)) = file_meta(&self.path) else {
            return;
        };
        let meta_unchanged = self
            .last_meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|&(prev_len, prev_mtime, checked_at)| {
                prev_len == len
                    && prev_mtime == mtime
                    && checked_at.elapsed() >= Duration::from_millis(50)
            });
        if meta_unchanged {
            return;
        }
        #[cfg(test)]
        self.file_reads.fetch_add(1, Relaxed);
        let Ok(bytes) = larp_keymap::read_keymap_bytes_bounded(&self.path) else {
            return;
        };
        let unchanged = self
            .last_bytes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|prev| prev == &bytes);
        if unchanged {
            *self.last_meta.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((len, mtime, Instant::now()));
        } else {
            let _ = self.reload_now();
        }
    }

    pub(crate) fn spawn_watcher(self: &Arc<Self>, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
        let store = Arc::clone(self);
        std::thread::spawn(move || {
            larp_tracy::thread_name("gameinput: keymap");
            watch_loop(&store, &stop);
        })
    }
}

fn watch_loop(store: &KeymapStore, stop: &AtomicBool) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
        FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    };
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    let parent = store.path.parent().map(Path::to_path_buf);
    let mut handle = INVALID_HANDLE_VALUE;

    while !stop.load(Relaxed) {
        if handle == INVALID_HANDLE_VALUE
            && let Some(ref dir) = parent
            && dir.is_dir()
        {
            let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
            // SAFETY: valid NUL-terminated UTF-16 directory path.
            handle = unsafe {
                FindFirstChangeNotificationW(
                    wide.as_ptr(),
                    0,
                    FILE_NOTIFY_CHANGE_FILE_NAME
                        | FILE_NOTIFY_CHANGE_LAST_WRITE
                        | FILE_NOTIFY_CHANGE_SIZE,
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                // Catch any write that raced before the directory watch handle opened.
                store.reload_if_changed();
            }
        }

        if handle != INVALID_HANDLE_VALUE {
            // SAFETY: `handle` is an open change notification handle.
            let waited = unsafe { WaitForSingleObject(handle, 100) };
            if waited == WAIT_OBJECT_0 {
                // Re-arm BEFORE reading so writes arriving during reload are not missed.
                if unsafe { FindNextChangeNotification(handle) } == 0 {
                    unsafe { FindCloseChangeNotification(handle) };
                    handle = INVALID_HANDLE_VALUE;
                }
                store.reload_if_changed();
            }
        } else {
            std::thread::sleep(Duration::from_millis(100));
            if file_meta(&store.path).is_some() {
                store.reload_if_changed();
            }
        }
    }

    if handle != INVALID_HANDLE_VALUE {
        // SAFETY: `handle` is owned by this loop and closed once on exit.
        unsafe { FindCloseChangeNotification(handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn mouse_buttons_and_the_wheel_count_as_mouse_activity_before_any_gate() {
        let activity = &super::super::tracker::STICK_MOUSE;
        let before = activity.read();
        // The right button down and up: one click (a release is no click).
        assert!(note_button(wm::WM_RBUTTONDOWN, 0));
        assert!(note_button(wm::WM_RBUTTONUP, 0));
        // A notch on a window that is not in front: counted, though not scrolled.
        wheel_scroll(std::ptr::null_mut(), -WHEEL_DELTA);
        let after = activity.read();
        assert!(after.clicks > before.clicks, "{before:?} -> {after:?}");
        assert!(after.wheel > before.wheel, "{before:?} -> {after:?}");
    }

    /// The layout the release ships next to the Runtime (`assets/bindings.ini`).
    const SHIPPED: &str = include_str!("../../../../../assets/bindings.ini");

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "nohitch-mnk-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_layout_saved_with_a_utf8_bom_reads() {
        // Notepad's "UTF-8 with BOM" puts U+FEFF before the first line.
        let b = parse("\u{feff}# my layout\nA = Enter\n").unwrap();
        assert_eq!(b.buttons.len(), 1);
        let b = parse("\u{feff}A = Enter\n").unwrap();
        assert_eq!(b.buttons.len(), 1);
    }

    #[test]
    fn the_shipped_layout_reads() {
        let b = parse(SHIPPED).expect("assets/bindings.ini must parse");
        assert!(b.aim.menus, "the mouse points and clicks on menus");
        let presses = |bit: u32| b.buttons.iter().filter(|(_, x)| *x == bit).map(|(k, _)| *k).collect::<Vec<_>>();
        assert!(presses(A).contains(&13), "Enter is A");
        assert!(presses(MENU).contains(&27), "Esc is Menu");
        assert_eq!(b.axes[larp_keymap::AXIS_NAMES.iter().position(|a| *a == "RT").unwrap()], vec![1], "left click fires");
        assert_eq!(b.axes[larp_keymap::AXIS_NAMES.iter().position(|a| *a == "MoveUp").unwrap()], vec![b'W']);
        assert_eq!(b.sprint, vec![16]);
    }

    #[test]
    fn a_bad_line_names_its_number() {
        let e = parse("A = Enter\nNotAButton = Q\n").err().unwrap();
        assert!(e.starts_with("line 2:"), "{e}");
    }

    #[test]
    fn a_late_poll_still_shows_the_wheel_gap() {
        let mut wheel = Wheel::default();
        wheel.scroll(2 * WHEEL_DELTA);
        assert_eq!(wheel.poll(0), Some(WHEEL_UP));
        // The next poll comes well after the first press and its gap ended:
        // the title must still see the button up between the two notches.
        let late = WHEEL_PULSE_MS + WHEEL_GAP_MS + 10;
        assert_eq!(wheel.poll(late), None);
        assert_eq!(wheel.poll(late + WHEEL_GAP_MS - 1), None);
        assert_eq!(wheel.poll(late + WHEEL_GAP_MS), Some(WHEEL_UP));
    }

    #[test]
    fn a_prompt_poll_keeps_the_old_timing() {
        let mut wheel = Wheel::default();
        wheel.scroll(2 * WHEEL_DELTA);
        assert_eq!(wheel.poll(0), Some(WHEEL_UP));
        assert_eq!(wheel.poll(WHEEL_PULSE_MS - 1), Some(WHEEL_UP));
        assert_eq!(wheel.poll(WHEEL_PULSE_MS), None);
        assert_eq!(wheel.poll(WHEEL_PULSE_MS + WHEEL_GAP_MS), Some(WHEEL_UP));
    }

    #[test]
    fn opposite_keys_are_not_movement() {
        // left, right, up, down at 2..6
        let axes = |held: [f32; 4]| [0.0, 0.0, held[0], held[1], held[2], held[3], 0.0, 0.0, 0.0, 0.0];
        assert!(!moves(&axes([1.0, 1.0, 0.0, 0.0])));
        assert!(!moves(&axes([0.0, 0.0, 1.0, 1.0])));
        assert!(!moves(&axes([1.0, 1.0, 1.0, 1.0])));
        assert!(!moves(&axes([0.0; 4])));
        assert!(moves(&axes([1.0, 0.0, 0.0, 0.0])));
        assert!(moves(&axes([1.0, 1.0, 0.0, 1.0])));
    }

    #[test]
    fn a_hold_restarts_the_sprint_click() {
        // Moving with sprint held all through a hold longer than the click.
        let mut sprint = Sprint::default();
        let mut poll = |t: Instant, holding: bool| {
            let buttons = sprint.step(true, t, SprintMode::Click);
            let typed = PadState { buttons, ..Default::default() };
            super::super::unless_held(typed, holding, &mut sprint).buttons
        };
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        for n in [0, 60, 120, 200] {
            assert_eq!(poll(ms(n), true), 0, "held at {n} ms");
        }
        // After the hold, the click comes as from a standing start.
        assert_eq!(poll(ms(220), false), 0);
        assert_eq!(poll(ms(220) + SPRINT_DELAY, false), LEFT_STICK);
    }

    #[test]
    fn resolve_keymap_source_prefers_env_override_then_state_dir() {
        assert_eq!(
            resolve_keymap_source(Some(OsString::from(r"D:\mine.ini")), Some(PathBuf::from(r"C:\State"))),
            Some(KeymapSource::Override(PathBuf::from(r"D:\mine.ini")))
        );
        assert_eq!(
            resolve_keymap_source(Some(OsString::new()), Some(PathBuf::from(r"C:\State"))),
            Some(KeymapSource::DefaultUser(PathBuf::from(r"C:\State").join("bindings.ini")))
        );
        assert_eq!(
            resolve_keymap_source(None, Some(PathBuf::from(r"C:\State"))),
            Some(KeymapSource::DefaultUser(PathBuf::from(r"C:\State").join("bindings.ini")))
        );
        assert_eq!(resolve_keymap_source(None, None), None);
    }

    #[test]
    fn keymap_store_reloads_live_and_keeps_last_good_on_parse_error() {
        let dir = TempDir::new("reload");
        let path = dir.join("bindings.ini");
        fs::write(&path, "InputMode = auto\nA = Enter\n").unwrap();

        let store = Arc::new(KeymapStore::new(path.clone()));
        assert_eq!(store.reload_now(), ReloadStatus::Loaded);
        assert!(store.enabled());
        assert_eq!(store.input_mode(), InputMode::Auto);
        assert_eq!(store.snapshot().unwrap().buttons, vec![(13, A)]);

        let stop = Arc::new(AtomicBool::new(false));
        let handle = store.spawn_watcher(stop.clone());

        // Atomic write via larp-keymap switches InputMode and A live.
        larp_keymap::patch_file_locked(
            &path,
            &[
                larp_keymap::Patch::Setting { key: "InputMode".into(), value: "controller".into() },
                larp_keymap::Patch::ActionSlots { action: "A".into(), primary: Some("F".into()), secondary: None },
            ],
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while store.input_mode() != InputMode::Controller && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(store.input_mode(), InputMode::Controller);
        assert_eq!(store.snapshot().unwrap().buttons, vec![(b'F', A)]);

        // Writing a broken file keeps the last good snapshot and names the bad line.
        fs::write(&path, "A = F\nNotAValidKey = Z\n").unwrap();
        match store.reload_now() {
            ReloadStatus::ParseFailed(msg) => assert!(msg.starts_with("line 2:"), "{msg}"),
            other => panic!("expected ParseFailed, got {other:?}"),
        }
        assert!(store.enabled());
        assert_eq!(store.input_mode(), InputMode::Controller);
        assert_eq!(store.snapshot().unwrap().buttons, vec![(b'F', A)]);

        stop.store(true, Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn keymap_store_missing_at_boot_activates_when_good_file_appears() {
        let dir = TempDir::new("boot-missing");
        let path = dir.join("bindings.ini");

        let store = Arc::new(KeymapStore::new(path.clone()));
        assert_eq!(store.reload_now(), ReloadStatus::NotFound);
        assert!(!store.enabled());
        assert_eq!(store.input_mode(), InputMode::Auto);

        let stop = Arc::new(AtomicBool::new(false));
        let handle = store.spawn_watcher(stop.clone());

        fs::write(&path, "InputMode = kbm\nPromptProfile = playstation\nProfileIndicator = off\nA = Space\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !store.enabled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(store.enabled());
        assert_eq!(store.input_mode(), InputMode::Kbm);
        assert_eq!(store.prompt_profile(), PromptProfile::PlayStation);
        assert!(!store.profile_indicator());

        stop.store(true, Relaxed);
        handle.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn keymap_store_retries_sharing_violation_and_never_drops_kbm() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TempDir::new("sharing");
        let path = dir.join("bindings.ini");
        fs::write(&path, "InputMode = auto\nA = Enter\n").unwrap();

        let store = KeymapStore::new(path.clone());
        assert_eq!(store.reload_now(), ReloadStatus::Loaded);
        assert!(store.enabled());

        // Hold an exclusive lock (share_mode = 0) briefly, then release so retry succeeds.
        let locked = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(35));
            drop(locked);
        });
        assert_eq!(store.reload_now(), ReloadStatus::Loaded);
        releaser.join().unwrap();

        // Hold an exclusive lock longer than the retry window: reload returns TransientError
        // and KB+M stays ON with the last good snapshot.
        let held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert_eq!(store.reload_now(), ReloadStatus::TransientError);
        assert!(store.enabled(), "transient sharing violation must never turn KB+M off");
        assert_eq!(store.snapshot().unwrap().buttons, vec![(13, A)]);
        drop(held);
    }

    #[test]
    fn keymap_store_live_reload_publishes_aim_and_sensitivity_atomics_to_runtime() {
        let _guard = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = TempDir::new("live-aim");
        let path = dir.join("bindings.ini");
        fs::write(
            &path,
            "InputMode = auto\nSensitivity = 0.045\nAimSensitivity = 0.0015\nInvertY = off\nMenuMouse = off\nA = Enter\n",
        )
        .unwrap();

        let store = Arc::new(KeymapStore::new(path.clone()).with_runtime_publish());
        assert_eq!(store.reload_now(), ReloadStatus::Loaded);
        assert!((store.sensitivity() - 0.045).abs() < 1e-6);
        assert!((store.aim_sensitivity() - 0.0015).abs() < 1e-7);
        assert!(!store.invert_y());
        assert!(!store.menu_mouse());
        assert!((crate::mouselook::aim_sensitivity() - 0.0015).abs() < 1e-7);
        assert!(!crate::mouselook::invert_y());
        assert!(!crate::mouselook::menu_mouse_enabled());
        assert!(crate::mouselook::kbm_allowed());
        assert!(!super::super::menumouse::allowed());

        let stop = Arc::new(AtomicBool::new(false));
        let handle = store.spawn_watcher(stop.clone());

        larp_keymap::patch_file_locked(
            &path,
            &[
                larp_keymap::Patch::Setting { key: "Sensitivity".into(), value: "0.09".into() },
                larp_keymap::Patch::Setting { key: "AimSensitivity".into(), value: "0.004".into() },
                larp_keymap::Patch::Setting { key: "InvertY".into(), value: "on".into() },
                larp_keymap::Patch::Setting { key: "MenuMouse".into(), value: "on".into() },
            ],
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while !crate::mouselook::invert_y() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!((store.sensitivity() - 0.09).abs() < 1e-6);
        assert!((store.aim_sensitivity() - 0.004).abs() < 1e-7);
        assert!(store.invert_y());
        assert!(store.menu_mouse());
        assert!((crate::mouselook::aim_sensitivity() - 0.004).abs() < 1e-7);
        assert!(crate::mouselook::invert_y());
        assert!(crate::mouselook::menu_mouse_enabled());
        assert!(super::super::menumouse::allowed());

        // Switching to Controller Only live disables both mouselook and menumouse atomics.
        larp_keymap::patch_file_locked(
            &path,
            &[larp_keymap::Patch::Setting { key: "InputMode".into(), value: "controller".into() }],
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while crate::mouselook::kbm_allowed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!crate::mouselook::kbm_allowed());
        assert!(!super::super::menumouse::allowed());

        stop.store(true, Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn invert_y_flips_stick_emulated_mouse_look_matching_native_look() {
        let now = Instant::now();
        let dt = Duration::from_millis(8);

        let mut normal = Mouse::default();
        normal.update_look([10, -20], now, dt, 0.045, false);
        assert!(normal.stick[0] > 0.0, "mouse right -> positive right_x");
        assert!(normal.stick[1] > 0.0, "mouse up with InvertY off -> positive right_y");

        let mut inverted = Mouse::default();
        inverted.update_look([10, -20], now, dt, 0.045, true);
        assert!((inverted.stick[0] - normal.stick[0]).abs() < 1e-6, "InvertY must not alter X axis");
        assert!((inverted.stick[1] + normal.stick[1]).abs() < 1e-6, "InvertY must negate Y axis cleanly");
        assert!(inverted.stick[1] < 0.0, "mouse up with InvertY on -> negative right_y");

        // Downward movement also mirrors cleanly.
        let mut down_normal = Mouse::default();
        down_normal.update_look([0, 20], now, dt, 0.045, false);
        let mut down_inverted = Mouse::default();
        down_inverted.update_look([0, 20], now, dt, 0.045, true);
        assert!(down_normal.stick[1] < 0.0);
        assert!(down_inverted.stick[1] > 0.0);
        assert!((down_inverted.stick[1] + down_normal.stick[1]).abs() < 1e-6);
    }

    #[test]
    fn mouse_activity_accumulates_into_tracker_stick_mouse_counters() {
        let _guard = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = super::super::tracker::STICK_MOUSE.read();

        super::super::tracker::STICK_MOUSE.motion(20);
        assert!(note_button(wm::WM_LBUTTONDOWN, 0));
        assert!(note_button(wm::WM_LBUTTONUP, 0));
        wheel_scroll(std::ptr::null_mut(), -WHEEL_DELTA);

        let after = super::super::tracker::STICK_MOUSE.read();
        assert_eq!(after.motion, before.motion + 20);
        assert_eq!(after.clicks, before.clicks + 1);
        assert_eq!(after.wheel, before.wheel + 1);
        forget_buttons();
    }

    #[test]
    fn clamped_extreme_sensitivity_never_produces_nan_or_inf_stick() {
        let b = parse("Sensitivity = 1e38\nA = Enter\n").unwrap();
        let mut m = Mouse::default();
        m.update_look([500, -500], Instant::now(), Duration::from_millis(8), b.sensitivity, false);
        assert!(m.stick[0].is_finite() && m.stick[1].is_finite(), "stick must stay finite: {:?}", m.stick);
        assert!(m.stick[0].abs() <= 1.001 && m.stick[1].abs() <= 1.001, "stick out of bounds: {:?}", m.stick);
    }

    #[test]
    fn keymap_access_distinguishes_per_user_writable_override_readonly_and_missing() {
        let state_dir = TempDir::new("access-state");
        let custom_dir = TempDir::new("access-custom");
        let user_keymap = state_dir.join("bindings.ini");
        let custom_keymap = custom_dir.join("bindings.ini");

        // Missing per-user keymap -> NoKeymap (read-only).
        assert_eq!(
            keymap_access_for(Some(&user_keymap), Some(&state_dir)),
            KeymapAccess::NoKeymap
        );
        assert_eq!(keymap_access_for(None, Some(&state_dir)), KeymapAccess::NoKeymap);

        // Existing per-user keymap -> Writable (even if passed via LARP_MNK_BINDINGS by Deck).
        fs::write(&user_keymap, "A = Enter\n").unwrap();
        assert_eq!(
            keymap_access_for(Some(&user_keymap), Some(&state_dir)),
            KeymapAccess::Writable(user_keymap.clone())
        );

        // Custom override path in a different folder -> ReadOnlyOverride.
        fs::write(&custom_keymap, "A = Space\n").unwrap();
        assert_eq!(
            keymap_access_for(Some(&custom_keymap), Some(&state_dir)),
            KeymapAccess::ReadOnlyOverride(custom_keymap.clone())
        );
        // No state dir + custom override -> ReadOnlyOverride.
        assert_eq!(
            keymap_access_for(Some(&custom_keymap), None),
            KeymapAccess::ReadOnlyOverride(custom_keymap)
        );
    }

    #[test]
    fn latched_mouse_buttons_and_sprint_reset_on_f10_open_and_focus_loss() {
        let _guard = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        forget_buttons();
        *lock_sprint() = Sprint::default();

        // Latch left mouse button and engage sprint.
        assert!(note_button(wm::WM_LBUTTONDOWN, 0));
        assert!(latched(1));
        let now = Instant::now();
        let _ = lock_sprint().step(true, now, SprintMode::Click);
        assert!(lock_sprint().since.is_some());

        // Suspending input on F10 open or focus loss must clear latched mouse buttons and sprint state.
        let mut m = Mouse { centered: true, stick: [0.5, -0.5], ..Default::default() };
        suspend_input_state(&mut m);
        assert!(!latched(1), "latched mouse button must be cleared on F10/focus-loss");
        assert!(lock_sprint().since.is_none(), "sprint state must be reset on F10/focus-loss");
        assert!(!m.centered);
        assert_eq!(m.stick, [0.0; 2]);
    }

    #[test]
    fn watch_loop_does_not_read_file_on_idle_timeout() {
        let dir = TempDir::new("idle-watch");
        let path = dir.join("bindings.ini");
        fs::write(&path, "InputMode = auto\nA = Enter\n").unwrap();

        let store = Arc::new(KeymapStore::new(path.clone()));
        assert_eq!(store.reload_now(), ReloadStatus::Loaded);

        let stop = Arc::new(AtomicBool::new(false));
        let handle = store.spawn_watcher(stop.clone());
        // Allow initial watcher setup to settle, then observe 350ms of idle timeouts.
        std::thread::sleep(Duration::from_millis(80));
        let reads_before = store.file_read_count();
        std::thread::sleep(Duration::from_millis(350));
        let reads_after = store.file_read_count();
        assert_eq!(
            reads_after, reads_before,
            "watch_loop must not read bindings.ini on idle timeouts (reads: {reads_before} -> {reads_after})"
        );

        // Actual file write still triggers reload promptly.
        larp_keymap::patch_file_locked(
            &path,
            &[larp_keymap::Patch::Setting { key: "InputMode".into(), value: "kbm".into() }],
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while store.input_mode() != InputMode::Kbm && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(store.input_mode(), InputMode::Kbm);

        stop.store(true, Relaxed);
        handle.join().unwrap();
    }
}
