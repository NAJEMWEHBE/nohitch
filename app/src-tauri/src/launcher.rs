//! Real Runtime launcher for the Control Deck.
//!
//! Starts `nohitch-runtime.exe run <title exe> --execute` as a child process (no shell),
//! with only the environment the Runtime actually reads, writes its output to a log in
//! the state folder, and reports the child's real state and exit code.
//!
//! Settings reach the Runtime as `LARP_*` variables, which win over the title's own
//! settings file. Each value is checked against what the Runtime takes and turned into
//! its form ([`settings_env`]); a value it does not take is left out with a warning, and
//! every Deck-owned variable not set is removed from the child's environment.
//!
//! The title exe is always a file the user picked; nothing here knows any title by name.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Identity of a live Runtime process: OS PID and process creation time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveRuntimeProcess {
    pub pid: u32,
    pub started_at: SystemTime,
}

/// 100-ns ticks between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01).
const WINDOWS_TO_UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;

/// Converts a Win32 `FILETIME` (`dwLowDateTime`, `dwHighDateTime`) into a `SystemTime`.
pub fn filetime_to_system_time(low: u32, high: u32) -> Option<SystemTime> {
    let ticks = ((high as u64) << 32) | (low as u64);
    let unix_ticks = ticks.checked_sub(WINDOWS_TO_UNIX_EPOCH_TICKS)?;
    let secs = unix_ticks / 10_000_000;
    let nanos = ((unix_ticks % 10_000_000) * 100) as u32;
    UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
}

/// Converts a `SystemTime` (at or after Unix epoch) into Win32 `FILETIME` parts `(low, high)`.
pub fn system_time_to_filetime(time: SystemTime) -> Option<(u32, u32)> {
    let dur = time.duration_since(UNIX_EPOCH).ok()?;
    let ticks = WINDOWS_TO_UNIX_EPOCH_TICKS
        .checked_add(dur.as_secs().checked_mul(10_000_000)?)?
        .checked_add((dur.subsec_nanos() / 100) as u64)?;
    Some((ticks as u32, (ticks >> 32) as u32))
}

/// File name of the Runtime binary, expected beside the Control Deck exe.
pub const RUNTIME_EXE_NAME: &str = "nohitch-runtime.exe";
/// Override for the Runtime binary path (development builds).
pub const RUNTIME_EXE_VAR: &str = "NOHITCH_RUNTIME_EXE";
/// Log file the child's stdout and stderr go to, inside the state folder.
pub const LAUNCH_LOG_NAME: &str = "runtime-launch.log";
/// Lines of log returned with each status.
const LOG_TAIL_LINES: usize = 12;
/// Bytes read from the end of the log to find the tail.
const LOG_TAIL_BYTES: u64 = 16 * 1024;
/// The Runtime's compile workers, 1 to 24 (`workers_override` in larp-gpu's pipeline/make.rs).
const MAX_PIPELINE_WORKERS: f64 = 24.0;
/// The Runtime's frame-rate cap, a whole number from 1 to 1000 (`env` in larp-hle's settings.rs).
const MAX_FRAME_RATE: f64 = 1000.0;
/// The title's own recording threads; the Runtime takes this or one more up to
/// [`MAX_SUBRENDER_WORKERS`] (`asked` in apps/larp's subrender.rs).
const BUILT_SUBRENDER_WORKERS: f64 = 5.0;
/// The most recording threads the Runtime gives any build (fewer where a build has fewer added).
const MAX_SUBRENDER_WORKERS: f64 = 8.0;
/// The Runtime's commit reserve in GiB, 1 to 32 (`LARP_COMMIT_RESERVE_GB`).
const MAX_COMMIT_RESERVE_GB: f64 = 32.0;
/// The Runtime's pipeline cache cap in GiB, 1 to 64 (`LARP_PIPELINE_CACHE_CAP_GB`).
const MAX_PIPELINE_CACHE_CAP_GB: f64 = 64.0;
/// The Runtime's stall watchdog timeout in seconds, 0 to 300 (`LARP_STALL_S`).
const MAX_STALL_SECONDS: f64 = 300.0;

/// Every Runtime variable the Deck decides. Each launch either sets it or removes it
/// from the child's environment, so a value left in the Deck's own environment never
/// reaches the Runtime by accident (DRED is on for any value at all, even `0`).
/// `LARP_RESOLUTION` is intentionally excluded: on Auto, a user-set `LARP_RESOLUTION`
/// passes through untouched (and suppresses `LARP_RESOLUTION_MAX`), while an explicit
/// Deck resolution sets `LARP_RESOLUTION` directly.
pub const DECK_RUNTIME_VARS: [&str; 29] = [
    "LARP_PIPELINE_WORKERS",
    "LARP_FRAME_RATE",
    "LARP_UPSCALER",
    "LARP_UPSCALER_SCALE",
    "LARP_FRAME_GENERATION",
    "LARP_FRAME_GENERATOR",
    "LARP_SUBRENDER_WORKERS",
    "LARP_D3D12_DRED",
    "LARP_PREWARM_MODE",
    "LARP_COMMIT_RESERVE_GB",
    "LARP_BORDERLESS",
    "LARP_EDGE_DPI_AWARE",
    "LARP_EDGE_SCALING",
    "LARP_REFLEX",
    "LARP_SHARPENING",
    "LARP_ANISOTROPY",
    "LARP_SAMPLER_MIP_BIAS",
    "LARP_TEXTURE_DETAIL",
    "LARP_DLSS_PRESET",
    "LARP_ALIAS_SHARE",
    "LARP_PIPELINE_CACHE_CAP_GB",
    "LARP_DSTORAGE_CACHE_GB",
    "LARP_CORES",
    "LARP_ASYNC_SUBMIT",
    "LARP_BIND_CACHE",
    "LARP_LOCKFREE_VIEWS",
    "LARP_FRAME_TIMELINE",
    "LARP_PERF_OVERLAY",
    "LARP_STALL_S",
];

/// Settings sent with a launch, as the Deck has them (camelCase over IPC). Each is
/// checked and turned into the Runtime's own value by [`settings_env`]; a value the
/// Runtime does not take is never passed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchSettings {
    /// `NOHITCH_TELEMETRY` (`1` or `0`).
    pub telemetry: bool,
    /// Compile-worker cap: `LARP_PIPELINE_WORKERS`, held to 1 to 24.
    #[serde(default)]
    pub pipeline_workers: Option<f64>,
    /// Target FPS: `LARP_FRAME_RATE`, a whole number from 1 to 1000.
    #[serde(default)]
    pub target_fps: Option<f64>,
    /// Deck upscaler mode: `native`, `dlss_sr` or `fsr` (`LARP_UPSCALER` off, dlss, fsr).
    #[serde(default)]
    pub upscaler_mode: Option<String>,
    /// Catalog upscaler quality: `native_aa`, `quality`, `balanced`, `performance` or
    /// `ultra_performance` (`LARP_UPSCALER_SCALE`), sent only with DLSS or FSR.
    #[serde(default)]
    pub upscaler_quality: Option<String>,
    /// Deck present mode; only `frame_gen_dlss_g` and `frame_gen_fsr` have a Runtime knob
    /// (`LARP_FRAME_GENERATION` with `LARP_FRAME_GENERATOR` dlss or fsr).
    #[serde(default)]
    pub present_mode: Option<String>,
    /// Frame generation multiplier: `2x`, `3x`, or `4x` for DLSS (FSR held to `2x`).
    #[serde(default)]
    pub frame_gen_multiplier: Option<String>,
    /// Sub-render (recording) workers: `LARP_SUBRENDER_WORKERS`, 5 (async compute on)
    /// or 6 to 8 (async compute off; default 8 when unset unless `LARP_ASYNC_COMPUTE=1`).
    #[serde(default)]
    pub subrender_workers: Option<f64>,
    /// Catalog DRED "Always On": `LARP_D3D12_DRED=1`; otherwise the variable is removed.
    #[serde(default)]
    pub dred_always_on: bool,
    /// The in-game performance overlay: `LARP_OVERLAY*`, sent by [`build_launch_plan`]
    /// through [`overlay_env`].
    #[serde(default)]
    pub overlay: Option<OverlayChoice>,
    /// Pipeline pre-warm mode: `smart`, `full` or `on_demand` (`LARP_PREWARM_MODE`).
    #[serde(default)]
    pub prewarm_mode: Option<String>,
    /// Commit reserve in GiB: `LARP_COMMIT_RESERVE_GB`, held to 1 to 32.
    #[serde(default)]
    pub commit_reserve_gb: Option<f64>,
    /// Display window mode: `borderless` or `windowed` (`LARP_BORDERLESS`).
    #[serde(default)]
    pub window_mode: Option<String>,
    /// Display explicit output resolution: `auto` or `1280x720`..`3840x2160` (`LARP_RESOLUTION`).
    #[serde(default)]
    pub resolution: Option<String>,
    /// Display per-monitor DPI awareness: `off` or `on` (`LARP_EDGE_DPI_AWARE`).
    #[serde(default)]
    pub edge_dpi_aware: Option<String>,
    /// Display swap-chain edge scaling: `stretch` or `none` (`LARP_EDGE_SCALING`).
    #[serde(default)]
    pub edge_scaling: Option<String>,
    /// NVIDIA Reflex low latency: `off`, `on`, or `boost` (`LARP_REFLEX`).
    #[serde(default)]
    pub reflex: Option<String>,
    /// Upscaler sharpening: `off` or `0.1`..`1.0` (`LARP_SHARPENING`).
    #[serde(default)]
    pub sharpening: Option<String>,
    /// Anisotropic texture filtering floor: `auto`, `4`, `8`, or `16` (`LARP_ANISOTROPY`).
    #[serde(default)]
    pub anisotropy: Option<String>,
    /// Sampler mip LOD bias: `auto`, `off`, `-0.5`, `-1.0`, or `-1.5` (`LARP_SAMPLER_MIP_BIAS`).
    #[serde(default)]
    pub sampler_mip_bias: Option<String>,
    /// Streamed texture detail: `full` (`0`), `1`, or `2` (`LARP_TEXTURE_DETAIL`).
    #[serde(default)]
    pub texture_detail: Option<String>,
    /// DLSS model preset: `auto`, `E`, `F`, `J`, `K`, `L`, or `M` (`LARP_DLSS_PRESET`).
    #[serde(default)]
    pub dlss_preset: Option<String>,
    /// VRAM alias pool sharing: `auto`, `1`, or `0` (`LARP_ALIAS_SHARE`).
    #[serde(default)]
    pub alias_share: Option<String>,
    /// Pipeline disk cache cap in GiB: held to 1 to 64 (`LARP_PIPELINE_CACHE_CAP_GB`).
    #[serde(default)]
    pub pipeline_cache_cap_gb: Option<f64>,
    /// DirectStorage decode cache cap: `auto`, `2`, `4`, `8`, or `16` (`LARP_DSTORAGE_CACHE_GB`).
    #[serde(default)]
    pub dstorage_cache_gb: Option<String>,
    /// Thread CPU core placement: `fast`, `fast-shared`, `title`, or `free` (`LARP_CORES`; legacy `split` maps to `fast`).
    #[serde(default)]
    pub cores: Option<String>,
    /// Experimental async submit worker (`LARP_ASYNC_SUBMIT=1`).
    #[serde(default)]
    pub async_submit: bool,
    /// Experimental draw bind cache (`LARP_BIND_CACHE=1`).
    #[serde(default)]
    pub bind_cache: bool,
    /// Experimental lock-free descriptor views (`LARP_LOCKFREE_VIEWS=1`).
    #[serde(default)]
    pub lockfree_views: bool,
    /// Diagnostics CPU frame timeline bar (`LARP_FRAME_TIMELINE=1`).
    #[serde(default)]
    pub frame_timeline: bool,
    /// Diagnostics perf overlay (`LARP_PERF_OVERLAY=1`).
    #[serde(default)]
    pub perf_overlay: bool,
    /// Diagnostics stall watchdog timeout in seconds: 0 to 300 (`LARP_STALL_S`).
    #[serde(default)]
    pub stall_seconds: Option<f64>,
    /// Controls custom overlay hotkeys: `<toggle>,<cycle>` (`LARP_OVERLAY_KEYS`), default unset.
    #[serde(default)]
    pub overlay_keys: Option<String>,
}

/// The in-game performance overlay as the Deck has it (camelCase over IPC). Mirrors
/// `OverlayChoice` in the UI's contracts/overlay.ts. A missing field means the
/// Runtime's default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayChoice {
    /// `off`, `fps`, `simple`, `detailed` or `custom`.
    #[serde(default)]
    pub level: Option<String>,
    /// The custom level's items (ids from [`OVERLAY_ITEM_IDS`]).
    #[serde(default)]
    pub items: Vec<String>,
    /// One of [`OVERLAY_POSITIONS`].
    #[serde(default)]
    pub position: Option<String>,
    /// One of [`OVERLAY_SCALES`] (`auto`: the Runtime picks by the height the game is shown at).
    #[serde(default)]
    pub scale: Option<String>,
}

/// Every item the overlay draws, in the Runtime's order (stable ids, shared with
/// contracts/overlay.ts and the Runtime's overlay).
pub const OVERLAY_ITEM_IDS: [&str; 14] = [
    "fps",
    "frametime",
    "low1",
    "shaders",
    "graph",
    "cpu",
    "gpu",
    "draws",
    "pipelines",
    "stall",
    "vram",
    "upscaler",
    "framegen",
    "cost",
];
const OVERLAY_LEVELS: [&str; 5] = ["off", "fps", "simple", "detailed", "custom"];
pub const OVERLAY_POSITIONS: [&str; 4] = ["top-left", "top-right", "bottom-left", "bottom-right"];
pub const OVERLAY_SCALES: [&str; 5] = ["auto", "100", "125", "150", "200"];
/// The Runtime's own defaults, which the Deck never sends.
const OVERLAY_DEFAULT_LEVEL: &str = "fps";
const OVERLAY_DEFAULT_POSITION: &str = "top-left";
const OVERLAY_DEFAULT_SCALE: &str = "auto";

/// The overlay variables a launch sets, and a plain-English line for every value left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverlayEnv {
    pub set: Vec<(String, String)>,
    pub warnings: Vec<String>,
}

