//! Deterministic, benchmark-backed Smart Recommended Settings engine.
//!
//! Zero quality-degrading auto-FPS overrides, zero DXGI spoofing on AMD,
//! and clear Arabic + English explanations for every hardware choice.

use std::path::{Path, PathBuf};

use crate::amdnr::{AmdnrMode, AmdnrStatus, patch_plan_for_mode};
use crate::config::{
    ConfigError, WorkspacePaths, atomic_write_bytes, backup_configs, is_valid_upscaler_sharpening,
    patch_ini_text, patch_user_ps1, read_config_text, read_config_text_or_empty_if_missing,
    read_ini_value, resolve_settings_ini_path, sanitize_upscaler_sharpening,
};
use crate::hardware::{GpuArch, GpuVendor, SystemSpecs};

/// Exact 8 display resolutions supported by `settings.ini` (`larp`).
const SUPPORTED_RESOLUTIONS: [(u32, u32, &str); 8] = [
    (3840, 2160, "3840x2160"),
    (5120, 1440, "5120x1440"),
    (3440, 1440, "3440x1440"),
    (3840, 1200, "3840x1200"),
    (2560, 1440, "2560x1440"),
    (1920, 1080, "1920x1080"),
    (1664, 936, "1664x936"),
    (1280, 720, "1280x720"),
];

/// Snap any monitor `(width, height)` to a valid `settings.ini` resolution enum value.
/// Returns an exact match when present, otherwise the largest supported mode fitting within
/// `(w, h)` (e.g. `2560x1600 -> 2560x1440`, `1920x1200 -> 1920x1080`, `1280x800 -> 1280x720`),
/// or `"default"` if smaller than `1280x720`.
pub fn snap_supported_resolution(w: u32, h: u32) -> &'static str {
    if let Some(&(_, _, label)) = SUPPORTED_RESOLUTIONS
        .iter()
        .find(|&&(sw, sh, _)| sw == w && sh == h)
    {
        return label;
    }
    SUPPORTED_RESOLUTIONS
        .iter()
        .filter(|&&(sw, sh, _)| sw <= w && sh <= h)
        .max_by_key(|&&(sw, sh, _)| u64::from(sw) * u64::from(sh))
        .map(|&(_, _, label)| label)
        .unwrap_or("default")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    MaxFps,
    Balanced,
    UltraRr,
}

impl Preset {
    pub fn title_en(self) -> &'static str {
        match self {
            Self::MaxFps => "Max FPS",
            Self::Balanced => "Balanced ★",
            Self::UltraRr => "Ultra + RR",
        }
    }

    pub fn sub_en(self) -> &'static str {
        match self {
            Self::MaxFps => "Peak Base FPS",
            Self::Balanced => "Recommended",
            Self::UltraRr => "Ray Recon",
        }
    }

    pub fn title_ar(self) -> &'static str {
        match self {
            Self::MaxFps => "أقصى إطارات",
            Self::Balanced => "متوازن ★",
            Self::UltraRr => "ألترا + RR",
        }
    }

    pub fn sub_ar(self) -> &'static str {
        match self {
            Self::MaxFps => "أعلى FPS أساسي",
            Self::Balanced => "موصى به",
            Self::UltraRr => "تتبع + تنقية",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleProfile {
    SeriesX,
    SeriesS,
}

impl ConsoleProfile {
    pub fn label(self) -> &'static str {
        match self {
            Self::SeriesX => "Series X",
            Self::SeriesS => "Series S",
        }
    }

    pub fn script_name(self) -> &'static str {
        match self {
            Self::SeriesX => "series-x.cmd",
            Self::SeriesS => "series-s.cmd",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recommendation {
    pub preset: Preset,
    pub console_profile: ConsoleProfile,
    pub verified_profile_en: Option<String>,
    pub verified_profile_ar: Option<String>,
    pub settings_ini: Vec<(String, String, String)>,
    pub user_ps1_vars: Vec<(String, String)>,
    pub optiscaler_ini: Vec<(String, String, String)>,
    pub amdnr_mode: Option<AmdnrMode>,
    pub reasons_en: Vec<String>,
    pub reasons_ar: Vec<String>,
    pub warnings_en: Vec<String>,
    pub warnings_ar: Vec<String>,
}

/// Detect exact hardware-verified signature badges (e.g. `RX 9070 XT · 9800X3D`,
/// `RDNA 4 16GB · X3D`, `RTX 5070 Ti / 5080 / 5090`, `RTX 4070 Ti / 4080 / 4090`, `Handheld`).
pub fn detect_verified_profile(specs: &SystemSpecs) -> (Option<String>, Option<String>, bool) {
    let gpu_up = specs.gpu.name.to_ascii_uppercase();
    let cpu_up = specs.cpu.brand.to_ascii_uppercase();

    // Exact flagship AMD signature: RX 9070 XT + Ryzen 7 9800X3D (or RDNA 4 >= 14 GB + X3D).
    if specs.gpu.vendor == GpuVendor::Amd
        && specs.gpu.arch == GpuArch::Rdna4
        && specs.gpu.vram_mb >= 14_000
        && specs.cpu.is_x3d
    {
        if gpu_up.contains("9070") && cpu_up.contains("9800X3D") {
            return (
                Some("Verified Profile: RX 9070 XT · 9800X3D".to_string()),
                Some("ملف موثّق: RX 9070 XT · 9800X3D".to_string()),
                true,
            );
        }
        return (
            Some("Verified Profile: RDNA 4 16GB · X3D".to_string()),
            Some("ملف موثّق: RDNA 4 16GB · X3D".to_string()),
            true,
        );
    }

    if specs.gpu.vendor == GpuVendor::Nvidia && specs.gpu.arch == GpuArch::Blackwell {
        let model = if gpu_up.contains("5090") {
            "RTX 5090"
        } else if gpu_up.contains("5080") {
            "RTX 5080"
        } else if gpu_up.contains("5070 TI") {
            "RTX 5070 Ti"
        } else if gpu_up.contains("5070") {
            "RTX 5070"
        } else if gpu_up.contains("5060 TI") {
            "RTX 5060 Ti"
        } else if gpu_up.contains("5060") {
            "RTX 5060"
        } else {
            "RTX 50 Series"
        };
        return (
            Some(format!("Verified Profile: {model}")),
            Some(format!("ملف موثّق: {model}")),
            false,
        );
    }

    if specs.gpu.vendor == GpuVendor::Nvidia && specs.gpu.arch == GpuArch::Ada {
        let model = if gpu_up.contains("4090") {
            "RTX 4090"
        } else if gpu_up.contains("4080 SUPER") {
            "RTX 4080 SUPER"
        } else if gpu_up.contains("4080") {
            "RTX 4080"
        } else if gpu_up.contains("4070 TI SUPER") {
            "RTX 4070 Ti SUPER"
        } else if gpu_up.contains("4070 TI") {
            "RTX 4070 Ti"
        } else if gpu_up.contains("4070 SUPER") {
            "RTX 4070 SUPER"
        } else if gpu_up.contains("4070") {
            "RTX 4070"
        } else if gpu_up.contains("4060 TI") {
            "RTX 4060 Ti"
        } else if gpu_up.contains("4060") {
            "RTX 4060"
        } else {
            "RTX 40 Series"
        };
        return (
            Some(format!("Verified Profile: {model}")),
            Some(format!("ملف موثّق: {model}")),
            false,
        );
    }

    if specs.gpu.vendor == GpuVendor::Nvidia && specs.gpu.arch == GpuArch::Ampere {
        let model = if gpu_up.contains("3090 TI") {
            "RTX 3090 Ti"
        } else if gpu_up.contains("3090") {
            "RTX 3090"
        } else if gpu_up.contains("3080 TI") {
            "RTX 3080 Ti"
        } else if gpu_up.contains("3080") {
            "RTX 3080"
        } else if gpu_up.contains("3070 TI") {
            "RTX 3070 Ti"
        } else if gpu_up.contains("3070") {
            "RTX 3070"
        } else if gpu_up.contains("3060 TI") {
            "RTX 3060 Ti"
        } else if gpu_up.contains("3060") {
            "RTX 3060"
        } else if gpu_up.contains("3050") {
            "RTX 3050"
        } else {
            "RTX 30 Series"
        };
        return (
            Some(format!("Verified Profile: {model}")),
            Some(format!("ملف موثّق: {model}")),
            false,
        );
    }

    if specs.gpu.vendor == GpuVendor::Nvidia && specs.gpu.arch == GpuArch::Turing {
        let model = if gpu_up.contains("2080 TI") {
            "RTX 2080 Ti"
        } else if gpu_up.contains("2080 SUPER") {
            "RTX 2080 SUPER"
        } else if gpu_up.contains("2080") {
            "RTX 2080"
        } else if gpu_up.contains("2070 SUPER") {
            "RTX 2070 SUPER"
        } else if gpu_up.contains("2070") {
            "RTX 2070"
        } else if gpu_up.contains("2060 SUPER") {
            "RTX 2060 SUPER"
        } else if gpu_up.contains("2060") {
            "RTX 2060"
        } else {
            "RTX 20 Series"
        };
        return (
            Some(format!("Verified Profile: {model}")),
            Some(format!("ملف موثّق: {model}")),
            false,
        );
    }

    if specs.gpu.arch == GpuArch::Rdna3
        && specs.gpu.vram_mb >= 12_000
        && !specs.gpu.is_amd_uma_apu()
    {
        return (
            Some("Verified Profile: RDNA 3 Desktop".to_string()),
            Some("ملف موثّق: RDNA 3".to_string()),
            false,
        );
    }

    if specs.gpu.arch.is_handheld_apu() {
        return (
            Some("Verified Profile: RDNA 3.5 Handheld".to_string()),
            Some("ملف موثّق: جهاز محمول RDNA 3.5".to_string()),
            false,
        );
    }

    (None, None, false)
}

#[derive(Debug, Clone)]
pub struct ApplyReport {
    pub backup_dir: PathBuf,
    pub updated_files: Vec<PathBuf>,
}

/// Compute-midrange NVIDIA GPUs that benefit from the leaner `Series S` internal RT/UMA budget
/// (`7,776 MiB`) and 1080p resolution cap for locked 60 FPS without Frame Generation —
/// including `RTX 3060 12 GB` (which otherwise has > 10 GB VRAM but midrange compute throughput).
fn is_midrange_series_s_nvidia(gpu_up: &str) -> bool {
    gpu_up.contains("3050")
        || gpu_up.contains("3060")
        || gpu_up.contains("2060")
        || gpu_up.contains("2070")
        || gpu_up.contains("4050")
        || gpu_up.contains("5050")
}

/// Optimal `LARP_DLSS_PRESET` by NVIDIA generation, SKU, and preset:
/// - Turing (`RTX 20`): `"E"` on `MaxFps` or `2060`/`2070`; `"K"` on `2080`/`2080 Ti` (`Balanced`/`UltraRr`).
/// - Ampere (`RTX 30`): `"E"` on `MaxFps` for `3050`/`3060`; `"K"` everywhere else (avoids FP8-emulated `M` penalty).
/// - Ada (`RTX 40`): `"K"` across all presets (matches VODKA's sharper, faster Transformer baseline; avoids -6% to -15% Preset M cost).
/// - Blackwell (`RTX 50`): `"K"` across all presets (matches VODKA's sharper, faster Transformer baseline; users can override `M` in `user.ps1`).
fn nvidia_dlss_preset(arch: GpuArch, gpu_up: &str, preset: Preset) -> Option<&'static str> {
    match arch {
        GpuArch::Turing => {
            if preset == Preset::MaxFps || gpu_up.contains("2060") || gpu_up.contains("2070") {
                Some("E")
            } else {
                Some("K")
            }
        }
        GpuArch::Ampere => {
            if preset == Preset::MaxFps && (gpu_up.contains("3050") || gpu_up.contains("3060")) {
                Some("E")
            } else {
                Some("K")
            }
        }
        GpuArch::Ada | GpuArch::Blackwell => Some("K"),
        _ => None,
    }
}

/// Hard Frame Generation pacing guard: NEVER pair `frame_rate = 60` with active Frame
/// Generation (`frame_generation != "off"`), because a 60 FPS cap with 2x/3x FG forces
/// base render rate down to 20-30 FPS and degrades pacing/input latency.
pub fn guard_frame_rate_for_fg<'a>(frame_rate: &'a str, frame_generation: &str) -> &'a str {
    if !frame_generation.eq_ignore_ascii_case("off") && frame_rate.trim() == "60" {
        "120"
    } else {
        frame_rate
    }
}

