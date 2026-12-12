//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, through NVIDIA Streamline
//! ([`crate::streamline`]), or AMD's FSR frame generation
//! ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one, two or three: 2x to 4x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to three, FSR one); off until
//! asked. Unless one is named, DLSS generates where Streamline is loaded
//! and offers it, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! The two differ in who shows the frames. With DLSS, Streamline does: the
//! swap chain is its proxy, a frame's camera and inputs are given to it
//! ([`streamline_frame`]) and the title's present, made as it always is,
//! becomes the generated frames and the title's own, each shown at its time
//! by Streamline's pacing. With FSR the layer does: the context is made and
//! driven through AMD's runtime ([`crate::ffx`]), it writes into pictures of
//! ours, and a thread of ours shows them (below). Both need the same three
//! things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! With FSR, at a present the frames between the last picture and this one
//! are generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - FSR on: the presenting side ([`Presenting`]) is made there and the
//!   pacer started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the context is
//!   made at the first frame with inputs;
//! - FSR off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the context, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - DLSS on, off, or from one count to another: Streamline is given the
//!   new options ([`crate::streamline::dlssg`]); it keeps its resources
//!   while off;
//! - from one generator to the other: the one before goes off first, then
//!   the other comes on as above; the generation starts anew.
//!
//! FSR given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why. A context AMD's runtime refuses to make is not
//! asked of it again for the same picture, render size and flags; FSR
//! steps aside meanwhile, and DLSS does not take over.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::host::{Host, HostList, transition};
use crate::object::This;

/// The most frames generated to one of the title's (a 4x rate).
const MOST_GENERATED: u32 = 3;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through Streamline ([`crate::streamline`]), which also
    /// shows the frames.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
}

impl Generator {
    const BOTH: [Generator; 2] = [Generator::Dlss, Generator::Fsr];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 0 the
/// default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; 2] = [OnceLock::new(), OnceLock::new()];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 2] = [OnceLock::new(), OnceLock::new()];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    OFFERED[generator.index()]
        .get()
        .cloned()
        .unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))
        .map(|most| most_now(generator, most))
}

/// The most frames DLSS generates to one of the title's, the most
/// Streamline has said with its frame generation on (0: not said yet).
/// [`prepare`] asks before the swap chain is made, when Streamline may not
/// know. It only rises ([`note_dlss_most`]): Streamline says 1 for a
/// present now and then (a reset, a resize), and taken as said that cut a
/// 4x session to 2x for the rest of the run.
static DLSS_MOST: AtomicU32 = AtomicU32::new(0);

/// Streamline said DLSS generates at most `most` frames to one of the
/// title's: kept when it is more than any said before.
fn note_dlss_most(most: u32) {
    DLSS_MOST.fetch_max(most, Relaxed);
}

/// `offered`, what [`prepare`] found for `generator`, or for DLSS what
/// Streamline has said since ([`most_for`]).
fn most_now(generator: Generator, offered: u32) -> u32 {
    most_for(generator, offered, DLSS_MOST.load(Relaxed))
}

/// The most frames `generator` generates to one of the title's: `offered`
/// (what [`prepare`] found), and for DLSS the most Streamline has `said`
/// since (0: nothing) when that is more. For DLSS never under `offered`
/// and never over [`MOST_GENERATED`]; any other generator's is `offered`.
fn most_for(generator: Generator, offered: u32, said: u32) -> u32 {
    match generator {
        Generator::Dlss => offered.max(said).min(MOST_GENERATED),
        _ => offered,
    }
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, no Streamline, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    ASKED.store(count.min(MOST_GENERATED), Relaxed);
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR; `None`: the default, DLSS where it
/// can generate, else FSR), from any thread at any time; taken at the
/// title's next present.
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=2)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return format!("Not there: {why}."),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return "Needs the layer's upscaler (DLSS or FSR) on.".to_owned();
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        format!("{}: taken at the title's next present.", generator.name())
    } else {
        match generator {
            Generator::Dlss => format!("DLSS generates {count} to each frame ({}x); Streamline shows and paces them.", count + 1),
            Generator::Fsr => format!("FSR generates {count} to each frame ({}x), by {}.", count + 1, fsr_version()),
        }
    };
    if asked > most {
        said.push_str(&format!(" Its most is {}x.", most + 1));
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) => (generator, asked().min(most_now(generator, *most))),
        _ => (generator, 0),
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::BOTH.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

/// Frames Streamline showed for the title's last present, as its state
/// said (`numFramesActuallyPresented`; 0 before it said).
static DLSS_SHOWN_EACH: AtomicU32 = AtomicU32::new(0);

/// Whether the title's last frame was presented as it is, the generator
/// that runs stepping aside for it (a menu, a frame with no camera, one
/// read back at once, a failure): none of its frames generated.
static ASIDE: AtomicBool = AtomicBool::new(false);

/// The title's frame is presented as it is: what was shown with frames
/// generated is no longer so. ([`RUNNING`] stays: the generator is on and
/// takes the next frame with inputs.)
fn stepped_aside() {
    ASIDE.store(true, Relaxed);
    DLSS_SHOWN_EACH.store(0, Relaxed);
}

/// The title's frame was given frames generated to it.
fn generating() {
    ASIDE.store(false, Relaxed);
}

/// For the performance overlay: the generator and the multiple shown
/// (DLSS's as Streamline counted it, FSR's as it generates), where it
/// generated to the title's last frame; none while off or stepping aside.
pub(crate) fn overlay_generation() -> Option<(Generator, u32)> {
    if ASIDE.load(Relaxed) {
        return None;
    }
    let generator = running()?;
    let multiple = match generator {
        Generator::Dlss => DLSS_SHOWN_EACH.load(Relaxed),
        Generator::Fsr => generated_each() + 1,
    };
    (multiple > 1).then_some((generator, multiple))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: Streamline, set up when the host device was made, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::BOTH {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
            })
            .clone();
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames DLSS generates to one of the title's, or why it is not
/// there: Streamline with its frame generation, which it loads only on a
/// card and driver that support it.
fn available_dlss() -> Result<u32, String> {
    if !crate::streamline::active() {
        return Err(crate::streamline::status().unwrap_or_else(|| "Streamline is not set up".to_owned()));
    }
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    // One until Streamline says more on the present thread ([`DLSS_MOST`]);
    // calling `slDLSSGGetState` here (off the present thread, before the swap
    // chain exists) triggers Streamline's thread-sync warning.
    Ok(1)
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
}

/// Ring depth for copied depth and motion vector textures so a pipelined
/// frame's upscaler dispatch never overwrites the previous frame's inputs
/// while they are still in flight before `Present`.
const INPUT_COPIES_RING: usize = 3;

struct InputCopiesRing {
    slots: [Arc<InputCopies>; INPUT_COPIES_RING],
    next: usize,
    made_for: [CopyKey; 2],
}

static COPIES: Mutex<Option<InputCopiesRing>> = Mutex::new(None);

/// Env-gated (default off) diagnostic logging for DLSS-G dropout play-tests
/// (`LARP_DLSSFG_DIAG=1`).
pub(crate) fn diag_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("LARP_DLSSFG_DIAG")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

/// Inputs by the title list their dispatch was recorded into, until that
/// list is submitted; and whether there are any.
static PENDING: Mutex<Vec<(usize, Inputs)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The inputs of the dispatch last submitted, until a present takes them.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: AtomicU64 = AtomicU64::new(0);
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, CopyKey) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, copy_key(&desc))
}

/// What a copy made like a texture of `desc` must share with it for a
/// whole-resource copy: size, format, slices, levels and samples.
type CopyKey = (u64, u32, i32, u16, u16, u32, u32);

fn copy_key(desc: &D3D12_RESOURCE_DESC) -> CopyKey {
    (
        desc.Width,
        desc.Height,
        desc.Format.0,
        desc.DepthOrArraySize,
        desc.MipLevels,
        desc.SampleDesc.Count,
        desc.SampleDesc.Quality,
    )
}

