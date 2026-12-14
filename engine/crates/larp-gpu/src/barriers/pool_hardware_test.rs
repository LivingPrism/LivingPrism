//! A texture of the alias pool given zeros, on the card (`super::taken`).

use std::ptr::{from_ref, null};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_SAMPLE_DESC,
};
use windows::core::{IUnknown, Interface, PCSTR};

use super::{
    ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE,
    ACCESS_UNORDERED_ACCESS, GROUP_TEXTURE, Group, LAYOUT_COPY_DEST, LAYOUT_COPY_SOURCE, LAYOUT_RENDER_TARGET,
    LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING,
    SYNC_COPY, SYNC_NONE, SYNC_RENDER_TARGET, TextureRecord, WHOLE, title_groups,
};
use crate::host::{Host, HostList, host};
use crate::object::{S_OK, This};
use crate::resource::{self, HostTexture};

struct TitleTexture(IUnknown, Arc<HostTexture>);

impl TitleTexture {
    fn guest(&self) -> This {
        self.0.as_raw().cast()
    }
}

fn title_barrier(list: &HostList, entry: TextureRecord) {
    title_barriers(list, &[entry]);
}

fn title_barriers(list: &HostList, entries: &[TextureRecord]) {
    let group = Group {
        kind: GROUP_TEXTURE,
        count: entries.len() as u32,
        records: entries.as_ptr().cast(),
    };
    title_groups(list, 1, from_ref(&group).cast());
}

