//! Display sizing, process DPI awareness, drift tracking, and swap-chain scaling policy.
//!
//! By default the Runtime declares itself per-monitor DPI aware (v2, loaded
//! dynamically with fallback to v1 / system awareness on older Windows builds)
//! before any window is created, sizes the borderless window and swap-chain
//! buffers to the monitor's exact physical pixel size on 16:9 monitors (or keeps
//! non-16:9 monitors unstretched at the largest fitting 16:9 title size),
//! reports that same size to the title for UI, post-processing, and DLSS/FSR
//! output, and asks DXGI for unscaled presentation (`DXGI_SCALING_NONE`, falling
//! back to `DXGI_SCALING_STRETCH` if refused).
//!
//! Environment overrides:
//! - `LARP_RESOLUTION=WxH`: explicit output and swap-chain buffer size override
//!   (unsupported sizes are clamped to the nearest supported 16:9 size with a
//!   warning).
//! - `LARP_BORDERLESS=off|0|false|windowed`: start in a framed window instead of
//!   borderless.
//! - `LARP_EDGE_DPI_AWARE=off|0|false|no`: opt out of DPI awareness (on by
//!   default; uses the process's logical coordinate space consistently).
//! - `LARP_EDGE_SCALING=none|stretch`: override DXGI swap-chain scaling (default:
//!   `DXGI_SCALING_NONE` when buffers match the window, `DXGI_SCALING_STRETCH`
//!   when buffers differ from the window size).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Dxgi::{DXGI_SCALING, DXGI_SCALING_NONE, DXGI_SCALING_STRETCH};

/// The five 16:9 output sizes the title supports, largest first.
pub const TITLE_OUTPUT_SIZES: [(u32, u32); 5] = [
    (3840, 2160),
    (2560, 1440),
    (1920, 1080),
    (1664, 936),
    (1280, 720),
];

/// Process DPI awareness level actually active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiAwareness {
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` (Windows 10 1703+).
    PerMonitorV2,
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE` / `PROCESS_PER_MONITOR_DPI_AWARE` (Windows 8.1+).
    PerMonitorV1,
    /// `DPI_AWARENESS_CONTEXT_SYSTEM_AWARE` / `SetProcessDPIAware`.
    System,
    /// DPI-unaware (Windows virtualizes monitor and window coordinates).
    Unaware,
}

impl DpiAwareness {
    /// Label used in the startup display log line.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PerMonitorV2 => "per-monitor-v2",
            Self::PerMonitorV1 => "per-monitor-v1",
            Self::System => "system",
            Self::Unaware => "unaware",
        }
    }

    /// Whether Win32 monitor/window APIs return physical monitor pixels in this process.
    pub const fn uses_physical_coords(self) -> bool {
        matches!(self, Self::PerMonitorV2 | Self::PerMonitorV1)
    }
}

/// Outcome of parsing a `LARP_RESOLUTION` value against [`TITLE_OUTPUT_SIZES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedResolution {
    /// Exact match for one of [`TITLE_OUTPUT_SIZES`].
    Exact((u32, u32)),
    /// Valid `WxH` not in [`TITLE_OUTPUT_SIZES`], clamped to a supported 16:9 size.
    Clamped { requested: (u32, u32), supported: (u32, u32) },
}

impl ParsedResolution {
    /// The resolved supported 16:9 size.
    pub const fn size(self) -> (u32, u32) {
        match self {
            Self::Exact(s) => s,
            Self::Clamped { supported, .. } => supported,
        }
    }
}

/// How the game window is presented on the monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Borderless window covering the monitor when aspect ratio matches (within 1%).
    Borderless,
    /// Framed window; `client` holds the window's client size in the process's
    /// coordinate space when known (from `GetClientRect` or usable work area),
    /// or `None` before the window exists.
    Windowed { client: Option<(u32, u32)> },
}

/// Inputs to the pure display sizing decision ([`decide_sizes`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayInput {
    /// Monitor size in the process's coordinate space `(width, height)`.
    pub monitor: (u32, u32),
    /// Monitor Windows DPI scale factor (`1.0` at 100%, `1.25` at 125%, `1.5` at 150%).
    pub dpi_scale: f32,
    /// Explicit resolution override from `LARP_RESOLUTION`, if set.
    pub override_size: Option<(u32, u32)>,
    /// Borderless (default) or windowed.
    pub mode: WindowMode,
}

/// Decided display, window, swap-chain buffer, and title output sizes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplaySizes {
    /// Monitor size in the process's coordinate space.
    pub monitor: (u32, u32),
    /// Window client size.
    pub window: (u32, u32),
    /// Swap-chain back-buffer size.
    pub buffers: (u32, u32),
    /// Output size reported to the title (UI, post-processing, DLSS/FSR output).
    pub title_output: (u32, u32),
    /// Monitor Windows DPI scale factor (e.g. `1.25` for 125%).
    pub dpi_scale: f32,
    /// Whether the window runs borderless (false on non-16:9 monitors to avoid stretch).
    pub borderless: bool,
    /// Whether an explicit `LARP_RESOLUTION` override was applied.
    pub override_used: bool,
}

/// Swap-chain scaling preference from `LARP_EDGE_SCALING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalingPref {
    /// Unscaled (`DXGI_SCALING_NONE`, falling back to stretch) when buffers match
    /// the window; stretched when buffers differ from the window.
    Auto,
    /// Always try `DXGI_SCALING_NONE` first, falling back to stretch if DXGI refuses.
    None,
    /// Always use `DXGI_SCALING_STRETCH`.
    Stretch,
}

/// What came of asking DXGI for a swap chain with [`scalings_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// Stretch was asked for directly; nothing special to report.
    Quiet,
    /// Swap chain was created unscaled (`DXGI_SCALING_NONE`).
    Unscaled,
    /// DXGI refused `DXGI_SCALING_NONE` and accepted `DXGI_SCALING_STRETCH`.
    StretchInstead,
    /// DXGI refused both `DXGI_SCALING_NONE` and `DXGI_SCALING_STRETCH`.
    BothRefused,
}

