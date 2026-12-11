//! Lock-free atomic bitmap descriptor slot allocator with 32-bit generational
//! handles and fence-ordered retirement rings.
//!
//! Memory footprint at 2M slots (`2_097_152`):
//! - `used` bitmap:     256 KiB (1 bit per slot)
//! - `retiring` bitmap: 256 KiB (1 bit per slot, prevents duplicate retire)
//! - `gens` table:      8 MiB (`u32` generation per slot — 4.29 billion cycles)
//! - `cursors`:         4 KiB (64 cache-line-padded atomic cursors)
//! - `retire_rings`:    ~1 KiB inline (16 fence-ordered rings)
//!
//! Total: ~8.51 MiB (<= 9 MiB, replacing ~32 MiB of per-slot mutexes).

use std::collections::VecDeque;
use std::ops::{Deref, DerefMut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Null slot guarding the end of the lower title range, matching `descriptor::layout::TITLE_NULL_SLOT`.
pub const TITLE_NULL_SLOT: u32 = super::layout::TITLE_NULL_SLOT;

/// Start of the unified host reserved descriptor window (inclusive), matching `descriptor::layout::HEAP_VIEW_SLOT`.
pub const RESERVED_START: u32 = super::layout::HEAP_VIEW_SLOT;

/// End of the unified host reserved descriptor window (exclusive), matching `descriptor::layout::PORTABLE_VIEWS`.
pub const RESERVED_END: u32 = super::layout::PORTABLE_VIEWS;

/// Standard 1M descriptor heap capacity (`descriptor::layout::PORTABLE_VIEWS`).
pub const CAPACITY_1M: usize = super::layout::PORTABLE_VIEWS as usize;

/// Extended 2M descriptor heap capacity (`descriptor::layout::UNCAPPED_VIEWS`, `2^21`).
pub const CAPACITY_2M: usize = super::layout::UNCAPPED_VIEWS as usize;

/// Number of cache-line-padded rotating search cursors.
pub const NUM_CURSOR_SHARDS: usize = 64;

/// Number of sharded fence-ordered retirement rings.
pub const NUM_RETIRE_RINGS: usize = 16;

/// First 64-slot bitmap word that is 100% inside the reserved window.
const FIRST_FULL_RESERVED_WORD: usize = (TITLE_NULL_SLOT as usize).div_ceil(64);

/// First 64-slot bitmap word at or past `RESERVED_END`.
const RESERVED_END_WORD: usize = (RESERVED_END as usize) / 64;

/// Advances `word_idx` to the next allocatable bitmap word, skipping the
/// permanently reserved window in O(1).
#[inline]
const fn next_usable_word(word_idx: usize, word_count: usize) -> usize {
    let mut next = word_idx + 1;
    if next >= FIRST_FULL_RESERVED_WORD && next < RESERVED_END_WORD {
        next = RESERVED_END_WORD;
    }
    if next >= word_count { 0 } else { next }
}

/// Pads and aligns a value to a 64-byte cache line to avoid false sharing.
#[repr(align(64))]
#[derive(Debug, Default)]
pub struct CachePadded<T>(T);

impl<T> CachePadded<T> {
    /// Wraps `value` in a 64-byte aligned container.
    #[inline]
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// Consumes the wrapper and returns the inner value.
    #[inline]
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> Deref for CachePadded<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for CachePadded<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Generational descriptor slot handle with 32-bit generation counter.
///
/// Uses raw identifier `r#gen` because `gen` is a reserved keyword in Rust 2024.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotHandle {
    pub index: u32,
    pub r#gen: u32,
}

impl SlotHandle {
    /// Constructs a new `SlotHandle`.
    #[inline]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self {
            index,
            r#gen: generation,
        }
    }

    /// Returns the handle's generation counter.
    #[inline]
    pub const fn generation(self) -> u32 {
        self.r#gen
    }
}

/// Lock-free atomic bitmap slot allocator with fence-ordered reclamation.
pub struct SlotTable {
    capacity: u32,
    used: Box<[AtomicU64]>,
    retiring: Box<[AtomicU64]>,
    gens: Box<[AtomicU32]>,
    cursors: [CachePadded<AtomicU32>; NUM_CURSOR_SHARDS],
    retire_rings: [Mutex<VecDeque<(SlotHandle, u64)>>; NUM_RETIRE_RINGS],
}

