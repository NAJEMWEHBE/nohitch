//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`larp run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`larp run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then; and the bytes
/// of title memory copies placed in the card's memory since
/// ([`may_place`]), under the same lock as the figures they add to, so a
/// new look and a placement never interleave (a placement counted against
/// the old figures and then lost by the new look's reset).
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
    placed: u64,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None, heaps: 0, placed: 0 });

/// The look of this frame, under its lock: the system is asked at the first
/// call of a frame (and after [`HELD`] where none begins).
fn looked() -> std::sync::MutexGuard<'static, Look> {
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return l;
    }
    let asked = ASKED.load(Relaxed);
    l.figures = crate::host::host().and_then(|h| h.video_memory()).map(|[system, used, ..]| Figures {
        budget: if asked == 0 { system } else { system.min(asked) },
        system,
        used,
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    l.placed = 0;
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    l
}

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them ([`looked`]). `None`: the system reports none.
fn look() -> (Option<Figures>, u64) {
    let l = looked();
    (l.figures, l.heaps)
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().0
}

/// The texture detail the player asked for (`larp_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/larp` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        "not in effect: the title's band choice is not the layer's on this build".to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = look() else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    f.used + grown + bytes <= f.target()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under the placement cap ([`placement_cap`]: four fifths of the budget,
/// less [`UPSCALER_ROOM`] on a small card with frame generation on).
/// Copies are made as the world loads, before its textures and targets are
/// on the card: the fifth is theirs. With no figures, it may. What was
/// allowed since the frame's look is counted with the use: a load makes
/// many copies between two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    // Asked before the look's lock: frame generation's state is read under
    // locks of its own.
    let fg_on = crate::dlssfg::generated_each() > 0;
    let mut l = looked();
    let Some(f) = l.figures else { return true };
    let may = bytes <= placement_room_since(&f, l.placed, fg_on);
    if may {
        l.placed += bytes;
    }
    may
}

/// What frame generation and the upscaler hold in the card's memory beside
/// the title's on a card whose budget is under [`SMALL_CARD`]: their
/// history and generated frames' targets at 4K (about 400 to 500 MB with
/// DLSS-G). Kept free of title copies there, where four fifths of the
/// budget left them no room and the device was removed at the first
/// generated frame.
pub(crate) const UPSCALER_ROOM: u64 = 512 << 20;

/// The budget under which [`UPSCALER_ROOM`] is kept: 10 GiB.
const SMALL_CARD: u64 = 10 << 30;

/// The most of the card's memory in use, title copies included, under which
/// a copy may be placed: four fifths of `budget`, less [`UPSCALER_ROOM`]
/// when frame generation is on (`fg_on`) and the budget is under
/// [`SMALL_CARD`].
pub(crate) fn placement_cap(budget: u64, fg_on: bool) -> u64 {
    let cap = budget / 10 * 8;
    if fg_on && budget < SMALL_CARD { cap.saturating_sub(UPSCALER_ROOM) } else { cap }
}

