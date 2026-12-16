//! AMD FSR frame generation: the second of [`crate::dlssfg`]'s two
//! generators, through AMD's runtime ([`crate::ffx`]), which runs the newest
//! version the card has (FSR 4's frame generation on the cards that have
//! it, else FSR 3.1's frame interpolation). It generates one frame to each
//! of the title's.
//!
//! It is driven by hand (`frame-interpolation-api.md`, "Dispatch frame
//! generation"): AMD's replacement swap chain is not made, since
//! [`crate::dlssfg`] shows and paces the pictures itself. The configuration
//! and the preparation name `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`
//! (the generation has no flags), which keeps the
//! context off the swap chain, as AMD's sample does where it has no
//! replacement swap chain (`fsrapirendermodule.cpp`).
//!
//! A frame of the title's is given to it by three calls, in the order FSR 4
//! requires (`frame-interpolation-ml.md`, "Call order"), all recorded at the
//! title's present on [`crate::dlssfg`]'s list, on the graphics queue
//! (no asynchronous work): the configuration; the preparation, with the
//! frame's depth, motion vectors, jitter and camera, as the title gives
//! them to its own FidelityFX upscaler; and the generation, with the
//! title's picture in and the frame before it out. The three name one
//! frame number, one more than the last frame's: any other step, or a
//! reset, starts the generation anew.
//!
//! The context is not thread-safe (`frame-interpolation-api.md`, "Thread
//! safety"): it is made, used and destroyed under [`crate::dlssfg`]'s lock
//! of its presenting side.
//!
//! DittoSR's frame generation is the same three calls on its runtime
//! ([`ffx::Library::Ditto`]), which makes a context of its own (no
//! swap chain) and answers its preparation and generation with its warp.
//! It takes FSR 3.1's preparation (`ffxDispatchDescFrameGenerationPrepare`),
//! not FSR 4's second one: the first's fields are the start of the second's,
//! so the same description is passed with the first's type, and the camera's
//! axes after them are not read.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{
    ID3D12CommandQueue, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FULLSCREEN_DESC, IDXGIFactory, IDXGISwapChain3, IDXGISwapChain4,
};
use windows::core::Interface;

use crate::ffx::{self, Header, OK, Resource};

/// `FfxApiCreateContextFramegenerationFlags`.
const MOTION_VECTORS_AT_OUTPUT: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;

/// `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`.
const NO_SWAP_CHAIN: u32 = 1 << 3;

/// `FFX_FRAMEGENERATION_VERSION`: the headers these descriptions are from
/// (4.0.2).
const HEADERS_VERSION: u32 = make_version(4, 0, 2);

/// `FFX_FRAMEGENERATION_MAKE_VERSION`.
const fn make_version(major: u32, minor: u32, patch: u32) -> u32 {
    (major << 22) | (minor << 12) | patch
}

/// The version to name in `ffxCreateContextDescFrameGenerationVersion`
/// ([`negotiate`] of the versions the runtime offers), or why there is none.
fn header_version(library: ffx::Library) -> Result<u32, String> {
    if library != ffx::Library::Amd {
        return Ok(HEADERS_VERSION);
    }
    let offered = ffx::versions(library, ffx::CREATE_FRAMEGENERATION);
    negotiate(offered.iter().map(|(_, name)| name.as_str()))
}

/// Of the runtime's offered versions (named like `4.0.1 *`; in any order),
/// the newest not newer than our headers: never a version it does not offer.
fn negotiate<'a>(offered: impl IntoIterator<Item = &'a str>) -> Result<u32, String> {
    let parsed: Vec<u32> = offered.into_iter().filter_map(parse_version).collect();
    if parsed.is_empty() {
        return Ok(HEADERS_VERSION);
    }
    parsed.iter().copied().filter(|&v| v <= HEADERS_VERSION).max().ok_or_else(|| {
        let list: Vec<String> = parsed.iter().map(|&v| version_name(v)).collect();
        format!(
            "the runtime offers frame generation {} only, all newer than our headers' {}; no version it supports can be named",
            list.join(", "),
            version_name(HEADERS_VERSION)
        )
    })
}

/// `major.minor.patch` of a [`make_version`] value.
fn version_name(v: u32) -> String {
    format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3ff, v & 0xfff)
}

/// `"4.0.1 *"` (or `"4.0.1"`) as [`make_version`] packs it: exactly three
/// numbers.
fn parse_version(name: &str) -> Option<u32> {
    let mut parts = name.split_whitespace().next()?.split('.').map(|p| p.parse::<u32>().ok());
    let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() {
        return None;
    }
    (major < 1024 && minor < 1024 && patch < 4096).then(|| make_version(major, minor, patch))
}

