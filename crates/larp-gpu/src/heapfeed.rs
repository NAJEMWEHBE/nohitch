//! The title's graphics heap as one buffer in the card's memory, fed from
//! title memory at the moments the title states a range of it written.
//!
//! Title memory stays what the title reads and writes. The heap's title
//! buffer (the title's resource over its transient pool, frame heaps and
//! pools) gets one buffer in the card's memory, which shaders bind and
//! which is the layer's only copy of it (`crate::shadow`, the fed heap).
//! Its whole range goes up once when it is made ([`fill`]). After that the
//! title-side hooks call [`written`] with each range the title announces:
//! the bytes are taken from title memory into upload memory at once, on the
//! caller's thread, and a copy of them into the card buffer is queued.
//! Ahead of every host submission the copies queued so far go to the copy
//! queue (`crate::host`, `Host::copy_send`), and the submission's queue
//! waits for them (`Host::behind_copies`). Nothing comes back from the card
//! and nothing is compared: the card's own writes live in the card buffer
//! alone, and the ranges the card alone writes (the title's frame heaps 4
//! and 5, [`cards_own`]) are never a copy's destination.
//!
//! The feed knows nothing of the title's structures: the hooks turn the
//! title's calls into byte ranges.
//!
//! The feed's lock protects what the feed holds; upload memory is made with
//! no lock held, since every submission takes the lock, and the range it
//! was made for is worked out again under the lock before it is cut
//! (`Feed`).
//!
//! Diagnostics builds, `LARP_HEAP_CHECK=1`: the feed keeps a CPU-side model in
//! the PC's memory of every byte it queued at announcement time (`Feed::queue`),
//! the first fill's included, and at each flip ([`flipped`]) compares title CPU
//! memory with that model over the heap's range but the transient pool
//! ([`transient_pool`]), whose pages of contexts still recording differ rightly.
//! Note: this check compares title CPU memory against the CPU-side model only;
//! it does NOT read back bytes from the GPU card buffer (so it detects missed
//! or late CPU announcements, not GPU-side copy corruption). A difference is a
//! CPU write no announcement carried; one in the card's own ranges is a CPU
//! write where the design has the CPU write nothing. And at each list's
//! submission ([`Reads`]) it compares title CPU memory with the model over the
//! ranges of the heap the list's binds read, the transient pool's included: a
//! difference there is bytes a list is sent to read that had not gone up as
//! they are, announced after the list or written after their announcement.
//!
//! Such a difference is one of three things, which the submission alone
//! cannot tell apart: bytes the title wrote for the list's frame and
//! announced only after the submission (the card is stale for the list);
//! bytes inside a wide view that no shader of the list reads; bytes the
//! title already wrote for a later frame, or a list submitted late (a part
//! a queue held behind a wait). So each differing range is said with the
//! list's host queue, whether it is a released part, how many frame-heap
//! flips lie between the recording of its binds and its submission, the
//! program whose bind asked and the runs of differing bytes in it (where in
//! a view they lie); and it is followed ([`Follow`]) to the announcements
//! that cover its runs afterwards: which announcement, before the list's
//! flight landed or by which flip, and whether it carried the bytes the
//! list was sent beside, or never within [`FOLLOW_FLIPS`] flips.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use crate::host::{CopyClass, CopyRef, CopyUp};
use crate::shadow::Shadow;
use crate::staging::{Made, Piece, Staging, Want};

/// What the title's announcement was (for the counts only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A cache write-back of cached heap memory.
    WriteBack,
    /// The frame heaps' flip: what was allocated after the write-back job.
    Flip,
    /// A transient page released.
    TransientRelease,
    /// A kept transient page at a kick, up to its cursor.
    TransientKick,
    /// A transient page its context retired and still holds, at the enqueue
    /// of lists that read it.
    TransientRetired,
    /// The material constants pool.
    Material,
    /// The record pool.
    RecordPool,
    /// The instance lists a view's finish job fills (frame heap 5).
    InstanceLists,
    /// A write of the layer's own into title memory ([`layer_wrote`]).
    Layer,
}

#[cfg(feature = "diagnostics")]
impl Event {
    /// The announcement in words, for the check's lines.
    fn words(self) -> &'static str {
        match self {
            Event::WriteBack => "a cache write-back",
            Event::Flip => "the frame heaps' flip",
            Event::TransientRelease => "a transient release",
            Event::TransientKick => "a transient kick",
            Event::TransientRetired => "a retired transient page at an enqueue",
            Event::Material => "the material constants",
            Event::RecordPool => "the record pool",
            Event::InstanceLists => "a view's instance lists",
            Event::Layer => "a write of ours",
        }
    }
}

/// How many [`Event`]s there are.
const EVENTS: usize = 9;

/// Whether the title-side hooks are all in ([`hooked`]).
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Whether the heap is not fed: said once, at the first ask for its title
/// buffer that finds it cannot be ([`feeding`], [`refused`]).
static NOT_FED: AtomicBool = AtomicBool::new(false);

/// The title-side hooks are all in: announcements will come. Without this
/// the heap is not fed.
pub fn hooked() {
    HOOKED.store(true, Ordering::Relaxed);
}

/// Whether the heap is fed here (or is to be, once its title buffer is
/// asked for): otherwise a hook has nothing to tell.
pub fn on() -> bool {
    HOOKED.load(Ordering::Relaxed) && !NOT_FED.load(Ordering::Acquire)
}

/// A title buffer `[start, start + len)` of the graphics heap is asked for
/// a copy (`crate::shadow`): whether the heap is fed. Says once why not.
pub(crate) fn feeding(start: u64, len: u64) -> bool {
    if NOT_FED.load(Ordering::Acquire) {
        return false;
    }
    if made() {
        return true;
    }
    if !HOOKED.load(Ordering::Relaxed) {
        refused(
            start,
            len,
            "the heap events' hooks, the title's statements that a range of the heap is written, are not all in \
             for this build (`apps/larp` `heap_events`)",
        );
        return false;
    }
    if !crate::titleviews::shown(start as usize, len as usize) {
        refused(start, len, "the runtime's views do not show all of its memory");
        return false;
    }
    true
}

/// The heap is not fed from now on, for `why`: each title buffer in it has
/// a host copy of its own, as other title memory (said once).
pub(crate) fn refused(start: u64, len: u64, why: &str) {
    if !NOT_FED.swap(true, Ordering::AcqRel) {
        tracing::warn!("the title's graphics heap {start:#x}+{len:#x} is not fed, its buffers have host copies of their own: {why}");
    }
}

/// Whether the card buffer is made ([`fill`]).
pub(crate) fn made() -> bool {
    RANGE[1].load(Ordering::Acquire) != 0
}

/// A title buffer `[start, start + len)` of the graphics heap that the fed
/// heap does not hold has a host copy of its own beside it (said once: the
/// heap has one title buffer over all of it, and that is what is fed).
pub(crate) fn beside(start: u64, len: u64) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            "the title's graphics heap: a title buffer {start:#x}+{len:#x} outside the fed heap's range has a host copy of its own (said once)"
        )
    });
}

/// A named part of the heap's title memory, `[from, to)`, for the check's
/// report ([`regions`]).
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub name: &'static str,
    pub from: usize,
    pub to: usize,
}

/// Maximum byte length of a single announcement staged in [`Feed::cpu_buf`]
/// (cached CPU RAM) before being packed into one contiguous upload slice at
/// send time. Larger ranges (such as the initial full-heap fill) go straight to
/// [`Staging`] to avoid double-copying multi-megabyte blobs.
const CPU_STAGE_LIMIT: usize = 256 << 10;

/// Upper bound on recycled [`Feed::cpu_spare`] capacity so a one-off spike does
/// not pin excessive RAM across frames.
const CPU_SPARE_CAP: usize = 16 << 20;

/// Sentinel [`Span::from`] value for ranges staged in [`Feed::cpu_buf`] (no
/// valid COM `ID3D12Resource` raw pointer is null).
const CPU_SPAN_FROM: usize = 0;

/// Whether a single announcement of `len` bytes should stage in [`Feed::cpu_buf`]
/// before coalescing and packing at [`send`]. Disabled on the legacy path
/// (`copy_queue_forced`, the default unless `LARP_HEAP_COPY_QUEUE=0`) so it
/// keeps the exact legacy direct-staging announcement path.
fn should_cpu_stage(copy_queue_forced: bool, len: usize) -> bool {
    !copy_queue_forced && len <= CPU_STAGE_LIMIT
}

/// Splits `total_bytes` of surviving CPU-staged bytes into packed upload chunk
/// sizes of at most `max_chunk` bytes (`crate::staging::ARENA_PIECE_MOST`,
/// 4 MiB) so every packed slice stays inside the reusable 16 MiB [`Staging`]
/// arenas instead of allocating standalone committed upload buffers.
fn packed_chunk_sizes(total_bytes: u64, max_chunk: u64) -> Vec<u64> {
    assert!(max_chunk > 0, "packed upload chunk size must be positive");
    if total_bytes == 0 {
        return Vec::new();
    }
    let full = (total_bytes / max_chunk) as usize;
    let rem = total_bytes % max_chunk;
    let mut sizes = Vec::with_capacity(full + usize::from(rem > 0));
    sizes.resize(full, max_chunk);
    if rem > 0 {
        sizes.push(rem);
    }
    sizes
}

/// Where a queued copy's bytes live until [`send`] emits the GPU copies.
enum Source {
    /// Bytes appended to [`Feed::cpu_buf`] at `offset`, packed contiguously into
    /// one upload slice at [`send`] so touching destination spans collapse into
    /// minimal `CopyBufferRegion` calls regardless of arrival order.
    Cpu { offset: usize },
    /// Bytes already written directly into an upload buffer (ranges larger than
    /// [`CPU_STAGE_LIMIT`]).
    Direct { buffer: ID3D12Resource, offset: u64, arena: Option<usize> },
}

/// A copy queued: `len` bytes from [`Source`] to offset `at` of the card
/// buffer.
struct Queued {
    source: Source,
    at: u64,
    len: u64,
}

/// The card buffer and what it is of.
struct Heap {
    /// Title memory `[start, end)`: the heap's title buffer.
    start: usize,
    end: usize,
    /// Its copy, the fed heap (`Shadow::fed`), which holds the card buffer.
    shadow: Arc<Shadow>,
}

/// What the feed holds, under one lock: an announcement takes its bytes and
/// queues its copy under it, so the copies are queued in the order the
/// bytes were taken, whatever threads announce.
///
/// The lock protects what the feed holds; the host's calls that make memory
/// (upload memory, `crate::staging`) are made with no lock held, since every
/// submission takes this lock ([`send`]). Where a range needs upload memory
/// not yet made, the announcement lets the lock go, has it made, takes the
/// lock again and goes on from that range ([`written`], [`fill`]).
struct Feed {
    heap: Option<Heap>,
    queued: Vec<Queued>,
    /// Reusable cached CPU scratch buffer holding small announcements until
    /// [`send`] coalesces and packs them into one contiguous upload slice.
    cpu_buf: Vec<u8>,
    /// Spare buffer swapped into `cpu_buf` at [`send`] to avoid allocations.
    cpu_spare: Vec<u8>,
    staging: Staging,
    /// The ranges the card alone writes, `[from, to)`, sorted and apart
    /// ([`cards_own`]).
    cards_own: Vec<(usize, usize)>,
    /// The heap's named parts ([`regions`]), for the check's report.
    #[cfg(feature = "diagnostics")]
    regions: Vec<Region>,
    /// With the check ([`check_on`]): the heap's bytes as the feed queued
    /// them, from the heap's start.
    #[cfg(feature = "diagnostics")]
    model: Option<Vec<u8>>,
    /// With the check: the differing ranges of lists' reads being followed
    /// to the announcements that cover them.
    #[cfg(feature = "diagnostics")]
    follow: Follow,
}

static FEED: Mutex<Feed> = Mutex::new(Feed {
    heap: None,
    queued: Vec::new(),
    cpu_buf: Vec::new(),
    cpu_spare: Vec::new(),
    staging: Staging::new("upload memory of the fed graphics heap", uploads_made),
    cards_own: Vec::new(),
    #[cfg(feature = "diagnostics")]
    regions: Vec::new(),
    #[cfg(feature = "diagnostics")]
    model: None,
    #[cfg(feature = "diagnostics")]
    follow: Follow::new(),
});

/// The transient pool's title range `[from, to)` ([`transient_pool`]).
static TRANSIENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's transient pool is `[range.0, range.1)` of title memory: the
/// check leaves it out ([`flipped`]).
pub fn transient_pool(range: (usize, usize)) {
    TRANSIENT[0].store(range.0 as u64, Ordering::Relaxed);
    TRANSIENT[1].store(range.1 as u64, Ordering::Relaxed);
}

/// `LARP_HEAP_CHECK=1` (diagnostics builds): compares title CPU memory against
/// the CPU-side [`Feed::model`] populated at announcement time (not GPU
/// readback), at each flip and at each list's submission.
#[cfg(feature = "diagnostics")]
pub(crate) fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_HEAP_CHECK").is_some_and(|v| v == "1"))
}

fn feed() -> std::sync::MutexGuard<'static, Feed> {
    crate::submitphase::lock_feed(&FEED)
}

/// The heap's title range `[start, end)` once its card buffer is made (0, 0
/// before): asked with no lock. Set once, under the feed's lock.
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether copies are queued (asked at every submission).
static QUEUED: AtomicBool = AtomicBool::new(false);

/// Since the last frame line: per [`Event`], copies queued and their bytes;
/// then ranges refused (in the card's own memory) and their bytes; ranges
/// dropped before the card buffer was made and their bytes; reads of title
/// memory that faulted and went through the kernel; microseconds the
/// feed's lock was held by announcements.
static COUNTS: [AtomicU64; 2 * EVENTS + 6] = [const { AtomicU64::new(0) }; 2 * EVENTS + 6];
const REFUSED: usize = 2 * EVENTS;
const DROPPED: usize = 2 * EVENTS + 2;
const FAULTED: usize = 2 * EVENTS + 4;
const HELD_US: usize = 2 * EVENTS + 5;

fn count(at: usize, n: u64) {
    COUNTS[at].fetch_add(n, Ordering::Relaxed);
}

/// Upload buffers made for the feed since the start: arenas, buffers of
/// their own; and their bytes.
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`Staging`]'s note of an upload buffer made.
fn uploads_made(arena: bool, bytes: u64) {
    let i = usize::from(!arena);
    MADE[i].fetch_add(1, Ordering::Relaxed);
    MADE[2 + i].fetch_add(bytes, Ordering::Relaxed);
}

/// Copies `len` bytes of title memory at `src` into `dst` (upload memory
/// of ours). The source lies in the heap's range, which the runtime's views
/// showed whole when the card buffer was made and which stays reserved for
/// the run, so it is read where it is; a fault all the same goes to the
/// kernel's read, and a range the kernel cannot read either is zeros.
fn take(src: usize, dst: *mut u8, len: usize) {
    if crate::safecopy::copy_known(src as *const u8, dst, len) {
        return;
    }
    count(FAULTED, 1);
    // SAFETY: `dst` is mapped upload memory of `len` bytes, written only
    // by this thread under the feed's lock.
    let into = unsafe { std::slice::from_raw_parts_mut(dst, len) };
    if !crate::host::read_title(src as *const u8, into) {
        into.fill(0);
    }
}

/// Like [`take`], but into uninitialized spare capacity of [`Feed::cpu_buf`]:
/// zero-initializes on the rare fault path before forming `&mut [u8]`.
fn take_uninit(src: usize, dst: *mut u8, len: usize) {
    if crate::safecopy::copy_known(src as *const u8, dst, len) {
        return;
    }
    count(FAULTED, 1);
    // SAFETY: `dst` points to `len` writable bytes of reserved `Vec<u8>`
    // capacity, written only by this thread under the feed's lock (or, with
    // striped announcements, under its stripe's lock: `Stripes::announce`).
    unsafe {
        std::ptr::write_bytes(dst, 0, len);
        let into = std::slice::from_raw_parts_mut(dst, len);
        if !crate::host::read_title(src as *const u8, into) {
            into.fill(0);
        }
    }
}

impl Feed {
    /// Title bytes `[from, to)` of the heap into cached CPU scratch (for small
    /// announcements `<= CPU_STAGE_LIMIT`) or direct upload memory (for large
    /// ranges), and their copy queued, in this one section of the feed's lock.
    /// `made`: upload memory made for a large range's [`Want`] with the lock let
    /// go, taken first; what of it is not used stays there for the caller to
    /// drop with the lock let go. `Err`: a large range needs upload memory not
    /// yet made, and nothing was taken or queued.
    fn queue(&mut self, start: usize, from: usize, to: usize, made: &mut Option<Made>) -> Result<(), Want> {
        let len_usize = to - from;
        let len = len_usize as u64;
        if should_cpu_stage(crate::host::heap_copy_queue_forced(), len_usize) {
            let cpu_offset = self.cpu_buf.len();
            #[cfg(feature = "diagnostics")]
            if let Some(model) = &mut self.model {
                let beside = &mut model[from - start..to - start];
                take(from, beside.as_mut_ptr(), len_usize);
                self.cpu_buf.extend_from_slice(beside);
                self.queued.push(Queued {
                    source: Source::Cpu { offset: cpu_offset },
                    at: (from - start) as u64,
                    len,
                });
                QUEUED.store(true, Ordering::Release);
                return Ok(());
            }
            self.cpu_buf.reserve(len_usize);
            // SAFETY: `reserve(len_usize)` guarantees at least `len_usize`
            // writable bytes starting at `cpu_offset`, and `take_uninit`
            // initializes every byte before `set_len`.
            unsafe {
                take_uninit(from, self.cpu_buf.as_mut_ptr().add(cpu_offset), len_usize);
                self.cpu_buf.set_len(cpu_offset + len_usize);
            }
            self.queued.push(Queued {
                source: Source::Cpu { offset: cpu_offset },
                at: (from - start) as u64,
                len,
            });
            QUEUED.store(true, Ordering::Release);
            return Ok(());
        }
        let Piece { buffer, offset, data, arena } = self.staging.cut_from(len, made)?;
        // With the check: taken into the model, and from there into the
        // upload memory (write-combined: not read back).
        #[cfg(feature = "diagnostics")]
        if let Some(model) = &mut self.model {
            let beside = &mut model[from - start..to - start];
            take(from, beside.as_mut_ptr(), len_usize);
            // SAFETY: `data` is mapped upload memory of `len_usize` bytes,
            // apart from the model.
            unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), data, len_usize) };
            self.queued.push(Queued {
                source: Source::Direct { buffer, offset, arena },
                at: (from - start) as u64,
                len,
            });
            QUEUED.store(true, Ordering::Release);
            return Ok(());
        }
        take(from, data, len_usize);
        self.queued.push(Queued {
            source: Source::Direct { buffer, offset, arena },
            at: (from - start) as u64,
            len,
        });
        QUEUED.store(true, Ordering::Release);
        Ok(())
    }
}

