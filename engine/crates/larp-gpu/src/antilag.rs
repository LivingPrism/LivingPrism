//! AMD Radeon Anti-Lag 2 (the F10 menu's option, or `LARP_ANTILAG2=1`; off
//! by default): asks the AMD driver (`amdxc64.dll`,
//! `AmdExtD3DCreateInterface`) to pace each frame's game tick right before
//! the title reads input.
//!
//! Ported from `eikkapine/jaxe` snapshot `amd` `09023980`, via RedHex
//! `9ef8e0d3`.
//!
//! The SDK asks for its `Update` immediately before the application reads
//! the frame's input, which for this title is the start of a game tick on
//! its update thread (`apps/larp` `hooks::ingame_ticking`, before
//! `reflex::tick_begin`). The submit thread runs the frame a tick or two
//! after the update that read the input, so a call there would pace the
//! wrong frame; the update thread is where Reflex sleeps for the same
//! reason ([`crate::reflex`]). Outside the game (menus, the loading screen)
//! no tick runs and the driver is not called: the last mode it was given
//! stands until the next tick.
//!
//! - Off by default: nothing is looked for, loaded or called until the
//!   option is asked for ([`set`], from the settings at start or from the
//!   menu while the title runs). The ask reaches the driver at the next
//!   game tick; turning it off gives the driver `MODE_OFF` at that tick,
//!   once, and then nothing more (the interface stays, unused).
//! - Automatically off while frame generation runs (Anti-Lag 2 and
//!   generated frames both pace the queue): the driver is told off once as
//!   soon as [`crate::dlssfg`] or Streamline's DLSS-G generates, and on
//!   again once it stops.
//! - A silent no-op, logged once, when the AMD driver extension is
//!   unavailable: a card of another make (`amdxc64.dll` not loaded) or a
//!   driver that does not export `AmdExtD3DCreateInterface`/refuses the
//!   interface. The tick path then costs one atomically-loaded flag.
//!
//! Windows only; on other targets the module is empty (the caller is the
//! Windows-only title hook in `apps/larp`).

#![cfg(windows)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{AcqRel, Acquire, Relaxed, Release}};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::core::{GUID, HRESULT, Interface};

/// `IAmdExtAntiLagApi` (`44085fbe-e839-40c5-bf38-0ebc5ab4d0a6`).
const IID_ANTI_LAG: GUID = GUID::from_u128(0x44085fbe_e839_40c5_bf38_0ebc5ab4d0a6);

/// SDK `APIData_v1`: 32 bytes.
#[repr(C)]
struct ApiDataV1 {
    size: u32,
    version: u32,
    /// [`MODE_ON`] or [`MODE_OFF`].
    mode: u32,
    control: *const u8,
    control_len: u32,
    max_fps: u32,
}
const _: () = assert!(std::mem::size_of::<ApiDataV1>() == 32);

/// SDK `APIData_v2`: 176 bytes. Frame generation's signals.
#[repr(C)]
struct ApiDataV2 {
    size: u32,
    version: u32,
    /// The SDK's `Flags` bit field: [`SIGNAL_FG_FRAME_TYPE`],
    /// [`IS_INTERPOLATED_FRAME`], [`SIGNAL_END_OF_FRAME`].
    flags: u32,
    frame_index: u64,
    reserved: [u64; 19],
}
const _: () = assert!(std::mem::size_of::<ApiDataV2>() == 176);
const _: () = assert!(std::mem::offset_of!(ApiDataV2, frame_index) == 16);

/// `APIData_v2::Flags` bits (bits 0 and 1 are unused).
const SIGNAL_FG_FRAME_TYPE: u32 = 1 << 2;
const IS_INTERPOLATED_FRAME: u32 = 1 << 3;
const SIGNAL_END_OF_FRAME: u32 = 1 << 5;

/// The SDK's modes (`ffx_antilag2_dx12.h`: 0 quiet, 1 on, 2 off).
const MODE_ON: u32 = 1;
const MODE_OFF: u32 = 2;

