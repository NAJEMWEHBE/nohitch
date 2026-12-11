//! Sparse Tiled-UMA Guest Page Manager & Commit-Budget Working-Set Evictor.
//!
//! Reserves large virtual guest address ranges (16-32 GiB+) at 64 KiB tile granularity
//! with zero upfront physical commit, commits tiles lazily on demand via [`PageBacking`],
//! protects GPU-referenced tiles via refcounted pins, and deterministically evicts cold
//! unpinned clean tiles to keep committed memory within budget on 16 GiB RAM systems
//! without silently discarding guest-written dirty tiles.

#![forbid(unsafe_code)]

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;

/// Tile granularity in bytes (64 KiB, matching D3D12 tiled resources and Windows allocation granularity).
pub const TILE_SIZE: usize = 64 * 1024;
/// Tile granularity as `u64` for guest offset arithmetic.
pub const TILE_SIZE_U64: u64 = TILE_SIZE as u64;

/// Errors returned by [`SparseUmaManager`] and [`PageBacking`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UmaError {
    InvalidReservation { reserved_bytes: u64, reason: &'static str },
    BackingNotEmpty { committed_tiles: usize },
    OutOfRange { guest_offset: u64, len: u64, reserved_bytes: u64 },
    TileOutOfRange { tile_idx: u32, tile_count: u32 },
    TileNotResident { tile_idx: u32 },
    TileAlreadyCommitted { tile_idx: u32 },
    TileNotPinned { tile_idx: u32 },
    PinCountOverflow { tile_idx: u32 },
    BackingOutOfMemory { tile_idx: u32, limit_tiles: usize },
    BackingCommitFailed { tile_idx: u32, reason: &'static str },
    BackingDecommitFailed { tile_idx: u32, reason: &'static str },
}

impl fmt::Display for UmaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidReservation { reserved_bytes, reason } => {
                write!(f, "invalid reservation ({reserved_bytes} bytes): {reason}")
            }
            Self::BackingNotEmpty { committed_tiles } => {
                write!(
                    f,
                    "backing must start with 0 committed tiles, found {committed_tiles}"
                )
            }
            Self::OutOfRange { guest_offset, len, reserved_bytes } => {
                write!(
                    f,
                    "range [offset={guest_offset}, len={len}) exceeds {reserved_bytes} bytes"
                )
            }
            Self::TileOutOfRange { tile_idx, tile_count } => {
                write!(f, "tile {tile_idx} out of range (tile_count={tile_count})")
            }
            Self::TileNotResident { tile_idx } => write!(f, "tile {tile_idx} is not resident"),
            Self::TileAlreadyCommitted { tile_idx } => {
                write!(f, "tile {tile_idx} is already committed")
            }
            Self::TileNotPinned { tile_idx } => write!(f, "tile {tile_idx} is not pinned"),
            Self::PinCountOverflow { tile_idx } => write!(f, "pin overflow on tile {tile_idx}"),
            Self::BackingOutOfMemory { tile_idx, limit_tiles } => {
                write!(
                    f,
                    "backing OOM committing tile {tile_idx} (limit={limit_tiles})"
                )
            }
            Self::BackingCommitFailed { tile_idx, reason } => {
                write!(f, "commit failed on tile {tile_idx}: {reason}")
            }
            Self::BackingDecommitFailed { tile_idx, reason } => {
                write!(f, "decommit failed on tile {tile_idx}: {reason}")
            }
        }
    }
}

impl Error for UmaError {}

/// Physical tile backing abstraction (OS virtual commit / D3D12 heap mapping or mock).
pub trait PageBacking {
    fn commit_tile(&mut self, tile_idx: u32) -> Result<(), UmaError>;
    fn decommit_tile(&mut self, tile_idx: u32) -> Result<(), UmaError>;
    fn committed_tiles(&self) -> usize;
}

/// Deterministic in-memory [`PageBacking`] for L0 tests and simulation.
#[derive(Debug, Clone, Default)]
pub struct MockPageBacking {
    committed: BTreeSet<u32>,
    max_committed_tiles: Option<usize>,
    fail_next_commit: bool,
    fail_next_decommit: bool,
    fail_decommit_tiles: BTreeSet<u32>,
    commit_calls: u64,
    decommit_calls: u64,
}

impl MockPageBacking {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_tiles(max_tiles: usize) -> Self {
        Self {
            max_committed_tiles: Some(max_tiles),
            ..Self::default()
        }
    }

    pub fn set_fail_next_commit(&mut self, fail: bool) {
        self.fail_next_commit = fail;
    }

    pub fn set_fail_next_decommit(&mut self, fail: bool) {
        self.fail_next_decommit = fail;
    }

    pub fn set_fail_decommit_tile(&mut self, tile_idx: u32, fail: bool) {
        if fail {
            self.fail_decommit_tiles.insert(tile_idx);
        } else {
            self.fail_decommit_tiles.remove(&tile_idx);
        }
    }

    pub fn is_committed(&self, tile_idx: u32) -> bool {
        self.committed.contains(&tile_idx)
    }

    pub fn committed_tile_indices(&self) -> Vec<u32> {
        self.committed.iter().copied().collect()
    }

    pub fn commit_calls(&self) -> u64 {
        self.commit_calls
    }

    pub fn decommit_calls(&self) -> u64 {
        self.decommit_calls
    }
}

impl PageBacking for MockPageBacking {
    fn commit_tile(&mut self, tile_idx: u32) -> Result<(), UmaError> {
        if self.fail_next_commit {
            self.fail_next_commit = false;
            return Err(UmaError::BackingCommitFailed {
                tile_idx,
                reason: "injected commit failure",
            });
        }
        if self.committed.contains(&tile_idx) {
            return Err(UmaError::TileAlreadyCommitted { tile_idx });
        }
        if let Some(limit_tiles) = self.max_committed_tiles
            && self.committed.len() >= limit_tiles
        {
            return Err(UmaError::BackingOutOfMemory {
                tile_idx,
                limit_tiles,
            });
        }
        self.committed.insert(tile_idx);
        self.commit_calls += 1;
        Ok(())
    }

