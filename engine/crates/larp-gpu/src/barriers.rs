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
//! ([`side`]):
//! - By default (`LARP_KEEP_SRV_LAYOUT=0`), `SHADER_RESOURCE` widens to
//!   `GENERIC_READ` + `ACCESS_COPY_SOURCE` / `SYNC_COPY`, avoiding submit-boundary
//!   segment splits on layer copies (measured higher FPS & GPU utilization on RX
//!   9070 XT). When opted in (`LARP_KEEP_SRV_LAYOUT=1`), `SHADER_RESOURCE` is
//!   preserved for RDNA DCC/HTILE and NVIDIA color compression; in-list layer
//!   copy readers bracket inline via [`bracket_in_list`] ONLY when this command
//!   list's own `entries` cover the texture (100% race-free under
//!   `LARP_DEFER_LISTS=1`), and cross-list reads split into submit-boundary
//!   `DeferredCopyOp` segments resolved in `Host::submit`.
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
//! - A texture in the alias pool's heap (`crate::poolheap`) that an entry
//!   takes out of the undefined layout with the discard flag, for shaders,
//!   is given zeros at that entry ([`taken`]): the host's discard leaves in
//!   it what the last member to use that memory wrote.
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

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0, D3D12_BARRIER_TYPE_BUFFER, D3D12_BARRIER_TYPE_GLOBAL,
    D3D12_BARRIER_TYPE_TEXTURE, D3D12_BUFFER_BARRIER, D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_GLOBAL_BARRIER,
    D3D12_RESOURCE_DIMENSION, D3D12_RESOURCE_STATES, D3D12_TEXTURE_BARRIER, ID3D12DescriptorHeap,
    ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7, ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;

// D3D12_BARRIER_SYNC bits.
pub(crate) const SYNC_NONE: u32 = 0;
pub(crate) const SYNC_ALL: u32 = 0x1;
const SYNC_DRAW: u32 = 0x2;
const SYNC_INDEX_INPUT: u32 = 0x4;
const SYNC_VERTEX_SHADING: u32 = 0x8;
pub(crate) const SYNC_PIXEL_SHADING: u32 = 0x10;
pub(crate) const SYNC_DEPTH_STENCIL: u32 = 0x20;
const SYNC_RENDER_TARGET: u32 = 0x40;
pub(crate) const SYNC_COMPUTE_SHADING: u32 = 0x80;
const SYNC_RAYTRACING: u32 = 0x100;
pub(crate) const SYNC_COPY: u32 = 0x200;
const SYNC_RESOLVE: u32 = 0x400;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
const SYNC_NON_PIXEL_SHADING: u32 = 0x2000;
const SYNC_EMIT_RTAS_POSTBUILD: u32 = 0x4000;
const SYNC_CLEAR_UAV: u32 = 0x8000;
const SYNC_BUILD_RTAS: u32 = 0x80_0000;
const SYNC_COPY_RTAS: u32 = 0x100_0000;
const SYNC_SPLIT: u32 = 0x8000_0000;
const _: () = {
    use windows::Win32::Graphics::Direct3D12::*;
    assert!(SYNC_NONE == D3D12_BARRIER_SYNC_NONE.0 as u32);
    assert!(SYNC_ALL == D3D12_BARRIER_SYNC_ALL.0 as u32);
    assert!(SYNC_DRAW == D3D12_BARRIER_SYNC_DRAW.0 as u32);
    assert!(SYNC_INDEX_INPUT == D3D12_BARRIER_SYNC_INDEX_INPUT.0 as u32);
    assert!(SYNC_VERTEX_SHADING == D3D12_BARRIER_SYNC_VERTEX_SHADING.0 as u32);
    assert!(SYNC_PIXEL_SHADING == D3D12_BARRIER_SYNC_PIXEL_SHADING.0 as u32);
    assert!(SYNC_DEPTH_STENCIL == D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 as u32);
    assert!(SYNC_RENDER_TARGET == D3D12_BARRIER_SYNC_RENDER_TARGET.0 as u32);
    assert!(SYNC_COMPUTE_SHADING == D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32);
    assert!(SYNC_RAYTRACING == D3D12_BARRIER_SYNC_RAYTRACING.0 as u32);
    assert!(SYNC_COPY == D3D12_BARRIER_SYNC_COPY.0 as u32);
    assert!(SYNC_EXECUTE_INDIRECT == D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0 as u32);
    assert!(SYNC_ALL_SHADING == D3D12_BARRIER_SYNC_ALL_SHADING.0 as u32);
    assert!(SYNC_NON_PIXEL_SHADING == D3D12_BARRIER_SYNC_NON_PIXEL_SHADING.0 as u32);
    assert!(
        SYNC_EMIT_RTAS_POSTBUILD
            == D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO.0 as u32
    );
    assert!(SYNC_CLEAR_UAV == D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0 as u32);
    assert!(SYNC_BUILD_RTAS == D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32);
    assert!(SYNC_COPY_RTAS == D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32);
    assert!(SYNC_SPLIT == D3D12_BARRIER_SYNC_SPLIT.0 as u32);
};
const COMPUTE_SYNC_LEGAL: u32 = SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_COPY
    | SYNC_EXECUTE_INDIRECT
    | SYNC_EMIT_RTAS_POSTBUILD
    | SYNC_CLEAR_UAV
    | SYNC_BUILD_RTAS
    | SYNC_COPY_RTAS
    | SYNC_SPLIT;
// D3D12_BARRIER_ACCESS bits.
pub(crate) const ACCESS_COMMON: u32 = 0;
const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
const ACCESS_RENDER_TARGET: u32 = 0x8;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
pub(crate) const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
const ACCESS_STREAM_OUTPUT: u32 = 0x100;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
const ACCESS_RESOLVE_DEST: u32 = 0x1000;
const ACCESS_RESOLVE_SOURCE: u32 = 0x2000;
const ACCESS_RTAS_READ: u32 = 0x4000;
const ACCESS_RTAS_WRITE: u32 = 0x8000;
const ACCESS_SHADING_RATE_SOURCE: u32 = 0x1_0000;
const ACCESS_NO_ACCESS: u32 = 0x8000_0000;
const _: () = {
    use windows::Win32::Graphics::Direct3D12::*;
    assert!(ACCESS_RESOLVE_SOURCE == D3D12_BARRIER_ACCESS_RESOLVE_SOURCE.0 as u32);
    assert!(ACCESS_SHADING_RATE_SOURCE == D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE.0 as u32);
};
const BUFFER_WRITE_ACCESS: u32 = ACCESS_RENDER_TARGET
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_DEPTH_STENCIL_WRITE
    | ACCESS_STREAM_OUTPUT
    | ACCESS_COPY_DEST
    | ACCESS_RESOLVE_DEST
    | ACCESS_RTAS_WRITE;
const COMPUTE_ACCESS_LEGAL: u32 = ACCESS_CONSTANT_BUFFER
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_SHADER_RESOURCE
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_DEST
    | ACCESS_COPY_SOURCE
    | ACCESS_RTAS_READ
    | ACCESS_RTAS_WRITE;
// Legacy `D3D12_RESOURCE_STATES` bits strictly legal on `D3D12_COMMAND_LIST_TYPE_COMPUTE`
// (strips INDEX_BUFFER, RENDER_TARGET, DEPTH_WRITE, DEPTH_READ, PIXEL_SHADER_RESOURCE,
// STREAM_OUT, RESOLVE_*, SHADING_RATE_SOURCE).
pub(crate) const COMPUTE_LEGACY_LEGAL: u32 =
    0x1 | 0x8 | 0x40 | 0x200 | 0x400 | 0x800 | 0x40_0000;
/// Compute-legal read states matching `D3D12_RESOURCE_STATE_GENERIC_READ` without
/// `INDEX_BUFFER` or `PIXEL_SHADER_RESOURCE`.
pub(crate) const COMPUTE_GENERIC_READ: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES((0x1 | 0x40 | 0x200 | 0x800) as i32);
// D3D12_BARRIER_LAYOUT values; 31 is the console's for a back buffer handed
// to the display.
pub(crate) const LAYOUT_UNDEFINED: u32 = u32::MAX;
pub(crate) const LAYOUT_COMMON: u32 = 0;
const LAYOUT_GENERIC_READ: u32 = 1;
pub(crate) const LAYOUT_RENDER_TARGET: u32 = 2;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = 3;
pub(crate) const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
pub(crate) const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;
pub(crate) const LAYOUT_SHADER_RESOURCE: u32 = 6;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = 7;
pub(crate) const LAYOUT_COPY_DEST: u32 = 8;
const LAYOUT_RESOLVE_SOURCE: u32 = 9;
const LAYOUT_RESOLVE_DEST: u32 = 10;
const LAYOUT_SHADING_RATE_SOURCE: u32 = 11;
const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
const LAYOUT_DIRECT_UAV: u32 = 20;
const LAYOUT_DIRECT_COPY_DEST: u32 = 23;
const LAYOUT_COMPUTE_UAV: u32 = 26;
const LAYOUT_DISPLAYED: u32 = 31;

/// The sync bits the title's sync mapping gives (`gctx_state_code_to_barrier_sync`
/// 0x144E3A780; the title's global barrier ORs pending ones): ALL,
/// INDEX_INPUT, VERTEX_SHADING, PIXEL_SHADING, DEPTH_STENCIL, RENDER_TARGET,
/// COMPUTE_SHADING, COPY, RESOLVE, EXECUTE_INDIRECT, ALL_SHADING.
const SYNC_IMAGE: u32 = 0x1 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000;
/// The access bits its access mapping gives (`gctx_state_code_to_barrier_access`
/// 0x144E3A820); NO_ACCESS only alone.
const ACCESS_IMAGE: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000 | 0x2000 | 0x10000;

/// The accesses each texture layout allows, for the layouts no other
/// contains (the specification's "Layout Access Compatibility", a direct
/// queue's): COMMON (SHADER_RESOURCE, COPY_DEST, COPY_SOURCE,
/// UNORDERED_ACCESS), GENERIC_READ (SHADER_RESOURCE, COPY_SOURCE,
/// DEPTH_STENCIL_READ, RESOLVE_SOURCE, SHADING_RATE_SOURCE), RENDER_TARGET,
/// DEPTH_STENCIL_WRITE (with DEPTH_STENCIL_READ), RESOLVE_DEST. The other
/// access bits are a buffer's, which has no layout.
const LAYOUTS: [u32; 5] = [0x80 | 0x400 | 0x800 | 0x10, 0x80 | 0x800 | 0x40 | 0x2000 | 0x10000, 0x8, 0x20 | 0x40, 0x1000];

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
#[derive(Clone, Copy)]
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

/// Whether a `D3D12_BARRIER_SUBRESOURCE_RANGE` names the whole texture.
/// When `NumMipLevels == 0`, D3D12 ignores array/plane fields and treats
/// `IndexOrFirstMipLevel == u32::MAX` as all subresources.
#[inline]
pub(crate) fn is_whole(sub: [u32; 6]) -> bool {
    sub[1] == 0 && sub[0] == ALL_SUBRESOURCES
}
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Buffer>() == size_of::<D3D12_BUFFER_BARRIER>());
const _: () = assert!(align_of::<Buffer>() == align_of::<D3D12_BUFFER_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

/// A buffer barrier on a host buffer (`D3D12_BUFFER_BARRIER`'s layout):
/// sync and access before and after, the buffer (borrowed: whoever records the
/// barrier holds it), and byte range (`offset = 0`, `size = u64::MAX` for whole
/// buffer as required by D3D12 Enhanced Barriers).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Buffer {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) resource: *mut core::ffi::c_void,
    pub(crate) offset: u64,
    pub(crate) size: u64,
}

/// Whole-buffer enhanced barrier helper (`Offset = 0`, `Size = UINT64_MAX`).
#[inline]
pub(crate) fn buffer_whole(
    resource: &ID3D12Resource,
    sync: [u32; 2],
    access: [u32; 2],
) -> Buffer {
    use windows::core::Interface;
    Buffer {
        sync,
        access,
        resource: resource.as_raw(),
        offset: 0,
        size: u64::MAX,
    }
}

/// A texture barrier on a host texture (`D3D12_TEXTURE_BARRIER`'s layout):
/// sync, access and layout before and after, the texture (borrowed: whoever
/// records the barrier holds it), the subresource range (an index with no
/// mip count, all of them for `u32::MAX`; or first mip, mips, first slice,
/// slices, first plane, planes) and the flags (1: discard).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    pub(crate) resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    flags: u32,
}

/// Every subresource of a texture, as a barrier's range.
pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

/// The title layouts in which the title writes a texture (target,
/// unordered access, depth write, copy and resolve destination, the direct
/// queue's of these): a list whose entry takes a texture to one names it
/// as written for the order between the host queues
/// (`crate::host::HostList::stated`).
fn written_layout(layout: u32) -> bool {
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23)
}

/// `LARP_KEEP_SRV_LAYOUT` parser (default OFF; `"1"`/`"on"`/`"true"`/`"yes"` opts in).
fn keep_srv_layout_setting(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

/// Whether `LARP_KEEP_SRV_LAYOUT` is enabled (default OFF; set `1` to opt in).
/// When on, `LAYOUT_SHADER_RESOURCE` is preserved instead of widened to
/// `LAYOUT_GENERIC_READ | ACCESS_COPY_SOURCE`, keeping DCC/HTILE compression
/// intact on RDNA and color compression intact on NVIDIA. In-list layer copies
/// bracket inline via [`bracket_in_list`] ONLY when the texture's layout is
/// established by this command list's own `entries` (100% thread-local, never
/// reading `HostTexture::layouts()` at recording time), and cross-list copies
/// splice at the submit boundary via `HostList::split_for_deferred_copy` once
/// `Host::submit` has applied all earlier lists' and segments' `entries`.
pub(crate) fn keep_srv_layout() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = keep_srv_layout_setting(std::env::var("LARP_KEEP_SRV_LAYOUT").ok().as_deref());
        tracing::info!(
            enabled = on,
            "barriers: preserve LAYOUT_SHADER_RESOURCE for DCC/HTILE compression (LARP_KEEP_SRV_LAYOUT={})",
            if on { "1" } else { "0" }
        );
        on
    })
}

/// One side of a title texture entry on the host: the layout, access and
/// sync of the title's `(layout, access, sync)`. By default
/// (`LARP_KEEP_SRV_LAYOUT=0`), `SHADER_RESOURCE` widens to
/// `LAYOUT_GENERIC_READ | ACCESS_COPY_SOURCE` to avoid segment-splicing overhead.
/// When opted in (`LARP_KEEP_SRV_LAYOUT=1`), the title's exact
/// `LAYOUT_SHADER_RESOURCE` is kept and layer copy readers bracket explicitly.
fn side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> (u32, u32, u32) {
    side_with(layout, access, sync, depth_unordered, keep_srv_layout())
}

fn side_with(
    layout: u32,
    access: u32,
    sync: u32,
    depth_unordered: bool,
    keep_srv: bool,
) -> (u32, u32, u32) {
    // (ALL names every stage: no other bit goes with it. NONE goes with no
    // access.)
    let with_copy = |sync: u32| if sync & SYNC_ALL != 0 || sync == SYNC_NONE { sync } else { sync | SYNC_COPY };
    let (layout, access, sync) = match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_UNORDERED_ACCESS if depth_unordered => {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_SHADER_RESOURCE | LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ if !keep_srv => {
            let layout = if layout == LAYOUT_SHADER_RESOURCE { LAYOUT_GENERIC_READ } else { layout };
            if access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
            } else {
                (layout, access, sync)
            }
        }
        _ => (layout, access, sync),
    };
    // The enhanced-barrier spec requires NONE to pair with NO_ACCESS and
    // ALL to stand alone. Widen malformed title scopes conservatively.
    let sync = if sync & SYNC_ALL != 0 {
        SYNC_ALL
    } else if sync == SYNC_NONE && access != ACCESS_NO_ACCESS {
        SYNC_ALL
    } else {
        sync
    };
    (layout, access, sync)
}

/// Replaces `SYNC_NONE` on texture barriers with a D3D12-legal `(access, sync)`
/// pair. Under D3D12 Enhanced Barriers, `SyncBefore = SYNC_NONE` forbids prior
/// access and `SyncAfter = SYNC_NONE` forbids subsequent access within the same
/// `ExecuteCommandLists` scope (`ID #1417`), which fires whenever title
/// submissions or prefix/upload lists coalesce into one `ExecuteCommandLists`
/// batch. For `LAYOUT_UNDEFINED`, `(ACCESS_NO_ACCESS, SYNC_ALL)` is 100%
/// D3D12-legal, incurs zero cache flush, and preserves discard semantics.
#[inline]
fn sanitize_sync_none(layout: u32, access: u32, sync: u32) -> (u32, u32) {
    if sync != SYNC_NONE {
        return (access, sync);
    }
    if layout == LAYOUT_UNDEFINED {
        return (ACCESS_NO_ACCESS, SYNC_ALL);
    }
    match layout {
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UAV | LAYOUT_COMPUTE_UAV => {
            (ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING)
        }
        LAYOUT_RENDER_TARGET => (ACCESS_RENDER_TARGET, SYNC_RENDER_TARGET),
        LAYOUT_SHADER_RESOURCE | 21 | 27 => (ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING),
        LAYOUT_DEPTH_STENCIL_WRITE => (ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL),
        LAYOUT_DEPTH_STENCIL_READ => (ACCESS_DEPTH_STENCIL_READ, SYNC_DEPTH_STENCIL),
        LAYOUT_COPY_SOURCE | 22 | 28 => (ACCESS_COPY_SOURCE, SYNC_COPY),
        LAYOUT_COPY_DEST | LAYOUT_DIRECT_COPY_DEST | 29 => (ACCESS_COPY_DEST, SYNC_COPY),
        LAYOUT_RESOLVE_SOURCE => (ACCESS_RESOLVE_SOURCE, SYNC_RESOLVE),
        LAYOUT_RESOLVE_DEST => (ACCESS_RESOLVE_DEST, SYNC_RESOLVE),
        LAYOUT_SHADING_RATE_SOURCE => (ACCESS_SHADING_RATE_SOURCE, SYNC_DRAW),
        LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ | 25 => {
            (ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_ALL)
        }
        _ => (ACCESS_COMMON, SYNC_ALL),
    }
}

/// Maps a legacy `D3D12_RESOURCE_STATES` bitmask to its narrow vkd3d-proton
/// Enhanced Barrier `(sync, access)` pair for texture transitions (avoiding
/// full-pipeline `[SYNC_ALL, ACCESS_COMMON]` stalls in [`title_transitions`]
/// and FidelityFX FSR reactive/transparency mask transitions).
#[inline]
fn state_sync_access(state: u32) -> (u32, u32) {
    match crate::host::texture_state(state) {
        0 => (SYNC_ALL, ACCESS_COMMON),
        0x4 => (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET),
        0x8 => (SYNC_ALL_SHADING, ACCESS_UNORDERED_ACCESS),
        0x10 => (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_WRITE),
        0x20 => (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_READ),
        0x40 => (SYNC_NON_PIXEL_SHADING, ACCESS_SHADER_RESOURCE),
        0x80 => (SYNC_PIXEL_SHADING, ACCESS_SHADER_RESOURCE),
        0xc0 => (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE),
        0x400 => (SYNC_COPY, ACCESS_COPY_DEST),
        0x800 => (SYNC_COPY, ACCESS_COPY_SOURCE),
        0x1000 => (SYNC_RESOLVE, ACCESS_RESOLVE_DEST),
        0x2000 => (SYNC_RESOLVE, ACCESS_RESOLVE_SOURCE),
        0x100_0000 => (SYNC_DRAW, ACCESS_SHADING_RATE_SOURCE),
        s => {
            let mut sync = 0u32;
            let mut access = 0u32;
            if s & 0x20 != 0 {
                sync |= SYNC_DEPTH_STENCIL;
                access |= ACCESS_DEPTH_STENCIL_READ;
            }
            if s & 0x40 != 0 {
                sync |= SYNC_NON_PIXEL_SHADING;
                access |= ACCESS_SHADER_RESOURCE;
            }
            if s & 0x80 != 0 {
                sync |= SYNC_PIXEL_SHADING;
                access |= ACCESS_SHADER_RESOURCE;
            }
            if s & 0x800 != 0 {
                sync |= SYNC_COPY;
                access |= ACCESS_COPY_SOURCE;
            }
            if s & 0x2000 != 0 {
                sync |= SYNC_RESOLVE;
                access |= ACCESS_RESOLVE_SOURCE;
            }
            if s & 0x100_0000 != 0 {
                sync |= SYNC_DRAW;
                access |= ACCESS_SHADING_RATE_SOURCE;
            }
            if sync == 0 {
                (SYNC_ALL, ACCESS_COMMON)
            } else {
                (sync, access)
            }
        }
    }
}

/// The layout a title texture's host texture is made in for the layout the
/// title creates it with ([`side`]'s; a texture the title creates in no
/// layout, a member of its alias pool, in the common one: the first
/// barrier that names it leaves UNDEFINED, which any layout may be left
/// as).
pub(crate) fn made_in(layout: u32, depth_unordered: bool) -> u32 {
    match side(layout, ACCESS_COMMON, SYNC_ALL, depth_unordered).0 {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    }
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
        // Several read states together: with depth read, resolve source, or
        // shading-rate source, the direct queue's layout holds them.
        state if state & (0x20 | 0x2000 | 0x100_0000) != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

/// Whether a texture in host layout `layout` may be used with `access`
/// (one of COPY_SOURCE, COPY_DEST, SHADER_RESOURCE) with no change of
/// layout, by the specification's table of the accesses each layout is
/// compatible with (including both direct-queue layouts `18..=23` and
/// compute-queue layouts `24..=29`).
pub(crate) fn holds(layout: u32, access: u32) -> bool {
    match access {
        ACCESS_SHADER_RESOURCE => matches!(layout, 0 | 1 | 6 | 18 | 19 | 21 | 24 | 25 | 27),
        ACCESS_COPY_SOURCE => matches!(layout, 0 | 1 | 7 | 18 | 19 | 22 | 24 | 25 | 28),
        ACCESS_COPY_DEST => matches!(layout, 0 | 8 | 18 | 23 | 24 | 29),
        _ => false,
    }
}

/// Whether enhanced-barrier subresource range `sub` covers `subresource` on a
/// texture of `shape` (`[mips, slices, planes]`).
pub(crate) fn subresource_in_range(shape: [u32; 3], sub: [u32; 6], subresource: u32) -> bool {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return false;
    };
    if subresource >= total || mips == 0 || slices == 0 || planes == 0 {
        return false;
    }
    if sub[1] == 0 {
        return sub[0] == u32::MAX || sub[0] == subresource;
    }
    let m_end = sub[0].saturating_add(sub[1]).min(mips);
    let s_end = sub[2].saturating_add(sub[3]).min(slices);
    let p_end = sub[4].saturating_add(sub[5]).min(planes);
    let mip = subresource % mips;
    let rem = subresource / mips;
    let slice = rem % slices;
    let plane = rem / slices;
    (sub[0]..m_end).contains(&mip)
        && (sub[2]..s_end).contains(&slice)
        && (sub[4]..p_end).contains(&plane)
}