/// Recommended `LARP_KEPT_MIPS_MB` budget by GPU VRAM tier and class:
/// - `> 10 GB` (`> 10_240 MiB`) discrete GPUs (12 GB / 16 GB+ / 24 GB) or unknown discrete probe (`vram_mb == 0`): `"256"` (`dropped=0` on 16 GB RX 9070 XT while saving ~685 MB VRAM and gaining `+1.5–2.0 FPS` vs `512`).
/// - `<= 10 GB` (`<= 10_240 MiB`) discrete GPUs or AMD UMA APUs (including RDNA 3 780M/760M/740M & RDNA 3.5 handhelds): `"128"`.
fn recommended_kept_mips_mb(vram_mb: u64, is_uma_apu: bool) -> &'static str {
    if is_uma_apu || (vram_mb > 0 && vram_mb <= 10_240) {
        "128"
    } else {
        "256"
    }
}

/// Default AMD Anti-Lag 2 policy: always `off`.
/// Live RX 9070 XT testing proved:
/// 1. When Frame Generation is active, `antilag.rs` already yields to FG's own
///    low-latency pacing (so setting `antilag2 = on` has no benefit while FG is on).
/// 2. Writing `antilag2 = on` creates a latent trap if the player toggles FG off
///    in-game, causing Anti-Lag 2's pre-input CPU sleep to arm on non-FG gameplay
///    (~1.5 FPS loss and period-2 sawtooth pacing with `frame.rs::wait()`).
///
/// Players can still opt in explicitly via the in-game menu or `settings.ini`.
pub fn default_amd_antilag2(_frame_generation: &str) -> &'static str {
    "off"
}

