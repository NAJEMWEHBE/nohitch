//! 64-shard descriptor view cache replacing the global `VIEWS` lock.
//!
//! Each shard is cache-line padded (`CachePadded<RwLock<Shard<K, V>>>`) and owns
//! both a forward `K -> ViewEntry<V>` map and a reverse `slot -> K` map, paired
//! with a lock-free `slot -> shard` hint table so `get_by_slot` never blocks on
//! unrelated shards.
//!
//! Descriptor nulling is strictly fence-ordered: `evict()` removes only CPU-side
//! cache entries and returns the `SlotHandle` for retirement; null descriptors
//! are written only after GPU fence completion via `reclaim_with_writer` or
//! `reclaim_retired`, before the slot returns to the free bitmap.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, RwLock};

use super::slot_table::{CachePadded, SlotHandle, SlotTable};

/// Number of independent view shards.
pub const NUM_VIEW_SHARDS: usize = 64;

/// Sentinel indicating a slot has no mapped view.
const UNMAPPED_SHARD: u8 = u8::MAX;

/// Backend sink that writes descriptor payloads or null descriptors into GPU-visible memory.
pub trait DescriptorWriter: Send + Sync {
    fn write_view(&self, slot: u32, payload: u64);
    fn write_null(&self, slot: u32);
}

/// Entry stored per cached view key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewEntry<V> {
    pub handle: SlotHandle,
    pub value: V,
}

struct Shard<K, V> {
    by_key: HashMap<K, ViewEntry<V>>,
    by_slot: HashMap<u32, K>,
}

impl<K, V> Shard<K, V> {
    fn new() -> Self {
        Self {
            by_key: HashMap::new(),
            by_slot: HashMap::new(),
        }
    }
}

/// RAII guard that releases a freshly allocated, unpublished slot if `make()`
/// or view installation unwinds before the entry is committed to the shard.
struct SlotGuard<'a> {
    slots: &'a SlotTable,
    handle: Option<SlotHandle>,
}

impl<'a> SlotGuard<'a> {
    #[inline]
    fn new(slots: &'a SlotTable, handle: SlotHandle) -> Self {
        Self {
            slots,
            handle: Some(handle),
        }
    }

    #[inline]
    fn disarm(mut self) {
        self.handle = None;
    }
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = self.slots.release_immediate(handle);
        }
    }
}

/// Deterministic 64-bit FNV-1a hasher for shard routing.
struct Fnv1aHasher {
    state: u64,
}

impl Fnv1aHasher {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    #[inline]
    const fn new() -> Self {
        Self {
            state: Self::OFFSET_BASIS,
        }
    }
}

impl Hasher for Fnv1aHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.state
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.state;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(Self::PRIME);
        }
        self.state = h;
    }
}

/// Maps any hashable key deterministically to a shard index in `0..64`.
#[inline]
pub fn shard_for_key<K: Hash>(key: &K) -> usize {
    let mut hasher = Fnv1aHasher::new();
    key.hash(&mut hasher);
    let h = hasher.finish();
    ((h ^ (h >> 32)) as usize) & (NUM_VIEW_SHARDS - 1)
}

/// 64-shard descriptor view cache with forward (`K -> ViewEntry<V>`) and
/// reverse (`slot -> K`) lookup maps per shard.
pub struct ShardedViews<K, V> {
    slots: Arc<SlotTable>,
    writer: Arc<dyn DescriptorWriter>,
    shards: [CachePadded<RwLock<Shard<K, V>>>; NUM_VIEW_SHARDS],
    slot_shard: Box<[AtomicU8]>,
}

impl<K, V> ShardedViews<K, V> {
    /// Creates an empty `ShardedViews` backed by `slots` and `writer`.
    pub fn new(slots: Arc<SlotTable>, writer: Arc<dyn DescriptorWriter>) -> Self {
        let capacity = slots.capacity() as usize;
        let slot_shard: Box<[AtomicU8]> = (0..capacity)
            .map(|_| AtomicU8::new(UNMAPPED_SHARD))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let shards = std::array::from_fn(|_| CachePadded::new(RwLock::new(Shard::new())));

        Self {
            slots,
            writer,
            shards,
            slot_shard,
        }
    }

