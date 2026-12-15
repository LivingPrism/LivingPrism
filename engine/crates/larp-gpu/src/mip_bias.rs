//! `LARP_MIP_BIAS`: texture LOD bias added to the samplers the title makes
//! (`CreateSampler` and `CreateSamplerX`), defaulting to `auto-soft` when
//! unset or blank (`clamp(0.5 * log2(render_w / display_w), -0.75, 0.0)`:
//! `-0.19` Ultra Quality, `-0.29` Quality, `-0.38` Balanced, `-0.50`
//! Performance, `0.0` Native — sharp roads with minimal texel-bandwidth hit).
//!
//! - `auto-soft` (default): `clamp(0.5 * log2(ratio), -0.75, 0.0)` while an
//!   upscaler (DLSS/FSR) is active (else `0.0`): `-0.292`, `-0.500`, `-0.750`
//!   at 720p→1080p/1440p/2160p.
//! - `auto`: NVIDIA Programming Guide 3.5 (`log2(ratio) - 1.0`), only while
//!   an upscaler (DLSS/FSR) is active (else `0.0`): `-1.585`, `-2.0`, `-2.585`.
//! - `0` / `off` / `false` / `no`: disables `LARP_MIP_BIAS`, leaving the
//!   title's own bias untouched.
//! - a non-zero finite number (`-1.5`, `0.5`): that explicit offset.
//!
//! Non-double-bias rule: when `sampler::console` already applied a negative
//! `words[12]` secondary bias (`LARP_SECONDARY_BIAS`), `auto` / `auto-soft`
//! never double-stack on top of it — they take the sharper negative bias
//! `base_bias.min(primary_bias + auto_offset)` without adding both twice.
//! Kept as the title made them: comparison samplers (`reduction == 1`),
//! minimum and maximum reduction samplers, samplers whose LOD range is flat
//! (no mip filter, or `min_lod >= max_lod`), and point samplers (point
//! minification and magnification, not anisotropic).
//!
//! Timing: `crate::dlss` updates the active ratio at boot (`ask_scale` /
//! `taken` / `render_size`), frame reset (`resetting`), and `dispatch`. Live
//! shader-visible sampler heaps are re-mirrored (`crate::descriptor::remirror_samplers`)
//! ONLY when `allow_remirror` is `true` and the GPU is proven idle (pre-boot
//! `host::started() == 0` or right after `host::drain_for_frame_reset()`),
//! never while GPU command lists may be in flight.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

/// The environment variable name.
pub(crate) const SWITCH: &str = "LARP_MIP_BIAS";

/// Samplers seen after which the summary is logged (or [`SUMMARY_AFTER`]).
const SUMMARY_SAMPLERS: u64 = 256;
const SUMMARY_AFTER: Duration = Duration::from_secs(30);
/// The most an offset can be (the D3D12 range's size).
const MAX_OFFSET: f32 = 16.0;

/// The scene's width over the display's width while DLSS/FSR is active, as f32
/// bits (`0`: upscaler off or unknown). Updated by `crate::dlss` via [`set_scale`].
static RENDER_RATIO: AtomicU32 = AtomicU32::new(0);
/// Set once the one-time histogram summary has been logged so steady-state
/// sampler creation never touches the stats mutex.
static SUMMARISED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Mode {
    Off,
    Auto,
    AutoSoft,
    Offset(f32),
}

/// The mode an explicit value names; `0`/`off`/`false`/`no` and unreadable
/// values are [`Mode::Off`].
pub(crate) fn parse(value: &str) -> Mode {
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") {
        return Mode::Auto;
    }
    if value.eq_ignore_ascii_case("auto-soft") {
        return Mode::AutoSoft;
    }
    if value.is_empty()
        || value == "0"
        || value.eq_ignore_ascii_case("off")
        || value.eq_ignore_ascii_case("false")
        || value.eq_ignore_ascii_case("no")
    {
        return Mode::Off;
    }
    match value.parse::<f32>() {
        Ok(v) if v == 0.0 => Mode::Off,
        Ok(v) if v.is_finite() => Mode::Offset(v.clamp(-MAX_OFFSET, MAX_OFFSET)),
        _ => Mode::Off,
    }
}

