//! NVIDIA Streamline (`sl.interposer.dll` and its plugins): DLSS frame
//! generation, generated, presented and paced by Streamline itself, with
//! Reflex through Streamline as DLSS-G requires. It is how the layer does
//! DLSS frame generation ([`crate::dlssfg`]); pacing generated frames is
//! what Streamline is for, and the layer has no pacing of its own for them.
//!
//! Set up at the start of every run whose folder has the files, on a card
//! and driver that support DLSS frame generation: Streamline has to be
//! there before the swap chain is made, which is then made through
//! Streamline's factory and is Streamline's proxy (Present, GetBuffer,
//! ResizeBuffers and GetCurrentBackBufferIndex go through it), with frame
//! generation on or off. The integration is Streamline's "manual hooking":
//! the device and queues stay the system's; only the factory, and through
//! it the swap chain, are Streamline's. Where it is not set up (no files,
//! another card, an old driver) the swap chain is the system's, Reflex is
//! the driver's own ([`crate::reflex`]) and DLSS frame generation is not
//! offered.
//!
//! The files are looked for in `LARP_STREAMLINE_DIR`, else in the folder
//! `streamline` beside the program: `sl.interposer.dll` (its signature is
//! checked before it is loaded; it checks its plugins' itself), `sl.common`,
//! `sl.dlss_g`, `sl.reflex`, `sl.pcl` and the model `nvngx_dlssg.dll`.
//! Streamline sets NVIDIA's NGX up in the process with its plugin folders as
//! NGX's model folders, and the layer's own NGX set-up for DLSS upscaling
//! ([`crate::dlss`]) then finds its model only there: with Streamline up and
//! `nvngx_dlss.dll` in `LARP_DLSS_PATH` alone, NGX answers "feature not
//! found" (0xBAD00004). So `LARP_DLSS_PATH` is Streamline's second plugin
//! folder, after its own.
//!
//! Per frame of the title, at its present (`crate::dlssfg`): its camera as
//! Streamline's constants, its depth and motion vectors (the layer's copies
//! of them) and, where the title lays its interface over its picture as
//! planes of their own, its picture without them as the HUD-less colour,
//! tagged on a list of ours that runs before the present; then the present,
//! which Streamline turns into the title's frame and the generated ones,
//! each shown at its time. The frame's number is the one Reflex's markers
//! carry ([`crate::reflex`]), so the constants and the present match.

use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::IDXGIFactory2;
use windows::core::Interface;

/// Streamline 2.14.16, the SDK these structures are from.
const SDK_VERSION: u64 = (2 << 48) | (14 << 32) | (16 << 16) | 0xfedc;

const FEATURE_REFLEX: u32 = 3;
const FEATURE_PCL: u32 = 4;
const FEATURE_DLSS_G: u32 = 1000;

/// `PreferenceFlags`.
const DISABLE_CL_STATE_TRACKING: u64 = 1 << 0;
const USE_MANUAL_HOOKING: u64 = 1 << 2;
/// Needed for slSetTagForFrame (tags by frame token); without it every tag is refused.
const USE_FRAME_BASED_RESOURCE_TAGGING: u64 = 1 << 7;

const BUFFER_DEPTH: u32 = 0;
const BUFFER_MOTION_VECTORS: u32 = 1;
const BUFFER_HUDLESS: u32 = 2;

/// `ResourceLifecycle::eOnlyValidNow`: Streamline copies the resource on
/// the list it is tagged with.
pub(crate) const ONLY_VALID_NOW: u32 = 0;
/// `ResourceLifecycle::eValidUntilPresent`: Streamline reads the resource
/// directly at `Present` without allocating a volatile clone.
pub(crate) const VALID_UNTIL_PRESENT: u32 = 1;

/// `DLSSGFlags::eRetainResourcesWhenOff`.
const RETAIN_RESOURCES_WHEN_OFF: u32 = 1 << 3;

const INVALID_FLOAT: f32 = f32::MAX;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid(u32, u16, u16, [u8; 8]);

/// `sl::BaseStructure`.
#[repr(C)]
struct Base {
    next: *mut c_void,
    kind: Guid,
    version: usize,
}

impl Base {
    const fn new(kind: Guid, version: usize) -> Self {
        Base { next: std::ptr::null_mut(), kind, version }
    }
}

#[repr(C)]
struct Preferences {
    base: Base,
    show_console: bool,
    log_level: u32,
    paths_to_plugins: *const *const u16,
    num_paths_to_plugins: u32,
    path_to_logs_and_data: *const u16,
    allocate_callback: *const c_void,
    release_callback: *const c_void,
    log_message_callback: Option<unsafe extern "C" fn(u32, *const c_char)>,
    flags: u64,
    features_to_load: *const u32,
    num_features_to_load: u32,
    application_id: u32,
    engine: u32,
    engine_version: *const c_char,
    project_id: *const c_char,
    render_api: u32,
}

/// `sl::AdapterInfo`.
#[repr(C)]
struct AdapterInfo {
    base: Base,
    device_luid: *mut u8,
    device_luid_size_in_bytes: u32,
    vk_physical_device: *mut c_void,
}

