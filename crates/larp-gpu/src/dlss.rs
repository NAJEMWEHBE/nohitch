//! NVIDIA DLSS or AMD FSR in place of the title's FidelityFX upscaler
//! (on by default; `LARP_UPSCALER=off` leaves the title as it is).
//!
//! The title calls FidelityFX through four imports of
//! `amd_fidelityfx_loader_xbox.dll`; `apps/larp` puts [`create_context`],
//! [`destroy_context`], [`query`] and [`dispatch`] in their slots, so the
//! console's FidelityFX code never runs. The descriptions are FidelityFX's
//! public API (`ffx_api.h`, `ffx_upscale.h`): a context is an object of
//! ours, made for DLSS or for FSR ([`crate::fsr`]) as the upscaler taken
//! when the title makes it. On a DLSS context the jitter queries are
//! answered as FSR answers them, and a dispatch is a DLSS evaluation
//! recorded into the title's host list where the dispatch stands; on an
//! FSR context both are AMD's runtime's. The title picks the FidelityFX path
//! only on a Series S; `apps/larp` detours its pick, after [`prepare`]
//! or [`crate::fsr::prepare`] said one of the two is ready.
//!
//! Which upscaler answers (the title's own, DLSS or FSR), and at what part
//! of the output size the title renders for DLSS or FSR, is asked for at any
//! time ([`ask_upscaler`], [`ask_scale`]: the layer's settings) and taken up
//! where the title takes up its own
//! settings: at its start and at its frame reset, which makes the
//! render-size targets, the upscaler and its context again from sizes it
//! asks for anew: every reset
//! destroys the title's FidelityFX context and makes it again (its callback
//! 18, "FidelityFX upscaler (FSR)"), so a change between DLSS and FSR is
//! a context of the other kind. The reset's
//! callback that sets those sizes is detoured ([`resetting`]) and what is
//! asked is taken there, so every size the reset reads is the new one and
//! none read before it is; outside a reset the title is answered as it was
//! at the last. A change asks the title for the reset by the request its
//! own settings raise, on the title's render thread as it begins a frame
//! ([`render_frame_begins`]). The thread matters: the render thread tests
//! the request twice at a frame's end, before and after it lets the update
//! thread go on. A reset found at the first test runs while the update
//! thread waits; one found only at the second runs while the update thread
//! builds the next frame, which is then recorded with pointers the reset
//! freed (the cascade shadows' shader instance, for one). Raised on the
//! render thread at its frame's begin, the request is there at the first test.
//!
//! NGX is called by function pointer from the driver's core library
//! (`_nvngx.dll`), not linked: nothing of NVIDIA's is part of this program.
//! Its parameter maps are a C++ interface, called through its table of
//! virtual functions, whose layout is checked at start ([`Layout`]).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use crate::object::This;

/// The title's upscaler is answered by DLSS or FSR where the host has one
/// (checked when the title loads; with neither, the title keeps its own).
/// `LARP_UPSCALER=off` leaves the title's own, unhooked.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_UPSCALER").map_or(true, |v| !v.trim().eq_ignore_ascii_case("off")))
}

/// The upscalers: the title's own (TAA2), DLSS, FSR.
pub const OWN: u32 = 0;
pub const DLSS: u32 = 1;
pub const FSR: u32 = 2;
/// Asked for: the default ([`ask_upscaler`]).
const DEFAULT: u32 = u32::MAX;

/// What is asked for: the upscaler, and the render size as a part of the
/// output size (an `f32`'s bits).
static ASKED_UPSCALER: AtomicU32 = AtomicU32::new(DEFAULT);
static ASKED_SCALE: AtomicU32 = AtomicU32::new(0x3F00_0000);

/// What the title is answered with: the scale's bits, the upscaler above
/// them ([`UPSCALER_SHIFT`]); nothing until the title first asks.
static TAKEN: AtomicU64 = AtomicU64::new(NOT_TAKEN);
const NOT_TAKEN: u64 = u64::MAX;
const UPSCALER_SHIFT: u32 = 32;

/// Why DLSS and FSR, by their number less one, cannot answer in this run.
static MISSING: [OnceLock<String>; 2] = [const { OnceLock::new() }; 2];

/// The title's request for its frame reset (`g_frame_reset_request`, a
/// byte), as an address; 0 where the reset is not hooked, and what is asked
/// later than the start is then for the next start.
static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);

/// The title's render thread tells its frames' begins
/// ([`render_frame_begins`]); without them the request is not raised.
static RENDER_THREAD: AtomicBool = AtomicBool::new(false);

/// Why neither DLSS nor FSR answers in this run, where neither can.
static NOT_USED: OnceLock<String> = OnceLock::new();

/// Both sides of the title's render size are multiples of this: it makes
/// targets of a half, a quarter and a sixteenth of the size rounding down
/// and counts the 16-pixel tiles they hold rounding up.
const GRID: i32 = 16;

/// Whether `upscaler` can answer in this run.
fn ready(upscaler: u32) -> bool {
    match upscaler {
        DLSS => NGX.get().is_some(),
        FSR => crate::fsr::ready(),
        _ => true,
    }
}

fn name(upscaler: u32) -> &'static str {
    match upscaler {
        DLSS => "DLSS",
        FSR => "FSR",
        _ => "the title's own",
    }
}

/// The upscaler of what is asked or taken.
fn upscaler_of(taken: u64) -> u32 {
    (taken >> UPSCALER_SHIFT) as u32
}

/// The upscaler asked for, as it can answer: the default is DLSS where it
/// is ready, else FSR where it is, else the title's own; one asked that is
/// not ready leaves the title's own ([`status`] says why).
fn asked_upscaler() -> u32 {
    match ASKED_UPSCALER.load(Relaxed) {
        DEFAULT => [DLSS, FSR].into_iter().find(|&u| ready(u)).unwrap_or(OWN),
        u if ready(u) => u,
        _ => OWN,
    }
}

fn asked_for() -> u64 {
    u64::from(ASKED_SCALE.load(Relaxed)) | u64::from(asked_upscaler()) << UPSCALER_SHIFT
}

/// Asks for an upscaler: [`OWN`], [`DLSS`] or [`FSR`]; `None` (or any other
/// number) for the default. From any thread, taken at the title's frame
/// reset (module comment).
pub fn ask_upscaler(which: Option<u32>) {
    let which = which.filter(|w| matches!(*w, OWN | DLSS | FSR)).unwrap_or(DEFAULT);
    ASKED_UPSCALER.store(which, Relaxed);
}

/// `upscaler` ([`DLSS`] or [`FSR`]) cannot answer in this run: why, for
/// [`status`].
pub fn missing(upscaler: u32, why: &str) {
    if let Some(slot) = upscaler.checked_sub(1).and_then(|i| MISSING.get(i as usize)) {
        let _ = slot.set(why.to_owned());
    }
}

/// Asks for a render size of `scale` of the output size (to the title's
/// grid: [`render_size`]); from any thread, taken at the title's frame
/// reset.
pub fn ask_scale(scale: f64) {
    ASKED_SCALE.store((scale as f32).to_bits(), Relaxed);
}

/// The title's samplers' global mip bias (an `f32`), as an address; 0
/// where it is not known for the build.
static MIP_BIAS_AT: AtomicUsize = AtomicUsize::new(0);

/// The title's samplers' global mip bias is at `address` (the build's hook
/// table): said with what DLSS is fed (`crate::dlssevidence`).
pub fn mip_bias_at(address: usize) {
    MIP_BIAS_AT.store(address, Relaxed);
}

/// The title's samplers' global mip bias now, where it is known and read.
fn title_mip_bias() -> Option<f32> {
    let at = MIP_BIAS_AT.load(Relaxed);
    let mut bytes = [0u8; 4];
    (at != 0 && crate::host::read_title(at as *const u8, &mut bytes)).then(|| f32::from_le_bytes(bytes))
}

/// The title's frame reset is hooked ([`resetting`] is called from it) and
/// its request is the byte at `request`.
pub fn reset_hooked(request: usize) {
    RESET_REQUEST.store(request, Relaxed);
}

/// The begin of the render thread's frames is hooked
/// ([`render_frame_begins`] is called from it).
pub fn render_thread_hooked() {
    RENDER_THREAD.store(true, Relaxed);
}

/// Neither DLSS nor FSR can answer in this run: why, for [`status`].
pub fn not_used(why: &str) {
    let _ = NOT_USED.set(why.to_owned());
}

/// What is asked for is taken while the title runs.
pub fn live() -> bool {
    NOT_USED.get().is_none() && RESET_REQUEST.load(Relaxed) != 0 && RENDER_THREAD.load(Relaxed)
}

/// For the settings menu: how the upscaler stands against what was asked
/// for: which answers (and FSR's version), why one asked is not there, or
/// when what is asked is taken; empty with nothing to say.
pub fn status() -> String {
    if let Some(why) = NOT_USED.get() {
        return format!("Not there: {why}.");
    }
    let mut said = Vec::new();
    let asked = ASKED_UPSCALER.load(Relaxed);
    if matches!(asked, DLSS | FSR) && !ready(asked) {
        let why = MISSING[asked as usize - 1].get().map_or("not readied", String::as_str);
        said.push(format!("{} not there: {why}.", name(asked)));
    }
    match TAKEN.load(Relaxed) {
        taken if taken != NOT_TAKEN && taken != asked_for() => {
            said.push(if live() { "Waits for the title's frame reset." } else { "Taken at the next start." }.to_owned());
        }
        taken => match upscaler_of(if taken == NOT_TAKEN { asked_for() } else { taken }) {
            DLSS => said.push("DLSS answers.".to_owned()),
            FSR => said.push(crate::fsr::version().map_or("FSR answers.".to_owned(), |v| format!("FSR {v} answers."))),
            _ => {}
        },
    }
    said.join(" ")
}

/// What the title is answered with: at its first question what is asked,
/// from then on what its last frame reset took ([`resetting`]).
fn taken() -> u64 {
    let asked = asked_for();
    match TAKEN.compare_exchange(NOT_TAKEN, asked, Relaxed, Relaxed) {
        Ok(_) => asked,
        Err(taken) => taken,
    }
}

/// The title's render thread begins a frame: while what is asked is not
/// what the title was answered with, its request for the frame reset is
/// raised, here and on this thread so that the frame's end finds it at its
/// first test (module comment), and at every frame until the reset has
/// taken it.
pub fn render_frame_begins() {
    let request = RESET_REQUEST.load(Relaxed);
    let taken = TAKEN.load(Relaxed);
    if request != 0 && taken != NOT_TAKEN && taken != asked_for() {
        // SAFETY: the title's global in its mapped image, a byte its own
        // code sets to 1 (`frame_reset_request`) and reads on its update
        // and render threads.
        unsafe { (request as *mut u8).write_volatile(1) };
    }
}

/// The upscaler that answers as the title was last told, or as asked
/// before it was told anything (for the settings menu): [`OWN`], [`DLSS`]
/// or [`FSR`].
pub(crate) fn upscaler() -> u32 {
    upscaler_of(match TAKEN.load(Relaxed) {
        NOT_TAKEN => asked_for(),
        taken => taken,
    })
}

/// DLSS or FSR answers as the title was last told, or as asked before it
/// was told anything (for the settings menu).
pub(crate) fn on() -> bool {
    upscaler() != OWN
}

