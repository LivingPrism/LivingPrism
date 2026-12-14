//! Direct 1:1 mouse camera (`LARP_MOUSE_CAMERA=direct`, default on when MnK is
//! active), for build 1.0.2.1 (RVAs from the preferred base `0x140000000`). Set
//! `LARP_MOUSE_CAMERA=stick` (or `0`/`off`) to restore emulated right-stick
//! camera control (`gameinput::mouse`).
//!
//! Ported from Darner (`crates/darner-hle/src/mousehook.rs`, GPL-3.0,
//! TrustNo1, git.gtahub.st/trustno1/Darner): the look hook and the radial
//! wheel check.
//!
//! Hooks `look_pull` (`0x140e4e3d0`), the one consumer that fills the
//! `LookInputBlock` `(dHeading, dPitch)` radian deltas for both of the
//! title's look cameras. When it returns, the raw mouse motion since the last
//! call, times the sensitivity and the title's own zoom scale (`[block +
//! 0x30]`, `[block + 0x34]`), is added to the deltas `[block + 0x00]`
//! (heading) and `[block + 0x04]` (pitch): no stick, no dead zone, no
//! smoothing, no acceleration. While the weapon / radio wheel is open, or
//! the title has not asked for the camera lately (menus, the map), the mouse
//! goes to the right stick as before. Nothing is hooked unless the hook's
//! prologue matches that build's bytes.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use larp_loader::callhook::{self, Regs};

use crate::modules::gameinput::mouse;

const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];

const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const PHOTO_MODE_MS: usize = 0x0692_cf48;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;
// Read-only `CLoadingScreens` & boot-flow globals (build 1.0.2.1; ZERO hooks required).
const LOADING_STATE: usize = 0x0745_3ed0;
const LOADING_VISIBLE: usize = 0x0745_3ee0;
const LOADING_SHUTDOWN_REQ: usize = 0x0745_3f08;
const LOADING_SUPPRESSED: usize = 0x0745_5660;
const BOOT_STATE: usize = 0x098f_828c; // u32: 0x0D = interactive boot_flow / Title / Account Picker loop
const POST_BOOT_FLAG: usize = 0x0712_75b8; // u32: != 0 once initial boot passes into boot_flow
const BOOT_STATE_INTERACTIVE: u32 = 0x0d;

const HUD_QUICK_SELECT: u32 = 0x2c79_0e9c; // joaat("hud_quick_select"): weapon / equipment / radio wheel
const HUD_PAUSE_MENU: u32 = 0x01c4_6ad2; // joaat("pause_menu")
const HUD_HELP_MENU: u32 = 0xd18a_333e; // joaat("help_menu"): Pause -> HELP
const HUD_SAVELOAD_MENU: u32 = 0xb166_58e1; // joaat("saveload_menu"): Pause -> GAME
const HUD_SETTINGS_MENU: u32 = 0x7241_7e17; // joaat("settings_menu")
const HUD_PAUSE_SUBAPP: u32 = 0x7b28_cd27; // Pause sub-app / Roster
const HUD_SHOP_MENU: u32 = 0x4ce0_2008; // joaat("shop_menu")
const HUD_CELLPHONE: u32 = 0xc44a_10d7; // joaat("cellphone")
const HUD_CELLPHONE_CAMERA: u32 = 0x85f4_84de; // joaat("cellphone_camera")
const HUD_BRIEF: u32 = 0xb417_57a6; // joaat("brief")
const HUD_PROGRESS: u32 = 0x40f5_7733; // joaat("progress")
const HUD_BOOT_FLOW: u32 = 0xbaab_6434; // joaat("boot_flow"): interactive Title / Landing screen
const HUD_LANDING_COMPANION: u32 = 0x8d41_e8ea; // Landing companion UIApp
const HUD_BOOT_SUBAPP: u32 = 0x9ad0_90d9; // boot_flow sub-app
const HUD_CREDITS: u32 = 0xa053_bda2; // joaat("credits")
const HUD_SOCIAL_MENU: u32 = 0x9690_7bfc; // joaat("social_menu")
const HUD_ROCKSTAR_STORE: u32 = 0x8997_9773; // joaat("rockstar_store")
const HUD_LOBBY_MENU: u32 = 0x8bfd_eba1; // joaat("lobby_menu")
const HUD_ROCKSTAR_EDITOR: u32 = 0x0017_1652; // joaat("rockstar_editor")
const HUD_WORLD_MAP: u32 = 0x8646_b488; // joaat("world_map")
const HUD_PHOTO_MODE: u32 = 0x4400_59d3; // joaat("photo_mode")

/// Interactive frontend UIApps that render ON TOP OF still-active `CLoadingScreens`
/// (`0x021B7530`): whenever any of these is running (`state == 2`), our custom
/// loading slideshow fades out so the interactive Title/Landing or Main Menu
/// Settings screen is never covered. `HUD_BOOT_SUBAPP` stays out of this list
/// so standby sub-app state cannot suppress Post-Landing Save Load.
const INTERACTIVE_FRONTEND_HASHES: &[u32] = &[
    HUD_BOOT_FLOW,
    HUD_LANDING_COMPANION,
    HUD_SETTINGS_MENU,
];

