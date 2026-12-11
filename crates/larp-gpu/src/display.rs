//! Display sizing, process DPI awareness, and swap-chain scaling policy.
//!
//! By default the Runtime declares itself per-monitor DPI aware (v2) before any
//! window is created, sizes the borderless window and swap-chain buffers to the
//! monitor's exact physical pixel size (or the window's physical client size in
//! windowed mode), reports that same size to the title for UI, post-processing,
//! and DLSS/FSR output, and asks DXGI for unscaled presentation
//! (`DXGI_SCALING_NONE`, falling back to `DXGI_SCALING_STRETCH` if refused).
//!
//! Environment overrides:
//! - `LARP_RESOLUTION=WxH`: explicit output and swap-chain buffer size override.
//! - `LARP_BORDERLESS=off|0|false|windowed`: start in a framed window instead of
//!   borderless.
//! - `LARP_EDGE_DPI_AWARE=off|0|false|no`: opt out of per-monitor v2 DPI
//!   awareness (on by default).
//! - `LARP_EDGE_SCALING=none|stretch`: override DXGI swap-chain scaling (default:
//!   `DXGI_SCALING_NONE` when buffers match the window, `DXGI_SCALING_STRETCH`
//!   when an explicit resolution override differs from the window size).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Dxgi::{DXGI_SCALING, DXGI_SCALING_NONE, DXGI_SCALING_STRETCH};

/// How the game window is presented on the monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Borderless window covering the monitor at its native physical size.
    Borderless,
    /// Framed window; `client` holds the window's physical client size when known
    /// (from `GetClientRect` in a DPI-aware process), or `None` before the window
    /// exists.
    Windowed { client: Option<(u32, u32)> },
}

/// Inputs to the pure display sizing decision ([`decide_sizes`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayInput {
    /// Monitor native size in physical pixels `(width, height)`.
    pub monitor: (u32, u32),
    /// Monitor Windows DPI scale factor (`1.0` at 100%, `1.25` at 125%, `1.5` at 150%).
    pub dpi_scale: f32,
    /// Explicit resolution override from `LARP_RESOLUTION`, if set.
    pub override_size: Option<(u32, u32)>,
    /// Borderless (default) or windowed.
    pub mode: WindowMode,
}

/// Decided display, window, swap-chain buffer, and title output sizes in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplaySizes {
    /// Monitor native size in physical pixels.
    pub monitor: (u32, u32),
    /// Window client size in physical pixels.
    pub window: (u32, u32),
    /// Swap-chain back-buffer size in physical pixels.
    pub buffers: (u32, u32),
    /// Output size reported to the title (UI, post-processing, DLSS/FSR output).
    pub title_output: (u32, u32),
    /// Monitor Windows DPI scale factor (e.g. `1.25` for 125%).
    pub dpi_scale: f32,
    /// Whether the window runs borderless.
    pub borderless: bool,
    /// Whether an explicit `LARP_RESOLUTION` override was applied.
    pub override_used: bool,
}

/// Swap-chain scaling preference from `LARP_EDGE_SCALING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalingPref {
    /// Unscaled (`DXGI_SCALING_NONE`, falling back to stretch) when buffers match
    /// the window; stretched when an explicit override differs from the window.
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