/// Resolves the host layout of `subresource` starting from its submitted layout
/// `initial` and applying `entries` in recording order. Returns `None` if
/// `subresource` is outside `shape` (`[mips, slices, planes]`).
#[cfg(test)]
pub(crate) fn resolve_subresource_layout(
    shape: [u32; 3],
    initial: u32,
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<u32> {
    let [mips, slices, planes] = shape;
    let total = mips.checked_mul(slices)?.checked_mul(planes)?;
    if subresource >= total {
        return None;
    }
    let mut layout = initial;
    for (sub, stated) in entries {
        if subresource_in_range(shape, sub, subresource) {
            layout = stated;
        }
    }
    Some(layout)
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
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, layout) in texture.layouts() {
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around(&texture.texture, sub, layout, access);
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
    around_raw(texture.as_raw(), sub, layout, access)
}

fn around_raw(resource: *mut core::ffi::c_void, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    let (to, used) = match access {
        ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
        ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    // (UNDEFINED holds no access; pairing it with SYNC_ALL avoids ID #1417 if
    // the same subresource was touched earlier in a coalesced ExecuteCommandLists
    // while incurring zero cache flush. Read-only SHADER_RESOURCE /
    // DEPTH_STENCIL_READ layouts use their exact read access so D3D12 never
    // treats AccessBefore as an all-writes flush.)
    let (sync, held) = match layout {
        LAYOUT_UNDEFINED => (SYNC_ALL, ACCESS_NO_ACCESS),
        LAYOUT_SHADER_RESOURCE | 21 | 27 => (SYNC_ALL, ACCESS_SHADER_RESOURCE),
        LAYOUT_DEPTH_STENCIL_READ => (SYNC_ALL, ACCESS_DEPTH_STENCIL_READ),
        _ => (SYNC_ALL, ACCESS_COMMON),
    };
    // Never transition `from` back to `LAYOUT_UNDEFINED` with `SYNC_NONE`: inside
    // a fused `PrefixBatch`, `SyncAfter = SYNC_NONE` forbids any subsequent access
    // by the title's lists in the same `ExecuteCommandLists` scope (`D3D12 ID #1417`).
    // Leaving the subresource in `LAYOUT_COMMON` is 100% legal for both a subsequent
    // `LAYOUT_UNDEFINED` acquire and a `LAYOUT_COMMON` access.
    let (back_layout, back_sync, back_access) = if layout == LAYOUT_UNDEFINED {
        (LAYOUT_COMMON, SYNC_ALL, ACCESS_COMMON)
    } else {
        (layout, sync, held)
    };
    [
        Texture { sync: [sync, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture {
            sync: [used, back_sync],
            access: [access, back_access],
            layout: [to, back_layout],
            resource,
            sub,
            flags: 0,
        },
    ]
}

/// Whether `layout` is graphics/direct-queue-only and cannot be transitioned
/// directly on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list without a
/// `DIRECT` queue bridge (`RENDER_TARGET`, `DEPTH_STENCIL_*`, `RESOLVE_*`,
/// `SHADING_RATE_SOURCE`, or `DIRECT_QUEUE_*` `18..=23`).
pub(crate) fn layout_needs_direct_queue(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_RENDER_TARGET
            | LAYOUT_DEPTH_STENCIL_WRITE
            | LAYOUT_DEPTH_STENCIL_READ
            | 9
            | 10
            | 11
            | 18..=23
    )
}

/// The texture barriers that bracket an in-list layer read/copy on `texture`
/// inside a title command list `list` (`dlssfg::dispatched` or `texture::alias`)
/// when `LARP_KEEP_SRV_LAYOUT` preserves `LAYOUT_SHADER_RESOURCE`
/// (`larpcity/larp` #5502, GPL-3.0-or-later).
///
/// Returns `Some((there, back, depth_read))` ONLY when `list`'s own `entries`
/// cover every subresource of `texture` (never reading `texture.layouts()` at
/// recording time, eliminating cross-thread races under `LARP_DEFER_LISTS=1`).
/// Returns `None` when cross-list, signaling the caller to defer the copy to a
/// submit-boundary segment via `HostList::split_for_deferred_copy`.
pub(crate) fn bracket_in_list(
    list: &HostList,
    texture: &crate::resource::HostTexture,
    access: u32,
) -> Option<(Vec<Texture>, Vec<Texture>, bool)> {
    if !keep_srv_layout() || texture.rest().is_some() {
        return Some((Vec::new(), Vec::new(), false));
    }
    let layouts = list.in_list_layout_covering(texture, None)?;
    let mut there = Vec::new();
    let mut back = Vec::new();
    let mut depth_read = false;
    for (sub, layout) in layouts {
        if layout == LAYOUT_DEPTH_STENCIL_READ {
            depth_read = true;
        }
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around(&texture.texture, sub, layout, access);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    Some((there, back, depth_read))
}

/// Diagnostics (pass recorder, which records its copies directly into the
/// title list): the two barriers around a copy out of the first
/// subresource of title texture `texture` where a command of the title's
/// in the list just used it with legacy state `last`
/// (`crate::host::HostList::last_use`), by the layout that use needs: a
/// target's, an unordered access view's, a written depth plane's. None
/// where the layout holds the copy's read: any use that reads the texture
/// through a shader's view ([`side`]), and unordered access to a depth
/// texture, which is its twin's. (Not told apart: a depth view that
/// writes the stencil plane alone, which has the depth plane in a read
/// layout; a depth view that writes no plane and is not sampled, whose
/// layout, DEPTH_STENCIL_READ, does not hold the copy's read.)
#[cfg(feature = "diagnostics")]
fn read_first_layout(last: u32, depth: bool, keep_srv: bool) -> Option<u32> {
    match last {
        0x4 => Some(LAYOUT_RENDER_TARGET),
        0x8 if !depth => Some(LAYOUT_UNORDERED_ACCESS),
        0x10 => Some(LAYOUT_DEPTH_STENCIL_WRITE),
        0x40 | 0x80 | 0xc0 if keep_srv => Some(LAYOUT_SHADER_RESOURCE),
        _ => None,
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = read_first_layout(last, depth, keep_srv_layout())?;
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

/// Like [`read_first`], also bracketing subresource 0 from this command list's
/// own barrier entries (`HostList::in_list_subresource_layout_covering`) when
/// `LARP_KEEP_SRV_LAYOUT` keeps it in a non-copy-source read layout — never
/// reading `HostTexture::layouts()` at recording time.
///
/// Returns `Some(Some(pair))` when a bracket is needed, `Some(None)` when no
/// bracket is needed, and `None` when `LARP_KEEP_SRV_LAYOUT` is active and
/// subresource 0's layout was not established in this list.
#[cfg(feature = "diagnostics")]
pub(crate) fn read_first_in_list(
    list: &HostList,
    texture: &crate::resource::HostTexture,
    last: u32,
    depth: bool,
) -> Option<Option<[Texture; 2]>> {
    if let Some(layout) = read_first_layout(last, depth, false) {
        return Some(Some(around(&texture.texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE)));
    }
    if !keep_srv_layout() || texture.rest().is_some() {
        return Some(None);
    }
    let layout = list.in_list_subresource_layout_covering(texture, 0)?;
    if holds(layout, ACCESS_COPY_SOURCE) {
        return Some(None);
    }
    Some(Some(around(&texture.texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE)))
}

#[cfg(feature = "diagnostics")]
fn post_srv_bracket_layout(orig: u32) -> u32 {
    if holds(orig, ACCESS_SHADER_RESOURCE) { orig } else { LAYOUT_SHADER_RESOURCE }
}

/// Diagnostics: brackets `texture` for `ACCESS_COPY_SOURCE` when it is already
/// inside a `bracket(texture, ACCESS_SHADER_RESOURCE)` scope (e.g. `Host::present`
/// with `whole == false` under `LARP_KEEP_SRV_LAYOUT=1`), transitioning from each
/// subresource's exact post-SRV-bracket layout to `LAYOUT_COPY_SOURCE` and back.
#[cfg(feature = "diagnostics")]
pub(crate) fn bracket_after_srv_for_copy(
    texture: &crate::resource::HostTexture,
) -> (Vec<Texture>, Vec<Texture>) {
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, orig) in texture.layouts() {
        let cur = post_srv_bracket_layout(orig);
        if holds(cur, ACCESS_COPY_SOURCE) {
            continue;
        }
        let [to, from] = around(&texture.texture, sub, cur, ACCESS_COPY_SOURCE);
        there.push(to);
        back.push(from);
    }
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

/// `(SyncBefore, AccessBefore)` for a written Enhanced Barrier layout that must
/// be transitioned to `LAYOUT_SHADER_RESOURCE` before compute/NGX sampling.
/// Returns `None` when `layout` already permits shader reads.
fn srv_guard_sync_access(layout: u32) -> Option<(u32, u32)> {
    match layout {
        LAYOUT_RENDER_TARGET => Some((SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET)),
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UAV | LAYOUT_COMPUTE_UAV => {
            Some((SYNC_ALL, ACCESS_UNORDERED_ACCESS))
        }
        LAYOUT_COPY_DEST | LAYOUT_DIRECT_COPY_DEST => Some((SYNC_COPY, ACCESS_COPY_DEST)),
        LAYOUT_RESOLVE_DEST => Some((SYNC_RESOLVE, ACCESS_RESOLVE_DEST)),
        _ => None,
    }
}

/// Transitions `sub` (`WHOLE` for single-subresource textures, or
/// `[0, 1, 0, 1, 0, 1]` for mip-0 of a multi-mip texture) of a title texture
/// currently in a written Enhanced Barrier layout (`RENDER_TARGET`,
/// `UNORDERED_ACCESS`, `DIRECT/COMPUTE_QUEUE_UNORDERED_ACCESS`, `COPY_DEST`,
/// `DIRECT_QUEUE_COPY_DEST`, or `RESOLVE_DEST`) into `LAYOUT_SHADER_RESOURCE`
/// for compute/NGX sampling and back to `layout`. Returns `None` when `layout`
/// already permits shader reads.
pub(crate) fn srv_guard_around(texture: &ID3D12Resource, layout: u32, sub: [u32; 6]) -> Option<[Texture; 2]> {
    use windows::core::Interface;
    let (sync_held, access_held) = srv_guard_sync_access(layout)?;
    let resource = texture.as_raw();
    Some([
        Texture {
            sync: [sync_held, SYNC_ALL_SHADING],
            access: [access_held, ACCESS_SHADER_RESOURCE],
            layout: [layout, LAYOUT_SHADER_RESOURCE],
            resource,
            sub,
            flags: 0,
        },
        Texture {
            sync: [SYNC_ALL_SHADING, sync_held],
            access: [ACCESS_SHADER_RESOURCE, access_held],
            layout: [LAYOUT_SHADER_RESOURCE, layout],
            resource,
            sub,
            flags: 0,
        },
    ])
}

/// Constructs a whole-resource enhanced texture barrier on `tex`.
pub(crate) fn texture_whole(
    tex: &crate::resource::HostTexture,
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
) -> Texture {
    use windows::core::Interface;
    Texture {
        sync,
        access,
        layout,
        resource: tex.texture.as_raw(),
        sub: WHOLE,
        flags: 0,
    }
}

/// One `Barrier` call of the texture barriers `barriers` into `list7`.
pub(crate) fn record_textures7(list7: &ID3D12GraphicsCommandList7, barriers: &[Texture]) {
    if !barriers.is_empty() {
        record(list7, &[], barriers);
    }
}

/// Emits an enhanced UAV barrier across `twin.colour` (and `twin.plane` when
/// present) for legacy `D3D12_RESOURCE_BARRIER_TYPE_UAV` barriers targeting a
/// depth texture's twin.
pub(crate) fn record_twin_uav(list: &HostList, twin: &crate::resource::Twin) {
    let colour = texture_whole(
        &twin.colour,
        [SYNC_ALL, SYNC_ALL],
        [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
    );
    let mut barriers = [colour, colour];
    let count = if let Some(plane) = &twin.plane {
        barriers[1] = texture_whole(
            plane,
            [SYNC_ALL, SYNC_ALL],
            [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
        );
        2
    } else {
        1
    };
    record_textures7(&list.list7, &barriers[..count]);
}

/// One `Barrier` call of the buffer barriers `barriers` into `list7`,
/// sanitizing graphics-only sync/access bits only when `is_compute` is true
/// (avoids a COM `list7.GetType()` query on every submission).
pub(crate) fn record_buffers7_typed(
    list7: &ID3D12GraphicsCommandList7,
    is_compute: bool,
    barriers: &[Buffer],
) {
    if barriers.is_empty() {
        return;
    }
    let record_bufs = |bufs: &[Buffer]| {
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: bufs.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: bufs.as_ptr().cast() },
        };
        // SAFETY: an open list; `Buffer` matches `D3D12_BUFFER_BARRIER`'s layout,
        // `bufs` outlives the call, and the caller keeps every referenced resource live.
        unsafe { list7.Barrier(std::slice::from_ref(&group)) };
    };
    if is_compute && crate::queues::true_async_compute() {
        thread_local! {
            static SCRATCH: std::cell::RefCell<Vec<Buffer>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        SCRATCH.with_borrow_mut(|sb| {
            sb.clear();
            sb.extend(barriers.iter().copied().map(sanitize_compute_buffer));
            record_bufs(sb);
        });
        return;
    }
    record_bufs(barriers);
}

/// One `Barrier` call of the buffer barriers `barriers` into `list7`,
/// automatically sanitizing graphics-only sync/access bits on `COMPUTE` lists.
pub(crate) fn record_buffers7(list7: &ID3D12GraphicsCommandList7, barriers: &[Buffer]) {
    if barriers.is_empty() {
        return;
    }
    // SAFETY: `GetType()` is a plain read-only query on a live command list.
    let is_compute = crate::queues::true_async_compute()
        && unsafe { list7.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE;
    record_buffers7_typed(list7, is_compute, barriers);
}

/// One `Barrier` call of the buffer barriers `barriers` into `list` whose queue
/// type is already known (`is_compute`). Returns `true` if `list` supported
/// `ID3D12GraphicsCommandList7`, else `false`.
pub(crate) fn record_buffers_typed(
    list: &ID3D12GraphicsCommandList,
    is_compute: bool,
    barriers: &[Buffer],
) -> bool {
    if barriers.is_empty() {
        return true;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => {
            record_buffers7_typed(&list7, is_compute, barriers);
            true
        }
        Err(_) => false,
    }
}

/// One `Barrier` call of the buffer barriers `barriers` into `list`.
/// Returns `true` if `list` supported `ID3D12GraphicsCommandList7`, else `false`
/// so callers can fall back to per-resource legacy UAV barriers.
pub(crate) fn record_buffers(list: &ID3D12GraphicsCommandList, barriers: &[Buffer]) -> bool {
    if barriers.is_empty() {
        return true;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => {
            record_buffers7(&list7, barriers);
            true
        }
        Err(_) => false,
    }
}

/// One `Barrier` call of the texture barriers `barriers` into `list`, a
/// list of the layer's own (nothing for none).
pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => record(&list7, &[], barriers),
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

/// The barriers that take `sub` of a depth texture from the common
/// layout to DEPTH_STENCIL_WRITE and back: around the pass that draws a
/// depth plane's twin into the plane (`crate::host::HostList::twin_out`).
/// Scoping `sub` to plane 0 avoids invalidly transitioning plane 1 (stencil)
/// when the title issued a depth-plane-only barrier.
pub(crate) fn depth_written_sub(texture: &crate::resource::HostTexture, sub: [u32; 6]) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
            layout: [write, common],
            resource,
            sub,
            flags: 0,
        },
    ]
}

/// For a planar depth-stencil texture of `shape = [mips, slices, planes]`
/// (`planes >= 2`, e.g. D32S8 / D24S8), classifies whether a barrier's
/// subresource range `sub` covers whole depth (plane 0), whole stencil
/// (plane 1), or both: returns `Some((touches_depth, touches_stencil))`, or
/// `None` if `sub` names a partial mip/slice subset that cannot be copied whole.
pub(crate) fn planar_twin_planes(shape: [u32; 3], sub: [u32; 6]) -> Option<(bool, bool)> {
    if is_whole(sub) {
        return Some((true, true));
    }
    let [mips, slices, planes] = shape;
    let plane_subs = mips.checked_mul(slices)?;
    if planes < 2 || plane_subs == 0 {
        return None;
    }
    if sub[1] == 0 {
        if plane_subs != 1 {
            return None;
        }
        return match sub[0] {
            0 => Some((true, false)),
            1 => Some((false, true)),
            _ => None,
        };
    }
    if sub[0] != 0 || sub[1] < mips || sub[2] != 0 || sub[3] < slices {
        return None;
    }
    let touches_depth = sub[4] == 0 && sub[5] >= 1;
    let touches_stencil = (sub[4] == 0 && sub[5] >= 2) || (sub[4] == 1 && sub[5] >= 1);
    (touches_depth || touches_stencil).then_some((touches_depth, touches_stencil))
}

/// Builds `(to_write, back)` enhanced texture barriers that take each
/// subresource range in `layouts` from its current layout `cur` to
/// `LAYOUT_DEPTH_STENCIL_WRITE` and back to `cur`. Subresources already in
/// `LAYOUT_DEPTH_STENCIL_WRITE` emit no barrier; `LAYOUT_UNDEFINED` pairs with
/// `(SYNC_NONE, ACCESS_NO_ACCESS)` per D3D12 enhanced-barrier rules.
fn depth_written_for_layouts(
    resource: *mut core::ffi::c_void,
    layouts: &[([u32; 6], u32)],
) -> (Vec<Texture>, Vec<Texture>) {
    let mut to_write = Vec::with_capacity(layouts.len());
    let mut back = Vec::with_capacity(layouts.len());
    for &(sub, cur) in layouts {
        if cur == LAYOUT_DEPTH_STENCIL_WRITE {
            continue;
        }
        let (sync, held) = if cur == LAYOUT_UNDEFINED {
            (SYNC_ALL, ACCESS_NO_ACCESS)
        } else {
            (SYNC_ALL, ACCESS_COMMON)
        };
        let (back_layout, back_sync, back_access) = if cur == LAYOUT_UNDEFINED {
            (LAYOUT_COMMON, SYNC_ALL, ACCESS_COMMON)
        } else {
            (cur, sync, held)
        };
        to_write.push(Texture {
            sync: [sync, SYNC_DEPTH_STENCIL],
            access: [held, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [cur, LAYOUT_DEPTH_STENCIL_WRITE],
            resource,
            sub,
            flags: 0,
        });
        back.push(Texture {
            sync: [SYNC_DEPTH_STENCIL, back_sync],
            access: [ACCESS_DEPTH_STENCIL_WRITE, back_access],
            layout: [LAYOUT_DEPTH_STENCIL_WRITE, back_layout],
            resource,
            sub,
            flags: 0,
        });
    }
    (to_write, back)
}

/// As [`depth_written`], reading each subresource's actual tracked layout from
/// `texture.layouts()` (used when a depth-plane twin pass is deferred from a
/// `COMPUTE` list onto a `DIRECT` follow-up after `layouts_submitted()` has
/// transitioned the texture away from `LAYOUT_COMMON`).
pub(crate) fn depth_written_from_layouts(
    texture: &crate::resource::HostTexture,
) -> (Vec<Texture>, Vec<Texture>) {
    use windows::core::Interface;
    let layouts = texture.layouts();
    depth_written_for_layouts(texture.texture.as_raw(), &layouts)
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
        if before == ACCESS_NO_ACCESS || after == ACCESS_NO_ACCESS {
            return false;
        }
        if before == ACCESS_COMMON {
            return after == ACCESS_COMMON;
        }
        let all_textures = LAYOUTS.iter().fold(0, |all, l| all | l);
        if after == ACCESS_COMMON {
            return (before & all_textures) & !LAYOUTS[0] == 0;
        }
        let textures = (before | after) & all_textures;
        LAYOUTS.iter().any(|layout| textures & !layout == 0)
    }

    /// Whether this global barrier enforces every ordering and cache flush
    /// that `other` enforces when both appear in the same `Barrier` call (after
    /// [`Read::host_access`] has normalized access pairs).
    fn subsumes(self, other: Global) -> bool {
        sync_covers(self.sync[0], other.sync[0])
            && sync_covers(self.sync[1], other.sync[1])
            && access_covers(self.access[0], other.access[0])
            && access_covers(self.access[1], other.access[1])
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

struct TwinWork {
    into: bool,
    at: usize,
    twin: std::sync::Arc<crate::resource::Twin>,
    sub: [u32; 6],
    tex_idx: usize,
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
    /// Parallel to `textures`: `true` when the title's raw barrier targeted
    /// `LAYOUT_UNDEFINED` (releasing the resource/alias) before [`Read::texture`]
    /// rewrote `after.0` to a legal non-`UNDEFINED` layout for `ID #1417` safety.
    released: Vec<bool>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    /// What each of `textures` says of its texture to the list
    /// (`crate::host::HostList::stated`): its place in `copies`, and
    /// whether the entry goes to a layout the title writes it in (or the
    /// layer gives it zeros there).
    says: Vec<(usize, bool)>,
    /// The entries that take a depth texture with a colour twin into
    /// UNORDERED_ACCESS (true) or out of it.
    twins: Vec<TwinWork>,
    /// Twins retained until the barrier batch is recorded for targeted
    /// twin-to-twin UAV barriers in `twin_textures`.
    twin_keeps: Vec<std::sync::Arc<crate::resource::Twin>>,
    /// Targeted UAV barriers emitted for `twin.colour` / `twin.plane` instead
    /// of a pipeline-wide global barrier.
    twin_textures: Vec<Texture>,
    /// Texture entries whose texture has no host texture (the host refused
    /// it): not passed.
    refused: u32,
    /// The places in `textures` of the entries whose texture is
    /// [`Taken::Cleared`]: each is recorded first as a barrier to
    /// RENDER_TARGET, its subresources cleared to zero, then taken on to the
    /// layout the title named ([`title_groups`]).
    zeroed: Vec<usize>,
    /// As `zeroed`, of those that are [`Taken::Copied`]: recorded as the
    /// title states them, the zeros copied in behind ([`copied_batch`]).
    copied: Vec<usize>,
    /// The call is on a direct list (`!list.is_compute()`), the only kind a
    /// target can be cleared on.
    direct: bool,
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
pub(crate) fn read(count: u32, groups: *const u8, read: &mut Read) {
    read.kept.clear();
    read.dropped = [0; 2];
    read.orders_indirect = false;
    read.widened = 0;
    read.any_access = 0;
    read.textures.clear();
    read.released.clear();
    read.copies.clear();
    read.says.clear();
    read.twins.clear();
    read.twin_keeps.clear();
    read.twin_textures.clear();
    read.refused = 0;
    read.zeroed.clear();
    read.copied.clear();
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
                    let rar_war = barrier_rar_war_enabled();
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        read.take_buffer(g, rar_war);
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
                        read.texture(r);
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

const BARRIER_FLAG_DISCARD: u32 = 1;

/// Queue-specific UAV / COMMON enhanced-barrier layout values that may touch a
/// depth texture's colour twin alongside generic `UNORDERED_ACCESS` / `COMMON`.
#[cfg(test)]
fn layout_touches_twin(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_COMMON | LAYOUT_UNORDERED_ACCESS | 18 | 20 | 24 | 26
    )
}

/// Pure decision helper for a depth-twin texture barrier: returns
/// `(emit_global, twin_copy)` where `twin_copy` is `Some(true)` for `twin_in`
/// (`depth -> twin`), `Some(false)` for `twin_out` (`twin -> depth`), or `None`.
#[cfg(test)]
fn twin_barrier_actions(from: u32, to: u32, flags: u32) -> (bool, Option<bool>) {
    let emit_global = layout_touches_twin(from) || layout_touches_twin(to);
    let discarded = (flags & BARRIER_FLAG_DISCARD) != 0;
    let copy = if to == LAYOUT_UNORDERED_ACCESS
        && !discarded
        && !matches!(from, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED)
    {
        Some(true)
    } else if from == LAYOUT_UNORDERED_ACCESS
        && !discarded
        && !matches!(to, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED)
    {
        Some(false)
    } else {
        None
    };
    (emit_global, copy)
}

/// Whether a non-entering/exiting depth texture transition can touch a UAV twin.
fn depth_transition_touches_twin(r: &TextureRecord) -> bool {
    const SHADING_SYNC: u32 =
        SYNC_ALL | SYNC_ALL_SHADING | SYNC_COMPUTE_SHADING | SYNC_PIXEL_SHADING | SYNC_NON_PIXEL_SHADING;
    let common_shading = |i: usize| {
        r.layout[i] == LAYOUT_COMMON && r.access[i] == ACCESS_COMMON && r.sync[i] & SHADING_SYNC != 0
    };
    matches!(r.layout[0], LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UAV | LAYOUT_COMPUTE_UAV)
        || matches!(r.layout[1], LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UAV | LAYOUT_COMPUTE_UAV)
        || common_shading(0)
        || common_shading(1)
        || (r.access[0] | r.access[1]) & ACCESS_UNORDERED_ACCESS != 0
}

/// Masks a raw title sync mask to valid UAV-compatible sync bits for `direct` vs
/// `compute` command lists, preventing invalid sync/access pairings (ID 1330)
/// and graphics sync bits on compute lists.
fn twin_uav_sync(sync: u32, direct: bool) -> u32 {
    const DIRECT_UAV_SYNC: u32 = SYNC_DRAW
        | SYNC_VERTEX_SHADING
        | SYNC_PIXEL_SHADING
        | SYNC_COMPUTE_SHADING
        | SYNC_RAYTRACING
        | SYNC_ALL_SHADING
        | SYNC_NON_PIXEL_SHADING
        | SYNC_EMIT_RTAS_POSTBUILD
        | SYNC_CLEAR_UAV
        | SYNC_BUILD_RTAS;
    const COMPUTE_UAV_SYNC: u32 =
        SYNC_COMPUTE_SHADING | SYNC_RAYTRACING | SYNC_EMIT_RTAS_POSTBUILD | SYNC_CLEAR_UAV | SYNC_BUILD_RTAS;

    if sync == SYNC_NONE {
        return SYNC_NONE;
    }
    if sync & SYNC_ALL != 0 {
        return SYNC_ALL;
    }
    if direct {
        sync & DIRECT_UAV_SYNC
    } else {
        let mut s = sync;
        if s & (SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING) != 0 {
            s = (s & !(SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING)) | SYNC_COMPUTE_SHADING;
        }
        s & COMPUTE_UAV_SYNC
    }
}

fn can_fuse_plane_pass(textures: &[Texture], tex_idx: usize, sub: [u32; 6], direct: bool) -> bool {
    if !direct || !is_whole(sub) {
        return false;
    }
    let Some(t) = textures.get(tex_idx) else {
        return false;
    };
    t.layout[0] == LAYOUT_COMMON
        && is_whole(t.sub)
        && t.flags == 0
        && !textures
            .iter()
            .enumerate()
            .any(|(i, other)| i != tex_idx && other.resource == t.resource)
}

fn fuse_plane_pass_barrier(tex: &mut Texture) {
    tex.layout[0] = LAYOUT_DEPTH_STENCIL_WRITE;
    tex.sync[0] = SYNC_DEPTH_STENCIL;
    tex.access[0] = ACCESS_DEPTH_STENCIL_WRITE;
}

/// Whether an entry is one half of a split barrier (`SYNC_SPLIT` in either
/// sync slot). Split halves must keep identical access pairs and stay paired,
/// so they are never merged, never used to cover another entry, and never
/// dropped by subsumption.
fn has_split(g: Global) -> bool {
    g.sync.iter().any(|&s| s & SYNC_SPLIT != 0)
}

/// Expands compound `D3D12_BARRIER_SYNC` scopes (`DRAW`, `ALL_SHADING`,
/// `NON_PIXEL_SHADING`) into their constituent leaf stage bits so subset
/// checks see equivalences such as `PIXEL | NON_PIXEL == ALL_SHADING`.
fn sync_expand(mut s: u32) -> u32 {
    if s & SYNC_DRAW != 0 {
        s = (s & !SYNC_DRAW)
            | SYNC_INDEX_INPUT
            | SYNC_VERTEX_SHADING
            | SYNC_PIXEL_SHADING
            | SYNC_DEPTH_STENCIL
            | SYNC_RENDER_TARGET;
    }
    if s & SYNC_ALL_SHADING != 0 {
        s = (s & !SYNC_ALL_SHADING)
            | SYNC_VERTEX_SHADING
            | SYNC_PIXEL_SHADING
            | SYNC_COMPUTE_SHADING
            | SYNC_RAYTRACING;
    }
    if s & SYNC_NON_PIXEL_SHADING != 0 {
        s = (s & !SYNC_NON_PIXEL_SHADING)
            | SYNC_VERTEX_SHADING
            | SYNC_COMPUTE_SHADING
            | SYNC_RAYTRACING;
    }
    s
}

/// Whether sync scope `a` covers every execution stage of `b`.
fn sync_covers(a: u32, b: u32) -> bool {
    if (a | b) & SYNC_SPLIT != 0 {
        return a == b;
    }
    if a & SYNC_ALL != 0 {
        return true;
    }
    if b & SYNC_ALL != 0 {
        return false;
    }
    let ae = sync_expand(a);
    let be = sync_expand(b);
    (be & !ae) == 0
}

/// Whether access mask `a` covers access mask `b` on one side of a barrier.
/// `ACCESS_COMMON` (0) covers any specific access (never `ACCESS_NO_ACCESS`),
/// while a specific access bitmask NEVER covers `ACCESS_COMMON`.
fn access_covers(a: u32, b: u32) -> bool {
    a == b
        || (a == ACCESS_COMMON && b != ACCESS_NO_ACCESS)
        || (a != ACCESS_NO_ACCESS && b != ACCESS_NO_ACCESS && b != ACCESS_COMMON && a & b == b)
}

/// Union of two access masks for a merged barrier, or `None` when either is
/// `ACCESS_NO_ACCESS`. `ACCESS_COMMON` absorbs any specific access.
fn merge_access(a: u32, b: u32) -> Option<u32> {
    if a == ACCESS_NO_ACCESS || b == ACCESS_NO_ACCESS {
        return None;
    }
    Some(if a == ACCESS_COMMON || b == ACCESS_COMMON { ACCESS_COMMON } else { a | b })
}

/// `LARP_BARRIER_RAR_WAR` parser (default ON; `"0"`/`"off"`/`"false"`/`"no"` disables).
fn barrier_rar_war_setting(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

/// Whether same-domain buffer RAR barrier elision runs in [`read`]
/// (`LARP_BARRIER_RAR_WAR`, default ON; set `0` to disable).
fn barrier_rar_war_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = barrier_rar_war_setting(std::env::var("LARP_BARRIER_RAR_WAR").ok().as_deref());
        tracing::info!(
            enabled = on,
            "barriers: same-domain buffer RAR elision (LARP_BARRIER_RAR_WAR={})",
            if on { "1" } else { "0" }
        );
        on
    })
}

/// Optimizes a known, non-`SYNC_NONE` title buffer barrier when enabled
/// (`LARP_BARRIER_RAR_WAR`, default ON; set `0` to disable):
/// - Same-domain, covered-sync Read-After-Read (RAR) buffer barriers are
///   no-ops and return `None` only when `!g.orders_indirect()`,
///   `(after & !before) == 0`, and `sync_covers(g.sync[0], g.sync[1])` (so
///   compound scopes like `SYNC_ALL_SHADING` cover `SYNC_COMPUTE_SHADING` while
///   cross-cache-domain RAR such as `SRV -> INDIRECT_ARGUMENT`, `SRV -> CBV`,
///   and `SRV -> INDEX_BUFFER` is NEVER elided).
/// - WAR barriers are NEVER rewritten to `[ACCESS_NO_ACCESS, ACCESS_NO_ACCESS]`
///   (non-`NONE`/`SPLIT` sync with `ACCESS_NO_ACCESS` violates D3D12 Enhanced
///   Barriers validation).
///
/// Conservatively keeps the barrier unchanged whenever disabled, `ACCESS_COMMON`
/// or `ACCESS_NO_ACCESS` is present on either side, `SYNC_SPLIT` is set, either
/// side contains any write bit (RAW/WAW/WAR), or `orders_indirect()` holds.
fn optimize_buffer_global(g: Global, enabled: bool) -> Option<Global> {
    if !enabled || has_split(g) {
        return Some(g);
    }
    let [before, after] = g.access;
    let before_ro = before != ACCESS_COMMON
        && before != ACCESS_NO_ACCESS
        && (before & BUFFER_WRITE_ACCESS) == 0;
    let after_ro = after != ACCESS_COMMON
        && after != ACCESS_NO_ACCESS
        && (after & BUFFER_WRITE_ACCESS) == 0;
    if before_ro
        && after_ro
        && !g.orders_indirect()
        && (after & !before) == 0
        && sync_covers(g.sync[0], g.sync[1])
    {
        return None;
    }
    Some(g)
}

/// Union of two sync masks for a merged barrier, or `None` when either is
/// `SYNC_NONE` or carries `SYNC_SPLIT`. `SYNC_ALL` absorbs specific sync bits.
fn merge_sync(a: u32, b: u32) -> Option<u32> {
    if a == SYNC_NONE || b == SYNC_NONE || (a | b) & SYNC_SPLIT != 0 {
        return None;
    }
    Some(if (a | b) & SYNC_ALL != 0 { SYNC_ALL } else { a | b })
}

/// `LARP_BARRIER_MERGE=0` kill-switch parser (default ON; only `"0"` disables).
fn barrier_merge_setting(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("0"))
}

/// Whether same-sync merging and subsumption run in [`dedup_globals`]
/// (`LARP_BARRIER_MERGE`, default ON; set `0` for A/B testing).
fn barrier_merge_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| barrier_merge_setting(std::env::var("LARP_BARRIER_MERGE").ok().as_deref()))
}

/// `LARP_COALESCE_LIST_BARRIERS` parser (default ON; `"0"`/`"off"`/`"false"`/`"no"` disables).
fn coalesce_list_barriers_setting(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

/// Whether cross-call enhanced barrier batching/coalescing is active on
/// [`HostList`] and `PreludeWork::TitleBarriers` (`LARP_COALESCE_LIST_BARRIERS`,
/// default ON; set `0` to disable cleanly).
pub(crate) fn coalesce_list_barriers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = coalesce_list_barriers_setting(std::env::var("LARP_COALESCE_LIST_BARRIERS").ok().as_deref());
        tracing::info!(
            enabled = on,
            "barriers: cross-call enhanced barrier coalescing (LARP_COALESCE_LIST_BARRIERS={})",
            if on { "1" } else { "0" }
        );
        on
    })
}

/// Deduplicates, merges compatible sync/access pairs, and subsumption-prunes
/// `Global` barriers in place within a single `Barrier()` call, collapsing to
/// `[FULL]` when `FULL` is present (preserving split barrier halves).
fn dedup_globals(kept: &mut Vec<Global>) {
    dedup_globals_with(kept, barrier_merge_enabled());
}

fn dedup_globals_with(kept: &mut Vec<Global>, merge_enabled: bool) {
    if merge_enabled && kept.len() > 1 {
        if kept.contains(&FULL) {
            let splits: Vec<Global> = kept.iter().copied().filter(|&g| has_split(g)).collect();
            kept.clear();
            kept.push(FULL);
            kept.extend(splits);
            return;
        }
        // 1. Merge non-split entries that introduce zero false stage dependencies:
        //    - identical sync masks: union access masks if `global_takes()` holds;
        //    - identical before-sync & access pair: union after-sync masks;
        //    - identical after-sync & access pair: union before-sync masks.
        let mut merged: Vec<Global> = Vec::with_capacity(kept.len());
        for &g in kept.iter() {
            if has_split(g) {
                merged.push(g);
                continue;
            }
            let mut combined = false;
            for prev in &mut merged {
                if has_split(*prev) {
                    continue;
                }
                if prev.sync == g.sync
                    && let (Some(a0), Some(a1)) =
                        (merge_access(prev.access[0], g.access[0]), merge_access(prev.access[1], g.access[1]))
                {
                    let candidate = Global { sync: prev.sync, access: [a0, a1] };
                    if candidate.global_takes() {
                        *prev = candidate;
                        combined = true;
                        break;
                    }
                } else if prev.sync[0] == g.sync[0]
                    && prev.access == g.access
                    && let Some(s1) = merge_sync(prev.sync[1], g.sync[1])
                {
                    prev.sync[1] = s1;
                    combined = true;
                    break;
                } else if prev.sync[1] == g.sync[1]
                    && prev.access == g.access
                    && let Some(s0) = merge_sync(prev.sync[0], g.sync[0])
                {
                    prev.sync[0] = s0;
                    combined = true;
                    break;
                }
            }
            if !combined {
                merged.push(g);
            }
        }
        // 2. Drop entries covered on both sync and both access slots by
        //    another entry in the same call (exact duplicates keep the first).
        kept.clear();
        for (i, &g) in merged.iter().enumerate() {
            let covered = !has_split(g)
                && merged.iter().enumerate().any(|(j, &other)| {
                    i != j
                        && !(g == other && i < j)
                        && !has_split(other)
                        && other.subsumes(g)
                });
            if !covered {
                kept.push(g);
            }
        }
        return;
    }
    if kept.len() <= 1 {
        return;
    }
    if kept.contains(&FULL) {
        let splits: Vec<Global> = kept.iter().copied().filter(|&g| has_split(g)).collect();
        kept.clear();
        kept.push(FULL);
        kept.extend(splits);
        return;
    }
    let mut write = 0usize;
    for read in 0..kept.len() {
        let g = kept[read];
        if !kept[..write].contains(&g) {
            kept[write] = g;
            write += 1;
        }
    }
    kept.truncate(write);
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

    /// Deduplicates, merges, and subsumes global barriers within a single
    /// `Barrier()` call ([`dedup_globals`]).
    fn dedup_kept(&mut self) {
        dedup_globals(&mut self.kept);
    }

    /// One texture entry of a group, as a barrier on the texture's host
    /// texture (made now if it is not: the module's notes), with what it
    /// says to the list and to the texture's twin.
    fn texture(&mut self, r: &TextureRecord) {
        use windows::core::Interface;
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
        let [mut before, mut after] = [0, 1].map(|i| side(r.layout[i], r.access[i], r.sync[i], depth_unordered));
        // Sanitize `SyncBefore = SYNC_NONE` on non-`UNDEFINED` layouts too (`ID #1417`).
        let (before_access, before_sync) = sanitize_sync_none(before.0, before.1, before.2);
        before.1 = before_access;
        before.2 = before_sync;
        // Under D3D12 Enhanced Barriers, transitioning to `LAYOUT_UNDEFINED` forces
        // `SyncAfter = SYNC_NONE`, which forbids ANY subsequent access to the same
        // subresource within the same `ExecuteCommandLists` scope (`ID #1417`) —
        // even when a later list acquires from `LAYOUT_UNDEFINED`. Keeping the
        // resource in its prior layout (`before.0`, or `LAYOUT_COMMON` if `before.0`
        // was also `UNDEFINED`) avoids any layout transition/decompression cost while
        // keeping every subsequent `LayoutBefore = LAYOUT_UNDEFINED` acquire 100% legal.
        let released = after.0 == LAYOUT_UNDEFINED;
        if released {
            after.0 = if before.0 != LAYOUT_UNDEFINED { before.0 } else { LAYOUT_COMMON };
            after.1 = ACCESS_NO_ACCESS;
            after.2 = SYNC_NONE;
        }
        let (after_access, after_sync) = sanitize_sync_none(after.0, after.1, after.2);
        after.1 = after_access;
        after.2 = after_sync;
        let at = match self.copies.iter().position(|c| std::sync::Arc::ptr_eq(c, &copy)) {
            Some(at) => at,
            None => {
                self.copies.push(copy.clone());
                self.copies.len() - 1
            }
        };
        let tex_idx = self.textures.len();
        if let Some(twin) = twin {
            let scoped = twin_scoped();
            let [from, to] = r.layout;
            let discarded = scoped && (r.flags & BARRIER_FLAG_DISCARD) != 0;
            if to == LAYOUT_UNORDERED_ACCESS
                && !discarded
                && !matches!(from, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED)
            {
                self.twins.push(TwinWork { into: true, at, twin, sub: r.sub, tex_idx });
            } else if from == LAYOUT_UNORDERED_ACCESS
                && !discarded
                && !matches!(to, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED)
            {
                self.twins.push(TwinWork { into: false, at, twin, sub: r.sub, tex_idx });
            } else if !scoped || depth_transition_touches_twin(r) {
                // Pure DSV <-> SRV transitions never touch unordered-access
                // twin textures; only emit targeted twin UAV barriers when a
                // UAV/shading-COMMON edge actually references them (and on
                // planar D32S8/D24S8 textures, skip the untouched plane's twin).
                let planes = if scoped && twin.through.is_some() {
                    planar_twin_planes(copy.shape(), r.sub).unwrap_or((true, true))
                } else {
                    (true, true)
                };
                self.push_twin_uav_barriers(&twin, r.sync, planes);
            }
        }
        let mut zeros = false;
        // (Only an entry out of the undefined layout on a direct list takes a
        // pooled texture into use: other entries and 16+ GB cards where
        // `copy.pooled() == false` cost no `GetDesc` query.)
        if should_zero_pooled_candidate(self.direct, r.layout, copy.pooled()) {
            // SAFETY: a plain query on a live resource.
            let desc = unsafe { copy.texture.GetDesc() };
            if let Some(taken) = taken(r.layout, r.flags, desc.Flags, desc.Format.0 as u32, desc.SampleDesc.Count) {
                note_taken(taken);
                let list = match taken {
                    Taken::Cleared => Some(&mut self.zeroed),
                    Taken::Copied => Some(&mut self.copied),
                    _ => None,
                };
                zeros = list.is_some();
                list.into_iter().for_each(|list| list.push(self.textures.len()));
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
        self.released.push(released);
        self.says.push((at, zeros || written_layout(r.layout[1])));
    }

    fn push_twin_uav_barriers(
        &mut self,
        twin: &std::sync::Arc<crate::resource::Twin>,
        raw_sync: [u32; 2],
        (touches_depth, touches_stencil): (bool, bool),
    ) {
        // Split UAV barrier Begin half (`after == SYNC_SPLIT`) is deferred to the
        // End half; on the End half (`before == SYNC_SPLIT`), materialize a full
        // shading before-sync so UAV-to-UAV ordering on depth twins is never dropped.
        if raw_sync[1] & SYNC_SPLIT != 0 {
            return;
        }
        let before = if raw_sync[0] & SYNC_SPLIT != 0 {
            if self.direct { SYNC_ALL_SHADING } else { SYNC_COMPUTE_SHADING }
        } else {
            twin_uav_sync(raw_sync[0], self.direct)
        };
        let after = twin_uav_sync(raw_sync[1], self.direct);
        let sync = [before, after];
        if sync[0] == SYNC_NONE || sync[1] == SYNC_NONE {
            return;
        }
        let (asked_colour, asked_plane) = twin.asked();
        let access = [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS];
        let layout = [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS];
        let mut pushed = false;
        let want_colour = asked_colour && (twin.through.is_none() || touches_stencil);
        let want_plane = asked_plane && touches_depth;
        if want_colour {
            self.twin_textures.push(texture_whole(&twin.colour, sync, access, layout));
            pushed = true;
        }
        if want_plane && let Some(plane) = &twin.plane {
            self.twin_textures.push(texture_whole(plane, sync, access, layout));
            pushed = true;
        }
        if pushed {
            self.twin_keeps.push(twin.clone());
        }
    }

    fn keep(&mut self, g: Global) {
        self.orders_indirect |= g.orders_indirect();
        self.kept.push(g);
    }

    /// One buffer entry of a group: kept (with optional RAR elision / WAR
    /// execution-only narrowing), dropped, or made [`FULL`].
    fn take_buffer(&mut self, g: Global, rar_war: bool) {
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
        } else if g.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
        } else if let Some(opt) = optimize_buffer_global(g, rar_war) {
            #[cfg(feature = "diagnostics")]
            if opt.access != g.access {
                stats::add(stats::WAR_NARROWED, 1);
            }
            self.keep(opt);
        } else {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::RAR_DROPPED, 1);
        }
    }

    /// One entry of a group without RAR/WAR rewriting (test helper).
    #[cfg(test)]
    fn take(&mut self, g: Global) {
        self.take_buffer(g, false);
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
    /// - Before a copy: earlier accesses, including copies and uploads
    ///   recorded outside this helper; the copy after, named by its sync.
    /// - Between the two copies through a list buffer: the first copy's
    ///   read of a range the second writes.
    /// - After a copy: its reads and writes before; anything after.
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
            Wait::CopyBefore => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Wait::CopyBetween => Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] },
            Wait::CopyAfter => Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON] },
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

