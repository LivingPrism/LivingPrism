//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`). The shim keeps separate pools by size and use,
//! and takes a piece back when the host destroys the texture placed in it
//! (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::S_OK;
use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn larp_d3d12ma_create(
        device: *mut c_void,
        adapter: *mut c_void,
        block: u64,
        flags: u32,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    fn larp_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn larp_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn larp_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
    fn larp_d3d12ma_streaming_free(heaps: *mut c_void) -> u64;
    fn larp_d3d12ma_prewarm_streaming(heaps: *mut c_void) -> HRESULT;
    fn larp_d3d12ma_release_standby(heaps: *mut c_void);
    // upstream project PR #5691: heap compaction.
    fn larp_d3d12ma_where(heaps: *mut c_void, texture: *mut c_void, heap: *mut u64, taken: *mut u64, size: *mut u64);
    fn larp_d3d12ma_sparse(heaps: *mut c_void, most: u64, sparse: *mut u64, cap: u64, count: *mut u64, free: *mut u64);
    fn larp_d3d12ma_relocate(
        heaps: *mut c_void,
        device: *mut c_void,
        old: *mut c_void,
        state: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
    ) -> HRESULT;
    #[cfg(test)]
    fn larp_d3d12ma_info_key_equal(a: *const D3D12_RESOURCE_DESC, b: *const D3D12_RESOURCE_DESC) -> i32;
}

/// `larp_d3d12ma_create`'s flags (`d3d12ma/shim.cpp`).
const INFO_CACHE: u32 = 1;
const NARROW_SEARCH: u32 = 2;
const MIN_BLOCK_STREAMING: u32 = 4;

/// Minimum dedicated VRAM to retain a primary streaming block (`MinBlockCount = 1`)
/// and prewarm a standby streaming block (`>= 12 GB` GPUs; excludes `<= 8-10 GB` cards).
const STANDBY_MIN_VRAM: u64 = 11_500 << 20;
const STANDBY_MIN_HEADROOM: u64 = 1 << 30;
const STANDBY_MAX_USAGE_PCT: u64 = 85;

/// Whether the device's answers for a description are kept, and a
/// texture's bytes taken from its placing.
fn info_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LARP_TEXTURE_ALLOC_INFO_CACHE", "placed textures' allocation info asked once")
}

/// Whether the allocator's search of a heap looks only where a texture could fit.
fn narrow_search() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LARP_TEXHEAP_FAST_SEARCH", "placed textures' heap search narrowed")
}

fn allocator_flags() -> u32 {
    u32::from(info_cache()) * INFO_CACHE | u32::from(narrow_search()) * NARROW_SEARCH
}

/// Whether to configure `MinBlockCount = 1` on the primary streaming pool at
/// allocator creation (only on `>= 12 GB` discrete GPUs not under VRAM pressure).
fn should_set_min_block_streaming(
    dedicated_vram_bytes: u64,
    figures: Option<crate::cardmem::Figures>,
    pressure_level: u32,
    block: u64,
    uma: bool,
) -> bool {
    !uma
        && pressure_level == 0
        && dedicated_vram_bytes >= STANDBY_MIN_VRAM
        && block >= BLOCK
        && figures.is_none_or(|f| !f.over_budget() && f.used <= f.target())
}

/// Pressure- and budget-gated predicate for prewarming one standby streaming
/// heap block on a background thread (`larp-texheap-prewarm`), mirroring
/// `pieces.rs`'s `should_prewarm_standby_large`.
///
/// Triggers only on `>= 12 GB` discrete GPUs at pressure level 0 when streaming
/// pool free space drops below 25% of `block_bytes`, VRAM usage is `< 85%` of
/// budget, and at least `1 GiB` of budget headroom remains.
fn should_prewarm_standby_streaming(
    dedicated_vram_bytes: u64,
    card_used_bytes: u64,
    card_budget_bytes: u64,
    pressure_level: u32,
    streaming_free_bytes: u64,
    block_bytes: u64,
    uma: bool,
) -> bool {
    !uma
        && pressure_level == 0
        && dedicated_vram_bytes >= STANDBY_MIN_VRAM
        && block_bytes >= BLOCK
        && card_budget_bytes > 0
        && card_used_bytes.saturating_add(STANDBY_MIN_HEADROOM) <= card_budget_bytes
        && u128::from(card_used_bytes) * 100 < u128::from(card_budget_bytes) * u128::from(STANDBY_MAX_USAGE_PCT)
        && streaming_free_bytes < block_bytes / 4
}

