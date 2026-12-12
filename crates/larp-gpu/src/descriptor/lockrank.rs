//! Debug-only lock-rank checker for descriptor and retirement locks.
//!
//! Enforces strict ascending acquisition order in debug builds so lock
//! inversions (such as `VIEWS -> HostHeap::made`, `ENDED -> VIEWS`, or
//! `HostHeap::kept -> HostHeap::made`) panic immediately. Zero-sized no-op in
//! release builds.

use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard};

pub(crate) const PENDING: u8 = 10;
pub(crate) const MADE: u8 = 20;
pub(crate) const WAITING: u8 = 30;
pub(crate) const VIEWS: u8 = 40;
pub(crate) const ENDED: u8 = 45;
pub(crate) const BUFFERS: u8 = 50;
pub(crate) const CHANGED: u8 = 52;
pub(crate) const KEPT: u8 = 54;
pub(crate) const NEXT: u8 = 56;
pub(crate) const RETIRED: u8 = 60;

#[cfg(debug_assertions)]
mod inner {
    use std::cell::RefCell;

    thread_local! {
        static HELD: RefCell<Vec<(u8, &'static str)>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) struct RankGuard {
        rank: u8,
    }

    #[inline]
    pub(crate) fn enter(rank: u8, name: &'static str) -> RankGuard {
        HELD.with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(&(held_rank, held_name)) = stack.last() {
                debug_assert!(
                    held_rank < rank,
                    "lock rank inversion: tried to acquire {name} (rank {rank}) while holding {held_name} (rank {held_rank})"
                );
            }
            stack.push((rank, name));
        });
        RankGuard { rank }
    }

    impl Drop for RankGuard {
        #[inline]
        fn drop(&mut self) {
            let _ = HELD.try_with(|stack| {
                let mut stack = stack.borrow_mut();
                if let Some(pos) = stack.iter().rposition(|&(r, _)| r == self.rank) {
                    stack.remove(pos);
                }
            });
        }
    }
}

#[cfg(not(debug_assertions))]
mod inner {
    pub(crate) struct RankGuard;

    #[inline(always)]
    pub(crate) fn enter(_rank: u8, _name: &'static str) -> RankGuard {
        RankGuard
    }
}

pub(crate) use inner::{RankGuard, enter};

/// Wraps a `MutexGuard` with its debug-only rank guard.
/// `guard` drops before `_rank`, releasing the mutex before popping the rank.
pub(crate) struct RankedGuard<'a, T> {
    guard: MutexGuard<'a, T>,
    _rank: RankGuard,
}

impl<T> Deref for RankedGuard<'_, T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for RankedGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

/// Acquires `mutex` (poison-tolerant) while recording its lock rank in debug
/// builds.
#[inline]
pub(crate) fn lock<'a, T>(mutex: &'a Mutex<T>, rank: u8, name: &'static str) -> RankedGuard<'a, T> {
    let rank_guard = enter(rank, name);
    let guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    RankedGuard {
        guard,
        _rank: rank_guard,
    }
}