    fn decommit_tile(&mut self, tile_idx: u32) -> Result<(), UmaError> {
        if self.fail_next_decommit {
            self.fail_next_decommit = false;
            return Err(UmaError::BackingDecommitFailed {
                tile_idx,
                reason: "injected decommit failure",
            });
        }
        if self.fail_decommit_tiles.contains(&tile_idx) {
            return Err(UmaError::BackingDecommitFailed {
                tile_idx,
                reason: "persistent injected decommit failure",
            });
        }
        if !self.committed.remove(&tile_idx) {
            return Err(UmaError::TileNotResident { tile_idx });
        }
        self.decommit_calls += 1;
        Ok(())
    }

    fn committed_tiles(&self) -> usize {
        self.committed.len()
    }
}

/// Residency and protection state of a single 64 KiB guest tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileState {
    Uncommitted,
    Resident {
        last_used_frame: u64,
        pinned: u32,
        dirty: bool,
    },
}

/// Policy controlling whether cold dirty tiles may be reclaimed during eviction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvictionPolicy {
    /// Evict only clean (`dirty == false`) unpinned cold tiles (safe default).
    CleanOnly,
    /// Evict clean unpinned cold tiles first, then reclaimable dirty unpinned cold tiles.
    /// Callers must ensure dirty tiles have been flushed or are explicitly discardable.
    CleanThenDirty,
}

/// Result of [`SparseUmaManager::touch_range`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TouchStats {
    pub tiles_touched: usize,
    pub tiles_newly_committed: usize,
    pub tiles_already_resident: usize,
    pub bytes_newly_committed: u64,
    pub first_tile: Option<u32>,
    pub last_tile: Option<u32>,
}

/// Result of [`SparseUmaManager::evict_to_budget`] and [`SparseUmaManager::evict_to_budget_with_policy`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EvictStats {
    pub tiles_evicted: usize,
    pub clean_tiles_evicted: usize,
    pub dirty_tiles_evicted: usize,
    pub bytes_evicted: u64,
    pub skipped_pinned: usize,
    pub skipped_too_recent: usize,
    pub skipped_dirty: usize,
    pub decommit_errors: Vec<UmaError>,
    pub remaining_committed_tiles: usize,
    pub budget_met: bool,
}

/// Snapshot of reservation, commit, peak, and pin counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UmaStats {
    pub reserved_bytes: u64,
    pub committed_bytes: u64,
    pub peak_committed_bytes: u64,
    pub tiles_committed: u64,
    pub tiles_decommitted: u64,
    pub pinned_tiles: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResidentTile {
    last_used_frame: u64,
    pinned: u32,
    dirty: bool,
}

/// Sparse 64 KiB tiled-UMA guest page manager with commit-budget working-set eviction.
///
/// Tracks only resident tiles in a `BTreeMap`, ensuring O(resident) memory overhead
/// and zero initial physical commit regardless of virtual reservation size.
#[derive(Debug)]
pub struct SparseUmaManager<B: PageBacking> {
    reserved_bytes: u64,
    tile_count: u32,
    backing: B,
    resident: BTreeMap<u32, ResidentTile>,
    pinned_tile_count: usize,
    peak_committed_tiles: usize,
    total_committed: u64,
    total_decommitted: u64,
}

impl<B: PageBacking> SparseUmaManager<B> {
    /// Reserves `reserved_bytes` of virtual guest space with zero initial physical commit.
    pub fn new(reserved_bytes: u64, backing: B) -> Result<Self, UmaError> {
        if reserved_bytes == 0 {
            return Err(UmaError::InvalidReservation {
                reserved_bytes,
                reason: "reserved_bytes must be non-zero",
            });
        }
        if !reserved_bytes.is_multiple_of(TILE_SIZE_U64) {
            return Err(UmaError::InvalidReservation {
                reserved_bytes,
                reason: "reserved_bytes must be aligned to TILE_SIZE (64 KiB)",
            });
        }
        let tile_count = u32::try_from(reserved_bytes / TILE_SIZE_U64).map_err(|_| {
            UmaError::InvalidReservation {
                reserved_bytes,
                reason: "tile count exceeds u32::MAX",
            }
        })?;
        let pre_committed = backing.committed_tiles();
        if pre_committed != 0 {
            return Err(UmaError::BackingNotEmpty {
                committed_tiles: pre_committed,
            });
        }
        Ok(Self {
            reserved_bytes,
            tile_count,
            backing,
            resident: BTreeMap::new(),
            pinned_tile_count: 0,
            peak_committed_tiles: 0,
            total_committed: 0,
            total_decommitted: 0,
        })
    }

    /// Reserves `tile_count` virtual 64 KiB tiles with zero initial physical commit.
    pub fn with_tile_count(tile_count: u32, backing: B) -> Result<Self, UmaError> {
        Self::new(u64::from(tile_count) * TILE_SIZE_U64, backing)
    }

    /// Reserves at least `min_bytes`, rounding up to the next [`TILE_SIZE`] boundary.
    pub fn reserve_at_least(min_bytes: u64, backing: B) -> Result<Self, UmaError> {
        if min_bytes == 0 {
            return Err(UmaError::InvalidReservation {
                reserved_bytes: 0,
                reason: "reserved_bytes must be non-zero",
            });
        }
        let rem = min_bytes % TILE_SIZE_U64;
        let aligned = if rem == 0 {
            min_bytes
        } else {
            min_bytes
                .checked_add(TILE_SIZE_U64 - rem)
                .ok_or(UmaError::InvalidReservation {
                    reserved_bytes: min_bytes,
                    reason: "aligned reservation overflows u64",
                })?
        };
        Self::new(aligned, backing)
    }

    pub fn reserved_bytes(&self) -> u64 {
        self.reserved_bytes
    }

    pub fn tile_count(&self) -> u32 {
        self.tile_count
    }

    pub fn committed_tiles(&self) -> usize {
        self.resident.len()
    }

    pub fn backing(&self) -> &B {
        &self.backing
    }

    pub fn into_backing(self) -> B {
        self.backing
    }

    pub fn tile_state(&self, tile_idx: u32) -> Result<TileState, UmaError> {
        self.validate_tile_idx(tile_idx)?;
        Ok(match self.resident.get(&tile_idx) {
            Some(m) => TileState::Resident {
                last_used_frame: m.last_used_frame,
                pinned: m.pinned,
                dirty: m.dirty,
            },
            None => TileState::Uncommitted,
        })
    }

