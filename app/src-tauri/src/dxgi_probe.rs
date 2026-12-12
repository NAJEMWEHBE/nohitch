//! Real Windows DXGI + D3D12 Hardware & Feature Probe for NoHitch Control Deck.
//!
//! Drop-in module for `app/src-tauri/src/dxgi_probe.rs`.
//!
//! Design notes:
//! - Uses zero-dependency native Win32 FFI (`dxgi.dll`, `d3d12.dll`, `user32.dll`, `kernel32.dll`)
//!   with dynamic `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)`/`GetProcAddress` loading for
//!   `dxgi.dll` and `d3d12.dll` to prevent DLL search-order hijacking.
//! - Never spawns PowerShell, `wmic`, or `dxdiag`.
//! - Never crashes on systems lacking `d3d12.dll` or `dxgi.dll`; degrades cleanly to
//!   `probe_mode: "fallback"`.
//! - Selects the highest-VRAM non-software hardware adapter so hybrid iGPU + dGPU systems
//!   report the discrete GPU accurately.
//! - On non-Windows targets, compiles cleanly and returns a `"fallback"` probe so cross-platform
//!   `cargo test` runs without feature gates.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Minimum free disk space (GiB) required for shader cache & telemetry writes.
/// Same line as Preflight's free-disk check (`tools/hostProbeAdapter.mjs`).
pub const MIN_REQUIRED_FREE_DISK_GB: f64 = 2.0;

/// Recommended free disk space (GiB) for comfortable shader cache growth.
pub const MIN_RECOMMENDED_FREE_DISK_GB: f64 = 5.0;

/// PCI vendor IDs for primary desktop/laptop GPU families.
pub const PCI_VENDOR_NVIDIA: u32 = 0x10DE;
pub const PCI_VENDOR_AMD: u32 = 0x1002;
pub const PCI_VENDOR_INTEL: u32 = 0x8086;

/// Coarse VRAM tier classification accounting for WDDM OS video memory reservations
/// (for example, an 8 GiB desktop GPU typically reports ~8000-8080 MiB via DXGI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VramTier {
    Low,
    Entry,
    Mid,
    High,
    Ultra,
}

impl VramTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Entry => "entry",
            Self::Mid => "mid",
            Self::High => "high",
            Self::Ultra => "ultra",
        }
    }
}

/// Free disk capacity classification for the NoHitch state directory volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskSpaceStatus {
    Sufficient,
    Low,
    Insufficient,
    Unknown,
}

/// Host GPU, D3D12 feature level, display refresh, and storage snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareProbe {
    pub adapter_name: String,
    pub vendor_id: u32,
    pub vendor_profile: String,
    pub dedicated_vram_mb: u64,
    pub vram_tier: VramTier,
    pub d3d12_resource_binding_tier: u8,
    pub dxr_tier: String,
    pub shader_model: String,
    pub display_refresh_hz: f64,
    pub free_disk_gb: f64,
    pub disk_space_status: DiskSpaceStatus,
    pub state_dir: String,
    pub probe_mode: String,
    /// Total physical system RAM in MiB (`GlobalMemoryStatusEx`); 0 when unknown.
    pub total_ram_mb: u64,
}

/// Maps a PCI vendor ID to NoHitch's canonical hardware profile family.
pub fn map_vendor_id(vendor_id: u32) -> &'static str {
    match vendor_id {
        PCI_VENDOR_NVIDIA => "nvidia-rtx",
        PCI_VENDOR_AMD => "amd-rdna",
        PCI_VENDOR_INTEL => "intel-arc",
        _ => "unknown",
    }
}

/// Classifies dedicated VRAM (in MiB) into a profile tier.
///
/// Boundaries sit 5-6% below nominal GiB multiples so OS-reserved VRAM never
/// demotes a card (e.g. an 8 GiB GPU reporting 8100 MiB classifies as `Mid`,
/// a 12 GiB GPU reporting ~11900 MiB classifies as `High`, and a 16 GiB GPU
/// reporting ~15900 MiB classifies as `Ultra`).
pub fn classify_vram_tier(dedicated_vram_mb: u64) -> VramTier {
    if dedicated_vram_mb < 3_840 {
        VramTier::Low
    } else if dedicated_vram_mb < 7_680 {
        VramTier::Entry
    } else if dedicated_vram_mb < 11_520 {
        VramTier::Mid
    } else if dedicated_vram_mb < 15_360 {
        VramTier::High
    } else {
        VramTier::Ultra
    }
}

/// Maps `D3D12_RAYTRACING_TIER` to the canonical NoHitch capability string
/// (`"None" | "1.0" | "1.1"`). Newer WDDM tiers (e.g. Tier 1.2 = 12) report `"1.1"`
/// as a strict superset of DXR 1.1 capability.
pub fn format_dxr_tier(raw_tier: u32) -> &'static str {
    match raw_tier {
        0 => "None",
        10 => "1.0",
        tier if tier >= 11 => "1.1",
        _ => "None",
    }
}

/// Formats a `D3D_SHADER_MODEL` enum value (e.g. `0x68` -> `"6.8"`, `0x51` -> `"5.1"`).
pub fn format_shader_model(raw_model: u32) -> String {
    if raw_model == 0 {
        "Unknown".to_string()
    } else {
        format!("{}.{}", raw_model >> 4, raw_model & 0x0F)
    }
}