impl SlotTable {
    /// Creates a new `SlotTable` with the given `capacity`.
    ///
    /// Pre-marks `TITLE_NULL_SLOT` (`606_782`), the unified host reserved window
    /// `[606_783, 1_000_000)`, and (on heaps larger than 1M) the trailing `heap_null`
    /// slot `capacity - 1` so every allocatable slot matches `descriptor::layout::HeapLayout`.
    ///
    /// # Panics
    /// Panics if `capacity < 1_000_000` or `capacity > u32::MAX as usize`.
    pub fn new(capacity: usize) -> Self {
        assert!(
            capacity >= RESERVED_END as usize,
            "SlotTable capacity ({capacity}) must be at least {RESERVED_END}"
        );
        assert!(
            capacity <= u32::MAX as usize,
            "SlotTable capacity ({capacity}) exceeds u32::MAX"
        );

        let word_count = capacity.div_ceil(64);
        let mut used: Box<[AtomicU64]> = (0..word_count)
            .map(|_| AtomicU64::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();

        // Pre-mark title null slot (606_782) + unified reserved window [606_783, 1_000_000)
        // as permanently used.
        set_bit_range(&mut used, TITLE_NULL_SLOT as usize, RESERVED_END as usize);

        // On heaps larger than 1M, reserve the trailing `heap_null` slot (`capacity - 1`)
        // alongside any out-of-capacity tail bits in the final word.
        let total_bits = word_count * 64;
        let tail_start = if capacity > RESERVED_END as usize {
            capacity - 1
        } else {
            capacity
        };
        if tail_start < total_bits {
            set_bit_range(&mut used, tail_start, total_bits);
        }

        let retiring: Box<[AtomicU64]> = (0..word_count)
            .map(|_| AtomicU64::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();

        let gens: Box<[AtomicU32]> = (0..capacity)
            .map(|_| AtomicU32::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();

        // Spread initial shard cursors evenly across allocatable words.
        let low_words = FIRST_FULL_RESERVED_WORD;
        let high_start_word = RESERVED_END_WORD;
        let high_words = word_count.saturating_sub(high_start_word);
        let usable_words = low_words + high_words;

        let cursors = std::array::from_fn(|i| {
            let pos = (i * usable_words) / NUM_CURSOR_SHARDS;
            let start_word = if pos < low_words {
                pos
            } else {
                high_start_word + (pos - low_words)
            };
            CachePadded::new(AtomicU32::new(start_word as u32))
        });

        let retire_rings = std::array::from_fn(|_| Mutex::new(VecDeque::new()));

        Self {
            capacity: capacity as u32,
            used,
            retiring,
            gens,
            cursors,
            retire_rings,
        }
    }

    /// Returns the total slot capacity (including the reserved window).
    #[inline]
    pub const fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Returns `true` if `slot` is `TITLE_NULL_SLOT` (`606_782`) or lies inside the
    /// unified host reserved window `[606_783, 1_000_000)`.
    #[inline]
    pub const fn is_reserved(slot: u32) -> bool {
        slot >= TITLE_NULL_SLOT && slot < RESERVED_END
    }

    /// Returns `true` if `slot` cannot be allocated in this table: out of bounds,
    /// `TITLE_NULL_SLOT`, inside `[RESERVED_START, RESERVED_END)`, or the trailing
    /// `heap_null` slot (`capacity - 1`) on heaps larger than `CAPACITY_1M`.
    #[inline]
    pub const fn is_reserved_for_capacity(&self, slot: u32) -> bool {
        slot >= self.capacity
            || Self::is_reserved(slot)
            || (self.capacity > RESERVED_END && slot == self.capacity - 1)
    }

    /// Returns the number of currently allocated (live or pending reclamation)
    /// non-reserved slots.
    pub fn allocated_count(&self) -> usize {
        let mut total_used = 0usize;
        for w in self.used.iter() {
            total_used += w.load(Ordering::Relaxed).count_ones() as usize;
        }
        let window_reserved = (RESERVED_END - TITLE_NULL_SLOT) as usize;
        let heap_null_reserved = usize::from(self.capacity > RESERVED_END);
        let tail_count = (self.used.len() * 64) - (self.capacity as usize);
        total_used.saturating_sub(window_reserved + heap_null_reserved + tail_count)
    }

    /// Returns total memory footprint in bytes (inline struct + bitmaps + gens + ring buffers).
    pub fn state_bytes(&self) -> usize {
        let used_bytes = self.used.len() * std::mem::size_of::<AtomicU64>();
        let retiring_bytes = self.retiring.len() * std::mem::size_of::<AtomicU64>();
        let gens_bytes = self.gens.len() * std::mem::size_of::<AtomicU32>();
        let rings_heap: usize = self
            .retire_rings
            .iter()
            .map(|ring| {
                let guard = ring.lock().unwrap_or_else(|e| e.into_inner());
                guard.capacity() * std::mem::size_of::<(SlotHandle, u64)>()
            })
            .sum();
        std::mem::size_of::<Self>() + used_bytes + retiring_bytes + gens_bytes + rings_heap
    }

    /// Allocates a free slot using a lock-free bitmap search starting from `hint_shard`'s
    /// cursor, rotating the shard cursor past the allocated word so consecutive calls
    /// spread across words instead of hammering slot 0.
    ///
    /// Returns `None` if all non-reserved slots are currently allocated or pending reclamation.
    pub fn alloc(&self, hint_shard: usize) -> Option<SlotHandle> {
        let word_count = self.used.len();
        let usable_words =
            FIRST_FULL_RESERVED_WORD + word_count.saturating_sub(RESERVED_END_WORD);
        let shard = hint_shard % NUM_CURSOR_SHARDS;

        let mut word_idx = (self.cursors[shard].load(Ordering::Relaxed) as usize) % word_count;
        if (FIRST_FULL_RESERVED_WORD..RESERVED_END_WORD).contains(&word_idx) {
            word_idx = if RESERVED_END_WORD < word_count {
                RESERVED_END_WORD
            } else {
                0
            };
        }

        for _ in 0..usable_words {
            let word_atomic = &self.used[word_idx];
            let mut cur = word_atomic.load(Ordering::Relaxed);

            while cur != u64::MAX {
                let bit = cur.trailing_ones();
                let next = cur | (1u64 << bit);
                match word_atomic.compare_exchange_weak(
                    cur,
                    next,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        // Rotate the per-shard cursor cleanly past this word so
                        // subsequent allocations spread across bitmap words.
                        let next_cursor = next_usable_word(word_idx, word_count);
                        self.cursors[shard].store(next_cursor as u32, Ordering::Relaxed);

                        let index = ((word_idx * 64) + (bit as usize)) as u32;
                        debug_assert!(!self.is_reserved_for_capacity(index));

                        // AcqRel on `used` synchronizes with Release in `release_slot`
                        // and `release_immediate`, guaranteeing we observe the bumped
                        // generation and cleared `retiring` bit.
                        let generation = self.gens[index as usize].load(Ordering::Acquire);
                        return Some(SlotHandle {
                            index,
                            r#gen: generation,
                        });
                    }
                    Err(observed) => {
                        cur = observed;
                    }
                }
            }

            word_idx = next_usable_word(word_idx, word_count);
        }

        None
    }

    /// Schedules a live slot for reclamation once `completed_fence >= fence`.
    ///
    /// Returns `false` if the handle is out of bounds, in the reserved window,
    /// not currently allocated, has a stale generation, or has already been retired.
    pub fn retire(&self, h: SlotHandle, fence: u64) -> bool {
        let idx = h.index;
        if self.is_reserved_for_capacity(idx) {
            return false;
        }

        let word_idx = (idx / 64) as usize;
        let mask = 1u64 << (idx % 64);

        // Lock-free fast reject for free, stale, or already-retiring handles.
        if (self.used[word_idx].load(Ordering::Acquire) & mask) == 0 {
            return false;
        }
        if (self.retiring[word_idx].load(Ordering::Acquire) & mask) != 0 {
            return false;
        }
        if self.gens[idx as usize].load(Ordering::Acquire) != h.r#gen {
            return false;
        }

        let ring_idx = (idx as usize) % NUM_RETIRE_RINGS;
        let mut ring = self.retire_rings[ring_idx]
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // Re-verify under the ring lock (mutually exclusive with `release_slot`
        // and `release_immediate` for this slot) before claiming retirement.
        if (self.used[word_idx].load(Ordering::Acquire) & mask) == 0 {
            return false;
        }
        if self.gens[idx as usize].load(Ordering::Acquire) != h.r#gen {
            return false;
        }
        let prev_retiring = self.retiring[word_idx].fetch_or(mask, Ordering::AcqRel);
        if (prev_retiring & mask) != 0 {
            return false;
        }

        match ring.back() {
            None => ring.push_back((h, fence)),
            Some(&(_, back_fence)) if fence >= back_fence => ring.push_back((h, fence)),
            Some(_) => {
                // Rare out-of-order fence submission: keep the ring sorted by fence.
                let mut pos = ring.len();
                while pos > 0 && ring[pos - 1].1 > fence {
                    pos -= 1;
                }
                ring.insert(pos, (h, fence));
            }
        }

        true
    }