/// Binary-verified Pause & Frontend UIApps that receive `UiThemeMode::FullMenu`
/// (Matte Charcoal & Warm Gold). Gameplay overlays (`hud_quick_select`, `cellphone`,
/// `cellphone_camera`, `shop_menu`, ATM/laptop/arcade) are strictly excluded.
const FULL_MENU_HASHES: &[u32] = &[
    HUD_PAUSE_MENU,
    HUD_HELP_MENU,
    HUD_SAVELOAD_MENU,
    HUD_SETTINGS_MENU,
    HUD_PAUSE_SUBAPP,
    HUD_BRIEF,
    HUD_PROGRESS,
    HUD_BOOT_FLOW,
    HUD_LANDING_COMPANION,
    HUD_BOOT_SUBAPP,
    HUD_CREDITS,
    HUD_SOCIAL_MENU,
    HUD_ROCKSTAR_STORE,
    HUD_LOBBY_MENU,
    HUD_ROCKSTAR_EDITOR,
];

/// Gameplay HUD overlays strictly excluded from menu charcoal recoloring.
const GAMEPLAY_OVERLAY_HASHES: &[u32] = &[
    HUD_QUICK_SELECT,
    HUD_CELLPHONE,
    HUD_CELLPHONE_CAMERA,
    HUD_SHOP_MENU,
];

/// Release hold (`140 ms`) applied ONLY on `FullMenu -> Off` so Scaleform's
/// 1–4 closing fade-out frames when pressing Circle/B stay Matte Charcoal
/// instead of flashing purple (0 ms delay on entry, Map/PhotoMode exits, or load).
const FULL_MENU_RELEASE_HOLD_US: u64 = 140_000;

/// Radians per mouse count at `sensitivity = 1.0` (Darner's default).
const DEFAULT_CAMERA_SENS: f32 = 0.0015;
/// The camera counts as live while the title asked for it this recently.
const LIVE_US: u64 = 100_000;
/// A second look camera that asks within this time gets the same motion.
const BLEND_US: u64 = 1_500;
/// Maximum age of the cached radial-wheel hint before falling back to a live HUD check.
const RADIAL_HINT_MAX_AGE_US: u64 = 50_000;

/// The image, once the look hook is in (0: not hooked).
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Verified build 1.0.2.1 image base (recorded unconditionally even when direct
/// mouse camera is disabled, so controller players still get Pause UI detection).
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
/// True while `CSettingsScreen` is active (driven by `OnEnter` / `Shutdown` detours).
static SETTINGS_SCREEN_ACTIVE: AtomicBool = AtomicBool::new(false);
static AFTER: AtomicUsize = AtomicUsize::new(0);
/// Cached radial-wheel flag refreshed on the 8 ms poll so `look_returned` avoids
/// walking the HUD table on the camera thread.
static RADIAL_WHEEL_CACHED: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// Mouse counts not yet given to the camera.
static CAM_DX: AtomicI32 = AtomicI32::new(0);
static CAM_DY: AtomicI32 = AtomicI32::new(0);
/// When the title last asked for the camera (µs since [`START`]; 0: never).
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
/// `(block, when, dx, dy)` of the last hand-out, for the second camera.
static BLEND_LATCH: Mutex<(usize, u64, i32, i32)> = Mutex::new((0, 0, 0, 0));
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn parse_direct_camera(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => !matches!(v.as_str(), "0" | "off" | "false" | "no" | "stick" | "emulated"),
    }
}

/// Direct 1:1 mouse camera is on by default when mouse and keyboard are active,
/// unless opted out via `LARP_MOUSE_CAMERA=stick|0|off|false|emulated`.
static WANTED: LazyLock<bool> = LazyLock::new(|| {
    mouse::mnk_enabled() && parse_direct_camera(std::env::var("LARP_MOUSE_CAMERA").ok().as_deref())
});
/// Radians per count at `sensitivity = 1.0` (`LARP_MOUSE_CAMERA_SENS`).
static CAMERA_SENS: LazyLock<f32> = LazyLock::new(|| {
    std::env::var("LARP_MOUSE_CAMERA_SENS")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.00005..=0.05).contains(v))
        .unwrap_or(DEFAULT_CAMERA_SENS)
});

