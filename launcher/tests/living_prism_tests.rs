//! Exhaustive unit, integration, regression, and live-hardware tests for LivingPrism v2.4.0.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use living_prism::amdnr::{AmdnrMode, AmdnrStatus, apply_amdnr_mode, inspect_amdnr};
use living_prism::bundle::{
    BUNDLE_MAGIC, BUNDLE_MANIFEST_FILE, BUNDLE_STAMP_FILE, BUNDLE_TRAILER_LEN, ExtractReport,
    append_bundle_to_stub, ensure_bundle_extracted, ensure_first_run_settings,
    inspect_embedded_bundle, sha256, sha256_hex,
};
use living_prism::cache_prune::{
    ShaderCacheCap, format_gb_short, inspect_shader_cache, is_allowed_cache_root_subdir,
    is_prunable_cache_file, prune_shader_cache_if_needed, prune_shader_cache_to_bytes,
};
use living_prism::config::{
    AddonState, ConfigError, MANIFEST_RESTORED, PS1_BLOCK_END, PS1_BLOCK_START,
    PS1_MIGRATION_STAMP_V100, PS1_MIGRATION_STAMP_V102, WorkspaceMode, WorkspacePaths, backfill_missing_sync_interval,
    count_cached_warm_pipelines, cycle_arabic_vice_font, inspect_addons, inspect_arabic_pack,
    inspect_engine_tweaks, inspect_health, inspect_health_with_hardware,
    is_valid_upscaler_sharpening, list_backups,
    migrate_legacy_managed_settings, normalize_prewarm_mode, parse_play_log_text, patch_ini_text,
    patch_user_ps1, read_config_text_or_empty_if_missing, read_game_dir, read_ini_value,
    read_ps1_env_value, rollback_latest, sanitize_upscaler_sharpening, set_prewarm_mode,
    set_shader_cache_cap, sync_arabic_vice_subtitles, toggle_arabic_vice,
    toggle_custom_loading_screen, toggle_living_vice, validate_game_dir, write_game_dir,
};
use living_prism::diagnostics::{
    MutexAcquireOutcome, NamedMutexGuard, TdrProtectionState, TdrStatus,
    build_tdr_powershell_command, is_engine_exe_name, parse_tdr_reg_value, probe_tdr_status,
    resolve_system_powershell_exe,
};
use living_prism::graphics::{
    AnisotropyChoice, FrameGenChoice, FrameRateChoice, GraphicsSettingId, GraphicsSettings,
    LowLatencyChoice, QualityTier, RayReconChoice, ResolutionChoice, TextureQuality,
    UpscalerChoice, UpscalerQuality, WindowMode, apply_graphics_settings,
};
use living_prism::hardware::{
    COMMIT_PREFLIGHT_BASE_GIB, CpuInfo, DiskInfo, DisplayInfo, GpuArch, GpuInfo, GpuVendor,
    SystemSpecs, VENDOR_AMD, VENDOR_INTEL, VENDOR_NVIDIA, classify_gpu, detect_memory_commit_info,
    detect_system_specs, evaluate_memory_commit, evaluate_pagefile_preflight,
    recommended_commit_limit_mb,
};
use living_prism::nvidia_dxcache::{
    DXCACHE_OLD_RETENTION_SECS, DXCACHE_THRESHOLD_16G_BYTES, DXCACHE_THRESHOLD_32G_BYTES,
    DXCACHE_THRESHOLD_OVER_32G_BYTES, dxcache_threshold_bytes, dxcache_threshold_gb,
    inspect_nvidia_dxcache_with_threshold_in, is_engine_dxcache_file,
    is_engine_dxcache_rotated_file, maintain_nvidia_dxcache_with_threshold_in,
};
use living_prism::recommender::{
    ConsoleProfile, Preset, apply_recommendation, guard_frame_rate_for_fg, recommend,
    snap_supported_resolution,
};
use living_prism::runner::{
    CREATE_NO_WINDOW, LaunchContext, LaunchOptions, NVIDIA_HEAP_DECLINED_MARKER,
    NVIDIA_RECOMMENDED_SHADER_HEAP_MB, NvidiaHeapPrelaunchAction, Ps1EnvOp,
    apply_nvidia_shader_heap_2048, build_direct_larp_launch_plan,
    build_direct_larp_launch_plan_with_context, build_direct_larp_launch_plan_with_lang,
    build_nvidia_profile_install_args, clear_nvidia_heap_prompt_declined,
    decide_nvidia_heap_prelaunch, finalize_game_logs, format_nvidia_profile_install_params,
    is_nvidia_heap_prompt_declined, mark_nvidia_heap_prompt_declined,
    nvidia_resident_cap_fallback_mb, parse_nvidia_shader_heap_mb, parse_options_ini,
    parse_user_ps1_larp_env, parse_user_ps1_larp_ops, probe_nvidia_shader_heap_mb,
    should_inject_nvidia_resident_cap,
};
use living_prism::runtime_dl::{
    AGILITY_SDK_URL, AGILITY_SDK_ZIP_ENTRY, DLSS_RUNTIME_FILES, FSR_RUNTIME_FILES,
    XESS_RUNTIME_FILES, XESS_SDK_DLL_SHA256S, XESS_SDK_VERSION, XESS_SDK_ZIP_SHA256,
    XESS_SDK_ZIP_URL, crc32, download_missing_official_runtimes, extract_github_html_url,
    extract_zip_entry, for_each_zip_entry, import_amdnr_from_folder, inflate_raw,
    install_agility_sdk_from_zip_bytes, install_xess_sdk_from_zip_bytes,
    install_xess_sdk_from_zip_bytes_verified, parse_https_url, validate_pe_dll_bytes,
    validate_pe64_dll_bytes, validate_zip_entry_path,
};
use living_prism::saves::{
    MAX_UNLOCKED_SAVE_BACKUPS, RollingBackupOutcome, SAVE_BACKUP_HASH_FILE, SAVE_BACKUP_LOCK_FILE,
    SAVE_CONTAINER_GUID, SAVE_PROFILE_DIR, SAVE_TITLE_ID, SaveBackupReason,
    compute_save_tree_hash, create_rolling_save_backup, dir_has_any_entries,
    discover_external_saves_with_roots, format_bytes_short, format_mtime_short, import_saves_from,
    inspect_saves_dir, inspect_workspace_saves, is_version_slot_name, list_save_backups,
    resolve_saves_dir, restore_save_backup, toggle_save_backup_lock, workspace_saves_dir,
};
use living_prism::ui::{
    ActiveTab, GFX_MAX_SCROLL, Lang, UiState, clamp_gfx_scroll, classify_nchittest,
    compact_cpu_name, ease_out_cubic, preset_factual_summary, render_snapshot_png_tab,
    title_case_mode,
};
use living_prism::uninstall::{
    IO_REPARSE_TAG_APPEXECLINK, IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_DEDUP,
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_PROJFS, IO_REPARSE_TAG_SYMLINK, UninstallPlan,
    build_uninstall_plan, execute_uninstall_plan, is_cloud_files_reparse_tag,
    is_link_reparse_point, is_path_equal_or_child_ci, is_reparse_point, is_unsafe_link_reparse_tag,
    normalize_for_reparse_query, query_reparse_tag,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

/// Portable scoped sandbox folder (`LIVINGPRISM_TEST_DIR` override or `std::env::temp_dir()`).
struct TestSandbox {
    path: PathBuf,
}

impl TestSandbox {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::var_os("LIVINGPRISM_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("livingprism_ut"));
        let path = base.join(format!("{name}_{}_{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test sandbox");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        self.write_bytes(rel, content.as_bytes())
    }

    fn write_bytes(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let full = self.path.join(rel);
        if let Some(p) = full.parent() {
            fs::create_dir_all(p).expect("create sandbox parent");
        }
        fs::write(&full, bytes).expect("write sandbox fixture");
        full
    }
}

impl Drop for TestSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct MockRig<'a> {
    vendor_id: u32,
    device_id: u32,
    gpu_name: &'a str,
    vram_mb: u64,
    ram_total_mb: u64,
    hz: u32,
    free_disk_mb: u64,
    is_x3d: bool,
}

fn mock_specs(r: MockRig<'_>) -> SystemSpecs {
    let (vendor, arch) = classify_gpu(r.vendor_id, r.device_id, r.gpu_name);
    SystemSpecs {
        gpu: GpuInfo {
            name: r.gpu_name.to_string(),
            vendor_id: r.vendor_id,
            device_id: r.device_id,
            vendor,
            arch,
            vram_mb: r.vram_mb,
            shared_mb: r.ram_total_mb / 2,
            driver_version: "32.0.12033.1030".to_string(),
        },
        cpu: CpuInfo {
            brand: if r.is_x3d {
                "AMD Ryzen 7 9800X3D 8-Core Processor".to_string()
            } else {
                "AMD Ryzen 7 7700X 8-Core Processor".to_string()
            },
            logical_cores: 16,
            is_x3d: r.is_x3d,
        },
        ram_total_mb: r.ram_total_mb,
        display: DisplayInfo {
            width: 1920,
            height: 1080,
            refresh_hz: r.hz,
        },
        disk: DiskInfo {
            free_mb: r.free_disk_mb,
            total_mb: 1_000_000,
            low_space_warning: r.free_disk_mb < 10 * 1024,
        },
    }
}

fn amdnr_full_status() -> AmdnrStatus {
    AmdnrStatus {
        has_d3d12_proxy: true,
        has_optiscaler_ini: true,
        has_fsr_rr: true,
        has_mochi_nr: true,
        has_mochi_dll_only: false,
        has_dani_rr: true,
        has_dani_partial: false,
        dxgi_spoofing_safe: true,
        current_mode: AmdnrMode::StandardFsrMochi,
    }
}

fn amdnr_absent_status() -> AmdnrStatus {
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

fn find_ini<'a>(entries: &'a [(String, String, String)], sec: &str, key: &str) -> Option<&'a str> {
    entries
        .iter()
        .rev()
        .find(|(s, k, _)| s.eq_ignore_ascii_case(sec) && k.eq_ignore_ascii_case(key))
        .map(|(_, _, v)| v.as_str())
}

fn find_ps1<'a>(vars: &'a [(String, String)], key: &str) -> Option<&'a str> {
    vars.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

// ============================================================================
// 1. GPU Classification across all 14+ AMD / NVIDIA / Intel families
// ============================================================================

#[test]
fn gpu_classification_covers_all_major_families() {
    let cases = [
        // AMD
        (VENDOR_AMD, 0x7550, "AMD Radeon RX 9070 XT", GpuVendor::Amd, GpuArch::Rdna4, true),
        (VENDOR_AMD, 0x7590, "AMD Radeon RX 9060 XT", GpuVendor::Amd, GpuArch::Rdna4, true),
        (VENDOR_AMD, 0x150E, "AMD Radeon(TM) 890M Graphics", GpuVendor::Amd, GpuArch::Rdna35, true),
        (VENDOR_AMD, 0x1586, "AMD Radeon 8060S Graphics", GpuVendor::Amd, GpuArch::Rdna35, true),
        (VENDOR_AMD, 0x744C, "AMD Radeon RX 7900 XTX", GpuVendor::Amd, GpuArch::Rdna3, true),
        (VENDOR_AMD, 0x747E, "AMD Radeon RX 7800 XT", GpuVendor::Amd, GpuArch::Rdna3, true),
        (VENDOR_AMD, 0x73BF, "AMD Radeon RX 6800 XT", GpuVendor::Amd, GpuArch::Rdna2, true),
        (VENDOR_AMD, 0x73DF, "AMD Radeon RX 6700 XT", GpuVendor::Amd, GpuArch::Rdna2, true),
        (VENDOR_AMD, 0x731F, "AMD Radeon RX 5700 XT", GpuVendor::Amd, GpuArch::Rdna1Unsupported, false),
        (VENDOR_AMD, 0x67DF, "Radeon RX 580 Series", GpuVendor::Amd, GpuArch::AmdLegacyUnsupported, false),
        // NVIDIA
        (VENDOR_NVIDIA, 0x2B85, "NVIDIA GeForce RTX 5090", GpuVendor::Nvidia, GpuArch::Blackwell, true),
        (VENDOR_NVIDIA, 0x2C05, "NVIDIA GeForce RTX 5070 Ti", GpuVendor::Nvidia, GpuArch::Blackwell, true),
        (VENDOR_NVIDIA, 0x2782, "NVIDIA GeForce RTX 4070 Ti", GpuVendor::Nvidia, GpuArch::Ada, true),
        (VENDOR_NVIDIA, 0x2206, "NVIDIA GeForce RTX 3080", GpuVendor::Nvidia, GpuArch::Ampere, true),
        (VENDOR_NVIDIA, 0x1E07, "NVIDIA GeForce RTX 2080 Ti", GpuVendor::Nvidia, GpuArch::Turing, true),
        (VENDOR_NVIDIA, 0x21C4, "NVIDIA GeForce GTX 1660 SUPER", GpuVendor::Nvidia, GpuArch::NvidiaOlderUnsupported, false),
        (VENDOR_NVIDIA, 0x1B06, "NVIDIA GeForce GTX 1080 Ti", GpuVendor::Nvidia, GpuArch::NvidiaOlderUnsupported, false),
        // Intel
        (VENDOR_INTEL, 0xE20B, "Intel(R) Arc(TM) B580 Graphics", GpuVendor::Intel, GpuArch::ArcBattlemage, true),
        (VENDOR_INTEL, 0x56A0, "Intel(R) Arc(TM) A770 Graphics", GpuVendor::Intel, GpuArch::ArcAlchemist, true),
        (VENDOR_INTEL, 0x56A1, "Intel(R) Arc(TM) A750 Graphics", GpuVendor::Intel, GpuArch::ArcAlchemist, true),
        (VENDOR_INTEL, 0x4680, "Intel(R) UHD Graphics 770", GpuVendor::Intel, GpuArch::IntelIntegratedUnsupported, false),
    ];

    for (vid, did, name, exp_v, exp_a, exp_sup) in cases {
        let (v, a) = classify_gpu(vid, did, name);
        assert_eq!(v, exp_v, "vendor mismatch for {name}");
        assert_eq!(a, exp_a, "arch mismatch for {name}");
        assert_eq!(a.is_supported(), exp_sup, "support mismatch for {name}");
    }
}

// ============================================================================
// 2. Smart Recommender across 9 hardware tiers + safety invariants
// ============================================================================

#[test]
fn recommender_amd_rdna4_locks_stability_and_forbids_dxgi_spoofing() {
    let specs = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_300,
        ram_total_mb: 65_536,
        hz: 360,
        free_disk_mb: 200_000,
        is_x3d: true,
    });
    let amdnr = amdnr_full_status();

    for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
        let rec = recommend(&specs, preset, &amdnr);
        assert_eq!(rec.console_profile, ConsoleProfile::SeriesX);
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_PACK_COPIES"), None);
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_ALIAS_SHARE"), Some("0"));
        assert_eq!(find_ini(&rec.settings_ini, "untested", "vrs_enabled"), Some("off"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_AUTO_FPS"), Some("0"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_MFG_UNLOCKER"), Some("0"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_DSTORAGE_STAGING_MB"), Some("64"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_KEPT_MIPS_MB"), Some("256"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_DISPLAY_MODE"), Some("borderless"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_PROMPTS"), Some("auto"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_DS_TRIGGERS"), Some("1"));
        assert_eq!(find_ini(&rec.optiscaler_ini, "Spoofing", "Dxgi"), Some("false"));
        assert!(!rec.reasons_en.is_empty());
        assert!(!rec.reasons_ar.is_empty());
    }

    let bal = recommend(&specs, Preset::Balanced, &amdnr);
    assert_eq!(find_ini(&bal.settings_ini, "picture", "upscaler"), Some("fsr"));
    assert_eq!(find_ini(&bal.settings_ini, "picture", "upscaler_mode"), Some("ultra quality"));
    assert_eq!(find_ini(&bal.settings_ini, "picture", "ray_reconstruction"), Some("off"));
    assert!(bal.reasons_en[0].contains("16 GB"));

    let ultra = recommend(&specs, Preset::UltraRr, &amdnr);
    assert_eq!(find_ini(&ultra.settings_ini, "picture", "upscaler"), Some("dlss"));
    assert_eq!(find_ini(&ultra.settings_ini, "picture", "ray_reconstruction"), Some("on"));
    assert_eq!(ultra.amdnr_mode, Some(AmdnrMode::FsrRayRegen));
    assert_eq!(find_ini(&ultra.optiscaler_ini, "Upscalers", "Dx12Upscaler"), Some("ffx"));
    assert_eq!(find_ini(&ultra.optiscaler_ini, "Spoofing", "Dxgi"), Some("false"));
}

#[test]
fn recommender_amd_ultra_rr_without_amdnr_stays_on_fsr_with_warning() {
    let rdna4 = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 65_536,
        hz: 240,
        free_disk_mb: 200_000,
        is_x3d: true,
    });
    let absent = amdnr_absent_status();
    let rec = recommend(&rdna4, Preset::UltraRr, &absent);
    assert_eq!(find_ini(&rec.settings_ini, "picture", "upscaler"), Some("fsr"));
    assert_eq!(find_ini(&rec.settings_ini, "picture", "ray_reconstruction"), Some("off"));
    assert_eq!(rec.amdnr_mode, Some(AmdnrMode::StandardFsrMochi));
    assert!(rec.warnings_en.iter().any(|w| w.contains("AMDNR")));
    assert!(rec.warnings_ar.iter().any(|w| w.contains("AMDNR")));

    // Proxy installed without any RR backend DLL must also stay on FSR safely.
    let no_rr_backend = AmdnrStatus {
        has_d3d12_proxy: true,
        has_optiscaler_ini: true,
        has_fsr_rr: false,
        has_mochi_nr: true,
        has_mochi_dll_only: false,
        has_dani_rr: false,
        has_dani_partial: false,
        dxgi_spoofing_safe: true,
        current_mode: AmdnrMode::StandardFsrMochi,
    };
    let rec2 = recommend(&rdna4, Preset::UltraRr, &no_rr_backend);
    assert_eq!(find_ini(&rec2.settings_ini, "picture", "upscaler"), Some("fsr"));
    assert_eq!(find_ini(&rec2.settings_ini, "picture", "ray_reconstruction"), Some("off"));
}

#[test]
fn recommender_uses_valid_larp_texture_detail_and_snaps_resolutions() {
    // Exact supported resolutions
    assert_eq!(snap_supported_resolution(3840, 2160), "3840x2160");
    assert_eq!(snap_supported_resolution(5120, 1440), "5120x1440");
    assert_eq!(snap_supported_resolution(3440, 1440), "3440x1440");
    assert_eq!(snap_supported_resolution(3840, 1200), "3840x1200");
    assert_eq!(snap_supported_resolution(2560, 1440), "2560x1440");
    assert_eq!(snap_supported_resolution(1920, 1080), "1920x1080");
    assert_eq!(snap_supported_resolution(1664, 936), "1664x936");
    assert_eq!(snap_supported_resolution(1280, 720), "1280x720");

    // 16:10 laptops & handhelds snap down to largest fitting larp mode
    assert_eq!(snap_supported_resolution(2560, 1600), "2560x1440");
    assert_eq!(snap_supported_resolution(1920, 1200), "1920x1080");
    assert_eq!(snap_supported_resolution(1280, 800), "1280x720");
    assert_eq!(snap_supported_resolution(1024, 768), "default");

    // 8 GB card gets valid "1 level down" (NEVER invalid "medium") and caps >1080p at 1920x1080!
    let mut specs = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2882,
        gpu_name: "NVIDIA GeForce RTX 4060",
        vram_mb: 8_192,
        ram_total_mb: 16_384,
        hz: 165,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    specs.display = DisplayInfo {
        width: 2560,
        height: 1600,
        refresh_hz: 165,
    };
    let rec = recommend(&specs, Preset::Balanced, &amdnr_absent_status());
    assert_eq!(
        find_ini(&rec.settings_ini, "picture", "texture_detail"),
        Some("1 level down")
    );
    assert_eq!(
        find_ini(&rec.settings_ini, "picture", "resolution"),
        Some("1920x1080")
    );

    // 12 GB cards (RTX 4070 & RX 7700 XT) preserve native ultrawides (3440x1440, 3840x1200)
    // and snap 2560x1600 -> 2560x1440, while capping 4K (3840x2160) & super-ultrawide (5120x1440) to 2560x1440.
    let rtx4070 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2786,
        gpu_name: "NVIDIA GeForce RTX 4070",
        vram_mb: 12_288,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    let rx7700xt = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x747E,
        gpu_name: "AMD Radeon RX 7700 XT",
        vram_mb: 12_288,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    for mut rig in [rtx4070, rx7700xt] {
        for (w, h, expected) in [
            (2560, 1600, "2560x1440"),
            (3440, 1440, "3440x1440"),
            (3840, 1200, "3840x1200"),
            (3840, 2160, "2560x1440"),
            (5120, 1440, "2560x1440"),
        ] {
            rig.display = DisplayInfo {
                width: w,
                height: h,
                refresh_hz: 144,
            };
            let r = recommend(&rig, Preset::Balanced, &amdnr_absent_status());
            assert_eq!(find_ini(&r.settings_ini, "picture", "texture_detail"), Some("full"));
            assert_eq!(
                find_ini(&r.settings_ini, "picture", "resolution"),
                Some(expected),
                "{} on {w}x{h} must recommend {expected}",
                rig.gpu.name
            );
        }
    }
}

#[test]
fn recommender_covers_eight_hardware_tiers() {
    let absent = amdnr_absent_status();
    let full = amdnr_full_status();

    // 1. AMD RDNA 3.5 Handheld (16 GB RAM, 8 GB VRAM) -> Series S + staging 32 + "1 level down" + PACK_COPIES=1 + ALIAS_SHARE=1
    let handheld = mock_specs(MockRig { vendor_id: VENDOR_AMD, device_id: 0x150E, gpu_name: "AMD Radeon 890M", vram_mb: 8_192, ram_total_mb: 16_384, hz: 120, free_disk_mb: 120_000, is_x3d: false });
    let r1 = recommend(&handheld, Preset::Balanced, &absent);
    assert_eq!(r1.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(find_ps1(&r1.user_ps1_vars, "LARP_DSTORAGE_STAGING_MB"), Some("32"));
    assert_eq!(find_ps1(&r1.user_ps1_vars, "LARP_PACK_COPIES"), None);
    assert_eq!(find_ps1(&r1.user_ps1_vars, "LARP_ALIAS_SHARE"), Some("1"));
    assert_eq!(find_ini(&r1.settings_ini, "untested", "vrs_enabled"), Some("off"));
    assert_eq!(find_ini(&r1.settings_ini, "picture", "texture_detail"), Some("1 level down"));

    // 2. AMD RDNA 3 (RX 7900 XTX 24 GB, 32 GB RAM) -> Series X + staging 64 + PACK_COPIES=1 + ALIAS_SHARE=0
    let rdna3 = mock_specs(MockRig { vendor_id: VENDOR_AMD, device_id: 0x744C, gpu_name: "AMD Radeon RX 7900 XTX", vram_mb: 24_576, ram_total_mb: 32_768, hz: 165, free_disk_mb: 250_000, is_x3d: true });
    let r2 = recommend(&rdna3, Preset::UltraRr, &full);
    assert_eq!(r2.console_profile, ConsoleProfile::SeriesX);
    assert_eq!(find_ps1(&r2.user_ps1_vars, "LARP_DSTORAGE_STAGING_MB"), Some("64"));
    assert_eq!(find_ps1(&r2.user_ps1_vars, "LARP_PACK_COPIES"), None);
    assert_eq!(find_ps1(&r2.user_ps1_vars, "LARP_ALIAS_SHARE"), Some("0"));
    assert_eq!(find_ini(&r2.settings_ini, "untested", "vrs_enabled"), Some("off"));
    assert_eq!(find_ini(&r2.optiscaler_ini, "Spoofing", "Dxgi"), Some("false"));

    // 3. AMD RDNA 2 (RX 6700 XT 12 GB, 16 GB RAM) -> Series X + staging 32 + fsr + PACK_COPIES=1 + ALIAS_SHARE=1 (<=12 GB DXGI budget)
    let rdna2 = mock_specs(MockRig { vendor_id: VENDOR_AMD, device_id: 0x73DF, gpu_name: "AMD Radeon RX 6700 XT", vram_mb: 12_288, ram_total_mb: 16_384, hz: 144, free_disk_mb: 100_000, is_x3d: false });
    let r3 = recommend(&rdna2, Preset::Balanced, &absent);
    assert_eq!(r3.console_profile, ConsoleProfile::SeriesX);
    assert_eq!(find_ini(&r3.settings_ini, "picture", "upscaler"), Some("fsr"));
    assert_eq!(find_ps1(&r3.user_ps1_vars, "LARP_PACK_COPIES"), None);
    assert_eq!(find_ps1(&r3.user_ps1_vars, "LARP_ALIAS_SHARE"), Some("1"));
    assert_eq!(find_ini(&r3.settings_ini, "untested", "vrs_enabled"), Some("off"));

    // 4. AMD RDNA 1 (RX 5700 XT 8 GB) -> unsupported warning in BOTH EN & AR
    let rdna1 = mock_specs(MockRig { vendor_id: VENDOR_AMD, device_id: 0x731F, gpu_name: "AMD Radeon RX 5700 XT", vram_mb: 8_192, ram_total_mb: 16_384, hz: 144, free_disk_mb: 50_000, is_x3d: false });
    let r4 = recommend(&rdna1, Preset::Balanced, &absent);
    assert!(!r4.warnings_en.is_empty());
    assert!(!r4.warnings_ar.is_empty());
    assert!(r4.warnings_en[0].contains("RDNA 1"));

    // 5. NVIDIA RTX 5070 Ti (16 GB, 32 GB RAM) -> Series X, DLSS, Reflex ON, 2048 MiB advisory, UltraRr enables DLSS-RR
    let rtx50 = mock_specs(MockRig { vendor_id: VENDOR_NVIDIA, device_id: 0x2C05, gpu_name: "NVIDIA GeForce RTX 5070 Ti", vram_mb: 16_384, ram_total_mb: 32_768, hz: 240, free_disk_mb: 300_000, is_x3d: false });
    let r5 = recommend(&rtx50, Preset::UltraRr, &absent);
    assert_eq!(r5.console_profile, ConsoleProfile::SeriesX);
    assert_eq!(find_ini(&r5.settings_ini, "picture", "upscaler"), Some("dlss"));
    assert_eq!(find_ini(&r5.settings_ini, "picture", "reflex"), Some("on"));
    assert_eq!(find_ini(&r5.settings_ini, "picture", "ray_reconstruction"), Some("on"));
    assert_eq!(find_ini(&r5.settings_ini, "untested", "vrs_enabled"), Some("off"));
    assert_eq!(find_ps1(&r5.user_ps1_vars, "LARP_AUTO_FPS"), Some("0"));
    assert!(r5.reasons_en.iter().any(|s| s.contains("2048 MiB")));
    assert!(r5.reasons_ar.iter().any(|s| s.contains("2048 MiB")));

    // 6. NVIDIA RTX 4060 (8 GB VRAM <= 10 GB) -> Series S + DLSS + Reflex ON
    let rtx4060 = mock_specs(MockRig { vendor_id: VENDOR_NVIDIA, device_id: 0x2882, gpu_name: "NVIDIA GeForce RTX 4060", vram_mb: 8_192, ram_total_mb: 16_384, hz: 144, free_disk_mb: 80_000, is_x3d: false });
    let r6 = recommend(&rtx4060, Preset::Balanced, &absent);
    assert_eq!(r6.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(find_ini(&r6.settings_ini, "picture", "upscaler"), Some("dlss"));
    assert_eq!(find_ini(&r6.settings_ini, "picture", "reflex"), Some("on"));

    // 7. NVIDIA RTX 3080 (10 GB VRAM == 10240 MB <= 10 GB) -> Series S
    let rtx3080 = mock_specs(MockRig { vendor_id: VENDOR_NVIDIA, device_id: 0x2206, gpu_name: "NVIDIA GeForce RTX 3080", vram_mb: 10_240, ram_total_mb: 32_768, hz: 144, free_disk_mb: 80_000, is_x3d: false });
    let r7 = recommend(&rtx3080, Preset::Balanced, &absent);
    assert_eq!(r7.console_profile, ConsoleProfile::SeriesS);

    // 8. Intel Arc B580 (12 GB VRAM) -> Series X, FSR, borderless, AUTO_FPS=0
    let arc = mock_specs(MockRig { vendor_id: VENDOR_INTEL, device_id: 0xE20B, gpu_name: "Intel(R) Arc(TM) B580 Graphics", vram_mb: 12_288, ram_total_mb: 32_768, hz: 144, free_disk_mb: 100_000, is_x3d: false });
    let r8 = recommend(&arc, Preset::Balanced, &absent);
    assert_eq!(r8.console_profile, ConsoleProfile::SeriesX);
    assert_eq!(find_ini(&r8.settings_ini, "picture", "upscaler"), Some("fsr"));
    assert_eq!(find_ini(&r8.settings_ini, "untested", "vrs_enabled"), Some("off"));
    assert_eq!(find_ps1(&r8.user_ps1_vars, "LARP_AUTO_FPS"), Some("0"));
    assert_eq!(find_ps1(&r8.user_ps1_vars, "LARP_DISPLAY_MODE"), Some("borderless"));

    // 9. Low disk space warning (< 10 GB free)
    let low_disk = mock_specs(MockRig { vendor_id: VENDOR_AMD, device_id: 0x7550, gpu_name: "AMD Radeon RX 9070 XT", vram_mb: 16_384, ram_total_mb: 32_768, hz: 120, free_disk_mb: 4_096, is_x3d: true });
    let r9 = recommend(&low_disk, Preset::Balanced, &full);
    assert!(r9.warnings_en.iter().any(|w| w.contains("DirectStorage")));
    assert!(r9.warnings_ar.iter().any(|w| w.contains("DirectStorage")));
}

// ============================================================================
// 3. Lossless INI editing + Duplicate Sections/Keys + Spacing Preservation
// ============================================================================

#[test]
fn ini_patcher_preserves_comments_crlf_bom_and_unrelated_keys() {
    let original = "\u{FEFF}; Top comment\r\n[picture]\r\nresolution = 1920x1080 ; native\r\nupscaler = fsr # keep note\r\nexposure = 0.0\r\n\r\n[untested]\r\nvrs_enabled = off\r\nwater_quality = high\r\n";

    let patched = patch_ini_text(
        original,
        &[
            ("picture", "upscaler", "dlss"),
            ("picture", "ray_reconstruction", "on"),
            ("untested", "vrs_enabled", "on"),
            ("Spoofing", "Dxgi", "false"),
        ],
    );

    assert!(patched.starts_with('\u{FEFF}'), "UTF-8 BOM preserved");
    assert!(patched.contains("; Top comment\r\n"), "top comment preserved");
    assert!(patched.contains("resolution = 1920x1080 ; native\r\n"), "unrelated line untouched");
    assert!(patched.contains("upscaler = dlss # keep note\r\n"), "inline comment preserved");
    assert!(patched.contains("exposure = 0.0\r\n"), "other key preserved");
    assert_eq!(read_ini_value(&patched, "picture", "ray_reconstruction").as_deref(), Some("on"));
    assert_eq!(read_ini_value(&patched, "untested", "vrs_enabled").as_deref(), Some("on"));
    assert_eq!(read_ini_value(&patched, "untested", "water_quality").as_deref(), Some("high"));
    assert_eq!(read_ini_value(&patched, "Spoofing", "Dxgi").as_deref(), Some("false"));

    let patched_again = patch_ini_text(
        &patched,
        &[
            ("picture", "upscaler", "dlss"),
            ("picture", "ray_reconstruction", "on"),
            ("untested", "vrs_enabled", "on"),
            ("Spoofing", "Dxgi", "false"),
        ],
    );
    assert_eq!(patched, patched_again, "INI patching must be byte-for-byte idempotent");
}

#[test]
fn ini_duplicate_sections_and_keys_are_all_updated_and_spacing_preserved() {
    let raw = "[Spoofing]\r\nDxgi=false\r\nDxgi = true ; duplicate in same section\r\n\r\n[Other]\r\nKeep = 1\r\n\r\n[Spoofing]\r\nDxgi=true\r\n";
    // Last-line-wins reader MUST see the trailing Dxgi=true.
    assert_eq!(read_ini_value(raw, "Spoofing", "Dxgi").as_deref(), Some("true"));

    let patched = patch_ini_text(raw, &[("Spoofing", "Dxgi", "false")]);
    assert_eq!(read_ini_value(&patched, "Spoofing", "Dxgi").as_deref(), Some("false"));
    assert!(!patched.contains("true"), "every duplicate Dxgi=true must be neutralized");
    assert!(patched.contains("Dxgi=false\r\n"), "compact key=val spacing preserved");
    assert!(
        patched.contains("Dxgi = false ; duplicate in same section\r\n"),
        "spaced key = val and inline comment preserved"
    );
    assert!(patched.contains("[Other]\r\nKeep = 1\r\n"));
}

// ============================================================================
// 4. Lossless user.ps1 managed block + unterminated block + semicolon safety
// ============================================================================

#[test]
fn user_ps1_patcher_is_lossless_and_idempotent() {
    let original = "# Custom header\r\n$env:LARP_PACK_COPIES = '0'   # AMD VRAM pack\r\n$env:LARP_CUSTOM_FLAG = 'keep_me'\r\n";
    let vars = [
        ("LARP_PACK_COPIES", "1"),
        ("LARP_ALIAS_SHARE", "1"),
        ("LARP_AUTO_FPS", "0"),
    ];

    let pass1 = patch_user_ps1(original, &vars);
    assert!(pass1.contains("# Custom header\r\n"));
    assert!(pass1.contains("$env:LARP_PACK_COPIES = '1'   # AMD VRAM pack"));
    assert!(pass1.contains("$env:LARP_CUSTOM_FLAG = 'keep_me'"));
    assert!(pass1.contains(PS1_BLOCK_START));
    assert!(pass1.contains("$env:LARP_ALIAS_SHARE = '1'"));
    assert!(pass1.contains("$env:LARP_AUTO_FPS = '0'"));
    assert!(pass1.contains(PS1_BLOCK_END));
    assert_eq!(pass1.matches("LARP_PACK_COPIES").count(), 1);

    let pass2 = patch_user_ps1(&pass1, &vars);
    assert_eq!(pass1, pass2, "user.ps1 patching must be 100% idempotent");
}

#[test]
fn user_ps1_handles_unterminated_block_and_semicolon_chained_commands() {
    let broken = format!(
        "# User script\r\n\
         $env:LARP_AUTO_FPS = '70'; Write-Host 'custom user hook'\r\n\
         {PS1_BLOCK_START}\r\n\
         $env:MY_IMPORTANT_CUSTOM = 'never_delete_me'\r\n"
    );
    let patched = patch_user_ps1(&broken, &[("LARP_AUTO_FPS", "0"), ("LARP_PACK_COPIES", "1")]);

    // Unterminated start marker must NOT eat subsequent user lines.
    assert!(patched.contains("$env:MY_IMPORTANT_CUSTOM = 'never_delete_me'"));
    // Semicolon-chained command must stay intact, with managed block overriding LARP_AUTO_FPS at bottom.
    assert!(patched.contains("$env:LARP_AUTO_FPS = '70'; Write-Host 'custom user hook'"));
    assert!(patched.contains(PS1_BLOCK_START));
    assert!(patched.contains("$env:LARP_AUTO_FPS = '0'"));
    assert!(patched.contains("$env:LARP_PACK_COPIES = '1'"));
    assert!(patched.contains(PS1_BLOCK_END));

    // Second pass is strictly idempotent.
    let pass2 = patch_user_ps1(&patched, &[("LARP_AUTO_FPS", "0"), ("LARP_PACK_COPIES", "1")]);
    assert_eq!(patched, pass2);
}

// ============================================================================
// 5. UTF-16 Decoding & Non-UTF8 Fail-Closed Guard (Zero Config Wipe!)
// ============================================================================

#[test]
fn utf16_le_and_be_configs_decode_losslessly_and_invalid_utf8_refuses_without_wipe() {
    let sb = TestSandbox::new("encoding_guard");

    // 1. UTF-16 LE with BOM decodes cleanly
    let text_le = "[picture]\r\nupscaler = fsr\r\nexposure = 0.25\r\n";
    let mut le_bytes = vec![0xFFu8, 0xFE];
    for u in text_le.encode_utf16() {
        le_bytes.extend_from_slice(&u.to_le_bytes());
    }
    let p_le = sb.write_bytes(r"data\7952987A\settings.ini", &le_bytes);
    assert_eq!(
        read_config_text_or_empty_if_missing(&p_le).unwrap(),
        text_le
    );

    // 2. UTF-16 BE with BOM decodes cleanly
    let text_be = "# PowerShell UTF-16 BE\r\n$env:MY_USER_VAR = 'preserved'\r\n";
    let mut be_bytes = vec![0xFEu8, 0xFF];
    for u in text_be.encode_utf16() {
        be_bytes.extend_from_slice(&u.to_be_bytes());
    }
    let p_be = sb.write_bytes("user.ps1", &be_bytes);
    assert_eq!(
        read_config_text_or_empty_if_missing(&p_be).unwrap(),
        text_be
    );

    // Applying recommendation preserves existing settings from UTF-16 files instead of wiping!
    let specs = mock_specs(MockRig { vendor_id: VENDOR_AMD, device_id: 0x7550, gpu_name: "AMD Radeon RX 9070 XT", vram_mb: 16_384, ram_total_mb: 65_536, hz: 120, free_disk_mb: 100_000, is_x3d: true });
    let amdnr = inspect_amdnr(sb.path());
    let rec = recommend(&specs, Preset::Balanced, &amdnr);
    apply_recommendation(sb.path(), &rec, &amdnr).unwrap();
    let updated_settings = fs::read_to_string(&p_le).unwrap();
    let updated_ps1 = fs::read_to_string(&p_be).unwrap();
    assert_eq!(read_ini_value(&updated_settings, "picture", "exposure").as_deref(), Some("0.25"));
    assert!(updated_ps1.contains("$env:MY_USER_VAR = 'preserved'"));

    // 3. Invalid non-UTF-8 bytes MUST fail closed with ConfigError::InvalidEncoding and NEVER wipe!
    let sb_bad = TestSandbox::new("invalid_utf8_refusal");
    let raw_bad: Vec<u8> = b"[picture]\r\nupscaler = fsr ; bad\xFF\xFEbytes\r\n".to_vec();
    let p_bad = sb_bad.write_bytes(r"data\7952987A\settings.ini", &raw_bad);
    let err = apply_recommendation(sb_bad.path(), &rec, &amdnr_absent_status())
        .expect_err("must refuse invalid UTF-8 without wiping");
    assert!(matches!(err, ConfigError::InvalidEncoding { .. }));
    assert_eq!(fs::read(&p_bad).unwrap(), raw_bad, "original bytes must remain untouched");
    assert!(list_backups(sb_bad.path()).is_empty(), "must fail before mutating backups");
}

// ============================================================================
// 6. Automatic Backup + Multi-Step Sequential 1-Click Rollback
// ============================================================================

#[test]
fn apply_recommendation_creates_backup_and_rollback_restores_exact_bytes() {
    let sb = TestSandbox::new("backup_rollback");
    let orig_settings = "[picture]\r\nupscaler = fsr ; original\r\nframe_rate = 60\r\n";
    let orig_ps1 = "# original user.ps1\r\n$env:LARP_AUTO_FPS = '70'\r\n";
    let orig_opti = "[Upscalers]\r\nDx12Upscaler = xess\r\n\r\n[Spoofing]\r\nDxgi = true\r\n";

    let p_settings = sb.write(r"data\7952987A\settings.ini", orig_settings);
    let p_ps1 = sb.write("user.ps1", orig_ps1);
    let p_opti = sb.write(r"bin\OptiScaler.ini", orig_opti);
    sb.write(r"bin\d3d12.dll", "placeholder");
    sb.write(r"bin\OptiScaler\amd_fidelityfx_denoiser_dx12.dll", "fsr-rr");

    let specs = mock_specs(MockRig { vendor_id: VENDOR_AMD, device_id: 0x7550, gpu_name: "AMD Radeon RX 9070 XT", vram_mb: 16_384, ram_total_mb: 65_536, hz: 360, free_disk_mb: 200_000, is_x3d: true });
    let amdnr = inspect_amdnr(sb.path());
    assert!(!amdnr.dxgi_spoofing_safe, "should detect unsafe Dxgi=true before apply");

    let rec = recommend(&specs, Preset::UltraRr, &amdnr);
    let report = apply_recommendation(sb.path(), &rec, &amdnr).expect("apply recommendation");
    assert!(report.backup_dir.is_dir());
    assert_eq!(list_backups(sb.path()).len(), 1);

    let new_opti = fs::read_to_string(&p_opti).unwrap();
    assert_eq!(read_ini_value(&new_opti, "Spoofing", "Dxgi").as_deref(), Some("false"));
    let new_ps1 = fs::read_to_string(&p_ps1).unwrap();
    assert!(new_ps1.contains("$env:LARP_AUTO_FPS = '0'"));
    assert!(!new_ps1.contains("$env:LARP_PACK_COPIES"));
    assert!(new_ps1.contains("$env:LARP_ALIAS_SHARE = '0'"));
    let new_settings = fs::read_to_string(&p_settings).unwrap();
    assert_eq!(read_ini_value(&new_settings, "picture", "ray_reconstruction").as_deref(), Some("on"));
    assert_eq!(read_ini_value(&new_settings, "untested", "vrs_enabled").as_deref(), Some("off"));

    let rb = rollback_latest(sb.path()).expect("rollback_latest");
    assert!(rb.restored_files.len() >= 3);
    assert_eq!(fs::read_to_string(&p_settings).unwrap(), orig_settings);
    assert_eq!(fs::read_to_string(&p_ps1).unwrap(), orig_ps1);
    assert_eq!(fs::read_to_string(&p_opti).unwrap(), orig_opti);
    assert_eq!(list_backups(sb.path()).len(), 0);
    assert!(report.backup_dir.join(MANIFEST_RESTORED).is_file());
}

#[test]
fn two_step_sequential_rollback_walks_backup_history() {
    let sb = TestSandbox::new("two_step_rollback");
    let state_v1 = "[picture]\r\nupscaler = fsr\r\nupscaler_mode = native\r\n";
    let p_settings = sb.write(r"data\7952987A\settings.ini", state_v1);
    let specs = mock_specs(MockRig { vendor_id: VENDOR_AMD, device_id: 0x7550, gpu_name: "AMD Radeon RX 9070 XT", vram_mb: 16_384, ram_total_mb: 65_536, hz: 120, free_disk_mb: 100_000, is_x3d: true });
    let absent = amdnr_absent_status();

    // Step 1: Apply Balanced -> backup #1 saves v1
    let rec_bal = recommend(&specs, Preset::Balanced, &absent);
    let b1 = apply_recommendation(sb.path(), &rec_bal, &absent).unwrap();
    let state_v2 = fs::read_to_string(&p_settings).unwrap();
    assert_eq!(read_ini_value(&state_v2, "picture", "upscaler_mode").as_deref(), Some("ultra quality"));
    assert_eq!(list_backups(sb.path()).len(), 1);

    // Step 2: Apply MaxFps -> backup #2 saves v2
    let rec_max = recommend(&specs, Preset::MaxFps, &absent);
    let b2 = apply_recommendation(sb.path(), &rec_max, &absent).unwrap();
    let state_v3 = fs::read_to_string(&p_settings).unwrap();
    assert_eq!(read_ini_value(&state_v3, "picture", "upscaler_mode").as_deref(), Some("balanced"));
    assert_eq!(list_backups(sb.path()).len(), 2);

    // Rollback #1 restores v2 and decrements count to 1
    rollback_latest(sb.path()).unwrap();
    assert_eq!(fs::read_to_string(&p_settings).unwrap(), state_v2);
    assert_eq!(list_backups(sb.path()).len(), 1);
    assert!(b2.backup_dir.join(MANIFEST_RESTORED).is_file());
    assert!(b2.backup_dir.join("settings.ini").is_file(), "backup payload kept non-destructively");

    // Rollback #2 restores v1 byte-for-byte and decrements count to 0
    rollback_latest(sb.path()).unwrap();
    assert_eq!(fs::read_to_string(&p_settings).unwrap(), state_v1);
    assert_eq!(list_backups(sb.path()).len(), 0);
    assert!(b1.backup_dir.join(MANIFEST_RESTORED).is_file());

    // Rollback #3 returns NoBackupsAvailable
    assert!(matches!(
        rollback_latest(sb.path()),
        Err(ConfigError::NoBackupsAvailable)
    ));
}

// ============================================================================
// 7. Addons toggles + HijaziSubs collision guard
// ============================================================================

#[test]
fn addons_toggles_and_hijazisubs_guard_protect_subtitles_and_never_touch_apikey() {
    let sb = TestSandbox::new("addons_guard");
    sb.write(r"mods\LivingVice.asi", "LIVINGVICE_BINARY_PAYLOAD");
    sb.write(r"mods\ArabicVice.dll", "ARABICVICE_DLL");
    let av_ini = sb.write(
        r"mods\ArabicVice\ArabicVice.ini",
        "; ArabicVice test\r\n[General]\r\nEnabled = 1\r\nTranslateMenus = 1\r\nTranslateSubtitles = 1\r\n\r\n[Font]\r\nFontName = Tahoma\r\n",
    );
    sb.write(r"mods\HijaziSubs.asi", "HIJAZISUBS_ASI");
    let secret_sentinel = "DO_NOT_READ_OR_MODIFY_SENTINEL";
    let key_path = sb.write(r"mods\HijaziSubs\api_key.txt", secret_sentinel);

    let st0 = inspect_addons(sb.path());
    assert_eq!(st0.living_vice, AddonState::Enabled);
    assert!(st0.arabic_vice_installed);
    assert!(st0.arabic_vice_enabled);
    assert!(st0.hijazi_subs_present);
    assert_eq!(st0.arabic_vice_font, "Tahoma");

    assert_eq!(toggle_living_vice(sb.path()).unwrap(), AddonState::Disabled);
    assert!(sb.path().join(r"mods\LivingVice.asi.disabled").is_file());
    assert!(!sb.path().join(r"mods\LivingVice.asi").exists());
    assert_eq!(toggle_living_vice(sb.path()).unwrap(), AddonState::Enabled);
    assert_eq!(
        fs::read_to_string(sb.path().join(r"mods\LivingVice.asi")).unwrap(),
        "LIVINGVICE_BINARY_PAYLOAD"
    );

    assert!(!toggle_arabic_vice(sb.path()).unwrap());
    let after_off = fs::read_to_string(&av_ini).unwrap();
    assert_eq!(read_ini_value(&after_off, "General", "Enabled").as_deref(), Some("0"));
    assert_eq!(
        read_ini_value(&after_off, "General", "TranslateSubtitles").as_deref(),
        Some("0"),
        "HijaziSubs collision guard MUST force TranslateSubtitles = 0"
    );

    assert_eq!(cycle_arabic_vice_font(sb.path()).unwrap(), "Segoe UI");
    assert_eq!(cycle_arabic_vice_font(sb.path()).unwrap(), "Arial");
    assert_eq!(cycle_arabic_vice_font(sb.path()).unwrap(), "Tahoma");

    assert_eq!(fs::read_to_string(&key_path).unwrap(), secret_sentinel);
}

// ============================================================================
// 8. AMDNR detection & all 3 RR modes (Dxgi = false strictly enforced!)
// ============================================================================

#[test]
fn amdnr_detection_and_all_three_modes_enforce_dxgi_false() {
    let sb = TestSandbox::new("amdnr_modes");
    sb.write(r"bin\d3d12.dll", "proxy");
    sb.write(r"bin\OptiScaler\amd_fidelityfx_denoiser_dx12.dll", "fsr-rr");
    sb.write(r"bin\MochizukiNrRuntime.dll", "mochi");
    sb.write(r"bin\dlssnr-amd\CC_SILVER_AARDWOLD.bin", "weights");
    sb.write(r"bin\AMDNR-NeuralHub-090\neuralhub_host.dll", "nh-host");
    sb.write(r"bin\AMDNR-NeuralHub-090\data\nvngx_dlssd.dll", "dani");
    let p_opti = sb.write(
        r"bin\OptiScaler.ini",
        "[Upscalers]\r\nDx12Upscaler = xess\r\n\r\n[DLSS]\r\nNeuralHubEnabled = false\r\n\r\n[FSR-RR]\r\nRrBackend = dlss\r\n\r\n[DLSSD]\r\nForceDlssRr = false\r\n\r\n[Spoofing]\r\nDxgi = true\r\n",
    );
    let p_settings = sb.write(
        r"data\7952987A\settings.ini",
        "[picture]\r\nupscaler = fsr\r\nray_reconstruction = off\r\n",
    );

    let st = inspect_amdnr(sb.path());
    assert!(st.is_installed());
    assert!(st.has_fsr_rr);
    assert!(st.has_mochi_nr);
    assert!(st.has_dani_rr);
    assert!(!st.dxgi_spoofing_safe);
    assert_eq!(st.current_mode, AmdnrMode::StandardFsrMochi);

    apply_amdnr_mode(sb.path(), AmdnrMode::FsrRayRegen).unwrap();
    let opti = fs::read_to_string(&p_opti).unwrap();
    let set = fs::read_to_string(&p_settings).unwrap();
    assert_eq!(read_ini_value(&set, "picture", "upscaler").as_deref(), Some("dlss"));
    assert_eq!(read_ini_value(&set, "picture", "ray_reconstruction").as_deref(), Some("on"));
    assert_eq!(read_ini_value(&opti, "Upscalers", "Dx12Upscaler").as_deref(), Some("ffx"));
    assert_eq!(read_ini_value(&opti, "FSR-RR", "RrBackend").as_deref(), Some("auto"));
    assert_eq!(read_ini_value(&opti, "DLSSD", "ForceDlssRr").as_deref(), Some("auto"));
    assert_eq!(read_ini_value(&opti, "DLSS", "NeuralHubEnabled").as_deref(), Some("auto"));
    assert_eq!(read_ini_value(&opti, "Spoofing", "Dxgi").as_deref(), Some("false"));
    assert_eq!(inspect_amdnr(sb.path()).current_mode, AmdnrMode::FsrRayRegen);

    apply_amdnr_mode(sb.path(), AmdnrMode::DaniRr).unwrap();
    let opti = fs::read_to_string(&p_opti).unwrap();
    assert_eq!(read_ini_value(&opti, "DLSSD", "ForceDlssRr").as_deref(), Some("true"));
    assert_eq!(read_ini_value(&opti, "DLSS", "NeuralHubEnabled").as_deref(), Some("true"));
    assert_eq!(read_ini_value(&opti, "Spoofing", "Dxgi").as_deref(), Some("false"));
    assert_eq!(inspect_amdnr(sb.path()).current_mode, AmdnrMode::DaniRr);

    apply_amdnr_mode(sb.path(), AmdnrMode::StandardFsrMochi).unwrap();
    let opti = fs::read_to_string(&p_opti).unwrap();
    let set = fs::read_to_string(&p_settings).unwrap();
    assert_eq!(read_ini_value(&set, "picture", "upscaler").as_deref(), Some("fsr"));
    assert_eq!(read_ini_value(&set, "picture", "ray_reconstruction").as_deref(), Some("off"));
    assert_eq!(read_ini_value(&opti, "Spoofing", "Dxgi").as_deref(), Some("false"));
    assert_eq!(inspect_amdnr(sb.path()).current_mode, AmdnrMode::StandardFsrMochi);
}

// ============================================================================
// 9. Game-dir validation, health inspector, play.log parser, UTF-8 CPU helper
// ============================================================================

#[test]
fn game_dir_validation_and_play_log_parsing() {
    let sb = TestSandbox::new("health_and_log");
    let fake_game = sb.path().join("fake_game");
    fs::create_dir_all(&fake_game).unwrap();
    assert!(!validate_game_dir(&fake_game));
    assert!(write_game_dir(sb.path(), &fake_game).is_err());

    fs::write(fake_game.join("game_scarlett_master.exe"), "stub").unwrap();
    assert!(validate_game_dir(&fake_game));
    write_game_dir(sb.path(), &fake_game).unwrap();

    sb.write(r"bin\larp.exe", "stub");
    sb.write(r"bin\shader-replace\001.cso", "stub");
    sb.write(r"bin\D3D12\D3D12Core.dll", "stub");
    sb.write("series-x.cmd", "@echo off");
    sb.write(
        r"logs\play.log",
        "2026-12-12T06:28:18Z  INFO larp_gpu::host: 56.6 fps, 17.7 ms/frame\r\n\
         2026-12-12T06:28:18Z  INFO larp_gpu::host:   card memory, the system's count: the card's own in use 8595 MB of a budget of 15419 MB\r\n",
    );

    let health = inspect_health(sb.path());
    assert!(health.has_engine);
    assert!(health.has_shaders);
    assert_eq!(health.shader_count, 1);
    assert!(health.has_agility_sdk);
    assert!(health.game_dir_valid);
    assert!(health.can_launch());
    assert_eq!(health.play_log.last_fps, Some(56.6));
    assert_eq!(health.play_log.last_vram_used_mb, Some(8595));
    assert_eq!(health.play_log.last_vram_budget_mb, Some(15419));
    assert_eq!(health.play_log.error_count, 0);

    let err_summary = parse_play_log_text("2026-12-12 ERROR larp_gpu: DXGI_ERROR_DEVICE_REMOVED\n");
    assert_eq!(err_summary.error_count, 1);
    assert!(err_summary.last_error.is_some());
}

#[test]
fn compact_cpu_name_handles_multibyte_utf8_without_panic() {
    let mb = "معالج رايزن الاحترافي طويل جداً 9800X3D";
    let out = compact_cpu_name(mb, 16, true);
    assert!(out.ends_with("(16T)"));
    assert!(out.chars().count() <= 22 + 6);

    let tm = "Ultra™ Core™ Processor® 285K Long Brand Name";
    let out2 = compact_cpu_name(tm, 24, false);
    assert!(out2.ends_with("· 24T"));
}

// ============================================================================
// 10. Security, Offscreen WIC Snapshot, and Portable + Host Hardware Tests
// ============================================================================

#[test]
fn rollback_rejects_path_traversal_in_manifest() {
    let sb = TestSandbox::new("manifest_traversal");
    sb.write(
        r"_livingprism_backups\20261212_000000_000_000\manifest.tsv",
        "# tampered\nFILE\tsettings.ini\t..\\escape.ini\n",
    );
    sb.write(
        r"_livingprism_backups\20261212_000000_000_000\settings.ini",
        "evil",
    );
    let err = rollback_latest(sb.path()).expect_err("must reject .. traversal");
    assert!(err.to_string().contains("unsafe relative path"));
}

#[test]
fn rollback_removes_files_that_were_absent_before_apply() {
    let sb = TestSandbox::new("rollback_absent");
    let specs = mock_specs(MockRig { vendor_id: VENDOR_AMD, device_id: 0x7550, gpu_name: "AMD Radeon RX 9070 XT", vram_mb: 16_384, ram_total_mb: 65_536, hz: 120, free_disk_mb: 100_000, is_x3d: true });
    let amdnr = inspect_amdnr(sb.path());
    let rec = recommend(&specs, Preset::Balanced, &amdnr);
    apply_recommendation(sb.path(), &rec, &amdnr).unwrap();
    assert!(sb.path().join("user.ps1").is_file());
    assert!(sb.path().join(r"data\7952987A\settings.ini").is_file());

    rollback_latest(sb.path()).unwrap();
    assert!(!sb.path().join("user.ps1").exists());
    assert!(!sb.path().join(r"data\7952987A\settings.ini").exists());
}

#[test]
fn offscreen_wic_snapshot_renders_en_and_ar_pngs_read_only() {
    let sb = TestSandbox::new("wic_snapshot");
    let root = sb.path().join("runtime");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(root.join(r"bin\larp.exe"), "stub").unwrap();
    fs::write(root.join("series-x.cmd"), "@echo off").unwrap();

    let out_en = sb.path().join("out_en.png");
    let out_ar = sb.path().join("out_ar.png");

    living_prism::ui::render_snapshot_png(&root, living_prism::ui::Lang::En, &out_en)
        .expect("render EN PNG");
    living_prism::ui::render_snapshot_png(&root, living_prism::ui::Lang::Ar, &out_ar)
        .expect("render AR PNG");

    let png_sig = b"\x89PNG\r\n\x1a\n";
    let en_bytes = fs::read(&out_en).unwrap();
    let ar_bytes = fs::read(&out_ar).unwrap();
    assert!(en_bytes.len() > 10_000 && en_bytes.starts_with(png_sig));
    assert!(ar_bytes.len() > 10_000 && ar_bytes.starts_with(png_sig));
    assert!(!root.join("_livingprism_backups").exists());
    assert!(!root.join("user.ps1").exists());
}

#[test]
fn live_hardware_detection_portable_smoke_test() {
    let sb = TestSandbox::new("hw_probe");
    let specs = detect_system_specs(sb.path());
    assert!(!specs.gpu.name.is_empty(), "GPU name must be non-empty");
    assert!(!specs.cpu.brand.is_empty(), "CPU brand must be non-empty");
    assert!(specs.cpu.logical_cores >= 1);
    assert!(specs.ram_total_mb > 0);
    assert!(specs.display.width >= 640);
    assert!(specs.display.refresh_hz >= 30);
    assert!(specs.disk.total_mb > 0);
}

#[test]
#[ignore = "owner host rig verification"]
fn live_hardware_detection_matches_owner_host_rig() {
    let specs = detect_system_specs(Path::new(r"D:\"));
    assert_eq!(specs.gpu.vendor_id, VENDOR_AMD, "expected AMD GPU (0x1002), got {:?}", specs.gpu);
    assert_eq!(specs.gpu.vendor, GpuVendor::Amd);
    assert_eq!(specs.gpu.arch, GpuArch::Rdna4, "expected RDNA 4, got {:?}", specs.gpu);
    assert!(
        specs.gpu.name.contains("9070"),
        "expected RX 9070 XT, got {}",
        specs.gpu.name
    );
    assert!(
        (14_000..=18_000).contains(&specs.gpu.vram_mb),
        "expected ~16 GB VRAM, got {} MB",
        specs.gpu.vram_mb
    );
    assert!(
        specs.cpu.brand.contains("9800X3D"),
        "expected Ryzen 7 9800X3D, got {}",
        specs.cpu.brand
    );
    assert!(specs.cpu.is_x3d);
    assert!(specs.cpu.logical_cores >= 16);
    assert!(
        (60_000..=68_000).contains(&specs.ram_total_mb),
        "expected ~64 GB RAM, got {} MB",
        specs.ram_total_mb
    );
    assert!(specs.display.width >= 1280);
    assert!(specs.display.refresh_hz >= 60);
    assert!(specs.disk.total_mb > 10_000);
}

#[test]
fn live_cached_surface_paint_succeeds_for_en_and_ar() {
    let sb = TestSandbox::new("cached_surface_smoke");
    living_prism::ui::smoke_test_live_cached_surface_paint(
        sb.path(),
        living_prism::ui::Lang::En,
    )
    .expect("live borderless CachedSurface + WM_NCCALCSIZE/NCHITTEST/MOUSEWHEEL + DPI must succeed in EN");
    living_prism::ui::smoke_test_live_cached_surface_paint(
        sb.path(),
        living_prism::ui::Lang::Ar,
    )
    .expect("live borderless CachedSurface + WM_NCCALCSIZE/NCHITTEST/MOUSEWHEEL + DPI must succeed in AR");
}

// ============================================================================
// 11. AAA PC Graphics Settings Round-Trip + Borderless HitTest & Scroll Clamping
// ============================================================================

#[test]
fn graphics_settings_round_trip_writes_exact_valid_larp_enums_and_locks_dxgi_false() {
    let sb = TestSandbox::new("graphics_roundtrip");
    let p_settings = sb.write(
        r"data\7952987A\settings.ini",
        "; Keep user comment\r\n[picture]\r\nresolution = 1920x1080\r\nexposure = 0.25\r\n\r\n[untested]\r\nvrs_enabled = on\r\n",
    );
    let p_ps1 = sb.write("user.ps1", "# User custom\r\n$env:MY_KEEP = 'yes'\r\n");
    let p_opti = sb.write(r"bin\OptiScaler.ini", "[Spoofing]\r\nDxgi = true\r\n");
    sb.write(r"bin\d3d12.dll", "proxy");
    sb.write(r"bin\OptiScaler\amd_fidelityfx_denoiser_dx12.dll", "fsr-rr");
    sb.write(r"bin\AMDNR-NeuralHub-090\neuralhub_host.dll", "nh-host");
    sb.write(r"bin\AMDNR-NeuralHub-090\data\nvngx_dlssd.dll", "dani");

    let specs = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 65_536,
        hz: 360,
        free_disk_mb: 200_000,
        is_x3d: true,
    });
    let amdnr = inspect_amdnr(sb.path());
    assert!(amdnr.is_installed());

    let custom = GraphicsSettings {
        window_mode: WindowMode::Fullscreen,
        resolution: ResolutionChoice::R1440p,
        frame_rate: FrameRateChoice::Fps240,
        upscaler: UpscalerChoice::Dlss,
        upscaler_quality: UpscalerQuality::UltraQuality,
        frame_generation: FrameGenChoice::X2,
        low_latency: LowLatencyChoice::AntiLag2,
        ray_reconstruction: RayReconChoice::DaniRr09,
        texture_quality: TextureQuality::Medium,
        global_illumination: QualityTier::Ultra,
        lighting: QualityTier::High,
        reflections: QualityTier::Medium,
        shadows: QualityTier::Ultra,
        ray_tracing_detail: QualityTier::High,
        volumetrics: QualityTier::Medium,
        water: QualityTier::Ultra,
        particles: QualityTier::High,
        hair_fur: QualityTier::Low,
        subsurface_scattering: QualityTier::High,
        film_grain: true,
        anisotropy: AnisotropyChoice::Auto,
        sun_leaf_alpha: false,
        rt_specular_full: false,
    };

    let rep = apply_graphics_settings(sb.path(), &custom, &specs, &amdnr)
        .expect("apply_graphics_settings");
    assert!(rep.backup_dir.is_dir());
    assert_eq!(list_backups(sb.path()).len(), 1);

    // Verify exact valid larp INI values on disk + preserved comments & unrelated keys.
    let ini = fs::read_to_string(&p_settings).unwrap();
    assert!(ini.contains("; Keep user comment\r\n"));
    assert_eq!(read_ini_value(&ini, "picture", "exposure").as_deref(), Some("0.25"));
    assert_eq!(read_ini_value(&ini, "picture", "resolution").as_deref(), Some("2560x1440"));
    assert_eq!(read_ini_value(&ini, "picture", "frame_rate").as_deref(), Some("240"));
    assert_eq!(read_ini_value(&ini, "picture", "upscaler").as_deref(), Some("dlss"));
    assert_eq!(read_ini_value(&ini, "picture", "upscaler_mode").as_deref(), Some("ultra quality"));
    assert_eq!(read_ini_value(&ini, "picture", "frame_generation").as_deref(), Some("2x"));
    assert_eq!(read_ini_value(&ini, "picture", "antilag2").as_deref(), Some("on"));
    assert_eq!(read_ini_value(&ini, "picture", "reflex").as_deref(), Some("off"));
    assert_eq!(read_ini_value(&ini, "picture", "ray_reconstruction").as_deref(), Some("on"));
    assert_eq!(read_ini_value(&ini, "picture", "texture_detail").as_deref(), Some("1 level down"));
    assert_eq!(read_ini_value(&ini, "picture", "film_grain").as_deref(), Some("on"));
    assert_eq!(read_ini_value(&ini, "untested", "global_illumination_quality").as_deref(), Some("ultra"));
    assert_eq!(read_ini_value(&ini, "untested", "lighting_quality").as_deref(), Some("high"));
    assert_eq!(read_ini_value(&ini, "untested", "reflection_quality").as_deref(), Some("medium"));
    assert_eq!(read_ini_value(&ini, "untested", "directional_shadow_quality").as_deref(), Some("ultra"));
    assert_eq!(read_ini_value(&ini, "untested", "bvh_quality").as_deref(), Some("high"));
    assert_eq!(read_ini_value(&ini, "untested", "volumetrics_quality").as_deref(), Some("medium"));
    assert_eq!(read_ini_value(&ini, "untested", "water_quality").as_deref(), Some("ultra"));
    assert_eq!(read_ini_value(&ini, "untested", "particle_quality").as_deref(), Some("high"));
    assert_eq!(read_ini_value(&ini, "untested", "fur_display_quality").as_deref(), Some("low"));
    assert_eq!(read_ini_value(&ini, "untested", "subsurface_scatter_quality").as_deref(), Some("high"));

    // Verify user.ps1 has chosen LARP_DISPLAY_MODE + silent optimal AMD stability locks.
    let ps1 = fs::read_to_string(&p_ps1).unwrap();
    assert!(ps1.contains("$env:MY_KEEP = 'yes'"));
    assert_eq!(read_ps1_env_value(&ps1, "LARP_DISPLAY_MODE").as_deref(), Some("fullscreen"));
    assert_eq!(read_ps1_env_value(&ps1, "LARP_PACK_COPIES"), None);
    assert_eq!(read_ps1_env_value(&ps1, "LARP_ALIAS_SHARE").as_deref(), Some("0"));
    assert_eq!(read_ps1_env_value(&ps1, "LARP_AUTO_FPS").as_deref(), Some("0"));

    // Verify OptiScaler.ini switched to Dani-RR 0.9 AND locked Dxgi = false.
    let opti = fs::read_to_string(&p_opti).unwrap();
    assert_eq!(read_ini_value(&opti, "Spoofing", "Dxgi").as_deref(), Some("false"));
    assert_eq!(read_ini_value(&opti, "DLSSD", "ForceDlssRr").as_deref(), Some("true"));
    assert_eq!(read_ini_value(&opti, "DLSS", "NeuralHubEnabled").as_deref(), Some("true"));

    // Round-trip load_read_only must reconstruct the EXACT GraphicsSettings struct!
    let amdnr_after = inspect_amdnr(sb.path());
    let loaded = GraphicsSettings::load_read_only(sb.path(), &specs, &amdnr_after);
    assert_eq!(loaded, custom);
}

#[test]
fn graphics_stepper_harmonizes_upscaler_and_ray_reconstruction_safely() {
    let amd = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 65_536,
        hz: 360,
        free_disk_mb: 200_000,
        is_x3d: true,
    });
    let full = amdnr_full_status();
    let absent = amdnr_absent_status();

    // AMD with AMDNR: stepping RR to FSR-RR 1.2.1 syncs upscaler -> DLSS; switching upscaler -> FSR resets RR -> Off.
    let mut g = GraphicsSettings::from_preset(&amd, Preset::Balanced, &full);
    assert_eq!(g.ray_reconstruction, RayReconChoice::Off);
    assert!(g.step(GraphicsSettingId::RayReconstruction, 1, &amd, &full));
    assert_eq!(g.ray_reconstruction, RayReconChoice::FsrRr121);
    assert_eq!(g.upscaler, UpscalerChoice::Dlss);
    assert!(g.step(GraphicsSettingId::RayReconstruction, 1, &amd, &full));
    assert_eq!(g.ray_reconstruction, RayReconChoice::DaniRr09);
    assert!(g.step(GraphicsSettingId::Upscaler, -1, &amd, &full));
    assert_eq!(g.upscaler, UpscalerChoice::Fsr);
    assert_eq!(g.ray_reconstruction, RayReconChoice::Off);

    // Stock AMD without AMDNR: RR is disabled and upscaler cycles strictly between Native & FSR (never DLSS).
    let mut g_stock = GraphicsSettings::from_preset(&amd, Preset::Balanced, &absent);
    assert!(!g_stock.step(GraphicsSettingId::RayReconstruction, 1, &amd, &absent));
    assert!(g_stock.step(GraphicsSettingId::Upscaler, 1, &amd, &absent));
    assert_eq!(g_stock.upscaler, UpscalerChoice::Off);
    assert!(g_stock.step(GraphicsSettingId::Upscaler, 1, &amd, &absent));
    assert_eq!(g_stock.upscaler, UpscalerChoice::Fsr);
}

#[test]
fn graphics_amd_rr_gates_individual_backends_and_syncs_optiscaler_without_drift() {
    let amd = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 65_536,
        hz: 360,
        free_disk_mb: 200_000,
        is_x3d: true,
    });

    // Honest default frame-rate label (NOT "Uncapped").
    assert_eq!(FrameRateChoice::Default.label(false), "Default");
    assert_eq!(FrameRateChoice::Default.label(true), "افتراضي");

    // (a) Proxy installed WITHOUT any RR backend DLLs: RR is disabled and apply falls back cleanly.
    let sb_no_rr = TestSandbox::new("amd_proxy_no_rr");
    sb_no_rr.write(r"bin\d3d12.dll", "proxy");
    let p_opti = sb_no_rr.write(
        r"bin\OptiScaler.ini",
        "[Spoofing]\r\nDxgi = true\r\n[DLSSD]\r\nForceDlssRr = false\r\n[DLSS]\r\nNeuralHubEnabled = false\r\n",
    );
    let p_set = sb_no_rr.write(r"data\7952987A\settings.ini", "[picture]\r\nupscaler = fsr\r\n");
    let no_rr = inspect_amdnr(sb_no_rr.path());
    assert!(no_rr.is_installed());
    assert!(!no_rr.has_any_rr_backend());
    assert!(!GraphicsSettings::is_enabled(
        GraphicsSettingId::RayReconstruction,
        &amd,
        &no_rr
    ));

    let mut forced = GraphicsSettings::from_preset(&amd, Preset::Balanced, &no_rr);
    assert!(!forced.step(GraphicsSettingId::RayReconstruction, 1, &amd, &no_rr));
    // Even if a caller manually passes DaniRr09 + Dlss, apply_graphics_settings must fail safe to FSR + StandardFsrMochi without drifting OptiScaler.ini!
    forced.ray_reconstruction = RayReconChoice::DaniRr09;
    forced.upscaler = UpscalerChoice::Dlss;
    apply_graphics_settings(sb_no_rr.path(), &forced, &amd, &no_rr).unwrap();
    let set_txt = fs::read_to_string(&p_set).unwrap();
    let opti_txt = fs::read_to_string(&p_opti).unwrap();
    assert_eq!(read_ini_value(&set_txt, "picture", "ray_reconstruction").as_deref(), Some("off"));
    assert_eq!(read_ini_value(&set_txt, "picture", "upscaler").as_deref(), Some("fsr"));
    assert_eq!(read_ini_value(&opti_txt, "Spoofing", "Dxgi").as_deref(), Some("false"));
    assert_eq!(read_ini_value(&opti_txt, "DLSSD", "ForceDlssRr").as_deref(), Some("false"));
    assert_eq!(read_ini_value(&opti_txt, "DLSS", "NeuralHubEnabled").as_deref(), Some("false"));
    assert_eq!(inspect_amdnr(sb_no_rr.path()).current_mode, AmdnrMode::StandardFsrMochi);

    // (b) AMD with ONLY FSR-RR 1.2.1 installed (`has_fsr_rr=true`, `has_dani_rr=false`):
    // stepping cycles strictly Off <-> FsrRr121 and NEVER selects DaniRr09.
    let fsr_only = AmdnrStatus {
        has_d3d12_proxy: true,
        has_optiscaler_ini: true,
        has_fsr_rr: true,
        has_mochi_nr: true,
        has_mochi_dll_only: false,
        has_dani_rr: false,
        has_dani_partial: false,
        dxgi_spoofing_safe: true,
        current_mode: AmdnrMode::StandardFsrMochi,
    };
    assert!(GraphicsSettings::is_enabled(
        GraphicsSettingId::RayReconstruction,
        &amd,
        &fsr_only
    ));
    let mut g = GraphicsSettings::from_preset(&amd, Preset::Balanced, &fsr_only);
    assert_eq!(g.ray_reconstruction, RayReconChoice::Off);
    assert!(g.step(GraphicsSettingId::RayReconstruction, 1, &amd, &fsr_only));
    assert_eq!(g.ray_reconstruction, RayReconChoice::FsrRr121);
    assert_eq!(g.upscaler, UpscalerChoice::Dlss);
    assert!(g.step(GraphicsSettingId::RayReconstruction, 1, &amd, &fsr_only));
    assert_eq!(g.ray_reconstruction, RayReconChoice::Off);
    assert_eq!(g.upscaler, UpscalerChoice::Fsr);
}

#[test]
fn borderless_nchittest_and_graphics_scroll_clamping() {
    // HTCAPTION == 2, HTCLIENT == 1
    // EN: drag zone in titlebar -> HTCAPTION (2); Minimize/Close on right -> HTCLIENT (1); body -> HTCLIENT (1).
    assert_eq!(classify_nchittest(Lang::En, 400.0, 18.0), 2);
    assert_eq!(classify_nchittest(Lang::En, 60.0, 18.0), 2);
    assert_eq!(classify_nchittest(Lang::En, 1010.0, 18.0), 1); // Minimize
    assert_eq!(classify_nchittest(Lang::En, 1060.0, 18.0), 1); // Close
    assert_eq!(classify_nchittest(Lang::En, 400.0, 80.0), 1); // Body

    // AR RTL: Minimize/Close mirrored to LEFT edge -> HTCLIENT (1); right side titlebar -> HTCAPTION (2).
    assert_eq!(classify_nchittest(Lang::Ar, 20.0, 18.0), 1); // Close
    assert_eq!(classify_nchittest(Lang::Ar, 66.0, 18.0), 1); // Minimize
    assert_eq!(classify_nchittest(Lang::Ar, 540.0, 18.0), 2); // Drag strip
    assert_eq!(classify_nchittest(Lang::Ar, 1020.0, 18.0), 2); // Brand side drag strip
    assert_eq!(classify_nchittest(Lang::Ar, 540.0, 120.0), 1); // Body

    // Scroll clamping bounds
    assert_eq!(clamp_gfx_scroll(-200.0), 0.0);
    assert_eq!(clamp_gfx_scroll(0.0), 0.0);
    assert!((clamp_gfx_scroll(9999.0) - GFX_MAX_SCROLL).abs() < 0.01);
    assert!((clamp_gfx_scroll(46.0) - 46.0).abs() < 0.01);
}

// ============================================================================
// 12. Direct Zero-CMD `bin\larp.exe` Runner, `options.ini` & `user.ps1` Parsing
// ============================================================================

#[test]
fn user_ps1_larp_env_parser_handles_quotes_comments_semicolons_and_null() {
    let script = "\u{FEFF}\
# Commented out line should be ignored\r\n\
# $env:LARP_IGNORED = '1'\r\n\
\r\n\
$env:LARP_DISPLAY_MODE = 'borderless'   # inline comment\r\n\
$env:LARP_DSTORAGE_STAGING_MB = \"64\"\r\n\
$env:LARP_PACK_COPIES = 1; $env:LARP_ALIAS_SHARE = '1'; $env:DARNER_RR = '1'; $env:RUST_LOG = 'info'\r\n\
$env:LARP_QUOTED = 'it''s fine; # not a comment'\r\n\
$env:LARP_DQUOTED = \"hello `\"world`\"; # inside quotes\" # real comment\r\n\
$env:LARP_FRAME_RATE = '120'\r\n\
$env:LARP_FRAME_RATE = $null\r\n\
$env:LARP_EMPTY_CLEARS = ''\r\n\
$env:LARP_EMPTY_DQ = \"\"\r\n\
$env:larp_pack_copies = '0' # last-assignment-wins case-insensitively\r\n\
# Non-ASCII / Arabic statements & backtick+UTF-8 inside double quotes must NEVER panic!\r\n\
تعليق_عربي_بدون_هاش\r\n\
$env:LARP_ARABIC_BACKTICK = \"نص `عربي # ليس تعليق; آمن\" # تعليق\r\n\
$env:LARP_TEMP_DROP = 'x'\r\n\
Remove-Item Env:LARP_TEMP_DROP\r\n\
del Env:\\LARP_DS_TRIGGERS\r\n\
Remove-Item -LiteralPath Env:DARNER_RR\r\n";

    let ops = parse_user_ps1_larp_ops(script);
    assert!(ops.contains(&Ps1EnvOp::Remove("LARP_FRAME_RATE".to_string())));
    assert!(ops.contains(&Ps1EnvOp::Remove("LARP_EMPTY_CLEARS".to_string())));
    assert!(ops.contains(&Ps1EnvOp::Remove("LARP_EMPTY_DQ".to_string())));
    assert!(ops.contains(&Ps1EnvOp::Remove("LARP_TEMP_DROP".to_string())));
    assert!(ops.contains(&Ps1EnvOp::Remove("LARP_DS_TRIGGERS".to_string())));
    assert!(ops.contains(&Ps1EnvOp::Remove("DARNER_RR".to_string())));

    let env = parse_user_ps1_larp_env(script);
    let get = |k: &str| -> Option<&str> {
        env.iter()
            .find(|(ek, _)| ek.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("LARP_DISPLAY_MODE"), Some("borderless"));
    assert_eq!(get("LARP_DSTORAGE_STAGING_MB"), Some("64"));
    assert_eq!(get("LARP_PACK_COPIES"), Some("0"));
    assert_eq!(get("LARP_ALIAS_SHARE"), Some("1"));
    assert_eq!(get("RUST_LOG"), Some("info"), "non-LARP ASCII env vars must be supported");
    assert_eq!(get("DARNER_RR"), None, "Remove-Item -LiteralPath Env:DARNER_RR must delete it");
    assert_eq!(get("LARP_QUOTED"), Some("it's fine; # not a comment"));
    assert_eq!(get("LARP_DQUOTED"), Some("hello \"world\"; # inside quotes"));
    assert_eq!(get("LARP_ARABIC_BACKTICK"), Some("نص عربي # ليس تعليق; آمن"));
    assert_eq!(get("LARP_FRAME_RATE"), None, "$null must clear prior assignment");
    assert_eq!(get("LARP_EMPTY_CLEARS"), None, "empty string must delete env var");
    assert_eq!(get("LARP_EMPTY_DQ"), None, "empty double-quoted string must delete env var");
    assert_eq!(get("LARP_TEMP_DROP"), None);
    assert_eq!(get("LARP_DS_TRIGGERS"), None);
    assert_eq!(get("LARP_IGNORED"), None);
}

#[test]
fn build_direct_larp_launch_plan_refreshes_dirs_and_supports_remove_item_env() {
    let sb = TestSandbox::new("direct_launch_overrides");
    let game_dir = sb.path().join("game");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("game_scarlett_master.exe"), "stub").unwrap();
    sb.write(r"bin\larp.exe", "stub");
    sb.write("game-dir.txt", &format!("{}\r\n", game_dir.display()));
    sb.write("options.ini", "frame_rate = 120\r\n");

    let custom_cache = sb.path().join("custom_cache_dir");
    let custom_data = sb.path().join("custom_data_dir");
    sb.write(
        "user.ps1",
        &format!(
            "$env:LARP_CACHE_DIR = '{}'\r\n\
             $env:LARP_DATA_DIR = '{}'\r\n\
             $env:DARNER_RR = '1'\r\n\
             $env:RUST_LOG = 'debug'\r\n\
             Remove-Item Env:LARP_FRAME_RATE\r\n\
             del Env:\\LARP_DS_TRIGGERS\r\n\
             Remove-Item -Path Env:OPTISCALER_*\r\n",
            custom_cache.display(),
            custom_data.display()
        ),
    );

    let plan = build_direct_larp_launch_plan(sb.path(), ConsoleProfile::SeriesX)
        .expect("build plan with overrides");
    assert_eq!(plan.cache_dir, custom_cache);
    assert_eq!(plan.data_dir, custom_data);
    let get_env = |key: &str| -> Option<&str> {
        plan.env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get_env("DARNER_RR"), Some("1"));
    assert_eq!(get_env("RUST_LOG"), Some("debug"));
    assert_eq!(get_env("LARP_FRAME_RATE"), None);
    assert_eq!(get_env("LARP_DS_TRIGGERS"), None);
    assert!(plan.env_remove.iter().any(|k| k.eq_ignore_ascii_case("LARP_FRAME_RATE")));
    assert!(plan.env_remove.iter().any(|k| k.eq_ignore_ascii_case("LARP_DS_TRIGGERS")));
    assert!(plan.env_remove_patterns.iter().any(|p| p.eq_ignore_ascii_case("OPTISCALER_*")));
}

#[test]
fn build_direct_larp_launch_plan_matches_launch_ps1_for_series_x_and_s() {
    let sb = TestSandbox::new("direct_launch_plan");
    let game_dir = sb.path().join("Game Root With Spaces");
    fs::create_dir_all(&game_dir).unwrap();
    let title_exe = game_dir.join("game_scarlett_master.exe");
    fs::write(&title_exe, "stub").unwrap();

    sb.write(r"bin\larp.exe", "stub");
    sb.write("game-dir.txt", &format!("{}\r\n", game_dir.display()));
    sb.write(
        "options.ini",
        "; Test options\r\nframe_rate = 120\r\nstream_budget = 4096\r\nfsr_fg_version = 3.1\r\nold_unknown_key = foo\r\n",
    );
    sb.write(
        "user.ps1",
        "$env:LARP_PACK_COPIES = '1'\r\n$env:LARP_ALIAS_SHARE = '1'\r\n$env:LARP_AUTO_FPS = '0'\r\n$env:LARP_PROMPTS = 'ps5'\r\n",
    );

    // Series X plan
    let plan_x = build_direct_larp_launch_plan(sb.path(), ConsoleProfile::SeriesX)
        .expect("build Series X plan");
    assert_eq!(plan_x.exe_path, sb.path().join(r"bin\larp.exe"));
    assert_eq!(plan_x.work_dir, sb.path());
    assert_eq!(plan_x.creation_flags, CREATE_NO_WINDOW);
    assert!(plan_x.clear_larp_env_prefix);
    assert_eq!(
        plan_x.args,
        vec![
            "run".to_string(),
            title_exe.to_string_lossy().into_owned(),
            "--execute".to_string(),
            "--stream-budget".to_string(),
            "4096".to_string(),
            "--".to_string(),
            "-skipToIIS".to_string(),
        ]
    );
    let get_env = |plan: &living_prism::runner::DirectLaunchPlan, key: &str| -> Option<String> {
        plan.env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(get_env(&plan_x, "LARP_CACHE_DIR"), Some(sb.path().join("cache").to_string_lossy().into_owned()));
    assert_eq!(get_env(&plan_x, "LARP_DATA_DIR"), Some(sb.path().join("data").to_string_lossy().into_owned()));
    assert_eq!(get_env(&plan_x, "LARP_DLSS_PATH"), Some(sb.path().join(r"bin\dlss").to_string_lossy().into_owned()));
    assert_eq!(get_env(&plan_x, "LARP_FSR_PATH"), Some(sb.path().join(r"bin\fsr").to_string_lossy().into_owned()));
    assert_eq!(get_env(&plan_x, "LARP_DS_TRIGGERS").as_deref(), Some("1"));
    assert_eq!(get_env(&plan_x, "LARP_FRAME_RATE").as_deref(), Some("120"));
    assert_eq!(get_env(&plan_x, "LARP_FSR_FG_VERSION").as_deref(), Some("3.1"));
    // user.ps1 overrides default LARP_PROMPTS=auto and adds AMD locks
    assert_eq!(get_env(&plan_x, "LARP_PROMPTS").as_deref(), Some("ps5"));
    assert_eq!(get_env(&plan_x, "LARP_PACK_COPIES").as_deref(), Some("1"));
    assert_eq!(get_env(&plan_x, "LARP_ALIAS_SHARE").as_deref(), Some("1"));
    assert_eq!(get_env(&plan_x, "LARP_AUTO_FPS").as_deref(), Some("0"));

    // Series S plan includes `--console series-s`
    let plan_s = build_direct_larp_launch_plan(sb.path(), ConsoleProfile::SeriesS)
        .expect("build Series S plan");
    assert_eq!(
        plan_s.args,
        vec![
            "run".to_string(),
            title_exe.to_string_lossy().into_owned(),
            "--execute".to_string(),
            "--console".to_string(),
            "series-s".to_string(),
            "--stream-budget".to_string(),
            "4096".to_string(),
            "--".to_string(),
            "-skipToIIS".to_string(),
        ]
    );

    // options.ini validation rejects bad values cleanly
    assert!(parse_options_ini("frame_rate = 999").is_err());
    assert!(parse_options_ini("stream_budget = 0").is_err());
    assert!(parse_options_ini("fsr_fg_version = bad").is_err());

    // Log merge appends play.log.err into play.log and deletes play.log.err
    let log = sb.write(r"logs\play.log", "stdout line\r\n");
    let err = sb.write(r"logs\play.log.err", "stderr line\r\n");
    finalize_game_logs(&log, &err);
    assert!(!err.exists());
    assert_eq!(fs::read_to_string(&log).unwrap(), "stdout line\r\nstderr line\r\n");
}

// ============================================================================
// 13. LivingPrism v2.0 — Dual Workspace Layout (`Portable` vs `ManagedLocalAppData`)
// ============================================================================

#[test]
fn dual_workspace_supports_portable_and_managed_localappdata_layouts() {
    // (a) Portable layout with legacy bin\larp.exe AND upgraded bin\LivingPrismEngine.exe
    let sb_port = TestSandbox::new("ws_portable");
    sb_port.write(r"bin\larp.exe", "legacy");
    let ws1 = WorkspacePaths::from_root(sb_port.path());
    assert_eq!(ws1.mode, WorkspaceMode::Portable);
    assert_eq!(ws1.runtime_dir, sb_port.path().join("bin"));
    assert_eq!(ws1.engine_exe(), Some(sb_port.path().join(r"bin\larp.exe")));

    sb_port.write(r"bin\LivingPrismEngine.exe", "v2_engine");
    assert_eq!(
        ws1.engine_exe(),
        Some(sb_port.path().join(r"bin\LivingPrismEngine.exe")),
        "LivingPrismEngine.exe must take precedence over legacy larp.exe"
    );

    // (b) Managed %LOCALAPPDATA%\LivingPrism layout (`runtime\` + `config.json`)
    let sb_mgr = TestSandbox::new("ws_managed");
    let game_dir = sb_mgr.path().join("ReadOnlyGame");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("game_scarlett_master.exe"), "stub").unwrap();
    sb_mgr.write(r"runtime\LivingPrismEngine.exe", "engine");
    sb_mgr.write(r"runtime\D3D12\D3D12Core.dll", "MZ_sdk");
    // Only 2/3 FSR DLLs must report incomplete until all 3 official FidelityFX v2.4.0 DLLs exist.
    sb_mgr.write(r"runtime\fsr\amd_fidelityfx_loader_dx12.dll", "fsr_loader");
    sb_mgr.write(r"runtime\fsr\amd_fidelityfx_upscaler_dx12.dll", "fsr_upscaler");
    assert!(
        !inspect_health(sb_mgr.path()).has_fsr_runtime,
        "2/3 FSR DLLs must not be marked complete"
    );
    sb_mgr.write(
        r"runtime\fsr\amd_fidelityfx_framegeneration_dx12.dll",
        "fsr_fg",
    );
    sb_mgr.write(r"runtime\shader-replace\001.cso", "cso");
    sb_mgr.write(r"runtime\d3d12.dll", "proxy");
    sb_mgr.write(r"runtime\OptiScaler.ini", "[Spoofing]\r\nDxgi = false\r\n");
    write_game_dir(sb_mgr.path(), &game_dir).unwrap();

    // Remove game-dir.txt to prove config.json fallback works cleanly in Managed mode.
    assert!(sb_mgr.path().join("config.json").is_file());
    let _ = fs::remove_file(sb_mgr.path().join("game-dir.txt"));
    assert_eq!(read_game_dir(sb_mgr.path()), Some(game_dir.clone()));

    let ws_mgr = WorkspacePaths::from_root(sb_mgr.path());
    assert_eq!(ws_mgr.mode, WorkspaceMode::ManagedLocalAppData);
    assert_eq!(ws_mgr.runtime_dir, sb_mgr.path().join("runtime"));
    assert_eq!(ws_mgr.optiscaler_ini(), sb_mgr.path().join(r"runtime\OptiScaler.ini"));

    let health = inspect_health(sb_mgr.path());
    assert_eq!(health.workspace_mode, WorkspaceMode::ManagedLocalAppData);
    assert!(health.has_engine);
    assert!(health.has_agility_sdk);
    assert!(health.has_fsr_runtime);
    assert!(!health.has_dlss_runtime);
    assert!(!health.has_dlss_complete);
    assert!(health.missing_required_runtimes(GpuVendor::Amd).is_empty());
    assert_eq!(
        health.missing_required_runtimes(GpuVendor::Nvidia),
        vec!["DLSS"]
    );
    assert!(health.has_shaders);
    assert!(health.game_dir_valid);
    assert!(health.can_launch());

    // Partial DLSS (nvngx_dlss.dll only) satisfies has_dlss_runtime, while all 3 satisfy has_dlss_complete.
    sb_mgr.write(r"runtime\dlss\nvngx_dlss.dll", "dlss_sr");
    let h_dlss_partial = inspect_health(sb_mgr.path());
    assert!(h_dlss_partial.has_dlss_runtime);
    assert!(!h_dlss_partial.has_dlss_complete);
    assert_eq!(
        h_dlss_partial.missing_required_runtimes(GpuVendor::Nvidia),
        vec!["DLSS"]
    );
    sb_mgr.write(r"runtime\dlss\nvngx_dlssd.dll", "dlss_rr");
    sb_mgr.write(r"runtime\dlss\nvngx_dlssg.dll", "dlss_fg");
    let h_dlss_full = inspect_health(sb_mgr.path());
    assert!(h_dlss_full.has_dlss_complete);
    assert!(h_dlss_full.missing_required_runtimes(GpuVendor::Nvidia).is_empty());

    let amdnr = inspect_amdnr(sb_mgr.path());
    assert!(amdnr.is_installed());
    assert!(amdnr.dxgi_spoofing_safe);

    let plan = build_direct_larp_launch_plan(sb_mgr.path(), ConsoleProfile::SeriesX).unwrap();
    assert_eq!(plan.exe_path, sb_mgr.path().join(r"runtime\LivingPrismEngine.exe"));
    let get_env = |key: &str| -> Option<String> {
        plan.env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        get_env("LARP_FSR_PATH"),
        Some(sb_mgr.path().join(r"runtime\fsr").to_string_lossy().into_owned())
    );
    assert_eq!(
        get_env("LARP_DLSS_PATH"),
        Some(sb_mgr.path().join(r"runtime\dlss").to_string_lossy().into_owned())
    );
}

// ============================================================================
// 14. LivingPrism v2.0 — Verified Hardware Profiles (`RX 9070 XT · 9800X3D` + more)
// ============================================================================

#[test]
fn verified_profile_rx_9070_xt_and_9800x3d_emits_exact_owner_verified_settings() {
    let mut specs = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 65_536,
        hz: 360,
        free_disk_mb: 250_000,
        is_x3d: true,
    });
    specs.cpu.brand = "AMD Ryzen 7 9800X3D 8-Core Processor".to_string();

    let absent = amdnr_absent_status();
    let rec = recommend(&specs, Preset::Balanced, &absent);
    assert_eq!(
        rec.verified_profile_en.as_deref(),
        Some("Verified Profile: RX 9070 XT · 9800X3D")
    );
    assert!(rec.verified_profile_ar.is_some());

    let get_ini = |sec: &str, key: &str| -> Option<&str> {
        rec.settings_ini
            .iter()
            .rev()
            .find(|(s, k, _)| s.eq_ignore_ascii_case(sec) && k.eq_ignore_ascii_case(key))
            .map(|(_, _, v)| v.as_str())
    };
    let get_ps1 = |key: &str| -> Option<&str> {
        rec.user_ps1_vars
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    };

    assert_eq!(get_ini("picture", "resolution"), Some("1920x1080"));
    assert_eq!(get_ini("picture", "upscaler"), Some("fsr"));
    assert_eq!(get_ini("picture", "upscaler_mode"), Some("ultra quality"));
    assert_eq!(get_ini("picture", "frame_rate"), Some("120"));
    assert_eq!(get_ini("picture", "motion_blur"), Some("off"));
    assert_eq!(get_ini("picture", "film_grain"), Some("off"));
    assert_eq!(get_ini("picture", "lens_flares"), Some("off"));
    assert_eq!(get_ini("untested", "global_illumination_quality"), Some("high"));
    assert_eq!(get_ini("untested", "lighting_quality"), Some("high"));
    assert_eq!(get_ini("untested", "reflection_quality"), Some("high"));
    assert_eq!(get_ini("untested", "directional_shadow_quality"), Some("high"));
    assert_eq!(get_ini("untested", "bvh_quality"), Some("high"));
    assert_eq!(get_ini("untested", "water_quality"), Some("high"));
    assert_eq!(get_ini("untested", "decal_quality"), Some("high"));
    assert_eq!(get_ini("untested", "volumetrics_quality"), Some("medium"));
    assert_eq!(get_ini("untested", "particle_quality"), Some("medium"));
    assert_eq!(get_ini("untested", "fur_display_quality"), Some("medium"));
    assert_eq!(get_ini("untested", "vrs_enabled"), Some("off"));

    assert_eq!(get_ps1("LARP_KEPT_MIPS_MB"), Some("256"));
    assert_eq!(get_ps1("LARP_ALIAS_SHARE"), Some("0"));
    assert_eq!(get_ps1("LARP_PACK_COPIES"), None);
    assert_eq!(get_ps1("LARP_DSTORAGE_STAGING_MB"), Some("64"));
    assert_eq!(get_ps1("LARP_AUTO_FPS"), Some("0"));

    // Verify additional GPU tier profiles carry clean badges.
    let rtx5070ti = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2C05,
        gpu_name: "NVIDIA GeForce RTX 5070 Ti",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 240,
        free_disk_mb: 150_000,
        is_x3d: false,
    });
    assert_eq!(
        recommend(&rtx5070ti, Preset::Balanced, &absent).verified_profile_en.as_deref(),
        Some("Verified Profile: RTX 5070 Ti")
    );

    let handheld = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x150E,
        gpu_name: "AMD Radeon 890M Graphics",
        vram_mb: 8_192,
        ram_total_mb: 24_576,
        hz: 120,
        free_disk_mb: 120_000,
        is_x3d: false,
    });
    assert_eq!(
        recommend(&handheld, Preset::Balanced, &absent).verified_profile_en.as_deref(),
        Some("Verified Profile: RDNA 3.5 Handheld")
    );
}

// ============================================================================
// 15. LivingPrism v2.0 — v4.8 Engine Switches & `AVPK` Offline Arabic Pack Header
// ============================================================================

#[test]
fn engine_experience_switches_and_avpk_arabic_pack_header_parsing() {
    let sb = TestSandbox::new("v48_switches_avpk");

    // Default when user.ps1 does not exist: Custom Loading Screen is enabled.
    let def = inspect_engine_tweaks(sb.path());
    assert!(def.custom_loading_screen);

    // Stale theme disable overrides inside the LivingPrism managed block must be cleared automatically
    // so the LivingPrism Matte Charcoal & Warm Gold theme stays locked 100% ON.
    sb.write(
        "user.ps1",
        &format!(
            "{PS1_BLOCK_START}\r\n\
             $env:LARP_UI_THEME = '0'\r\n\
             $env:LARP_DARK_TITLE = '0'\r\n\
             $env:LARP_PACK_COPIES = '1'\r\n\
             {PS1_BLOCK_END}\r\n"
        ),
    );

    assert!(!toggle_custom_loading_screen(sb.path()).unwrap());
    assert!(!inspect_engine_tweaks(sb.path()).custom_loading_screen);
    let ps1_mid = fs::read_to_string(sb.path().join("user.ps1")).unwrap();
    assert_eq!(
        read_ps1_env_value(&ps1_mid, "LARP_UI_THEME"),
        None,
        "stale managed LARP_UI_THEME='0' must be cleared automatically"
    );
    assert_eq!(
        read_ps1_env_value(&ps1_mid, "LARP_DARK_TITLE"),
        None,
        "stale managed LARP_DARK_TITLE='0' must be cleared automatically"
    );
    assert_eq!(
        read_ps1_env_value(&ps1_mid, "LARP_PACK_COPIES").as_deref(),
        Some("1"),
        "toggling custom loading screen must preserve unrelated managed vars"
    );

    // Preset apply must preserve user-toggled LARP_CUSTOM_LOADING in user.ps1, and vice versa!
    let specs = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 65_536,
        hz: 120,
        free_disk_mb: 100_000,
        is_x3d: true,
    });
    let rec = recommend(&specs, Preset::Balanced, &amdnr_absent_status());
    apply_recommendation(sb.path(), &rec, &amdnr_absent_status()).unwrap();
    let after_preset = inspect_engine_tweaks(sb.path());
    assert!(
        !after_preset.custom_loading_screen,
        "preset apply must preserve LARP_CUSTOM_LOADING"
    );

    assert!(toggle_custom_loading_screen(sb.path()).unwrap());
    assert!(inspect_engine_tweaks(sb.path()).custom_loading_screen);
    let ps1_text = fs::read_to_string(sb.path().join("user.ps1")).unwrap();
    assert_eq!(
        read_ps1_env_value(&ps1_text, "LARP_CUSTOM_LOADING").as_deref(),
        Some("1")
    );
    assert_eq!(
        read_ps1_env_value(&ps1_text, "LARP_PACK_COPIES"),
        None,
        "LARP_PACK_COPIES stays omitted so engine packs_on auto-enables on native AMD"
    );
    assert_eq!(
        read_ps1_env_value(&ps1_text, "LARP_ALIAS_SHARE").as_deref(),
        Some("0"),
        "toggling custom loading screen must preserve LARP_ALIAS_SHARE"
    );

    // AVPK missing
    let mods_dir = sb.path().join("mods");
    let missing = inspect_arabic_pack(&mods_dir);
    assert!(!missing.present);

    // AVPK v1 truncated (< 24 bytes) must be rejected
    let mut hdr_v1_short = Vec::new();
    hdr_v1_short.extend_from_slice(b"AVPK");
    hdr_v1_short.extend_from_slice(&1u32.to_le_bytes());
    hdr_v1_short.extend_from_slice(&187_478u32.to_le_bytes());
    hdr_v1_short.extend_from_slice(&1_827u32.to_le_bytes());
    sb.write_bytes(r"mods\ArabicVice\arabic_pack.bin", &hdr_v1_short);
    assert!(!inspect_arabic_pack(&mods_dir).present, "truncated AVPK v1 (<24 bytes) rejected");

    // AVPK v1 valid (>= 24 bytes)
    let mut hdr_v1 = hdr_v1_short;
    hdr_v1.resize(24, 0);
    sb.write_bytes(r"mods\ArabicVice\arabic_pack.bin", &hdr_v1);
    let p1 = inspect_arabic_pack(&mods_dir);
    assert!(p1.present);
    assert_eq!(p1.version, 1);
    assert_eq!(p1.label_count, 187_478);
    assert_eq!(p1.subtitle_count, 1_827);
    assert!(p1.badge(false).contains("AVPK v1 · By LivingPrism"));

    // AVPK v2 truncated (< 0x70 bytes) must be rejected
    let mut hdr_v2 = Vec::new();
    hdr_v2.extend_from_slice(b"AVPK");
    hdr_v2.extend_from_slice(&2u32.to_le_bytes());
    hdr_v2.extend_from_slice(&3u32.to_le_bytes());
    hdr_v2.extend_from_slice(&0u32.to_le_bytes());
    hdr_v2.extend_from_slice(&352_129u32.to_le_bytes());
    hdr_v2.extend_from_slice(&1_827u32.to_le_bytes());
    sb.write_bytes(r"mods\ArabicVice\arabic_pack.bin", &hdr_v2);
    assert!(!inspect_arabic_pack(&mods_dir).present, "truncated AVPK v2 (<0x70 bytes) rejected");

    // AVPK v2 valid (>= 0x70 bytes)
    hdr_v2.resize(0x70, 0);
    sb.write_bytes(r"mods\ArabicVice\arabic_pack.bin", &hdr_v2);
    let p2 = inspect_arabic_pack(&mods_dir);
    assert!(p2.present);
    assert_eq!(p2.version, 2);
    assert_eq!(p2.label_count, 352_129);
    assert_eq!(p2.subtitle_count, 1_827);
    assert_eq!(p2.badge(false), "AVPK v2 · By LivingPrism · 353,956 entries");
    assert!(p2.badge(true).contains("AVPK v2") && p2.badge(true).contains("353,956"));

    // Unknown AVPK version (e.g. v3) rejected safely
    let mut hdr_v3 = vec![0u8; 0x80];
    hdr_v3[0..4].copy_from_slice(b"AVPK");
    hdr_v3[4..8].copy_from_slice(&3u32.to_le_bytes());
    sb.write_bytes(r"mods\ArabicVice\arabic_pack.bin", &hdr_v3);
    assert!(!inspect_arabic_pack(&mods_dir).present);

    // Corrupt magic rejected safely
    sb.write_bytes(r"mods\ArabicVice\arabic_pack.bin", &[b'N'; 0x80]);
    assert!(!inspect_arabic_pack(&mods_dir).present);
}

// ============================================================================
// 16. LivingPrism v2.0 — Pure-Rust ZIP + RFC 1951 DEFLATE (Fixed & Dynamic),
//     HTTPS URL Guard, and Official AMDNR Folder Importer
// ============================================================================

fn build_single_entry_zip(entry_name: &str, method: u16, comp: &[u8], raw: &[u8], crc_override: Option<u32>) -> Vec<u8> {
    let name_bytes = entry_name.as_bytes();
    let crc = crc_override.unwrap_or_else(|| crc32(raw));
    let mut z = Vec::new();

    // Local File Header
    let lfh_off = z.len() as u32;
    z.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
    z.extend_from_slice(&20u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&method.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&crc.to_le_bytes());
    z.extend_from_slice(&(comp.len() as u32).to_le_bytes());
    z.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    z.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(name_bytes);
    z.extend_from_slice(comp);

    // Central Directory Header
    let cd_off = z.len() as u32;
    z.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
    z.extend_from_slice(&20u16.to_le_bytes());
    z.extend_from_slice(&20u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&method.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&crc.to_le_bytes());
    z.extend_from_slice(&(comp.len() as u32).to_le_bytes());
    z.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    z.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u32.to_le_bytes());
    z.extend_from_slice(&lfh_off.to_le_bytes());
    z.extend_from_slice(name_bytes);
    let cd_size = (z.len() as u32) - cd_off;

    // End of Central Directory
    z.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&1u16.to_le_bytes());
    z.extend_from_slice(&1u16.to_le_bytes());
    z.extend_from_slice(&cd_size.to_le_bytes());
    z.extend_from_slice(&cd_off.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z
}

#[test]
fn runtime_downloader_https_parser_crc32_zip_deflate_and_agility_sdk_extract() {
    // 1. HTTPS URL validation (strict HTTPS-only)
    assert!(parse_https_url("http://www.nuget.org/pkg").is_err());
    assert!(parse_https_url("https://").is_err());
    assert!(parse_https_url("https://user@host/path").is_err());
    let parsed = parse_https_url("https://www.nuget.org/api/v2/package/Microsoft.Direct3D.D3D12/1.620.2").unwrap();
    assert_eq!(parsed.host, "www.nuget.org");
    assert_eq!(parsed.port, 443);
    assert_eq!(parsed.path_and_query, "/api/v2/package/Microsoft.Direct3D.D3D12/1.620.2");
    assert_eq!(
        extract_github_html_url(r#"{"tag_name":"v1.0","html_url":"https://github.com/3zwr1/AMDNR/releases/tag/v1.0"}"#).as_deref(),
        Some("https://github.com/3zwr1/AMDNR/releases/tag/v1.0")
    );
    assert_eq!(
        extract_github_html_url(r#"{"html_url":"https://github.com/3zwr1/AMDNR/releases"}"#).as_deref(),
        Some("https://github.com/3zwr1/AMDNR/releases")
    );
    assert_eq!(
        extract_github_html_url(r#"{"html_url":"https://github.com/3zwr1/AMDNR/releases.evil.com/x"}"#),
        None,
        "boundary bypass URL must be rejected"
    );
    assert_eq!(
        extract_github_html_url(r#"{"html_url":"https://github.com/3zwr1/AMDNR/releases/tag/v1 bad"}"#),
        None,
        "whitespace in URL must be rejected"
    );
    assert_eq!(
        extract_github_html_url("{\"html_url\":\"https://github.com/3zwr1/AMDNR/releases/tag/v1\\evil\"}"),
        None,
        "backslash in URL must be rejected"
    );
    assert_eq!(
        extract_github_html_url(r#"{"html_url":"https://evil.example/fake"}"#),
        None
    );

    // 2. Standard CRC-32 check vector
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

    // 3. Method 0 (Stored) ZIP extraction + PE MZ verification
    let sb = TestSandbox::new("agility_zip");
    let mut pe_stored = b"MZ".to_vec();
    pe_stored.resize(256, 0xAB);
    let zip_stored = build_single_entry_zip(AGILITY_SDK_ZIP_ENTRY, 0, &pe_stored, &pe_stored, None);
    let out_stored = install_agility_sdk_from_zip_bytes(&sb.path().join("runtime_s"), &zip_stored).unwrap();
    assert_eq!(fs::read(&out_stored).unwrap(), pe_stored);

    // 4. Method 8 (Real .NET DeflateStream Fixed-Huffman BTYPE=1)
    let mut raw_fixed = String::from("MZ");
    for _ in 0..16 {
        raw_fixed.push_str("LIVINGPRISM_AGILITY_SDK_TEST_PE_HEADER_16202_");
    }
    for _ in 0..8 {
        raw_fixed.push_str("ABCD1234EFGH5678");
    }
    let comp_fixed: &[u8] = &[
        0xF3, 0x8D, 0xF2, 0xF1, 0x0C, 0xF3, 0xF4, 0x73, 0x0F, 0x08, 0xF2, 0x0C, 0xF6, 0x8D, 0x77,
        0x74, 0xF7, 0xF4, 0xF1, 0x0C, 0x89, 0x8C, 0x0F, 0x76, 0xF1, 0x8E, 0x0F, 0x71, 0x0D, 0x0E,
        0x89, 0x0F, 0x70, 0x8D, 0xF7, 0x70, 0x75, 0x74, 0x71, 0x0D, 0x8A, 0x37, 0x34, 0x33, 0x32,
        0x30, 0x8A, 0x1F, 0x55, 0x3C, 0xAA, 0x78, 0x90, 0x2B, 0x76, 0x74, 0x72, 0x76, 0x31, 0x34,
        0x32, 0x36, 0x71, 0x75, 0x73, 0xF7, 0x30, 0x35, 0x33, 0xB7, 0xA0, 0x37, 0x1F, 0x00,
    ];
    let zip_fixed = build_single_entry_zip(AGILITY_SDK_ZIP_ENTRY, 8, comp_fixed, raw_fixed.as_bytes(), None);
    let out_fixed = install_agility_sdk_from_zip_bytes(&sb.path().join("runtime_f"), &zip_fixed).unwrap();
    assert_eq!(fs::read(&out_fixed).unwrap(), raw_fixed.as_bytes());

    // 5. Method 8 (Real .NET DeflateStream Dynamic-Huffman BTYPE=2 — exact NuGet compression format!)
    let mut raw_dyn = String::from("MZ");
    for i in 0..40u32 {
        let ch_u = (b'A' + (i % 26) as u8) as char;
        let ch_l = (b'a' + ((i * 3) % 26) as u8) as char;
        raw_dyn.push_str(&format!(
            "Section_{i:02}: LivingPrism-D3D12Core-1.620.2 [alpha={},beta={ch_u},gamma={ch_l}]\n",
            (i * 7) % 97
        ));
    }
    let comp_dyn: &[u8] = &[
        0x8D, 0xD5, 0x49, 0x4E, 0xC3, 0x40, 0x14, 0x45, 0xD1, 0x39, 0xAB, 0xC8, 0x02, 0x20, 0x72,
        0xD5, 0x77, 0xB9, 0x6C, 0xA4, 0x0C, 0x80, 0xD0, 0x13, 0xFA, 0x1E, 0x21, 0xE4, 0x04, 0x93,
        0x18, 0x48, 0x43, 0x12, 0xDA, 0xD5, 0x33, 0xA8, 0x27, 0xF2, 0x25, 0x54, 0xD2, 0xDB, 0xC0,
        0x19, 0x5D, 0xE9, 0x76, 0x6E, 0xCF, 0xAA, 0xDE, 0xBC, 0x1E, 0x8F, 0x1E, 0x92, 0x64, 0xB5,
        0x71, 0x50, 0x7F, 0xD4, 0xA3, 0xFE, 0xF1, 0xB4, 0x9E, 0x0D, 0x57, 0xDA, 0xD2, 0x36, 0x76,
        0x63, 0x3C, 0xAD, 0x56, 0x4C, 0x33, 0xB3, 0x49, 0xD3, 0x36, 0xEE, 0xCA, 0xD7, 0xC9, 0xA0,
        0x6C, 0x25, 0xCB, 0xDD, 0x6A, 0x5E, 0xB6, 0xD6, 0x96, 0xFB, 0xE5, 0x70, 0x58, 0xB6, 0xCA,
        0xFB, 0xA5, 0x3F, 0xC2, 0x90, 0x84, 0x0F, 0xC4, 0x3A, 0x88, 0x47, 0x45, 0x58, 0x92, 0x30,
        0x69, 0x30, 0x36, 0x60, 0xF4, 0x95, 0x21, 0xA4, 0x61, 0x4D, 0x30, 0xDA, 0x30, 0x9E, 0x95,
        0x91, 0xB2, 0x46, 0x1E, 0x8C, 0x4D, 0x18, 0x43, 0x65, 0x38, 0xD2, 0x10, 0x17, 0x8C, 0x2D,
        0x18, 0x13, 0x65, 0x64, 0xA4, 0x91, 0xDA, 0x60, 0x6C, 0xC3, 0x98, 0x29, 0xC3, 0xB3, 0x46,
        0x11, 0x8C, 0x1D, 0x18, 0x1F, 0xCA, 0xC8, 0x49, 0xC3, 0x65, 0xC1, 0xD8, 0x85, 0xF1, 0xAD,
        0x8C, 0x82, 0x34, 0x32, 0x09, 0xC6, 0x1E, 0x8C, 0xEE, 0xC2, 0x30, 0x6C, 0xA5, 0x1E, 0x99,
        0xEE, 0xC3, 0xA8, 0x94, 0x41, 0x67, 0x8A, 0x4E, 0x0F, 0x60, 0x0C, 0x94, 0xC1, 0x76, 0x9A,
        0xA3, 0xD3, 0x0E, 0x8C, 0x17, 0x65, 0xB0, 0x9D, 0x16, 0xE8, 0xF4, 0x10, 0xC6, 0x48, 0x19,
        0x6C, 0xA7, 0x20, 0x8E, 0x40, 0xBC, 0x29, 0x82, 0xCD, 0x14, 0xA5, 0x1F, 0x83, 0x98, 0x2B,
        0x82, 0xAD, 0xD4, 0xA0, 0xF4, 0x13, 0x18, 0x9F, 0xCA, 0x60, 0x2B, 0xB5, 0x28, 0xFD, 0x14,
        0xC6, 0x8F, 0x32, 0xD8, 0x4A, 0x2D, 0x4A, 0x3F, 0x83, 0xD1, 0x53, 0x06, 0x5B, 0xA9, 0xA0,
        0xF4, 0x73, 0x18, 0x4F, 0x0B, 0xC3, 0xB2, 0x95, 0xA6, 0x28, 0xFD, 0x02, 0x46, 0xAD, 0x0C,
        0xB6, 0x52, 0x87, 0xD2, 0x2F, 0x61, 0xBC, 0x2A, 0x83, 0xAD, 0xD4, 0xA1, 0xF4, 0x2B, 0x18,
        0x63, 0x65, 0xB0, 0x95, 0x66, 0x28, 0xFD, 0x1A, 0xC6, 0x54, 0x19, 0x6C, 0xA5, 0x1E, 0x99,
        0xDE, 0xC0, 0x78, 0x57, 0x06, 0x9B, 0xA9, 0x47, 0xA7, 0xB7, 0x30, 0xBE, 0x94, 0xC1, 0x76,
        0x9A, 0xBB, 0xE8, 0xE4, 0x2C, 0xDB, 0x69, 0x61, 0xA3, 0x97, 0xB3, 0x74, 0xA7, 0xD1, 0xC9,
        0x59, 0x36, 0xD3, 0x22, 0xFA, 0x38, 0x61, 0x2B, 0x35, 0x59, 0xF4, 0x71, 0xC2, 0x56, 0x6A,
        0x25, 0xFA, 0x38, 0x61, 0x2B, 0x95, 0x24, 0xFA, 0x38, 0x61, 0x2B, 0x15, 0x1F, 0x7D, 0x9C,
        0xB0, 0x95, 0xA6, 0x69, 0xF4, 0x71, 0xC2, 0x56, 0xEA, 0x4C, 0xF4, 0x71, 0xC2, 0x56, 0xEA,
        0xF2, 0xE8, 0xE3, 0x84, 0xAD, 0x34, 0x73, 0xD1, 0xC7, 0x09, 0x5B, 0xA9, 0xB7, 0xD1, 0xC7,
        0x09, 0x9B, 0xA9, 0x2F, 0xFE, 0x3D, 0xEE, 0x17,
    ];
    let inflated = inflate_raw(comp_dyn, raw_dyn.len()).expect("inflate dynamic Huffman");
    assert_eq!(inflated, raw_dyn.as_bytes());
    let zip_dyn = build_single_entry_zip(AGILITY_SDK_ZIP_ENTRY, 8, comp_dyn, raw_dyn.as_bytes(), None);
    let out_dyn = install_agility_sdk_from_zip_bytes(&sb.path().join("runtime_d"), &zip_dyn).unwrap();
    assert_eq!(fs::read(&out_dyn).unwrap(), raw_dyn.as_bytes());

    // 6. Security rejections: CRC mismatch, non-PE payload, and path traversal
    let bad_crc = build_single_entry_zip(AGILITY_SDK_ZIP_ENTRY, 0, &pe_stored, &pe_stored, Some(0xDEAD_BEEF));
    assert!(install_agility_sdk_from_zip_bytes(&sb.path().join("runtime_bad"), &bad_crc).is_err());

    let non_pe = vec![0x00u8; 128];
    let zip_non_pe = build_single_entry_zip(AGILITY_SDK_ZIP_ENTRY, 0, &non_pe, &non_pe, None);
    assert!(install_agility_sdk_from_zip_bytes(&sb.path().join("runtime_nonpe"), &zip_non_pe).is_err());

    let trav = build_single_entry_zip("../evil/D3D12Core.dll", 0, &pe_stored, &pe_stored, None);
    assert!(extract_zip_entry(&trav, "../evil/D3D12Core.dll").is_err());

    // Stored ZIP (method=0) with comp_size != uncomp_size must fail strictly before copy.
    let mut bad_stored = build_single_entry_zip(AGILITY_SDK_ZIP_ENTRY, 0, &pe_stored, &[0u8; 512], None);
    // Still valid EOCD/CD bounds, comp_size=256 != uncomp_size=512
    assert!(extract_zip_entry(&bad_stored, AGILITY_SDK_ZIP_ENTRY).is_err());
    bad_stored.clear();
}

#[test]
fn amdnr_local_folder_importer_copies_only_recognized_files_and_locks_dxgi_false() {
    let sb = TestSandbox::new("amdnr_import");
    let src = sb.path().join("amdnr_pkg");
    let dst_ws = sb.path().join("workspace");
    fs::create_dir_all(src.join("OptiScaler")).unwrap();
    fs::create_dir_all(src.join(r"dlssnr-amd\aco\rdna3")).unwrap();
    fs::create_dir_all(src.join(r"dlssnr-amd\shaders\wilsjo2")).unwrap();
    fs::create_dir_all(src.join(r"AMDNR-Runtimes\mochizuki")).unwrap();
    fs::create_dir_all(src.join(r"AMDNR-NeuralHub-090\data\cache")).unwrap();
    // Create `runtime\` so WorkspacePaths::from_root resolves Managed (`runtime\`) layout.
    fs::create_dir_all(dst_ws.join("runtime")).unwrap();
    fs::write(src.join("d3d12.dll"), "PROXY_DLL").unwrap();
    fs::write(src.join("OptiScaler.ini"), "[Spoofing]\r\nDxgi = true\r\n").unwrap();
    fs::write(src.join(r"OptiScaler\amd_fidelityfx_denoiser_dx12.dll"), "FSR_RR").unwrap();
    fs::write(src.join("MochizukiNrRuntime.dll"), "MOCHI").unwrap();
    fs::write(src.join("AMDNRFinalImageFlow.dll"), "FINAL_IMAGE").unwrap();
    fs::write(src.join(r"dlssnr-amd\CC_SILVER_AARDWOLD.bin"), "WEIGHTS").unwrap();
    fs::write(src.join(r"dlssnr-amd\aco\rdna3\d3d12_outer.nra"), "ACO").unwrap();
    fs::write(src.join(r"dlssnr-amd\shaders\wilsjo2\wilsjo2_os.spv"), "SPV").unwrap();
    fs::write(src.join(r"AMDNR-Runtimes\mochizuki\nr-profile.ini"), "[Mochi]\r\nMode=2\r\n").unwrap();
    fs::write(src.join(r"AMDNR-NeuralHub-090\neuralhub_host.dll"), "NH_HOST").unwrap();
    fs::write(src.join(r"AMDNR-NeuralHub-090\data\nvngx_dlssd.dll"), "DLSSD").unwrap();
    fs::write(src.join(r"AMDNR-NeuralHub-090\data\nvngx_dlssnr.dll"), "DLSSNR").unwrap();
    // Noise / backups / caches that MUST NEVER be imported
    fs::write(src.join("unrelated_junk.exe"), "IGNORE_ME").unwrap();
    fs::write(src.join("OptiScaler.log"), "LOG").unwrap();
    fs::write(src.join(r"AMDNR-NeuralHub-090\data\cache\rr-stale.bin"), "STALE").unwrap();

    let copied = import_amdnr_from_folder(&dst_ws, &src).expect("import AMDNR folder");
    assert_eq!(copied, 12);
    assert!(dst_ws.join(r"runtime\d3d12.dll").is_file());
    assert!(dst_ws.join(r"runtime\MochizukiNrRuntime.dll").is_file());
    assert!(dst_ws.join(r"runtime\AMDNRFinalImageFlow.dll").is_file());
    assert!(dst_ws.join(r"runtime\dlssnr-amd\CC_SILVER_AARDWOLD.bin").is_file());
    assert!(dst_ws.join(r"runtime\dlssnr-amd\aco\rdna3\d3d12_outer.nra").is_file());
    assert!(dst_ws.join(r"runtime\dlssnr-amd\shaders\wilsjo2\wilsjo2_os.spv").is_file());
    assert!(dst_ws.join(r"runtime\AMDNR-Runtimes\mochizuki\nr-profile.ini").is_file());
    assert!(dst_ws.join(r"runtime\AMDNR-NeuralHub-090\neuralhub_host.dll").is_file());
    assert!(dst_ws.join(r"runtime\AMDNR-NeuralHub-090\data\nvngx_dlssd.dll").is_file());
    assert!(dst_ws.join(r"runtime\AMDNR-NeuralHub-090\data\nvngx_dlssnr.dll").is_file());
    assert!(!dst_ws.join(r"runtime\unrelated_junk.exe").exists(), "unrelated files must never be copied");
    assert!(!dst_ws.join(r"runtime\OptiScaler.log").exists(), "logs must never be copied");
    assert!(!dst_ws.join(r"runtime\AMDNR-NeuralHub-090\data\cache\rr-stale.bin").exists(), "stale NeuralHub cache must never be copied");

    let imported_opti = fs::read_to_string(dst_ws.join(r"runtime\OptiScaler.ini")).unwrap();
    assert_eq!(
        read_ini_value(&imported_opti, "Spoofing", "Dxgi").as_deref(),
        Some("false"),
        "imported OptiScaler.ini MUST lock Dxgi = false"
    );
    let st = inspect_amdnr(&dst_ws);
    assert!(st.is_installed());
    assert!(st.has_fsr_rr);
    assert!(st.has_mochi_nr);
    assert!(!st.has_mochi_dll_only);
    assert!(st.has_dani_rr);
    assert!(!st.has_dani_partial);
    assert!(st.dxgi_spoofing_safe);
}

// ============================================================================
// 17. LivingPrism v2.0 — Safe Built-In Uninstaller (NEVER Touches Game/Saves!)
// ============================================================================

#[test]
fn safe_uninstaller_removes_only_managed_allowlist_and_never_touches_game_or_saves() {
    let sb = TestSandbox::new("safe_uninstall_managed");
    let managed = sb.path().join("LivingPrism");
    let game_dir = sb.path().join("ReadOnlyGameInstall");
    let shortcuts_dir = sb.path().join("FakeShortcuts");
    fs::create_dir_all(&game_dir).unwrap();
    fs::create_dir_all(&shortcuts_dir).unwrap();

    // Game files (MUST NEVER BE TOUCHED!)
    let game_exe = game_dir.join("game_scarlett_master.exe");
    fs::write(&game_exe, "SACRED_GAME_BINARY").unwrap();

    // Managed workspace files
    fs::create_dir_all(managed.join("runtime")).unwrap();
    fs::create_dir_all(managed.join("mods")).unwrap();
    fs::create_dir_all(managed.join("cache")).unwrap();
    fs::create_dir_all(managed.join("logs")).unwrap();
    fs::create_dir_all(managed.join(r"data\7952987A\saves")).unwrap();
    fs::write(managed.join(r"runtime\LivingPrismEngine.exe"), "engine").unwrap();
    fs::write(managed.join(r"mods\LivingVice.asi"), "mod").unwrap();
    fs::write(managed.join(r"cache\pipeline.bin"), "cache").unwrap();
    fs::write(managed.join(r"logs\play.log"), "log").unwrap();
    fs::write(managed.join("config.json"), "{\"version\":2}").unwrap();
    let save_file = managed.join(r"data\7952987A\saves\slot01.sav");
    let settings_file = managed.join(r"data\7952987A\settings.ini");
    fs::write(&save_file, "PLAYER_PROGRESS_100_HOURS").unwrap();
    fs::write(&settings_file, "[picture]\r\nupscaler = fsr\r\n").unwrap();
    fs::write(managed.join("game-dir.txt"), format!("{}\r\n", game_dir.display())).unwrap();
    let lp_exe = managed.join("LivingPrism.exe");
    fs::write(&lp_exe, "launcher").unwrap();

    // Mock LivingPrism.lnk shortcut + unrelated user shortcut (must NOT be removed!)
    let lp_lnk = shortcuts_dir.join("LivingPrism.lnk");
    let other_lnk = shortcuts_dir.join("OtherApp.lnk");
    fs::write(&lp_lnk, "shortcut").unwrap();
    fs::write(&other_lnk, "keep_me").unwrap();

    // Path prefix collision safety: `LivingPrismEvil` is NOT inside `LivingPrism`!
    assert!(!is_path_equal_or_child_ci(
        &sb.path().join(r"LivingPrismEvil\LivingPrism.exe"),
        &managed
    ));
    assert!(is_path_equal_or_child_ci(&lp_exe, &managed));

    let ws = WorkspacePaths::from_root(&managed);
    assert_eq!(ws.mode, WorkspaceMode::ManagedLocalAppData);

    // Exe outside managed root must NEVER be planned for self-delete.
    let outside_exe = sb.path().join("Outside").join("LivingPrism.exe");
    fs::create_dir_all(outside_exe.parent().unwrap()).unwrap();
    fs::write(&outside_exe, "outside").unwrap();
    let plan_outside = build_uninstall_plan(
        &ws,
        Some(&outside_exe),
        &managed,
        std::slice::from_ref(&lp_lnk),
    );
    assert!(plan_outside.self_delete_exe.is_none());

    // Exe inside managed root IS eligible for self-delete.
    let plan = build_uninstall_plan(
        &ws,
        Some(&lp_exe),
        &managed,
        &[lp_lnk.clone(), other_lnk.clone()],
    );
    assert_eq!(plan.self_delete_exe.as_deref(), Some(lp_exe.as_path()));
    assert!(!plan.dirs_to_remove.iter().any(|d| d == &managed.join("data")));
    assert!(!plan.dirs_to_remove.iter().any(|d| d == &game_dir));

    // Execute filesystem portion (`perform_live_os_ops = false` so host registry isn't mutated).
    let rep = execute_uninstall_plan(&plan, false).expect("execute safe uninstall plan");
    assert!(!rep.scheduled_self_delete);

    // Managed runtime/mods/cache/logs/config.json & LivingPrism.lnk removed:
    assert!(!managed.join("runtime").exists());
    assert!(!managed.join("mods").exists());
    assert!(!managed.join("cache").exists());
    assert!(!managed.join("logs").exists());
    assert!(!managed.join("config.json").exists());
    assert!(!lp_lnk.exists());

    // STRICT SAFETY PROOF: Game files, player saves, settings.ini, and unrelated shortcuts 100% INTACT!
    assert_eq!(fs::read_to_string(&game_exe).unwrap(), "SACRED_GAME_BINARY");
    assert_eq!(fs::read_to_string(&save_file).unwrap(), "PLAYER_PROGRESS_100_HOURS");
    assert_eq!(fs::read_to_string(&settings_file).unwrap(), "[picture]\r\nupscaler = fsr\r\n");
    assert_eq!(fs::read_to_string(&other_lnk).unwrap(), "keep_me");
}

#[test]
fn safe_uninstaller_portable_mode_never_deletes_portable_folder_or_binaries() {
    let sb = TestSandbox::new("safe_uninstall_portable");
    sb.write(r"bin\larp.exe", "engine");
    sb.write(r"mods\LivingVice.asi", "mod");
    sb.write(r"data\7952987A\saves\slot01.sav", "SAVE");
    let exe = sb.write("LivingPrism.exe", "launcher");

    let ws = WorkspacePaths::from_root(sb.path());
    assert_eq!(ws.mode, WorkspaceMode::Portable);

    let plan = build_uninstall_plan(&ws, Some(&exe), sb.path(), &[]);
    assert!(plan.dirs_to_remove.is_empty());
    assert!(plan.files_to_remove.is_empty());
    assert!(plan.self_delete_exe.is_none());

    execute_uninstall_plan(&plan, false).unwrap();
    assert!(sb.path().join(r"bin\larp.exe").is_file());
    assert!(sb.path().join(r"mods\LivingVice.asi").is_file());
    assert!(sb.path().join(r"data\7952987A\saves\slot01.sav").is_file());
    assert!(exe.is_file());
}

#[test]
fn safe_uninstaller_refuses_non_localappdata_runtime_folder_reparse_points_and_game_overlap() {
    let sb = TestSandbox::new("safe_uninstall_boundaries");

    // 1. A non-LocalAppData user directory that happens to contain `runtime\` MUST NOT be deleted!
    let user_project = sb.path().join("UserProject");
    let allowed_managed = sb.path().join("AllowedLocalAppData").join("LivingPrism");
    fs::create_dir_all(user_project.join("runtime")).unwrap();
    fs::create_dir_all(user_project.join("mods")).unwrap();
    fs::create_dir_all(&allowed_managed).unwrap();
    fs::write(user_project.join(r"runtime\important.dll"), "USER_WORK").unwrap();
    fs::write(user_project.join("config.json"), "{}").unwrap();

    let ws_user = WorkspacePaths::from_root(&user_project);
    let plan_user = build_uninstall_plan(&ws_user, None, &allowed_managed, &[]);
    assert!(
        plan_user.dirs_to_remove.is_empty(),
        "directory outside allowed managed root must NEVER schedule dir deletions"
    );
    assert!(
        plan_user.files_to_remove.is_empty(),
        "directory outside allowed managed root must NEVER schedule file deletions"
    );
    assert!(plan_user.self_delete_exe.is_none());

    // 2. Directory junction (`FILE_ATTRIBUTE_REPARSE_POINT`) inside managed root MUST be skipped & refused!
    let external_target = sb.path().join("ExternalSacredDir");
    fs::create_dir_all(&external_target).unwrap();
    let sacred_file = external_target.join("sacred.txt");
    fs::write(&sacred_file, "DO_NOT_DELETE").unwrap();

    let junction_runtime = allowed_managed.join("runtime");
    let mklink_status = std::process::Command::new("cmd.exe")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction_runtime.to_string_lossy(),
            &external_target.to_string_lossy(),
        ])
        .status()
        .expect("run mklink /J");
    assert!(mklink_status.success(), "mklink /J should succeed in test sandbox");
    assert!(
        is_reparse_point(&junction_runtime),
        "junction must be detected via FILE_ATTRIBUTE_REPARSE_POINT"
    );

    let ws_junc = WorkspacePaths::from_root(&allowed_managed);
    let plan_junc = build_uninstall_plan(&ws_junc, None, &allowed_managed, &[]);
    assert!(
        !plan_junc.dirs_to_remove.contains(&junction_runtime),
        "build_uninstall_plan must exclude reparse-point directories"
    );

    // Even if a crafted UninstallPlan manually lists the junction, execute_uninstall_plan MUST refuse!
    let crafted_plan = UninstallPlan {
        workspace_root: allowed_managed.clone(),
        mode: WorkspaceMode::ManagedLocalAppData,
        dirs_to_remove: vec![junction_runtime.clone()],
        files_to_remove: Vec::new(),
        shortcuts_to_remove: Vec::new(),
        remove_hkcu_registry: false,
        self_delete_exe: None,
        protected_data_dir: allowed_managed.join("data"),
    };
    assert!(
        execute_uninstall_plan(&crafted_plan, false).is_err(),
        "execute_uninstall_plan must refuse reparse-point target"
    );
    assert_eq!(fs::read_to_string(&sacred_file).unwrap(), "DO_NOT_DELETE");

    // Cleanly unlink junction (removes ONLY the link, never the target).
    let _ = fs::remove_dir(&junction_runtime);
    assert_eq!(fs::read_to_string(&sacred_file).unwrap(), "DO_NOT_DELETE");

    // 3. Game-dir overlap guard: refuse if any uninstall target overlaps `read_game_dir(&workspace_root)`.
    let overlap_root = sb.path().join("OverlapRoot");
    let fake_rt_game = overlap_root.join("runtime");
    fs::create_dir_all(&fake_rt_game).unwrap();
    fs::write(fake_rt_game.join("game_scarlett_master.exe"), "GAME").unwrap();
    fs::write(
        overlap_root.join("game-dir.txt"),
        format!("{}\r\n", fake_rt_game.display()),
    )
    .unwrap();
    let overlap_plan = UninstallPlan {
        workspace_root: overlap_root.clone(),
        mode: WorkspaceMode::ManagedLocalAppData,
        dirs_to_remove: vec![fake_rt_game.clone()],
        files_to_remove: Vec::new(),
        shortcuts_to_remove: Vec::new(),
        remove_hkcu_registry: false,
        self_delete_exe: None,
        protected_data_dir: overlap_root.join("data"),
    };
    assert!(
        execute_uninstall_plan(&overlap_plan, false).is_err(),
        "execute_uninstall_plan must refuse any target overlapping game directory"
    );
    assert!(fake_rt_game.join("game_scarlett_master.exe").is_file());
}

// ============================================================================
// 18. LivingPrism v2.0 — Animation Easing Math
// ============================================================================

#[test]
fn animation_ease_out_cubic_is_clamped_and_monotonic() {
    assert_eq!(ease_out_cubic(-1.0), 0.0);
    assert_eq!(ease_out_cubic(0.0), 0.0);
    assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-6);
    assert_eq!(ease_out_cubic(1.0), 1.0);
    assert_eq!(ease_out_cubic(2.5), 1.0);
    let mut prev = 0.0;
    for i in 1..=20 {
        let t = (i as f32) / 20.0;
        let v = ease_out_cubic(t);
        assert!(v >= prev && v <= 1.0);
        prev = v;
    }
}

// ============================================================================
// 19. LivingPrism v2.1.0 — Smart Save Auto-Detect & Atomic-Safe Save Importer
// ============================================================================

fn write_mock_save_file(root: &Path, slot_name: &str, payload: &[u8], mtime: std::time::SystemTime) -> PathBuf {
    let p = root
        .join("data")
        .join(SAVE_TITLE_ID)
        .join("saves")
        .join(SAVE_PROFILE_DIR)
        .join(SAVE_CONTAINER_GUID)
        .join(slot_name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    let f = fs::File::create(&p).unwrap();
    use std::io::Write;
    let mut f = f;
    f.write_all(payload).unwrap();
    f.set_modified(mtime).unwrap();
    p
}

#[test]
fn saves_resolver_handles_all_four_depths_and_rejects_reparse_empty_and_game_dir() {
    let sb = TestSandbox::new("saves_resolve");
    let now = std::time::SystemTime::now();
    let old_launcher = sb.path().join("OldLarp");
    write_mock_save_file(&old_launcher, "SARC0000~test", b"SAVE_PAYLOAD_BYTES", now);
    let expected = old_launcher.join("data").join(SAVE_TITLE_ID).join("saves");

    // 1. All 4 nesting depths + inner profile dir resolve cleanly to `...\saves`
    assert_eq!(resolve_saves_dir(&old_launcher, None), Some(expected.clone()));
    assert_eq!(resolve_saves_dir(&old_launcher.join("data"), None), Some(expected.clone()));
    assert_eq!(
        resolve_saves_dir(&old_launcher.join("data").join(SAVE_TITLE_ID), None),
        Some(expected.clone())
    );
    assert_eq!(resolve_saves_dir(&expected, None), Some(expected.clone()));
    assert_eq!(
        resolve_saves_dir(&expected.join(SAVE_PROFILE_DIR), None),
        Some(expected.clone())
    );

    // 2. Empty folder, random non-save folder, and ignored-only (.bak/.dmp) folder are rejected
    let empty_dir = sb.path().join("Empty");
    fs::create_dir_all(&empty_dir).unwrap();
    assert_eq!(resolve_saves_dir(&empty_dir, None), None);

    let random_dir = sb.path().join("RandomDesktop");
    fs::create_dir_all(&random_dir).unwrap();
    fs::write(random_dir.join("notes.txt"), "hello").unwrap();
    assert_eq!(resolve_saves_dir(&random_dir, None), None);

    let ignored_only = sb.path().join("IgnoredOnly").join("saves");
    fs::create_dir_all(&ignored_only).unwrap();
    fs::write(ignored_only.join("crash.dmp"), "dump").unwrap();
    fs::write(ignored_only.join("old.bak"), "bak").unwrap();
    assert_eq!(resolve_saves_dir(&ignored_only, None), None);

    // 3. Read-only manual save resolution ALLOWS reading an old launcher stored inside `game_dir`
    //    (destination overlap with `game_dir` remains strictly refused by `import_saves_from`).
    assert_eq!(
        resolve_saves_dir(&old_launcher, Some(&old_launcher)),
        Some(expected.clone())
    );
    assert_eq!(
        resolve_saves_dir(&expected, Some(&old_launcher)),
        Some(expected.clone())
    );

    // 4. Reparse point / NTFS directory junction is strictly refused!
    let junc = sb.path().join("JunctionLauncher");
    let st = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J", &junc.to_string_lossy(), &old_launcher.to_string_lossy()])
        .status()
        .expect("mklink /J");
    assert!(st.success());
    assert_eq!(resolve_saves_dir(&junc, None), None, "junction root must be refused");
    assert_eq!(inspect_saves_dir(&junc), None);
    let _ = fs::remove_dir(&junc);
}

#[test]
fn saves_auto_discover_finds_and_sorts_newest_first_excluding_self_and_backups() {
    let sb = TestSandbox::new("saves_discover");
    let parent = sb.path().join("Launchers");
    let appdata = sb.path().join("FakeLocalAppData");
    fs::create_dir_all(&parent).unwrap();
    fs::create_dir_all(&appdata).unwrap();

    let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_760_000_000);
    let t1 = base + std::time::Duration::from_secs(100);
    let t2 = base + std::time::Duration::from_secs(200);
    let t3 = base + std::time::Duration::from_secs(300);
    let t4 = base + std::time::Duration::from_secs(400);

    // Own workspace (MUST be excluded!)
    let own_root = parent.join("LivingPrism");
    fs::create_dir_all(own_root.join("runtime")).unwrap();
    write_mock_save_file(&own_root, "SARC0000~own", b"OWN", t4);

    // Backups directories (MUST be excluded!)
    write_mock_save_file(&parent.join("_livingprism_backups"), "SARC0000~bk1", b"BK1", t4);
    write_mock_save_file(&parent.join("_backup_saves_old"), "SARC0000~bk2", b"BK2", t4);

    // Sibling external launchers + AppData launcher with distinct timestamps
    write_mock_save_file(&parent.join("Larp"), "SARC0000~larp", b"LARP", t1);
    write_mock_save_file(&parent.join("Legend"), "SARC0000~leg", b"LEGEND", t2);
    write_mock_save_file(&appdata.join("VIctory"), "SARC0000~vic", b"VICTORY", t3);
    write_mock_save_file(&parent.join("VODKA"), "SARC0000~vod", b"VODKA_NEWEST", t4);

    let ws = WorkspacePaths::from_root(&own_root);
    let found = discover_external_saves_with_roots(&ws, None, std::slice::from_ref(&appdata));
    let labels: Vec<&str> = found.iter().map(|d| d.source_label.as_str()).collect();
    assert_eq!(
        labels,
        vec!["VODKA", "VIctory", "Legend", "Larp"],
        "must discover all 4 external launchers newest-first and exclude self & backup dirs"
    );
    assert!(!format_mtime_short(t4).is_empty());
    assert_eq!(format_bytes_short(1536), "2 KB");
}

#[test]
fn saves_atomic_import_copies_only_saves_preserves_settings_and_source_and_backs_up_existing() {
    let sb = TestSandbox::new("saves_import");
    let now = std::time::SystemTime::now();

    let ws_root = sb.path().join("LivingPrism");
    fs::create_dir_all(ws_root.join("runtime")).unwrap();
    let old_save = write_mock_save_file(&ws_root, "SARC0000~existing", b"EXISTING_PROGRESS_40H", now);
    let ws_settings = ws_root.join("data").join(SAVE_TITLE_ID).join("settings.ini");
    let ws_style = ws_root.join("data").join(SAVE_TITLE_ID).join("menu_style.ini");
    fs::write(&ws_settings, "[picture]\r\nupscaler = fsr\r\n").unwrap();
    fs::write(&ws_style, "theme = charcoal\r\n").unwrap();

    let src_root = sb.path().join("VODKA");
    let src_save = write_mock_save_file(&src_root, "SARC0001~imported", b"NEW_IMPORTED_SAVE_99H", now);
    // Ignored files inside source saves + source settings.ini that MUST NOT overwrite workspace settings.ini!
    let src_saves_dir = src_root.join("data").join(SAVE_TITLE_ID).join("saves");
    fs::write(src_saves_dir.join("crash.dmp"), b"DMP_JUNK").unwrap();
    fs::write(src_saves_dir.join("slot.bak"), b"BAK_JUNK").unwrap();
    fs::write(
        src_root.join("data").join(SAVE_TITLE_ID).join("settings.ini"),
        "[picture]\r\nupscaler = dlss\r\n",
    )
    .unwrap();

    let ws = WorkspacePaths::from_root(&ws_root);
    let rep = import_saves_from(&ws, &src_root, None).expect("atomic save import");
    assert_eq!(rep.files_copied, 1);
    assert_eq!(rep.total_bytes, b"NEW_IMPORTED_SAVE_99H".len() as u64);
    assert_eq!(rep.source_label, "VODKA");

    // 1. Pre-import backup MUST exist and contain exact original save bytes!
    let backup_dir = rep.backup_dir.expect("existing saves must trigger pre-import backup");
    assert!(backup_dir.is_dir());
    let backed_up = backup_dir
        .join(SAVE_PROFILE_DIR)
        .join(SAVE_CONTAINER_GUID)
        .join("SARC0000~existing");
    assert_eq!(fs::read(&backed_up).unwrap(), b"EXISTING_PROGRESS_40H");

    // 2. Imported save is active; ignored .dmp/.bak were NOT copied; old save replaced cleanly.
    let active = inspect_workspace_saves(&ws).expect("active saves after import");
    assert_eq!(active.file_count, 1);
    let dst_imported = ws_root
        .join("data")
        .join(SAVE_TITLE_ID)
        .join("saves")
        .join(SAVE_PROFILE_DIR)
        .join(SAVE_CONTAINER_GUID)
        .join("SARC0001~imported");
    assert_eq!(fs::read(&dst_imported).unwrap(), b"NEW_IMPORTED_SAVE_99H");
    assert!(!old_save.exists());
    assert!(!ws_root.join("data").join(SAVE_TITLE_ID).join("saves").join("crash.dmp").exists());
    assert!(!ws_root.join("data").join(SAVE_TITLE_ID).join("saves").join("slot.bak").exists());

    // 3. Workspace settings.ini & menu_style.ini are 100% UNTOUCHED!
    assert_eq!(fs::read_to_string(&ws_settings).unwrap(), "[picture]\r\nupscaler = fsr\r\n");
    assert_eq!(fs::read_to_string(&ws_style).unwrap(), "theme = charcoal\r\n");

    // 4. Original source folder is 100% READ-ONLY UNTOUCHED!
    assert_eq!(fs::read(&src_save).unwrap(), b"NEW_IMPORTED_SAVE_99H");

    // 5. Importing from self is refused safely!
    assert!(import_saves_from(&ws, &ws_root, None).is_err());
}

#[test]
fn saves_fail_closed_on_unbackuppable_non_empty_dst_and_ignore_cross_game_or_unfiltered_appdata() {
    let sb = TestSandbox::new("saves_fail_closed_and_filter");
    let now = std::time::SystemTime::now();

    // 1. Non-empty `dst_saves` with > 512 files MUST fail closed with ZERO deletion!
    let ws_many = sb.path().join("WsMany");
    fs::create_dir_all(ws_many.join("runtime")).unwrap();
    let many_dir = ws_many
        .join("data")
        .join(SAVE_TITLE_ID)
        .join("saves")
        .join(SAVE_PROFILE_DIR);
    fs::create_dir_all(&many_dir).unwrap();
    for i in 0..515u32 {
        fs::write(many_dir.join(format!("slot_{i:04}.bin")), b"DATA").unwrap();
    }
    assert!(dir_has_any_entries(&ws_many.join("data").join(SAVE_TITLE_ID).join("saves")));

    let valid_src = sb.path().join("ValidSrc");
    write_mock_save_file(&valid_src, "SARC0000~new", b"NEW_DATA", now);

    let ws_m = WorkspacePaths::from_root(&ws_many);
    let err_many = import_saves_from(&ws_m, &valid_src, None)
        .expect_err("non-empty dst with >512 files must fail closed");
    assert!(err_many.contains("512") || err_many.contains("backup"));
    assert!(many_dir.join("slot_0000.bin").is_file(), "existing files must remain untouched!");
    assert!(many_dir.join("slot_0514.bin").is_file(), "existing files must remain untouched!");

    // 2. Non-empty `dst_saves` containing unrecognized/ignored files (e.g. user `.bak` / 0-byte sentinel)
    //    MUST fail closed with ZERO deletion!
    let ws_unk = sb.path().join("WsUnknown");
    fs::create_dir_all(ws_unk.join("runtime")).unwrap();
    let unk_saves = ws_unk.join("data").join(SAVE_TITLE_ID).join("saves");
    fs::create_dir_all(&unk_saves).unwrap();
    let user_bak = unk_saves.join("manual_backup.bak");
    fs::write(&user_bak, b"MANUAL_USER_BACKUP").unwrap();
    assert!(dir_has_any_entries(&unk_saves));
    assert!(inspect_saves_dir(&unk_saves).is_none());

    let ws_u = WorkspacePaths::from_root(&ws_unk);
    assert!(
        import_saves_from(&ws_u, &valid_src, None).is_err(),
        "non-empty dst with unrecognized files must fail closed rather than silently wipe"
    );
    assert_eq!(fs::read(&user_bak).unwrap(), b"MANUAL_USER_BACKUP");

    // 3. Cross-game false-positive guard & AppData unfiltered sibling scan suppression:
    //    Put `LivingPrism` INSIDE `FakeLocalAppData`, alongside:
    //    - `OtherGame\saves\slot1.sav` (unrelated game without Title ID / profile marker -> MUST NOT detect!)
    //    - `UnrelatedApp\data\7952987A\saves\...` (inside AppData without known launcher name -> Loop #1 skipped!)
    //    - `Larp-Old\data\7952987A\saves\...` (known launcher in AppData -> MUST detect!)
    let fake_appdata = sb.path().join("FakeLocalAppData");
    let lp_managed = fake_appdata.join("LivingPrism");
    fs::create_dir_all(lp_managed.join("runtime")).unwrap();

    let other_game_saves = fake_appdata.join("OtherGame").join("saves");
    fs::create_dir_all(&other_game_saves).unwrap();
    fs::write(other_game_saves.join("slot1.sav"), b"OTHER_GAME_SAVE").unwrap();

    // Even as a portable sibling (non-AppData parent), `OtherGame\saves\slot1.sav` lacks Title ID & profile marker!
    let portable_parent = sb.path().join("PortableRoot");
    let port_lp = portable_parent.join("LivingPrism");
    fs::create_dir_all(port_lp.join("bin")).unwrap();
    let port_other_game = portable_parent.join("OtherGame").join("saves");
    fs::create_dir_all(&port_other_game).unwrap();
    fs::write(port_other_game.join("slot1.sav"), b"OTHER_GAME_SAVE").unwrap();
    let port_found = discover_external_saves_with_roots(&WorkspacePaths::from_root(&port_lp), None, &[]);
    assert!(
        port_found.is_empty(),
        "generic sibling OtherGame\\saves\\slot1.sav must NEVER be auto-detected"
    );

    // Inside FakeLocalAppData: `UnrelatedApp` must NOT be scanned because Loop #1 skips `ws.root.parent() == appdata`,
    // while `Larp-Old` IS discovered by Loop #3!
    write_mock_save_file(&fake_appdata.join("UnrelatedApp"), "SARC0000~unrel", b"UNREL", now);
    write_mock_save_file(&fake_appdata.join("Larp-Old"), "SARC0000~larp", b"LARP_OLD", now);

    let managed_ws = WorkspacePaths::from_root(&lp_managed);
    let appdata_found = discover_external_saves_with_roots(
        &managed_ws,
        None,
        std::slice::from_ref(&fake_appdata),
    );
    let labels: Vec<&str> = appdata_found.iter().map(|d| d.source_label.as_str()).collect();
    assert_eq!(
        labels,
        vec!["Larp-Old"],
        "managed AppData workspace must skip unfiltered AppData sibling scan and only detect known launchers"
    );
}

// ============================================================================
// 19. LivingPrism v2.2.0 — Pure-Rust FIPS-180-4 SHA-256, LPBN01 Appended PE
//     Overlay Self-Extractor, First-Run Auto-Preset & Official Runtime URLs
// ============================================================================

type ZipEntrySpec<'a> = (&'a str, u16, &'a [u8], &'a [u8], Option<u32>);

fn build_multi_entry_zip(entries: &[ZipEntrySpec<'_>]) -> Vec<u8> {
    let mut z = Vec::new();
    let mut cd = Vec::new();

    for &(entry_name, method, comp, raw, crc_override) in entries {
        let name_bytes = entry_name.as_bytes();
        let crc = crc_override.unwrap_or_else(|| crc32(raw));
        let lfh_off = z.len() as u32;

        // Local File Header
        z.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        z.extend_from_slice(&20u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&method.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&crc.to_le_bytes());
        z.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        z.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(name_bytes);
        z.extend_from_slice(comp);

        // Central Directory Header
        cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&lfh_off.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_off = z.len() as u32;
    let cd_size = cd.len() as u32;
    z.extend_from_slice(&cd);

    // End of Central Directory
    let count = entries.len() as u16;
    z.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&count.to_le_bytes());
    z.extend_from_slice(&count.to_le_bytes());
    z.extend_from_slice(&cd_size.to_le_bytes());
    z.extend_from_slice(&cd_off.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z
}

#[test]
fn sha256_matches_nist_fips_180_4_test_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    // Multi-block NIST vector: 1,000,000 repetitions of 'a'
    let million_a = vec![b'a'; 1_000_000];
    assert_eq!(
        sha256_hex(&million_a),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
    // SHA-256 padding block boundary vectors (55, 56, 63, 64 bytes of 'a')
    assert_eq!(
        sha256_hex(&[b'a'; 55]),
        "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
    );
    assert_eq!(
        sha256_hex(&[b'a'; 56]),
        "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
    );
    assert_eq!(
        sha256_hex(&[b'a'; 63]),
        "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34"
    );
    assert_eq!(
        sha256_hex(&[b'a'; 64]),
        "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
    );
    assert_eq!(sha256(b"abc")[0], 0xBA);
    assert_eq!(sha256(b"abc")[31], 0xAD);
}

#[test]
fn lpbn01_bundle_pack_inspect_extract_preserves_user_configs_upgrades_and_fails_closed() {
    let sb = TestSandbox::new("lpbn01_bundle");

    // Reuse verified real .NET DeflateStream Fixed-Huffman (BTYPE=1) & Dynamic-Huffman (BTYPE=2) fixtures
    let mut raw_fixed = String::from("MZ");
    for _ in 0..16 {
        raw_fixed.push_str("LIVINGPRISM_AGILITY_SDK_TEST_PE_HEADER_16202_");
    }
    for _ in 0..8 {
        raw_fixed.push_str("ABCD1234EFGH5678");
    }
    let comp_fixed: &[u8] = &[
        0xF3, 0x8D, 0xF2, 0xF1, 0x0C, 0xF3, 0xF4, 0x73, 0x0F, 0x08, 0xF2, 0x0C, 0xF6, 0x8D, 0x77,
        0x74, 0xF7, 0xF4, 0xF1, 0x0C, 0x89, 0x8C, 0x0F, 0x76, 0xF1, 0x8E, 0x0F, 0x71, 0x0D, 0x0E,
        0x89, 0x0F, 0x70, 0x8D, 0xF7, 0x70, 0x75, 0x74, 0x71, 0x0D, 0x8A, 0x37, 0x34, 0x33, 0x32,
        0x30, 0x8A, 0x1F, 0x55, 0x3C, 0xAA, 0x78, 0x90, 0x2B, 0x76, 0x74, 0x72, 0x76, 0x31, 0x34,
        0x32, 0x36, 0x71, 0x75, 0x73, 0xF7, 0x30, 0x35, 0x33, 0xB7, 0xA0, 0x37, 0x1F, 0x00,
    ];

    let mut raw_dyn = String::from("MZ");
    for i in 0..40u32 {
        let ch_u = (b'A' + (i % 26) as u8) as char;
        let ch_l = (b'a' + ((i * 3) % 26) as u8) as char;
        raw_dyn.push_str(&format!(
            "Section_{i:02}: LivingPrism-D3D12Core-1.620.2 [alpha={},beta={ch_u},gamma={ch_l}]\n",
            (i * 7) % 97
        ));
    }
    let comp_dyn: &[u8] = &[
        0x8D, 0xD5, 0x49, 0x4E, 0xC3, 0x40, 0x14, 0x45, 0xD1, 0x39, 0xAB, 0xC8, 0x02, 0x20, 0x72,
        0xD5, 0x77, 0xB9, 0x6C, 0xA4, 0x0C, 0x80, 0xD0, 0x13, 0xFA, 0x1E, 0x21, 0xE4, 0x04, 0x93,
        0x18, 0x48, 0x43, 0x12, 0xDA, 0xD5, 0x33, 0xA8, 0x27, 0xF2, 0x25, 0x54, 0xD2, 0xDB, 0xC0,
        0x19, 0x5D, 0xE9, 0x76, 0x6E, 0xCF, 0xAA, 0xDE, 0xBC, 0x1E, 0x8F, 0x1E, 0x92, 0x64, 0xB5,
        0x71, 0x50, 0x7F, 0xD4, 0xA3, 0xFE, 0xF1, 0xB4, 0x9E, 0x0D, 0x57, 0xDA, 0xD2, 0x36, 0x76,
        0x63, 0x3C, 0xAD, 0x56, 0x4C, 0x33, 0xB3, 0x49, 0xD3, 0x36, 0xEE, 0xCA, 0xD7, 0xC9, 0xA0,
        0x6C, 0x25, 0xCB, 0xDD, 0x6A, 0x5E, 0xB6, 0xD6, 0x96, 0xFB, 0xE5, 0x70, 0x58, 0xB6, 0xCA,
        0xFB, 0xA5, 0x3F, 0xC2, 0x90, 0x84, 0x0F, 0xC4, 0x3A, 0x88, 0x47, 0x45, 0x58, 0x92, 0x30,
        0x69, 0x30, 0x36, 0x60, 0xF4, 0x95, 0x21, 0xA4, 0x61, 0x4D, 0x30, 0xDA, 0x30, 0x9E, 0x95,
        0x91, 0xB2, 0x46, 0x1E, 0x8C, 0x4D, 0x18, 0x43, 0x65, 0x38, 0xD2, 0x10, 0x17, 0x8C, 0x2D,
        0x18, 0x13, 0x65, 0x64, 0xA4, 0x91, 0xDA, 0x60, 0x6C, 0xC3, 0x98, 0x29, 0xC3, 0xB3, 0x46,
        0x11, 0x8C, 0x1D, 0x18, 0x1F, 0xCA, 0xC8, 0x49, 0xC3, 0x65, 0xC1, 0xD8, 0x85, 0xF1, 0xAD,
        0x8C, 0x82, 0x34, 0x32, 0x09, 0xC6, 0x1E, 0x8C, 0xEE, 0xC2, 0x30, 0x6C, 0xA5, 0x1E, 0x99,
        0xEE, 0xC3, 0xA8, 0x94, 0x41, 0x67, 0x8A, 0x4E, 0x0F, 0x60, 0x0C, 0x94, 0xC1, 0x76, 0x9A,
        0xA3, 0xD3, 0x0E, 0x8C, 0x17, 0x65, 0xB0, 0x9D, 0x16, 0xE8, 0xF4, 0x10, 0xC6, 0x48, 0x19,
        0x6C, 0xA7, 0x20, 0x8E, 0x40, 0xBC, 0x29, 0x82, 0xCD, 0x14, 0xA5, 0x1F, 0x83, 0x98, 0x2B,
        0x82, 0xAD, 0xD4, 0xA0, 0xF4, 0x13, 0x18, 0x9F, 0xCA, 0x60, 0x2B, 0xB5, 0x28, 0xFD, 0x14,
        0xC6, 0x8F, 0x32, 0xD8, 0x4A, 0x2D, 0x4A, 0x3F, 0x83, 0xD1, 0x53, 0x06, 0x5B, 0xA9, 0xA0,
        0xF4, 0x73, 0x18, 0x4F, 0x0B, 0xC3, 0xB2, 0x95, 0xA6, 0x28, 0xFD, 0x02, 0x46, 0xAD, 0x0C,
        0xB6, 0x52, 0x87, 0xD2, 0x2F, 0x61, 0xBC, 0x2A, 0x83, 0xAD, 0xD4, 0xA1, 0xF4, 0x2B, 0x18,
        0x63, 0x65, 0xB0, 0x95, 0x66, 0x28, 0xFD, 0x1A, 0xC6, 0x54, 0x19, 0x6C, 0xA5, 0x1E, 0x99,
        0xDE, 0xC0, 0x78, 0x57, 0x06, 0x9B, 0xA9, 0x47, 0xA7, 0xB7, 0x30, 0xBE, 0x94, 0xC1, 0x76,
        0x9A, 0xBB, 0xE8, 0xE4, 0x2C, 0xDB, 0x69, 0x61, 0xA3, 0x97, 0xB3, 0x74, 0xA7, 0xD1, 0xC9,
        0x59, 0x36, 0xD3, 0x22, 0xFA, 0x38, 0x61, 0x2B, 0x35, 0x59, 0xF4, 0x71, 0xC2, 0x56, 0x6A,
        0x25, 0xFA, 0x38, 0x61, 0x2B, 0x95, 0x24, 0xFA, 0x38, 0x61, 0x2B, 0x15, 0x1F, 0x7D, 0x9C,
        0xB0, 0x95, 0xA6, 0x69, 0xF4, 0x71, 0xC2, 0x56, 0xEA, 0x4C, 0xF4, 0x71, 0xC2, 0x56, 0xEA,
        0xF2, 0xE8, 0xE3, 0x84, 0xAD, 0x34, 0x73, 0xD1, 0xC7, 0x09, 0x5B, 0xA9, 0xB7, 0xD1, 0xC7,
        0x09, 0x9B, 0xA9, 0x2F, 0xFE, 0x3D, 0xEE, 0x17,
    ];

    let avpk = b"AVPK\x02\x00\x00\x00ENCRYPTED_PACK_PAYLOAD";
    let arabic_dll = b"MZ_ARABIC_VICE_DLL";
    let default_arabic_ini = b"[Font]\r\nFontName = Tahoma\r\n";
    let default_living_ini = b"[LivingVice]\r\nTraffic = 1.0\r\n";
    let default_controls_ini = b"[Controls]\r\nDefault = 1\r\n";
    let credits_txt = b"LarpCity, VIctory, Darner, XCL, AMDNR\r\n";
    let license_txt = b"GNU GENERAL PUBLIC LICENSE Version 3\r\n";

    let zip_v1 = build_multi_entry_zip(&[
        ("runtime/LivingPrismEngine.exe", 8, comp_dyn, raw_dyn.as_bytes(), None),
        ("runtime/shader-replace/001.cso", 8, comp_fixed, raw_fixed.as_bytes(), None),
        ("mods/ArabicVice.dll", 0, arabic_dll, arabic_dll, None),
        ("mods/ArabicVice/arabic_pack.bin", 0, avpk, avpk, None),
        ("mods/ArabicVice/ArabicVice.ini", 0, default_arabic_ini, default_arabic_ini, None),
        ("mods/LivingVice.ini", 0, default_living_ini, default_living_ini, None),
        ("controls.ini", 0, default_controls_ini, default_controls_ini, None),
        ("CREDITS.txt", 0, credits_txt, credits_txt, None),
        ("LICENSE", 0, license_txt, license_txt, None),
    ]);

    // 1. Pack onto a stub exe and verify trailer metadata
    let mut stub_bytes = b"MZ_LIVINGPRISM_STUB_EXE_BYTES_0123456789ABCDEF".to_vec();
    stub_bytes.resize(128, 0x55);
    let stub_path = sb.path().join("LivingPrism_stub.exe");
    let packed_path = sb.path().join("LivingPrism_packed_v1.exe");
    fs::write(&stub_path, &stub_bytes).unwrap();

    assert!(inspect_embedded_bundle(&stub_path).unwrap().is_none());

    let (packed_v1, trailer) = append_bundle_to_stub(&stub_bytes, &zip_v1).expect("pack v1");
    fs::write(&packed_path, &packed_v1).unwrap();
    assert_eq!(trailer.payload_offset, stub_bytes.len() as u64);
    assert_eq!(trailer.payload_len, zip_v1.len() as u64);
    assert_eq!(trailer.payload_sha256, sha256(&zip_v1));
    assert_eq!(trailer.entry_count, 9);

    let packed_meta_len = fs::metadata(&packed_path).unwrap().len();
    assert_eq!(
        packed_meta_len,
        stub_bytes.len() as u64 + zip_v1.len() as u64 + BUNDLE_TRAILER_LEN
    );
    let inspected = inspect_embedded_bundle(&packed_path)
        .expect("inspect packed")
        .expect("trailer present");
    assert_eq!(inspected, trailer);
    assert_eq!(
        &packed_v1[packed_v1.len() - 64..packed_v1.len() - 56],
        &BUNDLE_MAGIC
    );

    // 2. Managed extraction preserves pre-existing user configs (`Create-If-Missing`)!
    let ws_root = sb.path().join("ManagedWorkspace");
    fs::create_dir_all(ws_root.join("runtime")).unwrap();
    fs::create_dir_all(ws_root.join(r"mods\ArabicVice")).unwrap();
    fs::write(
        ws_root.join(r"mods\ArabicVice\ArabicVice.ini"),
        "[Font]\r\nFontName = Segoe UI\r\n",
    )
    .unwrap();
    fs::write(ws_root.join(r"mods\LivingVice.ini"), "[LivingVice]\r\nCustom = 99\r\n").unwrap();
    fs::write(ws_root.join("controls.ini"), "[Controls]\r\nUserCustom = true\r\n").unwrap();

    let ws = WorkspacePaths::from_root(&ws_root);
    assert_eq!(ws.mode, WorkspaceMode::ManagedLocalAppData);

    let mut progress_ticks = 0usize;
    let rep1 = ensure_bundle_extracted(&packed_path, &ws, false, |_, _, _, _| {
        progress_ticks += 1;
    })
    .expect("extract v1");
    match rep1 {
        ExtractReport::Extracted {
            extracted_files,
            preserved_configs,
            sha256: hex,
        } => {
            assert_eq!(extracted_files, 6);
            assert_eq!(preserved_configs, 3);
            assert_eq!(hex, trailer.sha256_hex());
        }
        other => panic!("expected Extracted, got {other:?}"),
    }
    assert!(progress_ticks >= 9);
    assert_eq!(
        fs::read(ws_root.join(r"runtime\LivingPrismEngine.exe")).unwrap(),
        raw_dyn.as_bytes()
    );
    assert_eq!(
        fs::read(ws_root.join(r"runtime\shader-replace\001.cso")).unwrap(),
        raw_fixed.as_bytes()
    );
    assert_eq!(fs::read(ws_root.join(r"mods\ArabicVice\arabic_pack.bin")).unwrap(), avpk);
    assert_eq!(fs::read(ws_root.join("CREDITS.txt")).unwrap(), credits_txt);
    assert_eq!(fs::read(ws_root.join("LICENSE")).unwrap(), license_txt);
    // User configs MUST remain byte-for-byte untouched!
    assert_eq!(
        fs::read_to_string(ws_root.join(r"mods\ArabicVice\ArabicVice.ini")).unwrap(),
        "[Font]\r\nFontName = Segoe UI\r\n"
    );
    assert_eq!(
        fs::read_to_string(ws_root.join(r"mods\LivingVice.ini")).unwrap(),
        "[LivingVice]\r\nCustom = 99\r\n"
    );
    assert_eq!(
        fs::read_to_string(ws_root.join("controls.ini")).unwrap(),
        "[Controls]\r\nUserCustom = true\r\n"
    );
    assert_eq!(
        fs::read_to_string(ws_root.join(BUNDLE_STAMP_FILE))
            .unwrap()
            .trim(),
        trailer.sha256_hex()
    );

    // 3. Second launch with same stamp -> instant AlreadyUpToDate!
    let rep2 = ensure_bundle_extracted(&packed_path, &ws, false, |_, _, _, _| {})
        .expect("already up to date");
    assert_eq!(rep2, ExtractReport::AlreadyUpToDate);

    // 4. Re-packing an already-packed exe cleanly strips old trailer & upgrades workspace while preserving user configs!
    let engine_v2 = b"MZ_ENGINE_V2_UPGRADED_BINARY";
    let zip_v2 = build_multi_entry_zip(&[
        ("runtime/LivingPrismEngine.exe", 0, engine_v2, engine_v2, None),
        ("runtime/shader-replace/001.cso", 8, comp_fixed, raw_fixed.as_bytes(), None),
        ("mods/ArabicVice/ArabicVice.ini", 0, default_arabic_ini, default_arabic_ini, None),
    ]);
    let packed_v2_path = sb.path().join("LivingPrism_packed_v2.exe");
    let (packed_v2, trailer_v2) = append_bundle_to_stub(&packed_v1, &zip_v2).expect("repack v2");
    fs::write(&packed_v2_path, &packed_v2).unwrap();
    assert_eq!(
        trailer_v2.payload_offset,
        stub_bytes.len() as u64,
        "re-packing must strip prior LPBN01 overlay rather than nesting it"
    );
    let rep_up = ensure_bundle_extracted(&packed_v2_path, &ws, false, |_, _, _, _| {})
        .expect("upgrade extract");
    assert!(matches!(
        rep_up,
        ExtractReport::Extracted {
            extracted_files: 2,
            preserved_configs: 1,
            ..
        }
    ));
    assert_eq!(
        fs::read(ws_root.join(r"runtime\LivingPrismEngine.exe")).unwrap(),
        engine_v2
    );
    assert_eq!(
        fs::read_to_string(ws_root.join(r"mods\ArabicVice\ArabicVice.ini")).unwrap(),
        "[Font]\r\nFontName = Segoe UI\r\n"
    );

    // 5. Portable mode safety guard: NEVER overwrites existing Portable bin\LivingPrismEngine.exe unless force=true!
    let port_root = sb.path().join("PortableInstall");
    fs::create_dir_all(port_root.join("bin")).unwrap();
    fs::write(port_root.join(r"bin\LivingPrismEngine.exe"), b"PORTABLE_LOCAL_ENGINE").unwrap();
    let ws_port = WorkspacePaths::from_root(&port_root);
    assert_eq!(ws_port.mode, WorkspaceMode::Portable);
    let rep_port = ensure_bundle_extracted(&packed_v2_path, &ws_port, false, |_, _, _, _| {})
        .expect("portable skip");
    assert_eq!(rep_port, ExtractReport::SkippedPortable);
    assert_eq!(
        fs::read(port_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        b"PORTABLE_LOCAL_ENGINE"
    );

    // 6. Fail-closed security checks: corrupted payload SHA-256, corrupt CRC-32, traversal, non-allowlisted path, reparse point!
    let corrupt_sha_path = sb.path().join("LivingPrism_corrupt_sha.exe");
    let mut corrupt_bytes = packed_v2.clone();
    corrupt_bytes[stub_bytes.len() + 5] ^= 0xFF;
    fs::write(&corrupt_sha_path, &corrupt_bytes).unwrap();
    let ws_fail = WorkspacePaths::from_root(&sb.path().join("FailWs"));
    let err_sha = ensure_bundle_extracted(&corrupt_sha_path, &ws_fail, true, |_, _, _, _| {})
        .expect_err("corrupted SHA-256 must fail closed");
    assert!(err_sha.contains("SHA-256"), "got: {err_sha}");

    let bad_crc_zip =
        build_multi_entry_zip(&[("runtime/LivingPrismEngine.exe", 0, engine_v2, engine_v2, Some(0xDEAD_BEEF))]);
    assert!(for_each_zip_entry(&bad_crc_zip, |_, _| Ok(())).is_err());

    let trav_zip = build_multi_entry_zip(&[("../evil.dll", 0, b"X", b"X", None)]);
    assert!(for_each_zip_entry(&trav_zip, |_, _| Ok(())).is_err());

    let unallowed_zip = build_multi_entry_zip(&[
        ("data/7952987A/settings.ini", 0, b"WIPE", b"WIPE", None),
    ]);
    // Packer itself refuses non-allowlisted paths!
    assert!(
        append_bundle_to_stub(&stub_bytes, &unallowed_zip).is_err(),
        "packer must reject non-allowlisted data/ entry"
    );
    // Even a manually crafted LPBN01 overlay with a valid SHA-256 & non-allowlisted entry MUST fail closed on extract!
    let mut crafted = stub_bytes.clone();
    crafted.extend_from_slice(&unallowed_zip);
    let mut raw_tr = [0u8; 64];
    raw_tr[0..8].copy_from_slice(&BUNDLE_MAGIC);
    raw_tr[8..16].copy_from_slice(&(stub_bytes.len() as u64).to_le_bytes());
    raw_tr[16..24].copy_from_slice(&(unallowed_zip.len() as u64).to_le_bytes());
    raw_tr[24..56].copy_from_slice(&sha256(&unallowed_zip));
    raw_tr[56..64].copy_from_slice(&1u64.to_le_bytes());
    crafted.extend_from_slice(&raw_tr);
    let crafted_path = sb.path().join("crafted_unallowed.exe");
    fs::write(&crafted_path, &crafted).unwrap();
    let err_allow = ensure_bundle_extracted(&crafted_path, &ws_fail, true, |_, _, _, _| {})
        .expect_err("extractor must fail closed on non-allowlisted data/ entry");
    assert!(
        err_allow.contains("not in allowlist") || err_allow.contains("unexpected") || err_allow.contains("Refusing"),
        "got: {err_allow}"
    );

    // Reparse-point ancestor (`runtime` is an NTFS junction) must fail closed without writing to outside target!
    let junc_ws_root = sb.path().join("JunctionWs");
    let outside_dir = sb.path().join("OutsideTarget");
    fs::create_dir_all(&junc_ws_root).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();
    let junc_rt = junc_ws_root.join("runtime");
    let mk = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc_rt.to_string_lossy(),
            &outside_dir.to_string_lossy(),
        ])
        .status();
    if let Ok(st) = mk
        && st.success()
        && is_reparse_point(&junc_rt)
    {
        let ws_j = WorkspacePaths::from_root(&junc_ws_root);
        let err_j = ensure_bundle_extracted(&packed_v2_path, &ws_j, true, |_, _, _, _| {})
            .expect_err("junction target must be refused");
        assert!(err_j.contains("reparse") || err_j.contains("symlink"), "got: {err_j}");
        assert!(!outside_dir.join("LivingPrismEngine.exe").exists());
    }
}

#[test]
fn first_run_settings_creates_tailored_settings_once_and_never_overwrites_existing() {
    let sb = TestSandbox::new("first_run_settings");

    // Brand-new workspace: must create data\7952987A\settings.ini and user.ps1
    let ws1 = sb.path().join("FreshManaged");
    fs::create_dir_all(&ws1).unwrap();
    assert!(ensure_first_run_settings(&ws1).expect("first-run settings apply"));
    let settings_path = ws1.join(r"data\7952987A\settings.ini");
    assert!(settings_path.is_file());
    assert!(ws1.join("user.ps1").is_file());

    // Subsequent call must be a strict no-op preserving user customizations byte-for-byte!
    let custom_sentinel = "[picture]\r\nresolution = 2560x1440\r\n; user custom sentinel\r\n";
    fs::write(&settings_path, custom_sentinel).unwrap();
    assert!(!ensure_first_run_settings(&ws1).expect("skip existing settings"));
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), custom_sentinel);

    // Legacy root settings.ini also prevents overwrite!
    let ws2 = sb.path().join("LegacyRootSettings");
    fs::create_dir_all(&ws2).unwrap();
    fs::write(ws2.join("settings.ini"), custom_sentinel).unwrap();
    assert!(!ensure_first_run_settings(&ws2).expect("skip existing root settings"));
    assert!(!ws2.join(r"data\7952987A\settings.ini").exists());

    // Alternate TitleId `data\<OtherTitleId>\settings.ini` resolved via resolve_settings_ini_path
    // MUST also prevent first-run overwrite!
    let ws3 = sb.path().join("OtherTitleIdSettings");
    let alt_ini = ws3.join(r"data\ABCDEF01\settings.ini");
    fs::create_dir_all(alt_ini.parent().unwrap()).unwrap();
    fs::write(&alt_ini, custom_sentinel).unwrap();
    assert!(!ensure_first_run_settings(&ws3).expect("skip existing alternate TitleId settings"));
    assert_eq!(fs::read_to_string(&alt_ini).unwrap(), custom_sentinel);
    assert!(!ws3.join(r"data\7952987A\settings.ini").exists());
}

#[test]
fn lpbn01_self_heals_missing_manifest_files_and_preserves_disabled_livingvice_on_upgrade() {
    let sb = TestSandbox::new("lpbn01_selfheal_lv");

    let mut stub = b"MZ_STUB_LIVINGPRISM_V22".to_vec();
    stub.resize(128, 0xCC);

    let zip_v1 = build_multi_entry_zip(&[
        ("runtime/LivingPrismEngine.exe", 0, b"MZ_ENG_V1", b"MZ_ENG_V1", None),
        ("runtime/shader-replace/001.cso", 0, b"SHADER_V1", b"SHADER_V1", None),
        ("mods/ArabicVice.dll", 0, b"MZ_ARABIC_V1", b"MZ_ARABIC_V1", None),
        ("mods/LivingVice.asi", 0, b"MZ_LV_V1", b"MZ_LV_V1", None),
        ("mods/LivingVice.ini", 0, b"[LivingVice]\r\nDefault=1\r\n", b"[LivingVice]\r\nDefault=1\r\n", None),
    ]);
    let (packed_v1, _) = append_bundle_to_stub(&stub, &zip_v1).expect("pack v1");
    let exe_v1 = sb.path().join("LivingPrism_v1.exe");
    fs::write(&exe_v1, &packed_v1).unwrap();

    let allowed_root = sb.path().join("LocalAppData").join("LivingPrism");
    fs::create_dir_all(allowed_root.join("runtime")).unwrap();
    let ws = WorkspacePaths::from_root(&allowed_root);

    let r1 = ensure_bundle_extracted(&exe_v1, &ws, false, |_, _, _, _| {}).expect("extract v1");
    assert!(matches!(r1, ExtractReport::Extracted { extracted_files: 5, .. }));
    assert!(allowed_root.join(BUNDLE_MANIFEST_FILE).is_file());

    // 1. User toggles LivingVice OFF -> renames LivingVice.asi to LivingVice.asi.disabled!
    let next = toggle_living_vice(&allowed_root).expect("disable LivingVice");
    assert_eq!(next, AddonState::Disabled);
    assert!(!allowed_root.join(r"mods\LivingVice.asi").exists());
    assert!(allowed_root.join(r"mods\LivingVice.asi.disabled").is_file());

    // Same bundle version must STILL hit AlreadyUpToDate when LivingVice is cleanly disabled!
    let r_same =
        ensure_bundle_extracted(&exe_v1, &ws, false, |_, _, _, _| {}).expect("already up to date");
    assert_eq!(r_same, ExtractReport::AlreadyUpToDate);

    // 2. If a non-config file is deleted/quarantined (e.g. ArabicVice.dll) OR shader-replace is emptied,
    //    `.bundle_manifest` check must trigger clean self-healing re-extraction while keeping LivingVice disabled!
    fs::remove_file(allowed_root.join(r"mods\ArabicVice.dll")).unwrap();
    let r_heal =
        ensure_bundle_extracted(&exe_v1, &ws, false, |_, _, _, _| {}).expect("self-heal dll");
    assert!(matches!(r_heal, ExtractReport::Extracted { .. }));
    assert_eq!(fs::read(allowed_root.join(r"mods\ArabicVice.dll")).unwrap(), b"MZ_ARABIC_V1");
    assert!(!allowed_root.join(r"mods\LivingVice.asi").exists());
    assert_eq!(fs::read(allowed_root.join(r"mods\LivingVice.asi.disabled")).unwrap(), b"MZ_LV_V1");

    // Emptying shader-replace/ must also trigger self-heal!
    fs::remove_file(allowed_root.join(r"runtime\shader-replace\001.cso")).unwrap();
    let r_heal_sh =
        ensure_bundle_extracted(&exe_v1, &ws, false, |_, _, _, _| {}).expect("self-heal shaders");
    assert!(matches!(r_heal_sh, ExtractReport::Extracted { .. }));
    assert_eq!(
        fs::read(allowed_root.join(r"runtime\shader-replace\001.cso")).unwrap(),
        b"SHADER_V1"
    );

    // 3. Bundle upgrade (v2) must update `LivingVice.asi.disabled` in-place WITHOUT creating dual files!
    let zip_v2 = build_multi_entry_zip(&[
        ("runtime/LivingPrismEngine.exe", 0, b"MZ_ENG_V2", b"MZ_ENG_V2", None),
        ("runtime/shader-replace/001.cso", 0, b"SHADER_V2", b"SHADER_V2", None),
        ("mods/ArabicVice.dll", 0, b"MZ_ARABIC_V2", b"MZ_ARABIC_V2", None),
        ("mods/LivingVice.asi", 0, b"MZ_LV_V2_UPGRADED", b"MZ_LV_V2_UPGRADED", None),
    ]);
    let (packed_v2, _) = append_bundle_to_stub(&stub, &zip_v2).expect("pack v2");
    let exe_v2 = sb.path().join("LivingPrism_v2.exe");
    fs::write(&exe_v2, &packed_v2).unwrap();

    let r_up = ensure_bundle_extracted(&exe_v2, &ws, false, |_, _, _, _| {}).expect("upgrade v2");
    assert!(matches!(r_up, ExtractReport::Extracted { extracted_files: 4, .. }));
    assert!(
        !allowed_root.join(r"mods\LivingVice.asi").exists(),
        "upgrade must NEVER create a second active LivingVice.asi alongside LivingVice.asi.disabled"
    );
    assert_eq!(
        fs::read(allowed_root.join(r"mods\LivingVice.asi.disabled")).unwrap(),
        b"MZ_LV_V2_UPGRADED"
    );

    // 4. Managed uninstaller plan must include both `.bundle_stamp` and `.bundle_manifest`!
    let plan = build_uninstall_plan(&ws, None, &allowed_root, &[]);
    assert!(plan.files_to_remove.contains(&allowed_root.join(BUNDLE_STAMP_FILE)));
    assert!(plan.files_to_remove.contains(&allowed_root.join(BUNDLE_MANIFEST_FILE)));
}

#[test]
fn zip_validator_rejects_windows_reserved_names_invalid_chars_and_duplicates() {
    // Reject trailing dot/space, control chars, Windows-invalid chars, and reserved device names
    for bad in [
        "runtime/foo.",
        "runtime/foo ",
        "runtime/bad\x01name.dll",
        "runtime/a<b.dll",
        "runtime/a>b.dll",
        "runtime/a\"b.dll",
        "runtime/a|b.dll",
        "runtime/a?b.dll",
        "runtime/a*b.dll",
        "runtime/CON",
        "runtime/nul.txt",
        "runtime/prn.dll",
        "runtime/AUX.ini",
        "runtime/COM1.dll",
        "runtime/lpt9.cso",
        "CON/file.dll",
        "runtime/dir./file.dll",
    ] {
        assert!(
            validate_zip_entry_path(bad).is_err(),
            "expected unsafe ZIP path to be rejected: {bad:?}"
        );
    }
    assert_eq!(
        validate_zip_entry_path("runtime/shader-replace/001.cso").unwrap(),
        Some("runtime/shader-replace/001.cso")
    );
    assert_eq!(validate_zip_entry_path("runtime/shader-replace/").unwrap(), None);

    // Reject duplicate entries (case-insensitive) in for_each_zip_entry
    let dup_zip = build_multi_entry_zip(&[
        ("runtime/Foo.dll", 0, b"ONE", b"ONE", None),
        ("runtime/foo.dll", 0, b"TWO", b"TWO", None),
    ]);
    let err_dup = for_each_zip_entry(&dup_zip, |_, _| Ok(()))
        .expect_err("duplicate case-insensitive ZIP paths must fail closed");
    assert!(err_dup.contains("Duplicate"), "got: {err_dup}");

    // extract_zip_entry also enforces validate_zip_entry_path (rejects CON.dll & trailing dot)
    let con_zip = build_multi_entry_zip(&[("runtime/CON.dll", 0, b"MZ", b"MZ", None)]);
    assert!(extract_zip_entry(&con_zip, "runtime/CON.dll").is_err());
    let dot_zip = build_multi_entry_zip(&[("runtime/bad.", 0, b"MZ", b"MZ", None)]);
    assert!(extract_zip_entry(&dot_zip, "runtime/bad.").is_err());
}

#[test]
fn reparse_guards_block_uac_nv_profile_pre_download_and_health_checks() {
    let sb = TestSandbox::new("reparse_guards_v22");
    let ws_root = sb.path().join("Ws");
    let outside = sb.path().join("Outside");
    fs::create_dir_all(&ws_root).unwrap();
    fs::create_dir_all(outside.join("fsr")).unwrap();
    fs::write(outside.join("LivingPrismEngine.exe"), b"MZ_FAKE_ENGINE").unwrap();
    fs::write(outside.join(r"fsr\amd_fidelityfx_loader_dx12.dll"), b"MZ_1").unwrap();
    fs::write(outside.join(r"fsr\amd_fidelityfx_upscaler_dx12.dll"), b"MZ_2").unwrap();
    fs::write(outside.join(r"fsr\amd_fidelityfx_framegeneration_dx12.dll"), b"MZ_3").unwrap();

    // 1. Junction at `runtime` blocks UAC `apply_nvidia_shader_heap_2048` AND `inspect_health`!
    let junc_rt = ws_root.join("runtime");
    let mk = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc_rt.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .status();
    if let Ok(st) = mk
        && st.success()
        && is_reparse_point(&junc_rt)
    {
        let err_uac = apply_nvidia_shader_heap_2048(&ws_root)
            .expect_err("UAC nv-profile must refuse junction runtime dir");
        assert!(err_uac.contains("reparse") || err_uac.contains("symlink"), "got: {err_uac}");

        let health = inspect_health(&ws_root);
        assert!(!health.has_engine, "inspect_health must reject junction runtime dir");
        assert!(!health.has_fsr_runtime, "inspect_health must reject junction fsr dir");

        // Pre-download guard must reject junction BEFORE attempting any HTTPS download!
        let cancel = AtomicBool::new(false);
        let err_dl = download_missing_official_runtimes(
            &ws_root,
            GpuVendor::Amd,
            false,
            &cancel,
            |_, _, _, _| {},
        )
        .expect_err("download orchestrator must refuse junction runtime dir pre-flight");
        assert!(err_dl.contains("reparse") || err_dl.contains("symlink"), "got: {err_dl}");
    }

    // 2. Real runtime dir with junction ONLY at `runtime\fsr` must fail pre-flight BEFORE downloading D3D12!
    let ws2 = sb.path().join("WsSubdirJunc");
    fs::create_dir_all(ws2.join("runtime")).unwrap();
    let junc_fsr = ws2.join(r"runtime\fsr");
    let mk2 = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc_fsr.to_string_lossy(),
            &outside.join("fsr").to_string_lossy(),
        ])
        .status();
    if let Ok(st) = mk2
        && st.success()
        && is_reparse_point(&junc_fsr)
    {
        assert!(
            !inspect_health(&ws2).has_fsr_runtime,
            "inspect_health must reject junction at runtime\\fsr"
        );
        let cancel = AtomicBool::new(false);
        let err_sub = download_missing_official_runtimes(
            &ws2,
            GpuVendor::Amd,
            false,
            &cancel,
            |_, _, _, _| {},
        )
        .expect_err("pre-flight reparse guard must fail before downloading D3D12");
        assert!(err_sub.contains("reparse") || err_sub.contains("symlink"), "got: {err_sub}");
    }
}

#[test]
fn official_runtime_urls_are_pinned_https_and_pe_validator_enforces_mz_and_size() {
    assert_eq!(
        AGILITY_SDK_URL,
        "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.d3d12/1.620.2/microsoft.direct3d.d3d12.1.620.2.nupkg"
    );
    let ag = parse_https_url(AGILITY_SDK_URL).expect("Agility SDK v3 URL");
    assert_eq!(ag.host, "api.nuget.org");
    assert_eq!(ag.port, 443);

    assert_eq!(FSR_RUNTIME_FILES.len(), 3);
    for (name, url) in FSR_RUNTIME_FILES {
        assert!(name.ends_with(".dll"));
        let p = parse_https_url(url).expect("FSR pinned HTTPS URL");
        assert_eq!(p.host, "raw.githubusercontent.com");
        assert!(url.contains("/FidelityFX-SDK/v2.4.0/"));
    }

    assert_eq!(DLSS_RUNTIME_FILES.len(), 3);
    for (name, url) in DLSS_RUNTIME_FILES {
        assert!(name.ends_with(".dll"));
        let p = parse_https_url(url).expect("DLSS pinned HTTPS URL");
        assert_eq!(p.host, "raw.githubusercontent.com");
        assert!(url.contains("/NVIDIA/DLSS/v310.9.16/"));
    }

    // PE validator checks
    assert!(validate_pe_dll_bytes("test.dll", b"").is_err());
    let mut too_small = b"MZ".to_vec();
    too_small.resize(512, 0);
    assert!(validate_pe_dll_bytes("test.dll", &too_small).is_err());

    let non_mz = vec![0x41u8; 2048];
    assert!(validate_pe_dll_bytes("test.dll", &non_mz).is_err());

    let mut valid_pe = b"MZ".to_vec();
    valid_pe.resize(2048, 0x90);
    assert!(validate_pe_dll_bytes("test.dll", &valid_pe).is_ok());
}

// ============================================================================
// 20. LivingPrism v2.3.0 — OneDrive Cloud Tags, Deep/Upward Save Resolver,
//     Default Frame Rate Fix, Sharpening Sanitizer, Complete NVIDIA Tiers,
//     NVIDIA Shader-Heap Probe, and Create-If-Missing Seed Pipeline Lists
// ============================================================================

#[test]
fn reparse_tag_classifier_allows_onedrive_cloud_and_rejects_links_and_unknown_tags() {
    // All 16 Windows 11 Cloud Files / OneDrive tags (`0x9000001A..=0x9000F01A`) MUST be allowed.
    for variant in 0..=0xFu32 {
        let tag = IO_REPARSE_TAG_CLOUD | (variant << 12);
        assert!(
            is_cloud_files_reparse_tag(tag),
            "cloud tag 0x{tag:08X} must be recognized as Cloud Files"
        );
        assert!(
            !is_unsafe_link_reparse_tag(tag),
            "cloud tag 0x{tag:08X} must NOT be rejected as an unsafe link"
        );
    }

    // Symlinks, NTFS junctions, AppExecLinks, ProjFS, Dedup, and unknown tags MUST be rejected.
    for unsafe_tag in [
        IO_REPARSE_TAG_SYMLINK,
        IO_REPARSE_TAG_MOUNT_POINT,
        IO_REPARSE_TAG_APPEXECLINK,
        IO_REPARSE_TAG_PROJFS,
        IO_REPARSE_TAG_DEDUP,
        0x0000_0000,
        0x8000_0000,
        0x9000_001B,
        0xFFFF_FFFF,
    ] {
        assert!(
            !is_cloud_files_reparse_tag(unsafe_tag),
            "non-cloud tag 0x{unsafe_tag:08X} must not match Cloud Files"
        );
        assert!(
            is_unsafe_link_reparse_tag(unsafe_tag),
            "tag 0x{unsafe_tag:08X} must be rejected fail-closed"
        );
    }

    // Live Win32 `FindFirstFileW` check against a normal directory and a real NTFS junction (`mklink /J`).
    let sb = TestSandbox::new("reparse_tags_live");
    let real_dir = sb.path().join("RealTarget");
    fs::create_dir_all(&real_dir).unwrap();
    assert!(!is_link_reparse_point(&real_dir));
    assert!(!is_reparse_point(&real_dir));
    assert_eq!(query_reparse_tag(&real_dir), None);

    let junc = sb.path().join("LiveJunction");
    let st = std::process::Command::new("cmd.exe")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc.to_string_lossy(),
            &real_dir.to_string_lossy(),
        ])
        .status()
        .expect("mklink /J");
    assert!(st.success());
    assert_eq!(query_reparse_tag(&junc), Some(IO_REPARSE_TAG_MOUNT_POINT));
    assert!(is_link_reparse_point(&junc));
    assert!(is_reparse_point(&junc));

    // Trailing `\`, `\.`, `\\?\` prefix, and `\\?\...\LiveJunction\` MUST NOT bypass reparse detection!
    let junc_slash = PathBuf::from(format!("{}\\", junc.display()));
    let junc_dot = PathBuf::from(format!("{}\\.", junc.display()));
    let junc_ext = PathBuf::from(format!(r"\\?\{}", junc.display()));
    let junc_ext_slash = PathBuf::from(format!(r"\\?\{}\", junc.display()));
    assert_eq!(normalize_for_reparse_query(&junc_slash), junc);
    assert_eq!(normalize_for_reparse_query(&junc_dot), junc);
    assert_eq!(normalize_for_reparse_query(&junc_ext_slash), junc_ext);
    assert_eq!(normalize_for_reparse_query(Path::new(r"C:\")), PathBuf::from(r"C:\"));
    assert_eq!(normalize_for_reparse_query(Path::new(r"\\?\C:\")), PathBuf::from(r"\\?\C:\"));
    assert_eq!(
        normalize_for_reparse_query(Path::new(r"\\server\share\")),
        PathBuf::from(r"\\server\share\")
    );
    assert!(
        is_link_reparse_point(&junc_slash),
        "trailing backslash must NOT bypass junction detection"
    );
    assert!(
        is_link_reparse_point(&junc_dot),
        "trailing `\\.` must NOT bypass junction detection"
    );
    assert!(
        is_link_reparse_point(&junc_ext),
        "`\\\\?\\` extended path must NOT bypass junction detection"
    );
    assert!(
        is_link_reparse_point(&junc_ext_slash),
        "`\\\\?\\...\\` extended path with trailing slash must NOT bypass junction detection"
    );
    assert_eq!(query_reparse_tag(&junc_slash), Some(IO_REPARSE_TAG_MOUNT_POINT));
    assert_eq!(resolve_saves_dir(&junc_slash, None), None);
    assert_eq!(resolve_saves_dir(&junc_dot, None), None);

    // Dangling junction (`!junc.exists()` after deleting target) MUST fail closed in `dir_has_any_entries`!
    fs::remove_dir_all(&real_dir).unwrap();
    assert!(!junc.exists());
    assert!(
        dir_has_any_entries(&junc),
        "dangling junction must fail closed as non-empty in dir_has_any_entries"
    );
    let _ = fs::remove_dir(&junc);
}

#[test]
fn saves_resolver_deep_bfs_upward_walk_loose_folder_and_read_only_inside_game_dir() {
    let sb = TestSandbox::new("saves_v23");
    let now = std::time::SystemTime::now();

    // 1. 3-level nested extracted launcher folder (`Outer\Archive\OldLarp\data\7952987A\saves\...`)
    let outer = sb.path().join("OuterDownload");
    let nested_launcher = outer.join("Archive").join("OldLarp");
    write_mock_save_file(&nested_launcher, "SARC0000~nested", b"NESTED_3_LEVELS", now);
    let expected_nested = nested_launcher.join("data").join(SAVE_TITLE_ID).join("saves");
    assert_eq!(
        resolve_saves_dir(&outer, None),
        Some(expected_nested.clone()),
        "bounded BFS must resolve 3-level nested launcher folder"
    );

    // 2. Deep upward walk (4 levels inside `saves`: `...\saves\0009000000000001\00000000-...\Player~0001\v465`)
    let deep_root = sb.path().join("DeepLauncher");
    let deep_saves = deep_root.join("data").join(SAVE_TITLE_ID).join("saves");
    let deep_v465 = deep_saves
        .join(SAVE_PROFILE_DIR)
        .join(SAVE_CONTAINER_GUID)
        .join("Player~0001")
        .join("v465");
    fs::create_dir_all(&deep_v465).unwrap();
    fs::write(deep_v465.join("slot.bin"), b"DEEP_SAVE_SLOT").unwrap();
    assert_eq!(
        resolve_saves_dir(&deep_v465, None),
        Some(deep_saves.clone()),
        "picking v465 (4 levels deep) must walk up to `saves` root"
    );
    assert_eq!(
        resolve_saves_dir(&deep_saves.join(SAVE_PROFILE_DIR).join(SAVE_CONTAINER_GUID), None),
        Some(deep_saves.clone()),
        "picking container GUID must walk up to `saves` root"
    );
    assert_eq!(
        resolve_saves_dir(&deep_saves.join(SAVE_PROFILE_DIR), None),
        Some(deep_saves.clone()),
        "picking profile dir must walk up to `saves` root"
    );

    // 3. Loose single save folder containing ONLY `SARC*` / `v465` files (no `0009000000000001` ancestor)
    let loose = sb.path().join("LooseSaveDrop");
    fs::create_dir_all(&loose).unwrap();
    fs::write(loose.join("SARC0000~loose"), b"LOOSE_SAVE_BYTES").unwrap();
    fs::write(loose.join("v465"), b"LOOSE_V465_BYTES").unwrap();
    assert_eq!(resolve_saves_dir(&loose, None), Some(loose.clone()));

    // 4. Read-only import from an old launcher stored INSIDE `game_dir` succeeds without touching `game_dir`
    let game_dir = sb.path().join("GameInstall");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("game_scarlett_master.exe"), b"GAME_EXE").unwrap();
    let old_inside_game = game_dir.join("OldVODKA");
    write_mock_save_file(&old_inside_game, "SARC0002~inside_game", b"OLD_SAVE_IN_GAME_DIR", now);
    let expected_in_game = old_inside_game.join("data").join(SAVE_TITLE_ID).join("saves");
    assert_eq!(
        resolve_saves_dir(&old_inside_game, Some(&game_dir)),
        Some(expected_in_game.clone())
    );

    let ws_root = sb.path().join("LivingPrismManaged");
    fs::create_dir_all(ws_root.join("runtime")).unwrap();
    let ws = WorkspacePaths::from_root(&ws_root);
    let rep = import_saves_from(&ws, &old_inside_game, Some(&game_dir))
        .expect("read-only import from inside game_dir must succeed");
    assert_eq!(rep.files_copied, 1);
    assert_eq!(rep.source_label, "OldVODKA");
    assert_eq!(
        fs::read(
            ws_root
                .join("data")
                .join(SAVE_TITLE_ID)
                .join("saves")
                .join(SAVE_PROFILE_DIR)
                .join(SAVE_CONTAINER_GUID)
                .join("SARC0002~inside_game")
        )
        .unwrap(),
        b"OLD_SAVE_IN_GAME_DIR"
    );
    // Original source inside game_dir remains untouched!
    assert_eq!(
        fs::read(
            expected_in_game
                .join(SAVE_PROFILE_DIR)
                .join(SAVE_CONTAINER_GUID)
                .join("SARC0002~inside_game")
        )
        .unwrap(),
        b"OLD_SAVE_IN_GAME_DIR"
    );
    // Destination workspace overlapping `game_dir` MUST STILL be refused!
    let bad_ws = WorkspacePaths::from_root(&game_dir);
    assert!(
        import_saves_from(&bad_ws, &loose, Some(&game_dir)).is_err(),
        "import destination overlapping game_dir must remain strictly refused"
    );

    // 5. BFS skips NTFS junctions placed inside the scanned tree!
    let bfs_junc_root = sb.path().join("BfsWithJunction");
    fs::create_dir_all(&bfs_junc_root).unwrap();
    let junc_child = bfs_junc_root.join("LinkedOldLarp");
    let st = std::process::Command::new("cmd.exe")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc_child.to_string_lossy(),
            &nested_launcher.to_string_lossy(),
        ])
        .status()
        .expect("mklink /J");
    assert!(st.success());
    assert_eq!(
        resolve_saves_dir(&bfs_junc_root, None),
        None,
        "BFS must never traverse into an NTFS junction"
    );
    let _ = fs::remove_dir(&junc_child);
}

#[test]
fn launch_options_default_frame_rate_does_not_inject_60fps_cap() {
    assert_eq!(LaunchOptions::default().frame_rate, "default");
    assert_eq!(parse_options_ini("").expect("empty options.ini").frame_rate, "default");

    let sb = TestSandbox::new("launch_default_fps");
    let game_dir = sb.path().join("Game");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("game_scarlett_master.exe"), "stub").unwrap();
    sb.write(r"runtime\LivingPrismEngine.exe", "stub");
    sb.write("game-dir.txt", &format!("{}\r\n", game_dir.display()));

    // Without options.ini: LARP_FRAME_RATE MUST NOT be injected (so settings.ini 120/240 FPS works!).
    let plan_no_opt = build_direct_larp_launch_plan(sb.path(), ConsoleProfile::SeriesX)
        .expect("plan without options.ini");
    assert!(
        !plan_no_opt
            .env
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("LARP_FRAME_RATE")),
        "missing options.ini must NOT inject LARP_FRAME_RATE=60"
    );

    // With options.ini `frame_rate = default`: LARP_FRAME_RATE MUST NOT be injected.
    sb.write("options.ini", "frame_rate = default\r\n");
    let plan_def = build_direct_larp_launch_plan(sb.path(), ConsoleProfile::SeriesX)
        .expect("plan with frame_rate=default");
    assert!(
        !plan_def
            .env
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("LARP_FRAME_RATE")),
        "frame_rate=default must NOT inject LARP_FRAME_RATE"
    );

    // Explicit override `frame_rate = 120` continues to inject LARP_FRAME_RATE=120 cleanly.
    sb.write("options.ini", "frame_rate = 120\r\n");
    let plan_120 = build_direct_larp_launch_plan(sb.path(), ConsoleProfile::SeriesX)
        .expect("plan with frame_rate=120");
    assert!(
        plan_120
            .env
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("LARP_FRAME_RATE") && v == "120")
    );
}

#[test]
fn upscaler_sharpening_sanitizer_snaps_invalid_values_on_save_and_preserves_valid() {
    for valid in [
        "default", "off", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1",
    ] {
        assert!(is_valid_upscaler_sharpening(valid), "{valid} must be valid");
        assert_eq!(sanitize_upscaler_sharpening(valid), valid);
    }
    for invalid in ["0.15", "0.25", "0.0", "1.0", "1.5", "OFF", "bogus"] {
        assert!(!is_valid_upscaler_sharpening(invalid), "{invalid} must be invalid");
    }
    assert_eq!(sanitize_upscaler_sharpening("0.15"), "0.2");
    assert_eq!(sanitize_upscaler_sharpening("0.25"), "0.3");
    assert_eq!(sanitize_upscaler_sharpening("0.0"), "off");
    assert_eq!(sanitize_upscaler_sharpening("0.04"), "off");
    assert_eq!(sanitize_upscaler_sharpening("1.0"), "1");
    assert_eq!(sanitize_upscaler_sharpening("1.5"), "1");
    assert_eq!(sanitize_upscaler_sharpening("OFF"), "off");
    assert_eq!(sanitize_upscaler_sharpening("bogus"), "default");

    // Integration: `apply_graphics_settings` snaps invalid `0.15` -> `0.2`, while keeping valid `0.4`.
    let sb = TestSandbox::new("sharpening_sanitize");
    let ini = sb.write(
        r"data\7952987A\settings.ini",
        "[picture]\r\nupscaler_sharpening = 0.15\r\n",
    );
    let specs = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2C05,
        gpu_name: "NVIDIA GeForce RTX 5070 Ti",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 240,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    let absent = amdnr_absent_status();
    let gfx = GraphicsSettings::from_preset(&specs, Preset::Balanced, &absent);
    apply_graphics_settings(sb.path(), &gfx, &specs, &absent).expect("apply graphics");
    let saved = fs::read_to_string(&ini).unwrap();
    assert_eq!(
        read_ini_value(&saved, "picture", "upscaler_sharpening").as_deref(),
        Some("0.2")
    );
    assert_eq!(
        read_ini_value(&saved, "picture", "frame_generator").as_deref(),
        Some("dlss")
    );

    // Valid sharpening (`0.4`) stays untouched on `apply_recommendation`, while `0.25` snaps to `0.3`.
    fs::write(&ini, "[picture]\r\nupscaler_sharpening = 0.25\r\n").unwrap();
    let rec = recommend(&specs, Preset::Balanced, &absent);
    apply_recommendation(sb.path(), &rec, &absent).expect("apply recommendation");
    let saved2 = fs::read_to_string(&ini).unwrap();
    assert_eq!(
        read_ini_value(&saved2, "picture", "upscaler_sharpening").as_deref(),
        Some("0.3")
    );
}

#[test]
fn nvidia_rtx_50_40_30_20_and_gtx_10_recommendations_badges_and_banner_logic() {
    let absent = amdnr_absent_status();

    // 1. RTX 50 (Blackwell): 5070 Ti 16 GB @ 240Hz vs 60Hz, and 5060 8 GB
    let rtx5070ti_240 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2C05,
        gpu_name: "NVIDIA GeForce RTX 5070 Ti",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 240,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
        let rec = recommend(&rtx5070ti_240, preset, &absent);
        assert_eq!(rec.verified_profile_en.as_deref(), Some("Verified Profile: RTX 5070 Ti"));
        assert_eq!(rec.console_profile, ConsoleProfile::SeriesX);
        assert_eq!(find_ini(&rec.settings_ini, "picture", "upscaler"), Some("dlss"));
        assert_eq!(
            find_ini(&rec.settings_ini, "picture", "reflex"),
            Some("on"),
            "RTX 50 must NEVER use reflex=boost"
        );
        assert_eq!(find_ini(&rec.settings_ini, "picture", "frame_generator"), Some("dlss"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_KEPT_MIPS_MB"), Some("256"));
    }
    assert_eq!(
        find_ini(&recommend(&rtx5070ti_240, Preset::Balanced, &absent).settings_ini, "picture", "frame_generation"),
        Some("off")
    );
    assert_eq!(
        find_ini(&recommend(&rtx5070ti_240, Preset::MaxFps, &absent).settings_ini, "picture", "frame_generation"),
        Some("off")
    );
    let rtx5070ti_60 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2C05,
        gpu_name: "NVIDIA GeForce RTX 5070 Ti",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 60,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    assert_eq!(
        find_ini(&recommend(&rtx5070ti_60, Preset::Balanced, &absent).settings_ini, "picture", "frame_generation"),
        Some("off")
    );
    let rtx5060_8g = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2D04,
        gpu_name: "NVIDIA GeForce RTX 5060",
        vram_mb: 8_192,
        ram_total_mb: 16_384,
        hz: 144,
        free_disk_mb: 120_000,
        is_x3d: false,
    });
    let r5060 = recommend(&rtx5060_8g, Preset::Balanced, &absent);
    assert_eq!(r5060.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(r5060.verified_profile_en.as_deref(), Some("Verified Profile: RTX 5060"));
    assert_eq!(find_ps1(&r5060.user_ps1_vars, "LARP_KEPT_MIPS_MB"), Some("128"));

    // 2. RTX 40 (Ada): 4090 24 GB & 4060 8 GB
    let rtx4090 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2684,
        gpu_name: "NVIDIA GeForce RTX 4090",
        vram_mb: 24_576,
        ram_total_mb: 65_536,
        hz: 240,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    let r4090_bal = recommend(&rtx4090, Preset::Balanced, &absent);
    assert_eq!(r4090_bal.verified_profile_en.as_deref(), Some("Verified Profile: RTX 4090"));
    assert_eq!(r4090_bal.console_profile, ConsoleProfile::SeriesX);
    assert_eq!(find_ini(&r4090_bal.settings_ini, "picture", "reflex"), Some("on"));
    assert_eq!(find_ini(&r4090_bal.settings_ini, "picture", "frame_generator"), Some("dlss"));
    assert_eq!(find_ini(&r4090_bal.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r4090_bal.settings_ini, "picture", "sync_interval"), Some("1"));
    assert_eq!(find_ps1(&r4090_bal.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));
    assert_eq!(find_ps1(&r4090_bal.user_ps1_vars, "LARP_KEPT_MIPS_MB"), Some("256"));
    assert_eq!(
        find_ini(&recommend(&rtx4090, Preset::MaxFps, &absent).settings_ini, "picture", "frame_generation"),
        Some("off")
    );

    let rtx4060 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2882,
        gpu_name: "NVIDIA GeForce RTX 4060",
        vram_mb: 8_192,
        ram_total_mb: 16_384,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    let r4060_bal = recommend(&rtx4060, Preset::Balanced, &absent);
    assert_eq!(r4060_bal.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(r4060_bal.verified_profile_en.as_deref(), Some("Verified Profile: RTX 4060"));
    assert_eq!(find_ps1(&r4060_bal.user_ps1_vars, "LARP_KEPT_MIPS_MB"), Some("128"));

    // 3. RTX 30 (Ampere): 3080 10 GB (Series S, 128 MB mips) & 3090 24 GB (Series X, 256 MB mips) -> FSR FG!
    let rtx3080 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2206,
        gpu_name: "NVIDIA GeForce RTX 3080",
        vram_mb: 10_240,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    let r3080_bal = recommend(&rtx3080, Preset::Balanced, &absent);
    assert_eq!(r3080_bal.verified_profile_en.as_deref(), Some("Verified Profile: RTX 3080"));
    assert_eq!(r3080_bal.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(find_ini(&r3080_bal.settings_ini, "picture", "upscaler"), Some("dlss"));
    assert_eq!(find_ini(&r3080_bal.settings_ini, "picture", "reflex"), Some("on"));
    assert_eq!(find_ini(&r3080_bal.settings_ini, "picture", "frame_generator"), Some("fsr"));
    assert_eq!(find_ini(&r3080_bal.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r3080_bal.settings_ini, "picture", "sync_interval"), Some("1"));
    assert_eq!(find_ps1(&r3080_bal.user_ps1_vars, "LARP_KEPT_MIPS_MB"), Some("128"));
    assert_eq!(find_ps1(&r3080_bal.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));
    assert_eq!(find_ps1(&r3080_bal.user_ps1_vars, "LARP_HOST_FLOAT"), None);
    assert_eq!(find_ps1(&r3080_bal.user_ps1_vars, "LARP_CVV"), Some("1"));
    assert_eq!(
        find_ini(&recommend(&rtx3080, Preset::MaxFps, &absent).settings_ini, "picture", "frame_generation"),
        Some("off")
    );

    let rtx3090 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2204,
        gpu_name: "NVIDIA GeForce RTX 3090",
        vram_mb: 24_576,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    let r3090_bal = recommend(&rtx3090, Preset::Balanced, &absent);
    assert_eq!(r3090_bal.verified_profile_en.as_deref(), Some("Verified Profile: RTX 3090"));
    assert_eq!(r3090_bal.console_profile, ConsoleProfile::SeriesX);
    assert_eq!(find_ini(&r3090_bal.settings_ini, "picture", "frame_generator"), Some("fsr"));
    assert_eq!(find_ps1(&r3090_bal.user_ps1_vars, "LARP_KEPT_MIPS_MB"), Some("256"));

    // 4. RTX 20 (Turing): 2070 SUPER 8 GB -> performance (MaxFps), balanced (Balanced), RR=off even on UltraRr, FSR FG
    let rtx2070s = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x1E84,
        gpu_name: "NVIDIA GeForce RTX 2070 SUPER",
        vram_mb: 8_192,
        ram_total_mb: 16_384,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    let r20_max = recommend(&rtx2070s, Preset::MaxFps, &absent);
    let r20_bal = recommend(&rtx2070s, Preset::Balanced, &absent);
    let r20_rr = recommend(&rtx2070s, Preset::UltraRr, &absent);
    assert_eq!(r20_bal.verified_profile_en.as_deref(), Some("Verified Profile: RTX 2070 SUPER"));
    assert_eq!(r20_bal.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(find_ini(&r20_max.settings_ini, "picture", "upscaler_mode"), Some("performance"));
    assert_eq!(find_ini(&r20_bal.settings_ini, "picture", "upscaler_mode"), Some("balanced"));
    assert_eq!(find_ini(&r20_bal.settings_ini, "picture", "reflex"), Some("on"));
    assert_eq!(find_ini(&r20_bal.settings_ini, "picture", "frame_generator"), Some("fsr"));
    assert_eq!(find_ini(&r20_bal.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r20_bal.settings_ini, "picture", "sync_interval"), Some("1"));
    assert_eq!(find_ps1(&r20_bal.user_ps1_vars, "LARP_DLSS_PRESET"), Some("E"));
    assert_eq!(find_ps1(&r20_bal.user_ps1_vars, "LARP_HOST_FLOAT"), None);
    assert_eq!(find_ps1(&r20_bal.user_ps1_vars, "LARP_CVV"), Some("1"));
    assert_eq!(
        find_ini(&r20_rr.settings_ini, "picture", "ray_reconstruction"),
        Some("off"),
        "Turing (RTX 20) must keep ray_reconstruction=off even on UltraRr"
    );
    assert_eq!(find_ps1(&r20_bal.user_ps1_vars, "LARP_KEPT_MIPS_MB"), Some("128"));

    // 5. GTX 10 (NvidiaOlderUnsupported): honest DXR 1.1 + Mesh Shaders (exit 78) warning in EN & AR
    let gtx1080 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x1B06,
        gpu_name: "NVIDIA GeForce GTX 1080 Ti",
        vram_mb: 11_264,
        ram_total_mb: 16_384,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    let rgtx = recommend(&gtx1080, Preset::Balanced, &absent);
    assert!(rgtx.warnings_en.iter().any(|w| w.contains("DXR 1.1") && w.contains("Mesh Shaders") && w.contains("exit 78")));
    assert!(rgtx.warnings_ar.iter().any(|w| w.contains("DXR 1.1") && w.contains("Mesh Shaders") && w.contains("exit 78")));
    assert_eq!(find_ini(&rgtx.settings_ini, "picture", "upscaler"), Some("fsr"));
    assert_eq!(find_ini(&rgtx.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&rgtx.settings_ini, "picture", "ray_reconstruction"), Some("off"));
    assert_eq!(find_ps1(&rgtx.user_ps1_vars, "LARP_DLSS_PRESET"), None);
    assert_eq!(find_ps1(&rgtx.user_ps1_vars, "LARP_HOST_FLOAT"), None);
    assert_eq!(find_ps1(&rgtx.user_ps1_vars, "LARP_CVV"), None);

    // 6. Play-tab NVIDIA 2048 MB Shader Heap banner condition check
    let sb = TestSandbox::new("nv_heap_banner_logic");
    sb.write(r"runtime\LivingPrismEngine.exe", "MZ_FAKE");
    sb.write(r"runtime\D3D12\D3D12Core.dll", "MZ_FAKE");
    sb.write(r"runtime\fsr\amd_fidelityfx_loader_dx12.dll", "MZ_FAKE");
    sb.write(r"runtime\fsr\amd_fidelityfx_upscaler_dx12.dll", "MZ_FAKE");
    sb.write(r"runtime\fsr\amd_fidelityfx_framegeneration_dx12.dll", "MZ_FAKE");
    sb.write(r"runtime\dlss\nvngx_dlss.dll", "MZ_FAKE");
    sb.write(r"runtime\dlss\nvngx_dlssd.dll", "MZ_FAKE");
    sb.write(r"runtime\dlss\nvngx_dlssg.dll", "MZ_FAKE");

    let mut ui = UiState::load_read_only(sb.path().to_path_buf(), Lang::En);
    assert_eq!(
        ui.nv_shader_heap_mb, None,
        "UiState::load_read_only must stay non-blocking (nv_shader_heap_mb = None)"
    );
    ui.specs = rtx5070ti_240;
    ui.nv_shader_heap_mb = Some(512);
    assert!(ui.needs_nvidia_heap_banner(), "512 MiB on NVIDIA must show banner");
    ui.nv_shader_heap_mb = Some(1024);
    assert!(ui.needs_nvidia_heap_banner(), "1024 MiB on NVIDIA must show banner");
    ui.nv_shader_heap_mb = None;
    assert!(ui.needs_nvidia_heap_banner(), "unknown heap on NVIDIA with engine must show banner");
    ui.nv_shader_heap_mb = Some(2048);
    assert!(!ui.needs_nvidia_heap_banner(), "2048 MiB on NVIDIA must hide banner");
    ui.nv_shader_heap_mb = Some(512);
    ui.specs.gpu.vendor = GpuVendor::Amd;
    assert!(!ui.needs_nvidia_heap_banner(), "AMD must never show NVIDIA heap banner");
}

#[test]
fn parse_nvidia_shader_heap_mb_parses_all_formats_and_ignores_usage() {
    assert_eq!(parse_nvidia_shader_heap_mb("Current shader heap: 512 MiB\r\n"), Some(512));
    assert_eq!(
        parse_nvidia_shader_heap_mb("Current: 512 MiB (recommended: 2048 MiB — run --mb 2048)"),
        Some(512)
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("GPU: RTX 5070 Ti (16384 MB VRAM)\nShader heap size: 1024 MiB"),
        Some(1024)
    );
    assert_eq!(parse_nvidia_shader_heap_mb("NVIDIA profile: 2048 MiB (0x800)"), Some(2048));
    assert_eq!(parse_nvidia_shader_heap_mb("2048MB"), Some(2048));
    assert_eq!(parse_nvidia_shader_heap_mb("512 MB"), Some(512));
    assert_eq!(
        parse_nvidia_shader_heap_mb("Usage: LivingPrismEngine nv-profile --mb 2048"),
        None
    );
    assert_eq!(parse_nvidia_shader_heap_mb("Error: NVAPI not available"), None);
    assert_eq!(
        parse_nvidia_shader_heap_mb("Error: shader heap 512 MiB not accessible"),
        None
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("Failed to read driver profile (512 MiB fallback)"),
        None
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("Profile not found; recommended 2048 MiB"),
        None
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("Shader heap not set — pass --mb 2048 (2048 MiB)"),
        None
    );
    assert_eq!(parse_nvidia_shader_heap_mb("Recommended: 2048 MiB"), None);
    assert_eq!(
        parse_nvidia_shader_heap_mb("Run nv-profile --mb 2048 MiB to raise heap"),
        None
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("Shader heap: 1024 MiB; pass --mb 2048 to raise"),
        Some(1024)
    );
    assert_eq!(parse_nvidia_shader_heap_mb(""), None);
    assert_eq!(
        probe_nvidia_shader_heap_mb(Path::new(r"Z:\nonexistent_livingprism_engine.exe")),
        None
    );
    // Real executable that exits non-zero on `nv-profile` arg must return `None`.
    let where_exe = Path::new(r"C:\Windows\System32\where.exe");
    if where_exe.is_file() {
        assert_eq!(probe_nvidia_shader_heap_mb(where_exe), None);
    }
}

#[test]
fn saves_import_enforces_gta6_hierarchy_blocks_desktop_sweep_tightens_version_slots_and_prefers_newest_bfs() {
    let sb = TestSandbox::new("saves_hierarchy_v23");
    let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_760_000_000);
    let older = base + std::time::Duration::from_secs(100);
    let newer = base + std::time::Duration::from_secs(500);

    // 1. Tightened `is_version_slot_name`: ONLY extensionless `v<digits>` or `.bin`/`.sav`/`.dat`!
    for ok_slot in ["v465", "v1", "v465.bin", "v465.sav", "v465.dat", "V12.BIN"] {
        assert!(is_version_slot_name(ok_slot), "{ok_slot} must match");
    }
    for bad_slot in ["v1.pdf", "v2.mp4", "v2025.zip", "v1.txt", "v", "v123456", "v1.tar.gz"] {
        assert!(!is_version_slot_name(bad_slot), "{bad_slot} must NOT match");
    }
    let docs_folder = sb.path().join("DocsWithVersionFiles");
    fs::create_dir_all(&docs_folder).unwrap();
    fs::write(docs_folder.join("v1.pdf"), b"%PDF-1.4").unwrap();
    fs::write(docs_folder.join("v2.mp4"), b"MP4_DATA").unwrap();
    fs::write(docs_folder.join("v2025.zip"), b"PK_DATA").unwrap();
    assert_eq!(
        resolve_saves_dir(&docs_folder, None),
        None,
        "folder with only v1.pdf/v2.mp4/v2025.zip must NEVER be accepted as saves"
    );

    // 2. Full `import_saves_from` on `LooseSaveDrop` -> lands under `saves\0009000000000001\00000000-...\`!
    let loose = sb.path().join("LooseSaveDrop");
    fs::create_dir_all(&loose).unwrap();
    fs::write(loose.join("SARC0000~loose"), b"LOOSE_SARC").unwrap();
    fs::write(loose.join("v465"), b"LOOSE_V465").unwrap();

    let ws_a_root = sb.path().join("WsLoose");
    fs::create_dir_all(ws_a_root.join("runtime")).unwrap();
    let ws_a = WorkspacePaths::from_root(&ws_a_root);
    let rep_a = import_saves_from(&ws_a, &loose, None).expect("import loose save drop");
    assert_eq!(rep_a.files_copied, 2);
    let dst_container_a = ws_a_root
        .join("data")
        .join(SAVE_TITLE_ID)
        .join("saves")
        .join(SAVE_PROFILE_DIR)
        .join(SAVE_CONTAINER_GUID);
    assert_eq!(fs::read(dst_container_a.join("SARC0000~loose")).unwrap(), b"LOOSE_SARC");
    assert_eq!(fs::read(dst_container_a.join("v465")).unwrap(), b"LOOSE_V465");

    // 3. Full `import_saves_from` on standalone `00000000-0000-0000-0000-00007952987a` -> lands under `saves\0009000000000001\00000000-...\`!
    let standalone_cont = sb.path().join("Exports").join(SAVE_CONTAINER_GUID);
    fs::create_dir_all(&standalone_cont).unwrap();
    fs::write(standalone_cont.join("SARC0001~cont"), b"CONT_SAVE").unwrap();

    let ws_b_root = sb.path().join("WsContainer");
    fs::create_dir_all(ws_b_root.join("runtime")).unwrap();
    let ws_b = WorkspacePaths::from_root(&ws_b_root);
    let rep_b = import_saves_from(&ws_b, &standalone_cont, None).expect("import standalone container");
    assert_eq!(rep_b.files_copied, 1);
    assert_eq!(
        fs::read(
            ws_b_root
                .join("data")
                .join(SAVE_TITLE_ID)
                .join("saves")
                .join(SAVE_PROFILE_DIR)
                .join(SAVE_CONTAINER_GUID)
                .join("SARC0001~cont")
        )
        .unwrap(),
        b"CONT_SAVE"
    );

    // 4. `FakeDesktop\0009000000000001` sitting right beside `FakeDesktop\taxes.pdf`!
    //    Picking `FakeDesktop`, `0009000000000001`, OR deep `v465` MUST resolve strictly to
    //    `FakeDesktop\0009000000000001` (NEVER `FakeDesktop`), NEVER copy `taxes.pdf`, and land
    //    in valid `data\7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\...`!
    let fake_desktop = sb.path().join("FakeDesktop");
    let desk_profile = fake_desktop.join(SAVE_PROFILE_DIR);
    let desk_v465 = desk_profile
        .join(SAVE_CONTAINER_GUID)
        .join("Player~0001")
        .join("v465");
    fs::create_dir_all(&desk_v465).unwrap();
    fs::write(desk_v465.join("slot.bin"), b"DESKTOP_SAVE_DATA").unwrap();
    fs::write(fake_desktop.join("taxes.pdf"), b"SECRET_TAX_RETURN_DO_NOT_COPY").unwrap();

    assert_eq!(resolve_saves_dir(&fake_desktop, None), Some(desk_profile.clone()));
    assert_eq!(resolve_saves_dir(&desk_profile, None), Some(desk_profile.clone()));
    assert_eq!(resolve_saves_dir(&desk_v465, None), Some(desk_profile.clone()));

    let ws_c_root = sb.path().join("WsDesktopSafe");
    fs::create_dir_all(ws_c_root.join("runtime")).unwrap();
    let ws_c = WorkspacePaths::from_root(&ws_c_root);
    let rep_c = import_saves_from(&ws_c, &desk_v465, None).expect("import from desktop profile");
    assert_eq!(rep_c.files_copied, 1);
    let dst_c_saves = ws_c_root.join("data").join(SAVE_TITLE_ID).join("saves");
    assert_eq!(
        fs::read(
            dst_c_saves
                .join(SAVE_PROFILE_DIR)
                .join(SAVE_CONTAINER_GUID)
                .join("Player~0001")
                .join("v465")
                .join("slot.bin")
        )
        .unwrap(),
        b"DESKTOP_SAVE_DATA"
    );
    assert!(
        !dst_c_saves.join("taxes.pdf").exists()
            && !dst_c_saves.join(SAVE_PROFILE_DIR).join("taxes.pdf").exists(),
        "taxes.pdf on FakeDesktop must NEVER be copied"
    );

    // 4b. Standalone `Player~0001` folder containing `v465` lands under `...\00000000-...\Player~0001\v465`!
    let standalone_player = sb.path().join("PlayerDrop").join("Player~0001");
    fs::create_dir_all(&standalone_player).unwrap();
    fs::write(standalone_player.join("v465"), b"PLAYER_SLOT_V465").unwrap();
    let ws_d_root = sb.path().join("WsPlayer");
    fs::create_dir_all(ws_d_root.join("runtime")).unwrap();
    let ws_d = WorkspacePaths::from_root(&ws_d_root);
    let rep_d = import_saves_from(&ws_d, &standalone_player, None).expect("import standalone Player~0001");
    assert_eq!(rep_d.files_copied, 1);
    assert_eq!(
        fs::read(
            ws_d_root
                .join("data")
                .join(SAVE_TITLE_ID)
                .join("saves")
                .join(SAVE_PROFILE_DIR)
                .join(SAVE_CONTAINER_GUID)
                .join("Player~0001")
                .join("v465")
        )
        .unwrap(),
        b"PLAYER_SLOT_V465"
    );

    // 5. BFS Priority 4 (`data\7952987A\saves`) picks newest `mtime` rather than first alphabetically!
    let multi = sb.path().join("MultiLaunchers");
    let alpha_old = multi.join("AlphaOld");
    let zeta_new = multi.join("ZetaNew");
    write_mock_save_file(&alpha_old, "SARC0000~old", b"OLD_SAVE", older);
    write_mock_save_file(&zeta_new, "SARC0000~new", b"NEW_SAVE", newer);
    assert_eq!(
        resolve_saves_dir(&multi, None),
        Some(zeta_new.join("data").join(SAVE_TITLE_ID).join("saves")),
        "BFS must select newest mtime among Title-ID verified saves dirs"
    );
}

#[test]
fn lpbn01_bundle_extracts_seed_pipeline_lists_create_if_missing_without_overwriting_grown_lists() {
    let sb = TestSandbox::new("lpbn01_seed_pipelines");
    let mut stub = b"MZ_STUB_LIVINGPRISM_V23".to_vec();
    stub.resize(128, 0xAA);

    let seed_drawn = b"pipe_seed_001\r\npipe_seed_002\r\n";
    let seed_quad = b"quad_seed_001\r\n";

    let zip_v1 = build_multi_entry_zip(&[
        ("runtime/LivingPrismEngine.exe", 0, b"MZ_ENG_V1", b"MZ_ENG_V1", None),
        ("runtime/shader-replace/001.cso", 0, b"SH_V1", b"SH_V1", None),
        ("cache/pipelines/drawn-pipelines.txt", 0, seed_drawn, seed_drawn, None),
        ("cache/pipelines/quad-pipelines.txt", 0, seed_quad, seed_quad, None),
    ]);
    let (packed_v1, _) = append_bundle_to_stub(&stub, &zip_v1).expect("pack v1 with pipeline seeds");
    let exe_v1 = sb.path().join("LivingPrism_v1.exe");
    fs::write(&exe_v1, &packed_v1).unwrap();

    let ws_root = sb.path().join("ManagedWs");
    fs::create_dir_all(ws_root.join("runtime")).unwrap();
    let ws = WorkspacePaths::from_root(&ws_root);

    // 1. Fresh extract MUST write both seed pipeline lists into `cache\pipelines\`.
    let r1 = ensure_bundle_extracted(&exe_v1, &ws, false, |_, _, _, _| {}).expect("fresh extract");
    assert!(matches!(
        r1,
        ExtractReport::Extracted {
            extracted_files: 4,
            preserved_configs: 0,
            ..
        }
    ));
    let drawn_path = ws_root.join(r"cache\pipelines\drawn-pipelines.txt");
    let quad_path = ws_root.join(r"cache\pipelines\quad-pipelines.txt");
    assert_eq!(fs::read(&drawn_path).unwrap(), seed_drawn);
    assert_eq!(fs::read(&quad_path).unwrap(), seed_quad);

    // 2. Simulate user playing the game and growing their local pipeline lists.
    let grown_drawn = b"pipe_seed_001\r\npipe_seed_002\r\npipe_user_grown_999\r\n";
    let grown_quad = b"quad_seed_001\r\nquad_user_grown_888\r\n";
    fs::write(&drawn_path, grown_drawn).unwrap();
    fs::write(&quad_path, grown_quad).unwrap();

    // 3. Bundle v2 upgrade MUST update engine/shaders while preserving grown pipeline lists byte-for-byte!
    let zip_v2 = build_multi_entry_zip(&[
        ("runtime/LivingPrismEngine.exe", 0, b"MZ_ENG_V2", b"MZ_ENG_V2", None),
        ("runtime/shader-replace/001.cso", 0, b"SH_V2", b"SH_V2", None),
        ("cache/pipelines/drawn-pipelines.txt", 0, b"OVERWRITE_ATTEMPT", b"OVERWRITE_ATTEMPT", None),
        ("cache/pipelines/quad-pipelines.txt", 0, b"OVERWRITE_ATTEMPT", b"OVERWRITE_ATTEMPT", None),
    ]);
    let (packed_v2, _) = append_bundle_to_stub(&stub, &zip_v2).expect("pack v2");
    let exe_v2 = sb.path().join("LivingPrism_v2.exe");
    fs::write(&exe_v2, &packed_v2).unwrap();

    let r2 = ensure_bundle_extracted(&exe_v2, &ws, false, |_, _, _, _| {}).expect("upgrade v2");
    assert!(matches!(
        r2,
        ExtractReport::Extracted {
            extracted_files: 2,
            preserved_configs: 2,
            ..
        }
    ));
    assert_eq!(fs::read(ws_root.join(r"runtime\LivingPrismEngine.exe")).unwrap(), b"MZ_ENG_V2");
    assert_eq!(
        fs::read(&drawn_path).unwrap(),
        grown_drawn,
        "upgrade must NEVER overwrite existing drawn-pipelines.txt"
    );
    assert_eq!(
        fs::read(&quad_path).unwrap(),
        grown_quad,
        "upgrade must NEVER overwrite existing quad-pipelines.txt"
    );

    // 4. Arbitrary non-allowlisted `cache/...` paths MUST remain strictly rejected!
    let bad_cache_zip = build_multi_entry_zip(&[
        ("cache/pipelines/evil.dll", 0, b"NOPE", b"NOPE", None),
    ]);
    assert!(
        append_bundle_to_stub(&stub, &bad_cache_zip).is_err(),
        "non-allowlisted cache/ entry must still be refused"
    );
}

// ============================================================================
// 21. LivingPrism v2.3.1 — RTX 3060 12 GB Series S 60-FPS No-FG, DLSS Presets,
//     HOST_FLOAT + CVV, 4K Resolution Caps, 6 GB Texture Tier & Flagship Quality
// ============================================================================

#[test]
fn v231_nvidia_tiers_rtx_3060_12g_rtx_2060_6g_rtx_4060_rtx_5070_ti_and_gtx_10() {
    let absent = amdnr_absent_status();
    let uhd = DisplayInfo {
        width: 3840,
        height: 2160,
        refresh_hz: 120,
    };

    // 1. RTX 3060 12 GB on 4K TV -> Series S, FG OFF across ALL presets, 1920x1080 cap,
    //    LARP_DLSS_PRESET=K (Balanced/UltraRr) / E (MaxFps), sync_interval=1, CVV=1, reflex=on!
    let mut rtx3060_12g = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2504,
        gpu_name: "NVIDIA GeForce RTX 3060",
        vram_mb: 12_288,
        ram_total_mb: 16_384,
        hz: 120,
        free_disk_mb: 120_000,
        is_x3d: false,
    });
    rtx3060_12g.display = uhd;

    let r3060_bal = recommend(&rtx3060_12g, Preset::Balanced, &absent);
    let r3060_max = recommend(&rtx3060_12g, Preset::MaxFps, &absent);
    let r3060_rr = recommend(&rtx3060_12g, Preset::UltraRr, &absent);

    assert_eq!(r3060_bal.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(r3060_bal.verified_profile_en.as_deref(), Some("Verified Profile: RTX 3060"));
    assert_eq!(find_ini(&r3060_bal.settings_ini, "picture", "resolution"), Some("1920x1080"));
    assert_eq!(find_ini(&r3060_bal.settings_ini, "picture", "upscaler"), Some("dlss"));
    assert_eq!(find_ini(&r3060_bal.settings_ini, "picture", "upscaler_mode"), Some("balanced"));
    assert_eq!(find_ini(&r3060_bal.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r3060_bal.settings_ini, "picture", "sync_interval"), Some("1"));
    assert_eq!(find_ini(&r3060_bal.settings_ini, "picture", "reflex"), Some("on"));
    assert_eq!(find_ps1(&r3060_bal.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));
    assert_eq!(find_ps1(&r3060_bal.user_ps1_vars, "LARP_HOST_FLOAT"), None);
    assert_eq!(find_ps1(&r3060_bal.user_ps1_vars, "LARP_CVV"), Some("1"));
    assert_eq!(find_ps1(&r3060_bal.user_ps1_vars, "LARP_AUTO_FPS"), Some("0"));

    assert_eq!(r3060_max.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(find_ini(&r3060_max.settings_ini, "picture", "upscaler_mode"), Some("performance"));
    assert_eq!(find_ini(&r3060_max.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r3060_max.settings_ini, "picture", "sync_interval"), Some("1"));
    assert_eq!(find_ps1(&r3060_max.user_ps1_vars, "LARP_DLSS_PRESET"), Some("E"));
    assert_eq!(find_ps1(&r3060_max.user_ps1_vars, "LARP_HOST_FLOAT"), None);
    assert_eq!(find_ps1(&r3060_max.user_ps1_vars, "LARP_CVV"), Some("1"));

    assert_eq!(r3060_rr.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(find_ini(&r3060_rr.settings_ini, "picture", "upscaler_mode"), Some("balanced"));
    assert_eq!(find_ini(&r3060_rr.settings_ini, "picture", "ray_reconstruction"), Some("on"));
    assert_eq!(find_ini(&r3060_rr.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ps1(&r3060_rr.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));

    // 2. RTX 2060 6 GB -> Series S, texture_detail="2 levels down", FG=off, DLSS Preset E, 1080p cap!
    let mut rtx2060_6g = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x1F08,
        gpu_name: "NVIDIA GeForce RTX 2060",
        vram_mb: 6_144,
        ram_total_mb: 16_384,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    rtx2060_6g.display = uhd;
    let r2060 = recommend(&rtx2060_6g, Preset::Balanced, &absent);
    assert_eq!(r2060.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(find_ini(&r2060.settings_ini, "picture", "texture_detail"), Some("2 levels down"));
    assert_eq!(find_ini(&r2060.settings_ini, "picture", "resolution"), Some("1920x1080"));
    assert_eq!(find_ini(&r2060.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r2060.settings_ini, "picture", "sync_interval"), Some("1"));
    assert_eq!(find_ps1(&r2060.user_ps1_vars, "LARP_DLSS_PRESET"), Some("E"));
    assert_eq!(find_ps1(&r2060.user_ps1_vars, "LARP_HOST_FLOAT"), None);
    assert_eq!(find_ps1(&r2060.user_ps1_vars, "LARP_CVV"), Some("1"));

    // RTX 2080 Ti 11 GB -> Turing high-end gets Preset K on Balanced, E on MaxFps, FG=off, 1440p cap on 4K!
    let mut rtx2080ti = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x1E07,
        gpu_name: "NVIDIA GeForce RTX 2080 Ti",
        vram_mb: 11_264,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    rtx2080ti.display = uhd;
    let r2080ti_bal = recommend(&rtx2080ti, Preset::Balanced, &absent);
    let r2080ti_max = recommend(&rtx2080ti, Preset::MaxFps, &absent);
    assert_eq!(find_ini(&r2080ti_bal.settings_ini, "picture", "resolution"), Some("2560x1440"));
    assert_eq!(find_ini(&r2080ti_bal.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ps1(&r2080ti_bal.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));
    assert_eq!(find_ps1(&r2080ti_max.user_ps1_vars, "LARP_DLSS_PRESET"), Some("E"));

    // 3. RTX 4060 8 GB -> Series S, FG=off, Preset K, sync_interval=1, 4K capped to 1920x1080!
    let mut rtx4060_8g = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2882,
        gpu_name: "NVIDIA GeForce RTX 4060",
        vram_mb: 8_192,
        ram_total_mb: 16_384,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    rtx4060_8g.display = uhd;
    let r4060 = recommend(&rtx4060_8g, Preset::Balanced, &absent);
    assert_eq!(r4060.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(find_ini(&r4060.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r4060.settings_ini, "picture", "sync_interval"), Some("1"));
    assert_eq!(find_ini(&r4060.settings_ini, "picture", "resolution"), Some("1920x1080"));
    assert_eq!(find_ps1(&r4060.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));
    assert_eq!(find_ps1(&r4060.user_ps1_vars, "LARP_HOST_FLOAT"), None);
    assert_eq!(find_ps1(&r4060.user_ps1_vars, "LARP_CVV"), Some("1"));

    // RTX 4070 12 GB -> Series X, FG=off in Balanced (VODKA parity), Preset K, sync_interval=1, 4K capped to 2560x1440!
    let mut rtx4070 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2786,
        gpu_name: "NVIDIA GeForce RTX 4070",
        vram_mb: 12_288,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 150_000,
        is_x3d: false,
    });
    rtx4070.display = uhd;
    let r4070_bal = recommend(&rtx4070, Preset::Balanced, &absent);
    let r4070_max = recommend(&rtx4070, Preset::MaxFps, &absent);
    assert_eq!(r4070_bal.console_profile, ConsoleProfile::SeriesX);
    assert_eq!(find_ini(&r4070_bal.settings_ini, "picture", "frame_generator"), Some("dlss"));
    assert_eq!(find_ini(&r4070_bal.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r4070_bal.settings_ini, "picture", "sync_interval"), Some("1"));
    assert_eq!(find_ini(&r4070_bal.settings_ini, "picture", "resolution"), Some("2560x1440"));
    assert_eq!(find_ps1(&r4070_bal.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));
    assert_eq!(find_ps1(&r4070_max.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));

    // 4. Flagship RTX 5070 Ti 16 GB on 4K -> Series X, uncapped 4K, FG=off (VODKA parity), Preset K,
    //    sync_interval=1, CVV=1, reflex=on, AND clean console-balanced defaults (High moved to UltraRr)!
    let mut rtx5070ti = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2C05,
        gpu_name: "NVIDIA GeForce RTX 5070 Ti",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 240,
        free_disk_mb: 250_000,
        is_x3d: false,
    });
    rtx5070ti.display = DisplayInfo {
        width: 3840,
        height: 2160,
        refresh_hz: 240,
    };
    let r5070ti_bal = recommend(&rtx5070ti, Preset::Balanced, &absent);
    let r5070ti_max = recommend(&rtx5070ti, Preset::MaxFps, &absent);
    let r5070ti_ultra = recommend(&rtx5070ti, Preset::UltraRr, &absent);
    assert_eq!(r5070ti_bal.console_profile, ConsoleProfile::SeriesX);
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "picture", "resolution"), Some("3840x2160"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "picture", "frame_generator"), Some("dlss"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "picture", "sync_interval"), Some("1"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "picture", "reflex"), Some("on"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "untested", "lighting_quality"), Some("medium"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "untested", "global_illumination_quality"), Some("medium"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "untested", "reflection_quality"), Some("low"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "untested", "bvh_quality"), Some("medium"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "untested", "water_quality"), Some("medium"));
    assert_eq!(find_ini(&r5070ti_bal.settings_ini, "untested", "vrs_enabled"), Some("off"));
    assert_eq!(find_ps1(&r5070ti_bal.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));
    assert_eq!(find_ps1(&r5070ti_bal.user_ps1_vars, "LARP_HOST_FLOAT"), None);
    assert_eq!(find_ps1(&r5070ti_bal.user_ps1_vars, "LARP_CVV"), Some("1"));
    assert_eq!(find_ps1(&r5070ti_max.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"));
    assert_eq!(find_ini(&r5070ti_ultra.settings_ini, "untested", "lighting_quality"), Some("high"));
    assert_eq!(find_ini(&r5070ti_ultra.settings_ini, "untested", "global_illumination_quality"), Some("high"));
    assert_eq!(find_ini(&r5070ti_ultra.settings_ini, "untested", "reflection_quality"), Some("high"));

    // RTX 5060 8 GB -> Series S, FG=off, 4K capped to 1080p!
    let mut rtx5060 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2D04,
        gpu_name: "NVIDIA GeForce RTX 5060",
        vram_mb: 8_192,
        ram_total_mb: 16_384,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    rtx5060.display = uhd;
    let r5060 = recommend(&rtx5060, Preset::Balanced, &absent);
    assert_eq!(r5060.console_profile, ConsoleProfile::SeriesS);
    assert_eq!(find_ini(&r5060.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&r5060.settings_ini, "picture", "resolution"), Some("1920x1080"));
    assert_eq!(find_ini(&r5060.settings_ini, "untested", "lighting_quality"), Some("medium"));

    // 5. GTX 1080 Ti (unsupported) -> upscaler=fsr + DXR 1.1 / Mesh Shaders warning!
    let gtx1080ti = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x1B06,
        gpu_name: "NVIDIA GeForce GTX 1080 Ti",
        vram_mb: 11_264,
        ram_total_mb: 16_384,
        hz: 144,
        free_disk_mb: 100_000,
        is_x3d: false,
    });
    let rgtx = recommend(&gtx1080ti, Preset::Balanced, &absent);
    assert_eq!(find_ini(&rgtx.settings_ini, "picture", "upscaler"), Some("fsr"));
    assert_eq!(find_ini(&rgtx.settings_ini, "picture", "frame_generation"), Some("off"));
    assert!(!rgtx.warnings_en.is_empty());
    assert!(!rgtx.warnings_ar.is_empty());
}

// ============================================================================
// 22. LivingPrism v2.3.2 — Shader Prewarm Mode, Warm Pipeline Counter,
//     ArabicVice TranslateSubtitles Auto-Enable, LARP_MENU_LANG & Arabic UI
// ============================================================================

#[test]
fn v232_prewarm_mode_roundtrip_and_warm_manifest_pipeline_counter() {
    let sb = TestSandbox::new("v232_prewarm");
    sb.write(r"bin\LivingPrismEngine.exe", "engine");
    let game_dir = sb.path().join("GameInstall");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("game_scarlett_master.exe"), "game").unwrap();
    write_game_dir(sb.path(), &game_dir).unwrap();

    // 1. Default when user.ps1 & warm manifest are missing: "smart" & 0 cached pipelines.
    let st0 = inspect_engine_tweaks(sb.path());
    assert_eq!(st0.prewarm_mode, "smart");
    assert_eq!(st0.cached_warm_pipelines, 0);
    assert_eq!(count_cached_warm_pipelines(sb.path()), 0);
    assert_eq!(normalize_prewarm_mode("FULL"), "full");
    assert_eq!(normalize_prewarm_mode("smart"), "smart");
    assert_eq!(normalize_prewarm_mode("unknown_val"), "smart");

    // 2. Short (< 40 bytes) and header-only (40 bytes) top-level fallback manifests report 0 cleanly.
    sb.write_bytes(r"cache\pipelines\warm-manifest-v1.bin", &[0u8; 39]);
    assert_eq!(count_cached_warm_pipelines(sb.path()), 0);
    sb.write_bytes(r"cache\pipelines\warm-manifest-v1.bin", &[0u8; 40]);
    assert_eq!(count_cached_warm_pipelines(sb.path()), 0);

    // 3. Top-level fallback manifest (`cache\pipelines\warm-manifest-v1.bin`) works when no `blobs-*` dir exists.
    sb.write_bytes(r"cache\pipelines\warm-manifest-v1.bin", &vec![0xAAu8; 40 + 500 * 32]);
    assert_eq!(count_cached_warm_pipelines(sb.path()), 500);

    // 4. Real LivingPrismEngine layout: `cache\pipelines\blobs-windows-v1-<scope>-plain\warm-manifest-v1.bin`
    //    overrides the top-level fallback, and when multiple `blobs-*` scopes exist, newest mtime wins
    //    (tie-breaking by largest count).
    let old_manifest = sb.write_bytes(
        r"cache\pipelines\blobs-windows-v1-oldscope-plain\warm-manifest-v1.bin",
        &vec![0x11u8; 40 + 25_000 * 32],
    );
    let new_manifest = sb.write_bytes(
        r"cache\pipelines\blobs-windows-v1-amd9070xt-plain\warm-manifest-v1.bin",
        &vec![0x22u8; 40 + 14_197 * 32],
    );
    let t_old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let t_new = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_750_000_000);
    fs::File::options()
        .write(true)
        .open(&old_manifest)
        .unwrap()
        .set_modified(t_old)
        .unwrap();
    fs::File::options()
        .write(true)
        .open(&new_manifest)
        .unwrap()
        .set_modified(t_new)
        .unwrap();
    assert_eq!(
        count_cached_warm_pipelines(sb.path()),
        14_197,
        "most recently modified blobs-* manifest must win over older larger manifest"
    );
    assert_eq!(inspect_engine_tweaks(sb.path()).cached_warm_pipelines, 14_197);

    // Same-mtime tie-breaker picks the larger pipeline count.
    let tie_manifest = sb.write_bytes(
        r"cache\pipelines\blobs-windows-v1-tiescope-plain\warm-manifest-v1.bin",
        &vec![0x33u8; 40 + 19_000 * 32],
    );
    fs::File::options()
        .write(true)
        .open(&tie_manifest)
        .unwrap()
        .set_modified(t_new)
        .unwrap();
    assert_eq!(
        count_cached_warm_pipelines(sb.path()),
        19_000,
        "equal mtime tie-breaker must pick larger pipeline count"
    );

    // 5. NTFS junction on a `blobs-*` subdir MUST be skipped fail-closed (even if newer & larger).
    let outside_blobs = sb.path().join("OutsideBlobsTarget");
    fs::create_dir_all(&outside_blobs).unwrap();
    let junc_target_manifest = outside_blobs.join("warm-manifest-v1.bin");
    fs::write(&junc_target_manifest, vec![0x44u8; 40 + 99_999 * 32]).unwrap();
    let t_future = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
    fs::File::options()
        .write(true)
        .open(&junc_target_manifest)
        .unwrap()
        .set_modified(t_future)
        .unwrap();
    let junc_blobs = sb.path().join(r"cache\pipelines\blobs-windows-v1-junc-plain");
    let mk_sub = std::process::Command::new("cmd.exe")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc_blobs.to_string_lossy(),
            &outside_blobs.to_string_lossy(),
        ])
        .status()
        .expect("mklink /J blobs subdir");
    assert!(mk_sub.success(), "mklink /J for blobs subdir should succeed");
    assert_eq!(
        count_cached_warm_pipelines(sb.path()),
        19_000,
        "junctioned blobs-* subdir MUST be skipped fail-closed"
    );

    // And an NTFS junction on `cache\pipelines` itself MUST return 0 fail-closed.
    let sb_junc = TestSandbox::new("v232_prewarm_junc_root");
    fs::create_dir_all(sb_junc.path().join("cache")).unwrap();
    let junc_pipelines = sb_junc.path().join(r"cache\pipelines");
    let mk_root = std::process::Command::new("cmd.exe")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc_pipelines.to_string_lossy(),
            &outside_blobs.to_string_lossy(),
        ])
        .status()
        .expect("mklink /J pipelines root");
    assert!(mk_root.success(), "mklink /J for pipelines root should succeed");
    assert_eq!(
        count_cached_warm_pipelines(sb_junc.path()),
        0,
        "junctioned cache\\pipelines MUST fail closed to 0"
    );

    // 6. Switching to "full" persists losslessly in user.ps1 and forwards via LARP_PREWARM_MODE!
    sb.write("user.ps1", "# user comment\r\n$env:LARP_PACK_COPIES = '1'\r\n");
    assert_eq!(set_prewarm_mode(sb.path(), "full").unwrap(), "full");
    assert_eq!(inspect_engine_tweaks(sb.path()).prewarm_mode, "full");
    let ps1_full = fs::read_to_string(sb.path().join("user.ps1")).unwrap();
    assert!(ps1_full.contains("# user comment"));
    assert_eq!(read_ps1_env_value(&ps1_full, "LARP_PACK_COPIES").as_deref(), Some("1"));
    assert_eq!(read_ps1_env_value(&ps1_full, "LARP_PREWARM_MODE").as_deref(), Some("full"));

    let plan_full = build_direct_larp_launch_plan(sb.path(), ConsoleProfile::SeriesX).unwrap();
    assert_eq!(
        find_ps1(&plan_full.env, "LARP_PREWARM_MODE"),
        Some("full"),
        "LARP_PREWARM_MODE='full' must round-trip into DirectLaunchPlan env"
    );

    // 7. Switching back to "smart" updates cleanly and round-trips through runner.
    assert_eq!(set_prewarm_mode(sb.path(), "smart").unwrap(), "smart");
    assert_eq!(inspect_engine_tweaks(sb.path()).prewarm_mode, "smart");
    let plan_smart = build_direct_larp_launch_plan(sb.path(), ConsoleProfile::SeriesX).unwrap();
    assert_eq!(find_ps1(&plan_smart.env, "LARP_PREWARM_MODE"), Some("smart"));
}

#[test]
fn v232_sync_arabic_vice_subtitles_reconciles_losslessly_and_refuses_junctions() {
    let sb = TestSandbox::new("v232_sync_av_subs");

    // 1. Missing ArabicVice.ini -> clean no-op Ok(false).
    assert!(!sync_arabic_vice_subtitles(sb.path()).unwrap());

    // 2. Old ArabicVice.ini with Enabled = 0 -> must NOT flip TranslateSubtitles to 1
    //    when ArabicVice is disabled (preserves clean OFF state across upgrades/unpacks).
    let av_ini = sb.write(
        r"mods\ArabicVice\ArabicVice.ini",
        "; user header comment\r\n[General]\r\nEnabled = 0 ; keep disabled\r\nTranslateMenus = 1\r\nTranslateSubtitles = 0 ; legacy default\r\n\r\n[Font]\r\nFontName = Segoe UI\r\n",
    );
    assert!(
        !sync_arabic_vice_subtitles(sb.path()).unwrap(),
        "disabled ArabicVice must keep TranslateSubtitles = 0"
    );

    // 2b. Active ArabicVice (ArabicVice.dll + Enabled = 1) with TranslateSubtitles = 0 and
    //     NO HijaziSubs.asi -> reconciles 0 -> 1 while preserving FontName and comments losslessly!
    sb.write(r"mods\ArabicVice.dll", "ARABICVICE_DLL");
    fs::write(
        &av_ini,
        "; user header comment\r\n[General]\r\nEnabled = 1 ; active\r\nTranslateMenus = 1\r\nTranslateSubtitles = 0 ; legacy default\r\n\r\n[Font]\r\nFontName = Segoe UI\r\n",
    )
    .unwrap();
    assert!(
        sync_arabic_vice_subtitles(sb.path()).unwrap(),
        "must patch 0 -> 1 when ArabicVice is active and HijaziSubs.asi is absent"
    );
    let txt1 = fs::read_to_string(&av_ini).unwrap();
    assert!(txt1.contains("; user header comment"));
    assert_eq!(read_ini_value(&txt1, "General", "Enabled").as_deref(), Some("1"));
    assert_eq!(read_ini_value(&txt1, "General", "TranslateSubtitles").as_deref(), Some("1"));
    assert_eq!(read_ini_value(&txt1, "Font", "FontName").as_deref(), Some("Segoe UI"));
    assert!(txt1.contains("; legacy default"), "inline comment must be preserved");

    // Already in desired state -> strict no-op Ok(false).
    assert!(!sync_arabic_vice_subtitles(sb.path()).unwrap());

    // 3. With HijaziSubs.asi present -> reconciles 1 -> 0 while preserving Enabled & FontName!
    sb.write(r"mods\HijaziSubs.asi", "HIJAZISUBS");
    assert!(
        sync_arabic_vice_subtitles(sb.path()).unwrap(),
        "must patch 1 -> 0 when HijaziSubs.asi is present"
    );
    let txt2 = fs::read_to_string(&av_ini).unwrap();
    assert_eq!(read_ini_value(&txt2, "General", "Enabled").as_deref(), Some("1"));
    assert_eq!(read_ini_value(&txt2, "General", "TranslateSubtitles").as_deref(), Some("0"));
    assert_eq!(read_ini_value(&txt2, "Font", "FontName").as_deref(), Some("Segoe UI"));
    assert!(!sync_arabic_vice_subtitles(sb.path()).unwrap());

    // 4. ensure_first_run_settings reconciles ArabicVice.ini on brand-new install, and leaves
    //    manual edits untouched once settings.ini already exists!
    let sb_first = TestSandbox::new("v232_first_run_av");
    sb_first.write(r"mods\ArabicVice.dll", "ARABICVICE_DLL");
    let av_first = sb_first.write(
        r"mods\ArabicVice\ArabicVice.ini",
        "[General]\r\nEnabled = 1\r\nTranslateSubtitles = 0\r\n[Font]\r\nFontName = Arial\r\n",
    );
    assert!(ensure_first_run_settings(sb_first.path()).unwrap());
    let after_first = fs::read_to_string(&av_first).unwrap();
    assert_eq!(read_ini_value(&after_first, "General", "TranslateSubtitles").as_deref(), Some("1"));
    assert_eq!(read_ini_value(&after_first, "Font", "FontName").as_deref(), Some("Arial"));
    // Manual user edit afterward is NOT overwritten on subsequent ensure_first_run_settings calls.
    fs::write(
        &av_first,
        "[General]\r\nEnabled = 1\r\nTranslateSubtitles = 0\r\n[Font]\r\nFontName = Arial\r\n",
    )
    .unwrap();
    assert!(!ensure_first_run_settings(sb_first.path()).unwrap());
    assert_eq!(
        read_ini_value(&fs::read_to_string(&av_first).unwrap(), "General", "TranslateSubtitles")
            .as_deref(),
        Some("0")
    );

    // 5. NTFS junction on `mods\ArabicVice` MUST fail closed with ConfigError::UnsafePath without writing!
    let sb_j = TestSandbox::new("v232_sync_av_junc");
    let outside = sb_j.path().join("OutsideAv");
    fs::create_dir_all(&outside).unwrap();
    let outside_ini = outside.join("ArabicVice.ini");
    let orig_outside = "[General]\r\nEnabled = 1\r\nTranslateSubtitles = 0\r\n";
    fs::write(&outside_ini, orig_outside).unwrap();
    fs::create_dir_all(sb_j.path().join("mods")).unwrap();
    let junc_av = sb_j.path().join(r"mods\ArabicVice");
    let mk = std::process::Command::new("cmd.exe")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc_av.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .status()
        .expect("mklink /J mods\\ArabicVice");
    assert!(mk.success());
    let err = sync_arabic_vice_subtitles(sb_j.path())
        .expect_err("junctioned mods\\ArabicVice must fail closed");
    assert!(matches!(err, ConfigError::UnsafePath(_)));
    assert_eq!(fs::read_to_string(&outside_ini).unwrap(), orig_outside);
}

#[test]
fn v232_arabic_vice_auto_manages_translate_subtitles_with_and_without_hijazisubs() {
    let sb = TestSandbox::new("v232_arabic_subs");
    sb.write(r"mods\ArabicVice.dll", "ARABICVICE_DLL");
    let av_ini = sb.write(
        r"mods\ArabicVice\ArabicVice.ini",
        "[General]\r\nEnabled = 0\r\nTranslateMenus = 1\r\nTranslateSubtitles = 0\r\n\r\n[Font]\r\nFontName = Tahoma\r\n",
    );

    // Case A: HijaziSubs.asi is ABSENT -> toggling ArabicVice ON must auto-enable TranslateSubtitles = 1!
    assert!(!inspect_addons(sb.path()).hijazi_subs_present);
    assert!(toggle_arabic_vice(sb.path()).unwrap());
    let after_enable = fs::read_to_string(&av_ini).unwrap();
    assert_eq!(read_ini_value(&after_enable, "General", "Enabled").as_deref(), Some("1"));
    assert_eq!(
        read_ini_value(&after_enable, "General", "TranslateSubtitles").as_deref(),
        Some("1"),
        "TranslateSubtitles MUST auto-enable to 1 when HijaziSubs.asi is absent"
    );
    assert!(inspect_addons(sb.path()).arabic_vice_translate_subtitles);

    // Font cycling with HijaziSubs.asi absent also preserves TranslateSubtitles = 1.
    assert_eq!(cycle_arabic_vice_font(sb.path()).unwrap(), "Segoe UI");
    let after_font = fs::read_to_string(&av_ini).unwrap();
    assert_eq!(read_ini_value(&after_font, "General", "TranslateSubtitles").as_deref(), Some("1"));

    // Case B: HijaziSubs.asi IS installed -> toggling/patching forces TranslateSubtitles = 0 (no double-hook).
    sb.write(r"mods\HijaziSubs.asi", "HIJAZISUBS_ASI");
    assert!(inspect_addons(sb.path()).hijazi_subs_present);
    assert_eq!(cycle_arabic_vice_font(sb.path()).unwrap(), "Arial");
    let after_guard = fs::read_to_string(&av_ini).unwrap();
    assert_eq!(
        read_ini_value(&after_guard, "General", "TranslateSubtitles").as_deref(),
        Some("0"),
        "HijaziSubs collision guard MUST force TranslateSubtitles = 0 when HijaziSubs.asi exists"
    );
    assert!(!inspect_addons(sb.path()).arabic_vice_translate_subtitles);

    // Case C: Toggling ArabicVice OFF cleanly deactivates mods\ArabicVice.dll + arabic_pack.bin
    // AND disables TranslateMenus/TranslateSubtitles (zero English/Arabic mixup!).
    sb.write(r"mods\ArabicVice\arabic_pack.bin", "AVPK_DUMMY");
    fs::remove_file(sb.path().join(r"mods\HijaziSubs.asi")).unwrap();
    assert!(!toggle_arabic_vice(sb.path()).unwrap());
    assert!(
        !sb.path().join(r"mods\ArabicVice.dll").exists(),
        "turning ArabicVice OFF must remove active mods\\ArabicVice.dll so the engine never loads it"
    );
    assert!(sb.path().join(r"mods\ArabicVice.dll.disabled").is_file());
    assert!(
        !sb.path().join(r"mods\ArabicVice\arabic_pack.bin").exists(),
        "turning ArabicVice OFF must deactivate arabic_pack.bin"
    );
    assert!(sb.path().join(r"mods\ArabicVice\arabic_pack.bin.disabled").is_file());
    let after_off = fs::read_to_string(&av_ini).unwrap();
    assert_eq!(read_ini_value(&after_off, "General", "Enabled").as_deref(), Some("0"));
    assert_eq!(read_ini_value(&after_off, "General", "TranslateMenus").as_deref(), Some("0"));
    assert_eq!(read_ini_value(&after_off, "General", "TranslateSubtitles").as_deref(), Some("0"));
    assert!(inspect_addons(sb.path()).arabic_vice_installed);
    assert!(!inspect_addons(sb.path()).arabic_vice_enabled);

    // Case D: Toggling ArabicVice ON again cleanly restores mods\ArabicVice.dll, arabic_pack.bin,
    // and TranslateSubtitles = 1 (since HijaziSubs.asi is absent).
    assert!(toggle_arabic_vice(sb.path()).unwrap());
    assert!(sb.path().join(r"mods\ArabicVice.dll").is_file());
    assert!(sb.path().join(r"mods\ArabicVice\arabic_pack.bin").is_file());
    let after_re_on = fs::read_to_string(&av_ini).unwrap();
    assert_eq!(read_ini_value(&after_re_on, "General", "Enabled").as_deref(), Some("1"));
    assert_eq!(read_ini_value(&after_re_on, "General", "TranslateMenus").as_deref(), Some("1"));
    assert_eq!(read_ini_value(&after_re_on, "General", "TranslateSubtitles").as_deref(), Some("1"));
}

#[test]
fn v232_larp_menu_lang_respects_arabic_vice_launcher_lang_and_user_ps1_override() {
    let sb = TestSandbox::new("v232_menu_lang");
    sb.write(r"bin\LivingPrismEngine.exe", "engine");
    let game_dir = sb.path().join("GameInstall");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("game_scarlett_master.exe"), "game").unwrap();
    write_game_dir(sb.path(), &game_dir).unwrap();

    // 1. ArabicVice absent + English launcher -> LARP_MENU_LANG = "en"
    let p_en = build_direct_larp_launch_plan_with_lang(sb.path(), ConsoleProfile::SeriesX, false)
        .unwrap();
    assert_eq!(find_ps1(&p_en.env, "LARP_MENU_LANG"), Some("en"));

    // 2. ArabicVice absent + Arabic launcher -> LARP_MENU_LANG = "ar"
    let p_ar_ui = build_direct_larp_launch_plan_with_lang(sb.path(), ConsoleProfile::SeriesX, true)
        .unwrap();
    assert_eq!(find_ps1(&p_ar_ui.env, "LARP_MENU_LANG"), Some("ar"));

    // 3. ArabicVice enabled + English launcher -> LARP_MENU_LANG = "ar"
    sb.write(r"mods\ArabicVice.dll", "dll");
    sb.write(
        r"mods\ArabicVice\ArabicVice.ini",
        "[General]\r\nEnabled = 1\r\n",
    );
    let p_av_on = build_direct_larp_launch_plan_with_lang(sb.path(), ConsoleProfile::SeriesX, false)
        .unwrap();
    assert_eq!(find_ps1(&p_av_on.env, "LARP_MENU_LANG"), Some("ar"));

    // 4. ArabicVice installed & explicitly toggled OFF + Arabic launcher -> MUST be "en" (zero mixup!)
    assert!(!toggle_arabic_vice(sb.path()).unwrap());
    let p_av_off_ar_ui =
        build_direct_larp_launch_plan_with_lang(sb.path(), ConsoleProfile::SeriesX, true).unwrap();
    assert_eq!(
        find_ps1(&p_av_off_ar_ui.env, "LARP_MENU_LANG"),
        Some("en"),
        "toggling ArabicVice OFF must force LARP_MENU_LANG=en even with Arabic launcher UI"
    );

    // 5. Re-enable ArabicVice + explicit user.ps1 override ($env:LARP_MENU_LANG = 'en') MUST still win!
    assert!(toggle_arabic_vice(sb.path()).unwrap());
    sb.write("user.ps1", "$env:LARP_MENU_LANG = 'en'\r\n");
    let p_override =
        build_direct_larp_launch_plan_with_lang(sb.path(), ConsoleProfile::SeriesX, true).unwrap();
    assert_eq!(
        find_ps1(&p_override.env, "LARP_MENU_LANG"),
        Some("en"),
        "explicit user.ps1 $env:LARP_MENU_LANG override must always win"
    );
}

#[test]
fn v232_arabic_ui_localization_and_mods_tab_wic_snapshots() {
    // 1. All 6 upscaler modes localized cleanly in Arabic & English.
    let cases = [
        ("ultra quality", "Ultra Quality", "فائق الجودة"),
        ("quality", "Quality", "جودة"),
        ("balanced", "Balanced", "متوازن"),
        ("performance", "Performance", "أداء"),
        ("ultra performance", "Ultra Performance", "أداء فائق"),
        ("native", "Native", "أصلي"),
    ];
    for (raw, en, ar) in cases {
        assert_eq!(title_case_mode(raw, false), en);
        assert_eq!(title_case_mode(raw, true), ar);
    }

    // 2. Preset summaries in Arabic use localized mode labels (never raw English Quality/Balanced/Performance).
    let rx9070 = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 65_536,
        hz: 240,
        free_disk_mb: 200_000,
        is_x3d: true,
    });
    let full = amdnr_full_status();
    let s_max_ar = preset_factual_summary(&rx9070, Preset::MaxFps, &full, true);
    let s_bal_ar = preset_factual_summary(&rx9070, Preset::Balanced, &full, true);
    let s_rr_ar = preset_factual_summary(&rx9070, Preset::UltraRr, &full, true);
    assert!(s_max_ar.contains("متوازن"), "got: {s_max_ar}");
    assert!(s_bal_ar.contains("فائق الجودة"), "got: {s_bal_ar}");
    assert!(s_rr_ar.contains("جودة") && s_rr_ar.contains("إضاءة عالية"), "got: {s_rr_ar}");
    for s in [&s_max_ar, &s_bal_ar, &s_rr_ar] {
        assert!(!s.contains("Quality") && !s.contains("Balanced") && !s.contains("Performance"));
    }

    // 3. Headless WIC offscreen render of Tab 3 (Mods & Arabic with new Shader Prewarm toggle) in EN & AR.
    let sb = TestSandbox::new("v232_mods_wic");
    let root = sb.path().join("runtime");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(root.join(r"bin\LivingPrismEngine.exe"), "stub").unwrap();
    fs::create_dir_all(root.join(r"cache\pipelines\blobs-windows-v1-test-plain")).unwrap();
    fs::write(
        root.join(r"cache\pipelines\blobs-windows-v1-test-plain\warm-manifest-v1.bin"),
        vec![0u8; 40 + 14_197 * 32],
    )
    .unwrap();
    let out_en = sb.path().join("mods_en.png");
    let out_ar = sb.path().join("mods_ar.png");
    render_snapshot_png_tab(&root, Lang::En, ActiveTab::Mods, &out_en).expect("render Mods EN");
    render_snapshot_png_tab(&root, Lang::Ar, ActiveTab::Mods, &out_ar).expect("render Mods AR");
    assert!(fs::read(&out_en).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(fs::read(&out_ar).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
}

// ============================================================================
// 23. LivingPrism v2.4.0 — L1 TDR Guard, L2 Pagefile & Mutex Guard,
//     L3 Shader Cache Auto-Pruner, L4 Intel XeSS 3.0.2 Downloader,
//     L5 Rolling 10-Slot Lockable Save Backups, L6 NVIDIA 512 MiB Fallback
// ============================================================================

fn build_synthetic_pe64(total_len: usize, seed_byte: u8) -> Vec<u8> {
    let len = total_len.max(2048);
    let mut buf = vec![seed_byte; len];
    buf[0] = b'M';
    buf[1] = b'Z';
    let pe_off: u32 = 0x80;
    buf[0x3C..0x40].copy_from_slice(&pe_off.to_le_bytes());
    let off = pe_off as usize;
    buf[off..off + 4].copy_from_slice(b"PE\0\0");
    // IMAGE_FILE_MACHINE_AMD64 = 0x8664
    buf[off + 4..off + 6].copy_from_slice(&0x8664u16.to_le_bytes());
    buf
}

fn write_file_with_mtime(path: &Path, data: &[u8], mtime: std::time::SystemTime) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    let f = fs::File::create(path).unwrap();
    use std::io::Write;
    let mut f = f;
    f.write_all(data).unwrap();
    f.set_modified(mtime).unwrap();
}

#[test]
fn v240_l1_tdr_status_parsing_formatting_and_elevated_command() {
    use windows::Win32::System::Registry::{REG_DWORD, REG_QWORD, REG_SZ};

    // 1. Registry value parser handles DWORD, QWORD, rejects overflow/short/wrong types.
    assert_eq!(parse_tdr_reg_value(REG_DWORD.0, &10u32.to_le_bytes()), Some(10));
    assert_eq!(parse_tdr_reg_value(REG_DWORD.0, &2u32.to_le_bytes()), Some(2));
    assert_eq!(parse_tdr_reg_value(REG_QWORD.0, &15u64.to_le_bytes()), Some(15));
    assert_eq!(parse_tdr_reg_value(REG_QWORD.0, &u64::MAX.to_le_bytes()), None);
    assert_eq!(parse_tdr_reg_value(REG_DWORD.0, &[10, 0]), None);
    assert_eq!(parse_tdr_reg_value(REG_SZ.0, b"10\0\0"), None);

    // 2. State classification & bilingual pill formatting.
    let def_unset = TdrStatus {
        tdr_delay: None,
        tdr_ddi_delay: None,
        tdr_level: None,
        probe_ok: true,
    };
    assert_eq!(def_unset.state(), TdrProtectionState::Default);
    assert!(!def_unset.is_protected());
    assert_eq!(def_unset.effective_delay_secs(), 2);
    assert_eq!(def_unset.effective_ddi_delay_secs(), 5);
    assert_eq!(def_unset.status_pill(false), "2s (Default)");
    assert_eq!(def_unset.status_pill(true), "2 ث (افتراضي)");

    let prot_10 = TdrStatus {
        tdr_delay: Some(10),
        tdr_ddi_delay: Some(10),
        tdr_level: None,
        probe_ok: true,
    };
    assert_eq!(prot_10.state(), TdrProtectionState::Protected);
    assert!(prot_10.is_protected());
    assert_eq!(prot_10.status_pill(false), "10s (Protected)");
    assert_eq!(prot_10.status_pill(true), "10 ث (محمي)");
    assert!(prot_10.detail_line(false).contains("Reboot required"));
    assert!(prot_10.detail_line(true).contains("إعادة تشغيل"));

    let custom_5 = TdrStatus {
        tdr_delay: Some(5),
        tdr_ddi_delay: Some(5),
        tdr_level: Some(3),
        probe_ok: true,
    };
    assert_eq!(custom_5.state(), TdrProtectionState::Custom(5));
    assert!(!custom_5.is_protected());
    assert_eq!(custom_5.status_pill(false), "5s (Custom)");

    let disabled = TdrStatus {
        tdr_delay: None,
        tdr_ddi_delay: None,
        tdr_level: Some(0),
        probe_ok: true,
    };
    assert_eq!(disabled.state(), TdrProtectionState::Disabled);
    assert!(disabled.is_protected());
    assert!(disabled.status_pill(false).contains("Level=0"));

    // 3. Elevated PowerShell commands strictly target GraphicsDrivers TdrDelay / TdrDdiDelay.
    let set_cmd = build_tdr_powershell_command(true);
    assert!(set_cmd.contains("GraphicsDrivers"));
    assert!(set_cmd.contains("'TdrDelay' -Type DWord -Value 10"));
    assert!(set_cmd.contains("'TdrDdiDelay' -Type DWord -Value 10"));
    let restore_cmd = build_tdr_powershell_command(false);
    assert!(restore_cmd.contains("Remove-ItemProperty"));
    assert!(restore_cmd.contains("'TdrDelay','TdrDdiDelay'"));
    assert!(!restore_cmd.contains("TdrLevel"));

    // 4. Read-only live probe succeeds cleanly without mutating registry.
    let live = probe_tdr_status();
    assert!(live.probe_ok, "HKLM GraphicsDrivers read-only probe should succeed on Windows");
    assert!(!live.status_pill(false).is_empty());
    assert!(!live.status_pill(true).is_empty());
}

#[test]
fn v240_l2_pagefile_preflight_and_duplicate_launch_mutex_guard() {
    const GIB: u64 = 1024 * 1024 * 1024;

    // 1. Pagefile preflight: RAM <= 16 GiB AND pagefile < 16 GiB warns clearly.
    let low_pf = evaluate_memory_commit(16 * GIB, 20 * GIB); // 16 GiB RAM, 4 GiB pagefile
    assert_eq!(low_pf.phys_total_mb, 16 * 1024);
    assert_eq!(low_pf.pagefile_mb, 4 * 1024);
    assert!(low_pf.low_pagefile_warning);
    let en = low_pf.warning_banner(false).expect("EN banner");
    let ar = low_pf.warning_banner(true).expect("AR banner");
    assert!(en.contains("STATUS_COMMITMENT_LIMIT"), "got: {en}");
    assert!(ar.contains("STATUS_COMMITMENT_LIMIT"), "got: {ar}");

    let low_8gb = evaluate_memory_commit(8 * GIB, 20 * GIB); // 8 GiB RAM, 12 GiB pagefile
    assert!(low_8gb.low_pagefile_warning);

    // 16 GiB RAM with >= 16 GiB pagefile is safe (no warning).
    let ok_16_16 = evaluate_memory_commit(16 * GIB, 32 * GIB);
    assert!(!ok_16_16.low_pagefile_warning);
    assert!(ok_16_16.warning_banner(false).is_none());

    // > 16 GiB RAM (32 GiB) with small 4 GiB pagefile is safe (no warning).
    let ok_32_4 = evaluate_memory_commit(32 * GIB, 36 * GIB);
    assert!(!ok_32_4.low_pagefile_warning);

    // Failed / zero physical RAM never produces false positive.
    assert!(!evaluate_memory_commit(0, 0).low_pagefile_warning);

    // Live host memory commit probe sanity check.
    let live_mem = detect_memory_commit_info();
    assert!(live_mem.phys_total_mb > 0);
    assert!(live_mem.commit_limit_mb >= live_mem.phys_total_mb);

    // 2. Engine executable matcher.
    assert!(is_engine_exe_name("LivingPrismEngine.exe"));
    assert!(is_engine_exe_name("livingprismengine.exe"));
    assert!(is_engine_exe_name("larp.exe"));
    assert!(is_engine_exe_name("LARP.EXE"));
    assert!(!is_engine_exe_name("LivingPrism.exe"));
    assert!(!is_engine_exe_name("explorer.exe"));

    // 3. Win32 NamedMutexGuard blocks concurrent acquire and releases cleanly on drop.
    let uniq = format!(
        "Local\\LivingPrism_UT_Mutex_{}_{}",
        std::process::id(),
        TEST_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    assert!(NamedMutexGuard::try_acquire("").is_err());
    let first = NamedMutexGuard::try_acquire(&uniq)
        .expect("first acquire ok")
        .expect("first holder must succeed");
    let dup = NamedMutexGuard::try_acquire(&uniq).expect("second acquire returns Ok");
    assert!(dup.is_none(), "second concurrent acquire must be blocked (None)");
    drop(first);
    let after_drop = NamedMutexGuard::try_acquire(&uniq)
        .expect("reacquire ok")
        .expect("must succeed after previous guard dropped");
    drop(after_drop);
}

#[test]
fn v240_l3_shader_cache_auto_pruner_preserves_manifests_active_and_non_cache() {
    // 1. Pure classifier checks.
    assert!(is_allowed_cache_root_subdir("pipelines"));
    assert!(is_allowed_cache_root_subdir("shaders"));
    assert!(is_allowed_cache_root_subdir("shaders-v2"));
    assert!(!is_allowed_cache_root_subdir("other"));
    assert!(!is_allowed_cache_root_subdir("saves"));

    assert!(is_prunable_cache_file(false, "a1b2c3.dxil"));
    assert!(is_prunable_cache_file(true, "pipe_9912.bin"));
    assert!(!is_prunable_cache_file(true, "warm-manifest-v1.bin"));
    assert!(!is_prunable_cache_file(false, "warm-manifest.bin"));
    assert!(!is_prunable_cache_file(false, "drawn-pipelines.txt"));
    assert!(!is_prunable_cache_file(false, "quad-pipelines.txt"));
    assert!(!is_prunable_cache_file(true, "blobs-index.bin"));
    assert!(!is_prunable_cache_file(true, "blobs.bin"));
    assert!(!is_prunable_cache_file(true, "index.bin"));
    assert!(!is_prunable_cache_file(true, "metadata.bin"));
    assert!(!is_prunable_cache_file(true, "active-slot.bin"));
    assert!(!is_prunable_cache_file(false, "cache.bin"));
    assert!(!is_prunable_cache_file(false, "readme.json"));

    // 2. Config persistence round-trip (`LP_SHADER_CACHE_CAP_GB`).
    let sb = TestSandbox::new("v240_l3_cache_pruner");
    let root = sb.path();
    assert_eq!(inspect_engine_tweaks(root).shader_cache_cap, ShaderCacheCap::Off);
    assert_eq!(set_shader_cache_cap(root, ShaderCacheCap::Gb15).unwrap(), ShaderCacheCap::Gb15);
    assert_eq!(inspect_engine_tweaks(root).shader_cache_cap, ShaderCacheCap::Gb15);
    assert_eq!(set_shader_cache_cap(root, ShaderCacheCap::Gb10).unwrap(), ShaderCacheCap::Gb10);
    assert_eq!(set_shader_cache_cap(root, ShaderCacheCap::Off).unwrap(), ShaderCacheCap::Off);
    assert_eq!(format_gb_short(0), "0.00 GB");
    assert_eq!(format_gb_short(15 * 1024 * 1024 * 1024), "15.0 GB");

    // 3. Build cache tree + protected manifests + non-cache dirs (`data`, `saves`, `mods`, `runtime`).
    let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let t1 = t0 + std::time::Duration::from_secs(60);
    let t2 = t0 + std::time::Duration::from_secs(120);
    let t3 = t0 + std::time::Duration::from_secs(180);

    let f_old_dxil = root.join(r"cache\shaders\old_1.dxil");
    let f_old_blob = root.join(r"cache\pipelines\blobs-windows-v1\loose_old.bin");
    let f_mid_dxil = root.join(r"cache\shaders-v2\mid_2.dxil");
    let f_new_blob = root.join(r"cache\pipelines\blobs-windows-v1\loose_new.bin");

    let p_manifest = root.join(r"cache\pipelines\blobs-windows-v1\warm-manifest-v1.bin");
    let p_blobs_idx = root.join(r"cache\pipelines\blobs-windows-v1\blobs-index.bin");
    let p_meta = root.join(r"cache\pipelines\blobs-windows-v1\meta.bin");
    let p_drawn = root.join(r"cache\pipelines\drawn-pipelines.txt");
    let p_other_cache = root.join(r"cache\misc\keep_me.bin");
    let p_save = root.join(r"data\7952987A\saves\0009000000000001\slot.bin");
    let p_mod = root.join(r"mods\LivingVice.asi");
    let p_rt = root.join(r"runtime\LivingPrismEngine.exe");

    write_file_with_mtime(&f_old_dxil, &vec![1u8; 4000], t0);
    write_file_with_mtime(&f_old_blob, &vec![2u8; 4000], t1);
    write_file_with_mtime(&f_mid_dxil, &vec![3u8; 4000], t2);
    write_file_with_mtime(&f_new_blob, &vec![4u8; 4000], t3);

    write_file_with_mtime(&p_manifest, &vec![9u8; 1000], t0);
    write_file_with_mtime(&p_blobs_idx, &vec![9u8; 1000], t0);
    write_file_with_mtime(&p_meta, &vec![9u8; 1000], t0);
    write_file_with_mtime(&p_drawn, b"0x1234\n", t0);
    write_file_with_mtime(&p_other_cache, &vec![8u8; 4000], t0);
    write_file_with_mtime(&p_save, b"SACRED_SAVE", t0);
    write_file_with_mtime(&p_mod, b"MOD_DATA", t0);
    write_file_with_mtime(&p_rt, b"ENGINE_BIN", t0);

    // Total inside shaders*/pipelines = 4*4000 (prunable) + 3007 (protected) = 19,007 bytes.
    let before = inspect_shader_cache(root);
    assert_eq!(before.prunable_files, 4);
    assert_eq!(before.prunable_bytes, 16_000);
    assert_eq!(before.protected_bytes, 3007);
    assert_eq!(before.total_bytes, 19_007);

    // Cap at 12,000 bytes -> must delete ONLY the 2 oldest loose files (old_1.dxil & loose_old.bin),
    // bringing total to 11,007 <= 12,000 while keeping mid_2.dxil, loose_new.bin, and ALL protected files!
    let rep = prune_shader_cache_to_bytes(root, 12_000).expect("prune succeeds");
    assert_eq!(rep.deleted_files, 2);
    assert_eq!(rep.freed_bytes, 8_000);
    assert_eq!(rep.after_bytes, 11_007);
    assert!(!f_old_dxil.exists(), "oldest dxil must be pruned");
    assert!(!f_old_blob.exists(), "second oldest loose blob must be pruned");
    assert!(f_mid_dxil.exists(), "newer dxil must survive once under cap");
    assert!(f_new_blob.exists(), "newest loose blob must survive");

    // Even pruning to 0 bytes must NEVER delete manifests, drawn-pipelines.txt, blobs index/meta, or non-cache dirs!
    let rep0 = prune_shader_cache_to_bytes(root, 0).expect("prune to 0 succeeds");
    assert_eq!(rep0.deleted_files, 2);
    assert!(!f_mid_dxil.exists());
    assert!(!f_new_blob.exists());
    for sacred in [
        &p_manifest,
        &p_blobs_idx,
        &p_meta,
        &p_drawn,
        &p_other_cache,
        &p_save,
        &p_mod,
        &p_rt,
    ] {
        assert!(
            sacred.is_file(),
            "protected file MUST NEVER be deleted by cache pruner: {}",
            sacred.display()
        );
    }

    // Cap::Off is strictly a no-op.
    write_file_with_mtime(&f_old_dxil, &vec![1u8; 4000], t0);
    let rep_off = prune_shader_cache_if_needed(root, ShaderCacheCap::Off).unwrap();
    assert_eq!(rep_off.deleted_files, 0);
    assert!(f_old_dxil.exists());
}

#[test]
fn v240_l4_xess_302_official_urls_pe64_validation_extraction_and_rollback() {
    // 1. Official Intel XeSS 3.0.2 URLs are strictly pinned HTTPS to github.com/intel/xess.
    assert_eq!(XESS_SDK_VERSION, "3.0.2");
    let parsed_zip = parse_https_url(XESS_SDK_ZIP_URL).expect("XeSS ZIP URL must be valid HTTPS");
    assert_eq!(parsed_zip.host, "github.com");
    assert!(XESS_SDK_ZIP_URL.contains("/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip"));
    for &(name, url) in &XESS_RUNTIME_FILES {
        let p = parse_https_url(url).expect("XeSS raw URL must be valid HTTPS");
        assert_eq!(p.host, "raw.githubusercontent.com");
        assert!(url.contains("/intel/xess/v3.0.2/bin/"));
        assert!(url.ends_with(name));
    }

    // 2. PE64 + size + SHA-256 validator.
    let valid_pe = build_synthetic_pe64(2048, 0xA5);
    let digest = validate_pe64_dll_bytes("libxess.dll", &valid_pe, 1024).expect("valid PE64");
    assert_eq!(digest.len(), 64);
    assert!(validate_pe64_dll_bytes("libxess.dll", &valid_pe, 4096).is_err());

    let mut bad_arch = valid_pe.clone();
    bad_arch[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes()); // x86 instead of AMD64
    assert!(validate_pe64_dll_bytes("libxess.dll", &bad_arch, 1024).is_err());

    let mut bad_pe = valid_pe.clone();
    bad_pe[0x80..0x84].copy_from_slice(b"NOPE");
    assert!(validate_pe64_dll_bytes("libxess.dll", &bad_pe, 1024).is_err());

    // 3. Full ZIP extraction into runtime\xess\ + health check + LARP_XESS_PATH env var.
    let sb = TestSandbox::new("v240_l4_xess");
    let root = sb.path();
    let rt = root.join("runtime");
    fs::create_dir_all(&rt).unwrap();
    sb.write(r"runtime\LivingPrismEngine.exe", "MZ_FAKE");
    sb.write(r"runtime\D3D12\D3D12Core.dll", "MZ_FAKE");
    sb.write(r"runtime\fsr\amd_fidelityfx_loader_dx12.dll", "MZ_FAKE");
    sb.write(r"runtime\fsr\amd_fidelityfx_upscaler_dx12.dll", "MZ_FAKE");
    sb.write(r"runtime\fsr\amd_fidelityfx_framegeneration_dx12.dll", "MZ_FAKE");
    let game_dir = sb.path().join("Game");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("game_scarlett_master.exe"), "MZ").unwrap();
    write_game_dir(root, &game_dir).unwrap();

    let h_before = inspect_health(root);
    assert!(!h_before.has_xess_runtime);
    assert_eq!(h_before.missing_required_runtimes(GpuVendor::Intel), vec!["XeSS"]);
    assert!(h_before.missing_required_runtimes(GpuVendor::Amd).is_empty());

    let pe_sr = build_synthetic_pe64(2048, 0x11);
    let pe_fg = build_synthetic_pe64(2048, 0x22);
    let pe_ll = build_synthetic_pe64(2048, 0x33);
    let pe_dx11 = build_synthetic_pe64(2048, 0x44);
    let good_zip = build_multi_entry_zip(&[
        ("bin/libxess.dll", 0, &pe_sr, &pe_sr, None),
        ("bin/libxess_fg.dll", 0, &pe_fg, &pe_fg, None),
        ("bin/libxell.dll", 0, &pe_ll, &pe_ll, None),
        ("bin/libxess_dx11.dll", 0, &pe_dx11, &pe_dx11, None),
    ]);
    let rep = install_xess_sdk_from_zip_bytes(&rt, &good_zip).expect("XeSS install succeeds");
    assert_eq!(rep.installed_files.len(), 4);
    assert_eq!(fs::read(rt.join(r"xess\libxess.dll")).unwrap(), pe_sr);
    assert_eq!(fs::read(rt.join(r"xess\libxess_fg.dll")).unwrap(), pe_fg);
    assert_eq!(fs::read(rt.join(r"xess\libxell.dll")).unwrap(), pe_ll);
    assert_eq!(fs::read(rt.join(r"xess\libxess_dx11.dll")).unwrap(), pe_dx11);

    let h_after = inspect_health(root);
    assert!(h_after.has_xess_runtime);
    assert!(h_after.has_xess_complete);
    assert!(h_after.missing_required_runtimes(GpuVendor::Intel).is_empty());

    let plan = build_direct_larp_launch_plan(root, ConsoleProfile::SeriesX).unwrap();
    let xess_env = plan
        .env
        .iter()
        .find(|(k, _)| k == "LARP_XESS_PATH")
        .map(|(_, v)| v.as_str());
    assert_eq!(xess_env, Some(rt.join("xess").to_string_lossy().as_ref()));

    // 4. Atomic all-or-nothing check: corrupt libxell.dll must NOT overwrite existing libxess.dll!
    let pe_new_sr = build_synthetic_pe64(2048, 0x99);
    let bad_zip = build_multi_entry_zip(&[
        ("bin/libxess.dll", 0, &pe_new_sr, &pe_new_sr, None),
        ("bin/libxess_fg.dll", 0, &pe_fg, &pe_fg, None),
        ("bin/libxell.dll", 0, &bad_pe, &bad_pe, None),
    ]);
    assert!(install_xess_sdk_from_zip_bytes(&rt, &bad_zip).is_err());
    assert_eq!(
        fs::read(rt.join(r"xess\libxess.dll")).unwrap(),
        pe_sr,
        "existing libxess.dll must remain untouched when archive verification fails"
    );
}

#[test]
fn v240_l5_rolling_10_slot_save_backups_dedup_lock_and_safe_restore() {
    let sb = TestSandbox::new("v240_l5_rolling_saves");
    let root = sb.path().join("Workspace");
    fs::create_dir_all(root.join("runtime")).unwrap();
    let ws = WorkspacePaths::from_root(&root);
    let saves_dir = workspace_saves_dir(&ws);
    let slot_file = saves_dir
        .join(SAVE_PROFILE_DIR)
        .join(SAVE_CONTAINER_GUID)
        .join("Player~0001")
        .join("v1");

    // 1. Empty workspace returns NoSavesToBackup.
    assert_eq!(
        create_rolling_save_backup(&ws, SaveBackupReason::PreLaunch, None).unwrap(),
        RollingBackupOutcome::NoSavesToBackup
    );

    // 2. First snapshot creates slot with `.content_sha256`.
    let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_100_000);
    write_file_with_mtime(&slot_file, b"SAVE_STATE_000", t0);
    let first_id = match create_rolling_save_backup(&ws, SaveBackupReason::PreLaunch, None).unwrap()
    {
        RollingBackupOutcome::Created { slot, pruned_count } => {
            assert_eq!(pruned_count, 0);
            assert_eq!(slot.reason, "pre-launch");
            assert!(slot.dir.join(SAVE_BACKUP_HASH_FILE).is_file());
            slot.id
        }
        other => panic!("expected Created, got {other:?}"),
    };

    // 3. Unchanged save tree skips duplicate snapshot cleanly.
    match create_rolling_save_backup(&ws, SaveBackupReason::PostExit, None).unwrap() {
        RollingBackupOutcome::UnchangedSkipped { latest_id } => assert_eq!(latest_id, first_id),
        other => panic!("expected UnchangedSkipped, got {other:?}"),
    }

    // 4. Lock the first milestone slot -> `.locked` created and toggleable.
    assert!(toggle_save_backup_lock(&ws, &first_id).unwrap());
    assert!(ws.root.join("save-backups").join(&first_id).join(SAVE_BACKUP_LOCK_FILE).is_file());

    // 5. Create 12 more distinct save states -> oldest unlocked pruned down to 10 unlocked,
    //    while locked milestone `first_id` MUST survive forever!
    for i in 1..=12u32 {
        let payload = format!("SAVE_STATE_{i:03}");
        write_file_with_mtime(&slot_file, payload.as_bytes(), t0);
        let reason = if i % 2 == 0 {
            SaveBackupReason::PostExit
        } else {
            SaveBackupReason::PreLaunch
        };
        let res = create_rolling_save_backup(&ws, reason, None).unwrap();
        assert!(matches!(res, RollingBackupOutcome::Created { .. }));
    }

    let slots = list_save_backups(&ws);
    let unlocked_count = slots.iter().filter(|s| !s.locked).count();
    let locked_count = slots.iter().filter(|s| s.locked).count();
    assert_eq!(unlocked_count, MAX_UNLOCKED_SAVE_BACKUPS, "must cap unlocked rolling backups at 10");
    assert_eq!(locked_count, 1, "locked milestone must never be pruned");
    assert!(
        slots.iter().any(|s| s.id == first_id && s.locked),
        "original locked milestone must remain intact after 12 newer backups"
    );

    // 6. External save discovery and Uninstaller must NEVER treat save-backups as external or removable.
    assert!(discover_external_saves_with_roots(&ws, None, &[]).is_empty());
    let plan = build_uninstall_plan(&ws, None, &root, &[]);
    assert!(
        !plan
            .dirs_to_remove
            .iter()
            .any(|d| d.file_name().is_some_and(|n| n.eq_ignore_ascii_case("save-backups"))),
        "uninstaller must NEVER remove save-backups"
    );

    // 7. Restore locked milestone `first_id` safely: must snapshot current state first,
    //    restore exact `SAVE_STATE_000` bytes, and NOT leak `.locked`/`.content_sha256` into active saves!
    write_file_with_mtime(&slot_file, b"CURRENT_UNSAVED_PROGRESS", t0);
    let current_hash_before_restore = compute_save_tree_hash(&saves_dir).unwrap().unwrap();

    let restore_rep = restore_save_backup(&ws, &first_id, None).expect("restore succeeds");
    assert_eq!(restore_rep.restored_slot_id, first_id);
    assert_eq!(restore_rep.files_restored, 1);
    assert_eq!(fs::read(&slot_file).unwrap(), b"SAVE_STATE_000");
    assert!(!saves_dir.join(SAVE_BACKUP_LOCK_FILE).exists());
    assert!(!saves_dir.join(SAVE_BACKUP_HASH_FILE).exists());

    // Verify pre-restore safety snapshot contains the exact pre-restore progress!
    match restore_rep.safety_backup {
        RollingBackupOutcome::Created { slot, .. } => {
            assert_eq!(slot.reason, "pre-restore");
            assert_eq!(slot.content_sha256.as_deref(), Some(current_hash_before_restore.as_str()));
        }
        other => panic!("expected PreRestore safety snapshot, got {other:?}"),
    }

    // 8. Reject path traversal slot IDs fail-closed.
    assert!(toggle_save_backup_lock(&ws, "..\\escape").is_err());
    assert!(restore_save_backup(&ws, "bad/id", None).is_err());
    assert!(toggle_save_backup_lock(&ws, ".hidden").is_err());
}

#[test]
fn v240_l6_nvidia_512mb_heap_fallback_and_v240_all_tabs_wic_snapshots() {
    // 1. Pure guard: ONLY NVIDIA with <= 512 MiB or unverified (`None`) injects `LARP_MAX_RESIDENT_MB=250`.
    assert!(should_inject_nvidia_resident_cap(GpuVendor::Nvidia, None));
    assert!(should_inject_nvidia_resident_cap(GpuVendor::Nvidia, Some(512)));
    assert!(should_inject_nvidia_resident_cap(GpuVendor::Nvidia, Some(256)));
    assert!(!should_inject_nvidia_resident_cap(GpuVendor::Nvidia, Some(1024)));
    assert!(!should_inject_nvidia_resident_cap(GpuVendor::Nvidia, Some(2048)));
    assert!(!should_inject_nvidia_resident_cap(GpuVendor::Amd, None));
    assert!(!should_inject_nvidia_resident_cap(GpuVendor::Amd, Some(512)));
    assert!(!should_inject_nvidia_resident_cap(GpuVendor::Intel, None));
    assert!(!should_inject_nvidia_resident_cap(GpuVendor::Intel, Some(512)));

    // DRS 0x001ABC0F output parsing check.
    assert_eq!(
        parse_nvidia_shader_heap_mb("DRS 0x001ABC0F current size: 512 MiB (recommended --mb 2048)"),
        Some(512)
    );

    // 2. Direct launch plan env injection verification.
    let sb = TestSandbox::new("v240_l6_nv_fallback");
    let root = sb.path();
    sb.write(r"runtime\LivingPrismEngine.exe", "MZ");
    let gd = root.join("Game");
    fs::create_dir_all(&gd).unwrap();
    fs::write(gd.join("game_scarlett_master.exe"), "MZ").unwrap();
    write_game_dir(root, &gd).unwrap();

    let get_res_cap = |vendor: GpuVendor, heap: Option<u32>, vram_mb: u64| -> Option<String> {
        let plan = build_direct_larp_launch_plan_with_context(
            root,
            ConsoleProfile::SeriesX,
            LaunchContext {
                launcher_is_ar: false,
                gpu_vendor: vendor,
                gpu_vram_mb: vram_mb,
                nv_shader_heap_mb: heap,
            },
        )
        .unwrap();
        plan.env
            .into_iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("LARP_MAX_RESIDENT_MB"))
            .map(|(_, v)| v)
    };

    assert_eq!(get_res_cap(GpuVendor::Nvidia, Some(512), 8_192).as_deref(), Some("250"));
    assert_eq!(get_res_cap(GpuVendor::Nvidia, None, 8_192).as_deref(), Some("250"));
    assert_eq!(get_res_cap(GpuVendor::Nvidia, Some(512), 16_384).as_deref(), Some("400"));
    assert_eq!(get_res_cap(GpuVendor::Nvidia, None, 12_288).as_deref(), Some("400"));
    assert_eq!(get_res_cap(GpuVendor::Nvidia, Some(1024), 16_384), None);
    assert_eq!(get_res_cap(GpuVendor::Nvidia, Some(2048), 16_384), None);
    assert_eq!(get_res_cap(GpuVendor::Amd, None, 16_384), None);
    assert_eq!(get_res_cap(GpuVendor::Amd, Some(512), 8_192), None);
    assert_eq!(get_res_cap(GpuVendor::Intel, None, 8_192), None);

    // Explicit user.ps1 override still takes precedence.
    sb.write("user.ps1", "$env:LARP_MAX_RESIDENT_MB = '320'\r\n");
    assert_eq!(get_res_cap(GpuVendor::Nvidia, Some(512), 8_192).as_deref(), Some("320"));
    assert_eq!(get_res_cap(GpuVendor::Nvidia, Some(512), 16_384).as_deref(), Some("320"));

    // 3. Headless WIC offscreen PNG snapshots across ALL 4 tabs in both EN & AR.
    let snap_root = sb.path().join("SnapWs");
    fs::create_dir_all(snap_root.join("runtime")).unwrap();
    fs::write(snap_root.join(r"runtime\LivingPrismEngine.exe"), "MZ").unwrap();
    let ws = WorkspacePaths::from_root(&snap_root);
    let sv = workspace_saves_dir(&ws)
        .join(SAVE_PROFILE_DIR)
        .join(SAVE_CONTAINER_GUID)
        .join("Player~0001")
        .join("v1");
    write_file_with_mtime(&sv, b"SNAPSHOT_SAVE", std::time::SystemTime::now());
    let _ = create_rolling_save_backup(&ws, SaveBackupReason::PreLaunch, None).unwrap();

    for (tab_name, tab) in [
        ("play", ActiveTab::Play),
        ("graphics", ActiveTab::Graphics),
        ("mods", ActiveTab::Mods),
        ("runtime", ActiveTab::Runtime),
    ] {
        for (lang_name, lang) in [("en", Lang::En), ("ar", Lang::Ar)] {
            let out = sb.path().join(format!("v240_{tab_name}_{lang_name}.png"));
            render_snapshot_png_tab(&snap_root, lang, tab, &out)
                .unwrap_or_else(|e| panic!("render {tab_name} {lang_name} failed: {e}"));
            let bytes = fs::read(&out).unwrap();
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
            assert!(bytes.len() > 8_000, "{tab_name}_{lang_name}.png unexpectedly small");
        }
    }
}

// ============================================================================
// 26. v2.4.0 Code Review Regression Tests (P0-1, P1-1..P1-6, P2-1..P2-3, Nits)
// ============================================================================

#[test]
fn v240_p0_1_restore_10th_oldest_unlocked_slot_never_self_prunes() {
    let sb = TestSandbox::new("v240_p0_1_slot10_restore");
    let root = sb.path().join("Workspace");
    fs::create_dir_all(root.join("runtime")).unwrap();
    let ws = WorkspacePaths::from_root(&root);
    let saves_dir = workspace_saves_dir(&ws);
    let slot_file = saves_dir
        .join(SAVE_PROFILE_DIR)
        .join(SAVE_CONTAINER_GUID)
        .join("Player~0001")
        .join("v1");
    let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_200_000);

    // Fill ALL 10 unlocked rolling slots (`v01`..`v10`).
    let mut created_ids = Vec::new();
    for i in 1..=MAX_UNLOCKED_SAVE_BACKUPS {
        write_file_with_mtime(&slot_file, format!("SLOT_CONTENT_{i:02}").as_bytes(), t0);
        match create_rolling_save_backup(&ws, SaveBackupReason::PreLaunch, None).unwrap() {
            RollingBackupOutcome::Created { slot, .. } => created_ids.push(slot.id),
            other => panic!("expected Created for slot {i}, got {other:?}"),
        }
    }
    let slots_before = list_save_backups(&ws);
    assert_eq!(slots_before.len(), MAX_UNLOCKED_SAVE_BACKUPS);
    assert!(slots_before.iter().all(|s| !s.locked));
    let oldest_unlocked_id = slots_before.last().unwrap().id.clone();
    assert_eq!(oldest_unlocked_id, created_ids[0]);

    // Mutate active saves to a distinct 11th state so PreRestore will create a brand-new slot.
    write_file_with_mtime(&slot_file, b"ACTIVE_CURRENT_STATE_11", t0);

    // Restoring the 10th (oldest) unlocked slot MUST succeed, restore exact `SLOT_CONTENT_01`,
    // keep the 10th slot intact on disk (never self-pruned!), AND keep the new `pre-restore` snapshot!
    let rep = restore_save_backup(&ws, &oldest_unlocked_id, None)
        .expect("restoring 10th oldest unlocked slot must succeed");
    assert_eq!(rep.restored_slot_id, oldest_unlocked_id);
    assert_eq!(fs::read(&slot_file).unwrap(), b"SLOT_CONTENT_01");

    let slots_after = list_save_backups(&ws);
    assert!(
        slots_after.iter().any(|s| s.id == oldest_unlocked_id),
        "restored 10th unlocked slot must remain intact after restore"
    );
    assert!(
        ws.root
            .join("save-backups")
            .join(&oldest_unlocked_id)
            .is_dir(),
        "restored 10th unlocked slot directory must still exist on disk"
    );
    match rep.safety_backup {
        RollingBackupOutcome::Created { slot, .. } => {
            assert_eq!(slot.reason, "pre-restore");
            assert!(slots_after.iter().any(|s| s.id == slot.id));
        }
        other => panic!("expected PreRestore Created, got {other:?}"),
    }
    assert_eq!(
        slots_after.iter().filter(|s| !s.locked).count(),
        MAX_UNLOCKED_SAVE_BACKUPS,
        "rolling cap must still be respected (pruning 2nd-oldest instead of restored target)"
    );
}

#[test]
fn v240_p1_1_p1_2_p1_3_p2_3_system_powershell_tdr_states_and_mutex_details() {
    // P1-1: Resolved System32 WindowsPowerShell must be absolute, existing, and non-reparse.
    let (ps_exe, sys32) = resolve_system_powershell_exe().expect("resolve system PowerShell");
    assert!(ps_exe.is_absolute());
    assert!(sys32.is_absolute());
    assert!(ps_exe.is_file());
    assert!(!is_link_reparse_point(&ps_exe));
    assert!(
        ps_exe
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(r"\windowspowershell\v1.0\powershell.exe"),
        "unexpected PowerShell path: {}",
        ps_exe.display()
    );

    // P2-3 & P1-2: Failed registry probe is Unknown (NEVER Default!), and Disabled (`TdrLevel=0`)
    // cannot be toggled so the UI disables the toggle button instead of looping infinitely.
    let probe_failed = TdrStatus {
        tdr_delay: None,
        tdr_ddi_delay: None,
        tdr_level: None,
        probe_ok: false,
    };
    assert_eq!(probe_failed.state(), TdrProtectionState::Unknown);
    assert!(!probe_failed.can_toggle());
    assert!(probe_failed.status_pill(false).contains("Unknown"));
    assert!(!probe_failed.status_pill(false).contains("Default"));
    assert!(probe_failed.status_pill(true).contains("غير معروف"));

    let disabled = TdrStatus {
        tdr_delay: Some(2),
        tdr_ddi_delay: Some(5),
        tdr_level: Some(0),
        probe_ok: true,
    };
    assert_eq!(disabled.state(), TdrProtectionState::Disabled);
    assert!(!disabled.can_toggle());
    assert!(disabled.detail_line(false).contains("TdrLevel=0"));

    let normal = TdrStatus {
        tdr_delay: None,
        tdr_ddi_delay: None,
        tdr_level: None,
        probe_ok: true,
    };
    assert_eq!(normal.state(), TdrProtectionState::Default);
    assert!(normal.can_toggle());

    // P1-3: Detailed mutex acquire distinguishes Acquired vs AlreadyExists.
    let uniq = format!(
        "Local\\LivingPrism_UT_Detailed_{}_{}",
        std::process::id(),
        TEST_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let g1 = match NamedMutexGuard::try_acquire_detailed(&uniq).expect("first detailed acquire") {
        MutexAcquireOutcome::Acquired(g) => g,
        other => panic!("expected Acquired, got {}", matches!(other, MutexAcquireOutcome::AlreadyExists)),
    };
    assert!(matches!(
        NamedMutexGuard::try_acquire_detailed(&uniq).expect("second detailed acquire"),
        MutexAcquireOutcome::AlreadyExists
    ));
    drop(g1);
}

#[test]
fn v240_p1_5_xess_pinned_sha256_verification_rejects_tampering() {
    // 1. Pinned official Intel XeSS 3.0.2 SHA-256 constants are valid 64-char lowercase hex.
    assert_eq!(XESS_SDK_ZIP_SHA256.len(), 64);
    assert!(XESS_SDK_ZIP_SHA256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert_eq!(XESS_SDK_DLL_SHA256S.len(), 4);
    for &(name, digest) in &XESS_SDK_DLL_SHA256S {
        assert_eq!(digest.len(), 64, "{name} digest must be 64 hex chars");
        assert!(digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    }

    // 2. Verified extraction succeeds when both archive & DLL SHA-256 match, and fails atomically
    //    with ZERO files written on either ZIP digest mismatch or individual DLL digest mismatch.
    let sb = TestSandbox::new("v240_p1_5_xess_sha256");
    let pe_sr = build_synthetic_pe64(2048, 0x1A);
    let pe_fg = build_synthetic_pe64(2048, 0x2B);
    let pe_ll = build_synthetic_pe64(2048, 0x3C);
    let pe_dx11 = build_synthetic_pe64(2048, 0x4D);
    let zip = build_multi_entry_zip(&[
        ("bin/libxess.dll", 0, &pe_sr, &pe_sr, None),
        ("bin/libxess_fg.dll", 0, &pe_fg, &pe_fg, None),
        ("bin/libxell.dll", 0, &pe_ll, &pe_ll, None),
        ("bin/libxess_dx11.dll", 0, &pe_dx11, &pe_dx11, None),
    ]);
    let zip_hash = sha256_hex(&zip);
    let h_sr = sha256_hex(&pe_sr);
    let h_fg = sha256_hex(&pe_fg);
    let h_ll = sha256_hex(&pe_ll);
    let h_dx11 = sha256_hex(&pe_dx11);
    let dll_hashes: [(&str, &str); 4] = [
        ("libxess.dll", &h_sr),
        ("libxess_fg.dll", &h_fg),
        ("libxell.dll", &h_ll),
        ("libxess_dx11.dll", &h_dx11),
    ];

    let rt_ok = sb.path().join("rt_ok");
    fs::create_dir_all(&rt_ok).unwrap();
    let rep = install_xess_sdk_from_zip_bytes_verified(
        &rt_ok,
        &zip,
        512,
        Some(&zip_hash),
        Some(&dll_hashes),
    )
    .expect("exact SHA-256 match must succeed");
    assert_eq!(rep.installed_files.len(), 4);

    // Mismatched archive SHA-256 fails cleanly with zero writes.
    let rt_bad_zip = sb.path().join("rt_bad_zip");
    fs::create_dir_all(&rt_bad_zip).unwrap();
    let err_zip = install_xess_sdk_from_zip_bytes_verified(
        &rt_bad_zip,
        &zip,
        512,
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
        Some(&dll_hashes),
    )
    .unwrap_err();
    assert!(err_zip.contains("SHA-256 mismatch"), "got: {err_zip}");
    assert!(!rt_bad_zip.join(r"xess\libxess.dll").exists());

    // Mismatched single DLL SHA-256 fails cleanly with zero writes.
    let rt_bad_dll = sb.path().join("rt_bad_dll");
    fs::create_dir_all(&rt_bad_dll).unwrap();
    let bad_dll_hashes: [(&str, &str); 4] = [
        ("libxess.dll", &h_sr),
        ("libxess_fg.dll", &h_fg),
        ("libxell.dll", "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"),
        ("libxess_dx11.dll", &h_dx11),
    ];
    let err_dll = install_xess_sdk_from_zip_bytes_verified(
        &rt_bad_dll,
        &zip,
        512,
        Some(&zip_hash),
        Some(&bad_dll_hashes),
    )
    .unwrap_err();
    assert!(err_dll.contains("libxell.dll") && err_dll.contains("SHA-256"), "got: {err_dll}");
    assert!(!rt_bad_dll.join(r"xess\libxess.dll").exists());
}

#[test]
fn v240_p1_6_p2_2_nit1_nvidia_heap_parser_vram_exclusion_and_extra_protections() {
    // P1-6: VRAM/RAM lines & explicit `not set` MUST NEVER falsely report a healthy shader heap!
    assert_eq!(
        parse_nvidia_shader_heap_mb(
            "GPU: NVIDIA GeForce RTX 4070 (12288 MB VRAM)\nDRS 0x001ABC0F: not set\n"
        ),
        None
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("Dedicated VRAM: 16384 MiB\nSystem RAM: 32768 MB\n"),
        None
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("Current shader heap: 2 GiB\n"),
        Some(2048)
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("DRS 0x001ABC0F = 0x20000000\n"),
        Some(512)
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("DRS 0x001ABC0F = 2147483648\n"),
        Some(2048)
    );
    // R2-P2-2: Pass 1 must never match hardware-memory lines containing `current`/`size`
    // ahead of a real DRS/heap line, nor return VRAM size when no heap value is present.
    assert_eq!(
        parse_nvidia_shader_heap_mb(
            "Adapter: RTX 4090 (Current VRAM size: 24576 MB)\nDRS 0x001ABC0F: 512 MiB\n"
        ),
        Some(512)
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("VRAM size: 12288 MB\n"),
        None
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("Adapter: RTX 4080 (Current VRAM: 16384 MB)\n"),
        None
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb("Current size: 2048 MiB\n"),
        Some(2048)
    );

    // Nit 1: `blobs*` and `active*` `.bin` files are protected unconditionally.
    assert!(!is_prunable_cache_file(false, "blobs_extra.bin"));
    assert!(!is_prunable_cache_file(false, "active_cache.bin"));
    assert!(!is_prunable_cache_file(true, "blobs_extra.bin"));

    // P2-2: Defense-in-depth uninstaller refuses manually crafted plan targeting `save-backups`.
    let sb = TestSandbox::new("v240_p2_2_uninstall_save_backups");
    let root = sb.path().join("LivingPrism");
    let save_backups = root.join("save-backups");
    fs::create_dir_all(&save_backups).unwrap();
    fs::write(save_backups.join("marker.txt"), "SACRED_BACKUP").unwrap();
    let crafted = UninstallPlan {
        workspace_root: root.clone(),
        mode: WorkspaceMode::ManagedLocalAppData,
        dirs_to_remove: vec![save_backups.clone()],
        files_to_remove: Vec::new(),
        shortcuts_to_remove: Vec::new(),
        remove_hkcu_registry: false,
        self_delete_exe: None,
        protected_data_dir: root.join("data"),
    };
    let err = execute_uninstall_plan(&crafted, false).unwrap_err();
    assert!(err.contains("save-backups"), "got: {err}");
    assert!(save_backups.join("marker.txt").is_file());
}

// ============================================================================
// 26. LivingPrism v2.4.1 — AMDNR Mochi Completeness, Cache Pruner & Uninstall Safety
// ============================================================================

#[test]
fn v241_amdnr_incomplete_mochi_and_dani_warnings_cache_prune_and_uninstall_integrity() {
    let sb = TestSandbox::new("v241_amdnr_integrity");
    let ws_root = sb.path().join("LivingPrism");
    let rt = ws_root.join("runtime");
    fs::create_dir_all(&rt).unwrap();

    // 1. Old partial import: MochizukiNrRuntime.dll WITHOUT dlssnr-amd\ + nvngx_dlssd.dll WITHOUT neuralhub_host.dll
    fs::write(rt.join("d3d12.dll"), b"PROXY").unwrap();
    fs::write(rt.join("OptiScaler.ini"), b"[Spoofing]\r\nDxgi = false\r\n").unwrap();
    fs::write(rt.join("MochizukiNrRuntime.dll"), b"MOCHI_DLL").unwrap();
    fs::create_dir_all(rt.join(r"AMDNR-NeuralHub-090\data")).unwrap();
    fs::write(rt.join(r"AMDNR-NeuralHub-090\data\nvngx_dlssd.dll"), b"DLSSD_ONLY").unwrap();

    let partial = inspect_amdnr(&ws_root);
    assert!(partial.is_installed());
    assert!(!partial.has_mochi_nr, "Mochi MUST NOT report complete without dlssnr-amd\\");
    assert!(partial.has_mochi_dll_only, "Mochi DLL-only state must be flagged");
    assert!(!partial.has_dani_rr, "Dani-RR MUST NOT report complete without neuralhub_host.dll");
    assert!(partial.has_dani_partial, "Dani-RR partial state must be flagged");
    assert!(partial.has_incomplete_components());
    assert!(partial.incomplete_warning(false).unwrap().contains("dlssnr-amd"));
    assert!(partial.incomplete_warning(true).unwrap().contains("dlssnr-amd"));

    // Recommender must surface bilingual warnings on AMD GPUs when Mochi/Dani are incomplete
    let amd = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 65_536,
        hz: 240,
        free_disk_mb: 200_000,
        is_x3d: true,
    });
    let rec_partial = recommend(&amd, Preset::Balanced, &partial);
    assert!(rec_partial.warnings_en.iter().any(|w| w.contains("dlssnr-amd")));
    assert!(rec_partial.warnings_ar.iter().any(|w| w.contains("dlssnr-amd")));
    assert!(rec_partial.warnings_en.iter().any(|w| w.contains("neuralhub_host.dll")));
    assert!(rec_partial.warnings_ar.iter().any(|w| w.contains("neuralhub_host.dll")));

    // 2. Complete the AMDNR install via full recursive import from a `bin\` source layout
    let src_parent = sb.path().join("AMDNR_Complete_Release");
    let src_bin = src_parent.join("bin");
    fs::create_dir_all(src_bin.join(r"dlssnr-amd\aco\rdna3")).unwrap();
    fs::create_dir_all(src_bin.join(r"dlssnr-amd\shaders\wilsjo2")).unwrap();
    fs::create_dir_all(src_bin.join(r"AMDNR-Runtimes\mochizuki")).unwrap();
    fs::create_dir_all(src_bin.join(r"AMDNR-NeuralHub-090\data")).unwrap();
    fs::create_dir_all(src_bin.join("OptiScaler")).unwrap();
    fs::write(src_bin.join("d3d12.dll"), b"PROXY_FULL").unwrap();
    fs::write(src_bin.join("OptiScaler.ini"), b"[Spoofing]\r\nDxgi = true\r\n").unwrap();
    fs::write(src_bin.join("MochizukiNrRuntime.dll"), b"MOCHI_FULL").unwrap();
    fs::write(src_bin.join(r"dlssnr-amd\CC_SILVER_AARDWOLD.bin"), b"WEIGHTS_FULL").unwrap();
    fs::write(src_bin.join(r"dlssnr-amd\aco\rdna3\d3d12_outer.nra"), b"NRA").unwrap();
    fs::write(src_bin.join(r"dlssnr-amd\shaders\wilsjo2\wilsjo2_os.spv"), b"SPV").unwrap();
    fs::write(src_bin.join(r"AMDNR-Runtimes\mochizuki\nr-profile.ini"), b"[Mochi]\r\n").unwrap();
    fs::write(src_bin.join(r"AMDNR-NeuralHub-090\neuralhub_host.dll"), b"HOST_FULL").unwrap();
    fs::write(src_bin.join(r"AMDNR-NeuralHub-090\data\nvngx_dlssd.dll"), b"DLSSD_FULL").unwrap();
    fs::write(src_bin.join(r"OptiScaler\amd_fidelityfx_denoiser_dx12.dll"), b"FSR_RR").unwrap();

    let n = import_amdnr_from_folder(&ws_root, &src_parent).expect("import from parent\\bin");
    assert_eq!(n, 10);
    let complete = inspect_amdnr(&ws_root);
    assert!(complete.has_mochi_nr);
    assert!(!complete.has_mochi_dll_only);
    assert!(complete.has_dani_rr);
    assert!(!complete.has_dani_partial);
    assert!(!complete.has_incomplete_components());
    assert!(complete.dxgi_spoofing_safe);

    // 3. Shader cache auto-pruner MUST NEVER touch dlssnr-amd\, AMDNR-Runtimes\, or AMDNR-NeuralHub-090\
    assert!(!is_allowed_cache_root_subdir("dlssnr-amd"));
    assert!(!is_allowed_cache_root_subdir("AMDNR-Runtimes"));
    assert!(!is_allowed_cache_root_subdir("AMDNR-NeuralHub-090"));
    fs::create_dir_all(ws_root.join(r"cache\shaders")).unwrap();
    fs::write(ws_root.join(r"cache\shaders\old_shader.dxil"), vec![0u8; 4096]).unwrap();
    let prune_rep = prune_shader_cache_to_bytes(&ws_root, 0).expect("prune cache");
    assert_eq!(prune_rep.deleted_files, 1);
    assert!(rt.join(r"dlssnr-amd\CC_SILVER_AARDWOLD.bin").is_file());
    assert!(rt.join(r"AMDNR-Runtimes\mochizuki\nr-profile.ini").is_file());
    assert!(rt.join(r"AMDNR-NeuralHub-090\neuralhub_host.dll").is_file());

    // 4. Managed uninstaller cleanly removes runtime\ including all imported AMDNR dirs while NEVER touching saves!
    let save_file = ws_root.join(r"data\7952987A\saves\slot01.sav");
    fs::create_dir_all(save_file.parent().unwrap()).unwrap();
    fs::write(&save_file, b"SACRED_PLAYER_SAVE").unwrap();
    let ws = WorkspacePaths::from_root(&ws_root);
    let plan = build_uninstall_plan(&ws, None, &ws_root, &[]);
    let urep = execute_uninstall_plan(&plan, false).expect("uninstall managed with AMDNR");
    assert!(urep.removed_paths.iter().any(|p| p == &rt));
    assert!(!rt.exists(), "runtime\\ with nested AMDNR dirs must be removed cleanly");
    assert!(save_file.is_file(), "user saves MUST NEVER be touched by uninstall");
    assert_eq!(fs::read(&save_file).unwrap(), b"SACRED_PLAYER_SAVE");
}

#[test]
fn v242_rdna3_handheld_uma_780m_does_not_enable_true_async_compute() {
    let sb = TestSandbox::new("v242_780m_ace");
    let no_amdnr = inspect_amdnr(sb.path());
    let specs_780m = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x15BF,
        gpu_name: "AMD Radeon 780M Graphics",
        vram_mb: 4_096,
        ram_total_mb: 16_384,
        hz: 120,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    assert!(specs_780m.gpu.is_amd_uma_apu());
    let rec_780m = recommend(&specs_780m, Preset::Balanced, &no_amdnr);
    assert_eq!(
        find_ps1(&rec_780m.user_ps1_vars, "LARP_TRUE_ASYNC_COMPUTE"),
        None,
        "RDNA 3 handheld UMA (Radeon 780M 0x15BF) must NOT auto-enable LARP_TRUE_ASYNC_COMPUTE"
    );

    let specs_7900xt = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x744C,
        gpu_name: "AMD Radeon RX 7900 XT",
        vram_mb: 20_480,
        ram_total_mb: 32_768,
        hz: 165,
        free_disk_mb: 200_000,
        is_x3d: true,
    });
    assert!(!specs_7900xt.gpu.is_amd_uma_apu());
    let rec_7900xt = recommend(&specs_7900xt, Preset::Balanced, &no_amdnr);
    assert_eq!(
        find_ps1(&rec_7900xt.user_ps1_vars, "LARP_TRUE_ASYNC_COMPUTE"),
        None,
        "Desktop presets keep LARP_TRUE_ASYNC_COMPUTE unset by default so 6-8 recording threads stay active"
    );
}

// ============================================================================
// 27. LivingPrism v1.0.0-beta.6 — NVIDIA VODKA Parity, sync_interval=1,
//     AMD Zero-Regression Lock, and Pre-Launch Auto nv-profile + Fallback
// ============================================================================

#[test]
fn beta6_nvidia_rtx40_rtx50_balanced_parity_preset_k_sync_interval_and_no_forced_fg() {
    let absent = amdnr_absent_status();

    let rigs: [(&str, u32, u64, ConsoleProfile, &str); 7] = [
        ("NVIDIA GeForce RTX 4060", 0x2882, 8_192, ConsoleProfile::SeriesS, "balanced"),
        ("NVIDIA GeForce RTX 4060 Ti", 0x2805, 16_384, ConsoleProfile::SeriesX, "quality"),
        ("NVIDIA GeForce RTX 4070", 0x2786, 12_288, ConsoleProfile::SeriesX, "quality"),
        ("NVIDIA GeForce RTX 4070 Ti", 0x2782, 12_288, ConsoleProfile::SeriesX, "quality"),
        ("NVIDIA GeForce RTX 4090", 0x2684, 24_576, ConsoleProfile::SeriesX, "quality"),
        ("NVIDIA GeForce RTX 5070 Ti", 0x2C05, 16_384, ConsoleProfile::SeriesX, "quality"),
        ("NVIDIA GeForce RTX 5090", 0x2B85, 32_768, ConsoleProfile::SeriesX, "quality"),
    ];

    for (gpu_name, device_id, vram_mb, expected_console, expected_bal_mode) in rigs {
        for hz in [60u32, 144, 240] {
            let specs = mock_specs(MockRig {
                vendor_id: VENDOR_NVIDIA,
                device_id,
                gpu_name,
                vram_mb,
                ram_total_mb: 32_768,
                hz,
                free_disk_mb: 250_000,
                is_x3d: false,
            });

            let bal = recommend(&specs, Preset::Balanced, &absent);
            assert_eq!(bal.console_profile, expected_console, "{gpu_name} @{hz}Hz console tier");
            assert_eq!(find_ps1(&bal.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"), "{gpu_name} Balanced DLSS Preset K");
            assert_eq!(find_ps1(&bal.user_ps1_vars, "LARP_HOST_FLOAT"), None, "{gpu_name} Balanced must not force LARP_HOST_FLOAT");
            assert_eq!(find_ini(&bal.settings_ini, "picture", "sync_interval"), Some("1"), "{gpu_name} Balanced sync_interval=1");
            assert_eq!(find_ini(&bal.settings_ini, "picture", "frame_generation"), Some("off"), "{gpu_name} Balanced FG=off");
            assert_eq!(find_ini(&bal.settings_ini, "picture", "frame_generator"), Some("dlss"), "{gpu_name} Balanced DLSS FG backend");
            assert_eq!(find_ini(&bal.settings_ini, "picture", "upscaler"), Some("dlss"), "{gpu_name} Balanced DLSS");
            assert_eq!(find_ini(&bal.settings_ini, "picture", "upscaler_mode"), Some(expected_bal_mode), "{gpu_name} Balanced mode");
            assert_eq!(find_ini(&bal.settings_ini, "picture", "reflex"), Some("on"), "{gpu_name} Balanced Reflex ON");
            assert_eq!(find_ini(&bal.settings_ini, "untested", "reflection_quality"), Some("low"), "{gpu_name} Balanced reflection_quality=low");
            assert_eq!(find_ini(&bal.settings_ini, "untested", "global_illumination_quality"), Some("medium"), "{gpu_name} Balanced GI=medium");
            assert_eq!(find_ini(&bal.settings_ini, "untested", "lighting_quality"), Some("medium"), "{gpu_name} Balanced lighting=medium");
            assert_eq!(find_ini(&bal.settings_ini, "untested", "bvh_quality"), Some("medium"), "{gpu_name} Balanced bvh=medium");
            assert_eq!(find_ini(&bal.settings_ini, "untested", "water_quality"), Some("medium"), "{gpu_name} Balanced water=medium");
            assert_eq!(find_ini(&bal.settings_ini, "untested", "vrs_enabled"), Some("off"), "{gpu_name} Balanced must emit vrs_enabled=off");

            // Hard invariant: never pair frame_rate=60 with active frame_generation
            let fps = find_ini(&bal.settings_ini, "picture", "frame_rate").unwrap();
            let fg = find_ini(&bal.settings_ini, "picture", "frame_generation").unwrap();
            assert!(!(fps == "60" && fg != "off"));

            let perf = recommend(&specs, Preset::MaxFps, &absent);
            assert_eq!(find_ps1(&perf.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"), "{gpu_name} MaxFps Preset K");
            assert_eq!(find_ini(&perf.settings_ini, "picture", "sync_interval"), Some("1"), "{gpu_name} MaxFps sync_interval=1");
            assert_eq!(find_ini(&perf.settings_ini, "picture", "frame_generation"), Some("off"), "{gpu_name} MaxFps FG=off");
            assert_eq!(find_ini(&perf.settings_ini, "untested", "reflection_quality"), Some("low"));
            assert_eq!(find_ini(&perf.settings_ini, "untested", "bvh_quality"), Some("medium"));
            assert_eq!(find_ini(&perf.settings_ini, "untested", "water_quality"), Some("medium"));
            assert_eq!(find_ini(&perf.settings_ini, "untested", "vrs_enabled"), Some("off"));

            let ultra = recommend(&specs, Preset::UltraRr, &absent);
            assert_eq!(find_ps1(&ultra.user_ps1_vars, "LARP_DLSS_PRESET"), Some("K"), "{gpu_name} UltraRr Preset K");
            assert_eq!(find_ini(&ultra.settings_ini, "picture", "sync_interval"), Some("1"), "{gpu_name} UltraRr sync_interval=1");
            assert_eq!(find_ini(&ultra.settings_ini, "picture", "ray_reconstruction"), Some("on"), "{gpu_name} UltraRr DLSS-RR");
            assert_eq!(find_ini(&ultra.settings_ini, "untested", "reflection_quality"), Some("high"));
            assert_eq!(find_ini(&ultra.settings_ini, "untested", "global_illumination_quality"), Some("high"));
            assert_eq!(find_ini(&ultra.settings_ini, "untested", "lighting_quality"), Some("high"));
            assert_eq!(find_ini(&ultra.settings_ini, "untested", "bvh_quality"), Some("high"));
            assert_eq!(find_ini(&ultra.settings_ini, "untested", "water_quality"), Some("high"));
            assert_eq!(find_ini(&ultra.settings_ini, "untested", "vrs_enabled"), Some("off"));
        }
    }

    // Verify 16 GB RTX 4060 Ti is NOT blocked into Series S / low textures.
    let rtx4060ti_16g = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2805,
        gpu_name: "NVIDIA GeForce RTX 4060 Ti",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 165,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    let r4060ti = recommend(&rtx4060ti_16g, Preset::Balanced, &absent);
    assert_eq!(r4060ti.console_profile, ConsoleProfile::SeriesX);
    assert_eq!(find_ini(&r4060ti.settings_ini, "picture", "texture_detail"), Some("full"));
    assert_eq!(find_ini(&r4060ti.settings_ini, "picture", "frame_generator"), Some("dlss"));

    // Verify FG + 60 FPS cap guard helper directly.
    assert_eq!(guard_frame_rate_for_fg("60", "2x"), "120");
    assert_eq!(guard_frame_rate_for_fg("60", "3x"), "120");
    assert_eq!(guard_frame_rate_for_fg("60", "4x"), "120");
    assert_eq!(guard_frame_rate_for_fg("60", "off"), "60");
    assert_eq!(guard_frame_rate_for_fg("120", "2x"), "120");

    // Verify apply_recommendation writes sync_interval=1 & LARP_DLSS_PRESET=K cleanly without forcing LARP_HOST_FLOAT.
    let sb = TestSandbox::new("beta6_nv_apply");
    let rtx5090 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2B85,
        gpu_name: "NVIDIA GeForce RTX 5090",
        vram_mb: 32_768,
        ram_total_mb: 65_536,
        hz: 240,
        free_disk_mb: 500_000,
        is_x3d: false,
    });
    let rec = recommend(&rtx5090, Preset::Balanced, &absent);
    apply_recommendation(sb.path(), &rec, &absent).expect("apply RTX 5090 Balanced");
    let ini = fs::read_to_string(sb.path().join(r"data\7952987A\settings.ini")).unwrap();
    let ps1 = fs::read_to_string(sb.path().join("user.ps1")).unwrap();
    assert_eq!(read_ini_value(&ini, "picture", "sync_interval").as_deref(), Some("1"));
    assert_eq!(read_ini_value(&ini, "picture", "frame_generation").as_deref(), Some("off"));
    assert_eq!(read_ini_value(&ini, "untested", "reflection_quality").as_deref(), Some("low"));
    assert_eq!(read_ini_value(&ini, "untested", "global_illumination_quality").as_deref(), Some("medium"));
    assert_eq!(read_ini_value(&ini, "untested", "lighting_quality").as_deref(), Some("medium"));
    assert_eq!(read_ps1_env_value(&ps1, "LARP_DLSS_PRESET").as_deref(), Some("K"));
    assert_eq!(read_ps1_env_value(&ps1, "LARP_HOST_FLOAT"), None);
}

#[test]
fn beta6_amd_rdna2_3_35_4_presets_fully_preserved_with_sync_interval_1() {
    let absent = amdnr_absent_status();
    let full = amdnr_full_status();

    // 1. RDNA 4 flagship: RX 9070 XT + 9800X3D
    let mut rx9070xt = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 65_536,
        hz: 240,
        free_disk_mb: 300_000,
        is_x3d: true,
    });
    rx9070xt.cpu.brand = "AMD Ryzen 7 9800X3D 8-Core Processor".to_string();
    for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
        let rec = recommend(&rx9070xt, preset, &full);
        assert_eq!(find_ini(&rec.settings_ini, "picture", "sync_interval"), Some("1"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_PACK_COPIES"), None);
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_ALIAS_SHARE"), Some("0"));
        assert_eq!(find_ini(&rec.settings_ini, "untested", "vrs_enabled"), Some("off"));
        assert_eq!(find_ini(&rec.optiscaler_ini, "Spoofing", "Dxgi"), Some("false"));
    }
    let rx9070_bal = recommend(&rx9070xt, Preset::Balanced, &absent);
    assert_eq!(find_ini(&rx9070_bal.settings_ini, "picture", "upscaler"), Some("fsr"));
    assert_eq!(find_ini(&rx9070_bal.settings_ini, "picture", "upscaler_mode"), Some("ultra quality"));
    assert_eq!(find_ini(&rx9070_bal.settings_ini, "picture", "frame_generation"), Some("off"));
    assert_eq!(find_ini(&rx9070_bal.settings_ini, "picture", "antilag2"), Some("off"));
    assert_eq!(find_ini(&rx9070_bal.settings_ini, "untested", "global_illumination_quality"), Some("high"));
    assert_eq!(find_ini(&rx9070_bal.settings_ini, "untested", "lighting_quality"), Some("high"));
    assert_eq!(find_ini(&rx9070_bal.settings_ini, "untested", "reflection_quality"), Some("high"));
    assert_eq!(find_ini(&rx9070_bal.settings_ini, "untested", "bvh_quality"), Some("high"));
    assert_eq!(find_ini(&rx9070_bal.settings_ini, "untested", "water_quality"), Some("high"));

    // 2. RDNA 3 desktop: RX 7900 XTX 24 GB
    let rx7900xtx = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x744C,
        gpu_name: "AMD Radeon RX 7900 XTX",
        vram_mb: 24_576,
        ram_total_mb: 32_768,
        hz: 165,
        free_disk_mb: 250_000,
        is_x3d: false,
    });
    for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
        let rec = recommend(&rx7900xtx, preset, &absent);
        assert_eq!(find_ini(&rec.settings_ini, "picture", "sync_interval"), Some("1"));
        assert_eq!(find_ini(&rec.settings_ini, "picture", "upscaler"), Some("fsr"));
        assert_eq!(find_ini(&rec.settings_ini, "picture", "frame_generation"), Some("off"));
        assert_eq!(find_ini(&rec.settings_ini, "picture", "antilag2"), Some("off"));
        assert_eq!(find_ini(&rec.settings_ini, "untested", "vrs_enabled"), Some("off"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_PACK_COPIES"), None);
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_ALIAS_SHARE"), Some("0"));
    }

    // 3. RDNA 2 desktop: RX 6800 XT 16 GB
    let rx6800xt = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x73BF,
        gpu_name: "AMD Radeon RX 6800 XT",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
        let rec = recommend(&rx6800xt, preset, &absent);
        assert_eq!(rec.console_profile, ConsoleProfile::SeriesX);
        assert_eq!(find_ini(&rec.settings_ini, "picture", "sync_interval"), Some("1"));
        assert_eq!(find_ini(&rec.settings_ini, "picture", "upscaler"), Some("fsr"));
        assert_eq!(find_ini(&rec.settings_ini, "picture", "frame_generation"), Some("off"));
        assert_eq!(find_ini(&rec.settings_ini, "picture", "antilag2"), Some("off"));
        assert_eq!(find_ini(&rec.settings_ini, "untested", "vrs_enabled"), Some("off"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_PACK_COPIES"), None);
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_ALIAS_SHARE"), Some("0"));
    }

    // 4. RDNA 3 & RDNA 3.5 Handheld APUs: Radeon 780M & Radeon 890M
    for (name, did) in [
        ("AMD Radeon 780M Graphics", 0x15BFu32),
        ("AMD Radeon(TM) 890M Graphics", 0x150Eu32),
    ] {
        let hh = mock_specs(MockRig {
            vendor_id: VENDOR_AMD,
            device_id: did,
            gpu_name: name,
            vram_mb: 8_192,
            ram_total_mb: 16_384,
            hz: 120,
            free_disk_mb: 150_000,
            is_x3d: false,
        });
        let rec = recommend(&hh, Preset::Balanced, &absent);
        assert_eq!(rec.console_profile, ConsoleProfile::SeriesS, "{name} must stay Series S");
        assert_eq!(find_ini(&rec.settings_ini, "picture", "sync_interval"), Some("1"), "{name} sync_interval=1");
        assert_eq!(find_ini(&rec.settings_ini, "picture", "upscaler"), Some("fsr"));
        assert_eq!(find_ini(&rec.settings_ini, "picture", "frame_generation"), Some("off"));
        assert_eq!(find_ini(&rec.settings_ini, "picture", "antilag2"), Some("off"));
        assert_eq!(find_ini(&rec.settings_ini, "untested", "vrs_enabled"), Some("off"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_PACK_COPIES"), None);
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_ALIAS_SHARE"), Some("1"));
        assert_eq!(find_ps1(&rec.user_ps1_vars, "LARP_TRUE_ASYNC_COMPUTE"), None);
    }
}

#[test]
fn beta6_nv_profile_prelaunch_auto_probe_decline_persistence_and_fallback() {
    // 1. Non-NVIDIA GPUs are ALWAYS a 100% no-op regardless of heap/declined state.
    for vendor in [GpuVendor::Amd, GpuVendor::Intel, GpuVendor::Other(0x9999)] {
        for heap in [None, Some(512), Some(1024), Some(2048)] {
            for declined in [false, true] {
                assert_eq!(
                    decide_nvidia_heap_prelaunch(vendor, heap, declined),
                    NvidiaHeapPrelaunchAction::NotApplicable,
                    "non-NVIDIA {vendor:?} must never prompt or probe"
                );
            }
        }
    }

    // 2. NVIDIA >= 2048 MiB launches cleanly with zero UAC prompt and zero fallback cap.
    assert_eq!(
        decide_nvidia_heap_prelaunch(GpuVendor::Nvidia, Some(NVIDIA_RECOMMENDED_SHADER_HEAP_MB), false),
        NvidiaHeapPrelaunchAction::AlreadyConfigured(2048)
    );
    assert_eq!(
        decide_nvidia_heap_prelaunch(GpuVendor::Nvidia, Some(4096), true),
        NvidiaHeapPrelaunchAction::AlreadyConfigured(4096)
    );

    // 3. NVIDIA < 2048 MiB or unset when NOT declined offers one-time UAC setup.
    assert_eq!(
        decide_nvidia_heap_prelaunch(GpuVendor::Nvidia, None, false),
        NvidiaHeapPrelaunchAction::OfferOneTimeUacSetup { current_mb: None }
    );
    assert_eq!(
        decide_nvidia_heap_prelaunch(GpuVendor::Nvidia, Some(512), false),
        NvidiaHeapPrelaunchAction::OfferOneTimeUacSetup { current_mb: Some(512) }
    );
    assert_eq!(
        decide_nvidia_heap_prelaunch(GpuVendor::Nvidia, Some(1024), false),
        NvidiaHeapPrelaunchAction::OfferOneTimeUacSetup { current_mb: Some(1024) }
    );

    // 4. NVIDIA after decline NEVER nags again and activates LARP_MAX_RESIDENT_MB=250 fallback on <=512/None.
    assert_eq!(
        decide_nvidia_heap_prelaunch(GpuVendor::Nvidia, None, true),
        NvidiaHeapPrelaunchAction::SkipDeclined {
            current_mb: None,
            inject_resident_cap: true,
        }
    );
    assert_eq!(
        decide_nvidia_heap_prelaunch(GpuVendor::Nvidia, Some(512), true),
        NvidiaHeapPrelaunchAction::SkipDeclined {
            current_mb: Some(512),
            inject_resident_cap: true,
        }
    );
    assert_eq!(
        decide_nvidia_heap_prelaunch(GpuVendor::Nvidia, Some(1024), true),
        NvidiaHeapPrelaunchAction::SkipDeclined {
            current_mb: Some(1024),
            inject_resident_cap: false,
        }
    );

    // 5. Real `LivingPrismEngine.exe nv-profile` stdout parsing (including folder names with `16GB`!).
    assert_eq!(
        parse_nvidia_shader_heap_mb(
            "LivingPrismEngine.exe: in no profile, shader heap not set (the driver's 512 MiB); lookup \"E:\\16GB\\LivingPrismEngine.exe\"\r\n"
        ),
        None
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb(
            "LivingPrismEngine.exe: profile \"Larp (shader heap)\", matched application \"LivingPrismEngine.exe\" (lookup \"E:\\16GB\\LivingPrismEngine.exe\"), shader heap 2048 MiB (0x80000000)\r\n"
        ),
        Some(2048)
    );
    assert_eq!(
        parse_nvidia_shader_heap_mb(
            "LivingPrismEngine.exe: profile \"Larp (shader heap)\", matched application \"LivingPrismEngine.exe\" (lookup \"C:\\512MB\\LivingPrismEngine.exe\"), shader heap 1024 MiB (0x40000000)\r\n"
        ),
        Some(1024)
    );

    // 6. Persisted decline marker lifecycle + UiState integration + launch plan fallback verification.
    let sb = TestSandbox::new("beta6_nv_profile_decline_flow");
    let root = sb.path();
    sb.write(r"runtime\LivingPrismEngine.exe", "MZ_FAKE");
    let gd = root.join("Game");
    fs::create_dir_all(&gd).unwrap();
    fs::write(gd.join("game_scarlett_master.exe"), "MZ_FAKE").unwrap();
    write_game_dir(root, &gd).unwrap();

    assert!(!is_nvidia_heap_prompt_declined(root));
    mark_nvidia_heap_prompt_declined(root).expect("persist decline marker");
    assert!(root.join(NVIDIA_HEAP_DECLINED_MARKER).is_file());
    assert!(is_nvidia_heap_prompt_declined(root));

    let mut ui = UiState::load_read_only(root.to_path_buf(), Lang::En);
    ui.specs = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2C05,
        gpu_name: "NVIDIA GeForce RTX 5070 Ti",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 240,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    ui.nv_heap_prompt_declined = is_nvidia_heap_prompt_declined(root);
    ui.nv_shader_heap_mb = None;
    assert_eq!(
        ui.nvidia_heap_prelaunch_action(),
        NvidiaHeapPrelaunchAction::SkipDeclined {
            current_mb: None,
            inject_resident_cap: true,
        }
    );

    // Launch plan injects LARP_MAX_RESIDENT_MB=400 fallback on >=12 GB NVIDIA (RTX 5070 Ti 16 GB)
    // and 250 on <=8 GB NVIDIA when declined on NVIDIA default heap.
    let plan_declined = build_direct_larp_launch_plan_with_context(
        root,
        ConsoleProfile::SeriesX,
        LaunchContext {
            launcher_is_ar: false,
            gpu_vendor: GpuVendor::Nvidia,
            gpu_vram_mb: ui.specs.gpu.vram_mb,
            nv_shader_heap_mb: ui.nv_shader_heap_mb,
        },
    )
    .expect("build launch plan with declined NVIDIA heap");
    assert_eq!(
        find_ps1(&plan_declined.env, "LARP_MAX_RESIDENT_MB"),
        Some("400")
    );
    let plan_declined_8g = build_direct_larp_launch_plan_with_context(
        root,
        ConsoleProfile::SeriesS,
        LaunchContext {
            launcher_is_ar: false,
            gpu_vendor: GpuVendor::Nvidia,
            gpu_vram_mb: 8_192,
            nv_shader_heap_mb: ui.nv_shader_heap_mb,
        },
    )
    .expect("build launch plan with declined 8 GB NVIDIA heap");
    assert_eq!(
        find_ps1(&plan_declined_8g.env, "LARP_MAX_RESIDENT_MB"),
        Some("250")
    );

    // Once 2048 MiB is applied & verified, decline marker clears and fallback cap is removed.
    clear_nvidia_heap_prompt_declined(root);
    assert!(!is_nvidia_heap_prompt_declined(root));
    ui.nv_heap_prompt_declined = false;
    ui.nv_shader_heap_mb = Some(2048);
    assert_eq!(
        ui.nvidia_heap_prelaunch_action(),
        NvidiaHeapPrelaunchAction::AlreadyConfigured(2048)
    );
    let plan_2048 = build_direct_larp_launch_plan_with_context(
        root,
        ConsoleProfile::SeriesX,
        LaunchContext {
            launcher_is_ar: false,
            gpu_vendor: GpuVendor::Nvidia,
            gpu_vram_mb: ui.specs.gpu.vram_mb,
            nv_shader_heap_mb: ui.nv_shader_heap_mb,
        },
    )
    .expect("build launch plan with 2048 MiB NVIDIA heap");
    assert_eq!(find_ps1(&plan_2048.env, "LARP_MAX_RESIDENT_MB"), None);
}

#[test]
fn beta6_p2_5_fg_60fps_cap_guard_blocks_forward_backward_stepping_and_save() {
    let absent = amdnr_absent_status();
    let rtx4090 = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2684,
        gpu_name: "NVIDIA GeForce RTX 4090",
        vram_mb: 24_576,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 200_000,
        is_x3d: false,
    });

    // 1. Stepping FrameRateLimit forward & backward while FG is active MUST skip Fps60!
    for fg in [FrameGenChoice::X2, FrameGenChoice::X3, FrameGenChoice::X4] {
        let mut gfx = GraphicsSettings::from_preset(&rtx4090, Preset::Balanced, &absent);
        gfx.frame_generation = fg;

        // Forward from Fps40 must jump straight over Fps60 -> Fps120.
        gfx.frame_rate = FrameRateChoice::Fps40;
        assert!(gfx.step(GraphicsSettingId::FrameRateLimit, 1, &rtx4090, &absent));
        assert_eq!(
            gfx.frame_rate,
            FrameRateChoice::Fps120,
            "forward stepping FrameRateLimit with FG {fg:?} must skip Fps60"
        );

        // Backward from Fps120 must jump straight over Fps60 -> Fps40.
        gfx.frame_rate = FrameRateChoice::Fps120;
        assert!(gfx.step(GraphicsSettingId::FrameRateLimit, -1, &rtx4090, &absent));
        assert_eq!(
            gfx.frame_rate,
            FrameRateChoice::Fps40,
            "backward stepping FrameRateLimit with FG {fg:?} must skip Fps60"
        );
    }

    // 2. When FG is Off, Fps60 remains freely selectable in both directions.
    let mut gfx_off = GraphicsSettings::from_preset(&rtx4090, Preset::Balanced, &absent);
    gfx_off.frame_generation = FrameGenChoice::Off;
    gfx_off.frame_rate = FrameRateChoice::Fps40;
    assert!(gfx_off.step(GraphicsSettingId::FrameRateLimit, 1, &rtx4090, &absent));
    assert_eq!(gfx_off.frame_rate, FrameRateChoice::Fps60);
    gfx_off.frame_rate = FrameRateChoice::Fps120;
    assert!(gfx_off.step(GraphicsSettingId::FrameRateLimit, -1, &rtx4090, &absent));
    assert_eq!(gfx_off.frame_rate, FrameRateChoice::Fps60);

    // 3. Stepping FrameGeneration ON (forward Off->X2 OR backward Off->X4) while at Fps60 bumps to Fps120.
    for dir in [1i8, -1i8] {
        let mut gfx = GraphicsSettings::from_preset(&rtx4090, Preset::Balanced, &absent);
        gfx.frame_generation = FrameGenChoice::Off;
        gfx.frame_rate = FrameRateChoice::Fps60;
        assert!(gfx.step(GraphicsSettingId::FrameGeneration, dir, &rtx4090, &absent));
        assert_ne!(gfx.frame_generation, FrameGenChoice::Off);
        assert_eq!(
            gfx.frame_rate,
            FrameRateChoice::Fps120,
            "enabling FG (dir={dir}) from Fps60 must bump frame_rate to Fps120"
        );
    }

    // 4. apply_graphics_settings MUST NEVER write `frame_rate = 60` when FG is active,
    //    even if a caller constructs/loads a conflicting GraphicsSettings struct directly.
    for fg in [FrameGenChoice::X2, FrameGenChoice::X3, FrameGenChoice::X4] {
        let sb = TestSandbox::new("beta6_p2_5_apply_fg_guard");
        let mut gfx = GraphicsSettings::from_preset(&rtx4090, Preset::Balanced, &absent);
        gfx.frame_generation = fg;
        gfx.frame_rate = FrameRateChoice::Fps60;
        apply_graphics_settings(sb.path(), &gfx, &rtx4090, &absent).expect("apply guarded gfx");
        let ini = fs::read_to_string(sb.path().join(r"data\7952987A\settings.ini")).unwrap();
        assert_eq!(
            read_ini_value(&ini, "picture", "frame_generation").as_deref(),
            Some(fg.as_ini())
        );
        assert_eq!(
            read_ini_value(&ini, "picture", "frame_rate").as_deref(),
            Some("120"),
            "apply_graphics_settings must guard frame_rate=60 -> 120 when FG={fg:?}"
        );
    }

    // 5. apply_graphics_settings with FG Off preserves frame_rate = 60 normally.
    let sb_off = TestSandbox::new("beta6_p2_5_apply_fg_off");
    let mut gfx_60 = GraphicsSettings::from_preset(&rtx4090, Preset::Balanced, &absent);
    gfx_60.frame_generation = FrameGenChoice::Off;
    gfx_60.frame_rate = FrameRateChoice::Fps60;
    apply_graphics_settings(sb_off.path(), &gfx_60, &rtx4090, &absent).expect("apply 60fps fg off");
    let ini_off = fs::read_to_string(sb_off.path().join(r"data\7952987A\settings.ini")).unwrap();
    assert_eq!(read_ini_value(&ini_off, "picture", "frame_generation").as_deref(), Some("off"));
    assert_eq!(read_ini_value(&ini_off, "picture", "frame_rate").as_deref(), Some("60"));
}

#[test]
fn beta8_p2_3_amd_radeon_780m_16gb_carveout_uses_128mb_kept_mips() {
    let absent = amdnr_absent_status();
    let specs_780m_16gb = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x15BF,
        gpu_name: "AMD Radeon 780M Graphics",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 120,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    assert_eq!(specs_780m_16gb.gpu.arch, GpuArch::Rdna3);
    assert!(
        specs_780m_16gb.gpu.is_amd_uma_apu(),
        "Radeon 780M (0x15BF) must be classified as AMD UMA APU"
    );
    for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
        let rec = recommend(&specs_780m_16gb, preset, &absent);
        assert_eq!(
            find_ps1(&rec.user_ps1_vars, "LARP_KEPT_MIPS_MB"),
            Some("128"),
            "16 GiB UMA carveout Radeon 780M ({preset:?}) must cap LARP_KEPT_MIPS_MB to 128 MiB"
        );
    }
}

#[test]
fn beta8_backfill_missing_sync_interval_upgrades_losslessly_and_respects_user_choice() {
    // 1. Fresh install with no settings.ini -> returns Ok(false) and NEVER creates settings.ini.
    let sb_empty = TestSandbox::new("beta8_sync_interval_missing");
    assert!(!backfill_missing_sync_interval(sb_empty.path()).unwrap());
    assert!(!sb_empty.path().join(r"data\7952987A\settings.ini").exists());
    assert!(!sb_empty.path().join("settings.ini").exists());

    // 2. Upgrading pre-beta.6 settings.ini (BOM + CRLF + comments, no sync_interval) ->
    //    inserts `sync_interval = 1` under [picture] losslessly and is strictly idempotent.
    let sb_upgrade = TestSandbox::new("beta8_sync_interval_upgrade");
    let pre_beta6 = "\u{FEFF}; Pre-beta.6 user config\r\n\
        [picture]\r\n\
        resolution = 2560x1440 ; keep inline comment\r\n\
        frame_rate = 120\r\n\
        ; sync_interval = 2\r\n\
        upscaler = dlss\r\n\
        \r\n\
        [untested]\r\n\
        vrs_enabled = off\r\n";
    let ini_path = sb_upgrade.write(r"data\7952987A\settings.ini", pre_beta6);

    assert!(backfill_missing_sync_interval(sb_upgrade.path()).unwrap());
    let after = fs::read_to_string(&ini_path).unwrap();
    assert!(after.starts_with('\u{FEFF}'), "UTF-8 BOM preserved");
    assert!(after.contains("; Pre-beta.6 user config\r\n"), "top comment preserved");
    assert!(
        after.contains("resolution = 2560x1440 ; keep inline comment\r\n"),
        "existing keys & inline comments preserved"
    );
    assert!(after.contains("; sync_interval = 2\r\n"), "commented line preserved");
    assert_eq!(read_ini_value(&after, "picture", "sync_interval").as_deref(), Some("1"));
    assert_eq!(read_ini_value(&after, "untested", "vrs_enabled").as_deref(), Some("off"));
    assert!(list_backups(sb_upgrade.path()).is_empty(), "silent backfill must not pollute rollback stack");

    // Second call is a zero-write no-op.
    assert!(!backfill_missing_sync_interval(sb_upgrade.path()).unwrap());
    assert_eq!(fs::read_to_string(&ini_path).unwrap(), after);

    // 3. Explicit `0` (VSync OFF) and `1` are strictly preserved, while Xbox's half-refresh
    //    lock values (`default` and `2`, case-insensitive) are losslessly normalized to `1`.
    for (idx, line) in [
        "sync_interval = 0",
        "sync_interval = 1",
        "SYNC_INTERVAL = 0 ; user VSync OFF",
    ]
    .iter()
    .enumerate()
    {
        let sb_user = TestSandbox::new(&format!("beta8_sync_interval_keep_{idx}"));
        let raw = format!("[picture]\r\nframe_rate = 120\r\n{line}\r\n");
        let p = sb_user.write(r"data\7952987A\settings.ini", &raw);
        assert!(
            !backfill_missing_sync_interval(sb_user.path()).unwrap(),
            "explicit `{line}` must never be overwritten"
        );
        assert_eq!(fs::read_to_string(&p).unwrap(), raw);
    }
    for (idx, line) in [
        "sync_interval = 2",
        "sync_interval = default",
        "SYNC_INTERVAL = DEFAULT ; legacy Xbox default",
        "SYNC_INTERVAL = 2 ; half-refresh lock",
    ]
    .iter()
    .enumerate()
    {
        let sb_norm = TestSandbox::new(&format!("beta8_sync_interval_norm_{idx}"));
        let raw = format!("\u{FEFF}[picture]\r\nframe_rate = 120\r\n{line}\r\n");
        let p = sb_norm.write(r"data\7952987A\settings.ini", &raw);
        assert!(
            backfill_missing_sync_interval(sb_norm.path()).unwrap(),
            "`{line}` must be normalized to sync_interval = 1"
        );
        let after_norm = fs::read_to_string(&p).unwrap();
        assert!(after_norm.starts_with('\u{FEFF}'), "BOM preserved");
        assert_eq!(
            read_ini_value(&after_norm, "picture", "sync_interval").as_deref(),
            Some("1")
        );
        if let Some((_, comment)) = line.split_once(';') {
            assert!(
                after_norm.contains(&format!(";{comment}")),
                "inline comment must be preserved during normalization"
            );
        }
        // Strictly idempotent on second call.
        assert!(!backfill_missing_sync_interval(sb_norm.path()).unwrap());
    }

    // 4. Legacy root `<root>\settings.ini` without [picture] section also backfills cleanly.
    let sb_legacy = TestSandbox::new("beta8_sync_interval_legacy_root");
    let legacy_raw = "[untested]\r\nvrs_enabled = off\r\n";
    let legacy_path = sb_legacy.write("settings.ini", legacy_raw);
    assert!(backfill_missing_sync_interval(sb_legacy.path()).unwrap());
    let legacy_after = fs::read_to_string(&legacy_path).unwrap();
    assert_eq!(read_ini_value(&legacy_after, "picture", "sync_interval").as_deref(), Some("1"));
    assert_eq!(read_ini_value(&legacy_after, "untested", "vrs_enabled").as_deref(), Some("off"));

    // 5. Invalid non-UTF-8 bytes fail closed with InvalidEncoding and leave file untouched.
    let sb_bad = TestSandbox::new("beta8_sync_interval_bad_utf8");
    let raw_bad: Vec<u8> = b"[picture]\r\nframe_rate = 120 ; bad\xFF\xFEbytes\r\n".to_vec();
    let bad_path = sb_bad.write_bytes(r"data\7952987A\settings.ini", &raw_bad);
    let err = backfill_missing_sync_interval(sb_bad.path())
        .expect_err("corrupt non-UTF-8 settings.ini must fail closed");
    assert!(matches!(err, ConfigError::InvalidEncoding { .. }));
    assert_eq!(fs::read(&bad_path).unwrap(), raw_bad);

    // 6. Reparse-point / junction `data` folder fails closed with ConfigError::UnsafePath.
    let sb_j = TestSandbox::new("beta8_sync_interval_junction");
    let ext = TestSandbox::new("beta8_sync_interval_ext");
    let ext_ini = ext.write(r"7952987A\settings.ini", "[picture]\r\nframe_rate = 120\r\n");
    let junction = sb_j.path().join("data");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(ext.path())
        .status()
        .expect("run mklink /J");
    assert!(status.success(), "mklink /J should succeed in temp sandbox");
    let j_err = backfill_missing_sync_interval(sb_j.path())
        .expect_err("junction data folder must fail closed");
    assert!(matches!(j_err, ConfigError::UnsafePath(_)));
    assert_eq!(
        fs::read_to_string(&ext_ini).unwrap(),
        "[picture]\r\nframe_rate = 120\r\n",
        "external file behind junction must remain untouched"
    );
    let _ = fs::remove_dir(&junction);
}

// ============================================================================
// 28. LivingPrism v1.0.0 — Upgrade Cleanup, NVIDIA/AMD Parity & Safety Suite
// ============================================================================

#[test]
fn v100_patch_user_ps1_strips_retired_and_omitted_recommender_keys_inside_managed_block_only() {
    // 1. User lines OUTSIDE the managed block (even retired or AMD/NVIDIA keys) are NEVER deleted,
    //    while retired keys (`LARP_HOST_FLOAT`, `LARP_TRUE_ASYNC_COMPUTE`, `LARP_UI_THEME`,
    //    `LARP_DARK_TITLE`) AND omitted recommender keys (`LARP_ALIAS_SHARE`, `LARP_PACK_COPIES`,
    //    `LARP_MFG_UNLOCKER`) inside the managed block are stripped cleanly on preset upgrade.
    let old_ps1 = format!(
        "# User manual overrides outside managed block\r\n\
         $env:LARP_HOST_FLOAT = '1' # keep outside\r\n\
         $env:LARP_TRUE_ASYNC_COMPUTE = '1' # keep outside\r\n\
         $env:LARP_ALIAS_SHARE = '1' # keep outside\r\n\
         $env:MY_USER_CUSTOM = 'forever'\r\n\
         \r\n\
         {PS1_BLOCK_START}\r\n\
         $env:LARP_PACK_COPIES = '1'\r\n\
         $env:LARP_ALIAS_SHARE = '1'\r\n\
         $env:LARP_MFG_UNLOCKER = '0'\r\n\
         $env:LARP_HOST_FLOAT = '1'\r\n\
         $env:LARP_TRUE_ASYNC_COMPUTE = '1'\r\n\
         $env:LARP_UI_THEME = '0'\r\n\
         $env:LARP_DARK_TITLE = '0'\r\n\
         $env:LARP_CUSTOM_LOADING = '0'\r\n\
         $env:LARP_PREWARM_MODE = 'full'\r\n\
         $env:LP_SHADER_CACHE_CAP_GB = '15'\r\n\
         $env:LARP_AUTO_FPS = '0'\r\n\
         $env:LARP_KEPT_MIPS_MB = '128'\r\n\
         {PS1_BLOCK_END}\r\n"
    );

    // Upgrade preset (e.g. 8 GB -> 16 GB or AMD -> NVIDIA) intentionally omitting
    // LARP_PACK_COPIES / LARP_ALIAS_SHARE / LARP_MFG_UNLOCKER.
    let new_preset = [
        ("LARP_AUTO_FPS", "0"),
        ("LARP_KEPT_MIPS_MB", "256"),
        ("LARP_DLSS_PRESET", "K"),
        ("LARP_CVV", "1"),
    ];
    let patched = patch_user_ps1(&old_ps1, &new_preset);

    // Everything outside the managed block stays 100% intact.
    let (outside, managed) = patched
        .split_once(PS1_BLOCK_START)
        .expect("managed block start present");
    assert!(outside.contains("$env:LARP_HOST_FLOAT = '1' # keep outside"));
    assert!(outside.contains("$env:LARP_TRUE_ASYNC_COMPUTE = '1' # keep outside"));
    assert!(outside.contains("$env:LARP_ALIAS_SHARE = '1' # keep outside"));
    assert!(outside.contains("$env:MY_USER_CUSTOM = 'forever'"));

    // Inside the managed block: retired + omitted recommender keys are GONE.
    assert!(managed.contains(PS1_MIGRATION_STAMP_V100));
    assert!(!managed.contains("LARP_HOST_FLOAT"));
    assert!(!managed.contains("LARP_TRUE_ASYNC_COMPUTE"));
    assert!(!managed.contains("LARP_UI_THEME"));
    assert!(!managed.contains("LARP_DARK_TITLE"));
    assert!(!managed.contains("LARP_PACK_COPIES"));
    assert!(!managed.contains("LARP_ALIAS_SHARE"));
    assert!(!managed.contains("LARP_MFG_UNLOCKER"));

    // Independent launcher experience toggles inside the managed block ARE preserved.
    assert!(managed.contains("$env:LARP_CUSTOM_LOADING = '0'"));
    assert!(managed.contains("$env:LARP_PREWARM_MODE = 'full'"));
    assert!(managed.contains("$env:LP_SHADER_CACHE_CAP_GB = '15'"));
    // New preset keys are written cleanly.
    assert!(managed.contains("$env:LARP_AUTO_FPS = '0'"));
    assert!(managed.contains("$env:LARP_KEPT_MIPS_MB = '256'"));
    assert!(managed.contains("$env:LARP_DLSS_PRESET = 'K'"));
    assert!(managed.contains("$env:LARP_CVV = '1'"));

    // Strictly idempotent.
    assert_eq!(patch_user_ps1(&patched, &new_preset), patched);

    // 2. End-to-end GPU switch via apply_recommendation: 8 GB AMD -> 16 GB NVIDIA -> 16 GB AMD
    //    never leaks stale cross-vendor managed keys.
    let sb = TestSandbox::new("v100_gpu_upgrade_cleanup");
    let absent = amdnr_absent_status();
    let rx7600_8g = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7480,
        gpu_name: "AMD Radeon RX 7600",
        vram_mb: 8_192,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    let rtx4080_16g = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2704,
        gpu_name: "NVIDIA GeForce RTX 4080",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 144,
        free_disk_mb: 200_000,
        is_x3d: false,
    });
    let rx9070xt_16g = mock_specs(MockRig {
        vendor_id: VENDOR_AMD,
        device_id: 0x7550,
        gpu_name: "AMD Radeon RX 9070 XT",
        vram_mb: 16_384,
        ram_total_mb: 32_768,
        hz: 240,
        free_disk_mb: 200_000,
        is_x3d: true,
    });

    apply_recommendation(sb.path(), &recommend(&rx7600_8g, Preset::Balanced, &absent), &absent)
        .unwrap();
    let ps1_amd8 = fs::read_to_string(sb.path().join("user.ps1")).unwrap();
    assert_eq!(read_ps1_env_value(&ps1_amd8, "LARP_PACK_COPIES"), None);
    assert_eq!(read_ps1_env_value(&ps1_amd8, "LARP_ALIAS_SHARE").as_deref(), Some("1"));

    apply_recommendation(sb.path(), &recommend(&rtx4080_16g, Preset::Balanced, &absent), &absent)
        .unwrap();
    let ps1_nv16 = fs::read_to_string(sb.path().join("user.ps1")).unwrap();
    assert_eq!(read_ps1_env_value(&ps1_nv16, "LARP_PACK_COPIES"), None);
    assert_eq!(read_ps1_env_value(&ps1_nv16, "LARP_ALIAS_SHARE"), None);
    assert_eq!(read_ps1_env_value(&ps1_nv16, "LARP_MFG_UNLOCKER"), None);
    assert_eq!(read_ps1_env_value(&ps1_nv16, "LARP_DLSS_PRESET").as_deref(), Some("K"));
    assert_eq!(read_ps1_env_value(&ps1_nv16, "LARP_CVV").as_deref(), Some("1"));

    apply_recommendation(sb.path(), &recommend(&rx9070xt_16g, Preset::Balanced, &absent), &absent)
        .unwrap();
    let ps1_amd16 = fs::read_to_string(sb.path().join("user.ps1")).unwrap();
    assert_eq!(read_ps1_env_value(&ps1_amd16, "LARP_DLSS_PRESET"), None);
    assert_eq!(read_ps1_env_value(&ps1_amd16, "LARP_CVV"), None);
    assert_eq!(read_ps1_env_value(&ps1_amd16, "LARP_PACK_COPIES"), None);
    assert_eq!(read_ps1_env_value(&ps1_amd16, "LARP_ALIAS_SHARE").as_deref(), Some("0"));
    assert!(
        ps1_amd16.contains(PS1_MIGRATION_STAMP_V102),
        "fresh apply_recommendation must stamp # lp-migrated: v1.0.2 so later manual LARP_PACK_COPIES opt-in is preserved"
    );
    let user_opt_out = ps1_amd16.replace(
        PS1_BLOCK_END,
        &format!("$env:LARP_PACK_COPIES = '0'\r\n{PS1_BLOCK_END}"),
    );
    fs::write(sb.path().join("user.ps1"), &user_opt_out).unwrap();
    assert!(
        !migrate_legacy_managed_settings(sb.path()).unwrap(),
        "fresh v1.0.2 install must preserve a subsequent managed LARP_PACK_COPIES='0' opt-in"
    );
    assert_eq!(
        read_ps1_env_value(&fs::read_to_string(sb.path().join("user.ps1")).unwrap(), "LARP_PACK_COPIES")
            .as_deref(),
        Some("0")
    );
}

#[test]
fn v100_migrate_legacy_managed_settings_strips_retired_and_one_shot_dlss_m_to_k() {
    // 1. Missing user.ps1 -> Ok(false) and NEVER creates user.ps1.
    let sb_empty = TestSandbox::new("v100_migrate_missing");
    assert!(!migrate_legacy_managed_settings(sb_empty.path()).unwrap());
    assert!(!sb_empty.path().join("user.ps1").exists());

    // 2. Hand-written user.ps1 with NO managed block -> Ok(false) and completely untouched.
    let sb_hand = TestSandbox::new("v100_migrate_handwritten");
    let handwritten = "$env:LARP_HOST_FLOAT = '1'\r\n\
                       $env:LARP_TRUE_ASYNC_COMPUTE = '1'\r\n\
                       $env:LARP_DLSS_PRESET = 'M'\r\n";
    let hand_path = sb_hand.write("user.ps1", handwritten);
    assert!(!migrate_legacy_managed_settings(sb_hand.path()).unwrap());
    assert_eq!(fs::read_to_string(&hand_path).unwrap(), handwritten);

    // 3. Unterminated managed block -> Ok(false) and untouched (fail-safe).
    let sb_unterm = TestSandbox::new("v100_migrate_unterminated");
    let unterm = format!(
        "{PS1_BLOCK_START}\r\n\
         $env:LARP_HOST_FLOAT = '1'\r\n\
         $env:LARP_DLSS_PRESET = 'M'\r\n"
    );
    let unterm_path = sb_unterm.write("user.ps1", &unterm);
    assert!(!migrate_legacy_managed_settings(sb_unterm.path()).unwrap());
    assert_eq!(fs::read_to_string(&unterm_path).unwrap(), unterm);

    // 4. Legacy managed block with BOM + CRLF + outside user lines + retired keys + DLSS 'M':
    //    - Strips retired managed keys (`LARP_HOST_FLOAT`, `LARP_TRUE_ASYNC_COMPUTE`)
    //    - Migrates managed `LARP_DLSS_PRESET = 'M'` -> `'K'` ONCE and stamps `# lp-migrated: v1.0.0`
    //    - Preserves ALL outside user lines verbatim!
    let sb_mig = TestSandbox::new("v100_migrate_legacy");
    let legacy = format!(
        "\u{FEFF}# User custom script outside\r\n\
         $env:LARP_HOST_FLOAT = '1' # manual outside\r\n\
         $env:LARP_TRUE_ASYNC_COMPUTE = '1' # manual outside\r\n\
         $env:LARP_DLSS_PRESET = 'M' # manual outside\r\n\
         \r\n\
         {PS1_BLOCK_START}\r\n\
         $env:LARP_AUTO_FPS = '0'\r\n\
         $env:LARP_HOST_FLOAT = '1'\r\n\
         $env:LARP_TRUE_ASYNC_COMPUTE = '1'\r\n\
         $env:LARP_DLSS_PRESET = 'M' # old beta5 default\r\n\
         $env:LARP_PACK_COPIES = '0' # stale v1.0.0 managed pin\r\n\
         $env:LARP_CVV = '1'\r\n\
         {PS1_BLOCK_END}\r\n"
    );
    let mig_path = sb_mig.write("user.ps1", &legacy);
    assert!(migrate_legacy_managed_settings(sb_mig.path()).unwrap());
    let after = fs::read_to_string(&mig_path).unwrap();
    assert!(after.starts_with('\u{FEFF}'), "UTF-8 BOM preserved");

    let (outside, managed) = after
        .split_once(PS1_BLOCK_START)
        .expect("managed block preserved");
    assert!(outside.contains("$env:LARP_HOST_FLOAT = '1' # manual outside\r\n"));
    assert!(outside.contains("$env:LARP_TRUE_ASYNC_COMPUTE = '1' # manual outside\r\n"));
    assert!(outside.contains("$env:LARP_DLSS_PRESET = 'M' # manual outside\r\n"));

    assert!(managed.contains(PS1_MIGRATION_STAMP_V100));
    assert!(managed.contains(PS1_MIGRATION_STAMP_V102));
    assert!(!managed.contains("LARP_HOST_FLOAT"));
    assert!(!managed.contains("LARP_TRUE_ASYNC_COMPUTE"));
    assert!(!managed.contains("LARP_PACK_COPIES"));
    assert!(managed.contains("$env:LARP_DLSS_PRESET = 'K' # old beta5 default"));
    assert!(managed.contains("$env:LARP_AUTO_FPS = '0'"));
    assert!(managed.contains("$env:LARP_CVV = '1'"));
    assert_eq!(read_ps1_env_value(&after, "LARP_DLSS_PRESET").as_deref(), Some("K"));
    assert_eq!(read_ps1_env_value(&after, "LARP_PACK_COPIES"), None);

    // Second call is strictly a zero-write idempotent no-op.
    assert!(!migrate_legacy_managed_settings(sb_mig.path()).unwrap());
    assert_eq!(fs::read_to_string(&mig_path).unwrap(), after);

    // 5. If user later explicitly opts back into `LARP_DLSS_PRESET = 'M'` or `LARP_PACK_COPIES = '0'`
    //    inside the stamped managed block, future launches MUST respect their choice and NEVER overwrite it!
    let user_opt_in_m = after
        .replace(
            "$env:LARP_DLSS_PRESET = 'K' # old beta5 default",
            "$env:LARP_DLSS_PRESET = 'M' # user explicitly wants M\r\n$env:LARP_PACK_COPIES = '0' # user manual opt-out",
        );
    fs::write(&mig_path, &user_opt_in_m).unwrap();
    assert!(
        !migrate_legacy_managed_settings(sb_mig.path()).unwrap(),
        "stamped v1.0.0 managed block must never overwrite a later user opt-in to Preset M"
    );
    assert_eq!(fs::read_to_string(&mig_path).unwrap(), user_opt_in_m);

    // 6. Invalid UTF-8 bytes fail closed without touching disk.
    let sb_bad = TestSandbox::new("v100_migrate_bad_utf8");
    let raw_bad: Vec<u8> = b"# bad\xFF\xFE\r\n".to_vec();
    let bad_path = sb_bad.write_bytes("user.ps1", &raw_bad);
    let err = migrate_legacy_managed_settings(sb_bad.path())
        .expect_err("corrupt non-UTF-8 user.ps1 must fail closed");
    assert!(matches!(err, ConfigError::InvalidEncoding { .. }));
    assert_eq!(fs::read(&bad_path).unwrap(), raw_bad);

    // 7. Reparse-point / junction root fails closed with ConfigError::UnsafePath.
    let sb_j = TestSandbox::new("v100_migrate_junction_holder");
    let ext = TestSandbox::new("v100_migrate_junction_target");
    let ext_raw = format!("{PS1_BLOCK_START}\r\n$env:LARP_HOST_FLOAT = '1'\r\n{PS1_BLOCK_END}\r\n");
    let ext_ps1 = ext.write("user.ps1", &ext_raw);
    let junc_root = sb_j.path().join("linked_root");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junc_root)
        .arg(ext.path())
        .status()
        .expect("run mklink /J");
    assert!(status.success(), "mklink /J should succeed in temp sandbox");
    let j_err = migrate_legacy_managed_settings(&junc_root)
        .expect_err("junction workspace root must fail closed");
    assert!(matches!(j_err, ConfigError::UnsafePath(_)));
    assert_eq!(fs::read_to_string(&ext_ps1).unwrap(), ext_raw);
    let _ = fs::remove_dir(&junc_root);
}

#[test]
fn v100_graphics_apply_60hz_fg_guard_and_sync_interval_normalization() {
    let absent = amdnr_absent_status();
    let rtx4070_60hz = mock_specs(MockRig {
        vendor_id: VENDOR_NVIDIA,
        device_id: 0x2786,
        gpu_name: "NVIDIA GeForce RTX 4070",
        vram_mb: 12_288,
        ram_total_mb: 32_768,
        hz: 60,
        free_disk_mb: 200_000,
        is_x3d: false,
    });

    // 1. On a 60 Hz display, Balanced starts at 60 FPS; enabling 2x or 3x FG and saving
    //    MUST automatically lift `frame_rate = 60` -> `120` AND write `sync_interval = 1`.
    for fg in [FrameGenChoice::X2, FrameGenChoice::X3] {
        let sb = TestSandbox::new("v100_gfx_60hz_fg");
        let mut gfx = GraphicsSettings::from_preset(&rtx4070_60hz, Preset::Balanced, &absent);
        assert_eq!(gfx.frame_rate, FrameRateChoice::Fps60);
        gfx.frame_generation = fg;
        apply_graphics_settings(sb.path(), &gfx, &rtx4070_60hz, &absent).unwrap();
        let ini = fs::read_to_string(sb.path().join(r"data\7952987A\settings.ini")).unwrap();
        assert_eq!(read_ini_value(&ini, "picture", "frame_generation").as_deref(), Some(fg.as_ini()));
        assert_eq!(
            read_ini_value(&ini, "picture", "frame_rate").as_deref(),
            Some("120"),
            "60 Hz + FG {fg:?} must lift frame_rate to 120"
        );
        assert_eq!(
            read_ini_value(&ini, "picture", "sync_interval").as_deref(),
            Some("1"),
            "missing sync_interval must be ensured as 1 when saving graphics settings"
        );
    }

    // 2. Existing `sync_interval = default` or `2` is normalized to `1` on save,
    //    while explicit `sync_interval = 0` or `1` is strictly preserved!
    for (label, initial, expected) in [
        ("default", "default", "1"),
        ("half_refresh_2", "2", "1"),
        ("explicit_0", "0", "0"),
        ("explicit_1", "1", "1"),
    ] {
        let sb = TestSandbox::new(&format!("v100_gfx_sync_{label}"));
        sb.write(
            r"data\7952987A\settings.ini",
            &format!("[picture]\r\nsync_interval = {initial}\r\nframe_rate = 60\r\n"),
        );
        let gfx = GraphicsSettings::from_preset(&rtx4070_60hz, Preset::Balanced, &absent);
        apply_graphics_settings(sb.path(), &gfx, &rtx4070_60hz, &absent).unwrap();
        let ini = fs::read_to_string(sb.path().join(r"data\7952987A\settings.ini")).unwrap();
        assert_eq!(
            read_ini_value(&ini, "picture", "sync_interval").as_deref(),
            Some(expected),
            "sync_interval = {initial} must become {expected} after apply_graphics_settings"
        );
    }
}

#[test]
fn v100_nvidia_vrs_off_all_presets_and_amd_rdna2_rdna3_uma_apu_classification() {
    let absent = amdnr_absent_status();

    // 1. ALL NVIDIA tiers across MaxFps, Balanced, UltraRr explicitly emit `vrs_enabled = off`
    //    (eliminating distant NPC/skin VRS artifacts on RTX 4060 & sticky UltraRr->Balanced bleed).
    for (name, did, vram) in [
        ("NVIDIA GeForce RTX 2070 SUPER", 0x1E84u32, 8_192u64),
        ("NVIDIA GeForce RTX 3060", 0x2504, 12_288),
        ("NVIDIA GeForce RTX 4060", 0x2882, 8_192),
        ("NVIDIA GeForce RTX 4070", 0x2786, 12_288),
        ("NVIDIA GeForce RTX 4090", 0x2684, 24_576),
        ("NVIDIA GeForce RTX 5070 Ti", 0x2C05, 16_384),
    ] {
        let specs = mock_specs(MockRig {
            vendor_id: VENDOR_NVIDIA,
            device_id: did,
            gpu_name: name,
            vram_mb: vram,
            ram_total_mb: 32_768,
            hz: 144,
            free_disk_mb: 200_000,
            is_x3d: false,
        });
        for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
            let rec = recommend(&specs, preset, &absent);
            assert_eq!(
                find_ini(&rec.settings_ini, "untested", "vrs_enabled"),
                Some("off"),
                "{name} ({preset:?}) must explicitly emit vrs_enabled = off"
            );
        }
    }

    // 2. RDNA 2 & RDNA 3 UMA APUs (`780M`, `760M`, `680M`, `660M`) even with 16 GiB BIOS UMA
    //    carveout MUST receive ConsoleProfile::SeriesS + LARP_PACK_COPIES=1 + LARP_ALIAS_SHARE=1
    //    + LARP_KEPT_MIPS_MB=128 (and never be misclassified as "RDNA 3 Desktop").
    for (name, did, expected_arch) in [
        ("AMD Radeon 780M Graphics", 0x15BFu32, GpuArch::Rdna3),
        ("AMD Radeon 760M Graphics", 0x15C8, GpuArch::Rdna3),
        ("AMD Radeon 680M Graphics", 0x1681, GpuArch::Rdna2),
        ("AMD Radeon 660M Graphics", 0x1681, GpuArch::Rdna2),
    ] {
        let specs = mock_specs(MockRig {
            vendor_id: VENDOR_AMD,
            device_id: did,
            gpu_name: name,
            vram_mb: 16_384,
            ram_total_mb: 32_768,
            hz: 120,
            free_disk_mb: 200_000,
            is_x3d: false,
        });
        assert_eq!(specs.gpu.arch, expected_arch);
        assert!(specs.gpu.is_amd_uma_apu(), "{name} must be detected as AMD UMA APU");

        for preset in [Preset::MaxFps, Preset::Balanced, Preset::UltraRr] {
            let rec = recommend(&specs, preset, &absent);
            assert_eq!(
                rec.console_profile,
                ConsoleProfile::SeriesS,
                "{name} (16 GB UMA carveout, {preset:?}) must use Series S"
            );
            assert_eq!(
                find_ps1(&rec.user_ps1_vars, "LARP_PACK_COPIES"),
                None,
                "{name} ({preset:?}) must omit LARP_PACK_COPIES (engine packs_on auto-enables on native AMD/UMA)"
            );
            assert_eq!(
                find_ps1(&rec.user_ps1_vars, "LARP_ALIAS_SHARE"),
                Some("1"),
                "{name} ({preset:?}) must enable LARP_ALIAS_SHARE=1"
            );
            assert_eq!(
                find_ps1(&rec.user_ps1_vars, "LARP_KEPT_MIPS_MB"),
                Some("128"),
                "{name} ({preset:?}) must cap LARP_KEPT_MIPS_MB=128"
            );
            assert_ne!(
                rec.verified_profile_en.as_deref(),
                Some("Verified Profile: RDNA 3 Desktop"),
                "{name} UMA APU must not be mislabeled RDNA 3 Desktop"
            );
        }
    }
}

#[test]
fn v100_nvidia_resident_cap_vram_tiering_and_renamed_exe_drs_profile_args() {
    // 1. VRAM-tiered LARP_MAX_RESIDENT_MB fallback:
    //    >= 12 GiB (~>= 11_500 MiB DXGI) -> 400 MiB; <= 8 GiB / 10 GiB / unknown -> 250 MiB.
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, None, 0), Some("250"));
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, None, 8_192), Some("250"));
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, Some(512), 8_192), Some("250"));
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, Some(512), 10_240), Some("250"));
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, None, 11_500), Some("400"));
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, None, 12_288), Some("400"));
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, Some(512), 12_288), Some("400"));
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, Some(512), 16_384), Some("400"));
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, None, 24_576), Some("400"));
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, Some(512), 32_768), Some("400"));

    // Verified > 512 MiB DRS heap or non-NVIDIA GPUs NEVER inject LARP_MAX_RESIDENT_MB.
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, Some(1024), 16_384), None);
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Nvidia, Some(2048), 8_192), None);
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Amd, None, 16_384), None);
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Amd, Some(512), 8_192), None);
    assert_eq!(nvidia_resident_cap_fallback_mb(GpuVendor::Intel, None, 12_288), None);

    // 2. DRS `nv-profile --mb 2048` registration ALWAYS covers BOTH `LivingPrismEngine.exe`
    //    AND `larp.exe`, plus any renamed current engine binary filename.
    assert_eq!(
        build_nvidia_profile_install_args(Path::new(r"E:\LivingPrism\runtime\LivingPrismEngine.exe")),
        vec![
            "nv-profile",
            "--mb",
            "2048",
            "--exe",
            "LivingPrismEngine.exe",
            "--exe",
            "larp.exe",
        ]
    );
    assert_eq!(
        build_nvidia_profile_install_args(Path::new(r"E:\LivingPrism\bin\larp.exe")),
        vec![
            "nv-profile",
            "--mb",
            "2048",
            "--exe",
            "LivingPrismEngine.exe",
            "--exe",
            "larp.exe",
        ]
    );
    assert_eq!(
        build_nvidia_profile_install_args(Path::new(r"E:\LivingPrism\bin\CustomEngine.exe")),
        vec![
            "nv-profile",
            "--mb",
            "2048",
            "--exe",
            "LivingPrismEngine.exe",
            "--exe",
            "larp.exe",
            "--exe",
            "CustomEngine.exe",
        ]
    );
    assert_eq!(
        format_nvidia_profile_install_params(Path::new(r"E:\LivingPrism\runtime\LivingPrismEngine.exe")),
        "nv-profile --mb 2048 --exe LivingPrismEngine.exe --exe larp.exe"
    );
    assert_eq!(
        format_nvidia_profile_install_params(Path::new(r"E:\LivingPrism\bin\My Larp Engine.exe")),
        "nv-profile --mb 2048 --exe LivingPrismEngine.exe --exe larp.exe --exe \"My Larp Engine.exe\""
    );
}

// ============================================================================
// 29. NVIDIA DXCache Safe Rotation Guard & 26 GiB + VRAM Pagefile Preflight
// ============================================================================

#[test]
fn nvidia_dxcache_ram_thresholds_and_strict_engine_stem_matching() {
    // 1. RAM-tiered thresholds: <=16 GiB -> 8 GiB, <=32 GiB -> 16 GiB, >32 GiB -> 32 GiB.
    for ram_mb in [0u64, 8 * 1024, 15_800, 16 * 1024] {
        assert_eq!(dxcache_threshold_bytes(ram_mb), DXCACHE_THRESHOLD_16G_BYTES);
        assert_eq!(dxcache_threshold_gb(ram_mb), 8);
    }
    for ram_mb in [16 * 1024 + 1, 24 * 1024, 31_800, 32 * 1024] {
        assert_eq!(dxcache_threshold_bytes(ram_mb), DXCACHE_THRESHOLD_32G_BYTES);
        assert_eq!(dxcache_threshold_gb(ram_mb), 16);
    }
    for ram_mb in [32 * 1024 + 1, 48 * 1024, 64 * 1024, 128 * 1024] {
        assert_eq!(dxcache_threshold_bytes(ram_mb), DXCACHE_THRESHOLD_OVER_32G_BYTES);
        assert_eq!(dxcache_threshold_gb(ram_mb), 32);
    }

    // 2. Active LivingPrismEngine DXCache filename matching (exact engine stem/prefix ONLY).
    for ok_active in [
        "LivingPrismEngine_408da91c.bin",
        "livingprismengine_408da91c.toc",
        "LivingPrismEngine_0002a91c415ef499.nvph",
        "LivingPrismEngine.exe_1a2b3c4d.bin",
        "LivingPrismEngine.exe.nvph",
        "LivingPrismEngine.nvph",
        "LivingPrismEngine-dx12.cache",
    ] {
        assert!(
            is_engine_dxcache_file(ok_active),
            "{ok_active} must match as active engine DXCache file"
        );
        assert!(
            !is_engine_dxcache_rotated_file(ok_active),
            "{ok_active} must NOT match as rotated .old file"
        );
    }

    // 3. Other games, unowned .nvph, shared memory, executables, saves & traversal MUST be rejected.
    for rejected in [
        "",
        "Cyberpunk2077_408da91c.bin",
        "0002a91c415ef499.nvph",
        "f4eb0000_ven_10de.dxcache-shm",
        "LivingPrismEngine_408da91c.dxcache-shm",
        "LivingPrismEngine_408da91c.shm",
        "LivingPrismEngine.exe",
        "LivingPrismEngine_",
        "LivingPrismEngine.",
        "LivingPrismEngine.exe_",
        "LivingPrismEngine2_408da91c.bin",
        "LivingPrism_408da91c.bin",
        "prefix_LivingPrismEngine_408da91c.bin",
        "../LivingPrismEngine_408da91c.bin",
        r"sub\LivingPrismEngine_408da91c.bin",
        ".LivingPrismEngine_hidden.bin",
        "LivingPrismEngine_save.sav",
        "LivingPrismEngine_408da91c.bin.old",
        "LivingPrismEngine_408da91c.bin.old2",
    ] {
        assert!(
            !is_engine_dxcache_file(rejected),
            "{rejected} must NOT match as active engine DXCache file"
        );
    }

    // 4. Rotated `.old` / `.old2`..`.old99` matching for engine files ONLY.
    for ok_old in [
        "LivingPrismEngine_408da91c.bin.old",
        "LivingPrismEngine_408da91c.bin.old2",
        "LivingPrismEngine_408da91c.bin.old99",
        "LivingPrismEngine.exe_abcd.nvph.old",
    ] {
        assert!(
            is_engine_dxcache_rotated_file(ok_old),
            "{ok_old} must match as rotated engine DXCache file"
        );
    }
    for bad_old in [
        "Cyberpunk2077_408da91c.bin.old",
        "0002a91c415ef499.nvph.old",
        "f4eb0000_ven_10de.dxcache-shm.old",
        "LivingPrismEngine_408da91c.bin.old0",
        "LivingPrismEngine_408da91c.bin.old1",
        "LivingPrismEngine_408da91c.bin.old02",
        "LivingPrismEngine_408da91c.bin.old100",
        "LivingPrismEngine_408da91c.bin.old.old",
        "LivingPrismEngine_408da91c.bin.oldfoo",
    ] {
        assert!(
            !is_engine_dxcache_rotated_file(bad_old),
            "{bad_old} must NOT match as rotated engine DXCache file"
        );
    }
}

#[test]
fn nvidia_dxcache_safe_rotation_7day_prune_amd_noop_engine_guard_and_junction_safety() {
    use std::time::{Duration, SystemTime};

    let sb = TestSandbox::new("nvidia_dxcache_rotation");
    let dxcache = sb.path().join("DXCache");
    fs::create_dir_all(&dxcache).unwrap();

    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let day = Duration::from_secs(24 * 60 * 60);
    let threshold = 1024u64;

    let set_mtime = |path: &Path, t: SystemTime| {
        let f = fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(t).unwrap();
    };

    // Active oversized engine file with an OLD mtime (30 days ago!) — proves rotation refreshes
    // mtime and NEVER deletes the freshly rotated file in the same pass!
    let big_engine = dxcache.join("LivingPrismEngine_big.bin");
    let big_payload = vec![0xABu8; 2048];
    fs::write(&big_engine, &big_payload).unwrap();
    set_mtime(&big_engine, now - day * 30);

    // Active engine file at exact threshold (1024 bytes) -> must stay untouched!
    let small_engine = dxcache.join("LivingPrismEngine_small.bin");
    fs::write(&small_engine, vec![0x11u8; 1024]).unwrap();

    // Recent engine .old (6 days old) -> kept on Pass 1, pruned on Pass 2 (+2 days = 8 days old).
    let recent_old = dxcache.join("LivingPrismEngine_recent.bin.old");
    fs::write(&recent_old, vec![0x22u8; 512]).unwrap();
    set_mtime(&recent_old, now - day * 6);

    // Expired engine .old (8 days old) -> pruned on Pass 1.
    let expired_old = dxcache.join("LivingPrismEngine_expired.bin.old");
    fs::write(&expired_old, vec![0x33u8; 768]).unwrap();
    set_mtime(&expired_old, now - day * 8);

    // Foreign / protected files that MUST NEVER be touched under any circumstance.
    let other_game = dxcache.join("Cyberpunk2077_huge.bin");
    fs::write(&other_game, vec![0x44u8; 4096]).unwrap();
    let other_old = dxcache.join("Cyberpunk2077_ancient.bin.old");
    fs::write(&other_old, vec![0x55u8; 4096]).unwrap();
    set_mtime(&other_old, now - day * 30);
    let unowned_nvph = dxcache.join("0002a91c415ef499.nvph");
    fs::write(&unowned_nvph, vec![0x66u8; 4096]).unwrap();
    let shm_file = dxcache.join("f4eb0000_ven_10de.dxcache-shm");
    fs::write(&shm_file, vec![0x77u8; 4096]).unwrap();
    let nested_save = dxcache.join("saves").join("SARC0000~slot");
    fs::create_dir_all(nested_save.parent().unwrap()).unwrap();
    fs::write(&nested_save, b"PLAYER_SAVE").unwrap();

    // 1. AMD & Intel GPUs: strictly a 0-I/O no-op for both inspect & maintain!
    for vendor in [GpuVendor::Amd, GpuVendor::Intel, GpuVendor::Other(0)] {
        let st = inspect_nvidia_dxcache_with_threshold_in(&dxcache, vendor, threshold, now);
        assert!(!st.applicable);
        assert_eq!(st.active_files, 0);
        assert!(st.summary_line(false).is_none());
        let rep = maintain_nvidia_dxcache_with_threshold_in(&dxcache, vendor, threshold, false, now);
        assert!(rep.skipped_non_nvidia);
        assert!(!rep.changed());
    }
    assert!(big_engine.is_file() && expired_old.is_file());

    // 2. NVIDIA inspect reports exact engine-only counts & oversized / stale flags.
    let pre = inspect_nvidia_dxcache_with_threshold_in(&dxcache, GpuVendor::Nvidia, threshold, now);
    assert!(pre.applicable);
    assert_eq!(pre.active_files, 2);
    assert_eq!(pre.active_bytes, 2048 + 1024);
    assert_eq!(pre.oversized_files, 1);
    assert_eq!(pre.oversized_bytes, 2048);
    assert_eq!(pre.rotated_old_files, 2);
    assert_eq!(pre.stale_old_files, 1);
    assert!(pre.needs_rotation());
    assert!(pre.needs_maintenance());
    assert!(pre.summary_line(false).unwrap().contains("exceeds"));
    assert!(pre.summary_line(true).unwrap().contains("DXCache"));

    // 3. Engine running guard: NEVER rotates or prunes while LivingPrismEngine.exe is running!
    let rep_running = maintain_nvidia_dxcache_with_threshold_in(
        &dxcache,
        GpuVendor::Nvidia,
        threshold,
        true,
        now,
    );
    assert!(rep_running.skipped_engine_running);
    assert!(!rep_running.changed());
    assert!(big_engine.is_file() && expired_old.is_file());

    // 4. Pass 1 (NVIDIA, engine stopped): prunes 8-day expired .old, rotates oversized active -> .old!
    let rep1 = maintain_nvidia_dxcache_with_threshold_in(
        &dxcache,
        GpuVendor::Nvidia,
        threshold,
        false,
        now,
    );
    assert!(!rep1.skipped_non_nvidia && !rep1.skipped_engine_running && !rep1.skipped_unsafe_dir);
    assert_eq!(rep1.pruned_old_files, vec![("LivingPrismEngine_expired.bin.old".to_string(), 768)]);
    assert_eq!(rep1.pruned_old_bytes, 768);
    assert_eq!(
        rep1.rotated_files,
        vec![(
            "LivingPrismEngine_big.bin".to_string(),
            "LivingPrismEngine_big.bin.old".to_string(),
            2048
        )]
    );
    assert_eq!(rep1.rotated_bytes, 2048);
    assert!(!big_engine.exists(), "oversized active file moved to .old");
    assert_eq!(
        fs::read(dxcache.join("LivingPrismEngine_big.bin.old")).unwrap(),
        big_payload,
        "rotated .old file must retain exact active bytes (never hard-deleted!)"
    );
    assert!(!expired_old.exists(), "8-day expired engine .old pruned");
    assert!(recent_old.is_file(), "6-day recent engine .old kept");
    assert!(small_engine.is_file(), "file at exact threshold kept");
    // Every foreign/protected file untouched!
    assert!(other_game.is_file());
    assert!(other_old.is_file());
    assert!(unowned_nvph.is_file());
    assert!(shm_file.is_file());
    assert_eq!(fs::read(&nested_save).unwrap(), b"PLAYER_SAVE");

    // 5. Pass 2 (+2 days): recreating LivingPrismEngine_big.bin rotates to .old2 without
    //    clobbering .old; recent_old (now 8 days old) is pruned; Pass 1's .old (2 days old) stays!
    let big_payload_v2 = vec![0xCDu8; 3072];
    fs::write(&big_engine, &big_payload_v2).unwrap();
    let day2 = now + day * 2;
    let rep2 = maintain_nvidia_dxcache_with_threshold_in(
        &dxcache,
        GpuVendor::Nvidia,
        threshold,
        false,
        day2,
    );
    assert_eq!(rep2.pruned_old_files, vec![("LivingPrismEngine_recent.bin.old".to_string(), 512)]);
    assert_eq!(
        rep2.rotated_files,
        vec![(
            "LivingPrismEngine_big.bin".to_string(),
            "LivingPrismEngine_big.bin.old2".to_string(),
            3072
        )]
    );
    assert_eq!(fs::read(dxcache.join("LivingPrismEngine_big.bin.old")).unwrap(), big_payload);
    assert_eq!(fs::read(dxcache.join("LivingPrismEngine_big.bin.old2")).unwrap(), big_payload_v2);
    assert!(!recent_old.exists());

    // 6. Pass 3 (+8 days from Pass 1, +6 days from Pass 2): Pass 1's .old is auto-pruned (>= 7d),
    //    while Pass 2's .old2 (only 6 days old) is retained!
    assert_eq!(DXCACHE_OLD_RETENTION_SECS, 7 * 24 * 60 * 60);
    let day8 = now + day * 8;
    let rep3 = maintain_nvidia_dxcache_with_threshold_in(
        &dxcache,
        GpuVendor::Nvidia,
        threshold,
        false,
        day8,
    );
    assert_eq!(
        rep3.pruned_old_files,
        vec![("LivingPrismEngine_big.bin.old".to_string(), 2048)]
    );
    assert!(rep3.rotated_files.is_empty());
    assert!(!dxcache.join("LivingPrismEngine_big.bin.old").exists());
    assert!(dxcache.join("LivingPrismEngine_big.bin.old2").is_file());
    assert!(other_old.is_file(), "other game's 38-day .old file must NEVER be pruned");

    // 7. NTFS junction / reparse-point DXCache dir fails closed!
    let ext = TestSandbox::new("nvidia_dxcache_junction_target");
    let ext_big = ext.write("LivingPrismEngine_ext.bin", &"X".repeat(2048));
    let junc = sb.path().join("DXCacheJunction");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junc)
        .arg(ext.path())
        .status()
        .expect("run mklink /J");
    assert!(status.success());
    let j_stats = inspect_nvidia_dxcache_with_threshold_in(&junc, GpuVendor::Nvidia, threshold, now);
    assert_eq!(j_stats.active_files, 0);
    let j_rep =
        maintain_nvidia_dxcache_with_threshold_in(&junc, GpuVendor::Nvidia, threshold, false, now);
    assert!(j_rep.skipped_unsafe_dir);
    assert!(!j_rep.changed());
    assert!(ext_big.is_file(), "external target behind junction must stay untouched");
    let _ = fs::remove_dir(&junc);
}

#[test]
fn pagefile_preflight_26gb_plus_vram_advisory_and_non_blocking_health_report() {
    const GIB: u64 = 1024 * 1024 * 1024;
    assert_eq!(COMMIT_PREFLIGHT_BASE_GIB, 26);

    // 1. Recommended commit limit math: 26 GiB + adapter VRAM.
    assert_eq!(recommended_commit_limit_mb(0), 26 * 1024);
    assert_eq!(recommended_commit_limit_mb(8 * 1024), 34 * 1024);
    assert_eq!(recommended_commit_limit_mb(12 * 1024), 38 * 1024);
    assert_eq!(recommended_commit_limit_mb(16 * 1024), 42 * 1024);
    assert_eq!(recommended_commit_limit_mb(24 * 1024), 50 * 1024);

    // 2. 16 GiB RAM + 16 GiB pagefile (32 GiB commit) on 8 GiB VRAM (< 34 GiB) -> emits advisory!
    let mem_32 = evaluate_memory_commit(16 * GIB, 32 * GIB);
    assert!(!mem_32.low_pagefile_warning, "legacy <=16G pagefile check stays compatible");
    let adv_8g = evaluate_pagefile_preflight(&mem_32, 8 * 1024).expect("32 GiB < 26+8 GiB must advise");
    assert_eq!(adv_8g.commit_limit_mb, 32 * 1024);
    assert_eq!(adv_8g.recommended_commit_mb, 34 * 1024);
    let msg_en = adv_8g.message(false);
    let msg_ar = adv_8g.message(true);
    assert!(msg_en.contains("system-managed") && msg_en.contains("26 GB + VRAM"), "got: {msg_en}");
    assert!(msg_ar.contains("بإدارة النظام") && msg_ar.contains("26"), "got: {msg_ar}");
    assert!(mem_32.advisory_banner(8 * 1024, false).unwrap().contains("system-managed"));
    assert!(mem_32.advisory_banner(8 * 1024, true).unwrap().contains("بإدارة النظام"));

    // 3. Exact boundary (34 GiB commit on 8 GiB VRAM) -> clean (no advisory).
    let mem_34 = evaluate_memory_commit(16 * GIB, 34 * GIB);
    assert!(evaluate_pagefile_preflight(&mem_34, 8 * 1024).is_none());
    assert!(mem_34.advisory_banner(8 * 1024, false).is_none());

    // 4. 32 GiB RAM + small 4 GiB fixed pagefile (36 GiB commit) on 16 GiB VRAM (< 42 GiB) -> advises!
    let mem_36 = evaluate_memory_commit(32 * GIB, 36 * GIB);
    let adv_16g = evaluate_pagefile_preflight(&mem_36, 16 * 1024)
        .expect("36 GiB < 26+16 GiB must advise even on 32 GiB RAM");
    assert_eq!(adv_16g.recommended_commit_mb, 42 * 1024);
    // Raising commit to 48 GiB clears the advisory cleanly.
    let mem_48 = evaluate_memory_commit(32 * GIB, 48 * GIB);
    assert!(evaluate_pagefile_preflight(&mem_48, 16 * 1024).is_none());

    // 5. Failed / zero memory status probe never produces false positives.
    let mem_zero = evaluate_memory_commit(0, 0);
    assert!(evaluate_pagefile_preflight(&mem_zero, 16 * 1024).is_none());

    // 6. Health integration (`inspect_health_with_hardware`) is strictly non-blocking:
    //    `can_launch()` remains `true` even with an active pagefile advisory, and AMD stays DXCache no-op.
    let sb = TestSandbox::new("health_pagefile_advisory");
    let game_dir = sb.path().join("Game");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("game_scarlett_master.exe"), b"MZ").unwrap();
    sb.write(r"runtime\LivingPrismEngine.exe", "MZ");
    sb.write("game-dir.txt", &format!("{}\r\n", game_dir.display()));

    let health_amd = inspect_health_with_hardware(
        sb.path(),
        GpuVendor::Amd,
        16 * 1024,
        32 * 1024,
        &mem_36,
        true,
    );
    assert!(health_amd.can_launch(), "pagefile advisory must never block launching");
    assert_eq!(health_amd.pagefile_advisory, Some(adv_16g));
    assert!(!health_amd.nvidia_dxcache.applicable, "AMD must never activate NVIDIA DXCache guard");

    let health_nv_ok = inspect_health_with_hardware(
        sb.path(),
        GpuVendor::Nvidia,
        16 * 1024,
        32 * 1024,
        &mem_48,
        false,
    );
    assert!(health_nv_ok.can_launch());
    assert!(health_nv_ok.pagefile_advisory.is_none());
    assert!(health_nv_ok.nvidia_dxcache.applicable);
    assert_eq!(health_nv_ok.nvidia_dxcache.threshold_bytes, DXCACHE_THRESHOLD_32G_BYTES);
}