/// Change in alignment between a title/upscaler size and live swap-chain buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drift {
    /// `source` and live `buffers` no longer match (or changed to a new mismatch).
    Diverged { source: (u32, u32), buffers: (u32, u32) },
    /// Previously drifted pair returned to exact 1:1 alignment.
    Aligned((u32, u32)),
}

/// Tracks mismatches between a source size (title plane or upscaler output) and
/// live swap-chain buffers, emitting one transition per change without spamming
/// repeated identical frames.
#[derive(Debug, Default)]
pub struct DriftWatch {
    last_diverged: Option<((u32, u32), (u32, u32))>,
}

impl DriftWatch {
    pub const fn new() -> Self {
        Self { last_diverged: None }
    }

    /// Observes `(source, buffers)` and reports a transition when drift starts,
    /// changes to different dimensions, or recovers back to 1:1.
    pub fn see(&mut self, source: (u32, u32), buffers: (u32, u32)) -> Option<Drift> {
        if source.0 == 0 || source.1 == 0 || buffers.0 == 0 || buffers.1 == 0 {
            return None;
        }
        if source == buffers {
            if self.last_diverged.take().is_some() {
                return Some(Drift::Aligned(buffers));
            }
            return None;
        }
        let pair = (source, buffers);
        if self.last_diverged == Some(pair) {
            return None;
        }
        self.last_diverged = Some(pair);
        Some(Drift::Diverged { source, buffers })
    }
}

/// Whether `picture` fills `screen` without aspect distortion: same aspect ratio
/// within 1%.
pub fn same_shape(picture: (u32, u32), screen: (u32, u32)) -> bool {
    let (pw, ph) = (f64::from(picture.0), f64::from(picture.1));
    let (sw, sh) = (f64::from(screen.0), f64::from(screen.1));
    if pw <= 0.0 || ph <= 0.0 || sw <= 0.0 || sh <= 0.0 {
        return false;
    }
    ((pw / ph) / (sw / sh) - 1.0).abs() <= 0.01
}

/// Clamps an arbitrary non-zero `size` to [`TITLE_OUTPUT_SIZES`]: exact match
/// when listed, else the largest supported 16:9 size that fits (`w <= size.0 &&
/// h <= size.1`), or `(1280, 720)` when smaller than 720p.
pub fn clamp_to_supported(size: (u32, u32)) -> ParsedResolution {
    if TITLE_OUTPUT_SIZES.contains(&size) {
        return ParsedResolution::Exact(size);
    }
    let supported = TITLE_OUTPUT_SIZES
        .iter()
        .copied()
        .find(|&(w, h)| w <= size.0 && h <= size.1)
        .unwrap_or(*TITLE_OUTPUT_SIZES.last().unwrap());
    ParsedResolution::Clamped { requested: size, supported }
}

/// Parses a `WxH` string and clamps unsupported sizes to [`TITLE_OUTPUT_SIZES`].
/// Single parser shared by startup display sizing and `larp-hle::settings`.
pub fn parse_resolution(text: &str) -> Option<ParsedResolution> {
    parse_size(text).map(clamp_to_supported)
}

/// Chooses the monitor size in one consistent coordinate space: physical pixels
/// when the process is per-monitor DPI aware, logical pixels when DPI-unaware
/// (`LARP_EDGE_DPI_AWARE=off`) so monitor, `GetClientRect`, and `SetWindowPos`
/// never mix coordinate spaces.
pub fn coordinate_space_monitor(physical: (u32, u32), logical: (u32, u32), dpi_aware: bool) -> (u32, u32) {
    if dpi_aware { physical } else { logical }
}

/// Scales `size` down to fit inside `bounds` while keeping its aspect ratio;
/// unchanged when it already fits.
fn fit_preserving_aspect(bounds: (u32, u32), size: (u32, u32)) -> (u32, u32) {
    let (bw, bh) = bounds;
    let (w, h) = size;
    if bw == 0 || bh == 0 || w == 0 || h == 0 || (w <= bw && h <= bh) {
        return size;
    }
    let scale = f64::min(f64::from(bw) / f64::from(w), f64::from(bh) / f64::from(h));
    (
        ((f64::from(w) * scale).round() as u32).max(1),
        ((f64::from(h) * scale).round() as u32).max(1),
    )
}

/// Pure display sizing decision: given the monitor's size in the process's
/// coordinate space, its Windows DPI scale, an optional `LARP_RESOLUTION`
/// override, and whether borderless or windowed was requested, returns the
/// sizes for the window, swap-chain buffers, and title output.
///
/// - Because the process is per-monitor DPI aware by default, `dpi_scale` never
///   shrinks or divides the pixel sizes: Windows performs zero scaling.
/// - Because the title only renders the five 16:9 sizes in
///   [`TITLE_OUTPUT_SIZES`], non-16:9 monitors (such as 21:9 `3440x1440` or
///   16:10 `2560x1600`) pick the largest fitting 16:9 size and stay windowed
///   (unstretched) instead of distorting the picture across borderless.
/// - Unsupported `override_size` values are clamped to the nearest fitting 16:9
///   supported size so `display` and `settings` always agree.
pub fn decide_sizes(input: DisplayInput) -> DisplaySizes {
    let monitor = input.monitor;
    let dpi_scale = if input.dpi_scale.is_finite() && input.dpi_scale > 0.0 {
        input.dpi_scale
    } else {
        1.0
    };
    let override_size = input
        .override_size
        .filter(|&(w, h)| w > 0 && h > 0)
        .map(|s| clamp_to_supported(s).size());
    let override_used = override_size.is_some();

    let (borderless, window, buffers, title_output) = match (input.mode, override_size) {
        (WindowMode::Borderless, None) => {
            let title = clamp_to_supported(monitor).size();
            if same_shape(title, monitor) {
                (true, monitor, monitor, title)
            } else {
                // Non-16:9 monitor: keep unstretched 16:9 window matching title_output.
                let win = fit_preserving_aspect(monitor, title);
                (false, win, win, title)
            }
        }
        (WindowMode::Borderless, Some(ov)) => {
            if same_shape(ov, monitor) {
                (true, monitor, ov, ov)
            } else {
                let win = fit_preserving_aspect(monitor, ov);
                (false, win, ov, ov)
            }
        }
        (WindowMode::Windowed { client }, None) => {
            if let Some(c) = client.filter(|&(w, h)| w > 0 && h > 0) {
                let title = clamp_to_supported(c).size();
                (false, c, c, title)
            } else {
                let title = clamp_to_supported(monitor).size();
                (false, title, title, title)
            }
        }
        (WindowMode::Windowed { client }, Some(ov)) => {
            let win = client
                .filter(|&(w, h)| w > 0 && h > 0)
                .unwrap_or_else(|| fit_preserving_aspect(monitor, ov));
            (false, win, ov, ov)
        }
    };

    DisplaySizes {
        monitor,
        window,
        buffers,
        title_output,
        dpi_scale,
        borderless,
        override_used,
    }
}

