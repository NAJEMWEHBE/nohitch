//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    translated: OnceLock<Option<Translated>>,
    /// A pixel program's quad mask variant ([`Shader::quad_translated`]).
    quad: OnceLock<Option<Translated>>,
    /// Cached result of the ray-tracing structure builder check ([`of_builder`]).
    builder: OnceLock<bool>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table keeps in memory: containers and their bytes,
/// translations and their bytes.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: bytes.to_vec(),
                translated: OnceLock::new(),
                quad: OnceLock::new(),
                builder: OnceLock::new(),
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
pub(crate) struct Translated {
    pub(crate) host: larp_shader::emit::HostShader,
    pub(crate) used: Vec<larp_shader::UsedResource>,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]);
    /// true when its code is not known.
    pub(crate) stores_by_address: bool,
    /// Whether it can store to textures through unordered access
    /// ([`stores_images`]); true when its code is not known.
    pub(crate) stores_images: bool,
    /// A compute program's thread-group size on the console (`numthreads`;
    /// a host group runs one console group, whatever its own size).
    pub(crate) threads: Option<[u32; 3]>,
    /// Whether the console depth-tests the pixel program before it runs
    /// (cached from `native_half` so `quad_translated` never re-parses the container).
    depth_first: bool,
    /// Its code is a replacement's (`crate::shader_replace`), not the translation's.
    pub(crate) replaced: bool,
}

impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        timed(
            &self.translated,
            || {
                let zone = larp_tracy::zone!("shader translation", "{} {}", self.stage, self.hash);
                // The translation and replacement slot checks depend on the host view limit.
                crate::descriptor::host::probe_view_limit();
                let (mut programs, parse_err) = match parse_native_programs(&self.container) {
                    Ok(p) => (Some(p), None),
                    Err(e) => (None, Some(e)),
                };
                let has_interface = crate::shader_replace::has_interface(&self.hash);
                let mut parse_err = parse_err;
                let resolved = resolve_translation(
                    &mut programs,
                    has_interface,
                    |programs| {
                        let ps = programs.as_ref()?;
                        let native = ps.iter().find(|p| {
                            matches!(
                                p.stage,
                                larp_shader::HwStage::Vs
                                    | larp_shader::HwStage::Ps
                                    | larp_shader::HwStage::Ms
                                    | larp_shader::HwStage::Cs
                            )
                        })?;
                        let host =
                            crate::shader_replace::without_translation(&self.hash, self.stage, native)?;
                        Some(native_half(host, programs.take().expect("checked above")))
                    },
                    |programs| {
                        if let Some(e) = parse_err.take() {
                            return Err(e);
                        }
                        let host = crate::shader_cache::host_shader(&self.container)?;
                        Ok(native_half(host, programs.take().unwrap_or_default()))
                    },
                );
                drop(zone);
                let (mut done, without) = match resolved {
                    Ok((t, without)) => {
                        if without {
                            tracing::debug!(
                                stage = self.stage,
                                hash = %self.hash,
                                "shader: does not translate, its replacement is used without a translation"
                            );
                        }
                        (Ok(t), without)
                    }
                    Err(e) => (Err(e), false),
                };
                // `LARP_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("LARP_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                // Our own code for the program in place of the translation's, its bindings the
                // translation's (`shader_replace`); after the save, which keeps the translator's
                // output.
                match &mut done {
                    Ok(t) => {
                        let applied = crate::shader_replace::apply(&self.hash, self.stage, &mut t.host);
                        t.replaced = applied.is_some();
                        if without && applied.is_none() {
                            done = Err("it does not translate, and its replacement was refused".to_owned());
                        }
                    }
                    Err(_) => crate::shader_replace::untranslated(&self.hash, self.stage),
                }
                if let Ok(t) = &done {
                    crate::halves::translated(&self.hash, self.stage, &t.host);
                    crate::shadow_diag::on_shader_translated(
                        &self.hash,
                        self.stage,
                        &t.host,
                        t.threads,
                        t.replaced,
                    );
                    #[cfg(feature = "diagnostics")]
                    if let [made, left] = t.host.lds_meetings
                        && made + left > 0
                    {
                        use std::sync::atomic::Ordering::Relaxed;
                        LDS_MEETINGS[0].fetch_add(1, Relaxed);
                        LDS_MEETINGS[1].fetch_add(u64::from(made), Relaxed);
                        LDS_MEETINGS[2].fetch_add(u64::from(left), Relaxed);
                        tracing::debug!(
                            hash = %self.hash,
                            made,
                            left,
                            "console waves in two host waves: LDS meetings made, and left out where no LDS write lies \
                             since they met"
                        );
                    }
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::trace!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader: translated"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its pipelines' draws are dropped"
                    ),
                }
                if let Some(e) = larp_shader::emit::live_quads_fell_back() {
                    tracing::debug!(
                        hash = %self.hash,
                        error = %e,
                        "killed lanes: leave at the kill in this program, which does not translate with them going on \
                         with their quad"
                    );
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() && self.stage == "pixel" {
                    let kills = larp_shader::emit::live_quad_kills(&self.container);
                    if kills > 0 {
                        use std::sync::atomic::Ordering::Relaxed;
                        LIVE_QUADS[0].fetch_add(1, Relaxed);
                        LIVE_QUADS[1].fetch_add(kills as u64, Relaxed);
                        tracing::trace!(hash = %self.hash, kills, "killed lanes go on with their quad");
                    }
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() {
                    use std::sync::atomic::Ordering::Relaxed;
                    for (k, n) in larp_shader::emit::lane_reads(&self.container).into_iter().enumerate() {
                        if n > 0 {
                            LANE_READS[2 * k].fetch_add(1, Relaxed);
                            LANE_READS[2 * k + 1].fetch_add(n as u64, Relaxed);
                        }
                    }
                }
                done.ok()
            },
        )
    }

    /// A pixel program's quad mask variant, made on first use: its translation
    /// that begins by killing the pixels the draw's quad sample mask leaves out
    /// and is depth-tested after it runs
    /// (`larp_shader::emit::translate_quad_masked`). None for other stages, for
    /// a program that does not translate, and for one whose code is a
    /// replacement's (a replacement has no variant): its draws with a quad
    /// sample mask are drawn whole. Each is said once.
    pub(crate) fn quad_translated(&self) -> Option<&Translated> {
        timed(
            &self.quad,
            || {
                if self.stage != "pixel" {
                    return None;
                }
                let base = self.translated()?;
                if base.replaced {
                    tracing::warn!(
                        hash = %self.hash,
                        "quad mask variant: none for a replaced pixel program, its draws with a quad sample \
                         mask are drawn whole"
                    );
                    return None;
                }
                let zone = larp_tracy::zone!("shader translation (quad mask variant)", "{}", self.hash);
                crate::descriptor::host::probe_view_limit();
                let done = crate::shader_cache::host_shader_quad_masked(&self.container);
                drop(zone);
                match done {
                    Ok(host) => {
                        let first = base.depth_first;
                        let stores = base.stores || base.stores_images;
                        tracing::trace!(
                            hash = %self.hash,
                            depth_tested_first_on_the_console = first,
                            stores,
                            "quad mask variant: translated"
                        );
                        #[cfg(feature = "diagnostics")]
                        crate::draw::quad_variant_translated(first, stores);
                        Some(Translated {
                            host,
                            used: base.used.clone(),
                            stores: base.stores,
                            stores_by_address: base.stores_by_address,
                            stores_images: base.stores_images,
                            threads: base.threads,
                            depth_first: base.depth_first,
                            replaced: false,
                        })
                    }
                    Err(e) => {
                        tracing::warn!(
                            hash = %self.hash,
                            error = %e,
                            "quad mask variant: does not translate, draws with a quad sample mask are drawn whole"
                        );
                        None
                    }
                }
            },
        )
    }
}

