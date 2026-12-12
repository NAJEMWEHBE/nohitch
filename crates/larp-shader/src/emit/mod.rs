//! DXIL emission (decision 0003, step 3): a console vertex, pixel, compute
//! or mesh shader as a PC DXIL container (SM 6.6) that host D3D12 accepts.
//! Compute shaders keep the console's thread-group size; one that depends
//! on the lane layout (cross-lane operations) declares the console's wave
//! size (`WaveSize`), so the host device must support it.
//!
//! What the host binds for a translated shader ([`HostShader`]):
//!
//! * **User data** at `b0, space 0` (32-bit root constants or a constant
//!   buffer, per stage): dword `index` holds a root parameter's value, as
//!   [`UserData`] lists. A root-constant dword is the constant. A view
//!   table (CBV/SRV/UAV) is the byte offset of its list in
//!   `t<`[`SLOT_TABLES`]`>` times 8 (below); a sampler table is the byte
//!   offset of its first descriptor in its heap, the descriptor index times
//!   16 (the console's descriptor size). The code adds offsets in the
//!   console's units (32 bytes a view descriptor, 16 a sampler). The heap
//!   bases of dynamic resources are 0 and not listed.
//! * **Descriptors** through SM 6.6 `ResourceDescriptorHeap[]` and
//!   `SamplerDescriptorHeap[]`. The root signature needs
//!   `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED`.
//!   - A view descriptor loaded through a root parameter of type `Table` is
//!     the view at the heap slot the host wrote in dword (address / 32) of
//!     the raw buffer `t<`[`SLOT_TABLES`]`>` in [`ROOT_CBV_SPACE`] (listed
//!     in [`HostShader::root_srvs`]): the stage's lists of host view slots,
//!     one per view table.
//!   - A table's constant view is no descriptor of its own: the dword of
//!     its list says where its constants lie, in the raw view of the title
//!     memory the card reads in place ([`heap_view_slot`], by offset:
//!     [`CONSTANTS_IN_HEAP`]) or at the start of a raw view the host made
//!     for them, and the scalar loads of the console code read raw bytes
//!     there.
//!   - A sampler descriptor through a table, and any descriptor through the
//!     heap itself (root types `ResourceHeap`, `SamplerHeap`: an index the
//!     program computes), is at the index the console address gives: the
//!     host heaps keep the title's order for the title's own slots. A
//!     computed view index is clamped to [`view_title_limit`], the null
//!     slot that ends the title's slots in the host heap.
//! * **Immediate samplers** as static samplers `s<n>, space 0`, `n` the
//!   position in [`HostShader::samplers`] (the console sampler words) and
//!   [`HostShader::static_samplers`] (the same decoded into a D3D12 static
//!   sampler description). Comparison sampling: an
//!   immediate sampler it uses has a comparison filter there (bit 0x80);
//!   a heap sampler it uses must be a comparison sampler on the host.
//! * **Root CBVs and root SRVs** (raw buffers) as root descriptors
//!   `b<i>` / `t<i>` in [`ROOT_CBV_SPACE`], `i` the title's root parameter
//!   index ([`HostShader::root_cbvs`], [`HostShader::root_srvs`]); the
//!   address the title sets is the buffer's.
//! * **Vertex fetch**. The title's mesh and
//!   vertex programs fetch vertices themselves with typed-format loads
//!   (`tbuffer_load_format_*`): the format (8_8_8_8 unorm, 16_16 snorm,
//!   2_10_10_10 unorm, 8_8_8_8 and 16_16_16_16 uint...) is in the
//!   instruction, so the translation reads raw bytes and converts them
//!   itself. Their descriptors are built around a root SRV (stride 1, no
//!   record limit): the host binds the root SRV `t<slot>` above with the
//!   address the title sets, nothing more. The vertex index, the stride
//!   and the attribute offset are the shader's own arithmetic on data in
//!   that buffer (per-stream headers), not descriptor fields.
//! * **Buffer views in the heap** are declared by how the shader reads
//!   them: raw (ByteAddressBuffer) for dword loads and stores, atomics and
//!   typed-format loads without an index; structured with the used-resource
//!   entry's stride when indexed; typed with four 32-bit float channels for
//!   `buffer_load_format_*` and `buffer_store_format_*`. The host's view at
//!   that index must be of that kind and start at the console descriptor's
//!   base address (raw: `R32_TYPELESS` with the raw flag), whatever kind the
//!   title's view description says. Typed-format loads from heap
//!   descriptors (1,024 world compute programs, ray-tracing material
//!   resolves) read raw views this way.
//!
//! * **Texture atomics** use a scalar integer UAV. The host binds R32_UINT
//!   for 32-bit operations and R32G32_UINT for 64-bit operations. The latter
//!   require SM 6.6 atomic support on typed and descriptor-heap resources.
//!
//! Entry points: [`translate`] (container bytes as the title passes them
//! at pipeline creation → [`HostShader`]), [`emit`] (the same with the
//! earlier stages already run). The root constants of each stage must
//! cover [`HostShader::user_data_dwords`]. Stability: these types and the
//! binding scheme are what pipeline creation builds on; changes are
//! announced.
//! * **Signatures** as the console container has them (same semantics,
//!   registers and masks), so the input layout and stage linking are the
//!   title's; pixel outputs are plain 32-bit values.
//! * **Mesh shaders** ([`HwStage::Ms`], `ms_6_6`): user data and
//!   descriptors as above (the root constants visible to the mesh stage);
//!   the pipeline is a mesh pipeline (pipeline-state stream, no input
//!   layout) with the title's pixel shader. The thread group is the
//!   console's in lanes (`[numthreads]` in the DXIL), the vertex and
//!   primitive maxima its own, triangles only, no wave size required. The
//!   console numbers groups in x only: the draw path passes the title's
//!   count as `DispatchMesh(x, 1, 1)`. Per-primitive outputs (`PSG1`) are
//!   the console's, without `SV_PrimitiveID` and `SV_CullPrimitive` (the
//!   console never exports them).
//! * **Rectangle lists** ([`rect_list_gs`], `gs_6_6`): the console draws a
//!   rectangle from three vertices; the host has no such topology. A
//!   pipeline the title makes for rectangles (topology type 19) gets a
//!   geometry shader of ours between the translated vertex and pixel
//!   shaders and draws triangle lists with the title's own vertex counts.
//!   It binds nothing.

mod alike;
mod bitcode;
pub(crate) mod by_hash;
pub use by_hash::{code_key, rules_for};
pub mod sites;
mod container;
mod counted;
#[cfg(feature = "host")]
pub mod host;
mod lower;
mod made;
mod own_bits;
mod rect;
mod sampler;
mod shader;
mod threading;
pub mod validator;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use sampler::{StaticSampler, unnormalized as unnormalized_sampler};
pub use lower::{
    CmpMip0Shortcuts, cmp_mip0_shortcut_counts, host_uses_wave32, set_host_max_wave,
    take_cmp_mip0_shortcut_summary_once,
};
#[cfg(test)]
pub(crate) use lower::HostWaveGuard;
pub use rect::rect_list_gs;
pub use shader::{
    BYTES_IN_HEAP, CONSTANTS_IN_HEAP, CONSTANTS_REACH, MEMORY_FAULTS, MEMORY_PAGES, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES,
    SLOT_STRIDES_COUNT, SLOT_TABLES, USER_DATA_SPACE, USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK,
    USER_VIEW_ADDRESS, USER_VIEW_BIAS, heap_view_slot, set_view_heap_limit, set_view_title_limit, set_view_title_resume, title_slot_remap, view_heap_limit,
    view_title_limit, view_title_resume,
};
pub use shader::{LOOP_REPORT_ENTRIES, loop_report_read, loop_report_slot};

/// The loop limit without an override: 2^20.
pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

/// The iteration count after which a translated loop is left, per lane and
/// per entry into the loop: [`DEFAULT_LOOP_LIMIT`].
///
/// With the `diagnostics` feature, `LARP_SHADER_LOOP_LIMIT` (decimal or
/// `0x` hex, at least 1) sets it instead. A loop that hits the limit in
/// every lane of a full-screen pass still runs for seconds (2^20 times a
/// 4K screen is about 10^13 iterations); a much lower limit shows whether
/// such loops are what makes a frame slow. The value is part of the
/// translation, so the shader cache must key on it (`larp-gpu`'s does).
pub fn loop_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(std::env::var("LARP_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

/// Whether a lane stopped by the iteration limit ([`loop_limit`]) says so:
/// with the `diagnostics` feature and `LARP_LOOP_REPORT` set (not `0`),
/// the back edge that stops it stores the program's hash and the loop
/// header's console offset into the host's report buffer
/// ([`loop_report_slot`], `shader::Shader::report_loop`), and the host says
/// each loop once (`larp-gpu`'s `loopreport`). So one run names every
/// program whose loop ends at the limit and not by its own test: a
/// translation that does not end (a value two host waves do not share), or
/// a count read from data the host has not got. The store changes the
/// translation, so the switch is part of the shader cache's key
/// ([`crate::SWITCHES`]); a pixel program with it writes a view, which the
/// card may run without early depth tests.
pub fn loop_report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("LARP_LOOP_REPORT").is_some_and(|v| v != "0")
    })
}

/// The clean-up passes that run over a translated program before it is
/// written (`bitcode::opt`): a set of that module's pass bits. Every pass
/// is exact, so the switch is for telling a translator fault from a
/// clean-up fault, and for measuring what the clean-up is worth.
/// `LARP_SHADER_OPT`:
/// - unset: every pass.
/// - `0`: none (the module as the lowering made it).
/// - a number (decimal or `0x` hex): those passes; 1 dead code, 2 constants
///   and identities, 4 one instruction for one value, 8 what a branch taken
///   says about its condition, 16 one read for one place within a block,
///   32 a first-lane read of two host waves without the round that asks
///   which half has a lane (where every lane has one).
///   64 one read for one place of a buffer the program cannot change,
///   over the blocks above it.
///
/// Part of the translation: the shader cache keys on it (`larp-gpu`'s
/// does).
pub fn shader_opt() -> u32 {
    static PASSES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PASSES.get_or_init(|| parse_shader_opt(std::env::var("LARP_SHADER_OPT").ok().as_deref()))
}

/// `LARP_SHADER_OPT`'s value; every pass when it is unset or
/// unreadable.
fn parse_shader_opt(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    parsed.map_or(bitcode::opt::ALL, |n| n & bitcode::opt::ALL)
}

/// `LARP_SHADER_LOOP_LIMIT`'s value; the default when it is unset,
/// unreadable or 0.
fn parse_loop_limit(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    match parsed {
        Some(n) if n > 0 => n,
        _ => lower::LOOP_LIMIT,
    }
}

/// The digest D3D12 checks in a DXBC container's header (bytes 4..20): the
/// hash of the container's bytes from 20 on, as translations carry it
/// (`container::hash`). For containers made elsewhere (shader replacement).
pub fn container_digest(container: &[u8]) -> [u8; 16] {
    container::hash(container.get(20..).unwrap_or_default())
}

/// Which Wave64 → Wave32 lowering form succeeded for a console Wave64 compute
/// program on a 32-lane host (`emit_forms`). Recorded on [`HostShader`] so
/// diagnostics (`LARP_SHADOW_DIAG=1`) can report exact vs approximate forms
/// even when shaders are loaded from the on-disk cache.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Wave64Form {
    /// Not a console Wave64 compute program lowered for a 32-lane host.
    #[default]
    NotApplicable = 0,
    /// Original per-lane / half-exchange form succeeded at host wave size <= 32.
    Original = 1,
    /// `by_hash::Rule::LocalWaves` exact allocation-idiom form.
    LocalWavesRule = 2,
    /// `by_hash::Rule::LanePairs` (two console lanes per host thread).
    LanePairs = 3,
    /// `by_hash::Rule::WaveWide` or `WaveWideMade` exact form.
    WaveWideRule = 4,
    /// `without_early_outs` or `without_skips(false)` exact exchange form.
    WithoutEarlyOutsOrSkips = 5,
    /// `with_local_waves` on a program proven to match the exact allocation idiom.
    LocalWavesIdiom = 6,
    /// `without_skips(true)` deep exact exchange form.
    WithoutSkipsDeep = 7,
    /// `by_hash::Rule::ConsoleBranches` exact form.
    ConsoleBranchesRule = 8,
    /// Approximate half-wave fallback (`with_local_waves`, non-idiom).
    LocalWavesApprox = 9,
    /// Approximate half-wave fallback (`with_local_waves_any`, every mask/lane read per half-wave).
    LocalWavesAnyApprox = 10,
    /// Last-resort wave-wide fallback (`widen`).
    WidenFallback = 11,
}

impl Wave64Form {
    pub const COUNT: usize = 12;

    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::NotApplicable),
            1 => Some(Self::Original),
            2 => Some(Self::LocalWavesRule),
            3 => Some(Self::LanePairs),
            4 => Some(Self::WaveWideRule),
            5 => Some(Self::WithoutEarlyOutsOrSkips),
            6 => Some(Self::LocalWavesIdiom),
            7 => Some(Self::WithoutSkipsDeep),
            8 => Some(Self::ConsoleBranchesRule),
            9 => Some(Self::LocalWavesApprox),
            10 => Some(Self::LocalWavesAnyApprox),
            11 => Some(Self::WidenFallback),
            _ => None,
        }
    }

    /// Whether this form is an approximate half-wave lowering (each 32-lane
    /// host wave decides masks/reductions/lane reads on its own half).
    pub const fn is_approximate(self) -> bool {
        matches!(self, Self::LocalWavesApprox | Self::LocalWavesAnyApprox)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::NotApplicable => "n/a",
            Self::Original => "original",
            Self::LocalWavesRule => "local-waves-rule",
            Self::LanePairs => "lane-pairs",
            Self::WaveWideRule => "wave-wide-rule",
            Self::WithoutEarlyOutsOrSkips => "without-early-outs-or-skips",
            Self::LocalWavesIdiom => "local-waves-idiom",
            Self::WithoutSkipsDeep => "without-skips-deep",
            Self::ConsoleBranchesRule => "console-branches-rule",
            Self::LocalWavesApprox => "local-waves-approx",
            Self::LocalWavesAnyApprox => "local-waves-any-approx",
            Self::WidenFallback => "widen-fallback",
        }
    }
}