/// Whether any unused standby block reservation must be released back to
/// D3D12MA immediately so normal VRAM trimming can reclaim it.
fn should_release_standby_streaming(
    card_used_bytes: u64,
    card_budget_bytes: u64,
    pressure_level: u32,
) -> bool {
    pressure_level > 0
        || (card_budget_bytes > 0
            && (card_used_bytes.saturating_add(STANDBY_MIN_HEADROOM) > card_budget_bytes
                || u128::from(card_used_bytes) * 100
                    >= u128::from(card_budget_bytes) * u128::from(STANDBY_MAX_USAGE_PCT)))
}

static STANDBY_MAKING: AtomicBool = AtomicBool::new(false);

fn maybe_prewarm_standby(host: &crate::host::Host, allocator: &'static Allocator, placed_streaming: bool) {
    if allocator.block < BLOCK || crate::host::uma_opt() {
        return;
    }
    let pressure = crate::cardmem::pressure_level();
    let Some(fig) = crate::cardmem::figures() else {
        return;
    };
    if should_release_standby_streaming(fig.used, fig.budget, pressure) {
        // SAFETY: `allocator` lives for the run; lock-free fast path when no standby is held.
        unsafe { larp_d3d12ma_release_standby(allocator.raw) };
        return;
    }
    if !placed_streaming || STANDBY_MAKING.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: `allocator` lives for the run.
    let free = unsafe { larp_d3d12ma_streaming_free(allocator.raw) };
    if !should_prewarm_standby_streaming(
        host.adapter_memory(),
        fig.used,
        fig.budget,
        pressure,
        free,
        allocator.block,
        false,
    ) {
        return;
    }
    if STANDBY_MAKING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("larp-texheap-prewarm".into())
        .spawn(move || {
            struct ClearMaking;
            impl Drop for ClearMaking {
                fn drop(&mut self) {
                    STANDBY_MAKING.store(false, Ordering::Release);
                }
            }
            let _clear = ClearMaking;
            // SAFETY: `allocator` lives for the run; prewarms on the inactive secondary streaming pool.
            let hr = unsafe { larp_d3d12ma_prewarm_streaming(allocator.raw) };
            if hr == S_OK {
                tracing::debug!(
                    block_mb = allocator.block >> 20,
                    "placed textures: standby streaming heap block ready"
                );
            }
        });
    if spawned.is_err() {
        STANDBY_MAKING.store(false, Ordering::Release);
    }
}

/// The default heap size of the pools': textures of up to this are cut from
/// such heaps. Larger blocks amortize driver heap creation, but each size pool
/// can retain an empty block and compaction waits for three top blocks of slack.
/// Allow for a 10-12 GiB launch budget falling below 10 GiB while streaming (#871),
/// even with ample room at startup. Overridable via `LARP_TEX_BLOCK_MB` (`8..=256`).
pub(crate) const BLOCK: u64 = 64 << 20;
const BLOCK_COMPACT: u64 = 32 << 20;
/// Cap streaming blocks at D3D12MA's recommended 64 MiB default (`128 MiB` blocks
/// doubled all 5 size-segregated pools + standby prewarm for ~256–450 MiB wasted VRAM
/// on 16 GB GPUs with zero throughput benefit).
const BLOCK_STREAMING: u64 = 64 << 20;
/// The block on a UMA host, where the card's heaps are system memory the PC
/// also needs.
const BLOCK_UMA: u64 = 16 << 20;