    /// Reclaims all retired slots whose fence is `<= completed_fence`.
    ///
    /// For each reclaimed slot, wraps its generation forward by 1 and then clears
    /// its `retiring` and `used` bits. Returns the number of slots reclaimed.
    pub fn reclaim(&self, completed_fence: u64) -> usize {
        self.reclaim_with(completed_fence, |_| {})
    }

    /// Reclaims all retired slots whose fence is `<= completed_fence`, invoking
    /// `on_reclaim(handle)` for each fence-completed handle strictly BEFORE its
    /// `used` bit is cleared back to the allocator.
    ///
    /// Because `on_reclaim` runs outside the retirement ring lock while the slot
    /// remains exclusively marked `used` + `retiring`, callers can safely write a
    /// null descriptor without racing against either the GPU fence or a concurrent
    /// `alloc()` reusing the slot.
    pub fn reclaim_with<F>(&self, completed_fence: u64, mut on_reclaim: F) -> usize
    where
        F: FnMut(SlotHandle),
    {
        let mut reclaimed = 0usize;
        let mut ready = Vec::new();

        for ring_mutex in &self.retire_rings {
            ready.clear();
            {
                let mut ring = ring_mutex.lock().unwrap_or_else(|e| e.into_inner());
                while let Some(&(h, fence)) = ring.front() {
                    if fence > completed_fence {
                        break;
                    }
                    ring.pop_front();
                    ready.push(h);
                }
            }

            if ready.is_empty() {
                continue;
            }

            for &h in &ready {
                on_reclaim(h);
            }

            let _ring = ring_mutex.lock().unwrap_or_else(|e| e.into_inner());
            for &h in &ready {
                if self.release_slot(h) {
                    reclaimed += 1;
                }
            }
        }

        reclaimed
    }