impl ApiDataV1 {
    fn mode(mode: u32) -> ApiDataV1 {
        let max_fps = if mode == MODE_ON { crate::frame::cap_fps() } else { 0 };
        ApiDataV1 { size: 32, version: 1, mode, control: std::ptr::null(), control_len: 0, max_fps }
    }
}

impl ApiDataV2 {
    fn flags(flags: u32) -> ApiDataV2 {
        ApiDataV2 { size: 176, version: 2, flags, frame_index: 0, reserved: [0; 19] }
    }
}

/// Whether AMD Anti-Lag 2 is currently armed (`MODE_ON`) on the driver.
/// Used by `Host::present` to coordinate queue depth and avoid double-pacing.
pub(crate) fn is_active() -> bool {
    GIVEN.load(Acquire) == MODE_ON
}

/// `IUnknown` + `Update`.
#[repr(C)]
struct Vtbl {
    _query: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    update: unsafe extern "system" fn(this: *mut c_void, data: *mut c_void) -> HRESULT,
}

// The AMD FSR swap-chain presenter calls the SDK's frame-type helper with this
// persistent 16-byte `AMD::AntiLag2DX12::Context` layout (`pAntiLagAPI`,
// `m_enabled`, `m_maxFPS`). That helper reads only the interface pointer; Rust
// owns the live mode.
#[repr(C)]
struct Api(*mut c_void, bool, u32);
const _: () = assert!(std::mem::size_of::<Api>() == 16);
// SAFETY: driver interface is invoked serially at tick_start(), matching SDK rules.
unsafe impl Send for Api {}
// SAFETY: shared through the OnceLock; mode changes are serialized with GIVING.
unsafe impl Sync for Api {}

impl Api {
    /// `UpdateAntiLagState` with `data`.
    fn call(&self, data: *mut c_void) -> HRESULT {
        // SAFETY: live interface returned by AmdExtD3DCreateInterface; first word is its vtable;
        // `data` lives through the call.
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).update)(self.0, data)
        }
    }

    /// The SDK's `Update`: the mode (and optional FPS cap), once per frame.
    fn update(&self, mode: u32) -> HRESULT {
        let mut data = ApiDataV1::mode(mode);
        self.call((&raw mut data).cast())
    }

    /// The SDK's `SetFrameGenParamsInternal`.
    fn signal(&self, flags: u32) -> HRESULT {
        let mut data = ApiDataV2::flags(flags);
        self.call((&raw mut data).cast())
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        // SAFETY: `Api` owns the one reference AmdExtD3DCreateInterface handed
        // out; releasing it once here frees an interface `create()` refused.
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).release)(self.0);
        }
    }
}

/// What the layer's settings ask for: off until they give a value (the
/// file, `LARP_ANTILAG2`, or the F10 menu, through `larp_hle::settings`).
static WANTED: AtomicBool = AtomicBool::new(false);
/// The mode last given to the driver ([`MODE_ON`] or [`MODE_OFF`]),
/// [`NONE`] before the first tick that gave one.
static GIVEN: AtomicU32 = AtomicU32::new(NONE);
/// The ask the driver was last given [`GIVEN`] for: whether the layer was
/// asked for Anti-Lag 2 at that call, which tells a change of the option
/// from one of frame generation in the log.
static ASKED: AtomicBool = AtomicBool::new(false);
const NONE: u32 = u32::MAX;
/// Serializes the driver's calls (the SDK's are not to overlap).
static GIVING: Mutex<()> = Mutex::new(());
/// Monotonic counter incremented on every active `tick_start()` (`MODE_ON`).
static TICK_GEN: AtomicU64 = AtomicU64::new(0);
/// Last [`TICK_GEN`] observed by [`on_present`].
static LAST_PRESENT_TICK: AtomicU64 = AtomicU64::new(0);
/// Consecutive presented frames seen without an accompanying `tick_start()`.
static IDLE_PRESENTS: AtomicU32 = AtomicU32::new(0);
/// True when [`disarm_on_idle_present`] sent `MODE_OFF` outside game ticks.
static IDLE_PAUSED: AtomicBool = AtomicBool::new(false);
/// Consecutive non-ticking presents (menus / loading screens) before disarming
/// `MODE_ON` -> `MODE_OFF` so the AMD driver cannot oscillate un-ticked presents.
const IDLE_PRESENT_LIMIT: u32 = 2;