/// No upload memory could be made for a range of the heap: it did not go
/// up (said once).
fn no_upload_memory() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::warn!("the fed graphics heap: no upload memory; a range did not go up (said once)"));
}

/// The fed heap `shadow` (`Shadow::fed`) is made: it is registered, and its
/// whole range goes up from title memory, under the feed's lock (an
/// announcement is then either before it, and inside it, or after it, and
/// queued). Its upload memory is made first with no lock held
/// ([`Feed`]); the lock is then taken again, and if another fill came first
/// what was made is dropped with the lock let go. False if no upload memory
/// could be had for it (the heap is then not fed), or if another fill came
/// first.
pub(crate) fn fill(shadow: &Arc<Shadow>) -> bool {
    let (start, len) = shadow.span();
    let (start, end) = (start as usize, (start + len) as usize);
    let mut made: Option<Made> = None;
    loop {
        let mut feed = feed();
        if feed.heap.is_some() {
            drop(feed);
            drop(made);
            return false;
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            feed.model = Some(vec![0; end - start]);
        }
        if let Err(want) = feed.queue(start, start, end, &mut made) {
            #[cfg(feature = "diagnostics")]
            {
                feed.model = None;
            }
            drop(feed);
            drop(made.take());
            match want.make() {
                Some(m) => {
                    made = Some(m);
                    continue;
                }
                None => {
                    no_upload_memory();
                    return false;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            tracing::debug!(
                "the fed graphics heap's check (LARP_HEAP_CHECK=1): title CPU memory against the CPU-side queued model \
                 (no GPU readback), at each flip and at each list's submission over the ranges its binds read"
            );
        }
        feed.heap = Some(Heap { start, end, shadow: shadow.clone() });
        // Striped announcements (`LARP_FEED_STRIPES=1`): published in this
        // same section of the feed's lock, before the range. An announcement
        // that took the lock before it found no heap and dropped its bytes
        // (this fill carries them); one that takes it after finds the
        // stripes ([`feed_or_stripes`]). So the feed's own queue holds this
        // fill alone, and [`send`] places it ahead of every stripe's pieces.
        if let Some(shift) = stripes_wanted() {
            match Stripes::new(start, end, shift, &feed.cards_own) {
                Some(stripes) => {
                    let _ = STRIPES.set(stripes);
                }
                None => tracing::warn!(
                    "the fed graphics heap {start:#x}+{len:#x}: LARP_FEED_STRIPES=1 is off, \
                     the heap is over 4 GiB"
                ),
            }
        }
        // (Before the range: a caller that finds the range finds the copy.)
        let _ = FED.set(shadow.clone());
        RANGE[0].store(start as u64, Ordering::Release);
        RANGE[1].store(end as u64, Ordering::Release);
        drop(feed);
        drop(made);
        tracing::info!(
            "the title's graphics heap {start:#x}+{len:#x}: one buffer in the card's memory, fed from title memory at the \
             title's announcements through the copy queue; nothing compared, nothing fetched back, no guards"
        );
        return true;
    }
}

/// The fed heap, if it holds title memory `[start, start + len)`: another
/// title buffer inside the heap's shares its copy.
pub(crate) fn holding(start: u64, len: u64) -> Option<Arc<Shadow>> {
    holds(start, len).then(|| feed().heap.as_ref().map(|h| h.shadow.clone())).flatten()
}

/// Whether title memory `[at, at + len)` lies in the fed heap (two loads).
pub(crate) fn holds(at: u64, len: u64) -> bool {
    let end = RANGE[1].load(Ordering::Acquire);
    end != 0 && at >= RANGE[0].load(Ordering::Acquire) && at.saturating_add(len) <= end
}

/// The fed heap's copy once its card buffer is made, with no lock: it is
/// made once and never let go (the feed holds it for the run), so what
/// is made on its buffer or answers with it needs no count of its own.
static FED: OnceLock<Arc<Shadow>> = OnceLock::new();

/// [`FED`], if title memory `[at, at + len)` lies in the fed heap.
pub(crate) fn copy_holding(at: u64, len: u64) -> Option<&'static Arc<Shadow>> {
    if !holds(at, len) {
        return None;
    }
    FED.get()
}

/// The card buffer, with the title range it is of (start, bytes), once it
/// is made.
pub(crate) fn card_buffer() -> Option<(ID3D12Resource, u64, u64)> {
    let feed = feed();
    let heap = feed.heap.as_ref()?;
    Some((heap.shadow.buffer.clone(), heap.start as u64, (heap.end - heap.start) as u64))
}

/// The first piece of `[at, to)` outside the ranges in `skip` (sorted and
/// apart), or `None` if none is left: [`outside`]'s pieces one at a time,
/// each from where the last ended, with no list made.
fn next_outside(mut at: usize, to: usize, skip: &[(usize, usize)]) -> Option<(usize, usize)> {
    // The first range that ends past `at`; while it holds `at`, past it.
    let mut i = skip.partition_point(|&(_, b)| b <= at);
    while let Some(&(a, b)) = skip.get(i)
        && a <= at
    {
        at = at.max(b);
        i += 1;
    }
    if at >= to {
        return None;
    }
    let end = skip.get(i).map_or(to, |&(a, _)| a.min(to));
    Some((at, end))
}

/// `[from, to)` without the ranges in `skip` (sorted and apart), in order.
#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
fn outside(from: usize, to: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = from;
    for &(a, b) in skip.iter().filter(|&&(a, b)| a < to && b > from) {
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

/// Striped announcements (`LARP_FEED_STRIPES=1`): `1 << STRIPE_SHIFT` bytes
/// (64 KiB) of the heap per stripe unless `LARP_FEED_STRIPE_KB` says
/// otherwise. A heap of 0xae00000 bytes makes 2,784 stripes, about 180 KB
/// of bookkeeping.
const STRIPE_SHIFT: u32 = 16;

/// Piece records a drained stripe's spare keeps room for
/// ([`StripeQ::clear_bounded`]); its bytes keep room for two stripes.
const STRIPE_SPARE_PIECES: usize = 4096;

/// Whether `LARP_FEED_STRIPES` (`val`) turns striped announcements on: only
/// `"1"` does, and never with the heap's check on (`check`, `check_on`),
/// whose model takes and queues every announcement under the feed's lock.
fn parse_feed_stripes(val: Option<&std::ffi::OsStr>, check: bool) -> bool {
    !check && val.is_some_and(|v| v == "1")
}

/// The stripe shift `LARP_FEED_STRIPE_KB` (`val`) asks for: kibibytes,
/// clamped to 16..=1024 and rounded down to a power of two; [`STRIPE_SHIFT`]
/// when unset or not a number.
fn parse_stripe_shift(val: Option<&std::ffi::OsStr>) -> u32 {
    val.and_then(|v| v.to_str())
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map_or(STRIPE_SHIFT, |kb| kb.clamp(16, 1024).ilog2() + 10)
}

/// The stripe shift if striped announcements are on (read once): off by
/// default, and forced off with the heap's check (`LARP_HEAP_CHECK=1`).
fn stripes_wanted() -> Option<u32> {
    static WANTED: OnceLock<Option<u32>> = OnceLock::new();
    *WANTED.get_or_init(|| {
        let asked = std::env::var_os("LARP_FEED_STRIPES");
        #[cfg(feature = "diagnostics")]
        let check = check_on();
        #[cfg(not(feature = "diagnostics"))]
        let check = false;
        if !parse_feed_stripes(asked.as_deref(), check) {
            if check && parse_feed_stripes(asked.as_deref(), false) {
                tracing::warn!(
                    "the fed graphics heap: LARP_FEED_STRIPES=1 is off, LARP_HEAP_CHECK=1 needs \
                     every announcement under the feed's lock"
                );
            }
            return None;
        }
        let shift = parse_stripe_shift(std::env::var_os("LARP_FEED_STRIPE_KB").as_deref());
        tracing::info!(
            "the fed graphics heap: striped announcements (LARP_FEED_STRIPES=1), {} KiB stripes; \
             title threads take a stripe's lock, not the feed's",
            1u32 << (shift - 10)
        );
        Some(shift)
    })
}

/// One announcement's piece in a stripe: `len` bytes at `offset` of the
/// stripe's `bytes`, for offset `at` of the card buffer (from the heap's
/// start, as [`Queued::at`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StripedPiece {
    at: u32,
    len: u32,
    offset: usize,
}

/// What a stripe holds between sends: its pieces in the order their bytes
/// were taken, and those bytes, in cached memory.
#[derive(Default)]
struct StripeQ {
    pieces: Vec<StripedPiece>,
    bytes: Vec<u8>,
}

impl StripeQ {
    /// Emptied, keeping room for at most two stripes of bytes (`2 << shift`)
    /// and [`STRIPE_SPARE_PIECES`] pieces, so one busy send does not pin
    /// its memory in every stripe the spare passes through.
    fn clear_bounded(&mut self, shift: u32) {
        self.pieces.clear();
        self.bytes.clear();
        let keep = 2usize << shift;
        if self.bytes.capacity() > keep {
            self.bytes.shrink_to(keep);
        }
        if self.pieces.capacity() > STRIPE_SPARE_PIECES {
            self.pieces.shrink_to(STRIPE_SPARE_PIECES);
        }
    }
}

/// One stripe of the heap, on cache lines of its own.
#[derive(Default)]
#[repr(align(64))]
struct Stripe {
    q: Mutex<StripeQ>,
}

/// A thread's copy of the card's own ranges ([`cards_own`]) and the
/// generation ([`Stripes::cards_generation`]) it is of.
struct Own {
    generation: u64,
    cards: Arc<[(usize, usize)]>,
}

impl Own {
    /// A copy no generation matches: the first announcement reads the ranges.
    fn stale() -> Self {
        Own {
            generation: u64::MAX,
            cards: Arc::from(Vec::new()),
        }
    }
}

/// What one announcement did in the stripes ([`Stripes::announce`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Announced {
    /// Pieces pushed: one per stripe per piece outside the card's own ranges.
    copies: u64,
    /// Bytes pushed.
    kept: usize,
    /// Bytes of the announcement inside the heap.
    passed: usize,
}

/// Striped announcements (`LARP_FEED_STRIPES=1`). An announcement's bytes
/// are taken into ordinary cached memory under the lock of the stripe they
/// lie in, never the feed's: title threads touch neither the feed's lock
/// nor upload memory. Ahead of each submission [`send`] takes the feed's own
/// queue (only the fill is ever on it) and then every stripe a bit names,
/// and sends them through the same coalesce and pack as CPU-staged copies.
///
/// Each heap byte lies in one stripe, and a piece's bytes are taken and its
/// record pushed in one section of that stripe's lock, so a stripe's pieces
/// are in the order their bytes were taken; [`coalesce`] keeps the last.
/// A writer pushes and sets the stripe's bit under the stripe's lock, then
/// sets [`Stripes::queued`]; the sender clears that flag, then swaps each
/// word of bits and locks each stripe named (all four with `SeqCst`), so a
/// piece pushed is in this send or the flag is up for the next.
///
/// Lock order: the sender takes the feed's lock, lets it go, then a stripe's
/// lock at a time. A stripe's lock is a leaf: at most one is held, never
/// with the feed's lock or [`Stripes::cards`]'s. Its methods take no
/// statics, so tests build their own over memory of their own.
struct Stripes {
    /// Title memory `[start, end)`: the heap's range.
    start: usize,
    end: usize,
    /// `1 << shift` bytes per stripe, from `start`.
    shift: u32,
    stripes: Box<[Stripe]>,
    /// One bit per stripe that may hold pieces.
    dirty: Box<[AtomicU64]>,
    /// Whether a stripe may hold pieces (the stripes' part of [`queued`]).
    queued: AtomicBool,
    /// Bumped by [`cards_own`] after it replaces [`Stripes::cards`].
    cards_generation: AtomicU64,
    /// The card's own ranges, sorted and apart: read only by a thread whose
    /// copy's generation is stale ([`Own`]).
    cards: Mutex<Arc<[(usize, usize)]>>,
    /// An empty [`StripeQ`] with its capacity kept, swapped into each stripe
    /// the sender drains ([`Stripes::drain`]).
    spare: Mutex<StripeQ>,
}

/// The stripes, once the fill made them ([`fill`]; with
/// `LARP_FEED_STRIPES=1`). Set in the fill's section of the feed's lock,
/// before [`RANGE`].
static STRIPES: OnceLock<Stripes> = OnceLock::new();

thread_local! {
    /// This thread's copy of the card's own ranges ([`Stripes::announce`]).
    static OWN: RefCell<Own> = RefCell::new(Own::stale());
}

/// `[from, to)` of a heap at `start` cut at its stripes' edges (`1 << shift`
/// bytes each): `(stripe, from, to)` for each piece, in order.
fn split_at_stripes(
    start: usize,
    shift: u32,
    from: usize,
    to: usize,
) -> impl Iterator<Item = (usize, usize, usize)> {
    let mut at = from;
    std::iter::from_fn(move || {
        if at >= to {
            return None;
        }
        let i = (at - start) >> shift;
        let stop = start.saturating_add((i + 1) << shift).min(to);
        let piece = (i, at, stop);
        at = stop;
        Some(piece)
    })
}

/// A stripe's lock: up to 64 tries, then [`crate::submitphase::lock_feed`],
/// so a wait still lands in the frame timeline's `feed_lock`.
fn lock_stripe(q: &Mutex<StripeQ>) -> MutexGuard<'_, StripeQ> {
    for _ in 0..64 {
        match q.try_lock() {
            Ok(guard) => return guard,
            Err(TryLockError::Poisoned(e)) => return e.into_inner(),
            Err(TryLockError::WouldBlock) => std::hint::spin_loop(),
        }
    }
    crate::submitphase::lock_feed(q)
}

impl Stripes {
    /// Stripes of `1 << shift` bytes over the heap `[start, end)`, the card
    /// owning `cards` (sorted and apart). `None` for an empty heap or one
    /// over 4 GiB (a piece's place is 32 bits).
    fn new(start: usize, end: usize, shift: u32, cards: &[(usize, usize)]) -> Option<Self> {
        let len = end
            .checked_sub(start)
            .filter(|&l| l > 0 && u32::try_from(l).is_ok())?;
        if shift >= 32 {
            return None;
        }
        let count = len.div_ceil(1usize << shift);
        Some(Stripes {
            start,
            end,
            shift,
            stripes: (0..count).map(|_| Stripe::default()).collect(),
            dirty: (0..count.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            queued: AtomicBool::new(false),
            cards_generation: AtomicU64::new(0),
            cards: Mutex::new(Arc::from(cards)),
            spare: Mutex::new(StripeQ::default()),
        })
    }

    /// Whether a stripe may hold pieces for the next send.
    fn pending(&self) -> bool {
        self.queued.load(Ordering::SeqCst)
    }

    /// The card's own ranges are now `cards` (sorted and apart): called
    /// under the feed's lock ([`cards_own`]). The ranges first, then the
    /// generation, so a thread that sees the new generation reads them.
    fn set_cards(&self, cards: &[(usize, usize)]) {
        *self.cards.lock().unwrap_or_else(PoisonError::into_inner) = Arc::from(cards);
        self.cards_generation.fetch_add(1, Ordering::SeqCst);
    }

    /// `own` brought up to date: the generation first, then the ranges (as
    /// new as it, or newer). With no stripe's lock held.
    fn refresh(&self, own: &mut Own) {
        let generation = self.cards_generation.load(Ordering::SeqCst);
        let cards = self
            .cards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        *own = Own { generation, cards };
    }

    /// Title bytes `[from, to)` (inside the heap) announced: each piece
    /// outside the card's own ranges, cut at the stripes' edges, is taken by
    /// `read(source, into, len)` into its stripe's bytes and its record
    /// pushed, in one section of that stripe's lock, which also sets the
    /// stripe's bit. The card's own ranges are `own`'s, its generation
    /// checked again under each stripe's lock: if [`cards_own`] changed
    /// them, the lock is let go, `own` brought up to date and the
    /// announcement goes on from that piece. Then [`Stripes::queued`] is set.
    fn announce<R>(&self, from: usize, to: usize, own: &mut Own, read: R) -> Announced
    where
        R: Fn(usize, *mut u8, usize),
    {
        debug_assert!(
            self.start <= from && to <= self.end,
            "an announcement outside the heap"
        );
        let mut got = Announced {
            copies: 0,
            kept: 0,
            passed: to.saturating_sub(from),
        };
        if from >= to {
            return got;
        }
        if self.cards_generation.load(Ordering::SeqCst) != own.generation {
            self.refresh(own);
        }
        let mut at = from;
        'pieces: while let Some((a, b)) = next_outside(at, to, &own.cards) {
            for (i, p, stop) in split_at_stripes(self.start, self.shift, a, b) {
                let mut guard = lock_stripe(&self.stripes[i].q);
                if self.cards_generation.load(Ordering::SeqCst) != own.generation {
                    drop(guard);
                    self.refresh(own);
                    at = p;
                    continue 'pieces;
                }
                let q = &mut *guard;
                let len = stop - p;
                let offset = q.bytes.len();
                q.bytes.reserve(len);
                // SAFETY: `reserve(len)` leaves at least `len` writable bytes
                // past `offset`; `read` writes every one of them before
                // `set_len`, all under this stripe's lock.
                unsafe {
                    read(p, q.bytes.as_mut_ptr().add(offset), len);
                    q.bytes.set_len(offset + len);
                }
                q.pieces.push(StripedPiece {
                    at: (p - self.start) as u32,
                    len: len as u32,
                    offset,
                });
                let (word, bit) = (&self.dirty[i / 64], 1u64 << (i % 64));
                if word.load(Ordering::SeqCst) & bit == 0 {
                    word.fetch_or(bit, Ordering::SeqCst);
                }
                drop(guard);
                got.copies += 1;
                got.kept += len;
            }
            at = b;
        }
        if got.copies > 0 && !self.queued.load(Ordering::SeqCst) {
            self.queued.swap(true, Ordering::SeqCst);
        }
        got
    }

    /// One send's share, after the feed's own queue was taken into `queued`
    /// and `cpu_buf`: [`Stripes::queued`] cleared, then every stripe a bit
    /// names, in stripe order, swapped with the spare under its lock (held
    /// for that alone), its bytes appended to `cpu_buf` and its pieces
    /// queued after everything already in `queued` ([`Source::Cpu`]). The
    /// sender's alone: sends are one at a time (`Host::submitted`).
    fn drain(&self, cpu_buf: &mut Vec<u8>, queued: &mut Vec<Queued>) {
        let mut spare =
            std::mem::take(&mut *self.spare.lock().unwrap_or_else(PoisonError::into_inner));
        self.queued.store(false, Ordering::SeqCst);
        for (w, word) in self.dirty.iter().enumerate() {
            let mut bits = word.swap(0, Ordering::SeqCst);
            while bits != 0 {
                let i = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let mut q = self.stripes[i]
                    .q
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                std::mem::swap(&mut *q, &mut spare);
                drop(q);
                let base = cpu_buf.len();
                cpu_buf.extend_from_slice(&spare.bytes);
                queued.extend(spare.pieces.iter().map(|p| Queued {
                    source: Source::Cpu {
                        offset: base + p.offset,
                    },
                    at: u64::from(p.at),
                    len: u64::from(p.len),
                }));
                spare.clear_bounded(self.shift);
            }
        }
        *self.spare.lock().unwrap_or_else(PoisonError::into_inner) = spare;
    }
}