/// Resolves the effective mode from `LARP_MIP_BIAS`: unset or blank defaults
/// to [`Mode::AutoSoft`]; explicit values parse via [`parse`].
pub(crate) fn mode_for(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        None | Some("") => Mode::AutoSoft,
        Some(v) => parse(v),
    }
}

/// The mode configured by `LARP_MIP_BIAS` at startup (default: [`Mode::AutoSoft`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| mode_for(std::env::var(SWITCH).ok().as_deref()))
}

/// Updates the render-to-display width ratio used by `LARP_MIP_BIAS=auto`
/// and `auto-soft`. Pass `Some(render_width / display_width)` while an
/// upscaler is active, or `None` when off.
///
/// `allow_remirror` MUST ONLY be `true` when the GPU is proven idle (either
/// before the first submission, `crate::host::started() == 0`, or right after
/// `crate::host::drain_for_frame_reset()`). Passing `false` updates
/// `RENDER_RATIO` for newly created samplers without mutating in-flight
/// shader-visible sampler heap slots.
///
/// Returns `true` when the active bias offset actually changed.
pub(crate) fn set_scale(ratio: Option<f32>, allow_remirror: bool) -> bool {
    set_scale_with(ratio, allow_remirror, || {
        crate::descriptor::remirror_samplers();
    })
}

fn set_scale_with(ratio: Option<f32>, allow_remirror: bool, on_remirror: impl FnOnce()) -> bool {
    let new_bits = ratio.filter(|r| r.is_finite() && *r > 0.0).map_or(0, f32::to_bits);
    let prev_bits = RENDER_RATIO.swap(new_bits, Relaxed);
    if prev_bits == new_bits {
        return false;
    }
    let m = mode();
    let prev_ratio = (prev_bits != 0).then(|| f32::from_bits(prev_bits));
    let new_ratio = (new_bits != 0).then(|| f32::from_bits(new_bits));
    let changed = offset(m, prev_ratio).to_bits() != offset(m, new_ratio).to_bits();
    if changed && allow_remirror {
        on_remirror();
    }
    changed
}

fn render_ratio() -> Option<f32> {
    let bits = RENDER_RATIO.load(Relaxed);
    (bits != 0).then(|| f32::from_bits(bits))
}

fn describe(mode: Mode) -> String {
    match mode {
        Mode::Off => "off, the title's own bias".into(),
        Mode::Auto => "auto, log2(render/display) - 1 with upscaler on, else 0".into(),
        Mode::AutoSoft => "auto-soft, clamp(0.5 * log2(render/display), -0.75, 0) with upscaler on, else 0".into(),
        Mode::Offset(v) => format!("offset {v:+.3}"),
    }
}

/// The offset to add for `mode`, given the scene's width over the display's
/// (`None`: upscaler off). Always finite.
pub(crate) fn offset(mode: Mode, ratio: Option<f32>) -> f32 {
    let log = |ratio: Option<f32>| ratio.filter(|r| r.is_finite() && *r > 0.0).map(f32::log2);
    let v = match mode {
        Mode::Off => 0.0,
        Mode::Auto => log(ratio).map_or(0.0, |l| l - 1.0),
        Mode::AutoSoft => log(ratio).map_or(0.0, |l| (0.5 * l).clamp(-0.75, 0.0)),
        Mode::Offset(v) => v,
    };
    if v.is_finite() {
        v.clamp(-MAX_OFFSET, MAX_OFFSET)
    } else {
        0.0
    }
}

/// What became of one sampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Changed,
    /// The offset was 0 or the sum clamped back to the same bias.
    Same,
    Comparison,
    Reduction,
    FlatLod,
    Point,
}

/// Returns a keep-unchanged verdict if `desc` is a sampler kind `LARP_MIP_BIAS`
/// must never bias (comparison, min/max reduction, flat LOD range, or point).
///
/// Only checks filter `reduction == 1` for comparison samplers — never
/// `desc.ComparisonFunc != NEVER`, because plain non-comparison world samplers
/// frequently carry `ComparisonFunc = ALWAYS (8)`.
fn keep_kind(desc: &D3D12_SAMPLER_DESC) -> Option<Verdict> {
    let filter = desc.Filter.0;
    let reduction = (filter >> 7) & 3;
    if reduction == 1 {
        Some(Verdict::Comparison)
    } else if reduction != 0 {
        Some(Verdict::Reduction)
    } else if desc.MinLOD >= desc.MaxLOD {
        Some(Verdict::FlatLod)
    } else if filter & 0x40 == 0 && filter & 0x14 == 0 {
        Some(Verdict::Point)
    } else {
        None
    }
}

