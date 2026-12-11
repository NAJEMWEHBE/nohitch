// The view-heap slots the host keeps for itself, the one place they are
// written. Read three ways: by `super::layout` (`include!`), by the build
// script of `apps/larp` (`include!`), which writes them for the replacement
// shaders as `nohitch_slots.hlsli` (`#define NOHITCH_<NAME> <value>u`), and
// by `apps/larp`'s `replace_out` (`include!`), which names them in a
// replacement's `.slots` note. Items here: `pub const <NAME>: u32 = <number>;`
// alone, so that every reader takes the file as it is.

/// The host's own slots in every view heap: the single slots lists take
/// and the staged views (`super::host`, `SINGLES` + `STAGED`).
pub const RESERVED_VIEW_SLOTS: u32 = 393_216;

/// The raw view of the title's graphics heap (`larp_shader::emit::heap_view_slot`),
/// the first of the host's own slots; on every host, whatever its heap's size.
pub const HEAP_VIEW_SLOT: u32 = 606_783;

/// The null slot that ends the host's own slots, the last slot of a
/// 1,000,000-view heap: list slots and every replacement shader clamp to
/// it. On a larger heap the title's slots go on past it.
pub const NULL_SLOT: u32 = 999_999;

/// The null slot that ends the title's first run of slots, just before
/// [`HEAP_VIEW_SLOT`]: an index a shader computes into the heap and that
/// falls in the host's slots reads it (`larp_shader::emit::view_title_limit`).
pub const TITLE_NULL_SLOT: u32 = 606_782;
