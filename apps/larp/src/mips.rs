//! Mip streaming and loaded textures with card-only storage.
//!
//! The title streamed texture levels into ranges of its own memory and kept
//! the range's address in two places: a texture object's memory field
//! (+0x18) and a streaming job entry (+8). Loaded textures kept their bytes
//! the same way. In this Runtime those bytes live on the card only, and the
//! title's memory field holds an opaque handle from the layer
//! (`larp_hle::mips`, bit 62 set) instead of an address.
//!
//! Every title function that would read, offset or free such a field as an
//! address is replaced here as a whole. Each replacement keeps the title's
//! own bookkeeping (slot counters, job lists, view state, the stream pool's
//! count) and sends every allocate, read, view and free of the bytes to the
//! layer. Two direct calls inside the colour ramp sampler are redirected
//! too; the sampler itself stays the title's.
//!
//! The one rule that holds everywhere: a handle is never used in address
//! arithmetic. Where the title added an offset to a range's start, the
//! handle travels unchanged and the offset goes to the layer separately
//! (`read_into`), or is dropped.
//!
//! Layout of this file:
//! - shared plumbing (title memory access, title calls, warnings, stops);
//! - pure rules (decision tables, layouts, measures) that tests cover
//!   without the title;
//! - the streaming functions, written against the [`World`] trait so tests
//!   can run them over fake title memory and a fake layer;
//! - the view writers, the CPU readers, the loaded textures and `install`.
//!
//! The behaviour follows the clean-room behaviour spec of 2026-12-12 (the
//! section numbers in comments, like "spec 3.1", point into it). Where that
//! spec says a fact was not checked, the comment says so too.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{
    Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, RwLockReadGuard,
    RwLockWriteGuard,
};

use larp_game::hooks::Function;
use larp_game::mips::{Mips, ViewLayout, ViewTexture};
use larp_hle::mips as layer;

// ===========================================================================
// Plumbing.
// ===========================================================================

/// Reads a `T` from title memory at any alignment.
///
/// # Safety
/// `at` is readable for `size_of::<T>()` bytes.
unsafe fn peek<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

/// Writes a `T` into title memory at any alignment.
///
/// # Safety
/// `at` is writable for `size_of::<T>()` bytes.
unsafe fn poke<T>(at: usize, value: T) {
    unsafe { (at as *mut T).write_unaligned(value) }
}

/// Calls the code at `f` with the Windows x64 convention: every argument a
/// full 64-bit register or stack slot, the result the whole of rax (callers
/// narrow it as the callee documents).
///
/// # Safety
/// `f` is a function taking `args.len()` integer arguments (at most ten),
/// and the arguments are what it expects.
unsafe fn call(f: usize, args: &[u64]) -> u64 {
    type F0 = extern "system" fn() -> u64;
    type F1 = extern "system" fn(u64) -> u64;
    type F2 = extern "system" fn(u64, u64) -> u64;
    type F3 = extern "system" fn(u64, u64, u64) -> u64;
    type F4 = extern "system" fn(u64, u64, u64, u64) -> u64;
    type F5 = extern "system" fn(u64, u64, u64, u64, u64) -> u64;
    type F6 = extern "system" fn(u64, u64, u64, u64, u64, u64) -> u64;
    type F7 = extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64;
    type F8 = extern "system" fn(u64, u64, u64, u64, u64, u64, u64, u64) -> u64;
    type F9 = extern "system" fn(u64, u64, u64, u64, u64, u64, u64, u64, u64) -> u64;
    type F10 = extern "system" fn(u64, u64, u64, u64, u64, u64, u64, u64, u64, u64) -> u64;
    // SAFETY: by this function's contract, `f` has the arity of `args`.
    unsafe {
        match *args {
            [] => std::mem::transmute::<usize, F0>(f)(),
            [a] => std::mem::transmute::<usize, F1>(f)(a),
            [a, b] => std::mem::transmute::<usize, F2>(f)(a, b),
            [a, b, c] => std::mem::transmute::<usize, F3>(f)(a, b, c),
            [a, b, c, d] => std::mem::transmute::<usize, F4>(f)(a, b, c, d),
            [a, b, c, d, e] => std::mem::transmute::<usize, F5>(f)(a, b, c, d, e),
            [a, b, c, d, e, g] => std::mem::transmute::<usize, F6>(f)(a, b, c, d, e, g),
            [a, b, c, d, e, g, h] => std::mem::transmute::<usize, F7>(f)(a, b, c, d, e, g, h),
            [a, b, c, d, e, g, h, i] => std::mem::transmute::<usize, F8>(f)(a, b, c, d, e, g, h, i),
            [a, b, c, d, e, g, h, i, j] => {
                std::mem::transmute::<usize, F9>(f)(a, b, c, d, e, g, h, i, j)
            }
            [a, b, c, d, e, g, h, i, j, k] => {
                std::mem::transmute::<usize, F10>(f)(a, b, c, d, e, g, h, i, j, k)
            }
            _ => unreachable!("no title function here takes more than ten arguments"),
        }
    }
}

/// A zero-filled, 16-byte aligned scratch block for title calls (spec 1.6:
/// every block handed to title code is aligned and zeroed first).
#[repr(C, align(16))]
struct Scratch<const N: usize>([u8; N]);

impl<const N: usize> Scratch<N> {
    fn new() -> Self {
        Scratch([0; N])
    }
    fn at(&mut self) -> usize {
        self.0.as_mut_ptr() as usize
    }
    fn put<T>(&mut self, offset: usize, value: T) {
        assert!(offset + size_of::<T>() <= N);
        // SAFETY: inside the block, checked above.
        unsafe { poke(self.at() + offset, value) }
    }
    fn get<T: Copy>(&mut self, offset: usize) -> T {
        assert!(offset + size_of::<T>() <= N);
        // SAFETY: inside the block, checked above.
        unsafe { peek(self.at() + offset) }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
fn read_lock<T>(m: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    m.read().unwrap_or_else(PoisonError::into_inner)
}
fn write_lock<T>(m: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    m.write().unwrap_or_else(PoisonError::into_inner)
}

/// The build's table and where the image is mapped; set once by `install`
/// before any replacement is written.
struct At {
    m: &'static Mips,
    base: usize,
}

static AT: OnceLock<At> = OnceLock::new();

fn at() -> &'static At {
    AT.get()
        .expect("mips: the table is stored before any replacement is placed")
}

impl At {
    /// Calls the title function at image offset `rva`.
    fn call(&self, rva: usize, args: &[u64]) -> u64 {
        // SAFETY: the table names each function with its argument count, for
        // this exact image (its hash), mapped at `base`.
        unsafe { call(self.base + rva, args) }
    }
    /// The address of the title global at image offset `rva`.
    fn global(&self, rva: usize) -> usize {
        self.base + rva
    }
}

// ---------------------------------------------------------------------------
// Warnings (once per kind) and fatal stops (spec 11).

/// Things that should not happen in a correct run but are survivable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Warn {
    NotHandle,
    SmallCount,
    AddressOfHandle,
    ViewOfHandle,
    Reader,
    ReaderImage,
    LoadedMemory,
    LoadedImage,
    LoadedCopy,
    ViewLayout,
    RampTexture,
}

impl Warn {
    const COUNT: usize = 11;
    fn text(self) -> &'static str {
        match self {
            Warn::NotHandle => "a field that should hold a mip handle holds something else",
            Warn::SmallCount => {
                "a whole handle's small-size count was missing or disagrees with its size at give-back"
            }
            Warn::AddressOfHandle => {
                "a texture's GPU address was asked and it is a streamed-mip handle"
            }
            Warn::ViewOfHandle => {
                "an alias-format view was made of a texture whose memory is a handle"
            }
            Warn::Reader => {
                "the once-reader's texture memory is no handle, or not one handed out for CPU reads"
            }
            Warn::ReaderImage => "the once-reader's image does not fit its readback item",
            Warn::LoadedMemory => {
                "a loaded texture was placed with memory 0 or already a handle (no handle made)"
            }
            Warn::LoadedImage => "a plain image's rows or slices differ from the target's measures",
            Warn::LoadedCopy => "a loaded texture's readback item has a GPU copy destination",
            Warn::ViewLayout => {
                "a CPU sampler view's title layout is missing or measures other rows"
            }
            Warn::RampTexture => "the colour ramp's texture has no loaded handle or no plain image",
        }
    }
}

static WARNED: [AtomicBool; Warn::COUNT] = [const { AtomicBool::new(false) }; Warn::COUNT];

/// Logs `w` the first time it happens in this process; `who` names the
/// reader or site where that helps.
fn warn(w: Warn, who: &str) {
    if !WARNED[w as usize].swap(true, Ordering::Relaxed) {
        if who.is_empty() {
            tracing::warn!("mips: {}", w.text());
        } else {
            tracing::warn!("mips: {} ({who})", w.text());
        }
    }
}

/// Stops the process: a state the Runtime treats as impossible, where going
/// on would leave a handle somewhere title code reads as memory.
fn fatal(site: &str, what: &str) -> ! {
    tracing::error!("mips: {site}: {what}");
    std::process::abort()
}

// ---------------------------------------------------------------------------
// Module state (spec 2.1).

/// What the streaming functions remember per handle: the bytes a small
/// whole handle added to the pool count, and the handles handed out for the
/// title's CPU reader.
#[derive(Default)]
struct Books {
    counted: Mutex<HashMap<u64, u32>>,
    readers: Mutex<HashSet<u64>>,
}

impl Books {
    fn count(&self, handle: u64, bytes: u32) {
        lock(&self.counted).insert(handle, bytes);
    }
    #[cfg(test)]
    fn counted(&self, handle: u64) -> Option<u32> {
        lock(&self.counted).get(&handle).copied()
    }
    fn uncount(&self, handle: u64) -> Option<u32> {
        lock(&self.counted).remove(&handle)
    }
    fn reader(&self, handle: u64) {
        lock(&self.readers).insert(handle);
    }
    fn is_reader(&self, handle: u64) -> bool {
        lock(&self.readers).contains(&handle)
    }
    fn forget_reader(&self, handle: u64) {
        lock(&self.readers).remove(&handle);
    }
}

static BOOKS: LazyLock<Books> = LazyLock::new(Books::default);

/// Plain images given to CPU sampler views. They only grow and are never
/// freed: the title keeps their addresses. Each is its own heap block, so
/// growing the list never moves one.
static VIEW_IMAGES: Mutex<Vec<Box<[u8]>>> = Mutex::new(Vec::new());

/// The colour ramp's level-0 images, by loaded handle.
static RAMP_IMAGES: LazyLock<RwLock<HashMap<u64, Box<[u8]>>>> = LazyLock::new(Default::default);

/// The rebuilt start of a loaded texture's memory, by loaded handle, for the
/// rows reader.
static ROWS_MEMORY: LazyLock<RwLock<HashMap<u64, Arc<[u8]>>>> = LazyLock::new(Default::default);

/// How many times the once-reader found no image yet.
static NO_IMAGE: AtomicU64 = AtomicU64::new(0);

// ===========================================================================
// Pure rules.
// ===========================================================================

// ---------------------------------------------------------------------------
// Words and records of the streamer (spec 1.1 to 1.4).

/// A job entry's state word, taken apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Word {
    /// Levels the entry holds now (H).
    held: u8,
    /// Levels it wants (W).
    wanted: u8,
    /// The texinfo's address (T).
    texinfo: usize,
}

fn decode(s: u64) -> Word {
    Word {
        held: (s & 7) as u8,
        wanted: (s >> 61) as u8,
        texinfo: (s & 0x1FFF_FFFF_FFFF_FFF8) as usize,
    }
}

/// The number of level entries of a class (E).
fn entry_count(key: u32, bits: u32) -> u32 {
    (bits & 7) + u32::from(key >= 0x1000_0000)
}

/// A class record in title memory (56 bytes).
#[derive(Clone, Copy)]
struct ClassView(usize);

impl ClassView {
    fn read<T: Copy>(&self, offset: usize) -> T {
        // SAFETY: a class record of the title's table (or a test's fake).
        unsafe { peek(self.0.wrapping_add(offset)) }
    }
    fn key(&self) -> u32 {
        self.read(0)
    }
    fn bits(&self) -> u32 {
        self.read(4)
    }
    /// R: the most levels still loaded whole into a range of their own.
    fn whole_limit(&self) -> u8 {
        ((self.bits() >> 24) & 7) as u8
    }
    /// Views of this class pick their first level late.
    fn late_view(&self) -> bool {
        self.bits() & 0x0800_0000 != 0
    }
    fn entries(&self) -> u32 {
        entry_count(self.key(), self.bits())
    }
    /// The level entry where a set of `k` levels starts.
    fn entry(&self, k: u32) -> u32 {
        self.entries().wrapping_sub(k)
    }
    /// The entry's place in the full in-place layout, in 4 KiB pages.
    fn offset(&self, e: u32) -> u16 {
        self.read(24usize.wrapping_add(2usize.wrapping_mul(e as usize)))
    }
    /// The entry's length in 4 KiB pages.
    fn pages(&self, e: u32) -> u16 {
        self.read(32usize.wrapping_add(2usize.wrapping_mul(e as usize)))
    }
    fn slices(&self) -> u16 {
        self.read(40)
    }
    fn stride(&self) -> u16 {
        self.read(42)
    }
    fn full_bytes(&self) -> u32 {
        self.read(44)
    }
    fn in_place_base(&self) -> u16 {
        self.read(48)
    }
    /// The class's own texture description, at +8.
    fn description(&self) -> TexDesc {
        // SAFETY: as `read`.
        unsafe { TexDesc::at(self.0 + 8) }
    }
}

/// A mip slot (16 bytes). The slot word at +8 covers the pending byte at
/// +11, so a pending swap makes the word non-zero; nothing here treats them
/// as separate fields.
#[derive(Clone, Copy)]
struct Slot(usize);

impl Slot {
    fn texture(&self) -> usize {
        // SAFETY: a slot of the title's table (or a test's fake), here and below.
        unsafe { peek(self.0) }
    }
    fn set_texture(&self, t: usize) {
        unsafe { poke(self.0, t as u64) }
    }
    fn word(&self) -> u32 {
        unsafe { peek(self.0 + 8) }
    }
    /// The pending swap count: other title code changes it with locked
    /// instructions, so it is only touched atomically.
    fn pending(&self) -> &AtomicU8 {
        // SAFETY: a byte of the slot, which lives for the process; a byte
        // needs no alignment.
        unsafe { AtomicU8::from_ptr((self.0 + 11) as *mut u8) }
    }
    fn requested(&self) -> u8 {
        unsafe { peek(self.0 + 12) }
    }
    fn set_requested(&self, n: u8) {
        unsafe { poke(self.0 + 12, n) }
    }
    fn resident(&self) -> u8 {
        unsafe { peek(self.0 + 14) }
    }
    fn set_resident(&self, n: u8) {
        unsafe { poke(self.0 + 14, n) }
    }
}

/// The first level a slot's views show: the finer of what was asked and
/// what landed, as a level entry; 15 means the coarsest level only.
fn shown(requested: u8, resident: u8, entries: u32) -> u32 {
    let m = requested.min(resident);
    if m != 0 {
        entries.wrapping_sub(u32::from(m))
    } else {
        15
    }
}

/// A rounded size the title would have placed in shared blocks rather than
/// whole 64 KiB units.
fn small(s: u32) -> bool {
    s & 0xFFFF != 0
}

// ---------------------------------------------------------------------------
// Decision tables of the streamer (spec 3).

/// What the residency update's load pass does with one entry (spec 3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Load {
    /// Reload a smaller set whole into a new range; no commit.
    L1,
    /// Nothing (drops happened in the drop pass).
    L2,
    /// First residency, whole.
    L3,
    /// First residency, in place.
    L4,
    /// Whole to whole.
    L5,
    /// Whole to in place.
    L6,
    /// In place to in place.
    L7,
}

fn load_case(h: u8, w: u8, r: u8) -> Load {
    if h >= w {
        if w >= 1 && r >= w { Load::L1 } else { Load::L2 }
    } else if h == 0 {
        if r >= w { Load::L3 } else { Load::L4 }
    } else if r >= w {
        Load::L5
    } else if r >= h {
        Load::L6
    } else {
        Load::L7
    }
}

/// Whether the drop pass touches an entry: it holds more than it wants and
/// what it keeps is not reloaded whole.
fn drops(h: u8, w: u8, r: u8) -> bool {
    h > w && (w == 0 || r < w)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drop {
    /// Nothing held or wanted (cannot come from the drop pass).
    D0,
    /// A whole set dropped entirely.
    D1,
    /// An in-place set dropped entirely.
    D2,
    /// An in-place set shrunk.
    D3,
    /// A whole set shrunk to a non-zero count: impossible (A2).
    Abort,
}

fn drop_case(h: u8, w: u8, r: u8) -> Drop {
    if h == 0 && w == 0 {
        Drop::D0
    } else if r >= h {
        if w == 0 { Drop::D1 } else { Drop::Abort }
    } else if w == 0 {
        Drop::D2
    } else {
        Drop::D3
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Commit {
    C0,
    /// The target set is whole: one read of it.
    C1,
    /// First in-place residency.
    C2,
    /// In place grows in place.
    C3,
    /// Whole becomes in place.
    C4,
}

fn commit_case(h: u8, w: u8, r: u8) -> Commit {
    if h == 0 && w == 0 {
        Commit::C0
    } else if r >= w {
        Commit::C1
    } else if h == 0 {
        Commit::C2
    } else if r < h {
        Commit::C3
    } else {
        Commit::C4
    }
}

/// Whether a swap-in exchanges whole ranges (on either side).
fn swap_whole(h: u8, w: u8, r: u8) -> bool {
    h != 0 && (r >= h || r >= w)
}

/// The value a swap-in writes into the texture's pitch field.
fn swap_pitch(h: u8, w: u8, r: u8, pages_w: u16, full: u32, base: u16) -> u32 {
    if r >= h {
        let bytes = if r >= w {
            u32::from(pages_w) * 4096
        } else {
            full.wrapping_sub(u32::from(base))
        };
        bytes >> 10
    } else {
        4 * u32::from(pages_w)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release {
    Nothing,
    /// The old memory was a whole range.
    Whole,
    /// In-place memory replaced by a whole range.
    InPlaceToWhole,
}

fn release_case(h: u8, w: u8, r: u8) -> Release {
    if h == 0 {
        Release::Nothing
    } else if r >= h {
        Release::Whole
    } else if r >= w {
        Release::InPlaceToWhole
    } else {
        Release::Nothing
    }
}

/// Whether a slot's texture holds in-place memory when the slot is freed.
fn in_place_at_free(requested: u8, r: u8) -> bool {
    (requested != 0 && r < requested) || (requested == 0 && r == 0)
}

// ---------------------------------------------------------------------------
// Pool counting (spec 2.5).

/// What giving back a whole handle at rounded size `s` uncounts, and the
/// warning it raises. `counted` is what was recorded at hand-out.
fn give_back_result(handle: bool, counted: Option<u32>, s: u32) -> (Option<u32>, Option<Warn>) {
    if !handle {
        return (None, Some(Warn::NotHandle));
    }
    match counted {
        Some(c) if c == s => (Some(s), None),
        Some(c) => (Some(c), Some(Warn::SmallCount)),
        None if small(s) => (Some(s), Some(Warn::SmallCount)),
        None => (None, None),
    }
}

/// The amount a release site sends to the pool: what was uncounted, else
/// the size itself when the title counted it in whole 64 KiB units.
fn release_amount(result: Option<u32>, s: u32) -> u32 {
    result.unwrap_or(if small(s) { 0 } else { s })
}

// ---------------------------------------------------------------------------
// The reads that bring new levels into a handle (spec 3.3).

/// One storage read: `len` bytes of level entry `entry`'s file data from
/// `extra` bytes in, to byte `offset` of the range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlanRead {
    entry: u32,
    extra: u64,
    offset: u64,
    len: u64,
}

/// The reads that grow an in-place set from `held` to `wanted` levels.
/// `level_bytes` answers the title's bytes of one level entry (all slices).
fn growth_reads(
    class: &ClassView,
    held: u8,
    wanted: u8,
    mut level_bytes: impl FnMut(u32) -> u32,
) -> Vec<PlanRead> {
    let next = class.entry(u32::from(held) + 1);
    let slices = class.slices();
    if slices == 1 {
        // Coarser levels sit at lower offsets, so the new levels are one
        // contiguous run from `next` to the end of the finest wanted.
        let start = if held == 0 { 0 } else { class.offset(next) };
        let finest = class.entry(u32::from(wanted));
        let pages = class
            .pages(finest)
            .wrapping_add(class.offset(finest))
            .wrapping_sub(start);
        return vec![PlanRead {
            entry: next,
            extra: 0,
            offset: u64::from(class.offset(next)) * 4096,
            len: u64::from(pages) * 4096,
        }];
    }
    let mut reads = Vec::new();
    if held < wanted {
        for k in held + 1..=wanted {
            let e = class.entry(u32::from(k));
            let part = level_bytes(e) & 0x0FFF_0000;
            for s in 0..u32::from(slices) {
                let pages = u32::from(class.offset(e))
                    .wrapping_add(s.wrapping_mul(u32::from(class.stride())));
                reads.push(PlanRead {
                    entry: e,
                    extra: u64::from(s.wrapping_mul(part)),
                    offset: u64::from(pages.wrapping_mul(4096)),
                    len: u64::from(part),
                });
            }
        }
    }
    reads
}

// ---------------------------------------------------------------------------
// Descriptions (spec 1.5, 2.2, 5, 6, 10).

/// The fields of a title texture description this module reads (the block
/// at a texture's +0x38, or a class's +8).
#[derive(Clone, Copy, Debug, Default)]
struct TexDesc {
    format: u8,
    dim: u8,
    multisample: u8,
    array: u16,
    levels: u8,
    flags_a: u8,
    flags_b: u8,
}

impl TexDesc {
    /// # Safety
    /// `at` is a readable description block (at least 14 bytes).
    unsafe fn at(at: usize) -> TexDesc {
        unsafe {
            TexDesc {
                format: peek(at + 7),
                dim: peek(at + 6),
                multisample: peek(at + 9),
                array: peek(at + 4),
                levels: peek(at + 0xA),
                flags_a: peek(at + 0xC),
                flags_b: peek(at + 0xD),
            }
        }
    }
}

/// Block-compressed formats (4x4 blocks).
fn is_block_format(f: u8) -> bool {
    matches!(f, 70..=84 | 94..=99 | 121..=124)
}

/// Whether a whole range of this class holds the image of the description
/// shifted to start at `first` (a cube the console viewed through its own
/// shifted cube view), which the layer must know to place its bytes.
fn handout_shifted(kind: layer::Kind, d: &TexDesc, first: u32) -> bool {
    kind == layer::Kind::Whole
        && d.dim == 2
        && d.array < 7
        && d.flags_b & 0x80 == 0
        && d.flags_a & 0x10 == 0
        && first != u32::from(d.levels).wrapping_sub(1)
}

/// The component mapping word of a view.
fn mapping_word(selector: u32) -> u32 {
    if selector == 2 {
        0x1688
    } else {
        (selector & !0x1000) ^ 0x1924
    }
}

/// The format a view uses for plane `c` of a texture of `texture_format`,
/// `format` being the one chosen so far; none when the plane is not allowed.
fn plane_format(texture_format: u8, c: u8, format: u8) -> Option<u8> {
    match (texture_format, c) {
        (0x37, 1) => Some(0x38),
        (0x76, 1) => Some(0x77),
        (0x76, 2) => Some(0x78),
        (0x14, 1) => Some(0x15),
        (0x14, 2) => Some(0x16),
        (0x28, 1) => Some(0x29),
        (0x37 | 0x76 | 0x14 | 0x28, _) => None,
        (_, 0) => Some(format),
        (0x38, 1) => Some(format),
        _ => None,
    }
}

/// The view dimension for kind override `k`; none rejects the view, 0 is a
/// view whose union stays zero.
fn view_dimension(k: u8, dim: u8, multisample: u8, array: u16, flags_b: u8) -> Option<u32> {
    let arrayed = array > 1 || flags_b & 0x80 != 0;
    match k {
        0 => match dim {
            0 => Some(if arrayed { 3 } else { 2 }),
            1 if multisample != 0 => Some(if arrayed { 7 } else { 6 }),
            1 => Some(if arrayed { 5 } else { 4 }),
            2 => Some(if array > 6 || flags_b & 0x80 != 0 {
                10
            } else {
                9
            }),
            3 => Some(8),
            _ => None,
        },
        1 | 12 => None,
        2 | 3 | 4 | 7 => Some(u32::from(k)),
        5 => Some(6),
        6 => Some(5),
        8 => Some(9),
        9 => Some(10),
        10 | 11 => Some(8),
        _ => Some(0),
    }
}

fn put_u32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_u64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}
fn get_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("four bytes"))
}
fn get_u64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("eight bytes"))
}