/// Whether DLSS or FSR is actively configured for sampler mip-LOD biasing.
pub(crate) fn active_for_samplers() -> bool {
    wanted() && NOT_USED.get().is_none() && on()
}

/// Name of the active upscaler for start-up logging.
pub(crate) fn upscaler_name() -> &'static str {
    name(upscaler())
}

/// The render scale (render side / output side) currently taken by the
/// upscaler, or as asked before the title first queries it.
pub(crate) fn render_scale() -> f32 {
    let bits = match TAKEN.load(Relaxed) {
        NOT_TAKEN => ASKED_SCALE.load(Relaxed),
        taken => taken as u32,
    };
    f32::from_bits(bits)
}

/// The title's frame reset is about to set its output and render size, the
/// first thing it makes again: what is asked is taken from here on.
pub fn resetting() {
    crate::slotfree::frame_reset();
    let asked = asked_for();
    let was = TAKEN.swap(asked, Relaxed);
    if was != asked {
        tracing::info!(
            upscaler = name(upscaler_of(asked)),
            scale = f32::from_bits(asked as u32),
            "upscaler: the settings' choice taken at the title's frame reset"
        );
        crate::descriptor::remirror_samplers();
    }
}

/// DLSS or FSR answers in place of the title's own upscaler (for the
/// detour of its pick): the layer answers the title's FidelityFX path.
pub fn answers() -> bool {
    upscaler_of(taken()) != OWN
}

/// The render size on the path DLSS or FSR answers for an output of `width` x
/// `height`: each side the scale taken of the output's, to the nearest
/// line of the title's grid ([`GRID`]) that is not past the output's.
pub fn render_size(width: i32, height: i32) -> (i32, i32) {
    let scale = f64::from(f32::from_bits(taken() as u32));
    let side = |output: i32| {
        let lines = (f64::from(output) * scale / f64::from(GRID) + 0.5).floor() as i32;
        lines.min(output / GRID).max(1) * GRID
    };
    (side(width), side(height))
}

// FidelityFX API constants (`ffx_api.h`, `ffx_upscale.h`).
const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;
const FFX_UNKNOWN_DESCTYPE: u32 = 2;
const FFX_PARAMETER: u32 = 6;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const QUERY_PHASE_COUNT: u64 = 0x0001_0004;
const QUERY_JITTER_OFFSET: u64 = 0x0001_0005;
const QUERY_GPU_MEMORY: u64 = 0x0001_0008;
/// `FFX_UPSCALE_ENABLE_*` create flags.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

// NGX constants (`nvsdk_ngx_defs.h`).
const NGX_VERSION_API: u32 = 0x15;
const NGX_ENGINE_CUSTOM: i32 = 0;
const NGX_FEATURE_SUPER_SAMPLING: i32 = 1;
const DLSS_IS_HDR: i32 = 1 << 0;
const DLSS_MV_LOW_RES: i32 = 1 << 1;
const DLSS_MV_JITTERED: i32 = 1 << 2;
const DLSS_DEPTH_INVERTED: i32 = 1 << 3;
const DLSS_AUTO_EXPOSURE: i32 = 1 << 6;
/// `NVSDK_NGX_DLSS_Hint_Render_Preset_K`, `_L` and `_M`
/// (`nvsdk_ngx_defs.h`): NVIDIA's defaults for DLAA, Quality and Balanced
/// (K), Ultra Performance (L) and Performance (M); [`preset_for`].
const PRESET_K: u32 = 11;
const PRESET_L: u32 = 12;
const PRESET_M: u32 = 13;

/// `NVSDK_NGX_SUCCEED`.
pub(crate) fn succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

// The core's exports (`nvsdk_ngx.h`; `__cdecl`, the Win64 convention).
type InitProjectId = unsafe extern "C" fn(
    project: *const u8,
    engine: i32,
    engine_version: *const u8,
    data_path: *const u16,
    device: *mut c_void,
    version: u32,
    info: *const CommonInfo,
) -> u32;
pub(crate) type GetParams = unsafe extern "C" fn(out: *mut *mut Params) -> u32;
pub(crate) type DestroyParams = unsafe extern "C" fn(params: *mut Params) -> u32;
pub(crate) type CreateFeature =
    unsafe extern "C" fn(list: *mut c_void, feature: i32, params: *mut Params, handle: *mut *mut c_void) -> u32;
pub(crate) type EvaluateFeature =
    unsafe extern "C" fn(list: *mut c_void, handle: *const c_void, params: *const Params, progress: *const c_void) -> u32;
pub(crate) type ReleaseFeature = unsafe extern "C" fn(handle: *mut c_void) -> u32;
type LogCallback = unsafe extern "C" fn(message: *const u8, level: u32, feature: i32);

/// `NVSDK_NGX_FeatureCommonInfo`.
#[repr(C)]
struct CommonInfo {
    paths: *const *const u16,
    path_count: u32,
    internal: *mut c_void,
    log: Option<LogCallback>,
    log_level: u32,
    other_sinks_off: bool,
}

/// `NVSDK_NGX_Parameter`: a C++ object, its virtual function table first.
#[repr(C)]
pub(crate) struct Params {
    vtable: *const usize,
}

/// Where each `Set` and `Get` overload of `NVSDK_NGX_Parameter` is in its
/// table. Declared: `Set` for u64, f32, f64, u32, i32, D3D11, D3D12,
/// pointer, the same eight `Get`, then `Reset`. MSVC places the overloads
/// of one name in reverse order of declaration; which layout the core has
/// is found at start ([`probe`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_d3d12: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
    name: &'static str,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        set_u32: 4,
        set_i32: 3,
        set_f32: 6,
        set_d3d12: 1,
        get_u32: 12,
        get_i32: 11,
        get_f32: 14,
        name: "overloads in reverse order",
    },
    Layout {
        set_u32: 3,
        set_i32: 4,
        set_f32: 1,
        set_d3d12: 6,
        get_u32: 11,
        get_i32: 12,
        get_f32: 9,
        name: "overloads in declared order",
    },
];

/// A parameter map of NGX's and the layout of its table.
#[derive(Clone, Copy)]
pub(crate) struct Map {
    pub(crate) params: *mut Params,
    pub(crate) layout: Layout,
}

impl Map {
    fn slot(&self, index: usize) -> usize {
        // SAFETY: a live map from the core; its table has 17 entries and
        // every index here is below that.
        unsafe { (*self.params).vtable.add(index).read() }
    }

    pub(crate) fn set_u32(&self, name: &std::ffi::CStr, value: u32) {
        // SAFETY: the table's entry for this overload ([`Layout`]).
        let f: unsafe extern "C" fn(*mut Params, *const u8, u32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_u32)) };
        // SAFETY: a live map and a terminated name.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_i32(&self, name: &std::ffi::CStr, value: i32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, i32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_i32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_f32(&self, name: &std::ffi::CStr, value: f32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, f32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_f32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_resource(&self, name: &std::ffi::CStr, value: *mut c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *mut c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_d3d12)) };
        // SAFETY: as `set_u32`; NGX holds no reference to the resource.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// A `Get` overload into eight bytes (wider than any of the kinds read).
    fn get(&self, index: usize, name: &std::ffi::CStr) -> Option<u64> {
        let mut out = 0u64;
        // SAFETY: the table's entry; every overload takes a pointer to at
        // most eight bytes.
        let f: unsafe extern "C" fn(*const Params, *const u8, *mut u64) -> u32 =
            unsafe { std::mem::transmute(self.slot(index)) };
        // SAFETY: a live map, a terminated name and eight writable bytes.
        let result = unsafe { f(self.params, name.as_ptr().cast(), &mut out) };
        succeeded(result).then_some(out)
    }

    pub(crate) fn get_i32(&self, name: &std::ffi::CStr) -> Option<i32> {
        self.get(self.layout.get_i32, name).map(|v| v as u32 as i32)
    }

    pub(crate) fn get_u32(&self, name: &std::ffi::CStr) -> Option<u32> {
        self.get(self.layout.get_u32, name).map(|v| v as u32)
    }
}

/// The core's functions and what init gave.
pub(crate) struct Ngx {
    pub(crate) allocate: GetParams,
    pub(crate) destroy: DestroyParams,
    pub(crate) create: CreateFeature,
    pub(crate) evaluate: EvaluateFeature,
    pub(crate) release: ReleaseFeature,
    pub(crate) layout: Layout,
    /// The preset `LARP_DLSS_PRESET` asks for every mode; none: each
    /// mode's default ([`preset_for`]).
    preset: Option<u32>,
    /// How the dispatch's values reach DLSS (the documented mapping, or an
    /// A/B the run asked for).
    feed: Feed,
}

// SAFETY: function pointers into the core, and plain values.
unsafe impl Send for Ngx {}
// SAFETY: as above; calls into NGX go under [`LOCK`].
unsafe impl Sync for Ngx {}

static NGX: OnceLock<Ngx> = OnceLock::new();

/// NGX's calls are not thread-safe: every one goes under this.
static LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A UTF-16 string, terminated.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The folders the registry names for NGX's core, in the order NVIDIA's
/// own loader reads them (`nvsdk_ngx_loader.h`): the driver's keys (a
/// driver installed into the driver store), then the older location, which
/// is the one Wine and Proton set. The loader's first source, a query of
/// the adapter for the same path, is not made.
fn core_folders() -> Vec<String> {
    [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ]
    .into_iter()
    .filter_map(|(key, value)| registry_text(key, value))
    .collect()
}

/// A text value under `HKEY_LOCAL_MACHINE`.
fn registry_text(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let mut buffer = vec![0u16; 1024];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: terminated strings and a buffer of `bytes` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// Loads NGX's core: from the registry's folders, else by name.
fn load_core() -> Result<(usize, String), String> {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let mut tried = Vec::new();
    let named = core_folders().into_iter().map(|folder| format!(r"{}\_nvngx.dll", folder.trim_end_matches('\\')));
    for path in named.chain(["_nvngx.dll".to_owned(), "nvngx.dll".to_owned()]) {
        let w = wide(&path);
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryW(w.as_ptr()) };
        if !module.is_null() {
            return Ok((module as usize, path));
        }
        tried.push(path);
    }
    Err(format!("no NGX core ({})", tried.join(", ")))
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the NGX core has no {}", name.to_string_lossy())),
    }
}

/// NGX's own log lines (`LARP_DLSS_LOG=1`).
unsafe extern "C" fn ngx_log(message: *const u8, _level: u32, _feature: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: NGX passes a terminated string, valid for the call.
    let text = unsafe { std::ffi::CStr::from_ptr(message.cast()) };
    tracing::debug!("NGX: the library says: {}", text.to_string_lossy().trim_end());
}

/// Which layout the core's parameter maps have: an integer and a float set
/// and read back on a map of its own. None if neither layout reads them.
fn probe(allocate: GetParams, destroy: DestroyParams) -> Option<Layout> {
    for layout in LAYOUTS {
        let mut params = std::ptr::null_mut();
        // SAFETY: the core's export; it writes the map's pointer.
        if !succeeded(unsafe { allocate(&mut params) }) || params.is_null() {
            return None;
        }
        let map = Map { params, layout };
        map.set_u32(c"larp.probe.u32", 0x1234_5678);
        map.set_f32(c"larp.probe.f32", 2.5);
        let whole = map.get_u32(c"larp.probe.u32") == Some(0x1234_5678)
            && map.get(layout.get_f32, c"larp.probe.f32").map(|v| v as u32) == Some(2.5f32.to_bits());
        // SAFETY: a map from `allocate`.
        unsafe { destroy(params) };
        if whole {
            return Some(layout);
        }
    }
    None
}