/// The `LARP_OVERLAY*` variables for the overlay choice. Only values that differ from
/// the Runtime's defaults are sent, and none over a value the user set himself
/// (`user_value` reads the Deck's environment; an empty or spaces-only value counts as not set), as
/// with `LARP_RESOLUTION_MAX`. `LARP_OVERLAY_KEYS` is never sent. Mirrored by
/// `planOverlayEnv` in contracts/overlay.ts; both are checked against
/// tests/fixtures/overlay-env-cases.json.
pub fn overlay_env(
    choice: Option<&OverlayChoice>,
    user_value: impl Fn(&'static str) -> Option<OsString>,
) -> OverlayEnv {
    let mut out = OverlayEnv::default();
    let Some(c) = choice else {
        return out;
    };
    let mut want: Vec<(&'static str, String)> = Vec::new();

    let level = c.level.as_deref().unwrap_or(OVERLAY_DEFAULT_LEVEL);
    if !OVERLAY_LEVELS.contains(&level) {
        out.warnings.push(format!(
            "Overlay level {level} is not one the Runtime takes (off, fps, simple, detailed or custom); LARP_OVERLAY not sent."
        ));
    } else if level == "custom" {
        for item in &c.items {
            if !OVERLAY_ITEM_IDS.contains(&item.as_str()) {
                out.warnings
                    .push(format!("Overlay item {item} is not one the Runtime draws; left out of LARP_OVERLAY."));
            }
        }
        let items: Vec<&str> = OVERLAY_ITEM_IDS
            .iter()
            .copied()
            .filter(|id| c.items.iter().any(|i| i.as_str() == *id))
            .collect();
        if items.is_empty() {
            out.warnings
                .push("A custom overlay needs at least one item; LARP_OVERLAY not sent.".to_string());
        } else {
            want.push(("LARP_OVERLAY", format!("custom:{}", items.join(","))));
        }
    } else if level != OVERLAY_DEFAULT_LEVEL {
        want.push(("LARP_OVERLAY", level.to_string()));
    }

    let position = c.position.as_deref().unwrap_or(OVERLAY_DEFAULT_POSITION);
    if !OVERLAY_POSITIONS.contains(&position) {
        out.warnings.push(format!(
            "Overlay corner {position} is not one the Runtime takes; LARP_OVERLAY_POS not sent."
        ));
    } else if position != OVERLAY_DEFAULT_POSITION {
        want.push(("LARP_OVERLAY_POS", position.to_string()));
    }

    let scale = c.scale.as_deref().unwrap_or(OVERLAY_DEFAULT_SCALE);
    if !OVERLAY_SCALES.contains(&scale) {
        out.warnings.push(format!(
            "Overlay size {scale} is not one the Runtime takes (auto, 100, 125, 150 or 200); LARP_OVERLAY_SCALE not sent."
        ));
    } else if scale != OVERLAY_DEFAULT_SCALE {
        want.push(("LARP_OVERLAY_SCALE", scale.to_string()));
    }

    for (k, v) in want {
        // As the Runtime reads it: empty, spaces only or not UTF-8 counts as not set.
        if user_value(k).is_some_and(|own| own.to_str().is_some_and(|s| !s.trim().is_empty())) {
            out.warnings.push(format!(
                "{k} is already set on this PC, so the Runtime uses that value; the Deck's choice ({v}) is not sent."
            ));
        } else {
            out.set.push((k.to_string(), v));
        }
    }
    out
}

/// What the settings give the Runtime: variables to set (in order), Deck-owned
/// variables to remove, and a plain-English line for every value left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsEnv {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
    pub warnings: Vec<String>,
}

/// A whole number, if `v` is one.
fn whole(v: f64) -> Option<f64> {
    (v.is_finite() && v.fract() == 0.0).then_some(v)
}

/// The Runtime variables for `s`. Mirrored by `planRuntimeEnv` in the UI's
/// contracts/launch.ts; both are checked against tests/fixtures/launch-env-cases.json.
pub fn settings_env(s: &LaunchSettings) -> SettingsEnv {
    fn put(set: &mut Vec<(String, String)>, k: &str, v: String) {
        set.push((k.to_string(), v));
    }
    let mut set: Vec<(String, String)> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    put(&mut set, "NOHITCH_TELEMETRY", if s.telemetry { "1" } else { "0" }.to_string());

    if let Some(n) = s.pipeline_workers {
        match whole(n) {
            Some(n) => {
                let held = n.clamp(1.0, MAX_PIPELINE_WORKERS);
                if !(1.0..=MAX_PIPELINE_WORKERS).contains(&n) {
                    warnings.push(format!(
                        "Compile workers {n}: the Runtime takes 1 to {MAX_PIPELINE_WORKERS}, held to {held}."
                    ));
                }
                put(&mut set, "LARP_PIPELINE_WORKERS", format!("{held}"));
            }
            None => warnings.push(format!(
                "Compile workers {n} is not a whole number; LARP_PIPELINE_WORKERS not sent."
            )),
        }
    }

    if let Some(n) = s.target_fps {
        match whole(n).filter(|n| (1.0..=MAX_FRAME_RATE).contains(n)) {
            Some(n) => put(&mut set, "LARP_FRAME_RATE", format!("{n}")),
            None => warnings.push(format!(
                "Target FPS {n} is not a whole number from 1 to {MAX_FRAME_RATE}; LARP_FRAME_RATE not sent."
            )),
        }
    }

    let upscaler: Option<&str> = match s.upscaler_mode.as_deref() {
        None => None,
        Some("native") => Some("off"),
        Some("dlss_sr") => Some("dlss"),
        Some("fsr") => Some("fsr"),
        Some("dlss_rr") => {
            warnings.push(
                "DLSS Ray Reconstruction has no Runtime support yet; LARP_UPSCALER not sent, the title's settings file decides."
                    .to_string(),
            );
            None
        }
        Some("xess") => {
            warnings.push(
                "XeSS has no Runtime support yet; LARP_UPSCALER not sent, the title's settings file decides.".to_string(),
            );
            None
        }
        Some(other) => {
            warnings.push(format!(
                "Upscaler mode {other} is not one the Runtime takes (native, DLSS or FSR); LARP_UPSCALER not sent."
            ));
            None
        }
    };
    if let Some(u) = upscaler {
        put(&mut set, "LARP_UPSCALER", u.to_string());
    }
    let upscaling = matches!(upscaler, Some("dlss" | "fsr"));

    if let Some(q) = s.upscaler_quality.as_deref() {
        let scale = match q {
            "native_aa" => Some("1.0"),
            "quality" => Some("0.6667"),
            "balanced" => Some("0.58"),
            "performance" => Some("0.5"),
            "ultra_performance" => Some("0.3333"),
            _ => None,
        };
        match scale {
            Some(v) if upscaling => put(&mut set, "LARP_UPSCALER_SCALE", v.to_string()),
            // Nothing is upscaled: there is no render scale to send.
            Some(_) => {}
            None => warnings.push(format!(
                "Upscaler quality {q} has no Runtime scale; LARP_UPSCALER_SCALE not sent."
            )),
        }
    }

    // The present modes that turn frame generation on, and the generator each sends.
    // (the generator sent, its name).
    let generator = match s.present_mode.as_deref() {
        Some("frame_gen_dlss_g") => Some(("dlss", "DLSS")),
        Some("frame_gen_fsr") => Some(("fsr", "FSR")),
        _ => None,
    };
    match (s.present_mode.as_deref(), generator) {
        (_, Some((value, _))) if upscaling => {
            let mult = match s.frame_gen_multiplier.as_deref() {
                None | Some("2x") => "2x",
                Some(m @ ("3x" | "4x")) => {
                    if value == "fsr" {
                        warnings.push(format!(
                            "FSR Frame Generation supports 2x only ({m} needs DLSS); LARP_FRAME_GENERATION held to 2x."
                        ));
                        "2x"
                    } else {
                        m
                    }
                }
                Some(other) => {
                    warnings.push(format!(
                        "Frame generation multiplier {other} is not one the Runtime takes (2x, 3x or 4x); LARP_FRAME_GENERATION held to 2x."
                    ));
                    "2x"
                }
            };
            put(&mut set, "LARP_FRAME_GENERATION", mult.to_string());
            put(&mut set, "LARP_FRAME_GENERATOR", value.to_string());
        }
        (_, Some((_, name))) => warnings.push(format!(
            "{name} Frame Generation needs DLSS or FSR upscaling on; LARP_FRAME_GENERATION and LARP_FRAME_GENERATOR not sent."
        )),
        // No Runtime knob for these.
        (None | Some("vsync" | "tearing_vrr" | "mailbox" | "immediate" | "unknown"), None) => {}
        (Some(other), None) => {
            warnings.push(format!("Present mode {other} is not one the Deck knows; nothing sent for it."))
        }
    }

    if let Some(n) = s.subrender_workers {
        match whole(n).filter(|n| (BUILT_SUBRENDER_WORKERS..=MAX_SUBRENDER_WORKERS).contains(n)) {
            Some(n) => put(&mut set, "LARP_SUBRENDER_WORKERS", format!("{n}")),
            None => warnings.push(format!(
                "Sub-render workers {n}: the Runtime takes {BUILT_SUBRENDER_WORKERS} (the title's own, async compute \
                 on) or {} to {MAX_SUBRENDER_WORKERS} (async compute off); LARP_SUBRENDER_WORKERS not sent, so the \
                 Runtime defaults to maximum recording threads with async compute off (set LARP_ASYNC_COMPUTE=1 to \
                 opt into async compute).",
                BUILT_SUBRENDER_WORKERS + 1.0
            )),
        }
    }

    // Presence-only in the Runtime: any value, even `0`, turns DRED on.
    if s.dred_always_on {
        put(&mut set, "LARP_D3D12_DRED", "1".to_string());
    }

    match s.prewarm_mode.as_deref() {
        None => {}
        Some(mode @ ("smart" | "full" | "on_demand")) => {
            put(&mut set, "LARP_PREWARM_MODE", mode.to_string());
        }
        Some(other) => warnings.push(format!(
            "Pre-warm mode {other} is not one the Runtime takes (smart, full or on_demand); LARP_PREWARM_MODE not sent."
        )),
    }

    if let Some(n) = s.commit_reserve_gb {
        match whole(n) {
            Some(n) => {
                let held = n.clamp(1.0, MAX_COMMIT_RESERVE_GB);
                if !(1.0..=MAX_COMMIT_RESERVE_GB).contains(&n) {
                    warnings.push(format!(
                        "Commit reserve {n} GiB: the Runtime takes 1 to {MAX_COMMIT_RESERVE_GB} GiB, held to {held}."
                    ));
                }
                put(&mut set, "LARP_COMMIT_RESERVE_GB", format!("{held}"));
            }
            None => warnings.push(format!(
                "Commit reserve {n} is not a whole number; LARP_COMMIT_RESERVE_GB not sent."
            )),
        }
    }

    match s.window_mode.as_deref() {
        None => {}
        Some(mode @ ("borderless" | "windowed")) => put(&mut set, "LARP_BORDERLESS", mode.to_string()),
        Some(other) => warnings.push(format!(
            "Window mode {other} is not one the Runtime takes (borderless or windowed); LARP_BORDERLESS not sent."
        )),
    }

    match s.resolution.as_deref() {
        None | Some("auto") => {}
        Some(res @ ("1280x720" | "1664x936" | "1920x1080" | "2560x1440" | "3840x2160")) => {
            put(&mut set, "LARP_RESOLUTION", res.to_string());
        }
        Some(other) => warnings.push(format!(
            "Output resolution {other} is not one the Runtime takes (auto, 1280x720, 1664x936, 1920x1080, 2560x1440 or 3840x2160); LARP_RESOLUTION not sent."
        )),
    }

    match s.edge_dpi_aware.as_deref() {
        None | Some("off") => {}
        Some("on") => put(&mut set, "LARP_EDGE_DPI_AWARE", "on".to_string()),
        Some(other) => warnings.push(format!(
            "DPI awareness {other} is not one the Runtime takes (off or on); LARP_EDGE_DPI_AWARE not sent."
        )),
    }

    match s.edge_scaling.as_deref() {
        None | Some("stretch") => {}
        Some("none") => put(&mut set, "LARP_EDGE_SCALING", "none".to_string()),
        Some(other) => warnings.push(format!(
            "Edge scaling {other} is not one the Runtime takes (stretch or none); LARP_EDGE_SCALING not sent."
        )),
    }

    match s.reflex.as_deref() {
        None => {}
        Some(mode @ ("off" | "on" | "boost")) => put(&mut set, "LARP_REFLEX", mode.to_string()),
        Some(other) => warnings.push(format!(
            "NVIDIA Reflex {other} is not one the Runtime takes (off, on or boost); LARP_REFLEX not sent."
        )),
    }

    match s.sharpening.as_deref() {
        None => {}
        Some("off") => put(&mut set, "LARP_SHARPENING", "off".to_string()),
        Some("1") => put(&mut set, "LARP_SHARPENING", "1.0".to_string()),
        Some(v @ ("0.1" | "0.2" | "0.3" | "0.4" | "0.5" | "0.6" | "0.7" | "0.8" | "0.9" | "1.0")) => {
            put(&mut set, "LARP_SHARPENING", v.to_string());
        }
        Some(other) => warnings.push(format!(
            "Upscaler sharpening {other} is not one the Runtime takes (off or 0.1 to 1.0); LARP_SHARPENING not sent."
        )),
    }

    match s.anisotropy.as_deref() {
        None | Some("auto") => {}
        Some(v @ ("4" | "8" | "16")) => put(&mut set, "LARP_ANISOTROPY", v.to_string()),
        Some(other) => warnings.push(format!(
            "Anisotropic filtering {other} is not one the Runtime takes (auto, 4, 8 or 16); LARP_ANISOTROPY not sent."
        )),
    }

    match s.sampler_mip_bias.as_deref() {
        None | Some("auto") => {}
        Some(v @ ("off" | "-0.5" | "-1.0" | "-1.5")) => put(&mut set, "LARP_SAMPLER_MIP_BIAS", v.to_string()),
        Some(other) => warnings.push(format!(
            "Sampler mip bias {other} is not one the Runtime takes (auto, off, -0.5, -1.0 or -1.5); LARP_SAMPLER_MIP_BIAS not sent."
        )),
    }

    match s.texture_detail.as_deref() {
        None => {}
        Some("full" | "0") => put(&mut set, "LARP_TEXTURE_DETAIL", "0".to_string()),
        Some(v @ ("1" | "2")) => put(&mut set, "LARP_TEXTURE_DETAIL", v.to_string()),
        Some(other) => warnings.push(format!(
            "Texture detail {other} is not one the Runtime takes (full, 0, 1 or 2); LARP_TEXTURE_DETAIL not sent."
        )),
    }

    match s.dlss_preset.as_deref() {
        None | Some("auto") => {}
        Some(v @ ("E" | "F" | "J" | "K" | "L" | "M")) => put(&mut set, "LARP_DLSS_PRESET", v.to_string()),
        Some(other) => warnings.push(format!(
            "DLSS preset {other} is not one the Runtime takes (auto, E, F, J, K, L or M); LARP_DLSS_PRESET not sent."
        )),
    }

    match s.alias_share.as_deref() {
        None | Some("auto") => {}
        Some(v @ ("1" | "0")) => put(&mut set, "LARP_ALIAS_SHARE", v.to_string()),
        Some(other) => warnings.push(format!(
            "VRAM alias sharing {other} is not one the Runtime takes (auto, 1 or 0); LARP_ALIAS_SHARE not sent."
        )),
    }

    if let Some(n) = s.pipeline_cache_cap_gb {
        match whole(n) {
            Some(n) => {
                let held = n.clamp(1.0, MAX_PIPELINE_CACHE_CAP_GB);
                if !(1.0..=MAX_PIPELINE_CACHE_CAP_GB).contains(&n) {
                    warnings.push(format!(
                        "Pipeline cache cap {n} GiB: the Runtime takes 1 to {MAX_PIPELINE_CACHE_CAP_GB} GiB, held to {held}."
                    ));
                }
                put(&mut set, "LARP_PIPELINE_CACHE_CAP_GB", format!("{held}"));
            }
            None => warnings.push(format!(
                "Pipeline cache cap {n} is not a whole number; LARP_PIPELINE_CACHE_CAP_GB not sent."
            )),
        }
    }

    match s.dstorage_cache_gb.as_deref() {
        None | Some("auto") => {}
        Some(v @ ("2" | "4" | "8" | "16")) => put(&mut set, "LARP_DSTORAGE_CACHE_GB", v.to_string()),
        Some(other) => warnings.push(format!(
            "DirectStorage cache {other} is not one the Runtime takes (auto, 2, 4, 8 or 16); LARP_DSTORAGE_CACHE_GB not sent."
        )),
    }

    match s.cores.as_deref() {
        None => {}
        Some("fast" | "split") => put(&mut set, "LARP_CORES", "fast".to_string()),
        Some(v @ ("fast-shared" | "title" | "free")) => {
            put(&mut set, "LARP_CORES", v.to_string());
        }
        Some(other) => warnings.push(format!(
            "CPU core placement {other} is not one the Runtime takes (fast, fast-shared, title or free); LARP_CORES not sent."
        )),
    }

    if s.async_submit {
        put(&mut set, "LARP_ASYNC_SUBMIT", "1".to_string());
    }
    if s.bind_cache {
        put(&mut set, "LARP_BIND_CACHE", "1".to_string());
    }
    if s.lockfree_views {
        put(&mut set, "LARP_LOCKFREE_VIEWS", "1".to_string());
    }
    if s.frame_timeline {
        put(&mut set, "LARP_FRAME_TIMELINE", "1".to_string());
    }
    if s.perf_overlay {
        put(&mut set, "LARP_PERF_OVERLAY", "1".to_string());
    }

    if let Some(n) = s.stall_seconds {
        match whole(n).filter(|n| (0.0..=MAX_STALL_SECONDS).contains(n)) {
            Some(n) => put(&mut set, "LARP_STALL_S", format!("{n}")),
            None => warnings.push(format!(
                "Stall timeout {n} is not a whole number from 0 to {MAX_STALL_SECONDS}; LARP_STALL_S not sent."
            )),
        }
    }

    let unset = DECK_RUNTIME_VARS
        .iter()
        .filter(|&&var| !set.iter().any(|(name, _)| name == var))
        .map(|&var| var.to_string())
        .collect();
    SettingsEnv { set, unset, warnings }
}

fn canonical_overlay_key(name: &str) -> Option<String> {
    if name.len() >= 2 && name.starts_with('f') {
        let rest = &name[1..];
        if rest.bytes().all(|b| b.is_ascii_digit()) {
            return rest
                .parse::<u8>()
                .ok()
                .filter(|n| (1..=24).contains(n))
                .map(|n| format!("f{n}"));
        }
    }
    if let Some(rest) = name.strip_prefix("numpad") {
        if rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit() {
            return Some(name.to_string());
        }
        return None;
    }
    if name.len() == 1 {
        let b = name.as_bytes()[0];
        if b.is_ascii_lowercase() || b.is_ascii_digit() {
            return Some(name.to_string());
        }
    }
    match name {
        "insert" | "ins" => Some("insert".to_string()),
        "delete" | "del" => Some("delete".to_string()),
        "home" => Some("home".to_string()),
        "end" => Some("end".to_string()),
        "pageup" | "pgup" => Some("pageup".to_string()),
        "pagedown" | "pgdn" => Some("pagedown".to_string()),
        "pause" => Some("pause".to_string()),
        "scrolllock" => Some("scrolllock".to_string()),
        _ => None,
    }
}

fn parse_overlay_chord(text: &str) -> Result<String, String> {
    let cleaned: String = text
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .collect();
    if cleaned.is_empty() {
        return Err("Enter two keys split by a comma (for example rshift+f12,rshift+f11).".to_string());
    }
    let (modifier, key_part) = match cleaned.rsplit_once('+') {
        Some((m, k)) => {
            let norm = match m {
                "rshift" | "rightshift" => "rshift",
                "lshift" | "leftshift" => "lshift",
                "rctrl" | "rightctrl" | "rcontrol" | "rightcontrol" => "rctrl",
                "lctrl" | "leftctrl" | "lcontrol" | "leftcontrol" => "lctrl",
                "ralt" | "rightalt" => "ralt",
                "lalt" | "leftalt" => "lalt",
                "shift" | "ctrl" | "control" | "alt" => {
                    return Err(
                        "Name the side of the modifier (rshift, lshift, rctrl, lctrl, ralt, lalt).".to_string()
                    );
                }
                _ => return Err(format!("\"{m}\" is not a valid modifier.")),
            };
            (Some(norm), k)
        }
        None => (None, cleaned.as_str()),
    };
    let key = canonical_overlay_key(key_part).ok_or_else(|| {
        let shown = if key_part.is_empty() { text.trim() } else { key_part };
        format!("\"{shown}\" is not a recognised key.")
    })?;
    if matches!(key.as_str(), "f1" | "f9" | "f10") {
        return Err(format!("{} is reserved for NoHitch (F1, F9, F10).", key.to_ascii_uppercase()));
    }
    Ok(match modifier {
        Some(m) => format!("{m}+{key}"),
        None => key,
    })
}

/// Validates a custom `LARP_OVERLAY_KEYS` string (`<toggle>,<cycle>`).
/// Empty or spaces-only is valid (means Runtime default `rshift+f12,rshift+f11`).
/// Control characters (including tabs and newlines) are rejected so pasted tabs never
/// fail silently in the Runtime's chord parser.
pub fn validate_overlay_keys(value: &str) -> Result<(), String> {
    if value.chars().any(|c| c.is_control()) {
        return Err("Overlay hotkeys cannot contain tabs or control characters.".to_string());
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut parts = trimmed.split(',');
    let (Some(first), Some(second), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err("Enter two keys split by a comma (toggle,cycle), for example rshift+f12,rshift+f11.".to_string());
    };
    let a = parse_overlay_chord(first)?;
    let b = parse_overlay_chord(second)?;
    if a == b {
        return Err("The toggle key and cycle key cannot be the same.".to_string());
    }
    Ok(())
}

/// Plans `LARP_OVERLAY_KEYS` without ever removing it from the child's environment.
/// Respects any non-empty value the user already set on this PC. Mirrored by `planOverlayKeysEnv`
/// in contracts/launch.ts.
pub fn overlay_keys_env(
    overlay_keys: Option<&str>,
    user_value: impl Fn(&'static str) -> Option<OsString>,
) -> OverlayEnv {
    let mut out = OverlayEnv::default();
    let raw = overlay_keys.unwrap_or("");
    let trimmed = raw.trim();
    if trimmed.is_empty() && !raw.chars().any(|c| c.is_control()) {
        return out;
    }
    let shown = if trimmed.is_empty() { raw } else { trimmed };
    if let Err(err) = validate_overlay_keys(raw) {
        out.warnings.push(format!(
            "Overlay hotkeys \"{shown}\" refused ({err}); LARP_OVERLAY_KEYS not sent."
        ));
        return out;
    }
    if user_value("LARP_OVERLAY_KEYS").is_some_and(|own| own.to_str().is_some_and(|s| !s.trim().is_empty())) {
        out.warnings.push(format!(
            "LARP_OVERLAY_KEYS is already set on this PC, so the Runtime uses that value; the Deck's choice ({trimmed}) is not sent."
        ));
    } else {
        out.set.push(("LARP_OVERLAY_KEYS".to_string(), trimmed.to_string()));
    }
    out
}

/// Everything needed to start the child, decided before spawning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Variables set for the child.
    pub env: Vec<(String, String)>,
    /// Variables removed from the child's environment (inherited from the Deck's otherwise).
    pub env_remove: Vec<String>,
    /// Settings left out because the Runtime does not take them.
    pub warnings: Vec<String>,
    pub cwd: PathBuf,
    pub log_path: PathBuf,
}

/// What `launch_runtime` returns: the child's state, the settings left out, and the
/// variables that were set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchOutcome {
    #[serde(flatten)]
    pub status: RuntimeProcessStatus,
    pub warnings: Vec<String>,
    pub sent_env: Vec<(String, String)>,
}

/// Gives `cmd` the plan's environment: removals first, then the values set.
pub fn apply_env(cmd: &mut Command, plan: &LaunchPlan) {
    for k in &plan.env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in &plan.env {
        cmd.env(k, v);
    }
}

/// The child's state as the UI sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeProcessStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub log_tail: Vec<String>,
    pub log_path: String,
}