/// Fills the view description's dimension and union (spec 5 step 6).
/// `params` is the title's view parameter block (at least 0x14 bytes).
fn fill_union(desc: &mut [u8; 40], dimension: u32, params: &[u8], format: u8, clamp: f32) {
    let first_pair = get_u64(params, 4);
    let clamp = clamp.to_bits();
    if dimension != 0 {
        put_u32(desc, 4, dimension);
    }
    match dimension {
        4 => {
            put_u64(desc, 0x10, first_pair);
            put_u32(desc, 0x18, u32::from(format == 0x16 || format == 0x78));
            put_u32(desc, 0x1C, clamp);
        }
        2 | 9 | 8 => {
            put_u64(desc, 0x10, first_pair);
            put_u32(desc, 0x18, clamp);
        }
        5 => {
            desc[0x10..0x20].copy_from_slice(&params[4..0x14]);
            put_u32(desc, 0x24, clamp);
        }
        10 => {
            put_u64(desc, 0x10, first_pair);
            put_u32(desc, 0x18, get_u32(params, 0xC).wrapping_mul(6));
            put_u32(desc, 0x1C, get_u32(params, 0x10));
            put_u32(desc, 0x20, clamp);
        }
        3 => {
            desc[0x10..0x20].copy_from_slice(&params[4..0x14]);
            put_u32(desc, 0x20, clamp);
        }
        6 => put_u32(desc, 0x10, 0),
        7 => put_u64(desc, 0x10, get_u64(params, 0xC)),
        _ => {}
    }
}

/// Completes the console's 16 view words: the texture's address in words
/// 10 and 11 (a handle passes unchanged) and the last word's flag.
fn finish_words(words: &mut [u8; 64], address: u64, flags_b: u8) {
    put_u64(words, 0x28, address);
    put_u32(
        words,
        0x3C,
        if flags_b & 0x40 != 0 { 0xFFFF_FFFC } else { 3 },
    );
}

/// What the level rewrite knows about the texture besides its description.
#[derive(Clone, Copy, Debug, Default)]
struct Facts {
    tracked: bool,
    has_resource: bool,
    memory_is_handle: bool,
}

/// A rewritten view: its 40-byte description, whether it is the console's
/// shifted cube view, and the first level after the "15" rule.
struct Rewrite {
    desc: [u8; 40],
    shifted: bool,
    first: u32,
}

/// The level rewrite's view description (spec 6 steps 1 to 5).
fn rewrite_desc(d: &TexDesc, first: u32, mode: u32, facts: Facts) -> Rewrite {
    let levels = u32::from(d.levels);
    let first = if first == 15 {
        levels.wrapping_sub(1)
    } else {
        first
    };
    let count = levels.wrapping_sub(first);
    let plane = u32::from(d.format == 0x16);
    let mut desc = [0u8; 40];
    put_u32(&mut desc, 0, u32::from(d.format));
    put_u32(&mut desc, 8, mapping_word(mode));
    let mut shifted = false;
    if (d.dim < 2 && d.array >= 2) || (d.dim == 2 && d.array >= 7) || d.flags_b & 0x80 != 0 {
        put_u32(&mut desc, 4, 5);
        put_u32(&mut desc, 0x10, first);
        put_u32(&mut desc, 0x14, count);
        put_u32(&mut desc, 0x18, 0);
        put_u32(
            &mut desc,
            0x1C,
            if d.dim == 3 { 1 } else { u32::from(d.array) },
        );
        put_u32(&mut desc, 0x20, plane);
    } else if d.dim == 2 {
        // A handle's view never shifts: the layer builds its texture from
        // the full description and selects levels by most-detailed / count.
        shifted = d.flags_a & 0x10 == 0
            && !facts.tracked
            && first != levels.wrapping_sub(1)
            && !(!facts.has_resource && facts.memory_is_handle);
        put_u32(&mut desc, 4, 9);
        put_u32(&mut desc, 0x10, if shifted { 0 } else { first });
        put_u32(&mut desc, 0x14, count);
    } else if d.dim == 3 && d.array >= 2 {
        put_u32(&mut desc, 4, 8);
        put_u32(&mut desc, 0x10, first);
        put_u32(&mut desc, 0x14, count);
    } else {
        put_u32(&mut desc, 4, 4);
        put_u32(&mut desc, 0x10, first);
        put_u32(&mut desc, 0x14, count);
        put_u32(&mut desc, 0x18, plane);
    }
    Rewrite {
        desc,
        shifted,
        first,
    }
}

/// Shrinks a 56-byte resource description to the image that starts at
/// level `first` (the shifted cube view).
fn shift_resource(block: &mut [u8; 56], first: u32) {
    let width = get_u64(block, 0x10) >> (first & 63);
    put_u64(block, 0x10, width);
    let height = get_u32(block, 0x18) >> (first & 31);
    put_u32(block, 0x18, height);
    let mips = u16::from_le_bytes([block[0x1E], block[0x1F]]).wrapping_sub(first as u16);
    block[0x1E..0x20].copy_from_slice(&mips.to_le_bytes());
}

/// The kind byte of a loaded texture's view object (spec 10.1 step 11).
fn loaded_view_kind(dim: u8, multisample: u8, array: u16, flags_b: u8) -> u8 {
    let arrayed = flags_b & 0x80 != 0;
    let single = array <= 1 && !arrayed;
    match dim {
        0 => {
            if single {
                0x20
            } else {
                0x30
            }
        }
        1 if multisample != 0 => (if single { 0x50 } else { 0x70 }) | 1,
        1 => (if single { 0x40 } else { 0x60 }) | 1,
        2 => (if array <= 6 && !arrayed { 0x80 } else { 0x90 }) | 2,
        3 => 0xA0 | 3,
        _ => 0x10 | 4,
    }
}

/// The level count a loaded texture keeps when its bytes hold fewer levels
/// than its description says (spec 10.1 step 5). `plain` measures the plain
/// size with a candidate count (the caller writes the candidate first).
fn level_cut(levels: u8, size: u32, mut plain: impl FnMut(u8) -> u32) -> u8 {
    if size >= plain(levels) {
        return levels;
    }
    let mut c = levels.wrapping_sub(1);
    while c >= 2 && plain(c) > size {
        c -= 1;
    }
    c
}

/// The layer's name for a texinfo's content: its file's path hash and its
/// index in that file. `record` is the file's record (0: none).
fn content_at(record: usize, texinfo: usize) -> Option<layer::Content> {
    if record == 0 {
        return None;
    }
    // SAFETY: a mip file record of the title's (or a test's fake).
    let (first, path) = unsafe { (peek::<usize>(record), peek::<u32>(record + 36)) };
    if texinfo < first {
        return None;
    }
    let index = ((texinfo - first) & 0x7_FFFF_FFF8) / 8;
    Some(layer::Content {
        path,
        index: index as u32,
    })
}

// ---------------------------------------------------------------------------
// Plain images (spec 7.1).

/// A target's measures: row pitch, slice pitch, rows per slice, slices.
#[derive(Clone, Copy, Debug)]
struct Measures {
    row: u32,
    slice: u32,
    rows: u32,
    depth: u32,
}

/// Copies the layer's tight image into `to` by the target's measures,
/// clipping what does not fit. Returns whether the measures disagree (the
/// caller warns). Bytes not written keep their value (the caller zeroes).
fn lay_out(image: &layer::CpuImage, to: &mut [u8], m: Measures) -> bool {
    let row_bytes = image.row_bytes as usize;
    let slice_size = row_bytes * image.rows as usize;
    let slices = image.bytes.len().checked_div(slice_size).unwrap_or(0);
    let differs = image.row_bytes != m.row || image.rows != m.rows || slices < m.depth as usize;
    let copy = row_bytes.min(m.row as usize);
    for z in 0..(m.depth as usize).min(slices) {
        for y in 0..m.rows.min(image.rows) as usize {
            let from = z * slice_size + y * row_bytes;
            let into = z * m.slice as usize + y * m.row as usize;
            if into + copy > to.len() || from + copy > image.bytes.len() {
                continue;
            }
            to[into..into + copy].copy_from_slice(&image.bytes[from..from + copy]);
        }
    }
    differs
}

// ---------------------------------------------------------------------------
// The once-reader's measures (spec 7.3).

/// The bytes the once-reader's buffer needs.
fn reader_buffer_len(row: u32, rows: u32, pitch: u32, slice: u32, depth: u32) -> usize {
    slice as usize * (depth as usize).saturating_sub(1)
        + pitch as usize * (rows.max(1) as usize - 1)
        + row as usize
}

/// The table index of texel (x, y): the table is column-major.
fn column_index(x: u32, y: u32, height: u32) -> u32 {
    x.wrapping_mul(height).wrapping_add(y)
}

/// A block format's item measures: (row, rows, pitch, slice).
fn block_measures(bits: u32, width: u32, height: u32) -> (u32, u32, u32, u32) {
    let block = bits.wrapping_mul(2) & 0x1FFF_FFFE;
    let row = block.wrapping_mul(width.div_ceil(4));
    let rows = height.div_ceil(4);
    (row, rows, row, row.wrapping_mul(rows))
}

// ---------------------------------------------------------------------------
// The module's own linear layout objects (spec 7.2).

/// A layout object of the title's shape (72 bytes behind a vtable) plus the
/// element size this module adds at +72. It describes one level of a plain,
/// linear image, and lives for the whole process.
#[repr(C)]
pub struct PlainLayout {
    vtable: usize,
    computer: u64,
    row_again: u32,
    level: u32,
    subresource: u32,
    /// The slice the texel offset uses in place of z (0: use z).
    z_slice: u32,
    row: u32,
    slice: u32,
    rows: u32,
    depth: u32,
    bytes_per: u32,
    pad: u32,
    plain: u64,
    slice64: u64,
    element: u32,
}

const _: () = {
    assert!(std::mem::offset_of!(PlainLayout, row_again) == 16);
    assert!(std::mem::offset_of!(PlainLayout, level) == 20);
    assert!(std::mem::offset_of!(PlainLayout, subresource) == 24);
    assert!(std::mem::offset_of!(PlainLayout, z_slice) == 28);
    assert!(std::mem::offset_of!(PlainLayout, row) == 32);
    assert!(std::mem::offset_of!(PlainLayout, slice) == 36);
    assert!(std::mem::offset_of!(PlainLayout, rows) == 40);
    assert!(std::mem::offset_of!(PlainLayout, depth) == 44);
    assert!(std::mem::offset_of!(PlainLayout, bytes_per) == 48);
    assert!(std::mem::offset_of!(PlainLayout, plain) == 56);
    assert!(std::mem::offset_of!(PlainLayout, slice64) == 64);
    assert!(std::mem::offset_of!(PlainLayout, element) == 72);
};

/// The fields of a layout creator's description block this module reads.
#[derive(Clone, Copy, Debug)]
struct LayoutBlock {
    width: u16,
    height: u16,
    depth: u16,
    dimension: u8,
    format: u8,
    levels: u8,
    level: u32,
    slice: u32,
}

impl LayoutBlock {
    /// # Safety
    /// `at` is readable for 24 bytes.
    unsafe fn at(at: usize) -> LayoutBlock {
        unsafe {
            LayoutBlock {
                width: peek(at),
                height: peek(at + 2),
                depth: peek(at + 4),
                dimension: peek(at + 6),
                format: peek(at + 7),
                levels: peek(at + 0xA),
                level: peek(at + 16),
                slice: peek(at + 20),
            }
        }
    }
}

/// The title's measures of one level, as its measure functions give them.
#[derive(Clone, Copy, Debug)]
struct TitleMeasures {
    bits: u32,
    row_pitch: u32,
    slice_pitch: u32,
    extent: u32,
    depth: u32,
}

fn build_layout(b: &LayoutBlock, m: &TitleMeasures) -> PlainLayout {
    let block = is_block_format(b.format);
    let shift = if block { 2 } else { 0 };
    let row = m.row_pitch << shift;
    PlainLayout {
        vtable: &PLAIN_VTABLE as *const LayoutVtable as usize,
        computer: 0,
        row_again: row,
        level: b.level,
        subresource: b
            .level
            .wrapping_add(b.slice.wrapping_mul(u32::from(b.levels))),
        z_slice: 0,
        row,
        slice: m.slice_pitch,
        rows: m.extent >> shift,
        depth: m.depth,
        bytes_per: m.bits / 8,
        pad: 0,
        plain: u64::from(m.slice_pitch) * u64::from(m.depth),
        slice64: u64::from(m.slice_pitch),
        element: if block {
            m.bits.wrapping_mul(2) & 0x1FFF_FFFE
        } else {
            m.bits / 8
        },
    }
}

/// The vtable title readers call on a layout object, in the title's order.
#[repr(C)]
struct LayoutVtable {
    destroy: unsafe extern "system" fn(usize, u64) -> usize,
    bytes_per: unsafe extern "system" fn(usize) -> u64,
    texel_offset: unsafe extern "system" fn(usize, u64, u64, u64, u64) -> u64,
    linear_offset: unsafe extern "system" fn(usize, u64, u64, u64) -> u64,
    tile_copy: unsafe extern "system" fn(usize, usize, usize) -> u64,
    detile_copy: unsafe extern "system" fn(usize, usize, usize) -> u64,
    slice: unsafe extern "system" fn(usize) -> u64,
    plain_size: unsafe extern "system" fn(usize) -> u64,
}

/// Every entry is this module's own function: title readers that take a
/// shortcut for the title's own texel-offset function see a different
/// address here and make the virtual call, which answers for a plain image.
static PLAIN_VTABLE: LayoutVtable = LayoutVtable {
    destroy: layout_destroy,
    bytes_per: layout_bytes_per,
    texel_offset: layout_texel_offset,
    linear_offset: layout_linear_offset,
    tile_copy: layout_copy,
    detile_copy: layout_copy,
    slice: layout_slice,
    plain_size: layout_plain_size,
};

/// # Safety
/// `l` is a live `PlainLayout`, here and in the other vtable entries.
unsafe fn layout_of<'a>(l: usize) -> &'a PlainLayout {
    unsafe { &*(l as *const PlainLayout) }
}

/// Destroying a layout frees nothing: the objects live for the process.
unsafe extern "system" fn layout_destroy(l: usize, _flag: u64) -> usize {
    l
}

unsafe extern "system" fn layout_bytes_per(l: usize) -> u64 {
    u64::from(unsafe { layout_of(l) }.bytes_per)
}

/// The byte offset of an element (a block, for block formats). Coordinates
/// are taken as 32-bit values: callers pass them in 32-bit registers.
unsafe extern "system" fn layout_texel_offset(
    l: usize,
    x: u64,
    y: u64,
    z: u64,
    _sample: u64,
) -> u64 {
    let l = unsafe { layout_of(l) };
    let z = if l.z_slice != 0 { l.z_slice } else { z as u32 };
    u64::from(x as u32) * u64::from(l.element)
        + u64::from(y as u32) * u64::from(l.row)
        + u64::from(z) * u64::from(l.slice)
}

unsafe extern "system" fn layout_linear_offset(l: usize, x: u64, y: u64, z: u64) -> u64 {
    let l = unsafe { layout_of(l) };
    let offset = l
        .bytes_per
        .wrapping_mul(x as u32)
        .wrapping_add(l.row.wrapping_mul(y as u32))
        .wrapping_add(l.slice.wrapping_mul(z as u32));
    u64::from(offset)
}

/// Tiling and detiling a plain image are the same copy.
///
/// # Safety
/// `to` and `from` each hold the layout's plain size.
unsafe extern "system" fn layout_copy(l: usize, to: usize, from: usize) -> u64 {
    let l = unsafe { layout_of(l) };
    let n = u64::from(l.slice) * u64::from(l.depth);
    if to != from && n != 0 {
        unsafe { std::ptr::copy(from as *const u8, to as *mut u8, n as usize) };
    }
    1
}

unsafe extern "system" fn layout_slice(l: usize) -> u64 {
    unsafe { layout_of(l) }.slice64
}

unsafe extern "system" fn layout_plain_size(l: usize) -> u64 {
    let l = unsafe { layout_of(l) };
    u64::from(l.slice.wrapping_mul(l.depth))
}

/// A layout object for the plain image of the level a title description
/// block names, made with the title's own measure functions. The object is
/// never freed; its address is never 0.
///
/// # Safety
/// `block` is readable for 24 bytes laid out as the title's layout creator
/// takes them (and for whatever the title's slice-pitch function reads);
/// `install` has run.
pub unsafe fn plain_layout(block: usize) -> usize {
    let a = at();
    let c = &a.m.calls;
    // SAFETY: by the contract.
    let b = unsafe { LayoutBlock::at(block) };
    let format = u64::from(b.format);
    let level = u64::from(b.level);
    let m = TitleMeasures {
        bits: a.call(c.bits_per_element, &[format]) as u32,
        row_pitch: a.call(c.row_pitch, &[u64::from(b.width), format, level]) as u32,
        slice_pitch: a.call(c.slice_pitch, &[block as u64, level]) as u32,
        extent: a.call(c.level_extent, &[u64::from(b.height), format, level]) as u32,
        depth: a.call(
            c.level_depth,
            &[u64::from(b.depth), u64::from(b.dimension), level],
        ) as u32,
    };
    Box::leak(Box::new(build_layout(&b, &m))) as *mut PlainLayout as usize
}

// ---------------------------------------------------------------------------
// Rows from memory (spec 9).

/// An archetype's rows: (rows, dwords per row) from a texture's width.
fn rows_shape(width: u16) -> (u32, u32) {
    let low = u32::from(width & 7);
    (u32::from(width) >> (8 - low), 0x100 >> low)
}

/// Reads up to `len` dwords from dword `start`, stopping before the end
/// marker. None when a dword is out of the source's range.
fn read_row(get: impl Fn(usize) -> Option<u32>, start: usize, len: usize) -> Option<Vec<u32>> {
    let mut values = Vec::new();
    for i in 0..len {
        let v = get(start + i)?;
        if v == 0xFFFF_BBFF {
            break;
        }
        values.push(v);
    }
    Some(values)
}

/// Whether a cached memory start of `have` bytes serves a read of `need`.
fn cache_fits(have: usize, need: usize) -> bool {
    have >= need
}

// ===========================================================================
// The streaming functions (spec 3), over a world of title and layer calls.
// ===========================================================================

/// Everything the streaming functions reach outside title memory: the
/// title's globals and functions, the layer, and this module's books. The
/// title's world is [`Title`]; tests bring a fake one.
trait World {
    /// The class table (the array itself).
    fn class_table(&self) -> usize;
    /// The slot array (the pointer the title's global holds).
    fn slot_table(&self) -> usize;
    /// The mip files' record pointers (the array itself).
    fn files(&self) -> usize;
    /// The name hash of the texture the title's CPU reads.
    fn readback_hash(&self) -> u64;
    /// The globals of the pending list, the reading list's head and tail.
    fn job_lists(&self) -> [usize; 3];

    fn pool_release(&self, bytes: u64);
    fn round(&self, bytes: u64) -> u32;
    fn name_hash(&self, texinfo: usize) -> u64;
    fn file_offset(&self, texinfo: usize, entry: u32) -> u64;
    fn file_object(&self, index: u8) -> u64;
    fn read(&self, file: u64, at: u64, to: *mut u8, size: u64);
    fn issued_seq(&self) -> u64;
    /// A mip texture object at `handle` (spec 2.4); 0 on failure.
    fn create_texture(&self, owner: u64, desc: usize, handle: u64, view: u64) -> usize;
    fn take_storage(&self, texture: usize, from: usize);
    fn release_ref(&self, texture: usize);
    fn set_min_mip(&self, texture: usize, first: u32);
    fn slot_set_min_mip(&self, slot: u16, first: u32);
    fn level_bytes(&self, key: u32, entry: u32) -> u32;
    fn requested_bytes(&self, key: u32, slot: u16) -> u32;
    fn push_free(&self, texinfo: usize);
    /// The console resource description of a title description.
    fn d3d_desc(&self, desc: usize, bind: u16) -> [u32; 14];

    fn hand_out(&self, range: &layer::Range) -> u64;
    fn set_levels(&self, handle: u64, first: u32);
    fn wants_reads(&self, handle: u64) -> bool;
    fn not_read(&self, len: u64);
    fn read_into(&self, handle: u64, offset: u64, len: u64) -> *mut u8;
    fn issued(&self, handle: u64);
    fn reads_pending(&self, handle: u64) -> bool;
    fn release(&self, handle: u64);