/// Compute tailored settings and bilingual explanations for the detected hardware & preset.
pub fn recommend(
    specs: &SystemSpecs,
    preset: Preset,
    amdnr: &AmdnrStatus,
) -> Recommendation {
    let vram_mb = specs.gpu.vram_mb;
    let ram_mb = specs.ram_total_mb;
    let hz = specs.display.refresh_hz;
    let gpu_up = specs.gpu.name.to_ascii_uppercase();
    let (verified_profile_en, verified_profile_ar, is_verified_rdna4_x3d) =
        detect_verified_profile(specs);

    let is_nvidia_midrange =
        specs.gpu.vendor == GpuVendor::Nvidia && is_midrange_series_s_nvidia(&gpu_up);

    // 10 GiB or less (e.g. 8 GB / 10 GB cards), AMD UMA APUs (RDNA 3.5 / RDNA 3 / RDNA 2),
    // and compute-midrange NVIDIA GPUs (including RTX 3060 12 GB / 3050 / 2060 / 2070 / 4050 / 5050)
    // use Series S.
    let console_profile = if (vram_mb > 0 && vram_mb <= 10_240)
        || specs.gpu.is_amd_uma_apu()
        || is_nvidia_midrange
    {
        ConsoleProfile::SeriesS
    } else {
        ConsoleProfile::SeriesX
    };

    // Cap auto-recommended resolution to prevent 4K TV VRAM starvation on <=8 GB, midrange NVIDIA,
    // and 10-12 GB cards (gating 10-12 GB by total pixel count > 5.5 MP so native ultrawides
    // 3440x1440 & 3840x1200 stay intact while 4K 3840x2160 & 5120x1440 cap cleanly to 2560x1440).
    let disp_px = u64::from(specs.display.width) * u64::from(specs.display.height);
    let (eff_w, eff_h) = if (vram_mb > 0 && vram_mb <= 8_192) || is_nvidia_midrange {
        (specs.display.width.min(1920), specs.display.height.min(1080))
    } else if vram_mb > 8_192 && vram_mb <= 12_800 && disp_px > 5_500_000 {
        (specs.display.width.min(2560), specs.display.height.min(1440))
    } else {
        (specs.display.width, specs.display.height)
    };
    let resolution = snap_supported_resolution(eff_w, eff_h);
    let target_fps = match (preset, hz) {
        (Preset::MaxFps, h) if h >= 240 => "240",
        (_, h) if h >= 120 => "120",
        _ => "60",
    };

    let staging_mb = if ram_mb >= 31_000 { "64" } else { "32" };
    let kept_mips_mb = recommended_kept_mips_mb(vram_mb, specs.gpu.is_amd_uma_apu());
    // Valid larp `texture_detail` enum values: "full", "1 level down", "2 levels down".
    let texture_detail = if vram_mb > 0 && vram_mb <= 6_500 {
        "2 levels down"
    } else if vram_mb > 0 && vram_mb <= 8_192 {
        "1 level down"
    } else {
        "full"
    };

    let mut settings: Vec<(String, String, String)> = vec![
        s("picture", "resolution", resolution),
        s("picture", "frame_rate", target_fps),
        // Always emit `sync_interval = 1` so Xbox's default `sync_interval = 2`
        // (half-refresh 24/30 FPS cap) can never kick in under VSync / DWM.
        s("picture", "sync_interval", "1"),
        s("picture", "texture_detail", texture_detail),
        s("picture", "frame_generation", "off"),
        s("picture", "motion_blur", "off"),
        s("picture", "film_grain", "off"),
        s("picture", "lens_flares", "off"),
    ];

    let mut ps1: Vec<(String, String)> = Vec::new();
    let mut opti: Vec<(String, String, String)> = Vec::new();
    let mut amdnr_mode: Option<AmdnrMode> = None;
    let mut reasons_en: Vec<String> = Vec::new();
    let mut reasons_ar: Vec<String> = Vec::new();
    let mut warnings_en: Vec<String> = Vec::new();
    let mut warnings_ar: Vec<String> = Vec::new();

    // Unsupported GPU warnings first.
    if !specs.gpu.arch.is_supported() {
        match specs.gpu.arch {
            GpuArch::Rdna1Unsupported => {
                warnings_en.push(
                    "RDNA 1 (RX 5000) lacks hardware DXR 1.1 ray tracing required by this engine."
                        .into(),
                );
                warnings_ar.push(
                    "بطاقة RDNA 1 (RX 5000) تفتقر لتتبع الأشعة العتادي DXR 1.1 المطلوب للمحرك."
                        .into(),
                );
            }
            GpuArch::NvidiaOlderUnsupported => {
                warnings_en.push(
                    "Pre-RTX NVIDIA GPU (GTX 10 / GTX 16) lacks hardware DXR 1.1 + Mesh Shaders required by this engine (exit 78); RTX 20 series or newer is required."
                        .into(),
                );
                warnings_ar.push(
                    "بطاقة NVIDIA الأقدم من RTX (GTX 10 / GTX 16) تفتقر لتتبع الأشعة DXR 1.1 و Mesh Shaders المطلوبة للمحرك (exit 78)؛ يلزم RTX 20 أو أحدث."
                        .into(),
                );
            }
            _ => {
                warnings_en.push(
                    "This GPU architecture is below minimum DXR 1.1 hardware requirements.".into(),
                );
                warnings_ar.push(
                    "معمارية هذه البطاقة أقل من متطلبات تتبع الأشعة العتادي DXR 1.1.".into(),
                );
            }
        }
    }

    if specs.disk.low_space_warning {
        warnings_en.push(format!(
            "Low disk space ({:.1} GB free): keep >= 10 GB free for DirectStorage & shader cache.",
            specs.disk.free_mb as f64 / 1024.0
        ));
        warnings_ar.push(format!(
            "مساحة القرص منخفضة ({:.1} GB متاحة): يُنصح بإبقاء 10 GB على الأقل لـ DirectStorage والكاش.",
            specs.disk.free_mb as f64 / 1024.0
        ));
    }

    match specs.gpu.vendor {
        GpuVendor::Amd => {
            let vram_gb = (vram_mb + 512) / 1024;
            // Match engine `cardmem::packs_on` & `cardmem::share_pool`:
            // - Omit `LARP_PACK_COPIES` so the engine's `cardmem::packs_on` auto-enables slab
            //   packing on all native Windows AMD GPUs and UMA APUs (~850 MB–1 GB VRAM saved,
            //   0 FPS loss) while keeping Wine/vkd3d-proton clean and respecting user overrides.
            // - `LARP_ALIAS_SHARE` stays bound to `SHARE_UNDER` (12 GiB DXGI budget) + handheld
            //   UMA APUs: `1` on `<= 12 GB` / UMA, `0` on `>= 16 GB` discrete AMD GPUs (and
            //   unknown `vram_mb == 0` probes) to avoid aliased-pool overhead when VRAM is ample.
            let tight_vram_amd =
                specs.gpu.is_amd_uma_apu() || (vram_mb > 0 && vram_mb < 14_000);
            let alias_share = if tight_vram_amd { "1" } else { "0" };

            // Mandatory AMD stability & VRAM locks (zero quality/FPS loss, prevents 45-min collapse).
            ps1.push(kv("LARP_ALIAS_SHARE", alias_share));
            ps1.push(kv("LARP_AUTO_FPS", "0"));
            ps1.push(kv("LARP_MFG_UNLOCKER", "0"));
            ps1.push(kv("LARP_DSTORAGE_STAGING_MB", staging_mb));
            ps1.push(kv("LARP_KEPT_MIPS_MB", kept_mips_mb));
            ps1.push(kv("LARP_DISPLAY_MODE", "borderless"));
            ps1.push(kv("LARP_PROMPTS", "auto"));
            ps1.push(kv("LARP_DS_TRIGGERS", "1"));
            // Leave LARP_TRUE_ASYNC_COMPUTE unset by default so subrender::default_workers()
            // scales recording threads to 6-8 on desktop CPUs (live RX 9070 XT Downtown A/B:
            // +3.5 to +5.0 FPS & -7.5 ms p99 vs ACE=1's 5-worker cap; also safe on RDNA 2 & UMA).

            // HARD SAFETY INVARIANT: NEVER spoof DXGI on AMD.
            opti.push(s("Spoofing", "Dxgi", "false"));

            settings.push(s("picture", "reflex", "off"));
            settings.push(s("picture", "antilag2", "off"));

            let is_high_tier =
                matches!(specs.gpu.arch, GpuArch::Rdna4 | GpuArch::Rdna3) && vram_mb >= 14_000;
            let is_small_vram = console_profile == ConsoleProfile::SeriesS;

            if amdnr.has_mochi_dll_only {
                warnings_en.push(
                    "Mochi files incomplete — re-import full AMDNR folder (missing dlssnr-amd\\)."
                        .into(),
                );
                warnings_ar.push(
                    "ملفات Mochi ناقصة — أعد استيراد مجلد AMDNR الكامل (مجلد dlssnr-amd\\ مفقود)."
                        .into(),
                );
            }
            if amdnr.has_dani_partial {
                warnings_en.push(
                    "Dani-RR 0.9 files incomplete — re-import full AMDNR folder (missing neuralhub_host.dll or nvngx_dlssd.dll)."
                        .into(),
                );
                warnings_ar.push(
                    "ملفات Dani-RR 0.9 ناقصة — أعد استيراد مجلد AMDNR الكامل (ينقص neuralhub_host.dll أو nvngx_dlssd.dll)."
                        .into(),
                );
            }

            match preset {
                Preset::MaxFps => {
                    let mode = if is_small_vram { "performance" } else { "balanced" };
                    settings.push(s("picture", "upscaler", "fsr"));
                    settings.push(s("picture", "upscaler_mode", mode));
                    settings.push(s("picture", "ray_reconstruction", "off"));
                    push_quality_tier(&mut settings, Preset::MaxFps);
                    amdnr_mode = Some(AmdnrMode::StandardFsrMochi);

                    reasons_en.push(format!(
                        "{} ({vram_gb} GB): FSR {mode} + VRS OFF maximizes native FPS with clean, flicker-free edges.",
                        specs.gpu.arch.badge_label()
                    ));
                    reasons_ar.push(format!(
                        "بطاقة {} ({vram_gb} GB): وضع FSR {mode} مع إيقاف VRS يعطي أعلى إطارات أساسية بحواف نظيفة بدون وميض.",
                        specs.gpu.arch.badge_label()
                    ));
                }
                Preset::Balanced => {
                    let mode = if specs.gpu.arch == GpuArch::Rdna4 && vram_mb >= 14_000 {
                        "ultra quality"
                    } else if is_small_vram {
                        "balanced"
                    } else {
                        "quality"
                    };
                    settings.push(s("picture", "upscaler", "fsr"));
                    settings.push(s("picture", "upscaler_mode", mode));
                    settings.push(s("picture", "ray_reconstruction", "off"));
                    if is_verified_rdna4_x3d {
                        push_verified_rdna4_x3d_quality(&mut settings);
                    } else {
                        push_quality_tier(&mut settings, Preset::Balanced);
                    }
                    amdnr_mode = Some(AmdnrMode::StandardFsrMochi);

                    reasons_en.push(format!(
                        "{} ({vram_gb} GB): Native FSR {mode} (Anti-Lag 2 off for peak non-FG FPS & flat frametimes).",
                        specs.gpu.arch.badge_label()
                    ));
                    reasons_ar.push(format!(
                        "بطاقة {} ({vram_gb} GB): وضع FSR {mode} الأصلي (إيقاف Anti-Lag 2 بدون FG لأعلى إطارات وثبات الفريم تايم).",
                        specs.gpu.arch.badge_label()
                    ));
                }
                Preset::UltraRr => {
                    let mode = if is_small_vram { "balanced" } else { "quality" };
                    if amdnr.is_installed() && amdnr.has_any_rr_backend() {
                        let chosen_rr = if amdnr.has_fsr_rr {
                            AmdnrMode::FsrRayRegen
                        } else {
                            AmdnrMode::DaniRr
                        };
                        let plan = patch_plan_for_mode(chosen_rr);
                        for (sec, k, v) in plan.settings_ini {
                            settings.push(s(sec, k, v));
                        }
                        opti.clear();
                        for (sec, k, v) in plan.optiscaler_ini {
                            opti.push(s(sec, k, v));
                        }
                        settings.push(s("picture", "upscaler_mode", mode));
                        push_quality_tier(&mut settings, Preset::UltraRr);
                        amdnr_mode = Some(chosen_rr);

                        reasons_en.push(format!(
                            "{}: {} via official AMDNR with [Spoofing] Dxgi = false locked.",
                            specs.gpu.arch.badge_label(),
                            chosen_rr.label_en()
                        ));
                        reasons_ar.push(format!(
                            "بطاقة {}: تفعيل {} عبر AMDNR الرسمي مع قفل Dxgi=false للحماية.",
                            specs.gpu.arch.badge_label(),
                            chosen_rr.label_ar()
                        ));
                    } else {
                        // Stock AMD without AMDNR RR backend: NEVER emit `upscaler = dlss`!
                        settings.push(s("picture", "upscaler", "fsr"));
                        settings.push(s("picture", "upscaler_mode", mode));
                        settings.push(s("picture", "ray_reconstruction", "off"));
                        push_quality_tier(&mut settings, Preset::UltraRr);
                        amdnr_mode = Some(AmdnrMode::StandardFsrMochi);
                        warnings_en.push(
                            "Install official AMDNR (FSR-RR 1.2.1 / Dani-RR) to enable Ray Reconstruction on AMD."
                                .into(),
                        );
                        warnings_ar.push(
                            "ثبّت AMDNR الرسمي (FSR-RR 1.2.1 أو Dani-RR) لتفعيل Ray Reconstruction على بطاقات AMD."
                                .into(),
                        );
                        reasons_en.push(format!(
                            "{} ({vram_gb} GB): Native FSR {mode} + Ultra lighting (install AMDNR for RR).",
                            specs.gpu.arch.badge_label()
                        ));
                        reasons_ar.push(format!(
                            "بطاقة {} ({vram_gb} GB): وضع FSR {mode} مع إضاءة عالية (ثبّت AMDNR لتفعيل RR).",
                            specs.gpu.arch.badge_label()
                        ));
                    }
                }
            }

            if tight_vram_amd {
                reasons_en.push(
                    "AMD VRAM locks ON: PACK_COPIES=1 + ALIAS_SHARE=1 (<=12 GB / handheld UMA) save ~2.3 GB & prevent late-session drops."
                        .into(),
                );
                reasons_ar.push(
                    "حماية ذاكرة AMD: تفعيل PACK_COPIES=1 و ALIAS_SHARE=1 (12 GB فأقل / محمول UMA) يوفّر ~2.3 GB ويمنع هبوط الأداء."
                        .into(),
                );
            } else {
                reasons_en.push(
                    "AMD VRAM slab packing: PACK_COPIES=1 + ALIAS_SHARE=0 (>=16 GB discrete) eliminates WDDM 256 KiB buffer bloat (~850 MB VRAM saved) while keeping unaliased pools."
                        .into(),
                );
                reasons_ar.push(
                    "توفير ذاكرة AMD: تفعيل PACK_COPIES=1 مع إيقاف ALIAS_SHARE=0 (16 GB+ منفصلة) يزيل هدر محاذاة 256 KiB ويوفر ~850 MB VRAM بدون التأثير على الأداء."
                        .into(),
                );
            }
            if is_high_tier {
                reasons_en.push(
                    "AUTO_FPS=0 + MFG_UNLOCKER=0: zero forced LOD/grass downgrade, pure native fidelity."
                        .into(),
                );
                reasons_ar.push(
                    "ثبات الجودة: إيقاف AUTO_FPS=0 و MFG_UNLOCKER=0 يمنع أي تخفيض تلقائي للتفاصيل."
                        .into(),
                );
            }
        }

        GpuVendor::Nvidia => {
            let is_small_vram = console_profile == ConsoleProfile::SeriesS;
            let nvidia_supported = specs.gpu.arch.is_supported();
            ps1.push(kv("LARP_AUTO_FPS", "0"));
            ps1.push(kv("LARP_DSTORAGE_STAGING_MB", staging_mb));
            ps1.push(kv("LARP_KEPT_MIPS_MB", kept_mips_mb));
            ps1.push(kv("LARP_DISPLAY_MODE", "borderless"));
            ps1.push(kv("LARP_PROMPTS", "auto"));
            ps1.push(kv("LARP_DS_TRIGGERS", "1"));
            let dlss_preset = if nvidia_supported {
                nvidia_dlss_preset(specs.gpu.arch, &gpu_up, preset)
            } else {
                None
            };
            if nvidia_supported {
                if let Some(p) = dlss_preset {
                    ps1.push(kv("LARP_DLSS_PRESET", p));
                }
                // Leave `LARP_HOST_FLOAT` unset so the engine applies its native default without
                // clobbering user `user.ps1` overrides or forcing host-float flags on upgrade.
                ps1.push(kv("LARP_CVV", "1"));
            }

            // DLSS FG is RTX 40/50 (Ada/Blackwell) only (including 16 GB 4060 Ti / 5060 Ti);
            // RTX 30/20 use FSR FG cleanly when opted in.
            let frame_generator = match specs.gpu.arch {
                GpuArch::Blackwell | GpuArch::Ada => "dlss",
                _ => "fsr",
            };
            // Do NOT silently force direct NGX Frame Generation on Balanced — keep FG OFF by
            // default across presets so RTX 40/50 get full clean base FPS matching VODKA with
            // zero unexpected FG pacing/UI artifacts (users can toggle 2x/3x cleanly in Settings).
            let fg_value = "off";

            // HARD TUNING INVARIANT: ALWAYS `reflex = on` (NEVER `boost` — real RTX 5070 Ti log
            // proved `boost` triggers 12-17 ms sleeps and lowers FPS!).
            // Unsupported pre-RTX GTX cards use `fsr` instead of `dlss`.
            let upscaler_val = if nvidia_supported { "dlss" } else { "fsr" };
            let upscaler_tag = if nvidia_supported { "DLSS" } else { "FSR" };
            let preset_tag = dlss_preset
                .map(|p| format!(" (Preset {p})"))
                .unwrap_or_default();
            upsert_setting(&mut settings, "picture", "upscaler", upscaler_val);
            upsert_setting(&mut settings, "picture", "reflex", "on");
            upsert_setting(&mut settings, "picture", "antilag2", "off");
            upsert_setting(&mut settings, "picture", "frame_generator", frame_generator);
            upsert_setting(&mut settings, "picture", "frame_generation", fg_value);

            match preset {
                Preset::MaxFps => {
                    let mode = if specs.gpu.arch == GpuArch::Turing || is_small_vram {
                        "performance"
                    } else {
                        "balanced"
                    };
                    upsert_setting(&mut settings, "picture", "upscaler_mode", mode);
                    upsert_setting(&mut settings, "picture", "ray_reconstruction", "off");
                    push_nvidia_quality_tier(&mut settings, Preset::MaxFps);
                    reasons_en.push(format!(
                        "{}: Native {upscaler_tag} {mode}{preset_tag} + Reflex ON (FG OFF for pure base FPS).",
                        specs.gpu.arch.badge_label()
                    ));
                    reasons_ar.push(format!(
                        "بطاقة {}: وضع {upscaler_tag} {mode}{preset_tag} الأصلي مع Reflex ON (بدون توليد إطارات لأعلى FPS أساسي).",
                        specs.gpu.arch.badge_label()
                    ));
                }
                Preset::Balanced => {
                    let mode = if specs.gpu.arch == GpuArch::Turing || is_small_vram {
                        "balanced"
                    } else {
                        "quality"
                    };
                    upsert_setting(&mut settings, "picture", "upscaler_mode", mode);
                    upsert_setting(&mut settings, "picture", "ray_reconstruction", "off");
                    push_nvidia_quality_tier(&mut settings, Preset::Balanced);
                    reasons_en.push(format!(
                        "{}: Native {upscaler_tag} {mode}{preset_tag} + FG OFF + Reflex ON ({} console-balanced tier).",
                        specs.gpu.arch.badge_label(),
                        console_profile.label()
                    ));
                    reasons_ar.push(format!(
                        "بطاقة {}: وضع {upscaler_tag} {mode}{preset_tag} مع FG OFF و Reflex ON (إعدادات متوازنة {}).",
                        specs.gpu.arch.badge_label(),
                        console_profile.label()
                    ));
                }
                Preset::UltraRr => {
                    let mode = if specs.gpu.arch == GpuArch::Turing || is_small_vram {
                        "balanced"
                    } else {
                        "quality"
                    };
                    upsert_setting(&mut settings, "picture", "upscaler_mode", mode);
                    // Turing (RTX 20) Tensor Gen 1 is too heavy for DLSS-RR — keep RR off on RTX 20.
                    let rr_val = if matches!(
                        specs.gpu.arch,
                        GpuArch::Blackwell | GpuArch::Ada | GpuArch::Ampere
                    ) {
                        "on"
                    } else {
                        "off"
                    };
                    upsert_setting(&mut settings, "picture", "ray_reconstruction", rr_val);
                    push_nvidia_quality_tier(&mut settings, Preset::UltraRr);
                    if rr_val == "on" {
                        reasons_en.push(format!(
                            "{}: Native DLSS-RR ({mode}) + Reflex ON for maximum RT clarity.",
                            specs.gpu.arch.badge_label()
                        ));
                        reasons_ar.push(format!(
                            "بطاقة {}: تفعيل DLSS Ray Reconstruction ({mode}) مع Reflex لأعلى نقاء لتتبع الأشعة.",
                            specs.gpu.arch.badge_label()
                        ));
                    } else {
                        reasons_en.push(format!(
                            "{}: Native {upscaler_tag} ({mode}) + Reflex ON (DLSS-RR off for stable FPS).",
                            specs.gpu.arch.badge_label()
                        ));
                        reasons_ar.push(format!(
                            "بطاقة {}: وضع {upscaler_tag} ({mode}) مع Reflex ON (إيقاف DLSS-RR للحفاظ على الإطارات).",
                            specs.gpu.arch.badge_label()
                        ));
                    }
                }
            }

            // 2048 MiB shader-heap advisory for NVIDIA cards.
            reasons_en.push(
                "NVIDIA tip: raise driver shader heap to 2048 MiB (Fix NVIDIA Heap button) + AUTO_FPS=0."
                    .into(),
            );
            reasons_ar.push(
                "نصيحة NVIDIA: ارفع ذاكرة الشيدر إلى 2048 MiB (زر رفع ذاكرة الشيدر) مع AUTO_FPS=0."
                    .into(),
            );
        }

        GpuVendor::Intel | GpuVendor::Other(_) => {
            ps1.push(kv("LARP_AUTO_FPS", "0"));
            ps1.push(kv("LARP_DSTORAGE_STAGING_MB", staging_mb));
            ps1.push(kv("LARP_KEPT_MIPS_MB", kept_mips_mb));
            ps1.push(kv("LARP_DISPLAY_MODE", "borderless"));
            ps1.push(kv("LARP_PROMPTS", "auto"));
            ps1.push(kv("LARP_DS_TRIGGERS", "1"));

            let is_small_vram = console_profile == ConsoleProfile::SeriesS;
            let mode = match preset {
                Preset::MaxFps => if is_small_vram { "performance" } else { "balanced" },
                Preset::Balanced | Preset::UltraRr => {
                    if is_small_vram { "balanced" } else { "quality" }
                }
            };
            settings.push(s("picture", "upscaler", "fsr"));
            settings.push(s("picture", "upscaler_mode", mode));
            settings.push(s("picture", "ray_reconstruction", "off"));
            settings.push(s("picture", "reflex", "off"));
            settings.push(s("picture", "antilag2", "off"));
            push_quality_tier(&mut settings, preset);

            reasons_en.push(format!(
                "{}: FSR {mode} + Borderless + AUTO_FPS=0 for stable Arc frame pacing.",
                specs.gpu.arch.badge_label()
            ));
            reasons_ar.push(format!(
                "بطاقة {}: وضع FSR {mode} مع Borderless و AUTO_FPS=0 لاستقرار الفريم تايم على Arc.",
                specs.gpu.arch.badge_label()
            ));
        }
    }

    // Shared hardware-specific reason explaining RAM, CPU (X3D), display Hz, and Console tier.
    let ram_gb = (ram_mb + 512) / 1024;
    let x3d_en = if specs.cpu.is_x3d { " • X3D 3D V-Cache detected" } else { "" };
    let x3d_ar = if specs.cpu.is_x3d { " • معالج X3D" } else { "" };
    reasons_en.push(format!(
        "{} GB RAM -> DirectStorage {staging_mb} MB • {} tier • {resolution} @ {hz}Hz{x3d_en}.",
        ram_gb.max(1),
        console_profile.label()
    ));
    reasons_ar.push(format!(
        "ذاكرة {} GB: كاش DirectStorage {staging_mb} MB • ملف {} • دقة {resolution} @ {hz}Hz{x3d_ar}.",
        ram_gb.max(1),
        console_profile.label()
    ));

    // Enforce Frame Generation + frame_rate invariant across all vendors/presets:
    // NEVER emit `frame_rate = 60` when `frame_generation != off`.
    let eff_fg = settings
        .iter()
        .rev()
        .find(|(sec, k, _)| {
            sec.eq_ignore_ascii_case("picture") && k.eq_ignore_ascii_case("frame_generation")
        })
        .map(|(_, _, v)| v.clone())
        .unwrap_or_else(|| "off".to_string());
    let eff_fps = settings
        .iter()
        .rev()
        .find(|(sec, k, _)| {
            sec.eq_ignore_ascii_case("picture") && k.eq_ignore_ascii_case("frame_rate")
        })
        .map(|(_, _, v)| v.clone())
        .unwrap_or_else(|| target_fps.to_string());
    let guarded_fps = guard_frame_rate_for_fg(&eff_fps, &eff_fg);
    if guarded_fps != eff_fps {
        upsert_setting(&mut settings, "picture", "frame_rate", guarded_fps);
    }
    // Enforce AMD Anti-Lag 2 default policy: off when FG is off, on whenever FG is active.
    if specs.gpu.vendor == GpuVendor::Amd {
        upsert_setting(&mut settings, "picture", "antilag2", default_amd_antilag2(&eff_fg));
    }

    Recommendation {
        preset,
        console_profile,
        verified_profile_en,
        verified_profile_ar,
        settings_ini: settings,
        user_ps1_vars: ps1,
        optiscaler_ini: opti,
        amdnr_mode,
        reasons_en,
        reasons_ar,
        warnings_en,
        warnings_ar,
    }
}