/// What [`written`]'s legacy loop holds once it has taken the feed's lock.
enum Locked<'a, T> {
    /// The feed's lock: no stripes.
    Feed(MutexGuard<'a, T>),
    /// The stripes, published while this waited: the lock is let go.
    Stripes(&'a Stripes),
}

/// Takes `feed`'s lock for [`written`]'s legacy loop and looks again for
/// `stripes`: an announcement can find them unset, then wait on the lock
/// behind the fill that publishes them. Then the lock is let go at once and
/// the stripes given, so nothing but the fill queues on the feed's queue.
fn feed_or_stripes<'a, T>(feed: &'a Mutex<T>, stripes: &'a OnceLock<Stripes>) -> Locked<'a, T> {
    let guard = crate::submitphase::lock_feed(feed);
    match stripes.get() {
        Some(stripes) => {
            drop(guard);
            Locked::Stripes(stripes)
        }
        None => Locked::Feed(guard),
    }
}

/// [`written`] with striped announcements: `[address, end)` cut to the heap
/// and announced in the stripes, counted as the feed's announcements are.
fn written_striped(stripes: &Stripes, address: usize, end: usize, event: Event) {
    let (from, to) = (address.max(stripes.start), end.min(stripes.end));
    if from >= to {
        return;
    }
    let announce = |own: &mut Own| stripes.announce(from, to, own, take_uninit);
    let got = OWN
        .try_with(|own| own.try_borrow_mut().ok().map(|mut own| announce(&mut own)))
        .ok()
        .flatten()
        .unwrap_or_else(|| announce(&mut Own::stale()));
    if got.copies > 0 {
        count(2 * event as usize, got.copies);
        count(2 * event as usize + 1, got.kept as u64);
    }
    if got.kept < got.passed {
        count(REFUSED, 1);
        count(REFUSED + 1, (got.passed - got.kept) as u64);
    }
}

/// These bytes of title memory, `[address, address + len)`, are final now
/// (`event`: what the title's announcement was). Cut to the heap's range:
/// their copy into the card buffer is queued, with the bytes as they are
/// now, ahead of the next host submission; what lies in the card's own
/// ranges ([`cards_own`]) is refused (counted). Before the card buffer is
/// made they are dropped (counted): its first fill carries them. Called
/// from any title thread.
///
/// Where a range needs upload memory not yet made, the feed's lock is let
/// go while it is made ([`Feed`]) and the announcement goes on from that
/// range with the lock taken again, the ranges worked out again with the
/// card's own ranges as they are then. Each range's bytes are taken and
/// its copy queued in one section of the lock, so a later copy of the same
/// bytes holds later bytes.
pub fn written(address: usize, len: usize, event: Event) {
    if len == 0 || !on() {
        return;
    }
    let end = address.saturating_add(len);
    // Outside the heap, once its range is known: no lock.
    let (start, stop) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if stop != 0 && (address >= stop || end <= start) {
        return;
    }
    // Striped announcements (`LARP_FEED_STRIPES=1`): no lock of the feed's.
    if let Some(stripes) = STRIPES.get() {
        written_striped(stripes, address, end, event);
        return;
    }
    // Where the bytes not yet queued begin, and upload memory made for the
    // range there.
    let mut at = address;
    let mut made: Option<Made> = None;
    // Whether this announcement is counted among those refused in part.
    let mut refused = false;
    // The lock's time is taken only for the card's times (a clock read on
    // every announcement otherwise).
    let timed = crate::cardzones::times();
    loop {
        let mut feed = match feed_or_stripes(&FEED, &STRIPES) {
            Locked::Feed(feed) => feed,
            // The fill published the stripes while this waited on its lock.
            Locked::Stripes(stripes) => {
                drop(made);
                written_striped(stripes, at, end, event);
                return;
            }
        };
        let held = timed.then(std::time::Instant::now);
        let Some(heap) = &feed.heap else {
            drop(feed);
            drop(made);
            count(DROPPED, 1);
            count(DROPPED + 1, len as u64);
            return;
        };
        let (start, from, to) = (heap.start, at.max(heap.start), end.min(heap.end));
        // The range that wants upload memory, and where it begins.
        let mut wanted: Option<(Want, usize)> = None;
        if from < to {
            let mut kept = 0;
            // The pieces outside the card's own ranges one at a time, each
            // found again from where the last ended (`cards_own` does not
            // change under the lock).
            let mut next = from;
            while let Some((a, b)) = next_outside(next, to, &feed.cards_own) {
                next = b;
                match feed.queue(start, a, b, &mut made) {
                    Ok(()) => {
                        kept += b - a;
                        count(2 * event as usize, 1);
                        count(2 * event as usize + 1, (b - a) as u64);
                        // With the check: the differing runs this covers are stated.
                        #[cfg(feature = "diagnostics")]
                        if let Feed { follow, model: Some(model), .. } = &mut *feed {
                            follow.stated(a, b, event, model, start);
                        }
                    }
                    Err(want) => {
                        wanted = Some((want, a));
                        break;
                    }
                }
            }
            // The card's own bytes passed over in this section.
            let passed = wanted.as_ref().map_or(to, |w| w.1) - from;
            if kept < passed {
                if !refused {
                    count(REFUSED, 1);
                    refused = true;
                }
                count(REFUSED + 1, (passed - kept) as u64);
            }
        }
        drop(feed);
        if let Some(held) = held {
            count(HELD_US, held.elapsed().as_micros() as u64);
        }
        // Made for a range that came out otherwise: dropped unlocked.
        drop(made.take());
        let Some((want, a)) = wanted else { return };
        match want.make() {
            Some(m) => made = Some(m),
            None => {
                no_upload_memory();
                return;
            }
        }
        at = a;
    }
}

/// The layer itself wrote title memory `[at, at + len)` on the CPU (a value
/// a title list writes when it has run, what a card wrote put back, a title
/// copy carried out in memory: `crate::watch::our_write`,
/// `crate::queue::Written`): what of it lies in the fed heap goes up to the
/// card buffer as an announcement does, since title memory is the truth of
/// every byte the CPU writes there.
pub(crate) fn layer_wrote(at: usize, len: usize) {
    let (start, end) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if end != 0 && at < end && at.saturating_add(len) > start {
        written(at, len, Event::Layer);
    }
}

/// The set of title address ranges `[from, to)` the card alone writes (the
/// title's frame heaps 4 and 5) is now `ranges`: what an announcement holds
/// there is refused ([`written`]). The hooks tell it at each frame flip.
pub fn cards_own(ranges: &[(usize, usize)]) {
    let mut own: Vec<(usize, usize)> = ranges.iter().copied().filter(|&(a, b)| a < b).collect();
    own.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(own.len());
    for (a, b) in own {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    let mut feed = feed();
    // Striped announcements: their copy too, under the same lock (the fill
    // made the stripes with the ranges as they were then).
    if let Some(stripes) = STRIPES.get() {
        stripes.set_cards(&joined);
    }
    feed.cards_own = joined;
}

/// The heap's named parts are now `named` (the title's frame heaps' buffers
/// and pools, as the hooks know them): the check reports the bytes that
/// differ by them. The hooks tell it at each frame flip.
pub fn regions(named: &[Region]) {
    #[cfg(feature = "diagnostics")]
    if check_on() {
        let mut feed = feed();
        if feed.regions.len() != named.len() || feed.regions.iter().zip(named).any(|(a, b)| (a.from, a.to) != (b.from, b.to)) {
            feed.regions = named.to_vec();
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = named;
}

/// The title's frame heaps flipped (after the flip's own [`written`]
/// calls): with the check, title memory is compared with what went up, the
/// flip is counted ([`FLIPS`]), and the differing ranges of lists' reads
/// that are followed far enough are settled ([`Follow::flipped`]).
pub fn flipped() {
    #[cfg(feature = "diagnostics")]
    crate::passrec::flip();
    #[cfg(feature = "diagnostics")]
    if check_on() && on() {
        check();
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        let lines = feed().follow.flipped(flips);
        for line in lines {
            tracing::debug!("{line}");
        }
    }
}

/// The check's counts since the last report: flips checked, bytes that
/// differed, the 4 KiB pages they lay in, and of the bytes those in the
/// card's own ranges.
#[cfg(feature = "diagnostics")]
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// At a flip, with the check: title memory over the heap's range but the
/// transient pool against the model, under the feed's lock (no announcement
/// changes either meanwhile). One line when something differs: the bytes,
/// the 4 KiB pages they lie in, those in the card's own ranges, and the
/// first sixteen differing bytes with what went up and what is there now.
#[cfg(feature = "diagnostics")]
fn check() {
    const CHUNK: usize = 1 << 20;
    let feed = feed();
    let (Some(heap), Some(model)) = (&feed.heap, &feed.model) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    // Not before the transient pool is known: its pages would be compared.
    if transient.0 >= transient.1 {
        return;
    }
    let skip = [transient];
    // The bytes that differ, by named part; the last count is of those in
    // none.
    let mut by_part = vec![0u64; feed.regions.len() + 1];
    let own = |at: usize| {
        let i = feed.cards_own.partition_point(|&(_, b)| b <= at);
        feed.cards_own.get(i).is_some_and(|&(a, _)| a <= at)
    };
    let mut now = vec![0u8; CHUNK];
    let (mut bytes, mut pages, mut in_own, mut unread) = (0u64, 0u64, 0u64, 0u64);
    let mut last_page = usize::MAX;
    // The first differing bytes: the address, what went up, what title
    // memory holds.
    let mut first: Vec<(usize, u8, u8)> = Vec::new();
    for (a, b) in outside(heap.start, heap.end, &skip) {
        let mut at = a;
        while at < b {
            let n = (b - at).min(CHUNK);
            let now = &mut now[..n];
            if !crate::safecopy::copy_known(at as *const u8, now.as_mut_ptr(), n) && !crate::host::read_title(at as *const u8, now) {
                unread += n as u64;
                at += n;
                continue;
            }
            let was = &model[at - heap.start..at - heap.start + n];
            if now != was {
                for (i, (&is, &went)) in now.iter().zip(was).enumerate().filter(|(_, (x, y))| x != y) {
                    let address = at + i;
                    bytes += 1;
                    if address >> 12 != last_page {
                        last_page = address >> 12;
                        pages += 1;
                    }
                    in_own += u64::from(own(address));
                    let part = feed.regions.iter().position(|r| (r.from..r.to).contains(&address));
                    by_part[part.unwrap_or(feed.regions.len())] += 1;
                    if first.len() < 16 {
                        first.push((address, went, is));
                    }
                }
            }
            at += n;
        }
    }
    let parts: Vec<String> = by_part
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(i, n)| format!("{} {n}", feed.regions.get(i).map_or("elsewhere in the heap", |r| r.name)))
        .collect();
    drop(feed);
    for (c, v) in CHECKED.iter().zip([1, bytes, pages, in_own]) {
        c.fetch_add(v, Ordering::Relaxed);
    }
    if bytes > 0 || unread > 0 {
        let first: Vec<String> = first.iter().map(|(a, went, is)| format!("{a:#x} {went:02x}>{is:02x}")).collect();
        tracing::debug!(
            "the fed graphics heap at the flip: {bytes} bytes of title memory differ from what went up, in {pages} pages \
             of 4 KiB, {in_own} of them in the card's own ranges; by part: {}; the first (address, the byte that went \
             up > the byte there now) {}; {unread} bytes could not be read",
            parts.join(", "),
            first.join(", ")
        );
    }
}

/// The frame heaps' flips since the check began ([`flipped`]): the clock
/// the check measures lists and announcements by. The title records the
/// lists of frame k between the flip that begins k and the next one, and
/// states frame k's frame-heap bytes final at its write-back job (after
/// the first flip) and at the next flip's ranges.
#[cfg(feature = "diagnostics")]
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A program whose bind asked for a range: its stage and the first 8 bytes
/// of its hash, as other lines print programs.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Program {
    stage: &'static str,
    hash: u64,
}

#[cfg(feature = "diagnostics")]
fn program_words(program: Option<Program>) -> String {
    match program {
        Some(p) => format!("{} {:016x}", p.stage, p.hash),
        None => "no program (a bind outside a stage's roots and tables)".to_owned(),
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// With the check: the program whose stage this thread binds
    /// ([`Binding`]).
    static PROGRAM: std::cell::Cell<Option<Program>> = const { std::cell::Cell::new(None) };
    /// With the check: the submission this thread prepares: its host
    /// queue ([`Submitting`], `usize::MAX` none), and whether its lists are
    /// a part a queue held behind a wait and released ([`Released`]).
    static SUBMITTING: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((usize::MAX, false)) };
}

/// With the check, while a stage of a draw or dispatch is bound
/// (`crate::draw`, `State::bind`): the asks of the fed heap this thread
/// makes meanwhile are that stage's program's. Nothing without the check.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Binding(Option<Option<Program>>);

#[cfg(feature = "diagnostics")]
impl Binding {
    /// The stage `stage` of the program whose hash is `hash` (as logged).
    pub(crate) fn stage(stage: &'static str, hash: &str) -> Binding {
        if !check_on() {
            return Binding(None);
        }
        let hash = hash.get(..16).and_then(|h| u64::from_str_radix(h, 16).ok()).unwrap_or(0);
        Binding(Some(PROGRAM.replace(Some(Program { stage, hash }))))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            PROGRAM.set(before);
        }
    }
}

/// With the check, while `Host::submit` prepares a submission on this
/// thread: the host queue its lists go to (`crate::queues`).
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Submitting(Option<usize>);

#[cfg(feature = "diagnostics")]
impl Submitting {
    pub(crate) fn to(queue: usize) -> Submitting {
        if !check_on() {
            return Submitting(None);
        }
        let (before, held) = SUBMITTING.get();
        SUBMITTING.set((queue, held));
        Submitting(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Submitting {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((before, SUBMITTING.get().1));
        }
    }
}

/// With the check, while a part a queue held behind a wait is submitted
/// (`crate::queue::release_held`): its lists are such a part.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Released(Option<bool>);

#[cfg(feature = "diagnostics")]
impl Released {
    pub(crate) fn part() -> Released {
        if !check_on() {
            return Released(None);
        }
        let (queue, before) = SUBMITTING.get();
        SUBMITTING.set((queue, true));
        Released(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Released {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((SUBMITTING.get().0, before));
        }
    }
}

/// Who asked for a range: the bind's kind (`crate::askwhy`), and the
/// program whose bind it was.
#[cfg(feature = "diagnostics")]
type Asker = (&'static str, Option<Program>);

/// With the check: the ranges of the fed heap a list's binds read (each
/// ask of the fed heap's copy, `Shadow::refresh`), each once, compared with
/// the model at the list's submission ([`Reads::check`]). Left out: asks
/// that declare no size, asks of what the card writes (unordered views, a
/// copy's destination), asks spanning a whole copy, and asks of more than
/// [`reads::WIDEST`] bytes (a view of a pool, a frame heap or the heap
/// itself that its stage reads a part of by an index: most of it is other
/// lists' memory, some still being written), each counted. A range asked
/// for twice in a list is its first asker's.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Reads {
    /// The first address, the bytes, and who asked.
    ranges: Vec<(u64, u64, Asker)>,
    seen: std::collections::HashSet<(u64, u64)>,
    /// [`FLIPS`] when the first range was noted: the frame the list's
    /// binds were recorded in.
    recorded: u64,
}

/// The reads' counts since the last report: ranges compared and their
/// bytes; ranges that differed, their differing bytes, and of the ranges
/// those in the transient pool; asks left out for no size, for their kind;
/// ranges cut for the card's own memory; ranges that could not be read;
/// asks left out for their width.
#[cfg(feature = "diagnostics")]
static READS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
#[cfg(feature = "diagnostics")]
mod reads {
    pub(super) const RANGES: usize = 0;
    pub(super) const BYTES: usize = 1;
    pub(super) const DIFFER: usize = 2;
    pub(super) const DIFFER_BYTES: usize = 3;
    pub(super) const DIFFER_TRANSIENT: usize = 4;
    pub(super) const NO_SIZE: usize = 5;
    pub(super) const KIND: usize = 6;
    pub(super) const OWN: usize = 7;
    pub(super) const UNREAD: usize = 8;
    pub(super) const WIDE: usize = 9;
    /// The bytes of the widest ask compared.
    pub(super) const WIDEST: u64 = 1 << 20;
    /// The differing ranges said in full between two reports, at most:
    /// this many for each part of the heap, none of them said before (the
    /// ranges of a run's start do not use up the world's).
    pub(super) const SAID_MOST: u32 = 8;
    /// And in a whole run, at most: each differing range is looked for
    /// among those said.
    pub(super) const SAID_IN_ALL: usize = 1024;
    /// The readers the report names, the most differing ranges first.
    pub(super) const READERS_SAID: usize = 16;
}

/// The list being submitted, for the check ([`Reads::check`]): its host
/// queue (`usize::MAX`: not known), whether it is a part a queue held and
/// released, its submission's number (`crate::host::started`), and
/// [`FLIPS`] when its binds were recorded.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Sent {
    queue: usize,
    held: bool,
    number: u64,
    recorded: u64,
}

/// A reader of a differing range in the tally: who asked, the heap's part,
/// the host queue, whether the list was a released part, and whether it was
/// submitted after a flip that followed the recording of its binds.
#[cfg(feature = "diagnostics")]
type ReaderKey = (Asker, &'static str, usize, bool, bool);

/// The differing ranges and their differing bytes since the last report, by
/// reader.
#[cfg(feature = "diagnostics")]
static READS_BY: Mutex<Vec<(ReaderKey, (u64, u64))>> = Mutex::new(Vec::new());

/// The differing ranges said in full so far (their first address and
/// bytes), and how many of each part of the heap since the last report
/// ([`reads::SAID_MOST`]).
#[cfg(feature = "diagnostics")]
type Said = (Vec<(usize, usize)>, Vec<(&'static str, u32)>);
#[cfg(feature = "diagnostics")]
static READS_SAID: Mutex<Said> = Mutex::new((Vec::new(), Vec::new()));

/// Whether the differing range `[a, b)` in `part` is to be said in full:
/// not said before, and its part's count not full.
#[cfg(feature = "diagnostics")]
fn say(a: usize, b: usize, part: &'static str) -> bool {
    let mut said = READS_SAID.lock().unwrap_or_else(|e| e.into_inner());
    let (ranges, parts) = &mut *said;
    if ranges.len() >= reads::SAID_IN_ALL || ranges.contains(&(a, b - a)) {
        return false;
    }
    let at = match parts.iter().position(|(p, _)| *p == part) {
        Some(at) => at,
        None => {
            parts.push((part, 0));
            parts.len() - 1
        }
    };
    if parts[at].1 >= reads::SAID_MOST {
        return false;
    }
    parts[at].1 += 1;
    ranges.push((a, b - a));
    true
}

#[cfg(feature = "diagnostics")]
impl Reads {
    /// A bind asks for `len` bytes at title address `address` of the fed
    /// heap (cut to the heap's end), by `ask`, for the program this thread
    /// binds ([`Binding`]).
    pub(crate) fn note(&mut self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        use crate::askwhy::Who;
        if matches!(ask.who(), Who::RootUav | Who::TableUav | Who::CopyDest | Who::HeapViews | Who::RtWhole) {
            READS[reads::KIND].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Some(declared) = ask.declared() else {
            READS[reads::NO_SIZE].fetch_add(1, Ordering::Relaxed);
            return;
        };
        let len = len.min(declared);
        if len > reads::WIDEST {
            READS[reads::WIDE].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if len != 0 && self.seen.insert((address, len)) {
            if self.ranges.is_empty() {
                self.recorded = FLIPS.load(Ordering::Relaxed);
            }
            self.ranges.push((address, len, (ask.who_words(), PROGRAM.get())));
        }
    }

    /// At the list's submission, before the copies queued are sent: each
    /// range's bytes in title memory against the model, the submission
    /// as this thread prepares it ([`Submitting`], [`Released`]).
    pub(crate) fn check(&mut self) {
        if !self.ranges.is_empty() {
            let (queue, held) = SUBMITTING.get();
            compare(&self.ranges, Sent { queue, held, number: crate::host::started(), recorded: self.recorded });
        }
        self.ranges.clear();
        self.seen.clear();
    }

    /// At the list's reset.
    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.ranges.reuse();
        self.seen.reuse();
    }
}

/// Differing bytes less than this far apart are one run.
#[cfg(feature = "diagnostics")]
const RUN_GAP: usize = 16;
/// The runs of a differing range said and followed, at most: its first.
#[cfg(feature = "diagnostics")]
const RUNS: usize = 8;
/// The bytes of title memory kept from a run's start at the submission,
/// against which an announcement's are held ([`Stated::same`]).
#[cfg(feature = "diagnostics")]
const SAMPLE: usize = 16;
/// The flips after a submission over which its differing ranges are
/// followed: as many as a frame heap has buffers at most, so a range of a
/// frame heap is not followed into its buffer's next frame.
#[cfg(feature = "diagnostics")]
const FOLLOW_FLIPS: u64 = 3;
/// The differing ranges followed at once, at most; more are counted.
#[cfg(feature = "diagnostics")]
const FOLLOW_MOST: usize = 4096;

/// An announcement ([`written`]) that covered the first byte of a run of
/// differing bytes after the list's submission.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Stated {
    event: Event,
    /// Whether the list's flight had landed (`crate::host::finished`).
    landed: bool,
    /// Flips between the submission and the announcement.
    flips: u64,
    /// Whether the announcement carried, from the run's start, the bytes
    /// title memory held at the submission: the bytes the list was sent
    /// beside are the ones the title stated final then.
    same: bool,
}

/// A run of differing bytes of a followed range: title memory `[from, to)`,
/// the first [`SAMPLE`] bytes from `from` at the submission (`n` of them),
/// and the first announcement that covered `from`.
#[cfg(feature = "diagnostics")]
struct Run {
    from: usize,
    to: usize,
    now: [u8; SAMPLE],
    n: u8,
    stated: Option<Stated>,
}

/// A differing range of a list's reads, followed from the list's
/// submission until each of its runs is stated or [`FOLLOW_FLIPS`] flips
/// have passed.
#[cfg(feature = "diagnostics")]
struct Followed {
    /// Its number in the lines.
    id: u64,
    /// Whether the range was said in full: its outcome is said too.
    said: bool,
    /// Title memory `[at, at + len)`, in the heap's part `part`.
    at: usize,
    len: usize,
    part: &'static str,
    asker: Asker,
    sent: Sent,
    /// [`FLIPS`] at the submission.
    flip: u64,
    runs: Vec<Run>,
    /// The range's runs beyond those followed.
    more: u32,
}

#[cfg(feature = "diagnostics")]
impl Followed {
    /// The line said when a range said in full is settled.
    fn line(&self) -> String {
        let stated = self.runs.iter().filter(|r| r.stated.is_some()).count();
        let runs: Vec<String> = self
            .runs
            .iter()
            .map(|r| {
                let place = format!("+{:#x} ({} bytes)", r.from - self.at, r.to - r.from);
                match r.stated {
                    None => format!("{place}: not stated"),
                    Some(s) => format!(
                        "{place}: {} {} {} flips after the submission, {} bytes",
                        s.event.words(),
                        if s.landed { "after its flight landed," } else { "before its flight landed," },
                        s.flips,
                        if s.same { "the same" } else { "other" },
                    ),
                }
            })
            .collect();
        format!(
            "the fed graphics heap's range {} ({:#x} bytes at {:#x} in {}, read by a {} of {}, submission {}) followed to the \
             title's statements: {stated} of its first {} runs of differing bytes (of {}) stated by the flip {FOLLOW_FLIPS} \
             after the submission: {}",
            self.id,
            self.len,
            self.at,
            self.part,
            self.asker.0,
            program_words(self.asker.1),
            self.sent.number,
            self.runs.len(),
            self.runs.len() + self.more as usize,
            runs.join(", "),
        )
    }
}

/// The outcome of a settled range, by its first run: stated before the
/// list's flight landed (the same bytes, other bytes), after it landed and
/// before the next flip (same, other), by flip [`FOLLOW_FLIPS`] (same,
/// other), or not by then.
#[cfg(feature = "diagnostics")]
const OUTCOMES: usize = 7;

#[cfg(feature = "diagnostics")]
fn outcome(stated: Option<Stated>) -> usize {
    match stated {
        Some(s) if !s.landed => usize::from(!s.same),
        Some(s) if s.flips == 0 => 2 + usize::from(!s.same),
        Some(s) => 4 + usize::from(!s.same),
        None => 6,
    }
}

/// The ranges settled since the last report, by the heap's part, whether
/// the list was submitted after a flip that followed its recording, and
/// whether it was a released part ([`outcome`]); and the differing ranges
/// not followed ([`FOLLOW_MOST`]).
#[cfg(feature = "diagnostics")]
type OutcomeKey = (&'static str, bool, bool);
#[cfg(feature = "diagnostics")]
static SETTLED: Mutex<Vec<(OutcomeKey, [u64; OUTCOMES])>> = Mutex::new(Vec::new());
#[cfg(feature = "diagnostics")]
static UNFOLLOWED: AtomicU64 = AtomicU64::new(0);

/// The differing ranges being followed, under the feed's lock: a range is
/// added at its list's submission ([`compare`]), every announcement queued
/// marks the runs whose first byte it covers ([`Follow::stated`]), and at
/// each flip the ranges whose runs are all stated, or whose
/// [`FOLLOW_FLIPS`] flips have passed, are settled ([`Follow::flipped`]).
#[cfg(feature = "diagnostics")]
struct Follow {
    ranges: Vec<Followed>,
    /// Each followed run's first byte, its range's place in `ranges` and
    /// its place in that range's runs; sorted by the first byte when
    /// `sorted`.
    index: Vec<(usize, u32, u8)>,
    sorted: bool,
    next: u64,
}

#[cfg(feature = "diagnostics")]
impl Follow {
    const fn new() -> Follow {
        Follow { ranges: Vec::new(), index: Vec::new(), sorted: true, next: 0 }
    }

    /// A differing range `[at, at + now.len())` of a list's reads at its
    /// submission: `runs` its first runs of differing bytes (offsets from
    /// `at`), `more` the others, `now` title memory over it. Its number,
    /// unless [`FOLLOW_MOST`] are followed already.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        at: usize,
        now: &[u8],
        part: &'static str,
        asker: Asker,
        sent: Sent,
        runs: &[(usize, usize)],
        more: u32,
        said: bool,
    ) -> Option<u64> {
        if self.ranges.len() >= FOLLOW_MOST {
            UNFOLLOWED.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let id = self.next;
        self.next += 1;
        let place = self.ranges.len() as u32;
        let index = &mut self.index;
        let runs = runs
            .iter()
            .enumerate()
            .map(|(k, &(from, to))| {
                let n = SAMPLE.min(now.len() - from);
                let mut sample = [0; SAMPLE];
                sample[..n].copy_from_slice(&now[from..from + n]);
                index.push((at + from, place, k as u8));
                Run { from: at + from, to: at + to, now: sample, n: n as u8, stated: None }
            })
            .collect();
        self.sorted = false;
        self.ranges.push(Followed {
            id,
            said,
            at,
            len: now.len(),
            part,
            asker,
            sent,
            flip: FLIPS.load(Ordering::Relaxed),
            runs,
            more,
        });
        Some(id)
    }

    /// An announcement `event` of `[from, to)` was queued, its bytes now in
    /// `model` (the heap's from `start`): each followed run whose first
    /// byte it covers and that nothing stated yet is stated by it.
    fn stated(&mut self, from: usize, to: usize, event: Event, model: &[u8], start: usize) {
        if self.index.is_empty() {
            return;
        }
        if !self.sorted {
            self.index.sort_unstable_by_key(|r| r.0);
            self.sorted = true;
        }
        let Follow { ranges, index, .. } = self;
        let (flips, finished) = (FLIPS.load(Ordering::Relaxed), crate::host::finished());
        let first = index.partition_point(|r| r.0 < from);
        for &(at, place, k) in index[first..].iter().take_while(|r| r.0 < to) {
            let range = &mut ranges[place as usize];
            let run = &mut range.runs[usize::from(k)];
            if run.stated.is_some() {
                continue;
            }
            let n = usize::from(run.n).min(to - at);
            run.stated = Some(Stated {
                event,
                landed: finished >= range.sent.number,
                flips: flips.saturating_sub(range.flip),
                same: model[at - start..at - start + n] == run.now[..n],
            });
        }
    }

    /// Flip `now` ([`FLIPS`]): the ranges whose runs are all stated, or
    /// whose [`FOLLOW_FLIPS`] flips have passed, are settled and counted;
    /// the lines of those said in full come back.
    fn flipped(&mut self, now: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let before = self.ranges.len();
        let mut settled = SETTLED.lock().unwrap_or_else(|e| e.into_inner());
        self.ranges.retain(|r| {
            if now < r.flip + FOLLOW_FLIPS && r.runs.iter().any(|run| run.stated.is_none()) {
                return true;
            }
            let key = (r.part, r.flip > r.sent.recorded, r.sent.held);
            let at = match settled.iter().position(|(k, _)| *k == key) {
                Some(at) => at,
                None => {
                    settled.push((key, [0; OUTCOMES]));
                    settled.len() - 1
                }
            };
            settled[at].1[outcome(r.runs.first().and_then(|run| run.stated))] += 1;
            if r.said {
                lines.push(r.line());
            }
            false
        });
        if self.ranges.len() != before {
            self.index.clear();
            for (place, r) in self.ranges.iter().enumerate() {
                for (k, run) in r.runs.iter().enumerate() {
                    self.index.push((run.from, place as u32, k as u8));
                }
            }
            self.sorted = false;
        }
        lines
    }
}

/// The ranges a list being submitted reads in the fed heap (the first
/// address, the bytes, who asked), outside the card's own: title memory now
/// against the model, under the feed's lock (every announcement so far is
/// in the model, and its copy goes ahead of the submission). A range that
/// differs is counted by its reader ([`ReaderKey`]), followed ([`Follow`]),
/// and the first [`reads::SAID_MOST`] apart ones of each part since the
/// last report are said with
/// the list's submission, the runs of differing bytes, and sixteen bytes of
/// both from the first that differs.
#[cfg(feature = "diagnostics")]
fn compare(ranges: &[(u64, u64, Asker)], sent: Sent) {
    let add = |at: usize, n: u64| {
        READS[at].fetch_add(n, Ordering::Relaxed);
    };
    let mut feed = feed();
    let Feed { heap, model, follow, cards_own, regions, .. } = &mut *feed;
    let (Some(heap), Some(model)) = (heap.as_ref(), model.as_ref()) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    let late = FLIPS.load(Ordering::Relaxed).saturating_sub(sent.recorded);
    let mut now: Vec<u8> = Vec::new();
    for &(address, len, asker) in ranges {
        let (from, to) = ((address as usize).max(heap.start), (address.saturating_add(len) as usize).min(heap.end));
        if from >= to {
            continue;
        }
        let pieces = outside(from, to, cards_own.as_slice());
        if pieces.iter().map(|&(a, b)| b - a).sum::<usize>() < to - from {
            add(reads::OWN, 1);
        }
        for (a, b) in pieces {
            now.resize(b - a, 0);
            if !crate::safecopy::copy_known(a as *const u8, now.as_mut_ptr(), b - a) && !crate::host::read_title(a as *const u8, &mut now) {
                add(reads::UNREAD, 1);
                continue;
            }
            add(reads::RANGES, 1);
            add(reads::BYTES, (b - a) as u64);
            let went = &model[a - heap.start..b - heap.start];
            if now.as_slice() == went {
                continue;
            }
            // The differing bytes, and their runs (offsets from `a`): the
            // first [`RUNS`] kept, the others counted.
            let mut runs: Vec<(usize, usize)> = Vec::new();
            let (mut differing, mut more, mut end, mut kept) = (0u64, 0u32, None::<usize>, false);
            for (i, _) in now.iter().zip(went).enumerate().filter(|(_, (x, y))| x != y) {
                differing += 1;
                if end.is_some_and(|e| i < e + RUN_GAP) {
                    if kept && let Some(run) = runs.last_mut() {
                        run.1 = i + 1;
                    }
                } else {
                    kept = runs.len() < RUNS;
                    if kept {
                        runs.push((i, i + 1));
                    } else {
                        more += 1;
                    }
                }
                end = Some(i + 1);
            }
            let first = runs.first().map_or(0, |r| r.0);
            let in_transient = (transient.0..transient.1).contains(&a);
            let part = if in_transient {
                "the transient pool"
            } else {
                regions.iter().find(|r| (r.from..r.to).contains(&a)).map_or("elsewhere in the heap", |r| r.name)
            };
            add(reads::DIFFER, 1);
            add(reads::DIFFER_BYTES, differing);
            add(reads::DIFFER_TRANSIENT, u64::from(in_transient));
            {
                let key = (asker, part, sent.queue, sent.held, late > 0);
                let mut by = READS_BY.lock().unwrap_or_else(|e| e.into_inner());
                match by.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, n)) => {
                        n.0 += 1;
                        n.1 += differing;
                    }
                    None => by.push((key, (1, differing))),
                }
            }
            let said = say(a, b, part);
            let id = follow.add(a, &now, part, asker, sent, &runs, more, said);
            if said {
                let hex = |bytes: &[u8]| bytes[first..bytes.len().min(first + 16)].iter().map(|b| format!("{b:02x}")).collect::<String>();
                let places: Vec<String> = runs.iter().map(|&(x, y)| format!("+{x:#x} ({} bytes)", y - x)).collect();
                tracing::warn!(
                    "the fed graphics heap at a list's submission (frame {}, submission {} to the {} queue{}, {late} flips after \
                     its binds were recorded): the {:#x} bytes at {a:#x} in {part} that a {} of {} reads differ from what \
                     went up in {differing} bytes, in {} runs (bytes under {RUN_GAP} apart are one run), the first {}; at \
                     +{first:#x}: went up {}, there now {}; the ask was {len:#x} bytes at {address:#x}; {}",
                    crate::frame::current(),
                    sent.number,
                    queue_words(sent.queue),
                    if sent.held { ", a part held behind a wait and released" } else { "" },
                    b - a,
                    asker.0,
                    program_words(asker.1),
                    runs.len() + more as usize,
                    places.join(", "),
                    hex(went),
                    hex(&now),
                    match id {
                        Some(id) => format!("followed as range {id}"),
                        None => format!("not followed ({FOLLOW_MOST} are)"),
                    },
                );
            }
        }
    }
}

/// A host queue's name for the check's lines.
#[cfg(feature = "diagnostics")]
fn queue_words(queue: usize) -> &'static str {
    if queue == usize::MAX { "unknown" } else { crate::queues::name(queue) }
}

/// The diagnostics report's lines of the check ([`CHECKED`], [`READS`],
/// [`SETTLED`]), per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !check_on() {
        return;
    }
    let [flips, bytes, pages, own] = CHECKED.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "the fed graphics heap's check per frame: {flips:.2} flips checked, {bytes:.0} bytes of title memory differing \
         from what went up, in {pages:.1} pages of 4 KiB, {own:.0} of the bytes in the card's own ranges"
    );
    let r = READS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by = std::mem::take(&mut *READS_BY.lock().unwrap_or_else(|e| e.into_inner()));
    by.sort_unstable_by_key(|&(_, (ranges, _))| std::cmp::Reverse(ranges));
    let (named, rest) = by.split_at(by.len().min(reads::READERS_SAID));
    let mut readers: Vec<String> = named
        .iter()
        .map(|&(((who, program), part, queue, held, late), (ranges, bytes))| {
            format!(
                "a {who} of {} in {part}, {} queue{}{}: {ranges} ({bytes} bytes)",
                program_words(program),
                queue_words(queue),
                if held { ", released parts" } else { "" },
                if late { ", submitted after a flip since their recording" } else { "" },
            )
        })
        .collect();
    if !rest.is_empty() {
        readers.push(format!(
            "{} other readers: {} ({} bytes)",
            rest.len(),
            rest.iter().map(|(_, (n, _))| n).sum::<u64>(),
            rest.iter().map(|(_, (_, b))| b).sum::<u64>()
        ));
    }
    tracing::debug!(
        "the fed graphics heap's reads at lists' submissions per frame: {:.1} ranges ({:.2} MB) of binds compared with \
         what went up, {:.2} differing ({:.1} bytes), {:.2} of them in the transient pool; not compared: {:.1} asks with \
         no size, {:.1} of what the card writes or of a whole copy, {:.1} wider than {} bytes, {:.2} ranges cut for the \
         card's own memory, {:.2} not readable; differing since the last line, by reader (ranges, not per frame): [{}]; \
         said in full since the start {} (at most {} apart ones of each part between two lines)",
        r[reads::RANGES],
        r[reads::BYTES] / 1e6,
        r[reads::DIFFER],
        r[reads::DIFFER_BYTES],
        r[reads::DIFFER_TRANSIENT],
        r[reads::NO_SIZE],
        r[reads::KIND],
        r[reads::WIDE],
        reads::WIDEST,
        r[reads::OWN],
        r[reads::UNREAD],
        readers.join(", "),
        READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).0.len(),
        reads::SAID_MOST,
    );
    READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).1.clear();
    let settled = std::mem::take(&mut *SETTLED.lock().unwrap_or_else(|e| e.into_inner()));
    let settled: Vec<String> = settled
        .iter()
        .map(|&((part, late, held), n)| {
            format!(
                "{part}, lists submitted {}{}: before their flights landed {}/{}, after and before the next flip {}/{}, by \
                 flip {FOLLOW_FLIPS} {}/{}, not stated {}",
                if late { "after a flip since their recording" } else { "in the frame they were recorded in" },
                if held { ", released parts" } else { "" },
                n[0],
                n[1],
                n[2],
                n[3],
                n[4],
                n[5],
                n[6],
            )
        })
        .collect();
    tracing::debug!(
        "the fed graphics heap's differing ranges settled since the last line (ranges, not per frame), by the first \
         announcement after the submission that covered the first byte of their first run of differing bytes, the \
         same/other bytes as title memory held there at the submission: [{}]; {} differing ranges not followed",
        settled.join("; "),
        UNFOLLOWED.swap(0, Ordering::Relaxed),
    );
}

