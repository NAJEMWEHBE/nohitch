//! Lock-free read mirror for `HostHeap::made` (`LARP_LOCKFREE_VIEWS=1`).
//!
//! Writers still serialize under the single `keys` mutex and must mutate slots
//! solely through [`KeysGuard::set`]. On every write, the atomic mirror is
//! cleared to `0` immediately (so concurrent lock-free readers fall back to
//! the lock while the descriptor, shift, and kept resource are updated) and
//! published with `Release` ordering only when [`KeysGuard`] drops—after all
//! host descriptor updates and before the mutex unlocks.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};

use super::lockrank;

/// The key in `made` of a slot that shows a view made from its record while
/// that record names another texture now (`HostHeap::make_from`): a key no
/// record has (generation 0, which no record carries), and not 0, which is a
/// slot that shows nothing.
pub(super) const REMADE_AWAY: u64 = u32::MAX as u64;

/// Per-slot record keys with an optional lock-free atomic mirror.
pub(super) struct SlotKeys {
    keys: Mutex<Vec<u64>>,
    fast: Option<Box<[AtomicU64]>>,
}

/// Exclusive writer guard over [`SlotKeys`].
///
/// Field drop order matters: `Drop::drop` publishes the touched slot while
/// `keys` is still locked, then `keys` unlocks, then `_rank` pops `MADE`.
pub(super) struct KeysGuard<'a> {
    keys: MutexGuard<'a, Vec<u64>>,
    fast: Option<&'a [AtomicU64]>,
    touched: Option<u32>,
    _rank: lockrank::RankGuard,
}

impl SlotKeys {
    pub(super) fn new(count: usize, lockfree: bool) -> Self {
        let fast = lockfree.then(|| {
            (0..count)
                .map(|_| AtomicU64::new(0))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        Self {
            keys: Mutex::new(vec![0; count]),
            fast,
        }
    }

    #[inline]
    pub(super) fn lockfree(&self) -> bool {
        self.fast.is_some()
    }

    #[inline]
    pub(super) fn lock(&self) -> KeysGuard<'_> {
        let rank = lockrank::enter(lockrank::MADE, "HostHeap::made");
        let keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        KeysGuard {
            keys,
            fast: self.fast.as_deref(),
            touched: None,
            _rank: rank,
        }
    }

    #[inline]
    pub(super) fn try_lock(&self) -> Option<KeysGuard<'_>> {
        let rank = lockrank::enter(lockrank::MADE, "HostHeap::made");
        let keys = match self.keys.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        Some(KeysGuard {
            keys,
            fast: self.fast.as_deref(),
            touched: None,
            _rank: rank,
        })
    }

    /// Lock-free check: whether slot `i` was last fully made from `key`
    /// (never true for `0` or [`REMADE_AWAY`]).
    #[inline]
    pub(super) fn hit(&self, i: u32, key: u64) -> bool {
        key != 0
            && key != REMADE_AWAY
            && self
                .fast
                .as_deref()
                .and_then(|f| f.get(i as usize))
                .is_some_and(|slot| slot.load(Ordering::Acquire) == key)
    }
}

impl KeysGuard<'_> {
    #[inline]
    pub(super) fn get(&self, i: u32) -> u64 {
        self.keys[i as usize]
    }

    #[inline]
    pub(super) fn get_checked(&self, i: u32) -> Option<u64> {
        self.keys.get(i as usize).copied()
    }

    /// Every write of a slot's key: clears the fast mirror to 0 immediately
    /// (no hit while the slot changes) and publishes the final key when this
    /// guard drops.
    #[inline]
    pub(super) fn set(&mut self, i: u32, v: u64) {
        debug_assert!(self.touched.is_none_or(|t| t == i));
        self.keys[i as usize] = v;
        if let Some(f) = self.fast {
            f[i as usize].store(0, Ordering::Release);
        }
        self.touched = Some(i);
    }
}

