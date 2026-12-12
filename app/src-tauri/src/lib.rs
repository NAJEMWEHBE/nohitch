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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// Bundled runtime binaries, optional upscaler DLLs, and install-folder shaders beside the Runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeBundleProbe {
    pub runtime_exe_found: bool,
    pub streamline_dlls_present: bool,
    pub dlss_dll_present: bool,
    pub fsr_dll_present: bool,
    pub shader_replace_dir_count: u32,
}

/// Checks whether `nohitch-runtime.exe`, Streamline/DLSS/FSR DLLs, and compiled
/// `shader-replace/*.dxil` files are present using the exact paths the launcher and Runtime use.
pub fn probe_runtime_bundle_in(
    runtime_dir: &Path,
    state_dir: &Path,
    streamline_dir_env: Option<&Path>,
    dlss_path_env: Option<&Path>,
    fsr_path_env: Option<&Path>,
    shader_replace_env: Option<&Path>,
) -> RuntimeBundleProbe {
    let runtime_exe_found = runtime_dir.join(launcher::RUNTIME_EXE_NAME).is_file();
    // Matches `launcher::nvidia_folder` (user `LARP_STREAMLINE_DIR`, else fetched
    // `<state_dir>/streamline/` when complete, else `<runtime_dir>/streamline/`).
    let sl_os = streamline_dir_env.map(|p| p.as_os_str().to_os_string());
    let nvidia = launcher::nvidia_folder(state_dir, runtime_dir, sl_os);
    let streamline_dlls_present = nvidia.is_some();
    // Matches `launcher::dlss_path` + `crates/larp-gpu/src/dlss.rs:653`: DLSS SR uses NVIDIA
    // driver NGX core automatically; `LARP_DLSS_PATH` is set either by the user or by the
    // launcher from the fetched/bundled Streamline folder when it holds `nvngx_dlss.dll`.
    let dlss_os = dlss_path_env.map(|p| p.as_os_str().to_os_string());
    let dlss_dll_present = launcher::dlss_path(nvidia.as_ref(), dlss_os).is_some()
        || dlss_path_env
            .is_some_and(|p| p.is_file() || p.join(nvidia_files::DLSS_MODEL).is_file());
    // Matches `launcher::fsr_path` + `crates/larp-gpu/src/ffx.rs:329-333`: user `LARP_FSR_PATH`
    // if set, else the shipped `<runtime_dir>/fidelityfx/` folder the launcher passes at launch.
    let fsr_os = fsr_path_env.map(|p| p.as_os_str().to_os_string());
    let fsr_dll_present = launcher::fsr_path(runtime_dir, fsr_os).is_some()
        || fsr_path_env.is_some_and(|p| p.join(launcher::FIDELITYFX_LOADER).is_file());
    // Matches `crates/larp-gpu/src/shader_replace.rs:215`: `LARP_SHADER_REPLACE` if set,
    // else `<runtime_dir>/shader-replace`, counting compiled `.dxil` replacements.
    let default_shader_replace = runtime_dir.join("shader-replace");
    let shader_replace_dir = shader_replace_env.unwrap_or(&default_shader_replace);
    let shader_replace_dir_count = count_dxil_files(shader_replace_dir, 0);

    RuntimeBundleProbe {
        runtime_exe_found,
        streamline_dlls_present,
        dlss_dll_present,
        fsr_dll_present,
        shader_replace_dir_count,
    }
}

fn count_dxil_files(dir: &Path, depth: usize) -> u32 {
    if depth > 2 {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0u32;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            count = count.saturating_add(count_dxil_files(&path, depth + 1));
        } else if meta.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("dxil"))
        {
            count = count.saturating_add(1);
        }
    }
    count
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
    /// Whether `nohitch-runtime.exe` exists beside the Control Deck (or at `NOHITCH_RUNTIME_EXE`).
    pub runtime_exe_found: bool,
    /// Whether NVIDIA Streamline (`sl.interposer.dll`) is present in `LARP_STREAMLINE_DIR`, fetched `<state_dir>/streamline/`, or `<runtime_dir>/streamline/`.
    pub streamline_dlls_present: bool,
    /// Whether NVIDIA's DLSS model (`nvngx_dlss.dll`) is present via `LARP_DLSS_PATH` or the fetched/bundled Streamline folder (DLSS SR uses NVIDIA driver NGX core by default).
    pub dlss_dll_present: bool,
    /// Whether AMD FidelityFX FSR (`amd_fidelityfx_loader_dx12.dll`) is present in `LARP_FSR_PATH` or shipped `<runtime_dir>/fidelityfx/`.
    pub fsr_dll_present: bool,
    /// Count of compiled `.dxil` files found in `LARP_SHADER_REPLACE` or `<runtime_dir>/shader-replace` (0 when absent).
    pub shader_replace_dir_count: u32,
    pub hardware: HardwareProbe,
}