/// `desc` with `offset` added to its bias, or as it was when it is one of the
/// kinds kept.
fn apply(mut desc: D3D12_SAMPLER_DESC, offset: f32) -> (D3D12_SAMPLER_DESC, Verdict) {
    let verdict = if let Some(kept) = keep_kind(&desc) {
        kept
    } else if offset == 0.0 {
        Verdict::Same
    } else {
        let bias = if desc.MipLODBias.is_nan() { 0.0 } else { desc.MipLODBias };
        let new = (bias + offset).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
        if new == desc.MipLODBias {
            Verdict::Same
        } else {
            desc.MipLODBias = new;
            Verdict::Changed
        }
    };
    (desc, verdict)
}

/// Decodes console sampler `words` and applies `mode`/`ratio` without
/// double-stacking `Auto`/`AutoSoft` on top of a negative console secondary
/// bias (`words[12]` / `LARP_SECONDARY_BIAS`).
fn apply_console_with(
    words: &[u32; 27],
    aniso_point_mip: bool,
    mode: Mode,
    ratio: Option<f32>,
    secondary_on: bool,
) -> (D3D12_SAMPLER_DESC, Verdict) {
    let mut desc = crate::sampler::console_with_secondary(words, aniso_point_mip, secondary_on);
    if mode == Mode::Off {
        return (desc, Verdict::Same);
    }
    let off = offset(mode, ratio);
    if let Some(kept) = keep_kind(&desc) {
        return (desc, kept);
    }
    if off == 0.0 {
        return (desc, Verdict::Same);
    }
    let (primary, secondary) = crate::sampler::title_bias_parts_with(words, secondary_on);
    let base_bias = if desc.MipLODBias.is_nan() { 0.0 } else { desc.MipLODBias };
    let new = if matches!(mode, Mode::Auto | Mode::AutoSoft) && secondary < 0.0 && off < 0.0 {
        // Console already applied a negative secondary upscaler bias: take the
        // sharper of `base_bias` and `primary + off` without stacking both.
        let auto_target = (primary + off).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
        base_bias.min(auto_target)
    } else {
        (base_bias + off).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
    };
    let verdict = if new == desc.MipLODBias {
        Verdict::Same
    } else {
        desc.MipLODBias = new;
        Verdict::Changed
    };
    (desc, verdict)
}

fn apply_console(
    words: &[u32; 27],
    aniso_point_mip: bool,
    mode: Mode,
    ratio: Option<f32>,
) -> (D3D12_SAMPLER_DESC, Verdict) {
    apply_console_with(words, aniso_point_mip, mode, ratio, crate::sampler::secondary_bias_on())
}

/// Bucket edges of the title's own biases (upper bounds, the last open).
const EDGES: [f32; 6] = [-1.0, -0.5, -0.01, 0.01, 0.5, 1.0];
const LABELS: [&str; 7] = ["<-1", "-1..-0.5", "-0.5..0", "0", "0..0.5", "0.5..1", ">1"];

#[derive(Default)]
struct Stats {
    first: Option<Instant>,
    announced: bool,
    summarised: bool,
    total: u64,
    buckets: [u64; 7],
    changed: u64,
    same: u64,
    kept: [u64; 4],
}

impl Stats {
    fn add(&mut self, own: f32, verdict: Verdict) {
        self.total += 1;
        let own = if own.is_nan() { 0.0 } else { own };
        self.buckets[EDGES.iter().position(|&e| own < e).unwrap_or(EDGES.len())] += 1;
        match verdict {
            Verdict::Changed => self.changed += 1,
            Verdict::Same => self.same += 1,
            Verdict::Comparison => self.kept[0] += 1,
            Verdict::Reduction => self.kept[1] += 1,
            Verdict::FlatLod => self.kept[2] += 1,
            Verdict::Point => self.kept[3] += 1,
        }
    }

