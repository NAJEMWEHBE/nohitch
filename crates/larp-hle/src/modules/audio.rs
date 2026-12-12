//! The console's audio hardware (`AcpHal.dll`):
//!
//! * the APU heap: host memory with 32-bit device addresses;
//! * SHAPE context arrays allocated from it;
//! * the audio coprocessor's command and message queues, where every
//!   command completes at once and is acknowledged as the hardware would;
//! * the XMA decoder: enabled XMA contexts are decoded on a thread of ours
//!   into their output rings, like the hardware does.
//!
//! SHAPE's other units (rate conversion, EQ, filters, mixing through
//! flowgraphs) are not emulated, so voices that need them stay silent.
//! Mixed audio leaves through the host's WASAPI, which titles and
//! middleware reach through COM like on PC. fmod's console build sets up
//! the coprocessor inside `System_Create` and waits there for its first
//! command to be acknowledged; the title uses only XMA contexts.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

mod host_audio;
mod telemetry;

pub(super) fn parse_reverb_dsp(value: &str) -> Option<bool> {
    host_audio::parse_reverb(value)
}

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

/// With this module's trace log (diagnostics builds): logs once a second
/// what a `Sleep(1)` takes in this process (the title's millisecond waits
/// get the same).
#[cfg(feature = "diagnostics")]
pub fn timing_probe() {
    if !tracing::enabled!(tracing::Level::TRACE) {
        return;
    }
    let _ = std::thread::Builder::new().name("larp timing probe".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let at = Instant::now();
            // SAFETY: plain wait.
            unsafe { windows_sys::Win32::System::Threading::Sleep(1) };
            let ms = at.elapsed().as_secs_f32() * 1000.0;
            tracing::trace!(ms, "Sleep(1): took");
        }
    });
}

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// The APU heap.

struct Block {
    size: usize,
    apu: u32,
    layout: Layout,
    /// Active pins held by audio readers/writers (e.g. the XMA decoder).
    /// While `pins > 0`, `ApuFree` sets `pending_free` and defers `dealloc`
    /// until the last pin drops.
    pins: u32,
    pending_free: bool,
}

struct Heap {
    /// By host address.
    blocks: BTreeMap<usize, Block>,
    /// Host address by device address (live, non-`pending_free` blocks only).
    by_apu: BTreeMap<u32, usize>,
    /// Free device address ranges, start to end, merged with neighbours.
    free: BTreeMap<u32, u32>,
    /// Set by `ApuCreateHeap` or the first allocation: the heap exists.
    created: bool,
    #[cfg(test)]
    deallocs: usize,
}

static HEAP: Mutex<Heap> = Mutex::new(Heap::new());

/// Device addresses start above 0, which means "none" to titles.
const APU_BASE: u32 = 0x0001_0000;

impl Heap {
    const fn new() -> Self {
        Heap {
            blocks: BTreeMap::new(),
            by_apu: BTreeMap::new(),
            free: BTreeMap::new(),
            created: false,
            #[cfg(test)]
            deallocs: 0,
        }
    }

    /// First fit in the free ranges.
    fn take(&mut self, size: u32, align: u32) -> Option<u32> {
        if self.free.is_empty() && !self.created {
            self.free.insert(APU_BASE, u32::MAX);
        }
        self.created = true;
        let (start, end, apu) = self.free.iter().find_map(|(&start, &end)| {
            let apu = start.checked_next_multiple_of(align)?;
            (apu.checked_add(size)? <= end).then_some((start, end, apu))
        })?;
        self.free.remove(&start);
        if start < apu {
            self.free.insert(start, apu);
        }
        if apu + size < end {
            self.free.insert(apu + size, end);
        }
        Some(apu)
    }

    fn give_back(&mut self, mut start: u32, mut end: u32) {
        if let Some((&before, &before_end)) = self.free.range(..start).next_back()
            && before_end == start
        {
            self.free.remove(&before);
            start = before;
        }
        if let Some(after_end) = self.free.remove(&end) {
            end = after_end;
        }
        self.free.insert(start, end);
    }
}

/// Zeroed host memory and its device address.
fn heap_alloc(size: usize, align: usize) -> Option<(*mut u8, u32)> {
    heap_alloc_in(&HEAP, size, align)
}

fn heap_alloc_in(heap_lock: &Mutex<Heap>, size: usize, align: usize) -> Option<(*mut u8, u32)> {
    let layout = Layout::from_size_align(size.max(1), align.max(16)).ok()?;
    let mut heap = lock(heap_lock);
    let apu = heap.take(u32::try_from(layout.size()).ok()?, align as u32)?;
    // SAFETY: non-zero size.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        heap.give_back(apu, apu + layout.size() as u32);
        return None;
    }
    heap.blocks.insert(
        ptr as usize,
        Block {
            size,
            apu,
            layout,
            pins: 0,
            pending_free: false,
        },
    );
    heap.by_apu.insert(apu, ptr as usize);
    // The big ones are named in the log: they are the title's audio memory
    // given out of our allocator, which the memory line counts as ours.
    if size >= 32 << 20 {
        tracing::debug!(mb = size >> 20, at = ?ptr, "audio memory: given to the title from our allocator");
    }
    Some((ptr, apu))
}

fn heap_free(ptr: *mut u8) {
    heap_free_in(&HEAP, ptr);
}

fn heap_free_in(heap_lock: &Mutex<Heap>, ptr: *mut u8) {
    let mut heap = lock(heap_lock);
    let addr = ptr as usize;
    let Some(block) = heap.blocks.get_mut(&addr) else {
        return;
    };
    if block.pending_free {
        // Double-free while pinned: already detached and scheduled for dealloc.
        return;
    }
    let apu = block.apu;
    if block.pins > 0 {
        block.pending_free = true;
        heap.by_apu.remove(&apu);
        return;
    }
    let Some(block) = heap.blocks.remove(&addr) else {
        return;
    };
    heap.by_apu.remove(&block.apu);
    heap.give_back(block.apu, block.apu + block.layout.size() as u32);
    #[cfg(test)]
    {
        heap.deallocs += 1;
    }
    drop(heap);
    // SAFETY: allocated by `heap_alloc_in` with this layout, and `pins == 0`.
    unsafe { std::alloc::dealloc(ptr, block.layout) };
}

/// Sizes the heap once, before anything is allocated from it. The console
/// reserves both parts up front; we allocate per block, so the sizes only
/// decide whether the call is valid.
// shortcut: the cached and non-cached sizes are not enforced as limits;
// enforce them if a title relies on running out.
pub extern "system" fn ApuCreateHeap(cached: u32, _non_cached: u32) -> HRESULT {
    const ALREADY_ALLOCATED: HRESULT = 0x8ACA_0001_u32 as i32;
    if cached == 0 {
        return E_INVALIDARG;
    }
    let mut heap = lock(&HEAP);
    if heap.created {
        return ALREADY_ALLOCATED;
    }
    heap.created = true;
    heap.free.insert(APU_BASE, u32::MAX);
    S_OK
}

/// The host address of a device address, null outside the heap.
pub extern "system" fn ApuMapApuAddress(apu: u32) -> *mut c_void {
    heap_unmap(apu).map_or(std::ptr::null_mut(), |p| p.cast())
}

/// The device address of any byte of a heap block, 0 elsewhere.
fn heap_map(ptr: usize) -> u32 {
    heap_map_in(&HEAP, ptr)
}

fn heap_map_in(heap_lock: &Mutex<Heap>, ptr: usize) -> u32 {
    let heap = lock(heap_lock);
    match heap.blocks.range(..=ptr).next_back() {
        Some((&start, block)) if !block.pending_free && ptr < start + block.size.max(1) => {
            block.apu + (ptr - start) as u32
        }
        _ => 0,
    }
}

/// The host address of a device address, if a heap block holds it.
fn heap_unmap(apu: u32) -> Option<*mut u8> {
    heap_unmap_in(&HEAP, apu)
}

fn heap_unmap_in(heap_lock: &Mutex<Heap>, apu: u32) -> Option<*mut u8> {
    let heap = lock(heap_lock);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = heap.blocks.get(&host)?;
    if block.pending_free {
        return None;
    }
    (apu < start.saturating_add(block.size.max(1) as u32))
        .then(|| (host + (apu - start) as usize) as *mut u8)
}

/// Scoped pin on a byte range inside a live APU heap block.
///
/// Holds a reference count (`Block::pins`) so concurrent `ApuFree` defers
/// `dealloc` until every pin drops. Slices borrowed from the pin cannot
/// outlive the guard.
struct HeapPin<'a> {
    heap: &'a Mutex<Heap>,
    host_base: usize,
    ptr: *mut u8,
    len: usize,
}

impl HeapPin<'_> {
    /// Borrows the pinned range for reading; lifetime is tied to `&self`.
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: `ptr..ptr + len` lies within a pinned block whose
        // deallocation is deferred until this guard drops.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// Copies the pinned range into `dst`.
    #[cfg(test)]
    fn read_into(&self, dst: &mut [u8]) {
        assert_eq!(dst.len(), self.len);
        if self.len > 0 {
            // SAFETY: pinned block is live for `&self`; `dst` is distinct.
            unsafe { std::ptr::copy_nonoverlapping(self.ptr, dst.as_mut_ptr(), self.len) };
        }
    }

    /// Copies `src` into the pinned range.
    fn write_from(&self, src: &[u8]) {
        assert_eq!(src.len(), self.len);
        if self.len > 0 {
            // SAFETY: pinned block is live for `&self`; `src` is distinct.
            unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), self.ptr, self.len) };
        }
    }

    /// Writes a 32-bit notification word into a pinned range.
    fn write_u32_volatile(&self, value: u32) {
        assert!(self.len >= std::mem::size_of::<u32>());
        if (self.ptr as usize).is_multiple_of(std::mem::align_of::<u32>()) {
            // SAFETY: pinned, in-bounds, and 4-byte aligned.
            unsafe { self.ptr.cast::<u32>().write_volatile(value) };
        } else {
            // SAFETY: pinned and in-bounds; unaligned address written bytewise.
            unsafe { self.ptr.cast::<u32>().write_unaligned(value) };
        }
    }
}

impl Drop for HeapPin<'_> {
    fn drop(&mut self) {
        let dealloc = {
            let mut heap = lock(self.heap);
            let Some(block) = heap.blocks.get_mut(&self.host_base) else {
                return;
            };
            debug_assert!(block.pins > 0);
            block.pins = block.pins.saturating_sub(1);
            if block.pins == 0 && block.pending_free {
                let block = heap.blocks.remove(&self.host_base).unwrap();
                heap.give_back(block.apu, block.apu + block.layout.size() as u32);
                #[cfg(test)]
                {
                    heap.deallocs += 1;
                }
                Some((self.host_base as *mut u8, block.layout))
            } else {
                None
            }
        };
        if let Some((ptr, layout)) = dealloc {
            // SAFETY: allocated by `heap_alloc_in` with this layout, and the
            // last pin has now dropped.
            unsafe { std::alloc::dealloc(ptr, layout) };
        }
    }
}

/// Pins `len` bytes of title memory at a device address, if one live heap
/// block holds the entire range `[apu, apu + len)`.
fn heap_pin(apu: u32, len: usize) -> Option<HeapPin<'static>> {
    heap_pin_in(&HEAP, apu, len)
}

fn heap_pin_in(heap_lock: &Mutex<Heap>, apu: u32, len: usize) -> Option<HeapPin<'_>> {
    let mut heap = lock(heap_lock);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = heap.blocks.get_mut(&host)?;
    if block.pending_free {
        return None;
    }
    let offset = (apu - start) as usize;
    let end = offset.checked_add(len)?;
    if offset >= block.size || end > block.size {
        return None;
    }
    block.pins = block.pins.checked_add(1)?;
    let ptr = (host + offset) as *mut u8;
    Some(HeapPin {
        heap: heap_lock,
        host_base: host,
        ptr,
        len,
    })
}

pub extern "system" fn ApuAlloc(
    out: *mut *mut c_void,
    apu: *mut u32,
    size: u32,
    align: u32,
    _flags: u32,
) -> HRESULT {
    if out.is_null() || size == 0 || align < 4 || !align.is_power_of_two() {
        return E_INVALIDARG;
    }
    let Some((ptr, address)) = heap_alloc(size as usize, align as usize) else {
        return E_OUTOFMEMORY;
    };
    // SAFETY: checked non-null; optional out parameter checked below.
    unsafe {
        out.write(ptr.cast());
        if !apu.is_null() {
            apu.write(address);
        }
    }
    S_OK
}

pub extern "system" fn ApuFree(ptr: *mut c_void) {
    heap_free(ptr.cast());
}

