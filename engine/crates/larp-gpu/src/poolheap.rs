//! The title's alias pool on the host: its resources' host copies share
//! memory where the title has them share physical pages.
//!
//! The title's render targets, the other textures its passes write and its
//! pass-lifetime buffers lie in one reservation, the alias pool, whose
//! address pages show few physical pages: resources whose passes do not
//! overlap are given the same pages.
//! A drive as a Series S had 1,739 MiB of addresses over 360 MiB of pages.
//! A host copy of memory of its own for each resource holds what the
//! addresses come to, not what the pages do: 1,072 MiB for the 530
//! resources used in one run, 1,645 for all 644.
//!
//! Here the pool's resources are placed in one heap, and two of them
//! overlap in it only if the title has them share a physical page. That
//! restriction is what makes the title's own records enough: the title
//! takes a resource into use by a barrier from the undefined layout, with
//! the discard flag or a clear behind it for a texture, and at that barrier
//! puts every resource that shares a page with it back to undefined
//! (`crate::barriers` passes them unchanged), which is what D3D12 asks of
//! resources that share memory. Two resources the title does not have
//! share get no such barriers between them, however far apart their passes
//! are, so they never overlap here. The title's pages cannot be followed
//! page by page: it gives a resource pages that are not next to each
//! other, and a placed resource is one range of its heap. So the layer
//! packs them itself under the restriction, which came to 387 MiB for
//! those 530 resources and 476 for the 644.
//!
//! **Tiled.** A placed resource is one range of its heap, so the packing
//! above held 476-499 MB for 272 MB of the title's pages. Where the host
//! has one heap for any resource and tiled resources of the second tier,
//! the copies are reserved instead and their 64 KiB tiles mapped to the
//! heap's tiles as the title maps its pages ([`tile_layout`], [`map`]):
//! a heap tile for each of the title's pages, each copy's tiles over its
//! pages in address order. The restriction holds tile by tile: a heap tile
//! holds only members that share a page with each other. A copy larger
//! than the title's (a depth and stencil format of 8 bytes for the
//! console's 5) takes tiles past its pages wherever every member there
//! shares with it; what the host refuses to reserve (depth and stencil) is
//! placed whole in the same heap, over the pages of its own. The mappings
//! go to the graphics queue ahead of the next submission's lists
//! ([`send`]). A drive as a Series S: 389 MB for the 644 resources.
//! (upstream #5693).
//!
//! **The members** are the title's objects at addresses in the pool
//! ([`member`], at `crate::resource` `create_at_address`; [`gone`] at their
//! end). The title places the pool and creates every object of it before
//! any is used, at start-up and again at a frame reset, where it frees the
//! reservation and takes a new one.
//!
//! **The layout** of a reservation is made at the first host copy asked
//! for in it ([`texture`], [`buffer_where`]): each member's size and alignment
//! from the device, the physical pages under it from `larp_hle`
//! (`crate::regions::pool_pages`), the members packed largest first at the
//! lowest offset where everything they would overlap shares a page with
//! them, and a heap of what that comes to. A host whose heaps hold one kind
//! of resource gets a heap for targets, one for other textures and one for
//! buffers. A member made after the layout, or whose description is not
//! the one laid out, gets memory of its own as before (counted).
//!
//! A placed resource holds its heap (private data), so a layout whose
//! reservation the title freed is dropped here and its heap goes with the
//! last resource in it.
//!
//! The memory of a texture taken into use holds what the member before it
//! left: `crate::barriers` gives it zeros where the title's shaders may read
//! it unwritten.
//!
//! Sharing is for a card that has no room for a host copy each
//! (`crate::cardmem::share_pool`); with room, nothing here is used.
//!
//! Lock order: [`STATE`] is taken under a texture's own lock
//! (`crate::resource` `hosted`); a buffer's copy asks for its place with no
//! lock of `crate::shadow`'s held. Under it only the reservations' lock
//! (`crate::regions`) is taken, and `larp_hle`'s table of pages is
//! asked without waiting for it. A place is fixed per member and nothing
//! is reserved by asking: a copy made and let go unused (another thread's
//! was stored first) leaves nothing behind.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_HEAP_TIER_2,
    D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE, D3D12_TILE_MAPPING_FLAG_NONE, D3D12_TILE_REGION_SIZE,
    D3D12_TILED_RESOURCE_COORDINATE, D3D12_TILED_RESOURCES_TIER_2, D3D12_TILED_RESOURCES_TIER_3, ID3D12Heap,
    ID3D12Resource,
};

const PAGE: usize = 64 << 10;

/// A title object at an address of the pool.
struct Member {
    /// The object (several may be made at one address; the last is the
    /// member).
    object: usize,
    placement: u64,
    /// The end of its title memory.
    end: usize,
    /// Its host copy's description (a buffer's: its bytes on 64 KiB), and
    /// the formats a texture's host copy is made castable to
    /// (`crate::formatviews::casts_for`).
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

/// Where a member's host copy lies.
struct Place {
    heap: usize,
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
    /// In a layout of tiles: the heap tile of each of its tiles.
    tiles: Option<Arc<[u32]>>,
}

/// Where a host copy goes ([`texture`], [`buffer_where`]): placed in a heap at an
/// offset, or reserved with its tiles mapped to the heap's tiles named
/// ([`map`]) (upstream #5693).
pub(crate) enum Where {
    Placed(ID3D12Heap, u64),
    Tiled(ID3D12Heap, Arc<[u32]>),
}

/// A reservation's layout.
struct Layout {
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: HashMap<usize, Place>,
    /// Object-view keys (index AND generation), never host pointers or COM
    /// references. The layout and its heaps can still drop immediately.
    released: Vec<u64>,
}
// SAFETY: `ID3D12Heap` is COM free-threaded; all other fields are plain values.
unsafe impl Send for Layout {}

#[derive(Default)]
struct State {
    /// By address.
    members: BTreeMap<usize, Member>,
    layouts: Vec<Layout>,
    /// Reservations (with their placement) no heap could be made for: not
    /// tried again.
    refused: Vec<(usize, usize, u64)>,
    reset: ResetViews,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

impl State {
    /// Prunes stale `refused` entries, collects superseded layout view keys for
    /// deferred view-heap cleanup, and extracts layouts from earlier pool
    /// placements or freed reservations so callers can retire their `ID3D12Heap`
    /// references after dropping [`STATE`].
    fn take_stale(&mut self, placement: u64, live: &[(usize, usize)], frame: u64) -> Vec<Layout> {
        self.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        let mut keep = Vec::with_capacity(self.layouts.len());
        let mut stale = Vec::new();
        for mut layout in self.layouts.drain(..) {
            self.reset.add(&mut layout, placement, frame);
            if layout.placement == placement && live.contains(&layout.range) {
                keep.push(layout);
            } else {
                stale.push(layout);
            }
        }
        self.layouts = keep;
        RESET_AFTER.store(self.reset.after, Release);
        stale
    }

    /// Records expired view keys for an alias-pool member at `address` from
    /// `placement`. If its layout is still in `layouts`, appends them there for
    /// the next reset; if `take_stale` / `reclaim_stale` already extracted that
    /// superseded layout before `Resource::drop`, feeds them straight into
    /// `self.reset` and arms `RESET_AFTER`.
    fn record_released(
        &mut self,
        address: usize,
        placement: u64,
        current_placement: u64,
        frame: u64,
        keys: Vec<u64>,
    ) {
        if keys.is_empty() {
            return;
        }
        if let Some(layout) = self
            .layouts
            .iter_mut()
            .find(|l| l.placement == placement && l.places.contains_key(&address))
        {
            layout.released.extend(keys);
        } else if placement < current_placement {
            self.reset.keys.extend(keys);
            self.reset.after = self.reset.after.max(frame.saturating_add(3));
            RESET_AFTER.store(self.reset.after, Release);
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keys from superseded placements only. As in slotfree, allow three submit
/// frames for lists recorded before a reset to reach the queues. The host
/// must still drain those queues before changing any shader-visible slot.
#[derive(Default)]
struct ResetViews {
    after: u64,
    keys: HashSet<u64>,
}

impl ResetViews {
    fn add(&mut self, layout: &mut Layout, placement: u64, frame: u64) {
        if layout.placement < placement && !layout.released.is_empty() {
            self.keys.extend(layout.released.drain(..));
            // Rapid successive resets share a pass after the last one's grace period.
            self.after = self.after.max(frame.saturating_add(3));
        }
    }

    fn take(&mut self, frame: u64, (started, finished): (u64, u64)) -> Option<HashSet<u64>> {
        if self.keys.is_empty() || frame < self.after || started != finished {
            return None;
        }
        Some(std::mem::take(self).keys)
    }
}

/// Fast negative check at each submission. Only written under STATE.
static RESET_AFTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn reset_due() -> bool {
    let after = RESET_AFTER.load(Acquire);
    after != 0 && crate::frame::current() >= after
}

/// Under the submission lock after settling. Another reset may have
/// extended the wait since reset_due, so recheck while taking the keys.
pub(crate) fn reset_views() -> Option<HashSet<u64>> {
    let mut g = state();
    let keys = g.as_mut()?.reset.take(crate::frame::current(), crate::host::submissions())?;
    RESET_AFTER.store(0, Release);
    Some(keys)
}

// Since the start.
const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
/// A host copy asked for at a pool address that the layout does not have
/// (made after it), and one whose description is not the one laid out.
const LATE: usize = 3;
const UNLIKE: usize = 4;
/// The pages could not be asked without waiting; a heap was refused; a
/// placement was refused (the caller then makes the copy on its own).
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
/// A reserved copy with more tiles than laid out (or that could not hold
/// its heap): made on its own.
const MORE_TILES: usize = 8;
const COUNTS: usize = 9;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC, casts: Box<[u32]>) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    let placement = crate::regions::pool_placements();
    state().get_or_insert_with(State::default).members.insert(address, Member { object, placement, end, desc, casts });
}

/// `object` at `address` ended.
pub(crate) fn gone(object: usize, address: usize) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    let Some(member) = s.members.get(&address).filter(|m| m.object == object) else { return };
    let placement = member.placement;
    s.members.remove(&address);
    let current_placement = crate::regions::pool_placements();
    let matches = |l: &Layout| l.placement == placement && l.places.contains_key(&address);
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let track = s.layouts.iter().any(matches) || placement < current_placement;
    if !track || !*ON.get_or_init(|| crate::enabled_by_default("LARP_ALIAS_LET_GO")) {
        return;
    }
    // Resource::drop calls us just before descriptor::forget invalidates
    // the object's views. Never take the view table lock under STATE.
    drop(g);
    let keys = crate::descriptor::pool_view_keys(object);
    if !keys.is_empty()
        && let Some(s) = state().as_mut()
    {
        s.record_released(address, placement, crate::regions::pool_placements(), crate::frame::current(), keys);
    }
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, goes: placed in a heap or reserved with its tiles mapped
/// (upstream #5693). `None`: it is made with memory of its own.
pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<Where> {
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB) (upstream #5693).
pub(crate) fn buffer_where(address: usize, size: u64) -> Option<Where> {
    let found = place(address, &buffer_desc(size));
    if found.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    found
}

/// A placement the host refused: the caller made the copy on its own.
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// The private data under which a placed or tiled resource holds its heap ([`hold`]).
// {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);

/// Whether host resource `resource` was placed or mapped in a pool's heap ([`hold`]):
/// its memory is other members' too, so what it held before the title took
/// it into use again is not what it was left with.
pub(crate) fn pooled(resource: &ID3D12Resource) -> bool {
    let mut size = 0u32;
    // SAFETY: a plain query on a live object; no data is asked for, only its size.
    let asked = unsafe { resource.GetPrivateData(&KEY, &mut size, None) };
    held(&asked, size)
}

/// Whether a size query of private data ([`pooled`]) found some: the runtime
/// answers it with S_OK and the size; an answer of DXGI_ERROR_MORE_DATA (the
/// contract of a buffer too small) with a size is taken as found too, so the
/// answer does not hang on which of the two a runtime gives.
fn held(asked: &windows::core::Result<()>, size: u32) -> bool {
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_MORE_DATA;
    size != 0 && asked.as_ref().map_or_else(|e| e.code() == DXGI_ERROR_MORE_DATA, |()| true)
}

#[cfg(test)]
mod held_tests {
    use super::held;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND};

    /// A size query that found data says so by either answer, with a size; none
    /// found (DXGI_ERROR_NOT_FOUND, or no size) is not held.
    #[test]
    fn found_by_either_answer_with_a_size() {
        assert!(held(&Ok(()), 8));
        assert!(held(&Err(DXGI_ERROR_MORE_DATA.into()), 8));
        assert!(!held(&Ok(()), 0));
        assert!(!held(&Err(DXGI_ERROR_MORE_DATA.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 8));
    }
}

/// `resource`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the resource.
    match unsafe { resource.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

/// The description of a host buffer of `size` bytes, as
/// `Host::uav_buffer_from` makes it.
pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.SampleDesc.Count, a.SampleDesc.Quality, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.SampleDesc.Count, b.SampleDesc.Quality, b.Flags)
}

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<Where> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool() {
        return None;
    }
    let placement = crate::regions::pool_placements();
    let mut stale = Vec::new();
    let placed = {
        let mut g = state();
        (|| -> Option<Where> {
            let s = g.as_mut()?;
            if !s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
                // Layouts of earlier placements and freed reservations are
                // extracted and retired after dropping STATE so ID3D12Heap
                // references are never dropped synchronously under the mutex.
                let live = crate::regions::pool_ranges();
                let frame = crate::frame::current();
                stale = s.take_stale(placement, &live, frame);
                if s.refused.contains(&(range.0, range.1, placement)) {
                    return None;
                }
                match lay_out(&s.members, range, placement) {
                    Ok(layout) => s.layouts.push(layout),
                    Err(Why::Busy) => {
                        COUNT[BUSY].fetch_add(1, Relaxed);
                        return None;
                    }
                    Err(Why::NoHeap) => {
                        COUNT[NO_HEAP].fetch_add(1, Relaxed);
                        s.refused.push((range.0, range.1, placement));
                        return None;
                    }
                }
            }
            let layout = s.layouts.iter().find(|l| l.range == range && l.placement == placement)?;
            let Some(place) = layout.places.get(&address) else {
                COUNT[LATE].fetch_add(1, Relaxed);
                return None;
            };
            if !same(&place.desc, desc) {
                COUNT[UNLIKE].fetch_add(1, Relaxed);
                return None;
            }
            let heap = layout.heaps[place.heap].clone();
            Some(match &place.tiles {
                Some(tiles) => Where::Tiled(heap, tiles.clone()),
                None => Where::Placed(heap, place.offset),
            })
        })()
    };
    if !stale.is_empty() {
        crate::host::retire(stale);
    }
    placed
}

/// Retires layouts (and their `ID3D12Heap` references) from earlier pool
/// placements or freed reservations once in-flight GPU submissions finish,
/// rather than holding 387–476 MiB heaps until the next `place()`.
pub(crate) fn reclaim_stale() {
    let stale = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        if s.layouts.is_empty() && s.refused.is_empty() {
            return;
        }
        let placement = crate::regions::pool_placements();
        let live = crate::regions::pool_ranges();
        let frame = crate::frame::current();
        s.take_stale(placement, &live, frame)
    };
    if !stale.is_empty() {
        crate::host::retire(stale);
    }
}

