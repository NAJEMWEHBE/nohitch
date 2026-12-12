//! The host GPU: one D3D12 device, two queues (`crate::queues`: the title's
//! graphics queue and the layer's own work on one, the title's compute
//! queues on the other), and a window to present on.
//!
//! Submissions are sent ahead and land on a thread of their own ([`late`]);
//! in the timing run every submission is waited for, so CPU and GPU never
//! overlap there.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

use crate::askwhy::{Ask, Who};
use crate::hostmem::Pool;

/// Resource states without the console's own bits (compression hints from
/// bit 25 up), which the host rejects.
pub(crate) fn pc_state(state: u32) -> u32 {
    state & 0x01ff_ffff
}

/// A console state as a host texture state: PC bits only, and none of the
/// buffer-only ones the console allows on textures (vertex, constant and
/// index buffer, stream out, indirect arguments, as in "generic read").
pub(crate) fn texture_state(state: u32) -> u32 {
    const BUFFER_ONLY: u32 = 0x1 | 0x2 | 0x100 | 0x200;
    pc_state(state) & !BUFFER_ONLY
}

/// The render target slots of a thread's own view heap ([`Host::rtv`]):
/// as many as a list binds at once.
const TARGET_SLOTS: u32 = D3D12_SIMULTANEOUS_RENDER_TARGET_COUNT;

/// A thread's own host target views ([`Host::rtv`], [`Host::dsv`]):
/// [`TARGET_SLOTS`] render target slots and one depth slot, in heaps made
/// at the thread's first view. A view lives only until the command that
/// names it is recorded (`OMSetRenderTargets` or a `Clear*View`: D3D12
/// copies the descriptors at that call), and only the thread that owns a
/// slot writes it, so no other thread's view can take its place between
/// the making and the recording. Every caller records before it makes
/// another view at the same slot: the targets of a draw take one slot each,
/// by their place; a clear and a layer pass make one view and record it at
/// once. The heaps are released when the thread ends; the host device,
/// static, outlives them.
struct TargetViews {
    rtvs: ID3D12DescriptorHeap,
    dsvs: ID3D12DescriptorHeap,
}

thread_local! {
    static TARGET_VIEWS: std::cell::OnceCell<TargetViews> = const { std::cell::OnceCell::new() };
}

pub(crate) struct Host {
    pub(crate) device: ID3D12Device,
    /// The host queues, by `crate::queues::GRAPHICS` and `COMPUTE`.
    queues: [ID3D12CommandQueue; 2],
    /// Each queue's fence, signalled behind what goes to it.
    fences: [ID3D12Fence; 2],
    /// The last value signalled on each queue's fence, behind the
    /// submission lock.
    submitted: Mutex<[u64; 2]>,
    /// The same values once their signals are on the queues, for threads
    /// that do not hold the submission lock (the relay's fetch).
    signalled: [std::sync::atomic::AtomicU64; 2],
    /// Per queue, the value of the other queue's fence it was told to wait
    /// for last ([`Host::order`]); held while a wait is put on a queue, so
    /// that what any thread sends after it is behind it.
    waited: Mutex<[u64; 2]>,
    /// Per host queue, the other queue's fence value the title's waits put
    /// its work behind, the highest so far ([`Host::title_ordered`]).
    ordered: [std::sync::atomic::AtomicU64; 2],
    /// A send of the layer's went to the graphics queue in the submission
    /// being prepared ([`Host::graphics_send`], [`Host::sends_signal`]).
    sends_made: std::sync::atomic::AtomicBool,
    /// The graphics queue's fence value signalled behind the layer's last
    /// sends ([`Host::sends_signal`]).
    sends_at: std::sync::atomic::AtomicU64,
    /// The highest graphics queue fence value signalled behind an inline
    /// buffer copy (`heapfeed` / `small_send`), and the value `copy_queue` has
    /// waited for so far ([`Host::copies_behind_inline`]). Used once on the
    /// transition from graphics-only inline mode to copy-queue mode when
    /// compute first runs.
    inline_copy_at: std::sync::atomic::AtomicU64,
    copy_waited_inline: std::sync::atomic::AtomicU64,
    /// The copy queue: copies from upload memory into buffers in the
    /// card's memory, run beside the host queues ([`Host::copy_send`]); its
    /// fence, signalled behind each send.
    copy_queue: ID3D12CommandQueue,
    copy_fence: ID3D12Fence,
    /// The last value signalled on `copy_fence` (sent under the submission
    /// lock).
    copy_sent: std::sync::atomic::AtomicU64,
    /// Per host queue, the value of `copy_fence` it was told to wait for
    /// last, or found reached ([`Host::behind_copies`]).
    copy_waited: Mutex<[u64; 2]>,
    /// Signalled on the graphics queue behind each send that maps chunks
    /// of the pieces' buffers ([`Host::geometry_tiles_sent`]): the last
    /// value signalled, and the value the copy queue was told to wait for
    /// last ([`Host::copies_behind_tiles`]). Both under the submission lock.
    tiles_fence: ID3D12Fence,
    tiles_sent: std::sync::atomic::AtomicU64,
    tiles_waited: std::sync::atomic::AtomicU64,
    /// Waited on under the submission lock, for `fences[GRAPHICS]`.
    event: HANDLE,
    /// The size of a render target descriptor, for the slots of the
    /// threads' own view heaps ([`TargetViews`]; the depth heap has one).
    rtv_size: u32,
    /// With `LARP_D3D12_DEBUG` set: the debug layer's messages.
    messages: Option<ID3D12InfoQueue>,
    presenter: Mutex<Option<Presenter>>,
    /// The adapter the device is on, for its memory budget
    /// ([`Host::video_memory`]); `None` if the system does not name it.
    adapter: Option<IDXGIAdapter3>,
}

// SAFETY: D3D12 devices, queues, fences and descriptor heaps are
// free-threaded; the event handle is only waited on under `submitted`.
unsafe impl Send for Host {}
// SAFETY: as above.
unsafe impl Sync for Host {}

/// Host objects the title let go of while a submission may still use them
/// (a texture its descriptors name, a descriptor slot's old resource), by
/// the submission count they wait for. The title's descriptor writes and
/// releases reach the host at once, from its own threads, while the host
/// runs a submission: freeing there is a GPU page fault on the freed
/// texture (a device hang).
static RETIRED: Mutex<Vec<(u64, Retired)>> = Mutex::new(Vec::new());
/// Host submissions started and finished (waited for or landed).
static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Monotonic lifetime epoch published by [`LIFETIME`] when `LARP_ASYNC_SUBMIT=1`:
/// - `LIFETIME_ISSUED`: highest sequence number issued to any queued, held, or
///   started submission.
/// - `LIFETIME_FINISHED`: highest sequence number `k` such that every sequence
///   `1..=k` has either finished on the GPU (`FINISHED >= sub`) or completed as
///   a no-op (empty Execute, empty order, Queue release, or panic before submit).
///
/// Invariant (async submit enabled):
/// 1. `LIFETIME_FINISHED <= LIFETIME_ISSUED`, and both are monotonically
///    non-decreasing.
/// 2. Every queued `SubmitOp::Execute`, `Held::Run`, active executing part, or
///    in-flight GPU submission owns a reference on its `seq <= LIFETIME_ISSUED`
///    in `LIFETIME.open`.
/// 3. `LIFETIME_FINISHED == open.keys().next().map_or(issued, |&min| min - 1)`.
///
/// When `LARP_ASYNC_SUBMIT` is unset (the default), [`async_lifetime_active`]
/// is `false`: `LIFETIME` is never locked or updated, and every stamp consumer
/// reads `(STARTED, FINISHED)` directly, matching `dev/fps`.
static LIFETIME_ISSUED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LIFETIME_FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct LifetimeState {
    issued: u64,
    /// Open sequence numbers -> live reference count (> 0).
    open: std::collections::BTreeMap<u64, u32>,
    /// In-flight host submission number -> sequence number(s) bound to it.
    bound_to_sub: std::collections::BTreeMap<u64, Vec<u64>>,
    /// Highest `FINISHED` host submission already drained from `bound_to_sub`.
    last_finished_sub: u64,
}

impl LifetimeState {
    const fn new() -> Self {
        Self {
            issued: 0,
            open: std::collections::BTreeMap::new(),
            bound_to_sub: std::collections::BTreeMap::new(),
            last_finished_sub: 0,
        }
    }

    fn safe(&self) -> u64 {
        match self.open.keys().next() {
            Some(&min_open) => min_open.saturating_sub(1),
            None => self.issued,
        }
    }

    fn allocate_one(&mut self) -> u64 {
        self.issued += 1;
        let seq = self.issued;
        self.open.insert(seq, 1);
        LIFETIME_ISSUED.store(seq, Ordering::Release);
        seq
    }

    fn add_ref(&mut self, seq: u64) {
        *self.open.entry(seq).or_insert(0) += 1;
    }

    fn release_ref(&mut self, seq: u64) {
        if let std::collections::btree_map::Entry::Occupied(mut e) = self.open.entry(seq) {
            let count = e.get_mut();
            if *count <= 1 {
                e.remove();
            } else {
                *count -= 1;
            }
        }
    }
}

static LIFETIME: Mutex<LifetimeState> = Mutex::new(LifetimeState::new());

#[cfg(test)]
/// Test override for [`async_lifetime_active`]:
/// 0 = follow `late() && async_submit_enabled()`, 1 = force off, 2 = force on.
static TEST_ASYNC_LIFETIME: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether async lifetime sequence tracking is active (`LARP_ASYNC_SUBMIT=1`
/// with late submissions). Always `false` on the default-off path.
#[inline]
pub(crate) fn async_lifetime_active() -> bool {
    #[cfg(test)]
    {
        match TEST_ASYNC_LIFETIME.load(Ordering::Acquire) {
            1 => return false,
            2 => return true,
            _ => {}
        }
    }
    late() && crate::queue::async_submit_enabled()
}

/// Host submissions started (or queued, when async submit is enabled) so far,
/// and the number up to which they have finished: what is noted at the first is
/// read by no list the card may still run once the second has reached it.
pub(crate) fn submissions() -> (u64, u64) {
    if !async_lifetime_active() {
        return (STARTED.load(Ordering::Acquire), FINISHED.load(Ordering::Acquire));
    }
    let issued = LIFETIME_ISSUED.load(Ordering::Acquire);
    let finished = LIFETIME_FINISHED.load(Ordering::Acquire);
    (issued, finished.min(issued))
}

#[inline]
fn lifetime_finished() -> u64 {
    if !async_lifetime_active() {
        return FINISHED.load(Ordering::Acquire);
    }
    LIFETIME_FINISHED.load(Ordering::Acquire)
}

thread_local! {
    /// Sequence number owned by the currently executing async submission part
    /// on this thread. Consumed by [`start_submission`] (moving the ref into
    /// `bound_to_sub`) or completed as a no-op by [`ActiveSubmitTicket::drop`]
    /// if the part returns without submitting (e.g. empty order).
    static ACTIVE_TICKET: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Monotonic lifetime ticket for a queued or held async submission (or one
/// part of a multi-part `SubmitOp::Execute`). Dropping an unconsumed ticket
/// completes its sequence reference as a no-op so no consumer is ever stranded.
pub(crate) struct SubmitTicket {
    seq: Option<u64>,
}

impl SubmitTicket {
    /// Allocates a new monotonic sequence number before enqueuing onto `larp-submit`.
    pub(crate) fn reserve() -> Self {
        let mut state = LIFETIME.lock().unwrap_or_else(|e| e.into_inner());
        let seq = state.allocate_one();
        Self { seq: Some(seq) }
    }

    /// Allocates a ticket only when async lifetime tracking is active; returns
    /// `None` on the default-off path without locking or modifying counters.
    pub(crate) fn reserve_if_active() -> Option<Self> {
        async_lifetime_active().then(Self::reserve)
    }

    /// Shares this ticket's sequence number with an additional part (e.g. an
    /// immediate run or `Held::Run` split from a multi-part `SubmitOp::Execute`).
    pub(crate) fn clone_part(&self) -> Self {
        if let Some(seq) = self.seq {
            let mut state = LIFETIME.lock().unwrap_or_else(|e| e.into_inner());
            state.add_ref(seq);
            Self { seq: Some(seq) }
        } else {
            Self { seq: None }
        }
    }

    /// Moves this ticket's reference into the calling thread's active slot
    /// while executing the submission, keeping `seq` open without dipping until
    /// [`start_submission`] binds it to the GPU submission or the scope drops.
    pub(crate) fn activate(mut self) -> ActiveSubmitTicket {
        let seq = self.seq.take();
        let prev = ACTIVE_TICKET.with(|cell| cell.replace(seq));
        ActiveSubmitTicket { prev }
    }
}

impl Drop for SubmitTicket {
    fn drop(&mut self) {
        if let Some(seq) = self.seq.take() {
            cancel_lifetime_seq(seq);
        }
    }
}

/// Active thread-local scope for an executing async submission part's ticket.
pub(crate) struct ActiveSubmitTicket {
    prev: Option<u64>,
}

impl Drop for ActiveSubmitTicket {
    fn drop(&mut self) {
        let leftover = ACTIVE_TICKET.with(|cell| cell.replace(self.prev));
        if let Some(seq) = leftover {
            cancel_lifetime_seq(seq);
        }
    }
}

fn cancel_lifetime_seq(seq: u64) {
    let advanced = {
        let mut state = LIFETIME.lock().unwrap_or_else(|e| e.into_inner());
        let prev_safe = state.safe();
        state.release_ref(seq);
        let new_safe = state.safe();
        LIFETIME_FINISHED.store(new_safe, Ordering::Release);
        new_safe > prev_safe
    };
    if advanced {
        bury_finished();
    }
}

/// Fans out the calling thread's active [`SubmitTicket`] across `segment_count`
/// per-queue submission segments when `segment_count > 1` and async lifetime
/// tracking is active.
///
/// Consumes `ACTIVE_TICKET` and adds `segment_count - 1` extra references on
/// the same sequence number under `LIFETIME` before any segment submits, then
/// returns one [`SubmitTicket`] per segment. Each segment activates its own
/// handle so every real `ExecuteCommandLists` segment bumps `STARTED`/`FINISHED`
/// and binds the original sequence to its own submission number;
/// `LIFETIME_FINISHED` cannot advance past that sequence until every segment
/// finishes on the GPU (or cancels on early return / panic). On the default-off
/// path, single-segment runs, or when no ticket is active, performs zero locks
/// and zero allocations.
fn fan_out_active_ticket(segment_count: usize) -> Vec<SubmitTicket> {
    if segment_count <= 1 || !async_lifetime_active() {
        return Vec::new();
    }
    let Some(seq) = ACTIVE_TICKET.with(|cell| cell.take()) else {
        return Vec::new();
    };
    {
        let mut state = LIFETIME.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 1..segment_count {
            state.add_ref(seq);
        }
    }
    (0..segment_count).map(|_| SubmitTicket { seq: Some(seq) }).collect()
}

/// Advances `STARTED` by 1 and returns the new submission number. When async
/// submit is enabled, binds the calling thread's active [`SubmitTicket`] (or a
/// freshly allocated sequence for direct/present submissions) to
/// `this_submission` until `FINISHED` reaches it.
pub(crate) fn start_submission() -> u64 {
    if !async_lifetime_active() {
        return STARTED.fetch_add(1, Ordering::AcqRel) + 1;
    }
    let ticket_seq = ACTIVE_TICKET.with(|cell| cell.take());
    let mut state = LIFETIME.lock().unwrap_or_else(|e| e.into_inner());
    let this_submission = STARTED.fetch_add(1, Ordering::AcqRel) + 1;
    if this_submission <= state.last_finished_sub {
        if let Some(seq) = ticket_seq {
            state.release_ref(seq);
            LIFETIME_FINISHED.store(state.safe(), Ordering::Release);
        }
    } else {
        let seq = match ticket_seq {
            Some(seq) => seq,
            None => state.allocate_one(),
        };
        state.bound_to_sub.entry(this_submission).or_default().push(seq);
    }
    this_submission
}

/// Records that host submissions up to `last` have finished on the GPU,
/// advancing [`LIFETIME_FINISHED`] when async submit is enabled.
fn finish_submission(last: u64) {
    FINISHED.store(last, Ordering::Release);
    if !async_lifetime_active() {
        return;
    }
    let mut state = LIFETIME.lock().unwrap_or_else(|e| e.into_inner());
    if last > state.last_finished_sub {
        state.last_finished_sub = last;
    }
    let cutoff = state.last_finished_sub + 1;
    let remaining = state.bound_to_sub.split_off(&cutoff);
    let completed = std::mem::replace(&mut state.bound_to_sub, remaining);
    for (_sub, seqs) in completed {
        for seq in seqs {
            state.release_ref(seq);
        }
    }
    LIFETIME_FINISHED.store(state.safe(), Ordering::Release);
}

/// A list of ours sent ahead of a submission, open, and the lease of the
/// allocator it records from (`crate::allocators`).
pub(crate) type Small = (crate::allocators::Lease, ID3D12GraphicsCommandList);

/// The small lists of the layer's sends ([`Host::small_list_of`]:
/// readback objects' bytes up to their copies, [`Host::small_send`]; the
/// texture events' uploads; title lists' waits recorded anew), split by
/// allocator kind (0 = direct, 1 = compute) so direct and compute lists never
/// mix, each with the submission it went in, the lease of the allocator it was
/// recorded from and the copies it names, held until that submission has
/// finished ([`FINISHED`]); then the lease goes back and the list is used again.
type SmallList = (
    u64,
    Option<crate::allocators::Lease>,
    ID3D12GraphicsCommandList,
    Vec<std::sync::Arc<crate::shadow::Shadow>>,
);
static SMALL_LISTS: Mutex<[Vec<SmallList>; 2]> = Mutex::new([Vec::new(), Vec::new()]);

fn small_pool_index(alloc_kind: usize) -> usize {
    usize::from(alloc_kind == crate::allocators::COMPUTE)
}

/// The copy queue's lists ([`Host::copy_send`]), each with the submission
/// it went ahead of and the lease of the allocator it was recorded from:
/// given back, and the list used again, once that submission has finished
/// ([`FINISHED`]), which its queue ran behind the list's copies.
type CopyList = (u64, Option<crate::allocators::Lease>, ID3D12GraphicsCommandList);
static COPY_LISTS: Mutex<Vec<CopyList>> = Mutex::new(Vec::new());

/// Keeps `small`, closed and sent ahead of submission `number` for allocator
/// kind `alloc_kind`, with the copies it names ([`SMALL_LISTS`]).
fn keep_small_of(
    number: u64,
    alloc_kind: usize,
    (lease, list): Small,
    held: Vec<std::sync::Arc<crate::shadow::Shadow>>,
) {
    lease.closed();
    SMALL_LISTS.lock().unwrap_or_else(|e| e.into_inner())[small_pool_index(alloc_kind)]
        .push((number, Some(lease), list, held));
}

/// Keeps `small` (a direct list), closed and sent ahead of submission `number`,
/// with the copies it names ([`SMALL_LISTS`]).
fn keep_small(number: u64, small: Small, held: Vec<std::sync::Arc<crate::shadow::Shadow>>) {
    keep_small_of(number, crate::allocators::DIRECT, small, held);
}

/// Keeps `copy`, closed and sent ahead of submission `number` on the copy
/// queue ([`COPY_LISTS`]).
fn keep_copy(number: u64, (lease, list): Small) {
    lease.closed();
    COPY_LISTS.lock().unwrap_or_else(|e| e.into_inner()).push((number, Some(lease), list));
}

/// Copies were sent to the copy queue ([`Host::copy_send`]) that its fence
/// is not yet signalled behind: signalled where the next host submission's
/// queue goes behind them ([`Host::behind_copies`]).
static COPIES_UNSIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Since the last frame line: host submissions whose queue was to go behind
/// copies of the copy queue it was not behind yet ([`Host::behind_copies`]),
/// and of them those for which the copy queue had not reached them (a wait
/// was put on the queue).
static COPY_WAITS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Since the last frame line: per [`CopyClass`], the copies the copy queue
/// was sent and their bytes; then its lists (each an `ExecuteCommandLists`
/// call of its own) and its fence signals.
static COPY_COUNTS: [std::sync::atomic::AtomicU64; 2 * COPY_CLASSES + 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2 * COPY_CLASSES + 2];
const COPY_LIST_COUNT: usize = 2 * COPY_CLASSES;
const COPY_SIGNAL_COUNT: usize = 2 * COPY_CLASSES + 1;

/// What a copy on the copy queue carries (for the counts only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum CopyClass {
    /// The fed graphics heap (`crate::heapfeed`).
    Heap = 0,
    /// A buffer object's bytes (`crate::bufobj`, `crate::shadow::owned_sends`).
    Object = 1,
    /// A taken buffer's bytes (`crate::wcheap`, `crate::shadow::owned_sends`).
    Taken = 2,
    /// Pieces' bytes (`crate::pieces`, [`Host::pieces_send`]).
    Pieces = 3,
}

/// How many [`CopyClass`]es there are.
const COPY_CLASSES: usize = 4;

/// A copy the copy queue makes ([`Host::copy_send`]): `len` bytes from
/// `offset` of upload buffer `from` to offset `at` of buffer `to` in the
/// card's memory.
pub(crate) struct CopyUp {
    pub(crate) class: CopyClass,
    pub(crate) to: ID3D12Resource,
    pub(crate) from: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
}

/// A borrowed view of a [`CopyUp`] for [`Host::copy_send_refs`]: avoids
/// COM `AddRef`/`Release` cloning on the copy-queue route when the caller
/// already holds both resources alive across the call.
#[derive(Clone, Copy)]
pub(crate) struct CopyRef<'a> {
    pub(crate) class: CopyClass,
    pub(crate) to: &'a ID3D12Resource,
    pub(crate) from: &'a ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
}

impl CopyUp {
    #[inline]
    pub(crate) fn as_ref(&self) -> CopyRef<'_> {
        CopyRef {
            class: self.class,
            to: &self.to,
            from: &self.from,
            offset: self.offset,
            at: self.at,
            len: self.len,
        }
    }
}

/// Disjoint ranges `[from, to)` of one buffer by their start, those that
/// touch joined.
#[derive(Default)]
pub(crate) struct Spans(std::collections::BTreeMap<u64, u64>);

impl Spans {
    /// Whether one range holds all of `[from, to)`.
    fn covers(&self, from: u64, to: u64) -> bool {
        self.0.range(..=from).next_back().is_some_and(|(_, &end)| end >= to)
    }

    /// Whether a range shares a byte with `[from, to)`.
    fn meets(&self, from: u64, to: u64) -> bool {
        self.0.range(..to).next_back().is_some_and(|(_, &end)| end > from)
    }

    /// `[from, to)` joined in. The ranges it meets or touches go one at a
    /// time (no list of them is made): those are apart and do not touch, so
    /// what one adds to `to` reaches no other.
    pub(crate) fn add(&mut self, mut from: u64, mut to: u64) {
        if let Some((&a, &b)) = self.0.range(..=from).next_back()
            && b >= from
        {
            from = a;
            to = to.max(b);
        }
        while let Some((&a, &b)) = self.0.range(from..=to).next() {
            self.0.remove(&a);
            to = to.max(b);
        }
        self.0.insert(from, to);
    }

    /// The parts of `[from, to)` no range holds, in order, given to `f`.
    pub(crate) fn gaps(&self, from: u64, to: u64, mut f: impl FnMut(u64, u64)) {
        if from >= to {
            return;
        }
        let mut at = from;
        if let Some((_, &b)) = self.0.range(..from).next_back() {
            at = at.max(b);
        }
        for (&a, &b) in self.0.range(from..to) {
            if at >= to {
                break;
            }
            if a > at {
                f(at, a);
            }
            at = at.max(b);
        }
        if at < to {
            f(at, to);
        }
    }
}

/// The copies `copies` (the buffer each writes, as its interface pointer;
/// the offset there; bytes), in the order they were taken, as the copy
/// queue's runs: indices into `copies`, in order. The same bytes are the
/// same offsets of the same buffer (the destinations are buffers of their
/// own: no two alias). A copy all of whose bytes later copies write is left
/// out (those hold later bytes); a copy that writes a byte an earlier copy
/// of the run writes begins the next run, which the queue runs after it.
///
/// Copies that are already apart, of one buffer, in the order of where
/// they go and none empty (the fed heap's, `crate::heapfeed::send`) are
/// one run of them all, as the full pass would find, without it.
fn copy_runs(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
    if !copies.is_empty()
        && copies.iter().all(|c| c.2 > 0)
        && copies.windows(2).all(|w| w[0].0 == w[1].0 && w[0].1.saturating_add(w[0].2) <= w[1].1)
    {
        return vec![(0..copies.len()).collect()];
    }
    copy_runs_any(copies)
}

/// [`copy_runs`] for copies in any order: the full pass.
fn copy_runs_any(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
    let mut later: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
    let mut kept = vec![false; copies.len()];
    for (i, &(to, at, len)) in copies.iter().enumerate().rev() {
        let later = later.entry(to).or_default();
        if !later.covers(at, at + len) {
            kept[i] = true;
            later.add(at, at + len);
        }
    }
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut run: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
    for (i, &(to, at, len)) in copies.iter().enumerate().filter(|(i, _)| kept[*i]) {
        if runs.is_empty() || run.get(&to).is_some_and(|s| s.meets(at, at + len)) {
            runs.push(Vec::new());
            run.clear();
        }
        run.entry(to).or_default().add(at, at + len);
        if let Some(last) = runs.last_mut() {
            last.push(i);
        }
    }
    runs
}

/// Parses `LARP_HEAP_COPY_QUEUE`. The legacy copy-queue path is the default
/// until the inline path has had a live play-test; only `"0"` turns the inline
/// path on.
fn parse_heap_copy_queue(val: Option<&std::ffi::OsStr>) -> bool {
    !val.is_some_and(|v| v == "0")
}

/// The legacy upload path (dedicated copy queue, direct `Staging`
/// announcements without CPU scratch coalescing, and immediate `object_send`
/// submission timing) is the default. `LARP_HEAP_COPY_QUEUE=0` turns on the
/// inline uploads, CPU coalescing and deferred object sends.
pub(crate) fn heap_copy_queue_forced() -> bool {
    static FORCED: OnceLock<bool> = OnceLock::new();
    *FORCED.get_or_init(|| {
        let on = parse_heap_copy_queue(std::env::var_os("LARP_HEAP_COPY_QUEUE").as_deref());
        if on {
            tracing::info!(
                "heapfeed and buffer uploads: legacy path (copy queue, direct staging, immediate object_send); \
                 LARP_HEAP_COPY_QUEUE=0 turns on inline uploads"
            );
        } else {
            tracing::info!(
                "heapfeed and buffer uploads: inline uploads, CPU coalescing and deferred object sends on \
                 (LARP_HEAP_COPY_QUEUE=0)"
            );
        }
        on
    })
}

/// Where buffer uploads (`heapfeed` and non-readback `small_send` copies) run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferCopyRoute {
    /// Record into a direct list with an enhanced global barrier and prepend
    /// directly to `lists` in the submission's `ExecuteCommandLists` batch
    /// (or submit ahead of `card_before` when `CARD_COPIES` are present).
    InlineBatch,
    /// Record into a direct list with an enhanced global barrier and submit on
    /// `GRAPHICS` ahead of `card_before` and `lists` (synchronous graphics-only
    /// submissions so `timing()` `firsts` slices stay intact).
    InlineBeforeSends,
    /// Send to the dedicated copy queue (`Host::copy_send`), with
    /// `behind_copies` inserting a cross-queue fence wait before `lists`.
    CopyQueue,
}

/// Decides how buffer uploads are routed for a submission.
///
/// Once the compute queue has been used (`compute_ever_used`), every queue
/// (both `GRAPHICS` and `COMPUTE`) routes buffer uploads to the dedicated copy
/// queue so there is one writer per destination buffer and async compute is
/// never serialised behind graphics `sends_at`.
fn route_buffer_copies(
    copy_queue_forced: bool,
    queue: usize,
    late: bool,
    compute_ever_used: bool,
) -> BufferCopyRoute {
    if copy_queue_forced || compute_ever_used || queue != crate::queues::GRAPHICS {
        BufferCopyRoute::CopyQueue
    } else if late {
        BufferCopyRoute::InlineBatch
    } else {
        BufferCopyRoute::InlineBeforeSends
    }
}

/// Where `Host::object_send`'s closed command list is submitted after being
/// recorded at submission start (before `layouts_submitted` updates layouts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjectSendRoute {
    /// Submit immediately at submission start (legacy pre-PR-#44 behaviour,
    /// restored by `LARP_HEAP_COPY_QUEUE=1`).
    Immediate,
    /// Prepend directly to `lists` in the submission's `ExecuteCommandLists`.
    BatchIntoLists,
    /// Submit on `GRAPHICS` right before `sends_signal` (after CPU submission
    /// preparation), eliminating the GPU idle gap while preserving `sends_at`
    /// ordering for compute and `firsts` slices for synchronous `timing()`.
    SubmitBeforeSends,
}

/// Decides how `Host::object_send`'s closed command list is submitted.
fn route_object_send(
    copy_queue_forced: bool,
    queue: usize,
    late: bool,
    compute_ever_used: bool,
) -> ObjectSendRoute {
    if copy_queue_forced {
        ObjectSendRoute::Immediate
    } else if queue == crate::queues::GRAPHICS && late && !compute_ever_used {
        ObjectSendRoute::BatchIntoLists
    } else {
        ObjectSendRoute::SubmitBeforeSends
    }
}

/// Inputs governing how inline buffer copies, `card_before` (`CARD_COPIES`),
/// deferred `object_send`, and `behind_copies` are ordered inside
/// [`Host::submit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SubmitSendPlanInput {
    copy_route: BufferCopyRoute,
    object_route: ObjectSendRoute,
    has_inline_copies: bool,
    has_card_copies: bool,
    has_pending_objects: bool,
}

/// Ordered operations executed by [`Host::submit`] around `card_before` and
/// list submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubmitSendStep {
    BehindCopiesGraphics,
    SubmitInlineCopiesAhead,
    CardBefore,
    SubmitPendingObjectsAhead,
    BatchPendingObjectsIntoLists,
    BatchInlineCopiesIntoLists,
    SendsSignal,
    BehindCopiesQueue,
    ExecuteLists,
}

/// Plans the exact execution order around `card_before` and list submission:
/// - Inline buffer copies (`small_send`, `heapfeed::send`) always execute on
///   `GRAPHICS` BEFORE `card_before` whenever `CARD_COPIES` are present (or in
///   `InlineBeforeSends` sync mode), so `CARD_COPIES` never read stale bytes or
///   get overwritten by older inline copies.
/// - `behind_copies(GRAPHICS)` always precedes any ahead graphics list so prior
///   copy-queue writes finish first.
/// - On the graphics-only pipelined hot path without `CARD_COPIES`, inline
///   copies and `object_send` stay batched into `lists`.
fn plan_submit_sends(input: SubmitSendPlanInput) -> Vec<SubmitSendStep> {
    let mut steps = Vec::with_capacity(8);
    let inline_ahead = input.has_inline_copies
        && (input.copy_route == BufferCopyRoute::InlineBeforeSends
            || (input.copy_route == BufferCopyRoute::InlineBatch && input.has_card_copies));
    let inline_batched =
        input.has_inline_copies && input.copy_route == BufferCopyRoute::InlineBatch && !input.has_card_copies;
    let objects_ahead = input.has_pending_objects && input.object_route == ObjectSendRoute::SubmitBeforeSends;
    let objects_batched = input.has_pending_objects && input.object_route == ObjectSendRoute::BatchIntoLists;

    if inline_ahead {
        steps.push(SubmitSendStep::BehindCopiesGraphics);
        steps.push(SubmitSendStep::SubmitInlineCopiesAhead);
    }
    steps.push(SubmitSendStep::CardBefore);
    if objects_ahead {
        steps.push(SubmitSendStep::BehindCopiesGraphics);
        steps.push(SubmitSendStep::SubmitPendingObjectsAhead);
    }
    if objects_batched {
        steps.push(SubmitSendStep::BatchPendingObjectsIntoLists);
    }
    if inline_batched {
        steps.push(SubmitSendStep::BatchInlineCopiesIntoLists);
    }
    steps.push(SubmitSendStep::SendsSignal);
    steps.push(SubmitSendStep::BehindCopiesQueue);
    steps.push(SubmitSendStep::ExecuteLists);
    steps
}

/// Whether a [`Host::copy_send`] batch writes destinations that prior
/// graphics-inline buffer copies may have touched (fed heap, buffer objects,
/// taken buffers), requiring `copy_queue` to wait once on `fences[GRAPHICS]` at
/// `inline_copy_at` on the transition from graphics-only inline mode to
/// copy-queue mode.
fn copy_send_needs_inline_wait(
    classes: impl IntoIterator<Item = CopyClass>,
    inline_copy_at: u64,
    copy_waited_inline: u64,
) -> Option<u64> {
    if inline_copy_at > copy_waited_inline && classes.into_iter().any(|c| !matches!(c, CopyClass::Pieces)) {
        Some(inline_copy_at)
    } else {
        None
    }
}

/// Prepends `prefix` command lists to the front of `lists` and shifts every
/// split offset in `ends` and `firsts` by `prefix.len()`.
fn prepend_lists<T>(prefix: Vec<T>, lists: &mut Vec<T>, ends: &mut [usize], firsts: &mut [usize]) {
    let shift = prefix.len();
    if shift == 0 {
        return;
    }
    lists.splice(0..0, prefix);
    for end in ends.iter_mut() {
        *end += shift;
    }
    for first in firsts.iter_mut() {
        *first += shift;
    }
}

/// A closed `Host::object_send` command list waiting to be batched into `lists`
/// or submitted right before `sends_signal`.
struct PendingObjectSend {
    cmd: ID3D12CommandList,
    raw: usize,
    texture_keys: Vec<usize>,
}

/// The report's line of the copy queue, per frame: copies and
/// megabytes by [`CopyClass`], lists and fence signals, and the host
/// submissions put behind it ([`Host::behind_copies`]) with those it had
/// not reached. Said only when there is something to say.
pub(crate) fn copy_line(frames: f64) {
    let c: [u64; 2 * COPY_CLASSES + 2] = std::array::from_fn(|i| COPY_COUNTS[i].swap(0, Ordering::Relaxed));
    let waits = COPY_WAITS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    if c.iter().all(|&v| v == 0) && waits == [0, 0] {
        return;
    }
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let class = |k: CopyClass| (n(c[2 * k as usize]), mb(c[2 * k as usize + 1]));
    let [h, o, t, w] = [CopyClass::Heap, CopyClass::Object, CopyClass::Taken, CopyClass::Pieces].map(class);
    tracing::debug!(
        "the copy queue per frame: copies sent (MB) of the fed graphics heap {:.1} ({:.2}), of buffer objects {:.1} \
         ({:.2}), of taken buffers {:.1} ({:.2}), of pieces {:.1} ({:.2}); {:.1} lists, {:.1} fence \
         signals; host submissions put behind it {:.1}, of them {:.1} it had not reached",
        h.0,
        h.1,
        o.0,
        o.1,
        t.0,
        t.1,
        w.0,
        w.1,
        n(c[COPY_LIST_COUNT]),
        n(c[COPY_SIGNAL_COUNT]),
        n(waits[0]),
        n(waits[1]),
    );
}

/// A retired object, dropped on whatever thread finishes the submission.
struct Retired(#[allow(dead_code)] Box<dyn std::any::Any>);
// SAFETY: what is retired is D3D12 objects (free-threaded) and the
// reference-counted wrappers holding them, dropped once.
unsafe impl Send for Retired {}

/// Milliseconds since the first call.
pub(crate) fn now_ms() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// [`now_ms`] as it was last moved ([`tick`]): at every submission, at
/// every frame begun and every 100 ms by the thread that watches for stalls
/// (`crate::stall`). 0: not moved yet. A host object is noted as used at
/// every bind that names it (a run's profile: the clock was 4% of the
/// recording threads' samples), for an idle time of seconds.
static COARSE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Moves [`COARSE_MS`] to the clock (never back, whichever thread moves it
/// last).
pub(crate) fn tick() {
    COARSE_MS.fetch_max(now_ms(), Ordering::Relaxed);
}

/// This moment, for telling later how long ago it was ([`long_ago`]): the
/// frames begun so far (high half, `crate::frame::current`) and tenths of a
/// second since the start, by [`COARSE_MS`] (the clock itself until that is
/// first moved). Host copies of title memory and host textures note when
/// they were last used with it.
pub(crate) fn moment() -> u64 {
    let ms = match COARSE_MS.load(Ordering::Relaxed) {
        0 => now_ms(),
        ms => ms,
    };
    (crate::frame::current() << 32) | ((ms / 100) & 0xffff_ffff)
}

/// A number no earlier call gave, never 0: what a container of the bind
/// path's takes each time it is emptied (a host list's [`HostList::id`] at
/// its reset), so that a note of the number says "this container, with
/// nothing emptied since", whichever list or state is pooled and used again.
pub(crate) fn fresh_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Notes in `used` that it was used at this [`moment`]: stored only where
/// that changes, so that threads binding the same object within a tenth of
/// a second read its line and leave it shared.
pub(crate) fn note_used(used: &std::sync::atomic::AtomicU64) {
    let now = moment();
    if used.load(Ordering::Relaxed) != now {
        used.store(now, Ordering::Relaxed);
    }
}

/// Whether `moment` lies at least `ms` milliseconds and `frames` frames
/// back. Both: at seconds per frame, what every frame uses is not touched
/// for seconds, and at many frames per second not for many frames. (A title
/// that never waits for frames has no frame count: nothing is then idle.)
pub(crate) fn long_ago(moment: u64, ms: u64, frames: u64) -> bool {
    let now = self::moment();
    let tenths = (now & 0xffff_ffff).saturating_sub(moment & 0xffff_ffff);
    (now >> 32).saturating_sub(moment >> 32) >= frames && tenths * 100 >= ms
}

/// Available physical RAM on the host in bytes, from `GlobalMemoryStatusEx`.
pub(crate) fn available_physical_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some(m.ullAvailPhys)
}

/// Effective idle timeout (in milliseconds) for system-RAM caches (loose
/// shadows), scaled down
/// when free physical RAM is low. Never returns less than 2,000 ms.
pub(crate) fn ram_idle_ms(avail_phys: Option<u64>) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    const NORMAL_MS: u64 = 10_000;
    const MODERATE_MS: u64 = 5_000;
    const HIGH_MS: u64 = 2_000;
    let Some(avail) = avail_phys else {
        return NORMAL_MS;
    };
    if avail < 2 * GIB {
        HIGH_MS
    } else if avail < 4 * GIB {
        MODERATE_MS
    } else {
        NORMAL_MS
    }
}

/// How many references are held on a host object (its COM count): ours
/// all, since the host's views and commands hold none. A buffer or texture
/// with one is held by its owner alone: no descriptor slot keeps it
/// (`HostHeap::kept`) and no list (`HostList::keep`).
pub(crate) fn references(object: &impl Interface) -> u32 {
    type Method = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
    let raw = object.as_raw();
    // SAFETY: a live COM object, whose first three methods are those of
    // `IUnknown` (query, add a reference, release one); the pair leaves the
    // count as it was, and the release returns it. The first is not called.
    unsafe {
        let methods = *raw.cast::<*const [Method; 3]>();
        ((*methods)[1])(raw);
        ((*methods)[2])(raw)
    }
}

/// Once a second, before a submission starts: lets go of what nothing
/// names any more (copies of windows of title memory).
fn sweep() {
    tick();
    // Staged views, every few frames (`crate::descriptor::stage`).
    crate::descriptor::stage::sweep();
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last + 1000
        || LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    crate::pipeline::save_lists_soon();
    crate::shadow::let_go_idle();
}

/// The number of the last submission finished (waited for, or landed).
pub(crate) fn finished() -> u64 {
    FINISHED.load(Ordering::Acquire)
}

/// The number of the last submission started.
pub(crate) fn started() -> u64 {
    STARTED.load(Ordering::Acquire)
}

#[cfg(test)]
pub(crate) static SUBMISSION_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) struct AsyncLifetimeTestGuard {
    prev: u8,
    expect_empty: bool,
}

#[cfg(test)]
impl Drop for AsyncLifetimeTestGuard {
    fn drop(&mut self) {
        if self.expect_empty && !std::thread::panicking() {
            let state = LIFETIME.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                state.open.is_empty() && state.bound_to_sub.is_empty(),
                "async lifetime test leaked open sequence numbers: open={:?}, bound={:?}",
                state.open,
                state.bound_to_sub
            );
        }
        TEST_ASYNC_LIFETIME.store(self.prev, Ordering::Release);
    }
}

#[cfg(test)]
pub(crate) fn test_enable_async_lifetime() -> AsyncLifetimeTestGuard {
    let mut state = LIFETIME.lock().unwrap_or_else(|e| e.into_inner());
    assert!(
        state.open.is_empty() && state.bound_to_sub.is_empty(),
        "previous test left open async lifetime entries: open={:?}, bound={:?}",
        state.open,
        state.bound_to_sub
    );
    let started = STARTED.load(Ordering::Acquire);
    let finished = FINISHED.load(Ordering::Acquire);
    assert_eq!(
        started, finished,
        "test_enable_async_lifetime requires idle submissions (started={started}, finished={finished})"
    );
    state.issued = state.issued.max(started);
    state.last_finished_sub = finished;
    LIFETIME_ISSUED.store(state.issued, Ordering::Release);
    LIFETIME_FINISHED.store(state.issued, Ordering::Release);
    drop(state);
    let prev = TEST_ASYNC_LIFETIME.swap(2, Ordering::AcqRel);
    AsyncLifetimeTestGuard { prev, expect_empty: true }
}

#[cfg(test)]
pub(crate) fn test_force_default_lifetime() -> AsyncLifetimeTestGuard {
    let prev = TEST_ASYNC_LIFETIME.swap(1, Ordering::AcqRel);
    AsyncLifetimeTestGuard { prev, expect_empty: false }
}

#[cfg(test)]
pub(crate) fn lifetime_open_count() -> usize {
    LIFETIME.lock().unwrap_or_else(|e| e.into_inner()).open.len()
}

#[cfg(test)]
pub(crate) fn test_advance_idle_submission() -> u64 {
    let n = start_submission();
    finish_submission(n);
    bury_finished();
    n
}

#[cfg(test)]
pub(crate) fn test_start_submission() -> u64 {
    start_submission()
}

#[cfg(test)]
pub(crate) fn test_finish_submission(n: u64) {
    finish_submission(n);
    bury_finished();
}

/// `LARP_NOTE_BUFFERS=1`: whether host objects of 1 MiB or more are
/// logged as they are made and as they go ([`note_buffer`], [`note_texture`]).
fn notes_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_NOTE_BUFFERS").is_some_and(|v| v == "1"))
}

/// `LARP_NOTE_BUFFERS=1`: a log line for each host buffer of 1 MiB or
/// more as it is made (what it is for, its size, its address on the card),
/// and one as the host destroys it ([`Gone`]), to name the objects whose
/// memory a fault report's address lay in: the report lists every range
/// that ever held the address, with the times it was bound and unbound.
pub(crate) fn note_buffer(what: &'static str, buffer: &ID3D12Resource, size: u64) {
    if size < (1 << 20) || !notes_on() {
        return;
    }
    // SAFETY: a plain query of a buffer.
    let at = unsafe { buffer.GetGPUVirtualAddress() };
    tracing::debug!(what, size, at = format_args!("{at:#x}"), "noted host objects: a buffer made");
    Gone::attach(buffer, what, format!("size={size} at={at:#x}"));
}

/// `LARP_NOTE_BUFFERS=1`: as [`note_buffer`], for a host texture of 1 MiB
/// or more (by the host's allocation size). D3D12 gives a texture no address
/// on the card: the fault report names its range by the image's size, levels
/// and format, so its line gives those.
pub(crate) fn note_texture(what: &'static str, texture: &ID3D12Resource) {
    if !notes_on() {
        return;
    }
    let Some(host) = host() else { return };
    // SAFETY: plain queries of a live texture and the device.
    let (desc, size) = unsafe {
        let desc = texture.GetDesc();
        (desc, host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes)
    };
    if size < (1 << 20) {
        return;
    }
    let shape = format!(
        "size={size} {}x{}x{} levels={} format={} flags={:#x}",
        desc.Width, desc.Height, desc.DepthOrArraySize, desc.MipLevels, desc.Format.0, desc.Flags.0
    );
    tracing::debug!(what, "noted host objects: a texture made, {shape}");
    Gone::attach(texture, what, shape);
}

/// What a noted host object was, logged when the host destroys the object:
/// kept as private data of the object, which the host releases when it
/// destroys it, after it gave back the object's memory (vkd3d-proton
/// `d3d12_resource_destroy`, as D3D12 does). A minimal COM object: its first
/// field is the table of `IUnknown`'s three methods.
#[repr(C)]
struct Gone {
    methods: &'static GoneMethods,
    refs: AtomicU32,
    what: &'static str,
    shape: String,
    /// The object, as [`LET_GO`] has it.
    #[cfg(feature = "diagnostics")]
    object: usize,
}

#[repr(C)]
struct GoneMethods {
    query: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows::core::GUID, *mut *mut std::ffi::c_void) -> windows::core::HRESULT,
    add_ref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
}

/// The key of [`Gone`] in an object's private data.
const GONE_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f14);

static GONE_METHODS: GoneMethods = GoneMethods { query: Gone::query, add_ref: Gone::add_ref, release: Gone::release };

impl Gone {
    /// Gives `object` a [`Gone`] that logs `what` and `shape` when the host
    /// destroys it.
    fn attach(object: &ID3D12Resource, what: &'static str, shape: String) {
        Gone::attach_as(object, &GONE_KEY, what, shape);
    }

    /// [`Gone::attach`] under `key`: an object has one `Gone` for each key.
    fn attach_as(object: &ID3D12Resource, key: &windows::core::GUID, what: &'static str, shape: String) {
        let gone = Box::into_raw(Box::new(Gone {
            methods: &GONE_METHODS,
            refs: AtomicU32::new(1),
            what,
            shape,
            #[cfg(feature = "diagnostics")]
            object: object.as_raw() as usize,
        }));
        // SAFETY: a COM object of ours, its first field its method table;
        // the `IUnknown` made here owns the reference it was made with.
        let unknown = unsafe { windows::core::IUnknown::from_raw(gone.cast()) };
        // SAFETY: a plain call on a live object; the host takes a reference
        // of its own.
        if let Err(e) = unsafe { object.SetPrivateDataInterface(key, &unknown) } {
            tracing::warn!(error = %e, what, "noted host objects: one takes no private data; its end is not said");
        }
    }

    unsafe extern "system" fn query(
        this: *mut std::ffi::c_void,
        iid: *const windows::core::GUID,
        out: *mut *mut std::ffi::c_void,
    ) -> windows::core::HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller passes an interface id and a place for the answer.
        unsafe {
            if !iid.is_null() && *iid == windows::core::IUnknown::IID {
                Gone::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut std::ffi::c_void) -> u32 {
        // SAFETY: a live `Gone`.
        unsafe { &*this.cast::<Gone>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut std::ffi::c_void) -> u32 {
        // SAFETY: a live `Gone`.
        let left = unsafe { &*this.cast::<Gone>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `attach`.
            let gone = unsafe { Box::from_raw(this.cast::<Gone>()) };
            #[cfg(feature = "diagnostics")]
            if gone.what == crate::shows::WHAT {
                crate::shows::gone(gone.object, &gone.shape);
                return left;
            }
            tracing::debug!(what = gone.what, "noted host objects: one gone, {}", gone.shape);
            #[cfg(feature = "diagnostics")]
            if gone.what == LET_GO_WHAT {
                let mut let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(map) = let_go.as_mut() {
                    map.remove(&gone.object);
                    LET_GO_N.store(map.len(), Ordering::Relaxed);
                }
            }
        }
        left
    }
}

/// The key of `crate::shows`'s [`Gone`] in an object's private data.
#[cfg(feature = "diagnostics")]
const SHOWN_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f16);

/// Diagnostics (`crate::shows`): `object`, written into a descriptor for
/// the first time, tells that record its end, with `shape`.
#[cfg(feature = "diagnostics")]
pub(crate) fn watch_shown(object: &ID3D12Resource, shape: String) {
    Gone::attach_as(object, &SHOWN_KEY, crate::shows::WHAT, shape);
}

/// Diagnostics: the host textures a freed slot's host slot showed when it
/// was made null with the slot still held back from the title's pool
/// (`crate::descriptor::host`, `HostHeap::make_from`; `crate::slotfree`),
/// by the object's address with what was said of it, from that null until
/// the host destroys the texture ([`Gone`] under [`LET_GO_KEY`]). A card
/// fault's dump has named destroyed textures of the sizes such nulls let
/// go, read by a program half a minute after: the lines say whether the
/// null is what ends the texture (who else holds it then), when the host
/// destroys it, and whether a slot is made of it again in between
/// ([`shown_after_let_go`]); named objects carry the null in their name,
/// so a dump says whether its texture is one of these.
#[cfg(feature = "diagnostics")]
static LET_GO: Mutex<Option<FastMap<usize, String>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
static LET_GO_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
const LET_GO_WHAT: &str = "a texture let go at a held slot's null";
/// The key of [`LET_GO`]'s [`Gone`] in a texture's private data.
#[cfg(feature = "diagnostics")]
const LET_GO_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f15);

/// Diagnostics ([`LET_GO`]): the host slot `slot` of the title slot at
/// `handle` is made null while the title's pool has not the slot back, and
/// lets go of `texture`, which it showed (the caller holds `texture` by a
/// reference of its own beside the slot's). `others`: the other slots of
/// the heap that keep the texture, how many and the first of them; asked
/// only when something beside the slot holds it, and at most
/// [`LET_GO_LOOKS`] times a frame (it walks the heap's slots).
#[cfg(feature = "diagnostics")]
pub(crate) fn let_go_at_null(texture: &ID3D12Resource, slot: u32, handle: u64, showed: &str, others: impl FnOnce() -> (usize, Vec<u32>)) {
    /// The walks of the heap a frame, and the lines since the start.
    const LET_GO_LOOKS: u64 = 8;
    const LET_GO_SAID: u64 = 4000;
    static LOOKS: Mutex<(u64, u64)> = Mutex::new((u64::MAX, 0));
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let raw = texture.as_raw() as usize;
    let frame = crate::frame::current();
    // (The slot's reference and the caller's.)
    let beside = references(texture).saturating_sub(2);
    // SAFETY: a plain query of a live texture.
    let d = unsafe { texture.GetDesc() };
    let shape = format!(
        "{}x{}x{} levels={} format={} flags={:#x}",
        d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0, d.Flags.0
    );
    let slots = if beside == 0 {
        "none looked for".to_string()
    } else {
        let look = {
            let mut looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
            if looks.0 != frame {
                *looks = (frame, 0);
            }
            looks.1 += 1;
            looks.1 <= LET_GO_LOOKS
        };
        if look {
            let (n, first) = others();
            format!("{n} {first:?}")
        } else {
            "not looked for (the frame's walks are spent)".to_string()
        }
    };
    let said = format!(
        "slot {slot} at {handle:#x}, frame {frame}, {shape}, object {raw:#x}; it showed {showed}; references beside the slot's {beside} (other slots of the heap, lists, staged views, the texture's owner); other slots that keep it: {slots}"
    );
    let first = {
        let mut let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
        let map = let_go.get_or_insert_with(Default::default);
        let first = map.insert(raw, said.clone()).is_none();
        LET_GO_N.store(map.len(), Ordering::Relaxed);
        first
    };
    if SAID.fetch_add(1, Ordering::Relaxed) < LET_GO_SAID {
        tracing::trace!("freed view slots: a held slot's null lets go of a host texture{}: {said}", if first { "" } else { " (let go by another such null before)" });
    }
    if first {
        name(texture, || format!("let go at null: slot {slot} frame {frame} {shape}"));
        Gone::attach_as(texture, &LET_GO_KEY, LET_GO_WHAT, said);
    }
}

/// Diagnostics ([`LET_GO`]): host slot `slot` is made of `texture`; said
/// if a held slot's null let go of that texture and the host has not
/// destroyed it since.
#[cfg(feature = "diagnostics")]
pub(crate) fn shown_after_let_go(texture: &ID3D12Resource, slot: u32, by: &str) {
    if LET_GO_N.load(Ordering::Relaxed) == 0 {
        return;
    }
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(said) = let_go.as_ref().and_then(|map| map.get(&(texture.as_raw() as usize)))
        && SAID.fetch_add(1, Ordering::Relaxed) < 400
    {
        tracing::debug!(
            "freed view slots: slot {slot} is made ({by}) of a host texture a held slot's null let go of (frame {}): {said}",
            crate::frame::current()
        );
    }
}

/// Drops `object` once every submission running (or queued, when async submit
/// is enabled) now has finished: at once if none is.
pub(crate) fn retire<T: 'static>(object: T) {
    let (stamp, done) = submissions();
    if stamp <= done {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    let mut drop_now = None;
    {
        let mut retired = crate::descriptor::lockrank::lock(
            &RETIRED,
            crate::descriptor::lockrank::RETIRED,
            "RETIRED",
        );
        if stamp <= lifetime_finished() {
            drop_now = Some(object);
        } else {
            retired.push((stamp, Retired(Box::new(object))));
        }
    }
    drop(drop_now);
}

/// Drops what waited for submissions up to the current finished watermark.
fn bury_finished() {
    bury(lifetime_finished());
}

/// Drops what waited for submissions up to `finished`.
fn bury(finished: u64) {
    let done: Vec<(u64, Retired)> = {
        let mut retired = crate::descriptor::lockrank::lock(
            &RETIRED,
            crate::descriptor::lockrank::RETIRED,
            "RETIRED",
        );
        if retired.is_empty() {
            return;
        }
        let cut = finished.max(lifetime_finished());
        let (done, keep) = std::mem::take(&mut *retired)
            .into_iter()
            .partition(|(at, _)| *at <= cut);
        *retired = keep;
        done
    };
    drop(done);
}

/// Objects [`retire`] dropped at once (no submission was running) and
/// kept until a running submission finished, since the start.
static RETIREMENTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// What the layer did to the host's objects lately, newest last (sweeps
/// that let host copies go, pipeline creations and trims): said
/// once when the host device is removed ([`log_removal_context`]), with
/// what the submitting thread and the pipeline workers were doing at that
/// moment. A device the driver removes "internally" names no command, and
/// the pass that happens to notice first names only the view it was at:
/// the three such losses, in three runs, each came within 5 ms of a
/// pipeline creation that no line of the log tied to them.
static TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> = Mutex::new(std::collections::VecDeque::new());
/// The entries kept.
const TRAIL_MOST: usize = 96;

/// Microseconds since the first call.
pub(crate) fn now_us() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

/// The calling thread, as the log's other lines name threads.
pub(crate) fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
}

/// Notes something done to the host's objects ([`TRAIL`]).
pub(crate) fn trail(what: impl FnOnce() -> String) {
    let entry = (now_us(), thread_id(), what());
    let mut trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    if trail.len() >= TRAIL_MOST {
        trail.pop_front();
    }
    trail.push_back(entry);
}

/// What the submitting thread is doing (0 nothing: between submissions,
/// 1 preparing one, 2 waiting for the card to run it, 3 copying back what
/// it wrote), the lists of that submission, and since when ([`now_us`]).
static SUBMITTING: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn submitting(phase: u64, lists: usize) {
    SUBMITTING[1].store(lists as u64, Ordering::Relaxed);
    SUBMITTING[2].store(now_us(), Ordering::Relaxed);
    SUBMITTING[0].store(phase, Ordering::Relaxed);
}

/// What the submitting thread is doing now and for how long (the stall
/// observer's report, `crate::stall::say`).
pub(crate) fn submitting_now() -> String {
    let phase = match SUBMITTING[0].load(Ordering::Relaxed) {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    format!(
        "the submitting thread is {phase} (of {} lists) for {:.1} ms",
        SUBMITTING[1].load(Ordering::Relaxed),
        now_us().saturating_sub(SUBMITTING[2].load(Ordering::Relaxed)) as f64 / 1000.0
    )
}

/// What was going on when the host device went: whether a submission was
/// on the card, the pipeline creations running,
/// and the trail.
pub(crate) fn removal_context() -> String {
    use std::fmt::Write;
    let now = now_us();
    let ms = |at: u64| now.saturating_sub(at) as f64 / 1000.0;
    let phase = SUBMITTING[0].load(Ordering::Relaxed);
    // Submissions sent ahead ([`late`]) run on the card whatever the
    // submitting thread is doing.
    let open = started().saturating_sub(FINISHED.load(Ordering::Relaxed));
    let card = match (phase, open) {
        (2, _) => String::new(),
        (_, 0) => " (nothing of ours was running on the card)".to_owned(),
        (_, n) => format!(" ({n} submissions started and not finished)"),
    };
    let phase = match phase {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    let mut text = format!(
        "the submitting thread was {phase}{card}, of {} lists, for {:.1} ms; {}; objects let go at once {} and after a running submission {}; submissions started {} finished {}",
        SUBMITTING[1].load(Ordering::Relaxed),
        ms(SUBMITTING[2].load(Ordering::Relaxed)),
        crate::pipeline::removal_note(),
        RETIREMENTS[0].load(Ordering::Relaxed),
        RETIREMENTS[1].load(Ordering::Relaxed),
        started(),
        FINISHED.load(Ordering::Relaxed),
    );
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = write!(text, "; the last {} things done, newest last:", trail.len());
    for (at, thread, what) in trail.iter() {
        let _ = write!(text, "\n  {:.1} ms before, thread {thread}: {what}", ms(*at));
    }
    text
}

/// Says [`removal_context`] in the log, once: called by whoever finds the
/// host device removed. Then the flights still in the line, with their
/// lists' pipelines (those the relay took out of it to land are said
/// where it finds the removal, [`Host::relay_land`]); not waited for if
/// another thread holds the line.
pub(crate) fn log_removal_context() {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SAID.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::error!("device removal: {}", removal_context());
    let line = match LINE.try_lock() {
        Ok(line) => line,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            tracing::error!("device removal: the line of flights sent ahead was held by another thread; its flights are not said");
            return;
        }
    };
    let flights = flights_of(&line);
    if !flights.is_empty() {
        say_flights(&flights, "in the line at the removal", 0, true);
    }
}

/// Time spent in submissions since the last frame-rate line, in
/// microseconds: preparing them on the CPU (title memory copies, texture
/// detiling), then waiting for the GPU.
static SUBMISSION_US: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// The microseconds submissions waited for the GPU as they stand, not
/// taken (the performance overlay's look at each frame; the frame line
/// takes them to 0).
pub(crate) fn card_wait_us_now() -> u64 {
    SUBMISSION_US[1].load(Ordering::Relaxed)
}

/// After submissions: shader-written ranges compared and copied back into
/// title memory (microseconds, bytes that differed), since the last
/// frame-rate line.
static COPY_BACK: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// The card's clock, for the frame line of every run, in microseconds since
/// the last one: how long the card had nothing of ours queued on either
/// host queue; how much of that while the thread that holds the submission
/// lock was working (the card idle behind us: preparing and copying back
/// are done with the card standing); how long that thread stood waiting for
/// the card; how long both host queues had something of ours to run with
/// neither standing at a wait for the other (the card could run both); and
/// per queue how long it stood at a wait for the other ([`card_clock_held`]).
///
/// Every send of lists to a queue is followed by a signal on a fence of the
/// clock's own for that queue ([`Host::card_sent`]). A thread of the clock
/// per queue waits for the newest signal on it and notes the moment the
/// card reached it with nothing newer sent; the next send to that queue
/// ends that queue's idle stretch.
static CARD_CLOCK_US: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Of the thread that holds the submission lock: the microseconds it has
/// worked so far (preparing, copying back; not its waits for the card), and
/// since when it works now ([`now_us`] plus one; 0: it does not).
static WORKING: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The thread that holds the submission lock starts (`on`) or stops
/// working; whether it worked until now.
fn working(on: bool) -> bool {
    let now = now_us() + 1;
    let since = WORKING[1].swap(if on { now } else { 0 }, Ordering::Relaxed);
    if since != 0 {
        WORKING[0].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    }
    since != 0
}

/// [`WORKING`] as of now: microseconds worked so far.
fn worked() -> u64 {
    let since = WORKING[1].load(Ordering::Relaxed);
    let now = if since != 0 { (now_us() + 1).saturating_sub(since) } else { 0 };
    WORKING[0].load(Ordering::Relaxed) + now
}

/// The thread that holds the submission lock stood waiting for the card
/// from `since` until now ([`CARD_CLOCK_US`]).
fn stood(since: std::time::Instant) {
    CARD_CLOCK_US[2].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// What [`CARD_CLOCK_US`] is measured with.
struct CardClock {
    /// A fence per host queue.
    fences: [ID3D12Fence; 2],
    /// The host's own fence per host queue ([`Host::fences`]), which a
    /// queue's wait for the other names.
    host: [ID3D12Fence; 2],
    state: Mutex<ClockState>,
    /// Per queue: a signal was sent.
    sent: [std::sync::Condvar; 2],
    /// Per queue: a wait for the other queue was put on it.
    waits: [std::sync::Condvar; 2],
}

/// [`CardClock`]'s state.
struct ClockState {
    /// Signals sent so far on each queue's fence.
    sent: [u64; 2],
    /// Per queue, since when the card has reached its last signal (`None`
    /// while something sent to it is not run).
    idle: [Option<std::time::Instant>; 2],
    /// While both are idle: since when, and what [`worked`] said then.
    none: Option<(std::time::Instant, u64)>,
    /// Per queue, the waits for the other queue put on it and not yet
    /// watched, oldest first: the signals sent on its fence before the
    /// wait, and the value of the other queue's host fence it waits for.
    waits: [std::collections::VecDeque<(u64, u64)>; 2],
    /// Per queue, while it stands at a wait for the other queue (what was
    /// sent to it before the wait has run, the other has not reached the
    /// wait's value): since when.
    held: [Option<std::time::Instant>; 2],
    /// While both have something sent and not run and neither stands at a
    /// wait for the other: since when.
    both: Option<std::time::Instant>,
}

/// After a change of a queue's idle or held time: starts or ends the
/// stretch in which both queues run something ([`ClockState::both`]).
fn clock_both(state: &mut ClockState) {
    let on = (0..2).all(|q| state.idle[q].is_none() && state.held[q].is_none());
    if on {
        state.both.get_or_insert_with(std::time::Instant::now);
    } else if let Some(since) = state.both.take() {
        CARD_CLOCK_US[3].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// The clock's second thread for host queue `queue`: for each wait for the
/// other queue put on it, in order, notes from when the queue stands at
/// the wait (what was sent before it has run) until the other queue has
/// reached the wait's value.
fn card_clock_held(clock: &'static CardClock, queue: usize) {
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let reached = |fence: &ID3D12Fence, value: u64| {
        // SAFETY: a plain query; the fence and this thread's event.
        unsafe {
            if fence.GetCompletedValue() < value && fence.SetEventOnCompletion(value, event).is_ok() {
                WaitForSingleObject(event, INFINITE);
            }
        }
    };
    let other = crate::queues::other(queue);
    loop {
        let (before, value) = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            loop {
                if let Some(wait) = state.waits[queue].pop_front() {
                    break wait;
                }
                state = clock.waits[queue].wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        reached(&clock.fences[queue], before);
        // SAFETY: a plain query.
        if unsafe { clock.host[other].GetCompletedValue() } >= value {
            continue;
        }
        {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            state.held[queue] = Some(std::time::Instant::now());
            clock_both(&mut state);
        }
        reached(&clock.host[other], value);
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(since) = state.held[queue].take() {
            CARD_CLOCK_US[4 + queue].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        clock_both(&mut state);
    }
}

// SAFETY: fences (free-threaded) behind a lock.
unsafe impl Send for CardClock {}
// SAFETY: as above.
unsafe impl Sync for CardClock {}

/// The clock's thread for host queue `queue`: waits for the newest signal
/// sent to it and notes when the card got there with nothing newer behind
/// it.
fn card_clock_watch(clock: &'static CardClock, queue: usize) {
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let other = crate::queues::other(queue);
    let mut seen = 0;
    loop {
        let target = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            while state.sent[queue] == seen {
                state = clock.sent[queue].wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.sent[queue]
        };
        // SAFETY: the clock's fence and this thread's event.
        unsafe {
            if clock.fences[queue].SetEventOnCompletion(target, event).is_ok() {
                WaitForSingleObject(event, INFINITE);
            }
        }
        seen = target;
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.sent[queue] == target && state.idle[queue].is_none() {
            let now = std::time::Instant::now();
            state.idle[queue] = Some(now);
            clock_both(&mut state);
            if state.idle[other].is_some() {
                state.none = Some((now, worked()));
            }
        }
    }
}

/// Presents sent ahead ([`late`]), since the last frame-rate line: how many
/// earlier ones the card had not finished at each, how long the swap
/// chain's `Present` took, and how long after that call the present's own
/// flight landed (the card had copied the frame to the back buffer). For
/// the question of how far the title's frames run ahead of the picture.
#[derive(Default)]
struct PresentsAhead {
    /// Presents in the air by the submission they flew as, and when their
    /// `Present` returned.
    flying: std::collections::VecDeque<(u64, std::time::Instant)>,
    presents: u64,
    /// Earlier presents in the air at a present: summed, the most.
    air: (u64, u64),
    /// `Present` calls, microseconds: summed, the longest.
    call: (u64, u64),
    /// From `Present` returning to the flight landing, microseconds:
    /// landings, summed, the longest.
    land: (u64, u64, u64),
}

static PRESENTS_AHEAD: Mutex<Option<PresentsAhead>> = Mutex::new(None);

fn presents_ahead() -> std::sync::MutexGuard<'static, Option<PresentsAhead>> {
    PRESENTS_AHEAD.lock().unwrap_or_else(|e| e.into_inner())
}

/// A present sent ahead as submission `flown`, with `air` earlier ones not
/// finished, whose `Present` took `call`.
fn present_ahead(flown: u64, air: u64, call: std::time::Duration) {
    let mut p = presents_ahead();
    let p = p.get_or_insert_with(PresentsAhead::default);
    let us = call.as_micros() as u64;
    p.presents += 1;
    p.air = (p.air.0 + air, p.air.1.max(air));
    p.call = (p.call.0 + us, p.call.1.max(us));
    p.flying.push_back((flown, std::time::Instant::now()));
}

/// Submissions up to `last` have landed: the presents among them.
fn presents_landed(last: u64) {
    let mut p = presents_ahead();
    let Some(p) = p.as_mut() else { return };
    while let Some(&(flown, since)) = p.flying.front() {
        if flown > last {
            break;
        }
        p.flying.pop_front();
        let us = since.elapsed().as_micros() as u64;
        p.land = (p.land.0 + 1, p.land.1 + us, p.land.2.max(us));
    }
}

/// For the frame-rate line: [`PresentsAhead`].
fn presents_ahead_line() {
    let mut p = presents_ahead();
    let Some(p) = p.as_mut() else { return };
    if p.presents == 0 {
        return;
    }
    let n = p.presents as f64;
    tracing::debug!(
        "presents sent ahead: {} since the last line; earlier presents the card had not finished at each: {:.2} on \
         average, {} at most; the swap chain's Present call {:.2} ms on average, {:.1} ms the longest; from that call \
         to the present's flight landing {:.1} ms on average, {:.1} ms the longest ({} landed)",
        p.presents,
        p.air.0 as f64 / n,
        p.air.1,
        p.call.0 as f64 / n / 1000.0,
        p.call.1 as f64 / 1000.0,
        if p.land.0 == 0 { 0.0 } else { p.land.1 as f64 / p.land.0 as f64 / 1000.0 },
        p.land.2 as f64 / 1000.0,
        p.land.0,
    );
    (p.presents, p.air, p.call, p.land) = (0, (0, 0), (0, 0), (0, 0, 0));
}

/// For the frame-rate line: [`CARD_CLOCK_US`] per frame, `ms` being the
/// frame's time. Returns the card's busy share by this count, in percent.
fn card_clock_line(frames: f64, ms: f64) -> f64 {
    let [idle, behind, stood, both, graphics, compute] =
        CARD_CLOCK_US.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
    let busy = if ms > 0.0 { (100.0 * (1.0 - idle / ms)).clamp(0.0, 100.0) } else { 0.0 };
    tracing::debug!(
        "the card's clock per frame: nothing of ours queued {idle:.1} ms (the card about {:.0}% busy by this count), \
         {behind:.1} ms of that while the submitting thread was working (the card idle behind us), the rest while the title \
         had not submitted; the submitting thread stood waiting for the card {stood:.1} ms; both host queues had \
         something of ours to run, neither standing at a wait for the other, {both:.1} ms; standing at a wait for \
         the other queue: the graphics queue {graphics:.1} ms, the compute queue {compute:.1} ms",
        busy
    );
    busy
}

/// Of the preparing: title memory copies (microseconds, bytes), since the
/// last frame-rate line.
pub(crate) static PREPARING: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// Host buffers made since the start, as (count, bytes): in the upload heap
/// (staging, list scratch), shared with the processor (host copies of title
/// memory) and the graphics card's own (indirect arguments, twins' copies).
/// For the memory line: against what is alive, they show what was let go.
pub(crate) static MADE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// What of that is alive now, for the memory line (`MADE` counts what was
/// ever made: 42,607 upload buffers, 77.9 GB, in five minutes of one run,
/// and nothing said how many were alive): host lists; the lists' scratch
/// chunks and their bytes; of those, the chunks no list holds (kept for the
/// next list, [`Spare`]) and their bytes; chunks taken from those kept
/// instead of made, since the start; and the lists' other upload buffers
/// (texture data copied from buffers, scratch too big for a chunk) and
/// their bytes.
pub(crate) static ALIVE: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// About host lists, for the memory line: lists made by the host since the
/// start; preludes made (a list's second list, for its prelude or its list
/// behind, made when it first needs one, [`HostList::prelude`]); and, in
/// diagnostics builds, the bytes the process's private memory grew by while
/// lists were being made
/// (what a list costs: host objects with the driver's command memory; 631
/// lists were alive in one run, each with a prelude it may never use).
/// Then the lists alive that were never reset since they were made: the
/// host sides of title lists the title made and has not used (a host list
/// cost 0.68 MB of private memory in one run: 431 MB for the 632 the title
/// makes at its start).
pub(crate) static LISTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The process's private bytes (around the making of lists).
#[cfg(feature = "diagnostics")]
pub(crate) fn private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.PagefileUsage as u64
}

/// The process's private memory that is in the PC's physical memory (the
/// performance panel's RAM row). The private bytes are not that on
/// Windows: they count every page committed, touched or not, and whatever
/// else the system charges to the process's commit. Windows reports the
/// private working set in the longer form of the counters
/// (`PROCESS_MEMORY_COUNTERS_EX2`, Windows 10 22H2 on); a system that
/// fills only the short form leaves the field 0, or refuses the longer
/// one, and the private bytes stand in: an older Windows, and Wine, whose
/// private bytes are the anonymous memory resident or swapped out, so the
/// same thing already.
pub(crate) fn private_resident() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    /// `PROCESS_MEMORY_COUNTERS_EX2`: `cb`, the page faults, six sizes
    /// (the working set's and the quotas'), `PagefileUsage`, its peak and
    /// `PrivateUsage`, `PrivateWorkingSetSize`, `SharedCommitUsage`.
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        _page_faults: u32,
        _before: [usize; 6],
        pagefile: usize,
        _between: [usize; 2],
        private_working_set: usize,
        _shared_commit: u64,
    }
    let mut c = Counters { cb: size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY: our own process; the structure begins as the short form does
    // and `cb` says its whole size, which is what the call may fill.
    let filled = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) } != 0;
    if filled && c.private_working_set != 0 {
        return c.private_working_set as u64;
    }
    // The short form, which every system fills.
    c = Counters { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: as above; the short form is the structure's beginning, up
    // to the peak of `PagefileUsage`.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    c.pagefile as u64
}

/// What the runtime does when the host GPU fails for good: report it like a
/// crash and end the run. The console has no such state, and carrying on
/// draws nothing at seconds per frame.
static ON_FAILURE: OnceLock<fn(&str) -> !> = OnceLock::new();

/// Sets what a host GPU failure does (the runtime's crash report).
pub fn on_failure(report: fn(&str) -> !) {
    let _ = ON_FAILURE.set(report);
}

/// What the runtime prints with the diagnostics report, after the GPU side's
/// lines (`larp-hle`: the storage module's counts, the settings
/// manager's update), in the order they were added.
static ON_REPORT: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Adds to what the runtime prints with each diagnostics report.
pub fn on_report(report: fn()) {
    ON_REPORT.lock().unwrap_or_else(|e| e.into_inner()).push(report);
}

/// What the runtime prints with each report in every build, release too
/// (`larp-hle` gameinput's line).
static ON_EVERY_REPORT: OnceLock<fn()> = OnceLock::new();

/// Sets what the runtime prints with each report, in every build.
pub fn on_every_report(report: fn()) {
    let _ = ON_EVERY_REPORT.set(report);
}

/// What each of the layer's latency-critical frame threads calls first
/// (`larp-hle`'s placement: keeps them off secondary-only masks in split mode,
/// or binds them alongside title threads in `fast-shared`).
static ON_FRAME_THREAD: OnceLock<fn()> = OnceLock::new();

/// What each of the layer's background service threads (`larp-relay`,
/// `larp-land`, `larp-late-wait`, `larp-value-wait`) calls first
/// (`larp-hle`'s placement: binds them to secondary cores when enough
/// secondary cores exist).
static ON_BACKGROUND_FRAME_THREAD: OnceLock<fn()> = OnceLock::new();

/// Sets what each of the layer's latency-critical frame threads calls first.
pub fn on_frame_thread(start: fn()) {
    let _ = ON_FRAME_THREAD.set(start);
}

/// Sets what each of the layer's background service threads calls first.
pub fn on_background_frame_thread(start: fn()) {
    let _ = ON_BACKGROUND_FRAME_THREAD.set(start);
}

fn select_background_hook(background: Option<fn()>, frame: Option<fn()>) -> Option<fn()> {
    background.or(frame)
}

/// Called first by each of the layer's latency-critical frame threads: the
/// shadow refresh workers (`larp-wide-*`), the texture thread (`larp-textures`),
/// the frame pacer (`larp-frame-pacer`), and async submit workers. The layer's
/// other threads (pipeline compiles, writers, watchers, the window) do not call
/// it.
pub(crate) fn frame_thread() {
    if let Some(start) = ON_FRAME_THREAD.get() {
        start();
    }
}

/// Called first by each of the layer's genuinely background service threads:
/// the relay (`larp-relay`), its helper (`larp-late-wait`), the lander
/// (`larp-land`), and the memory value watcher (`larp-value-wait`).
pub(crate) fn background_frame_thread() {
    if let Some(start) = select_background_hook(
        ON_BACKGROUND_FRAME_THREAD.get().copied(),
        ON_FRAME_THREAD.get().copied(),
    ) {
        start();
    }
}

/// Ends the run on a host GPU failure: what failed, the removal reason and
/// the debug layer's first error, if any (`LARP_D3D12_DEBUG=1` names
/// the command, on a D3D12 that has the layer).
pub(crate) fn fail(what: std::fmt::Arguments) -> ! {
    let mut text = what.to_string();
    let mut removed = false;
    if let Some(host) = host() {
        // SAFETY: a plain query.
        if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
            removed = true;
            text.push_str(&format!("; device removed: {e}"));
            log_removal_context();
        }
        match host.log_messages() {
            Some(first) => text.push_str(&format!("; debug layer: {first}")),
            None if host.messages.is_none() => text.push_str(
                "; no debug layer messages (LARP_D3D12_DEBUG=1, where the D3D12 has the layer; \
                 vkd3d-proton has none, and reports a fault in its own log with VKD3D_CONFIG=fault and \
                 VKD3D_DEBUG=err)",
            ),
            None => {}
        }
    }
    tracing::error!("{text}");
    // The card driver's dump of the fault, if Aftermath is on: written by
    // a thread of the driver's, which the end of the process would cut off.
    #[cfg(feature = "aftermath")]
    if removed {
        crate::aftermath::wait_dump();
    }
    // vkd3d-proton marks the device removed before it writes its fault
    // report (up to 5 s to see the loss, 1 s for the driver's report: its
    // `device.c`, `d3d12_device_report_fault`); ending the process at once
    // would cut the report off.
    if removed && let Some(config) = vkd3d_reports_faults() {
        tracing::error!("device removal: the process ends in 6 s, after vkd3d-proton's fault report (VKD3D_CONFIG={config})");
        std::thread::sleep(std::time::Duration::from_secs(6));
    }
    match ON_FAILURE.get() {
        Some(report) => report(&text),
        None => std::process::abort(),
    }
}

/// `VKD3D_CONFIG`, if it asks vkd3d-proton for its fault report or its
/// breadcrumbs (`fault`, `breadcrumbs`, `breadcrumbs_sync`,
/// `breadcrumbs_trace`: whole names between commas or semicolons, as it
/// reads them).
fn vkd3d_reports_faults() -> Option<String> {
    let config = std::env::var("VKD3D_CONFIG").ok()?;
    config
        .split([',', ';'])
        .any(|o| o == "fault" || o == "breadcrumbs" || o == "breadcrumbs_sync" || o == "breadcrumbs_trace")
        .then_some(config)
}

static HOST: OnceLock<Option<Host>> = OnceLock::new();

/// The host GPU, created on first use; `None` without one (a run then
/// behaves as before: nothing executes).
pub(crate) fn host() -> Option<&'static Host> {
    HOST.get_or_init(|| match create() {
        Ok(host) => Some(host),
        Err(e) => {
            tracing::error!(error = %e, "host device: no D3D12 device; command lists will not run");
            None
        }
    })
    .as_ref()
}

/// The host GPU if already initialized; never creates a D3D12 device.
pub(crate) fn host_if_ready() -> Option<&'static Host> {
    HOST.get().and_then(Option::as_ref)
}

/// Whether [`host`] has already run device initialization (whether it succeeded or failed).
pub(crate) fn host_initialized() -> bool {
    HOST.get().is_some()
}

fn create() -> windows::core::Result<Host> {
    // Before the device: vkd3d-proton reads its options when it is made.
    crate::pipeline::prepare_host();
    // And PIX's capture libraries hook its making.
    crate::pix::load();
    // And NVIDIA's Aftermath takes no device made before it was enabled.
    #[cfg(feature = "aftermath")]
    crate::aftermath::enable();
    // And NVIDIA's driver applies this program's profile to the process,
    // which has the shader heap setting from here on.
    crate::nvprofile::apply();
    // SAFETY: plain D3D12 object creation with valid descriptions.
    unsafe {
        // The debug layer under its switch, in every build: a fault that
        // shows only at a release build's frame times is looked for there.
        let debug = std::env::var_os("LARP_D3D12_DEBUG").is_some();
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                Err(e) => tracing::warn!(error = %e, "D3D12 debug layer: not available (LARP_D3D12_DEBUG)"),
            }
            // GPU-based validation (`LARP_D3D12_GBV`): out-of-range
            // descriptor heap indices and the like become messages naming
            // the command instead of page faults. Without state tracking
            // (directly indexed textures are not transitioned).
            if std::env::var_os("LARP_D3D12_GBV").is_some()
                && let Some(l) = &layer
            {
                if let Ok(d1) = l.cast::<ID3D12Debug1>() {
                    d1.SetEnableGPUBasedValidation(true);
                }
                if let Ok(d2) = l.cast::<ID3D12Debug2>() {
                    d2.SetGPUBasedValidationFlags(
                        D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING,
                    );
                }
                tracing::debug!("D3D12 debug layer: GPU-based validation on (LARP_D3D12_GBV)");
            }
        }
        // Device-removed data (the command that faulted, the faulting
        // address), read when the device is removed.
        if dred_on() {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
            }
        }
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?;
        let device = device.ok_or_else(windows::core::Error::empty)?;
        // Before any swap chain is made.
        crate::streamline::init(&device);
        #[cfg(feature = "aftermath")]
        crate::aftermath::initialize(&device);
        enhanced_barriers(&device)?;
        // The runtime's background work (the driver compiling shaders again
        // on the "D3D Background Thread"s, for minutes after pipelines were
        // made or loaded) is left as it is: while those threads ran, the
        // same shot took 1,000-1,200 ms a frame, and 830-950 ms from the
        // moment they stopped (one run), but whether
        // the card is slower with the shaders it then keeps is not known.
        // the widest wave the GPU runs: 32 (NVIDIA) gets console wave64 compute programs whose
        // cross-lane code stays in 32-lane halves translated for waves of 32
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        if device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
            .is_ok()
        {
            tracing::info!(min = o1.WaveLaneCountMin, max = o1.WaveLaneCountMax, "host device: wave lanes");
            larp_shader::emit::set_host_max_wave(o1.WaveLaneCountMax);
        }
        let messages = debug
            .then(|| device.cast::<ID3D12InfoQueue>().ok())
            .flatten();
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })?;
        let compute_type = crate::queues::compute_list_type();
        let compute: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: compute_type,
            ..Default::default()
        })?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let compute_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let copy_queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            ..Default::default()
        })?;
        let copy_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let tiles_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let rtv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
            .ok();
        tracing::info!(
            compute_queue = if compute_type == D3D12_COMMAND_LIST_TYPE_COMPUTE { "compute" } else { "direct" },
            "host device: D3D12 device made"
        );
        Ok(Host {
            device,
            queues: [queue, compute],
            fences: [fence, compute_fence],
            submitted: Mutex::new([0; 2]),
            signalled: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
            waited: Mutex::new([0; 2]),
            ordered: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
            sends_made: std::sync::atomic::AtomicBool::new(false),
            sends_at: std::sync::atomic::AtomicU64::new(0),
            inline_copy_at: std::sync::atomic::AtomicU64::new(0),
            copy_waited_inline: std::sync::atomic::AtomicU64::new(0),
            copy_queue,
            copy_fence,
            copy_sent: std::sync::atomic::AtomicU64::new(0),
            copy_waited: Mutex::new([0; 2]),
            tiles_fence,
            tiles_sent: std::sync::atomic::AtomicU64::new(0),
            tiles_waited: std::sync::atomic::AtomicU64::new(0),
            event,
            rtv_size,
            messages,
            presenter: Mutex::new(None),
            adapter,
        })
    }
}

/// What the host device must have for the layer's barriers: D3D12 enhanced
/// barriers (`D3D12_OPTIONS12.EnhancedBarriersSupported`), and its lists as
/// `ID3D12GraphicsCommandList7`, whose `Barrier` records them. The title's
/// barrier groups and the layer's own waits go to the host as enhanced
/// barriers (`crate::barriers`), and a title texture's host texture is
/// made in the layout the title names, which `ID3D12Device10` takes. The
/// error names the missing one; a device without it is no host device.
fn enhanced_barriers(device: &ID3D12Device) -> windows::core::Result<()> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: writes `options` of the given size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut options).cast(), size_of_val(&options) as u32)
            .is_ok()
    };
    if !ok || !options.EnhancedBarriersSupported.as_bool() {
        return Err(windows::core::Error::new(
            DXGI_ERROR_UNSUPPORTED,
            "the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), which \
             the layer requires",
        ));
    }
    device.cast::<ID3D12Device10>().map_err(|e| {
        windows::core::Error::new(
            e.code(),
            "the host device is no ID3D12Device10 (D3D12 enhanced barriers: a texture made in a layout), which the \
             layer requires",
        )
    })?;
    crate::allocators::closed_list(crate::allocators::DIRECT, device)?
        .cast::<ID3D12GraphicsCommandList7>()
        .map(drop)
        .map_err(|e| {
            windows::core::Error::new(
                e.code(),
                "the host device's command lists are no ID3D12GraphicsCommandList7 (D3D12 enhanced barriers), \
                 which the layer requires",
            )
        })
}

/// Places of a list's `held_lately` shared by copies; one more after them
/// is the fed heap's copy's alone ([`held_place`]).
const HELD_LATELY: usize = 8;

/// The place in a list's `held_lately` of the copy at `copy`
/// ([`HostList::hold_copy`]): the fed heap's (`fed`, `crate::heapfeed`) has
/// the last place, which no other copy takes, so the copies that root
/// views, vertex buffers and the heap pass ask at their every use do not
/// push it out, and every table entry of its bytes finds it with no lock;
/// any other copy one of the first [`HELD_LATELY`] by its address (a copy
/// is its own line of memory at least: the bits above 6).
fn held_place(copy: usize, fed: bool) -> usize {
    if fed { HELD_LATELY } else { (copy >> 6) % HELD_LATELY }
}

/// Per-list GPU-write epoch counter, incremented whenever `Shadow::gpu_writes`
/// records a shader or on-card write into a shadow copy on the list.
#[derive(Default)]
pub(crate) struct GpuWriteEpoch(std::sync::atomic::AtomicU64);

impl GpuWriteEpoch {
    pub(crate) const fn new() -> Self {
        Self(std::sync::atomic::AtomicU64::new(0))
    }

    pub(crate) fn note(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// A host command list, recorded from allocators of the threads that open
/// it (`crate::allocators`).
pub(crate) struct HostList {
    pub(crate) list: ID3D12GraphicsCommandList,
    /// The same list as `ID3D12GraphicsCommandList7`, for its `Barrier`
    /// (`crate::barriers`): cast once when the list is made.
    pub(crate) list7: ID3D12GraphicsCommandList7,
    /// The allocator/list kind (`crate::allocators::DIRECT` or `COMPUTE`) this
    /// list, its prelude and its behind list were created for.
    alloc_kind: usize,
    /// Buffered enhanced barriers awaiting the next GPU command or list close
    /// (`crate::barriers::PendingBarriers`).
    pending_barriers: Mutex<crate::barriers::PendingBarriers>,
    /// Lock-free fast-path flag: true while `pending_barriers` is non-empty.
    has_pending_barriers: std::sync::atomic::AtomicBool,
    /// Set by `own_use` on a `COMPUTE` list when a texture's resting or wanted
    /// state requires a `DIRECT` command list (`OwnUsePlan::NeedsDirect`), so
    /// the caller can promote the title list to `DIRECT` and retry cleanly.
    needs_direct_retry: std::sync::atomic::AtomicBool,
    /// True once any GPU command or barrier (legacy `ResourceBarrier`, flushed
    /// enhanced barrier, dispatch, draw, copy, query, etc.) has been recorded
    /// directly onto `self.list` / `self.list7` since the last reset. Prevents
    /// `promote_to_direct` from recycling a list that already recorded work.
    recorded_commands: std::sync::atomic::AtomicBool,
    /// Work for submission time, in recorded order.
    deferred: Mutex<Deferred>,
    /// Copies the list holds (`Deferred::copies_held`), each at the place
    /// its address falls on, the fed heap's at the last place, its own
    /// ([`held_place`]), 0 for none: [`HostList::hold_copy`] of one of
    /// them returns with no lock. Written with `deferred` locked, and
    /// emptied with it ([`HostList::clear`]), so a copy found here is held.
    held_lately: [std::sync::atomic::AtomicUsize; HELD_LATELY + 1],
    /// Upload memory for data the list's draws make (expanded vertices),
    /// reused after a reset.
    scratch: Mutex<Scratch>,
    /// The title textures the list names, by host copy: by a use of a
    /// command of the title's ([`HostList::uses`]) or by a barrier of the
    /// title's ([`HostList::stated`]). The list moves none of them itself
    /// (`crate::barriers`): what it reads and writes is for the order
    /// between the host queues ([`Touch`]). Holding the copies keeps every
    /// texture the list names alive until it is reset, even if the title
    /// releases the resource first.
    named: Mutex<FastMap<usize, Named>>,
    /// The layouts the list's title barriers leave their textures in, in
    /// recorded order: host copy, subresource range, host layout. Applied
    /// to the textures when the list is submitted
    /// ([`HostList::layouts_submitted`]).
    entries: Mutex<Vec<(std::sync::Arc<crate::resource::HostTexture>, [u32; 6], u32)>>,
    /// The textures of the layer's own that the list has out of their
    /// resting state now, each with the state it is in
    /// ([`HostList::own_use`]): back there before the list closes.
    away: Mutex<Vec<(std::sync::Arc<crate::resource::HostTexture>, u32)>>,
    /// The twins of depth textures the list's commands name
    /// ([`HostList::holds_twin`]), by twin.
    twins: Mutex<FastMap<usize, std::sync::Arc<crate::resource::Twin>>>,
    /// The pass that draws a depth plane's twin into the plane was
    /// recorded and left the list with its own heap, graphics root
    /// signature, pipeline, target, viewport, scissor and topology
    /// ([`HostList::pass_state_left`]).
    pass_state: std::sync::atomic::AtomicBool,
    /// How often the last use of a texture the list names changed
    /// ([`HostList::uses_key`]), and how often to one that writes it
    /// ([`HostList::texture_writes`]).
    uses_changed: std::sync::atomic::AtomicU64,
    texture_writes: std::sync::atomic::AtomicU64,
    /// The list that runs just before this one with the fills done on the
    /// card ([`fill_late`]), made when the list first has such fills:
    /// most lists never have one.
    prelude: OnceLock<Option<ID3D12GraphicsCommandList>>,
    /// For `crate::copyback`: the list that runs behind the submission
    /// this list ends, copying the textures read through readback buffers
    /// that it wrote, made when it is first needed.
    behind: OnceLock<Option<ID3D12GraphicsCommandList>>,
    /// The leases of the allocators the list, its prelude and its list
    /// behind were last recorded from ([`LEASE_LIST`], [`LEASE_PRELUDE`],
    /// [`LEASE_BEHIND`]), held until that recording is done with: the list
    /// is opened again, given back ([`HostList::release`]) or dropped. The
    /// list's is `None` once given back: it holds nothing to run then.
    leases: Mutex<[Option<crate::allocators::Lease>; 3]>,
    /// The pipelines the list binds, for reports of slow submissions.
    pipelines: Mutex<std::collections::BTreeSet<String>>,
    /// The work its indirect executions may still do (`indirect`): a
    /// shader-writable word, zeroed when the list is submitted, and after
    /// it what the clamp notes about mesh records. In memory the CPU maps.
    budget: OnceLock<Option<(ID3D12Resource, usize)>>,
    /// The same words in the card's own memory ([`card_budget`]), which the
    /// clamp uses instead when there is one: zeroed in the list before its
    /// first clamp, its notes copied to `budget` when the list closes.
    card_budget: OnceLock<Option<ID3D12Resource>>,
    /// Device-local scratch buffer for clamped indirect arguments (`indirect`),
    /// grown to the largest indirect execution recorded on the list.
    indirect_args: Mutex<Option<(ID3D12Resource, u64)>>,
    /// A device-local buffer constant buffer views of the list read, filled by copies on the card ([`HostList::card_constants`]):
    /// the buffer, the bytes used, and whether it is in the constant buffer
    /// state (it decays to the common state when a submission has run).
    card_constants: Mutex<Option<(ID3D12Resource, u64, bool)>>,
    /// What those copies read: the host copy (its pointer) and the title
    /// addresses (from, to), for the order between the host queues
    /// ([`Touch`]).
    card_reads: Mutex<Vec<(usize, usize, usize)>>,
    /// What the title's list holds that this host list does not show, as
    /// [`Repeat`] bits; set when a submission takes it ([`HostList::mark`]).
    repeat: std::sync::atomic::AtomicU8,
    /// With [`fill_late`]: fills of this submission done on the card, in its
    /// prelude: the scratch chunk and the offset in it, the host copy and
    /// the offset in its buffer, the bytes.
    card_fills: Mutex<Vec<(ID3D12Resource, u64, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>>,
    /// With [`copy_late`]: the ranges of host copies this submission's
    /// card copies write (copy, address, bytes), declared as shaders'
    /// writes are (`Step::GpuWrite`) so that the flight's landing puts
    /// them into title memory. Set anew at each submission of the list.
    card_declared: Mutex<Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>>,
    /// With [`refresh_late`]: the ranges of host copies this submission's
    /// card copies write from another copy (copy, address, bytes, the
    /// other copy), kept closed until the flight lands ([`Closed`]). Set
    /// anew at each submission of the list.
    card_closed: Mutex<Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, std::sync::Arc<crate::shadow::Shadow>)>>,
    /// The list's number ([`fresh_id`]), taken anew at every reset: two
    /// equal ones are the same list with no reset between.
    id: std::sync::atomic::AtomicU64,
    /// Moved wherever `Deferred::refreshed` is emptied while the list
    /// records: with [`HostList::id`], [`HostList::refresh_key`].
    refresh_epoch: std::sync::atomic::AtomicU64,
    /// Moved wherever a GPU write into a shadow copy (`Shadow::gpu_writes`,
    /// including on-card copies such as `copy_owned`) is recorded on this list.
    gpu_write_epoch: GpuWriteEpoch,
    /// Counts the list in [`ALIVE`] while it lives.
    _alive: Counted,
    /// The title's occlusion queries recorded into it (`crate::query`).
    queries: crate::query::OnList,
    /// Its timestamps of the card's clock, for the profiler's zones
    /// (`crate::cardzones`).
    pub(crate) zones: crate::cardzones::OnList,
    /// The texts of the markers `note_op` and `note_program` set, in order
    /// (for device-removed data without marker texts), with the host GPU
    /// range a copy reads.
    notes: Mutex<Vec<Note>>,
    /// With `LARP_GPU_TIMING`: a GPU timestamp before each noted command
    /// and at the end, and where they are read back.
    #[cfg(feature = "diagnostics")]
    stamps: OnceLock<Option<(ID3D12QueryHeap, ID3D12Resource)>>,
    /// What `crate::barriers` keeps of the list's draws and barrier calls
    /// (`crate::barriers::Marks`).
    #[cfg(feature = "diagnostics")]
    barrier_marks: Mutex<crate::barriers::Marks>,
}

/// An allocator and a closed list of their own (the card copies' lists,
/// [`Host::own_pair`]).
type Prelude = (ID3D12CommandAllocator, ID3D12GraphicsCommandList);

/// The places in [`HostList::leases`].
const LEASE_LIST: usize = 0;
const LEASE_PRELUDE: usize = 1;
const LEASE_BEHIND: usize = 2;

/// Timestamps per list (diagnostics); commands past them are not timed.
#[cfg(feature = "diagnostics")]
pub(crate) const STAMPS: u32 = 4096;

/// A marker's text and the host range its command reads.
type Note = (String, Option<(u64, u64)>);

/// What a title list submitted holds beside its host list
/// (`crate::list`'s `taking`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Repeat {
    /// The title recorded a wait for earlier work (pipeline sync 0x420)
    /// into it: the title's setup lists, run before a list that reuses a
    /// transient page another queue, or this one earlier in the frame,
    /// released. Its submission goes behind everything submitted before it
    /// on both host queues.
    pub(crate) syncs: bool,
    /// It is submitted again with no reset since its last submission: its
    /// host list is one given back, which is not run, and the wait is
    /// recorded anew.
    pub(crate) again: bool,
    /// And its first submission did work besides its syncs, which is not
    /// run again.
    pub(crate) worked: bool,
}

/// What a list does with a title texture ([`HostList::named`]).
struct Named {
    /// Held until the list is reset.
    _copy: std::sync::Arc<crate::resource::HostTexture>,
    /// The list's last use of it ([`HostList::uses`]): the legacy state
    /// of a use that writes it, [`TEXTURE_READ`] for any that reads it, 0
    /// with none yet; and the states of the uses since that last changed,
    /// together.
    last: u32,
    seen: u32,
    /// A command of the list writes it, or a barrier of the title's in the
    /// list takes it to a layout the title writes it in.
    write: bool,
}

impl Named {
    fn of(copy: &std::sync::Arc<crate::resource::HostTexture>) -> Named {
        Named { _copy: copy.clone(), last: 0, seen: 0, write: false }
    }
}

/// The host states in which a texture is written (target, unordered
/// access, depth write, stream out, copy and resolve destination, video
/// writes, ray-tracing structure): a list whose uses of a texture have
/// none of them only reads it.
const WRITE_STATES: u32 = 0x4 | 0x8 | 0x10 | 0x100 | 0x400 | 0x1000 | 0x2_0000 | 0x8_0000 | 0x40_0000 | 0x80_0000;

/// The pass that draws the twin of a depth plane into the plane: one
/// triangle over each mip of each slice, its pixel shader writing the
/// twin's texel as the depth, with the depth test "always" and no stencil
/// (the stencil plane is copied through a buffer and not touched here).
///
/// A 16-bit twin holds whole steps of 1/65535, and the depth written is
/// the step times the float nearest 1/65535 (0x37800080). That is how
/// The title's tiled lighting computes the depth of the
/// rectangles it then draws with the test "equal", one class of materials
/// a draw (all six of its vertex shaders multiply the class number by that
/// constant), so the pass and the draw give the host the same float, and
/// the host turns the same float into the same 24 bits. The step divided
/// by 65535 is another float for 512 of the 65,536 steps (none under 257),
/// and lands in another 24-bit step for 127 of them (none under 385).
pub(crate) const PLANE_CORNERS: &str = r#"
float4 corner(uint i : SV_VertexID) : SV_Position {
    return float4(float(i & 1) * 4.0 - 1.0, float(i >> 1) * 4.0 - 1.0, 0.0, 1.0);
}
"#;
pub(crate) const PLANE_STEPS: &str = r#"
Texture2DArray<uint> twin : register(t0);
float plane(float4 p : SV_Position) : SV_Depth {
    return float(twin.Load(int4(int2(p.xy), 0, 0))) * asfloat(0x37800080);
}
"#;
pub(crate) const PLANE_FLOATS: &str = r#"
Texture2DArray<float> twin : register(t0);
float plane(float4 p : SV_Position) : SV_Depth {
    return twin.Load(int4(int2(p.xy), 0, 0));
}
"#;

/// Views of twins the pass reads, in a heap of ours used as a ring.
/// shortcut: a view must last until its list has run; with a pass for
/// each command that writes a twin of a depth plane (a handful a frame)
/// the ring is far from coming round.
const PLANE_VIEWS: u32 = 256;

/// What the pass draws with: the heap of its views of twins, and per kind
/// of twin (16-bit steps or floats) and depth format the root signature
/// and pipeline, made when first needed (`None`: the host refused).
struct PlanePass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    made: Mutex<Vec<(bool, i32, Option<PlanePipeline>)>>,
}

/// The pass's root signature and pipeline for one kind of twin and one
/// depth format.
type PlanePipeline = (ID3D12RootSignature, ID3D12PipelineState);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for PlanePass {}
// SAFETY: as above.
unsafe impl Sync for PlanePass {}

fn plane_pass() -> Option<&'static PlanePass> {
    static PASS: OnceLock<Option<PlanePass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: plain heap creation and queries.
        unsafe {
            let views: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: PLANE_VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .ok()?;
            Some(PlanePass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: host.device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                made: Mutex::default(),
            })
        }
    })
    .as_ref()
}

/// Compiles function `entry` of `source` for `target` with the system's
/// compiler, as the indirect-argument clamp is (`crate::indirect`).
pub(crate) fn compile(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            windows::core::s!("larp"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("shaders of ours: one did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes.
    let bytes = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

impl PlanePass {
    /// The root signature and pipeline for a twin of 16-bit steps (`steps`)
    /// or of floats and the depth format `format`.
    fn pipeline(&self, steps: bool, format: DXGI_FORMAT) -> Option<PlanePipeline> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (steps, format.0)) {
            return pipeline.clone();
        }
        let pipeline = match Self::make(steps, format) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    steps,
                    format = format.0,
                    "depth planes: no pipeline to draw one from its twin; such planes stay as they are"
                );
                None
            }
        };
        made.push((steps, format.0, pipeline.clone()));
        pipeline
    }

    fn make(steps: bool, format: DXGI_FORMAT) -> windows::core::Result<PlanePipeline> {
        use windows::core::s;
        let device = &host().ok_or_else(windows::core::Error::empty)?.device;
        let vs = compile(PLANE_CORNERS, s!("corner"), s!("vs_5_1"))?;
        let source = if steps { PLANE_STEPS } else { PLANE_FLOATS };
        let ps = compile(source, s!("plane"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        };
        // SAFETY: `range` lives through serialization inside
        // `root_signature_from_params`; the PSO points at live data.
        unsafe {
            let range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
            };
            let param = D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            };
            let root = root_signature_from_params(device, &[param])?;
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                // Every texel is written; stencil stays off.
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                    DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                DSVFormat: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc)?;
            Ok((root, pipeline))
        }
    }
}

/// Records into `list` the pass that draws `plane`, the twin of the depth
/// plane of `depth`, into that plane: `depth` in the depth-write state,
/// `plane` readable by pixel shaders. The pass sets the list's descriptor
/// heap, graphics root signature, pipeline, depth target, viewport,
/// scissor and topology and puts none of them back: the list records
/// nothing of the title's after it, or has the title's state set again
/// (`HostList::pass_state_left`).
fn record_plane_pass(
    list: &ID3D12GraphicsCommandList,
    depth: &ID3D12Resource,
    plane: &ID3D12Resource,
) {
    let (Some(host), Some(pass)) = (host(), plane_pass()) else {
        return;
    };
    // SAFETY: live resources.
    let (of, twin) = unsafe { (depth.GetDesc(), plane.GetDesc()) };
    // An R16 typeless twin (53) holds steps, read as R16_UINT (57); an R32
    // typeless one floats, read as R32_FLOAT (41). The depth view names
    // the depth-stencil format of the texture's family (44: 45, 19: 20).
    let steps = twin.Format.0 == 53;
    let format = DXGI_FORMAT(match of.Format.0 {
        44 => 45,
        19 => 20,
        typed => typed,
    });
    let Some((root, pipeline)) = pass.pipeline(steps, format) else {
        return;
    };
    for slice in 0..u32::from(of.DepthOrArraySize) {
        for mip in 0..u32::from(of.MipLevels) {
            let slot = pass.next.fetch_add(1, Ordering::Relaxed) % PLANE_VIEWS;
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT(if steps { 57 } else { 41 }),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                        MostDetailedMip: mip,
                        MipLevels: 1,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            };
            let target = D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_DSV {
                        MipSlice: mip,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                    },
                },
                ..Default::default()
            };
            let target = host.dsv(depth, Some(&target));
            let (width, height) = ((of.Width >> mip).max(1) as u32, (of.Height >> mip).max(1));
            let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: pass.cpu + (slot * pass.step) as usize,
            };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: pass.gpu + u64::from(slot * pass.step),
            };
            // SAFETY: an open list; a slot of our heap; live resources and
            // objects (the pass's own live as long as the process).
            unsafe {
                host.device
                    .CreateShaderResourceView(plane, Some(&view), cpu);
                crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
                list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
                list.SetGraphicsRootSignature(&root);
                list.SetPipelineState(&pipeline);
                list.SetGraphicsRootDescriptorTable(0, gpu);
                list.OMSetRenderTargets(0, None, false, Some(&target));
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: width as f32,
                    Height: height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                }]);
                list.IASetPrimitiveTopology(
                    windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4),
                );
                list.DrawInstanced(3, 1, 0, 0);
            }
            crate::resource::PLANES[0].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Records into `list` the copy of the subresources `sub` (a barrier's
/// range) of depth texture `depth` into its colour twin (`colour`) or of
/// the twin's into the depth texture, each side where a copy may read or
/// write it: textures of one size in one format family, which the host
/// copies as they are; or, for the twin of a stencil plane, that plane
/// alone and whole, through the twin's buffer.
fn record_twin_copy(
    list: &ID3D12GraphicsCommandList,
    depth: &crate::resource::HostTexture,
    twin: &crate::resource::Twin,
    sub: [u32; 6],
    colour: bool,
) {
    let whole = sub == crate::barriers::WHOLE;
    let [mips, slices, _] = depth.shape();
    let depth = &depth.texture;
    let (from, to) = if colour {
        (depth, &twin.colour.texture)
    } else {
        (&twin.colour.texture, depth)
    };
    crate::resource::TWINS[2 + usize::from(colour)].fetch_add(1, Ordering::Relaxed);
    // shortcut: the depth plane's twin is not given the plane (that is a
    // pass the other way: the plane read by a shader, the twin as its
    // target). The twin then lacks what draws and clears wrote to the
    // plane since shaders last wrote the twin. In the title
    // nothing writes that plane but the twin's pass (its 192 draws against
    // it only test), so the twin lacks nothing. Counted.
    if colour && twin.plane.is_some() {
        crate::resource::PLANES[1].fetch_add(1, Ordering::Relaxed);
        crate::shadow_diag::on_depth_plane_twin_skip();
    }
    let subresource = |texture: &ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    };
    let Some(through) = &twin.through else {
        // SAFETY: an open list and two live textures of one shape.
        unsafe {
            if whole {
                list.CopyResource(to, from);
            } else if sub[1] == 0 {
                list.CopyTextureRegion(&subresource(to, sub[0]), 0, 0, 0, &subresource(from, sub[0]), None);
            } else {
                for slice in sub[2]..(sub[2] + sub[3]).min(slices) {
                    for mip in sub[0]..(sub[0] + sub[1]).min(mips) {
                        let index = mip + slice * mips;
                        list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &subresource(from, index), None);
                    }
                }
            }
        }
        return;
    };
    // A stencil plane and its twin: each mip and slice of the plane goes
    // into the buffer, laid out as the host lays the plane out for copies,
    // and from the buffer into the other texture, whole subresources both
    // times. In the depth texture the stencil plane's subresources follow
    // the depth plane's; the twin has the one plane.
    let Some(host) = host() else { return };
    // SAFETY: a live texture.
    let of = unsafe { depth.GetDesc() };
    let planes = u32::from(of.MipLevels) * u32::from(of.DepthOrArraySize);
    let mut rows = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); planes as usize];
    // SAFETY: a plain query writing `planes` footprints.
    unsafe {
        host.device.GetCopyableFootprints(
            &of,
            planes,
            planes,
            0,
            Some(rows.as_mut_ptr()),
            None,
            None,
            None,
        );
    }
    let (first_from, first_to) = if colour { (planes, 0) } else { (0, planes) };
    let placed = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(through) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, source, dest) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // SAFETY: an open list and live resources; the buffer was made as big
    // as these footprints, and rests in the common state between copies.
    unsafe {
        list.ResourceBarrier(&[transition(through, common, dest)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_from + i as u32;
            list.CopyTextureRegion(&placed(row), 0, 0, 0, &subresource(from, index), None);
        }
        list.ResourceBarrier(&[transition(through, dest, source)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_to + i as u32;
            list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &placed(row), None);
        }
        list.ResourceBarrier(&[transition(through, source, common)]);
    }
}

/// Whether device-removed data is on (`LARP_D3D12_DRED`, in every
/// build): the runtime keeps each list's commands by kind and how far the
/// card came in it, and names what a faulting address lies in. A diagnostics
/// build notes every command for it ([`HostList::note_op`]); a build
/// without, the program of each of the title's draws and dispatches
/// ([`HostList::note_program`]), so the report of either names the programs
/// the card stood in.
pub(crate) fn dred_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_D3D12_DRED").is_some())
}

/// Indirect mesh dispatches since the last frame line: the largest group
/// count a record asked for, and the groups asked in all (from the lists'
/// budget buffers, a run late).
static MESH_GROUPS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The indirect budget the lists spent since the last frame line (a run
/// late, as [`MESH_GROUPS`]): the most one list's run spent, and the runs
/// that spent all of it (their later records ran empty).
static BUDGET_SPENT: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// What the clamp noted about the records it bounded (budget words 5 and
/// 6, taken as [`MESH_GROUPS`] is): those whose counts it changed, and
/// all.
static CLAMP_NOTES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether each list of a submission runs and is timed on its own, slow
/// ones logged with their commands (`LARP_GPU_TIMING`, diagnostics
/// builds; the commands are noted with `LARP_D3D12_DRED` on).
#[cfg(feature = "diagnostics")]
fn timing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_GPU_TIMING").is_some())
}

/// [`timing`] for the other modules.
#[cfg(feature = "diagnostics")]
pub(crate) fn timing_run() -> bool {
    timing()
}

/// The heap a host resource was made in, as the device says
/// (diagnostics): its type, and for a custom heap its memory pool (L0 the
/// PC's memory, L1 the card's) and CPU page property.
#[cfg(feature = "diagnostics")]
pub(crate) fn heap_kind(resource: &ID3D12Resource) -> String {
    let mut heap = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: a plain query of a live resource.
    if unsafe { resource.GetHeapProperties(Some(&mut heap), None) }.is_err() {
        return "heap unknown (reserved?)".into();
    }
    match heap.Type.0 {
        1 => "default".into(),
        2 => "upload (PC memory)".into(),
        3 => "readback (PC memory)".into(),
        5 => "gpu-upload (card memory)".into(),
        4 => format!(
            "custom {} cpu-page {}",
            match heap.MemoryPoolPreference.0 {
                1 => "L0 (PC memory)",
                2 => "L1 (card memory)",
                _ => "pool unknown",
            },
            match heap.CPUPageProperty.0 {
                1 => "not-available",
                2 => "write-combine",
                3 => "write-back",
                _ => "unknown",
            }
        ),
        t => format!("type {t}"),
    }
}

/// Whether host objects are named: with device-removed data on, whose
/// report names the allocations a page fault hit; with NVIDIA's Aftermath
/// on (`crate::aftermath`, a build with the `aftermath` feature), whose dump names the resource a faulting
/// address lay in, alive or destroyed; or with `LARP_NAME_OBJECTS` set
/// (in every build), for a report taken outside the program: the same dump
/// through Nsight's crash-dump monitor (under vkd3d-proton the names reach
/// the driver only with `debug_utils` in `VKD3D_CONFIG`).
/// `crate::aftermath::wanted`, in a build with the `aftermath` feature.
fn aftermath_wanted() -> bool {
    #[cfg(feature = "aftermath")]
    return crate::aftermath::wanted();
    #[cfg(not(feature = "aftermath"))]
    false
}

pub(crate) fn names_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        dred_on() || aftermath_wanted() || std::env::var_os("LARP_NAME_OBJECTS").is_some()
    })
}

/// Names a host object for such a report ([`names_on`]).
pub(crate) fn name(object: &impl Interface, text: impl FnOnce() -> String) {
    if names_on()
        && let Ok(object) = object.cast::<ID3D12Object>()
    {
        // SAFETY: a plain call on a live object.
        let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text())) };
    }
}

/// One in [`ALIVE`]`[0]` while it lives (a host list), and one in
/// [`LISTS`]`[3]` until it is first reset.
struct Counted {
    /// Not reset since it was made.
    fresh: std::sync::atomic::AtomicBool,
}

impl Counted {
    fn new() -> Counted {
        ALIVE[0].fetch_add(1, Ordering::Relaxed);
        LISTS[3].fetch_add(1, Ordering::Relaxed);
        Counted {
            fresh: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// The list is reset: it is in use.
    fn used(&self) {
        if self.fresh.swap(false, Ordering::Relaxed) {
            LISTS[3].fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        self.used();
    }
}

/// A chunk of upload memory for lists' scratch data: the buffer, its
/// mapping and its host GPU address.
struct Chunk {
    buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
    /// In a GPU upload heap ([`SCRATCH_ON_CARD`]): the card may copy into it
    /// ([`fill_late`]); an upload heap's buffer may only be read.
    card: bool,
}

// SAFETY: a D3D12 resource (free-threaded) and its persistent mapping,
// written only by the list that holds the chunk.
unsafe impl Send for Chunk {}

/// Upload chunks handed out front to back: the chunks (each with its
/// bytes), the one in use and the bytes used in it.
#[derive(Default)]
struct Scratch {
    chunks: Vec<(Chunk, u64)>,
    current: usize,
    used: u64,
}

// SAFETY: the chunk pointers are persistent mappings of upload buffers.
unsafe impl Send for Scratch {}

impl Drop for Scratch {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.chunks));
    }
}

/// A scratch chunk's bytes; more than this at once take a buffer of their
/// own ([`HostList::scratch_at`]).
pub(crate) const SCRATCH_CHUNK: u64 = 4 << 20;
/// A list's first chunk: most
/// lists put a few constants or a rectangle's corners there, and every
/// list that did took 4 MiB of the PC's memory for it.
const SCRATCH_FIRST: u64 = 256 << 10;
/// The most bytes of chunks kept while no list holds them.
const SPARE_MOST: u64 = 128 << 20;
/// What scratch memory is placed on ([`HostList::scratch`],
/// [`HostList::scratch_view`]): constants a constant buffer view or a root
/// view reads, which D3D12 places on 256 bytes
/// (`D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT`).
const SCRATCH_ALIGN: u64 = 256;
/// What tables' lists are placed on ([`HostList::scratch_words`]): a stage
/// reads them through one raw view of the whole chunk, made at its start,
/// by 4-byte loads at the list's byte offset (`larp_shader`'s
/// `SLOT_TABLES`); 16 bytes is also where D3D12 lets a raw view begin
/// (`D3D12_RAW_UAV_SRV_BYTE_ALIGNMENT`).
pub(crate) const LIST_ALIGN: u64 = 16;

/// The bytes taken in scratch memory for `len` bytes placed on `align`.
pub(crate) fn scratch_len(len: u64, align: u64) -> u64 {
    len.max(1).next_multiple_of(align)
}

/// Where `len` bytes placed on `align` go in a chunk of `size` bytes whose
/// first `used` are taken: their offset and the end of what is taken then.
/// None if they do not fit.
fn scratch_fit(used: u64, len: u64, align: u64, size: u64) -> Option<(u64, u64)> {
    let at = used.checked_next_multiple_of(align)?;
    let end = at.checked_add(len)?;
    (end <= size).then_some((at, end))
}

/// Takes `len` bytes (as [`scratch_len`] gave them) placed on `align` in a
/// list's scratch `chunks` (each with its bytes), the one in use `current`
/// with its first `used` bytes taken ([`HostList::scratch_at`]): the chunk
/// they go in and their offset in it. The chunk in use while `len` fits in
/// what is left of it, else the next one (a list's first chunk may be a
/// small one). Err with the bytes of the chunk to push when none has room:
/// `current` is then past the last chunk, and the pushed one, empty, takes
/// them when asked again.
fn scratch_place<C>(
    chunks: &[(C, u64)],
    current: &mut usize,
    used: &mut u64,
    len: u64,
    align: u64,
) -> Result<(usize, u64), u64> {
    while *current < chunks.len() {
        if let Some((at, end)) = scratch_fit(*used, len, align, chunks[*current].1) {
            *used = end;
            return Ok((*current, at));
        }
        (*current, *used) = (*current + 1, 0);
    }
    *used = 0;
    Err(if chunks.is_empty() && len <= SCRATCH_FIRST { SCRATCH_FIRST } else { SCRATCH_CHUNK })
}

// Lists share their scratch chunks: a list takes a chunk when it first
// needs one, a small one first, and gives all of them back when it is
// reset or dropped, for the next list ([`SPARE`]). A list that kept every
// chunk it ever took (4 MiB each) for as long as it lived, used or not,
// and the host lists of held submissions, which live for one submission,
// each making theirs anew: some 57 upload buffers of 4 MiB made, zeroed
// and freed per frame of gameplay.

/// The lists' scratch memory (what draws read of constant buffer views
/// filled at submission, root views not on a 256-byte line, made
/// rectangles, replay tables) is in the card's memory, mapped for the CPU
/// to write, where the host has such heaps.
///
/// Upload memory is where vkd3d-proton chooses: in the card's memory
/// through the large BAR, within a budget of a sixteenth of the card, as
/// long as nothing was ever made in a GPU upload heap; from the first such
/// buffer on (the walks' page directory, `crate::memory`, or windows with
/// [`crate::shadow`]'s mapped windows) every upload buffer made is in the
/// PC's memory ("UPLOAD_HEAP memory will not use ReBar memory because the
/// game has allocated memory from the GPU_UPLOAD_HEAP in the past",
/// `libs/vkd3d/memory.c`), and every draw's constants are read over the
/// bus. A buffer asked for in a GPU upload heap is in the card's memory
/// whatever was made before. The CPU only writes scratch memory (fills at
/// submission, tables when recording); nothing reads it back.
///
/// Scratch chunks made in the card's memory, and their bytes.
pub(crate) static SCRATCH_ON_CARD: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// A buffer of `size` bytes for scratch memory: in the card's memory
/// ([`SCRATCH_ON_CARD`]) if the host can, else upload memory.
#[track_caller]
fn scratch_buffer(host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    if let Some(made) = host.card_mapped_buffer(Pool::Bind, size) {
        crate::made::at("card-mapped buffer", size);
        SCRATCH_ON_CARD[0].fetch_add(1, Ordering::Relaxed);
        SCRATCH_ON_CARD[1].fetch_add(size, Ordering::Relaxed);
        return Some(made);
    }
    host.upload_buffer(Pool::Bind, size)
}

/// Things of some sizes that nothing holds now, kept for whoever next asks
/// for one of the same size.
struct Spare<T> {
    kept: Vec<(T, u64)>,
    bytes: u64,
}

impl<T> Spare<T> {
    const fn new() -> Self {
        Spare { kept: Vec::new(), bytes: 0 }
    }

    /// A kept thing of `size` bytes, the one given last.
    fn take(&mut self, size: u64) -> Option<T> {
        let at = self.kept.iter().rposition(|(_, s)| *s == size)?;
        self.bytes -= size;
        Some(self.kept.remove(at).0)
    }

    /// Keeps `thing` (`size` bytes) unless that takes the kept bytes past
    /// `most`: then it comes back.
    fn give(&mut self, thing: T, size: u64, most: u64) -> Option<T> {
        if self.bytes + size > most {
            return Some(thing);
        }
        self.bytes += size;
        self.kept.push((thing, size));
        None
    }
}

/// Scratch chunks no list holds.
static SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());

/// A scratch chunk of `size` bytes: one kept ([`SPARE`]) or a new one.
fn take_chunk(host: &Host, size: u64) -> Option<Chunk> {
    if let Some(chunk) = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take(size)
    {
        ALIVE[3].fetch_sub(1, Ordering::Relaxed);
        ALIVE[4].fetch_sub(size, Ordering::Relaxed);
        ALIVE[5].fetch_add(1, Ordering::Relaxed);
        return Some(chunk);
    }
    let (buffer, data) = scratch_buffer(host, size)?;
    name(&buffer, || "list scratch".into());
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    // SAFETY: as above; a plain query.
    let card = unsafe {
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        buffer.GetHeapProperties(Some(&mut heap), None).is_ok() && heap.Type.0 == 5 // GPU_UPLOAD
    };
    ALIVE[1].fetch_add(1, Ordering::Relaxed);
    ALIVE[2].fetch_add(size, Ordering::Relaxed);
    Some(Chunk {
        buffer,
        data: data as usize,
        gpu,
        card,
    })
}

/// A list is done with `chunks` (it was reset after its submissions ran,
/// or dropped): kept for the next list, or freed past [`SPARE_MOST`] and
/// without the pool.
fn give_chunks(chunks: Vec<(Chunk, u64)>) {
    if chunks.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in chunks {
            match spare.give(chunk, size, SPARE_MOST) {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    // Freed outside the lock.
    drop(freed);
}

/// What the host keeps for copies in the card's own memory
/// ([`crate::shadow::cards`]): three lists of ours and the compare.
struct CardWork {
    /// Before a submission's lists: what changed on the copies' CPU side
    /// goes to their card side. Those not in use: a plan takes one and
    /// gives it back when its submission has run (`Host::card_done`), so
    /// that submissions sent ahead ([`late`]) each have their own.
    sync: Vec<Prelude>,
    /// After them, in the same submission: the compare of the declared
    /// ranges with their bytes from before (direct queue lists). As `sync`.
    check: Vec<Prelude>,
    /// Compute-typed compare lists for submissions on a real
    /// `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue (allocated lazily on first use).
    check_compute: Vec<Prelude>,
    /// After it ran: the pieces that differ come down.
    fetch: Prelude,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// One dword per piece compared, set where the piece differs: PC
    /// memory, mapped (buffer, mapping, bytes).
    differs: (ID3D12Resource, usize, u64),
    /// Where the pieces that differ are fetched to: PC memory, mapped.
    fetched: Option<(ID3D12Resource, usize, u64)>,
    /// The dwords of `differs` taken by plans whose results were not read
    /// yet.
    taken: u32,
    /// Plans made and not done with (`Host::card_done`).
    out: u32,
    /// The fetch inside flights ([`inflight_fetch`]), if it is on and was
    /// made.
    inflight: Option<CardInflight>,
}

/// What the fetch inside flights needs ([`inflight_fetch`], [`CARD_FETCH`]).
struct CardInflight {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// PC memory, mapped (buffer, mapping, bytes): dword 0 the counter of
    /// tickets, then one dword per dword of `CardWork::differs`, the entry
    /// of that piece.
    table: (ID3D12Resource, usize, u64),
    /// PC memory, mapped (buffer, mapping, slots of [`INFLIGHT_SLOT`]
    /// bytes): where the pieces come down.
    fetched: (ID3D12Resource, usize, u32),
    /// Every ticket below it belongs to a landed flight: its slot may be
    /// written over. Raised by the thread that lands flights; read when a
    /// compare's list is recorded (an older value only gives fewer slots).
    landed: u32,
    /// What fetches the old way brought (copy, offsets, and the highest
    /// send whose lists were surely on the queue ahead of the fetch: its
    /// order of the queue less one). A flight sent at or before that ran
    /// ahead of the fetch, so the CPU's side holds those bytes as the card
    /// had them after the flight, or newer: the flight's own slot is older
    /// there and is not merged there. Dropped once every flight sent up to
    /// it has landed.
    brought: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)>,
}

// SAFETY: D3D12 objects (free-threaded) and persistent mappings, used only
// under the submission lock.
unsafe impl Send for CardWork {}

static CARD_WORK: Mutex<Option<CardWork>> = Mutex::new(None);

pub(crate) fn root_param_constants(
    shader_register: u32,
    num_32bit_values: u32,
) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: shader_register,
                RegisterSpace: 0,
                Num32BitValues: num_32bit_values,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

pub(crate) fn root_param_descriptor(
    parameter_type: D3D12_ROOT_PARAMETER_TYPE,
    shader_register: u32,
) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: parameter_type,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR {
                ShaderRegister: shader_register,
                RegisterSpace: 0,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

/// Serializes and creates a root signature from `params` without relying on
/// HLSL `[RootSignature(...)]`, which Wine's `vkd3d-shader` drops.
pub(crate) fn root_signature_from_params(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER],
) -> windows::core::Result<ID3D12RootSignature> {
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    // SAFETY: `desc` points at the live `params` slice and the serialized
    // blob bytes are consumed completely before `blob` is dropped.
    unsafe {
        let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

pub(crate) fn card_compare_root_signature(
    device: &ID3D12Device,
) -> windows::core::Result<ID3D12RootSignature> {
    root_signature_from_params(
        device,
        &[
            root_param_constants(0, 6),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        ],
    )
}

/// [`CARD_FETCH`]'s root signature: 8 constants, the copy, the tickets'
/// table, the slots and the compare's results.
pub(crate) fn card_fetch_root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    root_signature_from_params(
        device,
        &[
            root_param_constants(0, 8),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 2),
        ],
    )
}

/// The compare of a declared range of a copy in the card's memory with
/// its bytes from before, a group of 64 threads per 64 KiB piece (cut at
/// multiples of 64 KiB of title memory, as `Shadow::card_piece` cuts
/// them): `differs` gets a dword per piece, 1 where a byte differs. The
/// constants: the first piece, where the copy starts in its piece 0, the
/// copy's buffer in bytes (a multiple of 64 KiB), the pieces, the first
/// piece's dword in `differs` in bytes, and 0 (the hashes are stored) or
/// else compared with those stored (2: and then stored). `hashes` holds
/// 16 bytes per piece: the hash of its bytes when they were last sent up
/// (or hashed whole, the first time). The offsets are widened to 16 bytes;
/// buffers are multiples of 64 KiB, and a piece flagged for a byte just
/// outside the range costs a fetch that finds nothing.
///
/// The threads take the piece's 16-byte steps in turn, 64 each, and their
/// hashes are summed. One thread per piece made 4,096 loads one after the
/// other, so a pass took milliseconds however few its pieces, and a wide
/// one left the card's load units waiting. A change in the steps of one
/// thread always changes that thread's hash; the last mixing keeps changes
/// in several threads from cancelling out in the sum.
/// Written with structured buffers of dwords, the root signature
/// [`card_compare_root_signature`]'s, a group's hashes summed by its first
/// thread from shared memory, no atomics there: the author's
/// `ByteAddressBuffer`/`Load4` form and embedded root signature are not
/// taken by Wine's own compiler (vkd3d-shader, `D3DCOMPILER_DLL=`); under Wine
/// Microsoft's is loaded. Whether Wine's takes the shared memory and
/// the group barrier is not checked. A compile failure turns copies in the
/// card's memory off (`make_card_work`).
/// shortcut: the final mixing is not one-to-one, so a change in one thread's
/// steps changes its hash before that mixing, not certainly after it.

pub(crate) const CARD_COMPARE_WIDE: &str = r#"
cbuffer Span : register(b0) {
    uint first;
    uint skew;
    uint size;
    uint pieces;
    uint out_at;
    uint compare;
};
StructuredBuffer<uint> now : register(t0);
RWStructuredBuffer<uint> hashes : register(u0);
RWStructuredBuffer<uint> differs : register(u1);
groupshared uint4 part[64];
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    uint piece = first + group.x;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) ^ ((t + 1u) * 0x9E3779B1u);
    [loop]
    for (uint at = lo + t * 16u; at < hi; at += 1024u) {
        uint w = at / 4u;
        uint4 v = uint4(now[w], now[w + 1u], now[w + 2u], now[w + 3u]);
        h = (h ^ v) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    // Two rounds in which every word goes into every other.
    h = (h ^ (h >> 16)) * 0x85EBCA6Bu;
    h += h.yzwx;
    h = (h ^ (h >> 13)) * 0xC2B2AE35u;
    h += h.zwxy;
    h ^= h >> 16;
    part[t] = h;
    GroupMemoryBarrierWithGroupSync();
    if (t != 0u || group.x >= pieces) return;
    uint4 all = uint4(0u, 0u, 0u, 0u);
    [loop]
    for (uint i = 0u; i < 64u; i++) {
        all += part[i];
    }
    uint hw = piece * 4u;
    if (compare != 0u) {
        uint4 old = uint4(hashes[hw], hashes[hw + 1u], hashes[hw + 2u], hashes[hw + 3u]);
        differs[(out_at / 4u) + group.x] = any(all != old) ? 1u : 0u;
        if (compare == 2u) {
            hashes[hw] = all.x;
            hashes[hw + 1u] = all.y;
            hashes[hw + 2u] = all.z;
            hashes[hw + 3u] = all.w;
        }
    } else {
        hashes[hw] = all.x;
        hashes[hw + 1u] = all.y;
        hashes[hw + 2u] = all.z;
        hashes[hw + 3u] = all.w;
    }
}
"#;

/// Whether the pieces a flight's compare flags come down to the PC inside
/// the flight itself: with [`late`].
///
/// With the relay the thread that lands flights fetched the flagged pieces
/// with a list of its own on the host's queue, the one the submitting
/// thread keeps filling: the fetch ran behind every flight sent meanwhile.
/// Measured on an RTX 3070 Laptop: 140.9 ms a frame of that thread waiting
/// for fetches, for 63 pieces (3.2 MB) in about five fetches, some 28 ms a
/// fetch spent queued behind newer flights; and the submitting thread
/// waited 81.7 ms a frame in "title memory read" settles for that thread.
///
/// So the compare's list does the fetch: right behind the
/// compare, [`CARD_FETCH`] copies each piece it flagged into a slot of a
/// buffer in the PC's memory ([`CardInflight`]), so when the flight's fence
/// is reached its bytes are there, and the landing merges them
/// (`Shadow::card_merge_relay`) with no list, signal or wait of its own.
/// The merge's "fetched after" is the flight's own send number
/// (`CardPlan::sent_as`): see [`Host::relay_card_back`] for why that is
/// exact and when a landing falls back to the old fetch.
///
/// One run (RTX 5090, fetching inside flights): 1,446 pieces (89 MB) a frame merged with no
/// fetch of their own, none fetched the old way, none overflowing the
/// slots; the relay's waits for fetches went from 78.8 ms a frame (in an earlier run) to
/// 0, the settles for title memory read from 77 to 44 ms a frame, the frame
/// from 255-310 ms to 210-232 ms, the picture right. What it costs where
/// nothing is flagged: one dispatch of one group per compared piece, behind
/// the compare in the same list, that writes the piece's table entry.
fn inflight_fetch() -> bool {
    late()
}

/// The bytes of the PC's memory pieces fetched inside flights go to
/// ([`inflight_fetch`]): 64 MiB, 1,024 slots ([`inflight_slots`]). A
/// flight whose flagged pieces find no free slot lands the old way.
const INFLIGHT_FETCH_BYTES: u64 = 64 << 20;

/// A slot of [`CARD_FETCH`]: a 64 KiB piece as the compare cuts it, widened
/// to 16 bytes at both ends (one more 16-byte step where the copy does not
/// start at a multiple of 16 in its piece).
pub(crate) const INFLIGHT_SLOT: u64 = (64 << 10) + 16;

/// The slots for `bytes` asked of [`INFLIGHT_FETCH_BYTES`]: one per 64 KiB,
/// rounded down to a power of two (at least 1, at most 2^15: the shader's
/// byte offsets into the slots are 32-bit), so that
/// `ticket % slots` runs on without a jump when the 32-bit ticket wraps
/// (2^32 is a multiple of it; with 1,023 slots it would jump by 4 and two
/// tickets in the air could share a slot). The buffer is `slots` times
/// [`INFLIGHT_SLOT`], a little over `bytes`.
pub(crate) fn inflight_slots(bytes: u64) -> u32 {
    let wanted = (bytes >> 16).clamp(1, 1 << 15);
    1u32 << (63 - wanted.leading_zeros())
}

/// [`CARD_FETCH`]'s table entry for a piece the compare did not flag.
pub(crate) const INFLIGHT_NONE: u32 = 0xffff_ffff;

/// Where piece `i` of `span` starts in its [`CARD_FETCH`] slot, as an
/// offset of the copy: the compare's lower bound of the piece, widened down
/// to 16 bytes ([`CARD_COMPARE_WIDE`], before clamping to the declared range).
/// What `Shadow::card_piece` gives for the piece lies at or above it, and
/// within [`INFLIGHT_SLOT`] of it.
pub(crate) fn inflight_piece_from(span: &crate::shadow::CardSpan, i: u32) -> usize {
    let lo = (span.first + i) as usize * 65536;
    let lo = lo.saturating_sub(span.skew as usize);
    lo & !15
}

/// Whether the ticket `k` of [`CARD_FETCH`]'s counter gets a slot, with
/// every ticket below `floor` landed and `slots` slots: the slot is
/// `k % slots`. The tickets of flights still in the air are at or above
/// `floor` (they are taken in the order the compares run, which is the
/// line's: two compares on different host queues are ordered by a wait,
/// [`meet`]; and flights land in the line's order), so two that get a
/// slot are fewer than `slots` apart and never share one. The arithmetic
/// of the shader.
pub(crate) fn inflight_gets_slot(k: u32, floor: u32, slots: u32) -> bool {
    k.wrapping_sub(floor) < slots
}

/// The fetch inside a flight ([`inflight_fetch`]), run in the compare's list
/// right behind the compare of a declared range (a UAV barrier between):
/// one group per piece (looping where a range has more than 65,535); where
/// `differs` flags the piece, its first thread takes a ticket of the
/// counter (`table`'s dword 0) and, if [`inflight_gets_slot`], the group
/// copies the piece, cut and widened as the compare hashes it, into slot
/// `ticket % slots` of `fetched`. Every piece's entry in `table` (dword 1 +
/// its dword in `differs`) is written: the ticket, also one that got no
/// slot (the landing repeats the test with the plan's `landed`), or
/// [`INFLIGHT_NONE`].
/// Written as [`CARD_COMPARE_WIDE`] is (structured buffers of dwords, the root
/// signature [`card_fetch_root_signature`]'s), not as the author's
/// `ByteAddressBuffer` form with an embedded root signature, which Wine's
/// own compiler does not take.
pub(crate) const CARD_FETCH: &str = r#"
#define SLOT 65552u
#define NONE 0xffffffffu
cbuffer Span : register(b0) {
    uint first;    // the first piece
    uint skew;     // where the copy starts in its piece 0
    uint size;     // the copy's buffer, in bytes (a multiple of 64 KiB)
    uint pieces;
    uint out_at;   // the first piece's dword in `differs`, in bytes
    uint landed;   // every ticket below it is landed
    uint slots;    // slots of `fetched`
    uint groups;   // groups dispatched
};
StructuredBuffer<uint> now : register(t0);
RWStructuredBuffer<uint> differs : register(u0);
RWStructuredBuffer<uint> table : register(u1);
RWStructuredBuffer<uint> fetched : register(u2);
groupshared uint ticket;
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    [loop]
    for (uint i = group.x; i < pieces; i += groups) {
        if (t == 0u) {
            uint entry = NONE;
            if (differs[(out_at / 4u) + i] != 0u) {
                uint k;
                InterlockedAdd(table[0], 1u, k);
                entry = k;
            }
            table[1u + (out_at / 4u) + i] = entry;
            ticket = entry;
        }
        GroupMemoryBarrierWithGroupSync();
        uint k = ticket;
        GroupMemoryBarrierWithGroupSync();
        if (k != NONE && (k - landed) < slots) {
            uint piece = first + i;
            uint lo = piece * 65536u;
            lo = lo > skew ? lo - skew : 0u;
            uint hi = min((piece + 1u) * 65536u - skew, size);
            lo = lo & ~15u;
            hi = (hi + 15u) & ~15u;
            uint into = (k % slots) * (SLOT / 4u);
            [loop]
            for (uint at = lo + t * 16u; at < hi; at += 1024u) {
                uint w = at / 4u;
                uint d = into + (at - lo) / 4u;
                fetched[d] = now[w];
                fetched[d + 1u] = now[w + 1u];
                fetched[d + 2u] = now[w + 2u];
                fetched[d + 3u] = now[w + 3u];
            }
        }
    }
}
"#;

/// Since the last frame-rate line, of our own passes over copies in the
/// card's memory: hash passes after ranges were sent up, the pieces they
/// hashed, and compare passes after the lists.
static CARD_PASSES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// One declared range of a copy in the card's memory, in a submission.
struct CardRange {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    /// As declared (title addresses), for the statistics.
    declared: (usize, usize),
    span: crate::shadow::CardSpan,
    /// Its first piece's dword in the compare's results.
    at: u32,
    /// Whether the card compares it; else every piece is fetched.
    compared: bool,
}

/// Which [`CardWork`] pool a list in [`CardPlan::lists`] belongs to.
#[derive(Clone, Copy)]
enum CardListKind {
    Sync,
    CheckDirect,
    CheckCompute,
}

/// What a submission does for copies in the card's memory.
struct CardPlan {
    ranges: Vec<CardRange>,
    /// The compare, run after the submission's lists.
    check: Option<ID3D12CommandList>,
    /// The copies whose card side was brought up to date, alive until the
    /// submission has run.
    _synced: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    /// The lists of ours the plan recorded (which pool each belongs to, and the
    /// list), given back by `Host::card_done`.
    lists: Vec<(CardListKind, Prelude)>,
    /// With [`late`], the number of this plan's send of changed ranges
    /// (`QUEUE_ORDER`); else 0.
    sent_as: u64,
    /// Whether the compare's list fetches the flagged pieces itself
    /// ([`inflight_fetch`]): every compared range has its [`CARD_FETCH`].
    inflight: bool,
    /// The `CardInflight::landed` its [`CARD_FETCH`] was told: which of its
    /// tickets got a slot ([`inflight_gets_slot`]).
    inflight_landed: u32,
}

/// What made a copy or fill step (`Step::Copy`, `Step::Fill`), for the
/// steps' counts (`crate::safecopy::steps_line`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StepFrom {
    /// The title's buffer-region copy (`list.rs`, `copy_buffer_region`).
    CopyRegion,
    /// The title's copy of a whole buffer (`list.rs`, `copy_resource`).
    CopyResource,
    /// A constant buffer view in a descriptor table (`draw.rs`).
    FillTable,
    /// A root constant buffer view not on 256 bytes (`draw.rs`,
    /// `root_view`).
    FillRoot,
    /// A block the list handed out to the title (`draw.rs`,
    /// `upload_view`).
    FillUpload,
    /// A texture copy's source footprint in a buffer (`list.rs`).
    FillFootprint,
}

impl StepFrom {
    #[cfg(feature = "diagnostics")]
    pub(crate) const N: usize = 6;
    #[cfg(feature = "diagnostics")]
    pub(crate) const ALL: [StepFrom; Self::N] =
        [Self::CopyRegion, Self::CopyResource, Self::FillTable, Self::FillRoot, Self::FillUpload, Self::FillFootprint];

    #[cfg(feature = "diagnostics")]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::CopyRegion => "title buffer-region copies",
            Self::CopyResource => "title whole-buffer copies",
            Self::FillTable => "fills for table constant views",
            Self::FillRoot => "fills for root constant views not on 256 bytes",
            Self::FillUpload => "fills of upload blocks",
            Self::FillFootprint => "fills of texture copy footprints",
        }
    }
}

/// One piece of submission-time work, in recorded order.
enum Step {
    /// A copy into title memory (destination, source, bytes, what made
    /// it): the title's buffer copies, which later refreshes must see.
    Copy(usize, usize, usize, StepFrom),
    /// A copy of title memory into the list's own upload memory
    /// (destination, source, bytes, what made it).
    Fill(usize, usize, usize, StepFrom),
    /// Brings a range (address, bytes) of a buffer's host copy up to date:
    /// once per submission, whichever lists ask, until a `Copy` or `Run`
    /// intervenes. With who asked (diagnostics, `crate::askwhy`).
    Refresh(std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask),
    /// Work that may write title memory.
    Run(Box<dyn Fn() + Send>),
    /// Work that writes host memory only.
    Host(Box<dyn Fn() + Send>),
    /// Work that writes host memory only, reading title memory `(address, bytes)`.
    HostRead(usize, usize, Box<dyn Fn() + Send>),
    /// Shaders write a range (address, bytes) of a buffer's host copy.
    GpuWrite(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    /// Brings exactly a range (address, bytes) of a buffer's host copy up
    /// to date, copied whole from title memory with nothing asked of the
    /// guards: a root view read by the engine's size (`crate::rootsize`).
    /// The checks of submissions sent ahead ([`late`]) take it as a read of
    /// title memory, as they take a `Refresh`; it is never done on the card
    /// behind the flights ([`plan_card_order`]).
    Exact(std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask),
    /// A batch of refreshes recorded as one step, the batch shared with
    /// whoever else holds it ([`HostList::defer_refresh_shared`]): no ask's
    /// key goes into `Deferred::refreshed` and no host copy's count moves
    /// while the title records. At the submission's start it becomes the
    /// `Refresh` steps [`HostList::defer_refresh_many`] would have recorded
    /// for the same batch at its place ([`Deferred::expand_shared`]), so
    /// every reader after that sees only those.
    #[allow(
        dead_code,
        reason = "recorded once draw.rs's heap pass switches over (a later change)"
    )]
    RefreshShared(SharedRefreshes),
}

/// A batch of refresh asks (host copy, address, bytes, who asked) recorded
/// as one [`Step::RefreshShared`].
pub(crate) type SharedRefreshes =
    std::sync::Arc<[(std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask)]>;

/// What a step is to the refreshes' bookkeeping: [`expand_shared_steps`]
/// and [`ask_once_spans`] read steps through it (`Step`, and the tests'
/// steps with no host copy behind them).
trait RefreshStep: Sized {
    /// What a refresh brings up to date (a host copy).
    type HostCopy: Clone;
    /// Its key in `Deferred::refreshed` (a host copy's pointer).
    fn copy_key(copy: &Self::HostCopy) -> usize;
    /// Whether the write watch does not see its memory.
    fn copy_unwatched(copy: &Self::HostCopy) -> bool;
    /// The plain refresh step of `len` bytes at `address`.
    fn refresh(copy: Self::HostCopy, address: usize, len: usize, ask: Ask) -> Self;
    fn view(&self) -> StepView<'_, Self::HostCopy>;
}

/// A step as [`RefreshStep::view`] shows it.
enum StepView<'a, C> {
    /// Empties `Deferred::refreshed` where it is recorded (a title copy,
    /// work that may write title memory).
    Boundary,
    Refresh(&'a C, usize, usize),
    Exact(&'a C, usize, usize),
    Shared(&'a [(C, usize, usize, Ask)]),
    /// Leaves `refreshed` as it is.
    Other,
}

impl RefreshStep for Step {
    type HostCopy = std::sync::Arc<crate::shadow::Shadow>;

    fn copy_key(copy: &Self::HostCopy) -> usize {
        std::sync::Arc::as_ptr(copy) as usize
    }

    fn copy_unwatched(copy: &Self::HostCopy) -> bool {
        copy.unwatched()
    }

    fn refresh(copy: Self::HostCopy, address: usize, len: usize, ask: Ask) -> Self {
        Step::Refresh(copy, address, len, ask)
    }

    fn view(&self) -> StepView<'_, Self::HostCopy> {
        match self {
            // Exactly the steps whose recording empties `refreshed`
            // ([`HostList::defer_copy`], [`HostList::defer`]).
            Step::Copy(..) | Step::Run(_) => StepView::Boundary,
            Step::Refresh(copy, address, len, _) => StepView::Refresh(copy, *address, *len),
            Step::Exact(copy, address, len, _) => StepView::Exact(copy, *address, *len),
            Step::RefreshShared(asks) => StepView::Shared(asks),
            Step::Fill(..) | Step::Host(_) | Step::HostRead(..) | Step::GpuWrite(..) => {
                StepView::Other
            }
        }
    }
}

/// `Deferred::refreshed`'s key of an exact refresh: apart from a plain
/// refresh of the same range ([`HostList::defer_exact`]).
const fn exact_key(copy: usize, address: usize, len: usize) -> (usize, usize, usize) {
    (copy, address, len | 1 << 63)
}

/// Makes every shared batch in `steps` ([`Step::RefreshShared`]) the
/// `Refresh` steps [`HostList::defer_refresh_many`] would have recorded for
/// it at its place, and `refreshed` the set it would have left: the steps
/// from the last boundary before the first batch on are played again
/// against a set emptied there, as the recording would have kept it. A
/// plain refresh recorded after a batch of the same range was not
/// deduplicated against it then, and is dropped here; with no batch,
/// nothing changes.
fn expand_shared_steps<S: RefreshStep>(
    steps: &mut Vec<S>,
    refreshed: &mut FastSet<(usize, usize, usize)>,
) {
    let Some(first) = steps
        .iter()
        .position(|s| matches!(s.view(), StepView::Shared(_)))
    else {
        return;
    };
    let from = steps[..first]
        .iter()
        .rposition(|s| matches!(s.view(), StepView::Boundary))
        .map_or(0, |at| at + 1);
    let tail = steps.split_off(from);
    refreshed.clear();
    steps.reserve(tail.len());
    for step in tail {
        let keep = match step.view() {
            StepView::Boundary => {
                refreshed.clear();
                true
            }
            StepView::Refresh(copy, address, len) => {
                refreshed.insert((S::copy_key(copy), address, len))
            }
            StepView::Exact(copy, address, len) => {
                refreshed.insert(exact_key(S::copy_key(copy), address, len))
            }
            StepView::Shared(asks) => {
                refreshed.reserve(asks.len());
                for (copy, address, len, ask) in asks {
                    record_refresh_step(
                        refreshed,
                        steps,
                        S::copy_key(copy),
                        copy,
                        *address,
                        *len,
                        *ask,
                        S::refresh,
                    );
                }
                false
            }
            StepView::Other => true,
        };
        if keep {
            steps.push(step);
        }
    }
}

/// AskOnce: into `spans`, per watched host copy, the span of the ranges
/// `steps` refresh (`Refresh` steps, and the asks of shared batches read
/// in place: a duplicate widens no span).
fn ask_once_spans<S: RefreshStep>(steps: &[S], spans: &mut FastMap<usize, (usize, usize)>) {
    let mut add = |copy: &S::HostCopy, address: usize, len: usize| {
        if S::copy_unwatched(copy) {
            return;
        }
        let span = spans
            .entry(S::copy_key(copy))
            .or_insert((address, address + len));
        *span = (span.0.min(address), span.1.max(address + len));
    };
    for step in steps {
        match step.view() {
            StepView::Refresh(copy, address, len) => add(copy, address, len),
            StepView::Shared(asks) => {
                for (copy, address, len, _) in asks {
                    add(copy, *address, *len);
                }
            }
            StepView::Boundary | StepView::Exact(..) | StepView::Other => {}
        }
    }
}

/// What a list does on the CPU when it is submitted: copies between host
/// memory regions (title buffers, upload buffers and buffer copies), and
/// the upload buffers its GPU commands read, kept until the list is reset.
#[derive(Default)]
struct Deferred {
    /// Destination, source, bytes.
    copies: Vec<Step>,
    uploads: Vec<ID3D12Resource>,
    /// The bytes of `uploads` (counted in [`ALIVE`] while they are held).
    upload_bytes: u64,
    /// Host objects the list's commands name (pipelines, root signatures,
    /// descriptor heaps): the title may release its objects before it
    /// submits the list.
    kept: Vec<windows::core::IUnknown>,
    /// The objects of `kept`, by interface pointer: each is kept once
    /// however often the list's commands name it.
    kept_ids: FastSet<usize>,
    /// Host copies whose card buffer is the layer's that the list's commands
    /// read or write, each once, by pointer ([`HostList::hold_copy`]).
    copies_held: FastMap<usize, std::sync::Arc<crate::shadow::Shadow>>,
    /// What else the list's commands need alive until it has run: a DLSS
    /// feature it evaluated (`crate::dlss`).
    held: Vec<Box<dyn std::any::Any + Send>>,
    /// Buffer ranges refreshed since the last title copy (host copy,
    /// address, bytes): refreshing them again would find the same bytes.
    refreshed: FastSet<(usize, usize, usize)>,
    /// Textures the list has used ([`HostList::first_use`]).
    textures: FastSet<usize>,
    /// Bottom-of-pipe writes, done once the list has run: address, what,
    /// bytes.
    writes: Vec<(usize, crate::queue::Written, usize)>,
    /// Textures read back (texture to buffer copies), done once the list
    /// has run: the host buffer the list copies the texels into, the title
    /// memory they go to, the bytes of a row, the rows, the title's row
    /// pitch.
    backs: Vec<(ID3D12Resource, usize, [usize; 3])>,
    /// For `crate::copyback`: the textures the list moved into a write
    /// state, by resource, with their host copies.
    wrote: FastMap<usize, std::sync::Arc<crate::resource::HostTexture>>,
    /// For `crate::copyback`: the copies into textures' readback buffers
    /// recorded behind the list's submission, counted once it has run.
    texture_backs: Vec<crate::copyback::Back>,
    /// For `crate::copyback`: the ranges of readback objects the list
    /// declared written (copy, start, end), one entry per copy spanning
    /// them.
    readbacks: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    /// For `crate::copyback`: the copies of readback objects recorded
    /// behind the list's submission, landed once it has run.
    readback_backs: Vec<crate::copyback::readbacks::Back>,
    /// Whether the indirect-work budget is zeroed for this recording (a
    /// step on the CPU, or in the list for the card's copy).
    budget_zeroed: bool,
    /// The bytes of the indirect scratch buffer the clamps of this
    /// recording wrote, from its start ([`HostList::indirect_slot`]).
    indirect_used: u64,
    /// Buffer objects (`crate::bufobj`) the list used while a write lock
    /// on them was open, each once: their bytes go up at its submission.
    open_uses: Vec<std::sync::Arc<crate::bufobj::Object>>,
    /// Fills of table constant views done at the list's close instead of
    /// as steps (`crate::fillclose`).
    at_close: crate::fillclose::AtClose,
    /// Diagnostics: the constants the list reads in the heap view, and
    /// their bytes at its submission (`crate::constcheck`).
    #[cfg(feature = "diagnostics")]
    heap_constants: crate::constcheck::Held,
    /// Diagnostics, with the fed heap's check: the ranges of the fed heap
    /// the list's binds read, compared at its submission with what went up
    /// (`crate::heapfeed::Reads`).
    #[cfg(feature = "diagnostics")]
    fed_reads: crate::heapfeed::Reads,
    /// The list ends at a bottom-of-pipe value write that a queue may wait
    /// for (`crate::list`'s cut at such a write): its submission signals
    /// the host queue's fence right behind it ([`Host::submit`]).
    ends_at_write: bool,
    /// `copies` holds a [`Step::RefreshShared`] not yet expanded
    /// ([`Deferred::expand_shared`]).
    shared_refreshes: bool,
}

impl Deferred {
    /// Makes the list's shared refresh batches the `Refresh` steps
    /// [`HostList::defer_refresh_many`] would have recorded
    /// ([`expand_shared_steps`]); nothing to do without one.
    fn expand_shared(&mut self) {
        if std::mem::take(&mut self.shared_refreshes) {
            expand_shared_steps(&mut self.copies, &mut self.refreshed);
        }
    }

    /// Holds `buffer` (`size` bytes of upload memory) until the list is
    /// reset.
    fn hold_upload(&mut self, buffer: ID3D12Resource, size: u64) {
        ALIVE[6].fetch_add(1, Ordering::Relaxed);
        ALIVE[7].fetch_add(size, Ordering::Relaxed);
        self.upload_bytes += size;
        self.uploads.push(buffer);
    }
}

impl Deferred {
    /// What dropping it and taking a new one did, keeping the containers'
    /// capacity ([`Reuse`]): the counts of [`Drop`] first, then each field
    /// in the order of its declaration, the order they were dropped in.
    fn clear(&mut self) {
        let Deferred {
            copies,
            uploads,
            upload_bytes,
            kept,
            kept_ids,
            copies_held,
            held,
            refreshed,
            textures,
            writes,
            backs,
            wrote,
            texture_backs,
            readbacks,
            readback_backs,
            budget_zeroed,
            indirect_used,
            open_uses,
            at_close,
            #[cfg(feature = "diagnostics")]
            heap_constants,
            #[cfg(feature = "diagnostics")]
            fed_reads,
            ends_at_write,
            shared_refreshes,
        } = self;
        ALIVE[6].fetch_sub(uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(*upload_bytes, Ordering::Relaxed);
        copies.reuse();
        uploads.reuse();
        *upload_bytes = 0;
        kept.reuse();
        kept_ids.reuse();
        copies_held.reuse();
        held.reuse();
        refreshed.reuse();
        textures.reuse();
        writes.reuse();
        backs.reuse();
        wrote.reuse();
        texture_backs.reuse();
        readbacks.reuse();
        readback_backs.reuse();
        *budget_zeroed = false;
        *indirect_used = 0;
        open_uses.reuse();
        at_close.reuse();
        #[cfg(feature = "diagnostics")]
        heap_constants.reuse();
        #[cfg(feature = "diagnostics")]
        fed_reads.reuse();
        *ends_at_write = false;
        *shared_refreshes = false;
    }
}

/// The most bytes of capacity one container of a list's ([`Deferred`],
/// `crate::draw::State`) keeps across the list's reset; one that grew
/// past it is let go and starts empty, as every one did before. A list's
/// reset dropped every container, and each recording grew them again
/// (a run's profile: heap allocation 6% of the recording threads'
/// samples, with the vectors' and maps' growth among it). The bound keeps
/// one large recording from holding its memory for the run on a host list
/// that later records little (host lists move between the title's lists
/// through `crate::list`'s idle ones; rtoff1 had 887 alive), and bounds
/// what clearing a map costs (it walks the map's whole capacity). Not
/// measured: how large lists' containers grow.
pub(crate) const KEEP_BYTES: usize = 256 << 10;

/// The per-list maps' and sets' hasher: their keys are pointers,
/// addresses and small numbers the layer makes, each mixed once
/// (`crate::descriptor::stage::KeyHasher`) in place of SipHash.
pub(crate) type FastHash = std::hash::BuildHasherDefault<crate::descriptor::stage::KeyHasher>;
pub(crate) type FastMap<K, V> = std::collections::HashMap<K, V, FastHash>;
pub(crate) type FastSet<K> = std::collections::HashSet<K, FastHash>;

/// Emptied for the next use, with its capacity kept up to [`KEEP_BYTES`].
/// The elements are dropped in the same order either way.
pub(crate) trait Reuse {
    fn reuse(&mut self);
}

impl<T> Reuse for Vec<T> {
    fn reuse(&mut self) {
        if self.capacity().saturating_mul(std::mem::size_of::<T>()) > KEEP_BYTES {
            *self = Vec::new();
        } else {
            self.clear();
        }
    }
}

impl<K, V, S: Default> Reuse for std::collections::HashMap<K, V, S> {
    fn reuse(&mut self) {
        if self.capacity().saturating_mul(std::mem::size_of::<(K, V)>()) > KEEP_BYTES {
            *self = Self::default();
        } else {
            self.clear();
        }
    }
}

impl<K, S: Default> Reuse for std::collections::HashSet<K, S> {
    fn reuse(&mut self) {
        if self.capacity().saturating_mul(std::mem::size_of::<K>()) > KEEP_BYTES {
            *self = Self::default();
        } else {
            self.clear();
        }
    }
}

impl Drop for Deferred {
    fn drop(&mut self) {
        ALIVE[6].fetch_sub(self.uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(self.upload_bytes, Ordering::Relaxed);
    }
}

/// Whether a queue's submissions go to the card without a wait for each:
/// always but in the timing run (`LARP_GPU_TIMING`, which waits for
/// every list on its own).
///
/// Every submission was prepared, sent, waited for and copied back before
/// the next one was looked at, so the card stood idle while we prepared
/// and we stood idle while it ran: in one run a frame of 446 ms is 134 ms of
/// preparing, 194 ms of waiting and 78 ms of copying back, one after the
/// other, on the one thread that submits.
///
/// So a queue's submission is sent and joins a line of "flights"
/// ([`Flight`]); the thread goes on to the next one while the card runs.
/// A thread of its own ([`relay_worker`]) lands flights as soon as the
/// card has run them, in the order they were sent and without the
/// submission lock: it fetches and merges what their shaders wrote to
/// copies in the card's memory, compares and merges the other copies,
/// frees the flights' ranges, and then does their read-backs, their
/// bottom-of-pipe writes and the fence signals behind them, in the line's
/// order. The submitting thread meanwhile prepares and sends the next
/// submissions. Where the title, or our own preparing, can observe what
/// the flights do, [`Host::settle`] waits until that thread has landed
/// what is in the air. Those points, exactly:
///
/// 1. a synchronous submission of ours ([`Host::execute`]): a read-back or
///    map of a texture, a clear or upload run at once;
/// 2. the next submission reads title memory that a flight's shaders may
///    write: a title buffer copy, a fill of upload memory, a texture's
///    memory, any step that runs code of ours on title memory
///    ([`late_blocked`]); a read that runs no code of ours waits only
///    until the flights that declared that memory have landed, not for
///    everything in the air (the walls of the first room were found drawn
///    in every run with this and in fewer than half without it);
/// 3. the next submission refreshes a range of a host copy that a flight's
///    shaders may write, the title wrote a page of it since it was last
///    copied, and the bytes the title changed cannot be put in beside the
///    flights' writes ([`stale_under_flights`], below);
/// 4. a queue stands at a wait for a memory value that no flight's
///    bottom-of-pipe write is known to satisfy, at an address a flight may
///    write ([`late_met`]);
/// 5. the title blocks on a fence without an event;
/// 6. the flights hold [`LATE_MOST`] host lists: it waits until there are
///    fewer, not until there are none.
///
/// What the title is told (bottom-of-pipe writes, fence values) is told
/// when the card has really run the work, later than before and never
/// earlier; a fence signalled on a queue while flights are in the air is
/// set behind them. A wait for a memory value that a flight's
/// bottom-of-pipe write satisfies counts as met: the waiting part goes to
/// the card behind the fence signal right after the list that ends at the
/// write (the flight's own signal for a write no wait had named when it
/// was recorded), which is the order the wait asks for.
///
/// With every settle done on the thread that holds the submission lock
/// (wait for everything in the air, copy back with the card standing, only
/// then go on preparing) the frame stayed a relay: the card worked about
/// 242 ms of it and one thread prepared, waited and copied back for about
/// 220. What makes landing on another thread safe is in
/// `crate::shadow`'s notes on the relay (ranges counted per flight; a merge that never
/// stores into memory the card may be writing; sends to card copies
/// numbered) and here: flights land in the order of [`LINE`] by one
/// thread, so a later flight's results never reach title memory before an
/// earlier flight's; the compare on the card stores the hash it made, so
/// each flight's compare flags exactly what changed since the compare
/// before it, however late the pieces are fetched; the fetch goes to the
/// queue under [`QUEUE_ORDER`], which says which sends of title bytes the
/// card had received when it ran.
///
/// Where the title wrote a page that lies in a range a flight's shaders
/// may write, the bytes the title changed are found (the page as it is now
/// against what the copy held when the flight was prepared) and put into
/// the copy, and only those: what the flight's shaders write beside them
/// stays (`Shadow::merge_under_writes`). The flights are settled for it
/// only where that cannot be done: memory that is not write-watched, or a
/// copy in the card's memory with more changed runs than a submission
/// should send up one by one. Settling there instead settled the flights
/// five times a frame of twelve in one run, each time with the card's work
/// still to wait for: 172 ms a frame of waiting were left of 200. What
/// differs from settling first: a byte both the title and a flight's
/// shader wrote is the title's if the shader wrote it first, the shader's
/// if it wrote it afterwards; settled first it was always the shader's.
/// The title writing a byte a shader of its own is writing is a race on
/// the console too.
///
/// The present is no point where flights are settled either. The copy to
/// the back buffer is sent as a flight of its own (`Host::execute_own`, a
/// list of its own for each present in the air) and the swap chain is told
/// to present behind it; the queue's call returns, and the card finishes
/// the frame while the title records the next one. What is left out with
/// it: the look whether the presented frame is black (diagnostics; it
/// reads the frame back at once). A frame that is saved or listed is
/// presented the old way. Once every second and a half a submission
/// settles the flights all the same, for the sweep that lets idle host
/// objects go (it needs nothing in the air).
///
/// What it assumes beyond today: memory the title rewrites between two of
/// its submissions, without waiting for the first, may be seen by the
/// first's shaders (as on the console, where the card reads title memory
/// when it runs, not when the list is submitted).
pub(crate) fn late() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_GPU_TIMING").is_none())
}

/// Told when something joins [`LINE`], for the thread that lands flights
/// ([`late`]); [`LINE_MOVED`] stays the word for the thread that looks at
/// what queues hold.
static RELAY_MOVED: std::sync::Condvar = std::sync::Condvar::new();

/// Told when flights have landed ([`late`]): who waits for that looks
/// again, and the lander ([`lander`]) takes their lists.
static LINE_LANDED: std::sync::Condvar = std::sync::Condvar::new();

/// With [`late`], the order of what we put on the queue: the number of
/// sends of changed ranges to copies in the card's memory so far
/// (`Host::card_before`). Held from the taking of the ranges until their
/// list is on the queue, and while a fetch of pieces goes to the queue: a
/// fetch sent with the count at N ran behind sends 1..N and ahead of every
/// later one.
static QUEUE_ORDER: Mutex<u64> = Mutex::new(0);

/// The relay's last fetch of card copies' pieces on the graphics queue
/// ([`Host::relay_card_back`]): its fence, the value signalled behind it,
/// and the value the compute queue was last told to wait for
/// ([`Host::behind_fetch`]). Set and read with [`QUEUE_ORDER`] held.
struct FetchMark {
    fence: ID3D12Fence,
    value: u64,
    told: u64,
}
// SAFETY: a D3D12 fence (free-threaded).
unsafe impl Send for FetchMark {}
static RELAY_FETCH: Mutex<Option<FetchMark>> = Mutex::new(None);

/// Since the last frame-rate line, of the thread that lands flights
/// ([`late`]): landings, flights landed, microseconds it waited for the
/// card with nothing to land, microseconds it waited for fetches of card
/// copies' pieces, microseconds of landing in all.
static RELAY_STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Since the last frame-rate line, with [`inflight_fetch`]: pieces merged
/// from the slots their flights fetched them to, their bytes, landings that
/// went the old way because a plan's pieces overflowed the slots, and
/// landings that fetched the old way (for any reason, overflow too).
static INFLIGHT_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// After a fetch the old way taken with the queue's count at `after`, for
/// plans whose highest send is `landed`: up to which send the notes of
/// sends to card copies may go (`crate::shadow::relay_fetched`).
///
/// Without [`inflight_fetch`] every later merge is of a later fetch, whose
/// count is `after` or more: notes up to `after` are of no use, as before.
/// With it, a flight still in the air, sent before the fetch, merges its
/// own slot with "fetched after" its own send, which may be below `after`:
/// it needs the notes of the sends between, or it takes the title's bytes
/// that went up in them for its shaders' writes and puts its older card
/// bytes over them. (Flights 5, 6, 7 in the air; 5 lands the old way with
/// the count at 7; a title byte went up in send 7 into a piece 6's shaders
/// write; 6 lands from its slot, which holds that byte from before send 7.)
/// So the mark goes only to the landed plans' highest send: every flight
/// still to land was sent after it, and every later fetch the old way
/// takes a count at least that high. (`CardInflight::brought` is another
/// matter: the card's bytes the fetch put in the CPU's side, not the
/// title's.)
pub(crate) fn fallback_fetched_mark(inflight: bool, after: u64, landed: Option<u64>) -> u64 {
    match (inflight, landed) {
        (false, _) => after,
        (true, Some(landed)) => landed.min(after),
        (true, None) => 0,
    }
}

/// The landed mark of [`CARD_FETCH`]'s tickets after ticket `k` landed: one
/// past `k` if that is ahead of `landed`, in wrapping order (tickets in the
/// air are always within 2^31 of the mark), else `landed`.
pub(crate) fn inflight_raise(landed: u32, k: u32) -> u32 {
    let next = k.wrapping_add(1);
    if (next.wrapping_sub(landed) as i32) > 0 { next } else { landed }
}

/// With [`inflight_fetch`], after a landing merged (either way): the tickets
/// these plans' fetches took are landed, and their slots may be written
/// over. Plans land in the line's order and tickets are taken in the
/// order the compares run (a UAV barrier opens every compare's list, and
/// two compares on different host queues are ordered by a wait, [`meet`]),
/// which is the line's, so every ticket of a plan in the air is ahead of
/// these.
///
/// The counter is never reset and wraps after 2^32 tickets: the mark is
/// raised in wrapping order ([`inflight_raise`]), and the slots are a power
/// of two, so `k % slots` runs on across the wrap. shortcut: ticket
/// 0xffff_ffff reads as [`INFLIGHT_NONE`]; a flagged piece that draws it
/// copies nothing and its landing goes the old way, once every 2^32.
fn inflight_tickets_landed(plans: &[&CardPlan]) {
    let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(work) = work.as_mut() else {
        return;
    };
    let dwords = (work.differs.2 / 4) as usize;
    let Some(inflight) = work.inflight.as_mut() else {
        return;
    };
    // SAFETY: the mapping of the tickets; these plans' fetches have run.
    let table = unsafe { std::slice::from_raw_parts((inflight.table.1 as *const u32).add(1), dwords) };
    for plan in plans.iter().filter(|p| p.inflight) {
        for r in plan.ranges.iter().filter(|r| r.compared) {
            for p in 0..r.span.pieces {
                if let Some(&k) = table.get((r.at + p) as usize)
                    && k != INFLIGHT_NONE
                {
                    inflight.landed = inflight_raise(inflight.landed, k);
                }
            }
        }
    }
    // Every flight still to land was sent after these: what fetches the old
    // way brought up to them concerns none of them.
    if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
        inflight.brought.retain(|b| b.3 > last);
    }
}

/// Of the line's things in order (a flight: its host queue and the value
/// signalled on that queue's fence behind it; a write or a signal behind a
/// flight: `None`): how many, from the front, can be landed when the card
/// has reached `completed` on each queue's fence: everything ahead of the
/// first flight it has not run. A later flight never lands before an
/// earlier one, whichever queue each ran on, and what follows a flight (its
/// bottom-of-pipe writes, signals) never before the flight.
fn landable(line: &[Option<(usize, u64)>], completed: [u64; 2]) -> usize {
    line.iter().position(|f| f.is_some_and(|(q, f)| f > completed[q])).unwrap_or(line.len())
}

/// For one plan of copies in the card's memory, with [`late`]: `flags`
/// holds, for every piece of every range of the plan, the copy, the
/// piece's number in the copy and whether the compare flagged it there (or
/// did not run). The pieces to fetch, under whichever range: all of them
/// flagged under any. Two ranges of a plan may hold parts of the same
/// 64 KiB piece; the compare hashes the whole piece for each and stores
/// the hash, so the second of them may find it stored already and not
/// flag it.
fn flagged_pieces(flags: &[(usize, u32, bool)]) -> std::collections::HashSet<(usize, u32)> {
    flags.iter().filter(|f| f.2).map(|f| (f.0, f.1)).collect()
}

/// The most host lists in the air before the submitting thread waits for
/// fewer (128 stopped the submitting thread twice a frame for 92-103 ms in
/// all while the card stood idle 64-113 ms a frame, in three runs;
/// 32 settled the flights three times a
/// frame in one run and 64 still 1.3-1.7 times in another, with 12,919 tables
/// asked and none refused; watch "tables asked, N refused"): their dynamic
/// descriptor slots, upload
/// memory and scratch chunks are held until then, and a frame's lists held
/// all at once ran the slots out before.
pub(crate) const LATE_MOST: usize = 256;

/// Per host copy, the ranges a submission's shaders may write, as declared
/// (address, end). (`C`, the host copies' type, is another in the tests.)
type Declared<C = crate::shadow::Shadow> = (std::sync::Arc<C>, Vec<(usize, usize)>);

/// Per host copy, ranges (address, end) a submission's card copies wrote
/// from another host copy ([`refresh_late`]), and that copy: kept closed
/// to the copy's refreshes until the submission lands, with nothing put
/// back into title memory from them (the other copy's own flight puts the
/// same bytes there). Until then they count as that other copy's writes
/// in the air.
type Closed<C = crate::shadow::Shadow> = (std::sync::Arc<C>, Vec<(usize, usize)>, std::sync::Arc<C>);

/// A submission's [`Closed`] ranges, from its lists' notes, each once: one
/// note (`len` bytes from `address` of `copy`, from `from`), into `out`
/// ([`sent_ranges`] gives it the lists' notes in order).
fn close<C>(out: &mut Vec<Closed<C>>, copy: &std::sync::Arc<C>, address: usize, len: usize, from: &std::sync::Arc<C>) {
    let range = (address, address + len);
    match out.iter_mut().find(|(c, _, f)| std::sync::Arc::ptr_eq(c, copy) && std::sync::Arc::ptr_eq(f, from)) {
        Some((_, ranges, _)) => {
            if !ranges.contains(&range) {
                ranges.push(range);
            }
        }
        None => out.push((copy.clone(), vec![range], from.clone())),
    }
}

/// What flights' [`Closed`] ranges add to the line: (address, end) and
/// (owner, address, end), the owner the copy the bytes came from.
fn closed_in_line(closed: &[Closed]) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    closed
        .iter()
        .flat_map(|(_, ranges, from)| ranges.iter().map(move |&(a, b)| (std::sync::Arc::as_ptr(from) as usize, a, b)))
}

/// A landed flight's declared ranges released: each declared range of a
/// copy once ([`crate::shadow::Shadow::copy_back_done`]), whether its
/// shaders write it (`back`), its card copies do ([`Closed`]), or both.
///
/// Each submission that declares a range counts once in the copy's
/// flights' counts, however it declares it (`writing` or `closing`, any
/// number of times). The landing released `back` and then each `Closed`
/// group: a range in both (a title buffer copy done on the card,
/// [`copy_late`], whose destination is also a piece of a refresh done on
/// the card, [`refresh_late`]) or in two groups was released twice, and
/// with another flight in the air holding it too, that flight's hold went
/// with it: the range open to refreshes (title bytes over what its
/// shaders write), its bytes taken again for a later snapshot, and with
/// nothing else declared the snapshot given back while that flight was
/// still to be compared with it.
///
/// The pages a flight's card copies wrote from another copy ([`Closed`])
/// keep that copy's bytes, and stay noted current, until the title writes
/// them: where the other copy's bytes were not the title's (bytes of it
/// the write watch did not flag, a merge left with title memory not
/// there), nothing takes the title's again.
///
/// With diagnostics, each range that is no longer held though a flight
/// still in the air declared it is said (`crate::shadow::RACE` 0), and
/// ranges that were released twice are counted (1) either way.
fn release(flight: &Flight) {
    let mut all: Vec<Declared> = flight.back.clone();
    for (shadow, ranges, _) in &flight.closed {
        match all.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
            Some((_, list)) => {
                for range in ranges {
                    if list.contains(range) {
                        let number = flight.number;
                        crate::shadow::race(1, || format!("flight {number}: {range:x?} both written and closed, or closed twice"));
                    } else {
                        list.push(*range);
                    }
                }
            }
            None => all.push((shadow.clone(), ranges.clone())),
        }
    }
    for (shadow, ranges) in &all {
        shadow.copy_back_done(ranges);
    }
    #[cfg(feature = "diagnostics")]
    {
        let open: Vec<(&std::sync::Arc<crate::shadow::Shadow>, (usize, usize))> = all
            .iter()
            .flat_map(|(shadow, ranges)| ranges.iter().map(move |&range| (shadow, range)))
            .filter(|(shadow, range)| !shadow.holds(*range))
            .collect();
        if open.is_empty() {
            return;
        }
        let line = line();
        for (shadow, range) in open {
            let held = line.line.iter().find_map(|item| match item {
                Late::Run(f)
                    if f.back.iter().any(|(s, r)| std::sync::Arc::ptr_eq(s, shadow) && r.contains(&range))
                        || f.closed.iter().any(|(s, r, _)| std::sync::Arc::ptr_eq(s, shadow) && r.contains(&range)) =>
                {
                    Some(f.number)
                }
                _ => None,
            });
            if let Some(later) = held {
                let number = flight.number;
                crate::shadow::race(0, || format!("flight {number} released {range:x?}, which flight {later} in the air declared"));
            }
        }
    }
}

/// What [`Host::submit`] hands back for a submission it sent and did not
/// wait for.
struct Sent {
    /// Its number among the submissions started.
    number: u64,
    /// The host queue its lists went to (`crate::queues`), and the value
    /// signalled on that queue's fence behind them.
    queue: usize,
    fence: u64,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    /// Ranges its card copies wrote from other copies ([`Closed`]).
    closed: Vec<Closed>,
    /// Title memory ranges written by its texture read-backs on landing.
    backs: Vec<(usize, usize)>,
    /// Its bottom-of-pipe writes: address, what, bytes, and the value of
    /// its host queue's fence signalled behind the list that holds the
    /// write (at most `fence`: a list that ends at a write a queue may wait
    /// for ends a group of the submission's lists, [`Host::submit`]).
    writes: Vec<(usize, crate::queue::Written, usize, u64)>,
    /// What its lists touch, for the other host queue's work sent while
    /// it may run (made when first asked for, [`Touches`]).
    touch: Option<Box<Touches>>,
    /// The marks of its lists of the layer's own (`crate::cardzones`).
    layers: Vec<crate::cardzones::Layer>,
    /// How its lists were sent (`crate::cardzones::sent_at`).
    sent_at: crate::cardzones::Sending,
}

/// A submission on the card that has not been waited for ([`late`]): its
/// host lists, taken from the title's (which it may reset meanwhile), and
/// what is to be done once it has run.
struct Flight {
    number: u64,
    /// The host queue its lists run on (`crate::queues`), and the value
    /// signalled on that queue's fence behind them.
    queue: usize,
    fence: u64,
    lists: Vec<crate::list::Detached>,
    order: Vec<usize>,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    closed: Vec<Closed>,
    backs: Vec<(usize, usize)>,
    /// As [`Sent`]'s.
    touch: Option<Box<Touches>>,
    /// As [`Sent`]'s, landed with its lists.
    layers: Vec<crate::cardzones::Layer>,
    /// As [`Sent`]'s.
    sent_at: crate::cardzones::Sending,
}

impl Flight {
    /// What its lists touch ([`Touches`]): made now from the lists it
    /// holds if it was not at its submission.
    fn touched(&self) -> Option<&Touch> {
        touched_later(self.touch.as_deref(), &self.lists, &self.order, crate::list::Detached::host, self.card.as_ref())
    }
}

/// The host lists of `lists` (each's by `host`) in the order `order` names
/// them, a list named twice twice: a submission's lists as it is sent
/// ([`Host::execute_late`]), and as its flight makes what they touch later
/// ([`touched_later`]).
fn in_order<'a, D, L: ?Sized>(lists: &'a [D], order: &[usize], host: impl Fn(&'a D) -> &'a L) -> Vec<&'a L> {
    order.iter().map(|&i| host(&lists[i])).collect()
}

/// [`Flight::touched`]: what `touch` made at the submission, or, if it made
/// nothing then, what it makes now of the same lists in the same order as
/// the submission took them ([`in_order`] of `lists` by `order`) with the
/// same compare `card`. `None` where the flight keeps no [`Touches`].
fn touched_later<'a, D, L: ListNotes + 'a, C: Compared>(
    touch: Option<&'a Touches>,
    lists: &'a [D],
    order: &[usize],
    host: impl Fn(&'a D) -> &'a L,
    card: Option<&C>,
) -> Option<&'a Touch> {
    let touches = touch?;
    if let Some(made) = touches.made.get() {
        return Some(made);
    }
    Some(touches.get(&in_order(lists, order, host), card))
}

/// Whether a host queue whose fence was last signalled `latest` has work
/// the card may run above fence value `floor` ([`Host::flights`]). A queue
/// sent nothing (`latest` 0) has none above any floor.
fn flies(latest: u64, floor: u64) -> bool {
    latest > floor
}

/// [`Host::may_fly`] of a host queue whose fence was last signalled
/// `latest`: whether it has work above `floor` and above what the card has
/// run of it, `done`, which is asked only where `latest` is above `floor`.
fn may_fly_above(latest: u64, floor: u64, done: impl FnOnce() -> u64) -> bool {
    flies(latest, floor) && flies(latest, floor.max(done()))
}

/// Whether a submission on host queue `queue` makes what its lists touch
/// ([`Touches`]) at its submission, to put its lists behind the other
/// queue's flights ([`Host::graphics_lists`], [`Host::compute_lists`]): a
/// compute queue submission always; a graphics queue one if its lists are
/// ours (`own`: its flight keeps no lists to make it from later,
/// [`Flight::touched`]) or a compute flight may still run
/// (`compute_may_fly`, asked only then). Otherwise `graphics_lists` would
/// find no compute flight, and a compute submission that comes while this
/// one is in the air makes it then ([`touched_later`]).
fn touch_now(queue: usize, own: bool, compute_may_fly: impl FnOnce() -> bool) -> bool {
    queue != crate::queues::GRAPHICS || own || compute_may_fly()
}

/// What a submission's own work beside the title's commands did, for the
/// order between the host queues: the title textures its copies of
/// textures read back (`crate::copyback::behind`) took to a copy layout
/// and back (by host copy), and the host copies its fills on the card
/// read.
#[derive(Default)]
struct PreludeNotes {
    moves: Vec<usize>,
    read: Vec<usize>,
}

/// A texture as a submission uses it ([`Touch`]).
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct TexUse {
    /// A list writes it ([`Named`]'s); else the lists only read it or
    /// state its layout.
    write: bool,
    /// The layer takes it to a copy layout and back behind the lists, for
    /// the copy of a texture read back (`crate::copyback::behind`): the
    /// one layout change that is not the title's.
    bracket: bool,
}

/// What a submission's lists and the layer's work in them touch, as far as
/// the layer tracks it: the textures they name and those the layer takes
/// to a copy layout, the ranges of host copies they bring up to date
/// and those their shaders and card copies write, what the layer's copies
/// on the card read, the copies of memory the GPU owns they name, the
/// copies their compare in the card's memory reads, the copies their fills
/// on the card read. What shaders read through views they pick from a heap
/// by a computed index is not in it.
#[derive(Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct Touch {
    textures: FastMap<usize, TexUse>,
    /// By host copy (its pointer): title address ranges, sorted and joined.
    reads: FastMap<usize, Vec<(usize, usize)>>,
    writes: FastMap<usize, Vec<(usize, usize)>>,
    /// What the layer's copies on the card read ([`HostList::card_constants`],
    /// the card copies of [`refresh_late`]).
    steps: FastMap<usize, Vec<(usize, usize)>>,
    /// Copies of memory the GPU owns and buffer objects the lists name
    /// (read or written: not told apart).
    held: FastSet<usize>,
    /// The host copies the compare in the card's memory reads.
    card: FastSet<usize>,
    /// The host copies the fills of [`fill_late`] read in the preludes.
    fills: FastSet<usize>,
    /// The value of its host queue's fence signalled last before its
    /// lists: its marks (the signals behind its groups,
    /// [`Host::send_groups`]) and its fence are above it, and no other
    /// signal of that queue lies between them ([`bracketed`]).
    from: u64,
}

impl Touch {
    /// Of the lists `runs` of a submission, with its compare `card` and
    /// what its own work did, `noted`; `from`, its host queue's fence value
    /// signalled last before its lists.
    fn of<L: ListNotes, C: Compared>(runs: &[&L], card: Option<&C>, noted: &PreludeNotes, from: u64) -> Touch {
        use std::sync::Arc;
        let mut t = Touch { from, ..Touch::default() };
        let add = |to: &mut FastMap<usize, Vec<(usize, usize)>>, shadow: usize, from: usize, end: usize| {
            to.entry(shadow).or_default().push((from, end));
        };
        let key = |copy: &Arc<L::Copy>| Arc::as_ptr(copy) as usize;
        for list in runs {
            list.touched(|what| match what {
                Touched::Texture(key, write) => {
                    t.textures.entry(key).or_insert(TexUse { write: false, bracket: false }).write |= write;
                }
                Touched::Read(shadow, from, end) => add(&mut t.reads, shadow, from, end),
                Touched::Write(shadow, from, end) => add(&mut t.writes, shadow, from, end),
                Touched::Step(shadow, from, end) => add(&mut t.steps, shadow, from, end),
                Touched::Held(key) => {
                    t.held.insert(key);
                }
            });
            list.card_declared(|shadow, address, len| add(&mut t.writes, key(shadow), address, address + len));
            list.card_closed(|shadow, address, len, from| {
                add(&mut t.writes, key(shadow), address, address + len);
                add(&mut t.steps, key(from), address, address + len);
            });
        }
        // The layer's own: a texture taken to a copy layout and back.
        for &key in &noted.moves {
            t.textures.entry(key).or_insert(TexUse { write: false, bracket: false }).bracket = true;
        }
        t.fills.extend(noted.read.iter().copied());
        if let Some(plan) = card {
            t.card.extend(plan.compared());
        }
        for ranges in t.reads.values_mut().chain(t.writes.values_mut()).chain(t.steps.values_mut()) {
            *ranges = crate::shadow::joined(std::mem::take(ranges));
        }
        t
    }

    /// Whether the submission names host copy `shadow` at all.
    fn names(&self, shadow: usize) -> bool {
        self.held.contains(&shadow)
            || self.reads.contains_key(&shadow)
            || self.writes.contains_key(&shadow)
            || self.steps.contains_key(&shadow)
            || self.card.contains(&shadow)
            || self.fills.contains(&shadow)
    }
}

/// What a submission's lists touch ([`Touch`]), made the first time it is
/// asked for: at the submission, where a flight of the other host queue
/// may still run, or later, by a submission of the other queue while this
/// one is in the air ([`Host::flights`]). A graphics queue submission with
/// no compute flight in the air asks nothing of it, and while the compute
/// queue is sent nothing no one ever does: the walk over all its lists and
/// their locks is not made.
///
/// Made later it is the same: it is made from the same lists (a flight
/// holds its host lists, which nothing records into or resets before it
/// has landed, [`lander`]), the same compare in the card's memory (the
/// flight's), and the same notes and fence value, kept here. A flight is
/// asked only while the card has not finished it ([`Host::flights`]).
struct Touches {
    made: OnceLock<Touch>,
    noted: PreludeNotes,
    from: u64,
}

impl Touches {
    fn new(noted: PreludeNotes, from: u64) -> Touches {
        Touches { made: OnceLock::new(), noted, from }
    }

    /// The [`Touch`] of the lists `runs` with the compare `card`: the one
    /// made before if it was.
    fn get<L: ListNotes, C: Compared>(&self, runs: &[&L], card: Option<&C>) -> &Touch {
        self.made.get_or_init(|| Touch::of(runs, card, &self.noted, self.from))
    }
}

/// One thing a list touches as [`Touch::of`] gathers it, host copies by
/// pointer: a texture it names and whether it writes it; a range (address,
/// end) of a host copy it brings up to date, its shaders write, or the
/// layer's copies on the card read; a copy of memory the GPU owns or a
/// buffer object it names.
#[derive(Clone, Copy)]
enum Touched {
    Texture(usize, bool),
    Read(usize, usize, usize),
    Write(usize, usize, usize),
    Step(usize, usize, usize),
    Held(usize),
}

/// What [`Touch::of`], [`declared_writes`] and [`sent_ranges`] read of a
/// submission's list: a [`HostList`] (in the tests, lists of plain
/// values). Each call takes one of the list's locks, alone.
trait ListNotes {
    /// Its host copies' type ([`crate::shadow::Shadow`]).
    type Copy;
    /// What it touches besides its card copies' ranges, one at a time.
    fn touched(&self, f: impl FnMut(Touched));
    /// The ranges its shaders write (`Step::GpuWrite`: copy, address,
    /// bytes), in recorded order.
    fn gpu_writes(&self, f: impl FnMut(&std::sync::Arc<Self::Copy>, usize, usize));
    /// In one take of its deferred work: [`ListNotes::gpu_writes`] to
    /// `gpu`, its textures read back (title memory, [bytes of a row, rows,
    /// row pitch]) to `back`, its bottom-of-pipe writes (address, what,
    /// bytes) to `write`.
    fn deferred_sent(
        &self,
        gpu: impl FnMut(&std::sync::Arc<Self::Copy>, usize, usize),
        back: impl FnMut(usize, [usize; 3]),
        write: impl FnMut(usize, crate::queue::Written, usize),
    );
    /// The ranges its card copies write ([`copy_late`]): copy, address,
    /// bytes.
    fn card_declared(&self, f: impl FnMut(&std::sync::Arc<Self::Copy>, usize, usize));
    /// The ranges its card copies write from another copy
    /// ([`refresh_late`]): copy, address, bytes, the other copy.
    fn card_closed(&self, f: impl FnMut(&std::sync::Arc<Self::Copy>, usize, usize, &std::sync::Arc<Self::Copy>));
}

impl ListNotes for HostList {
    type Copy = crate::shadow::Shadow;

    fn touched(&self, mut f: impl FnMut(Touched)) {
        use std::sync::Arc;
        for (&key, n) in self.named.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            f(Touched::Texture(key, n.write));
        }
        {
            let deferred = self.deferred();
            for step in &deferred.copies {
                match step {
                    Step::Refresh(shadow, address, len, _) | Step::Exact(shadow, address, len, _) => {
                        f(Touched::Read(Arc::as_ptr(shadow) as usize, *address, *address + *len))
                    }
                    Step::GpuWrite(shadow, address, len) => f(Touched::Write(Arc::as_ptr(shadow) as usize, *address, *address + *len)),
                    _ => {}
                }
            }
            for &key in deferred.copies_held.keys() {
                f(Touched::Held(key));
            }
        }
        for &(shadow, from, end) in self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            f(Touched::Step(shadow, from, end));
        }
    }

    fn gpu_writes(&self, mut f: impl FnMut(&std::sync::Arc<Self::Copy>, usize, usize)) {
        for step in &self.deferred().copies {
            if let Step::GpuWrite(shadow, address, len) = step {
                f(shadow, *address, *len);
            }
        }
    }

    fn deferred_sent(
        &self,
        mut gpu: impl FnMut(&std::sync::Arc<Self::Copy>, usize, usize),
        mut back: impl FnMut(usize, [usize; 3]),
        mut write: impl FnMut(usize, crate::queue::Written, usize),
    ) {
        let deferred = self.deferred();
        for step in &deferred.copies {
            if let Step::GpuWrite(shadow, address, len) = step {
                gpu(shadow, *address, *len);
            }
        }
        for &(_, at, shape) in &deferred.backs {
            back(at, shape);
        }
        for &(at, what, bytes) in &deferred.writes {
            write(at, what, bytes);
        }
    }

    fn card_declared(&self, mut f: impl FnMut(&std::sync::Arc<Self::Copy>, usize, usize)) {
        for (shadow, address, len) in self.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            f(shadow, *address, *len);
        }
    }

    fn card_closed(&self, mut f: impl FnMut(&std::sync::Arc<Self::Copy>, usize, usize, &std::sync::Arc<Self::Copy>)) {
        for (copy, address, len, from) in self.card_closed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            f(copy, *address, *len, from);
        }
    }
}

/// The host copies a compare in the card's memory reads, by pointer: a
/// [`CardPlan`]'s (in the tests, a list of them).
trait Compared {
    fn compared(&self) -> impl Iterator<Item = usize>;
}

impl Compared for CardPlan {
    fn compared(&self) -> impl Iterator<Item = usize> {
        self.ranges.iter().map(|r| std::sync::Arc::as_ptr(&r.shadow) as usize)
    }
}

/// What a submission and a flight of the other host queue the card may
/// still run share ([`meet`]).
#[derive(Default)]
struct Shared {
    /// The submission's work goes behind the flight.
    order: bool,
    /// Of that, a texture one of the two writes by a title command, and a
    /// range of a host copy one writes and the other touches: the pairs the
    /// title's own fences are to order between its queues.
    textures: bool,
    ranges: bool,
    /// Both name a copy of memory the GPU owns or a buffer object (reads
    /// and writes not told apart).
    held: bool,
}

/// Whether submission `a` must go behind flight `b` of the other host
/// queue, by what both touch as the layer tracks it (the rule is the same
/// either way round):
/// - a texture both name, one of the two writing it, or taking it to a
///   copy layout and back for a copy back (a layout change of the layer's
///   own on one queue may not meet a use on the other). A layout change a
///   barrier of the title's states is no reason: it stands on the host
///   where it stands on the console, and the title orders it against its
///   other queue's uses by its fences as it does there;
/// - a range of a host copy one writes and the other reads or writes;
/// - a host copy one writes that the other's layer copies on the card,
///   compare in the card's memory or fills on the card read;
/// - a fill of one over a copy the other's compare reads;
/// - two compares in the card's memory, whatever copies they read: the
///   fetch behind a compare takes its tickets on the card in the order the
///   lists run, and the landings count on that being the line's order
///   ([`inflight_tickets_landed`]).
///
/// Copies of memory the GPU owns and buffer objects both name are not a
/// reason: in a list the layer neither copies into them nor moves them
/// (its sends to them go ahead of a submission's lists, ordered by
/// [`Host::graphics_send`] and the compute queue's wait for the sends), so
/// what both do there is the title's commands, ordered by its fences as on
/// the console. They are counted.
fn meet(a: &Touch, b: &Touch) -> Shared {
    let mut s = Shared::default();
    for (k, u) in &a.textures {
        let Some(v) = b.textures.get(k) else { continue };
        if u.write || v.write {
            s.order = true;
            s.textures = true;
        } else if u.bracket || v.bracket {
            s.order = true;
        }
    }
    for (x, y) in [(a, b), (b, a)] {
        for (k, w) in &x.writes {
            if y.reads.get(k).is_some_and(|r| ranges_meet(r, w)) || y.writes.get(k).is_some_and(|r| ranges_meet(r, w)) {
                s.order = true;
                s.ranges = true;
            }
            if y.steps.get(k).is_some_and(|r| ranges_meet(r, w)) || y.card.contains(k) || y.fills.contains(k) {
                s.order = true;
            }
        }
        if x.fills.iter().any(|k| y.card.contains(k)) {
            s.order = true;
        }
    }
    if !a.card.is_empty() && !b.card.is_empty() {
        s.order = true;
    }
    s.held = a.held.iter().any(|k| b.names(*k)) || b.held.iter().any(|k| a.names(*k));
    s
}

/// The textures of submission `t` that the layer takes to a copy layout
/// and back for a copy back and that its lists do not write, which a
/// flight of the other host queue may read through a view picked from a
/// heap (which no [`Touch`] holds): each asks the wait for every flight of
/// the other queue. A texture the submission writes by the title's
/// commands is not asked about: the title orders its writes against every
/// read on its other queues by its fences. Nor is a layout change a
/// barrier of the title's states ([`meet`]). `newest` is the newest flight
/// of the other queue the submission is not behind yet: one that names the
/// texture is behind every flight before it on its queue, and [`meet`]
/// puts the submission behind it.
fn untold(t: &Touch, newest: &Touch) -> u32 {
    t.textures.iter().filter(|(k, u)| u.bracket && !u.write && !newest.textures.contains_key(*k)).count() as u32
}

/// The other way round from [`untold`]: the textures flight `f` of the
/// other host queue takes to a copy layout and back for a copy back that
/// submission `t`, sent after it, does not name, which `t`'s lists may
/// reach through a view picked from a heap: each asks the wait for all of
/// `f`. The copy back follows `f`'s last list, behind every mark of `f`'s
/// (the signals behind its groups, [`Host::send_groups`]), so a value wait
/// of the title's met at a mark of `f`'s puts `t` behind `f`'s lists up to
/// it and not behind the copy back. A texture `f` writes by the title's
/// commands is asked about only where the title's waits put `t` behind a
/// mark of `f`'s (`floor`, the fence value of `f`'s queue they put it
/// behind, [`Host::title_ordered`], above `f`'s `from`): the title orders a
/// use of it on its other queues behind the write by its fences, and a use
/// behind none of `f` would meet the write on the console. One `f` does
/// not write (a first copy into a buffer just asked for) is asked about
/// whatever the title's waits. A texture `t` names is [`meet`]'s.
fn bracketed(t: &Touch, f: &Touch, floor: u64) -> u32 {
    let into = floor > f.from;
    f.textures.iter().filter(|(k, u)| u.bracket && (into || !u.write) && !t.textures.contains_key(*k)).count() as u32
}

/// [`Host::graphics_lists`] and [`Host::compute_lists`]: submission `t` to
/// host queue `queue` against `flights` of the other queue, those above
/// the title's order (oldest first; `waited`: the other queue's fence value
/// `queue` was told to wait for so far; `floor`: the one the title's waits
/// put `t` behind, [`Host::title_ordered`]). The newest flight it shares
/// something with ([`meet`]; 0: none), and where [`untold`] found textures
/// the newest flight does not name or [`bracketed`] textures of a flight
/// `queue` is not behind yet, the newest such flight with what each found.
/// The pairs the title's waits leave unordered are counted.
fn across(
    queue: usize,
    t: &Touch,
    flights: &[(u64, Option<&Touch>)],
    waited: u64,
    floor: u64,
) -> (u64, Option<(u64, [u32; 2])>) {
    let mut shared = 0;
    let mut pairs = [0u64; 3];
    let (mut latest, mut found) = (0, [0u32; 2]);
    for &(fence, other) in flights {
        let Some(other) = other else {
            shared = fence;
            continue;
        };
        let s = meet(t, other);
        if s.order {
            shared = fence;
        }
        for (n, on) in pairs.iter_mut().zip([s.textures, s.ranges, s.held]) {
            *n += u64::from(on);
        }
        if fence > waited {
            let n = bracketed(t, other, floor);
            if n > 0 {
                latest = fence;
                found[1] += n;
            }
        }
    }
    crate::queues::unordered(queue, pairs);
    if let Some(&(fence, Some(newest))) = flights.last()
        && fence > waited
    {
        let n = untold(t, newest);
        if n > 0 {
            latest = fence;
            found[0] = n;
        }
    }
    (shared, (latest > 0).then_some((latest, found)))
}

/// Whether `ranges` (sorted and joined, of one host copy) meet any of
/// `other`'s.
fn ranges_meet(ranges: &[(usize, usize)], other: &[(usize, usize)]) -> bool {
    other.iter().any(|&(from, to)| touches(ranges, from, to))
}

/// One thing in the line of what waits for the card, in order. (A few
/// dozen in the line at most: the flights' size is not worth a box.)
#[allow(clippy::large_enum_variant)]
enum Late {
    Run(Flight),
    /// A bottom-of-pipe write of the flight before it: address, what,
    /// bytes, and the value of the flight's host queue fence from which the
    /// card has run everything before the write ([`Sent`]'s `writes`).
    Write(usize, crate::queue::Written, usize, u64),
    /// A fence signalled behind the flights before it.
    Signal(FenceRef, u64),
}

/// A fence a signal in the line names, with a reference of its own while
/// the signal waits: the title may let go of the fence before the flights
/// land.
struct FenceRef(usize);

impl FenceRef {
    fn new(fence: usize) -> FenceRef {
        crate::object::add_ref(fence as crate::object::This);
        FenceRef(fence)
    }

    fn this(&self) -> crate::object::This {
        self.0 as crate::object::This
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        // SAFETY: a fence of ours, alive through the reference taken in
        // `new`; its release is slot 2 of its table.
        unsafe {
            let table = *(self.0 as *const *const *const ());
            let release: extern "system" fn(crate::object::This) -> u32 = std::mem::transmute(*table.add(2));
            release(self.this());
        }
    }
}

struct Line {
    line: Vec<Late>,
    /// The title memory the flights' shaders and read-backs may write
    /// (address, end), in order and joined.
    written: Vec<(usize, usize)>,
    /// `written` by owner (`Shadow` pointer, or `0` for read-backs), joined
    /// per owner so an aliased `Shadow` refresh sees writes of other copies.
    by_copy: Vec<(usize, usize, usize)>,
    /// Host lists in the flights.
    lists: usize,
    /// A settle has taken the line and is not done: a signal still goes
    /// behind it.
    settling: bool,
    /// Something was settled away from a queue's own calls: the helper
    /// thread looks at what queues hold.
    poke: bool,
    /// Host lists of landed flights, with when they landed: reset and given
    /// back by the lander ([`lander`]), on no thread a settle or the frame
    /// waits for. Only the relay adds to it, once the card has run them.
    landed: Vec<(std::time::Instant, Vec<crate::list::Detached>, Vec<usize>)>,
    /// With [`late`]: the bottom-of-pipe writes of the flights being
    /// landed (taken out of `line`, not done yet), for [`late_met`].
    in_hand: Vec<(usize, crate::queue::Written, usize)>,
}

// Bottom-of-pipe writes still in flight or being landed (labels, fence
// values: `Late::Write`) do not hold back a submission whose CPU-side
// reads touch them: 18-34 such writes are in the air each frame, and if
// one sits inside a range refreshed every submission (the frame heap,
// say) nearly every submission would wait; where they lie has not been
// looked at in a run.

// SAFETY: D3D12 objects (free-threaded) and host lists nothing records
// into; touched under the lock.
unsafe impl Send for Line {}

static LINE: Mutex<Line> = Mutex::new(Line {
    line: Vec::new(),
    written: Vec::new(),
    by_copy: Vec::new(),
    lists: 0,
    settling: false,
    poke: false,
    landed: Vec::new(),
    in_hand: Vec::new(),
});
/// Told when a flight joins [`LINE`] or it is poked.
static LINE_MOVED: std::sync::Condvar = std::sync::Condvar::new();

fn line() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why flights were settled ([`LATE_STATS`]' places from 2 on).
const WHY_SYNC: usize = 2;
const WHY_VALUE: usize = 4;
const WHY_STALE: usize = 5;
const WHY_READ: usize = 6;
const WHY_RUN: usize = 7;
const WHY_MOST: usize = 8;
const WHY_FENCE: usize = 10;

/// Since the last frame-rate line: submissions sent without a wait;
/// settles; settles by reason ([`WHY_SYNC`]..; 3, 9 and 11 unused);
/// microseconds settles waited for the card; value waits met by a flight's
/// bottom-of-pipe write; fence signals set behind flights.
/// Then: the settles for title memory read, by what read it (a buffer
/// copy, a fill of upload memory, another host copy).
static LATE_STATS: [std::sync::atomic::AtomicU64; 18] = [const { std::sync::atomic::AtomicU64::new(0) }; 18];

/// Since the last frame-rate line: the microseconds settles waited for the
/// card, by why they settled (the `WHY_` places).
static LATE_WAITED: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

/// Diagnostics, since the last frame-rate line: the settles for title
/// memory read with the relay: settles, flights in the air
/// when each began, flights still in the air when each ended, microseconds
/// waited, microseconds of the relay's waits for fetches of card copies'
/// pieces that ended meanwhile, settles that left nothing in the air (the
/// card had nothing of ours queued when the submission went on preparing).
/// Then the settles made for the sweep ([`SWEEP_SETTLE_MS`]) and their
/// microseconds. Then, of the settling submissions' steps, those before
/// the first that the flights block (which could be done while waiting),
/// and all of them.
#[cfg(feature = "diagnostics")]
static READ_SETTLES: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

/// Diagnostics, since the last frame-rate line: the first step of a
/// settling submission that the flights block, by kind: a fill of upload
/// memory whose bytes only one host copy's shaders may write (so a copy on
/// the card, behind the flights, would read them as the fill does after
/// the settle), another fill, a title buffer copy, a read of ours, a
/// refresh of a copy over bytes another copy's shaders write, a step of
/// ours that may write title memory; then the bytes that step reads, and
/// the bytes of the declared shader writes it meets.
#[cfg(feature = "diagnostics")]
static READ_FIRST: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// Diagnostics: [`READ_FIRST`] for `step`, the first that the flights
/// block.
#[cfg(feature = "diagnostics")]
fn read_first(step: &Step, written: &[(usize, usize)], by_copy: &[(usize, usize, usize)]) {
    let (kind, from, len) = match step {
        &Step::Fill(_, src, len, _) => {
            let only = crate::shadow::find(src as u64, len as u64).is_some_and(|c| {
                let owner = std::sync::Arc::as_ptr(&c) as usize;
                by_copy.iter().filter(|&&(_, a, b)| a < src + len && src < b).all(|&(o, _, _)| o == owner)
            });
            (if only { 0 } else { 1 }, src, len)
        }
        &Step::Copy(_, src, len, _) => (2, src, len),
        &Step::HostRead(src, len, _) => (3, src, len),
        &Step::Refresh(_, at, len, _) => (4, at, len),
        &Step::Exact(_, at, len, _) => (4, at, len),
        _ => (5, 0, 0),
    };
    READ_FIRST[kind].fetch_add(1, Ordering::Relaxed);
    READ_FIRST[6].fetch_add(len as u64, Ordering::Relaxed);
    let met: usize = written.iter().filter(|r| r.0 < from + len && from < r.1).map(|r| r.1 - r.0).sum();
    READ_FIRST[7].fetch_add(met as u64, Ordering::Relaxed);
}

/// Diagnostics: a settle for title memory read under way ([`READ_SETTLES`]).
#[cfg(feature = "diagnostics")]
struct ReadSettle {
    started: std::time::Instant,
    fetching: u64,
}

#[cfg(feature = "diagnostics")]
impl ReadSettle {
    fn flying() -> u64 {
        line().line.iter().filter(|l| matches!(l, Late::Run(_))).count() as u64
    }

    fn begin(runs: &[&HostList]) -> Self {
        READ_SETTLES[1].fetch_add(Self::flying(), Ordering::Relaxed);
        let (written, by_copy) = {
            let line = line();
            (line.written.clone(), line.by_copy.clone())
        };
        let (mut before, mut total) = (None, 0u64);
        for list in runs {
            for step in &list.deferred().copies {
                if before.is_none() && blocked_by_steps(&written, &by_copy, std::iter::once(step)).is_some() {
                    before = Some(total);
                    read_first(step, &written, &by_copy);
                }
                total += 1;
            }
        }
        READ_SETTLES[8].fetch_add(before.unwrap_or(total), Ordering::Relaxed);
        READ_SETTLES[9].fetch_add(total, Ordering::Relaxed);
        ReadSettle {
            started: std::time::Instant::now(),
            fetching: RELAY_STATS[3].load(Ordering::Relaxed),
        }
    }

    fn end(self) {
        let left = Self::flying();
        READ_SETTLES[0].fetch_add(1, Ordering::Relaxed);
        READ_SETTLES[2].fetch_add(left, Ordering::Relaxed);
        READ_SETTLES[3].fetch_add(self.started.elapsed().as_micros() as u64, Ordering::Relaxed);
        READ_SETTLES[4].fetch_add(RELAY_STATS[3].load(Ordering::Relaxed).saturating_sub(self.fetching), Ordering::Relaxed);
        READ_SETTLES[5].fetch_add(u64::from(left == 0), Ordering::Relaxed);
    }
}

/// With the present sent ahead ([`late`]): at least this many
/// milliseconds between the settles made so that the sweep finds nothing
/// in the air. Each settles every flight, with the card's work and the
/// copy-back still to wait for: one run (3.6 frames a second) made 0.2 a
/// frame, 15 ms a frame of waiting. A longer time keeps idle host objects
/// (copies of windows) that long before they are let go.
const SWEEP_SETTLE_MS: u64 = 5000;

/// What the flights in the air may write ([`Line`]'s `written` and
/// `by_copy`) as they were last changed, written under the line's lock
/// ([`in_air_changed`]): the recording threads ask at every constant view,
/// and do not wait for the line or for each other.
#[allow(clippy::type_complexity)]
static IN_AIR: std::sync::RwLock<(Vec<(usize, usize)>, Vec<(usize, usize, usize)>)> =
    std::sync::RwLock::new((Vec::new(), Vec::new()));

/// The line's `written` and `by_copy` are these now.
fn in_air_changed(written: &[(usize, usize)], by_copy: &[(usize, usize, usize)]) {
    let mut now = IN_AIR.write().unwrap_or_else(|e| e.into_inner());
    now.0.clear();
    now.0.extend_from_slice(written);
    now.1.clear();
    now.1.extend_from_slice(by_copy);
}

/// Whether title memory `[from, to)` lies in what flights in the air may
/// write (with [`late`]).
pub(crate) fn flights_write(from: usize, to: usize) -> bool {
    touches(&IN_AIR.read().unwrap_or_else(|e| e.into_inner()).0, from, to)
}

/// Whether what flights in the air may write of title memory `[from, to)`
/// is all written through the host copy `copy` (its shaders write that
/// copy's buffer; a texture read-back, or another copy over the same bytes,
/// lands in title memory only, so `copy`'s card side would not hold it).
pub(crate) fn flights_write_only(copy: &crate::shadow::Shadow, from: usize, to: usize) -> bool {
    let owner = copy as *const crate::shadow::Shadow as usize;
    let now = IN_AIR.read().unwrap_or_else(|e| e.into_inner());
    now.1
        .iter()
        .filter(|&&(_, a, b)| a < to && from < b)
        .all(|&(o, _, _)| o == owner)
}

/// Whether a fill of upload memory (`Step::Fill`: a table's or a root
/// constant buffer view in the list's scratch memory) that reads bytes a
/// flight's shaders write is done on the card instead of settling the
/// submission (with the relay's exact mode).
///
/// When the submission is planned ([`plan_card_order`]): if only one host
/// copy's shaders write those bytes, no bottom-of-pipe write lands in them,
/// the list's scratch is in a GPU upload heap, and no list of the
/// submission before this one declares a write of those bytes, then at its
/// turn the copy's range is refreshed (around what the shaders write) and
/// the card copies the bytes from the copy's buffer into the scratch in the
/// list's prelude, behind the flights (on the same host queue by its
/// order, on the other by a wait, [`meet`]), as
/// [`HostList::card_constants`] does for what it sees at recording. A fill where that cannot be done
/// (or whose copy the title wrote under the flights' writes, found after
/// the submission's write-watch asking: [`recheck_plan`]) is done on the
/// CPU at its turn as before, the flights it meets waited for just before
/// its list's steps: the lists before it are prepared meanwhile, and by
/// then those flights have often landed. (The first form of the switch
/// waited at the fill itself, with its list's steps held, which a landing
/// that needs the same list's steps could not get past.)
///
/// Two runs: 2.0 and 1.0 settles for title memory read a frame began at
/// such a fill. A third (with the first form of the switch, which waited at
/// the fill itself where it could not copy on the card): the fill settles
/// were gone, and the fills' line counted none met at their turn: the
/// only way that line counts nothing is that by then the flights they met
/// at the start of the submission had landed, so the fills were done on
/// the CPU, after the landing, with the right bytes.
/// The line now also counts the fills that met flights' writes when their
/// submission began.
pub(crate) fn fill_late() -> bool {
    late()
}

/// Since the last frame-rate line, with [`fill_late`]: fills done on the
/// card, waits before a list for its fills' flights and their time
/// (microseconds), fills that met a flight's writes when their submission
/// began; the bytes the card copied, and the preludes that did.
static FILL_LATE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Since the last frame-rate line: tables' constant views in the fed
/// graphics heap read where they are, in the heap view
/// (`crate::draw`'s `table_constants`).
pub(crate) static CONSTANTS_IN_PLACE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Constant views whose bytes are in a buffer on the card
/// (`crate::draw` `table_constants`, `root_view`). Tables' views of what
/// flights write: bound where they are, copied for not lying on 256 bytes,
/// copied for the view's room; the same three of memory the GPU owns; root
/// views of memory the GPU owns not on 256 bytes, copied; of the tables'
/// views not on 256 bytes, those whose title address is on 256 bytes and
/// those inside a piece (`crate::pieces`); of the latter, those filled on
/// the CPU from the piece's system copy (`crate::draw` `piece_constants`;
/// not copied, so in neither count of copies), and those still copied on
/// the card: of a piece a program was declared to write, with no scratch
/// memory.
pub(crate) static CARD_CONSTANTS: [std::sync::atomic::AtomicU64; 12] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 12];

/// Whether a title buffer copy (`Step::Copy`) whose source bytes a
/// flight's shaders write is done on the card in queue order instead of
/// settling the submission (with the relay's exact mode).
///
/// At submission, if the flights' writes the copy's source meets are all
/// one host copy's (the source's own), the destination is a host copy too,
/// no flight writes the destination, and no other step of the submission
/// reads or writes the destination's bytes in title memory (or through
/// another copy): the source copy's range is brought up to date (around
/// what the flights' shaders write, as any refresh), the destination
/// copy's range too, and that range is declared written by this
/// submission, as a shader's write is. In the list's prelude the card then
/// copies the bytes from the source copy into the destination copy, behind
/// the flights (on the same host queue by its order, on the other by a
/// wait, [`meet`]). Title memory at the destination is not
/// written now: the flight's landing puts the bytes there, as for any
/// shader write, before anything that tells the title its work is done.
///
/// What could read the destination's stale title bytes meanwhile: our
/// refreshes of that copy (they leave declared ranges alone), of other
/// copies over those bytes and other steps reading them (they meet this
/// flight's declared write and wait for it, as for any shader write); the
/// title's CPU (the copy is GPU work: only after the fence, which waits for
/// the landing). Anything else keeps the old way: the submission settles
/// before its steps.
///
/// One run: 1.0 settle a frame began at such a copy (0.34 MB read on
/// average), each draining all flights in the air.
pub(crate) fn copy_late() -> bool {
    late()
}

/// Whether a refresh of a host copy over bytes another copy's shaders
/// write in a flight (`Step::Refresh`, the settle "a refresh of a copy over
/// bytes another copy's shaders write") is done without settling
/// (with the relay's exact mode).
///
/// The bytes the other copy's shaders write are closed to this copy's
/// refreshes ([`Closed`]: declared as this submission's, with nothing put
/// back from them when it lands), the refresh is done around them, and
/// ahead of the submission's lists the card copies them from that copy into
/// this one, behind the flights (on the same host queue by its order, on
/// the other by a wait, [`meet`]): on the card this copy
/// holds what the flight wrote, as it would after a settle. Where each such
/// byte is written by one other copy's flights and by none of this copy's
/// (in the air or in this submission), in any host copy but one in title
/// memory itself: one in the card's memory (its CPU side keeps what it had
/// there) or a window the card reads where the CPU writes it (in the PC's
/// memory, or mapped from the card's: in one run every such refresh was of a
/// 4 MiB window over 8-64-byte writes of other copies).
///
/// Exact: the copy's bytes there are the writing flight's, as after the
/// settle. Until this submission lands they stay closed, so no refresh puts
/// title memory's older bytes over them while its lists may read them, and
/// later submissions find them as the other copy's writes in the air (a
/// refresh of this copy over them is planned the same way again, or
/// settles; title memory read there waits for this flight). Nothing is put
/// back into title memory from them: the other copy's own flight landed
/// first and put the same bytes there, and a write of the title's CPU
/// there after that flight's fence is not overwritten. When this flight
/// lands the bytes open, title memory having changed there since the copy
/// took it, and the next refresh takes them.
///
/// Not chosen: refreshing around those bytes with no card copy, letting the
/// landing bring them. This submission's lists would read the copy's old
/// bytes there, not the flight's: inexact wherever they read them.
///
/// One run: 0.8 settle a frame began at such a refresh; another: 1.2, none taken
/// to the card while only copies in the card's memory were.
pub(crate) fn refresh_late() -> bool {
    late()
}

/// A copy between host copies on the card, ahead of a submission's lists:
/// from `src`'s buffer at `from` into `dst`'s at `to`, `len` bytes. Ahead
/// of all the lists, as the title buffer copies done on the CPU and the
/// refreshes are (their bytes go up before the lists).
struct CardCopy {
    src: std::sync::Arc<crate::shadow::Shadow>,
    from: u64,
    dst: std::sync::Arc<crate::shadow::Shadow>,
    to: u64,
    len: u64,
}

/// What a submission does on the card for a step instead of settling
/// ([`copy_late`], [`refresh_late`]), by the step's address.
enum Planned {
    /// A title buffer copy: from this copy into that one; its source
    /// (address, bytes); and other copies that hold destination bytes the
    /// submission refreshes, with the destination bytes each holds
    /// (address, end), copied into from the source too.
    Copy(
        std::sync::Arc<crate::shadow::Shadow>,
        std::sync::Arc<crate::shadow::Shadow>,
        usize,
        usize,
        Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    ),
    /// A refresh: these ranges (address, end) from these copies after it.
    Refresh(Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>),
    /// A fill of upload memory ([`fill_late`]): from this copy (at this
    /// offset) into this scratch chunk (at that offset); its list in the
    /// submission and the title bytes it reads (from, to).
    Fill(std::sync::Arc<crate::shadow::Shadow>, ID3D12Resource, u64, u64, usize, usize, usize),
    /// A fill of upload memory ([`fill_late`]) that is done on the CPU as
    /// before, once the flights that write `[from, to)` have landed: they
    /// are waited for before the steps of its list (the list's index in
    /// the submission, from, to), not before the submission's.
    Wait(usize, usize, usize),
}

thread_local! {
    /// The card copies of the submission the thread prepares, sent in a
    /// list of their own right behind the send-up of host copies' changes
    /// and ahead of the submission's lists ([`Host::card_before`]).
    static CARD_COPIES: std::cell::RefCell<Vec<CardCopy>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The submitting thread's plan for the submission it prepares.
    static PLANNED: std::cell::RefCell<FastMap<usize, Planned>> =
        std::cell::RefCell::new(FastMap::default());
}

/// Whether the submission's plan takes `step` to the card.
fn planned(step: &Step) -> bool {
    PLANNED.with(|p| {
        let p = p.borrow();
        !p.is_empty() && p.contains_key(&(step as *const Step as usize))
    })
}

/// Since the last frame-rate line: title buffer copies done on the card
/// ([`copy_late`]), and their bytes; such copies left to the settle;
/// refreshes followed by card copies ([`refresh_late`]), and the bytes;
/// such refreshes left to the settle; steps taken off the plan after the
/// asking ([`recheck_plan`]), and the waits that made (microseconds); card
/// copies of a title buffer copy's bytes into other copies over its
/// destination; refreshes so followed of copies not in the card's memory.
static CARD_ORDER: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

/// Since the last frame-rate line, [`recheck_plan`]: steps taken off the
/// plan by kind (a title buffer copy, a refresh, a fill) and why their
/// source counted as written under the flights' writes (`Shadow::stale_why`:
/// the memory not write-watched, the asking not covering it, a page of it
/// written since the copy took it), at `kind * 3 + why`.
static RECHECK: [std::sync::atomic::AtomicU64; 9] = [const { std::sync::atomic::AtomicU64::new(0) }; 9];

/// Before a submission sent ahead is checked against the flights: which of
/// its steps the card can do in queue order instead ([`copy_late`],
/// [`refresh_late`]); and, with [`fill_late`], counts its fills that meet
/// a flight's writes now.
fn plan_card_order(runs: &[&HostList]) {
    let _zone = larp_tracy::zone!("plan_card_order");
    use std::sync::Arc;
    PLANNED.with(|p| p.borrow_mut().clear());
    CARD_COPIES.with(|c| c.borrow_mut().clear());
    if !(copy_late() || refresh_late() || fill_late()) {
        return;
    }
    // The card copies go in a list of the card's own work.
    let card = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let (written, by_copy, owners) = {
        let line = line();
        if line.written.is_empty() {
            return;
        }
        let mut owners: Vec<(usize, Arc<crate::shadow::Shadow>)> = Vec::new();
        for item in &line.line {
            if let Late::Run(flight) = item {
                // (Closed ranges count as the copy's they came from.)
                for shadow in flight.back.iter().map(|(s, _)| s).chain(flight.closed.iter().map(|(_, _, from)| from)) {
                    let key = Arc::as_ptr(shadow) as usize;
                    if !owners.iter().any(|o| o.0 == key) {
                        owners.push((key, shadow.clone()));
                    }
                }
            }
        }
        (line.written.clone(), line.by_copy.clone(), owners)
    };
    let any_written = |from: usize, to: usize| touches(&written, from, to);
    // The steps, one list after another: (list, step address, kind, the
    // title bytes it touches, the copy it names). Kinds: 0 copy (and its
    // source second), 1 fill, 2 refresh, 3 other reads, 4 shader writes,
    // 5 a step that may write title memory anywhere.
    struct Item {
        list: usize,
        at: usize,
        kind: u8,
        from: usize,
        to: usize,
        src: usize,
        shadow: Option<Arc<crate::shadow::Shadow>>,
    }
    let mut items: Vec<Item> = Vec::new();
    for (i, list) in runs.iter().enumerate() {
        for step in &list.deferred().copies {
            let at = step as *const Step as usize;
            let item = |kind, from, len, src, shadow| Item { list: i, at, kind, from, to: from + len, src, shadow };
            items.push(match step {
                &Step::Copy(dst, src, len, _) => item(0, dst, len, src, None),
                &Step::Fill(dst, src, len, _) => item(1, src, len, dst, None),
                Step::Refresh(shadow, address, len, _) => item(2, *address, *len, 0, Some(shadow.clone())),
                Step::Exact(shadow, address, len, _) => item(3, *address, *len, 0, Some(shadow.clone())),
                &Step::HostRead(src, len, _) => item(3, src, len, 0, None),
                Step::GpuWrite(shadow, address, len) => item(4, *address, *len, 0, Some(shadow.clone())),
                Step::Run(_) => item(5, 0, 0, 0, None),
                // Expanded at the submission's start ([`Deferred::expand_shared`]);
                // one that got here unexpanded plans nothing: it settles, as
                // work that may write title memory does.
                Step::RefreshShared(_) => item(5, 0, 0, 0, None),
                Step::Host(_) => continue,
            });
        }
    }
    // The ranges each copy's shaders write in this submission (`GpuWrite`
    // steps), by copy, as (list, from, to): asked for each fill and each
    // refresh below, where a search of all the steps cost 1.9% of the
    // submitting thread (a run's profile, `plan_card_order`'s `any`).
    let mut gpu_writes: FastMap<usize, Vec<(usize, usize, usize)>> = FastMap::default();
    for t in items.iter().filter(|t| t.kind == 4) {
        if let Some(c) = &t.shadow {
            gpu_writes.entry(Arc::as_ptr(c) as usize).or_default().push((t.list, t.from, t.to));
        }
    }
    let shaders_write = |copy: usize, before_list: usize, from: usize, to: usize| {
        gpu_writes.get(&copy).is_some_and(|w| w.iter().any(|&(l, a, b)| l < before_list && a < to && from < b))
    };
    // A step that may write title memory anywhere settles the submission
    // whatever is planned.
    if items.iter().any(|t| t.kind == 5) {
        return;
    }
    if fill_late() {
        let met = items.iter().filter(|t| t.kind == 1 && any_written(t.from, t.to)).count();
        FILL_LATE[3].fetch_add(met as u64, Ordering::Relaxed);
    }
    let one_owner = |from: usize, to: usize| -> Option<usize> {
        let mut owners = by_copy.iter().filter(|&&(_, a, b)| a < to && from < b).map(|&(o, _, _)| o);
        let first = owners.next()?;
        owners.all(|o| o == first).then_some(first)
    };
    // (Not the fed heap: the layer puts no copy of its own into it.)
    let usable = |c: &crate::shadow::Shadow, from: usize, len: usize| {
        !c.writes_stay() && c.offset_in(from as u64).is_some() && c.left(from as u64) >= len as u64
    };
    let key = |c: &Arc<crate::shadow::Shadow>| Arc::as_ptr(c) as usize;
    let mut plan: FastMap<usize, Planned> = FastMap::default();
    // The buffers the card copies read and write: one list does them all,
    // and a buffer is not both (each stays in one state there).
    let mut reads: Vec<usize> = Vec::new();
    let mut writes: Vec<usize> = Vec::new();
    fn take(reads: &mut Vec<usize>, writes: &mut Vec<usize>, from: &[usize], to: usize) -> bool {
        if from.iter().any(|f| writes.contains(f) || *f == to) || reads.contains(&to) {
            return false;
        }
        reads.extend(from.iter().copied());
        writes.push(to);
        true
    }
    for (n, t) in items.iter().enumerate() {
        match t.kind {
            1 if fill_late() => {
                let (src, len, dst) = (t.from, t.to - t.from, t.src);
                if !any_written(src, src + len) {
                    continue;
                }
                if let Some(owner) = one_owner(src, src + len)
                    && let Some(shadow) = crate::shadow::find(src as u64, len as u64)
                    && key(&shadow) == owner
                    && usable(&shadow, src, len)
                    && let Some(from) = shadow.offset_in(src as u64)
                    && let Some((chunk, at)) = runs[t.list].fill_chunk(dst, len)
                    // The prelude runs after the submission's lists before
                    // this one: none of them may write the bytes (the fill
                    // on the CPU takes them as they were before all lists).
                    && !shaders_write(owner, t.list, src, src + len)
                {
                    plan.insert(t.at, Planned::Fill(shadow, chunk, at, from, t.list, src, src + len));
                } else {
                    plan.insert(t.at, Planned::Wait(t.list, src, src + len));
                }
            }
            0 if copy_late() && card => {
                let (dst, src, len) = (t.from, t.src, t.to - t.from);
                if !any_written(src, src + len) && !any_written(dst, dst + len) {
                    continue;
                }
                let why: Result<Planned, &str> = (|| {
                    if touches(&written, dst, dst + len) {
                        return Err("flights write its destination");
                    }
                    let source = crate::shadow::find(src as u64, len as u64).ok_or("no host copy of its source")?;
                    let dest = crate::shadow::find(dst as u64, len as u64).ok_or("no host copy of its destination")?;
                    if !usable(&source, src, len) || !usable(&dest, dst, len) || key(&source) == key(&dest) {
                        return Err("the fed heap's copy, too short, or the same copy");
                    }
                    if by_copy.iter().any(|&(o, a, b)| a < src + len && src < b && o != key(&source)) {
                        return Err("another copy's shaders write its source");
                    }
                    // The other steps over the destination's bytes. One before
                    // the copy that reads them reads title memory as it was
                    // before the copy, as on the CPU (title memory is not
                    // written now). A refresh after it of another copy that
                    // holds them gets them from the source on the card too
                    // (the copy on the CPU would have put them into title
                    // memory before that refresh read it); anything else
                    // after it that reads them, and anything that writes
                    // them, keeps the settle.
                    let mut extra: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
                    for (m, u) in items.iter().enumerate() {
                        if m == n {
                            continue;
                        }
                        if m > n && u.kind == 0 && u.src < dst + len && dst < u.src + (u.to - u.from) {
                            return Err("another title buffer copy after it reads its destination");
                        }
                        if !(u.from < dst + len && dst < u.to) {
                            continue;
                        }
                        match (u.kind, &u.shadow) {
                            (2 | 4, Some(c)) if key(c) == key(&dest) => {}
                            // (Not a fill the plan may take to the card: that
                            // reads a copy's buffer after the card copies.)
                            (1, _) if m < n && !(fill_late() && any_written(u.from, u.to)) => {}
                            (2 | 3, _) if m < n => {}
                            (2, Some(c)) => {
                                if key(c) == key(&source) {
                                    return Err("its source's copy holds its destination's bytes");
                                }
                                if extra.iter().any(|e| key(&e.0) == key(c)) {
                                    continue;
                                }
                                // All the destination's bytes the copy holds.
                                let (start, n) = c.span();
                                let (a, b) = (dst.max(start as usize), (dst + len).min((start + n) as usize));
                                if a >= b || !usable(c, a, b - a) {
                                    return Err("another copy over its destination is the fed heap's, or too short");
                                }
                                extra.push((c.clone(), a, b));
                            }
                            (4, _) => return Err("another copy's shaders write its destination in this submission"),
                            (0, _) => return Err("another title buffer copy writes its destination"),
                            (1, _) => return Err("a fill after it reads its destination"),
                            (3, _) => return Err("a texture, a read on the CPU or an exact refresh after it reads its destination"),
                            _ => return Err("another step of the submission touches its destination"),
                        }
                    }
                    // One list does the card copies: the source is read
                    // there, each destination written, none both.
                    let tos: Vec<usize> = std::iter::once(key(&dest)).chain(extra.iter().map(|e| key(&e.0))).collect();
                    if tos.iter().any(|&to| to == key(&source) || reads.contains(&to)) || writes.contains(&key(&source)) {
                        return Err("its copies meet another card copy of the list");
                    }
                    for &to in &tos {
                        take(&mut reads, &mut writes, &[key(&source)], to);
                    }
                    Ok(Planned::Copy(source, dest, src, len, extra))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_copy(runs[t.list], dst, src, len, &by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[2].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            2 if refresh_late() && card => {
                let Some(copy) = &t.shadow else { continue };
                let (from, to) = (t.from, t.to);
                let mine = key(copy);
                if !touches_other(&written, &by_copy, mine, from, to) {
                    continue;
                }
                let why: Result<Planned, &str> = (|| {
                    // Any host copy: in the card's memory (the CPU's side
                    // stays as the refresh leaves it), or one the card reads
                    // where the CPU writes it (a window in the PC's memory or
                    // mapped from the card's): either way the bytes are
                    // closed to its refreshes until this flight lands, so the
                    // CPU writes nothing there that the card copy wrote.
                    let mut pieces = Vec::new();
                    let mut sources = Vec::new();
                    for &(o, a, b) in by_copy.iter().filter(|&&(o, a, b)| o != mine && a < to && from < b) {
                        let (a, b) = (a.max(from), b.min(to));
                        if o == 0 {
                            return Err("a read-back writes those bytes");
                        }
                        if by_copy.iter().any(|&(p, c, d)| p != o && c < b && a < d) {
                            return Err("two copies' shaders write the same bytes");
                        }
                        let source = owners.iter().find(|w| w.0 == o).map(|w| w.1.clone()).ok_or("the writing flight is being landed")?;
                        if !usable(&source, a, b - a) || !usable(copy, a, b - a) {
                            return Err("the fed heap's copy, or too short");
                        }
                        if shaders_write(mine, usize::MAX, a, b) {
                            return Err("its own shaders write those bytes in this submission");
                        }
                        sources.push(o);
                        pieces.push((source, a, b));
                    }
                    if !take(&mut reads, &mut writes, &sources, mine) {
                        return Err("its copies meet another card copy of the list");
                    }
                    Ok(Planned::Refresh(pieces))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_refresh(copy, from, to, &by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[5].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            _ => {}
        }
    }
    PLANNED.with(|p| *p.borrow_mut() = plan);
}

/// After the submission's write-watch asking: takes off the plan
/// ([`plan_card_order`]) each step whose source copy the title wrote under
/// the flights' declared writes since the copy took it
/// (`Shadow::stale_why`): on the card that copy holds older bytes
/// there than title memory where the flights' shaders write nothing, and
/// the card would copy those. A fill so taken off is done on the CPU once
/// its flights have landed (`Planned::Wait`); whether a copy or a refresh
/// was taken off (the submission may then be blocked).
fn recheck_plan() -> bool {
    // Whether the source piece `[a, a + n)` of `w` still holds bytes the
    // title changed after the copy took them (`kind`: 0 a copy, 1 a
    // refresh, 2 a fill; counted in `RECHECK`).
    let stale = |w: &crate::shadow::Shadow, a: usize, n: usize, kind: usize| -> bool {
        let Some(why) = w.stale_why(a, n) else {
            return false;
        };
        RECHECK[kind * 3 + why].fetch_add(1, Ordering::Relaxed);
        true
    };
    PLANNED.with(|p| {
        let mut p = p.borrow_mut();
        let before = p.len();
        let mut waits = Vec::new();
        p.retain(|at, planned| match planned {
            Planned::Copy(source, _, src, len, _) => !stale(source, *src, *len, 0),
            &mut Planned::Fill(ref shadow, _, _, _, list, from, to) => {
                if stale(shadow, from, to - from, 2) {
                    // On the CPU after all, once its flights have landed.
                    waits.push((*at, Planned::Wait(list, from, to)));
                    return false;
                }
                true
            }
            // Each piece looked at (and counted), not only up to the first
            // stale one.
            Planned::Refresh(pieces) => !pieces.iter().fold(false, |any, (w, a, b)| stale(w, *a, b - a, 1) || any),
            Planned::Wait(..) => true,
        });
        let dropped = before - p.len();
        CARD_ORDER[6].fetch_add(dropped as u64, Ordering::Relaxed);
        p.extend(waits);
        before > p.len()
    })
}

/// Diagnostics: a title buffer copy whose bytes flights write, said for
/// the first 24 (destination, source, bytes): the copies on both sides,
/// whose writes it meets, the pipelines its list binds, and why it is not
/// done on the card if it is not.
#[cfg(feature = "diagnostics")]
fn say_blocked_copy(list: &HostList, dst: usize, src: usize, len: usize, by_copy: &[(usize, usize, usize)], why: Option<&str>) {
    static SAID: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 24 || said.contains(&(dst, src, len)) {
            return;
        }
        said.push((dst, src, len));
    }
    let span = |at: usize| crate::shadow::find(at as u64, len as u64).map(|c| {
        let (a, n) = c.span();
        format!("{a:#x}+{n:#x}{}", if c.carded() { " on the card" } else { "" })
    });
    let met: Vec<String> = by_copy
        .iter()
        .filter(|&&(_, a, b)| a < src + len && src < b || a < dst + len && dst < b)
        .map(|&(o, a, b)| format!("{a:#x}..{b:#x} by {o:#x}"))
        .collect();
    let pipelines: Vec<String> = list.pipelines.lock().unwrap_or_else(|e| e.into_inner()).iter().take(4).cloned().collect();
    tracing::debug!(
        dst = format_args!("{dst:#x}"),
        src = format_args!("{src:#x}"),
        len,
        source = ?span(src),
        destination = ?span(dst),
        met = ?met,
        pipelines = ?pipelines,
        on_card = why.is_none(),
        why_not = why.unwrap_or(""),
        "settles: a title buffer copy reads or writes bytes flights' shaders write (the first 24)"
    );
}

/// Diagnostics: as [`say_blocked_copy`], for a refresh over bytes another
/// copy's shaders write (the first 24 copies and ranges).
#[cfg(feature = "diagnostics")]
fn say_blocked_refresh(copy: &crate::shadow::Shadow, from: usize, to: usize, by_copy: &[(usize, usize, usize)], why: Option<&str>) {
    static SAID: Mutex<Vec<(u64, usize, usize)>> = Mutex::new(Vec::new());
    let (start, n) = copy.span();
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 24 || said.contains(&(start, from, to)) {
            return;
        }
        said.push((start, from, to));
    }
    let met: Vec<String> = by_copy
        .iter()
        .filter(|&&(_, a, b)| a < to && from < b)
        .map(|&(o, a, b)| format!("{a:#x}..{b:#x} by {o:#x}"))
        .collect();
    tracing::debug!(
        copy = format_args!("{start:#x}+{n:#x}{}", if copy.carded() { " on the card" } else { "" }),
        id = format_args!("{:#x}", copy as *const _ as usize),
        range = format_args!("{from:#x}..{to:#x}"),
        met = ?met,
        on_card = why.is_none(),
        why_not = why.unwrap_or(""),
        "settles: a refresh meets bytes another copy's shaders write (the first 24)"
    );
}

/// Whether `[from, to)` touches one of `ranges` (in order, joined).
fn touches(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = ranges.partition_point(|r| r.1 <= from);
    ranges.get(at).is_some_and(|r| r.0 < to)
}

/// Whether `[from, to)` of `copy` overlaps an in-flight write belonging to
/// another host copy or to a read-back (`owner == 0`).
fn touches_other(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    copy: usize,
    from: usize,
    to: usize,
) -> bool {
    touches(written, from, to)
        && by_copy
            .iter()
            .any(|&(owner, a, b)| owner != copy && a < to && b > from)
}

/// `ranges` with `more`, in order, joined where they overlap or touch.
fn join_ranges(ranges: &mut Vec<(usize, usize)>, more: impl IntoIterator<Item = (usize, usize)>) {
    ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    *ranges = out;
}

/// `(owner, from, to)` ranges joined per `owner` where they overlap or touch.
fn join_copy_ranges(
    ranges: &mut Vec<(usize, usize, usize)>,
    more: impl IntoIterator<Item = (usize, usize, usize)>,
) {
    ranges.extend(more.into_iter().filter(|r| r.1 < r.2));
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize, usize)> = Vec::with_capacity(ranges.len());
    for &(owner, from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if last.0 == owner && from <= last.2 => last.2 = last.2.max(to),
            _ => out.push((owner, from, to)),
        }
    }
    *ranges = out;
}

/// Whether anything is in the air.
fn flying() -> bool {
    if !late() {
        return false;
    }
    let line = line();
    // (With the relay: also while flights are being landed.)
    line.settling || line.line.iter().any(|l| matches!(l, Late::Run(_)))
}

/// With flights in the air ([`late`]): why `runs` cannot be prepared
/// before they are settled, if so. Preparing reads title memory on the
/// CPU (the title's buffer copies, fills of upload memory, textures, or
/// another host copy over the same bytes) and runs steps of ours that may
/// read or write it anywhere; what the flights write is not there yet.
fn late_blocked(runs: &[&HostList]) -> Option<usize> {
    let _zone = larp_tracy::zone!("late_blocked");
    let (written, by_copy) = {
        let line = line();
        if line.written.is_empty() {
            return None;
        }
        (line.written.clone(), line.by_copy.clone())
    };
    blocked_by(&written, &by_copy, runs, true)
}

/// [`blocked_by`] over one slice of steps against `written` (joined) and
/// `by_copy` (per owner): `(reason,
/// read_stat)`, with `WHY_RUN` taking precedence over an earlier `WHY_READ`.
/// Merges #191 (aliased refreshes, read-backs, late writes) and #207
/// (`Step::HostRead`, run-first ordering).
fn blocked_by_steps<'a>(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    steps: impl IntoIterator<Item = &'a Step>,
) -> Option<(usize, Option<usize>)> {
    if written.is_empty() {
        return None;
    }
    let any_written = |from: usize, to: usize| touches(written, from, to);
    let mut read_stat: Option<Option<usize>> = None;
    for step in steps {
        match step {
            &Step::Copy(dst, src, len, _) => {
                // Done on the card in queue order ([`copy_late`]).
                if planned(step) {
                    continue;
                }
                if read_stat.is_none() && (any_written(src, src + len) || any_written(dst, dst + len)) {
                    read_stat = Some(Some(15));
                }
            }
            &Step::Fill(_, src, len, _) => {
                // Done on the card in the list's prelude ([`fill_late`]).
                if read_stat.is_none() && !planned(step) && any_written(src, src + len) {
                    read_stat = Some(Some(16));
                }
            }
            &Step::HostRead(src, len, _) => {
                if read_stat.is_none() && any_written(src, src + len) {
                    read_stat = Some(Some(16));
                }
            }
            Step::Refresh(shadow, address, len, _) => {
                if read_stat.is_none() && !planned(step) {
                    let (from, to) = (*address, *address + *len);
                    let copy = std::sync::Arc::as_ptr(shadow) as usize;
                    if touches_other(written, by_copy, copy, from, to) {
                        read_stat = Some(Some(17));
                    }
                }
            }
            // A refresh of exactly a range reads title memory as a refresh does.
            Step::Exact(shadow, address, len, _) => {
                if read_stat.is_none() {
                    let (from, to) = (*address, *address + *len);
                    let copy = std::sync::Arc::as_ptr(shadow) as usize;
                    if touches_other(written, by_copy, copy, from, to) {
                        read_stat = Some(Some(17));
                    }
                }
            }
            Step::Run(_) => return Some((WHY_RUN, None)),
            // Expanded at the submission's start ([`Deferred::expand_shared`]);
            // one that got here unexpanded is waited for as a whole.
            Step::RefreshShared(_) => return Some((WHY_RUN, None)),
            Step::GpuWrite(..) | Step::Host(_) => {}
        }
    }
    read_stat.map(|stat| (WHY_READ, stat))
}

/// [`late_blocked`] against `written` (joined) and `by_copy` (per owner);
/// `count` whether the kind of read is
/// counted for the frame line.
fn blocked_by(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    runs: &[&HostList],
    count: bool,
) -> Option<usize> {
    if written.is_empty() {
        return None;
    }
    let mut read_stat: Option<Option<usize>> = None;
    for list in runs {
        let deferred = list.deferred();
        if let Some((why, stat)) = blocked_by_steps(written, by_copy, &deferred.copies) {
            if why == WHY_RUN {
                return Some(WHY_RUN);
            }
            if read_stat.is_none() {
                read_stat = Some(stat);
            }
        }
    }
    if let Some(stat) = read_stat {
        if count
            && let Some(slot) = stat
        {
            LATE_STATS[slot].fetch_add(1, Ordering::Relaxed);
        }
        return Some(WHY_READ);
    }
    None
}

/// With flights in the air, after the submission's write-watch asking:
/// whether `runs` refresh a range of a host copy that a flight's shaders
/// may write and that the title wrote since it was last copied. The
/// refresh leaves ranges shaders are writing alone (`Shadow::update`), so
/// the title's bytes there would reach the card a submission late.
fn stale_under_flights(runs: &[&HostList]) -> bool {
    use std::sync::Arc;
    // Per copy, the span of what is refreshed (a flush brings that much
    // up to date at most).
    let mut spans: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for list in runs {
        for step in &list.deferred().copies {
            // A range brought up to date exactly by the engine's size
            // (`Step::Exact`) leaves what shaders may be writing alone just
            // as a plain refresh does.
            let refreshed = match step {
                Step::Refresh(shadow, address, len, _) => Some((shadow, address, len)),
                Step::Exact(shadow, address, len, _) => Some((shadow, address, len)),
                _ => None,
            };
            if let Some((shadow, address, len)) = refreshed
                && shadow.writes_pending()
            {
                match spans.iter_mut().find(|s| Arc::ptr_eq(&s.0, shadow)) {
                    Some(s) => (s.1, s.2) = (s.1.min(*address), s.2.max(*address + *len)),
                    None => spans.push((shadow.clone(), *address, *address + *len)),
                }
            }
        }
    }
    // The title's bytes are put in beside the flights' writes; a settle is
    // still due where that could not be done. At most this many changed
    // runs go up to copies in the card's memory, each a copy of its own
    // there.
    let mut runs_left = 512;
    spans.iter().any(|(shadow, from, to)| shadow.merge_under_writes(*from, *to - *from, &mut runs_left))
}

/// A fence signal on a queue ([`late`]): goes behind the flights in the
/// air, if there are any, and is set when they are settled. Whether it
/// did; if not the caller sets the fence now.
pub(crate) fn late_signal(fence: usize, value: u64) -> bool {
    if !late() {
        return false;
    }
    let mut line = line();
    if !signal_behind(&mut line, fence, value) {
        return false;
    }
    drop(line);
    // A signal alone (behind a settle under way) has no flight to wake
    // the helper thread for it.
    LINE_MOVED.notify_one();
    RELAY_MOVED.notify_one();
    true
}

/// [`late_signal`] on `line`: puts the signal behind what the line holds,
/// if it holds anything or a settle is under way. Whether it did.
fn signal_behind(line: &mut Line, fence: usize, value: u64) -> bool {
    if line.line.is_empty() && !line.settling {
        return false;
    }
    line.line.push(Late::Signal(FenceRef::new(fence), value));
    LATE_STATS[14].fetch_add(1, Ordering::Relaxed);
    true
}

/// A queue stands at `wait`, which memory does not meet now ([`late`]):
/// whether it is met once the flights in the air have run. A flight's
/// bottom-of-pipe write of a value that meets it says yes without a wait
/// for the card: the part behind the wait goes to the card behind the
/// write's mark (the fence signal behind the list that holds the write,
/// [`Sent`]'s `writes`), which is the order the wait asks for; on the
/// flight's own host queue that is the queue's order, on the other a wait
/// for that value of the flight's queue's fence. If the flights may write
/// the value in a way not known here (shaders, a timestamp, another
/// width), they are settled and memory is asked again. If it is met: per
/// host queue (`crate::queues`) the fence value it waits behind (0: none).
pub(crate) fn late_met(wait: &crate::list::ValueWait) -> Option<[u64; 2]> {
    let (address, bytes) = wait.place();
    {
        let line = line();
        if line.line.is_empty() && line.in_hand.is_empty() {
            return None;
        }
        let mut unsure = touches(&line.written, address, address + bytes);
        // (With the relay: first the writes of flights being landed, which
        // the card has run.)
        // A write of a flight in the air counts from its own mark: the value
        // of the flight's host queue fence signalled behind the list that
        // holds it, which is the flight's own fence unless that list ends
        // at the write.
        let mut flight = None;
        let writes = line.in_hand.iter().map(|(at, what, n)| (None, at, what, n)).chain(line.line.iter().filter_map(|item| match item {
            Late::Run(f) => {
                flight = Some((f.queue, f.fence));
                None
            }
            Late::Write(at, what, n, mark) => Some((flight.map(|(q, f)| (q, f, *mark)), at, what, n)),
            Late::Signal(..) => None,
        }));
        for (by, at, what, n) in writes {
            if *at >= address + bytes || address >= *at + *n {
                continue;
            }
            match what {
                crate::queue::Written::Value(v) if *at == address && *n >= bytes => {
                    if wait.holds_for(*v) {
                        LATE_STATS[13].fetch_add(1, Ordering::Relaxed);
                        let mut after = [0; 2];
                        if let Some((queue, fence, mark)) = by {
                            after[queue] = if mark == 0 { fence } else { mark.min(fence) };
                            crate::queues::met_at(mark != 0 && mark < fence);
                        }
                        return Some(after);
                    }
                }
                _ => unsure = true,
            }
        }
        if !unsure {
            return None;
        }
    }
    settle_in_air(WHY_VALUE);
    wait.met().then_some([0; 2])
}

/// Settles only the flights already in the air without draining `larp-submit`
/// (safe to call from [`late_met`] while `queue::release_held` holds `RELEASING`).
fn settle_in_air(why: usize) {
    if !late() {
        return;
    }
    let Some(host) = host() else {
        return;
    };
    let locking = crate::submitzones::within(crate::submitzones::Kind::Lock);
    let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
    drop(locking);
    host.settle(&mut submitted, why);
}

/// Settles the flights in the air, if any ([`Host::settle`]), for reason
/// `why` (one of the `WHY_` places). Not from inside a submission.
pub(crate) fn settle_now(why: usize) {
    if !late() {
        return;
    }
    // Drain any queued async submissions before locking `host.submitted` so
    // `larp-submit` finishes its pending ops without deadlocking on `submitted`.
    crate::queue::drain_submit_worker_for(crate::queue::Drainer::Settle);
    settle_in_air(why);
}

/// Shared synchronous execute seam called by [`Host::execute`]: drains
/// `larp-submit` (unless already on `IN_SUBMIT_WORKER` or inside
/// `release_held`) before invoking the synchronous submit body so callers
/// (`rt.rs`, `passrec.rs`, `capture.rs`) stay ordered behind `larp-submit`.
pub(crate) fn execute_sync_with<R>(runs: &[&HostList], submit: impl FnOnce(&[&HostList]) -> R) -> R {
    crate::queue::drain_submit_worker_for(crate::queue::Drainer::Sync);
    submit(runs)
}

/// [`settle_now`] for a fence the title blocks on.
pub(crate) fn settle_for_fence() {
    settle_now(WHY_FENCE);
}

/// Since the last frame-rate line, with [`late`]: the most host lists
/// waiting in [`Line::landed`] at once, and the longest time in
/// microseconds from a flight's landing to the reset of its lists.
static LAND_STATS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The lander ([`late`]): resets the host lists of landed flights and keeps
/// them for reuse, as a queue does for the lists it ran
/// (`crate::list::recycle`: descriptor slots, scratch chunks, allocator
/// leases, each behind a lock of its own). A thread of its own, so that a
/// wait elsewhere (the helper's for the card or for a queue's release)
/// never leaves landed lists piling up with what they hold. It waits only
/// on the line's lock and [`LINE_LANDED`], and takes the whole list at
/// once; it is the only thread that takes from it, so nothing is given
/// back twice. No one waits for the list to drain: the count of lists in
/// the air ([`LATE_MOST`]) leaves landed lists out. It never ends; the
/// process ends it.
fn lander() {
    background_frame_thread();
    loop {
        let landed = {
            let mut line = line();
            while line.landed.is_empty() {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            std::mem::take(&mut line.landed)
        };
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Land);
        for (at, lists, order) in landed {
            crate::list::recycle(lists, &order);
            LAND_STATS[1].fetch_max(at.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
    }
}

/// The thread that looks at what queues hold once something was landed
/// away from a queue's own calls ([`late`]; it takes locks a waiter may
/// hold). It never ends; the process ends it.
fn late_helper() {
    crate::submitphase::mark_background_submitter();
    background_frame_thread();
    loop {
        {
            let mut line = line();
            while !line.poke {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                line = LINE_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            line.poke = false;
        }
        let _zone = larp_tracy::zone!("queues looked at after a landing");
        crate::queue::release_held(false, crate::queue::Releaser::Helper);
    }
}

/// Starts the threads of [`late`], once: the one that looks at what
/// queues hold, the lander, and the one that lands flights.
fn late_threads() {
    static HELPER: std::sync::Once = std::sync::Once::new();
    HELPER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("larp-late-wait".into()).spawn(late_helper) {
            tracing::warn!(error = %e, "submissions: no thread to look at what queues hold once flights land");
        }
        // Without it landed lists would never come back for reuse.
        if let Err(e) = std::thread::Builder::new().name("larp-land".into()).spawn(lander) {
            fail(format_args!("no thread to reset the lists of landed submissions: {e}"));
        }
        tracing::debug!("submissions: sent to the card without a wait for each, landed by a thread of their own");
        // Without it nothing would ever land.
        if let Err(e) = std::thread::Builder::new().name("larp-relay".into()).spawn(relay_worker) {
            fail(format_args!("no thread to land submissions sent ahead: {e}"));
        }
    });
}

/// With [`late`]: waits until `done` says so of the line, looked at each
/// time flights have landed. Counted as a settle for `why`, and its time
/// as waiting for the card. The caller may hold the submission lock: the
/// thread that lands flights never takes it.
fn relay_wait(why: usize, done: impl Fn(&Line) -> bool) {
    let mut line = line();
    if done(&line) {
        return;
    }
    LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
    LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
    if line.line.iter().any(|item| matches!(item, Late::Run(f) if f.queue == crate::queues::COMPUTE)) {
        crate::queues::settled();
    }
    let was_working = working(false);
    let _ft = crate::frametime::enter(crate::frametime::Bucket::FenceWait);
    let zone = crate::submitzones::within(crate::submitzones::Kind::Landings);
    let waiting = std::time::Instant::now();
    let noted = crate::stall::doing(crate::stall::Doing::LineWait, why as u64);
    while !done(&line) {
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(noted);
    drop(line);
    drop(zone);
    stood(waiting);
    working(was_working);
    let us = waiting.elapsed().as_micros() as u64;
    LATE_STATS[12].fetch_add(us, Ordering::Relaxed);
    LATE_WAITED[why.min(10)].fetch_add(us, Ordering::Relaxed);
    SUBMISSION_US[1].fetch_add(us, Ordering::Relaxed);
}

/// What the thread that lands flights fetches card copies' pieces with
/// ([`late`]): a list, a fence and an event of its own (the host's are
/// behind the submission lock), and the memory the pieces come down to.
struct RelayFetch {
    list: Prelude,
    fence: ID3D12Fence,
    event: HANDLE,
    /// The last value signalled on `fence`.
    sent: u64,
    /// Buffer, mapping, bytes.
    buffer: Option<(ID3D12Resource, usize, u64)>,
}

/// The thread that lands flights ([`late`]): as soon as the card has run
/// the first flights of the line it takes them, with what follows them,
/// and does what they left to do ([`Host::relay_land`]); else it waits for
/// the card, or for a flight. Its own work takes neither the submission
/// lock nor anything a caller of [`Host::settle`] may hold: resetting the
/// landed lists is left to [`lander`], looking at what queues hold to
/// [`late_helper`]. Its merges spread over the kept threads
/// (`crate::shadow::wide`), and while it waits for them it runs any job
/// queued there, a drain's texture reads too (`crate::texevents::take`):
/// those take only the texture events' `QUEUE` and `REGISTRY` locks, the
/// texture's one-time creation, [`Host::upload_buffer`] and the read of
/// title memory itself.
fn relay_worker() {
    crate::queue::mark_relay_worker();
    background_frame_thread();
    let Some(host) = host() else {
        return;
    };
    #[cfg(feature = "diagnostics")]
    crate::copystat::own_thread();
    // Its merges spread over threads are counted apart from the submitting
    // thread's refreshes and snapshots.
    crate::shadow::wide_behind();
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        fail(format_args!("no event for the thread that lands submissions sent ahead"));
    };
    let mut fetch: Option<RelayFetch> = None;
    loop {
        let next = {
            let mut line = line();
            loop {
                if line.line.is_empty() {
                    let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                    line = RELAY_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let fences: Vec<Option<(usize, u64)>> = line
                    .line
                    .iter()
                    .map(|l| match l {
                        Late::Run(flight) => Some((flight.queue, flight.fence)),
                        _ => None,
                    })
                    .collect();
                // SAFETY: plain queries.
                let completed = host.fences.each_ref().map(|f| unsafe { f.GetCompletedValue() });
                let n = landable(&fences, completed);
                if n == 0 {
                    // The first thing is a flight the card has not run.
                    break Err(fences[0].unwrap_or((crate::queues::GRAPHICS, 0)));
                }
                line.settling = true;
                let items: Vec<Late> = line.line.drain(..n).collect();
                line.in_hand = items
                    .iter()
                    .filter_map(|l| match l {
                        Late::Write(at, what, bytes, _) => Some((*at, *what, *bytes)),
                        _ => None,
                    })
                    .collect();
                break Ok(items);
            }
        };
        match next {
            Ok(items) => host.relay_land(items, &mut fetch),
            Err((queue, target)) => {
                let waiting = std::time::Instant::now();
                // SAFETY: the flight's queue's fence and this thread's event.
                let waited = unsafe {
                    host.fences[queue].SetEventOnCompletion(target, event).map(|()| {
                        wait_card(event, "the relay");
                    })
                };
                if waited.is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                RELAY_STATS[2].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
}

/// [`late`]: what shaders wrote to the declared ranges `back` of copies
/// in the PC's memory goes into title memory. As [`hand_back`], each byte
/// once, the pieces that differ found on several threads; but the merge is
/// `Shadow::relay_merge`, which does not write the copy, and the ranges
/// are not done with here (each flight's are, afterwards).
fn relay_hand_back(back: &[Declared]) {
    let _zone = larp_tracy::zone!("relay: hand back what shaders wrote");
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            continue;
        }
        let mut spans: Vec<(usize, usize)> = Vec::new();
        join_ranges(&mut spans, declared.iter().copied());
        for &(from, to) in &spans {
            shadow.relay_compared(from, to - from);
        }
        work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
    }
    if work.is_empty() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    let scanning = std::time::Instant::now();
    // Looked through without a lock: a piece that changes meanwhile (a
    // later flight writing, the title's bytes going in) is found now or by
    // that flight's landing, and the merge looks again under the lock.
    let found = crate::shadow::find_all(&work);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    let (mut now, mut title) = (Vec::new(), Vec::new());
    for ((shadow, from, to), found) in work.iter().zip(found) {
        let mut written = 0;
        for (at, n) in found {
            written += shadow.relay_merge(at, n, &mut now, &mut title);
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::compared(*from, to - from, written);
        let _ = (from, to);
    }
}

/// For the frame-rate line, with [`late`]: what the line of flights did
/// per frame since the last one. Returns the raw `RELEASE_WAITED` microseconds
/// swapped for this interval so callers do not double-swap the counter.
fn late_line(frames: f64) -> Option<[u64; 5]> {
    if !late() {
        return None;
    }
    let s: Vec<f64> = LATE_STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::debug!(
        "submissions sent ahead per frame: {:.1} in {:.1} settles, {:.1} ms waiting for the card in them; \
         settled for: a synchronous submission or present {:.1}, a wait for a memory value {:.1}, \
         title memory changed under shader writes {:.1}, title memory read {:.1} (by a buffer copy {:.1}, a fill of upload memory {:.1}, \
         another copy {:.1}), a step of ours {:.1}, lists in the air {:.1}, \
         a blocking fence wait {:.1}; \
         {:.1} waits for memory values met by a flight's bottom-of-pipe write, {:.1} fence signals set behind flights",
        s[0],
        s[1],
        s[12] / 1000.0,
        s[WHY_SYNC],
        s[WHY_VALUE],
        s[WHY_STALE],
        s[WHY_READ],
        s[15],
        s[16],
        s[17],
        s[WHY_RUN],
        s[WHY_MOST],
        s[WHY_FENCE],
        s[13],
        s[14],
    );
    let raw_release = crate::queue::release_waited();
    {
        let most = LAND_STATS[0].swap(0, Ordering::Relaxed);
        let longest = LAND_STATS[1].swap(0, Ordering::Relaxed) as f64 / 1000.0;
        let r = raw_release.map(|us| us as f64 / 1000.0 / frames);
        tracing::debug!(
            "landed lists: at most {most} waiting at once for their reset, {longest:.2} ms the longest from a landing to its reset; \
             waiting to look at what queues hold, per frame: the title's queue calls {:.2} ms, its presents {:.2}, \
             fence signals {:.2}, the thread that looks after a landing {:.2}, the memory value watcher {:.2}",
            r[0],
            r[1],
            r[2],
            r[3],
            r[4],
        );
    }
    {
        let w: Vec<f64> = LATE_WAITED.iter().map(|w| w.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames).collect();
        tracing::debug!(
            "of the waiting for the card in settles, per frame, by what settled: a synchronous submission or present {:.1} ms, \
             a wait for a memory value {:.1}, title memory changed under shader writes {:.1}, \
             title memory read {:.1}, a step of ours {:.1}, lists in the air {:.1}, a blocking fence wait {:.1}",
            w[WHY_SYNC],
            w[WHY_VALUE],
            w[WHY_STALE],
            w[WHY_READ],
            w[WHY_RUN],
            w[WHY_MOST],
            w[WHY_FENCE],
        );
    }
    #[cfg(feature = "diagnostics")]
    {
        let r: Vec<u64> = READ_SETTLES.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        let n = r[0].max(1) as f64;
        tracing::debug!(
            "settles for title memory read per frame (with the relay): {:.1}, each {:.1} ms; flights in the air when \
             one began {:.1}, still in the air when it ended {:.1} (the card kept busy behind it), {:.1} of them \
             left nothing in the air (the card idle until the next submission is prepared); {:.1} ms of the \
             relay's waits for fetches of card copies' pieces ended inside them (a fetch runs behind every flight \
             sent before it, so pieces come down inside their own flight where they can); \
             of the settling submissions' steps, {:.0} of {:.0} came before the first one the flights block (those \
             could be done while waiting); settles for the sweep (at least {} ms apart): {:.2} a frame, {:.1} \
             ms a frame",
            r[0] as f64 / frames,
            r[3] as f64 / 1e3 / n,
            r[1] as f64 / n,
            r[2] as f64 / n,
            r[5] as f64 / frames,
            r[4] as f64 / 1e3 / frames,
            r[8] as f64 / n,
            r[9] as f64 / n,
            SWEEP_SETTLE_MS,
            r[6] as f64 / frames,
            r[7] as f64 / 1e3 / frames,
        );
        let l: Vec<u64> = FILL_LATE.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  fills of upload memory that met flights' writes when their submission began, per frame \
             (on: {}): {:.1}; done on the card in their list's prelude {:.1} ({:.3} MB, in {:.1} \
             lists' preludes, each a barrier that waits for the work before it, the copies and a barrier for the \
             scratch); the others on the CPU after the flights they meet: before their list's steps {:.1} waits \
             ({:.1} ms), the rest found those flights landed by then",
            u8::from(fill_late()),
            l[3] as f64 / frames,
            l[0] as f64 / frames,
            l[4] as f64 / 1e6 / frames,
            l[5] as f64 / frames,
            l[1] as f64 / frames,
            l[2] as f64 / 1e3 / frames,
        );
        tracing::debug!(
            "  tables' constant views in the fed graphics heap, read in the heap view with no copy: {:.1} a frame",
            CONSTANTS_IN_PLACE.swap(0, Ordering::Relaxed) as f64 / frames,
        );
        let c: Vec<f64> = CARD_CONSTANTS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "  constant views of bytes in a buffer on the card, a frame: tables' views of what flights write {:.1} \
             bound where they are, {:.1} copied on the card for not lying on 256 bytes, {:.1} for the view's room; \
             of memory the GPU owns {:.1} bound where they are, {:.1} copied for not lying on 256 bytes, {:.1} for \
             the view's room; root views of memory the GPU owns not on 256 bytes, copied {:.1}; of the tables' \
             views not on 256 bytes of their host buffer, {:.1} at a title address on 256 bytes, {:.1} inside a \
             piece: {:.1} filled on the CPU from its system copy (no copy), and copied on the card {:.1} of a \
             piece a program was declared to write, {:.1} with no scratch memory (a copy on the card is three \
             legacy barrier calls and ends an open render pass)",
            c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8], c[9], c[10], c[11],
        );
        let w: Vec<f64> = WIDE_REFRESH.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64).collect();
        let lw: Vec<f64> = crate::watch::LOCK_WAITS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64).collect();
        tracing::debug!(
            "the refreshes spread over threads per frame: {:.1} flushes, {:.1} ms of wall time, \
             {:.0} jobs (a copy each) of {:.1} ms in all (so {:.1} threads at once on average), the longest job of each \
             flush {:.1} ms summed, the submitting thread in jobs itself {:.1} ms (it stood {:.1} ms waiting for the \
             others); waits for the guards' lock {:.1} ms ({:.0} of 0.1 ms or more), for the write-watch journal's {:.1} \
             ms ({:.0}), all threads",
            w[0] / frames,
            w[1] / 1e3 / frames,
            w[2] / frames,
            w[3] / 1e3 / frames,
            w[3] / w[1].max(1.0),
            w[4] / 1e3 / frames,
            w[5] / 1e3 / frames,
            (w[1] - w[5]).max(0.0) / 1e3 / frames,
            lw[0] / 1e3 / frames,
            lw[2] / frames,
            lw[1] / 1e3 / frames,
            lw[3] / frames,
        );
        let p = crate::shadow::wide_stats().map(|v| v as f64);
        let notes = crate::stall::notes();
        tracing::debug!(
            "  the threads kept for work spread over threads, per frame: calls from the submitting side {:.1}, {:.1} ms \
             of wall time, {:.1} ms of it waiting for the kept threads after its own jobs; calls from the thread that \
             lands flights {:.1}, {:.1} ms, {:.1} ms waiting; jobs of another call run by a caller {:.1}; the stall \
             diagnostic's notes {:.0} and lock takers noted {:.0}",
            p[0] / frames,
            p[1] / 1e3 / frames,
            p[2] / 1e3 / frames,
            p[3] / frames,
            p[4] / 1e3 / frames,
            p[5] / 1e3 / frames,
            p[6] / frames,
            notes[0] as f64 / frames,
            notes[1] as f64 / frames,
        );
        let g = crate::shadow::gaps_stats().map(|v| v as f64);
        tracing::debug!(
            "  refreshes around ranges shaders of flights in the air may be writing, per frame: {:.0}, in {:.0} gaps",
            g[0] / frames,
            g[1] / frames,
        );
        let d = crate::shadow::snap_stats().map(|v| v as f64);
        tracing::debug!(
            "  shader-written ranges declared per frame: {:.0} declarations (their time: the phase \
             \"submission: shader-written ranges declared\"; {:.1} ms waiting for the copy's declared ranges' lock, {:.1} for the flights' counts', {:.1} for the snapshot's), each finding {:.1} \
             declared ranges and {:.1} flights' counted ranges in its copy on average; {:.0} found the snapshot's memory \
             without its lock, {:.1} snapshot buffers made ({:.1} ms); {:.1} MB noted for snapshots, taken in {:.1} \
             takings of {:.1} ms",
            d[0] / frames,
            d[2] / 1e3 / frames,
            d[3] / 1e3 / frames,
            d[4] / 1e3 / frames,
            d[1] / d[0].max(1.0),
            d[11] / d[0].max(1.0),
            d[12] / frames,
            d[6] / frames,
            d[7] / 1e3 / frames,
            d[10] / 1e6 / frames,
            d[8] / frames,
            d[9] / 1e3 / frames,
        );
        let k: Vec<[f64; 2]> = crate::safecopy::NOT_IN_PLACE
            .iter()
            .map(|r| [r[0].swap(0, Ordering::Relaxed) as f64 / frames, r[1].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames])
            .collect();
        tracing::debug!(
            "reads of title memory through the kernel per frame, by why not in place: into title memory {:.0} \
             ({:.1} MB), the runtime changing the mapping {:.0} ({:.1} MB), the guards' lock held {:.0} ({:.1} MB), view \
             memory not read-only by us now (open for writing, absent, an alias) {:.0} ({:.1} MB), memory the guards \
             do not keep (write-watched heaps, windows) {:.0} ({:.1} MB)",
            k[0][0], k[0][1], k[2][0], k[2][1], k[3][0], k[3][1], k[4][0], k[4][1], k[5][0], k[5][1],
        );
        let c: Vec<u64> = CARD_ORDER.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  done on the card in queue order instead of settling, per frame: title buffer copies whose bytes \
             flights write (on: {}) {:.1} ({:.3} MB; with {:.1} card copies of their bytes into other \
             copies over the destination that the submission refreshes after the copy), {:.1} left to the settle; \
             refreshes over bytes another copy's shaders write (on: {}) {:.1} followed by card \
             copies ({:.3} MB; {:.1} of them of copies not in the card's memory: windows), {:.1} left to the settle \
             (the first ones of each kind are said once, with why); {:.1} steps taken off the plan after the asking \
             (the title wrote their source under the flights' writes: copies, refreshes and fills), \
             and the waits that made {:.1} ms",
            u8::from(copy_late()),
            c[0] as f64 / frames,
            c[1] as f64 / 1e6 / frames,
            c[8] as f64 / frames,
            c[2] as f64 / frames,
            u8::from(refresh_late()),
            c[3] as f64 / frames,
            c[4] as f64 / 1e6 / frames,
            c[9] as f64 / frames,
            c[5] as f64 / frames,
            c[6] as f64 / frames,
            c[7] as f64 / 1e3 / frames,
        );
        let r: Vec<f64> = RECHECK.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "  steps taken off the plan after the asking, per frame, by why their source counted as written under \
             the flights' writes (not write-watched / the asking did not cover it / a 64 KiB page of it written \
             since the copy took it): title buffer copies {:.1} / {:.1} / {:.1}, refreshes (by piece) {:.1} / {:.1} / \
             {:.1}, fills {:.1} / {:.1} / {:.1}",
            r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7], r[8],
        );
        let f: Vec<u64> = READ_FIRST.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  the first blocked step of those settles, per frame: a fill of upload memory only one host copy's \
             shaders may write {:.1} (a copy on the card behind the flights could take it without the settle), \
             another fill {:.1}, a title buffer copy {:.1}, a read of ours {:.1}, a refresh of a copy over bytes \
             another copy's shaders write {:.1}, a step that may write title memory {:.1}; it read {:.3} MB on \
             average, and met {:.1} MB of declared shader writes",
            f[0] as f64 / frames,
            f[1] as f64 / frames,
            f[2] as f64 / frames,
            f[3] as f64 / frames,
            f[4] as f64 / frames,
            f[5] as f64 / frames,
            f[6] as f64 / 1e6 / n,
            f[7] as f64 / 1e6 / n,
        );
    }
    {
        let r: Vec<f64> = RELAY_STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "the relay per frame: {:.1} flights landed in {:.1} landings by the thread that copies back, \
             beside the submitting thread; that thread waited {:.1} ms for the card with nothing to land and {:.1} ms for \
             fetches of card copies' pieces, and was {:.1} ms landing in all (the frame line's \"copying back\" is its time; \
             \"settles\" above are waits of other threads for it)",
            r[1],
            r[0],
            r[2] / 1000.0,
            r[3] / 1000.0,
            r[4] / 1000.0,
        );
        if inflight_fetch() {
            let i: Vec<f64> = INFLIGHT_STATS.iter().map(|i| i.swap(0, Ordering::Relaxed) as f64 / frames).collect();
            tracing::debug!(
                "card copies' pieces fetched inside their flights per frame: {:.1} pieces \
                 ({:.2} MB) merged with no fetch of their own; {:.1} landings fetched after their flight (the wait above), {:.1} of \
                 them because a flight's pieces overflowed the slots",
                i[0],
                i[1] / (1 << 20) as f64,
                i[3],
                i[2],
            );
        }
    }
    {
        let [pages, runs, bytes] = crate::shadow::merged_stats().map(|n| n as f64 / frames);
        tracing::debug!(
            "title bytes put in under flights' shader writes per frame: {pages:.0} pages looked at, \
             {runs:.0} changed runs, {:.2} MB",
            bytes / (1 << 20) as f64
        );
    }
    Some(raw_release)
}

/// The ranges the shaders of `runs` may write, per host copy, as declared.
/// One list's lock at a time: a submission may name a list twice.
fn declared_writes<L: ListNotes>(runs: &[&L]) -> Vec<Declared<L::Copy>> {
    let mut back: Vec<Declared<L::Copy>> = Vec::new();
    for list in runs {
        list.gpu_writes(|shadow, address, len| declare(&mut back, shadow, address, len));
        // What the list's card copies write ([`copy_late`]).
        list.card_declared(|shadow, address, len| declare(&mut back, shadow, address, len));
    }
    back
}

/// [`declared_writes`]' note of `len` bytes from `address` of host copy
/// `shadow` declared written: each range once per copy, in the order first
/// declared.
fn declare<C>(back: &mut Vec<Declared<C>>, shadow: &std::sync::Arc<C>, address: usize, len: usize) {
    let range = (address, address + len);
    match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
        Some((_, ranges)) => {
            if !ranges.contains(&range) {
                ranges.push(range);
            }
        }
        None => back.push((shadow.clone(), vec![range])),
    }
}

/// What a submission sent ahead keeps of its lists for its landing
/// ([`Sent`]): [`declared_writes`], its [`Closed`] ranges ([`close`]), the title memory its
/// texture read-backs write, and its bottom-of-pipe writes.
struct SentRanges<C = crate::shadow::Shadow> {
    back: Vec<Declared<C>>,
    closed: Vec<Closed<C>>,
    backs: Vec<(usize, usize)>,
    writes: Vec<(usize, crate::queue::Written, usize, u64)>,
}

/// [`SentRanges`] of the lists `runs`, in one pass over them that takes
/// each list's deferred work once: each of the four gathered list by list,
/// in the lists' order, as four passes would. Each bottom-of-pipe write
/// counts from the signal behind its list's group (`groups_of` per list,
/// `marks` per group; `fence` where its group has none, the last).
fn sent_ranges<L: ListNotes>(runs: &[&L], groups_of: &[usize], marks: &[u64], fence: u64) -> SentRanges<L::Copy> {
    let mut sent = SentRanges { back: Vec::new(), closed: Vec::new(), backs: Vec::new(), writes: Vec::new() };
    for (i, list) in runs.iter().enumerate() {
        // (A list past `groups_of`'s end has no group: none of its writes,
        // as a pass over the two side by side stops there.)
        let mark = groups_of.get(i).map(|&group| marks.get(group).copied().unwrap_or(fence));
        list.deferred_sent(
            |shadow, address, len| declare(&mut sent.back, shadow, address, len),
            |at, [row, rows, pitch]| {
                if row > 0 && rows > 0 {
                    let span = rows.saturating_sub(1).saturating_mul(pitch).saturating_add(row);
                    sent.backs.push((at, at.saturating_add(span)));
                }
            },
            |at, what, bytes| {
                if let Some(mark) = mark {
                    sent.writes.push((at, what, bytes, mark));
                }
            },
        );
        // What the list's card copies write ([`copy_late`]), after its
        // shaders' as in [`declared_writes`].
        list.card_declared(|shadow, address, len| declare(&mut sent.back, shadow, address, len));
        list.card_closed(|copy, address, len, from| close(&mut sent.closed, copy, address, len, from));
    }
    sent
}

/// After `list` has run: the texels its read-backs copied into host
/// buffers of ours go to the title's memory (`HostList::defer_read_back`).
///
/// A submission that is waited for did this itself. One sent ahead
/// ([`late`]) did not, at any stage: the flights' lists were settled
/// without it, so the title read a buffer nobody wrote, as before read-backs
/// were made (the exposure metering's two small float targets, every frame).
fn read_backs(list: &HostList) {
    // Diagnostics: the constants the list read in the heap view, against
    // what they held at its submission.
    #[cfg(feature = "diagnostics")]
    list.deferred().heap_constants.compare();
    let texture_backs = std::mem::take(&mut list.deferred().texture_backs);
    if !texture_backs.is_empty() {
        crate::copyback::ran(texture_backs);
    }
    let readback_backs = std::mem::take(&mut list.deferred().readback_backs);
    if !readback_backs.is_empty() {
        crate::copyback::readbacks::land(readback_backs);
    }
    for (buffer, at, [row, rows, pitch]) in &list.deferred().backs {
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of ours, written by the list that has
        // run; the title's destination holds every row (checked when the
        // copy was recorded).
        unsafe {
            if buffer.Map(0, None, Some(&mut data)).is_ok() && !data.is_null() {
                let from = data.cast::<u8>().cast_const();
                for line in 0..*rows {
                    std::ptr::copy_nonoverlapping(from.add(line * row.next_multiple_of(256)), (*at as *mut u8).add(line * pitch), *row);
                }
                buffer.Unmap(0, None);
            }
        }
    }
}

/// After the card ran what declared `back`: what shaders wrote there goes
/// into title memory, and the ranges are done with.
fn hand_back(back: &[Declared]) {
    let _zone = larp_tracy::zone!("hand back what shaders wrote");
    // Every range first (the pieces that differ, found on several threads),
    // then the merges, in order. Each byte compared once: the world
    // declares dozens of views of its 174 MB heap that overlap almost
    // entirely, and comparing every one whole was gigabytes a frame
    // (0.3-0.5 s) for the few MB shaders wrote. Only ranges that overlap or
    // touch are joined: what lies between two was not given to shaders
    // (the snapshot does not hold it).
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            // Done before (`Host::card_back`).
            continue;
        }
        let mut sorted = declared.clone();
        sorted.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (from, to) in sorted {
            match spans.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => spans.push((from, to)),
            }
        }
        work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
    }
    #[cfg(feature = "diagnostics")]
    let scanning = std::time::Instant::now();
    let found = crate::shadow::find_all(&work);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    for ((shadow, from, to), found) in work.iter().zip(found) {
        let written = shadow.copy_back_with(*from, to - from, found);
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::compared(*from, to - from, written);
    }
    for (shadow, declared) in back {
        shadow.copy_back_done(declared);
    }
}

impl Host {
    /// Whether the host runs mesh shaders at shader model 6.6 (translated
    /// mesh shaders need both); logged once.
    pub(crate) fn mesh_shaders(&self) -> bool {
        static MESH: OnceLock<bool> = OnceLock::new();
        *MESH.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            // SAFETY: each query writes its own structure of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS7,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
                    && self
                        .device
                        .CheckFeatureSupport(
                            D3D12_FEATURE_SHADER_MODEL,
                            (&raw mut model).cast(),
                            size_of_val(&model) as u32,
                        )
                        .is_ok()
            };
            let mesh = ok
                && options.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
                && model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
            tracing::info!(supported = mesh, "host device: mesh shaders");
            mesh
        })
    }

    /// The host device as `ID3D12Device10` if it reports relaxed format
    /// casting (`D3D12_OPTIONS12.RelaxedFormatCastingSupported`): what makes
    /// a texture castable to formats outside its family
    /// (`crate::formatviews`); with the answer and whether the device has
    /// that interface. Asked once.
    pub(crate) fn format_casting(&self) -> (Option<&'static ID3D12Device10>, bool, bool) {
        static CASTING: OnceLock<(Option<ID3D12Device10>, bool, bool)> = OnceLock::new();
        let (device, relaxed, device10) = CASTING.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
            // SAFETY: writes `options` of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS12,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let relaxed = ok && options.RelaxedFormatCastingSupported.as_bool();
            let device = self.device.cast::<ID3D12Device10>().ok();
            let device10 = device.is_some();
            (device.filter(|_| relaxed), relaxed, device10)
        });
        (device.as_ref(), *relaxed, *device10)
    }

    /// The host device as `ID3D12Device10`, whose creation calls take a
    /// texture's first layout (`crate::resource` `host_texture`).
    pub(crate) fn device10(&self) -> Option<&'static ID3D12Device10> {
        static DEVICE: OnceLock<Option<ID3D12Device10>> = OnceLock::new();
        DEVICE.get_or_init(|| self.device.cast().ok()).as_ref()
    }

    /// Whether the host GPU supports the depth bounds test; logged once.
    pub(crate) fn depth_bounds(&self) -> bool {
        static BOUNDS: OnceLock<bool> = OnceLock::new();
        *BOUNDS.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
            // SAFETY: writes `options` of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS2,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let supported = ok && options.DepthBoundsTestSupported.as_bool();
            tracing::info!(supported, "host device: depth bounds test");
            supported
        })
    }

    /// A new direct list, open for recording on one of this thread's allocators.
    #[track_caller]
    pub(crate) fn new_list(&self) -> windows::core::Result<HostList> {
        self.new_list_of(crate::allocators::DIRECT)
    }

    /// A new list of allocator kind `alloc_kind` (`DIRECT` or `COMPUTE`), open
    /// for recording on one of this thread's allocators.
    #[track_caller]
    pub(crate) fn new_list_of(&self, alloc_kind: usize) -> windows::core::Result<HostList> {
        self.counted_list(true, alloc_kind)
    }

    /// A new direct list, closed and on no allocator, as one given back is
    /// ([`HostList::release`]): [`HostList::reset`] opens it.
    #[allow(dead_code)]
    #[track_caller]
    pub(crate) fn new_closed_list(&self) -> windows::core::Result<HostList> {
        self.new_closed_list_of(crate::allocators::DIRECT)
    }

    /// A new list of allocator kind `alloc_kind` (`DIRECT` or `COMPUTE`),
    /// closed and on no allocator.
    #[track_caller]
    pub(crate) fn new_closed_list_of(&self, alloc_kind: usize) -> windows::core::Result<HostList> {
        self.counted_list(false, alloc_kind)
    }

    #[track_caller]
    fn counted_list(&self, open: bool, alloc_kind: usize) -> windows::core::Result<HostList> {
        crate::made::at("host list", 0);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let before = private_bytes();
        let list = self.make_list(open, alloc_kind);
        LISTS[0].fetch_add(1, Ordering::Relaxed);
        // (May shrink while a list is made, on another thread's account:
        // added as it is, the sum is what counts.)
        #[cfg(feature = "diagnostics")]
        LISTS[2].fetch_add(private_bytes().wrapping_sub(before), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::HostLists, 1);
            add(C::HostListNs, started.elapsed().as_nanos() as u64);
        }
        list
    }

    /// An allocator and a closed list of their own (`DIRECT`), for the card
    /// copies' lists ([`CardWork`], [`RelayFetch`]): sent and waited for on
    /// threads of their own, they keep their allocators.
    #[track_caller]
    fn own_pair(&self) -> Option<Prelude> {
        self.own_pair_of(D3D12_COMMAND_LIST_TYPE_DIRECT)
    }

    /// An allocator and a closed list of `list_type` of their own.
    #[track_caller]
    fn own_pair_of(&self, list_type: D3D12_COMMAND_LIST_TYPE) -> Option<Prelude> {
        crate::made::at(
            if list_type == D3D12_COMMAND_LIST_TYPE_COMPUTE {
                "compute allocator and list"
            } else {
                "allocator and list"
            },
            0,
        );
        // SAFETY: plain object creation.
        let made: windows::core::Result<Prelude> = unsafe {
            (|| {
                let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(list_type)?;
                let list: ID3D12GraphicsCommandList =
                    self.device.CreateCommandList(0, list_type, &allocator, None)?;
                list.Close()?;
                Ok((allocator, list))
            })()
        };
        match made {
            Ok(pair) => Some(pair),
            Err(e) => {
                tracing::warn!(error = %e, "copies in the card's memory: no allocator and list");
                None
            }
        }
    }

    /// A closed list of `kind` (`crate::allocators`) on no allocator, for a
    /// list of ours opened on the allocators of the thread that records it
    /// (preludes, lists behind, the sends ahead of a submission).
    #[track_caller]
    fn closed_list(&self, kind: usize) -> Option<ID3D12GraphicsCommandList> {
        crate::made::at(
            match kind {
                crate::allocators::COPY => "copy list",
                crate::allocators::COMPUTE => "compute list",
                _ => "list",
            },
            0,
        );
        match crate::allocators::closed_list(kind, &self.device) {
            Ok(list) => Some(list),
            Err(e) => {
                tracing::warn!(error = %e, "host lists: no list of our own");
                None
            }
        }
    }

    /// [`Host::closed_list`] for a host list's prelude or list behind of
    /// allocator kind `alloc_kind`, counted as a prelude ([`LISTS`]).
    #[track_caller]
    fn prelude_list_of(&self, alloc_kind: usize) -> Option<ID3D12GraphicsCommandList> {
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        self.closed_list(alloc_kind)
    }

    /// A host list of `alloc_kind`, open on one of this thread's allocators or
    /// closed on none.
    fn make_list(&self, open: bool, alloc_kind: usize) -> windows::core::Result<HostList> {
        let _zone = larp_tracy::zone!("host list made");
        let (lease, list) = if open {
            let (lease, list) = crate::allocators::create(alloc_kind, &self.device)?;
            (Some(lease), list)
        } else {
            (None, crate::allocators::closed_list(alloc_kind, &self.device)?)
        };
        {
            let prelude = OnceLock::new();
            #[cfg(feature = "diagnostics")]
            crate::passes::watch(&list);
            let list7 = list.cast::<ID3D12GraphicsCommandList7>()?;
            Ok(HostList {
                list,
                list7,
                alloc_kind,
                pending_barriers: Mutex::default(),
                has_pending_barriers: std::sync::atomic::AtomicBool::new(false),
                needs_direct_retry: std::sync::atomic::AtomicBool::new(false),
                recorded_commands: std::sync::atomic::AtomicBool::new(false),
                deferred: Mutex::default(),
                held_lately: Default::default(),
                scratch: Mutex::default(),
                named: Mutex::default(),
                entries: Mutex::default(),
                away: Mutex::default(),
                twins: Mutex::default(),
                pass_state: std::sync::atomic::AtomicBool::new(false),
                uses_changed: std::sync::atomic::AtomicU64::new(0),
                texture_writes: std::sync::atomic::AtomicU64::new(0),
                prelude,
                behind: OnceLock::new(),
                leases: Mutex::new([lease, None, None]),
                pipelines: Mutex::default(),
                budget: OnceLock::new(),
                card_budget: OnceLock::new(),
                indirect_args: Mutex::default(),
                card_constants: Mutex::default(),
                card_reads: Mutex::default(),
                repeat: std::sync::atomic::AtomicU8::new(0),
                card_fills: Mutex::default(),
                card_declared: Mutex::default(),
                card_closed: Mutex::default(),
                id: std::sync::atomic::AtomicU64::new(fresh_id()),
                refresh_epoch: std::sync::atomic::AtomicU64::new(0),
                gpu_write_epoch: GpuWriteEpoch::new(),
                _alive: Counted::new(),
                queries: crate::query::OnList::default(),
                zones: crate::cardzones::OnList::default(),
                notes: Mutex::default(),
                #[cfg(feature = "diagnostics")]
                stamps: OnceLock::new(),
                #[cfg(feature = "diagnostics")]
                barrier_marks: Mutex::default(),
            })
        }
    }

    /// The card's clock ([`CARD_CLOCK_US`]), made at the first send.
    fn card_clock(&self) -> Option<&'static CardClock> {
        static CLOCK: OnceLock<Option<CardClock>> = OnceLock::new();
        static WATCH: std::sync::Once = std::sync::Once::new();
        let clock = CLOCK
            .get_or_init(|| {
                // SAFETY: plain fences on our device.
                let fence = || unsafe { self.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok();
                let now = std::time::Instant::now();
                Some(CardClock {
                    fences: [fence()?, fence()?],
                    host: self.fences.clone(),
                    state: Mutex::new(ClockState {
                        sent: [0; 2],
                        idle: [Some(now); 2],
                        none: None,
                        waits: Default::default(),
                        held: [None; 2],
                        both: None,
                    }),
                    sent: [std::sync::Condvar::new(), std::sync::Condvar::new()],
                    waits: [std::sync::Condvar::new(), std::sync::Condvar::new()],
                })
            })
            .as_ref()?;
        WATCH.call_once(|| {
            for queue in [crate::queues::GRAPHICS, crate::queues::COMPUTE] {
                let name = format!("larp-card-clock-{}", crate::queues::name(queue));
                if let Err(e) = std::thread::Builder::new().name(name).spawn(move || card_clock_watch(clock, queue)) {
                    tracing::warn!(error = %e, "card's clock: no thread; its idle times stay 0");
                }
                let name = format!("larp-card-clock-{}-held", crate::queues::name(queue));
                if let Err(e) = std::thread::Builder::new().name(name).spawn(move || card_clock_held(clock, queue)) {
                    tracing::warn!(error = %e, "card's clock: no thread; its held times stay 0");
                }
            }
        });
        Some(clock)
    }

    /// A direct list for the sends ahead of a submission ([`Host::small_send`]
    /// and the others), open on one of this thread's allocators.
    fn small_list(&self) -> Option<Small> {
        self.small_list_of(crate::allocators::DIRECT)
    }

    /// For `crate::copyback`: records a direct copy-back list (`Small`) when a
    /// `COMPUTE` submission writes readback textures currently in graphics-only
    /// or `DIRECT_QUEUE_*` layouts, so copy-back bracket transitions run on
    /// `queues[GRAPHICS]` without dropping barriers.
    pub(crate) fn record_direct_behind(
        &self,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
    ) -> Option<Small> {
        let (lease, list) = self.small_list()?;
        crate::cardzones::layer(&list, false, "layer: copies back behind the lists (graphics)");
        record(&list);
        crate::cardzones::layer_close(&list);
        // SAFETY: an open direct small list of ours.
        if let Err(e) = unsafe { list.Close() } {
            fail(format_args!("a graphics copy-back list did not close ({e})"));
        }
        Some((lease, list))
    }

    /// A list of allocator kind `alloc_kind` (`DIRECT` or `COMPUTE`), open on
    /// one of this thread's allocators: one whose submission has finished, or a
    /// new one. [`keep_small_of`] keeps it once it is closed and sent.
    fn small_list_of(&self, alloc_kind: usize) -> Option<Small> {
        let finished = FINISHED.load(Ordering::Acquire);
        let slot = small_pool_index(alloc_kind);
        let kept = {
            let mut pools = SMALL_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            let pool = &mut pools[slot];
            // Those whose submission has finished give their allocators back.
            for (_, lease, ..) in pool.iter_mut().filter(|(n, ..)| *n <= finished) {
                *lease = None;
            }
            pool.iter().position(|(n, ..)| *n <= finished).map(|i| pool.swap_remove(i).2)
        };
        let list = match kept {
            Some(list) => list,
            None => self.closed_list(alloc_kind)?,
        };
        match crate::submitzones::host(|| crate::allocators::open(alloc_kind, &list)) {
            Ok(lease) => Some((lease, list)),
            Err(e) => {
                tracing::warn!(error = %e, "submissions: a list sent ahead of one did not open");
                None
            }
        }
    }

    /// A list of ours (of allocator kind `alloc_kind`) with the title's wait
    /// for earlier work as `crate::barriers::sync_wait` records it, for a title
    /// list submitted again with no reset since ([`Repeat`]): one of the small
    /// lists, kept until submission `number` has finished, so that no list is
    /// sent again while it may be on the card. `None` where no list could be
    /// had, the wait not be recorded or the list not be closed.
    fn sync_list(&self, number: u64, alloc_kind: usize) -> Option<ID3D12CommandList> {
        let (lease, list) = self.small_list_of(alloc_kind)?;
        crate::cardzones::layer(&list, false, "layer: title's waits for earlier work, recorded again");
        let recorded = crate::barriers::sync_on_for(&list, alloc_kind == crate::allocators::COMPUTE).is_ok();
        // (A list not sent is not closed for the card's times: they are
        // not read.)
        if recorded {
            crate::cardzones::layer_close(&list);
        }
        // SAFETY: an open list of ours; closed also where nothing was
        // recorded, as a list kept is.
        let closed = unsafe { list.Close() }.is_ok();
        let out = if recorded && closed { list.cast().ok() } else { None };
        keep_small_of(number, alloc_kind, (lease, list), Vec::new());
        out
    }

    /// Ahead of submission `number`'s lists, and of the card's other copies
    /// ([`Host::card_before`]): the bytes of taken buffers of the
    /// write-combined heap and of buffer objects waiting to go up to their
    /// copies (`crate::shadow::owned_sends`, `crate::wcheap`,
    /// `crate::bufobj`).
    ///
    /// Buffer objects' and taken buffers' go to the copy queue
    /// ([`Host::copy_send`]), in the order they were taken, and order
    /// neither host queue: every host submission from this one on goes
    /// behind them ([`Host::behind_copies`]). Each was taken at the title's
    /// event for its bytes (a write lock's close, initial data, a use under
    /// an open lock), into a buffer of its own in the card's memory. On the
    /// console a CPU write there is seen by all GPU work that has not run, so
    /// the title itself keeps lists still to run from depending on those
    /// bytes as they were: a buffer object no shader writes (it leaves the
    /// class otherwise), and a taken ring member is written by the CPU again
    /// only once the lists of its last use are behind the title's latency
    /// limit, their async work joined to the graphics queue.
    /// Nothing the layer's own work in a list does reads or writes
    /// these copies (their shader writes are not declared, compared or
    /// copied back).
    ///
    /// A readback object's (`crate::copyback`) stays on the graphics queue
    /// behind every compute flight the card may still run: the layer copies
    /// it back behind its writers, and no rule of the title's read so far
    /// orders a CPU write into it against that.
    ///
    /// When `inline` is `Some`, non-readback uploads append to `inline` to be
    /// recorded into one direct copy list on the graphics queue alongside the
    /// fed heap's copies; otherwise they go to the dedicated copy queue.
    fn small_send(&self, number: u64, inline: Option<&mut Vec<CopyUp>>) {
        let _zone = larp_tracy::zone!("small_send");
        let owned = if crate::shadow::owned_sends_waiting() { crate::shadow::owned_sends(number) } else { Vec::new() };
        if owned.is_empty() {
            return;
        }
        let (owned, up): (Vec<_>, Vec<_>) = owned.into_iter().partition(|send| send.copy.readback().is_some());
        if !up.is_empty() {
            let copies: Vec<CopyUp> = up
                .iter()
                .map(|send| CopyUp {
                    class: if send.copy.uploaded() { CopyClass::Object } else { CopyClass::Taken },
                    to: send.copy.buffer.clone(),
                    from: send.upload.clone(),
                    offset: send.offset,
                    at: 0,
                    len: send.len,
                })
                .collect();
            match inline {
                Some(out) => out.extend(copies),
                None => {
                    self.copy_send(number, &copies);
                }
            }
            // Until this submission has finished (it is counted started),
            // whose queue runs behind the copies: the copies they go into,
            // and the upload buffers of their own (an arena's piece is kept
            // by its arena until then).
            for send in up {
                if send.own_buffer() {
                    retire(send.upload);
                }
                retire(send.copy);
            }
        }
        if owned.is_empty() {
            return;
        }
        self.graphics_send(crate::queues::SEND_READBACK, |t| owned.iter().any(|send| t.names(std::sync::Arc::as_ptr(&send.copy) as usize)));
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list to send readback objects' bytes up"));
        };
        crate::cardzones::layer(&list, true, "layer: readback objects' bytes up");
        // SAFETY: the list's last submission finished; live buffers (held
        // with the list until this one has).
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                // What shaders of submissions before wrote, first.
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
                // In the order they were made: a later one holds later bytes.
                for send in &owned {
                    list.CopyBufferRegion(&send.copy.buffer, 0, &send.upload, send.offset, send.len);
                }
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(list.cast()?)]);
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("readback objects' bytes could not be sent up ({e})"));
        }
        self.card_sent(crate::queues::GRAPHICS);
        let mut held: Vec<std::sync::Arc<crate::shadow::Shadow>> = Vec::new();
        for send in owned {
            // Until this submission has finished (it is counted started);
            // an arena's piece is kept by its arena until then.
            if send.own_buffer() {
                retire(send.upload);
            }
            held.push(send.copy);
        }
        keep_small(number, (lease, list), held);
    }

    /// Records `copies` (fed heap and non-readback small buffer uploads) into a
    /// single closed direct command list for the graphics queue, preserving
    /// overlapping copy order via [`copy_runs`] with enhanced global barriers
    /// (`INLINE_COPY_BETWEEN` between overlapping runs and `INLINE_COPY_AFTER`
    /// at the end so all subsequent GPU work sees the copied bytes).
    fn record_inline_copies(
        &self,
        number: u64,
        copies: &[CopyUp],
        batch_into_lists: bool,
        queue: usize,
    ) -> Option<(usize, ID3D12CommandList)> {
        let _zone = larp_tracy::zone!("record_inline_copies");
        if copies.is_empty() {
            return None;
        }
        let places: Vec<(usize, u64, u64)> = copies.iter().map(|c| (c.to.as_raw() as usize, c.at, c.len)).collect();
        let runs = copy_runs(&places);
        if runs.is_empty() {
            return None;
        }
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list for inline fed heap and buffer copies"));
        };
        crate::cardzones::layer(&list, !batch_into_lists, "layer: fed heap and buffer copies");
        // SAFETY: the list's last submission finished; buffers are kept alive by
        // staging arenas (`taken(_, number)`) or `retire` until `number` finishes.
        let closed: windows::core::Result<ID3D12CommandList> = unsafe {
            (|| -> windows::core::Result<ID3D12CommandList> {
                for (run_idx, run) in runs.iter().enumerate() {
                    if run_idx > 0 {
                        crate::barriers::global_on(&list, &[crate::barriers::INLINE_COPY_BETWEEN])?;
                    }
                    for copy in run.iter().map(|&i| &copies[i]) {
                        list.CopyBufferRegion(&copy.to, copy.at, &copy.from, copy.offset, copy.len);
                    }
                }
                crate::barriers::global_on(&list, &[crate::barriers::INLINE_COPY_AFTER])?;
                if batch_into_lists {
                    crate::cardzones::layer_close(&list);
                    crate::cardzones::layer_front(&list, queue);
                } else {
                    crate::cardzones::layer_close_deferred(&list);
                }
                crate::submitzones::host(|| list.Close())?;
                list.cast()
            })()
        };
        let cmd = match closed {
            Ok(cmd) => cmd,
            Err(e) => fail(format_args!("inline fed heap and buffer copies could not be recorded ({e})")),
        };
        let raw = list.as_raw() as usize;
        keep_small(number, (lease, list), Vec::new());
        Some((raw, cmd))
    }

    /// A list of the copy queue's for [`Host::copy_send`], open on one of
    /// this thread's copy allocators: one whose submission has finished, or
    /// a new one. [`keep_copy`] keeps it once it is closed and sent.
    fn copy_list(&self) -> Option<Small> {
        let finished = FINISHED.load(Ordering::Acquire);
        let kept = {
            let mut pool = COPY_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            // Those whose submission has finished give their allocators back.
            for (_, lease, _) in pool.iter_mut().filter(|(n, ..)| *n <= finished) {
                *lease = None;
            }
            pool.iter().position(|(n, ..)| *n <= finished).map(|i| pool.swap_remove(i).2)
        };
        let list = match kept {
            Some(list) => list,
            None => self.closed_list(crate::allocators::COPY)?,
        };
        match crate::submitzones::host(|| crate::allocators::open(crate::allocators::COPY, &list)) {
            Ok(lease) => Some((lease, list)),
            Err(e) => {
                tracing::warn!(error = %e, "copy queue: no list");
                None
            }
        }
    }

    /// Ensures `copy_queue` waits once on `fences[GRAPHICS]` for any prior
    /// graphics-inline buffer copies before writing the fed heap, buffer
    /// objects, or taken buffers on `copy_queue` (transition when async compute
    /// first activates).
    fn copies_behind_inline(&self, copies: &[CopyRef<'_>]) {
        let inline_at = self.inline_copy_at.load(Ordering::Acquire);
        let waited = self.copy_waited_inline.load(Ordering::Relaxed);
        let Some(value) = copy_send_needs_inline_wait(copies.iter().map(|c| c.class), inline_at, waited) else {
            return;
        };
        self.copy_waited_inline.store(value, Ordering::Relaxed);
        // SAFETY: a plain query.
        if unsafe { self.fences[crate::queues::GRAPHICS].GetCompletedValue() } >= value {
            return;
        }
        // SAFETY: our copy queue and graphics fence, at a value already
        // signalled on the graphics queue by an earlier submission.
        if let Err(e) = unsafe { self.copy_queue.Wait(&self.fences[crate::queues::GRAPHICS], value) } {
            fail(format_args!("the copy queue could not be told to wait for prior inline graphics copies ({e})"));
        }
    }

    /// Ahead of submission `number`'s lists, under the submission lock:
    /// `copies` go to the copy queue in the order given, which is the order
    /// their bytes were taken ([`copy_runs`]: a copy all of whose bytes
    /// later ones write is left out; each run is a list of its own and an
    /// `ExecuteCommandLists` call of its own, in order, its copies writing no
    /// byte another copy of the run writes; a byte two runs write is written
    /// by the later run last, the calls finishing in order on the queue).
    /// The copy queue's fence is signalled behind them where the next host
    /// submission's queue goes behind them ([`Host::behind_copies`]), so
    /// that one submission's sends of every class take one signal. The lists
    /// are used again once submission `number` has finished; what they read
    /// and write (the upload buffers and the destinations) is the caller's
    /// to keep until then. The lists sent come back (for the counts).
    pub(crate) fn copy_send_refs(&self, number: u64, copies: &[CopyRef<'_>]) -> usize {
        let _zone = larp_tracy::zone!("copy_send");
        if copies.is_empty() {
            return 0;
        }
        self.copies_behind_inline(copies);
        let places: Vec<(usize, u64, u64)> = copies.iter().map(|c| (c.to.as_raw() as usize, c.at, c.len)).collect();
        let runs = copy_runs(&places);
        let lists = runs.len();
        for run in runs {
            let Some((lease, list)) = self.copy_list() else {
                fail(format_args!("no list for the copy queue"));
            };
            // SAFETY: the list's last submission finished; live buffers (the
            // caller keeps them until this one has).
            let sent = unsafe {
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    for copy in run.iter().map(|&i| &copies[i]) {
                        list.CopyBufferRegion(copy.to, copy.at, copy.from, copy.offset, copy.len);
                    }
                    list.Close()?;
                    self.copy_queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                    Ok(())
                })
            };
            if let Err(e) = sent {
                fail(format_args!("copies could not be sent on the copy queue ({e})"));
            }
            keep_copy(number, (lease, list));
            // Summed here, one count of each class per list.
            let mut counts = [0u64; 2 * COPY_CLASSES];
            for copy in run.iter().map(|&i| &copies[i]) {
                counts[2 * copy.class as usize] += 1;
                counts[2 * copy.class as usize + 1] += copy.len;
            }
            for (sum, n) in COPY_COUNTS.iter().zip(counts).filter(|(_, n)| *n > 0) {
                sum.fetch_add(n, Ordering::Relaxed);
            }
            COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
            COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
        }
        lists
    }

    /// Thin owned-slice wrapper over [`Host::copy_send_refs`].
    pub(crate) fn copy_send(&self, number: u64, copies: &[CopyUp]) -> usize {
        if copies.is_empty() {
            return 0;
        }
        let refs: Vec<CopyRef<'_>> = copies.iter().map(CopyUp::as_ref).collect();
        self.copy_send_refs(number, &refs)
    }

    /// Host queue `queue` runs nothing sent to it from here on before the
    /// copy queue has run everything sent to it so far ([`Host::copy_send`]):
    /// the copy queue's fence signalled behind what it was sent since its
    /// last signal, and a wait on the queue for that value, unless the
    /// queue was told to wait for that much before or the fence has reached
    /// it. Counted ([`COPY_WAITS`]) where the queue was not behind it yet.
    /// Called under the submission lock, as [`Host::copy_send`] is; taken
    /// under the lock of [`Host::copy_waited`], so that whatever any thread
    /// sends to the queue after it returns is behind the copies.
    fn behind_copies(&self, queue: usize) {
        if COPIES_UNSIGNALLED.swap(false, Ordering::Relaxed) {
            let value = self.copy_sent.load(Ordering::Acquire) + 1;
            // SAFETY: our queue and its fence.
            if let Err(e) = unsafe { self.copy_queue.Signal(&self.copy_fence, value) } {
                fail(format_args!("the copy queue's fence could not be signalled ({e})"));
            }
            self.copy_sent.store(value, Ordering::Release);
            COPY_COUNTS[COPY_SIGNAL_COUNT].fetch_add(1, Ordering::Relaxed);
        }
        let value = self.copy_sent.load(Ordering::Acquire);
        let mut waited = self.copy_waited.lock().unwrap_or_else(|e| e.into_inner());
        if value <= waited[queue] {
            return;
        }
        waited[queue] = value;
        COPY_WAITS[0].fetch_add(1, Ordering::Relaxed);
        // SAFETY: a plain query.
        if unsafe { self.copy_fence.GetCompletedValue() } >= value {
            return;
        }
        // SAFETY: our queue and the copy queue's fence, at a value whose
        // signal is on the copy queue.
        if let Err(e) = unsafe { self.queues[queue].Wait(&self.copy_fence, value) } {
            fail(format_args!("a host queue could not be told to wait for the copy queue ({e})"));
        }
        COPY_WAITS[1].fetch_add(1, Ordering::Relaxed);
        crate::cardzones::behind(queue, crate::cardzones::WAIT_COPY);
    }

    /// Ahead of submission `number`'s lists and of everything else of it:
    /// the pieces' bytes waiting to go up (`crate::pieces`), on the copy
    /// queue, as the title's pager puts its page mappings on a copy queue of
    /// its own that nothing orders against its other queues. Every host
    /// submission from this one on goes behind them
    /// ([`Host::behind_copies`]).
    ///
    /// A piece's memory is a chunk of a reserved buffer, mapped on the
    /// graphics queue (`crate::sparse`): the mappings of every chunk taken
    /// so far go out first here, which holds those of every copy taken (a
    /// piece takes its chunks before its bytes are queued), and the copy
    /// queue goes behind them ([`Host::copies_behind_tiles`]).
    fn pieces_send(&self, number: u64) {
        let _zone = larp_tracy::zone!("pieces_send");
        let copies = crate::pieces::take();
        if copies.is_empty() {
            return;
        }
        crate::sparse::send(self);
        self.copies_behind_tiles();
        self.copy_send(number, &copies);
        crate::pieces::sent(&copies);
        // Until this submission has finished (it is counted started), whose
        // queue runs behind the copies: the upload memory, and the buffer
        // written (a piece's own buffer is let go when its piece's release
        // has settled, which can be before the copy has run).
        for c in copies {
            retire(c.from);
            retire(c.to);
        }
    }

    /// Ahead of submission `number`'s lists: what waits in
    /// `crate::texevents`. The slots showing textures whose memory was
    /// released keep them for the lists that may still read them
    /// (`crate::texevents::linger`), and are made null last here, once
    /// those have finished; one list moves the textures filled again to
    /// the copy state, copies every upload, and moves every texture of the
    /// drain to the shader-read state, where they stay; then the slots the
    /// events wrote are made, but those held on what they showed
    /// (`crate::texevents::hold`); then the held slots whose texture's
    /// copy now runs before every list that may read them, or whose texture
    /// left the registry.
    fn texture_send(&self, number: u64) {
        let _zone = larp_tracy::zone!("texture_send");
        // The mip handles' first: a handle's slots are made again after its
        // texture's copies, under the same holds.
        self.mips_send(number);
        if let Some(drained) = crate::texevents::take() {
            self.texture_drain(number, drained);
        }
        let due = crate::texevents::due();
        if !due.is_empty() {
            let began = std::time::Instant::now();
            for handle in due {
                crate::descriptor::mirror_now(handle);
                crate::texevents::tried(handle);
            }
            crate::texevents::flips_took(began.elapsed().as_micros() as u64);
        }
        // Last, so that a slot held on a released texture is flipped
        // first: the slots whose released texture no list reads any more.
        for (handle, hosted) in crate::texevents::lingered(finished()) {
            // (A slot shows only a texture that was made.)
            if let Some(texture) = hosted.made()
                && crate::descriptor::unmake_shown(handle, texture)
            {
                crate::slotfree::nulled(
                    handle,
                    false,
                    || "a released texture of the registry".to_string(),
                    || "by the end of a linger".to_string(),
                );
                crate::texevents::nulled();
            }
        }
    }

    /// [`Host::texture_send`]'s drain of what the events queued.
    fn texture_drain(&self, number: u64, drained: crate::texevents::Drained) {
        // Slots showing a texture whose memory was released keep it for
        // the lists that may still read them (`crate::texevents::linger`).
        for (handle, hosted) in drained.unbind {
            crate::texevents::linger(handle, hosted, number);
        }
        if !drained.uploads.is_empty() {
            // (Its textures are the title's streamed ones, named by views
            // in heaps: not tracked per flight.)
            self.graphics_send(crate::queues::SEND_EVENT_TEXTURES, |_| false);
            let read = crate::texevents::shader_read();
            let Some((lease, list)) = self.small_list() else {
                fail(format_args!("no host list for the texture events' uploads"));
            };
            crate::cardzones::layer(&list, true, "layer: texture uploads");
            // Each texture moves once to the copy state and once out of it,
            // however many uploads of it the drain has.
            let mut seen = std::collections::BTreeSet::new();
            // (Each with its texture, made here if neither the texture
            // thread nor a slot needed it yet; one the host had no memory
            // for has no copy and no state.)
            let textures: Vec<(&crate::texevents::Hosted, &ID3D12Resource)> = drained
                .uploads
                .iter()
                .map(|u| &*u.hosted)
                .filter(|h| seen.insert(std::ptr::from_ref(*h) as usize))
                .filter_map(|h| Some((h, h.texture(crate::texevents::Maker::Drain)?)))
                .collect();
            let to_copy: Vec<D3D12_RESOURCE_BARRIER> = textures
                .iter()
                .filter(|(h, _)| h.ready())
                .map(|(_, texture)| transition(texture, read, D3D12_RESOURCE_STATE_COPY_DEST))
                .collect();
            let to_read: Vec<D3D12_RESOURCE_BARRIER> =
                textures.iter().map(|(_, texture)| transition(texture, D3D12_RESOURCE_STATE_COPY_DEST, read)).collect();
            // SAFETY: the list's last submission finished; live textures and
            // upload buffers (retired below, held by the drain until then),
            // footprints inside them.
            let sent = unsafe {
                (|| -> windows::core::Result<()> {
                    if !to_copy.is_empty() {
                        list.ResourceBarrier(&to_copy);
                    }
                    for upload in &drained.uploads {
                        let Some((buffer, copies)) = upload.copies() else { continue };
                        let Some(texture) = upload.hosted.made() else { continue };
                        for (subresource, footprint) in copies {
                            let to = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(texture),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                            };
                            let from = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(buffer),
                                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                            };
                            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                        }
                    }
                    if !to_read.is_empty() {
                        list.ResourceBarrier(&to_read);
                    }
                    crate::cardzones::layer_close(&list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        list.Close()?;
                        self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(list.cast()?)]);
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = sent {
                fail(format_args!("the texture events' uploads could not be sent ({e})"));
            }
            for (h, _) in &textures {
                h.set_sent(number);
            }
            keep_small(number, (lease, list), Vec::new());
            self.card_sent(crate::queues::GRAPHICS);
        }
        // Until this submission has finished (it is counted started).
        for upload in drained.uploads {
            if let Some(buffer) = upload.buffer() {
                retire(buffer);
            }
        }
        for handle in drained.mirrors {
            crate::descriptor::mirror_now(handle);
        }
    }

    /// [`Host::texture_send`]'s part for the mip handles (`crate::mips`):
    /// one list makes their queued uploads and card copies in the order
    /// they were queued, each texture moved to the copy state it needs
    /// (destination, or source for a card copy) from the state the last op
    /// left it in (one never drained is in the copy-destination state, one
    /// drained in its resting state, `crate::texevents::Hosted::rest`), and
    /// every texture of the list to its resting state at its end. A texture
    /// that became a handle's
    /// is recorded as copied ahead of this submission, becomes the handle's
    /// entry if it waited behind it (`crate::texevents::handle_shows`:
    /// exchanged while no drain had sent it), and the slots
    /// showing the handle are made again ([`crate::texevents::hold`] keeps
    /// each on its old texture until the new one's copies run before every
    /// list that can read it).
    fn mips_send(&self, number: u64) {
        use crate::mips::Op;
        use crate::texevents::Hosted;
        // The kept textures' look at the card's memory, once a submission.
        crate::mips::submission();
        let ops = crate::mips::take();
        if ops.is_empty() {
            return;
        }
        let _zone = larp_tracy::zone!("mips: the handles' copies");
        struct Seen {
            hosted: std::sync::Arc<Hosted>,
            texture: ID3D12Resource,
            state: D3D12_RESOURCE_STATES,
        }
        // (A texture the host had no memory for has no copy and no state.)
        fn find(seen: &mut Vec<Seen>, hosted: &std::sync::Arc<Hosted>) -> Option<usize> {
            if let Some(i) = seen.iter().position(|s| std::sync::Arc::ptr_eq(&s.hosted, hosted)) {
                return Some(i);
            }
            let texture = hosted.texture(crate::texevents::Maker::Drain)?.clone();
            let state = if hosted.ready() { hosted.rest() } else { D3D12_RESOURCE_STATE_COPY_DEST };
            seen.push(Seen { hosted: hosted.clone(), texture, state });
            Some(seen.len() - 1)
        }
        fn move_to(seen: &mut [Seen], i: usize, state: D3D12_RESOURCE_STATES, barriers: &mut Vec<D3D12_RESOURCE_BARRIER>) {
            if seen[i].state != state {
                barriers.push(transition(&seen[i].texture, seen[i].state, state));
                seen[i].state = state;
            }
        }
        self.graphics_send(crate::queues::SEND_MIP_HANDLES, |_| false);
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list for the mip handles' copies"));
        };
        crate::cardzones::layer(&list, true, "layer: mip handles' copies");
        let mut seen: Vec<Seen> = Vec::new();
        let mut shows = Vec::new();
        let mut buffers = Vec::new();
        // SAFETY: the list's last submission finished; live textures and
        // upload buffers (retired below, held until then), footprints and
        // subresources inside them.
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                let mut barriers = Vec::new();
                for op in &ops {
                    match op {
                        Op::Upload { into, buffer, copies } => {
                            buffers.push(buffer.clone());
                            let Some(i) = find(&mut seen, into) else { continue };
                            move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                            if !barriers.is_empty() {
                                list.ResourceBarrier(&std::mem::take(&mut barriers));
                            }
                            for &(subresource, footprint) in copies {
                                let to = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(&seen[i].texture),
                                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                                };
                                let from = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(buffer),
                                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                                };
                                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                            }
                        }
                        Op::Copy { from, into, subresources } => {
                            let (Some(f), Some(i)) = (find(&mut seen, from), find(&mut seen, into)) else {
                                continue;
                            };
                            move_to(&mut seen, f, D3D12_RESOURCE_STATE_COPY_SOURCE, &mut barriers);
                            move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                            if !barriers.is_empty() {
                                list.ResourceBarrier(&std::mem::take(&mut barriers));
                            }
                            for &(source, destination) in subresources {
                                let to = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(&seen[i].texture),
                                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: destination },
                                };
                                let from = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(&seen[f].texture),
                                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: source },
                                };
                                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                            }
                        }
                        Op::Shows { handle, hosted } => {
                            let _ = find(&mut seen, hosted);
                            shows.push((*handle, hosted.clone()));
                        }
                    }
                }
                for i in 0..seen.len() {
                    let rest = seen[i].hosted.rest();
                    move_to(&mut seen, i, rest, &mut barriers);
                }
                if !barriers.is_empty() {
                    list.ResourceBarrier(&barriers);
                }
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(list.cast()?)]);
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("the mip handles' copies could not be sent ({e})"));
        }
        for s in &seen {
            s.hosted.drained();
        }
        for (handle, hosted) in &shows {
            hosted.set_sent(number);
            // One exchanged with no drain's copies behind it waited behind
            // the handle's entry: it is the entry from here on, before the
            // handle's slots are made again below.
            crate::texevents::handle_sent(*handle, hosted);
            // A loaded handle's upload is on the queue ahead of anything
            // sent from here on (`crate::mips::level_image`).
            crate::mips::sent(*handle);
        }
        keep_small(number, (lease, list), Vec::new());
        self.card_sent(crate::queues::GRAPHICS);
        // Until this submission has finished (it is counted started).
        for buffer in buffers {
            retire(buffer);
        }
        drop(seen);
        drop(ops);
        for (handle, _) in shows {
            let slots = crate::texevents::slots_showing(handle);
            crate::mips::remade(slots.len() as u64);
            for slot in slots {
                crate::descriptor::remake(slot, crate::descriptor::host::By::Drain);
            }
        }
    }

    /// Ahead of submission `number`'s lists: records and closes the uploads of
    /// `crate::texevents` into title texture objects' host copies (the video
    /// planes). Called at submission start so [`crate::barriers::bracket`] reads
    /// each texture's pre-submission layouts before `layouts_submitted` updates
    /// them; submission of the closed list is deferred until `send_groups` (when
    /// batched into `lists`) or right before `sends_signal`, eliminating the CPU
    /// preparation gap on the graphics queue.
    fn object_send(&self, number: u64, route: ObjectSendRoute, queue: usize) -> Option<PendingObjectSend> {
        let _zone = larp_tracy::zone!("object_send");
        let uploads = crate::texevents::take_objects();
        if uploads.is_empty() {
            return None;
        }
        if route == ObjectSendRoute::Immediate {
            self.graphics_send(crate::queues::SEND_OBJECT_TEXTURES, |t| {
                uploads.iter().any(|u| t.textures.contains_key(&(std::sync::Arc::as_ptr(&u.host) as usize)))
            });
        }
        // Each texture is taken once to the copy layout and once out of it.
        let mut seen = std::collections::BTreeSet::new();
        let mut texture_keys = Vec::with_capacity(uploads.len());
        let mut to_copy = Vec::new();
        let mut back = Vec::new();
        for u in &uploads {
            let key = std::sync::Arc::as_ptr(&u.host) as usize;
            if !seen.insert(key) {
                continue;
            }
            texture_keys.push(key);
            let (there, from) = crate::barriers::bracket(&u.host, crate::barriers::ACCESS_COPY_DEST);
            to_copy.extend(there);
            back.extend(from);
        }
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list for the texture events' uploads into texture objects"));
        };
        let batch_into_lists = route == ObjectSendRoute::BatchIntoLists;
        crate::cardzones::layer(&list, !batch_into_lists, "layer: uploads into texture objects");
        // SAFETY: the list's last submission finished; live textures and
        // upload buffers (retired below, held until then), footprints
        // inside them.
        let closed: windows::core::Result<Option<ID3D12CommandList>> = unsafe {
            (|| -> windows::core::Result<Option<ID3D12CommandList>> {
                crate::barriers::record_textures(&list, &to_copy);
                for u in &uploads {
                    for &(subresource, footprint) in &u.copies {
                        let to = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&u.host.texture),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                        };
                        let from = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&u.buffer),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                        };
                        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                    }
                }
                crate::barriers::record_textures(&list, &back);
                match route {
                    ObjectSendRoute::Immediate => {
                        crate::cardzones::layer_close(&list);
                        crate::submitzones::host(|| -> windows::core::Result<()> {
                            list.Close()?;
                            self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(list.cast()?)]);
                            Ok(())
                        })?;
                        Ok(None)
                    }
                    ObjectSendRoute::BatchIntoLists => {
                        crate::cardzones::layer_close(&list);
                        crate::cardzones::layer_front(&list, queue);
                        crate::submitzones::host(|| list.Close())?;
                        Ok(Some(list.cast()?))
                    }
                    ObjectSendRoute::SubmitBeforeSends => {
                        crate::cardzones::layer_close_deferred(&list);
                        crate::submitzones::host(|| list.Close())?;
                        Ok(Some(list.cast()?))
                    }
                }
            })()
        };
        let cmd = match closed {
            Ok(cmd) => cmd,
            Err(e) => fail(format_args!("the texture events' uploads into texture objects could not be sent ({e})")),
        };
        let raw = list.as_raw() as usize;
        keep_small(number, (lease, list), Vec::new());
        if route == ObjectSendRoute::Immediate {
            self.card_sent(crate::queues::GRAPHICS);
        }
        // Until this submission has finished (it is counted started).
        for u in uploads {
            retire(u.buffer);
            retire(u.host);
        }
        cmd.map(|cmd| PendingObjectSend { cmd, raw, texture_keys })
    }

    /// Lists of ours just went to host queue `queue`: the clock's signal
    /// goes behind them, and that queue's idle stretch, if one was under
    /// way, ends here, with the card's if the other queue was idle too
    /// ([`CARD_CLOCK_US`]).
    fn card_sent(&self, queue: usize) {
        let Some(clock) = self.card_clock() else {
            return;
        };
        let _host = crate::submitzones::within(crate::submitzones::Kind::Host);
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        state.sent[queue] += 1;
        // SAFETY: our queue and the clock's fence.
        let _ = unsafe { self.queues[queue].Signal(&clock.fences[queue], state.sent[queue]) };
        if state.idle[queue].take().is_some() {
            if let Some((since, worked_then)) = state.none.take() {
                CARD_CLOCK_US[0].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
                CARD_CLOCK_US[1].fetch_add(worked().saturating_sub(worked_then), Ordering::Relaxed);
            }
            clock_both(&mut state);
        }
        drop(state);
        clock.sent[queue].notify_one();
    }

    /// Whether the host has what copies in the card's memory need (three
    /// lists and the compare); made at the first ask. A copy goes to the
    /// card's memory only if it has.
    pub(crate) fn card_ready(&self) -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        *READY.get_or_init(|| match self.make_card_work() {
            Ok(work) => {
                *CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "copies in the card's memory: off; the compare pass could not be made");
                false
            }
        })
    }

    fn make_card_work(&self) -> windows::core::Result<CardWork> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let source = CARD_COMPARE_WIDE;
        // SAFETY: the source and names live through the call; the out
        // pointer is ours.
        let compiled = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                windows::core::s!("card compare"),
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        if let Err(e) = compiled {
            if let Some(errors) = errors {
                let text = unsafe {
                    std::slice::from_raw_parts(
                        errors.GetBufferPointer().cast::<u8>(),
                        errors.GetBufferSize(),
                    )
                };
                tracing::warn!("card compare: its shader did not compile: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let code = code.ok_or_else(windows::core::Error::empty)?;
        let list = || self.own_pair().ok_or_else(windows::core::Error::empty);
        // A megabyte of results: 262,144 pieces, 16 GB of declared ranges
        // in one submission.
        const RESULTS: u64 = 1 << 20;
        let (differs, data) = self.shared_buffer(Pool::ReadBack, RESULTS).ok_or_else(windows::core::Error::empty)?;
        name(&differs, || "card compare results".into());
        let root = card_compare_root_signature(&self.device)?;
        // SAFETY: the blob's own bytes.
        unsafe {
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bytes.as_ptr().cast(),
                    BytecodeLength: bytes.len(),
                },
                ..Default::default()
            })?;
            Ok(CardWork {
                sync: vec![list()?],
                check: vec![list()?],
                check_compute: Vec::new(),
                fetch: list()?,
                root,
                pso,
                differs: (differs, data as usize, RESULTS),
                fetched: None,
                taken: 0,
                out: 0,
                inflight: if inflight_fetch() { self.make_card_inflight(RESULTS) } else { None },
            })
        }
    }

    /// [`CardInflight`] for `results` bytes of the compare's results; `None`
    /// (and the old fetch) if the shader or the memory cannot be had.
    fn make_card_inflight(&self, results: u64) -> Option<CardInflight> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let made = (|| -> windows::core::Result<CardInflight> {
            let mut code: Option<ID3DBlob> = None;
            // SAFETY: the source and names live through the call; the out
            // pointer is ours.
            unsafe {
                D3DCompile(
                    CARD_FETCH.as_ptr().cast(),
                    CARD_FETCH.len(),
                    windows::core::s!("card fetch in flight"),
                    None,
                    None,
                    windows::core::s!("main"),
                    windows::core::s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    None,
                )?;
            }
            let code = code.ok_or_else(windows::core::Error::empty)?;
            let slots = inflight_slots(INFLIGHT_FETCH_BYTES);
            let (table, table_data) =
                self.shared_buffer(Pool::ReadBack, 4 + results).ok_or_else(windows::core::Error::empty)?;
            name(&table, || "card fetch in flight: tickets".into());
            let fetched_bytes = u64::from(slots) * INFLIGHT_SLOT;
            let (fetched, fetched_data) =
                self.shared_buffer(Pool::ReadBack, fetched_bytes).ok_or_else(windows::core::Error::empty)?;
            name(&fetched, || "card fetch in flight: pieces".into());
            // SAFETY: the mapping holds the counter; nothing of ours ran
            // on the card with it yet.
            unsafe { table_data.cast::<u32>().write_volatile(0) };
            let root = card_fetch_root_signature(&self.device)?;
            // SAFETY: the blob's own bytes.
            unsafe {
                let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
                let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    },
                    ..Default::default()
                })?;
                Ok(CardInflight {
                    root,
                    pso,
                    table: (table, table_data as usize, 4 + results),
                    fetched: (fetched, fetched_data as usize, slots),
                    landed: 0,
                    brought: Vec::new(),
                })
            }
        })();
        match made {
            Ok(inflight) => {
                tracing::debug!(
                    slots = inflight.fetched.2,
                    "card copies' pieces: flagged ones are fetched inside their flights"
                );
                Some(inflight)
            }
            Err(e) => {
                tracing::warn!(error = %e, "card copies' pieces: no fetch inside flights; they are fetched after their flight lands");
                None
            }
        }
    }

    /// Before a submission's lists run, for copies in the card's memory
    /// ([`crate::shadow::cards`]): what changed on their CPU side since
    /// the last submission goes to their card side (a list of ours, run
    /// now; the submission's lists follow it on the queue), and the ranges
    /// this submission's shaders may write get a compare to run after its
    /// lists. `None` if there is nothing to do.
    ///
    /// `flown`: the submission is sent ahead with [`late`]. Its compare
    /// then stores the hashes it makes (see [`flagged_pieces`] and
    /// `crate::shadow`'s notes on the relay).
    fn card_before(&self, runs: &[&HostList], flown: bool, queue: usize) -> Option<CardPlan> {
        let _zone = larp_tracy::zone!("card_before: copies in the card's memory up");
        use std::sync::Arc;
        // The ranges this submission's shaders may write, per copy.
        let mut declared: Vec<(Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)> = Vec::new();
        for list in runs {
            for step in &list.deferred().copies {
                if let Step::GpuWrite(shadow, address, len) = step
                    && shadow.carded()
                {
                    let range = (*address, *address + *len);
                    match declared.iter_mut().find(|(s, _)| Arc::ptr_eq(s, shadow)) {
                        Some((_, ranges)) => {
                            if !ranges.contains(&range) {
                                ranges.push(range);
                            }
                        }
                        None => declared.push((shadow.clone(), vec![range])),
                    }
                }
            }
            // What the list's card copies write ([`copy_late`]).
            for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                if !shadow.carded() {
                    continue;
                }
                let range = (*address, *address + *len);
                match declared.iter_mut().find(|(s, _)| Arc::ptr_eq(s, shadow)) {
                    Some((_, ranges)) => {
                        if !ranges.contains(&range) {
                            ranges.push(range);
                        }
                    }
                    None => declared.push((shadow.clone(), vec![range])),
                }
            }
        }
        // The compute flights in the air the sends below go behind
        // ([`Host::graphics_send`]): the newest, and the host copies they
        // name (`None`: one of them is not known). Taken before the order of
        // the queue is held, which the line's lock must not be taken under.
        let air = self
            .flights(crate::queues::COMPUTE, 0, |flights, waited| {
                let live: Vec<_> = flights.iter().filter(|f| f.0 > waited).collect();
                let latest = live.last()?.0;
                let mut named: Option<FastSet<usize>> = Some(FastSet::default());
                for (_, t) in &live {
                    match (t, named.as_mut()) {
                        (Some(t), Some(n)) => n.extend(
                            t.held.iter().chain(t.reads.keys()).chain(t.writes.keys()).chain(t.steps.keys()).chain(t.card.iter()).copied(),
                        ),
                        _ => named = None,
                    }
                }
                Some((latest, named))
            })
            .flatten();
        // With the relay: the order of the queue is held from here until
        // what is taken is on the queue, and the taking is numbered.
        let mut order = late().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        let sent_as = match order.as_mut() {
            Some(order) => {
                **order += 1;
                **order
            }
            None => 0,
        };
        let mut dirty = crate::shadow::card_dirty(sent_as);
        // The submission's copies between host copies ([`copy_late`],
        // [`refresh_late`]).
        let copies = CARD_COPIES.with(|c| std::mem::take(&mut *c.borrow_mut()));
        if declared.is_empty() && dirty.is_empty() && copies.is_empty() {
            return None;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let work = work.as_mut()?;
        // A copy whose shader writes are declared for the first time gets
        // its bytes from before, whole.
        let mut whole: Vec<Arc<crate::shadow::Shadow>> = Vec::new();
        for (shadow, _) in &declared {
            if shadow.card_make_before(|size| {
                let before = self.uav_buffer(Pool::Copies, crate::shadow::card_hash_bytes(size))?;
                name(&before, || "title buffer on the card, hashes of its pieces".into());
                Some(before)
            }) {
                whole.push(shadow.clone());
                if !dirty.iter().any(|(s, _)| Arc::ptr_eq(s, shadow)) {
                    dirty.push((shadow.clone(), Vec::new()));
                }
            }
        }
        // The sends below behind the compute flights in the air, and
        // marked for the compute queue's lists ([`Host::sends_signal`]).
        if !dirty.is_empty() || !copies.is_empty() {
            self.sends_made.store(true, Ordering::Relaxed);
        }
        if let Some((latest, named)) = &air
            && (!dirty.is_empty() || !copies.is_empty())
        {
            let key = |s: &Arc<crate::shadow::Shadow>| Arc::as_ptr(s) as usize;
            let touches = named.as_ref().is_none_or(|n| {
                dirty.iter().map(|(s, _)| key(s)).any(|k| n.contains(&k))
                    || copies.iter().any(|c| n.contains(&key(&c.src)) || n.contains(&key(&c.dst)))
            });
            let why = if touches { crate::queues::WHY_SEND } else { crate::queues::WHY_UNTOLD };
            if self.order(crate::queues::GRAPHICS, *latest, why) && !touches {
                crate::queues::untold_send(crate::queues::SEND_COPIES);
            }
        }
        // A copy between host copies may write or read a buffer the copy
        // queue was sent bytes for (a taken buffer's copy, a buffer
        // object's): the graphics queue, which runs them, goes behind
        // those first, as the submission's lists do.
        if !copies.is_empty() {
            self.behind_copies(crate::queues::GRAPHICS);
        }
        let mut used: Vec<(CardListKind, Prelude)> = Vec::new();
        if !dirty.is_empty() {
            let Some(sync) = work.sync.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list to bring host copies in the card's memory up to date"));
            };
            let (allocator, list) = &sync;
            // SAFETY: the list's last run finished (it ran ahead of a
            // submission that was waited for, and came back after that);
            // live buffers, and the ranges lie in them.
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        allocator.Reset()?;
                        list.Reset(allocator, None)
                    })?;
                    crate::cardzones::layer(list, true, "layer: card copies brought up to date");
                    let copies = |shadow: &crate::shadow::Shadow, staging: &ID3D12Resource, ranges: &[(usize, usize)]| {
                        for &(a, b) in ranges {
                            list.CopyBufferRegion(&shadow.buffer, a as u64, staging, a as u64, (b - a) as u64);
                            crate::shadow::CARD_STATS[0].fetch_add((b - a) as u64, Ordering::Relaxed);
                        }
                        crate::shadow::CARD_STATS[1].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                    };
                    // All copies first, then one barrier, then all passes.
                    let mut barriers = Vec::new();
                    for (shadow, ranges) in &dirty {
                        let Some((staging, before, _)) = shadow.card_sides() else {
                            continue;
                        };
                        copies(shadow, staging, ranges);
                        if before.is_some() && !ranges.is_empty() {
                            barriers.push(transition(
                                &shadow.buffer,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                            ));
                        }
                    }
                    if !barriers.is_empty() {
                        list.ResourceBarrier(&barriers);
                    }
                    for (shadow, ranges) in &dirty {
                        let Some((_, before, size)) = shadow.card_sides() else {
                            continue;
                        };
                        let Some(before) = before else {
                            continue;
                        };
                        // No twin (it cost the card the copy's size again,
                        // 399 MB in one run): `before` holds a 128-bit hash
                        // of each 64 KiB piece. The pieces just sent up are
                        // hashed again, all of them the first time; the
                        // compare after the lists hashes the declared
                        // pieces and flags those whose hash is another.
                        list.SetComputeRootSignature(&work.root);
                        list.SetPipelineState(&work.pso);
                        list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                        let runs: Vec<crate::shadow::CardSpan> = if whole.iter().any(|s| Arc::ptr_eq(s, shadow)) {
                            vec![shadow.card_run(0, usize::MAX)]
                        } else {
                            ranges.iter().map(|&(a, b)| shadow.card_run(a, b)).collect()
                        };
                        CARD_PASSES[0].fetch_add(runs.len() as u64, Ordering::Relaxed);
                        CARD_PASSES[1].fetch_add(runs.iter().map(|r| u64::from(r.pieces)).sum::<u64>(), Ordering::Relaxed);
                        for run in runs {
                            let constants = [run.first, run.skew, size as u32, run.pieces, 0, 0];
                            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                            list.Dispatch(run.pieces, 1, 1);
                        }
                    }
                    crate::cardzones::layer_close(list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        list.Close()?;
                        self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(list.cast()?)]);
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = recorded {
                fail(format_args!("host copies in the card's memory could not be brought up to date ({e})"));
            }
            self.card_sent(crate::queues::GRAPHICS);
            used.push((CardListKind::Sync, sync));
        }
        // Behind the send-up, in a list of their own (every buffer starts
        // it in the common state and is in one state there: a copy's
        // source, or its destination): the copies between host copies,
        // behind the flights' shader writes (the graphics queue's by its
        // order, the compute queue's by the wait above), ahead of the
        // submission's lists.
        if !copies.is_empty() {
            let Some(sync) = work.sync.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list for copies between host copies on the card"));
            };
            let (allocator, list) = &sync;
            // SAFETY: as for the send-up's list; the ranges lie in the
            // buffers (checked when they were planned).
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        allocator.Reset()?;
                        list.Reset(allocator, None)
                    })?;
                    crate::cardzones::layer(list, true, "layer: copies between card copies");
                    for c in &copies {
                        list.CopyBufferRegion(&c.dst.buffer, c.to, &c.src.buffer, c.from, c.len);
                    }
                    crate::cardzones::layer_close(list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        list.Close()?;
                        self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(list.cast()?)]);
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = recorded {
                fail(format_args!("copies between host copies on the card could not be sent ({e})"));
            }
            self.card_sent(crate::queues::GRAPHICS);
            used.push((CardListKind::Sync, sync));
        }
        // The copies' buffers live until the flight lands.
        let held: Vec<Arc<crate::shadow::Shadow>> = copies.into_iter().flat_map(|c| [c.src, c.dst]).collect();
        drop(order);
        let mut plan = CardPlan {
            ranges: Vec::new(),
            check: None,
            _synced: dirty.into_iter().map(|(shadow, _)| shadow).chain(held).collect(),
            lists: used,
            sent_as,
            inflight: false,
            inflight_landed: 0,
        };
        // Each byte once, as the copy-back joins the declared ranges. The
        // results go behind those of plans still in the air.
        let mut at = work.taken;
        for (shadow, ranges) in &declared {
            let mut sorted = ranges.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            let twin = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            for (from, to) in spans {
                let Some(span) = shadow.card_span(from, to) else {
                    continue;
                };
                let compared = twin && u64::from(at + span.pieces) * 4 <= work.differs.2;
                plan.ranges.push(CardRange {
                    shadow: shadow.clone(),
                    declared: (from, to),
                    span,
                    at,
                    compared,
                });
                if compared {
                    at += span.pieces;
                }
            }
        }
        work.taken = at;
        if plan.ranges.iter().any(|r| r.compared) {
            let check_compute = queue == crate::queues::COMPUTE && crate::queues::compute_is_compute();
            let (check_kind, check) = if check_compute {
                let Some(check) = work
                    .check_compute
                    .pop()
                    .or_else(|| self.own_pair_of(D3D12_COMMAND_LIST_TYPE_COMPUTE))
                else {
                    fail(format_args!("no compute host list for the compare of host copies in the card's memory"));
                };
                (CardListKind::CheckCompute, check)
            } else {
                let Some(check) = work.check.pop().or_else(|| self.own_pair()) else {
                    fail(format_args!("no host list for the compare of host copies in the card's memory"));
                };
                (CardListKind::CheckDirect, check)
            };
            let (allocator, list) = &check;
            // SAFETY: the list's last run finished (its submission was
            // waited for, and it came back after that); live buffers; the
            // compare's own root signature.
            let recorded = unsafe {
                (|| -> windows::core::Result<ID3D12CommandList> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    crate::cardzones::layer(list, false, "layer: compare of card copies");
                    // What the submission's shaders wrote, first.
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                pResource: std::mem::ManuallyDrop::new(None),
                            }),
                        },
                    }]);
                    list.SetComputeRootSignature(&work.root);
                    list.SetPipelineState(&work.pso);
                    list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                    for r in plan.ranges.iter().filter(|r| r.compared) {
                        let Some((_, Some(before), size)) = r.shadow.card_sides() else {
                            continue;
                        };
                        let store = flown;
                        let constants = [r.span.first, r.span.skew, size as u32, r.span.pieces, r.at * 4, if store { 2 } else { 1 }];
                        list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                        list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        list.Dispatch(r.span.pieces, 1, 1);
                        CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                    }
                    // The fetch inside the flight (`inflight_fetch`): behind
                    // every compare of the list, the pieces they flagged go
                    // to slots in the PC's memory.
                    if flown && let Some(inflight) = &work.inflight {
                        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                    pResource: std::mem::ManuallyDrop::new(None),
                                }),
                            },
                        }]);
                        list.SetComputeRootSignature(&inflight.root);
                        list.SetPipelineState(&inflight.pso);
                        list.SetComputeRootUnorderedAccessView(2, work.differs.0.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(3, inflight.table.0.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(4, inflight.fetched.0.GetGPUVirtualAddress());
                        let mut every = true;
                        for r in plan.ranges.iter().filter(|r| r.compared) {
                            let Some((_, Some(_), size)) = r.shadow.card_sides() else {
                                every = false;
                                continue;
                            };
                            let groups = r.span.pieces.clamp(1, 65535);
                            let constants =
                                [r.span.first, r.span.skew, size as u32, r.span.pieces, r.at * 4, inflight.landed, inflight.fetched.2, groups];
                            list.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
                            list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                            list.Dispatch(groups, 1, 1);
                        }
                        plan.inflight = every;
                        plan.inflight_landed = inflight.landed;
                    }
                    crate::cardzones::layer_close(list);
                    list.Close()?;
                    list.cast()
                })()
            };
            match recorded {
                Ok(list) => plan.check = Some(list),
                Err(e) => fail(format_args!("the compare of host copies in the card's memory could not be recorded ({e})")),
            }
            plan.lists.push((check_kind, check));
        }
        work.out += 1;
        Some(plan)
    }

    /// With [`late`]: whether the compare's result area is half taken by
    /// plans in the air. It starts from the beginning only when no plan is
    /// out, so the caller lets the flights land first.
    fn card_results_low(&self) -> bool {
        CARD_WORK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|work| u64::from(work.taken) * 8 > work.differs.2)
    }

    /// The plan's submission has run and its results were read
    /// ([`Host::card_back`]): its lists are free for the next plan. Called
    /// when nothing of ours is on the card, so the compare's results start
    /// from the beginning again.
    fn card_done(&self, plan: CardPlan) {
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        for (kind, list) in plan.lists {
            match kind {
                CardListKind::Sync => work.sync.push(list),
                CardListKind::CheckDirect => work.check.push(list),
                CardListKind::CheckCompute => work.check_compute.push(list),
            }
        }
        work.out = work.out.saturating_sub(1);
        // With the relay other plans may be on the card, their results
        // not read yet: the area starts again only when none is out.
        if !late() || work.out == 0 {
            work.taken = 0;
        }
    }

    /// The relay's own list, fence, event for [`Host::relay_card_back`].
    fn make_relay_fetch(&self) -> Option<RelayFetch> {
        let list = self.own_pair()?;
        // SAFETY: plain objects of our own.
        unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            let event = CreateEventW(None, false, false, None).ok()?;
            Some(RelayFetch {
                list,
                fence,
                event,
                sent: 0,
                buffer: None,
            })
        }
    }

    /// Copies subresources of `texture` (in a state a copy reads, with no
    /// move) into a read-back buffer at their footprints (`parts`, offsets
    /// from the buffer's start; `total` its bytes), on the graphics queue
    /// behind everything sent to it so far, with a list, a fence and an
    /// event of the layer's own (one such read at a time), and waits for it:
    /// the buffer's bytes. The layer's fences and submission numbers are
    /// not touched; the card's clock hears of the list as of any of ours.
    /// For `crate::mips::level_image`, on the thread that asks.
    pub(crate) fn read_now(
        &self,
        texture: &ID3D12Resource,
        parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
        total: u64,
    ) -> Option<Vec<u8>> {
        struct Own {
            list: Prelude,
            fence: ID3D12Fence,
            event: HANDLE,
            sent: u64,
        }
        // SAFETY: D3D12 objects and an event handle, used under the lock.
        unsafe impl Send for Own {}
        static OWN: Mutex<Option<Own>> = Mutex::new(None);
        let _zone = larp_tracy::zone!("mips: a level read back");
        // One read at a time: a thread behind another's read waits for the
        // card as well, and is noted so.
        let mut own = match OWN.try_lock() {
            Ok(own) => own,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let _noted = crate::stall::doing(crate::stall::Doing::CardWait, total);
                OWN.lock().unwrap_or_else(|e| e.into_inner())
            }
        };
        if own.is_none() {
            let list = self.own_pair()?;
            // SAFETY: plain objects of our own.
            *own = unsafe {
                let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                Some(Own { list, fence, event, sent: 0 })
            };
        }
        let o = own.as_mut()?;
        let buffer = self.read_back_buffer(Pool::ReadBack, total)?;
        o.sent += 1;
        let ((allocator, list), fence, event, sent) = (&o.list, &o.fence, o.event, o.sent);
        // SAFETY: the list's last run was waited for under this lock; a live
        // texture and buffer, footprints inside the buffer, subresources of
        // the texture; the fence and the event are ours.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
                for (sub, footprint) in parts {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&buffer),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *sub },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
                list.Close()?;
                let graphics = &self.queues[crate::queues::GRAPHICS];
                graphics.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
                graphics.Signal(fence, sent)?;
                self.card_sent(crate::queues::GRAPHICS);
                fence.SetEventOnCompletion(sent, event)?;
                let _waiting = larp_tracy::zone!("wait: the card (a level read back)");
                // Behind everything sent to the graphics queue so far, on a
                // title thread: said by a stall's report (argument: the
                // bytes read back), which counted no such wait before.
                let _noted = crate::stall::doing(crate::stall::Doing::CardWait, total);
                WaitForSingleObject(event, INFINITE);
                Ok(())
            })()
        };
        if let Err(e) = ran {
            tracing::warn!(error = %e, "mips: a level could not be read back from the card");
            return None;
        }
        let mut data = std::ptr::null_mut();
        let read = D3D12_RANGE { Begin: 0, End: total as usize };
        let written = D3D12_RANGE::default();
        // SAFETY: a read-back buffer of `total` bytes the card has written
        // and finished with; mapped for reading, copied, unmapped with
        // nothing written.
        unsafe {
            buffer.Map(0, Some(&raw const read), Some(&mut data)).ok()?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), total as usize).to_vec();
            buffer.Unmap(0, Some(&raw const written));
            Some(bytes)
        }
    }

    /// [`late`], on the thread that lands flights: for the plans of the
    /// flights being landed (the card has run them), the pieces their
    /// compares flagged are fetched, once each, with a list and a wait of
    /// this thread's own, and what shaders wrote in them goes into title
    /// memory (`Shadow::card_merge_relay`). As [`Host::card_back`], but:
    /// no submission lock; a piece flagged under one range of a plan is
    /// fetched under all ([`flagged_pieces`]); the fetch runs behind
    /// whatever was sent meanwhile, so it may bring a later flight's
    /// bytes, which that flight's landing then finds merged already; and
    /// nothing is sent back up.
    ///
    /// With [`inflight_fetch`] the pieces are first looked for where the
    /// flights' own compare lists put them ([`Host::relay_card_inflight`]);
    /// only a landing that cannot take them from there fetches, as here.
    fn relay_card_back(&self, plans: &[&CardPlan], fetch: &mut Option<RelayFetch>) {
        let _zone = larp_tracy::zone!("relay: card copies back");
        if inflight_fetch() {
            let landed = self.relay_card_inflight(plans);
            inflight_tickets_landed(plans);
            if landed {
                return;
            }
        }
        let differs = {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            work.as_ref().map(|work| (work.differs.1, (work.differs.2 / 4) as usize))
        };
        let mut pieces: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        if let Some((differs, dwords)) = differs {
            // SAFETY: the mapping of the results. The compares of these
            // plans have run, and their dwords are given to no other plan
            // before these are done with (`card_done`).
            let differs = unsafe { std::slice::from_raw_parts(differs as *const u32, dwords) };
            let mut seen = std::collections::HashSet::new();
            for plan in plans {
                let flags: Vec<(usize, u32, bool)> = plan
                    .ranges
                    .iter()
                    .flat_map(|r| {
                        (0..r.span.pieces).map(move |p| {
                            let flagged = !r.compared || differs.get((r.at + p) as usize).is_none_or(|&d| d != 0);
                            (std::sync::Arc::as_ptr(&r.shadow) as usize, r.span.first + p, flagged)
                        })
                    })
                    .collect();
                let fetched = flagged_pieces(&flags);
                for r in &plan.ranges {
                    let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        if !fetched.contains(&(copy, r.span.first + p)) {
                            continue;
                        }
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo < hi && seen.insert((copy, lo, hi)) {
                            pieces.push((r.shadow.clone(), lo, hi, total));
                            total += (hi - lo) as u64;
                        }
                    }
                    crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
                }
            }
        }
        if pieces.is_empty() {
            if inflight_fetch() {
                // The next merge may be of a flight in the air now, with
                // bytes from when it ran: only sends up to these plans' are
                // older than it.
                if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
                    crate::shadow::relay_fetched(last);
                }
                return;
            }
            // Nothing to fetch: every send so far is older than the next fetch.
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
            return;
        }
        if inflight_fetch() {
            INFLIGHT_STATS[3].fetch_add(1, Ordering::Relaxed);
        }
        if fetch.is_none() {
            *fetch = self.make_relay_fetch();
        }
        let Some(f) = fetch.as_mut() else {
            fail(format_args!("no list, fence or event to fetch what shaders wrote to the card's memory"));
        };
        if f.buffer.as_ref().is_none_or(|b| b.2 < total) {
            let size = total.next_multiple_of(16 << 20);
            f.buffer = self.shared_buffer(Pool::ReadBack, size).map(|(buffer, data)| (buffer, data as usize, size));
        }
        let Some((buffer, data, _)) = f.buffer.clone() else {
            fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
        };
        f.sent += 1;
        let ((allocator, list), fence, event, sent) = (f.list.clone(), f.fence.clone(), f.event, f.sent);
        let waiting = std::time::Instant::now();
        // SAFETY: the list's last run was waited for by this thread; live
        // buffers (the copies are held by the plans); the fence and the
        // event are this thread's.
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                for (shadow, lo, hi, at) in &pieces {
                    list.CopyBufferRegion(&buffer, *at, &shadow.buffer, *lo as u64, (*hi - *lo) as u64);
                }
                list.Close()?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                // In the order of the graphics queue, where every send
                // goes: the sends of title bytes so far are ahead of this
                // fetch, every later one behind it. Behind the compute
                // queue's work sent so far too: the copies it reads may be
                // written there; and the compute queue's lists sent after it
                // go behind it ([`Host::behind_fetch`]), so it never reads
                // a piece a later flight is writing.
                let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                let graphics = &self.queues[crate::queues::GRAPHICS];
                self.order(
                    crate::queues::GRAPHICS,
                    self.signalled[crate::queues::COMPUTE].load(Ordering::Acquire),
                    crate::queues::WHY_SEND,
                );
                graphics.ExecuteCommandLists(&lists);
                graphics.Signal(&fence, sent)?;
                {
                    let mut mark = RELAY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
                    let told = mark.as_ref().map_or(0, |m| m.told);
                    *mark = Some(FetchMark { fence: fence.clone(), value: sent, told });
                }
                let after = *order;
                drop(order);
                self.card_sent(crate::queues::GRAPHICS);
                fence.SetEventOnCompletion(sent, event)?;
                let waiting = larp_tracy::zone!("wait: the card (card copies fetched)");
                WaitForSingleObject(event, INFINITE);
                drop(waiting);
                Ok(after)
            })()
        };
        let after = match ran {
            Ok(after) => after,
            Err(e) => fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})")),
        };
        // This fetch may bring bytes of flights in the air now: their own
        // slots are older than what it puts in the CPU's side there
        // (`relay_card_inflight`). Sends up to `after` are numbered, and the
        // submission numbered `after` may not have its lists on the queue
        // yet; every one before it has (the submission lock).
        if inflight_fetch()
            && after > 1
            && let Some(inflight) = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|w| w.inflight.as_mut())
        {
            inflight.brought.extend(pieces.iter().map(|(shadow, lo, hi, _)| (shadow.clone(), *lo, *hi, after - 1)));
        }
        let us = waiting.elapsed().as_micros() as u64;
        RELAY_STATS[3].fetch_add(us, Ordering::Relaxed);
        {
            use crate::shadow::CARD_STATS;
            CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
            CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
            CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
            CARD_STATS[6].fetch_add(us, Ordering::Relaxed);
        }
        // The pieces' guards opened together, copy by copy, before any is
        // put back.
        for chunk in pieces.chunk_by(|a, b| std::sync::Arc::ptr_eq(&a.0, &b.0)) {
            chunk[0].0.opening(chunk.iter().map(|(_, lo, hi, _)| (*lo, *hi - *lo)));
        }
        let mut title = Vec::new();
        let mut written = 0;
        for (shadow, lo, hi, at) in &pieces {
            // SAFETY: the mapping of the fetched bytes, `total` of them;
            // the copy into it has run.
            let gpu = unsafe { std::slice::from_raw_parts((data + *at as usize) as *const u8, hi - lo) };
            let merged = shadow.card_merge_relay(*lo, gpu, after, &mut title);
            written += merged;
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        // Sends up to `after` are of no use to any later merge; with the
        // fetch inside flights only those up to these plans' are
        // (`fallback_fetched_mark`).
        let landed = plans.iter().map(|p| p.sent_as).max();
        crate::shadow::relay_fetched(fallback_fetched_mark(inflight_fetch(), after, landed));
    }

    /// [`Host::relay_card_back`] with [`inflight_fetch`]: the pieces these
    /// plans' compares flagged are taken from the slots their own compare
    /// lists copied them to ([`CARD_FETCH`]) and merged, plan by plan in the
    /// line's order, with no list or wait of ours. `false` (nothing merged)
    /// if any plan cannot land so; the caller then lands them all the old
    /// way, as without the switch.
    ///
    /// The merge's "fetched after" (`Shadow::card_merge_relay`) is the
    /// plan's own `sent_as`. `QUEUE_ORDER` is raised only in
    /// `Host::card_before`, under the submission lock, and that lock is held
    /// until the submission's lists and its compare's list are on the queue
    /// behind its sync list: so when the compare's list ran, the card had
    /// received exactly the sends 1..=`sent_as` of title bytes and no later
    /// one, which is what the merge's skip of later sends asks. (The old
    /// fetch, by contrast, ran whenever it reached the queue, and took the
    /// count at its own ExecuteCommandLists.)
    ///
    /// When a landing goes the old way instead, all of it does: a fetch the
    /// old way brings the card's bytes as they are now, newer than the slots
    /// of plans in the air then, and merging an older slot after it would
    /// put a flight's bytes back over a later flight's. For the same reason
    /// the bytes such a fetch brought (`CardInflight::brought`) are left
    /// out of the slots of flights whose lists were on the queue ahead of
    /// it: the CPU's side holds what the card held after them there. The
    /// rest of their slots is merged, newer than anything merged there
    /// before. (Left out whole, a flight sent before such a fetch would have
    /// had to land the old way, its fetch taking a later count still: one
    /// overflow kept every landing on the old way while flights were in
    /// the air.) Plans land in the line's order, each plan's slot as it was
    /// right behind its own lists, so every merge here is of bytes at least
    /// as new as the CPU's side holds.
    ///
    /// shortcut: all or nothing per landing, and a plan whose pieces overflow
    /// the slots lands the old way for all its pieces, not only the ones
    /// left out.
    fn relay_card_inflight(&self, plans: &[&CardPlan]) -> bool {
        let _zone = larp_tracy::zone!("relay: card copies fetched in flight");
        use std::sync::Arc;
        type Piece = (Arc<crate::shadow::Shadow>, usize, usize, usize, u64);
        let mut pieces: Vec<Piece> = Vec::new();
        {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            let Some(work) = work.as_ref() else {
                return false;
            };
            let Some(inflight) = &work.inflight else {
                return false;
            };
            let dwords = (work.differs.2 / 4) as usize;
            // SAFETY: the mappings of the results and the tickets. The
            // compares and fetches of these plans have run, and their dwords
            // are given to no other plan before these are done with
            // (`card_done`).
            let (differs, table) = unsafe {
                (
                    std::slice::from_raw_parts(work.differs.1 as *const u32, dwords),
                    std::slice::from_raw_parts((inflight.table.1 as *const u32).add(1), dwords),
                )
            };
            let slots = inflight.fetched.2;
            for plan in plans {
                if plan.ranges.is_empty() {
                    continue;
                }
                if !plan.inflight || plan.ranges.iter().any(|r| !r.compared) {
                    return false;
                }
                // Pieces (copy, number) the compare flagged, with their ticket.
                let mut tickets: std::collections::HashMap<(usize, u32), u32> = std::collections::HashMap::new();
                let mut flags: Vec<(usize, u32, bool)> = Vec::new();
                for r in &plan.ranges {
                    let copy = Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        let at = (r.at + p) as usize;
                        let (Some(&flag), Some(&entry)) = (differs.get(at), table.get(at)) else {
                            return false;
                        };
                        if flag != 0 {
                            if entry == INFLIGHT_NONE {
                                return false;
                            }
                            if !inflight_gets_slot(entry, plan.inflight_landed, slots) {
                                INFLIGHT_STATS[2].fetch_add(1, Ordering::Relaxed);
                                return false;
                            }
                            tickets.insert((copy, r.span.first + p), entry);
                        }
                        flags.push((copy, r.span.first + p, flag != 0));
                    }
                }
                let fetched = flagged_pieces(&flags);
                let mut seen = std::collections::HashSet::new();
                for r in &plan.ranges {
                    let copy = Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        let piece = r.span.first + p;
                        if !fetched.contains(&(copy, piece)) {
                            continue;
                        }
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo >= hi || !seen.insert((copy, lo, hi)) {
                            continue;
                        }
                        let from = inflight_piece_from(&r.span, p);
                        let Some(&k) = tickets.get(&(copy, piece)) else {
                            return false;
                        };
                        if lo < from || (hi - from) as u64 > INFLIGHT_SLOT {
                            return false;
                        }
                        let slot = inflight.fetched.1 + (k % slots) as usize * INFLIGHT_SLOT as usize;
                        // Bytes a fetch the old way brought after this flight ran.
                        let newer: Vec<(usize, usize)> = inflight
                            .brought
                            .iter()
                            .filter(|b| b.3 >= plan.sent_as && Arc::ptr_eq(&b.0, &r.shadow) && b.1 < hi && b.2 > lo)
                            .map(|b| (b.1, b.2))
                            .collect();
                        for (a, b) in crate::shadow::outside(lo, hi, newer) {
                            pieces.push((r.shadow.clone(), a, b, slot + (a - from), plan.sent_as));
                        }
                    }
                }
            }
        }
        // Outside the lock: no slot of these plans is written over before
        // their tickets are landed (`inflight_tickets_landed`, after this).
        let mut title = Vec::new();
        let (mut written, mut bytes) = (0, 0u64);
        for (shadow, lo, hi, at, after) in &pieces {
            // SAFETY: inside the mapping of the slots (checked above); the
            // copy into it ran in the plan's flight, which the card has run.
            let gpu = unsafe { std::slice::from_raw_parts(*at as *const u8, hi - lo) };
            written += shadow.card_merge_relay(*lo, gpu, *after, &mut title);
            bytes += (hi - lo) as u64;
        }
        for plan in plans {
            for r in &plan.ranges {
                crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
            }
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        INFLIGHT_STATS[0].fetch_add(pieces.len() as u64, Ordering::Relaxed);
        INFLIGHT_STATS[1].fetch_add(bytes, Ordering::Relaxed);
        // The next merge is of a later plan, or a fetch the old way sent now.
        if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
            crate::shadow::relay_fetched(last);
        }
        true
    }

    /// [`late`], on the thread that lands flights: `items` are the first
    /// things of the line, flights the card has run and what follows them.
    /// What their shaders wrote goes into title memory (copies in the
    /// card's memory first, then the others, each byte once whichever
    /// flights declared it); then every flight's ranges are done with;
    /// then, in the line's order, each flight's read-backs, its
    /// bottom-of-pipe writes and the fence signals behind it. Title memory
    /// is complete before the title is told anything.
    fn relay_land(&self, items: Vec<Late>, fetch: &mut Option<RelayFetch>) {
        let _zone = larp_tracy::zone!("relay: land flights");
        let landing = std::time::Instant::now();
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayLand);
        {
            let flights: Vec<&Flight> = items
                .iter()
                .filter_map(|l| match l {
                    Late::Run(flight) => Some(flight),
                    _ => None,
                })
                .collect();
            if !flights.is_empty() {
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    // A removed device's fences read as reached (vkd3d-proton
                    // with its fault report and breadcrumbs off), so these are
                    // every flight the line held, the ones the card finished
                    // before the fault among them: which one it stood in is
                    // not known here, so all are named. (With the fault
                    // report on, fences stay blocked and the wait for the
                    // first unfinished flight names it, [`wait_card`].)
                    say_flights(&flights, "landing at the removal", 3, true);
                    let runs: Vec<&HostList> = flights.iter().flat_map(|f| f.order.iter().map(|&i| f.lists[i].host())).collect();
                    fail(format_args!(
                        "host GPU device removed after {} submissions sent ahead of {} lists{}{}",
                        flights.len(),
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                let plans: Vec<&CardPlan> = flights.iter().filter_map(|f| f.card.as_ref()).collect();
                self.relay_card_back(&plans, fetch);
                let mut back: Vec<Declared> = Vec::new();
                for flight in &flights {
                    for (shadow, ranges) in &flight.back {
                        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
                            Some((_, all)) => {
                                for range in ranges {
                                    if !all.contains(range) {
                                        all.push(*range);
                                    }
                                }
                            }
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                relay_hand_back(&back);
                // Only now, and flight by flight: a range another flight
                // in the air declared too stays closed to refreshes.
                for flight in &flights {
                    release(flight);
                }
                COPY_BACK[0].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
                RELAY_STATS[0].fetch_add(1, Ordering::Relaxed);
                RELAY_STATS[1].fetch_add(flights.len() as u64, Ordering::Relaxed);
            }
        }
        // In the order given: what tells the title the card is done.
        let mut last = 0;
        let mut landed = Vec::new();
        for item in items {
            match item {
                Late::Run(mut flight) => {
                    last = flight.number;
                    for (run, &i) in flight.order.iter().enumerate() {
                        crate::cardzones::layers_landed(&mut flight.layers, run, flight.sent_at);
                        read_backs(flight.lists[i].host());
                        crate::cardzones::landed(flight.queue, flight.lists[i].host(), flight.sent_at);
                    }
                    crate::cardzones::layers_landed(&mut flight.layers, usize::MAX, flight.sent_at);
                    if let Some(card) = flight.card {
                        self.card_done(card);
                    }
                    landed.push((flight.lists, flight.order));
                }
                Late::Write(at, what, bytes, _) => what.write(at as *mut u8, bytes),
                Late::Signal(fence, value) => crate::fence::set(fence.this(), value),
            }
        }
        if last > 0 {
            finish_submission(last);
            presents_landed(last);
        }
        self.log_messages();
        {
            let mut line = line();
            let Line {
                line: items,
                written,
                by_copy,
                lists,
                settling,
                poke,
                landed: kept,
                in_hand,
                ..
            } = &mut *line;
            if !landed.is_empty() {
                let at = std::time::Instant::now();
                kept.extend(landed.into_iter().map(|(lists, order)| (at, lists, order)));
                let waiting: usize = kept.iter().map(|(_, lists, _)| lists.len()).sum();
                LAND_STATS[0].fetch_max(waiting as u64, Ordering::Relaxed);
            }
            in_hand.clear();
            // What is still in the air, from the flights that are.
            written.clear();
            by_copy.clear();
            *lists = 0;
            let mut ranges = Vec::new();
            let mut copy_ranges = Vec::new();
            for item in items.iter() {
                if let Late::Run(flight) = item {
                    *lists += flight.order.len().max(1);
                    for (shadow, r) in &flight.back {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.extend(r.iter().copied());
                        copy_ranges.extend(r.iter().map(|&(a, b)| (owner, a, b)));
                    }
                    ranges.extend(flight.backs.iter().copied());
                    copy_ranges.extend(flight.backs.iter().map(|&(a, b)| (0, a, b)));
                    for (owner, a, b) in closed_in_line(&flight.closed) {
                        ranges.push((a, b));
                        copy_ranges.push((owner, a, b));
                    }
                }
            }
            join_ranges(written, ranges);
            join_copy_ranges(by_copy, copy_ranges);
            in_air_changed(written, by_copy);
            *settling = false;
            // What queues hold is looked at by the helper thread (it takes
            // locks a waiter may hold); the landed lists are reset by the
            // lander ([`lander`]), which this landing's notice wakes: not
            // here, where every settle waits for the landing to end.
            *poke = true;
        }
        LINE_MOVED.notify_all();
        LINE_LANDED.notify_all();
        // Only now, with no lock held and the waiters woken: the drops need
        // neither the line's lock nor the submission lock, and no waiter
        // counts on these objects being gone when it wakes (a settle is for
        // title memory, a fence, a value or the count of lists in the air,
        // all set above; the card's budget figures are read, not waited on).
        if last > 0 {
            bury_finished();
        }
        RELAY_STATS[4].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    /// After a submission ran, for copies in the card's memory: the pieces
    /// of the declared ranges that the compare found differing (all of a
    /// range it did not compare) are fetched, with one more wait for the
    /// card, and what shaders wrote in them goes into title memory.
    /// `submitted` holds the last values signalled on the queues' fences
    /// (the fetch goes to the graphics queue). `seen` holds the pieces
    /// fetched already since the card was last waited for (several
    /// submissions settled together name the same ones).
    fn card_back(
        &self,
        plan: &CardPlan,
        submitted: &mut [u64; 2],
        seen: &mut std::collections::HashSet<(usize, usize, usize)>,
    ) {
        let _zone = larp_tracy::zone!("card copies back");
        if plan.ranges.is_empty() {
            return;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        // SAFETY: the mapping of the results, which the compare (it has
        // run) wrote.
        let differs = unsafe { std::slice::from_raw_parts(work.differs.1 as *const u32, (work.differs.2 / 4) as usize) };
        // The pieces to fetch: the range, the offsets in its copy, and
        // where the bytes come down.
        let mut pieces: Vec<(usize, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        for (i, r) in plan.ranges.iter().enumerate() {
            for p in 0..r.span.pieces {
                if r.compared && differs[(r.at + p) as usize] == 0 {
                    continue;
                }
                let (lo, hi) = r.shadow.card_piece(&r.span, p);
                if lo < hi && seen.insert((std::sync::Arc::as_ptr(&r.shadow) as usize, lo, hi)) {
                    pieces.push((i, lo, hi, total));
                    total += (hi - lo) as u64;
                }
            }
            crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
        }
        let mut written = vec![0usize; plan.ranges.len()];
        if !pieces.is_empty() {
            if work.fetched.as_ref().is_none_or(|f| f.2 < total) {
                let size = total.next_multiple_of(16 << 20);
                work.fetched =
                    self.shared_buffer(Pool::ReadBack, size).map(|(buffer, data)| (buffer, data as usize, size));
            }
            let Some((fetched, data, _)) = &work.fetched else {
                fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
            };
            let waiting = std::time::Instant::now();
            let (allocator, list) = &work.fetch;
            // SAFETY: the list's last run was waited for; live buffers; the
            // fence and event are ours, under the submission lock.
            let ran = unsafe {
                (|| -> windows::core::Result<()> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    for &(i, lo, hi, at) in &pieces {
                        list.CopyBufferRegion(fetched, at, &plan.ranges[i].shadow.buffer, lo as u64, (hi - lo) as u64);
                    }
                    list.Close()?;
                    self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(list.cast()?)]);
                    self.card_sent(crate::queues::GRAPHICS);
                    let value = self.signal(submitted, crate::queues::GRAPHICS)?;
                    self.fences[crate::queues::GRAPHICS].SetEventOnCompletion(value, self.event)?;
                    let was_working = working(false);
                    wait_card(self.event, "a submission waited for at once");
                    stood(waiting);
                    working(was_working);
                    Ok(())
                })()
            };
            if let Err(e) = ran {
                fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})"));
            }
            {
                use crate::shadow::CARD_STATS;
                CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
                CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
                CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
                CARD_STATS[6].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            // The pieces' guards opened together, copy by copy, before
            // any is put back.
            for chunk in pieces.chunk_by(|a, b| a.0 == b.0) {
                plan.ranges[chunk[0].0].shadow.opening(chunk.iter().map(|&(_, lo, hi, _)| (lo, hi - lo)));
            }
            let mut title = Vec::new();
            for &(i, lo, hi, at) in &pieces {
                // SAFETY: the mapping of the fetched bytes, `total` of
                // them; the copy into it has run.
                let gpu = unsafe { std::slice::from_raw_parts((*data + at as usize) as *const u8, hi - lo) };
                let merged = plan.ranges[i].shadow.card_merge(lo, gpu, &mut title);
                written[i] += merged;
            }
        }
        for (r, written) in plan.ranges.iter().zip(written) {
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            let (from, to) = r.declared;
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
            let _ = (from, to);
        }
    }

    /// Runs closed lists and waits for them, and with [`late`] for
    /// everything sent to the card before them, which is settled first.
    pub(crate) fn execute(&self, runs: &[&HostList]) {
        execute_sync_with(runs, |runs| {
            if runs.is_empty() {
                return;
            }
            let compute_is_compute = crate::queues::compute_is_compute();
            if let Some(segments) =
                plan_submission_segments(crate::queues::GRAPHICS, compute_is_compute, runs.len(), |i| {
                    runs[i].is_compute()
                })
            {
                run_segmented_with(segments, |(seg_queue, range)| {
                    let _ = self.submit(&runs[range], false, false, seg_queue, crate::queues::GRAPHICS, [0; 2]);
                });
            } else {
                let _ = self.submit(runs, false, false, crate::queues::GRAPHICS, crate::queues::GRAPHICS, [0; 2]);
            }
        });
    }

    /// Host queue `queue` runs nothing sent to it from here on before the
    /// other queue has run what is signalled on its fence up to `value` (a
    /// value signalled already): a wait on the queue, unless it was told
    /// to wait for that much before. Counted for `why` (a `WHY_` place of
    /// `crate::queues`) if a wait was put on the queue. Taken under the
    /// lock of [`Host::waited`], so that whatever any thread sends to the
    /// queue after it returns is behind the wait.
    fn order(&self, queue: usize, value: u64, why: usize) -> bool {
        let mut waited = self.waited.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a plain query.
        if value <= waited[queue] || unsafe { self.fences[crate::queues::other(queue)].GetCompletedValue() } >= value {
            return false;
        }
        // SAFETY: our queue and the other queue's fence, at a value whose
        // signal is on that queue.
        if let Err(e) = unsafe { self.queues[queue].Wait(&self.fences[crate::queues::other(queue)], value) } {
            fail(format_args!("a host queue could not be told to wait for the other ({e})"));
        }
        waited[queue] = value;
        crate::queues::waited(queue, why);
        crate::cardzones::behind(queue, crate::cardzones::WAIT_OTHER);
        // For the card's clock: the queue stands at this wait once what
        // was sent to it so far has run, until the other reaches `value`.
        if let Some(clock) = self.card_clock() {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let before = state.sent[queue];
            state.waits[queue].push_back((before, value));
            drop(state);
            clock.waits[queue].notify_one();
        }
        true
    }

    /// What host queue `queue`'s clock reads now, the clock its lists'
    /// timestamps are taken from, and its ticks a second.
    pub(crate) fn queue_clock(&self, queue: usize) -> Option<(u64, u64)> {
        let (mut card, mut ours) = (0, 0);
        // SAFETY: plain queries of our queue.
        unsafe {
            self.queues[queue].GetClockCalibration(&mut card, &mut ours).ok()?;
            Some((card, self.queues[queue].GetTimestampFrequency().ok()?))
        }
    }

    /// Signals host queue `queue`'s fence behind what was sent to it: the
    /// value (`submitted` is the submission lock's).
    fn signal(&self, submitted: &mut [u64; 2], queue: usize) -> windows::core::Result<u64> {
        submitted[queue] += 1;
        let value = submitted[queue];
        // SAFETY: our queue and its fence.
        unsafe { self.queues[queue].Signal(&self.fences[queue], value) }?;
        self.signalled[queue].store(value, Ordering::Release);
        Ok(value)
    }

    /// Sends a submission's `lists` to host queue `queue` and signals its
    /// fence behind them: the value. Counted as sent beside the other
    /// queue's work where that queue has work the card may still run that
    /// this one was not told to wait for (diagnostics).
    fn send_lists(
        &self,
        submitted: &mut [u64; 2],
        queue: usize,
        lists: &[Option<ID3D12CommandList>],
    ) -> windows::core::Result<u64> {
        // (None where every list of the submission was left out: then only
        // the signal is sent.)
        if !lists.is_empty() {
            crate::cardzones::sending(self, queue);
            // SAFETY: closed lists and our queue.
            unsafe { self.queues[queue].ExecuteCommandLists(lists) };
        }
        #[cfg(feature = "diagnostics")]
        {
            let other = crate::queues::other(queue);
            let waited = self.waited.lock().unwrap_or_else(|e| e.into_inner())[queue];
            // SAFETY: a plain query.
            let done = unsafe { self.fences[other].GetCompletedValue() };
            crate::queues::sent(queue, self.signalled[other].load(Ordering::Acquire) > waited.max(done));
        }
        #[cfg(not(feature = "diagnostics"))]
        crate::queues::sent(queue, false);
        self.signal(submitted, queue)
    }

    /// [`Host::send_lists`] in groups: `lists` up to each of `ends` (places
    /// in `lists`, rising, each below its length) go to the queue with the
    /// fence signalled behind them, then the rest as `send_lists` sends
    /// them. The fence values behind the groups that `ends` closes, in
    /// order, and the value behind the last. A group's signal is reached
    /// once the card has run everything sent to the queue up to it: the
    /// mark from which a bottom-of-pipe write at the end of its last list
    /// counts ([`late_met`]).
    fn send_groups(
        &self,
        submitted: &mut [u64; 2],
        queue: usize,
        lists: &[Option<ID3D12CommandList>],
        ends: &[usize],
    ) -> windows::core::Result<(Vec<u64>, u64)> {
        let mut marks = Vec::with_capacity(ends.len());
        let mut start = 0;
        for &end in ends {
            crate::cardzones::sending(self, queue);
            // SAFETY: closed lists and our queue.
            unsafe { self.queues[queue].ExecuteCommandLists(&lists[start..end]) };
            marks.push(self.signal(submitted, queue)?);
            crate::queues::marked(queue);
            start = end;
        }
        let last = self.send_lists(submitted, queue, &lists[start..])?;
        Ok((marks, last))
    }

    /// Whether [`Host::flights`] of host queue `of` above `floor` may find
    /// any: `of`'s fence signalled past `floor` and past what the card has
    /// run of it. Asked under the submission lock, under which every signal
    /// of a host queue is made: where this says none, `flights` asked after
    /// it in the same section finds none either (what the card has run only
    /// grows). A queue sent nothing has none, without asking the card.
    fn may_fly(&self, of: usize, floor: u64) -> bool {
        let latest = self.signalled[of].load(Ordering::Acquire);
        // SAFETY: a plain query.
        may_fly_above(latest, floor, || unsafe { self.fences[of].GetCompletedValue() })
    }

    /// The flights of host queue `of` the card may still be running whose
    /// fence value is above `floor`, oldest first, each with what it
    /// touches (`None`: not known; made now if it was not at its
    /// submission, [`Flight::touched`]), given to `f` under the line's lock,
    /// with the value of `of`'s fence the other queue was told to wait for
    /// so far ([`Host::order`]). `None` if there are none.
    fn flights<R>(&self, of: usize, floor: u64, f: impl FnOnce(&[(u64, Option<&Touch>)], u64) -> R) -> Option<R> {
        let latest = self.signalled[of].load(Ordering::Acquire);
        let waited = self.waited.lock().unwrap_or_else(|e| e.into_inner())[crate::queues::other(of)];
        // SAFETY: a plain query.
        let done = unsafe { self.fences[of].GetCompletedValue() };
        let floor = floor.max(done);
        if !flies(latest, floor) {
            return None;
        }
        let line = line();
        let flights: Vec<(u64, Option<&Touch>)> = line
            .line
            .iter()
            .filter_map(|item| match item {
                Late::Run(flight) if flight.queue == of && flight.fence > floor => Some((flight.fence, flight.touched())),
                _ => None,
            })
            .collect();
        if flights.is_empty() {
            return None;
        }
        Some(f(&flights, waited))
    }

    /// Before a send of the layer's to the graphics queue (title bytes,
    /// textures, tile mappings, copies on the card): behind every compute
    /// flight in the air, as what the title's shaders read through views
    /// picked from a heap is not tracked. Counted as a send if `touches`
    /// says a flight names what it writes, else as could not tell, by the
    /// send's `kind` (a `SEND_` place of `crate::queues`). The send is
    /// marked for the compute queue's lists ([`Host::sends_signal`]).
    fn graphics_send(&self, kind: usize, touches: impl Fn(&Touch) -> bool) {
        self.sends_made.store(true, Ordering::Relaxed);
        let decided = self.flights(crate::queues::COMPUTE, 0, |flights, waited| {
            let live: Vec<_> = flights.iter().filter(|f| f.0 > waited).collect();
            let latest = live.last()?.0;
            Some((latest, live.iter().any(|(_, t)| t.is_none_or(&touches))))
        });
        if let Some(Some((latest, named))) = decided {
            let why = if named { crate::queues::WHY_SEND } else { crate::queues::WHY_UNTOLD };
            if self.order(crate::queues::GRAPHICS, latest, why) && !named {
                crate::queues::untold_send(kind);
            }
        }
    }

    /// After a submission's sends to the graphics queue (if it made any):
    /// the graphics queue's fence is signalled behind them, and the value is
    /// what every compute queue submission from here on goes behind
    /// ([`Host::compute_lists`]), whatever ran on the graphics queue after
    /// it.
    fn sends_signal(&self, submitted: &mut [u64; 2], late: bool) {
        if !self.sends_made.swap(false, Ordering::Relaxed) || !late {
            return;
        }
        match self.signal(submitted, crate::queues::GRAPHICS) {
            Ok(value) => self.sends_at.store(value, Ordering::Release),
            Err(e) => fail(format_args!("the sends to the graphics queue could not be followed by a signal ({e})")),
        }
    }

    /// Tile mappings of reserved buffers (`crate::sparse`) go to the
    /// graphics queue ahead of the submission's lists: `send` puts them on
    /// the queue it is given. With `unmaps` (mappings taken out) the queue
    /// goes behind every compute flight in the air first
    /// ([`Host::graphics_send`]): a list that holds nothing of the tiles
    /// may still run there. New mappings need no wait: nothing sent before
    /// them reaches their tiles. Either way the send is marked, so that every
    /// compute submission from here on goes behind it ([`Host::sends_signal`]).
    pub(crate) fn tiles_send(&self, unmaps: bool, send: impl FnOnce(&ID3D12CommandQueue)) {
        if unmaps {
            self.graphics_send(crate::queues::SEND_TILES, |_| false);
        } else {
            self.sends_made.store(true, Ordering::Relaxed);
        }
        crate::submitzones::host(|| send(&self.queues[crate::queues::GRAPHICS]));
    }

    /// A send mapped chunks of the pieces' buffers on the graphics queue
    /// (`crate::sparse::send`, under the submission lock): a fence of
    /// their own is signalled behind them there, for the copy queue
    /// ([`Host::copies_behind_tiles`]). The queues' own fences are left to
    /// the submissions.
    pub(crate) fn geometry_tiles_sent(&self) {
        let value = self.tiles_sent.load(Ordering::Relaxed) + 1;
        // SAFETY: our queue and a fence of ours.
        if let Err(e) = unsafe { self.queues[crate::queues::GRAPHICS].Signal(&self.tiles_fence, value) } {
            fail(format_args!("the tile mappings' fence could not be signalled on the graphics queue ({e})"));
        }
        self.tiles_sent.store(value, Ordering::Relaxed);
    }

    /// The copy queue runs nothing sent to it from here on before the
    /// graphics queue has mapped every chunk of the pieces' buffers whose
    /// mapping was sent to it so far: a wait on the copy queue for the mappings' fence,
    /// unless it waits for that much already or the fence has reached it.
    /// Under the submission lock, as the sends are. No queue waits for
    /// what is sent after its own wait: the fence's signal is on the
    /// graphics queue before this wait is on the copy queue, and a host
    /// queue's wait for the copy queue ([`Host::behind_copies`]) is for a
    /// signal the copy queue got before or gets behind this.
    fn copies_behind_tiles(&self) {
        let value = self.tiles_sent.load(Ordering::Relaxed);
        if value <= self.tiles_waited.load(Ordering::Relaxed) {
            return;
        }
        self.tiles_waited.store(value, Ordering::Relaxed);
        // SAFETY: a plain query.
        if unsafe { self.tiles_fence.GetCompletedValue() } >= value {
            return;
        }
        // SAFETY: our queue and a fence of ours, at a value whose signal is
        // on the graphics queue.
        if let Err(e) = unsafe { self.copy_queue.Wait(&self.tiles_fence, value) } {
            fail(format_args!("the copy queue could not be told to wait for the tile mappings ({e})"));
        }
        crate::pieces::copies_waited();
    }

    /// The title's waits put a submission to host queue `queue` behind the
    /// flights `after` names (per host queue, [`Host::execute_late`]): the
    /// other queue's fence value its work is behind by the title's waits,
    /// this one's or an earlier one's on the same queue. What is above it
    /// on the other queue the title left unordered against this submission.
    fn title_ordered(&self, queue: usize, after: [u64; 2]) -> u64 {
        let other = after[crate::queues::other(queue)];
        self.ordered[queue].fetch_max(other, Ordering::AcqRel).max(other)
    }

    /// Before a graphics queue submission's lists (what they touch `g`) go
    /// to the card: behind each compute flight in the air they share
    /// something with ([`meet`]), behind every compute flight if the
    /// layer takes a texture a flight may read through a view picked from
    /// a heap to a copy layout ([`untold`]), and behind a compute flight
    /// whose copy back takes a texture to a copy layout that the lists may
    /// reach so ([`bracketed`]). `floor` is the compute queue's fence value
    /// the title's waits put them behind ([`Host::title_ordered`]).
    fn graphics_lists(&self, g: &Touch, floor: u64) {
        use crate::queues::{COMPUTE, GRAPHICS};
        let Some((shared, untold)) =
            self.flights(COMPUTE, floor, |flights, waited| across(GRAPHICS, g, flights, waited, floor))
        else {
            return;
        };
        self.order(GRAPHICS, shared, crate::queues::WHY_SHARED);
        if let Some((latest, found)) = untold {
            let waited = self.order(GRAPHICS, latest, crate::queues::WHY_UNTOLD);
            crate::queues::untold_textures(GRAPHICS, found, waited);
        }
    }

    /// Before a compute queue submission's lists (what they touch `c`) go
    /// to the card: behind what they need of the graphics queue, and no
    /// more. One wait, for the furthest of
    /// - `title`, the graphics queue's fence value behind the list that
    ///   ends at the bottom-of-pipe write that met the title's value waits
    ///   before them (the flight's own if the write did not end its list);
    /// - with `setup` (a title list with a wait for earlier work), all sent
    ///   to the graphics queue so far;
    /// - the layer's last sends ([`Host::sends_signal`]): its own, or an
    ///   earlier submission's;
    /// - each graphics flight in the air they share something with
    ///   ([`meet`]), every one if the layer takes a texture a flight may
    ///   read through a view picked from a heap to a copy layout
    ///   ([`untold`]), and one whose copy back takes a texture to a copy
    ///   layout that the lists may reach so ([`bracketed`]);
    ///
    /// counted for the reason that asked the furthest (the title's first on
    /// a tie, then a setup list's, the sends', what both touch). `floor` is
    /// the graphics queue's fence value the title's waits put them behind
    /// ([`Host::title_ordered`]).
    fn compute_lists(&self, c: &Touch, title: u64, floor: u64, setup: bool) {
        use crate::queues::{COMPUTE, GRAPHICS};
        let mut need = (title, crate::queues::WHY_TITLE);
        let mut raise = |value: u64, why: usize| {
            if value > need.0 {
                need = (value, why);
            }
        };
        if setup {
            raise(self.signalled[GRAPHICS].load(Ordering::Acquire), crate::queues::WHY_SETUP);
        }
        raise(self.sends_at.load(Ordering::Acquire), crate::queues::WHY_SEND);
        let mut found = [0; 2];
        if let Some((shared, untold)) = self.flights(GRAPHICS, floor, |flights, waited| across(COMPUTE, c, flights, waited, floor)) {
            raise(shared, crate::queues::WHY_SHARED);
            if let Some((latest, textures)) = untold {
                raise(latest, crate::queues::WHY_UNTOLD);
                found = textures;
            }
        }
        let (value, why) = need;
        let waited = self.order(COMPUTE, value, why) && why == crate::queues::WHY_UNTOLD;
        if found != [0; 2] {
            crate::queues::untold_textures(COMPUTE, found, waited);
        }
    }

    /// A compute queue submission's lists go behind the relay's last fetch
    /// of card copies' pieces on the graphics queue ([`RELAY_FETCH`]), if
    /// the card has not run it: a wait on the relay's own fence. Called
    /// with [`QUEUE_ORDER`] held up to the lists' `ExecuteCommandLists`, so
    /// that a fetch is either behind them (it waits for every compute flight
    /// sent before it) or ahead of them. (Not in the card's clock's waits:
    /// the compute queue counts as running while it stands there.)
    fn behind_fetch(&self) {
        let mark = {
            let mut mark = RELAY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
            match mark.as_mut() {
                Some(m) if m.told < m.value => {
                    m.told = m.value;
                    Some((m.fence.clone(), m.value))
                }
                _ => None,
            }
        };
        let Some((fence, value)) = mark else { return };
        // SAFETY: a plain query.
        if unsafe { fence.GetCompletedValue() } >= value {
            return;
        }
        // SAFETY: our queue and the relay's fence, at a value whose signal
        // is on the graphics queue.
        if let Err(e) = unsafe { self.queues[crate::queues::COMPUTE].Wait(&fence, value) } {
            fail(format_args!("the compute queue could not be told to wait for the relay's fetch ({e})"));
        }
        crate::queues::waited(crate::queues::COMPUTE, crate::queues::WHY_FETCH);
        crate::cardzones::behind(crate::queues::COMPUTE, crate::cardzones::WAIT_FETCH);
    }

    /// A queue's submission with [`late`]: the host lists `lists`, taken
    /// from the title's, go to the card in `order` on host queue `queue`
    /// (`crate::queues`), behind the flights whose fence values `after`
    /// names per host queue (the title's value waits before them met by
    /// those flights' bottom-of-pipe writes), and are not waited for.
    /// They join the line of flights and are settled, with the others in
    /// the air, at the next point where what they do can be observed
    /// ([`late`] lists those points); their host lists are reset and kept
    /// for reuse then, as a queue does for the lists it ran.
    pub(crate) fn execute_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, queue: usize, after: [u64; 2]) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        let compute_is_compute = crate::queues::compute_is_compute();
        let Some(segments) = plan_submission_segments(queue, compute_is_compute, order.len(), |idx| {
            lists[order[idx]].host().is_compute()
        }) else {
            let _ = self.execute_late_homogeneous(lists, order, queue, queue, after);
            return;
        };
        if segments.len() == 1 {
            let seg_queue = segments[0].0;
            let _ = self.execute_late_homogeneous(lists, order, seg_queue, queue, after);
            return;
        }
        // Mixed DIRECT and COMPUTE parts (e.g. a compute list promoted to DIRECT
        // mid-recording): submit each contiguous same-queue segment in order,
        // chaining each segment's completion fence into the next segment's `after`.
        let mut owner_seg: Vec<Option<usize>> = vec![None; lists.len()];
        let mut shared_across_segments = false;
        for (seg_idx, (_, range)) in segments.iter().enumerate() {
            for &list_idx in &order[range.clone()] {
                match owner_seg[list_idx] {
                    None => owner_seg[list_idx] = Some(seg_idx),
                    Some(prev) if prev != seg_idx => shared_across_segments = true,
                    Some(_) => {}
                }
            }
        }
        if shared_across_segments {
            // Rare: the same title list was named twice across non-contiguous
            // segments with a different queue in between. Execute each segment
            // synchronously in order and recycle once all finish.
            run_segmented_with(segments, |(seg_queue, range)| {
                let seg_runs: Vec<&HostList> = order[range].iter().map(|&i| lists[i].host()).collect();
                let _ = self.submit(&seg_runs, false, false, seg_queue, queue, [0; 2]);
            });
            crate::list::recycle(lists, &order);
            return;
        }
        let mut slots: Vec<Option<crate::list::Detached>> = lists.into_iter().map(Some).collect();
        let mut chain_after = after;
        run_segmented_with(segments, |(seg_queue, range)| {
            let mut seg_lists = Vec::new();
            let mut remap = vec![usize::MAX; slots.len()];
            let mut seg_order = Vec::with_capacity(range.len());
            for &old_idx in &order[range] {
                let new_idx = if remap[old_idx] == usize::MAX {
                    let idx = seg_lists.len();
                    if let Some(d) = slots[old_idx].take() {
                        seg_lists.push(d);
                    }
                    remap[old_idx] = idx;
                    idx
                } else {
                    remap[old_idx]
                };
                seg_order.push(new_idx);
            }
            if let Some((q, fence)) =
                self.execute_late_homogeneous(seg_lists, seg_order, seg_queue, queue, chain_after)
            {
                chain_after[q] = chain_after[q].max(fence);
            }
        });
        // Any Detached not referenced by `order` (defensive): recycle immediately.
        let unused: Vec<crate::list::Detached> = slots.into_iter().flatten().collect();
        if !unused.is_empty() {
            crate::list::recycle(unused, &[]);
        }
    }

    fn execute_late_homogeneous(
        &self,
        lists: Vec<crate::list::Detached>,
        order: Vec<usize>,
        queue: usize,
        requested_queue: usize,
        after: [u64; 2],
    ) -> Option<(usize, u64)> {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return None;
        }
        // The profiler's zones of what is done here around the submission.
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Join);
        late_threads();
        let sent = {
            let runs = in_order(&lists, &order, crate::list::Detached::host);
            self.submit(&runs, true, false, queue, requested_queue, after)
        };
        let Some((submitted, sent)) = sent else {
            // (Not reached: a submission sent ahead always comes back.)
            crate::list::recycle(lists, &order);
            return None;
        };
        let done_fence = (sent.queue, sent.fence);
        let most = {
            let mut line = line();
            let Line { line: items, written, by_copy, lists: flying, .. } = &mut *line;
            join_ranges(
                written,
                sent.back
                    .iter()
                    .flat_map(|(_, ranges)| ranges.iter().copied())
                    .chain(sent.backs.iter().copied())
                    .chain(closed_in_line(&sent.closed).map(|(_, a, b)| (a, b))),
            );
            join_copy_ranges(
                by_copy,
                sent.back
                    .iter()
                    .flat_map(|(shadow, ranges)| {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.iter().map(move |&(a, b)| (owner, a, b))
                    })
                    .chain(sent.backs.iter().map(|&(a, b)| (0, a, b)))
                    .chain(closed_in_line(&sent.closed)),
            );
            in_air_changed(written, by_copy);
            *flying += order.len();
            items.push(Late::Run(Flight {
                number: sent.number,
                queue: sent.queue,
                fence: sent.fence,
                lists,
                order,
                card: sent.card,
                back: sent.back,
                closed: sent.closed,
                backs: sent.backs,
                touch: sent.touch,
                layers: sent.layers,
                sent_at: sent.sent_at,
            }));
            items.extend(sent.writes.into_iter().map(|(at, what, bytes, mark)| Late::Write(at, what, bytes, mark)));
            *flying >= LATE_MOST
        };
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        RELAY_MOVED.notify_one();
        crate::submitzones::to(crate::submitzones::Place::Most);
        if most {
            // Until there are fewer, not until there are none.
            relay_wait(WHY_MOST, |line| line.lists < LATE_MOST);
        } else {
            LINE_MOVED.notify_one();
        }
        // (The lists of landed flights are reset by the lander, which each
        // landing wakes: not here, on the thread the frame waits for, nor
        // on the relay, whose landings every settle waits for.)
        drop(submitted);
        Some(done_fence)
    }

    /// Runs `list`, a closed list of frame generation's
    /// (`crate::dlssfg`), on the graphics queue, behind everything sent to
    /// it so far, and signals `fence` with `value` behind it. The list
    /// reads the texture the title presents and textures of the caller's
    /// own, and writes those and the swap chain's buffer: nothing a flight
    /// lands, so it is no flight and nothing settles for it.
    pub(crate) fn run_own(&self, list: &ID3D12GraphicsCommandList, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        // SAFETY: a closed list, our queue and the caller's fence.
        unsafe {
            self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(list.cast()?)]);
            self.queues[crate::queues::GRAPHICS].Signal(fence, value)?;
        }
        self.card_sent(crate::queues::GRAPHICS);
        Ok(())
    }

    /// Sends `list`, a closed list of ours (the present's copy), as a
    /// flight ([`late`]): not waited for, settled with the
    /// others. The caller keeps the list and does not reset it before the
    /// submission whose number comes back has finished ([`FINISHED`]); 0 if
    /// it ran and was waited for after all.
    fn execute_own(&self, list: &HostList) -> u64 {
        late_threads();
        let Some((submitted, sent)) =
            self.submit(&[list], true, true, crate::queues::GRAPHICS, crate::queues::GRAPHICS, [0; 2])
        else {
            return 0;
        };
        let number = sent.number;
        {
            let mut line = line();
            let Line { line: items, written, by_copy, lists: flying, .. } = &mut *line;
            join_ranges(
                written,
                sent.back
                    .iter()
                    .flat_map(|(_, ranges)| ranges.iter().copied())
                    .chain(sent.backs.iter().copied())
                    .chain(closed_in_line(&sent.closed).map(|(_, a, b)| (a, b))),
            );
            join_copy_ranges(
                by_copy,
                sent.back
                    .iter()
                    .flat_map(|(shadow, ranges)| {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.iter().map(move |&(a, b)| (owner, a, b))
                    })
                    .chain(sent.backs.iter().map(|&(a, b)| (0, a, b)))
                    .chain(closed_in_line(&sent.closed)),
            );
            in_air_changed(written, by_copy);
            *flying += 1;
            items.push(Late::Run(Flight {
                number,
                queue: sent.queue,
                fence: sent.fence,
                lists: Vec::new(),
                order: Vec::new(),
                card: sent.card,
                back: sent.back,
                closed: sent.closed,
                backs: sent.backs,
                touch: sent.touch,
                layers: sent.layers,
                sent_at: sent.sent_at,
            }));
            items.extend(sent.writes.into_iter().map(|(at, what, bytes, mark)| Late::Write(at, what, bytes, mark)));
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        LINE_MOVED.notify_one();
        RELAY_MOVED.notify_one();
        drop(submitted);
        number
    }

    /// Waits until the thread that lands flights ([`relay_worker`]) has
    /// landed everything in the air ([`late`]) and nothing is being landed.
    /// Every point that settled the flights comes here, so each still sees
    /// title memory, fences and bottom-of-pipe values as after a settle.
    /// `submitted` is the submission lock's value (held by the caller; the
    /// landing thread never takes it); `why` one of the `WHY_` places.
    /// Nothing happens if nothing flies.
    fn settle(&self, _submitted: &mut [u64; 2], why: usize) {
        if !late() {
            return;
        }
        let _zone = larp_tracy::zone!("settle: every flight landed", "why {why}");
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
        relay_wait(why, |line| line.line.is_empty() && !line.settling);
    }

    /// [`Host::execute`], or with `late` the first half of
    /// [`Host::execute_late`]: the lists are prepared and sent to host
    /// queue `queue` (the graphics queue without `late`), behind the flights
    /// `after` names, and what is to be done once they have run comes back
    /// with the submission lock still held.
    fn submit<'a>(
        &'a self,
        runs: &[&HostList],
        late: bool,
        own: bool,
        queue: usize,
        requested_queue: usize,
        after: [u64; 2],
    ) -> Option<(std::sync::MutexGuard<'a, [u64; 2]>, Sent)> {
        let queue = if late {
            queue
        } else if runs.iter().any(|r| r.is_compute()) {
            crate::queues::COMPUTE
        } else {
            crate::queues::GRAPHICS
        };
        let alloc_kind =
            crate::queues::allocator_kind_for_host_queue(queue, crate::queues::compute_is_compute());
        let _ft = crate::frametime::enter(crate::frametime::Bucket::Submission);
        // Diagnostics, with the fed heap's check: the lists' host queue,
        // for its lines (`crate::heapfeed::Reads::check`).
        #[cfg(feature = "diagnostics")]
        let _fed = crate::heapfeed::Submitting::to(queue);
        // The profiler's zones of the stages from here to the return.
        let _zones = crate::submitzones::submission();
        #[cfg(feature = "diagnostics")]
        let called = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_begins();
        // Diagnostics: the phases of the submission (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Begin);
        // One submission at a time from preparation to copy-back: snapshots
        // and the ranges shaders write are per host copy, not per submission.
        let mut submitted =
            crate::submitphase::lock_phase(&self.submitted, crate::submitphase::SubPhase::LockWait);
        #[cfg(feature = "diagnostics")]
        let locked = std::time::Instant::now();
        crate::submitzones::to(crate::submitzones::Place::Plan);
        // Shared refresh batches become their `Refresh` steps before
        // anything reads the steps: the plan for the card and the steps'
        // run key what they do by the step's address.
        for list in runs {
            list.deferred().expand_shared();
        }
        let was_working = working(true);
        submitting(1, runs.len());
        // Flights in the air ([`late`]): a submission that is waited for
        // settles them first, one sent ahead only if preparing it reads
        // what they write.
        if late {
            plan_card_order(runs);
        } else {
            PLANNED.with(|p| p.borrow_mut().clear());
        }
        crate::submitzones::to(crate::submitzones::Place::Blocked);
        if !late {
            self.settle(&mut submitted, WHY_SYNC);
        } else if let Some(why) = late_blocked(runs) {
            if why == WHY_READ {
                #[cfg(feature = "diagnostics")]
                let read_settle = ReadSettle::begin(runs);
                // Only until the flights that may write what is read have
                // landed: their copy-back's end, not the card's other work.
                relay_wait(why, |line| blocked_by(&line.written, &line.by_copy, runs, false).is_none());
                #[cfg(feature = "diagnostics")]
                read_settle.end();
            } else {
                self.settle(&mut submitted, why);
            }
        }
        crate::submitzones::to(crate::submitzones::Place::Sweep);
        tick();
        let behind = late && flying();
        // Before this submission counts as started: what the sweep lets go
        // of is named by no list, and nothing runs now (behind flights the
        // sweep waits for a submission that finds none in the air: there is
        // one at every present).
        static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if !behind {
            sweep();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        } else if now_ms() > SWEPT.load(Ordering::Relaxed) + SWEEP_SETTLE_MS {
            // With the present sent ahead nothing else brings a moment
            // with nothing in the air: one is made for the sweep.
            #[cfg(feature = "diagnostics")]
            let waiting = std::time::Instant::now();
            self.settle(&mut submitted, WHY_SYNC);
            #[cfg(feature = "diagnostics")]
            {
                READ_SETTLES[6].fetch_add(1, Ordering::Relaxed);
                READ_SETTLES[7].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            sweep();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        }
        crate::submitzones::to(crate::submitzones::Place::Begin);
        let behind = late && flying();
        // The slots that waited for a texture's host copy, before the
        // lists that may read them run.
        crate::descriptor::make_waiting();
        // The title's freed view slots whose lists have finished go back to its pool.
        crate::slotfree::send();
        let this_submission = start_submission();
        // The graphics queue's work of this submission (its sends, and its
        // lists if they run there) goes behind a compute flight the title's
        // value waits before it wait for. Otherwise it waits for compute
        // flights only where a send or the lists touch what they touch
        // ([`Host::graphics_send`], [`Host::graphics_lists`]). Compute
        // lists go behind the graphics queue's work they need, and no more
        // ([`Host::compute_lists`]).
        let fifo = plan_promoted_compute_fifo(
            requested_queue,
            queue,
            after[crate::queues::COMPUTE],
            submitted[crate::queues::COMPUTE],
        );
        if queue == crate::queues::GRAPHICS {
            self.order(crate::queues::GRAPHICS, after[crate::queues::COMPUTE], crate::queues::WHY_TITLE);
            if fifo.wait_compute_fence > after[crate::queues::COMPUTE] {
                // Preserve FIFO between earlier title compute submissions on
                // queues[COMPUTE] and this promoted compute submission on
                // queues[GRAPHICS] unconditionally, even without tracked overlap.
                self.order(crate::queues::GRAPHICS, fifo.wait_compute_fence, crate::queues::WHY_SETUP);
            }
        }
        let floor = self.title_ordered(queue, after);
        crate::queues::submitted(queue);
        // A title list with a wait for earlier work (its setup lists): the
        // submission goes behind everything submitted before it on both
        // host queues (on the compute queue at [`Host::compute_lists`]); on
        // its own queue the wait is the list's, recorded anew where the
        // list was submitted before with no reset ([`Host::sync_list`]).
        let setup = runs.iter().any(|r| r.repeat().syncs);
        for r in runs {
            let repeat = r.repeat();
            if repeat.again {
                crate::queues::repeated(queue, repeat.syncs, repeat.worked);
            }
        }
        if setup && queue == crate::queues::GRAPHICS {
            self.order(crate::queues::GRAPHICS, submitted[crate::queues::COMPUTE], crate::queues::WHY_SETUP);
        }
        // Uploads into title texture objects at the title's events
        // (`crate::texevents`, the video planes): recorded here so layout
        // bracketing sees pre-submission layouts, then submitted with the
        // submission's lists or right before `sends_signal`.
        let copy_queue_forced = heap_copy_queue_forced();
        let compute_ever_used = self.signalled[crate::queues::COMPUTE].load(Ordering::Acquire) > 0;
        let object_route = route_object_send(copy_queue_forced, queue, late, compute_ever_used);
        crate::submitzones::to(crate::submitzones::Place::ObjectSend);
        let pending_objects = self.object_send(this_submission, object_route, queue);
        crate::submitzones::to(crate::submitzones::Place::Begin);
        // The ranges shaders write are counted for it (with the relay).
        crate::shadow::preparing(this_submission);
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let (lock, before) = ((locked - called).as_micros() as u64, (started - locked).as_micros() as u64);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::Submissions, 1);
        let mut lists: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(2 * runs.len());
        // Where each run's lists start in `lists`.
        let mut firsts = Vec::with_capacity(runs.len());
        let mut batch = Batch::default();
        // The time a settle of flights takes inside this preparing: the
        // wait for the card and the copy-back have their own places on the
        // frame line (one run showed them twice, "preparing" 250 ms for 135).
        let mut settled = std::time::Duration::ZERO;
        crate::submitzones::to(crate::submitzones::Place::AskOnce);
        crate::vmcalls::set(crate::vmcalls::Phase::AskOnce);
        // One write-watch asking for everything the submission refreshes
        // (`crate::watch::ask_once`): per copy, the span of its refreshed
        // ranges.
        {
            let mut spans: FastMap<usize, (usize, usize)> = FastMap::default();
            for list in runs {
                ask_once_spans(&list.deferred().copies, &mut spans);
            }
            // The sources of steps done on the card ([`copy_late`],
            // [`refresh_late`]): whether the title wrote them under the
            // flights' writes is told by this asking.
            PLANNED.with(|p| {
                for planned in p.borrow().values() {
                    let pieces: Vec<(&std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = match planned {
                        Planned::Copy(source, _, src, len, _) => vec![(source, *src, *src + *len)],
                        Planned::Refresh(pieces) => pieces.iter().map(|(w, a, b)| (w, *a, *b)).collect(),
                        Planned::Fill(shadow, _, _, _, _, from, to) => vec![(shadow, *from, *to)],
                        Planned::Wait(..) => Vec::new(),
                    };
                    for (shadow, a, b) in pieces {
                        if shadow.unwatched() {
                            continue;
                        }
                        let span = spans.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert((a, b));
                        *span = (span.0.min(a), span.1.max(b));
                    }
                }
            });
            let ranges: Vec<(usize, usize)> = spans.into_values().collect();
            crate::watch::ask_once(&ranges);
            // Steps planned for the card whose source the title wrote under
            // the flights' writes: off the plan, and if that blocks the
            // submission now, the wait it would have had before its steps
            // (only for the flights that write what it reads), and the
            // asking again (the landing wrote title memory).
            if late && recheck_plan() && late_blocked(runs) == Some(WHY_READ) {
                let settling = std::time::Instant::now();
                {
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
                    relay_wait(WHY_READ, |line| blocked_by(&line.written, &line.by_copy, runs, false).is_none());
                }
                let waited = settling.elapsed();
                CARD_ORDER[7].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
                settled += waited;
                crate::watch::ask_once(&ranges);
            }
            // Behind flights: the title wrote memory that a flight's shaders
            // may write too, and this submission refreshes it. The flights
            // are settled, and the asking made again: the copy-back wrote
            // title memory, which other copies of it must see.
            if behind && stale_under_flights(runs) {
                let settling = std::time::Instant::now();
                self.settle(&mut submitted, WHY_STALE);
                settled += settling.elapsed();
                crate::watch::ask_once(&ranges);
            }
        }
        crate::vmcalls::set(crate::vmcalls::Phase::Refresh);
        let mut noted = PreludeNotes::default();
        // Where groups of `lists` end ([`Host::send_groups`]), and per run
        // the group its list is in.
        let mut ends: Vec<usize> = Vec::new();
        let mut groups_of: Vec<usize> = Vec::with_capacity(runs.len());
        for (i, list) in runs.iter().enumerate() {
            crate::submitzones::to(crate::submitzones::Place::Steps);
            // Fills of this list to be done on the CPU once the flights
            // that write their bytes have landed ([`fill_late`]): waited
            // for here, with no list's steps under way.
            let waits: Vec<(usize, usize)> = PLANNED.with(|p| {
                p.borrow().values().filter_map(|v| match v {
                    &Planned::Wait(l, a, b) if l == i => Some((a, b)),
                    _ => None,
                }).collect()
            });
            if !waits.is_empty() {
                let met = |line: &Line| waits.iter().any(|&(a, b)| touches(&line.written, a, b));
                if met(&line()) {
                    let waiting = std::time::Instant::now();
                    {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
                        relay_wait(WHY_READ, |line| !met(line));
                    }
                    let waited = waiting.elapsed();
                    FILL_LATE[1].fetch_add(1, Ordering::Relaxed);
                    FILL_LATE[2].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
                    settled += waited;
                }
            }
            list.run_deferred(&mut batch);
            crate::submitzones::to(crate::submitzones::Place::Preludes);
            firsts.push(lists.len());
            let repeat = list.repeat();
            if repeat.again
                && repeat.syncs
                && let Some(sync) = self.sync_list(this_submission, alloc_kind)
            {
                lists.push(Some(sync));
            }
            if let Some(prelude) = list.prelude(&mut noted) {
                lists.push(Some(prelude));
            }
            crate::cardzones::layers_before(i, queue);
            // A list given back with nothing recorded since (that of a
            // title list submitted again with no reset) is not run: its
            // allocator may have been reset since.
            if list.released() {
                crate::allocators::skipped();
            } else {
                #[cfg(feature = "diagnostics")]
                if list.untouched() {
                    crate::allocators::sent_untouched();
                }
                // Its title barriers run, in this order: the layouts they
                // leave are the textures' from here.
                list.layouts_submitted();
                lists.push(list.list.cast().ok());
            }
            // A list that ends at a bottom-of-pipe value write a queue may
            // wait for ends a group: the fence is signalled behind it, and
            // the write counts from there, not from the end of the flight.
            groups_of.push(ends.len());
            if late && list.ends_at_write() {
                ends.push(lists.len());
            }
        }
        // Copies of the textures the title reads by raw address
        // (`crate::copyback`), behind the lists that wrote them; every
        // host texture's layouts are as the lists leave them.
        let mut behind_graphics = None;
        if !own
            && let Some(behind) = crate::copyback::behind(self, runs, this_submission, &mut noted.moves)
        {
            if let Some(inline) = behind.inline {
                lists.push(Some(inline));
            }
            behind_graphics = behind.on_graphics;
        }
        crate::submitzones::to(crate::submitzones::Place::Flush);
        batch.flush();
        crate::submitzones::to(crate::submitzones::Place::Snapshots);
        crate::watch::ask_once_end();
        crate::vmcalls::set(crate::vmcalls::Phase::Snapshot);
        // The snapshots of the ranges shaders may write, left for now
        // (`crate::shadow::take_snapshots`): the refreshes are done, the
        // lists have not gone to the card.
        {
            #[cfg(feature = "diagnostics")]
            let snapshots = std::time::Instant::now();
            crate::shadow::take_snapshots();
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::SnapshotUs, snapshots.elapsed().as_micros() as u64);
        }
        crate::vmcalls::set(crate::vmcalls::Phase::CardBefore);
        crate::submitphase::enter_phase(crate::submitphase::SubPhase::CardSettle);
        // Copies in the card's memory: what changed on their CPU side goes
        // up ahead of the lists, and a compare of what the shaders may
        // write follows them in the same submission.
        let flown = late;
        if flown && self.card_results_low() {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_MOST);
            settled += settling.elapsed();
        }
        // The pieces' uploads (`crate::pieces`): ahead of everything of
        // this submission.
        crate::submitzones::to(crate::submitzones::Place::PiecesSend);
        self.pieces_send(this_submission);
        // Textures of the title's events (`crate::texevents`): their copies
        // ahead of this submission's lists, then the slots the events wrote.
        crate::submitzones::to(crate::submitzones::Place::TextureSend);
        self.texture_send(this_submission);
        crate::submitphase::enter_phase(crate::submitphase::SubPhase::BufObjScan);
        // Buffer objects (`crate::bufobj`, diagnostics): the lists that used
        // one while a write lock on it was open, against the lock now; and
        // the check's sweep, once a frame.
        // An object a list used under an open write lock: the title wrote
        // the bytes the list reads before it recorded the use, and the
        // close that would send them up has not come or comes later. Its
        // bytes as they are now go up ahead of this submission, as the
        // console's GPU reads them when the list runs.
        for l in runs.iter() {
            // Diagnostics: the list's uses of textures against the title's
            // barriers, in the order of submission.
            #[cfg(feature = "diagnostics")]
            crate::barriers::submitted(l);
            let used = l.take_open_uses();
            for object in used.iter().filter(|o| o.in_class()) {
                crate::bufobj::lock_event(object);
                if matches!(crate::shadow::object_written(object), crate::bufobj::Closed::Sent) {
                    crate::bufobj::sent_at_submission(object.len as u64);
                }
            }
            #[cfg(feature = "diagnostics")]
            if !used.is_empty() {
                crate::bufobj::submitting(used);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::bufobj::check::sweep();
        // Route buffer uploads (taken buffers, buffer objects, fed heap) inline
        // on the graphics queue by default, or to the copy queue on compute /
        // when `LARP_HEAP_COPY_QUEUE=1`.
        let copy_route = route_buffer_copies(copy_queue_forced, queue, late, compute_ever_used);
        let mut inline_copies: Vec<CopyUp> = Vec::new();
        // Taken buffers' and buffer objects' bytes
        // (`crate::shadow::owned_sends`): up ahead of everything.
        crate::submitzones::to(crate::submitzones::Place::SmallSend);
        if crate::shadow::owned_sends_waiting() {
            let inline = (copy_route != BufferCopyRoute::CopyQueue).then_some(&mut inline_copies);
            self.small_send(this_submission, inline);
        }
        // The fed heap's copies (`crate::heapfeed`), whichever threads
        // queued them: coalesced and packed into minimal contiguous copies.
        crate::submitzones::to(crate::submitzones::Place::HeapFeed);
        if crate::heapfeed::queued() {
            let inline = (copy_route != BufferCopyRoute::CopyQueue).then_some(&mut inline_copies);
            crate::heapfeed::send(self, this_submission, inline);
        }
        // Tile mappings of reserved buffers (`crate::sparse`): the memory of
        // what the lists of this submission and later ones use, on the
        // graphics queue ahead of them.
        crate::submitphase::enter_phase(crate::submitphase::SubPhase::Sparse);
        crate::sparse::send(self);
        crate::submitphase::enter_phase(crate::submitphase::SubPhase::SendPlan);
        let has_card_copies = CARD_COPIES.with(|c| !c.borrow().is_empty());
        let send_plan = plan_submit_sends(SubmitSendPlanInput {
            copy_route,
            object_route,
            has_inline_copies: !inline_copies.is_empty(),
            has_card_copies,
            has_pending_objects: pending_objects.is_some(),
        });
        let mut card: Option<CardPlan> = None;
        let mut pending_objects = pending_objects;
        let mut batch_prefix: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(2);
        let mut batched_sends = false;
        let mut inline_submitted_ahead = false;
        let mut inline_batched = false;
        for step in send_plan {
            match step {
                SubmitSendStep::BehindCopiesGraphics => {
                    self.behind_copies(crate::queues::GRAPHICS);
                }
                SubmitSendStep::SubmitInlineCopiesAhead => {
                    if let Some((raw, cmd)) = self.record_inline_copies(this_submission, &inline_copies, false, queue) {
                        self.sends_made.store(true, Ordering::Relaxed);
                        crate::cardzones::layers_sending(&[raw], self);
                        // SAFETY: closed command list of ours on our graphics queue; its
                        // allocator and buffers are held until `this_submission` finishes.
                        crate::submitzones::host(|| unsafe {
                            self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(cmd)]);
                        });
                        self.card_sent(crate::queues::GRAPHICS);
                        inline_submitted_ahead = true;
                    }
                }
                SubmitSendStep::CardBefore => {
                    crate::submitzones::to(crate::submitzones::Place::CardBefore);
                    card = self.card_before(runs, flown, queue);
                    if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
                        lists.push(Some(check));
                    }
                }
                SubmitSendStep::SubmitPendingObjectsAhead => {
                    if let Some(pending) = pending_objects.take() {
                        self.graphics_send(crate::queues::SEND_OBJECT_TEXTURES, |t| {
                            pending.texture_keys.iter().any(|k| t.textures.contains_key(k))
                        });
                        crate::cardzones::layers_sending(&[pending.raw], self);
                        // SAFETY: closed command list of ours on our graphics queue; its
                        // allocator and textures are held until `this_submission` finishes.
                        crate::submitzones::host(|| unsafe {
                            self.queues[crate::queues::GRAPHICS].ExecuteCommandLists(&[Some(pending.cmd)]);
                        });
                        self.card_sent(crate::queues::GRAPHICS);
                    }
                }
                SubmitSendStep::BatchPendingObjectsIntoLists => {
                    if let Some(pending) = pending_objects.take() {
                        batch_prefix.push(Some(pending.cmd));
                    }
                }
                SubmitSendStep::BatchInlineCopiesIntoLists => {
                    if let Some((_, cmd)) = self.record_inline_copies(this_submission, &inline_copies, true, queue) {
                        batch_prefix.push(Some(cmd));
                        inline_batched = true;
                    }
                }
                SubmitSendStep::SendsSignal => {
                    batched_sends = !batch_prefix.is_empty();
                    if batched_sends {
                        prepend_lists(std::mem::take(&mut batch_prefix), &mut lists, &mut ends, &mut firsts);
                    }
                    // Keep `late || queue == COMPUTE` so sync compute submissions
                    // (PR #53) also observe graphics sends via `sends_at`.
                    self.sends_signal(&mut submitted, late || queue == crate::queues::COMPUTE);
                    if inline_submitted_ahead && (late || queue == crate::queues::COMPUTE) {
                        self.inline_copy_at.fetch_max(self.sends_at.load(Ordering::Acquire), Ordering::Release);
                    }
                }
                SubmitSendStep::BehindCopiesQueue | SubmitSendStep::ExecuteLists => {}
            }
        }
        let prepared = std::time::Instant::now();
        crate::submitphase::enter_phase(crate::submitphase::SubPhase::Touches);
        // What the lists touch, kept with the flight for the other queue's
        // work while they may run; the lists behind the other queue's
        // flights they need. (Every signal of a host queue is made under the
        // submission lock: the next on `queue` is this submission's first.)
        // ([`Touches`]: made here unless this is a graphics queue
        // submission of the title's lists with no compute flight in the air,
        // which [`Host::graphics_lists`] would find none of; a flight of
        // ours holds no lists to make it from later.)
        let touch = late.then(|| Box::new(Touches::new(noted, submitted[queue])));
        if let Some(t) = &touch
            && touch_now(queue, own, || self.may_fly(crate::queues::COMPUTE, floor))
        {
            let made = t.get(runs, card.as_ref());
            if queue == crate::queues::GRAPHICS {
                self.graphics_lists(made, floor);
            } else {
                self.compute_lists(made, after[crate::queues::GRAPHICS], floor, setup);
            }
        }
        if late {
            crate::submitzones::to(crate::submitzones::Place::Execute);
            let mut ran_graphics_behind = false;
            let signalled = crate::submitzones::host(|| {
                // The compute queue's lists and the relay's fetch go to the
                // queues one at a time ([`Host::behind_fetch`]).
                let _order = (queue == crate::queues::COMPUTE).then(|| {
                    let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                    self.behind_fetch();
                    order
                });
                // A group that would end with the submission's last list
                // is the submission itself.
                ends.retain(|&end| end < lists.len());
                // Behind every copy the copy queue was sent so far, whichever
                // thread queued it: the lists may read what any of them
                // copies.
                self.behind_copies(queue);
                let (marks, mut fence) = self.send_groups(&mut submitted, queue, &lists, &ends)?;
                if let Some(small) = behind_graphics {
                    let small_cmd: ID3D12CommandList = small.1.cast()?;
                    self.order(crate::queues::GRAPHICS, fence, crate::queues::WHY_SHARED);
                    let gfx_fence = self.send_lists(&mut submitted, crate::queues::GRAPHICS, &[Some(small_cmd)])?;
                    keep_small(this_submission, small, Vec::new());
                    self.order(queue, gfx_fence, crate::queues::WHY_SHARED);
                    fence = self.signal(&mut submitted, queue)?;
                    ran_graphics_behind = true;
                }
                Ok::<_, windows::core::Error>((marks, fence))
            });
            if ran_graphics_behind {
                self.card_sent(crate::queues::GRAPHICS);
            }
            self.card_sent(queue);
            crate::submitzones::to(crate::submitzones::Place::After);
            let (marks, fence) = match signalled {
                Ok(sent) => sent,
                Err(e) => fail(format_args!("a submission sent ahead could not be followed by a signal ({e})")),
            };
            if batched_sends {
                // Ensure any subsequent compute submission waits behind our
                // batched graphics sends even if compute had not been used yet,
                // and record the fence for `copy_queue` transition ordering.
                let first_mark = marks.first().copied().unwrap_or(fence);
                self.sends_at.fetch_max(first_mark, Ordering::Release);
                if inline_batched {
                    self.inline_copy_at.fetch_max(first_mark, Ordering::Release);
                }
            }
            if fifo.publish_sends_at_under_lock {
                // Preserve in-order execution on the title's compute queue:
                // publish while `self.submitted` is still held so no concurrent
                // compute submission can read a stale `sends_at`.
                self.sends_at.fetch_max(fence, Ordering::Release);
            }
            let SentRanges { back, closed, backs, writes } = sent_ranges(runs, &groups_of, &marks, fence);
            SUBMISSION_US[0].fetch_add((prepared - started).saturating_sub(settled).as_micros() as u64, Ordering::Relaxed);
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock, before);
            let sent = Sent {
                number: this_submission,
                queue,
                fence,
                card,
                back,
                closed,
                backs,
                writes,
                touch,
                layers: crate::cardzones::layers_sent(runs.len(), queue),
                sent_at: crate::cardzones::sent_at(),
            };
            working(was_working);
            return Some((submitted, sent));
        }
        // Diagnostics: each list on its own, timed (`LARP_GPU_TIMING`).
        #[cfg(feature = "diagnostics")]
        let groups: Vec<&[Option<ID3D12CommandList>]> = if timing() {
            firsts
                .iter()
                .zip(firsts.iter().skip(1).chain([&lists.len()]))
                .map(|(&a, &b)| &lists[a..b])
                .collect()
        } else {
            vec![&lists[..]]
        };
        #[cfg(not(feature = "diagnostics"))]
        let groups = [&lists[..]];
        crate::submitzones::to(crate::submitzones::Place::Sync);
        submitting(2, runs.len());
        crate::vmcalls::set(crate::vmcalls::Phase::Card);
        // Behind every copy the copy queue was sent so far, as above.
        if queue == crate::queues::COMPUTE {
            let sends_at = self.sends_at.load(Ordering::Acquire);
            if sends_at != 0 {
                self.order(crate::queues::COMPUTE, sends_at, crate::queues::WHY_SEND);
            }
        }
        self.behind_copies(queue);
        for (i, group) in groups.iter().enumerate() {
            let _zone = larp_tracy::zone!("synchronous submission: run and wait");
            let started = std::time::Instant::now();
            // SAFETY: closed lists; the fence and event are ours.
            unsafe {
                let waited = self.send_lists(&mut submitted, queue, group).and_then(|value| {
                    self.card_sent(queue);
                    self.fences[queue].SetEventOnCompletion(value, self.event)
                });
                match waited {
                    Ok(()) => {
                        working(false);
                        let _ft_wait = crate::frametime::enter(crate::frametime::Bucket::FenceWait);
                        #[cfg(feature = "diagnostics")]
                        let _waiting = crate::submitzones::within(crate::submitzones::Kind::Landings);
                        // A submission the card has not finished in 5 s is
                        // named with what it holds, then waited for as
                        // before: a title that waits on it gives up
                        // (the title's watchdog after about 30 s)
                        // and nothing said which lists were on the card.
                        #[cfg(feature = "diagnostics")]
                        if WaitForSingleObject(self.event, 5000) == windows::Win32::Foundation::WAIT_TIMEOUT {
                            let held = if timing() { &runs[i..=i] } else { &runs[..] };
                            tracing::warn!(lists = held.len(), submission = this_submission, "host submission: not finished after 5 s; its lists follow");
                            for (n, run) in held.iter().enumerate() {
                                let pipelines = run.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone();
                                let notes = run.notes.lock().unwrap_or_else(|e| e.into_inner());
                                tracing::warn!("  unfinished list {n}: {} commands, pipelines {pipelines:?}", notes.len());
                                // (all of them: the one the card stopped in may be the
                                // list's first, as vkd3d-proton's breadcrumbs showed)
                                for note in notes.iter().take(400) {
                                    tracing::warn!("  unfinished list {n} command: {}", note.0.chars().take(6000).collect::<String>());
                                }
                            }
                            wait_long(self.event, "a host submission");
                            tracing::warn!(ms = started.elapsed().as_millis(), submission = this_submission, "host submission: finished after all");
                        }
                        #[cfg(not(feature = "diagnostics"))]
                        {
                            let _waiting = crate::submitzones::within(crate::submitzones::Kind::Landings);
                            WaitForSingleObject(self.event, INFINITE);
                        }
                        stood(started);
                        working(true);
                    }
                    // Not sent, or sent and not waited for: what follows
                    // counts this submission finished, and what it retired
                    // is freed on that count, under lists that may run.
                    Err(e) => fail(format_args!("a synchronous submission could not be sent and waited for ({e})")),
                }
            }
            // With timing on each group is one of `runs` (and the compare
            // of copies in the card's memory, with the last): every
            // command's time on the card goes to the sums by pipeline.
            #[cfg(feature = "diagnostics")]
            if timing() {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queues[queue].GetTimestampFrequency() }.unwrap_or(1);
                let mut timed = 0.0;
                for (ms, op) in runs[i].slowest(frequency, usize::MAX) {
                    timed += ms;
                    crate::copystat::command_took(&op, ms);
                }
                // What the wait took past the timed commands.
                use crate::copystat::C;
                let outside = (started.elapsed().as_secs_f64() * 1e3 - timed).max(0.0);
                crate::copystat::add(C::TimedGroups, 1);
                crate::copystat::add(if i == 0 { C::TimedOutsideFirstUs } else { C::TimedOutsideUs }, (outside * 1e3) as u64);
                let notes = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                crate::copystat::add(C::UntimedCommands, notes.saturating_sub(STAMPS as usize - 1) as u64);
            }
            // A submission of one list was never named here (`groups.len()
            // > 1` was the test): the two 50 ms lists of the gameplay
            // frame, each a submission of its own, printed nothing.
            #[cfg(feature = "diagnostics")]
            if timing() && started.elapsed() > std::time::Duration::from_millis(50) {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queues[queue].GetTimestampFrequency() }.unwrap_or(1);
                let commands = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                tracing::debug!(ms = started.elapsed().as_millis(), commands, "host lists: a slow one (timing run)");
                for (ms, op) in runs[i].slowest(frequency, 6) {
                    tracing::debug!("  slow list command, {ms:.1} ms: {op}");
                }
            }
            let _ = (i, started);
        }
        if let Some(small) = behind_graphics {
            let started = std::time::Instant::now();
            // SAFETY: prior compute groups already completed on the card; the
            // direct list, fence, and event are ours under the submission lock.
            let waited = unsafe {
                small.1.cast::<ID3D12CommandList>().and_then(|cmd| {
                    let value = self.send_lists(&mut submitted, crate::queues::GRAPHICS, &[Some(cmd)])?;
                    self.card_sent(crate::queues::GRAPHICS);
                    self.fences[crate::queues::GRAPHICS].SetEventOnCompletion(value, self.event)
                })
            };
            match waited {
                Ok(()) => {
                    working(false);
                    let _ft_wait = crate::frametime::enter(crate::frametime::Bucket::FenceWait);
                    let _waiting = crate::submitzones::within(crate::submitzones::Kind::Landings);
                    // SAFETY: our event, armed above.
                    unsafe { WaitForSingleObject(self.event, INFINITE) };
                    stood(started);
                    working(true);
                }
                Err(e) => fail(format_args!("a graphics copy-back list could not be sent and waited for ({e})")),
            }
            keep_small(this_submission, small, Vec::new());
        }
        let _ = &firsts;
        crate::cardzones::layers_unread();
        finish_submission(this_submission);
        let gpu = prepared.elapsed();
        SUBMISSION_US[0].fetch_add((prepared - started).as_micros() as u64, Ordering::Relaxed);
        SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::card_waited(gpu.as_micros() as u64, || {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            let text = format!("{} lists, pipelines {pipelines:?}", runs.len());
            text.chars().take(1200).collect()
        });
        // The host resets a device whose submission runs for about 2 s.
        if gpu > std::time::Duration::from_millis(250) {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            tracing::warn!(ms = gpu.as_millis(), lists = runs.len(), ?pipelines, "host submission: slow, over 250 ms");
        }
        // SAFETY: a plain query.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            // Flights sent ahead were settled before this submission was
            // sent: the card stood in one of these lists.
            for (n, run) in runs.iter().enumerate() {
                let pipelines = run.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone();
                tracing::error!("the submission at the removal, list {n} of {}: pipelines {pipelines:?}", runs.len());
            }
            fail(format_args!(
                "host GPU device removed after a submission of {} lists{}{}",
                runs.len(),
                self.removal_data(runs),
                last_notes(runs)
            ));
        }
        submitting(3, runs.len());
        crate::vmcalls::set(crate::vmcalls::Phase::Back);
        // What shaders wrote goes back before the bottom-of-pipe writes,
        // which tell the title the GPU is done; each range once per
        // submission, however many dispatches declared it (the world's
        // passes declare the same big ranges dozens of times).
        let copying = std::time::Instant::now();
        // For copies in the card's memory the compare has run there: the
        // pieces that differ are fetched and merged.
        if let Some(card) = &card {
            self.card_back(card, &mut submitted, &mut std::collections::HashSet::new());
        }
        let back = declared_writes(runs);
        hand_back(&back);
        if let Some(card) = card {
            self.card_done(card);
        }
        #[cfg(feature = "diagnostics")]
        if !back.is_empty() {
            crate::copystat::add(crate::copystat::C::BackSubmissions, 1);
        }
        // Nothing of this submission goes back to the title: no range of
        // shader writes, no value written when it is done. The wait for
        // such a one is only for order and for what the card still holds.
        #[cfg(feature = "diagnostics")]
        if back.is_empty() && runs.iter().all(|l| l.deferred().writes.is_empty()) {
            use crate::copystat::{C, add};
            add(C::NothingBack, 1);
            add(C::NothingBackUs, gpu.as_micros() as u64);
        }
        COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
        for list in runs {
            // Read backs first: a value written at the bottom of the pipe
            // may be what tells the title that they are there.
            read_backs(list);
            for &(at, what, bytes) in &list.deferred().writes {
                what.write(at as *mut u8, bytes);
            }
        }
        self.log_messages();
        submitting(0, 0);
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_ends(lock, before);
        // With the relay: nothing is in the air now, so no fetch still to
        // be merged is older than the sends to card copies so far, and
        // their notes can go.
        if crate::host::late() {
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        }
        // What waited for this submission goes once the submission lock is
        // let go (the drops need no lock of ours, and no other submission
        // need wait for them), and still before the caller hears that the
        // submission is done.
        drop(submitted);
        bury_finished();
        working(was_working);
        None
    }

    /// With `LARP_D3D12_DRED`: the faulting address and the allocations
    /// it lies in (by the names we give them) or the title memory copy just
    /// below it; for each list that did not finish, the command it stopped
    /// at and what the draws and dispatches in flight there run (the whole
    /// command in a diagnostics build, the program in one without; or, in
    /// lists that never started, the pipelines they bind).
    fn removal_data(&self, runs: &[&HostList]) -> String {
        let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            // vkd3d-proton has only the settings, as stubs: no data.
            return if dred_on() { "; no device-removed data from this D3D12".to_owned() } else { String::new() };
        };
        let mut text = String::new();
        let mut fault_va = None;
        // SAFETY: the outputs are the runtime's, valid while the device
        // lives; nodes are walked as linked, histories have their counts.
        unsafe {
            if let Ok(fault) = dred.GetPageFaultAllocationOutput1()
                && fault.PageFaultVA != 0
            {
                let va = fault.PageFaultVA;
                fault_va = Some(va);
                text.push_str(&format!("; page fault at {va:#x}"));
                for (what, head) in [
                    ("inside", fault.pHeadExistingAllocationNode),
                    ("inside freed", fault.pHeadRecentFreedAllocationNode),
                ] {
                    let mut names = Vec::new();
                    let mut node = head;
                    while let Some(n) = node.as_ref()
                        && names.len() < 8
                    {
                        let name = if n.ObjectNameW.is_null() {
                            "unnamed".to_owned()
                        } else {
                            n.ObjectNameW.to_string().unwrap_or_default()
                        };
                        names.push(format!("{name} (type {})", n.AllocationType.0));
                        node = n.pNext;
                    }
                    if !names.is_empty() {
                        text.push_str(&format!("; {what} {names:?}"));
                    }
                }
                text.push_str(&crate::shadow::near(va));
                text.push_str(&crate::descriptor::host::near_heaps(va));
            }
            // The plain output: the extended one (with marker texts) came
            // back without stopped lists on this host.
            let crumbs = match dred.GetAutoBreadcrumbsOutput() {
                Ok(crumbs) => crumbs,
                Err(e) => {
                    text.push_str(&format!("; no breadcrumbs ({e})"));
                    return text;
                }
            };
            // Every list's progress (done/count), in the runtime's order.
            let mut progress = Vec::new();
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = node.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                let ours = p.pCommandList.as_ref().map(|l| l.as_raw());
                let index = runs.iter().position(|r| Some(r.list.as_raw()) == ours);
                progress.push(format!("{done}/{} {index:?}", p.BreadcrumbCount));
                node = p.pNext;
            }
            text.push_str(&format!("; breadcrumbs (done/count, list) {progress:?}"));
            let mut plain = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = plain.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                if done < p.BreadcrumbCount && !p.pCommandHistory.is_null() {
                    let history =
                        std::slice::from_raw_parts(p.pCommandHistory, p.BreadcrumbCount as usize);
                    text.push_str(&format!(
                        "; a list stopped at command {done} of {} (op {})",
                        p.BreadcrumbCount, history[done as usize].0
                    ));
                    let list = p.pCommandList.as_ref().map(|l| l.as_raw());
                    let run = runs.iter().find(|r| Some(r.list.as_raw()) == list);
                    // The k-th marker command is the k-th note.
                    let markers: Vec<(u32, String)> = run.map_or_else(Vec::new, |r| {
                        let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
                        history
                            .iter()
                            .enumerate()
                            .filter(|(_, op)| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
                            .zip(notes.iter())
                            .map(|((at, _), (note, range))| {
                                let place = fault_va.zip(*range).map(|(va, r)| fault_in(va, r));
                                (at as u32, format!("{note}{}", place.unwrap_or_default()))
                            })
                            .collect()
                    });
                    if done > 0 {
                        text.push_str(&in_flight(history, &markers, done as usize));
                    } else if let Some(r) = run {
                        let pipelines = r.pipelines.lock().unwrap_or_else(|e| e.into_inner());
                        text.push_str(&format!(", its pipelines {pipelines:?}"));
                    }
                }
                plain = p.pNext;
            }
        }
        text
    }

    /// Moves the debug layer's messages into our log; returns the first
    /// error among them.
    pub(crate) fn log_messages(&self) -> Option<String> {
        let Some(queue) = &self.messages else {
            return None;
        };
        let mut first_error = None;
        // SAFETY: each message is read into a buffer of the size the queue
        // reports, then the queue is emptied.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut size = 0;
                if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                    let text = String::from_utf8_lossy(text);
                    let text = text.trim_end_matches('\0');
                    tracing::warn!(id = m.ID.0, severity = m.Severity.0, "D3D12 debug layer: {text}");
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 && first_error.is_none() {
                        first_error = Some(text.to_owned());
                    }
                }
            }
            queue.ClearStoredMessages();
        }
        first_error
    }

    /// This thread's own view heaps ([`TargetViews`]): the start of each,
    /// render target and depth.
    fn target_views(&self) -> (D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_CPU_DESCRIPTOR_HANDLE) {
        TARGET_VIEWS.with(|views| {
            let views = views.get_or_init(|| {
                let heap = |kind, count| {
                    // SAFETY: a plain creation on our device.
                    unsafe {
                        self.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: kind,
                            NumDescriptors: count,
                            ..Default::default()
                        })
                    }
                    .unwrap_or_else(|e| fail(format_args!("no heap for a thread's target views ({e})")))
                };
                TargetViews {
                    rtvs: heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, TARGET_SLOTS),
                    dsvs: heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1),
                }
            });
            // SAFETY: plain queries of live heaps.
            unsafe { (views.rtvs.GetCPUDescriptorHandleForHeapStart(), views.dsvs.GetCPUDescriptorHandleForHeapStart()) }
        })
    }

    /// A host render target view of `resource` in this thread's render
    /// target slot `slot` (below [`TARGET_SLOTS`]), valid until it is
    /// recorded or this thread makes another view at that slot
    /// ([`TargetViews`]).
    pub(crate) fn rtv(
        &self,
        slot: u32,
        resource: Option<&ID3D12Resource>,
        desc: Option<&D3D12_RENDER_TARGET_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(slot < TARGET_SLOTS, "render target slot {slot}");
        // (A list binds no more targets than there are slots.)
        let slot = slot % TARGET_SLOTS;
        // A view of a mip or slice the host texture does not have is a
        // typed null view instead (`descriptor::host::in_texture`: a render
        // target view's description is laid out as an unordered access
        // view's): the host would draw into memory that is not the
        // texture's.
        let resource = match (resource, desc) {
            (Some(texture), Some(d))
                if !crate::descriptor::host::in_texture(
                    texture,
                    &crate::descriptor::host::view_words(d),
                    2,
                    true,
                ) =>
            {
                None
            }
            _ => resource,
        };
        // SAFETY: a slot of this thread's heap and a live resource, or none
        // with a description (a typed null view).
        unsafe {
            let mut handle = self.target_views().0;
            handle.ptr += (slot * self.rtv_size) as usize;
            self.device
                .CreateRenderTargetView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }

    /// A host depth view of `resource` in this thread's depth slot, valid
    /// until it is recorded or this thread makes another depth view
    /// ([`TargetViews`]).
    pub(crate) fn dsv(
        &self,
        resource: &ID3D12Resource,
        desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: this thread's depth slot and a live resource.
        unsafe {
            let handle = self.target_views().1;
            self.device
                .CreateDepthStencilView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }
}

/// Legacy `D3D12_RESOURCE_STATES` bits valid only on a `DIRECT` command list
/// (IndexBuffer, RenderTarget, DepthWrite, DepthRead, PixelShaderResource,
/// StreamOut, ResolveDest, ResolveSource, ShadingRateSource).
const GRAPHICS_ONLY_RESOURCE_STATES: u32 =
    0x2 | 0x4 | 0x10 | 0x20 | 0x80 | 0x100 | 0x1000 | 0x2000 | 0x100_0000;

/// Whether a legacy `D3D12_RESOURCE_STATES` mask contains any bit forbidden on
/// `D3D12_COMMAND_LIST_TYPE_COMPUTE` command lists.
#[inline]
pub(crate) const fn has_graphics_only_state(state: u32) -> bool {
    state & GRAPHICS_ONLY_RESOURCE_STATES != 0
}

/// Cross-queue fence waits and `sends_at` publication required to preserve
/// title compute-queue FIFO when a title compute submission (`requested_queue
/// == COMPUTE`) executes on `queues[GRAPHICS]` (`exec_queue == GRAPHICS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PromotedComputeFifo {
    /// Fence value on `fences[COMPUTE]` that `queues[GRAPHICS]` must wait for
    /// unconditionally before executing this submission.
    wait_compute_fence: u64,
    /// Whether this submission must publish its `fences[GRAPHICS]` signal into
    /// `self.sends_at` while still holding `self.submitted`.
    publish_sends_at_under_lock: bool,
}

fn plan_promoted_compute_fifo(
    requested_queue: usize,
    exec_queue: usize,
    after_compute: u64,
    submitted_compute: u64,
) -> PromotedComputeFifo {
    let promoted = requested_queue == crate::queues::COMPUTE && exec_queue == crate::queues::GRAPHICS;
    PromotedComputeFifo {
        wait_compute_fence: if promoted {
            after_compute.max(submitted_compute)
        } else {
            after_compute
        },
        publish_sends_at_under_lock: promoted,
    }
}

/// Partitions a sequence of host lists into contiguous runs sharing a single
/// compatible host queue so a `DIRECT` list is never submitted to a true
/// `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue and a `COMPUTE` list is never
/// submitted to `queues[GRAPHICS]`.
pub(crate) fn partition_runs_by_queue(
    requested_queue: usize,
    compute_is_compute: bool,
    is_compute_list: &[bool],
) -> Vec<(usize, std::ops::Range<usize>)> {
    let mut out: Vec<(usize, std::ops::Range<usize>)> = Vec::new();
    for (i, &list_is_compute) in is_compute_list.iter().enumerate() {
        let q = if list_is_compute {
            crate::queues::COMPUTE
        } else if compute_is_compute {
            crate::queues::GRAPHICS
        } else {
            requested_queue
        };
        if let Some((last_q, range)) = out.last_mut()
            && *last_q == q
        {
            range.end = i + 1;
        } else {
            out.push((q, i..i + 1));
        }
    }
    out
}

/// Plans submission queue segments for a batch of `len` lists.
/// Returns `None` when the default single-queue fast path applies (no `flags`
/// or `segments` vector allocation), or `Some(segments)` when `COMPUTE` queue
/// partitioning is active.
pub(crate) fn plan_submission_segments(
    requested_queue: usize,
    compute_is_compute: bool,
    len: usize,
    mut is_compute_at: impl FnMut(usize) -> bool,
) -> Option<Vec<(usize, std::ops::Range<usize>)>> {
    if !compute_is_compute {
        return None;
    }
    let flags: Vec<bool> = (0..len).map(&mut is_compute_at).collect();
    Some(partition_runs_by_queue(requested_queue, true, &flags))
}

/// Runs per-queue submission segments in order, fanning out any active
/// [`SubmitTicket`] across all segments so every real submission binds the
/// original ticket sequence and `LIFETIME_FINISHED` waits for every segment.
fn run_segmented_with<T>(segments: Vec<T>, mut run_segment: impl FnMut(T)) {
    let mut seg_tickets = fan_out_active_ticket(segments.len()).into_iter();
    for seg in segments {
        let _seg_active = seg_tickets.next().map(SubmitTicket::activate);
        run_segment(seg);
    }
}

/// Outcome of planning a legacy `ResourceBarrier` transition for a texture of
/// the layer's own (`HostTexture::rest`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnUsePlan {
    /// Already in a compatible state on this list type; no barrier needed.
    NoOp,
    /// Emit `ResourceBarrier(before -> after)` on this list using true states.
    Transition { before: u32, after: u32 },
    /// Resting or requested state involves graphics-only bits that cannot be
    /// legally used or transitioned on a `COMPUTE` list; must execute on a
    /// `DIRECT` list / graphics queue with the true `before -> after` states.
    NeedsDirect { before: u32, after: u32 },
}

/// Plans `HostList::own_use` without ever masking graphics-only bits out of
/// `rest` or `current` (which would misstate `StateBefore` to D3D12 and strip
/// `PIXEL_SHADER_RESOURCE` permanently on `own_back`).
pub(crate) fn plan_own_use(rest: u32, current: Option<u32>, wanted: u32, is_compute: bool) -> OwnUsePlan {
    let from = current.unwrap_or(rest);
    let to = if wanted & !rest == 0 { rest } else { wanted };
    if is_compute
        && (has_graphics_only_state(rest)
            || has_graphics_only_state(from)
            || has_graphics_only_state(to))
    {
        return OwnUsePlan::NeedsDirect { before: from, after: to };
    }
    if from == to {
        OwnUsePlan::NoOp
    } else {
        OwnUsePlan::Transition { before: from, after: to }
    }
}

/// Plans `HostList::own_back` using the true resting state and true current
/// state, never stripping graphics-only bits such as `PIXEL_SHADER_RESOURCE`.
pub(crate) fn plan_own_back(rest: u32, current: u32, is_compute: bool) -> OwnUsePlan {
    if current == rest {
        return OwnUsePlan::NoOp;
    }
    if is_compute && (has_graphics_only_state(rest) || has_graphics_only_state(current)) {
        return OwnUsePlan::NeedsDirect { before: current, after: rest };
    }
    OwnUsePlan::Transition { before: current, after: rest }
}

impl HostList {
    /// The allocator/list kind (`crate::allocators::DIRECT` or `COMPUTE`) this
    /// host list was created for.
    pub(crate) fn alloc_kind(&self) -> usize {
        self.alloc_kind
    }

    /// Whether this host list is a `D3D12_COMMAND_LIST_TYPE_COMPUTE` list.
    pub(crate) fn is_compute(&self) -> bool {
        self.alloc_kind == crate::allocators::COMPUTE
    }

    /// Creates a real open `D3D12_COMMAND_LIST_TYPE_COMPUTE` `HostList` for
    /// unit tests without initializing the global `Host` singleton. Returns
    /// `None` if no D3D12 device is available.
    #[cfg(test)]
    pub(crate) fn test_compute_list() -> Option<(ID3D12Device, ID3D12CommandAllocator, HostList)> {
        Self::test_list_of(crate::allocators::COMPUTE, D3D12_COMMAND_LIST_TYPE_COMPUTE)
    }

    /// Creates a real open `D3D12_COMMAND_LIST_TYPE_DIRECT` `HostList` for
    /// unit tests without initializing the global `Host` singleton.
    #[cfg(test)]
    pub(crate) fn test_direct_list() -> Option<(ID3D12Device, ID3D12CommandAllocator, HostList)> {
        Self::test_list_of(crate::allocators::DIRECT, D3D12_COMMAND_LIST_TYPE_DIRECT)
    }

    /// Creates a real open `D3D12_COMMAND_LIST_TYPE_DIRECT` `HostList` on an
    /// existing `ID3D12Device` (e.g. a WARP device) for unit tests.
    #[cfg(test)]
    pub(crate) fn test_direct_list_on(device: &ID3D12Device) -> Option<(ID3D12CommandAllocator, HostList)> {
        Self::test_list_on(device, crate::allocators::DIRECT, D3D12_COMMAND_LIST_TYPE_DIRECT)
    }

    #[cfg(test)]
    fn test_list_of(
        alloc_kind: usize,
        list_type: D3D12_COMMAND_LIST_TYPE,
    ) -> Option<(ID3D12Device, ID3D12CommandAllocator, HostList)> {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe {
            D3D12CreateDevice(
                None,
                windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0,
                &mut device,
            )
        }
        .ok()?;
        let device = device?;
        let (alloc, host_list) = Self::test_list_on(&device, alloc_kind, list_type)?;
        Some((device, alloc, host_list))
    }

    #[cfg(test)]
    fn test_list_on(
        device: &ID3D12Device,
        alloc_kind: usize,
        list_type: D3D12_COMMAND_LIST_TYPE,
    ) -> Option<(ID3D12CommandAllocator, HostList)> {
        // SAFETY: plain allocator and command list creation.
        let alloc: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(list_type) }.ok()?;
        let list: ID3D12GraphicsCommandList =
            unsafe { device.CreateCommandList(0, list_type, &alloc, None) }.ok()?;
        let list7 = list.cast::<ID3D12GraphicsCommandList7>().ok()?;
        let host_list = HostList {
            list,
            list7,
            alloc_kind,
            pending_barriers: Mutex::default(),
            has_pending_barriers: std::sync::atomic::AtomicBool::new(false),
            needs_direct_retry: std::sync::atomic::AtomicBool::new(false),
            recorded_commands: std::sync::atomic::AtomicBool::new(false),
            deferred: Mutex::default(),
            held_lately: Default::default(),
            scratch: Mutex::default(),
            named: Mutex::default(),
            entries: Mutex::default(),
            away: Mutex::default(),
            twins: Mutex::default(),
            pass_state: std::sync::atomic::AtomicBool::new(false),
            uses_changed: std::sync::atomic::AtomicU64::new(0),
            texture_writes: std::sync::atomic::AtomicU64::new(0),
            prelude: OnceLock::new(),
            behind: OnceLock::new(),
            leases: Mutex::new([None, None, None]),
            pipelines: Mutex::default(),
            budget: OnceLock::new(),
            card_budget: OnceLock::new(),
            indirect_args: Mutex::default(),
            card_constants: Mutex::default(),
            card_reads: Mutex::default(),
            repeat: std::sync::atomic::AtomicU8::new(0),
            card_fills: Mutex::default(),
            card_declared: Mutex::default(),
            card_closed: Mutex::default(),
            id: std::sync::atomic::AtomicU64::new(fresh_id()),
            refresh_epoch: std::sync::atomic::AtomicU64::new(0),
            gpu_write_epoch: GpuWriteEpoch::new(),
            _alive: Counted::new(),
            queries: crate::query::OnList::default(),
            zones: crate::cardzones::OnList::default(),
            notes: Mutex::default(),
            #[cfg(feature = "diagnostics")]
            stamps: OnceLock::new(),
            #[cfg(feature = "diagnostics")]
            barrier_marks: Mutex::default(),
        };
        Some((alloc, host_list))
    }

    /// Marks that at least one GPU command or barrier has been recorded onto
    /// `self.list` / `self.list7` since the last reset.
    #[inline]
    pub(crate) fn mark_recorded(&self) {
        self.recorded_commands.store(true, Ordering::Release);
    }

    /// Requests promotion of this `COMPUTE` host list to `DIRECT` and retry of
    /// the current command without mutating `self`.
    #[inline]
    pub(crate) fn request_direct_retry(&self) {
        self.needs_direct_retry.store(true, Ordering::Release);
    }

    /// Test helper: clears recorded/pending state on this list between test cases.
    #[cfg(test)]
    pub(crate) fn test_clear(&self) {
        self.clear();
    }

    /// Test helper: returns a snapshot of deferred bottom-of-pipe writes queued on this list.
    #[cfg(test)]
    pub(crate) fn test_deferred_writes(&self) -> Vec<crate::queue::Written> {
        self.deferred().writes.iter().map(|&(_, what, _)| what).collect()
    }

    /// Whether enhanced barriers are currently buffered awaiting flush.
    pub(crate) fn has_pending_barriers(&self) -> bool {
        self.has_pending_barriers.load(Ordering::Acquire)
    }

    /// Whether a compute-list `own_use` call encountered a graphics-only
    /// texture state and requested promotion/retry on a `DIRECT` list.
    pub(crate) fn has_needs_direct_retry(&self) -> bool {
        self.needs_direct_retry.load(Ordering::Acquire)
    }

    /// Takes and clears the `needs_direct_retry` flag.
    pub(crate) fn take_needs_direct_retry(&self) -> bool {
        self.needs_direct_retry.swap(false, Ordering::AcqRel)
    }

    /// Whether using own-state texture `copy` with `wanted` on this list
    /// requires a `DIRECT` list (`OwnUsePlan::NeedsDirect`).
    pub(crate) fn own_use_needs_direct(&self, copy: &crate::resource::HostTexture, wanted: u32) -> bool {
        if !self.is_compute() {
            return false;
        }
        let Some(rest) = copy.rest() else { return false };
        let wanted = legal_for(copy.flags(), wanted);
        let current = {
            let away = self.away.lock().unwrap_or_else(|e| e.into_inner());
            away.iter()
                .find(|(c, _)| std::ptr::eq(std::sync::Arc::as_ptr(c), std::ptr::from_ref(copy)))
                .map(|(_, s)| *s)
        };
        matches!(plan_own_use(rest, current, wanted, true), OwnUsePlan::NeedsDirect { .. })
    }

    /// Buffers enhanced barriers to be coalesced and emitted before the next
    /// GPU command or list close (`crate::barriers::PendingBarriers`).
    pub(crate) fn queue_barriers(
        &self,
        globals: &[crate::barriers::Global],
        textures: &[crate::barriers::Texture],
        site: usize,
    ) {
        if globals.is_empty() && textures.is_empty() {
            return;
        }
        let (merged_g, merged_t, flushed) = {
            let mut pending = self.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
            let res = pending.push(globals, textures, site);
            self.has_pending_barriers.store(!pending.is_empty(), Ordering::Release);
            res
        };
        for (fg, ft, fsite) in flushed {
            self.mark_recorded();
            crate::barriers::record_flushed(&self.list7, &fg, &ft, fsite);
        }
        crate::barriers::BARRIER_BATCHES_BUFFERED.fetch_add(1, Ordering::Relaxed);
        if merged_g > 0 {
            crate::barriers::BARRIER_GLOBALS_MERGED.fetch_add(merged_g as u64, Ordering::Relaxed);
        }
        if merged_t > 0 {
            crate::barriers::BARRIER_TEXTURES_MERGED.fetch_add(merged_t as u64, Ordering::Relaxed);
        }
    }

    /// Flushes any buffered enhanced barriers onto `self.list7` in a single
    /// `Barrier` call. Fast-paths with a single atomic load when empty.
    #[inline]
    pub(crate) fn flush_barriers(&self) {
        if !self.has_pending_barriers.load(Ordering::Acquire) {
            return;
        }
        let (globals, textures, site) = {
            let mut pending = self.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
            let taken = pending.take();
            self.has_pending_barriers.store(false, Ordering::Release);
            taken
        };
        if !globals.is_empty() || !textures.is_empty() {
            self.mark_recorded();
            crate::barriers::record_flushed(&self.list7, &globals, &textures, site);
        }
    }

    /// The timestamp heap and its read-back buffer (diagnostics, timing on).
    #[cfg(feature = "diagnostics")]
    fn stamps(&self) -> Option<&(ID3D12QueryHeap, ID3D12Resource)> {
        if !timing() {
            return None;
        }
        self.stamps
            .get_or_init(|| {
                let device = &host()?.device;
                let mut heap: Option<ID3D12QueryHeap> = None;
                let mut back: Option<ID3D12Resource> = None;
                let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: u64::from(STAMPS) * 8,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                // SAFETY: plain object creation.
                unsafe {
                    device
                        .CreateQueryHeap(
                            &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: STAMPS, NodeMask: 0 },
                            &mut heap,
                        )
                        .ok()?;
                    device
                        .CreateCommittedResource(
                            &readback,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut back,
                        )
                        .ok()?;
                }
                crate::hostmem::committed(Pool::Diagnostics, &readback, back.as_ref()?);
                Some((heap?, back?))
            })
            .as_ref()
    }

    /// The noted commands that took longest on the GPU, longest first, as
    /// (milliseconds, text) (diagnostics, timing on, after the list ran).
    #[cfg(feature = "diagnostics")]
    fn slowest(&self, frequency: u64, n: usize) -> Vec<(f64, String)> {
        let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        let (Some((_, back)), count) = (self.stamps(), notes.len().min(STAMPS as usize - 1)) else {
            return Vec::new();
        };
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: (count + 1) * 8 };
        // SAFETY: a read-back buffer the finished list resolved into.
        let stamps: Vec<u64> = unsafe {
            if back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return Vec::new();
            }
            let s = std::slice::from_raw_parts(data.cast::<u64>(), count + 1).to_vec();
            back.Unmap(0, None);
            s
        };
        let mut times: Vec<(f64, String)> = (0..count)
            .map(|i| {
                let ticks = stamps[i + 1].saturating_sub(stamps[i]);
                // The head, and the placements the note ends with (`{mem
                // ...}`, which the sums by placement read): a dispatch's
                // note runs to thousands of characters, and cut at 300
                // those sums saw only the shortest notes.
                let full = &notes[i].0;
                let mut text: String = full.chars().take(300).collect();
                if text.len() < full.len()
                    && let Some(at) = full.rfind(" {mem ")
                {
                    text.push_str(&full[at..]);
                }
                (ticks as f64 * 1e3 / frequency.max(1) as f64, text)
            })
            .collect();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        times.truncate(n);
        times
    }

    pub(crate) fn close(&self) {
        self.flush_barriers();
        crate::query::close(self);
        self.card_budget_out();
        // The fills held for the close (`crate::fillclose`), on the thread
        // that closes the list.
        self.deferred().at_close.run(true);
        // After everything else the list records.
        self.own_back();
        crate::cardzones::close(self);
        #[cfg(feature = "diagnostics")]
        if let Some((heap, back)) = self.stamps() {
            let count = (self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32).min(STAMPS - 1);
            // SAFETY: an open list, our heap and read-back buffer.
            unsafe {
                self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
                self.list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, back, 0);
            }
        }
        // SAFETY: our list.
        if let Err(e) = unsafe { self.list.Close() } {
            fail(format_args!(
                "a host command list did not close ({e}): a command recorded into it was invalid"
            ));
        }
        self.closed_side(LEASE_LIST);
    }

    /// Opens the list for recording on one of this thread's allocators,
    /// with nothing of its last recording kept. Only after the list's last
    /// submission finished (a host list is submitted again only after
    /// that), and with the list closed.
    pub(crate) fn reset(&self) {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        self.clear();
        self.open();
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::ResetNs, started.elapsed().as_nanos() as u64);
    }

    /// [`HostList::reset`] for a list given back ([`HostList::release`]) or
    /// with nothing recorded since: it is opened, and holds nothing of what
    /// it held before.
    pub(crate) fn open(&self) {
        if let Err(e) = self.open_side(LEASE_LIST, &self.list) {
            fail(format_args!("a host command list did not reset ({e})"));
        }
    }

    /// Once the list's last submission finished, with the list closed: what
    /// it kept for its commands goes, as at [`HostList::reset`], and its
    /// recording, its prelude's and its list behind's give their
    /// allocators back. It stays closed and holds nothing to run
    /// ([`HostList::released`]) until it is opened again.
    pub(crate) fn release(&self) {
        self.clear();
        *self.leases.lock().unwrap_or_else(|e| e.into_inner()) = [None, None, None];
    }

    /// Whether the list was given back ([`HostList::release`]) and not
    /// opened since: it holds nothing, and its allocator may have been
    /// reset, so it is not to be run.
    pub(crate) fn released(&self) -> bool {
        self.leases.lock().unwrap_or_else(|e| e.into_inner())[LEASE_LIST].is_none()
    }

    /// Opens `list` (this list, its prelude or its list behind: `side`, a
    /// place in [`HostList::leases`]) on one of this thread's allocators;
    /// the side's last recording gives its allocator back first. Only once
    /// the side's last submission has finished.
    fn open_side(&self, side: usize, list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
        let mut leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        leases[side] = None;
        let lease = crate::submitzones::host(|| crate::allocators::open(self.alloc_kind, list))?;
        leases[side] = Some(lease);
        Ok(())
    }

    /// The side `side` was closed ([`HostList::open_side`]).
    fn closed_side(&self, side: usize) {
        if let Some(lease) = &self.leases.lock().unwrap_or_else(|e| e.into_inner())[side] {
            lease.closed();
        }
    }

    /// What the list kept for its last recording goes. Only after the
    /// list's last submission finished.
    fn clear(&self) {
        {
            let mut pending = self.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
            pending.clear();
            self.has_pending_barriers.store(false, Ordering::Release);
            self.needs_direct_retry.store(false, Ordering::Release);
            self.recorded_commands.store(false, Ordering::Release);
        }
        self._alive.used();
        self.id.store(fresh_id(), Ordering::Relaxed);
        {
            let mut deferred = self.deferred();
            deferred.clear();
            for held in &self.held_lately {
                held.store(0, Ordering::Relaxed);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::texlevels::reset(std::ptr::from_ref(self) as usize);
        crate::query::reset(self);
        self.zones.reset();
        self.named.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.away.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pass_state.store(false, Ordering::Relaxed);
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.repeat.store(0, Ordering::Relaxed);
        if let Some(c) = self.card_constants.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            // Every submission of the list has run: the buffer is free, and
            // in the common state again.
            (c.1, c.2) = (0, false);
        }
        self.notes.lock().unwrap_or_else(|e| e.into_inner()).clear();
        {
            let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
            (scratch.current, scratch.used) = (0, 0);
            // Every submission of the list has run: nothing reads its
            // scratch memory any more, and the next list to ask takes it.
            give_chunks(std::mem::take(&mut scratch.chunks));
        }
    }

    /// A command of the title's about to be recorded uses title texture
    /// `resource`, host copy `copy`, in a way that needs legacy state
    /// `wanted` (a target, a depth target read or written, a shader's read
    /// or unordered access, a copy's or resolve's side). The list records
    /// no layout change for it: the title's barriers have the texture in a
    /// layout that holds the use (`crate::barriers`; diagnostics count a
    /// use they do not, `crate::barriers::used`). Noted: that the list
    /// names the texture and whether it writes it ([`Touch`]), and a write
    /// for the copy back (`crate::copyback`). A texture of the layer's own
    /// (an object at a loaded handle) is moved for the use
    /// ([`HostList::own_use`]).
    ///
    /// Whether the use is another than the list's last of the texture: a
    /// write after a read or another write, a read after a write, or the
    /// first ([`Named::last`]).
    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(crate) fn uses(&self, resource: crate::object::This, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) -> bool {
        let legal = legal_for(copy.flags(), wanted);
        if copy.rest().is_some() && !self.own_use(copy, wanted) {
            // `own_use` detected `OwnUsePlan::NeedsDirect` on a COMPUTE list
            // and set `needs_direct_retry`. Bail out BEFORE mutating `deferred`,
            // `named`, `uses_changed`, or `texture_writes` so an aborted COMPUTE
            // list is never dirtied or falsely treated as touched.
            return false;
        }
        if crate::copyback::writes(legal) {
            self.deferred().wrote.entry(resource as usize).or_insert_with(|| copy.clone());
            // Diagnostics: a GPU writer of a texture whose lock writes go
            // into its host copy (`crate::texevents` `lock_written`).
            #[cfg(feature = "diagnostics")]
            copy.note_list_write();
        }
        // (By what the title asks: unordered access to a depth texture,
        // which its host copy's flags do not allow, writes its twin.)
        let write = wanted & WRITE_STATES != 0;
        let class = use_class(wanted);
        let (before, _new) = {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            let n = named.entry(std::sync::Arc::as_ptr(copy) as usize).or_insert_with(|| Named::of(copy));
            let before = std::mem::replace(&mut n.last, class);
            if before != class {
                n.seen = 0;
            }
            let new = n.seen & wanted != wanted || wanted == 0 && before != class;
            n.seen |= wanted;
            n.write |= write;
            (before, new)
        };
        // Diagnostics: what the title's barriers say of the texture where
        // the use stands. (Unordered access asked of a depth texture is
        // its twin's: the title has the texture in that layout all the
        // same.)
        #[cfg(feature = "diagnostics")]
        if _new && copy.rest().is_none() {
            const UNORDERED_ACCESS: u32 = 0x8;
            let needed = if wanted == UNORDERED_ACCESS { wanted } else { legal };
            crate::barriers::used(self, resource as usize, needed, std::panic::Location::caller());
        }
        if before == class {
            return false;
        }
        self.uses_changed.fetch_add(1, Ordering::Relaxed);
        // (A texture the list names first has no draw of the list that
        // made it readable.)
        if write && before != 0 {
            self.texture_writes.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// How often a texture the list names went from another use to one
    /// that writes it (a target, unordered access, a copy or resolve
    /// destination, a clear): while it and [`HostList::id`] stand, what a
    /// draw did to make a texture readable for its shaders still holds
    /// (`crate::draw`'s `Seen`).
    pub(crate) fn texture_writes(&self) -> u64 {
        self.texture_writes.load(Ordering::Relaxed)
    }

    /// The list's last use of `copy` ([`HostList::uses`]), if it has one:
    /// for the diagnostics that read a texture inside the list.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn last_use(&self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> Option<u32> {
        let named = self.named.lock().unwrap_or_else(|e| e.into_inner());
        named.get(&(std::sync::Arc::as_ptr(copy) as usize)).map(|n| n.last).filter(|&last| last != 0)
    }

    /// The list's number and how often the last use of a texture it names
    /// changed since: while the key is the same, the last use noted of
    /// every texture is the one noted when the key was read.
    pub(crate) fn uses_key(&self) -> (u64, u64) {
        (self.id(), self.uses_changed.load(Ordering::Relaxed))
    }

    /// A barrier of the title's just read for this list leaves the
    /// subresources `sub` of host texture `copy` in host layout `layout`
    /// (`crate::barriers` `title_groups`); `written`: the title writes
    /// the texture in the layout the entry goes to. Kept for the list's
    /// submission ([`HostList::layouts_submitted`]); the list names the
    /// texture for the order between the host queues ([`Touch`]), as
    /// written where the entry says so.
    pub(crate) fn stated(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, sub: [u32; 6], layout: u32, written: bool) {
        {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            named.entry(std::sync::Arc::as_ptr(copy) as usize).or_insert_with(|| Named::of(copy)).write |= written;
        }
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).push((copy.clone(), sub, layout));
    }

    /// The list is submitted, in the title's order: its textures are in
    /// the layouts its barriers leave them in
    /// (`crate::resource::HostTexture::stated`).
    fn layouts_submitted(&self) {
        for (copy, sub, layout) in self.entries.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            copy.stated(*sub, *layout);
        }
    }

    /// A texture of the layer's own (`crate::resource::HostTexture::rest`)
    /// is about to be used in this list in a way that needs legacy state
    /// `wanted`: moved there from the state the list has it in, its resting
    /// state where that holds the use. [`HostList::own_back`] brings it
    /// back before the list closes, so every list finds it resting.
    /// Returns `false` if `OwnUsePlan::NeedsDirect` was encountered on a
    /// `COMPUTE` list (after setting `needs_direct_retry`), leaving `away` and
    /// `self.list` untouched.
    fn own_use(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) -> bool {
        let Some(rest) = copy.rest() else { return true };
        let wanted = legal_for(copy.flags(), wanted);
        let plan = {
            let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
            let at = away.iter().position(|(c, _)| std::sync::Arc::ptr_eq(c, copy));
            let current = at.map(|at| away[at].1);
            let plan = plan_own_use(rest, current, wanted, self.is_compute());
            if let OwnUsePlan::Transition { after, .. } = plan {
                match at {
                    Some(at) if after == rest => drop(away.swap_remove(at)),
                    Some(at) => away[at].1 = after,
                    None => away.push((copy.clone(), after)),
                }
            }
            plan
        };
        match plan {
            OwnUsePlan::NoOp => true,
            OwnUsePlan::Transition { before, after } => {
                self.flush_barriers();
                self.mark_recorded();
                let barrier = transition(
                    &copy.texture,
                    D3D12_RESOURCE_STATES(before as i32),
                    D3D12_RESOURCE_STATES(after as i32),
                );
                // SAFETY: an open list and a live texture.
                unsafe { self.list.ResourceBarrier(&[barrier]) };
                true
            }
            OwnUsePlan::NeedsDirect { .. } => {
                // Never mask StateBefore or emit a graphics-only transition on a
                // COMPUTE list; signal the caller to promote to DIRECT and retry.
                self.needs_direct_retry.store(true, Ordering::Release);
                false
            }
        }
    }

    /// Before the close: every texture of the layer's own the list has out
    /// of its resting state goes back to it ([`HostList::own_use`]).
    fn own_back(&self) {
        let away = std::mem::take(&mut *self.away.lock().unwrap_or_else(|e| e.into_inner()));
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = away
            .iter()
            .filter_map(|(copy, state)| {
                let rest = copy.rest()?;
                match plan_own_back(rest, *state, self.is_compute()) {
                    OwnUsePlan::Transition { before, after } => Some(transition(
                        &copy.texture,
                        D3D12_RESOURCE_STATES(before as i32),
                        D3D12_RESOURCE_STATES(after as i32),
                    )),
                    OwnUsePlan::NoOp | OwnUsePlan::NeedsDirect { .. } => None,
                }
            })
            .collect();
        if !barriers.is_empty() {
            self.flush_barriers();
            self.mark_recorded();
            // SAFETY: an open list and live textures (`away`).
            unsafe { self.list.ResourceBarrier(&barriers) };
        }
    }

    /// The list's commands name the twin of a depth texture (a view of it,
    /// a copy): held until the list is reset, whatever the title releases.
    pub(crate) fn holds_twin(&self, twin: &std::sync::Arc<crate::resource::Twin>) {
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).entry(std::sync::Arc::as_ptr(twin) as usize).or_insert_with(|| twin.clone());
    }

    /// Records the copy of the subresources `sub` of depth texture `depth`
    /// into its colour twin (`colour`) or of the twin's into the depth
    /// texture, the depth texture in the common layout
    /// (`crate::barriers`); the twin from its resting state and back.
    /// False, counted and said once, for a range of a depth texture with a
    /// stencil plane: its planes' twins are copied whole.
    fn twin_copy(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
        colour: bool,
    ) -> bool {
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        if twin.through.is_some() && sub != crate::barriers::WHOLE {
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::add(crate::barriers::stats::TWINS_NOT, 1);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    ?sub,
                    "title barriers: one takes a range of a depth texture with a stencil plane into or out of \
                     unordered access; the planes' twins are copied whole, and this one is not (said once; counted)"
                );
            });
            return false;
        }
        self.holds_twin(twin);
        if !colour {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            named.entry(std::sync::Arc::as_ptr(depth) as usize).or_insert_with(|| Named::of(depth)).write = true;
        }
        crate::cardzones::own(self, "layer: depth textures and their twins");
        self.flush_barriers();
        self.mark_recorded();
        self.own_use(&twin.colour, if colour { COPY_DEST } else { COPY_SOURCE });
        record_twin_copy(&self.list, depth, twin, sub, colour);
        self.own_use(&twin.colour, UNORDERED_ACCESS);
        true
    }

    /// Behind a barrier of the title's that takes the subresources `sub`
    /// of depth texture `depth` into UNORDERED_ACCESS: its twin, which the
    /// shaders write and read from here, is given what the texture holds.
    pub(crate) fn twin_in(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
    ) {
        if self.twin_copy(depth, twin, sub, true) {
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::add(crate::barriers::stats::TWINS_IN, 1);
        }
    }

    /// Ahead of a barrier of the title's that takes the subresources `sub`
    /// of depth texture `depth` out of UNORDERED_ACCESS: the texture is
    /// given what the shaders wrote to its twin. A depth plane's twin is
    /// drawn into the plane by a pass ([`record_plane_pass`]), outside the
    /// title's occlusion queries, the whole texture taken to
    /// DEPTH_STENCIL_WRITE for it and back; the pass leaves the list with
    /// its own state, which the next draw or dispatch replaces with the
    /// title's before it sets anything ([`HostList::pass_state_left`]).
    pub(crate) fn twin_out(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const PIXEL_SHADER_RESOURCE: u32 = 0x80;
        if !self.twin_copy(depth, twin, sub, false) {
            return;
        }
        #[cfg(feature = "diagnostics")]
        crate::barriers::stats::add(crate::barriers::stats::TWINS_OUT, 1);
        let Some(plane) = &twin.plane else { return };
        if self.is_compute() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!("compute queue: skipped graphics depth-plane twin pass on a compute command list (said once)");
            });
            return;
        }
        self.flush_barriers();
        crate::query::outside(self, || {
            let [write, back] = crate::barriers::depth_written(depth);
            crate::barriers::record_textures(&self.list, &[write]);
            self.own_use(plane, PIXEL_SHADER_RESOURCE);
            record_plane_pass(&self.list, &depth.texture, &plane.texture);
            self.own_use(plane, UNORDERED_ACCESS);
            crate::barriers::record_textures(&self.list, &[back]);
        });
        self.pass_state.store(true, Ordering::Relaxed);
    }

    /// Before a draw or dispatch sets anything on the list: whether the
    /// list holds the state of the pass that draws a depth plane's twin
    /// into the plane ([`HostList::twin_out`]), which the caller replaces
    /// with the title's.
    pub(crate) fn pass_state_left(&self) -> bool {
        self.pass_state.load(Ordering::Relaxed) && self.pass_state.swap(false, Ordering::Relaxed)
    }

    /// At submission: the list that runs just before this one with the
    /// fills done on the card ([`fill_late`]), if it has any. What it
    /// reads goes into `noted`.
    fn prelude(&self, noted: &mut PreludeNotes) -> Option<ID3D12CommandList> {
        let _zone = larp_tracy::zone!("list prelude");
        let fills = std::mem::take(&mut *self.card_fills.lock().unwrap_or_else(|e| e.into_inner()));
        noted.read.extend(fills.iter().map(|(_, _, shadow, _, _)| std::sync::Arc::as_ptr(shadow) as usize));
        if fills.is_empty() {
            return None;
        }
        let Some(list) = self.prelude.get_or_init(|| host().and_then(|h| h.prelude_list_of(self.alloc_kind))).as_ref() else {
            fail(format_args!("no host list for a prelude"));
        };
        let after_state = if self.is_compute() {
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                | D3D12_RESOURCE_STATE_COPY_SOURCE
                | D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT
        } else {
            D3D12_RESOURCE_STATE_GENERIC_READ
        };
        // SAFETY: the prelude's last submission has finished (the list's
        // has: a host list is submitted again only after that); the
        // buffers are live.
        let recorded = unsafe {
            self.open_side(LEASE_PRELUDE, list).and_then(|()| {
                crate::cardzones::layer(list, false, "layer: preludes");
                // Behind what the flights' shaders wrote to the copies,
                // into the scratch (a GPU upload heap's buffer, in the
                // common state, taken to the copy state by the copy),
                // which the list's draws then read.
                FILL_LATE[5].fetch_add(1, Ordering::Relaxed);
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    ..Default::default()
                }]);
                let mut chunks: Vec<&ID3D12Resource> = Vec::new();
                for (chunk, at, shadow, from, len) in &fills {
                    list.CopyBufferRegion(chunk, *at, &shadow.buffer, *from, *len);
                    if !chunks.iter().any(|c| c.as_raw() == chunk.as_raw()) {
                        chunks.push(chunk);
                    }
                }
                let read: Vec<D3D12_RESOURCE_BARRIER> = chunks
                    .iter()
                    .map(|c| transition(c, D3D12_RESOURCE_STATE_COPY_DEST, after_state))
                    .collect();
                list.ResourceBarrier(&read);
                crate::cardzones::layer_close(list);
                list.Close()
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host prelude did not record ({e})"));
        }
        self.closed_side(LEASE_PRELUDE);
        // The copies are held by the list's steps until it is reset.
        drop(fills);
        list.cast().ok()
    }

    /// Notes what the command about to be recorded does, as a marker
    /// command whose text the list keeps (diagnostics, with device-removed
    /// data on): the report pairs the breadcrumbs' marker commands with the
    /// texts in order and names the commands a fault stopped among.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_op(&self, what: impl FnOnce() -> String) {
        self.note(what, None);
    }

    /// As [`HostList::note_op`], for a copy that reads the host GPU range
    /// `(address, bytes)`: the report places the faulting address in it.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_read(&self, what: impl FnOnce() -> String, range: (u64, u64)) {
        self.note(what, Some(range));
    }

    #[cfg(feature = "diagnostics")]
    fn note(&self, what: impl FnOnce() -> String, range: Option<(u64, u64)>) {
        if !dred_on() {
            crate::capture::op(std::ptr::from_ref(self) as usize, what);
            return;
        }
        {
            let started = std::time::Instant::now();
            let at = self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32;
            if let Some((heap, _)) = self.stamps() && at < STAMPS - 1 {
                self.flush_barriers();
                // SAFETY: an open list and our query heap.
                unsafe { self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
            }
            let what = what();
            crate::capture::op(std::ptr::from_ref(self) as usize, || what.clone());
            self.marker(what, range);
            crate::copystat::add(crate::copystat::C::NoteNs, started.elapsed().as_nanos() as u64);
        }
    }

    /// In a build without diagnostics, with device-removed data on: notes
    /// the program the title's draw or dispatch about to be recorded runs
    /// (`what`: its kind and the pipeline's name), as [`HostList::note_op`]
    /// notes the whole command in a diagnostics build. Called where that
    /// is, so the report reads the two alike; with nothing else noted, a
    /// command of the layer's own has no marker before it.
    #[cfg(not(feature = "diagnostics"))]
    pub(crate) fn note_program(&self, what: impl FnOnce() -> String) {
        if dred_on() {
            self.marker(what(), None);
        }
    }

    /// A marker command with `what` as its text, and the text kept in the
    /// order recorded: the runtime's history of a list has the marker
    /// commands and not their texts, so the k-th marker is the k-th note.
    fn marker(&self, what: String, range: Option<(u64, u64)>) {
        let text: Vec<u16> = what.encode_utf16().chain([0]).collect();
        const UNICODE: u32 = 0;
        // SAFETY: an open list; the marker is copied when recorded.
        unsafe {
            self.list.SetMarker(UNICODE, Some(text.as_ptr().cast()), 2 * text.len() as u32)
        };
        self.notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((what, range));
    }

    /// A submission takes this host list for a title list holding `repeat`.
    pub(crate) fn mark(&self, repeat: Repeat) {
        let bits = u8::from(repeat.syncs) | (u8::from(repeat.again) << 1) | (u8::from(repeat.worked) << 2);
        self.repeat.store(bits, Ordering::Relaxed);
    }

    /// What [`HostList::mark`] was told.
    fn repeat(&self) -> Repeat {
        let bits = self.repeat.load(Ordering::Relaxed);
        Repeat { syncs: bits & 1 != 0, again: bits & 2 != 0, worked: bits & 4 != 0 }
    }

    /// Whether nothing recorded since the list was opened does any work:
    /// no recorded GPU command or barrier (legacy, flushed, or pending),
    /// no deferred step, no named texture, no bottom-of-pipe write. Pure state
    /// setters do not count.
    pub(crate) fn untouched(&self) -> bool {
        if self.recorded_commands.load(Ordering::Acquire) || self.has_pending_barriers.load(Ordering::Acquire) {
            return false;
        }
        {
            let deferred = self.deferred();
            if !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.copies_held.is_empty()
                && deferred.held.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.at_close.is_empty())
            {
                return false;
            }
        }
        self.named.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Notes a pipeline the list binds.
    pub(crate) fn used_pipeline(&self, name: &str) {
        let mut pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        if !pipelines.contains(name) {
            pipelines.insert(name.to_owned());
        }
    }

    fn deferred(&self) -> std::sync::MutexGuard<'_, Deferred> {
        self.deferred.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Copies `len` bytes from `src` to `dst` when the list is submitted.
    ///
    /// Each copy is done at submission through the kernel, which reports a
    /// page that is not there instead of faulting (`copy_mapped`), tells
    /// the write watch and the guards, and ends the refreshes gathered so
    /// far: a call into the kernel for some 480 bytes, 14,042 times a frame
    /// in one run (6.8 MB; "moves 19 ms" with the refreshes' own reads).
    pub(crate) fn defer_copy(&self, dst: *mut u8, src: *const u8, len: usize, from: StepFrom) {
        let mut deferred = self.deferred();
        deferred
            .copies
            .push(Step::Copy(dst as usize, src as usize, len, from));
        deferred.refreshed.clear();
        self.refresh_epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// `len` bytes of the host copy `shadow` from title
    /// address `address`, copied on the card where the list stands into its
    /// device-local constants buffer: the GPU address of the bytes there (on
    /// 256 bytes, for a constant buffer view), or `None` (no buffer, no room).
    ///
    /// A fill of upload memory reads title memory on the CPU at submission,
    /// and a submission whose fill reads what a flight's shaders write waits
    /// for the flight to land (52-80 ms a frame in the world, one table
    /// constant buffer of 512 bytes). Read on the card, behind the flight (on
    /// the same host queue by its order, on the other by a wait for what the
    /// list's copies on the card read, [`meet`]), those bytes are what the
    /// shaders wrote without the wait; title writes to them reach the copy
    /// first, through its refresh.
    pub(crate) fn card_constants(&self, shadow: &crate::shadow::Shadow, address: u64, len: u64) -> Option<u64> {
        let (buffer, at) = self.card_constants_at(shadow, address, len)?;
        // SAFETY: a live buffer.
        Some(unsafe { buffer.GetGPUVirtualAddress() } + at)
    }

    /// [`Self::card_constants`], as the buffer and the byte in it (on 256
    /// bytes) the copy is at: what a raw view of the bytes is made from (a
    /// table's constants, `crate::draw`).
    pub(crate) fn card_constants_at(
        &self,
        shadow: &crate::shadow::Shadow,
        address: u64,
        len: u64,
    ) -> Option<(ID3D12Resource, u64)> {
        const SIZE: u64 = 1 << 20;
        let host = host()?;
        let offset = shadow.offset_in(address)?;
        if len == 0 || shadow.left(address) < len {
            return None;
        }
        let room = len.next_multiple_of(256);
        let mut c = self.card_constants.lock().unwrap_or_else(|e| e.into_inner());
        if c.is_none() {
            let buffer = host.uav_buffer(Pool::Bind, SIZE)?;
            name(&buffer, || "list constants on the card".into());
            *c = Some((buffer, 0, false));
        }
        let (buffer, used, readable) = c.as_mut()?;
        let buffer: &ID3D12Resource = buffer;
        if *used + room > SIZE {
            return None;
        }
        let at = *used;
        *used += room;
        self.record_card_constants_copy(buffer, at, readable, &shadow.buffer, offset, len);
        self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).push((
            std::ptr::from_ref(shadow) as usize,
            address as usize,
            (address + len) as usize,
        ));
        Some((buffer.clone(), at))
    }

    /// Records the barrier + `CopyBufferRegion` + barrier sequence for
    /// [`Self::card_constants_at`].
    fn record_card_constants_copy(
        &self,
        buffer: &ID3D12Resource,
        at: u64,
        readable: &mut bool,
        src: &ID3D12Resource,
        offset: u64,
        len: u64,
    ) {
        // Read as a constant buffer (a root view) and through a raw view (a
        // table's constants): every read state a shader's buffer takes (compute
        // lists omit PIXEL_SHADER_RESOURCE).
        let constants = if self.is_compute() {
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        } else {
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
        };
        self.flush_barriers();
        self.mark_recorded();
        // SAFETY: an open list; both buffers are live and the ranges inside
        // them (checked above).
        unsafe {
            if *readable {
                self.list.ResourceBarrier(&[transition(buffer, constants, D3D12_RESOURCE_STATE_COPY_DEST)]);
            }
            // What shaders of this list wrote to the copy before, first.
            self.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            }]);
            self.list.CopyBufferRegion(buffer, at, src, offset, len);
            self.list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST, constants)]);
            *readable = true;
        }
    }

    /// [`copy_late`], at a title buffer copy the submission's plan takes to
    /// the card: both copies' ranges brought up to date, the destination's
    /// declared written by this submission, and the copy recorded for the
    /// list's prelude.
    fn copy_on_card(
        &self,
        source: &std::sync::Arc<crate::shadow::Shadow>,
        dest: &std::sync::Arc<crate::shadow::Shadow>,
        dst: usize,
        src: usize,
        len: usize,
        batch: &mut Batch,
    ) {
        let (Some(from), Some(to)) = (source.offset_in(src as u64), dest.offset_in(dst as u64)) else {
            return;
        };
        // The source's title bytes around what the flights' shaders write.
        batch.add(source, src, len, Ask::sized(Who::Fill, len as u64));
        // The destination as title memory has it, then declared written:
        // what changes there is found after the flight and put back, as
        // for a shader's write (`Step::GpuWrite`).
        batch.add(dest, dst, len, Ask::sized(Who::Fill, len as u64));
        batch.flush_one(dest);
        {
            let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
            dest.writing(dst, len);
        }
        self.card_declared.lock().unwrap_or_else(|e| e.into_inner()).push((dest.clone(), dst, len));
        CARD_COPIES.with(|c| {
            c.borrow_mut().push(CardCopy {
                src: source.clone(),
                from,
                dst: dest.clone(),
                to,
                len: len as u64,
            })
        });
    }

    /// The scratch chunk of this list in a GPU upload heap that holds
    /// `[dst, dst + len)`, and the offset there ([`fill_late`]).
    fn fill_chunk(&self, dst: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
        let s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        s.chunks
            .iter()
            .find(|(c, size)| c.card && c.data <= dst && dst + len <= c.data + *size as usize)
            .map(|(c, _)| (c.buffer.clone(), (dst - c.data) as u64))
    }

    /// Copies `len` bytes of title memory at `src` into the list's upload
    /// memory at `dst` when the list is submitted.
    /// (Or at the list's close, on the recording thread, for a table's
    /// constant view whose source is in the transient pool:
    /// `crate::fillclose`.)
    pub(crate) fn defer_fill(&self, dst: *mut u8, src: *const u8, len: usize, from: StepFrom) {
        // A piece's address is not memory: its system copy is read
        // (`crate::pieces`).
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as *const u8;
        let mut deferred = self.deferred();
        if deferred.at_close.hold(dst as usize, src as usize, len, from) {
            return;
        }
        deferred.copies.push(Step::Fill(dst as usize, src as usize, len, from));
    }

    /// Diagnostics: a bind of `pipeline` names `size` bytes of constants at
    /// title address `address` that the card reads in the heap view
    /// (`crate::constcheck`).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn heap_constants(&self, address: u64, size: u32, pipeline: usize) {
        self.deferred().heap_constants.note(address, size, pipeline);
    }

    /// Diagnostics, with the fed heap's check: a bind reads `len` bytes at
    /// title address `address` of the fed heap (`crate::heapfeed::Reads`).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn fed_read(&self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        self.deferred().fed_reads.note(address, len, ask);
    }

    /// Brings `[address, address + len)` of a buffer's host copy up to date
    /// when the list is submitted (once per range until a title copy
    /// intervenes), keeping the copy alive until the list is reset.
    pub(crate) fn defer_refresh(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
        ask: Ask,
    ) {
        let mut deferred = self.deferred();
        let deferred = &mut *deferred;
        record_refresh_step(
            &mut deferred.refreshed,
            &mut deferred.copies,
            std::sync::Arc::as_ptr(shadow) as usize,
            shadow,
            address,
            len,
            ask,
            Step::Refresh,
        );
    }

    /// Batched [`HostList::defer_refresh`]: takes the deferred lock once,
    /// reserves space for `asks`, and records the exact same deduplicated
    /// refresh steps in the exact same order.
    pub(crate) fn defer_refresh_many(
        &self,
        asks: &[(&std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask)],
    ) {
        if asks.is_empty() {
            return;
        }
        let mut deferred = self.deferred();
        let deferred = &mut *deferred;
        deferred.copies.reserve(asks.len());
        deferred.refreshed.reserve(asks.len());
        for &(shadow, address, len, ask) in asks {
            record_refresh_step(
                &mut deferred.refreshed,
                &mut deferred.copies,
                std::sync::Arc::as_ptr(shadow) as usize,
                shadow,
                address,
                len,
                ask,
                Step::Refresh,
            );
        }
    }

    /// [`HostList::defer_refresh_many`] for a batch shared with whoever
    /// else holds it (other lists, other frames): one step
    /// ([`Step::RefreshShared`]), with no key put into `refreshed` and no
    /// host copy's count moved while the title records. At the
    /// submission's start it becomes exactly the steps `defer_refresh_many`
    /// would have recorded here, duplicates and order included
    /// ([`Deferred::expand_shared`]): that work moves from the recording
    /// thread to the submitting one.
    #[allow(
        dead_code,
        reason = "draw.rs's heap pass switches over in a later change"
    )]
    pub(crate) fn defer_refresh_shared(&self, asks: SharedRefreshes) {
        if asks.is_empty() {
            return;
        }
        let mut deferred = self.deferred();
        deferred.copies.push(Step::RefreshShared(asks));
        deferred.shared_refreshes = true;
    }

    /// Brings exactly `[address, address + len)` of a buffer's host copy up
    /// to date when the list is submitted, copied whole (`Step::Exact`),
    /// once per range until a title copy intervenes; keeps the copy alive
    /// until the list is reset.
    pub(crate) fn defer_exact(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
        ask: Ask,
    ) {
        let mut deferred = self.deferred();
        // Apart from a plain refresh of the same range.
        let key = exact_key(std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if deferred.refreshed.insert(key) {
            deferred.copies.push(Step::Exact(shadow.clone(), address, len, ask));
        }
    }

    /// Shaders of the list write `[address, address + len)` of a buffer's
    /// host copy: copied back into title memory once the list has run.
    pub(crate) fn defer_gpu_write(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        self.deferred()
            .copies
            .push(Step::GpuWrite(shadow.clone(), address, len));
    }

    /// A read back: once the list has run, `rows` rows of `row` bytes go
    /// from `buffer` (rows 256-byte pitched, see `PlacedFootprint::host_rows`)
    /// to title memory at `dst`, pitched `pitch`. The buffer lives until
    /// the list is reset.
    pub(crate) fn defer_read_back(&self, buffer: ID3D12Resource, dst: *mut u8, [row, rows, pitch]: [usize; 3]) {
        self.deferred().backs.push((buffer, dst as usize, [row, rows, pitch]));
    }

    /// For `crate::copyback`: the textures the list moved into a write
    /// state since its reset, by resource, with their host copies.
    pub(crate) fn wrote(&self) -> Vec<(usize, std::sync::Arc<crate::resource::HostTexture>)> {
        self.deferred().wrote.iter().map(|(&k, c)| (k, c.clone())).collect()
    }

    /// For `crate::copyback`: records the list that runs behind the
    /// submission this list ends (`record` fills it) and returns it closed.
    /// As for the prelude, the list is not executing: a host list is
    /// submitted again only once its last submission has run.
    pub(crate) fn record_behind(&self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> Option<ID3D12CommandList> {
        let list = self
            .behind
            .get_or_init(|| host().and_then(|h| h.prelude_list_of(self.alloc_kind)))
            .as_ref()?;
        // SAFETY: as above; the caller records commands on live objects.
        let recorded = unsafe {
            self.open_side(LEASE_BEHIND, list).and_then(|()| {
                crate::cardzones::layer(list, false, "layer: copies back behind the lists");
                record(list);
                crate::cardzones::layer_close(list);
                list.Close()
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host list of texture copies back did not record ({e})"));
        }
        self.closed_side(LEASE_BEHIND);
        list.cast().ok()
    }

    /// For `crate::copyback`: copies into textures' readback buffers
    /// recorded behind this submission of the list, counted once it has run
    /// (`read_backs`).
    pub(crate) fn defer_texture_backs(&self, backs: Vec<crate::copyback::Back>) {
        self.deferred().texture_backs.extend(backs);
    }

    /// For `crate::copyback`: the list declares `[address, address + len)`
    /// of the readback object whose copy is `shadow` written (shader
    /// writes, a copy into it): copied back behind its submission. Kept as
    /// one span per copy.
    pub(crate) fn note_readback(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) {
        let end = address.saturating_add(len);
        let mut d = self.deferred();
        match d.readbacks.iter_mut().find(|(s, _, _)| std::sync::Arc::ptr_eq(s, shadow)) {
            Some(r) => {
                r.1 = r.1.min(address);
                r.2 = r.2.max(end);
            }
            None => d.readbacks.push((shadow.clone(), address, end)),
        }
    }

    /// For `crate::copyback`: the readback objects' ranges the list
    /// declared written since its reset ([`HostList::note_readback`]).
    pub(crate) fn readback_writes(&self) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
        self.deferred().readbacks.clone()
    }

    /// For `crate::copyback`: copies of readback objects recorded behind
    /// this submission of the list, landed once it has run (`read_backs`).
    pub(crate) fn defer_readback_backs(&self, backs: Vec<crate::copyback::readbacks::Back>) {
        self.deferred().readback_backs.extend(backs);
    }

    /// Stores `what` (`bytes` of it) at `dst` once the list has run.
    pub(crate) fn defer_write(&self, dst: *mut u8, what: crate::queue::Written, bytes: usize) {
        self.deferred().writes.push((dst as usize, what, bytes));
    }

    /// The list ends at a bottom-of-pipe value write a queue may wait for
    /// (`crate::list`'s cut there): its submission signals the host queue's
    /// fence behind it, and the write counts from that signal.
    pub(crate) fn end_at_write(&self) {
        self.deferred().ends_at_write = true;
    }

    /// Whether [`HostList::end_at_write`] was said since the list's reset.
    pub(crate) fn ends_at_write(&self) -> bool {
        self.deferred().ends_at_write
    }

    /// A mapped upload buffer of `size` bytes, alive until the list is
    /// reset.
    ///
    /// shortcut: one buffer per copy; pool them once uploads are frequent.
    pub(crate) fn upload(&self, host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        let (buffer, data) = host.upload_buffer(Pool::Upload, size)?;
        name(&buffer, || format!("list upload {size:#x}"));
        self.deferred().hold_upload(buffer.clone(), size);
        Some((buffer, data))
    }

    /// `len` bytes of upload memory (256-byte aligned) until the list is
    /// reset: the host GPU address and the CPU pointer.
    pub(crate) fn scratch(&self, len: u64) -> Option<(u64, *mut u8)> {
        self.scratch_at(len, false, SCRATCH_ALIGN).map(|(_, gpu, data)| (gpu, data))
    }

    /// As [`Self::scratch_view`], for a table's list of words
    /// (`crate::draw`'s `State::place`) placed on 16 bytes, not 256
    /// ([`LIST_ALIGN`]): a list of ten words takes 48 bytes, not 256, so a
    /// chunk holds five times the lists and fewer of them are copied
    /// forward into another chunk.
    #[allow(clippy::type_complexity)]
    pub(crate) fn scratch_words(&self, len: u64) -> Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64, u64, *mut u8)> {
        let (place, gpu, data) = self.scratch_at(len, true, LIST_ALIGN)?;
        let (buffer, offset) = place?;
        Some((buffer, offset, gpu, data))
    }

    /// As [`Self::scratch`], for a view of the bytes: the buffer they are
    /// in and their offset there, the host GPU address and the CPU pointer.
    ///
    /// The buffer is lent, not counted (no AddRef, and no Release when the
    /// caller is done: a count every recording thread's binds changed
    /// under vkd3d-proton). The list holds it until it is reset or released
    /// (`HostList::clear`: its chunks given back, its uploads let go), and
    /// that is done only with the list closed after its submissions ran,
    /// never while a recording call holds the list: within the caller's
    /// recording call the buffer lives. A caller that keeps it past that
    /// takes a count of its own (`InterfaceRef::to_owned`).
    #[allow(clippy::type_complexity)]
    pub(crate) fn scratch_view(&self, len: u64) -> Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64, u64, *mut u8)> {
        let (place, gpu, data) = self.scratch_at(len, true, SCRATCH_ALIGN)?;
        let (buffer, offset) = place?;
        Some((buffer, offset, gpu, data))
    }

    /// [`Self::scratch`]; with `place`, also the buffer, lent as
    /// [`Self::scratch_view`] says, and the offset in it. `align`: what the
    /// bytes are placed on ([`SCRATCH_ALIGN`], [`LIST_ALIGN`]); each
    /// caller's offset is on its own, whatever others took before it.
    #[allow(clippy::type_complexity)]
    fn scratch_at(
        &self,
        len: u64,
        place: bool,
        align: u64,
    ) -> Option<(Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64)>, u64, *mut u8)> {
        // SAFETY: a buffer the list holds until its reset or release, which
        // a recording call that borrows the list does not see happen
        // ([`Self::scratch_view`]).
        let lent = |buffer: &ID3D12Resource| unsafe {
            windows::core::InterfaceRef::from_raw(std::ptr::NonNull::new_unchecked(buffer.as_raw()))
        };
        let host = host()?;
        let mut guard = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        let s = &mut *guard;
        let len = scratch_len(len, align);
        if len > SCRATCH_CHUNK {
            let (buffer, data) = scratch_buffer(host, len)?;
            name(&buffer, || format!("list scratch {len:#x}"));
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let place = place.then(|| (lent(&buffer), 0));
            self.deferred().hold_upload(buffer, len);
            return Some((place, gpu, data));
        }
        let (index, at) = match scratch_place(&s.chunks, &mut s.current, &mut s.used, len, align) {
            Ok(found) => found,
            Err(size) => {
                let chunk = take_chunk(host, size)?;
                s.chunks.push((chunk, size));
                // (A chunk just taken is empty and at least `len` long.)
                scratch_place(&s.chunks, &mut s.current, &mut s.used, len, align).ok()?
            }
        };
        let (data, gpu) = (s.chunks[index].0.data, s.chunks[index].0.gpu);
        let place = place.then(|| (lent(&s.chunks[index].0.buffer), at));
        Some((place, gpu + at, (data + at as usize) as *mut u8))
    }

    /// The bytes of scratch chunks the list holds now (after a reset:
    /// none).
    pub(crate) fn scratch_kept(&self) -> u64 {
        let scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        scratch.chunks.iter().map(|c| c.1).sum()
    }

    /// The host address of the list's indirect-work budget, zeroed at each
    /// submission of the list from the first use after a reset on.
    pub(crate) fn budget(&self) -> Option<u64> {
        let (buffer, data) = self
            .budget
            .get_or_init(|| {
                let (b, d) = host()?.shared_buffer(Pool::Bind, 256)?;
                Some((b, d as usize))
            })
            .as_ref()?;
        let card = self.card_budget.get_or_init(|| self.make_card_budget()).as_ref();
        let mut deferred = self.deferred();
        if !deferred.budget_zeroed {
            deferred.budget_zeroed = true;
            let at = *data;
            // SAFETY: the list's own mapped words, written before it runs.
            // The words after the budget hold what the clamp noted about the
            // list's last run (mesh dispatches: the largest group count
            // asked for, the groups asked in all; with the card's copy, as
            // the list's end copied them here): taken, then zeroed.
            deferred.copies.push(Step::Host(Box::new(move || unsafe {
                let words = at as *mut u32;
                let (largest, all) = (words.add(1).read_volatile(), words.add(2).read_volatile());
                MESH_GROUPS[0].fetch_max(u64::from(largest), Ordering::Relaxed);
                MESH_GROUPS[1].fetch_add(u64::from(all), Ordering::Relaxed);
                // Word 0: the budget the last run spent (with the card's
                // copy, as the list's end copied it here).
                let spent = u64::from(words.read_volatile());
                BUDGET_SPENT[0].fetch_max(spent, Ordering::Relaxed);
                if spent >= 1 << 27 {
                    BUDGET_SPENT[1].fetch_add(1, Ordering::Relaxed);
                }
                for (k, note) in CLAMP_NOTES.iter().enumerate() {
                    note.fetch_add(u64::from(words.add(5 + k).read_volatile()), Ordering::Relaxed);
                }
                // Words 7 and 8: the check of records executed as made
                // (`crate::indirect::record_check`).
                #[cfg(feature = "diagnostics")]
                {
                    let asked = &crate::indirect::EXEMPT_ASKED;
                    asked[0].fetch_add(u64::from(words.add(7).read_volatile()), Ordering::Relaxed);
                    asked[1].fetch_max(u64::from(words.add(8).read_volatile()), Ordering::Relaxed);
                    asked[2].fetch_max(u64::from(words.add(9).read_volatile()), Ordering::Relaxed);
                }
                for k in 0..10 {
                    words.add(k).write_volatile(0);
                }
            })));
            drop(deferred);
            if let Some(card) = card {
                self.zero_card_budget(card);
            }
        }
        // SAFETY: a live buffer.
        Some(unsafe { card.unwrap_or(buffer).GetGPUVirtualAddress() })
    }

    /// The budget's words in the card's own memory, if the list can zero
    /// them itself (`WriteBufferImmediate`). The clamp charges them with
    /// atomics, at least two in a row for every clamp; in mapped memory on
    /// a card of its own each of them crosses the bus.
    fn make_card_budget(&self) -> Option<ID3D12Resource> {
        self.list.cast::<ID3D12GraphicsCommandList2>().ok()?;
        let buffer = host()?.uav_buffer(Pool::Bind, 256)?;
        name(&buffer, || "indirect budget".to_owned());
        Some(buffer)
    }

    /// Records, before the list's first clamp, the zeroing of the card's
    /// copy of the budget: common, written as a copy, then left for
    /// unordered access until the list closes ([`HostList::card_budget_out`]).
    fn zero_card_budget(&self, card: &ID3D12Resource) {
        let Ok(list2) = self.list.cast::<ID3D12GraphicsCommandList2>() else {
            return;
        };
        // SAFETY: a live buffer.
        let at = unsafe { card.GetGPUVirtualAddress() };
        let zeros = [0u64, 4, 8, 12, 16, 20, 24, 28, 32, 36].map(|offset| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: at + offset,
            Value: 0,
        });
        self.flush_barriers();
        self.mark_recorded();
        // SAFETY: an open list; the buffer is the list's own and in the
        // common state at the start of every recording.
        unsafe {
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list2.WriteBufferImmediate(zeros.len() as u32, zeros.as_ptr(), None);
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }

    /// Before the list closes, if this recording charged the card's copy
    /// of the budget: its notes on mesh records go to the mapped words
    /// (read at the next submission), and it goes back to common.
    fn card_budget_out(&self) {
        if !self.deferred().budget_zeroed {
            return;
        }
        let (Some(Some(card)), Some(Some((mapped, _)))) =
            (self.card_budget.get(), self.budget.get())
        else {
            return;
        };
        self.flush_barriers();
        // SAFETY: an open list; both buffers are the list's own. The
        // mapped one is promoted from common to the copy destination.
        unsafe {
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            // The budget spent too, for the frame line (`BUDGET_SPENT`).
            self.list.CopyBufferRegion(mapped, 0, card, 0, 40);
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }

    /// A device-local unordered-access buffer of at least `size` bytes for
    /// clamped indirect arguments, reused across executions and resets of the
    /// list. Smaller buffers replaced mid-list stay alive until
    /// [`HostList::reset`].
    pub(crate) fn indirect_scratch(&self, size: u64) -> Option<ID3D12Resource> {
        let needed = size.max(64 << 10);
        let mut slot = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((buffer, cap)) = &*slot
            && *cap >= needed
        {
            return Some(buffer.clone());
        }
        let prev = slot.as_ref().map_or(0, |(_, cap)| *cap);
        let alloc = prev
            .saturating_mul(2)
            .max(needed)
            .next_multiple_of(64 << 10);
        // A piece of a heap of ours (`crate::heaps`): a clamp writes a place
        // of it before the execution it is for fetches there.
        let host = host()?;
        let buffer = crate::heaps::buffer(
            &host.device,
            crate::heaps::Kind::Card,
            Pool::Bind,
            alloc,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )
        .or_else(|| host.uav_buffer(Pool::Bind, alloc))?;
        name(&buffer, || format!("indirect arguments {alloc:#x}"));
        let old = slot.replace((buffer.clone(), alloc));
        drop(slot);
        if let Some((old_buf, _)) = old {
            self.keep(&old_buf);
        }
        Some(buffer)
    }

    /// A place of `size` bytes in the list's indirect scratch buffer
    /// ([`HostList::indirect_scratch`]) that no earlier clamp of this
    /// recording wrote: from where the last one's ended, in a bigger buffer
    /// when the one in use is full (nothing of this recording read that
    /// one). A clamp's write is ordered after nothing, so it must not land
    /// where an earlier execution of the list fetches. The buffer and the
    /// offset.
    pub(crate) fn indirect_slot(&self, size: u64) -> Option<(ID3D12Resource, u64)> {
        let at = self.deferred().indirect_used;
        let buffer = self.indirect_scratch(at.checked_add(size)?)?;
        self.deferred().indirect_used = at + size;
        Some((buffer, at))
    }

    /// The list uses the buffer object `object` (`crate::bufobj`) while a
    /// write lock on it is open: noted once per object, and counted.
    /// Whether this was the list's first such use of it.
    pub(crate) fn note_open_use(&self, object: &std::sync::Arc<crate::bufobj::Object>) -> bool {
        let mut d = self.deferred();
        if d.open_uses.iter().any(|o| std::sync::Arc::ptr_eq(o, object)) {
            return false;
        }
        d.open_uses.push(object.clone());
        drop(d);
        #[cfg(feature = "diagnostics")]
        crate::bufobj::used_open(object);
        true
    }

    /// Diagnostics (the repeat check): whether the list noted a use of
    /// `object` under an open write lock ([`HostList::note_open_use`]) not
    /// yet taken.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn noted_open_use(&self, object: &std::sync::Arc<crate::bufobj::Object>) -> bool {
        self.deferred().open_uses.iter().any(|o| std::sync::Arc::ptr_eq(o, object))
    }

    /// The buffer objects noted by [`HostList::note_open_use`] since the
    /// reset, taken (at the list's submission).
    pub(crate) fn take_open_uses(&self) -> Vec<std::sync::Arc<crate::bufobj::Object>> {
        std::mem::take(&mut self.deferred().open_uses)
    }

    /// What the list's refreshes are at: its number and how often
    /// `refreshed` was emptied since. While the key is the same, a refresh
    /// the list asked for is in `refreshed`.
    pub(crate) fn refresh_key(&self) -> (u64, u64) {
        (self.id(), self.refresh_epoch.load(Ordering::Relaxed))
    }

    /// Notes that a GPU write (shader UAV write or on-card copy such as
    /// `list::copy_owned`) modified a shadow copy on this list.
    pub(crate) fn note_gpu_write(&self) {
        self.gpu_write_epoch.note();
    }

    /// How many GPU writes into shadow copies this list has recorded so far.
    pub(crate) fn gpu_write_epoch(&self) -> u64 {
        self.gpu_write_epoch.get()
    }

    /// Diagnostics (the repeat check): whether the list asked a refresh of
    /// `len` bytes at `address` of `shadow` since `refreshed` was last
    /// emptied.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn refresh_asked(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) -> bool {
        let mut deferred = self.deferred();
        // A shared batch's asks are in `refreshed` once it is expanded.
        deferred.expand_shared();
        deferred
            .refreshed
            .contains(&(std::sync::Arc::as_ptr(shadow) as usize, address, len))
    }

    /// Holds host copy `shadow` (one whose card buffer is the layer's,
    /// `crate::shadow::Shadow::only_held`) until the list is reset, once
    /// however often it is asked: the copy holds its buffer, and the
    /// submission's plan counts it as read by the list. Whether this was
    /// the list's first hold of it. A copy asked again while it is at its
    /// place in `held_lately` takes no lock (a table's entries ask once per
    /// list and view, `crate::draw`'s `Seen`; root views, vertex buffers
    /// and the heap pass ask at their every use).
    pub(crate) fn hold_copy(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        let copy = std::sync::Arc::as_ptr(shadow) as usize;
        let fed = shadow.fed();
        let lately = &self.held_lately[held_place(copy, fed)];
        // Counted only where the counters are on (`crate::tablefill::add`'s
        // own gate, asked here first): this runs at every root view, vertex
        // buffer and heap pass use, so with them off it costs no call.
        let counting = cfg!(feature = "diagnostics") || crate::cardzones::times();
        let first = if lately.load(Ordering::Relaxed) == copy {
            if counting {
                crate::tablefill::add(crate::tablefill::N::HoldsFree, 1);
            }
            false
        } else {
            if counting {
                use crate::tablefill::N;
                crate::tablefill::add(if fed { N::HoldsFedLocked } else { N::HoldsLocked }, 1);
            }
            let mut deferred = self.deferred();
            let first = match deferred.copies_held.entry(copy) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(shadow.clone());
                    true
                }
                std::collections::hash_map::Entry::Occupied(_) => false,
            };
            lately.store(copy, Ordering::Relaxed);
            first
        };
        #[cfg(feature = "diagnostics")]
        {
            use crate::descriptor::host::drawstat;
            drawstat::add(if first { drawstat::COPIES_HELD } else { drawstat::COPIES_HELD_AGAIN }, 1);
        }
        first
    }

    /// Diagnostics (the repeat check): whether the list holds `shadow`.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds_copy(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        self.deferred().copies_held.contains_key(&(std::sync::Arc::as_ptr(shadow) as usize))
    }

    /// Keeps `object` alive until the list is reset.
    pub(crate) fn keep(&self, object: &impl Interface) {
        let mut deferred = self.deferred();
        // Once per list: a pipeline and its root signature are named at
        // every change of pipeline, and one hold keeps them.
        if deferred.kept_ids.insert(object.as_raw() as usize)
            && let Ok(object) = object.cast::<windows::core::IUnknown>()
        {
            deferred.kept.push(object);
        }
    }

    /// Whether this is the list's first sight of `id` since its reset: the
    /// address of a thing alive that the list then holds as one
    /// ([`HostList::hold`]), among the objects' own ([`HostList::keep`]).
    pub(crate) fn first(&self, id: usize) -> bool {
        self.deferred().kept_ids.insert(id)
    }

    /// Keeps `thing` until the list is reset (after it has run, or without
    /// running).
    pub(crate) fn hold(&self, thing: Box<dyn std::any::Any + Send>) {
        self.deferred().held.push(thing);
    }

    /// The title's occlusion queries on the list (`crate::query`).
    pub(crate) fn queries(&self) -> &crate::query::OnList {
        &self.queries
    }

    /// The list's number since its last reset ([`HostList::id`]).
    pub(crate) fn id(&self) -> u64 {
        self.id.load(Ordering::Relaxed)
    }

    /// What `crate::barriers` keeps of the list's draws and barrier calls.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn barrier_marks(&self) -> std::sync::MutexGuard<'_, crate::barriers::Marks> {
        self.barrier_marks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether this is the first time since the reset that the list asks
    /// about `key` (a texture to bring up to date).
    pub(crate) fn first_use(&self, key: usize) -> bool {
        self.deferred().textures.insert(key)
    }

    /// Runs `work` when the list is submitted, in order with its copies.
    /// `work` may write title memory (refreshes after it copy again).
    pub(crate) fn defer(&self, work: impl Fn() + Send + 'static) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Run(Box::new(work)));
        deferred.refreshed.clear();
        self.refresh_epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// As [`HostList::defer`], for work that writes only host memory.
    pub(crate) fn defer_host(&self, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work)));
    }

    /// As [`HostList::defer_host`], recording the title-memory range
    /// `[src, src + len)` read by `work` so late-wait / relay waits for
    /// in-flight writes to that range.
    pub(crate) fn defer_host_read(&self, src: *const u8, len: usize, work: impl Fn() + Send + 'static) {
        self.deferred()
            .copies
            .push(Step::HostRead(src as usize, len, Box::new(work)));
    }

    /// Runs the list's submission-time steps; refreshes go into `batch`
    /// (the title's big buffers, a 174 MB one among them, are read by most
    /// lists of a submission, through many ranges).
    fn run_deferred(&self, batch: &mut Batch) {
        #[cfg(feature = "diagnostics")]
        use crate::copystat::{C, add};
        let _zone = larp_tracy::zone!("steps of a list");
        #[cfg(feature = "diagnostics")]
        crate::texlevels::submitted(std::ptr::from_ref(self) as usize, started());
        {
            let mut deferred = self.deferred();
            // Fills held for a close that did not come; with the check,
            // those done at the close against their sources now.
            deferred.at_close.run(false);
            #[cfg(feature = "diagnostics")]
            deferred.at_close.check();
            // Diagnostics: the constants read in the heap view, as a fill
            // done now would copy them.
            #[cfg(feature = "diagnostics")]
            deferred.heap_constants.take();
            // Diagnostics, with the fed heap's check: what the list reads in
            // the fed heap against what went up, before this submission's
            // copies are sent.
            #[cfg(feature = "diagnostics")]
            deferred.fed_reads.check();
        }
        // Diagnostics: the pass recorder's executions on the list get their
        // submission (`crate::passrec`).
        #[cfg(feature = "diagnostics")]
        crate::passrec::submitted(self);
        self.card_declared.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.card_closed.lock().unwrap_or_else(|e| e.into_inner()).clear();
        for step in &self.deferred().copies {
            // The profiler's zone of the step, by kind (fine zones).
            let _zone = if larp_tracy::fine() {
                use larp_tracy::location as at;
                larp_tracy::Zone::at(match step {
                    Step::Copy(..) => at!("step: title buffer copy"),
                    Step::Fill(..) => at!("step: fill of upload memory"),
                    Step::Refresh(..) => at!("step: refresh"),
                    Step::Exact(..) => at!("step: exact refresh"),
                    Step::RefreshShared(_) => at!("step: shared refreshes"),
                    Step::Run(_) => at!("step: work that may write title memory"),
                    Step::Host(_) | Step::HostRead(..) => at!("step: host work"),
                    Step::GpuWrite(..) => at!("step: shader writes declared"),
                })
            } else {
                larp_tracy::Zone::off()
            };
            // Timed only where it is counted (the CPU's copies, fills and
            // steps of ours): most steps are refreshes and shader-write
            // declarations, 14,000 a frame, and a clock read each was part
            // of a run's 2.3% of the submitting thread in the clock.
            let started = matches!(step, Step::Copy(..) | Step::Fill(..) | Step::Run(_) | Step::Host(_) | Step::HostRead(..))
                .then(std::time::Instant::now);
            let since = || started.map_or(0, |s| s.elapsed().as_micros() as u64);
            let copied = match step {
                &Step::Copy(dst, src, len, made) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Copies, 1);
                        add(C::CopyBytes, len as u64);
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = made;
                    // On the card, behind the flights ([`copy_late`]).
                    if let Some((source, dest, extra)) = PLANNED.with(|p| match p.borrow().get(&(step as *const Step as usize)) {
                        Some(Planned::Copy(a, b, _, _, extra)) => Some((a.clone(), b.clone(), extra.clone())),
                        _ => None,
                    }) {
                        self.copy_on_card(&source, &dest, dst, src, len, batch);
                        CARD_ORDER[0].fetch_add(1, Ordering::Relaxed);
                        CARD_ORDER[1].fetch_add(len as u64, Ordering::Relaxed);
                        // Other copies over the destination's bytes that the
                        // submission refreshes after the copy: the same.
                        for (other, a, b) in &extra {
                            self.copy_on_card(&source, other, *a, src + (a - dst), b - a, batch);
                            CARD_ORDER[8].fetch_add(1, Ordering::Relaxed);
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::safecopy::count_step(made, crate::safecopy::how::CARD, len);
                        continue;
                    }
                    batch.title_written();
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    let read = crate::safecopy::step();
                    copy_mapped(dst as *mut u8, src as *const u8, len, true);
                    #[cfg(feature = "diagnostics")]
                    crate::safecopy::count_step(made, read.how(), len);
                    drop(read);
                    // With the submission's one asking: the journal learns it.
                    crate::watch::wrote(dst, len);
                    len
                }
                &Step::Fill(dst, src, len, made) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Copies, 1);
                        add(C::CopyBytes, len as u64);
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = made;
                    // On the card, in the list's prelude ([`fill_late`]).
                    if let Some((shadow, chunk, at, from)) = PLANNED.with(|p| match p.borrow().get(&(step as *const Step as usize)) {
                        Some(Planned::Fill(shadow, chunk, at, from, ..)) => Some((shadow.clone(), chunk.clone(), *at, *from)),
                        _ => None,
                    }) {
                        // The title's bytes there first (the refresh leaves
                        // what the shaders are writing alone); they go up
                        // ahead of the lists.
                        batch.add(&shadow, src, len, Ask::sized(Who::Fill, len as u64));
                        self.card_fills.lock().unwrap_or_else(|e| e.into_inner()).push((chunk, at, shadow, from, len as u64));
                        FILL_LATE[0].fetch_add(1, Ordering::Relaxed);
                        FILL_LATE[4].fetch_add(len as u64, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        crate::safecopy::count_step(made, crate::safecopy::how::CARD, len);
                        continue;
                    }
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    // Its source in place where views the runtime mapped
                    // show it (`crate::safecopy::read`).
                    let read = crate::safecopy::step();
                    copy_mapped(dst as *mut u8, src as *const u8, len, false);
                    #[cfg(feature = "diagnostics")]
                    crate::safecopy::count_step(made, read.how(), len);
                    drop(read);
                    len
                }
                Step::Refresh(shadow, address, len, ask) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Refreshes, 1);
                        add(C::RefreshBytes, *len as u64);
                    }
                    // What other copies' shaders write there, from them on
                    // the card behind the flights ([`refresh_late`]): those
                    // bytes closed to this copy's refreshes first (the
                    // refresh leaves them as they are), until this flight
                    // lands.
                    PLANNED.with(|p| {
                        if let Some(Planned::Refresh(pieces)) = p.borrow().get(&(step as *const Step as usize)) {
                            for (source, a, b) in pieces {
                                if let (Some(from), Some(to)) = (source.offset_in(*a as u64), shadow.offset_in(*a as u64)) {
                                    {
                                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
                                        shadow.closing(*a, b - a);
                                    }
                                    self.card_closed.lock().unwrap_or_else(|e| e.into_inner()).push((
                                        shadow.clone(),
                                        *a,
                                        b - a,
                                        source.clone(),
                                    ));
                                    CARD_COPIES.with(|c| {
                                        c.borrow_mut().push(CardCopy {
                                            src: source.clone(),
                                            from,
                                            dst: shadow.clone(),
                                            to,
                                            len: (b - a) as u64,
                                        })
                                    });
                                    CARD_ORDER[4].fetch_add((b - a) as u64, Ordering::Relaxed);
                                }
                            }
                            CARD_ORDER[3].fetch_add(1, Ordering::Relaxed);
                            if !shadow.carded() {
                                CARD_ORDER[9].fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    });
                    batch.add(shadow, *address, *len, *ask);
                    continue;
                }
                Step::Exact(shadow, address, len, ask) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Refreshes, 1);
                        add(C::RefreshBytes, *len as u64);
                    }
                    batch.add_exact(shadow, *address, *len, *ask);
                    continue;
                }
                // Expanded at the submission's start ([`Deferred::expand_shared`]);
                // one that got here unexpanded is read in place, as refreshes
                // not planned for the card (a duplicate widens no span).
                Step::RefreshShared(asks) => {
                    for (shadow, address, len, ask) in asks.iter() {
                        #[cfg(feature = "diagnostics")]
                        {
                            add(C::Refreshes, 1);
                            add(C::RefreshBytes, *len as u64);
                        }
                        batch.add(shadow, *address, *len, *ask);
                    }
                    continue;
                }
                Step::Run(work) | Step::Host(work) | Step::HostRead(_, _, work) => {
                    if matches!(step, Step::Run(_)) {
                        batch.title_written();
                    }
                    let phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    work();
                    drop(phase);
                    // It wrote title memory, where is not known here: the
                    // submission's one asking ends, later refreshes ask anew.
                    if matches!(step, Step::Run(_)) {
                        crate::watch::ask_once_end();
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Runs, 1);
                        add(C::RunUs, since());
                    }
                    continue;
                }
                Step::GpuWrite(shadow, address, len) => {
                    // The shaders start from the title's data: this copy's
                    // pending refresh first. The other copies' wait for
                    // the next flush of all (flushing all of them at every
                    // range a dispatch writes made thousands of write-watch
                    // askings a frame).
                    if batch.has(shadow) {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RefreshOne);
                        batch.flush_one(shadow);
                    }
                    #[cfg(feature = "diagnostics")]
                    let snapshot = std::time::Instant::now();
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
                    shadow.writing(*address, *len);
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::GpuWrites, 1);
                        add(C::SnapshotUs, snapshot.elapsed().as_micros() as u64);
                    }
                    continue;
                }
            };
            PREPARING[0].fetch_add(since(), Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
    }
}

/// A submission's refreshes of host copies run on several threads, a copy
/// to a thread, when a flush holds four or more.
///
/// A submission brings some sixty copies up to date: for each, the pages
/// the title wrote are asked for and read through the kernel into the
/// copy. One after the other on the submitting thread that was the frame
/// line's "copies", 45-50 ms a frame, and the copies have nothing to do
/// with one another: each refresh writes its own copy and its own notes,
/// and reads title memory. So the copies of a flush are spread over the
/// threads kept for the snapshots (`crate::shadow::wide`). The write-watch
/// journal and the guards are behind their own locks, as they are for the
/// title's threads.
const WIDE_FROM: usize = 4;

/// Since the last frame-rate line: flushes spread
/// over threads, their wall time (us), their jobs (a copy each), the jobs'
/// summed time, the longest job of each flush summed, and the time the
/// submitting thread spent in jobs itself.
static WIDE_REFRESH: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// A submission's refreshes not done yet, merged per buffer copy into the
/// range that covers them: done before a step that writes title memory or
/// gives a range to shaders, and before the lists run.
///
/// Also the textures brought up to date in the submission so far: most
/// lists of a world submission sample the same textures, and a texture in
/// physical-page memory is hashed whole each time it is checked. Checked
/// once, it is checked again only after a step that writes title memory.
#[derive(Default)]
struct Batch {
    refreshes: Vec<Gathered>,
    /// Where each copy (by address) is in `refreshes`: the list that makes
    /// the heap's buffers ready adds some 4,100 copies, and searching them
    /// for every refresh of a submission was tens of millions of
    /// comparisons a frame.
    index: std::collections::HashMap<usize, usize>,
}

/// What a batch has gathered for one copy.
struct Gathered {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    /// The span that covers its plain refreshes (`Step::Refresh`; `from >
    /// to`: none).
    from: usize,
    to: usize,
    /// The ranges to bring up to date exactly (`Step::Exact`).
    exact: Vec<(usize, usize)>,
    /// With `LARP_ASK_WHY=1`: the plain refreshes (address, bytes, who
    /// asked) and the exact ones (`crate::askwhy`), in order.
    #[cfg(feature = "diagnostics")]
    members: Vec<(usize, usize, Ask)>,
    #[cfg(feature = "diagnostics")]
    exact_members: Vec<(usize, usize, Ask)>,
}

impl Batch {
    /// The copy's entry, made if it has none.
    fn entry(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> &mut Gathered {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let at = match self.index.get(&key) {
            Some(&at) => at,
            None => {
                self.index.insert(key, self.refreshes.len());
                self.refreshes.push(Gathered {
                    shadow: shadow.clone(),
                    from: usize::MAX,
                    to: 0,
                    exact: Vec::new(),
                    #[cfg(feature = "diagnostics")]
                    members: Vec::new(),
                    #[cfg(feature = "diagnostics")]
                    exact_members: Vec::new(),
                });
                self.refreshes.len() - 1
            }
        };
        &mut self.refreshes[at]
    }

    fn add(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize, ask: Ask) {
        let end = address + len;
        let r = self.entry(shadow);
        (r.from, r.to) = (r.from.min(address), r.to.max(end));
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            r.members.push((address, len, ask));
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = ask;
    }

    /// A range of `shadow`'s copy to bring up to date exactly
    /// (`Step::Exact`).
    fn add_exact(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize, ask: Ask) {
        let r = self.entry(shadow);
        r.exact.push((address, address + len));
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            r.exact_members.push((address, len, ask));
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = ask;
    }

    /// Whether a refresh of `shadow`'s copy is gathered.
    fn has(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        self.index.contains_key(&(std::sync::Arc::as_ptr(shadow) as usize))
    }

    /// Before shaders are given a range of `shadow`'s copy: its pending
    /// refresh is done, the others stay pending.
    fn flush_one(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) {
        let Some(at) = self.index.remove(&(std::sync::Arc::as_ptr(shadow) as usize)) else {
            return;
        };
        let gathered = self.refreshes.swap_remove(at);
        // The last entry took its place.
        if let Some(moved) = self.refreshes.get(at) {
            self.index.insert(std::sync::Arc::as_ptr(&moved.shadow) as usize, at);
        }
        Self::update(gathered);
    }

    /// Brings what was gathered for a copy up to date, timed.
    fn update(gathered: Gathered) {
        let Gathered { shadow, from, to, .. } = &gathered;
        // (Plain refreshes there were: `from` is their lowest address.)
        if from <= to {
            // Why it asks (`crate::askwhy`).
            #[cfg(feature = "diagnostics")]
            let why = !gathered.members.is_empty();
            #[cfg(feature = "diagnostics")]
            if why {
                crate::askwhy::begin();
            }
            let started = std::time::Instant::now();
            let copied = shadow.update(*from, to - from);
            let us = started.elapsed().as_micros() as u64;
            #[cfg(feature = "diagnostics")]
            if why {
                crate::askwhy::end(shadow, *from, *to, &gathered.members, crate::askwhy::Unit::Update);
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::range(*from, to - from, us, 0);
            PREPARING[0].fetch_add(us, Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
        if !gathered.exact.is_empty() {
            let started = std::time::Instant::now();
            let (ranges, copied, busy) = shadow.take_exact(&gathered.exact);
            let us = started.elapsed().as_micros() as u64;
            #[cfg(feature = "diagnostics")]
            crate::rootsize::taken_exact(ranges, copied as u64, busy as u64, us);
            #[cfg(not(feature = "diagnostics"))]
            let _ = (ranges, busy);
            #[cfg(feature = "diagnostics")]
            if !gathered.exact_members.is_empty() {
                let low = gathered.exact.iter().map(|r| r.0).min().unwrap_or(0);
                let high = gathered.exact.iter().map(|r| r.1).max().unwrap_or(0);
                crate::askwhy::end(shadow, low, high, &gathered.exact_members, crate::askwhy::Unit::Exact);
            }
            PREPARING[0].fetch_add(us, Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
    }

    /// Before a step that writes title memory: pending refreshes are done
    /// first.
    fn title_written(&mut self) {
        self.flush();
    }

    fn flush(&mut self) {
        let _zone = larp_tracy::zone!("flush: refreshes");
        self.index.clear();
        let _phase = crate::vmcalls::enter(if self.refreshes.len() >= WIDE_FROM {
            crate::vmcalls::Phase::RefreshWide
        } else {
            crate::vmcalls::Phase::RefreshSmall
        });
        // One write-watch asking for the copies that lie close together,
        // not one per copy.
        let ahead = self.refreshes.len() > 1;
        if ahead {
            let started = std::time::Instant::now();
            let ranges: Vec<(usize, usize)> = self
                .refreshes
                .iter()
                .filter(|r| r.from <= r.to && !r.shadow.unwatched())
                .map(|r| (r.from, r.to))
                .collect();
            crate::watch::ask_ahead(&ranges);
            PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        if self.refreshes.len() >= WIDE_FROM {
            // Each copy on its own, several at a time: a copy's refresh
            // writes that copy and reads title memory, nothing of another's.
            // The time counted is the time it took, not the threads' sum.
            let started = std::time::Instant::now();
            let before = PREPARING[0].load(Ordering::Relaxed);
            // Diagnostics ([`WIDE_REFRESH`]): each job's time, the longest,
            // and the submitting thread's own share.
            let me = std::thread::current().id();
            let times = std::sync::Arc::new([const { std::sync::atomic::AtomicU64::new(0) }; 3]);
            let n = self.refreshes.len() as u64;
            let jobs: Vec<Box<dyn FnOnce() + Send>> = self
                .refreshes
                .drain(..)
                .map(|gathered| {
                    let times = times.clone();
                    Box::new(move || {
                        let at = std::time::Instant::now();
                        Self::update(gathered);
                        let us = at.elapsed().as_micros() as u64;
                        times[0].fetch_add(us, Ordering::Relaxed);
                        times[1].fetch_max(us, Ordering::Relaxed);
                        if std::thread::current().id() == me {
                            times[2].fetch_add(us, Ordering::Relaxed);
                        }
                    }) as Box<dyn FnOnce() + Send>
                })
                .collect();
            crate::shadow::wide_run(jobs);
            let wall = started.elapsed().as_micros() as u64;
            for (i, v) in [1, wall, n, times[0].load(Ordering::Relaxed), times[1].load(Ordering::Relaxed), times[2].load(Ordering::Relaxed)]
                .into_iter()
                .enumerate()
            {
                WIDE_REFRESH[i].fetch_add(v, Ordering::Relaxed);
            }
            let summed = PREPARING[0].load(Ordering::Relaxed).saturating_sub(before);
            PREPARING[0].fetch_sub(summed.saturating_sub(started.elapsed().as_micros() as u64), Ordering::Relaxed);
        } else {
            for gathered in self.refreshes.drain(..) {
                Self::update(gathered);
            }
        }
        if ahead {
            crate::watch::ask_ahead_done();
        }
    }
}

/// Copies title memory at submission. The ranges were checked against their
/// resources when recorded, but the title may since have unmapped pages of
/// them (tiled memory, page mappings), which read as zeros here; a title
/// destination (`title_dst`) that is not all mapped is left alone.
///
/// The source is read through the kernel (`ReadProcessMemory`), which
/// reports an unmapped page instead of faulting. Asking `VirtualQuery` first
/// cost about 2 ms per copy in the title's big pools (it walks the page
/// tables to the region's end), which made copies run at 100-200 MB/s.
#[track_caller]
pub(crate) fn copy_mapped(dst: *mut u8, src: *const u8, len: usize, title_dst: bool) {
    let _zone = larp_tracy::zone_fine!("copy of title memory");
    // A title copy to or from a piece's address (`crate::pieces`) is made
    // on the card (`crate::list` `copy_owned`); here it is refused.
    if title_dst && (crate::pieces::holds(dst as u64, len as u64) || crate::pieces::holds(src as u64, len as u64)) {
        crate::pieces::refused(crate::pieces::Refused::TitleCopy, dst as u64, len as u64);
        return;
    }
    // Into a live piece's system copy: the piece does not see it (counted).
    #[cfg(feature = "diagnostics")]
    if title_dst {
        crate::pieces::ours(dst as usize, len, crate::pieces::Ours::TitleCopy);
    }
    // A source in a buffer the GPU owns (`crate::wcheap`): its bytes there
    // are not the GPU's; counted by reader.
    if crate::regions::touches_taken(src as usize, len) {
        crate::regions::stale_read(src as usize, len, std::panic::Location::caller());
    }
    if len == 0 {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(src as usize, len);
    #[cfg(feature = "diagnostics")]
    if title_dst {
        crate::regions::into(dst as usize, len);
    }
    // A title destination that is not all mapped is left alone. Asking
    // Windows first (`VirtualQuery`) walks the page tables to the end of
    // the destination's region: in the title's big blocks that is
    // milliseconds a copy, and it was a seventh of the submitting thread's
    // time in gameplay (one run: 71 of 500 looks). The kernel's copy below
    // says the same when it fails, so the question is only asked then.
    // The kernel writes the destination: it must not be guarded. Its
    // consumers are told when this is dropped, at the function's end,
    // whichever way below the bytes went in.
    let _written = title_dst.then(|| {
        // A title copy carried out in title memory: buffer objects of
        // `crate::bufobj`'s class there leave it.
        crate::bufobj::layer_writes(dst as usize, len);
        crate::watch::writing(dst as usize, len)
    });
    #[cfg(feature = "diagnostics")]
    let moved = std::time::Instant::now();
    // Into title memory: through the kernel (its protection is the
    // title's, or ours just given back; `crate::safecopy` reads in place
    // only into memory of ours).
    let whole = read_to(src, dst, len, !title_dst);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::MoveUs, moved.elapsed().as_micros() as u64);
    if whole {
        return;
    }
    // The copy failed: a source page is not there, or the destination is
    // not all mapped. Then the destination stays as it is (the kernel may
    // have written its first pages).
    if title_dst && !crate::texture::committed(dst, len) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::Fallbacks, 1);
    #[cfg(feature = "diagnostics")]
    let sparse = std::time::Instant::now();
    if !title_dst && len >= 64 << 10 {
        read_sparse(src, dst, len);
    } else {
        read_pieces(src, dst, len, !title_dst);
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::SparseUs, sparse.elapsed().as_micros() as u64);
}

/// After a failed bulk read into host memory, skip contiguous holes. Never
/// cache the query across copies: the title may remap the same address.
fn read_sparse(src: *const u8, dst: *mut u8, len: usize) {
    let _zone = larp_tracy::zone!("read around unmapped pages");
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualQuery,
    };
    let mut offset = 0;
    while offset < len {
        let at = src.wrapping_add(offset);
        let to = dst.wrapping_add(offset);
        let remaining = len - offset;
        // SAFETY: the query inspects an address and fills a local structure.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = unsafe { VirtualQuery(at.cast(), &mut info, size_of_val(&info)) };
        let n = (info.BaseAddress as usize).saturating_add(info.RegionSize)
            .saturating_sub(at as usize).min(remaining);
        if size != size_of_val(&info) || n == 0 {
            read_pieces(at, to, remaining, true);
            break;
        }
        // Diagnostics: a guard page in a copy's range (a thread's stack
        // beside title memory), said once per region.
        #[cfg(feature = "diagnostics")]
        if info.State == MEM_COMMIT && info.Protect & windows_sys::Win32::System::Memory::PAGE_GUARD != 0 {
            static SAID: Mutex<Vec<usize>> = Mutex::new(Vec::new());
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            if said.len() < 64 && !said.contains(&(info.AllocationBase as usize)) {
                said.push(info.AllocationBase as usize);
                tracing::debug!(
                    copy = format_args!("{:#x}+{:#x}", src as usize, len),
                    region = format_args!("{:#x}+{:#x}", info.BaseAddress as usize, info.RegionSize),
                    allocation = format_args!("{:#x}", info.AllocationBase as usize),
                    "title memory copies: a copy spans a guard page, read as zeros (said once per region, the first 64)"
                );
            }
        }
        // A guard page (a thread's stack beside title memory)
        // holds nothing of the title's GPU data: zeros, without touching it
        // (reading it takes the guard off, or overflows a stack). Two runs
        // found copies of title memory reaching ten guard pages at
        // the bottom of thread stacks (a window at 0, windows in the low
        // heaps), each read through the kernel.
        let guard = info.Protect & windows_sys::Win32::System::Memory::PAGE_GUARD != 0;
        if info.State != MEM_COMMIT || info.Protect == PAGE_NOACCESS || guard {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
            // SAFETY: this path is only used with a writable host destination.
            unsafe { to.write_bytes(0, n) };
        } else if !read(at, to, n) {
            // A mapping may change between query and read.
            read_pieces(at, to, n, true);
        }
        offset += n;
    }
}

fn read_pieces(src: *const u8, dst: *mut u8, len: usize, in_place: bool) {
    // Something is unmapped: page by page (64 KiB, then 4 KiB in a piece
    // that fails), zeros for what cannot be read.
    for_pieces(src as usize, len, 64 << 10, |at, n| {
        let to = dst.wrapping_add(at - src as usize);
        if !read_to(at as *const u8, to, n, in_place) {
            for_pieces(at, n, 4 << 10, |at, n| {
                let to = dst.wrapping_add(at - src as usize);
                if !read_to(at as *const u8, to, n, in_place) {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
                    // SAFETY: inside the destination, which is mapped.
                    unsafe { to.write_bytes(0, n) };
                }
            });
        }
    });
}

/// The flights in `line`, oldest first.
fn flights_of(line: &Line) -> Vec<&Flight> {
    line.line
        .iter()
        .filter_map(|l| match l {
            Late::Run(flight) => Some(flight),
            _ => None,
        })
        .collect()
}

/// Says `flights` (oldest first, the order they land in; each host queue
/// runs its own in that order): their numbers, then each one's lists in
/// the order they run, each with its
/// pipelines (the title's programs it binds, and of the layer's own passes
/// the host ray-tracing builds and position copies) and, for the
/// first `noted` flights in a diagnostics build, the commands it noted
/// (`LARP_D3D12_DRED`). `what` heads every line; `error` says them as
/// errors, else as warnings.
fn say_flights(flights: &[&Flight], what: &str, noted: usize, error: bool) {
    macro_rules! say {
        ($($t:tt)*) => {
            if error { tracing::error!($($t)*) } else { tracing::warn!($($t)*) }
        };
    }
    let numbers: Vec<u64> = flights.iter().map(|f| f.number).collect();
    say!("{what}: {} flights, oldest first (the order they land in): submissions {numbers:?}", flights.len());
    for (i, f) in flights.iter().enumerate() {
        #[cfg(not(feature = "diagnostics"))]
        let _ = (i, noted);
        for (k, &n) in f.order.iter().enumerate() {
            let Some(list) = f.lists.get(n).map(crate::list::Detached::host) else { continue };
            let pipelines = list.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone();
            #[cfg(feature = "diagnostics")]
            let notes = list.notes.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "diagnostics")]
            let count = format!("{} commands noted, ", notes.len());
            #[cfg(not(feature = "diagnostics"))]
            let count = "";
            say!(
                "{what}, submission {} ({} queue, fence {}), list {n} ({} of {} as they run): {count}pipelines {pipelines:?}",
                f.number,
                crate::queues::name(f.queue),
                f.fence,
                k + 1,
                f.order.len()
            );
            #[cfg(feature = "diagnostics")]
            if i < noted {
                for note in notes.iter().take(400) {
                    say!("{what}, submission {}, list {n} command: {}", f.number, note.0.chars().take(6000).collect::<String>());
                }
            }
        }
    }
}

/// Diagnostics: the flights the card has not finished, as the line holds
/// them now, each with its lists' pipelines and host queue, and the first
/// one's noted commands (each host queue runs its flights in order, so the
/// card stands in that one or in the first of the other queue's). Said
/// when a wait for the card does not end ([`wait_card`]).
#[cfg(feature = "diagnostics")]
fn unfinished_flights() {
    let line = line();
    let flights = flights_of(&line);
    if flights.is_empty() {
        tracing::warn!("unfinished: no flight in the line");
        return;
    }
    say_flights(&flights, "unfinished", 1, false);
}

/// Diagnostics: the rest of a wait for the card that already took long, in
/// 1 s slices; a removed host device ends the run here. With vkd3d-proton's
/// fault report or breadcrumbs on (`VKD3D_CONFIG=fault`, `breadcrumbs`) a
/// removed device's fences stay where they were (its `command.c`,
/// `d3d12_device_removed_unblocks_fences`), so the wait would never end.
#[cfg(feature = "diagnostics")]
fn wait_long(event: HANDLE, what: &str) {
    loop {
        // SAFETY: an event of ours.
        if unsafe { WaitForSingleObject(event, 1000) } != windows::Win32::Foundation::WAIT_TIMEOUT {
            return;
        }
        // SAFETY: a plain query.
        if let Some(host) = host()
            && unsafe { host.device.GetDeviceRemovedReason() }.is_err()
        {
            fail(format_args!("host GPU device removed while {what} waited for the card"));
        }
    }
}

/// Waits for `event`, which the card sets at a fence value. With the
/// debugging aids, a wait of more than 10 s is said (once per wait, and
/// again when it ends): a title that stops making frames with no other
/// line then shows whether the card is what it waits for (a shader that
/// does not end, a fence nothing signals) or not; a removed device found
/// after that ends the run ([`wait_long`]).
fn wait_card(event: HANDLE, what: &'static str) {
    let _noted = crate::stall::doing(crate::stall::Doing::CardWait, 0);
    #[cfg(feature = "diagnostics")]
    {
        let started = std::time::Instant::now();
        // SAFETY: an event of ours.
        if unsafe { WaitForSingleObject(event, 10_000) } != windows::Win32::Foundation::WAIT_TIMEOUT {
            return;
        }
        tracing::warn!(what, "card wait: not ended after 10 s");
        unfinished_flights();
        wait_long(event, what);
        tracing::warn!(what, ms = started.elapsed().as_millis() as u64, "card wait: ended after all");
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = what;
        // SAFETY: an event of ours.
        unsafe { WaitForSingleObject(event, INFINITE) };
    }
}

/// Reads title memory at `src` into `dst`; false if a page of it is not
/// readable.
#[track_caller]
pub(crate) fn read_into(src: *const u8, dst: &mut [u8]) -> bool {
    // In a buffer the GPU owns (`crate::wcheap`): counted by reader.
    if crate::regions::touches_taken(src as usize, dst.len()) {
        crate::regions::stale_read(src as usize, dst.len(), std::panic::Location::caller());
    }
    read_title(src, dst)
}

/// [`read_into`] with no count of reads inside buffers the GPU owns: for
/// the one reader that is meant to read them, the upload of a taken
/// buffer's bytes to its copy on the card (`crate::shadow`).
pub(crate) fn read_title(src: *const u8, dst: &mut [u8]) -> bool {
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(src as usize, dst.len());
    read(src, dst.as_mut_ptr(), dst.len())
}

/// Copies `len` bytes from `src` to `dst` unless a source page is not
/// readable.
fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    read_to(src, dst, len, true)
}

/// [`read`]; in place ([`crate::safecopy`]) only with `in_place` (the
/// destination is memory of ours) and where the source is known readable.
fn read_to(src: *const u8, dst: *mut u8, len: usize, in_place: bool) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // In place, with no call into the system (`crate::safecopy`), where
    // the source is known readable; else the kernel, as before.
    if in_place && crate::safecopy::read(src, dst, len) {
        return true;
    }
    if !in_place {
        crate::safecopy::not_in_place(0, len);
        crate::safecopy::step_read(crate::safecopy::how::TITLE_DST);
    }
    let mut done = 0;
    // SAFETY: the destination is mapped writable memory of `len` bytes; the
    // kernel checks the source.
    // (timed with `crate::vmcalls` in diagnostics builds)
    crate::vmcalls::timed(
        || unsafe { ReadProcessMemory(GetCurrentProcess(), src.cast(), dst.cast(), len, &mut done) },
        |_| crate::vmcalls::Vm::Read,
    ) != 0
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// The kernel's write into a process's memory, `(process, address,
    /// bytes, length, written out)`: an NTSTATUS, negative when a page of
    /// the range is not there or not writable. It changes no protection.
    fn NtWriteVirtualMemory(
        process: *mut std::ffi::c_void,
        base: *mut std::ffi::c_void,
        buffer: *const std::ffi::c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
}

/// Whether we run under Wine (ntdll exports `wine_get_version`).
pub(crate) fn on_wine() -> bool {
    static WINE: OnceLock<bool> = OnceLock::new();
    *WINE.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    })
}

/// Copies host memory into title memory after a submission (what shaders
/// wrote), leaving pages that are not mapped alone.
pub(crate) fn write_mapped(dst: *mut u8, src: *const u8, len: usize) {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // Under Wine, writes into our own process (`NtWriteVirtualMemory`,
    // `WriteProcessMemory`) are wineserver requests, thousands a second
    // in gameplay behind one busy server thread; a read of our own process
    // is copied in place, and checks that its destination is writable
    // first. So there the write is a read from the host copy into the
    // title page.
    let wine = on_wine();
    let write = |at: usize, n: usize| {
        let from = src.wrapping_add(at - dst as usize);
        let mut done = 0;
        if wine {
            // SAFETY: the source is our mapped host copy; Wine checks the
            // destination before it copies.
            return unsafe {
                ReadProcessMemory(GetCurrentProcess(), from.cast(), at as _, n, &mut done) != 0
            };
        }
        // Elsewhere with the kernel's own call (`NtWriteVirtualMemory`) and
        // not `WriteProcessMemory`, which first asks what the pages are (as
        // `VirtualQuery` does: about 2 ms a call in the title's big pools,
        // see [`copy_mapped`]): putting back what shaders wrote cost
        // 1.2-1.9 s a frame for 430-800 pieces, 2 ms each whatever their
        // size.
        // SAFETY: the source is our mapped host copy; the kernel checks the
        // destination and writes nothing it cannot (the caller opened its
        // guards: `crate::watch::writing`).
        unsafe { NtWriteVirtualMemory(GetCurrentProcess(), at as _, from.cast(), n, &mut done) >= 0 }
    };
    // (timed with `crate::vmcalls` in diagnostics builds)
    let write = |at: usize, n: usize| crate::vmcalls::timed(|| write(at, n), |_| crate::vmcalls::Vm::Write);
    if len == 0 || write(dst as usize, len) {
        return;
    }
    for_pieces(dst as usize, len, 64 << 10, |at, n| {
        if !write(at, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                if !write(at, n) {
                    crate::shadow::race(7, || format!("our write into title memory at {at:#x}+{n:#x} failed"));
                }
            });
        }
    });
}

/// Calls `f` with the pieces of `[start, start + len)` cut at multiples of
/// `step`.
fn for_pieces(start: usize, len: usize, step: usize, mut f: impl FnMut(usize, usize)) {
    let end = start + len;
    let mut at = start;
    while at < end {
        let next = ((at / step + 1) * step).min(end);
        f(at, next - at);
        at = next;
    }
}

impl Host {
    /// The graphics queue's timestamp frequency, ticks a second (the
    /// performance overlay's timing of its pass).
    pub(crate) fn graphics_timestamp_frequency(&self) -> Option<u64> {
        // SAFETY: a plain query.
        unsafe { self.queues[crate::queues::GRAPHICS].GetTimestampFrequency() }.ok()
    }

    /// A buffer of `size` bytes the card writes and we read (a read back),
    /// in the state copies into it need, counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn read_back_buffer(&self, pool: Pool, size: u64) -> Option<ID3D12Resource> {
        // A piece of a heap of ours (`crate::heaps`): a copy fills what is
        // read from it.
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::ReadBack,
            pool,
            size,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        ) {
            note_buffer("read-back", &buffer, size);
            return Some(buffer);
        }
        crate::made::at("read-back buffer", size);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a read-back buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        match made {
            Ok(()) => buffer.inspect(|b| {
                crate::hostmem::committed(pool, &heap, b);
                note_buffer("read-back", b, size);
            }),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no read-back buffer");
                None
            }
        }
    }

    /// A buffer in the upload heap, mapped for writing, counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn upload_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        MADE[0].fetch_add(1, Ordering::Relaxed);
        MADE[1].fetch_add(size, Ordering::Relaxed);
        // A piece of a heap of ours (`crate::heaps`): the CPU fills what it
        // sends, so what the piece held before does not matter.
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::Upload,
            pool,
            size,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_RESOURCE_FLAG_NONE,
        ) {
            let mut data = std::ptr::null_mut();
            // SAFETY: a live upload buffer, mapped whole.
            if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_ok() {
                note_buffer("upload", &buffer, size);
                return Some((buffer, data.cast()));
            }
        }
        crate::made::at("upload buffer", size);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of an upload buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    note_buffer("upload", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no upload buffer");
                None
            }
        }
    }
}

/// The swap chain formats a presented texture can be copied into: its own
/// family's.
fn swap_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

const BUFFERS: u32 = 2;

/// Swap-chain buffer count: Streamline's DLSS-G proxy needs triple buffering
/// (matching NVIDIA Streamline_Sample) so presents sent ahead do not stall
/// behind interpolated frames.
pub(crate) const fn swap_chain_buffer_count(streamline_active: bool) -> u32 {
    if streamline_active { 3 } else { BUFFERS }
}

/// Whether the swap chain was made to present without waiting for the
/// screen's refresh and with tearing allowed (the system says it can:
/// `DXGI_FEATURE_PRESENT_ALLOW_TEARING`). A present that names it goes to the
/// screen when it is made, which a screen of variable refresh follows
/// (G-SYNC, FreeSync); one that does not is held to the fixed refresh, in a
/// window as on the whole screen. Set where the swap chain is made.
static TEARING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The swap chain's flags, at its making and at every resize (which must
/// name them again).
fn swap_chain_flags() -> DXGI_SWAP_CHAIN_FLAG {
    if TEARING.load(Ordering::Relaxed) { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) }
}

/// Whether presents may tear ([`TEARING`]).
pub(crate) fn tearing() -> bool {
    TEARING.load(Ordering::Relaxed)
}

/// What a present's result means for the presents after it
/// ([`classify_present`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentOutcome {
    /// Shown (S_OK, or another success code).
    Shown,
    /// `DXGI_STATUS_OCCLUDED`: the window is hidden (minimised, covered,
    /// the screen locked); nothing was shown. Presents after it only test
    /// until one would show again ([`PresentGate::Test`]).
    Occluded,
    /// The window the swap chain shows in is gone (`IsWindow`): nothing can
    /// be shown again; presents stop and the title is ended
    /// ([`on_window_gone`]).
    WindowGone,
    /// The device was removed, hung, reset, or its driver failed
    /// (`DXGI_ERROR_DEVICE_REMOVED`, `_HUNG`, `_RESET`,
    /// `_DRIVER_INTERNAL_ERROR`): presents stop; the next wait for the card
    /// ends the run with the removal's report.
    DeviceLost,
    /// Any other failure: said once, and presents go on.
    Failed,
}

/// The outcome of a present that returned `hr` while the window was (or
/// was not) still there. A lost device names it whatever else holds (as
/// `larp_core::telemetry::classify_stall` orders a hang first), then a gone
/// window, then the result itself.
pub(crate) fn classify_present(hr: u32, window_alive: bool) -> PresentOutcome {
    use larp_core::telemetry::{
        DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR,
        DXGI_STATUS_OCCLUDED,
    };
    match hr {
        DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_HUNG | DXGI_ERROR_DEVICE_RESET | DXGI_ERROR_DRIVER_INTERNAL_ERROR => {
            PresentOutcome::DeviceLost
        }
        _ if !window_alive => PresentOutcome::WindowGone,
        DXGI_STATUS_OCCLUDED => PresentOutcome::Occluded,
        h if (h as i32) >= 0 => PresentOutcome::Shown,
        _ => PresentOutcome::Failed,
    }
}

/// How the next present is made ([`gate_for`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentGate {
    /// A real present.
    Present,
    /// `DXGI_PRESENT_TEST`: asks whether a present would show, shows
    /// nothing (while occluded: no frames pushed at a hidden window).
    Test,
    /// None at all (the window is gone or the device lost).
    Skip,
}

/// The state presents are in: the last outcome that changes how they are
/// made (0 shown, 1 occluded, 2 window gone, 3 device lost).
static PRESENT_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

const STATE_SHOWN: u8 = 0;
const STATE_OCCLUDED: u8 = 1;
const STATE_WINDOW_GONE: u8 = 2;
const STATE_DEVICE_LOST: u8 = 3;

/// The gate for presents in state `state`.
pub(crate) const fn gate_for(state: u8) -> PresentGate {
    match state {
        STATE_SHOWN => PresentGate::Present,
        STATE_OCCLUDED => PresentGate::Test,
        _ => PresentGate::Skip,
    }
}

/// The state after `outcome` in state `state`: a gone window and a lost
/// device are final; occlusion lasts until a (test) present shows again;
/// any other failure leaves the state as it was.
pub(crate) const fn next_state(state: u8, outcome: PresentOutcome) -> u8 {
    if state >= STATE_WINDOW_GONE {
        return state;
    }
    match outcome {
        PresentOutcome::Shown => STATE_SHOWN,
        PresentOutcome::Occluded => STATE_OCCLUDED,
        PresentOutcome::WindowGone => STATE_WINDOW_GONE,
        PresentOutcome::DeviceLost => STATE_DEVICE_LOST,
        PresentOutcome::Failed => state,
    }
}

/// What ends the title when its window is gone (`larp-hle`'s life cycle).
static ON_WINDOW_GONE: OnceLock<fn()> = OnceLock::new();

/// Sets what runs, once, when a present finds the window it shows in gone.
pub fn on_window_gone(f: fn()) {
    let _ = ON_WINDOW_GONE.set(f);
}

/// Whether `hwnd` is the window the swap chain shows the picture in.
pub fn is_shown_window(hwnd: *mut std::ffi::c_void) -> bool {
    !hwnd.is_null() && hwnd as usize == SHOWN_IN.load(Ordering::Acquire)
}

/// Moves `state` to [`next_state`] of `outcome` with a `compare_exchange`
/// loop: `(before, after)` for the one caller whose exchange made the
/// change, `None` for every other (no change, or another thread made it).
/// A final state (gone, lost) is never left, so its side effects run once.
pub(crate) fn advance_state(state: &std::sync::atomic::AtomicU8, outcome: PresentOutcome) -> Option<(u8, u8)> {
    let mut before = state.load(Ordering::Acquire);
    loop {
        let after = next_state(before, outcome);
        if after == before {
            return None;
        }
        match state.compare_exchange_weak(before, after, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Some((before, after)),
            Err(now) => before = now,
        }
    }
}

/// The gate in `state` once the window is known to be (or not to be) still
/// there: a gone window moves the state to [`STATE_WINDOW_GONE`] first
/// (`gone` runs for the one caller that made that change) and skips.
pub(crate) fn gate_checked(state: &std::sync::atomic::AtomicU8, window_alive: bool, gone: impl FnOnce(u8)) -> PresentGate {
    if !window_alive {
        if let Some((before, _)) = advance_state(state, PresentOutcome::WindowGone) {
            gone(before);
        }
    }
    gate_for(state.load(Ordering::Acquire))
}

/// Whether the window the swap chain shows in is still there (true before
/// there is one).
fn shown_window_alive() -> bool {
    let hwnd = HWND(SHOWN_IN.load(Ordering::Acquire) as *mut _);
    // SAFETY: a plain query; any handle value is allowed.
    hwnd.0.is_null() || unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

/// The gate for the next present, asked before any of its GPU work: the
/// window is checked first (`IsWindow`), and a gone one ends presents and
/// the title, once ([`gate_checked`]).
pub(crate) fn present_gate() -> PresentGate {
    let alive = shown_window_alive();
    gate_checked(&PRESENT_STATE, alive, |before| {
        crate::livetelemetry::note_present(0, false);
        state_changed(before, STATE_WINDOW_GONE, windows::core::HRESULT(0));
    })
}

/// How long an occluded present's test waits before the title may go on,
/// in state `state` after the test: a title that does not pace itself must
/// not spin on a hidden window.
pub(crate) const OCCLUDED_BACKOFF: std::time::Duration = std::time::Duration::from_millis(25);

/// The wait after an occluded test that left the state `state`.
pub(crate) const fn occluded_backoff(state: u8) -> Option<std::time::Duration> {
    if state == STATE_OCCLUDED { Some(OCCLUDED_BACKOFF) } else { None }
}

/// While occluded: `swap_chain` is asked whether a present would show
/// (`DXGI_PRESENT_TEST`, nothing shown, no GPU work recorded for it); still
/// occluded, the caller sleeps [`OCCLUDED_BACKOFF`] (a coarse sleep).
pub(crate) fn probe_occluded(swap_chain: &IDXGISwapChain3) {
    // SAFETY: the caller's swap chain; a test present touches no buffer.
    presented(unsafe { swap_chain.Present(0, DXGI_PRESENT_TEST) });
    if let Some(wait) = occluded_backoff(PRESENT_STATE.load(Ordering::Acquire)) {
        std::thread::sleep(wait);
    }
}

/// Converts a [`crate::dxgi::PresentPlan`] into DXGI present flags, enforcing
/// that `DXGI_PRESENT_ALLOW_TEARING` is never set when `interval > 0`.
fn plan_present_flags(plan: crate::dxgi::PresentPlan) -> DXGI_PRESENT {
    if plan.interval == 0 && plan.allow_tearing {
        DXGI_PRESENT_ALLOW_TEARING
    } else {
        DXGI_PRESENT(0)
    }
}

/// Presents `swap_chain`'s current buffer using the [`crate::dxgi::present_plan`]
/// for `LARP_VSYNC`, as the gate allows ([`present_gate`], the window checked
/// first): a real present, a test while the window is occluded
/// ([`probe_occluded`]), or none once the window is gone or the device lost.
/// True if a real present was made.
pub(crate) fn present_now(swap_chain: &IDXGISwapChain3) -> bool {
    match present_gate() {
        PresentGate::Skip => false,
        PresentGate::Test => {
            probe_occluded(swap_chain);
            false
        }
        PresentGate::Present => {
            let vsync = crate::dxgi::vsync_mode();
            let generator = crate::dxgi::active_generator();
            if matches!(vsync, crate::dxgi::VsyncMode::On | crate::dxgi::VsyncMode::Half)
                && generator == crate::dxgi::GeneratorKind::Dlss
            {
                static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !WARNED.swap(true, Ordering::Relaxed) {
                    tracing::info!(
                        vsync = ?vsync,
                        "display: LARP_VSYNC deferred to Streamline while DLSS frame generation is active"
                    );
                }
            }
            let plan = crate::dxgi::present_plan(vsync, TEARING.load(Ordering::Relaxed), generator);
            debug_assert!(!(plan.interval > 0 && plan.allow_tearing));
            // SAFETY: the caller's swap chain, whose current buffer a list on
            // the queue writes.
            presented(unsafe { swap_chain.Present(plan.interval, plan_present_flags(plan)) });
            true
        }
    }
}

struct Presenter {
    swap_chain: IDXGISwapChain3,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    copy: HostList,
    /// With presents sent ahead ([`late`]): a list for each
    /// present in the air, and the submission it last flew as (it is used
    /// again once that one has finished).
    ahead: Vec<(HostList, u64)>,
    hwnd: HWND,
    meter: Meter,
}

/// The profiler's plots (`larp_tracy`), at each present: the frame's
/// time and its share of counters, some of which the lines below take
/// every second (`Second`) or every five (`Lines`, diagnostics builds).
/// Each is read at every present and the difference plotted; a counter
/// taken by a line counts from 0 again.
struct Plots {
    at: Option<std::time::Instant>,
    last: [u64; PLOTTED],
}

/// [`Plots::read`]'s figures, and those of them the one-second lines take.
const PLOTTED: usize = 17;
const TAKEN_EACH_SECOND: [usize; 7] = [2, 4, 5, 6, 7, 8, 9];
#[cfg(feature = "diagnostics")]
const TAKEN_BY_LINES: [usize; 7] = [10, 11, 12, 13, 14, 15, 16];

impl Plots {
    fn new() -> Plots {
        Plots { at: None, last: Plots::read() }
    }

    fn read() -> [u64; PLOTTED] {
        let mut v = [0; PLOTTED];
        if !larp_tracy::ON {
            return v;
        }
        v[0] = crate::draw::drawn();
        v[1] = crate::draw::dispatched();
        v[2] = crate::draw::dropped_now();
        v[3] = started();
        v[4] = SUBMISSION_US[0].load(Ordering::Relaxed);
        v[5] = SUBMISSION_US[1].load(Ordering::Relaxed);
        for i in 0..2 {
            v[6 + i] = PREPARING[i].load(Ordering::Relaxed);
        }
        v[8] = COPY_BACK[0].load(Ordering::Relaxed);
        v[9] = COPY_BACK[1].load(Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, count};
            for (i, c) in [C::Copies, C::CopyBytes, C::Refreshes, C::RefreshBytes, C::RecordCalls, C::RecordNs, C::WatchUs]
                .into_iter()
                .enumerate()
            {
                v[10 + i] = count(c);
            }
        }
        v
    }

    /// A frame was presented: its plots.
    fn frame(&mut self) {
        if !larp_tracy::ON {
            return;
        }
        let now = Plots::read();
        let d: [f64; PLOTTED] = std::array::from_fn(|i| now[i].saturating_sub(self.last[i]) as f64);
        self.last = now;
        let at = std::time::Instant::now();
        if let Some(before) = self.at.replace(at) {
            larp_tracy::plot!("frame ms", (at - before).as_secs_f64() * 1e3);
        }
        larp_tracy::plot!("draws", d[0]);
        larp_tracy::plot!("dispatches", d[1]);
        larp_tracy::plot!("draws dropped", d[2]);
        larp_tracy::plot!("pipelines being made", crate::pipeline::making() as f64);
        larp_tracy::plot!("submissions", d[3]);
        larp_tracy::plot!("submissions: preparing ms", d[4] / 1e3);
        larp_tracy::plot!("submissions: waiting for the card ms", d[5] / 1e3);
        larp_tracy::plot!("copies ms", d[6] / 1e3);
        larp_tracy::plot!("copies MB", d[7] / 1e6);
        larp_tracy::plot!("copying back ms", d[8] / 1e3);
        larp_tracy::plot!("copying back MB", d[9] / 1e6);
        #[cfg(feature = "diagnostics")]
        {
            larp_tracy::plot!("title copies", d[10]);
            larp_tracy::plot!("title copies MB", d[11] / 1e6);
            larp_tracy::plot!("refreshes", d[12]);
            larp_tracy::plot!("refreshes MB", d[13] / 1e6);
            larp_tracy::plot!("list calls", d[14]);
            larp_tracy::plot!("list calls ms", d[15] / 1e6);
            larp_tracy::plot!("write-watch askings ms", d[16] / 1e3);
        }
    }

    /// The counters `which` were taken (set to 0) by a line.
    fn taken(&mut self, which: &[usize]) {
        for &i in which {
            self.last[i] = 0;
        }
    }
}

/// The frame line's heavy work, per frame of the `frames` it covers: the
/// textures drains read and detiled for submissions (`drain`: uploads,
/// bytes, wall microseconds, `crate::texevents::drain_work`), and the draws
/// and dispatches that waited for their pipeline on the title's threads
/// (`stood`: waits, microseconds, pipelines made there, and those dropped
/// with their pipeline not made, waited for or not,
/// `crate::pipeline::title_stood`). The two kinds of frames that held a
/// world's first minute in one run: a submission preparing for up to 2 s,
/// and the title's threads standing seconds between submissions.
fn heavy_work(frames: f64, drain: [u64; 3], stood: [u64; 4]) -> String {
    let frames = frames.max(1.0);
    let per = |n: u64| n as f64 / frames;
    format!(
        "heavy work per frame: textures detiled for submissions {:.1} ({:.1} MB, {:.1} ms), draws and dispatches \
         waiting for their pipeline {:.1} ({:.1} ms, {:.1} made on title threads), dropped with it not made {:.1}",
        per(drain[0]),
        per(drain[1]) / 1e6,
        per(drain[2]) / 1e3,
        per(stood[0]),
        per(stood[1]) / 1e3,
        per(stood[2]),
        per(stood[3]),
    )
}

/// The frame rate, shown in the window's caption every second and logged
/// every few seconds.
struct Meter {
    since: std::time::Instant,
    frames: u32,
    submit_phase_frames: u64,
    release_waited_5s: [u64; 5],
    #[cfg(feature = "diagnostics")]
    copy_stats_frames: u64,
    drawn: u64,
    logged: std::time::Instant,
    /// When the frame before was presented, and the times between
    /// presents since the last logged line, in microseconds
    /// ([`Meter::intervals_line`]).
    presented: Option<std::time::Instant>,
    intervals: Vec<u32>,
    /// The caption the window had, once read.
    caption: Option<Vec<u16>>,
    plots: Plots,
    /// The live telemetry's producer (`crate::livetelemetry`): each present
    /// pushes a sample, lock-free; `None` with telemetry off.
    live: Option<crate::livetelemetry::Producer>,
}

impl Meter {
    fn new() -> Self {
        if crate::frametime::enabled() {
            // Discard pre-swap-chain loading submissions so the first 5 s window
            // divides only post-swap-chain submission time by post-swap-chain frames.
            let _ = crate::submitphase::swap_snapshot();
        }
        let now = std::time::Instant::now();
        Meter {
            live: crate::livetelemetry::Producer::take(),
            since: now,
            frames: 0,
            submit_phase_frames: 0,
            release_waited_5s: [0; 5],
            #[cfg(feature = "diagnostics")]
            copy_stats_frames: 0,
            drawn: crate::draw::drawn(),
            logged: now,
            presented: None,
            intervals: Vec::new(),
            caption: None,
            plots: Plots::new(),
        }
    }

    /// The line of the times between the title's presents since the last
    /// such line, each taken where the present call returned: how even
    /// the frames reach the screen, which the frame line's average does
    /// not say. The title moves its world by the time its frame before took,
    /// so what shows as uneven motion is the change from
    /// one time to the next.
    fn intervals_line(&mut self) {
        let mut times = std::mem::take(&mut self.intervals);
        if times.len() >= 2 {
            let mut steps: Vec<u32> = times.windows(2).map(|w| w[0].abs_diff(w[1])).collect();
            times.sort_unstable();
            steps.sort_unstable();
            let at = |sorted: &[u32], share: f64| {
                f64::from(sorted[((sorted.len() - 1) as f64 * share).round() as usize]) / 1e3
            };
            tracing::info!(
                "times between presents over {} frames: shortest {:.1} ms, median {:.1}, 95th percentile {:.1}, 99th \
                 {:.1}, longest {:.1}; change from one to the next: median {:.1} ms, 95th percentile {:.1}, largest {:.1}",
                times.len(),
                at(&times, 0.0),
                at(&times, 0.5),
                at(&times, 0.95),
                at(&times, 0.99),
                at(&times, 1.0),
                at(&steps, 0.5),
                at(&steps, 0.95),
                at(&steps, 1.0),
            );
        }
        times.clear();
        self.intervals = times;
    }

    /// Counts a presented frame.
    fn frame(&mut self, hwnd: HWND) {
        let now = std::time::Instant::now();
        let before = self.presented.replace(now);
        if let Some(before) = before {
            let frame_us = (now - before).as_micros().min(u128::from(u32::MAX)) as u32;
            self.intervals.push(frame_us);
            let target_us = crate::frame::interval_us().min(u64::from(u32::MAX)) as u32;
            crate::pipeline::note_frame_pacing(frame_us, target_us);
        }
        // The frame's sample into the telemetry ring: no lock, no allocation.
        if let Some(live) = self.live.as_mut() {
            live.push(now, before.map(|b| now - b));
        }
        #[cfg(feature = "diagnostics")]
        tracing::trace!(target: "larp_gpu::frame", token = crate::frame::current(), "present: counted");
        #[cfg(feature = "diagnostics")]
        crate::copystat::presented();
        self.frames += 1;
        self.submit_phase_frames += 1;
        #[cfg(feature = "diagnostics")]
        {
            self.copy_stats_frames += 1;
        }
        self.plots.frame();
        crate::frametime::frame_presented();
        crate::overlay::perf::frame();
        crate::overlay::hud::frame();
        crate::cardzones::frame();
        let elapsed = self.since.elapsed();
        if elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        let drawn = crate::draw::drawn();
        let frames = f64::from(self.frames);
        let fps = frames / elapsed.as_secs_f64();
        let ms = elapsed.as_secs_f64() * 1000.0 / frames;
        let draws = (drawn - self.drawn) as f64 / frames;
        crate::pipeline::note_world_draws(draws as u64);
        (self.since, self.frames, self.drawn) = (std::time::Instant::now(), 0, drawn);
        // Of a frame, ms preparing submissions and ms waiting for the GPU.
        let [cpu, gpu] = [0, 1].map(|i| {
            SUBMISSION_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames
        });
        let [copy_ms, copy_mb] = [0, 1].map(|i| {
            let scale = if i % 2 == 0 { 1e3 } else { 1e6 };
            PREPARING[i].swap(0, Ordering::Relaxed) as f64 / scale / frames
        });
        let [back_ms, back_mb] = [0, 1].map(|i| {
            COPY_BACK[i].swap(0, Ordering::Relaxed) as f64 / [1e3, 1e6][i] / frames
        });
        let dropped = crate::draw::take_dropped() as f64 / frames;
        let heavy = heavy_work(frames, crate::texevents::drain_work(), crate::pipeline::title_stood());
        self.plots.taken(&TAKEN_EACH_SECOND);
        let indirect = crate::list::take_indirect() as f64 / frames;
        let mesh_largest = MESH_GROUPS[0].swap(0, Ordering::Relaxed);
        let mesh_groups = MESH_GROUPS[1].swap(0, Ordering::Relaxed) as f64 / frames;
        let [spent, full] = [0, 1].map(|i| BUDGET_SPENT[i].swap(0, Ordering::Relaxed));
        tracing::debug!(
            "indirect mesh dispatches: the largest group count asked for {mesh_largest} (run: at most 65535), {mesh_groups:.0} groups asked per frame \
             by records clamped for their own draw (alone or replayed); the most of a list's indirect budget one run spent {:.2}%, \
             {full} runs spent all of it (their later records ran empty)",
            spent as f64 * 100.0 / f64::from(1u32 << 27),
        );
        {
            let n = CLAMP_NOTES.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
            tracing::debug!(
                "indirect records the clamp bounded per frame: for their own execution {:.1}, the counts of {:.2} of them \
                 changed (bounds or budget)",
                n[1],
                n[0],
            );
        }
        {
            let m = |i: usize| crate::shadow::MAPPED[i].load(Ordering::Relaxed);
            let c = |i: usize| SCRATCH_ON_CARD[i].load(Ordering::Relaxed);
            tracing::debug!(
                "buffers in the card's memory that the CPU maps (GPU upload heaps), since the start: windows outside buffers \
                 {} MB alive ({} made, {} left in the PC's memory for room), {} declarations of \
                 shader writes to them (the CPU reads those over the bus); list scratch {} chunks {} MB",
                m(0) >> 20,
                m(1),
                m(2),
                m(3),
                c(0),
                c(1) >> 20
            );
            let r = crate::shadow::MAPPED_READ.each_ref().map(|r| r.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames);
            tracing::debug!(
                "  read by the CPU from copies mapped in the card's memory (write-combined, over the bus; each megabyte \
                 costs some tens of milliseconds), MB per frame: snapshots of declared ranges {:.3}, the compare after \
                 the card {:.3}, the landing's merges {:.3}, diagnostics {:.3}",
                r[0],
                r[1],
                r[3],
                r[4],
            );
        }
        {
            let r = crate::shadow::RACE.each_ref().map(|r| r.swap(0, Ordering::Relaxed));
            tracing::debug!(
                "  shader-written bytes at risk since the last line (each kind warned the first 8 times): declared ranges \
                 released while a flight in the air still declared them {} (diagnostics builds), released twice by one \
                 landing {}, snapshots given back with parts not yet taken {}, compares or merges that \
                 found no snapshot {}, merges left with title memory not there {}; snapshot parts taken {}; \
                 4 KiB pieces of our writes into title memory that failed {}",
                r[0],
                r[1],
                r[2],
                r[4],
                r[5],
                r[6],
                r[7],
            );
        }
        let release_waited_1s = late_line(frames);
        if crate::frametime::enabled() {
            let rw = release_waited_1s.unwrap_or_else(crate::queue::release_waited);
            for (acc, v) in self.release_waited_5s.iter_mut().zip(rw) {
                *acc = acc.saturating_add(v);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::queues::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::safecopy::steps_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::fillclose::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::constcheck::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::passrec::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::descriptor::stage::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::list::dispatch_x_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::skinstat::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::nullviews::line(frames);
        let busy = card_clock_line(frames, ms);
        crate::overlay::perf::second(busy, copy_mb);
        crate::frametime::update_overlay_1s();
        crate::overlay::hud::second(cpu, gpu, busy, ms, draws, dropped);
        crate::hostmem::second();
        crate::heapfeed::line(frames);
        copy_line(frames);
        presents_ahead_line();
        crate::shadow::back_line(frames);
        {
            let [passes, pieces, compares] = [0, 1, 2].map(|i| CARD_PASSES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if passes + compares > 0.0 {
                tracing::debug!(
                    "our passes over copies in the card's memory per frame: {passes:.0} hash passes over {pieces:.0} pieces after \
                     ranges were sent up, {compares:.0} compare passes"
                );
            }
        }
        {
            #[cfg(feature = "diagnostics")]
            crate::texture::unfed_line(frames);
            let [changes, waiting, under_way] = [0, 1, 2].map(|i| {
                crate::watch::REMAPS[i].swap(0, Ordering::Relaxed) as f64 / [1.0, 1e3, 1e3][i] / frames
            });
            if changes > 0.0 {
                let [maps, mapped, unmaps, unmapped, cuts, again, faults, late, section, place, singly, joined] =
                    crate::watch::VIEW_CALLS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::debug!(
                    "changes of title memory's mapping per frame: {changes:.0}, {waiting:.1} ms of them waiting for reads in place, \
                     {under_way:.1} ms under way (each holds the bytes it changes); views mapped {maps:.1} showing {mapped:.1} \
                     pages, taken away {unmaps:.1} showing {unmapped:.1} pages, of them {cuts:.1} for a part only ({again:.1} \
                     pages mapped again) and {joined:.1} to be mapped again as part of a longer view; views that \
                     ended short of the pages asked for: {section:.1} at a page of another section, {place:.1} at a page not at the next place of the section, {singly:.1} pages \
                     mapped one by one over placeholders that would not join; title threads' faults in such a gap: \
                     {faults:.2} waited out, {late:.2} that found the address mapped again; views alive now {}",
                    crate::watch::VIEWS_ALIVE.load(Ordering::Relaxed)
                );
            }
            // The layer's allocator makes no such changes: its own line.
            crate::pager::line(frames);
            crate::mips::line(frames);
            crate::slotfree::line(frames);
            #[cfg(feature = "diagnostics")]
            crate::shows::line();
            #[cfg(feature = "diagnostics")]
            crate::tableslots::line(frames);
        }
        // Passes over the heap's buffer views for shaders that pick them by index.
        let picked = crate::draw::HEAP_BUFFER_PASSES.swap(0, Ordering::Relaxed) as f64 / frames;
        let picked_ms =
            crate::draw::HEAP_BUFFER_MICROS.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
        let [picked_views, picked_copies] =
            [0, 1].map(|i| crate::draw::HEAP_PASS_VIEWS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // Unwatched whole copies and heap-pass asks over the same `frames` window
        // when `LARP_FRAME_TIMELINE=1`.
        let heap_timeline = if crate::frametime::enabled() {
            let unwatched_whole = crate::shadow::UNWATCHED_WHOLE.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
            let heap_unwatched_asked = crate::draw::HEAP_UNWATCHED_ASKED.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
            let heap_pass_phase_us = crate::draw::HEAP_PASS_PHASE_US.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
            Some((unwatched_whole, heap_unwatched_asked, heap_pass_phase_us))
        } else {
            None
        };
        // Copies between depth textures and their colour twins, each way.
        let [twin_to_depth, twin_to_colour] =
            [2, 3].map(|i| crate::resource::TWINS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // Depth planes drawn from their twins.
        let planes = crate::resource::PLANES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        // Copies in the card's memory (`crate::shadow::cards`).
        let card = crate::shadow::card_stats();
        #[cfg(feature = "diagnostics")]
        let slow = crate::watch::slow_asks();
        // Over the same frames as the counts above.
        #[cfg(feature = "diagnostics")]
        let drops = crate::pipeline::take_drops();
        if self.logged.elapsed() >= std::time::Duration::from_secs(5) {
            self.logged = std::time::Instant::now();
            self.intervals_line();
            crate::reflex::line();
            #[cfg(feature = "diagnostics")]
            crate::descriptor::makings_line();
            #[cfg(feature = "diagnostics")]
            tracing::debug!(
                "write-watch askings of a millisecond or more: {:.1} a frame, {:.1} ms a frame; the longest asking {:.1} ms",
                slow[0] as f64 / frames,
                slow[1] as f64 / 1e3 / frames,
                slow[2] as f64 / 1e3
            );
            {
                use crate::shadow::SMALL;
                let taken: [f64; 2] = std::array::from_fn(|i| SMALL[1 + i].swap(0, Ordering::Relaxed) as f64 / frames);
                let merge: [f64; 4] =
                    std::array::from_fn(|i| crate::shadow::MERGE_SETTLES[i].swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::debug!(
                    "small title buffers' copies (under the least size of a copy in the card's memory) alive: {} in the \
                     PC's memory; per frame: {:.0} asked for in the card's memory, {:.0} in the PC's memory only; \
                     settles asked by the merge of title bytes under flights' writes, per frame, by why: not \
                     write-watched {:.2}, the journal could not say {:.2}, no snapshot {:.2}, too many changed runs for \
                     copies in the card's memory {:.2}",
                    SMALL[0].load(Ordering::Relaxed),
                    taken[0],
                    taken[1],
                    merge[0],
                    merge[1],
                    merge[2],
                    merge[3],
                );
            }
            {
                let per_frame = |i: usize| card[i] as f64 / frames;
                tracing::debug!(
                    "host copies in the card's memory: {} copies {} MB, their bytes from before {} MB; per frame: \
                     {:.1} MB sent up in {:.0} ranges, {:.0} pieces compared on the card, {:.0} of them fetched \
                     ({:.1} MB) with {:.1} more waits for the card ({:.1} ms)",
                    card[7],
                    card[8] >> 20,
                    card[9] >> 20,
                    per_frame(0) / 1e6,
                    per_frame(1),
                    per_frame(2),
                    per_frame(3),
                    per_frame(4) / 1e6,
                    per_frame(5),
                    per_frame(6) / 1e3
                );
            }
            crate::made::log(frames);
            crate::allocators::log(frames);
            {
                let why = [0, 1, 2, 3, 4].map(|i| crate::draw::HEAP_PASS_WHY[i].swap(0, Ordering::Relaxed) as f64 / frames);
                let freed = [0, 1].map(|i| crate::descriptor::host::FREED_SLOTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
                // The sweep is a diagnostics build's (`crate::draw`'s pass).
                #[cfg(feature = "diagnostics")]
                let sweep = {
                    let found = [0, 1, 2, 3, 4].map(|i| crate::draw::HEAP_SWEEP_FOUND[i].load(Ordering::Relaxed));
                    format!(
                        "{:.0} as the sweep's share; slots the sweep found changed that none of those had named, so far: {} \
                         whose view had ended, {} whose memory has no copy any more, {} with a copy where there was none, {} \
                         with another copy, {} reading another range of the same copy",
                        why[4], found[0], found[1], found[2], found[3], found[4],
                    )
                };
                #[cfg(not(feature = "diagnostics"))]
                let sweep = "no sweep in this build";
                tracing::debug!(
                    "buffer views picked by index, looked at per frame by what named them: {:.0} written, {:.0} whose \
                     view a release ended, {:.0} whose memory's host copies changed, {:.0} in a pass over all of them, \
                     {sweep}; view slots the title freed per frame: {:.0}, {:.0} of them holding a buffer view (named as \
                     written)",
                    why[0],
                    why[1],
                    why[2],
                    why[3],
                    freed[0],
                    freed[1],
                );
            }
            tracing::debug!(
                "heap buffer views picked by index per frame: {picked:.1} passes, {picked_ms:.1} ms, {picked_views:.0} \
                 buffer views looked at, {picked_copies:.0} host copies refreshed; texture slots written so far: {placed} \
                 placed, {objects} of objects; buffer views left null as the host would refuse them, so far: {refused}",
                placed = crate::descriptor::host::PLACED_TEXTURE_SLOTS.load(Ordering::Relaxed),
                objects = crate::descriptor::host::OBJECT_TEXTURE_SLOTS.load(Ordering::Relaxed),
                refused = crate::descriptor::host::REFUSED_VIEWS.load(Ordering::Relaxed),
            );
            tracing::debug!(
                "depth textures with unordered access, so far: {du0} made, bound as depth {du1} times, cleared as depth \
                 {du2} times, unordered views refused {du3} times; depth twins: {} alive, {} depth textures left without \
                 one; per frame: twin copies {twin_to_depth:.1} into depth textures and {twin_to_colour:.1} into twins, \
                 depth planes drawn from their twins {planes:.1}; depth planes not given back to a twin, so far: {}",
                crate::resource::TWINS[0].load(Ordering::Relaxed),
                crate::resource::TWINS[1].load(Ordering::Relaxed),
                crate::resource::PLANES[1].load(Ordering::Relaxed),
                du0 = crate::resource::DEPTH_UNORDERED[0].load(Ordering::Relaxed),
                du1 = crate::resource::DEPTH_UNORDERED[1].load(Ordering::Relaxed),
                du2 = crate::resource::DEPTH_UNORDERED[2].load(Ordering::Relaxed),
                du3 = crate::resource::DEPTH_UNORDERED[3].load(Ordering::Relaxed),
            );
            tracing::info!(
                "{fps:.1} fps, {ms:.1} ms/frame ({cpu:.1} ms preparing: copies {copy_ms:.1} ms {copy_mb:.1} MB; {gpu:.1} ms \
                 on the GPU; {back_ms:.1} ms copying back {back_mb:.1} MB), {draws:.0} draws/frame; dropped per frame: \
                 {dropped:.0} without a host pipeline ({making} being made), {indirect:.0} indirect executions; {heavy}",
                making = crate::pipeline::making(),
            );
            crate::frametime::report_5s();
            let phase_frames = std::mem::take(&mut self.submit_phase_frames) as f64;
            if crate::frametime::enabled() {
                let snap = crate::submitphase::swap_snapshot();
                let release_us = std::mem::take(&mut self.release_waited_5s);
                tracing::info!(
                    "{}",
                    format_submit_phase_line(phase_frames, &snap, release_us)
                );
            }
            if let Some((unwatched_whole, heap_unwatched_asked, heap_pass_phase_us)) = heap_timeline {
                tracing::info!(
                    "{}",
                    format_heap_timeline_line(
                        frames,
                        picked,
                        picked_ms,
                        picked_views,
                        picked_copies,
                        unwatched_whole,
                        heap_unwatched_asked,
                        heap_pass_phase_us,
                    )
                );
            }
            if crate::frametime::enabled()
                && crate::descriptor::lockfree_views()
                && let Some(line) = crate::descriptor::lockfree_stats_line(frames)
            {
                tracing::info!("{line}");
            }
            crate::cardzones::report();
            crate::sampler::log_comparison_samplers_if_changed();
            crate::shadow_diag::log_summary_if_changed();
            if let Some(report) = ON_EVERY_REPORT.get() {
                report();
            }
            #[cfg(feature = "diagnostics")]
            {
                crate::copystat::log(std::mem::take(&mut self.copy_stats_frames) as f64);
                let reports = ON_REPORT.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for report in reports {
                    report();
                }
                self.plots.taken(&TAKEN_BY_LINES);
                for (why, n) in drops.iter().take(40) {
                    tracing::debug!(
                        "draws dropped without a host pipeline: {:.1} a frame, {why}",
                        *n as f64 / frames
                    );
                }
            }
        }
        if self.caption.is_none() {
            // The window's own text, read without a message.
            let mut buffer = vec![0u16; 512];
            // SAFETY: a window handle and a buffer of that length.
            let n = unsafe { InternalGetWindowText(hwnd, &mut buffer) };
            buffer.truncate(n.max(0) as usize);
            self.caption = Some(buffer);
        }
        let Some(caption) = &self.caption else { return };
        let text = format!(" | larp {fps:.0} fps {ms:.1} ms/frame {draws:.0} draws/frame");
        let mut text: Vec<u16> = caption.iter().copied().chain(text.encode_utf16()).collect();
        text.push(0);
        // Setting the text waits for the window's thread (a title thread,
        // which may not pump for a while), so a thread of ours does it and
        // presenting never waits; it takes the newest text when free.
        static PENDING: Mutex<Option<(usize, Vec<u16>)>> = Mutex::new(None);
        static SETTER: std::sync::Once = std::sync::Once::new();
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as usize, text));
        SETTER.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("larp-caption".into())
                .spawn(|| {
                    loop {
                        let next = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
                        match next {
                            // SAFETY: a window handle and a NUL-terminated text.
                            Some((hwnd, text)) => unsafe {
                                let _ = SetWindowTextW(HWND(hwnd as *mut _), PCWSTR(text.as_ptr()));
                            },
                            None => std::thread::sleep(std::time::Duration::from_millis(100)),
                        }
                    }
                });
        });
    }
}

impl Host {
    /// Shows `shown`, a title texture's host copy, as frame `frame` (saved
    /// if captures are on), with the planes `over` laid over it in their
    /// order (`crate::planes`); the window's picture has the size of the
    /// largest of them. The title has handed them to the display, which
    /// on the host is the common layout (`crate::barriers`): the copy and
    /// the draws read them there, bracketed like any of the layer's own at
    /// a submission if they are not. `None` if nothing was shown; else, in
    /// diagnostics builds, whether the frame was black.
    pub(crate) fn present(
        &self,
        shown: &crate::resource::HostTexture,
        over: &[std::sync::Arc<crate::resource::HostTexture>],
        frame: u64,
    ) -> Option<bool> {
        let _zone = larp_tracy::zone!("present: copy and Present");
        // Before any GPU work: the window checked (`IsWindow`) and the gate
        // asked. Gone or lost: nothing at all (no copy, no submission, no
        // frame counted). Occluded: only a test present, below.
        let gate = present_gate();
        if gate == PresentGate::Skip {
            return None;
        }
        let texture = &shown.texture;
        // SAFETY: a live resource.
        let desc = unsafe { texture.GetDesc() };
        let Some(format) = swap_format(desc.Format) else {
            tracing::warn!(format = desc.Format.0, "present: a picture of this format cannot be presented");
            return None;
        };
        // The planes laid over the first, each with the format it is read
        // in: its own as the window has it.
        let over: Vec<(&crate::resource::HostTexture, DXGI_FORMAT, u32, u32)> = over
            .iter()
            .filter_map(|plane| {
                // SAFETY: a live resource.
                let of = unsafe { plane.texture.GetDesc() };
                let Some(viewed) = swap_format(of.Format) else {
                    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !ONCE.swap(true, Ordering::Relaxed) {
                        tracing::warn!(format = of.Format.0, "present: a plane of this format is not shown (said once)");
                    }
                    return None;
                };
                Some((&**plane, viewed, of.Width as u32, of.Height))
            })
            .collect();
        let own = (desc.Width as u32, desc.Height);
        let (width, height) = over.iter().fold(own, |(w, h), plane| (w.max(plane.2), h.max(plane.3)));
        // The first plane is copied where it has the picture's size, and
        // drawn stretched where it has not.
        let whole = own == (width, height);
        if !over.is_empty() {
            static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !ONCE.swap(true, Ordering::Relaxed) {
                tracing::debug!(
                    first = ?own,
                    over = ?over.iter().map(|plane| (plane.2, plane.3)).collect::<Vec<_>>(),
                    picture = ?(width, height),
                    frame,
                    "present: the title presents more than one plane; the later ones are blended over the first"
                );
            }
        }
        let mut presenter = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        if presenter.is_none() {
            *presenter = match self.presenter(width, height, format) {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "swap chain: not made");
                    return None;
                }
            };
        }
        let p = presenter.as_mut()?;
        if gate == PresentGate::Test {
            // Occluded: no back buffer taken, no copy, draw or panel
            // recorded, nothing submitted, no frame counted; a test present
            // asks whether one would show, and backs off while not.
            probe_occluded(&p.swap_chain);
            return None;
        }
        if (p.width, p.height, p.format) != (width, height, format) {
            // Presents sent ahead hold back buffers until they have run.
            settle_now(WHY_SYNC);
            crate::dlssfg::before_resize();
            // SAFETY: no back buffer is held; every submission was waited for.
            let resized = unsafe {
                p.swap_chain
                    .ResizeBuffers(swap_chain_buffer_count(crate::streamline::active()), width, height, format, swap_chain_flags())
            };
            match resized {
                Ok(()) => {
                    (p.width, p.height, p.format) = (width, height, format);
                    tracing::info!(
                        width,
                        height,
                        format = format.0,
                        frame,
                        "swap chain: buffers made again for another size or format"
                    );
                    self.log_video_memory("right after the swap chain's buffers were made again");
                }
                Err(e) => {
                    tracing::warn!(error = %e, width, height, "swap chain: not resized");
                    return None;
                }
            }
        }
        // Frame generation shows the frame itself, behind the frames it
        // generates before it, unless the frame is read back at once.
        let read_now = crate::capture::wanted(frame) || crate::capture::listed(frame);
        let laid: Vec<crate::dlssfg::Over> = over.iter().map(|plane| (plane.0, plane.1)).collect();
        if crate::dlssfg::present(self, &p.swap_chain, shown, &laid, [own.0, own.1], [width, height], format, read_now) {
            p.meter.frame(p.hwnd);
            crate::edges::present((p.width, p.height));
            return Some(false);
        }
        // SAFETY: our swap chain, list and a live source texture.
        unsafe {
            let index = p.swap_chain.GetCurrentBackBufferIndex();
            let Ok(back) = p.swap_chain.GetBuffer::<ID3D12Resource>(index) else {
                return None;
            };
            // Sent ahead ([`late`]) unless the frame is to be
            // read back at once (a saved or listed frame): then a list of
            // its own, one whose last flight has finished or a new one.
            let mut air = 0;
            let slot = if late() && !read_now {
                let finished = FINISHED.load(Ordering::Acquire);
                air = p.ahead.iter().filter(|(_, flown)| *flown > finished).count() as u64;
                p.ahead.iter().position(|(_, flown)| *flown <= finished).or_else(|| {
                    let list = self.new_list().ok()?;
                    list.close();
                    p.ahead.push((list, 0));
                    Some(p.ahead.len() - 1)
                })
            } else {
                None
            };
            let copy = match slot {
                Some(i) => &p.ahead[i].0,
                None => &p.copy,
            };
            copy.reset();
            let list = &copy.list;
            // Its card time under its own name; it goes with the
            // submission made of it below (`crate::cardzones::layer`).
            crate::cardzones::layer(list, false, "layer: the present's copy");
            let reads = if whole { crate::barriers::ACCESS_COPY_SOURCE } else { crate::barriers::ACCESS_SHADER_RESOURCE };
            let (mut read, mut unread) = crate::barriers::bracket(shown, reads);
            for plane in &over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_SHADER_RESOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            // The picture: the first plane, then the others over it. With
            // planes drawn, a saved frame is read from the picture.
            let drawn = !whole || !over.is_empty();
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                list.ResourceBarrier(&[transition(&back, *state, next)]);
                *state = next;
            };
            if whole {
                to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                list.CopyResource(&back, texture);
            }
            if drawn {
                to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                if !whole {
                    crate::planes::record(self, list, &back, [width, height], format, texture, format, false);
                }
                for plane in &over {
                    crate::planes::record(self, list, &back, [width, height], format, &plane.0.texture, plane.1, true);
                }
            }
            let capture = crate::capture::wanted(frame)
                .then(|| {
                    if drawn {
                        to(&mut state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                        crate::capture::read_back(&self.device, list, &back)
                    } else {
                        crate::capture::read_back(&self.device, list, texture)
                    }
                })
                .flatten();
            // The performance overlay over the final picture, if it shows
            // (`crate::overlay::hud`): blended, so drawn as a target.
            let hud = if crate::overlay::hud::on() {
                if state != D3D12_RESOURCE_STATE_RENDER_TARGET {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                }
                crate::overlay::hud::pass::record(self, list, &back, format, width, height)
            } else {
                None
            };
            if state != D3D12_RESOURCE_STATE_COPY_DEST {
                to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
            }
            // The layer's panel over the frame, if one shows.
            let overlay =
                if crate::overlay::shown() { crate::overlay::record(self, list, &back, format, width, height) } else { None };
            #[cfg(feature = "diagnostics")]
            let probe = if slot.is_some() { None } else { crate::capture::probe(&self.device, list, texture) };
            // Diagnostics: rows for the pass recorder's flash detector.
            #[cfg(feature = "diagnostics")]
            let rows = crate::passrec::rows(list, texture, frame);
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT)]);
            crate::cardzones::layer_close(list);
            copy.close();
            let flown = match slot {
                Some(i) => {
                    let flown = self.execute_own(copy);
                    p.ahead[i].1 = flown;
                    flown
                }
                None => {
                    self.execute(&[copy]);
                    0
                }
            };
            #[cfg(feature = "diagnostics")]
            crate::passrec::rows_sent(rows, flown);
            if let Some(panel) = overlay {
                // Until the list that copies from it has run.
                retire(panel);
            }
            if let Some(hud) = hud {
                // Until the list that reads its buffers has run.
                retire(hud);
            }
            if let Some((buffer, footprint)) = capture {
                crate::capture::save_read_back(frame, &buffer, &footprint);
            }
            {
                let _zone = larp_tracy::zone!("swap chain Present");
                let called = std::time::Instant::now();
                let made = present_now(&p.swap_chain);
                if flown != 0 {
                    present_ahead(flown, air, called.elapsed());
                }
                if !made {
                    // The window went (or the device was lost) since the
                    // gate above: nothing shown, no frame counted.
                    return None;
                }
                // Poll DLSS-G state after `Present` on the present thread
                // (NVIDIA DLSS-G programming guide §13.0).
                crate::dlssfg::after_present();
            }
            p.meter.frame(p.hwnd);
            crate::edges::present((p.width, p.height));
            #[cfg(feature = "diagnostics")]
            return Some(probe.is_some_and(|b| crate::capture::black(&b)));
            #[cfg(not(feature = "diagnostics"))]
            Some(false)
        }
    }

    fn presenter(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<Presenter> {
        let hwnd = match title_window() {
            Some(hwnd) => hwnd,
            None => window(width, height)?,
        };
        self.log_video_memory("right before the swap chain is made");
        // SAFETY: plain object creation for our window.
        unsafe {
            let mut factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            // With Streamline, its proxy: the swap chain made through it is
            // Streamline's, which presents and paces DLSS-G's frames.
            if let Some(proxy) = crate::streamline::upgrade_factory(&factory) {
                factory = proxy;
            }
            // Presents that the screen's refresh does not hold, where the
            // system has them ([`TEARING`]).
            let mut tearing = windows::core::BOOL(0);
            let asked = factory.cast::<IDXGIFactory5>().and_then(|f| {
                f.CheckFeatureSupport(
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    std::ptr::from_mut(&mut tearing).cast(),
                    std::mem::size_of::<windows::core::BOOL>() as u32,
                )
            });
            TEARING.store(asked.is_ok() && tearing.as_bool(), Ordering::Relaxed);
            // What the display's rate and the title's would want of a
            // synchronised present (`crate::dxgi::pick_sync_interval`); the
            // presents stay at interval 0, paced by the frame clock.
            let host_hz = crate::dxgi::host_refresh_hz();
            let guest_hz = 1e6 / crate::frame::interval_us().max(1) as f64;
            let vsync = crate::dxgi::vsync_mode();
            if vsync == crate::dxgi::VsyncMode::Half && crate::dxgi::half_vsync_below_cap(host_hz, guest_hz) {
                static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !WARNED.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        host_hz = format_args!("{host_hz:.3}"),
                        half_hz = format_args!("{:.3}", host_hz * 0.5),
                        title_hz = format_args!("{guest_hz:.3}"),
                        "display: LARP_VSYNC=half ({:.1} Hz) is below the title's frame-rate target ({:.1} Hz)",
                        host_hz * 0.5,
                        guest_hz
                    );
                }
            }
            tracing::info!(
                host_hz = format_args!("{host_hz:.3}"),
                title_hz = format_args!("{guest_hz:.3}"),
                vsync = ?vsync,
                sync_interval = crate::dxgi::pick_sync_interval(host_hz, guest_hz, TEARING.load(Ordering::Relaxed)),
                "display: the sync interval the rates call for (presents follow LARP_VSYNC)"
            );
            let buffers = swap_chain_buffer_count(crate::streamline::active());
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: buffers,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: swap_chain_flags().0 as u32,
                ..Default::default()
            };
            // Stretched to the window unless `LARP_EDGE_SCALING=none`, which
            // falls back to the stretch if DXGI refuses it.
            let queue = &self.queues[crate::queues::GRAPHICS];
            let made = crate::edges::make_swap_chain(|scaling| {
                factory.CreateSwapChainForHwnd(queue, hwnd, &DXGI_SWAP_CHAIN_DESC1 { Scaling: scaling, ..desc }, None, None)
            });
            let swap_chain = made?.cast::<IDXGISwapChain3>()?;
            // DXGI's own Alt+Enter puts the swap chain into its full-screen
            // state, where a flip-model swap chain presents nothing until
            // its buffers are made again for the screen; ours follow the
            // title's picture. The layer takes the key itself
            // ([`alt_enter`]). On the factory the swap chain names as its
            // parent, which is the one whose association counts.
            let associated = swap_chain
                .GetParent::<IDXGIFactory1>()
                .and_then(|parent| parent.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER));
            if let Err(e) = associated {
                tracing::warn!(error = %e, "window: DXGI still handles Alt+Enter (its full-screen state shows nothing)");
            }
            SHOWN_IN.store(hwnd.0 as usize, Ordering::Release);
            start_borderless(hwnd, (width, height));
            let copy = self.new_list()?;
            copy.close();
            tracing::info!(
                width,
                height,
                format = format.0,
                buffers,
                tearing = TEARING.load(Ordering::Relaxed),
                "swap chain: presenting to a window"
            );
            self.log_video_memory("right after the swap chain is made");
            Ok(Presenter {
                swap_chain,
                width,
                height,
                format,
                copy,
                ahead: Vec::new(),
                hwnd,
                meter: Meter::new(),
            })
        }
    }
}

/// A visible top-level window of this process: the one the title made, if
/// it made one.
fn title_window() -> Option<HWND> {
    extern "system" fn visit(hwnd: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut process = 0;
        // SAFETY: a window handle from the enumeration; `found` is ours.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process == windows::Win32::System::Threading::GetCurrentProcessId()
                && IsWindowVisible(hwnd).as_bool()
            {
                *(found.0 as *mut Option<HWND>) = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut found: Option<HWND> = None;
    // SAFETY: the callback only writes `found`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    found
}

/// The window the swap chain shows the picture in; 0 before there is one.
static SHOWN_IN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The DPI of the monitor the picture's window is on, and the height of the
/// window's client area in that monitor's pixels: for the size of what the
/// layer draws over the picture (`crate::overlay`). Asked as a thread that
/// knows each monitor's DPI, whatever the process declared of itself (one
/// that declared nothing is told 96 and a client area scaled to match).
pub(crate) fn shown_dpi() -> Option<(u32, u32)> {
    shown_size().map(|(dpi, _, height)| (dpi, height))
}

/// What the window shows of the swap chain's buffers of `buffers` size
/// (`crate::edges::present`): its client area in the monitor's pixels, the
/// monitor's DPI, and this thread's DPI awareness, which is the process's
/// unless the thread set its own.
pub(crate) fn shown_facts(buffers: (u32, u32)) -> Option<crate::edges::Shown> {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetThreadDpiAwarenessContext() -> isize;
        fn GetAwarenessFromDpiAwarenessContext(context: isize) -> i32;
    }
    // SAFETY: plain queries of this thread's DPI context.
    let awareness = unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) };
    let (dpi, width, height) = shown_size()?;
    Some(crate::edges::Shown { buffers, client: (width, height), dpi, awareness })
}

/// The DPI of the monitor the picture's window is on, and the width and
/// height of the window's client area in that monitor's pixels, asked as
/// [`shown_dpi`] says.
fn shown_size() -> Option<(u32, u32, u32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetThreadDpiAwarenessContext(context: isize) -> isize;
    }
    #[link(name = "shcore")]
    unsafe extern "system" {
        fn GetDpiForMonitor(monitor: *mut std::ffi::c_void, kind: u32, x: *mut u32, y: *mut u32) -> i32;
    }
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
    const PER_MONITOR: isize = -4;
    /// `MDT_EFFECTIVE_DPI`.
    const EFFECTIVE: u32 = 0;
    let hwnd = HWND(SHOWN_IN.load(Ordering::Acquire) as *mut _);
    if hwnd.0.is_null() {
        return None;
    }
    // SAFETY: plain queries of a window of this process; the thread's
    // context is put back as it was.
    unsafe {
        let was = SetThreadDpiAwarenessContext(PER_MONITOR);
        let (mut x, mut y) = (0u32, 0u32);
        let asked = GetDpiForMonitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST).0, EFFECTIVE, &mut x, &mut y);
        let mut client = RECT::default();
        let sized = GetClientRect(hwnd, &mut client);
        if was != 0 {
            SetThreadDpiAwarenessContext(was);
        }
        (asked >= 0 && y > 0 && sized.is_ok() && client.bottom > client.top && client.right > client.left)
            .then(|| (y, (client.right - client.left) as u32, (client.bottom - client.top) as u32))
    }
}

/// The result of a swap chain's Present: classified with whether the
/// window it shows in is still there ([`classify_present`]), which sets how
/// the next present is made ([`present_now`]), and noted for the live
/// telemetry. One other than plain success is said once for each result,
/// since a swap chain that shows nothing says why only there; a gone window
/// or a lost device is said as such, once.
pub(crate) fn presented(result: windows::core::HRESULT) {
    crate::overlay::perf::presented();
    let alive = shown_window_alive();
    let outcome = classify_present(result.0 as u32, alive);
    crate::livetelemetry::note_present(result.0 as u32, alive);
    crate::pipeline::note_present_occluded(result.0 as u32 == larp_core::telemetry::DXGI_STATUS_OCCLUDED);
    if let Some((before, after)) = advance_state(&PRESENT_STATE, outcome) {
        state_changed(before, after, result);
    }
    if result.0 == 0 || outcome == PresentOutcome::Occluded {
        return;
    }
    static SAID: Mutex<Vec<i32>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&result.0) {
        said.push(result.0);
        tracing::warn!(
            result = format_args!("{:#010x}", result.0 as u32),
            message = %result.message(),
            "swap chain: Present did not plainly succeed (said once per result)"
        );
    }
}

/// What a change of [`PRESENT_STATE`] from `before` to `after` does, run
/// only by the caller whose exchange made it ([`advance_state`]): said, and
/// a gone window ends the title ([`window_gone`]).
fn state_changed(_before: u8, after: u8, result: windows::core::HRESULT) {
    // Occlusion comes and goes (and a driver may say occluded to real
    // presents only): said once each, counted after that.
    static OCCLUSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    match after {
        STATE_SHOWN => {
            if OCCLUSIONS.load(Ordering::Relaxed) == 1 {
                tracing::info!("swap chain: the window shows again; presents resume (said once)");
            }
        }
        STATE_OCCLUDED => {
            if OCCLUSIONS.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::info!("swap chain: the window is occluded; presents only test until it shows (said once)");
            }
        }
        STATE_WINDOW_GONE => {
            tracing::warn!("swap chain: the window it shows in is gone; presents stop and the title ends");
            window_gone();
        }
        _ => {
            // SAFETY: a plain query of the device.
            let reason = host().and_then(|h| unsafe { h.device.GetDeviceRemovedReason() }.err());
            tracing::error!(
                result = format_args!("{:#010x}", result.0 as u32),
                name = larp_core::telemetry::describe_dxgi_code(result.0 as u32).unwrap_or("?"),
                reason = %reason.map_or_else(|| "none given".to_owned(), |e| e.to_string()),
                "swap chain: the device is lost; presents stop"
            );
        }
    }
}

/// Whether [`ON_WINDOW_GONE`] has run.
static WINDOW_GONE_RAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Runs [`ON_WINDOW_GONE`] once, whoever finds the window gone first (a
/// present, or the layer's own window's `WM_DESTROY`). True for that one.
pub(crate) fn window_gone() -> bool {
    run_once(&WINDOW_GONE_RAN, || {
        if let Some(gone) = ON_WINDOW_GONE.get() {
            gone();
        }
    })
}

/// Runs `f` if `ran` was not yet set, setting it: true for that one call.
pub(crate) fn run_once(ran: &std::sync::atomic::AtomicBool, f: impl FnOnce()) -> bool {
    if ran.swap(true, Ordering::AcqRel) {
        return false;
    }
    f();
    true
}

/// What a list notes as its last use of a texture for every use that
/// reads it ([`use_class`]): by shaders through a view (both shader read
/// states), by a depth view that writes no plane (the depth read state),
/// as a copy's or resolve's source. One for every read: a depth texture
/// one draw tests and another's shaders read is used the same way by
/// both.
pub(crate) const TEXTURE_READ: u32 = 0x20 | 0x40 | 0x80;

/// A use that needs legacy state `state` as a list notes it
/// (`HostList::uses`): the state for one that writes the texture,
/// [`TEXTURE_READ`] for one that reads it.
pub(crate) fn use_class(state: u32) -> u32 {
    if state & WRITE_STATES != 0 { state } else { TEXTURE_READ }
}

/// `state` without the bits a host texture's flags `flags` forbid: the
/// console lets the title name states its own resources allow (unordered
/// access on a depth target, whose host copy cannot have both).
pub(crate) fn legal_for(flags: u32, state: u32) -> u32 {
    // (flag, set or clear forbids, state bits): render target, unordered
    // access, depth, denied shader resource.
    const FORBIDDEN: [(u32, bool, u32); 4] = [
        (0x1, false, 0x4),
        (0x4, false, 0x8),
        (0x2, false, 0x10 | 0x20),
        (0x8, true, 0x40 | 0x80),
    ];
    FORBIDDEN
        .iter()
        .filter(|&&(flag, deny, _)| (flags & flag != 0) == deny)
        .fold(state, |s, &(_, _, bits)| s & !bits)
}

impl Host {
    /// The card's memory as the system accounts it to this process, in
    /// bytes: the budget and the use of the card's own memory, then of the
    /// PC's memory shared with the card (where the system moves what does
    /// not fit on the card).
    pub(crate) fn video_memory(&self) -> Option<[u64; 4]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries that fill our structures.
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        // The card's budget moved by 256 MB or more since the last look:
        // said at once, with what was in use at the last look, so the log
        // has the moment. (It fell from 11,242 MB to some 10,300 MB with
        // the first world frame in seven runs, and the memory line,
        // seconds later, was the first to show it. We reserve nothing
        // and make the swap chain once, at the start.)
        static LAST: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
        let now = [own.Budget, own.CurrentUsage, shared.CurrentUsage];
        let last = [0, 1, 2].map(|i| LAST[i].swap(now[i], Ordering::Relaxed));
        if last[0] != 0 && last[0].abs_diff(own.Budget) >= (256u64 << 20) {
            tracing::debug!(
                "card memory: the system changed its budget from {} MB to {} MB (frame {}); at the last look {} MB of \
                 the card's and {} MB of the PC's shared memory were in use",
                last[0] >> 20,
                own.Budget >> 20,
                crate::frame::current(),
                last[1] >> 20,
                last[2] >> 20
            );
            self.log_video_memory("right after that change");
        }
        Some([own.Budget, own.CurrentUsage, shared.Budget, shared.CurrentUsage])
    }

    /// Both of the system's memory groups for this process, in bytes: for
    /// the card's own memory and then for the PC's memory shared with the
    /// card, the budget, the use, what could still be reserved and what
    /// is reserved (the layer reserves none).
    pub(crate) fn video_memory_groups(&self) -> Option<[[u64; 4]; 2]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries that fill our structures.
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        let all = |m: &DXGI_QUERY_VIDEO_MEMORY_INFO| {
            [m.Budget, m.CurrentUsage, m.AvailableForReservation, m.CurrentReservation]
        };
        Some([all(&own), all(&shared)])
    }

    /// Logs [`Self::video_memory_groups`], with `when` it is said.
    pub(crate) fn log_video_memory(&self, when: &str) {
        let Some([own, shared]) = self.video_memory_groups() else {
            return;
        };
        tracing::debug!(
            "video memory as the system counts it, {}: the card's own: budget {} MB, in use {} MB, {} MB could still be \
             reserved, {} MB reserved; the PC's shared with the card: budget {} MB, in use {} MB, {} MB could still be \
             reserved, {} MB reserved",
            when,
            own[0] >> 20,
            own[1] >> 20,
            own[2] >> 20,
            own[3] >> 20,
            shared[0] >> 20,
            shared[1] >> 20,
            shared[2] >> 20,
            shared[3] >> 20
        );
    }

    /// A buffer in system memory that the CPU maps (write-back, so reading
    /// it is fast too) and shaders read and write: for host copies of title
    /// memory that shaders write, which upload memory cannot be. Starts in
    /// the common state (buffers move out of it implicitly).
    /// [`Host::shared_buffer`] for a taker that writes every byte it later
    /// reads: a piece of a heap of ours (`crate::heaps`), not zeroed; a
    /// committed one where none can be placed.
    #[track_caller]
    pub(crate) fn shared_scratch(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::Shared,
            pool,
            size,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ) {
            let mut data = std::ptr::null_mut();
            // SAFETY: a live buffer in memory the CPU maps, mapped whole.
            if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_ok() {
                return Some((buffer, data.cast()));
            }
        }
        self.shared_buffer(pool, size)
    }

    /// A buffer in system memory the CPU maps and shaders read and write,
    /// counted in `pool` (`crate::hostmem`); committed, so zeroed.
    #[track_caller]
    pub(crate) fn shared_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        crate::made::at("shared buffer", size);
        MADE[2].fetch_add(1, Ordering::Relaxed);
        MADE[3].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    note_buffer("shared", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no shared buffer");
                None
            }
        }
    }

    /// A buffer in the card's memory that the CPU maps (write-combined, over
    /// the bus: the CPU should write it and not read it) and shaders read,
    /// if the host has such heaps (`GPUUploadHeapSupported`; a large BAR).
    /// Starts in the common state. Counted in `pool` (`crate::hostmem`).
    pub(crate) fn card_mapped_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.card_mapped_buffer_as(pool, size, false)
    }

    /// [`Host::card_mapped_buffer`], with `uav` one shaders may also write
    /// (unordered access).
    pub(crate) fn card_mapped_buffer_as(
        &self,
        pool: Pool,
        size: u64,
        uav: bool,
    ) -> Option<(ID3D12Resource, *mut u8)> {
        static SUPPORTED: OnceLock<bool> = OnceLock::new();
        let supported = *SUPPORTED.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
            // SAFETY: a plain query into a struct of its size.
            let asked = unsafe {
                self.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS16,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
            };
            asked.is_ok() && options.GPUUploadHeapSupported.as_bool()
        });
        if !supported {
            return None;
        }
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    note_buffer("mapped in the card's memory", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no buffer in the card's memory that the CPU maps");
                None
            }
        }
    }

    /// A device-local buffer shaders may write (unordered access) and indirect
    /// execution may read, starting in the common state, counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn uav_buffer(&self, pool: Pool, size: u64) -> Option<ID3D12Resource> {
        crate::made::at("card buffer", size);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a device-local buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        };
        match made {
            Ok(()) => buffer.inspect(|b| {
                crate::hostmem::committed(pool, &heap, b);
                note_buffer("unordered access", b, size);
            }),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no unordered-access buffer");
                None
            }
        }
    }

    /// A buffer as [`Host::uav_buffer`]'s of `size` bytes (a multiple of
    /// 64 KiB) placed over the whole of a heap of its own in the card's
    /// memory, with the heap: the buffer's bytes are the heap's, so a
    /// further buffer placed in the heap shows the same bytes from another
    /// first byte ([`Host::uav_buffer_from`]). Zeroed, as a committed buffer
    /// is: the heap is new and made zeroed. The heap is counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn uav_buffer_in_heap(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, ID3D12Heap)> {
        crate::made::at("card buffer", size);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: size.max(1),
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { self.device.CreateHeap(&desc, &mut heap) };
        let heap = match made.ok().and(heap) {
            Some(heap) => heap,
            None => {
                tracing::warn!(size, "host buffers: no heap in the card's memory for an unordered-access buffer");
                return None;
            }
        };
        crate::hostmem::heap(pool, &heap);
        let buffer = self.uav_buffer_from(&heap, 0, size)?;
        note_buffer("unordered access, over a heap of its own", &buffer, size);
        Some((buffer, heap))
    }

    /// A buffer as [`Host::uav_buffer`]'s of `size` bytes placed at byte
    /// `from` (a multiple of 64 KiB) of `heap`, a heap of
    /// [`Host::uav_buffer_in_heap`]'s: it takes no memory of its own and
    /// shows the heap's bytes from `from` on.
    pub(crate) fn uav_buffer_from(&self, heap: &ID3D12Heap, from: u64, size: u64) -> Option<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation in a live heap.
        let made =
            unsafe { self.device.CreatePlacedResource(heap, from, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) };
        match made {
            Ok(()) => buffer,
            Err(e) => {
                tracing::warn!(error = %e, from, size, "host buffers: no unordered-access buffer placed in its heap");
                None
            }
        }
    }
}

/// For adapters without device-removed data (the software one): the last
/// commands each list of the failed submission noted (with
/// `LARP_D3D12_DRED`).
fn last_notes(runs: &[&HostList]) -> String {
    let mut text = String::new();
    for (i, r) in runs.iter().enumerate() {
        let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
        for (n, _) in notes.iter().rev().take(6).rev() {
            text.push_str(&format!("; list {i} of {}, of its {}: {n}", runs.len(), notes.len()));
        }
    }
    text
}

/// Where the faulting address `va` lies against a range `(start, bytes)` a
/// command reads.
fn fault_in(va: u64, (start, bytes): (u64, u64)) -> String {
    let end = start + bytes;
    if va < start {
        format!(" (fault {:#x} below its source)", start - va)
    } else if va < end {
        format!(" (fault at source +{:#x})", va - start)
    } else {
        format!(" (fault {:#x} past its source's end)", va - end)
    }
}

/// The commands that may have been running where a list stopped at
/// command `done`: those between the barriers around it (work between
/// barriers overlaps on the GPU), by kind, and what the markers just
/// before them say (`HostList::note_op`, `HostList::note_program`: with
/// device-removed data on).
fn in_flight(history: &[D3D12_AUTO_BREADCRUMB_OP], markers: &[(u32, String)], done: usize) -> String {
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER;
    let from = history[..done].iter().rposition(barrier).map_or(0, |b| b + 1);
    let to = history[done..]
        .iter()
        .position(barrier)
        .map_or(history.len(), |b| (done + b).max(done + 1));
    let mut text = format!(", commands {from}..{to} between its barriers:");
    let mut shown = 0;
    // From just before the command the GPU had not finished: the first
    // twelve after the barrier named draws long done when a list of 79
    // mesh draws stopped at its 45th.
    for i in from.max(done.saturating_sub(4))..to {
        let op = history[i];
        if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER || shown == 12 {
            continue;
        }
        shown += 1;
        let marker = i
            .checked_sub(1)
            .filter(|&m| history[m] == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
            .and_then(|m| markers.iter().find(|(at, _)| *at as usize == m))
            .map_or("no marker", |(_, s)| s.as_str());
        text.push_str(&format!("; command {i} (op {}): {marker}", op.0));
    }
    text
}

pub(crate) fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// What the input side (`larp-hle` gameinput's mouse and keyboard) does
/// with a window message: `Some(result)` when it handled it (the procedure
/// returns that), `None` to go on.
pub type WindowInput = fn(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> Option<isize>;

static WINDOW_INPUT: std::sync::OnceLock<WindowInput> = std::sync::OnceLock::new();

/// Sets the input side's handler of window messages, once.
pub fn on_window_input(f: WindowInput) {
    let _ = WINDOW_INPUT.set(f);
}

/// For the procedure of a window (the title's, through `larp-hle`, or
/// ours), after [`alt_enter`]: what the input side made of `message`.
pub fn window_input(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    WINDOW_INPUT.get().and_then(|f| f(hwnd, message, wparam, lparam))
}

/// For the procedure of a window (the title's, through `larp-hle`, or
/// ours), before the title's own procedure (or the default one) sees
/// `message`: `Some(result)` for the procedure to return at once, None to
/// go on. In turn: Alt+Enter ([`alt_enter`]) and the performance overlay's
/// keys (`crate::overlay::hud::key`) are the layer's and go no further
/// (0); then the input side's result where it handled the message
/// ([`window_input`]).
pub fn before_title(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    before_title_with((hwnd, message, wparam, lparam), alt_enter, crate::overlay::hud::key, window_input)
}

type Message = (*mut std::ffi::c_void, u32, usize, isize);

/// [`before_title`] with its three steps given.
fn before_title_with(
    (hwnd, message, wparam, lparam): Message,
    alt_enter: impl FnOnce(*mut std::ffi::c_void, u32, usize, isize) -> bool,
    overlay_key: impl FnOnce(*mut std::ffi::c_void, u32, usize, isize) -> bool,
    input: impl FnOnce(*mut std::ffi::c_void, u32, usize, isize) -> Option<isize>,
) -> Option<isize> {
    if alt_enter(hwnd, message, wparam, lparam) {
        return Some(0);
    }
    if overlay_key(hwnd, message, wparam, lparam) {
        return Some(0);
    }
    input(hwnd, message, wparam, lparam)
}

/// A window of the given client size, owned by its own message thread.
fn window(width: u32, height: u32) -> windows::core::Result<HWND> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("larp-window".into())
        .spawn(move || {
            let made = make_window(width, height, true);
            let ok = made.is_ok();
            let _ = sender.send(made.map(|h| h.0 as usize));
            if ok {
                pump();
            }
        })
        .map_err(|_| windows::core::Error::empty())?;
    let hwnd = receiver
        .recv()
        .map_err(|_| windows::core::Error::empty())??;
    Ok(HWND(hwnd as *mut _))
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Alt+Enter and the performance overlay's keys go no further; the
    // input side's messages go no further where it handled them.
    if let Some(result) = before_title(hwnd.0, message, wparam.0, lparam.0) {
        return LRESULT(result);
    }
    // SAFETY: our own window, on its own thread.
    unsafe {
        match message {
            // Closed (its button, Alt+F4, a WM_CLOSE from elsewhere): the
            // window goes, which ends the loop below ([`pump`]); the next
            // present finds it gone ([`presented`]).
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            // The thread's only window: its loop ends, rather than waiting on
            // forever for messages to a window that is no more. The shown
            // window gone ends the title too, at once (a paused title makes
            // no present that would find it gone): presents stop first.
            WM_DESTROY => {
                PostQuitMessage(0);
                if is_shown_window(hwnd.0) {
                    if let Some((before, _)) = advance_state(&PRESENT_STATE, PresentOutcome::WindowGone) {
                        crate::livetelemetry::note_present(0, false);
                        state_changed(before, STATE_WINDOW_GONE, windows::core::HRESULT(0));
                    } else {
                        window_gone();
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

/// For the procedure of a window (the title's, through `larp-hle`, or
/// ours), before anything else sees `message`: true if it is Alt+Enter in
/// the window the picture is shown in, which then goes no further. The key
/// switches that window between how it was and a borderless window over
/// its monitor ([`switch_borderless`]). The swap chain is not touched: its
/// buffers keep the title's size and stretch to the window, as they do to
/// a window of any size, so neither the copy into them nor frame
/// generation (made for the picture's size) is told anything.
pub fn alt_enter(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    // Alt held: bit 29 of the key's flags.
    const ALT: isize = 1 << 29;
    // The key was already down: a repeat.
    const REPEAT: isize = 1 << 30;
    const VK_RETURN: usize = 0x0D;
    let enter = match message {
        WM_SYSKEYDOWN => wparam == VK_RETURN,
        // The character the key makes, which the default procedure would
        // turn into the window menu's key.
        WM_SYSCHAR => wparam == usize::from(b'\r'),
        _ => false,
    };
    if hwnd as usize != SHOWN_IN.load(Ordering::Acquire) {
        return false;
    }
    let at_start = borderless_message();
    if at_start != 0 && message == at_start {
        switch_borderless(HWND(hwnd));
        return true;
    }
    if let Some(&center) = CENTER_MESSAGE.get()
        && center != 0
        && message == center
    {
        center_on_pending_monitor(HWND(hwnd));
        return true;
    }
    if !enter || lparam & ALT == 0 {
        return false;
    }
    if message == WM_SYSKEYDOWN && lparam & REPEAT == 0 {
        switch_borderless(HWND(hwnd));
    }
    true
}

/// Whether the picture's window starts as a borderless one over its monitor:
/// `LARP_BORDERLESS`, on unless `off`, `0`, `false` or `windowed`. The title
/// makes its window at its output size, which on a display of that same size
/// leaves the title bar and edges pushing part of it off screen.
fn borderless_at_start(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(v) = value.and_then(|v| v.to_str()) else { return true };
    !matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "windowed")
}

/// Whether a picture of `picture`'s size fills a monitor of `screen`'s size
/// without being stretched (the swap chain stretches its buffers to the
/// window): the same width to height, within 1%.
fn same_shape(picture: (u32, u32), screen: (i32, i32)) -> bool {
    let (pw, ph) = (f64::from(picture.0), f64::from(picture.1));
    let (sw, sh) = (f64::from(screen.0), f64::from(screen.1));
    if pw <= 0.0 || ph <= 0.0 || sw <= 0.0 || sh <= 0.0 {
        return false;
    }
    ((pw / ph) / (sw / sh) - 1.0).abs() <= 0.01
}

/// The message that asks the picture's window, on its own thread, to become
/// borderless at start (0 if it could not be registered).
fn borderless_message() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    // SAFETY: a constant, NUL-terminated name.
    *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("NoHitch.BorderlessAtStart")) })
}

/// Target monitor rectangle for the first initial borderless switch when
/// `LARP_MONITOR` is set; consumed once so subsequent Alt+Enter toggles follow
/// the window's current monitor.
static INITIAL_BORDERLESS_RECT: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);

/// Target monitor rectangle for centering a windowed start when `LARP_MONITOR`
/// is set.
static PENDING_CENTER_RECT: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);
static CENTER_MESSAGE: OnceLock<u32> = OnceLock::new();

fn center_window_message() -> u32 {
    // SAFETY: a constant, NUL-terminated name.
    *CENTER_MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("NoHitch.CenterOnMonitor")) })
}

fn post_center_on_monitor(hwnd: HWND, rect: (i32, i32, i32, i32)) {
    *PENDING_CENTER_RECT.lock().unwrap_or_else(|e| e.into_inner()) = Some(rect);
    let message = center_window_message();
    // SAFETY: a window of this process; posting only queues the message.
    if message == 0 || unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) }.is_err() {
        tracing::warn!("window: could not ask it to center on the chosen monitor");
    }
}

fn center_on_pending_monitor(hwnd: HWND) {
    let Some(rect) = PENDING_CENTER_RECT.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let mut wr = RECT::default();
    // SAFETY: our caller's window on its own thread.
    unsafe {
        if GetWindowRect(hwnd, &mut wr).is_err() {
            return;
        }
        let (x, y) = crate::dxgi::center_rect_on(rect, wr.right - wr.left, wr.bottom - wr.top);
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER);
    }
}

/// Asks `hwnd` once, as the swap chain is made for it, to become borderless
/// over its monitor ([`borderless_at_start`]), or to center on the monitor
/// selected by `LARP_MONITOR` when windowed. Posted, not done here: this is
/// not the window's thread, and moving the window sends it messages its
/// thread must answer while it may be waiting on this one. The window's
/// procedure ([`alt_enter`]) then switches it as Alt+Enter does.
fn start_borderless(hwnd: HWND, picture: (u32, u32)) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ASKED.swap(true, Ordering::Relaxed) {
        return;
    }
    let chosen = crate::dxgi::chosen_output();
    if !borderless_at_start(std::env::var_os("LARP_BORDERLESS").as_deref()) {
        if let Some((_, info)) = chosen {
            post_center_on_monitor(hwnd, info.rect);
        }
        return;
    }
    let (known, screen) = if let Some((_, ref info)) = chosen {
        let s = (info.rect.2 - info.rect.0, info.rect.3 - info.rect.1);
        (s.0 > 0 && s.1 > 0, s)
    } else {
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: reads only; neither call sends the window a message.
        let known = unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor) }.as_bool();
        let m = monitor.rcMonitor;
        (known, (m.right - m.left, m.bottom - m.top))
    };
    if !known || !same_shape(picture, screen) {
        tracing::info!(
            picture = format_args!("{}x{}", picture.0, picture.1),
            monitor = format_args!("{}x{}", screen.0, screen.1),
            "window: stays a window, the monitor's shape is not the picture's (borderless would stretch it); Alt+Enter still covers it"
        );
        if let Some((_, info)) = chosen {
            post_center_on_monitor(hwnd, info.rect);
        }
        return;
    }
    if let Some((_, info)) = chosen {
        *INITIAL_BORDERLESS_RECT.lock().unwrap_or_else(|e| e.into_inner()) = Some(info.rect);
    }
    let message = borderless_message();
    // SAFETY: a window of this process; posting only queues the message.
    if message == 0 || unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) }.is_err() {
        INITIAL_BORDERLESS_RECT.lock().unwrap_or_else(|e| e.into_inner()).take();
        tracing::warn!("window: could not ask it to cover its monitor; Alt+Enter still does");
        return;
    }
    tracing::info!("window: covers its monitor, borderless (Alt+Enter switches back; LARP_BORDERLESS=off keeps it a window)");
}

/// How a window was before [`switch_borderless`] made it cover its monitor.
struct Windowed {
    hwnd: usize,
    style: isize,
    ex_style: isize,
    placement: WINDOWPLACEMENT,
}

// SAFETY: a window's handle as a number and plain values.
unsafe impl Send for Windowed {}

static WINDOWED: Mutex<Option<Windowed>> = Mutex::new(None);

/// Makes `hwnd` a borderless window over the monitor it is on (or the initial
/// `LARP_MONITOR` rect on the first start-borderless switch), or, if it is
/// one, puts back its frame, place and size. On the window's thread.
fn switch_borderless(hwnd: HWND) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    // Not held while the window is moved: that sends it messages.
    let was = WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).take();
    // SAFETY: our caller's window, on its own thread; plain calls on it.
    unsafe {
        if let Some(was) = was.filter(|w| w.hwnd == hwnd.0 as usize) {
            SetWindowLongPtrW(hwnd, GWL_STYLE, was.style);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, was.ex_style);
            let _ = SetWindowPlacement(hwnd, &was.placement);
            // The frame put back is drawn.
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            );
            tracing::debug!("Alt+Enter: the window is back as it was");
            return;
        }
        let initial_rect = INITIAL_BORDERLESS_RECT.lock().unwrap_or_else(|e| e.into_inner()).take();
        let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if GetWindowPlacement(hwnd, &mut placement).is_err() {
            tracing::warn!("Alt+Enter: the window's place or its monitor is not known; the window stays as it is");
            return;
        }
        let m = if let Some((left, top, right, bottom)) = initial_rect {
            RECT { left, top, right, bottom }
        } else {
            let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool() {
                tracing::warn!("Alt+Enter: the window's place or its monitor is not known; the window stays as it is");
                return;
            }
            monitor.rcMonitor
        };
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let frame = WS_OVERLAPPEDWINDOW.0 as isize;
        let edges = (WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE).0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !frame);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !edges);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            m.left,
            m.top,
            m.right - m.left,
            m.bottom - m.top,
            SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
        );
        *WINDOWED.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Windowed { hwnd: hwnd.0 as usize, style, ex_style, placement });
        tracing::debug!(
            left = m.left,
            top = m.top,
            width = m.right - m.left,
            height = m.bottom - m.top,
            "Alt+Enter: the window covers its monitor, without a frame"
        );
    }
}

/// Initial `(x, y)` for the fallback window: the chosen monitor's origin when
/// visible and `LARP_MONITOR` resolved, otherwise `CW_USEDEFAULT`.
fn fallback_window_origin(visible: bool, chosen: Option<&crate::dxgi::OutputInfo>) -> (i32, i32) {
    if visible && let Some(info) = chosen {
        (info.rect.0, info.rect.1)
    } else {
        (CW_USEDEFAULT, CW_USEDEFAULT)
    }
}

fn make_window(width: u32, height: u32, visible: bool) -> windows::core::Result<HWND> {
    const CLASS: PCWSTR = w!("larp");
    let chosen = visible.then(crate::dxgi::chosen_output).flatten();
    let (x, y) = fallback_window_origin(visible, chosen.as_ref().map(|(_, info)| info));
    // SAFETY: registers our class once and creates a window of it.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, false)?;
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("larp"),
            if visible { WS_OVERLAPPEDWINDOW | WS_VISIBLE } else { WS_OVERLAPPEDWINDOW },
            x,
            y,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

fn pump() {
    let mut message = MSG::default();
    // SAFETY: the standard message loop of this thread's window.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Deduplicates one refresh ask `(ptr, address, len)` against `refreshed` and
/// appends the step built by `make_step` into `copies` when newly inserted.
#[inline]
#[allow(clippy::too_many_arguments)]
fn record_refresh_step<T: Clone, S>(
    refreshed: &mut FastSet<(usize, usize, usize)>,
    copies: &mut Vec<S>,
    ptr: usize,
    payload: &T,
    address: usize,
    len: usize,
    ask: Ask,
    make_step: impl FnOnce(T, usize, usize, Ask) -> S,
) {
    let key = (ptr, address, len);
    if refreshed.insert(key) {
        copies.push(make_step(payload.clone(), address, len, ask));
    }
}

#[cfg(test)]
fn record_refresh_steps_many<T: Clone, S>(
    refreshed: &mut FastSet<(usize, usize, usize)>,
    copies: &mut Vec<S>,
    asks: &[(usize, &T, usize, usize, Ask)],
    mut make_step: impl FnMut(T, usize, usize, Ask) -> S,
) {
    if asks.is_empty() {
        return;
    }
    copies.reserve(asks.len());
    refreshed.reserve(asks.len());
    for &(ptr, payload, address, len, ask) in asks {
        record_refresh_step(refreshed, copies, ptr, payload, address, len, ask, &mut make_step);
    }
}

/// Formats the `LARP_FRAME_TIMELINE=1` info line summarizing the heap-buffer
/// pass and submit-time unwatched whole copies. Safe against `frames <= 0.0`
/// (produces zeros rather than NaN/Inf).
#[allow(clippy::too_many_arguments)]
fn format_heap_timeline_line(
    frames: f64,
    picked: f64,
    picked_ms: f64,
    picked_views: f64,
    picked_copies: f64,
    unwatched_whole: [u64; 5],
    heap_unwatched_asked: [u64; 3],
    heap_pass_phase_us: [u64; 4],
) -> String {
    let denom = if frames > 0.0 && frames.is_finite() { frames } else { 0.0 };
    let per_frame = |v: u64| if denom > 0.0 { v as f64 / denom } else { 0.0 };
    let safe = |v: f64| if denom > 0.0 && v.is_finite() { v } else { 0.0 };
    let u = unwatched_whole.map(per_frame);
    let a = heap_unwatched_asked.map(per_frame);
    let p = heap_pass_phase_us.map(|us| per_frame(us) / 1e3);
    let picked = safe(picked);
    let picked_ms = safe(picked_ms);
    let picked_views = safe(picked_views);
    let picked_copies = safe(picked_copies);
    format!(
        "frame timeline: heap pass {picked:.2} passes/frame, walk {picked_ms:.2} ms/frame, {picked_views:.0} views, \
         {picked_copies:.0} copies; unwatched whole copies at submit {:.2} ms/frame {:.1} MB/frame ({:.0} copies), \
         heap-pass share {:.2} ms/frame {:.1} MB/frame (asked {:.1} MB over {:.0} copies, {:.0} skipped by the 1/frame gate); \
         walk phases: events {:.2} ms, slots {:.2} ms, spans {:.2} ms, asks {:.2} ms",
        u[1] / 1e6,
        u[0] / 1_048_576.0,
        u[2],
        u[4] / 1e6,
        u[3] / 1_048_576.0,
        a[0] / 1_048_576.0,
        a[1],
        a[2],
        p[0],
        p[1],
        p[2],
        p[3],
    )
}

/// Formats the `LARP_FRAME_TIMELINE=1` info line summarizing `Host::submit`
/// sub-phases, lock/backpressure waits, and async-worker drain waits. Safe
/// against `frames <= 0.0` or non-finite inputs (produces zeros rather than
/// NaN/Inf).
fn format_submit_phase_line(
    frames: f64,
    snap: &crate::submitphase::Snapshot,
    release_waited_us: [u64; 5],
) -> String {
    use crate::submitphase::{Drainer, SubPhase};
    let denom = if frames > 0.0 && frames.is_finite() { frames } else { 0.0 };
    let ns_ms = |ns: u64| if denom > 0.0 { ns as f64 / 1e6 / denom } else { 0.0 };
    let us_ms = |us: u64| if denom > 0.0 { us as f64 / 1e3 / denom } else { 0.0 };
    let fmt_class = |cls: usize| {
        let p = &snap.phases_ns[cls];
        // `other` is fourteen phases summed: its three largest by name, so a
        // run's log says where that time went.
        let other_top = snap
            .top_other(cls)
            .iter()
            .flatten()
            .map(|&(phase, ns)| format!("{}={:.2}", phase.name(), ns_ms(ns)))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "lock_wait={:.2} write_watch={:.2} shadow_refresh={:.2} snapshots={:.2} heapfeed={:.2} \
             pieces={:.2} textures={:.2} small={:.2} send_plan={:.2} cmd_execute={:.2} other={:.2} \
             other_top=[{other_top}]",
            ns_ms(p[SubPhase::LockWait as usize]),
            ns_ms(p[SubPhase::WriteWatch as usize]),
            ns_ms(p[SubPhase::ShadowRefresh as usize]),
            ns_ms(p[SubPhase::Snapshots as usize]),
            ns_ms(p[SubPhase::HeapFeed as usize]),
            ns_ms(p[SubPhase::PiecesSend as usize]),
            ns_ms(p[SubPhase::TextureSend as usize]),
            ns_ms(p[SubPhase::SmallSend as usize]),
            ns_ms(p[SubPhase::SendPlan as usize]),
            ns_ms(p[SubPhase::CmdExecute as usize]),
            ns_ms(snap.other_ns(cls)),
        )
    };
    let r = release_waited_us.map(us_ms);
    let d = snap.drain_wait_ns.map(ns_ms);
    format!(
        "submit phases (ms/frame): title[{}] worker[{}] | \
         waits: releasing=[q={:.2} p={:.2} f={:.2} h={:.2} w={:.2}] held={:.2} feed_lock={:.2} backpressure={:.2} | \
         drain=[present={:.2} res={:.2} heap={:.2} descheap={:.2} fence={:.2} queue={:.2} settle={:.2} sync={:.2} other={:.2}]",
        fmt_class(0),
        fmt_class(1),
        r[0],
        r[1],
        r[2],
        r[3],
        r[4],
        ns_ms(snap.held_wait_ns),
        ns_ms(snap.feed_lock_wait_ns),
        ns_ms(snap.backpressure_ns),
        d[Drainer::Present as usize],
        d[Drainer::ResourceRelease as usize],
        d[Drainer::HeapRelease as usize],
        d[Drainer::DescHeapRelease as usize],
        d[Drainer::FenceRelease as usize],
        d[Drainer::QueueRelease as usize],
        d[Drainer::Settle as usize],
        d[Drainer::Sync as usize],
        d[Drainer::Other as usize],
    )
}

#[cfg(test)]
mod window_message_tests {
    use super::*;

    const KEY_UP: u32 = 0x0101;
    const F12: usize = 0x7B;

    /// A key the performance overlay took goes no further: the input side
    /// never sees it, and the procedure returns 0 at once. One it did not
    /// take goes on to the input side; Alt+Enter comes before both.
    #[test]
    fn the_overlays_keys_go_no_further() {
        let message: Message = (std::ptr::null_mut(), KEY_UP, F12, 0);
        let input_saw = std::cell::Cell::new(false);
        let input = |_, _, _, _| {
            input_saw.set(true);
            Some(7)
        };
        let taken = before_title_with(message, |_, _, _, _| false, |_, _, _, _| true, input);
        assert_eq!(taken, Some(0), "taken by the overlay");
        assert!(!input_saw.get(), "the input side never saw it");
        let passed = before_title_with(message, |_, _, _, _| false, |_, _, _, _| false, input);
        assert_eq!(passed, Some(7), "the input side's result");
        assert!(input_saw.get());
        let overlay_saw = std::cell::Cell::new(false);
        let alt = before_title_with(
            message,
            |_, _, _, _| true,
            |_, _, _, _| {
                overlay_saw.set(true);
                true
            },
            |_, _, _, _| None,
        );
        assert_eq!(alt, Some(0));
        assert!(!overlay_saw.get(), "Alt+Enter first");
        assert_eq!(before_title_with(message, |_, _, _, _| false, |_, _, _, _| false, |_, _, _, _| None), None);
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n.max(1)
        }
    }

    /// The ranges of a [`Spans`] as a sorted list.
    fn ranges(s: &Spans) -> Vec<(u64, u64)> {
        s.0.iter().map(|(&a, &b)| (a, b)).collect()
    }

    #[test]
    fn spans_join_what_meets_or_touches() {
        let mut s = Spans::default();
        s.add(10, 20);
        s.add(30, 40);
        s.add(50, 60);
        assert_eq!(ranges(&s), vec![(10, 20), (30, 40), (50, 60)]);
        s.add(20, 30);
        assert_eq!(ranges(&s), vec![(10, 40), (50, 60)], "touching both sides");
        s.add(5, 55);
        assert_eq!(ranges(&s), vec![(5, 60)], "over several");
        s.add(0, 1);
        s.add(70, 80);
        assert_eq!(ranges(&s), vec![(0, 1), (5, 60), (70, 80)]);
    }

    #[test]
    fn spans_give_the_gaps_of_a_range() {
        let mut s = Spans::default();
        let gaps = |s: &Spans, from, to| {
            let mut g = Vec::new();
            s.gaps(from, to, |a, b| g.push((a, b)));
            g
        };
        assert_eq!(gaps(&s, 0, 10), vec![(0, 10)]);
        assert_eq!(gaps(&s, 5, 5), vec![]);
        s.add(10, 20);
        s.add(30, 40);
        assert_eq!(gaps(&s, 0, 50), vec![(0, 10), (20, 30), (40, 50)]);
        assert_eq!(gaps(&s, 15, 35), vec![(20, 30)]);
        assert_eq!(gaps(&s, 10, 20), vec![]);
        assert_eq!(gaps(&s, 12, 18), vec![]);
        assert_eq!(gaps(&s, 20, 30), vec![(20, 30)]);
        assert_eq!(gaps(&s, 0, 10), vec![(0, 10)]);
        assert_eq!(gaps(&s, 40, 41), vec![(40, 41)]);
    }

    #[test]
    fn random_spans_hold_what_was_added_and_nothing_else() {
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        for _ in 0..500 {
            let mut s = Spans::default();
            let mut held = [false; 200];
            for _ in 0..rng.below(30) {
                let a = rng.below(190);
                let b = a + 1 + rng.below(199 - a);
                // The gaps before the add are the bytes not held.
                let mut gap = [false; 200];
                s.gaps(a, b, |x, y| (x..y).for_each(|k| gap[k as usize] = true));
                for k in a..b {
                    assert_eq!(gap[k as usize], !held[k as usize], "byte {k} of {a}..{b}");
                }
                s.add(a, b);
                (a..b).for_each(|k| held[k as usize] = true);
            }
            // Apart, not touching, each a run of held bytes.
            let r = ranges(&s);
            for w in r.windows(2) {
                assert!(w[0].1 < w[1].0, "{r:?}");
            }
            for (k, h) in held.iter().enumerate() {
                let inside = r.iter().any(|&(a, b)| (a..b).contains(&(k as u64)));
                assert_eq!(inside, *h, "byte {k}: {r:?}");
            }
        }
    }

    #[test]
    fn copies_apart_and_in_order_are_one_run() {
        let copies = [(1, 0, 16), (1, 16, 16), (1, 64, 8)];
        assert_eq!(copy_runs(&copies), vec![vec![0, 1, 2]]);
        assert_eq!(copy_runs(&copies), copy_runs_any(&copies));
        assert!(copy_runs(&[]).is_empty());
    }

    #[test]
    fn copy_runs_quick_way_agrees_with_the_full_pass() {
        let mut rng = Rng(77);
        for _ in 0..3000 {
            let n = rng.below(12) as usize;
            let sorted = rng.below(2) == 0;
            let mut at = 0;
            let copies: Vec<(usize, u64, u64)> = (0..n)
                .map(|_| {
                    let to = 1 + rng.below(if sorted { 1 } else { 2 }) as usize;
                    let len = rng.below(if sorted { 9 } else { 20 });
                    let place = if sorted { at + rng.below(3) } else { rng.below(40) };
                    at = place + len;
                    (to, place, len)
                })
                .collect();
            assert_eq!(copy_runs(&copies), copy_runs_any(&copies), "{copies:?}");
        }
    }
}

#[cfg(test)]
mod touch_tests {
    use super::*;

    #[test]
    fn a_queue_sent_nothing_has_no_flights_above_any_floor() {
        // The compute queue never sent a list: its fence was never
        // signalled, so a graphics submission finds no compute flight and
        // what its lists touch is not made.
        for floor in [0, 1, 5, u64::MAX] {
            assert!(!flies(0, floor), "floor {floor}");
        }
        // Sent to: flights above what the card ran and the title's floor.
        assert!(flies(3, 2));
        assert!(!flies(3, 3), "the card ran all of it, or the title's waits are past it");
        assert!(!flies(3, 7));
    }

    use crate::queue::Written;
    use crate::queues::{COMPUTE, GRAPHICS};
    use std::sync::Arc;

    /// A list of plain values ([`ListNotes`]), its host copies `Arc<u32>`s:
    /// what it touches besides its shaders' and card copies' ranges, those,
    /// its read-backs and its bottom-of-pipe writes.
    #[derive(Default)]
    struct Fake {
        touched: Vec<Touched>,
        gpu: Vec<(Arc<u32>, usize, usize)>,
        backs: Vec<(usize, [usize; 3])>,
        writes: Vec<(usize, Written, usize)>,
        declared: Vec<(Arc<u32>, usize, usize)>,
        closed: Vec<(Arc<u32>, usize, usize, Arc<u32>)>,
    }

    fn key(copy: &Arc<u32>) -> usize {
        Arc::as_ptr(copy) as usize
    }

    impl ListNotes for Fake {
        type Copy = u32;
        fn touched(&self, mut f: impl FnMut(Touched)) {
            self.touched.iter().for_each(|&t| f(t));
            // A host list gives its shaders' writes among its steps.
            self.gpu.iter().for_each(|(c, a, n)| f(Touched::Write(key(c), *a, a + n)));
        }
        fn gpu_writes(&self, mut f: impl FnMut(&Arc<u32>, usize, usize)) {
            self.gpu.iter().for_each(|(c, a, n)| f(c, *a, *n));
        }
        fn deferred_sent(
            &self,
            gpu: impl FnMut(&Arc<u32>, usize, usize),
            mut back: impl FnMut(usize, [usize; 3]),
            mut write: impl FnMut(usize, Written, usize),
        ) {
            self.gpu_writes(gpu);
            self.backs.iter().for_each(|&(at, shape)| back(at, shape));
            self.writes.iter().for_each(|&(at, what, bytes)| write(at, what, bytes));
        }
        fn card_declared(&self, mut f: impl FnMut(&Arc<u32>, usize, usize)) {
            self.declared.iter().for_each(|(c, a, n)| f(c, *a, *n));
        }
        fn card_closed(&self, mut f: impl FnMut(&Arc<u32>, usize, usize, &Arc<u32>)) {
            self.closed.iter().for_each(|(c, a, n, from)| f(c, *a, *n, from));
        }
    }

    /// A compare in the card's memory reading these host copies.
    struct Card(Vec<usize>);

    impl Compared for Card {
        fn compared(&self) -> impl Iterator<Item = usize> {
            self.0.iter().copied()
        }
    }

    fn host(list: &Fake) -> &Fake {
        list
    }

    #[test]
    fn a_graphics_submission_makes_what_its_lists_touch_while_a_compute_flight_may_run() {
        // A compute flight above the title's floor the card has not
        // finished: made now, for the order behind it.
        assert!(touch_now(GRAPHICS, false, || may_fly_above(5, 2, || 3)));
        assert!(touch_now(GRAPHICS, false, || true));
        // None in the air: not made now (a compute submission makes it
        // later if one comes while this one runs).
        assert!(!touch_now(GRAPHICS, false, || may_fly_above(5, 2, || 5)), "the card ran all of it");
        assert!(!touch_now(GRAPHICS, false, || may_fly_above(5, 5, || 0)), "the title's waits are past it");
        assert!(!touch_now(GRAPHICS, false, || may_fly_above(0, 0, || panic!("the card asked of a queue sent nothing"))));
        // Our own lists: made now (their flight keeps no lists to make it
        // from), without asking after the compute queue.
        assert!(touch_now(GRAPHICS, true, || panic!("asked with lists of ours")));
        // A compute queue submission: always, nothing asked.
        assert!(touch_now(COMPUTE, false, || panic!("asked for a compute submission")));
        assert!(touch_now(COMPUTE, true, || panic!("asked for a compute submission")));
    }

    #[test]
    fn a_queue_may_fly_above_both_the_floor_and_what_the_card_ran() {
        let mut asked = 0;
        assert!(!may_fly_above(0, 0, || {
            asked += 1;
            0
        }));
        assert!(!may_fly_above(4, 4, || {
            asked += 1;
            0
        }));
        assert_eq!(asked, 0, "the card asked where the floor alone settles it");
        assert!(may_fly_above(4, 3, || 0));
        assert!(may_fly_above(4, 1, || 3));
        assert!(!may_fly_above(4, 1, || 4));
        assert!(!may_fly_above(4, 1, || 9));
    }

    /// Three lists for a submission that sends the third, the first and
    /// the third again, as `order` [2, 0, 2]; the second is not sent.
    fn three(a: &Arc<u32>, b: &Arc<u32>, c: &Arc<u32>, d: &Arc<u32>) -> Vec<Fake> {
        vec![
            Fake {
                touched: vec![Touched::Texture(0x100, false), Touched::Read(key(a), 0, 16), Touched::Held(0x500), Touched::Step(key(d), 0, 4)],
                gpu: vec![(a.clone(), 16, 8)],
                declared: vec![(b.clone(), 0, 4)],
                closed: vec![(c.clone(), 32, 8, a.clone())],
                ..Fake::default()
            },
            Fake {
                touched: vec![Touched::Texture(0x200, true), Touched::Held(0x600)],
                gpu: vec![(d.clone(), 0, 8)],
                ..Fake::default()
            },
            Fake {
                touched: vec![Touched::Texture(0x100, true), Touched::Read(key(a), 8, 24)],
                gpu: vec![(a.clone(), 24, 8)],
                ..Fake::default()
            },
        ]
    }

    #[test]
    fn what_lists_touch_made_later_is_what_it_was_at_the_submission() {
        let (a, b, c, d) = (Arc::new(1), Arc::new(2), Arc::new(3), Arc::new(4));
        let lists = three(&a, &b, &c, &d);
        let order = [2, 0, 2];
        let card = Card(vec![0x700]);
        let noted = || PreludeNotes { moves: vec![0x300], read: vec![0x800] };
        // Made at the submission, of its lists as it sends them.
        let now = Touches::new(noted(), 42);
        let eager = now.get(&in_order(&lists, &order, host), Some(&card));
        // Not made then: made by a later compute submission, from what the
        // flight keeps.
        let later = Touches::new(noted(), 42);
        assert!(later.made.get().is_none(), "nothing made before it is asked for");
        let deferred = touched_later(Some(&later), &lists, &order, host, Some(&card)).expect("a flight with its Touches");
        assert_eq!(deferred, eager);
        // And what both are: of the lists sent only, the compare's copies,
        // the notes and the fence value.
        let ranges = |v: Vec<(usize, Vec<(usize, usize)>)>| v.into_iter().collect::<FastMap<_, _>>();
        let expected = Touch {
            textures: [(0x100, TexUse { write: true, bracket: false }), (0x300, TexUse { write: false, bracket: true })].into_iter().collect(),
            reads: ranges(vec![(key(&a), vec![(0, 24)])]),
            writes: ranges(vec![(key(&a), vec![(16, 32)]), (key(&b), vec![(0, 4)]), (key(&c), vec![(32, 40)])]),
            steps: ranges(vec![(key(&a), vec![(32, 40)]), (key(&d), vec![(0, 4)])]),
            held: [0x500].into_iter().collect(),
            card: [0x700].into_iter().collect(),
            fills: [0x800].into_iter().collect(),
            from: 42,
        };
        assert_eq!(*deferred, expected);
        // Made once: asked again, the same one, whatever the lists now.
        assert!(std::ptr::eq(touched_later(Some(&later), &[], &[], host, None::<&Card>).unwrap(), deferred));
        // Made at the submission: given back as it was, not made again.
        assert!(std::ptr::eq(touched_later(Some(&now), &[], &[], host, None::<&Card>).unwrap(), eager));
        // A flight that keeps none: none.
        assert!(touched_later(None, &lists, &order, host, Some(&card)).is_none());
    }

    #[test]
    fn sent_ranges_keep_each_lists_shader_writes_before_its_card_copies_and_writes_by_group() {
        let (a, b, c) = (Arc::new(1), Arc::new(2), Arc::new(3));
        let first = Fake {
            gpu: vec![(a.clone(), 0, 16), (b.clone(), 0, 8)],
            declared: vec![(a.clone(), 64, 16)],
            // A read-back of 4 rows of 16 bytes 256 apart, and one of none.
            backs: vec![(0x1000, [16, 4, 256]), (0x9000, [0, 4, 256])],
            writes: vec![(0x50, Written::Value(1), 8)],
            closed: vec![(c.clone(), 0, 8, a.clone())],
            ..Fake::default()
        };
        let second = Fake {
            gpu: vec![(a.clone(), 32, 16)],
            // The second declared before: once.
            declared: vec![(b.clone(), 8, 8), (a.clone(), 0, 16)],
            writes: vec![(0x60, Written::Value(2), 8)],
            closed: vec![(c.clone(), 0, 8, a.clone()), (c.clone(), 16, 8, b.clone())],
            ..Fake::default()
        };
        // Past `groups_of`'s end: no group, none of its writes.
        let third = Fake { writes: vec![(0x70, Written::Value(3), 8)], ..Fake::default() };
        let runs = [&first, &second, &third];
        // The first list's group has a mark; the second's has none (the
        // last group: the fence).
        let sent = sent_ranges(&runs, &[0, 1], &[7], 9);
        let by_copy = |v: &[Declared<u32>]| v.iter().map(|(s, r)| (**s, r.clone())).collect::<Vec<_>>();
        assert_eq!(
            by_copy(&sent.back),
            vec![(1, vec![(0, 16), (64, 80), (32, 48)]), (2, vec![(0, 8), (8, 16)])],
            "each list's shaders' writes, then its card copies', list by list"
        );
        assert_eq!(by_copy(&sent.back), by_copy(&declared_writes(&runs)), "as declared_writes gathers them");
        assert_eq!(
            sent.closed.iter().map(|(s, r, f)| (**s, r.clone(), **f)).collect::<Vec<_>>(),
            vec![(3, vec![(0, 8)], 1), (3, vec![(16, 24)], 2)]
        );
        assert_eq!(sent.backs, vec![(0x1000, 0x1000 + 3 * 256 + 16)]);
        let value = |w: Written| match w {
            Written::Value(v) => v,
            _ => u64::MAX,
        };
        assert_eq!(
            sent.writes.iter().map(|&(at, what, bytes, mark)| (at, value(what), bytes, mark)).collect::<Vec<_>>(),
            vec![(0x50, 1, 8, 7), (0x60, 2, 8, 9)],
            "each write marked by its list's group, the last group's by the fence"
        );
    }
}

#[cfg(test)]
mod late_signal_tests {
    use super::*;
    use crate::object::{S_OK, This};

    /// A fence's release through its table (slot 2): its references left.
    fn release_fence(f: This) -> u32 {
        // SAFETY: a live fence of ours.
        unsafe {
            let vtbl = *(f as *const *const *const ());
            let rel: extern "system" fn(This) -> u32 = std::mem::transmute(*vtbl.add(2));
            rel(f)
        }
    }

    #[test]
    fn a_signal_behind_the_flights_keeps_its_fence_alive() {
        let mut f: This = std::ptr::null_mut();
        assert_eq!(crate::fence::create(std::ptr::null_mut(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut f), S_OK);
        // A line of its own (not the shared one), with a settle under way:
        // the signal goes behind it.
        let mut line = Line {
            line: Vec::new(),
            written: Vec::new(),
            by_copy: Vec::new(),
            lists: 0,
            settling: true,
            poke: false,
            landed: Vec::new(),
            in_hand: Vec::new(),
        };
        assert!(signal_behind(&mut line, f as usize, 5));
        // The title's reference, the line's, and one the test keeps so the
        // fence is never read freed.
        assert_eq!(crate::object::add_ref(f), 3, "a signal behind the flights does not keep its fence");
        // The title lets go first: the fence stays for the signal.
        assert_eq!(release_fence(f), 2);
        // Landed (or dropped): the line lets go of its reference.
        line.line.clear();
        assert_eq!(release_fence(f), 0);
    }
}

#[cfg(test)]
mod present_tests {
    use super::*;
    use larp_core::telemetry::{
        DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR,
        DXGI_ERROR_INVALID_CALL, DXGI_STATUS_OCCLUDED,
    };

    #[test]
    fn the_picture_starts_borderless_unless_asked_windowed() {
        use std::ffi::OsStr;
        assert!(borderless_at_start(None));
        assert!(borderless_at_start(Some(OsStr::new(""))));
        assert!(borderless_at_start(Some(OsStr::new("on"))));
        assert!(borderless_at_start(Some(OsStr::new("1"))));
        for off in ["off", "OFF", "0", "false", "windowed", " Windowed "] {
            assert!(!borderless_at_start(Some(OsStr::new(off))), "{off}");
        }
    }

    #[test]
    fn borderless_only_where_the_picture_is_not_stretched() {
        assert!(same_shape((2560, 1440), (2560, 1440)));
        assert!(same_shape((2560, 1440), (3840, 2160)));
        assert!(same_shape((1664, 936), (1920, 1080)));
        assert!(same_shape((1366, 768), (1920, 1080)), "1366x768 is within 1% of 16:9");
        assert!(!same_shape((2560, 1440), (3440, 1440)), "21:9");
        assert!(!same_shape((1920, 1080), (1920, 1200)), "16:10");
        assert!(!same_shape((2560, 1440), (0, 0)));
    }

    #[test]
    fn vsync_plan_flags_enforce_no_tearing_when_interval_nonzero() {
        for vsync in [
            crate::dxgi::VsyncMode::Auto,
            crate::dxgi::VsyncMode::Off,
            crate::dxgi::VsyncMode::On,
            crate::dxgi::VsyncMode::Half,
        ] {
            for tearing in [false, true] {
                for gen_kind in [
                    crate::dxgi::GeneratorKind::None,
                    crate::dxgi::GeneratorKind::Fsr,
                    crate::dxgi::GeneratorKind::Dlss,
                ] {
                    let plan = crate::dxgi::present_plan(vsync, tearing, gen_kind);
                    let flags = plan_present_flags(plan);
                    if plan.interval > 0 {
                        assert_eq!(flags, DXGI_PRESENT(0));
                    } else if plan.allow_tearing {
                        assert_eq!(flags, DXGI_PRESENT_ALLOW_TEARING);
                    } else {
                        assert_eq!(flags, DXGI_PRESENT(0));
                    }
                }
            }
        }
    }

    #[test]
    fn output_origin_for_fallback_window_uses_chosen_monitor_when_visible() {
        let info = crate::dxgi::OutputInfo {
            name: r"\\.\DISPLAY2".to_owned(),
            rect: (1920, -100, 3840, 980),
            primary: false,
        };
        assert_eq!(fallback_window_origin(true, Some(&info)), (1920, -100));
        assert_eq!(fallback_window_origin(false, Some(&info)), (CW_USEDEFAULT, CW_USEDEFAULT));
        assert_eq!(fallback_window_origin(true, None), (CW_USEDEFAULT, CW_USEDEFAULT));
    }

    #[test]
    fn present_results_are_classified() {
        assert_eq!(classify_present(0, true), PresentOutcome::Shown);
        assert_eq!(classify_present(DXGI_STATUS_OCCLUDED, true), PresentOutcome::Occluded);
        for hr in [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR] {
            assert_eq!(classify_present(hr, true), PresentOutcome::DeviceLost, "{hr:#x}");
            // A lost device names it even with the window gone.
            assert_eq!(classify_present(hr, false), PresentOutcome::DeviceLost, "{hr:#x}");
        }
        // A gone window, whatever the present said.
        assert_eq!(classify_present(0, false), PresentOutcome::WindowGone);
        assert_eq!(classify_present(DXGI_STATUS_OCCLUDED, false), PresentOutcome::WindowGone);
        assert_eq!(classify_present(DXGI_ERROR_INVALID_CALL, false), PresentOutcome::WindowGone);
        // Other failures, and other success codes.
        assert_eq!(classify_present(DXGI_ERROR_INVALID_CALL, true), PresentOutcome::Failed);
        assert_eq!(classify_present(0x8007_000E, true), PresentOutcome::Failed);
        assert_eq!(classify_present(0x087A_0002, true), PresentOutcome::Shown);
    }

    #[test]
    fn occlusion_tests_until_shown_and_gone_or_lost_is_final() {
        use PresentOutcome::*;
        assert_eq!(gate_for(STATE_SHOWN), PresentGate::Present);
        assert_eq!(gate_for(STATE_OCCLUDED), PresentGate::Test);
        assert_eq!(gate_for(STATE_WINDOW_GONE), PresentGate::Skip);
        assert_eq!(gate_for(STATE_DEVICE_LOST), PresentGate::Skip);
        // Occluded: tests until a test would show, then real presents again.
        let s = next_state(STATE_SHOWN, Occluded);
        assert_eq!(gate_for(s), PresentGate::Test);
        let s = next_state(s, Occluded);
        assert_eq!(s, STATE_OCCLUDED);
        assert_eq!(next_state(s, Shown), STATE_SHOWN);
        // A plain failure changes nothing.
        assert_eq!(next_state(STATE_SHOWN, Failed), STATE_SHOWN);
        assert_eq!(next_state(STATE_OCCLUDED, Failed), STATE_OCCLUDED);
        // Gone and lost stay, whatever comes after (no present is made).
        for end in [STATE_WINDOW_GONE, STATE_DEVICE_LOST] {
            for o in [Shown, Occluded, Failed, WindowGone, DeviceLost] {
                assert_eq!(next_state(end, o), end);
            }
        }
        assert_eq!(next_state(STATE_OCCLUDED, WindowGone), STATE_WINDOW_GONE);
        assert_eq!(next_state(STATE_SHOWN, DeviceLost), STATE_DEVICE_LOST);
    }

    #[test]
    fn a_dead_window_skips_the_present_and_changes_state_once() {
        use std::sync::atomic::AtomicU8;
        let state = AtomicU8::new(STATE_SHOWN);
        let mut gone = 0;
        // Alive: a real present.
        assert_eq!(gate_checked(&state, true, |_| gone += 1), PresentGate::Present);
        // Gone (IsWindow false) before any GPU work: skipped, the change made once.
        assert_eq!(gate_checked(&state, false, |_| gone += 1), PresentGate::Skip);
        assert_eq!(gate_checked(&state, false, |_| gone += 1), PresentGate::Skip);
        assert_eq!(gate_checked(&state, true, |_| gone += 1), PresentGate::Skip);
        assert_eq!((state.load(Ordering::Relaxed), gone), (STATE_WINDOW_GONE, 1));
        // A lost device is final too: a gone window never clobbers it.
        let state = AtomicU8::new(STATE_DEVICE_LOST);
        assert_eq!(gate_checked(&state, false, |_| panic!("no change from lost")), PresentGate::Skip);
        assert_eq!(state.load(Ordering::Relaxed), STATE_DEVICE_LOST);
        assert_eq!(advance_state(&state, PresentOutcome::Shown), None);
    }

    #[test]
    fn final_states_change_once_under_racing_threads() {
        use std::sync::atomic::{AtomicU8, AtomicUsize};
        static STATE: AtomicU8 = AtomicU8::new(STATE_OCCLUDED);
        static WINNERS: AtomicUsize = AtomicUsize::new(0);
        let threads: Vec<_> = (0..16)
            .map(|k| {
                std::thread::spawn(move || {
                    let outcome = if k % 2 == 0 { PresentOutcome::WindowGone } else { PresentOutcome::Shown };
                    for _ in 0..1000 {
                        if let Some((_, after)) = advance_state(&STATE, outcome) {
                            if after >= STATE_WINDOW_GONE {
                                WINNERS.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(STATE.load(Ordering::Relaxed), STATE_WINDOW_GONE);
        assert_eq!(WINNERS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn occlusion_backs_off_and_shows_again_on_s_ok() {
        use std::sync::atomic::AtomicU8;
        let state = AtomicU8::new(STATE_SHOWN);
        // A real present comes back occluded: tests only from then on.
        assert_eq!(advance_state(&state, classify_present(larp_core::telemetry::DXGI_STATUS_OCCLUDED, true)), Some((STATE_SHOWN, STATE_OCCLUDED)));
        assert_eq!(gate_checked(&state, true, |_| unreachable!()), PresentGate::Test);
        // A test still occluded: the caller backs off (no spinning).
        assert_eq!(advance_state(&state, classify_present(larp_core::telemetry::DXGI_STATUS_OCCLUDED, true)), None);
        assert_eq!(occluded_backoff(state.load(Ordering::Relaxed)), Some(OCCLUDED_BACKOFF));
        assert!(OCCLUDED_BACKOFF >= std::time::Duration::from_millis(20));
        // A test returns S_OK: shown again, no back-off, real presents.
        assert_eq!(advance_state(&state, classify_present(0, true)), Some((STATE_OCCLUDED, STATE_SHOWN)));
        assert_eq!(occluded_backoff(state.load(Ordering::Relaxed)), None);
        assert_eq!(gate_checked(&state, true, |_| unreachable!()), PresentGate::Present);
    }

    #[test]
    fn swap_chain_uses_three_buffers_with_streamline_and_two_without() {
        assert_eq!(swap_chain_buffer_count(true), 3);
        assert_eq!(swap_chain_buffer_count(false), 2);
    }

    #[test]
    fn the_window_gone_callback_runs_once() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        let ran = AtomicBool::new(false);
        let calls = AtomicUsize::new(0);
        let hit = || {
            calls.fetch_add(1, Ordering::Relaxed);
        };
        assert!(run_once(&ran, hit));
        assert!(!run_once(&ran, hit));
        assert!(!run_once(&ran, hit));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn closing_the_layers_window_ends_its_message_loop() {
        // A hidden window of ours on a thread of its own, as `window` makes
        // one (hidden: a test takes no focus). A WM_CLOSE from elsewhere
        // must destroy it and end the thread's loop, not leave it waiting.
        let (sender, receiver) = std::sync::mpsc::channel();
        let (ended, ended_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let hwnd = make_window(64, 64, false).expect("a window");
            sender.send(hwnd.0 as usize).unwrap();
            pump();
            ended.send(hwnd.0 as usize).unwrap();
        });
        let hwnd = HWND(receiver.recv().unwrap() as *mut _);
        // SAFETY: a window of ours; plain calls.
        unsafe {
            assert!(IsWindow(Some(hwnd)).as_bool());
            PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
        }
        let gone = ended_rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(gone.ok(), Some(hwnd.0 as usize), "the window's loop did not end");
        // SAFETY: a plain query.
        assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
        // Not the shown window (none is made here).
        assert!(!is_shown_window(hwnd.0));
        assert!(!is_shown_window(std::ptr::null_mut()));
    }

    /// The frame line says, per frame, the work that held frames in a
    /// world's first minute: textures read and detiled for submissions,
    /// and draws or dispatches waiting for their pipeline on the title's
    /// threads (with the pipelines those threads made), and those dropped
    /// with it not made apart.
    #[test]
    fn the_frame_line_says_the_heavy_work_per_frame() {
        let text = heavy_work(2.0, [10, 40_000_000, 1_500_000], [6, 900_000, 4, 10]);
        assert!(text.contains("textures detiled for submissions 5.0 (20.0 MB, 750.0 ms)"), "{text}");
        let stood = "draws and dispatches waiting for their pipeline 3.0 (450.0 ms, 2.0 made on title threads), \
                     dropped with it not made 5.0";
        assert!(text.contains(stood), "{text}");
        // No frame counted: per frame is the count itself, never a division by 0.
        let none = heavy_work(0.0, [1, 0, 0], [0; 4]);
        assert!(none.contains("textures detiled for submissions 1.0 (0.0 MB, 0.0 ms)"), "{none}");
    }
}

#[cfg(test)]
mod per_draw_tests {
    use super::*;

    #[test]
    fn scratch_fits_on_its_alignment() {
        // Constants (256 bytes, D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT)
        // and tables' lists (16 bytes, D3D12_RAW_UAV_SRV_BYTE_ALIGNMENT).
        assert_eq!(scratch_fit(0, 256, SCRATCH_ALIGN, 1024), Some((0, 256)));
        assert_eq!(scratch_fit(16, 256, SCRATCH_ALIGN, 1024), Some((256, 512)));
        assert_eq!(scratch_fit(272, 32, LIST_ALIGN, 1024), Some((272, 304)));
        assert_eq!(scratch_fit(260, 32, LIST_ALIGN, 1024), Some((272, 304)));
        // Exactly full, and one byte over.
        assert_eq!(scratch_fit(768, 256, SCRATCH_ALIGN, 1024), Some((768, 1024)));
        assert_eq!(scratch_fit(769, 256, SCRATCH_ALIGN, 1024), None);
        assert_eq!(scratch_fit(1008, 32, LIST_ALIGN, 1024), None);
        assert_eq!(scratch_fit(u64::MAX - 8, 32, LIST_ALIGN, u64::MAX), None);
    }

    #[test]
    fn scratch_lengths_round_to_their_alignment() {
        assert_eq!(scratch_len(0, SCRATCH_ALIGN), 256);
        assert_eq!(scratch_len(40, SCRATCH_ALIGN), 256);
        assert_eq!(scratch_len(257, SCRATCH_ALIGN), 512);
        assert_eq!(scratch_len(0, LIST_ALIGN), 16);
        assert_eq!(scratch_len(40, LIST_ALIGN), 48);
        assert_eq!(scratch_len(48, LIST_ALIGN), 48);
    }

    #[test]
    fn mixed_scratch_keeps_every_constant_on_256_bytes() {
        // Lists and constants taken in turn from one chunk: every constant's
        // offset is on 256 bytes, every list's on 16, and none overlap.
        let size = SCRATCH_FIRST;
        let mut used = 0;
        let mut taken: Vec<(u64, u64)> = Vec::new();
        for n in 0..200u64 {
            let (align, len) = if n % 3 == 0 { (SCRATCH_ALIGN, 40 + n) } else { (LIST_ALIGN, 4 * (1 + n % 29)) };
            let len = scratch_len(len, align);
            let Some((at, end)) = scratch_fit(used, len, align, size) else { break };
            assert!(at.is_multiple_of(align), "{at} on {align}");
            assert!(taken.iter().all(|&(a, b)| end <= a || at >= b), "{at}..{end} overlaps");
            taken.push((at, end));
            used = end;
        }
        assert!(taken.len() > 100);
    }

    #[test]
    fn lists_take_less_scratch_than_on_256_bytes() {
        // A table of 10 entries: 40 bytes of words.
        assert_eq!(scratch_len(40, LIST_ALIGN), 48);
        assert!(scratch_len(40, LIST_ALIGN) * 5 <= scratch_len(40, SCRATCH_ALIGN));
    }

    #[test]
    fn the_fed_heaps_copy_has_a_place_of_its_own() {
        assert_eq!(held_place(0x1000, true), HELD_LATELY);
        assert_eq!(held_place(0x2_0000_0040, true), HELD_LATELY);
        for copy in (0..4096usize).map(|k| 0x1_0000_0000 + 64 * k) {
            let at = held_place(copy, false);
            assert!(at < HELD_LATELY, "{copy:#x} at {at}");
            assert_eq!(at, (copy >> 6) % HELD_LATELY);
        }
    }

    #[test]
    fn a_constant_after_a_list_in_one_chunk_is_still_on_256_bytes() {
        // [`HostList::scratch_at`]'s own placement: a chunk pushed where
        // none has room, then asked again, as it does with a chunk taken.
        let (mut chunks, mut current, mut used) = (Vec::<((), u64)>::new(), 0, 0);
        let mut take = |len: u64, align: u64| {
            let len = scratch_len(len, align);
            match scratch_place(&chunks, &mut current, &mut used, len, align) {
                Ok(found) => found,
                Err(size) => {
                    chunks.push(((), size));
                    scratch_place(&chunks, &mut current, &mut used, len, align).expect("an empty chunk")
                }
            }
        };
        // A table of 10 entries: 40 bytes of words, 48 taken on 16.
        assert_eq!(take(40, LIST_ALIGN), (0, 0));
        // A constant buffer view's constants next: on 256, not at 48.
        assert_eq!(take(40, SCRATCH_ALIGN), (0, 256));
        assert_eq!(take(40, LIST_ALIGN), (0, 512));
        // A root view's bytes, as `HostList::scratch_view` asks.
        assert_eq!(take(100, SCRATCH_ALIGN), (0, 768));
        // The first chunk filled to 48 bytes short of its end by a list:
        // the next constant goes to the start of a new chunk.
        assert_eq!(take(SCRATCH_FIRST - 1024 - 48, LIST_ALIGN), (0, 1024));
        assert_eq!(take(40, SCRATCH_ALIGN), (1, 0));
        assert_eq!(chunks.iter().map(|c| c.1).collect::<Vec<_>>(), [SCRATCH_FIRST, SCRATCH_CHUNK]);
    }

    #[test]
    fn own_use_and_own_back_preserve_true_rest_state_and_route_graphics_states_to_direct() {
        const SHADER_READ: u32 = 0x40 | 0x80; // NON_PIXEL_SHADER_RESOURCE | PIXEL_SHADER_RESOURCE = 0xC0
        const LOADED_REST: u32 = SHADER_READ | 0x800; // SHADER_READ | COPY_SOURCE = 0x8C0
        const UNORDERED_ACCESS: u32 = 0x8;
        const NON_PIXEL_SRV: u32 = 0x40;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;

        // 1. Resting state 0xC0 (with PIXEL_SHADER_RESOURCE) on COMPUTE must NOT mask StateBefore to 0x40!
        assert_eq!(
            plan_own_use(SHADER_READ, None, COPY_DEST, true),
            OwnUsePlan::NeedsDirect { before: SHADER_READ, after: COPY_DEST },
            "compute own_use on 0xC0 rest must preserve true StateBefore=0xC0 and require DIRECT"
        );
        // Even reading a 0xC0 / 0x8C0 legacy-state texture on COMPUTE must stay off compute lists (D3D12 forbids PSR on COMPUTE).
        assert_eq!(
            plan_own_use(SHADER_READ, None, NON_PIXEL_SRV, true),
            OwnUsePlan::NeedsDirect { before: SHADER_READ, after: SHADER_READ }
        );
        assert_eq!(
            plan_own_use(LOADED_REST, None, COPY_SOURCE, true),
            OwnUsePlan::NeedsDirect { before: LOADED_REST, after: LOADED_REST }
        );

        // 2. own_back must NEVER strip PIXEL_SHADER_RESOURCE from the true resting state!
        assert_eq!(
            plan_own_back(SHADER_READ, COPY_DEST, true),
            OwnUsePlan::NeedsDirect { before: COPY_DEST, after: SHADER_READ }
        );
        assert_eq!(
            plan_own_back(SHADER_READ, COPY_DEST, false),
            OwnUsePlan::Transition { before: COPY_DEST, after: SHADER_READ }
        );

        // 3. On DIRECT, true 0xC0 -> COPY_DEST -> 0xC0 transitions run cleanly.
        assert_eq!(
            plan_own_use(SHADER_READ, None, COPY_DEST, false),
            OwnUsePlan::Transition { before: SHADER_READ, after: COPY_DEST }
        );
        assert_eq!(
            plan_own_use(SHADER_READ, None, NON_PIXEL_SRV, false),
            OwnUsePlan::NoOp
        );

        // 4. Compute-safe own texture (e.g. depth colour twin resting in UNORDERED_ACCESS 0x8)
        //    transitions cleanly on COMPUTE without needing DIRECT.
        assert_eq!(
            plan_own_use(UNORDERED_ACCESS, None, COPY_DEST, true),
            OwnUsePlan::Transition { before: UNORDERED_ACCESS, after: COPY_DEST }
        );
        assert_eq!(
            plan_own_use(UNORDERED_ACCESS, Some(COPY_DEST), UNORDERED_ACCESS, true),
            OwnUsePlan::Transition { before: COPY_DEST, after: UNORDERED_ACCESS }
        );
        assert_eq!(
            plan_own_use(UNORDERED_ACCESS, None, NON_PIXEL_SRV, true),
            OwnUsePlan::Transition { before: UNORDERED_ACCESS, after: NON_PIXEL_SRV }
        );
        assert_eq!(
            plan_own_back(UNORDERED_ACCESS, NON_PIXEL_SRV, true),
            OwnUsePlan::Transition { before: NON_PIXEL_SRV, after: UNORDERED_ACCESS }
        );
        // Requesting PIXEL_SHADER_RESOURCE (0x80) on a UAV twin on COMPUTE requires DIRECT.
        assert_eq!(
            plan_own_use(UNORDERED_ACCESS, None, 0x80, true),
            OwnUsePlan::NeedsDirect { before: UNORDERED_ACCESS, after: 0x80 }
        );
    }

    #[test]
    fn partition_runs_by_queue_separates_compute_and_promoted_direct_lists() {
        use crate::queues::{COMPUTE, GRAPHICS};
        // Pure compute batch on a true compute queue stays a single COMPUTE submission.
        assert_eq!(partition_runs_by_queue(COMPUTE, true, &[true, true]), vec![(COMPUTE, 0..2)]);
        // Compute list promoted to DIRECT before any work runs as a single GRAPHICS submission.
        assert_eq!(partition_runs_by_queue(COMPUTE, true, &[false]), vec![(GRAPHICS, 0..1)]);
        // Mid-recording promotion [COMPUTE, DIRECT, COMPUTE] splits into 3 ordered segments.
        assert_eq!(
            partition_runs_by_queue(COMPUTE, true, &[true, false, false, true]),
            vec![(COMPUTE, 0..1), (GRAPHICS, 1..3), (COMPUTE, 3..4)]
        );
        // With LARP_COMPUTE_DIRECT=1 (compute_is_compute = false), direct lists stay on requested_queue.
        assert_eq!(partition_runs_by_queue(COMPUTE, false, &[false, false]), vec![(COMPUTE, 0..2)]);
        assert_eq!(partition_runs_by_queue(GRAPHICS, false, &[false, false]), vec![(GRAPHICS, 0..2)]);
        // Synchronous execute with mixed lists separates COMPUTE and GRAPHICS properly.
        assert_eq!(
            partition_runs_by_queue(GRAPHICS, true, &[true, false]),
            vec![(COMPUTE, 0..1), (GRAPHICS, 1..2)]
        );
    }

    #[test]
    fn background_thread_hook_prefers_background_and_falls_back_to_frame() {
        fn frame_fn() {}
        fn bg_fn() {}
        assert_eq!(
            select_background_hook(Some(bg_fn), Some(frame_fn)).map(|f| f as *const () as usize),
            Some(bg_fn as *const () as usize)
        );
        assert_eq!(
            select_background_hook(None, Some(frame_fn)).map(|f| f as *const () as usize),
            Some(frame_fn as *const () as usize)
        );
        assert!(select_background_hook(None, None).is_none());
    }

    #[test]
    fn buffer_copy_routing_respects_env_override_queue_and_compute_state() {
        use crate::queues::{COMPUTE, GRAPHICS};
        use std::ffi::OsStr;

        // Env parser: the legacy copy-queue path is the default until the inline
        // path has a live play-test; only "0" turns the inline path on.
        assert!(parse_heap_copy_queue(None));
        assert!(parse_heap_copy_queue(Some(OsStr::new(""))));
        assert!(!parse_heap_copy_queue(Some(OsStr::new("0"))));
        assert!(parse_heap_copy_queue(Some(OsStr::new("1"))));

        // Default (not forced) on GRAPHICS:
        // - late + no compute ever used => InlineBatch (prepended directly into lists)
        assert_eq!(route_buffer_copies(false, GRAPHICS, true, false), BufferCopyRoute::InlineBatch);
        // - sync (!late) + no compute ever used => InlineBeforeSends (preserves timing() firsts slices)
        assert_eq!(route_buffer_copies(false, GRAPHICS, false, false), BufferCopyRoute::InlineBeforeSends);
        // - once compute is in use => CopyQueue on GRAPHICS too (single writer, no async-compute stall)
        assert_eq!(route_buffer_copies(false, GRAPHICS, true, true), BufferCopyRoute::CopyQueue);
        assert_eq!(route_buffer_copies(false, GRAPHICS, false, true), BufferCopyRoute::CopyQueue);

        // COMPUTE queue always uses CopyQueue so compute does not stall on GRAPHICS.
        assert_eq!(route_buffer_copies(false, COMPUTE, true, false), BufferCopyRoute::CopyQueue);
        assert_eq!(route_buffer_copies(false, COMPUTE, true, true), BufferCopyRoute::CopyQueue);

        // LARP_HEAP_COPY_QUEUE=1 always forces CopyQueue on every queue.
        assert_eq!(route_buffer_copies(true, GRAPHICS, true, false), BufferCopyRoute::CopyQueue);
        assert_eq!(route_buffer_copies(true, GRAPHICS, true, true), BufferCopyRoute::CopyQueue);
        assert_eq!(route_buffer_copies(true, GRAPHICS, false, false), BufferCopyRoute::CopyQueue);
        assert_eq!(route_buffer_copies(true, COMPUTE, true, true), BufferCopyRoute::CopyQueue);
    }

    #[test]
    fn object_send_routing_batches_into_lists_when_graphics_late_without_compute() {
        use crate::queues::{COMPUTE, GRAPHICS};

        assert_eq!(route_object_send(false, GRAPHICS, true, false), ObjectSendRoute::BatchIntoLists);
        assert_eq!(route_object_send(false, GRAPHICS, true, true), ObjectSendRoute::SubmitBeforeSends);
        assert_eq!(route_object_send(false, GRAPHICS, false, false), ObjectSendRoute::SubmitBeforeSends);
        assert_eq!(route_object_send(false, COMPUTE, true, false), ObjectSendRoute::SubmitBeforeSends);
        assert_eq!(route_object_send(false, COMPUTE, true, true), ObjectSendRoute::SubmitBeforeSends);
    }

    #[test]
    fn probe_44_inline_copies_must_submit_before_card_before() {
        // Finding 1 (CRITICAL): when CARD_COPIES exist in card_before, inline
        // buffer copies (small_send / heapfeed::send) MUST execute on GRAPHICS
        // BEFORE card_before runs — for BOTH InlineBatch and InlineBeforeSends —
        // so CARD_COPIES never read stale bytes or get overwritten later.
        for (copy_route, object_route) in [
            (BufferCopyRoute::InlineBatch, ObjectSendRoute::BatchIntoLists),
            (BufferCopyRoute::InlineBeforeSends, ObjectSendRoute::SubmitBeforeSends),
        ] {
            let steps = plan_submit_sends(SubmitSendPlanInput {
                copy_route,
                object_route,
                has_inline_copies: true,
                has_card_copies: true,
                has_pending_objects: true,
            });
            let inline_pos = steps
                .iter()
                .position(|&s| s == SubmitSendStep::SubmitInlineCopiesAhead)
                .expect("inline copies must submit ahead of card_before when CARD_COPIES exist");
            let card_pos = steps
                .iter()
                .position(|&s| s == SubmitSendStep::CardBefore)
                .expect("card_before step must be planned");
            assert!(
                inline_pos < card_pos,
                "inline copies ({inline_pos}) must submit before card_before ({card_pos}) for {copy_route:?}: {steps:?}"
            );
            assert!(
                !steps.contains(&SubmitSendStep::BatchInlineCopiesIntoLists),
                "inline copies must not also be deferred into lists after card_before: {steps:?}"
            );
        }

        // Hot path without CARD_COPIES: InlineBatch still batches into lists.
        let hot = plan_submit_sends(SubmitSendPlanInput {
            copy_route: BufferCopyRoute::InlineBatch,
            object_route: ObjectSendRoute::BatchIntoLists,
            has_inline_copies: true,
            has_card_copies: false,
            has_pending_objects: true,
        });
        assert!(hot.contains(&SubmitSendStep::BatchInlineCopiesIntoLists), "hot path should keep InlineBatch: {hot:?}");
        assert!(!hot.contains(&SubmitSendStep::SubmitInlineCopiesAhead));
    }

    #[test]
    fn probe_44_mixed_graphics_inline_and_compute_copy_queue_must_order_fed_heap_writes() {
        use crate::queues::{COMPUTE, GRAPHICS};

        // Finding 2 (CRITICAL): once compute_ever_used is true, BOTH GRAPHICS and
        // COMPUTE must use one writer per destination (CopyQueue), never mixing
        // graphics-inline writes with copy_queue writes.
        for late in [true, false] {
            let gfx = route_buffer_copies(false, GRAPHICS, late, true);
            let cmp = route_buffer_copies(false, COMPUTE, late, true);
            assert_eq!(gfx, BufferCopyRoute::CopyQueue, "GRAPHICS (late={late}) must use CopyQueue once compute is used");
            assert_eq!(cmp, BufferCopyRoute::CopyQueue, "COMPUTE (late={late}) must use CopyQueue");
            assert_eq!(gfx, cmp, "GRAPHICS and COMPUTE must share one writer route once compute is used");
        }

        // Ahead graphics lists must always be preceded by behind_copies(GRAPHICS).
        let with_inline_ahead = plan_submit_sends(SubmitSendPlanInput {
            copy_route: BufferCopyRoute::InlineBeforeSends,
            object_route: ObjectSendRoute::SubmitBeforeSends,
            has_inline_copies: true,
            has_card_copies: false,
            has_pending_objects: true,
        });
        let inline_pos = with_inline_ahead
            .iter()
            .position(|&s| s == SubmitSendStep::SubmitInlineCopiesAhead)
            .expect("inline ahead expected");
        assert!(
            with_inline_ahead[..inline_pos].contains(&SubmitSendStep::BehindCopiesGraphics),
            "behind_copies(GRAPHICS) must run before SubmitInlineCopiesAhead: {with_inline_ahead:?}"
        );
        let obj_pos = with_inline_ahead
            .iter()
            .position(|&s| s == SubmitSendStep::SubmitPendingObjectsAhead)
            .expect("pending objects ahead expected");
        assert!(
            with_inline_ahead[..obj_pos].contains(&SubmitSendStep::BehindCopiesGraphics),
            "behind_copies(GRAPHICS) must run before SubmitPendingObjectsAhead: {with_inline_ahead:?}"
        );

        let only_objects_ahead = plan_submit_sends(SubmitSendPlanInput {
            copy_route: BufferCopyRoute::CopyQueue,
            object_route: ObjectSendRoute::SubmitBeforeSends,
            has_inline_copies: false,
            has_card_copies: false,
            has_pending_objects: true,
        });
        let obj_only_pos = only_objects_ahead
            .iter()
            .position(|&s| s == SubmitSendStep::SubmitPendingObjectsAhead)
            .expect("pending objects ahead expected");
        assert!(
            only_objects_ahead[..obj_only_pos].contains(&SubmitSendStep::BehindCopiesGraphics),
            "behind_copies(GRAPHICS) must run before deferred object_send ahead list: {only_objects_ahead:?}"
        );

        // Transition from earlier graphics-inline writes to first CopyQueue write:
        // copy_send must wait on fences[GRAPHICS] at inline_copy_at for Heap/Object/Taken,
        // never for Pieces-only, and never again once waited.
        assert_eq!(copy_send_needs_inline_wait([CopyClass::Heap], 7, 0), Some(7));
        assert_eq!(copy_send_needs_inline_wait([CopyClass::Taken], 7, 0), Some(7));
        assert_eq!(copy_send_needs_inline_wait([CopyClass::Object], 7, 0), Some(7));
        assert_eq!(copy_send_needs_inline_wait([CopyClass::Pieces], 7, 0), None);
        assert_eq!(copy_send_needs_inline_wait([CopyClass::Heap], 7, 7), None);
        assert_eq!(copy_send_needs_inline_wait([CopyClass::Heap], 0, 0), None);
    }

    #[test]
    fn probe_44_inline_before_sends_starves_async_compute_behind_graphics() {
        use crate::queues::GRAPHICS;

        // Finding 3 (HIGH): when compute_ever_used is true, GRAPHICS must NOT use
        // InlineBeforeSends (which bumps sends_at on fences[GRAPHICS] and stalls
        // async COMPUTE behind pipelined graphics passes).
        assert_ne!(
            route_buffer_copies(false, GRAPHICS, true, true),
            BufferCopyRoute::InlineBeforeSends,
            "GRAPHICS with compute active must not use InlineBeforeSends (serializes async compute on sends_at)"
        );
        assert_eq!(route_buffer_copies(false, GRAPHICS, true, true), BufferCopyRoute::CopyQueue);
        assert_eq!(route_buffer_copies(false, GRAPHICS, false, true), BufferCopyRoute::CopyQueue);
    }

    #[test]
    fn probe_44_heap_copy_queue_env_must_fully_rollback_object_send() {
        use crate::queues::{COMPUTE, GRAPHICS};

        // Finding 4 (MEDIUM): LARP_HEAP_COPY_QUEUE=1 must be a full rollback,
        // restoring Immediate object_send submission timing as well as CopyQueue.
        for queue in [GRAPHICS, COMPUTE] {
            for late in [true, false] {
                for compute_ever_used in [true, false] {
                    assert_eq!(
                        route_buffer_copies(true, queue, late, compute_ever_used),
                        BufferCopyRoute::CopyQueue
                    );
                    assert_eq!(
                        route_object_send(true, queue, late, compute_ever_used),
                        ObjectSendRoute::Immediate,
                        "LARP_HEAP_COPY_QUEUE=1 must restore Immediate object_send (queue={queue}, late={late}, compute={compute_ever_used})"
                    );
                }
            }
        }
    }

    #[test]
    fn prepend_lists_shifts_ends_and_firsts_by_prefix_len() {
        // Empty prefix is a no-op.
        let mut lists = vec!["title0", "title1"];
        let mut ends = vec![1, 2];
        let mut firsts = vec![0, 1];
        prepend_lists(Vec::new(), &mut lists, &mut ends, &mut firsts);
        assert_eq!(lists, vec!["title0", "title1"]);
        assert_eq!(ends, vec![1, 2]);
        assert_eq!(firsts, vec![0, 1]);

        // Prepending [objects, inline_copies] shifts all ends and firsts by +2.
        let mut lists = vec!["prelude0", "title0", "title1", "copyback"];
        let mut ends = vec![2, 4];
        let mut firsts = vec![0, 2];
        prepend_lists(vec!["objects", "inline_copies"], &mut lists, &mut ends, &mut firsts);
        assert_eq!(lists, vec!["objects", "inline_copies", "prelude0", "title0", "title1", "copyback"]);
        assert_eq!(ends, vec![4, 6]);
        assert_eq!(firsts, vec![2, 4]);
        // Group 0 up to ends[0] includes both prepended lists + prelude0 + title0.
        assert_eq!(&lists[0..ends[0]], &["objects", "inline_copies", "prelude0", "title0"]);
        // Filtering ends < lists.len() drops trailing end == 6 and keeps 4.
        ends.retain(|&e| e < lists.len());
        assert_eq!(ends, vec![4]);
    }

    const REQUIRE_DEVICE_ENV: &str = "LARP_TEST_REQUIRE_DEVICE";

    fn require_device_from_env(value: Option<&std::ffi::OsStr>) -> bool {
        value.is_some_and(|v| !v.is_empty() && v != "0")
    }

    fn skip_without_d3d12_device_when(test_name: &str, require_device: bool) {
        assert!(
            !require_device,
            "{test_name}: no D3D12 device ({REQUIRE_DEVICE_ENV} is set)"
        );
        eprintln!("skipping {test_name}: no D3D12 device");
    }

    fn skip_without_d3d12_device(test_name: &str) {
        skip_without_d3d12_device_when(
            test_name,
            require_device_from_env(std::env::var_os(REQUIRE_DEVICE_ENV).as_deref()),
        );
    }

    #[test]
    fn require_device_env_switch_controls_skip_vs_failure() {
        use std::ffi::OsStr;

        assert!(!require_device_from_env(None));
        assert!(!require_device_from_env(Some(OsStr::new(""))));
        assert!(!require_device_from_env(Some(OsStr::new("0"))));
        assert!(require_device_from_env(Some(OsStr::new("1"))));
        assert!(require_device_from_env(Some(OsStr::new("true"))));
        // When not required, skipping does not panic.
        skip_without_d3d12_device_when("require_device_env_switch_controls_skip_vs_failure", false);
    }

    #[test]
    #[should_panic(expected = "no D3D12 device (LARP_TEST_REQUIRE_DEVICE is set)")]
    fn require_device_env_switch_panics_when_required() {
        skip_without_d3d12_device_when("require_device_env_switch_panics_when_required", true);
    }

    #[test]
    fn untouched_accounts_for_recorded_legacy_and_flushed_barriers() {
        let Some((_device, _alloc, list)) = HostList::test_compute_list() else {
            skip_without_d3d12_device("untouched_accounts_for_recorded_legacy_and_flushed_barriers");
            return;
        };
        assert!(list.untouched(), "fresh list starts untouched");
        list.queue_barriers(&[crate::barriers::FULL], &[], 0);
        assert!(!list.untouched(), "list with pending enhanced barriers must not be untouched");
        list.flush_barriers();
        assert!(!list.has_pending_barriers(), "pending barriers were flushed");
        assert!(
            !list.untouched(),
            "list with already-flushed enhanced barriers must NOT look untouched to promote_to_direct"
        );
        list.clear();
        assert!(list.untouched(), "cleared list is untouched again");
        list.mark_recorded();
        assert!(
            !list.untouched(),
            "list with recorded legacy barrier / command must NOT look untouched to promote_to_direct"
        );
        list.clear();
        assert!(list.untouched(), "cleared list is untouched again");
    }

    #[test]
    fn uses_needs_direct_leaves_deferred_and_named_untouched() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        let Some((device, _alloc, list)) = HostList::test_compute_list() else {
            skip_without_d3d12_device("uses_needs_direct_leaves_deferred_and_named_untouched");
            return;
        };
        let Some((_d_dev, _d_alloc, direct_list)) = HostList::test_direct_list() else {
            skip_without_d3d12_device("uses_needs_direct_leaves_deferred_and_named_untouched");
            return;
        };
        let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 16,
            Height: 16,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut tex: Option<ID3D12Resource> = None;
        // SAFETY: plain texture creation on the test device.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    None,
                    &mut tex,
                )
                .unwrap();
        }
        const SHADER_READ: u32 = 0x40 | 0x80;
        const NON_PIXEL_SRV: u32 = 0x40;
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        let own = crate::resource::HostTexture::test_own(tex.unwrap(), SHADER_READ);
        let fake_title = 0x1000usize as crate::object::This;

        // Pre-check detects DIRECT requirement for every upscaler/copy/bind state on COMPUTE,
        // and returns false once promoted to DIRECT.
        for state in [NON_PIXEL_SRV, UNORDERED_ACCESS, COPY_DEST, COPY_SOURCE] {
            assert!(
                list.own_use_needs_direct(&own, state),
                "COMPUTE pre-check must detect NeedsDirect for graphics-resting own texture with state {state:#x}"
            );
            assert!(
                !direct_list.own_use_needs_direct(&own, state),
                "DIRECT list must not request promotion for state {state:#x}"
            );
        }

        assert!(list.untouched());
        let changed = list.uses(fake_title, &own, COPY_DEST);
        assert!(!changed, "NeedsDirect use must bail out without reporting state change");
        assert!(list.has_needs_direct_retry(), "NeedsDirect must set needs_direct_retry");
        assert!(
            list.untouched(),
            "aborted COMPUTE list must stay untouched (no deferred.wrote or named mutation) on NeedsDirect"
        );
    }

    #[test]
    fn rev53_probe_backward_fifo_missing_when_compute_promoted_to_direct() {
        use crate::queues::{COMPUTE, GRAPHICS};

        // Confirm that `across` alone emits zero wait when C1 (on COMPUTE) and
        // promoted C2 (on GRAPHICS) have no tracked texture/copy overlap.
        let empty = Touch::default();
        assert_eq!(across(GRAPHICS, &empty, &[(7, Some(&empty))], 0, 0), (0, None));

        // C2 originated on the title's compute queue (`requested_queue == COMPUTE`)
        // and was promoted to `queues[GRAPHICS]` after C1 signalled fence 7 on
        // `queues[COMPUTE]`, with no title fence (`after_compute == 0`).
        // FIFO requires C2 to unconditionally wait for C1's fence (7) AND publish
        // its own fence into `sends_at` while still holding `self.submitted`.
        let promoted = plan_promoted_compute_fifo(COMPUTE, GRAPHICS, 0, 7);
        assert_eq!(
            promoted.wait_compute_fence, 7,
            "promoted compute submission C2 must unconditionally wait for prior COMPUTE fence 7"
        );
        assert!(
            promoted.publish_sends_at_under_lock,
            "promoted compute submission C2 must publish sends_at before dropping self.submitted"
        );

        // If `after_compute` is even higher than `submitted_compute`, preserve the max.
        assert_eq!(plan_promoted_compute_fifo(COMPUTE, GRAPHICS, 9, 7).wait_compute_fence, 9);

        // Normal GRAPHICS submissions do not gain an unconditional wait on COMPUTE.
        let normal_gfx = plan_promoted_compute_fifo(GRAPHICS, GRAPHICS, 0, 7);
        assert_eq!(normal_gfx.wait_compute_fence, 0);
        assert!(!normal_gfx.publish_sends_at_under_lock);

        // Unpromoted COMPUTE submissions do not publish GRAPHICS sends_at.
        let normal_cmp = plan_promoted_compute_fifo(COMPUTE, COMPUTE, 0, 7);
        assert!(!normal_cmp.publish_sends_at_under_lock);
    }

    #[test]
    fn plan_submission_segments_skips_allocation_when_compute_queue_off() {
        use crate::queues::{COMPUTE, GRAPHICS};

        let mut probes = 0usize;
        let fast = plan_submission_segments(GRAPHICS, false, 4, |_| {
            probes += 1;
            false
        });
        assert!(
            fast.is_none(),
            "when compute_is_compute is false, plan_submission_segments must return None without allocating segments"
        );
        assert_eq!(probes, 0, "default path must not probe per-list is_compute() flags");

        let mut active_probes = 0usize;
        let flags = [true, false, true];
        let segs = plan_submission_segments(COMPUTE, true, flags.len(), |i| {
            active_probes += 1;
            flags[i]
        });
        assert_eq!(active_probes, 3);
        assert_eq!(segs, Some(vec![(COMPUTE, 0..1), (GRAPHICS, 1..2), (COMPUTE, 2..3)]));
    }

    #[test]
    fn combined_async_submit_and_compute_queue_multi_segment_keeps_ticket_open_until_all_segments_finish() {
        use crate::queues::{COMPUTE, GRAPHICS};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let _guard = SUBMISSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = test_advance_idle_submission();
        let _async_guard = test_enable_async_lifetime();

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        // 1. Async multi-segment execute_late: a promoted compute submission splits
        //    into [COMPUTE, GRAPHICS, COMPUTE] under a single SubmitTicket.
        let flags = [true, false, true];
        let segments = plan_submission_segments(COMPUTE, true, flags.len(), |i| flags[i])
            .expect("compute_is_compute=true must produce segments");
        assert_eq!(segments, vec![(COMPUTE, 0..1), (GRAPHICS, 1..2), (COMPUTE, 2..3)]);

        let ticket = SubmitTicket::reserve();
        let (issued_at_reserve, _) = submissions();
        let dropped = Arc::new(AtomicBool::new(false));
        retire(DropFlag(dropped.clone()));
        assert!(!dropped.load(Ordering::Acquire));

        let mut subs = Vec::new();
        {
            let _active = ticket.activate();
            run_segmented_with(segments.clone(), |(seg_queue, _range)| {
                let sub = start_submission();
                subs.push((seg_queue, sub));
            });
        }
        assert_eq!(
            subs,
            vec![(COMPUTE, base + 1), (GRAPHICS, base + 2), (COMPUTE, base + 3)],
            "each real segment must bump STARTED once in order"
        );
        // No spurious extra sequence numbers allocated while the active ticket covered all 3 segments.
        assert_eq!(submissions().0, issued_at_reserve);

        // Segment 0 finishes while segments 1 and 2 are still in flight on the GPU:
        // retired object stamped at `issued_at_reserve` must NOT be dropped yet.
        finish_submission(subs[0].1);
        bury_finished();
        assert!(
            !dropped.load(Ordering::Acquire),
            "finishing segment 0 must not drop object retired at ticket seq while segments 1 and 2 are still in flight"
        );
        assert!(submissions().1 < issued_at_reserve);

        // Segment 1 finishes while segment 2 is still in flight: still must NOT drop.
        finish_submission(subs[1].1);
        bury_finished();
        assert!(
            !dropped.load(Ordering::Acquire),
            "finishing segment 1 must not drop object retired at ticket seq while segment 2 is still in flight"
        );
        assert!(submissions().1 < issued_at_reserve);

        // Segment 2 finishes: now all 3 segments are done, watermark advances, and object drops.
        finish_submission(subs[2].1);
        bury_finished();
        assert!(
            dropped.load(Ordering::Acquire),
            "finishing final segment must release ticket seq and drop retired object"
        );
        assert!(submissions().1 >= issued_at_reserve);
        assert_eq!(lifetime_open_count(), 0);

        // 2. Synchronous multi-segment path (`shared_across_segments`): segment 0 finishes
        //    synchronously BEFORE segment 1 starts. Retired object must stay alive until
        //    the last segment finishes.
        let sync_ticket = SubmitTicket::reserve();
        let sync_dropped = Arc::new(AtomicBool::new(false));
        retire(DropFlag(sync_dropped.clone()));
        let mut saw_dropped_during_later_segment = false;
        {
            let _active = sync_ticket.activate();
            let mut idx = 0usize;
            run_segmented_with(segments.clone(), |_| {
                if idx > 0 && sync_dropped.load(Ordering::Acquire) {
                    saw_dropped_during_later_segment = true;
                }
                let sub = start_submission();
                finish_submission(sub);
                bury_finished();
                idx += 1;
            });
        }
        assert!(
            !saw_dropped_during_later_segment,
            "synchronous multi-segment path dropped retired object before later segments ran"
        );
        assert!(
            sync_dropped.load(Ordering::Acquire),
            "synchronous multi-segment path must drop retired object once final segment completes"
        );
        assert_eq!(lifetime_open_count(), 0);

        // 3. Early-return no-op segment (skips start_submission) releases its own ref
        //    without releasing the active segments' refs.
        let noop_ticket = SubmitTicket::reserve();
        let noop_dropped = Arc::new(AtomicBool::new(false));
        retire(DropFlag(noop_dropped.clone()));
        let mut noop_subs = Vec::new();
        {
            let _active = noop_ticket.activate();
            let mut idx = 0usize;
            run_segmented_with(segments.clone(), |_| {
                if idx != 1 {
                    noop_subs.push(start_submission());
                }
                idx += 1;
            });
        }
        assert_eq!(noop_subs.len(), 2);
        finish_submission(noop_subs[0]);
        bury_finished();
        assert!(!noop_dropped.load(Ordering::Acquire), "segment 2 is still in flight");
        finish_submission(noop_subs[1]);
        bury_finished();
        assert!(noop_dropped.load(Ordering::Acquire), "final active segment must drop retired object");
        assert_eq!(lifetime_open_count(), 0);

        // 4. Cancelled / panic mid-segment releases remaining ticket refs cleanly with zero leaks.
        let panic_ticket = SubmitTicket::reserve();
        let panic_dropped = Arc::new(AtomicBool::new(false));
        retire(DropFlag(panic_dropped.clone()));
        let mut first_sub = 0u64;
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _active = panic_ticket.activate();
            let mut idx = 0usize;
            run_segmented_with(segments, |_| {
                if idx == 0 {
                    first_sub = start_submission();
                } else {
                    panic!("simulated segment 1 failure before start_submission");
                }
                idx += 1;
            });
        }));
        assert!(panic_res.is_err());
        assert!(!panic_dropped.load(Ordering::Acquire), "segment 0 is still in flight");
        finish_submission(first_sub);
        bury_finished();
        assert!(
            panic_dropped.load(Ordering::Acquire),
            "remaining segment ticket refs must unwind cleanly without leaking open sequences"
        );
        assert_eq!(lifetime_open_count(), 0);
    }

    #[test]
    fn combined_default_off_multi_segment_uses_raw_started_finished_without_lifetime_lock() {
        use crate::queues::{COMPUTE, GRAPHICS};

        let _guard = SUBMISSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _default_guard = test_force_default_lifetime();
        let base = test_advance_idle_submission();

        // Both off: plan_submission_segments returns None without probing.
        assert!(plan_submission_segments(GRAPHICS, false, 3, |_| unreachable!()).is_none());
        assert_eq!(lifetime_open_count(), 0);
        assert_eq!(submissions(), (base, base));

        // Only COMPUTE_QUEUE on (ASYNC_SUBMIT off): multi-segment bumps raw STARTED/FINISHED directly.
        let flags = [true, false];
        let segments = plan_submission_segments(COMPUTE, true, flags.len(), |i| flags[i])
            .expect("compute_is_compute=true must produce segments");
        let mut subs = Vec::new();
        run_segmented_with(segments, |(q, _)| {
            let sub = start_submission();
            subs.push((q, sub));
        });
        assert_eq!(subs, vec![(COMPUTE, base + 1), (GRAPHICS, base + 2)]);
        assert_eq!(lifetime_open_count(), 0);
        assert_eq!(submissions(), (base + 2, base));

        finish_submission(subs[0].1);
        assert_eq!(submissions(), (base + 2, base + 1));
        finish_submission(subs[1].1);
        assert_eq!(submissions(), (base + 2, base + 2));
        assert_eq!(lifetime_open_count(), 0);
    }

    #[test]
    fn card_constants_and_zero_card_budget_mark_list_recorded() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

        let Some((device, _alloc, list)) = HostList::test_compute_list() else {
            skip_without_d3d12_device("card_constants_and_zero_card_budget_mark_list_recorded");
            return;
        };
        let make_buf = |flags: D3D12_RESOURCE_FLAGS| -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 512,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            // SAFETY: plain default buffer creation on the test device.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut buf,
                    )
                    .unwrap();
            }
            buf.unwrap()
        };
        let dst = make_buf(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let src = make_buf(D3D12_RESOURCE_FLAG_NONE);
        let budget = make_buf(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

        assert!(list.untouched(), "fresh list starts untouched");
        let mut readable = false;
        list.record_card_constants_copy(&dst, 0, &mut readable, &src, 0, 256);
        assert!(readable);
        assert!(
            !list.untouched(),
            "card_constants_at must mark the list recorded so promote_to_direct does not drop the copy"
        );

        list.clear();
        assert!(list.untouched(), "cleared list is untouched");
        list.zero_card_budget(&budget);
        assert!(
            !list.untouched(),
            "zero_card_budget must mark the list recorded so promote_to_direct does not drop WriteBufferImmediate"
        );
        // SAFETY: open command list created for this test.
        assert!(unsafe { list.list.Close() }.is_ok());
    }

    #[test]
    fn format_heap_timeline_line_exact_fields_and_zero_frames_safe() {
        let mib = 1_048_576u64;
        // 10 frames:
        // unwatched_whole: 50 MiB total (5.0 MB/f), 25 ms total (2.50 ms/f), 30 copies (3/f),
        //                  heap-pass share 30 MiB (3.0 MB/f), 15 ms (1.50 ms/f)
        // heap_unwatched_asked: 40 MiB asked (4.0 MB/f), 20 copies (2/f), 10 skipped (1/f)
        // heap_pass_phase_us: 1_200 us (0.12 ms/f), 3_400 us (0.34 ms/f), 500 us (0.05 ms/f), 2_400 us (0.24 ms/f)
        let line = format_heap_timeline_line(
            10.0,
            1.0,
            0.75,
            120.0,
            14.0,
            [50 * mib, 25_000_000, 30, 30 * mib, 15_000_000],
            [40 * mib, 20, 10],
            [1_200, 3_400, 500, 2_400],
        );
        assert_eq!(
            line,
            "frame timeline: heap pass 1.00 passes/frame, walk 0.75 ms/frame, 120 views, \
             14 copies; unwatched whole copies at submit 2.50 ms/frame 5.0 MB/frame (3 copies), \
             heap-pass share 1.50 ms/frame 3.0 MB/frame (asked 4.0 MB over 2 copies, 1 skipped by the 1/frame gate); \
             walk phases: events 0.12 ms, slots 0.34 ms, spans 0.05 ms, asks 0.24 ms"
        );

        // Zero, negative, and NaN frames must never produce NaN or Inf.
        for bad_frames in [0.0, -5.0, f64::NAN] {
            let zero_line = format_heap_timeline_line(
                bad_frames,
                f64::NAN,
                f64::INFINITY,
                10.0,
                5.0,
                [10 * mib, 5_000_000, 4, 2 * mib, 1_000_000],
                [8 * mib, 3, 1],
                [1_000, 2_000, 3_000, 4_000],
            );
            assert!(!zero_line.contains("NaN"), "unexpected NaN in {zero_line}");
            assert!(!zero_line.contains("inf"), "unexpected inf in {zero_line}");
            assert_eq!(
                zero_line,
                "frame timeline: heap pass 0.00 passes/frame, walk 0.00 ms/frame, 0 views, \
                 0 copies; unwatched whole copies at submit 0.00 ms/frame 0.0 MB/frame (0 copies), \
                 heap-pass share 0.00 ms/frame 0.0 MB/frame (asked 0.0 MB over 0 copies, 0 skipped by the 1/frame gate); \
                 walk phases: events 0.00 ms, slots 0.00 ms, spans 0.00 ms, asks 0.00 ms"
            );
        }
    }

    #[test]
    fn batched_refresh_keys_equal_sequential() {
        let mut seq_refreshed: FastSet<(usize, usize, usize)> = FastSet::default();
        let mut seq_copies: Vec<(u32, usize, usize)> = Vec::new();
        let mut batch_refreshed: FastSet<(usize, usize, usize)> = FastSet::default();
        let mut batch_copies: Vec<(u32, usize, usize)> = Vec::new();

        // Pre-populate one already-refreshed key to verify dedup against existing state.
        seq_refreshed.insert((0x1000, 0x2000, 256));
        batch_refreshed.insert((0x1000, 0x2000, 256));

        let payloads = [1u32, 2, 3, 4];
        let asks: Vec<(usize, &u32, usize, usize, Ask)> = vec![
            (0x1000, &payloads[0], 0x2000, 256, Ask::sized(crate::askwhy::Who::HeapViews, 256)), // already present
            (0x1000, &payloads[0], 0x2000, 512, Ask::sized(crate::askwhy::Who::HeapViews, 512)), // different len
            (0x2000, &payloads[1], 0x3000, 128, Ask::sized(crate::askwhy::Who::HeapViews, 128)),
            (0x2000, &payloads[1], 0x3000, 128, Ask::sized(crate::askwhy::Who::HeapViews, 128)), // dup in batch
            (0x3000, &payloads[2], 0x3000, 128, Ask::sized(crate::askwhy::Who::HeapViews, 128)), // diff ptr, same range
            (0x1000, &payloads[0], 0x2000, 512, Ask::sized(crate::askwhy::Who::HeapViews, 512)), // dup in batch
            (0x4000, &payloads[3], 0x4000, 64, Ask::sized(crate::askwhy::Who::HeapViews, 64)),
        ];

        for &(ptr, payload, addr, len, ask) in &asks {
            record_refresh_step(&mut seq_refreshed, &mut seq_copies, ptr, payload, addr, len, ask, |p, a, l, _| (p, a, l));
        }
        record_refresh_steps_many(&mut batch_refreshed, &mut batch_copies, &asks, |p, a, l, _| (p, a, l));

        assert_eq!(batch_refreshed, seq_refreshed);
        assert_eq!(batch_copies, seq_copies);
        assert_eq!(batch_copies, vec![(1, 0x2000, 512), (2, 0x3000, 128), (3, 0x3000, 128), (4, 0x4000, 64)]);

        // Empty batch is a no-op.
        let empty: &[(usize, &u32, usize, usize, Ask)] = &[];
        record_refresh_steps_many(&mut batch_refreshed, &mut batch_copies, empty, |p, a, l, _| (p, a, l));
        assert_eq!(batch_refreshed, seq_refreshed);
        assert_eq!(batch_copies, seq_copies);
    }

    /// A host copy for the shared-refresh tests: `id` is its key (the
    /// pointer of a real copy), `tag` which ask it came from, so that the
    /// step kept for a key is seen to be the first ask's.
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct FakeCopy {
        id: usize,
        unwatched: bool,
        tag: u32,
    }

    /// The steps that matter to the refreshes' bookkeeping, as `Step` has them.
    #[derive(Clone)]
    enum FakeStep {
        /// A title copy (`Step::Copy`): empties `refreshed`.
        Copy,
        /// Work that may write title memory (`Step::Run`): empties `refreshed`.
        Run,
        /// Host work (`Step::Host`): leaves it.
        Host,
        Refresh(FakeCopy, usize, usize),
        Exact(FakeCopy, usize, usize),
        Shared(std::sync::Arc<[(FakeCopy, usize, usize, Ask)]>),
    }

    impl std::fmt::Debug for FakeStep {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Copy => f.write_str("Copy"),
                Self::Run => f.write_str("Run"),
                Self::Host => f.write_str("Host"),
                Self::Refresh(c, a, l) => write!(f, "Refresh({c:?}, {a:#x}, {l})"),
                Self::Exact(c, a, l) => write!(f, "Exact({c:?}, {a:#x}, {l})"),
                Self::Shared(asks) => {
                    let asks: Vec<_> = asks.iter().map(|(c, a, l, _)| (c, a, l)).collect();
                    write!(f, "Shared({asks:?})")
                }
            }
        }
    }

    impl PartialEq for FakeStep {
        fn eq(&self, other: &Self) -> bool {
            match (self, other) {
                (Self::Copy, Self::Copy) | (Self::Run, Self::Run) | (Self::Host, Self::Host) => {
                    true
                }
                (Self::Refresh(a, b, c), Self::Refresh(x, y, z))
                | (Self::Exact(a, b, c), Self::Exact(x, y, z)) => (a, b, c) == (x, y, z),
                (Self::Shared(a), Self::Shared(b)) => std::sync::Arc::ptr_eq(a, b),
                _ => false,
            }
        }
    }

    impl RefreshStep for FakeStep {
        type HostCopy = FakeCopy;

        fn copy_key(copy: &FakeCopy) -> usize {
            copy.id
        }

        fn copy_unwatched(copy: &FakeCopy) -> bool {
            copy.unwatched
        }

        fn refresh(copy: FakeCopy, address: usize, len: usize, _ask: Ask) -> Self {
            Self::Refresh(copy, address, len)
        }

        fn view(&self) -> StepView<'_, FakeCopy> {
            match self {
                Self::Copy | Self::Run => StepView::Boundary,
                Self::Refresh(c, a, l) => StepView::Refresh(c, *a, *l),
                Self::Exact(c, a, l) => StepView::Exact(c, *a, *l),
                Self::Shared(asks) => StepView::Shared(asks),
                Self::Host => StepView::Other,
            }
        }
    }

    /// One recorder call, played both ways by [`record_both_ways`].
    enum FakeCall {
        Copy,
        Run,
        Host,
        Refresh(FakeCopy, usize, usize),
        Exact(FakeCopy, usize, usize),
        Many(std::sync::Arc<[(FakeCopy, usize, usize, Ask)]>),
    }

    /// Records `calls` as `HostList` does: once with `defer_refresh_many`'s
    /// bookkeeping (`record_refresh_step` per ask), once with
    /// `defer_refresh_shared`'s (one `Shared` step, `refreshed` untouched).
    #[allow(clippy::type_complexity)]
    fn record_both_ways(
        calls: &[FakeCall],
    ) -> (
        (Vec<FakeStep>, FastSet<(usize, usize, usize)>),
        (Vec<FakeStep>, FastSet<(usize, usize, usize)>),
    ) {
        let mut many = (Vec::new(), FastSet::default());
        let mut shared = (Vec::new(), FastSet::default());
        for call in calls {
            for (way, is_shared) in [(&mut many, false), (&mut shared, true)] {
                let (steps, refreshed): &mut (Vec<FakeStep>, FastSet<(usize, usize, usize)>) = way;
                match call {
                    FakeCall::Copy | FakeCall::Run => {
                        steps.push(if matches!(call, FakeCall::Copy) {
                            FakeStep::Copy
                        } else {
                            FakeStep::Run
                        });
                        refreshed.clear();
                    }
                    FakeCall::Host => steps.push(FakeStep::Host),
                    &FakeCall::Refresh(c, a, l) => {
                        let ask = Ask::sized(crate::askwhy::Who::HeapViews, l as u64);
                        record_refresh_step(
                            refreshed,
                            steps,
                            c.id,
                            &c,
                            a,
                            l,
                            ask,
                            FakeStep::refresh,
                        );
                    }
                    &FakeCall::Exact(c, a, l) => {
                        if refreshed.insert((c.id, a, l | 1 << 63)) {
                            steps.push(FakeStep::Exact(c, a, l));
                        }
                    }
                    FakeCall::Many(asks) if is_shared => {
                        if !asks.is_empty() {
                            steps.push(FakeStep::Shared(asks.clone()));
                        }
                    }
                    FakeCall::Many(asks) => {
                        for &(c, a, l, ask) in asks.iter() {
                            record_refresh_step(
                                refreshed,
                                steps,
                                c.id,
                                &c,
                                a,
                                l,
                                ask,
                                FakeStep::refresh,
                            );
                        }
                    }
                }
            }
        }
        (many, shared)
    }

    fn spans_of(lists: &[&[FakeStep]]) -> Vec<(usize, (usize, usize))> {
        let mut spans: FastMap<usize, (usize, usize)> = FastMap::default();
        for steps in lists {
            ask_once_spans(steps, &mut spans);
        }
        let mut spans: Vec<_> = spans.into_iter().collect();
        spans.sort_unstable();
        spans
    }

    #[test]
    fn refresh_shared_equals_refresh_many() {
        // xorshift64*: seeded, no outside crate.
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 >> 12;
                self.0 ^= self.0 << 25;
                self.0 ^= self.0 >> 27;
                self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
            }
            fn below(&mut self, n: u64) -> usize {
                (self.next() % n) as usize
            }
        }
        let mut tag = 0u32;
        let mut copy = |rng: &mut Rng| {
            tag += 1;
            // Few copies, ranges and lengths: duplicates in and across batches.
            let id = 0x1000 * (1 + rng.below(4));
            FakeCopy {
                id,
                unwatched: id == 0x4000,
                tag,
            }
        };
        let (mut kept, mut dropped, mut shared_steps) = (0usize, 0usize, 0usize);
        for seed in 1..=400u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            // A batch shared by every list of the submission, as the heap pass would.
            let common: std::sync::Arc<[(FakeCopy, usize, usize, Ask)]> = (0..rng.below(10))
                .map(|_| {
                    let (c, a, l) = (copy(&mut rng), 64 * rng.below(4), 64 * (1 + rng.below(2)));
                    (c, a, l, Ask::sized(crate::askwhy::Who::HeapViews, l as u64))
                })
                .collect();
            let lists = 1 + rng.below(3);
            let mut many_lists = Vec::new();
            let mut shared_lists = Vec::new();
            for _ in 0..lists {
                let mut calls = Vec::new();
                for _ in 0..rng.below(24) {
                    let (c, a, l) = (copy(&mut rng), 64 * rng.below(4), 64 * (1 + rng.below(2)));
                    calls.push(match rng.below(20) {
                        0 => FakeCall::Copy,
                        1 => FakeCall::Run,
                        2 | 3 => FakeCall::Host,
                        4..=8 => FakeCall::Refresh(c, a, l),
                        9 | 10 => FakeCall::Exact(c, a, l),
                        11..=14 => FakeCall::Many(common.clone()),
                        _ => FakeCall::Many(
                            (0..rng.below(8))
                                .map(|_| {
                                    let (c, a, l) = (
                                        copy(&mut rng),
                                        64 * rng.below(4),
                                        64 * (1 + rng.below(2)),
                                    );
                                    (c, a, l, Ask::sized(crate::askwhy::Who::HeapViews, l as u64))
                                })
                                .collect(),
                        ),
                    });
                }
                let ((many_steps, many_set), (mut steps, mut set)) = record_both_ways(&calls);
                shared_steps += steps
                    .iter()
                    .filter(|s| matches!(s, FakeStep::Shared(_)))
                    .count();
                // Refreshes before the expansion: single steps plus every ask of a batch.
                let asked: usize = steps
                    .iter()
                    .map(|s| match s {
                        FakeStep::Refresh(..) => 1,
                        FakeStep::Shared(asks) => asks.len(),
                        _ => 0,
                    })
                    .sum();
                many_lists.push(many_steps);
                shared_lists.push(steps.clone());
                // Expanded: the very steps and `refreshed` of `defer_refresh_many`.
                expand_shared_steps(&mut steps, &mut set);
                assert_eq!(
                    steps,
                    *many_lists.last().unwrap(),
                    "seed {seed}: expanded steps"
                );
                assert_eq!(set, many_set, "seed {seed}: expanded refreshed set");
                // Expanding again changes nothing.
                let before = steps.clone();
                expand_shared_steps(&mut steps, &mut set);
                assert_eq!(steps, before, "seed {seed}: expansion is idempotent");
                let refreshes = steps
                    .iter()
                    .filter(|s| matches!(s, FakeStep::Refresh(..)))
                    .count();
                kept += refreshes;
                dropped += asked.saturating_sub(refreshes);
            }
            // AskOnce, reading the shared batches in place (unexpanded),
            // asks for exactly the spans of the `Refresh` steps.
            let many: Vec<&[FakeStep]> = many_lists.iter().map(Vec::as_slice).collect();
            let shared: Vec<&[FakeStep]> = shared_lists.iter().map(Vec::as_slice).collect();
            assert_eq!(
                spans_of(&shared),
                spans_of(&many),
                "seed {seed}: AskOnce spans"
            );
        }
        // The batches did hold duplicates and shared steps were recorded.
        assert!(shared_steps > 400, "shared steps recorded: {shared_steps}");
        assert!(kept > 0 && dropped > 0, "kept {kept}, dropped {dropped}");
    }

    #[test]
    fn refresh_shared_later_single_refresh_of_a_shared_key_is_dropped() {
        let c = |id, tag| FakeCopy {
            id,
            unwatched: false,
            tag,
        };
        let ask = Ask::sized(crate::askwhy::Who::HeapViews, 64);
        let batch: std::sync::Arc<[(FakeCopy, usize, usize, Ask)]> = vec![
            (c(0x1000, 1), 0, 64, ask),
            (c(0x2000, 2), 64, 64, ask),
            (c(0x1000, 3), 0, 64, ask),
        ]
        .into();
        let calls = [
            FakeCall::Refresh(c(0x2000, 0), 64, 64),
            FakeCall::Many(batch.clone()),
            FakeCall::Refresh(c(0x1000, 4), 0, 64),
            FakeCall::Host,
            FakeCall::Copy,
            FakeCall::Many(batch),
            FakeCall::Refresh(c(0x1000, 5), 0, 64),
        ];
        let ((many, many_set), (mut shared, mut shared_set)) = record_both_ways(&calls);
        // Recorded shared, the later single refreshes were not deduplicated yet.
        assert_eq!(
            shared
                .iter()
                .filter(|s| matches!(s, FakeStep::Refresh(..)))
                .count(),
            3
        );
        expand_shared_steps(&mut shared, &mut shared_set);
        assert_eq!(shared, many);
        assert_eq!(shared_set, many_set);
        assert_eq!(
            many,
            vec![
                FakeStep::Refresh(c(0x2000, 0), 64, 64),
                FakeStep::Refresh(c(0x1000, 1), 0, 64),
                FakeStep::Host,
                FakeStep::Copy,
                FakeStep::Refresh(c(0x1000, 1), 0, 64),
                FakeStep::Refresh(c(0x2000, 2), 64, 64),
            ]
        );
    }

    /// The spans of a `FastMap` of AskOnce spans, sorted by copy.
    fn sorted_spans(spans: &FastMap<usize, (usize, usize)>) -> Vec<(usize, (usize, usize))> {
        let mut spans: Vec<_> = spans.iter().map(|(&copy, &span)| (copy, span)).collect();
        spans.sort_unstable();
        spans
    }

    /// AskOnce against spans worked out by hand, not by `ask_once_spans`
    /// itself: per watched copy, from the lowest address a `Refresh` step or
    /// a shared batch's ask refreshes to the highest `address + len`; an
    /// unwatched copy and an `Exact` step ask nothing; a span already in the
    /// map (an earlier list of the submission) widens.
    #[test]
    fn ask_once_spans_match_hand_worked_spans() {
        let copy = |id, unwatched| FakeCopy {
            id,
            unwatched,
            tag: 0,
        };
        let (a, b, c, u) = (
            copy(0x1000, false),
            copy(0x2000, false),
            copy(0x3000, false),
            copy(0x4000, true),
        );
        let ask = Ask::sized(crate::askwhy::Who::HeapViews, 0);
        let first = [
            // a: [0x100, 0x140) and [0x200, 0x210).
            FakeStep::Refresh(a, 0x100, 0x40),
            FakeStep::Refresh(a, 0x200, 0x10),
            // Not asked for: past every span of a.
            FakeStep::Exact(a, 0x1000, 0x10),
            // b: [0x80, 0xa0) twice; a: [0x40, 0x48); u: unwatched.
            FakeStep::Shared(
                vec![
                    (b, 0x80, 0x20, ask),
                    (u, 0, 0x1000, ask),
                    (a, 0x40, 0x8, ask),
                    (b, 0x80, 0x20, ask),
                ]
                .into(),
            ),
            FakeStep::Copy,
            FakeStep::Refresh(u, 0x5000, 0x100),
            FakeStep::Host,
            // b: [0x300, 0x330).
            FakeStep::Refresh(b, 0x300, 0x30),
            FakeStep::Run,
            // c: one range only, [0x700, 0x800).
            FakeStep::Refresh(c, 0x700, 0x100),
        ];
        let mut spans: FastMap<usize, (usize, usize)> = FastMap::default();
        ask_once_spans(&first, &mut spans);
        assert_eq!(
            sorted_spans(&spans),
            vec![
                (0x1000, (0x40, 0x210)),
                (0x2000, (0x80, 0x330)),
                (0x3000, (0x700, 0x800)),
            ]
        );
        // A second list of the submission, batches only: a widens below
        // ([0x10, 0x18)), b above ([0x320, 0x360)); u still asks nothing,
        // nor does c's `Exact`.
        let second = [
            FakeStep::Shared(
                vec![
                    (a, 0x10, 0x8, ask),
                    (b, 0x320, 0x40, ask),
                    (u, 0x9000, 0x10, ask),
                ]
                .into(),
            ),
            FakeStep::Exact(c, 0, 0x2000),
        ];
        ask_once_spans(&second, &mut spans);
        assert_eq!(
            sorted_spans(&spans),
            vec![
                (0x1000, (0x10, 0x210)),
                (0x2000, (0x80, 0x360)),
                (0x3000, (0x700, 0x800)),
            ]
        );
        // Unwatched copies alone: nothing to ask.
        let mut none: FastMap<usize, (usize, usize)> = FastMap::default();
        ask_once_spans(
            &[
                FakeStep::Refresh(u, 0, 64),
                FakeStep::Shared(vec![(u, 64, 64, ask)].into()),
            ],
            &mut none,
        );
        assert!(none.is_empty(), "unwatched spans: {none:?}");
    }

    /// One call of the real `HostList` recorders, for
    /// [`real_lists_refresh_shared_equals_refresh_many`]: copies by index.
    enum RealCall {
        /// `defer_copy`: a title copy, a boundary.
        Copy,
        /// `defer_fill`: upload fill, not a boundary.
        Fill,
        /// `defer`: work that may write title memory, a boundary.
        Run,
        /// `defer_host`: not a boundary.
        Host,
        /// `defer_host_read`: not a boundary.
        HostRead,
        /// `defer_gpu_write`: not a boundary.
        GpuWrite(usize, usize, usize),
        /// `defer_refresh`.
        Refresh(usize, usize, usize),
        /// `defer_exact`.
        Exact(usize, usize, usize),
        /// `defer_refresh_many` one way, `defer_refresh_shared` the other.
        Batch(SharedRefreshes),
    }

    fn real_ask(len: usize) -> Ask {
        Ask::sized(crate::askwhy::Who::HeapViews, len as u64)
    }

    /// A real step, comparable: kind, key (a host copy's pointer, a copy's
    /// destination, a batch's length), address, bytes.
    fn real_step(step: &Step) -> (&'static str, usize, usize, usize) {
        let key = |copy: &std::sync::Arc<crate::shadow::Shadow>| std::sync::Arc::as_ptr(copy) as usize;
        match step {
            Step::Copy(dst, src, len, _) => ("copy", *dst, *src, *len),
            Step::Fill(dst, src, len, _) => ("fill", *dst, *src, *len),
            Step::Run(_) => ("run", 0, 0, 0),
            Step::Host(_) => ("host", 0, 0, 0),
            Step::HostRead(address, len, _) => ("host_read", 0, *address, *len),
            Step::GpuWrite(copy, address, len) => ("gpu_write", key(copy), *address, *len),
            Step::Refresh(copy, address, len, _) => ("refresh", key(copy), *address, *len),
            Step::Exact(copy, address, len, _) => ("exact", key(copy), *address, *len),
            Step::RefreshShared(asks) => ("shared", asks.len(), 0, 0),
        }
    }

    /// Records `calls` into `list` through the real recorders; a batch with
    /// `defer_refresh_shared` if `shared`, else with `defer_refresh_many`.
    fn record_real(
        list: &HostList,
        copies: &[std::sync::Arc<crate::shadow::Shadow>],
        calls: &[RealCall],
        shared: bool,
        title: &mut [u8; 128],
    ) {
        for call in calls {
            match call {
                RealCall::Copy => {
                    let (dst, src) = title.split_at_mut(64);
                    list.defer_copy(dst.as_mut_ptr(), src.as_ptr(), 64, StepFrom::CopyRegion);
                }
                RealCall::Fill => {
                    let (dst, src) = title.split_at_mut(64);
                    // Non-`FillTable` skips close-time holding and `title` is outside
                    // `pieces::RANGE`, so `defer_fill` records `Step::Fill` without the global host.
                    list.defer_fill(dst.as_mut_ptr(), src.as_ptr(), 64, StepFrom::FillUpload);
                }
                RealCall::Run => list.defer(|| {}),
                RealCall::Host => list.defer_host(|| {}),
                RealCall::HostRead => list.defer_host_read(title[64..].as_ptr(), 64, || {}),
                &RealCall::GpuWrite(i, address, len) => list.defer_gpu_write(&copies[i], address, len),
                &RealCall::Refresh(i, address, len) => {
                    list.defer_refresh(&copies[i], address, len, real_ask(len));
                }
                &RealCall::Exact(i, address, len) => {
                    list.defer_exact(&copies[i], address, len, real_ask(len));
                }
                RealCall::Batch(asks) if shared => list.defer_refresh_shared(asks.clone()),
                RealCall::Batch(asks) => {
                    let asks: Vec<_> = asks
                        .iter()
                        .map(|(copy, address, len, ask)| (copy, *address, *len, *ask))
                        .collect();
                    list.defer_refresh_many(&asks);
                }
            }
        }
    }

    /// The real glue of the shared refreshes (`HostList::defer_refresh_shared`,
    /// `Step::view`, `Deferred::expand_shared`), not a copy of the recorder:
    /// two real lists record the same calls through the real `HostList`
    /// API, one with `defer_refresh_many`, one with `defer_refresh_shared`,
    /// with title copies, work and other steps before, between and after
    /// the batches. Expanded, the shared list holds the very steps and
    /// `refreshed` set of the other. The host copies are real
    /// (`Shadow::pieces`, unwatched: no watched copy can be made without
    /// the host), so AskOnce over real steps is checked only to skip them.
    #[test]
    fn real_lists_refresh_shared_equals_refresh_many() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

        // A real list needs a D3D12 device: skip with a message unless
        // `LARP_TEST_REQUIRE_DEVICE` is set to fail instead.
        let Some((device, _alloc, _list)) = HostList::test_direct_list() else {
            skip_without_d3d12_device("real_lists_refresh_shared_equals_refresh_many");
            return;
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 1 << 16,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain default buffer creation on the test device.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .unwrap();
        }
        let buffer = buffer.unwrap();
        let copies: Vec<std::sync::Arc<crate::shadow::Shadow>> = (0..4u64)
            .map(|i| {
                std::sync::Arc::new(crate::shadow::Shadow::pieces(
                    buffer.clone(),
                    (i + 1) << 16,
                    1 << 16,
                ))
            })
            .collect();
        let key = |i: usize| std::sync::Arc::as_ptr(&copies[i]) as usize;
        let batch = |asks: &[(usize, usize, usize)]| -> SharedRefreshes {
            asks.iter()
                .map(|&(i, address, len)| (copies[i].clone(), address, len, real_ask(len)))
                .collect()
        };
        let mut title = [0u8; 128];
        let (copy_dst, copy_src) = (title.as_ptr() as usize, title.as_ptr() as usize + 64);

        // Records `calls` both ways on two fresh lists and checks them:
        // the expanded steps of the shared list as recorded with
        // `defer_refresh_many`. Gives the expanded steps.
        let mut check = |name: &str, calls: &[RealCall]| -> Vec<(&'static str, usize, usize, usize)> {
            let (Some((_many_alloc, many)), Some((_shared_alloc, shared))) = (
                HostList::test_direct_list_on(&device),
                HostList::test_direct_list_on(&device),
            ) else {
                panic!("{name}: two lists on the test device");
            };
            record_real(&many, &copies, calls, false, &mut title);
            record_real(&shared, &copies, calls, true, &mut title);
            let batches = calls
                .iter()
                .filter(|c| matches!(c, RealCall::Batch(asks) if !asks.is_empty()))
                .count();
            {
                let recorded = shared.deferred();
                assert_eq!(
                    recorded
                        .copies
                        .iter()
                        .filter(|s| matches!(s, Step::RefreshShared(_)))
                        .count(),
                    batches,
                    "{name}: one shared step per batch"
                );
                assert_eq!(recorded.shared_refreshes, batches > 0, "{name}: batch to expand");
                // AskOnce reads the batches in place (unexpanded): these
                // copies are unwatched, so nothing is asked either way.
                for steps in [&recorded.copies, &many.deferred().copies] {
                    let mut spans: FastMap<usize, (usize, usize)> = FastMap::default();
                    ask_once_spans(steps, &mut spans);
                    assert!(spans.is_empty(), "{name}: unwatched copies asked for: {spans:?}");
                }
            }
            // The submission's start (`Host::submit`) on both lists: only the
            // shared one has anything to expand.
            many.deferred().expand_shared();
            shared.deferred().expand_shared();
            let (many, shared) = (many.deferred(), shared.deferred());
            let expected: Vec<_> = many.copies.iter().map(real_step).collect();
            let expanded: Vec<_> = shared.copies.iter().map(real_step).collect();
            assert_eq!(expanded, expected, "{name}: expanded steps");
            assert_eq!(shared.refreshed, many.refreshed, "{name}: refreshed set");
            assert!(!shared.shared_refreshes, "{name}: expanded once");
            assert!(
                !expanded.iter().any(|s| s.0 == "shared"),
                "{name}: no batch left"
            );
            expected
        };

        let b1 = batch(&[(0, 0, 64), (1, 64, 64), (0, 0, 64)]);
        // A batch alone: the list's first and last step.
        assert_eq!(
            check("batch alone", &[RealCall::Batch(b1.clone())]),
            vec![("refresh", key(0), 0, 64), ("refresh", key(1), 64, 64)]
        );
        // Around the batch boundaries, worked out by hand: a single refresh
        // before the batch takes its key; one after it of a batch's key is
        // dropped; a copy or work empties the set, while `defer_host`,
        // `defer_fill` and `defer_host_read` do not.
        assert_eq!(
            check(
                "around boundaries",
                &[
                    RealCall::Refresh(1, 64, 64),
                    RealCall::Fill,
                    RealCall::Batch(b1.clone()),
                    RealCall::HostRead,
                    RealCall::Refresh(0, 0, 64),
                    RealCall::Host,
                    RealCall::Copy,
                    RealCall::Batch(b1.clone()),
                    RealCall::Fill,
                    RealCall::Refresh(1, 64, 64),
                    RealCall::Run,
                    RealCall::Batch(b1.clone()),
                    RealCall::HostRead,
                    RealCall::Refresh(0, 0, 64),
                ]
            ),
            vec![
                ("refresh", key(1), 64, 64),
                ("fill", copy_dst, copy_src, 64),
                ("refresh", key(0), 0, 64),
                ("host_read", 0, copy_src, 64),
                ("host", 0, 0, 0),
                ("copy", copy_dst, copy_src, 64),
                ("refresh", key(0), 0, 64),
                ("refresh", key(1), 64, 64),
                ("fill", copy_dst, copy_src, 64),
                ("run", 0, 0, 0),
                ("refresh", key(0), 0, 64),
                ("refresh", key(1), 64, 64),
                ("host_read", 0, copy_src, 64),
            ]
        );
        // Steps before the boundary before the first batch stay as they
        // are; an exact refresh is apart from a plain one of the same
        // range; shader writes and host reads are no boundaries.
        assert_eq!(
            check(
                "exact and prefix",
                &[
                    RealCall::Refresh(2, 128, 64),
                    RealCall::Refresh(2, 128, 64),
                    RealCall::Exact(0, 0, 64),
                    RealCall::Copy,
                    RealCall::Exact(0, 0, 64),
                    RealCall::GpuWrite(3, 0, 32),
                    RealCall::HostRead,
                    RealCall::Batch(b1.clone()),
                    RealCall::Exact(0, 0, 64),
                    RealCall::Batch(batch(&[(2, 128, 64), (1, 64, 64)])),
                    RealCall::Copy,
                ]
            ),
            vec![
                ("refresh", key(2), 128, 64),
                ("exact", key(0), 0, 64),
                ("copy", copy_dst, copy_src, 64),
                ("exact", key(0), 0, 64),
                ("gpu_write", key(3), 0, 32),
                ("host_read", 0, copy_src, 64),
                ("refresh", key(0), 0, 64),
                ("refresh", key(1), 64, 64),
                ("refresh", key(2), 128, 64),
                ("copy", copy_dst, copy_src, 64),
            ]
        );
        // An empty batch records nothing either way.
        assert_eq!(
            check(
                "empty batch",
                &[RealCall::Copy, RealCall::Batch(batch(&[])), RealCall::Refresh(3, 0, 64)]
            ),
            vec![("copy", copy_dst, copy_src, 64), ("refresh", key(3), 0, 64)]
        );

        // Seeded mixes (xorshift64*): few copies and ranges, so duplicates
        // in and across batches, and a batch shared by the calls of a seed.
        struct Rng(u64);
        impl Rng {
            fn below(&mut self, n: u64) -> usize {
                self.0 ^= self.0 >> 12;
                self.0 ^= self.0 << 25;
                self.0 ^= self.0 >> 27;
                (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) % n) as usize
            }
            fn ask(&mut self) -> (usize, usize, usize) {
                (self.below(4), 64 * self.below(4), 64 * (1 + self.below(2)))
            }
        }
        let (mut batches, mut kinds) = (0usize, [0usize; 2]);
        for seed in 1..=150u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let common_asks: Vec<_> = (0..1 + rng.below(6)).map(|_| rng.ask()).collect();
            let common = batch(&common_asks);
            let mut calls = Vec::new();
            for _ in 0..rng.below(24) {
                let (i, address, len) = rng.ask();
                calls.push(match rng.below(22) {
                    0 | 1 => RealCall::Copy,
                    2 => RealCall::Fill,
                    3 => RealCall::Run,
                    4 => RealCall::Host,
                    5 => RealCall::HostRead,
                    6 => RealCall::GpuWrite(i, address, len),
                    7..=10 => RealCall::Refresh(i, address, len),
                    11 | 12 => RealCall::Exact(i, address, len),
                    13..=16 => RealCall::Batch(common.clone()),
                    _ => {
                        let asks: Vec<_> = (0..rng.below(6)).map(|_| rng.ask()).collect();
                        RealCall::Batch(batch(&asks))
                    }
                });
            }
            batches += calls
                .iter()
                .filter(|c| matches!(c, RealCall::Batch(asks) if !asks.is_empty()))
                .count();
            for step in check(&format!("seed {seed}"), &calls) {
                kinds[usize::from(step.0 == "refresh")] += 1;
            }
        }
        // The mixes did hold non-empty batches, refreshes and other steps.
        assert!(batches > 300, "non-empty batches recorded: {batches}");
        assert!(kinds[0] > 0 && kinds[1] > 0, "other and refresh steps: {kinds:?}");

        // Diagnostics: the repeat check's question expands the batches
        // first, and so answers as for `defer_refresh_many`.
        #[cfg(feature = "diagnostics")]
        {
            let (Some((_many_alloc, many)), Some((_shared_alloc, shared))) = (
                HostList::test_direct_list_on(&device),
                HostList::test_direct_list_on(&device),
            ) else {
                panic!("two lists on the test device");
            };
            let calls = [
                RealCall::Refresh(3, 0, 64),
                RealCall::Batch(b1.clone()),
                RealCall::Copy,
                RealCall::Batch(batch(&[(2, 128, 64)])),
            ];
            record_real(&many, &copies, &calls, false, &mut title);
            record_real(&shared, &copies, &calls, true, &mut title);
            for (i, address, len) in [(0, 0, 64), (1, 64, 64), (2, 128, 64), (3, 0, 64)] {
                assert_eq!(
                    shared.refresh_asked(&copies[i], address, len),
                    many.refresh_asked(&copies[i], address, len),
                    "refresh asked: copy {i}, {address:#x}+{len}"
                );
            }
            assert!(shared.refresh_asked(&copies[2], 128, 64));
            assert!(!shared.refresh_asked(&copies[0], 0, 64));
        }
    }

    #[test]
    fn format_submit_phase_line_exact_fields_and_zero_frames_safe() {
        use crate::submitphase::{Drainer, Snapshot, SubPhase};

        let mut snap = Snapshot::default();
        // 10 frames: 1_000_000 ns = 0.10 ms/frame.
        let ms_per_frame = |ms: u64| ms * 10 * 1_000_000;
        let hundredths_per_frame = |hundredths: u64| hundredths * 10 * 10_000;

        // Title thread (class 0)
        snap.phases_ns[0][SubPhase::LockWait as usize] = hundredths_per_frame(11);
        snap.phases_ns[0][SubPhase::WriteWatch as usize] = hundredths_per_frame(22);
        snap.phases_ns[0][SubPhase::ShadowRefresh as usize] = hundredths_per_frame(33);
        snap.phases_ns[0][SubPhase::Snapshots as usize] = hundredths_per_frame(44);
        snap.phases_ns[0][SubPhase::HeapFeed as usize] = hundredths_per_frame(55);
        snap.phases_ns[0][SubPhase::PiecesSend as usize] = hundredths_per_frame(66);
        snap.phases_ns[0][SubPhase::TextureSend as usize] = hundredths_per_frame(77);
        snap.phases_ns[0][SubPhase::SmallSend as usize] = hundredths_per_frame(88);
        snap.phases_ns[0][SubPhase::SendPlan as usize] = hundredths_per_frame(99);
        snap.phases_ns[0][SubPhase::CmdExecute as usize] = ms_per_frame(1) + hundredths_per_frame(10);
        // "other" on title = Plan + Blocked + Preludes = 0.05 + 0.07 + 0.08 = 0.20 ms/frame
        snap.phases_ns[0][SubPhase::Plan as usize] = hundredths_per_frame(5);
        snap.phases_ns[0][SubPhase::Blocked as usize] = hundredths_per_frame(7);
        snap.phases_ns[0][SubPhase::Preludes as usize] = hundredths_per_frame(8);

        // Worker thread (class 1)
        snap.phases_ns[1][SubPhase::LockWait as usize] = hundredths_per_frame(1);
        snap.phases_ns[1][SubPhase::WriteWatch as usize] = hundredths_per_frame(2);
        snap.phases_ns[1][SubPhase::ShadowRefresh as usize] = hundredths_per_frame(3);
        snap.phases_ns[1][SubPhase::Snapshots as usize] = hundredths_per_frame(4);
        snap.phases_ns[1][SubPhase::HeapFeed as usize] = hundredths_per_frame(5);
        snap.phases_ns[1][SubPhase::PiecesSend as usize] = hundredths_per_frame(6);
        snap.phases_ns[1][SubPhase::TextureSend as usize] = hundredths_per_frame(7);
        snap.phases_ns[1][SubPhase::SmallSend as usize] = hundredths_per_frame(8);
        snap.phases_ns[1][SubPhase::SendPlan as usize] = hundredths_per_frame(9);
        snap.phases_ns[1][SubPhase::CmdExecute as usize] = hundredths_per_frame(10);
        // "other" on worker = ObjectSend + Sparse + Join + MostWait = 0.03 + 0.04 + 0.05 + 0.06 = 0.18
        snap.phases_ns[1][SubPhase::ObjectSend as usize] = hundredths_per_frame(3);
        snap.phases_ns[1][SubPhase::Sparse as usize] = hundredths_per_frame(4);
        snap.phases_ns[1][SubPhase::Join as usize] = hundredths_per_frame(5);
        snap.phases_ns[1][SubPhase::MostWait as usize] = hundredths_per_frame(6);

        snap.held_wait_ns = hundredths_per_frame(31);
        snap.feed_lock_wait_ns = hundredths_per_frame(37);
        snap.backpressure_ns = hundredths_per_frame(42);
        snap.drain_wait_ns[Drainer::Present as usize] = hundredths_per_frame(12);
        snap.drain_wait_ns[Drainer::ResourceRelease as usize] = hundredths_per_frame(23);
        snap.drain_wait_ns[Drainer::HeapRelease as usize] = hundredths_per_frame(34);
        snap.drain_wait_ns[Drainer::DescHeapRelease as usize] = hundredths_per_frame(45);
        snap.drain_wait_ns[Drainer::FenceRelease as usize] = hundredths_per_frame(56);
        snap.drain_wait_ns[Drainer::QueueRelease as usize] = hundredths_per_frame(67);
        snap.drain_wait_ns[Drainer::Settle as usize] = hundredths_per_frame(78);
        snap.drain_wait_ns[Drainer::Sync as usize] = hundredths_per_frame(89);
        snap.drain_wait_ns[Drainer::Other as usize] = hundredths_per_frame(90);

        // release_waited_us is in microseconds (10 frames => 10_000 us = 1.00 ms/frame).
        let release_us = [1_500, 2_500, 3_500, 4_500, 5_500];

        let line = format_submit_phase_line(10.0, &snap, release_us);
        assert_eq!(
            line,
            "submit phases (ms/frame): \
             title[lock_wait=0.11 write_watch=0.22 shadow_refresh=0.33 snapshots=0.44 heapfeed=0.55 \
             pieces=0.66 textures=0.77 small=0.88 send_plan=0.99 cmd_execute=1.10 other=0.20 \
             other_top=[preludes=0.08 blocked=0.07 plan=0.05]] \
             worker[lock_wait=0.01 write_watch=0.02 shadow_refresh=0.03 snapshots=0.04 heapfeed=0.05 \
             pieces=0.06 textures=0.07 small=0.08 send_plan=0.09 cmd_execute=0.10 other=0.18 \
             other_top=[most_wait=0.06 join=0.05 sparse=0.04]] | \
             waits: releasing=[q=0.15 p=0.25 f=0.35 h=0.45 w=0.55] held=0.31 feed_lock=0.37 backpressure=0.42 | \
             drain=[present=0.12 res=0.23 heap=0.34 descheap=0.45 fence=0.56 queue=0.67 settle=0.78 sync=0.89 other=0.90]"
        );

        for bad_frames in [0.0, -1.0, f64::NAN] {
            let zero_line = format_submit_phase_line(bad_frames, &snap, release_us);
            assert!(!zero_line.contains("NaN"), "unexpected NaN in {zero_line}");
            assert!(!zero_line.contains("inf"), "unexpected inf in {zero_line}");
            assert_eq!(
                zero_line,
                "submit phases (ms/frame): \
                 title[lock_wait=0.00 write_watch=0.00 shadow_refresh=0.00 snapshots=0.00 heapfeed=0.00 \
                 pieces=0.00 textures=0.00 small=0.00 send_plan=0.00 cmd_execute=0.00 other=0.00 \
                 other_top=[preludes=0.00 blocked=0.00 plan=0.00]] \
                 worker[lock_wait=0.00 write_watch=0.00 shadow_refresh=0.00 snapshots=0.00 heapfeed=0.00 \
                 pieces=0.00 textures=0.00 small=0.00 send_plan=0.00 cmd_execute=0.00 other=0.00 \
                 other_top=[most_wait=0.00 join=0.00 sparse=0.00]] | \
                 waits: releasing=[q=0.00 p=0.00 f=0.00 h=0.00 w=0.00] held=0.00 feed_lock=0.00 backpressure=0.00 | \
                 drain=[present=0.00 res=0.00 heap=0.00 descheap=0.00 fence=0.00 queue=0.00 settle=0.00 sync=0.00 other=0.00]"
            );
        }
    }

    #[test]
    fn format_submit_phase_line_names_top_three_other_phases_and_zero_frames_safe() {
        use crate::submitphase::{Snapshot, SubPhase};

        let mut snap = Snapshot::default();
        // 10 frames: 10_000 ns a frame = 0.01 ms/frame.
        let hundredths_per_frame = |hundredths: u64| hundredths * 10 * 10_000;
        // Worker `other` = 2.34 ms/frame over six phases; the three largest
        // are Flush 0.90, Preludes 0.60 and Touches 0.40 (Begin, 0.39, just
        // misses).
        snap.phases_ns[1][SubPhase::Flush as usize] = hundredths_per_frame(90);
        snap.phases_ns[1][SubPhase::Preludes as usize] = hundredths_per_frame(60);
        snap.phases_ns[1][SubPhase::Touches as usize] = hundredths_per_frame(40);
        snap.phases_ns[1][SubPhase::Begin as usize] = hundredths_per_frame(39);
        snap.phases_ns[1][SubPhase::After as usize] = hundredths_per_frame(3);
        snap.phases_ns[1][SubPhase::Sweep as usize] = hundredths_per_frame(2);
        // A large phase outside `other` is never among its three.
        snap.phases_ns[1][SubPhase::HeapFeed as usize] = hundredths_per_frame(500);
        // Title: one phase in `other`.
        snap.phases_ns[0][SubPhase::Plan as usize] = hundredths_per_frame(5);

        let line = format_submit_phase_line(10.0, &snap, [0; 5]);
        assert!(
            line.contains(
                "title[lock_wait=0.00 write_watch=0.00 shadow_refresh=0.00 snapshots=0.00 heapfeed=0.00 \
                 pieces=0.00 textures=0.00 small=0.00 send_plan=0.00 cmd_execute=0.00 other=0.05 \
                 other_top=[plan=0.05]]"
            ),
            "{line}"
        );
        assert!(
            line.contains(
                "worker[lock_wait=0.00 write_watch=0.00 shadow_refresh=0.00 snapshots=0.00 heapfeed=5.00 \
                 pieces=0.00 textures=0.00 small=0.00 send_plan=0.00 cmd_execute=0.00 other=2.34 \
                 other_top=[flush=0.90 preludes=0.60 touches=0.40]]"
            ),
            "{line}"
        );

        // No time in `other`: an empty list, never a made-up name.
        let empty = format_submit_phase_line(10.0, &Snapshot::default(), [0; 5]);
        assert!(
            empty.contains("other=0.00 other_top=[]] worker["),
            "{empty}"
        );
        assert!(empty.contains("other=0.00 other_top=[]] |"), "{empty}");

        // Zero, negative and NaN frames: the names still rank by time, every
        // figure is 0.00, never NaN or inf.
        for bad_frames in [0.0, -1.0, f64::NAN] {
            let zero_line = format_submit_phase_line(bad_frames, &snap, [0; 5]);
            assert!(!zero_line.contains("NaN"), "unexpected NaN in {zero_line}");
            assert!(!zero_line.contains("inf"), "unexpected inf in {zero_line}");
            assert!(
                zero_line.contains("other=0.00 other_top=[flush=0.00 preludes=0.00 touches=0.00]]"),
                "{zero_line}"
            );
            assert!(
                zero_line.contains("other=0.00 other_top=[plan=0.00]]"),
                "{zero_line}"
            );
        }
    }

    #[test]
    fn key_hasher_spreads_aligned_pointer_keys() {
        use std::hash::{BuildHasher, Hasher};

        const N: usize = 65_536;
        let build = FastHash::default();
        for stride in [16usize, 64usize] {
            let mut full_hashes = std::collections::HashSet::with_capacity(N);
            let mut low12 = [false; 4096];
            for k in 0..N {
                let key = k * stride;
                let mut h = build.build_hasher();
                h.write_usize(key);
                let out = h.finish();
                assert!(
                    full_hashes.insert(out),
                    "KeyHasher collision on stride={stride} at k={k} (key={key:#x}, hash={out:#x})"
                );
                low12[(out & 0xfff) as usize] = true;
            }
            assert_eq!(full_hashes.len(), N);
            let covered = low12.iter().filter(|&&b| b).count();
            assert!(
                covered >= 3_500,
                "KeyHasher low-12-bit coverage for stride={stride} too low: {covered}/4096"
            );
        }
    }
}