#[repr(C)]
struct Viewport {
    base: Base,
    value: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Extent {
    pub top: u32,
    pub left: u32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
struct Resource {
    base: Base,
    kind: u8,
    native: *mut c_void,
    memory: *mut c_void,
    view: *mut c_void,
    state: u32,
    width: u32,
    height: u32,
    native_format: u32,
    mip_levels: u32,
    array_layers: u32,
    gpu_virtual_address: u64,
    flags: u32,
    usage: u32,
    internal_flags: u16,
    reserved: u16,
}

impl Resource {
    /// A place for no resource, past the tags given (never read).
    fn untagged() -> Resource {
        // SAFETY: integers and raw pointers only (`Base` too), for which all
        // zeros is a value: null pointers, zero sizes.
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
struct ResourceTag {
    base: Base,
    resource: *mut Resource,
    kind: u32,
    lifecycle: u32,
    extent: Extent,
}

/// The buffer kinds [`tag`] gives at a present, in order, and how many of
/// them: depth and motion vectors always, the HUD-less picture when there is
/// one.
fn tagged(hudless: bool) -> ([u32; 3], u32) {
    ([BUFFER_DEPTH, BUFFER_MOTION_VECTORS, BUFFER_HUDLESS], 2 + u32::from(hudless))
}

/// `sl::Constants` (version 2). Matrices are row-major, without jitter.
#[repr(C)]
pub(crate) struct Constants {
    base: Base,
    pub view_to_clip: [[f32; 4]; 4],
    pub clip_to_view: [[f32; 4]; 4],
    pub clip_to_lens_clip: [[f32; 4]; 4],
    pub clip_to_prev_clip: [[f32; 4]; 4],
    pub prev_clip_to_clip: [[f32; 4]; 4],
    /// In render pixels.
    pub jitter: [f32; 2],
    pub mvec_scale: [f32; 2],
    pub pinhole_offset: [f32; 2],
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    pub near: f32,
    pub far: f32,
    /// Vertical, radians.
    pub fov: f32,
    pub aspect: f32,
    motion_vectors_invalid_value: f32,
    pub depth_inverted: u8,
    pub camera_motion_included: u8,
    pub motion_vectors_3d: u8,
    pub reset: u8,
    pub orthographic: u8,
    pub motion_vectors_dilated: u8,
    pub motion_vectors_jittered: u8,
    pub min_relative_linear_depth_object_separation: f32,
}

impl Default for Constants {
    fn default() -> Self {
        let identity = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        Constants {
            base: Base::new(Guid(0xdcd35ad7, 0x4e4a, 0x4bad, [0xa9, 0x0c, 0xe0, 0xc4, 0x9e, 0xb2, 0x3a, 0xfe]), 2),
            view_to_clip: identity,
            clip_to_view: identity,
            clip_to_lens_clip: identity,
            clip_to_prev_clip: identity,
            prev_clip_to_clip: identity,
            jitter: [0.0; 2],
            mvec_scale: [1.0; 2],
            pinhole_offset: [0.0; 2],
            position: [0.0; 3],
            up: [0.0, 1.0, 0.0],
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 0.0, 1.0],
            near: INVALID_FLOAT,
            far: INVALID_FLOAT,
            fov: INVALID_FLOAT,
            aspect: INVALID_FLOAT,
            motion_vectors_invalid_value: INVALID_FLOAT,
            depth_inverted: 0,
            camera_motion_included: 1,
            motion_vectors_3d: 0,
            reset: 0,
            orthographic: 0,
            motion_vectors_dilated: 0,
            motion_vectors_jittered: 0,
            min_relative_linear_depth_object_separation: 40.0,
        }
    }
}

/// `sl::DLSSGOptions` (version 5).
#[repr(C)]
struct DlssgOptions {
    base: Base,
    mode: u32,
    num_frames_to_generate: u32,
    flags: u32,
    dynamic_res_width: u32,
    dynamic_res_height: u32,
    num_back_buffers: u32,
    mvec_depth_width: u32,
    mvec_depth_height: u32,
    color_width: u32,
    color_height: u32,
    color_buffer_format: u32,
    mvec_buffer_format: u32,
    depth_buffer_format: u32,
    hudless_buffer_format: u32,
    ui_buffer_format: u32,
    on_error_callback: *const c_void,
    reserved15: u8,
    queue_parallelism_mode: u32,
    enable_user_interface_recomposition: u8,
    dynamic_target_frame_rate: f32,
}

/// `sl::DLSSGState` (version 4).
#[repr(C)]
struct DlssgState {
    base: Base,
    estimated_vram_usage_in_bytes: u64,
    status: u32,
    min_width_or_height: u32,
    num_frames_actually_presented: u32,
    num_frames_to_generate_max: u32,
    reserved4: u8,
    is_vsync_support_available: u8,
    inputs_processing_completion_fence: *mut c_void,
    last_present_inputs_processing_completion_fence_value: u64,
    is_dynamic_mfg_supported: u8,
}

/// `sl::ReflexOptions`.
#[repr(C)]
struct ReflexOptions {
    base: Base,
    mode: u32,
    frame_limit_us: u32,
    use_markers_to_optimize: bool,
    virtual_key: u16,
    id_thread: u32,
}

/// `sl::ReflexReport` (version 1).
#[repr(C)]
struct ReflexReport {
    base: Base,
    frame_id: u64,
    input_sample_time: u64,
    sim_start_time: u64,
    sim_end_time: u64,
    render_submit_start_time: u64,
    render_submit_end_time: u64,
    present_start_time: u64,
    present_end_time: u64,
    driver_start_time: u64,
    driver_end_time: u64,
    os_render_queue_start_time: u64,
    os_render_queue_end_time: u64,
    gpu_render_start_time: u64,
    gpu_render_end_time: u64,
    gpu_active_render_time_us: u32,
    gpu_frame_time_us: u32,
}

impl ReflexReport {
    const fn new() -> Self {
        Self {
            base: Base::new(Guid(0x0d569b37, 0xa1c8, 0x4453, [0xbe, 0x4d, 0x40, 0xf4, 0xde, 0x57, 0x95, 0x2b]), 1),
            frame_id: 0,
            input_sample_time: 0,
            sim_start_time: 0,
            sim_end_time: 0,
            render_submit_start_time: 0,
            render_submit_end_time: 0,
            present_start_time: 0,
            present_end_time: 0,
            driver_start_time: 0,
            driver_end_time: 0,
            os_render_queue_start_time: 0,
            os_render_queue_end_time: 0,
            gpu_render_start_time: 0,
            gpu_render_end_time: 0,
            gpu_active_render_time_us: 0,
            gpu_frame_time_us: 0,
        }
    }
}

/// `sl::ReflexReport2` (version 1).
#[repr(C)]
struct ReflexReport2 {
    base: Base,
    camera_constructed_time: u64,
    cross_adapter_copy_time_us: u32,
}

impl ReflexReport2 {
    const fn new() -> Self {
        Self {
            base: Base::new(Guid(0x68bb0632, 0x5e1c, 0x402b, [0x89, 0x9d, 0xb4, 0x9f, 0x63, 0x3c, 0x56, 0xc2]), 1),
            camera_constructed_time: 0,
            cross_adapter_copy_time_us: 0,
        }
    }
}

/// `sl::ReflexState` (version 2).
#[repr(C)]
struct ReflexState {
    base: Base,
    low_latency_available: bool,
    latency_report_available: bool,
    stats_window_message: u32,
    frame_report: [ReflexReport; 64],
    flash_indicator_driver_controlled: bool,
    frame_report2: [ReflexReport2; 64],
}

impl ReflexState {
    fn boxed() -> Box<Self> {
        Box::new(Self {
            base: Base::new(Guid(0xf0bb5985, 0xdaf9, 0x4728, [0xb2, 0xfd, 0xae, 0x80, 0xa2, 0xbd, 0x79, 0x89]), 2),
            low_latency_available: false,
            latency_report_available: false,
            stats_window_message: 0,
            frame_report: [const { ReflexReport::new() }; 64],
            flash_indicator_driver_controlled: false,
            frame_report2: [const { ReflexReport2::new() }; 64],
        })
    }
}

const _: () = {
    assert!(size_of::<Base>() == 32);
    assert!(size_of::<Preferences>() == 144);
    assert!(size_of::<Viewport>() == 40);
    assert!(size_of::<AdapterInfo>() == 56);
    assert!(size_of::<Resource>() == 112);
    assert!(size_of::<ResourceTag>() == 64);
    assert!(size_of::<Constants>() == 456);
    assert!(size_of::<DlssgOptions>() == 120);
    assert!(size_of::<DlssgState>() == 88);
    assert!(size_of::<ReflexOptions>() == 48);
    assert!(size_of::<ReflexReport>() == 152);
    assert!(size_of::<ReflexReport2>() == 48);
    assert!(size_of::<ReflexState>() == 12848);
};

type Token = *const c_void;

struct Api {
    upgrade_interface: unsafe extern "C" fn(*mut *mut c_void) -> i32,
    new_frame_token: unsafe extern "C" fn(*mut Token, *const u32) -> i32,
    set_constants: unsafe extern "C" fn(*const Constants, Token, *const Viewport) -> i32,
    set_tag_for_frame: unsafe extern "C" fn(Token, *const Viewport, *const ResourceTag, u32, *mut c_void) -> i32,
    dlssg_set_options: unsafe extern "C" fn(*const Viewport, *const DlssgOptions) -> i32,
    dlssg_get_state: unsafe extern "C" fn(*const Viewport, *mut DlssgState, *const DlssgOptions) -> i32,
    reflex_set_options: unsafe extern "C" fn(*const ReflexOptions) -> i32,
    reflex_get_state: Option<unsafe extern "C" fn(*mut ReflexState) -> i32>,
    reflex_sleep: unsafe extern "C" fn(Token) -> i32,
    pcl_set_marker: unsafe extern "C" fn(u32, Token) -> i32,
}

// SAFETY: function pointers into a library loaded for the whole run.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

/// Whether Streamline is set up: the swap chain is its proxy, Reflex goes
/// through it and DLSS frame generation is there.
pub fn active() -> bool {
    matches!(API.get(), Some(Ok(_)))
}

fn api() -> Option<&'static Api> {
    API.get()?.as_ref().ok()
}

/// For the settings menu and the log: why Streamline is not set up, if it
/// is not.
pub fn status() -> Option<String> {
    match API.get() {
        Some(Err(why)) => Some(why.clone()),
        _ => None,
    }
}

/// Sets Streamline up for `device`: right after the host device is made,
/// before any swap chain.
pub(crate) fn init(device: &ID3D12Device) {
    let found = API.get_or_init(|| load(device));
    match found {
        Ok(_) => tracing::info!(
            "Streamline: on; DLSS frame generation and Reflex go through it, the swap chain is its proxy"
        ),
        Err(why) => tracing::info!(
            "Streamline: not set up ({why}); no DLSS frame generation, Reflex is the driver's own, the swap chain \
             the system's"
        ),
    }
}

/// The folder of Streamline's files.
fn folder() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("LARP_STREAMLINE_DIR").filter(|d| !d.is_empty()) {
        return Some(dir.into());
    }
    Some(std::env::current_exe().ok()?.parent()?.join("streamline"))
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(Some(0)).collect()
}

unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: Streamline's terminated message, for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    match kind {
        2 => tracing::error!("Streamline: {text}"),
        1 => tracing::warn!("Streamline: {text}"),
        _ => tracing::debug!("Streamline: {text}"),
    }
}