/// The bytes a reserved texture of `desc` takes in tiles (as the host lays
/// it out in 64 KiB tiles of undefined swizzle).
fn tiled_size(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC) -> Option<u64> {
    let desc = reserved_desc(desc);
    // SAFETY: a plain query on a live device.
    let info = unsafe { host.device.GetResourceAllocationInfo(0, &[desc]) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some(info.SizeInBytes)
}

/// `desc` as a reserved resource is made: a texture in 64 KiB tiles.
pub(crate) fn reserved_desc(desc: &D3D12_RESOURCE_DESC) -> D3D12_RESOURCE_DESC {
    let mut desc = *desc;
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
        desc.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
    }
    desc.Alignment = 0;
    desc
}

/// Mappings to send ahead of the next submission's lists ([`send`]): each
/// resource, its heap, the heap's tile ranges (first, count) its tiles go
/// to in order, and its tiles.
struct Mapping {
    resource: ID3D12Resource,
    heap: ID3D12Heap,
    ranges: Vec<(u32, u32)>,
    tiles: u32,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Mapping {}

static MAPPINGS: Mutex<Vec<Mapping>> = Mutex::new(Vec::new());
static MAPPINGS_DUE: AtomicBool = AtomicBool::new(false);

/// Whether new alias-pool tile mappings are waiting to be flushed on the
/// graphics queue (`Host::tiles_wait_needed`, `Host::dispatch_copy_batch`).
pub(crate) fn has_pending() -> bool {
    MAPPINGS_DUE.load(Acquire)
}

/// The heap tiles `tiles` names, as ranges of tiles next to each other.
fn ranges(tiles: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &t in tiles {
        match out.last_mut() {
            Some((first, count)) if *first + *count == t => *count += 1,
            _ => out.push((t, 1)),
        }
    }
    out
}

/// Reserved `resource` ([`Where::Tiled`]) gets its tiles mapped to `heap`'s
/// tiles `tiles` names, on the graphics queue ahead of the next
/// submission's lists ([`send`]), and holds the heap ([`hold`]). `false`
/// where it has more tiles than laid out, or cannot hold the heap: the
/// caller lets it go and makes the copy on its own.
pub(crate) fn map(resource: &ID3D12Resource, heap: &ID3D12Heap, tiles: &[u32]) -> bool {
    let Some(host) = crate::host::host() else { return false };
    let mut count = 0u32;
    // SAFETY: a plain query on a live reserved resource; only the count is
    // asked for.
    unsafe { host.device.GetResourceTiling(resource, Some(&mut count), None, None, None, 0, std::ptr::null_mut()) };
    if count == 0 || count as usize > tiles.len() || !hold(resource, heap) {
        COUNT[MORE_TILES].fetch_add(1, Relaxed);
        return false;
    }
    let mapping = Mapping { resource: resource.clone(), heap: heap.clone(), ranges: ranges(&tiles[..count as usize]), tiles: count };
    MAPPINGS.lock().unwrap_or_else(|e| e.into_inner()).push(mapping);
    MAPPINGS_DUE.store(true, Release);
    true
}

/// The mappings made since the last submission ([`map`]), on the graphics
/// queue ahead of this one's lists (`Host::submit`, as `crate::sparse`'s):
/// new mappings, which nothing sent before reaches.
pub(crate) fn send(host: &crate::host::Host) {
    if !MAPPINGS_DUE.swap(false, Acquire) {
        return;
    }
    let mappings = std::mem::take(&mut *MAPPINGS.lock().unwrap_or_else(|e| e.into_inner()));
    if mappings.is_empty() {
        return;
    }
    host.tiles_send(false, |queue| {
        for m in &mappings {
            let first = [D3D12_TILED_RESOURCE_COORDINATE::default()];
            let size = [D3D12_TILE_REGION_SIZE { NumTiles: m.tiles, UseBox: false.into(), ..Default::default() }];
            let starts: Vec<u32> = m.ranges.iter().map(|r| r.0).collect();
            let counts: Vec<u32> = m.ranges.iter().map(|r| r.1).collect();
            // SAFETY: our queue, a live reserved resource and heap; one
            // region of every tile of the resource, from its first, in the
            // resource's tile order; ranges as many as their arrays, inside
            // the heap (laid out so).
            unsafe {
                queue.UpdateTileMappings(
                    &m.resource,
                    1,
                    Some(first.as_ptr()),
                    Some(size.as_ptr()),
                    &m.heap,
                    starts.len() as u32,
                    None,
                    Some(starts.as_ptr()),
                    Some(counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
        }
    });
    // Signal `tiles_fence` on the graphics queue after all alias-pool tile
    // mappings and record the fence value so the copy queue (`copies_behind_tiles`)
    // waits before writing into a newly mapped tiled buffer, even if `send()`
    // already flushed earlier in the same submission.
    host.alias_pool_tiles_sent();
    // Keep the reserved resources and heaps alive until in-flight GPU work
    // behind this submission finishes (`UpdateTileMappings` runs asynchronously
    // on the graphics queue).
    crate::host::retire(mappings);
}

enum Why {
    Busy,
    NoHeap,
}

/// Policy for members kept apart with memory of their own in the pack
/// (`LARP_ALIAS_OWN`: unset, `history`, DXGI format numbers comma/space
/// separated, or empty/`0`/`off`).
///
/// - Unset (`Default`): preserves LivingPrism's pairwise float/HDR alias
///   isolation (`incompatible_float_alias` / `incompatible_tiled_2d_pair`)
///   with no extra whole-format isolation.
/// - `history` (adapted from Kelvaroq `alias_pool/rules/history.rs` via
///   `sousa_alias_history.patch`): isolates `R11G11B10_FLOAT` non-depth UAV
///   multi-mip colour-history chains (`MipLevels > 1` or full-chain `MipLevels == 0`),
///   letting single-mip / RT-only `R11G11B10_FLOAT` transients alias cleanly.
/// - DXGI format numbers (e.g. `26` or `26, 10`): keeps every member of those
///   formats apart with memory of its own in the pack.
/// - Empty (`""`) / `0` / `off`: keeps no extra formats apart.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OwnPolicy {
    Default,
    Formats(Vec<i32>),
    History,
}

fn own_formats(asked: &str) -> Vec<i32> {
    asked
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter_map(|t| t.parse::<i32>().ok().filter(|&n| n > 0))
        .collect()
}

fn own_policy(asked: Option<&str>) -> OwnPolicy {
    let Some(raw) = asked else {
        // Default to narrowed R11G11B10_FLOAT multi-mip colour-history isolation
        // (verified -204 MB VRAM & spotless waterlines on RX 9070 XT).
        return OwnPolicy::History;
    };
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("history") {
        return OwnPolicy::History;
    }
    if trimmed.eq_ignore_ascii_case("default") || trimmed.eq_ignore_ascii_case("none") {
        return OwnPolicy::Default;
    }
    OwnPolicy::Formats(own_formats(trimmed))
}

fn is_colour_history(desc: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT;
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER || desc.Format != DXGI_FORMAT_R11G11B10_FLOAT {
        return false;
    }
    let has_uav = (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).0 != 0;
    let has_depth = (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL).0 != 0;
    has_uav && !has_depth && (desc.MipLevels > 1 || (desc.MipLevels == 0 && desc.Width.max(u64::from(desc.Height)) > 1))
}

fn own_member(desc: &D3D12_RESOURCE_DESC) -> bool {
    static OWN: std::sync::OnceLock<OwnPolicy> = std::sync::OnceLock::new();
    match OWN.get_or_init(|| {
        let policy = own_policy(std::env::var("LARP_ALIAS_OWN").ok().as_deref());
        match &policy {
            OwnPolicy::Default => {}
            OwnPolicy::History => {
                tracing::info!("alias pool: isolating R11G11B10_FLOAT colour-history chains (LARP_ALIAS_OWN=history)");
            }
            OwnPolicy::Formats(list) => {
                tracing::info!(formats = ?list, "alias pool: custom own-memory format list (LARP_ALIAS_OWN)");
            }
        }
        policy
    }) {
        OwnPolicy::Default => false,
        OwnPolicy::Formats(list) => list.contains(&desc.Format.0),
        OwnPolicy::History => is_colour_history(desc),
    }
}

/// Which heap a resource of `desc` goes in on a host whose heaps hold one
/// kind: targets, other textures, buffers.
fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

/// The residency priority a member would receive if committed on its own.
fn member_priority(desc: &D3D12_RESOURCE_DESC) -> Option<crate::residency::Priority> {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        Some(crate::residency::Priority::Elevated)
    } else {
        crate::residency::for_texture_flags(desc.Flags.0 as u32)
    }
}

/// Strongest residency priority among the resources backed by one alias-pool
/// heap. D3D12 requires `SetResidencyPriority` on the owning `ID3D12Heap`
/// (never on placed or reserved resources), so a heap holding any render target
/// or depth-stencil surface gets `Critical`, one holding shader-writable UAV
/// textures or pass-lifetime buffers gets `Elevated`, and a heap with only
/// read-only textures (or no members) stays at WDDM's default `NORMAL`.
fn heap_priority<'a>(members: impl IntoIterator<Item = &'a D3D12_RESOURCE_DESC>) -> Option<crate::residency::Priority> {
    use crate::residency::Priority;
    let mut best = None;
    for desc in members {
        match member_priority(desc) {
            Some(Priority::Critical) => return Some(Priority::Critical),
            Some(Priority::Elevated) => best = Some(Priority::Elevated),
            Some(Priority::Low) | None => {}
        }
    }
    best
}

/// Required alignment for a heap whose placed entries are `there`. Tiled heaps
/// include a synthetic `(0, top * PAGE, usize::MAX)` sentinel so reserved tile
/// capacity is covered without indexing past `ones`; any out-of-range sentinel
/// safely contributes `PAGE` (64 KiB tile granularity).
fn heap_alignment(there: &[(u64, u64, usize)], alignment_of: impl Fn(usize) -> Option<u64>) -> u64 {
    there
        .iter()
        .map(|p| alignment_of(p.2).unwrap_or(PAGE as u64))
        .max()
        .unwrap_or(PAGE as u64)
}

/// Whether a member in a tiled alias-pool heap must be placed whole instead of
/// created as a reserved tiled resource: depth/stencil, 1D textures, any
/// texture whose reserved tiling query failed (`!can_tile`), and 3D textures
/// below `D3D12_TILED_RESOURCES_TIER_3`.
fn must_place_whole(desc: &D3D12_RESOURCE_DESC, can_tile: bool, tier: i32) -> bool {
    !can_tile
        || desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D
        || (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL).0 != 0
        || (desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D && tier < D3D12_TILED_RESOURCES_TIER_3.0)
}

/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
fn lay_out(members: &BTreeMap<usize, Member>, range: (usize, usize), placement: u64) -> Result<Layout, Why> {
    let host = crate::host::host().ok_or(Why::NoHeap)?;
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Why::Busy)?;
    // (The pages come in address order.)
    let under = |from: usize, to: usize| {
        let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
        pages[first..].iter().take_while(move |p| p.0 < to).map(|p| p.1)
    };
    struct One {
        address: usize,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
        can_tile: bool,
        /// Console byte span and per-page sub-ranges (`larpcity/larp#1816`).
        bytes: u64,
        spans: Vec<([usize; 2], usize, usize)>,
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a structure of the size given.
    let one_heap = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    // Tiles (module comment, "Tiled"): one heap of any resource, every tile
    // of a reserved texture mapped (3D textures need the third tier).
    let tier = options.TiledResourcesTier.0;
    // Measured on Windows NVIDIA only: AMD and Wine keep the placed layout by
    // default (`LARP_ALIAS_TILED=auto`); `force` enables an explicit override.
    let tiled = use_tiled_layout(alias_tiled_mode(), one_heap, tier, host.is_amd(), crate::host::on_wine());
    let mut ones: Vec<One> = Vec::new();
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    // Each member's pages, in address order, each once.
    let mut pages_of: Vec<Vec<[usize; 2]>> = Vec::new();
    for (&address, m) in members.range(range.0..range.1) {
        // One the title gave no pages has no memory of the pool's.
        let mut its: Vec<[usize; 2]> = Vec::new();
        for page in under(address, m.end) {
            if !its.contains(&page) {
                its.push(page);
            }
        }
        if its.is_empty() {
            continue;
        }
        let (size, alignment, can_tile) = if m.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            (m.desc.Width.next_multiple_of(PAGE as u64), PAGE as u64, true)
        } else {
            // SAFETY: a plain query on a live device.
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            if info.SizeInBytes == u64::MAX || info.Alignment == 0 {
                continue;
            }
            // What it takes made castable, where the host says: no less
            // than that; and laid out in tiles, where tiles are used.
            let castable = castable_info(host, &m.desc, &m.casts);
            let in_tiles = (tiled && m.desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE1D)
                .then(|| tiled_size(host, &m.desc))
                .flatten();
            (
                info.SizeInBytes.max(castable.map_or(0, |c| c.0)).max(in_tiles.unwrap_or(0)),
                info.Alignment.max(castable.map_or(0, |c| c.1)).max(PAGE as u64),
                in_tiles.is_some() && m.desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE1D,
            )
        };
        // A member kept apart (`LARP_ALIAS_OWN`) shares no page here: memory of
        // its own in the pack (on both placed and tiled layouts).
        let apart = own_member(&m.desc);
        if !apart {
            for &page in &its {
                by_page.entry(page).or_default().push(ones.len());
            }
        }
        pages_of.push(if apart { Vec::new() } else { its });
        let first = pages.partition_point(|p| p.0 < address & !(PAGE - 1));
        let spans = pages[first..]
            .iter()
            .take_while(|p| p.0 < m.end)
            .map(|p| (p.1, address.max(p.0) - p.0, m.end.min(p.0 + PAGE) - p.0))
            .collect();
        ones.push(One {
            address,
            desc: m.desc,
            size,
            alignment,
            heap: if one_heap { 0 } else { kind(&m.desc) },
            can_tile,
            bytes: (m.end - address) as u64,
            spans,
        });
    }
    let mut shares: Vec<Vec<bool>> = vec![vec![false; ones.len()]; ones.len()];
    for there in by_page.values() {
        for &i in there {
            for &j in there {
                shares[i][j] = i != j;
            }
        }
    }
    // Issue #215 / larpcity #1816: two alias-pool members that share a console
    // physical page usually overlap on only part of their bytes, and the title
    // reads retained bytes from the non-overlapping part even across an
    // UNDEFINED barrier. Limit host overlap to each pair's common console bytes
    // scaled to host size to avoid water/edge RGB halos.
    //
    // PR #443 (issues #295 / #322): even with exact guest page overlap, the
    // shoreline RGBA32F UAV and R11G11B10_FLOAT RT+UAV have incompatible opaque
    // native layouts when only partially overlapping — keep them disjoint on
    // both the tiled (#5693) and placed packers.
    let limit_overlap = !tiled && alias_overlap_limit();
    let common_bytes = |a: &One, b: &One| -> u64 {
        let mut total = 0u64;
        for &(pa, a0, a1) in &a.spans {
            for &(pb, b0, b1) in &b.spans {
                if pa == pb && a1.min(b1) > a0.max(b0) {
                    total += (a1.min(b1) - a0.max(b0)) as u64;
                }
            }
        }
        total
    };
    let mut isolated = 0usize;
    for i in 0..ones.len() {
        for j in (i + 1)..ones.len() {
            if !shares[i][j] {
                continue;
            }
            let (a, b) = (&ones[i], &ones[j]);
            let conflict = if tiled {
                incompatible_tiled_2d_pair((&a.desc, a.bytes), (&b.desc, b.bytes), || common_bytes(a, b))
                    || incompatible_float_alias_lazy((&a.desc, a.bytes), (&b.desc, b.bytes), || common_bytes(a, b))
            } else {
                incompatible_float_alias_lazy((&a.desc, a.bytes), (&b.desc, b.bytes), || common_bytes(a, b))
            };
            if !conflict {
                continue;
            }
            shares[i][j] = false;
            shares[j][i] = false;
            if tiled {
                // Detach the smaller partner from the shared page indices.
                // Later comparisons use spans, so we can clear its pages once here.
                let smaller = if a.size <= b.size { i } else { j };
                if !pages_of[smaller].is_empty() {
                    pages_of[smaller].clear();
                    isolated += 1;
                }
            }
        }
    }
    if isolated != 0 {
        tracing::info!(isolated, "alias pool: separated partially overlapping HDR textures in the tiled heap");
    }
    let common: Vec<Vec<u64>> = if limit_overlap {
        let mut on_page: HashMap<[usize; 2], Vec<(usize, usize, usize)>> = HashMap::new();
        for (i, one) in ones.iter().enumerate() {
            for &(page, lo, hi) in &one.spans {
                on_page.entry(page).or_default().push((i, lo, hi));
            }
        }
        let mut c = vec![vec![0u64; ones.len()]; ones.len()];
        for there in on_page.values() {
            for &(i, a0, a1) in there {
                for &(j, b0, b1) in there {
                    if i != j && a1.min(b1) > a0.max(b0) {
                        c[i][j] += (a1.min(b1) - a0.max(b0)) as u64;
                    }
                }
            }
        }
        c
    } else {
        Vec::new()
    };
    let heaps_n = if one_heap { 1 } else { 3 };
    let mut tile_maps: Vec<Option<Arc<[u32]>>> = vec![None; ones.len()];
    let (offsets, placed) = if tiled {
        // Tiles (module comment, "Tiled"): what cannot be reserved (depth
        // and stencil, 1D textures, any texture whose tiled size query failed,
        // or a 3D texture under the third tier) is placed whole in the same
        // heap (upstream #5693).
        let whole: Vec<bool> = ones.iter().map(|o| must_place_whole(&o.desc, o.can_tile, tier)).collect();
        let sizes: Vec<(u64, u64)> = ones.iter().map(|o| (o.size, o.alignment)).collect();
        let (offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
        let mut placed: Vec<(u64, u64, usize)> =
            (0..ones.len()).filter(|&i| whole[i]).map(|i| (offsets[i], offsets[i] + ones[i].size, i)).collect();
        for (i, map) in maps.into_iter().enumerate() {
            tile_maps[i] = map.map(Into::into);
        }
        placed.push((0, top * PAGE as u64, usize::MAX));
        (offsets, vec![placed])
    } else if limit_overlap {
        // Multi-strategy left-edge sweeps + bidirectional shaker compaction
        // within each pair's common-byte overlap limit (never worse than
        // largest-first first-fit).
        let mut overlaps: Overlaps = HashMap::new();
        for i in 0..ones.len() {
            for j in (i + 1)..ones.len() {
                if !shares[i][j] {
                    continue;
                }
                let (a, b) = (&ones[i], &ones[j]);
                let c = common[i][j];
                if incompatible_float_alias((&a.desc, a.bytes), (&b.desc, b.bytes), c) {
                    continue;
                }
                let lim = allowed_overlap(c, a.bytes, a.size, b.bytes, b.size);
                if lim > 0 {
                    overlaps.insert((i, j), lim);
                }
            }
        }
        let mut order: Vec<usize> = (0..ones.len()).collect();
        order.sort_by_key(|&i| (std::cmp::Reverse(ones[i].size), ones[i].address));
        let specs: Vec<(u64, u64, usize)> = ones.iter().map(|o| (o.size, o.alignment, o.heap)).collect();
        let (placed, offsets) = pack_members_best(&specs, &order, &overlaps, heaps_n);
        (offsets, placed)
    } else {
        let packed: Vec<Packed> = ones
            .iter()
            .map(|o| Packed { size: o.size, alignment: o.alignment, heap: o.heap, address: o.address })
            .collect();
        pack(&packed, &shares, heaps_n)
    };
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    let mut held = 0u64;
    for (n, there) in placed.iter().enumerate() {
        let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
        let alignment = heap_alignment(there, |i| ones.get(i).map(|o| o.alignment));
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: top.next_multiple_of(alignment),
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: alignment,
            Flags: flags[n],
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: no heap for its host copies: each gets memory of its own"
            );
            return Err(Why::NoHeap);
        };
        crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        // Iterate `ones` filtered by `heap == n` rather than `there` so tiled
        // layouts (whose `placed[0]` carries a `usize::MAX` sentinel and omits
        // reserved members) never index out of bounds and still assign the
        // strongest residency priority across both whole and tiled members.
        if crate::residency::alias_pool_enabled()
            && let Some(priority) = heap_priority(ones.iter().filter(|o| o.heap == n).map(|o| &o.desc))
        {
            crate::residency::set_heap(&host.device, &heap, priority);
        }
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {n}", range.0, range.1 - range.0));
        held += desc.SizeInBytes;
        heaps.push(heap);
    }
    let own: u64 = ones.iter().map(|o| o.size).sum();
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    // The console's own footprint: the distinct physical pages the title maps under the reservation.
    let physical = pages.iter().map(|p| p.1).collect::<HashSet<_>>().len() as u64 * PAGE as u64;
    // Once a layout (a few a run): at info, as the card memory summary.
    tracing::info!(
        "alias pool: {:#x}+{:#x} laid out on the host: {} members of {} with pages under them, {} MB with memory of its \
         own each, {} MB in {} heap(s) of {} (the title's physical pages: {} MB across {} address pages), members \
         overlapping only where the title has them share a page",
        range.0,
        range.1 - range.0,
        ones.len(),
        members.range(range.0..range.1).count(),
        own >> 20,
        held >> 20,
        heaps.len(),
        if tiled { "tiles" } else { "placed resources" },
        physical >> 20,
        pages.len(),
    );
    let places = ones
        .iter()
        .zip(tile_maps)
        .enumerate()
        .map(|(i, (o, tiles))| (o.address, Place { heap: o.heap, offset: offsets[i], desc: o.desc, tiles }))
        .collect();
    Ok(Layout { range, placement, heaps, places, released: Vec::new() })
}

