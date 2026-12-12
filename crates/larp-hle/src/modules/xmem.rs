//! `xmem.dll`: console memory, served from host memory. The GPU side works
//! from CPU addresses (unified memory), so memory types and bandwidth
//! classes change nothing here; what constrains addresses (alignment,
//! 2 MiB pages, address-bit limits) is honoured.
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_COMMITMENT_LIMIT, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_DECOMMIT,
    MEM_EXTENDED_PARAMETER, MEM_FREE, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE,
    MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION,
    MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3, MemExtendedParameterAddressRequirements,
    PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT, SEC_RESERVE, UnmapViewOfFile2, VirtualAlloc,
    VirtualAlloc2, VirtualFree, VirtualQueryEx,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::core::BOOL;

use crate::{HleModule, hle_export};

const MIB: usize = 1 << 20;
/// Host virtual-memory page size (4 KiB), matching `MEM_COMMIT`/`MEM_DECOMMIT` alignment.
const OS_PAGE: usize = 4096;
/// Host virtual-memory allocation granularity (64 KiB), matching `MEM_RESERVE` alignment.
const ALLOC_GRANULARITY: usize = 64 * 1024;

fn align_down(addr: usize, align: usize) -> usize {
    addr & !(align - 1)
}

fn align_up(addr: usize, align: usize) -> usize {
    let mask = align - 1;
    match addr.checked_add(mask) {
        Some(v) => v & !mask,
        None => usize::MAX & !mask,
    }
}

/// Standard memory the title has handed to the system.
static TRANSFERRED: AtomicUsize = AtomicUsize::new(0);
/// Bytes currently allocated through [`XMemAllocDefault`] (host-heap path).
static HEAP_USED: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct VirtualEntry {
    size: usize,
    gpu_optimal: bool,
    generation: u64,
}

#[derive(Clone, Copy)]
struct VirtualReservation {
    size: usize,
    generation: u64,
    /// `true` when reserved via `XMemVirtualAlloc` with a non-null fixed base
    /// (`!constrained`), which currently skips `MEM_WRITE_WATCH`.
    fixed_base: bool,
}

#[derive(Default)]
struct VirtualState {
    /// Pairwise-disjoint committed [`XMemVirtualAlloc`] ranges owned by the
    /// title, keyed by page-aligned start (`start + size <= next_start`).
    allocs: BTreeMap<usize, VirtualEntry>,
    /// Reserved [`XMemVirtualAlloc`] bases (`base -> reservation`), including
    /// fixed-address `MEM_RESERVE`, so `VirtualFree(base, 0, MEM_RELEASE)`
    /// drops committed sub-ranges too.
    reservations: BTreeMap<usize, VirtualReservation>,
    /// Active address ranges `[start, end)` with a host `VirtualFree` or
    /// fixed-address `XMemVirtualAlloc` syscall in flight. Overlapping ops wait
    /// on [`VIRTUAL_IN_FLIGHT_CVAR`] while non-overlapping ops proceed without
    /// holding `VIRTUAL_STATE` across any syscall.
    in_flight: Vec<(u64, usize, usize)>,
    next_in_flight_id: u64,
    generation: u64,
}

/// Monotonically incremented on every tracked virtual-memory alloc or free
/// while holding `VIRTUAL_STATE`. Stamped onto [`VirtualCommitCache`] so an
/// unlocked `VirtualQueryEx` walk never stores stale totals across concurrent
/// mutations and any alloc/free immediately invalidates cached totals.
static VIRTUAL_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Committed [`XMemVirtualAlloc`] ranges owned by the title. Never held across
/// `VirtualQueryEx`, `VirtualFree`, `VirtualAlloc2`, or `larp_gpu::regions`:
/// stats queries snapshot this table briefly, walk unlocked, and cache the walk
/// result for [`VIRTUAL_COMMIT_CACHE_TTL`] only when [`VIRTUAL_GENERATION`] did
/// not advance during the walk.
static VIRTUAL_STATE: LazyLock<Mutex<VirtualState>> =
    LazyLock::new(|| Mutex::new(VirtualState::default()));

/// Signals waiters blocked on an overlapping entry in `VIRTUAL_STATE.in_flight`.
static VIRTUAL_IN_FLIGHT_CVAR: Condvar = Condvar::new();

/// How long [`XMemGetWorkingSetStatistics`] reuses a `VirtualQueryEx` walk
/// before refreshing against the host address space when no alloc/free occurred.
const VIRTUAL_COMMIT_CACHE_TTL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
struct VirtualCommitCache {
    at: Instant,
    generation: u64,
    total: usize,
    gpu_optimal: usize,
}

static VIRTUAL_COMMIT_CACHE: Mutex<Option<VirtualCommitCache>> = Mutex::new(None);
/// Number of `VirtualQueryEx` walks performed (for cache tests).
static VIRTUAL_WALK_COUNT: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static VIRTUAL_QUERY_COUNT: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static VIRTUAL_QUERY_WHILE_LOCKED: AtomicU64 = AtomicU64::new(0);

/// Thin wrapper around `VirtualQueryEx` so tests can verify that no query ever
/// runs while `VIRTUAL_STATE` is held.
fn query_virtual_memory(
    process: HANDLE,
    addr: *const c_void,
    mbi: &mut MEMORY_BASIC_INFORMATION,
) -> usize {
    #[cfg(test)]
    {
        VIRTUAL_QUERY_COUNT.fetch_add(1, Ordering::Relaxed);
        if matches!(VIRTUAL_STATE.try_lock(), Err(std::sync::TryLockError::WouldBlock)) {
            VIRTUAL_QUERY_WHILE_LOCKED.fetch_add(1, Ordering::Relaxed);
        }
    }
    // SAFETY: querying our own process address space into `mbi`.
    unsafe { VirtualQueryEx(process, addr, mbi, size_of::<MEMORY_BASIC_INFORMATION>()) }
}

/// Resolves the OS allocation span `[page_base, alloc_end)` by walking
/// contiguous `VirtualQueryEx` regions sharing `page_base`'s `AllocationBase`.
/// Always called without holding `VIRTUAL_STATE`.
///
/// Returns `None` when `page_base` is `MEM_FREE`, unqueryable, or (for
/// `MEM_RELEASE`) not the start of its OS allocation (`AllocationBase != page_base`).
fn query_os_allocation_span(page_base: usize, is_release: bool) -> Option<(usize, usize)> {
    // SAFETY: pseudo-handle for the current process.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: plain zeroed Windows struct.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = query_virtual_memory(process, page_base as *const c_void, &mut mbi);
    if ok == 0 || mbi.RegionSize == 0 || mbi.State == MEM_FREE {
        return None;
    }
    let alloc_base = mbi.AllocationBase as usize;
    if is_release && alloc_base != page_base {
        return None;
    }
    let mut span_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
    while span_end > page_base {
        // SAFETY: plain zeroed Windows struct.
        let mut next_mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let next_ok = query_virtual_memory(process, span_end as *const c_void, &mut next_mbi);
        if next_ok == 0
            || next_mbi.RegionSize == 0
            || next_mbi.State == MEM_FREE
            || next_mbi.AllocationBase as usize != alloc_base
        {
            break;
        }
        let next_end = (next_mbi.BaseAddress as usize).saturating_add(next_mbi.RegionSize);
        if next_end <= span_end {
            break;
        }
        span_end = next_end;
    }
    (span_end > page_base).then_some((page_base, span_end))
}

/// Panic-safe guard for an entry registered in `VIRTUAL_STATE.in_flight`.
struct InFlightRangeGuard {
    id: Option<u64>,
}

impl InFlightRangeGuard {
    fn from_id(id: u64) -> Self {
        Self { id: Some(id) }
    }

    /// Waits while any overlapping range is in flight, registers `[start, end)`,
    /// and drops `VIRTUAL_STATE` before returning.
    fn acquire(start: usize, end: usize) -> Self {
        let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        while state.overlaps_in_flight(start, end) {
            state = VIRTUAL_IN_FLIGHT_CVAR
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
        let id = state.register_in_flight(start, end);
        Self::from_id(id)
    }

    /// Unregisters the range using an already-held `VIRTUAL_STATE` guard so
    /// completion bookkeeping and unregister happen in one lock acquisition.
    /// Caller must call `VIRTUAL_IN_FLIGHT_CVAR.notify_all()` after dropping `state`.
    fn release_locked(&mut self, state: &mut VirtualState) -> bool {
        if let Some(id) = self.id.take() {
            state.unregister_in_flight(id);
            true
        } else {
            false
        }
    }
}

impl Drop for InFlightRangeGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
            state.unregister_in_flight(id);
            drop(state);
            VIRTUAL_IN_FLIGHT_CVAR.notify_all();
        }
    }
}

impl VirtualState {
    fn next_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn publish_generation(&self) {
        VIRTUAL_GENERATION.store(self.generation, Ordering::Release);
    }

    fn overlaps_in_flight(&self, start: usize, end: usize) -> bool {
        end > start
            && self
                .in_flight
                .iter()
                .any(|&(_, f_start, f_end)| start < f_end && f_start < end)
    }

    fn register_in_flight(&mut self, start: usize, end: usize) -> u64 {
        self.next_in_flight_id = self.next_in_flight_id.wrapping_add(1);
        let id = self.next_in_flight_id;
        self.in_flight.push((id, start, end));
        id
    }

    fn unregister_in_flight(&mut self, id: u64) {
        if let Some(pos) = self
            .in_flight
            .iter()
            .position(|&(entry_id, _, _)| entry_id == id)
        {
            self.in_flight.swap_remove(pos);
        }
    }

    /// Returns the base address of the reservation containing `addr`, if any.
    fn reservation_base_of(&self, addr: usize) -> Option<usize> {
        self.reservations
            .range(..=addr)
            .next_back()
            .filter(|&(&base, res)| addr < base.saturating_add(res.size))
            .map(|(&base, _)| base)
    }

    /// Returns `true` if any tracked committed range intersects `[start, end)`.
    #[cfg(test)]
    fn intersects_allocs(&self, start: usize, end: usize) -> bool {
        if end <= start {
            return false;
        }
        if let Some((&prev_base, prev)) = self.allocs.range(..start).next_back()
            && prev_base.saturating_add(prev.size) > start
        {
            return true;
        }
        self.allocs.range(start..end).next().is_some()
    }

    /// Removes any portion of tracked committed ranges intersecting `[start, end)`,
    /// splitting partial overlaps into disjoint left/right remainders.
    /// Returns `true` if `allocs` changed.
    fn remove_range(&mut self, start: usize, end: usize, generation: u64) -> bool {
        if end <= start {
            return false;
        }
        let mut hit = Vec::new();
        if let Some((&prev_base, prev)) = self.allocs.range(..start).next_back()
            && prev_base.saturating_add(prev.size) > start
        {
            hit.push(prev_base);
        }
        hit.extend(self.allocs.range(start..end).map(|(&k, _)| k));
        if hit.is_empty() {
            return false;
        }
        for k in hit {
            let Some(entry) = self.allocs.remove(&k) else {
                continue;
            };
            let entry_end = k.saturating_add(entry.size);
            if k < start {
                self.allocs.insert(
                    k,
                    VirtualEntry {
                        size: start - k,
                        gpu_optimal: entry.gpu_optimal,
                        generation,
                    },
                );
            }
            if entry_end > end {
                self.allocs.insert(
                    end,
                    VirtualEntry {
                        size: entry_end - end,
                        gpu_optimal: entry.gpu_optimal,
                        generation,
                    },
                );
            }
        }
        true
    }

    /// Returns the `(base, size)` of the live fixed-base (`!constrained`)
    /// reservation containing `addr`, if any.
    fn fixed_base_reservation_at(&self, addr: usize) -> Option<(usize, usize)> {
        self.reservations
            .range(..=addr)
            .next_back()
            .filter(|&(&base, res)| res.fixed_base && addr < base.saturating_add(res.size))
            .map(|(&base, res)| (base, res.size))
    }

    /// Records a brand-new `MEM_RESERVE` over `[start, end)`. Because the host
    /// only succeeds a `MEM_RESERVE` on `MEM_FREE` pages, any stale prior
    /// reservations or committed entries overlapping `[start, end)` are cleared.
    fn record_reserve(&mut self, start: usize, end: usize, generation: u64, fixed_base: bool) {
        if end <= start {
            return;
        }
        let mut stale_res = Vec::new();
        if let Some((&prev_base, prev)) = self.reservations.range(..start).next_back()
            && prev_base.saturating_add(prev.size) > start
        {
            stale_res.push(prev_base);
        }
        stale_res.extend(self.reservations.range(start..end).map(|(&k, _)| k));
        for k in stale_res {
            self.reservations.remove(&k);
        }
        self.remove_range(start, end, generation);
        self.reservations.insert(
            start,
            VirtualReservation {
                size: end - start,
                generation,
                fixed_base,
            },
        );
    }

    /// Records `[start, end)` as committed with `gpu_optimal`, splitting any
    /// overlapping intervals so `allocs` stays strictly disjoint and per-range
    /// `gpu_optimal` flags always match the latest commit. Adjacent entries in
    /// the same reservation with the same `gpu_optimal` flag are merged.
    fn record_commit(
        &mut self,
        mut start: usize,
        mut end: usize,
        gpu_optimal: bool,
        generation: u64,
    ) {
        if end <= start {
            return;
        }
        self.remove_range(start, end, generation);
        let res_base = self.reservation_base_of(start);
        if let Some((&left_start, &left_entry)) = self.allocs.range(..start).next_back()
            && left_start.saturating_add(left_entry.size) == start
            && left_entry.gpu_optimal == gpu_optimal
            && res_base.is_some()
            && self.reservation_base_of(left_start) == res_base
        {
            self.allocs.remove(&left_start);
            start = left_start;
        }
        if let Some(&right_entry) = self.allocs.get(&end)
            && right_entry.gpu_optimal == gpu_optimal
            && res_base.is_some()
            && self.reservation_base_of(end) == res_base
        {
            self.allocs.remove(&end);
            end = end.saturating_add(right_entry.size);
        }
        self.allocs.insert(
            start,
            VirtualEntry {
                size: end - start,
                gpu_optimal,
                generation,
            },
        );
    }

    /// Returns the page-aligned span `[page_base, res_end)` when `page_base` is
    /// covered by a tracked reservation in `reservations`, avoiding any
    /// `VirtualQueryEx` call on `MEM_RELEASE` or full (`size == 0`) `MEM_DECOMMIT`.
    fn reservation_free_span(&self, page_base: usize, is_release: bool) -> Option<(usize, usize)> {
        if is_release {
            let res = self.reservations.get(&page_base)?;
            let end = page_base.saturating_add(res.size);
            (end > page_base).then_some((page_base, end))
        } else {
            let (&res_base, res) = self
                .reservations
                .range(..=page_base)
                .next_back()
                .filter(|&(&b, r)| page_base < b.saturating_add(r.size))?;
            let end = res_base.saturating_add(res.size);
            (end > page_base).then_some((page_base, end))
        }
    }

    fn note_free(&mut self, page_base: usize, span_start: usize, span_end: usize, is_release: bool) {
        let next_gen = self.generation.wrapping_add(1);
        let mut changed = false;
        if is_release {
            let stale_res: Vec<usize> = self
                .reservations
                .range(page_base..span_end.max(page_base.saturating_add(1)))
                .map(|(&k, _)| k)
                .collect();
            for k in stale_res {
                if self.reservations.remove(&k).is_some() {
                    changed = true;
                }
            }
        }
        if span_end > span_start {
            changed |= self.remove_range(span_start, span_end, next_gen);
        }
        if changed {
            self.generation = next_gen;
            self.publish_generation();
        }
    }
}

/// Executes the host `VirtualFree` under a per-range in-flight lock so
/// overlapping `XMemVirtualAlloc` / `VirtualFree` operations serialize cleanly
/// without holding `VIRTUAL_STATE` across `VirtualQueryEx` or `host_free`.
/// Placeholder ops and null/no-op calls bypass `VIRTUAL_STATE` completely;
/// non-overlapping operations never wait on each other.
pub(crate) fn virtual_free_tracked(
    address: *mut c_void,
    size: usize,
    free_type: u32,
    host_free: impl FnOnce(*mut c_void, usize, u32) -> i32,
) -> i32 {
    let base = address as usize;
    let is_release = free_type & MEM_RELEASE != 0;
    let is_decommit = free_type & MEM_DECOMMIT != 0;
    if base == 0
        || free_type & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) != 0
        || (!is_release && !is_decommit)
    {
        return host_free(address, size, free_type);
    }

    let page_base = align_down(base, OS_PAGE);

    let (span_start, span_end, mut guard) = if !is_release && size > 0 {
        let span_start = page_base;
        let span_end = align_up(base.saturating_add(size), OS_PAGE);
        if span_end <= span_start {
            return host_free(address, size, free_type);
        }
        let guard = InFlightRangeGuard::acquire(span_start, span_end);
        (span_start, span_end, guard)
    } else {
        // MEM_RELEASE or full (`size == 0`) MEM_DECOMMIT.
        // Short-circuit via `reservations` when `page_base` is tracked;
        // otherwise drop `VIRTUAL_STATE` and query the OS allocation span unlocked.
        let mut queried_span: Option<(usize, usize)> = None;
        let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let span = match (state.reservation_free_span(page_base, is_release), queried_span) {
                (Some((rs, re)), Some((qs, qe))) => Some((rs.min(qs), re.max(qe))),
                (Some(r), None) => Some(r),
                (None, Some(q)) => Some(q),
                (None, None) => None,
            };
            let Some((span_start, span_end)) = span else {
                drop(state);
                let Some(os_span) = query_os_allocation_span(page_base, is_release) else {
                    return host_free(address, size, free_type);
                };
                queried_span = Some(os_span);
                state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
                continue;
            };
            if state.overlaps_in_flight(span_start, span_end) {
                state = VIRTUAL_IN_FLIGHT_CVAR
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let id = state.register_in_flight(span_start, span_end);
            drop(state);
            break (span_start, span_end, InFlightRangeGuard::from_id(id));
        }
    };

    let ok = host_free(address, size, free_type);

    let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if ok != 0 {
        state.note_free(page_base, span_start, span_end, is_release);
    }
    let released = guard.release_locked(&mut state);
    drop(state);
    if released {
        VIRTUAL_IN_FLIGHT_CVAR.notify_all();
    }
    ok
}

// Console additions to the host's flags.
/// 2 MiB pages; the host reads this bit as large pages, which need a
/// privilege.
const PAGES_2M: u32 = 0x2000_0000;
/// With `PAGES_2M`: 64 KiB pages; the host reads it as AWE memory.
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
/// The host's protection constants and `PAGE_GUARD`. Above them the console
/// adds GPU access bits (0x800-0x40000). Write-combining and uncached are
/// dropped too: our GPU side reads this memory through the CPU.
const HOST_PROTECTION: u32 = 0x1ff;
/// XMem flags of memory both processors reach: all of ours.
const GRAPHICS: u64 = 3;
/// XMem flag bit of 32-bit graphics memory.
const ADDRESS_32BIT: u64 = 4;
/// The host's write watching (not in windows-sys' memory module).
const MEM_WRITE_WATCH: u32 = 0x20_0000;
/// With `MEM_RELEASE`: joins placeholders that lie side by side (not in
/// windows-sys' memory module).
const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;