/// The preset asked for every mode (`LARP_DLSS_PRESET`: a letter or the
/// number), else none: each mode's default ([`preset_for`]). A value DLSS
/// does not use is refused with a warning, so the start line never names a
/// preset that did not run.
fn preset() -> Option<u32> {
    let v = std::env::var("LARP_DLSS_PRESET").ok();
    let asked = asked_preset(v.as_deref());
    if asked.is_none()
        && let Some(v) = v.as_deref().filter(|v| !v.trim().is_empty())
    {
        tracing::warn!(
            value = v,
            "LARP_DLSS_PRESET: not a preset DLSS uses (E, F, J, K, L or M); each mode's default is used"
        );
    }
    asked
}

/// The presets DLSS still runs (`nvsdk_ngx_defs.h`): E and F (deprecated
/// but working), J, K, L and M. A to D are removed; G, H, I, N and O
/// "revert to default behavior".
const USABLE_PRESETS: [u32; 6] = [5, 6, 10, 11, 12, 13];

fn asked_preset(v: Option<&str>) -> Option<u32> {
    let v = v?.trim();
    let n = match v.parse::<u32>() {
        Ok(n) => n,
        Err(_) => match v.to_ascii_uppercase().as_bytes() {
            [c @ b'A'..=b'Z'] => u32::from(c - b'A') + 1,
            _ => return None,
        },
    };
    USABLE_PRESETS.contains(&n).then_some(n)
}

/// The DLSS feature made last: its preset, PerfQualityValue, render and
/// output size (the performance overlay's).
static FEATURE_MADE: Mutex<Option<(u32, i32, [u32; 2], [u32; 2])>> = Mutex::new(None);

/// A PerfQualityValue's mode, short ([`perf_quality`]).
fn mode_name(quality: i32) -> &'static str {
    match quality {
        5 => "DLAA",
        4 => "Ultra Quality",
        2 => "Quality",
        1 => "Balanced",
        0 => "Perf",
        3 => "Ultra Perf",
        _ => "?",
    }
}

/// FSR's mode by the output's width over the render's, to the nearest of
/// AMD's ratios.
fn fsr_mode(ratio: f32) -> &'static str {
    match ratio {
        r if r < 1.15 => "Native AA",
        r if r < 1.6 => "Quality",
        r if r < 1.85 => "Balanced",
        r if r < 2.5 => "Perf",
        _ => "Ultra Perf",
    }
}

/// For the performance overlay: the upscaler that answers, as it shows
/// ("DLSS K · Quality", "FSR 4.0 · Perf"), its render size and its output
/// size; None with the title's own, or before the first frame upscaled.
pub(crate) fn overlay_figures() -> Option<(String, [u32; 2], [u32; 2])> {
    match upscaler() {
        DLSS => {
            let (preset, quality, render, output) = (*FEATURE_MADE.lock().unwrap_or_else(|e| e.into_inner()))?;
            Some((format!("DLSS {} · {}", preset_name(preset), mode_name(quality)), render, output))
        }
        FSR => {
            let (render, output) = crate::fsr::last_sizes()?;
            let version = crate::fsr::version().map(|v| v.split('.').take(2).collect::<Vec<_>>().join("."));
            let mode = fsr_mode(output[0] as f32 / render[0].max(1) as f32);
            let name = match version {
                Some(v) if !v.is_empty() => format!("FSR {v} · {mode}"),
                _ => format!("FSR · {mode}"),
            };
            Some((name, render, output))
        }
        _ => None,
    }
}

pub(crate) fn preset_name(preset: u32) -> String {
    match preset {
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

/// Makes NGX ready on the host device, before the title runs: loads the
/// core, initialises it with a project identifier, asks whether DLSS is
/// there and checks the parameter maps' layout. Ok: the line to print;
/// Err: why DLSS is not used.
pub fn prepare() -> Result<String, String> {
    let _zone = larp_tracy::zone!("upscaler: prepare");
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let (module, core) = load_core()?;
    let init = export(module, c"NVSDK_NGX_D3D12_Init_ProjectID")?;
    let get_capability = export(module, c"NVSDK_NGX_D3D12_GetCapabilityParameters")?;
    let allocate = export(module, c"NVSDK_NGX_D3D12_AllocateParameters")?;
    let destroy = export(module, c"NVSDK_NGX_D3D12_DestroyParameters")?;
    let create = export(module, c"NVSDK_NGX_D3D12_CreateFeature")?;
    let evaluate = export(module, c"NVSDK_NGX_D3D12_EvaluateFeature")?;
    let release = export(module, c"NVSDK_NGX_D3D12_ReleaseFeature")?;
    // SAFETY: the core's exports, of these signatures (`nvsdk_ngx.h`).
    let (init, get_capability, allocate, destroy, create, evaluate, release): (
        InitProjectId,
        GetParams,
        GetParams,
        DestroyParams,
        CreateFeature,
        EvaluateFeature,
        ReleaseFeature,
    ) = unsafe {
        (
            std::mem::transmute::<usize, InitProjectId>(init),
            std::mem::transmute::<usize, GetParams>(get_capability),
            std::mem::transmute::<usize, GetParams>(allocate),
            std::mem::transmute::<usize, DestroyParams>(destroy),
            std::mem::transmute::<usize, CreateFeature>(create),
            std::mem::transmute::<usize, EvaluateFeature>(evaluate),
            std::mem::transmute::<usize, ReleaseFeature>(release),
        )
    };
    // The model's folder, searched after the program's own.
    let model = std::env::var("LARP_DLSS_PATH").ok().filter(|p| !p.trim().is_empty());
    // Kept for the run: NGX may look in the folder after init returns.
    let paths: &'static [*const u16] = Box::leak(
        model.as_deref().map(|p| Box::leak(wide(p).into_boxed_slice()).as_ptr()).into_iter().collect(),
    );
    let log = std::env::var_os("LARP_DLSS_LOG").is_some_and(|v| v == "1");
    let info: &'static CommonInfo = Box::leak(Box::new(CommonInfo {
        paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() },
        path_count: paths.len() as u32,
        internal: std::ptr::null_mut(),
        log: log.then_some(ngx_log as LogCallback),
        log_level: u32::from(log),
        other_sinks_off: false,
    }));
    // NGX writes its own files (logs) under this folder.
    let data = wide(&std::env::temp_dir().to_string_lossy());
    // A project identifier of ours (GUID form), engine "custom".
    const PROJECT: &std::ffi::CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
    // SAFETY: the export, with terminated strings, the live host device and
    // an information block that outlives the call.
    let result = unsafe {
        init(
            PROJECT.as_ptr().cast(),
            NGX_ENGINE_CUSTOM,
            c"1.0".as_ptr().cast(),
            data.as_ptr(),
            host.device.as_raw(),
            NGX_VERSION_API,
            info,
        )
    };
    if !succeeded(result) {
        return Err(format!("NGX init refused ({result:#x}; core {core})"));
    }
    let layout = probe(allocate, destroy).ok_or("NGX's parameter maps have neither known layout")?;
    let mut caps = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { get_capability(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!("NGX gave no capability parameters ({result:#x})"));
    }
    let map = Map { params: caps, layout };
    let available = map.get_i32(c"SuperSampling.Available");
    let old_driver = map.get_i32(c"SuperSampling.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"SuperSampling.FeatureInitResult");
    // SAFETY: a map from `get_capability`, which the caller destroys.
    unsafe { destroy(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err("DLSS needs a newer driver".to_owned());
    }
    if available != Some(1) {
        return Err(format!(
            "DLSS is not available (SuperSampling.Available {available:?}, FeatureInitResult {init_result:?}; \
             model folder {})",
            model.as_deref().unwrap_or("none: LARP_DLSS_PATH unset")
        ));
    }
    let preset = preset();
    let (feed, not_understood) = Feed::from_vars(|key| std::env::var(key).ok());
    for what in &not_understood {
        tracing::warn!("DLSS: {what} not understood; the documented mapping is kept for it");
    }
    let _ = NGX.set(Ngx {
        allocate,
        destroy,
        create,
        evaluate,
        release,
        layout,
        preset,
        feed,
    });
    Ok(format!(
        "NGX core {core}, model folder {}, preset {}, parameter maps with {}{}",
        model.as_deref().unwrap_or("none (the program's own)"),
        preset.map_or("each mode's default (K; M at Performance, L at Ultra Performance)".to_owned(), preset_name),
        layout.name,
        feed.describe()
    ))
}

/// The title's mode pick went through the detour: `picked` is what the
/// title's function gave, `answered` what the title is told.
pub fn mode_picked(picked: u32, answered: u32) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if picked != answered && !SAID.swap(true, Relaxed) {
        tracing::debug!(picked, answered, "upscaler: the title's mode pick answered with FidelityFX in place of its own, run by DLSS or FSR");
    }
    FORCED.fetch_add(u64::from(picked != answered), Relaxed);
}

/// A DLSS feature and the parameter map it is evaluated with. Released
/// when the last share goes: the context's, and each host list's that
/// evaluated it ([`crate::host::HostList::hold`]), let go once it has run.
struct Feature {
    handle: usize,
    params: usize,
    /// Render and output size it was made for.
    render: [u32; 2],
    output: [u32; 2],
    /// Made to find the exposure itself (the context's flag, or a dispatch
    /// without an exposure texture).
    auto_exposure: bool,
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = NGX.get() else { return };
        let _held = lock();
        // SAFETY: a handle and a map from the core, used by nothing that is
        // still to run (every list that evaluated it held a share).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = format_args!("{result:#x}"), "DLSS: a feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
        RELEASED.fetch_add(1, Relaxed);
    }
}

/// A context the title made.
struct Context {
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    feature: Mutex<Option<Arc<Feature>>>,
    /// What the last feature that could not be made was asked for (render
    /// and output size, auto exposure): not tried again as long as the
    /// title asks the same.
    refused: Mutex<Option<([u32; 2], [u32; 2], bool)>>,
    /// Made for FSR: the runtime's side ([`crate::fsr`]); none, for DLSS.
    fsr: Option<crate::fsr::Context>,
    /// This context's dispatches in a row that asked a history reset: one
    /// count for each context, so a second context that never resets does
    /// not clear the first one's streak.
    streak: ResetStreak,
}

/// Since the start: features made and released, the detour's answers that
/// were not the title's.
static CREATED: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
static FORCED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: evaluations, failed evaluations or creations,
/// resets asked, dispatches with nothing recorded (no host list or
/// resource), dispatches without an exposure texture, queries by type
/// (phase count, jitter, memory, other), and descriptions not known.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static NO_EXPOSURE: AtomicU64 = AtomicU64::new(0);
static QUERIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The last dispatch's render and output size.
static SIZES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// The jitter passed since the last report: x and y, least and most.
static JITTER: Mutex<Option<[f32; 4]>> = Mutex::new(None);
/// Diagnostics: the pre-exposure passed since the last report, least and
/// most, and how many were not finite.
#[cfg(feature = "diagnostics")]
static PRE_EXPOSURE: Mutex<Option<([f32; 2], u64)>> = Mutex::new(None);

