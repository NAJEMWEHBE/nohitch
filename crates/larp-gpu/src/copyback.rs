//! Textures the GPU writes and the title's CPU reads.
//!
//! **Readback buffers** ([`buffers`]): one per texture the card writes and
//! the title's CPU reads, a readback buffer of the layer's that the title's
//! readers read directly, filled by a copy behind each submission that
//! wrote the texture ([`behind`]; an item's block, by its copy in the
//! title's list). The host keeps what it writes into a texture on the
//! host, so the texture's title memory holds what it held before; nothing
//! is landed there. The title reaches a buffer two ways:
//! - by address: the water's targets and the readback items over a texture
//!   the card writes, where the title took the texture's own memory (the
//!   front end replaces those functions);
//! - by a read Map ([`mapped`]): the textures the title Maps with a read
//!   lock (the exposure value targets, the trail map's byte grids, the 1k
//!   block), whose Map is answered with the buffer's address in place of
//!   the texture's memory.
//!
//! A read never waits for a copy. The title reads the Mapped targets a
//! frame after recording their write, with no fence (the exposure targets
//! and the byte grids alternate between two targets, so what it reads on
//! the console is the previous write of the same target), and a wait at
//! the Map would hold the recording thread until the card finished the
//! frame before.
//!
//! In diagnostics builds the title's read points
//! judge the buffer they read: a read Map, the water's samplers and the
//! query step, whether a copy into it had run, or one two frames old or
//! more is still in the air ([`check`], `buffers::judge_read`).
//!
//! **Readback objects** ([`Readback`]):
//! the buffers the title creates with the readback mark and a
//! GPU-write bind, in either heap (the readback rings of
//! `gbuf_readback_create`). Each is taken as the GPU's at its creation
//! (`crate::wcheap::registering`): one card buffer, never refreshed, asked
//! about, snapshotted or compared. The ranges a list declares written in
//! it (shader writes, copies into it: `crate::shadow::Shadow::gpu_writes`)
//! are copied behind the submission, in the same list as the textures', and
//! land at the title's address once it has run. The title's read lock
//! (`gbuf_readback_try_lock`, 2 to 3 frames after the mark, no fence) waits
//! for nothing: it finds the newest copy landed. A lock's close compares
//! title memory with what the layer last left there: a CPU write (the vfx
//! triangle collection's seed) goes up whole to the card.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
#[cfg(feature = "diagnostics")]
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{Host, HostList};
use crate::resource::HostTexture;

pub mod buffers;
pub(crate) mod readbacks;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// Whether host state `state` writes the texture: render target,
/// unordered access, depth write, copy or resolve destination.
pub(crate) fn writes(state: u32) -> bool {
    const WRITE_STATES: u32 = 0x4 | 0x8 | 0x10 | 0x400 | 0x1000;
    state & WRITE_STATES != 0
}

/// A copy into a texture's readback buffer recorded behind a submission,
/// sent in that frame: counted once the submission has run ([`ran`]).
pub(crate) struct Back(Arc<buffers::Kept>, u64);

// ----- Counts -----

/// Texture Maps seen ([`mapped`]): of a read lock of a texture the host
/// writes or wrote; of a read lock of one the title fills that the host
/// never wrote (left alone); of a lock that may write; whose out pointer is
/// not a lock of `tex_lock`'s for this resource (mode not known, left
/// alone).
const MAP_READ: usize = 0;
const MAP_READ_TITLE: usize = 1;
const MAP_WRITE: usize = 2;
const MAP_NO_LOCK: usize = 3;
/// Read Maps of a texture the host writes or wrote: answered with its
/// readback buffer; with title memory, as the buffer was refused, or as the
/// lock's offset of the subresource is not 0 (a premise).
const MAP_BUFFER: usize = 4;
const MAP_REFUSED: usize = 5;
const MAP_OFFSET: usize = 6;
/// The water samplers' calls the check saw (diagnostics), by set; of set
/// B's, those of a slot whose written flag is not set (the title reads
/// zeros by its own rule).
#[cfg(feature = "diagnostics")]
const WATER_READS: usize = 7; // + set
#[cfg(feature = "diagnostics")]
const WATER_UNWRITTEN: usize = 9;
const N: usize = 10;

