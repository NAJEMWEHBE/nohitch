//! The title's barrier groups and the layer's own waits on host lists.
//!
//! The title records its orderings as barrier groups only (`BarrierX`,
//! `crate::list` `barrier_groups`): PC `D3D12_BARRIER_GROUP`s of buffer and
//! texture barriers, the values PC sync, access and layout constants.
//! Each call goes to the host as one `Barrier` call: its buffer
//! entries as global barriers, one per entry with its four values
//! unchanged (those that order nothing on the host, SyncBefore or
//! SyncAfter NONE, are dropped), and its texture entries as texture
//! barriers on the host textures ([`Read::texture`]). A buffer barrier's
//! resource has no host counterpart: a title buffer's bytes are served by
//! whichever host buffer holds their address (its host copy,
//! `crate::shadow`; the graphics heap's one buffer, `crate::heapfeed`; a
//! piece's buffer, `crate::pieces`), so no one host
//! resource stands for it. The layer's own waits become global barriers
//! that name what follows them ([`Wait`]).
//!
//! # Textures
//!
//! A title texture's host texture is in the layout the title's records
//! state, subresource by subresource, at every point of the order in which
//! the lists are submitted. The title makes that true by itself: it creates
//! the texture with its initial layout (the host texture is made in it,
//! `crate::resource` `hosted`, at its first use or at the first barrier
//! that names it, so that none is recorded without it), records a barrier
//! wherever a use needs another layout, and states a list's first use of a
//! texture in a list of its own that it submits ahead.
//! The layer changes no title texture's
//! layout for a use that mirrors a title command (a draw's targets, a
//! table's views, a copy, a clear, a resolve): the title recorded the
//! layout each needs. A host texture named by enhanced barriers is named by
//! no legacy `ResourceBarrier` (the specification allows the two on one
//! texture only through the common state): a legacy transition of the
//! title's is recorded as the texture barrier it stands for
//! ([`title_transition`]), its other legacy barriers of a texture name no
//! resource (`crate::list` `host_barrier`). The layer's own textures (a
//! depth texture's twins, an object at a loaded handle,
//! `crate::resource::HostTexture::rest`) keep legacy states, and an entry
//! of the title's that names one is not passed.
//!
//! An entry is translated by itself, so the layout before one entry is the
//! layout after the entry before it without the layer keeping any
//! ([`side_with_copy_promotion`]):
//! - SHADER_RESOURCE becomes GENERIC_READ, and an access SHADER_RESOURCE
//!   in a read layout also has COPY_SOURCE, its sync COPY: a texture the
//!   title's shaders read is one the layer's copies read too (frame
//!   generation's copies of the upscaler's inputs, a cast view's copy),
//!   with no barrier of the layer's. A list cannot bracket such a read: it
//!   does not know the layout a texture has at its start.
//! - Layout 31, the back buffer handed to the display (state 22), becomes
//!   the common layout with any access: the layer reads the frame from it
//!   there (`crate::host` `present`).
//! - UNORDERED_ACCESS on a depth texture becomes the common layout with
//!   any access. The host gives a depth texture no unordered access: the
//!   shaders write its colour twin (`crate::resource::Twin`), and the
//!   common layout holds the reads and writes of the copies between the
//!   two, which stand at these entries: behind one that enters the layout
//!   the depth texture is copied to the twin, ahead of one that leaves it
//!   the twin to the depth texture ([`Read::twins`]). The entry's sync
//!   and access are also passed as a global barrier, which orders the
//!   twin's writes and reads: the texture barrier does not name the twin.
//! - Everything else, the subresource range and the flags, is the title's.
//!
//! What the layer records of its own on a title texture outside these: at
//! a submission, ahead of or behind its lists (uploads, the copy back of
//! written textures, the capture, the present), bracketed from and to the
//! layout each subresource has there ([`bracket`]), which each list's
//! entries are applied to when the list is submitted
//! (`crate::host::HostList::layouts_submitted`).
//!
//! An indirect record is ordered before its fetch by the title's barriers
//! alone, passed through, wherever they stand on the one host queue, and by
//! its waits for memory values, which need no barrier: the write a queue
//! waits for ends its `ExecuteCommandLists` call
//! (`crate::host::Host::send_groups`), the waiter's list is sent after it,
//! and D3D12 finishes and flushes a call's work at its completion
//! (DirectX-Specs `D3D12EnhancedBarriers.md`). The layer orders only what it
//! writes itself, the clamp's scratch ([`Wait::ClampAfter`]).
//!
//! With diagnostics each call and each wait of the layer's own is a line of
//! the frame dump's ops file, and the diagnostics report counts them.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_CONSTANT_BUFFER, D3D12_BARRIER_ACCESS_COPY_DEST,
    D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ,
    D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE, D3D12_BARRIER_ACCESS_INDEX_BUFFER,
    D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT, D3D12_BARRIER_ACCESS_NO_ACCESS,
    D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
    D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE, D3D12_BARRIER_ACCESS_RENDER_TARGET,
    D3D12_BARRIER_ACCESS_RESOLVE_DEST, D3D12_BARRIER_ACCESS_RESOLVE_SOURCE,
    D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE,
    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_VERTEX_BUFFER, D3D12_BARRIER_GROUP,
    D3D12_BARRIER_GROUP_0, D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COMMON,
    D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_DEST, D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_SOURCE,
    D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_GENERIC_READ, D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_SHADER_RESOURCE,
    D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_COPY_DEST,
    D3D12_BARRIER_LAYOUT_COPY_SOURCE, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_READ,
    D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON,
    D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_DEST, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_SOURCE,
    D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE,
    D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_GENERIC_READ,
    D3D12_BARRIER_LAYOUT_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RESOLVE_DEST,
    D3D12_BARRIER_LAYOUT_RESOLVE_SOURCE, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
    D3D12_BARRIER_LAYOUT_SHADING_RATE_SOURCE, D3D12_BARRIER_LAYOUT_UNDEFINED,
    D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL_SHADING,
    D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE, D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
    D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COPY,
    D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE, D3D12_BARRIER_SYNC_DEPTH_STENCIL,
    D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO,
    D3D12_BARRIER_SYNC_EXECUTE_INDIRECT, D3D12_BARRIER_SYNC_INDEX_INPUT, D3D12_BARRIER_SYNC_NONE,
    D3D12_BARRIER_SYNC_NON_PIXEL_SHADING, D3D12_BARRIER_SYNC_PIXEL_SHADING, D3D12_BARRIER_SYNC_RAYTRACING,
    D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_SYNC_RESOLVE, D3D12_BARRIER_SYNC_SPLIT,
    D3D12_BARRIER_SYNC_VERTEX_SHADING, D3D12_BARRIER_TYPE_GLOBAL, D3D12_BARRIER_TYPE_TEXTURE,
    D3D12_GLOBAL_BARRIER, D3D12_TEXTURE_BARRIER, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7,
    ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;

// D3D12_BARRIER_SYNC bits (derived directly from Windows SDK constants).
pub(crate) const SYNC_NONE: u32 = D3D12_BARRIER_SYNC_NONE.0 as u32;
pub(crate) const SYNC_ALL: u32 = D3D12_BARRIER_SYNC_ALL.0 as u32;
const SYNC_INDEX_INPUT: u32 = D3D12_BARRIER_SYNC_INDEX_INPUT.0 as u32;
const SYNC_VERTEX_SHADING: u32 = D3D12_BARRIER_SYNC_VERTEX_SHADING.0 as u32;
const SYNC_PIXEL_SHADING: u32 = D3D12_BARRIER_SYNC_PIXEL_SHADING.0 as u32;
const SYNC_DEPTH_STENCIL: u32 = D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 as u32;
const SYNC_RENDER_TARGET: u32 = D3D12_BARRIER_SYNC_RENDER_TARGET.0 as u32;
const SYNC_COMPUTE_SHADING: u32 = D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32;
pub(crate) const SYNC_COPY: u32 = D3D12_BARRIER_SYNC_COPY.0 as u32;
const SYNC_RESOLVE: u32 = D3D12_BARRIER_SYNC_RESOLVE.0 as u32;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0 as u32;
pub(crate) const SYNC_ALL_SHADING: u32 = D3D12_BARRIER_SYNC_ALL_SHADING.0 as u32;
const SYNC_RAYTRACING: u32 = D3D12_BARRIER_SYNC_RAYTRACING.0 as u32;
const SYNC_NON_PIXEL_SHADING: u32 = D3D12_BARRIER_SYNC_NON_PIXEL_SHADING.0 as u32;
const SYNC_EMIT_RTAS_POSTBUILD_INFO: u32 = D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO.0 as u32;
const SYNC_CLEAR_UAV: u32 = D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0 as u32;
const SYNC_BUILD_RTAS: u32 = D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
const SYNC_COPY_RTAS: u32 = D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
const SYNC_SPLIT: u32 = D3D12_BARRIER_SYNC_SPLIT.0 as u32;
/// `D3D12_BARRIER_SYNC` bits valid on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list.
const COMPUTE_VALID_SYNC: u32 = SYNC_NONE
    | SYNC_ALL
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_COPY
    | SYNC_EXECUTE_INDIRECT
    | SYNC_EMIT_RTAS_POSTBUILD_INFO
    | SYNC_CLEAR_UAV
    | SYNC_BUILD_RTAS
    | SYNC_COPY_RTAS
    | SYNC_SPLIT;
// D3D12_BARRIER_ACCESS bits (derived directly from Windows SDK constants).
pub(crate) const ACCESS_COMMON: u32 = D3D12_BARRIER_ACCESS_COMMON.0 as u32;
const ACCESS_VERTEX_BUFFER: u32 = D3D12_BARRIER_ACCESS_VERTEX_BUFFER.0 as u32;
const ACCESS_CONSTANT_BUFFER: u32 = D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0 as u32;
const ACCESS_INDEX_BUFFER: u32 = D3D12_BARRIER_ACCESS_INDEX_BUFFER.0 as u32;
const ACCESS_RENDER_TARGET: u32 = D3D12_BARRIER_ACCESS_RENDER_TARGET.0 as u32;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE.0 as u32;
const ACCESS_DEPTH_STENCIL_READ: u32 = D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0 as u32;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 as u32;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0 as u32;
pub(crate) const ACCESS_COPY_DEST: u32 = D3D12_BARRIER_ACCESS_COPY_DEST.0 as u32;
pub(crate) const ACCESS_COPY_SOURCE: u32 = D3D12_BARRIER_ACCESS_COPY_SOURCE.0 as u32;
const ACCESS_RESOLVE_DEST: u32 = D3D12_BARRIER_ACCESS_RESOLVE_DEST.0 as u32;
const ACCESS_RESOLVE_SOURCE: u32 = D3D12_BARRIER_ACCESS_RESOLVE_SOURCE.0 as u32;
const ACCESS_RTAS_READ: u32 = D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0 as u32;
const ACCESS_RTAS_WRITE: u32 = D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0 as u32;
const ACCESS_SHADING_RATE_SOURCE: u32 = D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE.0 as u32;
const ACCESS_NO_ACCESS: u32 = D3D12_BARRIER_ACCESS_NO_ACCESS.0 as u32;
/// `D3D12_BARRIER_ACCESS` bit flags (excluding the exclusive `ACCESS_NO_ACCESS`
/// sentinel) valid on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list.
const COMPUTE_VALID_ACCESS_BITS: u32 = ACCESS_CONSTANT_BUFFER
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_SHADER_RESOURCE
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_DEST
    | ACCESS_COPY_SOURCE
    | ACCESS_RTAS_READ
    | ACCESS_RTAS_WRITE;
// D3D12_BARRIER_LAYOUT values (derived directly from Windows SDK constants);
// 31 is the console's for a back buffer handed to the display.
pub(crate) const LAYOUT_UNDEFINED: u32 = D3D12_BARRIER_LAYOUT_UNDEFINED.0 as u32;
pub(crate) const LAYOUT_COMMON: u32 = D3D12_BARRIER_LAYOUT_COMMON.0 as u32;
const LAYOUT_GENERIC_READ: u32 = D3D12_BARRIER_LAYOUT_GENERIC_READ.0 as u32;
const LAYOUT_RENDER_TARGET: u32 = D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS.0 as u32;
const LAYOUT_DEPTH_STENCIL_WRITE: u32 = D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE.0 as u32;
const LAYOUT_DEPTH_STENCIL_READ: u32 = D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_READ.0 as u32;
const LAYOUT_SHADER_RESOURCE: u32 = D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = D3D12_BARRIER_LAYOUT_COPY_SOURCE.0 as u32;
pub(crate) const LAYOUT_COPY_DEST: u32 = D3D12_BARRIER_LAYOUT_COPY_DEST.0 as u32;
const LAYOUT_RESOLVE_SOURCE: u32 = D3D12_BARRIER_LAYOUT_RESOLVE_SOURCE.0 as u32;
const LAYOUT_RESOLVE_DEST: u32 = D3D12_BARRIER_LAYOUT_RESOLVE_DEST.0 as u32;
const LAYOUT_SHADING_RATE_SOURCE: u32 = D3D12_BARRIER_LAYOUT_SHADING_RATE_SOURCE.0 as u32;
const LAYOUT_DIRECT_COMMON: u32 = D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON.0 as u32;
const LAYOUT_DIRECT_GENERIC_READ: u32 = D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ.0 as u32;
const LAYOUT_DIRECT_UNORDERED_ACCESS: u32 = D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS.0 as u32;
const LAYOUT_DIRECT_SHADER_RESOURCE: u32 = D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE.0 as u32;
const LAYOUT_DIRECT_COPY_SOURCE: u32 = D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_SOURCE.0 as u32;
const LAYOUT_DIRECT_COPY_DEST: u32 = D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_DEST.0 as u32;
const LAYOUT_COMPUTE_COMMON: u32 = D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COMMON.0 as u32;
const LAYOUT_COMPUTE_GENERIC_READ: u32 = D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_GENERIC_READ.0 as u32;
const LAYOUT_COMPUTE_UNORDERED_ACCESS: u32 = D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS.0 as u32;
const LAYOUT_COMPUTE_SHADER_RESOURCE: u32 = D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_SHADER_RESOURCE.0 as u32;
const LAYOUT_COMPUTE_COPY_SOURCE: u32 = D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_SOURCE.0 as u32;
const LAYOUT_COMPUTE_COPY_DEST: u32 = D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_DEST.0 as u32;
const LAYOUT_DISPLAYED: u32 = 31;

/// Strictly read-only `D3D12_BARRIER_ACCESS` bits. Any access value containing
/// bits outside this mask (including write accesses, `ACCESS_COMMON == 0`, or
/// `ACCESS_NO_ACCESS`) is treated conservatively as non-read-only.
const READ_ONLY_ACCESS_MASK: u32 = ACCESS_VERTEX_BUFFER
    | ACCESS_CONSTANT_BUFFER
    | ACCESS_INDEX_BUFFER
    | ACCESS_DEPTH_STENCIL_READ
    | ACCESS_SHADER_RESOURCE
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_SOURCE
    | ACCESS_RESOLVE_SOURCE
    | ACCESS_RTAS_READ
    | ACCESS_SHADING_RATE_SOURCE;

/// The sync bits the title's sync mapping gives (the title's global barrier
/// ORs pending ones): ALL,
/// INDEX_INPUT, VERTEX_SHADING, PIXEL_SHADING, DEPTH_STENCIL, RENDER_TARGET,
/// COMPUTE_SHADING, COPY, RESOLVE, EXECUTE_INDIRECT, ALL_SHADING.
const SYNC_IMAGE: u32 = SYNC_ALL
    | SYNC_INDEX_INPUT
    | SYNC_VERTEX_SHADING
    | SYNC_PIXEL_SHADING
    | SYNC_DEPTH_STENCIL
    | SYNC_RENDER_TARGET
    | SYNC_COMPUTE_SHADING
    | SYNC_COPY
    | SYNC_RESOLVE
    | SYNC_EXECUTE_INDIRECT
    | SYNC_ALL_SHADING;
/// The access bits its access mapping gives; NO_ACCESS only alone.
const ACCESS_IMAGE: u32 = ACCESS_VERTEX_BUFFER
    | ACCESS_CONSTANT_BUFFER
    | ACCESS_INDEX_BUFFER
    | ACCESS_RENDER_TARGET
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_DEPTH_STENCIL_WRITE
    | ACCESS_DEPTH_STENCIL_READ
    | ACCESS_SHADER_RESOURCE
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_DEST
    | ACCESS_COPY_SOURCE
    | ACCESS_RESOLVE_DEST
    | ACCESS_RESOLVE_SOURCE
    | ACCESS_SHADING_RATE_SOURCE;

/// The accesses each texture layout allows, for the layouts no other
/// contains (the specification's "Layout Access Compatibility", a direct
/// queue's): COMMON (SHADER_RESOURCE, COPY_DEST, COPY_SOURCE,
/// UNORDERED_ACCESS), GENERIC_READ (SHADER_RESOURCE, COPY_SOURCE,
/// DEPTH_STENCIL_READ, RESOLVE_SOURCE, SHADING_RATE_SOURCE), RENDER_TARGET,
/// DEPTH_STENCIL_WRITE (with DEPTH_STENCIL_READ), RESOLVE_DEST. The other
/// access bits are a buffer's, which has no layout.
const LAYOUTS: [u32; 5] = [
    ACCESS_SHADER_RESOURCE | ACCESS_COPY_DEST | ACCESS_COPY_SOURCE | ACCESS_UNORDERED_ACCESS,
    ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE | ACCESS_DEPTH_STENCIL_READ | ACCESS_RESOLVE_SOURCE | ACCESS_SHADING_RATE_SOURCE,
    ACCESS_RENDER_TARGET,
    ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ,
    ACCESS_RESOLVE_DEST,
];

/// The most groups a title call has (its batch holds 256), and records of
/// one kind (1,024).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

const GROUP_TEXTURE: u32 = 1;
const GROUP_BUFFER: u32 = 2;

/// `D3D12_BARRIER_GROUP` as the title builds it.
#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}

/// `D3D12_BUFFER_BARRIER`.
#[repr(C)]
struct BufferRecord {
    sync: [u32; 2],
    access: [u32; 2],
    resource: usize,
    offset: u64,
    size: u64,
}

/// `D3D12_TEXTURE_BARRIER`, with its `D3D12_BARRIER_SUBRESOURCE_RANGE`
/// (first mip, mips, first slice, slices, first plane, planes).
#[repr(C)]
struct TextureRecord {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}
/// A texture barrier's first mip level when it names every subresource.
const ALL_SUBRESOURCES: u32 = u32::MAX;
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

/// A texture barrier on a host texture (`D3D12_TEXTURE_BARRIER`'s layout):
/// sync, access and layout before and after, the texture (borrowed: whoever
/// records the barrier holds it), the subresource range (an index with no
/// mip count, all of them for `u32::MAX`; or first mip, mips, first slice,
/// slices, first plane, planes) and the flags (1: discard).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    flags: u32,
}

/// Every subresource of a texture, as a barrier's range.
pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

/// The title layouts in which the title writes a texture (target,
/// unordered access, depth write, copy and resolve destination, and the direct
/// and compute queues' write layouts): a list whose entry takes a texture to
/// one names it as written for the order between the host queues
/// (`crate::host::HostList::stated`).
fn written_layout(layout: u32) -> bool {
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23 | 26 | 29)
}

/// Normalizes a `D3D12_BARRIER_SYNC` mask so `SYNC_ALL` is never combined
/// with redundant stage bits (which D3D12 Enhanced Barriers validation rejects).
#[inline]
const fn normalize_sync(sync: u32) -> u32 {
    if sync & SYNC_ALL != 0 { SYNC_ALL } else { sync }
}

/// Whether `access` contains only strictly read-only `D3D12_BARRIER_ACCESS` bits
/// (not `ACCESS_COMMON == 0`, not `ACCESS_NO_ACCESS`, and no write bit).
#[inline]
const fn is_read_only_access(access: u32) -> bool {
    access != ACCESS_COMMON && access != ACCESS_NO_ACCESS && (access & !READ_ONLY_ACCESS_MASK) == 0
}

/// Whether `layout` is an unordered-access layout mirrored by a depth texture's
/// colour twin (`LAYOUT_UNORDERED_ACCESS`, `LAYOUT_DIRECT_UNORDERED_ACCESS`, or
/// `LAYOUT_COMPUTE_UNORDERED_ACCESS`, matching [`host_layout`] and
/// [`side_with_copy_promotion`]).
#[inline]
const fn is_unordered_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | LAYOUT_COMPUTE_UNORDERED_ACCESS
    )
}

/// Direction of the depth-texture colour-twin copy for a title texture barrier
/// transitioning `[from, to]`:
/// - `Some(true)`: entering unordered access (copy depth -> colour twin after barrier);
/// - `Some(false)`: leaving unordered access (copy colour twin -> depth before barrier);
/// - `None`: staying within unordered access, crossing `UNDEFINED`, or unrelated layouts.
#[inline]
const fn twin_copy_direction(from: u32, to: u32) -> Option<bool> {
    if is_unordered_layout(to) && !is_unordered_layout(from) && from != LAYOUT_UNDEFINED {
        Some(true)
    } else if is_unordered_layout(from) && !is_unordered_layout(to) && to != LAYOUT_UNDEFINED {
        Some(false)
    } else {
        None
    }
}

/// Direction of the depth-texture colour-twin copy for a title texture barrier
/// transitioning `layout = [from, to]` with `sync = [before, after]`:
/// - `Some(true)` (`twin_in`, recorded after the barrier): only when `sync[1]`
///   does not contain `SYNC_SPLIT`, so the depth texture is fully transitioned
///   (non-split or split end) and not mid-split-barrier;
/// - `Some(false)` (`twin_out`, recorded before the barrier): only when
///   `sync[0]` does not contain `SYNC_SPLIT`, so the depth texture is still in
///   `LAYOUT_COMMON` (non-split or split begin) and not mid-split-barrier;
/// - `None`: no copy (mid-split half, staying in UAV, crossing `UNDEFINED`, or
///   unrelated layouts).
#[inline]
const fn twin_copy_for_barrier(layout: [u32; 2], sync: [u32; 2]) -> Option<bool> {
    match twin_copy_direction(layout[0], layout[1]) {
        Some(true) if sync[1] & SYNC_SPLIT == 0 => Some(true),
        Some(false) if sync[0] & SYNC_SPLIT == 0 => Some(false),
        _ => None,
    }
}

/// The host layout corresponding to a title texture layout.
#[inline]
const fn host_layout(layout: u32, depth_unordered: bool) -> u32 {
    match layout {
        LAYOUT_DISPLAYED => LAYOUT_COMMON,
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | LAYOUT_COMPUTE_UNORDERED_ACCESS
            if depth_unordered =>
        {
            LAYOUT_COMMON
        }
        LAYOUT_SHADER_RESOURCE => LAYOUT_GENERIC_READ,
        LAYOUT_COMPUTE_SHADER_RESOURCE => LAYOUT_COMPUTE_GENERIC_READ,
        _ => layout,
    }
}

/// Whether `layout` is one of the six `D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_*`
/// layouts (24..=29), which are forbidden on `D3D12_COMMAND_LIST_TYPE_DIRECT`
/// command lists.
#[inline]
pub(crate) const fn is_compute_queue_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_COMPUTE_COMMON
            | LAYOUT_COMPUTE_GENERIC_READ
            | LAYOUT_COMPUTE_UNORDERED_ACCESS
            | LAYOUT_COMPUTE_SHADER_RESOURCE
            | LAYOUT_COMPUTE_COPY_SOURCE
            | LAYOUT_COMPUTE_COPY_DEST
    )
}

/// Maps any `D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_*` layout (24..=29) to its
/// legal equivalent for `D3D12_COMMAND_LIST_TYPE_DIRECT` lists; all other
/// layouts are returned unchanged.
///
/// `LAYOUT_COMPUTE_COMMON` (24) maps to `LAYOUT_DIRECT_COMMON` (18) rather than
/// queue-agnostic `LAYOUT_COMMON` (0), because `LAYOUT_COMPUTE_COMMON` and
/// `LAYOUT_DIRECT_COMMON` share the exact same allowed access mask
/// (`SHADER_RESOURCE | UNORDERED_ACCESS | COPY_SOURCE | COPY_DEST`), whereas
/// `LAYOUT_COMMON` forbids `ACCESS_UNORDERED_ACCESS` and would require
/// stripping UAV access (leaving UAV-only sync bits invalid or dropping UAV
/// cache flushes). `LAYOUT_COMPUTE_SHADER_RESOURCE` (27) maps to
/// `LAYOUT_GENERIC_READ` (1), matching [`host_layout`] for `SHADER_RESOURCE` so
/// host layout tracking and copy-source visibility stay consistent on `DIRECT`.
#[inline]
pub(crate) const fn direct_safe_layout(layout: u32) -> u32 {
    match layout {
        LAYOUT_COMPUTE_COMMON => LAYOUT_DIRECT_COMMON,
        LAYOUT_COMPUTE_GENERIC_READ | LAYOUT_COMPUTE_SHADER_RESOURCE => LAYOUT_GENERIC_READ,
        LAYOUT_COMPUTE_UNORDERED_ACCESS => LAYOUT_UNORDERED_ACCESS,
        LAYOUT_COMPUTE_COPY_SOURCE => LAYOUT_COPY_SOURCE,
        LAYOUT_COMPUTE_COPY_DEST => LAYOUT_COPY_DEST,
        _ => layout,
    }
}

/// Sanitizes a `Texture` barrier for a `D3D12_COMMAND_LIST_TYPE_DIRECT` command
/// list so no `COMPUTE_QUEUE_*` layout ever reaches `ID3D12GraphicsCommandList7::Barrier`.
/// Mapping `LAYOUT_COMPUTE_COMMON` -> `LAYOUT_DIRECT_COMMON` preserves every
/// legal `SRV | UAV | COPY_SOURCE | COPY_DEST` access mask and paired sync bit
/// without stripping.
#[inline]
pub(crate) fn sanitize_texture_for_direct(mut t: Texture) -> Texture {
    t.layout[0] = direct_safe_layout(t.layout[0]);
    t.layout[1] = direct_safe_layout(t.layout[1]);
    t
}

