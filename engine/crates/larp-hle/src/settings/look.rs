//! The settings menu's new look, as Darner's F1 menu draws it: the whole
//! picture in a plum gradient, the tabs along the top, the rows of the tab
//! on the left and what the row picked does on the right. The rows, their
//! values and what changing them does are the menu's (`super::menu`); this
//! file says which tab and section a row is in and how it all looks.
//!
//! Painted on the processor with GDI (Bahnschrift and Verdana) into a
//! picture the size of the output only when something changes, and blended
//! over the game by each pixel's alpha (`larp_gpu::overlay`): the
//! background 20% see-through, the text and the controls solid. The layout
//! is that of a 1920 x 1080 reference, scaled and kept in a 16:9 area in
//! the middle. M switches to the classic panel; if the picture cannot be
//! painted the classic panel is shown instead.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use larp_game::settings::{Page, When};

use crate::modules::gameinput::mouse;

use super::State;
use super::menu::{self, BACK, CONFIRM, DOWN, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, UP};

/// Selected button in the classic GTA V PC Restart Confirmation Modal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RestartChoice {
    RestartNow = 0,
    RestartLater = 1,
    DiscardChanges = 2,
}

impl RestartChoice {
    const fn index(self) -> usize {
        self as usize
    }

    const fn from_index(i: usize) -> Self {
        match i % 3 {
            0 => Self::RestartNow,
            1 => Self::RestartLater,
            _ => Self::DiscardChanges,
        }
    }

    const fn next(self) -> Self {
        Self::from_index(self.index() + 1)
    }

    const fn prev(self) -> Self {
        Self::from_index(self.index() + 2)
    }
}