static EVER: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    EVER[i].fetch_add(n, Relaxed);
}

// ----- Read Maps -----

/// The mode of the title's lock this Map of texture `resource` serves, if
/// `out` is that lock. The title's texture-lock path maps a texture with Map
/// (sub 0, the subresource's range, out = the lock itself), so `out` is a
/// title texture-lock record whose +0x30 is the
/// title's texture, whose +0x20 is this resource, and whose +0x3C is the
/// mode the caller set (1 read, 2 write, 3 read-write, 4 discard, 5
/// no-overwrite) [V]. Anything else has no mode here (`None`).
fn lock_mode(resource: crate::object::This, out: *mut *mut u8) -> Option<u8> {
    let mut lock = [0u8; 64];
    if out.is_null() || !crate::host::read_title(out.cast_const().cast(), &mut lock) {
        return None;
    }
    let object = usize::from_le_bytes(lock[0x30..0x38].try_into().ok()?);
    if object == 0 {
        return None;
    }
    let mut d3d = [0u8; 8];
    if !crate::host::read_title(object.wrapping_add(0x20) as *const u8, &mut d3d)
        || usize::from_le_bytes(d3d) != resource as usize
    {
        return None;
    }
    Some(lock[0x3C])
}

/// A Map of texture `resource` with read range `read` and out pointer
/// `out` (`crate::resource` `map`): the address to hand the title in place
/// of the texture's memory, if any.
///
/// A read lock (mode 1) of a texture the host writes or wrote is the
/// title's statement that its CPU reads what the GPU wrote there: the
/// exposure value targets, the trail map's byte grids, the 1k block.
/// It is answered with the
/// texture's readback buffer (`buffers`, [`buffers::Case::ReadMap`]), made
/// at the first such Map and filled behind each submission that writes the
/// texture, once behind the next for a write sent before. `tex_lock` adds
/// the subresource's offset in its layout to the answer, the read range's
/// start (0 for these: one level, one slice); a buffer holds subresource 0
/// at its start, so a Map with another offset keeps title memory (counted,
/// said once). A texture `buffers` refuses keeps title memory too, with no
/// copies (counted, said once with the reason). Any other Map is answered
/// with the texture's memory.
pub(crate) fn mapped(
    resource: crate::object::This,
    read: *const std::ffi::c_void,
    out: *mut *mut u8,
) -> Option<*mut u8> {
    const READ: u8 = 1;
    match lock_mode(resource, out) {
        None => {
            add(MAP_NO_LOCK, 1);
            return None;
        }
        Some(READ) => {}
        Some(_) => {
            add(MAP_WRITE, 1);
            return None;
        }
    }
    if crate::resource::title_fills(resource) && !crate::resource::host_wrote(resource) {
        add(MAP_READ_TITLE, 1);
        return None;
    }
    add(MAP_READ, 1);
    // The read range's start (`D3D12_RANGE::Begin`): the offset the title
    // adds to the answer.
    let mut begin = [0u8; 8];
    let offset = if read.is_null() || !crate::host::read_title(read.cast(), &mut begin) {
        0
    } else {
        usize::from_le_bytes(begin)
    };
    if offset != 0 {
        add(MAP_OFFSET, 1);
        once!(
            resource = resource as usize,
            offset,
            "a read Map of a texture the card writes adds an offset to its answer: answered with title memory, \
             which holds no copy of the card's"
        );
        return None;
    }
    match buffers::texture_buffer(resource as usize, buffers::Case::ReadMap) {
        Ok(address) => {
            add(MAP_BUFFER, 1);
            #[cfg(feature = "diagnostics")]
            buffers::judge_read(address);
            Some(address as *mut u8)
        }
        Err(why) => {
            add(MAP_REFUSED, 1);
            once!(
                resource = resource as usize,
                why,
                "a read Map of a texture the card writes has no readback buffer: answered with title memory, which \
                 holds no copy of the card's"
            );
            None
        }
    }
}