    /// Immediately releases a live, non-retiring slot that was never exposed to
    /// GPU work (for example, when view creation unwinds before publication).
    ///
    /// Bumps the slot's generation before clearing `used`, permanently invalidating
    /// `h`. Returns `false` if `h` is invalid, free, stale, or already retiring.
    pub fn release_immediate(&self, h: SlotHandle) -> bool {
        let idx = h.index;
        if self.is_reserved_for_capacity(idx) {
            return false;
        }

        let ring_idx = (idx as usize) % NUM_RETIRE_RINGS;
        let _ring = self.retire_rings[ring_idx]
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let word_idx = (idx / 64) as usize;
        let mask = 1u64 << (idx % 64);

        if (self.used[word_idx].load(Ordering::Acquire) & mask) == 0 {
            return false;
        }
        if (self.retiring[word_idx].load(Ordering::Acquire) & mask) != 0 {
            return false;
        }

        let next_gen = h.r#gen.wrapping_add(1);
        if self.gens[idx as usize]
            .compare_exchange(h.r#gen, next_gen, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }

        let _prev = self.used[word_idx].fetch_and(!mask, Ordering::Release);
        debug_assert_ne!(_prev & mask, 0, "slot bit cleared unexpectedly");
        true
    }

    /// Returns `true` if `h` refers to a currently allocated, non-reserved slot
    /// with a matching generation (including slots awaiting fence reclamation).
    pub fn is_live(&self, h: SlotHandle) -> bool {
        let idx = h.index;
        if self.is_reserved_for_capacity(idx) {
            return false;
        }

        let word_idx = (idx / 64) as usize;
        let mask = 1u64 << (idx % 64);

        if (self.used[word_idx].load(Ordering::Acquire) & mask) == 0 {
            return false;
        }
        if self.gens[idx as usize].load(Ordering::Acquire) != h.r#gen {
            return false;
        }
        (self.used[word_idx].load(Ordering::Acquire) & mask) != 0
    }

    /// Returns `true` if `h` is currently live and scheduled for fence-ordered reclamation.
    pub fn is_retiring(&self, h: SlotHandle) -> bool {
        let idx = h.index;
        if self.is_reserved_for_capacity(idx) {
            return false;
        }

        let word_idx = (idx / 64) as usize;
        let mask = 1u64 << (idx % 64);

        if (self.used[word_idx].load(Ordering::Acquire) & mask) == 0 {
            return false;
        }
        if (self.retiring[word_idx].load(Ordering::Acquire) & mask) == 0 {
            return false;
        }
        if self.gens[idx as usize].load(Ordering::Acquire) != h.r#gen {
            return false;
        }
        (self.retiring[word_idx].load(Ordering::Acquire) & mask) != 0
    }

    /// Internal release called while holding the slot's retirement ring lock.
    fn release_slot(&self, h: SlotHandle) -> bool {
        let idx = h.index;
        if self.is_reserved_for_capacity(idx) {
            return false;
        }

        let word_idx = (idx / 64) as usize;
        let mask = 1u64 << (idx % 64);

        if (self.used[word_idx].load(Ordering::Acquire) & mask) == 0 {
            return false;
        }
        if (self.retiring[word_idx].load(Ordering::Acquire) & mask) == 0 {
            return false;
        }

        // Bump generation strictly BEFORE clearing `retiring` and `used`, and CAS on
        // `h.r#gen` so duplicate/stale entries can never affect another live owner.
        let next_gen = h.r#gen.wrapping_add(1);
        if self.gens[idx as usize]
            .compare_exchange(h.r#gen, next_gen, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }

        let _prev_retiring = self.retiring[word_idx].fetch_and(!mask, Ordering::Release);
        debug_assert_ne!(_prev_retiring & mask, 0, "retiring bit cleared unexpectedly");

        // Release the bitmap bit last so subsequent `alloc()` sees `next_gen` and
        // a cleared `retiring` bit.
        let _prev_used = self.used[word_idx].fetch_and(!mask, Ordering::Release);
        debug_assert_ne!(_prev_used & mask, 0, "slot bit cleared unexpectedly");
        true
    }
}

