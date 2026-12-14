//! Dynamic Auto-FPS Tuner (`LARP_AUTO_FPS=<target>`, default off):
//!
//! Monitors real 3D world frame rate and draw count once per second from
//! [`crate::host`] (zero overhead on the hot render/present path) and computes
//! a smooth, hysteresis-guarded performance tier (`0..=3`):
//!
//! - Tier `0`: full user settings (baseline quality).
//! - Tier `1`: light crowd trim (distant LOD / grass / small-cull).
//! - Tier `2`: dense city trim (stronger LOD / culling / low water reflection).
//! - Tier `3`: extreme intersection boost (9,000+ draws/frame).
//!
//! `larp_hle::settings` reads [`current_tier`] lock-free (`AtomicU8`) on the
//! frame-graph boundary and applies ONLY `When::Now`, flicker-free settings
//! (never touching RTGI, BVH, RT dynamic shadows, reflections, or `When::Reset`
//! options, and never modifying `settings.ini` on disk).

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

/// Minimum draws per frame to treat a sample as active 3D gameplay (matches
/// `sessionwatch::WORLD_DRAWS`). Menus and loading screens leave the tier intact.
const WORLD_DRAWS: f64 = 1000.0;
/// Exponential moving average smoothing factor for world FPS.
const EMA_ALPHA: f64 = 0.35;
/// Step up (trim quality) when `ema_fps < target - STEP_UP_MARGIN`.
const STEP_UP_MARGIN: f64 = 3.0;
/// Step down (restore quality) when `ema_fps > target + STEP_DOWN_MARGIN`.
const STEP_DOWN_MARGIN: f64 = 4.0;
/// Consecutive low-FPS world seconds required before stepping up.
const UP_STREAK: u8 = 2;
/// Consecutive high-FPS world seconds required before restoring quality.
const DOWN_STREAK: u8 = 5;
/// Minimum seconds between step-up transitions.
const UP_COOLDOWN_SECS: f64 = 2.5;
/// Minimum seconds between step-down transitions.
const DOWN_COOLDOWN_SECS: f64 = 6.0;
/// Maximum performance tier.
pub const MAX_TIER: u8 = 3;

/// Current active tier read lock-free every frame by `larp_hle::settings`.
static CURRENT_TIER: AtomicU8 = AtomicU8::new(0);

/// Parsed `LARP_AUTO_FPS` target (`None` when disabled).
static TARGET: OnceLock<Option<u32>> = OnceLock::new();

/// Parses `LARP_AUTO_FPS`: `0`/`off`/`false`/`no`/empty => `None`, `30..=240` => `Some(target)`.
fn parse_target(raw: Option<&str>) -> Option<u32> {
    let s = raw?.trim();
    if s.is_empty()
        || s.eq_ignore_ascii_case("0")
        || s.eq_ignore_ascii_case("off")
        || s.eq_ignore_ascii_case("false")
        || s.eq_ignore_ascii_case("no")
    {
        return None;
    }
    let val = s.parse::<u32>().ok()?;
    Some(val.clamp(30, 240))
}

/// Configured target FPS from `LARP_AUTO_FPS`, or `None` when disabled.
pub fn target_fps() -> Option<u32> {
    *TARGET.get_or_init(|| {
        let parsed = parse_target(std::env::var("LARP_AUTO_FPS").ok().as_deref());
        if let Some(t) = parsed {
            tracing::info!(
                target_fps = t,
                "auto-fps: dynamic performance tuner active (LARP_AUTO_FPS={t}; tiers 0..={MAX_TIER}, zero shader rebuild)"
            );
        }
        parsed
    })
}

/// Current active autotune tier (`0` = baseline user quality, `1..=3` = progressive crowd boost).
#[inline]
pub fn current_tier() -> u8 {
    CURRENT_TIER.load(Ordering::Relaxed)
}

#[derive(Debug)]
struct Controller {
    target: f64,
    tier: u8,
    ema_fps: Option<f64>,
    low_streak: u8,
    high_streak: u8,
    since_change: f64,
}

impl Controller {
    fn new(target: u32) -> Self {
        Self {
            target: f64::from(target),
            tier: 0,
            ema_fps: None,
            low_streak: 0,
            high_streak: 0,
            since_change: UP_COOLDOWN_SECS,
        }
    }