// Host::execute drains its info queue before returning; observe messages as emitted.
unsafe extern "system" fn message(
    _: D3D12_MESSAGE_CATEGORY,
    severity: D3D12_MESSAGE_SEVERITY,
    id: D3D12_MESSAGE_ID,
    description: PCSTR,
    context: *mut std::ffi::c_void,
) {
    if severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 || id == D3D12_MESSAGE_ID_INVALID_BARRIER_ACCESS {
        // Each registration passes its own static AtomicI32, valid even during teardown.
        let error = unsafe { &*context.cast::<AtomicI32>() };
        if error.compare_exchange(-1, id.0, Relaxed, Relaxed).is_ok() && !description.is_null() {
            use std::io::Write;
            // The info queue supplies a NUL-terminated description for this callback.
            let text = unsafe { std::ffi::CStr::from_ptr(description.as_ptr().cast()) };
            let _ = writeln!(std::io::stderr().lock(), "D3D12 ID {}: {}", id.0, text.to_string_lossy());
        }
    }
}
struct Callback(ID3D12InfoQueue1, u32, &'static AtomicI32);
impl Callback {
    fn listen(host: &Host, error: &'static AtomicI32) -> Option<Self> {
        let queue = host.device.cast::<ID3D12InfoQueue1>().ok()?;
        error.store(-1, Relaxed);
        let mut cookie = 0;
        unsafe {
            queue.RegisterMessageCallback(
                Some(message),
                D3D12_MESSAGE_CALLBACK_FLAG_NONE,
                from_ref(error).cast_mut().cast(),
                &mut cookie,
            )
        }
        .unwrap();
        Some(Self(queue, cookie, error))
    }

    fn assert_clean(&self) {
        assert_eq!(self.2.load(Relaxed), -1, "D3D12 validation message ID");
    }
}
impl Drop for Callback {
    fn drop(&mut self) {
        let _ = unsafe { self.0.UnregisterMessageCallback(self.1) };
    }
}

/// A pool of parts of `POOL_PART` bytes that show the same pages.
static POOL_PART: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static POOL_AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn parts_share(from: usize, to: usize, out: &mut Vec<(usize, [usize; 2])>) -> bool {
    let (base, part) = (POOL_AT.load(Relaxed), POOL_PART.load(Relaxed));
    out.extend((from..to).step_by(64 << 10).map(|at| (at, [1, (at - base) % part])));
    true
}

impl TitleTexture {
    /// The title's objects of `descs` at `addresses` of its alias pool, in
    /// no layout: all made before the first has a host copy, as the title
    /// does.
    fn in_pool<const N: usize>(members: [(usize, &D3D12_RESOURCE_DESC1); N]) -> [Self; N] {
        members
            .map(|(address, desc)| Self::made_in_pool(address, desc))
            .map(|owner| {
                let copy = resource::host_copy(owner.as_raw().cast()).expect("host texture");
                Self(owner, copy)
            })
    }

    /// The title's object of `desc` at `address` of its alias pool, with no
    /// host copy.
    fn made_in_pool(address: usize, desc: &D3D12_RESOURCE_DESC1) -> IUnknown {
        let mut raw = null();
        let device = std::ptr::without_provenance::<u8>(8); // Only compared with null.
        let made = resource::create_at_address(
            device.cast(),
            address as u64,
            from_ref(desc).cast(),
            LAYOUT_UNDEFINED,
            null(),
            &resource::PAGEABLE_IIDS[0],
            &mut raw,
        );
        assert_eq!(made, S_OK);
        // As in `new`.
        unsafe { IUnknown::from_raw(raw.cast_mut().cast()) }
    }

    fn entry(&self, from: (u32, u32, u32), to: (u32, u32, u32), flags: u32) -> TextureRecord {
        TextureRecord {
            sync: [from.0, to.0],
            access: [from.1, to.1],
            layout: [from.2, to.2],
            resource: self.guest() as usize,
            sub: WHOLE,
            flags,
            _pad: 0,
        }
    }
}

/// The title places its pool at `base`, of `parts` parts.
fn place_pool(base: usize, parts: usize) {
    let (kind, flags, protect) = crate::regions::POOL;
    let len = parts * POOL_PART.load(Relaxed);
    crate::regions::reserved(base, len, kind, flags, protect, false);
}

/// The title's members of a pool that shares memory, through the calls the
/// title makes: one is filled, another of the same pages is discarded into
/// a layout shaders read, part of it is written, and the rest must be zero.
/// With no discard it holds the first one's texels, which shows the two do
/// share memory here.
#[test]
#[ignore = "requires hardware D3D12 enhanced barriers and LARP_D3D12_DEBUG=1; run in isolation"]
fn a_pooled_texture_discarded_for_shaders_reads_zero_on_hardware() {
    // Read once, at the first host copy in a pool. (Run in isolation.)
    unsafe { std::env::set_var("LARP_ALIAS_SHARE", "1") };
    let host = host().expect("D3D12 host with enhanced barriers");
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR)
        .expect("enable LARP_D3D12_DEBUG=1 with Windows Graphics Tools installed");
    const HALF: usize = 64 << 20;
    // Never given back: the title's memory outlives its resources.
    let room = std::alloc::Layout::from_size_align(2 * HALF, 64 << 10).unwrap();
    let base = unsafe { std::alloc::alloc_zeroed(room) } as usize;
    assert_ne!(base, 0);
    POOL_AT.store(base, Relaxed);
    POOL_PART.store(HALF, Relaxed);
    crate::regions::mapped_pages_from(parts_share);

    const NOTHING: (u32, u32, u32) = (SYNC_NONE, ACCESS_NO_ACCESS, LAYOUT_UNDEFINED);
    const TARGET: (u32, u32, u32) = (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET, LAYOUT_RENDER_TARGET);
    const UNORDERED: (u32, u32, u32) = (SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS);
    const READ: (u32, u32, u32) = (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE);
    const COPY_TO: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_DEST, LAYOUT_COPY_DEST);
    const COPY_FROM: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_SOURCE, LAYOUT_COPY_SOURCE);
    let (rt, ua) = (
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    );
    let (typed, typeless) = (
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS,
    );
    // 8 bytes a texel: 16 MiB flat, past one copy of zeros; 16 MiB deep.
    let shaped = |deep: bool, format, flags| D3D12_RESOURCE_DESC1 {
        Dimension: if deep {
            D3D12_RESOURCE_DIMENSION_TEXTURE3D
        } else {
            D3D12_RESOURCE_DIMENSION_TEXTURE2D
        },
        Width: if deep { 256 } else { 2048 },
        Height: if deep { 256 } else { 1024 },
        DepthOrArraySize: if deep { 32 } else { 1 },
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let filler = D3D12_RESOURCE_DESC1 {
        Height: 3072,
        ..shaped(false, typed, rt | ua)
    };
    const DISCARD: u32 = 1;
    const WRITTEN: usize = 512;
    for (what, desc, to, flags, zero) in [
        ("no discard", shaped(false, typed, ua), UNORDERED, 0, false),
        ("target, unordered", shaped(false, typed, rt | ua), UNORDERED, DISCARD, true),
        ("target, read", shaped(false, typed, rt | ua), READ, DISCARD, true),
        ("unordered only", shaped(false, typed, ua), UNORDERED, DISCARD, true),
        ("volume, unordered only", shaped(true, typed, ua), UNORDERED, DISCARD, true),
        ("typeless, unordered only", shaped(false, typeless, ua), UNORDERED, DISCARD, true),
    ] {
        // The title's pool is placed anew, and its members made, before one is used.
        place_pool(base, 2);
        let [first, second] = TitleTexture::in_pool([(base, &filler), (base + HALF, &desc)]);
        assert!(first.1.pooled() && second.1.pooled(), "placed in the pool's heap");

        let list = host.new_list().unwrap();
        title_barrier(&list, first.entry(NOTHING, TARGET, DISCARD));
        let rtv = host.rtv(0, Some(&first.1.texture), None);
        unsafe { list.list.ClearRenderTargetView(rtv, &[0.75; 4], None) };
        // One is let go and the other taken into use in one call, with no
        // wait for the first's draws but its own.
        title_barriers(&list, &[first.entry(TARGET, NOTHING, 0), second.entry(NOTHING, to, flags)]);
        callback.assert_clean();
        // What the title writes then stands: a run of texels of the first's.
        title_barriers(&list, &[second.entry(to, COPY_TO, 0)]);
        let written = [0x3Cu8; WRITTEN];
        let (source, bytes) = list.upload(host, WRITTEN as u64).unwrap();
        unsafe { bytes.copy_from(written.as_ptr(), WRITTEN) };
        let at = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(&second.1.texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(&source) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: desc.Format,
                        Width: (WRITTEN / 8) as u32,
                        Height: 1,
                        Depth: 1,
                        RowPitch: WRITTEN as u32,
                    },
                },
            },
        };
        // Both are borrowed, and outlive the synchronous submission.
        unsafe { list.list.CopyTextureRegion(&at, 0, 0, 0, &from, None) };
        title_barrier(&list, second.entry(COPY_TO, COPY_FROM, 0));
        let (buffer, placed) = crate::capture::read_back(&host.device, &list.list, &second.1.texture).unwrap();
        let shape = placed.Footprint;
        let rows = (shape.Height * shape.Depth) as usize;
        let (row, pitch) = (shape.Width as usize * 8, shape.RowPitch as usize);
        let mut texels = vec![0xAAu8; row * rows];
        list.defer_read_back(buffer, texels.as_mut_ptr(), [row, rows, pitch]);
        list.close();
        host.execute(&[&list]);
        callback.assert_clean();
        assert_eq!(texels[..WRITTEN], written, "{what}: what the title wrote");
        let stale = texels[WRITTEN..].iter().filter(|&&b| b != 0).count();
        eprintln!("{what}: {stale} of {} bytes not zero", texels.len());
        if zero {
            assert_eq!(stale, 0, "{what}: bytes that hold another member's texels");
        } else {
            assert_ne!(stale, 0, "{what}: the two members do not share memory");
        }
    }
}