/// A translated shader and what the host binds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: HwStage,
    /// The DXIL container, hashed as D3D12 expects.
    pub dxil: Vec<u8>,
    /// The user-data dwords the shader reads.
    pub user_data: Vec<UserData>,
    /// Immediate samplers: the four sampler words of `s<n>`.
    pub samplers: Vec<[u32; 4]>,
    /// The same samplers decoded, `s<n>` at position n: the static sampler
    /// descriptions the host's root signature declares.
    pub static_samplers: Vec<StaticSampler>,
    /// Root CBVs the shader reads: root parameter indices, each bound as
    /// `b<index>` in [`ROOT_CBV_SPACE`].
    pub root_cbvs: Vec<u8>,
    /// Root SRVs (raw buffers) the shader reads: `t<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_srvs: Vec<u8>,
    /// Root UAVs (raw buffers) the shader reads or writes: `u<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_uavs: Vec<u8>,
    /// Heap descriptors that can be selected from root state at bind time.
    pub root_indexed_views: Vec<crate::resource::RootIndexedView>,
    /// Table descriptors (root parameter, dword in the table), in order,
    /// whose buffer the shader moves sixteen bits a channel through as
    /// unsigned integers, through an unsigned handle: every access through
    /// the place is a d16
    /// typed access (`buffer_load_format_d16_*`, `buffer_store_format_d16_*`)
    /// or a format load whose result the code reads only as halves, and the
    /// program picks nothing from that table at run time. On the console
    /// those 16 bits move as they are through a 16-bit integer view (the
    /// title's `R16G16B16A16_UINT` and `R16_UINT` buffers) and a 16-bit
    /// float one alike; an unsigned view carries them unchanged, and the
    /// host shows a 16-bit float or signed buffer view at these places as
    /// the unsigned format of the same layout.
    pub half_views: Vec<(u8, u32)>,
    /// The accesses lowered so, for the log.
    pub half_accesses: u32,
    /// A console wave64 compute program run as two host waves of 32 that meet at a group
    /// barrier around its LDS accesses (`lower::Lower::split_lds`): the meetings made, and
    /// those left out where no LDS write can lie since the halves last met
    /// (`lower::lds_left_out`). Zero for every other program.
    pub lds_meetings: [u32; 2],
    /// The tables' constant views the program reads, each one it loads from
    /// a fixed place in a table ([`SLOT_TABLES`]): root parameter, dword of
    /// the view in its table, the end of the bytes it reads there at
    /// offsets fixed in its code, and the number of its reads at offsets
    /// the code computes. For the host's diagnostics: the reads past a
    /// view's size.
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    /// The table entries (root parameter, entry) whose dword the program
    /// takes as a view's heap slot alone: it reads the view's descriptor as
    /// numbers (its size), or reads or writes the view through a handle that
    /// is no raw shader view's. With
    /// [`EVERY_ENTRY`] for the entry: any entry of the table (it reaches
    /// the table for such a use at a place its code does not fix). At
    /// every other entry the host may name a buffer view's bytes where they
    /// lie in place of a view ([`BYTES_IN_HEAP`]): the program makes only
    /// raw handles of it, which take the dword either way, or none.
    pub slot_views: Vec<(u8, u32)>,
    /// Which Wave64 → Wave32 lowering form produced this shader (compute only).
    pub wave64_form: Wave64Form,
    /// True when a declared `by_hash::Rule` for this Wave64 compute program
    /// did not succeed and lowering fell through to a later form.
    pub wave64_rule_fell_through: bool,
}

/// The entry of [`HostShader::slot_views`] that stands for every entry of
/// its table.
pub const EVERY_ENTRY: u32 = u32::MAX;

impl HostShader {
    /// Size of the user-data buffer the shader declares, in dwords (a
    /// multiple of 4; 0 when it reads none). Root constants must cover it.
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .map(|u| u.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }
}

/// One dword of user data and the root parameter that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    /// Dword in the user-data buffer (the console's user-data index).
    pub index: u32,
    /// Root parameter index in the title's root signature.
    pub slot: u8,
    /// `Constants` or `Table` (see the module notes for the value).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
}

/// Translates the vertex, pixel, compute or mesh program of a console
/// shader container.
pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    let _zone = larp_tracy::zone!("shader: translate");
    let c = Container::parse(container)?;
    let native = translated_program(&c)?;
    let p = crate::spill::build(&native)?;
    // Host ray queries in place of listed structure walks ([`sites`]); as before if that
    // form does not translate.
    if let Some(q) = sites::substituted(&c, &native, &p) {
        match translate_built(&c, &native, &q) {
            Ok(shader) => return Ok(shader),
            Err(e) => sites::note(by_hash::hash(&c), &format!("translated with its walks: {e}")),
        }
    }
    translate_built(&c, &native, &p)
}

/// [`translate`] of a pixel program's container, as the variant that takes the
/// quad sample mask: the program begins by killing every pixel whose bit of the
/// [`USER_QUAD_MASK`] dword is clear, and is depth-tested after it runs
/// (`lower::with_quad_mask`). Programs of other stages translate as by [`translate`].
pub fn translate_quad_masked(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_quad_mask(|| translate(container))
}

/// The pixel stage of the quad mask variant of a pipeline that has none (depth or
/// stencil only): it reads the position the first stage writes (`first`, its
/// translation's container, at the same row of its signature), kills the pixels
/// whose bit of the [`USER_QUAD_MASK`] dword is clear and writes no target.
pub fn quad_mask_ps(first: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(first)?;
    let outputs = match c.part(FourCC::OSG1) {
        Some(part) => signature(part.data)?,
        None => Vec::new(),
    };
    let mut position = outputs
        .into_iter()
        .find(|e| e.kind == 3)
        .ok_or(ShaderError::Malformed("a first stage that writes no position"))?;
    position.interp = 4;
    position.usage = 0;
    let mut s = shader::Shader::new(true);
    s.inputs = vec![position];
    let b = s.entry;
    let h = s.user_data_handle();
    s.user_data = 1;
    let row = s.m.i32(0);
    let r = s.op(b, "cbufferLoadLegacy.i32", bitcode::Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
    let mask = s.m.extract(b, r, 0);
    s.kill_by_quad_mask(b, 0, mask);
    s.m.terminate(b, bitcode::Term::Ret);
    Ok(HostShader {
        stage: HwStage::Ps,
        dxil: s.finish(),
        user_data: vec![UserData { index: 0, slot: 0, root: RootType::Other(USER_QUAD_MASK), dword: 0 }],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        lds_meetings: [0; 2],
        wave64_form: Wave64Form::NotApplicable,
        wave64_rule_fell_through: false,
    })
}

/// The program of `c` that [`translate`] translates: its vertex, pixel, compute or mesh
/// program.
fn translated_program(c: &Container) -> Result<NativeProgram, ShaderError> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    crate::native_programs(dxil.data)?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "a container without a vertex, pixel, compute or mesh program",
        })
}

/// Whether [`translate`] of `container` can differ between builds with and without the
/// `diagnostics` feature: in a diagnostics build, for a program with a site with a candidate body
/// in [`sites`]' table, which such a build counts ([`sites::counted`], for no other program).
/// The translation reads the feature nowhere else but in [`loop_limit`], whose value is a setting
/// of its own. The shader cache keys on it.
pub fn differs_by_diagnostics(container: &[u8]) -> bool {
    sites::counted() && Container::parse(container).is_ok_and(|c| sites::has_bodies(by_hash::hash(&c)))
}

/// [`translate`] of the program built. A pixel program whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]) and does not translate so is translated with them
/// leaving at the kill ([`structure::without_live_quads`]), as before they went on.
fn translate_built(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    FELL_BACK.with(|f| f.set(None));
    if native.stage != HwStage::Ps {
        // Whole-quad mode is a pixel program's: no other stage has a kill that goes on.
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    match translate_structured(c, native, p) {
        Err(e) if !structure::live_quad_sources(p).is_empty() => {
            FELL_BACK.with(|f| f.set(Some(e)));
            structure::without_live_quads(|| translate_structured(c, native, p))
        }
        r => r,
    }
}

thread_local! {
    /// Why the last [`translate_built`] on this thread left its killed lanes leaving at the
    /// kill, if it did ([`live_quads_fell_back`]).
    static FELL_BACK: std::cell::Cell<Option<ShaderError>> = const { std::cell::Cell::new(None) };
}

/// Whether the last translation on this thread fell back to killed lanes leaving at the kill,
/// with the error of the attempt that had them go on; taken once.
pub fn live_quads_fell_back() -> Option<ShaderError> {
    FELL_BACK.take()
}

/// The kills of the last emission on this thread ([`emit`]) whose branch a lane takes by its
/// quad ([`structure::live_quad_sources`]): those where a quad with no live lane leaves, and
/// those where every lane goes on (the kill sits where a quad's lanes may be apart).
pub fn live_quads_lowered() -> [u32; 2] {
    lower::take_live_quads()
}

/// The kills of `container`'s pixel program whose killed lanes go on with their quad
/// ([`structure::live_quad_sources`]): mask operations whose result an `s_wqm` reads and whose
/// SCC a branch reads. Zero for any other program, and for one that does not build.
pub fn live_quad_kills(container: &[u8]) -> usize {
    let Ok(c) = Container::parse(container) else { return 0 };
    let Ok(native) = translated_program(&c) else { return 0 };
    if native.stage != HwStage::Ps {
        return 0;
    }
    let Ok(p) = crate::spill::build(&native) else { return 0 };
    let sources = structure::live_quad_sources(&p);
    let read: std::collections::HashSet<_> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.name().starts_with("s_cbranch_scc"))
        .filter_map(|i| i.read(ir::Reg::Scc))
        .collect();
    p.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.write(ir::Reg::Scc).is_some_and(|s| read.contains(&s)))
        .filter(|i| i.writes.iter().any(|&(r, v)| matches!(r, ir::Reg::S(_)) && sources.contains(&v)))
        .count()
}

/// The instructions of `container`'s program that read other lanes as the console's lanes:
/// [pixel reads within a quad, compute samples with implicit derivatives, `ds_bpermute_b32` in a
/// compute wave of 64] ([`lower::lane_reads`]). Zeros for a program that does not build.
pub fn lane_reads(container: &[u8]) -> [usize; 3] {
    let Ok(c) = Container::parse(container) else { return [0; 3] };
    let Ok(native) = translated_program(&c) else { return [0; 3] };
    let Ok(p) = crate::spill::build(&native) else { return [0; 3] };
    lower::lane_reads(&p, native.stage, native.wave64)
}

/// [`translate_built`] of one structurisation.
fn translate_structured(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    // Structurisation first: tracing per-lane descriptors needs it (its
    // failure is reported after the earlier stages').
    let st = structure::structure(p);
    let res = resource::track(p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(p, native)?;
    let st = st?;
    emit(c, native, p, &st, &io, &res)
}

/// Emits a program whose earlier stages already ran.
pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let _zone = larp_tracy::zone!("shader: emit");
    ir::with_gone(by_hash::stripped_gone(c), || {
        match emit_forms(c, native, p, st, io, res) {
            // A descriptor only measured: once more with eight-dword loads taken for 2D
            // images ([`lower::with_measured_descriptors`]).
            Err(ShaderError::Unsupported { what, .. }) if what == lower::ONLY_DATA => {
                lower::with_measured_descriptors(|| emit_forms(c, native, p, st, io, res))
            }
            r => r,
        }
    })
}

/// [`emit`]: the forms tried.
fn emit_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    // the rules of this one program, for every form of it tried below
    let _rules = by_hash::enter(by_hash::rules(c));
    let _hash = by_hash::enter_hash(by_hash::hash(c));
    // and its lowering details by its own hash ([`by_hash::Lowering`])
    let _lowering = by_hash::enter_lowering(by_hash::lowering(c));
    let original = emit_form_ladder(c, native, p, st, io, res, true);
    // Retry unsupported programs only. Threading can separate an unknown
    // register value from its apparent use on a mutually exclusive path.
    if !matches!(original, Err(ShaderError::Unsupported { .. })) {
        return original;
    }
    let edges = threading::constant_edges(p, st);
    if edges.is_empty() {
        return original;
    }
    let p = ir::thread_edges(p, &edges)?;
    let st = structure::structure(&p)?;
    let io = io::raise(&p, native)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    // Run the threaded program through the same wave64->wave32 form ladder once
    // (no second threading retry), so a 32-lane host neither receives a
    // WaveSize(64) shader nor misses a required wave64 form.
    emit_form_ladder(c, native, &p, &st, &io, &res, false)
}