    fn books(&self) -> &Books;
    fn warn(&self, w: Warn);
    fn fatal(&self, site: &str, what: &str) -> !;
}

/// The title's world: its functions at the table's offsets, the real layer.
struct Title(&'static At);

impl World for Title {
    fn class_table(&self) -> usize {
        self.0.global(self.0.m.globals.classes)
    }
    fn slot_table(&self) -> usize {
        // SAFETY: a pointer global of the title's image.
        unsafe { peek(self.0.global(self.0.m.globals.slots)) }
    }
    fn files(&self) -> usize {
        self.0.global(self.0.m.globals.files)
    }
    fn readback_hash(&self) -> u64 {
        self.0.m.globals.readback_hash
    }
    fn job_lists(&self) -> [usize; 3] {
        let g = &self.0.m.globals;
        [
            self.0.global(g.jobs_pending),
            self.0.global(g.jobs_reading),
            self.0.global(g.jobs_reading_tail),
        ]
    }
    fn pool_release(&self, bytes: u64) {
        self.0.call(self.0.m.calls.pool_release, &[bytes]);
    }
    fn round(&self, bytes: u64) -> u32 {
        self.0.call(self.0.m.calls.round_size, &[bytes]) as u32
    }
    fn name_hash(&self, texinfo: usize) -> u64 {
        self.0.call(self.0.m.calls.name_hash, &[texinfo as u64])
    }
    fn file_offset(&self, texinfo: usize, entry: u32) -> u64 {
        self.0.call(
            self.0.m.calls.file_offset,
            &[texinfo as u64, u64::from(entry)],
        )
    }
    fn file_object(&self, index: u8) -> u64 {
        self.0.call(self.0.m.calls.file_object, &[u64::from(index)])
    }
    fn read(&self, file: u64, at: u64, to: *mut u8, size: u64) {
        self.0
            .call(self.0.m.calls.read, &[file, at, to as u64, 0, size]);
    }
    fn issued_seq(&self) -> u64 {
        self.0.call(self.0.m.calls.issued_seq, &[])
    }
    fn create_texture(&self, owner: u64, desc: usize, handle: u64, view: u64) -> usize {
        let mut placement = Scratch::<48>::new();
        placement.put(0x10, handle);
        placement.put(0x18, view);
        let mut clear = Scratch::<16>::new();
        let args = [
            owner,
            desc as u64,
            1,
            2,
            placement.at() as u64,
            8,
            0,
            clear.at() as u64,
            0,
            0,
        ];
        self.0.call(self.0.m.calls.create_texture, &args) as usize
    }
    fn take_storage(&self, texture: usize, from: usize) {
        self.0
            .call(self.0.m.calls.take_storage, &[texture as u64, from as u64]);
    }
    fn release_ref(&self, texture: usize) {
        self.0.call(self.0.m.calls.release_ref, &[texture as u64]);
    }
    fn set_min_mip(&self, texture: usize, first: u32) {
        self.0.call(
            self.0.m.calls.set_min_mip,
            &[texture as u64, 2, u64::from(first)],
        );
    }
    fn slot_set_min_mip(&self, slot: u16, first: u32) {
        self.0.call(
            self.0.m.calls.slot_set_min_mip,
            &[u64::from(slot), u64::from(first)],
        );
    }
    fn level_bytes(&self, key: u32, entry: u32) -> u32 {
        self.0.call(
            self.0.m.calls.level_bytes,
            &[u64::from(key), u64::from(entry)],
        ) as u32
    }
    fn requested_bytes(&self, key: u32, slot: u16) -> u32 {
        self.0.call(
            self.0.m.calls.requested_bytes,
            &[u64::from(key), u64::from(slot)],
        ) as u32
    }
    fn push_free(&self, texinfo: usize) {
        self.0.call(self.0.m.calls.push_free, &[texinfo as u64]);
    }
    fn d3d_desc(&self, desc: usize, bind: u16) -> [u32; 14] {
        console_desc(self.0, desc, bind)
    }
    fn hand_out(&self, range: &layer::Range) -> u64 {
        layer::hand_out(range)
    }
    fn set_levels(&self, handle: u64, first: u32) {
        layer::set_levels(handle, first);
    }
    fn wants_reads(&self, handle: u64) -> bool {
        layer::wants_reads(handle)
    }
    fn not_read(&self, len: u64) {
        layer::not_read(len);
    }
    fn read_into(&self, handle: u64, offset: u64, len: u64) -> *mut u8 {
        layer::read_into(handle, offset, len)
    }
    fn issued(&self, handle: u64) {
        layer::issued(handle);
    }
    fn reads_pending(&self, handle: u64) -> bool {
        layer::reads_pending(handle)
    }
    fn release(&self, handle: u64) {
        layer::release(handle);
    }
    fn books(&self) -> &Books {
        &BOOKS
    }
    fn warn(&self, w: Warn) {
        warn(w, "");
    }
    fn fatal(&self, site: &str, what: &str) -> ! {
        fatal(site, what)
    }
}

/// The console's 56-byte resource description of the title description at
/// `desc`, as 14 words.
fn console_desc(a: &At, desc: usize, bind: u16) -> [u32; 14] {
    let mut out = Scratch::<64>::new();
    a.call(
        a.m.calls.d3d_desc,
        &[out.at() as u64, desc as u64, u64::from(bind), 1],
    );
    std::array::from_fn(|i| out.get::<u32>(4 * i))
}

fn texinfo_key(texinfo: usize) -> u32 {
    // SAFETY: the title's texinfo.
    unsafe { peek(texinfo) }
}

fn class_of<W: World>(w: &W, texinfo: usize) -> ClassView {
    ClassView(w.class_table() + 56 * (texinfo_key(texinfo) & 0xFFF) as usize)
}

fn slot_of<W: World>(w: &W, texinfo: usize) -> (Slot, u16) {
    // SAFETY: the title's texinfo.
    let index: u16 = unsafe { peek(texinfo + 6) };
    (Slot(w.slot_table() + 16 * usize::from(index)), index)
}

/// The memory field of a texture object.
fn memory_of(texture: usize) -> u64 {
    // SAFETY: a title texture object (or a test's fake).
    unsafe { peek(texture + 0x18) }
}

fn set_memory(texture: usize, value: u64) {
    // SAFETY: as `memory_of`.
    unsafe { poke(texture + 0x18, value) }
}

/// The content name of a texinfo, through the title's file records.
fn content_of<W: World>(w: &W, texinfo: usize) -> Option<layer::Content> {
    // SAFETY: the texinfo and the title's array of file record pointers.
    let record = unsafe {
        let index: u8 = peek(texinfo + 4);
        peek::<usize>(w.files() + 8 * usize::from(index))
    };
    content_at(record, texinfo)
}

/// Asks the layer for a handle of `kind` holding `class`'s levels from
/// entry `first` (spec 2.2). Returns the handle and the texinfo's name hash.
fn ask_handle<W: World>(
    w: &W,
    kind: layer::Kind,
    texinfo: usize,
    class: &ClassView,
    first: u32,
    size: u64,
) -> (u64, u64) {
    let desc = w.d3d_desc(class.0 + 8, 8);
    let hash = w.name_hash(texinfo);
    let range = layer::Range {
        kind,
        texinfo,
        class: class.read::<u64>(0),
        desc,
        first,
        size,
        cpu_read: hash == w.readback_hash(),
        shifted: handout_shifted(kind, &class.description(), first),
        content: content_of(w, texinfo),
    };
    let handle = w.hand_out(&range);
    if range.cpu_read {
        w.books().reader(handle);
    }
    (handle, hash)
}

/// A whole handle of rounded `size`, counted into `c` when it is small
/// (the shared blocks the title counted no longer exist).
fn ask_whole<W: World>(
    w: &W,
    texinfo: usize,
    class: &ClassView,
    first: u32,
    size: u32,
    c: &mut i32,
) -> (u64, u64) {
    let (handle, hash) = ask_handle(
        w,
        layer::Kind::Whole,
        texinfo,
        class,
        first,
        u64::from(size),
    );
    if small(size) {
        w.books().count(handle, size);
        *c = c.wrapping_add(size as i32);
    }
    (handle, hash)
}

/// Gives back a whole handle at rounded size `s`; the bytes to uncount.
fn give_back_whole<W: World>(w: &W, value: u64, s: u32) -> Option<u32> {
    let handle = layer::is_handle(value);
    let counted = if handle {
        w.books().uncount(value)
    } else {
        None
    };
    let (result, warning) = give_back_result(handle, counted, s);
    if let Some(x) = warning {
        w.warn(x);
    }
    if handle {
        w.books().forget_reader(value);
        w.release(value);
    }
    result
}

fn give_back_in_place<W: World>(w: &W, value: u64) {
    if !layer::is_handle(value) {
        w.warn(Warn::NotHandle);
        return;
    }
    w.books().forget_reader(value);
    w.release(value);
}

/// Frees a texture's in-place memory, if it has any.
fn free_in_place<W: World>(w: &W, texture: usize) {
    let memory = memory_of(texture);
    if memory != 0 {
        give_back_in_place(w, memory);
        set_memory(texture, 0);
    }
}

fn change_levels<W: World>(w: &W, value: u64, first: u32) {
    if layer::is_handle(value) {
        w.set_levels(value, first);
    } else {
        w.warn(Warn::NotHandle);
    }
}

fn to_pool<W: World>(w: &W, amount: u32) {
    if amount != 0 {
        w.pool_release(u64::from(amount));
    }
}

/// One storage read into a handle's open change (spec 2.3), or its count
/// as not read when the layer already has the levels.
fn storage_read<W: World>(w: &W, handle: u64, wants: bool, texinfo: usize, r: PlanRead) {
    if wants {
        let to = w.read_into(handle, r.offset, r.len);
        let at = w.file_offset(texinfo, r.entry).wrapping_add(r.extra);
        // SAFETY: the title's texinfo.
        let file = w.file_object(unsafe { peek::<u8>(texinfo + 4) });
        w.read(file, at, to, r.len);
    } else {
        w.not_read(r.len);
    }
}

/// The slot takes texture `x`: into its texture's storage, or as its
/// texture when it has none.
fn slot_takes<W: World>(w: &W, slot: &Slot, x: usize) {
    let t = slot.texture();
    if t != 0 {
        w.take_storage(t, x);
    } else {
        slot.set_texture(x);
        slot.set_resident(0);
    }
}

/// Visits a job's ring entries from its read index to its write index.
/// The bounds are read once, when the walk starts.
fn ring_walk(job: usize, mut visit: impl FnMut(usize)) {
    // SAFETY: the title's job and its ring.
    let (entries, capacity, mut i, end) = unsafe {
        let ring: usize = peek(job + 0x60);
        (
            peek::<usize>(ring),
            peek::<u32>(ring + 0x10),
            peek::<u32>(job + 0x68),
            peek::<u32>(job + 0x6C),
        )
    };
    while i != end {
        visit(entries + 16 * i as usize);
        i = i.wrapping_add(1);
        if i == capacity {
            i = 0;
        }
    }
}

fn entry_word(entry: usize) -> Word {
    // SAFETY: a job entry of the title's (or a test's fake).
    decode(unsafe { peek(entry) })
}
fn entry_memory(entry: usize) -> u64 {
    // SAFETY: as `entry_word`.
    unsafe { peek(entry + 8) }
}
fn set_entry_memory(entry: usize, value: u64) {
    // SAFETY: as `entry_word`.
    unsafe { poke(entry + 8, value) }
}

/// The residency update (spec 3.1): drops, pool counts, loads, then the
/// job moves from the pending list to the reading list.
fn residency_update<W: World>(w: &W, job: usize) -> u64 {
    let mut c: i32 = 0;
    ring_walk(job, |entry| {
        let s = entry_word(entry);
        let r = class_of(w, s.texinfo).whole_limit();
        if drops(s.held, s.wanted, r) {
            drop_levels(w, s.texinfo, entry, &mut c);
        }
    });
    // SAFETY: the title's job, here and below.
    let out: i32 = unsafe { peek(job + 0x7C) };
    if out < 0 {
        w.pool_release(out.wrapping_mul(-65536) as i64 as u64);
    }
    ring_walk(job, |entry| load(w, entry, &mut c));
    let pages_in: i32 = unsafe { peek(job + 0x78) };
    w.pool_release((pages_in.wrapping_shl(16) as i64 as u64).wrapping_sub(c as i64 as u64));
    unsafe { poke(job + 0x58, u64::MAX) };
    let [pending, head, tail] = w.job_lists();
    // SAFETY: the title's list globals and the jobs they name.
    unsafe {
        let popped: usize = peek(pending);
        poke(pending, peek::<u64>(popped));
        poke(job, 0u64);
        if peek::<u64>(head) != 0 {
            poke(peek::<usize>(tail), job as u64);
        } else {
            poke(head, job as u64);
        }
        poke(tail, job as u64);
    }
    let seq = w.issued_seq();
    unsafe { poke(job + 0x58, seq) };
    seq
}

/// The load pass for one entry (spec 3.1, load table).
fn load<W: World>(w: &W, entry: usize, c: &mut i32) {
    let s = entry_word(entry);
    let t = s.texinfo;
    let class = class_of(w, t);
    let (h, wn, r) = (s.held, s.wanted, class.whole_limit());
    let e = class.entry(u32::from(wn));
    let whole_bytes = u64::from(class.pages(e)) * 4096;
    match load_case(h, wn, r) {
        Load::L1 => {
            let size = w.round(whole_bytes);
            let (handle, _) = ask_whole(w, t, &class, e, size, c);
            set_entry_memory(entry, handle);
            let wants = w.wants_reads(handle);
            storage_read(
                w,
                handle,
                wants,
                t,
                PlanRead {
                    entry: e,
                    extra: 0,
                    offset: 0,
                    len: whole_bytes,
                },
            );
            w.issued(handle);
            slot_of(w, t).0.set_requested(wn);
        }
        Load::L2 => {}
        Load::L3 => {
            let size = w.round(whole_bytes);
            let (handle, hash) = ask_whole(w, t, &class, e, size, c);
            let full = class.full_bytes();
            let view = if full != 0 { full } else { size };
            let texture = w.create_texture(hash, class.0 + 8, handle, u64::from(view));
            if texture == 0 {
                w.fatal(
                    "residency_update",
                    "a whole mip texture could not be created (A1)",
                );
            }
            set_entry_memory(entry, texture as u64);
            commit(w, t, entry);
        }
        Load::L4 => {
            let full = class.full_bytes();
            let (handle, hash) = ask_handle(w, layer::Kind::InPlace, t, &class, e, u64::from(full));
            let view = full.wrapping_sub(u32::from(class.in_place_base()));
            let texture = w.create_texture(hash, class.0 + 8, handle, u64::from(view));
            if texture == 0 {
                w.fatal(
                    "residency_update",
                    "an in-place mip texture could not be created (A1)",
                );
            }
            set_entry_memory(entry, texture as u64);
            commit(w, t, entry);
        }
        Load::L5 => {
            let size = w.round(whole_bytes);
            let (handle, _) = ask_whole(w, t, &class, e, size, c);
            set_entry_memory(entry, handle);
            commit(w, t, entry);
        }
        Load::L6 => {
            let (handle, _) = ask_handle(
                w,
                layer::Kind::InPlace,
                t,
                &class,
                e,
                u64::from(class.full_bytes()),
            );
            set_entry_memory(entry, handle);
            commit(w, t, entry);
        }
        Load::L7 => commit(w, t, entry),
    }
}

/// Brings a slot to the entry's wanted levels (spec 3.3).
fn commit<W: World>(w: &W, texinfo: usize, entry: usize) {
    let s = entry_word(entry);
    let class = class_of(w, texinfo);
    let (slot, _) = slot_of(w, texinfo);
    let (h, wn, r) = (s.held, s.wanted, class.whole_limit());
    let memory = entry_memory(entry);
    let (handle, held) = match commit_case(h, wn, r) {
        Commit::C0 => {
            slot.set_texture(memory as usize);
            slot.set_resident(0);
            return;
        }
        Commit::C1 => {
            let handle = if memory == 0 {
                memory_of(slot.texture())
            } else if h != 0 {
                memory
            } else {
                let fresh = memory as usize;
                let handle = memory_of(fresh);
                slot_takes(w, &slot, fresh);
                handle
            };
            let e = class.entry(u32::from(wn));
            let len = u64::from(class.pages(e)) * 4096;
            let wants = w.wants_reads(handle);
            storage_read(
                w,
                handle,
                wants,
                texinfo,
                PlanRead {
                    entry: e,
                    extra: 0,
                    offset: 0,
                    len,
                },
            );
            w.issued(handle);
            return;
        }
        Commit::C2 => {
            slot_takes(w, &slot, memory as usize);
            (memory_of(slot.texture()), 0)
        }
        Commit::C3 => {
            let handle = memory_of(slot.texture());
            change_levels(w, handle, class.entry(u32::from(wn)));
            (handle, h)
        }
        Commit::C4 => (memory, 0),
    };
    // One answer for the whole change, asked after any level change.
    let wants = w.wants_reads(handle);
    for read in growth_reads(&class, held, wn, |e| w.level_bytes(texinfo_key(texinfo), e)) {
        storage_read(w, handle, wants, texinfo, read);
    }
    w.issued(handle);
}

/// Drops an entry's surplus levels (spec 3.4); whole bytes given back are
/// taken off the running count `c`.
fn drop_levels<W: World>(w: &W, texinfo: usize, entry: usize, c: &mut i32) {
    let s = entry_word(entry);
    let class = class_of(w, texinfo);
    let (slot, _) = slot_of(w, texinfo);
    let (h, wn, r) = (s.held, s.wanted, class.whole_limit());
    let keep = match drop_case(h, wn, r) {
        Drop::D0 => {
            let t = slot.texture();
            if slot.word() == 0 && t != 0 {
                w.release_ref(t);
                slot.set_texture(0);
                slot.set_resident(0);
            }
            return;
        }
        Drop::Abort => w.fatal(
            "residency_update",
            "a whole level set dropped to a non-zero level count (A2)",
        ),
        Drop::D1 => {
            let bytes = u64::from(class.pages(class.entry(u32::from(h)))) * 4096;
            let size = w.round(bytes);
            let t = slot.texture();
            if let Some(n) = give_back_whole(w, memory_of(t), size) {
                *c = c.wrapping_sub(n as i32);
            }
            set_memory(t, 0);
            entry_memory(entry) != 0 || slot.word() != 0
        }
        Drop::D2 => {
            let word = slot.word();
            let memory = entry_memory(entry);
            free_in_place(w, slot.texture());
            memory != 0 || word != 0
        }
        Drop::D3 => {
            let handle = memory_of(slot.texture());
            change_levels(w, handle, class.entry(u32::from(wn)));
            w.issued(handle);
            if slot.resident() > wn {
                slot.set_resident(wn);
            }
            return;
        }
    };
    let t = slot.texture();
    if keep {
        w.take_storage(t, 0);
        w.set_min_mip(t, 0);
    } else {
        w.release_ref(t);
        slot.set_texture(0);
    }
    slot.set_resident(0);
}

/// Release ready (spec 3.2): whether the old memory of an entry can go.
fn release_ready<W: World>(w: &W, key: u32, state: u64, old: u64) -> u64 {
    let class = ClassView(w.class_table() + 56 * (key & 0xFFF) as usize);
    let s = decode(state);
    let r = class.whole_limit();
    if s.held == 0 || (r < s.held && r < s.wanted) {
        return 1;
    }
    if !layer::is_handle(old) {
        w.warn(Warn::NotHandle);
        return 1;
    }
    u64::from(!w.reads_pending(old))
}

/// Drop ready (spec 3.2): whether the slot's levels can be dropped.
fn drop_ready<W: World>(w: &W, texinfo: usize, state: u64) -> u64 {
    let s = decode(state);
    let class = class_of(w, texinfo);
    let r = class.whole_limit();
    if (s.held == 0 && s.wanted == 0)
        || (r < s.held && class.slices() == 0)
        || (r >= s.held && s.wanted != 0)
    {
        return 1;
    }
    // Not checked: whether the title can call this with an empty slot (the
    // texture is read without a null check, as the title did).
    let memory = memory_of(slot_of(w, texinfo).0.texture());
    if !layer::is_handle(memory) {
        w.warn(Warn::NotHandle);
        return 1;
    }
    u64::from(!w.reads_pending(memory))
}

/// Swap in (spec 3.5): the new levels become the slot texture's.
fn swap_in<W: World>(w: &W, texinfo: usize, entry: usize) -> u64 {
    #[cfg(feature = "diagnostics")]
    let wanted = entry_word(entry).wanted;
    swap(w, texinfo, entry);
    #[cfg(feature = "diagnostics")]
    if texinfo != 0 {
        larp_hle::texevents::mips::swapped(texinfo, wanted);
    }
    0
}

fn swap<W: World>(w: &W, texinfo: usize, entry: usize) {
    let (slot, _) = slot_of(w, texinfo);
    let t = slot.texture();
    if t == 0 {
        return;
    }
    let s = entry_word(entry);
    let class = class_of(w, texinfo);
    let (h, wn, r) = (s.held, s.wanted, class.whole_limit());
    if swap_whole(h, wn, r) {
        let old = memory_of(t);
        let pages = class.pages(class.entry(u32::from(wn)));
        let pitch = swap_pitch(h, wn, r, pages, class.full_bytes(), class.in_place_base());
        set_memory(t, entry_memory(entry));
        // SAFETY: the slot's texture object.
        unsafe {
            let flags: u16 = peek(t + 0xC);
            poke(t + 0xC, (flags & 0xF000) | 0x400);
            poke(t + 8, pitch);
        }
        // The job gives the old memory back later (release levels), as is.
        set_entry_memory(entry, old);
        slot.pending().fetch_add(1, Ordering::SeqCst);
    } else {
        if slot.pending().load(Ordering::SeqCst) == 0 {
            slot.set_resident(wn);
        }
        set_entry_memory(entry, 0);
        slot.set_requested(wn);
    }
    if !class.late_view() || entry_memory(entry) == 0 {
        w.set_min_mip(t, shown(slot.requested(), slot.resident(), class.entries()));
    }
}

/// Release levels (spec 3.6): an entry's old memory goes after its swap.
fn release_levels<W: World>(w: &W, texinfo: usize, entry: usize) -> u64 {
    let s = entry_word(entry);
    let class = class_of(w, texinfo);
    let (slot, index) = slot_of(w, texinfo);
    let (h, wn, r) = (s.held, s.wanted, class.whole_limit());
    let old_entry = class.entry(u32::from(h));
    match release_case(h, wn, r) {
        Release::Nothing => {}
        Release::Whole => {
            slot.set_requested(wn);
            // The test sees the count after this decrement.
            if slot
                .pending()
                .fetch_sub(1, Ordering::SeqCst)
                .wrapping_sub(1)
                == 0
            {
                slot.set_resident(wn);
                let first = shown(slot.requested(), slot.resident(), class.entries());
                if class.late_view() {
                    w.set_min_mip(slot.texture(), first);
                } else {
                    w.slot_set_min_mip(index, first);
                }
            }
            let size = w.round(u64::from(class.pages(old_entry)) * 4096);
            let result = give_back_whole(w, entry_memory(entry), size);
            to_pool(w, release_amount(result, size));
        }
        Release::InPlaceToWhole => {
            slot.set_requested(wn);
            if slot
                .pending()
                .fetch_sub(1, Ordering::SeqCst)
                .wrapping_sub(1)
                == 0
            {
                slot.set_resident(wn);
                w.slot_set_min_mip(
                    index,
                    shown(slot.requested(), slot.resident(), class.entries()),
                );
            }
            let pages = u32::from(class.offset(old_entry)) + u32::from(class.pages(old_entry));
            let bytes = pages.wrapping_mul(4096).wrapping_add(0xFFFF) & 0x3FFF_0000;
            give_back_in_place(w, entry_memory(entry));
            w.pool_release(u64::from(bytes));
        }
    }
    0
}

/// Slot free memory (spec 3.7): a slot's texture loses its memory.
fn slot_free_memory<W: World>(w: &W, texinfo: usize, field: usize) -> usize {
    // SAFETY: the address of the slot's texture field.
    let texture: usize = unsafe { peek(field) };
    // Not checked: whether the title calls this with no texture (the
    // memory field is read without a null check, as the title did).
    if memory_of(texture) != 0 {
        let class = class_of(w, texinfo);
        let (slot, index) = slot_of(w, texinfo);
        if in_place_at_free(slot.requested(), class.whole_limit()) {
            free_in_place(w, texture);
        } else {
            let size = w.round(u64::from(w.requested_bytes(texinfo_key(texinfo), index)));
            let result = give_back_whole(w, memory_of(texture), size);
            set_memory(texture, 0);
            to_pool(w, release_amount(result, size));
        }
    }
    // SAFETY: as above.
    unsafe { poke(field, 0u64) };
    w.push_free(texinfo);
    texture
}

// ===========================================================================
// Texture addresses and views (spec 1.5, 4, 5, 6).
// ===========================================================================

/// The address the title knows a texture by: its resource object's GPU
/// address, else its memory field. A handle passes unchanged.
///
/// # Safety
/// `texture` is a live title texture object.
unsafe fn texture_address(texture: usize) -> u64 {
    unsafe {
        let object: usize = peek(texture + 0x20);
        if object != 0 {
            let vtable: usize = peek(object);
            call(peek::<usize>(vtable + 0x58), &[object as u64])
        } else {
            peek(texture + 0x18)
        }
    }
}

/// The texture's live loaded handle, if its address is one.
///
/// # Safety
/// `texture` is 0 or a live title texture object.
unsafe fn loaded_of(texture: usize) -> Option<u64> {
    if texture == 0 {
        return None;
    }
    let address = unsafe { texture_address(texture) };
    (layer::is_handle(address) && layer::is_loaded(address)).then_some(address)
}

/// Whether a texture has a resource object of its own.
///
/// # Safety
/// `texture` is a live title texture object.
unsafe fn tracked(a: &At, texture: usize) -> bool {
    unsafe {
        peek::<u16>(texture + 0x12).wrapping_sub(1) < peek::<u16>(a.global(a.m.globals.tracked))
    }
}

/// The texture's GPU address (spec 4).
///
/// # Safety
/// `texture` is a live title texture object.
unsafe fn gpu_address(texture: usize) -> u64 {
    let address = unsafe { texture_address(texture) };
    if layer::is_handle(address) && !layer::is_loaded(address) {
        warn(Warn::AddressOfHandle, "");
    }
    address
}

/// Makes a view from the resource description and view words: through the
/// layer when the texture's address is a handle, else through the title's
/// placed view (spec 5.1). The title's placed view never sees a handle.
fn placed_view(a: &At, resource: usize, words: usize, slot: u64, address: u64) -> u64 {
    let c = &a.m.calls;
    if layer::is_handle(address) {
        // SAFETY: the blocks are this module's, 56 and 64 bytes; the slot is
        // the title's.
        unsafe {
            layer::view(
                resource as *const [u32; 14],
                words as *const [u32; 16],
                slot,
            )
        };
        a.call(c.publish_record, &[slot, 0])
    } else {
        a.call(c.create_placed_srv, &[resource as u64, words as u64, slot])
    }
}

/// The view writer (spec 5).
///
/// # Safety
/// The title's view object, live texture and parameter block.
unsafe fn write_view(view: usize, texture: usize, params: usize) -> u64 {
    let a = at();
    let c = &a.m.calls;
    let mut slot = Scratch::<16>::new();
    a.call(c.view_alloc, &[slot.at() as u64]);
    let slot = slot.get::<u64>(0);
    // SAFETY: by the contract, throughout.
    unsafe {
        poke(view + 0x18, slot);
        let d = TexDesc::at(texture + 0x38);
        let p: [u8; 0x1C] = peek(params);
        let format = if p[0x1A] != 0 { p[0x1A] } else { d.format };
        let mut desc = [0u8; 40];
        put_u32(&mut desc, 8, mapping_word(get_u32(&p, 0)));
        let Some(format) = plane_format(d.format, p[0x18], format) else {
            return 0;
        };
        put_u32(&mut desc, 0, u32::from(format));
        let clamp = get_u32(&p, 0x14) as f32;
        let Some(dimension) = view_dimension(p[0x19], d.dim, d.multisample, d.array, d.flags_b)
        else {
            return 0;
        };
        fill_union(&mut desc, dimension, &p, format, clamp);
        let alias = if p[0x1B] == 1 {
            peek::<u8>(texture + 0x4B)
        } else {
            0
        };
        let mut desc_block = Scratch::<48>::new();
        if alias != 0 {
            put_u32(&mut desc, 0, u32::from(alias));
        } else if tracked(a, texture) {
            desc_block.0[..40].copy_from_slice(&desc);
            a.call(
                c.create_srv,
                &[peek::<u64>(texture + 0x20), desc_block.at() as u64, slot],
            );
            return 1;
        }
        desc_block.0[..40].copy_from_slice(&desc);
        let address = texture_address(texture);
        let mut words = Scratch::<64>::new();
        a.call(c.view_desc, &[words.at() as u64, desc_block.at() as u64]);
        finish_words(&mut words.0, address, d.flags_b);
        let mut resource = Scratch::<64>::new();
        if alias != 0 {
            if layer::is_handle(peek(texture + 0x18)) {
                warn(Warn::ViewOfHandle, "");
            }
            let object: usize = peek(texture + 0x20);
            let vtable: usize = peek(object);
            call(
                peek::<usize>(vtable + 0x50),
                &[object as u64, resource.at() as u64],
            );
            resource.put(0x20, u32::from(alias));
            let flags = resource.get::<u8>(0x30) & 0xFA;
            resource.put(0x30, flags);
        } else {
            let bind: u16 = peek(texture + 0xE);
            a.call(
                c.d3d_desc,
                &[
                    resource.at() as u64,
                    texture as u64 + 0x38,
                    u64::from(bind),
                    1,
                ],
            );
        }
        placed_view(a, resource.at(), words.at(), slot, address);
    }
    1
}

/// The view level rewrite (spec 6).
///
/// # Safety
/// The title's view object, with its live texture.
unsafe fn rewrite_view(view: usize, first: u64, mode: u64) -> u64 {
    let a = at();
    let c = &a.m.calls;
    // SAFETY: by the contract, throughout.
    unsafe {
        let texture: usize = peek(view + 8);
        let slot: u64 = peek(view + 0x18);
        let d = TexDesc::at(texture + 0x38);
        let object: u64 = peek(texture + 0x20);
        let facts = Facts {
            tracked: tracked(a, texture),
            has_resource: object != 0,
            memory_is_handle: layer::is_handle(peek(texture + 0x18)),
        };
        let r = rewrite_desc(&d, first as u32, mode as u32, facts);
        let mut desc = Scratch::<48>::new();
        desc.0[..40].copy_from_slice(&r.desc);
        if !r.shifted && facts.tracked {
            return a.call(c.create_srv, &[object, desc.at() as u64, slot]);
        }
        let address = texture_address(texture);
        let mut words = Scratch::<64>::new();
        a.call(c.view_desc, &[words.at() as u64, desc.at() as u64]);
        finish_words(&mut words.0, address, d.flags_b);
        let mut resource = Scratch::<64>::new();
        let bind: u16 = peek(texture + 0xE);
        a.call(
            c.d3d_desc,
            &[
                resource.at() as u64,
                texture as u64 + 0x38,
                u64::from(bind),
                1,
            ],
        );
        if r.shifted {
            let block: &mut [u8; 56] = (&mut resource.0[..56]).try_into().expect("56 bytes");
            shift_resource(block, r.first);
        }
        placed_view(a, resource.at(), words.at(), slot, address)
    }
}

// ===========================================================================
// CPU readers of texels (spec 7, 8, 9).
// ===========================================================================

/// The title's names of the eight CPU sampler view fills (for log lines).
const FILL_NAMES: [&str; 8] = [
    "tex_cpu_view_fill_rgba8_256x128_q",
    "tex_cpu_view_fill_heightmap_bc7_q",
    "tex_cpu_view_fill_watersystemheightmap_q",
    "tex_cpu_view_fill_efc05bbf_q",
    "tex_cpu_view_fill_9eaefcc6_q",
    "tex_cpu_view_fill_98d5b7cd_q",
    "tex_cpu_view_fill_f8abfe2d_q",
    "tex_cpu_view_fill_230beef4_q",
];

/// Lays an image out into `to` and warns once when the measures disagree.
fn lay_out_for(who: &str, image: &layer::CpuImage, to: &mut [u8], m: Measures) {
    if lay_out(image, to, m) {
        warn(Warn::LoadedImage, who);
    }
}

/// The measures a layout object of the title's shape (or this module's)
/// gives at +32, +36, +40 and +44.
///
/// # Safety
/// `layout` is a live layout object.
unsafe fn layout_measures(layout: usize) -> Measures {
    unsafe {
        Measures {
            row: peek(layout + 32),
            slice: peek(layout + 36),
            rows: peek(layout + 40),
            depth: peek(layout + 44),
        }
    }
}

/// The calling thread's static TLS block of the title made, by the title's
/// own TLS index global (lookup A of spec 7.3).
///
/// # Safety
/// Called on a title thread after `install`.
unsafe fn make_title_tls(a: &At) {
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
    };
    unsafe {
        let index: u32 = peek(a.global(a.m.globals.tls_index));
        let block: usize = peek(array + 8 * index as usize);
        // A block not made yet is made, as a block whose flag byte is 0.
        if block == 0 || peek::<u8>(block + 8) == 0 {
            a.call(a.m.calls.tls_init, &[]);
        }
    }
}