/// Evaluates whether available disk space at `state_dir` meets NoHitch thresholds.
pub fn evaluate_free_disk_gb(free_disk_gb: f64) -> DiskSpaceStatus {
    if !free_disk_gb.is_finite() || free_disk_gb < 0.0 {
        DiskSpaceStatus::Unknown
    } else if free_disk_gb < MIN_REQUIRED_FREE_DISK_GB {
        DiskSpaceStatus::Insufficient
    } else if free_disk_gb < MIN_RECOMMENDED_FREE_DISK_GB {
        DiskSpaceStatus::Low
    } else {
        DiskSpaceStatus::Sufficient
    }
}

/// Returns the active NoHitch state directory:
/// 1. `NOHITCH_STATE_DIR` (if set and non-empty)
/// 2. `%LOCALAPPDATA%\NoHitch` on Windows (or `$XDG_STATE_HOME/nohitch` / `$HOME/.local/state/nohitch`)
/// 3. `<temp_dir>/NoHitch` as last resort
///
/// The legacy `KEROSENE_STATE_DIR` is not read: the Runtime never writes there, so the Deck
/// would read a different folder from the one the Runtime fills.
pub fn state_dir() -> PathBuf {
    let nohitch = std::env::var("NOHITCH_STATE_DIR").ok();

    #[cfg(windows)]
    let platform_default = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|base| PathBuf::from(base.trim()).join("NoHitch"));

    #[cfg(not(windows))]
    let platform_default = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|base| PathBuf::from(base.trim()).join("nohitch"))
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(|home| PathBuf::from(home.trim()).join(".local/state/nohitch"))
        });

    let cwd = std::env::current_dir().ok();
    resolve_state_dir_from(
        nohitch.as_deref(),
        platform_default.as_deref(),
        &std::env::temp_dir().join("NoHitch"),
        cwd.as_deref(),
    )
}

/// Pure, side-effect-free resolver for `state_dir()` so unit tests never mutate process env.
/// A relative `NOHITCH_STATE_DIR` is resolved against `deck_cwd`, the Deck's working folder:
/// the Runtime starts in its own folder, so it must be handed the resolved path.
pub fn resolve_state_dir_from(
    nohitch_state_dir: Option<&str>,
    platform_default: Option<&Path>,
    fallback_root: &Path,
    deck_cwd: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = nohitch_state_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let dir = PathBuf::from(dir);
        return match deck_cwd {
            Some(cwd) if dir.is_relative() && !dir.has_root() => cwd.join(dir),
            _ => dir,
        };
    }
    if let Some(default_path) = platform_default {
        return default_path.to_path_buf();
    }
    fallback_root.to_path_buf()
}