/// A texture of ours like `desc`, in `state`.
fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t)),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Our copies for a depth and a motion vector texture of the title: the next
/// slot in the ring if its shape fits, else a fresh [`INPUT_COPIES_RING`]-slot
/// ring.
fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    let shape = [depth_key, vectors_key];
    let mut slot = held(&COPIES);
    if let Some(ring) = slot.as_ref().filter(|r| r.made_for == shape) {
        // The slot moves on only when the copy is recorded
        // ([`advance_input_copies`]): a dispatch skipped for a retry keeps it.
        return Some(ring.slots[ring.next].clone());
    }
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let make_pair = || {
        Some(Arc::new(InputCopies {
            depth: texture(&like(depth_desc), INPUT_REST)?,
            vectors: texture(&like(vectors_desc), INPUT_REST)?,
        }))
    };
    let slots = [make_pair()?, make_pair()?, make_pair()?];
    let first = slots[0].clone();
    COPIES_MADE.fetch_add(INPUT_COPIES_RING as u64, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        ring = INPUT_COPIES_RING,
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    *slot = Some(InputCopiesRing { slots, next: 0, made_for: shape });
    Some(first)
}

/// The next ring slot index after `next`.
const fn next_copies_slot(next: usize) -> usize {
    (next + 1) % INPUT_COPIES_RING
}

/// The copy into the slot [`input_copies`] gave is recorded: the next frame
/// takes the next slot.
fn advance_input_copies() {
    if let Some(ring) = held(&COPIES).as_mut() {
        ring.next = next_copies_slot(ring.next);
    }
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    if generated_each() == 0 {
        return;
    }
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        if diag_enabled() {
            tracing::info!("DLSS-FG diag: dispatched skipped (missing host depth or motion vectors)");
        }
        return;
    };
    let Some(copies) = input_copies(depth, vectors) else {
        if diag_enabled() {
            tracing::info!("DLSS-FG diag: dispatched skipped (input_copies allocation failed)");
        }
        return;
    };
    const COPY_SOURCE: u32 = 0x800;
    if crate::list::resource_use_needs_direct(list, d.depth, COPY_SOURCE)
        || crate::list::resource_use_needs_direct(list, d.vectors, COPY_SOURCE)
    {
        if diag_enabled() {
            tracing::info!("DLSS-FG diag: dispatched skipped (resource_use_needs_direct)");
        }
        list.request_direct_retry();
        return;
    }
    crate::list::uses(list, d.depth, COPY_SOURCE);
    crate::list::uses(list, d.vectors, COPY_SOURCE);
    if list.has_needs_direct_retry() {
        if diag_enabled() {
            tracing::info!("DLSS-FG diag: dispatched skipped (has_needs_direct_retry)");
        }
        return;
    }
    advance_input_copies();
    list.flush_barriers();
    list.mark_recorded();
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, depth);
        list.list.CopyResource(&copies.vectors, vectors);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
    };
    let key = title_list as usize;
    let mut pending = held(&PENDING);
    // A list recorded again without having been submitted, and lists the
    // title threw away.
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
    PENDING_ANY.store(true, Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            let (_, mut inputs) = pending.remove(i);
            let mut submitted = held(&SUBMITTED);
            // A dispatch no present took: its reset still counts.
            if let Some(earlier) = submitted.as_ref() {
                if diag_enabled() {
                    tracing::info!(
                        earlier_reset = earlier.reset,
                        new_reset = inputs.reset,
                        "DLSS-FG diag: submitted dispatch overwrote an unpresented dispatch"
                    );
                }
                inputs.reset |= earlier.reset;
            }
            *submitted = Some(inputs);
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
/// Whether the camera's planes `near` and `far` and its field of view `fov`
/// (radians) are the dispatch's (`planes` in either order, `dispatch_fov`).
fn projection_matches(near: f64, far: f64, fov: f64, planes: [f32; 2], dispatch_fov: f32) -> bool {
    // Infinite or no numbers: an infinite plane is within any tolerance of
    // itself scaled (inf <= inf), so it would match every camera.
    if !(planes.iter().all(|p| p.is_finite()) && dispatch_fov.is_finite()) {
        return false;
    }
    let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
    let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
    close(near, least) && close(far, most) && close(fov, f64::from(dispatch_fov))
}

#[derive(Clone, Copy)]
struct View {
    /// Camera space to the world, and back.
    to_world: M4,
    from_world: M4,
    /// Camera space to clip space without jitter, and back.
    to_clip: M4,
    from_clip: M4,
    near: f32,
    far: f32,
    /// Radians.
    fov: f32,
    aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        if !projection_matches(near, far, fov, inputs.planes, inputs.fov) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if inputs.depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<CopyKey>,
}

/// What FSR's context is made for: one is made again when any of it
/// changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]).
    flags: u32,
}

/// FSR's context, AMD's runtime's, and what it was made for.
struct Feature {
    context: crate::fsrfg::Context,
    made_for: Made,
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    lists: Vec<OwnList>,
    pictures: Option<Arc<Pictures>>,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures still to show of the title's last frame, with their times.
    waiting: VecDeque<(Instant, Shown)>,
    /// The title's last present, and the time between its presents.
    last: Option<Instant>,
    interval: Duration,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();

impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            lists: Vec::new(),
            pictures: None,
            feature: None,
            refused: None,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            last: None,
            interval: Duration::from_micros(33_333),
            earlier: None,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
        })
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run.
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        self.retiring.retain(|(value, _)| *value > finished);
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished; `record` records into
        // an open list; the list is closed before it runs.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()?;
                host.run_own(&own.list, &self.fence, self.sent + 1)
            })()
        };
        match ran {
            Ok(()) => {
                self.sent += 1;
                own.sent = self.sent;
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "frame generation: a list of ours did not run");
                false
            }
        }
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Shows one of our pictures: put into the swap chain's buffer on a
    /// list of ours, with the planes over it, then presented.
    fn show(&mut self, host: &Host, shown: Shown) {
        let Some(pictures) = self.pictures.clone() else { return };
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size;
        // The layer's panel over the picture, if one shows: its buffer;
        // and the performance overlay's buffers, over every picture shown.
        let mut panel = None;
        let mut hud = None;
        let ran = self.run(host, |list| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                if !whole || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                    }
                    for (plane, viewed) in &pictures.over {
                        crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                    }
                }
                if crate::overlay::hud::on() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    hud = crate::overlay::hud::pass::record(host, list, &back, format, size[0], size[1]);
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
        });
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            self.retire(Box::new(panel));
        }
        if let Some(hud) = hud {
            self.retire(Box::new(hud));
        }
        if ran {
            self.present();
        }
    }

    fn present(&self) {
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        // Our swap chain, whose current buffer a list on the queue writes; as
        // the gate allows (a test while occluded, none once the window is
        // gone or the device lost).
        // Only real presents are counted; a skipped one or an occluded test
        // (which backs off itself) is not.
        if crate::host::present_now(&self.swap_chain) {
            PRESENTED.fetch_add(1, Relaxed);
        }
    }

    /// The title's next frame is here: of what still waits, the generated
    /// pictures are let go and the title's own picture is shown now.
    fn catch_up(&mut self, host: &Host) {
        let waiting = std::mem::take(&mut self.waiting);
        for (_, shown) in waiting {
            match shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    self.show(host, Shown::Kept);
                }
            }
        }
    }

    /// Waits until every list of ours has run (bounded: a removed device
    /// never signals), on an event the fence sets rather than by polling.
    fn wait(&self) {
        wait_fence(&self.fence, self.sent, Duration::from_secs(2));
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(p) =
            self.pictures.as_ref().filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for)
        {
            return Some(p.clone());
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures.replace(made.clone()) {
            self.retire(Box::new(old));
        }
        Some(made)
    }
}