    /// Returns inclusive `(first_tile, last_tile)` for `[guest_offset, guest_offset + len)`.
    pub fn tile_range_for_bytes(
        &self,
        guest_offset: u64,
        len: u64,
    ) -> Result<Option<(u32, u32)>, UmaError> {
        let end = guest_offset.checked_add(len).ok_or(UmaError::OutOfRange {
            guest_offset,
            len,
            reserved_bytes: self.reserved_bytes,
        })?;
        if end > self.reserved_bytes {
            return Err(UmaError::OutOfRange {
                guest_offset,
                len,
                reserved_bytes: self.reserved_bytes,
            });
        }
        if len == 0 {
            return Ok(None);
        }
        Ok(Some((
            (guest_offset / TILE_SIZE_U64) as u32,
            ((end - 1) / TILE_SIZE_U64) as u32,
        )))
    }

    /// Commits only uncommitted 64 KiB tiles touched by `[guest_offset, guest_offset + len)`,
    /// updating `last_used_frame` monotonically and setting `dirty` when `write` is `true`.
    ///
    /// Best-effort rollback on backing commit failure: any tiles newly committed earlier in
    /// the same call are rolled back via `decommit_tile` in reverse order, and previously
    /// resident tiles retain their original metadata untouched. If a rollback `decommit_tile`
    /// itself fails, that tile stays committed in the backing and is retained in the manager's
    /// resident map (`pinned: 0`, `dirty: false`) so manager and backing residency stay strictly
    /// synchronized.
    pub fn touch_range(
        &mut self,
        guest_offset: u64,
        len: u64,
        frame: u64,
        write: bool,
    ) -> Result<TouchStats, UmaError> {
        let Some((first_tile, last_tile)) = self.tile_range_for_bytes(guest_offset, len)? else {
            return Ok(TouchStats::default());
        };
        let missing: Vec<u32> = (first_tile..=last_tile)
            .filter(|idx| !self.resident.contains_key(idx))
            .collect();

        let mut committed_now = Vec::with_capacity(missing.len());
        for tile_idx in missing {
            match self.backing.commit_tile(tile_idx) {
                Ok(()) => committed_now.push(tile_idx),
                Err(err) => {
                    // Best-effort rollback in reverse order; any tile that cannot be
                    // decommitted remains tracked as resident to keep manager & backing synced.
                    for rb in committed_now.into_iter().rev() {
                        if self.backing.decommit_tile(rb).is_err() {
                            self.resident.insert(
                                rb,
                                ResidentTile {
                                    last_used_frame: frame,
                                    pinned: 0,
                                    dirty: false,
                                },
                            );
                            self.total_committed += 1;
                            self.peak_committed_tiles =
                                self.peak_committed_tiles.max(self.resident.len());
                        }
                    }
                    return Err(err);
                }
            }
        }

        let tiles_newly_committed = committed_now.len();
        let tiles_touched = (last_tile - first_tile) as usize + 1;
        for tile_idx in first_tile..=last_tile {
            match self.resident.entry(tile_idx) {
                Entry::Vacant(v) => {
                    v.insert(ResidentTile {
                        last_used_frame: frame,
                        pinned: 0,
                        dirty: write,
                    });
                }
                Entry::Occupied(mut o) => {
                    let meta = o.get_mut();
                    meta.last_used_frame = meta.last_used_frame.max(frame);
                    if write {
                        meta.dirty = true;
                    }
                }
            }
        }

        self.total_committed += tiles_newly_committed as u64;
        self.peak_committed_tiles = self.peak_committed_tiles.max(self.resident.len());

        Ok(TouchStats {
            tiles_touched,
            tiles_newly_committed,
            tiles_already_resident: tiles_touched - tiles_newly_committed,
            bytes_newly_committed: tiles_newly_committed as u64 * TILE_SIZE_U64,
            first_tile: Some(first_tile),
            last_tile: Some(last_tile),
        })
    }

    /// Increments the pin count on a resident tile, preventing eviction while referenced.
    pub fn pin_tile(&mut self, tile_idx: u32) -> Result<u32, UmaError> {
        self.validate_tile_idx(tile_idx)?;
        let meta = self
            .resident
            .get_mut(&tile_idx)
            .ok_or(UmaError::TileNotResident { tile_idx })?;
        let next = meta
            .pinned
            .checked_add(1)
            .ok_or(UmaError::PinCountOverflow { tile_idx })?;
        if meta.pinned == 0 {
            self.pinned_tile_count += 1;
        }
        meta.pinned = next;
        Ok(next)
    }

    /// Decrements the pin count on a pinned resident tile.
    pub fn unpin_tile(&mut self, tile_idx: u32) -> Result<u32, UmaError> {
        self.validate_tile_idx(tile_idx)?;
        let meta = self
            .resident
            .get_mut(&tile_idx)
            .ok_or(UmaError::TileNotResident { tile_idx })?;
        if meta.pinned == 0 {
            return Err(UmaError::TileNotPinned { tile_idx });
        }
        meta.pinned -= 1;
        if meta.pinned == 0 {
            self.pinned_tile_count -= 1;
        }
        Ok(meta.pinned)
    }

    /// Clears `dirty` on a resident tile; returns whether it was previously dirty.
    pub fn mark_clean(&mut self, tile_idx: u32) -> Result<bool, UmaError> {
        self.validate_tile_idx(tile_idx)?;
        let meta = self
            .resident
            .get_mut(&tile_idx)
            .ok_or(UmaError::TileNotResident { tile_idx })?;
        let was_dirty = meta.dirty;
        meta.dirty = false;
        Ok(was_dirty)
    }

    /// Clears `dirty` on all resident tiles in `[guest_offset, guest_offset + len)`.
    pub fn mark_range_clean(&mut self, guest_offset: u64, len: u64) -> Result<usize, UmaError> {
        let Some((first_tile, last_tile)) = self.tile_range_for_bytes(guest_offset, len)? else {
            return Ok(0);
        };
        let mut cleaned = 0usize;
        for (_idx, meta) in self.resident.range_mut(first_tile..=last_tile) {
            if meta.dirty {
                meta.dirty = false;
                cleaned += 1;
            }
        }
        Ok(cleaned)
    }

