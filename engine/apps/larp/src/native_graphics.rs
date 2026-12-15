//! Native Rockstar `rage::fwui` 3-tab settings integration (`الشاشة` / `Display`,
//! `الأداء` / `Performance`, `الرسوميات` / `Graphics`) at Tab indices `0, 1, 2`
//! inside GTA VI `1.0.2.1`'s `CSettingsScreen` (shared by both Main Menu ->
//! Settings and Pause -> Settings) with ZERO overlay box drawn on top.
//!
//! Architecture (100% binary-verified on `game_scarlett_master.exe` `1.0.2.1`):
//! 1. **3 front tabs (`PopulateTabs @ 0x023A5590` + `AddTab @ 0x023A5790`):**
//!    On the very first `AddTab` call inside `PopulateTabs` (right after
//!    `m_tabs.Clear()`), injects our 3 native tabs (`Display` `0x4C504450`,
//!    `Performance` `0x4C505046`, `Graphics` `0x4C415250`) at indices `0, 1, 2`
//!    (`m_tabs` dynamically grows via `0x01B19DD0` -> `0x056F74D0`), so
//!    `SelectFirstTab @ 0x023AD150` opens `الشاشة`/`Display` at Tab 0 with
//!    `الأداء`/`Performance` at Tab 1 and `الرسوميات`/`Graphics` at Tab 2.
//! 2. **Native `Stepper60A0` (`0xCFC54AD4`) rows (`BuildCategory @ 0x0239D470` +
//!    `SectionCount @ 0x0239E0A0`):**
//!    While `BuildCategory` runs for any of our 3 custom categories,
//!    `section_count_detour` populates only that tab's native sections and
//!    vendor-filtered AAA PC `CustomStepperRow`s using Rockstar's own
//!    `BuildCategory_AddSection @ 0x0239E120` and `Section_Grow @ 0x022BE480`,
//!    right before Rockstar's own `SectionCount` sorts them (descending by
//!    `sortOrder`), calls `UIList_SetCount`, and binds every native Scaleform
//!    widget. Each `CustomStepperRow` is owned by Rust (`Box::into_raw`) and
//!    freed strictly by `custom_row_dtor` (never touching Rockstar's pool).
//! 3. **Dual-language `CTextDatabase` pass-through (`FindEntryLocked @ 0x00C3F5D0`
//!    + `GetText @ 0x0375D280`) & `HashMap2_Convert @ 0x022EC2A0`:**
//!    `FindEntryLocked` / `GetText` always call the original function FIRST (so
//!    `ArabicVice`'s `0x037580D0` trampoline answers all 235 `LP_GFX_*` hashes
//!    in shaped Arabic whenever loaded), falling back to our sorted `O(log N)`
//!    English table only on null. `HashMap2_Convert` passes ONLY our own
//!    `LP_GFX_*` `atHashString` (`in_type == 0x0B`) hashes through unchanged to
//!    `TextLookup @ 0x010FBE30` so stepper choice text renders cleanly while
//!    Rockstar's `Language` row (`0x08659ED8`) and all other widgets run `orig`.
//! 4. **Native `Reset (X)` & `Reset All (Y)` (`ResetSelected @ 0x023A70B0` +
//!    `ResetCategory @ 0x023A6F10`) & live `RefreshHasModified @ 0x0239DCE0`:**
//!    Intercepts category/row reset when any of our 3 custom categories is
//!    active (never letting Rockstar dereference null `[row + 0x40]`), resets
//!    only the active tab's custom rows to default index `0` while respecting
//!    env locks, syncs Scaleform properties, and calls `RefreshHasModified`
//!    live on every change & reset.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use larp_game::hooks::{
    ACCOUNT_TAB_CATEGORY_HASH, DISPLAY_TAB_CATEGORY_HASH, DISPLAY_TAB_ID_HASH, Function,
    GRAPHICS_TAB_CATEGORY_HASH, GRAPHICS_TAB_ID_HASH, GRAPHICS_TAB_TEXT_HASH,
    LANDING_ACCOUNT_PICKER_TEXT_HASH, LandingAccountPicker, PERF_TAB_CATEGORY_HASH,
    PERF_TAB_ID_HASH, PauseMenuProbe, SETTINGS_TEXT_HASH, SettingsGraphicsTab,
};

/// Scaleform widget template hash for Rockstar's native `Stepper60A0`
/// (`< ChoiceText >  1 / N`) control.
const WIDGET_STEPPER_60A0: u32 = 0xCFC5_4AD4;

/// Scaleform / `parStructure` property hashes verified in `0x023A3870`,
/// `0x023A5260`, and `0x023A53B0`.
const PROP_IS_MODIFIED_UI: u32 = 0x654F_7DF1;
const PROP_IS_ENABLED_UI: u32 = 0x769B_5CD3;
const PROP_CHOICE_TEXT_HASH: u32 = 0x8ADD_E3CC;
const PROP_CURRENT_INDEX: u32 = 0xF4E5_3011;