/// The layout of a heap of tiles for members of `sizes` (bytes, alignment),
/// the title's pages under each (`pages_of`, in address order, each once)
/// and which share a page (`shares`): each member's offset (of one placed
/// `whole`, else 0), each other one's heap tile for each of its tiles, and
/// the heap's tiles.
///
/// Every heap tile has the members on it, and a member goes on a tile only
/// if it shares a page with every member there: so two members overlap
/// only where the title has them share a page, as placed members do
/// ([`pack`]), tile by tile. A heap tile stands for each of the title's
/// pages, ordered first by the pages of the whole members, in address
/// order, so that one finds its own pages next to each other; a member in
/// tiles maps its tiles to its pages in address order. Then the whole
/// members, largest first, each at the lowest offset on its alignment
/// where every tile takes it; then the tiles a member has past its pages
/// (the host's copy larger than the title's), each at the first tile that
/// takes it, new tiles past the end where none does.
fn tile_layout(
    sizes: &[(u64, u64)],
    whole: &[bool],
    pages_of: &[Vec<[usize; 2]>],
    shares: &[Vec<bool>],
) -> (Vec<u64>, Vec<Option<Vec<u32>>>, u64) {
    let tile = PAGE as u64;
    let n = sizes.len();
    let tiles_of = |i: usize| sizes[i].0.div_ceil(tile) as usize;
    // The members in tiles over each page (a member's pages past its tiles
    // are not its).
    let mut over: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    for i in (0..n).filter(|&i| !whole[i]) {
        for &page in pages_of[i].iter().take(tiles_of(i)) {
            over.entry(page).or_default().push(i);
        }
    }
    let mut index: HashMap<[usize; 2], u32> = HashMap::new();
    let mut on: Vec<Vec<usize>> = Vec::new();
    let fits = |there: &[usize], i: usize| there.iter().all(|&j| j == i || shares[i][j]);
    // The whole members first, largest first, each at the lowest offset on
    // its alignment where every tile takes it; a page of its not given a
    // tile yet goes on the tile it lies on there (with the members over
    // it), so the members over its pages share its tiles.
    let mut offsets = vec![0u64; n];
    let mut wholes: Vec<usize> = (0..n).filter(|&i| whole[i]).collect();
    wholes.sort_by_key(|&i| (std::cmp::Reverse(sizes[i].0), i));
    let empty = Vec::new();
    for i in wholes {
        let (count, step) = (tiles_of(i), (sizes[i].1 / tile).max(1) as usize);
        let pages = &pages_of[i];
        let takes = |at: usize| {
            (0..count).all(|k| {
                let there = on.get(at + k).unwrap_or(&empty);
                let fresh = pages.get(k).filter(|p| !index.contains_key(*p));
                fits(there, i)
                    && fresh.is_none_or(|p| {
                        over.get(p).unwrap_or(&empty).iter().all(|&m| !there.contains(&m) && fits(there, m))
                    })
            })
        };
        let mut at = 0;
        while !takes(at) {
            at += step;
        }
        if on.len() < at + count {
            on.resize(at + count, Vec::new());
        }
        for k in 0..count {
            on[at + k].push(i);
            if let Some(&page) = pages.get(k)
                && !index.contains_key(&page)
            {
                index.insert(page, (at + k) as u32);
                on[at + k].extend(over.get(&page).unwrap_or(&empty));
            }
        }
        offsets[i] = at as u64 * tile;
    }
    // Every other page, in the order of their names, on the first tile
    // whose members all share a page with every member over it (a whole
    // one's past its own pages, mostly), else on a new tile.
    let mut rest: Vec<[usize; 2]> = over.keys().filter(|p| !index.contains_key(*p)).copied().collect();
    rest.sort_unstable();
    let whole_tiles = on.len();
    for page in rest {
        let members = &over[&page];
        // (Never a tile a member over it is on already: two of its own
        // tiles would be one.)
        let at = (0..whole_tiles).find(|&t| members.iter().all(|&m| !on[t].contains(&m) && fits(&on[t], m)));
        let at = at.unwrap_or_else(|| {
            on.push(Vec::new());
            on.len() - 1
        });
        index.insert(page, at as u32);
        on[at].extend(members);
    }
    // The tiles of members in tiles over their pages.
    let mut maps: Vec<Option<Vec<u32>>> = vec![None; n];
    for i in (0..n).filter(|&i| !whole[i]) {
        maps[i] = Some(pages_of[i].iter().take(tiles_of(i)).map(|p| index[p]).collect());
    }
    let takes = |on: &[Vec<usize>], t: usize, i: usize| on.get(t).is_none_or(|there| fits(there, i));
    for i in 0..n {
        let Some(map) = maps[i].as_mut() else { continue };
        let mut t = 0;
        while map.len() < tiles_of(i) {
            if t == on.len() {
                on.push(Vec::new());
            }
            if !on[t].contains(&i) && takes(&on, t, i) {
                on[t].push(i);
                map.push(t as u32);
            }
            t += 1;
        }
    }
    (offsets, maps, on.len() as u64)
}