/// The addresses XMem `flags` allow, first and last: the low 4 GiB for
/// 32-bit memory; else from 4 GiB (kept for 32-bit requests, which the
/// title's big pools would otherwise crowd out) up to 46 down to 40 bits
/// from the field at bit 12, or 40 bits without one: the console keeps
/// title memory there, and its ray-tracing structures must be (
/// the title's BVH builder refuses one above; the title asks for its GPU heap
/// with no field). Decision 0001.
fn address_range(flags: u64) -> (usize, usize) {
    let bits = match (flags & ADDRESS_32BIT, flags >> 12 & 7) {
        (0, 0) => 40,
        (0, field) => 47 - field,
        _ => return (0, u32::MAX as usize),
    };
    (1 << 32, (1 << bits) - 1)
}

pub extern "system" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    let (asked_kind, asked_protect) = (kind, protect);
    let (lowest, highest) = address_range(flags);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M {
            2 * MIB
        } else {
            0
        },
    };
    let mut protect = match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    };
    // A reservation of 64 KiB pages takes physical pages later
    // (`XMemMapPhysicalPages`); on the host only a placeholder can.
    // shortcut: committing part of such a reservation later would fail
    // (the title's 23 calls never do); replace that part of the
    // placeholder then.
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    if placeholder {
        if kind & MEM_REPLACE_PLACEHOLDER != 0 {
            // Part of a placeholder the title split: it stays one.
            larp_gpu::regions::reserved(base as usize, size, asked_kind, flags, asked_protect, true);
            return base;
        }
        protect = PAGE_NOACCESS;
    }
    let mut kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    // The write-combined heap is committed as the title allocates from it
    // (`larp_gpu::wcdemand`), where its allocator's entries are hooked.
    let on_demand = base.is_null() && larp_gpu::wcdemand::on_demand(asked_kind, flags, asked_protect);
    if on_demand {
        kind &= !MEM_COMMIT;
    }
    if placeholder {
        kind |= MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
    }
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    // Address requirements apply to reservations at an address of our choice.
    let constrained = base.is_null();
    if constrained {
        kind |= MEM_RESERVE;
        // The GPU side copies only the pages the title wrote since its last
        // copy (`larp_gpu`, decision 0007); placeholders cannot be
        // watched (their physical-page views are copied whole).
        if kind & MEM_RESERVE_PLACEHOLDER == 0 {
            kind |= MEM_WRITE_WATCH;
        }
    }
    let is_reserve = kind & MEM_RESERVE != 0;
    let is_commit = kind & MEM_COMMIT != 0;
    let track_virtual = !on_demand && !placeholder && size > 0 && (is_reserve || is_commit);
    let mut in_flight_guard = if track_virtual && !base.is_null() {
        let base_addr = base as usize;
        let lock_align = if is_reserve { ALLOC_GRANULARITY } else { OS_PAGE };
        let lock_start = align_down(base_addr, lock_align);
        let lock_end = align_up(base_addr.saturating_add(size), lock_align);
        (lock_end > lock_start).then(|| InFlightRangeGuard::acquire(lock_start, lock_end))
    } else {
        None
    };

    // SAFETY: the title's own arguments, cleaned of console bits; the
    // parameter points at `requirements`, which outlives the call.
    let at = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            base,
            size,
            kind,
            protect,
            if constrained {
                &mut parameter
            } else {
                std::ptr::null_mut()
            },
            constrained.into(),
        )
    };
    if base.is_null() {
        tracing::debug!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc: placed by the host"
        );
    }
    if !at.is_null() {
        if track_virtual {
            let at_addr = at as usize;
            let req_end = if base.is_null() {
                at_addr.saturating_add(size)
            } else {
                (base as usize)
                    .saturating_add(size)
                    .max(at_addr.saturating_add(size))
            };
            let res_end = align_up(req_end, ALLOC_GRANULARITY);
            let commit_end = align_up(req_end, OS_PAGE);
            let record_end = if is_reserve { res_end } else { commit_end };
            let gpu_optimal = flags & GRAPHICS != 0;

            if in_flight_guard.is_some() {
                // Non-null base: keep `regions::reserved` inside the same
                // registered in-flight window with `VIRTUAL_STATE` unlocked,
                // then record and unregister in one lock acquisition.
                larp_gpu::regions::reserved(
                    at_addr,
                    size,
                    asked_kind,
                    flags,
                    asked_protect,
                    true,
                );
                let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
                let generation = state.next_generation();
                if is_reserve {
                    state.record_reserve(at_addr, res_end, generation, !constrained);
                }
                if is_commit {
                    state.record_commit(at_addr, commit_end, gpu_optimal, generation);
                }
                state.publish_generation();
                let released = in_flight_guard
                    .as_mut()
                    .is_some_and(|g| g.release_locked(&mut state));
                drop(state);
                if released {
                    VIRTUAL_IN_FLIGHT_CVAR.notify_all();
                }
            } else {
                // Null base: if the host just handed out an address from a
                // concurrent in-flight `VirtualFree`, wait for that free to
                // finish `note_free` before recording our brand-new live entry.
                let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
                while state.overlaps_in_flight(at_addr, record_end) {
                    state = VIRTUAL_IN_FLIGHT_CVAR
                        .wait(state)
                        .unwrap_or_else(|e| e.into_inner());
                }
                let generation = state.next_generation();
                if is_reserve {
                    state.record_reserve(at_addr, res_end, generation, !constrained);
                }
                if is_commit {
                    state.record_commit(at_addr, commit_end, gpu_optimal, generation);
                }
                state.publish_generation();
                drop(state);
                larp_gpu::regions::reserved(
                    at_addr,
                    size,
                    asked_kind,
                    flags,
                    asked_protect,
                    false,
                );
            }
        } else {
            drop(in_flight_guard);
            larp_gpu::regions::reserved(
                at as usize,
                size,
                asked_kind,
                flags,
                asked_protect,
                !base.is_null(),
            );
        }
    } else {
        drop(in_flight_guard);
    }
    if on_demand && !at.is_null() {
        larp_gpu::wcdemand::reserved(at as usize, size, protect);
    }
    // What physical pages are mapped into, for their places
    // (`Physical::wanted`).
    if kind & MEM_RESERVE_PLACEHOLDER != 0 && !at.is_null() {
        physical().reservations.insert(at as usize, size);
    }
    at
}

/// `MEMORY_BASIC_INFORMATION` (the console's first 0x30 bytes are the
/// same), then the XMem flags and tag.
#[repr(C)]
pub struct BasicInformation {
    host: MEMORY_BASIC_INFORMATION,
    flags: u64,
    tag_code: u32,
    tag: [u8; 4],
}

// shortcut: every committed page reports graphics memory and no tag, since
// all of it is GPU-reachable here (the title's BVH builder, the
// only caller, wants graphics memory); remember the flags of
// `XMemVirtualAlloc` regions if a title tells CPU-only memory apart.
pub extern "system" fn XMemVirtualQuery(
    process: HANDLE,
    address: *const c_void,
    out: *mut BasicInformation,
) -> BOOL {
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: the title passes room for the whole structure; the host
    // fails on a null one.
    unsafe {
        if VirtualQueryEx(process, address, out.cast(), size) == 0 {
            return 0;
        }
        let info = &mut *out;
        info.flags = if info.host.State == MEM_COMMIT {
            GRAPHICS
        } else {
            0
        };
        info.tag_code = 0;
        info.tag = [0; 4];
    }
    1
}

// `XMemAlloc` attributes: alignment as log2 (5 bits at 24, 4 bytes and up
// from 2), then the memory type, then bit 33: a 32-bit address.
const ALIGNMENT_SHIFT: u64 = 24;
const ALLOC_32BIT: u64 = 1 << 33;
/// Our block header: the block's size and alignment, just below the
/// pointer handed out.
const HEADER: usize = 2 * size_of::<usize>();

fn layout(size: usize, attributes: u64) -> Option<Layout> {
    // An alignment of at least 16 leaves room for the header.
    let align = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f).max(4);
    Layout::from_size_align(size.checked_add(align)?, align).ok()
}

type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "system" fn(*mut c_void, u64);

/// The allocation and free routines the title's exe exports as
/// `__XMemAllocationHooks__` (the title does): `XMemAlloc` and
/// `XMemFree` call them, for the title's own calls and its middleware's;
/// the `…Default` exports do not.
fn hooks() -> [usize; 2] {
    static AT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let at = match AT.get() {
        Some(&at) => at,
        // Looked up once the title is mapped, which is before it runs.
        None => match crate::runtime::main_image() {
            Some(base) => *AT.get_or_init(|| {
                use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
                // SAFETY: a mapped image and a NUL-terminated name.
                let at = unsafe {
                    GetProcAddress(base as _, c"__XMemAllocationHooks__".as_ptr().cast())
                }
                .map_or(0, |f| f as usize);
                tracing::debug!(found = at != 0, "xmem allocation hooks: looked up");
                at
            }),
            None => 0,
        },
    };
    if at == 0 {
        return [0; 2];
    }
    // SAFETY: the export is two routine pointers.
    unsafe { (at as *const [usize; 2]).read() }
}

/// The title's general allocator, for middleware too: its hook if it has
/// one, else [`XMemAllocDefault`].
pub extern "system" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks()[0] {
        0 => XMemAllocDefault(size, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let alloc: AllocRoutine = unsafe { std::mem::transmute(hook) };
            alloc(size, attributes)
        }
    }
}

/// See [`XMemAlloc`].
pub extern "system" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks()[1] {
        0 => XMemFreeDefault(address, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let free: FreeRoutine = unsafe { std::mem::transmute(hook) };
            free(address, attributes)
        }
    }
}

/// The system allocator behind [`XMemAlloc`].
pub extern "system" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    if attributes & ALLOC_32BIT != 0 {
        return XMemVirtualAlloc(
            std::ptr::null_mut(),
            size,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_READWRITE,
        );
    }
    let Some(layout) = layout(size, attributes) else {
        return std::ptr::null_mut();
    };
    // shortcut: the host heap's addresses lie above 2^40, unlike the
    // console's; nothing seen builds ray-tracing structures in this memory
    // (the title uses its GPU heap). Sub-allocate from a
    // reservation below 2^40 if one does.
    // SAFETY: the layout has a non-zero size.
    let block = unsafe { alloc(layout) };
    if block.is_null() {
        return block.cast();
    }
    HEAP_USED.fetch_add(layout.size(), Ordering::Relaxed);
    // SAFETY: the block holds the alignment (at least the header) and then
    // `size` bytes.
    unsafe {
        let user = block.add(layout.align());
        user.sub(HEADER)
            .cast::<[usize; 2]>()
            .write([layout.size(), layout.align()]);
        user.cast()
    }
}

/// Frees what [`XMemAllocDefault`] returned, given the same attributes.
pub extern "system" fn XMemFreeDefault(address: *mut c_void, attributes: u64) {
    if address.is_null() {
        return;
    }
    if attributes & ALLOC_32BIT != 0 {
        let _ = virtual_free_tracked(address, 0, MEM_RELEASE, |a, s, f| {
            // SAFETY: `address` came from `XMemVirtualAlloc` for 32-bit `XMemAllocDefault`.
            unsafe { VirtualFree(a, s, f) }
        });
        return;
    }
    // SAFETY: the address came from `XMemAllocDefault` as a header-prefixed block.
    unsafe {
        let user = address.cast::<u8>();
        let [size, align] = user.sub(HEADER).cast::<[usize; 2]>().read();
        let mut cur = HEAP_USED.load(Ordering::Relaxed);
        while let Err(next) = HEAP_USED.compare_exchange_weak(
            cur,
            cur.saturating_sub(size),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            cur = next;
        }
        dealloc(
            user.sub(align),
            Layout::from_size_align_unchecked(size, align),
        );
    }
}

/// A retail console has no tools memory.
pub extern "system" fn XMemIsToolsMemAvailable() -> BOOL {
    0
}

// Physical pages: on the console, 64 KiB frames a title maps into its own
// reservations, at more than one address if it likes. Here each allocation
// is a pagefile-backed section, its pages are 64 KiB slices of it, and a
// mapping is a view of consecutive slices in place of a host placeholder.

const PAGE: usize = 64 << 10;

/// A section, and which of its pages are committed (a bit each, in order;
/// `commit`; all of them from the start in a section committed whole): once
/// committed through any view, a page is committed for all.
/// Then its bytes, which of its places hold a page, and whether it is the
/// alias pool's ([`alias_pool_pages`]): a view of such a section is not
/// committed when it is mapped.
struct Section(HANDLE, Box<[std::sync::atomic::AtomicU64]>, usize, Mutex<Places>, bool);

/// The count of pages the title asks for its alias pool, 0 when not known
/// ([`alias_pool_pages`]).
static ALIAS_POOL_PAGES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Pages of the alias pool committed for an access of title memory there.
static ALIAS_POOL_TOUCHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The title's alias pool is the allocation of `count` physical pages (the
/// count the build's hooks gave the title in place of the console's). The
/// pool's targets and buffers live on the card only and neither the title
/// nor the layer reads or writes their bytes in title memory
/// (`larp_gpu::regions`), so its pages are a reserved section whose
/// views stay uncommitted: addresses for the title to place resources at,
/// and no memory. An access there all the same commits its page, with a
/// warning that counts them. Call before the title runs.
pub fn alias_pool_pages(count: usize) {
    ALIAS_POOL_PAGES.store(count, std::sync::atomic::Ordering::Relaxed);
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn touched(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 || r.ExceptionInformation[0] > 1 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let at = r.ExceptionInformation[1];
        // Whether the page is the pool's is read from the host's own record
        // of it, with no lock: the mapping table is held across a whole
        // change of mapping, a wait for readers included, and a fault passed
        // on while it is held is one no later handler serves: the process
        // dies. A reserved page of a mapped view, outside a change of
        // mapping, is a page of the pool:
        // - only this module of the layer makes sections
        //   (`XMemAllocatePhysicalPages`), so a mapped view of ours is a
        //   view of physical pages (a reserved page of a mapped view made
        //   by another library in the process is committed as well, and
        //   warned of below as the pool's: the address it names tells);
        // - a section committed whole has no reserved page;
        // - a section made reserved because it could not be committed whole
        //   has every page of a view committed (`commit`) before the change
        //   that maps it ends, or the view is taken away again;
        // - during a change, a fault inside it is waited out by
        //   `larp_gpu::title_memory_remapping`'s handler, which is registered
        //   after this one (at the first change; this one before the title
        //   runs) and so is called first.
        // The state test also keeps a committed page, whatever protection
        // another part of the layer set on it, from being committed again
        // read-write: its fault is not this handler's.
        use windows_sys::Win32::System::Memory::{MEM_MAPPED, VirtualQuery};
        let page = at & !0xFFF;
        // SAFETY: MEMORY_BASIC_INFORMATION is plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: queries the process's own address space into `info`.
        let known = unsafe { VirtualQuery(page as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
        if !known || info.Type != MEM_MAPPED || info.State != MEM_RESERVE {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: a reserved page of a view of the pool's reserved section.
        // The pool's pages are never marked in `Section`'s committed bits
        // (`commit` returns at once for the pool), so none is left unset here
        // for a later `commit` to trust.
        if unsafe { VirtualAlloc(page as *const c_void, 0x1000, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let n = ALIAS_POOL_TOUCHED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::warn!(
                n,
                at = format_args!("{at:#x}"),
                code = format_args!("{:#x}", r.ExceptionAddress as usize),
                write = r.ExceptionInformation[0] == 1,
                "alias pool: the title accessed its memory, the page committed"
            );
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a handler that reads the record it is given and commits
    // memory of a view of ours.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(touched));
    });
}


/// Which places of a section (64 KiB each, in order) hold a page, a bit
/// each, and where the search for a free one starts.
#[derive(Default)]
struct Places {
    taken: Vec<u64>,
    next: usize,
}

impl Section {
    /// Takes a place for a page: `wanted` if it is in the section and
    /// free, else the first free one. There is one for every page of the
    /// allocation, and none is given back.
    fn take(&self, wanted: Option<usize>) -> usize {
        let n = self.2 / PAGE;
        let mut places = self.3.lock().unwrap_or_else(|e| e.into_inner());
        if places.taken.is_empty() {
            places.taken = vec![0; n.div_ceil(64)];
        }
        let free = |places: &Places, i: usize| places.taken[i / 64] >> (i % 64) & 1 == 0;
        let at = match wanted.filter(|&i| i < n && free(&places, i)) {
            Some(i) => i,
            None => {
                while places.next < n && !free(&places, places.next) {
                    places.next += 1;
                }
                places.next.min(n.saturating_sub(1))
            }
        };
        places.taken[at / 64] |= 1 << (at % 64);
        at
    }
}

// SAFETY: a section handle may be used from any thread.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: our handle; views keep the section alive on their own.
        unsafe { CloseHandle(self.0) };
    }
}

/// Where a page lives, or what a view starts with: a section and a page
/// index in it.
#[derive(Clone)]
struct Slice {
    section: Arc<Section>,
    index: usize,
}

/// A page the title holds: its section, its place in it once it has
/// one ([`Physical::slice`]), and whether it was allocated with graphics
/// (GPU-optimal) flags.
struct Page {
    section: Arc<Section>,
    place: Option<usize>,
    gpu_optimal: bool,
}

#[derive(Default)]
struct Physical {
    next_page: usize,
    pages: HashMap<usize, Page>,
    /// Live title physical pages excluding the layer's enlarged uncommitted
    /// alias pool (`Section.4 == true`).
    counted_pages: usize,
    gpu_optimal_pages: usize,
    /// The title's reservations that take physical pages, by base: their
    /// length ([`Physical::wanted`]).
    reservations: BTreeMap<usize, usize>,
    /// Mapped views by address: their length and what they show.
    views: BTreeMap<usize, (usize, Slice)>,
    /// The placeholders known to cover exactly a range (`map` needs no
    /// split there).
    placeholders: Placeholders,
}

/// Placeholders known to cover exactly `[start, start + len)`, by start:
/// what our own calls left behind. A view taken away with its placeholder
/// kept leaves one of exactly its range, and a split one of exactly the
/// range split out (and, if the placeholder split was known, one of exactly
/// each part left over on either side). The system never joins
/// placeholders on its own, and we never ask it to. A mapping, or anything
/// that makes a belief doubtful, forgets every placeholder it touches.
/// Belief is never trusted: a view mapped where a placeholder is believed
/// to be, and failing, is mapped again after the split the belief spared.
#[derive(Default)]
struct Placeholders(BTreeMap<usize, usize>);

impl Placeholders {
    /// Whether `[base, base + len)` is known to be exactly one placeholder.
    fn exact(&self, base: usize, len: usize) -> bool {
        self.0.get(&base) == Some(&len)
    }

    /// Forgets the placeholders known to meet `[base, base + len)`.
    fn forget(&mut self, base: usize, len: usize) {
        let end = base + len;
        if let Some((&at, &size)) = self.0.range(..base).next_back()
            && at + size > base
        {
            self.0.remove(&at);
        }
        let inside: Vec<usize> = self.0.range(base..end).map(|(&at, _)| at).collect();
        for at in inside {
            self.0.remove(&at);
        }
    }

    /// `[base, base + len)` is now exactly one placeholder: a view of it
    /// taken away with its placeholder kept.
    fn one(&mut self, base: usize, len: usize) {
        self.forget(base, len);
        self.0.insert(base, len);
    }

    /// `[base, base + len)` was split out of the placeholder holding it.
    fn split(&mut self, base: usize, len: usize) {
        let end = base + len;
        let holder = self
            .0
            .range(..=base)
            .next_back()
            .map(|(&at, &size)| (at, at + size))
            .filter(|&(_, past)| past >= end);
        self.one(base, len);
        if let Some((at, past)) = holder {
            if at < base {
                self.0.insert(at, base - at);
            }
            if past > end {
                self.0.insert(end, past - end);
            }
        }
    }
}

impl Physical {
    /// Where `page` lives. A page gets its place in its section the first
    /// time it is asked for: `wanted` if that place is free, else the
    /// first free one. The title chooses which of an allocation's pages go
    /// where, and maps one allocation over a whole reservation in an order
    /// of its own (its graphics heap: the fourth region first); with the
    /// place taken from the address ([`Physical::wanted`]) the section
    /// follows the addresses, and memory that is consecutive for the
    /// title is consecutive in the section.
    fn slice(&mut self, page: usize, wanted: Option<usize>) -> Option<Slice> {
        let p = self.pages.get_mut(&page)?;
        let index = match p.place {
            Some(index) => index,
            None => {
                let index = p.section.take(wanted);
                p.place = Some(index);
                index
            }
        };
        Some(Slice { section: p.section.clone(), index })
    }

    /// Where `page` lives, if it has a place yet.
    fn placed(&self, page: usize) -> Option<Slice> {
        let p = self.pages.get(&page)?;
        Some(Slice { section: p.section.clone(), index: p.place? })
    }

    /// The place that keeps a page mapped at `address` in the order of
    /// the addresses: its distance in pages from the start of the
    /// reservation it is mapped into.
    fn wanted(&self, address: usize) -> Option<usize> {
        let (&base, &len) = self.reservations.range(..=address).next_back()?;
        (address < base + len).then(|| (address - base) / PAGE)
    }
}

static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(|| {
    Mutex::new(Physical {
        // Page numbers are opaque to titles; 0 stays unused.
        next_page: 0x10_0000,
        ..Default::default()
    })
});

fn physical() -> MutexGuard<'static, Physical> {
    PHYSICAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// `count` is in and out (pages wanted, pages given); all or nothing here.
pub extern "system" fn XMemAllocatePhysicalPages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> BOOL {
    if count.is_null() || pages.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let n = unsafe { *count };
    let Some(size) = n.checked_mul(PAGE).filter(|&s| s > 0) else {
        return 0;
    };
    // A pagefile-backed section of `size` bytes, committed whole. Under
    // Wine it is a sparse file, free until touched; on Windows it is
    // charged to the commit limit at once, and the title asks for 6.1 GiB
    // at a time, which a busy host may not have (errors 1450, 1455): then a
    // reserved section, its pages committed when first mapped or written
    // (`commit`).
    let make = |kind| {
        // SAFETY: plain section creation.
        unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | kind,
                (size as u64 >> 32) as u32,
                size as u32,
                std::ptr::null(),
            )
        }
    };
    let pool = n == ALIAS_POOL_PAGES.load(std::sync::atomic::Ordering::Relaxed);
    let mut handle = if pool { make(SEC_RESERVE) } else { make(SEC_COMMIT) };
    let whole = !pool && !handle.is_null();
    if !whole && !pool {
        let error = std::io::Error::last_os_error();
        tracing::warn!(
            n,
            %error,
            "physical pages: a section could not be committed whole, made reserved with its pages committed as they are mapped"
        );
        handle = make(SEC_RESERVE);
    }
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        tracing::warn!(n, %error, "XMemAllocatePhysicalPages: failed");
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
        return 0;
    }
    tracing::debug!(
        n,
        flags = format_args!("{flags:#x}"),
        "XMemAllocatePhysicalPages: allocated"
    );
    // Every page of a section committed whole is committed.
    let committed = (0..n.div_ceil(64)).map(|_| std::sync::atomic::AtomicU64::new(if whole { u64::MAX } else { 0 })).collect();
    let section = Arc::new(Section(handle, committed, size, Mutex::default(), pool));
    let mut physical = physical();
    let gpu_optimal = flags & GRAPHICS != 0;
    let first = physical.next_page;
    physical.next_page += n * FRAMES;
    for index in 0..n {
        let number = first + index * FRAMES;
        physical.pages.insert(
            number,
            Page {
                section: section.clone(),
                place: None,
                gpu_optimal,
            },
        );
        // SAFETY: the title passes room for `n` page numbers.
        unsafe { pages.add(index).write(number) };
    }
    if !pool {
        physical.counted_pages = physical.counted_pages.saturating_add(n);
        if gpu_optimal {
            physical.gpu_optimal_pages = physical.gpu_optimal_pages.saturating_add(n);
        }
    }
    1
}