/// Diagnostics: what a dispatch asks, as far as it stays the same from
/// frame to frame: the five resources (colour, depth, motion vectors,
/// exposure, output), the render and output sizes, a reset, and whether
/// the pre-exposure and the frame's time are finite and above 0.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Asked {
    resources: [usize; 5],
    sizes: [u32; 4],
    reset: bool,
    sound: [bool; 2],
}

/// Diagnostics: a line at each dispatch that asks something other than the
/// one before it ([`Asked`]), the first 200: the log then has the frame at
/// which the title changed a resource, asked a reset or passed a value no
/// evaluation can use (a picture that goes black and stays so after a
/// change of scene is one of these, or is not the upscaler's).
#[cfg(feature = "diagnostics")]
fn asked(now: Asked, pre_exposure: f32, frame_ms: f32) {
    static LAST: Mutex<Option<Asked>> = Mutex::new(None);
    static SAID: AtomicU64 = AtomicU64::new(0);
    {
        let mut p = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner());
        let p = p.get_or_insert(([f32::MAX, f32::MIN], 0));
        if pre_exposure.is_finite() {
            p.0 = [p.0[0].min(pre_exposure), p.0[1].max(pre_exposure)];
        } else {
            p.1 += 1;
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == Some(now) {
        return;
    }
    let first = last.is_none();
    *last = Some(now);
    drop(last);
    if first || SAID.fetch_add(1, Relaxed) >= 200 {
        return;
    }
    let [colour, depth, vectors, exposure, output] = now.resources;
    tracing::debug!(
        frame = crate::frame::current(),
        colour = format_args!("{colour:#x}"),
        depth = format_args!("{depth:#x}"),
        motion_vectors = format_args!("{vectors:#x}"),
        exposure = format_args!("{exposure:#x}"),
        output = format_args!("{output:#x}"),
        render = format_args!("{}x{}", now.sizes[0], now.sizes[1]),
        upscale = format_args!("{}x{}", now.sizes[2], now.sizes[3]),
        reset = now.reset,
        pre_exposure,
        frame_ms,
        "upscaler: a dispatch asks other than the one before it"
    );
}

fn header_type(desc: *const u8) -> u64 {
    // SAFETY: the title passes a description, its type first.
    unsafe { desc.cast::<u64>().read_unaligned() }
}

fn read<T: Copy>(desc: *const u8, offset: usize) -> T {
    // SAFETY: a field of the description the title passed, by the layout
    // of `ffx_upscale.h`.
    unsafe { desc.add(offset).cast::<T>().read_unaligned() }
}

/// `ffxCreateContext(context, description, allocator)`: a context for the
/// upscaler taken ([`upscaler_of`]), fixed for its life; with the title's
/// own taken (the title took the FidelityFX path itself), for the default.
/// A context is written whatever the runtime answered: the title does not
/// test the result in its FidelityFX context creation.
pub extern "system" fn create_context(context: *mut *mut c_void, desc: *const u8, _alloc: *const c_void) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: create context");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != CREATE_UPSCALE {
        once_unknown("create", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    let upscaler = match upscaler_of(taken()) {
        OWN => [DLSS, FSR].into_iter().find(|&u| ready(u)).unwrap_or(DLSS),
        u => u,
    };
    let (fsr, code) = match upscaler {
        FSR => {
            let (fsr, code) = crate::fsr::create(desc);
            (Some(fsr), code)
        }
        _ => (None, FFX_OK),
    };
    let ctx = Context {
        flags: read(desc, 0x10),
        max_render: [read(desc, 0x14), read(desc, 0x18)],
        max_upscale: [read(desc, 0x1C), read(desc, 0x20)],
        feature: Mutex::new(None),
        refused: Mutex::new(None),
        fsr,
        streak: ResetStreak::new(),
    };
    tracing::info!(
        upscaler = name(upscaler),
        flags = format_args!("{:#x}", ctx.flags),
        hdr = ctx.flags & FFX_HDR != 0,
        depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0,
        auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0,
        max_render = format_args!("{}x{}", ctx.max_render[0], ctx.max_render[1]),
        max_upscale = format_args!("{}x{}", ctx.max_upscale[0], ctx.max_upscale[1]),
        "upscaler: the title made its FidelityFX context"
    );
    // SAFETY: the title's slot for the context.
    unsafe { context.write(Box::into_raw(Box::new(ctx)).cast()) };
    code
}

/// `ffxDestroyContext(context, allocator)`.
pub extern "system" fn destroy_context(context: *mut *mut c_void, _alloc: *const c_void) -> u32 {
    if context.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`; the title destroys it once.
    drop(unsafe { Box::from_raw(ctx.cast::<Context>()) });
    // SAFETY: the title's slot.
    unsafe { context.write(std::ptr::null_mut()) };
    tracing::debug!("upscaler: the title destroyed its FidelityFX context");
    FFX_OK
}

/// The jitter phase count answered on a DLSS context: 8 times the ratio of
/// pixel areas, rounded up. NVIDIA gives it as the least (DLSS Programming
/// Guide 3.7.1.1, "Minimum Phase Count": Quality 18, Balanced 24,
/// Performance 32, Ultra Performance 72), and AMD's FSR document's table
/// rounds it up too (`ceil(8 * n^2)`); FSR's own code
/// (`ffxFsr3UpscalerGetJitterPhaseCount`) cuts it down, which at the seen
/// 1712 for 2560 gave 17, below NVIDIA's 17.89. In whole numbers,
/// `ceil(8 * display^2 / render^2)`, so an exact ratio (2560 for 1280: 32)
/// is not rounded past and one a hair over a whole number is rounded up.
fn jitter_phase_count(render: u32, display: u32) -> i32 {
    let (r, d) = (u64::from(render.max(1)), u64::from(display));
    (8 * d * d).div_ceil(r * r).clamp(1, i32::MAX as u64) as i32
}

/// FSR's Halton number (`ffx_fsr3upscaler.cpp` `halton`).
fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    let mut current = index;
    while current > 0 {
        f /= base as f32;
        result += f * (current % base) as f32;
        current = (current as f32 / base as f32).floor() as i32;
    }
    result
}

/// `ffxQuery(context, description)`: on an FSR context the runtime's
/// answer ([`crate::fsr::query`]), else answered here.
pub extern "system" fn query(context: *mut *mut c_void, desc: *mut u8) -> u32 {
    if desc.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = if context.is_null() { std::ptr::null_mut() } else { unsafe { context.read() } };
    if !ctx.is_null() {
        // SAFETY: made by `create_context`, alive until the title destroys
        // it.
        let ctx = unsafe { &*ctx.cast::<Context>() };
        if let Some(fsr) = &ctx.fsr
            && let Some(code) = crate::fsr::query(fsr, desc)
        {
            let i = match header_type(desc) {
                QUERY_PHASE_COUNT => 0,
                QUERY_JITTER_OFFSET => 1,
                _ => 2,
            };
            QUERIES[i].fetch_add(1, Relaxed);
            return code;
        }
    }
    let desc = desc.cast_const();
    match header_type(desc) {
        QUERY_PHASE_COUNT => {
            QUERIES[0].fetch_add(1, Relaxed);
            let render: u32 = read(desc, 0x10);
            let display: u32 = read(desc, 0x14);
            let out: *mut i32 = read(desc, 0x18);
            if render == 0 || out.is_null() {
                return FFX_PARAMETER;
            }
            let count = jitter_phase_count(render, display);
            crate::dlssevidence::phases_answered(count);
            // SAFETY: the title's out pointer.
            unsafe { out.write(count) };
            FFX_OK
        }
        QUERY_JITTER_OFFSET => {
            QUERIES[1].fetch_add(1, Relaxed);
            let index: i32 = read(desc, 0x10);
            let count: i32 = read(desc, 0x14);
            let (x, y): (*mut f32, *mut f32) = (read(desc, 0x18), read(desc, 0x20));
            if count <= 0 || x.is_null() || y.is_null() {
                return FFX_PARAMETER;
            }
            let i = index.rem_euclid(count) + 1;
            let (hx, hy) = (halton(i, 2) - 0.5, halton(i, 3) - 0.5);
            // SAFETY: the title's out pointers.
            unsafe {
                x.write(hx);
                y.write(hy);
            }
            crate::dlssevidence::jitter_answered(hx, hy);
            FFX_OK
        }
        QUERY_GPU_MEMORY => {
            QUERIES[2].fetch_add(1, Relaxed);
            let out: *mut u64 = read(desc, 0x10);
            if out.is_null() {
                return FFX_PARAMETER;
            }
            // SAFETY: `FfxApiEffectMemoryUsage`: total, aliasable.
            unsafe {
                out.write_unaligned(0);
                out.add(1).write_unaligned(0);
            }
            FFX_OK
        }
        other => {
            QUERIES[3].fetch_add(1, Relaxed);
            once_unknown("query", other);
            FFX_UNKNOWN_DESCTYPE
        }
    }
}

fn once_unknown(call: &str, kind: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(call, kind = format_args!("{kind:#x}"), "DLSS: a FidelityFX description of a kind not answered (said once)");
    }
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = format_args!("{result:#x}"),
            "DLSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// The perf-quality value for a render-to-output ratio. A size on the
/// title's grid ([`GRID`]) lies a little to either side of its mode's
/// ratio.
fn perf_quality(ratio: f32) -> i32 {
    match ratio {
        r if r >= 0.98 => 5,  // DLAA
        r if r >= 0.65 => 2,  // MaxQuality (0.667)
        r if r >= 0.57 => 1,  // Balanced (0.58)
        r if r >= 0.49 => 0,  // MaxPerf (0.5)
        _ => 3,               // UltraPerformance (0.333)
    }
}

/// How the title's FidelityFX values reach DLSS. [`Feed::DOCUMENTED`] is
/// the mapping both vendors' documents give ([`feature_flags`],
/// [`jitter_offset`], [`mv_scale`], [`wants_auto_exposure`]); each part can
/// be changed for an A/B in the game by a variable read once at start
/// ([`Feed::from_vars`]):
///
/// - `LARP_DLSS_JITTER_SIGN`: a factor on the title's jitter offset, one
///   for both axes or `x,y`: `-1,1` flips x alone, `-1` both; 0.5 and 2
///   (with either sign) are the other configurations of NVIDIA's own jitter
///   debugging (DLSS Programming Guide 3.18.1.1). `LARP_DLSS_JITTER=negate`,
///   the older switch, is `-1`.
/// - `LARP_DLSS_MV_SCALE`: factors on the title's motion-vector scale, one
///   for both axes or `x,y` (`-1` reverses the vectors, `1,-1` flips y).
/// - `LARP_DLSS_MV_JITTERED`: `on` or `off`, DLSS's MVJittered flag in
///   place of the one the title's context gives.
/// - `LARP_DLSS_AUTO_EXPOSURE`: `on` or `off`, DLSS's AutoExposure flag in
///   place of the context's (on where the title gives no exposure texture).
/// - `LARP_DLSS_RESET`: `off` passes none of the title's history resets
///   (camera cuts) to DLSS; a title that asks one at every frame keeps DLSS
///   from ever building its history ([`ResetStreak`] says so in the log).
///
/// Not mapped, on purpose: the title's reactive mask to DLSS's
/// bias-current-colour mask. NVIDIA: "This buffer has not been introduced
/// for use with latest models and should not be used" (Guide 3.15).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Feed {
    pub(crate) jitter_sign: [f32; 2],
    pub(crate) mv_scale: [f32; 2],
    pub(crate) mv_jittered: Option<bool>,
    pub(crate) auto_exposure: Option<bool>,
    pub(crate) title_resets: bool,
}

impl Feed {
    /// The vendors' documented mapping: every value as the title gives it.
    pub(crate) const DOCUMENTED: Feed = Feed {
        jitter_sign: [1.0, 1.0],
        mv_scale: [1.0, 1.0],
        mv_jittered: None,
        auto_exposure: None,
        title_resets: true,
    };

    /// The feed the variables `get` gives (the environment, in a run); a
    /// value not understood leaves its part as documented and is named in
    /// the second part of the answer.
    pub(crate) fn from_vars(get: impl Fn(&str) -> Option<String>) -> (Feed, Vec<String>) {
        let mut feed = Feed::DOCUMENTED;
        let mut bad = Vec::new();
        if get("LARP_DLSS_JITTER").is_some_and(|v| v.trim().eq_ignore_ascii_case("negate")) {
            feed.jitter_sign = [-1.0, -1.0];
        }
        if let Some(v) = get("LARP_DLSS_JITTER_SIGN") {
            match pair(&v).filter(|p| p.iter().all(|s| *s != 0.0 && s.abs() <= 2.0)) {
                Some(p) => feed.jitter_sign = p,
                None => bad.push(format!("LARP_DLSS_JITTER_SIGN={v:?} (1 or -1, or two: \"-1,1\"; at most 2)")),
            }
        }
        if let Some(v) = get("LARP_DLSS_MV_SCALE") {
            match pair(&v).filter(|p| p.iter().all(|s| *s != 0.0)) {
                Some(p) => feed.mv_scale = p,
                None => bad.push(format!("LARP_DLSS_MV_SCALE={v:?} (a factor other than 0, or two: \"-1,1\")")),
            }
        }
        for (key, slot) in [
            ("LARP_DLSS_MV_JITTERED", &mut feed.mv_jittered),
            ("LARP_DLSS_AUTO_EXPOSURE", &mut feed.auto_exposure),
        ] {
            if let Some(v) = get(key) {
                match switch(&v) {
                    Some(on) => *slot = on,
                    None => bad.push(format!("{key}={v:?} (on, off or auto)")),
                }
            }
        }
        if let Some(v) = get("LARP_DLSS_RESET") {
            match switch(&v) {
                Some(on) => feed.title_resets = on.unwrap_or(true),
                None => bad.push(format!("LARP_DLSS_RESET={v:?} (on or off)")),
            }
        }
        (feed, bad)
    }

    /// For the start's line: what differs from the documented mapping.
    fn describe(&self) -> String {
        let mut said = Vec::new();
        if self.jitter_sign != Feed::DOCUMENTED.jitter_sign {
            said.push(format!("jitter sign {},{}", self.jitter_sign[0], self.jitter_sign[1]));
        }
        if self.mv_scale != Feed::DOCUMENTED.mv_scale {
            said.push(format!("motion-vector scale times {},{}", self.mv_scale[0], self.mv_scale[1]));
        }
        if let Some(on) = self.mv_jittered {
            said.push(format!("MVJittered {}", if on { "on" } else { "off" }));
        }
        if let Some(on) = self.auto_exposure {
            said.push(format!("auto exposure {}", if on { "on" } else { "off" }));
        }
        if !self.title_resets {
            said.push("the title's resets not passed".to_owned());
        }
        if said.is_empty() { String::new() } else { format!(", A/B (LARP_DLSS_*): {}", said.join(", ")) }
    }
}

/// One number for both axes, or two (`x,y`; a comma, a space or an `x`
/// between), each finite.
fn pair(v: &str) -> Option<[f32; 2]> {
    let parts: Vec<f32> = v
        .split(|c: char| c == ',' || c == 'x' || c == 'X' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<f32>().ok().filter(|f| f.is_finite()))
        .collect::<Option<_>>()?;
    match parts[..] {
        [both] => Some([both, both]),
        [x, y] => Some([x, y]),
        _ => None,
    }
}

/// `on` or `off` forces, `auto` (or nothing) leaves the context's; None if
/// not understood.
fn switch(v: &str) -> Option<Option<bool>> {
    match v.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Some(Some(true)),
        "off" | "0" | "false" | "no" => Some(Some(false)),
        "auto" | "" => Some(None),
        _ => None,
    }
}

/// DLSS's creation flags (`NVSDK_NGX_DLSS_Feature_Flags`) for a FidelityFX
/// context's (`FfxApiCreateContextUpscaleFlags`), with `auto_exposure` from
/// [`wants_auto_exposure`]:
///
/// - `FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE` (1 << 0) -> `IsHDR` (1 << 0):
///   NVIDIA, "If the input color buffer sent to DLSS is stored in linear
///   space ... set ... IsHDR to 1" (Guide 3.1.2).
/// - no `FFX_UPSCALE_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS` (1 << 1) ->
///   `MVLowRes` (1 << 1): the vectors are at render size, "the preferred
///   option" (Guide 3.6.2).
/// - `FFX_UPSCALE_ENABLE_MOTION_VECTORS_JITTER_CANCELLATION` (1 << 2), "the
///   motion vectors have the jittering pattern applied to them"
///   (`ffx_upscale.h`) -> `MVJittered` (1 << 2), "Set this flag to 1 when
///   the motion vectors do include sub-pixel jitter" (Guide 3.6.2).
/// - `FFX_UPSCALE_ENABLE_DEPTH_INVERTED` (1 << 3), depth "inverted [1..0]"
///   -> `DepthInverted` (1 << 3), "near plane at 1.0 and far plane at 0.0"
///   (Guide 3.8.1).
/// - auto exposure -> `AutoExposure` (1 << 6).
///
/// FidelityFX's infinite depth (1 << 4), dynamic resolution (1 << 6), debug
/// checking (1 << 7) and non-linear colour space (1 << 8) have no DLSS
/// flag. The run seen at 2560x1440 gave 0x29 (HDR, inverted depth, auto
/// exposure) and DLSS got 0x4b (IsHDR, MVLowRes, DepthInverted,
/// AutoExposure): as documented. `feed.mv_jittered` replaces the
/// context's jitter-cancellation bit for an A/B only.
pub(crate) fn feature_flags(ffx: u32, auto_exposure: bool, feed: &Feed) -> i32 {
    let mut flags = 0;
    if ffx & FFX_HDR != 0 {
        flags |= DLSS_IS_HDR;
    }
    if ffx & FFX_DISPLAY_RESOLUTION_MV == 0 {
        flags |= DLSS_MV_LOW_RES;
    }
    if feed.mv_jittered.unwrap_or(ffx & FFX_MV_JITTERED != 0) {
        flags |= DLSS_MV_JITTERED;
    }
    if ffx & FFX_DEPTH_INVERTED != 0 {
        flags |= DLSS_DEPTH_INVERTED;
    }
    if auto_exposure {
        flags |= DLSS_AUTO_EXPOSURE;
    }
    flags
}

/// Whether DLSS finds the exposure itself: as the title's context asks
/// (`FFX_UPSCALE_ENABLE_AUTO_EXPOSURE`), or where the dispatch gives no
/// exposure texture, unless the run forces it (`feed.auto_exposure`).
pub(crate) fn wants_auto_exposure(ffx: u32, exposure_given: bool, feed: &Feed) -> bool {
    feed.auto_exposure.unwrap_or(ffx & FFX_AUTO_EXPOSURE != 0 || !exposure_given)
}

/// DLSS's `Jitter.Offset` for the dispatch's `jitterOffset`: the same
/// numbers, sign and units. AMD: the offsets "are in unit pixel space",
/// put into the projection as `2.0f * jitterX / renderWidth` and
/// `-2.0f * jitterY / renderHeight` (FSR 3.1 manual, "Camera jitter").
/// NVIDIA: "provided in pixel-space at the render target size" and "Use
/// the same co-ordinate and direction system as motion vectors", whose
/// pixel [0,0] is "the upper left of the screen" (DLSS Programming Guide
/// 3.7.3, 3.6.1): x right and y down in render pixels on both sides.
/// `feed.jitter_sign` changes it for an A/B only.
pub(crate) fn jitter_offset(title: [f32; 2], feed: &Feed) -> [f32; 2] {
    [title[0] * feed.jitter_sign[0], title[1] * feed.jitter_sign[1]]
}

/// DLSS's `MV.Scale` for the dispatch's `motionVectorScale`: the same
/// numbers. AMD: "pixelSpaceMV = motionVector * motionVectorScale"
/// (`ffx_upscale.h`), the vectors encoding "the motion from a pixel in the
/// current frame to the position of that same pixel in the previous frame"
/// (FSR 3.1 manual). NVIDIA: the vectors map "a pixel from the current
/// frame to its position in the previous frame" in render pixels, and the
/// scale is for vectors not "in pixel space" (Guide 3.6, 3.6.1, 3.6.3).
/// 0 is taken as 1: NVIDIA's "should never be 0.0f", which its own helper
/// (`nvsdk_ngx_helpers_d3d.h`) also turns into 1. `feed.mv_scale`
/// multiplies it for an A/B only.
pub(crate) fn mv_scale(title: [f32; 2], feed: &Feed) -> [f32; 2] {
    let one = |s: f32| if s == 0.0 { 1.0 } else { s };
    [one(title[0]) * feed.mv_scale[0], one(title[1]) * feed.mv_scale[1]]
}

/// The `Reset` DLSS gets for the dispatch's `reset`: the title's, unless
/// the run passes none (`feed.title_resets`, `LARP_DLSS_RESET=off`).
/// AMD: reset "indicates the camera has moved discontinuously"
/// (`ffx_upscale.h`); NVIDIA: "Set to 1 when scene changes completely", and
/// "Improper use of this can result in temporal flickering, heavy aliasing"
/// (Guide 3.13).
pub(crate) fn reset_passed(title: bool, feed: &Feed) -> bool {
    title && feed.title_resets
}

/// Dispatches in a row that asked a reset after which [`ResetStreak`]
/// speaks: half a second at 60 frames a second, a second at 30. A camera
/// cut asks one.
const RESET_STREAK: u32 = 30;

/// The dispatches in a row that asked a history reset: a title that asks
/// one at every frame leaves DLSS (and FSR) no history, and the picture
/// aliases and flickers as if nothing were upscaled temporally.
pub(crate) struct ResetStreak(AtomicU32);

impl ResetStreak {
    pub(crate) const fn new() -> ResetStreak {
        ResetStreak(AtomicU32::new(0))
    }

    /// A dispatch, with its reset or without: true once a streak reaches
    /// [`RESET_STREAK`] (once for each streak).
    pub(crate) fn note(&self, reset: bool) -> bool {
        if reset {
            self.0.fetch_add(1, Relaxed).saturating_add(1) == RESET_STREAK
        } else {
            self.0.store(0, Relaxed);
            false
        }
    }
}

/// Each mode's preset hint, by its PerfQualityValue (`nvsdk_ngx_defs.h`
/// `NVSDK_NGX_PerfQuality_Value`: MaxPerf 0, Balanced 1, MaxQuality 2,
/// UltraPerformance 3, UltraQuality 4, DLAA 5).
const PRESET_HINTS: [(&std::ffi::CStr, i32); 6] = [
    (c"DLSS.Hint.Render.Preset.DLAA", 5),
    (c"DLSS.Hint.Render.Preset.Quality", 2),
    (c"DLSS.Hint.Render.Preset.Balanced", 1),
    (c"DLSS.Hint.Render.Preset.Performance", 0),
    (c"DLSS.Hint.Render.Preset.UltraPerformance", 3),
    (c"DLSS.Hint.Render.Preset.UltraQuality", 4),
];

/// The preset hinted for a PerfQualityValue ([`perf_quality`]): the one
/// the run asks (`LARP_DLSS_PRESET`), else NVIDIA's default for that mode:
/// "Preset K: Default preset for DLAA/Balanced/Quality modes", "Preset L:
/// Default preset for UltraPerformance mode", "Preset M: Default preset for
/// Performance mode" (Guide 3.12; `nvsdk_ngx_defs.h`). The layer hinted M
/// for every mode before, so Quality, where it renders by default, ran
/// Performance's model.
pub(crate) fn preset_for(quality: i32, asked: Option<u32>) -> u32 {
    asked.unwrap_or(match quality {
        0 => PRESET_M,
        3 => PRESET_L,
        _ => PRESET_K,
    })
}

/// Makes a feature on `list` for a render size up to `render` and an output
/// of `output`.
fn make_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: *mut c_void,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
) -> Option<Feature> {
    let _zone = larp_tracy::zone!("upscaler: make the feature");
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        once_failed("allocating a parameter map", result);
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let quality = perf_quality(render[0] as f32 / output[0].max(1) as f32);
    let flags = feature_flags(ctx.flags, auto_exposure, &ngx.feed);
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"PerfQualityValue", quality);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
    map.set_i32(c"FreeMemOnReleaseFeature", 1);
    for (hint, mode) in PRESET_HINTS {
        map.set_u32(hint, preset_for(mode, ngx.preset));
    }
    let mut handle = std::ptr::null_mut();
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the DLSS feature is made");
    // SAFETY: an open host list, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list, NGX_FEATURE_SUPER_SAMPLING, params, &mut handle) };
    memory("right after the DLSS feature is made");
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        once_failed("creating the feature", result);
        return None;
    }
    CREATED.fetch_add(1, Relaxed);
    *FEATURE_MADE.lock().unwrap_or_else(|e| e.into_inner()) = Some((preset_for(quality, ngx.preset), quality, render, output));
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        preset = preset_name(preset_for(quality, ngx.preset)),
        flags = format_args!("{flags:#x}"),
        "DLSS: feature made"
    );
    Some(Feature { handle: handle as usize, params: params as usize, render, output, auto_exposure })
}

/// A title resource's host copy, made readable as a draw's shader view is
/// (`draw.rs` `readable`): the title hands its upscaler inputs in a layout
/// shaders read them in.
fn input(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    input_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`input`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn input_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    if resource.is_null() {
        return None;
    }
    let aliased = crate::resource::alias_of(resource).is_some_and(|source| crate::texture::alias(list, resource, source));
    #[cfg(feature = "diagnostics")]
    if !aliased
        && let Some(t) = crate::resource::host_resource(resource)
        && crate::texture::title_written(t)
    {
        crate::texture::used(resource);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = aliased;
    crate::list::uses(list, resource, NON_PIXEL_SHADER_RESOURCE);
    crate::resource::host_resource(resource)
}

/// The output's host copy: the title hands its upscaler an output in the
/// unordered access layout.
fn output(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    output_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`output`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn output_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const UNORDERED_ACCESS: u32 = 0x8;
    if resource.is_null() {
        return None;
    }
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    crate::resource::host_resource(resource)
}

/// `ffxDispatch(context, description)`: on an FSR context the runtime's
/// dispatch ([`crate::fsr::dispatch`]), else DLSS evaluated where the
/// title's list stands.
pub extern "system" fn dispatch(context: *mut *mut c_void, desc: *const u8) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: evaluate");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != DISPATCH_UPSCALE {
        once_unknown("dispatch", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`, alive until the title destroys it.
    let ctx = unsafe { &*ctx.cast::<Context>() };
    let title_list = read::<usize>(desc, 0x10) as This;
    // `FfxApiResource`: the resource first, 0x30 bytes each.
    let resource = |offset: usize| read::<usize>(desc, offset) as This;
    let (color, depth, vectors, exposure, out) =
        (resource(0x18), resource(0x48), resource(0x78), resource(0xA8), resource(0x138));
    let (reactive, composition) = (resource(0xD8), resource(0x108));
    let title_jitter: [f32; 2] = [read(desc, 0x168), read(desc, 0x16C)];
    let mut jitter = title_jitter;
    if ctx.fsr.is_none()
        && let Some(ngx) = NGX.get()
    {
        jitter = jitter_offset(jitter, &ngx.feed);
    }
    let scale: [f32; 2] = [read(desc, 0x170), read(desc, 0x174)];
    let render: [u32; 2] = [read(desc, 0x178), read(desc, 0x17C)];
    let upscale: [u32; 2] = [read(desc, 0x180), read(desc, 0x184)];
    let frame_ms: f32 = read(desc, 0x190);
    let pre_exposure: f32 = read(desc, 0x194);
    let reset = read::<u8>(desc, 0x198) != 0;
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if ctx.streak.note(reset) && !SAID.swap(true, Relaxed) {
            tracing::warn!(
                dispatches = RESET_STREAK,
                upscaler = if ctx.fsr.is_some() { "FSR" } else { "DLSS" },
                "upscaler: the title asked a history reset at every one of its last dispatches; the upscaler keeps \
                 no history, so edges alias and flicker (said once; with DLSS, LARP_DLSS_RESET=off passes none)"
            );
        }
    }
    let dispatch_flags: u32 = read(desc, 0x1AC);
    if dispatch_flags != 0 && ctx.fsr.is_none() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(flags = format_args!("{dispatch_flags:#x}"), "DLSS: a dispatch has FidelityFX flags DLSS has no input for (said once)");
        }
    }
    for (i, v) in render.iter().chain(&upscale).enumerate() {
        SIZES[i].store(*v, Relaxed);
    }
    {
        let mut j = JITTER.lock().unwrap_or_else(|e| e.into_inner());
        let j = j.get_or_insert([f32::MAX, f32::MIN, f32::MAX, f32::MIN]);
        *j = [j[0].min(jitter[0]), j[1].max(jitter[0]), j[2].min(jitter[1]), j[3].max(jitter[1])];
    }
    crate::edges::jitter(jitter, ctx.fsr.is_some());
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                jitter = format_args!("{} {}", jitter[0], jitter[1]),
                motion_scale = format_args!("{} {}", scale[0], scale[1]),
                frame_ms,
                pre_exposure,
                reset,
                exposure_given = !exposure.is_null(),
                upscaler = if ctx.fsr.is_some() { "FSR" } else { "DLSS" },
                "upscaler: the title's first upscaler dispatch"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    asked(
        Asked {
            resources: [color, depth, vectors, exposure, out].map(|r| r as usize),
            sizes: [render[0], render[1], upscale[0], upscale[1]],
            reset,
            sound: [pre_exposure.is_finite() && pre_exposure > 0.0, frame_ms.is_finite() && frame_ms > 0.0],
        },
        pre_exposure,
        frame_ms,
    );
    if let Some(fsr) = &ctx.fsr {
        return crate::fsr::dispatch(fsr, ctx.flags, desc, title_list);
    }
    let Some(ngx) = NGX.get() else { return FFX_ERROR };
    let mut code = FFX_ERROR;
    let mut ran = false;
    let (title_depth, title_vectors) = (depth, vectors);
    // Evidence (`crate::dlssevidence`): the jitter of the evaluation before
    // this one, and whether this one's motion vectors are read.
    let jitter_before = crate::dlssevidence::jitter_before(title_jitter);
    let capture = crate::dlssevidence::capture_now();
    // Promote a COMPUTE list to DIRECT BEFORE touching list state or invoking
    // NGX/dlssevidence/dlssfg whenever any upscaler texture (or its alias)
    // requires a DIRECT list (`OwnUsePlan::NeedsDirect`).
    {
        const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_SOURCE: u32 = 0x800;
        crate::list::promote_if_uses_need_direct(
            title_list,
            &[
                (color, NON_PIXEL_SHADER_RESOURCE),
                (depth, NON_PIXEL_SHADER_RESOURCE),
                (depth, COPY_SOURCE),
                (vectors, NON_PIXEL_SHADER_RESOURCE),
                (vectors, COPY_SOURCE),
                (exposure, NON_PIXEL_SHADER_RESOURCE),
                (out, UNORDERED_ACCESS),
            ],
        );
    }
    for _attempt in 0..2 {
        let mut retry_direct = false;
        crate::list::with_state(title_list, |list, state| {
            ran = true;
            let found = (input(list, color), input(list, depth), input(list, vectors), output(list, out));
            if list.has_needs_direct_retry() {
                retry_direct = true;
                return;
            }
            let (Some(color), Some(depth), Some(vectors), Some(out)) = found else {
                SKIPPED.fetch_add(1, Relaxed);
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(
                        colour = found.0.is_some(),
                        depth = found.1.is_some(),
                        motion_vectors = found.2.is_some(),
                        output = found.3.is_some(),
                        "DLSS: a dispatch recorded nothing; a resource the title named has no host copy (false), and the \
                         output keeps what it had (said once; counted)"
                    );
                }
                return;
            };
            let exposure = input(list, exposure);
            if list.has_needs_direct_retry() {
                retry_direct = true;
                return;
            }
            if capture {
                // After `input` brought them up to date, before DLSS reads them.
                let at_output = ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0;
                crate::dlssevidence::capture_vectors(
                    list,
                    title_vectors,
                    if at_output { upscale } else { render },
                    mv_scale(scale, &ngx.feed),
                    (jitter_before, title_jitter),
                    feature_flags(ctx.flags, false, &ngx.feed) & DLSS_MV_JITTERED != 0,
                );
                if list.has_needs_direct_retry() {
                    retry_direct = true;
                    return;
                }
            }
            if exposure.is_none() {
                NO_EXPOSURE.fetch_add(1, Relaxed);
            }
            list.flush_barriers();
            list.mark_recorded();
        let raw = list.list.as_raw();
        let wanted_render = [ctx.max_render[0].max(render[0]), ctx.max_render[1].max(render[1])];
        // The feature for these sizes, made on this list if it is not yet.
        // NGX's creation records into the list (`make_feature`), failed or
        // not: the list's state is NGX's from then on.
        let mut made_here = false;
        let (feature, old) = {
            let mut slot = ctx.feature.lock().unwrap_or_else(|e| e.into_inner());
            // With no exposure texture the feature finds the exposure.
            let auto_exposure = wants_auto_exposure(ctx.flags, exposure.is_some(), &ngx.feed);
            let fits = slot.as_ref().is_some_and(|f| {
                f.output == upscale
                    && render[0] <= f.render[0]
                    && render[1] <= f.render[1]
                    && (f.auto_exposure || !auto_exposure)
            });
            let asked = (wanted_render, upscale, auto_exposure);
            let mut refused = ctx.refused.lock().unwrap_or_else(|e| e.into_inner());
            if fits {
                (slot.clone(), None)
            } else if *refused == Some(asked) {
                (None, slot.take())
            } else {
                made_here = true;
                let made = {
                    let _held = lock();
                    make_feature(ngx, ctx, raw, wanted_render, upscale, auto_exposure)
                };
                *refused = made.is_none().then_some(asked);
                let feature = made.map(Arc::new);
                let old = std::mem::replace(&mut *slot, feature.clone());
                (feature, old)
            }
        };
        // The context's share of a feature replaced goes outside the lock.
        drop(old);
        let Some(feature) = feature else {
            if made_here {
                // A failed creation may have set heaps, a root signature or
                // a pipeline of NGX's: the title's next draw sets its own.
                state.after_foreign(list);
            }
            return;
        };
        let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
        let vectors_scale = mv_scale(scale, &ngx.feed);
        {
            use crate::dlssevidence::{Exposure, Fed, ThisFrame};
            let quality = perf_quality(feature.render[0] as f32 / feature.output[0].max(1) as f32);
            let mut source = Exposure::of(ctx.flags & FFX_AUTO_EXPOSURE != 0, exposure.is_some(), ngx.feed.auto_exposure);
            if feature.auto_exposure && !source.auto() {
                // A feature made with it at an earlier dispatch keeps it.
                source = Exposure::AutoKept;
            }
            crate::dlssevidence::evaluated(
                Fed {
                    render,
                    output: upscale,
                    feature_render: feature.render,
                    perf_quality: quality,
                    preset: preset_for(quality, ngx.preset),
                    jitter_factor: ngx.feed.jitter_sign,
                    phases: crate::dlssevidence::phases(),
                    mv_scale_title: scale,
                    mv_scale_passed: vectors_scale,
                    flags: feature_flags(ctx.flags, feature.auto_exposure, &ngx.feed),
                    exposure: source,
                    resets_passed: ngx.feed.title_resets,
                    reactive: !reactive.is_null(),
                    composition: !composition.is_null(),
                    sharpen: crate::sharpen::strength(),
                    mip_bias: title_mip_bias(),
                },
                ThisFrame {
                    jitter_title: title_jitter,
                    jitter_passed: jitter,
                    pre_exposure,
                    reset: reset_passed(reset, &ngx.feed),
                },
            );
        }
        let result = {
            let _held = lock();
            map.set_resource(c"Color", color);
            map.set_resource(c"Output", out);
            map.set_resource(c"Depth", depth);
            map.set_resource(c"MotionVectors", vectors);
            map.set_resource(c"ExposureTexture", exposure.unwrap_or(std::ptr::null_mut()));
            map.set_f32(c"Jitter.Offset.X", jitter[0]);
            map.set_f32(c"Jitter.Offset.Y", jitter[1]);
            map.set_f32(c"MV.Scale.X", vectors_scale[0]);
            map.set_f32(c"MV.Scale.Y", vectors_scale[1]);
            map.set_i32(c"Reset", i32::from(reset_passed(reset, &ngx.feed)));
            map.set_f32(c"Sharpness", 0.0);
            map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
            map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
            map.set_f32(c"DLSS.Pre.Exposure", sanitize_pre_exposure(pre_exposure));
            map.set_f32(c"DLSS.Exposure.Scale", 1.0);
            map.set_f32(c"FrameTimeDeltaInMsec", frame_ms);
            // SAFETY: an open host list, a live feature and its map.
            unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) }
        };
        // NGX left the list in a state of its own.
        state.after_foreign(list);
        // The list's run needs the feature: released only after it.
        list.hold(Box::new(feature));
        if succeeded(result) {
            EVALUATED.fetch_add(1, Relaxed);
            RESETS.fetch_add(u64::from(reset), Relaxed);
            code = FFX_OK;
            crate::sharpen::record(list, state, out, ctx.flags & FFX_HDR != 0);
            // The frame's depth, motion vectors and camera, for the frame
            // generated at its present.
            crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth: title_depth,
                    vectors: title_vectors,
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter,
                    reset,
                    planes: [read(desc, 0x19C), read(desc, 0x1A0)],
                    fov: read(desc, 0x1A4),
                    depth_inverted: ctx.flags & FFX_DEPTH_INVERTED != 0,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            );
        } else {
            once_failed("evaluating", result);
        }
        });
        if retry_direct
            && crate::list::host_list(title_list).is_some_and(|l| l.take_needs_direct_retry())
            && crate::list::promote_to_direct(title_list)
        {
            continue;
        }
        break;
    }
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                list = format_args!("{:#x}", title_list as usize),
                "DLSS: a dispatch recorded nothing; the list the title named has no host list, and the output keeps \
                 what it had (said once; counted)"
            );
        }
    }
    code
}