/// Chooses the swap-chain buffer size for a present or initial creation.
///
/// - When an explicit `LARP_RESOLUTION` override is active, buffers keep the
///   override size.
/// - While `start_borderless` is still queued on the window's thread
///   (`borderless_pending`), keep the already-chosen monitor size instead of
///   transiently resizing to the pre-borderless framed client rect.
/// - Otherwise use the window's client size (`client`, from `GetClientRect`),
///   falling back to `current` / `decided.buffers` / `fallback` when the window
///   is minimized (`0x0`) or unavailable.
pub fn pick_buffer_size(
    decided: Option<DisplaySizes>,
    client: Option<(u32, u32)>,
    borderless_pending: bool,
    current: Option<(u32, u32)>,
    fallback: (u32, u32),
) -> (u32, u32) {
    if let Some(d) = decided
        && d.override_used
        && d.buffers.0 > 0
        && d.buffers.1 > 0
    {
        return d.buffers;
    }
    let keep = current
        .filter(|&(w, h)| w > 0 && h > 0)
        .or_else(|| decided.map(|d| d.buffers).filter(|&(w, h)| w > 0 && h > 0))
        .unwrap_or(fallback);
    if borderless_pending {
        return keep;
    }
    client.filter(|&(w, h)| w > 0 && h > 0).unwrap_or(keep)
}

impl DisplaySizes {
    /// One grep-able startup line describing the decided sizes.
    pub fn log_line(&self, awareness: DpiAwareness) -> String {
        let mode = match (self.borderless, self.override_used) {
            (true, false) => "borderless",
            (true, true) => "borderless, override=LARP_RESOLUTION",
            (false, false) => "windowed",
            (false, true) => "windowed, override=LARP_RESOLUTION",
        };
        let pct = (self.dpi_scale * 100.0).round() as u32;
        let aware = awareness.as_str();
        format!(
            "display: native size {}x{} ({mode}) buffers={}x{} window={}x{} dpi_scale={:.2} ({pct}%) dpi_aware={aware} title_output={}x{}",
            self.monitor.0,
            self.monitor.1,
            self.buffers.0,
            self.buffers.1,
            self.window.0,
            self.window.1,
            self.dpi_scale,
            self.title_output.0,
            self.title_output.1,
        )
    }
}

/// Parses a `WxH` size string (case-insensitive `x`, spaces trimmed).
pub fn parse_size(text: &str) -> Option<(u32, u32)> {
    let trimmed = text.trim();
    let (w, h) = trimmed.split_once(['x', 'X'])?;
    let w = w.trim().parse::<u32>().ok()?;
    let h = h.trim().parse::<u32>().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

/// Parses `LARP_BORDERLESS` (default `true`; `off`, `0`, `false`, `windowed` -> `false`).
pub fn parse_borderless(value: Option<&str>) -> bool {
    let Some(v) = value else { return true };
    !matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "windowed")
}

/// Parses `LARP_EDGE_DPI_AWARE` (default `true`; `off`, `0`, `false`, `no` -> `false`).
pub fn parse_dpi_aware(value: Option<&str>) -> bool {
    let Some(v) = value else { return true };
    !matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no")
}

/// Parses `LARP_EDGE_SCALING`: unset or `auto` -> [`ScalingPref::Auto`],
/// `none` -> [`ScalingPref::None`], `stretch`/`off`/`0`/`false`/`no` ->
/// [`ScalingPref::Stretch`].
pub fn parse_scaling_pref(value: Option<&str>) -> Result<ScalingPref, String> {
    let Some(v) = value else { return Ok(ScalingPref::Auto) };
    match v.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Ok(ScalingPref::Auto),
        "none" => Ok(ScalingPref::None),
        "stretch" | "off" | "0" | "false" | "no" => Ok(ScalingPref::Stretch),
        _ => Err(format!("LARP_EDGE_SCALING={v} is not none, stretch or auto")),
    }
}

/// Ordered DXGI scaling modes to try when creating a swap chain.
pub fn scalings_for(pref: ScalingPref, exact_match: bool, none_refused: bool) -> &'static [DXGI_SCALING] {
    let want_none = match pref {
        ScalingPref::Auto => exact_match,
        ScalingPref::None => true,
        ScalingPref::Stretch => false,
    };
    if want_none && !none_refused {
        &[DXGI_SCALING_NONE, DXGI_SCALING_STRETCH]
    } else {
        &[DXGI_SCALING_STRETCH]
    }
}

/// Classifies the outcome of trying `tried` scalings via [`made_with`].
pub fn fallback(tried: &[DXGI_SCALING], made: bool, refusals: usize) -> Fallback {
    if tried.first() != Some(&DXGI_SCALING_NONE) {
        return Fallback::Quiet;
    }
    match (made, refusals) {
        (true, 0) => Fallback::Unscaled,
        (true, _) => Fallback::StretchInstead,
        (false, _) => Fallback::BothRefused,
    }
}

/// Tries `make` with each scaling in `tried` until one succeeds.
pub fn made_with<T, E>(
    tried: &[DXGI_SCALING],
    mut make: impl FnMut(DXGI_SCALING) -> Result<T, E>,
) -> (Option<T>, Vec<E>) {
    let mut refused = Vec::new();
    for &scaling in tried {
        match make(scaling) {
            Ok(made) => return (Some(made), refused),
            Err(e) => refused.push(e),
        }
    }
    (None, refused)
}