    fn summary(&self) -> String {
        let hist = LABELS
            .iter()
            .zip(self.buckets)
            .map(|(l, n)| format!("{l}: {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "LARP_MIP_BIAS: {} samplers; the title's own biases {hist}; changed {}, unchanged by the sum {}, kept: comparison {}, min/max {}, flat LOD range {}, point {}",
            self.total, self.changed, self.same, self.kept[0], self.kept[1], self.kept[2], self.kept[3]
        )
    }
}

fn stats() -> &'static Mutex<Stats> {
    static STATS: OnceLock<Mutex<Stats>> = OnceLock::new();
    STATS.get_or_init(Mutex::default)
}

fn record_stats(mode: Mode, ratio: Option<f32>, own_bias: f32, verdict: Verdict) {
    if SUMMARISED.load(Relaxed) {
        return;
    }
    let mut stats = stats().lock().unwrap_or_else(|e| e.into_inner());
    let first = *stats.first.get_or_insert_with(Instant::now);
    if !stats.announced {
        stats.announced = true;
        tracing::info!(
            "LARP_MIP_BIAS: {}; offset now {:+.3} (render/display {})",
            describe(mode),
            offset(mode, ratio),
            ratio.map_or("n/a, upscaler off".to_string(), |r| format!("{r:.3}"))
        );
    }
    stats.add(own_bias, verdict);
    if !stats.summarised && (stats.total >= SUMMARY_SAMPLERS || first.elapsed() >= SUMMARY_AFTER) {
        stats.summarised = true;
        SUMMARISED.store(true, Relaxed);
        tracing::info!("{}", stats.summary());
    }
}

pub(crate) fn adjust_console(words: &[u32; 27], aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
    let mode = mode();
    if mode == Mode::Off {
        return crate::sampler::console(words, aniso_point_mip);
    }
    let own_bias = crate::sampler::title_bias(words);
    let ratio = render_ratio();
    let (out, verdict) = apply_console(words, aniso_point_mip, mode, ratio);
    record_stats(mode, ratio, own_bias, verdict);
    out
}