/// Where the Runtime binary is: `NOHITCH_RUNTIME_EXE` if set, else beside `deck_exe`.
pub fn resolve_runtime_exe(deck_exe: &Path, override_var: Option<OsString>) -> PathBuf {
    if let Some(v) = override_var.filter(|v| !v.is_empty()) {
        return PathBuf::from(v);
    }
    deck_exe
        .parent()
        .map(|d| d.join(RUNTIME_EXE_NAME))
        .unwrap_or_else(|| PathBuf::from(RUNTIME_EXE_NAME))
}

/// The size or the cap the user set himself (`LARP_RESOLUTION`, else
/// `LARP_RESOLUTION_MAX`), which the Deck then leaves alone.
pub fn user_output_size() -> Option<OsString> {
    std::env::var_os("LARP_RESOLUTION")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("LARP_RESOLUTION_MAX"))
}

/// The mouse and keyboard layout the release ships next to the Runtime.
pub const BINDINGS_FILE_NAME: &str = "bindings.ini";

/// The output sizes the title's own list holds, largest first (the Runtime's
/// `resolution` setting, `LARP_RESOLUTION`).
pub const OUTPUT_SIZES: [(u32, u32); 5] = [(3840, 2160), (2560, 1440), (1920, 1080), (1664, 936), (1280, 720)];

/// The output size cap to send as `LARP_RESOLUTION_MAX`: the largest of
/// [`OUTPUT_SIZES`] that fits the display, so the title is not drawn at a size
/// the display then shrinks (its settings kept 3840x2160 on a 2560x1440
/// display, and every frame paid for 4K). A cap, not a size: a smaller size the
/// player chose stays. None when the user set the size or the cap himself
/// (`user_value`), when the display was not read, or when it is smaller than
/// every size.
pub fn output_size_for(display: Option<(u32, u32)>, user_value: Option<OsString>) -> Option<String> {
    if user_value.is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let (dw, dh) = display?;
    OUTPUT_SIZES
        .iter()
        .find(|&&(w, h)| w <= dw && h <= dh)
        .map(|&(w, h)| format!("{w}x{h}"))
}

/// Plans the automatic `LARP_RESOLUTION_MAX` display cap. Returns `None` when the Deck
/// sent an explicit `LARP_RESOLUTION` or when the user already set `LARP_RESOLUTION` or
/// `LARP_RESOLUTION_MAX` in their PC environment.
pub fn plan_resolution_cap(
    explicit_resolution: bool,
    display: Option<(u32, u32)>,
    user_resolution: Option<OsString>,
    user_resolution_max: Option<OsString>,
) -> Option<String> {
    if explicit_resolution {
        return None;
    }
    let user_size = user_resolution
        .filter(|v| !v.is_empty())
        .or_else(|| user_resolution_max.filter(|v| !v.is_empty()));
    output_size_for(display, user_size)
}

/// Seeds or updates `<state_dir>/bindings.ini` from `<runtime_dir>/bindings.ini`
/// unless the user already set `LARP_MNK_BINDINGS`, and returns the per-user Keymap path
/// to send to the Runtime.
pub fn mnk_bindings_in(
    runtime_dir: &Path,
    state_dir: &Path,
    user_value: Option<OsString>,
) -> Option<PathBuf> {
    if user_value.is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let user_keymap = larp_keymap::default_keymap_path(state_dir);
    let shipped = runtime_dir.join(BINDINGS_FILE_NAME);
    let shipped_opt = shipped.is_file().then_some(shipped.as_path());
    if user_keymap.is_file() || shipped_opt.is_some() {
        let _ = larp_keymap::seed_or_merge_user_keymap(&user_keymap, shipped_opt);
        if user_keymap.is_file() {
            return Some(user_keymap);
        }
        if shipped.is_file() {
            return Some(shipped);
        }
    }
    None
}

/// The layout to send as `LARP_MNK_BINDINGS`: `bindings.ini` next to the Runtime,
/// unless the user already names a layout of his own in that variable (it reaches
/// the Runtime through the inherited environment). Without it, mouse and keyboard
/// stay off in the Runtime and menus ignore clicks.
pub fn mnk_bindings(runtime_dir: &Path, user_value: Option<OsString>) -> Option<PathBuf> {
    if user_value.is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let file = runtime_dir.join(BINDINGS_FILE_NAME);
    file.is_file().then_some(file)
}

/// The folder beside the Runtime that holds AMD's FidelityFX runtime (shipped in the zip;
/// docs/adr/0006-frame-generation-runtimes.md).
pub const FIDELITYFX_DIR_NAME: &str = "fidelityfx";
/// AMD's loader, which the Runtime loads from `LARP_FSR_PATH` (larp-gpu's ffx.rs).
pub const FIDELITYFX_LOADER: &str = "amd_fidelityfx_loader_dx12.dll";
/// The Runtime's own default folder for NVIDIA's files, beside it (larp-gpu's streamline.rs).
pub const STREAMLINE_BESIDE_RUNTIME: &str = "streamline";
/// Streamline's interposer, the file streamline.rs loads first.
const STREAMLINE_INTERPOSER: &str = "sl.interposer.dll";

/// The folder to send as `LARP_FSR_PATH`: `fidelityfx` beside the Runtime when AMD's loader
/// is in it, unless the user names a folder himself (it reaches the Runtime through the
/// inherited environment). Without it FSR upscaling and FSR frame generation are off.
pub fn fsr_path(runtime_dir: &Path, user_value: Option<OsString>) -> Option<PathBuf> {
    if user_value.is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let dir = runtime_dir.join(FIDELITYFX_DIR_NAME);
    dir.join(FIDELITYFX_LOADER).is_file().then_some(dir)
}

/// Where the Runtime finds NVIDIA's frame generation files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvidiaFolder {
    pub path: PathBuf,
    /// The Deck sends it as `LARP_STREAMLINE_DIR` (the Runtime would not look there itself).
    pub send: bool,
}

/// NVIDIA's frame generation files for this launch: the user's own `LARP_STREAMLINE_DIR`
/// when it holds Streamline's interposer, else the folder the Deck fetched them into (sent),
/// else `streamline` beside the Runtime (which the Runtime finds itself). None: DLSS frame
/// generation cannot run.
pub fn nvidia_folder(state_dir: &Path, runtime_dir: &Path, user_value: Option<OsString>) -> Option<NvidiaFolder> {
    if let Some(v) = user_value.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(v);
        return path.join(STREAMLINE_INTERPOSER).is_file().then_some(NvidiaFolder { path, send: false });
    }
    let fetched = crate::nvidia_files::folder_in(state_dir);
    if crate::nvidia_files::status_of(&fetched).ready {
        return Some(NvidiaFolder { path: fetched, send: true });
    }
    let beside = runtime_dir.join(STREAMLINE_BESIDE_RUNTIME);
    beside.join(STREAMLINE_INTERPOSER).is_file().then_some(NvidiaFolder { path: beside, send: false })
}

/// The folder to send as `LARP_DLSS_PATH`: NVIDIA's files folder when it holds the DLSS
/// upscaling model, unless the user names a folder himself.
pub fn dlss_path(nvidia: Option<&NvidiaFolder>, user_value: Option<OsString>) -> Option<PathBuf> {
    if user_value.is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let folder = nvidia?;
    folder.path.join(crate::nvidia_files::DLSS_MODEL).is_file().then(|| folder.path.clone())
}

/// The warning when DLSS frame generation is asked for, NVIDIA's files are not there and
/// FSR's frame generation can run instead.
pub const NO_NVIDIA_FILES_WARNING: &str = "DLSS Frame Generation needs NVIDIA's frame generation files (Auto-Detect: \
     Get NVIDIA frame generation files); LARP_FRAME_GENERATOR=fsr sent instead, so FSR generates the frames.";
/// The warning when DLSS upscaling is asked for, NVIDIA's DLSS model is not there and FSR
/// can upscale instead.
pub const NO_DLSS_MODEL_WARNING: &str = "DLSS upscaling needs NVIDIA's DLSS model, nvngx_dlss.dll (Auto-Detect \
     downloads NVIDIA's files); LARP_UPSCALER=fsr sent instead, so FSR upscales.";

/// The vendors' files this launch has (ADR 0006).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VendorFiles {
    /// Streamline's interposer: DLSS frame generation can run.
    pub streamline: bool,
    /// NVIDIA's DLSS upscaling model (`nvngx_dlss.dll`): DLSS upscaling can run.
    pub dlss_model: bool,
    /// AMD's FidelityFX loader: FSR upscaling and FSR frame generation can run.
    pub fidelityfx: bool,
}

/// Whether the folder the user named holds `file`.
fn user_folder_holds(user_value: Option<&OsString>, file: &str) -> bool {
    user_value.is_some_and(|v| !v.is_empty() && Path::new(v).join(file).is_file())
}

/// Where the vendors' files are missing, asks for FSR instead of DLSS (the Runtime would
/// otherwise keep the title's own upscaler, and frame generation needs the layer's upscaler
/// on), and says what will really run. Returns the warnings.
pub fn fall_back_to_fsr(env: &mut [(String, String)], files: VendorFiles) -> Vec<String> {
    const FIDELITYFX: &str = "AMD's FidelityFX runtime (fidelityfx\\ beside the Runtime)";
    const DLSS_MODEL_TEXT: &str = "NVIDIA's DLSS model, nvngx_dlss.dll (Auto-Detect downloads NVIDIA's files)";
    let mut warnings = Vec::new();
    let generating = env.iter().any(|(k, _)| k == "LARP_FRAME_GENERATOR");
    // Said when no upscaler of the layer runs while a generator is asked for.
    let no_frames = if generating { ", and frame generation cannot run without it, so no frames are generated" } else { "" };

    // Whether an upscaler of the layer will really run.
    let upscaling = match env.iter_mut().find(|(k, _)| k == "LARP_UPSCALER") {
        Some((_, v)) if v == "dlss" && !files.dlss_model => {
            *v = "fsr".to_string();
            if files.fidelityfx {
                warnings.push(NO_DLSS_MODEL_WARNING.to_string());
            } else {
                warnings.push(format!(
                    "DLSS upscaling needs {DLSS_MODEL_TEXT}; LARP_UPSCALER=fsr sent instead, but {FIDELITYFX} \
                     is not there either, so the title's own upscaler stays{no_frames}."
                ));
            }
            files.fidelityfx
        }
        Some((_, v)) if v == "dlss" => true,
        Some((_, v)) if v == "fsr" && !files.fidelityfx => {
            warnings.push(format!(
                "FSR upscaling needs {FIDELITYFX}, which is not there, so the title's own upscaler stays{no_frames}."
            ));
            false
        }
        Some((_, v)) => v == "fsr",
        None => false,
    };

    let mut fell_back_to_fsr_fg = false;
    if let Some((_, v)) = env.iter_mut().find(|(k, _)| k == "LARP_FRAME_GENERATOR") {
        if v == "dlss" && !files.streamline {
            *v = "fsr".to_string();
            fell_back_to_fsr_fg = true;
            if files.fidelityfx && upscaling {
                warnings.push(NO_NVIDIA_FILES_WARNING.to_string());
            } else {
                let why = if files.fidelityfx {
                    "no upscaler of the layer runs".to_string()
                } else {
                    format!("{FIDELITYFX} is not there")
                };
                warnings.push(format!(
                    "DLSS Frame Generation needs NVIDIA's frame generation files (Auto-Detect: Get NVIDIA frame \
                     generation files); LARP_FRAME_GENERATOR=fsr sent instead, but {why}, so no frames are generated."
                ));
            }
        } else if v == "fsr" && upscaling && !files.fidelityfx {
            warnings.push(format!(
                "FSR Frame Generation needs {FIDELITYFX}, which is not there, so no frames are generated."
            ));
        }
    }
    if fell_back_to_fsr_fg {
        if let Some((_, v)) = env.iter_mut().find(|(k, _)| k == "LARP_FRAME_GENERATION") {
            if v != "2x" {
                *v = "2x".to_string();
            }
        }
    }
    warnings
}