/// Records the wait `wait` of the layer's own into `list`: coalesces with any
/// pending buffered barriers on `list` and flushes immediately onto `list7` so
/// back-to-back copies (e.g. `Wait::CopyBetween`) are strictly ordered.
pub(crate) fn wait(list: &HostList, wait: Wait) {
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), wait.global().text());
        if wait == Wait::Dump {
            // (Not the dump's draw's number for what follows.)
            crate::capture::keep_last_op(|| list.note_op(line));
        } else {
            list.note_op(line);
        }
        recorded(list, wait.site());
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(wait.site());
    if wait != Wait::ClampAfter {
        list.bump_indirect_epoch();
    }
    list.flush_barriers_with_extra(&[wait.global()], &[]);
    list.noted_barrier();
}

/// GPU work that writes a buffer: shaders (unordered access), unordered-access
/// clears and copies.
const BUFFER_WRITERS: (u32, u32) = (
    SYNC_ALL_SHADING | SYNC_CLEAR_UAV | SYNC_COPY,
    ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST,
);

/// Before a copy on the card reads a buffer the list's GPU work may just have
/// written ([`HostList::card_constants_at`]): those writes made visible to the
/// copy. A legacy unordered-access barrier only orders unordered access
/// against unordered access, so the copy could read values still in the
/// writers' caches (VODKA 0.7.4 saw the rain particle counters of
/// `CS_UpdateDecals` read as zeros: no falling rain).
pub(crate) const CARD_COPY_SOURCE: Global = Global {
    sync: [BUFFER_WRITERS.0, SYNC_COPY],
    access: [BUFFER_WRITERS.1, ACCESS_COPY_SOURCE],
};

/// After that copy: later writes to the source wait for the copy's reads.
pub(crate) const CARD_COPY_SOURCE_DONE: Global = Global {
    sync: [SYNC_COPY, BUFFER_WRITERS.0],
    access: [ACCESS_COPY_SOURCE, BUFFER_WRITERS.1],
};

/// `LARP_CARD_COPY_SYNC` (default on; `0`/`off` = the legacy unordered-access
/// barrier as before): [`CARD_COPY_SOURCE`] and [`CARD_COPY_SOURCE_DONE`]
/// around copies on the card. From VODKA 0.7.4 (17b0a519, 7e112941). Read once.
pub(crate) fn card_copy_sync() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_CARD_COPY_SYNC")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        tracing::info!(on, "card copies: sources synchronized with enhanced barriers (LARP_CARD_COPY_SYNC)");
        on
    })
}

fn parse_default_on_switch(val: Option<&str>) -> bool {
    let Some(raw) = val.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    !matches!(raw.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

/// `LARP_CARD_COPY_SCOPED` (default ON; `=0` falls back to global
/// [`CARD_COPY_SOURCE`] + legacy resource transitions): replaces global
/// barriers around [`HostList::card_constants_at`] with targeted Enhanced
/// `D3D12_BUFFER_BARRIER`s on ONLY the source and constants buffers.
pub(crate) fn card_copy_scoped() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_default_on_switch(std::env::var("LARP_CARD_COPY_SCOPED").ok().as_deref());
        if !on {
            tracing::info!("card copies: scoped buffer barriers disabled (LARP_CARD_COPY_SCOPED=0)");
        }
        on
    })
}

/// `LARP_TWIN_SCOPED` (default ON; `=0` disables scoped depth-twin discard,
/// planar, UAV-edge, and `TwinsKept` optimizations for A/B debugging).
pub(crate) fn twin_scoped() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_default_on_switch(std::env::var("LARP_TWIN_SCOPED").ok().as_deref());
        if !on {
            tracing::info!("depth twins: scoped twin barrier optimizations disabled (LARP_TWIN_SCOPED=0)");
        }
        on
    })
}

/// Scoped Enhanced `D3D12_BUFFER_BARRIER` builders for [`HostList::card_constants_at`],
/// targeting ONLY the constants scratch buffer and optional card-copy source
/// buffer instead of emitting pipeline-wide global barriers or legacy transitions.
pub(crate) mod card_copy {
    use super::*;

    const VIEW_READS: u32 = ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE;
    const CARD_WRITES: u32 = ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST;

    #[derive(Clone, Copy)]
    struct Scopes {
        readers: u32,
        writers: u32,
    }

    impl Scopes {
        const fn of(compute: bool) -> Self {
            let shading = if compute {
                SYNC_COMPUTE_SHADING
            } else {
                SYNC_ALL_SHADING
            };
            Self {
                readers: shading,
                writers: shading | SYNC_CLEAR_UAV | SYNC_COPY,
            }
        }
    }

    #[derive(Clone, Copy)]
    pub(crate) struct CopyBarriers {
        held: [Buffer; 2],
        len: usize,
    }

    impl CopyBarriers {
        const fn new() -> Self {
            let empty = Buffer {
                sync: [0, 0],
                access: [0, 0],
                resource: std::ptr::null_mut(),
                offset: 0,
                size: u64::MAX,
            };
            Self {
                held: [empty; 2],
                len: 0,
            }
        }

        fn push(&mut self, resource: *mut core::ffi::c_void, sync: [u32; 2], access: [u32; 2]) {
            self.held[self.len] = Buffer {
                sync,
                access,
                resource,
                offset: 0,
                size: u64::MAX,
            };
            self.len += 1;
        }

        pub(crate) fn as_slice(&self) -> &[Buffer] {
            &self.held[..self.len]
        }
    }

    /// Buffer barriers emitted before `CopyBufferRegion(constants, ..., source, ...)`.
    pub(crate) fn before_copy(
        compute: bool,
        source: Option<*mut core::ffi::c_void>,
        constants: *mut core::ffi::c_void,
        readable: bool,
    ) -> CopyBarriers {
        let scopes = Scopes::of(compute);
        let mut barriers = CopyBarriers::new();
        if readable {
            barriers.push(constants, [scopes.readers, SYNC_COPY], [VIEW_READS, ACCESS_COPY_DEST]);
        }
        if let Some(source) = source {
            barriers.push(source, [scopes.writers, SYNC_COPY], [CARD_WRITES, ACCESS_COPY_SOURCE]);
        }
        barriers
    }

    /// Buffer barriers emitted after `CopyBufferRegion(constants, ..., source, ...)`.
    pub(crate) fn after_copy(
        compute: bool,
        source: Option<*mut core::ffi::c_void>,
        constants: *mut core::ffi::c_void,
    ) -> CopyBarriers {
        let scopes = Scopes::of(compute);
        let mut barriers = CopyBarriers::new();
        barriers.push(constants, [SYNC_COPY, scopes.readers], [ACCESS_COPY_DEST, VIEW_READS]);
        if let Some(source) = source {
            barriers.push(source, [SYNC_COPY, scopes.writers], [ACCESS_COPY_SOURCE, CARD_WRITES]);
        }
        barriers
    }

    /// Flushes any pending coalesced title barriers on `list` and emits the
    /// targeted `D3D12_BUFFER_BARRIER` batch via Enhanced Barriers.
    pub(crate) fn record_on(list: &HostList, barriers: &CopyBarriers) {
        let slice = barriers.as_slice();
        if slice.is_empty() {
            return;
        }
        list.flush_pending_barriers();
        record_buffers7_typed(&list.list7, list.is_compute(), slice);
        list.noted_barrier();
    }
}

/// Records `global` alone on `list` (flushing any pending coalesced barriers
/// ahead of it and sanitizing for compute lists via [`record`]).
pub(crate) fn global(list: &HostList, global: Global) {
    list.flush_barriers_with_extra(&[global], &[]);
    list.noted_barrier();
}

/// Masks a legacy `D3D12_RESOURCE_STATES` bitmask down to states strictly legal
/// on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list.
#[inline]
pub(crate) fn compute_legacy_state(state: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_STATES {
    D3D12_RESOURCE_STATES((state.0 as u32 & COMPUTE_LEGACY_LEGAL) as i32)
}

/// Whether enhanced barrier layout `layout` is restricted to `DIRECT` queues
/// (`RENDER_TARGET`, `DEPTH_STENCIL_*`, `RESOLVE_*`, `SHADING_RATE_SOURCE`, or
/// `DIRECT_QUEUE_*` 18..=23).
#[inline]
pub(crate) fn is_graphics_only_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_RENDER_TARGET
            | LAYOUT_DEPTH_STENCIL_WRITE
            | LAYOUT_DEPTH_STENCIL_READ
            | LAYOUT_RESOLVE_SOURCE
            | LAYOUT_RESOLVE_DEST
            | LAYOUT_SHADING_RATE_SOURCE
            | 18..=23
    )
}

/// Whether any texture barrier in `barriers` names a `DIRECT`-only layout before
/// or after the transition.
pub(crate) fn has_graphics_only_layout(barriers: &[Texture]) -> bool {
    barriers
        .iter()
        .any(|t| is_graphics_only_layout(t.layout[0]) || is_graphics_only_layout(t.layout[1]))
}

/// Maps any `D3D12_BARRIER_SYNC` mask to a mask strictly legal on
/// `D3D12_COMMAND_LIST_TYPE_COMPUTE`.
#[inline]
pub(crate) fn compute_sync(sync: u32) -> u32 {
    if sync == SYNC_NONE {
        return SYNC_NONE;
    }
    if sync & SYNC_ALL != 0 {
        return SYNC_ALL;
    }
    let mut mapped = sync & COMPUTE_SYNC_LEGAL;
    if sync & (SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING) != 0 {
        mapped |= SYNC_COMPUTE_SHADING;
    }
    if mapped == SYNC_NONE { SYNC_ALL } else { mapped }
}

/// Sanitizes an enhanced barrier `(sync, access)` pair for
/// `D3D12_COMMAND_LIST_TYPE_COMPUTE`, stripping graphics-only bits and ensuring
/// sync/access compatibility required by D3D12 validation.
#[inline]
pub(crate) fn compute_sync_access(sync: u32, access: u32) -> (u32, u32) {
    let mut s = compute_sync(sync);
    if s == SYNC_NONE {
        return (SYNC_NONE, ACCESS_NO_ACCESS);
    }
    if access == ACCESS_NO_ACCESS {
        return (s, ACCESS_NO_ACCESS);
    }
    if access == ACCESS_COMMON {
        return (s, ACCESS_COMMON);
    }
    let a = access & COMPUTE_ACCESS_LEGAL;
    if a == 0 {
        return (s, ACCESS_COMMON);
    }
    if s != SYNC_ALL {
        if a & (ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE) != 0
            && s & (SYNC_COMPUTE_SHADING | SYNC_RAYTRACING) == 0
        {
            s = SYNC_ALL;
        } else if a & ACCESS_UNORDERED_ACCESS != 0
            && s & (SYNC_COMPUTE_SHADING | SYNC_RAYTRACING | SYNC_CLEAR_UAV) == 0
        {
            s = SYNC_ALL;
        } else if a & ACCESS_INDIRECT_ARGUMENT != 0 && s & SYNC_EXECUTE_INDIRECT == 0 {
            s = SYNC_ALL;
        } else if a & (ACCESS_COPY_DEST | ACCESS_COPY_SOURCE) != 0 && s & SYNC_COPY == 0 {
            s = SYNC_ALL;
        } else if a & (ACCESS_RTAS_READ | ACCESS_RTAS_WRITE) != 0
            && s & (SYNC_RAYTRACING | SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_EMIT_RTAS_POSTBUILD) == 0
        {
            s = SYNC_ALL;
        }
    }
    (s, a)
}

/// Maps any `D3D12_BARRIER_LAYOUT` value to a layout strictly legal on
/// `D3D12_COMMAND_LIST_TYPE_COMPUTE`. `DIRECT_QUEUE_*` layouts map to their
/// queue-agnostic equivalents (`COMMON`, `GENERIC_READ`, `UNORDERED_ACCESS`,
/// `SHADER_RESOURCE`, `COPY_SOURCE`, `COPY_DEST`); graphics-only layouts map
/// to `LAYOUT_COMMON`.
#[inline]
pub(crate) fn compute_layout(layout: u32) -> u32 {
    match layout {
        LAYOUT_UNDEFINED
        | LAYOUT_COMMON
        | LAYOUT_GENERIC_READ
        | LAYOUT_UNORDERED_ACCESS
        | LAYOUT_SHADER_RESOURCE
        | LAYOUT_COPY_SOURCE
        | LAYOUT_COPY_DEST
        | 24..=29 => layout,
        18 => LAYOUT_COMMON,
        19 => LAYOUT_GENERIC_READ,
        20 => LAYOUT_UNORDERED_ACCESS,
        21 => LAYOUT_SHADER_RESOURCE,
        22 => LAYOUT_COPY_SOURCE,
        23 => LAYOUT_COPY_DEST,
        _ => LAYOUT_COMMON,
    }
}

/// Access bits compatible with a compute-legal texture layout (excluding
/// `ACCESS_COMMON` and `ACCESS_NO_ACCESS`, handled separately).
#[inline]
fn compute_layout_allowed_access(layout: u32) -> u32 {
    match layout {
        LAYOUT_COMMON | 24 => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE | ACCESS_COPY_DEST | ACCESS_UNORDERED_ACCESS,
        LAYOUT_GENERIC_READ | 25 => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
        LAYOUT_UNORDERED_ACCESS | 26 => ACCESS_UNORDERED_ACCESS,
        LAYOUT_SHADER_RESOURCE | 27 => ACCESS_SHADER_RESOURCE,
        LAYOUT_COPY_SOURCE | 28 => ACCESS_COPY_SOURCE,
        LAYOUT_COPY_DEST | 29 => ACCESS_COPY_DEST,
        _ => 0,
    }
}

/// Sanitizes a [`Buffer`] barrier for `D3D12_COMMAND_LIST_TYPE_COMPUTE`.
pub(crate) fn sanitize_compute_buffer(b: Buffer) -> Buffer {
    let (s0, a0) = compute_sync_access(b.sync[0], b.access[0]);
    let (s1, a1) = compute_sync_access(b.sync[1], b.access[1]);
    Buffer {
        sync: [s0, s1],
        access: [a0, a1],
        ..b
    }
}

/// Sanitizes a [`Global`] barrier for `D3D12_COMMAND_LIST_TYPE_COMPUTE`.
pub(crate) fn sanitize_compute_global(g: Global) -> Global {
    let (s0, a0) = compute_sync_access(g.sync[0], g.access[0]);
    let (s1, a1) = compute_sync_access(g.sync[1], g.access[1]);
    let mut out = Global { sync: [s0, s1], access: [a0, a1] };
    if !out.global_takes() {
        out.access = [ACCESS_COMMON, ACCESS_COMMON];
        if out.sync[0] == SYNC_NONE {
            out.sync[0] = SYNC_ALL;
        }
        if out.sync[1] == SYNC_NONE {
            out.sync[1] = SYNC_ALL;
        }
    }
    out
}