/// `FfxApiBackbufferTransferFunction`.
const TRANSFER_SRGB: u32 = 0;
const TRANSFER_PQ: u32 = 1;
const TRANSFER_SCRGB: u32 = 2;

/// `ffxCreateContextDescFrameGeneration`.
#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

/// `ffxCreateContextDescFrameGenerationVersion`.
#[repr(C)]
struct CreateVersion {
    header: Header,
    version: u32,
}

/// `ffxOverrideVersion`.
#[repr(C)]
struct OverrideVersion {
    header: Header,
    id: u64,
}

/// The version id `LARP_FSR_FG_VERSION` asks for (`3.1`, `4.0`, `3.1.6`: the first version
/// the runtime offers whose name holds it), if it names one the card has. `None`: the
/// runtime picks the newest, as without the switch.
fn pinned_version(library: ffx::Library) -> Option<(u64, String)> {
    static PINNED: std::sync::OnceLock<Option<(u64, String)>> = std::sync::OnceLock::new();
    PINNED
        .get_or_init(|| {
            let asked = std::env::var("LARP_FSR_FG_VERSION").ok()?.trim().to_owned();
            if asked.is_empty() || asked.eq_ignore_ascii_case("default") {
                return None;
            }
            let offered = ffx::versions(library, ffx::CREATE_FRAMEGENERATION);
            let found = offered.iter().find(|(_, name)| name.contains(asked.as_str())).cloned();
            match &found {
                Some((_, name)) => tracing::info!(asked, version = %name, "FSR frame generation: version pinned by LARP_FSR_FG_VERSION"),
                None => tracing::warn!(
                    asked,
                    offered = ?offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(),
                    "FSR frame generation: LARP_FSR_FG_VERSION names no version the card offers; the newest is taken"
                ),
            }
            found
        })
        .clone()
}

/// `ffxConfigureDescFrameGeneration`.
#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_context: *mut c_void,
    generation_callback: *const c_void,
    generation_callback_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

/// `ffxDispatchDescFrameGenerationPrepareV2`.
#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    vectors: Resource,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

/// `ffxDispatchDescFrameGeneration`.
#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Resource,
    outputs: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame: u64,
}

/// `FfxApiEffectMemoryUsage` and `ffxQueryDescFrameGenerationGetGPUMemoryUsage`.
#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    total: u64,
    aliasable: u64,
}

#[repr(C)]
struct MemoryQuery {
    header: Header,
    usage: *mut MemoryUsage,
}

// The headers' layouts on x64.
const _: () = {
    assert!(std::mem::size_of::<Resource>() == 48);
    assert!(std::mem::size_of::<CreateDesc>() == 40);
    assert!(std::mem::size_of::<Configure>() == 144);
    assert!(std::mem::size_of::<Prepare>() == 232);
    assert!(std::mem::size_of::<Generate>() == 312);
};

/// The context's creation flags for these inputs and pictures; a context
/// is made again when they change.
pub(crate) fn flags(depth_inverted: bool, vectors_jittered: bool, vectors_at_output: bool, picture: DXGI_FORMAT) -> u32 {
    let mut flags = 0;
    for (on, flag) in [
        (depth_inverted, DEPTH_INVERTED),
        (vectors_jittered, MOTION_VECTORS_JITTERED),
        (vectors_at_output, MOTION_VECTORS_AT_OUTPUT),
        (hdr(picture), HIGH_DYNAMIC_RANGE),
    ] {
        if on {
            flags |= flag;
        }
    }
    flags
}

/// The swap chain's colour space is scRGB (`R16G16B16A16_FLOAT`) or HDR10 PQ
/// (`R10G10B10A2_UNORM` when `hdr_active`).
fn hdr(picture: DXGI_FORMAT) -> bool {
    hdr_for(picture, crate::hdr::hdr_active())
}

fn hdr_for(picture: DXGI_FORMAT, hdr_active: bool) -> bool {
    picture == DXGI_FORMAT_R16G16B16A16_FLOAT
        || (picture == DXGI_FORMAT_R10G10B10A2_UNORM && hdr_active)
}

fn transfer_and_luminance(format: DXGI_FORMAT, hdr_active: bool, display: Option<[f32; 3]>) -> (u32, [f32; 2]) {
    if format == DXGI_FORMAT_R10G10B10A2_UNORM && hdr_active {
        (TRANSFER_PQ, display.map_or([0.0, 10000.0], |[min, max, _]| [min, max]))
    } else if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        (TRANSFER_SCRGB, [0.0, 80.0])
    } else {
        (TRANSFER_SRGB, [0.0, 0.0])
    }
}

/// `FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_USE_PREMUL_ALPHA`.
const UI_PREMULTIPLIED: u32 = 1 << 0;
/// `FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_ENABLE_INTERNAL_UI_DOUBLE_BUFFERING`:
/// the swap chain copies the texture at the present, so ours is written again
/// for the next frame without waiting for its generated frames.
const UI_DOUBLE_BUFFERED: u32 = 1 << 1;