    /// Returns a reference to the backing `SlotTable`.
    #[inline]
    pub fn slots(&self) -> &Arc<SlotTable> {
        &self.slots
    }

    /// Reclaims all retired slots whose fence is `<= completed_fence`, writing a
    /// null descriptor via `writer` strictly AFTER fence completion and BEFORE
    /// each slot is freed back to the allocator bitmap.
    ///
    /// Returns the number of reclaimed slots.
    pub fn reclaim_with_writer<W: DescriptorWriter + ?Sized>(
        &self,
        completed_fence: u64,
        writer: &W,
    ) -> usize {
        self.slots
            .reclaim_with(completed_fence, |handle| writer.write_null(handle.index))
    }

    /// Reclaims all retired slots whose fence is `<= completed_fence`, writing a
    /// null descriptor via this cache's configured `writer` strictly AFTER fence
    /// completion and BEFORE each slot is freed back to the allocator bitmap.
    ///
    /// Returns the reclaimed slot indices.
    pub fn reclaim_retired(&self, completed_fence: u64) -> Vec<u32> {
        let mut reclaimed = Vec::new();
        self.slots.reclaim_with(completed_fence, |handle| {
            self.writer.write_null(handle.index);
            reclaimed.push(handle.index);
        });
        reclaimed
    }

    /// Returns the total number of live views currently cached across all 64 shards.
    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| {
                let guard = shard.read().unwrap_or_else(|e| e.into_inner());
                guard.by_key.len()
            })
            .sum()
    }

    /// Returns `true` if no views are cached in any shard.
    pub fn is_empty(&self) -> bool {
        self.shards.iter().all(|shard| {
            let guard = shard.read().unwrap_or_else(|e| e.into_inner());
            guard.by_key.is_empty()
        })
    }
}