/// The time taken to have a shader's translation (or its quad mask
/// variant's), in ns since the start: by the thread that made it (with the
/// cache's read and the console program's parse; a variant's includes its
/// program's translation where that was made for it), and by threads that
/// waited for another's to be made. Read by the "host pipelines: all made" line.
pub(crate) static TRANSLATION_NS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// `cell`'s translation, made by `init` on first use, its time counted in
/// [`TRANSLATION_NS`] unless it was there already.
fn timed(cell: &OnceLock<Option<Translated>>, init: impl FnOnce() -> Option<Translated>) -> Option<&Translated> {
    if let Some(t) = cell.get() {
        return t.as_ref();
    }
    let began = std::time::Instant::now();
    let mut made_here = false;
    let t = cell.get_or_init(|| {
        made_here = true;
        init()
    });
    let ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    TRANSLATION_NS[usize::from(!made_here)].fetch_add(ns, std::sync::atomic::Ordering::Relaxed);
    t.as_ref()
}

/// Parses the container and unpacks its console native programs once.
fn parse_native_programs(container: &[u8]) -> Result<Vec<larp_shader::NativeProgram>, String> {
    use larp_shader::{Container, FourCC};
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    match c.part(FourCC::DXIL) {
        Some(part) => larp_shader::native_programs(part.data).map_err(|e| e.to_string()),
        None => Ok(Vec::new()),
    }
}

/// Whether the console depth-tests the pixel program among `programs` before it
/// runs (its depth control's test-before-the-program bit, 12, with no depth,
/// stencil or coverage export, bits 0 to 2 and 8).
fn is_depth_first(programs: &[larp_shader::NativeProgram]) -> bool {
    use larp_shader::{HwStage, native::StageIo};
    programs.iter().any(|p| {
        matches!((p.stage, &p.io), (HwStage::Ps, StageIo::Ps { db_shader_control, .. })
            if db_shader_control & 1 << 12 != 0 && db_shader_control & (0b111 | 1 << 8) == 0)
    })
}

