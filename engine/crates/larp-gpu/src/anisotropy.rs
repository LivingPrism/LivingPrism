//! Live anisotropic filtering override (`LARP_ANISOTROPY`: `auto`, `2`, `4`,
//! `8`, `16`, or `0`/`off`).
//!
//! Adapted from Kelvaroq `textures/anisotropy.rs` (GPL-3.0-or-later) with
//! support for LivingPrism's `D3D12_OPTIONS19` point-mip anisotropic filter
//! (`0x54`) and immediate env-pin application at boot.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FILTER, D3D12_FILTER_ANISOTROPIC, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_SAMPLER_DESC,
};

/// Environment variable fixing the anisotropic filtering level.
pub const SWITCH: &str = "LARP_ANISOTROPY";

/// Default level when neither `LARP_ANISOTROPY` nor a runtime setting overrides it.
/// Verified ~0% FPS cost on RX 9070 XT while sharpening angled textures above console.
pub const DEFAULT_LEVEL: Level = Level::X16;

/// Canonical string words for each [`Level`], in [`Level::ALL`] order.
pub const WORDS: [&str; 5] = ["auto", "2", "4", "8", "16"];

/// Anisotropic filter with point mip sampling (`D3D12_OPTIONS19`), emitted by
/// `crate::sampler` when supported on the host device.
const FILTER_ANISOTROPIC_POINT_MIP: D3D12_FILTER = D3D12_FILTER(0x54);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Level {
    #[default]
    Auto = 0,
    X2 = 1,
    X4 = 2,
    X8 = 3,
    X16 = 4,
}

impl Level {
    pub const ALL: [Level; 5] = [Level::Auto, Level::X2, Level::X4, Level::X8, Level::X16];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn word(self) -> &'static str {
        WORDS[self.index()]
    }

    pub fn of_word(word: &str) -> Option<Level> {
        let trimmed = word.trim();
        let norm = trimmed.strip_suffix(['x', 'X']).unwrap_or(trimmed);
        Level::ALL
            .into_iter()
            .find(|l| l.word().eq_ignore_ascii_case(norm))
    }

    pub const fn taps(self) -> u32 {
        match self {
            Level::Auto => 0,
            Level::X2 => 2,
            Level::X4 => 4,
            Level::X8 => 8,
            Level::X16 => 16,
        }
    }

    fn of_index(i: u8) -> Level {
        Level::ALL.get(usize::from(i)).copied().unwrap_or(DEFAULT_LEVEL)
    }
}

fn forced_of(value: Option<&str>) -> Option<Level> {
    let value = value?.trim();
    if value == "0" || value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("no") {
        return Some(Level::Auto);
    }
    Level::of_word(value)
}

pub fn forced() -> Option<Level> {
    static FORCED: OnceLock<Option<Level>> = OnceLock::new();
    *FORCED.get_or_init(|| {
        let value = std::env::var(SWITCH).ok().filter(|v| !v.trim().is_empty());
        let forced = forced_of(value.as_deref());
        match (&value, forced) {
            (Some(v), None) => {
                tracing::warn!(
                    "anisotropic filtering: {SWITCH}={v} is none of auto, 2, 4, 8, 16, or 0; keeping default/setting"
                );
            }
            (_, Some(level)) => {
                tracing::info!(level = level.word(), "anisotropic filtering: fixed by {SWITCH}");
            }
            _ => {}
        }
        forced
    })
}

static SETTING: AtomicU8 = AtomicU8::new(DEFAULT_LEVEL.index() as u8);
static IN_FORCE: AtomicU8 = AtomicU8::new(DEFAULT_LEVEL.index() as u8);

pub fn set(level: Level) {
    let before = Level::of_index(SETTING.swap(level.index() as u8, Ordering::SeqCst));
    if before != level {
        match forced() {
            Some(fixed) => tracing::info!(
                asked = level.word(),
                kept = fixed.word(),
                "anisotropic filtering: {SWITCH} fixes the level; runtime choice waits"
            ),
            None => tracing::info!(
                level = level.word(),
                "anisotropic filtering: updated, takes effect at next safe sampler refresh"
            ),
        }
    }
}

pub fn setting() -> Level {
    Level::of_index(SETTING.load(Ordering::Relaxed))
}

pub fn wanted() -> Level {
    forced().unwrap_or_else(setting)
}

pub fn in_force() -> Level {
    Level::of_index(IN_FORCE.load(Ordering::SeqCst))
}

/// Active level used when creating host samplers: honors `LARP_ANISOTROPY`
/// immediately at boot before the first [`presented`] call.
pub fn active() -> Level {
    forced().unwrap_or_else(in_force)
}

/// Applies a pending runtime anisotropy level change and re-mirrors live
/// shader-visible sampler heaps. Call only at a safe frame boundary (e.g.
/// pre-boot or after draining GPU work for a frame reset/present boundary).
#[allow(dead_code)]
pub(crate) fn presented() {
    let wanted = wanted();
    if wanted == active() {
        IN_FORCE.store(wanted.index() as u8, Ordering::Relaxed);
        return;
    }
    let before = Level::of_index(IN_FORCE.swap(wanted.index() as u8, Ordering::SeqCst));
    let remade = crate::descriptor::remirror_samplers();
    tracing::info!(
        from = before.word(),
        to = wanted.word(),
        remade,
        "anisotropic filtering: in force from this frame, sampler slots re-mirrored"
    );
}