static DECIDED: Mutex<Option<DisplaySizes>> = Mutex::new(None);
static LIVE_BUFFERS: Mutex<Option<(u32, u32)>> = Mutex::new(None);
static AWARENESS: OnceLock<DpiAwareness> = OnceLock::new();
static SCALING_PREF: OnceLock<ScalingPref> = OnceLock::new();
static NONE_REFUSED: AtomicBool = AtomicBool::new(false);
static PRESENT_DRIFT: Mutex<DriftWatch> = Mutex::new(DriftWatch::new());
static UPSCALER_DRIFT: Mutex<DriftWatch> = Mutex::new(DriftWatch::new());

fn scaling_pref() -> ScalingPref {
    *SCALING_PREF.get_or_init(|| {
        let raw = std::env::var("LARP_EDGE_SCALING").ok();
        match parse_scaling_pref(raw.as_deref()) {
            Ok(pref) => pref,
            Err(text) => {
                tracing::warn!(refused = %text, "display: LARP_EDGE_SCALING value not understood; using auto");
                ScalingPref::Auto
            }
        }
    })
}

/// Returns the current display sizing decision, once [`at_start`] has run.
pub fn decided() -> Option<DisplaySizes> {
    *DECIDED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Returns the active process DPI awareness level decided at startup.
pub fn awareness() -> DpiAwareness {
    AWARENESS.get().copied().unwrap_or(DpiAwareness::Unaware)
}

/// Records the live swap-chain back-buffer dimensions after creation or resize.
pub(crate) fn set_live_buffers(buffers: (u32, u32)) {
    if buffers.0 > 0 && buffers.1 > 0 {
        *LIVE_BUFFERS.lock().unwrap_or_else(|e| e.into_inner()) = Some(buffers);
    }
}

/// Returns the live swap-chain back-buffer dimensions, if a swap chain exists.
pub fn live_buffers() -> Option<(u32, u32)> {
    *LIVE_BUFFERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Logs whenever the title's presented plane size drifts from (or realigns with)
/// the live swap-chain buffer size.
pub(crate) fn note_present_drift(title_plane: (u32, u32), buffers: (u32, u32)) {
    let mut watch = PRESENT_DRIFT.lock().unwrap_or_else(|e| e.into_inner());
    match watch.see(title_plane, buffers) {
        Some(Drift::Diverged { source, buffers }) => tracing::warn!(
            title_plane = format_args!("{}x{}", source.0, source.1),
            buffers = format_args!("{}x{}", buffers.0, buffers.1),
            "display: presented plane size differs from swap-chain buffers (picture will be resampled)"
        ),
        Some(Drift::Aligned(size)) => tracing::info!(
            size = format_args!("{}x{}", size.0, size.1),
            "display: presented plane size matches swap-chain buffers again (1:1)"
        ),
        None => {}
    }
}

/// Logs whenever the title's DLSS/FSR upscaler output size drifts from (or
/// realigns with) the live swap-chain buffer size.
pub(crate) fn note_upscaler_drift(upscale: (u32, u32), fsr: bool) {
    let Some(buffers) = live_buffers().or_else(|| decided().map(|d| d.buffers)) else {
        return;
    };
    let mut watch = UPSCALER_DRIFT.lock().unwrap_or_else(|e| e.into_inner());
    let upscaler = if fsr { "FSR" } else { "DLSS" };
    match watch.see(upscale, buffers) {
        Some(Drift::Diverged { source, buffers }) => tracing::warn!(
            upscale = format_args!("{}x{}", source.0, source.1),
            buffers = format_args!("{}x{}", buffers.0, buffers.1),
            upscaler,
            "upscaler: output size differs from live swap-chain buffers"
        ),
        Some(Drift::Aligned(size)) => tracing::info!(
            size = format_args!("{}x{}", size.0, size.1),
            upscaler,
            "upscaler: output size matches live swap-chain buffers again (1:1)"
        ),
        None => {}
    }
}

/// Declares process DPI awareness dynamically via `GetProcAddress` so the binary
/// does not statically require Windows 10 1703 (`SetProcessDpiAwarenessContext`),
/// and accurately distinguishes per-monitor v2, per-monitor v1, system, and
/// unaware states.
fn enable_dpi_awareness() -> DpiAwareness {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::core::{PCSTR, w};

    const PER_MONITOR_V2: isize = -4;
    const PER_MONITOR_V1: isize = -3;
    const SYSTEM_AWARE: isize = -2;
    const PROCESS_PER_MONITOR_DPI_AWARE: i32 = 2;

    type SetProcessDpiAwarenessContextFn = unsafe extern "system" fn(isize) -> i32;
    type GetThreadDpiAwarenessContextFn = unsafe extern "system" fn() -> isize;
    type AreDpiAwarenessContextsEqualFn = unsafe extern "system" fn(isize, isize) -> i32;
    type SetProcessDpiAwarenessFn = unsafe extern "system" fn(i32) -> i32;
    type SetProcessDPIAwareFn = unsafe extern "system" fn() -> i32;

    // SAFETY: dynamic symbol lookup on standard system DLLs (`user32`, `shcore`)
    // and plain process-wide DPI awareness calls before any window is created.
    unsafe {
        let user32 = GetModuleHandleW(w!("user32.dll")).ok();
        if let Some(u32_mod) = user32 {
            let set_ctx: Option<SetProcessDpiAwarenessContextFn> =
                GetProcAddress(u32_mod, PCSTR(c"SetProcessDpiAwarenessContext".as_ptr().cast()))
                    .map(|p| std::mem::transmute(p));
            if let Some(set_ctx) = set_ctx {
                if set_ctx(PER_MONITOR_V2) != 0 {
                    return DpiAwareness::PerMonitorV2;
                }
                // May have failed because a manifest/host already declared awareness;
                // inspect the exact context before trying lower levels.
                let get_ctx: Option<GetThreadDpiAwarenessContextFn> =
                    GetProcAddress(u32_mod, PCSTR(c"GetThreadDpiAwarenessContext".as_ptr().cast()));
                let eq_ctx: Option<AreDpiAwarenessContextsEqualFn> =
                    GetProcAddress(u32_mod, PCSTR(c"AreDpiAwarenessContextsEqual".as_ptr().cast()))
                        .map(|p| std::mem::transmute(p));
                if let (Some(get_ctx), Some(eq_ctx)) = (get_ctx, eq_ctx) {
                    let cur = get_ctx();
                    if eq_ctx(cur, PER_MONITOR_V2) != 0 {
                        return DpiAwareness::PerMonitorV2;
                    }
                    if eq_ctx(cur, PER_MONITOR_V1) != 0 {
                        return DpiAwareness::PerMonitorV1;
                    }
                    if eq_ctx(cur, SYSTEM_AWARE) != 0 {
                        return DpiAwareness::System;
                    }
                }
                if set_ctx(PER_MONITOR_V1) != 0 {
                    return DpiAwareness::PerMonitorV1;
                }
            }
        }
        // Fallback for Windows 8.1 / early Windows 10 without SetProcessDpiAwarenessContext.
        if let Ok(shcore) = LoadLibraryW(w!("shcore.dll")) {
            let set_aware: Option<SetProcessDpiAwarenessFn> =
                GetProcAddress(shcore, PCSTR(c"SetProcessDpiAwareness".as_ptr().cast()))
                    .map(|p| std::mem::transmute(p));
            if let Some(set_aware) = set_aware {
                let hr = set_aware(PROCESS_PER_MONITOR_DPI_AWARE);
                if hr >= 0 {
                    return DpiAwareness::PerMonitorV1;
                }
            }
        }
        if let Some(u32_mod) = user32 {
            let set_legacy: Option<SetProcessDPIAwareFn> =
                GetProcAddress(u32_mod, PCSTR(c"SetProcessDPIAware".as_ptr().cast()))
                    .map(|p| std::mem::transmute(p));
            if let Some(set_legacy) = set_legacy
                && set_legacy() != 0
            {
                return DpiAwareness::System;
            }
        }
    }
    DpiAwareness::Unaware
}

/// Queries the monitor for `hwnd` (or the primary monitor when `hwnd` is `None`),
/// returning `(monitor_size, work_area_size, dpi_scale)` in ONE coordinate space
/// matching `awareness`: physical pixels when per-monitor aware, logical pixels
/// when unaware (`LARP_EDGE_DPI_AWARE=off`).
fn query_monitor(hwnd: Option<*mut c_void>, awareness: DpiAwareness) -> ((u32, u32), Option<(u32, u32)>, f32) {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
        MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFOEXW, MonitorFromPoint,
        MonitorFromWindow,
    };
    use windows::core::PCWSTR;
    #[link(name = "shcore")]
    unsafe extern "system" {
        fn GetDpiForMonitor(monitor: *mut c_void, kind: u32, x: *mut u32, y: *mut u32) -> i32;
    }
    const MDT_EFFECTIVE_DPI: u32 = 0;

    // SAFETY: plain Win32 display queries into stack-allocated structs.
    unsafe {
        let hmon = match hwnd.filter(|p| !p.is_null()) {
            Some(p) => MonitorFromWindow(HWND(p), MONITOR_DEFAULTTONEAREST),
            None => MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
        };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let has_info = GetMonitorInfoW(hmon, (&raw mut info.monitorInfo).cast()).as_bool();
        let logical = if has_info
            && info.monitorInfo.rcMonitor.right > info.monitorInfo.rcMonitor.left
            && info.monitorInfo.rcMonitor.bottom > info.monitorInfo.rcMonitor.top
        {
            (
                (info.monitorInfo.rcMonitor.right - info.monitorInfo.rcMonitor.left) as u32,
                (info.monitorInfo.rcMonitor.bottom - info.monitorInfo.rcMonitor.top) as u32,
            )
        } else {
            (1920, 1080)
        };
        let work_area = (has_info
            && info.monitorInfo.rcWork.right > info.monitorInfo.rcWork.left
            && info.monitorInfo.rcWork.bottom > info.monitorInfo.rcWork.top)
            .then(|| {
                (
                    (info.monitorInfo.rcWork.right - info.monitorInfo.rcWork.left) as u32,
                    (info.monitorInfo.rcWork.bottom - info.monitorInfo.rcWork.top) as u32,
                )
            });

        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let dev_name = if has_info { PCWSTR(info.szDevice.as_ptr()) } else { PCWSTR::null() };
        let physical = if EnumDisplaySettingsW(dev_name, ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
            && dm.dmPelsWidth > 0
            && dm.dmPelsHeight > 0
        {
            (dm.dmPelsWidth, dm.dmPelsHeight)
        } else {
            logical
        };

        let monitor = coordinate_space_monitor(physical, logical, awareness.uses_physical_coords());

        let (mut x, mut y) = (0u32, 0u32);
        let dpi_scale = if GetDpiForMonitor(hmon.0, MDT_EFFECTIVE_DPI, &mut x, &mut y) >= 0 && y > 0 {
            y as f32 / 96.0
        } else {
            1.0
        };

        (monitor, work_area, dpi_scale)
    }
}

/// Estimates the largest client area that fits inside a framed
/// `WS_OVERLAPPEDWINDOW` on `work_area` (subtracting standard non-client chrome).
fn framed_client_budget(work_area: (u32, u32)) -> Option<(u32, u32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{AdjustWindowRect, WS_OVERLAPPEDWINDOW};
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: plain Win32 chrome metric query.
    if unsafe { AdjustWindowRect(&mut r, WS_OVERLAPPEDWINDOW, false) }.is_err() {
        return Some(work_area);
    }
    let chrome_w = (r.right - r.left).max(0) as u32;
    let chrome_h = (r.bottom - r.top).max(0) as u32;
    let cw = work_area.0.saturating_sub(chrome_w);
    let ch = work_area.1.saturating_sub(chrome_h);
    (cw > 0 && ch > 0).then_some((cw, ch))
}

/// Reads `LARP_RESOLUTION` through the single canonical [`parse_resolution`]
/// parser, logging a warning if an unsupported size was clamped or invalid.
fn env_override(log_warnings: bool) -> Option<(u32, u32)> {
    let raw = std::env::var("LARP_RESOLUTION").ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    match parse_resolution(&raw) {
        Some(ParsedResolution::Exact(s)) => Some(s),
        Some(ParsedResolution::Clamped { requested, supported }) => {
            if log_warnings {
                tracing::warn!(
                    requested = format_args!("{}x{}", requested.0, requested.1),
                    clamped = format_args!("{}x{}", supported.0, supported.1),
                    "display: LARP_RESOLUTION is not one of the title's supported 16:9 sizes; clamped"
                );
            }
            Some(supported)
        }
        None => {
            if log_warnings {
                tracing::warn!(value = %raw, "display: LARP_RESOLUTION is not WxH, ignored");
            }
            None
        }
    }
}

/// Runs once at process start, before any window or DXGI factory is created:
/// declares the process per-monitor DPI aware (v2, with dynamic fallback) by
/// default, decides native display/buffer/window/title sizes, and logs them in
/// one grep-able line.
pub fn at_start() {
    let want_dpi_aware = parse_dpi_aware(std::env::var("LARP_EDGE_DPI_AWARE").ok().as_deref());
    let awareness = if want_dpi_aware {
        enable_dpi_awareness()
    } else {
        DpiAwareness::Unaware
    };
    let _ = AWARENESS.set(awareness);

    let (monitor, work_area, dpi_scale) = query_monitor(None, awareness);
    let override_size = env_override(true);
    let borderless = parse_borderless(std::env::var("LARP_BORDERLESS").ok().as_deref());
    let mode = if borderless {
        WindowMode::Borderless
    } else {
        WindowMode::Windowed { client: work_area.and_then(framed_client_budget) }
    };
    let sizes = decide_sizes(DisplayInput {
        monitor,
        dpi_scale,
        override_size,
        mode,
    });
    let mut slot = DECIDED.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Some(sizes);
        tracing::info!("{}", sizes.log_line(awareness));
    }
}

/// Refreshes the display decision from the monitor `hwnd` actually sits on and
/// its real client rect (`GetClientRect`), so windowed starts and second
/// monitors decide `title_output` and `buffers` from the real window rather than
/// only the primary monitor at startup.
pub fn observe_window(hwnd: *mut c_void) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    if hwnd.is_null() {
        return;
    }
    let Some(&awareness) = AWARENESS.get() else {
        return;
    };
    let (monitor, _, dpi_scale) = query_monitor(Some(hwnd), awareness);
    let mut rect = RECT::default();
    // SAFETY: plain client-rect query on a window of this process.
    let client = (unsafe { GetClientRect(HWND(hwnd), &mut rect) }.is_ok()
        && rect.right > rect.left
        && rect.bottom > rect.top)
        .then(|| ((rect.right - rect.left) as u32, (rect.bottom - rect.top) as u32));
    let override_size = env_override(false);
    let borderless = parse_borderless(std::env::var("LARP_BORDERLESS").ok().as_deref());
    let mode = if borderless {
        WindowMode::Borderless
    } else {
        WindowMode::Windowed { client }
    };
    let next = decide_sizes(DisplayInput {
        monitor,
        dpi_scale,
        override_size,
        mode,
    });
    let mut slot = DECIDED.lock().unwrap_or_else(|e| e.into_inner());
    if *slot != Some(next) {
        *slot = Some(next);
        tracing::info!("{}", next.log_line(awareness));
    }
}