/// The bytes that may still be placed with `figures` and `placed` bytes
/// placed since their look ([`placement_cap`]).
pub(crate) fn placement_room_since(figures: &Figures, placed: u64, fg_on: bool) -> u64 {
    placement_cap(figures.budget, fg_on).saturating_sub(figures.used.saturating_add(placed))
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`]. Sharing saves memory and nothing else,
/// so a card with room keeps a host copy of its own for each resource.
/// `LARP_ALIAS_SHARE=1` or `0` says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("LARP_ALIAS_SHARE").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    // By the first figures there are, and then for the run: the budget
    // moves while the title runs, and a pool laid out is not taken apart.
    static BY_BUDGET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_BUDGET.get() {
        Some(&share) => share,
        None => figures().is_some_and(|f| *BY_BUDGET.get_or_init(|| f.budget < SHARE_UNDER)),
    })
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.)
const SHARE_UNDER: u64 = 10 << 30;

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all]| {
        format!(
            "; the streamed textures' heaps: {blocks} of {} MB, {} MB in heaps of one texture",
            mb(crate::texheap::BLOCK),
            mb(all.saturating_sub(pooled))
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

/// Host DXGI video-memory budget state observed at start-up without creating a
/// D3D12 device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupHostBudget {
    /// The host device already exists and DXGI reported local video-memory figures.
    Ready(Figures),
    /// The host device has not been created yet (e.g. upscaler disabled at start-up).
    NotCreated,
    /// The host device was already initialized (or failed creation), and DXGI reported no figures.
    Unavailable,
}

/// Reads the host GPU's local DXGI budget only if the host D3D12 device has
/// already been initialized; never creates a D3D12 device or mutates `LOOK`.
fn startup_host_budget() -> StartupHostBudget {
    if !crate::host::host_initialized() {
        return StartupHostBudget::NotCreated;
    }
    let asked = ASKED.load(Relaxed);
    match crate::host::host_if_ready().and_then(|h| h.video_memory()) {
        Some([system, used, ..]) => StartupHostBudget::Ready(Figures {
            budget: if asked == 0 { system } else { system.min(asked) },
            system,
            used,
        }),
        None => StartupHostBudget::Unavailable,
    }
}

/// Inputs for [`format_startup_budget`].
pub(crate) struct StartupBudget<'a> {
    pub console_name: &'a str,
    pub dedicated_video: usize,
    pub shared_system: usize,
    pub title_limit: usize,
    pub host_budget: StartupHostBudget,
    pub card_budget_override: Option<u64>,
    pub stream_budget_override: Option<u64>,
    pub texture_drop: u32,
}

/// Formats the start-up video-memory budget `INFO` summary showing what the
/// layer reports to the title alongside the host GPU budget and any overrides.
pub(crate) fn format_startup_budget(budget: &StartupBudget<'_>) -> String {
    let host_part = match budget.host_budget {
        StartupHostBudget::Ready(f) => format!(
            "host DXGI budget={} MB (system={} MB, used={} MB, target={} MB)",
            f.budget >> 20,
            f.system >> 20,
            f.used >> 20,
            f.target() >> 20
        ),
        StartupHostBudget::NotCreated => {
            "host DXGI budget=not queried (host device not yet created)".to_owned()
        }
        StartupHostBudget::Unavailable => {
            "host DXGI budget=unavailable (DXGI reported no figures)".to_owned()
        }
    };
    let card_override = budget
        .card_budget_override
        .map_or_else(|| "none".to_owned(), |b| format!("{} MB", b >> 20));
    let stream_override = budget
        .stream_budget_override
        .map_or_else(|| "title default".to_owned(), |b| format!("{} MB", b >> 20));
    format!(
        "console={}; DXGI reported to title: dedicated={} MB, shared={} MB; \
         XMem working-set title_limit={} MB; {host_part}; card_budget_override={card_override}; \
         stream_budget_override={stream_override}; texture_drop={}",
        budget.console_name,
        budget.dedicated_video >> 20,
        budget.shared_system >> 20,
        budget.title_limit >> 20,
        budget.texture_drop,
    )
}

/// Logs the start-up reported video-memory and title-memory budgets once at
/// `INFO` so a test run's log confirms what the title is told versus the
/// host GPU's real budget. Reads the host DXGI budget only if the host D3D12
/// device already exists (never triggers early D3D12 device creation when the
/// upscaler is disabled).
pub fn log_startup_budget(stream_budget: Option<u64>) {
    let console = crate::console::current();
    let (gpu_optimal, standard) = console.title_memory();
    let asked = ASKED.load(Relaxed);
    let card_override = (asked != 0).then_some(asked);
    let summary = format_startup_budget(&StartupBudget {
        console_name: console.name(),
        dedicated_video: gpu_optimal,
        shared_system: standard,
        title_limit: gpu_optimal + standard,
        host_budget: startup_host_budget(),
        card_budget_override: card_override,
        stream_budget_override: stream_budget,
        texture_drop: texture_drop(),
    });
    tracing::info!("startup video-memory budget: {summary}");
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    fn figures(budget: u64, used: u64) -> Figures {
        Figures { budget, system: budget, used }
    }

    #[test]
    fn an_8_gb_card_keeps_upscaler_room_with_frame_generation() {
        let budget = 8 * GIB;
        assert_eq!(placement_cap(budget, false), budget / 10 * 8);
        assert_eq!(placement_cap(budget, true), budget / 10 * 8 - UPSCALER_ROOM);
        let f = figures(budget, 5 * GIB);
        let without = placement_room_since(&f, 0, false);
        let with = placement_room_since(&f, 0, true);
        assert_eq!(without - with, 512 * MIB);
        // Placed since the look counts as in use.
        assert_eq!(placement_room_since(&f, 100 * MIB, true), with - 100 * MIB);
    }

    #[test]
    fn a_10_gb_card_keeps_upscaler_room_but_a_10_gib_budget_does_not() {
        // A card of 10 GB has a system budget of about 9 GiB: under 10 GiB.
        let card_10gb = 9_200 * MIB;
        assert_eq!(placement_cap(card_10gb, true), card_10gb / 10 * 8 - UPSCALER_ROOM);
        // A budget of 10 GiB or more is left as it was.
        assert_eq!(placement_cap(10 * GIB, true), 10 * GIB / 10 * 8);
        assert_eq!(placement_cap(10 * GIB, false), 10 * GIB / 10 * 8);
    }

    #[test]
    fn a_16_gb_card_is_unchanged_by_frame_generation() {
        let budget = 15 * GIB + 512 * MIB;
        assert_eq!(placement_cap(budget, true), placement_cap(budget, false));
        let f = figures(budget, 4 * GIB);
        assert_eq!(placement_room_since(&f, 0, true), budget / 10 * 8 - 4 * GIB);
    }

    #[test]
    fn placement_room_never_underflows() {
        // In use past the cap, and a budget smaller than the room kept.
        assert_eq!(placement_room_since(&figures(8 * GIB, 8 * GIB), 0, true), 0);
        assert_eq!(placement_room_since(&figures(8 * GIB, 0), u64::MAX, false), 0);
        assert_eq!(placement_cap(256 * MIB, true), 0);
    }

    #[test]
    fn startup_budget_summary_reports_title_and_host_budgets() {
        let line = format_startup_budget(&StartupBudget {
            console_name: "Xbox Series X",
            dedicated_video: 10 * (GIB as usize),
            shared_system: 7 * (GIB as usize) / 2,
            title_limit: (10 * GIB + 7 * GIB / 2) as usize,
            host_budget: StartupHostBudget::Ready(figures(11_264 * MIB, 512 * MIB)),
            card_budget_override: None,
            stream_budget_override: None,
            texture_drop: 0,
        });
        assert!(line.contains("Xbox Series X"), "got: {line}");
        assert!(line.contains("10240 MB"), "missing dedicated video mem: {line}");
        assert!(line.contains("3584 MB"), "missing shared system mem: {line}");
        assert!(line.contains("13824 MB"), "missing title working-set limit: {line}");
        assert!(line.contains("11264 MB"), "missing host DXGI budget: {line}");
        assert!(line.contains("texture_drop=0"), "missing texture_drop: {line}");
    }

    #[test]
    fn startup_budget_summary_when_no_host_figures_never_claims_pending() {
        let not_created = format_startup_budget(&StartupBudget {
            console_name: "Xbox Series X",
            dedicated_video: 10 * (GIB as usize),
            shared_system: 7 * (GIB as usize) / 2,
            title_limit: (10 * GIB + 7 * GIB / 2) as usize,
            host_budget: StartupHostBudget::NotCreated,
            card_budget_override: None,
            stream_budget_override: None,
            texture_drop: 0,
        });
        assert!(
            !not_created.contains("pending"),
            "NotCreated state must not print misleading 'pending' text: {not_created}"
        );
        assert!(
            not_created.contains("host DXGI budget=not queried (host device not yet created)"),
            "unexpected NotCreated text: {not_created}"
        );

        let unavailable = format_startup_budget(&StartupBudget {
            console_name: "Xbox Series X",
            dedicated_video: 10 * (GIB as usize),
            shared_system: 7 * (GIB as usize) / 2,
            title_limit: (10 * GIB + 7 * GIB / 2) as usize,
            host_budget: StartupHostBudget::Unavailable,
            card_budget_override: None,
            stream_budget_override: None,
            texture_drop: 0,
        });
        assert!(
            !unavailable.contains("pending") && !unavailable.contains("not yet"),
            "Unavailable state must not claim device is not yet initialized: {unavailable}"
        );
        assert!(
            unavailable.contains("host DXGI budget=unavailable (DXGI reported no figures)"),
            "unexpected Unavailable text: {unavailable}"
        );
    }

    #[test]
    fn startup_host_budget_does_not_initialize_host_device() {
        assert!(
            !crate::host::host_initialized(),
            "unit test suite must not have created a host D3D12 device"
        );
        assert!(crate::host::host_if_ready().is_none());
        assert_eq!(startup_host_budget(), StartupHostBudget::NotCreated);
        log_startup_budget(None);
        assert!(
            !crate::host::host_initialized(),
            "log_startup_budget must not initialize the host D3D12 device early"
        );
        assert!(crate::host::host_if_ready().is_none());
    }
}