/// Sanitizes a [`Texture`] barrier for `D3D12_COMMAND_LIST_TYPE_COMPUTE`.
pub(crate) fn sanitize_compute_texture(t: Texture) -> Texture {
    let mut layouts = [compute_layout(t.layout[0]), compute_layout(t.layout[1])];
    if layouts[1] == LAYOUT_UNDEFINED {
        layouts[1] = if layouts[0] != LAYOUT_UNDEFINED {
            layouts[0]
        } else {
            LAYOUT_COMMON
        };
    }
    let mut sync = [0u32; 2];
    let mut access = [0u32; 2];
    for i in 0..2 {
        if layouts[i] == LAYOUT_UNDEFINED {
            sync[i] = SYNC_ALL;
            access[i] = ACCESS_NO_ACCESS;
            continue;
        }
        let (mut s, mut a) = compute_sync_access(t.sync[i], t.access[i]);
        if a != ACCESS_COMMON && a != ACCESS_NO_ACCESS {
            let allowed = compute_layout_allowed_access(layouts[i]);
            if a & !allowed != 0 {
                let kept = a & allowed;
                if kept != 0 {
                    a = kept;
                } else if matches!(layouts[i], LAYOUT_COMMON | 24) {
                    a = ACCESS_COMMON;
                } else {
                    // Never synthesize `SYNC_NONE` on either side (`before` or `after`)
                    // of a non-`UNDEFINED` layout (`D3D12 ID #1417` inside coalesced ECLs).
                    a = if allowed != 0 { allowed } else { ACCESS_COMMON };
                    s = match layouts[i] {
                        LAYOUT_COPY_SOURCE | LAYOUT_COPY_DEST | 28 | 29 => SYNC_COPY,
                        LAYOUT_UNORDERED_ACCESS | LAYOUT_SHADER_RESOURCE | 26 | 27 => SYNC_COMPUTE_SHADING,
                        _ => SYNC_ALL,
                    };
                }
            }
        }
        if s == SYNC_NONE && layouts[i] != LAYOUT_UNDEFINED {
            let allowed = compute_layout_allowed_access(layouts[i]);
            a = if matches!(layouts[i], LAYOUT_COMMON | 24) || allowed == 0 {
                ACCESS_COMMON
            } else {
                allowed
            };
            s = match layouts[i] {
                LAYOUT_COPY_SOURCE | LAYOUT_COPY_DEST | 28 | 29 => SYNC_COPY,
                LAYOUT_UNORDERED_ACCESS | LAYOUT_SHADER_RESOURCE | 26 | 27 => SYNC_COMPUTE_SHADING,
                _ => SYNC_ALL,
            };
        }
        sync[i] = s;
        access[i] = a;
    }
    Texture {
        sync,
        access,
        layout: layouts,
        ..t
    }
}

/// Records `globals` and `textures` directly onto `list7` without additional
/// queue-type rewriting.
fn record_raw(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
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

/// One `Barrier` call of the global barriers `globals` and the texture
/// barriers `textures` (not both empty), a group of each kind there is.
/// On a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list, every sync, access, and
/// layout is sanitized to compute-legal D3D12 values in thread-local scratch.
pub(crate) fn record(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    // SAFETY: `GetType()` is a plain read-only query on a live command list.
    if crate::queues::true_async_compute() && unsafe { list7.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE {
        thread_local! {
            static SCRATCH: std::cell::RefCell<(Vec<Global>, Vec<Texture>)> =
                const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
        }
        SCRATCH.with_borrow_mut(|(sg, st)| {
            sg.clear();
            sg.extend(globals.iter().copied().map(sanitize_compute_global));
            st.clear();
            st.extend(textures.iter().copied().map(sanitize_compute_texture));
            record_raw(list7, sg, st);
        });
        return;
    }
    record_raw(list7, globals, textures);
}

#[inline]
fn axis_overlap(a_start: u32, a_count: u32, b_start: u32, b_count: u32) -> bool {
    if a_count == 0 || b_count == 0 {
        return true;
    }
    let a_end = a_start.saturating_add(a_count);
    let b_end = b_start.saturating_add(b_count);
    a_start < b_end && b_start < a_end
}

/// Whether two `D3D12_BARRIER_SUBRESOURCE_RANGE` descriptors may refer to any
/// overlapping subresource on the same texture. Conservatively returns `true`
/// whenever either range covers all subresources or mixes single-index vs range
/// encoding (avoiding any D3D12 duplicate-subresource barrier error or lost
/// `A -> B -> C` layout transition edge).
fn subresources_overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    if is_whole(a) || is_whole(b) {
        return true;
    }
    if a[1] == 0 && b[1] == 0 {
        return a[0] == b[0];
    }
    if a[1] == 0 || b[1] == 0 {
        return true;
    }
    axis_overlap(a[0], a[1], b[0], b[1])
        && axis_overlap(a[2], a[3], b[2], b[3])
        && axis_overlap(a[4], a[5], b[4], b[5])
}

#[inline]
fn texture_has_split(t: Texture) -> bool {
    t.sync[0] & SYNC_SPLIT != 0 || t.sync[1] & SYNC_SPLIT != 0
}

/// Whether `t` transitions to/from `LAYOUT_UNDEFINED` or discards metadata
/// (`BARRIER_FLAG_DISCARD`): two distinct aliased `ID3D12Resource`s sharing the
/// same `poolheap` memory must never have a release (`-> LAYOUT_UNDEFINED`) and
/// acquire (`LAYOUT_UNDEFINED -> RT/UAV/DSV` + `DISCARD`) merged into the same
/// `Barrier()` call, because barriers within one `Barrier()` call have no
/// execution ordering under D3D12 Enhanced Barriers.
#[inline]
fn texture_is_alias_or_discard(t: Texture) -> bool {
    t.layout[0] == LAYOUT_UNDEFINED
        || t.layout[1] == LAYOUT_UNDEFINED
        || t.sync[1] == SYNC_NONE
        || (t.flags & BARRIER_FLAG_DISCARD) != 0
}

fn textures_conflict(existing: &[Texture], incoming: &[Texture]) -> bool {
    if existing.is_empty() || incoming.is_empty() {
        return false;
    }
    incoming.iter().any(|inc| {
        existing
            .iter()
            .any(|ex| ex.resource == inc.resource && subresources_overlap(ex.sub, inc.sub))
    })
}

/// Cross-call enhanced barrier coalescer buffered on [`HostList`] (and used to
/// coalesce folded `PreludeWork::TitleBarriers` batches) when
/// `LARP_COALESCE_LIST_BARRIERS` is enabled.
///
/// Soundness invariants:
/// - Must be flushed immediately before ANY non-barrier GPU command, query,
///   marker, or `Close()` so barriers never reorder across GPU work.
/// - Any incoming texture barrier whose `(resource, subresource)` overlaps a
///   buffered texture barrier flushes the pending batch first so exact layout
///   transition chains `A -> B -> C` are preserved across ordered `Barrier()`
///   calls without duplicate-subresource violations.
/// - Split barriers (`SYNC_SPLIT`) flush prior pending barriers and emit
///   immediately without coalescing across split boundaries.
#[derive(Default)]
pub(crate) struct PendingBarriers {
    globals: Vec<Global>,
    textures: Vec<Texture>,
}

// SAFETY: `Texture::resource` raw pointers refer to free-threaded D3D12
// `ID3D12Resource` COM interfaces held alive by `HostList::named` / `twins`
// (or prelude layout entries) until the list resets.
unsafe impl Send for PendingBarriers {}

impl PendingBarriers {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.globals.is_empty() && self.textures.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.globals.clear();
        self.textures.clear();
    }

    /// Buffers `(globals, textures)`, flushing prior buffered barriers via
    /// `emit` first if any texture subresource conflicts or a split barrier is
    /// encountered.
    pub(crate) fn push(
        &mut self,
        globals: &[Global],
        textures: &[Texture],
        mut emit: impl FnMut(&[Global], &[Texture]),
    ) {
        if globals.is_empty() && textures.is_empty() {
            return;
        }
        let must_isolate = globals.iter().any(|&g| has_split(g))
            || textures.iter().any(|&t| texture_has_split(t) || texture_is_alias_or_discard(t));
        if must_isolate {
            self.flush(&mut emit);
            emit(globals, textures);
            return;
        }
        if textures_conflict(&self.textures, textures) {
            self.flush(&mut emit);
        }
        self.globals.extend_from_slice(globals);
        self.textures.extend_from_slice(textures);
    }

    /// Deduplicates/merges buffered global barriers and emits a single
    /// `Barrier()` call via `emit`, then clears the buffer.
    pub(crate) fn flush(&mut self, mut emit: impl FnMut(&[Global], &[Texture])) {
        if self.is_empty() {
            return;
        }
        dedup_globals(&mut self.globals);
        emit(&self.globals, &self.textures);
        self.globals.clear();
        self.textures.clear();
    }

    /// Coalesces `(globals, textures)` with any pending barriers and flushes
    /// immediately via `emit`.
    pub(crate) fn flush_with_extra(
        &mut self,
        globals: &[Global],
        textures: &[Texture],
        mut emit: impl FnMut(&[Global], &[Texture]),
    ) {
        self.push(globals, textures, &mut emit);
        self.flush(&mut emit);
    }
}

/// Records folded `PreludeWork::TitleBarriers` batches onto `list7`, coalescing
/// consecutive batches via [`PendingBarriers`] when `LARP_COALESCE_LIST_BARRIERS`
/// is enabled.
pub(crate) fn record_batches(list7: &ID3D12GraphicsCommandList7, batches: &[Batch]) {
    if batches.is_empty() {
        return;
    }
    if !coalesce_list_barriers() || batches.len() == 1 {
        for batch in batches {
            batch.record(list7);
        }
        return;
    }
    let mut pending = PendingBarriers::default();
    for batch in batches {
        if batch.isolated {
            pending.flush(|g, t| record(list7, g, t));
            batch.record(list7);
        } else {
            pending.push(&batch.globals, &batch.textures, |g, t| record(list7, g, t));
        }
    }
    pending.flush(|g, t| record(list7, g, t));
}

/// One title `Barrier` / `sync_wait` call captured for optional folding of
/// barrier-only title lists into a submission prelude (`crate::host`).
#[derive(Clone)]
pub(crate) struct Batch {
    globals: Vec<Global>,
    textures: Vec<Texture>,
    /// True when the original call released at least one texture to
    /// `LAYOUT_UNDEFINED` (rewritten to a defined layout for `ID #1417`); must
    /// not be merged into the same `Barrier()` call as neighboring batches so
    /// alias-pool release/acquire ordering stays intact.
    isolated: bool,
}

// SAFETY: texture pointers reference free-threaded D3D12 resources. The
// originating host list's layout entries keep them alive until the batch runs.
unsafe impl Send for Batch {}

impl Batch {
    pub(crate) fn new(globals: &[Global], textures: &[Texture]) -> Self {
        Self::new_with_isolation(globals, textures, false)
    }

    pub(crate) fn new_with_isolation(globals: &[Global], textures: &[Texture], isolated: bool) -> Self {
        Self {
            globals: globals.to_vec(),
            textures: textures.to_vec(),
            isolated,
        }
    }

    pub(crate) fn full(&self) -> bool {
        self.textures.is_empty() && self.globals == [FULL]
    }

    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList7) {
        record(list, &self.globals, &self.textures);
    }
}

/// A title call `(count, groups)` on `list`: read, and recorded as one
/// `Barrier` call of its buffer entries as global barriers (those
/// ordering execute-indirect widened for the clamp's read,
/// [`Read::widen`]) and its texture entries as texture barriers (nothing
/// when no entry is left), with the copies of depth textures' twins ahead
/// of and behind it ([`Read::twins`]). The list is told what the entries
/// say of each texture (`HostList::stated`). Whether an entry orders
/// execute-indirect after it.
pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> bool {
    thread_local! {
        static READ: std::cell::RefCell<Read> = Default::default();
    }
    READ.with_borrow_mut(|read| {
        // Compute command lists (`LARP_TRUE_ASYNC_COMPUTE`) cannot record
        // `ClearRenderTargetView` or graphics-only clears.
        read.direct = !list.is_compute();
        self::read(count, groups, read);
        read.widen();
        read.host_access();
        read.dedup_kept();
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let recorded = if read.kept.is_empty() && read.textures.is_empty() {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global and {} texture barriers ({} twins given their depth textures, {} depth textures their twins)",
                    read.kept.len(),
                    read.textures.len(),
                    read.twins.iter().filter(|t| t.into).count(),
                    read.twins.iter().filter(|t| !t.into).count(),
                )
            };
            describe(count, groups, read, &recorded)
        });
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        let title_tex_count = read.textures.len();
        for (texture, &(at, says)) in read.textures.iter().zip(&read.says) {
            let after_layout = if list.is_compute() {
                compute_layout(texture.layout[1])
            } else {
                texture.layout[1]
            };
            list.stated(&read.copies[at], texture.sub, after_layout, says);
        }
        for work in &read.twins {
            if !work.into {
                let can_fuse = can_fuse_plane_pass(&read.textures[..title_tex_count], work.tex_idx, work.sub, read.direct);
                if list.twin_out(&read.copies[work.at], &work.twin, work.sub, read.direct, can_fuse) {
                    fuse_plane_pass_barrier(&mut read.textures[work.tex_idx]);
                }
            }
        }
        // Invalidate TwinsKept AFTER `twin_out` and BEFORE `twin_in`, using
        // `twins_aliased()` for pooled textures so alias-pool rewrites do not
        // leave unrelated depth textures marked valid. Check `read.released`
        // too because `Read::texture` rewrites `LAYOUT_UNDEFINED` releases to
        // a defined layout for `ID #1417` safety.
        for (idx, (texture, &(at, _))) in read.textures[..title_tex_count].iter().zip(&read.says).enumerate() {
            let is_released = read.released.get(idx).copied().unwrap_or(false);
            if texture.layout[0] == LAYOUT_UNDEFINED
                || texture.layout[1] == LAYOUT_UNDEFINED
                || is_released
                || texture.flags & BARRIER_FLAG_DISCARD != 0
            {
                let copy = &read.copies[at];
                if copy.pooled() {
                    list.twins_aliased();
                } else {
                    list.twin_written(copy);
                }
            }
        }
        let has_release = read.released.iter().any(|&r| r);
        for twin in read.twin_keeps.drain(..) {
            list.holds_twin(&twin);
        }
        read.textures.append(&mut read.twin_textures);
        if !(read.kept.is_empty() && read.textures.is_empty()) {
            #[cfg(feature = "diagnostics")]
            crate::passes::by(stats::SITE_TITLE);
            list.bump_indirect_epoch();
            if read.zeroed.is_empty() && read.copied.is_empty() {
                list.note_title_barriers_isolated(&read.kept, &read.textures, has_release);
                if has_release {
                    // Never coalesce an alias-release barrier with prior or
                    // subsequent barriers in the same `Barrier()` call.
                    list.flush_pending_barriers();
                    record(&list.list7, &read.kept, &read.textures);
                } else {
                    list.queue_barriers(&read.kept, &read.textures);
                }
            } else {
                list.flush_pending_barriers();
                if zero_textures(list, read) {
                    // `zero_textures` actually recorded ClearRenderTargetView /
                    // CopyTextureRegion onto `list`; mark GPU work ONLY on lists
                    // that emitted zero-fill commands so barrier-only lists keep
                    // folding cleanly via `HostList::fold_barriers`.
                    list.noted_barrier();
                } else {
                    list.note_title_barriers_isolated(&read.kept, &read.textures, has_release);
                }
            }
            #[cfg(feature = "diagnostics")]
            recorded(list, stats::SITE_TITLE);
        }
        for work in &read.twins {
            if work.into {
                list.twin_in(&read.copies[work.at], &work.twin, work.sub, read.direct);
            }
        }
        // (The list holds the textures from here: `HostList::stated`.)
        read.textures.clear();
        read.released.clear();
        read.copies.clear();
        read.twins.clear();
        read.twin_keeps.clear();
        read.twin_textures.clear();
        read.zeroed.clear();
        read.copied.clear();
        read.orders_indirect
    })
}

/// Fast pre-check before querying `GetDesc()` on a title texture barrier:
/// only direct lists (`!list.is_compute()`), pooled textures (`copy.pooled()`),
/// and transitions out of `LAYOUT_UNDEFINED` into a defined layout can need
/// alias-pool zero-fill. Zero runtime cost on 16+ GB GPUs (`pooled == false`)
/// and async compute lists (`direct == false`).
#[inline]
fn should_zero_pooled_candidate(direct: bool, layout: [u32; 2], pooled: bool) -> bool {
    direct && layout[0] == LAYOUT_UNDEFINED && layout[1] != LAYOUT_UNDEFINED && pooled
}

/// What becomes of a texture in the alias pool's heap
/// (`crate::poolheap::pooled`) at a title entry that takes it into use out
/// of the undefined layout ([`taken`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Taken {
    /// Given zeros, by a clear of it as a render target.
    Cleared,
    /// Given zeros, by a copy: one that shaders write and that is no render
    /// target.
    Copied,
    // Left as it is, holding what shares its memory, and counted
    // ([`note_taken`]).
    /// Discarded into a layout only draws, clears, copies or resolves
    /// write it in.
    Written,
    /// With no discard flag.
    Kept,
    /// Of several samples.
    Samples,
    /// A depth texture, a render target of a typeless format (no view of it
    /// clears it, and D3D12 takes only a copy of a whole subresource as a
    /// target's initialisation, not [`copy_zeros`]' parts), or one that
    /// neither draws nor shaders write.
    Other,
}

/// What becomes of a pooled texture of resource flags `made`, `format` and
/// `samples` at a title entry of `layout` (before and after) and `flags`;
/// `None` where the entry does not take it into use.
///
/// The title discards textures straight into a layout its shaders read,
/// or read and write, and then reads texels it has not written (the Series
/// S profile's focus view samples two 1920x1080 targets so every frame; its
/// water reads a target a compute shader wrote part of): the console's
/// discard of a compressed target leaves its metadata saying cleared, and
/// the reads give zero. The host's discard leaves the memory as it is, here
/// other members' last writes: the focus view drew them as green and yellow
/// blocks, the water as fringes. A texture of memory of its own came out
/// right only because nothing else wrote that memory. So such a texture is
/// given zeros on the host instead.
fn taken(
    layout: [u32; 2],
    flags: u32,
    made: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    format: u32,
    samples: u32,
) -> Option<Taken> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    if layout[0] != LAYOUT_UNDEFINED || layout[1] == LAYOUT_UNDEFINED {
        return None;
    }
    let unordered = matches!(
        layout[1],
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UAV | LAYOUT_COMPUTE_UAV
    );
    let target = made.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    Some(if flags & 1 == 0 {
        Taken::Kept
    } else if written_layout(layout[1]) && !unordered {
        Taken::Written
    } else if samples > 1 {
        Taken::Samples
    } else if target && !typeless(format) {
        Taken::Cleared
    } else if !target && made.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        Taken::Copied
    } else {
        Taken::Other
    })
}

/// Counts what became of pooled textures taken into use, and says the
/// counts once, some way into play: what is left as it is then names what a
/// picture still wrong with the pool shared may come from. Once the line is
/// said nothing is counted: a load, and no write to the shared counters.
fn note_taken(taken: Taken) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    /// A few hundred a frame: about half a minute.
    const SAID_AT: u64 = 1 << 17;
    static SEEN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    static ALL: AtomicU64 = AtomicU64::new(0);
    if ALL.load(Relaxed) >= SAID_AT {
        return;
    }
    SEEN[taken as usize].fetch_add(1, Relaxed);
    if ALL.fetch_add(1, Relaxed) + 1 == SAID_AT {
        let n = |taken: Taken| SEEN[taken as usize].load(Relaxed);
        tracing::info!(
            "alias pool: of the first {SAID_AT} times the title took a texture that shares memory into use, {} were given \
             zeros by a clear and {} by a copy; left holding what shares their memory: {} discarded to be drawn, cleared or \
             copied into, {} with no discard, {} of several samples, {} depth textures, typeless targets and others (said once)",
            n(Taken::Cleared),
            n(Taken::Copied),
            n(Taken::Written),
            n(Taken::Kept),
            n(Taken::Samples),
            n(Taken::Other),
        );
    }
}

/// A typeless format (`DXGI_FORMAT_*_TYPELESS`), which a render target view
/// cannot be made in.
fn typeless(format: u32) -> bool {
    matches!(
        format,
        1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97
    )
}

/// Whether a pooled texture of resource `flags`, `format` and `samples` can be
/// given its zeros by a fast RTV clear once the render target flag is added
/// (upstream #6604): unordered access and no render target or depth flag, one
/// sample, not typeless, and a format `renders` can draw to.
fn clearable_with(flags: u32, format: u32, samples: u32, renders: impl Fn(u32) -> bool) -> bool {
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    flags & UNORDERED != 0 && flags & (TARGET | DEPTH) == 0 && samples == 1 && !typeless(format) && renders(format)
}

/// [`clearable_with`] by what the host's device says it renders to.
pub(crate) fn clearable(flags: u32, format: u32, samples: u32) -> bool {
    clearable_with(flags, format, samples, renders_to)
}

/// Whether the host can render to `format` (asked once per format, kept).
fn renders_to(format: u32) -> bool {
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_DATA_FORMAT_SUPPORT, D3D12_FEATURE_FORMAT_SUPPORT, D3D12_FORMAT_SUPPORT1_RENDER_TARGET,
    };
    const YES: u8 = 1;
    const NO: u8 = 2;
    static ANSWERS: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
    let Some(answer) = ANSWERS.get(format as usize) else { return false };
    match answer.load(Relaxed) {
        YES => return true,
        NO => return false,
        _ => {}
    }
    let Some(host) = crate::host::host() else { return false };
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format as i32),
        ..Default::default()
    };
    // SAFETY: a plain query of the device with a structure of the size given.
    let asked = unsafe {
        host.device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    let renders = asked.is_ok() && support.Support1.0 & D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 != 0;
    answer.store(if renders { YES } else { NO }, Relaxed);
    renders
}

/// The batches [`zero_textures`] records: the call's entries with each
/// picked entry (one per resource and subresource range) sent to
/// RENDER_TARGET in place, the clears' entries, and the transitions back.
///
/// A picked entry's own later entries in the same call naming the same
/// resource and range are dropped from the first batch: the resource is
/// in RENDER_TARGET then, not in the layout the picked entry named, so
/// recording them there would transition it out of RENDER_TARGET before
/// the clear (and from a layout it is not in). They collapse into the
/// picked entry: cleared once in RENDER_TARGET, then restored straight
/// to the last such entry's layout — the layout the title's chain ends
/// in.
///
/// An entry of the same resource, earlier or later, whose range overlaps
/// the picked entry's without being equal to it leaves the batch as the
/// title stated, with no clear ([`ranges_overlap`]): recording it against
/// the resource the clear has put in RENDER_TARGET would name a state it
/// is no longer in, and its own after layout could move the overlapping
/// part out of RENDER_TARGET before the clear. The check is symmetric, so
/// when both overlapping entries are picked neither is injected and the
/// whole conflicting set stands as the title stated it.
fn zeroed_batch(textures: &[Texture], released: &[bool], zeroed: &[usize], scratch: &mut BatchScratch) {
    scratch.split(textures.len(), zeroed.len());
    for &i in zeroed {
        let t = textures[i];
        if scratch.cleared.iter().any(|&c| textures[c].resource == t.resource && textures[c].sub == t.sub) {
            continue;
        }
        // Where the chain ends is where the restore lands.
        let Some(last) = chain_end(textures, released, i) else { continue };
        scratch.cleared.push(i);
        let fin = textures[last];
        let (fin_access, fin_sync) = sanitize_sync_none(fin.layout[1], fin.access[1], fin.sync[1]);
        scratch.then.push(Texture {
            sync: [SYNC_RENDER_TARGET, fin_sync],
            access: [ACCESS_RENDER_TARGET, fin_access],
            layout: [LAYOUT_RENDER_TARGET, fin.layout[1]],
            resource: t.resource,
            sub: t.sub,
            flags: 0,
        });
        for j in i + 1..=last {
            if textures[j].resource == t.resource && textures[j].sub == t.sub {
                scratch.dropped[j] = true;
            }
        }
    }
    for (idx, t) in textures.iter().enumerate() {
        if scratch.dropped[idx] {
            continue;
        }
        let mut e = *t;
        if scratch.cleared.contains(&idx) {
            wait_for_the_memory(&mut e);
            e.layout[1] = LAYOUT_RENDER_TARGET;
            e.access[1] = ACCESS_RENDER_TARGET;
            e.sync[1] = SYNC_RENDER_TARGET;
        }
        scratch.first.push(e);
    }
}

/// [`zeroed_batch`]'s working storage, kept per thread across calls
/// ([`BatchScratch`]): each call clears what the last left and reuses the
/// capacity, so no call allocates.
struct BatchScratch {
    cleared: Vec<usize>,
    dropped: Vec<bool>,
    then: Vec<Texture>,
    first: Vec<Texture>,
}

impl BatchScratch {
    fn new() -> Self {
        BatchScratch { cleared: Vec::new(), dropped: Vec::new(), then: Vec::new(), first: Vec::new() }
    }

    /// Clears the buffers and sizes them for this call: `dropped` one flag
    /// per entry, `then` room for the `zeroed` picks, `cleared` and `first`
    /// empty. [`zeroed_batch`] fills them through `scratch`.
    fn split(&mut self, textures: usize, zeroed: usize) {
        self.cleared.clear();
        self.dropped.clear();
        self.dropped.resize(textures, false);
        self.then.clear();
        self.then.reserve(zeroed);
        self.first.clear();
        self.first.reserve(textures);
    }
}

/// The last of the call's entries of picked entry `i`'s resource and range:
/// its layout is the one the title's chain ends in, so the one zeros given
/// at `i` must leave the texture in. `None` where the texture is given none
/// and the entries stand as the title stated them: another entry's range
/// overlaps the picked one without being equal to it ([`zeroed_batch`]), or
/// the chain ends in the undefined layout. There the call has let the
/// texture go, and may have taken another that shares its memory into use:
/// zeros written behind the call would land in that one.
fn chain_end(textures: &[Texture], released: &[bool], i: usize) -> Option<usize> {
    let t = textures[i];
    let of = |e: &Texture| e.resource == t.resource;
    if textures.iter().any(|e| of(e) && e.sub != t.sub && ranges_overlap(t.sub, e.sub)) {
        return None;
    }
    let last = textures.iter().rposition(|e| of(e) && e.sub == t.sub)?;
    let ended_released = released.get(last).copied().unwrap_or(false) || textures[last].layout[1] == LAYOUT_UNDEFINED;
    (!ended_released).then_some(last)
}

/// Minimal GPU sync stages that can have written an alias-pool texture
/// (render targets, depth/stencil targets, pixel/compute/raytracing/vertex
/// shader UAVs, copies, resolves, and UAV clears). Replaces blanket `SYNC_ALL`
/// while strictly ordering alias zero-fills behind `DispatchRays` and geometry
/// UAV writes on 8–12 GB NVIDIA/AMD/APU GPUs.
const SYNC_ALIAS_WRITERS: u32 = SYNC_RENDER_TARGET
    | SYNC_DEPTH_STENCIL
    | SYNC_PIXEL_SHADING
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_VERTEX_SHADING
    | SYNC_COPY
    | SYNC_RESOLVE
    | SYNC_CLEAR_UAV;