thread_local! {
    /// Calls of `look_pull` under way on this thread: `(real_ret, block)`.
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// The mapped image's size, from its headers.
fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes(base: usize, rva: usize, n: usize) -> Vec<u8> {
    if rva.saturating_add(n) > image_size(base) {
        return Vec::new();
    }
    // SAFETY: inside the mapped image, whose headers gave its size.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }.to_vec()
}

/// Whether the direct 1:1 mouse camera hook is installed (`LARP_MOUSE_CAMERA=direct`).
pub fn active() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// Refreshes the cached radial-wheel state from the 8 ms input poll thread.
pub fn refresh_radial_wheel_cache() -> bool {
    let open = is_radial_wheel_active();
    RADIAL_WHEEL_CACHED.store(open, Ordering::Relaxed);
    RADIAL_WHEEL_CACHED_US.store(now_us(), Ordering::Release);
    open
}

fn cached_radial_wheel_active() -> bool {
    let last = RADIAL_WHEEL_CACHED_US.load(Ordering::Acquire);
    if last != 0 && now_us().saturating_sub(last) <= RADIAL_HINT_MAX_AGE_US {
        RADIAL_WHEEL_CACHED.load(Ordering::Relaxed)
    } else {
        is_radial_wheel_active()
    }
}

/// Raw mouse motion (counts), from `WM_INPUT` while the mouse is captured.
pub fn add_motion(dx: i32, dy: i32) {
    if BASE.load(Ordering::Relaxed) != 0 {
        CAM_DX.fetch_add(dx, Ordering::Relaxed);
        CAM_DY.fetch_add(dy, Ordering::Relaxed);
    }
}

/// Drops motion not yet given to the camera (the mouse was let go).
pub fn clear_motion() {
    CAM_DX.store(0, Ordering::Relaxed);
    CAM_DY.store(0, Ordering::Relaxed);
}

/// Whether the mouse turns the camera directly now: the hook is in, the
/// title asked for the camera lately, and no weapon / radio wheel is open.
/// Otherwise the mouse goes to the right stick.
pub fn camera_live() -> bool {
    if BASE.load(Ordering::Relaxed) == 0 || mouse::right_stick_mouse_active() {
        return false;
    }
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    last != 0 && now_us().saturating_sub(last) < LIVE_US && !cached_radial_wheel_active()
}

/// The motion since the last hand-out; repeated for the second camera that
/// asks within [`BLEND_US`]. Motion gathered while the camera was not asked
/// for (menus, the map) is dropped, so the view does not jump afterwards.
fn take_motion(block: usize) -> (i32, i32) {
    let now = now_us();
    let last = LAST_LOOK_US.swap(now, Ordering::Relaxed);
    let mut latch = BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (last_block, last_us, last_dx, last_dy) = *latch;
    if block != last_block && last_block != 0 && now.saturating_sub(last_us) < BLEND_US {
        return (last_dx, last_dy);
    }
    let dx = CAM_DX.swap(0, Ordering::AcqRel);
    let dy = CAM_DY.swap(0, Ordering::AcqRel);
    let (dx, dy) = if last == 0 || now.saturating_sub(last) >= LIVE_US { (0, 0) } else { (dx, dy) };
    *latch = (block, now, dx, dy);
    (dx, dy)
}

unsafe extern "C" fn look_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let regs = unsafe { &mut *regs };
    let block = regs.rcx;
    if !ptr_ok(block) {
        return;
    }
    LOOK_CALLS.with(|c| c.borrow_mut().push((regs.ret, block)));
    regs.ret = AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::hook_return_lost("the mouse look hook (mousehook)");
    };
    // SAFETY: `after_code`'s return-address slot on the stack.
    unsafe { *slot = ret };

    if !mouse::mouse_captured() {
        clear_motion();
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        return;
    }
    if cached_radial_wheel_active() || mouse::right_stick_mouse_active() {
        clear_motion();
        // Keep `LAST_LOOK_US` fresh while the title is actively calling `look_pull`
        // so releasing Alt / drag / radial wheel hands back directly to `camera_live()`
        // without a 1-poll fallback into `smooth_mouse_stick`.
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        return;
    }
    let (dx, dy) = take_motion(block as usize);
    if dx == 0 && dy == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        let base = BASE.load(Ordering::Relaxed);
        let sens = *CAMERA_SENS * mouse::camera_look_sensitivity();
        let invert_y = mouse::look_invert_y();
        // SAFETY: `block` is the live `LookInputBlock` whose callee just
        // filled `+0x00..+0x38`; `base + ENGINE_TIME_MS` lies inside mapped `.data`.
        unsafe {
            let zoom_x = (block as *const u8).add(0x30).cast::<f32>().read_unaligned();
            let zoom_y = (block as *const u8).add(0x34).cast::<f32>().read_unaligned();
            let sx = if zoom_x.is_finite() && (0.02..=2.0).contains(&zoom_x) { zoom_x } else { 1.0 };
            let sy = if zoom_y.is_finite() && (0.02..=2.0).contains(&zoom_y) { zoom_y } else { 1.0 };
            // Z up, right handed: the mouse right (+dx) turns clockwise
            // (-heading), the mouse up (-dy) raises the pitch.
            let dh = -(dx as f32) * sens * sx;
            let dp = if invert_y { dy as f32 } else { -(dy as f32) } * sens * sy;
            let heading_ptr = (block as *mut u8).cast::<f32>();
            let pitch_ptr = (block as *mut u8).add(0x04).cast::<f32>();
            let cur_h = heading_ptr.read_unaligned();
            let cur_p = pitch_ptr.read_unaligned();
            heading_ptr.write_unaligned(if cur_h.is_finite() { cur_h + dh } else { dh });
            pitch_ptr.write_unaligned(if cur_p.is_finite() { cur_p + dp } else { dp });
            // The block's "looked lately" fields, as a stick that moved.
            let now_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            (block as *mut u8).add(0x8c).cast::<f32>().write_unaligned(1.0);
            (block as *mut u8).add(0x90).cast::<u32>().write_unaligned(now_ms);
            (block as *mut u8).add(0x94).write(1);
        }
    });
}