/// The pixel stage of the quad mask variant of a pipeline that has none, for
/// its first stage `first` (`larp_shader::emit::quad_mask_ps`): it reads
/// nothing of the title's and stores nothing.
pub(crate) fn quad_mask_stage(first: &Shader) -> Option<Arc<Shader>> {
    let host = match larp_shader::emit::quad_mask_ps(&first.translated()?.host.dxil) {
        Ok(host) => host,
        Err(e) => {
            tracing::warn!(first = %first.hash, error = %e, "quad mask variant: no pixel stage made");
            return None;
        }
    };
    let translated = OnceLock::new();
    let _ = translated.set(Some(Translated {
        host,
        used: Vec::new(),
        stores: false,
        stores_by_address: false,
        stores_images: false,
        threads: None,
        depth_first: false,
        replaced: false,
    }));
    Some(Arc::new(Shader {
        stage: "pixel",
        // (not a program's hash: nothing is found by it)
        hash: format!("{}-quad-mask", first.hash),
        container: Vec::new(),
        translated,
        quad: OnceLock::new(),
        builder: OnceLock::new(),
    }))
}

/// [`Translated`] of `host` and the console programs of its container.
fn native_half(host: larp_shader::emit::HostShader, programs: Vec<larp_shader::NativeProgram>) -> Translated {
    use larp_shader::HwStage;
    let (stores, stores_by_address, stores_images) = if programs.is_empty() {
        (true, true, true)
    } else {
        let mut s = false;
        let mut a = false;
        let mut img = false;
        for p in &programs {
            let (ps, pa, pi) = analyze_stores(p);
            s |= ps;
            a |= pa;
            img |= pi;
            if s && a && img {
                break;
            }
        }
        (s, a, img)
    };
    let depth_first = is_depth_first(&programs);
    let threads = programs.iter().find_map(|p| match p.io {
        larp_shader::native::StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    });
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    Translated {
        host,
        used,
        stores,
        stores_by_address,
        stores_images,
        threads,
        depth_first,
        replaced: false,
    }
}

/// The console's ray-tracing structure builder (`XboxBvhBuilder.dll`; its programs are the
/// ones with a spilled user-data table) never runs: its calls are answered by host structures
/// (`crate::bvh`), so its stages are dispatched only when those calls are not hooked. Its
/// pipelines are created by the DLL as any other; none gets a host pipeline, and a dispatch of
/// one is dropped (`draw.rs`).
/// Whether `shaders` are a pipeline of the structure builder (cached once per unique compute shader).
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    *shader.builder.get_or_init(|| {
        parse_native_programs(&shader.container)
            .is_ok_and(|programs| programs.iter().any(larp_shader::spill::is_spilled))
    })
}