/// Deterministic lowercase ASCII Jenkins one-at-a-time (JOAAT) hash matching
/// RAGE's `atStringHash` and `ArabicVice`'s `parseLabelKeyHash`.
pub const fn joaat_lower(s: &str) -> u32 {
    let bytes = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let lower = if b >= b'A' && b <= b'Z' { b + 32 } else { b };
        h = h.wrapping_add(lower as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h = h.wrapping_add(h << 15);
    h
}

/// Tab header hashes (`Display`, `Performance`, `Graphics`).
const TAB_DISPLAY_TEXT: u32 = joaat_lower("LP_GFX_TAB_DISPLAY");
const TAB_PERF_TEXT: u32 = joaat_lower("LP_GFX_TAB_PERF");

/// Section header hashes.
const SEC_DISPLAY: u32 = joaat_lower("LP_GFX_SEC_DISPLAY");
const SEC_HDR_CAM: u32 = joaat_lower("LP_GFX_SEC_HDR_CAM");
const SEC_PERF: u32 = joaat_lower("LP_GFX_SEC_PERF");
const SEC_QUALITY: u32 = joaat_lower("LP_GFX_SEC_QUALITY");
const SEC_WORLD: u32 = joaat_lower("LP_GFX_SEC_WORLD");
const SEC_LIGHT_RT: u32 = joaat_lower("LP_GFX_SEC_LIGHT_RT");
const SEC_EFFECTS: u32 = joaat_lower("LP_GFX_SEC_EFFECTS");

/// Shared stepper choice value hashes (`LP_GFX_VAL_*`).
const VAL_DEFAULT: u32 = joaat_lower("LP_GFX_VAL_DEFAULT");
const VAL_OFF: u32 = joaat_lower("LP_GFX_VAL_OFF");
const VAL_ON: u32 = joaat_lower("LP_GFX_VAL_ON");
const VAL_BOOST: u32 = joaat_lower("LP_GFX_VAL_BOOST");
const VAL_LOW: u32 = joaat_lower("LP_GFX_VAL_LOW");
const VAL_MEDIUM: u32 = joaat_lower("LP_GFX_VAL_MEDIUM");
const VAL_HIGH: u32 = joaat_lower("LP_GFX_VAL_HIGH");
const VAL_ULTRA: u32 = joaat_lower("LP_GFX_VAL_ULTRA");
const VAL_WINDOWED: u32 = joaat_lower("LP_GFX_VAL_WINDOWED");
const VAL_BORDERLESS: u32 = joaat_lower("LP_GFX_VAL_BORDERLESS");
const VAL_HUD_OFF: u32 = joaat_lower("LP_GFX_VAL_HUD_OFF");
const VAL_HUD_FPS: u32 = joaat_lower("LP_GFX_VAL_HUD_FPS");
const VAL_HUD_COMPACT: u32 = joaat_lower("LP_GFX_VAL_HUD_COMPACT");
const VAL_HUD_DETAILED: u32 = joaat_lower("LP_GFX_VAL_HUD_DETAILED");
const VAL_FULL: u32 = joaat_lower("LP_GFX_VAL_FULL");
const VAL_1_DOWN: u32 = joaat_lower("LP_GFX_VAL_1_DOWN");
const VAL_2_DOWN: u32 = joaat_lower("LP_GFX_VAL_2_DOWN");
const VAL_NATIVE: u32 = joaat_lower("LP_GFX_VAL_NATIVE");
const VAL_ULTRA_QUALITY: u32 = joaat_lower("LP_GFX_VAL_ULTRA_QUALITY");
const VAL_QUALITY: u32 = joaat_lower("LP_GFX_VAL_QUALITY");
const VAL_BALANCED: u32 = joaat_lower("LP_GFX_VAL_BALANCED");
const VAL_PERFORMANCE: u32 = joaat_lower("LP_GFX_VAL_PERFORMANCE");
const VAL_ULTRA_PERF: u32 = joaat_lower("LP_GFX_VAL_ULTRA_PERF");
const VAL_DLSS: u32 = joaat_lower("LP_GFX_VAL_DLSS");
const VAL_FSR: u32 = joaat_lower("LP_GFX_VAL_FSR");
const VAL_DITTOSR: u32 = joaat_lower("LP_GFX_VAL_DITTOSR");
const VAL_MVFG: u32 = joaat_lower("LP_GFX_VAL_MVFG");
const VAL_DITTO: u32 = joaat_lower("LP_GFX_VAL_DITTO");
const VAL_SYNC_1: u32 = joaat_lower("LP_GFX_VAL_SYNC_1");
const VAL_SYNC_2: u32 = joaat_lower("LP_GFX_VAL_SYNC_2");
const VAL_SYNC_3: u32 = joaat_lower("LP_GFX_VAL_SYNC_3");
const VAL_SYNC_4: u32 = joaat_lower("LP_GFX_VAL_SYNC_4");
const VAL_FPS_30: u32 = joaat_lower("LP_GFX_VAL_FPS_30");
const VAL_FPS_40: u32 = joaat_lower("LP_GFX_VAL_FPS_40");
const VAL_FPS_60: u32 = joaat_lower("LP_GFX_VAL_FPS_60");
const VAL_FPS_120: u32 = joaat_lower("LP_GFX_VAL_FPS_120");
const VAL_FPS_240: u32 = joaat_lower("LP_GFX_VAL_FPS_240");
const VAL_RES_3840X2160: u32 = joaat_lower("LP_GFX_VAL_RES_3840X2160");
const VAL_RES_5120X1440: u32 = joaat_lower("LP_GFX_VAL_RES_5120X1440");
const VAL_RES_3440X1440: u32 = joaat_lower("LP_GFX_VAL_RES_3440X1440");
const VAL_RES_3840X1200: u32 = joaat_lower("LP_GFX_VAL_RES_3840X1200");
const VAL_RES_2560X1440: u32 = joaat_lower("LP_GFX_VAL_RES_2560X1440");
const VAL_RES_1920X1080: u32 = joaat_lower("LP_GFX_VAL_RES_1920X1080");
const VAL_RES_1664X936: u32 = joaat_lower("LP_GFX_VAL_RES_1664X936");
const VAL_RES_1280X720: u32 = joaat_lower("LP_GFX_VAL_RES_1280X720");
const VAL_FG_2X: u32 = joaat_lower("LP_GFX_VAL_FG_2X");
const VAL_FG_3X: u32 = joaat_lower("LP_GFX_VAL_FG_3X");
const VAL_FG_4X: u32 = joaat_lower("LP_GFX_VAL_FG_4X");
const VAL_FG_5X: u32 = joaat_lower("LP_GFX_VAL_FG_5X");
const VAL_FG_6X: u32 = joaat_lower("LP_GFX_VAL_FG_6X");
const VAL_EV_M200: u32 = joaat_lower("LP_GFX_VAL_EV_M200");
const VAL_EV_M150: u32 = joaat_lower("LP_GFX_VAL_EV_M150");
const VAL_EV_M100: u32 = joaat_lower("LP_GFX_VAL_EV_M100");
const VAL_EV_M075: u32 = joaat_lower("LP_GFX_VAL_EV_M075");
const VAL_EV_M050: u32 = joaat_lower("LP_GFX_VAL_EV_M050");
const VAL_EV_M025: u32 = joaat_lower("LP_GFX_VAL_EV_M025");
const VAL_EV_000: u32 = joaat_lower("LP_GFX_VAL_EV_000");
const VAL_EV_P025: u32 = joaat_lower("LP_GFX_VAL_EV_P025");
const VAL_EV_P050: u32 = joaat_lower("LP_GFX_VAL_EV_P050");
const VAL_EV_P075: u32 = joaat_lower("LP_GFX_VAL_EV_P075");
const VAL_EV_P100: u32 = joaat_lower("LP_GFX_VAL_EV_P100");
const VAL_EV_P150: u32 = joaat_lower("LP_GFX_VAL_EV_P150");
const VAL_EV_P200: u32 = joaat_lower("LP_GFX_VAL_EV_P200");
const VAL_PCT_10: u32 = joaat_lower("LP_GFX_VAL_PCT_10");
const VAL_PCT_20: u32 = joaat_lower("LP_GFX_VAL_PCT_20");
const VAL_PCT_25: u32 = joaat_lower("LP_GFX_VAL_PCT_25");
const VAL_PCT_30: u32 = joaat_lower("LP_GFX_VAL_PCT_30");
const VAL_PCT_40: u32 = joaat_lower("LP_GFX_VAL_PCT_40");
const VAL_PCT_50: u32 = joaat_lower("LP_GFX_VAL_PCT_50");
const VAL_PCT_60: u32 = joaat_lower("LP_GFX_VAL_PCT_60");
const VAL_PCT_70: u32 = joaat_lower("LP_GFX_VAL_PCT_70");
const VAL_PCT_75: u32 = joaat_lower("LP_GFX_VAL_PCT_75");
const VAL_PCT_80: u32 = joaat_lower("LP_GFX_VAL_PCT_80");
const VAL_PCT_90: u32 = joaat_lower("LP_GFX_VAL_PCT_90");
const VAL_PCT_100: u32 = joaat_lower("LP_GFX_VAL_PCT_100");
const VAL_PCT_150: u32 = joaat_lower("LP_GFX_VAL_PCT_150");
const VAL_PCT_200: u32 = joaat_lower("LP_GFX_VAL_PCT_200");
const VAL_PCT_400: u32 = joaat_lower("LP_GFX_VAL_PCT_400");

const CHOICES_DISPLAY_MODE: &[u32] = &[VAL_WINDOWED, VAL_BORDERLESS];
const CHOICES_PERF_HUD: &[u32] = &[VAL_HUD_OFF, VAL_HUD_FPS, VAL_HUD_COMPACT, VAL_HUD_DETAILED];
const CHOICES_RESOLUTION: &[u32] = &[
    VAL_DEFAULT,
    VAL_RES_3840X2160,
    VAL_RES_5120X1440,
    VAL_RES_3440X1440,
    VAL_RES_3840X1200,
    VAL_RES_2560X1440,
    VAL_RES_1920X1080,
    VAL_RES_1664X936,
    VAL_RES_1280X720,
];
const CHOICES_FRAME_RATE: &[u32] = &[
    VAL_DEFAULT,
    VAL_FPS_30,
    VAL_FPS_40,
    VAL_FPS_60,
    VAL_FPS_120,
    VAL_FPS_240,
];
const CHOICES_SYNC: &[u32] = &[
    VAL_DEFAULT,
    VAL_SYNC_1,
    VAL_SYNC_2,
    VAL_SYNC_3,
    VAL_SYNC_4,
];
const CHOICES_GAMMA: &[u32] = &[
    VAL_DEFAULT,
    joaat_lower("LP_GFX_VAL_NUM_0"),
    joaat_lower("LP_GFX_VAL_NUM_1"),
    joaat_lower("LP_GFX_VAL_NUM_2"),
    joaat_lower("LP_GFX_VAL_NUM_3"),
    joaat_lower("LP_GFX_VAL_NUM_4"),
    joaat_lower("LP_GFX_VAL_NUM_5"),
    joaat_lower("LP_GFX_VAL_NUM_6"),
    joaat_lower("LP_GFX_VAL_NUM_7"),
    joaat_lower("LP_GFX_VAL_NUM_8"),
    joaat_lower("LP_GFX_VAL_NUM_9"),
    joaat_lower("LP_GFX_VAL_NUM_10"),
    joaat_lower("LP_GFX_VAL_NUM_11"),
    joaat_lower("LP_GFX_VAL_NUM_12"),
    joaat_lower("LP_GFX_VAL_NUM_13"),
    joaat_lower("LP_GFX_VAL_NUM_14"),
    joaat_lower("LP_GFX_VAL_NUM_15"),
    joaat_lower("LP_GFX_VAL_NUM_16"),
    joaat_lower("LP_GFX_VAL_NUM_17"),
    joaat_lower("LP_GFX_VAL_NUM_18"),
    joaat_lower("LP_GFX_VAL_NUM_19"),
    joaat_lower("LP_GFX_VAL_NUM_20"),
    joaat_lower("LP_GFX_VAL_NUM_21"),
    joaat_lower("LP_GFX_VAL_NUM_22"),
    joaat_lower("LP_GFX_VAL_NUM_23"),
    joaat_lower("LP_GFX_VAL_NUM_24"),
    joaat_lower("LP_GFX_VAL_NUM_25"),
    joaat_lower("LP_GFX_VAL_NUM_26"),
    joaat_lower("LP_GFX_VAL_NUM_27"),
    joaat_lower("LP_GFX_VAL_NUM_28"),
    joaat_lower("LP_GFX_VAL_NUM_29"),
    joaat_lower("LP_GFX_VAL_NUM_30"),
];
const CHOICES_EXPOSURE: &[u32] = &[
    VAL_DEFAULT,
    VAL_EV_M200,
    VAL_EV_M150,
    VAL_EV_M100,
    VAL_EV_M075,
    VAL_EV_M050,
    VAL_EV_M025,
    VAL_EV_000,
    VAL_EV_P025,
    VAL_EV_P050,
    VAL_EV_P075,
    VAL_EV_P100,
    VAL_EV_P150,
    VAL_EV_P200,
];
const CHOICES_SWITCH: &[u32] = &[VAL_DEFAULT, VAL_OFF, VAL_ON];
const CHOICES_REFLEX: &[u32] = &[VAL_DEFAULT, VAL_OFF, VAL_ON, VAL_BOOST];
const CHOICES_QUALITY: &[u32] = &[VAL_DEFAULT, VAL_LOW, VAL_MEDIUM, VAL_HIGH, VAL_ULTRA];
const CHOICES_HDR_PAPER_WHITE: &[u32] = &[
    VAL_DEFAULT,
    joaat_lower("LP_GFX_VAL_NITS_80"),
    joaat_lower("LP_GFX_VAL_NITS_100"),
    joaat_lower("LP_GFX_VAL_NITS_120"),
    joaat_lower("LP_GFX_VAL_NITS_150"),
    joaat_lower("LP_GFX_VAL_NITS_203"),
    joaat_lower("LP_GFX_VAL_NITS_250"),
    joaat_lower("LP_GFX_VAL_NITS_300"),
    joaat_lower("LP_GFX_VAL_NITS_400"),
    joaat_lower("LP_GFX_VAL_NITS_500"),
];
const CHOICES_HDR_PEAK_NITS: &[u32] = &[
    VAL_DEFAULT,
    joaat_lower("LP_GFX_VAL_NITS_400"),
    joaat_lower("LP_GFX_VAL_NITS_600"),
    joaat_lower("LP_GFX_VAL_NITS_800"),
    joaat_lower("LP_GFX_VAL_NITS_1000"),
    joaat_lower("LP_GFX_VAL_NITS_1500"),
    joaat_lower("LP_GFX_VAL_NITS_2000"),
    joaat_lower("LP_GFX_VAL_NITS_4000"),
];
const CHOICES_FOV: &[u32] = &[
    VAL_DEFAULT,
    joaat_lower("LP_GFX_VAL_FOV_80"),
    joaat_lower("LP_GFX_VAL_FOV_85"),
    joaat_lower("LP_GFX_VAL_FOV_90"),
    joaat_lower("LP_GFX_VAL_FOV_95"),
    joaat_lower("LP_GFX_VAL_FOV_100"),
    joaat_lower("LP_GFX_VAL_FOV_105"),
    joaat_lower("LP_GFX_VAL_FOV_110"),
    joaat_lower("LP_GFX_VAL_FOV_115"),
    joaat_lower("LP_GFX_VAL_FOV_120"),
];
const CHOICES_UPSCALER: &[u32] = &[VAL_DEFAULT, VAL_OFF, VAL_DLSS, VAL_FSR, VAL_DITTOSR];
const CHOICES_UPSCALER_MODE: &[u32] = &[
    VAL_DEFAULT,
    VAL_NATIVE,
    VAL_ULTRA_QUALITY,
    VAL_QUALITY,
    VAL_BALANCED,
    VAL_PERFORMANCE,
    VAL_ULTRA_PERF,
];
const CHOICES_SHARPENING: &[u32] = &[
    VAL_DEFAULT,
    VAL_OFF,
    VAL_PCT_10,
    VAL_PCT_20,
    VAL_PCT_30,
    VAL_PCT_40,
    VAL_PCT_50,
    VAL_PCT_60,
    VAL_PCT_70,
    VAL_PCT_80,
    VAL_PCT_90,
    VAL_PCT_100,
];
const CHOICES_FRAME_GEN: &[u32] = &[
    VAL_DEFAULT,
    VAL_OFF,
    VAL_FG_2X,
    VAL_FG_3X,
    VAL_FG_4X,
    VAL_FG_5X,
    VAL_FG_6X,
];
const CHOICES_FRAME_GEN_TECH: &[u32] = &[VAL_DEFAULT, VAL_DLSS, VAL_FSR, VAL_MVFG, VAL_DITTO];
const CHOICES_TEXTURE_DETAIL: &[u32] = &[VAL_DEFAULT, VAL_FULL, VAL_1_DOWN, VAL_2_DOWN];
const CHOICES_DISTANCE_SCALE: &[u32] = &[
    VAL_DEFAULT,
    VAL_PCT_25,
    VAL_PCT_50,
    VAL_PCT_75,
    VAL_PCT_100,
    VAL_PCT_150,
    VAL_PCT_200,
    VAL_PCT_400,
];

#[derive(Clone, Copy)]
enum VendorFilter {
    All,
    AmdOnly,
    NvidiaOnly,
}

#[derive(Clone, Copy)]
struct NativeRowSpec {
    key: &'static str,
    title_hash: u32,
    desc_hash: u32,
    choices: &'static [u32],
    vendor: VendorFilter,
}

#[derive(Clone, Copy)]
struct NativeSectionSpec {
    title_hash: u32,
    /// Descending sort order (higher renders FIRST per `0x023A0445`).
    sort_order: u32,
    rows: &'static [NativeRowSpec],
}

#[derive(Clone, Copy)]
struct NativeTabSpec {
    category_hash: u32,
    tab_id_hash: u32,
    title_hash: u32,
    sections: &'static [NativeSectionSpec],
}

const fn row_spec(
    key: &'static str,
    title_key: &'static str,
    desc_key: &'static str,
    choices: &'static [u32],
    vendor: VendorFilter,
) -> NativeRowSpec {
    NativeRowSpec {
        key,
        title_hash: joaat_lower(title_key),
        desc_hash: joaat_lower(desc_key),
        choices,
        vendor,
    }
}

/// Complete native 3-tab AAA PC settings layout injected at Tab indices `0, 1, 2`
/// (`Display` 12 rows, `Performance` 7 vendor-filtered rows, `Graphics` 29 rows).
const TABS: &[NativeTabSpec] = &[
    NativeTabSpec {
        category_hash: DISPLAY_TAB_CATEGORY_HASH,
        tab_id_hash: DISPLAY_TAB_ID_HASH,
        title_hash: TAB_DISPLAY_TEXT,
        sections: &[
            NativeSectionSpec {
                title_hash: SEC_DISPLAY,
                sort_order: 200,
                rows: &[
                    row_spec("display_mode", "LP_GFX_OPT_DISPLAY_MODE", "LP_GFX_DESC_DISPLAY_MODE", CHOICES_DISPLAY_MODE, VendorFilter::All),
                    row_spec("resolution", "LP_GFX_OPT_RESOLUTION", "LP_GFX_DESC_RESOLUTION", CHOICES_RESOLUTION, VendorFilter::All),
                    row_spec("frame_rate", "LP_GFX_OPT_FRAME_RATE", "LP_GFX_DESC_FRAME_RATE", CHOICES_FRAME_RATE, VendorFilter::All),
                    row_spec("sync_interval", "LP_GFX_OPT_SYNC_INTERVAL", "LP_GFX_DESC_SYNC_INTERVAL", CHOICES_SYNC, VendorFilter::All),
                    row_spec("perf_overlay", "LP_GFX_OPT_PERF_HUD", "LP_GFX_DESC_PERF_HUD", CHOICES_PERF_HUD, VendorFilter::All),
                    row_spec("gamma", "LP_GFX_OPT_GAMMA", "LP_GFX_DESC_GAMMA", CHOICES_GAMMA, VendorFilter::All),
                    row_spec("exposure", "LP_GFX_OPT_EXPOSURE", "LP_GFX_DESC_EXPOSURE", CHOICES_EXPOSURE, VendorFilter::All),
                ],
            },
            NativeSectionSpec {
                title_hash: SEC_HDR_CAM,
                sort_order: 100,
                rows: &[
                    row_spec("hdr", "LP_GFX_OPT_HDR", "LP_GFX_DESC_HDR", CHOICES_SWITCH, VendorFilter::All),
                    row_spec("hdr_paper_white", "LP_GFX_OPT_HDR_PAPER_WHITE", "LP_GFX_DESC_HDR_PAPER_WHITE", CHOICES_HDR_PAPER_WHITE, VendorFilter::All),
                    row_spec("hdr_peak_nits", "LP_GFX_OPT_HDR_PEAK_NITS", "LP_GFX_DESC_HDR_PEAK_NITS", CHOICES_HDR_PEAK_NITS, VendorFilter::All),
                    row_spec("fov_third_on_foot", "LP_GFX_OPT_FOV_THIRD_ON_FOOT", "LP_GFX_DESC_FOV_THIRD_ON_FOOT", CHOICES_FOV, VendorFilter::All),
                    row_spec("fov_third_vehicle", "LP_GFX_OPT_FOV_THIRD_VEHICLE", "LP_GFX_DESC_FOV_THIRD_VEHICLE", CHOICES_FOV, VendorFilter::All),
                ],
            },
        ],
    },
    NativeTabSpec {
        category_hash: PERF_TAB_CATEGORY_HASH,
        tab_id_hash: PERF_TAB_ID_HASH,
        title_hash: TAB_PERF_TEXT,
        sections: &[NativeSectionSpec {
            title_hash: SEC_PERF,
            sort_order: 100,
            rows: &[
                row_spec("upscaler", "LP_GFX_OPT_UPSCALER", "LP_GFX_DESC_UPSCALER", CHOICES_UPSCALER, VendorFilter::All),
                row_spec("upscaler_mode", "LP_GFX_OPT_UPSCALER_MODE", "LP_GFX_DESC_UPSCALER_MODE", CHOICES_UPSCALER_MODE, VendorFilter::All),
                row_spec("upscaler_sharpening", "LP_GFX_OPT_UPSCALER_SHARPENING", "LP_GFX_DESC_UPSCALER_SHARPENING", CHOICES_SHARPENING, VendorFilter::All),
                row_spec("ray_reconstruction", "LP_GFX_OPT_RAY_RECONSTRUCTION", "LP_GFX_DESC_RAY_RECONSTRUCTION", CHOICES_SWITCH, VendorFilter::All),
                row_spec("frame_generation", "LP_GFX_OPT_FRAME_GENERATION", "LP_GFX_DESC_FRAME_GENERATION", CHOICES_FRAME_GEN, VendorFilter::All),
                row_spec("frame_generator", "LP_GFX_OPT_FRAME_GENERATOR", "LP_GFX_DESC_FRAME_GENERATOR", CHOICES_FRAME_GEN_TECH, VendorFilter::All),
                row_spec("antilag2", "LP_GFX_OPT_ANTILAG2", "LP_GFX_DESC_ANTILAG2", CHOICES_SWITCH, VendorFilter::AmdOnly),
                row_spec("reflex", "LP_GFX_OPT_REFLEX", "LP_GFX_DESC_REFLEX", CHOICES_REFLEX, VendorFilter::NvidiaOnly),
            ],
        }],
    },
    NativeTabSpec {
        category_hash: GRAPHICS_TAB_CATEGORY_HASH,
        tab_id_hash: GRAPHICS_TAB_ID_HASH,
        title_hash: GRAPHICS_TAB_TEXT_HASH,
        sections: &[
            NativeSectionSpec {
                title_hash: SEC_WORLD,
                sort_order: 300,
                rows: &[
                    row_spec("texture_detail", "LP_GFX_OPT_TEXTURE_DETAIL", "LP_GFX_DESC_TEXTURE_DETAIL", CHOICES_TEXTURE_DETAIL, VendorFilter::All),
                    row_spec("object_detail_distance", "LP_GFX_OPT_OBJECT_DETAIL_DISTANCE", "LP_GFX_DESC_OBJECT_DETAIL_DISTANCE", CHOICES_DISTANCE_SCALE, VendorFilter::All),
                    row_spec("tessellation", "LP_GFX_OPT_TESSELLATION", "LP_GFX_DESC_TESSELLATION", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("tree_quality", "LP_GFX_OPT_TREE_QUALITY", "LP_GFX_DESC_TREE_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("grass_lod", "LP_GFX_OPT_GRASS_LOD", "LP_GFX_DESC_GRASS_LOD", CHOICES_DISTANCE_SCALE, VendorFilter::All),
                    row_spec("decal_quality", "LP_GFX_OPT_DECAL_QUALITY", "LP_GFX_DESC_DECAL_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("fur_display_quality", "LP_GFX_OPT_FUR_DISPLAY_QUALITY", "LP_GFX_DESC_FUR_DISPLAY_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("hair_simulation_quality", "LP_GFX_OPT_HAIR_SIMULATION_QUALITY", "LP_GFX_DESC_HAIR_SIMULATION_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                ],
            },
            NativeSectionSpec {
                title_hash: SEC_LIGHT_RT,
                sort_order: 200,
                rows: &[
                    row_spec("global_illumination_quality", "LP_GFX_OPT_GLOBAL_ILLUMINATION_QUALITY", "LP_GFX_DESC_GLOBAL_ILLUMINATION_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("lighting_quality", "LP_GFX_OPT_LIGHTING_QUALITY", "LP_GFX_DESC_LIGHTING_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("reflection_quality", "LP_GFX_OPT_REFLECTION_QUALITY", "LP_GFX_DESC_REFLECTION_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("mirror_quality", "LP_GFX_OPT_MIRROR_QUALITY", "LP_GFX_DESC_MIRROR_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("directional_shadow_quality", "LP_GFX_OPT_DIRECTIONAL_SHADOW_QUALITY", "LP_GFX_DESC_DIRECTIONAL_SHADOW_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("local_shadow_quality", "LP_GFX_OPT_LOCAL_SHADOW_QUALITY", "LP_GFX_DESC_LOCAL_SHADOW_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("shadow_soft_shadows", "LP_GFX_OPT_SHADOW_SOFT_SHADOWS", "LP_GFX_DESC_SHADOW_SOFT_SHADOWS", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("rt_directional_shadows", "LP_GFX_OPT_RT_DIRECTIONAL_SHADOWS", "LP_GFX_DESC_RT_DIRECTIONAL_SHADOWS", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("rt_local_shadows", "LP_GFX_OPT_RT_LOCAL_SHADOWS", "LP_GFX_DESC_RT_LOCAL_SHADOWS", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("rt_dynamic_shadows", "LP_GFX_OPT_RT_DYNAMIC_SHADOWS", "LP_GFX_DESC_RT_DYNAMIC_SHADOWS", CHOICES_SWITCH, VendorFilter::All),
                    row_spec("bvh_quality", "LP_GFX_OPT_BVH_QUALITY", "LP_GFX_DESC_BVH_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                ],
            },
            NativeSectionSpec {
                title_hash: SEC_EFFECTS,
                sort_order: 100,
                rows: &[
                    row_spec("volumetrics_quality", "LP_GFX_OPT_VOLUMETRICS_QUALITY", "LP_GFX_DESC_VOLUMETRICS_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("volumetrics_lighting_quality", "LP_GFX_OPT_VOLUMETRICS_LIGHTING_QUALITY", "LP_GFX_DESC_VOLUMETRICS_LIGHTING_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("water_quality", "LP_GFX_OPT_WATER_QUALITY", "LP_GFX_DESC_WATER_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("water_reflection_ssr", "LP_GFX_OPT_WATER_REFLECTION_SSR", "LP_GFX_DESC_WATER_REFLECTION_SSR", CHOICES_SWITCH, VendorFilter::All),
                    row_spec("particle_quality", "LP_GFX_OPT_PARTICLE_QUALITY", "LP_GFX_DESC_PARTICLE_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("subsurface_scatter_quality", "LP_GFX_OPT_SUBSURFACE_SCATTER_QUALITY", "LP_GFX_DESC_SUBSURFACE_SCATTER_QUALITY", CHOICES_QUALITY, VendorFilter::All),
                    row_spec("motion_blur", "LP_GFX_OPT_MOTION_BLUR", "LP_GFX_DESC_MOTION_BLUR", CHOICES_SWITCH, VendorFilter::All),
                    row_spec("film_grain", "LP_GFX_OPT_FILM_GRAIN", "LP_GFX_DESC_FILM_GRAIN", CHOICES_SWITCH, VendorFilter::All),
                    row_spec("vignette", "LP_GFX_OPT_VIGNETTE", "LP_GFX_DESC_VIGNETTE", CHOICES_SWITCH, VendorFilter::All),
                    row_spec("lens_flares", "LP_GFX_OPT_LENS_FLARES", "LP_GFX_DESC_LENS_FLARES", CHOICES_SWITCH, VendorFilter::All),
                ],
            },
        ],
    },
];

fn tab_by_category(cat: u32) -> Option<&'static NativeTabSpec> {
    TABS.iter().find(|t| t.category_hash == cat)
}

fn is_our_graphics_category(cat: u32) -> bool {
    tab_by_category(cat).is_some()
}

/// Complete 242-entry deterministic English fallback catalog matching
/// `arabic-vice/tools/lp_gfx_native_strings.tsv` plus `PM_PANE_SET` (`Settings`).
const RAW_ENGLISH_TEXTS: &[(u32, &CStr)] = &[
    (GRAPHICS_TAB_TEXT_HASH, c"Graphics"),
    (SETTINGS_TEXT_HASH, c"Settings"),
    (TAB_DISPLAY_TEXT, c"Display"),
    (TAB_PERF_TEXT, c"Performance"),
    (SEC_DISPLAY, c"Display"),
    (SEC_HDR_CAM, c"HDR & Camera"),
    (SEC_PERF, c"Upscaling & Performance"),
    (SEC_QUALITY, c"Graphics Quality & Ray Tracing"),
    (SEC_WORLD, c"Textures & World"),
    (SEC_LIGHT_RT, c"Lighting, Shadows & Ray Tracing"),
    (SEC_EFFECTS, c"Atmosphere, Water & Effects"),
    // Titles & descriptions (49 options)
    (joaat_lower("LP_GFX_OPT_DISPLAY_MODE"), c"Display Mode"),
    (joaat_lower("LP_GFX_DESC_DISPLAY_MODE"), c"Switch between Windowed and Borderless Fullscreen display modes. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_RESOLUTION"), c"Resolution"),
    (joaat_lower("LP_GFX_DESC_RESOLUTION"), c"Output display resolution. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_FRAME_RATE"), c"Frame Rate Limit"),
    (joaat_lower("LP_GFX_DESC_FRAME_RATE"), c"Maximum frames per second targeted by the game. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_SYNC_INTERVAL"), c"V-Sync"),
    (joaat_lower("LP_GFX_DESC_SYNC_INTERVAL"), c"Synchronize frame presentation with display refresh rate to reduce screen tearing. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_PERF_HUD"), c"Performance Overlay"),
    (joaat_lower("LP_GFX_DESC_PERF_HUD"), c"Display the LivingPrism live FPS counter, telemetry bar, or frametime graph. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_GAMMA"), c"Gamma"),
    (joaat_lower("LP_GFX_DESC_GAMMA"), c"Adjust overall image brightness and shadow balance. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_EXPOSURE"), c"Exposure"),
    (joaat_lower("LP_GFX_DESC_EXPOSURE"), c"Adjust final image brightness immediately in EV stops."),
    (joaat_lower("LP_GFX_OPT_HDR"), c"HDR10"),
    (joaat_lower("LP_GFX_DESC_HDR"), c"Enable HDR10 output on supported displays for wider contrast and color. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_HDR_PAPER_WHITE"), c"HDR Paper White"),
    (joaat_lower("LP_GFX_DESC_HDR_PAPER_WHITE"), c"Brightness of menus and HUD elements in HDR10 mode (in nits). Applies immediately."),
    (joaat_lower("LP_GFX_OPT_HDR_PEAK_NITS"), c"HDR Peak Brightness"),
    (joaat_lower("LP_GFX_DESC_HDR_PEAK_NITS"), c"Target peak display brightness in nits for HDR tone mapping. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_FOV_THIRD_ON_FOOT"), c"Field of View (On Foot)"),
    (joaat_lower("LP_GFX_DESC_FOV_THIRD_ON_FOOT"), c"Horizontal camera field of view while on foot. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_FOV_THIRD_VEHICLE"), c"Field of View (Vehicle)"),
    (joaat_lower("LP_GFX_DESC_FOV_THIRD_VEHICLE"), c"Horizontal camera field of view while driving. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_UPSCALER"), c"Upscaler"),
    (joaat_lower("LP_GFX_DESC_UPSCALER"), c"Super-resolution upscaling technology used to improve frame rate and image clarity. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_UPSCALER_MODE"), c"Upscaler Quality"),
    (joaat_lower("LP_GFX_DESC_UPSCALER_MODE"), c"Internal render scale preset relative to output display resolution. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_UPSCALER_SHARPENING"), c"Sharpness"),
    (joaat_lower("LP_GFX_DESC_UPSCALER_SHARPENING"), c"Post-upscale sharpening strength for crisp fine detail. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_RAY_RECONSTRUCTION"), c"Ray Reconstruction"),
    (joaat_lower("LP_GFX_DESC_RAY_RECONSTRUCTION"), c"AI-accelerated ray-traced reflection and shadow denoising for sharper lighting. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_FRAME_GENERATION"), c"Frame Generation"),
    (joaat_lower("LP_GFX_DESC_FRAME_GENERATION"), c"Generate additional intermediate frames to increase perceived smoothness (3x-6x requires MVFG or DLSS MFG, experimental). Applies immediately."),
    (joaat_lower("LP_GFX_OPT_FRAME_GENERATOR"), c"Frame Generator"),
    (joaat_lower("LP_GFX_DESC_FRAME_GENERATOR"), c"Select the frame generation technology: FSR, DLSS, MVFG, or Ditto. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_ANTILAG2"), c"AMD Anti-Lag 2"),
    (joaat_lower("LP_GFX_DESC_ANTILAG2"), c"Reduce input-to-display latency on AMD Radeon graphics cards. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_REFLEX"), c"NVIDIA Reflex"),
    (joaat_lower("LP_GFX_DESC_REFLEX"), c"Reduce system latency on NVIDIA GeForce graphics cards. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_TEXTURE_DETAIL"), c"Texture Detail"),
    (joaat_lower("LP_GFX_DESC_TEXTURE_DETAIL"), c"Controls streamed texture resolution and GPU video memory usage. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_OBJECT_DETAIL_DISTANCE"), c"View Distance"),
    (joaat_lower("LP_GFX_DESC_OBJECT_DETAIL_DISTANCE"), c"Distance scale at which distant world objects retain high detail. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_GLOBAL_ILLUMINATION_QUALITY"), c"Global Illumination"),
    (joaat_lower("LP_GFX_DESC_GLOBAL_ILLUMINATION_QUALITY"), c"Quality of indirect bounced lighting across the environment. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_LIGHTING_QUALITY"), c"Lighting Quality"),
    (joaat_lower("LP_GFX_DESC_LIGHTING_QUALITY"), c"Precision and detail of dynamic light sources. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_REFLECTION_QUALITY"), c"Reflection Quality"),
    (joaat_lower("LP_GFX_DESC_REFLECTION_QUALITY"), c"Resolution and fidelity of reflections on vehicles, glass, and surfaces. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_MIRROR_QUALITY"), c"Mirror Quality"),
    (joaat_lower("LP_GFX_DESC_MIRROR_QUALITY"), c"Fidelity of reflections rendered inside mirrors. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_DIRECTIONAL_SHADOW_QUALITY"), c"Sun Shadows"),
    (joaat_lower("LP_GFX_DESC_DIRECTIONAL_SHADOW_QUALITY"), c"Resolution and distance of directional sunlight shadows. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_LOCAL_SHADOW_QUALITY"), c"Local Shadows"),
    (joaat_lower("LP_GFX_DESC_LOCAL_SHADOW_QUALITY"), c"Resolution and quality of shadows cast by nearby lights. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_SHADOW_SOFT_SHADOWS"), c"Soft Shadows"),
    (joaat_lower("LP_GFX_DESC_SHADOW_SOFT_SHADOWS"), c"Softness and penumbra quality of shadow edges. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_RT_DIRECTIONAL_SHADOWS"), c"RT Sun Shadows"),
    (joaat_lower("LP_GFX_DESC_RT_DIRECTIONAL_SHADOWS"), c"Quality of ray-traced directional sunlight shadows. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_RT_LOCAL_SHADOWS"), c"RT Local Shadows"),
    (joaat_lower("LP_GFX_DESC_RT_LOCAL_SHADOWS"), c"Quality of ray-traced local light shadows. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_RT_DYNAMIC_SHADOWS"), c"RT Dynamic Shadows"),
    (joaat_lower("LP_GFX_DESC_RT_DYNAMIC_SHADOWS"), c"Enable ray-traced shadows for moving characters and objects. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_BVH_QUALITY"), c"Ray Tracing Detail"),
    (joaat_lower("LP_GFX_DESC_BVH_QUALITY"), c"Geometric detail level included in ray-tracing structures. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_VOLUMETRICS_QUALITY"), c"Volumetrics"),
    (joaat_lower("LP_GFX_DESC_VOLUMETRICS_QUALITY"), c"Quality of volumetric fog, atmosphere, and light shafts. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_VOLUMETRICS_LIGHTING_QUALITY"), c"Volumetric Lighting"),
    (joaat_lower("LP_GFX_DESC_VOLUMETRICS_LIGHTING_QUALITY"), c"Quality of lighting interactions within volumetric fog. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_WATER_QUALITY"), c"Water Quality"),
    (joaat_lower("LP_GFX_DESC_WATER_QUALITY"), c"Overall visual detail and simulation quality of water. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_WATER_REFLECTION_SSR"), c"Water Reflections"),
    (joaat_lower("LP_GFX_DESC_WATER_REFLECTION_SSR"), c"Enable screen-space reflections on water surfaces. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_PARTICLE_QUALITY"), c"Particle Quality"),
    (joaat_lower("LP_GFX_DESC_PARTICLE_QUALITY"), c"Density and visual fidelity of smoke, sparks, and effects. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_SUBSURFACE_SCATTER_QUALITY"), c"Subsurface Scattering"),
    (joaat_lower("LP_GFX_DESC_SUBSURFACE_SCATTER_QUALITY"), c"Quality of light scattering through skin and foliage. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_TESSELLATION"), c"Tessellation"),
    (joaat_lower("LP_GFX_DESC_TESSELLATION"), c"Geometric surface detail on roads, terrain, and structures. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_FUR_DISPLAY_QUALITY"), c"Fur Quality"),
    (joaat_lower("LP_GFX_DESC_FUR_DISPLAY_QUALITY"), c"Visual quality of fur rendering. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_HAIR_SIMULATION_QUALITY"), c"Hair Simulation"),
    (joaat_lower("LP_GFX_DESC_HAIR_SIMULATION_QUALITY"), c"Quality of dynamic hair rendering and physics. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_DECAL_QUALITY"), c"Decal Quality"),
    (joaat_lower("LP_GFX_DESC_DECAL_QUALITY"), c"Fidelity of surface decals such as tire marks and impacts. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_TREE_QUALITY"), c"Tree Quality"),
    (joaat_lower("LP_GFX_DESC_TREE_QUALITY"), c"Geometric and foliage detail of trees. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_GRASS_LOD"), c"Grass Detail"),
    (joaat_lower("LP_GFX_DESC_GRASS_LOD"), c"Draw distance and density scale for grass. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_MOTION_BLUR"), c"Motion Blur"),
    (joaat_lower("LP_GFX_DESC_MOTION_BLUR"), c"Toggle camera and movement motion blur. (Restart required)"),
    (joaat_lower("LP_GFX_OPT_FILM_GRAIN"), c"Film Grain"),
    (joaat_lower("LP_GFX_DESC_FILM_GRAIN"), c"Toggle subtle cinematic film grain effect. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_VIGNETTE"), c"Vignette"),
    (joaat_lower("LP_GFX_DESC_VIGNETTE"), c"Toggle subtle edge darkening around the frame. Applies immediately."),
    (joaat_lower("LP_GFX_OPT_LENS_FLARES"), c"Lens Flares"),
    (joaat_lower("LP_GFX_DESC_LENS_FLARES"), c"Toggle optical lens flare effects from bright lights and the sun. Applies immediately."),
    // Choice values
    (VAL_DEFAULT, c"Default"),
    (VAL_OFF, c"Off"),
    (VAL_ON, c"On"),
    (VAL_BOOST, c"On + Boost"),
    (VAL_LOW, c"Low"),
    (VAL_MEDIUM, c"Medium"),
    (VAL_HIGH, c"High"),
    (VAL_ULTRA, c"Ultra"),
    (VAL_WINDOWED, c"Windowed"),
    (VAL_BORDERLESS, c"Borderless"),
    (VAL_HUD_OFF, c"Off"),
    (VAL_HUD_FPS, c"FPS Only"),
    (VAL_HUD_COMPACT, c"Compact"),
    (VAL_HUD_DETAILED, c"Detailed"),
    (VAL_FULL, c"Full"),
    (VAL_1_DOWN, c"High (-1 Mip)"),
    (VAL_2_DOWN, c"Medium (-2 Mip)"),
    (VAL_NATIVE, c"Native"),
    (VAL_ULTRA_QUALITY, c"Ultra Quality"),
    (VAL_QUALITY, c"Quality"),
    (VAL_BALANCED, c"Balanced"),
    (VAL_PERFORMANCE, c"Performance"),
    (VAL_ULTRA_PERF, c"Ultra Performance"),
    (VAL_DLSS, c"DLSS"),
    (VAL_FSR, c"FSR"),
    (VAL_DITTOSR, c"DittoSR"),
    (VAL_MVFG, c"MVFG"),
    (VAL_DITTO, c"Ditto"),
    (VAL_SYNC_1, c"On (Full)"),
    (VAL_SYNC_2, c"Half Refresh"),
    (VAL_SYNC_3, c"Third Refresh"),
    (VAL_SYNC_4, c"Quarter Refresh"),
    (VAL_FPS_30, c"30 FPS"),
    (VAL_FPS_40, c"40 FPS"),
    (VAL_FPS_60, c"60 FPS"),
    (VAL_FPS_120, c"120 FPS"),
    (VAL_FPS_240, c"240 FPS"),
    (VAL_RES_3840X2160, c"3840 x 2160"),
    (VAL_RES_5120X1440, c"5120 x 1440"),
    (VAL_RES_3440X1440, c"3440 x 1440"),
    (VAL_RES_3840X1200, c"3840 x 1200"),
    (VAL_RES_2560X1440, c"2560 x 1440"),
    (VAL_RES_1920X1080, c"1920 x 1080"),
    (VAL_RES_1664X936, c"1664 x 936"),
    (VAL_RES_1280X720, c"1280 x 720"),
    (VAL_FG_2X, c"2x"),
    (VAL_FG_3X, c"3x"),
    (VAL_FG_4X, c"4x"),
    (VAL_FG_5X, c"5x"),
    (VAL_FG_6X, c"6x"),
    (VAL_EV_M200, c"-2.0 EV"),
    (VAL_EV_M150, c"-1.5 EV"),
    (VAL_EV_M100, c"-1.0 EV"),
    (VAL_EV_M075, c"-0.75 EV"),
    (VAL_EV_M050, c"-0.5 EV"),
    (VAL_EV_M025, c"-0.25 EV"),
    (VAL_EV_000, c"0.0 EV"),
    (VAL_EV_P025, c"+0.25 EV"),
    (VAL_EV_P050, c"+0.5 EV"),
    (VAL_EV_P075, c"+0.75 EV"),
    (VAL_EV_P100, c"+1.0 EV"),
    (VAL_EV_P150, c"+1.5 EV"),
    (VAL_EV_P200, c"+2.0 EV"),
    (VAL_PCT_10, c"10%"),
    (VAL_PCT_20, c"20%"),
    (VAL_PCT_25, c"25%"),
    (VAL_PCT_30, c"30%"),
    (VAL_PCT_40, c"40%"),
    (VAL_PCT_50, c"50%"),
    (VAL_PCT_60, c"60%"),
    (VAL_PCT_70, c"70%"),
    (VAL_PCT_75, c"75%"),
    (VAL_PCT_80, c"80%"),
    (VAL_PCT_90, c"90%"),
    (VAL_PCT_100, c"100%"),
    (VAL_PCT_150, c"150%"),
    (VAL_PCT_200, c"200%"),
    (VAL_PCT_400, c"400%"),
    (joaat_lower("LP_GFX_VAL_NUM_0"), c"0"),
    (joaat_lower("LP_GFX_VAL_NUM_1"), c"1"),
    (joaat_lower("LP_GFX_VAL_NUM_2"), c"2"),
    (joaat_lower("LP_GFX_VAL_NUM_3"), c"3"),
    (joaat_lower("LP_GFX_VAL_NUM_4"), c"4"),
    (joaat_lower("LP_GFX_VAL_NUM_5"), c"5"),
    (joaat_lower("LP_GFX_VAL_NUM_6"), c"6"),
    (joaat_lower("LP_GFX_VAL_NUM_7"), c"7"),
    (joaat_lower("LP_GFX_VAL_NUM_8"), c"8"),
    (joaat_lower("LP_GFX_VAL_NUM_9"), c"9"),
    (joaat_lower("LP_GFX_VAL_NUM_10"), c"10"),
    (joaat_lower("LP_GFX_VAL_NUM_11"), c"11"),
    (joaat_lower("LP_GFX_VAL_NUM_12"), c"12"),
    (joaat_lower("LP_GFX_VAL_NUM_13"), c"13"),
    (joaat_lower("LP_GFX_VAL_NUM_14"), c"14"),
    (joaat_lower("LP_GFX_VAL_NUM_15"), c"15"),
    (joaat_lower("LP_GFX_VAL_NUM_16"), c"16"),
    (joaat_lower("LP_GFX_VAL_NUM_17"), c"17"),
    (joaat_lower("LP_GFX_VAL_NUM_18"), c"18"),
    (joaat_lower("LP_GFX_VAL_NUM_19"), c"19"),
    (joaat_lower("LP_GFX_VAL_NUM_20"), c"20"),
    (joaat_lower("LP_GFX_VAL_NUM_21"), c"21"),
    (joaat_lower("LP_GFX_VAL_NUM_22"), c"22"),
    (joaat_lower("LP_GFX_VAL_NUM_23"), c"23"),
    (joaat_lower("LP_GFX_VAL_NUM_24"), c"24"),
    (joaat_lower("LP_GFX_VAL_NUM_25"), c"25"),
    (joaat_lower("LP_GFX_VAL_NUM_26"), c"26"),
    (joaat_lower("LP_GFX_VAL_NUM_27"), c"27"),
    (joaat_lower("LP_GFX_VAL_NUM_28"), c"28"),
    (joaat_lower("LP_GFX_VAL_NUM_29"), c"29"),
    (joaat_lower("LP_GFX_VAL_NUM_30"), c"30"),
    (joaat_lower("LP_GFX_VAL_FOV_80"), c"80"),
    (joaat_lower("LP_GFX_VAL_FOV_85"), c"85"),
    (joaat_lower("LP_GFX_VAL_FOV_90"), c"90"),
    (joaat_lower("LP_GFX_VAL_FOV_95"), c"95"),
    (joaat_lower("LP_GFX_VAL_FOV_100"), c"100"),
    (joaat_lower("LP_GFX_VAL_FOV_105"), c"105"),
    (joaat_lower("LP_GFX_VAL_FOV_110"), c"110"),
    (joaat_lower("LP_GFX_VAL_FOV_115"), c"115"),
    (joaat_lower("LP_GFX_VAL_FOV_120"), c"120"),
    (joaat_lower("LP_GFX_VAL_NITS_80"), c"80 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_100"), c"100 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_120"), c"120 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_150"), c"150 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_203"), c"203 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_250"), c"250 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_300"), c"300 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_400"), c"400 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_500"), c"500 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_600"), c"600 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_800"), c"800 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_1000"), c"1000 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_1500"), c"1500 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_2000"), c"2000 nits"),
    (joaat_lower("LP_GFX_VAL_NITS_4000"), c"4000 nits"),
];