/// The sampler the title made, with the switch's offset on its bias.
/// `Mode::Off` hands `desc` back untouched.
pub(crate) fn adjust(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    let mode = mode();
    if mode == Mode::Off {
        return desc;
    }
    let ratio = render_ratio();
    let (out, verdict) = apply(desc, offset(mode, ratio));
    record_stats(mode, ratio, desc.MipLODBias, verdict);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console_words(words: impl FnOnce(&mut [u32; 27])) -> [u32; 27] {
        let mut w = [0u32; 27];
        w[1] = 1; // bilinear
        w[2] = 1;
        w[3] = 2; // linear mips
        w[10] = 1000.0f32.to_bits();
        words(&mut w);
        w
    }

    fn desc(words: impl FnOnce(&mut [u32; 27])) -> D3D12_SAMPLER_DESC {
        let w = console_words(words);
        crate::sampler::console(&w, true)
    }

    #[test]
    fn the_switch_parses_and_defaults_to_auto_soft() {
        // Unset or blank env defaults to AutoSoft (`log2(render/display)`).
        assert_eq!(mode_for(None), Mode::AutoSoft);
        assert_eq!(mode_for(Some("")), Mode::AutoSoft);
        assert_eq!(mode_for(Some("   ")), Mode::AutoSoft);

        // Explicit disable forms return Mode::Off.
        for off in ["0", " 0 ", "0.0", "-0.0", "off", "OFF", "false", "FALSE", "no", "NO"] {
            assert_eq!(parse(off), Mode::Off, "{off:?}");
            assert_eq!(mode_for(Some(off)), Mode::Off, "{off:?}");
        }
        assert_eq!(parse(""), Mode::Off);
        assert_eq!(parse("nonsense"), Mode::Off);
        assert_eq!(parse("NaN"), Mode::Off);
        assert_eq!(parse("inf"), Mode::Off);

        // Auto, auto-soft, and explicit float overrides are preserved.
        assert_eq!(parse(" auto "), Mode::Auto);
        assert_eq!(mode_for(Some("auto")), Mode::Auto);
        assert_eq!(parse("AUTO-SOFT"), Mode::AutoSoft);
        assert_eq!(mode_for(Some("auto-soft")), Mode::AutoSoft);
        assert_eq!(parse("-1.5"), Mode::Offset(-1.5));
        assert_eq!(mode_for(Some("-1.5")), Mode::Offset(-1.5));
        assert_eq!(parse("0.5"), Mode::Offset(0.5));
        assert_eq!(parse("-99"), Mode::Offset(-MAX_OFFSET));
    }

    #[test]
    fn the_offsets_follow_the_guide() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        let r = |render: f32, display: f32| Some(render / display);
        assert!(close(offset(Mode::Auto, r(720.0, 1080.0)), -1.585));
        assert!(close(offset(Mode::Auto, r(720.0, 1440.0)), -2.0));
        assert!(close(offset(Mode::Auto, r(720.0, 2160.0)), -2.585));
        // AutoSoft: clamp(0.5 * log2(render/display), -0.75, 0.0).
        assert!(close(offset(Mode::AutoSoft, Some(0.77)), -0.189)); // UQ
        assert!(close(offset(Mode::AutoSoft, r(720.0, 1080.0)), -0.292)); // Quality
        assert!(close(offset(Mode::AutoSoft, Some(1.0 / 1.7)), -0.383)); // Balanced
        assert!(close(offset(Mode::AutoSoft, r(720.0, 1440.0)), -0.500)); // Performance
        assert!(close(offset(Mode::AutoSoft, r(720.0, 2160.0)), -0.750)); // Ultra Perf clamped at -0.75
        assert!(close(offset(Mode::AutoSoft, Some(1.0)), 0.0));
        assert!(close(offset(Mode::AutoSoft, Some(1.5)), 0.0)); // Supersampled clamped at 0.0
        // Without upscaler, or an unusable ratio: nothing.
        for ratio in [None, Some(0.0), Some(-1.0), Some(f32::NAN), Some(f32::INFINITY)] {
            assert_eq!(offset(Mode::Auto, ratio), 0.0, "{ratio:?}");
            assert_eq!(offset(Mode::AutoSoft, ratio), 0.0, "{ratio:?}");
        }
        assert_eq!(offset(Mode::Offset(0.5), None), 0.5);
        assert_eq!(offset(Mode::Offset(f32::NAN), None), 0.0);
        assert_eq!(offset(Mode::Off, r(720.0, 1080.0)), 0.0);
    }

    #[test]
    fn the_offset_adds_to_the_titles_bias_and_clamps() {
        let own = desc(|w| w[11] = (-0.5f32).to_bits());
        let (d, v) = apply(own, -1.5);
        assert_eq!((d.MipLODBias, v), (-2.0, Verdict::Changed));
        // Everything else is as it was.
        let mut back = d;
        back.MipLODBias = own.MipLODBias;
        assert_eq!(format!("{back:?}"), format!("{own:?}"));
        let (d, _) = apply(own, -100.0);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MIN);
        let (d, _) = apply(own, 100.0);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
        let (d, v) = apply(own, 0.0);
        assert_eq!((d.MipLODBias, v), (-0.5, Verdict::Same));
        // A bias already at the end the offset pushes towards stays.
        let at_min = desc(|w| w[11] = (-16.0f32).to_bits());
        assert_eq!(apply(at_min, -1.0).1, Verdict::Same);
    }

    #[test]
    fn comparison_func_always_on_non_comparison_sampler_is_not_skipped() {
        // Direct D3D12 CreateSampler world descriptor with reduction == 0 and
        // ComparisonFunc == ALWAYS (8) MUST still receive the negative mip bias.
        let mut world = desc(|w| {
            w[1] = 3;
            w[2] = 3;
            w[13] = 8;
        });
        world.ComparisonFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        assert_eq!((world.Filter.0 >> 7) & 3, 0);
        let (out, verdict) = apply(world, -0.585);
        assert_eq!(verdict, Verdict::Changed);
        assert!((out.MipLODBias - (-0.585)).abs() < 1e-5);

        // Console sampler with compare=8 (ALWAYS) must also receive bias.
        let w_always = console_words(|w| {
            w[1] = 3;
            w[2] = 3;
            w[13] = 8;
            w[16] = 8;
        });
        let (out_c, v_c) = apply_console(&w_always, true, Mode::AutoSoft, Some(2.0 / 3.0));
        assert_eq!(v_c, Verdict::Changed);
        assert!((out_c.MipLODBias - 0.5 * (2.0f32 / 3.0).log2()).abs() < 1e-4);
    }

    #[test]
    fn no_double_bias_stacking_when_console_secondary_bias_is_already_negative() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-4;
        let quality = Some(2.0f32 / 3.0);
        let auto_soft_q = (0.5 * (2.0f32 / 3.0).log2()).clamp(-0.75, 0.0); // -0.2925

        // With opt-in LARP_SECONDARY_BIAS=1: strong negative words[12] = -1.585 -> AutoSoft must NOT stack!
        let strong_sec = console_words(|w| {
            w[1] = 3;
            w[2] = 3;
            w[13] = 8;
            w[11] = 0.0f32.to_bits();
            w[12] = (-1.585f32).to_bits();
        });
        let (out, verdict) = apply_console_with(&strong_sec, true, Mode::AutoSoft, quality, true);
        assert_eq!(verdict, Verdict::Same);
        assert!(close(out.MipLODBias, -1.585), "got {}", out.MipLODBias);

        // With default LARP_SECONDARY_BIAS=0: words[12] is ignored and AutoSoft applies cleanly (-0.2925).
        let (out_def, verdict_def) = apply_console_with(&strong_sec, true, Mode::AutoSoft, quality, false);
        assert_eq!(verdict_def, Verdict::Changed);
        assert!(close(out_def.MipLODBias, auto_soft_q), "got {}", out_def.MipLODBias);

        // Mild negative secondary (-0.15) + AutoSoft (-0.2925) -> sharper -0.2925 wins, NOT -0.4425!
        let mild_sec = console_words(|w| {
            w[1] = 3;
            w[2] = 3;
            w[13] = 8;
            w[11] = 0.0f32.to_bits();
            w[12] = (-0.15f32).to_bits();
        });
        let (out, verdict) = apply_console_with(&mild_sec, true, Mode::AutoSoft, quality, true);
        assert_eq!(verdict, Verdict::Changed);
        assert!(close(out.MipLODBias, auto_soft_q), "got {}", out.MipLODBias);

        // Artist primary (-0.5) + secondary (-0.25) + AutoSoft at 0.5 (-0.5) -> -1.0, NOT -1.25!
        let artist_plus_sec = console_words(|w| {
            w[1] = 3;
            w[2] = 3;
            w[13] = 8;
            w[11] = (-0.5f32).to_bits();
            w[12] = (-0.25f32).to_bits();
        });
        let (out, verdict) = apply_console_with(&artist_plus_sec, true, Mode::AutoSoft, Some(0.5), true);
        assert_eq!(verdict, Verdict::Changed);
        assert!(close(out.MipLODBias, -1.0), "got {}", out.MipLODBias);

        // No secondary bias (words[12] = 0.0) -> AutoSoft applies cleanly (-0.2925).
        let no_sec = console_words(|w| {
            w[1] = 3;
            w[2] = 3;
            w[13] = 8;
            w[11] = 0.0f32.to_bits();
            w[12] = 0.0f32.to_bits();
        });
        let (out, verdict) = apply_console_with(&no_sec, true, Mode::AutoSoft, quality, true);
        assert_eq!(verdict, Verdict::Changed);
        assert!(close(out.MipLODBias, auto_soft_q), "got {}", out.MipLODBias);

        // Mode::Off with opt-in secondary still preserves sampler::console's words[12] secondary bias.
        let (out_off, verdict_off) = apply_console_with(&strong_sec, true, Mode::Off, quality, true);
        assert_eq!(verdict_off, Verdict::Same);
        assert!(close(out_off.MipLODBias, -1.585));
    }

    #[test]
    fn the_kinds_kept_keep_the_titles_bias() {
        let bias = 0.25f32.to_bits();
        let kept = |d: D3D12_SAMPLER_DESC, why: Verdict| {
            let (out, v) = apply(d, -2.0);
            assert_eq!(v, why);
            assert_eq!(out.MipLODBias, 0.25);
        };
        kept(desc(|w| (w[11], w[16]) = (bias, 4)), Verdict::Comparison);
        kept(desc(|w| (w[11], w[5]) = (bias, 1)), Verdict::Reduction);
        kept(desc(|w| (w[11], w[5]) = (bias, 2)), Verdict::Reduction);
        kept(desc(|w| (w[11], w[3]) = (bias, 0)), Verdict::FlatLod);
        kept(desc(|w| (w[11], w[9], w[10]) = (bias, 3.0f32.to_bits(), 3.0f32.to_bits())), Verdict::FlatLod);
        kept(desc(|w| (w[11], w[1], w[2]) = (bias, 0, 0)), Verdict::Point);
        // Point magnification alone, or anisotropic, are biased.
        assert_eq!(apply(desc(|w| (w[11], w[1], w[2]) = (bias, 0, 1)), -2.0).1, Verdict::Changed);
        assert_eq!(apply(desc(|w| (w[11], w[1], w[2], w[13]) = (bias, 3, 3, 8)), -2.0).1, Verdict::Changed);
    }

    #[test]
    fn the_histogram_buckets_the_titles_biases() {
        let mut s = Stats::default();
        for (own, v) in [
            (-2.0, Verdict::Changed),
            (-1.0, Verdict::Changed),
            (0.0, Verdict::Same),
            (0.0, Verdict::Point),
            (0.4, Verdict::Comparison),
            (7.0, Verdict::Reduction),
            (f32::NAN, Verdict::FlatLod),
        ] {
            s.add(own, v);
        }
        assert_eq!(s.buckets, [1, 1, 0, 3, 1, 0, 1]);
        assert_eq!((s.total, s.changed, s.same, s.kept), (7, 2, 1, [1, 1, 1, 1]));
        assert!(s.summary().contains("7 samplers"));
    }

    #[test]
    fn set_scale_updates_clears_and_respects_allow_remirror() {
        use std::cell::Cell;

        let remirrors = Cell::new(0u32);
        let bump = || remirrors.set(remirrors.get() + 1);
        let expect_change = mode() != Mode::Off;

        let _ = set_scale_with(None, false, bump);
        remirrors.set(0);
        assert_eq!(render_ratio(), None);

        // `allow_remirror = false` updates RENDER_RATIO and reports effective change
        // WITHOUT remirroring live shader-visible sampler heaps.
        assert_eq!(set_scale_with(Some(0.6667), false, bump), expect_change);
        assert_eq!(render_ratio(), Some(0.6667));
        assert_eq!(remirrors.get(), 0, "allow_remirror=false must never trigger remirror");

        // Identical ratio reports no change and never remirrors even when allow_remirror=true.
        assert!(!set_scale_with(Some(0.6667), true, bump));
        assert_eq!(remirrors.get(), 0);

        // `allow_remirror = true` triggers remirror once when effective offset changes.
        assert_eq!(set_scale_with(Some(0.5), true, bump), expect_change);
        assert_eq!(render_ratio(), Some(0.5));
        assert_eq!(remirrors.get(), u32::from(expect_change));

        // Different raw ratios that clamp to the exact same offset (-MAX_OFFSET) do NOT
        // count as an effective offset change and must NOT trigger a redundant remirror.
        let _ = set_scale_with(Some(1e-20), false, bump);
        let before = remirrors.get();
        assert!(!set_scale_with(Some(1e-21), true, bump));
        assert_eq!(remirrors.get(), before);

        // Clearing / invalid ratios reset to None and only remirror when allowed & changed.
        assert_eq!(set_scale_with(Some(0.0), true, bump), expect_change);
        assert_eq!(render_ratio(), None);
        let after_clear = remirrors.get();
        assert!(!set_scale_with(Some(-0.5), true, bump));
        assert!(!set_scale_with(Some(f32::NAN), true, bump));
        assert_eq!(render_ratio(), None);
        assert_eq!(remirrors.get(), after_clear);

        assert_eq!(set_scale(Some(0.5), false), expect_change);
        assert_eq!(render_ratio(), Some(0.5));
        assert_eq!(set_scale(None, false), expect_change);
        assert_eq!(render_ratio(), None);
    }
}