/// One side of a title texture entry on the host: the layout, access and
/// sync of the title's `(layout, access, sync)` (the module's notes say why
/// each). `depth_unordered`: the texture is a depth texture the title also
/// asks unordered access for. `promote_copy`: whether shader-read layouts also
/// add `SYNC_COPY | ACCESS_COPY_SOURCE` for unbracketed layer copies.
fn side_with_copy_promotion(
    layout: u32,
    access: u32,
    sync: u32,
    depth_unordered: bool,
    promote_copy: bool,
) -> (u32, u32, u32) {
    let sync = normalize_sync(sync);
    // (ALL names every stage: no other bit goes with it. NONE goes with no
    // access. SPLIT is exclusive and cannot be combined with any other bit.)
    let with_copy = |sync: u32| {
        if sync == SYNC_ALL || sync == SYNC_NONE || sync & SYNC_SPLIT != 0 {
            sync
        } else {
            sync | SYNC_COPY
        }
    };
    match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | LAYOUT_COMPUTE_UNORDERED_ACCESS
            if depth_unordered =>
        {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else if sync & SYNC_CLEAR_UAV != 0 {
                // Retail D3D12 rejects ACCESS_COMMON paired with SYNC_CLEAR_UAV
                // (see `widen_compute_sync_for_access`); widen to SYNC_ALL so
                // clear-UAV and twin-copy ordering are both preserved.
                (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_SHADER_RESOURCE
        | LAYOUT_GENERIC_READ
        | LAYOUT_DIRECT_GENERIC_READ
        | LAYOUT_COMPUTE_SHADER_RESOURCE
        | LAYOUT_COMPUTE_GENERIC_READ => {
            let layout = host_layout(layout, depth_unordered);
            if promote_copy && access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
            } else {
                (layout, access, sync)
            }
        }
        _ => (layout, access, sync),
    }
}

/// Translates both sides `(before, after)` of a title texture barrier onto host
/// D3D12 Enhanced Barrier values.
///
/// `compute`: whether `same_host_layout` compares `COMPUTE` host layouts
/// (`true`, where `COMPUTE_QUEUE_GENERIC_READ` and `GENERIC_READ` remain
/// distinct layouts) or their `DIRECT`-sanitized equivalents (`false`, where
/// both sanitize to `GENERIC_READ`).
///
/// ## Copy-visibility invariant & sync narrowing
/// The layer performs unbracketed `CopyResource` reads on shader-readable title
/// textures (frame-generation depth/MV copies in `crate::dlssfg`, format-cast
/// alias copies in `crate::texture`). Consequently:
/// - **Write -> Read**, **Read -> Write**, `UNDEFINED`/`COMMON` transitions,
///   **layout-changing** transitions (e.g. `DEPTH_STENCIL_READ -> SHADER_RESOURCE`),
///   `flags != 0`, `depth_unordered` twin copies, or transitions already naming a
///   copy stage MUST promote shader-read sides with `SYNC_COPY | ACCESS_COPY_SOURCE`
///   to prevent RAW/WAR hazards and layout-transition races.
/// - **Same-host-layout Read-Only -> Read-Only** transitions where **both**
///   sides already include `ACCESS_SHADER_RESOURCE` (e.g. `SHADER_RESOURCE` ->
///   `SHADER_RESOURCE`, `SHADER_RESOURCE` -> `GENERIC_READ`, or
///   `DIRECT_GENERIC_READ (DSR | SR)` -> `DIRECT_GENERIC_READ (SR)`) with
///   `flags == 0`, `!depth_unordered`, strictly read-only accesses on both
///   sides, and neither side naming `SYNC_COPY` or `ACCESS_COPY_SOURCE` skip
///   `SYNC_COPY | ACCESS_COPY_SOURCE` promotion: the prior barrier that
///   entered `ACCESS_SHADER_RESOURCE` already exposed the data to copies, no
///   layout transition or write occurs here, and the eventual barrier leaving
///   `ACCESS_SHADER_RESOURCE` will drain any copy reads.
/// - Transitions that **add** `ACCESS_SHADER_RESOURCE` on `after` without
///   `before` already holding it (e.g. `DIRECT_GENERIC_READ (DSR)` ->
///   `DIRECT_GENERIC_READ (DSR | SR)`) MUST still promote `after` with
///   `SYNC_COPY | ACCESS_COPY_SOURCE`, because the earlier write -> DSR barrier
///   did not promote copy access; likewise dropping `ACCESS_SHADER_RESOURCE`
///   (`DSR | SR -> DSR`) promotes `before` so in-flight copies drain before a
///   later `DSR -> DSW` write.
pub(crate) fn map_texture_sides_for(
    layout: [u32; 2],
    access: [u32; 2],
    sync: [u32; 2],
    flags: u32,
    depth_unordered: bool,
    compute: bool,
) -> [(u32, u32, u32); 2] {
    let effective = |l: u32| {
        let host = host_layout(l, depth_unordered);
        if compute { host } else { direct_safe_layout(host) }
    };
    let same_host_layout = effective(layout[0]) == effective(layout[1]);
    let both_read_only = is_read_only_access(access[0]) && is_read_only_access(access[1]);
    let both_shader_read = (access[0] & ACCESS_SHADER_RESOURCE != 0) && (access[1] & ACCESS_SHADER_RESOURCE != 0);
    let involves_copy = ((sync[0] | sync[1]) & SYNC_COPY != 0) || ((access[0] | access[1]) & ACCESS_COPY_SOURCE != 0);
    let promote_copy = !(same_host_layout
        && both_read_only
        && both_shader_read
        && flags == 0
        && !depth_unordered
        && !involves_copy);
    [0, 1].map(|i| side_with_copy_promotion(layout[i], access[i], sync[i], depth_unordered, promote_copy))
}

#[cfg(test)]
pub(crate) fn map_texture_sides(
    layout: [u32; 2],
    access: [u32; 2],
    sync: [u32; 2],
    flags: u32,
    depth_unordered: bool,
) -> [(u32, u32, u32); 2] {
    map_texture_sides_for(layout, access, sync, flags, depth_unordered, false)
}

/// Pure selection of the initial host texture layout for `made_in`, mapping
/// `COMPUTE_QUEUE_*` layouts to queue-agnostic equivalents whenever the true
/// `COMPUTE` queue is off (default).
pub(crate) fn made_in_for(layout: u32, depth_unordered: bool, compute_is_compute: bool) -> u32 {
    let layout = match host_layout(layout, depth_unordered) {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    };
    if compute_is_compute { layout } else { direct_safe_layout(layout) }
}

/// The layout a title texture's host texture is made in for the layout the
/// title creates it with ([`host_layout`]; a texture the title creates in no
/// layout, a member of its alias pool, in the common one: the first
/// barrier that names it leaves UNDEFINED, which any layout may be left
/// as).
pub(crate) fn made_in(layout: u32, depth_unordered: bool) -> u32 {
    made_in_for(layout, depth_unordered, crate::queues::compute_is_compute())
}

/// A legacy resource state the title creates a texture in, as the layout
/// the enhanced barriers specification gives a texture created in it.
pub(crate) fn state_layout(state: u32) -> u32 {
    match crate::host::texture_state(state) {
        0 => LAYOUT_COMMON,
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x20 => LAYOUT_DEPTH_STENCIL_READ,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        0x400 => LAYOUT_COPY_DEST,
        0x800 => LAYOUT_COPY_SOURCE,
        0x1000 => LAYOUT_RESOLVE_DEST,
        0x2000 => LAYOUT_RESOLVE_SOURCE,
        0x100_0000 => LAYOUT_SHADING_RATE_SOURCE,
        // Several read states together: with the depth read, the direct
        // queue's (every host queue is one), which holds it.
        state if state & 0x20 != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

/// Whether `layout` is valid on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command
/// list under D3D12 Enhanced Barriers (`UNDEFINED`, queue-agnostic common/read/
/// UAV/SRV/copy layouts, and `COMPUTE_QUEUE_*` layouts). Every graphics-only
/// layout (`RENDER_TARGET`, `DEPTH_STENCIL_*`, `RESOLVE_*`,
/// `SHADING_RATE_SOURCE`) and every `DIRECT_QUEUE_*` layout returns `false`.
pub(crate) fn is_compute_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_UNDEFINED
            | LAYOUT_COMMON
            | LAYOUT_GENERIC_READ
            | LAYOUT_UNORDERED_ACCESS
            | LAYOUT_SHADER_RESOURCE
            | LAYOUT_COPY_SOURCE
            | LAYOUT_COPY_DEST
            | LAYOUT_COMPUTE_COMMON
            | LAYOUT_COMPUTE_GENERIC_READ
            | LAYOUT_COMPUTE_UNORDERED_ACCESS
            | LAYOUT_COMPUTE_SHADER_RESOURCE
            | LAYOUT_COMPUTE_COPY_SOURCE
            | LAYOUT_COMPUTE_COPY_DEST
    )
}

/// Whether a texture in host layout `layout` may be used with `access`
/// (one of COPY_SOURCE, COPY_DEST, SHADER_RESOURCE) with no change of
/// layout on a `COMPUTE` (`compute == true`) or `DIRECT` (`compute == false`)
/// command list, by the D3D12 Enhanced Barriers compatibility table.
fn holds_for(layout: u32, access: u32, compute: bool) -> bool {
    if compute {
        match access {
            ACCESS_SHADER_RESOURCE => matches!(
                layout,
                LAYOUT_COMMON
                    | LAYOUT_GENERIC_READ
                    | LAYOUT_SHADER_RESOURCE
                    | LAYOUT_COMPUTE_COMMON
                    | LAYOUT_COMPUTE_GENERIC_READ
                    | LAYOUT_COMPUTE_SHADER_RESOURCE
            ),
            ACCESS_COPY_SOURCE => matches!(
                layout,
                LAYOUT_COMMON
                    | LAYOUT_GENERIC_READ
                    | LAYOUT_COPY_SOURCE
                    | LAYOUT_COMPUTE_COMMON
                    | LAYOUT_COMPUTE_GENERIC_READ
                    | LAYOUT_COMPUTE_COPY_SOURCE
            ),
            ACCESS_COPY_DEST => matches!(
                layout,
                LAYOUT_COMMON | LAYOUT_COPY_DEST | LAYOUT_COMPUTE_COMMON | LAYOUT_COMPUTE_COPY_DEST
            ),
            _ => false,
        }
    } else {
        match access {
            ACCESS_SHADER_RESOURCE => matches!(
                layout,
                LAYOUT_COMMON
                    | LAYOUT_GENERIC_READ
                    | LAYOUT_SHADER_RESOURCE
                    | LAYOUT_DIRECT_COMMON
                    | LAYOUT_DIRECT_GENERIC_READ
                    | LAYOUT_DIRECT_SHADER_RESOURCE
            ),
            ACCESS_COPY_SOURCE => matches!(
                layout,
                LAYOUT_COMMON
                    | LAYOUT_GENERIC_READ
                    | LAYOUT_COPY_SOURCE
                    | LAYOUT_DIRECT_COMMON
                    | LAYOUT_DIRECT_GENERIC_READ
                    | LAYOUT_DIRECT_COPY_SOURCE
            ),
            ACCESS_COPY_DEST => matches!(
                layout,
                LAYOUT_COMMON | LAYOUT_COPY_DEST | LAYOUT_DIRECT_COMMON | LAYOUT_DIRECT_COPY_DEST
            ),
            _ => false,
        }
    }
}

/// Whether bracketing or using a texture whose subresources are in `layouts`
/// for `access` cannot be executed on a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list and must run on `DIRECT`. Returns `true` whenever any
/// subresource is in a graphics-only layout or a `DIRECT_QUEUE_*` layout.
pub(crate) fn layouts_need_direct_for_access(layouts: &[u32], access: u32) -> bool {
    let _ = access;
    layouts.iter().any(|&layout| !is_compute_layout(layout))
}

/// Whether a barrier batch (`title_groups` / `title_transition`) requires a
/// `DIRECT` command list instead of `COMPUTE`: true whenever any texture
/// barrier names a graphics-only or `DIRECT_QUEUE_*` layout on either side, or
/// a depth-plane twin needs its graphics `record_plane_pass`.
pub(crate) fn batch_needs_direct_queue(textures: &[Texture], has_plane_twin_out: bool) -> bool {
    has_plane_twin_out
        || textures
            .iter()
            .any(|t| !is_compute_layout(t.layout[0]) || !is_compute_layout(t.layout[1]))
}

/// The texture barriers that take host texture `texture` of a title
/// texture, at a submission (ahead of or behind its lists: the layouts it
/// has are those of the lists submitted, `HostTexture::layouts`), to a
/// layout in which a list of the layer's may use it with `access`
/// ([`ACCESS_COPY_SOURCE`], [`ACCESS_COPY_DEST`] or, for a shader of the
/// layer's that reads it, [`ACCESS_SHADER_RESOURCE`]), and those that take
/// it back: none for a subresource whose layout holds the access. One in
/// no layout (the title's last barrier left it UNDEFINED) is taken from
/// and back to UNDEFINED with no access, as the specification asks.
pub(crate) fn bracket(texture: &crate::resource::HostTexture, access: u32) -> (Vec<Texture>, Vec<Texture>) {
    bracket_for(texture, access, false)
}

/// [`bracket`], checking layout compatibility for a `COMPUTE` (`compute == true`)
/// or `DIRECT` (`compute == false`) command list.
pub(crate) fn bracket_for(
    texture: &crate::resource::HostTexture,
    access: u32,
    compute: bool,
) -> (Vec<Texture>, Vec<Texture>) {
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, layout) in texture.layouts() {
        if holds_for(layout, access, compute) {
            continue;
        }
        let safe_layout = if compute { layout } else { direct_safe_layout(layout) };
        let [to, from] = around(&texture.texture, sub, safe_layout, access);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

/// The two barriers that take the subresources `sub` of `texture` from
/// `layout` to the layout of `access` ([`ACCESS_COPY_SOURCE`],
/// [`ACCESS_COPY_DEST`] or [`ACCESS_SHADER_RESOURCE`]) and back.
pub(crate) fn around(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    use windows::core::Interface;
    let (to, used) = match access {
        ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
        ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    let resource = texture.as_raw();
    // (UNDEFINED holds no access, and is left and entered with no sync.)
    let (sync, held) = if layout == LAYOUT_UNDEFINED { (SYNC_NONE, ACCESS_NO_ACCESS) } else { (SYNC_ALL, ACCESS_COMMON) };
    [
        Texture { sync: [sync, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [used, sync], access: [access, held], layout: [to, layout], resource, sub, flags: 0 },
    ]
}

/// Diagnostics (the pass recorder's and the capture's copies inside a
/// title list): the two barriers around a copy out of the first
/// subresource of title texture `texture` where a command of the title's
/// in the list just used it with legacy state `last`
/// (`crate::host::HostList::last_use`), by the layout that use needs: a
/// target's, an unordered access view's, a written depth plane's. None
/// where the layout holds the copy's read: any use that reads the texture
/// through a shader's view ([`side_with_copy_promotion`]), and unordered access to a depth
/// texture, which is its twin's. (Not told apart: a depth view that
/// writes the stencil plane alone, which has the depth plane in a read
/// layout; a depth view that writes no plane and is not sampled, whose
/// layout, DEPTH_STENCIL_READ, does not hold the copy's read.)
#[cfg(feature = "diagnostics")]
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = match last {
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 if !depth => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        _ => return None,
    };
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

/// One `Barrier` call of the texture barriers `barriers` into `list`, a
/// list of the layer's own (nothing for none).
pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    record_textures_for(list, barriers, false);
}

/// [`record_textures`], sanitizing for a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list when `compute` is true.
pub(crate) fn record_textures_for(list: &ID3D12GraphicsCommandList, barriers: &[Texture], compute: bool) {
    if barriers.is_empty() {
        return;
    }
    let _ft = crate::frametime::enter(crate::frametime::Bucket::Barriers);
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => {
            if compute {
                let mut filtered = Vec::with_capacity(barriers.len());
                for &t in barriers {
                    match sanitize_texture_for_compute(t) {
                        Some(clean) => filtered.push(clean),
                        None => warn_compute_skipped_layout(t.layout),
                    }
                }
                if !filtered.is_empty() {
                    record(&list7, &[], &filtered);
                }
            } else if barriers.iter().any(|t| is_compute_queue_layout(t.layout[0]) || is_compute_queue_layout(t.layout[1])) {
                let sanitized: Vec<Texture> = barriers.iter().copied().map(sanitize_texture_for_direct).collect();
                record(&list7, &[], &sanitized);
            } else {
                record(&list7, &[], barriers);
            }
        }
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

/// Authoritative D3D12 Enhanced Barriers Sync -> compatible Access bits table
/// for non-`ALL`, non-`NONE`, non-`SPLIT` sync bits valid on a `COMPUTE` list.
/// Every non-`ALL` sync bit set on a barrier must share at least one bit with
/// `access` (unless `access` is `ACCESS_COMMON` or `ACCESS_NO_ACCESS`).
const COMPUTE_SYNC_COMPAT_ACCESS: &[(u32, u32)] = &[
    (
        SYNC_COMPUTE_SHADING,
        ACCESS_CONSTANT_BUFFER | ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE | ACCESS_RTAS_READ,
    ),
    (
        SYNC_RAYTRACING,
        ACCESS_CONSTANT_BUFFER | ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE | ACCESS_RTAS_READ,
    ),
    (SYNC_COPY, ACCESS_COPY_DEST | ACCESS_COPY_SOURCE),
    (SYNC_EXECUTE_INDIRECT, ACCESS_INDIRECT_ARGUMENT),
    (SYNC_EMIT_RTAS_POSTBUILD_INFO, ACCESS_RTAS_READ | ACCESS_UNORDERED_ACCESS),
    (SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS),
    (
        SYNC_BUILD_RTAS,
        ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS | ACCESS_RTAS_READ | ACCESS_RTAS_WRITE,
    ),
    (SYNC_COPY_RTAS, ACCESS_RTAS_READ | ACCESS_RTAS_WRITE),
];

/// Authoritative D3D12 Enhanced Barriers Access -> compatible non-`ALL` Sync
/// bits table (plus minimal fallback sync bit) on a `COMPUTE` list.
/// Every bit set in `access` must share at least one bit with `sync` (unless
/// `sync == SYNC_ALL`).
const COMPUTE_ACCESS_COMPAT_SYNC: &[(u32, u32, u32)] = &[
    (ACCESS_CONSTANT_BUFFER, SYNC_COMPUTE_SHADING | SYNC_RAYTRACING, SYNC_COMPUTE_SHADING),
    (
        ACCESS_UNORDERED_ACCESS,
        SYNC_COMPUTE_SHADING
            | SYNC_RAYTRACING
            | SYNC_CLEAR_UAV
            | SYNC_BUILD_RTAS
            | SYNC_EMIT_RTAS_POSTBUILD_INFO,
        SYNC_COMPUTE_SHADING,
    ),
    (
        ACCESS_SHADER_RESOURCE,
        SYNC_COMPUTE_SHADING | SYNC_RAYTRACING | SYNC_BUILD_RTAS,
        SYNC_COMPUTE_SHADING,
    ),
    (ACCESS_INDIRECT_ARGUMENT, SYNC_EXECUTE_INDIRECT, SYNC_EXECUTE_INDIRECT),
    (ACCESS_COPY_DEST, SYNC_COPY, SYNC_COPY),
    (ACCESS_COPY_SOURCE, SYNC_COPY, SYNC_COPY),
    (
        ACCESS_RTAS_READ,
        SYNC_COMPUTE_SHADING
            | SYNC_RAYTRACING
            | SYNC_BUILD_RTAS
            | SYNC_COPY_RTAS
            | SYNC_EMIT_RTAS_POSTBUILD_INFO,
        SYNC_BUILD_RTAS,
    ),
    (ACCESS_RTAS_WRITE, SYNC_BUILD_RTAS | SYNC_COPY_RTAS, SYNC_BUILD_RTAS),
];

/// Returns the non-`COMMON`/non-`NO_ACCESS` `D3D12_BARRIER_ACCESS` bits legal
/// for a texture in compute-valid layout `layout`. Buffer-only access bits
/// (`CONSTANT_BUFFER`, `INDIRECT_ARGUMENT`, `RTAS_*`) are never included, and
/// `LAYOUT_COMMON` (0) excludes `ACCESS_UNORDERED_ACCESS` (which only
/// queue-specific `COMPUTE_QUEUE_COMMON` / `UNORDERED_ACCESS` layouts allow).
const fn compute_layout_allowed_access(layout: u32) -> u32 {
    match layout {
        LAYOUT_COMMON => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE | ACCESS_COPY_DEST,
        LAYOUT_COMPUTE_COMMON => {
            ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS | ACCESS_COPY_SOURCE | ACCESS_COPY_DEST
        }
        LAYOUT_GENERIC_READ | LAYOUT_COMPUTE_GENERIC_READ => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
        LAYOUT_UNORDERED_ACCESS | LAYOUT_COMPUTE_UNORDERED_ACCESS => ACCESS_UNORDERED_ACCESS,
        LAYOUT_SHADER_RESOURCE | LAYOUT_COMPUTE_SHADER_RESOURCE => ACCESS_SHADER_RESOURCE,
        LAYOUT_COPY_SOURCE | LAYOUT_COMPUTE_COPY_SOURCE => ACCESS_COPY_SOURCE,
        LAYOUT_COPY_DEST | LAYOUT_COMPUTE_COPY_DEST => ACCESS_COPY_DEST,
        _ => 0,
    }
}

/// Reconciles a compute-filtered `D3D12_BARRIER_SYNC` mask with `access` in
/// **both** directions of the D3D12 Enhanced Barriers Sync <-> Access table:
/// - `ACCESS_NO_ACCESS` pairs only with `SYNC_NONE` (safe for both layout-changing
///   and non-layout-changing texture barriers on retail D3D12).
/// - `ACCESS_COMMON` pairs with any non-`NONE`, non-`SPLIT` compute sync bit
///   except `SYNC_CLEAR_UAV` (which retail D3D12 rejects with `ACCESS_COMMON`;
///   widened to `SYNC_ALL` so clear-UAV ordering is preserved), defaulting to
///   `SYNC_COMPUTE_SHADING` when empty.
/// - For specific access masks, first strips every sync bit that is not
///   compatible with at least one bit set in `access`, then adds the minimal
///   compatible sync bit for every access bit not yet covered.
fn widen_compute_sync_for_access(sync: u32, access: u32) -> u32 {
    let sync = normalize_sync(sync);
    if access == ACCESS_NO_ACCESS {
        return SYNC_NONE;
    }
    if sync == SYNC_ALL {
        return SYNC_ALL;
    }
    let s_in = sync & !SYNC_SPLIT;
    if access == ACCESS_COMMON {
        if s_in & SYNC_CLEAR_UAV != 0 {
            return SYNC_ALL;
        }
        return if s_in == SYNC_NONE { SYNC_COMPUTE_SHADING } else { normalize_sync(s_in) };
    }
    // Direction 1 (Sync -> Access): strip sync bits illegal with `access`.
    let mut s = 0u32;
    for &(sync_bit, compat_access) in COMPUTE_SYNC_COMPAT_ACCESS {
        if (s_in & sync_bit) != 0 && (access & compat_access) != 0 {
            s |= sync_bit;
        }
    }
    // Direction 2 (Access -> Sync): widen with minimal legal sync for each uncovered access bit.
    for &(access_bit, compat_sync, default_sync) in COMPUTE_ACCESS_COMPAT_SYNC {
        if (access & access_bit) != 0 && (s & compat_sync) == 0 {
            s |= default_sync;
        }
    }
    normalize_sync(s)
}

/// Sanitizes a `D3D12_BARRIER_SYNC` mask for a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list and reconciles it with `access` in both directions of the D3D12
/// Enhanced Barriers Sync <-> Access table.
fn sanitize_compute_sync(sync: u32, access: u32) -> u32 {
    let sync = normalize_sync(sync);
    if sync == SYNC_NONE {
        return SYNC_NONE;
    }
    if sync == SYNC_ALL {
        return if access == ACCESS_NO_ACCESS { SYNC_NONE } else { SYNC_ALL };
    }
    let mut mapped = sync;
    if mapped & (SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING) != 0 {
        mapped = (mapped & !(SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING)) | SYNC_COMPUTE_SHADING;
    }
    let masked = normalize_sync(mapped & COMPUTE_VALID_SYNC);
    widen_compute_sync_for_access(masked, access)
}

/// Sanitizes a `D3D12_BARRIER_ACCESS` mask for a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list. Strips graphics-only access bits (never combining
/// `ACCESS_NO_ACCESS` with other bits) and falls back to `ACCESS_COMMON` if a
/// non-`COMMON`/non-`NO_ACCESS` access loses all bits.
fn sanitize_compute_access(access: u32) -> u32 {
    if access == ACCESS_COMMON || access == ACCESS_NO_ACCESS {
        return access;
    }
    let masked = access & COMPUTE_VALID_ACCESS_BITS;
    if masked != 0 { masked } else { ACCESS_COMMON }
}

/// Sanitizes a `D3D12_BARRIER_ACCESS` mask for a texture in compute-valid
/// layout `layout`: strips graphics-only, buffer-only, and layout-incompatible
/// access bits, falling back to `ACCESS_COMMON` when a real access mask loses
/// all bits.
fn sanitize_compute_texture_access(access: u32, layout: u32) -> u32 {
    if access == ACCESS_COMMON || access == ACCESS_NO_ACCESS {
        return access;
    }
    let masked = access & compute_layout_allowed_access(layout);
    if masked != 0 { masked } else { ACCESS_COMMON }
}

/// Validates a `D3D12_BARRIER_LAYOUT` for a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list, returning `None` for graphics-only layouts (render target,
/// depth/stencil, resolve, shading rate) and `DIRECT_QUEUE_*` layouts so
/// callers route them to a `DIRECT` list instead of misstating `LayoutBefore`
/// to D3D12.
fn sanitize_compute_layout(layout: u32) -> Option<u32> {
    is_compute_layout(layout).then_some(layout)
}

/// Sanitizes a `Global` barrier so it is valid on a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list. Returns `None` if either sync side is `SYNC_NONE`.
pub(crate) fn sanitize_global_for_compute(mut g: Global) -> Option<Global> {
    if g.sync[0] == SYNC_NONE || g.sync[1] == SYNC_NONE {
        return None;
    }
    for i in 0..2 {
        g.access[i] = sanitize_compute_access(g.access[i]);
        g.sync[i] = sanitize_compute_sync(g.sync[i], g.access[i]);
    }
    if !g.global_takes() {
        g.access = [ACCESS_COMMON, ACCESS_COMMON];
        for i in 0..2 {
            g.sync[i] = widen_compute_sync_for_access(g.sync[i], g.access[i]);
        }
    }
    if g.sync[0] == SYNC_NONE || g.sync[1] == SYNC_NONE {
        return None;
    }
    Some(g)
}

/// Sanitizes a `Texture` barrier for a `D3D12_COMMAND_LIST_TYPE_COMPUTE`
/// command list. Strips graphics-only/buffer-only/layout-incompatible access
/// bits, reconciles sync <-> access in both directions, enforces the
/// `ACCESS_NO_ACCESS` <-> `SYNC_NONE`/`LAYOUT_UNDEFINED` rule, and returns
/// `None` if either layout is graphics-only or a `DIRECT_QUEUE_*` layout (so
/// the caller routes the transition to a `DIRECT` list instead of corrupting
/// layouts or removing the device).
pub(crate) fn sanitize_texture_for_compute(mut t: Texture) -> Option<Texture> {
    let before = sanitize_compute_layout(t.layout[0])?;
    let after = sanitize_compute_layout(t.layout[1])?;
    t.layout = [before, after];
    for i in 0..2 {
        if t.layout[i] == LAYOUT_UNDEFINED {
            t.sync[i] = SYNC_NONE;
            t.access[i] = ACCESS_NO_ACCESS;
        } else {
            t.access[i] = sanitize_compute_texture_access(t.access[i], t.layout[i]);
            t.sync[i] = sanitize_compute_sync(t.sync[i], t.access[i]);
            if t.sync[i] == SYNC_NONE {
                t.access[i] = ACCESS_NO_ACCESS;
            } else if t.access[i] == ACCESS_NO_ACCESS {
                t.sync[i] = SYNC_NONE;
            }
        }
    }
    Some(t)
}

fn warn_compute_skipped_layout(layout: [u32; 2]) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            from = layout[0],
            to = layout[1],
            "compute queue: skipped a graphics-only texture barrier layout transition (said once)"
        );
    });
}

/// The barriers that take the whole of a depth texture from the common
/// layout to DEPTH_STENCIL_WRITE and back: around the pass that draws a
/// depth plane's twin into the plane (`crate::host::HostList::twin_out`),
/// where an entry takes the whole texture out of UNORDERED_ACCESS.
pub(crate) fn depth_written(texture: &crate::resource::HostTexture) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
            layout: [write, common],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// A global barrier: sync before and after, access before and after
/// (`D3D12_GLOBAL_BARRIER`'s layout).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Global {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

/// What a group of an unknown type or an entry with a value outside the
/// title's mappings becomes: everything before, everything after.
pub(crate) const FULL: Global = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] };

