//! Palette and telemetry [`Snapshot`] for the bespoke `LivingPrism`
//! Matte Charcoal & Warm Gold performance HUD and shader warm-up card.

use super::super::perf::Size;

/// Telemetry snapshot captured off the hot path and painted at 4 Hz (`250 ms`)
/// on the background `larp-perf-panel` thread.
#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) mode: Size,
    pub(super) fps: f64,
    pub(super) screen_fps: f64,
    /// Frame generation: frames shown per title frame (`0` = off), and whether AMD FSR/Ditto.
    pub(super) generation: (u32, bool),
    pub(super) frame_ms: f64,
    pub(super) low1_fps: f64,
    /// Whether enough frames have been collected to report 1% low (`>= 100` frames).
    pub(super) counted: bool,
    pub(super) gpu_busy_pct: Option<u32>,
    pub(super) copy_mb: f32,
    pub(super) vram_used_bytes: u64,
    pub(super) vram_budget_bytes: u64,
    pub(super) ram_bytes: u64,
    /// Recent frametimes (ms), oldest first, up to ~90 samples for the sparkline.
    pub(super) history_ms: Vec<f32>,
    /// Exact swap-chain `(width, height)` captured when this snapshot was built.
    pub(super) output: (u32, u32),
}

// Signature `LivingPrism` Matte Charcoal & Warm Gold palette (sRGB 0..255).
pub(super) const LP_GLASS_TOP: [u8; 3] = [21, 23, 28];       // subtle top charcoal sheen
pub(super) const LP_GLASS_BOT: [u8; 3] = [14, 15, 18];       // deep matte charcoal #0E0F12
pub(super) const LP_GLASS: [u8; 3] = [16, 17, 20];           // #101114
pub(super) const LP_WELL: [u8; 3] = [10, 11, 14];            // #0A0B0E recessed sparkline well
pub(super) const LP_TRACK: [u8; 3] = [28, 32, 40];           // #1C2028 progress bar track
pub(super) const LP_GOLD_DARK: [u8; 3] = [182, 122, 30];     // #B67A1E
pub(super) const LP_GOLD: [u8; 3] = [229, 169, 60];          // #E5A93C signature warm gold
pub(super) const LP_GOLD_BRIGHT: [u8; 3] = [246, 206, 115];  // #F6CE73 bright gold
pub(super) const LP_GOLD_TIP: [u8; 3] = [248, 218, 134];     // #F8DA86 specular facet / tip glow
pub(super) const LP_AMBER: [u8; 3] = [232, 152, 54];         // #E89836 35..54 fps
pub(super) const LP_CORAL: [u8; 3] = [224, 108, 101];        // #E06C65 < 35 fps / high VRAM
pub(super) const LP_WHITE: [u8; 3] = [242, 244, 248];        // #F2F4F8 crisp primary values
pub(super) const LP_SLATE: [u8; 3] = [142, 151, 168];        // #8E97A8 muted slate labels
pub(super) const LP_MUTED: [u8; 3] = [138, 148, 166];        // #8A94A6 subtle footer captions

pub(super) const LP_GLASS_ALPHA: f32 = 218.0 / 255.0;
pub(super) const LP_SHADER_GLASS_ALPHA: f32 = 230.0 / 255.0;
pub(super) const LP_WELL_ALPHA: f32 = 235.0 / 255.0;
pub(super) const LP_BORDER_ALPHA: f32 = 0.38;
pub(super) const LP_SHADER_BORDER_ALPHA: f32 = 0.45;
pub(super) const LP_DIVIDER_ALPHA: f32 = 0.22;

/// Semantic FPS tier color: Warm Gold `>= 55`, Amber `35..54`, Soft Coral `< 35`.
pub(super) fn fps_color(fps: f64) -> [u8; 3] {
    if fps >= 55.0 {
        LP_GOLD
    } else if fps >= 35.0 {
        LP_AMBER
    } else {
        LP_CORAL
    }
}