/// Whether the title's pipeline `this` is one of the structure builder's.
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// Single-pass GFX10 store analysis returning `(stores, stores_by_address, stores_images)`.
///
/// Decodes `program.code` once and computes:
/// - `stores`: buffer, typed-buffer, scalar-memory, flat or global store/atomic
///   (excluding scratch), or indirect jump (`s_setpc_b64`/`s_swappc_b64`) / unknown opcode.
/// - `stores_by_address`: scalar-memory, flat or global store/atomic (excluding
///   scratch), or indirect jump / unknown opcode.
/// - `stores_images`: `Mimg` image store/atomic or unknown opcode.
/// Returns `(true, true, true)` if the machine code does not decode.
fn analyze_stores(program: &larp_shader::NativeProgram) -> (bool, bool, bool) {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return (true, true, true);
    };
    let (mut stores, mut by_address, mut images) = (false, false, false);
    for i in &code {
        if stores && by_address && images {
            break;
        }
        match i.encoding {
            Encoding::Mubuf | Encoding::Mtbuf => {
                if !stores
                    && i.name().is_none_or(|n| {
                        (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                    })
                {
                    stores = true;
                }
            }
            Encoding::Smem | Encoding::Flat | Encoding::Global => {
                if (!stores || !by_address)
                    && i.name().is_none_or(|n| {
                        (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                    })
                {
                    stores = true;
                    by_address = true;
                }
            }
            Encoding::Sop1 => {
                if (!stores || !by_address)
                    && i.name().is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64"))
                {
                    stores = true;
                    by_address = true;
                }
            }
            Encoding::Mimg => {
                if !images
                    && i.name()
                        .is_none_or(|n| n.contains("store") || n.contains("atomic"))
                {
                    images = true;
                }
            }
            _ => {}
        }
    }
    (stores, by_address, images)
}

/// Decides between the `.interface` fast path (`without_translation`) and full
/// translation so shaders with an `.interface` replacement skip re-running a
/// failing full translation on every launch.
fn resolve_translation<S, E>(
    state: &mut S,
    has_interface: bool,
    mut try_without: impl FnMut(&mut S) -> Option<Translated>,
    try_translate: impl FnOnce(&mut S) -> Result<Translated, E>,
) -> Result<(Translated, bool), E> {
    if has_interface && let Some(t) = try_without(state) {
        return Ok((t, true));
    }
    match try_translate(state) {
        Ok(t) => Ok((t, false)),
        Err(e) => {
            if !has_interface && let Some(t) = try_without(state) {
                Ok((t, true))
            } else {
                Err(e)
            }
        }
    }
}

/// Warms `Shader::translated()` / `Shader::quad_translated()` outside the
/// pipeline compile gate so workers do not hold compile slots while translating
/// shared shaders.
#[allow(dead_code)]
pub(crate) fn pretranslate_shaders(shaders: &[Arc<Shader>], quad: bool) {
    for shader in shaders {
        if !matches!(shader.stage, "vertex" | "pixel" | "mesh" | "compute") {
            continue;
        }
        if quad && shader.stage == "compute" {
            continue;
        }
        if quad && shader.stage == "pixel" {
            let _ = shader.quad_translated();
        } else {
            let _ = shader.translated();
        }
    }
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    host: Arc<make::Pending>,
    /// Its quad mask variant's ([`quad_pipeline`]): the one queued at the
    /// start if the list had it (`make::listed`), else queued when a draw
    /// first asks for it.
    quad: OnceLock<Arc<make::Pending>>,
    /// One of the ray-tracing structure builder's ([`of_builder`]): never made nor run.
    builder: bool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::trace!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "pipeline: first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// The quad mask variant of a title pipeline's host pipeline: its pixel
/// program's variant in place of the program (`Shader::quad_translated`), or a
/// pixel stage that kills by the mask where it has none, and the sample mask
/// all enabled (the quad mask takes the pipeline's place). Queued on first use;
/// `None` while it is being made, or if it cannot be made.
pub(crate) fn quad_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    make::ready(p.quad.get_or_init(|| make::shared(make::Pending::quad_of(&p.host))))
}

/// Host pipelines queued and not made yet.
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// For the frame line, since it last asked: draws and dispatches that
/// waited for their pipeline on the title's threads, the microseconds they
/// waited, the pipelines made there, and the draws and dispatches dropped
/// with their pipeline not made (`make::title_stood`).
pub(crate) fn title_stood() -> [u64; 4] {
    make::title_stood()
}

/// For the performance overlay at each frame: the microseconds of
/// [`title_stood`] as they stand (not taken), and the pipelines made of
/// those ever queued.
pub(crate) fn waited_us_now() -> u64 {
    make::stood_us_now()
}

pub(crate) fn finished_total() -> u64 {
    make::finished_total()
}

/// When the queue of host pipelines last emptied (the performance
/// overlay's).
pub(crate) fn emptied_at() -> Option<std::time::Instant> {
    make::emptied_at()
}

/// Host pipelines, for the performance panel: made (compiled by the
/// driver) and loaded from the library since the start; being made now (our
/// translation and the driver's compile), and queued and not made yet.
pub(crate) fn host_counts() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [blobs::MADE.load(Relaxed), blobs::LOADED.load(Relaxed), make::making_now(), make::waiting()]
}

/// How many pipelines may compile at once now with `avail_commit_bytes` of
/// commit headroom ([`effective_compile_slots`] of the workers started); 0
/// before any worker started. Atomic loads only, no lock, nothing said.
pub(crate) fn compile_slots_now(avail_commit_bytes: u64) -> u64 {
    make::compile_slots_of(make::workers_started(), avail_commit_bytes)
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(feature = "diagnostics")]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "LARP_SKIP_PIPELINES: expects 16-digit shader hashes, this one is ignored"
                );
                None
            }
        })
        .collect()
}