impl Global {
    /// Whether what follows it reads indirect arguments behind it: SyncAfter
    /// covers execute-indirect and AccessAfter names indirect arguments or
    /// any access (the test vkd3d-proton makes,
    /// `d3d12_barrier_invalidates_indirect_arguments`).
    pub(crate) fn orders_indirect(&self) -> bool {
        self.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (self.access[1] == ACCESS_COMMON || self.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
    }

    /// Whether D3D12 takes its access pair in a global barrier. A global
    /// barrier changes no texture's layout, so it "may not be used in
    /// transitions that otherwise would require a layout change"
    /// (Microsoft's D3D12EnhancedBarriers.md, "Global Barriers"; the debug
    /// layer's id 1331, and the list does not close): the accesses a
    /// texture can be given, before and after together, must be ones a
    /// single layout allows ([`LAYOUTS`]; that this is the runtime's test
    /// is read from its two refusals, DEPTH_STENCIL_WRITE to
    /// SHADER_RESOURCE and the rule for COMMON, not from the
    /// specification). Any access before (COMMON) goes with any after
    /// alone, and NO_ACCESS is no global barrier's.
    fn global_takes(&self) -> bool {
        let [before, after] = self.access;
        if before == ACCESS_COMMON || after == ACCESS_COMMON {
            return after == ACCESS_COMMON && before != ACCESS_NO_ACCESS;
        }
        if before == ACCESS_NO_ACCESS || after == ACCESS_NO_ACCESS {
            return false;
        }
        let textures = (before | after) & LAYOUTS.iter().fold(0, |all, l| all | l);
        LAYOUTS.iter().any(|layout| textures & !layout == 0)
    }

    /// Whether its values are in the image of the title's mappings.
    fn known(&self) -> bool {
        let access = |a: u32| a == ACCESS_NO_ACCESS || a & !ACCESS_IMAGE == 0;
        self.sync.iter().all(|&s| s & !SYNC_IMAGE == 0) && self.access.iter().all(|&a| access(a))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn text(&self) -> String {
        format!(
            "sync {}>{} access {}>{}",
            sync_name(self.sync[0]),
            sync_name(self.sync[1]),
            access_name(self.access[0]),
            access_name(self.access[1])
        )
    }
}

#[cfg(feature = "diagnostics")]
const SYNC_NAMES: [(u32, &str); 19] = [
    (0x1, "ALL"),
    (0x2, "DRAW"),
    (0x4, "INDEX_INPUT"),
    (0x8, "VERTEX_SHADING"),
    (0x10, "PIXEL_SHADING"),
    (0x20, "DEPTH_STENCIL"),
    (0x40, "RENDER_TARGET"),
    (0x80, "COMPUTE_SHADING"),
    (0x100, "RAYTRACING"),
    (0x200, "COPY"),
    (0x400, "RESOLVE"),
    (0x800, "EXECUTE_INDIRECT"),
    (0x1000, "ALL_SHADING"),
    (0x2000, "NON_PIXEL_SHADING"),
    (0x4000, "EMIT_RTAS_POSTBUILD_INFO"),
    (0x8000, "CLEAR_UAV"),
    (0x80_0000, "BUILD_RTAS"),
    (0x100_0000, "COPY_RTAS"),
    (0x8000_0000, "SPLIT"),
];

#[cfg(feature = "diagnostics")]
const ACCESS_NAMES: [(u32, &str); 18] = [
    (0x1, "VERTEX_BUFFER"),
    (0x2, "CONSTANT_BUFFER"),
    (0x4, "INDEX_BUFFER"),
    (0x8, "RENDER_TARGET"),
    (0x10, "UNORDERED_ACCESS"),
    (0x20, "DEPTH_STENCIL_WRITE"),
    (0x40, "DEPTH_STENCIL_READ"),
    (0x80, "SHADER_RESOURCE"),
    (0x100, "STREAM_OUTPUT"),
    (0x200, "INDIRECT_ARGUMENT"),
    (0x400, "COPY_DEST"),
    (0x800, "COPY_SOURCE"),
    (0x1000, "RESOLVE_DEST"),
    (0x2000, "RESOLVE_SOURCE"),
    (0x4000, "RTAS_READ"),
    (0x8000, "RTAS_WRITE"),
    (0x1_0000, "SHADING_RATE_SOURCE"),
    (0x8000_0000, "NO_ACCESS"),
];

/// The names of the bits of `value`, joined by `|`; bits without a name in
/// hex; `zero` for none.
#[cfg(feature = "diagnostics")]
fn bit_names(value: u32, names: &[(u32, &str)], zero: &str) -> String {
    if value == 0 {
        return zero.to_owned();
    }
    let mut text = String::new();
    let mut left = value;
    for &(bit, name) in names {
        if value & bit != 0 {
            if !text.is_empty() {
                text.push('|');
            }
            text.push_str(name);
            left &= !bit;
        }
    }
    if left != 0 {
        if !text.is_empty() {
            text.push('|');
        }
        text.push_str(&format!("{left:#x}"));
    }
    text
}

#[cfg(feature = "diagnostics")]
fn sync_name(sync: u32) -> String {
    bit_names(sync, &SYNC_NAMES, "NONE")
}

#[cfg(feature = "diagnostics")]
fn access_name(access: u32) -> String {
    bit_names(access, &ACCESS_NAMES, "COMMON")
}

#[cfg(feature = "diagnostics")]
fn layout_name(layout: u32) -> String {
    if layout == u32::MAX { "UNDEFINED".to_owned() } else { layout.to_string() }
}

/// What a title call states, read.
#[derive(Default)]
pub(crate) struct Read {
    /// Entries kept, as global barriers, in the title's order.
    pub(crate) kept: Vec<Global>,
    /// Entries dropped: SyncBefore NONE; SyncAfter NONE (SyncBefore not).
    pub(crate) dropped: [u32; 2],
    /// Whether a kept entry orders execute-indirect after it
    /// ([`Global::orders_indirect`]).
    pub(crate) orders_indirect: bool,
    /// Kept entries given the clamp's read ([`Read::widen`]).
    widened: u32,
    /// Kept entries given any access ([`Read::host_access`]).
    any_access: u32,
    /// The call's texture entries as barriers on the host textures, in the
    /// title's order ([`Read::texture`]), and the host textures they
    /// borrow.
    textures: Vec<Texture>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    /// What each of `textures` says of its texture to the list
    /// (`crate::host::HostList::stated`): its place in `copies`, and
    /// whether the entry goes to a layout the title writes it in.
    says: Vec<(usize, bool)>,
    /// The entries that take a depth texture with a colour twin into
    /// UNORDERED_ACCESS (true) or out of it: the texture's place in
    /// `copies`, its twin and the entry's subresource range. The twin is
    /// given what the depth texture holds behind the first kind, the depth
    /// texture what the twin holds ahead of the second (not where the
    /// other layout is UNDEFINED: nothing is held).
    twins: Vec<(bool, usize, std::sync::Arc<crate::resource::Twin>, [u32; 6])>,
    /// Texture entries whose texture has no host texture (the host refused
    /// it): not passed.
    refused: u32,
    /// Diagnostics: what the call's texture entries that name a whole
    /// texture state of its layout, one entry a texture in the title's
    /// order: the resource and the layout its last entry goes to; and the
    /// textures of the entries that name a range ([`stated`]).
    #[cfg(feature = "diagnostics")]
    told: Vec<(usize, u32)>,
    #[cfg(feature = "diagnostics")]
    ranged_named: Vec<usize>,
}

/// The groups of a title call `(count, groups)`, read into `read` (emptied
/// first). A group of an unknown type or with a record count outside
/// 1..=1024, a call of more than 256 groups, and an entry with a value
/// outside the title's mappings, become [`FULL`] (counted).
pub(crate) fn read(count: u32, groups: *const u8, read: &mut Read, compute: bool) {
    read.kept.clear();
    read.dropped = [0; 2];
    read.orders_indirect = false;
    read.widened = 0;
    read.any_access = 0;
    read.textures.clear();
    read.copies.clear();
    read.says.clear();
    read.twins.clear();
    read.refused = 0;
    #[cfg(feature = "diagnostics")]
    {
        read.told.clear();
        read.ranged_named.clear();
    }
    if groups.is_null() || count > MOST_GROUPS {
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep(FULL);
    } else {
        // SAFETY: the title passes `count` groups.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        #[cfg(feature = "diagnostics")]
        let mut pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let pairs = pairs.get_or_insert_with(Default::default);
        #[cfg(feature = "diagnostics")]
        let mut objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let objects = objects.get_or_insert_with(Default::default);
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    // SAFETY: the group holds `count` buffer barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        read.take(g);
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: the group holds `count` texture barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture(r, compute);
                    }
                }
                _ => {
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep(FULL);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::PASSED, read.kept.len() as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.kept.is_empty() && read.textures.is_empty() {
            stats::add(stats::EMPTY_CALLS, 1);
        }
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

impl Read {
    /// The kept entries that order execute-indirect after them also order
    /// the clamp's read of the record, a compute shader's (`crate::indirect`)
    /// that stands between them and the fetch: SyncAfter EXECUTE_INDIRECT gets
    /// COMPUTE_SHADING, AccessAfter INDIRECT_ARGUMENT gets SHADER_RESOURCE.
    /// (vkd3d-proton's mapping of the two has both already; D3D12 does not
    /// promise it.)
    fn widen(&mut self) {
        for g in &mut self.kept {
            let before = *g;
            if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 {
                g.sync[1] |= SYNC_COMPUTE_SHADING;
            }
            if g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
                g.access[1] |= ACCESS_SHADER_RESOURCE;
            }
            self.widened += u32::from(*g != before);
        }
    }

    /// The kept entries whose access pair D3D12 refuses in a global barrier
    /// ([`Global::global_takes`]: the title states them of one buffer)
    /// keep their syncs, which order, and name any access before and
    /// after.
    fn host_access(&mut self) {
        for g in &mut self.kept {
            if !g.global_takes() {
                g.access = [ACCESS_COMMON, ACCESS_COMMON];
                self.any_access += 1;
            }
        }
        #[cfg(feature = "diagnostics")]
        stats::add(stats::ANY_ACCESS, u64::from(self.any_access));
    }

    /// One texture entry of a group, as a barrier on the texture's host
    /// texture (made now if it is not: the module's notes), with what it
    /// says to the list and to the texture's twin.
    fn texture(&mut self, r: &TextureRecord, compute: bool) {
        let resource = r.resource as crate::object::This;
        let Some((copy, twin)) = (!resource.is_null()).then(|| crate::resource::host_side(resource)).flatten() else {
            self.refused += 1;
            return;
        };
        // A texture of the layer's own (an object at a loaded handle,
        // `crate::resource::HostTexture::rest`): its uses move it.
        if copy.rest().is_some() {
            return;
        }
        let depth_unordered = crate::resource::depth_and_unordered(resource);
        self.texture_resolved(r, copy, twin, depth_unordered, compute);
    }

    /// Host-resolved body of [`Read::texture`], separated so tests can exercise
    /// texture barrier mapping and depth-twin copy scheduling without touching
    /// global resource tables.
    fn texture_resolved(
        &mut self,
        r: &TextureRecord,
        copy: std::sync::Arc<crate::resource::HostTexture>,
        twin: Option<std::sync::Arc<crate::resource::Twin>>,
        depth_unordered: bool,
        compute: bool,
    ) {
        use windows::core::Interface;
        let [before, after] = map_texture_sides_for(r.layout, r.access, r.sync, r.flags, depth_unordered, compute);
        let at = match self.copies.iter().position(|c| std::sync::Arc::ptr_eq(c, &copy)) {
            Some(at) => at,
            None => {
                self.copies.push(copy.clone());
                self.copies.len() - 1
            }
        };
        if let Some(twin) = twin {
            // The shaders' unordered access is the twin's, a texture the
            // entry does not name: its sync and access also as a global
            // barrier, which orders the twin's writes and reads as the
            // entry orders the depth texture's.
            self.take(Global { sync: r.sync, access: r.access });
            if let Some(into_twin) = twin_copy_for_barrier(r.layout, r.sync) {
                self.twins.push((into_twin, at, twin, r.sub));
            }
        }
        self.textures.push(Texture {
            sync: [before.2, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags: r.flags,
        });
        self.says.push((at, written_layout(r.layout[1])));
    }

    /// Deduplicates redundant global and consecutive identical texture barriers
    /// within this batch while keeping `self.says` synchronized with
    /// `self.textures`.
    fn dedup(&mut self) {
        let _ = dedup_barriers(&mut self.kept, &mut self.textures, Some(&mut self.says));
    }

    fn keep(&mut self, mut g: Global) {
        g.sync = [normalize_sync(g.sync[0]), normalize_sync(g.sync[1])];
        self.orders_indirect |= g.orders_indirect();
        self.kept.push(g);
    }

    /// One entry of a group: kept, dropped, or made [`FULL`].
    fn take(&mut self, g: Global) {
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
        } else if g.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
        } else {
            self.keep(g);
        }
    }
}

/// The ops line of a title call `(count, groups)` that [`read`] read into
/// `read`: each entry in the title's order, then what was kept, and what the
/// host was given (`recorded`).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe(count: u32, groups: *const u8, read: &Read, recorded: &str) -> String {
    let mut text = String::from("title barriers:");
    if groups.is_null() || count > MOST_GROUPS {
        text.push_str(&format!(" {count} groups at {groups:?}: not read"));
    } else {
        // SAFETY: as in `read`.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut first = true;
        for group in groups {
            let mut entry = |s: String| {
                text.push_str(if first { " " } else { "; " });
                text.push_str(&s);
                first = false;
            };
            match group.kind {
                _ if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS => {
                    entry(format!("group of type {} with {} records: not read", group.kind, group.count))
                }
                GROUP_BUFFER => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    for r in records {
                        let range = if (r.offset, r.size) == (0, u64::MAX) {
                            String::new()
                        } else {
                            format!(" range {:#x}+{:#x}", r.offset, r.size)
                        };
                        entry(format!(
                            "buffer {:#x}{range} {}",
                            r.resource,
                            Global { sync: r.sync, access: r.access }.text()
                        ));
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    for r in records {
                        let s = r.sub;
                        entry(format!(
                            "texture {:#x} sub {}+{} {}+{} plane {}+{} {} layout {}>{} flags {:#x}",
                            r.resource,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            s[4],
                            s[5],
                            Global { sync: r.sync, access: r.access }.text(),
                            layout_name(r.layout[0]),
                            layout_name(r.layout[1]),
                            r.flags
                        ));
                    }
                }
                kind => entry(format!("group of unknown type {kind} with {} records", group.count)),
            }
        }
    }
    let widened = if read.widened > 0 {
        format!(" ({} given COMPUTE_SHADING / SHADER_RESOURCE for the clamp's read)", read.widened)
    } else {
        String::new()
    };
    let widened = if read.any_access > 0 {
        format!("{widened} ({} given any access: pairs no global barrier takes)", read.any_access)
    } else {
        widened
    };
    text.push_str(&format!(
        " -> {} global{widened}, {} dropped (SyncBefore NONE {}, SyncAfter NONE {}){}; {recorded}",
        read.kept.len(),
        read.dropped[0] + read.dropped[1],
        read.dropped[0],
        read.dropped[1],
        if read.orders_indirect { ", orders execute-indirect" } else { "" },
    ));
    text
}

/// A wait of the layer's own: what follows it, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// After the clamp's dispatch, before the executions read its scratch
    /// (`crate::indirect`).
    ClampAfter,
    /// Before a copy on the card (`crate::list` `copy_owned`, the texture
    /// and buffer copies of memory the GPU owns).
    CopyBefore,
    /// Between the two copies through a list buffer of `copy_owned`.
    CopyBetween,
    /// After a copy on the card.
    CopyAfter,
    /// Before the byte dump's copies (`LARP_DUMP_DRAW_BYTES`).
    #[cfg(feature = "diagnostics")]
    Dump,
}

impl Wait {
    /// The global barrier it is: from the accesses that may have written
    /// what follows reads, to the access that follows.
    /// - After the clamp: its compute writes before; the fetch after.
    /// - Before a copy: shader accesses before (copies before it waited
    ///   behind them already); the copy after, named by its sync alone.
    /// - Between the two copies through a list buffer: the first copy's
    ///   read of a range the second writes.
    /// - After a copy: its writes before; anything after.
    /// - Before the dump's copies: anything before; the copies after.
    ///
    /// A global barrier whose access before is any (COMMON) has any after:
    /// D3D12 refuses another (the list does not close; vkd3d-proton takes
    /// it), so such a wait names what follows by its sync.
    fn global(self) -> Global {
        match self {
            Wait::ClampAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            Wait::CopyBefore => Global { sync: [SYNC_ALL_SHADING, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Wait::CopyBetween => Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] },
            Wait::CopyAfter => Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_DEST, ACCESS_COMMON] },
            #[cfg(feature = "diagnostics")]
            Wait::Dump => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
        }
    }

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Wait::ClampAfter => "after a clamp",
            Wait::CopyBefore => "before a copy on the card",
            Wait::CopyBetween => "between the copies through a list buffer",
            Wait::CopyAfter => "after a copy on the card",
            Wait::Dump => "before the dump's copies of the draw above",
        }
    }

    #[cfg(feature = "diagnostics")]
    fn site(self) -> usize {
        match self {
            Wait::ClampAfter => stats::SITE_CLAMP_AFTER,
            Wait::CopyBefore => stats::SITE_COPY_BEFORE,
            Wait::CopyBetween => stats::SITE_COPY_BETWEEN,
            Wait::CopyAfter => stats::SITE_COPY_AFTER,
            Wait::Dump => stats::SITE_DUMP,
        }
    }
}

/// Atomic counters tracking enhanced barrier coalescing across host lists.
pub(crate) static BARRIER_BATCHES_BUFFERED: AtomicU64 = AtomicU64::new(0);
pub(crate) static BARRIER_FLUSH_CALLS: AtomicU64 = AtomicU64::new(0);
pub(crate) static BARRIER_GLOBALS_MERGED: AtomicU64 = AtomicU64::new(0);
pub(crate) static BARRIER_TEXTURES_MERGED: AtomicU64 = AtomicU64::new(0);

/// Pure parser for `LARP_BARRIER_COALESCE`: enabled by default, disabled only
/// when explicitly set to `"0"`.
pub(crate) fn parse_barrier_coalesce_env(val: Option<&str>) -> bool {
    !val.is_some_and(|v| v.trim() == "0")
}

/// Whether consecutive enhanced barrier calls on a `HostList` are buffered and
/// coalesced before the next GPU command (`LARP_BARRIER_COALESCE=0` disables
/// for A/B testing).
pub(crate) fn barrier_coalesce_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env = std::env::var("LARP_BARRIER_COALESCE").ok();
        let on = parse_barrier_coalesce_env(env.as_deref());
        if !on {
            tracing::info!("barriers: coalescing off (LARP_BARRIER_COALESCE=0)");
        }
        on
    })
}

/// One flushed batch of enhanced barriers ready for a single
/// `ID3D12GraphicsCommandList7::Barrier` call: `(globals, textures, diagnostic_site)`.
pub(crate) type FlushedBatch = (Vec<Global>, Vec<Texture>, usize);

/// Whether two `D3D12_BARRIER_SUBRESOURCE_RANGE`s (`[index_or_first_mip, num_mips,
/// first_slice, num_slices, first_plane, num_planes]`) may name any subresource
/// in common. `ALL_SUBRESOURCES` (`num_mips == 0 && index == u32::MAX`) overlaps
/// everything; a single flat index (`num_mips == 0`) compared against a 3D range
/// (`num_mips > 0`) conservatively overlaps because the texture's mip/slice
/// dimensions are not stored in the barrier.
pub(crate) fn subresources_overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    let a_all = a[1] == 0 && a[0] == ALL_SUBRESOURCES;
    let b_all = b[1] == 0 && b[0] == ALL_SUBRESOURCES;
    if a_all || b_all {
        return true;
    }
    match (a[1] == 0, b[1] == 0) {
        (true, true) => a[0] == b[0],
        (false, false) => {
            let axis = |start_a: u32, count_a: u32, start_b: u32, count_b: u32| -> bool {
                if count_a == 0 || count_b == 0 {
                    return true;
                }
                let end_a = u64::from(start_a) + u64::from(count_a);
                let end_b = u64::from(start_b) + u64::from(count_b);
                u64::from(start_a) < end_b && u64::from(start_b) < end_a
            };
            axis(a[0], a[1], b[0], b[1])
                && axis(a[2], a[3], b[2], b[3])
                && axis(a[4], a[5], b[4], b[5])
        }
        // Flat subresource index vs 3D mip/slice/plane range: conservatively overlap.
        _ => true,
    }
}

/// Whether two texture barriers target the same resource on overlapping subresources.
pub(crate) fn textures_overlap(a: &Texture, b: &Texture) -> bool {
    a.resource == b.resource && subresources_overlap(a.sub, b.sub)
}

/// Enhanced barriers buffered on a `HostList` awaiting the next GPU command or
/// `HostList::close`. Every texture pointer inside `textures` is kept alive by
/// `HostList::named` / `HostList::entries` until `HostList::clear`.
///
/// Invariant: no two entries in `textures` ever overlap (`!textures_overlap`),
/// because D3D12 Enhanced Barriers forbid naming the same subresource twice in
/// a single `ID3D12GraphicsCommandList7::Barrier` call.
#[derive(Default)]
pub(crate) struct PendingBarriers {
    globals: Vec<Global>,
    textures: Vec<Texture>,
    #[cfg(feature = "diagnostics")]
    last_site: usize,
}

// SAFETY: `Texture::resource` holds raw D3D12 COM pointers borrowed from
// `HostList::named` / `HostList::entries` (free-threaded D3D12 objects) that
// outlive any pending barrier until `HostList::clear`.
unsafe impl Send for PendingBarriers {}

impl PendingBarriers {
    pub(crate) fn is_empty(&self) -> bool {
        self.globals.is_empty() && self.textures.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.globals.clear();
        self.textures.clear();
    }

    #[cfg(test)]
    pub(crate) fn globals(&self) -> &[Global] {
        &self.globals
    }

    #[cfg(test)]
    pub(crate) fn textures(&self) -> &[Texture] {
        &self.textures
    }

    /// Appends `globals` and `textures` into this pending batch at `site`,
    /// coalescing redundant global barriers (including collapsing into
    /// [`FULL`]) and identical same-layout texture barriers.
    ///
    /// Before appending any texture barrier that overlaps a buffered one (same
    /// resource and overlapping subresources, with `ALL_SUBRESOURCES` /
    /// [`WHOLE`] overlapping everything), flushes the prior pending batch into
    /// the returned `Vec<FlushedBatch>` so every emitted `Barrier()` call
    /// references each subresource at most once.
    ///
    /// Returns `(globals_merged, textures_merged, flushed_batches)`.
    pub(crate) fn push(
        &mut self,
        globals: &[Global],
        textures: &[Texture],
        site: usize,
    ) -> (usize, usize, Vec<FlushedBatch>) {
        let mut flushed = Vec::new();
        let mut merged_g = 0usize;
        let mut merged_t = 0usize;

        // If any incoming texture barrier conflicts with an already-buffered
        // texture barrier (anything other than an identical same-layout sync
        // barrier that can be deduplicated in place), flush the buffered batch
        // first so call order is preserved and no subresource appears twice in
        // one Barrier() call.
        let conflicts_with_buffered = !self.textures.is_empty()
            && textures.iter().any(|incoming| {
                self.textures.iter().any(|existing| {
                    textures_overlap(existing, incoming)
                        && !(*existing == *incoming && incoming.layout[0] == incoming.layout[1])
                })
            });
        if conflicts_with_buffered {
            flushed.push(self.take());
        }

        if !globals.is_empty() {
            self.globals.extend_from_slice(globals);
            merged_g += coalesce_globals(&mut self.globals);
        }

        for &incoming in textures {
            if let Some(existing) = self.textures.iter().find(|e| textures_overlap(e, &incoming)) {
                if *existing == incoming && incoming.layout[0] == incoming.layout[1] {
                    merged_t += 1;
                    continue;
                }
                // Overlap within the same incoming slice: flush what has been
                // accumulated so far before starting a new batch with `incoming`.
                flushed.push(self.take());
            }
            self.textures.push(incoming);
        }

        #[cfg(feature = "diagnostics")]
        if !self.is_empty() {
            self.last_site = site;
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = site;

        (merged_g, merged_t, flushed)
    }

    /// Drains all buffered globals and textures for emission in one `Barrier` call.
    pub(crate) fn take(&mut self) -> FlushedBatch {
        #[cfg(feature = "diagnostics")]
        let site = self.last_site;
        #[cfg(not(feature = "diagnostics"))]
        let site = 0;
        (std::mem::take(&mut self.globals), std::mem::take(&mut self.textures), site)
    }
}

/// Records the wait `wait` of the layer's own into `list`: its global
/// barrier ([`Wait::global`]).
pub(crate) fn wait(list: &HostList, wait: Wait) {
    let _ft = crate::frametime::enter(crate::frametime::Bucket::Barriers);
    let g = wait.global();
    let g = if list.is_compute() {
        let Some(clean) = sanitize_global_for_compute(g) else { return };
        clean
    } else {
        g
    };
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), g.text());
        if wait == Wait::Dump {
            // (Not the dump's draw's number for what follows.)
            crate::capture::keep_last_op(|| list.note_op(line));
        } else {
            list.note_op(line);
        }
        recorded(list, wait.site());
    }
    if barrier_coalesce_enabled() {
        #[cfg(feature = "diagnostics")]
        let site = wait.site();
        #[cfg(not(feature = "diagnostics"))]
        let site = 0;
        list.queue_barriers(&[g], &[], site);
    } else {
        #[cfg(feature = "diagnostics")]
        crate::passes::by(wait.site());
        list.mark_recorded();
        record(&list.list7, &[g], &[]);
    }
}

/// Emits a flushed batch of enhanced barriers directly onto `list7`.
pub(crate) fn record_flushed(
    list7: &ID3D12GraphicsCommandList7,
    globals: &[Global],
    textures: &[Texture],
    site: usize,
) {
    if globals.is_empty() && textures.is_empty() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(site);
    #[cfg(not(feature = "diagnostics"))]
    let _ = site;
    BARRIER_FLUSH_CALLS.fetch_add(1, Ordering::Relaxed);
    record(list7, globals, textures);
}

/// One `Barrier` call of the global barriers `globals` and the texture
/// barriers `textures` (not both empty), a group of each kind there is.
fn record(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    let mut groups = [D3D12_BARRIER_GROUP::default(), D3D12_BARRIER_GROUP::default()];
    let mut count = 0;
    if !globals.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: globals.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr().cast() },
        };
        count += 1;
    }
    if !textures.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr().cast() },
        };
        count += 1;
    }
    // SAFETY: an open list; `Global` has `D3D12_GLOBAL_BARRIER`'s layout
    // and `Texture` `D3D12_TEXTURE_BARRIER`'s, the barriers outlive the
    // call, and the textures they borrow are held by the caller.
    unsafe { list7.Barrier(&groups[..count]) };
}

/// Coalesces `Global` barriers at the same command-list point: deduplicates
/// identical globals (preserving first-seen order), and if [`FULL`]
/// (`SYNC_ALL/COMMON -> SYNC_ALL/COMMON`) is present in the batch, collapses
/// all narrower global barriers into that single [`FULL`] barrier. Returns the
/// number of global barriers eliminated.
pub(crate) fn coalesce_globals(globals: &mut Vec<Global>) -> usize {
    let orig = globals.len();
    if orig <= 1 {
        return 0;
    }
    if globals.contains(&FULL) {
        globals.clear();
        globals.push(FULL);
        return orig - 1;
    }
    dedup_globals(globals)
}

/// Deduplicates identical `Global` barriers within a single `Barrier` call
/// while preserving first-seen order. All global barriers in one
/// `ID3D12GraphicsCommandList7::Barrier` call apply at the exact same command
/// list point with no intervening GPU work, so repeating the same `(sync, access)`
/// tuple is redundant. Returns the number of dropped global barriers.
fn dedup_globals(globals: &mut Vec<Global>) -> usize {
    let orig = globals.len();
    if orig <= 1 {
        return 0;
    }
    let mut write = 0usize;
    for read in 0..orig {
        let candidate = globals[read];
        if !globals[..write].contains(&candidate) {
            globals[write] = candidate;
            write += 1;
        }
    }
    globals.truncate(write);
    orig - write
}

/// Deduplicates consecutive identical `Texture` barriers within a single
/// `Barrier` call. Non-consecutive barriers on the same resource are never
/// reordered or merged because texture layout transitions are stateful.
/// When `says` is provided, keeps it 1:1 with `textures` and preserves any
/// `written_layout` mark (`|=`). Returns the number of dropped texture barriers.
fn dedup_textures(textures: &mut Vec<Texture>, mut says: Option<&mut Vec<(usize, bool)>>) -> usize {
    let orig = textures.len();
    if orig <= 1 {
        return 0;
    }
    let mut write = 1usize;
    for read in 1..orig {
        if textures[read] == textures[write - 1] {
            if let Some(says) = says.as_deref_mut() {
                says[write - 1].1 |= says[read].1;
            }
            continue;
        }
        textures[write] = textures[read];
        if let Some(says) = says.as_deref_mut() {
            says[write] = says[read];
        }
        write += 1;
    }
    textures.truncate(write);
    if let Some(says) = says {
        says.truncate(write);
    }
    orig - write
}

/// Deduplicates redundant global barriers and consecutive identical texture
/// barriers within a single enhanced barrier batch. When `says` is provided,
/// keeps it aligned 1:1 with `textures` and preserves any write-layout mark.
/// Returns `(dropped_globals, dropped_textures)`.
pub(crate) fn dedup_barriers(
    globals: &mut Vec<Global>,
    textures: &mut Vec<Texture>,
    says: Option<&mut Vec<(usize, bool)>>,
) -> (usize, usize) {
    (dedup_globals(globals), dedup_textures(textures, says))
}

/// A title call `(count, groups)` on `list`: read, and recorded as one
/// `Barrier` call of its buffer entries as global barriers (those
/// ordering execute-indirect widened for the clamp's read,
/// [`Read::widen`]) and its texture entries as texture barriers (nothing
/// when no entry is left), with the copies of depth textures' twins ahead
/// of and behind it ([`Read::twins`]). The list is told what the entries
/// say of each texture (`HostList::stated`). Whether an entry orders
/// execute-indirect after it.
#[allow(dead_code)]
pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> bool {
    title_groups_with_promote(|| Some(list), || false, count, groups)
}

/// [`title_groups`], promoting a `COMPUTE` host list to `DIRECT` via `promote`
/// before recording whenever the batch contains a graphics-only or
/// `DIRECT_QUEUE_*` texture layout transition or a depth-plane twin pass.
/// Always records `HostList::stated` for every texture barrier in the batch so
/// `HostTexture::layouts()` and cross-queue `Touch` tracking never go stale.
pub(crate) fn title_groups_with_promote<'a>(
    get_list: impl Fn() -> Option<&'a HostList>,
    promote: impl FnOnce() -> bool,
    count: u32,
    groups: *const u8,
) -> bool {
    thread_local! {
        static READ: std::cell::RefCell<Read> = Default::default();
    }
    let Some(mut list) = get_list() else {
        return false;
    };
    READ.with_borrow_mut(|read| {
        self::read(count, groups, read, list.is_compute());
        read.widen();
        read.host_access();
        let has_plane_twin_out = read.twins.iter().any(|t| !t.0 && t.2.plane.is_some());
        if list.is_compute()
            && batch_needs_direct_queue(&read.textures, has_plane_twin_out)
            && promote()
            && let Some(direct) = get_list()
        {
            // Note: `self::read` intentionally ran above with `compute = true`
            // because promotion depends on the decoded `read.textures`/`read.twins`,
            // and re-running `self::read` would double-count diagnostics stats.
            // Any read-only 27/25 <-> 6/1 barrier in this promoted batch safely
            // keeps its conservative `SYNC_COPY` promotion.
            list = direct;
        }
        if !list.is_compute() {
            for t in &mut read.textures {
                *t = sanitize_texture_for_direct(*t);
            }
        }
        read.dedup();
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        for (texture, &(at, says)) in read.textures.iter().zip(&read.says) {
            list.stated(&read.copies[at], texture.sub, texture.layout[1], says);
        }
        if list.is_compute() {
            read.kept.retain_mut(|g| match sanitize_global_for_compute(*g) {
                Some(clean) => {
                    *g = clean;
                    true
                }
                None => false,
            });
            let mut write = 0usize;
            for i in 0..read.textures.len() {
                match sanitize_texture_for_compute(read.textures[i]) {
                    Some(clean) => {
                        read.textures[write] = clean;
                        read.says[write] = read.says[i];
                        write += 1;
                    }
                    None => warn_compute_skipped_layout(read.textures[i].layout),
                }
            }
            read.textures.truncate(write);
            read.says.truncate(write);
            read.dedup();
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let recorded = if read.kept.is_empty() && read.textures.is_empty() {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global and {} texture barriers ({} twins given their depth textures, {} depth textures their twins)",
                    read.kept.len(),
                    read.textures.len(),
                    read.twins.iter().filter(|t| t.0).count(),
                    read.twins.iter().filter(|t| !t.0).count(),
                )
            };
            describe(count, groups, read, &recorded)
        });
        let has_twin_out = read.twins.iter().any(|t| !t.0);
        let has_twin_in = read.twins.iter().any(|t| t.0);
        if has_twin_out {
            list.flush_barriers();
            for (_, at, twin, sub) in read.twins.iter().filter(|t| !t.0) {
                list.twin_out(&read.copies[*at], twin, *sub);
            }
        }
        if !(read.kept.is_empty() && read.textures.is_empty()) {
            #[cfg(feature = "diagnostics")]
            let site = stats::SITE_TITLE;
            #[cfg(not(feature = "diagnostics"))]
            let site = 0;
            if has_twin_in {
                if barrier_coalesce_enabled() {
                    list.queue_barriers(&read.kept, &read.textures, site);
                    list.flush_barriers();
                } else {
                    #[cfg(feature = "diagnostics")]
                    crate::passes::by(stats::SITE_TITLE);
                    list.mark_recorded();
                    record(&list.list7, &read.kept, &read.textures);
                }
            } else if barrier_coalesce_enabled() {
                list.queue_barriers(&read.kept, &read.textures, site);
            } else {
                #[cfg(feature = "diagnostics")]
                crate::passes::by(stats::SITE_TITLE);
                list.mark_recorded();
                record(&list.list7, &read.kept, &read.textures);
            }
            #[cfg(feature = "diagnostics")]
            recorded(list, stats::SITE_TITLE);
        } else if has_twin_in {
            list.flush_barriers();
        }
        if has_twin_in {
            for (_, at, twin, sub) in read.twins.iter().filter(|t| t.0) {
                list.twin_in(&read.copies[*at], twin, *sub);
            }
        }
        // (The list holds the textures from here: `HostList::stated`.)
        read.textures.clear();
        read.copies.clear();
        read.twins.clear();
        read.orders_indirect
    })
}

/// A legacy transition of the title's (`ResourceBarrier`) of title texture
/// `resource` from state `before` to `after`, of one subresource or all
/// (`u32::MAX`): the texture barrier between the layouts the specification
/// gives the two states, with every access either holds, recorded as a
/// title entry is ([`title_groups`]). A title texture is driven by
/// enhanced barriers alone.
pub(crate) fn title_transition(list: &HostList, resource: usize, subresource: u32, before: u32, after: u32) {
    title_transition_with_promote(|| Some(list), || false, resource, subresource, before, after);
}

/// [`title_transition`], promoting a `COMPUTE` host list to `DIRECT` via
/// `promote` when either side's layout requires a `DIRECT` list.
pub(crate) fn title_transition_with_promote<'a>(
    get_list: impl Fn() -> Option<&'a HostList>,
    promote: impl FnOnce() -> bool,
    resource: usize,
    subresource: u32,
    before: u32,
    after: u32,
) {
    let record = TextureRecord {
        sync: [SYNC_ALL, SYNC_ALL],
        access: [ACCESS_COMMON, ACCESS_COMMON],
        layout: [state_layout(before), state_layout(after)],
        resource,
        sub: [subresource, 0, 0, 0, 0, 0],
        flags: 0,
        _pad: 0,
    };
    let group = Group { kind: GROUP_TEXTURE, count: 1, records: std::ptr::from_ref(&record).cast() };
    title_groups_with_promote(get_list, promote, 1, std::ptr::from_ref(&group).cast());
}