/// The once-reader (spec 7.3): one streamed texture's level 0 read by the
/// CPU into a title table, once per session.
///
/// # Safety
/// Called by the title in place of its own reader, after `install`.
unsafe fn readback_once() {
    let a = at();
    let c = &a.m.calls;
    let g = &a.m.globals;
    // SAFETY: the title's globals and the objects they name, throughout.
    unsafe {
        if peek::<u8>(a.global(g.readback_done)) != 0 {
            return;
        }
        let dict: u32 = peek(a.global(g.readback_dict));
        if a.call(c.dict_ready, &[u64::from(dict)]) as u8 == 0 {
            return;
        }
        let texture = a.call(c.texture_by_hash, &[u64::from(dict), g.readback_hash]) as usize;
        poke(a.global(g.readback_texture), texture as u64);
        if texture == 0 {
            return;
        }
        let handle = memory_of(texture);
        if !layer::is_handle(handle) {
            warn(Warn::Reader, "");
            return;
        }
        if !BOOKS.is_reader(handle) {
            warn(Warn::Reader, "");
        }
        let Some(image) = layer::cpu_image(handle) else {
            if NO_IMAGE.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::debug!("mips: the once-reader's texture has no plain image yet");
            }
            return;
        };
        let item = a.call(c.readback_item, &[texture as u64]) as usize;
        poke(a.global(g.readback_item), item as u64);
        if item == 0 {
            return;
        }
        make_title_tls(a);
        let width = u32::from(peek::<u16>(item + 8));
        let height = u32::from(peek::<u16>(item + 0xA));
        let depth = if peek::<u8>(item + 0xE) == 3 {
            u32::from(peek::<u16>(item + 0xC)).max(1)
        } else {
            1
        };
        let format: u8 = peek(item + 0xF);
        let layout: usize = peek(item + 0x38);
        let measures = if is_block_format(format) {
            let bits = a.call(c.bits_per_element, &[u64::from(format)]) as u32;
            Some(block_measures(bits, width, height))
        } else if layout != 0
            && peek::<usize>(peek::<usize>(layout) + 24) == a.base + c.linear_offset
        {
            let row = peek::<u32>(layout + 48).wrapping_mul(width);
            Some((
                row,
                height,
                peek::<u32>(layout + 32),
                peek::<u32>(layout + 36),
            ))
        } else {
            None
        };
        let fits = image.width == width && image.height == height && image.depth == depth;
        match measures {
            Some((row, rows, pitch, slice)) if fits => {
                if image.row_bytes != row || image.rows != rows || pitch < row {
                    warn(Warn::ReaderImage, "");
                }
                let mut buffer = vec![0u8; reader_buffer_len(row, rows, pitch, slice, depth)];
                let copy = image.row_bytes.min(row) as usize;
                for z in 0..depth as usize {
                    for y in 0..rows.min(image.rows) as usize {
                        let from = (z * image.rows as usize + y) * image.row_bytes as usize;
                        let into = slice as usize * z + pitch as usize * y;
                        if from + copy > image.bytes.len() || into + copy > buffer.len() {
                            continue;
                        }
                        buffer[into..into + copy].copy_from_slice(&image.bytes[from..from + copy]);
                    }
                }
                poke(item + 0x18, buffer.as_ptr() as u64);
                poke(item + 0x4A, 1u8);
                let block = crate::hooks::title_tls_block();
                let state: usize = peek(block + 0x12A8);
                poke(state + 0x121A4, 1u8);
                let reader: usize = peek(peek::<usize>(item));
                let table = a.global(g.readback_table);
                for x in 0..width {
                    for y in 0..height {
                        let mut out = Scratch::<16>::new();
                        let args = [
                            item as u64,
                            out.at() as u64,
                            u64::from(x),
                            u64::from(y),
                            0,
                            0,
                            0,
                            2,
                            0,
                        ];
                        call(reader, &args);
                        let at = table + 16 * column_index(x, y, height) as usize;
                        std::ptr::copy_nonoverlapping(out.0.as_ptr(), at as *mut u8, 16);
                    }
                }
                drop(buffer);
                finish_reader(a, item);
                tracing::debug!(
                    "mips: the once-reader read {width}x{height} after {} calls with no image",
                    NO_IMAGE.load(Ordering::Relaxed)
                );
            }
            _ => {
                warn(Warn::ReaderImage, "");
                finish_reader(a, item);
            }
        }
    }
}

/// The once-reader's end: the item freed, the reader done for the session.
///
/// # Safety
/// As `readback_once`.
unsafe fn finish_reader(a: &At, item: usize) {
    let c = &a.m.calls;
    unsafe {
        make_title_tls(a);
        a.call(c.item_free_dest, &[item as u64]);
        a.call(c.item_free, &[item as u64]);
        poke(a.global(a.m.globals.readback_item), 0u64);
        poke(a.global(a.m.globals.readback_done), 1u8);
    }
}

/// A CPU sampler view's fill (spec 7.4).
///
/// # Safety
/// Called by the title in place of fill `i`, after `install`.
unsafe fn fill(i: usize) {
    let a = at();
    let c = &a.m.calls;
    let f = &a.m.fills[i];
    let view = a.base + f.view;
    // SAFETY: the title's view, globals and textures, throughout.
    unsafe {
        if peek::<u64>(view + 8) != 0 {
            return;
        }
        let (texture, swizzle) = match f.texture {
            ViewTexture::Global(g) => {
                let t: usize = peek(a.base + g);
                if t == 0 {
                    return;
                }
                (t, t)
            }
            ViewTexture::Getter {
                call: getter,
                thrice: true,
            } => {
                if a.call(getter, &[]) == 0 {
                    return;
                }
                let t = a.call(getter, &[]) as usize;
                let s = a.call(getter, &[]) as usize;
                if t == 0 {
                    return;
                }
                (t, s)
            }
            ViewTexture::Getter {
                call: getter,
                thrice: false,
            } => {
                let t = a.call(getter, &[]) as usize;
                if t == 0 {
                    return;
                }
                (t, t)
            }
        };
        let swizzled = peek::<u8>(swizzle + 0x40) == 9;
        let width: u16 = peek(texture + 0x38);
        let height: u16 = peek(texture + 0x3A);
        let (entry, view_height) = match f.layout {
            ViewLayout::Fixed(e) => (e, height),
            ViewLayout::ByHeight {
                height: h,
                at: tall,
                otherwise,
            } => {
                if height == h {
                    (tall, h)
                } else {
                    (otherwise, height)
                }
            }
        };
        let title_layout: usize =
            peek(a.global(a.m.globals.view_layouts) + 8 * (entry + 10 * usize::from(swizzled)));
        let size = u64::from(view_height) << 32 | u64::from(width);
        let (layout, texels) = match loaded_of(texture) {
            Some(handle) => loaded_view(texture, handle, title_layout, FILL_NAMES[i]),
            None => (
                title_layout,
                a.call(
                    c.cpu_address_of,
                    &[memory_of(texture), peek::<u64>(texture + 0x20)],
                ),
            ),
        };
        poke(view + 24, layout as u64);
        poke(view + 16, size);
        // The address goes last: a reader that sees it sees the rest.
        std::sync::atomic::fence(Ordering::Release);
        std::ptr::write_volatile((view + 8) as *mut u64, texels);
    }
}

/// A plain image of a loaded texture's level for a CPU sampler view, and a
/// layout of this module's for it. The image lives for the process.
///
/// # Safety
/// A live loaded texture; `title_layout` 0 or a title layout object.
unsafe fn loaded_view(texture: usize, handle: u64, title_layout: usize, who: &str) -> (usize, u64) {
    unsafe {
        let level = if title_layout != 0 {
            peek::<u32>(title_layout + 20)
        } else {
            warn(Warn::ViewLayout, who);
            0
        };
        let mut block = Scratch::<32>::new();
        std::ptr::copy_nonoverlapping((texture + 0x38) as *const u8, block.0.as_mut_ptr(), 14);
        block.0[14] = (peek::<u16>(texture + 0x10) & 3) as u8;
        block.put(16, level);
        block.put(24, u32::from(peek::<u16>(texture + 0xE)));
        let layout = plain_layout(block.at());
        let m = layout_measures(layout);
        if title_layout != 0
            && (
                peek::<u32>(title_layout + 32),
                peek::<u32>(title_layout + 40),
            ) != (m.row, m.rows)
        {
            warn(Warn::ViewLayout, who);
        }
        let Some(image) = layer::level_image(handle, level) else {
            fatal(who, "a loaded texture's level has no plain image (A3)")
        };
        let plain: u64 = peek(layout + 56);
        let mut buffer = vec![0u8; plain as usize].into_boxed_slice();
        lay_out_for(who, &image, &mut buffer, m);
        let texels = buffer.as_ptr() as u64;
        lock(&VIEW_IMAGES).push(buffer);
        (layout, texels)
    }
}

/// Gives a readback item of a loaded texture the plain image of its level,
/// in memory the item owns (spec 7.5).
///
/// # Safety
/// `item` was just made by the title's item maker for loaded `handle`.
unsafe fn give_item_image(a: &At, item: usize, handle: u64, site: &str) {
    let c = &a.m.calls;
    unsafe {
        if peek::<u64>(item + 0x50) != 0 {
            warn(Warn::LoadedCopy, site);
        }
        let layout: usize = peek(item + 0x38);
        if layout == 0 || peek::<usize>(layout) != a.global(a.m.globals.layout_vtable) {
            fatal(
                site,
                "a readback item has no layout object of the title's (A4)",
            );
        }
        let plain_size: usize = peek(peek::<usize>(layout) + 56);
        let size = call(plain_size, &[layout as u64]) as u32;
        poke(item + 0x24, size);
        let to = a.call(c.new16, &[u64::from(size)]) as usize;
        if to == 0 {
            fatal(site, "no memory for a readback item's image (A5)");
        }
        let level: u32 = peek(item + 0x40);
        let Some(image) = layer::level_image(handle, level) else {
            fatal(site, "a loaded texture's level has no plain image (A6)")
        };
        std::ptr::write_bytes(to as *mut u8, 0, size as usize);
        let target = std::slice::from_raw_parts_mut(to as *mut u8, size as usize);
        lay_out_for(site, &image, target, layout_measures(layout));
        a.call(c.item_free_source, &[item as u64]);
        poke(item + 0x18, to as u64);
        if peek::<u32>(item + 0x24) == 0 {
            poke(item + 0x24, a.call(c.plain_size, &[item as u64 + 8]) as u32);
        }
        poke(item + 0x4A, 1u8);
        poke(item + 0x49, 1u8);
    }
}

/// The block cache of a texture's level 0 (spec 7.5).
///
/// # Safety
/// A live title texture.
unsafe fn bc_level0(texture: usize) -> u64 {
    let a = at();
    let c = &a.m.calls;
    unsafe {
        let cache = a.call(c.new16, &[0x4508]) as usize;
        let handle = loaded_of(texture);
        let copy_out = u64::from(handle.is_none());
        let item = a.call(c.readback_sync_level, &[texture as u64, 0, copy_out]) as usize;
        if let Some(h) = handle
            && item != 0
        {
            give_item_image(a, item, h, "bc_level0");
        }
        poke(cache, item as u64);
        if !is_block_format(peek(texture + 0x3F)) {
            fatal("bc_level0", "the texture is not of a block format (A7)");
        }
        std::ptr::write_bytes((cache + 0x4008) as *mut u8, 0xFF, 0x400);
        std::ptr::write_bytes((cache + 0x4408) as *mut u8, 0, 0x100);
        cache as u64
    }
}

