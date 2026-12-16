//! Data model for the RT specular reflection lattice fix (`LARP_SPEC_LATTICE_FIX`)
//! and full-resolution RT specular opt-in (`LARP_RT_SPECULAR_FULL`).
//!
//! Adapted from Kelvaroq `raytracing/reflections.rs` (GPL-3.0-or-later).

use crate::console::Console;

/// Mode for direct (non-upscaled) RT specular reflection resolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direct {
    /// Keep the title's `[1, 1, 1, 0]` shift table and disable upscale only when
    /// GI quality is fixed at Ultra for the run (fixes the specular lattice bug
    /// on Series X Ultra GI without changing lower GI presets).
    FixedUltra,
    /// Promote all four GI levels to `[0; 3]` full render resolution and disable
    /// reflection upscaling (`LARP_RT_SPECULAR_FULL=1`, opt-in).
    AllLevels,
}

impl Direct {
    /// Decides the start-up direct reflection mode from `LARP_RT_SPECULAR_FULL`,
    /// `LARP_SPEC_LATTICE_FIX`, and whether GI quality is fixed at Ultra.
    pub fn for_start(full: Option<&str>, fix: Option<&str>, fixed_ultra: bool) -> Option<Self> {
        let full_on = full.is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
        });
        let fix_off = fix.is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        });
        if full_on {
            Some(Self::AllLevels)
        } else if fixed_ultra && !fix_off {
            Some(Self::FixedUltra)
        } else {
            None
        }
    }
}

/// Snapshot of the title's four GI-level reflection shift tables and upscale byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    pub shifts: [[u32; 3]; 4],
    pub upscale: u8,
}

impl Grid {
    /// Computes the patched reflection grid for `console` and `mode`, failing
    /// closed (`None`) if the console is not Series X or the stock table differs.
    pub fn direct(self, console: Console, mode: Direct) -> Option<Self> {
        if console != Console::SeriesX
            || self.upscale != 1
            || self.shifts != [[1; 3], [1; 3], [1; 3], [0; 3]]
        {
            return None;
        }
        let shifts = match mode {
            Direct::FixedUltra => self.shifts,
            Direct::AllLevels => [self.shifts[3]; 4],
        };
        Some(Self { shifts, upscale: 0 })
    }
}

/// Clears borrowed tile-list pointer pairs (`first`) before teardown when they
/// alias `second` so teardown never double-frees shared tile lists.
pub fn detach_borrowed(first: &mut [usize; 2], second: [usize; 2]) {
    if *first == second {
        *first = [0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_mode_selects_full_or_fixed_ultra_and_honors_opt_out() {
        assert_eq!(Direct::for_start(Some("1"), None, false), Some(Direct::AllLevels));
        assert_eq!(Direct::for_start(Some("on"), Some("0"), false), Some(Direct::AllLevels));
        assert_eq!(Direct::for_start(None, None, true), Some(Direct::FixedUltra));
        assert_eq!(Direct::for_start(None, Some("1"), true), Some(Direct::FixedUltra));
        assert_eq!(Direct::for_start(None, Some("0"), true), None);
        assert_eq!(Direct::for_start(None, Some("off"), true), None);
        assert_eq!(Direct::for_start(None, None, false), None);
    }

    #[test]
    fn grid_patches_only_expected_series_x_layout() {
        let stock = Grid {
            shifts: [[1; 3], [1; 3], [1; 3], [0; 3]],
            upscale: 1,
        };
        assert_eq!(
            stock.direct(Console::SeriesX, Direct::FixedUltra),
            Some(Grid {
                shifts: [[1; 3], [1; 3], [1; 3], [0; 3]],
                upscale: 0,
            })
        );
        assert_eq!(
            stock.direct(Console::SeriesX, Direct::AllLevels),
            Some(Grid {
                shifts: [[0; 3]; 4],
                upscale: 0,
            })
        );
        assert_eq!(stock.direct(Console::SeriesS, Direct::FixedUltra), None);
        assert_eq!(
            Grid { upscale: 0, ..stock }.direct(Console::SeriesX, Direct::AllLevels),
            None
        );
        assert_eq!(
            Grid { shifts: [[2; 3]; 4], ..stock }.direct(Console::SeriesX, Direct::AllLevels),
            None
        );
    }

    #[test]
    fn detach_borrowed_clears_only_identical_pairs() {
        let mut first = [0x1000, 0x2000];
        detach_borrowed(&mut first, [0x1000, 0x3000]);
        assert_eq!(first, [0x1000, 0x2000]);
        detach_borrowed(&mut first, [0x1000, 0x2000]);
        assert_eq!(first, [0, 0]);
    }
}