// ----- The copies -----

/// Copy-back work recorded behind a submission: `inline` runs on the
/// submission's own host queue right after its lists; `on_graphics` runs on
/// `queues[GRAPHICS]` ordered behind `queues[COMPUTE]` whenever a compute
/// submission writes a readback texture currently in a graphics-only or
/// `DIRECT_QUEUE_*` layout (so copy-back bracket transitions are never dropped).
pub(crate) struct Behind {
    pub(crate) inline: Option<ID3D12CommandList>,
    pub(crate) on_graphics: Option<crate::host::Small>,
}

/// The list(s) behind submission `number` of `runs` that copy each texture
/// read through a readback buffer that their lists wrote (and each asked
/// for since the last submission) into its buffer (`buffers`), and the
/// readback objects' ranges they wrote (`readbacks`), leaving each texture
/// in the layouts it has. Called once the runs' layouts are applied
/// (`crate::host` `HostList::layouts_submitted`), so each host texture's
/// layouts are those the runs leave it in. The textures it takes to the
/// copy layout and back go into `moved` (by host copy), for the order
/// between the host queues.
pub(crate) fn behind(
    host: &Host,
    runs: &[&HostList],
    number: u64,
    moved: &mut Vec<usize>,
) -> Option<Behind> {
    let last = runs.last()?;
    // The textures read through a buffer that the runs' lists wrote.
    let kept = buffers::written(runs);
    // The readback objects the runs' lists wrote, and the check's compares.
    let buffer_copies = readbacks::copies(host, runs, number);
    if kept.is_empty() && buffer_copies.is_empty() {
        return None;
    }
    let frame = crate::frame::current();
    let compute = last.is_compute();
    let (inline_kept, direct_kept) = split_copyback_by_queue(compute, kept, |item| {
        item.1.layouts().into_iter().map(|(_, layout)| layout).collect()
    });

    let collect_brackets = |items: &[(_, Arc<HostTexture>)], for_compute: bool, moved: &mut Vec<usize>| {
        let mut sources: Vec<&Arc<HostTexture>> = Vec::new();
        for (_, copy) in items {
            if !sources.iter().any(|s| Arc::ptr_eq(s, copy)) {
                sources.push(copy);
            }
        }
        let mut to = Vec::new();
        let mut from = Vec::new();
        for copy in &sources {
            let (there, back) = crate::barriers::bracket_for(copy, crate::barriers::ACCESS_COPY_SOURCE, for_compute);
            if !there.is_empty() {
                moved.push(Arc::as_ptr(copy) as usize);
            }
            to.extend(there);
            from.extend(back);
        }
        (to, from)
    };

    let mut backs = Vec::new();
    let inline = if !inline_kept.is_empty() || !buffer_copies.is_empty() {
        let (to, from) = collect_brackets(&inline_kept, compute, moved);
        let list = last.record_behind(|list| {
            // The textures are live (the runs and the work hold them).
            crate::barriers::record_textures_for(list, &to, compute);
            buffers::record(list, &inline_kept);
            crate::barriers::record_textures_for(list, &from, compute);
            readbacks::record(list, &buffer_copies);
        });
        if list.is_some() {
            readbacks::recorded(last, buffer_copies, frame);
            buffers::sent(&inline_kept, frame);
            backs.extend(inline_kept.into_iter().map(|(k, _)| Back(k, frame)));
        } else {
            buffers::not_recorded(&inline_kept);
            readbacks::not_recorded(&buffer_copies);
        }
        list
    } else {
        None
    };

    let on_graphics = if !direct_kept.is_empty() {
        let (to, from) = collect_brackets(&direct_kept, false, moved);
        let small = host.record_direct_behind(|list| {
            // Recorded on a DIRECT list so graphics-only and DIRECT_QUEUE_*
            // bracket transitions run without dropping barriers.
            crate::barriers::record_textures(list, &to);
            buffers::record(list, &direct_kept);
            crate::barriers::record_textures(list, &from);
        });
        if small.is_some() {
            buffers::sent(&direct_kept, frame);
            backs.extend(direct_kept.into_iter().map(|(k, _)| Back(k, frame)));
        } else {
            buffers::not_recorded(&direct_kept);
        }
        small
    } else {
        None
    };

    if !backs.is_empty() {
        last.defer_texture_backs(backs);
    }
    if inline.is_none() && on_graphics.is_none() {
        return None;
    }
    Some(Behind { inline, on_graphics })
}