fn load(device: &ID3D12Device) -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let dir = folder().ok_or("no folder for its files")?;
    let interposer = dir.join("sl.interposer.dll");
    if !interposer.is_file() {
        return Err(format!("no {}", interposer.display()));
    }
    verify_signature(&interposer)?;
    let path = wide(interposer.as_os_str());
    // SAFETY: a terminated full path to a signed library.
    let module = unsafe { LoadLibraryW(path.as_ptr()) };
    if module.is_null() {
        return Err(format!("{} would not load", interposer.display()));
    }
    let export = |name: &CStr| {
        // SAFETY: a loaded module and a terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *mut c_void)
            .ok_or_else(|| format!("sl.interposer.dll has no {}", name.to_string_lossy()))
    };
    type Init = unsafe extern "C" fn(*const Preferences, u64) -> i32;
    type SetDevice = unsafe extern "C" fn(*mut c_void) -> i32;
    type FeatureFunction = unsafe extern "C" fn(u32, *const c_char, *mut *mut c_void) -> i32;
    type FeatureSupported = unsafe extern "C" fn(u32, *const AdapterInfo) -> i32;
    type Shutdown = unsafe extern "C" fn() -> i32;
    // SAFETY: each export is Streamline's function of that name, with its
    // signature from the SDK's `sl_core_api.h`.
    let (sl_init, shutdown, supported, set_device, feature_function, upgrade_interface, new_frame_token, set_constants, set_tag_for_frame) = unsafe {
        (
            std::mem::transmute::<*mut c_void, Init>(export(c"slInit")?),
            std::mem::transmute::<*mut c_void, Shutdown>(export(c"slShutdown")?),
            std::mem::transmute::<*mut c_void, FeatureSupported>(export(c"slIsFeatureSupported")?),
            std::mem::transmute::<*mut c_void, SetDevice>(export(c"slSetD3DDevice")?),
            std::mem::transmute::<*mut c_void, FeatureFunction>(export(c"slGetFeatureFunction")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut *mut c_void) -> i32>(export(c"slUpgradeInterface")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Token, *const u32) -> i32>(export(c"slGetNewFrameToken")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const Constants, Token, *const Viewport) -> i32>(export(
                c"slSetConstants",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Token, *const Viewport, *const ResourceTag, u32, *mut c_void) -> i32>(
                export(c"slSetTagForFrame")?,
            ),
        )
    };
    // Kept for the run: Streamline may read the preferences' strings later.
    // Its own folder first, then DLSS's (the module's comment).
    let dlss = std::env::var_os("LARP_DLSS_PATH").filter(|p| !p.is_empty());
    let paths: &'static [*const u16] = Box::leak(
        std::iter::once(dir.as_os_str())
            .chain(dlss.as_deref())
            .map(|p| Box::leak(wide(p).into_boxed_slice()).as_ptr())
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let features: &'static [u32; 3] = &[FEATURE_DLSS_G, FEATURE_REFLEX, FEATURE_PCL];
    let preferences = Preferences {
        base: Base::new(Guid(0x1ca10965, 0xbf8e, 0x432b, [0x8d, 0xa1, 0x67, 0x16, 0xd8, 0x79, 0xfb, 0x14]), 1),
        show_console: false,
        log_level: 1,
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: paths.len() as u32,
        path_to_logs_and_data: std::ptr::null(),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        // No over-the-air updates: only the signed files in the folder.
        flags: USE_MANUAL_HOOKING | DISABLE_CL_STATE_TRACKING | USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: 0,
        engine_version: c"1.0".as_ptr(),
        project_id: c"6f1a7c9e-2b54-4d3f-9a1e-7c2d5b8e4f31".as_ptr(),
        render_api: 1,
    };
    // SAFETY: preferences of the SDK's layout, alive for the call (its
    // pointers for the run).
    let result = unsafe { sl_init(&preferences, SDK_VERSION) };
    if result != 0 {
        return Err(format!("slInit: result {result} (sl_result.h)"));
    }
    // From here Streamline is initialised: all of it is there, or it is
    // shut down again and the run goes on without it.
    let set_up = || -> Result<Api, String> {
        // Frame generation on this card, system and driver, before anything
        // is made for it: the card the host device is on.
        // SAFETY: the host device.
        let mut luid = unsafe { device.GetAdapterLuid() };
        let adapter = AdapterInfo {
            base: Base::new(Guid(0x0677315f, 0xa746, 0x4492, [0x9f, 0x42, 0xcb, 0x61, 0x42, 0xc9, 0xc3, 0xd4]), 1),
            device_luid: std::ptr::from_mut(&mut luid).cast(),
            device_luid_size_in_bytes: size_of_val(&luid) as u32,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: an adapter description of the SDK's layout, alive for the call.
        let result = unsafe { supported(FEATURE_DLSS_G, &adapter) };
        if result != 0 {
            return Err(format!(
                "DLSS frame generation is not supported here: slIsFeatureSupported result {result} (sl_result.h: 2 the \
                 driver is too old, 3 the system is, 4 hardware-accelerated GPU scheduling is off, 6 or 7 not on this \
                 card)"
            ));
        }
        // SAFETY: the host device, which lives as long as the process.
        let result = unsafe { set_device(device.as_raw()) };
        if result != 0 {
            return Err(format!("slSetD3DDevice: result {result}"));
        }
        let function = |feature: u32, name: &CStr| {
            let mut f = std::ptr::null_mut();
            // SAFETY: a feature number, a terminated name and the out pointer.
            let result = unsafe { feature_function(feature, name.as_ptr(), &mut f) };
            if result != 0 || f.is_null() {
                Err(format!("{}: result {result} (is its plugin in the folder?)", name.to_string_lossy()))
            } else {
                Ok(f)
            }
        };
        // SAFETY: each is the feature's function of that name, with its
        // signature from the SDK's `sl_dlss_g.h`, `sl_reflex.h` and `sl_pcl.h`.
        let api = unsafe {
            Api {
                upgrade_interface,
                new_frame_token,
                set_constants,
                set_tag_for_frame,
                dlssg_set_options: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const Viewport, *const DlssgOptions) -> i32>(
                    function(FEATURE_DLSS_G, c"slDLSSGSetOptions")?,
                ),
                dlssg_get_state: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*const Viewport, *mut DlssgState, *const DlssgOptions) -> i32,
                >(function(FEATURE_DLSS_G, c"slDLSSGGetState")?),
                reflex_set_options: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const ReflexOptions) -> i32>(function(
                    FEATURE_REFLEX,
                    c"slReflexSetOptions",
                )?),
                reflex_get_state: function(FEATURE_REFLEX, c"slReflexGetState")
                    .ok()
                    .map(|f| std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut ReflexState) -> i32>(f)),
                reflex_sleep: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Token) -> i32>(function(
                    FEATURE_REFLEX,
                    c"slReflexSleep",
                )?),
                pcl_set_marker: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32, Token) -> i32>(function(
                    FEATURE_PCL,
                    c"slPCLSetMarker",
                )?),
            }
        };
        Ok(api)
    };
    let api = set_up();
    if api.is_err() {
        // SAFETY: Streamline's own shutdown, after its init; nothing of ours holds anything of it.
        unsafe { shutdown() };
    }
    api
}