/// `ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12`.
#[repr(C)]
struct RegisterUi {
    header: Header,
    resource: Resource,
    flags: u32,
}

const _: () = assert!(std::mem::size_of::<RegisterUi>() == 72);

fn parse_ui_composition(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// `LARP_FSR_FG_UI` (default ON with AMD's swap chain; `0`/`off` disables):
/// the title's interface planes go to AMD's swap chain as a UI texture of their
/// own, which it lays over every frame it shows (real and generated) instead of
/// baking them into the picture it generates from.
pub(crate) fn ui_composition() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_ui_composition(std::env::var("LARP_FSR_FG_UI").ok().as_deref());
        if on {
            tracing::info!("FSR frame generation: the interface goes to AMD's swap chain as a UI texture (LARP_FSR_FG_UI=1)");
        }
        on
    })
}

/// `ffxCreateContextDescFrameGenerationSwapChainForHwndDX12`.
#[repr(C)]
struct CreateSwapChain {
    header: Header,
    swap_chain: *mut *mut c_void,
    hwnd: HWND,
    desc: *const DXGI_SWAP_CHAIN_DESC1,
    fullscreen: *const DXGI_SWAP_CHAIN_FULLSCREEN_DESC,
    factory: *mut c_void,
    queue: *mut c_void,
}

const _: () = assert!(std::mem::size_of::<CreateSwapChain>() == 64);

fn parse_proxy_requested(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// `LARP_FSR_FG_PROXY` (`0`/`off` disables, default `1` on AMD):
/// creates AMD's official FidelityFX driver-assisted frame-pacing swap chain
/// on AMD GPUs when neither Streamline nor another proxy owns the swap chain.
pub(crate) fn proxy_requested() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| parse_proxy_requested(std::env::var("LARP_FSR_FG_PROXY").ok().as_deref()))
}

/// Whether an AMD FidelityFX swap-chain [`Proxy`] is currently live (`Proxy::make`
/// succeeded and has not been dropped). Used by `crate::antilag::paired()` so AMD PCs
/// without the AMD FG DLL still allow opt-in `LARP_ANTILAG2_FG=1` on plain DXGI FG.
static PROXY_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn proxy_active() -> bool {
    PROXY_ACTIVE.load(std::sync::atomic::Ordering::Acquire)
}

/// The SDK owns interpolation and presentation for this swap chain. Only the
/// host presenter configures it, submits work to it, and drains it.
pub(crate) struct Proxy {
    handle: ffx::Context,
    queue: ID3D12CommandQueue,
    configured: Option<(std::sync::Arc<Context>, u64)>,
    pub(crate) markers_bound: bool,
    pub(crate) ui_registered: bool,
    pub(crate) is_v4: bool,
}

// SAFETY: accessed through the host presenter lock. AMD synchronizes its own presentation threads.
unsafe impl Send for Proxy {}