// SAFETY: two integers that name NGX objects; they are used under `LOCK`.
unsafe impl Send for Feature {}
// SAFETY: as above.
unsafe impl Sync for Feature {}

/// The report's line (diagnostics builds): what was counted since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if NGX.get().is_none() && !crate::fsr::ready() {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    let jitter = JITTER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let jitter = jitter.map_or("none".to_owned(), |j| format!("x {:.3}..{:.3}, y {:.3}..{:.3}", j[0], j[1], j[2], j[3]));
    let s: Vec<u32> = SIZES.iter().map(|v| v.load(Relaxed)).collect();
    let pre = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let pre = pre.map_or("none".to_owned(), |(p, bad)| format!("{}..{}, {bad} not finite", p[0], p[1]));
    let fsr = crate::fsr::report(frames);
    tracing::debug!(
        "  upscaler (LARP_UPSCALER) per frame: DLSS {:.2} evaluated, {:.2} failed, {:.2} resets, {:.2} dispatches \
         with nothing recorded (no host list or resource), {:.2} without an exposure texture; {fsr}; queries {:.2} \
         phase counts, {:.2} jitters, {:.2} memory, {:.2} other; jitter passed {jitter}; pre-exposure passed {pre}; \
         last render {}x{}, output {}x{}; since the start {} DLSS features made, {} released, {} mode picks answered \
         with FidelityFX",
        per(&EVALUATED),
        per(&FAILED),
        per(&RESETS),
        per(&SKIPPED),
        per(&NO_EXPOSURE),
        per(&QUERIES[0]),
        per(&QUERIES[1]),
        per(&QUERIES[2]),
        per(&QUERIES[3]),
        s[0],
        s[1],
        s[2],
        s[3],
        CREATED.load(Relaxed),
        RELEASED.load(Relaxed),
        FORCED.load(Relaxed),
    );
}