/// The title's wait for earlier work (pipeline sync 0x420) on `list`: a
/// global barrier ALL / COMMON to ALL / COMMON.
pub(crate) fn sync_wait(list: &HostList) {
    let _ft = crate::frametime::enter(crate::frametime::Bucket::Barriers);
    let g = if list.is_compute() {
        let Some(clean) = sanitize_global_for_compute(FULL) else { return };
        clean
    } else {
        FULL
    };
    if barrier_coalesce_enabled() {
        #[cfg(feature = "diagnostics")]
        let site = stats::SITE_SYNC;
        #[cfg(not(feature = "diagnostics"))]
        let site = 0;
        list.queue_barriers(&[g], &[], site);
    } else {
        #[cfg(feature = "diagnostics")]
        crate::passes::by(stats::SITE_SYNC);
        list.mark_recorded();
        record(&list.list7, &[g], &[]);
    }
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
}

/// The title's wait for earlier work as [`sync_wait`] records it, into
/// `list`, a list of ours; the error of its cast to
/// `ID3D12GraphicsCommandList7` if that fails (the host device's lists
/// have the interface, `crate::host` `enhanced_barriers`).
#[allow(dead_code)]
pub(crate) fn sync_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    sync_on_for(list, false)
}

/// [`sync_on`], sanitizing for a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command
/// list when `compute` is true.
pub(crate) fn sync_on_for(list: &ID3D12GraphicsCommandList, compute: bool) -> windows::core::Result<()> {
    let g = if compute {
        let Some(clean) = sanitize_global_for_compute(FULL) else { return Ok(()) };
        clean
    } else {
        FULL
    };
    record(&list.cast()?, &[g], &[]);
    Ok(())
}

/// Global barrier ordering overlapping inline buffer copies (`CopyBufferRegion`
/// write-after-write between runs of `copy_runs`).
pub(crate) const INLINE_COPY_BETWEEN: Global =
    Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_DEST, ACCESS_COPY_DEST] };

/// Global barrier making inline buffer copies visible to all subsequent GPU work
/// on the graphics queue (matches [`Wait::CopyAfter`]).
pub(crate) const INLINE_COPY_AFTER: Global =
    Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_DEST, ACCESS_COMMON] };

/// Records enhanced global barriers `globals` into `list`, a command list of
/// ours (nothing for an empty slice).
pub(crate) fn global_on(list: &ID3D12GraphicsCommandList, globals: &[Global]) -> windows::core::Result<()> {
    if globals.is_empty() {
        return Ok(());
    }
    record(&list.cast()?, globals, &[]);
    Ok(())
}

/// What `crate::barriers` keeps of a host list's draws and barrier calls
/// (`crate::host::HostList::barrier_marks`), for the list numbered `id`
/// ([`HostList::id`]): taken anew when the number is not the list's now.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Marks {
    id: u64,
    /// A key of the target set of the list's last draw, and the barrier
    /// calls recorded since ([`drawn`]).
    targets: u64,
    since_draw: u32,
    /// Barrier calls of any kind recorded into the list ([`recorded`],
    /// [`other_barrier`]).
    calls: u64,
    /// The title's barrier calls ordering execute-indirect after them, and
    /// its syncs 0x420 ([`title_ordered_indirect`]).
    ordering: u64,
    /// The layout the title's barriers in this list last stated of each
    /// texture they named ([`stated`]): of the whole texture, or none where
    /// its last entry named a range of subresources.
    stated: std::collections::HashMap<usize, Option<u32>>,
    /// The uses in this list of textures no barrier of the list had named,
    /// each its texture, the host state the use needs and the use's place
    /// in the code: counted when the list is submitted ([`submitted`]).
    pending: Vec<(usize, u32, (&'static str, u32))>,
}

#[cfg(feature = "diagnostics")]
fn marks(list: &HostList) -> std::sync::MutexGuard<'_, Marks> {
    let mut marks = list.barrier_marks();
    let id = list.id();
    if marks.id != id {
        *marks = Marks { id, ..Default::default() };
    }
    marks
}

/// Diagnostics: the layouts a title call states of its textures are kept
/// for the list ([`Marks::stated`]), for [`used`] and
/// [`submitted`]. (A texture a call names both whole and by a range counts
/// as named by the range: the call's order between the two is not kept.)
#[cfg(feature = "diagnostics")]
fn stated(list: &HostList, read: &Read) {
    if read.told.is_empty() && read.ranged_named.is_empty() {
        return;
    }
    let mut marks = marks(list);
    for &(resource, after) in &read.told {
        marks.stated.insert(resource, Some(after));
    }
    for &resource in &read.ranged_named {
        marks.stated.insert(resource, None);
    }
}

/// The host states a texture in layout `layout` (a `D3D12_BARRIER_LAYOUT`)
/// may be used in, by the enhanced barriers specification's table of the
/// accesses each layout is compatible with: shader reads 0x40 | 0x80, depth
/// read 0x20 and write 0x10, render target 0x4, unordered access 0x8, copy
/// destination 0x400 and source 0x800, resolve destination 0x1000 and
/// source 0x2000; as the host has the title's layout ([`side_with_copy_promotion`]). A layout
/// not in the table holds none.
#[cfg(feature = "diagnostics")]
fn layout_holds(layout: u32) -> u32 {
    const SHADER: u32 = 0x40 | 0x80;
    match layout {
        // COMMON; GENERIC_READ.
        0 => SHADER | 0x400 | 0x800,
        1 => SHADER | 0x800,
        // RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL_WRITE and _READ,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST, RESOLVE_SOURCE and _DEST.
        2 => 0x4,
        3 => 0x8,
        4 => 0x10 | 0x20,
        5 => 0x20,
        // (GENERIC_READ on the host, [`side_with_copy_promotion`].)
        6 => SHADER | 0x800,
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        // The back buffer handed to the display: the common layout on the
        // host ([`side_with_copy_promotion`]).
        31 => SHADER | 0x400 | 0x800,
        // The direct queue's COMMON, GENERIC_READ, UNORDERED_ACCESS,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST.
        18 => SHADER | 0x400 | 0x800 | 0x8,
        19 => SHADER | 0x800 | 0x20 | 0x2000,
        20 => 0x8,
        21 => SHADER,
        22 => 0x800,
        23 => 0x400,
        // The compute queue's COMMON, GENERIC_READ, UNORDERED_ACCESS,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST.
        24 => SHADER | 0x400 | 0x800 | 0x8,
        25 => SHADER | 0x800,
        26 => 0x8,
        // (COMPUTE_GENERIC_READ / GENERIC_READ on the host, [`side_with_copy_promotion`].)
        27 => SHADER | 0x800,
        28 => 0x800,
        29 => 0x400,
        _ => 0,
    }
}

/// Diagnostics: a command of the title's in `list` uses title texture
/// `resource` in a way that needs host state `wanted` (the legacy state of
/// the use: a target, a depth target read or written, a shader's read or
/// unordered access, a copy's or resolve's side), at `at` in the code.
/// Counted by what the title's own barriers said of the texture
/// ([`stats::Moved`]): the layer records no layout change for the use, so
/// the layout the title states must hold it. With a barrier of the texture
/// in the list already, by that; else when the list is submitted
/// ([`submitted`]), by the barriers of the lists submitted before it: the
/// title states a list's first use of a texture in a list of its own,
/// recorded when the lists are submitted and submitted ahead of them
/// (`gctx_barrier_record_transition`'s first uses).
#[cfg(feature = "diagnostics")]
pub(crate) fn used(list: &HostList, resource: usize, wanted: u32, at: &'static std::panic::Location<'static>) {
    use stats::Moved;
    let site = (at.file(), at.line());
    let said = {
        let mut marks = marks(list);
        let Some(&said) = marks.stated.get(&resource) else {
            marks.pending.push((resource, wanted, site));
            return;
        };
        said
    };
    count_move(said, wanted, site, [Moved::Stated, Moved::Other, Moved::Ranged]);
}

/// Diagnostics: `list` is submitted, in the title's order. Its uses of
/// textures no barrier of its own had named ([`used`]) are counted
/// by what the lists submitted before it said, and what its own barriers
/// say is kept for the lists after it ([`stats::NAMED`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn submitted(list: &HostList) {
    use stats::Moved;
    let (pending, stated) = {
        let mut marks = marks(list);
        let stated: Vec<(usize, Option<u32>)> = marks.stated.iter().map(|(&r, &s)| (r, s)).collect();
        (std::mem::take(&mut marks.pending), stated)
    };
    if pending.is_empty() && stated.is_empty() {
        return;
    }
    let said: Vec<Option<Option<u32>>> = {
        let mut named = stats::NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        let said = pending.iter().map(|p| named.get(&p.0).copied()).collect();
        named.extend(stated);
        said
    };
    for (&(_, wanted, site), said) in pending.iter().zip(said) {
        match said {
            Some(said) => count_move(said, wanted, site, [Moved::EarlierStated, Moved::EarlierOther, Moved::EarlierRanged]),
            None => count_move(None, wanted, site, [Moved::Never; 3]),
        }
    }
}

/// One use counted ([`stats::MOVED`]): `said`, the layout
/// the title's last barrier left the whole texture in (none: it named a
/// range), holds host state `wanted`, does not, or is none, as `classes`.
#[cfg(feature = "diagnostics")]
fn count_move(said: Option<u32>, wanted: u32, site: (&'static str, u32), classes: [stats::Moved; 3]) {
    // (The common state, no bit: held by the common layouts alone.)
    let holds = |layout: u32| {
        if wanted == 0 { matches!(layout, 0 | 18 | 24) } else { layout_holds(layout) & wanted == wanted }
    };
    let class = match said {
        Some(layout) if holds(layout) => classes[0],
        Some(layout) => {
            let mut other = stats::MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner());
            *other.get_or_insert_with(Default::default).entry((layout, wanted)).or_insert(0) += 1;
            classes[1]
        }
        None => classes[2],
    };
    let mut moved = stats::MOVED.lock().unwrap_or_else(|e| e.into_inner());
    moved.get_or_insert_with(Default::default).entry(site).or_insert([0; 7])[class as usize] += 1;
}

/// A host barrier call of site `site` was recorded into `list`.
#[cfg(feature = "diagnostics")]
pub(crate) fn recorded(list: &HostList, site: usize) {
    stats::add(site, 1);
    let mut marks = marks(list);
    marks.since_draw += 1;
    marks.calls += 1;
}

/// A barrier call of no site above was recorded into `list` (the title's
/// legacy barriers): for [`epochs`] only.
#[cfg(feature = "diagnostics")]
pub(crate) fn other_barrier(list: &HostList) {
    marks(list).calls += 1;
}

/// A title barrier call with an entry ordering execute-indirect after it,
/// or a sync 0x420, was recorded into `list`: for [`epochs`].
#[cfg(feature = "diagnostics")]
pub(crate) fn title_ordered_indirect(list: &HostList) {
    marks(list).ordering += 1;
}

/// The barrier calls of any kind recorded into `list` so far, and the
/// title's calls ordering execute-indirect ([`Marks`]): what
/// `crate::draw::State`'s count of unordered views compares.
#[cfg(feature = "diagnostics")]
pub(crate) fn epochs(list: &HostList) -> (u64, u64) {
    let marks = marks(list);
    (marks.calls, marks.ordering)
}

/// A draw into the target set `targets` (a key of its handles) is
/// recorded into `list`: the barrier calls recorded since the list's last
/// draw into the same set are counted (each may end a render pass that
/// the draws could have shared).
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn(list: &HostList, targets: u64) {
    let mut marks = marks(list);
    if marks.targets == targets {
        stats::add(stats::BETWEEN_DRAWS, u64::from(marks.since_draw));
    }
    marks.targets = targets;
    marks.since_draw = 0;
}

/// What orders the record of an indirect execution of the title's own
/// record on the host (counted).
#[cfg(feature = "diagnostics")]
pub(crate) enum Execution {
    /// Unclamped, the record in an unordered access range bound earlier in
    /// its host list; whether a title barrier ordering execute-indirect
    /// stands after the last such bind.
    Bound(bool),
    /// Unclamped, the record bound as a UAV nowhere earlier in its host
    /// list (written in another list, or not by a shader).
    Elsewhere,
    /// Clamped (the clamp reads the record in a shader).
    Clamped,
}

/// An indirect execution of the title's record, `first` of its host list.
#[cfg(feature = "diagnostics")]
pub(crate) fn execution(e: Execution, first: bool) {
    stats::add(
        match e {
            Execution::Bound(true) => stats::INDIRECT_BOUND_ORDERED,
            Execution::Bound(false) => stats::INDIRECT_BOUND_OPEN,
            Execution::Elsewhere => stats::INDIRECT_ELSEWHERE,
            Execution::Clamped => stats::INDIRECT_CLAMPED,
        },
        1,
    );
    if first {
        stats::add(stats::INDIRECT_FIRST, 1);
    }
}

/// A command binding an unordered access view that a command which may
/// store bound earlier in its host list, with no barrier call between
/// (`indirect`: an indirect execution), counted.
#[cfg(feature = "diagnostics")]
pub(crate) fn unordered(indirect: bool) {
    stats::add(if indirect { stats::UNORDERED_INDIRECT } else { stats::UNORDERED_OTHER }, 1);
}

/// A pipeline sync of the title's: vt+0x418 (`cache`, a cache write-back
/// or invalidate) or vt+0x420 (a wait for earlier work), counted and noted.
#[cfg(feature = "diagnostics")]
pub(crate) fn sync_seen(list: &HostList, cache: bool, flags: u32, control: u32, recorded: &str) {
    stats::add(if cache { stats::SYNC_418 } else { stats::SYNC_420 }, 1);
    list.note_op(|| {
        format!(
            "pipeline sync {} flags {flags:#x} control {control:#x}: {recorded}",
            if cache { "0x418 (caches)" } else { "0x420 (wait for earlier work)" }
        )
    });
}

#[cfg(feature = "diagnostics")]
pub(crate) mod stats {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Global;

    pub(crate) const CALLS: usize = 0;
    pub(crate) const BUFFER_ENTRIES: usize = 1;
    pub(crate) const TEXTURE_ENTRIES: usize = 2;
    pub(crate) const PASSED: usize = 3;
    pub(crate) const DROPPED_BEFORE: usize = 4;
    pub(crate) const DROPPED_AFTER: usize = 5;
    pub(crate) const EMPTY_CALLS: usize = 6;
    pub(crate) const UNKNOWN_GROUPS: usize = 7;
    pub(crate) const UNKNOWN_VALUES: usize = 8;
    pub(crate) const CALLS_ORDERING_INDIRECT: usize = 9;
    pub(crate) const INDIRECT_FIRST: usize = 10;
    pub(crate) const INDIRECT_BOUND_ORDERED: usize = 11;
    pub(crate) const INDIRECT_BOUND_OPEN: usize = 12;
    pub(crate) const INDIRECT_ELSEWHERE: usize = 13;
    pub(crate) const INDIRECT_CLAMPED: usize = 14;
    pub(crate) const SITE_TITLE: usize = 15;
    pub(crate) const SITE_COPY_BEFORE: usize = 16;
    pub(crate) const SITE_COPY_BETWEEN: usize = 17;
    pub(crate) const SITE_COPY_AFTER: usize = 18;
    pub(crate) const SITE_DUMP: usize = 19;
    pub(crate) const SITE_SYNC: usize = 20;
    pub(crate) const BETWEEN_DRAWS: usize = 21;
    pub(crate) const SYNC_418: usize = 22;
    pub(crate) const SYNC_420: usize = 23;
    pub(crate) const SITE_CLAMP_AFTER: usize = 24;
    pub(crate) const UNORDERED_INDIRECT: usize = 25;
    pub(crate) const UNORDERED_OTHER: usize = 26;
    pub(crate) const ANY_ACCESS: usize = 27;
    pub(crate) const TEXTURES_PASSED: usize = 28;
    pub(crate) const TEXTURES_REFUSED: usize = 29;
    pub(crate) const BRACKETS: usize = 30;
    pub(crate) const TWINS_IN: usize = 31;
    pub(crate) const TWINS_OUT: usize = 32;
    pub(crate) const TWINS_NOT: usize = 33;
    const COUNTERS: usize = 34;

    static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
    /// Entries by their four values (all read, kept or not).
    pub(crate) static PAIRS: Mutex<Option<HashMap<Global, u64>>> = Mutex::new(None);
    /// Buffer entries by the object they name.
    pub(crate) static OBJECTS: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

    pub(crate) fn add(c: usize, n: u64) {
        COUNT[c].fetch_add(n, Relaxed);
    }

    /// What the title's barriers said of a texture a command of the
    /// title's uses (`super::used`). The last one in the same list: left the
    /// whole texture in a layout that holds the use; in one that does not;
    /// named a range of its subresources. With none in the list yet, the
    /// last one of the lists submitted before it (`super::submitted`), the
    /// same three. Or no barrier of the title's in a list submitted before
    /// named the texture.
    #[derive(Clone, Copy)]
    pub(crate) enum Moved {
        Stated = 0,
        Other = 1,
        Ranged = 2,
        EarlierStated = 3,
        EarlierOther = 4,
        EarlierRanged = 5,
        Never = 6,
    }
    /// The uses by their place in the code and [`Moved`].
    pub(crate) static MOVED: Mutex<Option<HashMap<(&'static str, u32), [u64; 7]>>> = Mutex::new(None);
    /// Those of [`Moved::Other`] and [`Moved::EarlierOther`] by the
    /// title's layout and the host state the use needs.
    pub(crate) static MOVED_OTHER: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);
    /// The textures a title barrier named in a list submitted so far, each
    /// with the layout the last one left the whole of it in (none: it named
    /// a range), in the order of submission. By the resource object's
    /// address: one made again at an address has what was said of the one
    /// before.
    pub(crate) static NAMED: Mutex<Option<HashMap<usize, Option<u32>>>> = Mutex::new(None);