/// The barriers around the copies of zeros into the entries `copied`,
/// recorded behind the title's own batch: out of the layout that batch
/// leaves each texture in ([`chain_end`]) to where a copy writes it, and
/// back, one pair per resource and range, plus the accepted source indices in
/// `textures` whose initial discard needs [`wait_for_the_memory`].
fn copied_batch_with_indices(
    textures: &[Texture],
    released: &[bool],
    copied: &[usize],
) -> (Vec<Texture>, Vec<Texture>, Vec<usize>) {
    let (mut there, mut back, mut accepted) = (Vec::<Texture>::new(), Vec::new(), Vec::new());
    for &i in copied {
        let Some(last) = chain_end(textures, released, i) else { continue };
        let t = textures[last];
        if there.iter().any(|e| e.resource == t.resource && e.sub == t.sub) {
            continue;
        }
        accepted.push(i);
        let (back_access, back_sync) = sanitize_sync_none(t.layout[1], t.access[1], t.sync[1]);
        // D3D12 requires a non-`NO_ACCESS` `AccessBefore` whenever `LayoutBefore`
        // is defined and `SyncBefore != SYNC_NONE`; pair `back_access` (sanitized
        // to the layout's valid access) with `SYNC_ALIAS_WRITERS` to order behind
        // any prior alias writer without violating Enhanced Barrier validation.
        let pre_access = if back_access == ACCESS_NO_ACCESS {
            sanitize_sync_none(t.layout[1], ACCESS_NO_ACCESS, SYNC_NONE).0
        } else {
            back_access
        };
        let pre_sync = if back_sync == SYNC_ALL {
            SYNC_ALL
        } else {
            back_sync | SYNC_ALIAS_WRITERS
        };
        there.push(Texture {
            sync: [pre_sync, SYNC_COPY],
            access: [pre_access, ACCESS_COPY_DEST],
            layout: [t.layout[1], LAYOUT_COPY_DEST],
            flags: 0,
            ..t
        });
        back.push(Texture {
            sync: [SYNC_COPY, back_sync],
            access: [ACCESS_COPY_DEST, back_access],
            layout: [LAYOUT_COPY_DEST, t.layout[1]],
            flags: 0,
            ..t
        });
    }
    (there, back, accepted)
}

#[cfg(test)]
fn copied_batch(textures: &[Texture], copied: &[usize]) -> (Vec<Texture>, Vec<Texture>) {
    let (there, back, _) = copied_batch_with_indices(textures, &[], copied);
    (there, back)
}

/// A picked alias-pool entry that waits for nothing (the title waits for the
/// memory's last use elsewhere, or not at all) waits for [`SYNC_ALIAS_WRITERS`]
/// ahead of its zero-fill without globally flushing RTAS/vertex/indirect stages.
fn wait_for_the_memory(entry: &mut Texture) {
    if entry.sync[0] == SYNC_NONE {
        entry.sync[0] = SYNC_ALIAS_WRITERS;
    }
}

/// Whether two entries' subresource ranges of one resource can name a
/// subresource in common: the whole range meets every range; the single
/// form names one index and ignores the rest of its array
/// ([`subresource_in_range`]), so two singles meet when their indices are
/// equal; a single index cannot be placed against a range of mips and
/// slices without the texture's mip count, so it is always taken to meet
/// it; two ranges meet where their mip spans and slice spans cross.
/// Planes are not told apart (a clear takes plane 0 of each mip and slice
/// it names), so ranges differing only in planes are taken to meet.
fn ranges_overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    if a == b {
        return true;
    }
    if a[0] == ALL_SUBRESOURCES || b[0] == ALL_SUBRESOURCES {
        return true;
    }
    let a_single = a[1] == 0;
    let b_single = b[1] == 0;
    if a_single && b_single {
        return a[0] == b[0];
    }
    if a_single || b_single {
        return true;
    }
    a[0] < b[0].saturating_add(b[1])
        && b[0] < a[0].saturating_add(a[1])
        && a[2] < b[2].saturating_add(b[3].max(1))
        && b[2] < a[2].saturating_add(a[3].max(1))
}

/// Records the call's barriers with the entries to clear ([`taken`]) sent to
/// RENDER_TARGET, clears what those name to zero, and takes them on to the
/// layout the title named (see [`zeroed_batch`] for a resource the call
/// names again after a picked entry); and behind them copies zeros into the
/// textures that cannot be cleared so ([`copied_batch`]). The clears' view slots are reserved
/// before any barrier is recorded: when they cannot be, the title's own
/// batch is recorded with nothing cleared and nothing restored, never a
/// transition through RENDER_TARGET as though the clear had happened
/// ([`zero_plan`]).
/// Returns `true` if at least one `ClearRenderTargetView` or `CopyTextureRegion`
/// command was actually recorded onto `list`; `false` when only the title's own
/// barriers were emitted (allowing `HostList::fold_barriers` to remain active).
fn zero_textures(list: &HostList, read: &mut Read) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    // One-time notices. Each flag is read before it is taken, so once set the
    // steady path only reads the flag — no shared cache-line write per call —
    // and the first event takes it, so each line is said exactly once.
    static SAID: AtomicBool = AtomicBool::new(false);
    static SKIPPED: AtomicBool = AtomicBool::new(false);
    // Plan copy-zero entries first so we only promote `sync[0]` on entries that
    // are actually accepted for copy-zeroing (never mutating rejected entries).
    let zeros_buf = if read.copied.is_empty() { None } else { zero_texels() };
    let (there, back, accepted_copied) = if zeros_buf.is_some() {
        copied_batch_with_indices(&read.textures, &read.released, &read.copied)
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };
    for &i in &accepted_copied {
        wait_for_the_memory(&mut read.textures[i]);
    }
    // The most one clear of the picked entries takes, from each one's
    // texture: one reservation of this thread's view heap covers every
    // clear of the call ([`reserve_views`], [`clear_range`]).
    let needed = cleared_slots(&read.textures, &read.zeroed);
    // The batches live in this thread's scratch across calls: no call
    // allocates for its clears, the largest a call has needed is kept
    // ([`BatchScratch`]). A call that copies zeros makes those two batches
    // anew ([`copied_batch_with_indices`]).
    SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        let scratch = scratch.get_or_insert_with(BatchScratch::new);
        let planned = zero_plan(&read.textures, &read.released, &read.zeroed, needed, reserve_views, scratch);
        // Said once, and the flag is only read on the steady path: once it
        // is set, no write touches the shared cache line per call.
        if planned.is_none() && !SKIPPED.load(Relaxed) {
            SKIPPED.store(true, Relaxed);
            tracing::warn!("alias pool: render target clears skipped, the view heap could not be grown (said once)");
        }
        // A failed plan leaves the title's own batch standing (nothing
        // cleared, nothing restored): `read.textures` is recorded as it is,
        // no clone. A planned one records the scratch's rewritten entries.
        let first: &[Texture] = if planned.is_some() { &scratch.first } else { &read.textures };
        record(&list.list7, &read.kept, first);
        let mut did_work = false;
        for &i in &scratch.cleared {
            let t = &read.textures[i];
            // SAFETY: the texture is borrowed from `read.copies`, live for the call.
            let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
            clear_range(&list.list7, texture, t.sub);
            did_work = true;
        }
        // (Behind the title's batch and the clears, whose textures are others.)
        if let Some(zeros) = zeros_buf
            && !there.is_empty()
        {
            record(&list.list7, &[], &there);
            for t in &there {
                // SAFETY: as above.
                let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
                copy_zeros(&list.list7, texture, t.sub, zeros);
                did_work = true;
            }
            scratch.then.extend(back);
        }
        if !scratch.then.is_empty() {
            record(&list.list7, &[], &scratch.then);
        }
        // Said once, and only when a clear was really recorded: a plan
        // with nothing picked (every candidate rejected) clears nothing.
        // The flag is only read on the steady path: once set, no write
        // touches the shared cache line per call.
        if !scratch.cleared.is_empty() && !SAID.load(Relaxed) {
            SAID.store(true, Relaxed);
            tracing::info!(
                "alias pool: a render target the title takes into use for its shaders with discard is cleared to zero, as the \
                 console's discard leaves it (said once)"
            );
        }
        did_work
    })
}

// This thread's scratch for [`zeroed_batch`], kept across calls and grown
// to the largest a call has needed: the batches are cleared and reused, so
// a call on the recording thread's barrier path allocates nothing.
thread_local! {
    static SCRATCH: std::cell::RefCell<Option<BatchScratch>> = const { std::cell::RefCell::new(None) };
}

/// The bytes of [`zero_texels`].
const ZERO_TEXELS: u64 = 8 << 20;

/// [`ZERO_TEXELS`] bytes of zeros in the card's memory, the source of
/// [`copy_zeros`]: a committed buffer as the system made it, which nothing
/// writes. Made at the first call, for the run.
fn zero_texels() -> Option<&'static ID3D12Resource> {
    static ZEROS: std::sync::OnceLock<Option<ID3D12Resource>> = std::sync::OnceLock::new();
    ZEROS
        .get_or_init(|| {
            let zeros = crate::host::host()?.uav_buffer(crate::hostmem::Pool::Copies, ZERO_TEXELS)?;
            crate::host::name(&zeros, || "zeros for the alias pool's textures".to_owned());
            Some(zeros)
        })
        .as_ref()
}

/// The boxes `[y, z, height, depth]` in which a subresource of `height`
/// rows of `pitch` bytes and `depth` slices is filled from a buffer of
/// [`ZERO_TEXELS`] bytes: whole slices, as many as it holds, or rows of one
/// slice. (A 3840x2160 texture of 8 bytes a texel is 63 MB: a buffer as
/// large would take memory from the card the pool is shared to save.)
fn zero_boxes(height: u32, depth: u32, pitch: u32) -> impl Iterator<Item = [u32; 4]> {
    let pitch = pitch.max(1);
    let slice = u64::from(height) * u64::from(pitch);
    let (rows, slices) = if slice <= ZERO_TEXELS {
        (height.max(1), (ZERO_TEXELS / slice.max(1)).max(1))
    } else {
        (((ZERO_TEXELS / u64::from(pitch)) as u32).max(1), 1)
    };
    (0..depth)
        .step_by(slices as usize)
        .flat_map(move |z| {
            (0..height)
                .step_by(rows as usize)
                .map(move |y| [y, z, rows.min(height - y), depth.min(z + slices as u32) - z])
        })
}

/// Computes block-aligned texel copy boxes `[dst_y, dst_z, footprint_height, depth]`
/// from `GetCopyableFootprints`'s `(footprint_height, num_rows, depth, row_pitch)`.
///
/// For uncompressed formats `num_rows == footprint_height` (`block_h == 1`).
/// For 4x4 block-compressed (BC1–BC7) formats `num_rows == footprint_height / 4`
/// (`block_h == 4`), so partitioning in row space and scaling by `block_h`
/// guarantees `dst_y` and `Footprint.Height` stay exact block multiples and
/// total source bytes `rows * depth * row_pitch` never exceed [`ZERO_TEXELS`].
fn copy_zero_boxes(
    footprint_height: u32,
    num_rows: u32,
    depth: u32,
    pitch: u32,
) -> Vec<[u32; 4]> {
    if num_rows == 0
        || footprint_height == 0
        || depth == 0
        || pitch == 0
        || u64::from(pitch) > ZERO_TEXELS
        || footprint_height < num_rows
        || !footprint_height.is_multiple_of(num_rows)
    {
        return Vec::new();
    }
    let block_h = footprint_height / num_rows;
    zero_boxes(num_rows, depth, pitch)
        .map(|[row_y, z, rows, slices]| [row_y * block_h, z, rows * block_h, slices])
        .collect()
}

/// Copies zeros from `zeros` ([`zero_texels`]) into subresource range `sub`
/// (a [`Texture::sub`]) of colour texture `texture`, in COPY_DEST.
fn copy_zeros(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6], zeros: &ID3D12Resource) {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return };
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
    let (mip_range, slice_range) = clear_ranges(mips, slices, sub);
    for index in slice_range.flat_map(|slice| mip_range.clone().map(move |mip| mip + slice * mips)) {
        let mut whole = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut num_rows = 0u32;
        // SAFETY: a plain query of the device for one subresource.
        unsafe {
            host.device.GetCopyableFootprints(
                &desc,
                index,
                1,
                0,
                Some(&mut whole),
                Some(&mut num_rows),
                None,
                None,
            );
        }
        let boxes = copy_zero_boxes(
            whole.Footprint.Height,
            num_rows,
            whole.Footprint.Depth,
            whole.Footprint.RowPitch,
        );
        if boxes.is_empty() {
            continue;
        }
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: index },
        };
        for [y, z, height, depth] in boxes {
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(zeros) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Height: height, Depth: depth, ..whole.Footprint },
                    },
                },
            };
            // SAFETY: an open list, a live texture the list holds
            // (`HostList::stated`) and a buffer that is never let go.
            unsafe { list.CopyTextureRegion(&to, 0, y, z, &from, None) };
        }
    }
}

/// The batches [`zero_textures`] records: [`zeroed_batch`] of the call's
/// entries when the clears' `needed` view slots can be reserved, or `None`
/// when they cannot — then the title's own batch is recorded with nothing
/// cleared and nothing restored, never a transition through RENDER_TARGET
/// as though the clear had happened. Nothing to reserve (`needed` zero):
/// the injection stands without a reservation. The batches live in
/// `scratch`, reused across calls.
fn zero_plan(
    textures: &[Texture],
    released: &[bool],
    zeroed: &[usize],
    needed: usize,
    reserve: impl FnOnce(usize) -> Result<(), ()>,
    scratch: &mut BatchScratch,
) -> Option<()> {
    if needed > 0 && reserve(needed).is_err() {
        // The caller records the title's own batch; the scratch's buffers
        // must not carry the last call's clears or restores into it.
        scratch.cleared.clear();
        scratch.then.clear();
        scratch.first.clear();
        return None;
    }
    zeroed_batch(textures, released, zeroed, scratch);
    Some(())
}

/// The render target view slots the most one of the clears of `zeroed`
/// takes: each picked entry's range cut to its texture's mips and slices,
/// as [`clear_range`] clears it. Entries the batch leaves (deduped, or
/// left as the title stated) are counted as well: the reservation is the
/// most a clear of the call could take.
fn cleared_slots(textures: &[Texture], zeroed: &[usize]) -> usize {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut needed = 0usize;
    for &i in zeroed {
        // SAFETY: the texture is borrowed from `read.copies`, live for the call.
        let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&textures[i].resource) }) else { continue };
        // SAFETY: a plain query on a live resource.
        let desc = unsafe { texture.GetDesc() };
        let mips = u32::from(desc.MipLevels).max(1);
        let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
            1
        } else {
            u32::from(desc.DepthOrArraySize).max(1)
        };
        let (mip_range, slice_range) = clear_ranges(mips, slices, textures[i].sub);
        needed = needed.max(mip_range.len() * slice_range.len());
    }
    needed
}

/// Grows this thread's render target view heap to `capacity` slots, as the
/// clears of a call take them ([`RTV_VIEWS`], [`clear_range`]). Fails when
/// the host has no device or the heap cannot be made.
fn reserve_views(capacity: usize) -> Result<(), ()> {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return Err(()) };
    RTV_VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        if views.as_ref().is_none_or(|(_, held)| *held < capacity as u32) {
            // SAFETY: a plain creation on our device.
            let made = unsafe {
                host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: capacity.max(16) as u32,
                    ..Default::default()
                })
            };
            let Ok(made) = made else { return Err(()) };
            *views = Some((made, capacity.max(16) as u32));
        }
        Ok(())
    })
}

// This thread's render target view heap for the clears of a call
// ([`clear_range`]), grown to the most a call has needed
// ([`reserve_views`]). (A clear's view is read when the clear is
// recorded, as for every non-shader-visible view, so the slots are free
// again once the call returns.)
thread_local! {
    static RTV_VIEWS: std::cell::RefCell<Option<(ID3D12DescriptorHeap, u32)>> = const { std::cell::RefCell::new(None) };
}

/// The kind of render target view a clear's view of a texture takes:
/// every texture dimension the allocator places a render target in (its
/// `d3d12ma` resource classes) has one, so no pooled target's clear is
/// silently skipped. `array`: more than one array slice.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RtvKind {
    Texture1D,
    Texture1DArray,
    Texture2D,
    Texture2DArray,
    Texture3D,
}

/// The [`RtvKind`] of a texture of `dimension`, which has more than one
/// array slice: none for a buffer, which is no render target.
fn rtv_kind(dimension: D3D12_RESOURCE_DIMENSION, array: bool) -> Option<RtvKind> {
    use windows::Win32::Graphics::Direct3D12::*;
    match dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => Some(if array { RtvKind::Texture1DArray } else { RtvKind::Texture1D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => Some(if array { RtvKind::Texture2DArray } else { RtvKind::Texture2D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => Some(RtvKind::Texture3D),
        _ => None,
    }
}

/// Clears subresource range `sub` (a [`Texture::sub`]) of render target
/// `texture`, in RENDER_TARGET, to zero.
fn clear_range(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6]) {
    use windows::Win32::Graphics::Direct3D12::*;
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
    let (mip_range, slice_range) = clear_ranges(mips, slices, sub);
    let count = mip_range.len() as u32 * slice_range.len() as u32;
    if count == 0 {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    RTV_VIEWS.with(|views| {
        let held = views.borrow();
        let Some((heap, _)) = held.as_ref() else { return };
        // SAFETY: plain queries of a live heap and device.
        let (start, step) = unsafe {
            (heap.GetCPUDescriptorHandleForHeapStart(), host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV))
        };
        let mut slot = 0usize;
        for mip in mip_range {
            for slice in slice_range.clone() {
                let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + slot * step as usize };
                slot += 1;
                let mut view = D3D12_RENDER_TARGET_VIEW_DESC { Format: desc.Format, ..Default::default() };
                match rtv_kind(desc.Dimension, desc.DepthOrArraySize > 1) {
                    Some(RtvKind::Texture3D) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
                        view.Anonymous.Texture3D = D3D12_TEX3D_RTV { MipSlice: mip, FirstWSlice: 0, WSize: u32::MAX };
                    }
                    Some(RtvKind::Texture2DArray) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
                        view.Anonymous.Texture2DArray =
                            D3D12_TEX2D_ARRAY_RTV { MipSlice: mip, FirstArraySlice: slice, ArraySize: 1, PlaneSlice: 0 };
                    }
                    Some(RtvKind::Texture2D) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
                        view.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: mip, PlaneSlice: 0 };
                    }
                    Some(RtvKind::Texture1DArray) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1DARRAY;
                        view.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_RTV { MipSlice: mip, FirstArraySlice: slice, ArraySize: 1 };
                    }
                    Some(RtvKind::Texture1D) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1D;
                        view.Anonymous.Texture1D = D3D12_TEX1D_RTV { MipSlice: mip };
                    }
                    None => return,
                }
                // SAFETY: a slot of our heap no other clear of this call
                // uses, a live resource and a view of a subresource it has.
                unsafe {
                    host.device.CreateRenderTargetView(texture, Some(&view), handle);
                    list.ClearRenderTargetView(handle, &[0.0; 4], None);
                }
            }
        }
    });
}

/// The mips and slices [`clear_range`] clears for a barrier's subresource
/// range `sub` of a texture of `mips` levels and `slices` slices: all, one
/// subresource by index (`sub[1] == 0`), or a range of each, cut to the
/// texture's.
fn clear_ranges(mips: u32, slices: u32, sub: [u32; 6]) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    if sub[0] == ALL_SUBRESOURCES {
        (0..mips, 0..slices)
    } else if sub[1] == 0 {
        let (mip, slice) = (sub[0] % mips, (sub[0] / mips) % slices);
        (mip..mip + 1, slice..slice + 1)
    } else {
        // (A count may be `u32::MAX`, all that remain: as `twin_copy_indices`.)
        (sub[0]..sub[0].saturating_add(sub[1]).min(mips), sub[2]..sub[2].saturating_add(sub[3].max(1)).min(slices))
    }
}

/// A legacy transition of the title's (`ResourceBarrier`) of title texture
/// `resource` from state `before` to `after`, of one subresource or all
/// (`u32::MAX`): the texture barrier between the layouts the specification
/// gives the two states, with every access either holds, recorded as a
/// title entry is ([`title_groups`]). A title texture is driven by
/// enhanced barriers alone.
pub(crate) fn title_transition(list: &HostList, resource: usize, subresource: u32, before: u32, after: u32) {
    title_transitions(list, &[(resource, subresource, before, after)]);
}

/// Batched legacy transitions of title textures from one `ResourceBarrier` call,
/// emitted as a single enhanced `Barrier` call via [`title_groups`] with a
/// 16-entry stack buffer fast path.
pub(crate) fn title_transitions(list: &HostList, entries: &[(usize, u32, u32, u32)]) {
    if entries.is_empty() {
        return;
    }
    let make = |&(resource, subresource, before, after): &(usize, u32, u32, u32)| {
        let (sync_b, acc_b) = state_sync_access(before);
        let (sync_a, acc_a) = state_sync_access(after);
        TextureRecord {
            sync: [sync_b, sync_a],
            access: [acc_b, acc_a],
            layout: [state_layout(before), state_layout(after)],
            resource,
            sub: [subresource, 0, 0, 0, 0, 0],
            flags: 0,
            _pad: 0,
        }
    };
    const STACK: usize = 16;
    if entries.len() <= STACK {
        let mut records = [TextureRecord {
            sync: [0; 2],
            access: [0; 2],
            layout: [0; 2],
            resource: 0,
            sub: [0; 6],
            flags: 0,
            _pad: 0,
        }; STACK];
        for (dst, entry) in records.iter_mut().zip(entries) {
            *dst = make(entry);
        }
        let group = Group {
            kind: GROUP_TEXTURE,
            count: entries.len() as u32,
            records: records.as_ptr().cast(),
        };
        title_groups(list, 1, std::ptr::from_ref(&group).cast());
    } else {
        let mut records = Vec::with_capacity(entries.len().min(MOST_RECORDS as usize));
        for chunk in entries.chunks(MOST_RECORDS as usize) {
            records.clear();
            records.extend(chunk.iter().map(make));
            let group = Group {
                kind: GROUP_TEXTURE,
                count: records.len() as u32,
                records: records.as_ptr().cast(),
            };
            title_groups(list, 1, std::ptr::from_ref(&group).cast());
        }
    }
}