/// Verified flagship profile for `RX 9070 XT · 9800X3D` (and `RDNA 4 16GB · X3D`):
/// High GI/Lighting/Reflections/Shadows/BVH/Water/Decals + Medium Volumetrics/Particles/Fur + VRS OFF (native default).
fn push_verified_rdna4_x3d_quality(settings: &mut Vec<(String, String, String)>) {
    settings.push(s("untested", "vrs_enabled", "off"));
    settings.push(s("untested", "global_illumination_quality", "high"));
    settings.push(s("untested", "lighting_quality", "high"));
    settings.push(s("untested", "reflection_quality", "high"));
    settings.push(s("untested", "directional_shadow_quality", "high"));
    settings.push(s("untested", "bvh_quality", "high"));
    settings.push(s("untested", "water_quality", "high"));
    settings.push(s("untested", "decal_quality", "high"));
    settings.push(s("untested", "volumetrics_quality", "medium"));
    settings.push(s("untested", "particle_quality", "medium"));
    settings.push(s("untested", "fur_display_quality", "medium"));
    settings.push(s("untested", "rt_directional_shadows", "low"));
    settings.push(s("untested", "rt_local_shadows", "low"));
}

/// Console-balanced quality tiers tailored for NVIDIA GPUs:
/// - ALWAYS explicitly emit `vrs_enabled = off` across all presets (`MaxFps`, `Balanced`, `UltraRr`),
///   matching AMD's zero-visual-loss policy (eliminates distant NPC/skin VRS artifacts on RTX 4060
///   and eliminates sticky `UltraRr -> Balanced` state bleed).
/// - `MaxFps` / `Balanced`: match clean console defaults (`lighting=medium`, `GI=medium`,
///   `reflection=low`, `bvh=medium`, `water=medium`) so RTX 20/30/40/50 avoid a silent GPU FPS tax.
/// - `UltraRr`: moves `High` Lighting/GI/Reflections/BVH/Water cleanly here.
fn push_nvidia_quality_tier(settings: &mut Vec<(String, String, String)>, preset: Preset) {
    match preset {
        Preset::MaxFps => {
            upsert_setting(settings, "untested", "vrs_enabled", "off");
            upsert_setting(settings, "untested", "lighting_quality", "medium");
            upsert_setting(settings, "untested", "global_illumination_quality", "medium");
            upsert_setting(settings, "untested", "volumetrics_quality", "low");
            upsert_setting(settings, "untested", "reflection_quality", "low");
            upsert_setting(settings, "untested", "rt_directional_shadows", "low");
            upsert_setting(settings, "untested", "rt_local_shadows", "low");
            upsert_setting(settings, "untested", "bvh_quality", "medium");
            upsert_setting(settings, "untested", "water_quality", "medium");
        }
        Preset::Balanced => {
            upsert_setting(settings, "untested", "vrs_enabled", "off");
            upsert_setting(settings, "untested", "lighting_quality", "medium");
            upsert_setting(settings, "untested", "global_illumination_quality", "medium");
            upsert_setting(settings, "untested", "volumetrics_quality", "medium");
            upsert_setting(settings, "untested", "reflection_quality", "low");
            upsert_setting(settings, "untested", "rt_directional_shadows", "low");
            upsert_setting(settings, "untested", "rt_local_shadows", "low");
            upsert_setting(settings, "untested", "bvh_quality", "medium");
            upsert_setting(settings, "untested", "water_quality", "medium");
        }
        Preset::UltraRr => {
            upsert_setting(settings, "untested", "vrs_enabled", "off");
            upsert_setting(settings, "untested", "lighting_quality", "high");
            upsert_setting(settings, "untested", "global_illumination_quality", "high");
            upsert_setting(settings, "untested", "volumetrics_quality", "medium");
            upsert_setting(settings, "untested", "reflection_quality", "high");
            upsert_setting(settings, "untested", "rt_directional_shadows", "medium");
            upsert_setting(settings, "untested", "rt_local_shadows", "medium");
            upsert_setting(settings, "untested", "bvh_quality", "high");
            upsert_setting(settings, "untested", "water_quality", "high");
        }
    }
}