/// Pure display sizing decision: given the monitor's physical pixel size, its
/// Windows DPI scale, an optional `LARP_RESOLUTION` override, and whether the
/// window is borderless or windowed, returns the physical pixel sizes for the
/// window, swap-chain buffers, and title output.
///
/// Because the process is per-monitor v2 DPI aware, `dpi_scale` never shrinks
/// or divides any of the pixel sizes: Windows performs zero scaling of its own.
pub fn decide_sizes(input: DisplayInput) -> DisplaySizes {
    let monitor = input.monitor;
    let dpi_scale = if input.dpi_scale.is_finite() && input.dpi_scale > 0.0 {
        input.dpi_scale
    } else {
        1.0
    };
    let override_size = input.override_size.filter(|&(w, h)| w > 0 && h > 0);
    let borderless = matches!(input.mode, WindowMode::Borderless);
    let override_used = override_size.is_some();

    let (window, buffers, title_output) = match (input.mode, override_size) {
        (WindowMode::Borderless, None) => (monitor, monitor, monitor),
        (WindowMode::Borderless, Some(ov)) => (monitor, ov, ov),
        (WindowMode::Windowed { client }, None) => {
            let target = client.filter(|&(w, h)| w > 0 && h > 0).unwrap_or(monitor);
            (target, target, target)
        }
        (WindowMode::Windowed { client }, Some(ov)) => {
            let win = client
                .filter(|&(w, h)| w > 0 && h > 0)
                .unwrap_or_else(|| fit_preserving_aspect(monitor, ov));
            (win, ov, ov)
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
/// - Otherwise use the window's physical client size (`client`, from
///   `GetClientRect`), falling back to `current` / `decided.buffers` / `fallback`
///   when the window is minimized (`0x0`) or unavailable.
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
    pub fn log_line(&self, dpi_aware: bool) -> String {
        let mode = match (self.borderless, self.override_used) {
            (true, false) => "borderless",
            (true, true) => "borderless, override=LARP_RESOLUTION",
            (false, false) => "windowed",
            (false, true) => "windowed, override=LARP_RESOLUTION",
        };
        let pct = (self.dpi_scale * 100.0).round() as u32;
        let aware = if dpi_aware { "per-monitor-v2" } else { "unaware" };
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

static DECIDED: OnceLock<DisplaySizes> = OnceLock::new();
static SCALING_PREF: OnceLock<ScalingPref> = OnceLock::new();
static NONE_REFUSED: AtomicBool = AtomicBool::new(false);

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

/// Returns the startup display sizing decision, once [`at_start`] has run.
pub fn decided() -> Option<DisplaySizes> {
    DECIDED.get().copied()
}

/// Queries the primary monitor's physical pixel size and effective DPI scale.
fn query_primary_monitor() -> ((u32, u32), f32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
        MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    };
    #[link(name = "shcore")]
    unsafe extern "system" {
        fn GetDpiForMonitor(monitor: *mut std::ffi::c_void, kind: u32, x: *mut u32, y: *mut u32) -> i32;
    }
    const MDT_EFFECTIVE_DPI: u32 = 0;

    // SAFETY: plain Win32 display queries into stack-allocated structs.
    let size = unsafe {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
            && dm.dmPelsWidth > 0
            && dm.dmPelsHeight > 0
        {
            (dm.dmPelsWidth, dm.dmPelsHeight)
        } else {
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool()
                && info.rcMonitor.right > info.rcMonitor.left
                && info.rcMonitor.bottom > info.rcMonitor.top
            {
                (
                    (info.rcMonitor.right - info.rcMonitor.left) as u32,
                    (info.rcMonitor.bottom - info.rcMonitor.top) as u32,
                )
            } else {
                (1920, 1080)
            }
        }
    };

    // SAFETY: plain DPI query on the primary monitor handle.
    let dpi_scale = unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let (mut x, mut y) = (0u32, 0u32);
        if GetDpiForMonitor(hmon.0, MDT_EFFECTIVE_DPI, &mut x, &mut y) >= 0 && y > 0 {
            y as f32 / 96.0
        } else {
            1.0
        }
    };

    (size, dpi_scale)
}

/// Runs once at process start, before any window or DXGI factory is created:
/// declares the process per-monitor DPI aware (v2) by default, decides native
/// display/buffer/window/title sizes, and logs them in one grep-able line.
pub fn at_start() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetProcessDpiAwarenessContext(context: isize) -> i32;
        fn GetThreadDpiAwarenessContext() -> isize;
        fn GetAwarenessFromDpiAwarenessContext(context: isize) -> i32;
    }
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
    const PER_MONITOR_V2: isize = -4;
    /// `DPI_AWARENESS_PER_MONITOR_AWARE`.
    const AWARENESS_PER_MONITOR: i32 = 2;

    let want_dpi_aware = parse_dpi_aware(std::env::var("LARP_EDGE_DPI_AWARE").ok().as_deref());
    let dpi_aware = if want_dpi_aware {
        // SAFETY: plain process DPI awareness declaration before any window exists.
        let taken = unsafe { SetProcessDpiAwarenessContext(PER_MONITOR_V2) } != 0;
        let current = unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) };
        taken || current == AWARENESS_PER_MONITOR
    } else {
        false
    };

    let (monitor, dpi_scale) = query_primary_monitor();
    let override_raw = std::env::var("LARP_RESOLUTION").ok();
    let override_size = override_raw.as_deref().and_then(|v| {
        let parsed = parse_size(v);
        if parsed.is_none() && !v.trim().is_empty() {
            tracing::warn!(value = %v, "display: LARP_RESOLUTION is not WxH, ignored");
        }
        parsed
    });
    let borderless = parse_borderless(std::env::var("LARP_BORDERLESS").ok().as_deref());
    let mode = if borderless {
        WindowMode::Borderless
    } else {
        WindowMode::Windowed { client: None }
    };
    let sizes = decide_sizes(DisplayInput {
        monitor,
        dpi_scale,
        override_size,
        mode,
    });
    if DECIDED.set(sizes).is_ok() {
        tracing::info!("{}", sizes.log_line(dpi_aware));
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
    fn windowed_without_override_uses_physical_client_size() {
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
        let line = sizes.log_line(true);
        assert!(!line.contains('\n'), "must be one line: {line}");
        assert!(line.starts_with("display: native size "), "line: {line}");
        assert!(line.contains("buffers=2560x1440"), "line: {line}");
        assert!(line.contains("window=2560x1440"), "line: {line}");
        assert!(line.contains("dpi_scale=1.25"), "line: {line}");
        assert!(line.contains("title_output=2560x1440"), "line: {line}");
    }

    #[test]
    fn env_parsers_default_to_dpi_aware_borderless_and_auto_scaling() {
        assert_eq!(parse_size("2560x1440"), Some((2560, 1440)));
        assert_eq!(parse_size(" 1920X1080 "), Some((1920, 1080)));
        assert_eq!(parse_size("0x1080"), None);
        assert_eq!(parse_size("bad"), None);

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
        // Settled borderless: client rect is monitor native size.
        assert_eq!(pick_buffer_size(Some(native), Some((2560, 1440)), false, Some((2560, 1440)), (3840, 2160)), (2560, 1440));
        // While borderless switch is still queued on window thread: keep native size, not transient framed rect.
        assert_eq!(pick_buffer_size(Some(native), Some((2440, 1372)), true, Some((2560, 1440)), (3840, 2160)), (2560, 1440));
        // User toggles to windowed (Alt+Enter): follows the new physical client rect.
        assert_eq!(pick_buffer_size(Some(native), Some((1920, 1080)), false, Some((2560, 1440)), (3840, 2160)), (1920, 1080));
        // Minimized window (0x0 client): keeps current buffer size.
        assert_eq!(pick_buffer_size(Some(native), Some((0, 0)), false, Some((2560, 1440)), (3840, 2160)), (2560, 1440));
        // Explicit LARP_RESOLUTION override wins over client rect.
        let ov = decide_sizes(DisplayInput {
            monitor: (2560, 1440),
            dpi_scale: 1.25,
            override_size: Some((1920, 1080)),
            mode: WindowMode::Borderless,
        });
        assert_eq!(pick_buffer_size(Some(ov), Some((2560, 1440)), false, Some((1920, 1080)), (3840, 2160)), (1920, 1080));
    }
}