    /// Deterministically evicts oldest unpinned clean cold tiles (`EvictionPolicy::CleanOnly`)
    /// until `committed_tiles <= target_max_tiles`, never evicting pinned tiles, tiles used
    /// within `min_age_frames`, or guest-written dirty tiles without explicit writeback.
    ///
    /// Callers that have flushed dirty tiles or explicitly permit discarding them can use
    /// [`Self::evict_to_budget_with_policy`] with [`EvictionPolicy::CleanThenDirty`].
    pub fn evict_to_budget(
        &mut self,
        target_max_tiles: usize,
        current_frame: u64,
        min_age_frames: u64,
    ) -> Result<EvictStats, UmaError> {
        self.evict_to_budget_with_policy(
            target_max_tiles,
            current_frame,
            min_age_frames,
            EvictionPolicy::CleanOnly,
        )
    }

    /// Deterministically evicts oldest unpinned cold tiles under `policy`.
    ///
    /// If `decommit_tile` fails for a candidate, its error is collected into
    /// [`EvictStats::decommit_errors`], that tile remains resident in both manager and
    /// backing, and eviction continues across the remaining eligible candidates so a
    /// single failing tile cannot stall budget reclamation.
    pub fn evict_to_budget_with_policy(
        &mut self,
        target_max_tiles: usize,
        current_frame: u64,
        min_age_frames: u64,
        policy: EvictionPolicy,
    ) -> Result<EvictStats, UmaError> {
        let current = self.resident.len();
        if current <= target_max_tiles {
            return Ok(EvictStats {
                remaining_committed_tiles: current,
                budget_met: true,
                ..EvictStats::default()
            });
        }

        let need = current - target_max_tiles;
        let mut skipped_pinned = 0usize;
        let mut skipped_too_recent = 0usize;
        let mut skipped_dirty = 0usize;
        let mut candidates: Vec<(bool, u64, u32)> = Vec::new();

        for (&tile_idx, &meta) in &self.resident {
            if meta.pinned > 0 {
                skipped_pinned += 1;
                continue;
            }
            if min_age_frames > 0
                && current_frame.saturating_sub(meta.last_used_frame) < min_age_frames
            {
                skipped_too_recent += 1;
                continue;
            }
            if meta.dirty && policy == EvictionPolicy::CleanOnly {
                skipped_dirty += 1;
                continue;
            }
            candidates.push((meta.dirty, meta.last_used_frame, tile_idx));
        }

        // Strict total order: clean (false) before dirty (true), oldest frame, lowest tile_idx.
        candidates.sort_unstable();

        let mut clean_evicted = 0usize;
        let mut dirty_evicted = 0usize;
        let mut decommit_errors: Vec<UmaError> = Vec::new();
        for (is_dirty, _frame, tile_idx) in candidates {
            if clean_evicted + dirty_evicted >= need {
                break;
            }
            match self.backing.decommit_tile(tile_idx) {
                Ok(()) => {
                    self.resident.remove(&tile_idx);
                    self.total_decommitted += 1;
                    if is_dirty {
                        dirty_evicted += 1;
                    } else {
                        clean_evicted += 1;
                    }
                }
                Err(err) => {
                    decommit_errors.push(err);
                }
            }
        }

        let tiles_evicted = clean_evicted + dirty_evicted;
        let remaining = self.resident.len();
        Ok(EvictStats {
            tiles_evicted,
            clean_tiles_evicted: clean_evicted,
            dirty_tiles_evicted: dirty_evicted,
            bytes_evicted: tiles_evicted as u64 * TILE_SIZE_U64,
            skipped_pinned,
            skipped_too_recent,
            skipped_dirty,
            decommit_errors,
            remaining_committed_tiles: remaining,
            budget_met: remaining <= target_max_tiles,
        })
    }

    pub fn stats(&self) -> UmaStats {
        UmaStats {
            reserved_bytes: self.reserved_bytes,
            committed_bytes: self.resident.len() as u64 * TILE_SIZE_U64,
            peak_committed_bytes: self.peak_committed_tiles as u64 * TILE_SIZE_U64,
            tiles_committed: self.total_committed,
            tiles_decommitted: self.total_decommitted,
            pinned_tiles: self.pinned_tile_count,
        }
    }