/// For the frame line, when the heap is fed: per frame, the copies queued
/// and their megabytes by [`Event`], the ranges refused and dropped, and
/// the microseconds announcements held the feed's lock. (What the copy
/// queue was sent, and the submissions put behind it: `crate::host`
/// `copy_line`.)
pub(crate) fn line(frames: f64) {
    let c: [u64; 2 * EVENTS + 6] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    if !made() {
        return;
    }
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let e = |event: Event| (n(c[2 * event as usize]), mb(c[2 * event as usize + 1]));
    let [w, f, r, k, t, m, p, i, l] = [
        Event::WriteBack,
        Event::Flip,
        Event::TransientRelease,
        Event::TransientKick,
        Event::TransientRetired,
        Event::Material,
        Event::RecordPool,
        Event::InstanceLists,
        Event::Layer,
    ]
    .map(e);
    tracing::debug!(
        "the fed graphics heap per frame: copies queued (MB) at cache write-backs {:.1} ({:.2}), the frame heaps' flip \
         {:.1} ({:.2}), transient releases {:.1} ({:.2}), transient kicks {:.1} ({:.2}), retired transient pages still held at an \
         enqueue {:.1} ({:.2}), the material constants {:.1} \
         ({:.2}), the record pool {:.1} ({:.2}), views' instance lists {:.1} ({:.2}), writes of ours {:.1} ({:.2}); ranges refused in the card's own \
         memory {:.2} ({:.3} MB), dropped before \
         the card buffer was made {:.2} ({:.3} MB); the feed's lock held by announcements {:.0} microseconds (timed \
         with LARP_CARD_TIMES only); reads of \
         title memory that faulted {:.2}",
        w.0,
        w.1,
        f.0,
        f.1,
        r.0,
        r.1,
        k.0,
        k.1,
        t.0,
        t.1,
        m.0,
        m.1,
        p.0,
        p.1,
        i.0,
        i.1,
        l.0,
        l.1,
        n(c[REFUSED]),
        mb(c[REFUSED + 1]),
        n(c[DROPPED]),
        mb(c[DROPPED + 1]),
        n(c[HELD_US]),
        n(c[FAULTED]),
    );
    lie_line(frames);
}