/// A member (or its tiles of its own) as [`pack`] lays it out.
struct Packed {
    size: u64,
    alignment: u64,
    heap: usize,
    address: usize,
}

/// The offsets of `ones` in `heaps_n` heaps, and each heap's members (from,
/// to, member): largest first, each at the lowest offset (0, or the end of
/// one placed) where everything placed that it would overlap shares a page
/// with it (`shares`). Those of no bytes are left at 0, in no heap.
fn pack(ones: &[Packed], shares: &[Vec<bool>], heaps_n: usize) -> (Vec<u64>, Vec<Vec<(u64, u64, usize)>>) {
    let mut order: Vec<usize> = (0..ones.len()).filter(|&i| ones[i].size > 0).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(ones[i].size), ones[i].address));
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut ends: Vec<Vec<u64>> = vec![vec![0]; heaps_n];
    let mut offsets = vec![0u64; ones.len()];
    for &i in &order {
        let one = &ones[i];
        let there = &mut placed[one.heap];
        let at = ends[one.heap]
            .iter()
            .map(|&end| end.next_multiple_of(one.alignment))
            .find(|&at| there.iter().all(|&(from, to, j)| to <= at || from >= at + one.size || shares[i][j]))
            .unwrap_or(0);
        offsets[i] = at;
        there.push((at, at + one.size, i));
        let end = at + one.size;
        let ends = &mut ends[one.heap];
        if let Err(spot) = ends.binary_search(&end) {
            ends.insert(spot, end);
        }
    }
    (offsets, placed)
}

/// Pairwise maximum allowed host byte overlap for placed alias-pool packing.
type Overlaps = HashMap<(usize, usize), u64>;

/// Baseline largest-first first-fit packer within pairwise overlap limits,
/// kept for unit-test comparison against [`pack_members_best`].
#[cfg(test)]
fn pack_members(
    specs: &[(u64, u64, usize)],
    order: &[usize],
    overlaps: &Overlaps,
    heaps_n: usize,
) -> (Vec<Vec<(u64, u64, usize)>>, Vec<u64>) {
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut offsets = vec![0u64; specs.len()];
    let mut forbidden = Vec::new();
    for &i in order {
        let (size, alignment, heap) = specs[i];
        let align = alignment.max(1);
        let there = &mut placed[heap];
        forbidden.clear();
        for &(from, to, j) in there.iter() {
            let lim = overlaps.get(&(i.min(j), i.max(j))).copied().unwrap_or(0);
            if lim < size.min(to - from) {
                forbidden.push((from.saturating_add(lim).saturating_add(1).saturating_sub(size), to - lim));
            }
        }
        forbidden.sort_unstable();
        let mut at = 0u64;
        for &(from, to) in forbidden.iter() {
            if at < from {
                break;
            }
            if at < to {
                at = to.next_multiple_of(align);
            }
        }
        offsets[i] = at;
        there.push((at, at + size, i));
    }
    (placed, offsets)
}