/// Pure state transition for [`on_present`]: tracks consecutive presents that
/// had no intervening in-game tick and returns `(next_idle_count, should_disarm)`.
fn next_idle_presents(tick_gen: u64, last_seen_tick: u64, prev_idle: u32) -> (u32, bool) {
    if tick_gen != last_seen_tick {
        (0, false)
    } else {
        let next = prev_idle.saturating_add(1);
        (next, next >= IDLE_PRESENT_LIMIT)
    }
}

/// Immediately sends `MODE_OFF` to an already-armed AMD driver interface when
/// Anti-Lag 2 is disabled while outside `tick_start()` (e.g. in the Pause Menu).
fn disable_driver_if_active() {
    if GIVEN.load(Acquire) != MODE_ON {
        return;
    }
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if GIVEN.load(Acquire) != MODE_ON || WANTED.load(Relaxed) {
        return;
    }
    let Some(api) = api(false, MODE_OFF) else {
        return;
    };
    let hr = api.update(MODE_OFF);
    if hr.is_ok() {
        tracing::info!("Anti-Lag 2 off");
        ASKED.store(false, Relaxed);
        IDLE_PRESENTS.store(0, Release);
        IDLE_PAUSED.store(false, Release);
        GIVEN.store(MODE_OFF, Release);
    }
}

/// Disarms an armed (`MODE_ON`) driver interface when presents keep firing
/// without in-game ticks (`menus`, `loading screens`), leaving `WANTED` intact
/// so the next `tick_start()` seamlessly re-enables `MODE_ON`.
fn disarm_on_idle_present(expected_tick: u64) {
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if GIVEN.load(Acquire) != MODE_ON || TICK_GEN.load(Acquire) != expected_tick {
        return;
    }
    let Some(api) = api(false, MODE_OFF) else {
        return;
    };
    let hr = api.update(MODE_OFF);
    if hr.is_ok() {
        tracing::debug!("Anti-Lag 2: paused outside game ticks (MODE_OFF)");
        IDLE_PRESENTS.store(0, Release);
        IDLE_PAUSED.store(true, Release);
        GIVEN.store(MODE_OFF, Release);
    }
}

/// Called once per presented frame (`crate::host::Host::present`): if Anti-Lag 2
/// is currently armed (`MODE_ON`) and [`IDLE_PRESENT_LIMIT`] consecutive presents
/// arrive with no intervening [`tick_start`], immediately disarms `MODE_OFF` so
/// the AMD driver's frame pacer never oscillates against non-ticking menu presents.
/// Costs a single Acquire atomic load when Anti-Lag 2 is inactive.
pub(crate) fn on_present() {
    if GIVEN.load(Acquire) != MODE_ON {
        return;
    }
    let tick = TICK_GEN.load(Acquire);
    let last = LAST_PRESENT_TICK.swap(tick, AcqRel);
    let disarm = if tick != last {
        IDLE_PRESENTS.store(0, Release);
        false
    } else {
        let prev = IDLE_PRESENTS.fetch_add(1, AcqRel);
        next_idle_presents(tick, last, prev).1
    };
    if disarm {
        disarm_on_idle_present(tick);
    }
}

/// Asks for Anti-Lag 2 (`on`) or for it off, from any thread at any time:
/// the settings do this at start and the menu while the title runs. Turning it
/// off disarms an active driver immediately (even while paused); turning it on
/// reaches the driver at the next game tick, and while off nothing is loaded.
pub fn set(on: bool) {
    WANTED.store(on, Relaxed);
    if !on {
        disable_driver_if_active();
    }
}