impl Proxy {
    pub(crate) fn make(
        factory: &IDXGIFactory,
        queue: &ID3D12CommandQueue,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
    ) -> Result<(IDXGISwapChain3, Self), String> {
        ffx::prepare(ffx::Library::Amd)?;
        let api = ffx::api(ffx::Library::Amd).ok_or("no AMD FidelityFX runtime")?;
        let offered = ffx::versions(ffx::Library::Amd, ffx::CREATE_SWAP_CHAIN);
        // Prefer the 4.0 presenter by default (supports both 4.0 ML FG on RDNA 4 and 3.1
        // FG across all RDNA generations), falling back cleanly to 3.1 if 4.0 is unavailable
        // or refused; `LARP_FSR_FG_SWAPCHAIN_VERSION` (e.g. `4.0` or `3.1`) pins a version.
        let asked = std::env::var("LARP_FSR_FG_SWAPCHAIN_VERSION")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"));
        tracing::info!(
            offered = ?offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(),
            asked = ?asked,
            "FSR frame generation: AMD swap chain versions"
        );
        let matched = asked
            .as_deref()
            .and_then(|a| offered.iter().find(|(_, name)| name.contains(a)));
        if asked.is_some() && matched.is_none() {
            tracing::warn!(
                asked = ?asked,
                offered = ?offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(),
                "FSR frame generation: LARP_FSR_FG_SWAPCHAIN_VERSION matched no offered swap chain; falling back"
            );
        }
        let fallback_31 = offered.iter().find(|(_, name)| name.starts_with("3.1."));
        let primary = matched
            .or_else(|| offered.iter().find(|(_, name)| name.starts_with("4.0.")))
            .or(fallback_31)
            .or_else(|| offered.first());
        let Some(&(first_id, ref first_name)) = primary else {
            return Err(format!("AMD's swap chain is unavailable; offered {offered:?}"));
        };

        let try_create = |id: u64, name: &str| -> Result<(IDXGISwapChain3, Self), String> {
            let negotiated = parse_version(name)
                .unwrap_or_else(|| make_version(4, 0, 0))
                .min(make_version(4, 0, 0));
            let mut version = CreateVersion { header: Header::new(ffx::SWAP_CHAIN_VERSION), version: negotiated };
            let mut pin = OverrideVersion {
                header: Header { kind: ffx::OVERRIDE_VERSION, next: &mut version.header },
                id,
            };
            let mut raw = std::ptr::null_mut();
            let mut create = CreateSwapChain {
                header: Header { kind: ffx::CREATE_SWAP_CHAIN, next: &mut pin.header },
                swap_chain: &mut raw,
                hwnd,
                desc,
                fullscreen: std::ptr::null(),
                factory: factory.as_raw(),
                queue: queue.as_raw(),
            };
            let mut handle = std::ptr::null_mut();
            // Release `lifecycle_lock` BEFORE constructing `Proxy` so an early error
            // drop of `Proxy` can never re-enter `lifecycle_lock`.
            let result = {
                let _lifecycle = ffx::lifecycle_lock(ffx::Library::Amd);
                // SAFETY: live factory, window, queue and descriptions for this call.
                unsafe { (api.create)(&mut handle, &mut create.header, std::ptr::null()) }
            };
            let proxy = Self {
                handle,
                queue: queue.clone(),
                configured: None,
                markers_bound: false,
                ui_registered: false,
                is_v4: name.starts_with("4."),
            };
            // SAFETY: the API returns one owned COM reference in the output.
            let chain = (!raw.is_null()).then(|| unsafe { IDXGISwapChain4::from_raw(raw) });
            if result != OK || handle.is_null() || chain.is_none() {
                return Err(format!("creating AMD's swap chain ({name}) returned FidelityFX {result}"));
            }
            let chain = chain.unwrap().cast::<IDXGISwapChain3>().map_err(|e| e.to_string())?;
            PROXY_ACTIVE.store(true, std::sync::atomic::Ordering::Release);
            tracing::info!(version = %name, "FSR frame generation: AMD swap chain created");
            Ok((chain, proxy))
        };

        match try_create(first_id, first_name) {
            Ok(ok) => Ok(ok),
            Err(first_err) => {
                if let Some(&(fb_id, ref fb_name)) = fallback_31
                    && fb_id != first_id
                {
                    tracing::warn!(
                        error = %first_err,
                        fallback = %fb_name,
                        "FSR frame generation: preferred AMD swap chain failed; falling back to 3.1"
                    );
                    try_create(fb_id, fb_name)
                } else {
                    Err(first_err)
                }
            }
        }
    }

    /// The callback submits on this queue during Present (async compute is off).
    pub(crate) fn signal_after_present(&self, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        // SAFETY: the proxy and its graphics queue are live, and the caller owns the fence.
        unsafe { self.queue.Signal(fence, value) }
    }

    /// Registers `ui` (premultiplied, in `state`) as the interface AMD's swap chain
    /// lays over every frame it shows from its next present on; `None`: none
    /// ([`ui_composition`]).
    pub(crate) fn register_ui(&mut self, ui: Option<(&ID3D12Resource, u32)>) -> Result<(), String> {
        let api = ffx::api(ffx::Library::Amd).ok_or("no AMD FidelityFX runtime")?;
        let desc = RegisterUi {
            header: Header::new(ffx::REGISTER_UI),
            resource: ui.map_or(Resource::NONE, |(texture, state)| ffx::resource(texture, state)),
            flags: UI_PREMULTIPLIED | UI_DOUBLE_BUFFERED,
        };
        // SAFETY: the proxy's swap chain context, and a description that lives
        // through the call.
        let result = unsafe { (api.configure)(&mut self.handle, &desc.header) };
        if result == OK {
            self.ui_registered = ui.is_some();
            Ok(())
        } else {
            if ui.is_none() {
                self.ui_registered = false;
            }
            Err(format!("registering the UI texture returned FidelityFX {result}"))
        }
    }