#[derive(Clone, Copy)]
enum LeftEdgeTie {
    DegAsc,
    TotOvAsc,
    OvPlacedDesc,
    SizeAsc,
}

/// Compact per-heap view of member sizes, alignments, and pairwise overlap limits.
struct HeapPacker<'a> {
    global: Vec<usize>,
    sizes: Vec<u64>,
    aligns: Vec<u64>,
    adj: Vec<Vec<(usize, u64)>>,
    dense: Option<Vec<u64>>,
    overlaps: &'a Overlaps,
}

impl<'a> HeapPacker<'a> {
    fn new(specs: &[(u64, u64, usize)], heap_members: Vec<usize>, overlaps: &'a Overlaps) -> Self {
        let m = heap_members.len();
        let mut sizes = Vec::with_capacity(m);
        let mut aligns = Vec::with_capacity(m);
        let mut to_local = HashMap::with_capacity(m);
        for (local, &g) in heap_members.iter().enumerate() {
            sizes.push(specs[g].0);
            aligns.push(specs[g].1.max(1));
            to_local.insert(g, local);
        }
        let mut adj = vec![Vec::new(); m];
        let mut dense = (m <= 2048).then(|| vec![0u64; m * m]);
        for (&(gi, gj), &lim) in overlaps {
            if lim == 0 {
                continue;
            }
            if let (Some(&li), Some(&lj)) = (to_local.get(&gi), to_local.get(&gj))
                && li != lj
            {
                adj[li].push((lj, lim));
                adj[lj].push((li, lim));
                if let Some(mat) = dense.as_mut() {
                    mat[li * m + lj] = lim;
                    mat[lj * m + li] = lim;
                }
            }
        }
        Self { global: heap_members, sizes, aligns, adj, dense, overlaps }
    }

    #[inline]
    fn limit(&self, li: usize, lj: usize) -> u64 {
        if let Some(mat) = &self.dense {
            mat[li * self.sizes.len() + lj]
        } else {
            let (gi, gj) = (self.global[li], self.global[lj]);
            self.overlaps.get(&(gi.min(gj), gi.max(gj))).copied().unwrap_or(0)
        }
    }

    /// Pack a given sequence of local indices onto an existing placement list using lowest aligned first-fit.
    fn pack_into(&self, seq: &[usize], placed: &mut Vec<(u64, u64, usize)>, forbidden: &mut Vec<(u64, u64)>) -> u64 {
        let mut max_end = placed.iter().map(|p| p.1).max().unwrap_or(0);
        for &li in seq {
            let size = self.sizes[li];
            let align = self.aligns[li];
            forbidden.clear();
            for &(from, to, lj) in placed.iter() {
                let lim = self.limit(li, lj);
                if lim < size.min(to - from) {
                    forbidden.push((from.saturating_add(lim).saturating_add(1).saturating_sub(size), to - lim));
                }
            }
            forbidden.sort_unstable();
            let mut at = 0u64;
            for &(from, to) in forbidden.iter() {
                if at < from {
                    break;
                }
                if at < to {
                    at = to.next_multiple_of(align);
                }
            }
            let end = at + size;
            placed.push((at, end, li));
            max_end = max_end.max(end);
        }
        max_end
    }

    /// Left-edge sweep: at each step, place the unplaced member with the lowest currently valid offset,
    /// breaking ties according to `tie`.
    fn left_edge(&self, subset: &[usize], tie: LeftEdgeTie) -> (u64, Vec<(u64, u64, usize)>) {
        let m = self.sizes.len();
        let k = subset.len();
        let mut rem: Vec<usize> = subset.to_vec();
        let mut in_rem = vec![false; m];
        for &li in &rem {
            in_rem[li] = true;
        }
        let mut forb: Vec<Vec<(u64, u64)>> = vec![Vec::new(); m];
        let mut low = vec![0u64; m];
        let mut ov_placed = vec![0u64; m];
        let deg: Vec<usize> = self.adj.iter().map(Vec::len).collect();
        let tot_ov: Vec<u64> = self.adj.iter().map(|v| v.iter().map(|&(_, lim)| lim).sum()).collect();
        let mut placed = Vec::with_capacity(k);
        let mut max_end = 0u64;

        let compute_low = |fs: &mut Vec<(u64, u64)>, align: u64| -> u64 {
            if fs.is_empty() {
                return 0;
            }
            fs.sort_unstable();
            let mut write = 0usize;
            for read in 0..fs.len() {
                let (f0, f1) = fs[read];
                if write > 0 && f0 <= fs[write - 1].1 {
                    fs[write - 1].1 = fs[write - 1].1.max(f1);
                } else {
                    fs[write] = (f0, f1);
                    write += 1;
                }
            }
            fs.truncate(write);
            let mut at = 0u64;
            for &(f0, f1) in fs.iter() {
                if at < f0 {
                    break;
                }
                if at < f1 {
                    at = f1.next_multiple_of(align);
                }
            }
            at
        };

        while !rem.is_empty() {
            let best_pos = (0..rem.len())
                .min_by_key(|&pos| {
                    let li = rem[pos];
                    let lo = low[li];
                    let sz = self.sizes[li];
                    match tie {
                        LeftEdgeTie::DegAsc => (lo, deg[li] as u64, u64::MAX - sz, li),
                        LeftEdgeTie::TotOvAsc => (lo, tot_ov[li], u64::MAX - sz, li),
                        LeftEdgeTie::OvPlacedDesc => (lo, u64::MAX - ov_placed[li], u64::MAX - sz, li),
                        LeftEdgeTie::SizeAsc => (lo, sz, 0, li),
                    }
                })
                .unwrap();
            let li = rem.swap_remove(best_pos);
            in_rem[li] = false;
            let at = low[li];
            let si = self.sizes[li];
            let to = at + si;
            placed.push((at, to, li));
            max_end = max_end.max(to);

            for &(lj, lim) in &self.adj[li] {
                if in_rem[lj] {
                    ov_placed[lj] = ov_placed[lj].saturating_add(lim);
                }
            }
            for &lj in &rem {
                let sj = self.sizes[lj];
                let lim = self.limit(li, lj);
                if lim < si.min(sj) {
                    let f0 = at.saturating_add(lim).saturating_add(1).saturating_sub(sj);
                    let f1 = to - lim;
                    forb[lj].push((f0, f1));
                    if f0 <= low[lj] && low[lj] < f1 {
                        low[lj] = compute_low(&mut forb[lj], self.aligns[lj]);
                    }
                }
            }
        }
        (max_end, placed)
    }

    /// Bidirectional compaction: flip the layout around its high-water mark and re-pack left-to-right.
    fn shaker_compact(&self, mut cur: Vec<(u64, u64, usize)>, mut best_end: u64) -> (u64, Vec<(u64, u64, usize)>) {
        let mut order = Vec::with_capacity(cur.len());
        let mut candidate = Vec::with_capacity(cur.len());
        let mut forbidden = Vec::with_capacity(cur.len());
        for _ in 0..6 {
            order.clear();
            cur.sort_unstable_by_key(|&(_, to, li)| (best_end.saturating_sub(to), std::cmp::Reverse(self.sizes[li]), li));
            order.extend(cur.iter().map(|&(_, _, li)| li));
            candidate.clear();
            let e1 = self.pack_into(&order, &mut candidate, &mut forbidden);
            if e1 < best_end {
                best_end = e1;
                std::mem::swap(&mut cur, &mut candidate);
            } else {
                order.clear();
                candidate.sort_unstable_by_key(|&(_, to, li)| (e1.saturating_sub(to), std::cmp::Reverse(self.sizes[li]), li));
                order.extend(candidate.iter().map(|&(_, _, li)| li));
                let mut back = Vec::with_capacity(cur.len());
                let e2 = self.pack_into(&order, &mut back, &mut forbidden);
                if e2 < best_end {
                    best_end = e2;
                    cur = back;
                } else {
                    break;
                }
            }
        }
        (best_end, cur)
    }
}

/// Pack each heap using deterministic left-edge sweeps with bidirectional compaction,
/// keeping the tightest layout (and never worse than largest-first first-fit).
fn pack_members_best(
    specs: &[(u64, u64, usize)],
    order: &[usize],
    overlaps: &Overlaps,
    heaps_n: usize,
) -> (Vec<Vec<(u64, u64, usize)>>, Vec<u64>) {
    let mut by_heap: Vec<Vec<usize>> = vec![Vec::new(); heaps_n];
    for &i in order {
        by_heap[specs[i].2].push(i);
    }
    let mut placed_all: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut offsets = vec![0u64; specs.len()];

    for (h, heap_members) in by_heap.into_iter().enumerate() {
        if heap_members.is_empty() {
            continue;
        }
        let packer = HeapPacker::new(specs, heap_members, overlaps);
        let m = packer.sizes.len();
        let all_seq: Vec<usize> = (0..m).collect();
        let mut shared = Vec::with_capacity(m);
        let mut isolated = Vec::new();
        for li in 0..m {
            if packer.adj[li].is_empty() {
                isolated.push(li);
            } else {
                shared.push(li);
            }
        }

        // Baseline: original largest-first first-fit over all members in this heap.
        let mut forbidden = Vec::with_capacity(m);
        let mut best_placed = Vec::with_capacity(m);
        let mut best_end = packer.pack_into(&all_seq, &mut best_placed, &mut forbidden);

        if !shared.is_empty() {
            let mut best_shared_end = u64::MAX;
            let mut best_shared = Vec::new();
            for tie in [LeftEdgeTie::DegAsc, LeftEdgeTie::TotOvAsc, LeftEdgeTie::OvPlacedDesc, LeftEdgeTie::SizeAsc] {
                let (e, p) = packer.left_edge(&shared, tie);
                let (e, p) = packer.shaker_compact(p, e);
                if best_shared.is_empty() || e < best_shared_end {
                    best_shared_end = e;
                    best_shared = p;
                }
            }
            // Also try shaker compaction on largest-first over `shared`.
            let mut lf_shared = Vec::with_capacity(shared.len());
            let lf_e = packer.pack_into(&shared, &mut lf_shared, &mut forbidden);
            let (lf_e, lf_shared) = packer.shaker_compact(lf_shared, lf_e);
            if lf_e < best_shared_end {
                best_shared = lf_shared;
            }
            let total_end = packer.pack_into(&isolated, &mut best_shared, &mut forbidden);
            if total_end < best_end {
                best_end = total_end;
                best_placed = best_shared;
            }
        }

        let _ = best_end;
        let out = &mut placed_all[h];
        out.reserve(best_placed.len());
        for (from, to, li) in best_placed {
            let g = packer.global[li];
            offsets[g] = from;
            out.push((from, to, g));
        }
    }

    (placed_all, offsets)
}