// ---- Synthetic CTextEntry table for English fallback (`FindEntryLocked` & `GetText`) ----

#[repr(C)]
struct StaticTextEntryVtable {
    dtor: extern "system" fn(*const c_void),
    get_string: extern "system" fn(*const c_void, u8, *mut u8) -> u8,
    get_flags1: extern "system" fn(*const c_void) -> u8,
    get_flags2: extern "system" fn(*const c_void) -> u8,
    get_meta1: extern "system" fn(*const c_void) -> u8,
    get_meta2: extern "system" fn(*const c_void) -> u8,
    reserved6: extern "system" fn(*const c_void) -> u8,
    reserved7: extern "system" fn(*const c_void) -> u8,
}

#[repr(C)]
struct StaticTextEntry {
    vtable: *const StaticTextEntryVtable,
    text: *const c_char,
}

// SAFETY: points solely to immutable static vtable & immutable static C strings.
unsafe impl Sync for StaticTextEntry {}
unsafe impl Send for StaticTextEntry {}

extern "system" fn entry_dtor(_this: *const c_void) {}

extern "system" fn entry_get_string(this: *const c_void, _lang: u8, out_buf: *mut u8) -> u8 {
    if this.is_null() || out_buf.is_null() {
        return 0;
    }
    // SAFETY: `this` is a `&StaticTextEntry` from `TEXT_TABLE`, and `0x00C3F3E0` /
    // `0x0375D280` allocate a >=0x20-byte buffer reading `const char*` at `+0x18`.
    unsafe {
        let entry = &*this.cast::<StaticTextEntry>();
        out_buf
            .add(0x18)
            .cast::<*const c_char>()
            .write_unaligned(entry.text);
    }
    1
}

extern "system" fn entry_zero(_this: *const c_void) -> u8 {
    0
}

static TEXT_ENTRY_VTABLE: StaticTextEntryVtable = StaticTextEntryVtable {
    dtor: entry_dtor,
    get_string: entry_get_string,
    get_flags1: entry_zero,
    get_flags2: entry_zero,
    get_meta1: entry_zero,
    get_meta2: entry_zero,
    reserved6: entry_zero,
    reserved7: entry_zero,
};

struct TextRecord {
    hash: u32,
    entry: StaticTextEntry,
}

// SAFETY: immutable once initialized in `OnceLock`.
unsafe impl Sync for TextRecord {}
unsafe impl Send for TextRecord {}

static TEXT_TABLE: OnceLock<Box<[TextRecord]>> = OnceLock::new();

fn text_table() -> &'static [TextRecord] {
    TEXT_TABLE.get_or_init(|| {
        let mut records: Vec<TextRecord> = RAW_ENGLISH_TEXTS
            .iter()
            .map(|&(hash, text)| TextRecord {
                hash,
                entry: StaticTextEntry {
                    vtable: &raw const TEXT_ENTRY_VTABLE,
                    text: text.as_ptr(),
                },
            })
            .collect();
        records.sort_unstable_by_key(|r| r.hash);
        records.into_boxed_slice()
    })
}

fn lookup_text_record(hash: u32) -> Option<&'static TextRecord> {
    let table = text_table();
    let idx = table.binary_search_by_key(&hash, |r| r.hash).ok()?;
    Some(&table[idx])
}

// ---- Native Rockstar `Stepper60A0` (`0xCFC54AD4`) row & vtables ----

/// 8-byte aligned copy of Rockstar's `0xD8`-byte UI property path buffer:
/// `+0x00` = `ptr: *const u32` (points to `&self.0[0x10]`),
/// `+0x08` = `len: usize` (`count as usize`),
/// `+0x10..+0xD0` = inline `[u32; 48]` path hash stack,
/// `+0xD0` = `count: i32`.
#[repr(C, align(8))]
struct UiPathBuf([u8; 0xD8]);

impl UiPathBuf {
    const fn zeroed() -> Self {
        Self([0u8; 0xD8])
    }