/// For the settings menu: how Anti-Lag 2 stands now. Empty while it runs;
/// otherwise why it cannot, or where the last change went.
pub fn status() -> String {
    if !wanted() {
        return String::new();
    }
    // The driver's absence first: frame generation stopping would not help.
    if let Some(Err(why)) = API.get() {
        return larp_core::i18n::format("status.not_there", &[why]);
    }
    if fg_enabled() && !paired() {
        return larp_core::i18n::text("status.antilag2_frame_generation").to_owned();
    }
    match API.get() {
        Some(Ok(_)) if GIVEN.load(Relaxed) == MODE_ON => String::new(),
        _ => larp_core::i18n::text("status.antilag2_next_tick").to_owned(),
    }
}

pub(crate) fn should_run(wanted: bool, fg_enabled: bool) -> bool {
    wanted && !fg_enabled
}

/// Whether the AMD FSR swap-chain presenter has been registered with this
/// Anti-Lag 2 context (`bind_fsr_presenter`).
static PROXY_BOUND: AtomicBool = AtomicBool::new(false);

/// `LARP_ANTILAG2_FG=1`: opt-in pairing of Anti-Lag 2 with frame generation
/// (default off; with `LARP_FSR_FG_PROXY=1`, waits until `bind_fsr_presenter`
/// registers the Anti-Lag 2 context on AMD's swap chain).
fn pairing_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_ANTILAG2_FG").is_ok_and(|v| v.trim() == "1"))
}

fn paired() -> bool {
    if crate::fsrfg::proxy_active() && !PROXY_BOUND.load(Acquire) {
        return false;
    }
    pairing_requested()
}

fn wanted() -> bool {
    WANTED.load(Relaxed)
}

/// Whether frames are being generated: the same condition `crate::dlssfg`
/// takes its generation gate by, so Anti-Lag yields exactly while a
/// generated frame is pacing the queue.
///
/// - larp's own NGX/FSR path: a count was taken at a present
///   (`generated_each() != 0`);
/// - Streamline's DLSS-G: it owns the frame generation and a count is asked
///   for (`slfg::live() && dlssfg::asked_count() != 0`), since that backend
///   generates at each present without a count of ours.
fn fg_enabled() -> bool {
    crate::dlssfg::generated_each() != 0
        || (crate::slfg::live() && crate::dlssfg::asked_count() != 0)
}

/// The driver's interface, or why there is none; looked for at the first
/// tick that asks for it, and never while the option is off.
static API: OnceLock<Result<Api, String>> = OnceLock::new();

/// The driver's interface: `make` allows the first call to create it with `initial_mode`.
fn api(make: bool, initial_mode: u32) -> Option<&'static Api> {
    let loaded = if make {
        API.get_or_init(|| {
            let made = crate::host::host()
                .map(|h| h.device.clone())
                .ok_or_else(|| "no host device".to_owned())
                .and_then(|device| create(&device, initial_mode));
            match &made {
                Ok(_) => tracing::info!("Anti-Lag 2 active"),
                Err(why) => tracing::info!("Anti-Lag 2 requested but unavailable: {why}"),
            }
            made
        })
    } else {
        API.get()?
    };
    loaded.as_ref().ok()
}