/// Runs the wave64->wave32 form ladder and `LANE_MASK` widening on one IR form
/// (either the original program or its jump-threaded retry).
fn emit_form_ladder(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
    allow_threading_retry: bool,
) -> Result<HostShader, ShaderError> {
    // (what an earlier program's lowering on this thread left behind)
    lower::take_needs();
    lower::take_live_quads();
    // A program named in [`by_hash`]: each host wave as a wave of its own, where its wave-wide
    // values are the allocation idiom's ([`lower::wave_local`]), before the form that has the
    // two host waves exchange them.
    let wave64_on_32 = native.stage == HwStage::Cs && native.wave64 && host_uses_wave32();
    let mut rule_fell_through = false;
    let with_form = |mut shader: HostShader, form: Wave64Form, fell_through: bool| -> HostShader {
        shader.wave64_form = form;
        shader.wave64_rule_fell_through = fell_through;
        shader
    };
    if by_hash::rule(c) == Some(by_hash::Rule::LocalWaves) && wave64_on_32 {
        if lower::wave_local(p, st).is_ok() {
            let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
            if matches!(&local, Ok((_, wave)) if *wave != Some(64)) {
                return local.map(|(shader, _)| with_form(shader, Wave64Form::LocalWavesRule, false));
            }
        }
        rule_fell_through = true;
    }
    let original = emit_program(c, native, p, st, io, res);
    // A console wave64 compute program on a host of 32-lane waves that
    // still needs 64 lanes, or whose cross-lane code sits where not every
    // lane runs: once more with its early-outs left out
    // ([`ir::without_early_outs`]), which is what usually keeps the whole
    // body from being a block every lane runs.
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    // (a mask with lanes elsewhere is only helped by the exact forms: not by each half-wave
    // on its own)
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    if stuck && wave64_on_32 {
        let done = |r: &Result<(HostShader, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
        // A program named in [`by_hash`]: as the console runs it, two console lanes to a
        // host thread ([`lane_pairs`]).
        if by_hash::rule(c) == Some(by_hash::Rule::LanePairs) {
            let paired = lane_pairs(c, native, p);
            if done(&paired) {
                return paired.map(|(shader, _)| with_form(shader, Wave64Form::LanePairs, false));
            }
            rule_fell_through = true;
        }
        // Each host wave as a wave of its own (`lower::with_local_waves`),
        // for programs still stopped where not every lane runs. Where the
        // wave operations are the allocation idiom ([`lower::wave_local`])
        // that is exact. Other programs are taken the same way last of all,
        // each half-wave giving its own results (approximate: a tile-wide
        // result becomes two half-tile ones).
        let idiom = |p: &ir::Program, st: &structure::Structured| match lower::wave_local(p, st) {
            Ok(()) => true,
            Err(_) => false,
        };
        // The program in two other forms: without its early-outs, and
        // without any branch that only skips code no lane is left for.
        let form = |p: Option<ir::Program>| {
            p.and_then(|p| {
                let st = structure::structure(&p).ok()?;
                let io = io::raise(&p, native).ok()?;
                let res = resource::track(&p, &native.layout, native.stage, Some(&st)).ok()?;
                Some((p, st, io, res))
            })
        };
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), and the two host
        // waves exchange there.
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWide) {
            let again = widen(c, native, p, false);
            if done(&again) {
                return again.map(|(shader, _)| with_form(shader, Wave64Form::WaveWideRule, false));
            }
            rule_fell_through = true;
        }
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), the two host waves
        // exchange there, and first-lane reads of values made of scalars need no exchange
        // ([`lower::with_made`]).
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWideMade) {
            let again = lower::with_made(|| widen(c, native, p, false));
            if done(&again) {
                return again.map(|(shader, _)| with_form(shader, Wave64Form::WaveWideRule, false));
            }
            rule_fell_through = true;
        }
        let forms = [form(ir::without_early_outs(p)), form(ir::without_skips(p, false))];
        for f in &forms {
            if let Some((p, st, io, res)) = f {
                let again = emit_program(c, native, p, st, io, res);
                if done(&again) {
                    return again
                        .map(|(shader, _)| with_form(shader, Wave64Form::WithoutEarlyOutsOrSkips, rule_fell_through));
                }
            }
        }
        // Try exact lane pairs once, only before accepting an approximate half-wave
        // form or after `widen` fails (when constant-edge threading will not handle
        // `original`), so every shader that already gets an exact form emits
        // identical bytes. `lane_pairs` refuses LDS, body barriers, non-multiple-of-64
        // groups, per-lane loops/returns, and unsupported ops, and self-checks SSA.
        let mut tried_lane_pairs = by_hash::rule(c) == Some(by_hash::Rule::LanePairs);
        let mut try_lane_pairs = || -> Option<HostShader> {
            if tried_lane_pairs {
                return None;
            }
            tried_lane_pairs = true;
            let paired = lane_pairs(c, native, p);
            if done(&paired) {
                paired.ok().map(|(shader, _)| shader)
            } else {
                None
            }
        };
        // exact first: each host wave on its own where that is exact (the idiom, every
        // form; no barriers), then the other exact forms; then approximate
        for exact in [true, false] {
            if !exact {
                // Before anything approximate, the exact forms that cost group barriers.
                // Every skip left out that the code after it cannot see
                // ([`ir::without_skips`], `deep`): most of the body is then code every
                // lane runs, where the two host waves can exchange.
                let deep = form(ir::without_skips(p, true));
                if let Some((p, st, io, res)) = &deep {
                    let again = emit_program(c, native, p, st, io, res);
                    if done(&again) {
                        return again
                            .map(|(shader, _)| with_form(shader, Wave64Form::WithoutSkipsDeep, rule_fell_through));
                    }
                }
                // A program named in [`by_hash`]: as the console runs it. The branches around
                // its wave-wide values are taken by the whole console wave ([`widen`], on the
                // program as it is: no skip is left out, so a wave with no lane left for a
                // region stays out of it as on the console), and the two host waves exchange
                // those values there.
                if by_hash::rule(c) == Some(by_hash::Rule::ConsoleBranches) {
                    let again = lower::with_console_branches(|| widen(c, native, p, true));
                    if done(&again) {
                        return again.map(|(shader, _)| with_form(shader, Wave64Form::ConsoleBranchesRule, false));
                    }
                    rule_fell_through = true;
                }
            }
            if exact_only {
                continue;
            }
            let local_form = if exact {
                Wave64Form::LocalWavesIdiom
            } else {
                Wave64Form::LocalWavesApprox
            };
            // The program as it is before its other forms: a host wave on
            // its own may leave at an early-out as the console's wave does,
            // so nothing is gained by leaving the early-outs out, and
            // without them the lanes and groups the console drops after a
            // few loads walk every loop on whatever their records hold
            // (the prop- and tree-culling passes: counts and offsets
            // read from the heap, in loops nested three deep).
            if idiom(p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                if done(&local) {
                    if !exact
                        && let Some(shader) = try_lane_pairs()
                    {
                        return Ok(with_form(shader, Wave64Form::LanePairs, rule_fell_through));
                    }
                    return local.map(|(shader, _)| with_form(shader, local_form, rule_fell_through));
                }
            }
            for f in &forms {
                if let Some((p, st, io, res)) = f
                    && idiom(p, st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        if !exact
                            && let Some(shader) = try_lane_pairs()
                        {
                            return Ok(with_form(shader, Wave64Form::LanePairs, rule_fell_through));
                        }
                        return local.map(|(shader, _)| with_form(shader, local_form, rule_fell_through));
                    }
                }
            }
        }
        if !exact_only {
            // Last: every mask and lane read per host wave.
            for f in &forms {
                if let Some((p, st, io, res)) = f {
                    let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        if let Some(shader) = try_lane_pairs() {
                            return Ok(with_form(shader, Wave64Form::LanePairs, rule_fell_through));
                        }
                        return local
                            .map(|(shader, _)| with_form(shader, Wave64Form::LocalWavesAnyApprox, rule_fell_through));
                    }
                }
            }
            let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
            if done(&local) {
                if let Some(shader) = try_lane_pairs() {
                    return Ok(with_form(shader, Wave64Form::LanePairs, rule_fell_through));
                }
                return local.map(|(shader, _)| with_form(shader, Wave64Form::LocalWavesAnyApprox, rule_fell_through));
            }
        }
        // Last of all: the per-lane branches around the places still stopped taken as the
        // console takes them, by the whole wave at once ([`widen`]), at two group barriers per
        // such branch, for a program every other form left at 64 lanes. It comes after every
        // other form because it puts group barriers inside branches and loops, and four runs
        // lost the card in a submission of two programs that had just moved to it
        // (a particle light-atlas pass and its trail form); those programs are taken by an earlier
        // form and never get here. A program left at 64 lanes is refused by a host of 32-lane
        // waves (its pipeline fails with E_INVALIDARG), so it never runs either
        // way. On a host of 32-lane waves this brings an opaque tiling pass and a visibility pass to
        // 32 lanes.
        let deep = form(ir::without_skips(p, true));
        let bases = [
            deep.as_ref().map(|f| &f.0),
            forms[1].as_ref().map(|f| &f.0),
            forms[0].as_ref().map(|f| &f.0),
            Some(p),
        ];
        if let Some(base) = bases.into_iter().flatten().next() {
            let again = widen(c, native, base, false);
            if done(&again) {
                return again.map(|(shader, _)| with_form(shader, Wave64Form::WidenFallback, rule_fell_through));
            }
        }
        if (!allow_threading_retry
            || !matches!(&original, Err(ShaderError::Unsupported { .. }))
            || threading::constant_edges(p, st).is_empty())
            && let Some(shader) = try_lane_pairs()
        {
            return Ok(with_form(shader, Wave64Form::LanePairs, rule_fell_through));
        }
    }
    // SCC of a mask operation joined with a scalar test behind a per-lane skip (the 32-lane
    // trace programs): right once the wave takes that skip together ([`widen`]; the
    // lowering has named the skipped blocks).
    let (original, form) = match original {
        Err(ShaderError::Unsupported { what, .. })
            if native.stage == HwStage::Cs && what == lower::LANE_MASK =>
        {
            let again = widen(c, native, p, false);
            match again {
                Ok(_) => (
                    again,
                    if wave64_on_32 {
                        Wave64Form::WidenFallback
                    } else {
                        Wave64Form::NotApplicable
                    },
                ),
                Err(_) => (
                    emit_program(c, native, p, st, io, res),
                    if wave64_on_32 {
                        Wave64Form::Original
                    } else {
                        Wave64Form::NotApplicable
                    },
                ),
            }
        }
        other => (
            other,
            if wave64_on_32 {
                Wave64Form::Original
            } else {
                Wave64Form::NotApplicable
            },
        ),
    };
    original.map(|(shader, _)| with_form(shader, form, rule_fell_through))
}

/// `p` (a console wave64 compute program on a host of 32-lane waves) with the per-lane
/// branches around its cross-lane code taken wave-wide ([`structure::structure_wide`]): the
/// lowering names the blocks where the two host waves must meet and could not
/// (`lower::take_needs`), the branches whose regions hold them are widened, and so on until
/// it translates or a branch cannot be widened. Only where a thread group is one console
/// wave: with several, the waves of a group would decide differently and a barrier inside
/// such a branch would wait for threads that never come.
///
/// `per_lane_resources`: the resources are tracked on the per-lane form of the program
/// instead of the widened one. A waterfall loop is proven on what a lane knows where it
/// enters the loop ([`resource::track`]); inside a widened branch a lane knows nothing of
/// its own EXEC bit, the proof fails, and the loop's first-lane read would be exchanged
/// between the host waves inside a loop each lane leaves on its own. The loop is the same
/// console code either way: a lane in EXEC is served on the pass that reads its own value,
/// and a lane outside EXEC (which the per-lane form does not bring there) has every
/// instruction of the loop masked off and leaves after one pass.
fn widen(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        // (a program whose waves are the host's meets no one: no barrier, any group)
        crate::native::StageIo::Cs(_) if !(native.wave64 && host_uses_wave32()) => {}
        crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => {}
        _ => return Err(NOT),
    }
    let mut wide = std::collections::HashSet::new();
    let per_lane = if per_lane_resources {
        let st = structure::structure(p)?;
        Some(resource::track(p, &native.layout, native.stage, Some(&st))?)
    } else {
        None
    };
    loop {
        let st = structure::structure_wide(p, &wide)?;
        let io = io::raise(p, native)?;
        let tracked;
        let res = match &per_lane {
            Some(res) => res,
            None => {
                tracked = resource::track(p, &native.layout, native.stage, Some(&st))?;
                &tracked
            }
        };
        lower::take_needs();
        let r = emit_program(c, native, p, &st, &io, res);
        let needs = lower::take_needs();
        // (or translated for 64-lane waves still: shared memory read and written where not
        // every lane runs, whose blocks the lowering names too)
        let stuck = matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK && !needs.is_empty())
            || matches!(&r, Ok((_, Some(64)))) && !needs.is_empty();
        if !stuck {
            // The console-wave form ([`lower::with_made`]) gives every thread the console
            // wave's scalars only if none written where some lanes run is read where the
            // others run too (a thread that skipped the writer would hold another value):
            // refused otherwise.
            if lower::made_on() && r.is_ok() {
                let escapes = lower::scalar_escapes(p, &st);
                if escapes.is_none_or(|e| !e.is_empty()) {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a scalar written where some lanes run, read where the others run",
                    });
                }
            }
            return r;
        }
        let more: Vec<usize> = lower::branches_around_of(p, &st, res, &needs)
            .unwrap_or_default()
            .into_iter()
            .filter(|b| !wide.contains(b))
            .collect();
        if more.is_empty() {
            return r;
        }
        wide.extend(more);
    }
}

/// The bits of a corner's vertex index in a mesh primitive export. The hardware's export
/// gives each corner ten bits: a 9-bit index and above it the corner's edge flag (bits 9,
/// 19 and 29), which is no part of the index. `LARP_MESH_EDGE_FLAGS=1` reads it so;
/// without it all ten bits are taken as the index, and a primitive with an edge flag set
/// names a vertex past the declared count and is culled.
fn corner_index_mask() -> u32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("LARP_MESH_EDGE_FLAGS").is_some_and(|v| v == "1")) {
        0x1FF
    } else {
        0x3FF
    }
}

/// A console wave64 compute program for a host of 32-lane waves, exact and without a group
/// barrier in its body: the program as the console runs it, each host thread running two
/// console lanes.
///
/// Every branch on a lane mask is taken by the whole wave ([`structure::structure_wide`]
/// with all of them), so the lanes of a wave stay together from the first instruction to the
/// last as on the console, EXEC is a guard on each vector instruction, and a scalar register
/// holds the wave's one value. Lowered as for a host of 64-lane waves, that is the console's
/// program lane for lane. [`lower::with_lane_pairs`] then gives each host thread lanes `n` and
/// `n + 32` of a console wave: a host wave of 32 holds all 64, and a ballot, a reduction, a
/// first-lane read is the console wave's without anything crossing between host waves.
///
/// For a thread group of whole console waves that uses no group memory (the console waves of
/// a group then share nothing; each is a host wave of the group's `threads / 2` host
/// threads).
fn lane_pairs(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<(HostShader, Option<u32>), ShaderError> {
    let per_lane = structure::structure(p)?;
    let wide: std::collections::HashSet<usize> =
        (0..p.blocks.len()).filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some()).collect();
    let st = structure::structure_wide(p, &wide)?;
    let io = io::raise(p, native)?;
    let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
    lower::take_needs();
    let r = lower::with_lane_pairs(|| emit_program(c, native, p, &st, &io, &res));
    lower::take_needs();
    r
}

/// The translated program, and the wave size it requires of the host.
fn emit_program(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let sig = |fourcc| -> Result<Vec<container::SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    let mut inputs = sig(FourCC::ISG1)?;
    let mut outputs = sig(FourCC::OSG1)?;
    // Interpolation as the console container's PSV0 declares it, falling back
    // to DXC's defaults when no PSV0 is present; pixel inputs that are read
    // also get the mode their barycentrics say.
    let psv_modes = c
        .part(FourCC::PSV0)
        .and_then(|p| psv_interps(p.data, pixel));
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for e in interpolated {
        let from_psv = psv_modes.as_ref().and_then(|m| {
            let key = match e.row {
                Some(r) => (true, r, e.col, 0),
                None => (false, 0, 0, e.kind),
            };
            m.get(&key).copied().filter(|&mode| mode != 0)
        });
        e.interp = from_psv.unwrap_or(match (e.kind, e.comp) {
            (3, _) => 4,
            // Constant, as DXC declares it (the AMD compiler crashed on a
            // front face without a mode).
            (13, _) => 1,
            // Until a read says which mode (`lower`).
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        });
    }
    // With a conservative depth output (SV_DepthLessEqual, GreaterEqual) DXIL
    // wants the position centroid (or per sample), as DXC declares it then.
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            if !matches!(e.interp, 5 | 7) {
                e.interp = 5;
            }
        }
    }
    // Per-primitive outputs are constant. The console never exports a
    // primitive id or cull flag a mesh shader writes (it culls with the
    // primitive export), so those rows are left out.
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for e in &mut prims {
        e.interp = 1;
    }
    // A mesh group's id arrives multiplied by max(threads, vertices,
    // primitives) (the code divides by that); the thread count is in PSV0
    // from runtime info version 2 on.
    // shortcut: older containers fall back to the group's lane count, right
    // when the HLSL group fills its waves (the title's do).
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => {
            let psv = c.part(FourCC::PSV0).map(|p| p.data);
            let threads = psv
                .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
                .and_then(|d| crate::dxbc::u32_at(d, 4 + 36).ok());
            threads.map_or(ms.threads, |t| {
                t.max(ms.max_vertices).max(ms.max_primitives)
            })
        }
        _ => 0,
    };
    let parts = lower::Parts {
        native,
        p,
        st,
        io,
        res,
        inputs,
        outputs,
        prims,
        mesh_stride,
    };
    let l = lower::with_idle_lds_reads(by_hash::idle_lds_reads(c), || lower::lower(&parts))?;
    let wave_size = l.wave_size;
    let shader = HostShader {
        stage: native.stage,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers: l
            .samplers
            .iter()
            .enumerate()
            .map(|(n, &w)| {
                let s = StaticSampler::from_words(w);
                if l.cmp_samplers >> n & 1 != 0 {
                    s.with_comparison()
                } else {
                    s
                }
            })
            .collect(),
        samplers: l.samplers,
        root_cbvs: l.root_cbvs,
        root_srvs: l.root_srvs,
        root_uavs: l.root_uavs,
        root_indexed_views: res.root_indexed_views.clone(),
        half_views: l.half_views,
        half_accesses: l.half_accesses,
        lds_meetings: l.lds_meetings,
        constant_reads: l.constant_reads,
        slot_views: l.slot_views,
        wave64_form: Wave64Form::NotApplicable,
        wave64_rule_fell_through: false,
    };
    Ok((shader, wave_size))
}