/// Checks the Authenticode signature of `path` (`WinVerifyTrust`, no
/// prompt, no revocation lookup).
fn verify_signature(path: &std::path::Path) -> Result<(), String> {
    #[repr(C)]
    struct FileInfo {
        size: u32,
        path: *const u16,
        file: *mut c_void,
        subject: *const Guid,
    }
    #[repr(C)]
    struct TrustData {
        size: u32,
        policy_callback_data: *mut c_void,
        sip_client_data: *mut c_void,
        ui_choice: u32,
        revocation_checks: u32,
        union_choice: u32,
        file: *mut FileInfo,
        state_action: u32,
        state_data: *mut c_void,
        url_reference: *const u16,
        provider_flags: u32,
        ui_context: u32,
        signature_settings: *mut c_void,
    }
    #[link(name = "wintrust")]
    unsafe extern "system" {
        fn WinVerifyTrust(window: *mut c_void, action: *const Guid, data: *mut TrustData) -> i32;
    }
    const GENERIC_VERIFY_V2: Guid = Guid(0x00aac56b, 0xcd44, 0x11d0, [0x8c, 0xc2, 0x00, 0xc0, 0x4f, 0xc2, 0x95, 0xee]);
    let name = wide(path.as_os_str());
    let mut file = FileInfo { size: size_of::<FileInfo>() as u32, path: name.as_ptr(), file: std::ptr::null_mut(), subject: std::ptr::null() };
    let mut data = TrustData {
        size: size_of::<TrustData>() as u32,
        policy_callback_data: std::ptr::null_mut(),
        sip_client_data: std::ptr::null_mut(),
        ui_choice: 2,        // WTD_UI_NONE
        revocation_checks: 0, // WTD_REVOKE_NONE
        union_choice: 1,     // WTD_CHOICE_FILE
        file: &mut file,
        state_action: 1, // WTD_STATEACTION_VERIFY
        state_data: std::ptr::null_mut(),
        url_reference: std::ptr::null(),
        provider_flags: 0x10, // WTD_REVOCATION_CHECK_NONE
        ui_context: 0,
        signature_settings: std::ptr::null_mut(),
    };
    // SAFETY: structures of the layouts `wintrust.h` gives, alive for the
    // calls; the state is closed again.
    let status = unsafe {
        let status = WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        data.state_action = 2; // WTD_STATEACTION_CLOSE
        WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        status
    };
    if status != 0 {
        return Err(format!("{} is not validly signed (WinVerifyTrust {:#010x})", path.display(), status as u32));
    }
    Ok(())
}