fn create(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, initial_mode: u32) -> Result<Api, String> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows::core::s;
    type Create = unsafe extern "system" fn(
        outer: *mut c_void,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT;
    // SAFETY: queries already-loaded AMD D3D12 user-mode driver DLL.
    let module = unsafe { GetModuleHandleA(s!("amdxc64.dll")) }
        .map_err(|_| "amdxc64.dll not loaded".to_owned())?;
    // SAFETY: resolves documented AMD extension factory export.
    let proc = unsafe { GetProcAddress(module, s!("AmdExtD3DCreateInterface")) }
        .ok_or_else(|| "driver does not export AmdExtD3DCreateInterface".to_owned())?;
    // SAFETY: matches AMD Anti-Lag 2 SDK factory signature.
    let create_fn: Create = unsafe { std::mem::transmute(proc) };
    let mut out = std::ptr::null_mut();
    // SAFETY: host D3D12 device passed as outer IUnknown; out is local stack storage.
    let hr = unsafe { create_fn(device.as_raw(), &IID_ANTI_LAG, &mut out) };
    if hr.is_err() || out.is_null() {
        return Err(format!("driver returned no IAmdExtAntiLagApi ({hr:?})"));
    }
    let api = Api(out, false, 0);
    let hr = api.update(initial_mode);
    if hr.is_err() {
        return Err(format!("driver refused Anti-Lag 2 initialization ({hr:?})"));
    }
    Ok(api)
}

/// One game tick's start, on the title's update thread, before the tick
/// reads the pad: on while no frame is generated, told off once when
/// generation starts. The mode is given at every tick, as the SDK asks.
///
/// Outside the game there is no tick, so the driver is not called there;
/// the last mode it was given stands. Turning the option off (the menu) is
/// given at the next tick, once, and then nothing.
pub fn tick_start() {
    let wanted = wanted();
    // Off, and the driver is not on (never told, or already told off):
    // nothing to load or take back. This is all a tick costs without the
    // option, before and after it was ever on.
    if !wanted && GIVEN.load(Relaxed) != MODE_ON {
        return;
    }
    let run = should_run(wanted, fg_enabled() && !paired());
    let mode = if run { MODE_ON } else { MODE_OFF };
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let given = GIVEN.load(Relaxed);
    // Off, and the driver already knows (or was never told): nothing more
    // to say, unless `LARP_ANTILAG2_FG=1` still needs to initialize the driver
    // interface once so `bind_fsr_presenter` can register it.
    let need_init_for_pair = wanted && pairing_requested() && API.get().is_none();
    if !run && given != MODE_ON && !need_init_for_pair {
        return;
    }
    // Only a tick that runs Anti-Lag 2 (or initializes for paired FG) may create
    // the interface: frame generation starting or the option going off uses the
    // one there is.
    let should_create = run || need_init_for_pair;
    let fresh = should_create && API.get().is_none();
    let Some(api) = api(should_create, mode) else {
        return;
    };
    // An interface made at this tick was given `mode` by `create`: that was
    // this tick's Update, and a second would count as another frame.
    let hr = if fresh { HRESULT(0) } else { api.update(mode) };
    let was_idle = IDLE_PAUSED.swap(false, Relaxed);
    if hr.is_err() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(?hr, run, "Anti-Lag 2: the driver refused a tick's update (said once)"));
    } else if given != NONE && run != (given == MODE_ON) {
        if was_idle && run {
            tracing::debug!("Anti-Lag 2: resumed on game tick (MODE_ON)");
        } else if wanted != ASKED.load(Relaxed) {
            tracing::info!("Anti-Lag 2 {}", if run { "on" } else { "off" });
        } else {
            tracing::info!("Anti-Lag 2: frame generation {}", if run { "stopped, on again" } else { "started, off" });
        }
    }
    ASKED.store(wanted, Relaxed);
    if run {
        // Publish TICK_GEN and reset IDLE_PRESENTS BEFORE releasing GIVEN=MODE_ON
        // so `on_present()`'s Acquire load of `GIVEN` never observes stale tick
        // state on the first frame after arming/resuming.
        TICK_GEN.fetch_add(1, Release);
        IDLE_PRESENTS.store(0, Release);
    }
    GIVEN.store(mode, Release);
}

/// The interface while the driver was last given [`MODE_ON`] and the pairing
/// with frame generation is active: frame generation signals are sent only then.
fn running() -> Option<&'static Api> {
    if GIVEN.load(Acquire) != MODE_ON || !paired() {
        return None;
    }
    api(false, MODE_OFF)
}

