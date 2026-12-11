//! NoHitch Control Deck — Tauri v2 Desktop Backend (`app/src-tauri/src/lib.rs`).
//!
//! Responsibilities:
//! - Integrates native Windows DXGI/D3D12 hardware probing (`mod dxgi_probe`) into
//!   `probe_host_environment` alongside OS, CPU, writable state-folder, and cache/save
//!   isolation checks.
//! - Resolves the active state directory via `NOHITCH_STATE_DIR` -> `%LOCALAPPDATA%\NoHitch`,
//!   the Runtime's own order (delegating to `dxgi_probe::state_dir`).
//! - Reads live `telemetry.v1.json` (fresh within 5 seconds) and `stall.v1.json` safely.
//! - Clears ONLY the Runtime's derived shader cache (`LARP_CACHE_DIR` ->
//!   `%LOCALAPPDATA%\larp\cache`, sub-folder `shaders`, as `larp_core::Config` resolves it)
//!   while strictly refusing a cache that overlaps the Runtime's data folder (`LARP_DATA_DIR`,
//!   where titles keep their saves) or the Deck's state folder, and never touching save files.
//! - Saves and loads tuning profiles atomically (write sibling temp file + flush + replace).

pub mod dxgi_probe;
pub mod launcher;
pub mod nvidia_files;
pub mod prewarm;

use dxgi_probe::{DiskSpaceStatus, HardwareProbe, VramTier};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Canonical schema identifiers for IPC and state files.
pub const HOST_PROBE_SCHEMA_VERSION: &str = "nohitch.host_probe.v1";
pub const TELEMETRY_SCHEMA_VERSION: &str = "nohitch.telemetry.v1";
pub const STALL_SCHEMA_VERSION: &str = "nohitch.stall.v1";
pub const TUNING_PROFILE_SCHEMA_VERSION: &str = "nohitch.tuning_profile.v1";

/// Maximum age (ms) for `telemetry.v1.json` to be considered live and connected.
pub const TELEMETRY_FRESHNESS_WINDOW_MS: u64 = 5_000;

/// Maximum JSON file size (bytes) accepted from telemetry/stall state files (2 MiB).
const MAX_STATE_JSON_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum tuning profile payload size (bytes) accepted for atomic persistence (256 KiB).
const MAX_PROFILE_JSON_BYTES: usize = 256 * 1024;

/// Maximum directory nesting depth scanned while clearing derived shader caches.
const MAX_CACHE_WALK_DEPTH: usize = 4;

/// Tolerance (ms) for minor forward clock skew before falling back to file mtime.
const MAX_FORWARD_CLOCK_SKEW_MS: u64 = 60_000;

/// Strict extension allowlist for derived shader/PSO cache artifacts only.
const DERIVED_SHADER_CACHE_EXTENSIONS: &[&str] = &[
    "pso",
    "dxil",
    "cso",
    "spv",
    "shc",
    "shadercache",
    "psocache",
    "d3dcache",
    "vkcache",
    "cache",
];

/// Windows reserved device basenames rejected for tuning profile IDs.
const RESERVED_PROFILE_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Environment variable the Runtime reads for the root of its derived data (`larp_core::Config`).
pub const RUNTIME_CACHE_DIR_VAR: &str = "LARP_CACHE_DIR";
/// Environment variable the Runtime reads for what titles write and must keep (saves).
pub const RUNTIME_DATA_DIR_VAR: &str = "LARP_DATA_DIR";
/// Sub-folder of the Runtime's cache root holding translated shaders (`apps/larp/src/run.rs`).
pub const RUNTIME_SHADER_CACHE_SUBDIR: &str = "shaders";

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// The Runtime's own folders, resolved exactly as `larp_core::Config::load` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeDirs {
    /// `LARP_CACHE_DIR`, else `<user dir>/larp/cache`: derived data the Runtime can rebuild.
    pub cache_root: PathBuf,
    /// `<cache_root>/shaders`: the translated shader cache this Deck may clear.
    pub shader_cache_dir: PathBuf,
    /// `LARP_DATA_DIR`, else `<user dir>/larp/data`: title saves, never touched.
    pub data_dir: PathBuf,
}

/// Resolves the Runtime's folders from `get` (an environment lookup), mirroring
/// `larp_core::Config::load`: a non-empty `LARP_CACHE_DIR` / `LARP_DATA_DIR`, else
/// `LOCALAPPDATA` (then `XDG_CACHE_HOME`, then `HOME/.cache`) joined with `larp/cache` or
/// `larp/data`. The Runtime the Deck launches inherits the Deck's environment, so both
/// resolve the same folders.
pub fn resolve_runtime_dirs_with(
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<RuntimeDirs, String> {
    let env_path = |key: &str| get(key).filter(|v| !v.is_empty()).map(PathBuf::from);
    let default_dir = |name: &str| -> Result<PathBuf, String> {
        let base = get("LOCALAPPDATA")
            .or_else(|| get("XDG_CACHE_HOME"))
            .map(PathBuf::from)
            .or_else(|| get("HOME").map(|home| PathBuf::from(home).join(".cache")))
            .ok_or_else(|| {
                format!(
                    "cannot find the Runtime's folders: set {RUNTIME_CACHE_DIR_VAR} and {RUNTIME_DATA_DIR_VAR}"
                )
            })?;
        Ok(base.join("larp").join(name))
    };
    let cache_root = env_path(RUNTIME_CACHE_DIR_VAR).map_or_else(|| default_dir("cache"), Ok)?;
    let data_dir = env_path(RUNTIME_DATA_DIR_VAR).map_or_else(|| default_dir("data"), Ok)?;
    Ok(RuntimeDirs {
        shader_cache_dir: cache_root.join(RUNTIME_SHADER_CACHE_SUBDIR),
        cache_root,
        data_dir,
    })
}

/// The Runtime's folders from this process's environment.
pub fn resolve_runtime_dirs() -> Result<RuntimeDirs, String> {
    resolve_runtime_dirs_with(process_env)
}

fn process_env(key: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(key)
}

/// A trimmed, non-empty path argument from the UI, else `None`.
fn non_empty_path(arg: Option<String>) -> Option<PathBuf> {
    arg.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Combined host OS/CPU/storage/isolation and native DXGI hardware probe report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostProbeReport {
    pub schema: String,
    pub os: String,
    pub arch: String,
    pub cpu_logical_cores: usize,
    pub state_dir: String,
    pub state_dir_writable: bool,
    pub cache_dir: String,
    pub save_dir: String,
    pub cache_save_isolated: bool,
    pub cache_save_isolation_reason: Option<String>,
    /// Parent directory of the Control Deck executable (empty if unavailable).
    pub install_dir: String,
    /// True when `install_dir` is outside OneDrive, Program Files, and Windows system folders.
    pub install_dir_safe: bool,
    /// Plain-English warning when `install_dir_safe` is false.
    pub install_dir_warning: Option<String>,
    pub adapter_name: String,
    pub vendor_id: u32,
    pub vendor_tier: String,
    pub vendor_profile: String,
    pub dedicated_vram_mb: u64,
    pub vram_tier: VramTier,
    pub d3d12_resource_binding_tier: u8,
    pub dxr_tier: String,
    pub shader_model: String,
    pub display_refresh_hz: f64,
    pub free_disk_gb: f64,
    pub disk_space_status: DiskSpaceStatus,
    pub probe_mode: String,
    /// Total physical system RAM in MiB (`GlobalMemoryStatusEx`); 0 when unknown.
    pub total_ram_mb: u64,
    pub hardware: HardwareProbe,
}

/// Live telemetry file read result (`telemetry.v1.json`, fresh within 5 s).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryEnvelope {
    pub connected: bool,
    pub fresh: bool,
    pub stale: bool,
    pub age_ms: Option<u64>,
    pub source_path: String,
    pub error: Option<String>,
    pub payload: Option<serde_json::Value>,
}

/// Stall diagnostic file read result (`stall.v1.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StallEnvelope {
    pub present: bool,
    pub fresh: bool,
    pub age_ms: Option<u64>,
    pub source_path: String,
    pub error: Option<String>,
    pub payload: Option<serde_json::Value>,
}