    /// Deep-copies `src` (`0xD8` bytes) and fixes up the internal pointer at
    /// `+0x00` so it points into `self.0[0x10]` instead of the caller's stack.
    /// Returns `false` if `src` is null or its count exceeds 47 (`UIProp_Set*`
    /// pushes 1 property hash onto the 48-element inline array).
    unsafe fn copy_from(&mut self, src: *const c_void) -> bool {
        if src.is_null() {
            return false;
        }
        let src_bytes = src.cast::<u8>();
        // SAFETY: `src` is a live `0xD8`-byte Rockstar `ui_path` struct.
        let count_i32 = unsafe { src_bytes.add(0xD0).cast::<i32>().read_unaligned() };
        if !(0..=47).contains(&count_i32) {
            return false;
        }
        let count = count_i32 as usize;
        // SAFETY: both buffers are valid for `0xD8` non-overlapping bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(src_bytes, self.0.as_mut_ptr(), 0xD8);
        }
        // If `src`'s span pointer pointed out-of-line instead of inline `+0x10`,
        // mirror its `count` u32 elements into our inline `+0x10` buffer.
        // SAFETY: reading the header pair from `src` (`+0x00` ptr, `+0x08` len).
        let (src_ptr, src_len) = unsafe {
            (
                src_bytes.cast::<*const u32>().read_unaligned(),
                src_bytes.add(0x08).cast::<usize>().read_unaligned(),
            )
        };
        let src_inline = unsafe { src_bytes.add(0x10).cast::<u32>() };
        if !src_ptr.is_null() && src_len == count && count > 0 && src_ptr != src_inline {
            // SAFETY: `count <= 47` fits within the 48-u32 inline buffer at `+0x10`.
            unsafe {
                std::ptr::copy_nonoverlapping(src_ptr, self.0.as_mut_ptr().add(0x10).cast::<u32>(), count);
            }
        }
        self.fixup_header(count);
        true
    }

    fn count(&self) -> i32 {
        // SAFETY: `0xD0..0xD4` is in-bounds of `[u8; 0xD8]`.
        unsafe { self.0.as_ptr().add(0xD0).cast::<i32>().read_unaligned() }
    }

    fn fixup_header(&mut self, count: usize) {
        let inline_ptr = unsafe { self.0.as_mut_ptr().add(0x10) as usize };
        // SAFETY: `self.0` is 8-byte aligned; offsets `0x00` and `0x08` are aligned `usize`s.
        unsafe {
            self.0.as_mut_ptr().cast::<usize>().write(inline_ptr);
            self.0.as_mut_ptr().add(0x08).cast::<usize>().write(count);
            self.0.as_mut_ptr().add(0xD0).cast::<i32>().write(count as i32);
        }
    }

    fn as_mut_cvoid(&mut self) -> Option<*mut c_void> {
        let c = self.count();
        if !(0..=47).contains(&c) {
            return None;
        }
        self.fixup_header(c as usize);
        Some(self.0.as_mut_ptr().cast())
    }
}

/// Binary-exact `#[repr(C)]` prefix (`0x00..0x80`) matching Rockstar's
/// `Stepper60A0` reflected `parStructure`, followed by Rust-owned private state.
#[repr(C)]
struct CustomStepperRow {
    vt0: *const [usize; 10],         // +0x00
    vt_hdr: *const [usize; 5],       // +0x08
    vt_desc: *const [usize; 9],      // +0x10
    sort_order: u32,                 // +0x18 (descending!)
    title_hash: u32,                 // +0x1C (vt_hdr[1] reads [hdr+0x14])
    desc_hash: u32,                  // +0x20 (vt_desc[1] reads [desc+0x10])
    _pad24: [u32; 3],                // +0x24..+0x30
    secondary_desc_hash: u32,        // +0x30 (vt_desc[3] reads [desc+0x20])
    widget_template_hash: u32,       // +0x34 (0xCFC54AD4)
    state: u8,                       // +0x38 (0=enabled, 1=locked/disabled, 2=hidden)
    is_enabled_ui: u8,               // +0x39
    is_modified_ui: u8,              // +0x3A
    _pad3b: [u8; 5],                 // +0x3B..+0x40
    _rockstar_setting_ref: [u64; 4], // +0x40..+0x60 (never dereferenced)
    vt_ctrl: *const [usize; 2],      // +0x60 (QueryInterface 0x5A2CBC58)
    choice_text_hash: u32,           // +0x68 (prop 0x8ADDE3CC)
    current_index: u32,              // +0x6C (prop 0xF4E53011)
    min_index: u32,                  // +0x70
    max_index: u32,                  // +0x74
    step_size: u32,                  // +0x78
    _pad7c: u32,                     // +0x7C
    // ---- Rust private fields (+0x80..) ----
    setting_key: &'static str,
    choices: &'static [u32],
    saved_ui_path: UiPathBuf,
    has_ui_path: bool,
}

#[repr(C)]
struct SectionDesc {
    hash: u32,
    sort_order: u32,
}

/// Binary-exact `0x20`-byte layout of Rockstar's `CSettingsScreen_Model::Section`
/// verified in `0x0239AEB0`, `0x0239B020`, `0x0239C630`, and `0x0239E120`.
#[repr(C)]
struct RawSection {
    cap: u32,               // +0x00
    len: u32,               // +0x04
    rows: *mut *mut c_void, // +0x08
    title_hash: u32,        // +0x10
    sort_order: u32,        // +0x14
    visible: u8,            // +0x18 (1 = visible)
    _pad: [u8; 7],          // +0x19..+0x20
}

struct RowVtables {
    vt0: [usize; 10],
    vt_hdr: [usize; 5],
    vt_desc: [usize; 9],
    vt_ctrl: [usize; 2],
}

// SAFETY: vtable arrays are write-once immutable function pointer tables.
unsafe impl Sync for RowVtables {}
unsafe impl Send for RowVtables {}

static SPEC: OnceLock<SettingsGraphicsTab> = OnceLock::new();
static ROW_VTABLES: OnceLock<RowVtables> = OnceLock::new();
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_SETTINGS_SCREEN: AtomicUsize = AtomicUsize::new(0);

static ON_ENTER_ORIG: AtomicUsize = AtomicUsize::new(0);
static SHUTDOWN_ORIG: AtomicUsize = AtomicUsize::new(0);
static POPULATE_TABS_ORIG: AtomicUsize = AtomicUsize::new(0);
static ADD_TAB_ORIG: AtomicUsize = AtomicUsize::new(0);
static BUILD_CATEGORY_ORIG: AtomicUsize = AtomicUsize::new(0);
static SECTION_COUNT_ORIG: AtomicUsize = AtomicUsize::new(0);
/// Binary-exact 6-byte (8-byte padded) `fwui` type descriptor passed by hidden
/// pointer on Win64 MSVC ABI (`0x022EC2BE`, `0x022EC400`, `0x005929A5`).
/// Only bytes `0..6` (`sub`, `flags`, `extra`) are read from caller pointers.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FwuiTypeMeta {
    sub: u32,
    flags: u8,
    extra: u8,
    _pad: [u8; 2],
}

static META_ATHASHSTRING_9_1: FwuiTypeMeta = FwuiTypeMeta {
    sub: 9,
    flags: 1,
    extra: 0,
    _pad: [0; 2],
};

/// `Fwui_ReadCoerce @ 0x00592930` exact Win64 ABI verified from `0x022EC2F5..0x022EC33B`
/// and `0x022EC463..0x022EC47A`.
type FwuiReadCoerceFn = extern "system" fn(
    dst_buf: *mut c_void,
    dst_size: usize,
    dst_type: u8,
    dst_meta: *const FwuiTypeMeta,
    src_buf: *const c_void,
    src_size: usize,
    src_type: u8,
    src_meta: *const FwuiTypeMeta,
) -> u32;

/// Copies only the 6 ABI-defined bytes (`sub`, `flags`, `extra`) from a
/// caller-provided `FwuiTypeMeta*` without reading past byte 6.
unsafe fn read_fwui_meta(ptr: *const FwuiTypeMeta) -> FwuiTypeMeta {
    let bytes = ptr.cast::<u8>();
    // SAFETY: Win64 MSVC hidden pointer to 6-byte `FwuiTypeMeta`.
    unsafe {
        FwuiTypeMeta {
            sub: bytes.cast::<u32>().read_unaligned(),
            flags: bytes.add(4).read(),
            extra: bytes.add(5).read(),
            _pad: [0; 2],
        }
    }
}

static RESET_CATEGORY_ORIG: AtomicUsize = AtomicUsize::new(0);
static RESET_SELECTED_ORIG: AtomicUsize = AtomicUsize::new(0);
static HASHMAP2_CONVERT_ORIG: AtomicUsize = AtomicUsize::new(0);
static FIND_TEXT_ENTRY_ORIG: AtomicUsize = AtomicUsize::new(0);
static GET_TEXT_ORIG: AtomicUsize = AtomicUsize::new(0);
static PAUSE_ON_INIT_BOOLS_ORIG: AtomicUsize = AtomicUsize::new(0);
static PAUSE_ON_UPDATE_BOOLS_ORIG: AtomicUsize = AtomicUsize::new(0);
static PAUSE_UPDATE_BOOL0_ORIG: AtomicUsize = AtomicUsize::new(0);
static STORE_CONDITION_ORIG: AtomicUsize = AtomicUsize::new(0);
static ACCOUNT_PICKER_ON_EVENT_ORIG: AtomicUsize = AtomicUsize::new(0);
static LANDING_PICKER_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Remaps the landing-screen bottom bar `"Account Picker"` text hash
/// (`0x52F6_0F96`) to `landing_settings` (`0xFBA3_FBFE` = `"Settings"` / `"الإعدادات"`)
/// whenever the `[Y]` redirect hook is active.
#[inline]
const fn remap_text_hash(hash: u32, landing_active: bool) -> u32 {
    if landing_active && hash == LANDING_ACCOUNT_PICKER_TEXT_HASH {
        SETTINGS_TEXT_HASH
    } else {
        hash
    }
}

type WriteTagFn = extern "system" fn(*mut u32);
type CheckPtrFn = extern "system" fn(*const c_void) -> u8;
type RttiIsTypeFn = extern "system" fn(*mut c_void, *const u32) -> u8;

/// Replicates Rockstar's exact 2-step RTTI check from `0x027ED5F0` (`0x02390CA0`
/// + `event->vtable[0]`, null-check `payload = *(event + 0x18)` + `0x00299090`,
/// `0x0237A0B0` + `payload->vtable[0]`) and returns `Some(*(u32*)(payload + 8))`
/// when matched, or `None` on any non-matching event or null pointer.
unsafe fn extract_landing_action_hash(
    event: *mut c_void,
    event_type_tag: WriteTagFn,
    payload_non_null: CheckPtrFn,
    payload_type_tag: WriteTagFn,
    event_payload_at: usize,
    payload_action_at: usize,
) -> Option<u32> {
    if event.is_null() {
        return None;
    }
    let mut tag1: u32 = 0;
    event_type_tag(&raw mut tag1);
    // SAFETY: `event` is a non-null polymorphic `fwui` event object.
    let ev_vt = unsafe { *event.cast::<*const usize>() };
    if ev_vt.is_null() {
        return None;
    }
    let ev_is_type_addr = unsafe { *ev_vt };
    if ev_is_type_addr == 0 {
        return None;
    }
    let ev_is_type: RttiIsTypeFn = unsafe { std::mem::transmute(ev_is_type_addr) };
    if ev_is_type(event, &raw const tag1) == 0 {
        return None;
    }

    // SAFETY: verified event type carries payload pointer at `+0x18`.
    let payload = unsafe {
        event
            .cast::<u8>()
            .add(event_payload_at)
            .cast::<*mut c_void>()
            .read_unaligned()
    };
    if payload.is_null() || payload_non_null(payload) == 0 {
        return None;
    }

    let mut tag2: u32 = 0;
    payload_type_tag(&raw mut tag2);
    // SAFETY: `payload` is a non-null polymorphic payload object.
    let pl_vt = unsafe { *payload.cast::<*const usize>() };
    if pl_vt.is_null() {
        return None;
    }
    let pl_is_type_addr = unsafe { *pl_vt };
    if pl_is_type_addr == 0 {
        return None;
    }
    let pl_is_type: RttiIsTypeFn = unsafe { std::mem::transmute(pl_is_type_addr) };
    if pl_is_type(payload, &raw const tag2) == 0 {
        return None;
    }

    // SAFETY: verified payload type carries `action_hash: u32` at `+0x08`.
    let action_hash = unsafe {
        payload
            .cast::<u8>()
            .add(payload_action_at)
            .cast::<u32>()
            .read_unaligned()
    };
    Some(action_hash)
}

extern "system" fn account_picker_on_event_detour(this: *mut c_void, event: *mut c_void) {
    type Orig = extern "system" fn(*mut c_void, *mut c_void);
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig =
        unsafe { std::mem::transmute(ACCOUNT_PICKER_ON_EVENT_ORIG.load(Ordering::Acquire)) };
    if this.is_null() || event.is_null() {
        return;
    }
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base != 0
        && let Some(spec) = SPEC.get()
    {
        let picker = spec.landing_account_picker;
        // SAFETY: all 4 helper RVAs verified fail-closed against 1.0.2.1 bytes before install.
        let event_type_tag: WriteTagFn =
            unsafe { std::mem::transmute(base + picker.event_type_tag.rva) };
        let payload_non_null: CheckPtrFn =
            unsafe { std::mem::transmute(base + picker.payload_non_null.rva) };
        let payload_type_tag: WriteTagFn =
            unsafe { std::mem::transmute(base + picker.payload_type_tag.rva) };

        if let Some(action_hash) = unsafe {
            extract_landing_action_hash(
                event,
                event_type_tag,
                payload_non_null,
                payload_type_tag,
                picker.event_payload_at,
                picker.payload_action_at,
            )
        } && action_hash == picker.action_hash
        {
            if ACTIVE_SETTINGS_SCREEN.load(Ordering::Acquire) == 0 {
                // On GTA VI 1.0.2.1's pre-game Landing Screen (`boot_flow`), the
                // in-game pause/settings Scaleform `.gfx` assets are not yet
                // mounted, so launching `settings_menu` renders blank grey.
                // Opening LivingPrism's standalone GPU-rendered Settings overlay
                // gives instant 120 FPS access to all settings with clean `[B]` return.
                larp_hle::settings::open_landing_settings_menu();
                tracing::info!(
                    "hook: landing [Y] Account Picker opened standalone LivingPrism Settings overlay"
                );
            }
            // Return without calling `orig` so `0x0220F510` is skipped and `[this+0x80]` stays 0.
            return;
        }
    }
    orig(this, event);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PauseHideProbe {
    None,
    Bool0,
    Bool1,
    Bool5,
    Bool9,
    Bool10,
    CondNo,
}

fn parse_pause_hide_probe(raw: Option<&str>) -> PauseHideProbe {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") => PauseHideProbe::Bool5,
        Some("none" | "0" | "off" | "false" | "no") => PauseHideProbe::None,
        Some("bool0") => PauseHideProbe::Bool0,
        Some("bool1") => PauseHideProbe::Bool1,
        Some("bool5") => PauseHideProbe::Bool5,
        Some("bool9") => PauseHideProbe::Bool9,
        Some("bool10") => PauseHideProbe::Bool10,
        Some("cond_no") | Some("condno") => PauseHideProbe::CondNo,
        _ => PauseHideProbe::Bool5,
    }
}

fn pause_hide_probe() -> PauseHideProbe {
    static MODE: OnceLock<PauseHideProbe> = OnceLock::new();
    *MODE.get_or_init(|| {
        parse_pause_hide_probe(std::env::var("LARP_PAUSE_HIDE_PROBE").ok().as_deref())
    })
}

fn probe_setter_rva(mode: PauseHideProbe, probe: PauseMenuProbe) -> Option<usize> {
    match mode {
        PauseHideProbe::Bool0 => Some(probe.set_bool0_rva),
        PauseHideProbe::Bool1 => Some(probe.set_bool1_rva),
        PauseHideProbe::Bool5 => Some(probe.set_bool5_rva),
        PauseHideProbe::Bool9 => Some(probe.set_bool9_rva),
        PauseHideProbe::Bool10 => Some(probe.set_bool10_rva),
        PauseHideProbe::None | PauseHideProbe::CondNo => None,
    }
}

unsafe fn apply_pause_bool_probe(this: *mut c_void) {
    if this.is_null() {
        return;
    }
    let Some(spec) = SPEC.get() else {
        return;
    };
    let Some(setter_rva) = probe_setter_rva(pause_hide_probe(), spec.pause_menu_probe) else {
        return;
    };
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    // SAFETY: verified in `OnUpdateBools @ 0x023568A1` & `UpdateBool0 @ 0x02356E2A`:
    // all `SetBoolN` helpers expect `rcx = this + 0x80` (`&this->bools[0]`), `dl = 0`.
    let bools_base = unsafe { this.cast::<u8>().add(spec.pause_menu_probe.bools_offset).cast::<c_void>() };
    type SetBoolFn = extern "system" fn(*mut c_void, u8);
    let setter: SetBoolFn = unsafe { std::mem::transmute(base + setter_rva) };
    setter(bools_base, 0);
}

extern "system" fn pause_on_init_bools_detour(this: *mut c_void) {
    type Orig = extern "system" fn(*mut c_void);
    let orig: Orig = unsafe { std::mem::transmute(PAUSE_ON_INIT_BOOLS_ORIG.load(Ordering::Acquire)) };
    orig(this);
    unsafe { apply_pause_bool_probe(this) };
}

extern "system" fn pause_on_update_bools_detour(this: *mut c_void) {
    type Orig = extern "system" fn(*mut c_void);
    let orig: Orig = unsafe { std::mem::transmute(PAUSE_ON_UPDATE_BOOLS_ORIG.load(Ordering::Acquire)) };
    orig(this);
    unsafe { apply_pause_bool_probe(this) };
}

extern "system" fn pause_update_bool0_detour(this: *mut c_void, arg2: u32) {
    type Orig = extern "system" fn(*mut c_void, u32);
    let orig: Orig = unsafe { std::mem::transmute(PAUSE_UPDATE_BOOL0_ORIG.load(Ordering::Acquire)) };
    orig(this, arg2);
    unsafe { apply_pause_bool_probe(this) };
}

extern "system" fn store_condition_detour(this: *mut c_void) {
    type Orig = extern "system" fn(*mut c_void);
    let orig: Orig = unsafe { std::mem::transmute(STORE_CONDITION_ORIG.load(Ordering::Acquire)) };
    orig(this);
    if pause_hide_probe() == PauseHideProbe::CondNo
        && !this.is_null()
        && let Some(spec) = SPEC.get()
    {
        // SAFETY: `StoreCondition` tail-calls `0x00864100` which writes `u32` at `[this + 0x18]`.
        unsafe {
            this.cast::<u8>()
                .add(spec.pause_menu_probe.store_cond_result_at)
                .cast::<u32>()
                .write_unaligned(spec.pause_menu_probe.store_cond_no_hash);
        }
    }
}

thread_local! {
    static INJECT_TAB_ZERO: Cell<bool> = const { Cell::new(false) };
    static BUILDING_CUSTOM_CAT: Cell<u32> = const { Cell::new(0) };
}

