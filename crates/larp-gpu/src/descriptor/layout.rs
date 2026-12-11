//! The layout of a host view heap: which slots are the title's and which
//! the host's own, from the heap's size alone.

use std::ops::Range;

include!("slots.in.rs");

/// The most views a shader-visible heap holds on resource binding tiers 1
/// and 2 (NVIDIA caps its heaps here).
pub const PORTABLE_VIEWS: u32 = NULL_SLOT + 1;

/// The size of a host view heap where the host takes more than
/// [`PORTABLE_VIEWS`] (AMD, Intel).
pub const UNCAPPED_VIEWS: u32 = 1 << 21;

/// Why a heap size has no layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// Smaller than [`PORTABLE_VIEWS`]: the host's own slots do not fit.
    TooSmall(u32),
}

impl std::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LayoutError::TooSmall(capacity) => {
                write!(f, "a view heap of {capacity} slots, fewer than the {PORTABLE_VIEWS} the host's own slots need")
            }
        }
    }
}

// The window's parts, as `super::host` lays them out: the heap view, then
// the single slots and the staged views, then the null slot.
const _: () = assert!(TITLE_NULL_SLOT + 1 == HEAP_VIEW_SLOT);
const _: () = assert!(HEAP_VIEW_SLOT + RESERVED_VIEW_SLOTS == NULL_SLOT);

/// A host view heap of `capacity` slots, laid out the same on every host:
///
/// - `[0, TITLE_NULL_SLOT)`: the title's slots, slot `i` the title's slot `i`;
/// - [`TITLE_NULL_SLOT`]: null, what a computed index into the host's slots reads;
/// - [`HeapLayout::reserved`], `[HEAP_VIEW_SLOT, NULL_SLOT]`: the host's own
///   (the heap view, the lists' single slots, the staged views) and the null
///   slot that ends them, the heap's last slot on NVIDIA's 1,000,000;
/// - on a larger heap (AMD, Intel: [`UNCAPPED_VIEWS`]) the title's slots
///   again from [`PORTABLE_VIEWS`] up to the heap's last slot, null
///   ([`HeapLayout::heap_null`]).
///
/// So the slots shaders have written in (the replacements') are the same
/// numbers on every host, and the title's slots in the window read null
/// on every host, as they did on NVIDIA's heap before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapLayout {
    capacity: u32,
}

impl HeapLayout {
    /// The layout of a heap of `capacity` slots; none below
    /// [`PORTABLE_VIEWS`], where the window does not fit.
    pub const fn for_capacity(capacity: u32) -> Result<Self, LayoutError> {
        if capacity < PORTABLE_VIEWS {
            return Err(LayoutError::TooSmall(capacity));
        }
        Ok(HeapLayout { capacity })
    }

    pub const fn capacity(&self) -> u32 {
        self.capacity
    }

    /// The raw view of the title's graphics heap: the first slot of the window.
    pub const fn heap_view_slot(&self) -> u32 {
        HEAP_VIEW_SLOT
    }

    /// The null slot that ends the window, which list slots and the
    /// replacements clamp to.
    pub const fn null_slot(&self) -> u32 {
        NULL_SLOT
    }

    /// The null slot before the window, what a computed index into the
    /// host's slots reads (`larp_shader::emit::view_title_limit`).
    pub const fn title_null(&self) -> u32 {
        TITLE_NULL_SLOT
    }

    /// The heap's last slot, null, what any index past the heap reads
    /// (`larp_shader::emit::view_heap_limit`): [`NULL_SLOT`] on NVIDIA's heap.
    pub const fn heap_null(&self) -> u32 {
        self.capacity - 1
    }

    /// The host's window, the same on every heap.
    pub const fn reserved(&self) -> Range<u32> {
        HEAP_VIEW_SLOT..PORTABLE_VIEWS
    }

    /// Where the title's slots go on past the window (0: they do not, the
    /// heap ends with it): what a computed index at or past it keeps
    /// (`larp_shader::emit::view_title_resume`).
    pub const fn title_resume(&self) -> u32 {
        if self.heap_null() > PORTABLE_VIEWS { PORTABLE_VIEWS } else { 0 }
    }

    /// The runs of title slots, lowest first, none empty.
    pub fn free_ranges(&self) -> Vec<Range<u32>> {
        let mut ranges = vec![0..TITLE_NULL_SLOT];
        if self.title_resume() != 0 {
            ranges.push(PORTABLE_VIEWS..self.heap_null());
        }
        ranges
    }

