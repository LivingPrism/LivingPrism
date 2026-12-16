//! Standard AAA PC-game graphics settings model backed strictly by verified `settings.ini`,
//! `user.ps1`, and `bin\OptiScaler.ini` keys and enum values.
//!
//! Optimal vendor/VRAM stability variables are applied silently in `user.ps1`, and
//! `[Spoofing] Dxgi = false` is ALWAYS enforced whenever AMDNR is installed.

use std::path::Path;

use crate::amdnr::{AmdnrMode, AmdnrStatus, patch_plan_for_mode};
use crate::config::{
    ConfigError, WorkspacePaths, atomic_write_bytes, backup_configs, is_valid_upscaler_sharpening,
    patch_ini_text, patch_user_ps1, read_config_text, read_config_text_or_empty_if_missing,
    read_ini_value, read_ps1_env_value, resolve_settings_ini_path, sanitize_upscaler_sharpening,
    sync_interval_needs_normalization,
};
use crate::hardware::{GpuArch, GpuVendor, SystemSpecs};
use crate::recommender::{ApplyReport, Preset, guard_frame_rate_for_fg, recommend};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    Borderless,
    Fullscreen,
    Windowed,
}

impl WindowMode {
    pub const ALL: [Self; 3] = [Self::Borderless, Self::Fullscreen, Self::Windowed];