struct ThreadFlagGuard(&'static std::thread::LocalKey<Cell<bool>>);

impl ThreadFlagGuard {
    fn arm(key: &'static std::thread::LocalKey<Cell<bool>>) -> Self {
        key.with(|c| c.set(true));
        Self(key)
    }
}

impl Drop for ThreadFlagGuard {
    fn drop(&mut self) {
        self.0.with(|c| c.set(false));
    }
}

struct ThreadCategoryGuard {
    key: &'static std::thread::LocalKey<Cell<u32>>,
    prev: u32,
}

impl ThreadCategoryGuard {
    fn arm(key: &'static std::thread::LocalKey<Cell<u32>>, cat: u32) -> Self {
        let prev = key.with(|c| c.replace(cat));
        Self { key, prev }
    }
}

impl Drop for ThreadCategoryGuard {
    fn drop(&mut self) {
        self.key.with(|c| c.set(self.prev));
    }
}

// ---- CustomStepperRow vtable callbacks ----

unsafe fn destroy_row_at_offset(this: *mut c_void, offset: usize, flags: u32) -> *mut c_void {
    if this.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: sub-object pointer sits at exact `offset` bytes inside a Box-allocated `CustomStepperRow`.
    let row = unsafe { this.cast::<u8>().sub(offset).cast::<CustomStepperRow>() };
    if (flags & 1) != 0 {
        // SAFETY: allocated via `Box::into_raw` in `build_row`; never freed by Rockstar's pool.
        drop(unsafe { Box::from_raw(row) });
    }
    row.cast()
}

extern "system" fn custom_row_dtor(this: *mut c_void, flags: u32) -> *mut c_void {
    // SAFETY: `this` is `CustomStepperRow*` (offset 0).
    unsafe { destroy_row_at_offset(this, 0x00, flags) }
}

extern "system" fn custom_hdr_dtor(this: *mut c_void, flags: u32) -> *mut c_void {
    // SAFETY: `this` is `&row.vt_hdr` (offset +0x08).
    unsafe { destroy_row_at_offset(this, 0x08, flags) }
}

extern "system" fn custom_desc_dtor(this: *mut c_void, flags: u32) -> *mut c_void {
    // SAFETY: `this` is `&row.vt_desc` (offset +0x10).
    unsafe { destroy_row_at_offset(this, 0x10, flags) }
}

extern "system" fn custom_ctrl_dtor(this: *mut c_void, flags: u32) -> *mut c_void {
    // SAFETY: `this` is `&row.vt_ctrl` (offset +0x60).
    unsafe { destroy_row_at_offset(this, 0x60, flags) }
}

extern "system" fn custom_init_noop(_this: *mut c_void) {}

extern "system" fn custom_update_state(this: *mut c_void) -> u8 {
    if this.is_null() {
        return 0;
    }
    // SAFETY: `this` is a live `CustomStepperRow*` on the UI thread.
    let row = unsafe { &mut *this.cast::<CustomStepperRow>() };
    if let Some(live) = larp_hle::settings::get_aaa_option_state(row.setting_key) {
        row.state = u8::from(live.locked);
    }
    u8::from(row.state != 2)
}

unsafe fn ui_prop_set_bool(field: *mut u8, val: u8, ui_path: *mut c_void, prop_hash: u32) {
    let Some(spec) = SPEC.get() else {
        return;
    };
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base == 0 || ui_path.is_null() {
        return;
    }
    type SetBool = extern "system" fn(*mut u8, u8, *mut c_void, u32);
    // SAFETY: `ui_prop_set_bool_rva` verified for GTA VI 1.0.2.1 (`0x0239EEE0`).
    let f: SetBool = unsafe { std::mem::transmute(base + spec.ui_prop_set_bool_rva) };
    f(field, val, ui_path, prop_hash);
}

unsafe fn ui_prop_set_u32(field: *mut u32, val: u32, ui_path: *mut c_void, prop_hash: u32) {
    let Some(spec) = SPEC.get() else {
        return;
    };
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base == 0 || ui_path.is_null() {
        return;
    }
    type SetU32 = extern "system" fn(*mut u32, u32, *mut c_void, u32);
    // SAFETY: `ui_prop_set_u32_rva` verified for GTA VI 1.0.2.1 (`0x023A38E0`).
    let f: SetU32 = unsafe { std::mem::transmute(base + spec.ui_prop_set_u32_rva) };
    f(field, val, ui_path, prop_hash);
}

extern "system" fn custom_push_to_ui(this: *mut c_void, ui_path: *mut c_void) {
    if this.is_null() || ui_path.is_null() {
        return;
    }
    // SAFETY: `this` is a live `CustomStepperRow*` and `ui_path` is Rockstar's `0xD8`-byte path.
    let row = unsafe { &mut *this.cast::<CustomStepperRow>() };
    if unsafe { row.saved_ui_path.copy_from(ui_path) } {
        row.has_ui_path = true;
    }
    let Some(live) = larp_hle::settings::get_aaa_option_state(row.setting_key) else {
        return;
    };
    let idx = live.index.min(row.max_index as usize);
    let choice_hash = row.choices[idx];
    let enabled = u8::from(!live.locked);
    let modified = u8::from(live.modified);
    row.state = u8::from(live.locked);

    // SAFETY: `ui_path` is live for the duration of `custom_push_to_ui`.
    unsafe {
        ui_prop_set_bool(&raw mut row.is_modified_ui, modified, ui_path, PROP_IS_MODIFIED_UI);
        ui_prop_set_bool(&raw mut row.is_enabled_ui, enabled, ui_path, PROP_IS_ENABLED_UI);
        ui_prop_set_u32(&raw mut row.choice_text_hash, choice_hash, ui_path, PROP_CHOICE_TEXT_HASH);
        ui_prop_set_u32(&raw mut row.current_index, idx as u32, ui_path, PROP_CURRENT_INDEX);
    }
}

/// Invokes Rockstar's `CSettingsScreen::RefreshHasModified @ 0x0239DCE0(screen)`.
/// Binary-verified: inner row lambda `0x0239DDB0` ONLY reads `row.is_modified_ui`
/// (`+0x3A`) and never dereferences `[row + 0x40]`, then updates `[screen + 0x1B81]`.
unsafe fn refresh_has_modified(screen: *mut c_void) {
    let Some(spec) = SPEC.get() else {
        return;
    };
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base == 0 || screen.is_null() {
        return;
    }
    type RefreshFn = extern "system" fn(*mut c_void);
    // SAFETY: `refresh_has_modified_rva` (`0x0239DCE0`) verified on GTA VI 1.0.2.1.
    let f: RefreshFn = unsafe { std::mem::transmute(base + spec.refresh_has_modified_rva) };
    f(screen);
}

fn apply_live_to_row(
    row: &mut CustomStepperRow,
    live: larp_hle::settings::NativeAaaOptionState,
) {
    let actual_idx = live.index.min(row.max_index as usize);
    let choice_hash = row.choices[actual_idx];
    let enabled = u8::from(!live.locked);
    let modified = u8::from(live.modified);
    row.state = u8::from(live.locked);

    if row.has_ui_path
        && let Some(ui_path) = row.saved_ui_path.as_mut_cvoid()
    {
        // SAFETY: `saved_ui_path` was deep-copied & fixed up on this UI thread, count <= 47.
        unsafe {
            ui_prop_set_u32(&raw mut row.choice_text_hash, choice_hash, ui_path, PROP_CHOICE_TEXT_HASH);
            ui_prop_set_bool(&raw mut row.is_modified_ui, modified, ui_path, PROP_IS_MODIFIED_UI);
            ui_prop_set_bool(&raw mut row.is_enabled_ui, enabled, ui_path, PROP_IS_ENABLED_UI);
            if actual_idx as u32 != row.current_index {
                ui_prop_set_u32(&raw mut row.current_index, actual_idx as u32, ui_path, PROP_CURRENT_INDEX);
            }
        }
    } else {
        row.choice_text_hash = choice_hash;
        row.is_modified_ui = modified;
        row.is_enabled_ui = enabled;
        row.current_index = actual_idx as u32;
    }
}

/// Whether turning `frame_generation` off (`Default` = `0` or `Off` = `1`)
/// should also sync `antilag2` off (`On` = `2` -> `Off` = `1`) so disabling
/// Frame Generation live in the Pause Menu never silently activates AMD
/// Anti-Lag 2 on non-FG gameplay (respecting `LARP_ANTILAG2` env locks).
fn should_sync_antilag2_off(
    setting_key: &str,
    new_fg_index: usize,
    antilag_state: larp_hle::settings::NativeAaaOptionState,
) -> bool {
    setting_key == "frame_generation"
        && new_fg_index <= 1
        && !antilag_state.locked
        && antilag_state.index == 2
}

/// Refreshes a live sibling `CustomStepperRow` matching `target_key` inside the
/// active `CSettingsScreen` (skipping `exclude_row` to prevent aliasing) so
/// coupled live setting syncs reflect immediately in Rockstar's Scaleform UI.
unsafe fn sync_sibling_row_in_screen(
    screen: *mut c_void,
    exclude_row: *const CustomStepperRow,
    target_key: &str,
    live: larp_hle::settings::NativeAaaOptionState,
) {
    if screen.is_null() {
        return;
    }
    let Some(&spec) = SPEC.get() else {
        return;
    };
    let Some(vtables) = ROW_VTABLES.get() else {
        return;
    };
    let expected_vt0 = &raw const vtables.vt0;
    // SAFETY: `screen + 0x1224` (`m_sections.len`) and `screen + 0x1228` (`m_sections.ptr`)
    // are live between `OnEnter` and `Shutdown` on the UI thread.
    unsafe {
        let sec_len = *((screen as usize + spec.screen_sections_len_at) as *const u32) as usize;
        let sec_ptr = *((screen as usize + spec.screen_sections_ptr_at) as *const *const RawSection);
        if sec_ptr.is_null() || sec_len > 64 {
            return;
        }
        for s in 0..sec_len {
            let sec = &*sec_ptr.add(s);
            if sec.rows.is_null() {
                continue;
            }
            let row_count = (sec.len as usize).min(256);
            for r in 0..row_count {
                let row_ptr = *sec.rows.add(r);
                if row_ptr.cast::<CustomStepperRow>() as *const CustomStepperRow == exclude_row {
                    continue;
                }
                if is_our_custom_row(row_ptr, expected_vt0) {
                    let sibling = &mut *row_ptr.cast::<CustomStepperRow>();
                    if sibling.setting_key == target_key {
                        apply_live_to_row(sibling, live);
                        return;
                    }
                }
            }
        }
    }
}

fn sync_antilag2_after_fg_change(
    row_ptr: *const CustomStepperRow,
    setting_key: &str,
    new_index: usize,
    screen: usize,
) {
    if let Some(al_state) = larp_hle::settings::get_aaa_option_state("antilag2")
        && should_sync_antilag2_off(setting_key, new_index, al_state)
        && let Some(al_live) = larp_hle::settings::set_aaa_option_by_index("antilag2", 1)
        && screen != 0
    {
        // SAFETY: `ACTIVE_SETTINGS_SCREEN` is live between `OnEnter` and `Shutdown` on the UI thread.
        unsafe { sync_sibling_row_in_screen(screen as *mut c_void, row_ptr, "antilag2", al_live) };
    }
}

fn reset_custom_row(row: &mut CustomStepperRow) {
    let Some(live) = larp_hle::settings::set_aaa_option_by_index(row.setting_key, 0) else {
        return;
    };
    apply_live_to_row(row, live);
    let row_ptr: *const CustomStepperRow = row;
    let key = row.setting_key;
    let screen = ACTIVE_SETTINGS_SCREEN.load(Ordering::Acquire);
    sync_antilag2_after_fg_change(row_ptr, key, live.index, screen);
}

extern "system" fn custom_stepper_on_change(
    ctrl: *mut c_void,
    member_hash_ptr: *const u32,
    _member_type: u8,
    _field_addr: *mut c_void,
) {
    if ctrl.is_null() || member_hash_ptr.is_null() {
        return;
    }
    // SAFETY: `member_hash_ptr` points to a stack u32 in `Caller_5A2CBC58 @ 0x00592886`.
    let member_hash = unsafe { *member_hash_ptr };
    if member_hash != PROP_CURRENT_INDEX {
        return;
    }
    // SAFETY: `ctrl` is `row + 0x60` returned by `QueryInterface(&0x5A2CBC58)`.
    let row = unsafe { &mut *ctrl.cast::<u8>().sub(0x60).cast::<CustomStepperRow>() };
    let requested = (row.current_index.min(row.max_index)) as usize;
    let Some(live) = larp_hle::settings::set_aaa_option_by_index(row.setting_key, requested) else {
        return;
    };
    apply_live_to_row(row, live);
    let screen = ACTIVE_SETTINGS_SCREEN.load(Ordering::Acquire);
    let row_ptr: *const CustomStepperRow = row;
    let key = row.setting_key;
    sync_antilag2_after_fg_change(row_ptr, key, live.index, screen);
    if screen != 0 {
        // SAFETY: `ACTIVE_SETTINGS_SCREEN` is live between `OnEnter` and `Shutdown` on the UI thread.
        unsafe { refresh_has_modified(screen as *mut c_void) };
    }
}

// ---- Section & row population ----

fn vendor_allows(filter: VendorFilter, vendor: larp_gpu::hwinfo::Vendor) -> bool {
    match filter {
        VendorFilter::All => true,
        VendorFilter::AmdOnly => vendor == larp_gpu::hwinfo::Vendor::Amd,
        VendorFilter::NvidiaOnly => vendor == larp_gpu::hwinfo::Vendor::Nvidia,
    }
}

fn build_row(spec: NativeRowSpec, sort_order: u32, vtables: &'static RowVtables) -> *mut CustomStepperRow {
    let live = larp_hle::settings::get_aaa_option_state(spec.key);
    let max_idx = spec.choices.len().saturating_sub(1);
    let (locked, modified) = match live {
        Some(s) => (s.locked, s.modified),
        None => (false, false),
    };
    let row = Box::new(CustomStepperRow {
        vt0: &raw const vtables.vt0,
        vt_hdr: &raw const vtables.vt_hdr,
        vt_desc: &raw const vtables.vt_desc,
        sort_order,
        title_hash: spec.title_hash,
        desc_hash: spec.desc_hash,
        _pad24: [0; 3],
        secondary_desc_hash: 0,
        widget_template_hash: WIDGET_STEPPER_60A0,
        state: u8::from(locked),
        // Pre-populate `max_index` and `is_modified_ui` so `RefreshHasModified @ 0x0239DCE0`
        // sees modified rows below viewport slot 18 immediately on tab open, while
        // `is_enabled_ui`, `choice_text_hash`, and `current_index` start at 0 so
        // `custom_push_to_ui`'s `UIProp_Set*` change-checks ALWAYS fire on initial
        // bind (driving `PROP_CHOICE_TEXT_HASH` through `HashMap2_Convert -> TextLookup`).
        is_enabled_ui: 0,
        is_modified_ui: u8::from(modified),
        _pad3b: [0; 5],
        _rockstar_setting_ref: [0; 4],
        vt_ctrl: &raw const vtables.vt_ctrl,
        choice_text_hash: 0,
        current_index: 0,
        min_index: 0,
        max_index: max_idx as u32,
        step_size: 1,
        _pad7c: 0,
        setting_key: spec.key,
        choices: spec.choices,
        saved_ui_path: UiPathBuf::zeroed(),
        has_ui_path: false,
    });
    Box::into_raw(row)
}

unsafe fn populate_tab_sections(
    model: *mut c_void,
    spec: SettingsGraphicsTab,
    tab: &'static NativeTabSpec,
) {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    let Some(vtables) = ROW_VTABLES.get() else {
        return;
    };
    if base == 0 || model.is_null() {
        return;
    }

    // Ensure `Stepper60A0` parStructure metadata is registered even when entering
    // Settings straight from the Title / Main Menu before any stock stepper tab.
    let meta_slot = (base + spec.stepper_meta_global_rva) as *const usize;
    if unsafe { meta_slot.read() } == 0 {
        type RegStepper = extern "system" fn() -> *mut c_void;
        // SAFETY: `reg_stepper_rva` (`0x05CA54E0`) registers `Stepper60A0` once idempotently.
        let reg: RegStepper = unsafe { std::mem::transmute(base + spec.reg_stepper_rva) };
        let _ = reg();
        if unsafe { meta_slot.read() } == 0 {
            tracing::warn!("hook: native_graphics Stepper60A0 metadata still null after register; skipping rows");
            return;
        }
    }

    type AddSection = extern "system" fn(*mut c_void, *const SectionDesc) -> *mut u8;
    type SectionGrow = extern "system" fn(*mut u8, u32);
    // SAFETY: verified RVAs for GTA VI 1.0.2.1 (`0x0239E120`, `0x022BE480`).
    let add_section: AddSection = unsafe { std::mem::transmute(base + spec.add_section_rva) };
    let section_grow: SectionGrow = unsafe { std::mem::transmute(base + spec.section_grow_rva) };

    let vendor = larp_hle::settings::native_aaa_vendor();
    let mut total_rows = 0usize;

    for sec in tab.sections {
        let desc = SectionDesc {
            hash: sec.title_hash,
            sort_order: sec.sort_order,
        };
        let section_ptr = add_section(model, &raw const desc);
        if section_ptr.is_null() {
            continue;
        }
        // Rows sort DESCENDING by `sort_order` (`0x023A0C3A`), so assign
        // strictly decreasing sort orders to preserve exact top-to-bottom order.
        let mut row_order: u32 = 1000;
        for &row_def in sec.rows {
            if !vendor_allows(row_def.vendor, vendor) {
                continue;
            }
            // SAFETY: `section_ptr` is a live `0x20`-byte Rockstar `Section`:
            // `+0x00` cap: u32, `+0x04` len: u32, `+0x08` arr: *mut *mut c_void.
            unsafe {
                let cap = section_ptr.cast::<u32>().read();
                let len = section_ptr.add(0x04).cast::<u32>().read();
                if len == cap {
                    let grow_by = if cap >= 2 { cap >> 1 } else { 1 };
                    section_grow(section_ptr, cap + grow_by);
                }
                let new_cap = section_ptr.cast::<u32>().read();
                let arr = section_ptr.add(0x08).cast::<*mut *mut c_void>().read();
                if arr.is_null() || len >= new_cap {
                    continue;
                }
                let row_ptr = build_row(row_def, row_order, vtables);
                arr.add(len as usize).write(row_ptr.cast());
                section_ptr.add(0x04).cast::<u32>().write(len + 1);
            }
            row_order = row_order.saturating_sub(1);
            total_rows += 1;
        }
    }
    tracing::debug!(
        category = format_args!("{:#010x}", tab.category_hash),
        sections = tab.sections.len(),
        rows = total_rows,
        ?vendor,
        "hook: populated native Rockstar fwui custom tab rows"
    );
}

/// Matches Rockstar's `0x0239AD40` (`0x0239AEB0` + `0x0239B070`) and
/// `FindRowByListIndex @ 0x0239C580` (`0x0239C630` + `0x0239C6C0`):
/// `sel` (`[screen + 0x1B70]`) is a 0-based index over VISIBLE ROWS ONLY
/// (skipping sections where `visible != 1` and rows where `state == 2`;
/// section headers and dividers are NOT counted).
unsafe fn find_visible_row_by_index(
    sections: *const RawSection,
    sec_count: usize,
    sel: i32,
) -> Option<*mut c_void> {
    if sections.is_null() || sel < 0 || sec_count > 64 {
        return None;
    }
    let target = sel as usize;
    let mut vis_index = 0usize;
    for s in 0..sec_count {
        // SAFETY: caller passes `m_sections` (`ptr`, `len`) from `CSettingsScreen`.
        let sec = unsafe { &*sections.add(s) };
        if sec.visible != 1 || sec.rows.is_null() {
            continue;
        }
        let row_count = (sec.len as usize).min(256);
        for r in 0..row_count {
            // SAFETY: `r < sec.len` within section row pointer array.
            let row_ptr = unsafe { *sec.rows.add(r) };
            if row_ptr.is_null() {
                continue;
            }
            // SAFETY: every settings row has `state: u8` at `+0x38` (`2` = hidden).
            let state = unsafe { *row_ptr.cast::<u8>().add(0x38) };
            if state == 2 {
                continue;
            }
            if vis_index == target {
                return Some(row_ptr);
            }
            vis_index += 1;
        }
    }
    None
}

unsafe fn is_our_custom_row(row_ptr: *mut c_void, expected_vt0: *const [usize; 10]) -> bool {
    if row_ptr.is_null() {
        return false;
    }
    // SAFETY: non-null polymorphic row object has its primary vtable pointer at `+0x00`.
    unsafe { *row_ptr.cast::<*const [usize; 10]>() == expected_vt0 }
}

unsafe fn screen_is_graphics_category(screen: *mut c_void, spec: SettingsGraphicsTab) -> bool {
    if screen.is_null() {
        return false;
    }
    // SAFETY: `screen + 0x1234` (`model + 0x22C`) holds active `categoryHash` (`u32`).
    let cat = unsafe { *((screen as usize + spec.screen_category_at) as *const u32) };
    is_our_graphics_category(cat)
}

/// Pure testable passthrough helper for `HashMap2_Convert @ 0x022EC2A0`.
/// Passes ONLY our own `LP_GFX_*` `atHashString` (`in_type == 0x0B`) hashes
/// through unchanged to `TextLookup @ 0x010FBE30` so stepper choice text renders
/// visibly while Rockstar's `Language` row (`0x08659ED8`) and every other widget
/// fall through cleanly to `orig`.
unsafe fn try_hashmap2_passthrough(
    read_coerce: FwuiReadCoerceFn,
    out_buf: *mut c_void,
    out_size: usize,
    out_type: u8,
    out_meta: *const FwuiTypeMeta,
    in_buf: *const c_void,
    in_size: usize,
    in_type: u8,
    in_meta: *const FwuiTypeMeta,
) -> Option<u32> {
    if in_type != 0x0B
        || in_buf.is_null()
        || in_meta.is_null()
        || out_buf.is_null()
        || out_meta.is_null()
    {
        return None;
    }
    // SAFETY: `in_meta` is a valid non-null Win64 hidden pointer to 6-byte `FwuiTypeMeta`.
    let in_meta_copy = unsafe { read_fwui_meta(in_meta) };
    let mut in_hash: u32 = 0;
    let ok = read_coerce(
        (&raw mut in_hash).cast(),
        std::mem::size_of::<u32>(),
        0x0B,
        &raw const META_ATHASHSTRING_9_1,
        in_buf,
        in_size,
        in_type,
        &raw const in_meta_copy,
    );
    if ok == 0 || in_hash == 0 || lookup_text_record(in_hash).is_none() {
        return None;
    }
    // SAFETY: `out_meta` is a valid non-null Win64 hidden pointer to 6-byte `FwuiTypeMeta`.
    let out_meta_copy = unsafe { read_fwui_meta(out_meta) };
    Some(read_coerce(
        out_buf,
        out_size,
        out_type,
        &raw const out_meta_copy,
        (&raw const in_hash).cast(),
        std::mem::size_of::<u32>(),
        0x0B,
        &raw const META_ATHASHSTRING_9_1,
    ))
}

// ---- Detours ----

extern "system" fn hashmap2_convert_detour(
    this: *const c_void,
    out_buf: *mut c_void,
    out_size: usize,
    out_type: u8,
    out_meta: *const FwuiTypeMeta,
    in_buf: *const c_void,
    in_size: usize,
    in_type: u8,
    in_meta: *const FwuiTypeMeta,
) -> u32 {
    if in_type == 0x0B
        && !in_buf.is_null()
        && !in_meta.is_null()
        && !out_buf.is_null()
        && !out_meta.is_null()
        && let Some(spec) = SPEC.get()
    {
        let base = IMAGE_BASE.load(Ordering::Acquire);
        if base != 0 {
            // SAFETY: `fwui_read_coerce_rva` (`0x00592930`) verified on GTA VI 1.0.2.1.
            let read_coerce: FwuiReadCoerceFn =
                unsafe { std::mem::transmute(base + spec.fwui_read_coerce_rva) };
            if let Some(rc) = unsafe {
                try_hashmap2_passthrough(
                    read_coerce,
                    out_buf,
                    out_size,
                    out_type,
                    out_meta,
                    in_buf,
                    in_size,
                    in_type,
                    in_meta,
                )
            } {
                return rc;
            }
        }
    }
    type Orig = extern "system" fn(
        *const c_void,
        *mut c_void,
        usize,
        u8,
        *const FwuiTypeMeta,
        *const c_void,
        usize,
        u8,
        *const FwuiTypeMeta,
    ) -> u32;
    // SAFETY: saved by `larp_loader::detour` with matching 9-arg Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(HASHMAP2_CONVERT_ORIG.load(Ordering::Acquire)) };
    orig(
        this, out_buf, out_size, out_type, out_meta, in_buf, in_size, in_type, in_meta,
    )
}

extern "system" fn on_enter_detour(screen: *mut c_void) {
    type Orig = extern "system" fn(*mut c_void);
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(ON_ENTER_ORIG.load(Ordering::Acquire)) };
    ACTIVE_SETTINGS_SCREEN.store(screen as usize, Ordering::Release);
    larp_hle::mousehook::set_settings_screen_active(true);
    larp_hle::settings::begin_native_settings_session();
    orig(screen);
}