/// Makes FSR's context for `made`.
fn make_feature(made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let context = crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags);
    memory("right after the frame generation feature is made");
    let context = match context {
        Ok(context) => context,
        Err(why) => {
            tracing::error!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                "FSR frame generation: {why}; the title's frames are presented as they are"
            );
            return None;
        }
    };
    FEATURES.fetch_add(1, Relaxed);
    *held(&FSR_RUNS) = Some(context.provider.clone());
    tracing::info!(
        picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
        render = format_args!("{}x{}", render[0], render[1]),
        flags = format_args!("{:#x}", made.flags),
        version = %context.provider,
        card_memory_mb = context.memory / (1 << 20),
        "FSR frame generation: context made"
    );
    Some(Feature { context, made_for: made })
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    held(&PENDING).clear();
    PENDING_ANY.store(false, Relaxed);
    *held(&SUBMITTED) = None;
    *held(&COPIES) = None;
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        if let Some(mut p) = presenting.take() {
            // The last frame's own picture before the caller presents this
            // one; then nothing of ours runs when all of it is released.
            p.catch_up(host);
            p.wait();
        }
        forget_inputs();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let Some(made) = Presenting::new(host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("larp-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    let target = wanted();
    // DLSS: Streamline generates, presents and paces.
    if target.0 == Generator::Dlss {
        {
            // The layer's own generation (FSR's) goes off first.
            let mut presenting = held(&PRESENTING);
            if presenting.is_some() {
                switch(&mut presenting, host, swap_chain, (window, format), (Generator::Fsr, 0));
            }
        }
        return streamline_frame(host, swap_chain, shown, over, size, window, format, plain, target.1);
    }
    // FSR, shown by the layer; Streamline's goes off first.
    if SL_EACH.load(Relaxed) != 0 {
        streamline_off();
    }
    if target.1 == 0 && generated_each() == 0 {
        // Off, and nothing of ours is left.
        return false;
    }
    let mut presenting = held(&PRESENTING);
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    let Some(p) = presenting.as_mut() else { return false };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
    }
    // What still waits is shown in the window as it was when it was made.
    p.catch_up(host);
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        // Half the last step and half the one before: one long frame does
        // not double the next frame's steps.
        let step = p.step.clamp(Duration::from_millis(4), Duration::from_millis(100));
        p.interval = (p.interval + step) / 2;
    }
    let inputs = held(&SUBMITTED).take();
    // Why this frame is presented as it is, if it is.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        stepped_aside();
        p.anew = true;
        p.earlier = None;
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        picture,
        render: inputs.render,
        flags: crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format),
    };
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let Some(pictures) = p.pictures_for(size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    let reset = p.anew || inputs.reset || p.earlier.is_none();
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted);
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    let ran = p.run(host, |list| {
        if feature.is_none() {
            made = Some(make_feature(wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            if let Some(feature) = &feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                let [right, up, forward, position] = view.axes();
                let frame = crate::fsrfg::Frame {
                    swap_chain,
                    depth: &inputs.copies.depth,
                    vectors: &inputs.copies.vectors,
                    picture: &pictures.kept,
                    output: &pictures.generated[0],
                    size,
                    format,
                    render: inputs.render,
                    jitter: inputs.jitter,
                    vectors_scale: inputs.vectors_scale,
                    planes: inputs.planes,
                    fov: inputs.fov,
                    frame_ms,
                    reset,
                    position,
                    up,
                    right,
                    forward,
                };
                failure = feature.context.generate(list, &frame).err();
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
    });
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone())));
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !ran {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(generator, format_args!("a list of ours did not run"));
        return aside(p, failed);
    }
    if feature.is_none() || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if p.failures >= FAILURES_TO_GIVE_UP {
                give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
            }
        }
        // The title's picture is in ours: shown from there, once.
        stepped_aside();
        p.anew = true;
        p.earlier = None;
        p.show(host, Shown::Kept);
        return true;
    }
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    generating();
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    // The first generated frame now; the others and the title's own at
    // even steps of its frame time.
    p.show(host, Shown::Generated(0));
    let step = p.interval / (each + 1);
    for k in 1..each {
        p.waiting.push_back((now + step * k, Shown::Generated(k as usize)));
    }
    p.waiting.push_back((now + step * each, Shown::Kept));
    drop(presenting);
    WAITING.notify_one();
    true
}

/// DLSS, through Streamline: the frames generated to each of the title's
/// as last given to it (0: off); the camera of the last frame given to
/// DLSS-G; our lists (and the HUD-less picture) for the tags, which are not
/// shown by us and start no pacer; whether DLSS-G was enabled for the present
/// currently in flight (checked in [`after_present`]); whether tags are
/// currently held by Streamline (cleared to null on off/resize); and the
/// watchdog + periodic rate tracker.
static SL_EACH: AtomicU32 = AtomicU32::new(0);
static SL_EARLIER: Mutex<Option<View>> = Mutex::new(None);
static SL_SIDE: Mutex<Option<Presenting>> = Mutex::new(None);
static SL_PRESENT_ON: AtomicBool = AtomicBool::new(false);
static SL_PRESENT_HUDLESS: AtomicBool = AtomicBool::new(false);
static SL_TAGGED: AtomicBool = AtomicBool::new(false);
static SL_WATCHDOG: Mutex<DlssgWatchdog> = Mutex::new(DlssgWatchdog::new());
static SL_LAST_OFF_REASON: Mutex<Option<&'static str>> = Mutex::new(None);

/// Number of HUD-less textures in the ring for `eValidUntilPresent`: matches
/// Streamline's triple-buffered swap chain so frame N+1 never overwrites
/// frame N's HUD-less colour while DLSS-G reads it, avoiding Streamline's
/// volatile clone allocation and redundant full-frame copy.
const SL_HUDLESS_RING: usize = 3;

struct SlHudlessRing {
    textures: [ID3D12Resource; SL_HUDLESS_RING],
    next: usize,
    window: [u32; 2],
    format: i32,
    stretch: bool,
}

/// Clears Streamline's tagged resources once when leaving an active frame
/// sequence (menus, loading, resize, off, or watchdog re-arm).
fn clear_streamline_tags() {
    if SL_TAGGED.swap(false, Relaxed) {
        let frame = crate::reflex::presenting_frame();
        if frame != 0 {
            crate::streamline::clear_tags(frame);
        }
    }
}

/// Logs why DLSS-G is off for the present when the reason changes (or when
/// leaving an active generating stretch), without per-frame spam.
fn note_off_reason(reason: &'static str) {
    let mut last = held(&SL_LAST_OFF_REASON);
    if *last != Some(reason) {
        *last = Some(reason);
        tracing::info!(
            reason,
            reflex_mode = crate::reflex::active_mode_name(),
            "DLSS frame generation: off for present"
        );
    }
}

/// Streamline's frame generation off, its resources kept.
fn streamline_off() {
    clear_streamline_tags();
    crate::streamline::dlssg(false, 1);
    crate::reflex::set_dlssg_active(false);
    SL_EACH.store(0, Relaxed);
    SL_PRESENT_ON.store(false, Relaxed);
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    DLSS_SHOWN_EACH.store(0, Relaxed);
    forget_inputs();
    *held(&SL_EARLIER) = None;
    *held(&SL_WATCHDOG) = DlssgWatchdog::new();
    held(&SL_PRESENT_CLOCK).clear();
    *held(&SL_LAST_OFF_REASON) = None;
    tracing::info!("DLSS frame generation: off; the title's frames are presented as they are");
}