    /// Keep the effect alive until AMD's presenter has stopped using its callback,
    /// and unconditionally unregister any registered UI texture so frame resets,
    /// resizes, or generator switches can never leave AMD's swap chain referencing
    /// a freed `ID3D12Resource*`.
    pub(crate) fn disable(&mut self, chain: &IDXGISwapChain3) {
        let Some(api) = ffx::api(ffx::Library::Amd) else { return };
        if let Some((effect, frame)) = self.configured.as_ref() {
            // SAFETY: the proxy and effect are live; this waits for their outstanding presents.
            let result = unsafe { (api.dispatch)(&mut self.handle, &Header::new(ffx::WAIT_FOR_PRESENTS)) };
            if result != OK {
                tracing::warn!(result, "FSR frame generation: waiting for AMD presents failed");
            }
            let off = Configure {
                header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
                swap_chain: chain.as_raw(),
                present_callback: std::ptr::null(),
                present_callback_context: std::ptr::null_mut(),
                generation_callback: std::ptr::null(),
                generation_callback_context: std::ptr::null_mut(),
                enabled: false,
                allow_async: false,
                hudless: Resource::NONE,
                flags: 0,
                only_generated: false,
                rect: [0; 4],
                frame: *frame,
            };
            let mut handle = effect.handle;
            // SAFETY: the effect is still live and the description lives through the call.
            let result = unsafe { (api.configure)(&mut handle, &off.header) };
            if result != OK {
                tracing::warn!(result, "FSR frame generation: disabling AMD presentation failed");
            } else {
                self.configured = None;
            }
        }
        if self.ui_registered {
            let _ = self.register_ui(None);
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.markers_bound {
            crate::antilag::unbind_fsr_presenter();
        }
        if let Some(api) = ffx::api(ffx::Library::Amd).filter(|_| !self.handle.is_null()) {
            if self.configured.is_some() || self.ui_registered {
                // SAFETY: drain any outstanding presenter work before destroying swap chain.
                let _ = unsafe { (api.dispatch)(&mut self.handle, &Header::new(ffx::WAIT_FOR_PRESENTS)) };
            }
            if self.ui_registered {
                let _ = self.register_ui(None);
            }
            {
                let _lifecycle = ffx::lifecycle_lock(ffx::Library::Amd);
                // SAFETY: owned SDK swap-chain context; the presenter has drained its work.
                unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
            }
            self.handle = std::ptr::null_mut();
        }
        PROXY_ACTIVE.store(false, std::sync::atomic::Ordering::Release);
        // Drop the configured `Arc<Context>` strictly AFTER releasing `_lifecycle`
        // so `Context::drop` can acquire `lifecycle_lock` without self-deadlock.
        self.configured = None;
    }
}

/// AMD invokes this with its own command list, input back buffer and output.
/// Its presenter controls when the resulting real and generated frames appear.
unsafe extern "C" fn generation_callback(params: *mut Header, effect: *mut c_void) -> u32 {
    let Some(api) = ffx::api(ffx::Library::Amd) else { return ffx::ERROR };
    let mut effect = effect;
    // SAFETY: the SDK supplies the dispatch description and the host keeps the effect alive.
    let result = unsafe { (api.dispatch)(&mut effect, params) };
    if result == OK {
        crate::dlssfg::amd_generated();
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!("FSR frame generation: AMD swap chain dispatched its first generated frame"));
    } else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(result, "FSR frame generation: AMD swap-chain generation failed"));
    }
    result
}

/// A frame generation context of the runtime's.
pub(crate) struct Context {
    /// The runtime that made it.
    library: ffx::Library,
    handle: ffx::Context,
    /// The number of the next frame given to it.
    next: AtomicU64,
    /// The version the runtime runs for it, as it names it.
    pub(crate) provider: String,
    /// The card memory it took, in bytes (0: not said).
    pub(crate) memory: u64,
}

// SAFETY: the runtime's handle, used under [`crate::dlssfg`]'s lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        let Some(api) = ffx::api(self.library) else { return };
        let _lifecycle = ffx::lifecycle_lock(self.library);
        // Every list of ours that named the context has run (as for NGX's
        // feature, `crate::dlssfg`). The SDK's shutdown configures the
        // context off first to flush its replacement swap chain's work,
        // which there is none of here.
        // SAFETY: a context the runtime made.
        let result = unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
        if result != OK {
            tracing::warn!(result, generator = self.library.name(), "frame generation: the context could not be destroyed");
        }
    }
}

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// The swap chain the pictures are shown on.
    pub swap_chain: *mut c_void,
    /// Our copies of the frame's depth and motion vectors, in the state of
    /// a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated one's
    /// texture, in the state of unordered access (`None` on AMD's swap-chain proxy).
    pub picture: &'a ID3D12Resource,
    pub output: Option<&'a ID3D12Resource>,
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    pub render: [u32; 2],
    /// As the title gives them to its upscaler: jitter in render pixels,
    /// the motion vectors' scale to pixels, the two plane distances in its
    /// order and the vertical field of view in radians.
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub frame_ms: f32,
    /// The scene's rectangle inside a letterboxed/composed picture: left, top, width, height.
    pub generation_rect: Option<[i32; 4]>,
    pub reset: bool,
    /// The camera in the world: its position and its unit axes.
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    /// The colour without the interface (`crate::hudless`) and its FFX state,
    /// read by the configuration; none: the input stays empty.
    pub hudless: Option<(&'a ID3D12Resource, u32)>,
}