/// Creates a swap chain using [`scalings_for`] and [`made_with`], falling back
/// from `DXGI_SCALING_NONE` to `DXGI_SCALING_STRETCH` if DXGI refuses unscaled
/// presentation.
pub(crate) fn make_swap_chain<T>(
    exact_match: bool,
    make: impl FnMut(DXGI_SCALING) -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    static BOTH_SAID: AtomicBool = AtomicBool::new(false);
    let tried = scalings_for(scaling_pref(), exact_match, NONE_REFUSED.load(Relaxed));
    let (made, mut refused) = made_with(tried, make);
    match fallback(tried, made.is_some(), refused.len()) {
        Fallback::Quiet => {}
        Fallback::Unscaled => {
            tracing::debug!("display: swap chain created with DXGI_SCALING_NONE (unscaled)");
        }
        Fallback::StretchInstead => {
            if !NONE_REFUSED.swap(true, Relaxed) {
                tracing::warn!(
                    error = %refused[0],
                    "display: DXGI refused DXGI_SCALING_NONE; fell back to DXGI_SCALING_STRETCH for the rest of the run"
                );
            }
        }
        Fallback::BothRefused => {
            if !BOTH_SAID.swap(true, Relaxed) {
                tracing::warn!(
                    unscaled = %refused[0],
                    stretched = %refused[refused.len() - 1],
                    "display: DXGI refused the swap chain with both DXGI_SCALING_NONE and DXGI_SCALING_STRETCH"
                );
            }
        }
    }
    match made {
        Some(made) => Ok(made),
        None => Err(refused.pop().unwrap_or_else(windows::core::Error::empty)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_1440p_at_125_percent_dpi_resamples_zero_times() {
        let sizes = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: None,
            mode: WindowMode::Borderless,
        });
        assert_eq!(sizes.monitor, (2560, 1440));
        assert_eq!(sizes.window, (2560, 1440));
        assert_eq!(sizes.buffers, (2560, 1440));
        assert_eq!(sizes.title_output, (2560, 1440));
        assert!((sizes.dpi_scale - 1.25).abs() < 1e-6);
        assert!(sizes.borderless);
        assert!(!sizes.override_used);
    }

    #[test]
    fn native_4k_at_150_percent_dpi_stays_native_4k() {
        let sizes = decide_sizes(DisplayInput {
            monitor: (3840, 2160),
            dpi_scale: 1.50,
            override_size: None,
            mode: WindowMode::Borderless,
        });
        assert_eq!(sizes.monitor, (3840, 2160));
        assert_eq!(sizes.window, (3840, 2160));
        assert_eq!(sizes.buffers, (3840, 2160));
        assert_eq!(sizes.title_output, (3840, 2160));
        assert!((sizes.dpi_scale - 1.50).abs() < 1e-6);
        assert!(sizes.borderless);
        assert!(!sizes.override_used);
    }

    #[test]
    fn native_1080p_at_100_percent_dpi_stays_native_1080p() {
        let sizes = decide_sizes(DisplayInput {
            monitor: (1920, 1080),
            dpi_scale: 1.0,
            override_size: None,
            mode: WindowMode::Borderless,
        });
        assert_eq!(sizes.monitor, (1920, 1080));
        assert_eq!(sizes.window, (1920, 1080));
        assert_eq!(sizes.buffers, (1920, 1080));
        assert_eq!(sizes.title_output, (1920, 1080));
        assert!((sizes.dpi_scale - 1.0).abs() < 1e-6);
        assert!(sizes.borderless);
        assert!(!sizes.override_used);
    }

    #[test]
    fn explicit_override_controls_buffers_and_title_output() {
        let borderless = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: Some((1920, 1080)),
            mode: WindowMode::Borderless,
        });
        assert_eq!(borderless.window, (2560, 1440));
        assert_eq!(borderless.buffers, (1920, 1080));
        assert_eq!(borderless.title_output, (1920, 1080));
        assert!(borderless.borderless);
        assert!(borderless.override_used);

        let windowed = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: Some((1920, 1080)),
            mode: WindowMode::Windowed { client: None },
        });
        assert_eq!(windowed.window, (1920, 1080));
        assert_eq!(windowed.buffers, (1920, 1080));
        assert_eq!(windowed.title_output, (1920, 1080));
        assert!(!windowed.borderless);
        assert!(windowed.override_used);

        let supersampled = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: Some((3840, 2160)),
            mode: WindowMode::Windowed { client: None },
        });
        assert_eq!(supersampled.window, (2560, 1440));
        assert_eq!(supersampled.buffers, (3840, 2160));
        assert_eq!(supersampled.title_output, (3840, 2160));
        assert!(supersampled.override_used);
    }

    #[test]
    fn windowed_1920x1080_client_rect_has_zero_drift_from_title_output() {
        let with_client = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: None,
            mode: WindowMode::Windowed { client: Some((1920, 1080)) },
        });
        assert_eq!(with_client.window, (1920, 1080));
        assert_eq!(with_client.buffers, (1920, 1080));
        assert_eq!(with_client.title_output, (1920, 1080));
        assert!(!with_client.borderless);
        assert!(!with_client.override_used);

        // Work area of a 1440p monitor minus taskbar + window frame (~2544x1353)
        // cannot hold a 2560x1440 framed client, so title_output picks 1920x1080.
        let framed = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: None,
            mode: WindowMode::Windowed { client: Some((2544, 1353)) },
        });
        assert_eq!(framed.title_output, (1920, 1080));

        let before_window = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: None,
            mode: WindowMode::Windowed { client: None },
        });
        assert_eq!(before_window.window, (2560, 1440));
        assert_eq!(before_window.buffers, (2560, 1440));
        assert_eq!(before_window.title_output, (2560, 1440));
    }

    #[test]
    fn log_line_is_one_grepable_line_with_all_decided_sizes() {
        let sizes = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: None,
            mode: WindowMode::Borderless,
        });
        let line = sizes.log_line(DpiAwareness::PerMonitorV2);
        assert!(!line.contains('\n'), "must be one line: {line}");
        assert!(line.starts_with("display: native size "), "line: {line}");
        assert!(line.contains("buffers=2560x1440"), "line: {line}");
        assert!(line.contains("window=2560x1440"), "line: {line}");
        assert!(line.contains("dpi_scale=1.25"), "line: {line}");
        assert!(line.contains("dpi_aware=per-monitor-v2"), "line: {line}");
        assert!(line.contains("title_output=2560x1440"), "line: {line}");
    }

    #[test]
    fn dpi_awareness_labels_distinguish_v2_v1_system_and_unaware() {
        let sizes = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: None,
            mode: WindowMode::Borderless,
        });
        assert!(sizes.log_line(DpiAwareness::PerMonitorV2).contains("dpi_aware=per-monitor-v2"));
        assert!(sizes.log_line(DpiAwareness::PerMonitorV1).contains("dpi_aware=per-monitor-v1"));
        assert!(sizes.log_line(DpiAwareness::System).contains("dpi_aware=system"));
        assert!(sizes.log_line(DpiAwareness::Unaware).contains("dpi_aware=unaware"));
        assert!(DpiAwareness::PerMonitorV2.uses_physical_coords());
        assert!(DpiAwareness::PerMonitorV1.uses_physical_coords());
        assert!(!DpiAwareness::System.uses_physical_coords());
        assert!(!DpiAwareness::Unaware.uses_physical_coords());
    }

    #[test]
    fn dpi_unaware_mode_uses_consistent_logical_coordinate_space() {
        assert_eq!(coordinate_space_monitor((2560, 1440), (2048, 1152), true), (2560, 1440));
        assert_eq!(coordinate_space_monitor((2560, 1440), (2048, 1152), false), (2048, 1152));
    }

    #[test]
    fn env_parsers_default_to_dpi_aware_borderless_and_auto_scaling() {
        assert_eq!(parse_size("2560x1440"), Some((2560, 1440)));
        assert_eq!(parse_size(" 1920X1080 "), Some((1920, 1080)));
        assert_eq!(parse_size("0x1080"), None);
        assert_eq!(parse_size("bad"), None);

        assert_eq!(parse_resolution("2560x1440"), Some(ParsedResolution::Exact((2560, 1440))));
        assert_eq!(
            parse_resolution("3440x1440"),
            Some(ParsedResolution::Clamped { requested: (3440, 1440), supported: (2560, 1440) })
        );
        assert_eq!(
            parse_resolution("2560x1600"),
            Some(ParsedResolution::Clamped { requested: (2560, 1600), supported: (2560, 1440) })
        );
        assert_eq!(
            parse_resolution("800x600"),
            Some(ParsedResolution::Clamped { requested: (800, 600), supported: (1280, 720) })
        );
        assert_eq!(parse_resolution("junk"), None);

        assert!(parse_borderless(None));
        assert!(parse_borderless(Some("on")));
        assert!(!parse_borderless(Some("off")));
        assert!(!parse_borderless(Some("windowed")));

        assert!(parse_dpi_aware(None));
        assert!(parse_dpi_aware(Some("on")));
        assert!(!parse_dpi_aware(Some("off")));
        assert!(!parse_dpi_aware(Some("0")));

        assert_eq!(parse_scaling_pref(None), Ok(ScalingPref::Auto));
        assert_eq!(parse_scaling_pref(Some("none")), Ok(ScalingPref::None));
        assert_eq!(parse_scaling_pref(Some("stretch")), Ok(ScalingPref::Stretch));
        assert!(parse_scaling_pref(Some("invalid")).is_err());
    }

    #[test]
    fn scaling_uses_unscaled_when_matching_and_falls_back_once_refused() {
        assert_eq!(scalings_for(ScalingPref::Auto, true, false), &[DXGI_SCALING_NONE, DXGI_SCALING_STRETCH]);
        assert_eq!(scalings_for(ScalingPref::Auto, false, false), &[DXGI_SCALING_STRETCH]);
        assert_eq!(scalings_for(ScalingPref::Auto, true, true), &[DXGI_SCALING_STRETCH]);
        assert_eq!(scalings_for(ScalingPref::None, false, false), &[DXGI_SCALING_NONE, DXGI_SCALING_STRETCH]);
        assert_eq!(scalings_for(ScalingPref::None, false, true), &[DXGI_SCALING_STRETCH]);
        assert_eq!(scalings_for(ScalingPref::Stretch, true, false), &[DXGI_SCALING_STRETCH]);
    }

    #[test]
    fn made_with_and_fallback_classify_refusals_soundly() {
        let both = scalings_for(ScalingPref::Auto, true, false);
        let (made, refused) = made_with(both, |s| {
            if s == DXGI_SCALING_NONE { Err("none refused") } else { Ok("stretch") }
        });
        assert_eq!((made, refused), (Some("stretch"), vec!["none refused"]));
        assert_eq!(fallback(both, true, 0), Fallback::Unscaled);
        assert_eq!(fallback(both, true, 1), Fallback::StretchInstead);
        assert_eq!(fallback(both, false, 2), Fallback::BothRefused);
        assert_eq!(fallback(&[DXGI_SCALING_STRETCH], true, 0), Fallback::Quiet);
    }

    #[test]
    fn pick_buffer_size_follows_client_rect_unless_override_or_borderless_pending() {
        let native = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: None,
            mode: WindowMode::Borderless,
        });
        assert_eq!(pick_buffer_size(Some(native), Some((2560, 1440)), false, Some((2560, 1440)), (3840, 2160)), (2560, 1440));
        assert_eq!(pick_buffer_size(Some(native), Some((2440, 1372)), true, Some((2560, 1440)), (3840, 2160)), (2560, 1440));
        assert_eq!(pick_buffer_size(Some(native), Some((1920, 1080)), false, Some((2560, 1440)), (3840, 2160)), (1920, 1080));
        assert_eq!(pick_buffer_size(Some(native), Some((0, 0)), false, Some((2560, 1440)), (3840, 2160)), (2560, 1440));
        let ov = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: Some((1920, 1080)),
            mode: WindowMode::Borderless,
        });
        assert_eq!(pick_buffer_size(Some(ov), Some((2560, 1440)), false, Some((1920, 1080)), (3840, 2160)), (1920, 1080));
    }

    #[test]
    fn ultrawide_3440x1440_does_not_stretch_into_borderless() {
        let sizes = decide_sizes(DisplayInput {
            monitor: (3440, 1440),
            dpi_scale: 1.0,
            override_size: None,
            mode: WindowMode::Borderless,
        });
        assert!(!sizes.borderless, "21:9 monitor must not stretch 16:9 title into borderless");
        assert_eq!(sizes.title_output, (2560, 1440));
        assert_eq!(sizes.buffers, (2560, 1440));
        assert_eq!(sizes.window, (2560, 1440));
    }

    #[test]
    fn aspect_16_10_2560x1600_does_not_stretch_into_borderless() {
        let sizes = decide_sizes(DisplayInput {
            monitor: (2560, 1600),
            dpi_scale: 1.25,
            override_size: None,
            mode: WindowMode::Borderless,
        });
        assert!(!sizes.borderless, "16:10 monitor must not stretch 16:9 title into borderless");
        assert_eq!(sizes.title_output, (2560, 1440));
        assert_eq!(sizes.buffers, (2560, 1440));
        assert_eq!(sizes.window, (2560, 1440));
    }

    #[test]
    fn unsupported_override_3440x1440_clamps_to_2560x1440() {
        let sizes = decide_sizes(DisplayInput {
            monitor: (3440, 1440),
            dpi_scale: 1.0,
            override_size: Some((3440, 1440)),
            mode: WindowMode::Borderless,
        });
        assert_eq!(sizes.title_output, (2560, 1440));
        assert_eq!(sizes.buffers, (2560, 1440));
        assert_eq!(sizes.window, (2560, 1440));
        assert!(!sizes.borderless);
        assert!(sizes.override_used);
    }

    #[test]
    fn second_monitor_and_live_buffer_drift_are_detected_on_every_change() {
        let mut watch = DriftWatch::new();
        // Frame 1 on primary 1440p monitor: 1:1 aligned, quiet.
        assert_eq!(watch.see((2560, 1440), (2560, 1440)), None);
        // Window moved to second 1080p monitor: live buffers become 1920x1080 while title stays 2560x1440.
        assert_eq!(
            watch.see((2560, 1440), (1920, 1080)),
            Some(Drift::Diverged { source: (2560, 1440), buffers: (1920, 1080) })
        );
        // Same drift on subsequent frames does not spam.
        assert_eq!(watch.see((2560, 1440), (1920, 1080)), None);
        // Resized in windowed mode to a new size: reported again.
        assert_eq!(
            watch.see((2560, 1440), (1600, 900)),
            Some(Drift::Diverged { source: (2560, 1440), buffers: (1600, 900) })
        );
        // Returned to primary 1440p monitor: alignment recovery reported once.
        assert_eq!(watch.see((2560, 1440), (2560, 1440)), Some(Drift::Aligned((2560, 1440))));
        assert_eq!(watch.see((2560, 1440), (2560, 1440)), None);
    }
}