/// Registers this Anti-Lag 2 context on AMD's DX12 FSR swap-chain proxy
/// (`SetPrivateData` forwards it to AMD's internal presenter).
pub(crate) fn bind_fsr_presenter(chain: &windows::Win32::Graphics::Dxgi::IDXGISwapChain3) -> bool {
    const KEY: GUID = GUID::from_u128(0x5083ae5b_8070_4fca_8ee5_3582dd367d13);
    #[repr(C)]
    struct PresenterData {
        context: *const Api,
        enabled: u8,
        padding: [u8; 7],
    }
    if !wanted() || !pairing_requested() {
        return false;
    }
    let Some(api) = api(false, MODE_OFF) else { return false };
    let data = PresenterData { context: api, enabled: 1, padding: [0; 7] };
    // SAFETY: DXGI copies the bytes; `API` is process-static and never freed.
    let result = unsafe { chain.SetPrivateData(&KEY, std::mem::size_of_val(&data) as u32, (&raw const data).cast()) };
    if result.is_ok() {
        PROXY_BOUND.store(true, Release);
        tracing::info!("Anti-Lag 2: registered with AMD's FSR presenter");
        true
    } else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(?result, "Anti-Lag 2: AMD FSR presenter registration failed"));
        false
    }
}

/// Clears the AMD FSR presenter binding when the proxy swap chain is dropped.
pub(crate) fn unbind_fsr_presenter() {
    PROXY_BOUND.store(false, Release);
}

/// The SDK's `MarkEndOfFrameRendering`: the title's frame is submitted and
/// frame generation is about to present it and the frames generated from it.
pub(crate) fn end_of_frame() {
    let Some(api) = running() else {
        return;
    };
    if fg_signals() & SIGNAL_END_OF_FRAME == 0 {
        return;
    }
    signal_said(api, SIGNAL_END_OF_FRAME, "end of frame");
}

/// The SDK's `SetFrameGenFrameType`: the present about to be made shows a
/// generated picture (`interpolated`) or the title's own.
pub(crate) fn frame_type(interpolated: bool) {
    let Some(api) = running() else {
        return;
    };
    if fg_signals() & SIGNAL_FG_FRAME_TYPE == 0 {
        return;
    }
    signal_said(api, frame_type_flags(interpolated), "frame type");
}

/// Which frame-generation signals are sent while Anti-Lag 2 is paired with
/// frame generation (`LARP_ANTILAG2_FG_SIGNALS`): `end` (default), `type`,
/// `both`, or `none`.
fn fg_signals() -> u32 {
    static WHICH: OnceLock<u32> = OnceLock::new();
    *WHICH.get_or_init(|| {
        let which = parse_fg_signals(std::env::var("LARP_ANTILAG2_FG_SIGNALS").ok().as_deref());
        tracing::info!(
            end_of_frame = which & SIGNAL_END_OF_FRAME != 0,
            frame_type = which & SIGNAL_FG_FRAME_TYPE != 0,
            "Anti-Lag 2: frame generation signals sent when paired (LARP_ANTILAG2_FG_SIGNALS)"
        );
        which
    })
}

fn parse_fg_signals(value: Option<&str>) -> u32 {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("type") => SIGNAL_FG_FRAME_TYPE,
        Some("both") => SIGNAL_FG_FRAME_TYPE | SIGNAL_END_OF_FRAME,
        Some("none") => 0,
        _ => SIGNAL_END_OF_FRAME,
    }
}

fn frame_type_flags(interpolated: bool) -> u32 {
    SIGNAL_FG_FRAME_TYPE | if interpolated { IS_INTERPOLATED_FRAME } else { 0 }
}