impl Context {
    /// The runtime that made it.
    pub(crate) fn library(&self) -> ffx::Library {
        self.library
    }

    /// A context for pictures of `size` and `format`, from inputs of
    /// `render` at most, with creation `flags` ([`flags`]).
    /// `proxy_v4`: `None` = manual DXGI FG (no proxy); `Some(true)` = AMD 4.0.x swap chain
    /// (preserves FSR 4.0 ML FG on RDNA 4 and auto-selects 3.1 on RDNA 2/3, with 3.1 fallback);
    /// `Some(false)` = AMD 3.1.x swap chain (pins 3.1 effect).
    pub(crate) fn make(
        library: ffx::Library,
        size: [u32; 2],
        format: DXGI_FORMAT,
        render: [u32; 2],
        flags: u32,
        proxy_v4: Option<bool>,
    ) -> Result<Context, String> {
        let api = ffx::api(library).ok_or("no FidelityFX runtime")?;
        let named = header_version(library)?;
        if named != HEADERS_VERSION {
            tracing::info!(
                named = version_name(named),
                headers = version_name(HEADERS_VERSION),
                "FSR frame generation: the runtime's version is older than our headers; the context names the runtime's"
            );
        }
        // One creation, with the chain made anew for it: the version of the headers, the
        // pinned version if any (`LARP_FSR_FG_VERSION`), the backend.
        let create = |pin: Option<u64>| -> Result<(u32, ffx::Context), String> {
            let mut backend = ffx::backend().ok_or("no host device")?;
            let mut over = OverrideVersion { header: Header { kind: ffx::OVERRIDE_VERSION, next: &mut backend.header }, id: pin.unwrap_or(0) };
            let after: *mut Header = if pin.is_some() { &mut over.header } else { &mut backend.header };
            let mut version = CreateVersion { header: Header { kind: ffx::CREATE_FRAMEGENERATION_VERSION, next: after }, version: named };
            let mut desc = CreateDesc {
                header: Header { kind: ffx::CREATE_FRAMEGENERATION, next: &mut version.header },
                flags,
                display: size,
                max_render: render,
                format: ffx::surface_format(format),
            };
            let mut handle: ffx::Context = std::ptr::null_mut();
            // SAFETY: a chain of descriptions that live until the call returns;
            // no allocation callbacks.
            let result = unsafe { (api.create)(&mut handle, &mut desc.header, std::ptr::null()) };
            Ok((result, handle))
        };
        // AMD's runtime only: DittoSR's answers no version query.
        // With AMD's 4.0.x swap chain: honor explicit `LARP_FSR_FG_VERSION` if set, else
        // leave unpinned (`None`) so RDNA 4 gets FSR 4.0 ML FG (zero quality regression) and
        // RDNA 2/3 gets FSR 3.1 automatically, falling back to 3.1 if creation fails.
        // With AMD's 3.1.x swap chain: pin 3.1 by default so effect matches presenter.
        let with_proxy = proxy_v4.is_some();
        let proxy_fallback = if with_proxy {
            let offered = ffx::versions(library, ffx::CREATE_FRAMEGENERATION);
            Some(
                offered
                    .iter()
                    .find(|(_, name)| name.starts_with("3.1."))
                    .or_else(|| offered.first())
                    .cloned()
                    .ok_or("no AMD frame-generation effect for the AMD swap chain")?,
            )
        } else {
            None
        };
        let pinned = if proxy_v4 == Some(false) {
            pinned_version(library).or_else(|| proxy_fallback.clone())
        } else if matches!(library, ffx::Library::Amd) {
            pinned_version(library)
        } else {
            None
        };
        let _lifecycle = ffx::lifecycle_lock(library);
        let (mut result, mut handle) = create(pinned.as_ref().map(|(id, _)| *id))?;
        if result != OK || handle.is_null() {
            if !with_proxy && pinned.is_some() {
                // The pin refused: the runtime's own pick, as without the switch.
                tracing::warn!(result, "FSR frame generation: the pinned version was refused; made with the newest instead");
                (result, handle) = create(None)?;
            } else if let Some((id, name)) = &proxy_fallback
                && pinned.as_ref().map(|(pid, _)| *pid) != Some(*id)
            {
                tracing::warn!(
                    result,
                    asked = ?pinned.as_ref().map(|(_, n)| n.as_str()),
                    fallback = %name,
                    "FSR frame generation: AMD swap chain preferred effect failed; falling back to 3.1"
                );
                (result, handle) = create(Some(*id))?;
            }
        } else if with_proxy {
            let label = pinned.as_ref().map_or("auto (newest)", |(_, n)| n.as_str());
            tracing::info!(version = %label, proxy_v4 = ?proxy_v4, "FSR frame generation: effect made for the AMD swap chain");
        }
        if result != OK || handle.is_null() {
            return Err(format!("the context could not be made (FidelityFX {result})"));
        }
        // (DittoSR's own context answers no version query.)
        let provider = ffx::provider(library, &mut handle).unwrap_or_else(|| match library {
            ffx::Library::Amd => "?".to_owned(),
            ffx::Library::Ditto => "DittoSR".to_owned(),
        });
        let mut usage = MemoryUsage::default();
        let mut query = MemoryQuery { header: Header::new(ffx::QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE), usage: &mut usage };
        // SAFETY: a context the runtime made; it writes the usage.
        let memory = if unsafe { (api.query)(&mut handle, &mut query.header) } == OK { usage.total } else { 0 };
        Ok(Context { library, handle, next: AtomicU64::new(0), provider, memory })
    }