extern "system" fn shutdown_detour(screen: *mut c_void) {
    type Orig = extern "system" fn(*mut c_void);
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(SHUTDOWN_ORIG.load(Ordering::Acquire)) };
    ACTIVE_SETTINGS_SCREEN.store(0, Ordering::Release);
    larp_hle::settings::close_graphics_menu();
    orig(screen);
    larp_hle::mousehook::set_settings_screen_active(false);
    if larp_hle::settings::has_pending_restart_changes() {
        larp_hle::settings::open_restart_confirm_modal();
    } else {
        larp_hle::settings::clear_restart_session();
    }
}

extern "system" fn populate_tabs_detour(screen: *mut c_void) {
    type Orig = extern "system" fn(*mut c_void);
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(POPULATE_TABS_ORIG.load(Ordering::Acquire)) };
    let _arm = ThreadFlagGuard::arm(&INJECT_TAB_ZERO);
    orig(screen);
}

extern "system" fn add_tab_detour(
    screen: *mut c_void,
    cat_hash_ptr: *const u32,
    tab_id: u32,
    text_hash: u32,
    header_hash: u32,
) {
    type Orig = extern "system" fn(*mut c_void, *const u32, u32, u32, u32);
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(ADD_TAB_ORIG.load(Ordering::Acquire)) };
    let inject_now = INJECT_TAB_ZERO.with(|c| c.replace(false));
    if inject_now
        && !screen.is_null()
        && let Some(spec) = SPEC.get()
    {
        // Inject 3 native front tabs (`Display`, `Performance`, `Graphics`) at
        // indices `0, 1, 2` using the standard Settings list page template
        // (`default_header_hash = 0xE4DF46D5`), NOT Controls' diagram (`0x23683A0D`).
        for tab in TABS {
            let cat = tab.category_hash;
            orig(
                screen,
                &raw const cat,
                tab.tab_id_hash,
                tab.title_hash,
                spec.default_header_hash,
            );
        }
    }
    // Omit the dead `ACCOUNT` (`الحساب`) tab (`0x5926D505`); Rockstar's own
    // `PopulateTabs @ 0x023A56D3` skips it cleanly when disabled.
    if !cat_hash_ptr.is_null() && unsafe { *cat_hash_ptr } == ACCOUNT_TAB_CATEGORY_HASH {
        return;
    }
    orig(screen, cat_hash_ptr, tab_id, text_hash, header_hash);
}

extern "system" fn build_category_detour(model: *mut c_void, cat_hash_ptr: *const u32) {
    type Orig = extern "system" fn(*mut c_void, *const u32);
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(BUILD_CATEGORY_ORIG.load(Ordering::Acquire)) };
    let cat = if cat_hash_ptr.is_null() {
        0
    } else {
        unsafe { *cat_hash_ptr }
    };
    if is_our_graphics_category(cat) {
        let _arm = ThreadCategoryGuard::arm(&BUILDING_CUSTOM_CAT, cat);
        orig(model, cat_hash_ptr);
    } else {
        orig(model, cat_hash_ptr);
    }
}

extern "system" fn section_count_detour(model: *mut c_void, out_total_rows: *mut u32) -> u32 {
    type Orig = extern "system" fn(*mut c_void, *mut u32) -> u32;
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(SECTION_COUNT_ORIG.load(Ordering::Acquire)) };
    let active_cat = BUILDING_CUSTOM_CAT.with(Cell::get);
    if let Some(tab) = tab_by_category(active_cat)
        && !model.is_null()
        && let Some(&spec) = SPEC.get()
    {
        // SAFETY: `model + 0x21C` is `m_sections.len` (`u32`).
        let existing = unsafe { *((model as usize + spec.section_count_at) as *const u32) };
        if existing == 0 {
            // SAFETY: inside `BuildCategory` for our active custom tab on the UI
            // thread, immediately prior to Rockstar's own `SectionCount` sort & bind.
            unsafe { populate_tab_sections(model, spec, tab) };
        }
    }
    orig(model, out_total_rows)
}

extern "system" fn reset_category_detour(screen: *mut c_void) {
    type Orig = extern "system" fn(*mut c_void);
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(RESET_CATEGORY_ORIG.load(Ordering::Acquire)) };
    let Some(&spec) = SPEC.get() else {
        orig(screen);
        return;
    };
    if !unsafe { screen_is_graphics_category(screen, spec) } {
        orig(screen);
        return;
    }
    let Some(vtables) = ROW_VTABLES.get() else {
        return;
    };
    let expected_vt0 = &raw const vtables.vt0;
    // SAFETY: `screen + 0x1224` (`m_sections.len`) and `screen + 0x1228` (`m_sections.ptr`)
    // verified in `ResetCategory @ 0x023A6F4E..0x023A6F54`.
    unsafe {
        let sec_len = *((screen as usize + spec.screen_sections_len_at) as *const u32) as usize;
        let sec_ptr = *((screen as usize + spec.screen_sections_ptr_at) as *const *const RawSection);
        if !sec_ptr.is_null() && sec_len <= 64 {
            for s in 0..sec_len {
                let sec = &*sec_ptr.add(s);
                if sec.rows.is_null() {
                    continue;
                }
                let row_count = (sec.len as usize).min(256);
                for r in 0..row_count {
                    let row_ptr = *sec.rows.add(r);
                    if is_our_custom_row(row_ptr, expected_vt0) {
                        reset_custom_row(&mut *row_ptr.cast::<CustomStepperRow>());
                    }
                }
            }
        }
        refresh_has_modified(screen);
    }
}

extern "system" fn reset_selected_detour(screen: *mut c_void) {
    type Orig = extern "system" fn(*mut c_void);
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(RESET_SELECTED_ORIG.load(Ordering::Acquire)) };
    let Some(&spec) = SPEC.get() else {
        orig(screen);
        return;
    };
    if !unsafe { screen_is_graphics_category(screen, spec) } {
        orig(screen);
        return;
    }
    let Some(vtables) = ROW_VTABLES.get() else {
        return;
    };
    let expected_vt0 = &raw const vtables.vt0;
    // SAFETY: `screen + 0x1B70` (`selectedRow`), `0x1224` (`m_sections.len`), and
    // `0x1228` (`m_sections.ptr`) verified in `ResetSelected @ 0x023A70FD` & `0x0239AE88`.
    unsafe {
        let sel = *((screen as usize + spec.screen_selected_row_at) as *const i32);
        let sec_len = *((screen as usize + spec.screen_sections_len_at) as *const u32) as usize;
        let sec_ptr = *((screen as usize + spec.screen_sections_ptr_at) as *const *const RawSection);
        if let Some(row_ptr) = find_visible_row_by_index(sec_ptr, sec_len, sel)
            && is_our_custom_row(row_ptr, expected_vt0)
        {
            reset_custom_row(&mut *row_ptr.cast::<CustomStepperRow>());
        }
        refresh_has_modified(screen);
    }
}

extern "system" fn find_text_entry_detour(
    db: *mut c_void,
    hash: u32,
    out_ref: *mut c_void,
) -> *const c_void {
    type Orig = extern "system" fn(*mut c_void, u32, *mut c_void) -> *const c_void;
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(FIND_TEXT_ENTRY_ORIG.load(Ordering::Acquire)) };
    let hash = remap_text_hash(hash, LANDING_PICKER_INSTALLED.load(Ordering::Acquire));
    // Always query the title (and `ArabicVice` via `0x037580D0`) FIRST.
    let res = orig(db, hash, out_ref);
    if !res.is_null() {
        return res;
    }
    lookup_text_record(hash)
        .map_or(std::ptr::null(), |rec| (&raw const rec.entry).cast())
}

extern "system" fn get_text_detour(db: *mut c_void, hash: u32, raw_flag: u8) -> *const c_char {
    type Orig = extern "system" fn(*mut c_void, u32, u8) -> *const c_char;
    // SAFETY: saved by `larp_loader::detour` with matching Win64 ABI.
    let orig: Orig = unsafe { std::mem::transmute(GET_TEXT_ORIG.load(Ordering::Acquire)) };
    let hash = remap_text_hash(hash, LANDING_PICKER_INSTALLED.load(Ordering::Acquire));
    // Always query the title (and `ArabicVice` via `0x037580D0`) FIRST.
    let res = orig(db, hash, raw_flag);
    if !res.is_null() {
        return res;
    }
    lookup_text_record(hash).map_or(std::ptr::null(), |rec| rec.entry.text)
}

// ---- Fail-closed installation ----

fn verify_signature(base: usize, name: &str, f: Function) -> bool {
    // SAFETY: `base` is the mapped title image before title execution.
    let actual = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
    if actual != f.entry {
        tracing::warn!(
            "hook: native_graphics {name} signature mismatch at title+{:#x}: got {:02x?}, expected {:02x?}",
            f.rva,
            actual,
            f.entry
        );
        return false;
    }
    true
}

/// Installs the native Rockstar `fwui` Tab 0 `Graphics` (`الرسوميات`) hooks on
/// GTA VI `1.0.2.1`. Fail-closed on any prologue or `.rdata` vtable mismatch.
pub fn install(blake3_hex: &str, base: usize) {
    let Some(spec) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.settings_graphics_tab)
    else {
        tracing::debug!("hook: native Settings -> Graphics tab unavailable for this build");
        return;
    };

    // Fail-closed: verify ALL 11 detour prologues before touching any code.
    for (name, f) in [
        ("OnEnter", spec.on_enter),
        ("Shutdown", spec.shutdown),
        ("PopulateTabs", spec.populate_tabs),
        ("AddTab", spec.add_tab),
        ("BuildCategory", spec.build_category),
        ("SectionCount", spec.section_count),
        ("ResetCategory", spec.reset_category),
        ("ResetSelected", spec.reset_selected),
        ("HashMap2_Convert", spec.hashmap2_convert),
        ("FindTextEntryLocked", spec.find_text_entry),
        ("GetText", spec.get_text),
    ] {
        if !verify_signature(base, name, f) {
            tracing::warn!("hook: aborting native Settings -> Graphics tab install (fail-closed)");
            return;
        }
    }

    // Fail-closed: verify stock `.rdata` sub-vtable sentinels before copying slots.
    // SAFETY: `base` is the verified mapped 1.0.2.1 image; reading `.rdata` vtables.
    let (hdr_vtable, desc_vtable) = unsafe {
        let hdr = (base + spec.vt_hdr_rva) as *const usize;
        let desc = (base + spec.vt_desc_rva) as *const usize;
        let hdr_s1 = *hdr.add(1);
        let desc_s1 = *desc.add(1);
        if hdr_s1 != base + spec.vt_hdr_slot1_rva || desc_s1 != base + spec.vt_desc_slot1_rva {
            tracing::warn!(
                hdr_s1 = format_args!("{hdr_s1:#x}"),
                desc_s1 = format_args!("{desc_s1:#x}"),
                "hook: native_graphics sub-vtable sentinel mismatch; aborting (fail-closed)"
            );
            return;
        }
        let mut vt_hdr = [0usize; 5];
        vt_hdr[0] = custom_hdr_dtor as *const () as usize;
        for (i, slot) in vt_hdr.iter_mut().enumerate().skip(1) {
            *slot = *hdr.add(i);
        }
        let mut vt_desc = [0usize; 9];
        vt_desc[0] = custom_desc_dtor as *const () as usize;
        for (i, slot) in vt_desc.iter_mut().enumerate().skip(1) {
            *slot = *desc.add(i);
        }
        (vt_hdr, vt_desc)
    };

    let vt0 = [
        custom_row_dtor as *const () as usize,
        base + spec.vt0_slots_rva[0],
        base + spec.vt0_slots_rva[1],
        base + spec.vt0_slots_rva[2],
        base + spec.vt0_slots_rva[3],
        base + spec.vt0_slots_rva[4],
        base + spec.vt0_slots_rva[5],
        custom_init_noop as *const () as usize,
        custom_update_state as *const () as usize,
        custom_push_to_ui as *const () as usize,
    ];
    let vt_ctrl = [
        custom_ctrl_dtor as *const () as usize,
        custom_stepper_on_change as *const () as usize,
    ];

    let _ = SPEC.set(spec);
    let _ = ROW_VTABLES.set(RowVtables {
        vt0,
        vt_hdr: hdr_vtable,
        vt_desc: desc_vtable,
        vt_ctrl,
    });
    IMAGE_BASE.store(base, Ordering::Release);
    let text_count = text_table().len();

    // Install text, HashMap2 passthrough, lifecycle, category builders, and reset
    // handlers BEFORE PopulateTabs/AddTab so Tabs 0..2 can never appear without them.
    let ordered: [(&str, Function, usize, &AtomicUsize); 11] = [
        (
            "CTextDatabase::FindEntryLocked",
            spec.find_text_entry,
            find_text_entry_detour as *const () as usize,
            &FIND_TEXT_ENTRY_ORIG,
        ),
        (
            "CTextDatabase::GetText",
            spec.get_text,
            get_text_detour as *const () as usize,
            &GET_TEXT_ORIG,
        ),
        (
            "HashMap2_Convert",
            spec.hashmap2_convert,
            hashmap2_convert_detour as *const () as usize,
            &HASHMAP2_CONVERT_ORIG,
        ),
        (
            "CSettingsScreen::OnEnter",
            spec.on_enter,
            on_enter_detour as *const () as usize,
            &ON_ENTER_ORIG,
        ),
        (
            "CSettingsScreen::Shutdown",
            spec.shutdown,
            shutdown_detour as *const () as usize,
            &SHUTDOWN_ORIG,
        ),
        (
            "CSettingsScreen_Model::SectionCount",
            spec.section_count,
            section_count_detour as *const () as usize,
            &SECTION_COUNT_ORIG,
        ),
        (
            "CSettingsScreen_Model::BuildCategory",
            spec.build_category,
            build_category_detour as *const () as usize,
            &BUILD_CATEGORY_ORIG,
        ),
        (
            "CSettingsScreen::ResetCategory",
            spec.reset_category,
            reset_category_detour as *const () as usize,
            &RESET_CATEGORY_ORIG,
        ),
        (
            "CSettingsScreen::ResetSelected",
            spec.reset_selected,
            reset_selected_detour as *const () as usize,
            &RESET_SELECTED_ORIG,
        ),
        (
            "CSettingsScreen::AddTab",
            spec.add_tab,
            add_tab_detour as *const () as usize,
            &ADD_TAB_ORIG,
        ),
        (
            "CSettingsScreen::PopulateTabs",
            spec.populate_tabs,
            populate_tabs_detour as *const () as usize,
            &POPULATE_TABS_ORIG,
        ),
    ];

    for (name, f, detour_fn, orig_slot) in ordered {
        // SAFETY: all 11 prologues verified above and no title thread runs yet.
        if let Err(error) = unsafe {
            larp_loader::detour(base + f.rva, f.entry, f.rip_relative, detour_fn, orig_slot)
        } {
            tracing::warn!(
                %error,
                "hook: failed installing {name} at title+{:#x}; aborting native Settings tabs",
                f.rva
            );
            return;
        }
    }

    tracing::info!(
        text_entries = text_count,
        tabs = TABS.len(),
        "hook: installed native Rockstar fwui Display/Performance/Graphics tabs (PopulateTabs=+{:#x}, AddTab=+{:#x}, BuildCategory=+{:#x}, SectionCount=+{:#x}, HashMap2=+{:#x}, ResetCategory=+{:#x}, ResetSelected=+{:#x})",
        spec.populate_tabs.rva,
        spec.add_tab.rva,
        spec.build_category.rva,
        spec.section_count.rva,
        spec.hashmap2_convert.rva,
        spec.reset_category.rva,
        spec.reset_selected.rva,
    );

    install_pause_hide_probe(base, spec.pause_menu_probe);
    install_landing_account_picker(base, spec.landing_account_picker);
}