/// Summary returned after safely clearing derived shader cache files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearCacheResult {
    pub cache_dir: String,
    pub save_dir: String,
    pub removed_files: u64,
    pub skipped_files: u64,
    pub reclaimed_bytes: u64,
}

/// Summary returned after atomically persisting a tuning profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveProfileResult {
    pub profile_name: String,
    pub path: String,
    pub bytes_written: usize,
    pub atomic: bool,
}

/// Result returned when loading a saved tuning profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadProfileResult {
    pub present: bool,
    pub profile_name: String,
    pub path: String,
    pub payload: Option<serde_json::Value>,
}

/// Resolves the active NoHitch state directory using `NOHITCH_STATE_DIR`,
/// falling back to `%LOCALAPPDATA%\NoHitch` (the legacy `KEROSENE_STATE_DIR` is not read).
pub fn resolve_state_dir() -> PathBuf {
    dxgi_probe::state_dir()
}

/// Core host environment probe (testable directly without Tauri runtime).
pub fn probe_host_environment_in(
    state_root: &Path,
    cache_dir_override: Option<&Path>,
    save_dir_override: Option<&Path>,
) -> HostProbeReport {
    let cpu_logical_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let state_dir_writable = check_dir_writable(state_root);

    let cache_path = cache_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| state_root.join("shader-cache"));
    let save_path = save_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| state_root.join("saves"));

    let (cache_save_isolated, cache_save_isolation_reason) =
        match validate_cache_save_isolation(&cache_path, &save_path) {
            Ok(()) => (true, None),
            Err(reason) => (false, Some(reason)),
        };

    let hardware = dxgi_probe::probe_hardware_for_dir(state_root);
    let install_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(strip_windows_verbatim_prefix))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (install_dir_safe, install_dir_warning) = if install_dir.is_empty() {
        (true, None)
    } else {
        assess_install_dir(Path::new(&install_dir))
    };

    HostProbeReport {
        schema: HOST_PROBE_SCHEMA_VERSION.to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpu_logical_cores,
        state_dir: state_root.to_string_lossy().into_owned(),
        state_dir_writable,
        cache_dir: cache_path.to_string_lossy().into_owned(),
        save_dir: save_path.to_string_lossy().into_owned(),
        cache_save_isolated,
        cache_save_isolation_reason,
        install_dir,
        install_dir_safe,
        install_dir_warning,
        adapter_name: hardware.adapter_name.clone(),
        vendor_id: hardware.vendor_id,
        vendor_tier: hardware.vendor_profile.clone(),
        vendor_profile: hardware.vendor_profile.clone(),
        dedicated_vram_mb: hardware.dedicated_vram_mb,
        vram_tier: hardware.vram_tier,
        d3d12_resource_binding_tier: hardware.d3d12_resource_binding_tier,
        dxr_tier: hardware.dxr_tier.clone(),
        shader_model: hardware.shader_model.clone(),
        display_refresh_hz: hardware.display_refresh_hz,
        free_disk_gb: hardware.free_disk_gb,
        disk_space_status: hardware.disk_space_status,
        probe_mode: hardware.probe_mode.clone(),
        total_ram_mb: hardware.total_ram_mb,
        hardware,
    }
}

/// Tauri command: probes OS/CPU/folder writability/isolation AND native DXGI hardware.
#[tauri::command]
fn probe_host_environment(
    cache_dir: Option<String>,
    save_dir: Option<String>,
) -> HostProbeReport {
    let state_root = resolve_state_dir();
    // Report on the folders the Runtime really uses when the UI names none.
    let runtime = resolve_runtime_dirs().ok();
    let cache_override = non_empty_path(cache_dir)
        .or_else(|| runtime.as_ref().map(|r| r.shader_cache_dir.clone()));
    let save_override =
        non_empty_path(save_dir).or_else(|| runtime.as_ref().map(|r| r.data_dir.clone()));

    probe_host_environment_in(
        &state_root,
        cache_override.as_deref(),
        save_override.as_deref(),
    )
}

/// Tauri command: returns the raw `dxgi_probe::HardwareProbe` snapshot.
#[tauri::command]
fn get_hardware_probe() -> HardwareProbe {
    dxgi_probe::probe_hardware()
}

/// Reads `<state_root>/telemetry.v1.json` and enforces the 5-second freshness window.
pub fn read_live_telemetry_in(state_root: &Path, now_ms: u64) -> TelemetryEnvelope {
    let path = state_root.join("telemetry.v1.json");
    let source_path = path.to_string_lossy().into_owned();

    let (val, mtime_ms) = match read_bounded_json_object(&path) {
        Ok(Some(res)) => res,
        Ok(None) => {
            return TelemetryEnvelope {
                connected: false,
                fresh: false,
                stale: true,
                age_ms: None,
                source_path,
                error: None,
                payload: None,
            };
        }
        Err(err) => {
            return TelemetryEnvelope {
                connected: false,
                fresh: false,
                stale: true,
                age_ms: None,
                source_path,
                error: Some(err),
                payload: None,
            };
        }
    };

    if let Some(schema) = val.get("schema").and_then(|s| s.as_str()) {
        if schema != TELEMETRY_SCHEMA_VERSION {
            return TelemetryEnvelope {
                connected: false,
                fresh: false,
                stale: true,
                age_ms: None,
                source_path,
                error: Some(format!("unexpected telemetry schema: {schema}")),
                payload: None,
            };
        }
    }

    let age_ms = compute_payload_age_ms(&val, mtime_ms, now_ms);
    let fresh = age_ms
        .map(|age| age <= TELEMETRY_FRESHNESS_WINDOW_MS)
        .unwrap_or(false);

    TelemetryEnvelope {
        connected: fresh,
        fresh,
        stale: !fresh,
        age_ms,
        source_path,
        error: None,
        payload: Some(val),
    }
}

/// Tauri command: reads live telemetry (`telemetry.v1.json`, fresh within 5 s).
#[tauri::command]
fn read_live_telemetry() -> TelemetryEnvelope {
    read_live_telemetry_in(&resolve_state_dir(), current_unix_ms())
}