/// The size and alignment of a texture of `desc` made castable to `casts`,
/// where there are any and the host has the call that says.
fn castable_info(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description, its one list of `count` formats.
    let info = unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}): {members} title objects in it now; layouts made {}, the last \
         of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies placed in a heap since the start: \
         {} textures, {} buffers; made with memory of their own: {} not in the layout (made after it), {} of another \
         description than laid out, {} whose placement the host refused, {} with more tiles than laid out (each \
         expected 0); layouts put off because the pages' table was busy {}, heaps refused {}",
        u8::from(crate::cardmem::share_pool()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[MORE_TILES],
        c[BUSY],
        c[NO_HEAP],
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AliasTiledMode {
    Off,
    Auto,
    Force,
}

fn parse_alias_tiled(value: Option<&std::ffi::OsStr>) -> AliasTiledMode {
    let Some(raw) = value.and_then(|v| v.to_str()).map(str::trim) else {
        return AliasTiledMode::Auto;
    };
    if raw == "0"
        || raw.eq_ignore_ascii_case("off")
        || raw.eq_ignore_ascii_case("false")
        || raw.eq_ignore_ascii_case("no")
    {
        AliasTiledMode::Off
    } else if raw.eq_ignore_ascii_case("force") {
        AliasTiledMode::Force
    } else {
        AliasTiledMode::Auto
    }
}

fn use_tiled_layout(mode: AliasTiledMode, one_heap: bool, tier: i32, is_amd: bool, on_wine: bool) -> bool {
    if !one_heap || tier < D3D12_TILED_RESOURCES_TIER_2.0 {
        return false;
    }
    match mode {
        AliasTiledMode::Off => false,
        AliasTiledMode::Auto => !is_amd && !on_wine,
        AliasTiledMode::Force => true,
    }
}

/// Whether the alias pool uses 64 KiB reserved/tiled resources (`#5693`) on
/// supported GPUs (`LARP_ALIAS_TILED`: default `auto` = `!is_amd && !on_wine`,
/// `0`/`off`/`false`/`no` disables, `force` overrides the AMD/Wine gate).
fn alias_tiled_mode() -> AliasTiledMode {
    static MODE: std::sync::OnceLock<AliasTiledMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_alias_tiled(std::env::var_os("LARP_ALIAS_TILED").as_deref());
        match mode {
            AliasTiledMode::Off => {
                tracing::info!("alias pool: tiled layout disabled (LARP_ALIAS_TILED=0); using placed heaps");
            }
            AliasTiledMode::Force => {
                tracing::info!("alias pool: tiled layout forced (LARP_ALIAS_TILED=force)");
            }
            AliasTiledMode::Auto => {}
        }
        mode
    })
}

/// Whether alias-pool host overlaps are bounded to each pair's common console bytes
/// (`LARP_ALIAS_OVERLAP_LIMIT`: unset or anything but `0` is on; issue #215 / larpcity #1816).
fn alias_overlap_limit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_ALIAS_OVERLAP_LIMIT")
            .is_none_or(|v| v.to_str().map(str::trim) != Some("0"));
        tracing::info!(on, "alias pool: common-byte overlap limit (LARP_ALIAS_OVERLAP_LIMIT)");
        on
    })
}

/// Quick format/dimension/flag check for the shoreline RGBA32F UAV and
/// Whether `d` is a 2D `R11G11B10_FLOAT` texture with both render-target and
/// unordered-access flags (`Ravana@74e3ae83`): on D3D12 these packed-float
/// targets use opaque native tiling/compression layouts whose cross-format or
/// partial aliases cause store-door / shoreline / water stippling on both AMD
/// and NVIDIA.
fn is_r11g11b10_rt_uav(d: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT;
    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.Format == DXGI_FORMAT_R11G11B10_FLOAT
        && d.Flags.contains(
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )
}

/// Any 2D `R11G11B10_FLOAT` texture with `ALLOW_RENDER_TARGET | ALLOW_UNORDERED_ACCESS`
/// refuses cross-format or partial overlap (`a.Format != b.Format || common < bytes_a || common < bytes_b`)
/// on both placed and tiled alias-pool paths (`Ravana@74e3ae83`, fixing store-door /
/// shoreline / water stippling on AMD & NVIDIA).
fn incompatible_float_alias(
    (a, bytes_a): (&D3D12_RESOURCE_DESC, u64),
    (b, bytes_b): (&D3D12_RESOURCE_DESC, u64),
    common: u64,
) -> bool {
    if is_r11g11b10_rt_uav(a) || is_r11g11b10_rt_uav(b) {
        return a.Format != b.Format || common < bytes_a || common < bytes_b;
    }
    false
}

/// Lazy variant of [`incompatible_float_alias`] that avoids scanning shared page
/// spans when neither descriptor is a 2D `R11G11B10_FLOAT` RT+UAV texture or
/// when formats/sizes already decide the conflict.
fn incompatible_float_alias_lazy(
    (a, bytes_a): (&D3D12_RESOURCE_DESC, u64),
    (b, bytes_b): (&D3D12_RESOURCE_DESC, u64),
    common: impl FnOnce() -> u64,
) -> bool {
    if !(is_r11g11b10_rt_uav(a) || is_r11g11b10_rt_uav(b)) {
        return false;
    }
    if a.Format != b.Format || bytes_a != bytes_b {
        return true;
    }
    let c = common();
    c < bytes_a || c < bytes_b
}

/// Cross-format HDR writes through partially shared tiles can leave bright
/// fringes on foliage and water (#729). Check the descriptors before walking
/// the page spans. Only equal-sized allocations can fully overlap.
fn incompatible_tiled_2d_pair(
    (a, bytes_a): (&D3D12_RESOURCE_DESC, u64),
    (b, bytes_b): (&D3D12_RESOURCE_DESC, u64),
    common: impl FnOnce() -> u64,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
    };
    if a.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || b.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
        return false;
    }
    if a.Format == b.Format {
        return false;
    }
    let rw = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    let is_hdr_float_rw = |d: &D3D12_RESOURCE_DESC| {
        (d.Flags & rw).0 != 0
            && matches!(
                d.Format,
                DXGI_FORMAT_R11G11B10_FLOAT
                    | DXGI_FORMAT_R16G16B16A16_FLOAT
                    | DXGI_FORMAT_R32G32B32A32_FLOAT
            )
    };
    is_hdr_float_rw(a) && is_hdr_float_rw(b) && (bytes_a != bytes_b || common() < bytes_a)
}

/// Maximum host byte overlap allowed between two alias-pool members that share `common`
/// console bytes, scaled to the smaller of each member's host size fraction.
fn allowed_overlap(common: u64, bytes_a: u64, size_a: u64, bytes_b: u64, size_b: u64) -> u64 {
    let scaled = |bytes: u64, size: u64| {
        (common.min(bytes) as u128 * size as u128 / bytes.max(1) as u128) as u64
    };
    scaled(bytes_a, size_a).min(scaled(bytes_b, size_b))
}

#[cfg(test)]
mod reset_tests {
    use super::*;

    fn layout(placement: u64, key: u64) -> Layout {
        Layout {
            range: (0, PAGE),
            placement,
            heaps: Vec::new(),
            places: HashMap::new(),
            released: vec![key],
        }
    }

    #[test]
    fn reset_views_require_both_recording_grace_and_completed_submissions() {
        let mut reset = ResetViews::default();
        reset.add(&mut layout(1, 42), 2, 10);
        assert!(reset.take(12, (50, 50)).is_none());
        assert!(reset.take(13, (60, 59)).is_none());
        assert_eq!(reset.take(14, (60, 60)), Some(HashSet::from([42])));
        assert!(reset.take(15, (61, 61)).is_none());
    }

    #[test]
    fn reset_views_ignore_current_ranges_and_wait_for_the_latest_reset() {
        let mut reset = ResetViews::default();
        let mut active = layout(2, 22);
        reset.add(&mut active, 2, 10);
        assert!(reset.keys.is_empty());
        assert_eq!(active.released, [22]);
        reset.add(&mut layout(1, 11), 2, 10);
        reset.add(&mut active, 3, 12);
        assert!(reset.take(14, (60, 60)).is_none());
        assert_eq!(reset.take(15, (60, 60)), Some(HashSet::from([11, 22])));
    }

    #[test]
    fn stale_gone_keys_enter_reset_views_after_take_stale_removes_old_layout() {
        let mut places = HashMap::new();
        places.insert(
            0x1000,
            Place { heap: 0, offset: 0, desc: buffer_desc(PAGE as u64), tiles: None },
        );
        let mut s = State {
            members: BTreeMap::new(),
            layouts: vec![Layout {
                range: (0x1000, 0x2000),
                placement: 1,
                heaps: Vec::new(),
                places,
                released: Vec::new(),
            }],
            refused: Vec::new(),
            reset: ResetViews::default(),
        };
        // Simulate `reclaim_stale()` / `take_stale()` extracting the old layout
        // after a frame reset (placement 1 -> 2) before `Resource::drop` runs.
        let stale = s.take_stale(2, &[(0x2000, 0x3000)], 10);
        assert_eq!(stale.len(), 1);
        assert!(s.layouts.is_empty());
        assert!(s.reset.keys.is_empty());

        // Stale member's `gone()` keys must still land in `s.reset` with grace period.
        s.record_released(0x1000, 1, 2, 11, vec![77, 88]);
        assert!(s.reset.take(13, (10, 10)).is_none());
        assert_eq!(s.reset.take(14, (10, 10)), Some(HashSet::from([77, 88])));

        // Current-placement member without a layout does not enter `s.reset`.
        s.record_released(0x2000, 2, 2, 15, vec![99]);
        assert!(s.reset.keys.is_empty());
    }
}