/// How the copies of the sends since the last line lie in the card buffer
/// ([`lie`]): sends, their copies; of the copies, sorted by where they go
/// in their send and each held against the furthest byte those before it
/// reach, those that begin before it, at it (and of these, those whose
/// upload piece also begins where that copy's ends), within [`LIE_NEAR`]
/// bytes behind it and those bytes, within [`LIE_CLOSE`] and those bytes,
/// and further.
static LIE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const LIE_NEAR: u64 = 64;
const LIE_CLOSE: u64 = 4096;

/// Counts how the copies of one send lie in the card buffer ([`LIE`]), for
/// what fewer and larger copies could be: copies that touch are one copy
/// if their upload pieces touch as well; copies with a gap between are one
/// only by a copy that writes the gap too.
fn lie(queued: &[Queued]) {
    let mut order: Vec<&Queued> = queued.iter().collect();
    order.sort_unstable_by_key(|q| q.at);
    let mut counts = [0u64; 10];
    (counts[0], counts[1]) = (1, order.len() as u64);
    // The copy before that reaches furthest.
    let mut reach: Option<&Queued> = None;
    for q in order {
        if let Some(r) = reach {
            let end = r.at + r.len;
            match q.at.checked_sub(end) {
                None => counts[2] += 1,
                Some(0) => {
                    counts[3] += 1;
                    let upload_touches = match (&q.source, &r.source) {
                        // Touching CPU-staged spans are packed contiguously into one upload slice.
                        (Source::Cpu { .. }, Source::Cpu { .. }) => true,
                        (
                            Source::Direct { buffer: qb, offset: qo, .. },
                            Source::Direct { buffer: rb, offset: ro, .. },
                        ) => qb == rb && *qo == *ro + r.len,
                        _ => false,
                    };
                    counts[4] += u64::from(upload_touches);
                }
                Some(gap) if gap <= LIE_NEAR => (counts[5], counts[6]) = (counts[5] + 1, counts[6] + gap),
                Some(gap) if gap <= LIE_CLOSE => (counts[7], counts[8]) = (counts[7] + 1, counts[8] + gap),
                Some(_) => counts[9] += 1,
            }
            if q.at + q.len <= end {
                continue;
            }
        }
        reach = Some(q);
    }
    for (sum, n) in LIE.iter().zip(counts) {
        sum.fetch_add(n, Ordering::Relaxed);
    }
}

/// One copy of a send as [`coalesce`] takes and gives it: the upload
/// buffer it reads (any number that tells the buffers apart: their
/// interface pointers), the offset there, the offset in the card buffer it
/// writes, and the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    from: usize,
    offset: u64,
    at: u64,
    len: u64,
}

/// The copies of one send, `copies`, in the order they were queued, as
/// copies that leave the card buffer holding the same bytes: each byte from
/// the last copy queued that writes it, and no byte written by two, so
/// that they may run in any order, in one list. Sorted by where they go in
/// the card buffer, and joined where two touch there and read touching
/// bytes of the same upload buffer. With each, the place in `copies` of a
/// copy it reads from (for its upload buffer).
///
/// A later copy of the same bytes holds later bytes ([`Feed`]): the copy
/// queue wrote the earlier one first and the later one over it, in lists
/// run in order ([`crate::host::Host::copy_send`]); here the earlier one is
/// cut to the bytes no later copy writes. Nothing between the copies reads
/// the card buffer: the send's submission goes behind all of them
/// (`Host::behind_copies`).
/// Returns true when every copy in `copies` is non-empty and already in
/// strictly non-overlapping ascending `at` order, so `coalesce` can skip the
/// `Spans` BTreeMap and sort pass.
fn is_sorted_disjoint(copies: &[Span]) -> bool {
    copies.last().is_some_and(|c| c.len > 0)
        && copies.windows(2).all(|w| w[0].len > 0 && w[0].at.checked_add(w[0].len).is_some_and(|end| end <= w[1].at))
}

/// Joins adjacent spans already sorted by `at` and pairwise disjoint whenever
/// two touch in both destination (`at`) and upload source (`from`, `offset`).
fn join_sorted(spans: impl Iterator<Item = (usize, Span)>, cap: usize) -> Vec<(usize, Span)> {
    let mut joined: Vec<(usize, Span)> = Vec::with_capacity(cap);
    for (i, s) in spans {
        match joined.last_mut() {
            Some((_, last)) if last.from == s.from && last.at + last.len == s.at && last.offset + last.len == s.offset => {
                last.len += s.len;
            }
            _ => joined.push((i, s)),
        }
    }
    joined
}

/// Full last-write-wins coalescing pass handling arbitrary overlaps, unsorted
/// inputs, and zero-length copies.
fn coalesce_full(copies: &[Span]) -> Vec<(usize, Span)> {
    let mut cut: Vec<(usize, Span)> = Vec::with_capacity(copies.len());
    // The bytes of the card buffer later copies write.
    let mut later = crate::host::Spans::default();
    for (i, c) in copies.iter().enumerate().rev() {
        if c.len == 0 {
            continue;
        }
        let (from, to) = (c.at, c.at + c.len);
        later.gaps(from, to, |a, b| {
            cut.push((i, Span { from: c.from, offset: c.offset + (a - c.at), at: a, len: b - a }));
        });
        later.add(from, to);
    }
    cut.sort_unstable_by_key(|(_, s)| s.at);
    let len = cut.len();
    join_sorted(cut.into_iter(), len)
}

fn coalesce(copies: &[Span]) -> Vec<(usize, Span)> {
    if copies.is_empty() {
        return Vec::new();
    }
    if is_sorted_disjoint(copies) {
        return join_sorted(copies.iter().copied().enumerate(), copies.len());
    }
    coalesce_full(copies)
}

/// One copy emitted after packing coalesced CPU-staged spans into one or more
/// arena-sized contiguous upload chunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackedCopy {
    /// Copied from packed upload chunk `chunk` at `packed_offset`.
    Cpu { chunk: usize, packed_offset: u64, at: u64, len: u64 },
    /// Copied directly from the original upload buffer of `queued[queued_index]`.
    Direct { queued_index: usize, offset: u64, at: u64, len: u64 },
}

/// Total surviving CPU-staged bytes across `coalesced`.
fn cpu_staged_bytes(coalesced: &[(usize, Span)]) -> u64 {
    coalesced
        .iter()
        .filter(|(_, s)| s.from == CPU_SPAN_FROM)
        .map(|(_, s)| s.len)
        .sum()
}

/// Copies every surviving CPU-staged span from `coalesced` (which must be
/// sorted by `at` and disjoint, as returned by [`coalesce`]) sequentially into
/// `chunks` (whose combined length equals [`cpu_staged_bytes(coalesced)`]),
/// splitting spans across chunk boundaries when needed and merging every pair
/// of touching CPU-staged spans within the same chunk (`last.at + last.len ==
/// next.at`) into a single contiguous GPU copy. Direct-staged spans pass
/// through in destination order.
fn pack_coalesced_chunks(coalesced: &[(usize, Span)], cpu_buf: &[u8], chunks: &mut [&mut [u8]]) -> Vec<PackedCopy> {
    let mut out: Vec<PackedCopy> = Vec::with_capacity(coalesced.len());
    let mut chunk_idx: usize = 0;
    let mut cursor: usize = 0;
    for &(queued_index, s) in coalesced {
        if s.from == CPU_SPAN_FROM {
            let mut src_off = s.offset as usize;
            let mut cur_at = s.at;
            let mut remaining = s.len as usize;
            debug_assert!(src_off + remaining <= cpu_buf.len());
            while remaining > 0 {
                while cursor == chunks[chunk_idx].len() {
                    chunk_idx += 1;
                    cursor = 0;
                }
                let avail = chunks[chunk_idx].len() - cursor;
                let take = remaining.min(avail);
                // SAFETY: `src_off..src_off + take` lies in `cpu_buf`,
                // `cursor..cursor + take` lies in `chunks[chunk_idx]`, and the
                // two slices do not overlap; `copy_nonoverlapping` writes
                // sequentially into write-combined upload memory.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        cpu_buf.as_ptr().add(src_off),
                        chunks[chunk_idx].as_mut_ptr().add(cursor),
                        take,
                    );
                }
                match out.last_mut() {
                    Some(PackedCopy::Cpu { chunk, at, len: prev_len, .. })
                        if *chunk == chunk_idx && *at + *prev_len == cur_at =>
                    {
                        *prev_len += take as u64;
                    }
                    _ => out.push(PackedCopy::Cpu {
                        chunk: chunk_idx,
                        packed_offset: cursor as u64,
                        at: cur_at,
                        len: take as u64,
                    }),
                }
                src_off += take;
                cur_at += take as u64;
                cursor += take;
                remaining -= take;
            }
        } else {
            out.push(PackedCopy::Direct { queued_index, offset: s.offset, at: s.at, len: s.len });
        }
    }
    if !chunks.is_empty() {
        debug_assert_eq!(chunk_idx + 1, chunks.len());
        debug_assert_eq!(cursor, chunks[chunk_idx].len());
    }
    out
}

#[cfg(test)]
fn pack_coalesced(coalesced: &[(usize, Span)], cpu_buf: &[u8], packed_dst: &mut [u8]) -> Vec<PackedCopy> {
    if packed_dst.is_empty() {
        pack_coalesced_chunks(coalesced, cpu_buf, &mut [])
    } else {
        let mut slices = [packed_dst];
        pack_coalesced_chunks(coalesced, cpu_buf, &mut slices)
    }
}

/// Recycles `cpu_buf` back to [`Feed::cpu_spare`] so subsequent sends avoid
/// reallocating (capped at [`CPU_SPARE_CAP`]).
fn recycle_cpu_buf(mut cpu_buf: Vec<u8>) {
    cpu_buf.clear();
    if cpu_buf.capacity() <= CPU_SPARE_CAP {
        let mut feed = feed();
        if feed.cpu_spare.capacity() < cpu_buf.capacity() {
            feed.cpu_spare = cpu_buf;
        }
    }
}

/// Allocates one contiguous [`Staging`] slice of `bytes` for submission `number`,
/// releasing the feed lock whenever [`Want::make`] must allocate upload memory.
fn cut_packed_upload(bytes: u64, number: u64) -> Option<Piece> {
    let mut made: Option<Made> = None;
    loop {
        let mut feed = feed();
        match feed.staging.cut_from(bytes, &mut made) {
            Ok(piece) => {
                // Immediately associate the arena piece with `number` so the arena
                // stays pinned until submission `number` finishes and never leaks
                // a `waiting` count.
                feed.staging.taken(piece.arena, number);
                drop(feed);
                drop(made);
                return Some(piece);
            }
            Err(want) => {
                drop(feed);
                drop(made.take());
                match want.make() {
                    Some(m) => made = Some(m),
                    None => {
                        no_upload_memory();
                        return None;
                    }
                }
            }
        }
    }
}

/// Allocates one or more [`Staging`] slices (each `<= ARENA_PIECE_MOST`) for
/// `total_bytes` of packed CPU-staged copies so large sends stay inside the
/// reusable 16 MiB staging arenas.
fn cut_packed_uploads(total_bytes: u64, number: u64) -> Option<Vec<(Piece, usize)>> {
    let sizes = packed_chunk_sizes(total_bytes, crate::staging::ARENA_PIECE_MOST);
    let mut pieces: Vec<(Piece, usize)> = Vec::with_capacity(sizes.len());
    for sz in sizes {
        let Some(piece) = cut_packed_upload(sz, number) else {
            for (p, _) in pieces {
                if p.arena.is_none() {
                    crate::host::retire(p.buffer);
                }
            }
            return None;
        };
        pieces.push((piece, sz as usize));
    }
    Some(pieces)
}

/// The fed heap's sends since the last line, with the card's times: the
/// copies queued, the copies sent after [`coalesce`], the copy queue's lists
/// they took, and the bytes queued that a later copy of the same send
/// wrote over (not sent).
static SENT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Behind [`line`], where sends were counted ([`lie`]).
fn lie_line(frames: f64) {
    let c = LIE.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let s = SENT.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if c[0] == 0.0 {
        return;
    }
    tracing::info!(
        "the fed graphics heap's sends (LARP_CARD_TIMES), per frame: {:.1} copies queued, {:.1} sent once joined and \
         cut to the bytes no later copy of their send writes, in {:.1} lists of the copy queue; {:.1} KB queued and \
         written over in the same send, not sent",
        s[0],
        s[1],
        s[2],
        s[3] / 1e3,
    );
    tracing::info!(
        "the fed graphics heap's copies by where they lie (LARP_CARD_TIMES), per frame: {:.1} sends of {:.1} copies; sorted by where they go in their send, each against the furthest byte those before it reach: {:.1} begin          before it, {:.1} at it ({:.1} of them with their upload pieces touching too), {:.1} within {LIE_NEAR} bytes          behind it ({:.0} bytes between), {:.1} within {LIE_CLOSE} ({:.1} KB between), {:.1} further; the first of          each send and those further make {:.1} blocks",
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        c[5],
        c[6],
        c[7],
        c[8] / 1e3,
        c[9],
        c[0] + c[9],
    );
}

/// Resolved copy region with a borrowed source reference `B` (an
/// `&ID3D12Resource` in production, or a lightweight token in unit tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedCopy<'a, B> {
    from: &'a B,
    offset: u64,
    at: u64,
    len: u64,
}