fn signal_said(api: &Api, flags: u32, what: &str) {
    let hr = api.signal(flags);
    if hr.is_err() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(?hr, what, "Anti-Lag 2: the driver refused a frame generation signal (said once)"));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GIVEN, IDLE_PRESENT_LIMIT, IDLE_PRESENTS, LAST_PRESENT_TICK, MODE_OFF, MODE_ON, NONE, TICK_GEN,
        next_idle_presents, on_present, set, should_run, wanted,
    };
    use std::sync::atomic::Ordering::{Acquire, Release};

    #[test]
    fn antilag2_starts_off_is_asked_and_yields_to_framegen() {
        // Off until the settings ask; asking loads nothing.
        assert!(!wanted());
        set(true);
        assert!(wanted());
        set(false);
        assert!(!wanted());

        assert!(!should_run(false, false));
        assert!(!should_run(false, true));
        assert!(should_run(true, false));
        assert!(!should_run(true, true));
    }

    #[test]
    fn idle_present_guard_disarms_only_after_consecutive_unticked_presents() {
        assert_eq!(IDLE_PRESENT_LIMIT, 2);
        // Normal gameplay: tick advances before each present -> never disarms.
        assert_eq!(next_idle_presents(1, 0, 0), (0, false));
        assert_eq!(next_idle_presents(2, 1, 0), (0, false));
        // Single unticked present (brief 2:1 jitter) -> counts 1, does not disarm yet.
        assert_eq!(next_idle_presents(2, 2, 0), (1, false));
        // Tick resumes before next present -> resets idle count.
        assert_eq!(next_idle_presents(3, 2, 1), (0, false));
        // Menu / loading screen: two consecutive unticked presents -> disarms cleanly.
        assert_eq!(next_idle_presents(3, 3, 0), (1, false));
        assert_eq!(next_idle_presents(3, 3, 1), (2, true));
    }

    #[test]
    fn release_ordering_publishes_tick_before_arming_given_for_on_present() {
        // Simulate tick_start() publishing TICK_GEN + IDLE_PRESENTS before GIVEN=MODE_ON,
        // and verify on_present() sees the new tick immediately with zero spurious idle count.
        GIVEN.store(MODE_OFF, Release);
        TICK_GEN.store(10, Release);
        LAST_PRESENT_TICK.store(10, Release);
        IDLE_PRESENTS.store(1, Release);

        // Publish order matching tick_start(): TICK_GEN & IDLE_PRESENTS before GIVEN=MODE_ON.
        TICK_GEN.fetch_add(1, Release);
        IDLE_PRESENTS.store(0, Release);
        GIVEN.store(MODE_ON, Release);

        on_present();
        assert_eq!(LAST_PRESENT_TICK.load(Acquire), 11);
        assert_eq!(IDLE_PRESENTS.load(Acquire), 0);

        // Clean up static state for test isolation.
        GIVEN.store(NONE, Release);
        TICK_GEN.store(0, Release);
        LAST_PRESENT_TICK.store(0, Release);
        IDLE_PRESENTS.store(0, Release);
    }

    #[test]
    fn frame_generation_signals_match_the_sdk_bit_field() {
        use super::{IS_INTERPOLATED_FRAME, SIGNAL_END_OF_FRAME, SIGNAL_FG_FRAME_TYPE, frame_type_flags, parse_fg_signals};
        assert_eq!(SIGNAL_FG_FRAME_TYPE, 0b0000_0100);
        assert_eq!(IS_INTERPOLATED_FRAME, 0b0000_1000);
        assert_eq!(SIGNAL_END_OF_FRAME, 0b0010_0000);
        assert_eq!(frame_type_flags(true), 0b1100);
        assert_eq!(frame_type_flags(false), 0b0100);
        assert_eq!(parse_fg_signals(None), SIGNAL_END_OF_FRAME);
        assert_eq!(parse_fg_signals(Some("")), SIGNAL_END_OF_FRAME);
        assert_eq!(parse_fg_signals(Some(" end ")), SIGNAL_END_OF_FRAME);
        assert_eq!(parse_fg_signals(Some("TYPE")), SIGNAL_FG_FRAME_TYPE);
        assert_eq!(parse_fg_signals(Some("both")), SIGNAL_FG_FRAME_TYPE | SIGNAL_END_OF_FRAME);
        assert_eq!(parse_fg_signals(Some("none")), 0);
    }
}