    /// Whether `slot` is a title slot: the title's slot of that number is
    /// shown there.
    pub const fn is_title(&self, slot: u32) -> bool {
        slot < TITLE_NULL_SLOT || (slot >= PORTABLE_VIEWS && slot < self.heap_null())
    }

    /// Whether `slot` is no title slot: the host's window, one of the two
    /// null slots around the title's, or past the heap.
    pub const fn is_reserved(&self, slot: u32) -> bool {
        !self.is_title(slot)
    }

    /// How many title slots the heap has.
    pub const fn title_slots(&self) -> u32 {
        TITLE_NULL_SLOT + self.heap_null().saturating_sub(PORTABLE_VIEWS)
    }
}

/// Hands out a heap's title slots, lowest first, never one of the host's.
#[derive(Clone, Debug)]
pub struct SlotAllocator {
    ranges: Vec<Range<u32>>,
}

impl SlotAllocator {
    pub fn new(layout: HeapLayout) -> Self {
        SlotAllocator { ranges: layout.free_ranges() }
    }

    pub fn alloc(&mut self) -> Option<u32> {
        self.alloc_run(1)
    }

    pub fn alloc_run(&mut self, n: u32) -> Option<u32> {
        // (An empty run would name the end of a spent range: a host slot.)
        if n == 0 {
            return None;
        }
        let range = self.ranges.iter_mut().find(|r| r.len() as u64 >= u64::from(n))?;
        let first = range.start;
        range.start += n;
        Some(first)
    }
}

#[test]
fn same_reserved_slots_on_1m_and_2m() {
    let nvidia = HeapLayout::for_capacity(PORTABLE_VIEWS).unwrap();
    let uncapped = HeapLayout::for_capacity(UNCAPPED_VIEWS).unwrap();
    for layout in [nvidia, uncapped] {
        assert_eq!(layout.reserved(), HEAP_VIEW_SLOT..NULL_SLOT + 1, "{layout:?}");
        assert_eq!(layout.heap_view_slot(), HEAP_VIEW_SLOT, "{layout:?}");
        assert_eq!(layout.null_slot(), NULL_SLOT, "{layout:?}");
        assert_eq!(layout.title_null(), TITLE_NULL_SLOT, "{layout:?}");
    }
    assert_eq!(nvidia.reserved(), uncapped.reserved());
    // The window is the host's lists' slots and the null slot that ends them.
    assert_eq!(NULL_SLOT - HEAP_VIEW_SLOT, RESERVED_VIEW_SLOTS);
    assert_eq!(TITLE_NULL_SLOT + 1, HEAP_VIEW_SLOT);
    // The heap's last slot is null on both; on NVIDIA's it is the window's.
    assert_eq!(nvidia.heap_null(), NULL_SLOT);
    assert_eq!(uncapped.heap_null(), UNCAPPED_VIEWS - 1);
}

#[test]
fn free_ranges_exclude_reserved() {
    assert_eq!(HeapLayout::for_capacity(PORTABLE_VIEWS).unwrap().free_ranges(), [0..TITLE_NULL_SLOT]);
    assert_eq!(
        HeapLayout::for_capacity(UNCAPPED_VIEWS).unwrap().free_ranges(),
        [0..TITLE_NULL_SLOT, PORTABLE_VIEWS..UNCAPPED_VIEWS - 1]
    );
    for capacity in [PORTABLE_VIEWS, PORTABLE_VIEWS + 1, PORTABLE_VIEWS + 2, 1_507_328, UNCAPPED_VIEWS] {
        let layout = HeapLayout::for_capacity(capacity).unwrap();
        let free = layout.free_ranges();
        let mut total = 0u64;
        for range in &free {
            assert!(!range.is_empty(), "{capacity}: {range:?}");
            assert!(range.end <= capacity - 1, "{capacity}: {range:?} reaches the heap's null slot");
            // Disjoint from the window, the title's null slot and the heap's last slot.
            assert!(range.end <= TITLE_NULL_SLOT || range.start >= PORTABLE_VIEWS, "{capacity}: {range:?}");
            assert!(!range.contains(&layout.title_null()) && !range.contains(&layout.heap_null()));
            for edge in [range.start, range.end - 1] {
                assert!(layout.is_title(edge) && !layout.is_reserved(edge), "{capacity}: {edge}");
            }
            total += range.len() as u64;
        }
        // Every slot is free or the host's: the window, the title's null slot and the heap's null slot.
        let host = u64::from(NULL_SLOT + 1 - TITLE_NULL_SLOT) + u64::from(capacity > PORTABLE_VIEWS);
        assert_eq!(total + host, u64::from(capacity), "{capacity}");
        assert_eq!(total, u64::from(layout.title_slots()));
        for slot in [TITLE_NULL_SLOT, HEAP_VIEW_SLOT, HEAP_VIEW_SLOT + 1, NULL_SLOT - 1, NULL_SLOT, capacity - 1, capacity] {
            assert!(layout.is_reserved(slot), "{capacity}: slot {slot}");
        }
    }
}