/// Page numbers count 4 KiB frames, so a 64 KiB page's is a multiple of
/// 16: the title keeps them as 21-bit `number >> 4` and rebuilds
/// them with `<< 4` (128 GiB of pages at most).
const FRAMES: usize = PAGE >> 12;

/// Pages still mapped stay readable through their views until unmapped.
pub extern "system" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> BOOL {
    if pages.is_null() {
        return 0;
    }
    let mut physical = physical();
    for i in 0..n {
        // SAFETY: the title passes `n` page numbers.
        if let Some(removed) = physical.pages.remove(&unsafe { *pages.add(i) })
            && !removed.section.4
        {
            physical.counted_pages = physical.counted_pages.saturating_sub(1);
            if removed.gpu_optimal {
                physical.gpu_optimal_pages = physical.gpu_optimal_pages.saturating_sub(1);
            }
        }
    }
    1
}

/// Maps `n` pages at `address`, in place of what is mapped there; null
/// `pages` unmaps. Returns `address`, or null if a page or the host fails.
pub extern "system" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let base = address as usize;
    #[cfg(feature = "diagnostics")]
    count_change(n, !pages.is_null());
    let mut physical = physical();
    // Pages already shown where the title maps them are left as they are.
    // Each change of mapping takes whole views away and maps them again,
    // and under Wine each of those holds the lock over the process's memory
    // map across wineserver requests, which every write-watch asking and
    // protection change of ours waits for. Pages that stay where they are
    // show the same bytes: nothing is told to the GPU side either.
    if !pages.is_null() && n > 0 {
        // SAFETY: the title passes `n` page numbers.
        let wanted = unsafe { std::slice::from_raw_parts(pages, n) };
        if shown_already(&physical, base, wanted) {
            larp_gpu::mapping_note(3, n as u64);
            return address;
        }
        // A page that does not exist fails the call before anything is
        // taken away: what was mapped stays mapped.
        if let Some(page) = wanted.iter().find(|p| !physical.pages.contains_key(p)) {
            tracing::warn!(page, "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        }
    }
    // Until the pages are mapped again: `unmap` takes whole views away and
    // maps what stays of them again, and a mapped view is a reservation
    // until it is committed. A read of title memory in place must not fall
    // into that gap (`larp_gpu::title_memory_remapping`); reads of other
    // bytes go on.
    //
    // The table is held across that wait, so a change that waits for a
    // reader in place stops every other mapping call (and `mapped_pages`
    // gives nothing) until the read ends. What that costs is the log's
    // "ms of them waiting for reads in place" on the line of changes of
    // title memory's mapping. No exception handler needs the table
    // (`alias_pool_pages`), so a fault never waits on it. When
    // that figure is no longer zero, the steps that lift it: under the table,
    // compute the range and whether it is shown already; let the table go;
    // wait for the readers holding nothing; take the table again and compute
    // the range again; go on if it lies inside the range waited for, else
    // wait again over the union of the two. The lock order is then the
    // spans' wait before the table, never the table and then the wait.
    let (from, to) = reach(&physical, base, n * PAGE);
    let (from, to) = if pages.is_null() { (from, to) } else { joins(&physical, from, to) };
    let _changing = larp_gpu::title_memory_remapping(from, to - from);
    unmap(&mut physical, base, n * PAGE);
    if pages.is_null() {
        return address;
    }
    // SAFETY: the title passes `n` page numbers.
    let pages = unsafe { std::slice::from_raw_parts(pages, n) };
    // Pages mapped for the first time take their places by their
    // addresses (`Physical::slice`).
    let wanted = physical.wanted(base);
    for (k, page) in pages.iter().enumerate() {
        physical.slice(*page, wanted.map(|w| w + k));
    }
    let mut i = 0;
    while i < n {
        let Some(first) = physical.placed(pages[i]) else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        };
        // One view per run of consecutive slices of one section.
        let run = 1 + pages[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(page, k)| {
                physical.placed(*page).is_some_and(|s| {
                    Arc::ptr_eq(&s.section, &first.section) && s.index == first.index + k
                })
            })
            .count();
        if let Some(next) = pages.get(i + run).and_then(|page| physical.placed(*page)) {
            let why = if Arc::ptr_eq(&next.section, &first.section) {
                larp_gpu::ViewShort::Place
            } else {
                larp_gpu::ViewShort::Section
            };
            larp_gpu::title_memory_view_short(why, 1);
        }
        if !map_joined(&mut physical, base + i * PAGE, run * PAGE, first) {
            return std::ptr::null_mut();
        }
        i += run;
    }
    address
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// Whether the thread is in `XMemMapPhysicalPagesScatter`.
    static IN_SCATTER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Diagnostics: an `XMemMapPhysicalPages` call of `n` pages, mapping them
/// (`map`) or clearing them, counted by who called: the scattered mapping,
/// or the title from where it returns to (taken from the stack; first frame
/// skipped is this function, the second `XMemMapPhysicalPages`).
#[cfg(feature = "diagnostics")]
#[inline(never)]
fn count_change(n: usize, map: bool) {
    let origin = if IN_SCATTER.get() {
        larp_gpu::MappingOrigin::Scatter
    } else {
        use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
        let mut frame = std::ptr::null_mut();
        // SAFETY: room for one frame.
        let found = unsafe { RtlCaptureStackBackTrace(2, 1, &mut frame, std::ptr::null_mut()) } == 1;
        larp_gpu::MappingOrigin::Title {
            at: if found { frame as usize } else { 0 },
            image: crate::runtime::main_image().unwrap_or(0),
        }
    };
    larp_gpu::mapping_change(origin, map, n as u64);
}

/// For the alias pool's layout on the host and its diagnostics line
/// (`larp_gpu::regions::pool_pages`, `log_pool`): each 64 KiB page of `[from, to)` a view shows now, as its address and
/// the physical page it shows, named by its section and its place there
/// ([`Physical::slice`]: one place for each page, kept while the page
/// lives). The views are what is mapped, so nothing more is kept for it.
/// `false`, with nothing listed, while a mapping call holds the table: the
/// askers hold locks of `larp_gpu`'s and do not wait for one (a mapping
/// call waits for the title memory's readers under the table's lock).
fn mapped_pages(from: usize, to: usize, out: &mut Vec<(usize, [usize; 2])>) -> bool {
    let physical = match PHYSICAL.try_lock() {
        Ok(physical) => physical,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return false,
    };
    let first = physical
        .views
        .range(..=from)
        .next_back()
        .filter(|(base, (len, _))| **base + len > from)
        .map_or(from, |(&base, _)| base);
    for (&base, (len, slice)) in physical.views.range(first..to) {
        let section = Arc::as_ptr(&slice.section) as usize;
        let mut at = if base < from { base + (from - base).next_multiple_of(PAGE) } else { base };
        while at < (base + len).min(to) {
            out.push((at, [section, slice.index + (at - base) / PAGE]));
            at += PAGE;
        }
    }
    true
}

/// Whether every page of `pages` is shown at `base` on, page after page, by
/// the views mapped now: mapping them there again changes nothing.
fn shown_already(physical: &Physical, base: usize, pages: &[usize]) -> bool {
    pages.iter().enumerate().all(|(k, page)| {
        let at = base + k * PAGE;
        let Some(want) = physical.placed(*page) else {
            return false;
        };
        physical
            .views
            .range(..=at)
            .next_back()
            .filter(|(start, (size, _))| at < *start + size)
            .is_some_and(|(start, (_, slice))| {
                Arc::ptr_eq(&slice.section, &want.section) && slice.index + (at - start) / PAGE == want.index
            })
    })
}

/// One page at each address; null `pages`, or a page number 0, unmaps
/// (the title passes 0 for addresses to clear).
pub extern "system" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> BOOL {
    if addresses.is_null() {
        return 0;
    }
    // Addresses that follow one another and are all mapped or all cleared
    // go to `XMemMapPhysicalPages` as one run: one view for the pages that
    // also follow one another in their section, one call to take a run
    // away. A view per page made tens of thousands of views, and under
    // Wine every view mapped or taken away costs a walk of the server's
    // list of them all, under the lock over the process's memory map (0.3
    // to 0.4 ms each with the world loaded). Windows cannot cut
    // a mapped view, so a later change of one page of a run takes its view
    // away whole and maps the rest again; a title thread touching the rest
    // in that moment faults, waits and goes on
    // (`larp_gpu::title_memory_remapping`'s handler).
    #[cfg(feature = "diagnostics")]
    {
        // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
        let (addresses, pages) = unsafe {
            (std::slice::from_raw_parts(addresses, n), (!pages.is_null()).then(|| std::slice::from_raw_parts(pages, n)))
        };
        let clear = |i: usize| pages.is_none_or(|p| p[i] == 0);
        let runs = (0..n)
            .filter(|&i| i == 0 || addresses[i] as usize != addresses[i - 1] as usize + PAGE || clear(i) != clear(i - 1))
            .count();
        larp_gpu::mapping_note(0, 1);
        larp_gpu::mapping_note(1, n as u64);
        larp_gpu::mapping_note(2, runs as u64);
    }
    // The runs' calls below are counted as the scattered mapping's.
    #[cfg(feature = "diagnostics")]
    let _scattering = {
        struct Scattering;
        impl Drop for Scattering {
            fn drop(&mut self) {
                IN_SCATTER.set(false);
            }
        }
        IN_SCATTER.set(true);
        Scattering
    };
    // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
    let address = |i: usize| unsafe { *addresses.add(i) };
    // SAFETY: as above.
    let clear = |i: usize| pages.is_null() || unsafe { *pages.add(i) } == 0;
    // Pages shown already where the title maps them stay out of the runs
    // (a run with one of them inside would be taken away and mapped again
    // whole, a gap over a page that does not change).
    let shown: Vec<bool> = {
        let physical = physical();
        (0..n)
            .map(|i| {
                // SAFETY: inside the title's `n` pages.
                !clear(i) && shown_already(&physical, address(i) as usize, unsafe { std::slice::from_raw_parts(pages.add(i), 1) })
            })
            .collect()
    };
    let mut i = 0;
    while i < n {
        if shown[i] {
            larp_gpu::mapping_note(3, 1);
            i += 1;
            continue;
        }
        let mut run = 1;
        while i + run < n
            && !shown[i + run]
            && address(i + run) as usize == address(i) as usize + run * PAGE
            && clear(i + run) == clear(i)
        {
            run += 1;
        }
        // SAFETY: inside the title's `n` pages.
        let page = if clear(i) { std::ptr::null() } else { unsafe { pages.add(i) } };
        if XMemMapPhysicalPages(address(i), run, page).is_null() {
            return 0;
        }
        i += run;
    }
    1
}

/// The most a view grows to by joining its neighbours ([`map_joined`]). A
/// view is taken away and mapped again whole for every page that joins it
/// and for every page of it the title changes, and for that moment none of
/// it is mapped.
const VIEW_MOST: usize = 64 * PAGE;

/// [`map`], after joining the view to its neighbours: where the view that
/// ends at `base` shows the places just before `slice`'s in the same
/// section, or the view that starts at the range's end those just after,
/// that view is taken away and one view is mapped over both, up to
/// [`VIEW_MOST`]. So the views follow the places whatever the order the
/// title maps its pages in: its pool at start-up goes page by page, 47,380
/// calls, and one view a page left as many views for the system to keep,
/// which under Wine every later change of mapping walks (the server's list
/// of a process's views: 0.3 to 0.4 ms a call with 50,000 of them,
/// in two runs). The caller's change of mapping holds the neighbours
/// too ([`joins`]).
fn map_joined(physical: &mut Physical, mut base: usize, mut len: usize, mut slice: Slice) -> bool {
    let fresh = (base, base + len);
    let mut joined = 0;
    if let Some((&at, (size, s))) = physical.views.range(..base).next_back()
        && at + size == base
        && size + len <= VIEW_MOST
        && Arc::ptr_eq(&s.section, &slice.section)
        && s.index + size / PAGE == slice.index
    {
        let (size, s) = (*size, s.clone());
        lift(physical, at);
        (base, len, slice) = (at, len + size, s);
        joined += 1;
    }
    if let Some((size, s)) = physical.views.get(&(base + len))
        && size + len <= VIEW_MOST
        && Arc::ptr_eq(&s.section, &slice.section)
        && s.index == slice.index + len / PAGE
    {
        let size = *size;
        lift(physical, base + len);
        len += size;
        joined += 1;
    }
    if joined > 0 {
        larp_gpu::title_memory_view_short(larp_gpu::ViewShort::Joined, joined);
        // One placeholder under the view to be: `map` then maps at once.
        join(physical, base, len);
    }
    map(physical, base, len, slice, fresh)
}

/// The bytes a mapping of `[from, to)` changes with the neighbours
/// [`map_joined`] may join: the view ending at `from` and the one starting
/// at `to`, where they could still grow.
fn joins(physical: &Physical, from: usize, to: usize) -> (usize, usize) {
    let mut reach = (from, to);
    if let Some((&at, &(size, _))) = physical.views.range(..from).next_back()
        && at + size == from
        && size < VIEW_MOST
    {
        reach.0 = at;
    }
    if let Some(&(size, _)) = physical.views.get(&to)
        && size < VIEW_MOST
    {
        reach.1 = to + size;
    }
    reach
}

/// Takes the whole view at `at` away, to be mapped again at once as part
/// of a longer one: what it shows does not change, and the GPU side is
/// told so (`larp_gpu::title_memory_view_again`: as for what stays of a
/// view `unmap` cuts).
fn lift(physical: &mut Physical, at: usize) {
    let Some((size, _)) = physical.views.remove(&at) else {
        return;
    };
    larp_gpu::title_memory_view_again(at, size);
    // SAFETY: a view we mapped; it becomes a placeholder again.
    let unmapped = larp_gpu::mapping_call(true, || unsafe {
        UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut c_void }, MEM_PRESERVE_PLACEHOLDER)
    });
    if unmapped != 0 {
        physical.placeholders.one(at, size);
    }
    larp_gpu::title_memory_view_call(false, size / PAGE, physical.views.len());
}

/// Joins the placeholders `[base, base + len)` lies over into one of
/// exactly that range: its first and last page are split out of the
/// placeholders that hold them, which makes the range's ends placeholder
/// ends, and those between are joined. Whether it is one now. None of that
/// asks the server anything under Wine.
fn join(physical: &mut Physical, base: usize, len: usize) -> bool {
    if physical.placeholders.exact(base, len) {
        return true;
    }
    for edge in [base, base + len - PAGE] {
        // SAFETY: splits a placeholder around one page (failing harmlessly
        // when the page is the whole placeholder); acts only on
        // placeholders.
        let split = larp_gpu::mapping_call_of(
            larp_gpu::MappingCall::Split,
            || unsafe { VirtualFree(edge as *mut c_void, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) != 0 },
            |&split| split,
        );
        if split {
            physical.placeholders.split(edge, PAGE);
        }
    }
    // SAFETY: joins placeholders that lie side by side over exactly the
    // range; fails and changes nothing otherwise.
    let joined = larp_gpu::mapping_call_of(
        larp_gpu::MappingCall::Split,
        || unsafe { VirtualFree(base as *mut c_void, len, MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS) != 0 },
        |&joined| joined,
    );
    if joined {
        physical.placeholders.one(base, len);
    }
    joined
}