fn skipped_shader(shaders: &[Arc<Shader>]) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("LARP_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(&pipeline(this).shaders).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(&p.shaders)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| {
                let why = make::missing(&p.host);
                if why.as_deref() == Some("being made") {
                    make::note_dropped(&p.host);
                }
                why
            })
    };
    if let Some(why) = why {
        note_why_of(this, why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why(why: String) {
    note_why_of(std::ptr::null_mut(), why);
}

/// [`note_why`] for a draw or dispatch of `this`: its listing line names
/// the pipeline's programs (and whether they are the structure builder's).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why_of(this: This, why: String) {
    crate::capture::op(0, || {
        let mut line = format!("DROPPED {why}");
        if !this.is_null() {
            let p = pipeline(this);
            for shader in &p.shaders {
                line.push_str(" | ");
                line.push_str(&shader.hash);
                if p.builder {
                    line.push_str(" (the structure builder's)");
                }
            }
        }
        line
    });
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    graphics: Option<Box<host::GraphicsState>>,
    mut record: created::Record,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline: created");
    let host = make::Pending::new(shaders.clone(), graphics);
    let builder = of_builder(&shaders);
    // The structure builder's are never made; every other is queued for
    // the workers now, and listed for the next start.
    let host = if builder || shaders.is_empty() {
        Arc::new(host)
    } else {
        for s in &shaders {
            record.shader(s);
        }
        created::note(host.key(), &record, &shaders);
        make::created(host)
    };
    let quad = OnceLock::new();
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host,
        quad,
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(shaders, None, created::Record::new(false), iid, out)
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        None,
        created::Record::new(false),
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    let mut graphics = host::GraphicsState::default();
    let mut record = created::Record::new(true);
    let mut at = 0;
    while at + 8 <= desc.size {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject: of unknown size, the rest of the description is ignored"
            );
            break;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        // SAFETY: a whole subobject of this kind, `size` bytes, lies at `at`.
        unsafe {
            if graphics.read(kind, desc.stream.add(at)) {
                record.subobject(kind, desc.stream.add(at), size);
            }
        }
        at += size;
    }
    hand_out(shaders, Some(Box::new(graphics)), record, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

pub(crate) mod pack;
pub(crate) mod played;
mod blobs;
mod created;
pub(crate) mod host;
mod make;
pub mod prewarm;
mod rootsig_cache;

/// Has the blobs' writer append to the lists of the title's creations
/// (`blobs::save_soon`) and runs the in-world commit safety valve; called by the host's sweep.
pub(crate) fn save_lists_soon() {
    blobs::save_soon();
    make::check_commit_safety_valve();
}

/// The pipelines' part of the report when the host device is removed
/// (`blobs::removal_note`).
pub(crate) fn removal_note() -> String {
    blobs::removal_note()
}

/// `dump` prints every thread's stack (`larp_loader::dump_stacks`); the
/// stall observer calls it once a run, at its second report of a stall
/// (`crate::stall`).
pub fn stacks_at_stall(dump: fn()) {
    crate::stall::stacks_with(dump);
}

/// Keeps compiled host pipelines, and the list of the pipelines the title
/// creates, in `dir` (a folder of the cache) across runs.
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    blobs::use_pipeline_cache(dir);
}

/// The title's watchdog heartbeat is at `at` (`larp_loader::watchdog_heartbeat`):
/// while the title's threads wait for pipelines it is fed ([`make`]).
pub fn feed_watchdog_at(at: usize) {
    make::feed_watchdog_at(at);
}

/// Whether the title is kept at its menu while its pipelines are made
/// (`make::holding_input`).
pub fn holding_input() -> bool {
    make::holding_input()
}

/// Holds the calling title thread until every queued pipeline is made
/// (`make::wait_until_all_made`).
pub fn wait_until_all_made() {
    make::wait_until_all_made();
}

/// The pipelines' line of a load that lasts too long (`crate::loading`).
pub(crate) fn loading_line() -> String {
    make::loading_line()
}

/// What the PC can still commit, in bytes (`make::available_commit_bytes`);
/// `None` when the system does not say.
pub fn available_commit_bytes() -> Option<u64> {
    make::available_commit_bytes()
}

/// How many pipelines may compile at once with `avail_commit_bytes` of
/// commit headroom and `max_workers` threads (`make::effective_compile_slots`):
/// one per 512 MiB over `LARP_COMMIT_RESERVE_GB` (default 2 GiB), 1 to `max_workers`.
/// The offline `translate --pipelines` holds its threads to it too.
pub fn effective_compile_slots(max_workers: usize, avail_commit_bytes: u64) -> usize {
    make::effective_compile_slots(max_workers, avail_commit_bytes)
}

/// The worker count `LARP_PIPELINE_WORKERS` asks for, given its `value`,
/// held to 1 to 24 (`make::workers_override`).
pub fn pipeline_workers_override(value: Option<&str>) -> Option<usize> {
    make::workers_override(value)
}

pub use make::{PrewarmMode, commit_reserve_override, effective_compile_slots_with_reserve};

/// Supplies the clean-room early-pipeline seed keys used on first-run Smart Pre-warm.
pub fn use_early_pipeline_seed(seed: &'static [&'static str]) {
    make::set_early_seed(seed);
}

/// Records the latest frame pacing measurement for gentle Background Tail throttling.
pub(crate) fn note_frame_pacing(frame_time_us: u32, target_interval_us: u32) {
    make::note_frame_pacing(frame_time_us, target_interval_us);
}

/// Records whether the swapchain is currently occluded (minimized/covered) so Background
/// Tail can ramp to full normal-priority speed while the user is not viewing gameplay.
pub(crate) fn note_present_occluded(occluded: bool) {
    make::note_present_occluded(occluded);
}

/// Records the average draws per frame from the host's 1-second frame counter so pipeline
/// commit guards can distinguish pre-world menu/loading from active in-world gameplay and
/// run the in-world commit safety valve.
pub(crate) fn note_world_draws(draws_per_frame: u64) {
    make::note_world_draws(draws_per_frame);
    if making() == 0 {
        log_cmp_mip0_shortcuts_once();
    }
}