/// `factory` as Streamline's proxy, through which the swap chain is made;
/// `None` without Streamline or if it refused.
pub(crate) fn upgrade_factory(factory: &IDXGIFactory2) -> Option<IDXGIFactory2> {
    let api = api()?;
    // The proxy takes over this reference.
    let mut raw = factory.clone().into_raw();
    // SAFETY: a DXGI factory's pointer with a reference of its own.
    let result = unsafe { (api.upgrade_interface)(&mut raw) };
    // SAFETY: on success the proxy, else the factory, each with that reference.
    let upgraded = unsafe { IDXGIFactory2::from_raw(raw) };
    if result != 0 {
        tracing::error!(result, "Streamline: slUpgradeInterface refused the factory; the swap chain is the system's and DLSS frame generation shows no frames of its own");
        return None;
    }
    Some(upgraded)
}

/// Serialises `slGetNewFrameToken` + immediate token dereferences across the
/// update thread and the submit/present thread: Streamline stores frame tokens
/// in a 6-slot global ring (`MAX_FRAMES_IN_FLIGHT = 6`), so interleaved calls
/// with different frame numbers can overwrite a slot in place while another
/// thread is reading `*token`.
static TOKEN_LOCK: Mutex<()> = Mutex::new(());

fn token_locked(api: &Api, frame: u64) -> Option<Token> {
    let index = frame as u32;
    let mut token: Token = std::ptr::null();
    // SAFETY: the out pointer and the frame's number.
    let result = unsafe { (api.new_frame_token)(&mut token, &index) };
    (result == RESULT_OK && !token.is_null()).then_some(token)
}

fn viewport() -> Viewport {
    Viewport { base: Base::new(Guid(0x171b6435, 0x9b3c, 0x4fc8, [0x99, 0x94, 0xfb, 0xe5, 0x25, 0x69, 0xaa, 0xa4]), 1), value: 0 }
}

/// Results other than success, said once each per call.
fn said(call: &'static str, result: i32) {
    static SAID: Mutex<Vec<(&str, i32)>> = Mutex::new(Vec::new());
    if result == RESULT_OK {
        return;
    }
    let mut seen = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(call, result)) {
        seen.push((call, result));
        let name = result_name(result);
        if result == RESULT_WARN_OUT_OF_VRAM {
            tracing::warn!(
                result,
                name,
                "Streamline: {call} returned {name} (VRAM budget tight; keeping DLSS-G state and continuing; said once)"
            );
        } else {
            tracing::warn!(result, name, "Streamline: {call} did not succeed (sl_result.h; said once per result)");
        }
    }
}

/// `sl::Result::eOk`.
pub(crate) const RESULT_OK: i32 = 0;
/// `sl::Result::eWarnOutOfVRAM` (`sl_result.h`): non-fatal warning;
/// `slDLSSGGetState` still populates `state` and `slDLSSGSetOptions` applies.
pub(crate) const RESULT_WARN_OUT_OF_VRAM: i32 = 39;

pub(crate) const fn is_ok_or_vram_warn(result: i32) -> bool {
    result == RESULT_OK || result == RESULT_WARN_OUT_OF_VRAM
}