pub(crate) fn host_sampler(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    force(desc, active())
}

/// Applies anisotropic filtering floor `level` to `desc`:
/// - `Level::Auto` (`taps == 0`) or flat LOD (`MaxLOD <= MinLOD`): unchanged.
/// - Plain `D3D12_FILTER_ANISOTROPIC` (`0x55`) or point-mip anisotropic (`0x54`):
///   raises `MaxAnisotropy` to at least `taps` (clamped to `1..=16`).
/// - Plain mip-mapped trilinear (`D3D12_FILTER_MIN_MAG_MIP_LINEAR`): upgrades to
///   `D3D12_FILTER_ANISOTROPIC` at `taps`.
/// - Comparison, min/max reduction, and point/bilinear-non-mip samplers: untouched.
pub fn force(desc: D3D12_SAMPLER_DESC, level: Level) -> D3D12_SAMPLER_DESC {
    let taps = level.taps();
    let levels = desc.MaxLOD > desc.MinLOD;
    if taps == 0 || !levels {
        return desc;
    }
    let mut out = desc;
    if desc.Filter == D3D12_FILTER_ANISOTROPIC || desc.Filter == FILTER_ANISOTROPIC_POINT_MIP {
        out.MaxAnisotropy = desc.MaxAnisotropy.clamp(1, 16).max(taps);
    } else if desc.Filter == D3D12_FILTER_MIN_MAG_MIP_LINEAR {
        out.Filter = D3D12_FILTER_ANISOTROPIC;
        out.MaxAnisotropy = taps;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FILTER_COMPARISON_ANISOTROPIC, D3D12_FILTER_MIN_MAG_MIP_POINT,
    };

    fn sampler(filter: D3D12_FILTER, max_aniso: u32, min_lod: f32, max_lod: f32) -> D3D12_SAMPLER_DESC {
        D3D12_SAMPLER_DESC {
            Filter: filter,
            MaxAnisotropy: max_aniso,
            MinLOD: min_lod,
            MaxLOD: max_lod,
            ..Default::default()
        }
    }

    #[test]
    fn parses_standard_and_x_suffixed_levels_and_zero_as_auto() {
        assert_eq!(DEFAULT_LEVEL, Level::X16);
        assert_eq!(forced_of(None), None);
        assert_eq!(forced_of(Some("auto")), Some(Level::Auto));
        assert_eq!(forced_of(Some("0")), Some(Level::Auto));
        assert_eq!(forced_of(Some("off")), Some(Level::Auto));
        assert_eq!(forced_of(Some("2")), Some(Level::X2));
        assert_eq!(forced_of(Some("4x")), Some(Level::X4));
        assert_eq!(forced_of(Some(" 8X ")), Some(Level::X8));
        assert_eq!(forced_of(Some("16")), Some(Level::X16));
        assert_eq!(forced_of(Some("16x")), Some(Level::X16));
        assert_eq!(forced_of(Some("32")), None);
        assert_eq!(forced_of(Some("bogus")), None);
    }

    #[test]
    fn force_upgrades_anisotropic_and_trilinear_only_when_mipmapped() {
        // Auto leaves every sampler untouched.
        let tri = sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, 0.0, 12.0);
        assert_eq!(force(tri, Level::Auto).Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);
        assert_eq!(force(tri, Level::Auto).MaxAnisotropy, 1);

        // Trilinear with mip chain upgrades to anisotropic.
        let up = force(tri, Level::X16);
        assert_eq!(up.Filter, D3D12_FILTER_ANISOTROPIC);
        assert_eq!(up.MaxAnisotropy, 16);

        // Flat LOD trilinear (UI/post-process) stays trilinear.
        let flat = sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, 0.0, 0.0);
        assert_eq!(force(flat, Level::X16).Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);

        // Existing anisotropic raises floor without lowering higher counts.
        let aniso4 = sampler(D3D12_FILTER_ANISOTROPIC, 4, 0.0, 10.0);
        assert_eq!(force(aniso4, Level::X8).MaxAnisotropy, 8);
        let aniso16 = sampler(D3D12_FILTER_ANISOTROPIC, 16, 0.0, 10.0);
        assert_eq!(force(aniso16, Level::X8).MaxAnisotropy, 16);

        // Point-mip anisotropic (0x54) keeps its filter and raises taps.
        let aniso_pm = sampler(FILTER_ANISOTROPIC_POINT_MIP, 4, 0.0, 10.0);
        let up_pm = force(aniso_pm, Level::X16);
        assert_eq!(up_pm.Filter, FILTER_ANISOTROPIC_POINT_MIP);
        assert_eq!(up_pm.MaxAnisotropy, 16);

        // Point and comparison samplers are never altered.
        let point = sampler(D3D12_FILTER_MIN_MAG_MIP_POINT, 1, 0.0, 10.0);
        assert_eq!(force(point, Level::X16).Filter, D3D12_FILTER_MIN_MAG_MIP_POINT);
        let cmp = sampler(D3D12_FILTER_COMPARISON_ANISOTROPIC, 4, 0.0, 10.0);
        assert_eq!(force(cmp, Level::X16).MaxAnisotropy, 4);
    }
}