    /// Feeds one 1-second frame telemetry sample and returns `Some((old_tier, new_tier, ema))`
    /// only when the tier actually changes.
    fn feed(&mut self, elapsed: f64, fps: f64, draws: f64) -> Option<(u8, u8, f64)> {
        if !elapsed.is_finite() || elapsed <= 0.0 || !fps.is_finite() || !draws.is_finite() {
            return None;
        }
        // Ignore 2D menus, loading screens, and freeze stalls so we never oscillate outside gameplay.
        if draws < WORLD_DRAWS || fps < 5.0 {
            self.low_streak = 0;
            self.high_streak = 0;
            return None;
        }

        self.since_change += elapsed;
        let ema = match self.ema_fps {
            None => fps,
            Some(prev) => prev * (1.0 - EMA_ALPHA) + fps * EMA_ALPHA,
        };
        self.ema_fps = Some(ema);

        let old = self.tier;
        if ema < self.target - STEP_UP_MARGIN {
            self.high_streak = 0;
            self.low_streak = self.low_streak.saturating_add(1);
            if self.tier < MAX_TIER
                && self.low_streak >= UP_STREAK
                && self.since_change >= UP_COOLDOWN_SECS
            {
                self.tier += 1;
                self.low_streak = 0;
                self.since_change = 0.0;
                return Some((old, self.tier, ema));
            }
        } else if ema > self.target + STEP_DOWN_MARGIN {
            self.low_streak = 0;
            self.high_streak = self.high_streak.saturating_add(1);
            if self.tier > 0
                && self.high_streak >= DOWN_STREAK
                && self.since_change >= DOWN_COOLDOWN_SECS
            {
                self.tier -= 1;
                self.high_streak = 0;
                self.since_change = 0.0;
                return Some((old, self.tier, ema));
            }
        } else {
            // Inside the deadband: hold steady with zero oscillation.
            self.low_streak = 0;
            self.high_streak = 0;
        }
        None
    }
}

static STATE: OnceLock<Mutex<Controller>> = OnceLock::new();

/// Called once per second from [`crate::host`] alongside `sessionwatch::second`.
pub(crate) fn second(elapsed: f64, fps: f64, draws: f64) {
    let Some(target) = target_fps() else {
        return;
    };
    let cell = STATE.get_or_init(|| Mutex::new(Controller::new(target)));
    let Ok(mut guard) = cell.lock() else {
        return;
    };
    if let Some((old, new, ema)) = guard.feed(elapsed, fps, draws) {
        CURRENT_TIER.store(new, Ordering::Release);
        tracing::info!(
            old_tier = old,
            new_tier = new,
            target_fps = target,
            ema_fps = format_args!("{ema:.1}"),
            draws = draws as u32,
            "auto-fps: tier {old} -> {new} (ema {ema:.1} fps vs target {target}, draws {:.0}/frame)",
            draws
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Controller, MAX_TIER, parse_target};

    #[test]
    fn env_parsing_handles_disabled_and_clamped_targets() {
        assert_eq!(parse_target(None), None);
        assert_eq!(parse_target(Some("")), None);
        assert_eq!(parse_target(Some("0")), None);
        assert_eq!(parse_target(Some("off")), None);
        assert_eq!(parse_target(Some("FALSE")), None);
        assert_eq!(parse_target(Some("no")), None);
        assert_eq!(parse_target(Some("bad")), None);
        assert_eq!(parse_target(Some("15")), Some(30));
        assert_eq!(parse_target(Some("70")), Some(70));
        assert_eq!(parse_target(Some("500")), Some(240));
    }

    #[test]
    fn steps_up_on_sustained_load_and_restores_with_hysteresis() {
        let mut c = Controller::new(70);
        // Pause menu / loading (< 1000 draws) never triggers changes.
        for _ in 0..5 {
            assert_eq!(c.feed(1.0, 20.0, 200.0), None);
        }
        assert_eq!(c.tier, 0);

        // Heavy downtown intersection (~50 fps < 67): steps up after 2 consecutive world seconds.
        assert_eq!(c.feed(1.0, 50.0, 8500.0), None);
        let step1 = c.feed(1.0, 48.0, 9200.0);
        assert!(matches!(step1, Some((0, 1, _))));
        assert_eq!(c.tier, 1);

        // Cooldown prevents immediate jump; after 3s more low fps steps to tier 2, then 3, capped at MAX_TIER.
        assert_eq!(c.feed(1.0, 48.0, 9500.0), None);
        assert_eq!(c.feed(1.0, 48.0, 9500.0), None);
        let step2 = c.feed(1.0, 48.0, 9500.0);
        assert!(matches!(step2, Some((1, 2, _))));

        for _ in 0..4 {
            let _ = c.feed(1.0, 45.0, 9800.0);
        }
        assert_eq!(c.tier, MAX_TIER);

        // Deadband (68..=73 fps) holds tier with zero oscillation.
        for _ in 0..10 {
            assert_eq!(c.feed(1.0, 70.0, 4000.0), None);
        }
        assert_eq!(c.tier, MAX_TIER);

        // Leaving heavy area (82 fps > 74): restores smoothly one tier at a time after 5s+ hysteresis.
        let mut stepped_down = false;
        for _ in 0..12 {
            if let Some((old, new, _)) = c.feed(1.0, 82.0, 3500.0) {
                assert_eq!(new, old - 1);
                stepped_down = true;
                break;
            }
        }
        assert!(stepped_down);
    }
}