/// A wind entry's level caches (spec 7.5).
///
/// # Safety
/// The title's wind entry.
unsafe fn wind_levels(entry: usize) -> u64 {
    let a = at();
    let c = &a.m.calls;
    unsafe {
        let texture: usize = peek(entry + 0xD0);
        let array = entry + 0xD8;
        if texture == 0 || peek::<u32>(array + 4) != 0 {
            return texture as u64;
        }
        let mut levels = 1u32;
        if peek::<u8>(entry + 0xB9) == 1 {
            levels = u32::from(peek::<u8>(texture + 0x42));
            if levels == 0 {
                poke(array + 4, 0u32);
                return texture as u64;
            }
        }
        let from = if peek::<u32>(array) < levels {
            a.call(c.array_reserve, &[array as u64, u64::from(levels)]);
            // Not checked: whether the reserve can change the count (0 here).
            peek::<u32>(array + 4)
        } else {
            0
        };
        let items: usize = peek(array + 8);
        for i in from..levels {
            poke(items + 8 * i as usize, 0u64);
        }
        poke(array + 4, levels);
        let handle = loaded_of(texture);
        for level in 0..levels {
            let cache = a.call(c.new16, &[0x1010]) as usize;
            if cache != 0 {
                let current: u64 = peek(entry + 0xD0);
                let item = a.call(c.readback_sync_level, &[current, u64::from(level), 0]) as usize;
                if let Some(h) = handle
                    && item != 0
                {
                    give_item_image(a, item, h, "wind_levels");
                }
                for tag in 0..256 {
                    let t = cache + 16 * tag;
                    poke(t, 0xFFFF_FFFFu32);
                    poke(t + 4, 0xDEAD_BEEF_DEAD_BEEFu64);
                    poke(t + 12, 0u16);
                }
                poke(cache + 0x1008, item as u64);
                poke(cache + 0x1000, 0x100u32);
            }
            poke(items + 8 * level as usize, cache as u64);
        }
        items as u64
    }
}

/// The colour ramp's texel address (spec 8): a plain image of level 0 for
/// a loaded texture, the title's own answer otherwise.
///
/// # Safety
/// The title's arguments of `tex_cpu_address_of_q`.
unsafe fn ramp_address(memory: u64, resource: usize) -> u64 {
    let a = at();
    let c = &a.m.calls;
    let handle = if resource != 0 {
        // SAFETY: the title's resource object.
        unsafe {
            call(
                peek::<usize>(peek::<usize>(resource) + 0x58),
                &[resource as u64],
            )
        }
    } else {
        memory
    };
    if !(layer::is_handle(handle) && layer::is_loaded(handle)) {
        warn(Warn::RampTexture, "");
        return a.call(c.cpu_address_of, &[memory, resource as u64]);
    }
    if let Some(image) = read_lock(&RAMP_IMAGES).get(&handle) {
        return image.as_ptr() as u64;
    }
    let Some(image) = layer::level_image(handle, 0) else {
        warn(Warn::RampTexture, "");
        return 0;
    };
    // The ramp reads format 0x1C only, four bytes a texel.
    let row = a.call(c.row_pitch, &[u64::from(image.width), 0x1C, 0]) as u32;
    let m = Measures {
        row,
        slice: row.wrapping_mul(image.rows),
        rows: image.rows,
        depth: 1,
    };
    let mut buffer = vec![0u8; m.slice as usize].into_boxed_slice();
    lay_out_for("colour ramp", &image, &mut buffer, m);
    // First in wins: a thread that built the same image uses the kept one.
    let mut images = write_lock(&RAMP_IMAGES);
    images.entry(handle).or_insert(buffer).as_ptr() as u64
}

/// The rebuilt start of a loaded texture's memory, at least `need` bytes
/// where the texture has them.
fn rows_memory(handle: u64, need: usize) -> Arc<[u8]> {
    if let Some(bytes) = read_lock(&ROWS_MEMORY).get(&handle)
        && cache_fits(bytes.len(), need)
    {
        return bytes.clone();
    }
    let Some(bytes) = layer::memory_start(handle, need) else {
        fatal(
            "rows_from_memory",
            "a loaded texture's memory could not be rebuilt (A13)",
        )
    };
    let bytes: Arc<[u8]> = bytes.into();
    let mut cache = write_lock(&ROWS_MEMORY);
    match cache.get(&handle) {
        Some(kept) if kept.len() >= bytes.len() => kept.clone(),
        _ => {
            cache.insert(handle, bytes.clone());
            bytes
        }
    }
}

/// Rows from memory (spec 9): an archetype's rows of dwords, read from the
/// memory of the first suitable texture of its drawable.
///
/// # Safety
/// The title's archetype extension object.
unsafe fn rows_from_memory(object: usize) {
    let a = at();
    let c = &a.m.calls;
    const SITE: &str = "rows_from_memory";
    // SAFETY: the title's object, its drawable and textures, throughout.
    unsafe {
        let archetype: u64 = peek(object + 8);
        if archetype == 0 {
            return;
        }
        let drawable = a.call(c.archetype_drawable, &[archetype]) as usize;
        if drawable == 0 {
            return;
        }
        let list = peek::<usize>(peek::<usize>(drawable + 0x10) + 0x30) & !7;
        let rows_at: usize = peek(object + 0x28);
        for r in 0..peek::<u32>(object + 0x24) as usize {
            let row = rows_at + 16 * r;
            poke(row + 4, 0u32);
            let values: u64 = peek(row + 8);
            if values != 0 {
                a.call(c.free, &[values]);
            }
            poke(row, 0u32);
            poke(row + 8, 0u64);
        }
        poke(object + 0x24, 0u32);
        if list == 0 {
            return;
        }
        let default_view: u64 = peek(a.global(a.m.globals.default_view));
        let mut i = 0;
        let texture = loop {
            let t: usize = peek(list + 8 * i);
            if t == 0 {
                return;
            }
            if peek::<u64>(t + 0x28) != default_view
                && memory_of(t) != 0
                && rows_shape(peek(t + 0x38)).0 != 0
            {
                break t;
            }
            i += 1;
        };
        let (rows, row_len) = rows_shape(peek(texture + 0x38));
        if peek::<u32>(object + 0x20) < rows {
            let room = a.call(c.alloc_aligned, &[8, u64::from(rows) * 16]);
            if peek::<u32>(object + 0x24) != 0 {
                fatal(
                    SITE,
                    "the object still has rows after they were cleared (A8)",
                );
            }
            let old: u64 = peek(object + 0x28);
            if old != 0 {
                a.call(c.free, &[old]);
            }
            poke(object + 0x28, room);
            poke(object + 0x20, rows);
        }
        let rows_at: usize = peek(object + 0x28);
        if rows_at == 0 {
            fatal(SITE, "no memory for the rows (A9)");
        }
        std::ptr::write_bytes(rows_at as *mut u8, 0, rows as usize * 16);
        poke(object + 0x24, rows);
        let memory = memory_of(texture);
        let loaded = if layer::is_handle(memory) {
            if !layer::is_loaded(memory) {
                fatal(
                    SITE,
                    "the rows' texture memory is a streamed-mip handle (A10)",
                );
            }
            Some(rows_memory(memory, 4 * rows as usize * row_len as usize))
        } else {
            None
        };
        for r in 0..rows {
            // The row length follows the width as it stands for each row.
            let (_, row_len) = rows_shape(peek(texture + 0x38));
            let start = (row_len.wrapping_mul(r).wrapping_mul(4) / 4) as usize;
            let values = match &loaded {
                Some(bytes) => {
                    let get = |i: usize| {
                        bytes
                            .get(4 * i..4 * i + 4)
                            .map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")))
                    };
                    match read_row(get, start, row_len as usize) {
                        Some(v) => v,
                        None => fatal(SITE, "a row reads past the rebuilt loaded memory (A11)"),
                    }
                }
                None => {
                    let get = |i: usize| Some(peek::<u32>(memory as usize + 4 * i));
                    read_row(get, start, row_len as usize).unwrap_or_default()
                }
            };
            let n = values.len() as u32;
            let kept = if n > 0 {
                let kept = a.call(c.alloc_aligned, &[4, u64::from(n) * 4]);
                if kept == 0 {
                    fatal(SITE, "no memory for a row's values (A12)");
                }
                std::ptr::copy_nonoverlapping(values.as_ptr(), kept as *mut u32, values.len());
                kept
            } else {
                0
            };
            let row = rows_at + 16 * r as usize;
            poke(row + 4, 0u32);
            let old: u64 = peek(row + 8);
            if old != 0 {
                a.call(c.free, &[old]);
            }
            poke(row, n);
            poke(row + 4, n);
            poke(row + 8, kept);
        }
    }
}

// ===========================================================================
// Loaded textures (spec 10).
// ===========================================================================

/// A loaded texture placed (spec 10.1): its bytes go to the layer under a
/// loaded handle, its resource and view are made at the handle.
///
/// # Safety
/// The title's arguments of its loaded texture's place constructor.
unsafe fn init_loaded(texture: usize, map: usize) -> usize {
    let a = at();
    let c = &a.m.calls;
    const SITE: &str = "init_loaded";
    // SAFETY: by the contract, throughout.
    unsafe {
        a.call(c.place_base, &[texture as u64, map as u64]);
        poke(texture, a.global(a.m.globals.loaded_vtable) as u64);
        let bind: u16 = peek(texture + 0xE);
        if a.call(c.needs_state_track, &[u64::from(bind)]) as u8 != 0 {
            let d = TexDesc::at(texture + 0x38);
            let slices = if d.dim == 3 { 1 } else { u64::from(d.array) };
            a.call(
                c.alloc_state_track,
                &[texture as u64, u64::from(d.levels), slices, u64::from(bind)],
            );
        }
        let size =
            u32::from(peek::<u16>(texture + 0xC) & 0xFFF).wrapping_mul(peek::<u32>(texture + 8));
        let levels: u8 = peek(texture + 0x42);
        // The title's plain size reads the count from the texture: each
        // candidate is written before it is measured.
        let cut = level_cut(levels, size, |n| {
            poke(texture + 0x42, n);
            a.call(c.plain_size, &[texture as u64 + 0x38]) as u32
        });
        poke(texture + 0x42, cut);
        let memory = memory_of(texture);
        let handle = if memory == 0 || layer::is_handle(memory) {
            warn(Warn::LoadedMemory, "");
            None
        } else {
            let desc = console_desc(a, texture + 0x38, bind);
            Some(layer::hand_out_loaded(&layer::Loaded {
                texture,
                desc,
                memory: memory as usize,
                size: u64::from(size),
            }))
        };
        let mut placement = Scratch::<48>::new();
        placement.put(0x10, handle.unwrap_or(memory));
        placement.put(0x18, u64::from(size));
        let created = a.call(
            c.create_resource,
            &[texture as u64, placement.at() as u64, 0, 0],
        ) as u8
            != 0;
        // Before acting on the result: the layer frees a handle nothing names.
        if let Some(h) = handle {
            layer::field_names(h, memory_of(texture) == h);
        }
        if !created {
            fatal(
                SITE,
                "the loaded texture's resource could not be created (A14)",
            );
        }
        let view: usize = peek(texture + 0x28);
        a.call(c.view_init, &[view as u64]);
        let d = TexDesc::at(texture + 0x38);
        poke(view + 8, texture as u64);
        poke(
            view + 0x10,
            loaded_view_kind(d.dim, d.multisample, d.array, d.flags_b),
        );
        poke(view + 0x12, 0xFFFF_FFFFu32);
        poke(view + 0x16, 0xFFFFu16);
        let mut params = Scratch::<32>::new();
        std::ptr::copy_nonoverlapping(
            a.global(a.m.globals.view_params_all) as *const u8,
            params.0.as_mut_ptr().add(4),
            16,
        );
        params.put(0x14, 0u64);
        params.put(0, u32::from(peek::<u16>(texture + 0x4C)));
        let mut packed = Scratch::<16>::new();
        a.call(
            c.view_params_clamp,
            &[texture as u64, packed.at() as u64, params.at() as u64],
        );
        if write_view(view, texture, params.at()) == 0 {
            fatal(SITE, "the loaded texture's view could not be written (A15)");
        }
    }
    texture
}

/// A texture released (spec 10.2), for every texture of the title's.
///
/// # Safety
/// A live title texture.
unsafe fn release(texture: usize) -> u64 {
    let a = at();
    let c = &a.m.calls;
    // SAFETY: by the contract, throughout.
    unsafe {
        let memory = memory_of(texture);
        if peek::<u8>(texture + 0x44) & 0x40 != 0 && memory != 0 {
            fatal("release", "a texture of flag A 0x40 still has memory (A16)");
        }
        let object: u64 = peek(texture + 0x20);
        let address = if peek::<u16>(texture + 0x10) & 4 != 0 {
            gpu_address(texture)
        } else {
            0
        };
        // Not checked: whether the address call can change the flags; they
        // are read again after it.
        let flags: u16 = peek(texture + 0x10);
        let mut parts = Scratch::<32>::new();
        parts.put(0, object);
        parts.put(8, address);
        parts.put(0x10, peek::<u32>(texture + 0x14));
        parts.put(0x14, (flags & 3) as u8);
        parts.put(0x15, ((flags >> 6) & 1) as u8);
        let private = if peek::<u8>(texture + 0xE) & 0x40 != 0 {
            flags & 4 != 0
        } else {
            let mut node = peek::<usize>(texture + 0x30) & !7;
            let mut private = true;
            while node != 0 {
                let q: usize = peek(node);
                if q & 7 == 2 {
                    private = peek::<u8>(node + 0x11) == 0xFF;
                    break;
                }
                node = q & !7;
            }
            private
        };
        if private && peek::<u8>(texture + 0x45) & 4 != 0 {
            let address = a.call(c.cpu_address_of, &[memory, object]);
            let virtual_free: usize = peek(a.global(a.m.globals.virtual_free));
            call(virtual_free, &[address, 0, 0x8000]);
        }
        a.call(c.release_parts, &[parts.at() as u64]);
        poke(texture + 0x20, 0u64);
        if layer::is_handle(memory) && layer::is_loaded(memory) {
            layer::field_names(memory, false);
            write_lock(&RAMP_IMAGES).remove(&memory);
            write_lock(&ROWS_MEMORY).remove(&memory);
        }
    }
    0
}

// ===========================================================================
// The title's entry points (spec 12.2): Windows x64, 64-bit arguments.
// ===========================================================================

extern "system" fn hook_residency_update(job: usize) -> u64 {
    residency_update(&Title(at()), job)
}
extern "system" fn hook_release_levels(texinfo: usize, entry: usize) -> u64 {
    release_levels(&Title(at()), texinfo, entry)
}
extern "system" fn hook_release_ready(key: u64, state: u64, old: u64) -> u64 {
    release_ready(&Title(at()), key as u32, state, old)
}
extern "system" fn hook_drop_ready(texinfo: usize, state: u64) -> u64 {
    drop_ready(&Title(at()), texinfo, state)
}
extern "system" fn hook_swap_in(texinfo: usize, entry: usize) -> u64 {
    swap_in(&Title(at()), texinfo, entry)
}
extern "system" fn hook_slot_free_memory(texinfo: usize, field: usize) -> u64 {
    slot_free_memory(&Title(at()), texinfo, field) as u64
}
extern "system" fn hook_gpu_address(texture: usize) -> u64 {
    // SAFETY: the title's texture, for its own call.
    unsafe { gpu_address(texture) }
}
extern "system" fn hook_write_view(view: usize, texture: usize, params: usize) -> u64 {
    // SAFETY: the title's arguments.
    unsafe { write_view(view, texture, params) }
}
extern "system" fn hook_rewrite_view(view: usize, first: u64, mode: u64) -> u64 {
    // SAFETY: the title's arguments.
    unsafe { rewrite_view(view, first, mode) }
}
extern "system" fn hook_readback_once() -> u64 {
    // SAFETY: called by the title in place of its reader.
    unsafe { readback_once() };
    0
}
extern "system" fn hook_init_loaded(texture: usize, map: usize) -> u64 {
    // SAFETY: the title's arguments.
    unsafe { init_loaded(texture, map) as u64 }
}
extern "system" fn hook_release(texture: usize) -> u64 {
    // SAFETY: the title's texture.
    unsafe { release(texture) }
}
extern "system" fn hook_bc_level0(texture: usize) -> u64 {
    // SAFETY: the title's texture.
    unsafe { bc_level0(texture) }
}
extern "system" fn hook_wind_levels(entry: usize) -> u64 {
    // SAFETY: the title's wind entry.
    unsafe { wind_levels(entry) }
}
extern "system" fn hook_rows_from_memory(object: usize) {
    // SAFETY: the title's object.
    unsafe { rows_from_memory(object) }
}
extern "system" fn hook_fill<const I: usize>() -> u64 {
    // SAFETY: called by the title in place of fill `I`.
    unsafe { fill(I) };
    0
}
extern "system" fn hook_ramp_address(memory: u64, resource: usize) -> u64 {
    // SAFETY: the title's arguments.
    unsafe { ramp_address(memory, resource) }
}
extern "system" fn hook_ramp_layout(block: usize) -> usize {
    // SAFETY: the title's description block.
    unsafe { plain_layout(block) }
}

fn addr_of(f: *const ()) -> usize {
    f as usize
}

/// The 23 replaced functions in install order: the 15 named ones, then the
/// eight fills in table order. Each with the hook that replaces it.
fn replacements(m: &'static Mips) -> Vec<(&'static str, &'static Function, usize)> {
    let mut list = vec![
        (
            "residency_update",
            &m.residency_update,
            addr_of(hook_residency_update as *const ()),
        ),
        (
            "release_levels",
            &m.release_levels,
            addr_of(hook_release_levels as *const ()),
        ),
        (
            "release_ready",
            &m.release_ready,
            addr_of(hook_release_ready as *const ()),
        ),
        (
            "drop_ready",
            &m.drop_ready,
            addr_of(hook_drop_ready as *const ()),
        ),
        ("swap_in", &m.swap_in, addr_of(hook_swap_in as *const ())),
        (
            "slot_free_memory",
            &m.slot_free_memory,
            addr_of(hook_slot_free_memory as *const ()),
        ),
        (
            "gpu_address",
            &m.gpu_address,
            addr_of(hook_gpu_address as *const ()),
        ),
        (
            "write_view",
            &m.write_view,
            addr_of(hook_write_view as *const ()),
        ),
        (
            "rewrite_view",
            &m.rewrite_view,
            addr_of(hook_rewrite_view as *const ()),
        ),
        (
            "readback_once",
            &m.readback_once,
            addr_of(hook_readback_once as *const ()),
        ),
        (
            "init_loaded",
            &m.init_loaded,
            addr_of(hook_init_loaded as *const ()),
        ),
        ("release", &m.release, addr_of(hook_release as *const ())),
        (
            "bc_level0",
            &m.bc_level0,
            addr_of(hook_bc_level0 as *const ()),
        ),
        (
            "wind_levels",
            &m.wind_levels,
            addr_of(hook_wind_levels as *const ()),
        ),
        (
            "rows_from_memory",
            &m.rows_from_memory,
            addr_of(hook_rows_from_memory as *const ()),
        ),
    ];
    let fills = [
        addr_of(hook_fill::<0> as *const ()),
        addr_of(hook_fill::<1> as *const ()),
        addr_of(hook_fill::<2> as *const ()),
        addr_of(hook_fill::<3> as *const ()),
        addr_of(hook_fill::<4> as *const ()),
        addr_of(hook_fill::<5> as *const ()),
        addr_of(hook_fill::<6> as *const ()),
        addr_of(hook_fill::<7> as *const ()),
    ];
    for (i, hook) in fills.into_iter().enumerate() {
        list.push((FILL_NAMES[i], &m.fills[i].function, hook));
    }
    list
}

/// Compares every entry and both call sites against the image before
/// anything is written. `read(rva, n)` gives the image's bytes.
fn check_image(m: &'static Mips, read: impl Fn(usize, usize) -> Vec<u8>) -> Result<(), String> {
    for (name, f, _) in replacements(m) {
        if read(f.rva, f.entry.len()) != f.entry {
            return Err(format!(
                "{name} at title+{:#x} is not the code the table names (mips): nothing was replaced",
                f.rva
            ));
        }
    }
    for (name, site) in [
        ("ramp_address", &m.ramp_address),
        ("ramp_layout", &m.ramp_layout),
    ] {
        if read(site.rva, 5) != site.bytes {
            return Err(format!(
                "the call at title+{:#x} ({name}) is not the code the table names (mips): nothing was replaced",
                site.rva
            ));
        }
    }
    Ok(())
}