pub extern "system" fn ApuMapVirtualAddress(ptr: *const c_void) -> u32 {
    heap_map(ptr as usize)
}

pub extern "system" fn ApuIsVirtualAddressValid(ptr: *const c_void, align: u32) -> bool {
    let apu = heap_map(ptr as usize);
    apu != 0 && (align == 0 || apu.is_multiple_of(align))
}

// SHAPE context arrays.

/// Six counts (rate conversion, EQ/compression, filter/volume, DMA, XMA,
/// PCM), then the six arrays and their device addresses.
#[repr(C, packed)]
pub struct ShapeContexts {
    counts: [u32; 6],
    arrays: [*mut c_void; 6],
    apu: [u32; 6],
}

/// Bytes per context: rate conversion, DMA and XMA as fmod clears them;
/// the others (not seen yet) get a generous upper bound.
const CONTEXT_BYTES: [usize; 6] = [32, 256, 256, 16, 64, 256];

static CONTEXTS: Mutex<Option<[usize; 6]>> = Mutex::new(None);

pub extern "system" fn AcpHalAllocateShapeContexts(contexts: *mut ShapeContexts) -> HRESULT {
    if contexts.is_null() {
        return E_INVALIDARG;
    }
    let mut allocated = lock(&CONTEXTS);
    if allocated.is_some() {
        return E_FAIL;
    }
    // SAFETY: the title passes its request; packed fields are copied out.
    let counts = unsafe { std::ptr::addr_of!((*contexts).counts).read_unaligned() };
    let mut arrays: [*mut c_void; 6] = [std::ptr::null_mut(); 6];
    let mut addresses = [0u32; 6];
    for i in 0..6 {
        if counts[i] == 0 {
            continue;
        }
        let Some((ptr, apu)) = heap_alloc(counts[i] as usize * CONTEXT_BYTES[i], 256) else {
            arrays.iter().for_each(|&p| heap_free(p.cast()));
            return E_OUTOFMEMORY;
        };
        (arrays[i], addresses[i]) = (ptr.cast(), apu);
    }
    // SAFETY: as above.
    unsafe {
        std::ptr::addr_of_mut!((*contexts).arrays).write_unaligned(arrays);
        std::ptr::addr_of_mut!((*contexts).apu).write_unaligned(addresses);
    }
    *allocated = Some(arrays.map(|p| p as usize));
    let mut xma = XMA.write().unwrap_or_else(|e| e.into_inner());
    xma.array = arrays[4] as usize;
    xma.slots = (0..counts[4]).map(|_| Slot::new()).collect();
    S_OK
}

pub extern "system" fn AcpHalReleaseShapeContexts() -> HRESULT {
    match lock(&CONTEXTS).take() {
        Some(arrays) => {
            *XMA.write().unwrap_or_else(|e| e.into_inner()) = Xma::EMPTY;
            arrays.iter().for_each(|&p| heap_free(p as *mut u8));
            S_OK
        }
        None => E_FAIL,
    }
}

// The XMA decoder.
//
// An XMA context (16 words in the shared context array) names up to two
// input buffers of 2 KiB packets, a ring of 256-byte output blocks the
// hardware fills with 16-bit PCM, and the read offset the title advances
// by command. Words and bit fields, as titles write them:
// 0: input 0 size in packets (0-11), loop count (12-19, 255 forever),
//    valid inputs (20-21), output size in blocks (22-26), write block
//    (27-31, hardware);
// 1: input 1 size (0-11), loop end subframe (12-13), loop start subframes
//    to skip (17-19), subframes to skip at the start (24-26), sample rate
//    (27-28: 24, 32, 44.1, 48 kHz), stereo (29), output writable (31);
// 2: read position in bits (0-25), error status (26-30), error (31);
// 3: loop start in bits (0-25); 4: loop end in bits (0-25), current input
//    (31); 5, 6: input addresses; 7: output address; 8: overlap buffer;
//    9: read block (0-4).
// Titles read back only the write block, "writable" and the read block,
// and take whatever lies between read and write.
//
// The overlap buffer. A stream longer than one context's input goes on
// in the next context of its voice, and the title copies the overlap
// buffer between the two: the decoder's state at the end of one block of
// the stream, for the next. Every frame's window overlaps the frame
// before it, so a context that started from a cold state got its whole
// first frame wrong (512 samples, 10.7 ms at 48 kHz, faded in from
// silence; `larp_formats` `a_cold_decoder_at_a_block_join_loses_the_overlap`):
// a seam at every join. Our decoder's state does not fit there, so the
// buffer holds a mark of ours and a token ([`mark_overlap`], written when
// the context is enabled), and the state itself is kept here under that
// token when the context's input runs out ([`Kept`]). A context whose
// overlap buffer holds the token of a state kept within the last second
// takes it up and continues the stream; any other starts cold, as before.
//
// Locks. The title sends its commands from its time-critical mixer thread,
// and on the console none of them waits for the decoder, which is
// hardware. Here the decoder is a thread of ours (raised to the audio
// priority, [`raise_priority`], but still preemptible), and a lock it
// holds while it is preempted holds the mixer for as long (a waiter's
// priority is not passed on to the holder). So a context has two locks,
// each held over no more than it guards:
// - `ring`, over the ring's words that both sides write: the read block
//   and "writable" (set) by the read command, the write block and
//   "writable" (cleared) by the decoder. The decoder takes it once a
//   block, when the block's samples are in place, for those words alone.
//   A read command takes no other lock, so it never waits for decoding.
// - `voice`, over the decoding state. The decoder holds it for one output
//   block and then goes on to the next context (`Xma::pump`), so enabling
//   or disabling a context waits for one block's decoding at most, and
//   when many rings are empty at once (after a load) every voice has its
//   first block before any has its second.
// Where both are held, `voice` is taken first.

use larp_formats::xma;

const ENABLE_XMA: u32 = 5;
const ENABLE_XMAS: u32 = 6;
const DISABLE_XMA: u32 = 7;
const DISABLE_XMAS: u32 = 8;
const ADVANCE_XMA_READ: u32 = 18;

const BLOCK_BYTES: usize = 256;
const SAMPLES_PER_BLOCK: usize = BLOCK_BYTES / 2;
/// Error status: the input ran out.
const INPUT_INVALID: u32 = 4;

struct Voice {
    decoder: Option<xma::Decoder>,
    framer: xma::Framer,
    pcm_scratch: Vec<i16>,
    pcm: VecDeque<i16>,
    /// Samples per channel still to drop (start or loop subframe skips).
    skip: usize,
    ended: bool,
    trace: Trace,
    /// The token in this context's overlap buffer, under which its state
    /// is kept for the context that continues the stream (none without a
    /// buffer we can write).
    overlap: Option<u32>,
    /// The token its overlap buffer held when it was enabled: the context
    /// whose stream it continues, taken up at its first frame.
    continues: Option<u32>,
    /// Its state is kept already.
    kept: bool,
}

/// What a voice did, for the debug log when it is disabled.
struct Trace {
    since: Instant,
    /// Samples per channel written to the ring.
    produced: usize,
    frames: u32,
    bad_frames: u32,
    /// The loudest sample written.
    peak: i16,
    /// Milliseconds after enabling when the input ran out.
    ended_ms: Option<u128>,
    /// TEMPORARY (phone audio): the stall line was written for this voice.
    stall_said: bool,
}

/// What the title took from a context's ring since it was enabled, for
/// the debug log: blocks (command 18), how often, and how often less than
/// the whole ring.
#[derive(Clone, Copy, Default)]
struct Taken {
    blocks: usize,
    takes: u32,
    partial_takes: u32,
    /// When the title's read last emptied the ring while the context had
    /// input left, and how many blocks the title took (whose play time is the
    /// refill budget); cleared by the decoder's next block.
    emptied_at: Option<(Instant, u32)>,
}

/// A context's state on our side, under its two locks (the text above).
struct Slot {
    /// `Some` while the context is enabled.
    voice: Mutex<Option<Voice>>,
    /// Held over every write of the ring's shared words.
    ring: Mutex<Taken>,
    /// True while the decoder still holds decoded (or pending-flush) PCM for
    /// this context after all input packets have been consumed.
    pcm_buffered: AtomicBool,
    /// Its underruns and late refills since the last audio line.
    counts: telemetry::Counts,
}

impl Slot {
    fn new() -> Slot {
        Slot {
            voice: Mutex::new(None),
            ring: Mutex::new(Taken::default()),
            pcm_buffered: AtomicBool::new(false),
            counts: telemetry::Counts::new(),
        }
    }
}

/// Sample rates by the context's rate field.
const RATES: [u32; 4] = [24_000, 32_000, 44_100, 48_000];

fn rate(context: Context) -> u32 {
    RATES[context.field(1, 27, 2) as usize]
}

/// How long one output block plays.
fn block_play_time(context: Context) -> Duration {
    Duration::from_secs_f64((SAMPLES_PER_BLOCK / context.channels()) as f64 / f64::from(rate(context)))
}

// Overlap hand-overs (the overlap buffer's text above).

/// The first word of an overlap buffer we marked; the second is a token.
const OVERLAP_MARK: u32 = u32::from_le_bytes(*b"LXOV");
static NEXT_TOKEN: AtomicU32 = AtomicU32::new(1);

/// A decoder state kept for the context that continues a stream.
struct Kept {
    token: u32,
    decoder: xma::Decoder,
    channels: usize,
    rate: u32,
    at: Instant,
}

/// How long a state is kept, and how many at most (the oldest go first).
const KEPT_FOR: Duration = Duration::from_secs(1);
const KEPT_MAX: usize = 64;

static KEPT: Mutex<VecDeque<Kept>> = Mutex::new(VecDeque::new());

fn keep(token: u32, decoder: xma::Decoder, channels: usize, rate: u32) {
    let mut kept = lock(&KEPT);
    kept.retain(|k| k.at.elapsed() < KEPT_FOR && k.token != token);
    if kept.len() >= KEPT_MAX {
        kept.pop_front();
    }
    kept.push_back(Kept {
        token,
        decoder,
        channels,
        rate,
        at: Instant::now(),
    });
}

/// The state kept under `token`, taken, if it is recent and of a stream
/// of the same channels and rate.
fn take_kept(token: u32, channels: usize, rate: u32) -> Option<xma::Decoder> {
    let mut kept = lock(&KEPT);
    let i = kept.iter().position(|k| k.token == token)?;
    let k = kept.remove(i)?;
    (k.at.elapsed() < KEPT_FOR && k.channels == channels && k.rate == rate).then_some(k.decoder)
}

fn next_token(counter: &AtomicU32) -> u32 {
    let mut prev = counter.load(Ordering::Relaxed);
    loop {
        let token = if prev == 0 { 1 } else { prev };
        let next = if token == u32::MAX { 1 } else { token + 1 };
        match counter.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return token,
            Err(actual) => prev = actual,
        }
    }
}

/// Reads the token the context's overlap buffer (word 8) holds, if it is
/// one of ours, and writes a new one there for this context. Both none
/// when the context has no overlap buffer in the heap.
fn mark_overlap(context: Context) -> (Option<u32>, Option<u32>) {
    let address = context.get(8);
    let Some(buffer) = (address != 0).then(|| heap_pin(address, 8)).flatten() else {
        return (None, None);
    };
    let bytes = buffer.as_bytes();
    let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let found = (word(0) == OVERLAP_MARK && word(4) != 0).then(|| word(4));
    let ours = next_token(&NEXT_TOKEN);
    let mut mark = [0u8; 8];
    mark[..4].copy_from_slice(&OVERLAP_MARK.to_le_bytes());
    mark[4..].copy_from_slice(&ours.to_le_bytes());
    buffer.write_from(&mark);
    (found, Some(ours))
}

struct Xma {
    /// Host address of the context array.
    array: usize,
    /// One entry per context.
    slots: Vec<Slot>,
}

impl Xma {
    const EMPTY: Xma = Xma {
        array: 0,
        slots: Vec::new(),
    };
}

/// `m`'s guard for a command of the title's; a diagnostics build keeps the
/// longest wait for one (the report's line).
fn lock_for_command<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    #[cfg(feature = "diagnostics")]
    let at = Instant::now();
    let guard = lock(m);
    #[cfg(feature = "diagnostics")]
    count::WAIT_US.fetch_max(at.elapsed().as_micros() as u64, Ordering::Relaxed);
    guard
}