/// Reads `<state_root>/stall.v1.json` cleanly without failing when absent.
pub fn read_stall_report_in(state_root: &Path, now_ms: u64) -> StallEnvelope {
    let path = state_root.join("stall.v1.json");
    let source_path = path.to_string_lossy().into_owned();

    let (val, mtime_ms) = match read_bounded_json_object(&path) {
        Ok(Some(res)) => res,
        Ok(None) => {
            return StallEnvelope {
                present: false,
                fresh: false,
                age_ms: None,
                source_path,
                error: None,
                payload: None,
            };
        }
        Err(err) => {
            return StallEnvelope {
                present: true,
                fresh: false,
                age_ms: None,
                source_path,
                error: Some(err),
                payload: None,
            };
        }
    };

    if let Some(schema) = val.get("schema").and_then(|s| s.as_str()) {
        if schema != STALL_SCHEMA_VERSION {
            return StallEnvelope {
                present: true,
                fresh: false,
                age_ms: None,
                source_path,
                error: Some(format!("unexpected stall schema: {schema}")),
                payload: None,
            };
        }
    }

    let age_ms = compute_payload_age_ms(&val, mtime_ms, now_ms);
    let fresh = age_ms
        .map(|age| age <= TELEMETRY_FRESHNESS_WINDOW_MS)
        .unwrap_or(false);

    StallEnvelope {
        present: true,
        fresh,
        age_ms,
        source_path,
        error: None,
        payload: Some(val),
    }
}

/// Tauri command: reads `<state_dir>/stall.v1.json` cleanly.
#[tauri::command]
fn read_stall_report() -> StallEnvelope {
    read_stall_report_in(&resolve_state_dir(), current_unix_ms())
}

/// Clears ONLY derived shader cache files in `cache_dir` after proving strict
/// non-overlapping, non-nested isolation from `save_dir`.
pub fn clear_derived_shader_cache_in(
    cache_dir: &Path,
    save_dir: &Path,
) -> Result<ClearCacheResult, String> {
    validate_cache_save_isolation(cache_dir, save_dir)?;
    ensure_not_dangerous_root(cache_dir)?;

    if let Ok(meta) = fs::symlink_metadata(cache_dir) {
        if meta.file_type().is_symlink() {
            return Err("refusing to clear shader cache: cache_dir is a symlink/junction".into());
        }
        if !meta.is_dir() {
            return Err("refusing to clear shader cache: cache_dir is not a directory".into());
        }
    } else {
        return Ok(ClearCacheResult {
            cache_dir: cache_dir.to_string_lossy().into_owned(),
            save_dir: save_dir.to_string_lossy().into_owned(),
            removed_files: 0,
            skipped_files: 0,
            reclaimed_bytes: 0,
        });
    }

    let mut removed_files = 0u64;
    let mut skipped_files = 0u64;
    let mut reclaimed_bytes = 0u64;

    clear_cache_dir_recursive(
        cache_dir,
        0,
        &mut removed_files,
        &mut skipped_files,
        &mut reclaimed_bytes,
    )?;

    Ok(ClearCacheResult {
        cache_dir: cache_dir.to_string_lossy().into_owned(),
        save_dir: save_dir.to_string_lossy().into_owned(),
        removed_files,
        skipped_files,
        reclaimed_bytes,
    })
}

/// Clears the Runtime's translated shader cache (`runtime.shader_cache_dir`, or
/// `cache_override`). Refuses, deleting nothing, when that folder overlaps or nests with the
/// save folder (`save_override`, else the Runtime's data folder), the Runtime's data folder
/// itself, or the Deck's state folder (`state_root`, which holds the tuning profiles).
pub fn clear_runtime_shader_cache_in(
    runtime: &RuntimeDirs,
    state_root: &Path,
    cache_override: Option<&Path>,
    save_override: Option<&Path>,
) -> Result<ClearCacheResult, String> {
    let cache_dir = cache_override.unwrap_or(runtime.shader_cache_dir.as_path());
    let save_dir = save_override.unwrap_or(runtime.data_dir.as_path());
    validate_cache_save_isolation(cache_dir, &runtime.data_dir)
        .map_err(|e| format!("{e} (the Runtime's data folder, {RUNTIME_DATA_DIR_VAR})"))?;
    validate_cache_save_isolation(cache_dir, state_root)
        .map_err(|e| format!("{e} (the Control Deck's state folder)"))?;
    clear_derived_shader_cache_in(cache_dir, save_dir)
}

/// Tauri command: clears ONLY the Runtime's derived shader cache, refusing overlapping/nested
/// dirs and refusing while the Runtime or offline shader pre-compile runs (they use that cache).
#[tauri::command]
fn clear_derived_shader_cache(
    launcher: tauri::State<'_, launcher::Launcher>,
    prewarm: tauri::State<'_, prewarm::PrewarmManager>,
    cache_dir: Option<String>,
    save_dir: Option<String>,
) -> Result<ClearCacheResult, String> {
    if prewarm.is_running() {
        return Err(prewarm::PREWARM_RUNNING_CLEAR.into());
    }
    if launcher.status_excluding(|| prewarm.active_pids()).running {
        return Err("stop the Runtime first: it reads the shader cache while it runs".into());
    }
    let runtime = resolve_runtime_dirs()?;
    clear_runtime_shader_cache_in(
        &runtime,
        &resolve_state_dir(),
        non_empty_path(cache_dir).as_deref(),
        non_empty_path(save_dir).as_deref(),
    )
}

/// Atomically persists a tuning profile JSON object to `<state_root>/profiles/<name>.json`.
pub fn save_tuning_profile_in(
    state_root: &Path,
    profile_name: Option<&str>,
    profile: &serde_json::Value,
) -> Result<SaveProfileResult, String> {
    if !profile.is_object() {
        return Err("tuning profile must be a JSON object".into());
    }
    let clean_name = validate_profile_name(profile_name.unwrap_or("active"))?;

    let bytes = serde_json::to_vec_pretty(profile)
        .map_err(|e| format!("failed to serialize tuning profile: {e}"))?;
    if bytes.len() > MAX_PROFILE_JSON_BYTES {
        return Err(format!(
            "tuning profile exceeds {} byte limit",
            MAX_PROFILE_JSON_BYTES
        ));
    }

    let profiles_dir = state_root.join("profiles");
    fs::create_dir_all(&profiles_dir)
        .map_err(|e| format!("failed to create profiles directory: {e}"))?;
    let target_path = profiles_dir.join(format!("{clean_name}.json"));

    atomic_write_file(&target_path, &bytes)
        .map_err(|e| format!("failed to atomically save tuning profile: {e}"))?;

    Ok(SaveProfileResult {
        profile_name: clean_name,
        path: target_path.to_string_lossy().into_owned(),
        bytes_written: bytes.len(),
        atomic: true,
    })
}

/// Tauri command: atomically saves a tuning profile (write temp + sync + rename).
#[tauri::command]
fn save_tuning_profile(
    profile_name: Option<String>,
    profile: serde_json::Value,
) -> Result<SaveProfileResult, String> {
    save_tuning_profile_in(&resolve_state_dir(), profile_name.as_deref(), &profile)
}