    pub fn from_env(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fullscreen" => Self::Fullscreen,
            "windowed" => Self::Windowed,
            _ => Self::Borderless,
        }
    }

    pub fn as_env(self) -> &'static str {
        match self {
            Self::Borderless => "borderless",
            Self::Fullscreen => "fullscreen",
            Self::Windowed => "windowed",
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match (self, is_ar) {
            (Self::Borderless, false) => "Borderless",
            (Self::Fullscreen, false) => "Fullscreen",
            (Self::Windowed, false) => "Windowed",
            (Self::Borderless, true) => "بلا حدود",
            (Self::Fullscreen, true) => "ملء الشاشة",
            (Self::Windowed, true) => "نافذة",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionChoice {
    Default,
    R720p,
    R936p,
    R1080p,
    R1440p,
    R3440x1440,
    R3840x1200,
    R4K,
    R5120x1440,
}

impl ResolutionChoice {
    pub const ALL: [Self; 9] = [
        Self::Default,
        Self::R720p,
        Self::R936p,
        Self::R1080p,
        Self::R1440p,
        Self::R3440x1440,
        Self::R3840x1200,
        Self::R4K,
        Self::R5120x1440,
    ];

    pub fn from_ini(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1280x720" => Self::R720p,
            "1664x936" => Self::R936p,
            "1920x1080" => Self::R1080p,
            "2560x1440" => Self::R1440p,
            "3440x1440" => Self::R3440x1440,
            "3840x1200" => Self::R3840x1200,
            "3840x2160" => Self::R4K,
            "5120x1440" => Self::R5120x1440,
            _ => Self::Default,
        }
    }

    pub fn as_ini(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::R720p => "1280x720",
            Self::R936p => "1664x936",
            Self::R1080p => "1920x1080",
            Self::R1440p => "2560x1440",
            Self::R3440x1440 => "3440x1440",
            Self::R3840x1200 => "3840x1200",
            Self::R4K => "3840x2160",
            Self::R5120x1440 => "5120x1440",
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match self {
            Self::Default => if is_ar { "تلقائي" } else { "Default" },
            Self::R720p => "1280×720",
            Self::R936p => "1664×936",
            Self::R1080p => "1920×1080",
            Self::R1440p => "2560×1440",
            Self::R3440x1440 => "3440×1440",
            Self::R3840x1200 => "3840×1200",
            Self::R4K => "3840×2160",
            Self::R5120x1440 => "5120×1440",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameRateChoice {
    Default,
    Fps30,
    Fps40,
    Fps60,
    Fps120,
    Fps240,
}

impl FrameRateChoice {
    pub const ALL: [Self; 6] = [
        Self::Default,
        Self::Fps30,
        Self::Fps40,
        Self::Fps60,
        Self::Fps120,
        Self::Fps240,
    ];

    pub fn from_ini(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "30" => Self::Fps30,
            "40" => Self::Fps40,
            "60" => Self::Fps60,
            "120" => Self::Fps120,
            "240" => Self::Fps240,
            _ => Self::Default,
        }
    }

    pub fn as_ini(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Fps30 => "30",
            Self::Fps40 => "40",
            Self::Fps60 => "60",
            Self::Fps120 => "120",
            Self::Fps240 => "240",
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match self {
            Self::Default => if is_ar { "افتراضي" } else { "Default" },
            Self::Fps30 => "30 FPS",
            Self::Fps40 => "40 FPS",
            Self::Fps60 => "60 FPS",
            Self::Fps120 => "120 FPS",
            Self::Fps240 => "240 FPS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpscalerChoice {
    Off,
    Fsr,
    Dlss,
    DittoSr,
}

impl UpscalerChoice {
    pub fn from_ini(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fsr" => Self::Fsr,
            "dlss" => Self::Dlss,
            "dittosr" => Self::DittoSr,
            _ => Self::Off,
        }
    }

    pub fn as_ini(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Fsr => "fsr",
            Self::Dlss => "dlss",
            Self::DittoSr => "dittosr",
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match self {
            Self::Off => if is_ar { "أصلي" } else { "Native" },
            Self::Fsr => "AMD FSR",
            Self::Dlss => "DLSS",
            Self::DittoSr => "DittoSR",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpscalerQuality {
    Native,
    UltraQuality,
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
}

impl UpscalerQuality {
    pub const ALL: [Self; 6] = [
        Self::Native,
        Self::UltraQuality,
        Self::Quality,
        Self::Balanced,
        Self::Performance,
        Self::UltraPerformance,
    ];

    pub fn from_ini(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "native" => Self::Native,
            "ultra quality" => Self::UltraQuality,
            "balanced" => Self::Balanced,
            "performance" => Self::Performance,
            "ultra performance" => Self::UltraPerformance,
            _ => Self::Quality,
        }
    }

    pub fn as_ini(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::UltraQuality => "ultra quality",
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::UltraPerformance => "ultra performance",
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match (self, is_ar) {
            (Self::Native, false) => "Native AA",
            (Self::UltraQuality, false) => "Ultra Quality",
            (Self::Quality, false) => "Quality",
            (Self::Balanced, false) => "Balanced",
            (Self::Performance, false) => "Performance",
            (Self::UltraPerformance, false) => "Ultra Perf.",
            (Self::Native, true) => "أصلي AA",
            (Self::UltraQuality, true) => "جودة فائقة",
            (Self::Quality, true) => "جودة",
            (Self::Balanced, true) => "متوازن",
            (Self::Performance, true) => "أداء",
            (Self::UltraPerformance, true) => "أقصى أداء",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameGenChoice {
    Off,
    X2,
    X3,
    X4,
}

impl FrameGenChoice {
    pub const ALL: [Self; 4] = [Self::Off, Self::X2, Self::X3, Self::X4];

    pub fn from_ini(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "2x" | "on" | "true" | "1" => Self::X2,
            "3x" => Self::X3,
            "4x" | "5x" | "6x" => Self::X4,
            _ => Self::Off,
        }
    }

    pub fn as_ini(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::X2 => "2x",
            Self::X3 => "3x",
            Self::X4 => "4x",
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match self {
            Self::Off => if is_ar { "إيقاف" } else { "Off" },
            Self::X2 => "2x",
            Self::X3 => "3x",
            Self::X4 => "4x",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LowLatencyChoice {
    Off,
    AntiLag2,
    ReflexOn,
    ReflexBoost,
}

impl LowLatencyChoice {
    pub fn label(self, is_ar: bool) -> &'static str {
        match (self, is_ar) {
            (Self::Off, false) => "Off",
            (Self::AntiLag2, false) => "Anti-Lag 2",
            (Self::ReflexOn, false) => "Reflex On",
            (Self::ReflexBoost, false) => "Reflex Boost",
            (Self::Off, true) => "إيقاف",
            (Self::AntiLag2, true) => "Anti-Lag 2",
            (Self::ReflexOn, true) => "Reflex",
            (Self::ReflexBoost, true) => "Reflex Boost",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RayReconChoice {
    Off,
    FsrRr121,
    DaniRr09,
    DlssRr,
}

impl RayReconChoice {
    pub fn label(self, specs: &SystemSpecs, amdnr: &AmdnrStatus, is_ar: bool) -> &'static str {
        match (self, specs.gpu.vendor, is_ar) {
            (Self::Off, GpuVendor::Amd, false) if amdnr.is_installed() => "FSR + Mochi",
            (Self::Off, GpuVendor::Amd, true) if amdnr.is_installed() => "FSR + Mochi",
            (Self::Off, GpuVendor::Amd, false) => "AMDNR Needed",
            (Self::Off, GpuVendor::Amd, true) => "يلزم AMDNR",
            (Self::Off, GpuVendor::Nvidia, false) => "Off",
            (Self::Off, GpuVendor::Nvidia, true) => "إيقاف",
            (Self::Off, _, false) => "Unavailable",
            (Self::Off, _, true) => "غير متاح",
            (Self::FsrRr121, _, _) => "FSR-RR 1.2.1",
            (Self::DaniRr09, _, _) => "Dani-RR 0.9",
            (Self::DlssRr, _, false) => "DLSS-RR On",
            (Self::DlssRr, _, true) => "DLSS-RR مفعّل",
        }
    }

    pub fn to_amdnr_mode(self) -> AmdnrMode {
        match self {
            Self::FsrRr121 => AmdnrMode::FsrRayRegen,
            Self::DaniRr09 => AmdnrMode::DaniRr,
            Self::Off | Self::DlssRr => AmdnrMode::StandardFsrMochi,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureQuality {
    Low,
    Medium,
    High,
}

impl TextureQuality {
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    pub fn from_ini(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "2 levels down" => Self::Low,
            "1 level down" => Self::Medium,
            _ => Self::High,
        }
    }

    pub fn as_ini(self) -> &'static str {
        match self {
            Self::Low => "2 levels down",
            Self::Medium => "1 level down",
            Self::High => "full",
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match (self, is_ar) {
            (Self::Low, false) => "Low",
            (Self::Medium, false) => "Medium",
            (Self::High, false) => "High",
            (Self::Low, true) => "منخفض",
            (Self::Medium, true) => "متوسط",
            (Self::High, true) => "عالي",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityTier {
    Low,
    Medium,
    High,
    Ultra,
}

impl QualityTier {
    pub const ALL: [Self; 4] = [Self::Low, Self::Medium, Self::High, Self::Ultra];

    pub fn from_ini(raw: &str, default: Self) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            "ultra" => Self::Ultra,
            _ => default,
        }
    }

    pub fn as_ini(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Ultra => "ultra",
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match (self, is_ar) {
            (Self::Low, false) => "Low",
            (Self::Medium, false) => "Medium",
            (Self::High, false) => "High",
            (Self::Ultra, false) => "Ultra",
            (Self::Low, true) => "منخفض",
            (Self::Medium, true) => "متوسط",
            (Self::High, true) => "عالي",
            (Self::Ultra, true) => "فائق",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnisotropyChoice {
    Auto,
    X4,
    X8,
    #[default]
    X16,
}

impl AnisotropyChoice {
    pub const ALL: [Self; 4] = [Self::Auto, Self::X4, Self::X8, Self::X16];

    pub fn from_env(raw: &str) -> Self {
        let low = raw.trim().to_ascii_lowercase();
        let norm = low.strip_suffix('x').unwrap_or(&low);
        match norm {
            "auto" | "0" | "off" => Self::Auto,
            "4" => Self::X4,
            "8" => Self::X8,
            "16" => Self::X16,
            _ => Self::X16,
        }
    }

    /// Returns `Some("auto" | "4" | "8")` when overriding the engine's `16x` default,
    /// or `None` when `X16` so `user.ps1` stays clean at the recommended default.
    pub fn as_env(self) -> Option<&'static str> {
        match self {
            Self::Auto => Some("auto"),
            Self::X4 => Some("4"),
            Self::X8 => Some("8"),
            Self::X16 => None,
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match self {
            Self::Auto => if is_ar { "تلقائي" } else { "Auto" },
            Self::X4 => "4x",
            Self::X8 => "8x",
            Self::X16 => "16x",
        }
    }
}

fn parse_env_switch_on(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsSettingId {
    // Section 1 — Display & Performance (8)
    WindowMode,
    Resolution,
    FrameRateLimit,
    Upscaler,
    UpscalerQuality,
    FrameGeneration,
    LowLatency,
    RayReconstruction,
    // Section 2 — Visual Quality (12)
    TextureQuality,
    GlobalIllumination,
    LightingQuality,
    Reflections,
    Shadows,
    RayTracingDetail,
    Volumetrics,
    WaterQuality,
    Particles,
    HairAndFur,
    SubsurfaceScattering,
    FilmGrain,
    // Section 3 — Visual Enhancements (Above Console) (3)
    AnisotropicFiltering,
    RtSunLeafShadows,
    RtSpecularFullRes,
}

impl GraphicsSettingId {
    pub const DISPLAY_PERF: [Self; 8] = [
        Self::WindowMode,
        Self::Resolution,
        Self::FrameRateLimit,
        Self::Upscaler,
        Self::UpscalerQuality,
        Self::FrameGeneration,
        Self::LowLatency,
        Self::RayReconstruction,
    ];

    pub const ENHANCEMENTS: [Self; 3] = [
        Self::AnisotropicFiltering,
        Self::RtSunLeafShadows,
        Self::RtSpecularFullRes,
    ];

    pub const VISUAL_QUALITY: [Self; 12] = [
        Self::TextureQuality,
        Self::GlobalIllumination,
        Self::LightingQuality,
        Self::Reflections,
        Self::Shadows,
        Self::RayTracingDetail,
        Self::Volumetrics,
        Self::WaterQuality,
        Self::Particles,
        Self::HairAndFur,
        Self::SubsurfaceScattering,
        Self::FilmGrain,
    ];

    pub const ALL: [Self; 23] = [
        Self::WindowMode,
        Self::Resolution,
        Self::FrameRateLimit,
        Self::Upscaler,
        Self::UpscalerQuality,
        Self::FrameGeneration,
        Self::LowLatency,
        Self::RayReconstruction,
        Self::AnisotropicFiltering,
        Self::RtSunLeafShadows,
        Self::RtSpecularFullRes,
        Self::TextureQuality,
        Self::GlobalIllumination,
        Self::LightingQuality,
        Self::Reflections,
        Self::Shadows,
        Self::RayTracingDetail,
        Self::Volumetrics,
        Self::WaterQuality,
        Self::Particles,
        Self::HairAndFur,
        Self::SubsurfaceScattering,
        Self::FilmGrain,
    ];

    pub fn title(self, is_ar: bool) -> &'static str {
        match (self, is_ar) {
            (Self::WindowMode, false) => "Window Mode",
            (Self::Resolution, false) => "Resolution",
            (Self::FrameRateLimit, false) => "Frame Rate Limit",
            (Self::Upscaler, false) => "Upscaler",
            (Self::UpscalerQuality, false) => "Upscaler Quality",
            (Self::FrameGeneration, false) => "Frame Generation",
            (Self::LowLatency, false) => "Low Latency",
            (Self::RayReconstruction, false) => "Ray Reconstruction",
            (Self::TextureQuality, false) => "Texture Quality",
            (Self::GlobalIllumination, false) => "Global Illumination",
            (Self::LightingQuality, false) => "Lighting Quality",
            (Self::Reflections, false) => "Reflections",
            (Self::Shadows, false) => "Shadows",
            (Self::RayTracingDetail, false) => "Ray Tracing Detail",
            (Self::Volumetrics, false) => "Volumetrics",
            (Self::WaterQuality, false) => "Water Quality",
            (Self::Particles, false) => "Particles",
            (Self::HairAndFur, false) => "Hair & Fur",
            (Self::SubsurfaceScattering, false) => "Subsurface Scattering",
            (Self::FilmGrain, false) => "Film Grain",
            (Self::AnisotropicFiltering, false) => "Anisotropic Filtering",
            (Self::RtSunLeafShadows, false) => "RT Sun Leaf Shadows",
            (Self::RtSpecularFullRes, false) => "RT Specular Full-Res",

            (Self::WindowMode, true) => "وضع الشاشة",
            (Self::Resolution, true) => "الدقة",
            (Self::FrameRateLimit, true) => "حد الإطارات",
            (Self::Upscaler, true) => "مُحسّن الدقة",
            (Self::UpscalerQuality, true) => "جودة التحسين",
            (Self::FrameGeneration, true) => "توليد الإطارات",
            (Self::LowLatency, true) => "تقليل التأخير",
            (Self::RayReconstruction, true) => "تنقية تتبع الأشعة",
            (Self::TextureQuality, true) => "جودة الخامات",
            (Self::GlobalIllumination, true) => "الإضاءة الشاملة",
            (Self::LightingQuality, true) => "جودة الإضاءة",
            (Self::Reflections, true) => "الانعكاسات",
            (Self::Shadows, true) => "الظلال",
            (Self::RayTracingDetail, true) => "تفاصيل تتبع الأشعة",
            (Self::Volumetrics, true) => "الضباب والحجميات",
            (Self::WaterQuality, true) => "جودة المياه",
            (Self::Particles, true) => "المؤثرات والجزيئات",
            (Self::HairAndFur, true) => "الشعر والفراء",
            (Self::SubsurfaceScattering, true) => "تشتت السطح",
            (Self::FilmGrain, true) => "تحبّب الفيلم",
            (Self::AnisotropicFiltering, true) => "تصفية الخامات (AF)",
            (Self::RtSunLeafShadows, true) => "ظلال أوراق الشجر RT",
            (Self::RtSpecularFullRes, true) => "انعكاسات RT كاملة",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsSettings {
    pub window_mode: WindowMode,
    pub resolution: ResolutionChoice,
    pub frame_rate: FrameRateChoice,
    pub upscaler: UpscalerChoice,
    pub upscaler_quality: UpscalerQuality,
    pub frame_generation: FrameGenChoice,
    pub low_latency: LowLatencyChoice,
    pub ray_reconstruction: RayReconChoice,

    pub texture_quality: TextureQuality,
    pub global_illumination: QualityTier,
    pub lighting: QualityTier,
    pub reflections: QualityTier,
    pub shadows: QualityTier,
    pub ray_tracing_detail: QualityTier,
    pub volumetrics: QualityTier,
    pub water: QualityTier,
    pub particles: QualityTier,
    pub hair_fur: QualityTier,
    pub subsurface_scattering: QualityTier,
    pub film_grain: bool,

    // Above-console visual enhancements backed by `user.ps1` env vars
    pub anisotropy: AnisotropyChoice,
    pub sun_leaf_alpha: bool,
    pub rt_specular_full: bool,
}

impl GraphicsSettings {
    /// Load actual graphics settings read-only from `settings.ini`, `user.ps1`, and `OptiScaler.ini`.
    pub fn load_read_only(root: &Path, specs: &SystemSpecs, amdnr: &AmdnrStatus) -> Self {
        let settings_path = resolve_settings_ini_path(root);
        let settings_text =
            read_config_text_or_empty_if_missing(&settings_path).unwrap_or_default();
        let ps1_text =
            read_config_text_or_empty_if_missing(&root.join("user.ps1")).unwrap_or_default();

        let window_mode = read_ps1_env_value(&ps1_text, "LARP_DISPLAY_MODE")
            .map(|v| WindowMode::from_env(&v))
            .unwrap_or(WindowMode::Borderless);

        let resolution = read_ini_value(&settings_text, "picture", "resolution")
            .map(|v| ResolutionChoice::from_ini(&v))
            .unwrap_or(ResolutionChoice::Default);

        let frame_rate = read_ini_value(&settings_text, "picture", "frame_rate")
            .map(|v| FrameRateChoice::from_ini(&v))
            .unwrap_or(FrameRateChoice::Fps120);

        let upscaler = read_ini_value(&settings_text, "picture", "upscaler")
            .map(|v| UpscalerChoice::from_ini(&v))
            .unwrap_or(match specs.gpu.vendor {
                GpuVendor::Nvidia => UpscalerChoice::Dlss,
                _ => UpscalerChoice::Fsr,
            });

        let upscaler_quality = read_ini_value(&settings_text, "picture", "upscaler_mode")
            .map(|v| UpscalerQuality::from_ini(&v))
            .unwrap_or(UpscalerQuality::Quality);

        let frame_generation = read_ini_value(&settings_text, "picture", "frame_generation")
            .map(|v| FrameGenChoice::from_ini(&v))
            .unwrap_or(FrameGenChoice::Off);

        let low_latency = match specs.gpu.vendor {
            GpuVendor::Amd => {
                let al = read_ini_value(&settings_text, "picture", "antilag2").unwrap_or_default();
                if al.eq_ignore_ascii_case("on") || al == "1" {
                    LowLatencyChoice::AntiLag2
                } else {
                    LowLatencyChoice::Off
                }
            }
            GpuVendor::Nvidia => {
                let rf = read_ini_value(&settings_text, "picture", "reflex")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                match rf.as_str() {
                    "boost" => LowLatencyChoice::ReflexBoost,
                    "on" | "1" => LowLatencyChoice::ReflexOn,
                    _ => LowLatencyChoice::Off,
                }
            }
            _ => LowLatencyChoice::Off,
        };

        let rr_ini_on = read_ini_value(&settings_text, "picture", "ray_reconstruction")
            .is_some_and(|v| v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true") || v == "1");
        let ray_reconstruction = match specs.gpu.vendor {
            GpuVendor::Amd => {
                if amdnr.is_installed() {
                    match amdnr.current_mode {
                        AmdnrMode::StandardFsrMochi => RayReconChoice::Off,
                        AmdnrMode::FsrRayRegen => RayReconChoice::FsrRr121,
                        AmdnrMode::DaniRr => RayReconChoice::DaniRr09,
                    }
                } else {
                    RayReconChoice::Off
                }
            }
            GpuVendor::Nvidia => {
                if rr_ini_on && specs.gpu.arch.supports_native_dlss_rr() {
                    RayReconChoice::DlssRr
                } else {
                    RayReconChoice::Off
                }
            }
            _ => RayReconChoice::Off,
        };

        let texture_quality = read_ini_value(&settings_text, "picture", "texture_detail")
            .map(|v| TextureQuality::from_ini(&v))
            .unwrap_or(TextureQuality::High);

        let q = |key: &str, def: QualityTier| {
            read_ini_value(&settings_text, "untested", key)
                .map(|v| QualityTier::from_ini(&v, def))
                .unwrap_or(def)
        };

        let film_grain = read_ini_value(&settings_text, "picture", "film_grain")
            .is_some_and(|v| v.eq_ignore_ascii_case("on") || v == "1");

        let anisotropy = read_ps1_env_value(&ps1_text, "LARP_ANISOTROPY")
            .map(|v| AnisotropyChoice::from_env(&v))
            .unwrap_or(AnisotropyChoice::X16);
        let sun_leaf_alpha = read_ps1_env_value(&ps1_text, "LARP_SUN_LEAF_ALPHA")
            .map(|v| parse_env_switch_on(&v))
            .unwrap_or(true);
        let rt_specular_full = read_ps1_env_value(&ps1_text, "LARP_RT_SPECULAR_FULL")
            .is_some_and(|v| parse_env_switch_on(&v));

        Self {
            window_mode,
            resolution,
            frame_rate,
            upscaler,
            upscaler_quality,
            frame_generation,
            low_latency,
            ray_reconstruction,
            texture_quality,
            global_illumination: q("global_illumination_quality", QualityTier::Medium),
            lighting: q("lighting_quality", QualityTier::Medium),
            reflections: q("reflection_quality", QualityTier::Low),
            shadows: q("directional_shadow_quality", QualityTier::High),
            ray_tracing_detail: q("bvh_quality", QualityTier::High),
            volumetrics: q("volumetrics_quality", QualityTier::Medium),
            water: q("water_quality", QualityTier::High),
            particles: q("particle_quality", QualityTier::Medium),
            hair_fur: q("fur_display_quality", QualityTier::Medium),
            subsurface_scattering: q("subsurface_scatter_quality", QualityTier::Medium),
            film_grain,
            anisotropy,
            sun_leaf_alpha,
            rt_specular_full,
        }
    }

    /// Build a `GraphicsSettings` snapshot from one of the 3 Smart Presets.
    pub fn from_preset(specs: &SystemSpecs, preset: Preset, amdnr: &AmdnrStatus) -> Self {
        let rec = recommend(specs, preset, amdnr);
        let find = |sec: &str, key: &str| -> &str {
            rec.settings_ini
                .iter()
                .rev()
                .find(|(s, k, _)| s.eq_ignore_ascii_case(sec) && k.eq_ignore_ascii_case(key))
                .map(|(_, _, v)| v.as_str())
                .unwrap_or("")
        };

        let low_latency = match specs.gpu.vendor {
            GpuVendor::Amd => {
                if find("picture", "antilag2").eq_ignore_ascii_case("on") {
                    LowLatencyChoice::AntiLag2
                } else {
                    LowLatencyChoice::Off
                }
            }
            GpuVendor::Nvidia => match find("picture", "reflex") {
                "boost" => LowLatencyChoice::ReflexBoost,
                "on" => LowLatencyChoice::ReflexOn,
                _ => LowLatencyChoice::Off,
            },
            _ => LowLatencyChoice::Off,
        };

        let rr_on = find("picture", "ray_reconstruction").eq_ignore_ascii_case("on");
        let ray_reconstruction = if rr_on {
            match specs.gpu.vendor {
                GpuVendor::Amd => match rec.amdnr_mode {
                    Some(AmdnrMode::FsrRayRegen) => RayReconChoice::FsrRr121,
                    Some(AmdnrMode::DaniRr) => RayReconChoice::DaniRr09,
                    _ => RayReconChoice::Off,
                },
                GpuVendor::Nvidia => RayReconChoice::DlssRr,
                _ => RayReconChoice::Off,
            }
        } else {
            RayReconChoice::Off
        };

        let (def_shadows, def_bvh, def_water, def_particles, def_hair, def_sss) = match preset {
            Preset::MaxFps => (
                QualityTier::Medium,
                QualityTier::Medium,
                QualityTier::Medium,
                QualityTier::Low,
                QualityTier::Low,
                QualityTier::Low,
            ),
            Preset::Balanced => (
                QualityTier::High,
                QualityTier::High,
                QualityTier::High,
                QualityTier::Medium,
                QualityTier::Medium,
                QualityTier::Medium,
            ),
            Preset::UltraRr => (
                QualityTier::High,
                QualityTier::High,
                QualityTier::High,
                QualityTier::High,
                QualityTier::High,
                QualityTier::High,
            ),
        };
        let q_or = |key: &str, fallback: QualityTier| {
            let v = find("untested", key);
            if v.is_empty() {
                fallback
            } else {
                QualityTier::from_ini(v, fallback)
            }
        };

        Self {
            window_mode: WindowMode::Borderless,
            resolution: ResolutionChoice::from_ini(find("picture", "resolution")),
            frame_rate: FrameRateChoice::from_ini(find("picture", "frame_rate")),
            upscaler: UpscalerChoice::from_ini(find("picture", "upscaler")),
            upscaler_quality: UpscalerQuality::from_ini(find("picture", "upscaler_mode")),
            frame_generation: FrameGenChoice::from_ini(find("picture", "frame_generation")),
            low_latency,
            ray_reconstruction,
            texture_quality: TextureQuality::from_ini(find("picture", "texture_detail")),
            global_illumination: q_or("global_illumination_quality", QualityTier::Medium),
            lighting: q_or("lighting_quality", QualityTier::Medium),
            reflections: q_or("reflection_quality", QualityTier::Low),
            shadows: q_or("directional_shadow_quality", def_shadows),
            ray_tracing_detail: q_or("bvh_quality", def_bvh),
            volumetrics: q_or("volumetrics_quality", QualityTier::Medium),
            water: q_or("water_quality", def_water),
            particles: q_or("particle_quality", def_particles),
            hair_fur: q_or("fur_display_quality", def_hair),
            subsurface_scattering: q_or("subsurface_scatter_quality", def_sss),
            film_grain: false,
            anisotropy: AnisotropyChoice::X16,
            sun_leaf_alpha: true,
            rt_specular_full: false,
        }
    }

    pub fn is_enabled(id: GraphicsSettingId, specs: &SystemSpecs, amdnr: &AmdnrStatus) -> bool {
        match id {
            GraphicsSettingId::LowLatency => {
                matches!(specs.gpu.vendor, GpuVendor::Amd | GpuVendor::Nvidia)
            }
            GraphicsSettingId::RayReconstruction => match specs.gpu.vendor {
                GpuVendor::Amd => amdnr.is_installed() && amdnr.has_any_rr_backend(),
                GpuVendor::Nvidia => specs.gpu.arch.supports_native_dlss_rr(),
                _ => false,
            },
            _ => true,
        }
    }

    pub fn value_label(
        &self,
        id: GraphicsSettingId,
        specs: &SystemSpecs,
        amdnr: &AmdnrStatus,
        is_ar: bool,
    ) -> &'static str {
        match id {
            GraphicsSettingId::WindowMode => self.window_mode.label(is_ar),
            GraphicsSettingId::Resolution => self.resolution.label(is_ar),
            GraphicsSettingId::FrameRateLimit => self.frame_rate.label(is_ar),
            GraphicsSettingId::Upscaler => self.upscaler.label(is_ar),
            GraphicsSettingId::UpscalerQuality => self.upscaler_quality.label(is_ar),
            GraphicsSettingId::FrameGeneration => self.frame_generation.label(is_ar),
            GraphicsSettingId::LowLatency => self.low_latency.label(is_ar),
            GraphicsSettingId::RayReconstruction => {
                self.ray_reconstruction.label(specs, amdnr, is_ar)
            }
            GraphicsSettingId::TextureQuality => self.texture_quality.label(is_ar),
            GraphicsSettingId::GlobalIllumination => self.global_illumination.label(is_ar),
            GraphicsSettingId::LightingQuality => self.lighting.label(is_ar),
            GraphicsSettingId::Reflections => self.reflections.label(is_ar),
            GraphicsSettingId::Shadows => self.shadows.label(is_ar),
            GraphicsSettingId::RayTracingDetail => self.ray_tracing_detail.label(is_ar),
            GraphicsSettingId::Volumetrics => self.volumetrics.label(is_ar),
            GraphicsSettingId::WaterQuality => self.water.label(is_ar),
            GraphicsSettingId::Particles => self.particles.label(is_ar),
            GraphicsSettingId::HairAndFur => self.hair_fur.label(is_ar),
            GraphicsSettingId::SubsurfaceScattering => self.subsurface_scattering.label(is_ar),
            GraphicsSettingId::FilmGrain => match (self.film_grain, is_ar) {
                (false, false) => "Off",
                (true, false) => "On",
                (false, true) => "إيقاف",
                (true, true) => "مفعّل",
            },
            GraphicsSettingId::AnisotropicFiltering => self.anisotropy.label(is_ar),
            GraphicsSettingId::RtSunLeafShadows => match (self.sun_leaf_alpha, is_ar) {
                (false, false) => "Off",
                (true, false) => "On",
                (false, true) => "إيقاف",
                (true, true) => "مفعّل",
            },
            GraphicsSettingId::RtSpecularFullRes => match (self.rt_specular_full, is_ar) {
                (false, false) => "Auto",
                (true, false) => "Full",
                (false, true) => "تلقائي",
                (true, true) => "كاملة",
            },
        }
    }

    /// Step a single graphics setting backward (`dir < 0`) or forward (`dir > 0`).
    /// Keeps Upscaler and Ray Reconstruction harmonious so invalid combinations are impossible.
    pub fn step(
        &mut self,
        id: GraphicsSettingId,
        dir: i8,
        specs: &SystemSpecs,
        amdnr: &AmdnrStatus,
    ) -> bool {
        if !Self::is_enabled(id, specs, amdnr) {
            return false;
        }
        match id {
            GraphicsSettingId::WindowMode => {
                self.window_mode = cycle_slice(&WindowMode::ALL, self.window_mode, dir);
            }
            GraphicsSettingId::Resolution => {
                self.resolution = cycle_slice(&ResolutionChoice::ALL, self.resolution, dir);
            }
            GraphicsSettingId::FrameRateLimit => {
                let mut next = cycle_slice(&FrameRateChoice::ALL, self.frame_rate, dir);
                // Hard pacing guard: NEVER land on a 60 FPS cap while Frame Generation is active
                // (both forward and backward stepping skip Fps60 cleanly).
                if self.frame_generation != FrameGenChoice::Off && next == FrameRateChoice::Fps60 {
                    next = cycle_slice(&FrameRateChoice::ALL, next, dir);
                }
                self.frame_rate = next;
            }
            GraphicsSettingId::Upscaler => {
                let choices: &[UpscalerChoice] =
                    if specs.gpu.vendor == GpuVendor::Amd && !amdnr.is_installed() {
                        &[UpscalerChoice::Off, UpscalerChoice::Fsr]
                    } else {
                        &[UpscalerChoice::Off, UpscalerChoice::Fsr, UpscalerChoice::Dlss]
                    };
                self.upscaler = cycle_slice(choices, self.upscaler, dir);
                if self.upscaler != UpscalerChoice::Dlss {
                    self.ray_reconstruction = RayReconChoice::Off;
                }
            }
            GraphicsSettingId::UpscalerQuality => {
                self.upscaler_quality =
                    cycle_slice(&UpscalerQuality::ALL, self.upscaler_quality, dir);
            }
            GraphicsSettingId::FrameGeneration => {
                self.frame_generation =
                    cycle_slice(&FrameGenChoice::ALL, self.frame_generation, dir);
                if self.frame_generation != FrameGenChoice::Off
                    && self.frame_rate == FrameRateChoice::Fps60
                {
                    self.frame_rate = FrameRateChoice::Fps120;
                }
            }
            GraphicsSettingId::LowLatency => match specs.gpu.vendor {
                GpuVendor::Amd => {
                    let choices = [LowLatencyChoice::Off, LowLatencyChoice::AntiLag2];
                    self.low_latency = cycle_slice(&choices, self.low_latency, dir);
                }
                GpuVendor::Nvidia => {
                    let choices = [
                        LowLatencyChoice::Off,
                        LowLatencyChoice::ReflexOn,
                        LowLatencyChoice::ReflexBoost,
                    ];
                    self.low_latency = cycle_slice(&choices, self.low_latency, dir);
                }
                _ => return false,
            },
            GraphicsSettingId::RayReconstruction => match specs.gpu.vendor {
                GpuVendor::Amd if amdnr.is_installed() && amdnr.has_any_rr_backend() => {
                    let mut choices = Vec::with_capacity(3);
                    choices.push(RayReconChoice::Off);
                    if amdnr.has_fsr_rr {
                        choices.push(RayReconChoice::FsrRr121);
                    }
                    if amdnr.has_dani_rr {
                        choices.push(RayReconChoice::DaniRr09);
                    }
                    if choices.len() <= 1 {
                        return false;
                    }
                    self.ray_reconstruction = cycle_slice(&choices, self.ray_reconstruction, dir);
                    match self.ray_reconstruction {
                        RayReconChoice::FsrRr121 | RayReconChoice::DaniRr09 => {
                            self.upscaler = UpscalerChoice::Dlss;
                        }
                        RayReconChoice::Off | RayReconChoice::DlssRr => {
                            if self.upscaler == UpscalerChoice::Dlss {
                                self.upscaler = UpscalerChoice::Fsr;
                            }
                        }
                    }
                }
                GpuVendor::Nvidia if specs.gpu.arch.supports_native_dlss_rr() => {
                    let choices = [RayReconChoice::Off, RayReconChoice::DlssRr];
                    self.ray_reconstruction = cycle_slice(&choices, self.ray_reconstruction, dir);
                    if self.ray_reconstruction == RayReconChoice::DlssRr {
                        self.upscaler = UpscalerChoice::Dlss;
                    }
                }
                _ => return false,
            },
            GraphicsSettingId::TextureQuality => {
                self.texture_quality = cycle_slice(&TextureQuality::ALL, self.texture_quality, dir);
            }
            GraphicsSettingId::GlobalIllumination => {
                self.global_illumination =
                    cycle_slice(&QualityTier::ALL, self.global_illumination, dir);
            }
            GraphicsSettingId::LightingQuality => {
                self.lighting = cycle_slice(&QualityTier::ALL, self.lighting, dir);
            }
            GraphicsSettingId::Reflections => {
                self.reflections = cycle_slice(&QualityTier::ALL, self.reflections, dir);
            }
            GraphicsSettingId::Shadows => {
                self.shadows = cycle_slice(&QualityTier::ALL, self.shadows, dir);
            }
            GraphicsSettingId::RayTracingDetail => {
                self.ray_tracing_detail =
                    cycle_slice(&QualityTier::ALL, self.ray_tracing_detail, dir);
            }
            GraphicsSettingId::Volumetrics => {
                self.volumetrics = cycle_slice(&QualityTier::ALL, self.volumetrics, dir);
            }
            GraphicsSettingId::WaterQuality => {
                self.water = cycle_slice(&QualityTier::ALL, self.water, dir);
            }
            GraphicsSettingId::Particles => {
                self.particles = cycle_slice(&QualityTier::ALL, self.particles, dir);
            }
            GraphicsSettingId::HairAndFur => {
                self.hair_fur = cycle_slice(&QualityTier::ALL, self.hair_fur, dir);
            }
            GraphicsSettingId::SubsurfaceScattering => {
                self.subsurface_scattering =
                    cycle_slice(&QualityTier::ALL, self.subsurface_scattering, dir);
            }
            GraphicsSettingId::FilmGrain => {
                self.film_grain = !self.film_grain;
            }
            GraphicsSettingId::AnisotropicFiltering => {
                self.anisotropy = cycle_slice(&AnisotropyChoice::ALL, self.anisotropy, dir);
            }
            GraphicsSettingId::RtSunLeafShadows => {
                self.sun_leaf_alpha = !self.sun_leaf_alpha;
            }
            GraphicsSettingId::RtSpecularFullRes => {
                self.rt_specular_full = !self.rt_specular_full;
            }
        }
        true
    }

    /// Canonical hardware-recommended baseline profile (`Preset::Balanced`) for diffing
    /// user customizations against LivingPrism's detected-GPU recommendation.
    pub fn recommended_baseline(specs: &SystemSpecs, amdnr: &AmdnrStatus) -> Self {
        Self::from_preset(specs, Preset::Balanced, amdnr)
    }

    /// Returns `true` when the single graphics setting `id` differs from `baseline`.
    pub fn is_setting_modified_from(&self, id: GraphicsSettingId, baseline: &Self) -> bool {
        match id {
            GraphicsSettingId::WindowMode => self.window_mode != baseline.window_mode,
            GraphicsSettingId::Resolution => self.resolution != baseline.resolution,
            GraphicsSettingId::FrameRateLimit => self.frame_rate != baseline.frame_rate,
            GraphicsSettingId::Upscaler => self.upscaler != baseline.upscaler,
            GraphicsSettingId::UpscalerQuality => self.upscaler_quality != baseline.upscaler_quality,
            GraphicsSettingId::FrameGeneration => self.frame_generation != baseline.frame_generation,
            GraphicsSettingId::LowLatency => self.low_latency != baseline.low_latency,
            GraphicsSettingId::RayReconstruction => {
                self.ray_reconstruction != baseline.ray_reconstruction
            }
            GraphicsSettingId::TextureQuality => self.texture_quality != baseline.texture_quality,
            GraphicsSettingId::GlobalIllumination => {
                self.global_illumination != baseline.global_illumination
            }
            GraphicsSettingId::LightingQuality => self.lighting != baseline.lighting,
            GraphicsSettingId::Reflections => self.reflections != baseline.reflections,
            GraphicsSettingId::Shadows => self.shadows != baseline.shadows,
            GraphicsSettingId::RayTracingDetail => {
                self.ray_tracing_detail != baseline.ray_tracing_detail
            }
            GraphicsSettingId::Volumetrics => self.volumetrics != baseline.volumetrics,
            GraphicsSettingId::WaterQuality => self.water != baseline.water,
            GraphicsSettingId::Particles => self.particles != baseline.particles,
            GraphicsSettingId::HairAndFur => self.hair_fur != baseline.hair_fur,
            GraphicsSettingId::SubsurfaceScattering => {
                self.subsurface_scattering != baseline.subsurface_scattering
            }
            GraphicsSettingId::FilmGrain => self.film_grain != baseline.film_grain,
            GraphicsSettingId::AnisotropicFiltering => self.anisotropy != baseline.anisotropy,
            GraphicsSettingId::RtSunLeafShadows => self.sun_leaf_alpha != baseline.sun_leaf_alpha,
            GraphicsSettingId::RtSpecularFullRes => {
                self.rt_specular_full != baseline.rt_specular_full
            }
        }
    }

    /// Return all enabled settings in `GraphicsSettingId::ALL` that currently differ from `baseline`.
    pub fn diff_from_baseline(
        &self,
        baseline: &Self,
        specs: &SystemSpecs,
        amdnr: &AmdnrStatus,
    ) -> Vec<GraphicsSettingId> {
        GraphicsSettingId::ALL
            .iter()
            .copied()
            .filter(|&id| {
                Self::is_enabled(id, specs, amdnr) && self.is_setting_modified_from(id, baseline)
            })
            .collect()
    }

    /// Return all enabled settings that currently differ from LivingPrism's hardware-recommended profile.
    pub fn diff_from_recommended(
        &self,
        specs: &SystemSpecs,
        amdnr: &AmdnrStatus,
    ) -> Vec<GraphicsSettingId> {
        let rec = Self::recommended_baseline(specs, amdnr);
        self.diff_from_baseline(&rec, specs, amdnr)
    }
}

fn cycle_slice<T: Copy + PartialEq>(slice: &[T], current: T, dir: i8) -> T {
    let idx = slice.iter().position(|&v| v == current).unwrap_or(0);
    let len = slice.len();
    let next = if dir < 0 {
        (idx + len - 1) % len
    } else {
        (idx + 1) % len
    };
    slice[next]
}

/// Apply all user-edited AAA PC graphics settings atomically with fail-closed decoding,
/// automatic backup, silent vendor/VRAM `user.ps1` stability flags, and `Dxgi = false` lock.
pub fn apply_graphics_settings(
    root: &Path,
    gfx: &GraphicsSettings,
    specs: &SystemSpecs,
    amdnr: &AmdnrStatus,
) -> Result<ApplyReport, ConfigError> {
    let ws = WorkspacePaths::from_root(root);
    let settings_path = resolve_settings_ini_path(root);
    let ps1_path = root.join("user.ps1");
    let opti_path = ws.optiscaler_ini();
    let patch_opti = amdnr.has_optiscaler_ini;

    // Fail closed BEFORE backing up or writing if any existing config has invalid encoding.
    let settings_orig = read_config_text_or_empty_if_missing(&settings_path)?;
    let ps1_orig = read_config_text_or_empty_if_missing(&ps1_path)?;
    let opti_orig = if patch_opti {
        Some(read_config_text(&opti_path)?)
    } else {
        None
    };

    let backup_dir = backup_configs(root)?;
    let mut updated_files = Vec::new();

    // Harmonize low-latency INI keys cleanly by vendor.
    let (antilag2, reflex) = match gfx.low_latency {
        LowLatencyChoice::Off => ("off", "off"),
        LowLatencyChoice::AntiLag2 => ("on", "off"),
        LowLatencyChoice::ReflexOn => ("off", "on"),
        LowLatencyChoice::ReflexBoost => ("off", "boost"),
    };

    let rr_on = match gfx.ray_reconstruction {
        RayReconChoice::Off => false,
        RayReconChoice::FsrRr121 => {
            specs.gpu.vendor == GpuVendor::Amd && amdnr.is_installed() && amdnr.has_fsr_rr
        }
        RayReconChoice::DaniRr09 => {
            specs.gpu.vendor == GpuVendor::Amd && amdnr.is_installed() && amdnr.has_dani_rr
        }
        RayReconChoice::DlssRr => {
            specs.gpu.vendor == GpuVendor::Nvidia && specs.gpu.arch.supports_native_dlss_rr()
        }
    };
    let effective_upscaler = if rr_on {
        UpscalerChoice::Dlss
    } else if specs.gpu.vendor == GpuVendor::Amd
        && ((!amdnr.is_installed() && gfx.upscaler == UpscalerChoice::Dlss)
            || (gfx.ray_reconstruction != RayReconChoice::Off && gfx.upscaler == UpscalerChoice::Dlss))
    {
        UpscalerChoice::Fsr
    } else {
        gfx.upscaler
    };

    let effective_frame_rate =
        guard_frame_rate_for_fg(gfx.frame_rate.as_ini(), gfx.frame_generation.as_ini());
    let mut settings_updates: Vec<(&str, &str, &str)> = vec![
        ("picture", "resolution", gfx.resolution.as_ini()),
        ("picture", "frame_rate", effective_frame_rate),
        ("picture", "upscaler", effective_upscaler.as_ini()),
        ("picture", "upscaler_mode", gfx.upscaler_quality.as_ini()),
        ("picture", "frame_generation", gfx.frame_generation.as_ini()),
        ("picture", "antilag2", antilag2),
        ("picture", "reflex", reflex),
        (
            "picture",
            "ray_reconstruction",
            if rr_on { "on" } else { "off" },
        ),
        ("picture", "texture_detail", gfx.texture_quality.as_ini()),
        ("picture", "film_grain", if gfx.film_grain { "on" } else { "off" }),
        (
            "untested",
            "global_illumination_quality",
            gfx.global_illumination.as_ini(),
        ),
        ("untested", "lighting_quality", gfx.lighting.as_ini()),
        ("untested", "reflection_quality", gfx.reflections.as_ini()),
        (
            "untested",
            "directional_shadow_quality",
            gfx.shadows.as_ini(),
        ),
        ("untested", "bvh_quality", gfx.ray_tracing_detail.as_ini()),
        ("untested", "volumetrics_quality", gfx.volumetrics.as_ini()),
        ("untested", "water_quality", gfx.water.as_ini()),
        ("untested", "particle_quality", gfx.particles.as_ini()),
        ("untested", "fur_display_quality", gfx.hair_fur.as_ini()),
        (
            "untested",
            "subsurface_scatter_quality",
            gfx.subsurface_scattering.as_ini(),
        ),
    ];

    if specs.gpu.vendor == GpuVendor::Nvidia {
        let fg_backend = match specs.gpu.arch {
            GpuArch::Blackwell | GpuArch::Ada => "dlss",
            _ => "fsr",
        };
        settings_updates.push(("picture", "frame_generator", fg_backend));
    }

    // Preserve explicit `sync_interval = 0` or `1`, while normalizing missing / `default` / `2`
    // (Xbox's 24/30 FPS half-refresh lock) cleanly to `sync_interval = 1`.
    let existing_sync = read_ini_value(&settings_orig, "picture", "sync_interval");
    if sync_interval_needs_normalization(existing_sync.as_deref()) {
        settings_updates.push(("picture", "sync_interval", "1"));
    }

    // Sanitize any invalid `upscaler_sharpening` value (e.g. `0.15` -> `0.2`, `0.25` -> `0.3`).
    if let Some(raw_sharp) = read_ini_value(&settings_orig, "picture", "upscaler_sharpening")
        && !is_valid_upscaler_sharpening(&raw_sharp)
    {
        settings_updates.push((
            "picture",
            "upscaler_sharpening",
            sanitize_upscaler_sharpening(&raw_sharp),
        ));
    }

    let settings_new = patch_ini_text(&settings_orig, &settings_updates);
    atomic_write_bytes(&settings_path, settings_new.as_bytes())?;
    updated_files.push(settings_path);

    // Silently preserve/apply optimal vendor & VRAM stability vars + chosen window mode.
    let base_rec = recommend(specs, Preset::Balanced, amdnr);
    let mut ps1_vars: Vec<(String, String)> = base_rec.user_ps1_vars;
    if let Some((_, val)) = ps1_vars
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case("LARP_DISPLAY_MODE"))
    {
        *val = gfx.window_mode.as_env().to_string();
    } else {
        ps1_vars.push((
            "LARP_DISPLAY_MODE".to_string(),
            gfx.window_mode.as_env().to_string(),
        ));
    }
    // Above-console visual enhancement env overrides: emit ONLY when non-default so defaults
    // remain completely unset (letting engine defaults & `LARP_SPEC_LATTICE_FIX` run cleanly),
    // and any previously managed override returned to default is cleanly stripped by `patch_user_ps1`.
    if let Some(af_val) = gfx.anisotropy.as_env() {
        ps1_vars.push(("LARP_ANISOTROPY".to_string(), af_val.to_string()));
    }
    if !gfx.sun_leaf_alpha {
        ps1_vars.push(("LARP_SUN_LEAF_ALPHA".to_string(), "0".to_string()));
    }
    if gfx.rt_specular_full {
        ps1_vars.push(("LARP_RT_SPECULAR_FULL".to_string(), "1".to_string()));
    }
    let ps1_refs: Vec<(&str, &str)> = ps1_vars
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let ps1_new = patch_user_ps1(&ps1_orig, &ps1_refs);
    atomic_write_bytes(&ps1_path, ps1_new.as_bytes())?;
    updated_files.push(ps1_path);

    // Always keep OptiScaler safe (`[Spoofing] Dxgi = false`) and strictly synced with `rr_on`.
    if let Some(opti_text) = opti_orig {
        let mode = if rr_on {
            gfx.ray_reconstruction.to_amdnr_mode()
        } else {
            AmdnrMode::StandardFsrMochi
        };
        let plan = patch_plan_for_mode(mode);
        let opti_new = patch_ini_text(&opti_text, &plan.optiscaler_ini);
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

    fn sample_rx9070_specs() -> SystemSpecs {
        SystemSpecs {
            gpu: GpuInfo {
                name: "AMD Radeon RX 9070 XT".to_string(),
                vendor_id: VENDOR_AMD,
                device_id: 0x7550,
                vendor: GpuVendor::Amd,
                arch: GpuArch::Rdna4,
                vram_mb: 16_384,
                shared_mb: 32_768,
                driver_version: "32.0.23001.1".to_string(),
            },
            cpu: CpuInfo {
                brand: "AMD Ryzen 7 9800X3D".to_string(),
                logical_cores: 16,
                is_x3d: true,
            },
            ram_total_mb: 65_536,
            display: DisplayInfo {
                width: 1920,
                height: 1080,
                refresh_hz: 360,
            },
            disk: DiskInfo {
                free_mb: 250_000,
                total_mb: 1_000_000,
                low_space_warning: false,
            },
        }
    }

    #[test]
    fn diff_from_recommended_tracks_exact_modified_settings_and_ignores_disabled() {
        let specs = sample_rx9070_specs();
        let amdnr = AmdnrStatus {
            has_d3d12_proxy: false,
            has_optiscaler_ini: false,
            has_fsr_rr: false,
            has_mochi_nr: false,
            has_mochi_dll_only: false,
            has_dani_rr: false,
            has_dani_partial: false,
            dxgi_spoofing_safe: true,
            current_mode: AmdnrMode::StandardFsrMochi,
        };
        let mut gfx = GraphicsSettings::recommended_baseline(&specs, &amdnr);
        assert!(
            gfx.diff_from_recommended(&specs, &amdnr).is_empty(),
            "Recommended baseline must report 0 diffs"
        );

        // Mutate a disabled control (RayReconstruction without AMDNR): must NOT count as modified.
        gfx.ray_reconstruction = RayReconChoice::FsrRr121;
        assert!(
            gfx.diff_from_recommended(&specs, &amdnr).is_empty(),
            "Disabled controls must not produce phantom diffs"
        );

        // Mutate 3 enabled settings and verify exact diff list & per-row predicate.
        gfx.shadows = QualityTier::Low;
        gfx.film_grain = true;
        gfx.upscaler_quality = UpscalerQuality::Performance;
        let diff = gfx.diff_from_recommended(&specs, &amdnr);
        assert_eq!(diff.len(), 3);
        assert!(diff.contains(&GraphicsSettingId::Shadows));
        assert!(diff.contains(&GraphicsSettingId::FilmGrain));
        assert!(diff.contains(&GraphicsSettingId::UpscalerQuality));

        let baseline = GraphicsSettings::recommended_baseline(&specs, &amdnr);
        assert!(gfx.is_setting_modified_from(GraphicsSettingId::Shadows, &baseline));
        assert!(!gfx.is_setting_modified_from(GraphicsSettingId::WaterQuality, &baseline));
    }

    #[test]
    fn visual_enhancements_round_trip_user_ps1_launch_env_and_diff_counter() {
        let specs = sample_rx9070_specs();
        let amdnr = AmdnrStatus {
            has_d3d12_proxy: false,
            has_optiscaler_ini: false,
            has_fsr_rr: false,
            has_mochi_nr: false,
            has_mochi_dll_only: false,
            has_dani_rr: false,
            has_dani_partial: false,
            dxgi_spoofing_safe: true,
            current_mode: AmdnrMode::StandardFsrMochi,
        };
        let root = std::env::temp_dir().join(format!(
            "livingprism_gfx_enhancements_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let game_dir = root.join("MockGame");
        std::fs::create_dir_all(root.join("runtime")).unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(root.join("runtime").join("LivingPrismEngine.exe"), b"MZ").unwrap();
        std::fs::write(game_dir.join("game_scarlett_master.exe"), b"MZ").unwrap();
        crate::config::write_game_dir(&root, &game_dir).unwrap();

        // 1. Default recommended baseline has above-console 16x AF & RT Sun Leaf Shadows ON with 0 diffs.
        let mut gfx = GraphicsSettings::recommended_baseline(&specs, &amdnr);
        assert_eq!(gfx.anisotropy, AnisotropyChoice::X16);
        assert!(gfx.sun_leaf_alpha);
        assert!(!gfx.rt_specular_full);
        assert!(gfx.diff_from_recommended(&specs, &amdnr).is_empty());

        apply_graphics_settings(&root, &gfx, &specs, &amdnr).unwrap();
        let plan_default = crate::runner::build_direct_larp_launch_plan(
            &root,
            crate::recommender::ConsoleProfile::SeriesX,
        )
        .unwrap();
        for key in ["LARP_ANISOTROPY", "LARP_SUN_LEAF_ALPHA", "LARP_RT_SPECULAR_FULL"] {
            assert!(
                !plan_default.env.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)),
                "default graphics must not emit {key}"
            );
        }

        // 2. Step all 3 enhancements to non-default values (Auto, Off, Full) -> 3 diffs.
        assert!(gfx.step(GraphicsSettingId::AnisotropicFiltering, 1, &specs, &amdnr));
        assert_eq!(gfx.anisotropy, AnisotropyChoice::Auto);
        assert!(gfx.step(GraphicsSettingId::RtSunLeafShadows, 1, &specs, &amdnr));
        assert!(!gfx.sun_leaf_alpha);
        assert!(gfx.step(GraphicsSettingId::RtSpecularFullRes, 1, &specs, &amdnr));
        assert!(gfx.rt_specular_full);

        let diff = gfx.diff_from_recommended(&specs, &amdnr);
        assert_eq!(diff.len(), 3);
        assert!(diff.contains(&GraphicsSettingId::AnisotropicFiltering));
        assert!(diff.contains(&GraphicsSettingId::RtSunLeafShadows));
        assert!(diff.contains(&GraphicsSettingId::RtSpecularFullRes));

        // 3. Apply & verify user.ps1 + DirectLaunchPlan env + read-only reload round-trip.
        apply_graphics_settings(&root, &gfx, &specs, &amdnr).unwrap();
        let plan_on = crate::runner::build_direct_larp_launch_plan(
            &root,
            crate::recommender::ConsoleProfile::SeriesX,
        )
        .unwrap();
        let find_env = |name: &str| {
            plan_on
                .env
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(find_env("LARP_ANISOTROPY"), Some("auto"));
        assert_eq!(find_env("LARP_SUN_LEAF_ALPHA"), Some("0"));
        assert_eq!(find_env("LARP_RT_SPECULAR_FULL"), Some("1"));

        let reloaded = GraphicsSettings::load_read_only(&root, &specs, &amdnr);
        assert_eq!(reloaded.anisotropy, AnisotropyChoice::Auto);
        assert!(!reloaded.sun_leaf_alpha);
        assert!(reloaded.rt_specular_full);

        // 4. Resetting back to defaults strips all 3 keys cleanly from user.ps1 managed block.
        let reset = GraphicsSettings::recommended_baseline(&specs, &amdnr);
        apply_graphics_settings(&root, &reset, &specs, &amdnr).unwrap();
        let plan_reset = crate::runner::build_direct_larp_launch_plan(
            &root,
            crate::recommender::ConsoleProfile::SeriesX,
        )
        .unwrap();
        for key in ["LARP_ANISOTROPY", "LARP_SUN_LEAF_ALPHA", "LARP_RT_SPECULAR_FULL"] {
            assert!(
                !plan_reset.env.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)),
                "resetting to default must strip {key}"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