/// Counts for the diagnostics report's line.
#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) static ENABLES: AtomicU64 = AtomicU64::new(0);
    pub(super) static DISABLES: AtomicU64 = AtomicU64::new(0);
    pub(super) static READS: AtomicU64 = AtomicU64::new(0);
    /// Read commands that left a ring empty while its context had input.
    pub(super) static DRAINED: AtomicU64 = AtomicU64::new(0);
    /// The longest wait of a command for a context's lock.
    pub(super) static WAIT_US: AtomicU64 = AtomicU64::new(0);
    /// The decoder's longest pass, and its longest rest between two passes
    /// after one that found contexts enabled.
    pub(super) static PASS_US: AtomicU64 = AtomicU64::new(0);
    pub(super) static REST_US: AtomicU64 = AtomicU64::new(0);
    /// Contexts enabled at the decoder's last pass.
    pub(super) static ACTIVE: AtomicU64 = AtomicU64::new(0);

    /// The report's line (`larp_gpu::on_report`); none while no context is
    /// enabled and no command came.
    pub(super) fn report() {
        let [enables, disables, reads, drained, wait, pass, rest] =
            [&ENABLES, &DISABLES, &READS, &DRAINED, &WAIT_US, &PASS_US, &REST_US].map(|n| n.swap(0, Relaxed));
        let active = ACTIVE.load(Relaxed);
        if active + enables + disables + reads == 0 {
            return;
        }
        tracing::debug!(
            "XMA since the last line: {active} contexts enabled at the decoder's last pass; the title's commands: \
             {enables} enables, {disables} disables, {reads} reads, the longest wait of one for a context's lock \
             {wait} us; {drained} reads left a ring empty whose context had input (the title took all that was \
             decoded); the decoder's longest pass {pass} us, its longest rest between passes with contexts enabled \
             {rest} us (2000 asked)"
        );
    }
}

/// Written only when the context arrays are allocated or released.
static XMA: RwLock<Xma> = RwLock::new(Xma::EMPTY);

fn xma() -> RwLockReadGuard<'static, Xma> {
    XMA.read().unwrap_or_else(|e| e.into_inner())
}

/// A context's words in title memory.
#[derive(Clone, Copy)]
struct Context(*mut u32);

impl Context {
    fn get(self, word: usize) -> u32 {
        // SAFETY: inside the context array; the title reads and writes it
        // concurrently, like the hardware's.
        unsafe { self.0.add(word).read_volatile() }
    }

    fn set(self, word: usize, value: u32) {
        // SAFETY: as above.
        unsafe { self.0.add(word).write_volatile(value) }
    }

    fn field(self, word: usize, shift: u32, bits: u32) -> u32 {
        (self.get(word) >> shift) & ((1 << bits) - 1)
    }

    fn set_field(self, word: usize, shift: u32, bits: u32, value: u32) {
        let mask = ((1u32 << bits) - 1) << shift;
        self.set(word, (self.get(word) & !mask) | ((value << shift) & mask));
    }

    fn channels(self) -> usize {
        1 + self.field(1, 29, 1) as usize
    }
}

impl Xma {
    fn context(&self, index: u32) -> Option<Context> {
        ((index as usize) < self.slots.len() && self.array != 0)
            .then(|| Context((self.array + index as usize * 64) as *mut u32))
    }

    fn enable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let mut voice = lock_for_command(&slot.voice);
        context.set_field(2, 26, 6, 0);
        let (continues, overlap) = mark_overlap(context);
        match (continues, overlap) {
            (_, None) => telemetry::NO_BUFFER.fetch_add(1, Ordering::Relaxed),
            (None, Some(_)) => telemetry::FRESH.fetch_add(1, Ordering::Relaxed),
            // Counted when its first frame takes the state up (or finds none).
            (Some(_), Some(_)) => 0,
        };
        tracing::trace!(
            index,
            words = ?(0..10).map(|w| format!("{:08x}", context.get(w))).collect::<Vec<_>>(),
            "XMA voice: enabled"
        );
        *voice = Some(Voice {
            decoder: None,
            framer: xma::Framer::new(),
            pcm_scratch: Vec::new(),
            pcm: VecDeque::new(),
            skip: context.field(1, 24, 3) as usize * xma::SUBFRAME_SAMPLES,
            ended: false,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
                stall_said: false,
            },
            overlap,
            continues,
            kept: false,
        });
        *lock(&slot.ring) = Taken::default();
        slot.pcm_buffered.store(false, Ordering::Release);
        drop(voice);
        #[cfg(feature = "diagnostics")]
        count::ENABLES.fetch_add(1, Ordering::Relaxed);
    }

    fn disable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let (voice, taken) = {
            let mut voice = lock_for_command(&slot.voice);
            slot.pcm_buffered.store(false, Ordering::Release);
            (voice.take(), *lock(&slot.ring))
        };
        #[cfg(feature = "diagnostics")]
        count::DISABLES.fetch_add(1, Ordering::Relaxed);
        let Some(mut voice) = voice else {
            return;
        };
        // Ended with every decoded sample written and all input consumed,
        // before the decoder saw its input run out: its state is still the
        // stream's. Never keep state on a mid-stream stop or seek.
        let input_used_up = voice.ended || context.field(0, 20, 2) == 0;
        if input_used_up
            && let (Some(token), false, true) = (voice.overlap, voice.kept, voice.pcm.is_empty())
            && let Some(decoder) = voice.decoder.take()
        {
            keep(token, decoder, context.channels(), rate(context));
        }
        let t = &voice.trace;
        // TEMPORARY (phone audio): a voice that decoded bad frames or wrote nothing but zeros.
        {
            static SAID: AtomicU32 = AtomicU32::new(0);
            if (t.bad_frames > 0 || t.peak == 0) && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
                tracing::debug!(
                    index,
                    ms = t.since.elapsed().as_millis(),
                    produced = t.produced,
                    frames = t.frames,
                    bad_frames = t.bad_frames,
                    peak = t.peak,
                    input_ended_ms = ?t.ended_ms,
                    "XMA voice: disabled with bad frames or no sound"
                );
            }
        }
        tracing::trace!(
            index,
            ms = t.since.elapsed().as_millis(),
            produced = t.produced,
            taken = taken.blocks * SAMPLES_PER_BLOCK / context.channels(),
            takes = taken.takes,
            partial_takes = taken.partial_takes,
            frames = t.frames,
            bad_frames = t.bad_frames,
            peak = t.peak,
            input_ended_ms = ?t.ended_ms,
            read_bit = context.field(2, 0, 26),
            input_bits = context.field(0, 0, 12) * xma::PACKET_BYTES as u32 * 8,
            "XMA voice: disabled"
        );
    }

    /// Moves the title's read block on, which frees output space.
    fn advance_read(&self, index: u32, blocks: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        // The decoder writes "writable" too, and its write block against
        // this read block.
        let slot = &self.slots[index as usize];
        let mut taken = lock_for_command(&slot.ring);
        let size = context.field(0, 22, 5).max(1);
        let write = context.field(0, 27, 5);
        // Input left: not yet errored out, and either an input buffer is still
        // valid or the decoder still holds buffered samples to write out.
        let input_left = context.field(2, 31, 1) == 0
            && (context.field(0, 20, 2) != 0 || slot.pcm_buffered.load(Ordering::Acquire));
        // Empty: writable, and the write block at the read block.
        if input_left && context.field(1, 31, 1) == 1 && write == context.field(9, 0, 5) {
            slot.counts.underrun();
        }
        // The count is the title's: reduced first, so the sum stays small.
        let read = (context.field(9, 0, 5) + blocks % size) % size;
        context.set_field(9, 0, 5, read);
        if blocks > 0 {
            context.set_field(1, 31, 1, 1);
            if input_left && read == write {
                taken.emptied_at = Some((Instant::now(), blocks.min(size).max(1)));
            }
        }
        taken.blocks += blocks as usize;
        taken.takes += 1;
        taken.partial_takes += u32::from(blocks < size);
        #[cfg(feature = "diagnostics")]
        {
            count::READS.fetch_add(1, Ordering::Relaxed);
            // Empty (writable, and the write block at the read block) before the input ran out.
            if context.field(1, 31, 1) == 1 && context.field(0, 27, 5) == read && input_left {
                count::DRAINED.fetch_add(1, Ordering::Relaxed);
            }
        }
        drop(taken);
    }

    /// Fills every enabled context's output as far as it has room, going
    /// round the contexts a block at a time (the locks' text above).
    /// `busy` is the caller's list, kept between calls for its memory.
    /// Returns how many contexts are enabled.
    fn pump(&self, busy: &mut Vec<u32>) -> u32 {
        self.pump_with_mode(busy, host_audio::audio_mode())
    }

    fn pump_with_mode(&self, busy: &mut Vec<u32>, mode: host_audio::AudioMode) -> u32 {
        let start = Instant::now();
        busy.clear();
        busy.extend(0..self.slots.len() as u32);
        let mut active = 0;
        let mut first = true;
        // Each round keeps the contexts it wrote a block for (or decoded ahead in low_latency mode).
        while !busy.is_empty() {
            busy.retain(|&index| {
                let Some(context) = self.context(index) else {
                    return false;
                };
                let slot = &self.slots[index as usize];
                let mut voice = lock(&slot.voice);
                let Some(voice) = &mut *voice else {
                    return false;
                };
                active += u32::from(first);
                step_with_mode(index, context, voice, slot, mode)
            });
            first = false;
        }
        let took = start.elapsed();
        telemetry::PASS_US.fetch_max(took.as_micros() as u64, Ordering::Relaxed);
        if took.as_millis() >= 4 {
            tracing::debug!(active, ms = took.as_millis(), "XMA decoding: a slow pass");
        }
        #[cfg(feature = "diagnostics")]
        {
            count::PASS_US.fetch_max(took.as_micros() as u64, Ordering::Relaxed);
            count::ACTIVE.store(u64::from(active), Ordering::Relaxed);
        }
        active
    }
}

/// Target decoded-ahead PCM buffer in `low_latency` mode when a context's
/// output ring is already full.
const DECODE_AHEAD_SAMPLES: usize = 8 * SAMPLES_PER_BLOCK;

/// Decodes and writes one output block of an enabled context whose ring
/// has room; false when it wrote none (the ring full, the input used up,
/// or nothing decoded this time). In `low_latency` mode, a full ring
/// decodes ahead one frame per round-robin turn up to [`DECODE_AHEAD_SAMPLES`].
fn step_with_mode(
    index: u32,
    context: Context,
    voice: &mut Voice,
    slot: &Slot,
    mode: host_audio::AudioMode,
) -> bool {
    let ring = &slot.ring;
    let size = context.field(0, 22, 5);
    if size == 0 {
        return false;
    }
    // TEMPORARY (phone audio): the title disables a context once it has taken the samples it
    // expects (`aud_xma_voice_update`); one whose input is used up and that stays enabled was
    // given fewer than that, and its voice never finishes.
    let t = &mut voice.trace;
    if voice.ended
        && voice.pcm.is_empty()
        && !t.stall_said
        && t.ended_ms.is_some_and(|ended| t.since.elapsed().as_millis() > ended + 1000)
    {
        t.stall_said = true;
        tracing::debug!(
            index,
            produced = t.produced,
            taken = lock(ring).blocks * SAMPLES_PER_BLOCK / context.channels(),
            frames = t.frames,
            bad_frames = t.bad_frames,
            input_ended_ms = ?t.ended_ms,
            read_bit = context.field(2, 0, 26),
            input_bits = context.field(0, 0, 12) * xma::PACKET_BYTES as u32 * 8,
            "XMA voice: input used up and still enabled 1 s later (expected 0)"
        );
    }
    // Full. Only the decoder clears "writable", so room seen here without the ring's lock is
    // still there when the block is written.
    if context.field(1, 31, 1) == 0 {
        if mode != host_audio::AudioMode::LowLatency
            || voice.ended
            || voice.pcm.len() >= DECODE_AHEAD_SAMPLES
            || context.field(0, 20, 2) == 0
        {
            return false;
        }
        let before = voice.pcm.len();
        let progressed = decode(context, voice);
        let has_more_pcm = !voice.pcm.is_empty()
            || (voice.overlap.is_none() && voice.decoder.is_some() && !voice.ended);
        slot.pcm_buffered.store(has_more_pcm, Ordering::Release);
        return progressed
            && voice.pcm.len() > before
            && !voice.ended
            && voice.pcm.len() < DECODE_AHEAD_SAMPLES
            && context.field(0, 20, 2) != 0;
    }
    // One decode step can leave less than a block (a switch of input buffer, a start skip
    // of whole subframes), so it is repeated until a block is there or the stream ends; a
    // tail shorter than a block still goes out. Sixteen steps without a sample give up.
    let decoding = Instant::now();
    let mut empty_steps = 0u32;
    while voice.pcm.len() < SAMPLES_PER_BLOCK {
        let before = voice.pcm.len();
        if !decode(context, voice) {
            if voice.pcm.is_empty() {
                return false;
            }
            break;
        }
        if voice.pcm.len() == before {
            empty_steps += 1;
            if empty_steps > 16 {
                return false;
            }
        } else {
            empty_steps = 0;
        }
    }
    // The write block is the decoder's alone to move, and the title takes nothing past it:
    // the samples go in before the ring's lock.
    let write = context.field(0, 27, 5);
    let Some(address) = context.get(7).checked_add(write * BLOCK_BYTES as u32) else {
        return false;
    };
    let Some(out) = heap_pin(address, BLOCK_BYTES) else {
        return false;
    };
    let mut block = [0u8; BLOCK_BYTES];
    for pair in block.as_chunks_mut::<2>().0 {
        let sample = voice.pcm.pop_front().unwrap_or(0);
        voice.trace.peak = voice.trace.peak.max(sample.saturating_abs());
        pair.copy_from_slice(&sample.to_le_bytes());
    }
    out.write_from(&block);
    telemetry::DECODE.record(decoding.elapsed().as_micros() as u64);
    voice.trace.produced += SAMPLES_PER_BLOCK / context.channels();
    let has_more_pcm = !voice.pcm.is_empty()
        || (voice.overlap.is_none() && voice.decoder.is_some() && !voice.ended);
    slot.pcm_buffered.store(has_more_pcm, Ordering::Release);
    let write = (write + 1) % size;
    let mut taken = lock(ring);
    if let Some((emptied, queued_blocks)) = taken.emptied_at.take() {
        slot.counts.refilled(emptied.elapsed(), block_play_time(context) * queued_blocks);
    }
    context.set_field(0, 27, 5, write);
    if write == context.field(9, 0, 5) {
        // Full: nothing more until the title advances its read block.
        context.set_field(1, 31, 1, 0);
    }
    true
}