/// The pre-exposure handed to DLSS: the title's when it is a positive
/// finite number, else 1 (none). A NaN, an infinity, zero or a negative
/// value multiplies DLSS's history by itself and poisons every frame after
/// it (black or white frames until a reset); the old check let all but 0
/// through.
pub(crate) fn sanitize_pre_exposure(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::sanitize_pre_exposure;

    #[test]
    fn pre_exposure_is_positive_and_finite() {
        assert_eq!(sanitize_pre_exposure(f32::NAN), 1.0);
        assert_eq!(sanitize_pre_exposure(f32::INFINITY), 1.0);
        assert_eq!(sanitize_pre_exposure(f32::NEG_INFINITY), 1.0);
        assert_eq!(sanitize_pre_exposure(0.0), 1.0);
        assert_eq!(sanitize_pre_exposure(-0.0), 1.0);
        assert_eq!(sanitize_pre_exposure(-1.5), 1.0);
        assert_eq!(sanitize_pre_exposure(0.25), 0.25);
        assert_eq!(sanitize_pre_exposure(1.0), 1.0);
        assert_eq!(sanitize_pre_exposure(f32::MIN_POSITIVE), f32::MIN_POSITIVE);
        assert_eq!(sanitize_pre_exposure(f32::MAX), f32::MAX);
    }
}