    /// Records the generation of the frame before `f`'s picture on `list`;
    /// Err: the call that failed and its code.
    pub(crate) fn generate(
        self: &std::sync::Arc<Self>,
        list: &ID3D12GraphicsCommandList,
        f: &Frame,
        proxy: Option<&mut Proxy>,
    ) -> Result<(), String> {
        let api = ffx::api(self.library).ok_or("no FidelityFX runtime")?;
        if proxy
            .as_ref()
            .and_then(|proxy| proxy.configured.as_ref())
            .is_some_and(|(active, _)| !std::sync::Arc::ptr_eq(active, self))
        {
            return Err("the previous AMD presentation context is still attached".to_owned());
        }
        let frame = self.next.fetch_add(1, Relaxed);
        let full_rect = [0, 0, f.size[0] as i32, f.size[1] as i32];
        let amd = self.library == ffx::Library::Amd;
        let rect = if amd { f.generation_rect.unwrap_or(full_rect) } else { full_rect };
        let mut handle = self.handle;
        let on_proxy = proxy.is_some();
        let flags = if on_proxy { 0 } else { NO_SWAP_CHAIN };
        let configure = Configure {
            header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
            swap_chain: f.swap_chain,
            present_callback: std::ptr::null(),
            present_callback_context: std::ptr::null_mut(),
            generation_callback: if on_proxy { generation_callback as *const c_void } else { std::ptr::null() },
            generation_callback_context: if on_proxy { handle } else { std::ptr::null_mut() },
            enabled: true,
            allow_async: false,
            hudless: f.hudless.map_or(Resource::NONE, |(t, state)| ffx::resource(t, state)),
            flags,
            only_generated: false,
            rect,
            frame,
        };
        // SAFETY: a context the runtime made and a description that lives
        // until the call returns.
        let result = unsafe { (api.configure)(&mut handle, &configure.header) };
        if result != OK {
            return Err(format!("configuring returned FidelityFX {result}"));
        }
        if let Some(proxy) = proxy {
            proxy.configured = Some((self.clone(), frame));
        }
        let prepare = Prepare {
            header: Header::new(match self.library {
                ffx::Library::Amd => ffx::DISPATCH_FRAMEGENERATION_PREPARE_V2,
                // The first preparation's fields: the start of this one
                // (module comment).
                ffx::Library::Ditto => ffx::DISPATCH_FRAMEGENERATION_PREPARE,
            }),
            frame,
            flags,
            list: list.as_raw(),
            render: f.render,
            jitter: f.jitter,
            vectors_scale: f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v }),
            frame_ms: f.frame_ms,
            reset: f.reset,
            near: f.planes[0],
            far: f.planes[1],
            fov: f.fov,
            // As AMD's sample: the runtime's own unit.
            meters: 0.0,
            depth: ffx::resource(f.depth, ffx::STATE_COMPUTE_READ),
            vectors: ffx::resource(f.vectors, ffx::STATE_COMPUTE_READ),
            position: f.position,
            up: f.up,
            right: f.right,
            forward: f.forward,
        };
        // SAFETY: as above; an open list of ours and live textures.
        let result = unsafe { (api.dispatch)(&mut handle, &prepare.header) };
        if result != OK {
            return Err(format!("the preparation returned FidelityFX {result}"));
        }
        if on_proxy {
            return Ok(());
        }
        let mut outputs = [Resource::NONE; 4];
        let output = f.output.ok_or("no frame-generation output texture")?;
        outputs[0] = ffx::resource(output, ffx::STATE_UNORDERED_ACCESS);
        let (transfer, luminance) = transfer_and_luminance(f.format, crate::hdr::hdr_active(), crate::hdr::display_info());
        let generate = Generate {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION),
            list: list.as_raw(),
            picture: ffx::resource(f.picture, ffx::STATE_COMPUTE_READ),
            outputs,
            count: 1,
            reset: f.reset,
            // scRGB's 1.0 is 80 nits; HDR10 PQ uses the display's peak (fallback 0..10000 nits).
            transfer,
            luminance,
            rect,
            frame,
        };
        // SAFETY: as above.
        let result = unsafe { (api.dispatch)(&mut handle, &generate.header) };
        if result != OK {
            return Err(format!("the generation returned FidelityFX {result}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

    #[test]
    fn versions_are_named_as_the_runtime_names_them() {
        assert_eq!(HEADERS_VERSION, (4 << 22) | 2);
        assert_eq!(parse_version("4.0.1 *"), Some(make_version(4, 0, 1)));
        assert_eq!(parse_version("3.1.6"), Some(make_version(3, 1, 6)));
        assert_eq!(parse_version("?"), None);
        for odd in ["4.0", "4", "4.0.2-rc", "4.0.1-beta *", "4.0.1*", "4.0.x", "4.0.1.7", ""] {
            assert_eq!(parse_version(odd), None, "{odd:?}");
        }
        assert!(parse_version("4.0.1 *").unwrap() < HEADERS_VERSION);
    }

    #[test]
    fn the_newest_offered_version_not_newer_than_our_headers_is_named() {
        let v = make_version;
        assert_eq!(negotiate(["4.0.1 *"]), Ok(v(4, 0, 1)));
        assert_eq!(negotiate(["4.0.2 *", "4.0.1"]), Ok(HEADERS_VERSION));
        assert_eq!(negotiate(["5.0.0 *", "4.0.2", "4.0.1"]), Ok(HEADERS_VERSION));
        assert_eq!(negotiate(["4.0.1", "4.0.2"]), Ok(HEADERS_VERSION));
        assert_eq!(negotiate(["4.0.1", "5.0.0", "4.0.0"]), Ok(v(4, 0, 1)));
        assert_eq!(negotiate(["5.0.0 *", "4.0.1"]), Ok(v(4, 0, 1)));
        assert_eq!(negotiate(["5.0.0 *", "?", "3.1.6"]), Ok(v(3, 1, 6)));
        assert_eq!(negotiate([] as [&str; 0]), Ok(HEADERS_VERSION));
        assert_eq!(negotiate(["?", ""]), Ok(HEADERS_VERSION));
        assert!(negotiate(["5.0.0 *"]).is_err());
    }

    #[test]
    fn proxy_and_ui_default_on_and_parse_explicit_toggles() {
        assert!(parse_proxy_requested(None));
        assert!(parse_proxy_requested(Some("")));
        assert!(!parse_proxy_requested(Some("0")));
        assert!(!parse_proxy_requested(Some("off")));
        assert!(!parse_proxy_requested(Some("false")));
        assert!(!parse_proxy_requested(Some("NO")));
        assert!(parse_proxy_requested(Some("1")));
        assert!(parse_proxy_requested(Some(" 1 ")));
        assert!(parse_proxy_requested(Some("on")));
        assert!(parse_proxy_requested(Some("TRUE")));
        assert!(parse_proxy_requested(Some("yes")));
        assert!(parse_ui_composition(None));
        assert!(!parse_ui_composition(Some("0")));
        assert!(!parse_ui_composition(Some("off")));
        assert!(parse_ui_composition(Some("1")));
    }

    #[test]
    fn hdr_transfer_selects_pq_scrgb_and_srgb() {
        assert!(hdr_for(DXGI_FORMAT_R10G10B10A2_UNORM, true));
        assert!(!hdr_for(DXGI_FORMAT_R10G10B10A2_UNORM, false));
        assert!(hdr_for(DXGI_FORMAT_R16G16B16A16_FLOAT, false));
        assert!(!hdr_for(DXGI_FORMAT_R8G8B8A8_UNORM, true));

        let display = Some([0.05, 800.0, 400.0]);
        assert_eq!(
            transfer_and_luminance(DXGI_FORMAT_R10G10B10A2_UNORM, true, None),
            (TRANSFER_PQ, [0.0, 10000.0])
        );
        assert_eq!(
            transfer_and_luminance(DXGI_FORMAT_R10G10B10A2_UNORM, true, display),
            (TRANSFER_PQ, [0.05, 800.0])
        );
        assert_eq!(
            transfer_and_luminance(DXGI_FORMAT_R10G10B10A2_UNORM, false, display),
            (TRANSFER_SRGB, [0.0, 0.0])
        );
        assert_eq!(
            transfer_and_luminance(DXGI_FORMAT_R16G16B16A16_FLOAT, false, None),
            (TRANSFER_SCRGB, [0.0, 80.0])
        );
        assert_eq!(
            transfer_and_luminance(DXGI_FORMAT_R8G8B8A8_UNORM, true, display),
            (TRANSFER_SRGB, [0.0, 0.0])
        );
    }
}