/// The copies into textures' readback buffers of a submission that has
/// run: counted (`buffers::ran`); nothing else is done with them.
pub(crate) fn ran(backs: Vec<Back>) {
    for Back(k, sent) in backs {
        buffers::ran(&k, sent);
    }
}

// ----- The check -----

#[cfg(feature = "diagnostics")]
pub mod check {
    use super::{WATER_READS, WATER_UNWRITTEN, add, buffers};

    /// The title reads the readback buffer at `address` (`buffers`): the
    /// water query step's read of its target.
    pub fn read_buffer(address: usize) {
        buffers::judge_read(address);
    }

    /// A water region-map CPU sample begins: the views' count
    /// is at query+12, their addresses at +24 and +120, 32 bytes apart;
    /// each a region map's readback buffer (`buffers`).
    pub fn read_views(query: usize) {
        if query == 0 {
            return;
        }
        // SAFETY: the title's query object, which the sampler reads.
        unsafe {
            let count = (query as *const u8).add(12).cast::<u32>().read_unaligned().min(3) as usize;
            for k in 0..count {
                for at in [24 + 32 * k, 120 + 32 * k] {
                    buffers::judge_read((query as *const u8).add(at).cast::<usize>().read_unaligned());
                }
            }
        }
    }

    /// Which water set a sampler reads.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WaterSet {
        /// The shallow-water composite.
        A = 0,
        /// The compressed height fields' ring (`tex_water_set_b_sample_cpu`).
        B = 1,
    }

    /// A water sampler of the title's CPU reads the targets at `cpus` (one
    /// slot's: set B's ring slot it reads, set A's current and previous
    /// slots), each a readback buffer (`buffers`); `written` is set B's slot
    /// flag (record+0x30 == 1; `None` for set A). Each call is counted;
    /// each target judged (`buffers::judge_read`), unless the title reads
    /// zeros by its own rule.
    pub fn read_water(set: WaterSet, cpus: &[usize], written: Option<bool>) {
        add(WATER_READS + set as usize, 1);
        if written == Some(false) {
            add(WATER_UNWRITTEN, 1);
            return;
        }
        for &cpu in cpus {
            buffers::judge_read(cpu);
        }
    }
}

// ----- The report -----

/// The frame lines (diagnostics; `crate::copystat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<[u64; N]> = Mutex::new([0; N]);
    let ever: [u64; N] = std::array::from_fn(|i| EVER[i].load(Relaxed));
    let d: [u64; N] = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::array::from_fn(|i| ever[i] - last[i]);
        *last = ever;
        d
    };
    let per = |i: usize| d[i] as f64 / frames;
    tracing::debug!(
        "  texture Maps per frame: of a read lock of a texture the host writes or wrote {:.2}: answered with its \
         readback buffer {:.2}, with title memory as the buffer was refused {:.2}, as the lock's offset is not 0 \
         {:.2}; of a read lock of one the title fills and the host never wrote, left alone {:.2}; of a lock that may \
         write {:.2}; not through a lock of tex_lock's, mode not known {:.2}; since the start answered with the \
         buffer {}, refused {}, an offset {}; the Map waits for no copy (0 ms)",
        per(MAP_READ),
        per(MAP_BUFFER),
        per(MAP_REFUSED),
        per(MAP_OFFSET),
        per(MAP_READ_TITLE),
        per(MAP_WRITE),
        per(MAP_NO_LOCK),
        ever[MAP_BUFFER],
        ever[MAP_REFUSED],
        ever[MAP_OFFSET],
    );
    buffers::report(frames);
    readbacks::report(frames);
    tracing::debug!(
        "  copies back checked, the CPU water query's samplers per frame: set B (the height fields' ring) {:.1}, \
         of them of a slot whose written flag is not set {:.2} (zeros by the title's rule); set A (the composite) \
         {:.1}; since the start {} / {}",
        per(WATER_READS + 1),
        per(WATER_UNWRITTEN),
        per(WATER_READS),
        ever[WATER_READS + 1],
        ever[WATER_READS],
    );
}