/// The FidelityFX-to-DLSS mapping, value by value, against the vendors'
/// documents (the comments of the functions tested).
#[cfg(test)]
mod mapping_tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |key: &str| owned.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn feed(pairs: &[(&str, &str)]) -> Feed {
        let (feed, bad) = Feed::from_vars(vars(pairs));
        assert!(bad.is_empty(), "{bad:?}");
        feed
    }

    const D: &Feed = &Feed::DOCUMENTED;

    #[test]
    fn flag_values_are_the_headers() {
        // `ffx_upscale.h` FfxApiCreateContextUpscaleFlags.
        assert_eq!(
            [FFX_HDR, FFX_DISPLAY_RESOLUTION_MV, FFX_MV_JITTERED, FFX_DEPTH_INVERTED, FFX_AUTO_EXPOSURE],
            [1, 2, 4, 8, 32]
        );
        // `nvsdk_ngx_defs.h` NVSDK_NGX_DLSS_Feature_Flags.
        assert_eq!(
            [DLSS_IS_HDR, DLSS_MV_LOW_RES, DLSS_MV_JITTERED, DLSS_DEPTH_INVERTED, DLSS_AUTO_EXPOSURE],
            [1, 2, 4, 8, 64]
        );
        // `nvsdk_ngx_defs.h` NVSDK_NGX_DLSS_Hint_Render_Preset.
        assert_eq!([PRESET_K, PRESET_L, PRESET_M], [11, 12, 13]);
    }

    #[test]
    fn the_seen_context_gives_the_seen_feature_flags() {
        // The run's log: FidelityFX flags=0x29, DLSS flags=0x4b.
        let auto = wants_auto_exposure(0x29, true, D);
        assert!(auto);
        assert_eq!(feature_flags(0x29, auto, D), 0x4b);
    }

    #[test]
    fn each_fidelityfx_flag_gives_its_dlss_flag() {
        assert_eq!(feature_flags(0, false, D), DLSS_MV_LOW_RES);
        assert_eq!(feature_flags(FFX_HDR, false, D), DLSS_IS_HDR | DLSS_MV_LOW_RES);
        assert_eq!(feature_flags(FFX_DISPLAY_RESOLUTION_MV, false, D), 0);
        assert_eq!(feature_flags(FFX_MV_JITTERED, false, D), DLSS_MV_LOW_RES | DLSS_MV_JITTERED);
        assert_eq!(feature_flags(FFX_DEPTH_INVERTED, false, D), DLSS_MV_LOW_RES | DLSS_DEPTH_INVERTED);
        assert_eq!(feature_flags(0, true, D), DLSS_MV_LOW_RES | DLSS_AUTO_EXPOSURE);
        // Auto exposure comes from `wants_auto_exposure`, not the bit.
        assert_eq!(feature_flags(FFX_AUTO_EXPOSURE, false, D), DLSS_MV_LOW_RES);
        // Infinite depth, dynamic resolution, debug checking, non-linear
        // colour: no DLSS flag.
        assert_eq!(feature_flags(1 << 4 | 1 << 6 | 1 << 7 | 1 << 8, false, D), DLSS_MV_LOW_RES);
    }

    #[test]
    fn auto_exposure_as_the_context_asks_or_without_a_texture() {
        assert!(wants_auto_exposure(FFX_AUTO_EXPOSURE, true, D));
        assert!(wants_auto_exposure(0, false, D));
        assert!(!wants_auto_exposure(0, true, D));
    }

    #[test]
    fn jitter_and_vector_scale_pass_as_the_title_gives_them() {
        assert_eq!(jitter_offset([0.25, -0.375], D), [0.25, -0.375]);
        assert_eq!(jitter_offset([-0.5, 0.5], D), [-0.5, 0.5]);
        assert_eq!(mv_scale([1712.0, 960.0], D), [1712.0, 960.0]);
        assert_eq!(mv_scale([-1712.0, 960.0], D), [-1712.0, 960.0]);
        assert_eq!(mv_scale([1.0, 1.0], D), [1.0, 1.0]);
        // "should never be 0.0f": 1, as NVIDIA's helper does.
        assert_eq!(mv_scale([0.0, 0.0], D), [1.0, 1.0]);
    }

    #[test]
    fn the_title_resets_pass() {
        assert!(reset_passed(true, D));
        assert!(!reset_passed(false, D));
    }

    #[test]
    fn each_mode_hints_nvidias_default_preset() {
        // PerfQualityValue: 0 MaxPerf, 1 Balanced, 2 MaxQuality,
        // 3 UltraPerformance, 4 UltraQuality, 5 DLAA.
        assert_eq!(preset_for(2, None), PRESET_K, "Quality");
        assert_eq!(preset_for(1, None), PRESET_K, "Balanced");
        assert_eq!(preset_for(5, None), PRESET_K, "DLAA");
        assert_eq!(preset_for(4, None), PRESET_K, "Ultra Quality");
        assert_eq!(preset_for(0, None), PRESET_M, "Performance");
        assert_eq!(preset_for(3, None), PRESET_L, "Ultra Performance");
        // LARP_DLSS_PRESET wins for every mode.
        for mode in 0..=5 {
            assert_eq!(preset_for(mode, Some(PRESET_M)), PRESET_M);
        }
    }

    #[test]
    fn each_hint_name_carries_its_modes_number() {
        // NVSDK_NGX_PerfQuality_Value, by the name in each hint: a swapped
        // number in the table would hint one mode another mode's preset.
        for (hint, mode) in PRESET_HINTS {
            let name = hint.to_str().unwrap().rsplit('.').next().unwrap();
            let expected = match name {
                "Performance" => 0,
                "Balanced" => 1,
                "Quality" => 2,
                "UltraPerformance" => 3,
                "UltraQuality" => 4,
                "DLAA" => 5,
                other => panic!("unknown hint {other}"),
            };
            assert_eq!(mode, expected, "{name}");
        }
        let modes: std::collections::BTreeSet<i32> = PRESET_HINTS.iter().map(|(_, m)| *m).collect();
        assert_eq!(modes.len(), 6, "each mode hinted once");
    }

    #[test]
    fn the_phase_count_reaches_nvidias_minimum() {
        // DLSS Programming Guide 3.7.1.1: "Total Phases = Base Phase Count *
        // (Target Resolution / Render Resolution) ^ 2", base 8, as a
        // minimum (its table: Quality 18, Balanced 24, Performance 32,
        // Ultra Performance 72, DLAA 8). The seen run, 1712 for 2560:
        // 8 * 1.4953^2 = 17.89, so at least 18 phases, not 17.
        assert_eq!(jitter_phase_count(1712, 2560), 18, "the seen Quality run");
        assert_eq!(jitter_phase_count(2560, 2560), 8, "DLAA");
        assert_eq!(jitter_phase_count(1280, 2560), 32, "Performance");
        assert_eq!(jitter_phase_count(1280, 3840), 72, "Ultra Performance");
        assert_eq!(jitter_phase_count(1920, 2880), 18, "Quality, exactly 1.5");
        // Exactly the area ratio's 8 times rounded up, in whole numbers:
        // ratios a hair over a whole number (3920 for 4801: 12.0000005)
        // round up too.
        assert_eq!(jitter_phase_count(3920, 4801), 13);
        assert_eq!(jitter_phase_count(2911, 5042), 25);
        assert_eq!(jitter_phase_count(4080, 5201), 14);
        for display in [1280u64, 1920, 2560, 3440, 3840, 4801, 5042] {
            for render in (640..=display).step_by(7) {
                let least = (8 * display * display).div_ceil(render * render);
                assert_eq!(jitter_phase_count(render as u32, display as u32) as u64, least, "{render} for {display}");
            }
        }
    }

    #[test]
    fn the_seen_run_is_quality_and_hints_k() {
        // Render 1712x960 for an output of 2560x1440.
        let quality = perf_quality(1712.0 / 2560.0);
        assert_eq!(quality, 2);
        assert_eq!(preset_for(quality, None), PRESET_K);
    }

    #[test]
    fn the_asked_preset_is_a_letter_or_a_number() {
        assert_eq!(asked_preset(Some("M")), Some(13));
        assert_eq!(asked_preset(Some(" k ")), Some(11));
        assert_eq!(asked_preset(Some("13")), Some(13));
        assert_eq!(asked_preset(Some("Z")), None);
        assert_eq!(asked_preset(Some("")), None);
        assert_eq!(asked_preset(None), None);
    }

    #[test]
    fn a_preset_dlss_no_longer_runs_is_refused() {
        // Removed (A-D) or falling back to the default (G, H, I, N, O):
        // naming one would make the start line name a preset that never ran.
        for v in ["A", "D", "G", "H", "I", "N", "O", "7", "99", "0"] {
            assert_eq!(asked_preset(Some(v)), None, "{v}");
        }
        for (v, n) in [("E", 5), ("F", 6), ("J", 10), ("K", 11), ("L", 12), ("M", 13), ("12", 12)] {
            assert_eq!(asked_preset(Some(v)), Some(n), "{v}");
        }
    }

    #[test]
    fn each_context_keeps_its_own_reset_streak() {
        // One context resets every frame, another never: the first one's
        // streak still reaches the warning.
        let (resets, steady) = (ResetStreak::new(), ResetStreak::new());
        let mut warned = false;
        for _ in 0..RESET_STREAK {
            warned |= resets.note(true);
            assert!(!steady.note(false));
        }
        assert!(warned);
    }

    #[test]
    fn no_variable_is_the_documented_mapping() {
        let (feed, bad) = Feed::from_vars(vars(&[]));
        assert_eq!(feed, Feed::DOCUMENTED);
        assert!(bad.is_empty());
        assert_eq!(feed.describe(), "");
    }

    #[test]
    fn the_jitter_sign_is_asked_per_axis_or_for_both() {
        assert_eq!(feed(&[("LARP_DLSS_JITTER_SIGN", "-1,1")]).jitter_sign, [-1.0, 1.0]);
        assert_eq!(feed(&[("LARP_DLSS_JITTER_SIGN", "1, -1")]).jitter_sign, [1.0, -1.0]);
        assert_eq!(feed(&[("LARP_DLSS_JITTER_SIGN", "-1")]).jitter_sign, [-1.0, -1.0]);
        assert_eq!(feed(&[("LARP_DLSS_JITTER_SIGN", "0.5")]).jitter_sign, [0.5, 0.5]);
        assert_eq!(feed(&[("LARP_DLSS_JITTER_SIGN", "2,-2")]).jitter_sign, [2.0, -2.0]);
        // The older switch, and the new one over it.
        assert_eq!(feed(&[("LARP_DLSS_JITTER", "negate")]).jitter_sign, [-1.0, -1.0]);
        let both = [("LARP_DLSS_JITTER", "negate"), ("LARP_DLSS_JITTER_SIGN", "1,-1")];
        assert_eq!(feed(&both).jitter_sign, [1.0, -1.0]);
        let f = feed(&[("LARP_DLSS_JITTER_SIGN", "-1,1")]);
        assert_eq!(jitter_offset([0.25, 0.125], &f), [-0.25, 0.125]);
        assert_eq!(f.describe(), ", A/B (LARP_DLSS_*): jitter sign -1,1");
    }

    #[test]
    fn the_vector_scale_factor_is_asked_per_axis_or_for_both() {
        let f = feed(&[("LARP_DLSS_MV_SCALE", "1,-1")]);
        assert_eq!(mv_scale([1712.0, 960.0], &f), [1712.0, -960.0]);
        let f = feed(&[("LARP_DLSS_MV_SCALE", "-1")]);
        assert_eq!(mv_scale([1712.0, 960.0], &f), [-1712.0, -960.0]);
        let f = feed(&[("LARP_DLSS_MV_SCALE", "1.5")]);
        assert_eq!(mv_scale([2.0, 4.0], &f), [3.0, 6.0]);
    }

    #[test]
    fn the_switches_force_or_leave_the_context() {
        let f = feed(&[("LARP_DLSS_MV_JITTERED", "on")]);
        assert_eq!(feature_flags(0x29, true, &f), 0x4b | DLSS_MV_JITTERED);
        let f = feed(&[("LARP_DLSS_MV_JITTERED", "off")]);
        assert_eq!(feature_flags(FFX_MV_JITTERED, false, &f), DLSS_MV_LOW_RES);
        assert_eq!(feed(&[("LARP_DLSS_MV_JITTERED", "auto")]), Feed::DOCUMENTED);
        let f = feed(&[("LARP_DLSS_AUTO_EXPOSURE", "off")]);
        assert!(!wants_auto_exposure(0x29, false, &f));
        let f = feed(&[("LARP_DLSS_AUTO_EXPOSURE", "on")]);
        assert!(wants_auto_exposure(0, true, &f));
        let f = feed(&[("LARP_DLSS_RESET", "off")]);
        assert!(!reset_passed(true, &f));
        assert_eq!(feed(&[("LARP_DLSS_RESET", "on")]), Feed::DOCUMENTED);
    }

    #[test]
    fn a_value_not_understood_is_named_and_left_documented() {
        for (key, value) in [
            ("LARP_DLSS_JITTER_SIGN", "0"),
            ("LARP_DLSS_JITTER_SIGN", "3"),
            ("LARP_DLSS_JITTER_SIGN", "left"),
            ("LARP_DLSS_JITTER_SIGN", "1,1,1"),
            ("LARP_DLSS_JITTER_SIGN", "NaN"),
            ("LARP_DLSS_MV_SCALE", "0"),
            ("LARP_DLSS_MV_SCALE", "inf"),
            ("LARP_DLSS_MV_JITTERED", "maybe"),
            ("LARP_DLSS_AUTO_EXPOSURE", "2"),
            ("LARP_DLSS_RESET", "sometimes"),
        ] {
            let (feed, bad) = Feed::from_vars(vars(&[(key, value)]));
            assert_eq!(feed, Feed::DOCUMENTED, "{key}={value}");
            assert_eq!(bad.len(), 1, "{key}={value}");
            assert!(bad[0].starts_with(key), "{bad:?}");
        }
    }

    #[test]
    fn a_reset_at_every_dispatch_is_said_once_a_streak() {
        let streak = ResetStreak::new();
        for _ in 1..RESET_STREAK {
            assert!(!streak.note(true));
        }
        assert!(streak.note(true));
        assert!(!streak.note(true));
        assert!(!streak.note(false));
        // A camera cut now and then is no streak.
        for _ in 0..100 {
            assert!(!streak.note(true));
            assert!(!streak.note(false));
        }
        for _ in 1..RESET_STREAK {
            assert!(!streak.note(true));
        }
        assert!(streak.note(true));
    }
}