#[test]
fn rejects_capacity_below_1m() {
    for capacity in [0, 1, TITLE_NULL_SLOT, HEAP_VIEW_SLOT, NULL_SLOT] {
        assert_eq!(HeapLayout::for_capacity(capacity), Err(LayoutError::TooSmall(capacity)));
    }
    assert!(HeapLayout::for_capacity(PORTABLE_VIEWS).is_ok());
    assert!(HeapLayout::for_capacity(UNCAPPED_VIEWS).is_ok());
    assert!(HeapLayout::for_capacity(u32::MAX).is_ok());
}

#[test]
fn title_resumes_past_the_window_on_larger_heaps() {
    assert_eq!(HeapLayout::for_capacity(PORTABLE_VIEWS).unwrap().title_resume(), 0);
    assert_eq!(HeapLayout::for_capacity(PORTABLE_VIEWS + 1).unwrap().title_resume(), 0);
    assert_eq!(HeapLayout::for_capacity(PORTABLE_VIEWS + 2).unwrap().title_resume(), PORTABLE_VIEWS);
    assert_eq!(HeapLayout::for_capacity(UNCAPPED_VIEWS).unwrap().title_resume(), PORTABLE_VIEWS);
}

#[cfg(test)]
mod allocator {
    use super::*;

    #[test]
    fn exhaust_2m_never_returns_reserved() {
        let layout = HeapLayout::for_capacity(UNCAPPED_VIEWS).unwrap();
        let mut slots = SlotAllocator::new(layout);
        let mut given = 0u32;
        let mut last = None;
        while let Some(slot) = slots.alloc() {
            assert!(!(TITLE_NULL_SLOT..=NULL_SLOT).contains(&slot), "slot {slot} is the host's");
            assert!(slot < UNCAPPED_VIEWS - 1, "slot {slot} is the heap's null slot or past it");
            assert!(layout.is_title(slot));
            assert!(last.is_none_or(|l| slot > l), "slot {slot} after {last:?}");
            last = Some(slot);
            given += 1;
        }
        assert_eq!(given, UNCAPPED_VIEWS - 1 - (NULL_SLOT + 1 - TITLE_NULL_SLOT));
        assert_eq!(given, layout.title_slots());
        assert_eq!(slots.alloc(), None);
    }

    #[test]
    fn runs_never_straddle_the_window() {
        let layout = HeapLayout::for_capacity(UNCAPPED_VIEWS).unwrap();
        let mut slots = SlotAllocator::new(layout);
        // Takes all but 10 of the first run, then a run of 11: it goes past the window.
        assert_eq!(slots.alloc_run(TITLE_NULL_SLOT - 10), Some(0));
        assert_eq!(slots.alloc_run(11), Some(PORTABLE_VIEWS));
        assert_eq!(slots.alloc_run(10), Some(TITLE_NULL_SLOT - 10));
        // An empty run names no slot (the spent first run ends at the title's null slot).
        assert_eq!(slots.alloc_run(0), None);
        assert_eq!(slots.alloc(), Some(PORTABLE_VIEWS + 11));
        // A run longer than any range is refused.
        assert_eq!(slots.alloc_run(UNCAPPED_VIEWS), None);
        // On NVIDIA's heap there is no run past the window.
        let mut nvidia = SlotAllocator::new(HeapLayout::for_capacity(PORTABLE_VIEWS).unwrap());
        assert_eq!(nvidia.alloc_run(TITLE_NULL_SLOT), Some(0));
        assert_eq!(nvidia.alloc(), None);
    }
}