/// Maps `slice` and the slices after it over `[base, base + len)`, which
/// must lie in one placeholder. `fresh` (start, end) is the part of the
/// range that shows the title something new; the rest showed the same
/// pages a moment ago in a view taken away for this one (what stays of a
/// view cut, a neighbour joined), and the GPU side is told nothing of it
/// but the view.
fn map(physical: &mut Physical, base: usize, len: usize, slice: Slice, fresh: (usize, usize)) -> bool {
    // SAFETY: maps the section in place of the placeholder that is exactly
    // the range; changes nothing where there is none.
    // (Timed with larp_gpu's memory-map calls in diagnostics builds.)
    let replace = || {
        larp_gpu::mapping_call(false, || unsafe {
            MapViewOfFile3(
                slice.section.0,
                GetCurrentProcess(),
                base as *const c_void,
                (slice.index * PAGE) as u64,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        })
    };
    // Where the range is known to be exactly one placeholder (a page mapped
    // before and taken away since: every mapping of it after the first), a
    // split would fail and change nothing: the view is mapped without one.
    // If that fails the belief was wrong; it is forgotten and the mapping
    // goes on as it would have: split, map.
    let mut view = MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() };
    if physical.placeholders.exact(base, len) {
        larp_gpu::mapping_note(4, 1);
        view = replace();
        if view.Value as usize != base {
            larp_gpu::mapping_note(5, 1);
            physical.placeholders.forget(base, len);
        }
    }
    if view.Value as usize != base {
        // SAFETY: splits the placeholder around the range (failing
        // harmlessly when the range is the whole placeholder or lies over
        // several); acts only on placeholders.
        let split = larp_gpu::mapping_call_of(
            larp_gpu::MappingCall::Split,
            || unsafe { VirtualFree(base as *mut c_void, len, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) != 0 },
            |&split| split,
        );
        if split {
            physical.placeholders.split(base, len);
        }
        view = replace();
    }
    // A range of several pages may lie over several placeholders (pages
    // taken away one by one leave one each, and the split above only works
    // inside one): they are joined into one, which the view replaces.
    if view.Value as usize != base && len > PAGE && join(physical, base, len) {
        view = replace();
    }
    // Still not: page by page, each inside the placeholder that holds it.
    if view.Value as usize != base && len > PAGE {
        larp_gpu::title_memory_view_short(larp_gpu::ViewShort::Placeholders, len / PAGE);
        return (0..len / PAGE).all(|k| {
            let slice = Slice { index: slice.index + k, section: slice.section.clone() };
            map(physical, base + k * PAGE, PAGE, slice, fresh)
        });
    }
    if view.Value as usize != base {
        tracing::warn!(
            address = format_args!("{base:#x}"),
            len,
            error = %std::io::Error::last_os_error(),
            "physical pages: mapping failed"
        );
        return false;
    }
    // A view now: no placeholder there.
    physical.placeholders.forget(base, len);
    if !commit(base, len, &slice) {
        // SAFETY: the view just mapped, back to a placeholder.
        if unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) } != 0 {
            physical.placeholders.one(base, len);
        }
        return false;
    }
    // New contents, read-write: the GPU side's copies no longer guard it.
    let (from, to) = (fresh.0.clamp(base, base + len), fresh.1.clamp(base, base + len));
    if from < to {
        larp_gpu::title_memory_remapped(from, to - from);
    }
    // What the range shows now: what the GPU side reads in place, and the
    // addresses that show the same bytes (`larp_gpu` `titleviews`).
    larp_gpu::title_memory_view(base, len, slice.section.0 as usize, (slice.index * PAGE) as u64);
    physical.views.insert(base, (len, slice));
    larp_gpu::title_memory_view_call(true, len / PAGE, physical.views.len());
    true
}

/// Commits the section pages a view shows, `slice` and those after it (once
/// per page, whichever view: a page committed through one view is committed
/// in the section, for all).
fn commit(base: usize, len: usize, slice: &Slice) -> bool {
    use std::sync::atomic::Ordering::{Acquire, Release};
    let pages = slice.index..slice.index + len.div_ceil(PAGE);
    if slice.section.4 {
        return true;
    }
    let committed = &slice.section.1;
    if pages.clone().all(|i| committed[i / 64].load(Acquire) >> (i % 64) & 1 != 0) {
        return true;
    }
    // SAFETY: `[base, base + len)` is a view of a reserved section.
    if !unsafe { VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
        for i in pages {
            committed[i / 64].fetch_or(1 << (i % 64), Release);
        }
        return true;
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_COMMITMENT_LIMIT as i32) {
        let mut info = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: the buffer and size describe a writable PERFORMANCE_INFORMATION.
        let queried = unsafe { K32GetPerformanceInfo(&mut info, info.cb) } != 0;
        larp_loader::log_crash(&commit_limit_message(len, &error, queried.then_some(&info)));
    } else {
        tracing::warn!(len, %error, "physical pages: committing failed");
    }
    false
}

fn commit_limit_message(
    len: usize,
    error: &std::io::Error,
    info: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    let mut message = format!(
        "larp: Windows commit limit reached while committing {len} bytes of physical pages: {error}.\n"
    );
    if let Some(info) = info {
        use std::fmt::Write;

        let committed = info.CommitTotal * info.PageSize / MIB;
        let limit = info.CommitLimit * info.PageSize / MIB;
        let _ = writeln!(
            message,
            "System commit: {committed} MiB of {limit} MiB in use."
        );
    }
    message.push_str(
        "Close other applications or increase the Windows paging file size, then retry.\n",
    );
    message
}

/// Start and end of the bytes whose mapping `unmap(physical, base, len)`
/// and mapping `[base, base + len)` again change: the range, and the whole
/// of the views reaching out of it (`unmap` takes them away and maps what
/// stays of them again).
fn reach(physical: &Physical, base: usize, len: usize) -> (usize, usize) {
    let end = base.saturating_add(len);
    if len == 0 {
        return (base, end); // `unmap` changes nothing
    }
    let mut reach = (base, end);
    // As `unmap` finds them: the view holding `base`, the last starting
    // inside (views do not overlap).
    if let Some((&at, &(size, _))) = physical.views.range(..=base).next_back()
        && at + size > base
    {
        reach = (at, end.max(at + size));
    }
    if let Some((&at, &(size, _))) = physical.views.range(base + 1..end).next_back() {
        reach.1 = reach.1.max(at + size);
    }
    reach
}

/// Returns `[base, base + len)` to placeholders; views reaching past it
/// are mapped again outside it.
fn unmap(physical: &mut Physical, base: usize, len: usize) {
    // No bytes: no view to return. The search below would still find the
    // view holding `base` and cut it in two there, and its range of views
    // starting inside would run backwards (which `BTreeMap` panics on).
    if len == 0 {
        return;
    }
    let end = base + len;
    // Views do not overlap: the one holding `base`, then those starting
    // inside.
    let first = physical
        .views
        .range(..=base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base)
        .map(|(at, _)| *at);
    let hit: Vec<usize> = first
        .into_iter()
        .chain(physical.views.range(base + 1..end).map(|(at, _)| *at))
        .collect();
    for at in hit {
        let Some((size, slice)) = physical.views.remove(&at) else {
            continue;
        };
        // The part that goes shows nothing from here on; the rest is mapped
        // again below at the same addresses and shows what it showed: the
        // GPU side gives up its guards there (the new views are read-write)
        // and is told nothing else, so that no page the title still uses
        // reads as gone for a moment (a placed texture looked at again).
        let (gone, gone_end) = (at.max(base), (at + size).min(end));
        larp_gpu::title_memory_remapped(gone, gone_end - gone);
        if at < gone {
            larp_gpu::title_memory_view_again(at, gone - at);
        }
        if gone_end < at + size {
            larp_gpu::title_memory_view_again(gone_end, at + size - gone_end);
        }
        // SAFETY: a view we mapped; it becomes a placeholder again.
        let unmapped = larp_gpu::mapping_call(true, || unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: at as *mut c_void,
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        });
        // A placeholder of exactly the view's range (what is mapped again
        // of it below splits it).
        if unmapped != 0 {
            physical.placeholders.one(at, size);
        }
        larp_gpu::title_memory_view_call(false, size / PAGE, physical.views.len());
        let again = base.saturating_sub(at) + (at + size).saturating_sub(end);
        if again > 0 {
            larp_gpu::title_memory_view_cut(again / PAGE);
        }
        if at < base {
            map(physical, at, base - at, slice.clone(), (at, at));
        }
        if at + size > end {
            let index = slice.index + (end - at) / PAGE;
            map(physical, end, at + size - end, Slice { index, ..slice }, (end, end));
        }
    }
}

/// The oldest layout we know; newer titles pass other flag values (Minecraft
/// 0x20000001) and read the same leading fields.
#[repr(C)]
#[derive(Debug, Default)]
pub struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

/// Measures live committed bytes across all tracked `XMemVirtualAlloc` ranges
/// using `VirtualQueryEx` as the sole source of truth, caching the walk for
/// `ttl` while [`VIRTUAL_GENERATION`] is unchanged and never holding
/// `VIRTUAL_STATE` across `VirtualQueryEx`.
/// Returns `(total_committed, gpu_optimal_committed)`.
fn title_virtual_committed_at(now: Instant, ttl: Duration) -> (usize, usize) {
    {
        let cache = VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let current_gen = VIRTUAL_GENERATION.load(Ordering::Acquire);
        if let Some(c) = *cache
            && c.generation == current_gen
            && now.saturating_duration_since(c.at) < ttl
        {
            return (c.total, c.gpu_optimal);
        }
    }

    // Snapshot tracked entries and their generation under the lock, then drop
    // the lock before calling VirtualQueryEx across the address space.
    let (gen_start, snapshot): (u64, Vec<(usize, usize, bool, u64)>) = {
        let state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let snap = state
            .allocs
            .iter()
            .map(|(&base, e)| (base, e.size, e.gpu_optimal, e.generation))
            .collect();
        (state.generation, snap)
    };

    let mut total = 0usize;
    let mut gpu_optimal_total = 0usize;
    let mut stale = Vec::new();
    let mut stale_free_bases = Vec::new();
    // SAFETY: pseudo-handle for the current process.
    let process = unsafe { GetCurrentProcess() };

    let mut prev_end = 0usize;
    for (base, size, gpu_optimal, generation) in snapshot {
        let end = base.saturating_add(size);
        let mut cur = base.max(prev_end);
        if cur >= end {
            continue;
        }
        let mut live_committed = 0usize;
        let mut saw_any_query = false;
        let mut saw_non_free = false;
        while cur < end {
            // SAFETY: plain zeroed Windows struct.
            let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            let ok = query_virtual_memory(process, cur as *const c_void, &mut mbi);
            if ok == 0 || mbi.RegionSize == 0 {
                saw_non_free = true;
                break;
            }
            let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
            let step_end = region_end.min(end);
            let chunk = step_end.saturating_sub(cur);
            if chunk == 0 {
                saw_non_free = true;
                break;
            }
            saw_any_query = true;
            if mbi.State != MEM_FREE {
                saw_non_free = true;
            }
            if mbi.State == MEM_COMMIT {
                live_committed = live_committed.saturating_add(chunk);
            }
            cur = step_end;
        }
        if live_committed == 0 && base >= prev_end {
            stale.push((base, size, generation));
            if saw_any_query && !saw_non_free {
                stale_free_bases.push(base);
            }
        } else {
            total = total.saturating_add(live_committed);
            if gpu_optimal {
                gpu_optimal_total = gpu_optimal_total.saturating_add(live_committed);
            }
            prev_end = prev_end.max(end);
        }
    }
    VIRTUAL_WALK_COUNT.fetch_add(1, Ordering::Relaxed);

    if !stale.is_empty() {
        let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        for (base, size, generation) in stale {
            if !state.overlaps_in_flight(base, base.saturating_add(size))
                && state.allocs.get(&base).is_some_and(|e| e.generation == generation)
            {
                state.allocs.remove(&base);
            }
        }
        for base in stale_free_bases {
            if let Some(res_base) = state.reservation_base_of(base)
                && let Some(res) = state.reservations.get(&res_base)
                && res.generation <= gen_start
                && !state.overlaps_in_flight(res_base, res_base.saturating_add(res.size))
            {
                state.reservations.remove(&res_base);
            }
        }
    }

    let mut cache = VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let gen_now = VIRTUAL_GENERATION.load(Ordering::Acquire);
    if gen_now == gen_start
        && cache.as_ref().is_none_or(|c| {
            c.generation < gen_start || (c.generation == gen_start && now >= c.at)
        })
    {
        *cache = Some(VirtualCommitCache {
            at: now,
            generation: gen_start,
            total,
            gpu_optimal: gpu_optimal_total,
        });
    }
    (total, gpu_optimal_total)
}

fn title_virtual_committed() -> (usize, usize) {
    title_virtual_committed_at(Instant::now(), VIRTUAL_COMMIT_CACHE_TTL)
}

/// Builds a console [`WorkingSet`] snapshot from title-only committed memory
/// counts, keeping host/layer overhead out of what the title sees.
fn compute_working_set(
    console: larp_gpu::console::Console,
    transferred: usize,
    title_used_bytes: usize,
    gpu_optimal_used_bytes: usize,
    physical_page_count: usize,
) -> WorkingSet {
    let (gpu_optimal_limit, standard) = console.title_memory();
    let title_limit = (gpu_optimal_limit + standard).saturating_sub(transferred);
    let gpu_optimal_used = gpu_optimal_used_bytes
        .min(title_used_bytes)
        .min(gpu_optimal_limit);
    WorkingSet {
        title_limit,
        title_used: title_used_bytes,
        physical_pages: u32::try_from(physical_page_count).unwrap_or(u32::MAX),
        gpu_optimal_limit,
        gpu_optimal_used,
        ..Default::default()
    }
}

/// The title's console memory budget and its own committed usage (excluding
/// host/layer shader compiler, cache, shadow copies, and upscaler commit).
/// No tools memory: a retail console.
pub extern "system" fn XMemGetWorkingSetStatistics(_which: u32, out: *mut WorkingSet) -> BOOL {
    if out.is_null() {
        return 0;
    }
    let (virt_used, virt_gpu_optimal) = title_virtual_committed();
    let heap_used = HEAP_USED.load(Ordering::Relaxed);
    let (phys_pages, phys_gpu_optimal_pages) = {
        let p = physical();
        (p.counted_pages, p.gpu_optimal_pages)
    };
    let phys_used = phys_pages.saturating_mul(PAGE);
    let phys_gpu_optimal = phys_gpu_optimal_pages.saturating_mul(PAGE);
    // When the write-combined heap is enlarged to 0xF000_0000 (3.75 GiB) and
    // committed on demand, count live committed allocations rather than the
    // layer-enlarged reservation so the title is not charged for unused headroom.
    let wcdemand_used = usize::try_from(larp_gpu::wcdemand::committed_bytes()).unwrap_or(usize::MAX);
    let pager_used = usize::try_from(larp_gpu::pager::committed_bytes()).unwrap_or(usize::MAX);

    let title_used = virt_used
        .saturating_add(heap_used)
        .saturating_add(phys_used)
        .saturating_add(wcdemand_used)
        .saturating_add(pager_used);
    let gpu_optimal_used = virt_gpu_optimal
        .saturating_add(phys_gpu_optimal)
        .saturating_add(wcdemand_used)
        .saturating_add(pager_used);

    let stats = compute_working_set(
        larp_gpu::console::current(),
        TRANSFERRED.load(Ordering::Relaxed),
        title_used,
        gpu_optimal_used,
        phys_pages,
    );

    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Ordering::Relaxed);
    if asked == 0 || asked.is_multiple_of(1024) {
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        // SAFETY: our own process and a sized structure (diagnostic comparison only).
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        let headroom_mb = stats.title_limit.saturating_sub(stats.title_used) >> 20;
        if asked == 0 {
            tracing::info!(
                asked = asked + 1,
                which = _which,
                limit_mb = stats.title_limit >> 20,
                used_mb = stats.title_used >> 20,
                headroom_mb,
                gpu_optimal_used_mb = stats.gpu_optimal_used >> 20,
                physical_pages = stats.physical_pages,
                process_commit_mb = counters.PagefileUsage >> 20,
                "title memory: the title asked how much it uses"
            );
        } else {
            tracing::debug!(
                asked = asked + 1,
                which = _which,
                limit_mb = stats.title_limit >> 20,
                used_mb = stats.title_used >> 20,
                headroom_mb,
                gpu_optimal_used_mb = stats.gpu_optimal_used >> 20,
                physical_pages = stats.physical_pages,
                process_commit_mb = counters.PagefileUsage >> 20,
                "title memory: the title asked how much it uses"
            );
        }
    }
    // SAFETY: checked non-null; the title passes room for the structure.
    unsafe { out.write(stats) };
    1
}

/// Hands title memory (standard, in 2 MiB pages) to the system. The other
/// transfers involve tools memory, which a retail console has none of.
pub extern "system" fn XMemTransferMemory(kind: u32, size: usize) -> BOOL {
    const TITLE_TO_SYSTEM: u32 = 0;
    tracing::debug!(kind, size, "XMemTransferMemory: called");
    if size == 0 {
        return 1;
    }
    let Some(size) = size.checked_next_multiple_of(2 * MIB) else {
        return 0;
    };
    let standard = larp_gpu::console::current().title_memory().1;
    let moved = kind == TITLE_TO_SYSTEM && {
        let mut cur = TRANSFERRED.load(Ordering::Relaxed);
        loop {
            let Some(next) = cur.checked_add(size).filter(|&t| t <= standard) else {
                break false;
            };
            match TRANSFERRED.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break true,
                Err(observed) => cur = observed,
            }
        }
    };
    moved.into()
}

/// Computes the safe sparse tiled-UMA commit budget (in 64 KiB tiles) from
/// `available_ram_bytes`, reserving OS and driver headroom matching the
/// hardware auto-tuning thresholds:
/// - `<= 16 GiB` RAM: reserves 6 GiB for OS/driver commit headroom (falling back
///   to 25% of available RAM below 8 GiB so low-RAM hosts remain monotonic and
///   never overcommit).
/// - `> 16 GiB` RAM: reserves 4 GiB for OS/driver commit headroom, saturating
///   at `u32::MAX` tiles.
pub fn sparse_uma_commit_budget_tiles(available_ram_bytes: u64) -> u32 {
    const GIB: u64 = 1024 * 1024 * 1024;
    const LOW_RAM_MAX_BYTES: u64 = 16 * GIB;
    const LOW_RAM_RESERVE_BYTES: u64 = 6 * GIB;
    const STANDARD_RESERVE_BYTES: u64 = 4 * GIB;

    let budget_bytes = if available_ram_bytes <= LOW_RAM_MAX_BYTES {
        available_ram_bytes
            .saturating_sub(LOW_RAM_RESERVE_BYTES)
            .max(available_ram_bytes / 4)
    } else {
        available_ram_bytes.saturating_sub(STANDARD_RESERVE_BYTES)
    };

    let tiles = budget_bytes / super::sparse_uma::TILE_SIZE_U64;
    u32::try_from(tiles).unwrap_or(u32::MAX)
}

/// Returns the `(base, size)` of the live fixed-base (`!constrained`)
/// `XMemVirtualAlloc` reservation containing `addr`, if any.
pub fn fixed_base_reservation_at(addr: usize) -> Option<(usize, usize)> {
    VIRTUAL_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .fixed_base_reservation_at(addr)
}

/// Returns all live fixed-base (`!constrained`) `XMemVirtualAlloc`
/// reservations as `(base, size)` pairs in ascending address order.
pub fn fixed_base_reservations() -> Vec<(usize, usize)> {
    VIRTUAL_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reservations
        .iter()
        .filter(|(_, res)| res.fixed_base)
        .map(|(&base, res)| (base, res.size))
        .collect()
}