/// Live telemetry file read result (`telemetry.v1.json`, fresh within 5 s).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryEnvelope {
    pub connected: bool,
    pub fresh: bool,
    pub stale: bool,
    pub age_ms: Option<u64>,
    #[serde(default)]
    pub runtime_pid: Option<u32>,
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
    #[serde(default)]
    pub runtime_pid: Option<u32>,
    pub source_path: String,
    pub error: Option<String>,
    pub payload: Option<serde_json::Value>,
}

/// Result of probing the host for a live Runtime process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeProcessProbe {
    /// Host probe ran and definitively observed either this live process or none (`None`).
    Known(Option<launcher::ActiveRuntimeProcess>),
    /// Host process state is unavailable (e.g., non-Windows fallback or pure file-age tests).
    Unknown,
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
    probe_host_environment_with_bundle(
        state_root,
        cache_dir_override,
        save_dir_override,
        RuntimeBundleProbe::default(),
    )
}

/// Core host environment probe with an explicit runtime-folder bundle check.
pub fn probe_host_environment_with_bundle(
    state_root: &Path,
    cache_dir_override: Option<&Path>,
    save_dir_override: Option<&Path>,
    bundle: RuntimeBundleProbe,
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
        runtime_exe_found: bundle.runtime_exe_found,
        streamline_dlls_present: bundle.streamline_dlls_present,
        dlss_dll_present: bundle.dlss_dll_present,
        fsr_dll_present: bundle.fsr_dll_present,
        shader_replace_dir_count: bundle.shader_replace_dir_count,
        hardware,
    }
}

/// Tauri command: probes OS/CPU/folder writability/isolation, runtime bundle, AND native DXGI hardware.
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

    let env_dir = |var: &str| {
        std::env::var(var)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    let bundle = match std::env::current_exe() {
        Ok(deck_exe) => {
            let runtime_exe = launcher::resolve_runtime_exe(
                &deck_exe,
                std::env::var_os(launcher::RUNTIME_EXE_VAR),
            );
            let runtime_dir = runtime_exe
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let sl_env = env_dir("LARP_STREAMLINE_DIR");
            let dlss_env = env_dir("LARP_DLSS_PATH");
            let fsr_env = env_dir("LARP_FSR_PATH");
            let shader_replace_env = env_dir("LARP_SHADER_REPLACE");
            probe_runtime_bundle_in(
                &runtime_dir,
                &state_root,
                sl_env.as_deref(),
                dlss_env.as_deref(),
                fsr_env.as_deref(),
                shader_replace_env.as_deref(),
            )
        }
        Err(_) => RuntimeBundleProbe::default(),
    };

    probe_host_environment_with_bundle(
        &state_root,
        cache_override.as_deref(),
        save_override.as_deref(),
        bundle,
    )
}

/// Tauri command: returns the raw `dxgi_probe::HardwareProbe` snapshot.
#[tauri::command]
fn get_hardware_probe() -> HardwareProbe {
    dxgi_probe::probe_hardware()
}

fn extract_payload_pid(val: &serde_json::Value) -> Option<u32> {
    val.get("pid")
        .or_else(|| val.get("last").and_then(|last| last.get("pid")))
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&pid| pid > 0)
}

/// Pure selection rule for choosing the active Runtime process when zero, one, or multiple
/// `nohitch-runtime.exe` instances are alive: prefer the live process tracked by `Launcher`,
/// otherwise choose the instance with the latest OS start time.
pub fn select_live_runtime_process(
    tracked: Option<launcher::ActiveRuntimeProcess>,
    scanned: &[launcher::ActiveRuntimeProcess],
) -> Option<launcher::ActiveRuntimeProcess> {
    if let Some(active) = tracked {
        if let Some(matched) = scanned.iter().find(|p| p.pid == active.pid) {
            return Some(*matched);
        }
        return Some(active);
    }
    scanned
        .iter()
        .copied()
        .max_by_key(|p| (p.started_at, p.pid))
}

/// Resolves the live Runtime process identity `(pid, started_at)` without spawning any subprocess.
pub fn find_live_runtime_process(
    launcher: &launcher::Launcher,
) -> Option<launcher::ActiveRuntimeProcess> {
    let tracked = launcher.active_process();
    let scanned = launcher::find_running_runtime_processes_by_name(launcher::RUNTIME_EXE_NAME);
    select_live_runtime_process(tracked, &scanned)
}