/// Resolves `packed` into borrowed copy regions shared identically by both the
/// owned inline `CopyUp` route and the zero-AddRef copy-queue `CopyRef` route.
fn resolve_packed_copies<'a, B: 'a>(
    packed: &'a [PackedCopy],
    piece_buf: impl Fn(usize) -> Option<(&'a B, u64)> + 'a,
    direct_buf: impl Fn(usize) -> Option<&'a B> + 'a,
) -> impl Iterator<Item = ResolvedCopy<'a, B>> + 'a {
    packed.iter().filter_map(move |p| match *p {
        PackedCopy::Cpu { chunk, packed_offset, at, len } => {
            let (from, base_offset) = piece_buf(chunk)?;
            Some(ResolvedCopy { from, offset: base_offset + packed_offset, at, len })
        }
        PackedCopy::Direct { queued_index, offset, at, len } => {
            let from = direct_buf(queued_index)?;
            Some(ResolvedCopy { from, offset, at, len })
        }
    })
}

/// Whether copies wait for a submission ([`send`]).
pub(crate) fn queued() -> bool {
    QUEUED.load(Ordering::Acquire) || STRIPES.get().is_some_and(Stripes::pending)
}

/// Ahead of host submission `number`'s lists: every copy queued so far is
/// coalesced ([`coalesce`]), all surviving small CPU-staged spans are packed
/// into one contiguous upload slice (collapsing touching destination runs into
/// minimal `CopyBufferRegion`s), and the resulting copies either append to
/// `inline` (when recorded inline on the graphics queue) or go to the copy
/// queue (`Host::copy_send`). Staging pieces are taken by `number`.
pub(crate) fn send(host: &crate::host::Host, number: u64, inline: Option<&mut Vec<CopyUp>>) {
    let (mut queued, mut cpu_buf, buffer, stripes) = {
        let mut feed = feed();
        QUEUED.store(false, Ordering::Release);
        let queued = std::mem::take(&mut feed.queued);
        let spare = std::mem::take(&mut feed.cpu_spare);
        let cpu_buf = std::mem::replace(&mut feed.cpu_buf, spare);
        for q in &queued {
            if let Source::Direct { arena, .. } = q.source {
                feed.staging.taken(arena, number);
            }
        }
        let Some(heap) = &feed.heap else {
            drop(feed);
            recycle_cpu_buf(cpu_buf);
            return;
        };
        // The stripes are looked for under this lock, which the fill
        // publishes them under: a send that took the lock before the fill
        // drains no stripe, so no stripe's piece is ever sent ahead of the
        // fill's copy, which is the older.
        (queued, cpu_buf, heap.shadow.buffer.clone(), STRIPES.get())
    };
    // Striped announcements: their pieces after the feed's own queue (the
    // fill's, if any), with the feed's lock let go. `QUEUED` was cleared
    // above, before this scan; `drain` clears the stripes' flag before its.
    if let Some(stripes) = stripes {
        stripes.drain(&mut cpu_buf, &mut queued);
    }
    if queued.is_empty() {
        recycle_cpu_buf(cpu_buf);
        return;
    }
    let timed = crate::cardzones::times();
    if timed {
        lie(&queued);
    }
    // Strip overwritten bytes (exact last-write-wins) and sort by destination `at`.
    let spans: Vec<Span> = queued
        .iter()
        .map(|q| match &q.source {
            Source::Cpu { offset } => Span { from: CPU_SPAN_FROM, offset: *offset as u64, at: q.at, len: q.len },
            Source::Direct { buffer, offset, .. } => {
                Span { from: buffer.as_raw() as usize, offset: *offset, at: q.at, len: q.len }
            }
        })
        .collect();
    let coalesced = coalesce(&spans);
    let total_cpu = cpu_staged_bytes(&coalesced);
    let pieces = if total_cpu > 0 { cut_packed_uploads(total_cpu, number) } else { Some(Vec::new()) };
    let packed: Vec<PackedCopy> = if let Some(ref ps) = pieces {
        // SAFETY: each `p.data` is an exclusively cut mapped upload slice of at
        // least `sz` bytes, pinned until submission `number` finishes, and
        // distinct slices cut from `Staging` never overlap.
        let mut dsts: Vec<&mut [u8]> =
            ps.iter().map(|&(ref p, sz)| unsafe { std::slice::from_raw_parts_mut(p.data, sz) }).collect();
        pack_coalesced_chunks(&coalesced, &cpu_buf, &mut dsts)
    } else {
        // OOM allocating upload memory for CPU-staged bytes: still emit direct spans.
        coalesced
            .iter()
            .filter(|(_, s)| s.from != CPU_SPAN_FROM)
            .map(|&(queued_index, s)| PackedCopy::Direct { queued_index, offset: s.offset, at: s.at, len: s.len })
            .collect()
    };
    recycle_cpu_buf(cpu_buf);

    let resolved = resolve_packed_copies(
        &packed,
        |chunk| pieces.as_ref()?.get(chunk).map(|(p_buf, _)| (&p_buf.buffer, p_buf.offset)),
        |queued_index| match &queued[queued_index].source {
            Source::Direct { buffer: src, .. } => Some(src),
            Source::Cpu { .. } => None,
        },
    );
    let (copies_len, lists) = match inline {
        Some(out) => {
            let before = out.len();
            out.extend(resolved.map(|r| CopyUp {
                class: CopyClass::Heap,
                to: buffer.clone(),
                from: r.from.clone(),
                offset: r.offset,
                at: r.at,
                len: r.len,
            }));
            (out.len() - before, 0)
        }
        None => {
            let refs: Vec<CopyRef<'_>> = resolved
                .map(|r| CopyRef {
                    class: CopyClass::Heap,
                    to: &buffer,
                    from: r.from,
                    offset: r.offset,
                    at: r.at,
                    len: r.len,
                })
                .collect();
            let n = refs.len();
            let lists = host.copy_send_refs(number, &refs);
            (n, lists)
        }
    };
    if timed {
        let queued_bytes: u64 = spans.iter().map(|s| s.len).sum();
        let sent_bytes: u64 = coalesced.iter().map(|(_, s)| s.len).sum();
        for (sum, n) in SENT.iter().zip([
            spans.len() as u64,
            copies_len as u64,
            lists as u64,
            queued_bytes.saturating_sub(sent_bytes),
        ]) {
            sum.fetch_add(n, Ordering::Relaxed);
        }
    }
    // Own upload buffers stay alive until submission `number` has finished;
    // arena pieces are kept alive by their arena (`taken(_, number)`).
    if let Some(ps) = pieces {
        for (p, _) in ps {
            if p.arena.is_none() {
                crate::host::retire(p.buffer);
            }
        }
    }
    for q in queued {
        if let Source::Direct { buffer, arena: None, .. } = q.source {
            crate::host::retire(buffer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small generator for the random cases (no crate of its own).
    struct Rng(u64);
    impl Rng {
        fn step(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.step() % n.max(1)
        }
    }

    fn span(from: usize, offset: u64, at: u64, len: u64) -> Span {
        Span { from, offset, at, len }
    }

    /// The card buffer's bytes `[0, size)` after `copies` in order: for each
    /// byte the (upload buffer, offset) it came from, `None` if none wrote it.
    fn in_order(copies: &[Span], size: u64) -> Vec<Option<(usize, u64)>> {
        let mut card = vec![None; size as usize];
        for c in copies {
            for k in 0..c.len {
                card[(c.at + k) as usize] = Some((c.from, c.offset + k));
            }
        }
        card
    }

    /// The same of the coalesced copies, which may run in any order: each
    /// byte written once at most.
    fn once_each(out: &[(usize, Span)], size: u64) -> Vec<Option<(usize, u64)>> {
        let mut card = vec![None; size as usize];
        for (_, c) in out {
            for k in 0..c.len {
                let byte = &mut card[(c.at + k) as usize];
                assert!(byte.is_none(), "byte {} written twice by the coalesced copies", c.at + k);
                *byte = Some((c.from, c.offset + k));
            }
        }
        card
    }

    /// What every coalesced send must be: sorted, apart, none empty, each
    /// reading the upload buffer of the queued copy it names, and no two
    /// that could have been one left apart.
    fn well_formed(copies: &[Span], out: &[(usize, Span)]) {
        for (i, s) in out {
            assert!(s.len > 0, "an empty copy sent");
            assert_eq!(copies[*i].from, s.from, "a copy names a queued copy of another upload buffer");
        }
        for w in out.windows(2) {
            let (a, b) = (w[0].1, w[1].1);
            assert!(a.at + a.len <= b.at, "copies not sorted and apart: {a:?} {b:?}");
            assert!(
                !(a.from == b.from && a.at + a.len == b.at && a.offset + a.len == b.offset),
                "touching copies left apart: {a:?} {b:?}"
            );
        }
    }

    #[test]
    fn coalesce_of_nothing_is_nothing() {
        assert!(coalesce(&[]).is_empty());
        assert!(coalesce(&[span(1, 0, 10, 0)]).is_empty(), "an empty copy writes nothing");
    }

    #[test]
    fn a_later_copy_wins_where_it_overlaps() {
        // [0, 100) then [40, 60) over it, from another place.
        let copies = [span(1, 0, 0, 100), span(1, 1000, 40, 20)];
        let out = coalesce(&copies);
        assert_eq!(
            out,
            vec![(0, span(1, 0, 0, 40)), (1, span(1, 1000, 40, 20)), (0, span(1, 60, 60, 40))],
            "the earlier copy is cut around the later one"
        );
        assert_eq!(in_order(&copies, 100), once_each(&out, 100));
    }

    #[test]
    fn an_earlier_copy_wholly_written_over_is_left_out() {
        let copies = [span(1, 0, 10, 10), span(2, 0, 0, 40)];
        assert_eq!(coalesce(&copies), vec![(1, span(2, 0, 0, 40))]);
    }

    #[test]
    fn the_same_bytes_queued_twice_go_once_with_the_later_bytes() {
        let copies = [span(1, 0, 0, 64), span(1, 64, 0, 64)];
        assert_eq!(coalesce(&copies), vec![(1, span(1, 64, 0, 64))]);
    }

    #[test]
    fn an_earlier_copy_is_not_written_over_a_later_one_it_follows_in_memory() {
        // The later copy lies before the earlier one in upload memory: they
        // touch in both places only in the earlier one's favour, and the
        // later one's bytes win where they overlap.
        let copies = [span(1, 64, 8, 16), span(1, 48, 0, 16)];
        let out = coalesce(&copies);
        assert_eq!(out, vec![(1, span(1, 48, 0, 16)), (0, span(1, 72, 16, 8))]);
        assert_eq!(in_order(&copies, 32), once_each(&out, 32));
    }

    #[test]
    fn copies_touching_in_both_places_are_joined() {
        // Three pieces cut one after another from one arena, for three
        // touching ranges of the heap: one copy.
        let copies = [span(7, 256, 0, 16), span(7, 272, 16, 32), span(7, 304, 48, 16)];
        assert_eq!(coalesce(&copies), vec![(0, span(7, 256, 0, 64))]);
        // Queued in another order, the same bytes: one copy too.
        let copies = [span(7, 304, 48, 16), span(7, 256, 0, 16), span(7, 272, 16, 32)];
        assert_eq!(coalesce(&copies), vec![(1, span(7, 256, 0, 64))]);
    }

    #[test]
    fn copies_touching_in_one_place_only_stay_apart() {
        // Touching in the card buffer, not in upload memory (a piece's
        // rounding to 16 bytes between them).
        let copies = [span(7, 0, 0, 8), span(7, 16, 8, 8)];
        assert_eq!(coalesce(&copies).len(), 2);
        // Touching in the card buffer, from two upload buffers.
        let copies = [span(7, 0, 0, 8), span(8, 8, 8, 8)];
        assert_eq!(coalesce(&copies).len(), 2);
        // Touching in upload memory, a gap in the card buffer: the gap's
        // bytes are the card's and are not written.
        let copies = [span(7, 0, 0, 8), span(7, 8, 9, 8)];
        let out = coalesce(&copies);
        assert_eq!(out.len(), 2);
        assert_eq!(once_each(&out, 17)[8], None);
    }

    #[test]
    fn a_cut_copy_joins_its_neighbour_where_the_bytes_line_up() {
        // [0, 32) then [16, 48) from the bytes right after the first's
        // first half: the first cut to [0, 16), which touches the second in
        // both places.
        let copies = [span(3, 100, 0, 32), span(3, 116, 16, 32)];
        assert_eq!(coalesce(&copies), vec![(0, span(3, 100, 0, 48))]);
    }

    #[test]
    fn random_sends_leave_the_card_buffer_as_the_copies_in_order_do() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for round in 0..3000 {
            let size = 1 + rng.below(300);
            let n = rng.below(40) as usize;
            let buffers = 1 + rng.below(3);
            // Pieces cut one after another from each buffer, as an arena
            // does, now and then rounded up to 16 bytes as it does.
            let mut cursor = vec![0u64; buffers as usize + 1];
            let copies: Vec<Span> = (0..n)
                .map(|_| {
                    let at = rng.below(size);
                    let len = rng.below(size - at + 1);
                    let from = 1 + rng.below(buffers) as usize;
                    let offset = cursor[from];
                    cursor[from] += if rng.below(2) == 0 { len } else { len.next_multiple_of(16) };
                    span(from, offset, at, len)
                })
                .collect();
            let out = coalesce(&copies);
            well_formed(&copies, &out);
            assert_eq!(in_order(&copies, size), once_each(&out, size), "round {round}: {copies:?} gave {out:?}");
        }
    }

    #[test]
    fn a_stream_of_touching_announcements_is_one_copy() {
        // Ranges announced one after another, each its own piece right
        // after the last: one copy, whatever their number.
        let mut copies = Vec::new();
        let mut at = 0;
        for i in 0..5000u64 {
            let len = 16 * (1 + i % 7);
            copies.push(span(1, at, at, len));
            at += len;
        }
        assert_eq!(coalesce(&copies), vec![(0, span(1, 0, 0, at))]);
    }

    #[test]
    fn huge_sends_are_cut_exactly() {
        // A whole heap's fill (the first send) with small later writes in
        // it, and a later write over its end.
        const HEAP: u64 = 1 << 40;
        let mut copies = vec![span(1, 0, 0, HEAP)];
        for k in 1..=1000u64 {
            copies.push(span(2, 64 * k, k * (1 << 30), 64));
        }
        copies.push(span(3, 0, HEAP - 32, 64));
        let out = coalesce(&copies);
        well_formed(&copies, &out);
        // The fill's pieces around the writes, each write, and the last.
        assert_eq!(out.len(), 1 + 2 * 1000 + 1);
        let total: u64 = out.iter().map(|(_, s)| s.len).sum();
        assert_eq!(total, HEAP + 32, "every byte written once, the last write's tail past the fill included");
        // Each byte from the last copy that writes it, at the edges.
        let byte = |address: u64| {
            out.iter()
                .find(|(_, s)| (s.at..s.at + s.len).contains(&address))
                .map(|(_, s)| (s.from, s.offset + (address - s.at)))
        };
        for k in [1u64, 500, 1000] {
            let at = k * (1 << 30);
            assert_eq!(byte(at - 1), Some((1, at - 1)));
            assert_eq!(byte(at), Some((2, 64 * k)));
            assert_eq!(byte(at + 63), Some((2, 64 * k + 63)));
            assert_eq!(byte(at + 64), Some((1, at + 64)));
        }
        assert_eq!(byte(HEAP - 33), Some((1, HEAP - 33)));
        assert_eq!(byte(HEAP - 32), Some((3, 0)));
        assert_eq!(byte(HEAP + 31), Some((3, 63)));
        assert_eq!(byte(HEAP + 32), None);
    }

    #[test]
    fn the_pieces_outside_the_cards_own_are_found_one_at_a_time() {
        let all = |from: usize, to: usize, skip: &[(usize, usize)]| {
            let mut got = Vec::new();
            let mut at = from;
            while let Some((a, b)) = next_outside(at, to, skip) {
                assert!(a < b && a >= at && b <= to);
                got.push((a, b));
                at = b;
            }
            got
        };
        assert_eq!(all(0, 100, &[]), vec![(0, 100)]);
        assert_eq!(all(0, 100, &[(0, 100)]), vec![]);
        assert_eq!(all(10, 90, &[(0, 20), (30, 40), (80, 200)]), vec![(20, 30), (40, 80)]);
        assert_eq!(all(10, 20, &[(20, 30)]), vec![(10, 20)]);
        assert_eq!(all(10, 20, &[(0, 10)]), vec![(10, 20)]);
        let mut rng = Rng(12345);
        for _ in 0..3000 {
            // Sorted ranges, apart, as `cards_own` keeps them.
            let mut skip = Vec::new();
            let mut at = rng.below(20) as usize;
            for _ in 0..rng.below(8) {
                let len = 1 + rng.below(20) as usize;
                skip.push((at, at + len));
                at += len + 1 + rng.below(20) as usize;
            }
            let from = rng.below(200) as usize;
            let to = from + rng.below(200) as usize;
            assert_eq!(all(from, to, &skip), outside(from, to, &skip), "{from}..{to} without {skip:?}");
        }
    }

    /// Applies `packed` copies into a simulated card buffer, verifying that no byte
    /// is written twice and returning the resulting bytes (`None` where unwritten).
    fn apply_packed_chunks(
        packed: &[PackedCopy],
        packed_uploads: &[Vec<u8>],
        direct_uploads: &std::collections::HashMap<usize, Vec<u8>>,
        card_size: usize,
    ) -> Vec<Option<u8>> {
        let mut card = vec![None; card_size];
        for p in packed {
            match *p {
                PackedCopy::Cpu { chunk, packed_offset, at, len } => {
                    let src = &packed_uploads[chunk];
                    for k in 0..len as usize {
                        let slot = &mut card[at as usize + k];
                        assert!(slot.is_none(), "byte {} written twice by packed copies", at as usize + k);
                        *slot = Some(src[packed_offset as usize + k]);
                    }
                }
                PackedCopy::Direct { queued_index, offset, at, len } => {
                    let src = &direct_uploads[&queued_index];
                    for k in 0..len as usize {
                        let slot = &mut card[at as usize + k];
                        assert!(slot.is_none(), "byte {} written twice by packed copies", at as usize + k);
                        *slot = Some(src[offset as usize + k]);
                    }
                }
            }
        }
        card
    }

    fn apply_packed(
        packed: &[PackedCopy],
        packed_upload: &[u8],
        direct_uploads: &std::collections::HashMap<usize, Vec<u8>>,
        card_size: usize,
    ) -> Vec<Option<u8>> {
        apply_packed_chunks(packed, &[packed_upload.to_vec()], direct_uploads, card_size)
    }

    #[test]
    fn out_of_order_touching_cpu_announcements_pack_into_one_contiguous_copy() {
        // Three touching destination ranges announced out of order so no two
        // adjacent destination ranges have adjacent offsets in `cpu_buf`:
        // coalescing alone leaves 3 spans, and packing collapses them into ONE copy.
        let mut cpu_buf = Vec::new();
        let off_end = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"TAIL!!!!"); // dst [16, 24), cpu [0, 8)
        let off_mid = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"MIDDLE__"); // dst [8, 16),  cpu [8, 16)
        let off_head = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"HEAD0000"); // dst [0, 8),   cpu [16, 24)

        let spans = [
            span(CPU_SPAN_FROM, off_end, 16, 8),
            span(CPU_SPAN_FROM, off_mid, 8, 8),
            span(CPU_SPAN_FROM, off_head, 0, 8),
        ];
        let coalesced = coalesce(&spans);
        assert_eq!(coalesced.len(), 3, "raw offsets do not touch before packing");

        let total = cpu_staged_bytes(&coalesced);
        assert_eq!(total, 24);
        let mut upload = vec![0u8; total as usize];
        let packed = pack_coalesced(&coalesced, &cpu_buf, &mut upload);

        assert_eq!(packed, vec![PackedCopy::Cpu { chunk: 0, packed_offset: 0, at: 0, len: 24 }]);
        assert_eq!(&upload, b"HEAD0000MIDDLE__TAIL!!!!");
    }

    #[test]
    fn cpu_partial_and_full_overwrites_pack_exact_last_write_wins_bytes() {
        // [0, 16) written, then [4, 12) partially overwritten, then [16, 24) appended,
        // then [16, 24) wholly overwritten: collapses to ONE 24-byte copy.
        let mut cpu_buf = Vec::new();
        let o0 = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"0123456789abcdef"); // [0, 16)
        let o1 = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"XXXXXXXX"); // [4, 12) partial overwrite
        let o2 = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"oldtail!"); // [16, 24)
        let o3 = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"NEWTAIL!"); // [16, 24) full overwrite

        let spans = [
            span(CPU_SPAN_FROM, o0, 0, 16),
            span(CPU_SPAN_FROM, o1, 4, 8),
            span(CPU_SPAN_FROM, o2, 16, 8),
            span(CPU_SPAN_FROM, o3, 16, 8),
        ];
        let coalesced = coalesce(&spans);
        let total = cpu_staged_bytes(&coalesced);
        assert_eq!(total, 24, "overwritten bytes must be stripped before upload allocation");
        let mut upload = vec![0u8; total as usize];
        let packed = pack_coalesced(&coalesced, &cpu_buf, &mut upload);

        assert_eq!(packed, vec![PackedCopy::Cpu { chunk: 0, packed_offset: 0, at: 0, len: 24 }]);
        assert_eq!(&upload, b"0123XXXXXXXXcdefNEWTAIL!");
    }

    #[test]
    fn cpu_gaps_stay_separate_while_touching_islands_collapse() {
        // Island 1: [0, 4) + [4, 8) (out of order); gap [8, 12); Island 2: [12, 16) + [16, 20).
        let mut cpu_buf = Vec::new();
        let o_a = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"BBBB"); // [4, 8)
        let o_b = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"DDDD"); // [16, 20)
        let o_c = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"AAAA"); // [0, 4)
        let o_d = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(b"CCCC"); // [12, 16)

        let spans = [
            span(CPU_SPAN_FROM, o_a, 4, 4),
            span(CPU_SPAN_FROM, o_b, 16, 4),
            span(CPU_SPAN_FROM, o_c, 0, 4),
            span(CPU_SPAN_FROM, o_d, 12, 4),
        ];
        let coalesced = coalesce(&spans);
        let total = cpu_staged_bytes(&coalesced);
        assert_eq!(total, 16);
        let mut upload = vec![0u8; total as usize];
        let packed = pack_coalesced(&coalesced, &cpu_buf, &mut upload);

        assert_eq!(
            packed,
            vec![
                PackedCopy::Cpu { chunk: 0, packed_offset: 0, at: 0, len: 8 },
                PackedCopy::Cpu { chunk: 0, packed_offset: 8, at: 12, len: 8 },
            ]
        );
        let card = apply_packed(&packed, &upload, &Default::default(), 20);
        for (i, &b) in b"AAAABBBB".iter().enumerate() {
            assert_eq!(card[i], Some(b));
        }
        for i in 8..12 {
            assert_eq!(card[i], None, "gap byte {i} must not be overwritten");
        }
        for (i, &b) in b"CCCCDDDD".iter().enumerate() {
            assert_eq!(card[12 + i], Some(b));
        }
    }

    #[test]
    fn mixed_cpu_and_direct_spans_preserve_exact_bytes_and_merge_touching_cpu() {
        // Direct full fill [0, 32), patched by two out-of-order touching CPU writes
        // covering [8, 16) and [16, 20), then a direct write covering [24, 32).
        let direct0: Vec<u8> = (0u8..32).collect();
        let direct3: Vec<u8> = (100u8..108).collect();
        let mut cpu_buf = Vec::new();
        let cpu1 = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(&[0xB0, 0xB1, 0xB2, 0xB3]); // [16, 20)
        let cpu2 = cpu_buf.len() as u64;
        cpu_buf.extend_from_slice(&[0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7]); // [8, 16)

        let spans = [
            span(0x1000, 0, 0, 32),          // idx 0: direct
            span(CPU_SPAN_FROM, cpu1, 16, 4), // idx 1: cpu
            span(CPU_SPAN_FROM, cpu2, 8, 8),  // idx 2: cpu (touches idx 1!)
            span(0x2000, 0, 24, 8),           // idx 3: direct
        ];
        let coalesced = coalesce(&spans);
        let total = cpu_staged_bytes(&coalesced);
        assert_eq!(total, 12);
        let mut upload = vec![0u8; total as usize];
        let packed = pack_coalesced(&coalesced, &cpu_buf, &mut upload);

        assert_eq!(
            packed,
            vec![
                PackedCopy::Direct { queued_index: 0, offset: 0, at: 0, len: 8 },
                PackedCopy::Cpu { chunk: 0, packed_offset: 0, at: 8, len: 12 },
                PackedCopy::Direct { queued_index: 0, offset: 20, at: 20, len: 4 },
                PackedCopy::Direct { queued_index: 3, offset: 0, at: 24, len: 8 },
            ]
        );
        let mut directs = std::collections::HashMap::new();
        directs.insert(0usize, direct0);
        directs.insert(3usize, direct3);
        let card = apply_packed(&packed, &upload, &directs, 32);
        let expected: Vec<Option<u8>> = [
            0u8, 1, 2, 3, 4, 5, 6, 7,
            0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
            0xB0, 0xB1, 0xB2, 0xB3,
            20, 21, 22, 23,
            100, 101, 102, 103, 104, 105, 106, 107,
        ]
        .into_iter()
        .map(Some)
        .collect();
        assert_eq!(card, expected);
    }

    #[test]
    fn random_mixed_cpu_and_direct_packing_matches_sequential_writes() {
        let mut rng = Rng(0x517c_c1b7_2722_0a95);
        for round in 0..500 {
            let size = 1 + rng.below(200) as usize;
            let n = rng.below(35) as usize;
            let mut cpu_buf = Vec::new();
            let mut directs = std::collections::HashMap::new();
            let mut spans = Vec::with_capacity(n);
            let mut expected = vec![None; size];

            for idx in 0..n {
                let at = rng.below(size as u64) as usize;
                let len = rng.below((size - at + 1) as u64) as usize;
                let bytes: Vec<u8> = (0..len).map(|_| (rng.step() & 0xff) as u8).collect();
                for (k, &b) in bytes.iter().enumerate() {
                    expected[at + k] = Some(b);
                }
                if rng.below(4) == 0 {
                    // Direct upload buffer
                    let buf_id = 0x1000 + (idx + 1) * 0x10;
                    directs.insert(idx, bytes);
                    spans.push(span(buf_id, 0, at as u64, len as u64));
                } else {
                    // CPU-staged
                    let off = cpu_buf.len() as u64;
                    cpu_buf.extend_from_slice(&bytes);
                    spans.push(span(CPU_SPAN_FROM, off, at as u64, len as u64));
                }
            }

            let coalesced = coalesce(&spans);
            let total = cpu_staged_bytes(&coalesced);
            let mut upload = vec![0u8; total as usize];
            let packed = pack_coalesced(&coalesced, &cpu_buf, &mut upload);

            // Verify no two adjacent CPU packed copies touch in destination!
            for w in packed.windows(2) {
                if let (
                    PackedCopy::Cpu { at: a_at, len: a_len, .. },
                    PackedCopy::Cpu { at: b_at, .. },
                ) = (w[0], w[1])
                {
                    assert!(a_at + a_len < b_at, "round {round}: touching CPU packed copies left unmerged: {w:?}");
                }
            }

            let got = apply_packed(&packed, &upload, &directs, size);
            assert_eq!(got, expected, "round {round} byte mismatch");
        }
    }

    #[test]
    fn probe_44_heap_copy_queue_env_must_bypass_cpu_staging() {
        // Finding 4 (MEDIUM): LARP_HEAP_COPY_QUEUE=1 must restore the unstaged
        // direct-upload announcement path as a full rollback.
        assert!(should_cpu_stage(false, 64));
        assert!(should_cpu_stage(false, CPU_STAGE_LIMIT));
        assert!(!should_cpu_stage(false, CPU_STAGE_LIMIT + 1));

        assert!(!should_cpu_stage(true, 64), "LARP_HEAP_COPY_QUEUE=1 must disable CPU staging");
        assert!(!should_cpu_stage(true, CPU_STAGE_LIMIT), "LARP_HEAP_COPY_QUEUE=1 must disable CPU staging");
        assert!(!should_cpu_stage(true, CPU_STAGE_LIMIT + 1));
    }

    #[test]
    fn probe_44_packed_upload_over_arena_piece_most_must_split_into_arena_chunks() {
        // Finding 5 (LOW): packed CPU-staged uploads over ARENA_PIECE_MOST (4 MiB)
        // must split into arena-sized chunks so they never bypass the 16 MiB
        // Staging arenas and allocate standalone committed upload buffers.
        let max_chunk = crate::staging::ARENA_PIECE_MOST;
        for total in [max_chunk + 1, max_chunk * 2, max_chunk * 2 + 1024] {
            let chunks = packed_chunk_sizes(total, max_chunk);
            assert!(chunks.len() >= 2, "total={total} must split into multiple arena chunks: {chunks:?}");
            assert_eq!(chunks.iter().sum::<u64>(), total);
            for &sz in &chunks {
                assert!(sz > 0);
                assert!(
                    !crate::staging::needs_own_buffer(sz),
                    "chunk {sz} must stay <= ARENA_PIECE_MOST ({max_chunk}) to use Staging arenas"
                );
            }
        }
        assert_eq!(packed_chunk_sizes(0, max_chunk), Vec::<u64>::new());
        assert_eq!(packed_chunk_sizes(1024, max_chunk), vec![1024]);
        assert_eq!(packed_chunk_sizes(max_chunk, max_chunk), vec![max_chunk]);

        // Exercise multi-chunk packing across straddling span boundaries and
        // randomized mixed CPU + direct writes with small chunk caps.
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for round in 0..500 {
            let size = 1 + rng.below(180) as usize;
            let n = rng.below(35) as usize;
            let max_c = 1 + rng.below(19);
            let mut cpu_buf = Vec::new();
            let mut directs = std::collections::HashMap::new();
            let mut spans = Vec::with_capacity(n);
            let mut expected = vec![None; size];

            for idx in 0..n {
                let at = rng.below(size as u64) as usize;
                let len = rng.below((size - at + 1) as u64) as usize;
                let bytes: Vec<u8> = (0..len).map(|_| (rng.step() & 0xff) as u8).collect();
                for (k, &b) in bytes.iter().enumerate() {
                    expected[at + k] = Some(b);
                }
                if rng.below(4) == 0 {
                    let buf_id = 0x1000 + (idx + 1) * 0x10;
                    directs.insert(idx, bytes);
                    spans.push(span(buf_id, 0, at as u64, len as u64));
                } else {
                    let off = cpu_buf.len() as u64;
                    cpu_buf.extend_from_slice(&bytes);
                    spans.push(span(CPU_SPAN_FROM, off, at as u64, len as u64));
                }
            }

            let coalesced = coalesce(&spans);
            let total = cpu_staged_bytes(&coalesced);
            let sizes = packed_chunk_sizes(total, max_c);
            assert!(sizes.iter().all(|&s| s > 0 && s <= max_c));
            assert_eq!(sizes.iter().sum::<u64>(), total);

            let mut bufs: Vec<Vec<u8>> = sizes.iter().map(|&s| vec![0u8; s as usize]).collect();
            let mut slices: Vec<&mut [u8]> = bufs.iter_mut().map(|v| v.as_mut_slice()).collect();
            let packed = pack_coalesced_chunks(&coalesced, &cpu_buf, &mut slices);

            // Touching CPU copies within the same chunk must merge.
            for w in packed.windows(2) {
                if let (
                    PackedCopy::Cpu { chunk: ca, at: a_at, len: a_len, .. },
                    PackedCopy::Cpu { chunk: cb, at: b_at, .. },
                ) = (w[0], w[1])
                    && ca == cb
                {
                    assert!(a_at + a_len < b_at, "round {round}: touching same-chunk copies unmerged: {w:?}");
                }
            }

            let got = apply_packed_chunks(&packed, &bufs, &directs, size);
            assert_eq!(got, expected, "round {round} multi-chunk byte mismatch");
        }
    }

    #[test]
    fn coalesce_sorted_fast_path_equals_full_pass() {
        for seed in 1u64..=1_000 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x517c_c1b7_2722_0a95);
            let n = 1 + rng.below(40) as usize;
            let buffers = 1 + rng.below(3);
            let mut cursor = vec![0u64; buffers as usize + 1];
            let mut at = rng.below(32);
            let mut copies = Vec::with_capacity(n);
            for _ in 0..n {
                let len = 1 + rng.below(48);
                let from = 1 + rng.below(buffers) as usize;
                let offset = cursor[from];
                cursor[from] += if rng.below(2) == 0 { len } else { len.next_multiple_of(16) };
                copies.push(span(from, offset, at, len));
                // Mix touching (gap == 0) and gapped (gap > 0) sorted disjoint spans.
                at += len + if rng.below(2) == 0 { 0 } else { 1 + rng.below(24) };
            }
            assert!(is_sorted_disjoint(&copies), "seed {seed}: generated copies must take sorted fast path");
            let fast = coalesce(&copies);
            let full = coalesce_full(&copies);
            assert_eq!(fast, full, "seed {seed}: sorted fast path diverged from coalesce_full");
            well_formed(&copies, &fast);
            assert_eq!(
                once_each(&fast, at),
                in_order(&copies, at),
                "seed {seed}: byte semantics mismatch"
            );
        }
    }

    #[test]
    fn coalesce_unsorted_input_still_takes_full_pass() {
        // Out-of-order touching copies.
        let unsorted = [span(7, 304, 48, 16), span(7, 256, 0, 16), span(7, 272, 16, 32)];
        assert!(!is_sorted_disjoint(&unsorted));
        assert_eq!(coalesce(&unsorted), coalesce_full(&unsorted));
        assert_eq!(coalesce(&unsorted), vec![(1, span(7, 256, 0, 64))]);

        // Overlapping copies (later write wins).
        let overlapping = [span(1, 0, 0, 64), span(2, 128, 16, 32)];
        assert!(!is_sorted_disjoint(&overlapping));
        let out = coalesce(&overlapping);
        assert_eq!(out, coalesce_full(&overlapping));
        assert_eq!(once_each(&out, 64), in_order(&overlapping, 64));

        // Sorted but contains a zero-length span (must fall back and strip empty span).
        let with_zero = [span(1, 0, 0, 16), span(1, 16, 16, 0), span(1, 16, 16, 16)];
        assert!(!is_sorted_disjoint(&with_zero));
        let out = coalesce(&with_zero);
        assert_eq!(out, coalesce_full(&with_zero));
        assert_eq!(out, vec![(0, span(1, 0, 0, 32))]);
        assert_eq!(once_each(&out, 32), in_order(&with_zero, 32));
    }

    #[test]
    fn copy_refs_and_copy_up_record_same_regions() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        struct OwnedRegion {
            class: CopyClass,
            to: u64,
            from: u64,
            offset: u64,
            at: u64,
            len: u64,
        }
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        struct BorrowedRegion<'a> {
            class: CopyClass,
            to: &'a u64,
            from: &'a u64,
            offset: u64,
            at: u64,
            len: u64,
        }

        let dst_buf: u64 = 0xDEAD_BEEF_0000;
        let pieces: Vec<(u64, u64)> = vec![(0xAAAA_0000, 256), (0xBBBB_0000, 1024)];
        let queued_sources: Vec<Option<u64>> = vec![
            None, // Cpu source
            Some(0xCCCC_0000),
            None, // Cpu source (skipped if referenced as Direct)
            Some(0xDDDD_0000),
        ];
        let packed = vec![
            PackedCopy::Cpu { chunk: 0, packed_offset: 64, at: 0x100, len: 128 },
            PackedCopy::Direct { queued_index: 1, offset: 32, at: 0x200, len: 64 },
            PackedCopy::Direct { queued_index: 2, offset: 0, at: 0x300, len: 16 },
            PackedCopy::Cpu { chunk: 1, packed_offset: 0, at: 0x400, len: 512 },
            PackedCopy::Direct { queued_index: 3, offset: 4096, at: 0x800, len: 256 },
            PackedCopy::Cpu { chunk: 99, packed_offset: 0, at: 0x900, len: 32 }, // missing chunk
        ];

        let piece_lookup = |chunk: usize| pieces.get(chunk).map(|(buf, off)| (buf, *off));
        let direct_lookup = |idx: usize| queued_sources.get(idx).and_then(|s| s.as_ref());

        let owned: Vec<OwnedRegion> = resolve_packed_copies(&packed, piece_lookup, direct_lookup)
            .map(|r| OwnedRegion {
                class: CopyClass::Heap,
                to: dst_buf,
                from: *r.from,
                offset: r.offset,
                at: r.at,
                len: r.len,
            })
            .collect();
        let borrowed: Vec<BorrowedRegion<'_>> = resolve_packed_copies(&packed, piece_lookup, direct_lookup)
            .map(|r| BorrowedRegion {
                class: CopyClass::Heap,
                to: &dst_buf,
                from: r.from,
                offset: r.offset,
                at: r.at,
                len: r.len,
            })
            .collect();

        assert_eq!(owned.len(), 4);
        assert_eq!(borrowed.len(), owned.len());
        for (o, b) in owned.iter().zip(&borrowed) {
            assert_eq!(o.class, b.class);
            assert_eq!(o.to, *b.to);
            assert_eq!(o.from, *b.from);
            assert_eq!(o.offset, b.offset);
            assert_eq!(o.at, b.at);
            assert_eq!(o.len, b.len);
        }
        assert_eq!(
            owned,
            vec![
                OwnedRegion { class: CopyClass::Heap, to: dst_buf, from: 0xAAAA_0000, offset: 320, at: 0x100, len: 128 },
                OwnedRegion { class: CopyClass::Heap, to: dst_buf, from: 0xCCCC_0000, offset: 32, at: 0x200, len: 64 },
                OwnedRegion { class: CopyClass::Heap, to: dst_buf, from: 0xBBBB_0000, offset: 1024, at: 0x400, len: 512 },
                OwnedRegion { class: CopyClass::Heap, to: dst_buf, from: 0xDDDD_0000, offset: 4096, at: 0x800, len: 256 },
            ]
        );
    }

    // Striped announcements (`LARP_FEED_STRIPES=1`).

    use std::sync::atomic::AtomicU8;

    /// Memory standing in for the title's: leaked, and atomics, since
    /// threads write it while others take it.
    fn title_memory(len: usize) -> &'static [AtomicU8] {
        Box::leak(
            (0..len)
                .map(|_| AtomicU8::new(0))
                .collect::<Box<[AtomicU8]>>(),
        )
    }

    fn address(memory: &[AtomicU8]) -> usize {
        memory.as_ptr() as usize
    }

    fn write_title(memory: &[AtomicU8], at: usize, bytes: &[u8]) {
        for (k, &b) in bytes.iter().enumerate() {
            memory[at + k].store(b, Ordering::Relaxed);
        }
    }

    /// The stripes' reader over [`title_memory`] (in place of `take_uninit`).
    fn read_title_memory(src: usize, dst: *mut u8, len: usize) {
        for k in 0..len {
            // SAFETY: `src + k` lies in a leaked `[AtomicU8]`; `dst` holds
            // `len` writable bytes.
            unsafe {
                dst.add(k)
                    .write((*((src + k) as *const AtomicU8)).load(Ordering::Relaxed))
            };
        }
    }

    /// Title memory's bytes once no thread writes it.
    fn settled(memory: &[AtomicU8]) -> &[u8] {
        // SAFETY: `AtomicU8` has `u8`'s layout, and no thread writes
        // `memory` while this is read.
        unsafe { std::slice::from_raw_parts(memory.as_ptr().cast::<u8>(), memory.len()) }
    }

    /// One send of `queued` (CPU-staged copies, in queue order) into the
    /// model card buffer `card`, as [`send`] does it after its queue is
    /// taken: spans, [`coalesce`], [`pack_coalesced`], the packed copies.
    fn send_into(queued: &[Queued], cpu_buf: &[u8], card: &mut [u8]) {
        let spans: Vec<Span> = queued
            .iter()
            .map(|q| match q.source {
                Source::Cpu { offset } => span(CPU_SPAN_FROM, offset as u64, q.at, q.len),
                Source::Direct { .. } => unreachable!("the stripes queue CPU-staged copies only"),
            })
            .collect();
        let coalesced = coalesce(&spans);
        let mut upload = vec![0u8; cpu_staged_bytes(&coalesced) as usize];
        let packed = pack_coalesced(&coalesced, cpu_buf, &mut upload);
        for p in packed {
            let PackedCopy::Cpu {
                chunk: 0,
                packed_offset,
                at,
                len,
            } = p
            else {
                panic!("one packed chunk expected: {p:?}");
            };
            let (from, at, len) = (packed_offset as usize, at as usize, len as usize);
            card[at..at + len].copy_from_slice(&upload[from..from + len]);
        }
    }

    /// Drains `stripes` as a send does and applies the batch to `card`.
    fn drain_into(stripes: &Stripes, card: &mut [u8]) -> usize {
        let (mut cpu_buf, mut queued) = (Vec::new(), Vec::new());
        stripes.drain(&mut cpu_buf, &mut queued);
        send_into(&queued, &cpu_buf, card);
        queued.len()
    }

    #[test]
    fn parse_feed_stripes_env() {
        use std::ffi::OsStr;
        assert!(!parse_feed_stripes(None, false), "unset: off");
        assert!(!parse_feed_stripes(Some(OsStr::new("0")), false), "0: off");
        assert!(parse_feed_stripes(Some(OsStr::new("1")), false), "1: on");
        for junk in ["", "yes", "true", "on", "01", " 1", "1 ", "2", "-1"] {
            assert!(
                !parse_feed_stripes(Some(OsStr::new(junk)), false),
                "{junk:?}: off"
            );
        }
        assert!(
            !parse_feed_stripes(Some(OsStr::new("1")), true),
            "forced off with the check on"
        );
        #[cfg(feature = "diagnostics")]
        if check_on() {
            assert_eq!(stripes_wanted(), None, "forced off with LARP_HEAP_CHECK=1");
        }

        assert_eq!(parse_stripe_shift(None), STRIPE_SHIFT, "unset: 64 KiB");
        assert_eq!(STRIPE_SHIFT, 16);
        assert_eq!(parse_stripe_shift(Some(OsStr::new("junk"))), STRIPE_SHIFT);
        assert_eq!(parse_stripe_shift(Some(OsStr::new("-4"))), STRIPE_SHIFT);
        assert_eq!(parse_stripe_shift(Some(OsStr::new("16"))), 14);
        assert_eq!(parse_stripe_shift(Some(OsStr::new("64"))), 16);
        assert_eq!(parse_stripe_shift(Some(OsStr::new("1024"))), 20);
        assert_eq!(
            parse_stripe_shift(Some(OsStr::new("1"))),
            14,
            "clamped up to 16 KiB"
        );
        assert_eq!(
            parse_stripe_shift(Some(OsStr::new("4096"))),
            20,
            "clamped down to 1 MiB"
        );
        assert_eq!(
            parse_stripe_shift(Some(OsStr::new("100"))),
            16,
            "rounded down to 64 KiB"
        );
    }

    #[test]
    fn split_at_stripes_cases() {
        // A heap at 1000 (not on a stripe's edge in memory) of 16-byte stripes.
        let all = |from: usize, to: usize| split_at_stripes(1000, 4, from, to).collect::<Vec<_>>();
        assert_eq!(all(1000, 1016), vec![(0, 1000, 1016)]);
        assert_eq!(all(1010, 1030), vec![(0, 1010, 1016), (1, 1016, 1030)]);
        assert_eq!(all(1000, 1032), vec![(0, 1000, 1016), (1, 1016, 1032)]);
        assert!(all(1020, 1020).is_empty(), "an empty piece is none");
        // One-byte pieces on either side of each edge.
        assert_eq!(all(1015, 1016), vec![(0, 1015, 1016)]);
        assert_eq!(all(1016, 1017), vec![(1, 1016, 1017)]);
        assert_eq!(all(1031, 1032), vec![(1, 1031, 1032)]);
        assert_eq!(all(1032, 1033), vec![(2, 1032, 1033)]);
        // A piece over 70 stripes, starting and ending inside one.
        let (from, to) = (1005, 1000 + 69 * 16 + 3);
        let got = all(from, to);
        assert_eq!(got.len(), 70);
        let mut at = from;
        for (k, &(i, a, b)) in got.iter().enumerate() {
            assert_eq!(
                (i, a),
                (k, at),
                "pieces in order, each from where the last ended"
            );
            assert!(a < b && b <= to);
            assert_eq!((a - 1000) >> 4, i, "the piece begins in its stripe");
            assert_eq!((b - 1 - 1000) >> 4, i, "the piece ends in its stripe");
            assert!(
                b == to || b == 1000 + (i + 1) * 16,
                "cut at the stripe's edge"
            );
            at = b;
        }
        assert_eq!(at, to);
    }

    #[test]
    fn drain_is_last_write_wins() {
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        for round in 0..300 {
            let size = 64 + rng.below(4096) as usize;
            let shift = 3 + rng.below(6) as u32;
            let memory = title_memory(size);
            let base = address(memory);
            let stripes = Stripes::new(base, base + size, shift, &[]).expect("a small heap");
            let mut own = Own::stale();
            // The card buffer as the fill left it: memory starts as zeros.
            let mut card = vec![0u8; size];
            for _ in 0..rng.below(80) {
                let at = rng.below(size as u64) as usize;
                let len = 1 + rng.below((size - at) as u64) as usize;
                let bytes: Vec<u8> = (0..len).map(|_| rng.step() as u8).collect();
                write_title(memory, at, &bytes);
                let got = stripes.announce(base + at, base + at + len, &mut own, read_title_memory);
                assert_eq!((got.kept, got.passed), (len, len));
                assert!(stripes.pending());
                if rng.below(6) == 0 {
                    // A send between announcements.
                    drain_into(&stripes, &mut card);
                }
            }
            drain_into(&stripes, &mut card);
            assert_eq!(
                card,
                settled(memory),
                "round {round}: the card buffer differs from memory"
            );
            assert!(!stripes.pending(), "round {round}: nothing left");
        }
    }

    #[test]
    fn concurrent_announcers_converge() {
        let _sub_lock = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        const SIZE: usize = 8 << 20;
        const HOT: usize = 256 << 10;
        let memory = title_memory(SIZE);
        let base = address(memory);
        let stripes = Stripes::new(base, base + SIZE, STRIPE_SHIFT, &[]).expect("an 8 MiB heap");
        let stripes = &stripes;
        let mut card = vec![0u8; SIZE];
        for round in 0..100u64 {
            let card = &mut card;
            std::thread::scope(|s| {
                let writers: Vec<_> = (0..8u64)
                    .map(|t| {
                        s.spawn(move || {
                            let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (round * 8 + t + 1));
                            let mut own = Own::stale();
                            for k in 0..64u64 {
                                // Half the writes in a hot part, where the
                                // threads meet in the same stripes.
                                let part = if rng.below(2) == 0 { HOT } else { SIZE };
                                let at = rng.below(part as u64) as usize;
                                let len = 1 + rng.below((part - at).min(4096) as u64) as usize;
                                let value = (t * 37 + k * 11 + round) as u8;
                                for i in at..at + len {
                                    memory[i].store(value ^ i as u8, Ordering::Relaxed);
                                }
                                stripes.announce(
                                    base + at,
                                    base + at + len,
                                    &mut own,
                                    read_title_memory,
                                );
                            }
                        })
                    })
                    .collect();
                // The sender, draining while they write.
                while !writers.iter().all(|w| w.is_finished()) {
                    drain_into(stripes, card);
                    std::thread::yield_now();
                }
                for w in writers {
                    w.join().expect("a writer panicked");
                }
            });
            // The last send.
            drain_into(stripes, card);
            let memory = settled(memory);
            if card[..] != memory[..] {
                let i = (0..SIZE)
                    .find(|&i| card[i] != memory[i])
                    .unwrap_or_default();
                panic!(
                    "round {round}: byte {i:#x} is {:#04x} on the card, {:#04x} in memory",
                    card[i], memory[i]
                );
            }
            assert!(!stripes.pending());
        }
    }

    #[test]
    fn dirty_bit_never_lost() {
        let _sub_lock = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        const SIZE: usize = 64 << 10;
        const PIECES: usize = 1_000_000;
        const AT_REST: usize = 1000;
        let memory = title_memory(SIZE);
        let base = address(memory);
        // 1,024 stripes of 64 bytes: 16 words of bits.
        let stripes = Stripes::new(base, base + SIZE, 6, &[]).expect("a small heap");
        let stripes = &stripes;
        let stop = AtomicBool::new(false);
        let mut rng = Rng(0x0123_4567_89ab_cdef);
        let mut own = Own::stale();
        let mut announce = |rng: &mut Rng| {
            let at = rng.below(SIZE as u64) as usize;
            let got = stripes.announce(base + at, base + at + 1, &mut own, read_title_memory);
            assert_eq!(got.copies, 1);
        };
        let drained = std::thread::scope(|s| {
            let sender = s.spawn(|| {
                let (mut cpu_buf, mut queued) = (Vec::new(), Vec::new());
                let mut n = 0;
                while !stop.load(Ordering::SeqCst) {
                    stripes.drain(&mut cpu_buf, &mut queued);
                    n += queued.len();
                    cpu_buf.clear();
                    queued.clear();
                }
                n
            });
            for _ in 0..PIECES - AT_REST {
                announce(&mut rng);
            }
            stop.store(true, Ordering::SeqCst);
            sender.join().expect("the sender panicked")
        });
        // Pieces pushed with no send running: some are left at rest.
        for _ in 0..AT_REST {
            announce(&mut rng);
        }
        // At rest, a stripe holding pieces is named by its bit and by the flag.
        let mut left = 0;
        for (i, stripe) in stripes.stripes.iter().enumerate() {
            let n = stripe.q.lock().unwrap().pieces.len();
            if n > 0 {
                left += n;
                assert!(
                    stripes.pending(),
                    "stripe {i} holds {n} pieces with the flag down"
                );
                let bit = stripes.dirty[i / 64].load(Ordering::SeqCst) & (1 << (i % 64));
                assert_ne!(bit, 0, "stripe {i} holds {n} pieces with its bit clear");
            }
        }
        assert!(left >= AT_REST, "the pieces pushed at rest are held");
        let (mut cpu_buf, mut queued) = (Vec::new(), Vec::new());
        stripes.drain(&mut cpu_buf, &mut queued);
        assert_eq!(queued.len(), left);
        assert_eq!(
            drained + queued.len(),
            PIECES,
            "every piece pushed is drained once"
        );
        assert!(!stripes.pending());
        assert!(
            stripes
                .stripes
                .iter()
                .all(|s| s.q.lock().unwrap().pieces.is_empty())
        );
        assert!(stripes.dirty.iter().all(|w| w.load(Ordering::SeqCst) == 0));
    }

    #[test]
    fn cards_own_generation() {
        let memory = title_memory(1024);
        let base = address(memory);
        // 64-byte stripes; the card owns [256, 512).
        let stripes =
            Stripes::new(base, base + 1024, 6, &[(base + 256, base + 512)]).expect("a small heap");
        let mut own = Own::stale();
        // Inside the card's own range: refused, nothing queued.
        let got = stripes.announce(base + 300, base + 400, &mut own, read_title_memory);
        assert_eq!(
            got,
            Announced {
                copies: 0,
                kept: 0,
                passed: 100
            }
        );
        assert!(!stripes.pending(), "nothing pushed, no flag");
        assert_eq!(own.generation, 0);
        // Across its start: the part before it only.
        let got = stripes.announce(base + 200, base + 300, &mut own, read_title_memory);
        assert_eq!(
            got,
            Announced {
                copies: 1,
                kept: 56,
                passed: 100
            }
        );
        // The card's own ranges change (`cards_own`): this thread's copy is
        // stale and is read again before its next piece.
        stripes.set_cards(&[(base, base + 128)]);
        let got = stripes.announce(base + 64, base + 320, &mut own, read_title_memory);
        assert_eq!(
            got,
            Announced {
                copies: 3,
                kept: 192,
                passed: 256
            }
        );
        assert_eq!(own.generation, 1);
        // They change while a piece is taken, under its stripe's lock: the
        // next piece's stripe sees the new generation and its bytes are the
        // card's now.
        let changed = AtomicBool::new(false);
        let got = stripes.announce(base + 512, base + 1024, &mut own, |src, dst, len| {
            if !changed.swap(true, Ordering::SeqCst) {
                stripes.set_cards(&[(base + 576, base + 1024)]);
            }
            read_title_memory(src, dst, len)
        });
        assert_eq!(
            got,
            Announced {
                copies: 1,
                kept: 64,
                passed: 512
            }
        );
        assert_eq!(own.generation, 2);
        let (mut cpu_buf, mut queued) = (Vec::new(), Vec::new());
        stripes.drain(&mut cpu_buf, &mut queued);
        let placed: Vec<(u64, u64)> = queued.iter().map(|q| (q.at, q.len)).collect();
        assert_eq!(
            placed,
            vec![(128, 64), (200, 56), (192, 64), (256, 64), (512, 64)]
        );
    }

    #[test]
    fn global_pieces_precede_stripe_pieces() {
        const SIZE: usize = 4096;
        let memory = title_memory(SIZE);
        let base = address(memory);
        // The fill: the whole heap as it was, on the feed's own queue.
        write_title(memory, 0, &[0xaa; SIZE]);
        let mut cpu_buf = settled(memory).to_vec();
        let mut queued = vec![Queued {
            source: Source::Cpu { offset: 0 },
            at: 0,
            len: SIZE as u64,
        }];
        // Later announcements, in the stripes.
        let stripes = Stripes::new(base, base + SIZE, 8, &[]).expect("a small heap");
        let mut own = Own::stale();
        let mut rng = Rng(0x5eed_0001);
        for k in 0..50u8 {
            let at = rng.below(SIZE as u64) as usize;
            let len = 1 + rng.below((SIZE - at).min(512) as u64) as usize;
            write_title(memory, at, &vec![k; len]);
            stripes.announce(base + at, base + at + len, &mut own, read_title_memory);
        }
        stripes.drain(&mut cpu_buf, &mut queued);
        assert!(queued.len() > 1);
        assert_eq!(
            (queued[0].at, queued[0].len),
            (0, SIZE as u64),
            "the feed's queue first"
        );
        assert!(
            queued[1..]
                .iter()
                .all(|q| matches!(q.source, Source::Cpu { offset } if offset >= SIZE)),
            "then the stripes' pieces, their bytes after the fill's"
        );
        let mut card = vec![0u8; SIZE];
        send_into(&queued, &cpu_buf, &mut card);
        assert_eq!(card, settled(memory));
        // The other order would send the fill's older bytes over the later ones.
        let fill = queued.remove(0);
        queued.push(fill);
        let mut card = vec![0u8; SIZE];
        send_into(&queued, &cpu_buf, &mut card);
        assert_ne!(
            card,
            settled(memory),
            "the order matters, and the test sees it"
        );
    }

    #[test]
    fn legacy_loop_leaves_for_stripes() {
        let _sub_lock = crate::host::SUBMISSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        const SIZE: usize = 1024;
        let memory = title_memory(SIZE);
        let base = address(memory);
        write_title(memory, 100, &[7; 100]);
        // Stands in for the feed's own queue, under its lock.
        let feed: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
        let published: OnceLock<Stripes> = OnceLock::new();
        // No stripes yet: the lock is the feed's.
        assert!(matches!(
            feed_or_stripes(&feed, &published),
            Locked::Feed(_)
        ));
        let left = std::thread::scope(|s| {
            // The fill holds the feed's lock.
            let mut fill = feed.lock().unwrap();
            // An announcement found no stripes and waits on the lock.
            let announcer = s.spawn(|| match feed_or_stripes(&feed, &published) {
                Locked::Feed(mut queue) => {
                    queue.push("announcement");
                    None
                }
                Locked::Stripes(stripes) => {
                    let mut own = Own::stale();
                    Some(stripes.announce(base + 100, base + 200, &mut own, read_title_memory))
                }
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            fill.push("fill");
            let made = Stripes::new(base, base + SIZE, 6, &[]).expect("a small heap");
            assert!(published.set(made).is_ok());
            drop(fill);
            announcer.join().expect("the announcer panicked")
        });
        // [100, 200) over the 64-byte stripes 1, 2 and 3.
        assert_eq!(
            left,
            Some(Announced {
                copies: 3,
                kept: 100,
                passed: 100
            }),
            "it left for the stripes"
        );
        assert_eq!(
            *feed.lock().unwrap(),
            vec!["fill"],
            "nothing but the fill on the feed's queue"
        );
        let stripes = published.get().expect("published");
        let mut card = vec![0u8; SIZE];
        assert_eq!(drain_into(stripes, &mut card), 3);
        assert_eq!(card, settled(memory));
    }

    #[test]
    fn spare_capacity_is_bounded() {
        const SIZE: usize = 1024;
        let shift: u32 = 6;
        let memory = title_memory(SIZE);
        let base = address(memory);
        let stripes = Stripes::new(base, base + SIZE, shift, &[]).expect("a small heap");
        let mut own = Own::stale();
        // One stripe written over and over between two sends.
        for k in 0..100_000usize {
            let (at, len) = (k % 50, 1 + k % 14);
            stripes.announce(base + at, base + at + len, &mut own, read_title_memory);
        }
        {
            let q = stripes.stripes[0].q.lock().unwrap();
            assert!(q.bytes.capacity() > 2 << shift && q.pieces.capacity() > STRIPE_SPARE_PIECES);
        }
        let bounded = |what: &str, q: &StripeQ| {
            assert!(
                q.bytes.is_empty() && q.pieces.is_empty(),
                "{what} is not empty"
            );
            assert!(
                q.bytes.capacity() <= 2 << shift,
                "{what} keeps {} bytes",
                q.bytes.capacity()
            );
            assert!(
                q.pieces.capacity() <= STRIPE_SPARE_PIECES,
                "{what} keeps {} pieces",
                q.pieces.capacity()
            );
        };
        let mut card = vec![0u8; SIZE];
        assert_eq!(drain_into(&stripes, &mut card), 100_000);
        bounded("the spare", &stripes.spare.lock().unwrap());
        bounded("the drained stripe", &stripes.stripes[0].q.lock().unwrap());
        // Written and drained again: still bounded, wherever the capacity went.
        stripes.announce(base, base + 64, &mut own, read_title_memory);
        assert_eq!(drain_into(&stripes, &mut card), 1);
        bounded("the spare", &stripes.spare.lock().unwrap());
        for (i, stripe) in stripes.stripes.iter().enumerate() {
            bounded(&format!("stripe {i}"), &stripe.q.lock().unwrap());
        }
        assert_eq!(card, settled(memory));
    }
}