fn select_block_size(override_mb: Option<&str>, figures: Option<crate::cardmem::Figures>, uma: bool) -> u64 {
    if let Some(raw) = override_mb
        && let Ok(mb) = raw.trim().parse::<u64>()
        && (8..=256).contains(&mb)
    {
        return mb << 20;
    }
    if uma {
        return BLOCK_UMA;
    }
    match figures {
        Some(f) if f.budget < 10 << 30 || f.target().saturating_sub(f.used) < 4 << 30 => BLOCK_COMPACT,
        Some(f) if f.budget > 12 << 30 => BLOCK_STREAMING,
        _ => BLOCK,
    }
}

/// The active heap block size of the pools, or [`BLOCK`] before initialization.
/// (`crate::mips` `compact` sizes the stranded space by it.)
pub(crate) fn block() -> u64 {
    ALLOCATOR.get().and_then(|a| a.as_ref()).map_or(BLOCK, |a| a.block)
}

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator {
    raw: *mut c_void,
    block: u64,
}
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    if let Some(a) = ALLOCATOR.get() {
        return a.as_ref();
    }
    // Query budget before entering `OnceLock::get_or_init` to avoid any
    // re-entrancy through `cardmem::look() -> texheap::bytes()`.
    let override_mb = std::env::var("LARP_TEX_BLOCK_MB").ok();
    let figures = crate::cardmem::figures();
    let uma = crate::host::uma_opt();
    let block = select_block_size(override_mb.as_deref(), figures, uma);
    let min_block_streaming = should_set_min_block_streaming(
        host.adapter_memory(),
        figures,
        crate::cardmem::pressure_level(),
        block,
        uma,
    );
    let flags = allocator_flags() | (u32::from(min_block_streaming) * MIN_BLOCK_STREAMING);
    ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let mut allocator = std::ptr::null_mut();
                    larp_d3d12ma_create(
                        host.device.as_raw(),
                        adapter.as_raw(),
                        block,
                        flags,
                        &mut allocator,
                    )
                    .ok()?;
                    Ok(Allocator { raw: allocator, block })
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        min_block_streaming,
                        "placed textures: host textures cut from D3D12 Memory Allocator's size-segregated pools \
                         (top block {} MiB)",
                        block >> 20
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<(ID3D12Resource, u64)> {
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let grow = crate::cardmem::may_grow(allocator.block);
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        larp_d3d12ma_texture(
            allocator.raw,
            host.device.as_raw(),
            desc,
            state.0,
            grow.into(),
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    match how & 3 {
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    let placed_streaming = (how & 3) == 0 && bytes > (4 << 20);
    maybe_prewarm_standby(host, allocator, placed_streaming);
    // SAFETY: a reference the call gave us.
    Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { larp_d3d12ma_bytes(allocator.raw, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The heap `texture` was placed in, as a number (never 0); `None` for a
/// texture with a heap of its own, or one not placed here.
/// (upstream project PR #5691: heap compaction.)
pub(crate) fn heap_of(texture: &ID3D12Resource) -> Option<u64> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heap, mut taken, mut size) = (0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run, the texture is the caller's
    // live reference; the out pointers are ours.
    unsafe { larp_d3d12ma_where(allocator.raw, texture.as_raw(), &mut heap, &mut taken, &mut size) };
    (heap != 0).then_some(heap)
}

/// The heaps of the pools for textures that are no targets that hold at
/// most `most_milli` thousandths of their size, those that hold least first
/// (at most `cap`), and the free bytes of the other heaps of those pools.
/// (upstream project PR #5691: heap compaction.)
pub(crate) fn sparse(most_milli: u64, cap: usize) -> Option<(Vec<u64>, u64)> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let mut heaps = vec![0u64; cap];
    let (mut count, mut free) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; `heaps` has room for `cap`
    // numbers; the out pointers are ours.
    unsafe { larp_d3d12ma_sparse(allocator.raw, most_milli, heaps.as_mut_ptr(), cap as u64, &mut count, &mut free) };
    heaps.truncate(count as usize);
    Some((heaps, free))
}

/// A texture like `old` (its description, in the copy-destination state),
/// placed in the free space of a heap that holds more than `old`'s heap: no
/// heap is made for it. `None` where there is no such room, or `old` was not
/// placed in a pool's heap. `old` is left as it is: the caller copies it into
/// the new texture and lets it go, and its heap empties with the last.
/// (upstream project PR #5691: heap compaction.)
pub(crate) fn relocate(host: &crate::host::Host, old: &ID3D12Resource) -> Option<(ID3D12Resource, u64)> {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COPY_DEST;
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let mut texture = std::ptr::null_mut();
    let mut bytes = 0u64;
    // SAFETY: the allocator, the device and `old` are live; the out pointers
    // are ours.
    let made = unsafe {
        larp_d3d12ma_relocate(
            allocator.raw,
            host.device.as_raw(),
            old.as_raw(),
            D3D12_RESOURCE_STATE_COPY_DEST.0,
            &mut texture,
            &mut bytes,
        )
    };
    if made.is_err() || texture.is_null() {
        return None;
    }
    crate::made::at("texture moved to a fuller heap", bytes);
    // SAFETY: a reference the call gave us.
    Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
}

/// Whether the pools' heaps hold enough free space for their textures to be
/// moved together ([`sparse`], `crate::mips` `compact`): `heaps` bytes of
/// heaps, `taken` of them in pieces. Past [`COMPACT_SLACK_BLOCKS`] heaps'
/// worth and a quarter of the heaps, the free space is stranded in heaps
/// that hold a few textures each. With the card past its target
/// (`card_over`), the quarter is not waited for: the streaming pressure
/// thins textures then.
/// (upstream project PR #5691: heap compaction.)
pub(crate) fn compaction_wanted(heaps: u64, taken: u64, block: u64, card_over: bool) -> bool {
    let free = heaps.saturating_sub(taken);
    block != 0 && free >= block * COMPACT_SLACK_BLOCKS && (card_over || free * 4 >= heaps)
}

/// [`compaction_wanted`]'s free space, in heaps. (upstream project PR #5691.)
const COMPACT_SLACK_BLOCKS: u64 = 3;

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    block_usage().map(|[count, pooled, all, _]| [count, pooled, all])
}

/// Same pass, including allocated bytes for compaction.
pub(crate) fn block_usage() -> Option<[u64; 4]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        larp_d3d12ma_blocks(allocator.raw, &mut count, &mut pooled);
        larp_d3d12ma_bytes(allocator.raw, &mut all, &mut taken);
    }
    Some([count, pooled, all, taken])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cardmem::Figures;

    #[test]
    fn select_block_size_honors_override_and_vram_headroom() {
        let ample = Figures { budget: 15 << 30, system: 15 << 30, used: 2 << 30 };
        let mid = Figures { budget: 11 << 30, system: 11 << 30, used: 4 << 30 };
        let tight = Figures { budget: 8 << 30, system: 8 << 30, used: 5 << 30 };
        let fresh_8g = Figures { budget: 8 << 30, system: 8 << 30, used: 512 << 20 };
        let small_card = Figures { budget: 5 << 30, system: 5 << 30, used: 512 << 20 };

        assert_eq!(select_block_size(None, Some(ample), false), BLOCK_STREAMING);
        assert_eq!(select_block_size(None, Some(mid), false), BLOCK);
        assert_eq!(select_block_size(None, Some(tight), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, Some(fresh_8g), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, Some(small_card), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, None, false), BLOCK);

        assert_eq!(select_block_size(Some("64"), Some(ample), false), 64 << 20);
        assert_eq!(select_block_size(Some(" 128 "), Some(tight), false), 128 << 20);
        // Out-of-range or invalid overrides fall back to headroom sizing.
        assert_eq!(select_block_size(Some("4"), Some(ample), false), BLOCK_STREAMING);
        assert_eq!(select_block_size(Some("512"), Some(tight), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(Some("abc"), None, false), BLOCK);

        // UMA uses compact 16 MiB blocks unless overridden.
        assert_eq!(select_block_size(None, Some(ample), true), BLOCK_UMA);
        assert_eq!(select_block_size(Some("64"), Some(ample), true), 64 << 20);
    }

    /// The cache's key holds every field of a description: two that differ
    /// in any one are two keys.
    #[cfg(windows)]
    #[test]
    fn every_field_of_a_description_is_in_its_key() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        let base = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 512,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 10,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let equal = |a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC| {
            // SAFETY: two whole descriptions.
            unsafe { larp_d3d12ma_info_key_equal(a, b) == 1 }
        };
        assert!(equal(&base, &base.clone()));
        let changes: [fn(&mut D3D12_RESOURCE_DESC); 11] = [
            |d| d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            |d| d.Alignment = 4096,
            |d| d.Width = 1024,
            |d| d.Height = 512,
            |d| d.DepthOrArraySize = 6,
            |d| d.MipLevels = 9,
            |d| d.Format = DXGI_FORMAT_R8G8B8A8_UNORM,
            |d| d.SampleDesc.Count = 4,
            |d| d.SampleDesc.Quality = 1,
            |d| d.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE,
            |d| d.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut other = base;
            change(&mut other);
            assert!(!equal(&base, &other), "field {i}");
        }
    }

    // upstream project PR #5691: heap compaction.
    #[test]
    fn compaction_waits_for_stranded_space() {
        const B: u64 = 32 << 20;
        // Full heaps, or one heap's worth free: nothing to gain.
        assert!(!compaction_wanted(20 * B, 20 * B, B, false));
        assert!(!compaction_wanted(20 * B, 19 * B, B, false));
        // A drive on a 6 GB card: 37 heaps holding 16 heaps' worth.
        assert!(compaction_wanted(37 * B, 16 * B, B, false));
        // Three heaps free of forty: under a quarter.
        assert!(!compaction_wanted(40 * B, 37 * B, B, false));
        // No heaps, or an allocator not made.
        assert!(!compaction_wanted(0, 0, B, false));
        assert!(!compaction_wanted(10 * B, 0, 0, false));
    }

    // upstream project PR #5691: heap compaction.
    #[test]
    fn past_the_cards_target_the_slack_alone_decides() {
        const B: u64 = 32 << 20;
        // 31 heaps with 182 MB free: under a quarter, taken only when the card is over.
        let (heaps, taken) = (31 * B, 31 * B - (182 << 20));
        assert!(!compaction_wanted(heaps, taken, B, false));
        assert!(compaction_wanted(heaps, taken, B, true));
        // The allocator's own slack is never moved for.
        assert!(!compaction_wanted(40 * B, 38 * B, B, true));
        assert!(!compaction_wanted(10 * B, 0, 0, true));
    }

    unsafe extern "C" {
        fn larp_d3d12ma_fail_growths(count: i32);
    }

    /// The shim's counts of its heaps grow a map and a list, which throw where
    /// memory is short: the shim answers a failure and gives the allocator's
    /// piece back, and nothing is thrown across to Rust (which would end the
    /// process). On WARP, which every Windows has.
    /// (upstream project PR #5691.)
    #[test]
    fn a_failed_growth_of_the_shims_counts_is_an_answer_and_gives_the_piece_back() {
        use windows::Win32::Foundation::E_OUTOFMEMORY;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        use windows::Win32::Graphics::Dxgi::CreateDXGIFactory1;
        // SAFETY: plain DXGI and D3D12 calls; the shim's on a device and
        // allocator made here, with pointers to live locals.
        unsafe {
            let Ok(adapter) = CreateDXGIFactory1::<IDXGIFactory4>().and_then(|f| f.EnumWarpAdapter::<IDXGIAdapter>()) else {
                eprintln!("no WARP adapter: skipped");
                return;
            };
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).is_err() {
                eprintln!("no WARP device: skipped");
                return;
            }
            let device = device.expect("device");
            let mut heaps = std::ptr::null_mut();
            larp_d3d12ma_create(device.as_raw(), adapter.as_raw(), BLOCK_COMPACT, allocator_flags(), &mut heaps)
                .ok()
                .expect("allocator");
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 64,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let place = |texture: &mut *mut c_void| {
                let (mut bytes, mut how, mut saved) = (0, 0, 0);
                larp_d3d12ma_texture(
                    heaps,
                    device.as_raw(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON.0,
                    1,
                    texture,
                    &mut bytes,
                    &mut how,
                    &mut saved,
                )
            };
            let taken = || {
                let (mut all, mut taken) = (0, 0);
                larp_d3d12ma_bytes(heaps, &mut all, &mut taken);
                taken
            };

            // Both tries (on 4 KiB, then at the default alignment) fail to count their piece.
            larp_d3d12ma_fail_growths(2);
            let mut texture = std::ptr::null_mut();
            assert_eq!(place(&mut texture), E_OUTOFMEMORY);
            assert!(texture.is_null());
            assert_eq!(taken(), 0, "the allocator's piece is given back");

            // And the shim works on: no lock is left taken, nothing is counted twice.
            larp_d3d12ma_fail_growths(0);
            place(&mut texture).ok().expect("placed once memory is there");
            let texture = ID3D12Resource::from_raw(texture);
            assert!(taken() > 0);

            // The sparse heaps' list cannot grow: none is found, nothing is free.
            let (mut sparse, mut count, mut free) = ([0u64; 4], 7, 7);
            larp_d3d12ma_fail_growths(1);
            larp_d3d12ma_sparse(heaps, 1000, sparse.as_mut_ptr(), 4, &mut count, &mut free);
            assert_eq!((count, free), (0, 0));
            larp_d3d12ma_sparse(heaps, 1000, sparse.as_mut_ptr(), 4, &mut count, &mut free);
            assert_eq!(count, 1, "the heap the texture is in, once the list can grow");

            drop(texture);
            assert_eq!(taken(), 0);
        }
    }

    #[test]
    fn streaming_blocks_require_budget_and_headroom() {
        const GIB: u64 = 1 << 30;
        let card = |budget, used| Some(Figures { budget, used, system: 16 * GIB });
        assert_eq!(select_block_size(None, None, false), BLOCK);
        assert_eq!(select_block_size(None, card(7 * GIB, GIB), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, card(10 * GIB - 1, 0), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, card(10 * GIB, 0), false), BLOCK);
        assert_eq!(select_block_size(None, card(12 * GIB, 0), false), BLOCK);
        assert_eq!(select_block_size(None, card(12 * GIB + 1, 0), false), BLOCK_STREAMING);
        for (budget, expected) in [(11 * GIB, BLOCK), (16 * GIB, BLOCK_STREAMING)] {
            let used = card(budget, 0).unwrap().target() - 4 * GIB;
            assert_eq!(select_block_size(None, card(budget, used), false), expected);
            assert_eq!(select_block_size(None, card(budget, used + 1), false), BLOCK_COMPACT);
            assert_eq!(select_block_size(None, card(budget, budget + 1), false), BLOCK_COMPACT);
        }
    }

    #[test]
    fn launch_block_allows_compaction_after_a_budget_drop() {
        // #871: the budget fell to 9864 MiB with 10195 MiB in use. The
        // original 128 MiB blocks left 375 MiB just below the slack gate.
        let launch = Figures {
            budget: 11175 << 20,
            system: 11175 << 20,
            used: 1295 << 20,
        };
        let block = select_block_size(None, Some(launch), false);
        assert_eq!(block, BLOCK);
        assert!(compaction_wanted(1408 << 20, 1033 << 20, block, true));
        // The old 128 MiB streaming block left 375 MiB below the slack gate,
        // whereas D3D12MA-capped 64 MiB `BLOCK_STREAMING` allows compaction cleanly.
        assert!(!compaction_wanted(1408 << 20, 1033 << 20, 128 << 20, true));
        assert!(compaction_wanted(1408 << 20, 1033 << 20, BLOCK_STREAMING, true));
    }

    #[test]
    fn explicit_block_size_takes_precedence_over_budget() {
        let small = Some(Figures { budget: 5 << 30, used: 0, system: 16 << 30 });
        let roomy = Some(Figures { budget: 16 << 30, used: 0, system: 16 << 30 });
        assert_eq!(select_block_size(Some(" 8 "), roomy, false), 8 << 20);
        assert_eq!(select_block_size(Some("256"), small, false), 256 << 20);
        assert_eq!(select_block_size(Some("128"), None, false), 128 << 20);
        assert_eq!(select_block_size(Some("64"), None, false), BLOCK_STREAMING);
        assert_eq!(select_block_size(Some("auto"), None, false), BLOCK);
        assert_eq!(select_block_size(Some("7"), small, false), BLOCK_COMPACT);
        assert_eq!(select_block_size(Some("257"), roomy, false), BLOCK_STREAMING);
    }

    #[test]
    fn standby_prewarm_gating_honors_vram_pressure_headroom_and_free_threshold() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;

        // 1. Primary streaming pool `MinBlockCount = 1` gate.
        let ample_16g = Some(Figures { budget: 15 * GIB, system: 15 * GIB, used: 3 * GIB });
        let ample_12g = Some(Figures { budget: 11 * GIB, system: 11 * GIB, used: 3 * GIB });
        let tight_8g = Some(Figures { budget: 8 * GIB, system: 8 * GIB, used: 2 * GIB });
        let over_16g = Some(Figures { budget: 15 * GIB, system: 15 * GIB, used: 15 * GIB });

        assert!(should_set_min_block_streaming(16 * GIB, ample_16g, 0, BLOCK_STREAMING, false));
        assert!(should_set_min_block_streaming(12 * GIB, ample_12g, 0, BLOCK, false));
        assert!(!should_set_min_block_streaming(8 * GIB, tight_8g, 0, BLOCK_COMPACT, false));
        assert!(!should_set_min_block_streaming(8 * GIB, tight_8g, 0, BLOCK, false));
        assert!(!should_set_min_block_streaming(10 * GIB, ample_12g, 0, BLOCK, false));
        assert!(!should_set_min_block_streaming(16 * GIB, ample_16g, 1, BLOCK_STREAMING, false));
        assert!(!should_set_min_block_streaming(16 * GIB, over_16g, 0, BLOCK_STREAMING, false));
        assert!(!should_set_min_block_streaming(16 * GIB, ample_16g, 0, BLOCK_STREAMING, true));

        // 2. Background standby block prewarm gate (`< 25%` free, `< 85%` budget, `>= 1 GiB` headroom, `level == 0`, `>= 12 GB`).
        let low_free = BLOCK_STREAMING / 4 - 1;
        let ok_free = BLOCK_STREAMING / 4;
        assert!(should_prewarm_standby_streaming(
            16 * GIB,
            10 * GIB,
            15 * GIB,
            0,
            low_free,
            BLOCK_STREAMING,
            false,
        ));
        // Free space at or above 25% of block -> do not prewarm.
        assert!(!should_prewarm_standby_streaming(
            16 * GIB,
            10 * GIB,
            15 * GIB,
            0,
            ok_free,
            BLOCK_STREAMING,
            false,
        ));
        // Never prewarm on <= 8 GB or 10 GB GPUs.
        assert!(!should_prewarm_standby_streaming(
            8 * GIB,
            2 * GIB,
            8 * GIB,
            0,
            0,
            BLOCK_STREAMING,
            false,
        ));
        assert!(!should_prewarm_standby_streaming(
            10 * GIB,
            2 * GIB,
            10 * GIB,
            0,
            0,
            BLOCK,
            false,
        ));
        // Never prewarm when VRAM pressure level > 0 or on UMA.
        assert!(!should_prewarm_standby_streaming(
            16 * GIB,
            4 * GIB,
            15 * GIB,
            1,
            0,
            BLOCK_STREAMING,
            false,
        ));
        assert!(!should_prewarm_standby_streaming(
            16 * GIB,
            4 * GIB,
            15 * GIB,
            0,
            0,
            BLOCK_STREAMING,
            true,
        ));
        // Usage at or above 85% of budget -> blocked (even with > 1 GiB headroom on a 16 GB card).
        let budget = 16 * GIB;
        let at_85 = (budget * 85).div_ceil(100);
        assert!(!should_prewarm_standby_streaming(
            16 * GIB,
            at_85,
            budget,
            0,
            0,
            BLOCK_STREAMING,
            false,
        ));
        assert!(should_prewarm_standby_streaming(
            16 * GIB,
            at_85 - 1,
            budget,
            0,
            0,
            BLOCK_STREAMING,
            false,
        ));
        // Less than 1 GiB headroom -> blocked even if percentage < 85% (e.g. tight 4 GiB budget).
        assert!(!should_prewarm_standby_streaming(
            12 * GIB,
            3 * GIB + 1,
            4 * GIB,
            0,
            0,
            BLOCK,
            false,
        ));
        // 12 GB card with 64 MiB blocks and low free (< 16 MiB) -> allowed.
        assert!(should_prewarm_standby_streaming(
            12 * GIB,
            6 * GIB,
            11 * GIB,
            0,
            15 * MIB,
            BLOCK,
            false,
        ));
        assert!(!should_prewarm_standby_streaming(
            12 * GIB,
            6 * GIB,
            11 * GIB,
            0,
            16 * MIB,
            BLOCK,
            false,
        ));

        // 3. Standby release gate triggers on pressure > 0, >= 85% usage, or < 1 GiB headroom.
        assert!(!should_release_standby_streaming(8 * GIB, 15 * GIB, 0));
        assert!(should_release_standby_streaming(8 * GIB, 15 * GIB, 1));
        assert!(should_release_standby_streaming(at_85, budget, 0));
        assert!(should_release_standby_streaming(3 * GIB + 1, 4 * GIB, 0));
    }

    #[test]
    fn standby_prewarm_and_release_work_cleanly_on_warp() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::CreateDXGIFactory1;
        // SAFETY: plain DXGI/D3D12/shim calls on a self-contained WARP device.
        unsafe {
            let Ok(adapter) = CreateDXGIFactory1::<IDXGIFactory4>().and_then(|f| f.EnumWarpAdapter::<IDXGIAdapter>()) else {
                eprintln!("no WARP adapter: skipped");
                return;
            };
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).is_err() {
                eprintln!("no WARP device: skipped");
                return;
            }
            let device = device.expect("device");
            let mut heaps = std::ptr::null_mut();
            let block = 16 << 20;
            larp_d3d12ma_create(
                device.as_raw(),
                adapter.as_raw(),
                block,
                allocator_flags() | MIN_BLOCK_STREAMING,
                &mut heaps,
            )
            .ok()
            .expect("allocator with MIN_BLOCK_STREAMING");

            // `MinBlockCount = 1` gives 1 preallocated streaming block immediately, with 0 bytes taken.
            let (mut all, mut taken) = (0u64, 0u64);
            larp_d3d12ma_bytes(heaps, &mut all, &mut taken);
            assert!(all >= block, "primary streaming pool should preallocate one block");
            assert_eq!(taken, 0);
            assert!(larp_d3d12ma_streaming_free(heaps) >= block);

            // Already >= 25% free: prewarm is a fast no-op (`S_FALSE`).
            assert_ne!(larp_d3d12ma_prewarm_streaming(heaps), S_OK);

            // Without MIN_BLOCK_STREAMING, streaming free starts at 0 and prewarm allocates one standby block.
            let mut heaps2 = std::ptr::null_mut();
            larp_d3d12ma_create(device.as_raw(), adapter.as_raw(), block, allocator_flags(), &mut heaps2)
                .ok()
                .expect("allocator without MIN_BLOCK_STREAMING");
            assert_eq!(larp_d3d12ma_streaming_free(heaps2), 0);
            assert_eq!(larp_d3d12ma_prewarm_streaming(heaps2), S_OK);
            assert!(larp_d3d12ma_streaming_free(heaps2) >= block);
            // Standby hold is excluded from `taken` bytes.
            larp_d3d12ma_bytes(heaps2, &mut all, &mut taken);
            assert!(all >= block);
            assert_eq!(taken, 0);
            // Calling prewarm again while standby is already held is a no-op.
            assert_ne!(larp_d3d12ma_prewarm_streaming(heaps2), S_OK);
            // Release standby cleanly back to the pool.
            larp_d3d12ma_release_standby(heaps2);
            larp_d3d12ma_bytes(heaps2, &mut all, &mut taken);
            assert_eq!(taken, 0);
        }
    }
}