impl<K: Eq + Hash, V> ShardedViews<K, V> {
    /// Evicts `key` from its shard, removes its reverse slot mapping after
    /// verifying ownership, and returns the evicted `SlotHandle` for fence-ordered
    /// retirement by the caller.
    ///
    /// Does **not** write a null descriptor into the shader-visible heap: nulling
    /// must happen only after the GPU fence completes via [`Self::reclaim_with_writer`]
    /// or [`Self::reclaim_retired`].
    pub fn evict(&self, key: &K) -> Option<SlotHandle> {
        let shard_idx = shard_for_key(key);
        let mut guard = self.shards[shard_idx]
            .write()
            .unwrap_or_else(|e| e.into_inner());

        let entry = guard.by_key.remove(key)?;
        let slot = entry.handle.index;

        // Verify reverse-map ownership before removing so a mismatched or
        // reassigned slot mapping is never clobbered.
        let owns_slot = guard.by_slot.get(&slot).is_some_and(|k| k == key);
        if owns_slot {
            guard.by_slot.remove(&slot);
            if let Some(slot_atom) = self.slot_shard.get(slot as usize) {
                let _ = slot_atom.compare_exchange(
                    shard_idx as u8,
                    UNMAPPED_SHARD,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }

        Some(entry.handle)
    }
}

impl<K: Eq + Hash + Clone, V: Clone> ShardedViews<K, V> {
    /// Looks up a cached view by key under the shard's read lock.
    pub fn get(&self, key: &K) -> Option<ViewEntry<V>> {
        let shard_idx = shard_for_key(key);
        let guard = self.shards[shard_idx]
            .read()
            .unwrap_or_else(|e| e.into_inner());
        guard.by_key.get(key).cloned()
    }

    /// Returns the existing view for `key`, or allocates a slot, runs `make` at most
    /// once under the shard's write lock (double-checked), writes the descriptor,
    /// and caches both forward and reverse mappings.
    ///
    /// If `make` or descriptor installation panics, the newly allocated slot is
    /// immediately released back to `SlotTable` without leaking.
    ///
    /// Returns `None` only if the backing `SlotTable` has no free slots.
    pub fn get_or_insert<F>(&self, key: K, make: F) -> Option<ViewEntry<V>>
    where
        F: FnOnce() -> (V, u64),
    {
        let shard_idx = shard_for_key(&key);

        // Fast path: shared read lock on the single target shard.
        {
            let guard = self.shards[shard_idx]
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.by_key.get(&key) {
                return Some(entry.clone());
            }
        }

        // Slow path: exclusive write lock on the target shard with double-check.
        let mut guard = self.shards[shard_idx]
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.by_key.get(&key) {
            return Some(entry.clone());
        }

        let handle = self.slots.alloc(shard_idx)?;
        let slot_guard = SlotGuard::new(&self.slots, handle);

        let (value, payload) = make();
        self.writer.write_view(handle.index, payload);

        let entry = ViewEntry { handle, value };
        self.slot_shard[handle.index as usize].store(shard_idx as u8, Ordering::Release);
        guard.by_slot.insert(handle.index, key.clone());
        guard.by_key.insert(key, entry.clone());
        slot_guard.disarm();
        Some(entry)
    }

    /// Reverse-looks up the `(K, ViewEntry<V>)` currently occupying `slot`.
    ///
    /// Uses the lock-free `slot -> shard` hint table so looking up a slot never
    /// blocks on unrelated locked shards.
    pub fn get_by_slot(&self, slot: u32) -> Option<(K, ViewEntry<V>)> {
        let idx = slot as usize;
        if idx >= self.slot_shard.len() {
            return None;
        }

        let mut last_hint = UNMAPPED_SHARD;
        for _ in 0..4 {
            let hint = self.slot_shard[idx].load(Ordering::Acquire);
            if hint == UNMAPPED_SHARD {
                return None;
            }
            if hint == last_hint {
                break;
            }
            last_hint = hint;

            let shard_idx = hint as usize;
            if shard_idx < NUM_VIEW_SHARDS {
                let guard = self.shards[shard_idx]
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                let shard = &*guard;
                if let Some(key) = shard.by_slot.get(&slot)
                    && let Some(entry) = shard.by_key.get(key)
                {
                    return Some((key.clone(), entry.clone()));
                }
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::slot_table::CAPACITY_1M;
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize};
    use std::sync::{Barrier, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    struct RecordingWriter {
        writes: AtomicUsize,
        nulls: AtomicUsize,
        last_write_slot: AtomicU32,
        last_write_payload: AtomicU64,
        last_null_slot: AtomicU32,
    }

    impl RecordingWriter {
        fn new() -> Self {
            Self {
                writes: AtomicUsize::new(0),
                nulls: AtomicUsize::new(0),
                last_write_slot: AtomicU32::new(u32::MAX),
                last_write_payload: AtomicU64::new(0),
                last_null_slot: AtomicU32::new(u32::MAX),
            }
        }
    }

    impl DescriptorWriter for RecordingWriter {
        fn write_view(&self, slot: u32, payload: u64) {
            self.last_write_slot.store(slot, Ordering::Release);
            self.last_write_payload.store(payload, Ordering::Release);
            self.writes.fetch_add(1, Ordering::AcqRel);
        }

        fn write_null(&self, slot: u32) {
            self.last_null_slot.store(slot, Ordering::Release);
            self.nulls.fetch_add(1, Ordering::AcqRel);
        }
    }

    #[test]
    fn unrelated_shard_not_blocked_while_other_shard_locked() {
        let slots = Arc::new(SlotTable::new(CAPACITY_1M));
        let writer = Arc::new(RecordingWriter::new());
        let views: Arc<ShardedViews<u64, u64>> = Arc::new(ShardedViews::new(slots, writer));

        let key_a = 1u64;
        let shard_a = shard_for_key(&key_a);
        let key_b = (2u64..10_000)
            .find(|k| shard_for_key(k) != shard_a)
            .expect("must find a key in a different shard");
        assert_ne!(shard_for_key(&key_b), shard_a);

        let (locked_tx, locked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let holder_views = Arc::clone(&views);
        let holder = thread::spawn(move || {
            let _guard = holder_views.shards[shard_a].write().unwrap();
            locked_tx.send(()).unwrap();
            // Hold shard A's write lock until the main thread finishes shard B work.
            release_rx.recv().unwrap();
        });

        locked_rx.recv().unwrap();
        // Confirm shard A is genuinely write-locked right now.
        assert!(views.shards[shard_a].try_write().is_err());

        let start = Instant::now();
        let inserted = views
            .get_or_insert(key_b, || (777u64, 0xCAFE_BABE))
            .expect("shard B insert must succeed");
        assert_eq!(views.get(&key_b), Some(inserted.clone()));
        assert_eq!(
            views.get_by_slot(inserted.handle.index),
            Some((key_b, inserted.clone()))
        );
        let evicted = views.evict(&key_b).expect("shard B evict must succeed");
        assert_eq!(evicted, inserted.handle);
        let elapsed = start.elapsed();

        // Release shard A lock and join holder thread.
        release_tx.send(()).unwrap();
        holder.join().expect("holder thread panicked");

        assert!(
            elapsed < Duration::from_millis(50),
            "shard B operations took {:?}, expected < 50ms while shard A was locked",
            elapsed
        );
    }

    #[test]
    fn get_or_insert_runs_make_once_under_8_thread_race() {
        const THREADS: usize = 8;

        let slots = Arc::new(SlotTable::new(CAPACITY_1M));
        let writer = Arc::new(RecordingWriter::new());
        let views: Arc<ShardedViews<u64, u64>> = Arc::new(ShardedViews::new(
            slots,
            Arc::clone(&writer) as Arc<dyn DescriptorWriter>,
        ));

        let barrier = Arc::new(Barrier::new(THREADS));
        let make_calls = Arc::new(AtomicUsize::new(0));
        let shared_key = 42u64;

        let mut joins = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let views = Arc::clone(&views);
            let barrier = Arc::clone(&barrier);
            let make_calls = Arc::clone(&make_calls);

            joins.push(thread::spawn(move || {
                barrier.wait();
                views
                    .get_or_insert(shared_key, || {
                        make_calls.fetch_add(1, Ordering::SeqCst);
                        (1234u64, 0xDEAD_BEEF_0000_0042)
                    })
                    .expect("insert must succeed")
            }));
        }

        let results: Vec<ViewEntry<u64>> = joins
            .into_iter()
            .map(|j| j.join().expect("worker panicked"))
            .collect();

        assert_eq!(make_calls.load(Ordering::SeqCst), 1);
        assert_eq!(writer.writes.load(Ordering::Acquire), 1);

        let first = &results[0];
        assert_eq!(first.value, 1234);
        for entry in &results[1..] {
            assert_eq!(entry, first);
        }

        assert_eq!(
            views.get_by_slot(first.handle.index),
            Some((shared_key, first.clone()))
        );
        assert_eq!(views.len(), 1);
    }

    #[test]
    fn evict_defers_null_until_fence_reclaim_and_reinsert_updates_reverse_map() {
        let slots = Arc::new(SlotTable::new(CAPACITY_1M));
        let writer = Arc::new(RecordingWriter::new());
        let views: ShardedViews<&'static str, u32> = ShardedViews::new(
            Arc::clone(&slots),
            Arc::clone(&writer) as Arc<dyn DescriptorWriter>,
        );

        let key = "albedo_tex";
        let entry1 = views
            .get_or_insert(key, || (100u32, 0x1111))
            .expect("initial insert");
        assert_eq!(
            views.get_by_slot(entry1.handle.index),
            Some((key, entry1.clone()))
        );
        assert_eq!(writer.writes.load(Ordering::Acquire), 1);
        assert_eq!(writer.nulls.load(Ordering::Acquire), 0);

        // Evict key: clears CPU forward + reverse maps, but MUST NOT write null
        // before GPU fence completion.
        let evicted = views.evict(&key).expect("evict existing key");
        assert_eq!(evicted, entry1.handle);
        assert_eq!(
            writer.nulls.load(Ordering::Acquire),
            0,
            "evict() must not write_null before GPU fence completes"
        );
        assert!(views.get(&key).is_none());
        assert!(views.get_by_slot(entry1.handle.index).is_none());
        assert!(views.evict(&key).is_none());

        // Reinsert before old slot is reclaimed -> gets a fresh slot, old reverse mapping stays gone.
        let entry2 = views
            .get_or_insert(key, || (200u32, 0x2222))
            .expect("reinsert");
        assert_ne!(entry2.handle.index, entry1.handle.index);
        assert!(views.get_by_slot(entry1.handle.index).is_none());
        assert_eq!(
            views.get_by_slot(entry2.handle.index),
            Some((key, entry2.clone()))
        );
        assert_eq!(writer.writes.load(Ordering::Acquire), 2);
        assert_eq!(
            writer.last_write_slot.load(Ordering::Acquire),
            entry2.handle.index
        );
        assert_eq!(writer.last_write_payload.load(Ordering::Acquire), 0x2222);

        // Retire at fence 5: fence 4 must NOT null or reclaim; fence 5 nulls via writer and reclaims.
        assert!(slots.retire(evicted, 5));
        assert_eq!(views.reclaim_with_writer(4, writer.as_ref()), 0);
        assert_eq!(writer.nulls.load(Ordering::Acquire), 0);
        assert!(slots.is_live(evicted));

        assert_eq!(views.reclaim_with_writer(5, writer.as_ref()), 1);
        assert_eq!(writer.nulls.load(Ordering::Acquire), 1);
        assert_eq!(
            writer.last_null_slot.load(Ordering::Acquire),
            entry1.handle.index
        );
        assert!(!slots.is_live(evicted));

        // Also test `reclaim_retired` returning reclaimed slot indices after fence completion.
        let key2 = "normal_tex";
        let entry3 = views
            .get_or_insert(key2, || (300u32, 0x3333))
            .expect("insert second key");
        assert_eq!(
            views.get_by_slot(entry3.handle.index),
            Some((key2, entry3.clone()))
        );
        assert_eq!(
            views.get_by_slot(entry2.handle.index),
            Some((key, entry2))
        );
        assert_eq!(views.len(), 2);

        let evicted3 = views.evict(&key2).expect("evict second key");
        assert_eq!(writer.nulls.load(Ordering::Acquire), 1);
        assert!(slots.retire(evicted3, 10));
        assert!(views.reclaim_retired(9).is_empty());
        assert_eq!(writer.nulls.load(Ordering::Acquire), 1);

        let reclaimed_slots = views.reclaim_retired(10);
        assert_eq!(reclaimed_slots, vec![entry3.handle.index]);
        assert_eq!(writer.nulls.load(Ordering::Acquire), 2);
        assert_eq!(
            writer.last_null_slot.load(Ordering::Acquire),
            entry3.handle.index
        );
        assert!(!slots.is_live(evicted3));
    }

    #[test]
    fn reclaim_nulls_descriptor_before_slot_becomes_allocatable() {
        struct OrderCheckingWriter {
            slots: Arc<SlotTable>,
            expected_handle: SlotHandle,
            saw_still_live_during_null: AtomicBool,
        }

        impl DescriptorWriter for OrderCheckingWriter {
            fn write_view(&self, _slot: u32, _payload: u64) {}
            fn write_null(&self, slot: u32) {
                assert_eq!(slot, self.expected_handle.index);
                // Slot must STILL be live/allocated while write_null runs so no
                // concurrent alloc() can race with nulling.
                assert!(self.slots.is_live(self.expected_handle));
                self.saw_still_live_during_null
                    .store(true, Ordering::Release);
            }
        }

        let slots = Arc::new(SlotTable::new(CAPACITY_1M));
        let base_writer = Arc::new(RecordingWriter::new());
        let views: ShardedViews<u64, u64> =
            ShardedViews::new(Arc::clone(&slots), base_writer as Arc<dyn DescriptorWriter>);

        let entry = views.get_or_insert(7, || (70, 0x7777)).unwrap();
        let evicted = views.evict(&7).unwrap();
        assert!(slots.retire(evicted, 42));

        let checker = OrderCheckingWriter {
            slots: Arc::clone(&slots),
            expected_handle: evicted,
            saw_still_live_during_null: AtomicBool::new(false),
        };
        assert_eq!(views.reclaim_with_writer(42, &checker), 1);
        assert!(checker.saw_still_live_during_null.load(Ordering::Acquire));
        assert!(!slots.is_live(entry.handle));
        assert_eq!(slots.allocated_count(), 0);
    }

    #[test]
    fn make_panic_does_not_leak_slot() {
        let slots = Arc::new(SlotTable::new(CAPACITY_1M));
        let writer = Arc::new(RecordingWriter::new());
        let views: ShardedViews<u64, u64> = ShardedViews::new(
            Arc::clone(&slots),
            Arc::clone(&writer) as Arc<dyn DescriptorWriter>,
        );

        assert_eq!(slots.allocated_count(), 0);
        let result = catch_unwind(AssertUnwindSafe(|| {
            views.get_or_insert(99, || -> (u64, u64) {
                panic!("simulated make() failure");
            })
        }));
        assert!(result.is_err(), "panic should propagate to caller");

        // SlotGuard must have released the allocated slot immediately on unwind.
        assert_eq!(slots.allocated_count(), 0, "slot leaked after make() panic");
        assert_eq!(writer.writes.load(Ordering::Acquire), 0);
        assert!(views.is_empty());
        assert!(views.get(&99).is_none());

        // Subsequent insert on the same key recovers cleanly and allocates a single slot.
        let recovered = views
            .get_or_insert(99, || (555, 0xABCD))
            .expect("retry after panic must succeed");
        assert_eq!(recovered.value, 555);
        assert_eq!(slots.allocated_count(), 1);
        assert_eq!(views.len(), 1);
    }

    #[test]
    fn evict_verifies_reverse_map_ownership_before_clearing() {
        let slots = Arc::new(SlotTable::new(CAPACITY_1M));
        let writer = Arc::new(RecordingWriter::new());
        let views: ShardedViews<u64, u64> =
            ShardedViews::new(Arc::clone(&slots), writer as Arc<dyn DescriptorWriter>);

        // Find two distinct keys that map to the same shard.
        let key1 = 10u64;
        let target_shard = shard_for_key(&key1);
        let key2 = (11u64..100_000)
            .find(|k| shard_for_key(k) == target_shard)
            .expect("must find sibling key in same shard");

        let e1 = views.get_or_insert(key1, || (1, 0x10)).unwrap();
        let e2 = views.get_or_insert(key2, || (2, 0x20)).unwrap();

        // Simulate a corrupted/reassigned reverse entry where `e1`'s slot now points to `key2`.
        {
            let mut guard = views.shards[target_shard].write().unwrap();
            guard.by_slot.insert(e1.handle.index, key2);
        }

        // Evicting `key1` must NOT delete `by_slot[e1.slot]` or clear `slot_shard[e1.slot]`
        // because ownership verification sees `key2 != key1`.
        let evicted = views.evict(&key1).expect("evict key1");
        assert_eq!(evicted, e1.handle);
        assert!(views.get(&key1).is_none());
        {
            let guard = views.shards[target_shard].read().unwrap();
            assert_eq!(guard.by_slot.get(&e1.handle.index), Some(&key2));
            assert_eq!(guard.by_slot.get(&e2.handle.index), Some(&key2));
        }
        assert_eq!(
            views.slot_shard[e1.handle.index as usize].load(Ordering::Acquire),
            target_shard as u8
        );
    }
}