/// Checks the inputs and builds the plan. Nothing is started here.
pub fn build_launch_plan(
    runtime_exe: &Path,
    title_exe: &Path,
    settings: &LaunchSettings,
    state_dir: &Path,
) -> Result<LaunchPlan, String> {
    if !title_exe.is_absolute() {
        return Err("Use the full path to the title .exe.".into());
    }
    let is_exe = title_exe
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !is_exe {
        return Err("The title must be a .exe file.".into());
    }
    if !title_exe.is_file() {
        return Err(format!("Title not found: {}", title_exe.display()));
    }
    if !runtime_exe.is_file() {
        return Err(format!(
            "{RUNTIME_EXE_NAME} not found next to the Control Deck ({}).",
            runtime_exe.display()
        ));
    }

    let SettingsEnv { set, unset, mut warnings } = settings_env(settings);
    let mut env = vec![("NOHITCH_STATE_DIR".to_string(), state_dir.to_string_lossy().into_owned())];
    env.extend(set);

    let cwd = runtime_exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if let Some(layout) = mnk_bindings_in(&cwd, state_dir, std::env::var_os("LARP_MNK_BINDINGS")) {
        env.push(("LARP_MNK_BINDINGS".to_string(), layout.to_string_lossy().into_owned()));
    }
    let explicit_resolution = env.iter().any(|(k, _)| k == "LARP_RESOLUTION");
    if let Some(size) = plan_resolution_cap(
        explicit_resolution,
        crate::dxgi_probe::primary_display_size(),
        std::env::var_os("LARP_RESOLUTION"),
        std::env::var_os("LARP_RESOLUTION_MAX"),
    ) {
        env.push(("LARP_RESOLUTION_MAX".to_string(), size));
    }
    // The vendors' runtimes for upscaling and frame generation (ADR 0006).
    let user_fsr = std::env::var_os("LARP_FSR_PATH");
    let fsr_sent = fsr_path(&cwd, user_fsr.clone());
    if let Some(dir) = &fsr_sent {
        env.push(("LARP_FSR_PATH".to_string(), dir.to_string_lossy().into_owned()));
    }
    let nvidia = nvidia_folder(state_dir, &cwd, std::env::var_os("LARP_STREAMLINE_DIR"));
    if let Some(folder) = nvidia.as_ref().filter(|f| f.send) {
        env.push(("LARP_STREAMLINE_DIR".to_string(), folder.path.to_string_lossy().into_owned()));
    }
    let user_dlss = std::env::var_os("LARP_DLSS_PATH");
    let dlss_sent = dlss_path(nvidia.as_ref(), user_dlss.clone());
    if let Some(dir) = &dlss_sent {
        env.push(("LARP_DLSS_PATH".to_string(), dir.to_string_lossy().into_owned()));
    }
    // Without NVIDIA's files DLSS would run nothing: FSR's instead, and the warnings say
    // what really runs. NGX looks for the DLSS model in the Runtime's own folder first.
    let files = VendorFiles {
        streamline: nvidia.is_some(),
        dlss_model: dlss_sent.is_some()
            || user_folder_holds(user_dlss.as_ref(), crate::nvidia_files::DLSS_MODEL)
            || cwd.join(crate::nvidia_files::DLSS_MODEL).is_file(),
        fidelityfx: fsr_sent.is_some() || user_folder_holds(user_fsr.as_ref(), FIDELITYFX_LOADER),
    };
    warnings.extend(fall_back_to_fsr(&mut env, files));
    // The overlay: only what differs from the Runtime's defaults, never over the user's own value.
    let overlay = overlay_env(settings.overlay.as_ref(), std::env::var_os);
    env.extend(overlay.set);
    warnings.extend(overlay.warnings);
    let overlay_keys = overlay_keys_env(settings.overlay_keys.as_deref(), std::env::var_os);
    env.extend(overlay_keys.set);
    warnings.extend(overlay_keys.warnings);

    Ok(LaunchPlan {
        program: runtime_exe.to_path_buf(),
        args: vec![
            OsString::from("run"),
            title_exe.as_os_str().to_os_string(),
            OsString::from("--execute"),
        ],
        env,
        env_remove: unset,
        warnings,
        cwd,
        log_path: state_dir.join(LAUNCH_LOG_NAME),
    })
}

/// Last `LOG_TAIL_LINES` non-empty lines of the log (lossy UTF-8).
pub fn read_log_tail(path: &Path) -> Vec<String> {
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = strip_ansi(&String::from_utf8_lossy(&buf));
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.trim_end().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let skip = lines.len().saturating_sub(LOG_TAIL_LINES);
    lines.into_iter().skip(skip).collect()
}

/// Removes terminal colour sequences (`ESC [ ... letter`) the Runtime's logger writes.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// The Runtime's process tree as one unit.
///
/// The Runtime relaunches itself when a title calls `XLaunchNewGame`: the tracked child
/// starts a successor process and exits. On Windows the child is put in a Job Object right
/// after spawn, so every process it starts later is born inside the same job; "running"
/// means the job still has live processes and Stop ends the whole job. Closing the Deck
/// (the job handle) leaves a running Runtime alone, as a launcher should.
#[cfg(windows)]
pub(crate) mod job {
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub struct Job(HANDLE);

    // SAFETY: the handle is a kernel object handle, usable from any thread, owned only by this Job.
    unsafe impl Send for Job {}

    impl Job {
        /// A new unnamed job. Its processes keep running when the handle closes (Deck exit);
        /// only `terminate` ends them.
        pub fn new() -> io::Result<Job> {
            // SAFETY: null attributes and name are allowed; the handle is owned by the Job.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Job(handle))
        }