#[cfg(test)]
mod overlap_tests {
    use super::*;
    use crate::residency::Priority;
    use std::ffi::OsStr;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAGS, D3D12_TILED_RESOURCES_TIER_1,
    };

    #[test]
    fn allowed_overlap_scales_common_console_bytes_to_host_size() {
        assert_eq!(allowed_overlap(1 << 20, 4 << 20, 4 << 20, 2 << 20, 3 << 20), 1 << 20);
        assert_eq!(allowed_overlap(0, 4 << 20, 4 << 20, 2 << 20, 2 << 20), 0);
        assert_eq!(allowed_overlap(2 << 20, 4 << 20, 4 << 20, 2 << 20, 2 << 20), 2 << 20);
    }

    #[test]
    fn shoreline_float_views_cannot_share_a_partial_allocation() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_FLAG_NONE,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        };
        let storage = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let target = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_R11G11B10_FLOAT,
            Flags: storage.Flags | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..storage
        };
        let full = 4 << 20;
        let part = 960 << 10;
        assert!(incompatible_float_alias((&storage, full), (&target, part), part));
        assert!(incompatible_float_alias((&target, part), (&storage, full), part));
        // Cross-format overlap with a 2D R11G11B10_FLOAT RT+UAV is refused even on full overlap.
        assert!(incompatible_float_alias((&storage, full), (&target, full), full));
        assert!(incompatible_float_alias_lazy((&storage, full), (&target, full), || {
            panic!("cross-format must short-circuit before scanning pages")
        }));
        assert!(incompatible_tiled_2d_pair((&storage, full), (&target, part), || part));
        assert!(!incompatible_tiled_2d_pair((&storage, full), (&target, full), || full));
        let mask = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R8_UNORM, ..target };
        assert!(!incompatible_float_alias((&storage, full), (&mask, part), part));
        // Even a non-HDR cross-format partner (e.g. R8_UNORM) is isolated from R11G11B10_FLOAT RT+UAV.
        assert!(incompatible_float_alias((&target, full), (&mask, full), full));
        assert!(incompatible_float_alias((&target, full), (&mask, part), part));
        // Same-format R11G11B10_FLOAT RT+UAV allows full overlap, refuses partial overlap.
        assert!(!incompatible_float_alias((&target, full), (&target, full), full));
        assert!(!incompatible_float_alias_lazy((&target, full), (&target, full), || full));
        assert!(incompatible_float_alias((&target, full), (&target, part), part));
        assert!(incompatible_float_alias((&target, full), (&target, full), part));
        assert!(incompatible_float_alias_lazy((&target, full), (&target, full), || part));
        let sampled = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..target };
        assert!(!incompatible_float_alias((&storage, full), (&sampled, part), part));
        let rt_only = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..target };
        assert!(!incompatible_float_alias((&storage, full), (&rt_only, part), part));
        let volume = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..target };
        assert!(!incompatible_float_alias((&storage, full), (&volume, part), part));
    }

    #[test]
    fn tiled_hdr_float_cross_format_pairs_cannot_partially_alias() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let hdr16 = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let hdr11 = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_R11G11B10_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..hdr16
        };
        let hdr32 = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..hdr16
        };
        let full = 4 << 20;
        let part = 1 << 20;
        assert!(incompatible_tiled_2d_pair((&hdr16, full), (&hdr11, part), || panic!("unequal sizes")));
        assert!(incompatible_tiled_2d_pair((&hdr11, part), (&hdr16, full), || part));
        assert!(incompatible_tiled_2d_pair((&hdr32, full), (&hdr16, part), || part));
        assert!(incompatible_tiled_2d_pair((&hdr32, full), (&hdr11, full), || part));
        assert!(!incompatible_tiled_2d_pair((&hdr16, full), (&hdr11, full), || full));
        assert!(!incompatible_tiled_2d_pair((&hdr16, full), (&hdr16, part), || part));
        let r8 = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ..hdr11 };
        let sampled = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..hdr11 };
        let volume = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..hdr11 };
        for other in [r8, sampled, volume] {
            assert!(!incompatible_tiled_2d_pair((&hdr16, full), (&other, full), || panic!("unneeded page scan")));
        }
        assert!(!incompatible_float_alias((&hdr16, full), (&hdr11, part), part));
    }

    #[test]
    fn detached_tiled_partner_gets_disjoint_tiles_when_shares_cleared() {
        let p = PAGE as u64;
        let sizes = [(4 * p, p), (2 * p, p)];
        let whole = [false, false];
        let pages_of = vec![vec![[0, 0], [0, 1], [0, 2], [0, 3]], Vec::new()];
        let shares = vec![vec![false; 2]; 2];
        let (_offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
        let a = maps[0].as_ref().unwrap();
        let b = maps[1].as_ref().unwrap();
        assert_eq!(a.len(), 4);
        assert_eq!(b.len(), 2);
        assert!(b.iter().all(|t| !a.contains(t)), "incompatible pair must not share tiles: {a:?} vs {b:?}");
        assert_eq!(top, 6);
    }

    fn tex_desc(flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Flags: flags,
            ..Default::default()
        }
    }

    #[test]
    fn alias_pool_heap_priority_matches_strongest_placed_member() {
        let ro_tex = tex_desc(D3D12_RESOURCE_FLAG_NONE);
        let uav_tex = tex_desc(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let rt_tex = tex_desc(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let ds_tex = tex_desc(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let buf = buffer_desc(64 << 10);

        // Empty or read-only-only heap stays at WDDM default NORMAL.
        assert_eq!(heap_priority(std::iter::empty()), None);
        assert_eq!(heap_priority([&ro_tex]), None);

        // Tier-1 non-RT/DS texture heap with UAV, or Tier-1 buffer heap -> Elevated.
        assert_eq!(heap_priority([&ro_tex, &uav_tex]), Some(Priority::Elevated));
        assert_eq!(heap_priority([&buf]), Some(Priority::Elevated));
        assert_eq!(heap_priority([&ro_tex, &buf, &uav_tex]), Some(Priority::Elevated));

        // Any RT or DS member (Tier-1 RT/DS heap or Tier-2 shared single heap) -> Critical.
        assert_eq!(heap_priority([&rt_tex]), Some(Priority::Critical));
        assert_eq!(heap_priority([&ds_tex]), Some(Priority::Critical));
        assert_eq!(heap_priority([&ro_tex, &buf, &uav_tex, &rt_tex]), Some(Priority::Critical));
        assert_eq!(heap_priority([&buf, &ds_tex, &ro_tex]), Some(Priority::Critical));
    }

    #[test]
    fn tiled_mode_disabled_on_amd_and_wine_even_with_tier2() {
        assert_eq!(parse_alias_tiled(None), AliasTiledMode::Auto);
        assert_eq!(parse_alias_tiled(Some(OsStr::new("auto"))), AliasTiledMode::Auto);
        assert_eq!(parse_alias_tiled(Some(OsStr::new("1"))), AliasTiledMode::Auto);
        assert_eq!(parse_alias_tiled(Some(OsStr::new("0"))), AliasTiledMode::Off);
        assert_eq!(parse_alias_tiled(Some(OsStr::new("off"))), AliasTiledMode::Off);
        assert_eq!(parse_alias_tiled(Some(OsStr::new("FALSE"))), AliasTiledMode::Off);
        assert_eq!(parse_alias_tiled(Some(OsStr::new("no"))), AliasTiledMode::Off);
        assert_eq!(parse_alias_tiled(Some(OsStr::new("force"))), AliasTiledMode::Force);
        assert_eq!(parse_alias_tiled(Some(OsStr::new("FORCE"))), AliasTiledMode::Force);

        let tier1 = D3D12_TILED_RESOURCES_TIER_1.0;
        let tier2 = D3D12_TILED_RESOURCES_TIER_2.0;
        let tier3 = D3D12_TILED_RESOURCES_TIER_3.0;

        // AMD and Wine stay on placed heaps even with ResourceHeapTier 2 + TiledResourcesTier 2/3.
        assert!(!use_tiled_layout(AliasTiledMode::Auto, true, tier2, true, false));
        assert!(!use_tiled_layout(AliasTiledMode::Auto, true, tier3, true, false));
        assert!(!use_tiled_layout(AliasTiledMode::Auto, true, tier2, false, true));
        assert!(!use_tiled_layout(AliasTiledMode::Auto, true, tier3, true, true));

        // Native Windows non-AMD with Tier 2+ uses tiled layout.
        assert!(use_tiled_layout(AliasTiledMode::Auto, true, tier2, false, false));
        assert!(use_tiled_layout(AliasTiledMode::Auto, true, tier3, false, false));

        // Tier-1 heap or Tier-1 tiled hardware never uses tiled layout.
        assert!(!use_tiled_layout(AliasTiledMode::Auto, false, tier3, false, false));
        assert!(!use_tiled_layout(AliasTiledMode::Auto, true, tier1, false, false));

        // Explicit `0`/`off` disables everywhere; `force` overrides AMD/Wine but still respects hardware tier.
        assert!(!use_tiled_layout(AliasTiledMode::Off, true, tier3, false, false));
        assert!(use_tiled_layout(AliasTiledMode::Force, true, tier2, true, true));
        assert!(!use_tiled_layout(AliasTiledMode::Force, true, tier1, false, false));
        assert!(!use_tiled_layout(AliasTiledMode::Force, false, tier2, false, false));
    }

    #[test]
    fn heap_priority_handles_tiled_sentinel_without_panicking() {
        let rt_tex = tex_desc(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let uav_tex = tex_desc(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let ds_tex = tex_desc(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let members = [
            (0usize, uav_tex, PAGE as u64),
            (0usize, rt_tex, PAGE as u64),
            (0usize, ds_tex, 4 << 20),
        ];

        // Case 1: tiled-only heap whose `placed[0]` contains ONLY the `usize::MAX` sentinel.
        let sentinel_only = [(0u64, 16 * PAGE as u64, usize::MAX)];
        assert_eq!(heap_alignment(&sentinel_only, |i| members.get(i).map(|m| m.2)), PAGE as u64);
        assert_eq!(
            heap_priority(members[..2].iter().filter(|m| m.0 == 0).map(|m| &m.1)),
            Some(Priority::Critical)
        );
        assert_eq!(
            heap_priority(members[..1].iter().filter(|m| m.0 == 0).map(|m| &m.1)),
            Some(Priority::Elevated)
        );

        // Case 2: mixed heap with a whole depth member (4 MiB alignment) + tiled sentinel.
        let with_whole = [(0u64, 4 << 20, 2usize), (0u64, 64 * PAGE as u64, usize::MAX)];
        assert_eq!(heap_alignment(&with_whole, |i| members.get(i).map(|m| m.2)), 4 << 20);
        assert_eq!(
            heap_priority(members.iter().filter(|m| m.0 == 0).map(|m| &m.1)),
            Some(Priority::Critical)
        );
    }

    #[test]
    fn reclaim_stale_extracts_old_placements_and_freed_ranges_while_keeping_live_layouts() {
        fn assert_send<T: Send + 'static>() {}
        assert_send::<Vec<Layout>>();

        let mk = |range: (usize, usize), placement: u64, released: Vec<u64>| Layout {
            range,
            placement,
            heaps: Vec::new(),
            places: HashMap::new(),
            released,
        };
        let mut s = State {
            members: BTreeMap::new(),
            layouts: vec![
                mk((0x1000, 0x2000), 1, vec![101]), // stale placement
                mk((0x2000, 0x3000), 2, vec![202]), // live range + current placement (keep)
                mk((0x3000, 0x4000), 2, vec![303]), // freed range + current placement (stale)
                mk((0x4000, 0x5000), 2, Vec::new()), // live range + current placement (keep)
            ],
            refused: vec![
                (0x1000, 0x2000, 1), // stale placement
                (0x2000, 0x3000, 2), // live + current (keep)
                (0x3000, 0x4000, 2), // freed range
            ],
            reset: ResetViews::default(),
        };
        let live = [(0x2000, 0x3000), (0x4000, 0x5000)];
        let stale = s.take_stale(2, &live, 10);

        let kept_keys: Vec<_> = s.layouts.iter().map(|l| (l.range, l.placement)).collect();
        let stale_keys: Vec<_> = stale.iter().map(|l| (l.range, l.placement)).collect();
        assert_eq!(kept_keys, [((0x2000, 0x3000), 2), ((0x4000, 0x5000), 2)]);
        assert_eq!(stale_keys, [((0x1000, 0x2000), 1), ((0x3000, 0x4000), 2)]);
        assert_eq!(s.refused, [(0x2000, 0x3000, 2)]);
        // Only the superseded placement's released view keys enter ResetViews.
        assert_eq!(s.reset.take(13, (5, 5)), Some(HashSet::from([101])));
        // Current live layout kept its released keys untouched.
        assert_eq!(s.layouts[0].released, [202]);

        // A second pass with unchanged placement/ranges extracts nothing.
        assert!(s.take_stale(2, &live, 14).is_empty());
    }

    #[test]
    fn pack_members_best_respects_limits_and_never_regresses() {
        let mut seed = 0xfeed_face_cafe_beefu64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let n = 64;
        let mut specs = Vec::new();
        let mut overlaps = Overlaps::new();
        for i in 0..n {
            specs.push(((next() % 48 + 1) * 4, 1 << (next() % 3), (next() % 2) as usize));
            for j in (i + 1)..n {
                // Leave some members isolated (~15% isolated via i % 7 != 0).
                if i % 7 != 0 && j % 7 != 0 && next() % 4 == 0 {
                    overlaps.insert((i, j), (next() % 32 + 1) * 4);
                }
            }
        }
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| (std::cmp::Reverse(specs[i].0), i));

        let (base_placed, _) = pack_members(&specs, &order, &overlaps, 2);
        let (best_placed, best_offsets) = pack_members_best(&specs, &order, &overlaps, 2);

        for h in 0..2 {
            let base_top = base_placed[h].iter().map(|p| p.1).max().unwrap_or(0);
            let best_top = best_placed[h].iter().map(|p| p.1).max().unwrap_or(0);
            assert!(best_top <= base_top, "heap {h}: best {best_top} > base {base_top}");
            for (idx, &(fr1, to1, i)) in best_placed[h].iter().enumerate() {
                assert_eq!(best_offsets[i], fr1);
                assert_eq!(to1 - fr1, specs[i].0);
                assert_eq!(fr1 % specs[i].1, 0);
                for &(fr2, to2, j) in &best_placed[h][idx + 1..] {
                    let ov = to1.min(to2).saturating_sub(fr1.max(fr2));
                    let lim = overlaps.get(&(i.min(j), i.max(j))).copied().unwrap_or(0);
                    assert!(ov <= lim, "overlap violation ({i},{j}): {ov} > {lim}");
                }
            }
        }
    }

    #[test]
    fn own_policy_supports_default_history_and_explicit_formats() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT;

        assert_eq!(own_policy(None), OwnPolicy::History);
        assert_eq!(own_policy(Some("default")), OwnPolicy::Default);
        assert_eq!(own_policy(Some("")), OwnPolicy::Formats(Vec::new()));
        assert_eq!(own_policy(Some("0")), OwnPolicy::Formats(Vec::new()));
        assert_eq!(own_policy(Some("26, 10 x")), OwnPolicy::Formats(vec![26, 10]));
        assert_eq!(own_policy(Some("history")), OwnPolicy::History);
        assert_eq!(own_policy(Some(" HISTORY ")), OwnPolicy::History);

        let mut history_tex = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1920,
            Height: 1088,
            MipLevels: 6,
            Format: DXGI_FORMAT_R11G11B10_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        assert!(is_colour_history(&history_tex));
        history_tex.MipLevels = 0;
        assert!(is_colour_history(&history_tex));
        history_tex.MipLevels = 1;
        assert!(!is_colour_history(&history_tex));
        history_tex.MipLevels = 6;
        history_tex.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        assert!(!is_colour_history(&history_tex));
        history_tex.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        assert!(!is_colour_history(&history_tex));
        assert!(!is_colour_history(&buffer_desc(PAGE as u64)));
    }
}

#[cfg(test)]
mod tiled_layout_tests {
    // Ported from upstream #5693.
    use super::*;

    #[test]
    fn a_resources_tiles_go_to_the_heap_in_runs() {
        assert_eq!(ranges(&[4, 5, 6, 0, 1, 9]), vec![(4, 3), (0, 2), (9, 1)]);
        assert_eq!(ranges(&[]), vec![]);
        assert_eq!(ranges(&[7, 7]), vec![(7, 1), (7, 1)]);
    }

    #[test]
    fn members_overlap_only_where_they_share_a_page() {
        let one = |size: u64, address: usize| Packed { size, alignment: 1, heap: 0, address };
        // A (8) shares with C (4); B (6) with none; D has no bytes.
        let ones = [one(8, 0), one(6, 1), one(4, 2), one(0, 3)];
        let mut shares = vec![vec![false; 4]; 4];
        shares[0][2] = true;
        shares[2][0] = true;
        let (offsets, placed) = pack(&ones, &shares, 1);
        assert_eq!(offsets[..3], [0, 8, 0]);
        assert_eq!(placed[0].iter().map(|p| p.1).max(), Some(14));
        assert_eq!(placed[0].len(), 3);
    }

    #[test]
    fn a_heap_tile_holds_only_members_that_share_a_page() {
        const T: u64 = PAGE as u64;
        let page = |n: usize| [1, n];
        // 0: placed whole (depth), two tiles over pages 1 and 2. 1: three
        // tiles over page 1 alone; shares with 0. 2: one tile over page 3.
        let sizes = [(2 * T, T), (3 * T, T), (T, T)];
        let whole = [true, false, false];
        let pages_of = vec![vec![page(1), page(2)], vec![page(1)], vec![page(3)]];
        let mut shares = vec![vec![false; 3]; 3];
        shares[0][1] = true;
        shares[1][0] = true;
        let (offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
        // The whole one on its own pages; 1 over its page, then on 0's
        // second tile (they share), then a new tile (not 2's).
        assert_eq!(offsets[0], 0);
        assert!(maps[0].is_none());
        assert_eq!(maps[1].as_deref(), Some(&[0, 1, 3][..]));
        assert_eq!(maps[2].as_deref(), Some(&[2][..]));
        assert_eq!(top, 4);
        // Sound: no tile holds two members that do not share.
        let mut on = vec![Vec::new(); top as usize];
        for t in 0..2 {
            on[t].push(0);
        }
        for (i, map) in maps.iter().enumerate() {
            for &t in map.iter().flatten() {
                on[t as usize].push(i);
            }
        }
        assert!(on.iter().all(|there| there.iter().all(|&i| there.iter().all(|&j| i == j || shares[i][j]))));
    }

    #[test]
    fn random_pools_never_put_members_that_share_nothing_on_one_tile() {
        const T: u64 = PAGE as u64;
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..200 {
            let n = 2 + rnd(30) as usize;
            let pool = 4 + rnd(60) as usize;
            let mut sizes = Vec::new();
            let mut whole = Vec::new();
            let mut pages_of: Vec<Vec<[usize; 2]>> = Vec::new();
            for _ in 0..n {
                let count = 1 + rnd(8) as usize;
                let mut its: Vec<[usize; 2]> = Vec::new();
                for _ in 0..count {
                    let page = [0, rnd(pool as u64) as usize];
                    if !its.contains(&page) {
                        its.push(page);
                    }
                }
                // Host copies larger or smaller than the title's pages.
                let tiles = (its.len() as u64 + rnd(4)).saturating_sub(1).max(1);
                sizes.push((tiles * T, T << rnd(2)));
                whole.push(rnd(4) == 0);
                pages_of.push(its);
            }
            let mut shares = vec![vec![false; n]; n];
            for i in 0..n {
                for j in 0..n {
                    shares[i][j] = i != j && pages_of[i].iter().any(|p| pages_of[j].contains(p));
                }
            }
            let (offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
            let mut on: Vec<Vec<usize>> = vec![Vec::new(); top as usize];
            for i in 0..n {
                if whole[i] {
                    assert!(maps[i].is_none());
                    assert_eq!(offsets[i] % sizes[i].1, 0, "a whole one keeps its alignment");
                    for t in offsets[i] / T..(offsets[i] + sizes[i].0).div_ceil(T) {
                        on[t as usize].push(i);
                    }
                } else {
                    let map = maps[i].as_ref().unwrap();
                    assert_eq!(map.len() as u64, sizes[i].0 / T, "every tile mapped");
                    let mut seen = map.clone();
                    seen.sort_unstable();
                    seen.dedup();
                    assert_eq!(seen.len(), map.len(), "no two of a member's tiles on one heap tile");
                    for &t in map {
                        on[t as usize].push(i);
                    }
                }
            }
            for there in &on {
                for &i in there {
                    for &j in there {
                        assert!(i == j || shares[i][j], "members {i} and {j} share no page but a tile");
                    }
                }
            }
        }
    }

    #[test]
    fn a_reserved_texture_is_made_in_tiles_and_a_buffer_as_it_is() {
        let texture = D3D12_RESOURCE_DESC {
            Dimension: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 65536,
            ..Default::default()
        };
        assert_eq!(reserved_desc(&texture).Layout, D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE);
        assert_eq!(reserved_desc(&texture).Alignment, 0);
        let buffer = buffer_desc(1 << 16);
        assert_eq!(reserved_desc(&buffer).Layout, buffer.Layout);
    }

    #[test]
    fn texture1d_and_untileable_members_are_placed_whole_in_tiled_layout() {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        let tier2 = D3D12_TILED_RESOURCES_TIER_2.0;
        let tier3 = D3D12_TILED_RESOURCES_TIER_3.0;
        let tex1d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE1D,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            ..Default::default()
        };
        let tex2d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            ..Default::default()
        };
        let tex3d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 64,
            MipLevels: 1,
            ..Default::default()
        };
        let ds = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, ..tex2d };
        let buf = buffer_desc(PAGE as u64);

        // TEXTURE1D is always placed whole even on Tier 3.
        assert!(must_place_whole(&tex1d, false, tier3));
        assert!(must_place_whole(&tex1d, true, tier3));
        // Any untileable texture (`can_tile == false`) is placed whole.
        assert!(must_place_whole(&tex2d, false, tier3));
        assert!(!must_place_whole(&tex2d, true, tier2));
        assert!(!must_place_whole(&buf, true, tier2));
        // Depth/stencil is always whole; 3D is whole below Tier 3.
        assert!(must_place_whole(&ds, true, tier3));
        assert!(must_place_whole(&tex3d, true, tier2));
        assert!(!must_place_whole(&tex3d, true, tier3));

        // Verify tile_layout places TEXTURE1D whole (`maps[0] == None`) while
        // tiling the partner TEXTURE2D (`maps[1] == Some(...)`).
        const T: u64 = PAGE as u64;
        let whole = [must_place_whole(&tex1d, false, tier3), must_place_whole(&tex2d, true, tier3)];
        let sizes = [(T, T), (2 * T, T)];
        let pages_of = vec![vec![[0, 1]], vec![[0, 1], [0, 2]]];
        let shares = vec![vec![false, true], vec![true, false]];
        let (offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
        assert_eq!(offsets[0], 0);
        assert!(maps[0].is_none(), "TEXTURE1D must be placed whole, never reserved-tiled");
        assert_eq!(maps[1].as_deref(), Some(&[0, 1][..]));
        assert_eq!(top, 2);
    }
}

#[cfg(test)]
mod kind_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAGS,
    };

    fn texture(flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Flags: flags, ..Default::default() }
    }

    /// A member with the render target flag added to its unordered access goes to the targets' heap on a host whose
    /// heaps hold one kind (upstream #6604).
    #[test]
    fn a_member_with_the_render_target_flag_goes_to_the_targets_heap() {
        let unordered = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        assert_eq!(kind(&texture(unordered)), 1);
        assert_eq!(kind(&texture(D3D12_RESOURCE_FLAGS(unordered.0 | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0))), 0);
    }
}