pub(crate) fn result_name(result: i32) -> &'static str {
    match result {
        0 => "eOk",
        1 => "eErrorIO",
        2 => "eErrorDriverOutOfDate",
        3 => "eErrorOSOutOfDate",
        4 => "eErrorOSDisabledHWS",
        5 => "eErrorDeviceNotCreated",
        6 => "eErrorNoSupportedAdapterFound",
        7 => "eErrorAdapterNotSupported",
        8 => "eErrorNoPlugins",
        13 => "eErrorNVAPI",
        14 => "eErrorReflexAPI",
        15 => "eErrorNGXFailed",
        17 => "eErrorMissingProxy",
        18 => "eErrorMissingResourceState",
        19 => "eErrorInvalidIntegration",
        20 => "eErrorMissingInputParameter",
        21 => "eErrorNotInitialized",
        22 => "eErrorComputeFailed",
        25 => "eErrorInvalidParameter",
        26 => "eErrorMissingConstants",
        27 => "eErrorDuplicatedConstants",
        28 => "eErrorMissingOrInvalidAPI",
        29 => "eErrorCommonConstantsMissing",
        31 => "eErrorFeatureMissing",
        32 => "eErrorFeatureNotSupported",
        38 => "eErrorInvalidState",
        39 => "eWarnOutOfVRAM",
        _ => "unknown",
    }
}

/// Human-readable description of `sl::DLSSGStatus` bitmask (`sl_dlss_g.h`).
pub(crate) fn dlssg_status_reason(status: u32) -> String {
    if status == 0 {
        return "ok".to_owned();
    }
    let mut parts = Vec::new();
    if status & (1 << 0) != 0 {
        parts.push("resolution too low");
    }
    if status & (1 << 1) != 0 {
        parts.push("Reflex not detected at runtime");
    }
    if status & (1 << 2) != 0 {
        parts.push("HDR format not supported");
    }
    if status & (1 << 3) != 0 {
        parts.push("common constants invalid");
    }
    if status & (1 << 4) != 0 {
        parts.push("GetCurrentBackBufferIndex not called");
    }
    let unknown = status & !0x1f;
    if unknown != 0 {
        parts.push("reserved/unknown bit");
    }
    parts.join(", ")
}

fn reflex_options(mode: u32) -> ReflexOptions {
    ReflexOptions {
        base: Base::new(Guid(0xf03af81a, 0x6d0b, 0x4902, [0xa6, 0x51, 0xc4, 0x96, 0x5e, 0x21, 0x54, 0x34]), 1),
        mode,
        frame_limit_us: 0,
        // Per NVIDIA sl_reflex.h: leave false unless advised otherwise by Reflex team.
        use_markers_to_optimize: false,
        virtual_key: 0,
        id_thread: 0,
    }
}

/// Reflex's mode through Streamline: 0 off, 1 low latency, 2 with boost.
/// False if Streamline refused it.
pub(crate) fn reflex_mode(mode: u32) -> bool {
    let Some(api) = api() else { return false };
    let options = reflex_options(mode);
    // SAFETY: options of the SDK's layout, alive for the call.
    let result = unsafe { (api.reflex_set_options)(&options) };
    said("slReflexSetOptions", result);
    result == RESULT_OK
}

/// Whether Streamline's Reflex plugin reports low latency available on this GPU/driver.
pub(crate) fn reflex_low_latency_available() -> Option<bool> {
    let api = api()?;
    let get_state = api.reflex_get_state?;
    let mut state = ReflexState::boxed();
    // SAFETY: heap-allocated `ReflexState` of the SDK's v2 layout.
    let result = unsafe { get_state(state.as_mut()) };
    said("slReflexGetState", result);
    (result == RESULT_OK).then_some(state.low_latency_available)
}

/// Reflex's sleep before the simulation of frame `frame`.
pub(crate) fn reflex_sleep(frame: u64) -> bool {
    let Some(api) = api() else { return false };
    // Acquire the token under TOKEN_LOCK, then release before blocking in sleep
    // (sl.reflex does not dereference `*frame` during the sleep wait).
    let token = {
        let _guard = TOKEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        token_locked(api, frame)
    };
    let Some(token) = token else { return false };
    // SAFETY: a token Streamline gave.
    let result = unsafe { (api.reflex_sleep)(token) };
    said("slReflexSleep", result);
    result == RESULT_OK
}

/// A latency marker (`PCLMarker`: 0 simulation start .. 5 present end) for
/// frame `frame`.
pub(crate) fn marker(kind: u32, frame: u64) -> bool {
    let Some(api) = api() else { return false };
    let _guard = TOKEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(token) = token_locked(api, frame) else { return false };
    // SAFETY: a marker of the enum and a token Streamline gave.
    let result = unsafe { (api.pcl_set_marker)(kind, token) };
    said("slPCLSetMarker", result);
    result == RESULT_OK
}

/// The camera of frame `frame`.
pub(crate) fn set_constants(frame: u64, constants: &Constants) -> bool {
    let Some(api) = api() else { return false };
    let _guard = TOKEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(token) = token_locked(api, frame) else { return false };
    let viewport = viewport();
    // SAFETY: constants of the SDK's layout and a token Streamline gave.
    let result = unsafe { (api.set_constants)(constants, token, &viewport) };
    said("slSetConstants", result);
    result == RESULT_OK
}

/// One of frame `frame`'s inputs: a texture of ours in legacy state
/// `state`, its lifecycle (`ONLY_VALID_NOW` or `VALID_UNTIL_PRESENT`), and
/// the part of it the frame uses.
pub(crate) struct Tag<'a> {
    pub texture: &'a ID3D12Resource,
    pub state: u32,
    pub lifecycle: u32,
    pub extent: Extent,
}

fn null_tags() -> [ResourceTag; 3] {
    let tag_guid = Guid(0x4c6a5aad, 0xb445, 0x496c, [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53]);
    let kinds = [BUFFER_DEPTH, BUFFER_MOTION_VECTORS, BUFFER_HUDLESS];
    std::array::from_fn(|i| ResourceTag {
        base: Base::new(tag_guid, 1),
        resource: std::ptr::null_mut(),
        kind: kinds[i],
        lifecycle: VALID_UNTIL_PRESENT,
        extent: Extent::default(),
    })
}