impl Drop for KeysGuard<'_> {
    fn drop(&mut self) {
        // Runs before the MutexGuard field drops: after the descriptor,
        // shift and kept writes of this making, before the unlock.
        if let (Some(f), Some(i)) = (self.fast, self.touched) {
            let v = self.keys[i as usize];
            f[i as usize].store(if v == REMADE_AWAY { 0 } else { v }, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    /// Deterministic xorshift64* PRNG (std-only).
    struct Rng(u64);
    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed.max(1))
        }
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    /// T1: `set(i, k)` must stay invisible to `hit` until `KeysGuard` drops;
    /// `0` and `REMADE_AWAY` never hit.
    #[test]
    fn slot_keys_publish_only_on_guard_drop() {
        let sk = SlotKeys::new(16, true);
        assert!(sk.lockfree(), "lockfree=true must allocate fast mirror");
        assert!(!sk.hit(3, 0), "hit(i, 0) must always be false");
        assert!(!sk.hit(3, REMADE_AWAY), "hit(i, REMADE_AWAY) must always be false");

        let k1 = (1u64 << 32) | 5;
        let k2 = (2u64 << 32) | 5;

        {
            let mut g = sk.lock();
            g.set(3, k1);
            assert_eq!(g.get(3), k1);
            assert!(!sk.hit(3, k1), "must not publish while guard is still held");
        }
        assert!(sk.hit(3, k1), "must publish after guard drops");
        assert!(!sk.hit(3, 0), "hit(i, 0) must remain false");
        assert!(!sk.hit(3, k2), "wrong key must not hit");

        // Overwrite with k2: both old and new keys must miss while guard lives.
        {
            let mut g = sk.lock();
            g.set(3, k2);
            assert!(!sk.hit(3, k1), "old key must be invalidated immediately on set");
            assert!(!sk.hit(3, k2), "new key must not publish before drop");
        }
        assert!(!sk.hit(3, k1), "old key must remain a miss after drop");
        assert!(sk.hit(3, k2), "new key must hit after drop");

        // Setting 0 clears the slot and never hits.
        {
            let mut g = sk.lock();
            g.set(3, 0);
        }
        assert!(!sk.hit(3, 0));
        assert!(!sk.hit(3, k2));

        // Setting REMADE_AWAY never hits.
        {
            let mut g = sk.lock();
            g.set(3, REMADE_AWAY);
            assert_eq!(g.get(3), REMADE_AWAY);
        }
        assert!(!sk.hit(3, REMADE_AWAY));
        assert!(!sk.hit(3, 0));

        // Double-set on the same slot under one guard (as make_from does on event failure).
        {
            let mut g = sk.lock();
            g.set(4, k1);
            assert!(!sk.hit(4, k1));
            g.set(4, 0);
        }
        assert!(!sk.hit(4, k1));
        assert!(!sk.hit(4, 0));
    }

    /// T2: `lockfree=false` allocates no fast mirror, `hit` is always false,
    /// and `set`/`get` matches a plain `Vec<u64>` model.
    #[test]
    fn slot_keys_flag_off_is_todays_lock() {
        const N: usize = 128;
        let sk = SlotKeys::new(N, false);
        assert!(!sk.lockfree());
        assert!(sk.fast.is_none(), "flag off must not allocate fast table");

        let mut model = vec![0u64; N];
        let mut rng = Rng::new(0xDEAD_BEEF_CAFE_0002);
        for step in 0..1_000u64 {
            let idx = (rng.next() as usize) % N;
            let val = match step % 5 {
                0 => 0,
                1 => REMADE_AWAY,
                _ => ((step + 1) << 32) | (idx as u64),
            };
            {
                let mut g = sk.lock();
                g.set(idx as u32, val);
                model[idx] = val;
                assert_eq!(g.get(idx as u32), model[idx]);
            }
            assert!(!sk.hit(idx as u32, val), "flag off must never hit");
            assert!(!sk.hit(idx as u32, 0), "flag off must never hit for 0");
        }
        let g = sk.lock();
        for (i, &expected) in model.iter().enumerate() {
            assert_eq!(g.get(i as u32), expected);
        }
    }

    /// T3: 8-thread publication stress (2 makers, 6 readers, 4,096 slots).
    /// Readers observing `hit(i, k)` must observe the published payload `>= k`
    /// with zero violations.
    #[test]
    fn slot_keys_8_thread_publication_stress() {
        const SLOTS: usize = 4_096;
        #[cfg(debug_assertions)]
        const OPS_PER_THREAD: usize = 200_000;
        #[cfg(not(debug_assertions))]
        const OPS_PER_THREAD: usize = 2_000_000;

        let sk = Arc::new(SlotKeys::new(SLOTS, true));
        assert!(sk.lockfree(), "lockfree=true required for T3");
        let payload: Arc<[AtomicU64]> =
            (0..SLOTS).map(|_| AtomicU64::new(0)).collect::<Vec<_>>().into();
        let latest_hint: Arc<[AtomicU64]> =
            (0..SLOTS).map(|_| AtomicU64::new(0)).collect::<Vec<_>>().into();
        let done = Arc::new(AtomicBool::new(false));
        let total_hits = Arc::new(AtomicU64::new(0));

        // Seed every slot once so readers immediately see live hits as well as
        // concurrent remakes.
        for i in 0..SLOTS as u32 {
            let k = (1u64 << 32) | u64::from(i);
            let mut g = sk.lock();
            g.set(i, k);
            payload[i as usize].store(k, Ordering::Relaxed);
            latest_hint[i as usize].store(k, Ordering::Relaxed);
        }

        std::thread::scope(|s| {
            let mut makers = Vec::new();
            for tid in 0..2u64 {
                let sk = Arc::clone(&sk);
                let payload = Arc::clone(&payload);
                let latest_hint = Arc::clone(&latest_hint);
                makers.push(s.spawn(move || {
                    let mut rng = Rng::new(0xA11C_E000 + tid);
                    for _ in 0..OPS_PER_THREAD {
                        let i = (rng.next() as usize % SLOTS) as u32;
                        let mut g = sk.lock();
                        let next_gen = (g.get(i) >> 32) + 1;
                        let k = (next_gen << 32) | u64::from(i);
                        g.set(i, k);
                        // Advertise `k` before payload store so readers actively race
                        // `hit(i, k)` against the in-progress update.
                        latest_hint[i as usize].store(k, Ordering::Relaxed);
                        payload[i as usize].store(k, Ordering::Relaxed);
                        drop(g);
                    }
                }));
            }

            let mut readers = Vec::new();
            for tid in 0..6u64 {
                let sk = Arc::clone(&sk);
                let payload = Arc::clone(&payload);
                let latest_hint = Arc::clone(&latest_hint);
                let done = Arc::clone(&done);
                let total_hits = Arc::clone(&total_hits);
                readers.push(s.spawn(move || {
                    let mut rng = Rng::new(0xB0B0_0000 + tid);
                    let mut hits = 0u64;
                    let mut iters = 0usize;
                    while iters < OPS_PER_THREAD || !done.load(Ordering::Relaxed) {
                        let i = (rng.next() as usize % SLOTS) as u32;
                        let k = latest_hint[i as usize].load(Ordering::Relaxed);
                        if sk.hit(i, k) {
                            let p = payload[i as usize].load(Ordering::Relaxed);
                            assert!(
                                p >= k,
                                "publication violation on slot {i}: hit({k:#x}) observed payload {p:#x}"
                            );
                            hits += 1;
                        }
                        iters += 1;
                        if iters >= OPS_PER_THREAD && done.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                    total_hits.fetch_add(hits, Ordering::Relaxed);
                }));
            }

            for m in makers {
                m.join().expect("maker thread panicked");
            }
            done.store(true, Ordering::Relaxed);
            for r in readers {
                r.join().expect("reader thread panicked");
            }
        });

        assert!(
            total_hits.load(Ordering::Relaxed) > 0,
            "readers must observe lock-free hits during stress run"
        );
    }

    /// T4: 10-thread contention micro-benchmark (90% hit / 10% remake),
    /// flag off vs flag on, printed ops/s.
    #[test]
    #[ignore]
    fn slot_keys_ten_thread_contention_bench() {
        const SLOTS: usize = 4_096;
        const THREADS: usize = 10;
        const OPS_PER_THREAD: usize = 200_000;

        let run = |lockfree: bool| -> f64 {
            let sk = Arc::new(SlotKeys::new(SLOTS, lockfree));
            let keys: Arc<[AtomicU64]> =
                (0..SLOTS).map(|_| AtomicU64::new(0)).collect::<Vec<_>>().into();
            for i in 0..SLOTS as u32 {
                let k = (1u64 << 32) | u64::from(i);
                let mut g = sk.lock();
                g.set(i, k);
                keys[i as usize].store(k, Ordering::Relaxed);
            }
            let start = std::time::Instant::now();
            std::thread::scope(|s| {
                for tid in 0..THREADS as u64 {
                    let sk = Arc::clone(&sk);
                    let keys = Arc::clone(&keys);
                    s.spawn(move || {
                        let mut rng = Rng::new(0x10_0000 + tid);
                        for step in 0..OPS_PER_THREAD {
                            let i = (rng.next() as usize % SLOTS) as u32;
                            if step % 10 == 0 {
                                let mut g = sk.lock();
                                let k = ((g.get(i) >> 32) + 1) << 32 | u64::from(i);
                                g.set(i, k);
                                keys[i as usize].store(k, Ordering::Relaxed);
                            } else {
                                let k = keys[i as usize].load(Ordering::Relaxed);
                                if !sk.hit(i, k) {
                                    let g = sk.lock();
                                    std::hint::black_box(g.get(i));
                                }
                            }
                        }
                    });
                }
            });
            let secs = start.elapsed().as_secs_f64().max(1e-9);
            (THREADS * OPS_PER_THREAD) as f64 / secs
        };

        let off_ops = run(false);
        let on_ops = run(true);
        println!(
            "slot_keys_ten_thread_contention_bench: off={off_ops:.0} ops/s, on={on_ops:.0} ops/s, speedup={:.2}x",
            on_ops / off_ops.max(1.0)
        );
    }

    /// T5: Exhaustive std-only interleaving checker over two makings
    /// (`key1 -> key2`) and blanking, enumerating every interleaving of
    /// writer `{store0, payload, publish}` and reader `{load fast, load payload}`.
    #[test]
    fn slot_keys_interleavings_model() {
        const KEY1: u64 = (1u64 << 32) | 7;
        const KEY2: u64 = (2u64 << 32) | 7;

        #[derive(Clone, Copy)]
        struct ModelState {
            fast: u64,
            payload: u64,
        }

        #[derive(Clone, Copy)]
        enum WriterOp {
            StoreZero,
            WritePayload(u64),
            Publish(u64),
        }

        // Exact sequence of atomic effects produced by SlotKeys for key1 -> key2:
        // Making 1: set(KEY1) -> payload = KEY1 -> drop(KEY1)
        // Making 2: set(KEY2) -> payload = KEY2 -> drop(KEY2)
        // Making 3: set(REMADE_AWAY) -> payload = REMADE_AWAY -> drop(REMADE_AWAY -> 0)
        let writer_ops = [
            WriterOp::StoreZero,
            WriterOp::WritePayload(KEY1),
            WriterOp::Publish(KEY1),
            WriterOp::StoreZero,
            WriterOp::WritePayload(KEY2),
            WriterOp::Publish(KEY2),
            WriterOp::StoreZero,
            WriterOp::WritePayload(REMADE_AWAY),
            WriterOp::Publish(0),
        ];

        // Also cross-check that the real SlotKeys produces the exact fast values
        // at each step of the making sequence.
        {
            let sk = SlotKeys::new(8, true);
            assert!(sk.lockfree(), "lockfree=true required for T5");
            assert_eq!(sk.fast.as_ref().unwrap()[0].load(Ordering::Acquire), 0);
            let mut g = sk.lock();
            g.set(0, KEY1);
            assert_eq!(sk.fast.as_ref().unwrap()[0].load(Ordering::Acquire), 0);
            drop(g);
            assert_eq!(sk.fast.as_ref().unwrap()[0].load(Ordering::Acquire), KEY1);
            let mut g = sk.lock();
            g.set(0, KEY2);
            assert_eq!(sk.fast.as_ref().unwrap()[0].load(Ordering::Acquire), 0);
            drop(g);
            assert_eq!(sk.fast.as_ref().unwrap()[0].load(Ordering::Acquire), KEY2);
            let mut g = sk.lock();
            g.set(0, REMADE_AWAY);
            assert_eq!(sk.fast.as_ref().unwrap()[0].load(Ordering::Acquire), 0);
            drop(g);
            assert_eq!(sk.fast.as_ref().unwrap()[0].load(Ordering::Acquire), 0);
        }

        fn hit_model(fast: u64, k: u64) -> bool {
            k != 0 && k != REMADE_AWAY && fast == k
        }

        struct Explorer<'a> {
            writer_ops: &'a [WriterOp],
            query_key: u64,
            checked: usize,
            hits_seen: usize,
        }

        impl Explorer<'_> {
            fn step(
                &mut self,
                wi: usize,
                ri: usize,
                state: ModelState,
                reader_hit: bool,
                writer_at_hit: usize,
            ) {
                if wi == self.writer_ops.len() && ri == 2 {
                    self.checked += 1;
                    return;
                }
                // Branch 1: advance writer
                if wi < self.writer_ops.len() {
                    let mut next = state;
                    match self.writer_ops[wi] {
                        WriterOp::StoreZero => next.fast = 0,
                        WriterOp::WritePayload(v) => next.payload = v,
                        WriterOp::Publish(v) => next.fast = v,
                    }
                    self.step(wi + 1, ri, next, reader_hit, writer_at_hit);
                }
                // Branch 2: advance reader
                if ri < 2 {
                    match ri {
                        0 => {
                            // R0: load fast (linearization point)
                            let hit = hit_model(state.fast, self.query_key);
                            if self.query_key == 0 || self.query_key == REMADE_AWAY {
                                assert!(!hit, "0 and REMADE_AWAY must never hit");
                            }
                            if hit {
                                self.hits_seen += 1;
                                // At the linearization point of hit(k), payload MUST equal k.
                                assert_eq!(
                                    state.payload, self.query_key,
                                    "at hit({:#x}), payload was {:#x}",
                                    self.query_key, state.payload
                                );
                            }
                            self.step(wi, 1, state, hit, wi);
                        }
                        1 => {
                            // R1: load payload if R0 hit
                            if reader_hit {
                                // If no subsequent making overwrote payload between R0 and R1,
                                // payload is still exactly query_key; if a later making ran,
                                // it only wrote a later key (never 0 or an older key).
                                if wi == writer_at_hit {
                                    assert_eq!(state.payload, self.query_key);
                                } else {
                                    assert_ne!(state.payload, 0);
                                }
                            }
                            self.step(wi, 2, state, reader_hit, writer_at_hit);
                        }
                        _ => unreachable!(),
                    }
                }
            }
        }

        let mut total_checked = 0usize;
        let mut total_hits = 0usize;
        for query_key in [0u64, KEY1, KEY2, REMADE_AWAY] {
            let mut explorer = Explorer {
                writer_ops: &writer_ops,
                query_key,
                checked: 0,
                hits_seen: 0,
            };
            explorer.step(
                0,
                0,
                ModelState {
                    fast: 0,
                    payload: 0,
                },
                false,
                0,
            );
            // C(9 + 2, 2) = 55 interleavings per query key.
            assert_eq!(explorer.checked, 55);
            if query_key == 0 || query_key == REMADE_AWAY {
                assert_eq!(explorer.hits_seen, 0);
            } else {
                assert!(explorer.hits_seen > 0);
            }
            total_checked += explorer.checked;
            total_hits += explorer.hits_seen;
        }
        assert_eq!(total_checked, 220);
        assert!(total_hits > 0);
    }
}