/// The decoder for a context's first frame: the state of the context whose
/// stream it continues (`continues`, the token its overlap buffer held)
/// if that is kept, else a cold one.
fn first_decoder(context: Context, continues: Option<u32>) -> xma::Decoder {
    let (channels, rate) = (context.channels(), rate(context));
    let Some(token) = continues else {
        return xma::Decoder::new(channels, rate);
    };
    match take_kept(token, channels, rate) {
        Some(decoder) => {
            if telemetry::CONTINUED.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::info!(
                    start_skip_subframes = context.field(1, 24, 3),
                    "XMA: a context continues another's stream through its overlap buffer; the decoder's state \
                     carries over (said once)"
                );
            }
            decoder
        }
        None => {
            telemetry::NOT_READY.fetch_add(1, Ordering::Relaxed);
            xma::Decoder::new(channels, rate)
        }
    }
}

/// Decodes the next frame of the current input into `voice.pcm`; false
/// when there is nothing left to decode.
fn decode(context: Context, voice: &mut Voice) -> bool {
    if voice.ended {
        return false;
    }
    let channels = context.channels();
    let mut current = context.field(4, 31, 1);
    let valid = context.field(0, 20, 2);
    if valid & (1 << current) == 0 {
        if valid & (1 << (1 - current)) == 0 {
            // Out of input: when this context has an overlap buffer, keep the
            // decoder state for the continuing context and skip the 256-sample
            // flush tail (otherwise the next context overlap-adds it and those
            // samples are heard twice). Trade-off: an XMA context has no flag
            // distinguishing a continuation from a final chunk, so a stream end
            // given an overlap buffer with no continuation omits the 256-sample
            // tail (5.3 ms at 48 kHz); without an overlap buffer, flush the
            // tail as before.
            if let Some(decoder) = &mut voice.decoder {
                if let (Some(token), false) = (voice.overlap, voice.kept) {
                    keep(token, decoder.clone(), channels, rate(context));
                    voice.kept = true;
                } else if !voice.kept {
                    voice.pcm_scratch.clear();
                    decoder.flush(&mut voice.pcm_scratch);
                    voice.pcm.extend(voice.pcm_scratch.iter().copied());
                }
            }
            voice.ended = true;
            voice.trace.ended_ms = Some(voice.trace.since.elapsed().as_millis());
            context.set_field(2, 26, 5, INPUT_INVALID);
            context.set_field(2, 31, 1, 1);
            return !voice.pcm.is_empty();
        }
        current = 1 - current;
        voice.framer.reset();
        context.set_field(4, 31, 1, current);
        context.set_field(2, 0, 26, 0);
    }
    let (address, packets) = match current {
        0 => (context.get(5), context.field(0, 0, 12)),
        _ => (context.get(6), context.field(1, 0, 12)),
    };
    let Some(input) = heap_pin(address & !0x7ff, packets as usize * xma::PACKET_BYTES) else {
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    let data = input.as_bytes();
    let mut at = context.field(2, 0, 26) as usize;
    if at < 32 {
        voice.framer.reset();
        at = 32 + xma::packet(data, 0).map_or(0, |p| p.first_frame_bit as usize);
    }
    let Some(frame) = voice.framer.read_frame(data, at) else {
        // This input is used up.
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    if voice.decoder.is_none() {
        voice.decoder = Some(first_decoder(context, voice.continues.take()));
    }
    let Some(decoder) = voice.decoder.as_mut() else {
        return false;
    };
    voice.pcm_scratch.clear();
    if voice.pcm_scratch.capacity() < xma::FRAME_SAMPLES * channels {
        voice.pcm_scratch.reserve(xma::FRAME_SAMPLES * channels);
    }
    voice.trace.frames += 1;
    if let Err(e) = decoder.decode(frame.data, frame.bits, &mut voice.pcm_scratch) {
        voice.trace.bad_frames += 1;
        if voice.trace.bad_frames <= 2 {
            tracing::debug!(
                at,
                bits = frame.bits,
                head = ?&frame.data[..frame.data.len().min(8)],
                %e,
                "XMA frame: did not decode"
            );
        }
    }
    let mut next = frame.next.unwrap_or(0);
    let loops = context.field(0, 12, 8);
    let loop_end = context.field(4, 0, 26) as usize;
    let ends_loop = loop_end != 0
        && (frame.start == loop_end
            || (frame.start < loop_end && frame.next.is_none_or(|n| loop_end < n)));
    // The loop start's skip belongs to the next frame: this frame's own skip is used first.
    let mut next_skip = None;
    if loops > 0 && ends_loop {
        let keep = (context.field(1, 12, 2) as usize + 1) * xma::SUBFRAME_SAMPLES * channels;
        voice.pcm_scratch.truncate(keep);
        next = context.field(3, 0, 26) as usize;
        next_skip = Some(context.field(1, 17, 3) as usize * xma::SUBFRAME_SAMPLES);
        voice.framer.reset();
        if loops != 255 {
            context.set_field(0, 12, 8, loops - 1);
        }
    }
    let skip = (voice.skip * channels).min(voice.pcm_scratch.len());
    voice.skip -= skip / channels;
    voice.pcm.extend(&voice.pcm_scratch[skip..]);
    if let Some(skip) = next_skip {
        voice.skip = skip;
    }
    if next == 0 {
        context.set_field(0, 20 + current, 1, 0);
    }
    context.set_field(2, 0, 26, next as u32);
    true
}

/// Starts the decoding thread (and a non-realtime thread for its 5 s log
/// lines) on the first enabled voice, and has it fill rings now: a voice just
/// enabled or read from.
fn wake_decoder() {
    static DECODER: OnceLock<std::thread::Thread> = OnceLock::new();
    DECODER
        .get_or_init(|| {
            let (priority_tx, priority_rx) = std::sync::mpsc::sync_channel::<String>(1);
            let _ = std::thread::Builder::new().name("larp audio log".into()).spawn(move || {
                if let Ok(priority) = priority_rx.recv() {
                    tracing::info!("XMA decoder: thread priority {priority}");
                }
                telemetry::begin();
                loop {
                    let (line, wait) = {
                        let xma = xma();
                        telemetry::tick_or_wait(
                            xma.slots.iter().enumerate().map(|(i, s)| (i as u32, &s.counts)),
                        )
                    };
                    if let Some(line) = line {
                        tracing::info!("{line}");
                    }
                    std::thread::sleep(wait);
                }
            });
            std::thread::Builder::new()
                .name("larp XMA decoder".into())
                .spawn(move || {
                    #[cfg(feature = "diagnostics")]
                    larp_gpu::on_report(count::report);
                    let _priority = raise_priority();
                    let priority = _priority.raised.to_string();
                    let _ = telemetry::PRIORITY.set(priority.clone());
                    let _ = priority_tx.try_send(priority);
                    let mut busy = Vec::new();
                    loop {
                        let _active = xma().pump(&mut busy);
                        #[cfg(feature = "diagnostics")]
                        let rested = Instant::now();
                        // A 256-byte output block lasts 2.7 ms at 48 kHz mono.
                        std::thread::park_timeout(std::time::Duration::from_millis(2));
                        #[cfg(feature = "diagnostics")]
                        if _active > 0 {
                            count::REST_US.fetch_max(rested.elapsed().as_micros() as u64, Ordering::Relaxed);
                        }
                    }
                })
                .map_or_else(|_| std::thread::current(), |h| h.thread().clone())
        })
        .unpark();
}

/// The priority the decoder thread got ([`raise_priority`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Raised {
    /// Joined MMCSS's "Pro Audio" task, as Windows audio engines do.
    ProAudio { task_index: u32 },
    /// MMCSS refused (its error); `THREAD_PRIORITY_HIGHEST` instead.
    Highest { mmcss_error: u32 },
    /// Neither took; the thread stays at normal priority.
    Unchanged { mmcss_error: u32, error: u32 },
}

impl std::fmt::Display for Raised {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Raised::ProAudio { task_index } => write!(f, "MMCSS \"Pro Audio\" (task index {task_index})"),
            Raised::Highest { mmcss_error } => {
                write!(f, "highest (MMCSS \"Pro Audio\" refused, error {mmcss_error})")
            }
            Raised::Unchanged { mmcss_error, error } => write!(
                f,
                "normal: MMCSS \"Pro Audio\" refused (error {mmcss_error}) and highest priority refused (error {error})"
            ),
        }
    }
}

/// RAII guard for the calling thread's audio priority; reverts MMCSS on drop.
struct AudioPriority {
    raised: Raised,
    mmcss: windows_sys::Win32::Foundation::HANDLE,
}

impl Drop for AudioPriority {
    fn drop(&mut self) {
        if !self.mmcss.is_null() {
            // SAFETY: handle returned by `AvSetMmThreadCharacteristicsW` on
            // this thread and reverted once on drop.
            unsafe {
                windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.mmcss);
            }
        }
    }
}

/// Raises the calling thread to the priority Windows gives audio threads:
/// MMCSS's "Pro Audio" task (`avrt.dll`, through `windows-sys`, as
/// `AvSetMmThreadCharacteristicsW`), or else `THREAD_PRIORITY_HIGHEST`. The
/// decoder fills the rings the title's mixer reads; at normal priority it
/// waited behind the title's pipeline builds and texture work.
fn raise_priority() -> AudioPriority {
    raise_priority_with_mode("Pro Audio", host_audio::audio_mode())
}

#[cfg(test)]
fn raise_priority_for(task_name: &str) -> AudioPriority {
    raise_priority_with_mode(task_name, host_audio::AudioMode::Safe)
}

fn raise_priority_with_mode(task_name: &str, mode: host_audio::AudioMode) -> AudioPriority {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Threading::{
        AVRT_PRIORITY_CRITICAL, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority,
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    let task: Vec<u16> = task_name.encode_utf16().chain([0]).collect();
    let mut task_index = 0u32;
    // SAFETY: a NUL-terminated task name and an out parameter; the returned
    // handle is reverted when `AudioPriority` drops.
    let joined = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut task_index) };
    if !joined.is_null() {
        if mode == host_audio::AudioMode::LowLatency {
            // SAFETY: `joined` is a valid MMCSS handle acquired on this thread.
            let ok = unsafe { AvSetMmThreadPriority(joined, AVRT_PRIORITY_CRITICAL) };
            if ok == 0 {
                // SAFETY: plain error query.
                let error = unsafe { GetLastError() };
                tracing::debug!(
                    error,
                    "XMA decoder: AvSetMmThreadPriority(CRITICAL) refused; keeping Pro Audio default"
                );
            }
        }
        return AudioPriority {
            raised: Raised::ProAudio { task_index },
            mmcss: joined,
        };
    }
    // SAFETY: plain calls on the calling thread.
    let raised = unsafe {
        let mmcss_error = GetLastError();
        if SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) != 0 {
            Raised::Highest { mmcss_error }
        } else {
            Raised::Unchanged { mmcss_error, error: GetLastError() }
        }
    };
    AudioPriority {
        raised,
        mmcss: std::ptr::null_mut(),
    }
}