/// Installs the fail-closed landing-screen `[Y]` `Account Picker` -> `Settings`
/// redirect after verifying all 5 GTA VI `1.0.2.1` RVAs/prologues.
fn install_landing_account_picker(base: usize, picker: LandingAccountPicker) {
    for (name, f) in [
        ("LandingAccountPicker::OnEvent", picker.account_picker_on_event),
        ("LandingAccountPicker::EventTypeTag", picker.event_type_tag),
        ("LandingAccountPicker::PayloadNonNull", picker.payload_non_null),
        ("LandingAccountPicker::PayloadTypeTag", picker.payload_type_tag),
    ] {
        if !verify_signature(base, name, f) {
            tracing::warn!("hook: aborting LandingAccountPicker -> Settings install (fail-closed)");
            return;
        }
    }
    // SAFETY: all 4 prologues verified above and no title thread runs yet.
    if let Err(error) = unsafe {
        larp_loader::detour(
            base + picker.account_picker_on_event.rva,
            picker.account_picker_on_event.entry,
            picker.account_picker_on_event.rip_relative,
            account_picker_on_event_detour as *const () as usize,
            &ACCOUNT_PICKER_ON_EVENT_ORIG,
        )
    } {
        tracing::warn!(
            %error,
            "hook: failed installing LandingAccountPicker::OnEvent at title+{:#x}",
            picker.account_picker_on_event.rva
        );
        return;
    }
    LANDING_PICKER_INSTALLED.store(true, Ordering::Release);
    tracing::info!(
        on_event = format_args!("+{:#x}", picker.account_picker_on_event.rva),
        "hook: installed LandingAccountPicker [Y] -> Settings overlay redirect"
    );
}