    fn validate_tile_idx(&self, tile_idx: u32) -> Result<(), UmaError> {
        if tile_idx >= self.tile_count {
            return Err(UmaError::TileOutOfRange {
                tile_idx,
                tile_count: self.tile_count,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn zero_initial_commit_reservation() {
        let reserved = 32 * GIB;
        let mgr = SparseUmaManager::new(reserved, MockPageBacking::new()).unwrap();
        assert_eq!(mgr.reserved_bytes(), reserved);
        assert_eq!(mgr.tile_count(), 524_288);
        assert_eq!(mgr.committed_tiles(), 0);
        assert_eq!(mgr.backing().committed_tiles(), 0);
        assert_eq!(
            mgr.stats(),
            UmaStats {
                reserved_bytes: reserved,
                committed_bytes: 0,
                peak_committed_bytes: 0,
                tiles_committed: 0,
                tiles_decommitted: 0,
                pinned_tiles: 0,
            }
        );
        assert_eq!(mgr.tile_state(0).unwrap(), TileState::Uncommitted);
        assert_eq!(mgr.tile_state(524_287).unwrap(), TileState::Uncommitted);
        assert!(matches!(
            SparseUmaManager::new(0, MockPageBacking::new()),
            Err(UmaError::InvalidReservation { .. })
        ));
        assert!(matches!(
            SparseUmaManager::new(TILE_SIZE_U64 + 1, MockPageBacking::new()),
            Err(UmaError::InvalidReservation { .. })
        ));
        let mut dirty_backing = MockPageBacking::new();
        dirty_backing.commit_tile(0).unwrap();
        assert_eq!(
            SparseUmaManager::new(TILE_SIZE_U64, dirty_backing).unwrap_err(),
            UmaError::BackingNotEmpty { committed_tiles: 1 }
        );
    }

    #[test]
    fn sparse_on_demand_commit_three_scattered_ranges() {
        let reserved = 16 * GIB;
        let mut mgr = SparseUmaManager::new(reserved, MockPageBacking::new()).unwrap();

        let t1 = mgr.touch_range(0, 2 * TILE_SIZE_U64, 1, false).unwrap();
        assert_eq!(
            (
                t1.tiles_touched,
                t1.tiles_newly_committed,
                t1.first_tile,
                t1.last_tile
            ),
            (2, 2, Some(0), Some(1))
        );

        let tile_4gib = ((4 * GIB) / TILE_SIZE_U64) as u32;
        let t2 = mgr.touch_range(4 * GIB + 128, 4096, 2, true).unwrap();
        assert_eq!(
            (
                t2.tiles_touched,
                t2.tiles_newly_committed,
                t2.first_tile,
                t2.last_tile
            ),
            (1, 1, Some(tile_4gib), Some(tile_4gib))
        );

        let t3 = mgr
            .touch_range(reserved - 2 * TILE_SIZE_U64, 2 * TILE_SIZE_U64, 3, false)
            .unwrap();
        assert_eq!(
            (t3.tiles_newly_committed, t3.first_tile, t3.last_tile),
            (2, Some(262_142), Some(262_143))
        );

        assert_eq!(mgr.committed_tiles(), 5);
        assert_eq!(
            mgr.backing().committed_tile_indices(),
            vec![0, 1, tile_4gib, 262_142, 262_143]
        );
        assert_eq!(mgr.tile_state(2).unwrap(), TileState::Uncommitted);
        assert_eq!(
            mgr.tile_state(tile_4gib).unwrap(),
            TileState::Resident {
                last_used_frame: 2,
                pinned: 0,
                dirty: true,
            }
        );
    }

    #[test]
    fn duplicate_touch_is_noop_commit_and_updates_metadata() {
        let mut mgr = SparseUmaManager::with_tile_count(16, MockPageBacking::new()).unwrap();
        assert_eq!(
            mgr.touch_range(TILE_SIZE_U64, TILE_SIZE_U64, 10, false)
                .unwrap()
                .tiles_newly_committed,
            1
        );

        let second = mgr.touch_range(TILE_SIZE_U64 + 64, 128, 25, true).unwrap();
        assert_eq!(
            (
                second.tiles_newly_committed,
                second.tiles_already_resident,
                second.bytes_newly_committed
            ),
            (0, 1, 0)
        );
        assert_eq!(mgr.backing().commit_calls(), 1);
        assert_eq!(
            mgr.tile_state(1).unwrap(),
            TileState::Resident {
                last_used_frame: 25,
                pinned: 0,
                dirty: true,
            }
        );

        // Read keeps dirty = true and advances frame; stale frame does not regress.
        mgr.touch_range(TILE_SIZE_U64, 32, 30, false).unwrap();
        mgr.touch_range(TILE_SIZE_U64, 32, 12, false).unwrap();
        assert_eq!(
            mgr.tile_state(1).unwrap(),
            TileState::Resident {
                last_used_frame: 30,
                pinned: 0,
                dirty: true,
            }
        );
    }

    #[test]
    fn lru_evicts_oldest_unpinned_tiles_first() {
        let mut mgr = SparseUmaManager::with_tile_count(16, MockPageBacking::new()).unwrap();
        mgr.touch_range(5 * TILE_SIZE_U64, TILE_SIZE_U64, 10, false)
            .unwrap();
        mgr.touch_range(4 * TILE_SIZE_U64, TILE_SIZE_U64, 20, false)
            .unwrap();
        mgr.touch_range(2 * TILE_SIZE_U64, TILE_SIZE_U64, 20, false)
            .unwrap();
        mgr.touch_range(TILE_SIZE_U64, TILE_SIZE_U64, 30, false)
            .unwrap();
        mgr.touch_range(0, TILE_SIZE_U64, 40, false).unwrap();

        let ev = mgr.evict_to_budget(2, 100, 5).unwrap();
        assert_eq!(
            (
                ev.tiles_evicted,
                ev.clean_tiles_evicted,
                ev.remaining_committed_tiles,
                ev.budget_met
            ),
            (3, 3, 2, true)
        );
        assert!(ev.decommit_errors.is_empty());
        assert_eq!(mgr.backing().committed_tile_indices(), vec![0, 1]);

        // Tie-break at identical frame evicts lower tile index deterministically.
        let mut mgr2 = SparseUmaManager::with_tile_count(8, MockPageBacking::new()).unwrap();
        mgr2.touch_range(7 * TILE_SIZE_U64, TILE_SIZE_U64, 5, false)
            .unwrap();
        mgr2.touch_range(3 * TILE_SIZE_U64, TILE_SIZE_U64, 5, false)
            .unwrap();
        assert_eq!(mgr2.evict_to_budget(1, 50, 1).unwrap().tiles_evicted, 1);
        assert_eq!(mgr2.backing().committed_tile_indices(), vec![7]);
    }

    #[test]
    fn pinned_tiles_never_evicted_even_under_tight_budget() {
        let mut mgr = SparseUmaManager::with_tile_count(8, MockPageBacking::new()).unwrap();
        mgr.touch_range(0, 4 * TILE_SIZE_U64, 1, false).unwrap();
        assert_eq!(mgr.pin_tile(0).unwrap(), 1);
        assert_eq!(mgr.pin_tile(0).unwrap(), 2);
        assert_eq!(mgr.pin_tile(1).unwrap(), 1);
        assert_eq!(mgr.unpin_tile(0).unwrap(), 1);
        assert_eq!(mgr.stats().pinned_tiles, 2);

        let ev = mgr.evict_to_budget(0, 500, 10).unwrap();
        assert_eq!(
            (
                ev.tiles_evicted,
                ev.skipped_pinned,
                ev.remaining_committed_tiles,
                ev.budget_met
            ),
            (2, 2, 2, false)
        );
        assert_eq!(mgr.backing().committed_tile_indices(), vec![0, 1]);
    }

    #[test]
    fn recent_tiles_within_min_age_frames_protected() {
        let mut mgr = SparseUmaManager::with_tile_count(8, MockPageBacking::new()).unwrap();
        mgr.touch_range(0, TILE_SIZE_U64, 90, false).unwrap();
        mgr.touch_range(TILE_SIZE_U64, TILE_SIZE_U64, 95, false)
            .unwrap();
        mgr.touch_range(2 * TILE_SIZE_U64, TILE_SIZE_U64, 96, false)
            .unwrap();
        mgr.touch_range(3 * TILE_SIZE_U64, TILE_SIZE_U64, 100, false)
            .unwrap();

        let ev = mgr.evict_to_budget(0, 100, 5).unwrap();
        assert_eq!(
            (ev.tiles_evicted, ev.skipped_too_recent, ev.budget_met),
            (2, 2, false)
        );
        assert_eq!(mgr.backing().committed_tile_indices(), vec![2, 3]);

        // Saturating subtraction protects against current_frame < min_age_frames underflow.
        assert_eq!(mgr.evict_to_budget(0, 3, 10).unwrap().tiles_evicted, 0);
        // min_age_frames == 0 disables age protection.
        assert!(mgr.evict_to_budget(0, 100, 0).unwrap().budget_met);
    }

    #[test]
    fn boundary_alignment_across_64kib_edges() {
        let mut mgr = SparseUmaManager::with_tile_count(16, MockPageBacking::new()).unwrap();
        let r1 = mgr.touch_range(0, TILE_SIZE_U64, 1, false).unwrap();
        let r2 = mgr.touch_range(2 * TILE_SIZE_U64 - 1, 1, 1, false).unwrap();
        let r3 = mgr.touch_range(4 * TILE_SIZE_U64 - 1, 2, 1, false).unwrap();
        let r4 = mgr
            .touch_range(6 * TILE_SIZE_U64, TILE_SIZE_U64 + 1, 1, false)
            .unwrap();
        assert_eq!((r1.first_tile, r1.last_tile), (Some(0), Some(0)));
        assert_eq!((r2.first_tile, r2.last_tile), (Some(1), Some(1)));
        assert_eq!((r3.first_tile, r3.last_tile), (Some(3), Some(4)));
        assert_eq!((r4.first_tile, r4.last_tile), (Some(6), Some(7)));
        assert_eq!(
            mgr.touch_range(TILE_SIZE_U64, 0, 2, true).unwrap(),
            TouchStats::default()
        );
        assert_eq!(
            mgr.touch_range(mgr.reserved_bytes(), 0, 2, true).unwrap(),
            TouchStats::default()
        );
        assert_eq!(
            mgr.backing().committed_tile_indices(),
            vec![0, 1, 3, 4, 6, 7]
        );
    }

    #[test]
    fn out_of_range_and_overflow_rejected_cleanly() {
        let mut mgr = SparseUmaManager::with_tile_count(4, MockPageBacking::new()).unwrap();
        let reserved = mgr.reserved_bytes();
        assert_eq!(
            mgr.touch_range(reserved - 1, 2, 1, false).unwrap_err(),
            UmaError::OutOfRange {
                guest_offset: reserved - 1,
                len: 2,
                reserved_bytes: reserved,
            }
        );
        assert_eq!(
            mgr.touch_range(reserved + 1, 0, 1, false).unwrap_err(),
            UmaError::OutOfRange {
                guest_offset: reserved + 1,
                len: 0,
                reserved_bytes: reserved,
            }
        );
        assert_eq!(
            mgr.touch_range(u64::MAX, 1, 1, true).unwrap_err(),
            UmaError::OutOfRange {
                guest_offset: u64::MAX,
                len: 1,
                reserved_bytes: reserved,
            }
        );
        assert_eq!(
            mgr.tile_state(4).unwrap_err(),
            UmaError::TileOutOfRange {
                tile_idx: 4,
                tile_count: 4,
            }
        );
        assert_eq!(
            mgr.pin_tile(4).unwrap_err(),
            UmaError::TileOutOfRange {
                tile_idx: 4,
                tile_count: 4,
            }
        );
        assert_eq!(
            mgr.unpin_tile(4).unwrap_err(),
            UmaError::TileOutOfRange {
                tile_idx: 4,
                tile_count: 4,
            }
        );
        assert_eq!(
            mgr.mark_clean(4).unwrap_err(),
            UmaError::TileOutOfRange {
                tile_idx: 4,
                tile_count: 4,
            }
        );
        assert_eq!(mgr.committed_tiles(), 0);
    }

    #[test]
    fn peak_committed_tracking_accurate_across_churn() {
        let mut mgr = SparseUmaManager::with_tile_count(16, MockPageBacking::new()).unwrap();
        mgr.touch_range(0, 6 * TILE_SIZE_U64, 1, false).unwrap();
        assert_eq!(mgr.stats().peak_committed_bytes, 6 * TILE_SIZE_U64);

        mgr.evict_to_budget(2, 20, 5).unwrap();
        assert_eq!(mgr.stats().committed_bytes, 2 * TILE_SIZE_U64);
        assert_eq!(mgr.stats().peak_committed_bytes, 6 * TILE_SIZE_U64);

        mgr.touch_range(8 * TILE_SIZE_U64, 2 * TILE_SIZE_U64, 21, false)
            .unwrap();
        assert_eq!(mgr.stats().peak_committed_bytes, 6 * TILE_SIZE_U64);

        mgr.touch_range(10 * TILE_SIZE_U64, 4 * TILE_SIZE_U64, 22, false)
            .unwrap();
        let s = mgr.stats();
        assert_eq!(
            (
                s.committed_bytes,
                s.peak_committed_bytes,
                s.tiles_committed,
                s.tiles_decommitted
            ),
            (8 * TILE_SIZE_U64, 8 * TILE_SIZE_U64, 12, 4)
        );
    }

    #[test]
    fn budget_recovery_after_unpin() {
        let mut mgr = SparseUmaManager::with_tile_count(10, MockPageBacking::new()).unwrap();
        for i in 0..5u64 {
            mgr.touch_range(i * TILE_SIZE_U64, TILE_SIZE_U64, i + 1, false)
                .unwrap();
        }
        for idx in 0..4u32 {
            mgr.pin_tile(idx).unwrap();
        }
        let e1 = mgr.evict_to_budget(2, 100, 10).unwrap();
        assert_eq!(
            (
                e1.tiles_evicted,
                e1.skipped_pinned,
                e1.remaining_committed_tiles,
                e1.budget_met
            ),
            (1, 4, 4, false)
        );

        assert_eq!(mgr.unpin_tile(0).unwrap(), 0);
        assert_eq!(mgr.unpin_tile(2).unwrap(), 0);
        let e2 = mgr.evict_to_budget(2, 101, 10).unwrap();
        assert_eq!(
            (
                e2.tiles_evicted,
                e2.skipped_pinned,
                e2.remaining_committed_tiles,
                e2.budget_met
            ),
            (2, 2, 2, true)
        );
        assert_eq!(mgr.backing().committed_tile_indices(), vec![1, 3]);
    }

    #[test]
    fn default_evict_preserves_dirty_tiles_and_evicts_clean_cold_tiles() {
        let mut mgr = SparseUmaManager::with_tile_count(8, MockPageBacking::new()).unwrap();
        mgr.touch_range(0, TILE_SIZE_U64, 1, true).unwrap();
        mgr.touch_range(TILE_SIZE_U64, TILE_SIZE_U64, 5, false)
            .unwrap();
        mgr.touch_range(2 * TILE_SIZE_U64, TILE_SIZE_U64, 2, true)
            .unwrap();

        // Default `evict_to_budget` uses CleanOnly: evicts clean tile 1, preserves dirty tiles 0 and 2.
        let e1 = mgr.evict_to_budget(0, 50, 5).unwrap();
        assert_eq!(
            (
                e1.tiles_evicted,
                e1.clean_tiles_evicted,
                e1.dirty_tiles_evicted,
                e1.skipped_dirty,
                e1.budget_met
            ),
            (1, 1, 0, 2, false)
        );
        assert_eq!(mgr.tile_state(1).unwrap(), TileState::Uncommitted);
        assert_eq!(
            mgr.tile_state(0).unwrap(),
            TileState::Resident {
                last_used_frame: 1,
                pinned: 0,
                dirty: true,
            }
        );
        assert_eq!(
            mgr.tile_state(2).unwrap(),
            TileState::Resident {
                last_used_frame: 2,
                pinned: 0,
                dirty: true,
            }
        );
        assert_eq!(mgr.backing().committed_tile_indices(), vec![0, 2]);

        // Even calling default `evict_to_budget` again with target 0 must NEVER discard dirty tiles.
        let e2 = mgr.evict_to_budget(0, 100, 0).unwrap();
        assert_eq!(
            (e2.tiles_evicted, e2.skipped_dirty, e2.budget_met),
            (0, 2, false)
        );
        assert_eq!(mgr.backing().committed_tile_indices(), vec![0, 2]);

        // After explicit writeback (`mark_clean`), default `evict_to_budget` reclaims tile 2 while keeping tile 0.
        assert!(mgr.mark_clean(2).unwrap());
        assert!(!mgr.mark_clean(2).unwrap());
        let e3 = mgr.evict_to_budget(1, 100, 5).unwrap();
        assert_eq!(
            (
                e3.tiles_evicted,
                e3.clean_tiles_evicted,
                e3.skipped_dirty,
                e3.budget_met
            ),
            (1, 1, 1, true)
        );
        assert_eq!(mgr.backing().committed_tile_indices(), vec![0]);
    }

    #[test]
    fn explicit_clean_then_dirty_policy_evicts_clean_first_then_dirty() {
        let mut mgr = SparseUmaManager::with_tile_count(8, MockPageBacking::new()).unwrap();
        mgr.touch_range(0, TILE_SIZE_U64, 1, true).unwrap();
        mgr.touch_range(TILE_SIZE_U64, TILE_SIZE_U64, 10, false)
            .unwrap();
        mgr.touch_range(2 * TILE_SIZE_U64, TILE_SIZE_U64, 2, true)
            .unwrap();

        // Explicit CleanThenDirty evicts clean tile 1 first (even though newer than dirty tiles),
        // then oldest dirty tile 0, leaving dirty tile 2 to meet target budget 1.
        let e1 = mgr
            .evict_to_budget_with_policy(1, 50, 5, EvictionPolicy::CleanThenDirty)
            .unwrap();
        assert_eq!(
            (
                e1.tiles_evicted,
                e1.clean_tiles_evicted,
                e1.dirty_tiles_evicted,
                e1.skipped_dirty,
                e1.budget_met
            ),
            (2, 1, 1, 0, true)
        );
        assert_eq!(mgr.backing().committed_tile_indices(), vec![2]);

        // Remaining dirty tile 2 is also reclaimed under explicit CleanThenDirty.
        let e2 = mgr
            .evict_to_budget_with_policy(0, 50, 5, EvictionPolicy::CleanThenDirty)
            .unwrap();
        assert_eq!(
            (e2.tiles_evicted, e2.dirty_tiles_evicted, e2.budget_met),
            (1, 1, true)
        );
        assert_eq!(mgr.committed_tiles(), 0);
    }

    #[test]
    fn best_effort_rollback_on_backing_oom_and_rollback_decommit_failure() {
        // Normal OOM rollback: newly committed tile 1 is decommitted, tile 0 stays untouched.
        let mut mgr =
            SparseUmaManager::with_tile_count(8, MockPageBacking::with_max_tiles(2)).unwrap();
        mgr.touch_range(0, TILE_SIZE_U64, 1, false).unwrap();

        let err = mgr.touch_range(0, 3 * TILE_SIZE_U64, 10, true).unwrap_err();
        assert_eq!(
            err,
            UmaError::BackingOutOfMemory {
                tile_idx: 2,
                limit_tiles: 2,
            }
        );
        assert_eq!(mgr.backing().committed_tile_indices(), vec![0]);
        assert_eq!(
            mgr.tile_state(0).unwrap(),
            TileState::Resident {
                last_used_frame: 1,
                pinned: 0,
                dirty: false,
            }
        );
        assert_eq!(mgr.stats().tiles_committed, 1);

        // Best-effort rollback when rollback decommit fails: tile 1 stays committed in backing
        // and is retained in manager as clean resident so both remain synchronized.
        let mut mgr2 =
            SparseUmaManager::with_tile_count(8, MockPageBacking::with_max_tiles(2)).unwrap();
        mgr2.touch_range(0, TILE_SIZE_U64, 1, false).unwrap();
        mgr2.backing.set_fail_decommit_tile(1, true);
        let err2 = mgr2
            .touch_range(0, 3 * TILE_SIZE_U64, 10, true)
            .unwrap_err();
        assert_eq!(
            err2,
            UmaError::BackingOutOfMemory {
                tile_idx: 2,
                limit_tiles: 2,
            }
        );
        assert_eq!(mgr2.committed_tiles(), 2);
        assert_eq!(mgr2.backing().committed_tile_indices(), vec![0, 1]);
        assert_eq!(
            mgr2.tile_state(1).unwrap(),
            TileState::Resident {
                last_used_frame: 10,
                pinned: 0,
                dirty: false,
            }
        );
    }

    #[test]
    fn pin_unpin_errors_and_distinct_pinned_count() {
        let mut mgr = SparseUmaManager::with_tile_count(4, MockPageBacking::new()).unwrap();
        assert_eq!(
            mgr.pin_tile(0).unwrap_err(),
            UmaError::TileNotResident { tile_idx: 0 }
        );
        assert_eq!(
            mgr.unpin_tile(0).unwrap_err(),
            UmaError::TileNotResident { tile_idx: 0 }
        );

        mgr.touch_range(0, TILE_SIZE_U64, 1, false).unwrap();
        assert_eq!(
            mgr.unpin_tile(0).unwrap_err(),
            UmaError::TileNotPinned { tile_idx: 0 }
        );
        assert_eq!(mgr.pin_tile(0).unwrap(), 1);
        assert_eq!(mgr.pin_tile(0).unwrap(), 2);
        assert_eq!(mgr.stats().pinned_tiles, 1);
        assert_eq!(mgr.unpin_tile(0).unwrap(), 1);
        assert_eq!(mgr.unpin_tile(0).unwrap(), 0);
        assert_eq!(mgr.stats().pinned_tiles, 0);

        mgr.resident.get_mut(&0).unwrap().pinned = u32::MAX;
        mgr.pinned_tile_count = 1;
        assert_eq!(
            mgr.pin_tile(0).unwrap_err(),
            UmaError::PinCountOverflow { tile_idx: 0 }
        );
    }

    #[test]
    fn mid_eviction_decommit_failure_skips_bad_tile_and_continues() {
        // One-shot failure on tile 0: error is collected, tile 0 stays resident in sync,
        // and eviction continues to tiles 1 and 2 to meet target budget 1.
        let mut mgr = SparseUmaManager::with_tile_count(4, MockPageBacking::new()).unwrap();
        mgr.touch_range(0, 3 * TILE_SIZE_U64, 1, false).unwrap();
        mgr.backing.set_fail_next_decommit(true);

        let ev = mgr.evict_to_budget(1, 50, 5).unwrap();
        assert_eq!(ev.tiles_evicted, 2);
        assert_eq!(ev.remaining_committed_tiles, 1);
        assert!(ev.budget_met);
        assert_eq!(
            ev.decommit_errors,
            vec![UmaError::BackingDecommitFailed {
                tile_idx: 0,
                reason: "injected decommit failure",
            }]
        );
        assert_eq!(mgr.committed_tiles(), 1);
        assert_eq!(mgr.backing().committed_tile_indices(), vec![0]);

        // Persistent bad tile 0: subsequent evictions never get stuck on tile 0 and still
        // reclaim remaining eligible cold tiles.
        let mut mgr2 = SparseUmaManager::with_tile_count(6, MockPageBacking::new()).unwrap();
        mgr2.touch_range(0, 4 * TILE_SIZE_U64, 1, false).unwrap();
        mgr2.backing.set_fail_decommit_tile(0, true);

        let ev2 = mgr2.evict_to_budget(2, 50, 5).unwrap();
        assert_eq!(ev2.tiles_evicted, 2);
        assert_eq!(ev2.remaining_committed_tiles, 2);
        assert!(ev2.budget_met);
        assert_eq!(ev2.decommit_errors.len(), 1);
        assert_eq!(mgr2.backing().committed_tile_indices(), vec![0, 3]);

        // Trying to drop to 0 still evicts tile 3, collects tile 0's error, and reports budget_met=false.
        let ev3 = mgr2.evict_to_budget(0, 50, 5).unwrap();
        assert_eq!(ev3.tiles_evicted, 1);
        assert_eq!(ev3.remaining_committed_tiles, 1);
        assert!(!ev3.budget_met);
        assert_eq!(ev3.decommit_errors.len(), 1);
        assert_eq!(mgr2.committed_tiles(), mgr2.backing().committed_tiles());
        assert_eq!(mgr2.backing().committed_tile_indices(), vec![0]);
    }

    #[test]
    fn evicted_tile_recommits_cleanly_and_range_clean_works() {
        let mut mgr =
            SparseUmaManager::reserve_at_least(100_000, MockPageBacking::new()).unwrap();
        assert_eq!(
            (mgr.reserved_bytes(), mgr.tile_count()),
            (2 * TILE_SIZE_U64, 2)
        );
        mgr.touch_range(0, 2 * TILE_SIZE_U64, 5, true).unwrap();
        assert_eq!(mgr.mark_range_clean(0, 2 * TILE_SIZE_U64).unwrap(), 2);
        assert_eq!(mgr.mark_range_clean(0, 2 * TILE_SIZE_U64).unwrap(), 0);

        assert_eq!(mgr.evict_to_budget(0, 20, 5).unwrap().tiles_evicted, 2);
        assert_eq!(
            mgr.touch_range(0, TILE_SIZE_U64, 25, false)
                .unwrap()
                .tiles_newly_committed,
            1
        );
        assert_eq!(
            mgr.tile_state(0).unwrap(),
            TileState::Resident {
                last_used_frame: 25,
                pinned: 0,
                dirty: false,
            }
        );
        let s = mgr.stats();
        assert_eq!(
            (s.tiles_committed, s.tiles_decommitted, s.peak_committed_bytes),
            (3, 2, 2 * TILE_SIZE_U64)
        );
    }
}