/// Loads a saved tuning profile from `<state_root>/profiles/<name>.json`.
pub fn load_tuning_profile_in(
    state_root: &Path,
    profile_name: Option<&str>,
) -> Result<LoadProfileResult, String> {
    let clean_name = validate_profile_name(profile_name.unwrap_or("active"))?;
    let target_path = state_root.join("profiles").join(format!("{clean_name}.json"));
    let path_str = target_path.to_string_lossy().into_owned();

    match read_bounded_json_object(&target_path)? {
        Some((val, _)) => Ok(LoadProfileResult {
            present: true,
            profile_name: clean_name,
            path: path_str,
            payload: Some(val),
        }),
        None => Ok(LoadProfileResult {
            present: false,
            profile_name: clean_name,
            path: path_str,
            payload: None,
        }),
    }
}

/// Tauri command: loads a saved tuning profile cleanly.
#[tauri::command]
fn load_tuning_profile(profile_name: Option<String>) -> Result<LoadProfileResult, String> {
    load_tuning_profile_in(&resolve_state_dir(), profile_name.as_deref())
}

/// Verifies `cache_dir` and `save_dir` are valid, non-traversing, non-equal, and non-nested.
pub fn validate_cache_save_isolation(cache_dir: &Path, save_dir: &Path) -> Result<(), String> {
    if cache_dir.as_os_str().is_empty() || save_dir.as_os_str().is_empty() {
        return Err("cache_dir and save_dir must be non-empty paths".into());
    }
    if contains_parent_traversal(cache_dir) || contains_parent_traversal(save_dir) {
        return Err("cache_dir and save_dir must not contain '..' path segments".into());
    }
    if !cache_dir.is_absolute() || !save_dir.is_absolute() {
        return Err("cache_dir and save_dir must be absolute paths".into());
    }

    let norm_cache = normalize_path_components(cache_dir);
    let norm_save = normalize_path_components(save_dir);

    if norm_cache.is_empty() || norm_save.is_empty() {
        return Err("cache_dir or save_dir resolved to an invalid empty path".into());
    }
    if norm_cache == norm_save {
        return Err("refusing operation: cache_dir and save_dir point to the same directory".into());
    }
    if is_prefix_components(&norm_cache, &norm_save) {
        return Err("refusing operation: save_dir is nested inside cache_dir".into());
    }
    if is_prefix_components(&norm_save, &norm_cache) {
        return Err("refusing operation: cache_dir is nested inside save_dir".into());
    }

    Ok(())
}

fn contains_parent_traversal(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

fn ensure_not_dangerous_root(path: &Path) -> Result<(), String> {
    let norm = normalize_path_components(path);
    // Require at least root/drive + 2 path segments (e.g. C:\NoHitch\shader-cache)
    // so a drive root or top-level OS folder can never be targeted.
    if norm.len() < 3 {
        return Err("refusing to clear shader cache at a filesystem root or top-level folder".into());
    }
    Ok(())
}

/// Checks whether an install directory sits inside a cloud-synced or OS-protected location
/// (OneDrive, Program Files, or Windows system folders) that can break file writes or cause stalls.
pub fn assess_install_dir(path: &Path) -> (bool, Option<String>) {
    if path.as_os_str().is_empty() {
        return (true, None);
    }
    let stripped = strip_windows_verbatim_prefix(path);
    let raw = stripped.to_string_lossy();
    let segments: Vec<String> = raw
        .split(['\\', '/'])
        .map(str::trim)
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .map(str::to_ascii_lowercase)
        .collect();

    for seg in &segments {
        if seg == "onedrive" || seg.starts_with("onedrive - ") || seg == "onedrivetemp" {
            return (
                false,
                Some(
                    r"NoHitch is running inside a OneDrive folder. Cloud sync can lock shader cache files and interrupt writes — move the folder to a plain local path like C:\Games\NoHitch."
                        .into(),
                ),
            );
        }
        if seg == "program files"
            || seg == "program files (x86)"
            || seg == "progra~1"
            || seg == "progra~2"
        {
            return (
                false,
                Some(
                    r"NoHitch is inside Program Files, where Windows restricts write access. Move the folder to a plain local path like C:\Games\NoHitch."
                        .into(),
                ),
            );
        }
    }

    for pair in segments.windows(2) {
        if pair[0] == "windows" && (pair[1] == "system32" || pair[1] == "syswow64") {
            return (
                false,
                Some(
                    r"NoHitch is inside a protected Windows system folder. Move the folder to a plain local path like C:\Games\NoHitch."
                        .into(),
                ),
            );
        }
    }

    (true, None)
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Resolves the deepest existing ancestor via `fs::canonicalize` to unwind symlinks,
/// junctions, and 8.3 short paths, then appends any non-existing tail components.
fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return strip_windows_verbatim_prefix(&canon);
    }

    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path;
    while !cursor.exists() {
        if let Some(name) = cursor.file_name() {
            suffix.push(name.to_os_string());
        } else {
            break;
        }
        match cursor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => cursor = parent,
            _ => break,
        }
    }

    let mut base = fs::canonicalize(cursor)
        .map(|p| strip_windows_verbatim_prefix(&p))
        .unwrap_or_else(|_| strip_windows_verbatim_prefix(cursor));
    for part in suffix.into_iter().rev() {
        base.push(part);
    }
    base
}

fn normalize_path_components(path: &Path) -> Vec<String> {
    let resolved = canonicalize_best_effort(path);
    let mut parts = Vec::new();
    for comp in resolved.components() {
        match comp {
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy().to_ascii_lowercase();
                parts.push(s);
            }
            Component::RootDir => {
                if parts.is_empty() {
                    parts.push("/".to_string());
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                #[cfg(windows)]
                parts.push(s.to_ascii_lowercase());
                #[cfg(not(windows))]
                parts.push(s.into_owned());
            }
        }
    }
    parts
}

fn is_prefix_components(prefix: &[String], full: &[String]) -> bool {
    if prefix.is_empty() || prefix.len() > full.len() {
        return false;
    }
    full[..prefix.len()] == *prefix
}

fn is_derived_shader_cache_file(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower_name = file_name.to_ascii_lowercase();
    if lower_name.contains("save") {
        return false;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower_ext = ext.to_ascii_lowercase();
    DERIVED_SHADER_CACHE_EXTENSIONS
        .iter()
        .any(|allowed| *allowed == lower_ext)
}

/// A Runtime shader cache entry (`larp_pipeline::Cache::path_for`): the 64 lowercase hex
/// digits of its BLAKE3 key split as `<2 hex>/<62 hex>`, with no extension. Only valid one
/// level below the cache folder; in-flight `.tmp-*` writes never match.
fn is_runtime_shader_cache_entry(path: &Path) -> bool {
    fn is_lower_hex(s: &str, len: usize) -> bool {
        s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }
    let name = path.file_name().and_then(|n| n.to_str());
    let parent = path.parent().and_then(Path::file_name).and_then(|n| n.to_str());
    matches!((parent, name), (Some(p), Some(n)) if is_lower_hex(p, 2) && is_lower_hex(n, 62))
}

fn clear_cache_dir_recursive(
    dir: &Path,
    depth: usize,
    removed_files: &mut u64,
    skipped_files: &mut u64,
    reclaimed_bytes: &mut u64,
) -> Result<(), String> {
    if depth > MAX_CACHE_WALK_DEPTH {
        return Ok(());
    }
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to enumerate shader cache directory: {e}"))?;

    for entry_res in entries {
        let entry = entry_res.map_err(|e| format!("failed to read cache entry: {e}"))?;
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => {
                *skipped_files = skipped_files.saturating_add(1);
                continue;
            }
        };

        if meta.file_type().is_symlink() {
            *skipped_files = skipped_files.saturating_add(1);
            continue;
        }

        if meta.is_dir() {
            clear_cache_dir_recursive(
                &path,
                depth + 1,
                removed_files,
                skipped_files,
                reclaimed_bytes,
            )?;
            continue;
        }

        let derived = is_derived_shader_cache_file(&path)
            || (depth == 1 && is_runtime_shader_cache_entry(&path));
        if meta.is_file() && derived {
            let file_len = meta.len();
            fs::remove_file(&path)
                .map_err(|e| format!("failed to remove derived cache file {}: {e}", path.display()))?;
            *removed_files = removed_files.saturating_add(1);
            *reclaimed_bytes = reclaimed_bytes.saturating_add(file_len);
        } else {
            *skipped_files = skipped_files.saturating_add(1);
        }
    }

    Ok(())
}