/// The HUD-less picture ring for Streamline: [`SL_HUDLESS_RING`] textures of
/// the window's size and format in [`PICTURE_REST`] between uses, made again
/// when size, format or stretch flag changes.
fn sl_hudless(side: &mut Presenting, window: [u32; 2], format: DXGI_FORMAT, stretch: bool) -> Option<ID3D12Resource> {
    static RING: Mutex<Option<SlHudlessRing>> = Mutex::new(None);
    let mut slot = held(&RING);
    if let Some(ring) = slot.as_mut()
        && ring.window == window
        && ring.format == format.0
        && ring.stretch == stretch
    {
        let idx = ring.next;
        ring.next = (ring.next + 1) % SL_HUDLESS_RING;
        return Some(ring.textures[idx].clone());
    }
    let flags = if stretch {
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
    } else {
        D3D12_RESOURCE_FLAG_NONE
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(window[0]),
        Height: window[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let textures = [
        texture(&desc, PICTURE_REST)?,
        texture(&desc, PICTURE_REST)?,
        texture(&desc, PICTURE_REST)?,
    ];
    let first = textures[0].clone();
    let new_ring = SlHudlessRing { textures, next: 1 % SL_HUDLESS_RING, window, format: format.0, stretch };
    if let Some(old) = slot.replace(new_ring) {
        side.retire(Box::new(old));
    }
    Some(first)
}

/// The title presents a frame with DLSS chosen, `count` frames to be
/// generated to each (0: off): its camera and inputs are given to Streamline
/// for the present the caller then makes as it always does (false: the
/// caller presents), which Streamline turns into the generated frames and
/// this one, each shown at its time. A frame without inputs (a menu, the
/// loading screen, one read back at once) has DLSS-G off for its present.
#[allow(clippy::too_many_arguments)]
fn streamline_frame(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    _over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    count: u32,
) -> bool {
    let _zone = larp_tracy::zone!("frame generation: Streamline's inputs");
    if count != SL_EACH.load(Relaxed) {
        if count == 0 {
            streamline_off();
            return false;
        }
        SL_EACH.store(count, Relaxed);
        GENERATED_EACH.store(count, Relaxed);
        RUNNING.store(Generator::Dlss.index() as u32 + 1, Relaxed);
        crate::reflex::set_dlssg_active(true);
        tracing::info!(
            generated_each = count,
            reflex_mode = crate::reflex::active_mode_name(),
            reflex_low_latency = ?crate::reflex::low_latency_available(),
            "DLSS frame generation: on, {count} generated to each frame of the title ({}x); Streamline presents \
             and paces",
            count + 1
        );
    }
    if count == 0 {
        SL_PRESENT_ON.store(false, Relaxed);
        return false;
    }
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let inputs = held(&SUBMITTED).take();
    let frame = crate::reflex::presenting_frame();
    let mut earlier = held(&SL_EARLIER);
    let off = |earlier: &mut Option<View>,
               counter: Option<&AtomicU64>,
               retain_when_off: bool,
               reset_watchdog: bool,
               reason: &'static str| {
        if let Some(c) = counter {
            c.fetch_add(1, Relaxed);
        }
        SL_PRESENT_ON.store(false, Relaxed);
        stepped_aside();
        *earlier = None;
        if reset_watchdog {
            held(&SL_WATCHDOG).note_off();
        }
        clear_streamline_tags();
        if retain_when_off {
            crate::streamline::dlssg(false, count);
        } else {
            crate::streamline::dlssg_release(count);
        }
        note_off_reason(reason);
        false
    };
    static NO_INPUTS_STREAK: AtomicU64 = AtomicU64::new(0);
    if let Some(plan) = held(&SL_WATCHDOG).take_rearm_plan() {
        crate::reflex::refresh_streamline_mode();
        let reason = if plan.hard_reset {
            "watchdog_rearm_hard (releasing DLSS-G resources before re-enabling with reset)"
        } else {
            "watchdog_rearm (clean off frame before re-enabling with reset)"
        };
        return off(&mut earlier, None, !plan.hard_reset, false, reason);
    }
    if plain {
        return off(&mut earlier, Some(&STEPPED_ASIDE), true, true, "plain_readback");
    }
    let Some(inputs) = inputs else {
        let streak = NO_INPUTS_STREAK.fetch_add(1, Relaxed) + 1;
        if diag_enabled() && streak == 1 {
            tracing::info!(
                frame,
                reflex_ticked = crate::reflex::presenting_ticked(),
                "DLSS-FG diag: no_inputs streak started"
            );
        }
        return off(&mut earlier, Some(&NO_INPUTS), true, true, "no_inputs (menu/loading)");
    };
    let prev_no_inputs = NO_INPUTS_STREAK.swap(0, Relaxed);
    if diag_enabled() && prev_no_inputs > 0 {
        tracing::info!(
            frames = prev_no_inputs,
            frame,
            reflex_ticked = crate::reflex::presenting_ticked(),
            "DLSS-FG diag: inputs resumed after no_inputs streak"
        );
    }
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        return off(&mut earlier, Some(&NO_CAMERA), true, true, "no_camera");
    };
    if frame == 0 {
        // No Reflex marker carries this present: its constants would
        // match none.
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("DLSS frame generation: a present without a Reflex frame; such frames are not generated to (said once)");
        }
        return off(&mut earlier, Some(&FAILED[Generator::Dlss.index()]), true, true, "no_reflex_frame");
    }
    // Ensure Reflex stays on while DLSS-G is active (NVIDIA requires it).
    crate::reflex::set_dlssg_active(true);
    let reset = inputs.reset || earlier.is_none();
    let before = earlier.unwrap_or(view);
    let [right, up, forward, position] = view.axes();
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let mut constants = crate::streamline::Constants::default();
    constants.view_to_clip = single(&view.to_clip);
    constants.clip_to_view = single(&view.from_clip);
    constants.clip_to_prev_clip = single(&view.clip_to_clip_of(&before));
    constants.prev_clip_to_clip = single(&before.clip_to_clip_of(&view));
    constants.jitter = inputs.jitter;
    // Streamline wants the vectors normalised (a screen's width is 1): the
    // upscaler's scale (to pixels of the vectors' texture) over that size,
    // as Darner gives it.
    constants.mvec_scale = [
        scale(inputs.vectors_scale[0]) / inputs.vectors_size[0].max(1) as f32,
        scale(inputs.vectors_scale[1]) / inputs.vectors_size[1].max(1) as f32,
    ];
    constants.position = position;
    constants.up = up;
    constants.right = right;
    constants.forward = forward;
    constants.near = view.near;
    constants.far = view.far;
    constants.fov = view.fov;
    constants.aspect = view.aspect;
    constants.depth_inverted = u8::from(inputs.depth_inverted);
    constants.camera_motion_included = 1;
    constants.motion_vectors_3d = 0;
    constants.reset = u8::from(reset);
    constants.motion_vectors_jittered = u8::from(inputs.vectors_jittered);
    if !crate::streamline::set_constants(frame, &constants) {
        return off(&mut earlier, Some(&FAILED[Generator::Dlss.index()]), true, true, "set_constants_failed");
    }
    let mut side = held(&SL_SIDE);
    if side.is_none() {
        *side = Presenting::new(host, swap_chain, (window, format));
    }
    let Some(p) = side.as_mut() else {
        return off(&mut earlier, Some(&FAILED[Generator::Dlss.index()]), true, true, "no_presenting_side");
    };
    // The HUD-less colour, at the back buffer's size: the title's picture
    // before its interface planes and our panel go over it (a copy where it
    // has the window's size, drawn stretched where not), stored in a 3-slot
    // ring and tagged `eValidUntilPresent` so Streamline reads it directly
    // without allocating volatile 4K clones.
    let stretch = size != window;
    let hudless: Option<ID3D12Resource> = sl_hudless(p, window, format, stretch);
    let mut tagged = false;
    let ran = p.run(host, |list| {
        // SAFETY: an open list of ours; the title's picture read where its
        // layout holds a copy's read or bracketed to where one does; our
        // picture and input copies in their states of rest, left in them.
        unsafe {
            if let Some(kept) = &hudless {
                if stretch {
                    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    crate::planes::record(host, list, kept, window, format, &shown.texture, format, false);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_RENDER_TARGET, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                } else {
                    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(kept, &shown.texture);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_COPY_DEST, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                }
            }
        }
        let extent = |w: u32, h: u32| crate::streamline::Extent { top: 0, left: 0, width: w, height: h };
        tagged = crate::streamline::tag(
            frame,
            list,
            crate::streamline::Tag {
                texture: &inputs.copies.depth,
                state: INPUT_REST.0 as u32,
                lifecycle: crate::streamline::ONLY_VALID_NOW,
                extent: extent(inputs.render[0], inputs.render[1]),
            },
            crate::streamline::Tag {
                texture: &inputs.copies.vectors,
                state: INPUT_REST.0 as u32,
                lifecycle: crate::streamline::ONLY_VALID_NOW,
                extent: extent(inputs.vectors_size[0], inputs.vectors_size[1]),
            },
            hudless.as_ref().map(|kept| crate::streamline::Tag {
                texture: kept,
                state: PICTURE_REST.0 as u32,
                lifecycle: crate::streamline::VALID_UNTIL_PRESENT,
                extent: extent(window[0], window[1]),
            }),
        );
    });
    p.retire(Box::new((hudless.clone(), inputs.copies.clone())));
    if !ran || !tagged {
        return off(&mut earlier, Some(&FAILED[Generator::Dlss.index()]), true, true, "tag_or_copy_list_failed");
    }
    SL_TAGGED.store(true, Relaxed);
    if !crate::streamline::dlssg(true, count) {
        return off(&mut earlier, Some(&FAILED[Generator::Dlss.index()]), true, true, "dlssg_set_options_failed");
    }
    SL_PRESENT_ON.store(true, Relaxed);
    SL_PRESENT_HUDLESS.store(hudless.is_some(), Relaxed);
    *held(&SL_LAST_OFF_REASON) = None;
    generating();
    *earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    false
}