/// The audio summary line, said once as the title ends (`lifecycle`).
pub fn exit_summary() {
    host_audio::shutdown();
    let xma = xma();
    telemetry::summary(xma.slots.iter().enumerate().map(|(i, s)| (i as u32, &s.counts)));
}

/// Runs an XMA command; false for one this does not know.
fn xma_command(command: u32, word: impl Fn(usize) -> Option<u32>) -> bool {
    let xma = xma();
    match command {
        ENABLE_XMA => {
            xma.enable(word(0).unwrap_or(u32::MAX));
            wake_decoder();
        }
        DISABLE_XMA => xma.disable(word(0).unwrap_or(u32::MAX)),
        ENABLE_XMAS | DISABLE_XMAS => {
            for i in 0..xma.slots.len() as u32 {
                if word(i as usize / 32).unwrap_or(0) & (1 << (i % 32)) != 0 {
                    match command {
                        ENABLE_XMAS => xma.enable(i),
                        _ => xma.disable(i),
                    }
                }
            }
            if command == ENABLE_XMAS {
                wake_decoder();
            }
        }
        ADVANCE_XMA_READ => {
            xma.advance_read(word(0).unwrap_or(u32::MAX), word(1).unwrap_or(0));
            wake_decoder();
        }
        _ => return false,
    }
    true
}

// The audio coprocessor.

const LOAD_FLOWGRAPH: u32 = 1;
const REGISTER_MESSAGES: u32 = 2;
const UNREGISTER_MESSAGES: u32 = 3;

const FLOWGRAPH_COMPLETED: u32 = 0x02;
const COMMAND_COMPLETED: u32 = 0x10;
const DISCONNECTED: u32 = 0x80;

/// Audio frames of 128 samples at 48 kHz.
const FRAMES_PER_SECOND: u64 = 375;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Message {
    kind: u32,
    dropped: u32,
    usec: u32,
    data: [u8; 16],
}

struct State {
    connected: bool,
    /// Message kinds the title registered for.
    mask: u32,
    messages: VecDeque<Message>,
    /// Queue size given to `connect`.
    capacity: usize,
    /// Messages lost to a full queue since the last one queued.
    dropped: u32,
    since: Instant,
}

impl State {
    fn usec(&self) -> u64 {
        self.since.elapsed().as_micros() as u64
    }

    fn frame(&self) -> u32 {
        (self.usec() * FRAMES_PER_SECOND / 1_000_000) as u32
    }

    /// Queues a registered message; a full queue drops it and counts it in
    /// the next one that fits.
    fn post(&mut self, kind: u32, data: &[u8]) {
        if self.mask & kind == 0 {
            return;
        }
        if self.messages.len() >= self.capacity {
            self.dropped = self.dropped.saturating_add(1);
            tracing::trace!(kind, dropped = self.dropped, "audio coprocessor: message dropped");
            return;
        }
        let mut message = Message {
            kind,
            dropped: std::mem::take(&mut self.dropped),
            usec: self.usec() as u32,
            data: [0; 16],
        };
        message.data[..data.len()].copy_from_slice(data);
        self.messages.push_back(message);
    }
}

/// The interface object: its method table, then our state.
#[repr(C)]
pub struct Acp {
    vtable: &'static AcpMethods,
    state: Mutex<State>,
}

#[repr(C)]
struct AcpMethods {
    connect: extern "system" fn(*mut Acp, u32, u32) -> HRESULT,
    disconnect: extern "system" fn(*mut Acp) -> HRESULT,
    submit: extern "system" fn(*mut Acp, u32, u64, u32, *const c_void, u32) -> HRESULT,
    pop_message: extern "system" fn(*mut Acp, *mut Message) -> bool,
    message_count: extern "system" fn(*mut Acp) -> u32,
    release: extern "system" fn(*mut Acp),
}

static ACP_METHODS: AcpMethods = AcpMethods {
    connect,
    disconnect,
    submit,
    pop_message,
    message_count,
    release,
};

fn state(this: *mut Acp) -> MutexGuard<'static, State> {
    // SAFETY: title code calls methods on the object `AcpHalCreate` made,
    // which lives until `release`.
    lock(unsafe { &(*this).state })
}

extern "system" fn connect(this: *mut Acp, commands: u32, messages: u32) -> HRESULT {
    if commands == 0 {
        return E_INVALIDARG;
    }
    let mut state = state(this);
    state.connected = true;
    state.capacity = messages as usize;
    S_OK
}

extern "system" fn disconnect(this: *mut Acp) -> HRESULT {
    let mut state = state(this);
    if !state.connected {
        return E_FAIL;
    }
    state.post(DISCONNECTED, &[]);
    state.connected = false;
    S_OK
}

/// Done at once: message registrations take effect, a flowgraph completes
/// unprocessed, a command with an id is acknowledged, and its notification
/// word is set.
extern "system" fn submit(
    this: *mut Acp,
    command: u32,
    id: u64,
    _frame: u32,
    data: *const c_void,
    notification: u32,
) -> HRESULT {
    static SEEN: Mutex<u64> = Mutex::new(0);
    if command < 64 && *lock(&SEEN) & 1 << command == 0 {
        *lock(&SEEN) |= 1 << command;
        tracing::debug!(command, "audio coprocessor: first command of this kind");
    }
    let word = |at: usize| -> Option<u32> {
        // SAFETY: the command's data starts with these u32 fields.
        (!data.is_null()).then(|| unsafe { data.cast::<u32>().add(at).read_unaligned() })
    };
    // The state's lock guards the registrations and the message queue,
    // which an XMA command does not touch, so it is not held across one:
    // the title's other calls on the object (its message reads) do not
    // wait behind a context's lock.
    match command {
        REGISTER_MESSAGES => {
            state(this).mask |= word(0).unwrap_or(0);
        }
        UNREGISTER_MESSAGES => {
            state(this).mask &= !word(0).unwrap_or(0);
        }
        LOAD_FLOWGRAPH => {
            let flowgraph = word(1).unwrap_or(0);
            state(this).post(FLOWGRAPH_COMPLETED, &flowgraph.to_le_bytes());
        }
        _ if xma_command(command, word) => {}
        // shortcut: context updates and the other SHAPE units' commands are
        // acknowledged but not carried out; add them when a title sends
        // them (each kind is logged once above).
        _ => {}
    }
    if id != 0 {
        let mut state = state(this);
        let mut done = [0u8; 16];
        done[..4].copy_from_slice(&command.to_le_bytes());
        done[4..12].copy_from_slice(&id.to_le_bytes());
        done[12..].copy_from_slice(&state.frame().to_le_bytes());
        state.post(COMMAND_COMPLETED, &done);
    }
    if notification != 0
        && let Some(word) = heap_pin(notification, std::mem::size_of::<u32>())
    {
        word.write_u32_volatile(1);
    }
    S_OK
}

extern "system" fn pop_message(this: *mut Acp, out: *mut Message) -> bool {
    let Some(message) = state(this).messages.pop_front() else {
        return false;
    };
    if !out.is_null() {
        // SAFETY: the title passes room for one message.
        unsafe { out.write_unaligned(message) };
    }
    true
}

extern "system" fn message_count(this: *mut Acp) -> u32 {
    state(this).messages.len() as u32
}

extern "system" fn release(this: *mut Acp) {
    // SAFETY: made by `AcpHalCreate` with `Box::into_raw`; released once.
    drop(unsafe { Box::from_raw(this) });
}

pub extern "system" fn AcpHalCreate(out: *mut *mut Acp) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let acp = Box::new(Acp {
        vtable: &ACP_METHODS,
        state: Mutex::new(State {
            connected: false,
            mask: 0,
            messages: VecDeque::new(),
            capacity: 0,
            dropped: 0,
            since: Instant::now(),
        }),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(acp)) };
    host_audio::ensure_started();
    S_OK
}

fn acphal_module() -> HleModule {
    HleModule {
        name: "audio",
        dlls: &["acphal.dll"],
        exports: vec![
            hle_export!(AcpHalAllocateShapeContexts),
            hle_export!(AcpHalReleaseShapeContexts),
            hle_export!(AcpHalCreate),
            hle_export!(ApuAlloc),
            hle_export!(ApuCreateHeap),
            hle_export!(ApuFree),
            hle_export!(ApuIsVirtualAddressValid),
            hle_export!(ApuMapApuAddress),
            hle_export!(ApuMapVirtualAddress),
        ],
    }
}

/// `xaudio2_9.dll` as its own module, so its exports never answer for
/// `acphal.dll` (or the reverse), by import or by `GetProcAddress`.
fn xaudio2_module() -> HleModule {
    let address = host_audio::XAudio2Create as *const () as usize;
    let with_version = host_audio::XAudio2CreateWithVersionInfo as *const () as usize;
    // The SDK import library binds these by ordinal (#1 and #9).
    HleModule {
        name: "audio-xaudio2",
        dlls: &["xaudio2_9.dll"],
        exports: vec![
            crate::HleExport {
                name: "XAudio2Create",
                address,
            },
            crate::HleExport { name: "#1", address },
            crate::HleExport {
                name: "XAudio2CreateWithVersionInfo",
                address: with_version,
            },
            crate::HleExport {
                name: "#9",
                address: with_version,
            },
        ],
    }
}

/// Called when the host itself answers `symbol` of `dll` (import binding or
/// `GetProcAddress`): warns once if it is an `xaudio2_9.dll` creation export
/// that `LARP_AUDIO_DEVICE` routing does not cover.
pub(crate) fn note_host_resolution(dll: &str, symbol: &str) {
    host_audio::note_host_resolution(dll, symbol);
}

/// True when `note_host_resolution` would flag `symbol` (a name or `#n`) of
/// `dll` as a creation export device routing does not cover.
#[cfg(test)]
pub(crate) fn is_unrouted_create_export(dll: &str, symbol: &str) -> bool {
    host_audio::is_unrouted_create_export(dll, symbol)
}

/// `acphal.dll`, plus `xaudio2_9.dll` only when `hook_xaudio2`.
fn modules_with_device(hook_xaudio2: bool) -> Vec<HleModule> {
    let mut modules = vec![acphal_module()];
    if hook_xaudio2 {
        modules.push(xaudio2_module());
    }
    modules
}