pub(crate) fn module() -> HleModule {
    larp_gpu::regions::mapped_pages_from(mapped_pages);
    larp_gpu::regions::fixed_base_reservation_from(fixed_base_reservation_at);
    HleModule {
        name: "xmem",
        dlls: &["xmem.dll"],
        exports: vec![
            hle_export!(XMemAlloc),
            hle_export!(XMemFree),
            hle_export!(XMemAllocDefault),
            hle_export!(XMemFreeDefault),
            hle_export!(XMemIsToolsMemAvailable),
            hle_export!(XMemAllocatePhysicalPages),
            hle_export!(XMemFreePhysicalPages),
            hle_export!(XMemMapPhysicalPages),
            hle_export!(XMemMapPhysicalPagesScatter),
            hle_export!(XMemVirtualAlloc),
            hle_export!(XMemVirtualQuery),
            hle_export!(XMemGetWorkingSetStatistics),
            hle_export!(XMemTransferMemory),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::sparse_uma::{TILE_SIZE, TILE_SIZE_U64};

    const GIB: u64 = 1024 * 1024 * 1024;
    /// Serialises every test that allocates title memory, since the
    /// working-set totals (`PHYSICAL`, `VIRTUAL_STATE`) are process-wide.
    pub(super) static TEST_MEM_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn sparse_uma_tile_size_matches_xmem_page_size() {
        assert_eq!(TILE_SIZE, PAGE);
        assert_eq!(TILE_SIZE_U64, PAGE as u64);
    }

    #[test]
    fn commit_budget_tiles_16gb_32gb_and_low_ram_bounds() {
        // 16 GiB host: reserves 6 GiB -> 10 GiB = 163_840 tiles.
        let budget_16g = sparse_uma_commit_budget_tiles(16 * GIB);
        assert_eq!(u64::from(budget_16g) * TILE_SIZE_U64, 10 * GIB);
        assert_eq!(budget_16g, 163_840);

        // 32 GiB host: reserves 4 GiB -> 28 GiB = 458_752 tiles.
        let budget_32g = sparse_uma_commit_budget_tiles(32 * GIB);
        assert_eq!(u64::from(budget_32g) * TILE_SIZE_U64, 28 * GIB);
        assert_eq!(budget_32g, 458_752);
        assert!(budget_32g > budget_16g);

        // Low-RAM bounds: 0 bytes -> 0 tiles, sub-tile -> 0 tiles, 4 GiB -> 1 GiB (25%),
        // 8 GiB -> 2 GiB (continuous seam where available - 6 GiB == available / 4).
        assert_eq!(sparse_uma_commit_budget_tiles(0), 0);
        assert_eq!(sparse_uma_commit_budget_tiles(TILE_SIZE_U64 - 1), 0);
        assert_eq!(
            u64::from(sparse_uma_commit_budget_tiles(4 * GIB)) * TILE_SIZE_U64,
            GIB
        );
        assert_eq!(
            u64::from(sparse_uma_commit_budget_tiles(8 * GIB)) * TILE_SIZE_U64,
            2 * GIB
        );

        // Monotonic across all RAM tiers and saturates cleanly without overflow at u64::MAX.
        let tiers = [0, 512 * (1 << 20), 4 * GIB, 6 * GIB, 8 * GIB, 12 * GIB, 16 * GIB, 24 * GIB, 32 * GIB, u64::MAX];
        for pair in tiers.windows(2) {
            assert!(
                sparse_uma_commit_budget_tiles(pair[0]) <= sparse_uma_commit_budget_tiles(pair[1]),
                "budget regressed between {} and {}",
                pair[0],
                pair[1]
            );
        }
        assert_eq!(sparse_uma_commit_budget_tiles(u64::MAX), u32::MAX);
    }

    #[test]
    fn working_set_reports_title_memory_not_inflated_process_commit() {
        let gib = 1usize << 30;
        let mib = 1usize << 20;

        // Series X (13.5 GiB limit = 10 GiB GPU-optimal + 3.5 GiB standard):
        // 4 GiB title commit (3 GiB GPU-optimal) leaves 9.5 GiB headroom,
        // unaffected by host/layer process commit (e.g. 27 GiB).
        let sx = compute_working_set(
            larp_gpu::console::Console::SeriesX,
            0,
            4 * gib,
            3 * gib,
            16_384,
        );
        assert_eq!(sx.title_limit, 10 * gib + 7 * gib / 2);
        assert_eq!(sx.title_used, 4 * gib);
        assert_eq!(sx.gpu_optimal_limit, 10 * gib);
        assert_eq!(sx.gpu_optimal_used, 3 * gib);
        assert_eq!(sx.physical_pages, 16_384);
        assert!(sx.title_used < sx.title_limit);

        // Transferred standard memory reduces title_limit; Series S has 0 GPU-optimal limit.
        let ss = compute_working_set(
            larp_gpu::console::Console::SeriesS,
            256 * mib,
            2 * gib,
            gib,
            1024,
        );
        assert_eq!(ss.title_limit, (7_776 - 256) * mib);
        assert_eq!(ss.title_used, 2 * gib);
        assert_eq!(ss.gpu_optimal_limit, 0);
        assert_eq!(ss.gpu_optimal_used, 0);
        assert_eq!(ss.physical_pages, 1024);
    }

    #[test]
    fn working_set_tracks_title_virtual_heap_and_physical_allocations_and_frees() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut before = WorkingSet::default();
        assert_ne!(XMemGetWorkingSetStatistics(0, &mut before), 0);

        // 1) Allocate 8 MiB via XMemVirtualAlloc (GPU-optimal), 2 MiB via XMemAllocDefault,
        //    and 16 physical pages (1 MiB) via XMemAllocatePhysicalPages.
        let vmem = XMemVirtualAlloc(
            std::ptr::null_mut(),
            8 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!vmem.is_null());
        // Re-committing an overlapping 4 MiB sub-range must not double-count.
        let sub = XMemVirtualAlloc(
            (vmem as usize + 2 * MIB) as *mut c_void,
            4 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!sub.is_null());

        let heap = XMemAllocDefault(2 * MIB, 4 << ALIGNMENT_SHIFT);
        assert!(!heap.is_null());

        let mut count = 16usize;
        let mut pages = [0usize; 16];
        assert_ne!(XMemAllocatePhysicalPages(GRAPHICS, &mut count, pages.as_mut_ptr()), 0);
        assert_eq!(count, 16);

        let mut after_alloc = WorkingSet::default();
        assert_ne!(XMemGetWorkingSetStatistics(0, &mut after_alloc), 0);

        // Must reflect at least the 11 MiB of title allocations, and NOT the whole process commit
        // (title_used must stay well under the console's 13.5 GiB limit and close to what we allocated).
        let delta_used = after_alloc.title_used.saturating_sub(before.title_used);
        assert!(
            (11 * MIB..=12 * MIB).contains(&delta_used),
            "expected ~11 MiB title allocation delta, got {} bytes (before={}, after={})",
            delta_used,
            before.title_used,
            after_alloc.title_used
        );
        let delta_gpu = after_alloc.gpu_optimal_used.saturating_sub(before.gpu_optimal_used);
        assert!(
            (9 * MIB..=10 * MIB).contains(&delta_gpu),
            "expected ~9 MiB gpu_optimal delta, got {} bytes",
            delta_gpu
        );
        assert_eq!(after_alloc.physical_pages - before.physical_pages, 16);

        // 2) Free all three (including VirtualFree through the kernel32 HLE hook) and confirm accounting drops back.
        assert_ne!(crate::modules::kernel::VirtualFree(vmem, 0, MEM_RELEASE), 0);
        XMemFreeDefault(heap, 4 << ALIGNMENT_SHIFT);
        assert_ne!(XMemFreePhysicalPages(16, pages.as_ptr()), 0);

        let mut after_free = WorkingSet::default();
        assert_ne!(XMemGetWorkingSetStatistics(0, &mut after_free), 0);
        assert_eq!(after_free.physical_pages, before.physical_pages);
        assert!(
            after_free.title_used <= before.title_used + 64 * 1024,
            "expected title_used to return near baseline {} after free, got {}",
            before.title_used,
            after_free.title_used
        );
    }

    #[test]
    fn alias_pool_pages_are_excluded_from_working_set_statistics() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_alias = ALIAS_POOL_PAGES.swap(32, Ordering::Relaxed);

        let mut before = WorkingSet::default();
        assert_ne!(XMemGetWorkingSetStatistics(0, &mut before), 0);

        let mut pool_count = 32usize;
        let mut pool_pages = [0usize; 32];
        assert_ne!(XMemAllocatePhysicalPages(GRAPHICS, &mut pool_count, pool_pages.as_mut_ptr()), 0);
        assert_eq!(pool_count, 32);

        let mut reg_count = 8usize;
        let mut reg_pages = [0usize; 8];
        assert_ne!(XMemAllocatePhysicalPages(GRAPHICS, &mut reg_count, reg_pages.as_mut_ptr()), 0);
        assert_eq!(reg_count, 8);

        let mut during = WorkingSet::default();
        assert_ne!(XMemGetWorkingSetStatistics(0, &mut during), 0);

        // Clean up before assertions so global state stays tidy on failure.
        assert_ne!(XMemFreePhysicalPages(32, pool_pages.as_ptr()), 0);
        assert_ne!(XMemFreePhysicalPages(8, reg_pages.as_ptr()), 0);
        ALIAS_POOL_PAGES.store(prev_alias, Ordering::Relaxed);

        assert_eq!(
            during.physical_pages.saturating_sub(before.physical_pages),
            8,
            "layer's alias pool pages must not be counted as title physical_pages"
        );
        let delta_used = during.title_used.saturating_sub(before.title_used);
        assert!(
            (8 * PAGE..=9 * PAGE).contains(&delta_used),
            "expected only 8 regular pages (~{} B), got {} B",
            8 * PAGE,
            delta_used
        );
        let delta_gpu = during.gpu_optimal_used.saturating_sub(before.gpu_optimal_used);
        assert!(
            (8 * PAGE..=9 * PAGE).contains(&delta_gpu),
            "expected only 8 regular GPU-optimal pages (~{} B), got {} B",
            8 * PAGE,
            delta_gpu
        );
    }

    #[test]
    fn kernel_virtual_free_hook_is_registered_and_drops_tracked_block_immediately() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            crate::registry::lookup("kernel32.dll", "VirtualFree").is_some(),
            "kernel32.dll VirtualFree hook must be registered to drop freed blocks before address reuse"
        );
        assert!(
            crate::registry::lookup("api-ms-win-core-memory-l1-1-0.dll", "VirtualFree").is_some(),
            "api-ms-win-core-memory VirtualFree hook must be registered"
        );

        let vmem = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!vmem.is_null());
        let addr = vmem as usize;
        assert!(
            VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner()).allocs.contains_key(&addr),
            "new committed XMemVirtualAlloc must be tracked"
        );

        assert_ne!(crate::modules::kernel::VirtualFree(vmem, 0, MEM_RELEASE), 0);
        assert!(
            !VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner()).allocs.contains_key(&addr),
            "kernel32::VirtualFree hook must immediately drop tracked block before host address reuse"
        );
    }

    #[test]
    fn working_set_virtual_commit_walk_is_cached_and_refreshes_after_ttl() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Reset cache so t0 triggers a fresh walk.
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let t0 = Instant::now();
        let (base_total, _) = title_virtual_committed_at(t0, VIRTUAL_COMMIT_CACHE_TTL);

        let vmem = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!vmem.is_null());

        // Refresh at t1 past TTL so the walk observes the 4 MiB allocation.
        let t1 = t0 + VIRTUAL_COMMIT_CACHE_TTL + Duration::from_millis(1);
        let walks_before = VIRTUAL_WALK_COUNT.load(Ordering::Relaxed);
        let (total_t1, gpu_t1) = title_virtual_committed_at(t1, VIRTUAL_COMMIT_CACHE_TTL);
        assert_eq!(VIRTUAL_WALK_COUNT.load(Ordering::Relaxed), walks_before + 1);
        assert!(
            total_t1 >= base_total + 4 * MIB,
            "expected fresh walk to include 4 MiB allocation, got {total_t1} vs base {base_total}"
        );
        assert!(gpu_t1 >= 4 * MIB);

        // Free via raw host VirtualFree (bypassing the kernel32 HLE hook) to test
        // that queries inside the 100 ms TTL hit the cache without re-walking.
        // SAFETY: freeing our own test allocation.
        unsafe {
            assert_ne!(VirtualFree(vmem, 0, MEM_RELEASE), 0);
        }

        let t_hit = t1 + Duration::from_millis(50);
        let (total_hit, gpu_hit) = title_virtual_committed_at(t_hit, VIRTUAL_COMMIT_CACHE_TTL);
        assert_eq!(
            VIRTUAL_WALK_COUNT.load(Ordering::Relaxed),
            walks_before + 1,
            "call within 100 ms TTL must reuse cache without running VirtualQueryEx"
        );
        assert_eq!(total_hit, total_t1);
        assert_eq!(gpu_hit, gpu_t1);

        // Once TTL expires, a fresh unlocked VirtualQueryEx walk runs and prunes the freed block.
        let t_miss = t1 + VIRTUAL_COMMIT_CACHE_TTL + Duration::from_millis(1);
        let (total_after, _) = title_virtual_committed_at(t_miss, VIRTUAL_COMMIT_CACHE_TTL);
        assert_eq!(
            VIRTUAL_WALK_COUNT.load(Ordering::Relaxed),
            walks_before + 2,
            "call past 100 ms TTL must refresh via VirtualQueryEx"
        );
        assert!(
            total_after <= base_total + 64 * 1024,
            "expected refreshed walk to prune freed block back near {base_total}, got {total_after}"
        );
        // Clear synthetic future timestamp from cache before releasing TEST_MEM_LOCK.
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn is_virtual_addr_tracked(addr: usize) -> bool {
        let state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        state
            .allocs
            .range(..=addr)
            .next_back()
            .is_some_and(|(&start, entry)| start.saturating_add(entry.size) > addr)
    }

    fn query_committed_in_range(start: usize, size: usize) -> usize {
        // SAFETY: pseudo-handle for current process.
        let process = unsafe { GetCurrentProcess() };
        let end = start.saturating_add(size);
        let mut cur = start;
        let mut committed = 0usize;
        while cur < end {
            // SAFETY: plain zeroed Windows struct.
            let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: querying our own process address space.
            let ok = unsafe {
                VirtualQueryEx(
                    process,
                    cur as *const c_void,
                    &mut mbi,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if ok == 0 || mbi.RegionSize == 0 {
                break;
            }
            let step_end = (mbi.BaseAddress as usize)
                .saturating_add(mbi.RegionSize)
                .min(end);
            let chunk = step_end.saturating_sub(cur);
            if chunk == 0 {
                break;
            }
            if mbi.State == MEM_COMMIT {
                committed = committed.saturating_add(chunk);
            }
            cur = step_end;
        }
        committed
    }

    /// Finding 1 repro: freeing on the host before removing the tracked entry
    /// lets another thread's `XMemVirtualAlloc` reuse the same address in the
    /// gap and then have its live entry deleted.
    #[test]
    fn concurrent_virtual_free_and_alloc_never_drops_live_reused_entries() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        const THREADS: usize = 4;
        const ITERS: usize = 500;
        const BLOCK_SIZE: usize = 64 * 1024;

        // Exercise both `kernel::VirtualFree` and `XMemFreeDefault(ALLOC_32BIT)`.
        let mut lost_kernel_vf = 0usize;
        let mut lost_xmem_default = 0usize;
        for use_xmem_free_default in [false, true] {
            let barrier = Arc::new(std::sync::Barrier::new(THREADS));
            let lost_blocks = Arc::new(AtomicUsize::new(0));
            let mut handles = Vec::with_capacity(THREADS);

            for _ in 0..THREADS {
                let barrier = barrier.clone();
                let lost_blocks = lost_blocks.clone();
                handles.push(std::thread::spawn(move || {
                    barrier.wait();
                    let mut live: Vec<usize> = Vec::with_capacity(2);
                    for _ in 0..ITERS {
                        let ptr = if use_xmem_free_default {
                            XMemAllocDefault(BLOCK_SIZE, ALLOC_32BIT)
                        } else {
                            XMemVirtualAlloc(
                                std::ptr::null_mut(),
                                BLOCK_SIZE,
                                MEM_RESERVE | MEM_COMMIT,
                                GRAPHICS | ADDRESS_32BIT,
                                PAGE_READWRITE,
                            )
                        };
                        assert!(!ptr.is_null());
                        live.push(ptr as usize);
                        if live.len() > 1 {
                            let old = live.remove(0);
                            if !is_virtual_addr_tracked(old) {
                                lost_blocks.fetch_add(1, Ordering::Relaxed);
                            }
                            if use_xmem_free_default {
                                XMemFreeDefault(old as *mut c_void, ALLOC_32BIT);
                            } else {
                                assert_ne!(
                                    crate::modules::kernel::VirtualFree(
                                        old as *mut c_void,
                                        0,
                                        MEM_RELEASE,
                                    ),
                                    0
                                );
                            }
                        }
                    }
                    // Keep remaining live block until every worker finishes freeing.
                    barrier.wait();
                    for addr in live {
                        if !is_virtual_addr_tracked(addr) {
                            lost_blocks.fetch_add(1, Ordering::Relaxed);
                        }
                        if use_xmem_free_default {
                            XMemFreeDefault(addr as *mut c_void, ALLOC_32BIT);
                        } else {
                            assert_ne!(
                                crate::modules::kernel::VirtualFree(
                                    addr as *mut c_void,
                                    0,
                                    MEM_RELEASE,
                                ),
                                0
                            );
                        }
                    }
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
            let lost = lost_blocks.load(Ordering::Relaxed);
            if use_xmem_free_default {
                lost_xmem_default = lost;
            } else {
                lost_kernel_vf = lost;
            }
        }
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        assert_eq!(
            (lost_kernel_vf, lost_xmem_default),
            (0, 0),
            "lost live tracked blocks under concurrent free + alloc race \
             (kernel::VirtualFree={lost_kernel_vf}, XMemFreeDefault(ALLOC_32BIT)={lost_xmem_default})"
        );
    }

    /// Finding 2 repro: an unlocked `VirtualQueryEx` walk must not overwrite
    /// `VIRTUAL_COMMIT_CACHE` after concurrent alloc/free mutations occurred.
    #[test]
    fn concurrent_walk_does_not_overwrite_cache_with_stale_totals() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        // Pre-populate enough separate allocations so an unlocked VirtualQueryEx
        // walk spans long enough to overlap concurrent allocations reliably.
        let mut baseline = Vec::with_capacity(256);
        for _ in 0..256 {
            let p = XMemVirtualAlloc(
                std::ptr::null_mut(),
                64 * 1024,
                MEM_RESERVE | MEM_COMMIT,
                GRAPHICS,
                PAGE_READWRITE,
            );
            assert!(!p.is_null());
            baseline.push(p as usize);
        }

        let mut max_drift = 0usize;
        let mut drift_trials = 0usize;
        let t_base = Instant::now();

        for trial in 0..40usize {
            *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let t0 = t_base + Duration::from_secs((trial as u64) + 1);
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let b_walker = barrier.clone();

            let walker = std::thread::spawn(move || {
                b_walker.wait();
                title_virtual_committed_at(t0, VIRTUAL_COMMIT_CACHE_TTL)
            });

            let mut added = Vec::with_capacity(3);
            barrier.wait();
            for _ in 0..3 {
                let p = XMemVirtualAlloc(
                    std::ptr::null_mut(),
                    4 * MIB,
                    MEM_RESERVE | MEM_COMMIT,
                    GRAPHICS,
                    PAGE_READWRITE,
                );
                assert!(!p.is_null());
                added.push(p as usize);
            }
            let _ = walker.join().unwrap();

            // Query inside the 100 ms TTL: must NOT serve a stale total from a
            // walk that started before the concurrent 12 MiB allocations.
            let (cached_total, cached_gpu) =
                title_virtual_committed_at(t0 + Duration::from_millis(10), VIRTUAL_COMMIT_CACHE_TTL);
            let (fresh_total, fresh_gpu) = title_virtual_committed_at(
                t0 + VIRTUAL_COMMIT_CACHE_TTL + Duration::from_millis(10),
                VIRTUAL_COMMIT_CACHE_TTL,
            );

            for p in added {
                assert_ne!(
                    crate::modules::kernel::VirtualFree(p as *mut c_void, 0, MEM_RELEASE),
                    0
                );
            }

            if cached_total != fresh_total || cached_gpu != fresh_gpu {
                drift_trials += 1;
                max_drift = max_drift
                    .max(cached_total.abs_diff(fresh_total))
                    .max(cached_gpu.abs_diff(fresh_gpu));
            }
        }

        for p in baseline {
            assert_ne!(
                crate::modules::kernel::VirtualFree(p as *mut c_void, 0, MEM_RELEASE),
                0
            );
        }
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert_eq!(
            drift_trials, 0,
            "concurrent walk poisoned VIRTUAL_COMMIT_CACHE in {drift_trials}/40 trials (max drift {max_drift} bytes)"
        );
    }

    /// Finding 3 repro (deterministic): partial `MEM_DECOMMIT` followed by
    /// re-commit and overlapping sub-range commits must match real committed bytes.
    #[test]
    fn partial_decommit_and_recommit_keeps_virtual_totals_exact() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let (base_total, base_gpu) = title_virtual_committed();

        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            8 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!p.is_null());
        let addr = p as usize;

        let t0 = Instant::now();
        let (tot1, gpu1) = title_virtual_committed_at(t0, VIRTUAL_COMMIT_CACHE_TTL);
        assert_eq!(tot1 - base_total, 8 * MIB);
        assert_eq!(gpu1 - base_gpu, 8 * MIB);

        // Partial decommit of the first 4 MiB.
        assert_ne!(crate::modules::kernel::VirtualFree(p, 4 * MIB, MEM_DECOMMIT), 0);
        let prefix_tracked_after_decommit = is_virtual_addr_tracked(addr);
        let suffix_tracked_after_decommit = is_virtual_addr_tracked(addr + 4 * MIB);
        let (tot2, gpu2) =
            title_virtual_committed_at(t0 + Duration::from_millis(10), VIRTUAL_COMMIT_CACHE_TTL);
        let err_after_decommit = (tot2 - base_total, gpu2 - base_gpu);

        // Refresh after TTL (simulating 100 ms elapsing before re-commit), then re-commit [p, p+4 MiB).
        let t1 = t0 + VIRTUAL_COMMIT_CACHE_TTL + Duration::from_millis(20);
        let (tot2_fresh, gpu2_fresh) = title_virtual_committed_at(t1, VIRTUAL_COMMIT_CACHE_TTL);
        let sub = XMemVirtualAlloc(p, 4 * MIB, MEM_COMMIT, GRAPHICS, PAGE_READWRITE);
        assert!(!sub.is_null());
        let (tot3, gpu3) =
            title_virtual_committed_at(t1 + Duration::from_millis(10), VIRTUAL_COMMIT_CACHE_TTL);

        // Middle hole partial decommit [p+2 MiB, p+6 MiB), then overlapping re-commit [p+1 MiB, p+7 MiB).
        assert_ne!(
            crate::modules::kernel::VirtualFree((addr + 2 * MIB) as *mut c_void, 4 * MIB, MEM_DECOMMIT),
            0
        );
        let left_tracked_after_hole = is_virtual_addr_tracked(addr);
        let hole_tracked_after_hole = is_virtual_addr_tracked(addr + 2 * MIB);
        let right_tracked_after_hole = is_virtual_addr_tracked(addr + 6 * MIB);
        let (tot4, gpu4) =
            title_virtual_committed_at(t1 + Duration::from_millis(20), VIRTUAL_COMMIT_CACHE_TTL);
        assert!(!XMemVirtualAlloc(
            (addr + MIB) as *mut c_void,
            6 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        )
        .is_null());
        let (tot5, gpu5) =
            title_virtual_committed_at(t1 + Duration::from_millis(30), VIRTUAL_COMMIT_CACHE_TTL);

        assert_ne!(crate::modules::kernel::VirtualFree(p, 0, MEM_RELEASE), 0);
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert!(
            !prefix_tracked_after_decommit,
            "partial MEM_DECOMMIT of [p, p+4 MiB) must remove decommitted prefix from VIRTUAL_STATE.allocs"
        );
        assert!(
            suffix_tracked_after_decommit,
            "partial MEM_DECOMMIT of [p, p+4 MiB) must keep live suffix [p+4 MiB, p+8 MiB) tracked"
        );
        assert!(
            left_tracked_after_hole && !hole_tracked_after_hole && right_tracked_after_hole,
            "middle-hole partial MEM_DECOMMIT must split tracked entry into disjoint left/right remainders"
        );

        assert_eq!(
            err_after_decommit,
            (4 * MIB, 4 * MIB),
            "partial MEM_DECOMMIT must drop committed totals immediately"
        );
        assert_eq!((tot2_fresh - base_total, gpu2_fresh - base_gpu), (4 * MIB, 4 * MIB));
        assert_eq!(
            (tot3 - base_total, gpu3 - base_gpu),
            (8 * MIB, 8 * MIB),
            "re-commit after partial MEM_DECOMMIT must restore full 8 MiB"
        );
        assert_eq!(
            (tot4 - base_total, gpu4 - base_gpu),
            (4 * MIB, 4 * MIB),
            "middle-hole partial MEM_DECOMMIT must leave 4 MiB committed"
        );
        assert_eq!(
            (tot5 - base_total, gpu5 - base_gpu),
            (8 * MIB, 8 * MIB),
            "overlapping re-commit across hole must restore full 8 MiB"
        );
    }

    /// Finding 3 repro (randomized, seed 0x5EED_CAFE_1234_5678): 100 random
    /// reserve/commit/decommit/release operations must have 0 mismatches against
    /// both the exact per-chunk model and independent `VirtualQueryEx` ground truth.
    #[test]
    fn randomized_virtual_ops_match_virtual_query_truth() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let (base_total, base_gpu) = title_virtual_committed();

        const SLOTS: usize = 6;
        const CHUNKS: usize = 8;
        const CHUNK_SIZE: usize = MIB;

        struct Slot {
            base: usize,
            chunks: [Option<bool>; CHUNKS], // Some(gpu_optimal) when committed, None when reserved
        }

        let mut slots: [Option<Slot>; SLOTS] = std::array::from_fn(|_| None);
        let mut rng: u64 = 0x5EED_CAFE_1234_5678;
        let mut next_u64 = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut mismatches = 0usize;
        let mut first_mismatch = String::new();

        for op in 0..100usize {
            let idx = (next_u64() as usize) % SLOTS;
            let action = next_u64() % 5;

            if slots[idx].is_none() || action == 0 {
                if let Some(old) = slots[idx].take() {
                    assert_ne!(
                        crate::modules::kernel::VirtualFree(old.base as *mut c_void, 0, MEM_RELEASE),
                        0
                    );
                }
                let commit_now = (next_u64() & 1) != 0;
                let gpu = (next_u64() & 1) != 0;
                let kind = if commit_now {
                    MEM_RESERVE | MEM_COMMIT
                } else {
                    MEM_RESERVE
                };
                let flags = if gpu { GRAPHICS } else { 0 };
                let p = XMemVirtualAlloc(
                    std::ptr::null_mut(),
                    CHUNKS * CHUNK_SIZE,
                    kind,
                    flags,
                    PAGE_READWRITE,
                );
                assert!(!p.is_null());
                slots[idx] = Some(Slot {
                    base: p as usize,
                    chunks: [if commit_now { Some(gpu) } else { None }; CHUNKS],
                });
            } else if let Some(slot) = slots[idx].as_mut() {
                match action {
                    1 | 2 => {
                        // Commit a random sub-range with random gpu_optimal flag.
                        let start = (next_u64() as usize) % CHUNKS;
                        let len = 1 + ((next_u64() as usize) % (CHUNKS - start));
                        let gpu = (next_u64() & 1) != 0;
                        let p = XMemVirtualAlloc(
                            (slot.base + start * CHUNK_SIZE) as *mut c_void,
                            len * CHUNK_SIZE,
                            MEM_COMMIT,
                            if gpu { GRAPHICS } else { 0 },
                            PAGE_READWRITE,
                        );
                        assert!(!p.is_null());
                        for c in &mut slot.chunks[start..start + len] {
                            *c = Some(gpu);
                        }
                    }
                    3 => {
                        // Partial MEM_DECOMMIT of a random sub-range.
                        let start = (next_u64() as usize) % CHUNKS;
                        let len = 1 + ((next_u64() as usize) % (CHUNKS - start));
                        assert_ne!(
                            crate::modules::kernel::VirtualFree(
                                (slot.base + start * CHUNK_SIZE) as *mut c_void,
                                len * CHUNK_SIZE,
                                MEM_DECOMMIT,
                            ),
                            0
                        );
                        for c in &mut slot.chunks[start..start + len] {
                            *c = None;
                        }
                    }
                    _ => {
                        // Full MEM_DECOMMIT (size == 0) or MEM_RELEASE.
                        if (next_u64() & 1) == 0 {
                            assert_ne!(
                                crate::modules::kernel::VirtualFree(
                                    slot.base as *mut c_void,
                                    0,
                                    MEM_DECOMMIT,
                                ),
                                0
                            );
                            slot.chunks = [None; CHUNKS];
                        } else {
                            let base = slot.base;
                            slots[idx] = None;
                            assert_ne!(
                                crate::modules::kernel::VirtualFree(
                                    base as *mut c_void,
                                    0,
                                    MEM_RELEASE,
                                ),
                                0
                            );
                        }
                    }
                }
            }

            let mut model_total = 0usize;
            let mut model_gpu = 0usize;
            let mut vq_total = 0usize;
            for slot in slots.iter().flatten() {
                vq_total += query_committed_in_range(slot.base, CHUNKS * CHUNK_SIZE);
                for gpu in slot.chunks.into_iter().flatten() {
                    model_total += CHUNK_SIZE;
                    if gpu {
                        model_gpu += CHUNK_SIZE;
                    }
                }
            }
            assert_eq!(vq_total, model_total, "test model diverged from OS VirtualQueryEx");

            let (got_total, got_gpu) = title_virtual_committed();
            let delta_total = got_total.saturating_sub(base_total);
            let delta_gpu = got_gpu.saturating_sub(base_gpu);
            if delta_total != model_total || delta_gpu != model_gpu {
                mismatches += 1;
                if first_mismatch.is_empty() {
                    first_mismatch = format!(
                        "op {op}: got (total={delta_total}, gpu={delta_gpu}), expected (total={model_total}, gpu={model_gpu})"
                    );
                }
            }
        }

        for slot in slots.into_iter().flatten() {
            assert_ne!(
                crate::modules::kernel::VirtualFree(slot.base as *mut c_void, 0, MEM_RELEASE),
                0
            );
        }
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert_eq!(
            mismatches, 0,
            "randomized consistency test (seed 0x5EED_CAFE_1234_5678) had {mismatches}/100 mismatches; first: {first_mismatch}"
        );
    }

    /// Finding 4 repro: re-committing a range (or sub-range) with a different
    /// `GRAPHICS` flag must update `gpu_optimal` accurately in both directions.
    #[test]
    fn recommit_with_different_gpu_optimal_flag_updates_gpu_optimal_total() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let (base_total, base_gpu) = title_virtual_committed();

        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            8 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!p.is_null());
        let addr = p as usize;

        // Re-commit first 4 MiB as non-GRAPHICS -> total 8 MiB, gpu_optimal 4 MiB.
        assert!(!XMemVirtualAlloc(p, 4 * MIB, MEM_COMMIT, 0, PAGE_READWRITE).is_null());
        let (tot1, gpu1) = title_virtual_committed();

        // Re-commit entire 8 MiB as non-GRAPHICS -> total 8 MiB, gpu_optimal 0.
        assert!(!XMemVirtualAlloc(p, 8 * MIB, MEM_COMMIT, 0, PAGE_READWRITE).is_null());
        let (tot2, gpu2) = title_virtual_committed();

        // Re-commit middle 4 MiB [p+2 MiB, p+6 MiB) as GRAPHICS -> total 8 MiB, gpu_optimal 4 MiB.
        assert!(!XMemVirtualAlloc(
            (addr + 2 * MIB) as *mut c_void,
            4 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        )
        .is_null());
        let (tot3, gpu3) = title_virtual_committed();

        assert_ne!(crate::modules::kernel::VirtualFree(p, 0, MEM_RELEASE), 0);
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert_eq!(
            (tot1 - base_total, gpu1 - base_gpu),
            (8 * MIB, 4 * MIB),
            "re-committing [0..4 MiB) as non-GRAPHICS must reduce gpu_optimal to 4 MiB"
        );
        assert_eq!(
            (tot2 - base_total, gpu2 - base_gpu),
            (8 * MIB, 0),
            "re-committing entire 8 MiB as non-GRAPHICS must reduce gpu_optimal to 0"
        );
        assert_eq!(
            (tot3 - base_total, gpu3 - base_gpu),
            (8 * MIB, 4 * MIB),
            "re-committing middle [2..6 MiB) as GRAPHICS must report 4 MiB gpu_optimal"
        );
    }

    /// Finding 5 repro: a fixed-address `MEM_RESERVE` (non-null `base`) must be
    /// recorded in `reservations` so `VirtualFree(base, 0, MEM_RELEASE)` drops
    /// committed sub-ranges inside it.
    #[test]
    fn fixed_address_mem_reserve_is_recorded_and_released_cleanly() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let (base_total, base_gpu) = title_virtual_committed();

        // Pick a free 64 KiB-aligned address by reserving and releasing a probe block.
        let mut p = std::ptr::null_mut();
        for _ in 0..8 {
            // SAFETY: probe free VA slot and release it immediately.
            let probe = unsafe { VirtualAlloc(std::ptr::null(), 8 * MIB, MEM_RESERVE, PAGE_NOACCESS) };
            assert!(!probe.is_null());
            // SAFETY: releasing our probe reservation.
            unsafe { assert_ne!(VirtualFree(probe, 0, MEM_RELEASE), 0) };

            p = XMemVirtualAlloc(probe, 8 * MIB, MEM_RESERVE, GRAPHICS, PAGE_READWRITE);
            if !p.is_null() {
                break;
            }
        }
        assert!(!p.is_null(), "failed to reserve at a probed fixed address");
        let addr = p as usize;
        let recorded = VIRTUAL_STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reservations
            .contains_key(&addr);

        // Commit a sub-range NOT starting at `addr` (offset +2 MiB).
        let sub = XMemVirtualAlloc(
            (addr + 2 * MIB) as *mut c_void,
            4 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!sub.is_null());
        let (tot_during, gpu_during) = title_virtual_committed();

        // Release the whole fixed-address reservation.
        assert_ne!(crate::modules::kernel::VirtualFree(p, 0, MEM_RELEASE), 0);
        let still_tracked = is_virtual_addr_tracked(addr + 2 * MIB);
        let (tot_after, gpu_after) = title_virtual_committed();
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert!(
            recorded,
            "fixed-address MEM_RESERVE must be recorded in VIRTUAL_STATE.reservations"
        );
        assert_eq!((tot_during - base_total, gpu_during - base_gpu), (4 * MIB, 4 * MIB));
        assert!(
            !still_tracked,
            "MEM_RELEASE of fixed-address reservation must drop committed sub-range"
        );
        assert_eq!(
            (tot_after - base_total, gpu_after - base_gpu),
            (0, 0),
            "MEM_RELEASE of fixed-address reservation must return totals to baseline"
        );
    }

    /// NEW-1 repro: untracked `VirtualFree` must not bump `VIRTUAL_GENERATION`,
    /// must leave a warm `VIRTUAL_COMMIT_CACHE` hitting, and both untracked and
    /// tracked frees must drop `VIRTUAL_STATE` before invoking `host_free` while
    /// holding their per-range in-flight lock.
    #[test]
    fn untracked_virtual_free_preserves_generation_cache_and_drops_lock() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let tracked = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!tracked.is_null());
        let tracked_addr = tracked as usize;

        let t0 = Instant::now();
        let (warm_total, warm_gpu) = title_virtual_committed_at(t0, VIRTUAL_COMMIT_CACHE_TTL);
        let gen_before = VIRTUAL_GENERATION.load(Ordering::Acquire);
        let walks_before = VIRTUAL_WALK_COUNT.load(Ordering::Relaxed);

        // Allocate an untracked host VirtualAlloc block (never passes through XMemVirtualAlloc).
        // SAFETY: allocating our own test memory.
        let untracked = unsafe { VirtualAlloc(std::ptr::null(), 2 * MIB, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!untracked.is_null());

        // Partial decommit and full release of the untracked block through kernel::VirtualFree.
        assert_ne!(crate::modules::kernel::VirtualFree(untracked, MIB, MEM_DECOMMIT), 0);
        let gen_after_decommit = VIRTUAL_GENERATION.load(Ordering::Acquire);
        let (hit1_total, hit1_gpu) =
            title_virtual_committed_at(t0 + Duration::from_millis(10), VIRTUAL_COMMIT_CACHE_TTL);
        let walks_after_decommit = VIRTUAL_WALK_COUNT.load(Ordering::Relaxed);

        assert_ne!(crate::modules::kernel::VirtualFree(untracked, 0, MEM_RELEASE), 0);
        let gen_after_release = VIRTUAL_GENERATION.load(Ordering::Acquire);
        let (hit2_total, hit2_gpu) =
            title_virtual_committed_at(t0 + Duration::from_millis(20), VIRTUAL_COMMIT_CACHE_TTL);
        let walks_after_release = VIRTUAL_WALK_COUNT.load(Ordering::Relaxed);

        // Verify lock discipline directly via `virtual_free_tracked`:
        // neither untracked nor tracked frees hold `VIRTUAL_STATE` across `host_free`,
        // and both hold their per-range in-flight lock across `host_free`.
        // SAFETY: allocating our own test memory.
        let untracked2 =
            unsafe { VirtualAlloc(std::ptr::null(), ALLOC_GRANULARITY, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!untracked2.is_null());
        let untracked2_addr = untracked2 as usize;
        let mut untracked_host_free_unlocked = false;
        let mut untracked_range_locked = false;
        let ok_untracked = virtual_free_tracked(untracked2, 0, MEM_RELEASE, |a, s, f| {
            if let Ok(state) = VIRTUAL_STATE.try_lock() {
                untracked_host_free_unlocked = true;
                untracked_range_locked =
                    state.overlaps_in_flight(untracked2_addr, untracked2_addr + ALLOC_GRANULARITY);
            }
            // SAFETY: freeing our own test allocation.
            unsafe { VirtualFree(a, s, f) }
        });

        let mut tracked_host_free_unlocked = false;
        let mut tracked_range_locked = false;
        let ok_tracked = virtual_free_tracked(tracked, 0, MEM_RELEASE, |a, s, f| {
            if let Ok(state) = VIRTUAL_STATE.try_lock() {
                tracked_host_free_unlocked = true;
                tracked_range_locked =
                    state.overlaps_in_flight(tracked_addr, tracked_addr + 4 * MIB);
            }
            // SAFETY: freeing our own test allocation.
            unsafe { VirtualFree(a, s, f) }
        });
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert_ne!(ok_untracked, 0);
        assert_ne!(ok_tracked, 0);
        assert_eq!(
            gen_after_decommit, gen_before,
            "untracked MEM_DECOMMIT must not bump VIRTUAL_GENERATION"
        );
        assert_eq!(
            walks_after_decommit, walks_before,
            "warm VIRTUAL_COMMIT_CACHE must still hit after untracked MEM_DECOMMIT"
        );
        assert_eq!((hit1_total, hit1_gpu), (warm_total, warm_gpu));
        assert_eq!(
            gen_after_release, gen_before,
            "untracked MEM_RELEASE must not bump VIRTUAL_GENERATION"
        );
        assert_eq!(
            walks_after_release, walks_before,
            "warm VIRTUAL_COMMIT_CACHE must still hit after untracked MEM_RELEASE"
        );
        assert_eq!((hit2_total, hit2_gpu), (warm_total, warm_gpu));
        assert!(
            untracked_host_free_unlocked && untracked_range_locked,
            "untracked VirtualFree must drop VIRTUAL_STATE and hold its range lock across host_free \
             (unlocked={untracked_host_free_unlocked}, range_locked={untracked_range_locked})"
        );
        assert!(
            tracked_host_free_unlocked && tracked_range_locked,
            "tracked VirtualFree must drop VIRTUAL_STATE and hold its range lock across host_free \
             (unlocked={tracked_host_free_unlocked}, range_locked={tracked_range_locked})"
        );
    }

    /// NEW-1 repro: placeholder split/coalesce, null address, and non-release/non-decommit
    /// `VirtualFree` calls must bypass `VIRTUAL_STATE` completely.
    #[test]
    fn placeholder_and_noop_virtual_free_take_no_virtual_state_lock() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: reserving a host placeholder for split/coalesce testing.
        let base = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                2 * ALLOC_GRANULARITY,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        };
        assert!(!base.is_null());
        let base_addr = base as usize;

        let (tx, rx) = std::sync::mpsc::channel();
        let state_guard = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let worker = std::thread::spawn(move || {
            let split_ok = crate::modules::kernel::VirtualFree(
                base_addr as *mut c_void,
                ALLOC_GRANULARITY,
                MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
            );
            let _ = tx.send(("split", split_ok));
            let coalesce_ok = crate::modules::kernel::VirtualFree(
                base_addr as *mut c_void,
                2 * ALLOC_GRANULARITY,
                MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS,
            );
            let _ = tx.send(("coalesce", coalesce_ok));
            let null_ok = crate::modules::kernel::VirtualFree(std::ptr::null_mut(), 0, MEM_RELEASE);
            let _ = tx.send(("null", null_ok));
            let zero_type_ok = crate::modules::kernel::VirtualFree(base_addr as *mut c_void, 0, 0);
            let _ = tx.send(("zero_type", zero_type_ok));
        });

        let timeout = Duration::from_secs(1);
        let r1 = rx.recv_timeout(timeout);
        let r2 = if r1.is_ok() { rx.recv_timeout(timeout) } else { Err(std::sync::mpsc::RecvTimeoutError::Timeout) };
        let r3 = if r2.is_ok() { rx.recv_timeout(timeout) } else { Err(std::sync::mpsc::RecvTimeoutError::Timeout) };
        let r4 = if r3.is_ok() { rx.recv_timeout(timeout) } else { Err(std::sync::mpsc::RecvTimeoutError::Timeout) };

        drop(state_guard);
        worker.join().unwrap();

        // SAFETY: releasing our test placeholder reservation.
        unsafe {
            assert_ne!(VirtualFree(base, 0, MEM_RELEASE), 0);
        }

        assert_eq!(
            r1,
            Ok(("split", 1)),
            "MEM_PRESERVE_PLACEHOLDER VirtualFree must complete without acquiring VIRTUAL_STATE"
        );
        assert_eq!(
            r2,
            Ok(("coalesce", 1)),
            "MEM_COALESCE_PLACEHOLDERS VirtualFree must complete without acquiring VIRTUAL_STATE"
        );
        assert_eq!(
            r3,
            Ok(("null", 0)),
            "null-address VirtualFree must complete without acquiring VIRTUAL_STATE"
        );
        assert_eq!(
            r4,
            Ok(("zero_type", 0)),
            "non-release/non-decommit VirtualFree must complete without acquiring VIRTUAL_STATE"
        );
    }

    /// NEW-1(c) repro: `MEM_DECOMMIT` over a reserved-only (uncommitted) tracked
    /// reservation changes neither `reservations` nor `allocs`, so `note_free`
    /// must not bump `VIRTUAL_GENERATION` or bust a warm `VIRTUAL_COMMIT_CACHE`.
    #[test]
    fn noop_decommit_inside_tracked_reservation_does_not_bump_generation() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let reserved = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            MEM_RESERVE,
            GRAPHICS,
            PAGE_NOACCESS,
        );
        assert!(!reserved.is_null());

        let t0 = Instant::now();
        let _ = title_virtual_committed_at(t0, VIRTUAL_COMMIT_CACHE_TTL);
        let gen_before = VIRTUAL_GENERATION.load(Ordering::Acquire);
        let walks_before = VIRTUAL_WALK_COUNT.load(Ordering::Relaxed);

        assert_ne!(crate::modules::kernel::VirtualFree(reserved, MIB, MEM_DECOMMIT), 0);
        let gen_after = VIRTUAL_GENERATION.load(Ordering::Acquire);
        let _ = title_virtual_committed_at(t0 + Duration::from_millis(10), VIRTUAL_COMMIT_CACHE_TTL);
        let walks_after = VIRTUAL_WALK_COUNT.load(Ordering::Relaxed);

        assert_ne!(crate::modules::kernel::VirtualFree(reserved, 0, MEM_RELEASE), 0);
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert_eq!(
            gen_after, gen_before,
            "no-op MEM_DECOMMIT inside a reserved-only region must not bump VIRTUAL_GENERATION"
        );
        assert_eq!(
            walks_after, walks_before,
            "warm VIRTUAL_COMMIT_CACHE must still hit after no-op MEM_DECOMMIT"
        );
    }

    /// NEW-2 repro: raw `VirtualAlloc(MEM_RESERVE)` followed by
    /// `XMemVirtualAlloc(..., MEM_COMMIT)` on non-zero-offset sub-ranges and
    /// `kernel::VirtualFree(base, 0, MEM_RELEASE)` (or full `MEM_DECOMMIT`) must
    /// immediately drop every committed sub-range inside the released OS allocation
    /// without disturbing unrelated tracked blocks.
    #[test]
    fn raw_virtual_alloc_reserve_with_xmem_subrange_commits_is_cleaned_on_release() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let (base_total, base_gpu) = title_virtual_committed();

        // Keep an unrelated tracked allocation alive to prove we only drop entries in `raw`'s OS allocation.
        let unrelated = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!unrelated.is_null());
        let unrelated_addr = unrelated as usize;

        // 1) Raw VirtualAlloc(MEM_RESERVE) (untracked in `reservations`) + two non-zero-offset XMemVirtualAlloc commits.
        // SAFETY: reserving test address space in our own process.
        let raw = unsafe { VirtualAlloc(std::ptr::null(), 8 * MIB, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!raw.is_null());
        let raw_addr = raw as usize;

        let sub1 = XMemVirtualAlloc(
            (raw_addr + 2 * MIB) as *mut c_void,
            2 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        let sub2 = XMemVirtualAlloc(
            (raw_addr + 5 * MIB) as *mut c_void,
            2 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!sub1.is_null());
        assert!(!sub2.is_null());

        let t0 = Instant::now();
        let (tot_during, gpu_during) = title_virtual_committed_at(t0, VIRTUAL_COMMIT_CACHE_TTL);

        // Full MEM_DECOMMIT (size == 0) at `raw` must clear both sub-ranges.
        assert_ne!(crate::modules::kernel::VirtualFree(raw, 0, MEM_DECOMMIT), 0);
        let sub1_after_decommit = is_virtual_addr_tracked(raw_addr + 2 * MIB);
        let sub2_after_decommit = is_virtual_addr_tracked(raw_addr + 5 * MIB);
        let (tot_after_decommit, gpu_after_decommit) =
            title_virtual_committed_at(t0 + Duration::from_millis(10), VIRTUAL_COMMIT_CACHE_TTL);

        // Re-commit both sub-ranges and release the entire raw OS allocation via MEM_RELEASE.
        assert!(!XMemVirtualAlloc(
            (raw_addr + 2 * MIB) as *mut c_void,
            2 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        )
        .is_null());
        assert!(!XMemVirtualAlloc(
            (raw_addr + 5 * MIB) as *mut c_void,
            2 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        )
        .is_null());
        let _ = title_virtual_committed_at(t0 + Duration::from_millis(20), VIRTUAL_COMMIT_CACHE_TTL);

        assert_ne!(crate::modules::kernel::VirtualFree(raw, 0, MEM_RELEASE), 0);
        let sub1_after_release = is_virtual_addr_tracked(raw_addr + 2 * MIB);
        let sub2_after_release = is_virtual_addr_tracked(raw_addr + 5 * MIB);
        let unrelated_after_release = is_virtual_addr_tracked(unrelated_addr);
        let (tot_after_release, gpu_after_release) =
            title_virtual_committed_at(t0 + Duration::from_millis(30), VIRTUAL_COMMIT_CACHE_TTL);

        // Clean up the unrelated block before assertions.
        assert_ne!(crate::modules::kernel::VirtualFree(unrelated, 0, MEM_RELEASE), 0);
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert_eq!((tot_during - base_total, gpu_during - base_gpu), (6 * MIB, 6 * MIB));
        assert!(
            !sub1_after_decommit && !sub2_after_decommit,
            "full MEM_DECOMMIT on raw VirtualAlloc reservation must drop non-zero-offset XMemVirtualAlloc sub-ranges"
        );
        assert_eq!(
            (tot_after_decommit - base_total, gpu_after_decommit - base_gpu),
            (2 * MIB, 2 * MIB)
        );
        assert!(
            !sub1_after_release && !sub2_after_release,
            "MEM_RELEASE on raw VirtualAlloc reservation must drop all non-zero-offset XMemVirtualAlloc sub-ranges"
        );
        assert!(
            unrelated_after_release,
            "MEM_RELEASE on raw VirtualAlloc reservation must not disturb unrelated tracked blocks"
        );
        assert_eq!(
            (tot_after_release - base_total, gpu_after_release - base_gpu),
            (2 * MIB, 2 * MIB),
            "MEM_RELEASE on raw VirtualAlloc reservation must immediately drop committed sub-ranges from totals"
        );
    }

    /// Round 4 Defect 1 repro: Windows aligns `VirtualFree` addresses down to the
    /// 4 KiB page, so `VirtualFree(p + 0x100, 0, MEM_RELEASE)` and
    /// `VirtualFree(raw + 0x100, 0, MEM_DECOMMIT)` succeed and free the whole
    /// allocation; bookkeeping must align down once (`page_base`) and drop all
    /// reservations and committed entries without leaving stale state.
    #[test]
    fn unaligned_virtual_free_drops_tracked_and_raw_entries() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let t0 = Instant::now();
        let (base_total, base_gpu) = title_virtual_committed_at(t0, VIRTUAL_COMMIT_CACHE_TTL);

        // 1) Tracked MEM_RESERVE | MEM_COMMIT freed via `p + 0x100`.
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!p.is_null());
        let p_addr = p as usize;

        // 2) Tracked MEM_RESERVE with non-zero-offset commit freed via `p_sub + 0x100`.
        let p_sub = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            MEM_RESERVE,
            GRAPHICS,
            PAGE_NOACCESS,
        );
        assert!(!p_sub.is_null());
        let p_sub_addr = p_sub as usize;
        assert!(!XMemVirtualAlloc(
            (p_sub_addr + 2 * MIB) as *mut c_void,
            2 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        )
        .is_null());

        let _ = title_virtual_committed_at(t0 + Duration::from_millis(5), VIRTUAL_COMMIT_CACHE_TTL);

        assert_ne!(
            crate::modules::kernel::VirtualFree((p_addr + 0x100) as *mut c_void, 0, MEM_RELEASE),
            0
        );
        assert_ne!(
            crate::modules::kernel::VirtualFree(
                (p_sub_addr + 0x100) as *mut c_void,
                0,
                MEM_RELEASE,
            ),
            0
        );

        let (p_res_left, p_alloc_left, p_sub_res_left, p_sub_alloc_left) = {
            let state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
            (
                state.reservations.contains_key(&p_addr),
                state.intersects_allocs(p_addr, p_addr + 4 * MIB),
                state.reservations.contains_key(&p_sub_addr),
                state.intersects_allocs(p_sub_addr, p_sub_addr + 4 * MIB),
            )
        };
        let (tot_after_tracked, gpu_after_tracked) =
            title_virtual_committed_at(t0 + Duration::from_millis(10), VIRTUAL_COMMIT_CACHE_TTL);

        // 3) Raw VirtualAlloc(MEM_RESERVE) + XMemVirtualAlloc sub-range commit freed via
        //    `raw + 0x100` full MEM_DECOMMIT and then `raw + 0x100` MEM_RELEASE.
        // SAFETY: reserving test address space in our own process.
        let raw = unsafe { VirtualAlloc(std::ptr::null(), 8 * MIB, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!raw.is_null());
        let raw_addr = raw as usize;
        assert!(!XMemVirtualAlloc(
            (raw_addr + 2 * MIB) as *mut c_void,
            2 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        )
        .is_null());
        let _ = title_virtual_committed_at(t0 + Duration::from_millis(15), VIRTUAL_COMMIT_CACHE_TTL);

        assert_ne!(
            crate::modules::kernel::VirtualFree(
                (raw_addr + 0x100) as *mut c_void,
                0,
                MEM_DECOMMIT,
            ),
            0
        );
        let raw_tracked_after_decommit = is_virtual_addr_tracked(raw_addr + 2 * MIB);
        let (tot_after_raw_decommit, gpu_after_raw_decommit) =
            title_virtual_committed_at(t0 + Duration::from_millis(20), VIRTUAL_COMMIT_CACHE_TTL);

        assert!(!XMemVirtualAlloc(
            (raw_addr + 2 * MIB) as *mut c_void,
            2 * MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        )
        .is_null());
        let _ = title_virtual_committed_at(t0 + Duration::from_millis(25), VIRTUAL_COMMIT_CACHE_TTL);

        assert_ne!(
            crate::modules::kernel::VirtualFree(
                (raw_addr + 0x100) as *mut c_void,
                0,
                MEM_RELEASE,
            ),
            0
        );
        let raw_tracked_after_release = is_virtual_addr_tracked(raw_addr + 2 * MIB);
        let (tot_after_raw_release, gpu_after_raw_release) =
            title_virtual_committed_at(t0 + Duration::from_millis(30), VIRTUAL_COMMIT_CACHE_TTL);

        // 4) Unaligned cross-page partial MEM_DECOMMIT (`p2 + 0xF00`, size `0x200` -> 2 pages).
        let p2 = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * OS_PAGE,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!p2.is_null());
        let p2_addr = p2 as usize;
        assert_ne!(
            crate::modules::kernel::VirtualFree(
                (p2_addr + 0xF00) as *mut c_void,
                0x200,
                MEM_DECOMMIT,
            ),
            0
        );
        let p2_os_committed = query_committed_in_range(p2_addr, 4 * OS_PAGE);
        let p2_page0 = is_virtual_addr_tracked(p2_addr);
        let p2_page1 = is_virtual_addr_tracked(p2_addr + OS_PAGE);
        let p2_page2 = is_virtual_addr_tracked(p2_addr + 2 * OS_PAGE);
        assert_ne!(crate::modules::kernel::VirtualFree(p2, 0, MEM_RELEASE), 0);

        // Clean up any stale entries before assertions so subsequent tests stay isolated.
        {
            let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let gen_next = state.next_generation();
            state.reservations.remove(&p_addr);
            state.reservations.remove(&p_sub_addr);
            state.remove_range(p_addr, p_addr + 4 * MIB, gen_next);
            state.remove_range(p_sub_addr, p_sub_addr + 4 * MIB, gen_next);
            state.remove_range(raw_addr, raw_addr + 8 * MIB, gen_next);
            state.publish_generation();
        }
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert!(
            !p_res_left && !p_alloc_left,
            "VirtualFree(p + 0x100, 0, MEM_RELEASE) left stale tracked entries (res={p_res_left}, alloc={p_alloc_left})"
        );
        assert!(
            !p_sub_res_left && !p_sub_alloc_left,
            "VirtualFree(p_sub + 0x100, 0, MEM_RELEASE) left stale tracked entries (res={p_sub_res_left}, alloc={p_sub_alloc_left})"
        );
        assert_eq!(
            (tot_after_tracked - base_total, gpu_after_tracked - base_gpu),
            (0, 0),
            "unaligned MEM_RELEASE must immediately drop committed totals"
        );
        assert!(
            !raw_tracked_after_decommit,
            "VirtualFree(raw + 0x100, 0, MEM_DECOMMIT) left stale entry for sub-range commit"
        );
        assert_eq!(
            (tot_after_raw_decommit - base_total, gpu_after_raw_decommit - base_gpu),
            (0, 0),
            "unaligned raw full MEM_DECOMMIT must immediately drop committed totals"
        );
        assert!(
            !raw_tracked_after_release,
            "VirtualFree(raw + 0x100, 0, MEM_RELEASE) left stale entry for sub-range commit"
        );
        assert_eq!(
            (tot_after_raw_release - base_total, gpu_after_raw_release - base_gpu),
            (0, 0),
            "unaligned raw MEM_RELEASE must immediately drop committed totals"
        );
        assert_eq!(p2_os_committed, 2 * OS_PAGE);
        assert!(
            !p2_page0 && !p2_page1 && p2_page2,
            "cross-page unaligned MEM_DECOMMIT must drop both affected pages (p0={p2_page0}, p1={p2_page1}, p2={p2_page2})"
        );
    }

    /// Round 4 Defect 2 deterministic repro: a concurrent `XMemVirtualAlloc(raw + off, ..., MEM_COMMIT)`
    /// arriving between the untracked check and `host_free` must serialize against the
    /// free and never leave a stale entry in `VIRTUAL_STATE.allocs`.
    #[test]
    fn deterministic_commit_racing_untracked_virtual_free_leaves_no_stale_entry() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        // 1) Raw MEM_RELEASE race via host_free hook.
        // SAFETY: reserving test address space in our own process.
        let raw_rel = unsafe { VirtualAlloc(std::ptr::null(), 8 * MIB, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!raw_rel.is_null());
        let raw_rel_addr = raw_rel as usize;

        let (start_tx, start_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<bool>();
        let committer = std::thread::spawn(move || {
            let _ = start_rx.recv();
            let ptr = XMemVirtualAlloc(
                (raw_rel_addr + 2 * MIB) as *mut c_void,
                2 * MIB,
                MEM_COMMIT,
                GRAPHICS,
                PAGE_READWRITE,
            );
            let _ = done_tx.send(!ptr.is_null());
        });

        let mut commit_finished_before_release = false;
        let ok_rel = virtual_free_tracked(raw_rel, 0, MEM_RELEASE, |a, s, f| {
            let _ = start_tx.send(());
            if done_rx.recv_timeout(Duration::from_millis(25)).is_ok() {
                commit_finished_before_release = true;
            }
            // SAFETY: freeing our own test reservation.
            unsafe { VirtualFree(a, s, f) }
        });
        committer.join().unwrap();

        let rel_os_committed = query_committed_in_range(raw_rel_addr + 2 * MIB, 2 * MIB);
        let rel_tracked = is_virtual_addr_tracked(raw_rel_addr + 2 * MIB);

        // 2) Raw full MEM_DECOMMIT race via host_free hook.
        // SAFETY: reserving test address space in our own process.
        let raw_dec = unsafe { VirtualAlloc(std::ptr::null(), 8 * MIB, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!raw_dec.is_null());
        let raw_dec_addr = raw_dec as usize;

        let (start_tx2, start_rx2) = std::sync::mpsc::channel::<()>();
        let (done_tx2, done_rx2) = std::sync::mpsc::channel::<bool>();
        let committer2 = std::thread::spawn(move || {
            let _ = start_rx2.recv();
            let ptr = XMemVirtualAlloc(
                (raw_dec_addr + 2 * MIB) as *mut c_void,
                2 * MIB,
                MEM_COMMIT,
                GRAPHICS,
                PAGE_READWRITE,
            );
            let _ = done_tx2.send(!ptr.is_null());
        });

        let ok_dec = virtual_free_tracked(raw_dec, 0, MEM_DECOMMIT, |a, s, f| {
            let _ = start_tx2.send(());
            let _ = done_rx2.recv_timeout(Duration::from_millis(25));
            // SAFETY: decommitting our own test reservation.
            unsafe { VirtualFree(a, s, f) }
        });
        committer2.join().unwrap();

        let dec_os_committed = query_committed_in_range(raw_dec_addr + 2 * MIB, 2 * MIB);
        let dec_tracked = is_virtual_addr_tracked(raw_dec_addr + 2 * MIB);

        // Clean up before asserting.
        assert_ne!(crate::modules::kernel::VirtualFree(raw_dec, 0, MEM_RELEASE), 0);
        {
            let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let gen_next = state.next_generation();
            state.remove_range(raw_rel_addr, raw_rel_addr + 8 * MIB, gen_next);
            state.remove_range(raw_dec_addr, raw_dec_addr + 8 * MIB, gen_next);
            state.publish_generation();
        }
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert_ne!(ok_rel, 0);
        assert_ne!(ok_dec, 0);
        assert_eq!(rel_os_committed, 0);
        assert!(
            !rel_tracked,
            "deterministic raw MEM_RELEASE race left stale allocs entry \
             (commit_finished_before_release={commit_finished_before_release}, os_committed={rel_os_committed})"
        );
        assert!(
            !(dec_tracked && dec_os_committed == 0),
            "deterministic raw MEM_DECOMMIT race left stale allocs entry \
             (tracked={dec_tracked}, os_committed={dec_os_committed})"
        );
        assert_eq!(
            dec_tracked,
            dec_os_committed > 0,
            "raw MEM_DECOMMIT race diverged between VIRTUAL_STATE and OS truth"
        );
    }

    /// Round 4 Defect 2 staggered real-thread stress repro: 1000 iterations for each
    /// of raw MEM_RELEASE, raw full decommit, raw partial decommit, tracked MEM_RELEASE,
    /// and tracked partial decommit must report 0 stale entries and 0 dropped live entries.
    #[test]
    fn concurrent_commit_and_virtual_free_never_leaves_stale_entries() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        #[derive(Clone, Copy)]
        enum Scenario {
            RawMemRelease,
            RawFullDecommit,
            RawPartialDecommit,
            TrackedMemRelease,
            TrackedPartialDecommit,
        }

        const ITERS: usize = 1000;
        const RES_SIZE: usize = 2 * ALLOC_GRANULARITY;
        const COMMIT_OFF: usize = ALLOC_GRANULARITY;
        const COMMIT_SIZE: usize = ALLOC_GRANULARITY;

        let run_scenario = |scenario: Scenario| -> (usize, usize, usize) {
            let shared_base = Arc::new(AtomicUsize::new(0));
            let shared_iter = Arc::new(AtomicUsize::new(0));
            let start_barrier = Arc::new(std::sync::Barrier::new(2));
            let end_barrier = Arc::new(std::sync::Barrier::new(2));

            let w_base = shared_base.clone();
            let w_iter = shared_iter.clone();
            let w_start = start_barrier.clone();
            let w_end = end_barrier.clone();

            let worker = std::thread::spawn(move || {
                for _ in 0..ITERS {
                    w_start.wait();
                    let iter = w_iter.load(Ordering::Acquire);
                    if iter & 1 == 0 {
                        let spins = ((iter >> 1) & 31) * 16;
                        for _ in 0..spins {
                            std::hint::spin_loop();
                        }
                    }
                    let base = w_base.load(Ordering::Acquire);
                    let _ = XMemVirtualAlloc(
                        (base + COMMIT_OFF) as *mut c_void,
                        COMMIT_SIZE,
                        MEM_COMMIT,
                        GRAPHICS,
                        PAGE_READWRITE,
                    );
                    w_end.wait();
                }
            });

            let mut stale_hits = 0usize;
            let mut dropped_live = 0usize;
            let mut stale_reservations = 0usize;

            for iter in 0..ITERS {
                let raw_or_tracked = match scenario {
                    Scenario::RawMemRelease
                    | Scenario::RawFullDecommit
                    | Scenario::RawPartialDecommit => {
                        // SAFETY: reserving test address space in our own process.
                        unsafe { VirtualAlloc(std::ptr::null(), RES_SIZE, MEM_RESERVE, PAGE_NOACCESS) }
                    }
                    Scenario::TrackedMemRelease | Scenario::TrackedPartialDecommit => {
                        XMemVirtualAlloc(
                            std::ptr::null_mut(),
                            RES_SIZE,
                            MEM_RESERVE,
                            GRAPHICS,
                            PAGE_NOACCESS,
                        )
                    }
                };
                assert!(!raw_or_tracked.is_null());
                let base = raw_or_tracked as usize;

                shared_base.store(base, Ordering::Release);
                shared_iter.store(iter, Ordering::Release);
                start_barrier.wait();

                if iter & 1 == 1 {
                    let spins = ((iter >> 1) & 31) * 16;
                    for _ in 0..spins {
                        std::hint::spin_loop();
                    }
                }
                let ok = match scenario {
                    Scenario::RawMemRelease | Scenario::TrackedMemRelease => {
                        crate::modules::kernel::VirtualFree(base as *mut c_void, 0, MEM_RELEASE)
                    }
                    Scenario::RawFullDecommit => {
                        crate::modules::kernel::VirtualFree(base as *mut c_void, 0, MEM_DECOMMIT)
                    }
                    Scenario::RawPartialDecommit | Scenario::TrackedPartialDecommit => {
                        crate::modules::kernel::VirtualFree(
                            (base + COMMIT_OFF) as *mut c_void,
                            COMMIT_SIZE,
                            MEM_DECOMMIT,
                        )
                    }
                };
                assert_ne!(ok, 0);
                end_barrier.wait();

                let os_committed = query_committed_in_range(base + COMMIT_OFF, COMMIT_SIZE);
                let tracked = is_virtual_addr_tracked(base + COMMIT_OFF);
                if tracked && os_committed == 0 {
                    stale_hits += 1;
                } else if !tracked && os_committed > 0 {
                    dropped_live += 1;
                }
                if matches!(scenario, Scenario::RawMemRelease | Scenario::TrackedMemRelease)
                    && VIRTUAL_STATE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .reservations
                        .contains_key(&base)
                {
                    stale_reservations += 1;
                }

                // Release non-MEM_RELEASE reservations and scrub any stale state from buggy runs.
                if !matches!(scenario, Scenario::RawMemRelease | Scenario::TrackedMemRelease) {
                    assert_ne!(
                        crate::modules::kernel::VirtualFree(base as *mut c_void, 0, MEM_RELEASE),
                        0
                    );
                }
                if tracked && os_committed == 0 {
                    let mut state = VIRTUAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
                    let gen_next = state.next_generation();
                    state.reservations.remove(&base);
                    state.remove_range(base, base + RES_SIZE, gen_next);
                    state.publish_generation();
                }
            }

            worker.join().unwrap();
            (stale_hits, dropped_live, stale_reservations)
        };

        let raw_rel = run_scenario(Scenario::RawMemRelease);
        let raw_full_dec = run_scenario(Scenario::RawFullDecommit);
        let raw_part_dec = run_scenario(Scenario::RawPartialDecommit);
        let tracked_rel = run_scenario(Scenario::TrackedMemRelease);
        let tracked_part_dec = run_scenario(Scenario::TrackedPartialDecommit);

        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        eprintln!(
            "staggered_loop_results (1000 iters each): raw_mem_release={raw_rel:?}, \
             raw_full_decommit={raw_full_dec:?}, raw_partial_decommit={raw_part_dec:?}, \
             tracked_mem_release={tracked_rel:?}, tracked_partial_decommit={tracked_part_dec:?}"
        );

        assert_eq!(
            (raw_rel, raw_full_dec, raw_part_dec, tracked_rel, tracked_part_dec),
            ((0, 0, 0), (0, 0, 0), (0, 0, 0), (0, 0, 0), (0, 0, 0)),
            "concurrent commit + VirtualFree left stale/dropped entries: \
             raw_mem_release={raw_rel:?}, raw_full_decommit={raw_full_dec:?}, \
             raw_partial_decommit={raw_part_dec:?}, tracked_mem_release={tracked_rel:?}, \
             tracked_partial_decommit={tracked_part_dec:?}"
        );
    }

    /// Round 4 Defect 3 repro: `VirtualQueryEx` must never run while `VIRTUAL_STATE`
    /// is held, and tracked `MEM_RELEASE` whose base is in `reservations` must
    /// short-circuit without calling `VirtualQueryEx` even when a higher tracked
    /// allocation exists.
    #[test]
    fn virtual_query_never_runs_while_virtual_state_is_held() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        // Place a high tracked allocation above 4 GiB so every 32-bit allocation below it
        // has a strictly higher tracked entry in `VIRTUAL_STATE.allocs`.
        let high_tracked = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!high_tracked.is_null());

        let low_tracked = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_READWRITE,
        );
        assert!(!low_tracked.is_null());
        assert!((low_tracked as usize) < (high_tracked as usize));

        let alloc_below_4g = |size: usize, kind: u32, protect: u32| -> *mut c_void {
            let mut req = MEM_ADDRESS_REQUIREMENTS {
                LowestStartingAddress: std::ptr::null_mut(),
                HighestEndingAddress: u32::MAX as *mut c_void,
                Alignment: 0,
            };
            let mut param = MEM_EXTENDED_PARAMETER::default();
            param.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
            param.Anonymous2.Pointer = (&raw mut req).cast();
            // SAFETY: reserving test address space below 4 GiB.
            unsafe {
                VirtualAlloc2(
                    GetCurrentProcess(),
                    std::ptr::null(),
                    size,
                    kind,
                    protect,
                    &mut param,
                    1,
                )
            }
        };

        let raw_low = alloc_below_4g(4 * MIB, MEM_RESERVE, PAGE_NOACCESS);
        assert!(!raw_low.is_null());
        let raw_low_addr = raw_low as usize;
        assert!(raw_low_addr < (high_tracked as usize));
        assert!(!XMemVirtualAlloc(
            (raw_low_addr + MIB) as *mut c_void,
            MIB,
            MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        )
        .is_null());

        let untracked_low = alloc_below_4g(ALLOC_GRANULARITY, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        assert!(!untracked_low.is_null());
        assert!((untracked_low as usize) < (high_tracked as usize));

        // 1) Tracked MEM_RELEASE with higher tracked alloc: must short-circuit (0 VirtualQueryEx).
        let q1_before = VIRTUAL_QUERY_COUNT.load(Ordering::Relaxed);
        let l1_before = VIRTUAL_QUERY_WHILE_LOCKED.load(Ordering::Relaxed);
        assert_ne!(crate::modules::kernel::VirtualFree(low_tracked, 0, MEM_RELEASE), 0);
        let q1_delta = VIRTUAL_QUERY_COUNT.load(Ordering::Relaxed) - q1_before;
        let l1_delta = VIRTUAL_QUERY_WHILE_LOCKED.load(Ordering::Relaxed) - l1_before;

        // 2) Raw reservation with sub-range commit below highest tracked alloc: queries OS unlocked.
        let q2_before = VIRTUAL_QUERY_COUNT.load(Ordering::Relaxed);
        let l2_before = VIRTUAL_QUERY_WHILE_LOCKED.load(Ordering::Relaxed);
        assert_ne!(crate::modules::kernel::VirtualFree(raw_low, 0, MEM_RELEASE), 0);
        let q2_delta = VIRTUAL_QUERY_COUNT.load(Ordering::Relaxed) - q2_before;
        let l2_delta = VIRTUAL_QUERY_WHILE_LOCKED.load(Ordering::Relaxed) - l2_before;
        let raw_low_still_tracked = is_virtual_addr_tracked(raw_low_addr + MIB);

        // 3) Untracked MEM_RELEASE below highest tracked alloc: queries OS unlocked.
        let q3_before = VIRTUAL_QUERY_COUNT.load(Ordering::Relaxed);
        let l3_before = VIRTUAL_QUERY_WHILE_LOCKED.load(Ordering::Relaxed);
        assert_ne!(crate::modules::kernel::VirtualFree(untracked_low, 0, MEM_RELEASE), 0);
        let q3_delta = VIRTUAL_QUERY_COUNT.load(Ordering::Relaxed) - q3_before;
        let l3_delta = VIRTUAL_QUERY_WHILE_LOCKED.load(Ordering::Relaxed) - l3_before;

        // 4) Stats walk: queries OS unlocked.
        let q4_before = VIRTUAL_QUERY_COUNT.load(Ordering::Relaxed);
        let l4_before = VIRTUAL_QUERY_WHILE_LOCKED.load(Ordering::Relaxed);
        let _ = title_virtual_committed_at(Instant::now(), Duration::ZERO);
        let q4_delta = VIRTUAL_QUERY_COUNT.load(Ordering::Relaxed) - q4_before;
        let l4_delta = VIRTUAL_QUERY_WHILE_LOCKED.load(Ordering::Relaxed) - l4_before;

        // Clean up high_tracked before assertions.
        assert_ne!(crate::modules::kernel::VirtualFree(high_tracked, 0, MEM_RELEASE), 0);
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        assert_eq!(
            (q1_delta, l1_delta),
            (0, 0),
            "tracked MEM_RELEASE with base in reservations must short-circuit without VirtualQueryEx \
             (queries={q1_delta}, while_locked={l1_delta})"
        );
        assert!(
            q2_delta > 0 && l2_delta == 0,
            "raw MEM_RELEASE must query OS unlocked (queries={q2_delta}, while_locked={l2_delta})"
        );
        assert!(!raw_low_still_tracked);
        assert!(
            q3_delta > 0 && l3_delta == 0,
            "untracked MEM_RELEASE must never call VirtualQueryEx while VIRTUAL_STATE is held \
             (queries={q3_delta}, while_locked={l3_delta})"
        );
        assert!(
            q4_delta > 0 && l4_delta == 0,
            "stats walk must query OS unlocked (queries={q4_delta}, while_locked={l4_delta})"
        );
    }

    #[test]
    fn fixed_base_reservation_tracking_hit_miss_and_free_cleanup() {
        let _mem_guard = TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;

        // 1) Constrained (null-base) reservation must NOT be tracked as fixed-base.
        let constrained = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * MIB,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS,
            PAGE_READWRITE,
        );
        assert!(!constrained.is_null());
        let c_addr = constrained as usize;
        assert_eq!(
            fixed_base_reservation_at(c_addr),
            None,
            "null-base constrained reservation must not appear as fixed-base"
        );

        // 2) Fixed-base (`!constrained`) reservation must be recorded and hit across its range.
        let mut fixed = std::ptr::null_mut();
        for _ in 0..8 {
            // SAFETY: probe free VA slot and release it immediately.
            let probe = unsafe { VirtualAlloc(std::ptr::null(), 4 * MIB, MEM_RESERVE, PAGE_NOACCESS) };
            assert!(!probe.is_null());
            // SAFETY: releasing our probe reservation.
            unsafe { assert_ne!(VirtualFree(probe, 0, MEM_RELEASE), 0) };

            fixed = XMemVirtualAlloc(
                probe,
                4 * MIB,
                MEM_RESERVE | MEM_COMMIT,
                GRAPHICS,
                PAGE_READWRITE,
            );
            if !fixed.is_null() {
                break;
            }
        }
        assert!(!fixed.is_null(), "failed to reserve at a probed fixed address");
        let f_addr = fixed as usize;
        let expected = Some((f_addr, 4 * MIB));

        assert_eq!(fixed_base_reservation_at(f_addr), expected, "hit at reservation base");
        assert_eq!(fixed_base_reservation_at(f_addr + 2 * MIB), expected, "hit inside reservation");
        assert_eq!(
            fixed_base_reservation_at(f_addr + 4 * MIB - 1),
            expected,
            "hit at last byte of reservation"
        );
        assert_eq!(
            fixed_base_reservation_at(f_addr.saturating_sub(1)),
            None,
            "miss immediately below reservation"
        );
        assert_eq!(
            fixed_base_reservation_at(f_addr + 4 * MIB),
            None,
            "miss at reservation end (exclusive)"
        );
        assert!(
            fixed_base_reservations().contains(&(f_addr, 4 * MIB)),
            "fixed_base_reservations() must list the live fixed-base reservation"
        );

        // 3) Partial MEM_DECOMMIT keeps the fixed-base reservation alive.
        assert_ne!(
            crate::modules::kernel::VirtualFree(fixed, MIB, MEM_DECOMMIT),
            0
        );
        assert_eq!(
            fixed_base_reservation_at(f_addr),
            expected,
            "MEM_DECOMMIT must not drop the fixed-base reservation"
        );

        // 4) MEM_RELEASE cleanly removes the fixed-base reservation.
        assert_ne!(
            crate::modules::kernel::VirtualFree(fixed, 0, MEM_RELEASE),
            0
        );
        assert_eq!(
            fixed_base_reservation_at(f_addr),
            None,
            "MEM_RELEASE must remove the fixed-base reservation"
        );
        assert!(
            !fixed_base_reservations().iter().any(|&(b, _)| b == f_addr),
            "fixed_base_reservations() must not retain released reservation"
        );

        // Clean up the constrained reservation as well.
        assert_ne!(
            crate::modules::kernel::VirtualFree(constrained, 0, MEM_RELEASE),
            0
        );
        *VIRTUAL_COMMIT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(test)]
mod map_tests {
    use super::*;

    #[test]
    fn unknown_page_keeps_the_old_mapping() {
        // It allocates a physical page, so it must not run inside another
        // test's before/after working-set measurement.
        let _mem_guard = super::tests::TEST_MEM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // A reservation of 64 KiB pages and one physical page mapped into it.
        let at = XMemVirtualAlloc(std::ptr::null_mut(), 2 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!at.is_null());
        let (mut n, mut page) = (1usize, 0usize);
        assert_ne!(XMemAllocatePhysicalPages(0, &mut n, &mut page), 0);
        assert_eq!(XMemMapPhysicalPages(at, 1, &page), at);
        // SAFETY: the page is mapped at `at`.
        unsafe { at.cast::<u32>().write_volatile(0x1234_5678) };
        // A list naming a page that does not exist fails as a whole.
        let bogus = page + (1 << 20) * FRAMES;
        assert!(XMemMapPhysicalPages(at, 1, &bogus).is_null());
        // ... and leaves the page where it was.
        // SAFETY: still mapped (the call changed nothing).
        assert_eq!(unsafe { at.cast::<u32>().read_volatile() }, 0x1234_5678);
    }
}