/// Called on the present thread right after `IDXGISwapChain::Present` returns
/// (`crate::host::Host::present`), per NVIDIA DLSS-G guide §13.0: polls
/// `slDLSSGGetState` for the present that just executed, counts actual
/// generated frames, drives the clean next-frame watchdog, and emits clear
/// periodic diagnostics.
/// The frames Streamline generated for one present: its count is of the
/// frames presented since the last ask, which can span many presents after
/// one with generation off, so it is held to the `each` asked for.
const fn generated_this_present(presented: u32, each: u32) -> u32 {
    let generated = presented.saturating_sub(1);
    if generated < each { generated } else { each }
}

pub(crate) fn after_present() {
    let now = Instant::now();
    if !SL_PRESENT_ON.swap(false, Relaxed) {
        held(&SL_PRESENT_CLOCK).record_off(now);
        return;
    }
    let frame_interval_ms = held(&SL_PRESENT_CLOCK).record_on(now);

    let Some(state) = crate::streamline::dlssg_state() else {
        return;
    };
    if diag_enabled() {
        static LAST_SHOWN: AtomicU32 = AtomicU32::new(0);
        let prev = LAST_SHOWN.swap(state.presented, Relaxed);
        let dropped = prev >= 2 && state.presented <= 1;
        let resumed = prev <= 1 && state.presented >= 2;
        if dropped || resumed {
            let (ticked_since_line, fallback_since_line) = crate::reflex::diag_counts();
            tracing::info!(
                event = if dropped { "dropped_to_1" } else { "resumed_generating" },
                prev_presented = prev,
                presented_each = state.presented,
                frame = crate::reflex::presenting_frame(),
                reflex_ticked = crate::reflex::presenting_ticked(),
                interval_ms = format_args!("{frame_interval_ms:.1}"),
                status = format_args!("{:#x}", state.status),
                vram_warn = state.vram_warn,
                reflex_ticked_since_reflex_line = ticked_since_line,
                reflex_fallback_since_reflex_line = fallback_since_line,
                "DLSS-FG diag: interpolation state transition"
            );
        }
    }
    let generated_now = generated_this_present(state.presented, SL_EACH.load(Relaxed));
    // The panel's shown rate (F9) and diagnostics count the frames Streamline
    // actually added to this present.
    crate::overlay::perf::presented_more(u64::from(generated_now));
    GENERATED[Generator::Dlss.index()].fetch_add(u64::from(generated_now), Relaxed);
    DLSS_SHOWN_EACH.store(generated_now + 1, Relaxed);
    // What the menu offers and a count asked for is held to (the most said yet).
    note_dlss_most(state.most_generated);

    static STATUS: AtomicU32 = AtomicU32::new(0);
    if STATUS.swap(state.status, Relaxed) != state.status {
        let reason = crate::streamline::dlssg_status_reason(state.status);
        if state.status == 0 {
            tracing::info!(status = "0x0", reason = %reason, "DLSS frame generation: DLSS-G status recovered");
        } else {
            tracing::warn!(
                status = format_args!("{:#x}", state.status),
                reason = %reason,
                reflex_mode = crate::reflex::active_mode_name(),
                "DLSS frame generation: DLSS-G status changed"
            );
            // If Reflex was not detected at runtime (bit 1), re-push Reflex options.
            if state.status & (1 << 1) != 0 {
                crate::reflex::refresh_streamline_mode();
            }
        }
    }

    let action = held(&SL_WATCHDOG).observe(now, state.status, state.presented, frame_interval_ms, true);
    if let WatchdogAction::Rearm { tries, presents } = action {
        tracing::warn!(
            presents,
            tries,
            status = format_args!("{:#x}", state.status),
            vram_warn = state.vram_warn,
            reflex_mode = crate::reflex::active_mode_name(),
            "DLSS frame generation: showed one frame per present across steady frames; scheduling clean re-arm on next present"
        );
    }

    // Periodic 10 s status line with actual base fps, FG generated fps, shown fps,
    // Reflex mode, and why FG is not generating if presented_each <= 1.
    struct WindowStats {
        since: Instant,
        presents: u64,
        generated: u64,
        over_100ms: u64,
    }
    static WINDOW: Mutex<Option<WindowStats>> = Mutex::new(None);
    let mut win = held(&WINDOW);
    let w = win.get_or_insert_with(|| WindowStats { since: now, presents: 0, generated: 0, over_100ms: 0 });
    w.presents += 1;
    w.generated += u64::from(generated_now);
    if frame_interval_ms > SL_FRAME_TIMER_RESET_MS {
        w.over_100ms += 1;
    }
    let elapsed = now.duration_since(w.since);
    if elapsed >= Duration::from_secs(10) || (w.presents == 1 && elapsed == Duration::ZERO) {
        let secs = elapsed.as_secs_f64();
        let (base_fps, fg_generated_fps, shown_fps) = if secs >= 0.5 {
            let base = w.presents as f64 / secs;
            let gen_fps = w.generated as f64 / secs;
            (base, gen_fps, base + gen_fps)
        } else {
            let base = if frame_interval_ms > 0.0 { 1000.0 / frame_interval_ms } else { 0.0 };
            let gen_fps = base * f64::from(generated_now);
            (base, gen_fps, base + gen_fps)
        };
        let why_not_generating = if state.presented >= 2 {
            "generating".to_owned()
        } else if state.status != 0 {
            format!("status: {}", crate::streamline::dlssg_status_reason(state.status))
        } else if w.over_100ms > 0 && frame_interval_ms > SL_FRAME_TIMER_RESET_MS {
            "frame_over_100ms (Streamline frame timer reset)".to_owned()
        } else if state.vram_warn {
            "eWarnOutOfVRAM (VRAM budget tight)".to_owned()
        } else {
            "pacer_dropped_interp_or_warming_up".to_owned()
        };
        let status_desc = crate::streamline::dlssg_status_reason(state.status);
        tracing::info!(
            status = format_args!("{:#x} ({status_desc})", state.status),
            presented_each = state.presented,
            most_generated = state.most_generated,
            base_fps = format_args!("{base_fps:.1}"),
            fg_generated_fps = format_args!("{fg_generated_fps:.1}"),
            shown_fps = format_args!("{shown_fps:.1}"),
            over_100ms = w.over_100ms,
            vram_warn = state.vram_warn,
            reflex_mode = crate::reflex::active_mode_name(),
            reflex_low_latency = ?crate::reflex::low_latency_available(),
            hudless = SL_PRESENT_HUDLESS.load(Relaxed),
            state_note = %why_not_generating,
            "DLSS frame generation: running"
        );
        if elapsed >= Duration::from_secs(10) {
            w.since = now;
            w.presents = 0;
            w.generated = 0;
            w.over_100ms = 0;
        }
    }
}