pub(crate) fn modules() -> Vec<HleModule> {
    modules_with_device(host_audio::device_env_active())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_while_pinned_defers_dealloc_until_last_pin_drops() {
        let heap = Mutex::new(Heap::new());
        let (ptr, apu) = heap_alloc_in(&heap, 512, 64).expect("alloc failed");

        let pin1 = heap_pin_in(&heap, apu, 512).expect("pin1 failed");
        let pin2 = heap_pin_in(&heap, apu + 64, 128).expect("pin2 failed");

        let pattern: Vec<u8> = (0u8..=127).collect();
        pin2.write_from(&pattern);

        // Free while two pins are active: dealloc must be deferred.
        heap_free_in(&heap, ptr);
        {
            let h = lock(&heap);
            assert_eq!(h.deallocs, 0, "dealloc must not run while pinned");
            let block = h.blocks.get(&(ptr as usize)).expect("block must remain tracked");
            assert!(block.pending_free);
            assert_eq!(block.pins, 2);
            assert!(!h.by_apu.contains_key(&apu), "freed block must be detached from by_apu");
        }
        // New lookups/pins on the freed block must fail immediately.
        assert!(heap_pin_in(&heap, apu, 64).is_none());
        assert!(heap_unmap_in(&heap, apu).is_none());
        assert_eq!(heap_map_in(&heap, ptr as usize), 0);

        // Existing pins remain completely valid to read/write.
        let mut readback = vec![0u8; 128];
        pin2.read_into(&mut readback);
        assert_eq!(readback, pattern);
        assert_eq!(&pin1.as_bytes()[64..192], pattern.as_slice());

        // Dropping the first pin still keeps dealloc deferred.
        drop(pin1);
        {
            let h = lock(&heap);
            assert_eq!(h.deallocs, 0, "dealloc must wait for the last pin");
            assert_eq!(h.blocks[&(ptr as usize)].pins, 1);
        }

        // Dropping the last pin performs dealloc and returns the APU range.
        drop(pin2);
        {
            let h = lock(&heap);
            assert_eq!(h.deallocs, 1);
            assert!(h.blocks.is_empty());
            assert!(h.by_apu.is_empty());
            assert_eq!(h.free.get(&APU_BASE), Some(&u32::MAX));
        }
    }

    #[test]
    fn double_free_is_safe_both_pinned_and_unpinned() {
        let heap = Mutex::new(Heap::new());

        // Unpinned double-free.
        let (ptr1, _) = heap_alloc_in(&heap, 256, 16).expect("alloc1");
        heap_free_in(&heap, ptr1);
        heap_free_in(&heap, ptr1);
        assert_eq!(lock(&heap).deallocs, 1);

        // Pinned double-free, then free again after pin drops.
        let (ptr2, apu2) = heap_alloc_in(&heap, 256, 16).expect("alloc2");
        let pin = heap_pin_in(&heap, apu2, 256).expect("pin2");
        heap_free_in(&heap, ptr2);
        heap_free_in(&heap, ptr2);
        assert_eq!(lock(&heap).deallocs, 1);
        drop(pin);
        assert_eq!(lock(&heap).deallocs, 2);
        heap_free_in(&heap, ptr2);
        assert_eq!(lock(&heap).deallocs, 2);

        // Null / unknown pointer free is a safe no-op.
        heap_free_in(&heap, std::ptr::null_mut());
        assert_eq!(lock(&heap).deallocs, 2);
    }

    #[test]
    fn oob_and_overflow_pin_requests_are_rejected() {
        let heap = Mutex::new(Heap::new());
        let (ptr_a, apu_a) = heap_alloc_in(&heap, 256, 16).expect("alloc a");
        let (ptr_b, apu_b) = heap_alloc_in(&heap, 256, 16).expect("alloc b");

        // Before APU_BASE.
        assert!(heap_pin_in(&heap, 0, 16).is_none());
        assert!(heap_pin_in(&heap, APU_BASE - 1, 1).is_none());

        // Exact bounds succeed.
        assert!(heap_pin_in(&heap, apu_a, 256).is_some());
        assert!(heap_pin_in(&heap, apu_a + 255, 1).is_some());

        // One byte past end of block A (which is block B's start) fails when
        // asking for bytes belonging to A, and past end of block B (unmapped)
        // fails even for 0-length pins.
        assert!(heap_pin_in(&heap, apu_a, 257).is_none());
        assert!(heap_pin_in(&heap, apu_b + 256, 0).is_none());
        assert!(heap_pin_in(&heap, apu_b + 256, 1).is_none());

        // Spanning across two adjacent blocks is rejected.
        assert_eq!(apu_b, apu_a + 256);
        assert!(heap_pin_in(&heap, apu_a + 128, 256).is_none());

        // Arithmetic overflow in `offset + len` is rejected.
        assert!(heap_pin_in(&heap, apu_a + 16, usize::MAX).is_none());
        assert!(heap_pin_in(&heap, apu_a + 16, usize::MAX - 15).is_none());

        heap_free_in(&heap, ptr_a);
        heap_free_in(&heap, ptr_b);
        assert_eq!(lock(&heap).deallocs, 2);
    }

    #[test]
    fn concurrent_pin_and_free_never_uafs() {
        use std::sync::{Arc, Barrier};

        let heap = Arc::new(Mutex::new(Heap::new()));
        for iter in 0..64u8 {
            let (ptr, apu) = heap_alloc_in(&heap, 4096, 64).expect("alloc");
            {
                let pin = heap_pin_in(&heap, apu, 4096).expect("init pin");
                pin.write_from(&vec![iter; 4096]);
            }
            let barrier = Arc::new(Barrier::new(2));
            let h_reader = Arc::clone(&heap);
            let b_reader = Arc::clone(&barrier);
            let reader = std::thread::spawn(move || {
                b_reader.wait();
                for _ in 0..128 {
                    if let Some(pin) = heap_pin_in(&h_reader, apu, 4096) {
                        assert!(pin.as_bytes().iter().all(|&b| b == iter));
                    } else {
                        break;
                    }
                }
            });
            barrier.wait();
            std::thread::yield_now();
            heap_free_in(&heap, ptr);
            reader.join().expect("reader thread panicked");
        }
        let h = lock(&heap);
        assert!(h.blocks.is_empty());
        assert_eq!(h.deallocs, 64);
    }

    // XMA contexts over synthetic packets, run by the decoder's own pass.

    /// Output ring of the tests' contexts, in blocks (the most the field holds).
    const RING: u32 = 31;

    /// A block of the global heap (the decoder pins title memory there).
    struct Memory {
        ptr: *mut u8,
        apu: u32,
    }

    impl Memory {
        fn new(size: usize, align: usize) -> Memory {
            let (ptr, apu) = heap_alloc(size, align).expect("heap memory");
            Memory { ptr, apu }
        }

        fn bytes(&self, len: usize) -> &[u8] {
            // SAFETY: allocated with at least `len` bytes, live until drop.
            unsafe { std::slice::from_raw_parts(self.ptr, len) }
        }

        fn write(&self, at: usize, bytes: &[u8]) {
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.ptr.add(at), bytes.len()) };
        }
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            heap_free(self.ptr);
        }
    }

    /// Contexts in memory of our own, with the decoder's state beside them.
    struct Contexts {
        words: Box<[u32]>,
        xma: Xma,
    }

    impl Contexts {
        fn new(count: usize) -> Contexts {
            let mut words = vec![0u32; count * 16].into_boxed_slice();
            let xma = Xma {
                array: words.as_mut_ptr() as usize,
                slots: (0..count).map(|_| Slot::new()).collect(),
            };
            Contexts { words, xma }
        }

        /// Context `index` set up as a title sets one up: mono 48 kHz,
        /// `input` (whole packets) in input buffer 0, an empty output ring
        /// and `overlap` as its overlap buffer; then enabled.
        fn start(&mut self, index: usize, input: &Memory, packets: u32, ring: &Memory, overlap: Option<&Memory>) {
            self.start_with_ring(index, input, packets, ring, overlap, RING);
        }

        fn start_with_ring(
            &mut self,
            index: usize,
            input: &Memory,
            packets: u32,
            ring: &Memory,
            overlap: Option<&Memory>,
            ring_blocks: u32,
        ) {
            let w = &mut self.words[index * 16..(index + 1) * 16];
            w.fill(0);
            w[0] = packets | 1 << 20 | ring_blocks << 22;
            w[1] = 3 << 27 | 1 << 31;
            w[5] = input.apu;
            w[7] = ring.apu;
            w[8] = overlap.map_or(0, |o| o.apu);
            self.xma.enable(index as u32);
        }

        /// Runs the decoder until it has nothing more to do.
        fn decode(&self) {
            let mut busy = Vec::new();
            for _ in 0..1000 {
                let busy_voice = self.xma.slots.iter().any(|s| {
                    lock(&s.voice).as_ref().is_some_and(|v| !(v.ended && v.pcm.is_empty()))
                });
                if self.xma.pump(&mut busy) == 0 || !busy_voice {
                    return;
                }
            }
            panic!("the decoder never finished");
        }

        /// The samples written to context `index`'s ring so far.
        fn written(&self, index: usize, ring: &Memory) -> Vec<i16> {
            let blocks = (self.words[index * 16] >> 27) as usize;
            ring.bytes(blocks * BLOCK_BYTES)
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b))
                .collect()
        }
    }

    /// Every sample of a stream decoded in one go.
    fn decode_all(data: &[u8]) -> Vec<i16> {
        let mut decoder = xma::Decoder::new(1, 48_000);
        let mut framer = xma::Framer::new();
        let mut out = Vec::new();
        let mut at = Some(32);
        while let Some(pos) = at {
            let frame = framer.read_frame(data, pos).expect("a synthetic frame");
            at = frame.next;
            decoder.decode(frame.data, frame.bits, &mut out).expect("it decodes");
        }
        out
    }

    /// A stream in two blocks, the second in the next context of the
    /// voice, whose overlap buffer the title copied from the first's
    /// (copying the buffer is all a title does, like on the console): the
    /// second context's samples are the stream's, with no seam.
    #[test]
    fn a_context_that_continues_a_stream_has_no_seam() {
        const FRAMES: usize = 3;
        let (first, second) = (xma::synth::packets(FRAMES, 11), xma::synth::packets(FRAMES, 21));
        let stream = decode_all(&[first.as_slice(), second.as_slice()].concat());
        let bytes = FRAMES * xma::PACKET_BYTES;
        let inputs = [Memory::new(bytes, 2048), Memory::new(bytes, 2048)];
        inputs[0].write(0, &first);
        inputs[1].write(0, &second);
        let rings = [Memory::new(RING as usize * BLOCK_BYTES, 256), Memory::new(RING as usize * BLOCK_BYTES, 256)];
        let overlaps = [Memory::new(256, 16), Memory::new(256, 16)];
        let mut contexts = Contexts::new(2);

        contexts.start(0, &inputs[0], FRAMES as u32, &rings[0], Some(&overlaps[0]));
        contexts.decode();
        let a = contexts.written(0, &rings[0]);
        assert_eq!(a, stream[..FRAMES * 512], "the first block decodes as the stream with no extra flush tail");
        // The title copies the overlap buffer on, ends the first context and starts the next.
        overlaps[1].write(0, overlaps[0].bytes(256));
        contexts.xma.disable(0);
        contexts.start(1, &inputs[1], FRAMES as u32, &rings[1], Some(&overlaps[1]));
        contexts.decode();
        let b = contexts.written(1, &rings[1]);
        assert_eq!(
            b,
            stream[FRAMES * 512..],
            "the second block continues the stream (no seam at the join and no extra tail)"
        );
        contexts.xma.disable(1);
    }

    /// Disabling a context mid-stream (stop or seek) must not keep its
    /// decoder state: a new sound reusing that overlap buffer starts cold.
    #[test]
    fn a_mid_stream_disable_does_not_carry_state_into_a_reused_overlap_buffer() {
        const FIRST_FRAMES: usize = 4;
        const SECOND_FRAMES: usize = 2;
        let first = xma::synth::packets(FIRST_FRAMES, 11);
        let second = xma::synth::packets(SECOND_FRAMES, 21);
        let input0 = Memory::new(FIRST_FRAMES * xma::PACKET_BYTES, 2048);
        input0.write(0, &first);
        let input1 = Memory::new(SECOND_FRAMES * xma::PACKET_BYTES, 2048);
        input1.write(0, &second);
        let ring0 = Memory::new(4 * BLOCK_BYTES, 256);
        let ring1 = Memory::new(RING as usize * BLOCK_BYTES, 256);
        let overlap = Memory::new(256, 16);
        let mut contexts = Contexts::new(2);

        // Fill a 4-block ring (exactly 1 frame = 512 samples) out of 4 frames:
        // `voice.pcm` is empty, but input is still valid (3 frames remain).
        contexts.start_with_ring(0, &input0, FIRST_FRAMES as u32, &ring0, Some(&overlap), 4);
        contexts.xma.pump(&mut Vec::new());
        assert_eq!(contexts.words[1] >> 31, 0, "the 4-block ring is full after frame 0");
        assert!(
            lock(&contexts.xma.slots[0].voice).as_ref().expect("enabled").pcm.is_empty(),
            "voice.pcm drained exactly into the 4-block ring"
        );
        // Stop/seek mid-stream, then reuse the same overlap buffer for a new sound.
        contexts.xma.disable(0);
        contexts.start(1, &input1, SECOND_FRAMES as u32, &ring1, Some(&overlap));
        contexts.decode();
        let out = contexts.written(1, &ring1);
        assert_eq!(
            out[..SECOND_FRAMES * 512],
            decode_all(&second)[..],
            "reusing an overlap buffer after a mid-stream disable must start cold"
        );
        contexts.xma.disable(1);
    }

    /// Wrapping past `u32::MAX` never emits 0 and never emits 1 twice.
    #[test]
    fn overlap_tokens_wrap_without_repeating_one_or_zero() {
        let counter = AtomicU32::new(u32::MAX - 1);
        let got = [
            next_token(&counter),
            next_token(&counter),
            next_token(&counter),
            next_token(&counter),
        ];
        assert_eq!(got, [u32::MAX - 1, u32::MAX, 1, 2]);
    }

    /// A context whose overlap buffer the title did not copy (a new
    /// stream) starts cold, as before.
    #[test]
    fn a_context_that_begins_a_stream_starts_cold() {
        const FRAMES: usize = 2;
        let data = xma::synth::packets(FRAMES, 31);
        let input = Memory::new(FRAMES * xma::PACKET_BYTES, 2048);
        input.write(0, &data);
        let ring = Memory::new(RING as usize * BLOCK_BYTES, 256);
        let overlap = Memory::new(256, 16);
        let mut contexts = Contexts::new(1);
        contexts.start(0, &input, FRAMES as u32, &ring, Some(&overlap));
        contexts.decode();
        assert_eq!(contexts.written(0, &ring), decode_all(&data));
        contexts.xma.disable(0);
    }

    /// Every sample of a stream decoded in one go, plus its 256-sample flush tail.
    fn decode_all_with_flush(data: &[u8]) -> Vec<i16> {
        let mut decoder = xma::Decoder::new(1, 48_000);
        let mut framer = xma::Framer::new();
        let mut out = Vec::new();
        let mut at = Some(32);
        while let Some(pos) = at {
            let frame = framer.read_frame(data, pos).expect("a synthetic frame");
            at = frame.next;
            decoder.decode(frame.data, frame.bits, &mut out).expect("it decodes");
        }
        decoder.flush(&mut out);
        out
    }

    /// A context without an overlap buffer (`overlap: None`) flushes its
    /// 256-sample tail when input runs out, matching the pre-PR sample count.
    #[test]
    fn a_context_without_an_overlap_buffer_flushes_its_tail() {
        const FRAMES: usize = 2;
        let data = xma::synth::packets(FRAMES, 37);
        let expected = decode_all_with_flush(&data);
        assert_eq!(expected.len(), FRAMES * 512 + 256);
        let input = Memory::new(FRAMES * xma::PACKET_BYTES, 2048);
        input.write(0, &data);
        let ring = Memory::new(RING as usize * BLOCK_BYTES, 256);
        let mut contexts = Contexts::new(1);
        contexts.start(0, &input, FRAMES as u32, &ring, None);
        contexts.decode();
        assert_eq!(
            contexts.written(0, &ring),
            expected,
            "overlap: None must emit the full decoded stream plus its 256-sample flush tail"
        );
        contexts.xma.disable(0);
    }

    /// Without an overlap buffer, `pcm_buffered` stays set until the 256-sample
    /// flush tail (2 mono blocks) has been written, then clears cleanly.
    #[test]
    fn taking_the_final_blocks_without_overlap_waits_for_flush_tail() {
        let input = Memory::new(xma::PACKET_BYTES, 2048);
        input.write(0, &xma::synth::packets(1, 53));
        let ring = Memory::new(4 * BLOCK_BYTES, 256);
        let mut contexts = Contexts::new(1);
        contexts.start_with_ring(0, &input, 1, &ring, None, 4);
        contexts.xma.pump(&mut Vec::new());
        assert_eq!(contexts.words[1] >> 31, 0, "ring is full with frame 0's 4 blocks");
        assert!(
            contexts.xma.slots[0].pcm_buffered.load(Ordering::Acquire),
            "flush tail is still pending for overlap: None"
        );
        // Taking frame 0's 4 blocks leaves the 2-block flush tail to come.
        contexts.xma.advance_read(0, 4);
        assert!(
            lock(&contexts.xma.slots[0].ring).emptied_at.is_some(),
            "flush tail still pending"
        );
        contexts.xma.pump(&mut Vec::new());
        assert!(
            !contexts.xma.slots[0].pcm_buffered.load(Ordering::Acquire),
            "flush tail written; no more PCM buffered"
        );
        // Taking the final 2 flush-tail blocks leaves nothing pending.
        contexts.xma.advance_read(0, 2);
        assert!(lock(&contexts.xma.slots[0].ring).emptied_at.is_none());
        contexts.xma.advance_read(0, 0);
        assert_eq!(contexts.xma.slots[0].counts.peek(), (0, 0));
        contexts.xma.disable(0);
    }

    /// A context of four input frames and a ring of four blocks, filled.
    fn filled_ring() -> (Contexts, Memory, Memory) {
        const FRAMES: usize = 4;
        let input = Memory::new(FRAMES * xma::PACKET_BYTES, 2048);
        input.write(0, &xma::synth::packets(FRAMES, 41));
        let ring = Memory::new(4 * BLOCK_BYTES, 256);
        let mut contexts = Contexts::new(1);
        contexts.start_with_ring(0, &input, FRAMES as u32, &ring, None, 4);
        let mut busy = Vec::new();
        contexts.xma.pump(&mut busy);
        assert_eq!(contexts.words[1] >> 31, 0, "the ring is full");
        (contexts, input, ring)
    }

    /// The title took the whole ring, and the decoder's next block came
    /// later than a block plays: one late refill for that context.
    #[test]
    fn a_block_after_the_ring_stood_empty_too_long_is_a_late_refill() {
        let (contexts, _input, _ring) = filled_ring();
        contexts.xma.advance_read(0, 4);
        let slot = &contexts.xma.slots[0];
        let (emptied, blocks) = lock(&slot.ring).emptied_at.expect("the read emptied a ring with input left");
        // As if the decoder came back 20 ms later.
        lock(&slot.ring).emptied_at = Some((emptied - Duration::from_millis(20), blocks));
        contexts.xma.pump(&mut Vec::new());
        assert_eq!(slot.counts.peek(), (0, 1), "(underruns, late refills)");
        assert_eq!(lock(&slot.ring).emptied_at, None, "the refill is counted once");
        contexts.xma.disable(0);
    }

    /// The title's read found the ring empty while the context had input
    /// left: an underrun.
    #[test]
    fn a_read_that_finds_the_ring_empty_is_an_underrun() {
        let (contexts, _input, _ring) = filled_ring();
        contexts.xma.advance_read(0, 4);
        contexts.xma.advance_read(0, 0);
        assert_eq!(contexts.xma.slots[0].counts.peek(), (1, 0), "(underruns, late refills)");
        contexts.xma.disable(0);
    }

    /// Taking 4 blocks (10.7 ms at 48 kHz mono) gives the decoder 4 blocks'
    /// play time before a refill is late, not 1 block's (2.7 ms).
    #[test]
    fn late_refill_threshold_counts_the_blocks_the_title_took() {
        let (contexts, _input, _ring) = filled_ring();
        contexts.xma.advance_read(0, 4);
        let slot = &contexts.xma.slots[0];
        let (emptied, blocks) = lock(&slot.ring).emptied_at.expect("emptied with input left");
        assert_eq!(blocks, 4);
        // 5 ms is longer than 1 block (2.67 ms) but well within 4 blocks (10.67 ms).
        lock(&slot.ring).emptied_at = Some((emptied - Duration::from_millis(5), blocks));
        contexts.xma.pump(&mut Vec::new());
        assert_eq!(slot.counts.peek(), (0, 0), "5 ms is not late after taking 4 blocks");

        contexts.xma.advance_read(0, 4);
        let (emptied, blocks) = lock(&slot.ring).emptied_at.expect("emptied with input left");
        // 12 ms exceeds 4 blocks (10.67 ms).
        lock(&slot.ring).emptied_at = Some((emptied - Duration::from_millis(12), blocks));
        contexts.xma.pump(&mut Vec::new());
        assert_eq!(slot.counts.peek(), (0, 1), "12 ms is late after taking 4 blocks");
        contexts.xma.disable(0);
    }

    /// When the last frame fills the ring with no more input or buffered
    /// samples left, reading those final blocks is neither an underrun nor a
    /// refill wait.
    #[test]
    fn taking_the_final_blocks_of_a_stream_is_not_an_underrun_or_late_refill() {
        let input = Memory::new(xma::PACKET_BYTES, 2048);
        input.write(0, &xma::synth::packets(1, 51));
        let ring = Memory::new(4 * BLOCK_BYTES, 256);
        let overlap = Memory::new(256, 16);
        let mut contexts = Contexts::new(1);
        contexts.start_with_ring(0, &input, 1, &ring, Some(&overlap), 4);
        contexts.xma.pump(&mut Vec::new());
        assert_eq!(contexts.words[1] >> 31, 0, "ring is full with the stream's 4 blocks");
        // Title reads the final 4 blocks and checks again before the decoder runs again.
        contexts.xma.advance_read(0, 4);
        assert!(lock(&contexts.xma.slots[0].ring).emptied_at.is_none(), "no input left to wait on");
        contexts.xma.advance_read(0, 0);
        assert_eq!(contexts.xma.slots[0].counts.peek(), (0, 0), "not an underrun after the last frame");
        contexts.xma.disable(0);
    }

    /// The decoder's thread gets an audio priority: MMCSS "Pro Audio", or
    /// highest priority where MMCSS refuses (a service not running).
    #[test]
    fn the_decoder_thread_gets_an_audio_priority() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let raised = std::thread::spawn(|| {
            let guard = raise_priority();
            // SAFETY: plain query of this thread.
            let priority = unsafe { GetThreadPriority(GetCurrentThread()) };
            (guard.raised, priority)
        })
        .join()
        .expect("the thread ran");
        match raised {
            (Raised::ProAudio { .. }, _) => {}
            (Raised::Highest { .. }, priority) => assert_eq!(priority, THREAD_PRIORITY_HIGHEST),
            (unchanged, _) => panic!("no audio priority: {unchanged}"),
        }
        assert!(raised.0.to_string().contains("Pro Audio"), "the log line names the task: {}", raised.0);
    }

    /// Dropping the MMCSS priority guard reverts the thread's priority.
    #[test]
    fn dropping_audio_priority_reverts_mmcss_characteristics() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_NORMAL};
        let (raised, before, during, after) = std::thread::spawn(|| {
            // SAFETY: plain query of this thread.
            let before = unsafe { GetThreadPriority(GetCurrentThread()) };
            let guard = raise_priority();
            let raised = guard.raised;
            let during = unsafe { GetThreadPriority(GetCurrentThread()) };
            drop(guard);
            let after = unsafe { GetThreadPriority(GetCurrentThread()) };
            (raised, before, during, after)
        })
        .join()
        .expect("the thread ran");
        assert_eq!(before, THREAD_PRIORITY_NORMAL);
        assert_ne!(during, THREAD_PRIORITY_NORMAL, "expected priority change while active, got {during}");
        if matches!(raised, Raised::ProAudio { .. }) {
            assert_eq!(after, THREAD_PRIORITY_NORMAL, "dropping guard must revert MMCSS priority");
        }
    }

    /// When MMCSS refuses, fallback priority is THREAD_PRIORITY_HIGHEST, not TIME_CRITICAL.
    #[test]
    fn mmcss_refusal_falls_back_to_highest_priority_not_time_critical() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let (raised, priority) = std::thread::spawn(|| {
            let guard = raise_priority_for("__larp_nonexistent_mmcss_task__");
            // SAFETY: plain query of this thread.
            let priority = unsafe { GetThreadPriority(GetCurrentThread()) };
            (guard.raised, priority)
        })
        .join()
        .expect("the thread ran");
        assert!(matches!(raised, Raised::Highest { .. }), "expected Highest fallback, got {raised}");
        assert_eq!(priority, THREAD_PRIORITY_HIGHEST);
    }

    /// Every block written has its decode time counted.
    #[test]
    fn each_block_written_has_its_decode_time_counted() {
        let before = telemetry::DECODE.blocks_so_far();
        let (contexts, _input, _ring) = filled_ring();
        assert!(telemetry::DECODE.blocks_so_far() >= before + 4, "four blocks filled the ring");
        contexts.xma.disable(0);
    }

    /// With `LARP_AUDIO_DEVICE` set, `xaudio2_9.dll` answers only its
    /// creation exports (`XAudio2Create` / `#1` here) and `acphal.dll` only
    /// its own exports.
    #[test]
    fn xaudio2_and_acphal_exports_are_scoped_to_their_own_dll() {
        use crate::registry::lookup_in;
        let hooked = modules_with_device(true);
        let xaudio2_create = host_audio::XAudio2Create as *const () as usize;
        let acp_create = AcpHalCreate as *const () as usize;

        assert_eq!(lookup_in(&hooked, "xaudio2_9.dll", "XAudio2Create"), Some(xaudio2_create));
        assert_eq!(lookup_in(&hooked, "xaudio2_9.dll", "#1"), Some(xaudio2_create));
        assert_eq!(lookup_in(&hooked, "acphal.dll", "AcpHalCreate"), Some(acp_create));

        assert_eq!(lookup_in(&hooked, "acphal.dll", "#1"), None);
        assert_eq!(lookup_in(&hooked, "acphal.dll", "XAudio2Create"), None);
        assert_eq!(lookup_in(&hooked, "xaudio2_9.dll", "AcpHalCreate"), None);
        assert_eq!(lookup_in(&hooked, "xaudio2_9.dll", "ApuAlloc"), None);
    }

    /// With `LARP_AUDIO_DEVICE` set, `XAudio2CreateWithVersionInfo` (public
    /// SDK signature, all four arguments forwardable) is routed too; the
    /// variants without a public declaration stay with the host.
    #[test]
    fn device_routing_covers_create_with_version_info_but_not_undeclared_variants() {
        use crate::registry::lookup_in;
        let hooked = modules_with_device(true);
        let with_version =
            host_audio::XAudio2CreateWithVersionInfo as *const () as usize;
        assert_eq!(
            lookup_in(&hooked, "xaudio2_9.dll", "XAudio2CreateWithVersionInfo"),
            Some(with_version)
        );
        for name in host_audio::ROUTED_CREATE_EXPORTS {
            assert!(
                lookup_in(&hooked, "xaudio2_9.dll", name).is_some(),
                "{name} is routed"
            );
        }
        assert_eq!(lookup_in(&hooked, "xaudio2_9.dll", "XAudio2CreateWithSharedContexts"), None);
        assert_eq!(lookup_in(&hooked, "xaudio2_9.dll", "XAudio2CreateV2_9"), None);
        assert_eq!(lookup_in(&hooked, "acphal.dll", "XAudio2CreateWithVersionInfo"), None);

        let plain = modules_with_device(false);
        assert_eq!(lookup_in(&plain, "xaudio2_9.dll", "XAudio2CreateWithVersionInfo"), None);
    }

    /// The SDK import library binds `XAudio2CreateWithVersionInfo` by ordinal
    /// #9: with `LARP_AUDIO_DEVICE` set, `#9` reaches the same hook on
    /// `xaudio2_9.dll` (import binding and `GetProcAddress` both look up
    /// `#n`), never on `acphal.dll`, and not at all without the device.
    #[test]
    fn device_routing_covers_create_with_version_info_ordinal_on_xaudio2_9_only() {
        use crate::registry::lookup_in;
        let hooked = modules_with_device(true);
        let with_version = host_audio::XAudio2CreateWithVersionInfo as *const () as usize;
        assert_eq!(lookup_in(&hooked, "xaudio2_9.dll", "#9"), Some(with_version));
        assert_eq!(lookup_in(&hooked, "XAUDIO2_9.DLL", "#9"), Some(with_version));
        assert_eq!(lookup_in(&hooked, "acphal.dll", "#9"), None);
        // The unrouted variants' ordinals stay with the host.
        assert_eq!(lookup_in(&hooked, "xaudio2_9.dll", "#8"), None);
        assert_eq!(lookup_in(&hooked, "xaudio2_9.dll", "#10"), None);

        let plain = modules_with_device(false);
        assert_eq!(lookup_in(&plain, "xaudio2_9.dll", "#9"), None);
    }

    /// Import binding names an ordinal import `#n` (`ImportSymbol`'s
    /// `Display`); the unrouted variants' ordinals #8 and #10 warn that way.
    #[test]
    fn ordinal_imports_of_unrouted_create_variants_are_flagged() {
        use larp_pe::ImportSymbol;
        for (ordinal, flagged) in [(1u16, false), (8, true), (9, false), (10, true)] {
            let symbol = ImportSymbol::Ordinal(ordinal).to_string();
            assert_eq!(
                is_unrouted_create_export("xaudio2_9.dll", &symbol),
                flagged,
                "import of xaudio2_9.dll ordinal {ordinal}"
            );
        }
    }

    /// When `LARP_AUDIO_DEVICE` is unset, `audio::modules()` must not register
    /// `xaudio2_9.dll` or any `XAudio2Create` / `#1` export.
    #[test]
    fn audio_module_has_no_xaudio2_export_when_device_env_unset() {
        let default_mods = modules_with_device(false);
        assert_eq!(default_mods.len(), 1);
        let default_mod = &default_mods[0];
        assert_eq!(default_mod.dlls, &["acphal.dll"]);
        assert!(!default_mod.serves("xaudio2_9.dll"));
        assert_eq!(default_mod.exports.len(), 9);
        assert!(
            default_mod
                .exports
                .iter()
                .all(|e| e.name != "XAudio2Create" && e.name != "#1")
        );

        if std::env::var_os(host_audio::ENV_DEVICE).is_none_or(|v| v.is_empty()) {
            let live_mods = modules();
            assert_eq!(live_mods.len(), 1);
            let live_mod = &live_mods[0];
            assert_eq!(live_mod.dlls, &["acphal.dll"]);
            assert!(!live_mod.serves("xaudio2_9.dll"));
            assert_eq!(live_mod.exports.len(), 9);
        }

        let hooked_mods = modules_with_device(true);
        let hooked_mod = hooked_mods
            .iter()
            .find(|m| m.serves("xaudio2_9.dll"))
            .expect("xaudio2_9.dll served when hooked");
        assert!(hooked_mod.serves("xaudio2_9.dll"));
        assert!(hooked_mod.exports.iter().any(|e| e.name == "XAudio2Create"));
        assert!(hooked_mod.exports.iter().any(|e| e.name == "#1"));
    }

    /// `safe` mode leaves `voice.pcm` empty after filling the ring (baseline),
    /// while `low_latency` mode decodes ahead at least 8 blocks (`DECODE_AHEAD_SAMPLES`)
    /// so a full 4-block ring refill completes with zero additional decodes.
    #[test]
    fn decode_ahead_buffers_eight_blocks_in_low_latency_mode_and_refills_without_decode() {
        const FRAMES: usize = 6;
        let packets = xma::synth::packets(FRAMES, 61);
        let expected = decode_all(&packets);
        let input_safe = Memory::new(FRAMES * xma::PACKET_BYTES, 2048);
        input_safe.write(0, &packets);
        let ring_safe = Memory::new(4 * BLOCK_BYTES, 256);
        let overlap_safe = Memory::new(256, 16);
        let mut ctx_safe = Contexts::new(1);
        ctx_safe.start_with_ring(0, &input_safe, FRAMES as u32, &ring_safe, Some(&overlap_safe), 4);
        ctx_safe.xma.pump_with_mode(&mut Vec::new(), host_audio::AudioMode::Safe);
        {
            let voice = lock(&ctx_safe.xma.slots[0].voice);
            let voice = voice.as_ref().expect("enabled");
            assert!(voice.pcm.is_empty(), "safe mode must not decode ahead past a full ring");
            assert_eq!(voice.trace.frames, 1);
        }
        ctx_safe.xma.disable(0);

        // Now run the exact same stream in `low_latency` mode.
        let input_ll = Memory::new(FRAMES * xma::PACKET_BYTES, 2048);
        input_ll.write(0, &packets);
        let ring_ll = Memory::new(4 * BLOCK_BYTES, 256);
        let overlap_ll = Memory::new(256, 16);
        let mut ctx_ll = Contexts::new(1);
        ctx_ll.start_with_ring(0, &input_ll, FRAMES as u32, &ring_ll, Some(&overlap_ll), 4);
        ctx_ll.xma.pump_with_mode(&mut Vec::new(), host_audio::AudioMode::LowLatency);

        let frames_after_initial = {
            let voice = lock(&ctx_ll.xma.slots[0].voice);
            let voice = voice.as_ref().expect("enabled");
            assert!(
                voice.pcm.len() >= DECODE_AHEAD_SAMPLES,
                "low_latency mode must buffer >= 8 blocks ahead, got {} samples",
                voice.pcm.len()
            );
            assert!(
                ctx_ll.xma.slots[0].pcm_buffered.load(Ordering::Acquire),
                "slot.pcm_buffered must stay accurate when decoded ahead"
            );
            voice.trace.frames
        };

        // Title consumes all 4 ring blocks; refilling all 4 blocks must perform ZERO decodes.
        let first_block_samples: Vec<i16> = ring_ll
            .bytes(4 * BLOCK_BYTES)
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        assert_eq!(first_block_samples, expected[..512]);

        ctx_ll.xma.advance_read(0, 4);
        let context = ctx_ll.xma.context(0).expect("context 0");
        let slot = &ctx_ll.xma.slots[0];
        {
            let mut voice = lock(&slot.voice);
            let voice = voice.as_mut().expect("enabled");
            for _ in 0..4 {
                assert!(step_with_mode(0, context, voice, slot, host_audio::AudioMode::LowLatency));
            }
            assert_eq!(
                voice.trace.frames, frames_after_initial,
                "refilling all 4 ring blocks must drain decoded-ahead PCM without decoding"
            );
            assert_eq!(ctx_ll.words[1] >> 31, 0, "ring is full again after 4 block refills");
        }
        let second_block_samples: Vec<i16> = ring_ll
            .bytes(4 * BLOCK_BYTES)
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        assert_eq!(second_block_samples, expected[512..1024]);
        ctx_ll.xma.disable(0);
    }

    /// A full-ring context in `low_latency` mode whose infinite loop (`loops = 255`)
    /// starts and ends in the same frame with start skip >= kept subframes yields
    /// zero PCM samples per pass; `pump_with_mode` must terminate promptly instead
    /// of spinning forever.
    #[test]
    fn low_latency_full_ring_zero_sample_loop_terminates_without_spinning() {
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let packets = xma::synth::packets(1, 73);
            let input = Memory::new(xma::PACKET_BYTES, 2048);
            input.write(0, &packets);
            let ring = Memory::new(4 * BLOCK_BYTES, 256);
            let overlap = Memory::new(256, 16);
            let mut contexts = Contexts::new(1);

            // Case 1: initial start_skip >= kept subframes -> 0 samples on first pass.
            // Full ring (`writable = 0`, bit 31 of word 1 clear), infinite loop
            // (`loops = 255`) starting and ending on frame 0 (bit 32), keeping 1
            // subframe (`loop_subframe_end = 0`) while skipping 2 subframes
            // (`start_skip = 2`, `loop_subframe_skip = 2`).
            {
                let w = &mut contexts.words[0..16];
                w.fill(0);
                w[0] = 1 | (255 << 12) | (1 << 20) | (4 << 22);
                w[1] = (2 << 17) | (2 << 24) | (3 << 27);
                w[3] = 32;
                w[4] = 32;
                w[5] = input.apu;
                w[7] = ring.apu;
                w[8] = overlap.apu;
            }
            contexts.xma.enable(0);

            let active_zero = contexts
                .xma
                .pump_with_mode(&mut Vec::new(), host_audio::AudioMode::LowLatency);
            let (frames_zero, pcm_len_zero) = {
                let voice = lock(&contexts.xma.slots[0].voice);
                let voice = voice.as_ref().expect("enabled");
                (voice.trace.frames, voice.pcm.len())
            };
            let buffered_zero = contexts.xma.slots[0].pcm_buffered.load(Ordering::Acquire);
            contexts.xma.disable(0);

            // Case 2: first pass yields 1 subframe (128 samples) with `start_skip = 0`,
            // then the loop back sets `loop_subframe_skip = 2` (>= 1 kept subframe) so
            // the second pass yields 0 samples and stops while keeping `pcm_buffered` true.
            {
                let w = &mut contexts.words[0..16];
                w.fill(0);
                w[0] = 1 | (255 << 12) | (1 << 20) | (4 << 22);
                w[1] = (2 << 17) | (3 << 27);
                w[3] = 32;
                w[4] = 32;
                w[5] = input.apu;
                w[7] = ring.apu;
                w[8] = overlap.apu;
            }
            contexts.xma.enable(0);

            let active_partial = contexts
                .xma
                .pump_with_mode(&mut Vec::new(), host_audio::AudioMode::LowLatency);
            let (frames_partial, pcm_len_partial) = {
                let voice = lock(&contexts.xma.slots[0].voice);
                let voice = voice.as_ref().expect("enabled");
                (voice.trace.frames, voice.pcm.len())
            };
            let buffered_partial = contexts.xma.slots[0].pcm_buffered.load(Ordering::Acquire);
            contexts.xma.disable(0);

            let _ = tx.send((
                (active_zero, frames_zero, pcm_len_zero, buffered_zero),
                (active_partial, frames_partial, pcm_len_partial, buffered_partial),
            ));
        });

        let ((active_zero, frames_zero, pcm_len_zero, buffered_zero), (active_partial, frames_partial, pcm_len_partial, buffered_partial)) = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("pump_with_mode spun on a zero-sample-yielding loop in low_latency mode");
        worker.join().expect("pump worker panicked");
        assert_eq!(active_zero, 1);
        assert_eq!(frames_zero, 1, "zero-sample decode-ahead pass must stop immediately");
        assert_eq!(pcm_len_zero, 0);
        assert!(!buffered_zero);

        assert_eq!(active_partial, 1);
        assert_eq!(frames_partial, 2, "must stop on the first zero-sample loop pass after growing");
        assert_eq!(pcm_len_partial, xma::SUBFRAME_SAMPLES);
        assert!(buffered_partial, "slot.pcm_buffered must reflect decoded-ahead samples");
    }
}