#[cfg(test)]
static RESTART_TEST_HOOK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
pub(super) fn set_restart_test_hook(mode: u8) {
    RESTART_TEST_HOOK.store(mode, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(super) fn restart_test_hook_state() -> u8 {
    RESTART_TEST_HOOK.load(std::sync::atomic::Ordering::Relaxed)
}

fn trigger_restart() -> bool {
    #[cfg(test)]
    match RESTART_TEST_HOOK.load(std::sync::atomic::Ordering::Relaxed) {
        1 => {
            RESTART_TEST_HOOK.store(2, std::sync::atomic::Ordering::Relaxed);
            return true;
        }
        3 => {
            RESTART_TEST_HOOK.store(4, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
        _ => {}
    }
    super::extra::restart()
}

/// Where the cursor is in the new look.
#[derive(Default)]
pub(super) struct Place {
    tab: usize,
    /// Per tab: the row picked (an index into the tab's rows).
    row: Vec<usize>,
    /// Per tab, the list's vertical offset in the 1920 × 1080 reference layout.
    scroll: Vec<f32>,
    /// Asking whether to reset the tab's options to their defaults.
    pub(super) ask_reset: bool,
    /// Choosing a value of the row from its list (Enter opened it): the
    /// value the cursor is on.
    pub(super) choosing: Option<usize>,
    /// Active GTA V PC Restart Confirmation Modal button focus.
    pub(super) restart_confirm: Option<RestartChoice>,
    /// The last input came from a pad: its buttons are shown at the foot.
    pub(super) pad: bool,
}

/// A row of a tab: an option (an index into the state's) or the menu's style.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Item {
    Opt(usize),
    Style,
    Console,
    See,
    /// The size of the new look's text.
    Text,
    /// NVIDIA's shader heap.
    Heap,
    /// One of `super::extra::STARTS`.
    Start(usize),
    /// Writes every F10 setting to a shareable `.ini` (`super::share`).
    Export,
    /// Reads such a file, chosen in a dialog, and applies it.
    Import,
    /// The recommended settings for this PC, reviewed before anything changes
    /// (`super::recommend`).
    Recommend,
    /// Starts the game again (two presses).
    Restart,
    /// Keyboard driving.
    KeyboardDriving,
}

struct Section {
    title: &'static str,
    items: Vec<Item>,
}

struct Tab {
    name: &'static str,
    sections: Vec<Section>,
}

/// Clean AAA PC 3-tab Rockstar Settings layout matching GTA VI's native
/// in-game `Pause -> Settings` (`Display`, `Performance`, `Graphics`).
const AAA_TABS: &[(&str, &[(&str, &[&str])])] = &[
    (
        "Display",
        &[
            (
                "Display",
                &[
                    "+display_mode",
                    "resolution",
                    "frame_rate",
                    "sync_interval",
                    "gamma",
                    "exposure",
                ],
            ),
            (
                "HDR & Camera",
                &[
                    "hdr",
                    "hdr_paper_white",
                    "hdr_peak_nits",
                    "fov_third_on_foot",
                    "fov_third_vehicle",
                    "fov_first_on_foot",
                    "fov_first_vehicle",
                ],
            ),
            (
                "Screen Effects",
                &[
                    "motion_blur",
                    "film_grain",
                    "vignette",
                    "lens_flares",
                ],
            ),
        ],
    ),
    (
        "Performance",
        &[(
            "Upscaling & Performance",
            &[
                "upscaler",
                "upscaler_mode",
                "upscaler_sharpening",
                "ray_reconstruction",
                "frame_generation",
                "frame_generator",
                "antilag2",
                "reflex",
                "*recommend",
            ],
        )],
    ),
    (
        "Graphics",
        &[
            (
                "Textures & World",
                &[
                    "texture_detail",
                    "object_detail_distance",
                    "tessellation",
                    "tree_quality",
                    "grass_lod",
                    "decal_quality",
                    "fur_display_quality",
                    "hair_simulation_quality",
                ],
            ),
            (
                "Lighting, Shadows & Ray Tracing",
                &[
                    "global_illumination_quality",
                    "lighting_quality",
                    "reflection_quality",
                    "mirror_quality",
                    "directional_shadow_quality",
                    "local_shadow_quality",
                    "shadow_soft_shadows",
                    "rt_directional_shadows",
                    "rt_local_shadows",
                    "rt_dynamic_shadows",
                    "bvh_quality",
                ],
            ),
            (
                "Atmosphere, Water & Effects",
                &[
                    "volumetrics_quality",
                    "volumetrics_lighting_quality",
                    "water_quality",
                    "water_reflection_ssr",
                    "particle_quality",
                    "subsurface_scatter_quality",
                    "vrs_enabled",
                ],
            ),
        ],
    ),
];

/// Reference Y boundary (at 1920x1080) where GTA VI's native top Settings bar
/// ends and our opaque in-tab Graphics canvas begins (`0..162 px` stays 100%
/// transparent so GTA VI's real header & active `الرسوميات`/`Graphics` tab
/// remain cleanly visible).
const IN_TAB_TOP_CUTOUT: f32 = 162.0;
const IN_TAB_LIST_TOP: f32 = 186.0;
const IN_TAB_LIST_BOTTOM: f32 = 918.0;

#[cfg(test)]
static ARABIC_TEST_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
fn set_arabic_override_for_test(on: Option<bool>) {
    let v = match on {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    ARABIC_TEST_OVERRIDE.store(v, std::sync::atomic::Ordering::Relaxed);
}

fn parse_menu_lang_arabic(raw: Option<&str>) -> Option<bool> {
    let v = raw?.trim();
    if v.is_empty() {
        return None;
    }
    let low = v.to_ascii_lowercase();
    if low == "ar" || low == "arabic" || low.starts_with("ar-") || low.starts_with("ar_") {
        Some(true)
    } else if low == "en" || low == "english" || low.starts_with("en-") || low.starts_with("en_") {
        Some(false)
    } else {
        None
    }
}

/// Parses an `ArabicVice.ini` file and returns `false` when the mod is
/// explicitly disabled (`Enabled = 0|false|off|no`) in the top-level or
/// general mod section. Missing keys or unrelated sections default to `true`.
fn arabic_vice_ini_enabled(ini: &str) -> bool {
    let mut section = String::new();
    let mut enabled = true;
    for raw in ini.strip_prefix('\u{feff}').unwrap_or(ini).lines() {
        let line = raw.split([';', '#']).next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[')
            && let Some(name) = rest.strip_suffix(']')
        {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        if !matches!(
            section.as_str(),
            "" | "general" | "arabicvice" | "mod" | "settings" | "main" | "config"
        ) {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim().eq_ignore_ascii_case("enabled") {
            match v.trim().to_ascii_lowercase().as_str() {
                "0" | "false" | "off" | "no" => enabled = false,
                "1" | "true" | "on" | "yes" => enabled = true,
                _ => {}
            }
        }
    }
    enabled
}

/// Returns `true` when `dll` exists on disk and no companion `ArabicVice.ini`
/// disables it via `Enabled = 0`.
fn arabic_vice_dll_active(dll: &std::path::Path) -> bool {
    if !dll.is_file() {
        return false;
    }
    let direct_ini = dll.with_extension("ini");
    if direct_ini.is_file()
        && let Ok(text) = std::fs::read_to_string(&direct_ini)
    {
        return arabic_vice_ini_enabled(&text);
    }
    if let Some(parent) = dll.parent()
        && parent.file_name().is_some_and(|n| n.eq_ignore_ascii_case("ArabicVice"))
        && let Some(grandparent) = parent.parent()
    {
        let parent_ini = grandparent.join("ArabicVice.ini");
        if parent_ini.is_file()
            && let Ok(text) = std::fs::read_to_string(&parent_ini)
        {
            return arabic_vice_ini_enabled(&text);
        }
    }
    true
}

fn arabic_vice_present() -> bool {
    if let Some(explicit) = parse_menu_lang_arabic(std::env::var("LARP_MENU_LANG").ok().as_deref()) {
        return explicit;
    }
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
        use windows_sys::core::w;
        // SAFETY: `GetModuleHandleW` is read-only and accepts a static UTF-16 module name.
        let hmod = unsafe { GetModuleHandleW(w!("ArabicVice.dll")) };
        if !hmod.is_null() {
            let mut buf = vec![0u16; 32_768];
            // SAFETY: `hmod` is a valid loaded module handle and `buf` has `buf.len()` UTF-16 units.
            let len = unsafe { GetModuleFileNameW(hmod, buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if len > 0 && len < buf.len() {
                let path = std::path::PathBuf::from(OsString::from_wide(&buf[..len]));
                return arabic_vice_dll_active(&path);
            }
            return true;
        }
    }
    let check_root = |root: &std::path::Path| -> bool {
        arabic_vice_dll_active(&root.join("mods").join("ArabicVice.dll"))
            || arabic_vice_dll_active(&root.join("mods").join("ArabicVice").join("ArabicVice.dll"))
    };
    if let Ok(mods_dir) = std::env::var("LARP_MODS_DIR") {
        let p = std::path::PathBuf::from(mods_dir.trim());
        if arabic_vice_dll_active(&p.join("ArabicVice.dll"))
            || arabic_vice_dll_active(&p.join("ArabicVice").join("ArabicVice.dll"))
        {
            return true;
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        if check_root(dir) {
            return true;
        }
        if let Some(parent) = dir.parent()
            && check_root(parent)
        {
            return true;
        }
    }
    if let Ok(cwd) = std::env::current_dir()
        && check_root(&cwd)
    {
        return true;
    }
    false
}

/// Whether the in-tab Graphics panel renders in 100% pure Arabic:
/// `LARP_MENU_LANG=ar|en` overrides explicitly; otherwise automatically selects
/// Arabic when `larp_core::i18n` is `ar` or an enabled `mods\ArabicVice.dll`
/// is present, and English otherwise.
pub(super) fn is_arabic_menu() -> bool {
    #[cfg(test)]
    match ARABIC_TEST_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static EXPLICIT_MENU_LANG: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    if let Some(explicit) = *EXPLICIT_MENU_LANG
        .get_or_init(|| parse_menu_lang_arabic(std::env::var("LARP_MENU_LANG").ok().as_deref()))
    {
        return explicit;
    }
    if larp_core::i18n::language().starts_with("ar") {
        return true;
    }
    static ARABIC_VICE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ARABIC_VICE.get_or_init(arabic_vice_present)
}

fn aaa_tab_title(key: &'static str, arabic: bool) -> &'static str {
    if arabic {
        match key {
            "Display" => "الشاشة",
            "Performance" => "الأداء",
            "Graphics" => "الرسوميات",
            other => other,
        }
    } else {
        match key {
            "Display" => "DISPLAY",
            "Performance" => "PERFORMANCE",
            "Graphics" => "GRAPHICS",
            other => other,
        }
    }
}

fn aaa_section_title(key: &'static str, arabic: bool) -> &'static str {
    if !arabic {
        return key;
    }
    match key {
        "Display" => "الشاشة والعرض",
        "HDR & Camera" => "المدى الديناميكي والكاميرا",
        "Screen Effects" => "تأثيرات الشاشة",
        "Upscaling & Performance" => "تحسين الدقة والأداء",
        "Textures & World" => "الخامات والعالم",
        "Lighting, Shadows & Ray Tracing" => "الإضاءة والظلال وتتبع الأشعة",
        "Atmosphere, Water & Effects" => "الأجواء والمياه والتأثيرات",
        "Graphics Quality & Ray Tracing" => "جودة الرسوميات وتتبع الأشعة",
        other => other,
    }
}

fn aaa_option_copy(key: &str, arabic: bool) -> Option<(&'static str, &'static str)> {
    Some(match (key, arabic) {
        ("display_mode", true) => ("وضع العرض", "التبديل بين وضع النافذة وملء الشاشة بلا حدود."),
        ("display_mode", false) => ("Display Mode", "Switch between Windowed and Borderless Fullscreen display modes."),
        ("resolution", true) => ("دقة العرض", "دقة الصورة النهائية للشاشة. يتطلب تغييرها إعادة تشغيل اللعبة."),
        ("resolution", false) => ("Resolution", "Output display resolution. Changing resolution requires restarting the game."),
        ("frame_rate", true) => ("حد معدل الإطارات", "الحد الأقصى لعدد الإطارات في الثانية التي تستهدفها اللعبة."),
        ("frame_rate", false) => ("Frame Rate Limit", "Maximum frames per second targeted by the game."),
        ("sync_interval", true) => ("المزامنة العمودية (V-Sync)", "مزامنة عرض الإطارات مع معدل تحديث الشاشة لتقليل التمزق البصري."),
        ("sync_interval", false) => ("V-Sync", "Synchronize frame presentation with display refresh rate to reduce screen tearing."),
        ("gamma", true) => ("سطوع الغاما", "ضبط مستوى سطوع الصورة وتوازن الظلال والأضواء."),
        ("gamma", false) => ("Gamma", "Adjust overall image brightness and shadow balance."),
        ("exposure", true) => ("التعريض الضوئي", "تعديل فوري لمستوى إضاءة الصورة النهائية بوحدة EV."),
        ("exposure", false) => ("Exposure", "Adjust final image brightness immediately in EV stops."),
        ("hdr", true) => ("المدى الديناميكي العالي (HDR10)", "تفعيل عرض HDR10 على الشاشات الداعمة لألوان أعمق وتباين أعلى."),
        ("hdr", false) => ("HDR10", "Enable HDR10 output on supported displays for wider contrast and color."),
        ("hdr_paper_white", true) => ("سطوع واجهة HDR", "ضبط سطوع القوائم وعناصر الواجهة عند تشغيل وضع HDR10."),
        ("hdr_paper_white", false) => ("HDR Paper White", "Brightness of menus and HUD elements in HDR10 mode (in nits)."),
        ("hdr_peak_nits", true) => ("ذروة سطوع HDR", "السطوع الأقصى للشاشة بالشمعة (nits) لمعايرة تدرج ألوان HDR."),
        ("hdr_peak_nits", false) => ("HDR Peak Brightness", "Target peak display brightness in nits for HDR tone mapping."),
        ("fov_third_on_foot", true) => ("مجال الرؤية (سيراً)", "ضبط زاوية الكاميرا الأفقية أثناء الحركة سيراً على الأقدام."),
        ("fov_third_on_foot", false) => ("Field of View (On Foot)", "Horizontal camera field of view while on foot."),
        ("fov_third_vehicle", true) => ("مجال الرؤية (المركبة)", "ضبط زاوية الكاميرا الأفقية أثناء قيادة المركبات."),
        ("fov_third_vehicle", false) => ("Field of View (Vehicle)", "Horizontal camera field of view while driving."),
        ("fov_first_on_foot", true) => ("مجال الرؤية (منظور أول - سيراً)", "ضبط زاوية الكاميرا الأفقية في المنظور الأول أثناء المشي."),
        ("fov_first_on_foot", false) => ("Field of View (First Person)", "Horizontal camera field of view in first person while on foot."),
        ("fov_first_vehicle", true) => ("مجال الرؤية (منظور أول - مركبة)", "ضبط زاوية الكاميرا الأفقية في المنظور الأول داخل المركبات."),
        ("fov_first_vehicle", false) => ("Field of View (First Person Vehicle)", "Horizontal camera field of view in first person while driving."),
        ("upscaler", true) => ("محسّن الدقة", "تقنية رفع الدقة المستخدمة لزيادة الأداء مع الحفاظ على حدة الصورة."),
        ("upscaler", false) => ("Upscaler", "Super-resolution upscaling technology used to improve frame rate and image clarity."),
        ("upscaler_mode", true) => ("وضع تحسين الدقة", "تحديد دقة التصيير الداخلية مقارنةً بدقة الشاشة النهائية."),
        ("upscaler_mode", false) => ("Upscaler Quality", "Internal render scale preset relative to output display resolution."),
        ("upscaler_sharpening", true) => ("حدة الصورة", "تعزيز وضوح الحواف والتفاصيل الدقيقة بعد رفع الدقة."),
        ("upscaler_sharpening", false) => ("Sharpness", "Post-upscale sharpening strength for crisp fine detail."),
        ("ray_reconstruction", true) => ("إعادة بناء الأشعة", "تنقية انعكاسات وظلال تتبع الأشعة باستخدام الذكاء الاصطناعي لوضوح أعلى."),
        ("ray_reconstruction", false) => ("Ray Reconstruction", "AI-accelerated ray-traced reflection and shadow denoising for sharper lighting."),
        ("frame_generation", true) => ("توليد الإطارات", "توليد إطارات إضافية بين إطارات اللعبة لمضاعفة السلاسة."),
        ("frame_generation", false) => ("Frame Generation", "Generate additional intermediate frames to increase perceived smoothness."),
        ("frame_generator", true) => ("محرك توليد الإطارات", "اختيار محرك توليد الإطارات المستخدم (FSR أو DLSS)."),
        ("frame_generator", false) => ("Frame Generator", "Select the frame generation technology (FSR or DLSS)."),
        ("antilag2", true) => ("تقليل التأخير (Anti-Lag 2)", "تقليل زمن استجابة التحكم على بطاقات AMD Radeon."),
        ("antilag2", false) => ("AMD Anti-Lag 2", "Reduce input-to-display latency on AMD Radeon graphics cards."),
        ("reflex", true) => ("تقليل التأخير (Reflex)", "تقليل زمن استجابة التحكم على بطاقات NVIDIA GeForce."),
        ("reflex", false) => ("NVIDIA Reflex", "Reduce system latency on NVIDIA GeForce graphics cards."),
        ("*recommend", true) => ("الإعدادات الموصى بها", "تحديد وتطبيق الإعدادات الرسومية الأنسب لمواصفات جهازك تلقائياً."),
        ("*recommend", false) => ("Auto-Detect Recommended", "Automatically configure balanced graphics settings for your hardware."),
        ("texture_detail", true) => ("جودة الخامات", "التحكم بدقة الخامات واستهلاك ذاكرة بطاقة الرسوميات (VRAM)."),
        ("texture_detail", false) => ("Texture Detail", "Controls streamed texture resolution and GPU video memory usage."),
        ("object_detail_distance", true) => ("مسافة عرض التفاصيل", "مدى ظهور التفاصيل والمجسمات البعيدة في عالم المدينة."),
        ("object_detail_distance", false) => ("View Distance", "Distance scale at which distant world objects retain high detail."),
        ("global_illumination_quality", true) => ("الإضاءة الشاملة", "جودة ارتداد الضوء الطبيعي بين الأسطح والمباني."),
        ("global_illumination_quality", false) => ("Global Illumination", "Quality of indirect bounced lighting across the environment."),
        ("lighting_quality", true) => ("جودة الإضاءة", "دقة وتفاصيل مصادر الإضاءة الديناميكية في المشهد."),
        ("lighting_quality", false) => ("Lighting Quality", "Precision and detail of dynamic light sources."),
        ("reflection_quality", true) => ("جودة الانعكاسات", "وضوح الانعكاسات على الزجاج والمركبات والأسطح اللامعة."),
        ("reflection_quality", false) => ("Reflection Quality", "Resolution and fidelity of reflections on vehicles, glass, and surfaces."),
        ("mirror_quality", true) => ("جودة المرايا", "دقة الانعكاسات داخل مرايا المركبات والمباني."),
        ("mirror_quality", false) => ("Mirror Quality", "Fidelity of reflections rendered inside mirrors."),
        ("directional_shadow_quality", true) => ("ظلال الشمس", "دقة ووضوح الظلال الناتجة عن ضوء الشمس."),
        ("directional_shadow_quality", false) => ("Sun Shadows", "Resolution and distance of directional sunlight shadows."),
        ("local_shadow_quality", true) => ("الظلال الموضعية", "جودة الظلال الصادرة عن المصابيح والأضواء القريبة."),
        ("local_shadow_quality", false) => ("Local Shadows", "Resolution and quality of shadows cast by nearby lights."),
        ("shadow_soft_shadows", true) => ("نعومة الظلال", "تنعيم حواف الظلال لإعطاء إضاءة أكثر طبيعية."),
        ("shadow_soft_shadows", false) => ("Soft Shadows", "Softness and penumbra quality of shadow edges."),
        ("rt_directional_shadows", true) => ("ظلال الشمس بتتبع الأشعة", "جودة ظلال الشمس المحسوبة بتقنية تتبع الأشعة."),
        ("rt_directional_shadows", false) => ("RT Sun Shadows", "Quality of ray-traced directional sunlight shadows."),
        ("rt_local_shadows", true) => ("الظلال الموضعية بتتبع الأشعة", "جودة ظلال المصابيح القريبة المحسوبة بتتبع الأشعة."),
        ("rt_local_shadows", false) => ("RT Local Shadows", "Quality of ray-traced local light shadows."),
        ("rt_dynamic_shadows", true) => ("الظلال المتحركة بتتبع الأشعة", "تفعيل ظلال تتبع الأشعة للشخصيات والمركبات المتحركة."),
        ("rt_dynamic_shadows", false) => ("RT Dynamic Shadows", "Enable ray-traced shadows for moving characters and objects."),
        ("bvh_quality", true) => ("تفاصيل تتبع الأشعة", "مستوى تفاصيل الهندسة المستخدمة في حسابات تتبع الأشعة."),
        ("bvh_quality", false) => ("Ray Tracing Detail", "Geometric detail level included in ray-tracing structures."),
        ("volumetrics_quality", true) => ("الضباب والتأثيرات الحجمية", "جودة الضباب والغيوم وأشعة الشمس المتسللة في الجو."),
        ("volumetrics_quality", false) => ("Volumetrics", "Quality of volumetric fog, atmosphere, and light shafts."),
        ("volumetrics_lighting_quality", true) => ("إضاءة الضباب الحجمي", "دقة تفاعل مصادر الإضاءة مع الضباب والأجواء."),
        ("volumetrics_lighting_quality", false) => ("Volumetric Lighting", "Quality of lighting interactions within volumetric fog."),
        ("water_quality", true) => ("جودة المياه", "مستوى تفاصيل الأمواج والفيزياء والمظهر العام للمياه."),
        ("water_quality", false) => ("Water Quality", "Overall visual detail and simulation quality of water."),
        ("water_reflection_ssr", true) => ("انعكاسات المياه", "تفعيل انعكاسات الشاشة على أسطح المياه."),
        ("water_reflection_ssr", false) => ("Water Reflections", "Enable screen-space reflections on water surfaces."),
        ("particle_quality", true) => ("جودة الجزيئات", "كثافة ودقة الدخان والشرر والانفجارات والتأثيرات الجوية."),
        ("particle_quality", false) => ("Particle Quality", "Density and visual fidelity of smoke, sparks, and effects."),
        ("subsurface_scatter_quality", true) => ("تشتت الضوء تحت السطح", "واقعية مرور الضوء عبر البشرة وأوراق الأشجار."),
        ("subsurface_scatter_quality", false) => ("Subsurface Scattering", "Quality of light scattering through skin and foliage."),
        ("tessellation", true) => ("تفاصيل الأسطح (Tessellation)", "إضافة عمق هندسي إضافي للطرق والتضاريس والأسطح."),
        ("tessellation", false) => ("Tessellation", "Geometric surface detail on roads, terrain, and structures."),
        ("fur_display_quality", true) => ("جودة الفرو", "دقة تفاصيل الفرو والشعيرات الدقيقة."),
        ("fur_display_quality", false) => ("Fur Quality", "Visual quality of fur rendering."),
        ("hair_simulation_quality", true) => ("محاكاة الشعر", "جودة حركة وتفاصيل شعر الشخصيات."),
        ("hair_simulation_quality", false) => ("Hair Simulation", "Quality of dynamic hair rendering and physics."),
        ("decal_quality", true) => ("جودة الآثار والملصقات", "وضوح آثار الإطارات والرصاص والتفاصيل على الأسطح."),
        ("decal_quality", false) => ("Decal Quality", "Fidelity of surface decals such as tire marks and impacts."),
        ("tree_quality", true) => ("جودة الأشجار", "مستوى تفاصيل الأشجار وأوراق الشجر في العالم."),
        ("tree_quality", false) => ("Tree Quality", "Geometric and foliage detail of trees."),
        ("grass_lod", true) => ("كثافة ومسافة الأعشاب", "مدى وكثافة ظهور الأعشاب على المسافات المختلفة."),
        ("grass_lod", false) => ("Grass Detail", "Draw distance and density scale for grass."),
        ("motion_blur", true) => ("ضبابية الحركة", "تأثير ضبابي ناعم أثناء الحركة السريعة والقيادة."),
        ("motion_blur", false) => ("Motion Blur", "Toggle camera and movement motion blur."),
        ("film_grain", true) => ("تحبّب الصورة السينمائي", "إضافة طبقة تحبّب سينمائي خفيفة على الصورة."),
        ("film_grain", false) => ("Film Grain", "Toggle subtle cinematic film grain effect."),
        ("vignette", true) => ("تعتيم الحواف (Vignette)", "تعتيم خفيف في زوايا الشاشة لإبراز مركز المشهد."),
        ("vignette", false) => ("Vignette", "Toggle subtle edge darkening around the frame."),
        ("lens_flares", true) => ("توهّج العدسة", "تأثيرات انعكاس الأضواء الساطعة والشمس على العدسة."),
        ("lens_flares", false) => ("Lens Flares", "Toggle optical lens flare effects from bright lights and the sun."),
        ("vrs_enabled", true) => ("التظليل متغير المعدل (VRS)", "تفعيل التظليل متغير المعدل لتحسين الأداء في المناطق منخفضة التباين."),
        ("vrs_enabled", false) => ("Variable Rate Shading (VRS)", "Enable hardware variable rate shading to boost GPU performance."),
        _ => return None,
    })
}

fn is_unsigned_decimal(s: &str) -> bool {
    let mut saw_digit = false;
    let mut saw_dot = false;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'.' && !saw_dot {
            saw_dot = true;
        } else {
            return false;
        }
    }
    saw_digit
}

fn is_signed_decimal(s: &str) -> bool {
    let rest = s.strip_prefix(['+', '-']).unwrap_or(s);
    is_unsigned_decimal(rest)
}

fn aaa_choice_value(key: &str, raw: &str, arabic: bool) -> String {
    let low = raw.trim().to_ascii_lowercase();
    if arabic {
        match low.as_str() {
            "off" => return "إيقاف".to_owned(),
            "on" => return "تشغيل".to_owned(),
            "low" => return "منخفض".to_owned(),
            "medium" => return "متوسط".to_owned(),
            "high" => return "عالي".to_owned(),
            "ultra" => return "فائق".to_owned(),
            "custom" => return "مخصص".to_owned(),
            "special" => return "خاص".to_owned(),
            "full" => return "كامل".to_owned(),
            "1 level down" => return "مستوى أقل".to_owned(),
            "2 levels down" => return "مستويان أقل".to_owned(),
            "native" => return "أصلي".to_owned(),
            "ultra quality" => return "جودة فائقة".to_owned(),
            "quality" => return "جودة".to_owned(),
            "balanced" => return "متوازن".to_owned(),
            "performance" => return "أداء".to_owned(),
            "ultra performance" => return "أداء فائق".to_owned(),
            "windowed" => return "نافذة".to_owned(),
            "borderless" => return "بلا حدود".to_owned(),
            "boost" => return "معزّز".to_owned(),
            "auto" | "dlss where the card has it, else fsr" => return "تلقائي".to_owned(),
            "the display's own" | "the title's own" => return "افتراضي".to_owned(),
            "dlss" => return "DLSS".to_owned(),
            "fsr" => return "FSR".to_owned(),
            "dittosr" => return "DittoSR".to_owned(),
            "mvfg" => return "MVFG".to_owned(),
            "ditto" => return "Ditto".to_owned(),
            _ => {}
        }
        if let Some(num) = low.strip_suffix(" nits").or_else(|| low.strip_suffix("nits")) {
            let num = num.trim();
            if is_unsigned_decimal(num) {
                return format!("{num} شمعة");
            }
        }
        if matches!(key, "hdr_paper_white" | "hdr_peak_nits") && is_unsigned_decimal(&low) {
            return format!("{low} شمعة");
        }
        if let Some(num) = low.strip_suffix(" ev").or_else(|| low.strip_suffix("ev")) {
            let num = num.trim();
            if is_signed_decimal(num) {
                return format!("{num} EV");
            }
        }
        if key == "exposure" && is_signed_decimal(&low) {
            return format!("{low} EV");
        }
        if key == "sync_interval" {
            return match low.as_str() {
                "1" => "تشغيل (كامل)".to_owned(),
                "2" => "نصف المعدل".to_owned(),
                "3" => "ثلث المعدل".to_owned(),
                "4" => "ربع المعدل".to_owned(),
                _ => raw.to_owned(),
            };
        }
        if key == "frame_rate" && !low.is_empty() && low.chars().all(|c| c.is_ascii_digit()) {
            return format!("{low} إطار");
        }
        return raw.to_owned();
    }
    match low.as_str() {
        "off" => "Off".to_owned(),
        "on" => "On".to_owned(),
        "low" => "Low".to_owned(),
        "medium" => "Medium".to_owned(),
        "high" => "High".to_owned(),
        "ultra" => "Ultra".to_owned(),
        "custom" => "Custom".to_owned(),
        "special" => "Special".to_owned(),
        "full" => "Full".to_owned(),
        "1 level down" => "High (-1 Mip)".to_owned(),
        "2 levels down" => "Medium (-2 Mip)".to_owned(),
        "native" => "Native".to_owned(),
        "ultra quality" => "Ultra Quality".to_owned(),
        "quality" => "Quality".to_owned(),
        "balanced" => "Balanced".to_owned(),
        "performance" => "Performance".to_owned(),
        "ultra performance" => "Ultra Performance".to_owned(),
        "windowed" => "Windowed".to_owned(),
        "borderless" => "Borderless".to_owned(),
        "boost" => "On + Boost".to_owned(),
        "auto" | "dlss where the card has it, else fsr" => "Auto".to_owned(),
        "the display's own" | "the title's own" => "Default".to_owned(),
        "dlss" => "DLSS".to_owned(),
        "fsr" => "FSR".to_owned(),
        "dittosr" => "DittoSR".to_owned(),
        "mvfg" => "MVFG".to_owned(),
        "ditto" => "Ditto".to_owned(),
        _ => {
            if key == "sync_interval" {
                match low.as_str() {
                    "1" => "On (Full)".to_owned(),
                    "2" => "Half Refresh".to_owned(),
                    "3" => "Third Refresh".to_owned(),
                    "4" => "Quarter Refresh".to_owned(),
                    _ => raw.to_owned(),
                }
            } else if key == "frame_rate" && low.chars().all(|c| c.is_ascii_digit()) {
                format!("{low} FPS")
            } else {
                raw.to_owned()
            }
        }
    }
}

fn aaa_opt_value(opt: &super::Opt, pick: Option<usize>, arabic: bool) -> String {
    let default_word = if arabic { "افتراضي" } else { "Default" };
    match pick {
        Some(i) => aaa_choice_value(opt.def.key, opt.def.choices[i].text, arabic),
        None => {
            if let Some(ours) = opt.def.target.layer_default() {
                let v = aaa_choice_value(opt.def.key, ours, arabic);
                if v == default_word {
                    default_word.to_owned()
                } else {
                    format!("{default_word} ({v})")
                }
            } else if let Some(tv) = opt.title {
                let raw_num = opt.number(tv);
                let v = aaa_choice_value(opt.def.key, &raw_num, arabic);
                if v == default_word {
                    default_word.to_owned()
                } else {
                    format!("{default_word} ({v})")
                }
            } else {
                default_word.to_owned()
            }
        }
    }
}

fn aaa_when_note(when: When, arabic: bool) -> &'static str {
    match (when, arabic) {
        (When::Start(_), true) => "يتطلب إعادة تشغيل اللعبة",
        (When::Start(_), false) => "Requires restarting the game",
        (_, true) => "يُطبَّق فوراً",
        (_, false) => "Applies immediately",
    }
}

/// The legacy F10 debug layout (shown only under `LARP_F10_DEBUG=1`).
const LAYOUT: &[(&str, &[(&str, &[&str])])] = &[
    (
        "look.tab.display",
        &[
            ("look.section.output", &["*console", "+display_mode", "resolution", "frame_rate", "sync_interval"]),
            ("look.section.image", &["gamma", "exposure"]),
            ("look.section.hdr", &["hdr", "hdr_paper_white", "hdr_peak_nits"]),
            ("look.section.effects", &["vignette", "film_grain", "lens_flares"]),
            ("look.section.fov", &["fov_third_on_foot", "fov_third_vehicle", "fov_first_on_foot", "fov_first_vehicle"]),
            ("look.section.language", &["language"]),
            ("look.section.weather", &["weather_fix"]),
            ("look.section.output", &["+stretch"]),
            ("look.section.menu", &["*style", "*see", "*text", "*export", "*import", "*recommend", "*restart"]),
        ],
    ),
    (
        "look.tab.controls",
        &[
            ("look.section.mouse", &["+sensitivity", "+invert_y", "+wheel_invert"]),
            ("look.section.camera", &["first_person", "+vehicle_auto_center"]),
            ("look.section.vehicle", &["*keyboard_driving"]),
            ("look.section.pad", &["+controls", "+prompts", "+ds_triggers", "+ds_trigger_strength", "+ds_lightbar", "+ds_haptics", "+haptics_gain"]),
        ],
    ),
    (
        "look.tab.hud",
        &[
            ("look.section.indicators", &["+advisor"]),
            (
                "look.section.panels",
                &["+panel_shown", "+perf_overlay", "+panel_corner", "+panel_scale", "+panel_opacity", "+panel_color"],
            ),
            ("look.section.panel_small", &["+panel_small_detail"]),
        ],
    ),
    (
        "look.tab.memory",
        &[("look.section.memory", &["+stream_budget", "+card_budget", "*heap", "nvapi_cvv"])],
    ),
    (
        "look.tab.upscaling",
        &[
            ("look.section.upscaler", &["upscaler", "scaling_mode", "upscaler_mode", "ray_reconstruction", "upscaler_sharpening"]),
            ("look.section.detail", &["taa", "texture_detail", "+graphics_preset"]),
        ],
    ),
    (
        "look.tab.frames",
        &[
            ("look.section.generation", &["frame_generation", "frame_generator", "+fg_backend"]),
            ("look.section.compat", &["+mfg_unlocker"]),
            ("look.section.latency", &["reflex", "antilag2"]),
            ("look.section.blur", &["motion_blur", "motion_blur_limit", "motion_blur_scale"]),
        ],
    ),
];

/// The untested options' tabs, by their keys.
const UNTESTED_TABS: [&str; 4] = ["look.tab.quality", "look.tab.shadows", "look.tab.textures", "look.tab.water"];

fn untested_tab(key: &str) -> usize {
    if key.contains("shadow") || key.starts_with("rt_") {
        1
    } else if key.starts_with("water") || key.starts_with("volumetrics") {
        3
    } else if key.starts_with("tex_")
        || key.contains("lod")
        || key.contains("texture")
        || key.contains("mip")
        || key.contains("cull")
        || key.contains("decoration")
        || key == "object_detail_distance"
    {
        2
    } else {
        0
    }
}

fn active_vendor() -> larp_gpu::hwinfo::Vendor {
    larp_gpu::detected_vendor().unwrap_or_else(|| super::recommend::hardware().vendor)
}

/// Whether we are rendering the clean in-tab AAA PC Graphics layout (default
/// for all normal gameplay, AND whenever hosted inside GTA VI's native
/// Settings -> Graphics tab even if `LARP_F10_DEBUG=1`).
fn is_aaa_mode(s: &State) -> bool {
    !menu::f10_debug_enabled() || s.menu.in_tab
}

/// The tabs for the active mode: single-list AAA PC Graphics tab by default
/// (or while hosted in GTA VI's native Settings tab), or the legacy full
/// multi-tab debug layout when opened via F10 under `LARP_F10_DEBUG=1`.
fn tabs(s: &State) -> Vec<Tab> {
    let f10_debug = !is_aaa_mode(s);
    let vendor = if f10_debug {
        larp_gpu::hwinfo::Vendor::Other
    } else {
        active_vendor()
    };
    tabs_for(s, f10_debug, vendor)
}

fn tabs_for(s: &State, f10_debug: bool, vendor: larp_gpu::hwinfo::Vendor) -> Vec<Tab> {
    let find = |key: &str| s.opts.iter().position(|o| o.def.key == key);
    if !f10_debug {
        let mut tabs: Vec<Tab> = AAA_TABS
            .iter()
            .map(|(tab_name, tab_sections)| {
                let mut sections: Vec<Section> = tab_sections
                    .iter()
                    .map(|(title, keys)| Section {
                        title,
                        items: keys
                            .iter()
                            .filter_map(|&k| {
                                if k == "antilag2" && vendor != larp_gpu::hwinfo::Vendor::Amd {
                                    return None;
                                }
                                if k == "reflex" && vendor != larp_gpu::hwinfo::Vendor::Nvidia {
                                    return None;
                                }
                                if k == "*recommend" {
                                    return Some(Item::Recommend);
                                }
                                if let Some(key) = k.strip_prefix('+') {
                                    return super::extra::start(key).map(Item::Start);
                                }
                                find(k).map(Item::Opt)
                            })
                            .collect(),
                    })
                    .collect();
                sections.retain(|sec| !sec.items.is_empty());
                Tab { name: tab_name, sections }
            })
            .collect();
        tabs.retain(|t| !t.sections.is_empty());
        return tabs;
    }

    let mut placed = vec![false; s.opts.len()];
    let mut tabs: Vec<Tab> = LAYOUT
        .iter()
        .map(|(name, sections)| Tab {
            name,
            sections: sections
                .iter()
                .map(|(title, keys)| Section {
                    title,
                    items: keys
                        .iter()
                        .filter_map(|&k| {
                            if k == "*style" {
                                return Some(Item::Style);
                            }
                            if k == "*see" {
                                return Some(Item::See);
                            }
                            if k == "*text" {
                                return Some(Item::Text);
                            }
                            if k == "*heap" {
                                return Some(Item::Heap);
                            }
                            if k == "*recommend" {
                                return Some(Item::Recommend);
                            }
                            if k == "*restart" {
                                return Some(Item::Restart);
                            }
                            if k == "*export" {
                                return Some(Item::Export);
                            }
                            if k == "*import" {
                                return Some(Item::Import);
                            }
                            if k == "*keyboard_driving" {
                                return Some(Item::KeyboardDriving);
                            }
                            if let Some(key) = k.strip_prefix('+') {
                                return super::extra::start(key).map(Item::Start);
                            }
                            if k == "*console" {
                                return Some(Item::Console);
                            }
                            let o = find(k).filter(|&o| s.opts[o].def.page == Page::Picture)?;
                            placed[o] = true;
                            Some(Item::Opt(o))
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();
    // Tested options this layout does not name: under "Other" in the first tab.
    let other: Vec<Item> = (0..s.opts.len())
        .filter(|&o| !placed[o] && s.opts[o].def.page == Page::Picture)
        .map(Item::Opt)
        .collect();
    tabs[0].sections.push(Section { title: "look.section.other", items: other });
    let mut untested: Vec<Vec<Item>> = vec![Vec::new(); UNTESTED_TABS.len()];
    for (o, opt) in s.opts.iter().enumerate() {
        if opt.def.page == Page::Untested {
            untested[untested_tab(opt.def.key)].push(Item::Opt(o));
        }
    }
    for (name, items) in UNTESTED_TABS.iter().zip(untested) {
        tabs.push(Tab { name, sections: vec![Section { title: "look.section.untested", items }] });
    }
    for t in &mut tabs {
        t.sections.retain(|s| !s.items.is_empty());
    }
    tabs.retain(|t| !t.sections.is_empty());
    tabs
}

fn rows(tab: &Tab) -> Vec<Item> {
    tab.sections.iter().flat_map(|s| s.items.iter().copied()).collect()
}

fn t(key: &str) -> &str {
    larp_core::i18n::text(key)
}

/// The new look's share of a press: `act`, the actions pressed or repeating.
/// How many values a row has and the index of the one it has, in the order
/// the help lists them; none for a row whose value is not chosen here.
fn values_of(s: &State, item: &Item) -> Option<(usize, usize)> {
    match *item {
        Item::Opt(o) if s.opts[o].env.is_none() => Some((s.opts[o].def.choices.len() + 1, menu::index(s.opts[o].wanted))),
        Item::Style => Some((2, usize::from(menu::classic(s)))),
        Item::Text => Some((TEXTS.len(), TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0))),
        Item::Heap => {
            let now = super::extra::asked().or(super::extra::heap().flatten());
            Some((super::extra::HEAPS.len(), super::extra::HEAPS.iter().position(|&mb| Some(mb) == now).unwrap_or(0)))
        }
        Item::Start(i) if !super::extra::fixed(i) => Some((super::extra::STARTS[i].values.len(), super::extra::current(s, i))),
        Item::See => Some((menu::SEES.len(), menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(0))),
        Item::Console if !menu::console_fixed() => Some((2, usize::from(menu::series_s(s)))),
        Item::KeyboardDriving => Some((2, usize::from(mouse::keyboard_driving_wanted()))),
        _ => None,
    }
}

/// The row given its value `to`, an index as [`values_of`] counts.
fn set_to(s: &mut State, item: Item, to: usize) {
    match item {
        Item::Opt(o) => {
            if menu::index(s.opts[o].wanted) != to {
                menu::change(s, o, menu::pick(to));
            }
        }
        Item::Style => {
            if (to == 1) != menu::classic(s) {
                menu::switch_style(s);
            }
        }
        Item::Text => menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0)),
        Item::Heap => {
            let mb = super::extra::HEAPS[to];
            let now = super::extra::asked().or(super::extra::heap().flatten());
            if Some(mb) != now && !super::extra::set_heap(mb) {
                s.menu.note = Some(t("look.heap.refused").to_owned());
            }
        }
        Item::Start(i) => {
            if super::extra::current(s, i) != to {
                super::extra::set(s, i, to);
            }
        }
        Item::See => menu::set_see(s, menu::SEES[to]),
        Item::Console => {
            if (to == 1) != menu::series_s(s) {
                menu::switch_console(s);
            }
        }
        Item::KeyboardDriving => menu::set_keyboard_driving(s, to != 0),
        Item::Restart | Item::Export | Item::Import | Item::Recommend => {}
    }
}

/// The new look's share of a press: `act`, the actions pressed or repeating.
pub(super) fn act_on(s: &mut State, act: u32) {
    // Classic GTA V PC Restart Confirmation Modal: takes every press while shown.
    if let Some(choice) = s.menu.look.restart_confirm {
        let arabic = (s.menu.restart_modal_only || is_aaa_mode(s)) && is_arabic_menu();
        let move_next = if arabic { act & (LEFT | DOWN) != 0 } else { act & (RIGHT | DOWN) != 0 };
        let move_prev = if arabic { act & (RIGHT | UP) != 0 } else { act & (LEFT | UP) != 0 };
        if move_prev {
            s.menu.note = None;
            s.menu.look.restart_confirm = Some(choice.prev());
        } else if move_next {
            s.menu.note = None;
            s.menu.look.restart_confirm = Some(choice.next());
        } else if act & CONFIRM != 0 {
            match choice {
                RestartChoice::RestartNow => {
                    menu::flush_settings_file(s);
                    if trigger_restart() {
                        s.menu.restart_snapshot = None;
                        menu::close(s);
                    } else {
                        s.menu.note = Some(if arabic {
                            "تعذّر إعادة التشغيل تلقائياً. يُرجى إعادة التشغيل يدوياً.".to_owned()
                        } else {
                            "Automatic restart failed. Please restart the game manually.".to_owned()
                        });
                    }
                }
                RestartChoice::RestartLater => {
                    s.menu.restart_snapshot = None;
                    menu::close(s);
                }
                RestartChoice::DiscardChanges => {
                    menu::discard_pending_restart_changes(s);
                    menu::close(s);
                }
            }
        } else if act & BACK != 0 {
            // Back/Esc safely preserves saved changes ("Restart Later") and closes cleanly.
            s.menu.restart_snapshot = None;
            menu::close(s);
        }
        return;
    }
    if s.menu.restart_modal_only {
        menu::close(s);
        return;
    }
    let tabs = tabs(s);
    if tabs.is_empty() {
        if act & BACK != 0 {
            menu::close(s);
        }
        return;
    }
    let n = tabs.len();
    s.menu.look.row.resize(n, 0);
    s.menu.look.tab = s.menu.look.tab.min(n - 1);
    let tab = s.menu.look.tab;
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row[tab].min(list.len().saturating_sub(1));
    let armed = s.menu.note.as_deref() == Some(t("look.restart.again"));
    s.menu.note = None;
    // Reset the tab? Yes or no, nothing else.
    if s.menu.look.ask_reset {
        if act & CONFIRM != 0 {
            for item in &list {
                if let Item::Opt(o) = *item
                    && s.opts[o].env.is_none()
                {
                    menu::change(s, o, None);
                }
            }
            s.menu.look.ask_reset = false;
        } else if act & BACK != 0 {
            s.menu.look.ask_reset = false;
        }
        return;
    }
    // Choosing from the row's list: up and down move, Enter takes, back leaves.
    if let Some(k) = s.menu.look.choosing {
        let Some((n, _)) = list.get(at).and_then(|i| values_of(s, i)) else {
            s.menu.look.choosing = None;
            return;
        };
        if act & UP != 0 {
            s.menu.look.choosing = Some((k + n - 1) % n);
        } else if act & DOWN != 0 {
            s.menu.look.choosing = Some((k + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.look.choosing = None;
            set_to(s, list[at], k);
        } else if act & BACK != 0 {
            s.menu.look.choosing = None;
        }
        return;
    }
    if act & UP != 0 {
        if !list.is_empty() {
            s.menu.look.row[tab] = (at + list.len() - 1) % list.len();
        }
    } else if act & DOWN != 0 {
        if !list.is_empty() {
            s.menu.look.row[tab] = (at + 1) % list.len();
        }
    } else if act & PREV_PAGE != 0 {
        s.menu.look.tab = (tab + n - 1) % n;
    } else if act & NEXT_PAGE != 0 {
        s.menu.look.tab = (tab + 1) % n;
    } else if act & RESET_ALL != 0 {
        s.menu.look.ask_reset = true;
    } else if act & CONFIRM != 0
        && let Some((n, now)) = list.get(at).and_then(|i| values_of(s, i))
        && n > 2
    {
        s.menu.look.choosing = Some(now);
    } else if act & (LEFT | RIGHT | CONFIRM | RESET) != 0 {
        let back = act & LEFT != 0;
        match list.get(at) {
            Some(Item::Export) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::export(s));
                }
            }
            Some(Item::Import) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::start_import(s));
                }
            }
            Some(Item::Recommend) => {
                if act & CONFIRM != 0 {
                    super::recommend::open(s, false);
                }
            }
            Some(Item::Restart) => {
                if act & CONFIRM != 0 {
                    if !armed {
                        s.menu.note = Some(t("look.restart.again").to_owned());
                    } else if !super::extra::restart() {
                        s.menu.note = Some(t("look.restart.failed").to_owned());
                    }
                }
            }
            Some(Item::Style) => {
                if act & RESET == 0 || menu::classic(s) {
                    menu::switch_style(s);
                }
            }
            Some(Item::Text) => {
                let now = TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0);
                let n = TEXTS.len();
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0));
            }
            Some(Item::Heap) => {
                if act & RESET == 0 {
                    let now = super::extra::asked().or(super::extra::heap().flatten());
                    let to = match now {
                        Some(1024) if !back => 2048,
                        Some(2048) if back => 1024,
                        Some(mb @ (1024 | 2048)) => mb,
                        _ => if back { 2048 } else { 1024 },
                    };
                    if Some(to) != now && !super::extra::set_heap(to) {
                        s.menu.note = Some(t("look.heap.refused").to_owned());
                    }
                }
            }
            Some(&Item::Start(i)) if super::extra::STARTS[i].key == "graphics_preset" => {
                if act & CONFIRM != 0 {
                    super::extra::toggle_performance_preset(s);
                } else if act & RIGHT != 0 {
                    super::extra::apply_performance_preset(s);
                } else if act & (RESET | LEFT) != 0 {
                    super::extra::restore_performance_preset(s);
                }
            }
            Some(&Item::Start(i)) if super::extra::fixed(i) => {
                s.menu.note = Some(if is_aaa_mode(s) {
                    if is_arabic_menu() {
                        "هذا الإعداد مثبّت من ملف الإطلاق.".to_owned()
                    } else {
                        "Locked by launch configuration.".to_owned()
                    }
                } else {
                    t("look.start.fixed").to_owned()
                });
            }
            Some(&Item::Start(i)) => {
                let n = super::extra::STARTS[i].values.len();
                let now = super::extra::current(s, i);
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                super::extra::set(s, i, to);
            }
            Some(Item::See) => {
                let now = menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(2);
                let count = menu::SEES.len();
                let to = if act & RESET != 0 {
                    menu::SEE_DEFAULT
                } else {
                    menu::SEES[if back { (now + count - 1) % count } else { (now + 1) % count }]
                };
                menu::set_see(s, to);
            }
            Some(Item::Console) if menu::console_fixed() => {
                s.menu.note = Some(t("look.console.cli").to_owned());
            }
            Some(Item::Console) => {
                if act & RESET == 0 || menu::series_s(s) {
                    menu::switch_console(s);
                }
            }
            Some(Item::KeyboardDriving) => {
                let now = usize::from(mouse::keyboard_driving_wanted());
                let to = if act & RESET != 0 { 0 } else { 1 - now };
                if to != now {
                    menu::set_keyboard_driving(s, to != 0);
                }
            }
            Some(&Item::Opt(o)) => match s.opts[o].env_var() {
                Some(var) => {
                    s.menu.note = Some(if is_aaa_mode(s) {
                        if is_arabic_menu() {
                            "هذا الإعداد مثبّت من ملف الإطلاق.".to_owned()
                        } else {
                            "Locked by launch configuration.".to_owned()
                        }
                    } else {
                        larp_core::i18n::format("menu.note.fixed_by_env", &[&var])
                    });
                }
                None if act & RESET != 0 => menu::change(s, o, None),
                None => {
                    let count = s.opts[o].def.choices.len() + 1;
                    let now = menu::index(s.opts[o].wanted);
                    let next = if back { (now + count - 1) % count } else { (now + 1) % count };
                    menu::change(s, o, menu::pick(next));
                }
            },
            None => {}
        }
    } else if act & BACK != 0 {
        if menu::has_pending_restart_changes_in(s) {
            s.menu.look.restart_confirm = Some(RestartChoice::RestartNow);
        } else {
            s.menu.restart_snapshot = None;
            menu::close(s);
        }
    }
}

/// A row's control at the right of the list.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Control {
    /// Off or on, as a switch.
    Switch(bool),
    /// One of a list: the value, its place ("2 / 5") and both arrows.
    Choice,
}

/// A line of the list as it is laid out.
#[derive(Clone)]
enum Line {
    Heading(String),
    Row { label: String, value: String, values: Vec<String>, control: Control, dim: bool, pending: bool },
}

const LIST_TOP: f32 = 171.0;
const LIST_BOTTOM: f32 = 850.0;

#[derive(Clone)]
struct ListLayout {
    bounds: Vec<(f32, f32)>,
    scroll: f32,
}

impl ListLayout {
    fn new(lines: &[Line], picked: usize, previous: f32) -> Self {
        Self::new_with(lines, picked, previous, LIST_TOP, LIST_BOTTOM, 68.0, 30.0)
    }

    fn new_with(
        lines: &[Line],
        picked: usize,
        previous: f32,
        list_top: f32,
        list_bottom: f32,
        row_h: f32,
        heading_gap: f32,
    ) -> Self {
        let mut y = list_top;
        let mut bounds = Vec::with_capacity(lines.len());
        for (i, line) in lines.iter().enumerate() {
            if i > 0 && matches!(line, Line::Heading(_)) {
                y += heading_gap;
            }
            bounds.push((y, y + row_h));
            y += row_h;
        }
        let mut scroll = previous.clamp(0.0, (y - list_bottom).max(0.0));
        if let Some(&(start, end)) = bounds.get(picked) {
            // Keep a section heading with its first row when scrolling back up.
            let start = if picked > 0 && matches!(lines[picked - 1], Line::Heading(_)) {
                bounds[picked - 1].0
            } else {
                start
            };
            scroll = scroll.clamp(end - list_bottom, start - list_top);
        }
        Self { bounds, scroll }
    }
}

/// What the picture shows, read from the state under its lock, so that the
/// painting (at the present) needs nothing of it.
#[derive(Clone)]
struct View {
    chinese: bool,
    arabic: bool,
    aaa_theme: bool,
    in_tab: bool,
    restart_modal_only: bool,
    restart_confirm: Option<RestartChoice>,
    title: String,
    tabs: Vec<String>,
    tab: usize,
    lines: Vec<Line>,
    layout: ListLayout,
    picked: usize,
    help_title: String,
    help_text: String,
    options: Vec<(String, bool)>,
    /// The option the cursor is on while a value is chosen from the list.
    pub(super) choosing: Option<usize>,
    notes: Vec<String>,
    foot_note: Option<String>,
    pad: bool,
    ask_reset: bool,
    see: u8,
    /// The text's own scale (letters and button prompts, not the layout).
    text: f32,
    words: Words,
}

#[derive(Clone)]
struct RestartModalWords {
    title: String,
    body: String,
    buttons: [String; 3],
    hint_confirm: String,
    hint_cancel: String,
}

/// The look's own words in the language shown.
#[derive(Clone)]
struct Words {
    options: String,
    buttons: [(String, char); 5],
    reset_title: String,
    reset_text: String,
    yes: String,
    no: String,
    restart_modal: RestartModalWords,
}

fn restart_modal_words(arabic: bool) -> RestartModalWords {
    if arabic {
        RestartModalWords {
            title: "يلزم إعادة التشغيل".to_owned(),
            body: "ستُطبَّق التغييرات بعد إعادة تشغيل اللعبة. هل تريد إعادة التشغيل الآن؟".to_owned(),
            buttons: [
                "إعادة التشغيل الآن".to_owned(),
                "لاحقاً".to_owned(),
                "تجاهل التغييرات".to_owned(),
            ],
            hint_confirm: "تأكيد".to_owned(),
            hint_cancel: "لاحقاً".to_owned(),
        }
    } else {
        RestartModalWords {
            title: "RESTART REQUIRED".to_owned(),
            body: "Changes will take effect after restarting the game. Restart now?".to_owned(),
            buttons: [
                "Restart Now".to_owned(),
                "Restart Later".to_owned(),
                "Discard Changes".to_owned(),
            ],
            hint_confirm: "CONFIRM".to_owned(),
            hint_cancel: "RESTART LATER".to_owned(),
        }
    }
}

fn restart_only_view(s: &State) -> View {
    let arabic = is_arabic_menu();
    let chinese = !arabic && larp_core::i18n::language().starts_with("zh");
    View {
        chinese,
        arabic,
        aaa_theme: true,
        in_tab: false,
        restart_modal_only: true,
        restart_confirm: s.menu.look.restart_confirm.or(Some(RestartChoice::RestartNow)),
        title: String::new(),
        tabs: Vec::new(),
        tab: 0,
        lines: Vec::new(),
        layout: ListLayout { bounds: Vec::new(), scroll: 0.0 },
        picked: 0,
        help_title: String::new(),
        help_text: String::new(),
        options: Vec::new(),
        choosing: None,
        notes: Vec::new(),
        foot_note: s.menu.note.clone(),
        pad: s.menu.look.pad,
        ask_reset: false,
        see: 0,
        text: text_size(s).2,
        words: Words {
            options: String::new(),
            buttons: [
                (String::new(), 'Y'),
                (String::new(), 'X'),
                (String::new(), 'T'),
                (String::new(), 'A'),
                (String::new(), 'B'),
            ],
            reset_title: String::new(),
            reset_text: String::new(),
            yes: String::new(),
            no: String::new(),
            restart_modal: restart_modal_words(arabic),
        },
    }
}

fn upper(text: &str, chinese: bool) -> String {
    if chinese { text.to_owned() } else { text.to_uppercase() }
}

/// The sizes of the new look's text: kept value, message key, scale (as Darner's).
const TEXTS: [(&str, &str, f32); 4] =
    [("small", "look.text.small", 1.0), ("medium", "look.text.medium", 1.12), ("large", "look.text.large", 1.25), ("xlarge", "look.text.xlarge", 1.4)];

fn text_size(s: &State) -> (&'static str, &'static str, f32) {
    let kept = menu::value(s, "text");
    TEXTS.iter().copied().find(|t| Some(t.0) == kept.as_deref()).unwrap_or(TEXTS[0])
}

/// The text size kept in the menu's file, by its name (`small` when none).
pub(super) fn text_name(s: &State) -> &'static str {
    text_size(s).0
}

/// The names of the text sizes, the default first.
pub(super) fn text_names() -> Vec<&'static str> {
    TEXTS.iter().map(|t| t.0).collect()
}

fn heap_name(mb: Option<u32>) -> String {
    match mb {
        Some(mb) => format!("{mb} MiB"),
        None => format!("512 MiB ({})", t("look.heap.driver_default")),
    }
}

fn console_name(series_s: bool) -> &'static str {
    if series_s { "Xbox Series S" } else { "Xbox Series X" }
}

fn view(s: &mut State) -> View {
    if s.menu.restart_modal_only {
        return restart_only_view(s);
    }
    let aaa_mode = is_aaa_mode(s);
    let arabic = aaa_mode && is_arabic_menu();
    let chinese = !arabic && larp_core::i18n::language().starts_with("zh");
    let tabs = tabs(s);
    let tab = s.menu.look.tab.min(tabs.len() - 1);
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row.get(tab).copied().unwrap_or(0).min(list.len().saturating_sub(1));
    let style_words = [t("look.menu_style.new").to_owned(), t("look.menu_style.classic").to_owned()];
    let console_words = [console_name(false).to_owned(), console_name(true).to_owned()];
    let mut lines = Vec::new();
    let mut picked = 0;
    let mut n = 0;
    let mut pending_any = false;
    for section in &tabs[tab].sections {
        let heading = if aaa_mode {
            let text = aaa_section_title(section.title, arabic);
            if arabic { text.to_owned() } else { upper(text, chinese) }
        } else {
            upper(t(section.title), chinese)
        };
        lines.push(Line::Heading(heading));
        for item in &section.items {
            if n == at {
                picked = lines.len();
            }
            n += 1;
            lines.push(match *item {
                Item::Style => Line::Row {
                    label: t("look.menu_style.label").to_owned(),
                    value: style_words[usize::from(menu::classic(s))].clone(),
                    values: style_words.to_vec(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Export => Line::Row {
                    label: t("look.share.export.label").to_owned(),
                    value: t("look.share.export.value").to_owned(),
                    values: vec![t("look.share.export.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Import => Line::Row {
                    label: t("look.share.import.label").to_owned(),
                    value: t("look.share.import.value").to_owned(),
                    values: vec![t("look.share.import.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Recommend => {
                    let (label, val) = if aaa_mode {
                        let lbl = aaa_option_copy("*recommend", arabic).map_or("Auto-Detect Recommended", |(l, _)| l);
                        let v = if arabic { "تطبيق" } else { "Apply" };
                        (lbl.to_owned(), v.to_owned())
                    } else {
                        (t("recommend.row.label").to_owned(), t("recommend.row.value").to_owned())
                    };
                    Line::Row {
                        label,
                        value: val.clone(),
                        values: vec![val],
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                    }
                }
                Item::Restart => Line::Row {
                    label: t("look.restart.label").to_owned(),
                    value: t("look.restart.value").to_owned(),
                    values: vec![t("look.restart.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::KeyboardDriving => {
                    let on = mouse::keyboard_driving_wanted();
                    // (Never pending a restart: it applies at once, or this build does not have it.)
                    Line::Row {
                        label: t("controls.keyboard_driving.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: false,
                        pending: false,
                    }
                }
                Item::Text => Line::Row {
                    label: t("look.text.label").to_owned(),
                    value: t(text_size(s).1).to_owned(),
                    values: TEXTS.iter().map(|x| t(x.1).to_owned()).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Heap => {
                    let read = super::extra::heap();
                    let pending = super::extra::asked().is_some_and(|a| Some(Some(a)) != read);
                    pending_any |= pending;
                    let shown = super::extra::asked().map(Some).or(read);
                    Line::Row {
                        label: t("look.heap.label").to_owned(),
                        value: shown.map_or_else(|| t("look.heap.unknown").to_owned(), heap_name),
                        values: super::extra::HEAPS.iter().map(|&mb| heap_name(Some(mb))).collect(),
                        control: Control::Choice,
                        dim: read.is_none(),
                        pending,
                    }
                }
                Item::Start(i) => {
                    let o = &super::extra::STARTS[i];
                    let at = super::extra::current(s, i);
                    let fixed = super::extra::fixed(i);
                    let values: Vec<String> = if aaa_mode {
                        o.values.iter().map(|v| aaa_choice_value(o.key, v.0, arabic)).collect()
                    } else {
                        o.values.iter().map(|v| super::extra::name(v.1).to_owned()).collect()
                    };
                    let off_on = o.values.len() == 2 && o.values.iter().all(|v| v.1.starts_with("menu.choice.o"));
                    let label = if aaa_mode {
                        aaa_option_copy(o.key, arabic)
                            .map_or_else(|| t(&format!("look.start.{}.label", o.key)).to_owned(), |(l, _)| l.to_owned())
                    } else {
                        t(&format!("look.start.{}.label", o.key)).to_owned()
                    };
                    Line::Row {
                        label,
                        value: values[at].clone(),
                        control: if !aaa_mode && off_on {
                            Control::Switch(o.values[at].0 == "1")
                        } else {
                            Control::Choice
                        },
                        values,
                        dim: fixed,
                        pending: false,
                    }
                }
                Item::See => Line::Row {
                    label: t("look.see.label").to_owned(),
                    value: format!("{} %", menu::see(s)),
                    values: menu::SEES.iter().map(|v| format!("{v} %")).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Console => {
                    let chosen = menu::series_s(s);
                    let running = crate::console::current() == crate::console::Console::SeriesS;
                    let pending = !menu::console_fixed() && chosen != running;
                    pending_any |= pending;
                    Line::Row {
                        label: t("look.console.label").to_owned(),
                        value: console_words[usize::from(chosen)].clone(),
                        values: console_words.to_vec(),
                        control: Control::Choice,
                        dim: menu::console_fixed(),
                        pending,
                    }
                }
                Item::Opt(o) => {
                    let opt = &s.opts[o];
                    let label = if aaa_mode {
                        aaa_option_copy(opt.def.key, arabic)
                            .map_or_else(|| menu::setting_label(opt.def).to_owned(), |(l, _)| l.to_owned())
                    } else {
                        menu::setting_label(opt.def).to_owned()
                    };
                    match &opt.env {
                        Some((_, text, _)) => {
                            let shown = if aaa_mode {
                                aaa_choice_value(opt.def.key, text, arabic)
                            } else {
                                text.clone()
                            };
                            Line::Row {
                                label,
                                value: shown.clone(),
                                values: vec![shown],
                                control: Control::Choice,
                                dim: true,
                                pending: false,
                            }
                        }
                        None => {
                            let values: Vec<String> = if aaa_mode {
                                std::iter::once(aaa_opt_value(opt, None, arabic))
                                    .chain((0..opt.def.choices.len()).map(|i| aaa_opt_value(opt, Some(i), arabic)))
                                    .collect()
                            } else {
                                std::iter::once(opt.display_text(None))
                                    .chain((0..opt.def.choices.len()).map(|i| opt.display_text(Some(i))))
                                    .collect()
                            };
                            let texts: Vec<&str> = opt.def.choices.iter().map(|c| c.text).collect();
                            let control = if aaa_mode {
                                Control::Choice
                            } else {
                                match opt.wanted {
                                    Some(i) if texts == ["off", "on"] => Control::Switch(i == 1),
                                    _ => Control::Choice,
                                }
                            };
                            let pending = opt.wanted != opt.running && matches!(opt.when(s.live), When::Start(_));
                            pending_any |= pending;
                            let values: Vec<String> = values.into_iter().enumerate().map(|(j, v)| with_size(s, opt, j.checked_sub(1), v)).collect();
                            let raw_value = if aaa_mode {
                                aaa_opt_value(opt, opt.wanted, arabic)
                            } else {
                                opt.display_text(opt.wanted)
                            };
                            let value = with_size(s, opt, opt.wanted, raw_value);
                            Line::Row { label, value, values, control, dim: unused(s, opt), pending }
                        }
                    }
                }
            });
        }
    }
    let (help_title, help_text, options, mut notes) = match list.get(at) {
        Some(Item::Style) => (
            t("look.menu_style.label").to_owned(),
            t("look.menu_style.about").to_owned(),
            vec![(style_words[0].clone(), !menu::classic(s)), (style_words[1].clone(), menu::classic(s))],
            Vec::new(),
        ),
        Some(Item::Export) => (
            t("look.share.export.label").to_owned(),
            larp_core::i18n::format("look.share.export.about", &[&super::share::FILE_NAME]),
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Import) => (
            t("look.share.import.label").to_owned(),
            t("look.share.import.about").to_owned(),
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Recommend) => {
            if aaa_mode {
                let (lbl, desc) = aaa_option_copy("*recommend", arabic)
                    .unwrap_or(("Auto-Detect Recommended", "Automatically configure balanced graphics settings."));
                (lbl.to_owned(), desc.to_owned(), Vec::new(), Vec::new())
            } else {
                (t("recommend.row.label").to_owned(), t("recommend.row.about").to_owned(), Vec::new(), Vec::new())
            }
        }
        Some(Item::Restart) => (
            t("look.restart.label").to_owned(),
            t("look.restart.about").to_owned(),
            Vec::new(),
            Vec::new(),
        ),
        Some(Item::KeyboardDriving) => (
            t("controls.keyboard_driving.label").to_owned(),
            t("controls.about.keyboard_driving").to_owned(),
            vec![
                (t("menu.choice.off").to_owned(), !mouse::keyboard_driving_wanted()),
                (t("menu.choice.on").to_owned(), mouse::keyboard_driving_wanted()),
            ],
            Vec::new(),
        ),
        Some(Item::Text) => (
            t("look.text.label").to_owned(),
            t("look.text.about").to_owned(),
            TEXTS.iter().map(|x| (t(x.1).to_owned(), x.0 == text_size(s).0)).collect(),
            Vec::new(),
        ),
        Some(Item::Heap) => {
            let read = super::extra::heap();
            let mut notes = vec![t("look.heap.admin").to_owned()];
            if read.is_none() {
                notes.push(t("look.heap.unknown").to_owned());
            }
            if let Some(a) = super::extra::asked() {
                notes.push(format!("\t{}", larp_core::i18n::format("look.heap.asked", &[&heap_name(Some(a))])));
            }
            (
                t("look.heap.label").to_owned(),
                t("look.heap.about").to_owned(),
                super::extra::HEAPS.iter().map(|&mb| (heap_name(Some(mb)), read == Some(Some(mb)))).collect(),
                notes,
            )
        }
        Some(&Item::Start(i)) => {
            let o = &super::extra::STARTS[i];
            let at = super::extra::current(s, i);
            let mut notes = if matches!(
                o.key,
                "display_mode"
                    | "graphics_preset"
                    | "ds_trigger_strength"
                    | "ds_lightbar"
                    | "haptics_gain"
                    | "sensitivity"
                    | "invert_y"
                    | "wheel_invert"
            ) || o.key.starts_with("panel_")
                || (o.key == "ds_haptics" && crate::modules::gameinput::dualsense_haptics_live())
                || (o.key == "vehicle_auto_center" && crate::vehicle::auto_center_hook_active())
            {
                if aaa_mode {
                    vec![aaa_when_note(When::Now, arabic).to_owned()]
                } else {
                    Vec::new()
                }
            } else {
                vec![if aaa_mode {
                    aaa_when_note(When::Start(""), arabic).to_owned()
                } else {
                    t("look.console.next").to_owned()
                }]
            };
            if super::extra::fixed(i) && !aaa_mode {
                notes.push(larp_core::i18n::format("look.start.fixed_by", &[&o.first.unwrap_or("")]));
            }
            let (lbl, desc) = if aaa_mode {
                aaa_option_copy(o.key, arabic).map_or_else(
                    || (t(&format!("look.start.{}.label", o.key)).to_owned(), t(&format!("look.start.{}.about", o.key)).to_owned()),
                    |(l, d)| (l.to_owned(), d.to_owned()),
                )
            } else {
                (t(&format!("look.start.{}.label", o.key)).to_owned(), t(&format!("look.start.{}.about", o.key)).to_owned())
            };
            let opts = if aaa_mode {
                o.values.iter().enumerate().map(|(j, v)| (aaa_choice_value(o.key, v.0, arabic), j == at)).collect()
            } else {
                o.values.iter().enumerate().map(|(j, v)| (super::extra::name(v.1).to_owned(), j == at)).collect()
            };
            (lbl, desc, opts, notes)
        }
        Some(Item::See) => (
            t("look.see.label").to_owned(),
            t("look.see.about").to_owned(),
            menu::SEES.iter().map(|&v| (format!("{v} %"), v == menu::see(s))).collect(),
            Vec::new(),
        ),
        Some(Item::Console) => {
            let chosen = menu::series_s(s);
            let running = crate::console::current() == crate::console::Console::SeriesS;
            let mut notes = vec![t("look.console.next").to_owned()];
            if menu::console_fixed() {
                notes.push(t("look.console.cli").to_owned());
            }
            notes.push(format!("\t{}", larp_core::i18n::format("menu.status.this_run", &[&console_name(running)])));
            (
                t("look.console.label").to_owned(),
                t("look.console.about").to_owned(),
                vec![(console_words[0].clone(), !chosen), (console_words[1].clone(), chosen)],
                notes,
            )
        }
        Some(&Item::Opt(o)) => {
            let opt = &s.opts[o];
            let mut notes = Vec::new();
            let options = if aaa_mode {
                let mut opts = vec![(with_size(s, opt, None, aaa_opt_value(opt, None, arabic)), opt.wanted.is_none())];
                opts.extend((0..opt.def.choices.len()).map(|i| {
                    (with_size(s, opt, Some(i), aaa_opt_value(opt, Some(i), arabic)), opt.wanted == Some(i))
                }));
                opts
            } else {
                // The default named for whose it is: the game's or the layer's.
                let layer = opt.def.target.layer_default().is_some();
                let short = larp_core::i18n::text(if layer { "menu.value.default" } else { "menu.value.title" });
                let shown = opt.display_text(None);
                let whose = t(if layer { "look.default.layer_name" } else { "look.default.title_name" });
                let detail = shown.strip_prefix(short).map(str::trim).and_then(|d| d.strip_prefix('(')).and_then(|d| d.strip_suffix(')'));
                let default_text = match detail {
                    Some(d) if !d.is_empty() => format!("{whose}: {d}"),
                    _ => whose.to_owned(),
                };
                let mut opts = vec![(with_size(s, opt, None, default_text), opt.wanted.is_none())];
                opts.extend((0..opt.def.choices.len()).map(|i| (with_size(s, opt, Some(i), opt.display_text(Some(i))), opt.wanted == Some(i))));
                opts
            };
            if matches!(opt.def.key, "scaling_mode" | "upscaler_mode") {
                let (w, h) = output_size(s);
                if aaa_mode {
                    if arabic {
                        notes.push(format!("دقة العرض النهائية: \u{200E}{w}\u{200E} × \u{200E}{h}\u{200E}"));
                    } else {
                        notes.push(format!("Output resolution: {w} × {h}"));
                    }
                    if unused(s, opt) {
                        notes.push(if arabic {
                            "يتطلب تفعيل محسّن الدقة.".to_owned()
                        } else {
                            "Requires Upscaler enabled.".to_owned()
                        });
                    }
                } else {
                    notes.push(larp_core::i18n::format("look.res.output", &[&format!("{w} × {h}")]));
                    if unused(s, opt) {
                        notes.push(t(if opt.def.key == "scaling_mode" { "look.res.unused_upscaler" } else { "look.res.needs_upscaler" }).to_owned());
                    }
                }
            }
            if opt.def.key == "ray_reconstruction" && unused(s, opt) {
                notes.push(if arabic {
                    "يتطلب تعيين محسّن الدقة إلى DLSS أو افتراضي.".to_owned()
                } else {
                    "Requires Upscaler set to DLSS (or Default).".to_owned()
                });
            }
            match &opt.env {
                Some((var, text, _)) => {
                    if aaa_mode {
                        let shown = aaa_choice_value(opt.def.key, text, arabic);
                        notes.push(if arabic {
                            format!("مثبّت مسبقاً على: {shown}")
                        } else {
                            format!("Locked by launch configuration: {shown}")
                        });
                    } else {
                        notes.push(larp_core::i18n::format("menu.effect.env", &[var, text]));
                    }
                }
                None => {
                    let when = opt.when(s.live);
                    if aaa_mode {
                        notes.push(aaa_when_note(when, arabic).to_owned());
                    } else {
                        let soon = matches!(when, When::Now | When::Reset);
                        let running = if opt.wanted != opt.running && !soon {
                            larp_core::i18n::format("menu.status.this_run", &[&opt.display_text(opt.running)])
                        } else {
                            super::ours_status(opt.def.target)
                        };
                        // A line after a tab: plain help under the pink note, in white.
                        notes.push(format!("{}\t{running}", super::file::when_localized(when)));
                    }
                }
            }
            if !aaa_mode && opt.env.is_none() {
                let key = if opt.def.target.layer_default().is_some() { "look.default.layer" } else { "look.default.title" };
                notes.push(format!("\t{}", t(key)));
            }
            if !aaa_mode && s.manager.is_none() && opt.def.target.in_block() {
                notes.push(t("menu.status.no_hooks").to_owned());
            }
            let (lbl, desc) = if aaa_mode {
                aaa_option_copy(opt.def.key, arabic).map_or_else(
                    || (menu::setting_label(opt.def).to_owned(), menu::setting_about(opt.def).to_owned()),
                    |(l, d)| (l.to_owned(), d.to_owned()),
                )
            } else {
                (menu::setting_label(opt.def).to_owned(), menu::setting_about(opt.def).to_owned())
            };
            (lbl, desc, options, notes)
        }
        None => (String::new(), String::new(), Vec::new(), Vec::new()),
    };
    if !aaa_mode && tabs[tab].sections.iter().any(|s| s.title == "look.section.untested") {
        notes.push(format!("\t{}", t("menu.page_about.untested")));
    }
    let foot_note = if s.menu.look.restart_confirm.is_some() {
        s.menu.note.clone()
    } else {
        match &s.menu.note {
            Some(note) => Some(note.clone()),
            None if pending_any => Some(if aaa_mode && arabic {
                "بعض التغييرات تتطلب إعادة تشغيل اللعبة".to_owned()
            } else if aaa_mode {
                "Some changes require restarting the game".to_owned()
            } else {
                t("look.pending_restart").to_owned()
            }),
            None => None,
        }
    };
    s.menu.look.scroll.resize(tabs.len(), 0.0);
    let layout = if s.menu.in_tab {
        ListLayout::new_with(&lines, picked, s.menu.look.scroll[tab], IN_TAB_LIST_TOP, IN_TAB_LIST_BOTTOM, 60.0, 22.0)
    } else if aaa_mode {
        ListLayout::new_with(&lines, picked, s.menu.look.scroll[tab], LIST_TOP, LIST_BOTTOM, 64.0, 24.0)
    } else {
        ListLayout::new(&lines, picked, s.menu.look.scroll[tab])
    };
    s.menu.look.scroll[tab] = layout.scroll;
    let title = if aaa_mode {
        if arabic { "الإعدادات".to_owned() } else { "SETTINGS".to_owned() }
    } else {
        t("look.title").to_owned()
    };
    let tab_labels: Vec<String> = if aaa_mode {
        tabs.iter().map(|t_| aaa_tab_title(t_.name, arabic).to_owned()).collect()
    } else {
        tabs.iter().map(|t_| upper(t(t_.name), chinese)).collect()
    };
    let words = if aaa_mode && arabic {
        Words {
            options: "الخيارات".to_owned(),
            buttons: [
                ("استعادة الكل".to_owned(), 'Y'),
                ("استعادة الافتراضي".to_owned(), 'X'),
                ("تبديل التبويب".to_owned(), 'T'),
                ("اختيار".to_owned(), 'A'),
                ("رجوع".to_owned(), 'B'),
            ],
            reset_title: "استعادة الإعدادات الافتراضية؟".to_owned(),
            reset_text: "سيتم إعادة جميع إعدادات هذا القسم إلى قيمها الافتراضية.".to_owned(),
            yes: "نعم".to_owned(),
            no: "لا".to_owned(),
            restart_modal: restart_modal_words(true),
        }
    } else if aaa_mode {
        Words {
            options: "Options".to_owned(),
            buttons: [
                ("RESTORE ALL".to_owned(), 'Y'),
                ("RESTORE DEFAULT".to_owned(), 'X'),
                ("SWITCH TAB".to_owned(), 'T'),
                ("SELECT".to_owned(), 'A'),
                ("BACK".to_owned(), 'B'),
            ],
            reset_title: "RESTORE DEFAULTS?".to_owned(),
            reset_text: "All settings in this tab will be restored to their default values.".to_owned(),
            yes: "YES".to_owned(),
            no: "NO".to_owned(),
            restart_modal: restart_modal_words(false),
        }
    } else {
        Words {
            options: t("look.options").to_owned(),
            buttons: [
                (upper(t("look.foot.reset_all"), chinese), 'Y'),
                (upper(t("look.foot.reset_default"), chinese), 'X'),
                (upper(t("look.foot.switch_tab"), chinese), 'T'),
                (upper(t("look.foot.select"), chinese), 'A'),
                (upper(t("look.foot.back"), chinese), 'B'),
            ],
            reset_title: upper(t("look.reset.title"), chinese),
            reset_text: t("look.reset.text").to_owned(),
            yes: upper(t("look.reset.yes"), chinese),
            no: upper(t("look.reset.no"), chinese),
            restart_modal: restart_modal_words(false),
        }
    };
    View {
        chinese,
        arabic,
        aaa_theme: aaa_mode,
        in_tab: s.menu.in_tab,
        restart_modal_only: false,
        restart_confirm: s.menu.look.restart_confirm,
        title,
        tabs: tab_labels,
        tab,
        lines,
        layout,
        picked,
        help_title: if arabic { help_title } else { upper(&help_title, chinese) },
        help_text,
        options,
        choosing: s.menu.look.choosing,
        notes,
        foot_note,
        pad: s.menu.look.pad,
        ask_reset: s.menu.look.ask_reset,
        see: if s.menu.in_tab { 0 } else if aaa_mode { 8 } else { menu::see(s) },
        text: text_size(s).2,
        words,
    }
}

fn opt_of<'a>(s: &'a State, key: &str) -> Option<&'a super::Opt> {
    s.opts.iter().find(|o| o.def.key == key)
}

/// The value an option has in the file (the environment's first), if any.
fn value_of(opt: &super::Opt) -> Option<f64> {
    match &opt.env {
        Some((_, _, v)) => Some(*v),
        None => opt.wanted.map(|i| opt.def.choices[i].value),
    }
}

/// The output size chosen (at the next start), else the console's default.
fn output_size(s: &State) -> (u32, u32) {
    match opt_of(s, "resolution").and_then(value_of) {
        Some(v) => larp_game::settings::size_of(v),
        None if crate::console::current() == crate::console::Console::SeriesS => (1920, 1080),
        None => (3840, 2160),
    }
}

/// Whether DLSS or FSR upscales (the default is the layer's DLSS or FSR).
fn upscaler_on(s: &State) -> bool {
    opt_of(s, "upscaler").and_then(value_of).is_none_or(|v| v != 0.0)
}

/// Whether the DLSS/NGX upscaler path is active (default or explicit `dlss`).
fn dlss_upscaler_selected(s: &State) -> bool {
    opt_of(s, "upscaler")
        .and_then(value_of)
        .is_none_or(|v| v == f64::from(larp_gpu::dlss::DLSS))
}

/// Whether the option does nothing as the others stand.
fn unused(s: &State, opt: &super::Opt) -> bool {
    match opt.def.key {
        "scaling_mode" => upscaler_on(s),
        "upscaler_mode" => !upscaler_on(s),
        "ray_reconstruction" => !dlss_upscaler_selected(s),
        _ => false,
    }
}

/// The render size of a value of the render scale or of the upscaler's mode,
/// after its name: "2/3 · 1280 × 720".
fn with_size(s: &State, opt: &super::Opt, pick: Option<usize>, text: String) -> String {
    let (w, h) = output_size(s);
    let size = match opt.def.key {
        "scaling_mode" => {
            let i = match pick {
                Some(i) => Some(i),
                None => opt.title.map(|v| v as usize),
            };
            i.and_then(|i| opt.def.choices.get(i)).and_then(|c| {
                let (a, b) = c.text.split_once('/')?;
                let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
                Some(((w as f64 * a / b).round() as u32, (h as f64 * a / b).round() as u32))
            })
        }
        "upscaler_mode" => {
            let r = match &opt.env {
                Some((_, _, v)) => *v,
                None => pick.map_or(0.5, |i| opt.def.choices[i].value),
            };
            let side = |x: u32| (((x as f64 * r) / 16.0).round() as u32 * 16).max(16);
            Some((side(w), side(h)))
        }
        _ => None,
    };
    match size {
        Some((a, b)) => format!("{text} · \u{200E}{a}\u{200E} × \u{200E}{b}\u{200E}"),
        None => text,
    }
}

/// Shows the menu as it stands in the new look, from the next present on.
/// False if it cannot be (the caller shows the classic panel).
pub(super) fn show(s: &mut State) -> bool {
    if s.opts.is_empty() && !s.menu.restart_modal_only {
        return false;
    }
    let v = view(s);
    // A first painting here, small, tells whether GDI paints at all.
    if paint(&v, 320, 180).is_none() {
        return false;
    }
    larp_gpu::overlay::show_painted(Arc::new(move |w, h| paint(&v, w, h)));
    true
}

// ---------------------------------------------------------------- painting

type Rgb = (u8, u8, u8);

#[derive(Clone, Copy)]
struct Theme {
    bg_tl: Rgb,
    bg_bl: Rgb,
    bg_tr: Rgb,
    bg_br: Rgb,
    accent: Rgb,
    row_hi: Rgb,
    row_lo: Rgb,
    text: Rgb,
    bright: Rgb,
    dim: Rgb,
    ink: Rgb,
    tab_active: Rgb,
    switch_off_picked: Rgb,
    switch_off: Rgb,
    reset_bg: Rgb,
    divider_alpha: f32,
}

/// Native Rockstar GTA VI editorial theme: Deep Obsidian-Indigo (#12141F -> #0D0F18),
/// solid crisp White active tab pill (#F4F6FA), silky white-to-slate selected row
/// gradient (#F6F7FA -> #4A4E5E), and Warm Gold hairline accent (#D9A441).
const AAA_THEME: Theme = Theme {
    bg_tl: (0x12, 0x14, 0x1F),
    bg_bl: (0x0D, 0x0F, 0x18),
    bg_tr: (0x17, 0x1A, 0x28),
    bg_br: (0x0F, 0x11, 0x1B),
    accent: (0xD9, 0xA4, 0x41),
    row_hi: (0xF6, 0xF7, 0xFA),
    row_lo: (0x4A, 0x4E, 0x5E),
    text: (0xEC, 0xEF, 0xF5),
    bright: (0xF4, 0xF6, 0xFA),
    dim: (0x84, 0x8B, 0x9E),
    ink: (0x11, 0x13, 0x1E),
    tab_active: (0xF4, 0xF6, 0xFA),
    switch_off_picked: (0x6B, 0x70, 0x82),
    switch_off: (0x3A, 0x3F, 0x4D),
    reset_bg: (0x0D, 0x0F, 0x18),
    divider_alpha: 0.08,
};

/// Legacy debug theme (`LARP_F10_DEBUG=1`): plum gradient + pink accents.
const DEBUG_THEME: Theme = Theme {
    bg_tl: (0x5A, 0x2E, 0x63),
    bg_bl: (0x45, 0x24, 0x56),
    bg_tr: (0x92, 0x4D, 0x8A),
    bg_br: (0x5B, 0x25, 0x65),
    accent: (0xFD, 0x74, 0xAF),
    row_hi: (0xFB, 0xF3, 0xED),
    row_lo: (0xD5, 0xA2, 0xD4),
    text: (0xFF, 0xFF, 0xFF),
    bright: (0xFB, 0xF3, 0xED),
    dim: (0xB8, 0x9C, 0xC0),
    ink: (0x24, 0x00, 0x38),
    tab_active: (0xFF, 0xFF, 0xFF),
    switch_off_picked: (0xB9, 0xA6, 0xBE),
    switch_off: (0x8F, 0x7B, 0x96),
    reset_bg: (0x72, 0x3A, 0x60),
    divider_alpha: 0.18,
};

const TITLE_FACE: &str = "Bahnschrift SemiBold Condensed";
const HEAD_FACE: &str = "Bahnschrift SemiBold Condensed";
const BODY_FACE: &str = "Verdana";
const AAA_BODY_FACE: &str = "Segoe UI";
const CHINESE_FACE: &str = "Microsoft YaHei UI";
const ARABIC_FACE: &str = "Segoe UI";

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[repr(C)]
struct GdiRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GdiFlush() -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn DrawTextW(hdc: *mut c_void, text: *const u16, count: i32, rect: *mut GdiRect, format: u32) -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const DEFAULT_CHARSET: u32 = 1;
const DT_LEFT: u32 = 0x0000;
const DT_CENTER: u32 = 0x0001;
const DT_RIGHT: u32 = 0x0002;
const DT_VCENTER: u32 = 0x0004;
const DT_SINGLELINE: u32 = 0x0020;
const DT_CALCRECT: u32 = 0x0400;
const DT_NOPREFIX: u32 = 0x0800;
const DT_RTLREADING: u32 = 0x0002_0000;

type Font = (&'static str, u32, i32);

/// A DIB section to paint on: shapes into its pixels, text with GDI as it
/// comes (GDI leaves the alpha byte of the pixels it touched at 0, which
/// [`Canvas::finish`] makes solid).
struct Canvas {
    dc: *mut c_void,
    bitmap: *mut c_void,
    old: *mut c_void,
    old_font: *mut c_void,
    bits: *mut u8,
    w: i32,
    h: i32,
    fonts: HashMap<Font, *mut c_void>,
    chinese: bool,
    arabic: bool,
}

impl Canvas {
    fn new(w: u32, h: u32, chinese: bool, arabic: bool) -> Option<Canvas> {
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                height: -(h as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        // SAFETY: a DC and a DIB section of our own, released in `drop`.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            Some(Canvas {
                dc,
                bitmap,
                old,
                old_font: std::ptr::null_mut(),
                bits: bits.cast(),
                w: w as i32,
                h: h as i32,
                fonts: HashMap::new(),
                chinese,
                arabic,
            })
        }
    }

    fn select_font(&mut self, font: Font) {
        let f = self.font(font);
        // SAFETY: `self.dc` and `f` are owned by `Canvas`; save the stock font
        // on the first selection so `Drop` deselects our `HFONT` before `DeleteObject`.
        unsafe {
            let prev = SelectObject(self.dc, f);
            if self.old_font.is_null() {
                self.old_font = prev;
            }
        }
    }

    fn px(&mut self) -> &mut [u8] {
        // SAFETY: the DIB section's pixels, 4 bytes each, ours while the canvas lives; GDI's
        // drawing so far is finished first.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    fn font(&mut self, (face, px, weight): Font) -> *mut c_void {
        let face = if self.chinese {
            CHINESE_FACE
        } else if self.arabic || larp_core::i18n::language().starts_with("ar") {
            ARABIC_FACE
        } else {
            face
        };
        *self.fonts.entry((face, px, weight)).or_insert_with(|| {
            let name: Vec<u16> = face.encode_utf16().chain([0]).collect();
            // SAFETY: a font of our own, deleted in `drop`.
            unsafe { CreateFontW(-(px as i32), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, 0, 0, ANTIALIASED_QUALITY, 0, name.as_ptr()) }
        })
    }

    fn width(&mut self, text: &str, font: Font) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        self.select_font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        if self.arabic {
            let mut rc = GdiRect { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: our DC and font; `wide` and `rc` are live for the call.
            unsafe {
                DrawTextW(
                    self.dc,
                    wide.as_ptr(),
                    wide.len() as i32,
                    &mut rc,
                    DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX | DT_RTLREADING,
                );
            }
            return (rc.right - rc.left).max(0) as f32;
        }
        let mut size = GdiSize { cx: 0, cy: 0 };
        // SAFETY: our DC and font; the text and size are ours.
        unsafe {
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut size);
        }
        size.cx as f32
    }

    /// Text at `x` with its middle at `mid`.
    fn text(&mut self, x: f32, mid: f32, text: &str, font: Font, (r, g, b): Rgb) {
        if text.is_empty() {
            return;
        }
        if self.arabic {
            self.text_in_box(x, self.w as f32, mid, text, font, (r, g, b), DT_LEFT);
            return;
        }
        self.select_font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let top = mid - font.1 as f32 * if font.0 == BODY_FACE { 0.70 } else { 0.62 };
        // SAFETY: our DC and font; the text is ours.
        unsafe {
            SetTextColor(self.dc, u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
            TextOutW(self.dc, x.round() as i32, top.round() as i32, wide.as_ptr(), wide.len() as i32);
        }
    }

    /// Draws single-line text vertically centered at `mid` inside `[left, right]`
    /// with full GDI Uniscribe BiDi + Arabic contextual glyph shaping when `arabic`.
    #[allow(clippy::too_many_arguments)]
    fn text_in_box(
        &mut self,
        left: f32,
        right: f32,
        mid: f32,
        text: &str,
        font: Font,
        (r, g, b): Rgb,
        align: u32,
    ) {
        if text.is_empty() || right <= left {
            return;
        }
        self.select_font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let half_h = (font.1 as f32 * 1.15).max(16.0);
        let mut rc = GdiRect {
            left: left.round() as i32,
            top: (mid - half_h).round() as i32,
            right: right.round() as i32,
            bottom: (mid + half_h).round() as i32,
        };
        let mut flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | align;
        if self.arabic {
            flags |= DT_RTLREADING;
        }
        // SAFETY: our DC and font; `wide` and `rc` are live for the call.
        unsafe {
            SetTextColor(self.dc, u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
            DrawTextW(self.dc, wide.as_ptr(), wide.len() as i32, &mut rc, flags);
        }
    }

    /// Draws centered single-line ASCII/badge text without RTL BiDi reordering
    /// (so button labels like `"L1 / R1"`, `"Q / E"`, `"A"`, `"B"` stay exact).
    fn text_centered_ltr(&mut self, left: f32, right: f32, mid: f32, text: &str, font: Font, (r, g, b): Rgb) {
        if text.is_empty() || right <= left {
            return;
        }
        self.select_font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let half_h = (font.1 as f32 * 1.15).max(16.0);
        let mut rc = GdiRect {
            left: left.round() as i32,
            top: (mid - half_h).round() as i32,
            right: right.round() as i32,
            bottom: (mid + half_h).round() as i32,
        };
        // SAFETY: our DC and font; `wide` and `rc` are live for the call.
        unsafe {
            SetTextColor(self.dc, u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
            DrawTextW(
                self.dc,
                wide.as_ptr(),
                wide.len() as i32,
                &mut rc,
                DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
            );
        }
    }

    fn text_right(&mut self, right: f32, mid: f32, text: &str, font: Font, rgb: Rgb) {
        if self.arabic {
            self.text_in_box(0.0, right, mid, text, font, rgb, DT_RIGHT);
            return;
        }
        let w = self.width(text, font);
        self.text(right - w, mid, text, font, rgb);
    }

    /// `text` cut with "…" to fit `room`.
    fn fitted(&mut self, text: &str, font: Font, room: f32) -> String {
        if self.width(text, font) <= room {
            return text.to_owned();
        }
        let chars: Vec<char> = text.chars().collect();
        for n in (0..chars.len()).rev() {
            let cut = chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
            if self.width(&cut, font) <= room {
                return cut;
            }
        }
        String::new()
    }

    /// `text` broken into lines no wider than `room`.
    fn wrap(&mut self, text: &str, font: Font, room: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        let cjk = text.chars().any(|c| larp_core::i18n::char_width(c) > 1);
        let pieces: Vec<String> =
            if cjk { text.chars().map(String::from).collect() } else { text.split_whitespace().map(|w| format!("{w} ")).collect() };
        for p in pieces {
            let next = format!("{line}{p}");
            if !line.is_empty() && self.width(next.trim_end(), font) > room {
                lines.push(line.trim_end().to_owned());
                line = p;
            } else {
                line = next;
            }
        }
        if !line.trim().is_empty() {
            lines.push(line.trim_end().to_owned());
        }
        lines
    }

    /// `rgb` over pixel `(x, y)` by `a`; `solid`: the pixel becomes as solid as that much of it.
    fn put(px: &mut [u8], w: i32, h: i32, x: i32, y: i32, (r, g, b): Rgb, a: f32, solid: bool) {
        if x < 0 || y < 0 || x >= w || y >= h || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let i = (y * w + x) as usize * 4;
        let p = &mut px[i..i + 4];
        p[0] = mix(p[0], b, a);
        p[1] = mix(p[1], g, a);
        p[2] = mix(p[2], r, a);
        if solid {
            let old = if p[3] == 0 { 255.0 } else { f32::from(p[3]) };
            p[3] = (old + (255.0 - old) * a).round().clamp(1.0, 255.0) as u8;
        }
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a: f32, solid: bool) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, rgb, a * cx * cy, solid);
            }
        }
    }

    fn gradient(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, left: Rgb, right: Rgb) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let span = (x1 - x0).max(1.0);
        for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
            let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
            let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
            let c = mix_rgb(left, right, t);
            for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
                let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, c, cx * cy, true);
            }
        }
    }

    /// GTA VI Rockstar selected-row highlight: silky pure bright white across
    /// the label half fading smoothly into cool slate at the stepper end
    /// (mirrored right-to-left when `rtl` is true).
    #[allow(clippy::too_many_arguments)]
    fn rockstar_row_gradient(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, hi: Rgb, lo: Rgb, rtl: bool) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let span = (x1 - x0).max(1.0);
        for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
            let mut t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
            if rtl {
                t = 1.0 - t;
            }
            let u = ((t - 0.48) / 0.52).clamp(0.0, 1.0);
            let blend = u * u;
            let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
            let c = mix_rgb(hi, lo, blend);
            for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
                let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, c, cx * cy, true);
            }
        }
    }

    /// Horizontal accent hairline with smooth linear alpha fade from `a_left` to `a_right`.
    #[allow(clippy::too_many_arguments)]
    fn hairline_fade(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a_left: f32, a_right: f32) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let span = (x1 - x0).max(1.0);
        for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
            let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
            let a = (a_left + (a_right - a_left) * t).clamp(0.0, 1.0);
            let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
            for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
                let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, rgb, a * cx * cy, true);
            }
        }
    }

    /// Horizontal accent hairline strongest in the center and fading softly toward both edges.
    #[allow(clippy::too_many_arguments)]
    fn hairline_center_fade(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a_edge: f32, a_center: f32) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let span = (x1 - x0).max(1.0);
        for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
            let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
            let bell = 1.0 - (2.0 * t - 1.0).abs();
            let a = (a_edge + (a_center - a_edge) * bell).clamp(0.0, 1.0);
            let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
            for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
                let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, rgb, a * cx * cy, true);
            }
        }
    }

    fn outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, t: f32, rgb: Rgb, a: f32) {
        self.rect(x0, y0, x1, y0 + t, rgb, a, true);
        self.rect(x0, y1 - t, x1, y1, rgb, a, true);
        self.rect(x0, y0 + t, x0 + t, y1 - t, rgb, a, true);
        self.rect(x1 - t, y0 + t, x1, y1 - t, rgb, a, true);
    }

    /// A shape by its signed distance (negative inside) over its box, smoothed at the edge.
    fn shape(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), rgb: Rgb, a: f32, solid: bool, d: impl Fn(f32, f32) -> f32) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32 - 1).max(0)..(y1.ceil() as i32 + 1).min(h) {
            for x in (x0.floor() as i32 - 1).max(0)..(x1.ceil() as i32 + 1).min(w) {
                let cover = (0.5 - d(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    Self::put(px, w, h, x, y, rgb, a * cover, solid);
                }
            }
        }
    }

    fn capsule(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: Rgb) {
        let r = h / 2.0;
        let (ax, bx, cy) = (x + r, x + w - r, y + r);
        self.shape((x, y, x + w, y + h), rgb, 1.0, true, |px, py| {
            let qx = px.clamp(ax, bx);
            ((px - qx).powi(2) + (py - cy).powi(2)).sqrt() - r
        });
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, rgb: Rgb) {
        self.shape((cx - r, cy - r, cx + r, cy + r), rgb, 1.0, true, |px, py| ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, t: f32, rgb: Rgb) {
        self.shape((cx - r - t, cy - r - t, cx + r + t, cy + r + t), rgb, 1.0, true, |px, py| {
            (((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r).abs() - t / 2.0
        });
    }

    fn line(&mut self, (ax, ay): (f32, f32), (bx, by): (f32, f32), t: f32, rgb: Rgb) {
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let r = t / 2.0;
        let b = (ax.min(bx) - r, ay.min(by) - r, ax.max(bx) + r, ay.max(by) + r);
        self.shape(b, rgb, 1.0, true, |px, py| {
            let s = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
            ((px - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r
        });
    }

    /// A chevron pointing left or right, its middle at `(x, y)`, `h` high.
    fn chevron(&mut self, x: f32, y: f32, h: f32, right: bool, rgb: Rgb) {
        let w = h * 0.45 * if right { 1.0 } else { -1.0 };
        let t = (h * 0.13).max(1.4);
        self.line((x - w / 2.0, y - h / 2.0), (x + w / 2.0, y), t, rgb);
        self.line((x + w / 2.0, y), (x - w / 2.0, y + h / 2.0), t, rgb);
    }

    /// The picture as RGBA: GDI's letters (alpha left at 0) made solid.
    fn finish(mut self) -> Vec<[u8; 4]> {
        self.px().chunks_exact(4).map(|p| [p[2], p[1], p[0], if p[3] == 0 { 255 } else { p[3] }]).collect()
    }

    /// The picture as RGBA with the top `transparent_top_rows` kept strictly
    /// transparent (`[0, 0, 0, 0]`) so GTA VI's native top Settings header and
    /// active tab bar show completely untouched above our opaque in-tab panel.
    fn finish_with_cutout(mut self, transparent_top_rows: usize) -> Vec<[u8; 4]> {
        let w = self.w as usize;
        let cut_px = transparent_top_rows.min(self.h as usize) * w;
        self.px()
            .chunks_exact(4)
            .enumerate()
            .map(|(idx, p)| {
                if idx < cut_px {
                    [0, 0, 0, 0]
                } else {
                    [p[2], p[1], p[0], if p[3] == 0 { 255 } else { p[3] }]
                }
            })
            .collect()
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: objects created by `new` and `font`, both stock bitmap and
        // stock font restored into `self.dc` before deleting our GDI handles.
        unsafe {
            if !self.old_font.is_null() {
                SelectObject(self.dc, self.old_font);
            }
            SelectObject(self.dc, self.old);
            for &f in self.fonts.values() {
                DeleteObject(f);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

fn mix(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    (mix(a.0, b.0, t), mix(a.1, b.1, t), mix(a.2, b.2, t))
}

/// The reference's measures scaled into the picture: `k` reference pixels to one, and the
/// 16:9 area's corner.
#[derive(Clone, Copy)]
struct Geo {
    k: f32,
    ox: f32,
    oy: f32,
    /// The text's own scale ([`TEXTS`]).
    text: f32,
}

impl Geo {
    fn x(&self, v: f32) -> f32 {
        self.ox + v * self.k
    }
    fn y(&self, v: f32) -> f32 {
        self.oy + v * self.k
    }
    fn s(&self, v: f32) -> f32 {
        v * self.k
    }
    fn px(&self, v: f32) -> u32 {
        (v * self.k * self.text).round().max(8.0) as u32
    }
}

/// A row's control at the right of the list, its middle at `mid`.
#[allow(clippy::too_many_arguments)]
fn draw_control(
    c: &mut Canvas,
    geo: Geo,
    theme: Theme,
    control: Control,
    value: &str,
    values: &[String],
    mid: f32,
    arrow_right: f32,
    picked: bool,
    dim: bool,
    font: Font,
    label_end: f32,
    yes_no: (&str, &str),
) {
    let ink = if picked { theme.ink } else if dim { theme.dim } else { theme.text };
    let chevron_h = geo.s(17.0);
    match control {
        Control::Switch(on) => {
            // The word, then the switch at the right.
            let (x, wd, ht) = (geo.x(875.0), geo.s(61.0), geo.s(28.0));
            let track = if on {
                if picked { theme.ink } else { theme.accent }
            } else if picked {
                theme.switch_off_picked
            } else {
                theme.switch_off
            };
            c.capsule(x, mid - ht / 2.0, wd, ht, track);
            let r = ht / 2.0 - geo.s(3.0);
            let cx = if on { x + wd - ht / 2.0 } else { x + ht / 2.0 };
            c.disc(cx, mid, r, theme.bright);
            c.text_right(geo.x(855.0), mid, if on { yes_no.0 } else { yes_no.1 }, font, ink);
        }
        Control::Choice => {
            // The value, its place in the list ("1 / 4"), then both arrows at the right.
            let left = geo.x(arrow_right - 36.0);
            let right = geo.x(arrow_right);
            let at = values.iter().position(|v| v == value);
            let mut end = geo.x(855.0);
            if let (Some(i), true) = (at, values.len() > 1) {
                let count = format!("{}  /  {}", i + 1, values.len());
                c.text_right(end, mid, &count, font, ink);
                end -= c.width(&count, font) + geo.s(26.0);
            }
            let room = (end - label_end - geo.s(40.0)).max(geo.s(200.0));
            let shown = c.fitted(value, font, room);
            c.text_right(end, mid, &shown, font, ink);
            if values.len() > 1 {
                c.chevron(left, mid, chevron_h, false, ink);
                c.chevron(right, mid, chevron_h, true, ink);
            }
        }
    }
}

/// A button's word and its key at the foot, ending at `right`. Where it begins.
#[allow(clippy::too_many_arguments)]
fn foot_button(c: &mut Canvas, geo: Geo, theme: Theme, right: f32, mid: f32, word: &str, key: char, pad: bool, px: u32) -> f32 {
    let r = geo.s(17.0) * geo.text;
    let gap = geo.s(14.0) * geo.text;
    let key_font = (HEAD_FACE, geo.px(19.0), 400);
    let boxed = |c: &mut Canvas, k: &str| {
        let kw = c.width(k, key_font);
        let key_w = kw + geo.s(22.0);
        c.outline(right - key_w, mid - r, right, mid + r, geo.s(2.0).max(1.0), theme.text, 1.0);
        c.text(right - key_w + geo.s(11.0), mid, k, key_font, theme.text);
        key_w
    };
    let key_w = if key == 'T' {
        boxed(c, if pad { "LB / RB" } else { "Q / E" })
    } else if pad {
        let cx = right - r;
        c.ring(cx, mid, r - geo.s(1.0), geo.s(2.2), theme.text);
        let k = key.to_string();
        let kf = (HEAD_FACE, geo.px(22.0), 400);
        let kw = c.width(&k, kf);
        c.text(cx - kw / 2.0, mid, &k, kf, theme.text);
        2.0 * r
    } else {
        boxed(
            c,
            match key {
                'A' => "ENTER",
                'X' => "SPACE",
                'Y' => "F",
                _ => "ESC",
            },
        )
    };
    let font = (HEAD_FACE, px, 400);
    let ww = c.width(word, font);
    let x = right - key_w - gap - ww;
    c.text(x, mid, word, font, theme.text);
    x
}

/// Renders one footer prompt badge + word inside the in-tab Graphics footer,
/// returning the next cursor `x` (growing leftward from `right`).
#[allow(clippy::too_many_arguments)]
fn foot_button_in_tab(
    c: &mut Canvas,
    geo: Geo,
    theme: Theme,
    right: f32,
    mid: f32,
    word: &str,
    key: char,
    pad: bool,
    arabic: bool,
) -> f32 {
    let r = geo.s(15.5) * geo.text;
    let gap = geo.s(11.0) * geo.text;
    let key_font = (HEAD_FACE, geo.px(17.5), 600);
    let label_font = (BODY_FACE, geo.px(if arabic { 21.0 } else { 20.0 }), if arabic { 600 } else { 500 });
    let badge_text = if key == 'T' {
        if pad { "L1 / R1" } else { "Q / E" }
    } else if pad {
        match key {
            'A' => "A",
            'X' => "X",
            'Y' => "Y",
            _ => "B",
        }
    } else {
        match key {
            'A' => "ENTER",
            'X' => "SPACE",
            'Y' => "F",
            _ => "ESC",
        }
    };
    let word_w = c.width(word, label_font);
    let is_round = pad && key != 'T';
    let key_w = if is_round {
        2.0 * r
    } else {
        c.width(badge_text, key_font) + geo.s(20.0)
    };
    let badge_accent = match key {
        'A' | 'T' => theme.accent,
        _ => theme.text,
    };
    if arabic {
        // RTL reading order: [word] [badge] from right to left -> badge on the right, word immediately left of badge?
        // Actually in Arabic console UI (e.g. GTA / ArabicVice), badge sits to the right of the Arabic word:
        //   [اختيار] (A)
        let bx1 = right;
        let bx0 = bx1 - key_w;
        if is_round {
            let cx = (bx0 + bx1) / 2.0;
            c.ring(cx, mid, r - geo.s(1.0), geo.s(2.0), badge_accent);
            c.text_centered_ltr(bx0, bx1, mid, badge_text, (HEAD_FACE, geo.px(19.0), 700), badge_accent);
        } else {
            c.outline(bx0, mid - r, bx1, mid + r, geo.s(1.8).max(1.0), badge_accent, 0.95);
            c.text_centered_ltr(bx0, bx1, mid, badge_text, key_font, badge_accent);
        }
        let wx1 = bx0 - gap;
        let wx0 = wx1 - word_w;
        c.text_in_box(wx0 - geo.s(6.0), wx1, mid, word, label_font, theme.text, DT_RIGHT);
        wx0
    } else {
        let bx1 = right;
        let bx0 = bx1 - key_w;
        if is_round {
            let cx = (bx0 + bx1) / 2.0;
            c.ring(cx, mid, r - geo.s(1.0), geo.s(2.0), badge_accent);
            c.text_centered_ltr(bx0, bx1, mid, badge_text, (HEAD_FACE, geo.px(19.0), 700), badge_accent);
        } else {
            c.outline(bx0, mid - r, bx1, mid + r, geo.s(1.8).max(1.0), badge_accent, 0.95);
            c.text_centered_ltr(bx0, bx1, mid, badge_text, key_font, badge_accent);
        }
        let wx1 = bx0 - gap;
        let wx0 = wx1 - word_w;
        c.text_in_box(wx0, wx1 + geo.s(4.0), mid, word, label_font, theme.text, DT_LEFT);
        wx0
    }
}

/// Renders the native in-tab `الرسوميات` (`Graphics`) panel directly inside
/// GTA VI's real Settings tab:
/// - `0..162 px` (1080p ref): 100% transparent so GTA VI's real top header &
///   highlighted `الرسوميات` / `Graphics` tab remain completely untouched.
/// - `162..1080 px`: 100% opaque Matte Charcoal (`#101114`) canvas with zero
///   duplicate title, zero duplicate sub-tab bar, single Rockstar scrollable
///   list with Warm Gold (`#E5A93C`) inline section headers, elevated details
///   card, and pure Arabic RTL (or clean English LTR) typography.
fn paint_in_tab(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let theme = AAA_THEME;
    let mut c = Canvas::new(w, h, v.chinese, v.arabic)?;
    let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    let geo = Geo { k, ox: (w as f32 - 1920.0 * k) / 2.0, oy: (h as f32 - 1080.0 * k) / 2.0, text: v.text };
    let cutout_y = geo.y(IN_TAB_TOP_CUTOUT).round().clamp(0.0, h as f32) as usize;

    // Paint 100% opaque Matte Charcoal (#101114 -> #14161B) ONLY below cutout_y.
    // Rows 0..cutout_y stay completely transparent (enforced again in finish_with_cutout).
    {
        let (fw, fh) = ((w.max(2) - 1) as f32, ((h as usize).saturating_sub(cutout_y).max(2) - 1) as f32);
        let px = c.px();
        for y in cutout_y..h as usize {
            let t = (y - cutout_y) as f32 / fh;
            let (l, r) = (mix_rgb(theme.bg_tl, theme.bg_bl, t), mix_rgb(theme.bg_tr, theme.bg_br, t));
            for x in 0..w as usize {
                let col = mix_rgb(l, r, x as f32 / fw);
                let i = (y * w as usize + x) * 4;
                px[i..i + 4].copy_from_slice(&[col.2, col.1, col.0, 255]);
            }
        }
    }

    let line_t = geo.s(1.5).max(1.0);
    // Crisp subtle Warm Gold separator where GTA VI's native tab bar meets our canvas.
    c.rect(0.0, cutout_y as f32, w as f32, cutout_y as f32 + geo.s(2.0).max(1.0), theme.accent, 0.55, true);

    let heading_font = (HEAD_FACE, geo.px(if v.arabic { 26.0 } else { 28.0 }), 700);
    let label_font = (BODY_FACE, geo.px(if v.arabic { 22.0 } else { 21.5 }), if v.arabic { 400 } else { 400 });
    let label_bold = (BODY_FACE, geo.px(if v.arabic { 22.5 } else { 22.0 }), 600);
    let val_font = (BODY_FACE, geo.px(if v.arabic { 21.0 } else { 20.5 }), 600);
    let card_title_font = (HEAD_FACE, geo.px(if v.arabic { 30.0 } else { 32.0 }), 700);
    let help_font = (BODY_FACE, geo.px(if v.arabic { 22.0 } else { 21.5 }), 400);
    let help_strong = (BODY_FACE, geo.px(if v.arabic { 22.0 } else { 21.5 }), 600);

    // Dual-column Rockstar PC geometry (mirrored cleanly for Arabic RTL vs English LTR).
    let (list_x0, list_x1, scroll_x0, scroll_x1, card_x0, card_x1): (f32, f32, f32, f32, f32, f32) = if v.arabic {
        (910.0, 1844.0, 1854.0, 1861.0, 64.0, 856.0)
    } else {
        (64.0, 998.0, 1008.0, 1015.0, 1064.0, 1856.0)
    };

    let (top, bottom) = (IN_TAB_LIST_TOP, IN_TAB_LIST_BOTTOM);
    let ys = &v.layout.bounds;
    let scroll = v.layout.scroll;
    let content_end = ys.last().map_or(top, |&(_, end)| end);
    let yes_no = if v.arabic { ("تشغيل", "إيقاف") } else { ("On", "Off") };

    let mut counter = (0usize, 0usize);
    for (i, (l, &(y0, y1))) in v.lines.iter().zip(ys).enumerate() {
        if matches!(l, Line::Row { .. }) {
            counter.1 += 1;
            if i == v.picked {
                counter.0 = counter.1;
            }
        }
        let (y0, y1) = (y0 - scroll, y1 - scroll);
        if y0 < top - 0.5 || y1 > bottom + 0.5 {
            continue;
        }
        if matches!(l, Line::Heading(_)) && ys.get(i + 1).is_some_and(|&(_, next)| next - scroll > bottom + 0.5) {
            continue;
        }
        let mid = geo.y((y0 + y1) / 2.0);
        match l {
            Line::Heading(title) => {
                // Inline Warm Gold section header with crisp thin accent bar underneath.
                if v.arabic {
                    c.text_in_box(geo.x(list_x0), geo.x(list_x1 - 8.0), geo.y(y0 + 30.0), title, heading_font, theme.accent, DT_RIGHT);
                } else {
                    c.text_in_box(geo.x(list_x0 + 8.0), geo.x(list_x1), geo.y(y0 + 30.0), title, heading_font, theme.accent, DT_LEFT);
                }
                c.rect(geo.x(list_x0), geo.y(y1 - 4.0), geo.x(list_x1), geo.y(y1 - 4.0) + line_t, theme.accent, 0.35, true);
            }
            Line::Row { label, value, values, control, dim, pending } => {
                let picked = i == v.picked;
                let ink = if picked { theme.ink } else if *dim { theme.dim } else { theme.text };
                let row_font = if picked { label_bold } else { label_font };
                if picked {
                    c.rockstar_row_gradient(
                        geo.x(list_x0),
                        geo.y(y0 + 2.0),
                        geo.x(list_x1),
                        geo.y(y1 - 2.0),
                        theme.row_hi,
                        theme.row_lo,
                        v.arabic,
                    );
                } else {
                    c.rect(geo.x(list_x0), geo.y(y1) - line_t, geo.x(list_x1), geo.y(y1), theme.text, 0.08, true);
                }
                let chevron_h = geo.s(15.0);
                if v.arabic {
                    // RTL row: label on right [1355..1826], control on left [926..1340].
                    if *pending {
                        c.disc(geo.x(list_x1 - 10.0), mid, geo.s(3.5), if picked { theme.ink } else { theme.accent });
                    }
                    let lbl = c.fitted(label, row_font, geo.s(458.0));
                    c.text_in_box(geo.x(1360.0), geo.x(list_x1 - 22.0), mid, &lbl, row_font, ink, DT_RIGHT);
                    match *control {
                        Control::Switch(on) => {
                            let (sx, wd, ht) = (geo.x(list_x0 + 20.0), geo.s(56.0), geo.s(26.0));
                            let track = if on {
                                if picked { theme.ink } else { theme.accent }
                            } else if picked {
                                theme.switch_off_picked
                            } else {
                                theme.switch_off
                            };
                            c.capsule(sx, mid - ht / 2.0, wd, ht, track);
                            let r = ht / 2.0 - geo.s(3.0);
                            let cx = if on { sx + wd - ht / 2.0 } else { sx + ht / 2.0 };
                            c.disc(cx, mid, r, theme.bright);
                            c.text_in_box(sx + wd + geo.s(16.0), geo.x(1340.0), mid, if on { yes_no.0 } else { yes_no.1 }, val_font, ink, DT_LEFT);
                        }
                        Control::Choice => {
                            let left_chev = geo.x(list_x0 + 28.0);
                            let right_chev = geo.x(1328.0);
                            if values.len() > 1 {
                                c.chevron(left_chev, mid, chevron_h, false, ink);
                                c.chevron(right_chev, mid, chevron_h, true, ink);
                            }
                            let val_room = geo.s(1306.0 - (list_x0 + 50.0));
                            let shown = c.fitted(value, val_font, val_room);
                            c.text_in_box(geo.x(list_x0 + 48.0), geo.x(1308.0), mid, &shown, val_font, ink, DT_CENTER);
                        }
                    }
                } else {
                    // LTR row: label on left [84..552], control on right [566..982].
                    if *pending {
                        c.disc(geo.x(list_x0 + 10.0), mid, geo.s(3.5), if picked { theme.ink } else { theme.accent });
                    }
                    let lbl = c.fitted(label, row_font, geo.s(458.0));
                    c.text_in_box(geo.x(list_x0 + 22.0), geo.x(550.0), mid, &lbl, row_font, ink, DT_LEFT);
                    match *control {
                        Control::Switch(on) => {
                            let (wd, ht) = (geo.s(56.0), geo.s(26.0));
                            let sx = geo.x(list_x1 - 20.0) - wd;
                            let track = if on {
                                if picked { theme.ink } else { theme.accent }
                            } else if picked {
                                theme.switch_off_picked
                            } else {
                                theme.switch_off
                            };
                            c.capsule(sx, mid - ht / 2.0, wd, ht, track);
                            let r = ht / 2.0 - geo.s(3.0);
                            let cx = if on { sx + wd - ht / 2.0 } else { sx + ht / 2.0 };
                            c.disc(cx, mid, r, theme.bright);
                            c.text_in_box(geo.x(568.0), sx - geo.s(16.0), mid, if on { yes_no.0 } else { yes_no.1 }, val_font, ink, DT_RIGHT);
                        }
                        Control::Choice => {
                            let left_chev = geo.x(580.0);
                            let right_chev = geo.x(list_x1 - 28.0);
                            if values.len() > 1 {
                                c.chevron(left_chev, mid, chevron_h, false, ink);
                                c.chevron(right_chev, mid, chevron_h, true, ink);
                            }
                            let val_room = geo.s((list_x1 - 50.0) - 600.0);
                            let shown = c.fitted(value, val_font, val_room);
                            c.text_in_box(geo.x(600.0), geo.x(list_x1 - 48.0), mid, &shown, val_font, ink, DT_CENTER);
                        }
                    }
                }
            }
        }
    }

    // Scrollbar alongside the single scrollable list.
    let total = content_end - top;
    if total > bottom - top + 0.5 {
        c.rect(geo.x(scroll_x0), geo.y(top), geo.x(scroll_x1), geo.y(bottom), theme.text, 0.08, true);
        let shown = (bottom - top) / total;
        let t0 = top + (bottom - top) * (scroll / total);
        let t1 = (t0 + (bottom - top) * shown).min(bottom);
        c.rect(geo.x(scroll_x0), geo.y(t0), geo.x(scroll_x1), geo.y(t1), theme.accent, 0.85, true);
    }

    // Elevated Rockstar description & choices card.
    let (card_y0, card_y1) = (194.0f32, 918.0f32);
    c.rect(geo.x(card_x0), geo.y(card_y0), geo.x(card_x1), geo.y(card_y1), (0x15, 0x18, 0x20), 1.0, true);
    c.outline(geo.x(card_x0), geo.y(card_y0), geo.x(card_x1), geo.y(card_y1), line_t, (0x2A, 0x2F, 0x3C), 1.0);
    c.rect(geo.x(card_x0), geo.y(card_y0), geo.x(card_x1), geo.y(card_y0 + 3.0), theme.accent, 0.95, true);

    let (ix0, ix1) = (card_x0 + 34.0, card_x1 - 34.0);
    let inner_room = geo.s(ix1 - ix0);
    let align = if v.arabic { DT_RIGHT } else { DT_LEFT };
    let mut hy = card_y0 + 46.0;
    c.text_in_box(geo.x(ix0), geo.x(ix1), geo.y(hy), &v.help_title, card_title_font, theme.bright, align);
    hy += 34.0;
    c.rect(geo.x(ix0), geo.y(hy), geo.x(ix1), geo.y(hy) + line_t, theme.accent, 0.70, true);
    hy += 34.0;
    let step = 36.0;
    for l in c.wrap(&v.help_text, help_font, inner_room) {
        if hy > card_y1 - 40.0 {
            break;
        }
        c.text_in_box(geo.x(ix0), geo.x(ix1), geo.y(hy), &l, help_font, (0xDC, 0xE0, 0xE8), align);
        hy += step;
    }
    if v.options.len() > 1 && hy < card_y1 - 110.0 {
        hy += 18.0;
        c.text_in_box(geo.x(ix0), geo.x(ix1), geo.y(hy), &v.words.options, help_strong, theme.accent, align);
        hy += 38.0;
        for (n, (o, current)) in v.options.iter().enumerate() {
            if hy > card_y1 - 74.0 {
                break;
            }
            if v.choosing == Some(n) {
                c.rect(geo.x(ix0), geo.y(hy - 18.0), geo.x(ix1), geo.y(hy + 18.0), theme.accent, 0.20, true);
                if v.arabic {
                    c.rect(geo.x(ix1 - 5.0), geo.y(hy - 18.0), geo.x(ix1), geo.y(hy + 18.0), theme.accent, 1.0, true);
                } else {
                    c.rect(geo.x(ix0), geo.y(hy - 18.0), geo.x(ix0 + 5.0), geo.y(hy + 18.0), theme.accent, 1.0, true);
                }
            }
            let (ox0, ox1) = if v.arabic { (ix0, ix1 - 18.0) } else { (ix0 + 18.0, ix1) };
            let bullet = if *current {
                if v.arabic { format!("•  {o}") } else { format!("•  {o}") }
            } else {
                o.clone()
            };
            c.text_in_box(
                geo.x(ox0),
                geo.x(ox1),
                geo.y(hy),
                &bullet,
                if *current { help_strong } else { help_font },
                if *current { theme.accent } else { theme.text },
                align,
            );
            hy += 36.0;
        }
    }
    if !v.notes.is_empty() {
        let reserve = if v.notes.len() >= 2 { 86.0 } else { 54.0 };
        let mut ny = (hy + 20.0).max(card_y1 - reserve).min(card_y1 - 36.0);
        // Subtle separator above effect note inside the card.
        c.rect(geo.x(ix0), geo.y(ny - 22.0), geo.x(ix1), geo.y(ny - 22.0) + line_t, theme.text, 0.10, true);
        let note_font = (BODY_FACE, geo.px(20.0), 600);
        for note in &v.notes {
            let clean = note.replace('\t', "  ").trim().to_owned();
            for l in c.wrap(&clean, note_font, inner_room) {
                if ny > card_y1 - 14.0 {
                    break;
                }
                c.text_in_box(geo.x(ix0), geo.x(ix1), geo.y(ny), &l, note_font, theme.accent, align);
                ny += 30.0;
            }
        }
    }

    // Bottom Rockstar footer bar (y = 950..1080).
    c.rect(geo.x(64.0), geo.y(952.0), geo.x(1856.0), geo.y(952.0) + line_t, theme.text, 0.12, true);
    let foot_mid = geo.y(1012.0);
    let mut right = geo.x(1856.0);
    // Counter on the opposite corner from the button hints (always crisp LTR digits).
    if counter.0 > 0 {
        let cf = (BODY_FACE, geo.px(21.0), 600);
        let count_text = format!("{} / {}", counter.0, counter.1);
        let cw = c.width(&count_text, cf) + geo.s(8.0);
        if v.arabic {
            // Put counter on the right (under the list), buttons along the rest toward the left!
            c.text_centered_ltr(right - cw, right, foot_mid, &count_text, cf, theme.dim);
            right -= cw + geo.s(36.0);
        } else {
            c.text_centered_ltr(geo.x(64.0), geo.x(64.0) + cw, foot_mid, &count_text, cf, theme.dim);
        }
    }
    for (word, key) in v.words.buttons.iter().rev() {
        right = foot_button_in_tab(&mut c, geo, theme, right, foot_mid, word, *key, v.pad, v.arabic);
        right -= geo.s(28.0);
    }
    if let Some(note) = &v.foot_note {
        let nf = (BODY_FACE, geo.px(20.0), 600);
        if v.arabic {
            let room = (right - geo.x(64.0)).max(geo.s(220.0));
            let fitted = c.fitted(note, nf, room);
            c.text_in_box(geo.x(64.0), right, foot_mid, &fitted, nf, theme.accent, DT_RIGHT);
        } else {
            let start_x = geo.x(180.0);
            let room = (right - start_x).max(geo.s(220.0));
            let fitted = c.fitted(note, nf, room);
            c.text_in_box(start_x, right, foot_mid, &fitted, nf, theme.accent, DT_LEFT);
        }
    }

    // Reset confirmation modal: sits cleanly below cutout_y so GTA VI's real header stays visible.
    if v.ask_reset {
        c.rect(0.0, cutout_y as f32, w as f32, h as f32, theme.reset_bg, 1.0, true);
        let big = (HEAD_FACE, geo.px(if v.arabic { 54.0 } else { 62.0 }), 700);
        let modal_x0 = geo.x(420.0);
        let modal_x1 = geo.x(1500.0);
        let modal_w = modal_x1 - modal_x0;
        let mut yy = 450.0;
        for l in c.wrap(&v.words.reset_title, big, modal_w) {
            c.text_in_box(modal_x0, modal_x1, geo.y(yy), &l, big, theme.bright, align);
            yy += 74.0;
        }
        let ly = yy - 20.0;
        c.rect(modal_x0, geo.y(ly), modal_x1, geo.y(ly) + geo.s(2.5).max(1.0), theme.accent, 0.9, true);
        let mut ty = ly + 44.0;
        for l in c.wrap(&v.words.reset_text, help_font, modal_w) {
            c.text_in_box(modal_x0, modal_x1, geo.y(ty), &l, help_font, theme.text, align);
            ty += 38.0;
        }
        let mut rgt = geo.x(1856.0);
        rgt = foot_button_in_tab(&mut c, geo, theme, rgt, foot_mid, &v.words.no, 'B', v.pad, v.arabic);
        rgt -= geo.s(32.0);
        foot_button_in_tab(&mut c, geo, theme, rgt, foot_mid, &v.words.yes, 'A', v.pad, v.arabic);
    }
    if v.restart_confirm.is_some() {
        c.rect(0.0, cutout_y as f32, w as f32, h as f32, (0x06, 0x07, 0x0C), 0.72, true);
        draw_restart_modal(&mut c, geo, theme, v);
    }

    Some((w, h, c.finish_with_cutout(cutout_y)))
}

/// Renders one clean GTA VI Rockstar bottom-bar prompt (word + icon badge),
/// growing leftward from `right` and returning the left edge.
#[allow(clippy::too_many_arguments)]
fn foot_button_rockstar(
    c: &mut Canvas,
    geo: Geo,
    theme: Theme,
    right: f32,
    mid: f32,
    word: &str,
    key: char,
    pad: bool,
    arabic: bool,
) -> f32 {
    let r = geo.s(14.5) * geo.text;
    let gap = geo.s(10.0) * geo.text;
    let key_font = (HEAD_FACE, geo.px(17.5), 700);
    let label_font = if arabic {
        (ARABIC_FACE, geo.px(20.5), 600)
    } else {
        (HEAD_FACE, geo.px(22.5), 600)
    };
    let badge_text = if key == 'T' {
        if pad { "L1 / R1" } else { "Q / E" }
    } else if pad {
        match key {
            'A' => "A",
            'X' => "X",
            'Y' => "Y",
            _ => "B",
        }
    } else {
        match key {
            'A' => "ENTER",
            'X' => "SPACE",
            'Y' => "F",
            _ => "ESC",
        }
    };
    let word_w = c.width(word, label_font);
    let is_round = pad && key != 'T';
    let key_w = if is_round {
        2.0 * r
    } else {
        c.width(badge_text, key_font) + geo.s(18.0)
    };
    let bx1 = right;
    let bx0 = bx1 - key_w;
    if is_round {
        let cx = (bx0 + bx1) / 2.0;
        c.ring(cx, mid, r - geo.s(1.0), geo.s(2.0).max(1.2), theme.bright);
        c.text_centered_ltr(bx0, bx1, mid, badge_text, (HEAD_FACE, geo.px(18.5), 700), theme.bright);
    } else if pad {
        // Solid crisp white bumper badge matching GTA VI's native L1/R1 style.
        let bh = geo.s(22.0) * geo.text;
        c.rect(bx0, mid - bh / 2.0, bx1, mid + bh / 2.0, theme.bright, 1.0, true);
        c.text_centered_ltr(bx0, bx1, mid, badge_text, key_font, theme.ink);
    } else {
        c.outline(bx0, mid - r, bx1, mid + r, geo.s(1.6).max(1.0), theme.bright, 0.90);
        c.text_centered_ltr(bx0, bx1, mid, badge_text, key_font, theme.bright);
    }
    let wx1 = bx0 - gap;
    let wx0 = wx1 - word_w;
    c.text_in_box(
        wx0 - geo.s(4.0),
        wx1 + geo.s(4.0),
        mid,
        word,
        label_font,
        theme.bright,
        if arabic { DT_RIGHT } else { DT_LEFT },
    );
    wx0
}

/// Draws the classic GTA V PC Restart Confirmation Modal centered in the
/// 1920 x 1080 reference frame (shared by Landing `[Y] Settings` and the
/// standalone overlay shown after closing native in-game `Pause -> Settings`).
fn draw_restart_modal(c: &mut Canvas, geo: Geo, theme: Theme, v: &View) {
    let active = v.restart_confirm.unwrap_or(RestartChoice::RestartNow);
    let line_t = geo.s(1.5).max(1.0);
    let (dx0, dy0, dx1, dy1) = (510.0f32, 350.0f32, 1410.0f32, 730.0f32);

    // Subtle dark outer shadow + deep obsidian-indigo modal panel.
    c.outline(
        geo.x(dx0 - 2.0),
        geo.y(dy0 - 2.0),
        geo.x(dx1 + 2.0),
        geo.y(dy1 + 2.0),
        geo.s(2.0).max(1.0),
        (0x04, 0x05, 0x08),
        0.92,
    );
    c.rect(geo.x(dx0), geo.y(dy0), geo.x(dx1), geo.y(dy1), (0x12, 0x14, 0x1F), 0.98, true);
    c.outline(geo.x(dx0), geo.y(dy0), geo.x(dx1), geo.y(dy1), line_t, (0xFF, 0xFF, 0xFF), 0.14);
    // Signature Rockstar / LivingPrism warm gold-amber top hairline accent.
    c.rect(geo.x(dx0), geo.y(dy0), geo.x(dx1), geo.y(dy0 + 3.0), theme.accent, 0.95, true);

    let title_font = if v.arabic {
        (ARABIC_FACE, geo.px(34.0), 700)
    } else {
        (TITLE_FACE, geo.px(38.0), 700)
    };
    let body_font = if v.arabic {
        (ARABIC_FACE, geo.px(22.0), 400)
    } else {
        (AAA_BODY_FACE, geo.px(22.0), 400)
    };
    let btn_font_sel = if v.arabic {
        (ARABIC_FACE, geo.px(20.5), 700)
    } else {
        (AAA_BODY_FACE, geo.px(20.5), 700)
    };
    let btn_font = if v.arabic {
        (ARABIC_FACE, geo.px(20.0), 600)
    } else {
        (AAA_BODY_FACE, geo.px(20.0), 600)
    };

    let (ix0, ix1) = (geo.x(dx0 + 52.0), geo.x(dx1 - 52.0));
    let inner_room = ix1 - ix0;

    // Title
    c.text_in_box(ix0, ix1, geo.y(414.0), &v.words.restart_modal.title, title_font, theme.bright, DT_CENTER);
    // Warm gold center-fading divider
    c.hairline_center_fade(
        geo.x(dx0 + 60.0),
        geo.y(452.0),
        geo.x(dx1 - 60.0),
        geo.y(452.0) + geo.s(2.0).max(1.0),
        theme.accent,
        0.10,
        0.92,
    );

    // Body text (centered, wrapped cleanly)
    let mut by = 498.0f32;
    for line in c.wrap(&v.words.restart_modal.body, body_font, inner_room) {
        if by > 560.0 {
            break;
        }
        c.text_in_box(ix0, ix1, geo.y(by), &line, body_font, (0xD4, 0xD8, 0xE3), DT_CENTER);
        by += 34.0;
    }

    // Optional error note (e.g. if automatic restart spawn fails)
    if let Some(note) = &v.foot_note {
        let nf = if v.arabic {
            (ARABIC_FACE, geo.px(19.0), 600)
        } else {
            (AAA_BODY_FACE, geo.px(19.0), 600)
        };
        let fitted = c.fitted(note, nf, inner_room);
        c.text_in_box(ix0, ix1, geo.y(572.0), &fitted, nf, theme.accent, DT_CENTER);
    }

    // 3 Horizontal Selectable Buttons: Restart Now · Restart Later · Discard Changes
    let (btn_y0, btn_y1) = (602.0f32, 658.0f32);
    let btn_mid = geo.y((btn_y0 + btn_y1) / 2.0);
    let gap = 16.0f32;
    let total_w = (dx1 - 52.0) - (dx0 + 52.0);
    let btn_w = (total_w - 2.0 * gap) / 3.0;
    for slot in 0..3usize {
        let choice_idx = if v.arabic { 2 - slot } else { slot };
        let bx0 = (dx0 + 52.0) + slot as f32 * (btn_w + gap);
        let bx1 = bx0 + btn_w;
        let selected = active.index() == choice_idx;
        let label = &v.words.restart_modal.buttons[choice_idx];
        let font = if selected { btn_font_sel } else { btn_font };
        let fitted = c.fitted(label, font, geo.s(btn_w - 18.0));
        if selected {
            c.rect(geo.x(bx0), geo.y(btn_y0), geo.x(bx1), geo.y(btn_y1), theme.tab_active, 1.0, true);
            c.rect(geo.x(bx0), geo.y(btn_y1 - 3.0), geo.x(bx1), geo.y(btn_y1), theme.accent, 1.0, true);
            c.text_in_box(geo.x(bx0 + 6.0), geo.x(bx1 - 6.0), btn_mid, &fitted, font, theme.ink, DT_CENTER);
        } else {
            c.rect(geo.x(bx0), geo.y(btn_y0), geo.x(bx1), geo.y(btn_y1), (0x1D, 0x20, 0x2D), 1.0, true);
            c.outline(geo.x(bx0), geo.y(btn_y0), geo.x(bx1), geo.y(btn_y1), line_t, (0xFF, 0xFF, 0xFF), 0.18);
            c.text_in_box(geo.x(bx0 + 6.0), geo.x(bx1 - 6.0), btn_mid, &fitted, font, (0xDC, 0xE0, 0xEA), DT_CENTER);
        }
    }

    // Compact bottom-right modal hints inside the card
    let hint_mid = geo.y(698.0);
    let mut hr = geo.x(dx1 - 52.0);
    hr = foot_button_rockstar(c, geo, theme, hr, hint_mid, &v.words.restart_modal.hint_cancel, 'B', v.pad, v.arabic);
    hr -= geo.s(28.0);
    foot_button_rockstar(c, geo, theme, hr, hint_mid, &v.words.restart_modal.hint_confirm, 'A', v.pad, v.arabic);
}

/// Paints ONLY the sleek translucent GTA V Restart Confirmation Modal directly
/// over the live game frame (used after closing native `CSettingsScreen`).
fn paint_restart_modal_standalone(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let theme = AAA_THEME;
    let mut c = Canvas::new(w, h, v.chinese, v.arabic)?;
    let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    let geo = Geo { k, ox: (w as f32 - 1920.0 * k) / 2.0, oy: (h as f32 - 1080.0 * k) / 2.0, text: v.text };
    // Translucent dark obsidian dim veil over the live game frame (BGRA: RGB #080A10, alpha 165).
    {
        let px = c.px();
        for p in px.chunks_exact_mut(4) {
            p.copy_from_slice(&[0x10, 0x0A, 0x08, 165]);
        }
    }
    draw_restart_modal(&mut c, geo, theme, v);
    Some((w, h, c.finish()))
}

/// Renders the standalone full-viewport 3-tab Rockstar GTA VI Settings screen
/// (used by Landing Screen `[Y] Settings`), matching GTA VI's native
/// `Pause -> Settings` aesthetic 1:1 in both English LTR and Arabic RTL:
/// - Full `w x h` deep obsidian-indigo backdrop (zero top cutout, zero black letterbox bars).
/// - Crisp `SETTINGS` / `الإعدادات` header + horizontal 3-tab strip (`DISPLAY | PERFORMANCE | GRAPHICS`)
///   with solid crisp WHITE active pill (`#F4F6FA`) + dark charcoal ink (`#11131E`).
/// - Silky white-to-slate selected row gradient (`#F6F7FA -> #4A4E5E`) with unified `< Value  i/N  < >` steppers.
/// - Borderless description panel with uppercase option title + fading warm gold-amber hairline (`#D9A441`).
/// - Clean bottom footer key hints and integrated GTA V Restart Confirmation Modal.
fn paint_aaa_standalone(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let theme = AAA_THEME;
    let mut c = Canvas::new(w, h, v.chinese, v.arabic)?;
    let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    let geo = Geo { k, ox: (w as f32 - 1920.0 * k) / 2.0, oy: (h as f32 - 1080.0 * k) / 2.0, text: v.text };

    // Full-viewport deep matte obsidian-indigo gradient backdrop (zero black bars, zero cutout).
    {
        let alpha = (255.0 * (1.0 - f32::from(v.see) / 100.0)).round().clamp(1.0, 255.0) as u8;
        let (fw, fh) = ((w.max(2) - 1) as f32, (h.max(2) - 1) as f32);
        let px = c.px();
        for y in 0..h as usize {
            let t = y as f32 / fh;
            let (l, r) = (mix_rgb(theme.bg_tl, theme.bg_bl, t), mix_rgb(theme.bg_tr, theme.bg_br, t));
            for x in 0..w as usize {
                let col = mix_rgb(l, r, x as f32 / fw);
                let i = (y * w as usize + x) * 4;
                px[i..i + 4].copy_from_slice(&[col.2, col.1, col.0, alpha]);
            }
        }
    }

    let line_t = geo.s(1.5).max(1.0);
    let title_font = if v.arabic {
        (ARABIC_FACE, geo.px(34.0), 700)
    } else {
        (TITLE_FACE, geo.px(36.0), 700)
    };
    let tab_font = if v.arabic {
        (ARABIC_FACE, geo.px(22.5), 700)
    } else {
        (TITLE_FACE, geo.px(26.0), 600)
    };
    let heading_font = if v.arabic {
        (ARABIC_FACE, geo.px(26.0), 700)
    } else {
        (HEAD_FACE, geo.px(30.0), 700)
    };
    let label_font = if v.arabic {
        (ARABIC_FACE, geo.px(22.0), 400)
    } else {
        (AAA_BODY_FACE, geo.px(22.0), 400)
    };
    let label_bold = if v.arabic {
        (ARABIC_FACE, geo.px(22.5), 600)
    } else {
        (AAA_BODY_FACE, geo.px(22.5), 600)
    };
    let val_font = if v.arabic {
        (ARABIC_FACE, geo.px(21.0), 600)
    } else {
        (AAA_BODY_FACE, geo.px(21.0), 600)
    };
    let count_font = (AAA_BODY_FACE, geo.px(19.5), 500);
    let desc_title_font = if v.arabic {
        (ARABIC_FACE, geo.px(29.0), 700)
    } else {
        (HEAD_FACE, geo.px(32.0), 700)
    };
    let help_font = if v.arabic {
        (ARABIC_FACE, geo.px(22.0), 400)
    } else {
        (AAA_BODY_FACE, geo.px(22.0), 400)
    };
    let help_strong = if v.arabic {
        (ARABIC_FACE, geo.px(22.0), 600)
    } else {
        (AAA_BODY_FACE, geo.px(22.0), 600)
    };

    // Header title: SETTINGS / الإعدادات
    if v.arabic {
        c.text_in_box(geo.x(1280.0), geo.x(1886.0), geo.y(44.0), &v.title, title_font, theme.bright, DT_RIGHT);
    } else {
        c.text_in_box(geo.x(34.0), geo.x(640.0), geo.y(44.0), &v.title, title_font, theme.bright, DT_LEFT);
    }

    // Horizontal 3-tab Rockstar strip: [L1]  DISPLAY   PERFORMANCE   GRAPHICS  [R1]
    if !v.tabs.is_empty() {
        let active_tab = v.tab.min(v.tabs.len() - 1);
        let (ty0, ty1) = (geo.y(78.0), geo.y(112.0));
        let tmid = (ty0 + ty1) / 2.0;
        let (key_l, key_r) = if v.pad { ("L1", "R1") } else { ("Q", "E") };
        let (pad_x, gap, slant) = (geo.s(18.0), geo.s(10.0), geo.s(6.0));
        let widths: Vec<f32> = v.tabs.iter().map(|n| c.width(n, tab_font) + 2.0 * pad_x).collect();
        let mut starts = Vec::with_capacity(widths.len());
        let mut acc = 0.0f32;
        for wd in &widths {
            starts.push(acc);
            acc += wd + gap;
        }
        let row_len = (acc - gap).max(0.0);

        let (room0, room1, shift, left_key_x, right_key_x) = if v.arabic {
            let r1 = geo.x(1838.0);
            let r0 = (r1 - row_len).max(geo.x(960.0));
            let room = (r1 - r0).max(1.0);
            let shown_end = starts[active_tab] + widths[active_tab];
            let sh = (shown_end - room).max(0.0).min((row_len - room).max(0.0));
            (r0, r1, sh, r0 - geo.s(30.0), r1 + geo.s(30.0))
        } else {
            let r0 = geo.x(76.0);
            let r1 = geo.x(1020.0);
            let room = (r1 - r0).max(1.0);
            let fade = geo.s(48.0);
            let shown_end = starts[active_tab] + widths[active_tab] + if active_tab + 1 < widths.len() { fade } else { 0.0 };
            let sh = (shown_end - room).max(0.0).min((row_len - room).max(0.0));
            let rk = (r0 + row_len.min(room) + geo.s(32.0)).min(r1 + geo.s(32.0));
            (r0, r1, sh, geo.x(49.0), rk)
        };

        for (i, name) in v.tabs.iter().enumerate() {
            let x0 = room0 + starts[i] - shift;
            let x1 = x0 + widths[i];
            if x1 <= room0 - slant || x0 >= room1 + slant {
                continue;
            }
            let active = i == active_tab;
            let hh = ty1 - ty0;
            if active {
                c.shape((x0 - slant, ty0, x1 + slant, ty1), theme.tab_active, 1.0, true, |px, py| {
                    let off = slant * ((py - ty0) / hh - 0.5);
                    (x0 - off - px).max(px - (x1 - off)).max(ty0 - py).max(py - ty1)
                });
            }
            c.text_in_box(
                x0,
                x1,
                tmid,
                name,
                tab_font,
                if active { theme.ink } else { (0xC8, 0xCD, 0xD8) },
                DT_CENTER,
            );
        }

        let kf = (HEAD_FACE, geo.px(18.5), 700);
        for (kname, kx) in [(key_l, left_key_x), (key_r, right_key_x)] {
            let kw = c.width(kname, kf);
            let (bw, bh) = ((kw + geo.s(12.0)).max(geo.s(30.0)), geo.s(22.0));
            c.rect(kx - bw / 2.0, tmid - bh / 2.0, kx + bw / 2.0, tmid + bh / 2.0, theme.bright, 1.0, true);
            c.text_centered_ltr(kx - bw / 2.0, kx + bw / 2.0, tmid, kname, kf, theme.ink);
        }
    }

    // Two-column Rockstar layout (mirrored cleanly for Arabic RTL vs English LTR).
    let (lx0, lx1, scroll_x0, scroll_x1, hx0, hx1): (f32, f32, f32, f32, f32, f32) = if v.arabic {
        (952.0, 1886.0, 936.0, 942.0, 56.0, 784.0)
    } else {
        (34.0, 968.0, 978.0, 984.0, 1136.0, 1864.0)
    };

    let (top, bottom) = (LIST_TOP, LIST_BOTTOM);
    let ys = &v.layout.bounds;
    let scroll = v.layout.scroll;
    let content_end = ys.last().map_or(top, |&(_, end)| end);
    let yes_no = if v.arabic { ("تشغيل", "إيقاف") } else { ("On", "Off") };

    let mut counter = (0usize, 0usize);
    for (i, (l, &(y0, y1))) in v.lines.iter().zip(ys).enumerate() {
        if matches!(l, Line::Row { .. }) {
            counter.1 += 1;
            if i == v.picked {
                counter.0 = counter.1;
            }
        }
        let (y0, y1) = (y0 - scroll, y1 - scroll);
        if y0 < top - 0.5 || y1 > bottom + 0.5 {
            continue;
        }
        if matches!(l, Line::Heading(_)) && ys.get(i + 1).is_some_and(|&(_, next)| next - scroll > bottom + 0.5) {
            continue;
        }
        let mid = geo.y((y0 + y1) / 2.0);
        match l {
            Line::Heading(title) => {
                if v.arabic {
                    c.text_in_box(geo.x(lx0), geo.x(lx1 - 4.0), geo.y(y0 + 34.0), title, heading_font, theme.bright, DT_RIGHT);
                } else {
                    c.text_in_box(geo.x(lx0 + 2.0), geo.x(lx1), geo.y(y0 + 34.0), title, heading_font, theme.bright, DT_LEFT);
                }
            }
            Line::Row { label, value, values, control, dim, pending } => {
                let picked = i == v.picked;
                let row_font = if picked { label_bold } else { label_font };
                let label_ink = if picked { theme.ink } else if *dim { theme.dim } else { theme.text };
                let val_ink = if picked { theme.ink } else if *dim { theme.dim } else { (0xD4, 0xD9, 0xE4) };
                let ratio_ink = if picked { (0x1E, 0x21, 0x2E) } else { (0x98, 0xA0, 0xB4) };
                let chev_ink = if picked { (0xEA, 0xEE, 0xF5) } else if *dim { theme.dim } else { (0xB8, 0xC0, 0xD0) };
                let dot_ink = if picked { (0xC4, 0x8A, 0x22) } else { theme.accent };

                if picked {
                    c.rockstar_row_gradient(
                        geo.x(lx0),
                        geo.y(y0 + 2.0),
                        geo.x(lx1),
                        geo.y(y1 - 2.0),
                        theme.row_hi,
                        theme.row_lo,
                        v.arabic,
                    );
                    c.outline(
                        geo.x(lx0),
                        geo.y(y0 + 2.0),
                        geo.x(lx1),
                        geo.y(y1 - 2.0),
                        geo.s(1.2).max(1.0),
                        (0xFF, 0xFF, 0xFF),
                        0.28,
                    );
                } else {
                    c.rect(
                        geo.x(lx0),
                        geo.y(y1) - line_t,
                        geo.x(lx1),
                        geo.y(y1),
                        (0xFF, 0xFF, 0xFF),
                        theme.divider_alpha,
                        false,
                    );
                }

                let chevron_h = geo.s(14.0);
                if v.arabic {
                    // RTL row: label on right, value + ratio + chevrons on left.
                    if *pending {
                        c.disc(geo.x(lx1 - 10.0), mid, geo.s(3.5), dot_ink);
                    }
                    let lbl = c.fitted(label, row_font, geo.s(492.0));
                    c.text_in_box(geo.x(1364.0), geo.x(lx1 - 20.0), mid, &lbl, row_font, label_ink, DT_RIGHT);
                    match *control {
                        Control::Switch(on) => {
                            let (sx, wd, ht) = (geo.x(lx0 + 20.0), geo.s(54.0), geo.s(26.0));
                            let track = if on {
                                if picked { theme.ink } else { theme.accent }
                            } else if picked {
                                theme.switch_off_picked
                            } else {
                                theme.switch_off
                            };
                            c.capsule(sx, mid - ht / 2.0, wd, ht, track);
                            let r = ht / 2.0 - geo.s(3.0);
                            let cx = if on { sx + wd - ht / 2.0 } else { sx + ht / 2.0 };
                            c.disc(cx, mid, r, theme.bright);
                            c.text_in_box(sx + wd + geo.s(14.0), geo.x(1354.0), mid, if on { yes_no.0 } else { yes_no.1 }, val_font, val_ink, DT_LEFT);
                        }
                        Control::Choice => {
                            let has_many = values.len() > 1;
                            if has_many {
                                c.chevron(geo.x(lx0 + 24.0), mid, chevron_h, false, chev_ink);
                                c.chevron(geo.x(lx0 + 60.0), mid, chevron_h, true, chev_ink);
                            }
                            if let (Some(idx), true) = (values.iter().position(|x| x == value), has_many) {
                                let ratio = format!("{} / {}", idx + 1, values.len());
                                c.text_centered_ltr(geo.x(lx0 + 80.0), geo.x(lx0 + 162.0), mid, &ratio, count_font, ratio_ink);
                                let shown = c.fitted(value, val_font, geo.s(1356.0 - (lx0 + 170.0)));
                                c.text_in_box(geo.x(lx0 + 170.0), geo.x(1356.0), mid, &shown, val_font, val_ink, DT_LEFT);
                            } else {
                                let shown = c.fitted(value, val_font, geo.s(1356.0 - (lx0 + 24.0)));
                                c.text_in_box(geo.x(lx0 + 24.0), geo.x(1356.0), mid, &shown, val_font, val_ink, DT_LEFT);
                            }
                        }
                    }
                } else {
                    // LTR row: label on left, value + index `3 / 7` + `< >` on right (matching GTA VI 1:1).
                    if *pending {
                        c.disc(geo.x(lx0 + 10.0), mid, geo.s(3.5), dot_ink);
                    }
                    let lbl = c.fitted(label, row_font, geo.s(492.0));
                    c.text_in_box(geo.x(lx0 + 20.0), geo.x(556.0), mid, &lbl, row_font, label_ink, DT_LEFT);
                    match *control {
                        Control::Switch(on) => {
                            let (wd, ht) = (geo.s(54.0), geo.s(26.0));
                            let sx = geo.x(lx1 - 20.0) - wd;
                            let track = if on {
                                if picked { theme.ink } else { theme.accent }
                            } else if picked {
                                theme.switch_off_picked
                            } else {
                                theme.switch_off
                            };
                            c.capsule(sx, mid - ht / 2.0, wd, ht, track);
                            let r = ht / 2.0 - geo.s(3.0);
                            let cx = if on { sx + wd - ht / 2.0 } else { sx + ht / 2.0 };
                            c.disc(cx, mid, r, theme.bright);
                            c.text_in_box(geo.x(564.0), sx - geo.s(14.0), mid, if on { yes_no.0 } else { yes_no.1 }, val_font, val_ink, DT_RIGHT);
                        }
                        Control::Choice => {
                            let has_many = values.len() > 1;
                            if has_many {
                                c.chevron(geo.x(lx1 - 60.0), mid, chevron_h, false, chev_ink);
                                c.chevron(geo.x(lx1 - 24.0), mid, chevron_h, true, chev_ink);
                            }
                            if let (Some(idx), true) = (values.iter().position(|x| x == value), has_many) {
                                let ratio = format!("{} / {}", idx + 1, values.len());
                                c.text_centered_ltr(geo.x(lx1 - 162.0), geo.x(lx1 - 80.0), mid, &ratio, count_font, ratio_ink);
                                let shown = c.fitted(value, val_font, geo.s((lx1 - 170.0) - 560.0));
                                c.text_in_box(geo.x(560.0), geo.x(lx1 - 170.0), mid, &shown, val_font, val_ink, DT_RIGHT);
                            } else {
                                let shown = c.fitted(value, val_font, geo.s((lx1 - 24.0) - 560.0));
                                c.text_in_box(geo.x(560.0), geo.x(lx1 - 24.0), mid, &shown, val_font, val_ink, DT_RIGHT);
                            }
                        }
                    }
                }
            }
        }
    }

    // Subtle row index counter neatly under the list
    if counter.0 > 0 {
        let cf = (AAA_BODY_FACE, geo.px(20.0), 600);
        let count_text = format!("{} / {}", counter.0, counter.1);
        let cw = c.width(&count_text, cf) + geo.s(10.0);
        let cy = geo.y(886.0);
        if v.arabic {
            c.text_centered_ltr(geo.x(lx1) - cw, geo.x(lx1), cy, &count_text, cf, theme.dim);
        } else {
            c.text_centered_ltr(geo.x(lx0), geo.x(lx0) + cw, cy, &count_text, cf, theme.dim);
        }
    }

    // Clean scrollbar alongside list when overflowing
    let total = content_end - top;
    if total > bottom - top + 0.5 {
        c.rect(geo.x(scroll_x0), geo.y(top), geo.x(scroll_x1), geo.y(bottom), (0xFF, 0xFF, 0xFF), 0.08, true);
        let shown = (bottom - top) / total;
        let t0 = top + (bottom - top) * (scroll / total);
        let t1 = (t0 + (bottom - top) * shown).min(bottom);
        c.rect(geo.x(scroll_x0), geo.y(t0), geo.x(scroll_x1), geo.y(t1), theme.bright, 0.55, true);
    }

    // Borderless Rockstar Description Panel (ZERO boxed rectangle!)
    let align = if v.arabic { DT_RIGHT } else { DT_LEFT };
    let desc_room = geo.s(hx1 - hx0);
    let mut hy = top + 34.0;
    c.text_in_box(geo.x(hx0), geo.x(hx1), geo.y(hy), &v.help_title, desc_title_font, theme.bright, align);
    let gold_y = top + 66.0;
    if v.arabic {
        c.hairline_fade(geo.x(hx0), geo.y(gold_y), geo.x(hx1), geo.y(gold_y) + geo.s(2.0).max(1.0), theme.accent, 0.08, 0.92);
    } else {
        c.hairline_fade(geo.x(hx0), geo.y(gold_y), geo.x(hx1), geo.y(gold_y) + geo.s(2.0).max(1.0), theme.accent, 0.92, 0.08);
    }
    hy = top + 104.0;
    let step = 36.0f32;
    for l in c.wrap(&v.help_text, help_font, desc_room) {
        if hy > 860.0 {
            break;
        }
        c.text_in_box(geo.x(hx0), geo.x(hx1), geo.y(hy), &l, help_font, (0xD4, 0xD8, 0xE3), align);
        hy += step;
    }

    // Show inline dropdown choices ONLY while actively choosing with Enter/A so normal
    // browsing stays clean and uncluttered like GTA VI's native right-hand description pane.
    if v.choosing.is_some() && v.options.len() > 1 && hy < 820.0 {
        hy += 18.0;
        c.text_in_box(geo.x(hx0), geo.x(hx1), geo.y(hy), &v.words.options, help_strong, theme.accent, align);
        hy += 38.0;
        for (n, (o, current)) in v.options.iter().enumerate() {
            if hy > 860.0 {
                break;
            }
            if v.choosing == Some(n) {
                c.rect(geo.x(hx0), geo.y(hy - 18.0), geo.x(hx1), geo.y(hy + 18.0), (0xFF, 0xFF, 0xFF), 0.14, true);
                if v.arabic {
                    c.rect(geo.x(hx1 - 4.0), geo.y(hy - 18.0), geo.x(hx1), geo.y(hy + 18.0), theme.accent, 1.0, true);
                } else {
                    c.rect(geo.x(hx0), geo.y(hy - 18.0), geo.x(hx0 + 4.0), geo.y(hy + 18.0), theme.accent, 1.0, true);
                }
            }
            let (ox0, ox1) = if v.arabic { (hx0, hx1 - 16.0) } else { (hx0 + 16.0, hx1) };
            let text_line = if *current { format!("•  {o}") } else { o.clone() };
            c.text_in_box(
                geo.x(ox0),
                geo.x(ox1),
                geo.y(hy),
                &text_line,
                if *current { help_strong } else { help_font },
                if *current { theme.accent } else { theme.text },
                align,
            );
            hy += 36.0;
        }
    }

    // Subtle restart / immediate apply status badge below description
    if !v.notes.is_empty() && hy < 890.0 {
        hy += 18.0;
        let note_font = if v.arabic {
            (ARABIC_FACE, geo.px(20.0), 600)
        } else {
            (AAA_BODY_FACE, geo.px(19.5), 600)
        };
        for note in &v.notes {
            let clean = note.replace('\t', "  ").trim().to_owned();
            let is_live_note = clean == "Applies immediately" || clean == "يُطبَّق فوراً";
            let ink = if is_live_note { (0x8E, 0xAC, 0x9E) } else { theme.accent };
            for l in c.wrap(&clean, note_font, desc_room) {
                if hy > 910.0 {
                    break;
                }
                c.text_in_box(geo.x(hx0), geo.x(hx1), geo.y(hy), &l, note_font, ink, align);
                hy += 30.0;
            }
        }
    }

    // Clean bottom Rockstar footer bar
    c.rect(geo.x(34.0), geo.y(956.0), geo.x(1886.0), geo.y(956.0) + line_t, (0xFF, 0xFF, 0xFF), 0.08, false);
    let foot_mid = geo.y(1018.0);
    let mut right = geo.x(1886.0);
    for (word, key) in v.words.buttons.iter().rev() {
        // Keep the bottom bar clean and uncluttered: show Select only while choosing.
        if *key == 'A' && v.choosing.is_none() {
            continue;
        }
        right = foot_button_rockstar(&mut c, geo, theme, right, foot_mid, word, *key, v.pad, v.arabic);
        right -= geo.s(30.0);
    }
    if let Some(note) = &v.foot_note {
        let nf = if v.arabic {
            (ARABIC_FACE, geo.px(20.0), 600)
        } else {
            (AAA_BODY_FACE, geo.px(20.0), 600)
        };
        let room = (right - geo.x(34.0)).max(geo.s(200.0));
        let fitted = c.fitted(note, nf, room);
        c.text_in_box(geo.x(34.0), right, foot_mid, &fitted, nf, theme.accent, if v.arabic { DT_RIGHT } else { DT_LEFT });
    }

    // Tab reset confirmation modal
    if v.ask_reset {
        c.rect(0.0, 0.0, w as f32, h as f32, (0x06, 0x07, 0x0C), 0.78, true);
        let (dx0, dy0, dx1, dy1) = (530.0f32, 370.0f32, 1390.0f32, 690.0f32);
        c.rect(geo.x(dx0), geo.y(dy0), geo.x(dx1), geo.y(dy1), (0x12, 0x14, 0x1F), 0.98, true);
        c.outline(geo.x(dx0), geo.y(dy0), geo.x(dx1), geo.y(dy1), line_t, (0xFF, 0xFF, 0xFF), 0.14);
        c.rect(geo.x(dx0), geo.y(dy0), geo.x(dx1), geo.y(dy0 + 3.0), theme.accent, 0.95, true);
        let (mx0, mx1) = (geo.x(dx0 + 52.0), geo.x(dx1 - 52.0));
        let modal_title = if v.arabic {
            (ARABIC_FACE, geo.px(32.0), 700)
        } else {
            (TITLE_FACE, geo.px(36.0), 700)
        };
        c.text_in_box(mx0, mx1, geo.y(432.0), &v.words.reset_title, modal_title, theme.bright, DT_CENTER);
        c.hairline_center_fade(
            geo.x(dx0 + 64.0),
            geo.y(468.0),
            geo.x(dx1 - 64.0),
            geo.y(468.0) + geo.s(2.0).max(1.0),
            theme.accent,
            0.10,
            0.90,
        );
        let mut ty = 516.0f32;
        for l in c.wrap(&v.words.reset_text, help_font, mx1 - mx0) {
            c.text_in_box(mx0, mx1, geo.y(ty), &l, help_font, (0xD4, 0xD8, 0xE3), DT_CENTER);
            ty += 34.0;
        }
        let mut rgt = geo.x(dx1 - 52.0);
        rgt = foot_button_rockstar(&mut c, geo, theme, rgt, geo.y(644.0), &v.words.no, 'B', v.pad, v.arabic);
        rgt -= geo.s(30.0);
        foot_button_rockstar(&mut c, geo, theme, rgt, geo.y(644.0), &v.words.yes, 'A', v.pad, v.arabic);
    }

    // Classic GTA V PC Restart Confirmation Modal dimmed cleanly over the settings panel
    if v.restart_confirm.is_some() {
        c.rect(0.0, 0.0, w as f32, h as f32, (0x06, 0x07, 0x0C), 0.72, true);
        draw_restart_modal(&mut c, geo, theme, v);
    }

    Some((w, h, c.finish()))
}

/// The picture of `v` for an output `w` x `h`.
fn paint(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    if w < 64 || h < 36 {
        return None;
    }
    if v.restart_modal_only {
        return paint_restart_modal_standalone(v, w, h);
    }
    if v.in_tab {
        return paint_in_tab(v, w, h);
    }
    if v.aaa_theme {
        return paint_aaa_standalone(v, w, h);
    }
    let theme = DEBUG_THEME;
    let mut c = Canvas::new(w, h, v.chinese, v.arabic)?;
    let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    let geo = Geo { k, ox: (w as f32 - 1920.0 * k) / 2.0, oy: (h as f32 - 1080.0 * k) / 2.0, text: v.text };
    // The background gradient, see-through.
    {
        let alpha = (255.0 * (1.0 - f32::from(v.see) / 100.0)).round() as u8;
        let (fw, fh) = ((w.max(2) - 1) as f32, (h.max(2) - 1) as f32);
        let px = c.px();
        for y in 0..h as usize {
            let t = y as f32 / fh;
            let (l, r) = (mix_rgb(theme.bg_tl, theme.bg_bl, t), mix_rgb(theme.bg_tr, theme.bg_br, t));
            for x in 0..w as usize {
                let col = mix_rgb(l, r, x as f32 / fw);
                let i = (y * w as usize + x) * 4;
                px[i..i + 4].copy_from_slice(&[col.2, col.1, col.0, alpha]);
            }
        }
    }
    let line_t = geo.s(1.5).max(1.0);
    let tab_font = (TITLE_FACE, geo.px(27.0), 400);
    let heading_font = (HEAD_FACE, geo.px(35.0), 400);
    let label_font = (BODY_FACE, geo.px(24.0), 400);
    let help_font = (BODY_FACE, geo.px(25.0), 400);
    let help_strong = (BODY_FACE, geo.px(25.0), 600);

    // The title and the tabs.
    c.text(geo.x(33.0), geo.y(45.0), &v.title, (TITLE_FACE, geo.px(37.0), 400), theme.text);
    // Tab bar: each tab a slanted pill, active tab solid with dark ink.
    let (ty0, ty1) = (geo.y(77.0), geo.y(112.0));
    let tmid = (ty0 + ty1) / 2.0;
    let (key_l, key_r) = if v.pad { ("LB", "RB") } else { ("Q", "E") };
    let (room0, room1) = (geo.x(76.0), geo.x(985.0));
    let (pad_x, gap, slant, fade) = (geo.s(15.0), geo.s(6.0), geo.s(6.0), geo.s(56.0));
    let widths: Vec<f32> = v.tabs.iter().map(|n| c.width(n, tab_font) + 2.0 * pad_x).collect();
    let mut starts = Vec::with_capacity(widths.len());
    let mut x = 0.0;
    for wd in &widths {
        starts.push(x);
        x += wd + gap;
    }
    let row_len = x - gap;
    let room = room1 - room0;
    let shown_end = starts[v.tab] + widths[v.tab] + if v.tab + 1 < widths.len() { fade } else { 0.0 };
    let shift = (shown_end - room).max(0.0).min((row_len - room).max(0.0));
    let (sx0, sx1) = (0u32, ((room1 + slant * 2.0 + geo.s(400.0)) as u32).min(w));
    let (sy0, sy1) = ((ty0.floor() as u32).saturating_sub(1), (ty1.ceil() as u32 + 1).min(h));
    let ground: Vec<[u8; 4]> = {
        let bits = c.px();
        (sy0..sy1)
            .flat_map(|y| (sx0..sx1).map(move |x| (x, y)))
            .map(|(x, y)| {
                let i = ((y * w + x) * 4) as usize;
                [bits[i], bits[i + 1], bits[i + 2], bits[i + 3]]
            })
            .collect()
    };
    for (i, name) in v.tabs.iter().enumerate() {
        let x0 = room0 + starts[i] - shift;
        let x1 = x0 + widths[i];
        if x1 <= room0 - slant || x0 >= room1 + slant {
            continue;
        }
        let active = i == v.tab;
        let (hh, s) = (ty1 - ty0, slant);
        let pill_rgb = if active { theme.tab_active } else { theme.text };
        c.shape((x0 - s, ty0, x1 + s, ty1), pill_rgb, if active { 1.0 } else { 0.12 }, true, |px, py| {
            let off = s * ((py - ty0) / hh - 0.5);
            (x0 - off - px).max(px - (x1 - off)).max(ty0 - py).max(py - ty1)
        });
        let tw = c.width(name, tab_font);
        c.text(x0 + (widths[i] - tw) / 2.0, tmid, name, tab_font, if active { theme.ink } else { theme.text });
    }
    let (hidden_l, hidden_r) = (shift > 0.5, row_len - shift > room + 0.5);
    {
        let out = c.px();
        for y in sy0..sy1 {
            for x in sx0..sx1 {
                let fx = x as f32 + 0.5;
                let back = if fx < room0 || fx > room1 {
                    1.0
                } else if hidden_r && fx > room1 - fade {
                    (fx - (room1 - fade)) / fade
                } else if hidden_l && fx < room0 + fade {
                    ((room0 + fade) - fx) / fade
                } else {
                    0.0
                };
                if back > 0.0 {
                    let g = ground[((y - sy0) * (sx1 - sx0) + (x - sx0)) as usize];
                    let (i, k) = (((y * w + x) * 4) as usize, back.min(1.0));
                    for b in 0..3 {
                        out[i + b] = (f32::from(out[i + b]) * (1.0 - k) + f32::from(g[b]) * k).round() as u8;
                    }
                    out[i + 3] = g[3].max(out[i + 3]);
                }
            }
        }
    }
    let right_key = (room0 + row_len.min(room) + geo.s(35.0)).min(room1 + geo.s(35.0));
    for (kname, kx) in [(key_l, geo.x(48.0)), (key_r, right_key)] {
        let kf = (HEAD_FACE, geo.px(19.0), 700);
        let kw = c.width(kname, kf);
        let (bw, bh) = ((kw + geo.s(12.0)).max(geo.s(30.0)), geo.s(22.0));
        c.rect(kx - bw / 2.0, tmid - bh / 2.0, kx + bw / 2.0, tmid + bh / 2.0, theme.text, 1.0, true);
        c.text(kx - kw / 2.0, tmid, kname, kf, theme.ink);
    }

    let (top, bottom) = (LIST_TOP, LIST_BOTTOM);
    let ys = &v.layout.bounds;
    let scroll = v.layout.scroll;
    let content_end = ys.last().map_or(top, |&(_, end)| end);
    let (lx0, lx1): (f32, f32) = (33.0, 970.0);
    let arrow_right = 925.0;
    let yes_no = (t("menu.choice.on"), t("menu.choice.off"));
    let mut counter = (0, 0);
    for (i, (l, &(y0, y1))) in v.lines.iter().zip(ys).enumerate() {
        if matches!(l, Line::Row { .. }) {
            counter.1 += 1;
            if i == v.picked {
                counter.0 = counter.1;
            }
        }
        let (y0, y1) = (y0 - scroll, y1 - scroll);
        if y0 < top - 0.5 || y1 > bottom + 0.5 {
            continue;
        }
        if matches!(l, Line::Heading(_)) && ys.get(i + 1).is_some_and(|&(_, next)| next - scroll > bottom + 0.5) {
            continue;
        }
        let mid = geo.y((y0 + y1) / 2.0);
        match l {
            Line::Heading(title) => c.text(geo.x(lx0), geo.y(y0 + 35.0), title, heading_font, theme.text),
            Line::Row { label, value, values, control, dim, pending } => {
                let picked = i == v.picked;
                let ink = if picked { theme.ink } else if *dim { theme.dim } else { theme.text };
                if picked {
                    c.gradient(geo.x(lx0), geo.y(y0 + 2.0), geo.x(lx1), geo.y(y1 - 2.0), theme.row_hi, theme.row_lo);
                } else {
                    c.rect(geo.x(lx0), geo.y(y1) - line_t, geo.x(950.0), geo.y(y1), theme.text, theme.divider_alpha, false);
                }
                if *pending {
                    c.disc(geo.x(lx0 + 7.0), mid, geo.s(3.5), if picked { theme.ink } else { theme.accent });
                }
                let label = c.fitted(label, label_font, geo.s(520.0));
                c.text(geo.x(lx0 + 16.0), mid, &label, label_font, ink);
                let label_end = geo.x(lx0 + 16.0) + c.width(&label, label_font);
                draw_control(&mut c, geo, theme, *control, value, values, mid, arrow_right, picked, *dim, label_font, label_end, yes_no);
            }
        }
    }
    if counter.0 > 0 {
        let (cf, cy) = ((BODY_FACE, geo.px(23.0), 400), geo.y(879.0));
        let here = counter.0.to_string();
        let rest = format!("  /  {}", counter.1);
        c.text(geo.x(lx0), cy, &here, cf, theme.text);
        let hw = c.width(&here, cf);
        c.text(geo.x(lx0) + hw, cy, &rest, cf, theme.dim);
    }
    let total = content_end - top;
    if total > bottom - top + 0.5 {
        let (bx0, bx1) = (geo.x(978.0), geo.x(985.0));
        let shown = (bottom - top) / total;
        let t0 = top + (bottom - top) * (scroll / total);
        let t1 = (t0 + (bottom - top) * shown).min(bottom);
        c.rect(bx0, geo.y(t0), bx1, geo.y(t1), theme.accent, 0.45, true);
    }

    // The help on the right: title level with the first heading, accent line under it.
    let (hx0, hx1): (f32, f32) = (1182.0, 1869.0);
    let mut hy = top;
    c.text(geo.x(hx0), geo.y(hy + 35.0), &v.help_title, heading_font, theme.text);
    c.rect(geo.x(hx0), geo.y(hy + 63.0), geo.x(hx1), geo.y(hy + 63.0) + line_t, theme.accent, 0.9, true);
    hy += 109.0;
    let step = 39.0;
    for l in c.wrap(&v.help_text, help_font, geo.s(hx1 - hx0)) {
        c.text(geo.x(hx0), geo.y(hy), &l, help_font, theme.text);
        hy += step;
    }
    if v.options.len() > 1 {
        hy += 18.0;
        c.text(geo.x(hx0), geo.y(hy), &v.words.options, help_strong, theme.text);
        hy += 40.0;
        for (n, (o, current)) in v.options.iter().enumerate() {
            if hy > 960.0 {
                break;
            }
            if v.choosing == Some(n) {
                c.rect(geo.x(hx0), geo.y(hy - 19.0), geo.x(hx1), geo.y(hy + 19.0), theme.text, 0.18, true);
                c.rect(geo.x(hx0), geo.y(hy - 19.0), geo.x(hx0 + 6.0), geo.y(hy + 19.0), theme.accent, 0.95, true);
            }
            c.text(
                geo.x(hx0 + 26.0),
                geo.y(hy),
                o,
                if *current { help_strong } else { help_font },
                if *current { theme.accent } else { theme.text },
            );
            hy += 38.0;
        }
    }
    if !v.notes.is_empty() {
        hy += 18.0;
        for note in &v.notes {
            let (warn, plain) = note.split_once('\t').unwrap_or((note.as_str(), ""));
            for (part, ink, f) in [(warn, theme.accent, (BODY_FACE, geo.px(23.0), 400)), (plain, theme.text, help_font)] {
                for l in c.wrap(part, f, geo.s(hx1 - hx0)) {
                    if hy > 990.0 {
                        break;
                    }
                    c.text(geo.x(hx0), geo.y(hy), &l, f, ink);
                    hy += step;
                }
            }
        }
    }

    // The foot: what the menu says, and the buttons.
    let foot_mid = geo.y(1036.0);
    let foot_px = geo.px(30.0);
    let mut right = geo.x(1884.0);
    for (word, key) in v.words.buttons.iter().rev() {
        right = foot_button(&mut c, geo, theme, right, foot_mid, word, *key, v.pad, foot_px);
        right -= geo.s(36.0);
    }
    if let Some(note) = &v.foot_note {
        let f = (BODY_FACE, geo.px(24.0), 400);
        let beside = right - geo.x(33.0);
        let (mid, room) = if c.width(note, f) <= beside { (foot_mid, beside) } else { (geo.y(990.0), geo.s(1851.0)) };
        let note = c.fitted(note, f, room);
        c.text(geo.x(33.0), mid, &note, f, theme.accent);
    }

    // Reset the tab? Over all of it.
    if v.ask_reset {
        c.rect(0.0, 0.0, w as f32, h as f32, theme.reset_bg, 1.0, true);
        let big = (HEAD_FACE, geo.px(80.0), 400);
        let mut yy = 448.0;
        for l in c.wrap(&v.words.reset_title, big, geo.s(900.0)) {
            c.text(geo.x(480.0), geo.y(yy), &l, big, theme.text);
            yy += 86.0;
        }
        let ly = yy - 86.0 + 53.0;
        c.gradient(geo.x(480.0), geo.y(ly), geo.x(1130.0), geo.y(ly) + geo.s(2.0).max(1.0), theme.accent, mix_rgb(theme.accent, theme.reset_bg, 0.8));
        let mut ty = ly + 45.0;
        for l in c.wrap(&v.words.reset_text, help_font, geo.s(620.0)) {
            c.text(geo.x(480.0), geo.y(ty), &l, help_font, theme.text);
            ty += 39.0;
        }
        let mut right = geo.x(1884.0);
        right = foot_button(&mut c, geo, theme, right, foot_mid, &v.words.no, 'B', v.pad, foot_px);
        right -= geo.s(36.0);
        foot_button(&mut c, geo, theme, right, foot_mid, &v.words.yes, 'A', v.pad, foot_px);
    }
    if v.restart_confirm.is_some() {
        c.rect(0.0, 0.0, w as f32, h as f32, (0x06, 0x07, 0x0C), 0.72, true);
        draw_restart_modal(&mut c, geo, AAA_THEME, v);
    }
    Some((w, h, c.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untested_tabs() {
        assert_eq!(untested_tab("shadow_soft_shadows"), 1);
        assert_eq!(untested_tab("rt_local_shadows"), 1);
        assert_eq!(untested_tab("water_quality"), 3);
        assert_eq!(untested_tab("texture_distance_hd_models"), 2);
        assert_eq!(untested_tab("object_detail_distance"), 2);
        assert_eq!(untested_tab("lighting_quality"), 0);
    }

    #[test]
    fn the_display_tab_has_the_hdr_and_screen_effect_rows_and_each_is_an_option() {
        let display = LAYOUT.iter().find(|(tab, _)| *tab == "look.tab.display").expect("display tab");
        let section = |title: &str| display.1.iter().find(|(t, _)| *t == title).map(|(_, keys)| *keys);
        assert_eq!(section("look.section.hdr"), Some(&["hdr", "hdr_paper_white", "hdr_peak_nits"][..]));
        assert_eq!(section("look.section.effects"), Some(&["vignette", "film_grain", "lens_flares"][..]));
        for key in ["hdr", "hdr_paper_white", "hdr_peak_nits", "vignette", "film_grain", "lens_flares", "motion_blur"] {
            assert!(larp_game::settings::SETTINGS.iter().any(|s| s.key == key), "{key} is no option");
            assert!(
                LAYOUT.iter().flat_map(|(_, sections)| sections.iter()).any(|(_, keys)| keys.contains(&key)),
                "{key} has no row"
            );
        }
    }

    #[test]
    fn the_display_tab_has_the_weather_fix_row_and_it_is_an_option() {
        let display = LAYOUT.iter().find(|(tab, _)| *tab == "look.tab.display").expect("display tab");
        let section = display.1.iter().find(|(title, _)| *title == "look.section.weather").map(|(_, keys)| *keys);
        assert_eq!(section, Some(&["weather_fix"][..]));
        assert!(larp_game::settings::SETTINGS.iter().any(|s| s.key == "weather_fix"), "weather_fix is no option");
        // Its strings are in the catalog (every locale has every English key: `larp_core::i18n`).
        for key in ["look.section.weather", "setting.weather_fix.label", "setting.weather_fix.about"] {
            assert_ne!(larp_core::i18n::text(key), key, "{key} has no text");
        }
    }

    #[test]
    fn controls_tab_includes_keyboard_driving_toggle() {
        let controls = LAYOUT
            .iter()
            .find(|(tab, _)| *tab == "look.tab.controls")
            .expect("controls tab");
        assert!(
            controls
                .1
                .iter()
                .any(|(_, items)| items.contains(&"*keyboard_driving"))
        );
    }

    fn row(label: &str, control: Control) -> Line {
        Line::Row {
            label: label.into(),
            value: "b".into(),
            values: vec!["a".into(), "b".into()],
            control,
            dim: false,
            pending: true,
        }
    }

    fn sample(ask_reset: bool) -> View {
        let lines = vec![Line::Heading("H".into()), row("one", Control::Choice), row("two", Control::Switch(true))];
        View {
            layout: ListLayout::new(&lines, 1, 0.0),
            chinese: false,
            arabic: false,
            aaa_theme: true,
            in_tab: false,
            restart_modal_only: false,
            restart_confirm: None,
            title: "SETTINGS".into(),
            tabs: (0..7).map(|i| format!("TAB NUMBER {i}")).collect(),
            tab: 5,
            lines,
            picked: 1,
            help_title: "T".into(),
            help_text: "some help text that wraps".into(),
            options: vec![("a".into(), true), ("b".into(), false)],
            choosing: None,
            notes: vec!["note\tplain".into()],
            foot_note: Some("pending".into()),
            pad: false,
            ask_reset,
            see: 20,
            text: 1.0,
            words: Words {
                options: "Options".into(),
                buttons: [('Y', "RESET ALL"), ('X', "RESET"), ('T', "TAB"), ('A', "SELECT"), ('B', "BACK")].map(|(k, w)| (w.to_owned(), k)),
                reset_title: "RESET?".into(),
                reset_text: "text".into(),
                yes: "YES".into(),
                no: "NO".into(),
                restart_modal: restart_modal_words(false),
            },
        }
    }

    #[test]
    fn ray_reconstruction_is_unused_when_upscaler_is_not_dlss_or_default() {
        use crate::settings::{Opt, SETTINGS, file};
        let mut state = State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: SETTINGS.iter().map(|def| Opt {
                def, wanted: None, running: None, queued: None, title: None, env: None,
            }).collect(),
            menu: Default::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let up_idx = state.opts.iter().position(|o| o.def.key == "upscaler").unwrap();
        let rr_idx = state.opts.iter().position(|o| o.def.key == "ray_reconstruction").unwrap();
        // Default upscaler: RR active.
        assert!(!unused(&state, &state.opts[rr_idx]));
        // Explicit DLSS (choice value 1.0): RR active.
        let dlss_pick = state.opts[up_idx].def.choices.iter().position(|c| c.text == "dlss");
        state.opts[up_idx].wanted = dlss_pick;
        assert!(!unused(&state, &state.opts[rr_idx]));
        // off, fsr, dittosr: RR dimmed/unused.
        for choice in ["off", "fsr", "dittosr"] {
            state.opts[up_idx].wanted = state.opts[up_idx].def.choices.iter().position(|c| c.text == choice);
            assert!(unused(&state, &state.opts[rr_idx]), "RR should be dimmed for upscaler={choice}");
        }
    }

    #[test]
    fn moving_up_from_the_bottom_moves_the_highlight_inside_the_list() {
        let _held = crate::settings::test_globals();
        use crate::settings::{Opt, SETTINGS, file};
        let mut state = State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: SETTINGS.iter().map(|def| Opt {
                def, wanted: None, running: None, queued: None, title: None, env: None,
            }).collect(),
            menu: Default::default(),
            manager: None,
            live: false,
            applied: false,
        };
        // Up on the first option wraps to the last one in the single AAA list.
        act_on(&mut state, UP);
        let last = view(&mut state);
        let bottom = if last.in_tab { IN_TAB_LIST_BOTTOM } else { LIST_BOTTOM };
        assert_eq!(last.layout.bounds[last.picked].1 - last.layout.scroll, bottom);
        act_on(&mut state, UP);
        let up = view(&mut state);
        assert!(up.picked < last.picked);
        assert_eq!(up.layout.scroll, last.layout.scroll);
        assert!(up.layout.bounds[up.picked].1 - up.layout.scroll < bottom);
    }

    #[test]
    fn scrolling_up_keeps_the_heading_with_its_first_row() {
        let mut lines = vec![row("option", Control::Choice); 24];
        lines[9] = Line::Heading("section".into());
        let bottom = ListLayout::new(&lines, 23, 0.0);
        let up = ListLayout::new(&lines, 10, bottom.scroll);
        assert_eq!(up.bounds[9].0 - up.scroll, LIST_TOP);
        let short = ListLayout::new(&lines[..3], 2, up.scroll);
        assert_eq!(short.scroll, 0.0);
    }

    #[test]
    fn paints() {
        for ask in [false, true] {
            let (w, h, px) = paint(&sample(ask), 1280, 720).expect("painted");
            assert_eq!(px.len(), (w * h) as usize);
            assert!(px.iter().any(|p| p[3] == 255));
        }
        // The background is see-through.
        let (_, _, px) = paint(&sample(false), 1280, 720).unwrap();
        assert!(px.iter().any(|p| p[3] == 204));
    }

    #[test]
    fn the_tab_shown_is_solid_on_a_see_through_background() {
        let mut v = sample(false);
        (v.tab, v.see) = (0, 80);
        let (w, _, px) = paint(&v, 1920, 1080).expect("painted");
        // Inside the first tab, left of its name: solid Rockstar White pill (#F4F6FA) on AAA theme.
        assert_eq!(px[(80 * w + 84) as usize], [0xF4, 0xF6, 0xFA, 255]);
    }

    #[test]
    fn aaa_graphics_catalog_excludes_emulator_clutter_and_filters_vendor_latency() {
        use crate::settings::{Opt, SETTINGS, file};
        use larp_gpu::hwinfo::Vendor;

        let state = State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: SETTINGS.iter().map(|def| Opt {
                def, wanted: None, running: None, queued: None, title: None, env: None,
            }).collect(),
            menu: Default::default(),
            manager: None,
            live: false,
            applied: false,
        };

        let amd_tabs = tabs_for(&state, false, Vendor::Amd);
        assert_eq!(amd_tabs.len(), 3, "AAA mode has 3 native Rockstar tabs: Display, Performance, Graphics");
        let amd_tab_names: Vec<&str> = amd_tabs.iter().map(|t| t.name).collect();
        assert_eq!(amd_tab_names, vec!["Display", "Performance", "Graphics"]);
        let collect_keys = |tabs: &[Tab]| -> Vec<&'static str> {
            tabs.iter()
                .flat_map(|t| t.sections.iter())
                .flat_map(|s| s.items.iter())
                .filter_map(|it| match *it {
                    Item::Opt(o) => Some(state.opts[o].def.key),
                    Item::Start(i) => Some(super::super::extra::STARTS[i].key),
                    Item::Recommend => Some("*recommend"),
                    Item::Style => Some("*style"),
                    Item::Console => Some("*console"),
                    Item::See => Some("*see"),
                    Item::Text => Some("*text"),
                    Item::Heap => Some("*heap"),
                    Item::Export => Some("*export"),
                    Item::Import => Some("*import"),
                    Item::Restart => Some("*restart"),
                    Item::KeyboardDriving => Some("*keyboard_driving"),
                })
                .collect()
        };
        let amd_keys = collect_keys(&amd_tabs);
        assert!(amd_keys.contains(&"antilag2"), "AMD shows Anti-Lag 2");
        assert!(!amd_keys.contains(&"reflex"), "AMD hides NVIDIA Reflex");
        assert!(amd_keys.contains(&"ray_reconstruction"));
        assert!(amd_keys.contains(&"display_mode"));
        assert!(amd_keys.contains(&"*recommend"));
        assert!(amd_keys.contains(&"vrs_enabled"));

        let nv_tabs = tabs_for(&state, false, Vendor::Nvidia);
        assert_eq!(nv_tabs.len(), 3);
        let nv_keys = collect_keys(&nv_tabs);
        assert!(nv_keys.contains(&"reflex"), "NVIDIA shows Reflex");
        assert!(!nv_keys.contains(&"antilag2"), "NVIDIA hides AMD Anti-Lag 2");

        // Every emulator/debug/unread item must be absent from AAA Graphics mode.
        for forbidden in [
            "*console", "*style", "*see", "*text", "*export", "*import", "*restart", "*heap",
            "stream_budget", "card_budget", "nvapi_cvv", "fg_backend", "mfg_unlocker",
            "advisor", "panel_shown", "perf_overlay", "stretch", "weather_fix",
            "first_person", "*keyboard_driving", "controls", "prompts", "ds_triggers",
            "haptics_gain", "hud_placement", "hud_scale", "desired_fps",
            "graphics_quality_preset", "texture_quality", "sharpen_intensity",
            "async_compute_enabled", "transfer_queues_enabled", "map_msaa",
            "timecycle_quality", "small_cull_threshold", "texture_upgrades_a_frame",
            "texture_streaming_quality", "texture_level_bias", "decoration_texture_shift",
            "lens_flares_screen_res_div_exponent", "motion_blur_limit", "ssro_sample_count",
            "damage_models_enabled", "imposter_quality", "vehicle_lod_bias", "vehicle_hd_count",
            "hair_gpu_memory_budget", "world_height_shadow_quality",
            "directional_screen_space_shadow_quality", "volumetrics_raymarch_resolution_unclamped",
            "water_reflection_res_x", "water_reflection_res_y", "water_surface_wave_sim_quality",
            "tree_tessellation_enabled", "shadow_alpha_tinted_shadows", "people_texture_limit",
            "vehicle_texture_limit", "weapon_texture_limit", "texture_distance_all",
            "texture_distance_hd_models",
        ] {
            assert!(!amd_keys.contains(&forbidden), "AAA menu leaked forbidden item: {forbidden}");
            assert!(!nv_keys.contains(&forbidden), "AAA menu leaked forbidden item: {forbidden}");
        }
        // Every AAA tab, section, and key listed must resolve cleanly AND have explicit Arabic + English copy.
        for (tab_name, sections) in AAA_TABS {
            assert_ne!(aaa_tab_title(tab_name, true), *tab_name, "missing Arabic tab title for {tab_name}");
            assert_ne!(aaa_tab_title(tab_name, false), *tab_name, "missing uppercase English tab title for {tab_name}");
            for (sec, keys) in *sections {
                assert_ne!(aaa_section_title(sec, true), *sec, "missing Arabic heading for {sec}");
                for &k in *keys {
                    let copy_key = k.strip_prefix('+').unwrap_or(k);
                    assert!(aaa_option_copy(copy_key, true).is_some(), "missing Arabic copy for {copy_key}");
                    assert!(aaa_option_copy(copy_key, false).is_some(), "missing English copy for {copy_key}");
                    if k == "*recommend" || k == "+display_mode" {
                        continue;
                    }
                    assert!(
                        SETTINGS.iter().any(|s| s.key == k),
                        "AAA_TABS key {k} missing from SETTINGS"
                    );
                }
            }
        }
    }

    fn write_rgba_png(path: &std::path::Path, w: u32, h: u32, px: &[[u8; 4]]) {
        fn crc32(data: &[u8]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in data {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if (c & 1) != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
                }
            }
            !c
        }
        fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
            out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            out.extend_from_slice(tag);
            out.extend_from_slice(payload);
            let mut crc_in = Vec::with_capacity(4 + payload.len());
            crc_in.extend_from_slice(tag);
            crc_in.extend_from_slice(payload);
            out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
        }
        let mut raw = Vec::with_capacity((h as usize) * (1 + (w as usize) * 4));
        for y in 0..h as usize {
            raw.push(0); // filter = None
            for x in 0..w as usize {
                raw.extend_from_slice(&px[y * (w as usize) + x]);
            }
        }
        let mut buf = vec![0u8; zlib_rs::compress_bound(raw.len())];
        let (compressed, rc) = zlib_rs::compress_slice(&mut buf, &raw, zlib_rs::DeflateConfig::default());
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", compressed);
        chunk(&mut png, b"IEND", &[]);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(path, png).expect("write PNG preview");
    }

    #[test]
    fn arabic_in_tab_menu_has_zero_jargon_transparent_top_and_opaque_body() {
        use crate::settings::{Opt, SETTINGS, file};
        let _held = crate::settings::test_globals();
        struct ResetLang;
        impl Drop for ResetLang {
            fn drop(&mut self) {
                set_arabic_override_for_test(None);
                menu::set_f10_debug_override_for_test(None);
            }
        }
        let _reset = ResetLang;
        menu::set_f10_debug_override_for_test(Some(false));
        set_arabic_override_for_test(Some(true));

        let mut state = State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: SETTINGS.iter().map(|def| {
                let title = match def.key {
                    "global_illumination_quality" | "reflection_quality" => Some(2.0),
                    "frame_rate" => Some(60.0),
                    "gamma" => Some(15.0),
                    _ => None,
                };
                Opt { def, wanted: None, running: None, queued: None, title, env: None }
            }).collect(),
            menu: Default::default(),
            manager: None,
            live: true,
            applied: true,
        };
        state.menu.in_tab = true;
        state.menu.look.pad = true;
        // Pick Tab 1 ("الأداء") row 1 (`upscaler_mode`) for a rich multi-choice Arabic preview.
        state.menu.look.tab = 1;
        state.menu.look.row = vec![0, 1, 0];

        let v = view(&mut state);
        assert!(v.in_tab);
        assert!(v.arabic);
        assert_eq!(v.tabs.len(), 3);
        assert_eq!(v.tabs, vec!["الشاشة", "الأداء", "الرسوميات"]);

        // Verify ZERO emulator jargon anywhere in labels, values, choices, or notes.
        let check_clean = |s: &str| {
            for bad in ["Default (Larp)", "title (", "F9", "F10", "larp.exe", "1.0.2.1"] {
                assert!(!s.contains(bad), "emulator jargon '{bad}' leaked into AAA Arabic UI: '{s}'");
            }
        };
        for line in &v.lines {
            match line {
                Line::Heading(h) => check_clean(h),
                Line::Row { label, value, values, .. } => {
                    check_clean(label);
                    check_clean(value);
                    for x in values {
                        check_clean(x);
                    }
                }
            }
        }
        check_clean(&v.help_title);
        check_clean(&v.help_text);
        for (o, _) in &v.options {
            check_clean(o);
        }
        for n in &v.notes {
            check_clean(n);
        }

        let (w, h, px) = paint(&v, 1920, 1080).expect("painted 1920x1080 in-tab Arabic panel");
        assert_eq!((w, h), (1920, 1080));
        // Top 0..162 px MUST be 100% transparent so GTA VI's real Settings top bar shows untouched.
        for y in 0..162usize {
            for x in (0..1920usize).step_by(17) {
                assert_eq!(px[y * 1920 + x], [0, 0, 0, 0], "pixel ({x},{y}) above cutout must be transparent");
            }
        }
        // Body 162..1080 px MUST be 100% opaque (alpha == 255).
        for y in (162..1080usize).step_by(13) {
            for x in (0..1920usize).step_by(19) {
                assert_eq!(px[y * 1920 + x][3], 255, "pixel ({x},{y}) below cutout must be opaque");
            }
        }
        if let Some(out) = std::env::var_os("LARP_PREVIEW_PNG") {
            write_rgba_png(std::path::Path::new(&out), w, h, &px);
        }
    }

    #[test]
    fn arabic_aaa_env_locked_option_note_never_leaks_env_var_or_english() {
        use crate::settings::{Opt, SETTINGS, file};
        let _held = crate::settings::test_globals();
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                set_arabic_override_for_test(None);
                menu::set_f10_debug_override_for_test(None);
            }
        }
        let _reset = Reset;
        menu::set_f10_debug_override_for_test(Some(false));
        set_arabic_override_for_test(Some(true));

        let mut state = State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: SETTINGS.iter().map(|def| {
                let env = (def.key == "resolution").then(|| ("LARP_RESOLUTION", "3840x2160".to_owned(), 0.0));
                Opt { def, wanted: None, running: None, queued: None, title: None, env }
            }).collect(),
            menu: Default::default(),
            manager: None,
            live: true,
            applied: true,
        };
        state.menu.in_tab = true;
        // Row 1 is `resolution` (row 0 is `+display_mode`).
        state.menu.look.row = vec![1];
        act_on(&mut state, RIGHT);
        let ar_note = state.menu.note.as_deref().expect("arabic env-lock note set");
        assert_eq!(ar_note, "هذا الإعداد مثبّت من ملف الإطلاق.");
        assert!(!ar_note.contains("LARP_"));
        assert!(!ar_note.contains("Fixed by"));

        // Verify clean AAA English note as well.
        set_arabic_override_for_test(Some(false));
        act_on(&mut state, LEFT);
        let en_note = state.menu.note.as_deref().expect("english env-lock note set");
        assert_eq!(en_note, "Locked by launch configuration.");
        assert!(!en_note.contains("LARP_"));
    }

    #[test]
    fn arabic_aaa_choice_value_formats_all_nits_and_ev_options() {
        use crate::settings::SETTINGS;

        for key in ["hdr_paper_white", "hdr_peak_nits"] {
            let def = SETTINGS.iter().find(|s| s.key == key).expect("HDR nits setting");
            assert!(!def.choices.is_empty());
            for choice in def.choices {
                assert_eq!(
                    aaa_choice_value(key, choice.text, true),
                    format!("{} شمعة", choice.text),
                    "{key} choice {:?} must format with Arabic nits",
                    choice.text
                );
            }
        }
        assert_eq!(aaa_choice_value("hdr_paper_white", "150 nits", true), "150 شمعة");
        assert_eq!(aaa_choice_value("hdr_peak_nits", "1000 nits", true), "1000 شمعة");
        assert_eq!(aaa_choice_value("hdr_peak_nits", "the display's own", true), "افتراضي");

        let exp = SETTINGS.iter().find(|s| s.key == "exposure").expect("exposure setting");
        assert!(!exp.choices.is_empty());
        for choice in exp.choices {
            assert_eq!(
                aaa_choice_value("exposure", choice.text, true),
                format!("{} EV", choice.text),
                "exposure choice {:?} must format cleanly in Arabic",
                choice.text
            );
        }
        assert_eq!(aaa_choice_value("exposure", "0.0 EV", true), "0.0 EV");
        assert_eq!(aaa_choice_value("exposure", "-1.25 ev", true), "-1.25 EV");
    }

    #[test]
    fn arabic_vice_ini_and_menu_lang_override_rules() {
        assert_eq!(parse_menu_lang_arabic(Some("ar")), Some(true));
        assert_eq!(parse_menu_lang_arabic(Some("ar-SA")), Some(true));
        assert_eq!(parse_menu_lang_arabic(Some("en")), Some(false));
        assert_eq!(parse_menu_lang_arabic(Some("en-US")), Some(false));
        assert_eq!(parse_menu_lang_arabic(Some("   ")), None);
        assert_eq!(parse_menu_lang_arabic(None), None);

        assert!(!arabic_vice_ini_enabled("Enabled = 0\n"));
        assert!(!arabic_vice_ini_enabled("[General]\nEnabled = 0 ; off\n"));
        assert!(!arabic_vice_ini_enabled("\u{feff}[ArabicVice]\nenabled=false\n"));
        assert!(!arabic_vice_ini_enabled("[Settings]\nEnabled = off\n"));
        assert!(arabic_vice_ini_enabled("[General]\nEnabled = 1\n[Logging]\nEnabled = 0\n"));
        assert!(arabic_vice_ini_enabled("; Enabled = 0\n[General]\nFont = Cairo\n"));

        let base = std::env::temp_dir().join(format!(
            "larp_arabic_vice_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let dll = base.join("mods").join("ArabicVice.dll");
        let ini = base.join("mods").join("ArabicVice.ini");
        std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
        std::fs::write(&dll, b"").unwrap();
        assert!(arabic_vice_dll_active(&dll), "missing INI should treat present DLL as active");
        std::fs::write(&ini, "[General]\nEnabled = 0\n").unwrap();
        assert!(!arabic_vice_dll_active(&dll), "Enabled = 0 in ArabicVice.ini must disable auto-Arabic");
        std::fs::write(&ini, "[General]\nEnabled = 1\n").unwrap();
        assert!(arabic_vice_dll_active(&dll), "Enabled = 1 in ArabicVice.ini must keep Arabic active");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn aaa_standalone_has_three_rockstar_tabs_and_switches_cleanly() {
        use crate::settings::{Opt, SETTINGS, file};
        let _held = crate::settings::test_globals();
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                set_arabic_override_for_test(None);
                menu::set_f10_debug_override_for_test(None);
            }
        }
        let _reset = Reset;
        menu::set_f10_debug_override_for_test(Some(false));
        set_arabic_override_for_test(Some(false));

        let mut state = State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: SETTINGS.iter().map(|def| Opt {
                def, wanted: None, running: None, queued: None, title: None, env: None,
            }).collect(),
            menu: Default::default(),
            manager: None,
            live: true,
            applied: true,
        };
        state.menu.open = true;
        state.menu.in_tab = false;

        let v0 = view(&mut state);
        assert!(!v0.in_tab, "Landing Settings must NOT use in-tab cutout mode");
        assert!(v0.aaa_theme);
        assert_eq!(v0.see, 8);
        assert_eq!(v0.title, "SETTINGS");
        assert_eq!(v0.tabs, vec!["DISPLAY", "PERFORMANCE", "GRAPHICS"]);
        assert_eq!(v0.tab, 0);

        act_on(&mut state, NEXT_PAGE);
        assert_eq!(view(&mut state).tab, 1);
        act_on(&mut state, NEXT_PAGE);
        assert_eq!(view(&mut state).tab, 2);
        act_on(&mut state, NEXT_PAGE);
        assert_eq!(view(&mut state).tab, 0);
        act_on(&mut state, PREV_PAGE);
        assert_eq!(view(&mut state).tab, 2);

        set_arabic_override_for_test(Some(true));
        let ar = view(&mut state);
        assert!(ar.arabic);
        assert_eq!(ar.title, "الإعدادات");
        assert_eq!(ar.tabs, vec!["الشاشة", "الأداء", "الرسوميات"]);
    }

    #[test]
    fn aaa_standalone_paints_full_viewport_without_top_cutout_in_en_ar_and_ultrawide() {
        use crate::settings::{Opt, SETTINGS, file};
        let _held = crate::settings::test_globals();
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                set_arabic_override_for_test(None);
                menu::set_f10_debug_override_for_test(None);
            }
        }
        let _reset = Reset;
        menu::set_f10_debug_override_for_test(Some(false));

        let mut state = State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: SETTINGS.iter().map(|def| Opt {
                def, wanted: None, running: None, queued: None, title: None, env: None,
            }).collect(),
            menu: Default::default(),
            manager: None,
            live: true,
            applied: true,
        };
        state.menu.open = true;
        state.menu.in_tab = false;
        state.menu.look.pad = true;

        for (ar, w_req, h_req) in [(false, 1920u32, 1080u32), (true, 1920, 1080), (false, 3440, 1440)] {
            set_arabic_override_for_test(Some(ar));
            let v = view(&mut state);
            assert!(!v.in_tab);
            let (w, h, px) = paint(&v, w_req, h_req).expect("painted standalone Rockstar AAA view");
            assert_eq!((w, h), (w_req, h_req));
            // Top bar area MUST be painted (alpha >= 235, zero transparent top cutout).
            assert!(px[(12 * w + 12) as usize][3] >= 235, "top-left corner must not be transparent");
            assert!(px[(12 * w + w - 12) as usize][3] >= 235, "top-right corner must not be transparent");
            // Active tab pill renders solid crisp Rockstar white (#F4F6FA).
            assert!(px.contains(&[0xF4, 0xF6, 0xFA, 255]), "missing crisp white active tab pill");
        }
    }

    #[test]
    fn standalone_restart_modal_paints_translucent_veil_and_localized_buttons_in_en_and_ar() {
        use crate::settings::file;
        let _held = crate::settings::test_globals();
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                set_arabic_override_for_test(None);
                menu::set_f10_debug_override_for_test(None);
            }
        }
        let _reset = Reset;
        menu::set_f10_debug_override_for_test(Some(false));

        let mut state = State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: Vec::new(),
            menu: Default::default(),
            manager: None,
            live: true,
            applied: true,
        };
        state.menu.open = true;
        state.menu.restart_modal_only = true;
        state.menu.look.restart_confirm = Some(RestartChoice::RestartNow);

        // English strings + translucent veil around centered solid dialog card.
        set_arabic_override_for_test(Some(false));
        let v_en = view(&mut state);
        assert!(v_en.restart_modal_only);
        assert_eq!(v_en.words.restart_modal.title, "RESTART REQUIRED");
        assert_eq!(
            v_en.words.restart_modal.body,
            "Changes will take effect after restarting the game. Restart now?"
        );
        assert_eq!(
            v_en.words.restart_modal.buttons,
            ["Restart Now", "Restart Later", "Discard Changes"]
        );
        let (w, h, px) = paint(&v_en, 1920, 1080).expect("painted standalone EN restart modal");
        assert_eq!(px[(10 * w + 10) as usize], [0x08, 0x0A, 0x10, 165]);
        assert!(px[((h / 2) * w + (w / 2)) as usize][3] >= 250, "modal card center must be solid");

        // Arabic RTL strings + painting verification.
        set_arabic_override_for_test(Some(true));
        let v_ar = view(&mut state);
        assert!(v_ar.arabic);
        assert_eq!(v_ar.words.restart_modal.title, "يلزم إعادة التشغيل");
        assert_eq!(
            v_ar.words.restart_modal.body,
            "ستُطبَّق التغييرات بعد إعادة تشغيل اللعبة. هل تريد إعادة التشغيل الآن؟"
        );
        assert_eq!(
            v_ar.words.restart_modal.buttons,
            ["إعادة التشغيل الآن", "لاحقاً", "تجاهل التغييرات"]
        );
        let (w_ar, h_ar, px_ar) = paint(&v_ar, 1920, 1080).expect("painted standalone AR restart modal");
        assert_eq!(px_ar[(10 * w_ar + 10) as usize], [0x08, 0x0A, 0x10, 165]);
        assert!(px_ar[((h_ar / 2) * w_ar + (w_ar / 2)) as usize][3] >= 250);
    }

    #[test]
    fn restart_modal_triggers_only_for_modified_start_settings_and_handles_all_three_actions() {
        use crate::settings::{Opt, SETTINGS, file};
        let _held = crate::settings::test_globals();
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                set_arabic_override_for_test(None);
                menu::set_f10_debug_override_for_test(None);
                set_restart_test_hook(0);
            }
        }
        let _reset = Reset;
        menu::set_f10_debug_override_for_test(Some(false));
        set_arabic_override_for_test(Some(false));

        let temp_dir = std::env::temp_dir().join(format!(
            "larp_restart_modal_look_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let ini_path = temp_dir.join("settings.ini");
        std::fs::write(&ini_path, "resolution = 1920x1080\ngamma = 15\n").unwrap();

        let make_state = |ini: &std::path::Path| -> (State, usize, usize) {
            let text = std::fs::read_to_string(ini).unwrap_or_default();
            let parsed = file::File::parse(&text);
            let mut opts: Vec<Opt> = SETTINGS.iter().map(|def| Opt {
                def, wanted: None, running: None, queued: None, title: None, env: None,
            }).collect();
            let res_idx = opts.iter().position(|o| o.def.key == "resolution").unwrap();
            let gamma_idx = opts.iter().position(|o| o.def.key == "gamma").unwrap();
            let p1080 = opts[res_idx].def.choices.iter().position(|c| c.text == "1920x1080");
            let g15 = opts[gamma_idx].def.choices.iter().position(|c| c.text == "15");
            opts[res_idx].wanted = p1080;
            opts[res_idx].running = p1080;
            opts[gamma_idx].wanted = g15;
            opts[gamma_idx].running = g15;
            let mut s = State {
                path: ini.to_path_buf(),
                file: parsed,
                opts,
                menu: Default::default(),
                manager: None,
                live: true,
                applied: true,
            };
            s.menu.open = true;
            menu::snapshot_restart_settings(&mut s);
            (s, res_idx, gamma_idx)
        };

        // 1. Modifying ONLY a `When::Now` option (`gamma`) does NOT trigger the restart modal.
        let (mut s, _, gamma_idx) = make_state(&ini_path);
        let g20 = s.opts[gamma_idx].def.choices.iter().position(|c| c.text == "20");
        menu::change(&mut s, gamma_idx, g20);
        assert!(!menu::has_pending_restart_changes_in(&s));
        act_on(&mut s, BACK);
        assert!(s.menu.look.restart_confirm.is_none());
        assert!(!s.menu.open);

        // 2. Modifying a `When::Start` option (`resolution`) and reverting it back does NOT trigger modal.
        std::fs::write(&ini_path, "resolution = 1920x1080\ngamma = 15\n").unwrap();
        let (mut s, res_idx, _) = make_state(&ini_path);
        let orig_res = s.opts[res_idx].wanted;
        let p4k = s.opts[res_idx].def.choices.iter().position(|c| c.text == "3840x2160");
        menu::change(&mut s, res_idx, p4k);
        assert!(menu::has_pending_restart_changes_in(&s));
        menu::change(&mut s, res_idx, orig_res);
        assert!(!menu::has_pending_restart_changes_in(&s));
        act_on(&mut s, BACK);
        assert!(s.menu.look.restart_confirm.is_none());
        assert!(!s.menu.open);

        // 3. Modifying `resolution` + `gamma`, then choosing `Discard Changes` reverts ONLY `resolution`!
        std::fs::write(&ini_path, "resolution = 1920x1080\ngamma = 15\n").unwrap();
        let (mut s, res_idx, gamma_idx) = make_state(&ini_path);
        let orig_res = s.opts[res_idx].wanted;
        let p4k = s.opts[res_idx].def.choices.iter().position(|c| c.text == "3840x2160");
        let g20 = s.opts[gamma_idx].def.choices.iter().position(|c| c.text == "20");
        menu::change(&mut s, res_idx, p4k);
        menu::change(&mut s, gamma_idx, g20);
        act_on(&mut s, BACK);
        assert_eq!(s.menu.look.restart_confirm, Some(RestartChoice::RestartNow));
        assert!(s.menu.open);
        // Navigate LTR: RestartNow -> RestartLater -> DiscardChanges
        act_on(&mut s, RIGHT);
        assert_eq!(s.menu.look.restart_confirm, Some(RestartChoice::RestartLater));
        act_on(&mut s, RIGHT);
        assert_eq!(s.menu.look.restart_confirm, Some(RestartChoice::DiscardChanges));
        act_on(&mut s, CONFIRM);
        assert!(!s.menu.open);
        assert!(s.menu.look.restart_confirm.is_none());
        assert_eq!(s.opts[res_idx].wanted, orig_res, "Discard Changes must restore resolution");
        assert_eq!(s.opts[gamma_idx].wanted, g20, "Discard Changes must preserve live When::Now edits");
        let disk = std::fs::read_to_string(&ini_path).unwrap();
        assert!(disk.contains("resolution = 1920x1080"), "disk settings.ini must revert resolution: {disk}");
        assert!(disk.contains("gamma = 20"), "disk settings.ini must keep gamma: {disk}");

        // 4. Choosing `Restart Later` keeps the new `resolution` saved and closes cleanly.
        std::fs::write(&ini_path, "resolution = 1920x1080\ngamma = 15\n").unwrap();
        let (mut s, res_idx, _) = make_state(&ini_path);
        let p4k = s.opts[res_idx].def.choices.iter().position(|c| c.text == "3840x2160");
        menu::change(&mut s, res_idx, p4k);
        act_on(&mut s, BACK);
        assert_eq!(s.menu.look.restart_confirm, Some(RestartChoice::RestartNow));
        // Arabic RTL mirrors LEFT/RIGHT naturally (LEFT advances RestartNow -> RestartLater).
        set_arabic_override_for_test(Some(true));
        act_on(&mut s, LEFT);
        assert_eq!(s.menu.look.restart_confirm, Some(RestartChoice::RestartLater));
        act_on(&mut s, CONFIRM);
        assert!(!s.menu.open);
        assert_eq!(s.opts[res_idx].wanted, p4k);
        let disk = std::fs::read_to_string(&ini_path).unwrap();
        assert!(disk.contains("resolution = 3840x2160"), "Restart Later keeps new resolution: {disk}");

        // 5. Choosing `Restart Now` invokes restart; failure reports note without soft-lock, success closes cleanly.
        set_arabic_override_for_test(Some(false));
        std::fs::write(&ini_path, "resolution = 1920x1080\ngamma = 15\n").unwrap();
        let (mut s, res_idx, _) = make_state(&ini_path);
        let p4k = s.opts[res_idx].def.choices.iter().position(|c| c.text == "3840x2160");
        menu::change(&mut s, res_idx, p4k);
        act_on(&mut s, BACK);
        set_restart_test_hook(3); // simulate restart failure
        act_on(&mut s, CONFIRM);
        assert_eq!(restart_test_hook_state(), 4);
        assert!(s.menu.open, "failed restart keeps modal open so player can pick Restart Later");
        assert!(s.menu.note.as_deref().is_some_and(|n| n.contains("Automatic restart failed")));
        set_restart_test_hook(1); // simulate restart success
        act_on(&mut s, CONFIRM);
        assert_eq!(restart_test_hook_state(), 2);
        assert!(!s.menu.open);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    /// A picture of the look in `LARP_MENU_SHOT` (a .ppm file), to compare with Darner's.
    #[test]
    #[ignore = "writes a picture; run with LARP_MENU_SHOT"]
    fn look_picture() {
        let Some(path) = std::env::var_os("LARP_MENU_SHOT") else { return };
        let (w, h, px) = paint(&sample(false), 1920, 1080).unwrap();
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        for p in px {
            ppm.extend_from_slice(&p[..3]);
        }
        std::fs::write(path, ppm).unwrap();
    }
}