fn copyback_needs_direct(compute: bool, layouts: &[u32]) -> bool {
    compute && crate::barriers::layouts_need_direct_for_access(layouts, crate::barriers::ACCESS_COPY_SOURCE)
}

fn split_copyback_by_queue<T, F>(compute: bool, kept: Vec<T>, mut layouts_of: F) -> (Vec<T>, Vec<T>)
where
    F: FnMut(&T) -> Vec<u32>,
{
    if !compute {
        return (kept, Vec::new());
    }
    let mut inline_kept = Vec::with_capacity(kept.len());
    let mut direct_kept = Vec::new();
    for item in kept {
        let layouts = layouts_of(&item);
        if copyback_needs_direct(true, &layouts) {
            direct_kept.push(item);
        } else {
            inline_kept.push(item);
        }
    }
    (inline_kept, direct_kept)
}

#[cfg(test)]
mod tests {
    use super::{copyback_needs_direct, split_copyback_by_queue};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS,
        D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_READ, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
        D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ, D3D12_BARRIER_LAYOUT_RENDER_TARGET,
        D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
    };

    #[test]
    fn copyback_routes_graphics_and_direct_queue_layouts_off_compute() {
        let rt = D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32;
        let dsw = D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE.0 as u32;
        let dsr = D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_READ.0 as u32;
        let direct_read = D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ.0 as u32;
        let uav = D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS.0 as u32;
        let compute_uav = D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS.0 as u32;
        let common = D3D12_BARRIER_LAYOUT_COMMON.0 as u32;

        // On COMPUTE submissions, textures in graphics-only or DIRECT_QUEUE_*
        // layouts must route to a DIRECT copy-back list instead of dropping
        // their bracket barriers on COMPUTE.
        assert!(copyback_needs_direct(true, &[rt]));
        assert!(copyback_needs_direct(true, &[dsw]));
        assert!(copyback_needs_direct(true, &[dsr]));
        assert!(copyback_needs_direct(true, &[common, direct_read]));

        // Compute-valid layouts stay inline on COMPUTE, and DIRECT submissions
        // are already on DIRECT.
        assert!(!copyback_needs_direct(true, &[uav]));
        assert!(!copyback_needs_direct(true, &[compute_uav]));
        assert!(!copyback_needs_direct(true, &[common]));
        assert!(!copyback_needs_direct(false, &[rt]));
        assert!(!copyback_needs_direct(false, &[dsw]));
    }

    #[test]
    fn copyback_skips_layout_queries_on_direct_submissions() {
        let rt = D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32;
        let uav = D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS.0 as u32;

        let mut layout_queries = 0usize;
        let (inline, direct) = split_copyback_by_queue(false, vec![1u32, 2u32], |_| {
            layout_queries += 1;
            vec![rt]
        });
        assert_eq!(layout_queries, 0, "DIRECT copyback must not query texture layouts()");
        assert_eq!(inline, vec![1, 2]);
        assert!(direct.is_empty());

        let mut compute_queries = 0usize;
        let (inline_c, direct_c) = split_copyback_by_queue(true, vec![(1u32, uav), (2u32, rt)], |&(_, layout)| {
            compute_queries += 1;
            vec![layout]
        });
        assert_eq!(compute_queries, 2);
        assert_eq!(inline_c, vec![(1, uav)]);
        assert_eq!(direct_c, vec![(2, rt)]);
    }
}