/// Per-element interpolation modes from a console container's `PSV0` part,
/// keyed by `(allocated, row, col, unallocated_kind)`.
fn psv_interps(
    d: &[u8],
    inputs: bool,
) -> Option<std::collections::HashMap<(bool, u32, u8, u8), u8>> {
    use crate::dxbc::u32_at;
    let info_sz = u32_at(d, 0).ok()? as usize;
    if info_sz < 36 || 4 + info_sz > d.len() {
        return None;
    }
    let in_el = usize::from(*d.get(4 + 28)?);
    let out_el = usize::from(*d.get(4 + 29)?);
    let mut pos = 4 + info_sz;
    let res_cnt = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if res_cnt > 0 {
        let res_sz = u32_at(d, pos).ok()? as usize;
        pos = pos.checked_add(4)?.checked_add(res_cnt.checked_mul(res_sz)?)?;
    }
    let str_len = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(str_len)?;
    let idx_cnt = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(idx_cnt.checked_mul(4)?)?;
    if pos >= d.len() {
        return Some(std::collections::HashMap::new());
    }
    let el_sz = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if el_sz < 14 {
        return None;
    }
    let (start, count) = if inputs { (0, in_el) } else { (in_el, out_el) };
    let end = start.checked_add(count)?;
    if pos.checked_add(end.checked_mul(el_sz)?)? > d.len() {
        return None;
    }
    let mut out = std::collections::HashMap::with_capacity(count);
    for k in start..end {
        let e = &d[pos + k * el_sz..pos + (k + 1) * el_sz];
        let alloc = e[10] >> 6 & 1 != 0;
        let key = if alloc {
            (true, u32::from(e[9]), (e[10] >> 4) & 3, 0)
        } else {
            (false, 0, 0, e[11])
        };
        out.insert(key, e[13]);
    }
    Some(out)
}