fn install_pause_hide_probe(base: usize, probe: PauseMenuProbe) {
    let mode = pause_hide_probe();
    let hooks: Vec<(&str, Function, usize, &AtomicUsize)> = match mode {
        PauseHideProbe::None => return,
        PauseHideProbe::Bool1
        | PauseHideProbe::Bool5
        | PauseHideProbe::Bool9
        | PauseHideProbe::Bool10 => vec![
            (
                "CPauseMenu::OnInitBools",
                probe.on_init_bools,
                pause_on_init_bools_detour as *const () as usize,
                &PAUSE_ON_INIT_BOOLS_ORIG,
            ),
            (
                "CPauseMenu::OnUpdateBools",
                probe.on_update_bools,
                pause_on_update_bools_detour as *const () as usize,
                &PAUSE_ON_UPDATE_BOOLS_ORIG,
            ),
        ],
        PauseHideProbe::Bool0 => vec![
            (
                "CPauseMenu::OnInitBools",
                probe.on_init_bools,
                pause_on_init_bools_detour as *const () as usize,
                &PAUSE_ON_INIT_BOOLS_ORIG,
            ),
            (
                "CPauseMenu::OnUpdateBools",
                probe.on_update_bools,
                pause_on_update_bools_detour as *const () as usize,
                &PAUSE_ON_UPDATE_BOOLS_ORIG,
            ),
            (
                "CPauseMenu::UpdateBool0",
                probe.update_bool0,
                pause_update_bool0_detour as *const () as usize,
                &PAUSE_UPDATE_BOOL0_ORIG,
            ),
        ],
        PauseHideProbe::CondNo => vec![(
            "StoreCondition",
            probe.store_condition,
            store_condition_detour as *const () as usize,
            &STORE_CONDITION_ORIG,
        )],
    };
    // Fail-closed: verify every selected prologue before patching any code.
    for &(name, f, _, _) in &hooks {
        if !verify_signature(base, name, f) {
            tracing::warn!("hook: aborting CPauseMenu Store-hide install (fail-closed)");
            return;
        }
    }
    for (name, f, detour_fn, orig_slot) in hooks {
        // SAFETY: selected prologues verified above and no title thread runs yet.
        if let Err(error) = unsafe {
            larp_loader::detour(base + f.rva, f.entry, f.rip_relative, detour_fn, orig_slot)
        } {
            tracing::warn!(%error, "hook: failed installing {name} at title+{:#x}", f.rva);
            return;
        }
    }
    tracing::info!(?mode, "hook: installed CPauseMenu Store-hide detours");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::mem::{offset_of, size_of};

    #[test]
    fn custom_stepper_row_offsets_match_rockstar_stepper60a0_layout() {
        assert_eq!(offset_of!(CustomStepperRow, vt0), 0x00);
        assert_eq!(offset_of!(CustomStepperRow, vt_hdr), 0x08);
        assert_eq!(offset_of!(CustomStepperRow, vt_desc), 0x10);
        assert_eq!(offset_of!(CustomStepperRow, sort_order), 0x18);
        assert_eq!(offset_of!(CustomStepperRow, title_hash), 0x1C);
        assert_eq!(offset_of!(CustomStepperRow, desc_hash), 0x20);
        assert_eq!(offset_of!(CustomStepperRow, secondary_desc_hash), 0x30);
        assert_eq!(offset_of!(CustomStepperRow, widget_template_hash), 0x34);
        assert_eq!(offset_of!(CustomStepperRow, state), 0x38);
        assert_eq!(offset_of!(CustomStepperRow, is_enabled_ui), 0x39);
        assert_eq!(offset_of!(CustomStepperRow, is_modified_ui), 0x3A);
        assert_eq!(offset_of!(CustomStepperRow, vt_ctrl), 0x60);
        assert_eq!(offset_of!(CustomStepperRow, choice_text_hash), 0x68);
        assert_eq!(offset_of!(CustomStepperRow, current_index), 0x6C);
        assert_eq!(offset_of!(CustomStepperRow, min_index), 0x70);
        assert_eq!(offset_of!(CustomStepperRow, max_index), 0x74);
        assert_eq!(offset_of!(CustomStepperRow, step_size), 0x78);
        assert!(size_of::<CustomStepperRow>() >= 0x80);
    }

    #[test]
    fn sub_vtable_dtor_offset_arithmetic_recovers_base_and_drops_box_cleanly() {
        static DUMMY_VTS: RowVtables = RowVtables {
            vt0: [0; 10],
            vt_hdr: [0; 5],
            vt_desc: [0; 9],
            vt_ctrl: [0; 2],
        };
        let spec = TABS[0].sections[0].rows[0];
        for (offset, thunk) in [
            (0x00usize, custom_row_dtor as extern "system" fn(*mut c_void, u32) -> *mut c_void),
            (0x08usize, custom_hdr_dtor as extern "system" fn(*mut c_void, u32) -> *mut c_void),
            (0x10usize, custom_desc_dtor as extern "system" fn(*mut c_void, u32) -> *mut c_void),
            (0x60usize, custom_ctrl_dtor as extern "system" fn(*mut c_void, u32) -> *mut c_void),
        ] {
            let row = build_row(spec, 999, &DUMMY_VTS);
            // `build_row` must start with `choice_text_hash == 0` so `custom_push_to_ui`'s
            // `UIProp_SetU32` always fires `0x8ADDE3CC` on initial bind.
            assert_eq!(unsafe { (*row).choice_text_hash }, 0);
            // SAFETY: sub-object at verified `offset` inside `CustomStepperRow`.
            let sub = unsafe { row.cast::<u8>().add(offset).cast::<c_void>() };
            // Non-deleting dtor (flags = 0) recovers exact base pointer without freeing.
            assert_eq!(thunk(sub, 0), row.cast::<c_void>());
            // Deleting dtor (flags = 1) recovers exact base pointer and drops the Box cleanly.
            assert_eq!(thunk(sub, 1), row.cast::<c_void>());
        }
    }

    #[test]
    fn lp_gfx_catalog_has_zero_collisions_and_matches_every_tab_section_row_and_setting() {
        let mut seen = HashSet::new();
        for &(h, cstr) in RAW_ENGLISH_TEXTS {
            assert_ne!(h, 0, "text hash must be non-zero");
            assert!(!cstr.to_bytes().is_empty(), "text string must not be empty");
            assert!(seen.insert(h), "duplicate LP_GFX hash {h:#010x}");
        }
        assert_eq!(RAW_ENGLISH_TEXTS.len(), 242);
        assert_eq!(text_table().len(), RAW_ENGLISH_TEXTS.len());

        // Verify binary search and CTextEntry vtable layout.
        let gfx = lookup_text_record(GRAPHICS_TAB_TEXT_HASH).expect("Graphics tab text");
        let mut out_buf = [0u8; 0x30];
        type GetStr = extern "system" fn(*const c_void, u8, *mut u8) -> u8;
        let entry_ptr = (&raw const gfx.entry).cast::<c_void>();
        // SAFETY: `StaticTextEntry` matches Rockstar's `CTextEntry` vtable ABI.
        unsafe {
            let vt = *entry_ptr.cast::<*const usize>();
            let get_str: GetStr = std::mem::transmute(*vt.add(1));
            assert_eq!(get_str(entry_ptr, 0, out_buf.as_mut_ptr()), 1);
            let s_ptr = out_buf.as_ptr().add(0x18).cast::<*const c_char>().read_unaligned();
            assert_eq!(CStr::from_ptr(s_ptr).to_str().unwrap(), "Graphics");
        }
        assert!(lookup_text_record(0xDEAD_BEEF).is_none());

        // Verify 3 front tabs (`Display`, `Performance`, `Graphics`) structure & lookup.
        assert_eq!(TABS.len(), 3);
        assert_eq!(TABS[0].category_hash, DISPLAY_TAB_CATEGORY_HASH);
        assert_eq!(TABS[1].category_hash, PERF_TAB_CATEGORY_HASH);
        assert_eq!(TABS[2].category_hash, GRAPHICS_TAB_CATEGORY_HASH);
        assert!(is_our_graphics_category(DISPLAY_TAB_CATEGORY_HASH));
        assert!(is_our_graphics_category(PERF_TAB_CATEGORY_HASH));
        assert!(is_our_graphics_category(GRAPHICS_TAB_CATEGORY_HASH));
        assert!(!is_our_graphics_category(0x1234_5678));

        let mut row_keys = HashSet::new();
        let mut tab_row_counts = Vec::new();
        for tab in TABS {
            assert!(lookup_text_record(tab.title_hash).is_some(), "missing tab title hash {:#010x}", tab.title_hash);
            assert!(tab_by_category(tab.category_hash).is_some());
            // Sections inside each tab must be strictly descending by `sort_order`.
            for win in tab.sections.windows(2) {
                assert!(win[0].sort_order > win[1].sort_order);
            }
            let mut count = 0usize;
            for sec in tab.sections {
                assert!(lookup_text_record(sec.title_hash).is_some(), "missing section hash {:#010x}", sec.title_hash);
                for row in sec.rows {
                    assert!(row_keys.insert(row.key), "duplicate row key {}", row.key);
                    assert!(lookup_text_record(row.title_hash).is_some(), "missing title hash for {}", row.key);
                    assert!(lookup_text_record(row.desc_hash).is_some(), "missing desc hash for {}", row.key);
                    assert!(row.choices.len() >= 2, "stepper {} must have >= 2 choices", row.key);
                    for &ch in row.choices {
                        assert!(lookup_text_record(ch).is_some(), "missing choice hash {ch:#010x} for {}", row.key);
                    }
                    if row.key == "display_mode" {
                        assert_eq!(row.choices.len(), 2);
                    } else if row.key == "perf_overlay" {
                        assert_eq!(row.choices.len(), 4);
                    } else {
                        let setting = larp_game::settings::SETTINGS
                            .iter()
                            .find(|s| s.key == row.key)
                            .unwrap_or_else(|| panic!("unknown SETTINGS key {}", row.key));
                        assert_eq!(
                            row.choices.len(),
                            setting.choices.len() + 1,
                            "choice count mismatch for {} (expected Default + {} choices)",
                            row.key,
                            setting.choices.len()
                        );
                    }
                    count += 1;
                }
            }
            tab_row_counts.push(count);
        }
        // Display = 12 (7 + 5), Performance = 8 defined (7 per GPU vendor), Graphics = 29 (8 + 11 + 10).
        assert_eq!(tab_row_counts, vec![12, 8, 29]);
        assert_eq!(row_keys.len(), 49);
    }

    #[test]
    fn ui_path_buf_deep_copy_fixes_internal_pointer_and_rejects_overflow() {
        let mut src = UiPathBuf::zeroed();
        let sample = [0x1111_2222u32, 0x3333_4444, 0x5555_6666];
        // SAFETY: inline `[0x10..]` has room for 48 u32s.
        unsafe {
            std::ptr::copy_nonoverlapping(sample.as_ptr(), src.0.as_mut_ptr().add(0x10).cast::<u32>(), sample.len());
        }
        src.fixup_header(sample.len());

        let mut dst = UiPathBuf::zeroed();
        assert!(unsafe { dst.copy_from(src.0.as_ptr().cast()) });
        // Mutate `src` to prove `dst` is completely independent of caller's stack.
        src.0.fill(0xAA);

        let ptr = dst.as_mut_cvoid().expect("valid path");
        assert_eq!(ptr, dst.0.as_mut_ptr().cast());
        assert_eq!(dst.count(), 3);
        let stored_ptr = unsafe { dst.0.as_ptr().cast::<usize>().read() };
        let expected_inline = unsafe { dst.0.as_ptr().add(0x10) as usize };
        assert_eq!(stored_ptr, expected_inline);
        let stored_len = unsafe { dst.0.as_ptr().add(0x08).cast::<usize>().read() };
        assert_eq!(stored_len, 3);
        let copied: [u32; 3] = unsafe { dst.0.as_ptr().add(0x10).cast::<[u32; 3]>().read_unaligned() };
        assert_eq!(copied, sample);

        // Overflow count (>= 48) must be rejected cleanly.
        let mut bad = UiPathBuf::zeroed();
        unsafe { bad.0.as_mut_ptr().add(0xD0).cast::<i32>().write(48) };
        assert!(!unsafe { dst.copy_from(bad.0.as_ptr().cast()) });
        assert!(bad.as_mut_cvoid().is_none());
    }

    #[test]
    fn custom_stepper_on_change_ignores_unrelated_member_and_clamps_gracefully() {
        static DUMMY_VTS: RowVtables = RowVtables {
            vt0: [0; 10],
            vt_hdr: [0; 5],
            vt_desc: [0; 9],
            vt_ctrl: [0; 2],
        };
        let row = build_row(TABS[0].sections[0].rows[0], 1000, &DUMMY_VTS);
        // SAFETY: `ctrl` sits at verified offset +0x60 inside `CustomStepperRow`.
        let ctrl = unsafe { row.cast::<u8>().add(0x60).cast::<c_void>() };
        let cur_prop = PROP_CURRENT_INDEX;
        // Null pointers and unrelated property hashes must be clean no-ops.
        custom_stepper_on_change(std::ptr::null_mut(), &raw const cur_prop, 0, std::ptr::null_mut());
        custom_stepper_on_change(ctrl, std::ptr::null(), 0, std::ptr::null_mut());
        let other_prop = 0x1234_5678u32;
        custom_stepper_on_change(ctrl, &raw const other_prop, 0, std::ptr::null_mut());
        // Clean up row via deleting dtor (never leaks).
        assert_eq!(custom_row_dtor(row.cast(), 1), row.cast());
    }

    #[test]
    fn raw_section_layout_matches_rockstar_0x20_stride() {
        assert_eq!(size_of::<RawSection>(), 0x20);
        assert_eq!(offset_of!(RawSection, cap), 0x00);
        assert_eq!(offset_of!(RawSection, len), 0x04);
        assert_eq!(offset_of!(RawSection, rows), 0x08);
        assert_eq!(offset_of!(RawSection, title_hash), 0x10);
        assert_eq!(offset_of!(RawSection, sort_order), 0x14);
        assert_eq!(offset_of!(RawSection, visible), 0x18);
    }

    #[test]
    fn find_visible_row_by_index_matches_rockstar_section_walk_boundaries() {
        static DUMMY_VTS: RowVtables = RowVtables {
            vt0: [0; 10],
            vt_hdr: [0; 5],
            vt_desc: [0; 9],
            vt_ctrl: [0; 2],
        };
        let r0 = build_row(TABS[0].sections[0].rows[0], 1000, &DUMMY_VTS);
        let r_hidden = build_row(TABS[0].sections[0].rows[1], 999, &DUMMY_VTS);
        let r1 = build_row(TABS[0].sections[0].rows[2], 998, &DUMMY_VTS);
        let r_skip_sec = build_row(TABS[1].sections[0].rows[0], 1000, &DUMMY_VTS);
        let r2 = build_row(TABS[2].sections[0].rows[0], 1000, &DUMMY_VTS);
        // Mark `r_hidden` as state == 2 (hidden) so it must be skipped.
        unsafe { (*r_hidden).state = 2 };

        let mut sec0_rows = [r0.cast(), r_hidden.cast(), std::ptr::null_mut(), r1.cast()];
        let mut sec1_rows = [r_skip_sec.cast()];
        let mut sec2_rows = [r2.cast()];
        let sections = [
            RawSection {
                cap: 4,
                len: 4,
                rows: sec0_rows.as_mut_ptr(),
                title_hash: SEC_DISPLAY,
                sort_order: 300,
                visible: 1,
                _pad: [0; 7],
            },
            RawSection {
                cap: 1,
                len: 1,
                rows: sec1_rows.as_mut_ptr(),
                title_hash: SEC_PERF,
                sort_order: 200,
                visible: 0, // hidden section must be skipped entirely
                _pad: [0; 7],
            },
            RawSection {
                cap: 1,
                len: 1,
                rows: sec2_rows.as_mut_ptr(),
                title_hash: SEC_QUALITY,
                sort_order: 100,
                visible: 1,
                _pad: [0; 7],
            },
        ];

        unsafe {
            assert_eq!(find_visible_row_by_index(std::ptr::null(), 3, 0), None);
            assert_eq!(find_visible_row_by_index(sections.as_ptr(), 3, -1), None);
            assert_eq!(find_visible_row_by_index(sections.as_ptr(), 3, 0), Some(r0.cast()));
            assert_eq!(find_visible_row_by_index(sections.as_ptr(), 3, 1), Some(r1.cast()));
            assert_eq!(find_visible_row_by_index(sections.as_ptr(), 3, 2), Some(r2.cast()));
            assert_eq!(find_visible_row_by_index(sections.as_ptr(), 3, 3), None);
            assert!(is_our_custom_row(r0.cast(), &raw const DUMMY_VTS.vt0));
            assert!(!is_our_custom_row(std::ptr::null_mut(), &raw const DUMMY_VTS.vt0));
        }

        for r in [r0, r_hidden, r1, r_skip_sec, r2] {
            assert_eq!(custom_row_dtor(r.cast(), 1), r.cast());
        }
    }

    #[test]
    fn apply_live_to_row_syncs_reset_and_env_locked_fields_cleanly() {
        static DUMMY_VTS: RowVtables = RowVtables {
            vt0: [0; 10],
            vt_hdr: [0; 5],
            vt_desc: [0; 9],
            vt_ctrl: [0; 2],
        };
        let row_ptr = build_row(TABS[1].sections[0].rows[0], 1000, &DUMMY_VTS);
        let row = unsafe { &mut *row_ptr };
        // Simulate modified row (e.g. Upscaler = FSR, index 3).
        apply_live_to_row(
            row,
            larp_hle::settings::NativeAaaOptionState {
                index: 3,
                count: row.choices.len(),
                locked: false,
                modified: true,
            },
        );
        assert_eq!(row.current_index, 3);
        assert_eq!(row.choice_text_hash, row.choices[3]);
        assert_eq!(row.is_modified_ui, 1);
        assert_eq!(row.is_enabled_ui, 1);
        assert_eq!(row.state, 0);

        // Simulate reset back to Default (index 0).
        apply_live_to_row(
            row,
            larp_hle::settings::NativeAaaOptionState {
                index: 0,
                count: row.choices.len(),
                locked: false,
                modified: false,
            },
        );
        assert_eq!(row.current_index, 0);
        assert_eq!(row.choice_text_hash, row.choices[0]);
        assert_eq!(row.is_modified_ui, 0);
        assert_eq!(row.is_enabled_ui, 1);
        assert_eq!(row.state, 0);

        // Simulate env-locked option (must remain locked and modified at its env index).
        apply_live_to_row(
            row,
            larp_hle::settings::NativeAaaOptionState {
                index: 2,
                count: row.choices.len(),
                locked: true,
                modified: true,
            },
        );
        assert_eq!(row.current_index, 2);
        assert_eq!(row.choice_text_hash, row.choices[2]);
        assert_eq!(row.is_modified_ui, 1);
        assert_eq!(row.is_enabled_ui, 0);
        assert_eq!(row.state, 1);

        assert_eq!(custom_row_dtor(row_ptr.cast(), 1), row_ptr.cast());
    }

    extern "system" fn mock_fwui_read_coerce(
        dst_buf: *mut c_void,
        dst_size: usize,
        dst_type: u8,
        dst_meta: *const FwuiTypeMeta,
        src_buf: *const c_void,
        src_size: usize,
        src_type: u8,
        src_meta: *const FwuiTypeMeta,
    ) -> u32 {
        if dst_buf.is_null()
            || src_buf.is_null()
            || dst_meta.is_null()
            || src_meta.is_null()
            || dst_size < 4
            || src_size < 4
            || dst_type != 0x0B
            || src_type != 0x0B
        {
            return 0;
        }
        // SAFETY: test-owned 4-byte buffers.
        unsafe {
            let val = src_buf.cast::<u32>().read_unaligned();
            dst_buf.cast::<u32>().write_unaligned(val);
        }
        1
    }

    #[test]
    fn hashmap2_passthrough_forwards_only_lp_gfx_hashes_and_skips_rockstar_language() {
        assert_eq!(size_of::<FwuiTypeMeta>(), 8);
        assert_eq!(offset_of!(FwuiTypeMeta, sub), 0);
        assert_eq!(offset_of!(FwuiTypeMeta, flags), 4);
        assert_eq!(offset_of!(FwuiTypeMeta, extra), 5);

        let meta_in = META_ATHASHSTRING_9_1;
        let meta_out = META_ATHASHSTRING_9_1;

        // 1. Known `LP_GFX_*` hash (`VAL_HIGH`) passes through unchanged!
        let mut in_hash: u32 = VAL_HIGH;
        let mut out_hash: u32 = 0;
        let rc = unsafe {
            try_hashmap2_passthrough(
                mock_fwui_read_coerce,
                (&raw mut out_hash).cast(),
                4,
                0x0B,
                &raw const meta_out,
                (&raw const in_hash).cast(),
                4,
                0x0B,
                &raw const meta_in,
            )
        };
        assert_eq!(rc, Some(1));
        assert_eq!(out_hash, VAL_HIGH);

        // 2. Rockstar's `Language` row (`0x08659ED8`) must NOT be intercepted (`None` -> `orig`).
        in_hash = 0x0865_9ED8;
        out_hash = 0xDEAD_BEEF;
        let rc_lang = unsafe {
            try_hashmap2_passthrough(
                mock_fwui_read_coerce,
                (&raw mut out_hash).cast(),
                4,
                0x0B,
                &raw const meta_out,
                (&raw const in_hash).cast(),
                4,
                0x0B,
                &raw const meta_in,
            )
        };
        assert_eq!(rc_lang, None);
        assert_eq!(out_hash, 0xDEAD_BEEF);

        // 3. Zero hash, non-0x0B type, and null pointers must all fall through (`None`).
        in_hash = 0;
        assert_eq!(
            unsafe {
                try_hashmap2_passthrough(
                    mock_fwui_read_coerce,
                    (&raw mut out_hash).cast(),
                    4,
                    0x0B,
                    &raw const meta_out,
                    (&raw const in_hash).cast(),
                    4,
                    0x0B,
                    &raw const meta_in,
                )
            },
            None
        );
        in_hash = VAL_HIGH;
        assert_eq!(
            unsafe {
                try_hashmap2_passthrough(
                    mock_fwui_read_coerce,
                    (&raw mut out_hash).cast(),
                    4,
                    0x0B,
                    &raw const meta_out,
                    (&raw const in_hash).cast(),
                    4,
                    0x04,
                    &raw const meta_in,
                )
            },
            None
        );
        assert_eq!(
            unsafe {
                try_hashmap2_passthrough(
                    mock_fwui_read_coerce,
                    std::ptr::null_mut(),
                    4,
                    0x0B,
                    &raw const meta_out,
                    (&raw const in_hash).cast(),
                    4,
                    0x0B,
                    &raw const meta_in,
                )
            },
            None
        );
    }

    #[test]
    fn pause_hide_probe_env_parser_defaults_bool5_with_explicit_opt_out() {
        assert_eq!(parse_pause_hide_probe(None), PauseHideProbe::Bool5);
        assert_eq!(parse_pause_hide_probe(Some("")), PauseHideProbe::Bool5);
        assert_eq!(parse_pause_hide_probe(Some("none")), PauseHideProbe::None);
        assert_eq!(parse_pause_hide_probe(Some("0")), PauseHideProbe::None);
        assert_eq!(parse_pause_hide_probe(Some("off")), PauseHideProbe::None);
        assert_eq!(parse_pause_hide_probe(Some("false")), PauseHideProbe::None);
        assert_eq!(parse_pause_hide_probe(Some("bool0")), PauseHideProbe::Bool0);
        assert_eq!(parse_pause_hide_probe(Some("BOOL1")), PauseHideProbe::Bool1);
        assert_eq!(parse_pause_hide_probe(Some(" bool5 ")), PauseHideProbe::Bool5);
        assert_eq!(parse_pause_hide_probe(Some("bool9")), PauseHideProbe::Bool9);
        assert_eq!(parse_pause_hide_probe(Some("bool10")), PauseHideProbe::Bool10);
        assert_eq!(parse_pause_hide_probe(Some("cond_no")), PauseHideProbe::CondNo);

        let g = larp_game::hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.settings_graphics_tab)
            .expect("1.0.2.1 spec");
        assert_eq!(probe_setter_rva(PauseHideProbe::None, g.pause_menu_probe), None);
        assert_eq!(probe_setter_rva(PauseHideProbe::CondNo, g.pause_menu_probe), None);
        assert_eq!(probe_setter_rva(PauseHideProbe::Bool0, g.pause_menu_probe), Some(0x23A_D230));
        assert_eq!(probe_setter_rva(PauseHideProbe::Bool1, g.pause_menu_probe), Some(0x23A_D2D0));
        assert_eq!(probe_setter_rva(PauseHideProbe::Bool5, g.pause_menu_probe), Some(0x23A_D310));
        assert_eq!(probe_setter_rva(PauseHideProbe::Bool9, g.pause_menu_probe), Some(0x23A_D350));
        assert_eq!(probe_setter_rva(PauseHideProbe::Bool10, g.pause_menu_probe), Some(0x23A_D360));
    }

    #[test]
    fn landing_text_remap_and_settings_fallback_are_exact() {
        assert_eq!(joaat_lower("landing_settings"), SETTINGS_TEXT_HASH);
        assert_eq!(SETTINGS_TEXT_HASH, 0xFBA3_FBFE);
        assert_eq!(joaat_lower("settings_menu"), 0x7241_7E17);
        assert_eq!(joaat_lower("settings_main"), 0x9AFD_2B97);
        assert_eq!(LANDING_ACCOUNT_PICKER_TEXT_HASH, 0x52F6_0F96);

        assert_eq!(remap_text_hash(0x52F6_0F96, true), 0xFBA3_FBFE);
        assert_eq!(remap_text_hash(0x52F6_0F96, false), 0x52F6_0F96);
        assert_eq!(remap_text_hash(0x1234_5678, true), 0x1234_5678);

        let rec = lookup_text_record(SETTINGS_TEXT_HASH).expect("Settings fallback entry");
        let text = unsafe { CStr::from_ptr(rec.entry.text) }.to_str().unwrap();
        assert_eq!(text, "Settings");
    }

    #[test]
    fn all_restart_required_native_descriptions_match_settings_when_classification() {
        let expected_restart: HashSet<&str> = [
            "resolution",
            "sync_interval",
            "hdr",
            "hdr_peak_nits",
            "upscaler",
            "upscaler_mode",
            "ray_reconstruction",
            "frame_generator",
            "global_illumination_quality",
            "reflection_quality",
            "mirror_quality",
            "directional_shadow_quality",
            "local_shadow_quality",
            "shadow_soft_shadows",
            "rt_directional_shadows",
            "rt_local_shadows",
            "rt_dynamic_shadows",
            "bvh_quality",
            "volumetrics_lighting_quality",
            "subsurface_scatter_quality",
            "motion_blur",
        ]
        .into_iter()
        .collect();

        let mut seen_restart = HashSet::new();
        for tab in TABS {
            for sec in tab.sections {
                for row in sec.rows {
                    let rec = lookup_text_record(row.desc_hash).expect("desc exists");
                    let desc = unsafe { CStr::from_ptr(rec.entry.text) }.to_str().unwrap();
                    let is_restart_row = if matches!(row.key, "display_mode" | "perf_overlay") {
                        false
                    } else {
                        let s = larp_game::settings::SETTINGS
                            .iter()
                            .find(|s| s.key == row.key)
                            .expect("setting exists");
                        !matches!(s.when, larp_game::settings::When::Now)
                    };
                    if is_restart_row {
                        seen_restart.insert(row.key);
                        assert!(
                            desc.ends_with("(Restart required)"),
                            "{} must end with '(Restart required)': {desc}",
                            row.key
                        );
                        assert!(
                            !desc.contains("Applies immediately"),
                            "{} must not claim 'Applies immediately': {desc}",
                            row.key
                        );
                    } else {
                        assert!(
                            !desc.contains("Restart required"),
                            "live row {} must not say 'Restart required': {desc}",
                            row.key
                        );
                    }
                }
            }
        }
        assert_eq!(seen_restart, expected_restart);

        let fg_tech = unsafe {
            CStr::from_ptr(
                lookup_text_record(joaat_lower("LP_GFX_DESC_FRAME_GENERATOR"))
                    .unwrap()
                    .entry
                    .text,
            )
        }
        .to_str()
        .unwrap();
        assert!(fg_tech.contains("FSR, DLSS, MVFG, or Ditto"), "{fg_tech}");
        assert!(fg_tech.ends_with("(Restart required)"), "{fg_tech}");

        let fg_mult = unsafe {
            CStr::from_ptr(
                lookup_text_record(joaat_lower("LP_GFX_DESC_FRAME_GENERATION"))
                    .unwrap()
                    .entry
                    .text,
            )
        }
        .to_str()
        .unwrap();
        assert!(fg_mult.contains("3x-6x"), "{fg_mult}");
        assert!(fg_mult.contains("MVFG"), "{fg_mult}");
    }

    #[test]
    fn landing_account_picker_rtti_extract_and_hook_prologues_are_valid() {
        let g = larp_game::hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.settings_graphics_tab)
            .expect("1.0.2.1 spec");
        let lp = g.landing_account_picker;
        assert_eq!(lp.account_picker_on_event.rva, 0x027E_D5F0);
        assert_eq!(
            lp.account_picker_on_event.entry,
            &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x70, 0x48, 0x8D, 0x5C, 0x24, 0x30]
        );
        assert_eq!(lp.launch_uiapp_by_hash.rva, 0x01DB_5050);
        assert_eq!(
            lp.launch_uiapp_by_hash.entry,
            &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x48]
        );
        assert_eq!(lp.event_type_tag.rva, 0x0239_0CA0);
        assert_eq!(lp.payload_non_null.rva, 0x0029_9090);
        assert_eq!(lp.payload_type_tag.rva, 0x0237_A0B0);

        const EV_TAG: u32 = 0xFF69_90D1;
        const PL_TAG: u32 = 0x1122_3344;

        extern "system" fn write_ev_tag(out: *mut u32) {
            unsafe { *out = EV_TAG };
        }
        extern "system" fn write_pl_tag(out: *mut u32) {
            unsafe { *out = PL_TAG };
        }
        extern "system" fn check_non_null(p: *const c_void) -> u8 {
            u8::from(!p.is_null())
        }
        extern "system" fn mock_ev_is_type(_this: *mut c_void, tag: *const u32) -> u8 {
            u8::from(unsafe { *tag } == EV_TAG)
        }
        extern "system" fn mock_pl_is_type(_this: *mut c_void, tag: *const u32) -> u8 {
            u8::from(unsafe { *tag } == PL_TAG)
        }
        extern "system" fn mock_is_type_false(_this: *mut c_void, _tag: *const u32) -> u8 {
            0
        }

        #[repr(C)]
        struct FakePayload {
            vt: *const usize,
            action_hash: u32,
        }
        #[repr(C)]
        struct FakeEvent {
            vt: *const usize,
            _pad: [usize; 2],
            payload: *mut c_void,
        }

        let ev_vt_ok: [usize; 1] = [mock_ev_is_type as *const () as usize];
        let ev_vt_no: [usize; 1] = [mock_is_type_false as *const () as usize];
        let pl_vt_ok: [usize; 1] = [mock_pl_is_type as *const () as usize];
        let pl_vt_no: [usize; 1] = [mock_is_type_false as *const () as usize];

        let mut payload = FakePayload {
            vt: pl_vt_ok.as_ptr(),
            action_hash: lp.action_hash,
        };
        let mut event = FakeEvent {
            vt: ev_vt_ok.as_ptr(),
            _pad: [0; 2],
            payload: (&raw mut payload).cast(),
        };

        // Valid 2-step RTTI event extracts exact action hash (`0x069B_5B5B`).
        assert_eq!(
            unsafe {
                extract_landing_action_hash(
                    (&raw mut event).cast(),
                    write_ev_tag,
                    check_non_null,
                    write_pl_tag,
                    lp.event_payload_at,
                    lp.payload_action_at,
                )
            },
            Some(0x069B_5B5B)
        );

        // Unrelated action (e.g. `[X]` Narration) extracts cleanly without matching `[Y]`.
        unsafe { (*event.payload.cast::<FakePayload>()).action_hash = 0x4B5E_6BCA };
        assert_eq!(
            unsafe {
                extract_landing_action_hash(
                    (&raw mut event).cast(),
                    write_ev_tag,
                    check_non_null,
                    write_pl_tag,
                    lp.event_payload_at,
                    lp.payload_action_at,
                )
            },
            Some(0x4B5E_6BCA)
        );

        // Failed step-2 RTTI returns None.
        unsafe { (*event.payload.cast::<FakePayload>()).vt = pl_vt_no.as_ptr() };
        assert_eq!(
            unsafe {
                extract_landing_action_hash(
                    (&raw mut event).cast(),
                    write_ev_tag,
                    check_non_null,
                    write_pl_tag,
                    lp.event_payload_at,
                    lp.payload_action_at,
                )
            },
            None
        );

        // Null payload returns None.
        event.payload = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                extract_landing_action_hash(
                    (&raw mut event).cast(),
                    write_ev_tag,
                    check_non_null,
                    write_pl_tag,
                    lp.event_payload_at,
                    lp.payload_action_at,
                )
            },
            None
        );

        // Failed step-1 RTTI and null event return None.
        event.vt = ev_vt_no.as_ptr();
        assert_eq!(
            unsafe {
                extract_landing_action_hash(
                    (&raw mut event).cast(),
                    write_ev_tag,
                    check_non_null,
                    write_pl_tag,
                    lp.event_payload_at,
                    lp.payload_action_at,
                )
            },
            None
        );
        assert_eq!(
            unsafe {
                extract_landing_action_hash(
                    std::ptr::null_mut(),
                    write_ev_tag,
                    check_non_null,
                    write_pl_tag,
                    lp.event_payload_at,
                    lp.payload_action_at,
                )
            },
            None
        );
    }

    #[test]
    fn turning_frame_generation_off_syncs_unlocked_antilag2_off() {
        let state = |index, locked| larp_hle::settings::NativeAaaOptionState {
            index,
            count: 3,
            locked,
            modified: index != 0,
        };
        // Turning frame_generation to Off (1) or Default (0) disables unlocked antilag2 = On (2).
        assert!(should_sync_antilag2_off("frame_generation", 1, state(2, false)));
        assert!(should_sync_antilag2_off("frame_generation", 0, state(2, false)));
        // Env-locked antilag2 is respected and never overwritten.
        assert!(!should_sync_antilag2_off("frame_generation", 1, state(2, true)));
        // Already Default (0) or Off (1) needs no change.
        assert!(!should_sync_antilag2_off("frame_generation", 1, state(0, false)));
        assert!(!should_sync_antilag2_off("frame_generation", 1, state(1, false)));
        // Enabling FG (2x..6x) or editing unrelated keys never touches antilag2.
        assert!(!should_sync_antilag2_off("frame_generation", 2, state(2, false)));
        assert!(!should_sync_antilag2_off("frame_generation", 3, state(2, false)));
        assert!(!should_sync_antilag2_off("antilag2", 1, state(2, false)));
        assert!(!should_sync_antilag2_off("upscaler", 1, state(2, false)));
    }
}