/// Replaces mip streaming's functions that name memory, and the colour
/// ramp's two calls, in the image at `base`. All or none: every entry and
/// both call sites are compared before the first is written; a failure to
/// write after that stops the run, since half-replaced streaming would hand
/// a handle to title code.
///
/// Call before any title thread runs: after `crate::hooks::stream_pager`,
/// before `crate::hooks::streamed_final` and `crate::copyback::install`
/// (the copy-back's own documentation asks for that order; why is not
/// checked).
pub fn install(blake3_hex: &str, base: usize) -> Result<(), String> {
    let Some(m) = larp_game::mips::mips(blake3_hex) else {
        return Err("no table of mip streaming's functions for this build (mips): the layer serves mip levels only \
                    under handles, so the title's own streaming cannot run"
            .into());
    };
    // SAFETY: the image is mapped at `base`; each compared range lies in it.
    check_image(m, |rva, n| unsafe {
        std::slice::from_raw_parts((base + rva) as *const u8, n).to_vec()
    })?;
    let _ = AT.set(At { m, base });
    let sites = [
        (
            "ramp_address",
            &m.ramp_address,
            addr_of(hook_ramp_address as *const ()),
        ),
        (
            "ramp_layout",
            &m.ramp_layout,
            addr_of(hook_ramp_layout as *const ()),
        ),
    ];
    for (name, site, hook) in sites {
        // SAFETY: compared above; no title code runs yet.
        match unsafe { larp_loader::call_site(base + site.rva, &site.bytes, hook) } {
            Ok(()) => tracing::debug!(
                "hook: the call at title+{:#x} ({name}) goes to this module (mips)",
                site.rva
            ),
            Err(e) => panic!(
                "the call at title+{:#x} ({name}) not redirected after it was compared: {e}",
                site.rva
            ),
        }
    }
    for (name, f, hook) in replacements(m) {
        // SAFETY: as above.
        match unsafe { larp_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (mips)", f.rva),
            Err(e) => panic!(
                "{name} at title+{:#x} not replaced after its entry was compared: {e}; streaming would be half replaced",
                f.rva
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    // ---- fake title memory -------------------------------------------------

    /// Zeroed, 8-aligned title memory of `bytes` bytes, kept alive by the box.
    fn block(bytes: usize) -> Box<[u64]> {
        vec![0u64; bytes.div_ceil(8)].into_boxed_slice()
    }
    fn addr(b: &[u64]) -> usize {
        b.as_ptr() as usize
    }
    fn set<T>(at: usize, v: T) {
        unsafe { poke(at, v) }
    }
    fn get<T: Copy>(at: usize) -> T {
        unsafe { peek(at) }
    }

    /// A class record: `d` the level-entry bits, R and flags.
    struct ClassSpec {
        key: u32,
        d: u32,
        offsets: [u16; 4],
        pages: [u16; 4],
        slices: u16,
        stride: u16,
        full: u32,
        base: u16,
    }
    fn write_class(at: usize, c: &ClassSpec) {
        set(at, c.key);
        set(at + 4, c.d);
        for i in 0..4 {
            set(at + 24 + 2 * i, c.offsets[i]);
            set(at + 32 + 2 * i, c.pages[i]);
        }
        set(at + 40, c.slices);
        set(at + 42, c.stride);
        set(at + 44, c.full);
        set(at + 48, c.base);
    }
    /// D with E base `e`, whole limit `r` and the late-view flag.
    fn d_bits(e: u32, r: u32, late: bool) -> u32 {
        e | r << 24 | if late { 0x0800_0000 } else { 0 }
    }
    fn state(h: u8, w: u8, texinfo: usize) -> u64 {
        u64::from(h) | u64::from(w) << 61 | texinfo as u64
    }

    // ---- a fake world for the streaming functions --------------------------

    #[derive(Debug, Clone, PartialEq)]
    enum Ev {
        Pool(u64),
        HandOut {
            kind: layer::Kind,
            first: u32,
            size: u64,
            shifted: bool,
            cpu_read: bool,
            handle: u64,
        },
        Release(u64),
        SetLevels(u64, u32),
        Wants(u64),
        ReadInto {
            handle: u64,
            offset: u64,
            len: u64,
        },
        Read {
            file_offset: u64,
            size: u64,
        },
        NotRead(u64),
        Issued(u64),
        TakeStorage(usize, usize),
        ReleaseRef(usize),
        SetMinMip(usize, u32),
        SlotSetMinMip(u16, u32),
        Create {
            owner: u64,
            handle: u64,
            view: u64,
        },
        PushFree(usize),
    }

    struct Fake {
        classes: usize,
        slots: usize,
        files: usize,
        lists: [usize; 3],
        hash: u64,
        books: Books,
        events: RefCell<Vec<Ev>>,
        warns: RefCell<Vec<Warn>>,
        next: Cell<u64>,
        wants: Cell<bool>,
        pending: Cell<bool>,
        level_bytes: Cell<u32>,
        requested: Cell<u32>,
        level_bytes_calls: RefCell<Vec<(u32, u32)>>,
        requested_bytes_calls: RefCell<Vec<(u32, u16)>>,
        scratch: RefCell<Vec<Box<[u64]>>>,
        _files_mem: Box<[u64]>,
    }

    impl Fake {
        fn new(classes: usize, slots: usize, lists: [usize; 3]) -> Fake {
            let files_mem = block(8 * 256);
            Fake {
                classes,
                slots,
                files: addr(&files_mem),
                _files_mem: files_mem,
                lists,
                hash: 0xABCD,
                books: Books::default(),
                events: RefCell::new(Vec::new()),
                warns: RefCell::new(Vec::new()),
                next: Cell::new(1),
                wants: Cell::new(true),
                pending: Cell::new(false),
                level_bytes: Cell::new(0x0002_1234),
                requested: Cell::new(0x2_0000),
                level_bytes_calls: RefCell::new(Vec::new()),
                requested_bytes_calls: RefCell::new(Vec::new()),
                scratch: RefCell::new(Vec::new()),
            }
        }
        fn ev(&self, e: Ev) {
            self.events.borrow_mut().push(e);
        }
        fn events(&self) -> Vec<Ev> {
            self.events.borrow().clone()
        }
        fn pools(&self) -> Vec<u64> {
            self.events()
                .into_iter()
                .filter_map(|e| if let Ev::Pool(b) = e { Some(b) } else { None })
                .collect()
        }
        fn keep(&self, b: Box<[u64]>) -> usize {
            let a = addr(&b);
            self.scratch.borrow_mut().push(b);
            a
        }
    }

    impl World for Fake {
        fn class_table(&self) -> usize {
            self.classes
        }
        fn slot_table(&self) -> usize {
            self.slots
        }
        fn files(&self) -> usize {
            self.files
        }
        fn readback_hash(&self) -> u64 {
            self.hash
        }
        fn job_lists(&self) -> [usize; 3] {
            self.lists
        }
        fn pool_release(&self, bytes: u64) {
            self.ev(Ev::Pool(bytes));
        }
        fn round(&self, bytes: u64) -> u32 {
            ((bytes + 0xFFF) & !0xFFF) as u32
        }
        fn name_hash(&self, texinfo: usize) -> u64 {
            texinfo as u64 ^ 0x5A5A
        }
        fn file_offset(&self, _texinfo: usize, entry: u32) -> u64 {
            u64::from(entry) * 0x10_0000
        }
        fn file_object(&self, index: u8) -> u64 {
            u64::from(index) + 0x900
        }
        fn read(&self, _file: u64, at: u64, _to: *mut u8, size: u64) {
            self.ev(Ev::Read {
                file_offset: at,
                size,
            });
        }
        fn issued_seq(&self) -> u64 {
            77
        }
        fn create_texture(&self, owner: u64, _desc: usize, handle: u64, view: u64) -> usize {
            self.ev(Ev::Create {
                owner,
                handle,
                view,
            });
            let t = block(0x50);
            set(addr(&t) + 0x18, handle);
            self.keep(t)
        }
        fn take_storage(&self, texture: usize, from: usize) {
            self.ev(Ev::TakeStorage(texture, from));
            if from != 0 {
                let m: u64 = get(from + 0x18);
                set(texture + 0x18, m);
            }
        }
        fn release_ref(&self, texture: usize) {
            self.ev(Ev::ReleaseRef(texture));
        }
        fn set_min_mip(&self, texture: usize, first: u32) {
            self.ev(Ev::SetMinMip(texture, first));
        }
        fn slot_set_min_mip(&self, slot: u16, first: u32) {
            self.ev(Ev::SlotSetMinMip(slot, first));
        }
        fn level_bytes(&self, key: u32, entry: u32) -> u32 {
            self.level_bytes_calls.borrow_mut().push((key, entry));
            self.level_bytes.get()
        }
        fn requested_bytes(&self, key: u32, slot: u16) -> u32 {
            self.requested_bytes_calls.borrow_mut().push((key, slot));
            self.requested.get()
        }
        fn push_free(&self, texinfo: usize) {
            self.ev(Ev::PushFree(texinfo));
        }
        fn d3d_desc(&self, _desc: usize, _bind: u16) -> [u32; 14] {
            [0; 14]
        }
        fn hand_out(&self, r: &layer::Range) -> u64 {
            let handle = layer::HANDLE | self.next.get();
            self.next.set(self.next.get() + 1);
            self.ev(Ev::HandOut {
                kind: r.kind,
                first: r.first,
                size: r.size,
                shifted: r.shifted,
                cpu_read: r.cpu_read,
                handle,
            });
            handle
        }
        fn set_levels(&self, handle: u64, first: u32) {
            self.ev(Ev::SetLevels(handle, first));
        }
        fn wants_reads(&self, handle: u64) -> bool {
            self.ev(Ev::Wants(handle));
            self.wants.get()
        }
        fn not_read(&self, len: u64) {
            self.ev(Ev::NotRead(len));
        }
        fn read_into(&self, handle: u64, offset: u64, len: u64) -> *mut u8 {
            self.ev(Ev::ReadInto {
                handle,
                offset,
                len,
            });
            8 as *mut u8
        }
        fn issued(&self, handle: u64) {
            self.ev(Ev::Issued(handle));
        }
        fn reads_pending(&self, _handle: u64) -> bool {
            self.pending.get()
        }
        fn release(&self, handle: u64) {
            self.ev(Ev::Release(handle));
        }
        fn books(&self) -> &Books {
            &self.books
        }
        fn warn(&self, w: Warn) {
            self.warns.borrow_mut().push(w);
        }
        fn fatal(&self, site: &str, what: &str) -> ! {
            panic!("fatal {site}: {what}")
        }
    }

    /// One texinfo, one class, a slot table of 4, in fake memory.
    struct Scene {
        _class_mem: Box<[u64]>,
        _slot_mem: Box<[u64]>,
        _ti_mem: Box<[u64]>,
        classes: usize,
        slots: usize,
        texinfo: usize,
    }
    fn scene(c: &ClassSpec, slot_index: u16) -> Scene {
        let class_mem = block(56 * 2);
        let classes = addr(&class_mem);
        write_class(classes, c);
        let slot_mem = block(16 * 4);
        let slots = addr(&slot_mem);
        let ti_mem = block(8);
        let texinfo = addr(&ti_mem);
        set(texinfo, c.key);
        set(texinfo + 4, 3u8);
        set(texinfo + 6, slot_index);
        Scene {
            _class_mem: class_mem,
            _slot_mem: slot_mem,
            _ti_mem: ti_mem,
            classes,
            slots,
            texinfo,
        }
    }
    fn slot_at(s: &Scene, i: usize) -> usize {
        s.slots + 16 * i
    }
    fn texture_with(memory: u64) -> Box<[u64]> {
        let t = block(0x50);
        set(addr(&t) + 0x18, memory);
        t
    }
    fn entry_with(s: u64, memory: u64) -> Box<[u64]> {
        let e = block(16);
        set(addr(&e), s);
        set(addr(&e) + 8, memory);
        e
    }

    // ---- 1. state word ------------------------------------------------------

    #[test]
    fn state_word_decodes_edges() {
        let w = decode(0xE000_0000_0000_0007 | 0x1234_5678_9AB8);
        assert_eq!((w.held, w.wanted, w.texinfo), (7, 7, 0x1234_5678_9AB8));
        // T drops the low three bits and the top three.
        let w = decode(u64::MAX);
        assert_eq!(w.texinfo, 0x1FFF_FFFF_FFFF_FFF8);
        assert_eq!((w.held, w.wanted), (7, 7));
        let w = decode(0x2000_0000_0000_0010);
        assert_eq!((w.held, w.wanted, w.texinfo), (0, 1, 0x10));
    }

    // ---- 2. class decoding --------------------------------------------------

    #[test]
    fn class_decodes_entries_limit_and_late_view() {
        let m = block(56);
        let at = addr(&m);
        let spec = ClassSpec {
            key: 5,
            d: d_bits(3, 2, true),
            offsets: [0, 1, 2, 3],
            pages: [4, 5, 6, 7],
            slices: 6,
            stride: 9,
            full: 0x12_3456,
            base: 0x200,
        };
        write_class(at, &spec);
        let c = ClassView(at);
        assert_eq!(c.entries(), 3);
        assert_eq!(c.whole_limit(), 2);
        assert!(c.late_view());
        assert_eq!(c.entry(1), 2);
        assert_eq!(c.entry(3), 0);
        assert_eq!(c.entry(4), u32::MAX, "entry(k) wraps in 32 bits");
        assert_eq!((c.offset(1), c.pages(2)), (1, 6));
        assert_eq!(
            (c.slices(), c.stride(), c.full_bytes(), c.in_place_base()),
            (6, 9, 0x12_3456, 0x200)
        );
        // A key at or above 0x1000_0000 adds one entry.
        set(at, 0x1000_0000u32);
        set(at + 4, d_bits(3, 0, false));
        assert_eq!(c.entries(), 4);
        assert!(!c.late_view());
        assert_eq!(c.whole_limit(), 0);
        set(at, 0x0FFF_FFFFu32);
        assert_eq!(c.entries(), 3);
        assert_eq!(entry_count(0x1000_0000, 7), 8);
    }

    // ---- 3. shown -----------------------------------------------------------

    #[test]
    fn shown_takes_the_smaller_count_and_15_for_none() {
        assert_eq!(shown(3, 2, 4), 2);
        assert_eq!(shown(1, 5, 4), 3);
        assert_eq!(shown(0, 5, 4), 15);
        assert_eq!(shown(5, 0, 4), 15);
        assert_eq!(shown(2, 2, 2), 0);
    }

    // ---- 4. small -----------------------------------------------------------

    #[test]
    fn small_is_not_a_multiple_of_64k() {
        assert!(!small(0x1_0000));
        assert!(small(0x1_0001));
        assert!(small(0xF000));
        assert!(!small(0));
        assert!(!small(0x30_0000));
    }

    // ---- 5. give-back table -------------------------------------------------

    #[test]
    fn give_back_table_pure() {
        assert_eq!(
            give_back_result(false, None, 0x1000),
            (None, Some(Warn::NotHandle))
        );
        assert_eq!(
            give_back_result(true, Some(0x1000), 0x1000),
            (Some(0x1000), None)
        );
        assert_eq!(
            give_back_result(true, Some(0x2000), 0x1000),
            (Some(0x2000), Some(Warn::SmallCount))
        );
        assert_eq!(
            give_back_result(true, None, 0x1000),
            (Some(0x1000), Some(Warn::SmallCount))
        );
        assert_eq!(give_back_result(true, None, 0x2_0000), (None, None));
    }

    #[test]
    fn give_back_against_a_fake_layer() {
        let f = Fake::new(0, 0, [0; 3]);
        let h = layer::HANDLE | 9;
        // Not a handle: the layer is not called.
        assert_eq!(give_back_whole(&f, 0x1234_0000, 0x1000), None);
        assert!(f.events().is_empty());
        assert_eq!(f.warns.borrow().as_slice(), &[Warn::NotHandle]);
        // Counted at s.
        f.books.count(h, 0x1000);
        f.books.reader(h);
        assert_eq!(give_back_whole(&f, h, 0x1000), Some(0x1000));
        assert!(
            f.books.counted(h).is_none() && !f.books.is_reader(h),
            "forgotten"
        );
        // Counted at another size.
        f.books.count(h, 0x3000);
        assert_eq!(give_back_whole(&f, h, 0x1000), Some(0x3000));
        // Not counted, small; not counted, not small.
        assert_eq!(give_back_whole(&f, h, 0x1000), Some(0x1000));
        assert_eq!(give_back_whole(&f, h, 0x2_0000), None);
        assert_eq!(f.events(), vec![Ev::Release(h); 4]);
        assert_eq!(
            f.warns.borrow().as_slice(),
            &[Warn::NotHandle, Warn::SmallCount, Warn::SmallCount]
        );
        // In place: not a handle warns; a handle is released, nothing counted.
        give_back_in_place(&f, 0x55);
        give_back_in_place(&f, h);
        assert_eq!(f.events().last(), Some(&Ev::Release(h)));
        assert_eq!(release_amount(None, 0x1000), 0);
        assert_eq!(release_amount(None, 0x2_0000), 0x2_0000);
        assert_eq!(release_amount(Some(0x3000), 0x2_0000), 0x3000);
    }

    // ---- 6. pool accounting over a residency update -------------------------

    /// A job of `states.len()` entries in a ring of capacity 4 from index 2.
    struct JobScene {
        _job: Box<[u64]>,
        _ring: Box<[u64]>,
        entries: Box<[u64]>,
        _lists: Box<[u64]>,
        job: usize,
        lists: [usize; 3],
    }
    fn job_scene(
        states: &[u64],
        pages_in: i32,
        pages_out: i32,
        next_job: u64,
        reading_head: u64,
    ) -> JobScene {
        let entries = block(16 * 4);
        let ring = block(0x18);
        set(addr(&ring), addr(&entries));
        set(addr(&ring) + 0x10, 4u32);
        let job = block(0x80);
        let j = addr(&job);
        set(j, next_job);
        set(j + 0x60, addr(&ring));
        let read = 2u32;
        set(j + 0x68, read);
        set(j + 0x6C, (read + states.len() as u32) % 4);
        set(j + 0x78, pages_in);
        set(j + 0x7C, pages_out);
        for (i, s) in states.iter().enumerate() {
            let at = addr(&entries) + 16 * ((read as usize + i) % 4);
            set(at, *s);
        }
        let lists_mem = block(24);
        let l = addr(&lists_mem);
        set(l, j as u64); // pending list head: this job
        set(l + 8, reading_head);
        set(l + 16, reading_head);
        JobScene {
            _job: job,
            _ring: ring,
            entries,
            _lists: lists_mem,
            job: j,
            lists: [l, l + 8, l + 16],
        }
    }

    #[test]
    fn residency_update_counts_small_whole_hand_outs() {
        // E = 3, R = 1: one level stays whole; entry(1) = 2 has 1 page.
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 1, false),
            offsets: [0; 4],
            pages: [0, 0, 1, 0],
            slices: 1,
            stride: 0,
            full: 0x8000,
            base: 0,
        };
        let s = scene(&spec, 1);
        let st = state(1, 1, s.texinfo);
        let js = job_scene(&[st, st], 3, -2, 0xDDDD_0000, 0);
        let f = Fake::new(s.classes, s.slots, js.lists);
        let seq = residency_update(&f, js.job);
        assert_eq!(seq, 77);
        // Pages out first (-(-2) x 64 KiB), then pages in x 64 KiB - C.
        assert_eq!(f.pools(), vec![2 * 0x1_0000, 3 * 0x1_0000 - 2 * 0x1000]);
        // Each entry holds a counted whole handle.
        let e0: u64 = get(addr(&js.entries) + 16 * 2 + 8);
        let e1: u64 = get(addr(&js.entries) + 16 * 3 + 8);
        assert!(layer::is_handle(e0) && layer::is_handle(e1) && e0 != e1);
        assert_eq!(f.books.counted(e0), Some(0x1000));
        // L1: one read of the page from entry(1) = 2, then issued; requested = 1.
        let ev = f.events();
        let i = ev
            .iter()
            .position(|e| matches!(e, Ev::HandOut { .. }))
            .unwrap();
        assert_eq!(
            &ev[i..i + 5],
            &[
                Ev::HandOut {
                    kind: layer::Kind::Whole,
                    first: 2,
                    size: 0x1000,
                    shifted: false,
                    cpu_read: false,
                    handle: e0
                },
                Ev::Wants(e0),
                Ev::ReadInto {
                    handle: e0,
                    offset: 0,
                    len: 0x1000
                },
                Ev::Read {
                    file_offset: 2 * 0x10_0000,
                    size: 0x1000
                },
                Ev::Issued(e0),
            ]
        );
        assert_eq!(get::<u8>(slot_at(&s, 1) + 12), 1);
        // The job: stamped, popped from pending, appended to reading.
        assert_eq!(get::<u64>(js.job + 0x58), 77);
        assert_eq!(get::<u64>(js.lists[0]), 0xDDDD_0000);
        assert_eq!(get::<u64>(js.job), 0);
        assert_eq!(get::<u64>(js.lists[1]), js.job as u64);
        assert_eq!(get::<u64>(js.lists[2]), js.job as u64);
    }

    #[test]
    fn residency_update_appends_after_the_reading_tail() {
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 0, false),
            offsets: [0; 4],
            pages: [0; 4],
            slices: 1,
            stride: 0,
            full: 0,
            base: 0,
        };
        let s = scene(&spec, 0);
        let tail = block(0x80);
        let js = job_scene(&[], 0, 0, 0, addr(&tail) as u64);
        let f = Fake::new(s.classes, s.slots, js.lists);
        residency_update(&f, js.job);
        // No entries: X = 0 - 0 is still sent.
        assert_eq!(f.pools(), vec![0]);
        assert_eq!(get::<u64>(addr(&tail)), js.job as u64);
        assert_eq!(get::<u64>(js.lists[1]), addr(&tail) as u64);
        assert_eq!(get::<u64>(js.lists[2]), js.job as u64);
    }

    #[test]
    fn release_levels_whole_returns_the_counted_amount() {
        // RL1: H = 1, W = 0, R = 1.
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 1, false),
            offsets: [0; 4],
            pages: [0, 0, 1, 0],
            slices: 1,
            stride: 0,
            full: 0,
            base: 0,
        };
        let s = scene(&spec, 2);
        let tex = texture_with(0);
        let slot = slot_at(&s, 2);
        set(slot, addr(&tex) as u64);
        set(slot + 11, 1u8); // pending
        set(slot + 14, 3u8); // resident
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        let h = layer::HANDLE | 40;
        f.books.count(h, 0x1000);
        let e = entry_with(state(1, 0, s.texinfo), h);
        assert_eq!(release_levels(&f, s.texinfo, addr(&e)), 0);
        assert_eq!(get::<u8>(slot + 11), 0);
        assert_eq!(
            get::<u8>(slot + 14),
            0,
            "resident = W after the last pending swap"
        );
        assert_eq!(get::<u8>(slot + 12), 0);
        assert_eq!(
            f.events(),
            vec![Ev::SlotSetMinMip(2, 15), Ev::Release(h), Ev::Pool(0x1000)]
        );
        // Not counted, not small: s itself.
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        set(s.classes + 32 + 2 * 2, 16u16); // 16 pages = 64 KiB
        set(slot + 11, 2u8);
        release_levels(&f, s.texinfo, addr(&e));
        assert_eq!(
            f.events(),
            vec![Ev::Release(h), Ev::Pool(0x1_0000)],
            "pending still 1: no min-mip"
        );
    }
    #[test]
    fn release_levels_in_place_to_whole_always_releases_b() {
        // RL2: H = 2, W = 1, R = 1; entry(2) = 1 at 3 pages, 2 pages long.
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 1, true),
            offsets: [0, 3, 0, 0],
            pages: [0, 2, 0, 0],
            slices: 1,
            stride: 0,
            full: 0,
            base: 0,
        };
        let s = scene(&spec, 0);
        let tex = texture_with(0);
        let slot = slot_at(&s, 0);
        set(slot, addr(&tex) as u64);
        set(slot + 11, 1u8);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        let h = layer::HANDLE | 41;
        let e = entry_with(state(2, 1, s.texinfo), h);
        release_levels(&f, s.texinfo, addr(&e));
        assert_eq!(get::<u8>(slot + 14), 1);
        // Late view or not, RL2 uses the slot's min-mip setter.
        assert_eq!(
            f.events(),
            vec![Ev::SlotSetMinMip(0, 2), Ev::Release(h), Ev::Pool(0x1_0000)]
        );
        // b = 0 is still sent.
        set(s.classes + 24 + 2, 0u16);
        set(s.classes + 32 + 2, 0u16);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        set(slot + 11, 1u8);
        release_levels(&f, s.texinfo, addr(&e));
        assert_eq!(f.pools(), vec![0]);
    }

    #[test]
    fn slot_free_memory_amounts() {
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 1, false),
            offsets: [0; 4],
            pages: [0; 4],
            slices: 1,
            stride: 0,
            full: 0,
            base: 0,
        };
        let s = scene(&spec, 3);
        let slot = slot_at(&s, 3);
        let h = layer::HANDLE | 42;
        // Whole (requested 1, R 1): requested bytes rounded, not small.
        let tex = texture_with(h);
        set(slot, addr(&tex) as u64);
        set(slot + 12, 1u8);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        assert_eq!(slot_free_memory(&f, s.texinfo, slot), addr(&tex));
        assert_eq!(
            f.events(),
            vec![Ev::Release(h), Ev::Pool(0x2_0000), Ev::PushFree(s.texinfo)]
        );
        assert_eq!(get::<u64>(addr(&tex) + 0x18), 0);
        assert_eq!(get::<u64>(slot), 0);
        // In place (requested 2 > R 1): released, nothing counted.
        let tex = texture_with(h);
        set(slot, addr(&tex) as u64);
        set(slot + 12, 2u8);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        slot_free_memory(&f, s.texinfo, slot);
        assert_eq!(f.events(), vec![Ev::Release(h), Ev::PushFree(s.texinfo)]);
        assert_eq!(get::<u64>(addr(&tex) + 0x18), 0);
        // Requested 0 with R 0 is in place too.
        assert!(in_place_at_free(0, 0));
        assert!(!in_place_at_free(0, 1));
        assert!(in_place_at_free(3, 2));
        assert!(!in_place_at_free(2, 2));
    }

    // ---- 7. decision tables -------------------------------------------------

    #[test]
    fn load_table_rows() {
        assert_eq!(load_case(2, 1, 1), Load::L1);
        assert_eq!(load_case(1, 1, 7), Load::L1);
        assert_eq!(load_case(2, 0, 7), Load::L2, "W = 0");
        assert_eq!(load_case(3, 2, 1), Load::L2, "R < W");
        assert_eq!(load_case(0, 0, 0), Load::L2);
        assert_eq!(load_case(0, 2, 2), Load::L3);
        assert_eq!(load_case(0, 2, 1), Load::L4);
        assert_eq!(load_case(1, 3, 3), Load::L5);
        assert_eq!(load_case(1, 3, 2), Load::L6);
        assert_eq!(load_case(2, 3, 2), Load::L6, "R = H");
        assert_eq!(load_case(2, 3, 1), Load::L7);
    }

    #[test]
    fn drop_table_rows() {
        assert!(drops(2, 0, 7));
        assert!(drops(3, 2, 1));
        assert!(!drops(3, 2, 2), "R >= W: the load pass reloads it whole");
        assert!(!drops(1, 1, 0), "H = W");
        assert_eq!(drop_case(0, 0, 0), Drop::D0);
        assert_eq!(drop_case(2, 0, 2), Drop::D1);
        assert_eq!(
            drop_case(2, 1, 2),
            Drop::Abort,
            "A2: a whole set dropped to W != 0"
        );
        assert_eq!(drop_case(3, 0, 2), Drop::D2);
        assert_eq!(drop_case(3, 1, 2), Drop::D3);
    }

    #[test]
    fn commit_and_release_tables() {
        assert_eq!(commit_case(0, 0, 0), Commit::C0);
        assert_eq!(commit_case(0, 2, 2), Commit::C1);
        assert_eq!(commit_case(1, 2, 3), Commit::C1);
        assert_eq!(commit_case(0, 2, 1), Commit::C2);
        assert_eq!(commit_case(3, 4, 2), Commit::C3);
        assert_eq!(commit_case(2, 4, 2), Commit::C4);
        assert_eq!(release_case(0, 3, 3), Release::Nothing);
        assert_eq!(release_case(2, 1, 2), Release::Whole);
        assert_eq!(release_case(3, 1, 2), Release::InPlaceToWhole);
        assert_eq!(release_case(3, 4, 2), Release::Nothing);
        assert!(swap_whole(1, 2, 1));
        assert!(swap_whole(3, 2, 2));
        assert!(!swap_whole(0, 2, 7));
        assert!(!swap_whole(3, 4, 2));
    }

    #[test]
    fn readiness_predicates() {
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 1, false),
            offsets: [0; 4],
            pages: [0; 4],
            slices: 0,
            stride: 0,
            full: 0,
            base: 0,
        };
        let s = scene(&spec, 0);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        let h = layer::HANDLE | 3;
        f.pending.set(true);
        assert_eq!(release_ready(&f, 0, state(0, 1, 0), 0), 1);
        assert_eq!(release_ready(&f, 0, state(2, 3, 0), 0), 1);
        assert_eq!(release_ready(&f, 0, state(1, 0, 0), 0x1000), 1);
        assert_eq!(f.warns.borrow().as_slice(), &[Warn::NotHandle]);
        assert_eq!(release_ready(&f, 0, state(1, 0, 0), h), 0);
        f.pending.set(false);
        assert_eq!(release_ready(&f, 0, state(1, 0, 0), h), 1);
        // Drop ready.
        let tex = texture_with(h);
        set(slot_at(&s, 0), addr(&tex) as u64);
        f.pending.set(true);
        assert_eq!(drop_ready(&f, s.texinfo, state(0, 0, 0)), 1);
        assert_eq!(
            drop_ready(&f, s.texinfo, state(2, 0, 0)),
            1,
            "R < H with no slices"
        );
        assert_eq!(
            drop_ready(&f, s.texinfo, state(1, 1, 0)),
            1,
            "R >= H and W != 0"
        );
        assert_eq!(drop_ready(&f, s.texinfo, state(1, 0, 0)), 0);
        set(addr(&tex) + 0x18, 0u64);
        assert_eq!(drop_ready(&f, s.texinfo, state(1, 0, 0)), 1, "not a handle");
    }

    #[test]
    fn drop_keeps_the_texture_when_pending_shows_in_the_slot_word() {
        // D2: R < H, W = 0. The pending byte lies inside the slot word.
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 0, false),
            offsets: [0; 4],
            pages: [0; 4],
            slices: 1,
            stride: 0,
            full: 0,
            base: 0,
        };
        let s = scene(&spec, 1);
        let slot = slot_at(&s, 1);
        let h = layer::HANDLE | 5;
        let tex = texture_with(h);
        set(slot, addr(&tex) as u64);
        set(slot + 11, 1u8);
        set(slot + 14, 2u8);
        let e = entry_with(state(2, 0, s.texinfo), 0);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        let mut c = 0;
        drop_levels(&f, s.texinfo, addr(&e), &mut c);
        assert_eq!(
            f.events(),
            vec![
                Ev::Release(h),
                Ev::TakeStorage(addr(&tex), 0),
                Ev::SetMinMip(addr(&tex), 0)
            ]
        );
        assert_eq!(get::<u64>(addr(&tex) + 0x18), 0);
        assert_eq!(get::<u8>(slot + 14), 0);
        assert_eq!(get::<u64>(slot), addr(&tex) as u64);
        // Pending 0 and no entry memory: the slot lets the texture go.
        let tex2 = texture_with(h);
        set(slot, addr(&tex2) as u64);
        set(slot + 8, 0u32);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        drop_levels(&f, s.texinfo, addr(&e), &mut c);
        assert_eq!(
            f.events(),
            vec![Ev::Release(h), Ev::ReleaseRef(addr(&tex2))]
        );
        assert_eq!(get::<u64>(slot), 0);
        assert_eq!(c, 0);
    }

    #[test]
    fn drop_whole_uncounts_and_drop_in_place_shrinks() {
        // D1: R >= H, W = 0, counted small handle.
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 2, false),
            offsets: [0; 4],
            pages: [0, 1, 0, 0],
            slices: 1,
            stride: 0,
            full: 0,
            base: 0,
        };
        let s = scene(&spec, 0);
        let slot = slot_at(&s, 0);
        let h = layer::HANDLE | 6;
        let tex = texture_with(h);
        set(slot, addr(&tex) as u64);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        f.books.count(h, 0x1000);
        let e = entry_with(state(2, 0, s.texinfo), 0);
        let mut c = 0x5000;
        drop_levels(&f, s.texinfo, addr(&e), &mut c);
        assert_eq!(c, 0x4000);
        assert_eq!(f.events(), vec![Ev::Release(h), Ev::ReleaseRef(addr(&tex))]);
        // D3: R < H, W != 0: levels to entry(W), issued, resident capped.
        set(s.classes + 4, d_bits(3, 0, false));
        set(slot, addr(&tex) as u64);
        set(addr(&tex) + 0x18, h);
        set(slot + 14, 3u8);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        let e = entry_with(state(3, 1, s.texinfo), 0);
        drop_levels(&f, s.texinfo, addr(&e), &mut c);
        assert_eq!(f.events(), vec![Ev::SetLevels(h, 2), Ev::Issued(h)]);
        assert_eq!(get::<u8>(slot + 14), 1);
    }

    #[test]
    fn swap_in_cases() {
        // SW1: H = 1, W = 2, R = 2 (whole to whole).
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 2, false),
            offsets: [0; 4],
            pages: [0, 3, 0, 0],
            slices: 1,
            stride: 0,
            full: 0x9000,
            base: 0x1000,
        };
        let s = scene(&spec, 0);
        let slot = slot_at(&s, 0);
        let old = layer::HANDLE | 7;
        let new = layer::HANDLE | 8;
        let tex = texture_with(old);
        set(addr(&tex) + 0xC, 0xA123u16);
        set(slot, addr(&tex) as u64);
        set(slot + 12, 2u8);
        set(slot + 14, 1u8);
        let e = entry_with(state(1, 2, s.texinfo), new);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        assert_eq!(swap_in(&f, s.texinfo, addr(&e)), 0);
        assert_eq!(get::<u64>(addr(&tex) + 0x18), new);
        assert_eq!(get::<u16>(addr(&tex) + 0xC), 0xA400);
        assert_eq!(get::<u32>(addr(&tex) + 8), (3 * 4096) >> 10);
        assert_eq!(get::<u64>(addr(&e) + 8), old);
        assert_eq!(get::<u8>(slot + 11), 1);
        assert_eq!(f.events(), vec![Ev::SetMinMip(addr(&tex), 2)]);
        // SW2: first residency; pending 0 so resident = W.
        set(slot + 11, 0u8);
        let e = entry_with(state(0, 2, s.texinfo), 0x77);
        let f = Fake::new(s.classes, s.slots, [0; 3]);
        swap_in(&f, s.texinfo, addr(&e));
        assert_eq!(get::<u64>(addr(&e) + 8), 0);
        assert_eq!((get::<u8>(slot + 12), get::<u8>(slot + 14)), (2, 2));
        // Pending non-zero: resident stays.
        set(slot + 11, 1u8);
        set(slot + 14, 1u8);
        swap_in(&f, s.texinfo, addr(&e));
        assert_eq!(get::<u8>(slot + 14), 1);
    }

    // ---- 8. commit read plan ------------------------------------------------

    fn plan_class(slices: u16) -> (Box<[u64]>, ClassView) {
        let m = block(56);
        let spec = ClassSpec {
            key: 0,
            d: d_bits(4, 0, false),
            offsets: [10, 6, 2, 0],
            pages: [8, 4, 2, 1],
            slices,
            stride: 32,
            full: 0,
            base: 0,
        };
        write_class(addr(&m), &spec);
        let at = addr(&m);
        (m, ClassView(at))
    }

    #[test]
    fn growth_reads_single_slice() {
        let (_m, c) = plan_class(1);
        // From nothing to 3 levels: entry(1) = 3 .. entry(3) = 1.
        let r = growth_reads(&c, 0, 3, |_| unreachable!());
        assert_eq!(
            r,
            vec![PlanRead {
                entry: 3,
                extra: 0,
                offset: 0,
                len: (4 + 6) * 4096
            }]
        );
        // From 1 held to 3: next = entry(2) = 2 at 2 pages.
        let r = growth_reads(&c, 1, 3, |_| unreachable!());
        assert_eq!(
            r,
            vec![PlanRead {
                entry: 2,
                extra: 0,
                offset: 2 * 4096,
                len: (4 + 6 - 2) * 4096
            }]
        );
    }

    #[test]
    fn growth_reads_slices() {
        let (_m, c) = plan_class(2);
        let r = growth_reads(&c, 1, 3, |e| 0x0003_0000 + e);
        assert_eq!(
            r,
            vec![
                PlanRead {
                    entry: 2,
                    extra: 0,
                    offset: 2 * 4096,
                    len: 0x3_0000
                },
                PlanRead {
                    entry: 2,
                    extra: 0x3_0000,
                    offset: (2 + 32) * 4096,
                    len: 0x3_0000
                },
                PlanRead {
                    entry: 1,
                    extra: 0,
                    offset: 6 * 4096,
                    len: 0x3_0000
                },
                PlanRead {
                    entry: 1,
                    extra: 0x3_0000,
                    offset: (6 + 32) * 4096,
                    len: 0x3_0000
                },
            ]
        );
        let (_m, c) = plan_class(0);
        assert!(growth_reads(&c, 0, 3, |_| 0x1_0000).is_empty());
        let (_m, c) = plan_class(3);
        assert!(
            growth_reads(&c, 3, 3, |_| 0x1_0000).is_empty(),
            "held = W: no new levels"
        );
        // The part is masked to whole 64 KiB.
        assert_eq!(growth_reads(&c, 2, 3, |_| 0xF00F_FFFF)[0].len, 0x000F_0000);
    }

    #[test]
    fn commit_first_in_place_takes_the_texture_and_reads_growth() {
        // L4 then C2 via the residency update: H = 0, W = 2, R = 0.
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 0, false),
            offsets: [0, 4, 0, 0],
            pages: [0, 2, 4, 0],
            slices: 1,
            stride: 0,
            full: 0x9000,
            base: 0x800,
        };
        let s = scene(&spec, 1);
        let js = job_scene(&[state(0, 2, s.texinfo)], 0, 0, 0, 0);
        let f = Fake::new(s.classes, s.slots, js.lists);
        residency_update(&f, js.job);
        let ev = f.events();
        let Ev::HandOut {
            kind,
            first,
            size,
            handle,
            ..
        } = ev[0].clone()
        else {
            panic!("{ev:?}")
        };
        assert_eq!((kind, first, size), (layer::Kind::InPlace, 1, 0x9000));
        assert_eq!(
            ev[1],
            Ev::Create {
                owner: s.texinfo as u64 ^ 0x5A5A,
                handle,
                view: 0x9000 - 0x800
            }
        );
        let tex: u64 = get(addr(&js.entries) + 16 * 2 + 8);
        assert_eq!(
            get::<u64>(slot_at(&s, 1)),
            tex,
            "the empty slot took the new texture"
        );
        // next = entry(1) = 2 at 0 pages; len = pages(entry(2)) + offset(entry(2)) - 0.
        assert_eq!(
            &ev[2..6],
            &[
                Ev::Wants(handle),
                Ev::ReadInto {
                    handle,
                    offset: 0,
                    len: (2 + 4) * 4096
                },
                Ev::Read {
                    file_offset: 2 * 0x10_0000,
                    size: (2 + 4) * 4096
                },
                Ev::Issued(handle),
            ]
        );
        assert_eq!(f.pools(), vec![0]);
    }

    #[test]
    fn commit_with_no_reads_wanted_counts_not_read() {
        // L7 / C3: in place to in place, H = 1, W = 2, R = 0, two slices.
        let spec = ClassSpec {
            key: 0,
            d: d_bits(3, 0, false),
            offsets: [0, 4, 0, 0],
            pages: [0, 2, 4, 0],
            slices: 2,
            stride: 8,
            full: 0x9000,
            base: 0,
        };
        let s = scene(&spec, 0);
        let h = layer::HANDLE | 11;
        let tex = texture_with(h);
        set(slot_at(&s, 0), addr(&tex) as u64);
        let js = job_scene(&[state(1, 2, s.texinfo)], 0, 0, 0, 0);
        let f = Fake::new(s.classes, s.slots, js.lists);
        f.wants.set(false);
        f.level_bytes.set(0x2_0000);
        residency_update(&f, js.job);
        assert_eq!(
            f.events()[..5],
            [
                Ev::SetLevels(h, 1),
                Ev::Wants(h),
                Ev::NotRead(0x2_0000),
                Ev::NotRead(0x2_0000),
                Ev::Issued(h)
            ]
        );
    }

    // ---- 9. swap-in pitch ---------------------------------------------------

    #[test]
    fn swap_pitch_cases() {
        // R >= H and R >= W: the new whole range's bytes >> 10.
        assert_eq!(swap_pitch(1, 2, 2, 3, 0x9000, 0x1000), (3 * 4096) >> 10);
        // R >= H, R < W: in place, full - base >> 10.
        assert_eq!(
            swap_pitch(1, 3, 2, 3, 0x9000, 0x1000),
            (0x9000 - 0x1000) >> 10
        );
        // R < H: four per page.
        assert_eq!(swap_pitch(3, 2, 2, 5, 0x9000, 0x1000), 20);
    }

    // ---- 10. view writer tables ---------------------------------------------

    #[test]
    fn plane_table() {
        assert_eq!(plane_format(0x37, 1, 0x37), Some(0x38));
        assert_eq!(plane_format(0x37, 0, 0x37), None);
        assert_eq!(plane_format(0x37, 2, 0x37), None);
        assert_eq!(plane_format(0x76, 1, 9), Some(0x77));
        assert_eq!(plane_format(0x76, 2, 9), Some(0x78));
        assert_eq!(plane_format(0x76, 3, 9), None);
        assert_eq!(plane_format(0x14, 1, 0x14), Some(0x15));
        assert_eq!(plane_format(0x14, 2, 0x14), Some(0x16));
        assert_eq!(plane_format(0x14, 0, 0x14), None);
        assert_eq!(plane_format(0x28, 1, 0x28), Some(0x29));
        assert_eq!(plane_format(0x28, 2, 0x28), None);
        assert_eq!(
            plane_format(0x1C, 0, 0x30),
            Some(0x30),
            "unchanged: the override stands"
        );
        assert_eq!(plane_format(0x1C, 1, 0x1C), None);
        assert_eq!(plane_format(0x38, 1, 0x38), Some(0x38));
        assert_eq!(plane_format(0x38, 2, 0x38), None);
    }

    #[test]
    fn kind_table() {
        // k = 0 by the texture: dim, multisample, array, flags B.
        assert_eq!(view_dimension(0, 0, 0, 1, 0), Some(2));
        assert_eq!(view_dimension(0, 0, 0, 2, 0), Some(3));
        assert_eq!(view_dimension(0, 0, 0, 1, 0x80), Some(3));
        assert_eq!(view_dimension(0, 1, 1, 1, 0), Some(6));
        assert_eq!(view_dimension(0, 1, 4, 3, 0), Some(7));
        assert_eq!(view_dimension(0, 1, 0, 1, 0), Some(4));
        assert_eq!(view_dimension(0, 1, 0, 2, 0), Some(5));
        assert_eq!(view_dimension(0, 2, 0, 6, 0), Some(9));
        assert_eq!(view_dimension(0, 2, 0, 7, 0), Some(10));
        assert_eq!(view_dimension(0, 2, 0, 1, 0x80), Some(10));
        assert_eq!(view_dimension(0, 3, 0, 1, 0), Some(8));
        assert_eq!(view_dimension(0, 4, 0, 1, 0), None);
        for (k, d) in [
            (1, None),
            (12, None),
            (2, Some(2)),
            (3, Some(3)),
            (4, Some(4)),
            (7, Some(7)),
        ] {
            assert_eq!(view_dimension(k, 0, 0, 1, 0), d, "k = {k}");
        }
        for (k, d) in [
            (5, 6),
            (6, 5),
            (8, 9),
            (9, 10),
            (10, 8),
            (11, 8),
            (13, 0),
            (200, 0),
        ] {
            assert_eq!(view_dimension(k, 0, 0, 1, 0), Some(d), "k = {k}");
        }
    }

    fn params() -> [u8; 0x1C] {
        let mut p = [0u8; 0x1C];
        for (i, b) in p.iter_mut().enumerate() {
            *b = i as u8;
        }
        p
    }
    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn u64_at(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
    }

    #[test]
    fn union_fill_offsets() {
        let p = params();
        let p4 = u64_at(&p, 4);
        let clamp = 3.0f32.to_bits();
        let fill = |dim, format| {
            let mut d = [0u8; 40];
            fill_union(&mut d, dim, &p, format, 3.0);
            d
        };
        let d = fill(4, 0x16);
        assert_eq!(
            (
                u32_at(&d, 4),
                u64_at(&d, 0x10),
                u32_at(&d, 0x18),
                u32_at(&d, 0x1C)
            ),
            (4, p4, 1, clamp)
        );
        assert_eq!(u32_at(&fill(4, 0x78), 0x18), 1);
        assert_eq!(u32_at(&fill(4, 0x15), 0x18), 0);
        for dim in [2, 9, 8] {
            let d = fill(dim, 0);
            assert_eq!(
                (u32_at(&d, 4), u64_at(&d, 0x10), u32_at(&d, 0x18)),
                (dim, p4, clamp)
            );
        }
        let d = fill(5, 0);
        assert_eq!(&d[0x10..0x20], &p[4..0x14]);
        assert_eq!(u32_at(&d, 0x24), clamp);
        let d = fill(10, 0);
        assert_eq!(u64_at(&d, 0x10), p4);
        assert_eq!(u32_at(&d, 0x18), u32_at(&p, 0xC).wrapping_mul(6));
        assert_eq!(u32_at(&d, 0x1C), u32_at(&p, 0x10));
        assert_eq!(u32_at(&d, 0x20), clamp);
        let d = fill(3, 0);
        assert_eq!(&d[0x10..0x20], &p[4..0x14]);
        assert_eq!(u32_at(&d, 0x20), clamp);
        let d = fill(6, 0);
        assert_eq!((u32_at(&d, 4), u32_at(&d, 0x10)), (6, 0));
        let d = fill(7, 0);
        assert_eq!((u32_at(&d, 4), u64_at(&d, 0x10)), (7, u64_at(&p, 0xC)));
        assert_eq!(fill(0, 0), [0u8; 40]);
    }

    #[test]
    fn mapping_word_rule() {
        assert_eq!(mapping_word(2), 0x1688);
        assert_eq!(mapping_word(0), 0x1924);
        assert_eq!(mapping_word(0x1000), 0x1924);
        assert_eq!(mapping_word(0x1234), 0x0234 ^ 0x1924);
        let mut w = [0u8; 64];
        finish_words(&mut w, 0x1122_3344_5566_7788, 0x40);
        assert_eq!(
            (u64_at(&w, 0x28), u32_at(&w, 0x3C)),
            (0x1122_3344_5566_7788, 0xFFFF_FFFC)
        );
        finish_words(&mut w, 1, 0);
        assert_eq!(u32_at(&w, 0x3C), 3);
    }

    // ---- 11. level rewrite --------------------------------------------------

    fn tex_desc(dim: u8, array: u16, levels: u8, flags_a: u8, flags_b: u8, format: u8) -> TexDesc {
        TexDesc {
            format,
            dim,
            multisample: 0,
            array,
            levels,
            flags_a,
            flags_b,
        }
    }

    #[test]
    fn rewrite_dimension_choice() {
        let r = rewrite_desc(&tex_desc(1, 2, 5, 0, 0, 0x16), 1, 2, Facts::default());
        assert_eq!(
            (
                u32_at(&r.desc, 4),
                u32_at(&r.desc, 0x10),
                u32_at(&r.desc, 0x14)
            ),
            (5, 1, 4)
        );
        assert_eq!(
            (
                u32_at(&r.desc, 0x18),
                u32_at(&r.desc, 0x1C),
                u32_at(&r.desc, 0x20)
            ),
            (0, 2, 1)
        );
        assert_eq!((r.desc[0], u32_at(&r.desc, 8)), (0x16, 0x1688));
        let r = rewrite_desc(&tex_desc(2, 7, 5, 0, 0, 0), 1, 2, Facts::default());
        assert_eq!(u32_at(&r.desc, 4), 5);
        let r = rewrite_desc(&tex_desc(3, 2, 5, 0, 0x80, 0), 1, 2, Facts::default());
        assert_eq!(
            (u32_at(&r.desc, 4), u32_at(&r.desc, 0x1C)),
            (5, 1),
            "a volume's array size is 1"
        );
        let r = rewrite_desc(&tex_desc(2, 6, 5, 0, 0, 0), 2, 2, Facts::default());
        assert_eq!(
            (
                u32_at(&r.desc, 4),
                u32_at(&r.desc, 0x10),
                u32_at(&r.desc, 0x14)
            ),
            (9, 0, 3)
        );
        assert!(r.shifted);
        let r = rewrite_desc(&tex_desc(3, 2, 5, 0, 0, 0), 1, 2, Facts::default());
        assert_eq!(u32_at(&r.desc, 4), 8);
        let r = rewrite_desc(&tex_desc(0, 1, 5, 0, 0, 0x16), 15, 2, Facts::default());
        assert_eq!(
            (
                u32_at(&r.desc, 4),
                u32_at(&r.desc, 0x10),
                u32_at(&r.desc, 0x14),
                u32_at(&r.desc, 0x18)
            ),
            (4, 4, 1, 1)
        );
    }

    #[test]
    fn rewrite_shifted_truth_table() {
        let cube = tex_desc(2, 6, 5, 0, 0, 0);
        let facts = |tracked, resource, handle| Facts {
            tracked,
            has_resource: resource,
            memory_is_handle: handle,
        };
        assert!(rewrite_desc(&cube, 1, 0, facts(false, false, false)).shifted);
        assert!(
            !rewrite_desc(&cube, 1, 0, facts(true, true, false)).shifted,
            "tracked"
        );
        assert!(
            !rewrite_desc(&cube, 4, 0, facts(false, false, false)).shifted,
            "the last level"
        );
        assert!(
            !rewrite_desc(&cube, 15, 0, facts(false, false, false)).shifted,
            "15 = the last level"
        );
        assert!(
            !rewrite_desc(
                &tex_desc(2, 6, 5, 0x10, 0, 0),
                1,
                0,
                facts(false, false, false)
            )
            .shifted
        );
        assert!(
            !rewrite_desc(&cube, 1, 0, facts(false, false, true)).shifted,
            "a handle never shifts"
        );
        assert!(
            rewrite_desc(&cube, 1, 0, facts(false, true, true)).shifted,
            "a resource object's address"
        );
        // The resource description shift.
        let mut b = [0u8; 56];
        b[0x10..0x18].copy_from_slice(&256u64.to_le_bytes());
        b[0x18..0x1C].copy_from_slice(&128u32.to_le_bytes());
        b[0x1E..0x20].copy_from_slice(&9u16.to_le_bytes());
        shift_resource(&mut b, 2);
        assert_eq!((u64_at(&b, 0x10), u32_at(&b, 0x18)), (64, 32));
        assert_eq!(u16::from_le_bytes([b[0x1E], b[0x1F]]), 7);
        shift_resource(&mut b, 66);
        assert_eq!(u64_at(&b, 0x10), 16, "width shifts by first & 63");
        assert_eq!(u32_at(&b, 0x18), 8, "height by first & 31");
    }

    // ---- 12. loaded view kind ----------------------------------------------

    #[test]
    fn loaded_view_kind_table() {
        assert_eq!(loaded_view_kind(0, 0, 1, 0), 0x20);
        assert_eq!(loaded_view_kind(0, 0, 2, 0), 0x30);
        assert_eq!(loaded_view_kind(0, 0, 1, 0x80), 0x30);
        assert_eq!(loaded_view_kind(1, 2, 1, 0), 0x51);
        assert_eq!(loaded_view_kind(1, 2, 2, 0), 0x71);
        assert_eq!(loaded_view_kind(1, 0, 1, 0), 0x41);
        assert_eq!(loaded_view_kind(1, 0, 1, 0x80), 0x61);
        assert_eq!(loaded_view_kind(2, 0, 6, 0), 0x82);
        assert_eq!(loaded_view_kind(2, 0, 7, 0), 0x92);
        assert_eq!(loaded_view_kind(2, 0, 1, 0x80), 0x92);
        assert_eq!(loaded_view_kind(3, 0, 9, 0x80), 0xA3);
        assert_eq!(loaded_view_kind(9, 0, 1, 0), 0x14);
    }

    // ---- 13. level cut ------------------------------------------------------

    #[test]
    fn level_cut_loop() {
        // Plain size: 1000 bytes per level.
        let plain = |c: u8| u32::from(c) * 1000;
        assert_eq!(level_cut(5, 5000, plain), 5, "fits");
        assert_eq!(level_cut(5, 3500, plain), 3);
        assert_eq!(level_cut(5, 1500, plain), 1, "none in 2..=4");
        assert_eq!(level_cut(2, 10, plain), 1);
        assert_eq!(level_cut(1, 10, plain), 0);
        assert_eq!(
            level_cut(0, 2000, |c| if c == 0 { 9999 } else { plain(c) }),
            2,
            "0 goes on from 255"
        );
        // Every candidate is measured, from L - 1 down.
        let mut asked = Vec::new();
        level_cut(4, 0, |c| {
            asked.push(c);
            9999
        });
        assert_eq!(asked, vec![4, 3, 2]);
    }

    // ---- 14. hand-out shifted agrees with the rewrite -----------------------

    #[test]
    fn hand_out_shifted_agrees_with_the_rewrite() {
        for dim in 0..4u8 {
            for array in [1u16, 6, 7] {
                for flags_a in [0u8, 0x10] {
                    for flags_b in [0u8, 0x80] {
                        for first in 0..5u32 {
                            let d = tex_desc(dim, array, 5, flags_a, flags_b, 0);
                            let at = handout_shifted(layer::Kind::Whole, &d, first);
                            assert!(!handout_shifted(layer::Kind::InPlace, &d, first));
                            // A handle's view never shifts.
                            let handle = Facts {
                                tracked: false,
                                has_resource: false,
                                memory_is_handle: true,
                            };
                            assert!(!rewrite_desc(&d, first, 0, handle).shifted);
                            // Where the hand-out says the range holds a shifted
                            // image, the console's own view of that range would
                            // have been the shifted cube view.
                            let console = Facts::default();
                            if at {
                                assert!(
                                    rewrite_desc(&d, first, 0, console).shifted,
                                    "{dim} {array} {flags_a} {flags_b} {first}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // ---- 15. content --------------------------------------------------------

    #[test]
    fn content_of_a_texinfo() {
        let tis = block(8 * 8);
        let rec = block(56);
        set(addr(&rec), addr(&tis) as u64);
        set(addr(&rec) + 36, 0xFEED_u32);
        assert_eq!(content_at(0, addr(&tis)), None);
        assert_eq!(content_at(addr(&rec), addr(&tis) - 8), None);
        assert_eq!(
            content_at(addr(&rec), addr(&tis) + 8 * 5),
            Some(layer::Content {
                path: 0xFEED,
                index: 5
            })
        );
        assert_eq!(
            content_at(addr(&rec), addr(&tis)),
            Some(layer::Content {
                path: 0xFEED,
                index: 0
            })
        );
        // Through the files table: the record pointer by the byte at +4.
        let files = block(8 * 4);
        set(addr(&files) + 8 * 2, addr(&rec) as u64);
        set(addr(&tis) + 8 * 3 + 4, 2u8);
        let mut f = Fake::new(0, 0, [0; 3]);
        f.files = addr(&files);
        assert_eq!(
            content_of(&f, addr(&tis) + 8 * 3),
            Some(layer::Content {
                path: 0xFEED,
                index: 3
            })
        );
        set(addr(&tis) + 8 * 3 + 4, 1u8);
        assert_eq!(content_of(&f, addr(&tis) + 8 * 3), None);
    }

    // ---- 16. plain image lay-out -------------------------------------------

    fn image(width: u32, row_bytes: u32, rows: u32, slices: u32) -> layer::CpuImage {
        let n = (row_bytes * rows * slices) as usize;
        let bytes: Vec<u8> = (0..n).map(|i| (i % 251) as u8 + 1).collect();
        layer::CpuImage {
            bytes: bytes.into(),
            width,
            height: rows,
            depth: slices,
            row_bytes,
            rows,
        }
    }

    #[test]
    fn lay_out_equal_measures() {
        let im = image(4, 4, 3, 2);
        let mut to = vec![0u8; 24];
        let warn = lay_out(
            &im,
            &mut to,
            Measures {
                row: 4,
                slice: 12,
                rows: 3,
                depth: 2,
            },
        );
        assert!(!warn);
        assert_eq!(&to[..], &im.bytes[..]);
    }

    #[test]
    fn lay_out_clips_and_pads() {
        // Image rows wider than the target's: clipped to the pitch.
        let im = image(8, 8, 2, 1);
        let mut to = vec![0u8; 8];
        assert!(lay_out(
            &im,
            &mut to,
            Measures {
                row: 4,
                slice: 8,
                rows: 2,
                depth: 1
            }
        ));
        assert_eq!(&to[..4], &im.bytes[..4]);
        assert_eq!(&to[4..8], &im.bytes[8..12]);
        // Narrower: the rest of each row stays zero.
        let im = image(2, 2, 2, 1);
        let mut to = vec![0u8; 8];
        assert!(lay_out(
            &im,
            &mut to,
            Measures {
                row: 4,
                slice: 8,
                rows: 2,
                depth: 1
            }
        ));
        assert_eq!(
            to,
            vec![
                im.bytes[0],
                im.bytes[1],
                0,
                0,
                im.bytes[2],
                im.bytes[3],
                0,
                0
            ]
        );
        // Fewer image rows (shorter): the rest zero.
        let im = image(4, 4, 1, 1);
        let mut to = vec![0u8; 8];
        assert!(lay_out(
            &im,
            &mut to,
            Measures {
                row: 4,
                slice: 8,
                rows: 2,
                depth: 1
            }
        ));
        assert_eq!(&to[4..], &[0; 4]);
        // Fewer slices than the depth.
        let im = image(4, 4, 1, 1);
        let mut to = vec![0u8; 8];
        assert!(lay_out(
            &im,
            &mut to,
            Measures {
                row: 4,
                slice: 4,
                rows: 1,
                depth: 2
            }
        ));
        assert_eq!(&to[4..], &[0; 4]);
        // Target too small: a row past its end is skipped.
        let im = image(4, 4, 2, 1);
        let mut to = vec![0u8; 6];
        assert!(!lay_out(
            &im,
            &mut to,
            Measures {
                row: 4,
                slice: 8,
                rows: 2,
                depth: 1
            }
        ));
        assert_eq!(&to[..4], &im.bytes[..4]);
        assert_eq!(&to[4..], &[0; 2]);
        // A zero-sized slice: nothing copied.
        let im = layer::CpuImage {
            bytes: vec![1u8; 4].into(),
            width: 0,
            height: 0,
            depth: 1,
            row_bytes: 0,
            rows: 0,
        };
        let mut to = vec![0u8; 4];
        assert!(lay_out(
            &im,
            &mut to,
            Measures {
                row: 4,
                slice: 4,
                rows: 1,
                depth: 1
            }
        ));
        assert_eq!(to, vec![0; 4]);
    }

    // ---- 17. once-reader ----------------------------------------------------

    #[test]
    fn reader_buffer_and_column_major_index() {
        assert_eq!(reader_buffer_len(16, 4, 32, 128, 1), 32 * 3 + 16);
        assert_eq!(reader_buffer_len(16, 4, 32, 128, 3), 128 * 2 + 32 * 3 + 16);
        assert_eq!(
            reader_buffer_len(16, 0, 32, 128, 1),
            16,
            "rows 0 counts as 1"
        );
        assert_eq!(column_index(0, 0, 8), 0);
        assert_eq!(column_index(0, 7, 8), 7);
        assert_eq!(column_index(1, 0, 8), 8);
        assert_eq!(column_index(3, 2, 8), 26);
        assert_eq!(column_index(0x1_0000, 0, 0x1_0000), 0, "32-bit wrapping");
        // A block format's item layout: 4x4 blocks.
        assert_eq!(block_measures(8, 10, 6), (16 * 3, 2, 16 * 3, 16 * 3 * 2));
    }

    // ---- 18. layout object --------------------------------------------------

    #[test]
    fn layout_fields_and_vtable() {
        let block = LayoutBlock {
            width: 64,
            height: 32,
            depth: 1,
            dimension: 0,
            format: 0x1C,
            levels: 7,
            level: 2,
            slice: 3,
        };
        let m = TitleMeasures {
            bits: 32,
            row_pitch: 64,
            slice_pitch: 2048,
            extent: 8,
            depth: 1,
        };
        let l = build_layout(&block, &m);
        assert_eq!(l.row, 64);
        assert_eq!(l.row_again, 64);
        assert_eq!(l.subresource, 2 + 3 * 7);
        assert_eq!((l.rows, l.depth, l.bytes_per, l.element), (8, 1, 4, 4));
        assert_eq!((l.plain, l.slice64), (2048, 2048));
        let p = &l as *const PlainLayout as usize;
        unsafe {
            assert_eq!(layout_bytes_per(p), 4);
            assert_eq!(layout_texel_offset(p, 3, 2, 1, 0), 3 * 4 + 2 * 64 + 2048);
            assert_eq!(layout_linear_offset(p, 3, 2, 1), 3 * 4 + 2 * 64 + 2048);
            assert_eq!(layout_slice(p), 2048);
            assert_eq!(layout_plain_size(p), 2048);
            assert_eq!(layout_destroy(p, 1), p);
        }
        // +28 set replaces z.
        let mut l2 = build_layout(&block, &m);
        l2.z_slice = 2;
        let p2 = &l2 as *const PlainLayout as usize;
        assert_eq!(unsafe { layout_texel_offset(p2, 0, 0, 7, 0) }, 2 * 2048);
        // A block format: rows of blocks, a 4x4 block's bytes per element.
        let bc = LayoutBlock {
            format: 71,
            ..block
        };
        let m = TitleMeasures {
            bits: 4,
            row_pitch: 32,
            slice_pitch: 512,
            extent: 32,
            depth: 2,
        };
        let l = build_layout(&bc, &m);
        assert_eq!((l.row, l.rows, l.element, l.bytes_per), (128, 8, 8, 0));
        assert_eq!((l.plain, l.slice64), (1024, 512));
        let p = &l as *const PlainLayout as usize;
        assert_eq!(
            unsafe { layout_texel_offset(p, 2, 1, 1, 0) },
            2 * 8 + 128 + 512
        );
        // Tile and detile copies move the plain size.
        let src: Vec<u8> = (0..1024u32).map(|i| i as u8).collect();
        let mut dst = vec![0u8; 1024];
        assert_eq!(
            unsafe { layout_copy(p, dst.as_mut_ptr() as usize, src.as_ptr() as usize) },
            1
        );
        assert_eq!(dst, src);
        assert_eq!(
            unsafe { layout_copy(p, src.as_ptr() as usize, src.as_ptr() as usize) },
            1
        );
        assert!(
            is_block_format(70)
                && is_block_format(84)
                && is_block_format(94)
                && is_block_format(124)
        );
        assert!(
            !is_block_format(85)
                && !is_block_format(93)
                && !is_block_format(120)
                && !is_block_format(0x1C)
        );
    }

    // ---- 19. rows maths -----------------------------------------------------

    #[test]
    fn rows_maths() {
        // w & 7 from 0 to 7, with w = 0x100 | low.
        let expect = [
            (1, 256),
            (2, 128),
            (4, 64),
            (8, 32),
            (16, 16),
            (32, 8),
            (65, 4),
            (131, 2),
        ];
        for low in 0..8u16 {
            assert_eq!(
                rows_shape(0x100 | low),
                expect[low as usize],
                "w & 7 = {low}"
            );
        }
        assert_eq!(rows_shape(0x80).0, 0, "too narrow: no rows");
        let src = [5u32, 6, 0xFFFF_BBFF, 7];
        assert_eq!(read_row(|i| src.get(i).copied(), 0, 4), Some(vec![5, 6]));
        assert_eq!(
            read_row(|i| src.get(i).copied(), 3, 4),
            None,
            "past the end"
        );
        assert_eq!(read_row(|i| src.get(i).copied(), 0, 2), Some(vec![5, 6]));
        assert_eq!(read_row(|i| src.get(i).copied(), 2, 1), Some(vec![]));
        assert!(cache_fits(64, 64) && cache_fits(65, 64) && !cache_fits(63, 64));
    }

    // ---- 20. install --------------------------------------------------------

    #[test]
    fn install_checks_everything_first() {
        let m = larp_game::mips::mips(
            "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
        )
        .unwrap();
        // A fake image: the table's own bytes everywhere it looks.
        let good = |m: &'static Mips| {
            let mut img = std::collections::HashMap::new();
            for (_, f, _) in replacements(m) {
                img.insert(f.rva, f.entry.to_vec());
            }
            img.insert(m.ramp_address.rva, m.ramp_address.bytes.to_vec());
            img.insert(m.ramp_layout.rva, m.ramp_layout.bytes.to_vec());
            img
        };
        let img = good(m);
        let read = |img: &std::collections::HashMap<usize, Vec<u8>>| {
            let img = img.clone();
            move |rva: usize, n: usize| img.get(&rva).map(|b| b[..n].to_vec()).unwrap_or_default()
        };
        assert_eq!(replacements(m).len(), 23);
        assert!(check_image(m, read(&img)).is_ok());
        let mut bad = img.clone();
        bad.get_mut(&m.swap_in.rva).unwrap()[0] ^= 1;
        let e = check_image(m, read(&bad)).unwrap_err();
        assert!(
            e.contains("swap_in") || e.contains(&format!("{:#x}", m.swap_in.rva)),
            "{e}"
        );
        let mut bad = img.clone();
        bad.get_mut(&m.fills[7].function.rva).unwrap()[3] ^= 1;
        assert!(check_image(m, read(&bad)).is_err());
        let mut bad = img.clone();
        bad.get_mut(&m.ramp_layout.rva).unwrap()[4] ^= 1;
        assert!(check_image(m, read(&bad)).is_err());
        // An unknown build: an error, nothing touched.
        assert!(install("00", 0).is_err());
    }

    #[test]
    fn commit_passes_texinfo_key_to_level_bytes() {
        let classes = block(56 * 2);
        // classes[1] has class+0 = 0x1000_0000 (E = 4, R = 0, slices = 2).
        write_class(
            addr(&classes) + 56,
            &ClassSpec {
                key: 0x1000_0000,
                d: d_bits(3, 0, false),
                offsets: [0; 4],
                pages: [1; 4],
                slices: 2,
                stride: 8,
                full: 0x1_0000,
                base: 0,
            },
        );
        let slots = block(16);
        let tex = block(0x50);
        set(addr(&tex) + 0x18, layer::HANDLE | 9);
        set(addr(&slots), addr(&tex) as u64);

        // texinfo+0 = 0x0000_0001 (low 12 bits index classes[1]), distinct from class+0.
        let ti = block(8);
        let ti_key = 0x0000_0001u32;
        set(addr(&ti), ti_key);
        set(addr(&ti) + 6, 0u16);

        // H = 1, W = 2 -> C3 (R = 0 < H = 1 < W = 2).
        let entry = block(16);
        set(addr(&entry), state(1, 2, addr(&ti)));

        let f = Fake::new(addr(&classes), addr(&slots), [0; 3]);
        f.wants.set(false);
        commit(&f, addr(&ti), addr(&entry));
        assert_eq!(
            *f.level_bytes_calls.borrow(),
            vec![(ti_key, 2)],
            "level-bytes(T, e) takes u32 key at T+0, not class+0"
        );
    }

    #[test]
    fn slot_free_memory_passes_texinfo_key_to_requested_bytes() {
        let classes = block(56 * 2);
        // classes[1] has class+0 = 0x1000_0000, R = 1.
        write_class(
            addr(&classes) + 56,
            &ClassSpec {
                key: 0x1000_0000,
                d: d_bits(3, 1, false),
                offsets: [0; 4],
                pages: [1; 4],
                slices: 1,
                stride: 0,
                full: 0x1_0000,
                base: 0,
            },
        );
        let slots = block(16);
        let tex = block(0x50);
        set(addr(&tex) + 0x18, layer::HANDLE | 10);
        set(addr(&slots), addr(&tex) as u64);
        set(addr(&slots) + 12, 1u8);

        // texinfo+0 = 0x0000_0001 (low 12 bits index classes[1]), distinct from class+0.
        let ti = block(8);
        let ti_key = 0x0000_0001u32;
        set(addr(&ti), ti_key);
        set(addr(&ti) + 6, 0u16);

        let f = Fake::new(addr(&classes), addr(&slots), [0; 3]);
        slot_free_memory(&f, addr(&ti), addr(&slots));
        assert_eq!(
            *f.requested_bytes_calls.borrow(),
            vec![(ti_key, 0)],
            "requested-bytes(T) takes u32 key at T+0, not class+0"
        );
    }
}