/// Whether the HUD component `hash` is shown, from the HUD manager's sorted
/// table (`count` entries at `entries`).
unsafe fn hud_comp_visible(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        // SAFETY: the caller checked `entries` points at a table of `count` entries.
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: each pointer is checked before it is read through.
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl)
                        || ((vtbl + 0x28) as *const u64).read_unaligned()
                            != (base + HUD_STD_STATE_VFN) as u64
                    {
                        return false;
                    }
                    if ((comp + 0x3a) as *const u8).read() != 2
                        || ((comp + 0x38) as *const u16).read_unaligned() != 0
                    {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// Binary-searches `entries[..count]` for `hash` and verifies `comp`, its
/// standard HUD vtable slot `+0x28`, visibility flags at `+0x34`, and `state`
/// at `+0x3a` against `state_ok` (without requiring `[comp + 0x38] == 0`).
unsafe fn hud_comp_matches_state(
    base: usize,
    entries: u64,
    count: usize,
    hash: u32,
    state_ok: impl FnOnce(u8) -> bool,
) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        // SAFETY: the caller checked `entries` points at a table of `count` entries.
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: each pointer is checked before it is read through.
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl)
                        || ((vtbl + 0x28) as *const u64).read_unaligned()
                            != (base + HUD_STD_STATE_VFN) as u64
                    {
                        return false;
                    }
                    let state = ((comp + 0x3a) as *const u8).read();
                    if !state_ok(state) {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// Whether the HUD component `hash` is active or closing (`matches!(state, 2..=3)`,
/// matching Rockstar's `IsAppActiveOrClosing @ 0x04E236F0`; state `1` is dormant/standby),
/// without requiring `[comp + 0x38] == 0`.
unsafe fn hud_comp_active_or_closing(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    // SAFETY: forwarded from caller with identical table invariants.
    unsafe { hud_comp_matches_state(base, entries, count, hash, |s| matches!(s, 2..=3)) }
}

/// Whether the HUD component `hash` is actively running (`state == 2`, matching
/// Rockstar's `IsAppRunning @ 0x05229600`), without requiring `[comp + 0x38] == 0`.
unsafe fn hud_comp_running(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    // SAFETY: forwarded from caller with identical table invariants.
    unsafe { hud_comp_matches_state(base, entries, count, hash, |s| s == 2) }
}

/// The HUD table, when it is there: `(entries, count)`.
unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
    // SAFETY: `base + UI_HUD_MGR` lies in the known build's `.data`; the
    // manager is checked before it is read through.
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

/// Whether the title shows its weapon / equipment / radio wheel
/// (`hud_quick_select`), and no pause or shop menu.
pub fn is_radial_wheel_active() -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    // SAFETY: `BASE` is set only for the known build; the RVAs lie in its `.data`.
    unsafe {
        if *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
        {
            return false;
        }
        if let Some((entries, count)) = hud_table(base) {
            if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, count, HUD_SHOP_MENU)
            {
                return false;
            }
            return hud_comp_visible(base, entries, count, HUD_QUICK_SELECT);
        }
    }
    false
}

/// Records whether GTA VI's native `CSettingsScreen` is currently open
/// (`OnEnter @ 0x023A5490` -> `true`, `Shutdown @ 0x023A59A0` -> `false`) and
/// immediately updates the GPU Charcoal/Gold Pause & Settings UI theme flag.
pub fn set_settings_screen_active(active: bool) {
    SETTINGS_SCREEN_ACTIVE.store(active, Ordering::Release);
    refresh_ui_theme();
}

/// Whether GTA VI's native Pause Menu HUD component (`joaat("pause_menu")`) is
/// currently visible (build 1.0.2.1). Safe read-only check; returns `false` on
/// unknown builds or before UI manager initialization.
pub fn is_pause_menu_visible() -> bool {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    // SAFETY: `IMAGE_BASE` is stored only after verifying the 1.0.2.1 signature;
    // `hud_table` and `hud_comp_visible` validate every pointer before deref.
    unsafe {
        if let Some((entries, count)) = hud_table(base) {
            return hud_comp_visible(base, entries, count, HUD_PAUSE_MENU);
        }
    }
    false
}

/// Pure policy helper for `CLoadingScreens` activity (read-only globals).
/// `ms_state >= 2` covers initial boot/standard loads; `ms_state == 1 && post_boot`
/// covers post-landing Story/Save loads once `POST_BOOT_FLAG` (`0x0712_75b8`) is set.
fn loading_screen_active_from(
    ms_state: u32,
    ms_visible: bool,
    shutdown_req: bool,
    suppressed: bool,
    post_boot: bool,
) -> bool {
    ms_visible && !shutdown_req && !suppressed && (ms_state >= 2 || (ms_state == 1 && post_boot))
}