/// Walks upward from `path` to find the nearest existing directory (needed before
/// calling `GetDiskFreeSpaceExW` when `state_dir` has not been created yet).
pub fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        if !ancestor.as_os_str().is_empty() && ancestor.is_dir() {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

/// Probes the host GPU, D3D12 feature tiers, display refresh rate, and free disk space
/// using the resolved `state_dir()`.
pub fn probe_hardware() -> HardwareProbe {
    let root = state_dir();
    probe_hardware_for_dir(&root)
}

/// Total physical system RAM in MiB (`GlobalMemoryStatusEx` `ullTotalPhys`); 0 when the
/// query fails or on non-Windows targets.
pub fn query_total_ram_mb() -> u64 {
    #[cfg(windows)]
    {
        win32_dxgi::query_total_ram_mb()
    }

    #[cfg(not(windows))]
    {
        0
    }
}

/// Probes host hardware and checks free disk space on the volume containing `state_root`.
pub fn probe_hardware_for_dir(state_root: &Path) -> HardwareProbe {
    #[cfg(windows)]
    {
        win32_dxgi::probe_windows_hardware(state_root)
    }

    #[cfg(not(windows))]
    {
        fallback_probe(state_root, None)
    }
}

/// The free disk space shown (GiB, two decimals) and its status, from the measured GiB.
/// The status uses the measured value; the shown value is rounded down, so it never reads
/// 2.00 or 5.00 for space just under those lines.
pub fn free_disk_reading(free_disk_gb: Option<f64>) -> (f64, DiskSpaceStatus) {
    match free_disk_gb {
        Some(gb) => {
            let status = evaluate_free_disk_gb(gb);
            // The small nudge keeps values such as 250.5 from flooring to 250.49.
            let shown = if gb.is_finite() {
                (gb * 100.0 + 1e-6).floor() / 100.0
            } else {
                0.0
            };
            (shown, status)
        }
        None => (0.0, DiskSpaceStatus::Unknown),
    }
}

fn fallback_probe(state_root: &Path, free_disk_gb: Option<f64>) -> HardwareProbe {
    let (free_gb, disk_status) = free_disk_reading(free_disk_gb);

    HardwareProbe {
        adapter_name: "Unknown GPU Adapter".to_string(),
        vendor_id: 0,
        vendor_profile: map_vendor_id(0).to_string(),
        dedicated_vram_mb: 0,
        vram_tier: classify_vram_tier(0),
        d3d12_resource_binding_tier: 0,
        dxr_tier: "None".to_string(),
        shader_model: "Unknown".to_string(),
        display_refresh_hz: 60.0,
        free_disk_gb: free_gb,
        disk_space_status: disk_status,
        state_dir: state_root.to_string_lossy().into_owned(),
        probe_mode: "fallback".to_string(),
        total_ram_mb: query_total_ram_mb(),
    }
}

/// Resolves the detected display refresh rate from the adapter's exact/mode queries
/// and the primary desktop fallback; returns `0.0` when no rate could be read so
/// callers never mistake an unknown display for a real 60 Hz monitor.
pub fn resolve_display_refresh_hz(
    adapter_exact_hz: Option<f64>,
    adapter_mode_hz: Option<f64>,
    primary_exact_hz: Option<f64>,
    primary_mode_hz: Option<f64>,
) -> f64 {
    adapter_exact_hz
        .or(adapter_mode_hz)
        .or(primary_exact_hz)
        .or(primary_mode_hz)
        .unwrap_or(0.0)
}

/// A display path's exact refresh rate (`DISPLAYCONFIG_RATIONAL`), rounded to 0.001 Hz.
/// None when the rational is unusable, or more than 1 Hz from the whole-Hz display mode
/// (then the mode's own rate is kept).
pub fn refresh_from_rational(numerator: u32, denominator: u32, mode_hz: Option<f64>) -> Option<f64> {
    if numerator == 0 || denominator == 0 {
        return None;
    }
    let hz = (f64::from(numerator) / f64::from(denominator) * 1000.0).round() / 1000.0;
    match mode_hz {
        Some(mode) if (hz - mode).abs() > 1.0 => None,
        _ => Some(hz),
    }
}

/// The primary display's current mode in physical pixels (`EnumDisplaySettingsW`,
/// so desktop scaling does not shrink it); None when it could not be read.
pub fn primary_display_size() -> Option<(u32, u32)> {
    #[cfg(windows)]
    {
        win32_dxgi::primary_display_size()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
#[allow(dead_code)]
mod win32_dxgi {
    use super::*;
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{self, NonNull};

    const DXGI_ERROR_NOT_FOUND: i32 = 0x887A_0002u32 as i32;
    const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
    const D3D_FEATURE_LEVEL_11_0: u32 = 0xB000;
    const D3D12_FEATURE_D3D12_OPTIONS: u32 = 0;
    const D3D12_FEATURE_SHADER_MODEL: u32 = 7;
    const D3D12_FEATURE_D3D12_OPTIONS5: u32 = 27;
    const ENUM_CURRENT_SETTINGS: u32 = 0xFFFF_FFFF;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    /// Step-down shader model probe list (6.9 down to 5.1) because older D3D12 drivers
    /// return `E_INVALIDARG` when queried with a model newer than their runtime header.
    const SHADER_MODEL_CANDIDATES: [u32; 11] = [
        0x69, 0x68, 0x67, 0x66, 0x65, 0x64, 0x63, 0x62, 0x61, 0x60, 0x51,
    ];

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const IID_IDXGIFACTORY1: Guid = Guid {
        data1: 0x770a_ae78,
        data2: 0xf26f,
        data3: 0x4dba,
        data4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    };

    const IID_ID3D12DEVICE: Guid = Guid {
        data1: 0x1898_19f1,
        data2: 0x1db6,
        data3: 0x4b57,
        data4: [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
    };

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(super) struct Luid {
        low_part: u32,
        high_part: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct DxgiAdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        dedicated_video_memory: usize,
        dedicated_system_memory: usize,
        shared_system_memory: usize,
        adapter_luid: Luid,
        flags: u32,
    }

    impl Default for DxgiAdapterDesc1 {
        fn default() -> Self {
            Self {
                description: [0u16; 128],
                vendor_id: 0,
                device_id: 0,
                sub_sys_id: 0,
                revision: 0,
                dedicated_video_memory: 0,
                dedicated_system_memory: 0,
                shared_system_memory: 0,
                adapter_luid: Luid::default(),
                flags: 0,
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(super) struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct DxgiOutputDesc {
        device_name: [u16; 32],
        desktop_coordinates: Rect,
        attached_to_desktop: i32,
        rotation: u32,
        monitor: *mut c_void,
    }

    impl Default for DxgiOutputDesc {
        fn default() -> Self {
            Self {
                device_name: [0u16; 32],
                desktop_coordinates: Rect::default(),
                attached_to_desktop: 0,
                rotation: 0,
                monitor: ptr::null_mut(),
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(super) struct D3d12FeatureDataOptions {
        double_precision_float_shader_ops: i32,
        output_merger_logic_op: i32,
        min_precision_support: u32,
        tiled_resources_tier: u32,
        resource_binding_tier: u32,
        ps_specified_stencil_ref_supported: i32,
        typed_uav_load_additional_formats: i32,
        rovs_supported: i32,
        conservative_rasterization_tier: u32,
        max_gpu_virtual_address_bits_per_resource: u32,
        standard_swizzle_64kb_supported: i32,
        cross_node_sharing_tier: u32,
        cross_adapter_row_major_texture_supported: i32,
        vp_and_rt_array_index_without_gs_emulation: i32,
        resource_heap_tier: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(super) struct D3d12FeatureDataOptions5 {
        srv_only_tiled_resource_tier3: i32,
        render_passes_tier: u32,
        raytracing_tier: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(super) struct D3d12FeatureDataShaderModel {
        highest_shader_model: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct DevModeW {
        dm_device_name: [u16; 32],
        dm_spec_version: u16,
        dm_driver_version: u16,
        dm_size: u16,
        dm_driver_extra: u16,
        dm_fields: u32,
        _union_pad: [u8; 16],
        dm_color: i16,
        dm_duplex: i16,
        dm_y_resolution: i16,
        dm_tt_option: i16,
        dm_collate: i16,
        dm_form_name: [u16; 32],
        dm_log_pixels: u16,
        dm_bits_per_pel: u32,
        dm_pels_width: u32,
        dm_pels_height: u32,
        dm_display_flags: u32,
        dm_display_frequency: u32,
        dm_icm_method: u32,
        dm_icm_intent: u32,
        dm_media_type: u32,
        dm_dither_type: u32,
        dm_reserved1: u32,
        dm_reserved2: u32,
        dm_panning_width: u32,
        dm_panning_height: u32,
    }

    impl Default for DevModeW {
        fn default() -> Self {
            Self {
                dm_device_name: [0u16; 32],
                dm_spec_version: 0,
                dm_driver_version: 0,
                dm_size: std::mem::size_of::<Self>() as u16,
                dm_driver_extra: 0,
                dm_fields: 0,
                _union_pad: [0u8; 16],
                dm_color: 0,
                dm_duplex: 0,
                dm_y_resolution: 0,
                dm_tt_option: 0,
                dm_collate: 0,
                dm_form_name: [0u16; 32],
                dm_log_pixels: 0,
                dm_bits_per_pel: 0,
                dm_pels_width: 0,
                dm_pels_height: 0,
                dm_display_flags: 0,
                dm_display_frequency: 0,
                dm_icm_method: 0,
                dm_icm_intent: 0,
                dm_media_type: 0,
                dm_dither_type: 0,
                dm_reserved1: 0,
                dm_reserved2: 0,
                dm_panning_width: 0,
                dm_panning_height: 0,
            }
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(
            lp_lib_file_name: *const u16,
            h_file: *mut c_void,
            dw_flags: u32,
        ) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
        fn FreeLibrary(h_module: *mut c_void) -> i32;
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }

    /// `MEMORYSTATUSEX` (sysinfoapi.h).
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }

    pub(super) fn query_total_ram_mb() -> u64 {
        let mut status = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            ..MemoryStatusEx::default()
        };
        // SAFETY: `status` is a correctly sized, writable MEMORYSTATUSEX with dwLength set.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok == 0 {
            return 0;
        }
        status.ull_total_phys / (1024 * 1024)
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumDisplaySettingsW(
            lpsz_device_name: *const u16,
            i_mode_num: u32,
            lp_dev_mode: *mut DevModeW,
        ) -> i32;
        fn MonitorFromPoint(pt: Point, dw_flags: u32) -> *mut c_void;
        fn GetMonitorInfoW(h_monitor: *mut c_void, lpmi: *mut MonitorInfoExW) -> i32;
    }

    const MONITOR_DEFAULTTOPRIMARY: u32 = 1;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct MonitorInfoExW {
        cb_size: u32,
        rc_monitor: [i32; 4],
        rc_work: [i32; 4],
        dw_flags: u32,
        sz_device: [u16; 32],
    }

    /// The GDI name (for example `\\.\DISPLAY1`) of the primary monitor.
    fn primary_gdi_name() -> Option<[u16; 32]> {
        let mut info = MonitorInfoExW {
            cb_size: std::mem::size_of::<MonitorInfoExW>() as u32,
            rc_monitor: [0; 4],
            rc_work: [0; 4],
            dw_flags: 0,
            sz_device: [0; 32],
        };
        // SAFETY: the point is passed by value; the info struct is sized in cb_size and lives
        // for the call.
        let ok = unsafe {
            let monitor = MonitorFromPoint(Point { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            !monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0
        };
        ok.then_some(info.sz_device)
    }

    type CreateDxgiFactory1Fn = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
    type D3d12CreateDeviceFn =
        unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> i32;
    type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
    type EnumAdapters1Fn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type EnumOutputsFn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type GetDesc1Fn = unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> i32;
    type GetOutputDescFn = unsafe extern "system" fn(*mut c_void, *mut DxgiOutputDesc) -> i32;
    type CheckFeatureSupportFn =
        unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32;

    /// RAII wrapper for dynamically loaded system DLL handles.
    struct DllGuard(NonNull<c_void>);

    impl DllGuard {
        fn load(name: &str) -> Option<Self> {
            let wide = to_wide_null(OsStr::new(name));
            let handle = unsafe {
                LoadLibraryExW(
                    wide.as_ptr(),
                    ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            NonNull::new(handle).map(Self)
        }

        unsafe fn symbol<F: Copy>(&self, name_nul: &[u8]) -> Option<F> {
            debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*const c_void>());
            let raw = unsafe { GetProcAddress(self.0.as_ptr(), name_nul.as_ptr()) };
            if raw.is_null() {
                None
            } else {
                Some(unsafe { std::mem::transmute_copy::<*const c_void, F>(&raw) })
            }
        }
    }

    impl Drop for DllGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = FreeLibrary(self.0.as_ptr());
            }
        }
    }

    /// RAII wrapper for a raw COM interface pointer that invokes `IUnknown::Release`.
    struct ComPtr(NonNull<c_void>);

    impl ComPtr {
        fn from_raw(ptr: *mut c_void) -> Option<Self> {
            NonNull::new(ptr).map(Self)
        }

        fn as_ptr(&self) -> *mut c_void {
            self.0.as_ptr()
        }

        unsafe fn vtable_fn<F: Copy>(&self, slot: usize) -> F {
            debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*const c_void>());
            unsafe {
                let vtable = *(self.0.as_ptr() as *const *const *const c_void);
                let fn_ptr = *vtable.add(slot);
                std::mem::transmute_copy::<*const c_void, F>(&fn_ptr)
            }
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            unsafe {
                let release: ReleaseFn = self.vtable_fn(2);
                let _ = release(self.0.as_ptr());
            }
        }
    }

    fn to_wide_null(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn utf16_array_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).trim().to_string()
    }

    fn query_free_disk_gb(state_root: &Path) -> Option<f64> {
        let target = nearest_existing_dir(state_root).unwrap_or_else(|| state_root.to_path_buf());
        let wide = to_wide_null(target.as_os_str());
        let mut avail_bytes: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free_bytes: u64 = 0;

        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut avail_bytes,
                &mut total_bytes,
                &mut total_free_bytes,
            )
        };
        if ok == 0 {
            return None;
        }
        Some(avail_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }

    fn query_display_refresh_hz(adapter: &ComPtr) -> f64 {
        let mut adapter_mode_hz = None;
        let mut adapter_exact_hz = None;

        // 1. Prefer the monitor directly attached to the selected GPU adapter.
        let mut output_raw: *mut c_void = ptr::null_mut();
        let hr_out = unsafe {
            let enum_outputs: EnumOutputsFn = adapter.vtable_fn(7);
            enum_outputs(adapter.as_ptr(), 0, &mut output_raw)
        };
        if hr_out >= 0 {
            if let Some(output) = ComPtr::from_raw(output_raw) {
                let mut desc = DxgiOutputDesc::default();
                let hr_desc = unsafe {
                    let get_desc: GetOutputDescFn = output.vtable_fn(7);
                    get_desc(output.as_ptr(), &mut desc)
                };
                if hr_desc >= 0 {
                    adapter_mode_hz = query_devmode_hz(desc.device_name.as_ptr());
                    adapter_exact_hz = query_exact_hz(&desc.device_name, adapter_mode_hz);
                }
            }
        }

        // 2. Fallback for headless/Optimus dGPUs where displays hang off the iGPU: the primary
        // monitor, exact rate first (59.94 stays 59.94), then its whole-Hz display mode.
        let (primary_exact_hz, primary_mode_hz) =
            if adapter_exact_hz.is_none() && adapter_mode_hz.is_none() {
                let mode_hz = query_devmode_hz(ptr::null());
                let exact_hz =
                    primary_gdi_name().and_then(|name| query_exact_hz(&name, mode_hz));
                (exact_hz, mode_hz)
            } else {
                (None, None)
            };

        resolve_display_refresh_hz(
            adapter_exact_hz,
            adapter_mode_hz,
            primary_exact_hz,
            primary_mode_hz,
        )
    }

    /// The exact refresh rate of the active display path shown on `gdi_name` (for example
    /// `\\.\DISPLAY1`). The display mode (DEVMODE) gives whole Hz only: 59 for 59.94.
    fn query_exact_hz(gdi_name: &[u16; 32], mode_hz: Option<f64>) -> Option<f64> {
        use windows_sys::Win32::Devices::Display::{
            DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
            DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
        };
        let name_len = gdi_name.iter().position(|&c| c == 0).unwrap_or(gdi_name.len());
        let wanted = &gdi_name[..name_len];
        if wanted.is_empty() {
            return None;
        }
        let (mut n_paths, mut n_modes) = (0u32, 0u32);
        // SAFETY: both out-pointers are valid u32s.
        if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes) } != 0 {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
        // SAFETY: the arrays hold the element counts passed in; the call may lower them.
        let rc = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut n_paths,
                paths.as_mut_ptr(),
                &mut n_modes,
                modes.as_mut_ptr(),
                ptr::null_mut(),
            )
        };
        if rc != 0 {
            return None;
        }
        paths.truncate(n_paths as usize);
        for path in &paths {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            source.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            source.header.adapterId = path.sourceInfo.adapterId;
            source.header.id = path.sourceInfo.id;
            // SAFETY: the header names the full struct size and type.
            if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
                continue;
            }
            let len = source.viewGdiDeviceName.iter().position(|&c| c == 0).unwrap_or(32);
            if &source.viewGdiDeviceName[..len] == wanted {
                let rate = path.targetInfo.refreshRate;
                // A cloned display has one path per target: try the next if this one disagrees.
                if let Some(hz) = refresh_from_rational(rate.Numerator, rate.Denominator, mode_hz) {
                    return Some(hz);
                }
            }
        }
        None
    }

    pub(super) fn primary_display_size() -> Option<(u32, u32)> {
        let mut dm = DevModeW::default();
        let ok = unsafe { EnumDisplaySettingsW(ptr::null(), ENUM_CURRENT_SETTINGS, &mut dm) };
        (ok != 0 && dm.dm_pels_width > 0 && dm.dm_pels_height > 0)
            .then_some((dm.dm_pels_width, dm.dm_pels_height))
    }

    fn query_devmode_hz(device_name_ptr: *const u16) -> Option<f64> {
        let mut dm = DevModeW::default();
        let ok = unsafe { EnumDisplaySettingsW(device_name_ptr, ENUM_CURRENT_SETTINGS, &mut dm) };
        if ok != 0 && dm.dm_display_frequency > 1 {
            Some(dm.dm_display_frequency as f64)
        } else {
            None
        }
    }

    fn query_d3d12_features(d3d12_dll: &DllGuard, adapter: &ComPtr) -> Option<(u8, String, String)> {
        let create_device: D3d12CreateDeviceFn =
            unsafe { d3d12_dll.symbol(b"D3D12CreateDevice\0") }?;

        let mut device_raw: *mut c_void = ptr::null_mut();
        let hr = unsafe {
            create_device(
                adapter.as_ptr(),
                D3D_FEATURE_LEVEL_11_0,
                &IID_ID3D12DEVICE,
                &mut device_raw,
            )
        };
        if hr < 0 {
            return None;
        }
        let device = ComPtr::from_raw(device_raw)?;
        let check_feature: CheckFeatureSupportFn = unsafe { device.vtable_fn(13) };

        let mut opts = D3d12FeatureDataOptions::default();
        let binding_tier = unsafe {
            let hr_opts = check_feature(
                device.as_ptr(),
                D3D12_FEATURE_D3D12_OPTIONS,
                (&mut opts as *mut D3d12FeatureDataOptions).cast::<c_void>(),
                std::mem::size_of::<D3d12FeatureDataOptions>() as u32,
            );
            if hr_opts >= 0 {
                opts.resource_binding_tier.min(u8::MAX as u32) as u8
            } else {
                0
            }
        };

        let mut opts5 = D3d12FeatureDataOptions5::default();
        let dxr_tier = unsafe {
            let hr_opts5 = check_feature(
                device.as_ptr(),
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&mut opts5 as *mut D3d12FeatureDataOptions5).cast::<c_void>(),
                std::mem::size_of::<D3d12FeatureDataOptions5>() as u32,
            );
            if hr_opts5 >= 0 {
                format_dxr_tier(opts5.raytracing_tier)
            } else {
                "None"
            }
        };

        let mut shader_model_raw = 0u32;
        for candidate in SHADER_MODEL_CANDIDATES {
            let mut sm = D3d12FeatureDataShaderModel {
                highest_shader_model: candidate,
            };
            let hr_sm = unsafe {
                check_feature(
                    device.as_ptr(),
                    D3D12_FEATURE_SHADER_MODEL,
                    (&mut sm as *mut D3d12FeatureDataShaderModel).cast::<c_void>(),
                    std::mem::size_of::<D3d12FeatureDataShaderModel>() as u32,
                )
            };
            if hr_sm >= 0 {
                shader_model_raw = sm.highest_shader_model;
                break;
            }
        }

        Some((
            binding_tier,
            dxr_tier.to_string(),
            format_shader_model(shader_model_raw),
        ))
    }

    pub(super) fn probe_windows_hardware(state_root: &Path) -> HardwareProbe {
        let free_disk_opt = query_free_disk_gb(state_root);

        // Declare DLL guards before COM pointers so Rust's reverse drop order
        // always releases COM interfaces before FreeLibrary runs.
        let Some(dxgi_dll) = DllGuard::load("dxgi.dll") else {
            return fallback_probe(state_root, free_disk_opt);
        };
        let d3d12_dll = DllGuard::load("d3d12.dll");

        let Some(create_factory): Option<CreateDxgiFactory1Fn> =
            (unsafe { dxgi_dll.symbol(b"CreateDXGIFactory1\0") })
        else {
            return fallback_probe(state_root, free_disk_opt);
        };

        let mut factory_raw: *mut c_void = ptr::null_mut();
        let hr_factory = unsafe { create_factory(&IID_IDXGIFACTORY1, &mut factory_raw) };
        let Some(factory) = (if hr_factory >= 0 {
            ComPtr::from_raw(factory_raw)
        } else {
            None
        }) else {
            return fallback_probe(state_root, free_disk_opt);
        };

        let enum_adapters1: EnumAdapters1Fn = unsafe { factory.vtable_fn(12) };
        let mut candidates: Vec<(ComPtr, DxgiAdapterDesc1)> = Vec::new();
        let mut idx = 0u32;

        loop {
            let mut adapter_raw: *mut c_void = ptr::null_mut();
            let hr = unsafe { enum_adapters1(factory.as_ptr(), idx, &mut adapter_raw) };
            if hr == DXGI_ERROR_NOT_FOUND || hr < 0 {
                break;
            }
            if let Some(adapter) = ComPtr::from_raw(adapter_raw) {
                let mut desc = DxgiAdapterDesc1::default();
                let hr_desc = unsafe {
                    let get_desc1: GetDesc1Fn = adapter.vtable_fn(10);
                    get_desc1(adapter.as_ptr(), &mut desc)
                };
                if hr_desc >= 0 && (desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE) == 0 {
                    candidates.push((adapter, desc));
                }
            }
            idx = idx.saturating_add(1);
        }

        if candidates.is_empty() {
            return fallback_probe(state_root, free_disk_opt);
        }

        // Prefer the discrete GPU with the largest dedicated VRAM pool.
        candidates.sort_by(|a, b| {
            b.1.dedicated_video_memory
                .cmp(&a.1.dedicated_video_memory)
        });

        let mut chosen_index = 0usize;
        let mut d3d12_caps: Option<(u8, String, String)> = None;

        if let Some(ref d3d12) = d3d12_dll {
            for (i, (adapter, _)) in candidates.iter().enumerate() {
                if let Some(caps) = query_d3d12_features(d3d12, adapter) {
                    chosen_index = i;
                    d3d12_caps = Some(caps);
                    break;
                }
            }
        }

        let (adapter, desc) = &candidates[chosen_index];
        let adapter_name = utf16_array_to_string(&desc.description);
        let dedicated_vram_mb = (desc.dedicated_video_memory as u64) / (1024 * 1024);
        let (binding_tier, dxr_tier, shader_model) =
            d3d12_caps.unwrap_or_else(|| (0, "None".to_string(), "Unknown".to_string()));
        let display_refresh_hz = query_display_refresh_hz(adapter);

        let (free_disk_gb, disk_space_status) = free_disk_reading(free_disk_opt);

        HardwareProbe {
            adapter_name,
            vendor_id: desc.vendor_id,
            vendor_profile: map_vendor_id(desc.vendor_id).to_string(),
            dedicated_vram_mb,
            vram_tier: classify_vram_tier(dedicated_vram_mb),
            d3d12_resource_binding_tier: binding_tier,
            dxr_tier,
            shader_model,
            display_refresh_hz,
            free_disk_gb,
            disk_space_status,
            state_dir: state_root.to_string_lossy().into_owned(),
            probe_mode: "real_dxgi".to_string(),
            total_ram_mb: query_total_ram_mb(),
        }
    }

    #[cfg(test)]
    pub(super) fn assert_abi_struct_sizes() {
        assert_eq!(std::mem::size_of::<D3d12FeatureDataOptions>(), 60);
        assert_eq!(std::mem::size_of::<D3d12FeatureDataOptions5>(), 12);
        assert_eq!(std::mem::size_of::<D3d12FeatureDataShaderModel>(), 4);
        assert_eq!(std::mem::size_of::<DevModeW>(), 220);
        assert_eq!(std::mem::size_of::<MonitorInfoExW>(), 104);
        assert_eq!(std::mem::size_of::<Point>(), 8);
        assert_eq!(std::mem::size_of::<MemoryStatusEx>(), 64);
        assert_eq!(core::mem::offset_of!(MemoryStatusEx, ull_total_phys), 8);

        assert_eq!(
            core::mem::offset_of!(D3d12FeatureDataOptions, resource_binding_tier),
            16
        );
        assert_eq!(
            core::mem::offset_of!(D3d12FeatureDataOptions5, raytracing_tier),
            8
        );
        assert_eq!(core::mem::offset_of!(DevModeW, dm_display_frequency), 184);

        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<DxgiAdapterDesc1>(), 312);
            assert_eq!(std::mem::size_of::<DxgiOutputDesc>(), 96);
            assert_eq!(
                core::mem::offset_of!(DxgiAdapterDesc1, dedicated_video_memory),
                272
            );
            assert_eq!(core::mem::offset_of!(DxgiAdapterDesc1, flags), 304);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_refresh_returns_zero_when_no_monitor_rate_can_be_read() {
        assert_eq!(
            resolve_display_refresh_hz(Some(239.972), Some(239.0), Some(60.0), Some(60.0)),
            239.972
        );
        assert_eq!(
            resolve_display_refresh_hz(None, Some(144.0), Some(60.0), Some(60.0)),
            144.0
        );
        assert_eq!(
            resolve_display_refresh_hz(None, None, Some(59.94), Some(59.0)),
            59.94
        );
        assert_eq!(
            resolve_display_refresh_hz(None, None, None, Some(60.0)),
            60.0
        );
        assert_eq!(resolve_display_refresh_hz(None, None, None, None), 0.0);
    }

    #[test]
    fn exact_refresh_keeps_fractional_rates_the_whole_hz_mode_drops() {
        // DEVMODE says 59 for a 59.94 Hz mode and 143 for 143.98; the display path's
        // rational rate keeps the fraction.
        assert_eq!(refresh_from_rational(60_000, 1_001, Some(59.0)), Some(59.94));
        assert_eq!(refresh_from_rational(143_981, 1_000, Some(143.0)), Some(143.981));
        assert_eq!(refresh_from_rational(144, 1, Some(144.0)), Some(144.0));
        // No usable rational, or one that disagrees with the mode by over 1 Hz: not used.
        assert_eq!(refresh_from_rational(0, 1, Some(60.0)), None);
        assert_eq!(refresh_from_rational(60, 0, Some(60.0)), None);
        assert_eq!(refresh_from_rational(120, 1, Some(60.0)), None);
        assert_eq!(refresh_from_rational(165, 1, None), Some(165.0));
    }

    #[test]
    fn maps_known_and_unknown_pci_vendor_ids() {
        assert_eq!(map_vendor_id(0x10DE), "nvidia-rtx");
        assert_eq!(map_vendor_id(0x1002), "amd-rdna");
        assert_eq!(map_vendor_id(0x8086), "intel-arc");
        assert_eq!(map_vendor_id(0x1414), "unknown"); // Microsoft Basic Render Driver
        assert_eq!(map_vendor_id(0x0000), "unknown");
    }

    #[test]
    fn classifies_vram_tiers_with_wddm_reservation_margin() {
        assert_eq!(classify_vram_tier(128), VramTier::Low);
        assert_eq!(classify_vram_tier(2_048), VramTier::Low);
        assert_eq!(classify_vram_tier(3_950), VramTier::Entry); // 4 GiB card
        assert_eq!(classify_vram_tier(5_980), VramTier::Entry); // 6 GiB card
        assert_eq!(classify_vram_tier(8_017), VramTier::Mid);   // 8 GiB desktop GPU
        assert_eq!(classify_vram_tier(11_980), VramTier::High); // 12 GiB card
        assert_eq!(classify_vram_tier(15_950), VramTier::Ultra); // 16 GiB card
        assert_eq!(classify_vram_tier(24_150), VramTier::Ultra); // 24 GiB card
    }

    #[test]
    fn formats_dxr_and_shader_model_values() {
        assert_eq!(format_dxr_tier(0), "None");
        assert_eq!(format_dxr_tier(10), "1.0");
        assert_eq!(format_dxr_tier(11), "1.1");
        assert_eq!(format_dxr_tier(12), "1.1"); // Tier 1.2 superset maps cleanly to 1.1 contract
        assert_eq!(format_shader_model(0x51), "5.1");
        assert_eq!(format_shader_model(0x66), "6.6");
        assert_eq!(format_shader_model(0x68), "6.8");
        assert_eq!(format_shader_model(0), "Unknown");
    }

    #[test]
    fn evaluates_free_disk_space_thresholds() {
        assert_eq!(evaluate_free_disk_gb(f64::NAN), DiskSpaceStatus::Unknown);
        assert_eq!(evaluate_free_disk_gb(-1.0), DiskSpaceStatus::Unknown);
        assert_eq!(evaluate_free_disk_gb(0.0), DiskSpaceStatus::Insufficient);
        assert_eq!(evaluate_free_disk_gb(0.99), DiskSpaceStatus::Insufficient);
        // Same line as Preflight in tools/hostProbeAdapter.mjs: under 2 GiB blocks.
        assert_eq!(evaluate_free_disk_gb(1.99), DiskSpaceStatus::Insufficient);
        assert_eq!(evaluate_free_disk_gb(2.0), DiskSpaceStatus::Low);
        assert_eq!(evaluate_free_disk_gb(4.99), DiskSpaceStatus::Low);
        assert_eq!(evaluate_free_disk_gb(5.0), DiskSpaceStatus::Sufficient);
        assert_eq!(evaluate_free_disk_gb(512.4), DiskSpaceStatus::Sufficient);
    }

    #[test]
    fn free_disk_is_classified_before_it_is_rounded_for_display() {
        const MIB: f64 = 1.0 / 1024.0;
        // 2 GiB minus 1 MiB is under the 2 GiB line: it blocks, and is not shown as 2.00.
        assert_eq!(free_disk_reading(Some(2.0 - MIB)), (1.99, DiskSpaceStatus::Insufficient));
        // 5 GiB minus 1 MiB is still Low, not promoted to Sufficient.
        assert_eq!(free_disk_reading(Some(5.0 - MIB)), (4.99, DiskSpaceStatus::Low));
        assert_eq!(free_disk_reading(Some(2.0)), (2.0, DiskSpaceStatus::Low));
        assert_eq!(free_disk_reading(Some(250.5)), (250.5, DiskSpaceStatus::Sufficient));
        assert_eq!(free_disk_reading(None), (0.0, DiskSpaceStatus::Unknown));
    }

    #[test]
    fn a_relative_state_dir_override_is_resolved_against_the_decks_working_folder() {
        // The Runtime starts in its own folder, so a relative path must reach it already resolved.
        let cwd = std::env::temp_dir().join("deck-cwd");
        let fallback = Path::new("/tmp/NoHitch");
        assert_eq!(resolve_state_dir_from(Some("state"), None, fallback, Some(&cwd)), cwd.join("state"));
        assert_eq!(
            resolve_state_dir_from(Some(r".\state\deck"), None, fallback, Some(&cwd)),
            cwd.join(r".\state\deck")
        );
        // An absolute override is kept as it is.
        let absolute = std::env::temp_dir().join("NoHitchState");
        let absolute_text = absolute.to_string_lossy().into_owned();
        assert_eq!(resolve_state_dir_from(Some(&absolute_text), None, fallback, Some(&cwd)), absolute);
    }

    #[test]
    fn resolves_state_dir_priority_order() {
        let platform_default = Path::new("/default/NoHitch");
        let fallback = Path::new("/tmp/NoHitch");

        assert_eq!(
            resolve_state_dir_from(Some("/custom/nohitch"), Some(platform_default), fallback, None),
            PathBuf::from("/custom/nohitch")
        );
        // Blank NOHITCH_STATE_DIR falls through to the platform folder. The legacy
        // KEROSENE_STATE_DIR is not read: the Runtime never writes there.
        assert_eq!(
            resolve_state_dir_from(Some("   "), Some(platform_default), fallback, None),
            PathBuf::from("/default/NoHitch")
        );
        assert_eq!(
            resolve_state_dir_from(None, Some(platform_default), fallback, None),
            PathBuf::from("/default/NoHitch")
        );
        assert_eq!(
            resolve_state_dir_from(None, None, fallback, None),
            PathBuf::from("/tmp/NoHitch")
        );
    }

    #[test]
    fn finds_nearest_existing_ancestor_for_missing_state_dir() {
        let existing = std::env::temp_dir();
        let nested_missing = existing.join("nohitch_missing_a").join("nested_b");
        let resolved = nearest_existing_dir(&nested_missing).expect("temp_dir must exist");
        assert!(resolved.is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn windows_dxgi_abi_and_real_probe_smoke() {
        win32_dxgi::assert_abi_struct_sizes();
        let probe = probe_hardware();
        assert!(probe.probe_mode == "real_dxgi" || probe.probe_mode == "fallback");
        // 0.0 means no display rate could be read (a PC with no readable display).
        assert!(probe.display_refresh_hz >= 0.0);
        if probe.probe_mode == "real_dxgi" {
            assert!(!probe.adapter_name.is_empty());
            assert_ne!(probe.vendor_id, 0);
            assert!(probe.free_disk_gb >= 0.0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_reports_nonzero_total_system_ram() {
        let ram_mb = query_total_ram_mb();
        assert!(ram_mb > 0, "GlobalMemoryStatusEx returned no RAM");
        // Physical RAM in MiB: at least 512 MiB and below 64 TiB on any real Windows PC.
        assert!((512..64 * 1024 * 1024).contains(&ram_mb));
        let probe = probe_hardware();
        assert!(probe.total_ram_mb > 0);
        let fallback = fallback_probe(Path::new("."), None);
        assert_eq!(fallback.total_ram_mb, ram_mb);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_reports_zero_total_system_ram() {
        assert_eq!(query_total_ram_mb(), 0);
        assert_eq!(fallback_probe(Path::new("."), None).total_ram_mb, 0);
    }
}