/// Clears DLSS-G resource tags (sets null pointers) when DLSS-G is turned off
/// for menus, loading, resize or re-arming, per NVIDIA DLSS-G guide §5.2.
pub(crate) fn clear_tags(frame: u64) -> bool {
    let Some(api) = api() else { return false };
    let _guard = TOKEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(token) = token_locked(api, frame) else { return false };
    let tags = null_tags();
    let viewport = viewport();
    // SAFETY: null resource tags do not touch `cmdBuffer` (allowed to be null).
    let result = unsafe { (api.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
    said("slSetTagForFrame(clear)", result);
    result == RESULT_OK
}

/// Tags frame `frame`'s depth, motion vectors and (if there is one) its
/// HUD-less picture on `list`, which runs before its present.
pub(crate) fn tag(frame: u64, list: &ID3D12GraphicsCommandList, depth: Tag, vectors: Tag, hudless: Option<Tag>) -> bool {
    let Some(api) = api() else { return false };
    let _guard = TOKEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(token) = token_locked(api, frame) else { return false };
    let resource = |t: &Tag| {
        // SAFETY: a live texture of ours.
        let desc = unsafe { t.texture.GetDesc() };
        Resource {
            base: Base::new(Guid(0x3a9d70cf, 0x2418, 0x4b72, [0x83, 0x91, 0x13, 0xf8, 0x72, 0x1c, 0x72, 0x61]), 1),
            kind: 0,
            native: t.texture.as_raw(),
            memory: std::ptr::null_mut(),
            view: std::ptr::null_mut(),
            state: t.state,
            width: desc.Width as u32,
            height: desc.Height,
            native_format: desc.Format.0 as u32,
            mip_levels: u32::from(desc.MipLevels),
            array_layers: u32::from(desc.DepthOrArraySize),
            gpu_virtual_address: 0,
            flags: desc.Flags.0 as u32,
            usage: 0,
            internal_flags: 0,
            reserved: 0,
        }
    };
    // On the stack, at every present: the depth, the motion vectors and the
    // HUD-less picture when there is one ([`tagged`]: the first `n` are given).
    let (kinds, n) = tagged(hudless.is_some());
    let mut resources: [Resource; 3] = [
        resource(&depth),
        resource(&vectors),
        hudless.as_ref().map_or_else(Resource::untagged, resource),
    ];
    let lifecycles = [depth.lifecycle, vectors.lifecycle, hudless.as_ref().map_or(VALID_UNTIL_PRESENT, |h| h.lifecycle)];
    let extents = [depth.extent, vectors.extent, hudless.as_ref().map_or_else(Extent::default, |h| h.extent)];
    let tag_guid = Guid(0x4c6a5aad, 0xb445, 0x496c, [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53]);
    let tags: [ResourceTag; 3] = std::array::from_fn(|i| ResourceTag {
        base: Base::new(tag_guid, 1),
        resource: &raw mut resources[i],
        kind: kinds[i],
        lifecycle: lifecycles[i],
        extent: extents[i],
    });
    let viewport = viewport();
    // SAFETY: tags of the SDK's layout over resources alive for the call
    // (the first `n`); an open list of ours.
    let result = unsafe { (api.set_tag_for_frame)(token, &viewport, tags.as_ptr(), n, list.as_raw()) };
    said("slSetTagForFrame", result);
    is_ok_or_vram_warn(result)
}

/// The DLSS-G options last given: 0 for none yet, else 1 + mode * 8 +
/// frames generated.
static GIVEN: AtomicU32 = AtomicU32::new(0);

fn dlssg_options_key(on: bool, count: u32, retain_when_off: bool) -> u32 {
    1 + u32::from(on) * 16 + u32::from(retain_when_off) * 8 + count.min(7)
}

fn dlssg_options_flags(retain_when_off: bool) -> u32 {
    if retain_when_off { RETAIN_RESOURCES_WHEN_OFF } else { 0 }
}

fn dlssg_with_retain(on: bool, count: u32, retain_when_off: bool) -> bool {
    let Some(api) = api() else { return false };
    let key = dlssg_options_key(on, count, retain_when_off);
    if GIVEN.load(Relaxed) == key {
        return true;
    }
    let options = DlssgOptions {
        base: Base::new(Guid(0xfac5f1cb, 0x2dfd, 0x4f36, [0xa1, 0xe6, 0x3a, 0x9e, 0x86, 0x52, 0x56, 0xc5]), 5),
        mode: u32::from(on),
        num_frames_to_generate: count.max(1),
        flags: dlssg_options_flags(retain_when_off),
        dynamic_res_width: 0,
        dynamic_res_height: 0,
        num_back_buffers: 0,
        mvec_depth_width: 0,
        mvec_depth_height: 0,
        color_width: 0,
        color_height: 0,
        color_buffer_format: 0,
        mvec_buffer_format: 0,
        depth_buffer_format: 0,
        hudless_buffer_format: 0,
        ui_buffer_format: 0,
        on_error_callback: std::ptr::null(),
        reserved15: 2,
        queue_parallelism_mode: 0,
        enable_user_interface_recomposition: 0,
        dynamic_target_frame_rate: 0.0,
    };
    let viewport = viewport();
    // SAFETY: options of the SDK's layout, alive for the call.
    let result = unsafe { (api.dlssg_set_options)(&viewport, &options) };
    said("slDLSSGSetOptions", result);
    let ok = is_ok_or_vram_warn(result);
    if ok {
        GIVEN.store(key, Relaxed);
        tracing::debug!(
            on,
            count,
            retain_when_off,
            vram_warn = (result == RESULT_WARN_OUT_OF_VRAM),
            "Streamline: DLSS-G options given"
        );
    }
    ok
}

/// DLSS-G on (`count` frames generated to each of the title's) or off,
/// for the presents after this; given only where it changes. Its resources
/// are kept while it is off, so it comes back without a stall.
pub(crate) fn dlssg(on: bool, count: u32) -> bool {
    dlssg_with_retain(on, count, true)
}

/// Turns DLSS-G off without `eRetainResourcesWhenOff` so Streamline releases
/// and reallocates internal DLSS-G state on the next enable (used for hard
/// watchdog recovery after a soft re-arm did not resume interpolation).
pub(crate) fn dlssg_release(count: u32) -> bool {
    dlssg_with_retain(false, count, false)
}

/// Snapshot returned by [`dlssg_state`] (must be called on the present thread).
#[derive(Clone, Copy, Debug)]
pub(crate) struct DlssgStateSnapshot {
    pub status: u32,
    pub presented: u32,
    pub most_generated: u32,
    pub vram_warn: bool,
}

/// DLSS-G's state: its status bits (`DLSSGStatus`, 0 fine), the frames it
/// presented to each of the title's since the last ask, the most it can
/// generate to one, and whether Streamline flagged `eWarnOutOfVRAM`.
pub(crate) fn dlssg_state() -> Option<DlssgStateSnapshot> {
    let api = api()?;
    let mut state = DlssgState {
        base: Base::new(Guid(0xcc8ac8e1, 0xa179, 0x44f5, [0x97, 0xfa, 0xe7, 0x41, 0x12, 0xf9, 0xbc, 0x61]), 4),
        estimated_vram_usage_in_bytes: 0,
        status: 0,
        min_width_or_height: 0,
        num_frames_actually_presented: 0,
        num_frames_to_generate_max: 0,
        reserved4: 0,
        is_vsync_support_available: 0,
        inputs_processing_completion_fence: std::ptr::null_mut(),
        last_present_inputs_processing_completion_fence_value: 0,
        is_dynamic_mfg_supported: 0,
    };
    let viewport = viewport();
    // SAFETY: a state of the SDK's layout for it to write; no options.
    let result = unsafe { (api.dlssg_get_state)(&viewport, &mut state, std::ptr::null()) };
    said("slDLSSGGetState", result);
    is_ok_or_vram_warn(result).then_some(DlssgStateSnapshot {
        status: state.status,
        presented: state.num_frames_actually_presented,
        most_generated: state.num_frames_to_generate_max,
        vram_warn: result == RESULT_WARN_OUT_OF_VRAM,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_depth_vectors_and_hudless_when_there_is_one() {
        assert_eq!(tagged(false), ([BUFFER_DEPTH, BUFFER_MOTION_VECTORS, BUFFER_HUDLESS], 2));
        assert_eq!(tagged(true), ([BUFFER_DEPTH, BUFFER_MOTION_VECTORS, BUFFER_HUDLESS], 3));
    }

    #[test]
    fn the_unused_place_holds_no_resource() {
        let r = Resource::untagged();
        assert!(r.native.is_null() && r.memory.is_null() && r.view.is_null() && r.base.next.is_null());
        assert_eq!((r.width, r.height, r.state, r.kind), (0, 0, 0, 0));
    }

    #[test]
    fn tag_arrays_live_on_the_stack_in_the_sdks_layout() {
        // Three tags back to back, as the SDK reads `numTags` of them.
        assert_eq!(size_of::<[ResourceTag; 3]>(), 3 * 64);
        assert_eq!(align_of::<[Resource; 3]>(), align_of::<Resource>());
        assert!(!std::mem::needs_drop::<[Resource; 3]>());
        assert!(!std::mem::needs_drop::<[ResourceTag; 3]>());
    }

    #[test]
    fn vram_warning_is_accepted_alongside_ok_for_dlssg_calls() {
        assert!(is_ok_or_vram_warn(RESULT_OK));
        assert!(is_ok_or_vram_warn(RESULT_WARN_OUT_OF_VRAM));
        assert!(!is_ok_or_vram_warn(38)); // eErrorInvalidState
        assert!(!is_ok_or_vram_warn(15)); // eErrorNGXFailed
        assert!(!is_ok_or_vram_warn(-1));
    }

    #[test]
    fn result_name_describes_vram_warning_and_common_errors() {
        assert_eq!(result_name(RESULT_OK), "eOk");
        assert_eq!(result_name(RESULT_WARN_OUT_OF_VRAM), "eWarnOutOfVRAM");
        assert_eq!(result_name(38), "eErrorInvalidState");
        assert_eq!(result_name(29), "eErrorCommonConstantsMissing");
    }

    #[test]
    fn dlssg_status_reason_decodes_all_known_bits() {
        assert_eq!(dlssg_status_reason(0), "ok");
        assert!(dlssg_status_reason(1 << 0).contains("resolution"));
        assert!(dlssg_status_reason(1 << 1).contains("Reflex"));
        assert!(dlssg_status_reason(1 << 2).contains("HDR"));
        assert!(dlssg_status_reason(1 << 3).contains("constants"));
        assert!(dlssg_status_reason(1 << 4).contains("GetCurrentBackBufferIndex"));
        let both = dlssg_status_reason((1 << 1) | (1 << 3));
        assert!(both.contains("Reflex") && both.contains("constants"));
    }

    #[test]
    fn reflex_options_leave_use_markers_to_optimize_off() {
        let opts = reflex_options(1);
        assert_eq!(opts.mode, 1);
        assert!(!opts.use_markers_to_optimize);
    }

    #[test]
    fn null_tags_cover_depth_vectors_and_hudless_with_null_resources() {
        let tags = null_tags();
        assert_eq!([tags[0].kind, tags[1].kind, tags[2].kind], [BUFFER_DEPTH, BUFFER_MOTION_VECTORS, BUFFER_HUDLESS]);
        for tag in &tags {
            assert!(tag.resource.is_null());
            assert_eq!(tag.lifecycle, VALID_UNTIL_PRESENT);
        }
    }

    #[test]
    fn dlssg_options_key_and_flags_distinguish_retain_vs_release_off_modes() {
        assert_ne!(dlssg_options_key(false, 1, true), dlssg_options_key(false, 1, false));
        assert_ne!(dlssg_options_key(true, 1, true), dlssg_options_key(false, 1, true));
        assert_ne!(dlssg_options_key(true, 1, true), dlssg_options_key(true, 2, true));
        assert_eq!(dlssg_options_flags(true), RETAIN_RESOURCES_WHEN_OFF);
        assert_eq!(dlssg_options_flags(false), 0);
    }
}
