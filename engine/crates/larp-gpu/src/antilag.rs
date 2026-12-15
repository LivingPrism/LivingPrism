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

/// The SDK's modes (`ffx_antilag2_dx12.h`: 0 quiet, 1 on, 2 off).
const MODE_ON: u32 = 1;
const MODE_OFF: u32 = 2;

impl ApiDataV1 {
    fn mode(mode: u32) -> ApiDataV1 {
        ApiDataV1 { size: 32, version: 1, mode, control: std::ptr::null(), control_len: 0, max_fps: 0 }
    }
}

/// `IUnknown` + `Update`.
#[repr(C)]
struct Vtbl {
    _query: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    update: unsafe extern "system" fn(this: *mut c_void, data: *mut c_void) -> HRESULT,
}

struct Api(*mut c_void);
// SAFETY: driver interface is invoked serially at tick_start(), matching SDK rules.
unsafe impl Send for Api {}
// SAFETY: shared through the OnceLock; every call on it (`update`) is made
// with GIVING held, so no two overlap.
unsafe impl Sync for Api {}

impl Api {
    /// The SDK's `Update`: the mode (and no frame cap), once per frame.
    fn update(&self, mode: u32) -> HRESULT {
        let mut data = ApiDataV1::mode(mode);
        // SAFETY: live interface returned by AmdExtD3DCreateInterface; first word is its vtable;
        // `data` lives through the call.
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).update)(self.0, (&raw mut data).cast())
        }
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
    let Some(api) = api(false) else {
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
    let Some(api) = api(false) else {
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
    if fg_enabled() {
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

/// The driver's interface: `make` allows the first call to create it.
fn api(make: bool) -> Option<&'static Api> {
    let loaded = if make {
        API.get_or_init(|| {
            let made = crate::host::host()
                .map(|h| h.device.clone())
                .ok_or_else(|| "no host device".to_owned())
                .and_then(|device| create(&device));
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

fn create(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Result<Api, String> {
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
    let api = Api(out);
    let hr = api.update(MODE_ON);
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
    let run = should_run(wanted, fg_enabled());
    let mode = if run { MODE_ON } else { MODE_OFF };
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let given = GIVEN.load(Relaxed);
    // Off, and the driver already knows (or was never told): nothing more
    // to say.
    if !run && given != MODE_ON {
        return;
    }
    // Only a tick that runs Anti-Lag 2 may create the interface: frame
    // generation starting or the option going off uses the one there is.
    let fresh = run && API.get().is_none();
    let Some(api) = api(run) else {
        return;
    };
    // An interface made at this tick was given MODE_ON by `create`: that was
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
}