/// Records how many logical CPUs are left free outside the title's thread-placement core mask
/// so in-world Background Tail can scale its guaranteed worker floor (`2..=4`).
pub fn set_free_tail_cores(free_cores: usize) {
    make::set_free_tail_cores(free_cores);
}

/// Before the host device is made (`blobs::prepare_host`).
pub(crate) fn prepare_host() {
    blobs::prepare_host();
}

/// At the end of a run: the pipelines' blobs still queued are written
/// (`blobs::end`), and the title's creations the lists on disk lack
/// (`created::save`).
pub fn save_pipeline_cache() {
    log_cmp_mip0_shortcuts_once();
    blobs::end();
    blobs::save_created();
}

/// Logs the accumulated SM 6.6 comparison mip-0 shortcut counts once per run
/// when at least one shader used a comparison mip-0 shortcut.
pub(crate) fn log_cmp_mip0_shortcuts_once() {
    if let Some(summary) = larp_shader::emit::take_cmp_mip0_shortcut_summary_once() {
        tracing::info!(
            "shader: comparison mip-0 shortcuts (SM 6.6 lacks SampleCmpLevel): {summary}"
        );
    }
}

/// The diagnostics report's line of the pipeline blobs (`blobs::report`).
#[cfg(feature = "diagnostics")]
pub(crate) fn blobs_report() {
    blobs::report();
}

/// Pixel programs translated (or taken from the cache) whose killed lanes go on with their
/// quad, and their kills (`larp_shader::emit::live_quad_kills`).
#[cfg(feature = "diagnostics")]
static LIVE_QUADS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Compute programs translated (or taken from the cache), not replaced, whose console waves run
/// as two host waves that meet around their LDS accesses, with their meetings made and left out
/// (`larp_shader::emit::HostShader::lds_meetings`).
#[cfg(feature = "diagnostics")]
static LDS_MEETINGS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The diagnostics report's line of [`LDS_MEETINGS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lds_meetings_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "compute programs whose console waves are two host waves meeting around their LDS accesses: {} \
         translated since the start, {} meetings made in them and {} left out where no LDS write lies since \
         they met (each named in a line \"console waves in two host waves\")",
        LDS_MEETINGS[0].load(Relaxed),
        LDS_MEETINGS[1].load(Relaxed),
        LDS_MEETINGS[2].load(Relaxed)
    );
}

/// Programs translated (or taken from the cache) that read other lanes as the console's lanes, and
/// those instructions, by kind (`larp_shader::emit::lane_reads`): pixel reads within a quad,
/// compute samples with implicit derivatives, `ds_bpermute_b32` in a compute wave of 64.
#[cfg(feature = "diagnostics")]
static LANE_READS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The diagnostics report's line of [`LANE_READS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lane_reads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    let n = |k: usize| LANE_READS[k].load(Relaxed);
    tracing::debug!(
        "cross-lane reads as the console's, translated since the start: pixel programs reading within their \
         quads through quad operations (helper lanes included) {} ({} reads); compute programs sampling by \
         gradients from their quads {} ({} samples); compute programs permuting within each half of a wave of \
         64 {} ({} permutes)",
        n(0),
        n(1),
        n(2),
        n(3),
        n(4),
        n(5)
    );
}