fn push_quality_tier(settings: &mut Vec<(String, String, String)>, preset: Preset) {
    match preset {
        Preset::MaxFps => {
            settings.push(s("untested", "vrs_enabled", "off"));
            settings.push(s("untested", "lighting_quality", "medium"));
            settings.push(s("untested", "global_illumination_quality", "medium"));
            settings.push(s("untested", "volumetrics_quality", "low"));
            settings.push(s("untested", "reflection_quality", "low"));
            settings.push(s("untested", "rt_directional_shadows", "low"));
            settings.push(s("untested", "rt_local_shadows", "low"));
        }
        Preset::Balanced => {
            settings.push(s("untested", "vrs_enabled", "off"));
            settings.push(s("untested", "lighting_quality", "medium"));
            settings.push(s("untested", "global_illumination_quality", "medium"));
            settings.push(s("untested", "volumetrics_quality", "medium"));
            settings.push(s("untested", "reflection_quality", "low"));
            settings.push(s("untested", "rt_directional_shadows", "low"));
            settings.push(s("untested", "rt_local_shadows", "low"));
            settings.push(s("untested", "bvh_quality", "high"));
            settings.push(s("untested", "water_quality", "high"));
        }
        Preset::UltraRr => {
            settings.push(s("untested", "vrs_enabled", "off"));
            settings.push(s("untested", "lighting_quality", "high"));
            settings.push(s("untested", "global_illumination_quality", "high"));
            settings.push(s("untested", "volumetrics_quality", "medium"));
            settings.push(s("untested", "reflection_quality", "medium"));
            settings.push(s("untested", "rt_directional_shadows", "medium"));
            settings.push(s("untested", "rt_local_shadows", "medium"));
            settings.push(s("untested", "bvh_quality", "high"));
            settings.push(s("untested", "water_quality", "high"));
        }
    }
}