fn probe_active_runtime(launcher: &launcher::Launcher) -> RuntimeProcessProbe {
    #[cfg(windows)]
    {
        RuntimeProcessProbe::Known(find_live_runtime_process(launcher))
    }
    #[cfg(not(windows))]
    {
        match launcher.active_process() {
            Some(proc) => RuntimeProcessProbe::Known(Some(proc)),
            None => RuntimeProcessProbe::Unknown,
        }
    }
}

fn system_time_to_unix_ms(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

/// Reads `<state_root>/telemetry.v1.json` with a strict process-identity and write-time gate
/// (`file_mtime >= active_runtime.started_at`).
pub fn read_live_telemetry_with_probe(
    state_root: &Path,
    active_runtime: RuntimeProcessProbe,
    now: SystemTime,
) -> TelemetryEnvelope {
    let path = state_root.join("telemetry.v1.json");
    let source_path = path.to_string_lossy().into_owned();

    let (val, file_mtime) = match read_bounded_json_object(&path) {
        Ok(Some(res)) => res,
        Ok(None) => {
            return TelemetryEnvelope {
                connected: false,
                fresh: false,
                stale: true,
                age_ms: None,
                runtime_pid: None,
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
                runtime_pid: None,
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
                runtime_pid: None,
                source_path,
                error: Some(format!("unexpected telemetry schema: {schema}")),
                payload: None,
            };
        }
    }

    let now_ms = system_time_to_unix_ms(now).unwrap_or(0);
    let mtime_ms = file_mtime.and_then(system_time_to_unix_ms);
    let age_ms = compute_payload_age_ms(&val, mtime_ms, now_ms);
    let payload_pid = extract_payload_pid(&val);

    let (fresh, runtime_pid) = match active_runtime {
        RuntimeProcessProbe::Known(Some(proc)) => {
            // Reject files written for another PID or before this process started (e.g. previous run within 5 s).
            if payload_pid.is_some_and(|p| p != proc.pid)
                || file_mtime.is_none_or(|mt| mt < proc.started_at)
            {
                (false, None)
            } else if age_ms.is_some_and(|age| age < TELEMETRY_FRESHNESS_WINDOW_MS) {
                (true, Some(proc.pid))
            } else {
                // Same process is alive in a quiet gap (>5 s since last frame).
                (false, Some(proc.pid))
            }
        }
        RuntimeProcessProbe::Known(None) => (false, payload_pid),
        RuntimeProcessProbe::Unknown => {
            let is_fresh = age_ms.is_some_and(|age| age < TELEMETRY_FRESHNESS_WINDOW_MS);
            (is_fresh, payload_pid)
        }
    };

    TelemetryEnvelope {
        connected: fresh,
        fresh,
        stale: !fresh,
        age_ms,
        runtime_pid,
        source_path,
        error: None,
        payload: Some(val),
    }
}

/// Reads `<state_root>/telemetry.v1.json` and enforces the 5-second freshness window without a host process probe.
pub fn read_live_telemetry_in(state_root: &Path, now_ms: u64) -> TelemetryEnvelope {
    read_live_telemetry_with_probe(
        state_root,
        RuntimeProcessProbe::Unknown,
        UNIX_EPOCH + Duration::from_millis(now_ms),
    )
}

/// Tauri command: reads live telemetry (`telemetry.v1.json`, fresh within 5 s and written after Runtime start).
#[tauri::command]
fn read_live_telemetry(launcher: tauri::State<'_, launcher::Launcher>) -> TelemetryEnvelope {
    read_live_telemetry_with_probe(
        &resolve_state_dir(),
        probe_active_runtime(&launcher),
        SystemTime::now(),
    )
}

/// Reads `<state_root>/stall.v1.json` with a strict process-identity and write-time gate
/// (`file_mtime >= active_runtime.started_at`).
pub fn read_live_stall_with_probe(
    state_root: &Path,
    active_runtime: RuntimeProcessProbe,
    now: SystemTime,
) -> StallEnvelope {
    let path = state_root.join("stall.v1.json");
    let source_path = path.to_string_lossy().into_owned();

    let (val, file_mtime) = match read_bounded_json_object(&path) {
        Ok(Some(res)) => res,
        Ok(None) => {
            return StallEnvelope {
                present: false,
                fresh: false,
                age_ms: None,
                runtime_pid: None,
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
                runtime_pid: None,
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
                runtime_pid: None,
                source_path,
                error: Some(format!("unexpected stall schema: {schema}")),
                payload: None,
            };
        }
    }

    let now_ms = system_time_to_unix_ms(now).unwrap_or(0);
    let mtime_ms = file_mtime.and_then(system_time_to_unix_ms);
    let age_ms = compute_payload_age_ms(&val, mtime_ms, now_ms);
    let payload_pid = extract_payload_pid(&val);

    let (fresh, runtime_pid) = match active_runtime {
        RuntimeProcessProbe::Known(Some(proc)) => {
            // Reject stalls written for another PID or before this process started.
            if payload_pid.is_some_and(|p| p != proc.pid)
                || file_mtime.is_none_or(|mt| mt < proc.started_at)
            {
                (false, None)
            } else if age_ms.is_some_and(|age| age < TELEMETRY_FRESHNESS_WINDOW_MS) {
                (true, Some(proc.pid))
            } else {
                (false, Some(proc.pid))
            }
        }
        RuntimeProcessProbe::Known(None) => (false, None),
        RuntimeProcessProbe::Unknown => {
            let is_fresh = age_ms.is_some_and(|age| age < TELEMETRY_FRESHNESS_WINDOW_MS);
            (is_fresh, payload_pid)
        }
    };

    StallEnvelope {
        present: true,
        fresh,
        age_ms,
        runtime_pid,
        source_path,
        error: None,
        payload: Some(val),
    }
}

/// Reads `<state_root>/stall.v1.json` cleanly without a host process probe.
pub fn read_stall_report_in(state_root: &Path, now_ms: u64) -> StallEnvelope {
    read_live_stall_with_probe(
        state_root,
        RuntimeProcessProbe::Unknown,
        UNIX_EPOCH + Duration::from_millis(now_ms),
    )
}

/// Tauri command: reads `<state_dir>/stall.v1.json` cleanly, gated on the live Runtime process.
#[tauri::command]
fn read_stall_report(launcher: tauri::State<'_, launcher::Launcher>) -> StallEnvelope {
    read_live_stall_with_probe(
        &resolve_state_dir(),
        probe_active_runtime(&launcher),
        SystemTime::now(),
    )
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
) -> Result<Option<(serde_json::Value, Option<SystemTime>)>, String> {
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

    let file_mtime = meta.modified().ok();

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

    Ok(Some((val, file_mtime)))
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

    #[test]
    fn runtime_bundle_probe_checks_runtime_dlls_and_shader_replace_dir() {
        let root = unique_test_dir("runtime-bundle");
        let state = root.join("state");
        let empty = probe_runtime_bundle_in(&root, &state, None, None, None, None);
        assert!(!empty.runtime_exe_found);
        assert!(!empty.streamline_dlls_present);
        assert!(!empty.dlss_dll_present);
        assert!(!empty.fsr_dll_present);
        assert_eq!(empty.shader_replace_dir_count, 0);

        // Stray DLLs placed directly in runtime_dir and .hlsl-only shaders MUST NOT count:
        // - FSR only loads from LARP_FSR_PATH or <runtime_dir>/fidelityfx/ (launcher::fsr_path), never runtime_dir directly
        // - Streamline only loads from LARP_STREAMLINE_DIR, fetched <state_dir>/streamline/, or <runtime_dir>/streamline/ (launcher::nvidia_folder)
        // - DLSS SR uses NVIDIA driver NGX core; dlss_dll_present only reflects LARP_DLSS_PATH or fetched/bundled Streamline folder (launcher::dlss_path)
        // - shader-replace ships compiled .dxil files (shader_replace.rs), never .hlsl
        fs::write(root.join(launcher::RUNTIME_EXE_NAME), b"exe").unwrap();
        fs::write(root.join("sl.interposer.dll"), b"sl-wrong-dir").unwrap();
        fs::write(root.join("nvngx_dlss.dll"), b"dlss-wrong-dir").unwrap();
        fs::write(root.join("amd_fidelityfx_loader_dx12.dll"), b"fsr-wrong-dir").unwrap();
        let shaders = root.join("shader-replace");
        fs::create_dir_all(&shaders).unwrap();
        fs::write(shaders.join("a.compute.hlsl"), b"//").unwrap();
        fs::write(shaders.join("b.pixel.hlsl"), b"//").unwrap();
        fs::write(shaders.join("a.compute.views"), b"//").unwrap();

        let misplaced = probe_runtime_bundle_in(&root, &state, None, None, None, None);
        assert!(misplaced.runtime_exe_found);
        assert!(!misplaced.streamline_dlls_present);
        assert!(!misplaced.dlss_dll_present);
        assert!(!misplaced.fsr_dll_present);
        assert_eq!(misplaced.shader_replace_dir_count, 0);

        // Now place compiled .dxil files and valid Runtime paths:
        fs::create_dir_all(root.join("streamline")).unwrap();
        fs::write(root.join("streamline").join("sl.interposer.dll"), b"sl").unwrap();
        fs::write(shaders.join("002e93a6cc2aa355.compute.dxil"), b"dxbc").unwrap();
        fs::write(shaders.join("7c649c422f6208e4.pixel.DXIL"), b"dxbc").unwrap();

        let fsr_env = root.join("fsr-sdk");
        fs::create_dir_all(&fsr_env).unwrap();
        fs::write(fsr_env.join("amd_fidelityfx_loader_dx12.dll"), b"fsr").unwrap();

        let dlss_env = root.join("dlss-override");
        fs::create_dir_all(&dlss_env).unwrap();
        fs::write(dlss_env.join("nvngx_dlss.dll"), b"dlss").unwrap();

        let full = probe_runtime_bundle_in(&root, &state, None, Some(&dlss_env), Some(&fsr_env), None);
        assert!(full.runtime_exe_found);
        assert!(full.streamline_dlls_present);
        assert!(full.dlss_dll_present);
        assert!(full.fsr_dll_present);
        assert_eq!(full.shader_replace_dir_count, 2);

        // LARP_STREAMLINE_DIR overrides runtime_dir/streamline/ (matching streamline.rs:370).
        let sl_env_valid = root.join("custom-sl");
        fs::create_dir_all(&sl_env_valid).unwrap();
        fs::write(sl_env_valid.join("sl.interposer.dll"), b"sl-env").unwrap();
        assert!(probe_runtime_bundle_in(&root, &state, Some(&sl_env_valid), None, None, None).streamline_dlls_present);

        let sl_env_empty = root.join("empty-sl");
        fs::create_dir_all(&sl_env_empty).unwrap();
        assert!(!probe_runtime_bundle_in(&root, &state, Some(&sl_env_empty), None, None, None).streamline_dlls_present);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn runtime_bundle_probe_finds_shipped_fidelityfx_and_fetched_streamline() {
        let root = unique_test_dir("runtime-bundle-launcher-paths");
        let runtime_dir = root.join("runtime");
        let state_dir = root.join("state");
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::create_dir_all(&state_dir).unwrap();

        // Shipped AMD FidelityFX folder beside the Runtime (<runtime_dir>/fidelityfx/).
        let ffx_dir = runtime_dir.join(launcher::FIDELITYFX_DIR_NAME);
        fs::create_dir_all(&ffx_dir).unwrap();
        fs::write(ffx_dir.join(launcher::FIDELITYFX_LOADER), b"fsr").unwrap();

        let shipped_fsr = probe_runtime_bundle_in(&runtime_dir, &state_dir, None, None, None, None);
        assert!(
            shipped_fsr.fsr_dll_present,
            "shipped <runtime_dir>/fidelityfx/amd_fidelityfx_loader_dx12.dll must be detected"
        );
        assert!(!shipped_fsr.streamline_dlls_present);
        assert!(!shipped_fsr.dlss_dll_present);

        // An explicit LARP_FSR_PATH override without the loader still overrides <runtime_dir>/fidelityfx/.
        let empty_fsr = root.join("empty-fsr");
        fs::create_dir_all(&empty_fsr).unwrap();
        assert!(
            !probe_runtime_bundle_in(&runtime_dir, &state_dir, None, None, Some(&empty_fsr), None).fsr_dll_present
        );

        // Incomplete fetched folder in <state_dir>/streamline/ (only interposer, missing the other 6 files)
        // is NOT ready per launcher::nvidia_folder / nvidia_files::status_of.
        let fetched = nvidia_files::folder_in(&state_dir);
        fs::create_dir_all(&fetched).unwrap();
        fs::write(fetched.join("sl.interposer.dll"), b"partial").unwrap();
        let partial = probe_runtime_bundle_in(&runtime_dir, &state_dir, None, None, None, None);
        assert!(!partial.streamline_dlls_present);
        assert!(!partial.dlss_dll_present);
        assert!(!nvidia_frame_gen_status_in(&state_dir, &runtime_dir).ready);

        // Complete fetched folder in <state_dir>/streamline/ (all 7 files Auto-Detect downloads).
        for file in nvidia_files::FILES {
            fs::write(fetched.join(file), b"nv").unwrap();
        }
        let fetched_probe = probe_runtime_bundle_in(&runtime_dir, &state_dir, None, None, None, None);
        assert!(
            fetched_probe.streamline_dlls_present,
            "fetched <state_dir>/streamline/ must agree with Auto-Detect and launcher::nvidia_folder"
        );
        assert!(
            fetched_probe.dlss_dll_present,
            "fetched <state_dir>/streamline/nvngx_dlss.dll must agree with launcher::dlss_path"
        );
        assert!(nvidia_frame_gen_status_in(&state_dir, &runtime_dir).ready);

        // Explicit empty LARP_STREAMLINE_DIR / LARP_DLSS_PATH overrides win over fetched folders.
        let empty_override = root.join("empty-override");
        fs::create_dir_all(&empty_override).unwrap();
        assert!(
            !probe_runtime_bundle_in(&runtime_dir, &state_dir, Some(&empty_override), None, None, None)
                .streamline_dlls_present
        );
        assert!(
            !probe_runtime_bundle_in(&runtime_dir, &state_dir, None, Some(&empty_override), None, None)
                .dlss_dll_present
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shader_replace_env_overrides_runtime_dir_shader_replace() {
        let root = unique_test_dir("shader-replace-override");
        let state = root.join("state");
        let default_shaders = root.join("shader-replace");
        fs::create_dir_all(&default_shaders).unwrap();
        fs::write(default_shaders.join("0001.compute.dxil"), b"dxbc").unwrap();
        fs::write(default_shaders.join("0002.pixel.dxil"), b"dxbc").unwrap();

        // Without LARP_SHADER_REPLACE, falls back to <runtime_dir>/shader-replace.
        let fallback = probe_runtime_bundle_in(&root, &state, None, None, None, None);
        assert_eq!(fallback.shader_replace_dir_count, 2);

        // LARP_SHADER_REPLACE pointing to a custom folder overrides <runtime_dir>/shader-replace.
        let custom_shaders = root.join("custom-shader-replace");
        fs::create_dir_all(&custom_shaders).unwrap();
        fs::write(custom_shaders.join("aaaa.compute.dxil"), b"dxbc").unwrap();
        fs::write(custom_shaders.join("bbbb.pixel.dxil"), b"dxbc").unwrap();
        fs::write(custom_shaders.join("cccc.vertex.DXIL"), b"dxbc").unwrap();
        let overridden = probe_runtime_bundle_in(&root, &state, None, None, None, Some(&custom_shaders));
        assert_eq!(overridden.shader_replace_dir_count, 3);

        // LARP_SHADER_REPLACE pointing to an empty folder yields 0 even though <runtime_dir>/shader-replace has files.
        let empty_shaders = root.join("empty-shader-replace");
        fs::create_dir_all(&empty_shaders).unwrap();
        let overridden_empty = probe_runtime_bundle_in(&root, &state, None, None, None, Some(&empty_shaders));
        assert_eq!(overridden_empty.shader_replace_dir_count, 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn telemetry_envelope_populates_runtime_pid_and_deserializes_without_it() {
        let root = unique_test_dir("telemetry-pid");
        let now = SystemTime::now();
        let proc = launcher::ActiveRuntimeProcess {
            pid: 2002,
            started_at: now - Duration::from_secs(10),
        };

        // Fresh telemetry written after process start uses active process PID.
        write_json_with_mtime(
            &root.join("telemetry.v1.json"),
            &serde_json::json!({
                "schema": TELEMETRY_SCHEMA_VERSION,
                "last": { "frame": 15, "timestamp_us": 250_000 },
            }),
            now - Duration::from_millis(500),
        );
        let fresh = read_live_telemetry_with_probe(&root, RuntimeProcessProbe::Known(Some(proc)), now);
        assert!(fresh.connected);
        assert!(fresh.fresh);
        assert_eq!(fresh.runtime_pid, Some(2002));

        // Same-process quiet gap (>5 s old, still written after process start) keeps runtime_pid.
        write_json_with_mtime(
            &root.join("telemetry.v1.json"),
            &serde_json::json!({
                "schema": TELEMETRY_SCHEMA_VERSION,
                "last": { "frame": 15, "timestamp_us": 250_000 },
            }),
            now - Duration::from_secs(7),
        );
        let quiet_gap = read_live_telemetry_with_probe(&root, RuntimeProcessProbe::Known(Some(proc)), now);
        assert!(!quiet_gap.connected);
        assert!(!quiet_gap.fresh);
        assert!(quiet_gap.stale);
        assert_eq!(quiet_gap.runtime_pid, Some(2002));

        // Explicit payload.pid that disagrees with the live process is rejected as stale with runtime_pid: None.
        write_json_with_mtime(
            &root.join("telemetry.v1.json"),
            &serde_json::json!({
                "schema": TELEMETRY_SCHEMA_VERSION,
                "pid": 7777,
                "last": { "frame": 16, "timestamp_us": 266_000 },
            }),
            now - Duration::from_millis(200),
        );
        let mismatched = read_live_telemetry_with_probe(&root, RuntimeProcessProbe::Known(Some(proc)), now);
        assert!(!mismatched.connected);
        assert!(!mismatched.fresh);
        assert!(mismatched.stale);
        assert_eq!(mismatched.runtime_pid, None);

        // When no live process exists, payload.pid is preserved on the stale last-run envelope.
        let exited_with_pid = read_live_telemetry_with_probe(&root, RuntimeProcessProbe::Known(None), now);
        assert!(!exited_with_pid.connected);
        assert!(!exited_with_pid.fresh);
        assert!(exited_with_pid.stale);
        assert_eq!(exited_with_pid.runtime_pid, Some(7777));

        // Backward-compatible deserialization when runtime_pid is omitted from older JSON.
        let legacy: TelemetryEnvelope = serde_json::from_value(serde_json::json!({
            "connected": true,
            "fresh": true,
            "stale": false,
            "age_ms": 100,
            "source_path": "x",
            "error": null,
            "payload": null,
        }))
        .expect("TelemetryEnvelope must default runtime_pid to None when absent");
        assert_eq!(legacy.runtime_pid, None);

        let legacy_stall: StallEnvelope = serde_json::from_value(serde_json::json!({
            "present": true,
            "fresh": true,
            "age_ms": 100,
            "source_path": "x",
            "error": null,
            "payload": null,
        }))
        .expect("StallEnvelope must default runtime_pid to None when absent");
        assert_eq!(legacy_stall.runtime_pid, None);

        // Process selection prefers tracked Launcher process, else newest started_at.
        let older = launcher::ActiveRuntimeProcess { pid: 1001, started_at: now - Duration::from_secs(20) };
        let newer = launcher::ActiveRuntimeProcess { pid: 2002, started_at: now - Duration::from_secs(2) };
        assert_eq!(select_live_runtime_process(Some(older), &[older, newer]), Some(older));
        assert_eq!(select_live_runtime_process(None, &[older, newer]), Some(newer));
        assert_eq!(select_live_runtime_process(None, &[]), None);

        // ToolHelp + GetProcessTimes query finds our own live test process without spawning any subprocess.
        #[cfg(windows)]
        {
            let self_exe = std::env::current_exe().expect("current_exe");
            let self_name = self_exe.file_name().unwrap().to_string_lossy();
            let procs = launcher::find_running_runtime_processes_by_name(&self_name);
            let me = procs
                .iter()
                .find(|p| p.pid == std::process::id())
                .expect("expected ToolHelp + GetProcessTimes to find current test process");
            assert!(
                me.started_at <= SystemTime::now(),
                "current process started_at must not be in the future"
            );
            assert!(
                launcher::find_running_runtime_processes_by_name("__nohitch_nonexistent_runtime_xyz__.exe")
                    .is_empty()
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tauri_conf_configures_bundle_and_window_icon() {
        let conf_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json");
        let text = fs::read_to_string(&conf_path).expect("read tauri.conf.json");
        let val: serde_json::Value = serde_json::from_str(&text).expect("parse tauri.conf.json");
        let icons = val
            .get("bundle")
            .and_then(|b| b.get("icon"))
            .and_then(|i| i.as_array())
            .expect("tauri.conf.json must declare bundle.icon for window/taskbar icon wiring");
        assert!(
            icons.iter().any(|v| v.as_str() == Some("icons/icon.ico")),
            "bundle.icon must include icons/icon.ico"
        );
        let ctx: tauri::Context<tauri::Wry> = tauri::generate_context!();
        assert!(
            ctx.default_window_icon().is_some(),
            "Tauri context must embed default_window_icon from icons/icon.ico"
        );
    }

    fn write_json_with_mtime(path: &Path, val: &serde_json::Value, mtime: SystemTime) {
        fs::write(path, serde_json::to_vec(val).unwrap()).unwrap();
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(mtime).unwrap();
    }

    #[test]
    fn telemetry_written_before_process_start_is_not_fresh_or_tagged_with_new_pid() {
        let root = unique_test_dir("tel-prestart");
        let now = SystemTime::now();
        let mtime = now - std::time::Duration::from_secs(2);
        let started_at = now - std::time::Duration::from_secs(1);

        write_json_with_mtime(
            &root.join("telemetry.v1.json"),
            &serde_json::json!({
                "schema": TELEMETRY_SCHEMA_VERSION,
                "last": { "frame": 12, "timestamp_us": 200_000 },
            }),
            mtime,
        );

        let proc = launcher::ActiveRuntimeProcess { pid: 2002, started_at };
        let env = read_live_telemetry_with_probe(&root, RuntimeProcessProbe::Known(Some(proc)), now);
        assert!(!env.connected, "pre-start telemetry must not be connected");
        assert!(!env.fresh, "pre-start telemetry must not be fresh");
        assert!(env.stale, "pre-start telemetry must be stale");
        assert_eq!(env.runtime_pid, None, "pre-start telemetry must not be tagged with new PID");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stall_written_before_process_start_is_not_fresh() {
        let root = unique_test_dir("stall-prestart");
        let now = SystemTime::now();
        let mtime = now - std::time::Duration::from_secs(2);
        let started_at = now - std::time::Duration::from_secs(1);

        write_json_with_mtime(
            &root.join("stall.v1.json"),
            &serde_json::json!({
                "schema": STALL_SCHEMA_VERSION,
                "frame": 12,
                "stalled_ms": 125.0,
            }),
            mtime,
        );

        let proc = launcher::ActiveRuntimeProcess { pid: 2002, started_at };
        let env = read_live_stall_with_probe(&root, RuntimeProcessProbe::Known(Some(proc)), now);
        assert!(env.present);
        assert!(!env.fresh, "pre-start stall must not be fresh");
        assert_eq!(env.runtime_pid, None, "pre-start stall must not be tagged with new PID");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn telemetry_and_stall_written_after_process_start_are_fresh_and_tagged() {
        let root = unique_test_dir("poststart");
        let now = SystemTime::now();
        let mtime = now - std::time::Duration::from_millis(100);
        let started_at = now - std::time::Duration::from_secs(1);

        write_json_with_mtime(
            &root.join("telemetry.v1.json"),
            &serde_json::json!({
                "schema": TELEMETRY_SCHEMA_VERSION,
                "last": { "frame": 15, "timestamp_us": 250_000 },
            }),
            mtime,
        );
        write_json_with_mtime(
            &root.join("stall.v1.json"),
            &serde_json::json!({
                "schema": STALL_SCHEMA_VERSION,
                "frame": 15,
                "stalled_ms": 95.0,
            }),
            mtime,
        );

        let proc = launcher::ActiveRuntimeProcess { pid: 2002, started_at };
        let tel = read_live_telemetry_with_probe(&root, RuntimeProcessProbe::Known(Some(proc)), now);
        assert!(tel.connected);
        assert!(tel.fresh);
        assert!(!tel.stale);
        assert_eq!(tel.runtime_pid, Some(2002));

        let stall = read_live_stall_with_probe(&root, RuntimeProcessProbe::Known(Some(proc)), now);
        assert!(stall.present);
        assert!(stall.fresh);
        assert_eq!(stall.runtime_pid, Some(2002));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn telemetry_with_no_live_process_is_immediately_idle() {
        let root = unique_test_dir("no-live-proc");
        let now = SystemTime::now();
        let mtime = now - std::time::Duration::from_millis(500);

        write_json_with_mtime(
            &root.join("telemetry.v1.json"),
            &serde_json::json!({
                "schema": TELEMETRY_SCHEMA_VERSION,
                "last": { "frame": 12, "timestamp_us": 200_000 },
            }),
            mtime,
        );
        write_json_with_mtime(
            &root.join("stall.v1.json"),
            &serde_json::json!({
                "schema": STALL_SCHEMA_VERSION,
                "frame": 12,
                "stalled_ms": 125.0,
            }),
            mtime,
        );

        let tel = read_live_telemetry_with_probe(&root, RuntimeProcessProbe::Known(None), now);
        assert!(!tel.connected);
        assert!(!tel.fresh);
        assert!(tel.stale);
        assert_eq!(tel.runtime_pid, None);

        let stall = read_live_stall_with_probe(&root, RuntimeProcessProbe::Known(None), now);
        assert!(stall.present);
        assert!(!stall.fresh);
        assert_eq!(stall.runtime_pid, None);

        let _ = fs::remove_dir_all(&root);
    }
}