/// The diagnostics report's line of [`LIVE_QUADS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn live_quads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "pixel programs whose killed lanes go on with their quad (structure::live_quad_sources): {} \
         translated since the start, {} kills in them (each named in a line \"killed lanes go on \
         with their quad\")",
        LIVE_QUADS[0].load(Relaxed),
        LIVE_QUADS[1].load(Relaxed)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_shader::{HwStage, NativeProgram, native::StageIo};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_program(words: &[u32]) -> NativeProgram {
        let mut code = Vec::with_capacity(words.len() * 4);
        for &w in words {
            code.extend(w.to_le_bytes());
        }
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 4,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::None,
            code,
        }
    }

    const S_ENDPGM: u32 = (0x17F << 23) | (0x001 << 16);
    const fn sop1(op: u32) -> u32 {
        (0x17D << 23) | ((op & 0xFF) << 8)
    }
    const fn mubuf(op: u32) -> [u32; 2] {
        [(0x38 << 26) | ((op & 0x7F) << 18) | (((op >> 7) & 1) << 25), 0]
    }
    const fn mtbuf(op: u32) -> [u32; 2] {
        [(0x3A << 26) | ((op & 0x7) << 16), ((op >> 3) & 1) << 21]
    }
    const fn smem(op: u32) -> [u32; 2] {
        [(0x3D << 26) | ((op & 0xFF) << 18), 0]
    }
    const fn flat_seg(seg: u32, op: u32) -> [u32; 2] {
        [(0x37 << 26) | ((op & 0x7F) << 18) | ((seg & 3) << 14), 0]
    }
    const fn mimg(op: u32) -> [u32; 2] {
        [(0x3C << 26) | ((op & 0x7F) << 18) | ((op >> 7) & 1), 0]
    }

    #[test]
    fn analyze_stores_matches_three_pass_reference_across_all_encodings() {
        let cases: Vec<(&str, NativeProgram, (bool, bool, bool))> = vec![
            ("pure s_endpgm", make_program(&[S_ENDPGM]), (false, false, false)),
            ("mubuf load", make_program(&[mubuf(0x00c)[0], 0, S_ENDPGM]), (false, false, false)),
            ("mubuf store", make_program(&[mubuf(0x01c)[0], 0, S_ENDPGM]), (true, false, false)),
            ("mubuf atomic", make_program(&[mubuf(0x059)[0], 0, S_ENDPGM]), (true, false, false)),
            ("mubuf unknown", make_program(&[mubuf(0x07f)[0], 0, S_ENDPGM]), (true, false, false)),
            ("mtbuf load", make_program(&[mtbuf(0x000)[0], mtbuf(0x000)[1], S_ENDPGM]), (false, false, false)),
            ("mtbuf store", make_program(&[mtbuf(0x004)[0], mtbuf(0x004)[1], S_ENDPGM]), (true, false, false)),
            ("smem load", make_program(&[smem(0x000)[0], 0, S_ENDPGM]), (false, false, false)),
            ("smem store", make_program(&[smem(0x010)[0], 0, S_ENDPGM]), (true, true, false)),
            ("smem scratch store", make_program(&[smem(0x015)[0], 0, S_ENDPGM]), (false, false, false)),
            ("smem atomic", make_program(&[smem(0x042)[0], 0, S_ENDPGM]), (true, true, false)),
            ("smem unknown", make_program(&[smem(0x0fe)[0], 0, S_ENDPGM]), (true, true, false)),
            ("flat load", make_program(&[flat_seg(0, 0x00c)[0], 0, S_ENDPGM]), (false, false, false)),
            ("flat store", make_program(&[flat_seg(0, 0x01c)[0], 0, S_ENDPGM]), (true, true, false)),
            ("scratch store", make_program(&[flat_seg(1, 0x01c)[0], 0, S_ENDPGM]), (false, false, false)),
            ("global load", make_program(&[flat_seg(2, 0x00c)[0], 0, S_ENDPGM]), (false, false, false)),
            ("global store", make_program(&[flat_seg(2, 0x01c)[0], 0, S_ENDPGM]), (true, true, false)),
            ("mimg sample", make_program(&[mimg(0x020)[0], 0, S_ENDPGM]), (false, false, false)),
            ("mimg store", make_program(&[mimg(0x008)[0], 0, S_ENDPGM]), (false, false, true)),
            ("mimg atomic", make_program(&[mimg(0x011)[0], 0, S_ENDPGM]), (false, false, true)),
            ("mimg unknown", make_program(&[mimg(0x07f)[0], 0, S_ENDPGM]), (false, false, true)),
            ("sop1 s_mov_b32", make_program(&[sop1(0x003), S_ENDPGM]), (false, false, false)),
            ("sop1 s_setpc_b64", make_program(&[sop1(0x020)]), (true, true, false)),
            ("sop1 s_swappc_b64", make_program(&[sop1(0x021), S_ENDPGM]), (true, true, false)),
            ("sop1 unknown", make_program(&[sop1(0x0fe), S_ENDPGM]), (true, true, false)),
            (
                "mubuf store + mimg store",
                make_program(&[mubuf(0x01c)[0], 0, mimg(0x008)[0], 0, S_ENDPGM]),
                (true, false, true),
            ),
            (
                "global store + mimg atomic",
                make_program(&[flat_seg(2, 0x01c)[0], 0, mimg(0x011)[0], 0, S_ENDPGM]),
                (true, true, true),
            ),
            (
                "undecodable non-multiple-of-4",
                NativeProgram {
                    stage: HwStage::Cs,
                    wave64: true,
                    vgprs: 0,
                    layout: Vec::new(),
                    used: Vec::new(),
                    io: StageIo::None,
                    code: vec![1, 2, 3],
                },
                (true, true, true),
            ),
            (
                "undecodable unknown encoding",
                make_program(&[0xfc00_0000]),
                (true, true, true),
            ),
        ];

        fn ref_three_pass(program: &NativeProgram) -> (bool, bool, bool) {
            use larp_shader::gfx10::{Encoding, decode};
            let Ok(code) = decode(&program.code) else {
                return (true, true, true);
            };
            let s = code.iter().any(|i| match i.encoding {
                Encoding::Mubuf
                | Encoding::Mtbuf
                | Encoding::Smem
                | Encoding::Flat
                | Encoding::Global => i
                    .name()
                    .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")),
                Encoding::Sop1 => i
                    .name()
                    .is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
                _ => false,
            });
            let a = code.iter().any(|i| match i.encoding {
                Encoding::Smem | Encoding::Flat | Encoding::Global => i
                    .name()
                    .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")),
                Encoding::Sop1 => i
                    .name()
                    .is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
                _ => false,
            });
            let img = code.iter().any(|i| {
                matches!(i.encoding, Encoding::Mimg)
                    && i.name().is_none_or(|n| n.contains("store") || n.contains("atomic"))
            });
            (s, a, img)
        }

        for (label, prog, expected) in cases {
            assert_eq!(ref_three_pass(&prog), expected, "reference mismatch on {label}");
            assert_eq!(analyze_stores(&prog), expected, "analyze_stores failed on {label}");
        }
    }

    #[test]
    fn of_builder_caches_result_on_shader() {
        let cs = Arc::new(Shader {
            stage: "compute",
            hash: "0123456789abcdef".to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            builder: OnceLock::new(),
        });
        assert!(cs.builder.get().is_none());
        assert!(!of_builder(&[cs.clone()]));
        assert_eq!(cs.builder.get(), Some(&false), "of_builder must cache its result on Shader");

        // Pre-populated `OnceLock` is honored without re-parsing container bytes.
        let cached_true = Arc::new(Shader {
            stage: "compute",
            hash: "fedcba9876543210".to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            builder: {
                let lock = OnceLock::new();
                let _ = lock.set(true);
                lock
            },
        });
        assert!(of_builder(&[cached_true]));
    }

    #[test]
    fn pretranslate_shaders_warms_supported_stages_and_skips_others() {
        let vs = Arc::new(Shader {
            stage: "vertex",
            hash: "aaaaaaaaaaaaaaaa".to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            builder: OnceLock::new(),
        });
        let ps = Arc::new(Shader {
            stage: "pixel",
            hash: "bbbbbbbbbbbbbbbb".to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            builder: OnceLock::new(),
        });
        let gs = Arc::new(Shader {
            stage: "geometry",
            hash: "cccccccccccccccc".to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            builder: OnceLock::new(),
        });

        let cs = Arc::new(Shader {
            stage: "compute",
            hash: "dddddddddddddddd".to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            builder: OnceLock::new(),
        });

        pretranslate_shaders(&[vs.clone(), ps.clone(), gs.clone()], false);
        assert!(vs.translated.get().is_some(), "vertex shader should be warmed");
        assert!(ps.translated.get().is_some(), "pixel shader should be warmed");
        assert!(gs.translated.get().is_none(), "unsupported geometry stage should be skipped");
        assert!(ps.quad.get().is_none(), "quad variant should not be warmed when quad=false");

        pretranslate_shaders(&[ps.clone(), cs.clone()], true);
        assert!(ps.quad.get().is_some(), "quad variant should be warmed when quad=true");
        assert!(cs.translated.get().is_none(), "compute shader should be skipped when quad=true");

        pretranslate_shaders(&[cs.clone()], false);
        assert!(cs.translated.get().is_some(), "compute shader should be warmed when quad=false");
    }

    fn dummy_translated() -> Translated {
        Translated {
            host: larp_shader::emit::HostShader {
                stage: HwStage::Cs,
                dxil: Vec::new(),
                user_data: Vec::new(),
                samplers: Vec::new(),
                static_samplers: Vec::new(),
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                root_indexed_views: Vec::new(),
                half_views: Vec::new(),
                half_accesses: 0,
                lds_meetings: [0; 2],
                constant_reads: Vec::new(),
                slot_views: Vec::new(),
                wave64_form: larp_shader::emit::Wave64Form::NotApplicable,
                wave64_rule_fell_through: false,
            },
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            threads: None,
            depth_first: false,
            replaced: false,
        }
    }

    #[test]
    fn resolve_translation_uses_interface_fast_path_without_running_translator() {
        let translate_calls = AtomicUsize::new(0);
        let mut state = 1u32;
        let (_, without) = resolve_translation::<u32, &str>(
            &mut state,
            true,
            |_| Some(dummy_translated()),
            |_| {
                translate_calls.fetch_add(1, Ordering::Relaxed);
                Err("should not run")
            },
        )
        .unwrap();
        assert!(without, "should report without_translation=true");
        assert_eq!(
            translate_calls.load(Ordering::Relaxed),
            0,
            "full translation must be skipped when .interface replacement succeeds"
        );

        // If `without_translation` declines (None), fall back cleanly to full translation.
        let (_, without) = resolve_translation::<u32, &str>(
            &mut state,
            true,
            |_| None,
            |_| {
                translate_calls.fetch_add(1, Ordering::Relaxed);
                Ok(dummy_translated())
            },
        )
        .unwrap();
        assert!(!without);
        assert_eq!(translate_calls.load(Ordering::Relaxed), 1);

        // Without `.interface`, runs full translation first and still falls back if error + Some.
        let err = resolve_translation::<u32, &str>(
            &mut state,
            false,
            |_| Some(dummy_translated()),
            |_| {
                translate_calls.fetch_add(1, Ordering::Relaxed);
                Err("untranslatable")
            },
        );
        assert!(err.is_ok(), "fallback after translation error should still work");
        assert!(err.unwrap().1);
        assert_eq!(translate_calls.load(Ordering::Relaxed), 2);
    }
}