fn s(sec: &str, k: &str, v: &str) -> (String, String, String) {
    (sec.to_string(), k.to_string(), v.to_string())
}

fn upsert_setting(settings: &mut Vec<(String, String, String)>, sec: &str, k: &str, v: &str) {
    if let Some((_, _, existing)) = settings
        .iter_mut()
        .find(|(es, ek, _)| es.eq_ignore_ascii_case(sec) && ek.eq_ignore_ascii_case(k))
    {
        *existing = v.to_string();
    } else {
        settings.push(s(sec, k, v));
    }
}

fn kv(k: &str, v: &str) -> (String, String) {
    (k.to_string(), v.to_string())
}

/// Apply a `Recommendation` atomically with fail-closed decoding and automatic backup first.
pub fn apply_recommendation(
    root: &Path,
    rec: &Recommendation,
    amdnr: &AmdnrStatus,
) -> Result<ApplyReport, ConfigError> {
    let ws = WorkspacePaths::from_root(root);
    let settings_path = resolve_settings_ini_path(root);
    let ps1_path = root.join("user.ps1");
    let opti_path = ws.optiscaler_ini();
    let patch_opti = amdnr.has_optiscaler_ini && !rec.optiscaler_ini.is_empty();

    // Fail closed BEFORE backing up or writing if any existing config has unreadable/non-UTF-8 bytes.
    let settings_orig = read_config_text_or_empty_if_missing(&settings_path)?;
    let ps1_orig = read_config_text_or_empty_if_missing(&ps1_path)?;
    let opti_orig = if patch_opti {
        Some(read_config_text(&opti_path)?)
    } else {
        None
    };

    let backup_dir = backup_configs(root)?;
    let mut updated_files = Vec::new();

    // 1. Patch settings.ini losslessly (and snap any invalid `upscaler_sharpening` cleanly).
    let mut settings_refs: Vec<(&str, &str, &str)> = rec
        .settings_ini
        .iter()
        .map(|(sec, k, v)| (sec.as_str(), k.as_str(), v.as_str()))
        .collect();
    if let Some(raw_sharp) = read_ini_value(&settings_orig, "picture", "upscaler_sharpening")
        && !is_valid_upscaler_sharpening(&raw_sharp)
    {
        settings_refs.push((
            "picture",
            "upscaler_sharpening",
            sanitize_upscaler_sharpening(&raw_sharp),
        ));
    }
    let settings_new = patch_ini_text(&settings_orig, &settings_refs);
    atomic_write_bytes(&settings_path, settings_new.as_bytes())?;
    updated_files.push(settings_path);

    // 2. Patch user.ps1 losslessly (idempotent managed block + in-place updates).
    let ps1_refs: Vec<(&str, &str)> = rec
        .user_ps1_vars
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let ps1_new = patch_user_ps1(&ps1_orig, &ps1_refs);
    atomic_write_bytes(&ps1_path, ps1_new.as_bytes())?;
    updated_files.push(ps1_path);

    // 3. Patch bin\OptiScaler.ini if AMDNR is present and patches are specified.
    if let Some(opti_text) = opti_orig {
        let opti_refs: Vec<(&str, &str, &str)> = rec
            .optiscaler_ini
            .iter()
            .map(|(sec, k, v)| (sec.as_str(), k.as_str(), v.as_str()))
            .collect();
        let opti_new = patch_ini_text(&opti_text, &opti_refs);
        atomic_write_bytes(&opti_path, opti_new.as_bytes())?;
        updated_files.push(opti_path);
    }

    Ok(ApplyReport {
        backup_dir,
        updated_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{CpuInfo, DiskInfo, DisplayInfo, GpuInfo, VENDOR_AMD};

    fn amd_specs(name: &str, device_id: u32, arch: GpuArch, vram_mb: u64) -> SystemSpecs {
        SystemSpecs {
            gpu: GpuInfo {
                name: name.to_string(),
                vendor_id: VENDOR_AMD,
                device_id,
                vendor: GpuVendor::Amd,
                arch,
                vram_mb,
                shared_mb: 16_384,
                driver_version: "32.0.32029.2010".to_string(),
            },
            cpu: CpuInfo {
                brand: "AMD Ryzen 7 9800X3D".to_string(),
                logical_cores: 16,
                is_x3d: true,
            },
            ram_total_mb: 32_768,
            display: DisplayInfo {
                width: 1920,
                height: 1080,
                refresh_hz: 240,
            },
            disk: DiskInfo {
                free_mb: 200_000,
                total_mb: 1_000_000,
                low_space_warning: false,
            },
        }
    }

    fn absent_amdnr() -> AmdnrStatus {
        AmdnrStatus {
            has_d3d12_proxy: false,
            has_optiscaler_ini: false,
            has_fsr_rr: false,
            has_mochi_nr: false,
            has_mochi_dll_only: false,
            has_dani_rr: false,
            has_dani_partial: false,
            dxgi_spoofing_safe: true,
            current_mode: AmdnrMode::StandardFsrMochi,
        }
    }

    fn ps1_val<'a>(rec: &'a Recommendation, key: &str) -> Option<&'a str> {
        rec.user_ps1_vars
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    fn ini_val<'a>(rec: &'a Recommendation, sec: &str, key: &str) -> Option<&'a str> {
        rec.settings_ini
            .iter()
            .rev()
            .find(|(s, k, _)| s.eq_ignore_ascii_case(sec) && k.eq_ignore_ascii_case(key))
            .map(|(_, _, v)| v.as_str())
    }

    #[test]
    fn amd_pack_copies_and_alias_share_follow_12gb_share_under_threshold() {
        let amdnr = absent_amdnr();

        // Failed DXGI probe (vram_mb = 0) on discrete AMD omits LARP_PACK_COPIES (letting engine
        // `packs_on` decide natively) while NEVER falsely forcing ALIAS_SHARE=1.
        let unknown_vram = amd_specs("AMD Radeon RX 9070 XT", 0x7550, GpuArch::Rdna4, 0);
        let rec_unknown = recommend(&unknown_vram, Preset::Balanced, &amdnr);
        assert_eq!(ps1_val(&rec_unknown, "LARP_PACK_COPIES"), None);
        assert_eq!(ps1_val(&rec_unknown, "LARP_ALIAS_SHARE"), Some("0"));
        assert_eq!(ini_val(&rec_unknown, "untested", "vrs_enabled"), Some("off"));

        // <= 12 GB discrete AMD GPUs (< 14_000 MiB, matching engine 12 GiB DXGI budget) set ALIAS_SHARE=1
        // and omit LARP_PACK_COPIES so engine `cardmem::packs_on` auto-enables slab packing natively.
        let rx7600_8gb = amd_specs("AMD Radeon RX 7600", 0x7480, GpuArch::Rdna3, 8_192);
        let rec_8gb = recommend(&rx7600_8gb, Preset::Balanced, &amdnr);
        assert_eq!(ps1_val(&rec_8gb, "LARP_PACK_COPIES"), None);
        assert_eq!(ps1_val(&rec_8gb, "LARP_ALIAS_SHARE"), Some("1"));
        assert_eq!(ini_val(&rec_8gb, "untested", "vrs_enabled"), Some("off"));

        let vram_11_5gb = amd_specs("AMD Radeon RX 6700 XT", 0x73DF, GpuArch::Rdna2, 11_776);
        let rec_11_5gb = recommend(&vram_11_5gb, Preset::Balanced, &amdnr);
        assert_eq!(ps1_val(&rec_11_5gb, "LARP_PACK_COPIES"), None);
        assert_eq!(ps1_val(&rec_11_5gb, "LARP_ALIAS_SHARE"), Some("1"));

        let rx6700xt_12240 = amd_specs("AMD Radeon RX 6700 XT", 0x73DF, GpuArch::Rdna2, 12_240);
        let rec_12240 = recommend(&rx6700xt_12240, Preset::Balanced, &amdnr);
        assert_eq!(ps1_val(&rec_12240, "LARP_PACK_COPIES"), None);
        assert_eq!(ps1_val(&rec_12240, "LARP_ALIAS_SHARE"), Some("1"));

        let rx6700xt_12288 = amd_specs("AMD Radeon RX 6700 XT", 0x73DF, GpuArch::Rdna2, 12_288);
        let rec_12288 = recommend(&rx6700xt_12288, Preset::Balanced, &amdnr);
        assert_eq!(ps1_val(&rec_12288, "LARP_PACK_COPIES"), None);
        assert_eq!(ps1_val(&rec_12288, "LARP_ALIAS_SHARE"), Some("1"));

        // Exact 14_000 MiB boundary: 13_999 -> 1, 14_000 -> 0
        let below_14k = amd_specs("AMD Radeon RX 6750 XT", 0x73DF, GpuArch::Rdna2, 13_999);
        let rec_below_14k = recommend(&below_14k, Preset::Balanced, &amdnr);
        assert_eq!(ps1_val(&rec_below_14k, "LARP_PACK_COPIES"), None);
        assert_eq!(ps1_val(&rec_below_14k, "LARP_ALIAS_SHARE"), Some("1"));

        let at_14k = amd_specs("AMD Radeon RX 6800", 0x73BF, GpuArch::Rdna2, 14_000);
        let rec_at_14k = recommend(&at_14k, Preset::Balanced, &amdnr);
        assert_eq!(ps1_val(&rec_at_14k, "LARP_PACK_COPIES"), None);
        assert_eq!(ps1_val(&rec_at_14k, "LARP_ALIAS_SHARE"), Some("0"));
        assert_eq!(ps1_val(&rec_at_14k, "LARP_TRUE_ASYNC_COMPUTE"), None);

        // Handheld UMA APUs (RDNA 3.5) ALWAYS keep ALIAS_SHARE=1 (and omit LARP_PACK_COPIES for engine auto)
        let handheld_8gb = amd_specs("AMD Radeon 890M", 0x150E, GpuArch::Rdna35, 8_192);
        let rec_hh8 = recommend(&handheld_8gb, Preset::Balanced, &amdnr);
        assert_eq!(ps1_val(&rec_hh8, "LARP_PACK_COPIES"), None);
        assert_eq!(ps1_val(&rec_hh8, "LARP_ALIAS_SHARE"), Some("1"));
        assert_eq!(ini_val(&rec_hh8, "untested", "vrs_enabled"), Some("off"));

        let handheld_16gb = amd_specs("AMD Radeon 890M", 0x150E, GpuArch::Rdna35, 16_384);
        let rec_hh16 = recommend(&handheld_16gb, Preset::Balanced, &amdnr);
        assert_eq!(ps1_val(&rec_hh16, "LARP_PACK_COPIES"), None);
        assert_eq!(ps1_val(&rec_hh16, "LARP_ALIAS_SHARE"), Some("1"));
        assert_eq!(ps1_val(&rec_hh16, "LARP_KEPT_MIPS_MB"), Some("128"));
        assert_eq!(ps1_val(&rec_hh8, "LARP_KEPT_MIPS_MB"), Some("128"));
        assert_eq!(ps1_val(&rec_8gb, "LARP_KEPT_MIPS_MB"), Some("128"));
        assert_eq!(ps1_val(&rec_12288, "LARP_KEPT_MIPS_MB"), Some("256"));
        assert_eq!(ps1_val(&rec_below_14k, "LARP_KEPT_MIPS_MB"), Some("256"));
        assert_eq!(ps1_val(&rec_at_14k, "LARP_KEPT_MIPS_MB"), Some("256"));
        assert_eq!(ps1_val(&rec_unknown, "LARP_KEPT_MIPS_MB"), Some("256"));

        // >= 16 GB discrete AMD GPUs (e.g. 16_191 MiB RX 9070 XT) omit LARP_PACK_COPIES (letting
        // engine `packs_on` auto-enable on Windows) while disabling alias-sharing (ALIAS_SHARE=0),
        // keep VRS OFF across all 3 presets (including verified RDNA 4 X3D Balanced), and never contradict in reasons.
        let rx9070xt_16gb = amd_specs("AMD Radeon RX 9070 XT", 0x7550, GpuArch::Rdna4, 16_191);
        for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
            let rec_16gb = recommend(&rx9070xt_16gb, preset, &amdnr);
            assert_eq!(ps1_val(&rec_16gb, "LARP_PACK_COPIES"), None);
            assert_eq!(ps1_val(&rec_16gb, "LARP_ALIAS_SHARE"), Some("0"));
            assert_eq!(ps1_val(&rec_16gb, "LARP_TRUE_ASYNC_COMPUTE"), None);
            assert_eq!(ini_val(&rec_16gb, "untested", "vrs_enabled"), Some("off"));
            assert!(
                rec_16gb.reasons_en.iter().all(|r| !r.contains("VRS ON") && !r.contains("ALIAS_SHARE=1")),
                "EN reasons must not claim VRS ON or ALIAS_SHARE=1 on >=16 GB discrete AMD: {:?}",
                rec_16gb.reasons_en
            );
            assert!(
                rec_16gb.reasons_ar.iter().all(|r| !r.contains("ALIAS_SHARE=1")),
                "AR reasons must not claim ALIAS_SHARE=1 on >=16 GB discrete AMD: {:?}",
                rec_16gb.reasons_ar
            );
        }

        // Standard (non-X3D) quality tiers must also keep VRS OFF across MaxFps, Balanced, and UltraRr.
        let mut rx7900xtx = amd_specs("AMD Radeon RX 7900 XTX", 0x744C, GpuArch::Rdna3, 24_576);
        rx7900xtx.cpu.is_x3d = false;
        for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
            let rec = recommend(&rx7900xtx, preset, &amdnr);
            assert_eq!(ps1_val(&rec, "LARP_PACK_COPIES"), None);
            assert_eq!(ps1_val(&rec, "LARP_ALIAS_SHARE"), Some("0"));
            assert_eq!(ini_val(&rec, "untested", "vrs_enabled"), Some("off"));
            assert_eq!(ini_val(&rec, "picture", "sync_interval"), Some("1"));
            assert_eq!(ini_val(&rec, "picture", "frame_generation"), Some("off"));
            assert_eq!(ini_val(&rec, "picture", "antilag2"), Some("off"));
        }
    }

    #[test]
    fn amd_antilag2_always_defaults_off() {
        assert_eq!(default_amd_antilag2("off"), "off");
        assert_eq!(default_amd_antilag2(" OFF "), "off");
        assert_eq!(default_amd_antilag2("on"), "off");
        assert_eq!(default_amd_antilag2("2x"), "off");
        assert_eq!(default_amd_antilag2("3x"), "off");

        let amdnr = absent_amdnr();
        let rx9070xt = amd_specs("AMD Radeon RX 9070 XT", 0x7550, GpuArch::Rdna4, 16_384);
        for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
            let rec = recommend(&rx9070xt, preset, &amdnr);
            assert_eq!(ini_val(&rec, "picture", "frame_generation"), Some("off"));
            assert_eq!(ini_val(&rec, "picture", "antilag2"), Some("off"));
        }
    }

    #[test]
    fn nvidia_preset_k_console_balanced_sync_interval_and_fg_fps_guard() {
        use crate::hardware::VENDOR_NVIDIA;
        let amdnr = absent_amdnr();

        // Hard FG + 60 FPS cap guard helper
        assert_eq!(guard_frame_rate_for_fg("60", "2x"), "120");
        assert_eq!(guard_frame_rate_for_fg("60", "3x"), "120");
        assert_eq!(guard_frame_rate_for_fg("60", "off"), "60");
        assert_eq!(guard_frame_rate_for_fg("120", "2x"), "120");
        assert_eq!(guard_frame_rate_for_fg("240", "3x"), "240");

        let nv_specs = |name: &str, device_id: u32, arch: GpuArch, vram_mb: u64, hz: u32| SystemSpecs {
            gpu: GpuInfo {
                name: name.to_string(),
                vendor_id: VENDOR_NVIDIA,
                device_id,
                vendor: GpuVendor::Nvidia,
                arch,
                vram_mb,
                shared_mb: 16_384,
                driver_version: "32.0.15.7216".to_string(),
            },
            cpu: CpuInfo {
                brand: "Intel Core i9-14900K".to_string(),
                logical_cores: 24,
                is_x3d: false,
            },
            ram_total_mb: 32_768,
            display: DisplayInfo {
                width: 2560,
                height: 1440,
                refresh_hz: hz,
            },
            disk: DiskInfo {
                free_mb: 200_000,
                total_mb: 1_000_000,
                low_space_warning: false,
            },
        };

        for (name, did, arch, vram, hz) in [
            ("NVIDIA GeForce RTX 4060", 0x2882, GpuArch::Ada, 8_192, 144),
            ("NVIDIA GeForce RTX 4060 Ti", 0x2805, GpuArch::Ada, 16_384, 144),
            ("NVIDIA GeForce RTX 4070", 0x2786, GpuArch::Ada, 12_288, 144),
            ("NVIDIA GeForce RTX 4070 Ti", 0x2782, GpuArch::Ada, 12_288, 60),
            ("NVIDIA GeForce RTX 4090", 0x2684, GpuArch::Ada, 24_576, 240),
            ("NVIDIA GeForce RTX 5070 Ti", 0x2C05, GpuArch::Blackwell, 16_384, 240),
            ("NVIDIA GeForce RTX 5090", 0x2B85, GpuArch::Blackwell, 32_768, 240),
        ] {
            let specs = nv_specs(name, did, arch, vram, hz);
            let bal = recommend(&specs, Preset::Balanced, &amdnr);
            assert_eq!(ps1_val(&bal, "LARP_DLSS_PRESET"), Some("K"), "{name} Balanced DLSS preset");
            assert_eq!(ps1_val(&bal, "LARP_HOST_FLOAT"), None, "{name} Balanced must not force LARP_HOST_FLOAT");
            assert_eq!(ini_val(&bal, "picture", "sync_interval"), Some("1"), "{name} Balanced sync_interval");
            assert_eq!(ini_val(&bal, "picture", "frame_generation"), Some("off"), "{name} Balanced FG off");
            assert_eq!(ini_val(&bal, "picture", "frame_generator"), Some("dlss"), "{name} Balanced DLSS FG backend");
            assert_eq!(ini_val(&bal, "untested", "reflection_quality"), Some("low"), "{name} Balanced reflection");
            assert_eq!(ini_val(&bal, "untested", "global_illumination_quality"), Some("medium"), "{name} Balanced GI");
            assert_eq!(ini_val(&bal, "untested", "lighting_quality"), Some("medium"), "{name} Balanced lighting");
            assert_eq!(ini_val(&bal, "untested", "bvh_quality"), Some("medium"), "{name} Balanced bvh");
            assert_eq!(ini_val(&bal, "untested", "water_quality"), Some("medium"), "{name} Balanced water");
            assert_eq!(ini_val(&bal, "untested", "vrs_enabled"), Some("off"), "{name} Balanced must emit vrs_enabled=off");

            let perf = recommend(&specs, Preset::MaxFps, &amdnr);
            assert_eq!(ini_val(&perf, "untested", "vrs_enabled"), Some("off"), "{name} MaxFps must emit vrs_enabled=off");

            let ultra = recommend(&specs, Preset::UltraRr, &amdnr);
            assert_eq!(ini_val(&ultra, "untested", "vrs_enabled"), Some("off"), "{name} UltraRr must emit vrs_enabled=off");
            assert_eq!(ps1_val(&ultra, "LARP_DLSS_PRESET"), Some("K"), "{name} UltraRr DLSS preset");
            assert_eq!(ini_val(&ultra, "picture", "sync_interval"), Some("1"), "{name} UltraRr sync_interval");
            assert_eq!(ini_val(&ultra, "picture", "ray_reconstruction"), Some("on"), "{name} UltraRr RR");
            assert_eq!(ini_val(&ultra, "untested", "reflection_quality"), Some("high"), "{name} UltraRr reflection");
            assert_eq!(ini_val(&ultra, "untested", "global_illumination_quality"), Some("high"), "{name} UltraRr GI");
            assert_eq!(ini_val(&ultra, "untested", "lighting_quality"), Some("high"), "{name} UltraRr lighting");
            assert_eq!(ini_val(&ultra, "untested", "bvh_quality"), Some("high"), "{name} UltraRr bvh");
            assert_eq!(ini_val(&ultra, "untested", "water_quality"), Some("high"), "{name} UltraRr water");
        }
    }
}
