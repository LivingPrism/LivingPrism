//! RT specular reflection lattice fix (`LARP_SPEC_LATTICE_FIX`, default ON for
//! fixed Ultra GI) and opt-in full-resolution RT specular (`LARP_RT_SPECULAR_FULL`,
//! default OFF).
//!
//! Adapted from Kelvaroq `apps/kelvaroq-engine/src/hooks/reflections.rs`
//! (GPL-3.0-or-later). Fails closed on any non-matching console, build, shift
//! table, or selector store bytes.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use larp_game::hooks::{ReflectionSites, hooks};
use larp_gpu::console;
use larp_gpu::reflections::{Direct, Grid, detach_borrowed};

static TEARDOWN: AtomicUsize = AtomicUsize::new(0);
static LISTS: OnceLock<[[usize; 2]; 2]> = OnceLock::new();

unsafe fn detach_lists([first, second]: [[usize; 2]; 2]) {
    for layer in 0..3 {
        // SAFETY: `first` and `second` hold the verified 3-layer tile-list pairs
        // inside the mapped title image; called from the title's teardown hook.
        unsafe {
            let slots = first.map(|a| (a as *mut usize).add(layer));
            let original = slots.map(|p| p.read());
            let mut pair = original;
            detach_borrowed(
                &mut pair,
                second.map(|a| (a as *const usize).add(layer).read()),
            );
            if pair != original {
                for (p, value) in slots.into_iter().zip(pair) {
                    p.write(value);
                }
            }
        }
    }
}

extern "system" fn teardown() -> usize {
    // SAFETY: `LISTS` is populated once by `place` before the title runs, and
    // `TEARDOWN` holds the saved original trampoline with this ABI.
    unsafe {
        if let Some(lists) = LISTS.get() {
            detach_lists(*lists);
        }
        let original: extern "system" fn() -> usize =
            std::mem::transmute(TEARDOWN.load(Ordering::Acquire));
        original()
    }
}

/// Rewrites `seta byte ptr [rip+disp]` (`0F 97 05 disp32`) targeting `sites.upscale`
/// into `mov byte ptr [rip+disp], value` (`C6 05 disp32 imm8`, same 7-byte length).
fn selector(sites: &ReflectionSites, value: u8) -> Option<[u8; 7]> {
    let (at, [0x0F, 0x97, 0x05, a, b, c, d]) = sites.update else {
        return None;
    };
    let disp = i32::from_le_bytes([a, b, c, d]);
    let target = (at + 7).checked_add_signed(disp as isize)?;
    (target == sites.upscale).then_some([0xC6, 0x05, a, b, c, d, value])
}

/// Returns `true` when `global_illumination_quality` is explicitly fixed at
/// Ultra for the session (i.e. `LARP_LIVE_RESET` is not active so the user
/// cannot downgrade GI quality mid-session below Ultra).
fn fixed_ultra_gi() -> bool {
    let live_reset = std::env::var("LARP_LIVE_RESET").ok().is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
    });
    if live_reset {
        return false;
    }
    let Some(setting) = larp_game::settings::SETTINGS
        .iter()
        .find(|s| s.key == "global_illumination_quality")
    else {
        return false;
    };
    let Some(ultra_choice) = setting
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case("ultra"))
    else {
        return false;
    };
    let Some(state) = larp_hle::settings::get_aaa_option_state("global_illumination_quality") else {
        return false;
    };
    // `NativeAaaOptionState::index` is 0 for Default and `choice_idx + 1` for explicit choices.
    state.index == ultra_choice + 1
}

unsafe fn place(
    base: usize,
    sites: &ReflectionSites,
    model: console::Console,
    mode: Direct,
) -> Result<(), &'static str> {
    if LISTS.get().is_some() {
        return Err("reflection grid already installed");
    }
    let shifts = sites.shifts.map(|rva| (base + rva) as *mut [u32; 3]);
    let upscale = (base + sites.upscale) as *mut u8;
    // SAFETY: `base` is the live mapped image for the verified build and no
    // title thread has started yet.
    let current = unsafe {
        Grid {
            shifts: shifts.map(|p| p.read()),
            upscale: upscale.read(),
        }
    };
    let grid = current
        .direct(model, mode)
        .ok_or("unsupported console or grid")?;
    let (at, old) = sites.update;
    let new = selector(sites, grid.upscale).ok_or("unknown selector store")?;
    // SAFETY: reading 7 bytes of mapped `.text` at the verified build RVA.
    if unsafe { ((base + at) as *const [u8; 7]).read() } != old {
        return Err("selector store changed");
    }
    let f = sites.teardown;
    // SAFETY: verified build RVAs, exact prologue & selector bytes checked,
    // called before title startup.
    unsafe {
        larp_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            teardown as *const () as usize,
            &TEARDOWN,
        )
        .map_err(|_| "tile list teardown unavailable")?;
        larp_loader::patch(base + at, &old, &new).map_err(|_| "selector unavailable")?;
        LISTS.get_or_init(|| sites.lists.map(|row| row.map(|rva| base + rva)));
        if grid.shifts != current.shifts {
            for (dst, row) in shifts.into_iter().zip(grid.shifts) {
                dst.write(row);
            }
        }
        upscale.write(grid.upscale);
    }
    Ok(())
}

/// Installs the RT specular reflection lattice fix (`LARP_SPEC_LATTICE_FIX`,
/// default ON for fixed Ultra GI) or full-res RT specular (`LARP_RT_SPECULAR_FULL=1`).
/// Call after `larp_hle::settings::load(...)` and before the title starts.
pub(crate) fn install(blake3_hex: &str, base: usize) {
    let full = std::env::var("LARP_RT_SPECULAR_FULL").ok();
    let fix = std::env::var("LARP_SPEC_LATTICE_FIX").ok();
    let mode = Direct::for_start(full.as_deref(), fix.as_deref(), fixed_ultra_gi());
    let active = mode.and_then(|mode| {
        let result = hooks(blake3_hex)
            .and_then(|h| h.reflections.as_ref())
            .ok_or("unsupported build")
            // SAFETY: `base` is the live mapped image for `blake3_hex`, pre-start.
            .and_then(|sites| unsafe { place(base, sites, console::current(), mode) });
        match result {
            Ok(()) => Some(mode),
            Err(why) => {
                tracing::warn!(why, "reflections: keeping the title's grid");
                None
            }
        }
    });
    let state = if active == Some(Direct::AllLevels) {
        "on, direct resolve at render size"
    } else {
        "off"
    };
    tracing::info!("reflections: LARP_RT_SPECULAR_FULL {state}");
    tracing::info!(
        active = active == Some(Direct::FixedUltra),
        "reflections: LARP_SPEC_LATTICE_FIX"
    );
}

#[cfg(test)]
mod tests {
    use super::selector;
    use larp_game::hooks::hooks;

    #[test]
    fn selector_rewrites_seta_to_mov_byte_at_upscale_rva() {
        let sites = hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.reflections)
            .expect("1.0.2.1 reflections entry");
        assert_eq!(
            selector(&sites, 0),
            Some([0xC6, 0x05, 0xDD, 0x28, 0x56, 0x05, 0x00])
        );
        let mut bad = sites;
        bad.upscale += 1;
        assert_eq!(selector(&bad, 0), None);
    }
}