    /// The barrier lines of the diagnostics report, per frame.
    pub(crate) fn report(frames: f64) {
        let c: Vec<f64> = COUNT.iter().map(|a| a.swap(0, Relaxed) as f64 / frames).collect();
        let pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut objects: Vec<(usize, u64)> = objects.into_iter().collect();
        objects.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        // By address only: the object may have been released since the
        // barriers named it, so it is not read here.
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| format!("{:.1} name the most-named object {object:#x}", n as f64 / frames),
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes), \
             dropped {:.1} with SyncBefore NONE and {:.1} with SyncAfter NONE; of the texture entries {:.1} passed as \
             texture barriers on their host textures and {:.1} not (the host refused the texture; must be 0); {:.1} \
             groups of an unknown type or count and {:.1} entries with a value outside the title's mappings, each \
             made a full barrier; of the buffer entries {most}, {:.1} name {} other objects",
            c[CALLS],
            c[EMPTY_CALLS],
            c[CALLS_ORDERING_INDIRECT],
            c[BUFFER_ENTRIES],
            c[TEXTURE_ENTRIES],
            c[PASSED],
            c[ANY_ACCESS],
            c[DROPPED_BEFORE],
            c[DROPPED_AFTER],
            c[TEXTURES_PASSED],
            c[TEXTURES_REFUSED],
            c[UNKNOWN_GROUPS],
            c[UNKNOWN_VALUES],
            others as f64 / frames,
            objects.len().saturating_sub(1),
        );
        tracing::debug!(
            "  the layer's own on title textures per frame: {:.1} subresource ranges taken to a copy layout and back at \
             a submission (uploads, the copy back, the capture, the present); at the title's barriers of depth \
             textures with a colour twin, {:.1} twins given what the depth texture holds (entering UNORDERED_ACCESS) \
             and {:.1} depth textures what the twin holds (leaving it), {:.1} not given (a range of a depth texture \
             with a stencil plane; must be 0)",
            c[BRACKETS],
            c[TWINS_IN],
            c[TWINS_OUT],
            c[TWINS_NOT],
        );
        {
            let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let other = MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let mut sites: Vec<((&'static str, u32), [u64; 7])> = moved.into_iter().collect();
            sites.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
            let mut all = [0u64; 7];
            for (_, n) in &sites {
                for (a, n) in all.iter_mut().zip(n) {
                    *a += n;
                }
            }
            let per = |n: u64| n as f64 / frames;
            let row = |n: &[u64; 7]| {
                let n: Vec<String> = n.iter().map(|&n| format!("{:.1}", per(n))).collect();
                n.join(" / ")
            };
            let by_site: Vec<String> = sites
                .iter()
                .take(16)
                .map(|((file, line), n)| format!("{}:{line} {}", file.rsplit(['/', '\\']).next().unwrap_or(file), row(n)))
                .collect();
            let mut other: Vec<((u32, u32), u64)> = other.into_iter().collect();
            other.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let other: Vec<String> = other
                .iter()
                .take(8)
                .map(|((layout, wanted), n)| {
                    format!("layout {} for state {wanted:#x} {:.1}", super::layout_name(*layout), per(*n))
                })
                .collect();
            tracing::debug!(
                "  uses of title textures by the title's commands per frame (once a list and texture and kind of use), by \
                 what the title's barriers said of the texture (its last one in the same list left the whole texture \
                 in a layout that holds the use / in one that does not / named a range of it / none in the list yet, \
                 and the last one of the lists submitted before it left it in a layout that holds the use / in one \
                 that does not / named a range of it / no title barrier submitted before named it: a texture the \
                 title does not track, in the common layout): {} in all; by the use's place in the code: {}; those \
                 in a layout that does not hold the use (must be none): {}",
                row(&all),
                by_site.join("; "),
                if other.is_empty() { "none".to_owned() } else { other.join(", ") },
            );
        }
        let mut pairs: Vec<(Global, u64)> = pairs.into_iter().collect();
        pairs.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let all = pairs.len();
        let top: Vec<String> =
            pairs.iter().take(10).map(|(g, n)| format!("{} {:.1}", g.text(), *n as f64 / frames)).collect();
        tracing::debug!(
            "  title barrier entries per frame by their values, the ten most frequent of {all}: {}",
            top.join(", ")
        );
        tracing::debug!(
            "  indirect executions of the title's own record per frame, by what orders the record: {:.1} unclamped \
             with the record in a UAV range bound earlier in its host list, {:.1} of them with a title barrier \
             ordering execute-indirect after the last such bind and {:.1} with none; {:.1} unclamped with the record \
             bound as a UAV nowhere earlier in its host list (written in another list or not by a shader: the dump's \
             scan places them); {:.1} clamped; {:.1} the first of their host list",
            c[INDIRECT_BOUND_ORDERED] + c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_BOUND_ORDERED],
            c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_ELSEWHERE],
            c[INDIRECT_CLAMPED],
            c[INDIRECT_FIRST],
        );
        tracing::debug!(
            "  commands per frame binding an unordered access view that a command which may store bound earlier in \
             the same host list, with no barrier call between: {:.1} indirect executions, {:.1} draws and dispatches \
             (views: textures by resource, buffers by title range, root views by address and set size, a table \
             entry's first view; views a program picks from the heap by index are not seen)",
            c[UNORDERED_INDIRECT],
            c[UNORDERED_OTHER],
        );
        let buffered = super::BARRIER_BATCHES_BUFFERED.swap(0, Relaxed) as f64 / frames;
        let flushed = super::BARRIER_FLUSH_CALLS.swap(0, Relaxed) as f64 / frames;
        let merged_g = super::BARRIER_GLOBALS_MERGED.swap(0, Relaxed) as f64 / frames;
        let merged_t = super::BARRIER_TEXTURES_MERGED.swap(0, Relaxed) as f64 / frames;
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} for the title's groups, {:.1} before, {:.1} between and \
             {:.1} after copies on the card, {:.1} before the dump's copies, {:.1} for pipeline syncs, {:.1} after a \
             clamp; {:.1} of these between \
             two draws of one target set in a host list (an upper bound on the render passes they end); coalescing: \
             {buffered:.1} batches buffered into {flushed:.1} Barrier calls ({merged_g:.1} globals and {merged_t:.1} \
             textures merged); pipeline syncs seen: {:.1} 0x420, {:.1} 0x418",
            c[SITE_TITLE],
            c[SITE_COPY_BEFORE],
            c[SITE_COPY_BETWEEN],
            c[SITE_COPY_AFTER],
            c[SITE_DUMP],
            c[SITE_SYNC],
            c[SITE_CLAMP_AFTER],
            c[BETWEEN_DRAWS],
            c[SYNC_420],
            c[SYNC_418],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::*;

    fn sample_texture(resource: usize, sync: [u32; 2], access: [u32; 2], layout: [u32; 2], flags: u32) -> Texture {
        Texture {
            sync,
            access,
            layout,
            resource: resource as *mut core::ffi::c_void,
            sub: WHOLE,
            flags,
        }
    }

    #[test]
    fn sdk_barrier_constants_match_windows_crate() {
        // Sync bits.
        assert_eq!(SYNC_NONE, D3D12_BARRIER_SYNC_NONE.0 as u32);
        assert_eq!(SYNC_ALL, D3D12_BARRIER_SYNC_ALL.0 as u32);
        assert_eq!(SYNC_INDEX_INPUT, D3D12_BARRIER_SYNC_INDEX_INPUT.0 as u32);
        assert_eq!(SYNC_VERTEX_SHADING, D3D12_BARRIER_SYNC_VERTEX_SHADING.0 as u32);
        assert_eq!(SYNC_PIXEL_SHADING, D3D12_BARRIER_SYNC_PIXEL_SHADING.0 as u32);
        assert_eq!(SYNC_DEPTH_STENCIL, D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 as u32);
        assert_eq!(SYNC_RENDER_TARGET, D3D12_BARRIER_SYNC_RENDER_TARGET.0 as u32);
        assert_eq!(SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32);
        assert_eq!(SYNC_COPY, D3D12_BARRIER_SYNC_COPY.0 as u32);
        assert_eq!(SYNC_RESOLVE, D3D12_BARRIER_SYNC_RESOLVE.0 as u32);
        assert_eq!(SYNC_EXECUTE_INDIRECT, D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0 as u32);
        assert_eq!(SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING.0 as u32);

        // Access bits.
        assert_eq!(ACCESS_COMMON, D3D12_BARRIER_ACCESS_COMMON.0 as u32);
        assert_eq!(ACCESS_VERTEX_BUFFER, D3D12_BARRIER_ACCESS_VERTEX_BUFFER.0 as u32);
        assert_eq!(ACCESS_CONSTANT_BUFFER, D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0 as u32);
        assert_eq!(ACCESS_INDEX_BUFFER, D3D12_BARRIER_ACCESS_INDEX_BUFFER.0 as u32);
        assert_eq!(ACCESS_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET.0 as u32);
        assert_eq!(ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32);
        assert_eq!(ACCESS_DEPTH_STENCIL_WRITE, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE.0 as u32);
        assert_eq!(ACCESS_DEPTH_STENCIL_READ, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0 as u32);
        assert_eq!(ACCESS_SHADER_RESOURCE, D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 as u32);
        assert_eq!(ACCESS_INDIRECT_ARGUMENT, D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0 as u32);
        assert_eq!(ACCESS_COPY_DEST, D3D12_BARRIER_ACCESS_COPY_DEST.0 as u32);
        assert_eq!(ACCESS_COPY_SOURCE, D3D12_BARRIER_ACCESS_COPY_SOURCE.0 as u32);
        assert_eq!(ACCESS_RESOLVE_DEST, D3D12_BARRIER_ACCESS_RESOLVE_DEST.0 as u32);
        assert_eq!(ACCESS_RESOLVE_SOURCE, D3D12_BARRIER_ACCESS_RESOLVE_SOURCE.0 as u32);
        assert_eq!(ACCESS_RTAS_READ, D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0 as u32);
        assert_eq!(ACCESS_SHADING_RATE_SOURCE, D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE.0 as u32);
        assert_eq!(ACCESS_NO_ACCESS, D3D12_BARRIER_ACCESS_NO_ACCESS.0 as u32);

        // Layout values.
        assert_eq!(LAYOUT_UNDEFINED, D3D12_BARRIER_LAYOUT_UNDEFINED.0 as u32);
        assert_eq!(LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_COMMON.0 as u32);
        assert_eq!(LAYOUT_GENERIC_READ, D3D12_BARRIER_LAYOUT_GENERIC_READ.0 as u32);
        assert_eq!(LAYOUT_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32);
        assert_eq!(LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS.0 as u32);
        assert_eq!(LAYOUT_DEPTH_STENCIL_WRITE, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE.0 as u32);
        assert_eq!(LAYOUT_DEPTH_STENCIL_READ, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_READ.0 as u32);
        assert_eq!(LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32);
        assert_eq!(LAYOUT_COPY_SOURCE, D3D12_BARRIER_LAYOUT_COPY_SOURCE.0 as u32);
        assert_eq!(LAYOUT_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST.0 as u32);
        assert_eq!(LAYOUT_RESOLVE_SOURCE, D3D12_BARRIER_LAYOUT_RESOLVE_SOURCE.0 as u32);
        assert_eq!(LAYOUT_RESOLVE_DEST, D3D12_BARRIER_LAYOUT_RESOLVE_DEST.0 as u32);
        assert_eq!(LAYOUT_SHADING_RATE_SOURCE, D3D12_BARRIER_LAYOUT_SHADING_RATE_SOURCE.0 as u32);
        assert_eq!(LAYOUT_DIRECT_GENERIC_READ, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ.0 as u32);

        // READ_ONLY_ACCESS_MASK must exclude every write bit and NO_ACCESS.
        let write_bits = ACCESS_RENDER_TARGET
            | ACCESS_UNORDERED_ACCESS
            | ACCESS_DEPTH_STENCIL_WRITE
            | (D3D12_BARRIER_ACCESS_STREAM_OUTPUT.0 as u32)
            | ACCESS_COPY_DEST
            | ACCESS_RESOLVE_DEST
            | (D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0 as u32)
            | ACCESS_NO_ACCESS;
        assert_eq!(READ_ONLY_ACCESS_MASK & write_bits, 0);
        assert!(!is_read_only_access(ACCESS_COMMON));
        assert!(!is_read_only_access(ACCESS_NO_ACCESS));
        assert!(!is_read_only_access(ACCESS_UNORDERED_ACCESS));
        assert!(is_read_only_access(ACCESS_SHADER_RESOURCE));
        assert!(is_read_only_access(ACCESS_SHADER_RESOURCE | ACCESS_DEPTH_STENCIL_READ));
    }

    #[test]
    fn read_only_shader_resource_same_layout_skips_copy_promotion() {
        // SHADER_RESOURCE -> SHADER_RESOURCE (pixel to compute read): both map
        // to LAYOUT_GENERIC_READ; neither side writes or involves copy.
        let [before, after] = map_texture_sides(
            [LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
            0,
            false,
        );
        assert_eq!(before, (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING));
        assert_eq!(after, (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING));

        // SHADER_RESOURCE -> GENERIC_READ: also same host layout (GENERIC_READ).
        let [before, after] = map_texture_sides(
            [LAYOUT_SHADER_RESOURCE, LAYOUT_GENERIC_READ],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [SYNC_VERTEX_SHADING, SYNC_PIXEL_SHADING],
            0,
            false,
        );
        assert_eq!(before, (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_VERTEX_SHADING));
        assert_eq!(after, (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING));

        // DIRECT_GENERIC_READ -> DIRECT_GENERIC_READ: read-only stays narrow.
        let [before, after] = map_texture_sides(
            [LAYOUT_DIRECT_GENERIC_READ, LAYOUT_DIRECT_GENERIC_READ],
            [ACCESS_SHADER_RESOURCE | ACCESS_DEPTH_STENCIL_READ, ACCESS_SHADER_RESOURCE],
            [SYNC_PIXEL_SHADING | SYNC_DEPTH_STENCIL, SYNC_COMPUTE_SHADING],
            0,
            false,
        );
        assert_eq!(
            before,
            (
                LAYOUT_DIRECT_GENERIC_READ,
                ACCESS_SHADER_RESOURCE | ACCESS_DEPTH_STENCIL_READ,
                SYNC_PIXEL_SHADING | SYNC_DEPTH_STENCIL
            )
        );
        assert_eq!(after, (LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING));
    }

    #[test]
    fn write_to_read_and_read_to_write_preserve_copy_promotion() {
        // Write -> ShaderRead: after MUST gain SYNC_COPY | ACCESS_COPY_SOURCE so
        // unbracketed layer copies see the write.
        let [before, after] = map_texture_sides(
            [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
            [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING],
            0,
            false,
        );
        assert_eq!(before, (LAYOUT_RENDER_TARGET, ACCESS_RENDER_TARGET, SYNC_RENDER_TARGET));
        assert_eq!(
            after,
            (
                LAYOUT_GENERIC_READ,
                ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
                SYNC_PIXEL_SHADING | SYNC_COPY
            )
        );

        // UAV -> ShaderRead: after gains copy visibility.
        let [before, after] = map_texture_sides(
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            0,
            false,
        );
        assert_eq!(before, (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING));
        assert_eq!(
            after,
            (
                LAYOUT_GENERIC_READ,
                ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
                SYNC_COMPUTE_SHADING | SYNC_COPY
            )
        );

        // ShaderRead -> Write (RT): before MUST gain SYNC_COPY | ACCESS_COPY_SOURCE
        // to drain any in-flight layer copy before the RT write (WAR hazard).
        let [before, after] = map_texture_sides(
            [LAYOUT_SHADER_RESOURCE, LAYOUT_RENDER_TARGET],
            [ACCESS_SHADER_RESOURCE, ACCESS_RENDER_TARGET],
            [SYNC_PIXEL_SHADING, SYNC_RENDER_TARGET],
            0,
            false,
        );
        assert_eq!(
            before,
            (
                LAYOUT_GENERIC_READ,
                ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
                SYNC_PIXEL_SHADING | SYNC_COPY
            )
        );
        assert_eq!(after, (LAYOUT_RENDER_TARGET, ACCESS_RENDER_TARGET, SYNC_RENDER_TARGET));

        // UNDEFINED -> ShaderRead: NO_ACCESS is not read-only and layouts differ -> promotes.
        let [before, after] = map_texture_sides(
            [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE],
            [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
            [SYNC_NONE, SYNC_PIXEL_SHADING],
            0,
            false,
        );
        assert_eq!(before, (LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE));
        assert_eq!(
            after,
            (
                LAYOUT_GENERIC_READ,
                ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
                SYNC_PIXEL_SHADING | SYNC_COPY
            )
        );
    }

    #[test]
    fn layout_change_discard_and_explicit_copy_preserve_copy_promotion() {
        // Layout-changing read -> read (DEPTH_STENCIL_READ -> SHADER_RESOURCE):
        // must keep copy promotion so layer copies wait for the layout transition.
        let [before, after] = map_texture_sides(
            [LAYOUT_DEPTH_STENCIL_READ, LAYOUT_SHADER_RESOURCE],
            [ACCESS_DEPTH_STENCIL_READ, ACCESS_SHADER_RESOURCE],
            [SYNC_DEPTH_STENCIL, SYNC_PIXEL_SHADING],
            0,
            false,
        );
        assert_eq!(before, (LAYOUT_DEPTH_STENCIL_READ, ACCESS_DEPTH_STENCIL_READ, SYNC_DEPTH_STENCIL));
        assert_eq!(
            after,
            (
                LAYOUT_GENERIC_READ,
                ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
                SYNC_PIXEL_SHADING | SYNC_COPY
            )
        );

        // Non-zero flags (e.g., DISCARD) stay conservative.
        let [before, after] = map_texture_sides(
            [LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
            1,
            false,
        );
        assert_eq!(before.1, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE);
        assert_eq!(before.2, SYNC_PIXEL_SHADING | SYNC_COPY);
        assert_eq!(after.1, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE);
        assert_eq!(after.2, SYNC_COMPUTE_SHADING | SYNC_COPY);

        // Explicit copy on one side keeps copy promotion.
        let [before, after] = map_texture_sides(
            [LAYOUT_SHADER_RESOURCE, LAYOUT_GENERIC_READ],
            [ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE],
            [SYNC_PIXEL_SHADING | SYNC_COPY, SYNC_COMPUTE_SHADING],
            0,
            false,
        );
        assert_eq!(before.2, SYNC_PIXEL_SHADING | SYNC_COPY);
        assert_eq!(after.1, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE);
        assert_eq!(after.2, SYNC_COMPUTE_SHADING | SYNC_COPY);
    }

    #[test]
    fn adding_shader_resource_in_same_read_layout_promotes_copy_access() {
        // Step 1: DSW -> DGR(DSR). Because `after` has no SHADER_RESOURCE bit,
        // this barrier does NOT promote copy access on the depth buffer.
        let [b1, a1] = map_texture_sides(
            [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_DIRECT_GENERIC_READ],
            [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_READ],
            [SYNC_DEPTH_STENCIL, SYNC_DEPTH_STENCIL],
            0,
            false,
        );
        assert_eq!(b1, (LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL));
        assert_eq!(a1, (LAYOUT_DIRECT_GENERIC_READ, ACCESS_DEPTH_STENCIL_READ, SYNC_DEPTH_STENCIL));

        // Step 2: DGR(DSR) -> DGR(DSR | SR). Same host layout and read-only on
        // both sides, but `before` did NOT hold SHADER_RESOURCE: `after` MUST
        // promote SYNC_COPY | ACCESS_COPY_SOURCE so unbracketed dlssfg copies
        // see the depth write without a RAW hazard.
        let [b2, a2] = map_texture_sides(
            [LAYOUT_DIRECT_GENERIC_READ, LAYOUT_DIRECT_GENERIC_READ],
            [ACCESS_DEPTH_STENCIL_READ, ACCESS_DEPTH_STENCIL_READ | ACCESS_SHADER_RESOURCE],
            [SYNC_DEPTH_STENCIL, SYNC_DEPTH_STENCIL | SYNC_PIXEL_SHADING],
            0,
            false,
        );
        assert_eq!(b2, (LAYOUT_DIRECT_GENERIC_READ, ACCESS_DEPTH_STENCIL_READ, SYNC_DEPTH_STENCIL));
        assert_eq!(
            a2,
            (
                LAYOUT_DIRECT_GENERIC_READ,
                ACCESS_DEPTH_STENCIL_READ | ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
                SYNC_DEPTH_STENCIL | SYNC_PIXEL_SHADING | SYNC_COPY
            )
        );

        // Step 3: DGR(SR) -> DGR(SR) (both sides already holding SHADER_RESOURCE,
        // same host layout, read-only) still narrows cleanly without copy bits.
        let [b3, a3] = map_texture_sides(
            [LAYOUT_DIRECT_GENERIC_READ, LAYOUT_DIRECT_GENERIC_READ],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
            0,
            false,
        );
        assert_eq!(b3, (LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING));
        assert_eq!(a3, (LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING));

        // Step 4: DGR(DSR | SR) -> DGR(DSR) (dropping SHADER_RESOURCE while staying
        // in DGR) drains any in-flight unbracketed copy on `before` before a later
        // DGR(DSR) -> DSW write barrier.
        let [b4, a4] = map_texture_sides(
            [LAYOUT_DIRECT_GENERIC_READ, LAYOUT_DIRECT_GENERIC_READ],
            [ACCESS_DEPTH_STENCIL_READ | ACCESS_SHADER_RESOURCE, ACCESS_DEPTH_STENCIL_READ],
            [SYNC_DEPTH_STENCIL | SYNC_PIXEL_SHADING, SYNC_DEPTH_STENCIL],
            0,
            false,
        );
        assert_eq!(
            b4,
            (
                LAYOUT_DIRECT_GENERIC_READ,
                ACCESS_DEPTH_STENCIL_READ | ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
                SYNC_DEPTH_STENCIL | SYNC_PIXEL_SHADING | SYNC_COPY
            )
        );
        assert_eq!(a4, (LAYOUT_DIRECT_GENERIC_READ, ACCESS_DEPTH_STENCIL_READ, SYNC_DEPTH_STENCIL));
    }

    #[test]
    fn uav_depth_twin_displayed_and_sync_all_normalization() {
        // Regular UAV -> UAV barrier is untouched.
        let [before, after] = map_texture_sides(
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
            [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            0,
            false,
        );
        assert_eq!(before, (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING));
        assert_eq!(after, (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING));

        // Depth texture with unordered twin maps UNORDERED_ACCESS -> COMMON + SYNC_COPY.
        let [before, after] = map_texture_sides(
            [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS],
            [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
            [SYNC_DEPTH_STENCIL, SYNC_COMPUTE_SHADING],
            0,
            true,
        );
        assert_eq!(before, (LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL));
        assert_eq!(after, (LAYOUT_COMMON, ACCESS_COMMON, SYNC_COMPUTE_SHADING | SYNC_COPY));

        // Console DISPLAYED layout maps to COMMON / ACCESS_COMMON / SYNC_ALL.
        let [before, after] = map_texture_sides(
            [LAYOUT_RENDER_TARGET, LAYOUT_DISPLAYED],
            [ACCESS_RENDER_TARGET, ACCESS_COMMON],
            [SYNC_RENDER_TARGET, SYNC_ALL],
            0,
            false,
        );
        assert_eq!(before, (LAYOUT_RENDER_TARGET, ACCESS_RENDER_TARGET, SYNC_RENDER_TARGET));
        assert_eq!(after, (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL));

        // SYNC_ALL combined with extra stage bits normalizes to SYNC_ALL alone.
        assert_eq!(normalize_sync(SYNC_ALL | SYNC_COMPUTE_SHADING), SYNC_ALL);
        assert_eq!(normalize_sync(SYNC_NONE), SYNC_NONE);
        assert_eq!(normalize_sync(SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING), SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING);
    }

    #[test]
    fn dedup_barriers_collapses_duplicates_and_preserves_hazards() {
        let uav_to_srv = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let srv_to_uav = Global {
            sync: [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
        };
        let uav_to_uav = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };

        let mut globals = vec![uav_to_srv, uav_to_srv, srv_to_uav, uav_to_uav, uav_to_srv, uav_to_uav];

        let t_wr = sample_texture(
            0x1000,
            [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING | SYNC_COPY],
            [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
            [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ],
            0,
        );
        let t_rw = sample_texture(
            0x1000,
            [SYNC_PIXEL_SHADING | SYNC_COPY, SYNC_RENDER_TARGET],
            [ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, ACCESS_RENDER_TARGET],
            [LAYOUT_GENERIC_READ, LAYOUT_RENDER_TARGET],
            0,
        );
        let t_uav = sample_texture(
            0x2000,
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
            0,
        );

        // Consecutive duplicates (t_wr, t_wr and t_uav, t_uav) collapse,
        // while non-consecutive t_wr after t_rw is preserved!
        let mut textures = vec![t_wr, t_wr, t_rw, t_wr, t_uav, t_uav];
        let mut says = vec![(0, false), (0, true), (0, true), (0, false), (1, true), (1, true)];

        let (dropped_g, dropped_t) = dedup_barriers(&mut globals, &mut textures, Some(&mut says));
        assert_eq!(dropped_g, 3);
        assert_eq!(globals, vec![uav_to_srv, srv_to_uav, uav_to_uav]);

        assert_eq!(dropped_t, 2);
        assert_eq!(textures, vec![t_wr, t_rw, t_wr, t_uav]);
        // First duplicate pair ORs write flag (false | true == true) so write tracking is never lost.
        assert_eq!(says, vec![(0, true), (0, true), (0, false), (1, true)]);
    }

    #[test]
    fn read_widen_host_access_and_dedup_pipeline() {
        let records = [
            // 3 identical buffer UAV -> SRV barriers (should collapse to 1).
            BufferRecord {
                sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 0x100,
                offset: 0,
                size: u64::MAX,
            },
            BufferRecord {
                sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 0x200,
                offset: 0,
                size: u64::MAX,
            },
            BufferRecord {
                sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 0x300,
                offset: 0,
                size: u64::MAX,
            },
            // Dropped entry: SyncBefore NONE.
            BufferRecord {
                sync: [SYNC_NONE, SYNC_PIXEL_SHADING],
                access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 0x400,
                offset: 0,
                size: u64::MAX,
            },
            // Indirect argument barrier (widened with COMPUTE_SHADING / SHADER_RESOURCE).
            BufferRecord {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
                resource: 0x500,
                offset: 0,
                size: u64::MAX,
            },
            // Incompatible global texture access pair (RT -> SRV): falls back to COMMON -> COMMON.
            BufferRecord {
                sync: [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING],
                access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
                resource: 0x600,
                offset: 0,
                size: u64::MAX,
            },
            // Second incompatible pair with same syncs: after host_access, deduplicates with above!
            BufferRecord {
                sync: [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING],
                access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
                resource: 0x700,
                offset: 0,
                size: u64::MAX,
            },
            // SYNC_ALL combined with another bit: normalized to SYNC_ALL alone.
            BufferRecord {
                sync: [SYNC_ALL | SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 0x800,
                offset: 0,
                size: u64::MAX,
            },
        ];
        let group = Group {
            kind: GROUP_BUFFER,
            count: records.len() as u32,
            records: records.as_ptr().cast(),
        };

        let mut batch = Read::default();
        read(1, std::ptr::from_ref(&group).cast(), &mut batch, false);
        batch.widen();
        batch.host_access();
        batch.dedup();

        assert!(batch.orders_indirect);
        assert_eq!(batch.dropped, [1, 0]);
        assert_eq!(
            batch.kept,
            vec![
                Global {
                    sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                },
                Global {
                    sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE],
                },
                Global {
                    sync: [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING],
                    access: [ACCESS_COMMON, ACCESS_COMMON],
                },
                Global {
                    sync: [SYNC_ALL, SYNC_PIXEL_SHADING],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                },
            ]
        );
    }

    #[test]
    fn sanitize_global_for_compute_strips_graphics_bits_and_enforces_common_rule() {
        // Pure compute + indirect + UAV/SRV/copy barriers are preserved unchanged.
        let pure_compute = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        assert_eq!(sanitize_global_for_compute(pure_compute), Some(pure_compute));

        let copy_to_srv = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
        };
        assert_eq!(sanitize_global_for_compute(copy_to_srv), Some(copy_to_srv));

        // SYNC_ALL_SHADING maps to SYNC_COMPUTE_SHADING.
        let copy_before = Global {
            sync: [SYNC_ALL_SHADING, SYNC_COPY],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        assert_eq!(
            sanitize_global_for_compute(copy_before),
            Some(Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
                access: [ACCESS_COMMON, ACCESS_COMMON],
            })
        );

        // Mixed graphics + compute bits strip graphics bits and reconcile
        // sync <-> access in both directions (SYNC_COPY is illegal with
        // ACCESS_SHADER_RESOURCE, so SYNC_COPY is stripped -> SYNC_COMPUTE_SHADING).
        let mixed = Global {
            sync: [
                SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING | SYNC_VERTEX_SHADING,
                SYNC_RENDER_TARGET | SYNC_COPY | SYNC_DEPTH_STENCIL,
            ],
            access: [
                ACCESS_VERTEX_BUFFER | ACCESS_UNORDERED_ACCESS | ACCESS_INDEX_BUFFER,
                ACCESS_SHADER_RESOURCE | ACCESS_DEPTH_STENCIL_READ | ACCESS_SHADING_RATE_SOURCE,
            ],
        };
        assert_eq!(
            sanitize_global_for_compute(mixed),
            Some(Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            })
        );

        // Graphics-only before access falls back to ACCESS_COMMON, which must pair with
        // ACCESS_COMMON after on global barriers.
        let gfx_before = Global {
            sync: [SYNC_RENDER_TARGET, SYNC_COMPUTE_SHADING],
            access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
        };
        assert_eq!(
            sanitize_global_for_compute(gfx_before),
            Some(Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_COMMON, ACCESS_COMMON],
            })
        );

        // Graphics-only after access falls back to ACCESS_COMMON (valid with specific before).
        let gfx_after = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_RENDER_TARGET],
        };
        assert_eq!(
            sanitize_global_for_compute(gfx_after),
            Some(Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON],
            })
        );

        // FULL is preserved unchanged.
        assert_eq!(sanitize_global_for_compute(FULL), Some(FULL));

        // SYNC_NONE on either side yields None.
        let noop = Global {
            sync: [SYNC_NONE, SYNC_COMPUTE_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        assert_eq!(sanitize_global_for_compute(noop), None);
    }

    #[test]
    fn sanitize_texture_for_compute_remaps_and_drops_graphics_layouts() {
        // Compute-valid layouts are preserved while graphics sync/access bits are stripped.
        // LAYOUT_GENERIC_READ legally holds both SHADER_RESOURCE and COPY_SOURCE (what
        // map_texture_sides produces for shader-read textures), while LAYOUT_SHADER_RESOURCE
        // strips COPY_SOURCE (and therefore SYNC_COPY) because D3D12 forbids COPY_SOURCE there.
        let uav_to_generic_read = sample_texture(
            0x1000,
            [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING | SYNC_COPY],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ],
            0,
        );
        assert_eq!(
            sanitize_texture_for_compute(uav_to_generic_read),
            Some(sample_texture(
                0x1000,
                [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_COPY],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
                [LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ],
                0,
            ))
        );
        let uav_to_srv = sample_texture(
            0x1000,
            [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING | SYNC_COPY],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE],
            0,
        );
        assert_eq!(
            sanitize_texture_for_compute(uav_to_srv),
            Some(sample_texture(
                0x1000,
                [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE],
                0,
            ))
        );

        // LAYOUT_DIRECT_GENERIC_READ is illegal on COMPUTE lists and must NOT
        // be rewritten to LAYOUT_GENERIC_READ (misstating LayoutBefore to D3D12).
        let direct_read = sample_texture(
            0x2000,
            [SYNC_PIXEL_SHADING, SYNC_COPY],
            [ACCESS_SHADER_RESOURCE | ACCESS_DEPTH_STENCIL_READ, ACCESS_COPY_SOURCE],
            [LAYOUT_DIRECT_GENERIC_READ, LAYOUT_COPY_SOURCE],
            0,
        );
        assert_eq!(sanitize_texture_for_compute(direct_read), None);

        // UNDEFINED -> COMMON / COPY_DEST is preserved with SYNC_NONE / ACCESS_NO_ACCESS before.
        let undef_to_copy = sample_texture(
            0x3000,
            [SYNC_NONE, SYNC_COPY],
            [ACCESS_NO_ACCESS, ACCESS_COPY_DEST],
            [LAYOUT_UNDEFINED, LAYOUT_COPY_DEST],
            0,
        );
        assert_eq!(sanitize_texture_for_compute(undef_to_copy), Some(undef_to_copy));

        // Graphics-only layouts on either side are safely skipped (None).
        for bad_pair in [
            [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ],
            [LAYOUT_COMMON, LAYOUT_RENDER_TARGET],
            [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_SHADER_RESOURCE],
            [LAYOUT_SHADER_RESOURCE, LAYOUT_DEPTH_STENCIL_READ],
            [LAYOUT_RESOLVE_SOURCE, LAYOUT_COPY_SOURCE],
            [LAYOUT_COPY_DEST, LAYOUT_RESOLVE_DEST],
            [LAYOUT_SHADING_RATE_SOURCE, LAYOUT_COMMON],
        ] {
            let bad = sample_texture(
                0x4000,
                [SYNC_ALL, SYNC_ALL],
                [ACCESS_COMMON, ACCESS_COMMON],
                bad_pair,
                0,
            );
            assert_eq!(sanitize_texture_for_compute(bad), None, "pair {bad_pair:?} must be skipped");
        }
        assert!(
            !batch_needs_direct_queue(&[uav_to_srv], false),
            "pure compute texture barrier without plane twin_out stays on COMPUTE"
        );
        assert!(
            batch_needs_direct_queue(&[uav_to_srv], true),
            "twin_out with depth plane pass must promote to DIRECT"
        );
    }

    #[test]
    fn compute_rejects_direct_queue_layouts_and_routes_graphics_transitions_to_direct() {
        // Every DIRECT_QUEUE_* layout is invalid on COMPUTE and must not be
        // silently rewritten to a generic layout.
        let direct_layouts = [
            LAYOUT_DIRECT_COMMON,
            LAYOUT_DIRECT_GENERIC_READ,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_SHADER_RESOURCE,
            LAYOUT_DIRECT_COPY_SOURCE,
            LAYOUT_DIRECT_COPY_DEST,
        ];
        for layout in direct_layouts {
            let as_before = sample_texture(
                0x5000,
                [SYNC_ALL, SYNC_COPY],
                [ACCESS_COMMON, ACCESS_COPY_SOURCE],
                [layout, LAYOUT_COPY_SOURCE],
                0,
            );
            let as_after = sample_texture(
                0x5000,
                [SYNC_COPY, SYNC_ALL],
                [ACCESS_COPY_SOURCE, ACCESS_COMMON],
                [LAYOUT_COPY_SOURCE, layout],
                0,
            );
            assert_eq!(
                sanitize_texture_for_compute(as_before),
                None,
                "DIRECT_QUEUE layout {layout} as LayoutBefore must be rejected on COMPUTE"
            );
            assert_eq!(
                sanitize_texture_for_compute(as_after),
                None,
                "DIRECT_QUEUE layout {layout} as LayoutAfter must be rejected on COMPUTE"
            );
            assert!(
                batch_needs_direct_queue(&[as_before], false),
                "DIRECT_QUEUE layout {layout} before must route batch to DIRECT"
            );
            assert!(
                batch_needs_direct_queue(&[as_after], false),
                "DIRECT_QUEUE layout {layout} after must route batch to DIRECT"
            );
            assert!(
                layouts_need_direct_for_access(&[layout], ACCESS_COPY_SOURCE),
                "DIRECT_QUEUE layout {layout} must route copyback to DIRECT"
            );
            for access in [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] {
                assert!(
                    !holds_for(layout, access, true),
                    "DIRECT_QUEUE layout {layout} must never be treated as compatible on COMPUTE for access {access:#x}"
                );
            }
        }

        // COMPUTE_QUEUE_* layouts are valid on COMPUTE and incompatible on DIRECT.
        assert!(holds_for(LAYOUT_COMPUTE_COMMON, ACCESS_COPY_SOURCE, true));
        assert!(holds_for(LAYOUT_COMPUTE_GENERIC_READ, ACCESS_COPY_SOURCE, true));
        assert!(holds_for(LAYOUT_COMPUTE_COPY_SOURCE, ACCESS_COPY_SOURCE, true));
        assert!(holds_for(LAYOUT_COMPUTE_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, true));
        assert!(holds_for(LAYOUT_COMPUTE_COPY_DEST, ACCESS_COPY_DEST, true));
        assert!(!holds_for(LAYOUT_COMPUTE_COMMON, ACCESS_COPY_SOURCE, false));
        assert!(!holds_for(LAYOUT_COMPUTE_GENERIC_READ, ACCESS_SHADER_RESOURCE, false));

        // Graphics-only layouts must route copyback and barrier batches to DIRECT.
        for gfx_layout in [
            LAYOUT_RENDER_TARGET,
            LAYOUT_DEPTH_STENCIL_WRITE,
            LAYOUT_DEPTH_STENCIL_READ,
            LAYOUT_RESOLVE_SOURCE,
            LAYOUT_RESOLVE_DEST,
            LAYOUT_SHADING_RATE_SOURCE,
        ] {
            assert!(
                layouts_need_direct_for_access(&[LAYOUT_COMMON, gfx_layout], ACCESS_COPY_SOURCE),
                "graphics layout {gfx_layout} must route copyback to DIRECT"
            );
            let bar = sample_texture(
                0x6000,
                [SYNC_ALL, SYNC_COPY],
                [ACCESS_COMMON, ACCESS_COPY_SOURCE],
                [gfx_layout, LAYOUT_COPY_SOURCE],
                0,
            );
            assert!(
                batch_needs_direct_queue(&[bar], false),
                "graphics layout {gfx_layout} must route barrier batch to DIRECT"
            );
        }

        // Pure compute-valid layouts (including COMPUTE_QUEUE_*) do not need DIRECT.
        for compute_layout in [
            LAYOUT_UNDEFINED,
            LAYOUT_COMMON,
            LAYOUT_GENERIC_READ,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE,
            LAYOUT_COPY_DEST,
            LAYOUT_COMPUTE_COMMON,
            LAYOUT_COMPUTE_GENERIC_READ,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_SHADER_RESOURCE,
            LAYOUT_COMPUTE_COPY_SOURCE,
            LAYOUT_COMPUTE_COPY_DEST,
        ] {
            assert!(
                !layouts_need_direct_for_access(&[compute_layout], ACCESS_COPY_SOURCE),
                "compute layout {compute_layout} should stay on COMPUTE"
            );
        }
    }

    #[test]
    fn pending_barriers_coalesces_globals_full_and_disjoint_textures() {
        let g1 = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g2 = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
        };
        let t_a = sample_texture(
            0x1000,
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ],
            0,
        );
        let t_b = sample_texture(
            0x2000,
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_GENERIC_READ, LAYOUT_UNORDERED_ACCESS],
            0,
        );
        let t_uav_same = sample_texture(
            0x3000,
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
            0,
        );

        let mut pending = PendingBarriers::default();
        assert!(pending.is_empty());

        let (mg, mt, flushed) = pending.push(&[g1, g2], &[t_a, t_uav_same], 1);
        assert_eq!((mg, mt), (0, 0));
        assert!(flushed.is_empty());

        // Duplicate global g1, identical same-layout texture t_uav_same, and disjoint resource t_b coalesce into one call.
        let (mg, mt, flushed) = pending.push(&[g1], &[t_uav_same, t_b], 2);
        assert_eq!((mg, mt), (1, 1));
        assert!(flushed.is_empty());
        assert_eq!(pending.globals(), &[g1, g2]);
        assert_eq!(pending.textures(), &[t_a, t_uav_same, t_b]);

        // FULL collapses all globals in the pending batch to [FULL]; overlapping t_a_back flushes prior batch first!
        let t_a_back = sample_texture(
            0x1000,
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_GENERIC_READ, LAYOUT_UNORDERED_ACCESS],
            0,
        );
        let (mg, mt, flushed) = pending.push(&[FULL, g2], &[t_a_back], 3);
        assert_eq!((mg, mt), (1, 0));
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].0, vec![g1, g2]);
        assert_eq!(flushed[0].1, vec![t_a, t_uav_same, t_b]);
        assert_eq!(pending.globals(), &[FULL]);
        assert_eq!(pending.textures(), &[t_a_back]);

        // coalesce_globals standalone check.
        let mut stand = vec![g1, g2, g1];
        assert_eq!(coalesce_globals(&mut stand), 1);
        assert_eq!(stand, vec![g1, g2]);
        stand.push(FULL);
        assert_eq!(coalesce_globals(&mut stand), 2);
        assert_eq!(stand, vec![FULL]);

        // Env var parser: enabled by default, disabled only on "0".
        assert!(parse_barrier_coalesce_env(None));
        assert!(parse_barrier_coalesce_env(Some("")));
        assert!(parse_barrier_coalesce_env(Some("1")));
        assert!(!parse_barrier_coalesce_env(Some("0")));
        assert!(!parse_barrier_coalesce_env(Some(" 0 ")));
    }

    fn sample_texture_sub(resource: usize, layout: [u32; 2], sub: [u32; 6]) -> Texture {
        let mut t = sample_texture(
            resource,
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_COMMON, ACCESS_COMMON],
            layout,
            0,
        );
        t.sub = sub;
        t
    }

    fn assert_batch_has_no_overlapping_subresources(textures: &[Texture]) {
        for i in 0..textures.len() {
            for j in (i + 1)..textures.len() {
                assert!(
                    !textures_overlap(&textures[i], &textures[j]),
                    "single Barrier() batch contains overlapping subresources at [{i}] and [{j}]: {:?} vs {:?}",
                    textures[i],
                    textures[j]
                );
            }
        }
    }

    #[test]
    fn pending_barriers_never_emits_overlapping_subresources_in_single_call() {
        let t1 = sample_texture_sub(0x1000, [LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ], WHOLE);
        let t2 = sample_texture_sub(0x1000, [LAYOUT_GENERIC_READ, LAYOUT_UNORDERED_ACCESS], WHOLE);
        let mut emitted: Vec<Vec<Texture>> = Vec::new();
        let mut pending = PendingBarriers::default();

        // Sequence t1 -> t2 -> t1 on the same resource must produce 3 separate legal calls, never [t1, t2, t1].
        for t in [t1, t2, t1] {
            let (_, _, flushed) = pending.push(&[], &[t], 0);
            for (_, ft, _) in flushed {
                assert_batch_has_no_overlapping_subresources(&ft);
                emitted.push(ft);
            }
        }
        let (_, ft, _) = pending.take();
        assert_batch_has_no_overlapping_subresources(&ft);
        emitted.push(ft);
        assert_eq!(emitted, vec![vec![t1], vec![t2], vec![t1]]);

        // Internal overlap inside a single push(&[], &[t1, t2]) also splits cleanly.
        let (_, _, flushed) = pending.push(&[], &[t1, t2], 0);
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].1, vec![t1]);
        assert_eq!(pending.textures(), &[t2]);
        pending.clear();

        // WHOLE vs single subresource 0 (both orders) must flush.
        let sub0 = sample_texture_sub(0x1000, [LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS], [0, 0, 0, 0, 0, 0]);
        let sub1 = sample_texture_sub(0x1000, [LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS], [1, 0, 0, 0, 0, 0]);
        let whole = sample_texture_sub(0x1000, [LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ], WHOLE);

        // Disjoint single subresources 0 and 1 on the same resource coalesce in one call.
        let (_, _, f1) = pending.push(&[], &[sub0], 0);
        let (_, _, f2) = pending.push(&[], &[sub1], 0);
        assert!(f1.is_empty() && f2.is_empty());
        assert_eq!(pending.textures(), &[sub0, sub1]);
        assert_batch_has_no_overlapping_subresources(pending.textures());

        // Appending WHOLE overlaps sub0/sub1 -> flushes [sub0, sub1] first.
        let (_, _, f3) = pending.push(&[], &[whole], 0);
        assert_eq!(f3.len(), 1);
        assert_eq!(f3[0].1, vec![sub0, sub1]);
        assert_eq!(pending.textures(), &[whole]);

        // Appending sub0 after WHOLE -> flushes [whole] first.
        let (_, _, f4) = pending.push(&[], &[sub0], 0);
        assert_eq!(f4.len(), 1);
        assert_eq!(f4[0].1, vec![whole]);
        assert_eq!(pending.textures(), &[sub0]);
        pending.clear();

        // 3D subresource ranges: disjoint mips coalesce, overlapping mips flush.
        let range_m0 = sample_texture_sub(0x2000, [LAYOUT_COMMON, LAYOUT_COPY_DEST], [0, 2, 0, 1, 0, 1]);
        let range_m2 = sample_texture_sub(0x2000, [LAYOUT_COMMON, LAYOUT_COPY_DEST], [2, 2, 0, 1, 0, 1]);
        let range_m1 = sample_texture_sub(0x2000, [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE], [1, 2, 0, 1, 0, 1]);
        let range_s1 = sample_texture_sub(0x2000, [LAYOUT_COMMON, LAYOUT_COPY_DEST], [0, 2, 1, 1, 0, 1]);
        let (_, _, fa) = pending.push(&[], &[range_m0], 0);
        let (_, _, fb) = pending.push(&[], &[range_m2, range_s1], 0);
        assert!(fa.is_empty() && fb.is_empty());
        assert_eq!(pending.textures(), &[range_m0, range_m2, range_s1]);
        assert_batch_has_no_overlapping_subresources(pending.textures());
        let (_, _, fc) = pending.push(&[], &[range_m1], 0);
        assert_eq!(fc.len(), 1);
        assert_eq!(fc[0].1, vec![range_m0, range_m2, range_s1]);
        assert_eq!(pending.textures(), &[range_m1]);

        // Flat index vs 3D range on the same resource conservatively flushes.
        let flat = sample_texture_sub(0x2000, [LAYOUT_SHADER_RESOURCE, LAYOUT_COMMON], [1, 0, 0, 0, 0, 0]);
        let (_, _, fd) = pending.push(&[], &[flat], 0);
        assert_eq!(fd.len(), 1);
        assert_eq!(fd[0].1, vec![range_m1]);
        assert_eq!(pending.textures(), &[flat]);
    }

    /// Authoritative D3D12 Enhanced Barriers Sync <-> Access legality check for
    /// a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list, checking **both**
    /// directions (every access bit has a compatible sync bit AND every
    /// non-`ALL` sync bit has a compatible access bit).
    fn assert_compute_sync_access_legal(sync: u32, access: u32, context: &str) {
        const VALID_ACCESS_FLAGS: u32 = ACCESS_CONSTANT_BUFFER
            | ACCESS_UNORDERED_ACCESS
            | ACCESS_SHADER_RESOURCE
            | ACCESS_INDIRECT_ARGUMENT
            | ACCESS_COPY_DEST
            | ACCESS_COPY_SOURCE
            | ACCESS_RTAS_READ
            | ACCESS_RTAS_WRITE;

        assert_eq!(sync & !COMPUTE_VALID_SYNC, 0, "{context}: non-compute sync bits in {sync:#x}");
        if sync & SYNC_ALL != 0 {
            assert_eq!(sync, SYNC_ALL, "{context}: SYNC_ALL combined with other sync bits: {sync:#x}");
        }
        if sync & SYNC_SPLIT != 0 {
            assert_eq!(sync, SYNC_SPLIT, "{context}: SYNC_SPLIT combined with other sync bits: {sync:#x}");
            assert_eq!(access, ACCESS_NO_ACCESS, "{context}: SYNC_SPLIT must only pair with ACCESS_NO_ACCESS, got {access:#x}");
        }
        if sync == SYNC_NONE {
            assert_eq!(access, ACCESS_NO_ACCESS, "{context}: SYNC_NONE must pair with ACCESS_NO_ACCESS, got {access:#x}");
        }
        if access == ACCESS_NO_ACCESS {
            assert_eq!(
                sync, SYNC_NONE,
                "{context}: ACCESS_NO_ACCESS must pair with SYNC_NONE, got sync {sync:#x}"
            );
            return;
        }
        assert_eq!(access & !VALID_ACCESS_FLAGS, 0, "{context}: non-compute or invalid access bits in {access:#x}");
        if access == ACCESS_COMMON {
            assert_ne!(sync, SYNC_NONE, "{context}: ACCESS_COMMON cannot pair with SYNC_NONE");
            assert_ne!(sync, SYNC_SPLIT, "{context}: ACCESS_COMMON cannot pair with SYNC_SPLIT");
            assert_eq!(
                sync & SYNC_CLEAR_UAV,
                0,
                "{context}: ACCESS_COMMON cannot pair with SYNC_CLEAR_UAV ({sync:#x})"
            );
            return;
        }
        // Direction 1 (Access -> Sync): every bit in `access` must be compatible
        // with at least one bit in `sync` (unless `sync == SYNC_ALL`).
        for &(bit, allowed_non_all_sync, _) in COMPUTE_ACCESS_COMPAT_SYNC {
            if access & bit != 0 {
                let allowed = SYNC_ALL | allowed_non_all_sync;
                assert_ne!(
                    sync & allowed,
                    0,
                    "{context}: access bit {bit:#x} (in {access:#x}) is illegal with sync {sync:#x} (allowed {allowed:#x})"
                );
            }
        }
        // Direction 2 (Sync -> Access): every non-ALL sync bit in `sync` must be
        // compatible with at least one bit in `access`.
        if sync != SYNC_ALL {
            for &(sync_bit, compat_access) in COMPUTE_SYNC_COMPAT_ACCESS {
                if sync & sync_bit != 0 {
                    assert_ne!(
                        access & compat_access,
                        0,
                        "{context}: sync bit {sync_bit:#x} (in {sync:#x}) has no compatible access bit in {access:#x} (needs one of {compat_access:#x})"
                    );
                }
            }
        }
    }

    #[test]
    fn compute_sanitizers_satisfy_d3d12_sync_access_table_for_every_bit_pair() {
        let all_syncs: &[u32] = &[
            SYNC_NONE,
            SYNC_ALL,
            0x2, // SYNC_DRAW
            SYNC_INDEX_INPUT,
            SYNC_VERTEX_SHADING,
            SYNC_PIXEL_SHADING,
            SYNC_DEPTH_STENCIL,
            SYNC_RENDER_TARGET,
            SYNC_COMPUTE_SHADING,
            SYNC_RAYTRACING,
            SYNC_COPY,
            SYNC_RESOLVE,
            SYNC_EXECUTE_INDIRECT,
            SYNC_ALL_SHADING,
            SYNC_NON_PIXEL_SHADING,
            SYNC_EMIT_RTAS_POSTBUILD_INFO,
            SYNC_CLEAR_UAV,
            SYNC_BUILD_RTAS,
            SYNC_COPY_RTAS,
            SYNC_SPLIT,
            // Representative mixed masks
            SYNC_PIXEL_SHADING | SYNC_COPY,
            SYNC_RENDER_TARGET | SYNC_COPY | SYNC_DEPTH_STENCIL,
            SYNC_EXECUTE_INDIRECT | SYNC_PIXEL_SHADING,
            SYNC_SPLIT | SYNC_COPY,
            SYNC_ALL | SYNC_COPY,
        ];
        let all_accesses: &[u32] = &[
            ACCESS_COMMON,
            ACCESS_VERTEX_BUFFER,
            ACCESS_CONSTANT_BUFFER,
            ACCESS_INDEX_BUFFER,
            ACCESS_RENDER_TARGET,
            ACCESS_UNORDERED_ACCESS,
            ACCESS_DEPTH_STENCIL_WRITE,
            ACCESS_DEPTH_STENCIL_READ,
            ACCESS_SHADER_RESOURCE,
            0x100, // STREAM_OUTPUT
            ACCESS_INDIRECT_ARGUMENT,
            ACCESS_COPY_DEST,
            ACCESS_COPY_SOURCE,
            ACCESS_RESOLVE_DEST,
            ACCESS_RESOLVE_SOURCE,
            ACCESS_RTAS_READ,
            ACCESS_RTAS_WRITE,
            ACCESS_SHADING_RATE_SOURCE,
            ACCESS_NO_ACCESS,
            // Representative mixed masks
            ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
            ACCESS_UNORDERED_ACCESS | ACCESS_INDIRECT_ARGUMENT,
            ACCESS_CONSTANT_BUFFER | ACCESS_RTAS_WRITE,
            ACCESS_SHADER_RESOURCE | ACCESS_NO_ACCESS,
        ];

        for &sync in all_syncs {
            for &access in all_accesses {
                // Global barrier (before side and after side).
                let g = Global { sync: [sync, SYNC_COMPUTE_SHADING], access: [access, ACCESS_SHADER_RESOURCE] };
                if let Some(clean) = sanitize_global_for_compute(g) {
                    assert!(clean.global_takes(), "global_takes failed for {g:?} -> {clean:?}");
                    assert_compute_sync_access_legal(clean.sync[0], clean.access[0], &format!("global[0] from ({sync:#x}, {access:#x})"));
                    assert_compute_sync_access_legal(clean.sync[1], clean.access[1], &format!("global[1] from ({sync:#x}, {access:#x})"));
                }
                let g_after = Global { sync: [SYNC_COMPUTE_SHADING, sync], access: [ACCESS_UNORDERED_ACCESS, access] };
                if let Some(clean) = sanitize_global_for_compute(g_after) {
                    assert!(clean.global_takes(), "global_takes failed for {g_after:?} -> {clean:?}");
                    assert_compute_sync_access_legal(clean.sync[0], clean.access[0], &format!("global_after[0] from ({sync:#x}, {access:#x})"));
                    assert_compute_sync_access_legal(clean.sync[1], clean.access[1], &format!("global_after[1] from ({sync:#x}, {access:#x})"));
                }
                // Texture barrier (compute-valid layouts).
                let t = sample_texture(
                    0x1000,
                    [sync, SYNC_COMPUTE_SHADING],
                    [access, ACCESS_SHADER_RESOURCE],
                    [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE],
                    0,
                );
                let clean = sanitize_texture_for_compute(t).expect("COMMON -> SHADER_RESOURCE must sanitize");
                assert_compute_sync_access_legal(clean.sync[0], clean.access[0], &format!("texture[0] from ({sync:#x}, {access:#x})"));
                assert_compute_sync_access_legal(clean.sync[1], clean.access[1], &format!("texture[1] from ({sync:#x}, {access:#x})"));
            }
        }

        // Explicit probe cases:
        // 1. SYNC_COPY is illegal with ACCESS_SHADER_RESOURCE, so it is stripped -> SYNC_COMPUTE_SHADING.
        let copy_srv = sanitize_global_for_compute(Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        })
        .unwrap();
        assert_eq!(copy_srv.sync[1], SYNC_COMPUTE_SHADING);
        assert_eq!(copy_srv.access[1], ACCESS_SHADER_RESOURCE);

        // 2. SYNC_EXECUTE_INDIRECT is illegal with ACCESS_SHADER_RESOURCE -> stripped to SYNC_COMPUTE_SHADING.
        let ind_srv = sanitize_global_for_compute(Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        })
        .unwrap();
        assert_eq!(ind_srv.sync[1], SYNC_COMPUTE_SHADING);

        // 3. SYNC_COMPUTE_SHADING / SYNC_RAYTRACING are illegal with ACCESS_RTAS_WRITE -> stripped to SYNC_BUILD_RTAS.
        let rtas_w = sanitize_global_for_compute(Global {
            sync: [SYNC_COMPUTE_SHADING | SYNC_RAYTRACING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_RTAS_WRITE, ACCESS_SHADER_RESOURCE],
        })
        .unwrap();
        assert_eq!(rtas_w.sync[0], SYNC_BUILD_RTAS);
        assert_eq!(rtas_w.access[0], ACCESS_RTAS_WRITE);

        // 4. SYNC_SPLIT on a layout-changing texture barrier is illegal in D3D12
        //    (split barriers cannot change layouts): real access strips SYNC_SPLIT,
        //    and ACCESS_NO_ACCESS normalizes SYNC_SPLIT -> SYNC_NONE.
        let split_srv = sanitize_texture_for_compute(sample_texture(
            0x1000,
            [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
            [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS],
            0,
        ))
        .unwrap();
        assert_eq!(split_srv.sync[0] & SYNC_SPLIT, 0);
        assert_eq!(split_srv.sync[0], SYNC_COMPUTE_SHADING);

        let split_none = sanitize_texture_for_compute(sample_texture(
            0x1000,
            [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
            [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS],
            0,
        ))
        .unwrap();
        assert_eq!(split_none.sync[0], SYNC_NONE);
        assert_eq!(split_none.access[0], ACCESS_NO_ACCESS);

        // 5. ACCESS_NO_ACCESS on non-UNDEFINED texture with non-SPLIT sync normalizes to SYNC_NONE.
        let no_access_tex = sanitize_texture_for_compute(sample_texture(
            0x1000,
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS],
            0,
        ))
        .unwrap();
        assert_eq!(no_access_tex.sync[0], SYNC_NONE);
        assert_eq!(no_access_tex.access[0], ACCESS_NO_ACCESS);
    }

    #[test]
    fn inline_copy_enhanced_barriers_are_valid_and_order_subsequent_work() {
        // Between overlapping copy runs: COPY -> COPY, COPY_DEST -> COPY_DEST.
        assert_eq!(INLINE_COPY_BETWEEN.sync, [SYNC_COPY, SYNC_COPY]);
        assert_eq!(INLINE_COPY_BETWEEN.access, [ACCESS_COPY_DEST, ACCESS_COPY_DEST]);
        assert!(INLINE_COPY_BETWEEN.known());
        assert!(INLINE_COPY_BETWEEN.global_takes());

        // After inline copies: COPY -> ALL, COPY_DEST -> COMMON (matches Wait::CopyAfter).
        assert_eq!(INLINE_COPY_AFTER.sync, [SYNC_COPY, SYNC_ALL]);
        assert_eq!(INLINE_COPY_AFTER.access, [ACCESS_COPY_DEST, ACCESS_COMMON]);
        assert!(INLINE_COPY_AFTER.known());
        assert!(INLINE_COPY_AFTER.global_takes());
        assert!(INLINE_COPY_AFTER.orders_indirect());
        assert_eq!(INLINE_COPY_AFTER, Wait::CopyAfter.global());
    }

    #[test]
    fn written_layout_includes_compute_queue_write_layouts() {
        assert!(written_layout(LAYOUT_COMPUTE_UNORDERED_ACCESS));
        assert!(written_layout(LAYOUT_COMPUTE_COPY_DEST));
        assert!(!written_layout(LAYOUT_COMPUTE_COMMON));
        assert!(!written_layout(LAYOUT_COMPUTE_GENERIC_READ));
        assert!(!written_layout(LAYOUT_COMPUTE_SHADER_RESOURCE));
        assert!(!written_layout(LAYOUT_COMPUTE_COPY_SOURCE));
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn layout_holds_covers_compute_queue_layouts() {
        const SHADER: u32 = 0x40 | 0x80;
        assert_eq!(layout_holds(LAYOUT_COMPUTE_COMMON), SHADER | 0x400 | 0x800 | 0x8);
        assert_eq!(layout_holds(LAYOUT_COMPUTE_GENERIC_READ), SHADER | 0x800);
        assert_eq!(layout_holds(LAYOUT_COMPUTE_UNORDERED_ACCESS), 0x8);
        assert_eq!(layout_holds(LAYOUT_COMPUTE_SHADER_RESOURCE), SHADER | 0x800);
        assert_eq!(layout_holds(LAYOUT_COMPUTE_SHADER_RESOURCE), layout_holds(LAYOUT_SHADER_RESOURCE));
        assert_eq!(layout_holds(LAYOUT_COMPUTE_COPY_SOURCE), 0x800);
        assert_eq!(layout_holds(LAYOUT_COMPUTE_COPY_DEST), 0x400);
    }

    /// Creates a real D3D12 device supporting Enhanced Barriers for validation
    /// tests, preferring the deterministic WARP software adapter and falling
    /// back to the default hardware adapter.
    fn test_enhanced_barrier_device() -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Device, &'static str)> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12CreateDevice, D3D12_FEATURE_D3D12_OPTIONS12, D3D12_FEATURE_DATA_D3D12_OPTIONS12, ID3D12Device,
        };
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};

        let supports_eb = |dev: &ID3D12Device| -> bool {
            let mut o12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
            // SAFETY: plain CheckFeatureSupport query on a live device.
            unsafe {
                dev.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS12,
                    (&raw mut o12).cast(),
                    size_of_val(&o12) as u32,
                )
            }
            .is_ok()
                && o12.EnhancedBarriersSupported.as_bool()
        };

        // 1. Prefer WARP adapter for deterministic CI validation.
        if let Ok(factory) = unsafe { CreateDXGIFactory1::<IDXGIFactory4>() }
            && let Ok(warp) = unsafe { factory.EnumWarpAdapter::<IDXGIAdapter>() }
        {
            let mut dev: Option<ID3D12Device> = None;
            // SAFETY: creating a D3D12 device on the WARP software adapter.
            if unsafe { D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut dev) }.is_ok()
                && let Some(dev) = dev
                && supports_eb(&dev)
            {
                return Some((dev, "WARP"));
            }
        }

        // 2. Fall back to the default hardware adapter.
        let mut dev: Option<ID3D12Device> = None;
        // SAFETY: creating a D3D12 device on the default adapter.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut dev) }.is_ok()
            && let Some(dev) = dev
            && supports_eb(&dev)
        {
            return Some((dev, "hardware"));
        }

        None
    }

    #[test]
    fn real_d3d12_device_validates_compute_and_direct_sanitized_barriers() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        let Some((device, adapter_kind)) = test_enhanced_barrier_device() else {
            eprintln!("skipping real_d3d12_device_validates_compute_and_direct_sanitized_barriers: no D3D12 device with Enhanced Barriers available");
            return;
        };
        eprintln!("validating enhanced barriers on a D3D12 device ({adapter_kind})");

        let make_list = |kind: D3D12_COMMAND_LIST_TYPE| -> (ID3D12CommandAllocator, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7) {
            // SAFETY: plain allocator and command list creation.
            unsafe {
                let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(kind).unwrap();
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &alloc, None).unwrap();
                let list7: ID3D12GraphicsCommandList7 = list.cast().unwrap();
                (alloc, list, list7)
            }
        };
        let (mut c_alloc, mut c_list, mut c_list7) = make_list(D3D12_COMMAND_LIST_TYPE_COMPUTE);
        let (mut d_alloc, mut d_list, _d_list7) = make_list(D3D12_COMMAND_LIST_TYPE_DIRECT);

        // Committed 2D texture supporting UAV + RT for texture barrier validation.
        let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut tex: Option<ID3D12Resource> = None;
        // SAFETY: plain committed texture creation on the test device.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut tex,
                )
                .unwrap();
        }
        let tex = tex.unwrap();

        let all_syncs: &[u32] = &[
            SYNC_NONE,
            SYNC_ALL,
            0x2, // SYNC_DRAW
            SYNC_INDEX_INPUT,
            SYNC_VERTEX_SHADING,
            SYNC_PIXEL_SHADING,
            SYNC_DEPTH_STENCIL,
            SYNC_RENDER_TARGET,
            SYNC_COMPUTE_SHADING,
            SYNC_RAYTRACING,
            SYNC_COPY,
            SYNC_RESOLVE,
            SYNC_EXECUTE_INDIRECT,
            SYNC_ALL_SHADING,
            SYNC_NON_PIXEL_SHADING,
            SYNC_EMIT_RTAS_POSTBUILD_INFO,
            SYNC_CLEAR_UAV,
            SYNC_BUILD_RTAS,
            SYNC_COPY_RTAS,
            SYNC_SPLIT,
            SYNC_PIXEL_SHADING | SYNC_COPY,
            SYNC_RENDER_TARGET | SYNC_COPY | SYNC_DEPTH_STENCIL,
            SYNC_EXECUTE_INDIRECT | SYNC_PIXEL_SHADING,
            SYNC_COPY | SYNC_COMPUTE_SHADING,
            SYNC_SPLIT | SYNC_COPY,
            SYNC_ALL | SYNC_COPY,
        ];
        let all_accesses: &[u32] = &[
            ACCESS_COMMON,
            ACCESS_VERTEX_BUFFER,
            ACCESS_CONSTANT_BUFFER,
            ACCESS_INDEX_BUFFER,
            ACCESS_RENDER_TARGET,
            ACCESS_UNORDERED_ACCESS,
            ACCESS_DEPTH_STENCIL_WRITE,
            ACCESS_DEPTH_STENCIL_READ,
            ACCESS_SHADER_RESOURCE,
            0x100, // STREAM_OUTPUT
            ACCESS_INDIRECT_ARGUMENT,
            ACCESS_COPY_DEST,
            ACCESS_COPY_SOURCE,
            ACCESS_RESOLVE_DEST,
            ACCESS_RESOLVE_SOURCE,
            ACCESS_RTAS_READ,
            ACCESS_RTAS_WRITE,
            ACCESS_SHADING_RATE_SOURCE,
            ACCESS_NO_ACCESS,
            ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
            ACCESS_UNORDERED_ACCESS | ACCESS_INDIRECT_ARGUMENT,
            ACCESS_CONSTANT_BUFFER | ACCESS_RTAS_WRITE,
            ACCESS_SHADER_RESOURCE | ACCESS_NO_ACCESS,
        ];

        let mut failures: Vec<String> = Vec::new();
        let mut c_open = true;
        let mut c_failed = false;
        let mut check_compute = |label: String, globals: &[Global], textures: &[Texture]| {
            if !c_open {
                if c_failed {
                    let (a, l, l7) = make_list(D3D12_COMMAND_LIST_TYPE_COMPUTE);
                    c_alloc = a;
                    c_list = l;
                    c_list7 = l7;
                    c_failed = false;
                } else {
                    // SAFETY: list was closed cleanly before resetting.
                    unsafe {
                        c_alloc.Reset().unwrap();
                        c_list.Reset(&c_alloc, None).unwrap();
                    }
                }
            }
            record(&c_list7, globals, textures);
            // SAFETY: open command list created for this test.
            let res = unsafe { c_list.Close() };
            c_open = false;
            if let Err(e) = res {
                c_failed = true;
                failures.push(format!("{label}: Close() failed with {e:?}"));
            }
        };

        // 1. Exhaustive sync x access matrix for sanitize_global_for_compute on a real COMPUTE list.
        for &sync in all_syncs {
            for &access in all_accesses {
                let g0 = Global { sync: [sync, SYNC_COMPUTE_SHADING], access: [access, ACCESS_SHADER_RESOURCE] };
                if let Some(clean) = sanitize_global_for_compute(g0) {
                    check_compute(
                        format!("global[before] ({sync:#x}, {access:#x}) -> {clean:?}"),
                        &[clean],
                        &[],
                    );
                }
                let g1 = Global { sync: [SYNC_COMPUTE_SHADING, sync], access: [ACCESS_UNORDERED_ACCESS, access] };
                if let Some(clean) = sanitize_global_for_compute(g1) {
                    check_compute(
                        format!("global[after] ({sync:#x}, {access:#x}) -> {clean:?}"),
                        &[clean],
                        &[],
                    );
                }
            }
        }

        // 2. Exhaustive sync x access x compute layout matrix for sanitize_texture_for_compute on a real COMPUTE list.
        let layout_pairs: &[[u32; 2]] = &[
            [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_COPY_SOURCE],
            [LAYOUT_UNDEFINED, LAYOUT_COPY_DEST],
            [LAYOUT_COMPUTE_COMMON, LAYOUT_COMPUTE_UNORDERED_ACCESS],
        ];
        for &layouts in layout_pairs {
            for &sync in all_syncs {
                for &access in all_accesses {
                    let raw = Texture {
                        sync: [sync, SYNC_COMPUTE_SHADING],
                        access: [access, ACCESS_COMMON],
                        layout: layouts,
                        resource: tex.as_raw(),
                        sub: WHOLE,
                        flags: 0,
                    };
                    if let Some(clean) = sanitize_texture_for_compute(raw) {
                        check_compute(
                            format!("texture[before] layouts={layouts:?} ({sync:#x}, {access:#x}) -> sync={:?} access={:?} layout={:?}", clean.sync, clean.access, clean.layout),
                            &[],
                            &[clean],
                        );
                    }
                    let raw_after = Texture {
                        sync: [SYNC_COMPUTE_SHADING, sync],
                        access: [ACCESS_COMMON, access],
                        layout: layouts,
                        resource: tex.as_raw(),
                        sub: WHOLE,
                        flags: 0,
                    };
                    if let Some(clean) = sanitize_texture_for_compute(raw_after) {
                        check_compute(
                            format!("texture[after] layouts={layouts:?} ({sync:#x}, {access:#x}) -> sync={:?} access={:?} layout={:?}", clean.sync, clean.access, clean.layout),
                            &[],
                            &[clean],
                        );
                    }
                }
            }
        }

        // 3. Real DIRECT list must never fail Close() when bracketing or recording textures
        //    whose tracked layout is any COMPUTE_QUEUE_* layout (24..=29) (object_send,
        //    copyback record_direct_behind, or promoted DIRECT lists).
        let mut d_open = true;
        let mut d_failed = false;
        for compute_layout in [
            LAYOUT_COMPUTE_COMMON,
            LAYOUT_COMPUTE_GENERIC_READ,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_SHADER_RESOURCE,
            LAYOUT_COMPUTE_COPY_SOURCE,
            LAYOUT_COMPUTE_COPY_DEST,
        ] {
            let host_tex = crate::resource::HostTexture::test_with_layout(tex.clone(), compute_layout);
            for access in [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE] {
                let (there, back) = bracket_for(&host_tex, access, false);
                if !d_open {
                    if d_failed {
                        let (a, l, _) = make_list(D3D12_COMMAND_LIST_TYPE_DIRECT);
                        d_alloc = a;
                        d_list = l;
                        d_failed = false;
                    } else {
                        // SAFETY: list was closed cleanly before resetting.
                        unsafe {
                            d_alloc.Reset().unwrap();
                            d_list.Reset(&d_alloc, None).unwrap();
                        }
                    }
                }
                record_textures(&d_list, &there);
                record_textures(&d_list, &back);
                // SAFETY: open direct command list.
                let res = unsafe { d_list.Close() };
                d_open = false;
                if let Err(e) = res {
                    d_failed = true;
                    failures.push(format!(
                        "direct bracket compute_layout={compute_layout} access={access:#x}: Close() failed with {e:?} (there={there:?}, back={back:?})"
                    ));
                }
            }
            // Also validate promoted/default DIRECT sanitization of EVERY sync bit subset
            // x access bit subset that is raw-valid on a COMPUTE list for layouts 24..=29
            // (both before and after sides, plus same-layout).
            let allowed_access_mask = compute_layout_allowed_access(compute_layout);
            let allowed_bits: Vec<u32> = [
                ACCESS_SHADER_RESOURCE,
                ACCESS_UNORDERED_ACCESS,
                ACCESS_COPY_SOURCE,
                ACCESS_COPY_DEST,
            ]
            .into_iter()
            .filter(|&b| allowed_access_mask & b != 0)
            .collect();
            let mut valid_accesses = vec![ACCESS_COMMON, ACCESS_NO_ACCESS];
            for mask in 1usize..(1usize << allowed_bits.len()) {
                let mut acc = 0u32;
                for (bit_i, &bit) in allowed_bits.iter().enumerate() {
                    if (mask & (1usize << bit_i)) != 0 {
                        acc |= bit;
                    }
                }
                valid_accesses.push(acc);
            }
            const COMPUTE_TEX_SYNC_BITS: [u32; 6] = [
                SYNC_COMPUTE_SHADING,
                SYNC_RAYTRACING,
                SYNC_COPY,
                SYNC_EMIT_RTAS_POSTBUILD_INFO,
                SYNC_CLEAR_UAV,
                SYNC_BUILD_RTAS,
            ];
            let sync_access_pair_valid_on_compute = |sync: u32, access: u32| -> bool {
                if access == ACCESS_NO_ACCESS {
                    return sync == SYNC_NONE;
                }
                if sync == SYNC_NONE {
                    return false;
                }
                if sync == SYNC_ALL {
                    return true;
                }
                if access == ACCESS_COMMON {
                    return (sync & SYNC_CLEAR_UAV) == 0;
                }
                for &(sync_bit, compat_access) in COMPUTE_SYNC_COMPAT_ACCESS {
                    if (sync & sync_bit) != 0 && (access & compat_access) == 0 {
                        return false;
                    }
                }
                for &(access_bit, compat_sync, _) in COMPUTE_ACCESS_COMPAT_SYNC {
                    if (access & access_bit) != 0 && (sync & compat_sync) == 0 {
                        return false;
                    }
                }
                true
            };
            let mut raw_checked = 0usize;
            for &access in &valid_accesses {
                let mut sync_candidates = vec![SYNC_NONE, SYNC_ALL];
                for mask in 1usize..(1usize << COMPUTE_TEX_SYNC_BITS.len()) {
                    let mut sync = 0u32;
                    for (bit_i, &bit) in COMPUTE_TEX_SYNC_BITS.iter().enumerate() {
                        if (mask & (1usize << bit_i)) != 0 {
                            sync |= bit;
                        }
                    }
                    sync_candidates.push(sync);
                }
                for sync in sync_candidates {
                    if !sync_access_pair_valid_on_compute(sync, access) {
                        continue;
                    }
                    let mut variants = vec![
                        (
                            "before",
                            Texture {
                                sync: [sync, SYNC_ALL],
                                access: [access, ACCESS_COMMON],
                                layout: [compute_layout, LAYOUT_COMMON],
                                resource: tex.as_raw(),
                                sub: WHOLE,
                                flags: 0,
                            },
                        ),
                        (
                            "after",
                            Texture {
                                sync: [SYNC_ALL, sync],
                                access: [ACCESS_COMMON, access],
                                layout: [LAYOUT_COMMON, compute_layout],
                                resource: tex.as_raw(),
                                sub: WHOLE,
                                flags: 0,
                            },
                        ),
                    ];
                    if sync != SYNC_NONE {
                        variants.push((
                            "same",
                            Texture {
                                sync: [sync, SYNC_ALL],
                                access: [access, ACCESS_COMMON],
                                layout: [compute_layout, compute_layout],
                                resource: tex.as_raw(),
                                sub: WHOLE,
                                flags: 0,
                            },
                        ));
                    }
                    for (side, raw) in variants {
                        // First confirm the raw barrier is valid on a real COMPUTE list.
                        if !c_open {
                            if c_failed {
                                let (a, l, l7) = make_list(D3D12_COMMAND_LIST_TYPE_COMPUTE);
                                c_alloc = a;
                                c_list = l;
                                c_list7 = l7;
                                c_failed = false;
                            } else {
                                // SAFETY: list was closed cleanly before resetting.
                                unsafe {
                                    c_alloc.Reset().unwrap();
                                    c_list.Reset(&c_alloc, None).unwrap();
                                }
                            }
                        }
                        record(&c_list7, &[], &[raw]);
                        let raw_res = unsafe { c_list.Close() };
                        c_open = false;
                        if raw_res.is_err() {
                            c_failed = true;
                            continue;
                        }
                        raw_checked += 1;
                        let sanitized = sanitize_texture_for_direct(raw);
                        assert!(
                            !is_compute_queue_layout(sanitized.layout[0]) && !is_compute_queue_layout(sanitized.layout[1]),
                            "sanitize_texture_for_direct left COMPUTE_QUEUE_* layout in {:?}",
                            sanitized.layout
                        );
                        if !d_open {
                            if d_failed {
                                let (a, l, _) = make_list(D3D12_COMMAND_LIST_TYPE_DIRECT);
                                d_alloc = a;
                                d_list = l;
                                d_failed = false;
                            } else {
                                // SAFETY: list was closed cleanly before resetting.
                                unsafe {
                                    d_alloc.Reset().unwrap();
                                    d_list.Reset(&d_alloc, None).unwrap();
                                }
                            }
                        }
                        record_textures(&d_list, &[sanitized]);
                        let res = unsafe { d_list.Close() };
                        d_open = false;
                        if let Err(e) = res {
                            d_failed = true;
                            failures.push(format!(
                                "direct sanitized[{side}] compute_layout={compute_layout} sync={sync:#x} access={access:#x} -> {sanitized:?}: Close() failed with {e:?}"
                            ));
                        }
                    }
                }
            }
            assert!(
                raw_checked > 0,
                "expected at least one raw-valid COMPUTE barrier for compute_layout={compute_layout}"
            );
            // Default path (`compute_is_compute = false`) must never emit COMPUTE_QUEUE_* initial layouts,
            // and CreateCommittedResource3 must accept the mapped initial layout on the real device.
            let initial_layout = made_in_for(compute_layout, false, false);
            assert!(
                !is_compute_queue_layout(initial_layout),
                "made_in_for with compute_is_compute=false emitted COMPUTE_QUEUE_* layout for {compute_layout}"
            );
            if let Ok(dev10) = device.cast::<ID3D12Device10>() {
                let desc1 = D3D12_RESOURCE_DESC1 {
                    Dimension: tex_desc.Dimension,
                    Alignment: tex_desc.Alignment,
                    Width: tex_desc.Width,
                    Height: tex_desc.Height,
                    DepthOrArraySize: tex_desc.DepthOrArraySize,
                    MipLevels: tex_desc.MipLevels,
                    Format: tex_desc.Format,
                    SampleDesc: tex_desc.SampleDesc,
                    Layout: tex_desc.Layout,
                    Flags: tex_desc.Flags,
                    SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
                };
                let mut created: Option<ID3D12Resource> = None;
                // SAFETY: plain committed resource creation on the test device.
                let mk = unsafe {
                    dev10.CreateCommittedResource3(
                        &heap_props,
                        D3D12_HEAP_FLAG_NONE,
                        &desc1,
                        D3D12_BARRIER_LAYOUT(initial_layout as i32),
                        None,
                        None::<&ID3D12ProtectedResourceSession>,
                        None,
                        &mut created,
                    )
                };
                if let Err(e) = mk {
                    failures.push(format!(
                        "CreateCommittedResource3 rejected made_in_for({compute_layout}, false, false) = {initial_layout}: {e:?}"
                    ));
                }
            }
        }

        let mut unique: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for f in &failures {
            if let Some((_, rest)) = f.split_once(" -> ") {
                unique.insert(rest.to_owned());
            } else {
                unique.insert(f.clone());
            }
        }
        assert!(
            failures.is_empty(),
            "{} real-device Close() validation failure(s) ({} unique outputs) on {adapter_kind}:\n{}",
            failures.len(),
            unique.len(),
            unique.iter().take(60).cloned().collect::<Vec<_>>().join("\n")
        );
    }

    #[test]
    fn direct_list_brackets_never_emit_compute_queue_layouts() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        let Some((device, adapter_kind)) = test_enhanced_barrier_device() else {
            eprintln!("skipping direct_list_brackets_never_emit_compute_queue_layouts: no D3D12 device with Enhanced Barriers");
            return;
        };
        let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 32,
            Height: 32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut tex: Option<ID3D12Resource> = None;
        // SAFETY: plain texture creation on the test device.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut tex,
                )
                .unwrap();
        }
        let tex = tex.unwrap();
        for layout in [
            LAYOUT_COMPUTE_COMMON,
            LAYOUT_COMPUTE_GENERIC_READ,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_SHADER_RESOURCE,
            LAYOUT_COMPUTE_COPY_SOURCE,
            LAYOUT_COMPUTE_COPY_DEST,
        ] {
            let host_tex = crate::resource::HostTexture::test_with_layout(tex.clone(), layout);
            for access in [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE] {
                let (there, back) = bracket_for(&host_tex, access, false);
                for b in there.iter().chain(back.iter()) {
                    assert!(
                        !(24..=29).contains(&b.layout[0]) && !(24..=29).contains(&b.layout[1]),
                        "DIRECT bracket emitted COMPUTE_QUEUE_* layout {:?} for tracked layout {layout} / access {access:#x}",
                        b.layout
                    );
                }
                // SAFETY: plain DIRECT allocator & command list.
                let (alloc, list): (ID3D12CommandAllocator, ID3D12GraphicsCommandList) = unsafe {
                    let a = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let l = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
                    (a, l)
                };
                record_textures(&list, &there);
                record_textures(&list, &back);
                let res = unsafe { list.Close() };
                drop(alloc);
                assert!(
                    res.is_ok(),
                    "DIRECT Close() failed on {adapter_kind} for tracked layout {layout} access {access:#x}: {res:?}"
                );
            }
        }
    }

    #[test]
    fn twin_copy_direction_handles_compute_unordered_access() {
        // Entering unordered access (generic or compute-queue-specific) copies depth -> twin.
        assert_eq!(twin_copy_direction(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS), Some(true));
        assert_eq!(twin_copy_direction(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COMPUTE_UNORDERED_ACCESS), Some(true));
        assert_eq!(twin_copy_direction(LAYOUT_SHADER_RESOURCE, LAYOUT_COMPUTE_UNORDERED_ACCESS), Some(true));

        // Leaving unordered access (generic or compute-queue-specific) copies twin -> depth.
        assert_eq!(twin_copy_direction(LAYOUT_UNORDERED_ACCESS, LAYOUT_DEPTH_STENCIL_WRITE), Some(false));
        assert_eq!(twin_copy_direction(LAYOUT_COMPUTE_UNORDERED_ACCESS, LAYOUT_DEPTH_STENCIL_WRITE), Some(false));
        assert_eq!(twin_copy_direction(LAYOUT_COMPUTE_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE), Some(false));

        // Staying within unordered access (including generic <-> compute UAV) emits no twin copy.
        assert_eq!(twin_copy_direction(LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS), None);
        assert_eq!(twin_copy_direction(LAYOUT_COMPUTE_UNORDERED_ACCESS, LAYOUT_COMPUTE_UNORDERED_ACCESS), None);
        assert_eq!(twin_copy_direction(LAYOUT_UNORDERED_ACCESS, LAYOUT_COMPUTE_UNORDERED_ACCESS), None);
        assert_eq!(twin_copy_direction(LAYOUT_COMPUTE_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS), None);

        // Crossing UNDEFINED or non-UAV layouts emits no twin copy.
        assert_eq!(twin_copy_direction(LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS), None);
        assert_eq!(twin_copy_direction(LAYOUT_UNDEFINED, LAYOUT_COMPUTE_UNORDERED_ACCESS), None);
        assert_eq!(twin_copy_direction(LAYOUT_UNORDERED_ACCESS, LAYOUT_UNDEFINED), None);
        assert_eq!(twin_copy_direction(LAYOUT_COMPUTE_UNORDERED_ACCESS, LAYOUT_UNDEFINED), None);
        assert_eq!(twin_copy_direction(LAYOUT_DEPTH_STENCIL_READ, LAYOUT_SHADER_RESOURCE), None);
    }

    #[test]
    fn real_d3d12_device_validates_coalesced_direct_barriers() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        let Some((device, adapter_kind)) = test_enhanced_barrier_device() else {
            eprintln!(
                "skipping real_d3d12_device_validates_coalesced_direct_barriers: no D3D12 device with Enhanced Barriers"
            );
            return;
        };
        let Some((alloc, list)) = HostList::test_direct_list_on(&device) else {
            eprintln!(
                "skipping real_d3d12_device_validates_coalesced_direct_barriers: could not create DIRECT HostList"
            );
            return;
        };

        let make_tex = |mips: u16| -> ID3D12Resource {
            let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 64,
                DepthOrArraySize: 1,
                MipLevels: mips,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut tex: Option<ID3D12Resource> = None;
            // SAFETY: plain committed 2D texture creation on the test device.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap_props,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut tex,
                    )
                    .unwrap();
            }
            tex.unwrap()
        };
        let tex_a = make_tex(2);
        let tex_b = make_tex(1);

        let tex_bar = |res: &ID3D12Resource, sync: [u32; 2], access: [u32; 2], layout: [u32; 2], sub: [u32; 6]| Texture {
            sync,
            access,
            layout,
            resource: res.as_raw(),
            sub,
            flags: 0,
        };
        let sub0: [u32; 6] = [0, 0, 0, 0, 0, 0];
        let sub1: [u32; 6] = [1, 0, 0, 0, 0, 0];

        let g_uav_to_srv = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g_copy_to_cs = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
        };

        let mut list_open = true;
        let mut run_case = |name: &str, f: &dyn Fn(&HostList)| {
            if !list_open {
                list.test_clear();
                // SAFETY: list was closed cleanly on the prior case.
                unsafe {
                    alloc.Reset().unwrap();
                    list.list.Reset(&alloc, None).unwrap();
                }
            }
            f(&list);
            list.flush_barriers();
            assert!(!list.has_pending_barriers(), "{name}: pending barriers must be empty after flush");
            assert!(!list.untouched(), "{name}: flushed barriers must mark the HostList recorded");
            // SAFETY: open DIRECT command list created for this test.
            let closed = unsafe { list.list.Close() };
            list_open = false;
            assert!(closed.is_ok(), "{name}: DIRECT Close() failed on {adapter_kind}: {closed:?}");
        };

        // 1. Merged multi-global + disjoint textures coalesced into one Barrier() call.
        run_case("merged_multi_global_and_disjoint_textures", &|l| {
            let t_a = tex_bar(
                &tex_a,
                [SYNC_ALL, SYNC_COMPUTE_SHADING],
                [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS],
                [LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS],
                WHOLE,
            );
            let t_b = tex_bar(
                &tex_b,
                [SYNC_ALL, SYNC_COPY],
                [ACCESS_COMMON, ACCESS_COPY_DEST],
                [LAYOUT_COMMON, LAYOUT_COPY_DEST],
                WHOLE,
            );
            let mut probe = PendingBarriers::default();
            let (_, _, f1) = probe.push(&[g_uav_to_srv], &[t_a], 0);
            let (mg, _, f2) = probe.push(&[g_uav_to_srv, g_copy_to_cs], &[t_b], 0);
            assert!(f1.is_empty() && f2.is_empty());
            assert_eq!(mg, 1);
            assert_eq!(probe.globals().len(), 2);
            assert_eq!(probe.textures().len(), 2);

            l.queue_barriers(&[g_uav_to_srv], &[t_a], 0);
            l.queue_barriers(&[g_uav_to_srv, g_copy_to_cs], &[t_b], 0);
            assert!(l.has_pending_barriers());
        });

        // 2. FULL collapse merges prior narrower globals into a single FULL alongside disjoint textures.
        run_case("full_global_collapse", &|l| {
            let t_a = tex_bar(
                &tex_a,
                [SYNC_ALL, SYNC_PIXEL_SHADING],
                [ACCESS_COMMON, ACCESS_SHADER_RESOURCE],
                [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE],
                WHOLE,
            );
            let t_b = tex_bar(
                &tex_b,
                [SYNC_ALL, SYNC_COPY],
                [ACCESS_COMMON, ACCESS_COPY_SOURCE],
                [LAYOUT_COMMON, LAYOUT_COPY_SOURCE],
                WHOLE,
            );
            let mut probe = PendingBarriers::default();
            let _ = probe.push(&[g_uav_to_srv, g_copy_to_cs], &[t_a], 0);
            let (mg, _, f2) = probe.push(&[FULL, g_copy_to_cs], &[t_b], 0);
            assert!(f2.is_empty());
            assert_eq!(mg, 3);
            assert_eq!(probe.globals(), &[FULL]);
            assert_eq!(probe.textures().len(), 2);

            l.queue_barriers(&[g_uav_to_srv, g_copy_to_cs], &[t_a], 0);
            l.queue_barriers(&[FULL, g_copy_to_cs], &[t_b], 0);
            assert!(l.has_pending_barriers());
        });

        // 3. Overlap-triggered flush split: disjoint subresources coalesce, then WHOLE overlap splits,
        //    plus intra-batch overlap on the same resource splits cleanly into separate Barrier() calls.
        run_case("overlap_triggered_flush_split", &|l| {
            let t_a_sub0 = tex_bar(
                &tex_a,
                [SYNC_ALL, SYNC_COPY],
                [ACCESS_COMMON, ACCESS_COPY_DEST],
                [LAYOUT_COMMON, LAYOUT_COPY_DEST],
                sub0,
            );
            let t_a_sub1 = tex_bar(
                &tex_a,
                [SYNC_ALL, SYNC_COPY],
                [ACCESS_COMMON, ACCESS_COPY_DEST],
                [LAYOUT_COMMON, LAYOUT_COPY_DEST],
                sub1,
            );
            let t_a_whole = tex_bar(
                &tex_a,
                [SYNC_COPY, SYNC_PIXEL_SHADING],
                [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
                [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE],
                WHOLE,
            );
            let t_b_1 = tex_bar(
                &tex_b,
                [SYNC_ALL, SYNC_COPY],
                [ACCESS_COMMON, ACCESS_COPY_DEST],
                [LAYOUT_COMMON, LAYOUT_COPY_DEST],
                WHOLE,
            );
            let t_b_2 = tex_bar(
                &tex_b,
                [SYNC_COPY, SYNC_COMPUTE_SHADING],
                [ACCESS_COPY_DEST, ACCESS_UNORDERED_ACCESS],
                [LAYOUT_COPY_DEST, LAYOUT_UNORDERED_ACCESS],
                WHOLE,
            );
            let mut probe = PendingBarriers::default();
            assert!(probe.push(&[], &[t_a_sub0], 0).2.is_empty());
            assert!(probe.push(&[], &[t_a_sub1], 0).2.is_empty());
            assert_eq!(probe.push(&[], &[t_a_whole], 0).2.len(), 1);
            assert_eq!(probe.push(&[], &[t_b_1, t_b_2], 0).2.len(), 1);

            l.queue_barriers(&[], &[t_a_sub0], 0);
            l.queue_barriers(&[], &[t_a_sub1], 0);
            l.queue_barriers(&[], &[t_a_whole], 0);
            l.queue_barriers(&[], &[t_b_1, t_b_2], 0);
        });

        // 4. Split-barrier begin/end pairs (layout-changing RT -> SRV interleaved across two textures,
        //    plus same-layout UAV -> UAV split pair).
        run_case("split_barrier_begin_end_pairs", &|l| {
            let t_a_to_rt = tex_bar(
                &tex_a,
                [SYNC_ALL, SYNC_RENDER_TARGET],
                [ACCESS_COMMON, ACCESS_RENDER_TARGET],
                [LAYOUT_COMMON, LAYOUT_RENDER_TARGET],
                WHOLE,
            );
            let t_b_to_copy = tex_bar(
                &tex_b,
                [SYNC_ALL, SYNC_COPY],
                [ACCESS_COMMON, ACCESS_COPY_DEST],
                [LAYOUT_COMMON, LAYOUT_COPY_DEST],
                WHOLE,
            );
            let t_a_begin = tex_bar(
                &tex_a,
                [SYNC_RENDER_TARGET, SYNC_SPLIT],
                [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
                [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
                WHOLE,
            );
            let t_b_begin = tex_bar(
                &tex_b,
                [SYNC_COPY, SYNC_SPLIT],
                [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
                [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE],
                WHOLE,
            );
            let t_a_end = tex_bar(
                &tex_a,
                [SYNC_SPLIT, SYNC_PIXEL_SHADING],
                [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
                [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
                WHOLE,
            );
            let t_b_end = tex_bar(
                &tex_b,
                [SYNC_SPLIT, SYNC_PIXEL_SHADING],
                [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
                [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE],
                WHOLE,
            );
            let t_a_to_uav = tex_bar(
                &tex_a,
                [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
                [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
                [LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS],
                WHOLE,
            );
            let t_a_uav_begin = tex_bar(
                &tex_a,
                [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
                [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
                [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
                WHOLE,
            );
            let t_a_uav_end = tex_bar(
                &tex_a,
                [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
                [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
                [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
                WHOLE,
            );
            // Verify begin/end pairs on the same resource force a flush split between begin and end,
            // while disjoint begins coalesce together and disjoint ends coalesce together.
            let mut probe = PendingBarriers::default();
            assert!(probe.push(&[], &[t_a_begin], 0).2.is_empty());
            assert!(probe.push(&[], &[t_b_begin], 0).2.is_empty());
            let (_, _, f_end) = probe.push(&[], &[t_a_end], 0);
            assert_eq!(f_end.len(), 1);
            assert_eq!(f_end[0].1, vec![t_a_begin, t_b_begin]);
            assert!(probe.push(&[], &[t_b_end], 0).2.is_empty());
            assert_eq!(probe.textures(), &[t_a_end, t_b_end]);

            l.queue_barriers(&[], &[t_a_to_rt, t_b_to_copy], 0);
            l.queue_barriers(&[], &[t_a_begin], 0);
            l.queue_barriers(&[], &[t_b_begin], 0);
            l.queue_barriers(&[], &[t_a_end], 0);
            l.queue_barriers(&[], &[t_b_end], 0);
            l.queue_barriers(&[], &[t_a_to_uav], 0);
            l.queue_barriers(&[], &[t_a_uav_begin], 0);
            l.queue_barriers(&[], &[t_a_uav_end], 0);
        });

        // 5. UAV write followed by read on the same resource (both dedicated UAV -> SRV layout
        //    transition with identical UAV-sync dedup and same-layout DIRECT_QUEUE_COMMON UAV -> SRV).
        run_case("uav_write_followed_by_read_same_resource", &|l| {
            let t_a_to_uav = tex_bar(
                &tex_a,
                [SYNC_ALL, SYNC_COMPUTE_SHADING],
                [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS],
                [LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS],
                WHOLE,
            );
            let t_a_uav_sync = tex_bar(
                &tex_a,
                [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
                [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
                WHOLE,
            );
            let t_a_uav_to_srv = tex_bar(
                &tex_a,
                [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE],
                WHOLE,
            );
            let t_b_to_direct_common = tex_bar(
                &tex_b,
                [SYNC_ALL, SYNC_COMPUTE_SHADING],
                [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS],
                [LAYOUT_COMMON, LAYOUT_DIRECT_COMMON],
                WHOLE,
            );
            let t_b_uav_sync = tex_bar(
                &tex_b,
                [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
                [LAYOUT_DIRECT_COMMON, LAYOUT_DIRECT_COMMON],
                WHOLE,
            );
            let t_b_uav_to_read = tex_bar(
                &tex_b,
                [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                [LAYOUT_DIRECT_COMMON, LAYOUT_DIRECT_COMMON],
                WHOLE,
            );
            let mut probe = PendingBarriers::default();
            let _ = probe.push(&[], &[t_a_uav_sync], 0);
            let (_, mt, f_dedup) = probe.push(&[], &[t_a_uav_sync], 0);
            assert_eq!(mt, 1, "identical back-to-back UAV sync should dedup in place");
            assert!(f_dedup.is_empty());
            let (_, _, f_read) = probe.push(&[], &[t_a_uav_to_srv], 0);
            assert_eq!(f_read.len(), 1, "UAV -> SRV on same resource must flush prior UAV barrier first");

            l.queue_barriers(&[], &[t_a_to_uav, t_b_to_direct_common], 0);
            l.queue_barriers(&[], &[t_a_uav_sync, t_b_uav_sync], 0);
            l.queue_barriers(&[], &[t_a_uav_sync], 0);
            l.queue_barriers(&[], &[t_a_uav_to_srv, t_b_uav_to_read], 0);
        });
    }

    #[test]
    fn direct_unordered_access_depth_twin_maps_to_common_and_triggers_twin_copies() {
        // LAYOUT_DIRECT_UNORDERED_ACCESS (20) is a write layout (`written_layout(20) == true`)
        // just like LAYOUT_UNORDERED_ACCESS (3) and LAYOUT_COMPUTE_UNORDERED_ACCESS (26).
        // On a depth texture with a colour twin (`depth_unordered = true`), entering or leaving
        // DIRECT_QUEUE_UNORDERED_ACCESS must trigger twin_in / twin_out copies and map the
        // host depth texture's layout to LAYOUT_COMMON (depth textures cannot have UAV access).
        assert_eq!(
            twin_copy_direction(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_DIRECT_UNORDERED_ACCESS),
            Some(true),
            "entering DIRECT_QUEUE_UNORDERED_ACCESS on a depth texture must trigger twin_in copy"
        );
        assert_eq!(
            twin_copy_direction(LAYOUT_DIRECT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE),
            Some(false),
            "leaving DIRECT_QUEUE_UNORDERED_ACCESS on a depth texture must trigger twin_out copy"
        );
        assert_eq!(
            host_layout(LAYOUT_DIRECT_UNORDERED_ACCESS, true),
            LAYOUT_COMMON,
            "depth texture in DIRECT_QUEUE_UNORDERED_ACCESS must map to LAYOUT_COMMON on host"
        );
        assert_eq!(
            made_in_for(LAYOUT_DIRECT_UNORDERED_ACCESS, true, false),
            LAYOUT_COMMON,
            "depth texture created in DIRECT_QUEUE_UNORDERED_ACCESS must initialize in LAYOUT_COMMON"
        );
        let [before, after] = map_texture_sides(
            [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_DIRECT_UNORDERED_ACCESS],
            [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
            [SYNC_DEPTH_STENCIL, SYNC_COMPUTE_SHADING],
            0,
            true,
        );
        assert_eq!(before, (LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL));
        assert_eq!(after, (LAYOUT_COMMON, ACCESS_COMMON, SYNC_COMPUTE_SHADING | SYNC_COPY));

        // Staying within UAV or crossing UNDEFINED must emit no twin copy.
        assert_eq!(twin_copy_direction(LAYOUT_DIRECT_UNORDERED_ACCESS, LAYOUT_DIRECT_UNORDERED_ACCESS), None);
        assert_eq!(twin_copy_direction(LAYOUT_UNORDERED_ACCESS, LAYOUT_DIRECT_UNORDERED_ACCESS), None);
        assert_eq!(twin_copy_direction(LAYOUT_DIRECT_UNORDERED_ACCESS, LAYOUT_COMPUTE_UNORDERED_ACCESS), None);
        assert_eq!(twin_copy_direction(LAYOUT_UNDEFINED, LAYOUT_DIRECT_UNORDERED_ACCESS), None);
        assert_eq!(twin_copy_direction(LAYOUT_DIRECT_UNORDERED_ACCESS, LAYOUT_UNDEFINED), None);

        // Leaving DIRECT_QUEUE_UNORDERED_ACCESS on a depth twin maps before -> COMMON + SYNC_COPY.
        let [leave_before, leave_after] = map_texture_sides(
            [LAYOUT_DIRECT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
            0,
            true,
        );
        assert_eq!(leave_before, (LAYOUT_COMMON, ACCESS_COMMON, SYNC_COMPUTE_SHADING | SYNC_COPY));
        assert_eq!(
            leave_after,
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_PIXEL_SHADING | SYNC_COPY)
        );

        // Non-depth textures keep DIRECT_QUEUE_UNORDERED_ACCESS untouched.
        assert_eq!(host_layout(LAYOUT_DIRECT_UNORDERED_ACCESS, false), LAYOUT_DIRECT_UNORDERED_ACCESS);

        // Validate on a real D3D12 device with a depth-stencil texture (no ALLOW_UNORDERED_ACCESS).
        if let Some((device, adapter_kind)) = test_enhanced_barrier_device()
            && let Ok(dev10) = device.cast::<ID3D12Device10>()
        {
            use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC};
            let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc1 = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 32,
                Height: 32,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32_TYPELESS,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
                ..Default::default()
            };
            let init_layout = made_in_for(LAYOUT_DIRECT_UNORDERED_ACCESS, true, false);
            let mut depth_tex: Option<ID3D12Resource> = None;
            // SAFETY: plain committed depth-stencil texture creation on the test device.
            let mk = unsafe {
                dev10.CreateCommittedResource3(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &desc1,
                    D3D12_BARRIER_LAYOUT(init_layout as i32),
                    None,
                    None::<&ID3D12ProtectedResourceSession>,
                    None,
                    &mut depth_tex,
                )
            };
            assert!(mk.is_ok(), "CreateCommittedResource3 rejected depth initial layout {init_layout} on {adapter_kind}: {mk:?}");
            let depth_tex = depth_tex.unwrap();
            let (alloc, list, list7): (ID3D12CommandAllocator, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7) =
                // SAFETY: plain DIRECT allocator & command list.
                unsafe {
                    let a = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let l: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
                    let l7 = l.cast().unwrap();
                    (a, l, l7)
                };
            let enter = Texture {
                sync: [before.2, after.2],
                access: [before.1, after.1],
                layout: [before.0, after.0],
                resource: depth_tex.as_raw(),
                sub: WHOLE,
                flags: 0,
            };
            let leave = Texture {
                sync: [leave_before.2, leave_after.2],
                access: [leave_before.1, leave_after.1],
                layout: [leave_before.0, leave_after.0],
                resource: depth_tex.as_raw(),
                sub: WHOLE,
                flags: 0,
            };
            record(&list7, &[], &[enter]);
            record(&list7, &[], &[leave]);
            let closed = unsafe { list.Close() };
            drop(alloc);
            assert!(closed.is_ok(), "DIRECT Close() failed for depth twin DIRECT_QUEUE_UNORDERED_ACCESS barriers on {adapter_kind}: {closed:?}");
        }
    }

    #[test]
    fn direct_path_compute_read_layouts_preserve_generic_read_and_copy_visibility() {
        // On the default DIRECT path (`compute_is_compute = false`), LAYOUT_SHADER_RESOURCE
        // maps to LAYOUT_GENERIC_READ with SYNC_COPY | ACCESS_COPY_SOURCE so host layout
        // tracking stays consistent across barriers and unbracketed / bracket_for copies see
        // prior UAV writes.
        assert_eq!(
            made_in_for(LAYOUT_COMPUTE_SHADER_RESOURCE, false, false),
            LAYOUT_GENERIC_READ,
            "initial host layout for COMPUTE_QUEUE_SHADER_RESOURCE on DIRECT must match SHADER_RESOURCE -> GENERIC_READ"
        );

        // Simulate read() -> map_texture_sides() followed by title_groups_with_promote() ->
        // sanitize_texture_for_direct() on a UAV -> COMPUTE_QUEUE_SHADER_RESOURCE barrier.
        let [b_sr, a_sr] = map_texture_sides(
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_COMPUTE_SHADER_RESOURCE],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            0,
            false,
        );
        let t_sr = sanitize_texture_for_direct(sample_texture(
            0x7000,
            [b_sr.2, a_sr.2],
            [b_sr.1, a_sr.1],
            [b_sr.0, a_sr.0],
            0,
        ));
        assert_eq!(
            t_sr.layout[1], LAYOUT_GENERIC_READ,
            "UAV -> COMPUTE_QUEUE_SHADER_RESOURCE on DIRECT must land in LAYOUT_GENERIC_READ to match subsequent SHADER_RESOURCE -> * barriers"
        );
        assert_ne!(
            t_sr.access[1] & ACCESS_COPY_SOURCE,
            0,
            "UAV -> COMPUTE_QUEUE_SHADER_RESOURCE on DIRECT must promote ACCESS_COPY_SOURCE"
        );
        assert_ne!(
            t_sr.sync[1] & SYNC_COPY,
            0,
            "UAV -> COMPUTE_QUEUE_SHADER_RESOURCE on DIRECT must promote SYNC_COPY"
        );

        // Same pipeline for UAV -> COMPUTE_QUEUE_GENERIC_READ: sanitize_texture_for_direct
        // lands the tracked host layout in LAYOUT_GENERIC_READ (where holds_for(_, ACCESS_COPY_SOURCE, false)
        // is true, so bracket_for skips bracketing), so the barrier MUST promote SYNC_COPY | ACCESS_COPY_SOURCE.
        let [b_gr, a_gr] = map_texture_sides(
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_COMPUTE_GENERIC_READ],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            0,
            false,
        );
        let t_gr = sanitize_texture_for_direct(sample_texture(
            0x7000,
            [b_gr.2, a_gr.2],
            [b_gr.1, a_gr.1],
            [b_gr.0, a_gr.0],
            0,
        ));
        assert_eq!(t_gr.layout[1], LAYOUT_GENERIC_READ);
        assert!(holds_for(t_gr.layout[1], ACCESS_COPY_SOURCE, false));
        assert_ne!(
            t_gr.access[1] & ACCESS_COPY_SOURCE,
            0,
            "UAV -> COMPUTE_QUEUE_GENERIC_READ on DIRECT leaves texture in GENERIC_READ (unbracketed for copies) without ACCESS_COPY_SOURCE"
        );
        assert_ne!(
            t_gr.sync[1] & SYNC_COPY,
            0,
            "UAV -> COMPUTE_QUEUE_GENERIC_READ on DIRECT leaves texture in GENERIC_READ (unbracketed for copies) without SYNC_COPY"
        );

        // Leaving COMPUTE_QUEUE_SHADER_RESOURCE / COMPUTE_QUEUE_GENERIC_READ for UAV
        // must also drain SYNC_COPY | ACCESS_COPY_SOURCE on `before` (WAR hazard).
        assert_eq!(direct_safe_layout(LAYOUT_COMPUTE_SHADER_RESOURCE), LAYOUT_GENERIC_READ);
        assert_eq!(made_in_for(LAYOUT_COMPUTE_SHADER_RESOURCE, false, true), LAYOUT_COMPUTE_GENERIC_READ);
        for read_layout in [LAYOUT_COMPUTE_SHADER_RESOURCE, LAYOUT_COMPUTE_GENERIC_READ] {
            let [b_out, a_out] = map_texture_sides(
                [read_layout, LAYOUT_UNORDERED_ACCESS],
                [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
                [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                0,
                false,
            );
            let t_out = sanitize_texture_for_direct(sample_texture(
                0x7000,
                [b_out.2, a_out.2],
                [b_out.1, a_out.1],
                [b_out.0, a_out.0],
                0,
            ));
            assert_eq!(t_out.layout[0], LAYOUT_GENERIC_READ);
            assert_ne!(t_out.access[0] & ACCESS_COPY_SOURCE, 0);
            assert_ne!(t_out.sync[0] & SYNC_COPY, 0);
        }

        // Same-host-layout read-only transition COMPUTE_SHADER_RESOURCE -> COMPUTE_GENERIC_READ
        // narrows cleanly without redundant copy promotion.
        let [b_ro, a_ro] = map_texture_sides(
            [LAYOUT_COMPUTE_SHADER_RESOURCE, LAYOUT_COMPUTE_GENERIC_READ],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            0,
            false,
        );
        assert_eq!(b_ro, (LAYOUT_COMPUTE_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING));
        assert_eq!(a_ro, (LAYOUT_COMPUTE_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING));

        // Validate on a real D3D12 device on both DIRECT and COMPUTE command lists.
        if let Some((device, adapter_kind)) = test_enhanced_barrier_device() {
            use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
            let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let tex_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 32,
                Height: 32,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut tex: Option<ID3D12Resource> = None;
            // SAFETY: plain UAV-capable texture creation on the test device.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap_props,
                        D3D12_HEAP_FLAG_NONE,
                        &tex_desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut tex,
                    )
                    .unwrap();
            }
            let tex = tex.unwrap();

            for (raw_b, raw_a) in [(b_sr, a_sr), (b_gr, a_gr)] {
                let mapped = Texture {
                    sync: [raw_b.2, raw_a.2],
                    access: [raw_b.1, raw_a.1],
                    layout: [raw_b.0, raw_a.0],
                    resource: tex.as_raw(),
                    sub: WHOLE,
                    flags: 0,
                };
                // DIRECT list validation.
                let direct_bar = sanitize_texture_for_direct(mapped);
                let (d_alloc, d_list, d_list7): (ID3D12CommandAllocator, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7) =
                    // SAFETY: plain DIRECT allocator & command list.
                    unsafe {
                        let a = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                        let l: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
                        let l7 = l.cast().unwrap();
                        (a, l, l7)
                    };
                record(&d_list7, &[], &[direct_bar]);
                let d_closed = unsafe { d_list.Close() };
                drop(d_alloc);
                assert!(d_closed.is_ok(), "DIRECT Close() failed for {direct_bar:?} on {adapter_kind}: {d_closed:?}");

                // COMPUTE list validation.
                let compute_bar = sanitize_texture_for_compute(mapped)
                    .expect("mapped compute read barrier must remain valid on COMPUTE");
                let (c_alloc, c_list, c_list7): (ID3D12CommandAllocator, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7) =
                    // SAFETY: plain COMPUTE allocator & command list.
                    unsafe {
                        let a = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).unwrap();
                        let l: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &a, None).unwrap();
                        let l7 = l.cast().unwrap();
                        (a, l, l7)
                    };
                record(&c_list7, &[], &[compute_bar]);
                let c_closed = unsafe { c_list.Close() };
                drop(c_alloc);
                assert!(c_closed.is_ok(), "COMPUTE Close() failed for {compute_bar:?} on {adapter_kind}: {c_closed:?}");
            }
        }
    }

    #[test]
    fn split_barrier_copy_promotion_preserves_sync_split_without_sync_copy() {
        // Real D3D12 device validation first so any regression reproduces the
        // exact E_INVALIDARG (0x80070057) Close() failure on SYNC_SPLIT | SYNC_COPY.
        if let Some((device, adapter_kind)) = test_enhanced_barrier_device() {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC,
            };
            let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let tex_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 32,
                Height: 32,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut tex: Option<ID3D12Resource> = None;
            // SAFETY: plain UAV-capable texture creation on the test device.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap_props,
                        D3D12_HEAP_FLAG_NONE,
                        &tex_desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut tex,
                    )
                    .unwrap();
            }
            let tex = tex.unwrap();

            let depth_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 32,
                Height: 32,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32_TYPELESS,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                ..Default::default()
            };
            let mut depth_tex: Option<ID3D12Resource> = None;
            // SAFETY: plain depth-stencil texture creation (no ALLOW_UNORDERED_ACCESS) on the test device.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap_props,
                        D3D12_HEAP_FLAG_NONE,
                        &depth_desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut depth_tex,
                    )
                    .unwrap();
            }
            let depth_tex = depth_tex.unwrap();

            let check_direct = |label: &str, bar: Texture, failures: &mut Vec<String>| {
                let (alloc, list, list7): (
                    ID3D12CommandAllocator,
                    ID3D12GraphicsCommandList,
                    ID3D12GraphicsCommandList7,
                ) = unsafe {
                    let a = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let l: ID3D12GraphicsCommandList =
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
                    let l7 = l.cast().unwrap();
                    (a, l, l7)
                };
                record(&list7, &[], &[bar]);
                let closed = unsafe { list.Close() };
                drop(alloc);
                if let Err(e) = closed {
                    failures.push(format!(
                        "{label} on {adapter_kind}: sync=[{:#x},{:#x}] access=[{:#x},{:#x}] layout={:?} -> {e:?}",
                        bar.sync[0], bar.sync[1], bar.access[0], bar.access[1], bar.layout
                    ));
                }
            };

            let mut failures = Vec::new();
            for read_layout in [
                LAYOUT_COMPUTE_SHADER_RESOURCE,
                LAYOUT_COMPUTE_GENERIC_READ,
                LAYOUT_SHADER_RESOURCE,
                LAYOUT_GENERIC_READ,
                LAYOUT_DIRECT_GENERIC_READ,
            ] {
                for (phase, layouts, accesses, syncs) in [
                    (
                        "enter_begin",
                        [LAYOUT_UNORDERED_ACCESS, read_layout],
                        [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                        [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
                    ),
                    (
                        "enter_end",
                        [LAYOUT_UNORDERED_ACCESS, read_layout],
                        [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                        [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
                    ),
                    (
                        "leave_begin",
                        [read_layout, LAYOUT_UNORDERED_ACCESS],
                        [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
                        [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
                    ),
                    (
                        "leave_end",
                        [read_layout, LAYOUT_UNORDERED_ACCESS],
                        [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
                        [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
                    ),
                ] {
                    let [b, a] = map_texture_sides(layouts, accesses, syncs, 0, false);
                    let bar = sanitize_texture_for_direct(Texture {
                        sync: [b.2, a.2],
                        access: [b.1, a.1],
                        layout: [b.0, a.0],
                        resource: tex.as_raw(),
                        sub: WHOLE,
                        flags: 0,
                    });
                    check_direct(&format!("read_layout={read_layout} {phase}"), bar, &mut failures);
                }
            }

            // Depth-twin UAV split barriers (layouts 3, 20, 26) must also preserve SYNC_SPLIT.
            for uav_layout in [
                LAYOUT_UNORDERED_ACCESS,
                LAYOUT_DIRECT_UNORDERED_ACCESS,
                LAYOUT_COMPUTE_UNORDERED_ACCESS,
            ] {
                for (phase, layouts, accesses, syncs) in [
                    (
                        "depth_enter_begin",
                        [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                        [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                        [SYNC_DEPTH_STENCIL, SYNC_SPLIT],
                    ),
                    (
                        "depth_enter_end",
                        [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                        [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                        [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
                    ),
                    (
                        "depth_leave_begin",
                        [uav_layout, LAYOUT_SHADER_RESOURCE],
                        [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                        [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
                    ),
                    (
                        "depth_leave_end",
                        [uav_layout, LAYOUT_SHADER_RESOURCE],
                        [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                        [SYNC_SPLIT, SYNC_PIXEL_SHADING],
                    ),
                ] {
                    let [b, a] = map_texture_sides(layouts, accesses, syncs, 0, true);
                    let bar = sanitize_texture_for_direct(Texture {
                        sync: [b.2, a.2],
                        access: [b.1, a.1],
                        layout: [b.0, a.0],
                        resource: depth_tex.as_raw(),
                        sub: WHOLE,
                        flags: 0,
                    });
                    check_direct(&format!("depth_uav={uav_layout} {phase}"), bar, &mut failures);
                }
            }

            assert!(
                failures.is_empty(),
                "real D3D12 DIRECT Close() rejected split barriers:\n{}",
                failures.join("\n")
            );
        }

        // Pure mapping assertions: SYNC_SPLIT is never ORed with SYNC_COPY, while
        // ACCESS_COPY_SOURCE still matches across begin/end and the non-split half
        // receives SYNC_COPY.
        for read_layout in [
            LAYOUT_COMPUTE_SHADER_RESOURCE,
            LAYOUT_COMPUTE_GENERIC_READ,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_GENERIC_READ,
            LAYOUT_DIRECT_GENERIC_READ,
        ] {
            let expected_layout = host_layout(read_layout, false);
            let [b_begin, a_begin] = map_texture_sides(
                [LAYOUT_UNORDERED_ACCESS, read_layout],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
                0,
                false,
            );
            assert_eq!(b_begin, (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING));
            assert_eq!(a_begin, (expected_layout, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_SPLIT));

            let [b_end, a_end] = map_texture_sides(
                [LAYOUT_UNORDERED_ACCESS, read_layout],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
                0,
                false,
            );
            assert_eq!(b_end, (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_SPLIT));
            assert_eq!(
                a_end,
                (expected_layout, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_COMPUTE_SHADING | SYNC_COPY)
            );

            let [b_lbegin, a_lbegin] = map_texture_sides(
                [read_layout, LAYOUT_UNORDERED_ACCESS],
                [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
                [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
                0,
                false,
            );
            assert_eq!(
                b_lbegin,
                (expected_layout, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_COMPUTE_SHADING | SYNC_COPY)
            );
            assert_eq!(a_lbegin, (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_SPLIT));

            let [b_lend, a_lend] = map_texture_sides(
                [read_layout, LAYOUT_UNORDERED_ACCESS],
                [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
                [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
                0,
                false,
            );
            assert_eq!(b_lend, (expected_layout, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_SPLIT));
            assert_eq!(a_lend, (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING));
        }

        for uav_layout in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
        ] {
            let [_, a_enter] = map_texture_sides(
                [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                [SYNC_DEPTH_STENCIL, SYNC_SPLIT],
                0,
                true,
            );
            assert_eq!(a_enter, (LAYOUT_COMMON, ACCESS_COMMON, SYNC_SPLIT));

            let [b_leave, _] = map_texture_sides(
                [uav_layout, LAYOUT_SHADER_RESOURCE],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                [SYNC_SPLIT, SYNC_PIXEL_SHADING],
                0,
                true,
            );
            assert_eq!(b_leave, (LAYOUT_COMMON, ACCESS_COMMON, SYNC_SPLIT));
        }
    }

    #[test]
    fn depth_twin_clear_uav_widens_sync_to_all_for_all_uav_layouts() {
        // Real D3D12 device validation first so unfixed code reproduces the
        // E_INVALIDARG (0x80070057) Close() failure on ACCESS_COMMON + SYNC_CLEAR_UAV.
        if let Some((device, adapter_kind)) = test_enhanced_barrier_device() {
            use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC};
            let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let depth_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 32,
                Height: 32,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32_TYPELESS,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                ..Default::default()
            };
            let mut depth_tex: Option<ID3D12Resource> = None;
            // SAFETY: plain depth-stencil texture creation (no ALLOW_UNORDERED_ACCESS) on the test device.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap_props,
                        D3D12_HEAP_FLAG_NONE,
                        &depth_desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut depth_tex,
                    )
                    .unwrap();
            }
            let depth_tex = depth_tex.unwrap();

            let mut failures = Vec::new();
            for uav_layout in [
                LAYOUT_UNORDERED_ACCESS,
                LAYOUT_DIRECT_UNORDERED_ACCESS,
                LAYOUT_COMPUTE_UNORDERED_ACCESS,
            ] {
                for clear_sync in [SYNC_CLEAR_UAV, SYNC_CLEAR_UAV | SYNC_COMPUTE_SHADING] {
                    for (label, layouts, accesses, syncs) in [
                        (
                            "enter",
                            [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                            [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                            [SYNC_DEPTH_STENCIL, clear_sync],
                        ),
                        (
                            "leave",
                            [uav_layout, LAYOUT_SHADER_RESOURCE],
                            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                            [clear_sync, SYNC_PIXEL_SHADING],
                        ),
                    ] {
                        let [b, a] = map_texture_sides(layouts, accesses, syncs, 0, true);
                        let bar = sanitize_texture_for_direct(Texture {
                            sync: [b.2, a.2],
                            access: [b.1, a.1],
                            layout: [b.0, a.0],
                            resource: depth_tex.as_raw(),
                            sub: WHOLE,
                            flags: 0,
                        });
                        let (alloc, list, list7): (
                            ID3D12CommandAllocator,
                            ID3D12GraphicsCommandList,
                            ID3D12GraphicsCommandList7,
                        ) = unsafe {
                            let a = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                            let l: ID3D12GraphicsCommandList =
                                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
                            let l7 = l.cast().unwrap();
                            (a, l, l7)
                        };
                        record(&list7, &[], &[bar]);
                        let closed = unsafe { list.Close() };
                        drop(alloc);
                        if let Err(e) = closed {
                            failures.push(format!(
                                "uav_layout={uav_layout} clear_sync={clear_sync:#x} {label} on {adapter_kind}: sync=[{:#x},{:#x}] access=[{:#x},{:#x}] layout={:?} -> {e:?}",
                                bar.sync[0], bar.sync[1], bar.access[0], bar.access[1], bar.layout
                            ));
                        }
                    }
                }
            }

            assert!(
                failures.is_empty(),
                "real D3D12 DIRECT Close() rejected depth-twin CLEAR_UAV barriers:\n{}",
                failures.join("\n")
            );
        }

        // Pure mapping assertions: all three UAV layouts widen SYNC_CLEAR_UAV to SYNC_ALL
        // when the depth twin maps that side to (LAYOUT_COMMON, ACCESS_COMMON).
        for uav_layout in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
        ] {
            for clear_sync in [SYNC_CLEAR_UAV, SYNC_CLEAR_UAV | SYNC_COMPUTE_SHADING] {
                let [b_enter, a_enter] = map_texture_sides(
                    [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                    [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                    [SYNC_DEPTH_STENCIL, clear_sync],
                    0,
                    true,
                );
                assert_eq!(b_enter, (LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL));
                assert_eq!(a_enter, (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL));

                let [b_leave, a_leave] = map_texture_sides(
                    [uav_layout, LAYOUT_SHADER_RESOURCE],
                    [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                    [clear_sync, SYNC_PIXEL_SHADING],
                    0,
                    true,
                );
                assert_eq!(b_leave, (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL));
                assert_eq!(
                    a_leave,
                    (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_PIXEL_SHADING | SYNC_COPY)
                );
            }
        }
    }

    #[test]
    fn read_only_compute_to_direct_generic_read_skips_copy_promotion_on_direct() {
        // On DIRECT, COMPUTE_SHADER_RESOURCE (27), COMPUTE_GENERIC_READ (25),
        // SHADER_RESOURCE (6), and GENERIC_READ (1) all sanitize to LAYOUT_GENERIC_READ (1).
        // Read-only transitions between them with ACCESS_SHADER_RESOURCE on both sides
        // perform no layout change on DIRECT and must not pay needless SYNC_COPY promotion.
        for (from, to) in [
            (LAYOUT_COMPUTE_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE),
            (LAYOUT_COMPUTE_GENERIC_READ, LAYOUT_GENERIC_READ),
            (LAYOUT_COMPUTE_SHADER_RESOURCE, LAYOUT_GENERIC_READ),
            (LAYOUT_COMPUTE_GENERIC_READ, LAYOUT_SHADER_RESOURCE),
            (LAYOUT_SHADER_RESOURCE, LAYOUT_COMPUTE_SHADER_RESOURCE),
            (LAYOUT_GENERIC_READ, LAYOUT_COMPUTE_GENERIC_READ),
        ] {
            let [b, a] = map_texture_sides(
                [from, to],
                [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
                [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
                0,
                false,
            );
            assert_eq!(
                b.1, ACCESS_SHADER_RESOURCE,
                "DIRECT read-only {from}->{to} should not promote ACCESS_COPY_SOURCE on before"
            );
            assert_eq!(
                b.2, SYNC_COMPUTE_SHADING,
                "DIRECT read-only {from}->{to} should not promote SYNC_COPY on before"
            );
            assert_eq!(
                a.1, ACCESS_SHADER_RESOURCE,
                "DIRECT read-only {from}->{to} should not promote ACCESS_COPY_SOURCE on after"
            );
            assert_eq!(
                a.2, SYNC_PIXEL_SHADING,
                "DIRECT read-only {from}->{to} should not promote SYNC_COPY on after"
            );
            let sanitized = sanitize_texture_for_direct(sample_texture(0x7000, [b.2, a.2], [b.1, a.1], [b.0, a.0], 0));
            assert_eq!(sanitized.layout, [LAYOUT_GENERIC_READ, LAYOUT_GENERIC_READ]);

            // On a real COMPUTE list (`compute = true`), COMPUTE_GENERIC_READ (25)
            // and GENERIC_READ (1) are distinct layouts, so transitioning between
            // them is a layout change and must keep copy promotion.
            let [bc, ac] = map_texture_sides_for(
                [from, to],
                [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
                [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                0,
                false,
                true,
            );
            assert_eq!(bc.1, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE);
            assert_eq!(bc.2, SYNC_COMPUTE_SHADING | SYNC_COPY);
            assert_eq!(ac.1, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE);
            assert_eq!(ac.2, SYNC_COMPUTE_SHADING | SYNC_COPY);
        }

        // Staying within COMPUTE_GENERIC_READ on COMPUTE (27 -> 25) still skips copy promotion.
        let [bc_same, ac_same] = map_texture_sides_for(
            [LAYOUT_COMPUTE_SHADER_RESOURCE, LAYOUT_COMPUTE_GENERIC_READ],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            0,
            false,
            true,
        );
        assert_eq!(bc_same, (LAYOUT_COMPUTE_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING));
        assert_eq!(ac_same, (LAYOUT_COMPUTE_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING));
    }

    #[test]
    fn split_barrier_depth_twin_schedules_copy_only_when_not_mid_split() {
        let Some((device, _adapter_kind)) = test_enhanced_barrier_device() else {
            eprintln!("skipping split_barrier_depth_twin_schedules_copy_only_when_not_mid_split: no D3D12 device with Enhanced Barriers available");
            return;
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC};
        let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let depth_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 32,
            Height: 32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32_TYPELESS,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            ..Default::default()
        };
        let twin_desc = D3D12_RESOURCE_DESC {
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..depth_desc
        };
        let mut depth_tex: Option<ID3D12Resource> = None;
        let mut twin_tex: Option<ID3D12Resource> = None;
        // SAFETY: plain committed depth and UAV twin textures on the standalone test device.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &depth_desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut depth_tex,
                )
                .unwrap();
            device
                .CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &twin_desc,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    None,
                    &mut twin_tex,
                )
                .unwrap();
        }
        let depth_copy = crate::resource::HostTexture::test_with_layout(depth_tex.unwrap(), LAYOUT_COMMON);
        let twin = crate::resource::Twin::test_colour(crate::resource::HostTexture::test_own(twin_tex.unwrap(), 0x8));

        let run_entry = |layout: [u32; 2], access: [u32; 2], sync: [u32; 2]| -> Vec<bool> {
            let rec = TextureRecord {
                sync,
                access,
                layout,
                resource: 0x1000,
                sub: WHOLE,
                flags: 0,
                _pad: 0,
            };
            let mut batch = Read::default();
            batch.texture_resolved(&rec, depth_copy.clone(), Some(twin.clone()), true, false);
            batch.twins.iter().map(|t| t.0).collect()
        };

        for uav_layout in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
        ] {
            assert_eq!(
                run_entry(
                    [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                    [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                    [SYNC_DEPTH_STENCIL, SYNC_SPLIT],
                ),
                Vec::<bool>::new(),
                "uav_layout={uav_layout} enter_begin must not schedule twin_in while depth is mid-split"
            );
            assert_eq!(
                run_entry(
                    [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                    [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                    [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
                ),
                vec![true],
                "uav_layout={uav_layout} enter_end must schedule exactly one twin_in copy"
            );
            assert_eq!(
                run_entry(
                    [uav_layout, LAYOUT_SHADER_RESOURCE],
                    [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                    [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
                ),
                vec![false],
                "uav_layout={uav_layout} leave_begin must schedule exactly one twin_out copy"
            );
            assert_eq!(
                run_entry(
                    [uav_layout, LAYOUT_SHADER_RESOURCE],
                    [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                    [SYNC_SPLIT, SYNC_PIXEL_SHADING],
                ),
                Vec::<bool>::new(),
                "uav_layout={uav_layout} leave_end must not schedule twin_out while depth is mid-split"
            );

            // Non-split barriers continue to emit exactly one copy in each direction.
            assert_eq!(
                run_entry(
                    [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                    [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                    [SYNC_DEPTH_STENCIL, SYNC_COMPUTE_SHADING],
                ),
                vec![true],
                "uav_layout={uav_layout} non-split enter must schedule one twin_in copy"
            );
            assert_eq!(
                run_entry(
                    [uav_layout, LAYOUT_SHADER_RESOURCE],
                    [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                    [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
                ),
                vec![false],
                "uav_layout={uav_layout} non-split leave must schedule one twin_out copy"
            );
        }
    }

    #[test]
    fn warp_depth_twin_split_barrier_sequence_closes_without_debug_errors() {
        const CHILD_ENV: &str = "LARP_TEST_WARP_SPLIT_TWIN_DEBUG_CHILD";
        const TEST_NAME: &str = "barriers::tests::warp_depth_twin_split_barrier_sequence_closes_without_debug_errors";
        if std::env::var_os(CHILD_ENV).is_none() {
            // Run in an isolated child process so enabling the D3D12 debug layer
            // never removes devices created by concurrent unit tests.
            let exe = std::env::current_exe().expect("current test executable");
            let output = std::process::Command::new(exe)
                .args(["--exact", TEST_NAME, "--test-threads=1", "--nocapture"])
                .env(CHILD_ENV, "1")
                .output()
                .expect("spawn child test process");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && stdout.contains("1 passed; 0 failed"),
                "isolated child test `{TEST_NAME}` failed (status={}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
                output.status,
            );
            return;
        }

        // Enable the D3D12 debug layer before creating the WARP device when available.
        let mut debug_layer: Option<ID3D12Debug> = None;
        // SAFETY: isolated child process, before any D3D12 device exists.
        let debug_enabled = unsafe {
            if D3D12GetDebugInterface(&mut debug_layer).is_ok()
                && let Some(layer) = &debug_layer
            {
                layer.EnableDebugLayer();
                true
            } else {
                false
            }
        };

        let Some((device, adapter_kind)) = test_enhanced_barrier_device() else {
            eprintln!("skipping {TEST_NAME}: no D3D12 device with Enhanced Barriers available");
            return;
        };
        let info_queue = debug_enabled.then(|| device.cast::<ID3D12InfoQueue>().ok()).flatten();

        let drain_debug_errors = |queue: &Option<ID3D12InfoQueue>| -> Vec<String> {
            let Some(queue) = queue else {
                return Vec::new();
            };
            let mut errors = Vec::new();
            // SAFETY: reads each stored D3D12 debug message into a sized buffer, then clears.
            unsafe {
                for i in 0..queue.GetNumStoredMessages() {
                    let mut size = 0usize;
                    if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                        continue;
                    }
                    let mut buffer = vec![0u64; size.div_ceil(8)];
                    let msg_ptr = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    if queue.GetMessage(i, Some(msg_ptr), &mut size).is_ok() {
                        let m = &*msg_ptr;
                        let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                        let text = String::from_utf8_lossy(text).trim_end_matches('\0').to_owned();
                        if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                            errors.push(format!("id={} severity={}: {text}", m.ID.0, m.Severity.0));
                        }
                    }
                }
                queue.ClearStoredMessages();
            }
            errors
        };

        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC};
        let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let depth_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 32,
            Height: 32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32_TYPELESS,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            ..Default::default()
        };
        let twin_desc = D3D12_RESOURCE_DESC {
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..depth_desc
        };

        for uav_layout in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
        ] {
            let _ = drain_debug_errors(&info_queue);
            let mut depth_tex: Option<ID3D12Resource> = None;
            let mut twin_tex: Option<ID3D12Resource> = None;
            // SAFETY: plain committed depth and UAV twin textures on the test device.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap_props,
                        D3D12_HEAP_FLAG_NONE,
                        &depth_desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut depth_tex,
                    )
                    .unwrap();
                device
                    .CreateCommittedResource(
                        &heap_props,
                        D3D12_HEAP_FLAG_NONE,
                        &twin_desc,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        None,
                        &mut twin_tex,
                    )
                    .unwrap();
            }
            let depth_tex = depth_tex.unwrap();
            let twin_tex = twin_tex.unwrap();
            let depth_copy = crate::resource::HostTexture::test_with_layout(depth_tex.clone(), LAYOUT_COMMON);
            let twin = crate::resource::Twin::test_colour(crate::resource::HostTexture::test_own(twin_tex.clone(), 0x8));

            let (alloc, list, list7): (
                ID3D12CommandAllocator,
                ID3D12GraphicsCommandList,
                ID3D12GraphicsCommandList7,
            ) = // SAFETY: plain DIRECT allocator and command list.
            unsafe {
                let a = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let l: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
                let l7 = l.cast().unwrap();
                (a, l, l7)
            };

            let to_dsw = Texture {
                sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
                access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
                layout: [LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE],
                resource: depth_tex.as_raw(),
                sub: WHOLE,
                flags: 0,
            };
            record(&list7, &[], &[to_dsw]);

            let mut twin_in_count = 0usize;
            let mut twin_out_count = 0usize;
            let mut record_step = |layout: [u32; 2], access: [u32; 2], sync: [u32; 2]| {
                let rec = TextureRecord {
                    sync,
                    access,
                    layout,
                    resource: 0x1000,
                    sub: WHOLE,
                    flags: 0,
                    _pad: 0,
                };
                let mut batch = Read::default();
                batch.texture_resolved(&rec, depth_copy.clone(), Some(twin.clone()), true, false);
                batch.widen();
                batch.host_access();
                for t in &mut batch.textures {
                    *t = sanitize_texture_for_direct(*t);
                }
                batch.dedup();
                if batch.twins.iter().any(|t| !t.0) {
                    twin_out_count += batch.twins.iter().filter(|t| !t.0).count();
                    // SAFETY: mirrors HostList::twin_out copy on an open DIRECT list.
                    unsafe {
                        list.ResourceBarrier(&[crate::host::transition(
                            &twin_tex,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        )]);
                        list.CopyResource(&depth_tex, &twin_tex);
                        list.ResourceBarrier(&[crate::host::transition(
                            &twin_tex,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        )]);
                    }
                }
                if !(batch.kept.is_empty() && batch.textures.is_empty()) {
                    record(&list7, &batch.kept, &batch.textures);
                }
                if batch.twins.iter().any(|t| t.0) {
                    twin_in_count += batch.twins.iter().filter(|t| t.0).count();
                    // SAFETY: mirrors HostList::twin_in copy on an open DIRECT list.
                    unsafe {
                        list.ResourceBarrier(&[crate::host::transition(
                            &twin_tex,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )]);
                        list.CopyResource(&twin_tex, &depth_tex);
                        list.ResourceBarrier(&[crate::host::transition(
                            &twin_tex,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        )]);
                    }
                }
            };

            record_step(
                [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                [SYNC_DEPTH_STENCIL, SYNC_SPLIT],
            );
            record_step(
                [LAYOUT_DEPTH_STENCIL_WRITE, uav_layout],
                [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS],
                [SYNC_SPLIT, SYNC_COMPUTE_SHADING],
            );
            record_step(
                [uav_layout, LAYOUT_SHADER_RESOURCE],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
            );
            record_step(
                [uav_layout, LAYOUT_SHADER_RESOURCE],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                [SYNC_SPLIT, SYNC_PIXEL_SHADING],
            );

            assert_eq!(twin_in_count, 1, "uav_layout={uav_layout} split enter pair must emit exactly one twin_in copy");
            assert_eq!(twin_out_count, 1, "uav_layout={uav_layout} split leave pair must emit exactly one twin_out copy");

            // SAFETY: closing the test command list.
            let closed = unsafe { list.Close() };
            let debug_errors = drain_debug_errors(&info_queue);
            drop(alloc);

            assert!(
                closed.is_ok(),
                "uav_layout={uav_layout} Close() failed on {adapter_kind} (debug_enabled={debug_enabled}): {closed:?}; debug_errors={debug_errors:?}"
            );
            assert!(
                debug_errors.is_empty(),
                "uav_layout={uav_layout} D3D12 debug layer reported errors on {adapter_kind}:\n{}",
                debug_errors.join("\n")
            );
        }
    }
}