fn validate_profile_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("profile_name must be between 1 and 64 characters".into());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("profile_name may contain only ASCII letters, digits, '-' and '_'".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if RESERVED_PROFILE_NAMES.iter().any(|res| *res == lower) {
        return Err("profile_name uses a reserved system name".into());
    }
    Ok(trimmed.to_string())
}

fn check_dir_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let probe_path = dir.join(format!(
        ".nohitch-write-probe-{}-{seq}.tmp",
        std::process::id()
    ));

    let write_ok = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
        .and_then(|mut file| file.write_all(b"1"))
        .is_ok();

    let _ = fs::remove_file(&probe_path);
    write_ok
}

fn read_bounded_json_object(
    path: &Path,
) -> Result<Option<(serde_json::Value, Option<u64>)>, String> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to stat {}: {e}", path.display())),
    };

    if !meta.is_file() {
        return Err("state JSON path is not a regular file".into());
    }
    if meta.len() > MAX_STATE_JSON_BYTES {
        return Err(format!(
            "state JSON file exceeds {} byte safety cap",
            MAX_STATE_JSON_BYTES
        ));
    }

    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);

    let file = fs::File::open(path)
        .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(file, MAX_STATE_JSON_BYTES + 1), &mut bytes)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_STATE_JSON_BYTES {
        return Err(format!(
            "state JSON file exceeds {} byte safety cap",
            MAX_STATE_JSON_BYTES
        ));
    }
    let raw = String::from_utf8(bytes)
        .map_err(|e| format!("invalid UTF-8 in {}: {e}", path.display()))?;
    let val: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;

    if !val.is_object() {
        return Err("expected top-level JSON object".into());
    }

    Ok(Some((val, mtime_ms)))
}

fn compute_payload_age_ms(
    val: &serde_json::Value,
    mtime_ms: Option<u64>,
    now_ms: u64,
) -> Option<u64> {
    let payload_ts = val
        .get("updated_unix_ms")
        .or_else(|| val.get("timestamp_unix_ms"))
        .and_then(|v| v.as_u64())
        .filter(|&ts| ts > 0);

    if let Some(ts) = payload_ts {
        if ts <= now_ms {
            return Some(now_ms - ts);
        }
        if ts - now_ms <= MAX_FORWARD_CLOCK_SKEW_MS {
            return Some(0);
        }
    }

    mtime_ms.map(|mt| now_ms.saturating_sub(mt))
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Atomically writes `bytes` to `target_path` by writing and syncing a sibling temp file
/// in the same directory and replacing the target once the temp file handle is closed.
pub fn atomic_write_file(target_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target_path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target path has no parent directory",
        )
    })?;
    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "target path has no valid file name",
            )
        })?;

    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!("{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        atomic_replace_file(&tmp_path, target_path)
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }

    write_res
}

#[cfg(windows)]
fn atomic_replace_file(tmp: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;
    }

    let tmp_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();

    for attempt in 0..3 {
        let ok = unsafe {
            MoveFileExW(
                tmp_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or(0);
        if (code == ERROR_SHARING_VIOLATION || code == ERROR_ACCESS_DENIED) && attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            continue;
        }
        return Err(err);
    }

    unreachable!()
}

#[cfg(not(windows))]
fn atomic_replace_file(tmp: &Path, dst: &Path) -> std::io::Result<()> {
    fs::rename(tmp, dst)
}