/// The rows of an `ISG1`/`OSG1` part.
fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    let base = u32_at(part, 4)? as usize;
    // Rows must fit in the part before the count sizes anything.
    if count
        .checked_mul(32)
        .and_then(|rows| rows.checked_add(base))
        .is_none_or(|end| end > part.len())
    {
        return Err(ShaderError::Malformed("signature rows out of bounds"));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base + 32 * i;
        let name_at = u32_at(part, at + 4)? as usize;
        let name = part
            .get(name_at..)
            .and_then(|s| s.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let mask = *part
            .get(at + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(part, at + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(part, at)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let kind = match u32_at(part, at + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28, // barycentrics
            25 => 30, // cull primitive
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        // 16-bit elements are declared 32-bit; reading or writing one
        // converts (16-bit values travel packed on the console).
        let raw = u32_at(part, at + 16)?;
        let comp = match (kind, raw) {
            // DXIL declares the front face a uint (the validator insists).
            (13, _) => 5,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(part, at + 20)?;
        out.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(part, at + 8)?,
            kind,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: mask.trailing_zeros().min(3) as u8,
            cols: mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=6).contains(&raw),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod signature_tests {
    use super::*;

    fn empty_dxbc() -> Vec<u8> {
        let mut raw = Vec::with_capacity(0x20);
        raw.extend_from_slice(b"DXBC");
        raw.extend_from_slice(&[0u8; 16]);
        raw.extend_from_slice(&1u16.to_le_bytes());
        raw.extend_from_slice(&0u16.to_le_bytes());
        raw.extend_from_slice(&0x20u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw
    }

    /// Clean-room synthetic Wave64 multi-wave compute program (8x16 = 128 threads, two console
    /// waves) with an outer `s_cbranch_execz` skip that saves/clobbers/restores a live scalar
    /// (`s0`) — so shallow `without_skips(p, false)` keeps it while deep `without_skips(p, true)`
    /// removes it — and an inner wave-divergent `s_cbranch_scc0` branch around a wave-wide
    /// `s_bcnt1_i32_b64`.
    fn synth_multiwave_divergent_skip_program(lds_blocks: u32) -> NativeProgram {
        use crate::native::{ComputeIo, ResourceType, RootParam, UsedResource};

        let mut code = Vec::new();
        let push = |code: &mut Vec<u8>, w: u32| code.extend_from_slice(&w.to_le_bytes());
        let sop1 = |op: u32, dst: u32, src: u32| (0x17D_u32 << 23) | (dst << 16) | (op << 8) | src;
        let sopp = |op: u32, imm: u32| (0x17F_u32 << 23) | (op << 16) | imm;
        let vop1 = |op: u32, dst: u32, src: u32| (0x3F_u32 << 25) | (dst << 17) | (op << 9) | src;
        let vop2 = |op: u32, dst: u32, vsrc1: u32, src0: u32| {
            (op << 25) | (dst << 17) | (vsrc1 << 9) | src0
        };
        let vopc = |op: u32, vsrc1: u32, src0: u32| (0x3E_u32 << 25) | (op << 17) | (vsrc1 << 9) | src0;
        let push_mimg = |code: &mut Vec<u8>, opcode: u16, vdata: u8, vaddr: u8, srsrc: u8| {
            let w0 = (0x3C_u32 << 26)
                | (u32::from(opcode & 0x7F) << 18)
                | (0xF_u32 << 8)
                | (1_u32 << 3)
                | u32::from((opcode >> 7) & 1);
            let w1 = u32::from(vaddr) | (u32::from(vdata) << 8) | (u32::from(srsrc >> 2) << 16);
            push(code, w0);
            push(code, w1);
        };

        // 0x00: s_mov_b32 s3, 0
        push(&mut code, sop1(0x003, 3, 128));
        // 0x04: s_load_dwordx8 s[16:23], s[2:3], 0 (2D UAV descriptor)
        push(&mut code, (0x3D_u32 << 26) | (0x003 << 18) | (16 << 6) | (2 >> 1));
        push(&mut code, 0x7D_u32 << 25);
        // 0x0c: v_mov_b32 v2, 0
        push(&mut code, vop1(0x001, 2, 128));
        // 0x10: v_cmp_lt_u32 vcc, 4, v0 (partial EXEC: tx > 4)
        push(&mut code, vopc(0x0c1, 0, 128 + 4));
        // 0x14: s_and_saveexec_b64 s[4:5], vcc
        push(&mut code, sop1(0x024, 4, 106));
        // 0x18: s_cbranch_execz +9 -> 0x40 (.after)
        push(&mut code, sopp(0x008, 9));
        // 0x1c: s_mov_b32 s8, s0 (save live root constant)
        push(&mut code, sop1(0x003, 8, 0));
        // 0x20: s_mov_b32 s0, 1 (clobber s0 so only deep without_skips follows the copy)
        push(&mut code, sop1(0x003, 0, 129));
        // 0x24: v_cmp_lt_u32 vcc, 7, v1 (ty >= 8: false in wave 0, true in wave 1 of 8x16)
        push(&mut code, vopc(0x0c1, 1, 128 + 7));
        // 0x28: s_bcnt1_i32_b64 s6, vcc (sets SCC = wave-dependent nonzero count)
        push(&mut code, sop1(0x010, 6, 106));
        // 0x2c: s_cbranch_scc0 +3 -> 0x3c (.inner_join)
        push(&mut code, sopp(0x004, 3));
        // 0x30 (.inner_body): v_cmp_eq_u32 vcc, 5, v0
        push(&mut code, vopc(0x0c2, 0, 128 + 5));
        // 0x34: s_bcnt1_i32_b64 s7, vcc (cross-lane count needing exchange under wave32 halves)
        push(&mut code, sop1(0x010, 7, 106));
        // 0x38: v_mov_b32 v2, s7
        push(&mut code, vop1(0x001, 2, 7));
        // 0x3c (.inner_join): s_mov_b32 s0, s8 (restore s0)
        push(&mut code, sop1(0x003, 0, 8));
        // 0x40 (.after): s_or_b64 exec, exec, s[4:5]
        push(&mut code, (2_u32 << 30) | (0x011 << 23) | (126 << 16) | (4 << 8) | 126);
        // 0x44: v_add_nc_u32 v2, s0, v2 (keeps restored s0 live across .after)
        push(&mut code, vop2(0x25, 2, 2, 0));
        // 0x48..0x50: replicate v2 into v3..v5 for 4-channel image_store
        push(&mut code, vop1(0x001, 3, 256 + 2));
        push(&mut code, vop1(0x001, 4, 256 + 2));
        push(&mut code, vop1(0x001, 5, 256 + 2));
        // 0x54: image_store v[2:5], v[0:1], s[16:23], dmask:0xf, dim:1
        push_mimg(&mut code, 0x008, 2, 0, 16);
        // 0x5c: s_endpgm
        push(&mut code, sopp(0x001, 0));

        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 2,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 2,
                slot: 1,
            }],
            io: crate::native::StageIo::Cs(ComputeIo {
                // 3 user SGPRs (s0, s2), 2 thread-id VGPRs (v0 = tx, v1 = ty), optional LDS blocks
                rsrc2: (3 << 1) | (1 << 11) | ((lds_blocks & 0x1FF) << 15),
                threads: [8, 16, 1],
            }),
            code,
        }
    }

    #[test]
    fn huge_signature_count_is_malformed() {
        // A row count of u32::MAX in an eight-byte part: no rows fit.
        let mut part = u32::MAX.to_le_bytes().to_vec();
        part.extend_from_slice(&8u32.to_le_bytes());
        assert!(matches!(signature(&part), Err(ShaderError::Malformed(_))));
    }

    #[test]
    fn wave64_form_round_trips_and_flags_approximate_forms() {
        for raw in 0..Wave64Form::COUNT as u8 {
            let form = Wave64Form::from_u8(raw).expect("valid Wave64Form code");
            assert_eq!(form.as_u8(), raw);
            assert!(!form.label().is_empty());
            let expected_approx = matches!(
                form,
                Wave64Form::LocalWavesApprox | Wave64Form::LocalWavesAnyApprox
            );
            assert_eq!(form.is_approximate(), expected_approx);
        }
        assert_eq!(Wave64Form::from_u8(Wave64Form::COUNT as u8), None);
        assert_eq!(Wave64Form::from_u8(255), None);
    }

    #[test]
    fn threaded_retry_preserves_wave64_form() {
        use crate::native::{ComputeIo, RootParam};

        let _guard = HostWaveGuard::set(32);

        // Minimal 32-byte empty DXBC container (no parts).
        let mut raw_dxbc = Vec::with_capacity(0x20);
        raw_dxbc.extend_from_slice(b"DXBC");
        raw_dxbc.extend_from_slice(&[0u8; 16]);
        raw_dxbc.extend_from_slice(&1u16.to_le_bytes());
        raw_dxbc.extend_from_slice(&0u16.to_le_bytes());
        raw_dxbc.extend_from_slice(&0x20u32.to_le_bytes());
        raw_dxbc.extend_from_slice(&0u32.to_le_bytes());
        let c = Container::parse(&raw_dxbc).expect("empty DXBC container");

        // Uniform diamond where arm_b leaves v2 reading an unmapped hardware SGPR (s1),
        // while v1 tracks which arm ran (1 on arm_a, 0 on arm_b). At the join, v_cmp_eq_u32
        // branches to `taken` only when v1 == 1, where v2 is read by a branch. Before jump
        // threading, the phi joins arm_b's missing value into `taken` and emit_program fails
        // with Unsupported; threading separates the arms so emit_program succeeds on retry.
        let mut code = Vec::new();
        let push = |code: &mut Vec<u8>, w: u32| code.extend_from_slice(&w.to_le_bytes());
        // 0: s_cmp_eq_u32 s0, 0
        push(&mut code, (0x17E_u32 << 23) | (0x006 << 16) | (128 << 8) | 0);
        // 4: s_cbranch_scc1 +3 -> offset 20 (arm_a)
        push(&mut code, (0x17F_u32 << 23) | (0x005 << 16) | 3);
        // 8 (arm_b): v_mov_b32 v1, 0
        push(&mut code, (0x3F_u32 << 25) | (1 << 17) | (0x001 << 9) | 128);
        // 12: v_mov_b32 v2, s1 (unmapped hardware SGPR input -> Val::Missing)
        push(&mut code, (0x3F_u32 << 25) | (2 << 17) | (0x001 << 9) | 1);
        // 16: s_branch +2 -> offset 28 (join)
        push(&mut code, (0x17F_u32 << 23) | (0x002 << 16) | 2);
        // 20 (arm_a): v_mov_b32 v1, 1
        push(&mut code, (0x3F_u32 << 25) | (1 << 17) | (0x001 << 9) | 129);
        // 24: v_mov_b32 v2, 0
        push(&mut code, (0x3F_u32 << 25) | (2 << 17) | (0x001 << 9) | 128);
        // 28 (join): v_cmp_eq_u32 vcc, 1, v1
        push(&mut code, (0x3E_u32 << 25) | (0x0c2 << 17) | (1 << 9) | 129);
        // 32: s_and_saveexec_b64 s[4:5], vcc (vcc_lo = 106)
        push(&mut code, (0x17D_u32 << 23) | (4 << 16) | (0x024 << 8) | 106);
        // 36: s_cbranch_execz +3 -> offset 52 (done_a)
        push(&mut code, (0x17F_u32 << 23) | (0x008 << 16) | 3);
        // 40 (taken): v_cmp_eq_u32 vcc, 0, v2
        push(&mut code, (0x3E_u32 << 25) | (0x0c2 << 17) | (2 << 9) | 128);
        // 44: s_and_saveexec_b64 s[6:7], vcc
        push(&mut code, (0x17D_u32 << 23) | (6 << 16) | (0x024 << 8) | 106);
        // 48: s_cbranch_execz +1 -> offset 56 (done_b)
        push(&mut code, (0x17F_u32 << 23) | (0x008 << 16) | 1);
        // 52 (done_a): s_endpgm
        push(&mut code, (0x17F_u32 << 23) | (0x001 << 16));
        // 56 (done_b): s_endpgm
        push(&mut code, (0x17F_u32 << 23) | (0x001 << 16));

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: crate::native::StageIo::Cs(ComputeIo {
                rsrc2: (2 << 1), // 2 user SGPRs (s0 mapped in layout, s1 unmapped)
                threads: [64, 1, 1],
            }),
            code,
        };

        let p = crate::spill::build(&native).expect("IR build");
        let st = structure::structure(&p).expect("structure");
        let io = io::raise(&p, &native).expect("io");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource");

        // Confirm the test actually exercises the threaded retry path.
        set_host_max_wave(32);
        assert!(
            matches!(emit_program(&c, &native, &p, &st, &io, &res), Err(ShaderError::Unsupported { .. })),
            "unthreaded emit_program must fail with Unsupported"
        );
        assert!(
            !threading::constant_edges(&p, &st).is_empty(),
            "threading must find constant edges to retry"
        );

        let shader_w32 = emit(&c, &native, &p, &st, &io, &res).expect("threaded retry must succeed on wave32 host");
        assert_eq!(shader_w32.wave64_form, Wave64Form::Original);
        assert!(!shader_w32.wave64_rule_fell_through);

        set_host_max_wave(64);
        let shader_w64 = emit(&c, &native, &p, &st, &io, &res).expect("threaded retry must succeed on wave64 host");
        assert_eq!(shader_w64.wave64_form, Wave64Form::NotApplicable);
        assert!(!shader_w64.wave64_rule_fell_through);
    }

    fn build_divergent_ballot_cs(threads: [u32; 3], with_constant_lane_mask: bool) -> NativeProgram {
        use crate::native::{ComputeIo, ResourceType, RootParam, RootType, StageIo, UsedResource};

        let mut code = Vec::new();
        let push_s_mov_lit = |code: &mut Vec<u8>, sdst: u8, lit: u32| {
            let w0 = (0x17D_u32 << 23) | (u32::from(sdst) << 16) | (0x003 << 8) | 0xFF;
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&lit.to_le_bytes());
        };
        let push_s_load_dwordx8 = |code: &mut Vec<u8>, sdst: u8, sbase: u8, offset: u32| {
            let w0 = (0x3D_u32 << 26)
                | (0x003 << 18)
                | (u32::from(sdst) << 6)
                | u32::from(sbase >> 1);
            let w1 = (0x7D_u32 << 25) | (offset & 0x001F_FFFF);
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&w1.to_le_bytes());
        };
        let push_sop1 = |code: &mut Vec<u8>, op: u32, sdst: u8, ssrc0: u8| {
            let w0 = (0x17D_u32 << 23) | (u32::from(sdst) << 16) | (op << 8) | u32::from(ssrc0);
            code.extend_from_slice(&w0.to_le_bytes());
        };
        let push_sopp = |code: &mut Vec<u8>, op: u32, imm: i16| {
            let w0 = (0x17F_u32 << 23) | (op << 16) | u32::from(imm as u16);
            code.extend_from_slice(&w0.to_le_bytes());
        };
        let push_vopc = |code: &mut Vec<u8>, op: u32, src0: u16, vsrc1: u8| {
            let w0 = (0x3E_u32 << 25) | (op << 17) | (u32::from(vsrc1) << 9) | u32::from(src0 & 0x1FF);
            code.extend_from_slice(&w0.to_le_bytes());
        };
        let push_v_mov_src = |code: &mut Vec<u8>, vdst: u8, src0: u16| {
            let w0 = (0x3F_u32 << 25) | (u32::from(vdst) << 17) | (0x001 << 9) | u32::from(src0 & 0x1FF);
            code.extend_from_slice(&w0.to_le_bytes());
        };
        let push_v_mov_lit = |code: &mut Vec<u8>, vdst: u8, lit: u32| {
            let w0 = (0x3F_u32 << 25) | (u32::from(vdst) << 17) | (0x001 << 9) | 0xFF;
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&lit.to_le_bytes());
        };
        let push_v_cndmask_vop3 = |code: &mut Vec<u8>, vdst: u8, src0: u16, src1: u16, ssrc2: u8| {
            let w0 = (0x35_u32 << 26) | (0x101 << 16) | u32::from(vdst);
            let w1 = u32::from(src0 & 0x1FF)
                | (u32::from(src1 & 0x1FF) << 9)
                | (u32::from(ssrc2) << 18);
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&w1.to_le_bytes());
        };
        let push_image_store = |code: &mut Vec<u8>, vdata: u8, vaddr: u8, srsrc: u8| {
            let w0 = (0x3C_u32 << 26) | (0x008 << 18) | (0xF << 8) | (1 << 3);
            let w1 = u32::from(vaddr) | (u32::from(vdata) << 8) | (u32::from(srsrc >> 2) << 16);
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&w1.to_le_bytes());
        };

        // Load 2D UAV descriptor into s[20:27] from UAV table at s2 (s3 = 0).
        push_s_mov_lit(&mut code, 3, 0);
        push_s_load_dwordx8(&mut code, 20, 2, 0);
        // Scalar s4 initialized before the per-lane branch and overwritten inside it,
        // preventing `without_skips` from stripping the branch.
        push_s_mov_lit(&mut code, 4, 0);
        // Per-lane branch: v_cmp_gt_u32 vcc, 8, v0 (inline 8 = 136)
        push_vopc(&mut code, 0x0c4, 136, 0);
        // s_and_saveexec_b64 s[6:7], vcc
        push_sop1(&mut code, 0x024, 6, 106);
        // s_cbranch_execz +2 (skips the 2-dword body below)
        push_sopp(&mut code, 0x008, 2);
        // Inside per-lane branch: compute a lane mask and count it as data
        // v_cmp_gt_u32 vcc, 4, v0 (inline 4 = 132)
        push_vopc(&mut code, 0x0c4, 132, 0);
        // s_bcnt1_i32_b64 s4, vcc
        push_sop1(&mut code, 0x010, 4, 106);
        // Join: restore EXEC (s_mov_b64 exec, s[6:7]) and store to UAV
        push_sop1(&mut code, 0x004, 126, 6);
        if with_constant_lane_mask {
            // Constant lane mask (`0x5555_5555_5555_5555`) in s[8:9] read by v_cndmask_b32:
            // refused by local half-waves ("a constant lane mask in a half-wave"), so a
            // 64-thread shader reaches exact `widen` instead of approximate local waves.
            push_s_mov_lit(&mut code, 8, 0x5555_5555);
            push_s_mov_lit(&mut code, 9, 0x5555_5555);
            push_v_mov_src(&mut code, 14, 4);
            push_v_mov_lit(&mut code, 15, 0);
            push_v_cndmask_vop3(&mut code, 10, 256 + 15, 256 + 14, 8);
        } else {
            push_v_mov_src(&mut code, 10, 4);
        }
        push_v_mov_src(&mut code, 11, 4);
        push_v_mov_src(&mut code, 12, 4);
        push_v_mov_src(&mut code, 13, 4);
        push_v_mov_lit(&mut code, 20, 0);
        push_v_mov_lit(&mut code, 21, 0);
        push_image_store(&mut code, 10, 20, 20);
        // s_endpgm
        push_sopp(&mut code, 0x001, 0);

        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 32,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 2,
                slot: 1,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 2,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: (3 << 1),
                threads,
            }),
            code,
        }
    }

    #[test]
    fn unlisted_16x16_wave64_with_divergent_ballot_uses_exact_lane_pairs() {
        let native = build_divergent_ballot_cs([16, 16, 1], false);
        let container = Container {
            digest: [0; 16],
            version: (1, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        let p = crate::spill::build(&native).expect("IR build");
        let st = crate::structure::structure(&p).expect("structure");
        let io = crate::io::raise(&p, &native).expect("io");
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("res");

        let (shader, paired, local_approx) = lower::with_host_max_wave(32, || {
            let shader = emit(&container, &native, &p, &st, &io, &res)
                .expect("16x16 Wave64 shader must translate on 32-lane host");
            let (paired, paired_wave) = lane_pairs(&container, &native, &p)
                .expect("lane_pairs must succeed for this 16x16 Wave64 shader");
            assert_eq!(paired_wave, Some(32));
            let (local_approx, local_wave) =
                lower::with_local_waves(|| emit_program(&container, &native, &p, &st, &io, &res))
                    .expect("local_waves fallback must also lower for comparison");
            assert_eq!(local_wave, Some(32));
            (shader, paired, local_approx)
        });

        assert_ne!(
            paired.dxil, local_approx.dxil,
            "lane_pairs and approximate local_waves must emit distinct DXIL"
        );
        assert_eq!(
            shader.dxil, paired.dxil,
            "unlisted 16x16 Wave64 shader with divergent ballot must use exact LanePairs instead of approximate half-waves"
        );
        assert_eq!(shader.wave64_form, Wave64Form::LanePairs);
        assert!(!shader.wave64_rule_fell_through);
        lower::shadow_lowering_tests::validate_dxil_container(&shader.dxil);
    }

    #[test]
    fn unlisted_64_thread_exact_widen_shader_keeps_identical_bytes() {
        let native = build_divergent_ballot_cs([8, 8, 1], true);
        let container = Container {
            digest: [0; 16],
            version: (1, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        let p = crate::spill::build(&native).expect("IR build");
        let st = crate::structure::structure(&p).expect("structure");
        let io = crate::io::raise(&p, &native).expect("io");
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("res");

        let (shader, widened, paired) = lower::with_host_max_wave(32, || {
            let local_err =
                lower::with_local_waves_any(|| emit_program(&container, &native, &p, &st, &io, &res));
            assert!(
                local_err.is_err(),
                "local_waves_any must refuse constant lane mask so this 64-thread shader reaches widen, got {local_err:?}"
            );
            let (widened, widen_wave) = widen(&container, &native, &p, false)
                .expect("widen must succeed for 64-thread constant-mask shader");
            assert_eq!(widen_wave, Some(32));
            let (paired, pair_wave) = lane_pairs(&container, &native, &p)
                .expect("lane_pairs must also accept this 64-thread shader");
            assert_eq!(pair_wave, Some(32));
            let shader = emit(&container, &native, &p, &st, &io, &res)
                .expect("64-thread constant-mask shader must translate");
            (shader, widened, paired)
        });

        assert_ne!(
            widened.dxil, paired.dxil,
            "widen and lane_pairs must emit distinct DXIL"
        );
        assert_eq!(
            shader.dxil, widened.dxil,
            "shader that already gets an exact form via widen must keep identical bytes"
        );
        assert_eq!(shader.wave64_form, Wave64Form::WidenFallback);
        assert!(!shader.wave64_rule_fell_through);
        lower::shadow_lowering_tests::validate_dxil_container(&shader.dxil);
    }

    #[test]
    fn lane_pairs_accepts_multiwave_divergent_skip_without_body_barriers() {
        let _wave = HostWaveGuard::set(32);
        let raw = empty_dxbc();
        let c = Container::parse(&raw).expect("empty DXBC container");
        let native = synth_multiwave_divergent_skip_program(0);
        let p = crate::spill::build(&native).expect("IR build");

        // Confirm only deep without_skips strips the outer skip while s0 is saved/restored.
        assert!(
            ir::without_skips(&p, false).is_none(),
            "shallow without_skips must keep the skip while s0 is saved and restored"
        );

        // Under STRIPPED_GONE, WithoutSkipsDeep treats the inner wave-divergent s_cbranch_scc0
        // block as all-lane and emits group barriers inside the shader body (more than the
        // single entry-block prologue barrier).
        let (deep_barriers, inner_all_lane) = ir::with_gone(true, || {
            let stripped = ir::without_skips(&p, true).expect("deep without_skips strips the skip");
            let st_s = structure::structure(&stripped).expect("structure stripped");
            let io_s = io::raise(&stripped, &native).expect("io stripped");
            let res_s = resource::track(&stripped, &native.layout, native.stage, Some(&st_s))
                .expect("res stripped");
            let all = lower::all_lane_blocks(&st_s).expect("all_lane_blocks");
            let inner_block = stripped
                .blocks
                .iter()
                .position(|b| b.offset == 0x30)
                .expect("inner wave-divergent block at 0x30");
            let parts = lower::Parts {
                native: &native,
                p: &stripped,
                st: &st_s,
                io: &io_s,
                res: &res_s,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            };
            let lowered = lower::lower(&parts).expect("WithoutSkipsDeep lowers");
            assert_eq!(lowered.wave_size, Some(32));
            (lowered.calls_to("dx.op.barrier").len(), all[inner_block])
        });
        assert!(
            inner_all_lane,
            "WithoutSkipsDeep all_lane_blocks treats inner wave-divergent block as all-lane"
        );
        assert!(
            deep_barriers > 1,
            "WithoutSkipsDeep should emit body group barriers for half-wave exchanges, got {deep_barriers}"
        );

        // LanePairs (even with gone_on = true, matching the 12 staying in STRIPPED_GONE) is
        // accepted as wave32 with only the 1 entry-block wave-counter barrier and zero body
        // barriers.
        let (paired_shader, paired_wave) = ir::with_gone(true, || lane_pairs(&c, &native, &p))
            .expect("LanePairs must accept the multi-wave LDS-free shader even with STRIPPED_GONE");
        assert_eq!(paired_wave, Some(32));
        assert!(!paired_shader.dxil.is_empty());

        let paired_barriers = ir::with_gone(true, || {
            let per_lane = structure::structure(&p).expect("structure");
            let wide: std::collections::HashSet<usize> = (0..p.blocks.len())
                .filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some())
                .collect();
            let st_w = structure::structure_wide(&p, &wide).expect("structure_wide");
            let io_w = io::raise(&p, &native).expect("io");
            let res_w =
                resource::track(&p, &native.layout, native.stage, Some(&st_w)).expect("resource");
            let parts = lower::Parts {
                native: &native,
                p: &p,
                st: &st_w,
                io: &io_w,
                res: &res_w,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            };
            let lowered = lower::with_lane_pairs(|| lower::lower(&parts))
                .expect("LanePairs lowering succeeds");
            assert_eq!(lowered.wave_size, Some(32));
            lowered.calls_to("dx.op.barrier").len()
        });
        assert_eq!(
            paired_barriers, 1,
            "LanePairs on a multi-wave group should only have the 1 entry wave-counter barrier"
        );

        // If LanePairs refuses (e.g. a shader with group memory), it returns Err cleanly and
        // leaves thread-local wave32 mode intact so emit_forms continues down the ladder.
        let native_lds = synth_multiwave_divergent_skip_program(1);
        let p_lds = crate::spill::build(&native_lds).expect("IR build lds");
        assert!(
            ir::with_gone(true, || lane_pairs(&c, &native_lds, &p_lds)).is_err(),
            "LanePairs must refuse a shader with thread-group memory"
        );
        assert!(
            host_uses_wave32(),
            "refused LanePairs attempt must restore host_uses_wave32"
        );
    }

    #[test]
    fn non_tiled_shadow_shader_emits_identical_bytes_regardless_of_switch() {
        let _wave = HostWaveGuard::set(32);
        let raw = empty_dxbc();
        let c = Container::parse(&raw).expect("empty DXBC container");
        let native = synth_multiwave_divergent_skip_program(0);
        let p = crate::spill::build(&native).expect("IR build");
        let st = structure::structure(&p).expect("structure");
        let io = io::raise(&p, &native).expect("io");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource");

        let on = by_hash::with_tiled_shadow_lane_pairs(true, || {
            emit(&c, &native, &p, &st, &io, &res).expect("emit with switch on")
        });
        let off = by_hash::with_tiled_shadow_lane_pairs(false, || {
            emit(&c, &native, &p, &st, &io, &res).expect("emit with switch off")
        });
        assert_eq!(
            on.dxil, off.dxil,
            "shaders outside the twelve tiled shadow variants must emit identical DXIL bytes"
        );
    }
}

#[cfg(test)]
mod threaded_retry_tests {
    use super::*;
    use super::lower::validate_dxil_container;
    use crate::native::{ComputeIo, RootParam};

    fn empty_dxbc() -> Vec<u8> {
        let mut raw = Vec::with_capacity(0x20);
        raw.extend_from_slice(b"DXBC");
        raw.extend_from_slice(&[0u8; 16]);
        raw.extend_from_slice(&1u16.to_le_bytes());
        raw.extend_from_slice(&0u16.to_le_bytes());
        raw.extend_from_slice(&0x20u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw
    }

    /// Reads the fixed `WaveSize` recorded in the emitted container's `PSV0` part.
    fn emitted_wave_size(dxil: &[u8]) -> Option<u32> {
        let parsed = Container::parse(dxil).expect("emitted DXIL container");
        let psv = parsed.part(FourCC::PSV0).expect("emitted PSV0 part").data;
        let min = crate::dxbc::u32_at(psv, 4 + 16).expect("PSV0 min wave size");
        let max = crate::dxbc::u32_at(psv, 4 + 20).expect("PSV0 max wave size");
        if min == 0 && max == u32::MAX {
            None
        } else {
            assert_eq!(min, max, "expected matching min/max WaveSize in PSV0");
            Some(min)
        }
    }

    struct Asm {
        words: Vec<u32>,
    }

    impl Asm {
        fn new() -> Self {
            Self { words: Vec::new() }
        }

        fn pos(&self) -> usize {
            self.words.len()
        }

        fn push(&mut self, w: u32) {
            self.words.push(w);
        }

        fn patch_sopp_branch(&mut self, at: usize, target: usize) {
            let delta = (target as isize - at as isize - 1) as i16 as u16;
            self.words[at] = (self.words[at] & 0xFFFF_0000) | u32::from(delta);
        }

        fn into_bytes(self) -> Vec<u8> {
            let mut out = Vec::with_capacity(self.words.len() * 4);
            for w in self.words {
                out.extend_from_slice(&w.to_le_bytes());
            }
            out
        }

        // SOPC: s_cmp_eq_u32 ssrc0, ssrc1
        fn s_cmp_eq_u32(&mut self, ssrc0: u32, ssrc1: u32) {
            self.push((0x17E_u32 << 23) | (0x006 << 16) | (ssrc1 << 8) | ssrc0);
        }

        // SOPP: s_endpgm / s_branch / s_cbranch_scc1 / s_cbranch_vccz / s_cbranch_execz
        fn s_endpgm(&mut self) {
            self.push((0x17F_u32 << 23) | (0x001 << 16));
        }

        fn s_branch_placeholder(&mut self) -> usize {
            let at = self.pos();
            self.push((0x17F_u32 << 23) | (0x002 << 16));
            at
        }

        fn s_cbranch_scc1_placeholder(&mut self) -> usize {
            let at = self.pos();
            self.push((0x17F_u32 << 23) | (0x005 << 16));
            at
        }

        fn s_cbranch_vccz_placeholder(&mut self) -> usize {
            let at = self.pos();
            self.push((0x17F_u32 << 23) | (0x006 << 16));
            at
        }

        fn s_cbranch_execz_placeholder(&mut self) -> usize {
            let at = self.pos();
            self.push((0x17F_u32 << 23) | (0x008 << 16));
            at
        }

        // SOP1: s_not_b64 / s_bcnt1_i32_b64 / s_ff1_i32_b64
        fn s_not_b64(&mut self, sdst: u32, ssrc0: u32) {
            self.push((0x17D_u32 << 23) | (sdst << 16) | (0x008 << 8) | ssrc0);
        }

        fn s_bcnt1_i32_b64(&mut self, sdst: u32, ssrc0: u32) {
            self.push((0x17D_u32 << 23) | (sdst << 16) | (0x010 << 8) | ssrc0);
        }

        fn s_ff1_i32_b64(&mut self, sdst: u32, ssrc0: u32) {
            self.push((0x17D_u32 << 23) | (sdst << 16) | (0x014 << 8) | ssrc0);
        }

        // SOP1: s_and_saveexec_b64 sdst, ssrc0 (vcc = 106)
        fn s_and_saveexec_b64_vcc(&mut self, sdst: u32) {
            self.push((0x17D_u32 << 23) | (sdst << 16) | (0x024 << 8) | 106);
        }

        // SOP1: s_mov_b64 exec, ssrc0 (exec = 126)
        fn s_mov_b64_exec(&mut self, ssrc0: u32) {
            self.push((0x17D_u32 << 23) | (126 << 16) | (0x004 << 8) | ssrc0);
        }

        // VOP1: v_mov_b32 vdst, src0 (src0: 0..105 sgpr, 128+k inline int, 256+v vgpr)
        fn v_mov_b32(&mut self, vdst: u32, src0: u32) {
            self.push((0x3F_u32 << 25) | (vdst << 17) | (0x001 << 9) | src0);
        }

        // VOPC: v_cmp_eq_u32 vcc, src0, vsrc1
        fn v_cmp_eq_u32(&mut self, src0: u32, vsrc1: u32) {
            self.push((0x3E_u32 << 25) | (0x0c2 << 17) | (vsrc1 << 9) | src0);
        }

        // VOP3: v_readlane_b32 sdst, vsrc, lane_inline (0..=63)
        fn v_readlane_b32(&mut self, sdst: u32, vsrc: u32, lane: u32) {
            self.push((0x35_u32 << 26) | (0x360 << 16) | sdst);
            self.push((256 + vsrc) | ((128 + lane) << 9));
        }

        // DS: ds_write_b32 addr_v, data_v
        fn ds_write_b32(&mut self, addr_v: u32, data_v: u32) {
            self.push((0x36_u32 << 26) | (0x00d << 18));
            self.push(addr_v | (data_v << 8));
        }

        // DS: ds_read_b32 dst_v, addr_v
        fn ds_read_b32(&mut self, dst_v: u32, addr_v: u32) {
            self.push((0x36_u32 << 26) | (0x036 << 18));
            self.push(addr_v | (dst_v << 24));
        }
    }

    /// Emits a uniform diamond on `s0 == 0` where `arm_b` puts unmapped `s1` into `v2`
    /// (`Val::Missing`) and `v1 = 0`, while `arm_a` puts `0` into `v2` and `v1 = 1`.
    /// The join branches to `done_a` when `v1 != 1`, falling through to `taken` where
    /// the caller builds the body. Returns the branch index targeting `done_a`.
    fn push_threading_diamond(a: &mut Asm) -> usize {
        a.s_cmp_eq_u32(0, 128); // s0 == 0
        let br_arm_a = a.s_cbranch_scc1_placeholder();
        // arm_b: v1 = 0, v2 = s1 (unmapped -> Val::Missing)
        a.v_mov_b32(1, 128);
        a.v_mov_b32(2, 1);
        let br_join = a.s_branch_placeholder();
        // arm_a: v1 = 1, v2 = 0
        let arm_a = a.pos();
        a.patch_sopp_branch(br_arm_a, arm_a);
        a.v_mov_b32(1, 129);
        a.v_mov_b32(2, 128);
        // join: branch to done_a if v1 != 1
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.v_cmp_eq_u32(129, 1);
        a.s_and_saveexec_b64_vcc(4);
        a.s_cbranch_execz_placeholder()
    }

    fn cs_wave64(code: Vec<u8>, lds_granules: u32) -> NativeProgram {
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: crate::native::StageIo::Cs(ComputeIo {
                rsrc2: (2 << 1) | (lds_granules << 15),
                threads: [64, 1, 1],
            }),
            code,
        }
    }

    fn prepare(native: &NativeProgram) -> (ir::Program, structure::Structured, io::Io, resource::Resources) {
        let p = crate::spill::build(native).expect("IR build");
        let st = structure::structure(&p).expect("structure");
        let io = io::raise(&p, native).expect("io");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource");
        (p, st, io, res)
    }

    fn thread_once(
        native: &NativeProgram,
        p: &ir::Program,
        st: &structure::Structured,
    ) -> (ir::Program, structure::Structured, io::Io, resource::Resources) {
        let edges = threading::constant_edges(p, st);
        assert!(!edges.is_empty(), "expected constant edges for jump threading");
        let pt = ir::thread_edges(p, &edges).expect("thread_edges");
        let st_t = structure::structure(&pt).expect("threaded structure");
        let io_t = io::raise(&pt, native).expect("threaded io");
        let res_t = resource::track(&pt, &native.layout, native.stage, Some(&st_t)).expect("threaded resource");
        (pt, st_t, io_t, res_t)
    }

    /// Failure mode 1: threaded `emit_program` returns `Ok((_, Some(64)))` because LDS
    /// read+write sits behind a per-lane early-out. On a 32-lane host, `emit` must run
    /// the threaded program through the wave64->wave32 form ladder and never return a
    /// `WaveSize(64)` shader.
    #[test]
    fn threaded_retry_on_wave32_host_does_not_return_wave64_lds_shader() {
        let _guard = HostWaveGuard::set(32);
        let raw = empty_dxbc();
        let c = Container::parse(&raw).expect("empty DXBC");

        let mut a = Asm::new();
        let br_done_a = push_threading_diamond(&mut a);
        // taken: per-lane early-out comparing v2 (0 after threading, Missing before) with v0
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_done_b = a.s_cbranch_execz_placeholder();
        // body behind early-out: LDS write + read in a non-all-lane region
        a.ds_write_b32(2, 0);
        a.ds_read_b32(3, 2);
        a.v_mov_b32(4, 256 + 3);
        a.s_endpgm();
        let done_a = a.pos();
        a.patch_sopp_branch(br_done_a, done_a);
        a.s_endpgm();
        let done_b = a.pos();
        a.patch_sopp_branch(br_done_b, done_b);
        a.s_endpgm();

        let native = cs_wave64(a.into_bytes(), 1);
        let (p, st, io, res) = prepare(&native);

        // Preconditions: unthreaded fails Unsupported; threaded plain emit_program asks for WaveSize(64).
        assert!(
            matches!(emit_program(&c, &native, &p, &st, &io, &res), Err(ShaderError::Unsupported { .. })),
            "unthreaded emit_program must fail with Unsupported"
        );
        let (pt, st_t, io_t, res_t) = thread_once(&native, &p, &st);
        let (_, plain_wave) = emit_program(&c, &native, &pt, &st_t, &io_t, &res_t)
            .expect("threaded plain emit_program should emit WaveSize(64)");
        assert_eq!(plain_wave, Some(64), "precondition: plain threaded emit_program returns Some(64)");

        let shader = emit(&c, &native, &p, &st, &io, &res).expect("threaded retry must succeed on wave32 host");
        assert_ne!(
            emitted_wave_size(&shader.dxil),
            Some(64),
            "wave32 host must never receive a WaveSize(64) shader from threaded retry"
        );
        assert_eq!(emitted_wave_size(&shader.dxil), Some(32));
        validate_dxil_container(&shader.dxil);

        // Must match the exact bytes the non-threaded ladder produces on the threaded IR.
        let direct = emit(&c, &native, &pt, &st_t, &io_t, &res_t).expect("non-threaded ladder on threaded IR");
        assert_eq!(shader.dxil, direct.dxil, "threaded retry must pick the same form as the non-threaded ladder");

        // On a 64-lane host, WaveSize(64) stays native.
        set_host_max_wave(64);
        let shader_w64 = emit(&c, &native, &p, &st, &io, &res).expect("threaded retry must succeed on wave64 host");
        assert_eq!(emitted_wave_size(&shader_w64.dxil), Some(64));
        validate_dxil_container(&shader_w64.dxil);
    }

    /// Failure mode 2: threaded `emit_program` fails with a `needs_every_lane` error
    /// (`v_readlane_b32` crossing halves behind a per-lane early-out). On a 32-lane host,
    /// `emit` must apply the wave64->wave32 ladder instead of failing outright.
    #[test]
    fn threaded_retry_on_wave32_host_applies_ladder_for_cross_lane_behind_early_out() {
        let _guard = HostWaveGuard::set(32);
        let raw = empty_dxbc();
        let c = Container::parse(&raw).expect("empty DXBC");

        let mut a = Asm::new();
        let br_done_a = push_threading_diamond(&mut a);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_done_b = a.s_cbranch_execz_placeholder();
        // Cross-half lane read behind early-out: needs every lane to exchange between wave32 halves.
        // Branch on s8 so the result is live and lowering must materialize it.
        a.v_readlane_b32(8, 0, 33);
        a.s_cmp_eq_u32(8, 128);
        let br_used = a.s_cbranch_scc1_placeholder();
        a.s_endpgm();
        let done_a = a.pos();
        a.patch_sopp_branch(br_done_a, done_a);
        a.s_endpgm();
        let done_b = a.pos();
        a.patch_sopp_branch(br_done_b, done_b);
        a.patch_sopp_branch(br_used, done_b);
        a.s_endpgm();

        let native = cs_wave64(a.into_bytes(), 0);
        let (p, st, io, res) = prepare(&native);

        assert!(
            matches!(emit_program(&c, &native, &p, &st, &io, &res), Err(ShaderError::Unsupported { .. })),
            "unthreaded emit_program must fail with Unsupported"
        );
        let (pt, st_t, io_t, res_t) = thread_once(&native, &p, &st);
        let plain_res = emit_program(&c, &native, &pt, &st_t, &io_t, &res_t);
        assert!(
            matches!(
                &plain_res,
                Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what)
            ),
            "precondition: plain threaded emit_program must fail with needs_every_lane, got {plain_res:?}"
        );

        let shader = emit(&c, &native, &p, &st, &io, &res)
            .expect("threaded retry must succeed via wave64->wave32 form ladder");
        assert_eq!(emitted_wave_size(&shader.dxil), Some(32));
        validate_dxil_container(&shader.dxil);

        let direct = emit(&c, &native, &pt, &st_t, &io_t, &res_t).expect("non-threaded ladder on threaded IR");
        assert_eq!(shader.dxil, direct.dxil);
    }

    /// Deeper ladder rungs: cross-half lane read behind an interior per-lane skip (not an
    /// early-out), so `without_early_outs` does not resolve it and the ladder must advance
    /// to `without_skips` / later wave64 forms.
    #[test]
    fn threaded_retry_on_wave32_host_reaches_deeper_ladder_forms() {
        let _guard = HostWaveGuard::set(32);
        let raw = empty_dxbc();
        let c = Container::parse(&raw).expect("empty DXBC");

        let mut a = Asm::new();
        let br_done_a = push_threading_diamond(&mut a);
        // Initialize v4 before the interior skip so the post-if phi is well-defined.
        a.v_mov_b32(4, 128);
        // Interior per-lane skip that restores EXEC before storing to LDS and ending.
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_after_if = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(8, 0, 33);
        a.v_mov_b32(4, 8);
        let after_if = a.pos();
        a.patch_sopp_branch(br_after_if, after_if);
        a.s_mov_b64_exec(6);
        // Side-effecting LDS store in an all-lane block keeps v4 (and v_readlane_b32) live
        // even after `without_early_outs`.
        a.ds_write_b32(2, 4);
        a.s_endpgm();
        let done_a = a.pos();
        a.patch_sopp_branch(br_done_a, done_a);
        a.s_endpgm();

        let native = cs_wave64(a.into_bytes(), 1);
        let (p, st, io, res) = prepare(&native);

        assert!(
            matches!(emit_program(&c, &native, &p, &st, &io, &res), Err(ShaderError::Unsupported { .. })),
            "unthreaded emit_program must fail with Unsupported"
        );
        let (pt, st_t, io_t, res_t) = thread_once(&native, &p, &st);
        let plain_res = emit_program(&c, &native, &pt, &st_t, &io_t, &res_t);
        assert!(
            matches!(
                &plain_res,
                Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what)
            ),
            "precondition: plain threaded emit_program must fail with needs_every_lane, got {plain_res:?}"
        );
        if let Some(no_eo) = ir::without_early_outs(&pt) {
            let st_eo = structure::structure(&no_eo).expect("structure");
            let io_eo = io::raise(&no_eo, &native).expect("io");
            let res_eo = resource::track(&no_eo, &native.layout, native.stage, Some(&st_eo)).expect("res");
            let eo_res = emit_program(&c, &native, &no_eo, &st_eo, &io_eo, &res_eo);
            assert!(
                matches!(
                    &eo_res,
                    Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what)
                ),
                "precondition: without_early_outs alone must not resolve the interior skip, got {eo_res:?}"
            );
        }

        let shader = emit(&c, &native, &p, &st, &io, &res)
            .expect("threaded retry must succeed via deeper wave64->wave32 ladder forms");
        assert_eq!(emitted_wave_size(&shader.dxil), Some(32));
        validate_dxil_container(&shader.dxil);

        let direct = emit(&c, &native, &pt, &st_t, &io_t, &res_t).expect("non-threaded ladder on threaded IR");
        assert_eq!(shader.dxil, direct.dxil);
    }

    /// Both ladders run in sequence: unthreaded `original` hits `needs_every_lane` (so the
    /// unthreaded ladder runs and fails on the unthreaded missing-register phi in every form),
    /// then jump threading resolves the phi and the threaded ladder succeeds at WaveSize(32).
    #[test]
    fn threaded_retry_succeeds_after_unthreaded_ladder_exhausts_on_missing_reg() {
        let _guard = HostWaveGuard::set(32);
        let raw = empty_dxbc();
        let c = Container::parse(&raw).expect("empty DXBC");

        let mut a = Asm::new();
        let br_done_a = push_threading_diamond(&mut a);
        // Per-lane early-out on v0 == 0 (independent of v2), so unthreaded hits needs_every_lane first.
        a.v_cmp_eq_u32(128, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_done_b = a.s_cbranch_execz_placeholder();
        // Cross-half lane read first (triggers needs_every_lane on original), then store v2
        // to LDS (side effect keeps v2 live across without_early_outs/without_skips so every
        // unthreaded ladder form still fails on arm_b's Val::Missing).
        a.v_readlane_b32(8, 0, 33);
        a.s_cmp_eq_u32(8, 128);
        let br_used = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(3, 128);
        a.ds_write_b32(3, 2);
        a.s_endpgm();
        let done_a = a.pos();
        a.patch_sopp_branch(br_done_a, done_a);
        a.s_endpgm();
        let done_b = a.pos();
        a.patch_sopp_branch(br_done_b, done_b);
        a.patch_sopp_branch(br_used, done_b);
        a.s_endpgm();

        let native = cs_wave64(a.into_bytes(), 1);
        let (p, st, io, res) = prepare(&native);

        let orig = emit_program(&c, &native, &p, &st, &io, &res);
        assert!(
            matches!(&orig, Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what)),
            "precondition: unthreaded original must hit needs_every_lane, got {orig:?}"
        );
        let (pt, st_t, io_t, res_t) = thread_once(&native, &p, &st);

        let shader = emit(&c, &native, &p, &st, &io, &res)
            .expect("threaded retry must succeed after unthreaded ladder fails");
        assert_eq!(emitted_wave_size(&shader.dxil), Some(32));
        validate_dxil_container(&shader.dxil);

        let direct = emit(&c, &native, &pt, &st_t, &io_t, &res_t).expect("non-threaded ladder on threaded IR");
        assert_eq!(shader.dxil, direct.dxil);
    }

    /// Guard against infinite retries: a program that still fails `Unsupported` after
    /// jump threading terminates cleanly with `Err(ShaderError::Unsupported)` instead of looping.
    #[test]
    fn threaded_retry_terminates_when_still_unsupported() {
        let _guard = HostWaveGuard::set(32);
        let raw = empty_dxbc();
        let c = Container::parse(&raw).expect("empty DXBC");

        let mut a = Asm::new();
        let br_done_a = push_threading_diamond(&mut a);
        // Even after threading resolves v2, unconditionally reading unmapped s1 stays Unsupported.
        a.v_mov_b32(3, 1);
        a.v_cmp_eq_u32(256 + 3, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_done_b = a.s_cbranch_execz_placeholder();
        a.s_endpgm();
        let done_a = a.pos();
        a.patch_sopp_branch(br_done_a, done_a);
        a.s_endpgm();
        let done_b = a.pos();
        a.patch_sopp_branch(br_done_b, done_b);
        a.s_endpgm();

        let native = cs_wave64(a.into_bytes(), 0);
        let (p, st, io, res) = prepare(&native);
        assert!(!threading::constant_edges(&p, &st).is_empty());
        assert!(matches!(
            emit(&c, &native, &p, &st, &io, &res),
            Err(ShaderError::Unsupported { .. })
        ));
    }

    /// Regression for jump-threaded `s_cbranch_execz` copies under `ir::with_gone(true)`:
    /// when `arm_a` precedes `arm_b`, `constant_edges` threads `(1, 3, 4)` (the not-taken
    /// arm of `s_cbranch_execz`). If the threaded copy kept its trailing `s_cbranch_execz`,
    /// `ir::left` misread it as a stripped branch, causing `ir::unfit` to reject every
    /// stripped form under `gone_on()`. Even when the taken arm is threaded, a trailing
    /// `s_cbranch_execz` produced a phantom 0-block `ir::left` entry.
    #[test]
    fn threaded_not_taken_execz_copy_is_not_misread_as_stripped_branch() {
        let _guard = HostWaveGuard::set(32);
        let raw = empty_dxbc();
        let c = Container::parse(&raw).expect("empty DXBC");

        // Diamond where arm_a (block 1) precedes arm_b (block 2):
        //   arm_a: v1 = 1, v2 = s1 (unmapped -> Val::Missing; never reaches done_a)
        //   arm_b: v1 = 0, v2 = 0 (reaches done_a)
        //   join (block 3): s_cbranch_execz done_a when v1 != 1; falls through to taken (block 4)
        //   taken (block 4): interior per-lane skip with cross-half v_readlane_b32 + LDS store
        //   done_a: restores exec and stores v2 to LDS (fails unthreaded due to arm_a's s1)
        let mut a = Asm::new();
        a.s_cmp_eq_u32(0, 128); // s0 == 0
        let br_arm_b = a.s_cbranch_scc1_placeholder();
        // block 1 (arm_a): v1 = 1, v2 = s1 (unmapped)
        a.v_mov_b32(1, 129);
        a.v_mov_b32(2, 1);
        let br_join = a.s_branch_placeholder();
        // block 2 (arm_b): v1 = 0, v2 = 0
        let arm_b = a.pos();
        a.patch_sopp_branch(br_arm_b, arm_b);
        a.v_mov_b32(1, 128);
        a.v_mov_b32(2, 128);
        // block 3 (join): branch to done_a if v1 != 1, else fall through to block 4 (taken)
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.v_cmp_eq_u32(129, 1);
        a.s_and_saveexec_b64_vcc(4);
        let br_done_a = a.s_cbranch_execz_placeholder();
        // block 4 (taken): interior per-lane skip + cross-half v_readlane_b32
        a.v_mov_b32(4, 128);
        a.v_mov_b32(5, 128);
        a.v_cmp_eq_u32(128, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_after_if = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(8, 0, 33);
        a.v_mov_b32(4, 8);
        let after_if = a.pos();
        a.patch_sopp_branch(br_after_if, after_if);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(5, 4);
        a.s_endpgm();
        // done_a: restore EXEC and read v2 (unmapped on arm_a, 0 on arm_b)
        let done_a = a.pos();
        a.patch_sopp_branch(br_done_a, done_a);
        a.s_mov_b64_exec(4);
        a.ds_write_b32(2, 0);
        a.s_endpgm();

        let native = cs_wave64(a.into_bytes(), 1);
        let (p, st, io, res) = prepare(&native);

        let edges = threading::constant_edges(&p, &st);
        assert_eq!(edges, vec![(1, 3, 4)], "precondition: arm_a must thread (1, 3, 4) to taken");

        let gone_off = ir::with_gone(false, || emit_forms(&c, &native, &p, &st, &io, &res))
            .expect("with_gone(false) must succeed at WaveSize(32)");
        assert_eq!(emitted_wave_size(&gone_off.dxil), Some(32));
        validate_dxil_container(&gone_off.dxil);

        let gone_on = ir::with_gone(true, || emit_forms(&c, &native, &p, &st, &io, &res))
            .expect("with_gone(true) must succeed at WaveSize(32)");
        assert_eq!(emitted_wave_size(&gone_on.dxil), Some(32));
        validate_dxil_container(&gone_on.dxil);

        let (pt, st_t, io_t, res_t) = thread_once(&native, &p, &st);
        let direct_gone_on = ir::with_gone(true, || emit_forms(&c, &native, &pt, &st_t, &io_t, &res_t))
            .expect("direct ladder on threaded IR with_gone(true)");
        assert_eq!(gone_on.dxil, direct_gone_on.dxil);
        assert!(
            ir::left(&pt).is_empty(),
            "threaded copy must not be misread as a stripped s_cbranch_execz, got {:?}",
            ir::left(&pt)
        );
        let copy = pt.blocks.last().expect("threaded copy block");
        assert_eq!(copy.offset, p.blocks[3].offset, "threaded copy keeps join offset");
        assert!(
            !copy.insts.last().is_some_and(|i| i.name().starts_with("s_cbranch_")),
            "threaded copy must not end in a conditional branch instruction"
        );

        // Taken-edge threading (arm_b before arm_a): no phantom 0-block ir::left entry
        // and no unused gone_slot LDS dwords when gone_on() is enabled without stripping.
        let mut b = Asm::new();
        let br = push_threading_diamond(&mut b);
        b.v_mov_b32(3, 256 + 2);
        b.ds_write_b32(3, 0);
        b.s_endpgm();
        let end = b.pos();
        b.patch_sopp_branch(br, end);
        b.s_endpgm();
        let taken_native = cs_wave64(b.into_bytes(), 1);
        let (tp, tst, tio, tres) = prepare(&taken_native);
        let tedges = threading::constant_edges(&tp, &tst);
        assert!(!tedges.is_empty());
        let tpt = ir::thread_edges(&tp, &tedges).expect("taken-edge thread_edges");
        assert!(
            ir::left(&tpt).is_empty(),
            "taken-edge threaded copy must not create a phantom ir::left entry, got {:?}",
            ir::left(&tpt)
        );
        let t_gone_off = ir::with_gone(false, || emit_forms(&c, &taken_native, &tp, &tst, &tio, &tres))
            .expect("taken-edge with_gone(false)");
        let t_gone_on = ir::with_gone(true, || emit_forms(&c, &taken_native, &tp, &tst, &tio, &tres))
            .expect("taken-edge with_gone(true)");
        assert_eq!(
            t_gone_off.dxil, t_gone_on.dxil,
            "taken-edge threading with no stripped branch must not allocate unused gone_slot LDS dwords"
        );
        validate_dxil_container(&t_gone_on.dxil);

        // Non-execz join (`s_cbranch_vccz`): threaded copy also drops its trailing conditional branch.
        let mut v = Asm::new();
        v.s_cmp_eq_u32(0, 128);
        let br_arm_b = v.s_cbranch_scc1_placeholder();
        v.v_mov_b32(1, 129);
        let br_join = v.s_branch_placeholder();
        let arm_b = v.pos();
        v.patch_sopp_branch(br_arm_b, arm_b);
        v.v_mov_b32(1, 128);
        let join = v.pos();
        v.patch_sopp_branch(br_join, join);
        v.v_cmp_eq_u32(129, 1);
        let br_end = v.s_cbranch_vccz_placeholder();
        v.s_endpgm();
        let end = v.pos();
        v.patch_sopp_branch(br_end, end);
        v.s_endpgm();
        let vcc_native = cs_wave64(v.into_bytes(), 0);
        let (vp, vst, _, _) = prepare(&vcc_native);
        let vedges = threading::constant_edges(&vp, &vst);
        assert!(!vedges.is_empty());
        let vpt = ir::thread_edges(&vp, &vedges).expect("vccz thread_edges");
        let vcopy = vpt.blocks.last().expect("vccz threaded copy");
        assert!(
            !vcopy.insts.last().is_some_and(|i| i.name().starts_with("s_cbranch_")),
            "threaded copy must drop trailing s_cbranch_vccz too"
        );
    }

    /// Byte-identity for shaders that do not hit the threaded retry path across every
    /// wave64->wave32 ladder rung: Original, `without_early_outs`, `without_skips(false)`,
    /// `without_skips(true)`, `with_local_waves` (exact and approx), `with_local_waves_any`,
    /// `widen` (both LDS and `MASK_ELSEWHERE`), and wave64 native host.
    #[test]
    fn non_retry_shaders_emit_identical_bytes() {
        let _guard = HostWaveGuard::set(32);
        let raw = empty_dxbc();
        let c = Container::parse(&raw).expect("empty DXBC");

        // 1. Plain wave64 CS (no cross-lane ops, no LDS)
        let plain = {
            let mut a = Asm::new();
            a.v_mov_b32(1, 128);
            a.v_cmp_eq_u32(256 + 1, 0);
            a.s_and_saveexec_b64_vcc(4);
            let br = a.s_cbranch_execz_placeholder();
            a.s_endpgm();
            let end = a.pos();
            a.patch_sopp_branch(br, end);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 0)
        };

        // 2. Non-threaded wave64 CS with LDS write+read behind early-out (hits without_early_outs on wave32)
        let lds_early_out = {
            let mut a = Asm::new();
            a.v_mov_b32(2, 128);
            a.v_cmp_eq_u32(256 + 2, 0);
            a.s_and_saveexec_b64_vcc(4);
            let br = a.s_cbranch_execz_placeholder();
            a.ds_write_b32(2, 0);
            a.ds_read_b32(3, 2);
            a.v_mov_b32(4, 256 + 3);
            a.s_endpgm();
            let end = a.pos();
            a.patch_sopp_branch(br, end);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 1)
        };

        // 3. Non-threaded wave64 CS with v_readlane_b32 behind early-out
        let readlane_early_out = {
            let mut a = Asm::new();
            a.v_cmp_eq_u32(128, 0);
            a.s_and_saveexec_b64_vcc(4);
            let br = a.s_cbranch_execz_placeholder();
            a.v_readlane_b32(8, 0, 33);
            a.s_cmp_eq_u32(8, 128);
            let br2 = a.s_cbranch_scc1_placeholder();
            a.s_endpgm();
            let end = a.pos();
            a.patch_sopp_branch(br, end);
            a.patch_sopp_branch(br2, end);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 0)
        };

        // 4. Non-threaded wave64 CS with v_readlane_b32 behind interior skip + LDS store (without_skips(false))
        let readlane_skip = {
            let mut a = Asm::new();
            a.v_mov_b32(2, 128);
            a.v_mov_b32(4, 128);
            a.v_cmp_eq_u32(256 + 2, 0);
            a.s_and_saveexec_b64_vcc(6);
            let br = a.s_cbranch_execz_placeholder();
            a.v_readlane_b32(8, 0, 33);
            a.v_mov_b32(4, 8);
            let after = a.pos();
            a.patch_sopp_branch(br, after);
            a.s_mov_b64_exec(6);
            a.ds_write_b32(2, 4);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 1)
        };

        // 5. Non-threaded wave64 CS with all-lane v_readlane_b32 (direct exchange in original)
        let readlane_direct = {
            let mut a = Asm::new();
            // Use v0 as a real VGPR so `ir::unspill` does not treat it as an SGPR spill slot.
            a.v_mov_b32(3, 256);
            a.v_readlane_b32(8, 0, 33);
            a.s_cmp_eq_u32(8, 128);
            let br = a.s_cbranch_scc1_placeholder();
            a.s_endpgm();
            let end = a.pos();
            a.patch_sopp_branch(br, end);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 0)
        };

        // 6. Nested interior skips sharing the join block: reaches `without_skips(true)` (deep).
        let readlane_deep_skip = {
            let mut a = Asm::new();
            a.v_mov_b32(2, 128);
            a.v_mov_b32(4, 128);
            a.v_cmp_eq_u32(128, 0);
            a.s_and_saveexec_b64_vcc(6);
            let br_outer = a.s_cbranch_execz_placeholder();
            a.v_cmp_eq_u32(129, 0);
            a.s_and_saveexec_b64_vcc(8);
            let br_inner = a.s_cbranch_execz_placeholder();
            a.v_readlane_b32(10, 0, 33);
            a.v_mov_b32(4, 10);
            let after = a.pos();
            a.patch_sopp_branch(br_outer, after);
            a.patch_sopp_branch(br_inner, after);
            a.s_mov_b64_exec(6);
            a.ds_write_b32(2, 4);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 1)
        };

        // 7. `s_ff1_i32_b64` used only to select the first lane behind non-strippable `s_cbranch_vccz`:
        // reaches `with_local_waves` (exact: `wave_local == Ok(())`).
        let local_waves_exact = {
            let mut a = Asm::new();
            a.v_cmp_eq_u32(128, 0);
            let br_end1 = a.s_cbranch_vccz_placeholder();
            a.v_cmp_eq_u32(129, 0);
            a.s_ff1_i32_b64(8, 106);
            a.v_cmp_eq_u32(8, 0);
            let br_end2 = a.s_cbranch_vccz_placeholder();
            a.s_endpgm();
            let end = a.pos();
            a.patch_sopp_branch(br_end1, end);
            a.patch_sopp_branch(br_end2, end);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 0)
        };

        // 8. `s_bcnt1_i32_b64` used as scalar data behind non-strippable `s_cbranch_vccz`:
        // fails `wave_local`, reaches `with_local_waves` (approx).
        let local_waves_approx = {
            let mut a = Asm::new();
            a.v_cmp_eq_u32(128, 0);
            let br_end1 = a.s_cbranch_vccz_placeholder();
            a.v_cmp_eq_u32(129, 0);
            a.s_bcnt1_i32_b64(8, 106);
            a.s_cmp_eq_u32(8, 128);
            let br_end2 = a.s_cbranch_scc1_placeholder();
            a.s_endpgm();
            let end = a.pos();
            a.patch_sopp_branch(br_end1, end);
            a.patch_sopp_branch(br_end2, end);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 0)
        };

        // 9. `v_readlane_b32` behind non-strippable `s_cbranch_vccz`:
        // fails `with_local_waves`, reaches `with_local_waves_any`.
        let local_waves_any = {
            let mut a = Asm::new();
            a.v_cmp_eq_u32(128, 0);
            let br_end1 = a.s_cbranch_vccz_placeholder();
            a.v_readlane_b32(8, 0, 33);
            a.s_cmp_eq_u32(8, 128);
            let br_end2 = a.s_cbranch_scc1_placeholder();
            a.s_endpgm();
            let end = a.pos();
            a.patch_sopp_branch(br_end1, end);
            a.patch_sopp_branch(br_end2, end);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 0)
        };

        // 10. LDS write+read behind non-strippable `s_cbranch_vccz`:
        // stays WaveSize(64) through `with_local_waves` and `with_local_waves_any`, reaches `widen`.
        let widen_lds = {
            let mut a = Asm::new();
            a.v_mov_b32(2, 128);
            a.v_cmp_eq_u32(256 + 2, 0);
            let br_end = a.s_cbranch_vccz_placeholder();
            a.ds_write_b32(2, 0);
            a.ds_read_b32(3, 2);
            a.v_mov_b32(4, 256 + 3);
            a.s_endpgm();
            let end = a.pos();
            a.patch_sopp_branch(br_end, end);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 1)
        };

        // 11. Complement mask (`s_not_b64`) under narrowed EXEC behind non-strippable `s_cbranch_vccz`:
        // triggers `MASK_ELSEWHERE` (`exact_only`), skips local-waves rungs, reaches `widen`.
        let widen_mask_elsewhere = {
            let mut a = Asm::new();
            a.v_cmp_eq_u32(128, 0);
            a.s_and_saveexec_b64_vcc(4);
            let br_end1 = a.s_cbranch_vccz_placeholder();
            a.v_cmp_eq_u32(129, 0);
            a.s_not_b64(8, 106);
            a.s_bcnt1_i32_b64(10, 8);
            a.s_cmp_eq_u32(10, 128);
            let br_end2 = a.s_cbranch_scc1_placeholder();
            a.s_endpgm();
            let end = a.pos();
            a.patch_sopp_branch(br_end1, end);
            a.patch_sopp_branch(br_end2, end);
            a.s_endpgm();
            cs_wave64(a.into_bytes(), 0)
        };

        // Prove each extended case reaches its exact target ladder rung on a 32-lane host.
        {
            let (p, st, io, res) = prepare(&readlane_deep_skip);
            assert!(matches!(
                emit_program(&c, &readlane_deep_skip, &p, &st, &io, &res),
                Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what)
            ));
            assert!(ir::without_early_outs(&p).is_none());
            let ws = ir::without_skips(&p, false).expect("shallow skip strips outer only");
            let st_ws = structure::structure(&ws).expect("structure");
            let io_ws = io::raise(&ws, &readlane_deep_skip).expect("io");
            let res_ws = resource::track(&ws, &readlane_deep_skip.layout, readlane_deep_skip.stage, Some(&st_ws)).expect("res");
            assert!(matches!(
                emit_program(&c, &readlane_deep_skip, &ws, &st_ws, &io_ws, &res_ws),
                Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what)
            ));
            assert!(lower::with_local_waves(|| emit_program(&c, &readlane_deep_skip, &p, &st, &io, &res)).is_err());
            let deep = ir::without_skips(&p, true).expect("deep skip strips both");
            let st_d = structure::structure(&deep).expect("structure");
            let io_d = io::raise(&deep, &readlane_deep_skip).expect("io");
            let res_d = resource::track(&deep, &readlane_deep_skip.layout, readlane_deep_skip.stage, Some(&st_d)).expect("res");
            assert_eq!(emit_program(&c, &readlane_deep_skip, &deep, &st_d, &io_d, &res_d).unwrap().1, Some(32));
        }
        {
            let (p, st, io, res) = prepare(&local_waves_exact);
            assert!(matches!(
                emit_program(&c, &local_waves_exact, &p, &st, &io, &res),
                Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what)
            ));
            assert!(ir::without_early_outs(&p).is_none());
            assert!(ir::without_skips(&p, false).is_none());
            assert!(ir::without_skips(&p, true).is_none());
            assert!(lower::wave_local(&p, &st).is_ok());
            assert_eq!(
                lower::with_local_waves(|| emit_program(&c, &local_waves_exact, &p, &st, &io, &res)).unwrap().1,
                Some(32)
            );
        }
        {
            let (p, st, io, res) = prepare(&local_waves_approx);
            assert!(matches!(
                emit_program(&c, &local_waves_approx, &p, &st, &io, &res),
                Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what)
            ));
            assert!(ir::without_early_outs(&p).is_none());
            assert!(ir::without_skips(&p, false).is_none());
            assert!(ir::without_skips(&p, true).is_none());
            assert!(lower::wave_local(&p, &st).is_err());
            let (approx, wave) =
                lower::with_local_waves(|| emit_program(&c, &local_waves_approx, &p, &st, &io, &res))
                    .unwrap();
            assert_eq!(wave, Some(32));
            // The direct approximate half-wave lowering keeps unmodified dev/fps bytes, while
            // `emit()` promotes this LDS-free shader to exact `LanePairs` before accepting an
            // approximate half-wave form.
            assert_eq!(approx.dxil.len(), 1808, "local_waves_approx direct w32 length mismatch");
            assert_eq!(
                blake3::hash(&approx.dxil).to_hex().as_str(),
                "373083b6baa97b485ae61a3e496e88850f41a0403dc97e16a7fec60168d1b4bf",
                "local_waves_approx direct w32 bytes changed"
            );
            let (paired, pair_wave) = lane_pairs(&c, &local_waves_approx, &p).unwrap();
            assert_eq!(pair_wave, Some(32));
            let emitted = emit(&c, &local_waves_approx, &p, &st, &io, &res).unwrap();
            assert_eq!(emitted.wave64_form, Wave64Form::LanePairs);
            assert!(!emitted.wave64_rule_fell_through);
            assert_eq!(emitted.dxil, paired.dxil);
            validate_dxil_container(&emitted.dxil);
        }
        {
            let (p, st, io, res) = prepare(&local_waves_any);
            assert!(matches!(
                emit_program(&c, &local_waves_any, &p, &st, &io, &res),
                Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what)
            ));
            assert!(ir::without_early_outs(&p).is_none());
            assert!(ir::without_skips(&p, false).is_none());
            assert!(ir::without_skips(&p, true).is_none());
            assert!(lower::with_local_waves(|| emit_program(&c, &local_waves_any, &p, &st, &io, &res)).is_err());
            let (approx, wave) =
                lower::with_local_waves_any(|| emit_program(&c, &local_waves_any, &p, &st, &io, &res))
                    .unwrap();
            assert_eq!(wave, Some(32));
            // Same as `local_waves_approx`: direct approximate lowering keeps unmodified dev/fps
            // bytes, while `emit()` promotes this LDS-free shader to exact `LanePairs`.
            assert_eq!(approx.dxil.len(), 1668, "local_waves_any direct w32 length mismatch");
            assert_eq!(
                blake3::hash(&approx.dxil).to_hex().as_str(),
                "be49b08547b49010bf7baef6f9072d0ca33cc1486d6b7c0db0d9ec507bd588ef",
                "local_waves_any direct w32 bytes changed"
            );
            let (paired, pair_wave) = lane_pairs(&c, &local_waves_any, &p).unwrap();
            assert_eq!(pair_wave, Some(32));
            let emitted = emit(&c, &local_waves_any, &p, &st, &io, &res).unwrap();
            assert_eq!(emitted.wave64_form, Wave64Form::LanePairs);
            assert!(!emitted.wave64_rule_fell_through);
            assert_eq!(emitted.dxil, paired.dxil);
            validate_dxil_container(&emitted.dxil);
        }
        {
            let (p, st, io, res) = prepare(&widen_lds);
            assert_eq!(emit_program(&c, &widen_lds, &p, &st, &io, &res).unwrap().1, Some(64));
            assert!(ir::without_early_outs(&p).is_none());
            assert!(ir::without_skips(&p, false).is_none());
            assert!(ir::without_skips(&p, true).is_none());
            assert_eq!(lower::with_local_waves(|| emit_program(&c, &widen_lds, &p, &st, &io, &res)).unwrap().1, Some(64));
            assert_eq!(lower::with_local_waves_any(|| emit_program(&c, &widen_lds, &p, &st, &io, &res)).unwrap().1, Some(64));
            assert_eq!(widen(&c, &widen_lds, &p, false).unwrap().1, Some(32));
        }
        {
            let (p, st, io, res) = prepare(&widen_mask_elsewhere);
            assert!(matches!(
                emit_program(&c, &widen_mask_elsewhere, &p, &st, &io, &res),
                Err(ShaderError::Unsupported { what, .. }) if what == lower::MASK_ELSEWHERE
            ));
            assert!(ir::without_early_outs(&p).is_none());
            assert!(ir::without_skips(&p, false).is_none());
            assert!(ir::without_skips(&p, true).is_none());
            assert_eq!(widen(&c, &widen_mask_elsewhere, &p, false).unwrap().1, Some(32));
        }

        // Expected (len, blake3) recorded from unmodified dev/fps (824db8a) before factoring
        // the threaded retry ladder, proving non-retry shaders emit identical bytes.
        let expected: &[(&str, &NativeProgram, u32, usize, &str)] = &[
            (
                "plain",
                &plain,
                32,
                1332,
                "b8aee3527d4addd5fdfff25c9f043823bc1c3262550d30c14206d37e8c51548e",
            ),
            (
                "lds_early_out",
                &lds_early_out,
                32,
                1460,
                "3b7208297386e8c440f3be946cad52350c0f8b62da84f1860ae876fdc9cfa62d",
            ),
            (
                "readlane_early_out",
                &readlane_early_out,
                32,
                1668,
                "7c8e324d5350d9a9d1b11d7285b5c21f03fa0a2b0e5d6aa90ee618e1e7026daf",
            ),
            (
                "readlane_skip",
                &readlane_skip,
                32,
                1708,
                "732444dedbc3fe18d317cb747b58e130d916eff504d989ce97b9a126bfe7d557",
            ),
            (
                "readlane_direct",
                &readlane_direct,
                32,
                1664,
                "285f85776355f5af116500bfe43df7a481e3f163e45e1b170dcc8e23466a95ac",
            ),
            (
                "readlane_deep_skip",
                &readlane_deep_skip,
                32,
                1720,
                "0a4b2c9972442a9f6aaeb17cdae7a0db3214083cc30a15211a692b36797a1ae1",
            ),
            (
                "local_waves_exact",
                &local_waves_exact,
                32,
                1828,
                "3a456b66b4722d12af42de09c66b2cfd91c965e529fc90f7a6bdbaa928c25364",
            ),
            (
                "widen_lds",
                &widen_lds,
                32,
                1824,
                "1beefa19869ad06f466f8da3d557cafac7ec37ea6982bbdeedd3455bbce88e48",
            ),
            (
                "widen_mask_elsewhere",
                &widen_mask_elsewhere,
                32,
                2024,
                "f9ff556d9582c1c981085a08ceeb6817c64ee70a4a9d6f2c29e3339009da3ceb",
            ),
            (
                "plain",
                &plain,
                64,
                1332,
                "b8aee3527d4addd5fdfff25c9f043823bc1c3262550d30c14206d37e8c51548e",
            ),
            (
                "lds_early_out",
                &lds_early_out,
                64,
                1384,
                "b1fdb4b443ba1b8da5e0b1baadbde5f9d01ac4b09b4bae10f2a0866daa7634c5",
            ),
            (
                "readlane_early_out",
                &readlane_early_out,
                64,
                1628,
                "d1f3f2b5cbc6df56581882591c4fcb030888cefb12c5f40d57f8a42e73d629bc",
            ),
            (
                "readlane_skip",
                &readlane_skip,
                64,
                1664,
                "2b601259f42cb69bc5b667218cc05c399e912ec86197b2af9e59ea6ad3bd162c",
            ),
            (
                "readlane_direct",
                &readlane_direct,
                64,
                1612,
                "2f600d310ff7e47678aac2032d7193a6e12a9eef91ae0ea5c25b60fdfa3d02af",
            ),
            (
                "readlane_deep_skip",
                &readlane_deep_skip,
                64,
                1676,
                "ad22faef841c73a63559f09f3f493c27086b28a7c960c68ba7e75234365579fb",
            ),
            (
                "local_waves_exact",
                &local_waves_exact,
                64,
                1748,
                "91b276a7a8556bf096870ebfa2dfd6cb46fd823a021fa152e03c6e3ecc933049",
            ),
            (
                "local_waves_approx",
                &local_waves_approx,
                64,
                1732,
                "736e007e3380fb2e5ddf450edb1463f5d907fa692a7b369be17ed400a3c4cb79",
            ),
            (
                "local_waves_any",
                &local_waves_any,
                64,
                1628,
                "d1f3f2b5cbc6df56581882591c4fcb030888cefb12c5f40d57f8a42e73d629bc",
            ),
            (
                "widen_lds",
                &widen_lds,
                64,
                1384,
                "b1fdb4b443ba1b8da5e0b1baadbde5f9d01ac4b09b4bae10f2a0866daa7634c5",
            ),
        ];

        for &(name, native, host_wave, want_len, want_hash) in expected {
            set_host_max_wave(host_wave);
            let (p, st, io, res) = prepare(native);
            assert!(
                threading::constant_edges(&p, &st).is_empty(),
                "{name}: non-retry case must have no constant threading edges"
            );
            let shader = emit(&c, native, &p, &st, &io, &res).expect("non-retry emit");
            assert_eq!(shader.dxil.len(), want_len, "{name} w{host_wave} length mismatch");
            assert_eq!(
                blake3::hash(&shader.dxil).to_hex().as_str(),
                want_hash,
                "{name} w{host_wave} bytes changed"
            );
            validate_dxil_container(&shader.dxil);
        }
    }
}