/// Streamline resets its internal frame timer when a frame exceeds 100 ms
/// (`dlfgPresent.cpp:1323`), which legitimately drops interpolation on that frame.
const SL_FRAME_TIMER_RESET_MS: f64 = 100.0;
/// Minimum steady presents showing 1 frame before scheduling a clean re-arm.
const SL_STUCK_MIN_PRESENTS: u32 = 120;
/// Initial cooldown before the first re-arm; doubles per consecutive failed
/// re-arm up to [`SL_STUCK_MAX_COOLDOWN`], never giving up permanently.
const SL_STUCK_BASE_COOLDOWN: Duration = Duration::from_secs(6);
const SL_STUCK_MAX_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchdogAction {
    None,
    Rearm { tries: u32, presents: u32 },
    StatusError(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RearmPlan {
    tries: u32,
    hard_reset: bool,
}

#[derive(Default)]
struct PresentClock {
    last: Option<Instant>,
}

impl PresentClock {
    const fn new() -> Self {
        Self { last: None }
    }

    fn record_off(&mut self, now: Instant) {
        self.last = Some(now);
    }

    fn record_on(&mut self, now: Instant) -> f64 {
        self.last.replace(now).map_or(16.6, |prev| now.duration_since(prev).as_secs_f64() * 1000.0)
    }

    fn clear(&mut self) {
        self.last = None;
    }
}

static SL_PRESENT_CLOCK: Mutex<PresentClock> = Mutex::new(PresentClock::new());

/// The soft re-arm (resources kept) is the one a play-test saw recover on its
/// second try, so a hard release (resources dropped and made again, never yet
/// measured on hardware) waits for the third try in a stuck stretch...
const SL_HARD_RELEASE_FROM_TRY: u32 = 3;
/// ...and happens at most this many times while frame generation stays on
/// (switching it off makes a new watchdog).
const SL_HARD_RELEASE_MAX: u32 = 3;

struct DlssgWatchdog {
    stuck_presents: u32,
    stuck_since: Option<Instant>,
    rearms: u32,
    rearm_pending: Option<u32>,
    hard_releases: u32,
}

impl DlssgWatchdog {
    const fn new() -> Self {
        Self { stuck_presents: 0, stuck_since: None, rearms: 0, rearm_pending: None, hard_releases: 0 }
    }

    fn note_off(&mut self) {
        self.stuck_presents = 0;
        self.stuck_since = None;
    }

    fn take_rearm_plan(&mut self) -> Option<RearmPlan> {
        let plan = self.rearm_pending.take().map(|tries| RearmPlan {
            tries,
            hard_reset: tries >= SL_HARD_RELEASE_FROM_TRY && self.hard_releases < SL_HARD_RELEASE_MAX,
        });
        if plan.is_some_and(|p| p.hard_reset) {
            self.hard_releases = self.hard_releases.saturating_add(1);
        }
        plan
    }

    fn cooldown_for(rearms: u32) -> Duration {
        let shift = rearms.min(4);
        let secs = SL_STUCK_BASE_COOLDOWN.as_secs().saturating_mul(1u64 << shift);
        Duration::from_secs(secs.min(SL_STUCK_MAX_COOLDOWN.as_secs()))
    }

    fn observe(&mut self, now: Instant, status: u32, presented: u32, frame_interval_ms: f64, dlssg_on: bool) -> WatchdogAction {
        if !dlssg_on {
            return WatchdogAction::None;
        }
        if status != 0 {
            self.stuck_presents = 0;
            self.stuck_since = None;
            return WatchdogAction::StatusError(status);
        }
        if presented >= 2 {
            self.stuck_presents = 0;
            self.stuck_since = None;
            self.rearms = 0;
            return WatchdogAction::None;
        }
        if frame_interval_ms > SL_FRAME_TIMER_RESET_MS {
            return WatchdogAction::None;
        }
        let since = *self.stuck_since.get_or_insert(now);
        self.stuck_presents = self.stuck_presents.saturating_add(1);
        let cooldown = Self::cooldown_for(self.rearms);
        if self.stuck_presents >= SL_STUCK_MIN_PRESENTS && now.duration_since(since) >= cooldown {
            let presents = self.stuck_presents;
            self.stuck_presents = 0;
            self.stuck_since = None;
            self.rearms = self.rearms.saturating_add(1);
            self.rearm_pending = Some(self.rearms);
            return WatchdogAction::Rearm { tries: self.rearms, presents };
        }
        WatchdogAction::None
    }

    #[cfg(test)]
    fn take_rearm(&mut self) -> bool {
        self.take_rearm_plan().is_some()
    }
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() {
    if crate::streamline::active() && SL_EACH.load(Relaxed) != 0 {
        // Off for the resize (DLSS-G presents on a thread of its own while
        // on); the next frame with inputs turns it on again.
        clear_streamline_tags();
        crate::streamline::dlssg(false, SL_EACH.load(Relaxed));
        SL_PRESENT_ON.store(false, Relaxed);
        *held(&SL_EARLIER) = None;
        held(&SL_WATCHDOG).note_off();
        held(&SL_PRESENT_CLOCK).clear();
        if let Some(p) = held(&SL_SIDE).as_ref() {
            p.wait();
        }
    }
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else { return };
    DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
    p.waiting.clear();
    p.anew = true;
    p.earlier = None;
    p.wait();
}

/// A thread's own auto-reset event for [`wait_fence`], made at its first
/// wait and closed when the thread ends.
struct FenceEvent(Option<windows::Win32::Foundation::HANDLE>);

impl Drop for FenceEvent {
    fn drop(&mut self) {
        if let Some(event) = self.0 {
            // SAFETY: our own handle, closed once.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(event) };
        }
    }
}

thread_local! {
    // SAFETY (of the call): a plain unnamed auto-reset event.
    static FENCE_EVENT: FenceEvent =
        FenceEvent(unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.ok());
}

/// Waits until `fence` reaches `value`, or `timeout` has passed: blocked on
/// an event the fence sets (`SetEventOnCompletion`), never polling. Where
/// no event could be made the thread sleeps a millisecond at a time on its
/// high-resolution timer (`crate::frame::sleep_until`). True if reached (a
/// removed device's fence reads as reached).
fn wait_fence(fence: &ID3D12Fence, value: u64, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    loop {
        // SAFETY: a live fence; a plain query.
        if unsafe { fence.GetCompletedValue() } >= value {
            return true;
        }
        let now = Instant::now();
        if now >= until {
            return false;
        }
        let left = until - now;
        let waited = FENCE_EVENT.with(|e| {
            let event = e.0?;
            // SAFETY: our thread's event; the fence sets it at `value` (an
            // earlier wait's late setting only wakes this loop once more).
            unsafe {
                fence.SetEventOnCompletion(value, event).ok()?;
                let ms = left.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32;
                windows::Win32::System::Threading::WaitForSingleObject(event, ms);
            }
            Some(())
        });
        if waited.is_none() {
            crate::frame::sleep_until((now + Duration::from_millis(1)).min(until));
        }
    }
}

/// How close to a picture's time the pacer stops waiting on its condition
/// (whose time-outs are as coarse as the system's timer) and sleeps on the
/// high-resolution timer instead, without the lock.
const PRECISE_TAIL: Duration = Duration::from_millis(2);

/// What the pacer does next for a picture due `at`, at `now` ([`pacer`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PacerStep {
    /// Its time has come: show it.
    Show,
    /// Wait on the condition (a new picture may come first) for this long.
    Wait(Duration),
    /// Within [`PRECISE_TAIL`]: sleep to its time on the precise timer.
    Precise,
}

fn pacer_step(at: Instant, now: Instant) -> PacerStep {
    if at <= now {
        PacerStep::Show
    } else if at - now > PRECISE_TAIL {
        PacerStep::Wait(at - now - PRECISE_TAIL)
    } else {
        PacerStep::Precise
    }
}

/// The thread that shows the pictures that wait, each at its time.
fn pacer() {
    crate::host::frame_thread();
    let Some(host) = crate::host::host() else { return };
    let mut presenting = held(&PRESENTING);
    loop {
        let due = presenting.as_ref().and_then(|p| p.waiting.front().map(|(at, _)| *at));
        presenting = match due {
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let step = pacer_step(at, Instant::now());
                if let PacerStep::Wait(coarse) = step {
                    WAITING.wait_timeout(presenting, coarse).unwrap_or_else(|e| e.into_inner()).0
                } else if step == PacerStep::Precise {
                    // Not held while sleeping: the title's present may come
                    // (and catch up with this picture) meanwhile; the loop
                    // looks again at what waits once the lock is back.
                    drop(presenting);
                    crate::frame::sleep_until(at);
                    held(&PRESENTING)
                } else {
                    if let Some(p) = presenting.as_mut()
                        && let Some((_, shown)) = p.waiting.pop_front()
                    {
                        let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
                        p.show(host, shown);
                    }
                    presenting
                }
            }
        };
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr] = [Generator::Dlss, Generator::Fsr].map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES.load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Streamline counts the frames presented since the last ask, and the
    /// ask runs only on presents with generation on: after a menu, re-arm or
    /// resize the first answer can hold many presents. One present never
    /// carries more generated frames than the count asked for.
    #[test]
    fn one_present_counts_at_most_the_generated_frames_asked_for() {
        assert_eq!(generated_this_present(2, 1), 1);
        assert_eq!(generated_this_present(1, 1), 0);
        assert_eq!(generated_this_present(0, 1), 0);
        assert_eq!(generated_this_present(40, 1), 1);
        assert_eq!(generated_this_present(40, 3), 3);
        assert_eq!(generated_this_present(3, 3), 2);
    }

    /// A frame the generator stepped aside for (a menu with no camera) shows
    /// no generation in the overlay, not "60 fps · 60 base ×2 FG", with
    /// DLSS's and with FSR's; the next frame generated to shows it again
    /// (DLSS's once Streamline says what it showed).
    #[test]
    fn the_overlay_shows_no_generation_for_a_frame_stepped_aside_for() {
        RUNNING.store(Generator::Dlss.index() as u32 + 1, Relaxed);
        GENERATED_EACH.store(1, Relaxed);
        DLSS_SHOWN_EACH.store(2, Relaxed);
        generating();
        assert_eq!(overlay_generation(), Some((Generator::Dlss, 2)));
        stepped_aside();
        assert_eq!(overlay_generation(), None, "DLSS-G stepped aside");
        generating();
        assert_eq!(overlay_generation(), None, "until Streamline says it showed more than one");
        DLSS_SHOWN_EACH.store(2, Relaxed);
        assert_eq!(overlay_generation(), Some((Generator::Dlss, 2)));
        RUNNING.store(Generator::Fsr.index() as u32 + 1, Relaxed);
        assert_eq!(overlay_generation(), Some((Generator::Fsr, 2)));
        stepped_aside();
        assert_eq!(overlay_generation(), None, "FSR stepped aside");
        generating();
        assert_eq!(overlay_generation(), Some((Generator::Fsr, 2)));
        RUNNING.store(0, Relaxed);
        GENERATED_EACH.store(0, Relaxed);
        DLSS_SHOWN_EACH.store(0, Relaxed);
        assert_eq!(overlay_generation(), None, "off");
    }

    #[test]
    fn a_transient_one_never_downgrades_an_offered_session() {
        // Offered 4x (3 generated), Streamline then says 1 for a present.
        assert_eq!(most_for(Generator::Dlss, 3, 1), 3);
        // Nothing said yet: the offer.
        assert_eq!(most_for(Generator::Dlss, 3, 0), 3);
        assert_eq!(most_for(Generator::Dlss, 1, 0), 1);
    }

    #[test]
    fn streamline_saying_more_raises_the_offer_up_to_the_most() {
        // Found before the swap chain (Streamline did not know yet: 1), said 3 since.
        assert_eq!(most_for(Generator::Dlss, 1, 3), 3);
        assert_eq!(most_for(Generator::Dlss, 1, 2), 2);
        // Never past the layer's most.
        assert_eq!(most_for(Generator::Dlss, 1, 7), MOST_GENERATED);
        assert_eq!(most_for(Generator::Dlss, 9, 0), MOST_GENERATED);
    }

    #[test]
    fn fsr_takes_its_offer_whatever_streamline_says() {
        assert_eq!(most_for(Generator::Fsr, 1, 3), 1);
        assert_eq!(most_for(Generator::Fsr, 2, 0), 2);
    }

    #[test]
    fn the_pacer_waits_coarse_then_precise_then_shows() {
        let now = Instant::now();
        assert_eq!(pacer_step(now, now), PacerStep::Show);
        assert_eq!(pacer_step(now, now + Duration::from_millis(1)), PacerStep::Show);
        assert_eq!(pacer_step(now + Duration::from_millis(10), now), PacerStep::Wait(Duration::from_millis(8)));
        assert_eq!(pacer_step(now + PRECISE_TAIL, now), PacerStep::Precise);
        assert_eq!(pacer_step(now + Duration::from_micros(300), now), PacerStep::Precise);
    }

    /// A host device for the fence tests, or `None` on a PC without a D3D12
    /// card (the tests then have nothing to check).
    fn test_device() -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Device> {
        let mut device = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe {
            windows::Win32::Graphics::Direct3D12::D3D12CreateDevice(
                None,
                windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0,
                &mut device,
            )
        }
        .ok()?;
        device
    }

    #[test]
    fn wait_fence_wakes_on_the_signal_not_a_poll() {
        let Some(device) = test_device() else { return };
        // SAFETY: plain fence creation.
        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        // Reached already: at once.
        let t = Instant::now();
        assert!(wait_fence(&fence, 0, Duration::from_secs(2)));
        assert!(t.elapsed() < Duration::from_millis(50));
        // Signalled from another thread after 30 ms.
        let signaller = fence.clone();
        let t = Instant::now();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            // SAFETY: a CPU-side signal of a live fence.
            unsafe { signaller.Signal(1) }.unwrap();
        });
        assert!(wait_fence(&fence, 1, Duration::from_secs(2)));
        let took = t.elapsed();
        thread.join().unwrap();
        assert!(took >= Duration::from_millis(25), "{took:?}");
        assert!(took < Duration::from_millis(1_000), "{took:?}");
        // Never signalled: bounded by the time-out.
        let t = Instant::now();
        assert!(!wait_fence(&fence, 2, Duration::from_millis(60)));
        let took = t.elapsed();
        assert!(took >= Duration::from_millis(60) && took < Duration::from_millis(1_000), "{took:?}");
    }

    #[test]
    fn dlss_most_only_rises() {
        // The one test that touches the process-wide figure.
        note_dlss_most(3);
        note_dlss_most(1);
        assert_eq!(DLSS_MOST.load(Relaxed), 3);
        assert_eq!(most_now(Generator::Dlss, 3), 3);
        note_dlss_most(0);
        assert_eq!(most_now(Generator::Dlss, 1), 3);
    }

    #[test]
    fn watchdog_ignores_frames_when_dlssg_off_and_hitches_over_100ms() {
        let mut w = DlssgWatchdog::new();
        let t0 = Instant::now();
        // Frames while DLSS-G is off must never trigger a re-arm.
        for i in 0..300 {
            assert_eq!(w.observe(t0 + Duration::from_millis(i * 50), 0, 1, 50.0, false), WatchdogAction::None);
        }
        // Frames over 100 ms (Streamline resets its frame timer) must not count as stuck.
        for i in 0..300 {
            assert_eq!(w.observe(t0 + Duration::from_millis(i * 120), 0, 1, 120.0, true), WatchdogAction::None);
        }
        assert!(!w.take_rearm());
    }

    #[test]
    fn watchdog_requires_both_presents_and_cooldown_and_backs_off_without_giving_up() {
        let mut w = DlssgWatchdog::new();
        let t0 = Instant::now();
        // 120 presents in only 2 seconds (60 fps) is under the 6 s cooldown: must not trigger yet.
        for i in 0..120 {
            assert_eq!(w.observe(t0 + Duration::from_millis(i * 16), 0, 1, 16.6, true), WatchdogAction::None);
        }
        // Once both >= 120 presents AND >= 6 s have elapsed, 1st re-arm triggers.
        let action = w.observe(t0 + Duration::from_secs(6), 0, 1, 16.6, true);
        assert!(matches!(action, WatchdogAction::Rearm { tries: 1, .. }), "got {action:?}");
        assert!(w.take_rearm());
        assert!(!w.take_rearm());

        // 2nd re-arm needs 12 s backoff (not 6 s).
        let t1 = t0 + Duration::from_secs(7);
        for i in 0..120 {
            assert_eq!(w.observe(t1 + Duration::from_millis(i * 50), 0, 1, 50.0, true), WatchdogAction::None);
        }
        assert_eq!(w.observe(t1 + Duration::from_secs(11), 0, 1, 50.0, true), WatchdogAction::None);
        let action = w.observe(t1 + Duration::from_secs(12), 0, 1, 50.0, true);
        assert!(matches!(action, WatchdogAction::Rearm { tries: 2, .. }), "got {action:?}");
        assert!(w.take_rearm());

        // 3rd (24 s) and 4th (30 s cap) must STILL recover (never permanently give up at 3!).
        let t2 = t1 + Duration::from_secs(13);
        for i in 0..120 {
            let _ = w.observe(t2 + Duration::from_millis(i * 50), 0, 1, 50.0, true);
        }
        let action = w.observe(t2 + Duration::from_secs(24), 0, 1, 50.0, true);
        assert!(matches!(action, WatchdogAction::Rearm { tries: 3, .. }), "got {action:?}");
        assert!(w.take_rearm());

        let t3 = t2 + Duration::from_secs(25);
        for i in 0..120 {
            let _ = w.observe(t3 + Duration::from_millis(i * 50), 0, 1, 50.0, true);
        }
        let action = w.observe(t3 + Duration::from_secs(30), 0, 1, 50.0, true);
        assert!(matches!(action, WatchdogAction::Rearm { tries: 4, .. }), "got {action:?}");
        assert!(w.take_rearm());

        // Generating 2+ frames resets tries and cooldown back to 6 s.
        assert_eq!(w.observe(t3 + Duration::from_secs(31), 0, 2, 16.6, true), WatchdogAction::None);
        let t4 = t3 + Duration::from_secs(32);
        for i in 0..120 {
            let _ = w.observe(t4 + Duration::from_millis(i * 16), 0, 1, 16.6, true);
        }
        let action = w.observe(t4 + Duration::from_secs(6), 0, 1, 16.6, true);
        assert!(matches!(action, WatchdogAction::Rearm { tries: 1, .. }), "got {action:?}");
    }

    #[test]
    fn watchdog_reports_nonzero_status_instead_of_blindly_rearming() {
        let mut w = DlssgWatchdog::new();
        let t0 = Instant::now();
        assert_eq!(w.observe(t0, 1 << 1, 1, 16.6, true), WatchdogAction::StatusError(1 << 1));
        assert!(!w.take_rearm());
    }

    #[test]
    fn watchdog_resets_stuck_streak_across_non_watchdog_off_stretches() {
        let mut w = DlssgWatchdog::new();
        let t0 = Instant::now();
        // Accumulate 119 stuck presents over 6 s right before a menu opens.
        for i in 0..119 {
            assert_eq!(w.observe(t0 + Duration::from_millis(i * 55), 0, 1, 55.0, true), WatchdogAction::None);
        }
        // Leaving gameplay for menu/loading must clear the accumulated stuck streak.
        w.note_off();
        // First present back from menu must NOT immediately trigger re-arm from pre-menu count.
        assert_eq!(w.observe(t0 + Duration::from_secs(10), 0, 1, 55.0, true), WatchdogAction::None);
        assert!(!w.take_rearm());
    }

    #[test]
    fn watchdog_escalates_to_hard_release_from_third_rearm_and_caps_it() {
        let mut w = DlssgWatchdog::new();
        let mut t = Instant::now();
        let mut plans = Vec::new();
        // Stay stuck (1 frame shown per present) through many cooldowns.
        for _ in 0..4000 {
            t += Duration::from_millis(55);
            let _ = w.observe(t, 0, 1, 55.0, true);
            if let Some(plan) = w.take_rearm_plan() {
                plans.push(plan);
            }
        }
        assert!(plans.len() >= 6, "expected at least 6 re-arms, got {plans:?}");
        // 1st and 2nd re-arms are soft (resources kept), as the play-test log
        // saw recover on the 2nd.
        assert_eq!(plans[0], RearmPlan { tries: 1, hard_reset: false });
        assert_eq!(plans[1], RearmPlan { tries: 2, hard_reset: false });
        // From the 3rd, a hard release, at most SL_HARD_RELEASE_MAX times.
        assert_eq!(plans[2], RearmPlan { tries: 3, hard_reset: true });
        let hard = plans.iter().filter(|p| p.hard_reset).count() as u32;
        assert_eq!(hard, SL_HARD_RELEASE_MAX, "hard releases must be capped: {plans:?}");
        assert!(!plans.last().unwrap().hard_reset);
    }

    #[test]
    fn present_clock_tracks_off_presents_and_clears_across_resets() {
        let mut clock = PresentClock::new();
        let t0 = Instant::now();
        // First on present uses nominal interval.
        assert!((clock.record_on(t0) - 16.6).abs() < 0.01);
        // 3 seconds of off presents (menu/loading) at ~16.7 ms each.
        for i in 1..=180 {
            clock.record_off(t0 + Duration::from_millis(i * 17));
        }
        // First resumed on present 50 ms after the last off present must measure ~50 ms, NOT ~3110 ms.
        let resumed = clock.record_on(t0 + Duration::from_millis(180 * 17 + 50));
        assert!(resumed < 100.0, "expected ~50 ms after off gap, got {resumed:.1} ms");
        // After clear() (resize/full off), next on present must not measure the gap either.
        clock.clear();
        let after_resize = clock.record_on(t0 + Duration::from_secs(20));
        assert!(after_resize < 100.0, "expected nominal after clear(), got {after_resize:.1} ms");
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16_FLOAT;

    #[test]
    fn an_infinite_dispatch_plane_never_matches_a_finite_camera() {
        let fov = 1.0f64;
        assert!(projection_matches(0.1, 1000.0, fov, [0.1, 1000.0], fov as f32));
        assert!(projection_matches(0.1, 1000.0, fov, [1000.0, 0.1], fov as f32), "either order");
        assert!(!projection_matches(0.1, 1000.0, fov, [0.1, f32::INFINITY], fov as f32));
        assert!(!projection_matches(0.1, 1000.0, fov, [f32::NEG_INFINITY, 1000.0], fov as f32));
        assert!(!projection_matches(0.1, 1000.0, fov, [0.1, 1000.0], f32::INFINITY));
        assert!(!projection_matches(0.1, 1000.0, fov, [0.1, f32::NAN], fov as f32));
    }

    #[test]
    fn copies_are_made_again_when_any_shape_field_changes() {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1920,
            Height: 1080,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R16G16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let base = copy_key(&desc);
        assert_eq!(copy_key(&desc), base);
        for changed in [
            D3D12_RESOURCE_DESC { MipLevels: 2, ..desc },
            D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..desc },
            D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 }, ..desc },
            D3D12_RESOURCE_DESC { Width: 1280, ..desc },
        ] {
            assert_ne!(copy_key(&changed), base, "{changed:?}");
        }
    }
}
