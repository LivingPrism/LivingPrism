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
//! built by `build.rs`), behind the functions here: heaps of [`BLOCK`]
//! bytes in two pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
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

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn larp_d3d12ma_create(device: *mut c_void, adapter: *mut c_void, block: u64, heaps: *mut *mut c_void) -> HRESULT;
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
}

/// The default heap size of the pools': textures of up to this are cut from
/// such heaps. Larger blocks amortize driver heap creation across streaming
/// bursts on GPUs with ample VRAM headroom; smaller blocks stay compact on
/// constrained cards. Overridable via `LARP_TEX_BLOCK_MB` (`8..=256`).
pub(crate) const BLOCK: u64 = 64 << 20;
const BLOCK_COMPACT: u64 = 32 << 20;
const BLOCK_STREAMING: u64 = 128 << 20;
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
    const COMPACT_UNDER: u64 = 10 << 30;
    const STREAMING_FROM: u64 = 12 << 30;
    match figures {
        Some(f) if f.budget < COMPACT_UNDER => BLOCK_COMPACT,
        Some(f) if f.budget >= STREAMING_FROM && f.target().saturating_sub(f.used) >= 4 << 30 => {
            BLOCK_STREAMING
        }
        Some(f) if f.target().saturating_sub(f.used) < 2 << 30 => BLOCK_COMPACT,
        Some(_) => BLOCK,
        None => BLOCK,
    }
}

/// The active heap block size of the pools, or [`BLOCK`] before initialization.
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
    let block = select_block_size(override_mb.as_deref(), crate::cardmem::figures(), crate::host::uma_opt());
    ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let mut allocator = std::ptr::null_mut();
                    larp_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block, &mut allocator).ok()?;
                    Ok(Allocator { raw: allocator, block })
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                         layer's pools, a heap made while the card's budget allows",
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
) -> Option<ID3D12Resource> {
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
    // SAFETY: a reference the call gave us.
    Some(unsafe { ID3D12Resource::from_raw(texture) })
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

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        larp_d3d12ma_blocks(allocator.raw, &mut count, &mut pooled);
        larp_d3d12ma_bytes(allocator.raw, &mut all, &mut taken);
    }
    Some([count, pooled, all])
}

#[cfg(test)]
mod tests {
    use super::{BLOCK, BLOCK_COMPACT, BLOCK_STREAMING, select_block_size};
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
        assert_eq!(select_block_size(None, Some(ample), true), 16 << 20);
        assert_eq!(select_block_size(Some("64"), Some(ample), true), 64 << 20);
    }
}