/// Reads `CLoadingScreens` state from verified 1.0.2.1 `.data` globals (ZERO hooks).
pub fn is_loading_screen_active() -> bool {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    // SAFETY: `IMAGE_BASE` is stored only after verifying build 1.0.2.1; all 5 RVAs
    // sit inside its mapped `.data` section (`< 0x0B06D000`).
    unsafe {
        let state = ((base + LOADING_STATE) as *const u32).read_unaligned();
        let visible = ((base + LOADING_VISIBLE) as *const u8).read() != 0;
        let shutdown_req = (((base + LOADING_SHUTDOWN_REQ) as *const u8).read() & 1) != 0;
        let suppressed = (((base + LOADING_SUPPRESSED) as *const u8).read() & 1) != 0;
        let post_boot = ((base + POST_BOOT_FLAG) as *const u32).read_unaligned() != 0;
        loading_screen_active_from(state, visible, shutdown_req, suppressed, post_boot)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct UiScreenSnapshot {
    loading_active: bool,
    settings_open: bool,
    map_open: bool,
    photo_mode: bool,
    full_menu_comp: bool,
    menu_pause: bool,
    ui_frontend: bool,
    gameplay_overlay: bool,
}

/// Pure policy helper mapping live GTA VI UI screen state -> `larp_gpu::UiThemeMode`.
/// Guarantees `UiThemeMode::Off` (`0.000 ms`, 0 pixels touched) during 3D gameplay,
/// Weapon Wheel, Cellphone, Shop, and Loading Screen.
fn classify_ui_theme(s: UiScreenSnapshot) -> larp_gpu::UiThemeMode {
    if s.loading_active {
        return larp_gpu::UiThemeMode::Off;
    }
    if s.map_open {
        return larp_gpu::UiThemeMode::MapTheme;
    }
    if s.photo_mode {
        return larp_gpu::UiThemeMode::PhotoMode;
    }
    if s.settings_open || s.full_menu_comp {
        return larp_gpu::UiThemeMode::FullMenu;
    }
    if s.gameplay_overlay {
        return larp_gpu::UiThemeMode::Off;
    }
    if s.menu_pause || s.ui_frontend {
        return larp_gpu::UiThemeMode::FullMenu;
    }
    larp_gpu::UiThemeMode::Off
}

/// Suppresses custom loading slides whenever an interactive frontend UIApp
/// (`boot_flow`, Landing companion, `settings_menu`, `boot_flow` sub-app) is
/// running on top of still-active `CLoadingScreens`.
fn effective_loading_active(raw_loading_active: bool, interactive_frontend: bool) -> bool {
    raw_loading_active && !interactive_frontend
}

/// Pure hysteresis state holding `FullMenu` for `140 ms` strictly on
/// `FullMenu -> Off` transitions so Scaleform closing frames never flash purple.
#[derive(Clone, Copy, Debug, Default)]
struct ThemeReleaseHold {
    prev_raw: u8,
    hold_until_us: u64,
}

impl ThemeReleaseHold {
    fn apply(
        &mut self,
        raw: larp_gpu::UiThemeMode,
        loading_active: bool,
        now_us: u64,
    ) -> larp_gpu::UiThemeMode {
        use larp_gpu::UiThemeMode;
        if loading_active {
            self.prev_raw = UiThemeMode::Off as u8;
            self.hold_until_us = 0;
            return UiThemeMode::Off;
        }
        match raw {
            UiThemeMode::FullMenu => {
                self.prev_raw = UiThemeMode::FullMenu as u8;
                self.hold_until_us = 0;
                UiThemeMode::FullMenu
            }
            UiThemeMode::MapTheme | UiThemeMode::PhotoMode => {
                self.prev_raw = raw as u8;
                self.hold_until_us = 0;
                raw
            }
            UiThemeMode::Off => {
                if self.prev_raw == UiThemeMode::FullMenu as u8 {
                    self.prev_raw = UiThemeMode::Off as u8;
                    self.hold_until_us = now_us.saturating_add(FULL_MENU_RELEASE_HOLD_US);
                    UiThemeMode::FullMenu
                } else if self.hold_until_us != 0 && now_us < self.hold_until_us {
                    UiThemeMode::FullMenu
                } else {
                    self.prev_raw = UiThemeMode::Off as u8;
                    self.hold_until_us = 0;
                    UiThemeMode::Off
                }
            }
        }
    }
}

static THEME_HOLD: Mutex<ThemeReleaseHold> = Mutex::new(ThemeReleaseHold {
    prev_raw: 0,
    hold_until_us: 0,
});

/// Once-per-present-frame tick registered via `larp_gpu::on_present_tick`.
/// Polls read-only `CLoadingScreens`, HUD components, Map, and Photo Mode
/// globals so Loading Screen, Pause/Settings/Help/Game/Brief/Progress/Boot/Credits,
/// World Map, and Photo Mode update on the very first frame (controller or MnK).
pub fn present_tick() {
    let settings_open = SETTINGS_SCREEN_ACTIVE.load(Ordering::Acquire);
    let base = IMAGE_BASE.load(Ordering::Acquire);
    let now = now_us();
    if base == 0 {
        larp_gpu::set_loading_screen_active(false);
        let raw = if settings_open {
            larp_gpu::UiThemeMode::FullMenu
        } else {
            larp_gpu::UiThemeMode::Off
        };
        let mode = THEME_HOLD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .apply(raw, false, now);
        larp_gpu::set_ui_theme_mode(mode);
        return;
    }

    // Inspect `BOOT_STATE` and `hud_table` FIRST so interactive frontend screens
    // (`boot_flow` / Title "PLAYER ✕" or Main Menu Settings) running on top of
    // still-active `CLoadingScreens` fade out custom loading slides immediately,
    // while dormant standby (`state == 1`) after pressing X allows Save Load slides.
    // SAFETY: `IMAGE_BASE` is verified build 1.0.2.1; `BOOT_STATE` lies in `.data`
    // (`< 0x0B06D000`) and pointers are validated in `hud_table` / `hud_comp_running`.
    let boot_state = unsafe { ((base + BOOT_STATE) as *const u32).read_unaligned() };
    let hud_tbl = unsafe { hud_table(base) };
    let interactive_frontend = settings_open
        || boot_state == BOOT_STATE_INTERACTIVE
        || hud_tbl.is_some_and(|(entries, count)| {
            INTERACTIVE_FRONTEND_HASHES
                .iter()
                .any(|&h| unsafe { hud_comp_running(base, entries, count, h) })
        });
    let loading_active = effective_loading_active(is_loading_screen_active(), interactive_frontend);
    larp_gpu::set_loading_screen_active(loading_active);

    let mut snap = UiScreenSnapshot {
        loading_active,
        settings_open,
        map_open: crate::mapmouse::is_map_active(),
        ..Default::default()
    };

    if !loading_active {
        // SAFETY: `IMAGE_BASE` is verified build 1.0.2.1; pointers validated in `hud_table`/helpers.
        unsafe {
            let eng_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            let photo_ms = ((base + PHOTO_MODE_MS) as *const u32).read_unaligned();
            if photo_ms != 0 && eng_ms.wrapping_sub(photo_ms) <= 120 {
                snap.photo_mode = true;
            }
            snap.menu_pause = ((base + MENU_PAUSE) as *const u8).read() != 0;
            snap.ui_frontend = ((base + UI_FRONTEND_ACTIVE) as *const u8).read() != 0;
            if let Some((entries, count)) = hud_tbl {
                if hud_comp_visible(base, entries, count, HUD_WORLD_MAP) {
                    snap.map_open = true;
                }
                if hud_comp_visible(base, entries, count, HUD_PHOTO_MODE) {
                    snap.photo_mode = true;
                }
                if FULL_MENU_HASHES
                    .iter()
                    .any(|&h| hud_comp_active_or_closing(base, entries, count, h))
                {
                    snap.full_menu_comp = true;
                }
                if GAMEPLAY_OVERLAY_HASHES
                    .iter()
                    .any(|&h| hud_comp_visible(base, entries, count, h))
                {
                    snap.gameplay_overlay = true;
                }
            }
        }
    }

    let raw = classify_ui_theme(snap);
    let mode = THEME_HOLD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .apply(raw, loading_active, now);
    larp_gpu::set_ui_theme_mode(mode);
}

/// Refreshes the lock-free `LivingPrism` UI theme & loading screen state immediately.
pub fn refresh_ui_theme() {
    present_tick();
}

/// Places the look hook when `LARP_MOUSE_CAMERA=direct` and the image is
/// build 1.0.2.1 (its hook's prologue matches).
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    let found = bytes(base, LOOK_PULL, LOOK_PULL_PROLOGUE.len());
    if found != LOOK_PULL_PROLOGUE {
        if *WANTED {
            tracing::warn!(
                ?found,
                "mouse camera: the title's look function differs (another build?): the mouse stays on the right stick"
            );
        }
        return;
    }
    // Build 1.0.2.1 verified: record image base for Pause Menu UI theme detection
    // even when direct mouse camera is disabled (e.g. controller-only play).
    IMAGE_BASE.store(base, Ordering::Release);
    if !*WANTED {
        return;
    }
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "mouse camera: no direct camera (after_stub failed)");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `hook_entry` checks the 8-byte prologue again.
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => tracing::info!(
            at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
            radians_per_count = *CAMERA_SENS,
            "mouse camera: direct 1:1 camera hook installed (LARP_MOUSE_CAMERA=direct)"
        ),
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(error = %e, "mouse camera: hook not placed; the mouse stays on the right stick");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_direct_camera;

    #[test]
    fn direct_camera_defaults_on_with_stick_opt_out() {
        assert!(parse_direct_camera(None));
        assert!(parse_direct_camera(Some("")));
        assert!(parse_direct_camera(Some("direct")));
        assert!(parse_direct_camera(Some("1")));
        assert!(parse_direct_camera(Some("native")));
        assert!(!parse_direct_camera(Some("stick")));
        assert!(!parse_direct_camera(Some("emulated")));
        assert!(!parse_direct_camera(Some("0")));
        assert!(!parse_direct_camera(Some("off")));
        assert!(!parse_direct_camera(Some("false")));
        assert!(!parse_direct_camera(Some(" OFF ")));
    }

    #[test]
    fn camera_live_is_true_immediately_after_fresh_last_look() {
        let prev_base = super::BASE.swap(0x1000, std::sync::atomic::Ordering::SeqCst);
        let prev_last = super::LAST_LOOK_US.swap(super::now_us(), std::sync::atomic::Ordering::SeqCst);
        let prev_wheel = super::RADIAL_WHEEL_CACHED.swap(false, std::sync::atomic::Ordering::SeqCst);
        let prev_wheel_us = super::RADIAL_WHEEL_CACHED_US.swap(super::now_us(), std::sync::atomic::Ordering::SeqCst);
        let live = super::camera_live();
        super::BASE.store(prev_base, std::sync::atomic::Ordering::SeqCst);
        super::LAST_LOOK_US.store(prev_last, std::sync::atomic::Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED.store(prev_wheel, std::sync::atomic::Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED_US.store(prev_wheel_us, std::sync::atomic::Ordering::SeqCst);
        assert!(live);
    }

    #[test]
    fn ui_theme_classifier_routes_menus_map_photomode_and_stays_off_in_3d_and_loading() {
        use larp_gpu::UiThemeMode;
        use super::{UiScreenSnapshot, classify_ui_theme, loading_screen_active_from};

        // 3D gameplay: Off (0.000 ms).
        assert_eq!(classify_ui_theme(UiScreenSnapshot::default()), UiThemeMode::Off);
        // Weapon wheel / cellphone / shop in gameplay: Off even if ui_frontend flickers.
        assert_eq!(
            classify_ui_theme(UiScreenSnapshot {
                gameplay_overlay: true,
                ui_frontend: true,
                ..Default::default()
            }),
            UiThemeMode::Off
        );
        // Loading screen ALWAYS forces Off so custom artworks render un-tinted.
        assert_eq!(
            classify_ui_theme(UiScreenSnapshot {
                loading_active: true,
                ui_frontend: true,
                full_menu_comp: true,
                map_open: true,
                ..Default::default()
            }),
            UiThemeMode::Off
        );
        // World Map (even over Pause) -> MapTheme.
        assert_eq!(
            classify_ui_theme(UiScreenSnapshot {
                map_open: true,
                full_menu_comp: true,
                menu_pause: true,
                ..Default::default()
            }),
            UiThemeMode::MapTheme
        );
        // Photo Mode -> PhotoMode.
        assert_eq!(
            classify_ui_theme(UiScreenSnapshot {
                photo_mode: true,
                menu_pause: true,
                ..Default::default()
            }),
            UiThemeMode::PhotoMode
        );
        // Settings / Pause / Brief / Progress / Boot / Credits -> FullMenu.
        assert_eq!(
            classify_ui_theme(UiScreenSnapshot { settings_open: true, ..Default::default() }),
            UiThemeMode::FullMenu
        );
        assert_eq!(
            classify_ui_theme(UiScreenSnapshot { full_menu_comp: true, ..Default::default() }),
            UiThemeMode::FullMenu
        );
        assert_eq!(
            classify_ui_theme(UiScreenSnapshot { menu_pause: true, ..Default::default() }),
            UiThemeMode::FullMenu
        );
        assert_eq!(
            classify_ui_theme(UiScreenSnapshot { ui_frontend: true, ..Default::default() }),
            UiThemeMode::FullMenu
        );

        // CLoadingScreens read-only state checks (including post-landing Save Load).
        assert!(loading_screen_active_from(2, true, false, false, false));
        assert!(loading_screen_active_from(2, true, false, false, true));
        assert!(loading_screen_active_from(5, true, false, false, false));
        assert!(!loading_screen_active_from(1, true, false, false, false));
        assert!(loading_screen_active_from(1, true, false, false, true));
        assert!(!loading_screen_active_from(0, true, false, false, true));
        assert!(!loading_screen_active_from(2, false, false, false, false));
        assert!(!loading_screen_active_from(1, false, false, false, true));
        assert!(!loading_screen_active_from(2, true, true, false, false));
        assert!(!loading_screen_active_from(1, true, true, false, true));
        assert!(!loading_screen_active_from(2, true, false, true, false));
        assert!(!loading_screen_active_from(1, true, false, true, true));
    }

    #[test]
    fn interactive_frontend_suppresses_loading_and_full_menu_hashes_include_help_and_game() {
        use super::{
            FULL_MENU_HASHES, GAMEPLAY_OVERLAY_HASHES, HUD_BOOT_FLOW, HUD_BOOT_SUBAPP,
            HUD_CELLPHONE, HUD_CELLPHONE_CAMERA, HUD_HELP_MENU, HUD_LANDING_COMPANION,
            HUD_PAUSE_SUBAPP, HUD_QUICK_SELECT, HUD_SAVELOAD_MENU, HUD_SETTINGS_MENU,
            HUD_SHOP_MENU, HUD_STD_STATE_VFN, INTERACTIVE_FRONTEND_HASHES,
            effective_loading_active, hud_comp_active_or_closing, hud_comp_running,
        };

        // `boot_flow` / Landing / Main Menu Settings must suppress loading slides;
        // `HUD_BOOT_SUBAPP` stays out of `INTERACTIVE_FRONTEND_HASHES` (standby sub-app
        // must not suppress Save Load) while remaining in `FULL_MENU_HASHES`.
        assert!(effective_loading_active(true, false));
        assert!(!effective_loading_active(true, true));
        assert!(!effective_loading_active(false, false));
        assert!(!effective_loading_active(false, true));
        for h in [HUD_BOOT_FLOW, HUD_LANDING_COMPANION, HUD_SETTINGS_MENU] {
            assert!(INTERACTIVE_FRONTEND_HASHES.contains(&h), "missing frontend hash {h:#010x}");
            assert!(FULL_MENU_HASHES.contains(&h), "missing full-menu hash {h:#010x}");
        }
        assert!(!INTERACTIVE_FRONTEND_HASHES.contains(&HUD_BOOT_SUBAPP));
        assert!(FULL_MENU_HASHES.contains(&HUD_BOOT_SUBAPP));

        // Synthetic HUD table test: state 1 (dormant/standby) is false for BOTH helpers,
        // state 2 (running) is true for BOTH, state 3 (closing) is active_or_closing only.
        #[repr(C, align(8))]
        struct FakeComp {
            vtbl: u64,
            pad: [u8; 0x2c],
            vis: u32,
            sub_flags: u16,
            state: u8,
            _tail: u8,
        }
        #[repr(C, align(8))]
        struct FakeEntry {
            hash: u32,
            _pad: u32,
            comp: u64,
        }
        let fake_base: usize = 0x1000_0000;
        let mut fake_vtbl = [0u64; 8];
        fake_vtbl[0x28 / 8] = (fake_base + HUD_STD_STATE_VFN) as u64;
        let mut comp = FakeComp {
            vtbl: fake_vtbl.as_ptr() as u64,
            pad: [0; 0x2c],
            vis: 2,
            sub_flags: 1, // non-zero `[comp + 0x38]` still passes both helpers
            state: 1,
            _tail: 0,
        };
        let comp_ptr: *mut FakeComp = &raw mut comp;
        let entry = FakeEntry {
            hash: HUD_BOOT_FLOW,
            _pad: 0,
            comp: comp_ptr as u64,
        };
        let entries_ptr = (&raw const entry) as u64;

        // State 1 (dormant/standby) -> false for BOTH!
        assert!(!unsafe { hud_comp_running(fake_base, entries_ptr, 1, HUD_BOOT_FLOW) });
        assert!(!unsafe { hud_comp_active_or_closing(fake_base, entries_ptr, 1, HUD_BOOT_FLOW) });

        // State 2 (running) -> true for BOTH!
        unsafe { (*comp_ptr).state = 2 };
        assert!(unsafe { hud_comp_running(fake_base, entries_ptr, 1, HUD_BOOT_FLOW) });
        assert!(unsafe { hud_comp_active_or_closing(fake_base, entries_ptr, 1, HUD_BOOT_FLOW) });

        // State 3 (closing fade-out) -> active_or_closing ONLY!
        unsafe { (*comp_ptr).state = 3 };
        assert!(!unsafe { hud_comp_running(fake_base, entries_ptr, 1, HUD_BOOT_FLOW) });
        assert!(unsafe { hud_comp_active_or_closing(fake_base, entries_ptr, 1, HUD_BOOT_FLOW) });

        // HELP (`help_menu`), GAME (`saveload_menu`), SETTINGS, and Pause sub-app must be covered.
        for h in [HUD_HELP_MENU, HUD_SAVELOAD_MENU, HUD_SETTINGS_MENU, HUD_PAUSE_SUBAPP] {
            assert!(FULL_MENU_HASHES.contains(&h), "missing pause sub-app {h:#010x}");
        }
        // Gameplay overlays must NEVER be in `FULL_MENU_HASHES`.
        for g in [HUD_QUICK_SELECT, HUD_CELLPHONE, HUD_CELLPHONE_CAMERA, HUD_SHOP_MENU] {
            assert!(GAMEPLAY_OVERLAY_HASHES.contains(&g));
            assert!(!FULL_MENU_HASHES.contains(&g), "gameplay overlay {g:#010x} must stay excluded");
        }
    }

    #[test]
    fn full_menu_release_hold_keeps_charcoal_140ms_only_on_full_menu_to_off() {
        use larp_gpu::UiThemeMode;
        use super::{FULL_MENU_RELEASE_HOLD_US, ThemeReleaseHold};

        let mut h = ThemeReleaseHold::default();
        // Entry to FullMenu is immediate (0 ms delay).
        assert_eq!(h.apply(UiThemeMode::Off, false, 1_000), UiThemeMode::Off);
        assert_eq!(h.apply(UiThemeMode::FullMenu, false, 2_000), UiThemeMode::FullMenu);

        // FullMenu -> Off holds FullMenu for exact 140 ms (140_000 us), then releases to Off.
        assert_eq!(h.apply(UiThemeMode::Off, false, 10_000), UiThemeMode::FullMenu);
        assert_eq!(h.apply(UiThemeMode::Off, false, 10_000 + FULL_MENU_RELEASE_HOLD_US - 1), UiThemeMode::FullMenu);
        assert_eq!(h.apply(UiThemeMode::Off, false, 10_000 + FULL_MENU_RELEASE_HOLD_US), UiThemeMode::Off);
        assert_eq!(h.apply(UiThemeMode::Off, false, 10_000 + FULL_MENU_RELEASE_HOLD_US + 50_000), UiThemeMode::Off);

        // FullMenu -> MapTheme -> Off has 0 ms delay on both transitions!
        assert_eq!(h.apply(UiThemeMode::FullMenu, false, 300_000), UiThemeMode::FullMenu);
        assert_eq!(h.apply(UiThemeMode::MapTheme, false, 301_000), UiThemeMode::MapTheme);
        assert_eq!(h.apply(UiThemeMode::Off, false, 302_000), UiThemeMode::Off);

        // FullMenu -> PhotoMode -> Off has 0 ms delay!
        assert_eq!(h.apply(UiThemeMode::FullMenu, false, 400_000), UiThemeMode::FullMenu);
        assert_eq!(h.apply(UiThemeMode::PhotoMode, false, 401_000), UiThemeMode::PhotoMode);
        assert_eq!(h.apply(UiThemeMode::Off, false, 402_000), UiThemeMode::Off);

        // Loading screen active clears any FullMenu hold immediately (0 ms delay).
        assert_eq!(h.apply(UiThemeMode::FullMenu, false, 500_000), UiThemeMode::FullMenu);
        assert_eq!(h.apply(UiThemeMode::Off, true, 501_000), UiThemeMode::Off);
        assert_eq!(h.apply(UiThemeMode::Off, false, 502_000), UiThemeMode::Off);
    }
}