/// Tauri command: opens a file dialog for the user to pick the title .exe.
#[tauri::command]
fn pick_title_exe() -> Option<String> {
    #[cfg(windows)]
    {
        rfd::FileDialog::new()
            .set_title("Pick the title .exe to run with NoHitch")
            .add_filter("Programs", &["exe"])
            .pick_file()
            .map(|p| p.to_string_lossy().into_owned())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Tauri command: starts `nohitch-runtime.exe run <title_exe> --execute` with the
/// launch settings as the Runtime's `LARP_*` variables. Returns the child's state, the
/// settings left out because the Runtime does not take them, and what was set.
#[tauri::command]
fn launch_runtime(
    launcher: tauri::State<'_, launcher::Launcher>,
    prewarm: tauri::State<'_, prewarm::PrewarmManager>,
    title_exe: String,
    settings: launcher::LaunchSettings,
) -> Result<launcher::LaunchOutcome, String> {
    if prewarm.is_running() {
        return Err(prewarm::PREWARM_RUNNING_LAUNCH.into());
    }
    let deck_exe = std::env::current_exe().map_err(|e| format!("Cannot find the Control Deck exe: {e}"))?;
    let runtime = launcher::resolve_runtime_exe(&deck_exe, std::env::var_os(launcher::RUNTIME_EXE_VAR));
    let plan = launcher::build_launch_plan(&runtime, Path::new(title_exe.trim()), &settings, &resolve_state_dir())?;
    let status = launcher.start_excluding(&plan, || prewarm.active_pids())?;
    Ok(launcher::LaunchOutcome { status, warnings: plan.warnings, sent_env: plan.env })
}

/// Tauri command: the Runtime child's real state, exit code and last output lines.
#[tauri::command]
fn runtime_status(
    launcher: tauri::State<'_, launcher::Launcher>,
    prewarm: tauri::State<'_, prewarm::PrewarmManager>,
) -> launcher::RuntimeProcessStatus {
    launcher.status_excluding(|| prewarm.active_pids())
}

/// Tauri command: ends the Runtime child if it is running.
#[tauri::command]
fn stop_runtime(
    launcher: tauri::State<'_, launcher::Launcher>,
    prewarm: tauri::State<'_, prewarm::PrewarmManager>,
) -> launcher::RuntimeProcessStatus {
    launcher.stop_excluding(|| prewarm.active_pids())
}

/// Whether NVIDIA's frame generation files are where a launch would find them: the user's own
/// `LARP_STREAMLINE_DIR`, the folder the Deck fetched them into, or `streamline` beside the
/// Runtime (`launcher::nvidia_folder`). Not ready: the Deck's folder and what it lacks.
pub fn nvidia_frame_gen_status_in(state_dir: &Path, runtime_dir: &Path) -> nvidia_files::NvidiaFilesStatus {
    match launcher::nvidia_folder(state_dir, runtime_dir, process_env("LARP_STREAMLINE_DIR")) {
        Some(found) => nvidia_files::NvidiaFilesStatus {
            ready: true,
            ..nvidia_files::status_of(&found.path)
        },
        None => nvidia_files::status_of(&nvidia_files::folder_in(state_dir)),
    }
}

/// The folder the Runtime binary is in.
fn runtime_dir() -> PathBuf {
    std::env::current_exe()
        .map(|deck| launcher::resolve_runtime_exe(&deck, std::env::var_os(launcher::RUNTIME_EXE_VAR)))
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

/// Tauri command: whether NVIDIA's frame generation files are in place (DLSS frame
/// generation needs them; Auto-Detect picks FSR's without them).
#[tauri::command]
fn nvidia_frame_gen_status() -> nvidia_files::NvidiaFilesStatus {
    nvidia_frame_gen_status_in(&resolve_state_dir(), &runtime_dir())
}

/// Tauri command: downloads NVIDIA's frame generation files from NVIDIA's own release,
/// checks the pinned size and SHA-256, and places them in the Deck's state folder. The UI
/// calls it only on the user's click, after showing the size; nothing of NVIDIA's ships
/// in NoHitch (docs/adr/0006-frame-generation-runtimes.md).
#[tauri::command]
async fn get_nvidia_frame_gen_files() -> Result<nvidia_files::NvidiaFilesStatus, String> {
    let state = resolve_state_dir();
    tauri::async_runtime::spawn_blocking(move || nvidia_files::fetch(&state))
        .await
        .map_err(|e| format!("The download stopped ({e})."))?
}

/// The Runtime exe beside the Deck (or `NOHITCH_RUNTIME_EXE`).
fn runtime_exe_path() -> Result<PathBuf, String> {
    let deck_exe = std::env::current_exe().map_err(|e| format!("Cannot find the Control Deck exe: {e}"))?;
    Ok(launcher::resolve_runtime_exe(&deck_exe, std::env::var_os(launcher::RUNTIME_EXE_VAR)))
}

/// Tauri command: how many of the shader pipelines the Runtime makes are compiled and on
/// disk, and how far a running pre-compile is. Runs `nohitch-runtime prewarm --status-only`
/// unless a pre-compile or a game runs (then the last counts, with a note for a game).
#[tauri::command]
async fn get_prewarm_status(
    launcher: tauri::State<'_, launcher::Launcher>,
    prewarm: tauri::State<'_, prewarm::PrewarmManager>,
) -> Result<prewarm::PrewarmStatus, String> {
    let manager = prewarm.inner().clone();
    if manager.is_running() {
        return Ok(manager.snapshot());
    }
    if launcher.status_excluding(|| manager.active_pids()).running {
        return Ok(manager.snapshot_with_note(prewarm::GAME_RUNNING_NOTE));
    }
    let state_dir = resolve_state_dir();
    let runtime = match runtime_exe_path() {
        Ok(runtime) => runtime,
        Err(message) => return Ok(manager.check_status(|| Err(message))),
    };
    tauri::async_runtime::spawn_blocking(move || {
        manager.check_status_command(
            || prewarm::runtime_command(&runtime, &prewarm::status_args(), &state_dir),
            prewarm::STATUS_TIMEOUT,
        )
    })
    .await
    .map_err(|e| format!("Counting shaders stopped ({e})."))
}

/// Tauri command: starts the offline shader pre-compile (`nohitch-runtime prewarm`), with
/// `compile_workers_cap` workers (1 to 24) and `commit_reserve_gb` GiB of commit headroom
/// kept free (1 to 32). Refused while a game runs. One already running is left running.
#[tauri::command]
fn start_prewarm(
    launcher: tauri::State<'_, launcher::Launcher>,
    prewarm: tauri::State<'_, prewarm::PrewarmManager>,
    compile_workers_cap: u32,
    commit_reserve_gb: u32,
) -> Result<prewarm::PrewarmStatus, String> {
    // The pre-compile is the same exe a launch finds, so it is asked about first.
    if prewarm.is_running() {
        return Ok(prewarm.snapshot());
    }
    prewarm::refuse_while_game_runs(launcher.status_excluding(|| prewarm.active_pids()).running)?;
    let cmd = prewarm::runtime_command(
        &runtime_exe_path()?,
        &prewarm::prewarm_args(compile_workers_cap, commit_reserve_gb),
        &resolve_state_dir(),
    )?;
    prewarm.start(cmd)
}

/// Tauri command: ends the shader pre-compile if it runs; what it finished is kept.
#[tauri::command]
fn stop_prewarm(prewarm: tauri::State<'_, prewarm::PrewarmManager>) -> prewarm::PrewarmStatus {
    prewarm.stop()
}

/// The Deck's launcher, able to find a Runtime an earlier Deck started (the Runtime keeps
/// running when the Deck closes): the same exe and launch log `launch_runtime` uses.
fn deck_launcher() -> launcher::Launcher {
    match std::env::current_exe() {
        Ok(deck_exe) => launcher::Launcher::with_runtime(
            launcher::resolve_runtime_exe(&deck_exe, std::env::var_os(launcher::RUNTIME_EXE_VAR)),
            resolve_state_dir().join(launcher::LAUNCH_LOG_NAME),
        ),
        Err(_) => launcher::Launcher::default(),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(deck_launcher())
        .manage(prewarm::PrewarmManager::default())
        .invoke_handler(tauri::generate_handler![
            probe_host_environment,
            get_hardware_probe,
            read_live_telemetry,
            read_stall_report,
            clear_derived_shader_cache,
            save_tuning_profile,
            load_tuning_profile,
            pick_title_exe,
            launch_runtime,
            runtime_status,
            stop_runtime,
            nvidia_frame_gen_status,
            get_nvidia_frame_gen_files,
            get_prewarm_status,
            start_prewarm,
            stop_prewarm,
        ])
        .run(tauri::generate_context!())
        .expect("error while running NoHitch Control Deck");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_dir(tag: &str) -> PathBuf {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "nohitch-lib-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn refuses_same_or_nested_cache_and_save_dirs() {
        let root = unique_test_dir("isolation");
        let cache = root.join("shader-cache");
        let save = root.join("saves");
        let nested_save = cache.join("saves");
        let nested_cache = save.join("shader-cache");
        let sibling = root.join("shader-cache-v2");

        assert!(validate_cache_save_isolation(&cache, &save).is_ok());
        assert!(validate_cache_save_isolation(&cache, &sibling).is_ok());
        assert!(validate_cache_save_isolation(&cache, &cache).is_err());
        assert!(validate_cache_save_isolation(&cache, &nested_save).is_err());
        assert!(validate_cache_save_isolation(&nested_cache, &save).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clears_only_derived_shader_cache_files_and_preserves_saves() {
        let root = unique_test_dir("cache-clear");
        let cache = root.join("shader-cache");
        let save = root.join("saves");
        fs::create_dir_all(cache.join("dx12")).unwrap();
        fs::create_dir_all(&save).unwrap();

        let pso_file = cache.join("dx12").join("pipeline.pso");
        let dxil_file = cache.join("shader_01.dxil");
        let stray_save_in_cache = cache.join("autosave.sav");
        let named_save_cache = cache.join("save_backup.cache");
        let real_save = save.join("slot01.sav");

        fs::write(&pso_file, b"derived-pso-bytes").unwrap();
        fs::write(&dxil_file, b"derived-dxil").unwrap();
        fs::write(&stray_save_in_cache, b"player-save").unwrap();
        fs::write(&named_save_cache, b"save-like-file").unwrap();
        fs::write(&real_save, b"precious-save").unwrap();

        let res = clear_derived_shader_cache_in(&cache, &save).expect("isolated clear must pass");
        assert_eq!(res.removed_files, 2);
        assert_eq!(res.skipped_files, 2);
        assert_eq!(res.reclaimed_bytes, (b"derived-pso-bytes".len() + b"derived-dxil".len()) as u64);
        assert!(!pso_file.exists());
        assert!(!dxil_file.exists());
        assert!(stray_save_in_cache.exists());
        assert!(named_save_cache.exists());
        assert!(real_save.exists());

        // Refuses nested save dir without deleting anything.
        let nested_err = clear_derived_shader_cache_in(&root, &save);
        assert!(nested_err.is_err());
        assert!(real_save.exists());

        let _ = fs::remove_dir_all(&root);
    }

    fn env_of(
        pairs: Vec<(&'static str, std::ffi::OsString)>,
    ) -> impl Fn(&str) -> Option<std::ffi::OsString> {
        move |key: &str| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn runtime_dirs_match_the_runtime_config() {
        let base = unique_test_dir("runtime-dirs");
        let local = vec![("LOCALAPPDATA", base.clone().into_os_string())];

        // %LOCALAPPDATA%\larp\cache\shaders, as `larp_core::Config` + `run.rs` resolve it.
        let dirs = resolve_runtime_dirs_with(env_of(local.clone())).unwrap();
        assert_eq!(dirs.cache_root, base.join("larp").join("cache"));
        assert_eq!(dirs.shader_cache_dir, base.join("larp").join("cache").join("shaders"));
        assert_eq!(dirs.data_dir, base.join("larp").join("data"));
        assert!(!dirs.shader_cache_dir.starts_with(base.join("NoHitch")));

        // LARP_CACHE_DIR / LARP_DATA_DIR win over the default.
        let cache = base.join("custom-cache");
        let data = base.join("custom-data");
        let mut custom = local.clone();
        custom.push((RUNTIME_CACHE_DIR_VAR, cache.clone().into_os_string()));
        custom.push((RUNTIME_DATA_DIR_VAR, data.clone().into_os_string()));
        let dirs = resolve_runtime_dirs_with(env_of(custom)).unwrap();
        assert_eq!(dirs.shader_cache_dir, cache.join("shaders"));
        assert_eq!(dirs.data_dir, data);

        // An empty override is ignored, as in the Runtime.
        let mut empty = local;
        empty.push((RUNTIME_CACHE_DIR_VAR, std::ffi::OsString::new()));
        let dirs = resolve_runtime_dirs_with(env_of(empty)).unwrap();
        assert_eq!(dirs.shader_cache_dir, base.join("larp").join("cache").join("shaders"));

        // Same fallbacks as the Runtime: XDG_CACHE_HOME, then HOME/.cache; none is an error.
        let dirs = resolve_runtime_dirs_with(env_of(vec![("HOME", base.clone().into_os_string())])).unwrap();
        assert_eq!(dirs.data_dir, base.join(".cache").join("larp").join("data"));
        assert!(resolve_runtime_dirs_with(env_of(vec![])).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    const ENTRY_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn clears_the_runtime_shader_cache_and_never_its_data() {
        let root = unique_test_dir("runtime-cache");
        let runtime =
            resolve_runtime_dirs_with(env_of(vec![("LOCALAPPDATA", root.clone().into_os_string())]))
                .unwrap();
        let state = root.join("NoHitch");

        // A translated shader: `<shaders>/<2 hex>/<62 hex>` (`larp_pipeline::Cache::path_for`).
        let entry_dir = runtime.shader_cache_dir.join(&ENTRY_KEY[..2]);
        fs::create_dir_all(&entry_dir).unwrap();
        let entry = entry_dir.join(&ENTRY_KEY[2..]);
        fs::write(&entry, b"VSH1-translated").unwrap();
        // A write still in flight, and an entry-like name in the wrong place: both left alone.
        let in_flight = entry_dir.join(".tmp-42-0");
        fs::write(&in_flight, b"partial").unwrap();
        let misplaced = runtime.shader_cache_dir.join(&ENTRY_KEY[2..]);
        fs::write(&misplaced, b"?").unwrap();
        // The Runtime's other caches, its title data and the Deck's profiles: never touched.
        let images = runtime.cache_root.join("images");
        fs::create_dir_all(&images).unwrap();
        let image = images.join("title.image");
        fs::write(&image, b"image").unwrap();
        let storage = runtime.data_dir.join("0000ABCD").join("storage");
        fs::create_dir_all(&storage).unwrap();
        let save = storage.join("slot0.sav");
        fs::write(&save, b"precious-save").unwrap();
        fs::create_dir_all(state.join("profiles")).unwrap();
        let profile = state.join("profiles").join("active.json");
        fs::write(&profile, b"{}").unwrap();

        let res = clear_runtime_shader_cache_in(&runtime, &state, None, None)
            .expect("isolated clear must pass");
        assert_eq!(res.cache_dir, runtime.shader_cache_dir.to_string_lossy());
        assert_eq!(res.save_dir, runtime.data_dir.to_string_lossy());
        assert_eq!(res.removed_files, 1);
        assert_eq!(res.skipped_files, 2);
        assert_eq!(res.reclaimed_bytes, b"VSH1-translated".len() as u64);
        assert!(!entry.exists());
        assert!(in_flight.exists());
        assert!(misplaced.exists());
        assert!(image.exists());
        assert!(save.exists());
        assert!(profile.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_runtime_cache_that_overlaps_saves_or_deck_state() {
        let root = unique_test_dir("runtime-overlap");
        let shaders = root.join("larp").join("cache").join("shaders");
        let entry_dir = shaders.join(&ENTRY_KEY[..2]);
        fs::create_dir_all(&entry_dir).unwrap();
        let entry = entry_dir.join(&ENTRY_KEY[2..]);
        fs::write(&entry, b"VSH1").unwrap();

        // LARP_DATA_DIR pointing inside the shader cache.
        let nested_data = resolve_runtime_dirs_with(env_of(vec![
            ("LOCALAPPDATA", root.clone().into_os_string()),
            (RUNTIME_DATA_DIR_VAR, shaders.join("saves").into_os_string()),
        ]))
        .unwrap();
        assert!(clear_runtime_shader_cache_in(&nested_data, &root.join("NoHitch"), None, None).is_err());

        let runtime =
            resolve_runtime_dirs_with(env_of(vec![("LOCALAPPDATA", root.clone().into_os_string())]))
                .unwrap();
        // The Deck's own state folder inside the shader cache.
        assert!(clear_runtime_shader_cache_in(&runtime, &shaders.join("NoHitch"), None, None).is_err());
        // A cache override holding the Runtime's data folder, even with a harmless save override.
        let elsewhere = root.join("elsewhere");
        assert!(clear_runtime_shader_cache_in(
            &runtime,
            &root.join("NoHitch"),
            Some(root.join("larp").as_path()),
            Some(elsewhere.as_path()),
        )
        .is_err());

        assert!(entry.exists(), "a refused clear must not delete anything");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn telemetry_freshness_window_is_five_seconds() {
        let root = unique_test_dir("telemetry");
        let now = 1_765_412_000_000u64;

        let fresh_payload = serde_json::json!({
            "schema": TELEMETRY_SCHEMA_VERSION,
            "updated_unix_ms": now - 4_500,
            "frame_index": 120,
        });
        fs::write(
            root.join("telemetry.v1.json"),
            serde_json::to_vec(&fresh_payload).unwrap(),
        )
        .unwrap();

        let env_fresh = read_live_telemetry_in(&root, now);
        assert!(env_fresh.connected);
        assert!(env_fresh.fresh);
        assert!(!env_fresh.stale);
        assert_eq!(env_fresh.age_ms, Some(4_500));

        let stale_payload = serde_json::json!({
            "schema": TELEMETRY_SCHEMA_VERSION,
            "updated_unix_ms": now - 5_500,
            "frame_index": 121,
        });
        fs::write(
            root.join("telemetry.v1.json"),
            serde_json::to_vec(&stale_payload).unwrap(),
        )
        .unwrap();

        let env_stale = read_live_telemetry_in(&root, now);
        assert!(!env_stale.connected);
        assert!(!env_stale.fresh);
        assert!(env_stale.stale);
        assert_eq!(env_stale.age_ms, Some(5_500));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_stall_report_missing_valid_and_corrupt_cleanly() {
        let root = unique_test_dir("stall");
        let now = 1_765_412_000_000u64;

        let missing = read_stall_report_in(&root, now);
        assert!(!missing.present);
        assert!(missing.error.is_none());

        fs::write(
            root.join("stall.v1.json"),
            serde_json::to_vec(&serde_json::json!({
                "schema": STALL_SCHEMA_VERSION,
                "updated_unix_ms": now - 1_000,
                "stall_ms": 48.2,
            }))
            .unwrap(),
        )
        .unwrap();
        let valid = read_stall_report_in(&root, now);
        assert!(valid.present);
        assert!(valid.fresh);
        assert!(valid.error.is_none());
        assert!(valid.payload.is_some());

        fs::write(root.join("stall.v1.json"), b"{corrupt").unwrap();
        let corrupt = read_stall_report_in(&root, now);
        assert!(corrupt.present);
        assert!(corrupt.error.is_some());
        assert!(corrupt.payload.is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn saves_and_loads_tuning_profile_atomically_with_name_validation() {
        let root = unique_test_dir("profile");
        let profile = serde_json::json!({
            "schema": TUNING_PROFILE_SCHEMA_VERSION,
            "vendor": "nvidia-rtx",
            "pso_prewarm_threads": 6,
            "vram_budget_ratio": 0.85,
        });

        let saved = save_tuning_profile_in(&root, Some("balanced_rtx"), &profile)
            .expect("atomic save must succeed");
        assert!(saved.atomic);
        assert_eq!(saved.profile_name, "balanced_rtx");

        let loaded = load_tuning_profile_in(&root, Some("balanced_rtx"))
            .expect("load must succeed");
        assert!(loaded.present);
        assert_eq!(loaded.payload, Some(profile.clone()));

        // Ensure no leftover .tmp files remain after atomic rename.
        let leftover_tmps = fs::read_dir(root.join("profiles"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(leftover_tmps, 0);

        // Reject unsafe profile names.
        assert!(save_tuning_profile_in(&root, Some("../escape"), &profile).is_err());
        assert!(save_tuning_profile_in(&root, Some("CON"), &profile).is_err());
        assert!(save_tuning_profile_in(&root, Some(""), &profile).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn host_probe_environment_reports_os_cpu_writability_and_hardware() {
        let root = unique_test_dir("host-probe");
        let report = probe_host_environment_in(&root, None, None);

        assert_eq!(report.schema, HOST_PROBE_SCHEMA_VERSION);
        assert!(!report.os.is_empty());
        assert!(report.cpu_logical_cores >= 1);
        assert!(report.state_dir_writable);
        assert!(report.cache_save_isolated);
        assert!(report.probe_mode == "real_dxgi" || report.probe_mode == "fallback");
        assert_eq!(report.vendor_tier, report.hardware.vendor_profile);
        assert_eq!(report.total_ram_mb, report.hardware.total_ram_mb);
        #[cfg(windows)]
        assert!(report.total_ram_mb > 0);
        assert!(!report.install_dir.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn assess_install_dir_flags_onedrive_program_files_and_system_dirs() {
        let safe_plain = Path::new(r"C:\Games\NoHitch");
        assert_eq!(assess_install_dir(safe_plain), (true, None));

        let safe_verbatim = Path::new(r"\\?\C:\Games\NoHitch");
        assert_eq!(assess_install_dir(safe_verbatim), (true, None));

        assert_eq!(assess_install_dir(Path::new("")), (true, None));

        let onedrive_personal = PathBuf::from(r"C:\")
            .join("Users")
            .join("Player")
            .join("OneDrive")
            .join("Desktop")
            .join("NoHitch");
        let (ok, warn) = assess_install_dir(&onedrive_personal);
        assert!(!ok);
        let msg = warn.expect("OneDrive warning expected");
        assert!(msg.contains("OneDrive"), "got: {msg}");
        assert!(msg.contains(r"C:\Games\NoHitch"), "got: {msg}");

        let onedrive_org = PathBuf::from(r"C:\")
            .join("Users")
            .join("Player")
            .join("OneDrive - Company")
            .join("NoHitch");
        let (ok, warn) = assess_install_dir(&onedrive_org);
        assert!(!ok);
        assert!(warn.expect("OneDrive org warning").contains("OneDrive"));

        let safe_onedrive_backup = Path::new(r"D:\OneDrive Backup\NoHitch");
        assert_eq!(assess_install_dir(safe_onedrive_backup), (true, None));

        let onedrive_temp = PathBuf::from(r"C:\")
            .join("Users")
            .join("Player")
            .join("OneDriveTemp")
            .join("NoHitch");
        let (ok, warn) = assess_install_dir(&onedrive_temp);
        assert!(!ok, "expected unsafe for OneDriveTemp");
        assert!(warn.expect("OneDriveTemp warning").contains("OneDrive"));

        for pf in [
            r"C:\Program Files\NoHitch",
            r"C:\Program Files (x86)\NoHitch",
            r"\\?\C:\Program Files\NoHitch",
            r"C:\PROGRA~1\NoHitch",
            r"C:\PROGRA~2\NoHitch",
        ] {
            let (ok, warn) = assess_install_dir(Path::new(pf));
            assert!(!ok, "expected unsafe for {pf}");
            let msg = warn.expect("Program Files warning");
            assert!(msg.contains("Program Files"), "got: {msg}");
            assert!(msg.contains(r"C:\Games\NoHitch"), "got: {msg}");
        }

        for sys in [r"C:\Windows\System32\NoHitch", r"C:\Windows\SysWOW64\NoHitch"] {
            let (ok, warn) = assess_install_dir(Path::new(sys));
            assert!(!ok, "expected unsafe for {sys}");
            let msg = warn.expect("Windows system warning");
            assert!(msg.contains(r"C:\Games\NoHitch"), "got: {msg}");
        }
    }
}