/// The title's wait for earlier work (pipeline sync 0x420) on `list`: a
/// global barrier ALL / COMMON to ALL / COMMON.
pub(crate) fn sync_wait(list: &HostList) {
    list.note_title_barriers(&[FULL], &[]);
    #[cfg(feature = "diagnostics")]
    crate::passes::by(stats::SITE_SYNC);
    list.bump_indirect_epoch();
    list.queue_barriers(&[FULL], &[]);
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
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
/// source 0x2000; as the host has the title's layout ([`side`]). A layout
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
        // By default (`LARP_KEEP_SRV_LAYOUT=0`), SHADER_RESOURCE widens to
        // GENERIC_READ + COPY_SOURCE; under `LARP_KEEP_SRV_LAYOUT=1` it keeps
        // DCC/HTILE intact and brackets layer copies explicitly via `bracket` / `bracket_in_list`.
        6 => if keep_srv_layout() { SHADER } else { SHADER | 0x800 },
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        // The back buffer handed to the display: the common layout on the
        // host ([`side`]).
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
        27 => SHADER,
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
        if wanted == 0 { matches!(layout, 0 | 18) } else { layout_holds(layout) & wanted == wanted }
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
    pub(crate) const RAR_DROPPED: usize = 34;
    pub(crate) const WAR_NARROWED: usize = 35;
    const COUNTERS: usize = 36;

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
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| {
                let size = crate::resource::buffer_bytes(object as crate::object::This)
                    .map_or_else(|| "not a title buffer now".to_owned(), |(_, size)| format!("{size:#x} bytes"));
                format!("{:.1} name the most-named object {object:#x} ({size})", n as f64 / frames)
            },
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes; \
             {:.1} RAR elided, {:.1} WAR narrowed to execution-only), \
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
            c[RAR_DROPPED],
            c[WAR_NARROWED],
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
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} for the title's groups, {:.1} before, {:.1} between and \
             {:.1} after copies on the card, {:.1} before the dump's copies, {:.1} for pipeline syncs, {:.1} after a \
             clamp; {:.1} of these between \
             two draws of one target set in a host list (an upper bound on the render passes they end); pipeline \
             syncs seen: {:.1} 0x420, {:.1} 0x418",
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

    #[test]
    fn sync_none_is_kept_only_with_no_access() {
        let cases = [
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, false),
            (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, true),
            (LAYOUT_COPY_DEST, ACCESS_COPY_DEST, false),
            (LAYOUT_RENDER_TARGET, ACCESS_COMMON, false),
        ];
        for (layout, access, depth_unordered) in cases {
            let (_, actual_access, sync) = side(layout, access, SYNC_NONE, depth_unordered);
            assert_ne!(actual_access, ACCESS_NO_ACCESS);
            assert_eq!(sync, SYNC_ALL);
        }

        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE, false, false),
            (LAYOUT_GENERIC_READ, ACCESS_NO_ACCESS, SYNC_NONE),
        );
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE, false, true),
            (LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE),
        );
        assert_eq!(
            side(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE, false),
            (LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE),
        );
    }

    #[test]
    fn shader_resource_layout_defaults_off_and_preserves_when_opted_in() {
        // LARP_KEEP_SRV_LAYOUT defaults OFF; 1/on/true/yes opt in.
        assert!(!keep_srv_layout_setting(None));
        assert!(!keep_srv_layout_setting(Some("")));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!keep_srv_layout_setting(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "TRUE", "yes", "YES"] {
            assert!(keep_srv_layout_setting(Some(on)), "{on:?}");
        }

        // Direct-queue-only layout classification for COMPUTE patch bridging.
        for direct in [LAYOUT_RENDER_TARGET, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_DEPTH_STENCIL_READ, 9, 10, 11, 18, 21, 23] {
            assert!(layout_needs_direct_queue(direct), "layout {direct} needs DIRECT queue");
        }
        for compute_ok in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, LAYOUT_COPY_DEST, 24, 27, 29] {
            assert!(!layout_needs_direct_queue(compute_ok), "layout {compute_ok} is COMPUTE-legal");
        }

        // Opt-out (keep_srv=false) widens SHADER_RESOURCE to GENERIC_READ + COPY_SOURCE.
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING, false, false),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_PIXEL_SHADING | SYNC_COPY),
        );
        // Default (keep_srv=true) preserves SHADER_RESOURCE for DCC/HTILE & color compression.
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING, false, true),
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING),
        );
        assert_eq!(
            side_with(LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, false, true),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING),
        );
        assert_eq!(
            side_with(LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, false, true),
            (LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING),
        );

        // `bracket(...)` transitions SHADER_RESOURCE -> COPY_SOURCE -> SHADER_RESOURCE when copying.
        assert!(!holds(LAYOUT_SHADER_RESOURCE, ACCESS_COPY_SOURCE));
        assert!(!holds(LAYOUT_DEPTH_STENCIL_READ, ACCESS_COPY_SOURCE));
        assert!(holds(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE));
        let ptr = 0x3000usize as *mut core::ffi::c_void;
        let [to_copy, back_from_copy] = around_raw(ptr, WHOLE, LAYOUT_SHADER_RESOURCE, ACCESS_COPY_SOURCE);
        assert_eq!(to_copy.layout, [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE]);
        assert_eq!(to_copy.access, [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE]);
        assert_eq!(to_copy.sync, [SYNC_ALL, SYNC_COPY]);
        assert_eq!(back_from_copy.layout, [LAYOUT_COPY_SOURCE, LAYOUT_SHADER_RESOURCE]);
        assert_eq!(back_from_copy.access, [ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE]);
        assert_eq!(back_from_copy.sync, [SYNC_COPY, SYNC_ALL]);

        let [dsr_to, dsr_back] = around_raw(ptr, WHOLE, LAYOUT_DEPTH_STENCIL_READ, ACCESS_COPY_SOURCE);
        assert_eq!(dsr_to.layout, [LAYOUT_DEPTH_STENCIL_READ, LAYOUT_COPY_SOURCE]);
        assert_eq!(dsr_to.access, [ACCESS_DEPTH_STENCIL_READ, ACCESS_COPY_SOURCE]);
        assert_eq!(dsr_back.layout, [LAYOUT_COPY_SOURCE, LAYOUT_DEPTH_STENCIL_READ]);
        assert_eq!(dsr_back.access, [ACCESS_COPY_SOURCE, ACCESS_DEPTH_STENCIL_READ]);

        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(layout_holds(21), 0x40 | 0x80);
            if keep_srv_layout() {
                assert_eq!(layout_holds(6), 0x40 | 0x80);
            } else {
                assert_eq!(layout_holds(6), 0x40 | 0x80 | 0x800);
            }
        }
    }

    #[test]
    fn buffer_rar_elision_defaults_on_and_preserves_cross_domain_and_war_hazards() {
        // Env switch defaults ON; 0/off/false/no disable.
        assert!(barrier_rar_war_setting(None));
        assert!(barrier_rar_war_setting(Some("")));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!barrier_rar_war_setting(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "TRUE", "yes", "YES"] {
            assert!(barrier_rar_war_setting(Some(on)), "{on:?}");
        }

        // 1. Same-domain, covered-sync Read->Read (RAR) buffer barriers drop (including
        //    compound scopes covered via `sync_covers`, e.g. ALL_SHADING -> COMPUTE_SHADING).
        for rar in [
            Global {
                sync: [SYNC_PIXEL_SHADING, SYNC_PIXEL_SHADING],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            },
            Global {
                sync: [SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            },
            Global {
                sync: [SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            },
            Global {
                sync: [SYNC_NON_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            },
            Global {
                sync: [SYNC_ALL, SYNC_PIXEL_SHADING],
                access: [ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            },
        ] {
            assert_eq!(optimize_buffer_global(rar, true), None, "same-domain RAR must drop: {rar:?}");
            assert_eq!(optimize_buffer_global(rar, false), Some(rar), "disabled must keep: {rar:?}");
        }

        // 2. Cross-cache-domain RAR and cross-stage RAR are NEVER elided!
        const ACCESS_INDEX_BUFFER: u32 = 0x4;
        for cross_domain_rar in [
            Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_INDIRECT_ARGUMENT],
            },
            Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_CONSTANT_BUFFER],
            },
            Global {
                sync: [SYNC_VERTEX_SHADING, SYNC_INDEX_INPUT],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_INDEX_BUFFER],
            },
            Global {
                sync: [SYNC_ALL_SHADING, SYNC_COPY],
                access: [ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE],
            },
            Global {
                sync: [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            },
        ] {
            assert_eq!(
                optimize_buffer_global(cross_domain_rar, true),
                Some(cross_domain_rar),
                "cross-domain/cross-stage RAR must NEVER elide: {cross_domain_rar:?}"
            );
        }

        // 3. WAR is NEVER rewritten to [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS], and
        //    `global_takes()` + `merge_access()` reject ANY `ACCESS_NO_ACCESS`.
        for war in [
            Global {
                sync: [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
            },
            Global {
                sync: [SYNC_EXECUTE_INDIRECT, SYNC_COMPUTE_SHADING],
                access: [ACCESS_INDIRECT_ARGUMENT, ACCESS_UNORDERED_ACCESS],
            },
        ] {
            assert_eq!(optimize_buffer_global(war, true), Some(war), "WAR must never become NO_ACCESS: {war:?}");
        }

        for no_access_pair in [
            [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS],
            [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
            [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
            [ACCESS_NO_ACCESS, ACCESS_COMMON],
            [ACCESS_COMMON, ACCESS_NO_ACCESS],
        ] {
            assert!(
                !Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], access: no_access_pair }.global_takes(),
                "NO_ACCESS must fail global_takes(): {no_access_pair:?}"
            );
        }
        assert_eq!(merge_access(ACCESS_NO_ACCESS, ACCESS_NO_ACCESS), None);
        assert_eq!(merge_access(ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE), None);
        assert_eq!(merge_access(ACCESS_COMMON, ACCESS_NO_ACCESS), None);

        // 4. RAW, WAW, ACCESS_COMMON, SYNC_SPLIT, and orders_indirect() are NEVER elided.
        let must_keep = [
            // RAW (write before, read after)
            Global { sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] },
            Global { sync: [SYNC_COPY, SYNC_COMPUTE_SHADING], access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE] },
            Global { sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT] },
            // WAW (every write bit in BUFFER_WRITE_ACCESS)
            Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS] },
            Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_DEST, ACCESS_COPY_DEST] },
            Global { sync: [SYNC_RENDER_TARGET, SYNC_COMPUTE_SHADING], access: [ACCESS_RENDER_TARGET, ACCESS_UNORDERED_ACCESS] },
            Global { sync: [SYNC_DEPTH_STENCIL, SYNC_COMPUTE_SHADING], access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_UNORDERED_ACCESS] },
            Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_STREAM_OUTPUT, ACCESS_UNORDERED_ACCESS] },
            Global { sync: [SYNC_RESOLVE, SYNC_COMPUTE_SHADING], access: [ACCESS_RESOLVE_DEST, ACCESS_UNORDERED_ACCESS] },
            Global { sync: [SYNC_BUILD_RTAS, SYNC_RAYTRACING], access: [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ] },
            // ACCESS_COMMON on either side
            Global { sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING], access: [ACCESS_COMMON, ACCESS_SHADER_RESOURCE] },
            Global { sync: [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING], access: [ACCESS_SHADER_RESOURCE, ACCESS_COMMON] },
            Global { sync: [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS] },
            Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] },
            // SYNC_SPLIT on either side (even for same-domain RAR!)
            Global { sync: [SYNC_PIXEL_SHADING, SYNC_SPLIT], access: [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE] },
            Global { sync: [SYNC_SPLIT, SYNC_COMPUTE_SHADING], access: [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS] },
            // Indirect argument ordering (`orders_indirect() == true`)
            Global {
                sync: [SYNC_EXECUTE_INDIRECT, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_INDIRECT_ARGUMENT, ACCESS_INDIRECT_ARGUMENT],
            },
            Global {
                sync: [SYNC_PIXEL_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS | ACCESS_INDIRECT_ARGUMENT],
            },
        ];
        for g in must_keep {
            assert_eq!(optimize_buffer_global(g, true), Some(g), "must never elide: {g:?}");
        }
    }

    #[test]
    fn sync_all_is_never_combined_with_other_scopes() {
        let (_, _, sync) = side(
            LAYOUT_SHADER_RESOURCE,
            ACCESS_SHADER_RESOURCE,
            SYNC_ALL | SYNC_COPY,
            false,
        );
        assert_eq!(sync, SYNC_ALL);
    }

    #[test]
    fn compute_legacy_sanitizer_strips_all_graphics_only_states() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_DEPTH_READ, D3D12_RESOURCE_STATE_DEPTH_WRITE,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_INDEX_BUFFER,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_RESOLVE_DEST,
            D3D12_RESOURCE_STATE_RESOLVE_SOURCE, D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
            D3D12_RESOURCE_STATE_STREAM_OUT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        };

        // GENERIC_READ must drop INDEX_BUFFER and PIXEL_SHADER_RESOURCE.
        assert_eq!(compute_legacy_state(D3D12_RESOURCE_STATE_GENERIC_READ), COMPUTE_GENERIC_READ);
        assert_eq!(
            compute_legacy_state(D3D12_RESOURCE_STATE_GENERIC_READ).0
                & (D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_INDEX_BUFFER.0),
            0
        );

        // Pure graphics-only states must never leak onto a compute list.
        for bad in [
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
            D3D12_RESOURCE_STATE_DEPTH_READ,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_INDEX_BUFFER,
            D3D12_RESOURCE_STATE_STREAM_OUT,
            D3D12_RESOURCE_STATE_RESOLVE_DEST,
            D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
            D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
        ] {
            assert_eq!(compute_legacy_state(bad).0, 0, "graphics state {bad:?} leaked");
        }

        // Compute-legal states survive intact.
        for ok in [
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        ] {
            assert_eq!(compute_legacy_state(ok), ok, "compute state {ok:?} stripped");
        }
    }

    #[test]
    fn compute_enhanced_barrier_sanitizer_maps_graphics_sync_access_and_layouts() {
        // Global barrier with PIXEL_SHADING / RENDER_TARGET -> compute-legal sync & COMMON access.
        let g = sanitize_compute_global(Global {
            sync: [0x10 /* PIXEL_SHADING */, 0x40 /* RENDER_TARGET */],
            access: [0x8 /* RENDER_TARGET */, 0x20 /* DEPTH_STENCIL_WRITE */],
        });
        assert_eq!(g.sync, [SYNC_ALL, SYNC_ALL]);
        assert_eq!(g.access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert!(g.global_takes());

        // ALL_SHADING maps to COMPUTE_SHADING and preserves compute-legal SHADER_RESOURCE.
        let g2 = sanitize_compute_global(Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        });
        assert_eq!(g2.sync, [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING]);
        assert_eq!(g2.access, [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]);

        // Graphics-only texture layouts and DIRECT_QUEUE_* layouts are rewritten legally.
        assert_eq!(compute_layout(LAYOUT_RENDER_TARGET), LAYOUT_COMMON);
        assert_eq!(compute_layout(LAYOUT_DEPTH_STENCIL_WRITE), LAYOUT_COMMON);
        assert_eq!(compute_layout(LAYOUT_DEPTH_STENCIL_READ), LAYOUT_COMMON);
        assert_eq!(compute_layout(LAYOUT_RESOLVE_SOURCE), LAYOUT_COMMON);
        assert_eq!(compute_layout(LAYOUT_RESOLVE_DEST), LAYOUT_COMMON);
        assert_eq!(compute_layout(LAYOUT_SHADING_RATE_SOURCE), LAYOUT_COMMON);
        assert_eq!(compute_layout(18), LAYOUT_COMMON);
        assert_eq!(compute_layout(19), LAYOUT_GENERIC_READ);
        assert_eq!(compute_layout(20), LAYOUT_UNORDERED_ACCESS);
        assert_eq!(compute_layout(21), LAYOUT_SHADER_RESOURCE);
        assert_eq!(compute_layout(22), LAYOUT_COPY_SOURCE);
        assert_eq!(compute_layout(23), LAYOUT_COPY_DEST);

        let tex = sanitize_compute_texture(Texture {
            sync: [0x40 /* RENDER_TARGET */, SYNC_ALL_SHADING],
            access: [0x8 /* RENDER_TARGET */, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_DIRECT_GENERIC_READ],
            resource: std::ptr::null_mut(),
            sub: WHOLE,
            flags: 0,
        });
        assert_eq!(tex.layout, [LAYOUT_COMMON, LAYOUT_GENERIC_READ]);
        assert_eq!(tex.sync, [SYNC_ALL, SYNC_COMPUTE_SHADING]);
        assert_eq!(tex.access, [ACCESS_COMMON, ACCESS_SHADER_RESOURCE]);
        assert!(has_graphics_only_layout(&[Texture {
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_COPY_SOURCE],
            ..tex
        }]));
        assert!(!has_graphics_only_layout(&[tex]));
    }

    #[test]
    fn depth_written_for_layouts_brackets_each_tracked_layout_and_skips_already_write() {
        let sub0 = [0, 1, 0, 1, 0, 1];
        let sub1 = [1, 1, 0, 1, 0, 1];
        let sub2 = [2, 1, 0, 1, 0, 1];
        let (to_write, back) = depth_written_for_layouts(
            std::ptr::null_mut(),
            &[
                (sub0, LAYOUT_GENERIC_READ),
                (sub1, LAYOUT_DEPTH_STENCIL_WRITE),
                (sub2, LAYOUT_UNDEFINED),
            ],
        );

        // Subresource already in DEPTH_STENCIL_WRITE is skipped; the other two
        // transition from their actual tracked layout and return to it.
        assert_eq!(to_write.len(), 2);
        assert_eq!(back.len(), 2);

        assert_eq!(to_write[0].sub, sub0);
        assert_eq!(to_write[0].layout, [LAYOUT_GENERIC_READ, LAYOUT_DEPTH_STENCIL_WRITE]);
        assert_eq!(to_write[0].sync, [SYNC_ALL, SYNC_DEPTH_STENCIL]);
        assert_eq!(to_write[0].access, [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE]);
        assert_eq!(back[0].sub, sub0);
        assert_eq!(back[0].layout, [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_GENERIC_READ]);
        assert_eq!(back[0].sync, [SYNC_DEPTH_STENCIL, SYNC_ALL]);
        assert_eq!(back[0].access, [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON]);

        // UNDEFINED pairs with SYNC_ALL / ACCESS_NO_ACCESS on entry (avoiding
        // ID #1417 in coalesced ECLs with zero cache flush) and returns to
        // LAYOUT_COMMON so subsequent accesses in the same ECL stay legal.
        assert_eq!(to_write[1].sub, sub2);
        assert_eq!(to_write[1].layout, [LAYOUT_UNDEFINED, LAYOUT_DEPTH_STENCIL_WRITE]);
        assert_eq!(to_write[1].sync, [SYNC_ALL, SYNC_DEPTH_STENCIL]);
        assert_eq!(to_write[1].access, [ACCESS_NO_ACCESS, ACCESS_DEPTH_STENCIL_WRITE]);
        assert_eq!(back[1].sub, sub2);
        assert_eq!(back[1].layout, [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COMMON]);
        assert_eq!(back[1].sync, [SYNC_DEPTH_STENCIL, SYNC_ALL]);
        assert_eq!(back[1].access, [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON]);
    }

    #[test]
    fn global_takes_rejects_non_common_layout_transitions_to_common() {
        const ACCESS_RENDER_TARGET: u32 = 0x8;
        const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
        const ACCESS_RESOLVE_DEST: u32 = 0x1000;
        let g = |access| Global { sync: [SYNC_ALL, SYNC_ALL], access };

        assert!(!g([ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_DEPTH_STENCIL_READ, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_RENDER_TARGET, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_RESOLVE_DEST, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_COMMON, ACCESS_COPY_SOURCE]).global_takes());

        assert!(g([ACCESS_COMMON, ACCESS_COMMON]).global_takes());
        assert!(g([ACCESS_UNORDERED_ACCESS, ACCESS_COMMON]).global_takes());
        assert!(g([ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON]).global_takes());
        assert!(g([0x2, ACCESS_COMMON]).global_takes());
    }

    #[test]
    fn host_access_rewrites_depth_stencil_write_to_common_global_barrier() {
        let mut r = Read::default();
        r.take(Global {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
        });
        r.host_access();
        assert_eq!(r.kept.len(), 1);
        assert_eq!(r.kept[0].sync, [SYNC_DEPTH_STENCIL, SYNC_ALL]);
        assert_eq!(r.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert_eq!(r.any_access, 1);
    }

    #[test]
    fn dedup_kept_collapses_duplicate_globals_preserving_order() {
        let a = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_ALL], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] };
        let b = Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] };
        let mut r = Read::default();
        r.take(a);
        r.take(a);
        r.take(b);
        r.take(a);
        r.take(b);
        assert_eq!(r.kept.len(), 5);
        r.dedup_kept();
        assert_eq!(r.kept, vec![a, b]);
    }

    #[test]
    fn twin_barrier_actions_gates_global_and_discard_copies() {
        assert_eq!(twin_barrier_actions(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_DEPTH_STENCIL_READ, 0), (false, None));
        assert_eq!(twin_barrier_actions(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS, 0), (true, Some(true)));
        assert_eq!(twin_barrier_actions(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS, BARRIER_FLAG_DISCARD), (true, None));
        assert_eq!(twin_barrier_actions(LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE, 0), (true, Some(false)));
        assert_eq!(twin_barrier_actions(LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE, BARRIER_FLAG_DISCARD), (true, None));
        assert_eq!(twin_barrier_actions(LAYOUT_UNORDERED_ACCESS, LAYOUT_UNDEFINED, 0), (true, None));
        assert_eq!(twin_barrier_actions(LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE, 0), (true, None));
    }

    #[test]
    fn dedup_globals_merges_same_sync_and_subsumes_covered_entries() {
        assert!(sync_covers(SYNC_ALL, SYNC_COMPUTE_SHADING));
        assert!(sync_covers(SYNC_DRAW, SYNC_PIXEL_SHADING | SYNC_DEPTH_STENCIL));
        assert!(sync_covers(SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING | SYNC_VERTEX_SHADING));
        assert!(!sync_covers(SYNC_ALL_SHADING, SYNC_COPY));
        assert!(access_covers(ACCESS_COMMON, ACCESS_UNORDERED_ACCESS));
        assert!(access_covers(ACCESS_COMMON, ACCESS_SHADER_RESOURCE));
        assert!(!access_covers(ACCESS_COMMON, ACCESS_NO_ACCESS));
        assert!(!access_covers(ACCESS_SHADER_RESOURCE, ACCESS_COMMON));
        assert!(!access_covers(ACCESS_UNORDERED_ACCESS, ACCESS_COMMON));
        assert!(!access_covers(ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE, ACCESS_COMMON));
        assert!(access_covers(ACCESS_COMMON, ACCESS_COMMON));
        assert_eq!(merge_access(ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE), Some(ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE));
        assert_eq!(merge_access(ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE), None);

        // Regression test (P0): ACCESS_COMMON == 0 must NEVER be subsumed by a specific
        // access mask even when the specific barrier has SYNC_ALL on both sides.
        let depth_common = Global { sync: [SYNC_DEPTH_STENCIL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] };
        let specific_all = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] };
        let mut keep_both_ab = vec![depth_common, specific_all];
        dedup_globals_with(&mut keep_both_ab, true);
        assert_eq!(keep_both_ab, vec![depth_common, specific_all]);
        let mut keep_both_ba = vec![specific_all, depth_common];
        dedup_globals_with(&mut keep_both_ba, true);
        assert_eq!(keep_both_ba, vec![specific_all, depth_common]);

        let g1 = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] };
        let g2 = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], access: [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE] };
        let mut merged = vec![g1, g2];
        dedup_globals_with(&mut merged, true);
        assert_eq!(
            merged,
            vec![Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
            }]
        );

        let broad = Global { sync: [SYNC_ALL_SHADING, SYNC_ALL_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] };
        let mut subsumed = vec![g1, broad];
        dedup_globals_with(&mut subsumed, true);
        assert_eq!(subsumed, vec![broad]);

        // Preserves NO_ACCESS and SYNC_SPLIT entries.
        let no_acc = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE] };
        let split_a = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_SPLIT], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] };
        let mut guarded = vec![no_acc, split_a, broad];
        dedup_globals_with(&mut guarded, true);
        assert_eq!(guarded, vec![no_acc, split_a, broad]);

        let mut full_with_split = vec![g1, FULL, split_a];
        dedup_globals_with(&mut full_with_split, true);
        assert_eq!(full_with_split, vec![FULL, split_a]);

        // Kill-switch disables merge/subsumption while keeping exact dedup.
        assert!(barrier_merge_setting(None));
        assert!(barrier_merge_setting(Some("1")));
        assert!(!barrier_merge_setting(Some("0")));
        assert!(!barrier_merge_setting(Some(" 0 ")));
        let mut off = vec![g1, g2, g1];
        dedup_globals_with(&mut off, false);
        assert_eq!(off, vec![g1, g2]);
    }

    #[test]
    fn pending_barriers_coalesces_consecutive_globals_flushes_before_work_and_preserves_texture_chains() {
        use super::{
            ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_RENDER_TARGET, LAYOUT_COPY_DEST, LAYOUT_COPY_SOURCE,
            LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE, PendingBarriers, SYNC_PIXEL_SHADING, SYNC_RAYTRACING,
            SYNC_RENDER_TARGET, Texture, WHOLE, coalesce_list_barriers_setting,
        };

        // Env flag parser: default ON, 0/off/false/no disables cleanly.
        assert!(coalesce_list_barriers_setting(None));
        assert!(coalesce_list_barriers_setting(Some("1")));
        assert!(coalesce_list_barriers_setting(Some("on")));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!coalesce_list_barriers_setting(Some(off)), "{off:?}");
        }

        // (a) Consecutive global UAV barriers with compatible sync/access masks coalesce into 1 Barrier() call.
        let mut pending = PendingBarriers::default();
        let mut emitted: Vec<(Vec<Global>, Vec<Texture>)> = Vec::new();
        let g_uav = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };
        let g_uav_srv = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g_uav_rt = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_RAYTRACING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE],
        };
        pending.push(&[g_uav], &[], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        pending.push(&[g_uav_srv], &[], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        pending.push(&[g_uav_rt], &[], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        assert!(emitted.is_empty(), "back-to-back globals stay buffered until flush");
        pending.flush(|g, t| emitted.push((g.to_vec(), t.to_vec())));
        assert_eq!(emitted.len(), 1, "3 consecutive global UAV barriers collapse to 1 Barrier() call");
        assert_eq!(
            emitted[0].0,
            vec![Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_RAYTRACING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE],
            }]
        );
        assert!(emitted[0].1.is_empty());

        // (b) Intervening GPU work (draw/dispatch) flushes immediately so barriers NEVER cross GPU work.
        #[derive(Debug, PartialEq, Eq)]
        enum Event {
            Barrier(usize),
            Draw(u32),
        }
        let mut trace = Vec::new();
        pending.push(&[g_uav], &[], |g, _| trace.push(Event::Barrier(g.len())));
        pending.push(&[g_uav], &[], |g, _| trace.push(Event::Barrier(g.len())));
        // Simulate Draw 1 calling `HostList::mark_gpu_work()` -> `flush_pending_barriers()`.
        pending.flush(|g, _| trace.push(Event::Barrier(g.len())));
        trace.push(Event::Draw(1));
        pending.push(&[g_uav_srv], &[], |g, _| trace.push(Event::Barrier(g.len())));
        // Simulate Draw 2 calling `HostList::mark_gpu_work()` -> `flush_pending_barriers()`.
        pending.flush(|g, _| trace.push(Event::Barrier(g.len())));
        trace.push(Event::Draw(2));
        assert_eq!(
            trace,
            vec![Event::Barrier(1), Event::Draw(1), Event::Barrier(1), Event::Draw(2)]
        );

        // (c) Texture layout transitions on the same texture preserve exact order A -> B -> C
        //     across separate Barrier() calls, while disjoint textures coalesce into 1 call.
        let tex = |res: usize, sub: [u32; 6], sync: [u32; 2], access: [u32; 2], layout: [u32; 2]| Texture {
            sync,
            access,
            layout,
            resource: res as *mut core::ffi::c_void,
            sub,
            flags: 0,
        };
        let t1_ab = tex(
            0x1000,
            WHOLE,
            [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING],
            [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
        );
        let t2_xy = tex(
            0x2000,
            WHOLE,
            [SYNC_COPY, SYNC_PIXEL_SHADING],
            [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
            [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE],
        );
        let t1_bc = tex(
            0x1000,
            WHOLE,
            [SYNC_PIXEL_SHADING, SYNC_COPY],
            [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE],
            [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE],
        );
        emitted.clear();
        // T1: A->B followed by disjoint T2: X->Y coalesce into 1 Barrier() call.
        pending.push(&[], &[t1_ab], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        pending.push(&[], &[t2_xy], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        assert!(emitted.is_empty(), "disjoint textures coalesce without flushing");
        // T1: B->C conflicts with buffered T1: A->B -> MUST flush [T1: A->B, T2: X->Y] first!
        pending.push(&[], &[t1_bc], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        assert_eq!(emitted.len(), 1, "conflict on T1 flushes A->B before queueing B->C");
        assert_eq!(emitted[0].1.len(), 2);
        assert_eq!(emitted[0].1[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
        assert_eq!(emitted[0].1[1].layout, [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE]);
        pending.flush(|g, t| emitted.push((g.to_vec(), t.to_vec())));
        assert_eq!(emitted.len(), 2, "B->C flushes cleanly as second ordered Barrier() call");
        assert_eq!(emitted[1].1.len(), 1);
        assert_eq!(emitted[1].1[0].resource, 0x1000 as *mut core::ffi::c_void);
        assert_eq!(emitted[1].1[0].layout, [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE]);

        // Disjoint single subresources on the same texture coalesce; same subresource flushes.
        let t1_sub0 = tex(
            0x1000,
            [0, 0, 0, 0, 0, 0],
            [SYNC_COPY, SYNC_PIXEL_SHADING],
            [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
            [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE],
        );
        let t1_sub1 = tex(
            0x1000,
            [1, 0, 0, 0, 0, 0],
            [SYNC_COPY, SYNC_PIXEL_SHADING],
            [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
            [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE],
        );
        emitted.clear();
        pending.push(&[], &[t1_sub0], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        pending.push(&[], &[t1_sub1], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        assert!(emitted.is_empty(), "disjoint subresources 0 and 1 coalesce");
        pending.flush(|g, t| emitted.push((g.to_vec(), t.to_vec())));
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].1.len(), 2);

        // Split barriers flush prior buffered barriers and emit immediately without merging.
        let split_begin = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let split_end = Global {
            sync: [SYNC_SPLIT, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        emitted.clear();
        pending.push(&[g_uav], &[], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        pending.push(&[split_begin], &[], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        pending.push(&[split_end], &[], |g, t| emitted.push((g.to_vec(), t.to_vec())));
        assert_eq!(emitted.len(), 3);
        assert_eq!(emitted[0].0, vec![g_uav]);
        assert_eq!(emitted[1].0, vec![split_begin]);
        assert_eq!(emitted[2].0, vec![split_end]);
        assert!(pending.is_empty());
    }

    #[test]
    fn compound_sync_scopes_subsume_only_their_spec_subsets() {
        let g = |s0, s1, a0, a1| Global { sync: [s0, s1], access: [a0, a1] };

        let draw = g(SYNC_DRAW, SYNC_DRAW, ACCESS_COMMON, ACCESS_COMMON);
        assert!(draw.subsumes(g(
            SYNC_PIXEL_SHADING | SYNC_DEPTH_STENCIL | SYNC_RENDER_TARGET,
            SYNC_INDEX_INPUT | SYNC_VERTEX_SHADING,
            ACCESS_SHADER_RESOURCE,
            ACCESS_COMMON,
        )));
        assert!(!draw.subsumes(g(SYNC_COMPUTE_SHADING, SYNC_DRAW, ACCESS_COMMON, ACCESS_COMMON)));
        assert!(!draw.subsumes(g(SYNC_COPY, SYNC_DRAW, ACCESS_COMMON, ACCESS_COMMON)));
        assert!(!draw.subsumes(g(SYNC_EXECUTE_INDIRECT, SYNC_DRAW, ACCESS_COMMON, ACCESS_COMMON)));

        let all_shading = g(SYNC_ALL_SHADING, SYNC_ALL_SHADING, ACCESS_COMMON, ACCESS_COMMON);
        assert!(all_shading.subsumes(g(
            SYNC_NON_PIXEL_SHADING,
            SYNC_COMPUTE_SHADING | SYNC_PIXEL_SHADING | SYNC_RAYTRACING,
            ACCESS_COMMON,
            ACCESS_COMMON,
        )));
        assert!(!all_shading.subsumes(g(SYNC_DEPTH_STENCIL, SYNC_ALL_SHADING, ACCESS_COMMON, ACCESS_COMMON)));
        assert!(!all_shading.subsumes(g(SYNC_COPY, SYNC_ALL_SHADING, ACCESS_COMMON, ACCESS_COMMON)));

        let non_pixel = g(SYNC_NON_PIXEL_SHADING, SYNC_NON_PIXEL_SHADING, ACCESS_COMMON, ACCESS_COMMON);
        assert!(non_pixel.subsumes(g(
            SYNC_COMPUTE_SHADING | SYNC_VERTEX_SHADING | SYNC_RAYTRACING,
            SYNC_COMPUTE_SHADING,
            ACCESS_COMMON,
            ACCESS_COMMON,
        )));
        assert!(!non_pixel.subsumes(g(SYNC_PIXEL_SHADING, SYNC_NON_PIXEL_SHADING, ACCESS_COMMON, ACCESS_COMMON)));

        // Union of constituent leaves subsumes the compound bit.
        let leaves = g(
            SYNC_PIXEL_SHADING | SYNC_NON_PIXEL_SHADING,
            SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING | SYNC_RAYTRACING,
            ACCESS_COMMON,
            ACCESS_COMMON,
        );
        assert!(leaves.subsumes(all_shading));

        // SYNC_IMAGE minus SYNC_ALL omits stages (such as BUILD_RTAS), so it must NOT subsume SYNC_ALL.
        let without_all = g(SYNC_IMAGE & !SYNC_ALL, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON);
        assert!(!without_all.subsumes(g(SYNC_ALL, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON)));

        // SYNC_SPLIT and ACCESS_NO_ACCESS never match unequal scopes.
        assert!(!g(SYNC_ALL, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON).subsumes(g(SYNC_SPLIT, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON)));
        assert!(!g(SYNC_SPLIT, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON).subsumes(g(SYNC_ALL, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON)));
        assert!(g(SYNC_SPLIT, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON).subsumes(g(SYNC_SPLIT, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON)));
        assert!(!g(SYNC_ALL, SYNC_ALL, ACCESS_COMMON, ACCESS_COMMON).subsumes(g(SYNC_ALL, SYNC_ALL, ACCESS_NO_ACCESS, ACCESS_COMMON)));
        assert!(g(SYNC_ALL, SYNC_ALL, ACCESS_NO_ACCESS, ACCESS_COMMON).subsumes(g(SYNC_COMPUTE_SHADING, SYNC_ALL, ACCESS_NO_ACCESS, ACCESS_COMMON)));
    }

    #[test]
    fn depth_transition_touches_twin_elides_dsv_and_srv_transitions() {
        let rec = |sync: [u32; 2], access: [u32; 2], layout: [u32; 2]| TextureRecord {
            sync,
            access,
            layout,
            resource: 0x1000,
            sub: WHOLE,
            flags: 0,
            _pad: 0,
        };

        // Pure DSV <-> SRV / DSV_READ transitions must be elided.
        assert!(!depth_transition_touches_twin(&rec(
            [SYNC_DEPTH_STENCIL, SYNC_PIXEL_SHADING],
            [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
            [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_SHADER_RESOURCE],
        )));
        assert!(!depth_transition_touches_twin(&rec(
            [SYNC_PIXEL_SHADING, SYNC_DEPTH_STENCIL],
            [ACCESS_SHADER_RESOURCE, ACCESS_DEPTH_STENCIL_WRITE],
            [LAYOUT_SHADER_RESOURCE, LAYOUT_DEPTH_STENCIL_WRITE],
        )));
        assert!(!depth_transition_touches_twin(&rec(
            [SYNC_DEPTH_STENCIL, SYNC_DEPTH_STENCIL],
            [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE],
            [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_DEPTH_STENCIL_READ],
        )));
        assert!(!depth_transition_touches_twin(&rec(
            [SYNC_NONE, SYNC_DEPTH_STENCIL],
            [ACCESS_NO_ACCESS, ACCESS_DEPTH_STENCIL_WRITE],
            [LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE],
        )));
        assert!(!depth_transition_touches_twin(&rec(
            [SYNC_COPY, SYNC_DEPTH_STENCIL],
            [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            [LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE],
        )));

        // UAV, COMMON+shading, or explicit ACCESS_UNORDERED_ACCESS touch the twin.
        assert!(depth_transition_touches_twin(&rec(
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
        )));
        assert!(depth_transition_touches_twin(&rec(
            [SYNC_NONE, SYNC_COMPUTE_SHADING],
            [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS],
            [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS],
        )));
        assert!(depth_transition_touches_twin(&rec(
            [SYNC_ALL, SYNC_PIXEL_SHADING],
            [ACCESS_COMMON, ACCESS_SHADER_RESOURCE],
            [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE],
        )));
        assert!(depth_transition_touches_twin(&rec(
            [SYNC_ALL_SHADING, SYNC_DEPTH_STENCIL],
            [ACCESS_UNORDERED_ACCESS, ACCESS_DEPTH_STENCIL_WRITE],
            [LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE],
        )));
    }

    #[test]
    fn twin_uav_sync_masks_invalid_syncs_and_sanitizes_compute_lists() {
        // Non-UAV syncs mask to SYNC_NONE on both direct and compute lists.
        for bad in [
            SYNC_NONE,
            SYNC_DEPTH_STENCIL,
            SYNC_COPY,
            SYNC_RENDER_TARGET,
            SYNC_INDEX_INPUT,
            SYNC_EXECUTE_INDIRECT,
            SYNC_COPY_RTAS,
        ] {
            assert_eq!(twin_uav_sync(bad, true), SYNC_NONE, "direct bad={bad:#x}");
            assert_eq!(twin_uav_sync(bad, false), SYNC_NONE, "compute bad={bad:#x}");
        }

        // SYNC_ALL combined with other bits must normalize to standalone SYNC_ALL.
        assert_eq!(twin_uav_sync(SYNC_ALL | SYNC_COMPUTE_SHADING | SYNC_COPY, true), SYNC_ALL);
        assert_eq!(twin_uav_sync(SYNC_ALL | SYNC_ALL_SHADING, false), SYNC_ALL);

        // Direct strips non-UAV bits while keeping graphics+compute UAV bits.
        assert_eq!(twin_uav_sync(SYNC_COMPUTE_SHADING | SYNC_COPY, true), SYNC_COMPUTE_SHADING);
        assert_eq!(twin_uav_sync(SYNC_ALL_SHADING | SYNC_DEPTH_STENCIL, true), SYNC_ALL_SHADING);

        // Compute translates ALL_SHADING / NON_PIXEL_SHADING and strips graphics-only bits.
        assert_eq!(twin_uav_sync(SYNC_ALL_SHADING, false), SYNC_COMPUTE_SHADING);
        assert_eq!(twin_uav_sync(SYNC_NON_PIXEL_SHADING, false), SYNC_COMPUTE_SHADING);
        assert_eq!(twin_uav_sync(SYNC_PIXEL_SHADING, false), SYNC_NONE);
        assert_eq!(twin_uav_sync(SYNC_VERTEX_SHADING, false), SYNC_NONE);
        assert_eq!(twin_uav_sync(SYNC_DRAW, false), SYNC_NONE);
    }

    #[test]
    fn is_whole_and_can_fuse_plane_pass_respect_subresources_layout_and_duplicates() {
        assert!(is_whole(WHOLE));
        assert!(is_whole([u32::MAX, 0, 0, 1, 0, 1]));
        assert!(is_whole([u32::MAX, 0, 3, 2, 1, 2]));
        assert!(!is_whole([0, 0, 0, 1, 0, 1]));
        assert!(!is_whole([u32::MAX, 1, 0, 1, 0, 1]));

        let tex = |resource: usize, layout0: u32, sub: [u32; 6], flags: u32| Texture {
            sync: [SYNC_ALL | SYNC_COPY, SYNC_PIXEL_SHADING],
            access: [ACCESS_COMMON, ACCESS_SHADER_RESOURCE],
            layout: [layout0, LAYOUT_SHADER_RESOURCE],
            resource: resource as *mut core::ffi::c_void,
            sub,
            flags,
        };

        // Direct, WHOLE with non-zero trailing fields, LAYOUT_COMMON, flags==0, unique resource -> fuseable.
        let mut batch = [tex(0x1111, LAYOUT_COMMON, [u32::MAX, 0, 0, 1, 0, 1], 0)];
        assert!(can_fuse_plane_pass(&batch, 0, [u32::MAX, 0, 0, 1, 0, 1], true));
        fuse_plane_pass_barrier(&mut batch[0]);
        assert_eq!(batch[0].layout, [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_SHADER_RESOURCE]);
        assert_eq!(batch[0].sync, [SYNC_DEPTH_STENCIL, SYNC_PIXEL_SHADING]);
        assert_eq!(batch[0].access, [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE]);

        // Reject compute list, partial sub, non-COMMON layout, discard flag, or duplicate resource.
        assert!(!can_fuse_plane_pass(&batch, 0, WHOLE, false));
        assert!(!can_fuse_plane_pass(&[tex(0x1111, LAYOUT_COMMON, WHOLE, 0)], 0, [0, 1, 0, 1, 0, 1], true));
        assert!(!can_fuse_plane_pass(&[tex(0x1111, LAYOUT_COMMON, [0, 1, 0, 1, 0, 1], 0)], 0, WHOLE, true));
        assert!(!can_fuse_plane_pass(&[tex(0x1111, LAYOUT_SHADER_RESOURCE, WHOLE, 0)], 0, WHOLE, true));
        assert!(!can_fuse_plane_pass(&[tex(0x1111, LAYOUT_COMMON, WHOLE, 1)], 0, WHOLE, true));
        let dup = [tex(0x1111, LAYOUT_COMMON, WHOLE, 0), tex(0x1111, LAYOUT_COMMON, WHOLE, 0)];
        assert!(!can_fuse_plane_pass(&dup, 0, WHOLE, true));
    }

    #[test]
    fn title_transitions_chunking_bounds_every_group_to_most_records() {
        let cap = MOST_RECORDS as usize;
        for total in [0usize, 1, 16, 17, cap, cap + 1, cap * 2 + 37] {
            let entries: Vec<usize> = (0..total).collect();
            let chunks: Vec<usize> = entries.chunks(cap).map(|c| c.len()).collect();
            assert!(chunks.iter().all(|&n| n > 0 && n <= cap));
            assert_eq!(chunks.iter().sum::<usize>(), total);
            if total > cap {
                assert_eq!(chunks[0], cap);
                assert!(chunks.len() >= 2);
            }
        }
    }

    #[test]
    fn full_wait_folding_keeps_batches_with_texture_transitions() {
        let texture = Texture {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
            layout: [0, 1],
            resource: std::ptr::null_mut(),
            sub: WHOLE,
            flags: 0,
        };
        let batch = Batch::new(&[FULL], &[texture]);
        assert!(!batch.full());
        assert_eq!(batch.textures[0].layout, [0, 1]);
        assert_eq!(batch.textures[0].sub, WHOLE);
        assert!(Batch::new(&[FULL], &[]).full());
    }

    #[test]
    fn srv_guard_around_brackets_all_written_layouts_and_skips_readable_ones() {
        for readable in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_SHADER_RESOURCE, 18, LAYOUT_DIRECT_GENERIC_READ, 21] {
            assert_eq!(srv_guard_sync_access(readable), None, "layout {readable} already readable");
        }
        assert_eq!(srv_guard_sync_access(LAYOUT_RENDER_TARGET), Some((SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET)));
        assert_eq!(srv_guard_sync_access(LAYOUT_UNORDERED_ACCESS), Some((SYNC_ALL, ACCESS_UNORDERED_ACCESS)));
        assert_eq!(srv_guard_sync_access(LAYOUT_DIRECT_UAV), Some((SYNC_ALL, ACCESS_UNORDERED_ACCESS)));
        assert_eq!(srv_guard_sync_access(LAYOUT_COMPUTE_UAV), Some((SYNC_ALL, ACCESS_UNORDERED_ACCESS)));
        assert_eq!(srv_guard_sync_access(LAYOUT_COPY_DEST), Some((SYNC_COPY, ACCESS_COPY_DEST)));
        assert_eq!(srv_guard_sync_access(LAYOUT_DIRECT_COPY_DEST), Some((SYNC_COPY, ACCESS_COPY_DEST)));
        assert_eq!(srv_guard_sync_access(LAYOUT_RESOLVE_DEST), Some((SYNC_RESOLVE, ACCESS_RESOLVE_DEST)));
    }

    #[test]
    fn compute_texture_sanitizer_forbids_access_common_and_after_sync_none_on_non_common_layouts() {
        // #206 + v1.0.2 ID #1417 fix: Disallowed access on any non-COMMON layout
        // converts `before` (`i == 0`) to `SYNC_NONE + ACCESS_NO_ACCESS`, while
        // `after` (`i == 1`) maps to the layout's exact compute-legal access + sync
        // (never illegal `ACCESS_COMMON`, and never `SyncAfter = SYNC_NONE` which
        // causes D3D12 ID #1417 if accessed again in the same `ExecuteCommandLists`).
        for (layout, disallowed) in [
            (LAYOUT_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS),
            (27 /* COMPUTE_QUEUE_SHADER_RESOURCE */, ACCESS_UNORDERED_ACCESS),
            (LAYOUT_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE),
            (26 /* COMPUTE_QUEUE_UNORDERED_ACCESS */, ACCESS_COPY_DEST),
            (LAYOUT_GENERIC_READ, ACCESS_UNORDERED_ACCESS),
            (25 /* COMPUTE_QUEUE_GENERIC_READ */, ACCESS_COPY_DEST),
            (LAYOUT_COPY_SOURCE, ACCESS_COPY_DEST),
            (28 /* COMPUTE_QUEUE_COPY_SOURCE */, ACCESS_SHADER_RESOURCE),
            (LAYOUT_COPY_DEST, ACCESS_SHADER_RESOURCE),
            (29 /* COMPUTE_QUEUE_COPY_DEST */, ACCESS_UNORDERED_ACCESS),
        ] {
            let tex = sanitize_compute_texture(Texture {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL],
                access: [disallowed, disallowed],
                layout: [layout, layout],
                resource: std::ptr::null_mut(),
                sub: WHOLE,
                flags: 0,
            });
            assert_eq!(tex.layout, [layout, layout], "layout {layout}");
            assert_ne!(tex.sync[0], SYNC_NONE, "before sync must not be SYNC_NONE layout {layout}");
            assert_ne!(tex.access[0], ACCESS_COMMON, "before access must not be COMMON layout {layout}");
            assert_eq!(tex.access[0], compute_layout_allowed_access(layout), "before access layout {layout}");
            assert_ne!(tex.sync[1], SYNC_NONE, "after sync must not be SYNC_NONE layout {layout}");
            assert_ne!(tex.access[1], ACCESS_COMMON, "after access must not be COMMON layout {layout}");
            assert_eq!(tex.access[1], compute_layout_allowed_access(layout), "after access layout {layout}");
        }

        // `sanitize_sync_none` promotes LAYOUT_UNDEFINED to `(ACCESS_NO_ACCESS, SYNC_ALL)`
        // (zero cache flush, 100% legal inside coalesced ECLs) and replaces
        // `SYNC_NONE` on all real layouts (both before and after).
        assert_eq!(
            sanitize_sync_none(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE),
            (ACCESS_NO_ACCESS, SYNC_ALL)
        );
        assert_eq!(
            sanitize_sync_none(LAYOUT_UNORDERED_ACCESS, ACCESS_NO_ACCESS, SYNC_NONE),
            (ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING)
        );
        assert_eq!(
            sanitize_sync_none(LAYOUT_RENDER_TARGET, ACCESS_NO_ACCESS, SYNC_NONE),
            (ACCESS_RENDER_TARGET, SYNC_RENDER_TARGET)
        );
        assert_eq!(
            sanitize_sync_none(LAYOUT_COMMON, ACCESS_NO_ACCESS, SYNC_NONE),
            (ACCESS_COMMON, SYNC_ALL)
        );

        // `sanitize_compute_texture` rewrites `LayoutAfter = LAYOUT_UNDEFINED`
        // to `LayoutBefore` (or `LAYOUT_COMMON`) with a legal non-`SYNC_NONE`
        // after-scope so `ID #1417` can never fire within a coalesced ECL.
        let undef_after = sanitize_compute_texture(Texture {
            sync: [SYNC_COMPUTE_SHADING, SYNC_NONE],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNDEFINED],
            resource: std::ptr::null_mut(),
            sub: WHOLE,
            flags: 0,
        });
        assert_eq!(undef_after.layout, [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS]);
        assert_eq!(undef_after.sync[1], SYNC_COMPUTE_SHADING);
        assert_eq!(undef_after.access[1], ACCESS_UNORDERED_ACCESS);

        // Mixed allowed + disallowed bits preserve the allowed subset instead
        // of collapsing to ACCESS_COMMON or NO_ACCESS.
        for layout in [LAYOUT_SHADER_RESOURCE, 27] {
            let tex = sanitize_compute_texture(Texture {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                access: [ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_COPY_DEST],
                layout: [layout, layout],
                resource: std::ptr::null_mut(),
                sub: WHOLE,
                flags: 0,
            });
            assert_eq!(tex.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL]);
            assert_eq!(tex.access, [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE]);
        }

        // COMMON layouts (LAYOUT_COMMON and COMPUTE_QUEUE_COMMON=24) still fall
        // back to ACCESS_COMMON when no texture access bits survive.
        for layout in [LAYOUT_COMMON, 24] {
            let tex = sanitize_compute_texture(Texture {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL],
                access: [ACCESS_CONSTANT_BUFFER, ACCESS_CONSTANT_BUFFER],
                layout: [layout, layout],
                resource: std::ptr::null_mut(),
                sub: WHOLE,
                flags: 0,
            });
            assert_eq!(tex.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL]);
            assert_eq!(tex.access, [ACCESS_COMMON, ACCESS_COMMON]);
        }
    }

    /// Compute lists (`direct == false`) and unpooled textures (`pooled == false`,
    /// 16+ GB GPUs) never enter the alias-pool zero-fill path.
    #[test]
    fn pooled_zero_candidate_skips_compute_lists_and_unpooled_textures() {
        let discard_to_srv = [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE];
        assert!(should_zero_pooled_candidate(true, discard_to_srv, true));
        assert!(!should_zero_pooled_candidate(false, discard_to_srv, true), "COMPUTE list must never record RTV clears");
        assert!(!should_zero_pooled_candidate(true, discard_to_srv, false), "16+ GB unpooled texture must skip zero-fill");
        assert!(!should_zero_pooled_candidate(true, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE], true));
        assert!(!should_zero_pooled_candidate(true, [LAYOUT_UNDEFINED, LAYOUT_UNDEFINED], true));
    }

    /// The clears of a barrier's range: each named subresource once (each
    /// takes its own view slot in [`clear_range`], in this order), for all, one
    /// by index, and a range of mips and slices of an array.
    #[test]
    fn each_subresource_of_a_range_is_cleared_once() {
        let pairs = |(m, s): (std::ops::Range<u32>, std::ops::Range<u32>)| {
            m.flat_map(move |mip| s.clone().map(move |slice| (mip, slice))).collect::<Vec<_>>()
        };
        let all = pairs(clear_ranges(4, 3, [ALL_SUBRESOURCES, 0, 0, 0, 0, 0]));
        assert_eq!(all.len(), 12);
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 12, "a subresource cleared twice: {all:?}");
        // Subresource 5 of 4 mips: mip 1 of slice 1.
        assert_eq!(pairs(clear_ranges(4, 3, [5, 0, 0, 0, 0, 0])), [(1, 1)]);
        // Mips 1-2 of slices 0-2, and a range cut to the texture's.
        assert_eq!(pairs(clear_ranges(4, 3, [1, 2, 0, 3, 0, 0])), [(1, 0), (1, 1), (1, 2), (2, 0), (2, 1), (2, 2)]);
        assert_eq!(pairs(clear_ranges(4, 3, [3, 5, 2, 9, 0, 0])), [(3, 2)]);
    }

    /// A range's counts may name all that remain: neither runs past its
    /// type nor names nothing.
    #[test]
    fn a_range_of_all_that_remains_is_cut_to_the_texture() {
        assert_eq!(clear_ranges(4, 3, [1, u32::MAX, 2, u32::MAX, 0, 1]), (1..4, 2..3));
    }

    /// Which entries give a pooled texture zeros, and how: those that
    /// discard it into a layout its shaders read it in, or read and write
    /// it in. The others are told apart for the count.
    #[test]
    fn a_pooled_texture_discarded_for_shaders_is_given_zeros() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL as DEPTH, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS as UNORDERED, D3D12_RESOURCE_FLAG_NONE as NONE,
        };
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let u = LAYOUT_UNDEFINED;
        for to in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UAV,
            LAYOUT_COMPUTE_UAV,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE,
            LAYOUT_DIRECT_GENERIC_READ,
        ] {
            let taken = |flags, made, format, samples| taken([u, to], flags, made, format, samples);
            assert_eq!(taken(1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Cleared), "layout {to}");
            assert_eq!(taken(1, UNORDERED, R11G11B10, 1), Some(Taken::Copied), "layout {to}");
            assert_eq!(taken(1, UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Copied), "layout {to}");
            assert_eq!(taken(1, TARGET | UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(0, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Kept), "layout {to}");
            assert_eq!(taken(1, TARGET, R11G11B10, 4), Some(Taken::Samples), "layout {to}");
            assert_eq!(taken(1, DEPTH, 40, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(1, NONE, R11G11B10, 1), Some(Taken::Other), "layout {to}");
        }
        for to in [LAYOUT_RENDER_TARGET, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COPY_DEST, LAYOUT_RESOLVE_DEST] {
            assert_eq!(taken([u, to], 1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Written), "layout {to}");
        }
        // Not taken into use: it was before, or is let go.
        assert_eq!(taken([LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS], 1, TARGET, R11G11B10, 1), None);
        assert_eq!(taken([LAYOUT_SHADER_RESOURCE, u], 1, TARGET, R11G11B10, 1), None);
        // The host's own constants for the clear's barriers (D3D12's).
        assert_eq!((SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET), (0x40, 0x8));
    }

    fn tex(resource: usize, sub: u32, from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub: [sub, 0, 0, 0, 0, 0],
            flags,
        }
    }

    /// [`tex`] with a whole subresource range of its own.
    fn ranged(resource: usize, sub: [u32; 6], from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub,
            flags,
        }
    }

    /// Runs [`zeroed_batch`] on a fresh scratch and hands out copies of its
    /// three outputs, so the assertions read typed values.
    fn batch(textures: &[Texture], zeroed: &[usize]) -> (Vec<Texture>, Vec<Texture>, Vec<usize>) {
        let mut scratch = BatchScratch::new();
        zeroed_batch(textures, &[], zeroed, &mut scratch);
        (scratch.first.clone(), scratch.then.clone(), scratch.cleared.clone())
    }

    #[test]
    fn rewritten_undefined_release_aborts_chain_end_and_zero_fill() {
        // Title acquired from UNDEFINED -> SRV, then released SRV -> UNDEFINED,
        // which `Read::texture` rewrote to SRV -> SRV with `released[1] = true`.
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE, 0),
        ];
        let released = [false, true];
        assert_eq!(chain_end(&textures, &released, 0), None);
        let mut scratch = BatchScratch::new();
        zeroed_batch(&textures, &released, &[0], &mut scratch);
        assert!(scratch.cleared.is_empty());
        assert!(scratch.then.is_empty());
        let (there, back, accepted) = copied_batch_with_indices(&textures, &released, &[0]);
        assert!(there.is_empty() && back.is_empty() && accepted.is_empty());
    }

    /// A resource named again after its discard-into-read entry: cleared
    /// once in RENDER_TARGET, the intermediate entries dropped (they would
    /// transition it out of RENDER_TARGET, from a layout it is not in),
    /// and restored straight to the layout its last entry names.
    /// Unrelated entries pass through untouched; a different subresource
    /// range of the same resource never collapses.
    #[test]
    fn a_resource_named_twice_is_cleared_once_and_restored_to_its_final_layout() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, 4, 0),
            tex(0x1000, 0, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 1, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0], "one clear, at the picked entry");
        assert_eq!(first.len(), 3, "both later same-range entries dropped, the rest kept");
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[0].access[1], ACCESS_RENDER_TARGET);
        assert_eq!(first[0].sync[1], SYNC_RENDER_TARGET);
        assert_eq!(first[1].resource as usize, 0x2000, "the unrelated entry passes through");
        assert_eq!(first[1].layout, textures[2].layout);
        assert_eq!(first[2].sub, textures[4].sub, "another subresource range is not collapsed");
        assert_eq!(first[2].layout, textures[4].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ], "restored to the final layout");
        assert_eq!(then[0].sync[1], textures[3].sync[1]);
        assert_eq!(then[0].access[1], textures[3].access[1]);
    }

    /// The common case is unchanged: a picked entry named nowhere else is
    /// retargeted, cleared, and restored to its own layout.
    #[test]
    fn a_resource_named_once_keeps_its_whole_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0]);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].layout, textures[1].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    /// The overlap predicate: the whole meets every range; two singles meet
    /// only at the same index; a single meets a range without the mip count;
    /// two ranges meet where their mip and slice spans cross.
    #[test]
    fn ranges_overlap_is_whole_and_index_and_span() {
        let whole = WHOLE;
        let s0 = [0, 0, 0, 0, 0, 0];
        let s1 = [1, 0, 0, 0, 0, 0];
        let r12 = [1, 2, 0, 2, 0, 1];
        assert!(ranges_overlap(whole, s1));
        assert!(ranges_overlap(s1, whole));
        assert!(!ranges_overlap(s0, s1), "two different singles are different subresources");
        assert!(ranges_overlap([0, 0, 0, 1, 0, 1], s0), "singles of one index meet whatever the rest of their arrays carry");
        assert!(!ranges_overlap(s0, [1, 0, 0, 1, 0, 1]), "singles of distinct indices do not meet");
        assert!(ranges_overlap(s1, s1));
        assert!(ranges_overlap(s1, r12), "a single cannot be placed against a range without the mip count");
        assert!(ranges_overlap(r12, [2, 2, 1, 2, 0, 1]), "mips 1-2 slices 0-1 meet mips 2-3 slices 1-2");
        assert!(!ranges_overlap(r12, [3, 1, 2, 1, 0, 1]), "mips 1-2 slices 0-1 meet neither mip 3 slice 2");
        assert!(ranges_overlap(r12, r12));
    }

    /// A whole range picked, named again later by a single subresource: the
    /// ranges overlap without being equal, so the batch stays as the title
    /// stated it — no clear, no rewrite, no restore ([`zeroed_batch`]).
    #[test]
    fn an_overlapping_later_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the overlap leaves no clear");
        assert!(then.is_empty(), "the overlap leaves no restore");
        assert_eq!(first.len(), 3);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// Two ranges of one resource that cross — mips 1-2 of slices 0-1 and
    /// mips 2-3 of slices 1-2 meet at mip 2, slice 1 — leave the batch as
    /// the title stated it; ranges that do not cross still collapse into
    /// the picked entry.
    #[test]
    fn crossing_ranges_leave_the_batch_and_disjoint_ones_collapse() {
        let crossing = [2, 2, 1, 2, 0, 1];
        let apart = [3, 1, 2, 1, 0, 1];
        let picked = [1, 2, 0, 2, 0, 1];
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, crossing, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the crossing leaves no clear");
        assert!(then.is_empty(), "the crossing leaves no restore");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, textures[0].layout);
        assert_eq!(first[1].layout, textures[1].layout);
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, apart, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            ranged(0x1000, picked, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, vec![0], "the disjoint range does not leave the batch");
        assert_eq!(first.len(), 2, "the equal later entry dropped, the disjoint one kept");
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].sub, apart, "the disjoint range passes through");
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ]);
    }

    /// A single subresource against a later range of mips and slices: the
    /// index cannot be placed against the range without the texture's mip
    /// count, so it is taken to meet it and the batch stays as stated.
    #[test]
    fn a_single_subresource_against_a_later_range_is_taken_to_meet_it() {
        let textures = [
            tex(0x1000, 5, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 2, 0, 2, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, textures[0].layout);
        assert_eq!(first[1].layout, textures[1].layout);
    }

    /// The single form names one index and ignores the rest of its array
    /// ([`subresource_in_range`]), so two singles of one resource with
    /// different arrays but the same index meet: the pick is not injected,
    /// the batch stands as the title stated it — no clear, no restore, and
    /// the later entry's shader-read-to-copy-source stands against the
    /// layout the resource is actually in ([`zeroed_batch`]).
    #[test]
    fn two_singles_of_one_index_leave_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [0, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the same-index single leaves no clear");
        assert!(then.is_empty(), "the same-index single leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// The boundary: singles of distinct indices are different
    /// subresources, so the pick still collapses — index 0 cleared in
    /// RENDER_TARGET and restored to its own layout, index 1's entry
    /// passing through as stated ([`zeroed_batch`]).
    #[test]
    fn singles_of_distinct_indices_still_collapse() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0], "distinct indices do not meet: the pick stands");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].layout, textures[1].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    /// Both overlapping entries picked: a whole range and a single
    /// subresource of one resource, both discarded into a read layout.
    /// The first sees the later overlap and the second sees the earlier
    /// one, so neither is injected — no clear, no restore, and every
    /// barrier stands as the title stated it ([`zeroed_batch`]).
    #[test]
    fn both_overlapping_entries_in_the_set_leave_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 1]);
        assert!(cleared.is_empty(), "the overlap leaves no clear");
        assert!(then.is_empty(), "the overlap leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// A picked entry whose overlapping range comes first and is no
    /// candidate itself: the symmetric check still sees it, so the batch
    /// stays as the title stated it.
    #[test]
    fn an_overlapping_earlier_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[1]);
        assert!(cleared.is_empty(), "the earlier overlap leaves no clear");
        assert!(then.is_empty(), "the earlier overlap leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// When the clears' view slots cannot be reserved, the injection drops:
    /// the title's own batch stands with nothing cleared and nothing
    /// restored, never a transition through RENDER_TARGET as though the
    /// clear had happened ([`zero_plan`]). Nothing to reserve: the
    /// injection stands without a reservation.
    #[test]
    fn a_failed_view_reserve_leaves_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let mut scratch = BatchScratch::new();
        assert!(
            zero_plan(&textures, &[], &[0], 16, |_| Err(()), &mut scratch).is_none(),
            "the reserve failure drops the injection"
        );
        assert!(zero_plan(&textures, &[], &[0], 16, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0]);
        assert_eq!(scratch.then.len(), 1);
        assert_eq!(scratch.first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        let calls = std::cell::Cell::new(0);
        zero_plan(&textures, &[], &[0], 0, |_| {
            calls.set(calls.get() + 1);
            Ok(())
        }, &mut scratch)
        .unwrap();
        assert_eq!(calls.get(), 0, "nothing to reserve: no reservation is made");
    }

    /// A failed plan after a planned one carries no stale state: the failure
    /// empties the scratch's clears and restores, so the caller's "nothing
    /// cleared, nothing restored" does not pick up the last call's
    /// ([`zero_plan`]). Without that emptying the next call would clear the
    /// last call's picks a second time and record its restores.
    #[test]
    fn a_failed_plan_after_a_planned_one_carries_no_stale_state() {
        let planned = [tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1)];
        let failed = [tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0)];
        let mut scratch = BatchScratch::new();
        assert!(zero_plan(&planned, &[], &[0], 0, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0], "the planned call clears its pick");
        assert!(zero_plan(&failed, &[], &[0], 16, |_| Err(()), &mut scratch).is_none());
        assert!(scratch.cleared.is_empty(), "the failure leaves no clear behind");
        assert!(scratch.then.is_empty(), "the failure leaves no restore behind");
        assert!(scratch.first.is_empty(), "the failure leaves no rewritten entries behind");
    }

    /// A call that takes a texture into use and lets it go again may take
    /// another of the same memory into use behind it: the first is given no
    /// zeros, which would land in the second.
    #[test]
    fn a_texture_the_call_lets_go_again_is_given_no_zeros() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 2]);
        assert_eq!(cleared, [2]);
        assert_eq!(first.iter().map(|t| t.layout).collect::<Vec<_>>(), [
            [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE],
            [LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED],
            [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET],
        ]);
        assert_eq!(then.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        let (there, back) = copied_batch(&textures, &[0, 2]);
        assert_eq!(there.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        assert_eq!(back.len(), 1);
    }

    /// The copies' barriers leave from and return to where the title's
    /// chain of the texture ends, once for a texture named twice, and wait
    /// for all work ahead; a range that overlaps another gets none.
    #[test]
    fn zeros_are_copied_in_behind_the_titles_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            tex(0x1000, 0, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            ranged(0x2000, WHOLE, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_GENERIC_READ, 1),
        ];
        let (there, back) = copied_batch(&textures, &[0, 2, 4]);
        assert_eq!((there.len(), back.len()), (1, 1));
        let (there, back) = (there[0], back[0]);
        assert_eq!((there.resource as usize, back.resource as usize), (0x1000, 0x1000));
        assert_eq!((there.layout, back.layout), ([LAYOUT_GENERIC_READ, LAYOUT_COPY_DEST], [LAYOUT_COPY_DEST, LAYOUT_GENERIC_READ]));
        let expected_pre_sync = if textures[4].sync[1] == SYNC_ALL {
            SYNC_ALL
        } else {
            textures[4].sync[1] | SYNC_ALIAS_WRITERS
        };
        assert_eq!((there.sync, back.sync), ([expected_pre_sync, SYNC_COPY], [SYNC_COPY, textures[4].sync[1]]));
        assert_eq!((there.access, back.access), ([textures[4].access[1], ACCESS_COPY_DEST], [ACCESS_COPY_DEST, textures[4].access[1]]));
        assert_eq!((there.flags, back.flags), (0, 0), "the zeros are not discarded");
    }

    /// Zeros wait for alias-pool writer stages (not `SYNC_ALL`) where the title's
    /// entry waits for nothing; a wait the title states stays as it is.
    #[test]
    fn zeros_wait_for_what_used_the_memory_before() {
        assert_ne!(SYNC_ALIAS_WRITERS & SYNC_RAYTRACING, 0, "alias zero-fills must order behind DispatchRays");
        assert_ne!(SYNC_ALIAS_WRITERS & SYNC_VERTEX_SHADING, 0, "alias zero-fills must order behind vertex/geometry UAV writes");
        let mut entry = tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1);
        for (stated, waits) in [(SYNC_NONE, SYNC_ALIAS_WRITERS), (SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING)] {
            entry.sync = [stated, SYNC_COMPUTE_SHADING];
            entry.access[0] = ACCESS_NO_ACCESS;
            wait_for_the_memory(&mut entry);
            assert_eq!((entry.sync, entry.access[0]), ([waits, SYNC_COMPUTE_SHADING], ACCESS_NO_ACCESS));
        }
        // Rejected entries inside `zeroed_batch` must NEVER get `sync[0]` promoted.
        let mut overlapping = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        overlapping[0].sync = [SYNC_NONE, SYNC_PIXEL_SHADING];
        let (first, then, cleared) = batch(&overlapping, &[0]);
        assert!(cleared.is_empty() && then.is_empty());
        assert_eq!(first[0].sync[0], SYNC_NONE, "rejected entry must keep its original SYNC_NONE");
    }

    /// `copy_zero_boxes` uses `num_rows` from `GetCopyableFootprints` so BCn
    /// block-compressed textures stay 4-texel block-aligned and never read past `ZERO_TEXELS`.
    #[test]
    fn copy_zero_boxes_aligns_bcn_block_rows_and_bounds_buffer_reads() {
        // 4096x4096 BC7: Footprint.Height = 4096, num_rows = 1024 (4x4 blocks), pitch = 16384.
        let bc7_4k = copy_zero_boxes(4096, 1024, 1, 16384);
        assert_eq!(bc7_4k, vec![[0, 0, 2048, 1], [2048, 0, 2048, 1]]);
        for [y, _, h, d] in &bc7_4k {
            assert_eq!(y % 4, 0);
            assert_eq!(h % 4, 0);
            assert!(u64::from(*h / 4) * u64::from(*d) * 16384 <= ZERO_TEXELS);
        }

        // Odd-pitch BC7 3000x3000: num_rows = 750, pitch = 12032 -> must split on 4-texel boundary!
        let bc7_odd = copy_zero_boxes(3000, 750, 1, 12032);
        assert_eq!(bc7_odd.len(), 2);
        assert_eq!(bc7_odd[0][0], 0);
        assert_eq!(bc7_odd[0][2] % 4, 0);
        assert_eq!(bc7_odd[1][0], bc7_odd[0][2]);
        assert_eq!(bc7_odd[0][2] + bc7_odd[1][2], 3000);
        for [_, _, h, d] in &bc7_odd {
            assert!(u64::from(*h / 4) * u64::from(*d) * 12032 <= ZERO_TEXELS);
        }

        // Tiny 2x2 BC7 mip: GetCopyableFootprints rounds Footprint.Height to 4, num_rows = 1.
        assert_eq!(copy_zero_boxes(4, 1, 1, 256), vec![[0, 0, 4, 1]]);

        // Uncompressed 1920x1080 RGBA8: Footprint.Height = num_rows = 1080, pitch = 7680.
        assert_eq!(copy_zero_boxes(1080, 1080, 1, 7680), vec![[0, 0, 1080, 1]]);

        // Invalid / oversized pitch safely yields empty instead of reading out of bounds.
        assert!(copy_zero_boxes(4096, 0, 1, 256).is_empty());
        assert!(copy_zero_boxes(4096, 1024, 1, (ZERO_TEXELS as u32) + 256).is_empty());
        assert!(copy_zero_boxes(100, 30, 1, 256).is_empty());
    }

    /// The boxes of a subresource cover each row of each slice once, none
    /// taking more than the buffer of zeros holds.
    #[test]
    fn boxes_of_zeros_cover_a_subresource_once() {
        // 3840x2160 and 160x90x128 of 8 bytes a texel, one row past a
        // buffer, slices larger than it, and a single texel.
        for (height, depth, pitch) in [(2160, 1, 30720), (90, 128, 1280), (1025, 1, 8192), (1100, 3, 8192), (1, 1, 256)] {
            let mut seen = vec![0u8; (height * depth) as usize];
            for [y, z, rows, slices] in zero_boxes(height, depth, pitch) {
                assert!(u64::from(rows) * u64::from(slices) * u64::from(pitch) <= ZERO_TEXELS);
                for z in z..z + slices {
                    for y in y..y + rows {
                        seen[(z * height + y) as usize] += 1;
                    }
                }
            }
            assert!(seen.iter().all(|&n| n == 1), "{height} rows, {depth} slices of {pitch} bytes a row");
        }
        assert_eq!(zero_boxes(2160, 1, 30720).count(), 8);
        assert_eq!(zero_boxes(90, 128, 1280).count(), 2);
    }

    /// Every texture dimension the allocator places a render target in has
    /// a view kind, so no pooled target's clear is silently skipped; a
    /// buffer is no render target.
    #[test]
    fn every_texture_dimension_has_a_render_target_view_kind() {
        use windows::Win32::Graphics::Direct3D12::*;
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, false), Some(RtvKind::Texture1D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, true), Some(RtvKind::Texture1DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, false), Some(RtvKind::Texture2D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, true), Some(RtvKind::Texture2DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE3D, true), Some(RtvKind::Texture3D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_BUFFER, false), None);
    }

    #[test]
    fn copy_source_holds_only_compatible_layouts() {
        // Direct + compute queue compatible layouts for COPY_SOURCE, SHADER_RESOURCE, COPY_DEST.
        for layout in [0u32, 1, 7, 18, 19, 22, 24, 25, 28] {
            assert!(
                holds(layout, ACCESS_COPY_SOURCE),
                "layout {layout} must hold ACCESS_COPY_SOURCE"
            );
        }
        for layout in [0u32, 1, 6, 18, 19, 21, 24, 25, 27] {
            assert!(
                holds(layout, ACCESS_SHADER_RESOURCE),
                "layout {layout} must hold ACCESS_SHADER_RESOURCE"
            );
        }
        for layout in [0u32, 8, 18, 23, 24, 29] {
            assert!(
                holds(layout, ACCESS_COPY_DEST),
                "layout {layout} must hold ACCESS_COPY_DEST"
            );
        }
        for layout in [
            LAYOUT_UNDEFINED,
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DEPTH_STENCIL_WRITE,
            LAYOUT_DEPTH_STENCIL_READ,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_DEST,
            LAYOUT_RESOLVE_SOURCE,
            LAYOUT_RESOLVE_DEST,
            LAYOUT_DIRECT_UAV,
            21, // DIRECT_QUEUE_SHADER_RESOURCE
            LAYOUT_DIRECT_COPY_DEST,
            LAYOUT_COMPUTE_UAV,
            27, // COMPUTE_QUEUE_SHADER_RESOURCE
            29, // COMPUTE_QUEUE_COPY_DEST
        ] {
            assert!(
                !holds(layout, ACCESS_COPY_SOURCE),
                "layout {layout} must NOT hold ACCESS_COPY_SOURCE"
            );
        }
        assert!(!holds(26, ACCESS_SHADER_RESOURCE));
        assert!(!holds(28, ACCESS_SHADER_RESOURCE));
        assert!(!holds(29, ACCESS_SHADER_RESOURCE));
        assert!(!holds(25, ACCESS_COPY_DEST));
        assert!(!holds(27, ACCESS_COPY_DEST));
        assert!(!holds(28, ACCESS_COPY_DEST));
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn diagnostics_read_first_and_post_srv_bracket_handle_keep_srv_layout() {
        // Shader-read states (0x40, 0x80, 0x40|0x80) map to LAYOUT_SHADER_RESOURCE only when keep_srv=true.
        for state in [0x40u32, 0x80, 0x40 | 0x80] {
            assert_eq!(read_first_layout(state, false, true), Some(LAYOUT_SHADER_RESOURCE));
            assert_eq!(read_first_layout(state, false, false), None);
        }
        assert_eq!(read_first_layout(0x4, false, true), Some(LAYOUT_RENDER_TARGET));
        assert_eq!(read_first_layout(0x8, false, true), Some(LAYOUT_UNORDERED_ACCESS));
        assert_eq!(read_first_layout(0x8, true, true), None);
        assert_eq!(read_first_layout(0x10, true, true), Some(LAYOUT_DEPTH_STENCIL_WRITE));

        // Post-SRV bracket layout tracks exact current layout after `bracket(shown, ACCESS_SHADER_RESOURCE)`.
        assert_eq!(post_srv_bracket_layout(LAYOUT_RENDER_TARGET), LAYOUT_SHADER_RESOURCE);
        assert_eq!(post_srv_bracket_layout(LAYOUT_UNDEFINED), LAYOUT_SHADER_RESOURCE);
        assert_eq!(post_srv_bracket_layout(LAYOUT_SHADER_RESOURCE), LAYOUT_SHADER_RESOURCE);
        assert_eq!(post_srv_bracket_layout(21), 21); // DIRECT_QUEUE_SHADER_RESOURCE
        assert_eq!(post_srv_bracket_layout(27), 27); // COMPUTE_QUEUE_SHADER_RESOURCE
        assert_eq!(post_srv_bracket_layout(LAYOUT_COMMON), LAYOUT_COMMON);
        assert_eq!(post_srv_bracket_layout(24), 24); // COMPUTE_QUEUE_COMMON
    }

    #[test]
    fn multi_subresource_nonzero_mip_and_slice_layouts_require_copy_source_bracket() {
        // 3 mips x 2 array slices x 1 plane = 6 subresources.
        // subresource index = mip + slice * 3:
        // slice 0: mips 0..=2 -> indices 0, 1, 2
        // slice 1: mips 0..=2 -> indices 3, 4, 5
        let shape = [3, 2, 1];
        let entries = [
            // Transition entire texture to RENDER_TARGET (4).
            (WHOLE, LAYOUT_RENDER_TARGET),
            // Transition mip 0 of slice 0 to COPY_SOURCE (7).
            ([0, 0, 0, 0, 0, 0], LAYOUT_COPY_SOURCE),
            // Transition mip 1..=2 of slice 1 (subresources 4 and 5) to SHADER_RESOURCE (6).
            ([1, 2, 1, 1, 0, 1], LAYOUT_SHADER_RESOURCE),
            // Transition mip 2 of slice 0 (subresource 2) to UNORDERED_ACCESS (5).
            ([2, 0, 0, 0, 0, 0], LAYOUT_UNORDERED_ACCESS),
        ];

        assert!(subresource_in_range(shape, [1, 2, 1, 1, 0, 1], 4));
        assert!(subresource_in_range(shape, [1, 2, 1, 1, 0, 1], 5));
        assert!(!subresource_in_range(shape, [1, 2, 1, 1, 0, 1], 1));
        assert!(!subresource_in_range(shape, [1, 2, 1, 1, 0, 1], 3));
        assert!(!subresource_in_range(shape, WHOLE, 6));

        // Subresource 0: COPY_SOURCE -> holds ACCESS_COPY_SOURCE (no bracket needed).
        let l0 = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 0).unwrap();
        assert_eq!(l0, LAYOUT_COPY_SOURCE);
        assert!(holds(l0, ACCESS_COPY_SOURCE));

        // Subresource 1 (mip 1, slice 0): RENDER_TARGET -> requires bracket!
        let l1 = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 1).unwrap();
        assert_eq!(l1, LAYOUT_RENDER_TARGET);
        assert!(!holds(l1, ACCESS_COPY_SOURCE));

        // Subresource 2 (mip 2, slice 0): UNORDERED_ACCESS -> requires bracket!
        let l2 = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 2).unwrap();
        assert_eq!(l2, LAYOUT_UNORDERED_ACCESS);
        assert!(!holds(l2, ACCESS_COPY_SOURCE));

        // Subresource 3 (mip 0, slice 1): RENDER_TARGET -> requires bracket!
        let l3 = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 3).unwrap();
        assert_eq!(l3, LAYOUT_RENDER_TARGET);
        assert!(!holds(l3, ACCESS_COPY_SOURCE));

        // Subresources 4 & 5 (mip 1..=2, slice 1): SHADER_RESOURCE -> requires bracket!
        for sub in [4u32, 5] {
            let l = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, sub).unwrap();
            assert_eq!(l, LAYOUT_SHADER_RESOURCE);
            assert!(!holds(l, ACCESS_COPY_SOURCE));
        }

        // Out-of-range subresource fails closed with None.
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 6), None);
    }

    #[test]
    fn pending_barriers_isolates_alias_undefined_and_discard_transitions() {
        let mut pb = PendingBarriers::default();
        let mut emitted: Vec<(usize, usize)> = Vec::new();
        let tex_a = Texture {
            sync: [SYNC_RENDER_TARGET, SYNC_NONE],
            access: [ACCESS_RENDER_TARGET, ACCESS_NO_ACCESS],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_UNDEFINED],
            resource: std::ptr::without_provenance_mut(0x1000),
            sub: WHOLE,
            flags: 0,
        };
        let tex_b = Texture {
            sync: [SYNC_NONE, SYNC_RENDER_TARGET],
            access: [ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET],
            layout: [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET],
            resource: std::ptr::without_provenance_mut(0x2000), // Distinct resource pointer aliased in same poolheap
            sub: WHOLE,
            flags: BARRIER_FLAG_DISCARD,
        };
        let tex_c = Texture {
            sync: [SYNC_PIXEL_SHADING, SYNC_RENDER_TARGET],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_RENDER_TARGET],
            layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_RENDER_TARGET],
            resource: std::ptr::without_provenance_mut(0x3000),
            sub: WHOLE,
            flags: 0,
        };
        pb.push(&[], &[tex_c], |g, t| emitted.push((g.len(), t.len())));
        assert!(emitted.is_empty(), "normal transition buffers");
        pb.push(&[], &[tex_a], |g, t| emitted.push((g.len(), t.len())));
        assert_eq!(emitted, vec![(0, 1), (0, 1)], "release to UNDEFINED flushes prior & emits isolated");
        pb.push(&[], &[tex_b], |g, t| emitted.push((g.len(), t.len())));
        assert_eq!(emitted, vec![(0, 1), (0, 1), (0, 1)], "acquire from UNDEFINED/DISCARD emits isolated (never merged with release)");
        pb.flush(|g, t| emitted.push((g.len(), t.len())));
        assert_eq!(emitted.len(), 3);
    }

    #[test]
    fn planar_twin_planes_distinguishes_depth_only_stencil_only_whole_and_partial() {
        // Single-mip single-slice planar D32S8/D24S8 (`shape = [1, 1, 2]`).
        assert_eq!(planar_twin_planes([1, 1, 2], WHOLE), Some((true, true)));
        assert_eq!(planar_twin_planes([1, 1, 2], [0, 0, 0, 0, 0, 0]), Some((true, false)));
        assert_eq!(planar_twin_planes([1, 1, 2], [1, 0, 0, 0, 0, 0]), Some((false, true)));
        assert_eq!(planar_twin_planes([1, 1, 2], [2, 0, 0, 0, 0, 0]), None);
        assert_eq!(planar_twin_planes([1, 1, 2], [0, 1, 0, 1, 0, 1]), Some((true, false)));
        assert_eq!(planar_twin_planes([1, 1, 2], [0, 1, 0, 1, 1, 1]), Some((false, true)));
        assert_eq!(planar_twin_planes([1, 1, 2], [0, 1, 0, 1, 0, 2]), Some((true, true)));

        // Multi-mip planar D32S8 (`shape = [3, 2, 2]`): full plane ranges work; single subresource or partial mip rejected.
        assert_eq!(planar_twin_planes([3, 2, 2], [0, 3, 0, 2, 0, 1]), Some((true, false)));
        assert_eq!(planar_twin_planes([3, 2, 2], [0, 3, 0, 2, 1, 1]), Some((false, true)));
        assert_eq!(planar_twin_planes([3, 2, 2], [0, 3, 0, 2, 0, 2]), Some((true, true)));
        assert_eq!(planar_twin_planes([3, 2, 2], [0, 1, 0, 2, 0, 1]), None);
        assert_eq!(planar_twin_planes([3, 2, 2], [0, 0, 0, 0, 0, 0]), None);
        // Non-planar texture (`planes == 1`): only WHOLE returns Some((true, true)).
        assert_eq!(planar_twin_planes([1, 1, 1], WHOLE), Some((true, true)));
        assert_eq!(planar_twin_planes([1, 1, 1], [0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn sanitize_compute_buffer_strips_graphics_shading_sync() {
        let b = Buffer {
            sync: [SYNC_ALL_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
            resource: std::ptr::without_provenance_mut(0x4000),
            offset: 0,
            size: u64::MAX,
        };
        let sanitized = sanitize_compute_buffer(b);
        assert_eq!(sanitized.sync, [SYNC_COMPUTE_SHADING, SYNC_COPY]);
        assert_eq!(sanitized.access, [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE]);
        assert_eq!(sanitized.offset, 0);
        assert_eq!(sanitized.size, u64::MAX);
    }

    #[test]
    fn card_copy_sources_wait_for_buffer_writers_and_never_drain_everything() {
        for g in [CARD_COPY_SOURCE, CARD_COPY_SOURCE_DONE] {
            assert_eq!(g.sync[0] & SYNC_ALL, 0);
            assert_eq!(g.sync[1] & SYNC_ALL, 0);
            assert!(g.access[0] != ACCESS_COMMON && g.access[1] != ACCESS_COMMON);
        }
        assert_eq!(CARD_COPY_SOURCE.sync[1], SYNC_COPY);
        assert_eq!(CARD_COPY_SOURCE.access[1], ACCESS_COPY_SOURCE);
        assert_ne!(CARD_COPY_SOURCE.access[0] & ACCESS_UNORDERED_ACCESS, 0);
        assert_ne!(CARD_COPY_SOURCE.sync[0] & SYNC_CLEAR_UAV, 0);
        assert_eq!(CARD_COPY_SOURCE_DONE.sync, [CARD_COPY_SOURCE.sync[1], CARD_COPY_SOURCE.sync[0]]);
        assert_eq!(CARD_COPY_SOURCE_DONE.access, [CARD_COPY_SOURCE.access[1], CARD_COPY_SOURCE.access[0]]);
        // On a compute list the shading bit becomes compute shading, the rest kept.
        let c = sanitize_compute_global(CARD_COPY_SOURCE);
        assert_ne!(c.sync[0] & SYNC_COMPUTE_SHADING, 0);
        assert_eq!(c.access, CARD_COPY_SOURCE.access);
    }

    #[test]
    fn a_pooled_texture_with_unordered_access_alone_is_made_clearable() {
        const TARGET: u32 = 1;
        const DEPTH: u32 = 2;
        const UNORDERED: u32 = 4;
        const DENY_SHADER_RESOURCE: u32 = 8;
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let any = |_: u32| true;
        assert!(clearable_with(UNORDERED, R11G11B10, 1, any));
        assert!(clearable_with(UNORDERED | DENY_SHADER_RESOURCE, R11G11B10, 1, any));
        assert!(!clearable_with(TARGET | UNORDERED, R11G11B10, 1, any));
        assert!(!clearable_with(DEPTH | UNORDERED, 40, 1, any));
        assert!(!clearable_with(0, R11G11B10, 1, any));
        assert!(!clearable_with(UNORDERED, R11G11B10, 4, any));
        assert!(!clearable_with(UNORDERED, RGBA8_TYPELESS, 1, any));
        assert!(!clearable_with(UNORDERED, R11G11B10, 1, |_| false));
    }

    #[test]
    fn card_copy_scoped_barriers_target_only_source_and_constants() {
        assert!(parse_default_on_switch(None));
        assert!(parse_default_on_switch(Some("")));
        assert!(parse_default_on_switch(Some("1")));
        assert!(!parse_default_on_switch(Some("0")));
        assert!(!parse_default_on_switch(Some("off")));
        assert!(!parse_default_on_switch(Some("false")));
        assert!(!parse_default_on_switch(Some("no")));

        let src = 0x1000 as *mut core::ffi::c_void;
        let dst = 0x2000 as *mut core::ffi::c_void;

        // First copy on DIRECT (`readable == false`): only source barrier before, both after.
        let before_first = card_copy::before_copy(false, Some(src), dst, false);
        assert_eq!(before_first.as_slice().len(), 1);
        assert_eq!(before_first.as_slice()[0].resource, src);
        assert_eq!(before_first.as_slice()[0].sync, [SYNC_ALL_SHADING | SYNC_CLEAR_UAV | SYNC_COPY, SYNC_COPY]);
        assert_eq!(
            before_first.as_slice()[0].access,
            [ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST, ACCESS_COPY_SOURCE]
        );

        // Subsequent copy on DIRECT (`readable == true`): both constants and source before.
        let before_next = card_copy::before_copy(false, Some(src), dst, true);
        assert_eq!(before_next.as_slice().len(), 2);
        assert_eq!(before_next.as_slice()[0].resource, dst);
        assert_eq!(before_next.as_slice()[0].sync, [SYNC_ALL_SHADING, SYNC_COPY]);
        assert_eq!(
            before_next.as_slice()[0].access,
            [ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE, ACCESS_COPY_DEST]
        );
        assert_eq!(before_next.as_slice()[1].resource, src);

        // Compute queue uses COMPUTE_SHADING (never ALL_SHADING / DRAW) so D3D12 Debug Layer stays clean.
        let before_cs = card_copy::before_copy(true, Some(src), dst, true);
        let after_cs = card_copy::after_copy(true, Some(src), dst);
        for b in before_cs.as_slice().iter().chain(after_cs.as_slice().iter()) {
            assert_eq!(b.sync[0] & SYNC_ALL, 0);
            assert_eq!(b.sync[1] & SYNC_ALL, 0);
            assert_eq!(b.sync[0] & SYNC_ALL_SHADING, 0);
            assert_eq!(b.sync[1] & SYNC_ALL_SHADING, 0);
            assert_eq!(b.offset, 0);
            assert_eq!(b.size, u64::MAX);
        }
        assert_eq!(after_cs.as_slice().len(), 2);
        assert_eq!(after_cs.as_slice()[0].resource, dst);
        assert_eq!(after_cs.as_slice()[0].sync, [SYNC_COPY, SYNC_COMPUTE_SHADING]);
        assert_eq!(after_cs.as_slice()[1].resource, src);

        // When `source` is None (sync=false), only `constants` is transitioned.
        assert_eq!(card_copy::before_copy(false, None, dst, false).as_slice().len(), 0);
        assert_eq!(card_copy::before_copy(false, None, dst, true).as_slice().len(), 1);
        assert_eq!(card_copy::after_copy(false, None, dst).as_slice().len(), 1);
    }
}

#[cfg(test)]
mod pool_hardware_test;