        /// Ends every process in the job when the last handle to it closes (this `Job` being
        /// dropped, or the Deck exiting). Only the offline shader pre-compile asks for this: a
        /// Runtime that plays a title must outlive the Deck.
        pub fn kill_on_close(&self) -> io::Result<()> {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `info` is a readable structure of the class and size passed.
            let ok = unsafe {
                SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// Puts `child` in the job; processes it starts afterwards join the job too.
        pub fn assign(&self, child: &Child) -> io::Result<()> {
            self.assign_handle(child.as_raw_handle() as HANDLE)
        }

        /// Puts an already running process in the job (Windows 8+ nests jobs, so a
        /// process still in an earlier Deck's job can join this one too).
        pub fn assign_handle(&self, process: HANDLE) -> io::Result<()> {
            // SAFETY: both handles are open for the duration of the call.
            let ok = unsafe { AssignProcessToJobObject(self.0, process) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// Processes in the job that have not exited, or `None` if the query fails.
        pub fn active_processes(&self) -> Option<u32> {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: `info` is a writable structure of the class and size passed.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicAccountingInformation,
                    (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            (ok != 0).then_some(info.ActiveProcesses)
        }

        /// Ends every process in the job with `exit_code`.
        pub fn terminate(&self, exit_code: u32) {
            // SAFETY: the job handle is open.
            unsafe { TerminateJobObject(self.0, exit_code) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle is owned by this Job and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Without Job Objects only the child itself is tracked.
#[cfg(not(windows))]
pub(crate) mod job {
    use std::process::Child;

    pub struct Job;

    impl Job {
        pub fn new() -> std::io::Result<Job> {
            Ok(Job)
        }
        pub fn kill_on_close(&self) -> std::io::Result<()> {
            Ok(())
        }
        pub fn assign(&self, _child: &Child) -> std::io::Result<()> {
            Ok(())
        }
        pub fn assign_handle(&self, _process: super::scan::RawProcess) -> std::io::Result<()> {
            Ok(())
        }
        pub fn active_processes(&self) -> Option<u32> {
            None
        }
        pub fn terminate(&self, _exit_code: u32) {}
    }
}

/// Finds a Runtime that an earlier Deck started.
///
/// Closing the Deck leaves the Runtime running, and a new Deck process starts with nothing
/// tracked. The Runtime's successor after a relaunch is the same image (`current_exe` in
/// larp-hle's `lifecycle.rs`), so "a live process whose full image path is the Runtime exe"
/// finds every process of an earlier launch, and nothing else.
#[cfg(windows)]
mod scan {
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::process::Child;
    use std::time::SystemTime;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
        TerminateProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// An open handle to a found Runtime process.
    pub struct Found {
        pub pid: u32,
        pub handle: HANDLE,
    }

    // SAFETY: a process handle is a kernel object handle, usable from any thread.
    unsafe impl Send for Found {}

    /// Queries the kernel process creation time (`GetProcessTimes`) for an open handle.
    pub fn creation_time_for_handle(handle: HANDLE) -> Option<SystemTime> {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: `handle` is an open process handle with query rights; out-pointers are valid.
        let ok = unsafe {
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
        };
        if ok == 0 {
            return None;
        }
        super::filetime_to_system_time(creation.dwLowDateTime, creation.dwHighDateTime)
    }

    pub fn child_started_at(child: &Child) -> Option<SystemTime> {
        creation_time_for_handle(child.as_raw_handle() as HANDLE)
    }

    impl Found {
        pub fn alive(&self) -> bool {
            let mut code = 0u32;
            // SAFETY: the handle is open and has query rights.
            let ok = unsafe { GetExitCodeProcess(self.handle, &mut code) };
            ok != 0 && code == STILL_ACTIVE as u32
        }

        pub fn started_at(&self) -> Option<SystemTime> {
            creation_time_for_handle(self.handle)
        }

        pub fn terminate(&self, exit_code: u32) {
            // SAFETY: the handle is open and has terminate rights.
            unsafe { TerminateProcess(self.handle, exit_code) };
        }
    }

    impl Drop for Found {
        fn drop(&mut self) {
            // SAFETY: the handle is owned by this value and closed once.
            unsafe { CloseHandle(self.handle) };
        }
    }

    /// A path as Windows reports a process image: no `\\?\` prefix (`\\?\UNC\server\...`
    /// becomes `\\server\...`), backslashes, lower case.
    fn comparable(path: &str) -> String {
        let path = path.replace('/', "\\");
        let plain = match path.strip_prefix(r"\\?\UNC\") {
            Some(rest) => format!(r"\\{rest}"),
            None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_string(),
        };
        plain.to_lowercase()
    }

    /// The process image is the Runtime exe: compared as reported, then (for a mapped drive,
    /// a short 8.3 name or a junction) through the file system's own canonical path.
    fn same_image(image: &str, want: &str) -> bool {
        comparable(image) == want
            || std::fs::canonicalize(image).is_ok_and(|full| comparable(&full.to_string_lossy()) == want)
    }

    fn image_path(handle: HANDLE) -> Option<String> {
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` u16s; the call writes at most that many.
        let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) };
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }

    /// Every live process running `exe`, opened with the rights to track and end it.
    pub fn find(exe: &Path) -> Vec<Found> {
        let Ok(full) = std::fs::canonicalize(exe) else {
            return Vec::new();
        };
        let want = comparable(&full.to_string_lossy());
        let Some(want_name) = exe.file_name().map(|n| n.to_string_lossy().to_lowercase()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        // SAFETY: plain Toolhelp calls on a snapshot handle we own and close.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                // The file name first (cheap); the full path only for those.
                if String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase() == want_name {
                    let handle = OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA | PROCESS_TERMINATE,
                        0,
                        e.th32ProcessID,
                    );
                    if !handle.is_null() {
                        let found = Found { pid: e.th32ProcessID, handle };
                        if image_path(handle).is_some_and(|p| same_image(&p, &want)) && found.alive() {
                            out.push(found);
                        }
                    }
                }
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }

    /// Lists every live process matching `exe_name` (case-insensitive) with its OS creation time
    /// via Win32 ToolHelp + `GetProcessTimes`. Does not spawn any subprocess and opens only
    /// `PROCESS_QUERY_LIMITED_INFORMATION`.
    pub fn find_processes_by_name(exe_name: &str) -> Vec<super::ActiveRuntimeProcess> {
        let want_name = exe_name.trim().to_lowercase();
        if want_name.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        // SAFETY: plain ToolHelp snapshot calls on handles we own and close before returning.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase() == want_name {
                    let pid = e.th32ProcessID;
                    if pid > 0 {
                        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                        if !handle.is_null() {
                            let mut code = 0u32;
                            let alive = GetExitCodeProcess(handle, &mut code) != 0
                                && code == STILL_ACTIVE as u32;
                            let started_at = if alive {
                                creation_time_for_handle(handle)
                            } else {
                                None
                            };
                            CloseHandle(handle);
                            if let Some(started_at) = started_at {
                                out.push(super::ActiveRuntimeProcess { pid, started_at });
                            }
                        }
                    }
                }
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }
}

#[cfg(not(windows))]
mod scan {
    use std::path::Path;
    use std::process::Child;
    use std::time::SystemTime;

    pub type RawProcess = ();

    pub struct Found {
        pub pid: u32,
        pub handle: RawProcess,
    }

    pub fn child_started_at(_child: &Child) -> Option<SystemTime> {
        None
    }

    impl Found {
        pub fn alive(&self) -> bool {
            false
        }
        pub fn started_at(&self) -> Option<SystemTime> {
            None
        }
        pub fn terminate(&self, _exit_code: u32) {}
    }

    pub fn find(_exe: &Path) -> Vec<Found> {
        Vec::new()
    }

    pub fn find_processes_by_name(_exe_name: &str) -> Vec<super::ActiveRuntimeProcess> {
        Vec::new()
    }
}

/// Lists every live process matching `exe_name` (e.g. `nohitch-runtime.exe`) with its OS start time,
/// without spawning any subprocess.
pub fn find_running_runtime_processes_by_name(exe_name: &str) -> Vec<ActiveRuntimeProcess> {
    scan::find_processes_by_name(exe_name)
}

/// Finds the newest live process PID matching `exe_name` (e.g. `nohitch-runtime.exe`) without spawning a subprocess.
pub fn find_running_runtime_pid_by_name(exe_name: &str) -> Option<u32> {
    scan::find_processes_by_name(exe_name)
        .into_iter()
        .max_by_key(|p| (p.started_at, p.pid))
        .map(|p| p.pid)
}

/// How long [`Launcher::try_running`] waits out a short status call before it says "unknown".
const TRY_RUNNING_WAIT: Duration = Duration::from_millis(50);

/// Exit code given to every process Stop ends (the same code `Child::kill` uses).
const STOP_EXIT_CODE: u32 = 1;
/// How long Stop waits for the job's processes to be gone.
const STOP_WAIT: Duration = Duration::from_secs(5);

struct Tracked {
    /// The child this Deck started; `None` for a Runtime found from an earlier Deck.
    child: Option<Child>,
    /// The child and everything it starts (Stop ends them all; dropping it does not).
    job: job::Job,
    /// Processes of a Runtime an earlier Deck started, held open so Stop can end them
    /// even if the job could not take them.
    adopted: Vec<scan::Found>,
    pid: u32,
    /// OS process creation time (or spawn timestamp fallback on non-Windows).
    started_at: SystemTime,
    /// The original child's exit code, kept for display.
    exit_code: Option<i32>,
    /// The original child has exited (a successor it started may still run).
    exited: bool,
    log_path: PathBuf,
}

/// Run right before the Runtime spawns, and waited for.
type BeforeSpawn = Box<dyn Fn() + Send + Sync>;

/// Holds at most one Runtime process tree.
#[derive(Default)]
pub struct Launcher {
    inner: Mutex<Option<Tracked>>,
    /// The Runtime exe and its launch log, to find a Runtime an earlier Deck started.
    runtime: Option<(PathBuf, PathBuf)>,
    /// ADR 0007: the live button test closes every pad here, before the Runtime exists.
    before_spawn: Option<BeforeSpawn>,
}

impl Launcher {
    /// A launcher that also finds a Runtime started by an earlier Deck: before any
    /// status, start or stop, a live process running `runtime_exe` is taken over.
    pub fn with_runtime(runtime_exe: PathBuf, log_path: PathBuf) -> Launcher {
        Launcher { inner: Mutex::new(None), runtime: Some((runtime_exe, log_path)), before_spawn: None }
    }

    /// Runs `hook` on every start right before the Runtime spawns, and waits for it. It
    /// runs while the launcher is held: it must not call back into this launcher.
    pub fn with_before_spawn(mut self, hook: impl Fn() + Send + Sync + 'static) -> Launcher {
        self.before_spawn = Some(Box::new(hook));
        self
    }

    /// Whether a Runtime runs (this Deck's child or one an earlier Deck started), waiting at
    /// most [`TRY_RUNNING_WAIT`] for the launcher: `None` while a start, status or stop holds
    /// it longer (a start waits in the pre-spawn hook, so this must never block on it).
    pub fn try_running(&self) -> Option<bool> {
        self.try_running_excluding(Vec::new)
    }

    /// Like [`Self::try_running`], ignoring PIDs returned by `excluded_pids` during adoption.
    pub fn try_running_excluding(&self, excluded_pids: impl Fn() -> Vec<u32>) -> Option<bool> {
        let deadline = Instant::now() + TRY_RUNNING_WAIT;
        let mut guard = loop {
            match self.inner.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(_)) => return None,
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() >= deadline => return None,
                Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(2)),
            }
        };
        self.adopt_running(&mut guard, excluded_pids);
        Some(guard.as_mut().is_some_and(is_running))
    }

    /// When nothing tracked is running, takes over a Runtime an earlier Deck started.
    /// PIDs returned by `excluded_pids` (read after the process scan) are skipped so helper
    /// runs of the same binary (such as offline shader prewarm) are never adopted as a game.
    fn adopt_running(&self, slot: &mut Option<Tracked>, excluded_pids: impl Fn() -> Vec<u32>) {
        let Some((exe, log_path)) = &self.runtime else {
            return;
        };
        if let Some(t) = slot.as_mut() {
            if is_running(t) {
                return;
            }
        }
        let mut found = scan::find(exe);
        let ignored = excluded_pids();
        found.retain(|p| !ignored.contains(&p.pid) && p.alive());
        let Some(first) = found.first() else {
            return;
        };
        let pid = first.pid;
        let started_at = first.started_at().unwrap_or_else(SystemTime::now);
        let Ok(job) = job::Job::new() else {
            return;
        };
        for p in &found {
            // A process that cannot join is still ended through its own handle.
            let _ = job.assign_handle(p.handle);
        }
        *slot = Some(Tracked {
            child: None,
            job,
            adopted: found,
            pid,
            started_at,
            exit_code: None,
            exited: true,
            log_path: log_path.clone(),
        });
    }

    /// Starts the plan. Refuses while any process of a previous launch is still running.
    pub fn start(&self, plan: &LaunchPlan) -> Result<RuntimeProcessStatus, String> {
        self.start_excluding(plan, Vec::new)
    }

    /// Like [`Self::start`], ignoring PIDs returned by `excluded_pids` during adoption.
    pub fn start_excluding(
        &self,
        plan: &LaunchPlan,
        excluded_pids: impl Fn() -> Vec<u32>,
    ) -> Result<RuntimeProcessStatus, String> {
        let mut guard = self.inner.lock().map_err(|_| "launcher state poisoned".to_string())?;
        self.adopt_running(&mut guard, excluded_pids);
        if let Some(t) = guard.as_mut() {
            if is_running(t) {
                return Err(format!("The Runtime is already running (process {}).", t.pid));
            }
        }

        if let Some(dir) = plan.log_path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("Cannot create state folder: {e}"))?;
        }
        let log = File::create(&plan.log_path).map_err(|e| format!("Cannot create launch log: {e}"))?;
        let log_err = log.try_clone().map_err(|e| format!("Cannot open launch log: {e}"))?;

        let mut cmd = Command::new(&plan.program);
        cmd.args(&plan.args)
            .current_dir(&plan.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        apply_env(&mut cmd, plan);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let job = job::Job::new().map_err(|e| format!("Could not set up Runtime tracking: {e}"))?;
        // ADR 0007: every pad the Deck holds is closed, and SDL's gamepads stopped, before the
        // Runtime exists (no Bluetooth pad held twice, no press reaching the title).
        if let Some(hook) = &self.before_spawn {
            hook();
        }
        let launched_at = SystemTime::now();
        let mut child = cmd.spawn().map_err(|e| format!("Could not start the Runtime: {e}"))?;
        // Assign at once, before the Runtime gets far enough to relaunch itself: its
        // successor is then born inside the job.
        if let Err(e) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Could not track the Runtime process: {e}"));
        }
        let pid = child.id();
        let started_at = scan::child_started_at(&child).unwrap_or(launched_at);
        *guard = Some(Tracked {
            child: Some(child),
            job,
            adopted: Vec::new(),
            pid,
            started_at,
            exit_code: None,
            exited: false,
            log_path: plan.log_path.clone(),
        });
        Ok(status_of(guard.as_mut()))
    }

    /// The child's current state, reaping it if it has exited.
    pub fn status(&self) -> RuntimeProcessStatus {
        self.status_excluding(Vec::new)
    }

    /// Like [`Self::status`], ignoring PIDs returned by `excluded_pids` during adoption.
    pub fn status_excluding(&self, excluded_pids: impl Fn() -> Vec<u32>) -> RuntimeProcessStatus {
        match self.inner.lock() {
            Ok(mut guard) => {
                self.adopt_running(&mut guard, excluded_pids);
                status_of(guard.as_mut())
            }
            Err(_) => status_of(None),
        }
    }

    /// Lightweight check returning the active tracked Runtime process identity `(pid, started_at)`
    /// if alive, without reading the launch log. Always polls `child.try_wait()` so an exited child
    /// is never returned as alive.
    pub fn active_process(&self) -> Option<ActiveRuntimeProcess> {
        let Ok(mut guard) = self.inner.lock() else {
            return None;
        };
        let t = guard.as_mut()?;
        refresh(t);
        if !t.exited {
            let started_at = t
                .child
                .as_ref()
                .and_then(scan::child_started_at)
                .unwrap_or(t.started_at);
            return Some(ActiveRuntimeProcess { pid: t.pid, started_at });
        }
        t.adopted
            .iter()
            .filter(|p| p.alive())
            .map(|p| ActiveRuntimeProcess {
                pid: p.pid,
                started_at: p.started_at().unwrap_or(t.started_at),
            })
            .max_by_key(|p| (p.started_at, p.pid))
    }

    /// Lightweight check returning the active tracked Runtime PID if alive, without reading the launch log.
    pub fn active_pid(&self) -> Option<u32> {
        self.active_process().map(|p| p.pid)
    }

    /// Ends the child and every process it started, then reports the state.
    pub fn stop(&self) -> RuntimeProcessStatus {
        self.stop_excluding(Vec::new)
    }

    /// Like [`Self::stop`], ignoring PIDs returned by `excluded_pids` during adoption.
    pub fn stop_excluding(&self, excluded_pids: impl Fn() -> Vec<u32>) -> RuntimeProcessStatus {
        let Ok(mut guard) = self.inner.lock() else {
            return status_of(None);
        };
        self.adopt_running(&mut guard, excluded_pids);
        if let Some(t) = guard.as_mut() {
            if is_running(t) {
                t.job.terminate(STOP_EXIT_CODE);
                for p in &t.adopted {
                    p.terminate(STOP_EXIT_CODE);
                }
                if !t.exited {
                    if let Some(child) = t.child.as_mut() {
                        let _ = child.kill();
                        if let Ok(st) = child.wait() {
                            t.exited = true;
                            t.exit_code = st.code();
                        }
                    }
                }
                // Termination is asynchronous: wait until the tree is really gone.
                let deadline = Instant::now() + STOP_WAIT;
                while (t.job.active_processes().unwrap_or(0) > 0 || t.adopted.iter().any(|p| p.alive()))
                    && Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        status_of(guard.as_mut())
    }
}

/// True while the child or any process it started is alive.
fn is_running(t: &mut Tracked) -> bool {
    refresh(t);
    !t.exited || t.job.active_processes().unwrap_or(0) > 0 || t.adopted.iter().any(|p| p.alive())
}

/// Records the original child's exit once it has happened.
fn refresh(t: &mut Tracked) {
    if t.exited {
        return;
    }
    let Some(child) = t.child.as_mut() else {
        t.exited = true;
        return;
    };
    if let Ok(Some(st)) = child.try_wait() {
        t.exited = true;
        t.exit_code = st.code();
    }
}

fn status_of(t: Option<&mut Tracked>) -> RuntimeProcessStatus {
    match t {
        None => RuntimeProcessStatus {
            running: false,
            pid: None,
            exit_code: None,
            log_tail: Vec::new(),
            log_path: String::new(),
        },
        Some(t) => {
            let running = is_running(t);
            RuntimeProcessStatus {
                running,
                pid: Some(t.pid),
                exit_code: t.exit_code,
                log_tail: read_log_tail(&t.log_path),
                log_path: t.log_path.to_string_lossy().into_owned(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A temp folder removed when the test ends.
    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(tag: &str) -> TempDir {
        let d = std::env::temp_dir().join(format!("nohitch-launcher-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }

    fn system32(name: &str) -> PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        PathBuf::from(root).join("System32").join(name)
    }

    fn wait_exit(l: &Launcher) -> RuntimeProcessStatus {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let s = l.status();
            if !s.running || Instant::now() > deadline {
                return s;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn runtime_resolves_beside_the_deck_or_from_override() {
        let deck = Path::new(r"D:\Apps\NoHitch\NoHitch-Control-Deck.exe");
        assert_eq!(
            resolve_runtime_exe(deck, None),
            PathBuf::from(r"D:\Apps\NoHitch\nohitch-runtime.exe")
        );
        assert_eq!(
            resolve_runtime_exe(deck, Some(OsString::from(r"E:\dev\larp.exe"))),
            PathBuf::from(r"E:\dev\larp.exe")
        );
        assert_eq!(
            resolve_runtime_exe(deck, Some(OsString::new())),
            PathBuf::from(r"D:\Apps\NoHitch\nohitch-runtime.exe")
        );
    }

    #[test]
    fn plan_rejects_bad_inputs() {
        let state = temp_dir("reject");
        let runtime = system32("where.exe");
        let s = LaunchSettings { pipeline_workers: Some(4.0), telemetry: true, ..Default::default() };
        assert!(build_launch_plan(&runtime, Path::new("title.exe"), &s, &state)
            .unwrap_err()
            .contains("full path"));
        assert!(build_launch_plan(&runtime, &system32("drivers\\etc\\hosts"), &s, &state)
            .unwrap_err()
            .contains(".exe"));
        assert!(build_launch_plan(&runtime, &state.join("missing.exe"), &s, &state)
            .unwrap_err()
            .contains("not found"));
        assert!(build_launch_plan(&state.join("no-runtime.exe"), &runtime, &s, &state)
            .unwrap_err()
            .contains(RUNTIME_EXE_NAME));
    }

    #[test]
    fn plan_runs_the_title_with_only_real_settings() {
        let state = temp_dir("plan");
        let runtime = system32("where.exe");
        let title = system32("hostname.exe");
        let s = LaunchSettings { pipeline_workers: Some(9999.0), telemetry: false, ..Default::default() };
        let plan = build_launch_plan(&runtime, &title, &s, &state).unwrap();
        assert_eq!(plan.program, runtime);
        assert_eq!(
            plan.args,
            vec![OsString::from("run"), title.as_os_str().to_os_string(), OsString::from("--execute")]
        );
        assert_eq!(plan.cwd, runtime.parent().unwrap());
        assert_eq!(plan.log_path, state.join(LAUNCH_LOG_NAME));
        // The output size follows this PC's display (and none is sent when it is not read).
        let size = output_size_for(crate::dxgi_probe::primary_display_size(), user_output_size());
        let sent: Option<&str> =
            plan.env.iter().find(|(k, _)| k == "LARP_RESOLUTION_MAX").map(|(_, v)| v.as_str());
        assert_eq!(sent, size.as_deref());
        assert!(plan.env.iter().all(|(k, _)| k != "LARP_RESOLUTION"), "a cap, never the size");
        let keys: Vec<&str> =
            plan.env.iter().map(|(k, _)| k.as_str()).filter(|&k| k != "LARP_RESOLUTION_MAX").collect();
        assert_eq!(keys, vec!["NOHITCH_STATE_DIR", "NOHITCH_TELEMETRY", "LARP_PIPELINE_WORKERS"]);
        assert!(plan.env.contains(&("NOHITCH_TELEMETRY".into(), "0".into())));
        // Held to the Runtime's own 1 to 24, with a warning.
        assert!(plan.env.contains(&("LARP_PIPELINE_WORKERS".into(), "24".into())));
        assert_eq!(plan.warnings.len(), 1, "{:?}", plan.warnings);
        assert!(plan.warnings[0].contains("held to 24"), "{:?}", plan.warnings);
        let mut removed = plan.env_remove.clone();
        removed.sort();
        let mut others: Vec<String> = DECK_RUNTIME_VARS
            .iter()
            .filter(|&&v| v != "LARP_PIPELINE_WORKERS")
            .map(|&v| v.to_string())
            .collect();
        others.sort();
        assert_eq!(removed, others);
    }

    #[test]
    fn mnk_bindings_seeds_per_user_keymap_from_shipped_and_merges_updates() {
        let runtime_dir = temp_dir("mnk-shipped");
        let state_dir = temp_dir("mnk-state");

        // Neither shipped nor per-user exists -> nothing sent.
        assert_eq!(mnk_bindings_in(&runtime_dir, &state_dir, None), None);
        assert!(!state_dir.join(BINDINGS_FILE_NAME).exists());

        // Shipped exists -> seeded into per-user state folder, and state folder path is returned.
        fs::write(runtime_dir.join(BINDINGS_FILE_NAME), "A = Enter, Space\r\nB = Backspace\r\n").unwrap();
        let seeded = mnk_bindings_in(&runtime_dir, &state_dir, None);
        assert_eq!(seeded, Some(state_dir.join(BINDINGS_FILE_NAME)));
        assert_eq!(
            fs::read_to_string(state_dir.join(BINDINGS_FILE_NAME)).unwrap(),
            "A = Enter, Space\r\nB = Backspace\r\n"
        );

        // Player rebinds A and clears B; shipped update adds X = R -> X is merged, A and cleared B stay.
        larp_keymap::patch_file_locked(
            &state_dir.join(BINDINGS_FILE_NAME),
            &[
                larp_keymap::Patch::ActionSlots {
                    action: "A".into(),
                    primary: Some("F".into()),
                    secondary: None,
                },
                larp_keymap::Patch::ActionSlots {
                    action: "B".into(),
                    primary: None,
                    secondary: None,
                },
            ],
        )
        .unwrap();
        fs::write(
            runtime_dir.join(BINDINGS_FILE_NAME),
            "A = Enter, Space\r\nB = Backspace\r\nX = R\r\n",
        )
        .unwrap();
        assert_eq!(
            mnk_bindings_in(&runtime_dir, &state_dir, Some(OsString::new())),
            Some(state_dir.join(BINDINGS_FILE_NAME))
        );
        let parsed = larp_keymap::parse_keymap(&fs::read_to_string(state_dir.join(BINDINGS_FILE_NAME)).unwrap()).unwrap();
        assert_eq!(parsed.buttons[0], vec![b'F']);
        assert!(parsed.buttons[1].is_empty());
        assert_eq!(parsed.buttons[2], vec![b'R']);

        // User-set LARP_MNK_BINDINGS wins: returns None and never touches state dir.
        let other_state = temp_dir("mnk-user-override");
        assert_eq!(
            mnk_bindings_in(&runtime_dir, &other_state, Some(OsString::from("D:\\mine.ini"))),
            None
        );
        assert!(!other_state.join(BINDINGS_FILE_NAME).exists());
    }

    #[test]
    fn mouse_and_keyboard_layout_next_to_the_runtime_is_sent() {
        let dir = temp_dir("mnk");
        // No layout file: nothing sent.
        assert_eq!(mnk_bindings(&dir, None), None);
        fs::write(dir.join(BINDINGS_FILE_NAME), "A = Enter\n").unwrap();
        assert_eq!(mnk_bindings(&dir, None), Some(dir.join(BINDINGS_FILE_NAME)));
        assert_eq!(mnk_bindings(&dir, Some(OsString::new())), Some(dir.join(BINDINGS_FILE_NAME)));
        // A layout the user named himself wins: the Deck sends nothing over it.
        assert_eq!(mnk_bindings(&dir, Some(OsString::from("D:\\mine.ini"))), None);
    }

    #[test]
    fn the_plan_sends_the_layout_beside_the_runtime() {
        if std::env::var_os("LARP_MNK_BINDINGS").is_some_and(|v| !v.is_empty()) {
            return; // A layout of the user's own: the Deck sends nothing (the test above).
        }
        let dir = temp_dir("plan mnk \u{0644}\u{0639}\u{0628}\u{0629}");
        let runtime_dir = dir.join("runtime");
        let state_dir = dir.join("state");
        fs::create_dir_all(&runtime_dir).unwrap();
        let runtime = runtime_dir.join(RUNTIME_EXE_NAME);
        fs::copy(system32("where.exe"), &runtime).unwrap();
        let s = LaunchSettings { telemetry: true, ..Default::default() };
        let without = build_launch_plan(&runtime, &system32("hostname.exe"), &s, &state_dir).unwrap();
        assert!(without.env.iter().all(|(k, _)| k != "LARP_MNK_BINDINGS"));
        fs::write(runtime_dir.join(BINDINGS_FILE_NAME), "A = Enter\n").unwrap();
        let plan = build_launch_plan(&runtime, &system32("hostname.exe"), &s, &state_dir).unwrap();
        let sent = plan.env.iter().find(|(k, _)| k == "LARP_MNK_BINDINGS").map(|(_, v)| PathBuf::from(v));
        assert_eq!(sent, Some(state_dir.join(BINDINGS_FILE_NAME)));
        assert_eq!(fs::read_to_string(state_dir.join(BINDINGS_FILE_NAME)).unwrap(), "A = Enter\n");
    }

    /// `name` beside `dir`, made with its folders.
    fn touch(dir: &Path, name: &str) {
        let p = dir.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"x").unwrap();
    }

    #[test]
    fn amds_runtime_beside_the_runtime_is_sent_as_larp_fsr_path() {
        let dir = temp_dir("fsr");
        assert_eq!(fsr_path(&dir, None), None);
        touch(&dir, &format!("{FIDELITYFX_DIR_NAME}\\{FIDELITYFX_LOADER}"));
        assert_eq!(fsr_path(&dir, None), Some(dir.join(FIDELITYFX_DIR_NAME)));
        assert_eq!(fsr_path(&dir, Some(OsString::new())), Some(dir.join(FIDELITYFX_DIR_NAME)));
        // A folder the user named himself wins.
        assert_eq!(fsr_path(&dir, Some(OsString::from(r"D:\amd"))), None);
    }

    #[test]
    fn nvidia_files_are_found_where_the_deck_put_them_or_beside_the_runtime() {
        let state = temp_dir("nv-state");
        let runtime = temp_dir("nv-runtime");
        assert_eq!(nvidia_folder(&state, &runtime, None), None);
        // Beside the Runtime: the Runtime looks there itself, so nothing is sent.
        touch(&runtime, &format!("{STREAMLINE_BESIDE_RUNTIME}\\sl.interposer.dll"));
        assert_eq!(
            nvidia_folder(&state, &runtime, None),
            Some(NvidiaFolder { path: runtime.join(STREAMLINE_BESIDE_RUNTIME), send: false })
        );
        // Fetched by the Deck (every file there): sent, and it comes first.
        let fetched = crate::nvidia_files::folder_in(&state);
        for f in crate::nvidia_files::FILES {
            touch(&fetched, f);
        }
        let found = nvidia_folder(&state, &runtime, None).unwrap();
        assert_eq!(found, NvidiaFolder { path: fetched.clone(), send: true });
        assert_eq!(dlss_path(Some(&found), None), Some(fetched.clone()));
        assert_eq!(dlss_path(Some(&found), Some(OsString::from(r"D:\dlss"))), None);
        assert_eq!(dlss_path(None, None), None);
        // The user's own folder wins when it holds the interposer.
        let mine = temp_dir("nv-mine");
        assert_eq!(nvidia_folder(&state, &runtime, Some(mine.as_os_str().to_os_string())), None);
        touch(&mine, "sl.interposer.dll");
        assert_eq!(
            nvidia_folder(&state, &runtime, Some(mine.as_os_str().to_os_string())),
            Some(NvidiaFolder { path: mine.to_path_buf(), send: false })
        );
    }

    #[test]
    fn the_plan_sends_the_vendors_runtimes_and_falls_back_to_fsr_without_nvidias_files() {
        for var in ["LARP_STREAMLINE_DIR", "LARP_FSR_PATH", "LARP_DLSS_PATH"] {
            if std::env::var_os(var).is_some_and(|v| !v.is_empty()) {
                return; // The user's own folders: the Deck sends nothing over them (tests above).
            }
        }
        let dir = temp_dir("plan fg");
        let state = temp_dir("plan fg state");
        let runtime = dir.join(RUNTIME_EXE_NAME);
        fs::copy(system32("where.exe"), &runtime).unwrap();
        let title = system32("hostname.exe");
        let dlss = LaunchSettings {
            telemetry: true,
            upscaler_mode: Some("dlss_sr".into()),
            present_mode: Some("frame_gen_dlss_g".into()),
            ..Default::default()
        };
        let value = |plan: &LaunchPlan, key: &str| plan.env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());

        // Nothing beside the Runtime and nothing fetched: no folders sent, FSR asked for instead,
        // and the warnings say plainly that FSR cannot run either.
        let bare = build_launch_plan(&runtime, &title, &dlss, &state).unwrap();
        assert_eq!(value(&bare, "LARP_FSR_PATH"), None);
        assert_eq!(value(&bare, "LARP_STREAMLINE_DIR"), None);
        assert_eq!(value(&bare, "LARP_UPSCALER").as_deref(), Some("fsr"));
        assert_eq!(value(&bare, "LARP_FRAME_GENERATOR").as_deref(), Some("fsr"));
        assert_eq!(bare.warnings.len(), 2, "{:?}", bare.warnings);
        assert!(bare.warnings[0].contains("the title's own upscaler stays"), "{:?}", bare.warnings);
        assert!(bare.warnings[1].contains("no frames are generated"), "{:?}", bare.warnings);
        assert!(bare.warnings.iter().all(|w| !w.contains("FSR generates the frames")), "{:?}", bare.warnings);

        // AMD's runtime in the zip, NVIDIA's files missing: FSR upscales and FSR generates.
        // (Sending DLSS here would leave the title's own upscaler, and frame generation needs
        // the layer's upscaler on.)
        touch(&dir, &format!("{FIDELITYFX_DIR_NAME}\\{FIDELITYFX_LOADER}"));
        let zip = build_launch_plan(&runtime, &title, &dlss, &state).unwrap();
        assert_eq!(value(&zip, "LARP_UPSCALER").as_deref(), Some("fsr"));
        assert_eq!(value(&zip, "LARP_FRAME_GENERATOR").as_deref(), Some("fsr"));
        assert_eq!(value(&zip, "LARP_DLSS_PATH"), None);
        assert_eq!(zip.warnings, vec![NO_DLSS_MODEL_WARNING.to_string(), NO_NVIDIA_FILES_WARNING.to_string()]);

        // RTX 20 or 30 with FSR frame generation and no NVIDIA files: only the upscaler changes.
        let fsr_gen = LaunchSettings { present_mode: Some("frame_gen_fsr".into()), ..dlss.clone() };
        let older = build_launch_plan(&runtime, &title, &fsr_gen, &state).unwrap();
        assert_eq!(value(&older, "LARP_UPSCALER").as_deref(), Some("fsr"));
        assert_eq!(value(&older, "LARP_FRAME_GENERATOR").as_deref(), Some("fsr"));
        assert_eq!(older.warnings, vec![NO_DLSS_MODEL_WARNING.to_string()]);

        // NVIDIA's DLSS model beside the Runtime (the Runtime's own folder, searched first):
        // DLSS upscales, and only the generator falls back.
        touch(&dir, crate::nvidia_files::DLSS_MODEL);
        let beside = build_launch_plan(&runtime, &title, &dlss, &state).unwrap();
        assert_eq!(value(&beside, "LARP_UPSCALER").as_deref(), Some("dlss"));
        assert_eq!(value(&beside, "LARP_FRAME_GENERATOR").as_deref(), Some("fsr"));
        assert_eq!(beside.warnings, vec![NO_NVIDIA_FILES_WARNING.to_string()]);
        fs::remove_file(dir.join(crate::nvidia_files::DLSS_MODEL)).unwrap();

        // NVIDIA's files fetched: both folders sent, DLSS upscales and generates.
        let fetched = crate::nvidia_files::folder_in(&state);
        for f in crate::nvidia_files::FILES {
            touch(&fetched, f);
        }
        let ready = build_launch_plan(&runtime, &title, &dlss, &state).unwrap();
        let fsr_dir = dir.join(FIDELITYFX_DIR_NAME).to_string_lossy().into_owned();
        assert_eq!(value(&ready, "LARP_FSR_PATH"), Some(fsr_dir));
        let fetched_dir = fetched.to_string_lossy().into_owned();
        assert_eq!(value(&ready, "LARP_STREAMLINE_DIR"), Some(fetched_dir.clone()));
        assert_eq!(value(&ready, "LARP_DLSS_PATH"), Some(fetched_dir));
        assert_eq!(value(&ready, "LARP_UPSCALER").as_deref(), Some("dlss"));
        assert_eq!(value(&ready, "LARP_FRAME_GENERATOR").as_deref(), Some("dlss"));
        assert!(ready.warnings.is_empty(), "{:?}", ready.warnings);

        // FSR upscaling and FSR frame generation never need NVIDIA's files.
        let fsr = LaunchSettings {
            upscaler_mode: Some("fsr".into()),
            present_mode: Some("frame_gen_fsr".into()),
            ..dlss.clone()
        };
        let state2 = temp_dir("plan fg state2");
        let plan = build_launch_plan(&runtime, &title, &fsr, &state2).unwrap();
        assert_eq!(value(&plan, "LARP_UPSCALER").as_deref(), Some("fsr"));
        assert_eq!(value(&plan, "LARP_FRAME_GENERATOR").as_deref(), Some("fsr"));
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    /// The launch's env with these Runtime variables.
    fn env_of(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn the_fsr_fallback_tells_the_truth_about_what_runs() {
        let get = |env: &[(String, String)], key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let none = VendorFiles::default();
        let amd = VendorFiles { fidelityfx: true, ..none };
        let all = VendorFiles { streamline: true, dlss_model: true, fidelityfx: true };

        // Everything there: nothing changes, nothing to say.
        let mut env = env_of(&[("LARP_UPSCALER", "dlss"), ("LARP_FRAME_GENERATOR", "dlss")]);
        assert!(fall_back_to_fsr(&mut env, all).is_empty());
        assert_eq!(get(&env, "LARP_UPSCALER").as_deref(), Some("dlss"));
        assert_eq!(get(&env, "LARP_FRAME_GENERATOR").as_deref(), Some("dlss"));

        // AMD's runtime only: FSR for both, and the warnings say FSR runs.
        let mut env = env_of(&[("LARP_UPSCALER", "dlss"), ("LARP_FRAME_GENERATOR", "dlss")]);
        let said = fall_back_to_fsr(&mut env, amd);
        assert_eq!(said, vec![NO_DLSS_MODEL_WARNING.to_string(), NO_NVIDIA_FILES_WARNING.to_string()]);
        assert_eq!(get(&env, "LARP_UPSCALER").as_deref(), Some("fsr"));
        assert_eq!(get(&env, "LARP_FRAME_GENERATOR").as_deref(), Some("fsr"));

        // Nothing there: FSR is asked for, but no warning claims it runs.
        let mut env = env_of(&[("LARP_UPSCALER", "dlss"), ("LARP_FRAME_GENERATOR", "dlss")]);
        let said = fall_back_to_fsr(&mut env, none);
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said.iter().all(|w| w.contains("FidelityFX") && w.contains("not there")), "{said:?}");
        assert!(said.iter().all(|w| !w.contains("so FSR")), "{said:?}");
        assert!(said[1].contains("no frames are generated"), "{said:?}");

        // NVIDIA's frame generation files without the DLSS model and without AMD's runtime:
        // no layer upscaler runs, so DLSS frame generation cannot either.
        let mut env = env_of(&[("LARP_UPSCALER", "dlss"), ("LARP_FRAME_GENERATOR", "dlss")]);
        let said = fall_back_to_fsr(&mut env, VendorFiles { streamline: true, ..none });
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("frame generation cannot run"), "{said:?}");
        assert_eq!(get(&env, "LARP_FRAME_GENERATOR").as_deref(), Some("dlss"));

        // FSR asked for and AMD's runtime missing: said, nothing changed.
        let mut env = env_of(&[("LARP_UPSCALER", "fsr"), ("LARP_FRAME_GENERATOR", "fsr")]);
        let said = fall_back_to_fsr(&mut env, none);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("FSR upscaling needs AMD's FidelityFX runtime"), "{said:?}");
        assert!(said[0].contains("no frames are generated"), "{said:?}");
        let mut env = env_of(&[("LARP_UPSCALER", "dlss"), ("LARP_FRAME_GENERATOR", "fsr")]);
        let said = fall_back_to_fsr(&mut env, VendorFiles { dlss_model: true, ..none });
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("FSR Frame Generation needs AMD's FidelityFX runtime"), "{said:?}");

        // No upscaler or generator sent: nothing to say.
        let mut env = env_of(&[("LARP_UPSCALER", "off")]);
        assert!(fall_back_to_fsr(&mut env, none).is_empty());
        let mut env: Vec<(String, String)> = Vec::new();
        assert!(fall_back_to_fsr(&mut env, none).is_empty());
    }

    #[test]
    fn output_size_is_the_largest_title_size_that_fits_the_display() {
        assert_eq!(output_size_for(Some((2560, 1440)), None).as_deref(), Some("2560x1440"));
        assert_eq!(output_size_for(Some((3840, 2160)), None).as_deref(), Some("3840x2160"));
        assert_eq!(output_size_for(Some((1920, 1080)), None).as_deref(), Some("1920x1080"));
        // Ultrawide and 16:10 displays take the largest 16:9 size inside them.
        assert_eq!(output_size_for(Some((3440, 1440)), None).as_deref(), Some("2560x1440"));
        assert_eq!(output_size_for(Some((1920, 1200)), None).as_deref(), Some("1920x1080"));
        assert_eq!(output_size_for(Some((1366, 768)), None).as_deref(), Some("1280x720"));
        // Smaller than every size, or not read: the title's own setting decides.
        assert_eq!(output_size_for(Some((1024, 768)), None), None);
        assert_eq!(output_size_for(None, None), None);
        // A size the user set himself wins: the Deck sends nothing over it.
        assert_eq!(output_size_for(Some((2560, 1440)), Some(OsString::from("1920x1080"))), None);
        assert_eq!(
            output_size_for(Some((2560, 1440)), Some(OsString::new())).as_deref(),
            Some("2560x1440")
        );
    }

    #[test]
    fn settings_match_the_cases_shared_with_the_ui() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/launch-env-cases.json")).unwrap();
        let cases = cases["cases"].as_array().unwrap();
        assert!(cases.len() >= 10);
        for c in cases {
            let name = c["name"].as_str().unwrap();
            // The IPC shape: camelCase, with missing values as None.
            let s: LaunchSettings = serde_json::from_value(c["settings"].clone()).unwrap();
            let got = settings_env(&s);
            let want_env: Vec<(String, String)> = serde_json::from_value(c["env"].clone()).unwrap();
            assert_eq!(got.set, want_env, "{name}");
            let mut want_unset: Vec<String> = serde_json::from_value(c["unset"].clone()).unwrap();
            let mut got_unset = got.unset.clone();
            want_unset.sort();
            got_unset.sort();
            assert_eq!(got_unset, want_unset, "{name}");
            let want_warnings: Vec<String> = serde_json::from_value(c["warnings"].clone()).unwrap();
            assert_eq!(got.warnings.len(), want_warnings.len(), "{name}: {:?}", got.warnings);
            for w in &want_warnings {
                let hits = got.warnings.iter().filter(|x| x.contains(w.as_str())).count();
                assert_eq!(hits, 1, "{name}: {w} in {:?}", got.warnings);
            }
        }
    }

    #[test]
    fn each_mapping_gives_the_runtime_its_own_value() {
        let env = |s: LaunchSettings| settings_env(&s).set;
        let base = || LaunchSettings { telemetry: true, ..Default::default() };
        fn has(set: &[(String, String)], k: &str, v: &str) -> bool {
            set.iter().any(|(a, b)| a == k && b == v)
        }

        let fps = env(LaunchSettings { target_fps: Some(120.0), ..base() });
        assert!(has(&fps, "LARP_FRAME_RATE", "120"));

        for (deck, runtime) in [("native", "off"), ("dlss_sr", "dlss"), ("fsr", "fsr")] {
            let set = env(LaunchSettings { upscaler_mode: Some(deck.into()), ..base() });
            assert!(has(&set, "LARP_UPSCALER", runtime), "{deck}");
        }

        for (tier, scale) in [
            ("native_aa", "1.0"),
            ("quality", "0.6667"),
            ("balanced", "0.58"),
            ("performance", "0.5"),
            ("ultra_performance", "0.3333"),
        ] {
            let set = env(LaunchSettings {
                upscaler_mode: Some("dlss_sr".into()),
                upscaler_quality: Some(tier.into()),
                ..base()
            });
            assert!(has(&set, "LARP_UPSCALER_SCALE", scale), "{tier}");
            // Every scale is one the Runtime takes (0.33 to 1).
            let v: f64 = scale.parse().unwrap();
            assert!((0.33..=1.0).contains(&v), "{tier}");
        }

        let fg = env(LaunchSettings {
            upscaler_mode: Some("dlss_sr".into()),
            present_mode: Some("frame_gen_dlss_g".into()),
            ..base()
        });
        assert!(has(&fg, "LARP_FRAME_GENERATION", "2x"));
        assert!(has(&fg, "LARP_FRAME_GENERATOR", "dlss"));
        for mode in ["vsync", "tearing_vrr", "mailbox"] {
            let set = env(LaunchSettings {
                upscaler_mode: Some("dlss_sr".into()),
                present_mode: Some(mode.into()),
                ..base()
            });
            assert!(!set.iter().any(|(k, _)| k.starts_with("LARP_FRAME_GEN")), "{mode}");
        }

        for n in [5.0, 6.0, 8.0] {
            let set = env(LaunchSettings { subrender_workers: Some(n), ..base() });
            assert!(has(&set, "LARP_SUBRENDER_WORKERS", &format!("{n}")), "{n}");
        }

        let dred = env(LaunchSettings { dred_always_on: true, ..base() });
        assert!(has(&dred, "LARP_D3D12_DRED", "1"));

        for mode in ["smart", "full", "on_demand"] {
            let set = env(LaunchSettings { prewarm_mode: Some(mode.into()), ..base() });
            assert!(has(&set, "LARP_PREWARM_MODE", mode), "{mode}");
        }

        for gb in [1.0, 6.0, 32.0] {
            let set = env(LaunchSettings { commit_reserve_gb: Some(gb), ..base() });
            assert!(has(&set, "LARP_COMMIT_RESERVE_GB", &format!("{gb}")), "{gb}");
        }
    }

    #[test]
    fn subrender_workers_warning_documents_async_compute_trade_and_opt_in() {
        let out = settings_env(&LaunchSettings {
            telemetry: true,
            subrender_workers: Some(4.0),
            ..Default::default()
        });
        assert_eq!(
            out.warnings,
            vec![
                "Sub-render workers 4: the Runtime takes 5 (the title's own, async compute on) or 6 to 8 (async compute off); \
                 LARP_SUBRENDER_WORKERS not sent, so the Runtime defaults to maximum recording threads with async compute off \
                 (set LARP_ASYNC_COMPUTE=1 to opt into async compute)."
            ]
        );
    }

    #[test]
    fn xess_and_ray_reconstruction_are_refused_not_sent() {
        for (mode, said) in [("xess", "XeSS"), ("dlss_rr", "Ray Reconstruction")] {
            let out = settings_env(&LaunchSettings {
                telemetry: true,
                upscaler_mode: Some(mode.into()),
                upscaler_quality: Some("quality".into()),
                ..Default::default()
            });
            assert!(!out.set.iter().any(|(k, _)| k.starts_with("LARP_UPSCALER")), "{mode}: {:?}", out.set);
            assert!(out.unset.contains(&"LARP_UPSCALER".to_string()), "{mode}");
            assert_eq!(out.warnings.len(), 1, "{mode}: {:?}", out.warnings);
            assert!(out.warnings[0].contains(said), "{mode}: {:?}", out.warnings);
        }
    }

    #[test]
    fn dred_off_is_unset_even_when_the_deck_inherited_it() {
        let state = temp_dir("dred");
        let runtime = system32("where.exe");
        let title = system32("hostname.exe");
        let set_lines = |dred_always_on: bool| {
            let s = LaunchSettings { telemetry: true, dred_always_on, ..Default::default() };
            let plan = build_launch_plan(&runtime, &title, &s, &state).unwrap();
            let mut cmd = Command::new(system32("cmd.exe"));
            cmd.args(["/d", "/c", "set", "LARP_"]);
            // Stand-ins for values the Deck's own environment carries: DRED is on for any
            // value, even 0, so it must be removed, not set to something.
            cmd.env("LARP_D3D12_DRED", "0").env("LARP_UPSCALER", "xess");
            apply_env(&mut cmd, &plan);
            let out = cmd.output().unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let off = set_lines(false);
        assert!(!off.contains("LARP_D3D12_DRED"), "{off}");
        assert!(!off.contains("LARP_UPSCALER"), "{off}");
        let on = set_lines(true);
        assert!(on.lines().any(|l| l.trim() == "LARP_D3D12_DRED=1"), "{on}");
        assert!(!on.contains("LARP_UPSCALER"), "{on}");
    }

    #[test]
    fn launch_settings_arrive_in_the_ui_shape() {
        let s: LaunchSettings = serde_json::from_value(serde_json::json!({
            "telemetry": true,
            "pipelineWorkers": 8,
            "targetFps": 60,
            "upscalerMode": "fsr",
            "upscalerQuality": "balanced",
            "presentMode": "vsync",
            "subrenderWorkers": 6,
            "dredAlwaysOn": true,
            "prewarmMode": "smart",
            "commitReserveGb": 6
        }))
        .unwrap();
        assert_eq!(s.pipeline_workers, Some(8.0));
        assert_eq!(s.upscaler_quality.as_deref(), Some("balanced"));
        assert!(s.dred_always_on);
        assert_eq!(s.prewarm_mode.as_deref(), Some("smart"));
        assert_eq!(s.commit_reserve_gb, Some(6.0));
        let bare: LaunchSettings = serde_json::from_value(serde_json::json!({ "telemetry": false })).unwrap();
        assert_eq!(bare, LaunchSettings::default());
        // The overlay choice in the shape contracts/overlay.ts sends.
        let o: LaunchSettings = serde_json::from_value(serde_json::json!({
            "telemetry": true,
            "overlay": { "level": "custom", "items": ["fps", "vram"], "position": "bottom-left", "scale": "150" }
        }))
        .unwrap();
        let overlay = o.overlay.unwrap();
        assert_eq!(overlay.level.as_deref(), Some("custom"));
        assert_eq!(overlay.items, vec!["fps".to_string(), "vram".to_string()]);
        assert_eq!(overlay.position.as_deref(), Some("bottom-left"));
        assert_eq!(overlay.scale.as_deref(), Some("150"));
    }

    #[test]
    fn phase1_settings_and_overlay_keys_round_trip_and_respect_rules() {
        let s: LaunchSettings = serde_json::from_value(serde_json::json!({
            "telemetry": true,
            "upscalerMode": "dlss_sr",
            "upscalerQuality": "ultra_performance",
            "presentMode": "frame_gen_dlss_g",
            "frameGenMultiplier": "4x",
            "windowMode": "windowed",
            "resolution": "2560x1440",
            "edgeDpiAware": "on",
            "edgeScaling": "none",
            "reflex": "boost",
            "sharpening": "0.4",
            "anisotropy": "16",
            "samplerMipBias": "-1.0",
            "textureDetail": "1",
            "dlssPreset": "K",
            "aliasShare": "1",
            "pipelineCacheCapGb": 32,
            "dstorageCacheGb": "8",
            "cores": "fast-shared",
            "asyncSubmit": true,
            "bindCache": true,
            "lockfreeViews": true,
            "frameTimeline": true,
            "perfOverlay": true,
            "stallSeconds": 45,
            "overlayKeys": "rctrl+home,f6"
        }))
        .unwrap();
        let out = settings_env(&s);
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        for pair in [
            ("LARP_UPSCALER_SCALE", "0.3333"),
            ("LARP_FRAME_GENERATION", "4x"),
            ("LARP_FRAME_GENERATOR", "dlss"),
            ("LARP_BORDERLESS", "windowed"),
            ("LARP_RESOLUTION", "2560x1440"),
            ("LARP_EDGE_DPI_AWARE", "on"),
            ("LARP_EDGE_SCALING", "none"),
            ("LARP_REFLEX", "boost"),
            ("LARP_SHARPENING", "0.4"),
            ("LARP_ANISOTROPY", "16"),
            ("LARP_SAMPLER_MIP_BIAS", "-1.0"),
            ("LARP_TEXTURE_DETAIL", "1"),
            ("LARP_DLSS_PRESET", "K"),
            ("LARP_ALIAS_SHARE", "1"),
            ("LARP_PIPELINE_CACHE_CAP_GB", "32"),
            ("LARP_DSTORAGE_CACHE_GB", "8"),
            ("LARP_CORES", "fast-shared"),
            ("LARP_ASYNC_SUBMIT", "1"),
            ("LARP_BIND_CACHE", "1"),
            ("LARP_LOCKFREE_VIEWS", "1"),
            ("LARP_FRAME_TIMELINE", "1"),
            ("LARP_PERF_OVERLAY", "1"),
            ("LARP_STALL_S", "45"),
        ] {
            assert!(
                out.set.contains(&(pair.0.to_string(), pair.1.to_string())),
                "missing {pair:?} in {:?}",
                out.set
            );
        }

        // FSR fallback clamps 3x/4x DLSS FG down to 2x.
        let mut fallback_env = env_of(&[
            ("LARP_UPSCALER", "dlss"),
            ("LARP_FRAME_GENERATION", "4x"),
            ("LARP_FRAME_GENERATOR", "dlss"),
        ]);
        let _ = fall_back_to_fsr(&mut fallback_env, VendorFiles { fidelityfx: true, ..VendorFiles::default() });
        assert!(fallback_env.contains(&("LARP_FRAME_GENERATOR".into(), "fsr".into())));
        assert!(fallback_env.contains(&("LARP_FRAME_GENERATION".into(), "2x".into())));

        // Explicit LARP_RESOLUTION skips LARP_RESOLUTION_MAX in build_launch_plan.
        let state = temp_dir("explicit-res");
        let plan = build_launch_plan(
            &system32("where.exe"),
            &system32("hostname.exe"),
            &LaunchSettings { telemetry: true, resolution: Some("1920x1080".into()), ..Default::default() },
            &state,
        )
        .unwrap();
        assert!(plan.env.contains(&("LARP_RESOLUTION".into(), "1920x1080".into())));
        assert!(plan.env.iter().all(|(k, _)| k != "LARP_RESOLUTION_MAX"));

        // Overlay keys: empty -> nothing; valid -> sent unless PC env already sets it; invalid -> warning.
        assert!(overlay_keys_env(None, |_| None).set.is_empty());
        assert!(overlay_keys_env(Some("  "), |_| None).set.is_empty());
        let ok = overlay_keys_env(Some("rctrl+home,f6"), |_| None);
        assert_eq!(ok.set, vec![("LARP_OVERLAY_KEYS".into(), "rctrl+home,f6".into())]);
        assert!(ok.warnings.is_empty());
        let user_wins = overlay_keys_env(Some("rctrl+home,f6"), |_| Some(OsString::from("f5,f6")));
        assert!(user_wins.set.is_empty());
        assert_eq!(user_wins.warnings.len(), 1);
        let reserved = overlay_keys_env(Some("rshift+f10,rshift+f11"), |_| None);
        assert!(reserved.set.is_empty());
        assert_eq!(reserved.warnings.len(), 1);
        let sideless = overlay_keys_env(Some("shift+f12,rshift+f11"), |_| None);
        assert!(sideless.set.is_empty());
        assert_eq!(sideless.warnings.len(), 1);

        // Legacy "split" CPU core placement falls back cleanly to "fast" with zero warnings.
        let legacy_split = settings_env(&LaunchSettings {
            telemetry: true,
            cores: Some("split".into()),
            ..Default::default()
        });
        assert!(legacy_split.warnings.is_empty(), "{:?}", legacy_split.warnings);
        assert!(legacy_split.set.contains(&("LARP_CORES".into(), "fast".into())));
    }

    #[test]
    fn overlay_keys_match_the_cases_shared_with_the_ui() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/launch-env-cases.json")).unwrap();
        let cases = fixture["overlayKeysCases"].as_array().unwrap();
        assert!(cases.len() >= 10);
        for c in cases {
            let name = c["name"].as_str().unwrap();
            let raw = c["overlayKeys"].as_str().unwrap();
            let valid = c["valid"].as_bool().unwrap();
            let user_set = c["userSet"].as_str().map(OsString::from);
            assert_eq!(
                validate_overlay_keys(raw).is_ok(),
                valid,
                "{name}: validate_overlay_keys({raw:?}) -> {:?}",
                validate_overlay_keys(raw)
            );
            let out = overlay_keys_env(Some(raw), |k| {
                if k == "LARP_OVERLAY_KEYS" {
                    user_set.clone()
                } else {
                    None
                }
            });
            let want_env: Vec<(String, String)> = serde_json::from_value(c["env"].clone()).unwrap();
            assert_eq!(out.set, want_env, "{name}");
            let want_warnings: Vec<String> = serde_json::from_value(c["warnings"].clone()).unwrap();
            assert_eq!(out.warnings.len(), want_warnings.len(), "{name}: {:?}", out.warnings);
            for w in &want_warnings {
                let hits = out.warnings.iter().filter(|x| x.contains(w.as_str())).count();
                assert_eq!(hits, 1, "{name}: {w} in {:?}", out.warnings);
            }
        }
    }

    #[test]
    fn auto_resolution_preserves_user_env_and_caps_when_unset() {
        let state = temp_dir("auto-res");
        let runtime = system32("where.exe");
        let title = system32("hostname.exe");

        // Deck resolution Auto (both None and Some("auto")) must NEVER put LARP_RESOLUTION into env_remove.
        for auto_res in [None, Some("auto".to_string())] {
            let s = LaunchSettings { telemetry: true, resolution: auto_res.clone(), ..Default::default() };
            let plan = build_launch_plan(&runtime, &title, &s, &state).unwrap();
            assert!(
                !plan.env_remove.iter().any(|k| k == "LARP_RESOLUTION"),
                "Auto resolution ({auto_res:?}) must not remove user LARP_RESOLUTION: {:?}",
                plan.env_remove
            );

            // Real child env check: inherited PC LARP_RESOLUTION=1920x1080 survives apply_env on Auto.
            let mut cmd = Command::new(system32("cmd.exe"));
            cmd.args(["/d", "/c", "set", "LARP_"]);
            cmd.env("LARP_RESOLUTION", "1920x1080");
            apply_env(&mut cmd, &plan);
            let out = String::from_utf8_lossy(&cmd.output().unwrap().stdout).into_owned();
            assert!(
                out.lines().any(|l| l.trim() == "LARP_RESOLUTION=1920x1080"),
                "Auto resolution ({auto_res:?}) deleted user's inherited LARP_RESOLUTION: {out}"
            );
        }

        // When PC env has LARP_RESOLUTION=1920x1080 and Deck is Auto -> LARP_RESOLUTION_MAX is NOT set.
        assert_eq!(
            plan_resolution_cap(false, Some((2560, 1440)), Some(OsString::from("1920x1080")), None),
            None
        );
        // When PC env has NO LARP_RESOLUTION and Deck is Auto -> LARP_RESOLUTION_MAX IS set to display fit.
        assert_eq!(
            plan_resolution_cap(false, Some((2560, 1440)), None, None).as_deref(),
            Some("2560x1440")
        );
        // When Deck picked an explicit resolution -> LARP_RESOLUTION overrides inherited PC env and skips LARP_RESOLUTION_MAX.
        assert_eq!(
            plan_resolution_cap(true, Some((2560, 1440)), None, None),
            None
        );
        let explicit = build_launch_plan(
            &runtime,
            &title,
            &LaunchSettings { telemetry: true, resolution: Some("2560x1440".into()), ..Default::default() },
            &state,
        )
        .unwrap();
        assert!(explicit.env.contains(&("LARP_RESOLUTION".into(), "2560x1440".into())));
        assert!(explicit.env.iter().all(|(k, _)| k != "LARP_RESOLUTION_MAX"));
        let mut cmd = Command::new(system32("cmd.exe"));
        cmd.args(["/d", "/c", "set", "LARP_"]);
        cmd.env("LARP_RESOLUTION", "1920x1080");
        apply_env(&mut cmd, &explicit);
        let out = String::from_utf8_lossy(&cmd.output().unwrap().stdout).into_owned();
        assert!(
            out.lines().any(|l| l.trim() == "LARP_RESOLUTION=2560x1440"),
            "Explicit Deck resolution must override inherited LARP_RESOLUTION: {out}"
        );
    }

    #[test]
    fn overlay_matches_the_cases_shared_with_the_ui() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/overlay-env-cases.json")).unwrap();
        let cases = cases["cases"].as_array().unwrap();
        assert!(cases.len() >= 10);
        for c in cases {
            let name = c["name"].as_str().unwrap();
            let choice: Option<OverlayChoice> = serde_json::from_value(c["overlay"].clone()).unwrap();
            let user = c["userSet"].as_object().unwrap().clone();
            let out = overlay_env(choice.as_ref(), |k| user.get(k).and_then(|v| v.as_str()).map(OsString::from));
            let want_env: Vec<(String, String)> = serde_json::from_value(c["env"].clone()).unwrap();
            assert_eq!(out.set, want_env, "{name}");
            let want_warnings: Vec<String> = serde_json::from_value(c["warnings"].clone()).unwrap();
            assert_eq!(out.warnings.len(), want_warnings.len(), "{name}: {:?}", out.warnings);
            for w in &want_warnings {
                let hits = out.warnings.iter().filter(|x| x.contains(w.as_str())).count();
                assert_eq!(hits, 1, "{name}: {w} in {:?}", out.warnings);
            }
        }
    }

    #[test]
    fn the_plan_carries_the_overlay_lines() {
        let own = |k: &str| std::env::var(k).is_ok_and(|v| !v.trim().is_empty());
        if own("LARP_OVERLAY") || own("LARP_OVERLAY_POS") || own("LARP_OVERLAY_SCALE") {
            return; // The user's own values win: the Deck sends nothing over them (the cases above).
        }
        let state = temp_dir("plan overlay");
        let runtime = system32("where.exe");
        let title = system32("hostname.exe");
        let overlay_vars = |plan: &LaunchPlan| -> Vec<(String, String)> {
            plan.env.iter().filter(|(k, _)| k.starts_with("LARP_OVERLAY")).cloned().collect()
        };
        let detailed = LaunchSettings {
            telemetry: true,
            overlay: Some(OverlayChoice {
                level: Some("detailed".into()),
                items: vec![],
                position: Some("top-right".into()),
                scale: Some("auto".into()),
            }),
            ..Default::default()
        };
        let plan = build_launch_plan(&runtime, &title, &detailed, &state).unwrap();
        assert_eq!(
            overlay_vars(&plan),
            vec![
                ("LARP_OVERLAY".to_string(), "detailed".to_string()),
                ("LARP_OVERLAY_POS".to_string(), "top-right".to_string())
            ]
        );
        // Overlay variables are the Runtime's to default: never removed from the child's environment.
        assert!(plan.env_remove.iter().all(|k| !k.starts_with("LARP_OVERLAY")));
        // The Runtime's defaults, or no choice at all, send nothing.
        let defaults = LaunchSettings {
            telemetry: true,
            overlay: Some(OverlayChoice {
                level: Some("fps".into()),
                items: vec!["fps".into()],
                position: Some("top-left".into()),
                scale: Some("auto".into()),
            }),
            ..Default::default()
        };
        assert!(overlay_vars(&build_launch_plan(&runtime, &title, &defaults, &state).unwrap()).is_empty());
        let none = LaunchSettings { telemetry: true, ..Default::default() };
        assert!(overlay_vars(&build_launch_plan(&runtime, &title, &none, &state).unwrap()).is_empty());
    }

    #[test]
    fn launch_outcome_is_the_status_plus_warnings_and_sent_env() {
        let out = LaunchOutcome {
            status: Launcher::default().status(),
            warnings: vec!["XeSS has no Runtime support yet".into()],
            sent_env: vec![("NOHITCH_TELEMETRY".into(), "1".into())],
        };
        let v = serde_json::to_value(&out).unwrap();
        assert_eq!(v["running"], serde_json::Value::Bool(false));
        assert_eq!(v["pid"], serde_json::Value::Null);
        assert_eq!(v["warnings"][0], "XeSS has no Runtime support yet");
        assert_eq!(v["sent_env"][0][0], "NOHITCH_TELEMETRY");
        assert_eq!(v["sent_env"][0][1], "1");
    }

    #[test]
    fn a_failing_runtime_reports_its_real_exit_code_and_output() {
        let state = temp_dir("fail");
        // where.exe rejects `run <path> --execute` with exit code 2 and an error line:
        // a stand-in Runtime that fails the way a real one can.
        let plan = build_launch_plan(
            &system32("where.exe"),
            &system32("hostname.exe"),
            &LaunchSettings { telemetry: true, ..Default::default() },
            &state,
        )
        .unwrap();
        let l = Launcher::default();
        let started = l.start(&plan).unwrap();
        assert!(started.pid.is_some());
        let done = wait_exit(&l);
        assert!(!done.running);
        assert_eq!(done.exit_code, Some(2));
        assert!(done.log_tail.iter().any(|line| line.contains("ERROR")), "{:?}", done.log_tail);
    }

    #[test]
    fn only_one_runtime_at_a_time_and_stop_ends_it() {
        let state = temp_dir("busy");
        let plan = LaunchPlan {
            program: system32("PING.EXE"),
            args: vec!["-n".into(), "30".into(), "127.0.0.1".into()],
            env: vec![],
            env_remove: vec![],
            warnings: vec![],
            cwd: state.to_path_buf(),
            log_path: state.join(LAUNCH_LOG_NAME),
        };
        let l = Launcher::default();
        let first = l.start(&plan).unwrap();
        assert!(first.running);
        let err = l.start(&plan).unwrap_err();
        assert!(err.contains("already running"), "{err}");
        let stopped = l.stop();
        assert!(!stopped.running);
        assert_eq!(stopped.pid, first.pid);
        // After it ended, a new start is allowed.
        let again = l.start(&plan).unwrap();
        assert!(again.running);
        l.stop();
    }

    /// ADR 0007: the Deck's live button test closes every pad before the Runtime spawns.
    /// The hook runs before `spawn`: a spawn that fails has still run it.
    #[test]
    fn the_pre_spawn_hook_runs_before_the_runtime_is_spawned() {
        let state = temp_dir("hook");
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = calls.clone();
        let l = Launcher::default().with_before_spawn(move || {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let plan = LaunchPlan {
            program: state.join("no-such-runtime.exe"),
            args: vec![],
            env: vec![],
            env_remove: vec![],
            warnings: vec![],
            cwd: state.to_path_buf(),
            log_path: state.join(LAUNCH_LOG_NAME),
        };
        let err = l.start(&plan).unwrap_err();
        assert!(err.contains("Could not start the Runtime"), "{err}");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "the hook did not run before spawn");

        // A real start runs it once more, and only once.
        let ping = LaunchPlan {
            program: system32("PING.EXE"),
            args: vec!["-n".into(), "30".into(), "127.0.0.1".into()],
            ..plan
        };
        assert!(l.start(&ping).unwrap().running);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        // A refused start (already running) spawns nothing and needs no close.
        assert!(l.start(&ping).is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        l.stop();
    }

    /// The input test asks "is a Runtime running?" from any thread, also while a launch holds
    /// the launcher (and waits in the pre-spawn hook for the pads to close): it must never
    /// block there, and a busy launcher counts as running.
    #[test]
    fn try_running_never_blocks_and_a_busy_launcher_is_unknown() {
        let state = temp_dir("try");
        let l = Launcher::default();
        assert_eq!(l.try_running(), Some(false));
        {
            let _launching = l.inner.lock().unwrap();
            assert_eq!(l.try_running(), None);
        }
        let plan = LaunchPlan {
            program: system32("PING.EXE"),
            args: vec!["-n".into(), "30".into(), "127.0.0.1".into()],
            env: vec![],
            env_remove: vec![],
            warnings: vec![],
            cwd: state.to_path_buf(),
            log_path: state.join(LAUNCH_LOG_NAME),
        };
        l.start(&plan).unwrap();
        assert_eq!(l.try_running(), Some(true));
        l.stop();
        assert_eq!(l.try_running(), Some(false));
    }

    /// Every process on the machine, read with a Toolhelp snapshot (independent of the
    /// launcher's own tracking).
    #[cfg(windows)]
    mod procs {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        };

        pub struct Proc {
            pub pid: u32,
            pub parent: u32,
            pub exe: String,
        }

        pub fn snapshot() -> Vec<Proc> {
            let mut out = Vec::new();
            // SAFETY: plain Toolhelp calls on a snapshot handle we own and close.
            unsafe {
                let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
                if snap == INVALID_HANDLE_VALUE {
                    return out;
                }
                let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
                let mut ok = Process32FirstW(snap, &mut e);
                while ok != 0 {
                    let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                    out.push(Proc {
                        pid: e.th32ProcessID,
                        parent: e.th32ParentProcessID,
                        exe: String::from_utf16_lossy(&e.szExeFile[..len]).to_ascii_lowercase(),
                    });
                    ok = Process32NextW(snap, &mut e);
                }
                CloseHandle(snap);
            }
            out
        }

        pub fn alive(pid: u32, exe: &str) -> bool {
            snapshot().iter().any(|p| p.pid == pid && p.exe == exe)
        }

        /// Kills every `exe` whose parent is one of `parents` when dropped, so a failing
        /// test never leaves a stray process behind.
        pub struct Reaper {
            pub parents: Vec<u32>,
            pub exe: &'static str,
        }

        impl Drop for Reaper {
            fn drop(&mut self) {
                for p in snapshot() {
                    if p.exe == self.exe && self.parents.contains(&p.parent) {
                        let _ = std::process::Command::new(super::system32("taskkill.exe"))
                            .args(["/F", "/PID", &p.pid.to_string()])
                            .output();
                    }
                }
            }
        }
    }

    /// Polls `f` until it returns `Some` or `secs` pass.
    #[cfg(windows)]
    fn poll<T>(secs: u64, mut f: impl FnMut() -> Option<T>) -> Option<T> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(v) = f() {
                return Some(v);
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_runtime_that_relaunches_itself_stays_tracked_and_stop_ends_the_whole_tree() {
        let state = temp_dir("relaunch");
        // Stand-in for a Runtime that relaunches itself (XLaunchNewGame): the tracked
        // child starts a successor process and exits at once.
        let plan = LaunchPlan {
            program: system32("cmd.exe"),
            args: ["/c", "start", "", "/b", "ping", "-n", "30", "127.0.0.1"].map(OsString::from).to_vec(),
            env: vec![],
            env_remove: vec![],
            warnings: vec![],
            cwd: state.to_path_buf(),
            log_path: state.join(LAUNCH_LOG_NAME),
        };
        let l = Launcher::default();
        let first = l.start(&plan).unwrap();
        let child = first.pid.unwrap();
        let mut reaper = procs::Reaper { parents: vec![child], exe: "ping.exe" };

        let successor = poll(10, || {
            procs::snapshot().into_iter().find(|p| p.parent == child && p.exe == "ping.exe").map(|p| p.pid)
        })
        .expect("the stand-in never started its successor");
        assert!(poll(10, || (!procs::alive(child, "cmd.exe")).then_some(())).is_some(), "tracked child never exited");
        assert!(procs::alive(successor, "ping.exe"));

        // (a) While the successor lives, the Runtime is still running.
        let s = l.status();
        assert!(s.running, "status lost the relaunched Runtime: {s:?}");
        assert_eq!(s.pid, first.pid);

        // (b) A second start is refused while the successor lives.
        match l.start(&plan) {
            Ok(second) => {
                reaper.parents.extend(second.pid);
                l.stop();
                panic!("a second Runtime was started while the first one's successor was alive");
            }
            Err(err) => assert!(err.contains("already running"), "{err}"),
        }

        // (c) Stop ends the whole tree, successor included.
        let stopped = l.stop();
        assert!(!stopped.running, "{stopped:?}");
        assert_eq!(stopped.pid, first.pid);
        assert!(
            poll(5, || (!procs::alive(successor, "ping.exe")).then_some(())).is_some(),
            "the successor survived Stop"
        );
        assert!(!l.status().running);
    }

    /// Closing the Deck (dropping the Launcher and its job handle) leaves a running Runtime
    /// alone; only Stop ends it.
    #[cfg(windows)]
    #[test]
    fn closing_the_deck_leaves_the_runtime_running() {
        let state = temp_dir("deck-close");
        let plan = LaunchPlan {
            program: system32("PING.EXE"),
            args: ["-n", "30", "127.0.0.1"].map(OsString::from).to_vec(),
            env: vec![],
            env_remove: vec![],
            warnings: vec![],
            cwd: state.to_path_buf(),
            log_path: state.join(LAUNCH_LOG_NAME),
        };
        let l = Launcher::default();
        let pid = l.start(&plan).unwrap().pid.unwrap();
        assert!(procs::alive(pid, "ping.exe"));
        drop(l);
        std::thread::sleep(Duration::from_millis(500));
        let still_alive = procs::alive(pid, "ping.exe");
        let _ = std::process::Command::new(system32("taskkill.exe"))
            .args(["/F", "/PID", &pid.to_string()])
            .output();
        assert!(still_alive, "closing the Deck ended the running Runtime");
    }

    /// A uniquely named copy of PING.EXE in `dir`, standing in for nohitch-runtime.exe
    /// (a path scan must never match some other program's ping).
    #[cfg(windows)]
    fn stand_in_runtime(dir: &Path, name: &str) -> PathBuf {
        let exe = dir.join(name);
        fs::copy(system32("PING.EXE"), &exe).unwrap();
        exe
    }

    #[cfg(windows)]
    fn ping_plan(exe: &Path, state: &Path) -> LaunchPlan {
        LaunchPlan {
            program: exe.to_path_buf(),
            args: ["-n", "60", "127.0.0.1"].map(OsString::from).to_vec(),
            env: vec![],
            env_remove: vec![],
            warnings: vec![],
            cwd: state.to_path_buf(),
            log_path: state.join(LAUNCH_LOG_NAME),
        }
    }

    /// The Deck is closed while the Runtime runs, then opened again (a new Launcher, as a
    /// new Deck process has). The reopened Deck must see the Runtime, refuse a second
    /// launch, and Stop must end it.
    #[cfg(windows)]
    #[test]
    fn a_reopened_deck_finds_the_running_runtime_and_can_stop_it() {
        let state = temp_dir("reopen");
        let name = format!("nohitch-reattach-{}.exe", std::process::id());
        let exe = stand_in_runtime(&state, &name);
        let plan = ping_plan(&exe, &state);
        let log = state.join(LAUNCH_LOG_NAME);

        let first_deck = Launcher::with_runtime(exe.clone(), log.clone());
        let pid = first_deck.start(&plan).unwrap().pid.unwrap();
        let _reaper = procs::Reaper { parents: vec![std::process::id()], exe: Box::leak(name.to_ascii_lowercase().into_boxed_str()) };
        drop(first_deck); // the Deck is closed
        std::thread::sleep(Duration::from_millis(300));
        assert!(procs::alive(pid, &name.to_ascii_lowercase()), "the Runtime should outlive the Deck");

        let reopened = Launcher::with_runtime(exe.clone(), log.clone());
        let status = reopened.status();
        let second = reopened.start(&plan);
        let stopped = reopened.stop();
        let gone = poll(5, || (!procs::alive(pid, &name.to_ascii_lowercase())).then_some(())).is_some();

        assert!(status.running, "the reopened Deck says the running Runtime is not running");
        assert_eq!(status.pid, Some(pid));
        assert!(second.is_err(), "a second Runtime was started beside the first");
        assert!(!stopped.running);
        assert!(gone, "Stop in the reopened Deck left the Runtime running");
    }

    /// The Runtime installed on a network share (here this PC's own drive share, by its UNC
    /// name): a reopened Deck must still find it, and Stop must end it. Skipped where the
    /// default drive share is not available.
    #[cfg(windows)]
    #[test]
    fn a_runtime_on_a_network_path_is_found_after_reopen() {
        let state = temp_dir("unc");
        let name = format!("nohitch-unc-{}.exe", std::process::id());
        let local = stand_in_runtime(&state, &name);
        let text = local.to_string_lossy().replace('/', "\\");
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text).to_string();
        let (drive, rest) = text.split_at(1);
        let exe = PathBuf::from(format!(r"\\localhost\{drive}${}", &rest[1..]));
        if !exe.is_file() {
            // No path in the message: it is built from the temp folder, which names the user.
            eprintln!("skipped: the default drive share is not reachable");
            return;
        }
        let plan = ping_plan(&exe, &state);
        let log = state.join(LAUNCH_LOG_NAME);

        let first_deck = Launcher::with_runtime(exe.clone(), log.clone());
        let pid = first_deck.start(&plan).unwrap().pid.unwrap();
        let _reaper = procs::Reaper { parents: vec![std::process::id()], exe: Box::leak(name.to_ascii_lowercase().into_boxed_str()) };
        drop(first_deck);
        std::thread::sleep(Duration::from_millis(300));

        let reopened = Launcher::with_runtime(exe.clone(), log.clone());
        let status = reopened.status();
        let stopped = reopened.stop();
        let gone = poll(5, || (!procs::alive(pid, &name.to_ascii_lowercase())).then_some(())).is_some();

        assert!(status.running, "the reopened Deck does not see a Runtime on a network path");
        assert!(!stopped.running);
        assert!(gone, "Stop left the Runtime on a network path running");
    }

    /// A program with the Runtime's file name but in another folder is not the Runtime:
    /// it is never adopted, so Stop can never end it.
    #[cfg(windows)]
    #[test]
    fn a_same_named_program_elsewhere_is_left_alone() {
        let ours = temp_dir("ours");
        let theirs = temp_dir("theirs");
        let name = format!("nohitch-namesake-{}.exe", std::process::id());
        let our_exe = stand_in_runtime(&ours, &name);
        let their_exe = stand_in_runtime(&theirs, &name);
        let mut stranger = Command::new(&their_exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();

        let deck = Launcher::with_runtime(our_exe, ours.join(LAUNCH_LOG_NAME));
        let status = deck.status();
        deck.stop();
        let stranger_alive = stranger.try_wait().unwrap().is_none();
        let _ = stranger.kill();
        let _ = stranger.wait();

        assert!(!status.running, "a program in another folder was taken for the Runtime");
        assert!(stranger_alive, "Stop ended a program that is not the Runtime");
    }

    /// A helper process running the exact same Runtime binary (such as `nohitch-runtime prewarm`)
    /// whose PID is excluded must never be adopted as the running game or killed by Stop.
    #[cfg(windows)]
    #[test]
    fn excluded_pids_are_never_adopted_or_stopped() {
        let state = temp_dir("excluded");
        let name = format!("nohitch-prewarm-excl-{}.exe", std::process::id());
        let exe = stand_in_runtime(&state, &name);
        let mut helper = Command::new(&exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = helper.id();

        let deck = Launcher::with_runtime(exe, state.join(LAUNCH_LOG_NAME));
        let excluded_status = deck.status_excluding(|| vec![pid]);
        deck.stop_excluding(|| vec![pid]);
        let alive_after_excluded = helper.try_wait().unwrap().is_none();

        let adopted_status = deck.status();
        deck.stop();
        let _ = helper.kill();
        let _ = helper.wait();

        assert!(!excluded_status.running, "an excluded prewarm PID was adopted as the running game");
        assert!(alive_after_excluded, "stop_excluding killed an excluded prewarm PID");
        assert!(adopted_status.running, "an unexcluded Runtime process should still be adopted");
        assert_eq!(adopted_status.pid, Some(pid));
    }

    #[test]
    fn log_tail_strips_terminal_colour_codes() {
        let state = temp_dir("ansi");
        let log = state.join(LAUNCH_LOG_NAME);
        fs::write(
            &log,
            "\x1b[2m2026-12-11T09:47:01Z\x1b[0m \x1b[33m WARN\x1b[0m hook: none\nError: no table for this build\n",
        )
        .unwrap();
        assert_eq!(
            read_log_tail(&log),
            vec!["2026-12-11T09:47:01Z  WARN hook: none".to_string(), "Error: no table for this build".to_string()]
        );
    }

    #[test]
    fn status_before_any_launch_is_empty() {
        let s = Launcher::default().status();
        assert!(!s.running);
        assert_eq!(s.pid, None);
        assert!(s.log_tail.is_empty());
    }

    #[test]
    fn filetime_to_system_time_roundtrip() {
        let now = SystemTime::now();
        let (low, high) = system_time_to_filetime(now).expect("now converts to FILETIME");
        let back = filetime_to_system_time(low, high).expect("FILETIME converts back to SystemTime");
        let diff = now.duration_since(back).or_else(|_| back.duration_since(now)).unwrap();
        assert!(
            diff < Duration::from_secs(1),
            "FILETIME roundtrip drift too large: {diff:?}"
        );
        // Zero FILETIME (year 1601) is before Unix epoch and must return None rather than underflow.
        assert_eq!(filetime_to_system_time(0, 0), None);
    }

    #[cfg(windows)]
    #[test]
    fn launcher_active_pid_returns_none_after_child_exits() {
        let state = temp_dir("active-pid-exit");
        let quick_plan = LaunchPlan {
            program: system32("cmd.exe"),
            args: ["/c", "exit", "0"].map(OsString::from).to_vec(),
            env: vec![],
            env_remove: vec![],
            warnings: vec![],
            cwd: state.to_path_buf(),
            log_path: state.join(LAUNCH_LOG_NAME),
        };
        let l = Launcher::default();
        let started = l.start(&quick_plan).unwrap();
        let child_pid = started.pid.unwrap();
        assert!(
            poll(10, || (!procs::alive(child_pid, "cmd.exe")).then_some(())).is_some(),
            "cmd.exe child never exited"
        );
        // Do NOT call status() first: active_pid() / active_process() must reap via try_wait() itself.
        assert_eq!(l.active_pid(), None);
        assert_eq!(l.active_process(), None);

        // Also reproduce Round 3 launcher.rs:824 bug: original child exits after starting a successor
        // inside the job object. active_pid() MUST NEVER return the dead original child PID!
        let relaunch_plan = LaunchPlan {
            program: system32("cmd.exe"),
            args: ["/c", "start", "", "/b", "ping", "-n", "30", "127.0.0.1"]
                .map(OsString::from)
                .to_vec(),
            env: vec![],
            env_remove: vec![],
            warnings: vec![],
            cwd: state.to_path_buf(),
            log_path: state.join(LAUNCH_LOG_NAME),
        };
        let l2 = Launcher::default();
        let first = l2.start(&relaunch_plan).unwrap();
        let dead_parent = first.pid.unwrap();
        let _reaper = procs::Reaper { parents: vec![dead_parent], exe: "ping.exe" };
        let successor = poll(10, || {
            procs::snapshot()
                .into_iter()
                .find(|p| p.parent == dead_parent && p.exe == "ping.exe")
                .map(|p| p.pid)
        })
        .expect("successor never started");
        assert!(
            poll(10, || (!procs::alive(dead_parent, "cmd.exe")).then_some(())).is_some(),
            "parent cmd.exe never exited"
        );
        assert!(procs::alive(successor, "ping.exe"));

        let reported_pid = l2.active_pid();
        let reported_proc = l2.active_process();
        l2.stop();
        assert_ne!(
            reported_pid,
            Some(dead_parent),
            "active_pid() must NEVER return an exited child's PID"
        );
        assert_ne!(
            reported_proc.map(|p| p.pid),
            Some(dead_parent),
            "active_process() must NEVER return an exited child's PID"
        );
    }
}