/// Sets every bit in `[start, end)` to `1`.
fn set_bit_range(words: &mut [AtomicU64], start: usize, end: usize) {
    if start >= end {
        return;
    }

    let first_word = start / 64;
    let last_word = (end - 1) / 64;

    if first_word == last_word {
        let count = end - start;
        let mask = if count == 64 {
            u64::MAX
        } else {
            ((1u64 << count) - 1) << (start % 64)
        };
        *words[first_word].get_mut() |= mask;
        return;
    }

    let first_mask = u64::MAX << (start % 64);
    *words[first_word].get_mut() |= first_mask;

    for word in &mut words[(first_word + 1)..last_word] {
        *word.get_mut() = u64::MAX;
    }

    let last_bits = ((end - 1) % 64) + 1;
    let last_mask = if last_bits == 64 {
        u64::MAX
    } else {
        (1u64 << last_bits) - 1
    };
    *words[last_word].get_mut() |= last_mask;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    #[test]
    fn constants_match_descriptor_layout() {
        use super::super::layout::{
            HEAP_VIEW_SLOT, HeapLayout, NULL_SLOT, PORTABLE_VIEWS,
            TITLE_NULL_SLOT as LAYOUT_TITLE_NULL_SLOT, UNCAPPED_VIEWS,
        };

        assert_eq!(TITLE_NULL_SLOT, LAYOUT_TITLE_NULL_SLOT);
        assert_eq!(TITLE_NULL_SLOT, 606_782);
        assert_eq!(RESERVED_START, HEAP_VIEW_SLOT);
        assert_eq!(RESERVED_START, 606_783);
        assert_eq!(RESERVED_END, PORTABLE_VIEWS);
        assert_eq!(RESERVED_END, 1_000_000);
        assert_eq!(RESERVED_END - 1, NULL_SLOT);
        assert_eq!(CAPACITY_1M, PORTABLE_VIEWS as usize);
        assert_eq!(CAPACITY_2M, UNCAPPED_VIEWS as usize);

        for cap in [PORTABLE_VIEWS, PORTABLE_VIEWS + 1, UNCAPPED_VIEWS] {
            let layout = HeapLayout::for_capacity(cap).unwrap();
            let table = SlotTable::new(cap as usize);
            assert_eq!(layout.title_null(), TITLE_NULL_SLOT);
            assert_eq!(layout.reserved(), RESERVED_START..RESERVED_END);
            assert_eq!(table.allocated_count(), 0);
            for probe in [
                0,
                TITLE_NULL_SLOT - 1,
                TITLE_NULL_SLOT,
                RESERVED_START,
                NULL_SLOT,
                cap - 1,
                cap,
            ] {
                assert_eq!(
                    table.is_reserved_for_capacity(probe),
                    layout.is_reserved(probe),
                    "mismatch for capacity={cap}, slot={probe}"
                );
            }
        }
    }

    #[test]
    fn memory_budget_2m() {
        let table = SlotTable::new(CAPACITY_2M);
        let bytes = table.state_bytes();
        let nine_mib = 9 * 1024 * 1024;
        assert!(
            bytes <= nine_mib,
            "2M SlotTable state_bytes ({bytes}) exceeded 9 MiB ({nine_mib})"
        );
        // Sanity-check used (256 KiB) + retiring (256 KiB) + u32 gens (8 MiB) baseline.
        let min_expected = (CAPACITY_2M / 8) * 2 + (CAPACITY_2M * 4);
        assert!(
            bytes >= min_expected,
            "state_bytes ({bytes}) unexpectedly below bitmaps+gens baseline ({min_expected})"
        );
    }

    #[test]
    #[should_panic(expected = "must be at least")]
    fn rejects_capacity_below_1m() {
        let _ = SlotTable::new(999_999);
    }

    #[test]
    fn reserved_window_never_allocated_on_1m_and_2m() {
        use super::super::layout::HeapLayout;

        // 1M table: allocatable range is [0, TITLE_NULL_SLOT) = [0, 606_782).
        let layout_1m = HeapLayout::for_capacity(CAPACITY_1M as u32).unwrap();
        let table_1m = SlotTable::new(CAPACITY_1M);
        let mut seen_1m = vec![false; CAPACITY_1M];
        let mut count_1m = 0usize;
        while let Some(h) = table_1m.alloc(0) {
            assert!(
                !SlotTable::is_reserved(h.index),
                "1M allocated reserved slot {}",
                h.index
            );
            assert!(
                layout_1m.is_title(h.index),
                "1M allocated non-title slot {}",
                h.index
            );
            assert!(
                h.index < TITLE_NULL_SLOT,
                "1M allocated slot {} >= TITLE_NULL_SLOT",
                h.index
            );
            assert!(!seen_1m[h.index as usize], "1M duplicate slot {}", h.index);
            seen_1m[h.index as usize] = true;
            count_1m += 1;
        }
        assert_eq!(count_1m, layout_1m.title_slots() as usize);
        assert_eq!(count_1m, TITLE_NULL_SLOT as usize);
        assert_eq!(table_1m.allocated_count(), TITLE_NULL_SLOT as usize);
        assert!(!seen_1m[TITLE_NULL_SLOT as usize]);
        assert!(!seen_1m[RESERVED_START as usize]);
        assert!(!seen_1m[(RESERVED_END - 1) as usize]);
        assert!(table_1m.alloc(17).is_none());

        for reserved in [
            TITLE_NULL_SLOT,
            RESERVED_START,
            750_000,
            RESERVED_END - 1,
            RESERVED_END,
        ] {
            let bogus = SlotHandle::new(reserved, 0);
            assert!(!table_1m.is_live(bogus));
            assert!(!table_1m.retire(bogus, 1));
        }

        // 2M table: allocatable ranges are [0, 606_782) and [1_000_000, 2_097_151).
        let layout_2m = HeapLayout::for_capacity(CAPACITY_2M as u32).unwrap();
        let table_2m = SlotTable::new(CAPACITY_2M);
        let mut seen_2m = vec![false; CAPACITY_2M];
        let mut count_2m = 0usize;
        while let Some(h) = table_2m.alloc(count_2m & 63) {
            assert!(
                !table_2m.is_reserved_for_capacity(h.index),
                "2M allocated reserved slot {}",
                h.index
            );
            assert!(
                layout_2m.is_title(h.index),
                "2M allocated non-title slot {}",
                h.index
            );
            assert!(
                (h.index as usize) < CAPACITY_2M - 1,
                "2M allocated heap_null or out-of-range slot {}",
                h.index
            );
            assert!(!seen_2m[h.index as usize], "2M duplicate slot {}", h.index);
            seen_2m[h.index as usize] = true;
            count_2m += 1;
        }

        let expected_2m =
            (TITLE_NULL_SLOT as usize) + (CAPACITY_2M - 1 - RESERVED_END as usize);
        assert_eq!(count_2m, layout_2m.title_slots() as usize);
        assert_eq!(count_2m, expected_2m);
        assert_eq!(table_2m.allocated_count(), expected_2m);
        assert!(seen_2m[0]);
        assert!(seen_2m[(TITLE_NULL_SLOT - 1) as usize]);
        assert!(!seen_2m[TITLE_NULL_SLOT as usize]);
        assert!(!seen_2m[RESERVED_START as usize]);
        assert!(!seen_2m[(RESERVED_END - 1) as usize]);
        assert!(seen_2m[RESERVED_END as usize]);
        assert!(seen_2m[CAPACITY_2M - 2]);
        assert!(!seen_2m[CAPACITY_2M - 1]);
        assert!(table_2m.alloc(3).is_none());

        for reserved in [
            TITLE_NULL_SLOT,
            RESERVED_START,
            800_000,
            RESERVED_END - 1,
            (CAPACITY_2M - 1) as u32,
        ] {
            let bogus = SlotHandle::new(reserved, 0);
            assert!(!table_2m.is_live(bogus));
            assert!(!table_2m.retire(bogus, 1));
        }
    }

    #[test]
    fn duplicate_retire_rejected_for_same_live_handle() {
        let table = SlotTable::new(CAPACITY_1M);
        let h = table.alloc(0).expect("alloc handle");
        assert!(table.is_live(h));
        assert!(!table.is_retiring(h));

        // First retire succeeds; second retire of the exact same live handle MUST fail.
        assert!(table.retire(h, 10));
        assert!(table.is_live(h));
        assert!(table.is_retiring(h));
        assert!(!table.retire(h, 10));
        assert!(!table.retire(h, 20));
        assert!(!table.release_immediate(h));

        // Reclaim releases the slot exactly once at fence 10.
        assert_eq!(table.reclaim(9), 0);
        assert_eq!(table.reclaim(10), 1);
        assert_eq!(table.reclaim(20), 0);
        assert!(!table.is_live(h));
        assert!(!table.is_retiring(h));
        assert_eq!(table.allocated_count(), 0);
    }

    #[test]
    fn concurrent_duplicate_retire_accepts_only_one() {
        const THREADS: usize = 8;
        let table = Arc::new(SlotTable::new(CAPACITY_1M));
        let h = table.alloc(0).expect("alloc handle");
        let barrier = Arc::new(Barrier::new(THREADS));

        let mut joins = Vec::with_capacity(THREADS);
        for tid in 0..THREADS {
            let table = Arc::clone(&table);
            let barrier = Arc::clone(&barrier);
            joins.push(thread::spawn(move || {
                barrier.wait();
                table.retire(h, 100 + tid as u64)
            }));
        }

        let accepted = joins
            .into_iter()
            .map(|j| j.join().expect("thread panicked"))
            .filter(|&ok| ok)
            .count();
        assert_eq!(accepted, 1, "exactly one concurrent retire must succeed");
        assert_eq!(table.reclaim(200), 1);
        assert_eq!(table.allocated_count(), 0);
    }

    #[test]
    fn cursor_rotates_across_words() {
        let table = SlotTable::new(CAPACITY_1M);

        // Consecutive allocations on the same shard advance across distinct 64-slot words.
        let mut words = Vec::new();
        for _ in 0..8 {
            let h = table.alloc(0).expect("alloc");
            words.push(h.index / 64);
        }
        assert_eq!(words, vec![0, 1, 2, 3, 4, 5, 6, 7]);

        // Even under alloc -> retire -> reclaim churn on shard 0, cursor keeps rotating
        // instead of hammering slot 0.
        let table2 = SlotTable::new(CAPACITY_1M);
        let mut indices = Vec::new();
        for fence in 1u64..=6 {
            let h = table2.alloc(0).expect("alloc");
            indices.push(h.index);
            assert!(table2.retire(h, fence));
            assert_eq!(table2.reclaim(fence), 1);
        }
        assert_eq!(indices, vec![0, 64, 128, 192, 256, 320]);
    }

    #[test]
    fn concurrent_alloc_unique_16_threads() {
        const THREADS: usize = 16;
        const OPS_PER_THREAD: usize = 10_000;
        const LIVE_WINDOW: usize = 8;

        let table = Arc::new(SlotTable::new(CAPACITY_1M));
        let owners: Arc<Vec<AtomicU32>> = Arc::new(
            (0..CAPACITY_1M)
                .map(|_| AtomicU32::new(0))
                .collect(),
        );
        let fence_counter = Arc::new(AtomicU64::new(1));
        let reclaimed_total = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mut joins = Vec::with_capacity(THREADS);
        for tid in 0..THREADS {
            let table = Arc::clone(&table);
            let owners = Arc::clone(&owners);
            let fence_counter = Arc::clone(&fence_counter);
            let reclaimed_total = Arc::clone(&reclaimed_total);

            joins.push(thread::spawn(move || {
                let owner_id = (tid as u32) + 1;
                let mut live = VecDeque::with_capacity(LIVE_WINDOW);

                for i in 0..OPS_PER_THREAD {
                    let h = table.alloc(tid).expect("table should have free slots");
                    assert!(!table.is_reserved_for_capacity(h.index));
                    assert!(table.is_live(h));

                    let prev = owners[h.index as usize].swap(owner_id, Ordering::AcqRel);
                    assert_eq!(
                        prev, 0,
                        "duplicate live owner on slot {}: previous owner {}, new owner {}",
                        h.index, prev, owner_id
                    );
                    live.push_back(h);

                    if live.len() >= LIVE_WINDOW {
                        let old = live.pop_front().unwrap();
                        assert_eq!(
                            owners[old.index as usize].compare_exchange(
                                owner_id,
                                0,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            ),
                            Ok(owner_id),
                            "owner table corrupted for slot {} before retire",
                            old.index
                        );
                        let fence = fence_counter.fetch_add(1, Ordering::AcqRel);
                        assert!(table.retire(old, fence), "retire rejected live handle {old:?}");
                    }

                    if (i & 31) == 31 {
                        let completed = fence_counter.load(Ordering::Acquire);
                        let n = table.reclaim(completed);
                        reclaimed_total.fetch_add(n, Ordering::Relaxed);
                    }
                }

                while let Some(old) = live.pop_front() {
                    assert_eq!(
                        owners[old.index as usize].compare_exchange(
                            owner_id,
                            0,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        ),
                        Ok(owner_id),
                        "owner table corrupted for slot {} during final drain",
                        old.index
                    );
                    let fence = fence_counter.fetch_add(1, Ordering::AcqRel);
                    assert!(table.retire(old, fence));
                }
            }));
        }

        for j in joins {
            j.join().expect("worker thread panicked");
        }

        let final_reclaimed = table.reclaim(u64::MAX);
        let total = reclaimed_total.load(Ordering::SeqCst) + final_reclaimed;
        assert_eq!(total, THREADS * OPS_PER_THREAD);
        assert_eq!(table.allocated_count(), 0);
        assert!(owners.iter().all(|o| o.load(Ordering::Acquire) == 0));
    }

    #[test]
    fn stale_u32_gen_handle_rejected() {
        let table = SlotTable::new(CAPACITY_1M);
        // Seed a high >u16::MAX 32-bit generation to prove full u32 tracking.
        let high_gen: u32 = 0x1234_5678;
        table.gens[0].store(high_gen, Ordering::Release);

        let h1 = table.alloc(0).expect("alloc h1");
        assert_eq!(h1.index, 0);
        assert_eq!(h1.generation(), high_gen);
        assert!(table.is_live(h1));

        // Handle with matching lower 16 bits but different upper 16 bits must be rejected.
        let truncated_alias = SlotHandle::new(h1.index, high_gen & 0xFFFF);
        assert!(!table.is_live(truncated_alias));
        assert!(!table.retire(truncated_alias, 1));

        assert!(table.retire(h1, 1));
        assert_eq!(table.reclaim(1), 1);

        // Stale handle on now-free slot is rejected.
        assert!(!table.is_live(h1));
        assert!(!table.retire(h1, 2));

        // Reset cursor to word 0 to re-allocate the exact same slot at bumped u32 generation.
        table.cursors[0].store(0, Ordering::Relaxed);
        let h2 = table.alloc(0).expect("alloc h2");
        assert_eq!(h2.index, h1.index);
        assert_eq!(h2.r#gen, high_gen.wrapping_add(1));
        assert!(table.is_live(h2));

        // Stale handle is still rejected even though slot 0 is live under h2.
        assert!(!table.is_live(h1));
        assert!(!table.retire(h1, 3));
        assert!(table.is_live(h2));

        // Current handle retires and reclaims cleanly.
        assert!(table.retire(h2, 3));
        assert_eq!(table.reclaim(3), 1);
        assert!(!table.is_live(h2));
    }

    #[test]
    fn reclaim_respects_fence_boundary() {
        let table = SlotTable::new(CAPACITY_1M);
        let h1 = table.alloc(0).unwrap();
        let h2 = table.alloc(0).unwrap();
        let h3 = table.alloc(0).unwrap();
        let h4 = table.alloc(0).unwrap();

        assert!(table.retire(h1, 10));
        assert!(table.retire(h2, 20));
        assert!(table.retire(h3, 30));
        // Out-of-order fence submission should still reclaim at its own fence boundary.
        assert!(table.retire(h4, 15));

        assert_eq!(table.reclaim(9), 0);
        assert!(table.is_live(h1));
        assert!(table.is_live(h2));
        assert!(table.is_live(h3));
        assert!(table.is_live(h4));

        assert_eq!(table.reclaim(10), 1);
        assert!(!table.is_live(h1));
        assert!(table.is_live(h4));
        assert!(table.is_live(h2));
        assert!(table.is_live(h3));

        assert_eq!(table.reclaim(15), 1);
        assert!(!table.is_live(h4));
        assert!(table.is_live(h2));
        assert!(table.is_live(h3));

        assert_eq!(table.reclaim(19), 0);
        assert!(table.is_live(h2));
        assert!(table.is_live(h3));

        assert_eq!(table.reclaim(20), 1);
        assert!(!table.is_live(h2));
        assert!(table.is_live(h3));

        assert_eq!(table.reclaim(30), 1);
        assert!(!table.is_live(h3));
        assert_eq!(table.reclaim(100), 0);
    }

    #[test]
    fn u32_gen_wraps_safely() {
        let table = SlotTable::new(CAPACITY_1M);
        // Drive slot 0 across u32::MAX - 1 -> u32::MAX -> 0 -> 1.
        table.gens[0].store(u32::MAX - 1, Ordering::Release);

        let mut handle_at_max = None;
        for (step, expected_gen) in [u32::MAX - 1, u32::MAX].into_iter().enumerate() {
            table.cursors[0].store(0, Ordering::Relaxed);
            let h = table.alloc(0).expect("alloc slot 0");
            assert_eq!(h.index, 0);
            assert_eq!(h.r#gen, expected_gen);
            assert!(table.is_live(h));
            if h.r#gen == u32::MAX {
                handle_at_max = Some(h);
            }
            let fence = (step as u64) + 1;
            assert!(table.retire(h, fence));
            assert_eq!(table.reclaim(fence), 1);
            assert!(!table.is_live(h));
        }

        let h_max = handle_at_max.expect("reached u32::MAX generation");
        table.cursors[0].store(0, Ordering::Relaxed);
        let h_wrapped = table.alloc(0).expect("alloc after u32 wrap");
        assert_eq!(h_wrapped.index, 0);
        assert_eq!(h_wrapped.r#gen, 0);
        assert!(table.is_live(h_wrapped));

        // Handle from u32::MAX must be rejected after wrap to 0.
        assert!(!table.is_live(h_max));
        assert!(!table.retire(h_max, 100));

        // Wrapped handle at gen 0 retires and reclaims cleanly to gen 1.
        assert!(table.retire(h_wrapped, 101));
        assert_eq!(table.reclaim(101), 1);
        table.cursors[0].store(0, Ordering::Relaxed);
        let h_after = table.alloc(0).expect("alloc after wrapped reclaim");
        assert_eq!(h_after.index, 0);
        assert_eq!(h_after.r#gen, 1);
    }
}
