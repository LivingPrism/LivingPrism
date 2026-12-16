#![cfg_attr(not(test), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use living_prism::amdnr::inspect_amdnr;
use living_prism::bundle::{
    ExtractReport, ensure_bundle_extracted, ensure_first_run_settings, inspect_embedded_bundle,
};
use living_prism::cache_prune::{format_gb_short, inspect_shader_cache};
use living_prism::config::{
    WorkspaceMode, WorkspacePaths, backfill_missing_sync_interval, discover_runtime_root,
    inspect_addons, inspect_engine_tweaks, inspect_health_with_hardware,
    migrate_legacy_managed_settings, sync_arabic_vice_subtitles,
};
use living_prism::diagnostics::{
    LAUNCHER_GUI_MUTEX_NAME, MutexAcquireOutcome, NamedMutexGuard, focus_existing_window_by_class,
    probe_tdr_status,
};
use living_prism::hardware::{GpuVendor, detect_memory_commit_info, detect_system_specs};
use living_prism::recommender::{Preset, recommend};
use living_prism::runner::{nvidia_resident_cap_fallback_mb, probe_nvidia_shader_heap_mb};
use living_prism::runtime_dl::download_missing_official_runtimes_ext;
use living_prism::saves::{discover_external_saves, inspect_workspace_saves, list_save_backups};
use living_prism::ui::{
    ActiveTab, Lang, MAIN_WINDOW_CLASS_NAME, render_snapshot_png_tab, run_gui_with_guard_and_args,
};
use living_prism::uninstall::{
    build_uninstall_plan, confirm_uninstall_dialog, default_shortcut_paths, execute_uninstall_plan,
};
use living_prism::updater::{absolutize_path, cleanup_stale_old_exe};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

struct CliArgs {
    root: Option<PathBuf>,
    tab: ActiveTab,
    snapshot_en: Option<PathBuf>,
    snapshot_ar: Option<PathBuf>,
    check: bool,
    unpack_only: bool,
    setup_runtimes: bool,
    all_upscalers: bool,
    uninstall: bool,
    yes: bool,
    help: bool,
    version: bool,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut parsed = CliArgs {
        root: None,
        tab: ActiveTab::Play,
        snapshot_en: None,
        snapshot_ar: None,
        check: false,
        unpack_only: false,
        setup_runtimes: false,
        all_upscalers: false,
        uninstall: false,
        yes: false,
        help: false,
        version: false,
    };
    let mut iter = std::env::args_os().skip(1);
    while let Some(arg) = iter.next() {
        let s = arg.to_string_lossy();
        match s.as_ref() {
            "--root" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--root requires a directory path".to_string())?;
                parsed.root = Some(PathBuf::from(val));
            }
            "--tab" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--tab requires play, graphics, mods, or runtime".to_string())?;
                parsed.tab = match val.to_string_lossy().to_ascii_lowercase().as_str() {
                    "play" => ActiveTab::Play,
                    "graphics" | "amdnr" => ActiveTab::Graphics,
                    "mods" | "arabic" => ActiveTab::Mods,
                    "runtime" | "about" | "downloader" | "uninstall" => ActiveTab::Runtime,
                    other => return Err(format!("Unknown --tab value: {other}")),
                };
            }
            "--snapshot-en" | "--screenshot" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--snapshot-en / --screenshot requires an output PNG path".to_string())?;
                parsed.snapshot_en = Some(PathBuf::from(val));
            }
            "--snapshot-ar" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--snapshot-ar requires an output PNG path".to_string())?;
                parsed.snapshot_ar = Some(PathBuf::from(val));
            }
            "--check" => parsed.check = true,
            "--unpack-only" => parsed.unpack_only = true,
            "--setup-runtimes" => parsed.setup_runtimes = true,
            "--all-upscalers" => parsed.all_upscalers = true,
            "--uninstall" => parsed.uninstall = true,
            "--yes" => parsed.yes = true,
            "-v" | "--version" => parsed.version = true,
            "-h" | "--help" => parsed.help = true,
            other => return Err(format!("Unknown argument: {other}")),
        }
    }
    Ok(parsed)
}

fn attach_parent_console_if_available() {
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn show_error_dialog(title: &str, body: &str) {
    let h_title = HSTRING::from(title);
    let h_body = HSTRING::from(body);
    let _ = unsafe { MessageBoxW(None, &h_body, &h_title, MB_OK | MB_ICONERROR) };
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            attach_parent_console_if_available();
            eprintln!("LivingPrism error: {e}");
            return ExitCode::from(2);
        }
    };

    let has_cli_mode = args.help
        || args.version
        || args.check
        || args.unpack_only
        || args.setup_runtimes
        || args.snapshot_en.is_some()
        || args.snapshot_ar.is_some();
    if has_cli_mode {
        attach_parent_console_if_available();
    }

    if args.version {
        println!("LivingPrism v2.4.1");
        return ExitCode::SUCCESS;
    }

    if args.help {
        println!(
            "LivingPrism v2.4.1 — Pure-Rust Native Launcher\n\
             Usage:\n\
               LivingPrism.exe [--root <DIR>] [--tab play|graphics|mods|runtime]\n\
               LivingPrism.exe [--root <DIR>] --check\n\
               LivingPrism.exe [--root <DIR>] --unpack-only\n\
               LivingPrism.exe [--root <DIR>] --setup-runtimes [--all-upscalers]\n\
               LivingPrism.exe [--root <DIR>] --uninstall [--yes]\n\
               LivingPrism.exe [--root <DIR>] [--tab play|graphics|mods|runtime] --snapshot-en <OUT.png>\n\
               LivingPrism.exe [--root <DIR>] [--tab play|graphics|mods|runtime] --snapshot-ar <OUT.png>"
        );
        return ExitCode::SUCCESS;
    }

    let cli_root_abs = args.root.as_deref().map(absolutize_path);
    let root = discover_runtime_root(cli_root_abs.as_deref());

    if args.uninstall {
        let ws = WorkspacePaths::from_root(&root);
        let cur_exe = std::env::current_exe().ok();
        let managed_root = WorkspacePaths::default_managed_dir();
        let shortcuts = default_shortcut_paths();
        let plan = build_uninstall_plan(&ws, cur_exe.as_deref(), &managed_root, &shortcuts);
        let confirmed = args.yes || confirm_uninstall_dialog(HWND::default(), false, &plan);
        if !confirmed {
            return ExitCode::SUCCESS;
        }
        if let Err(e) = execute_uninstall_plan(&plan, true) {
            attach_parent_console_if_available();
            eprintln!("LivingPrism uninstall error: {e}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }

    if args.unpack_only {
        let cur_exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("Failed locating LivingPrism executable: {e}");
                return ExitCode::FAILURE;
            }
        };
        let ws = WorkspacePaths::from_root(&root);
        match ensure_bundle_extracted(&cur_exe, &ws, true, |en, _, idx, total| {
            if idx == 0 || idx == total || idx % 25 == 0 {
                println!("{en}");
            }
        }) {
            Ok(ExtractReport::Extracted {
                extracted_files,
                preserved_configs,
                sha256,
            }) => {
                let _ = sync_arabic_vice_subtitles(&root);
                println!(
                    "Unpacked bundle into {}: {} files extracted, {} user configs preserved (sha256={})",
                    ws.root.display(),
                    extracted_files,
                    preserved_configs,
                    sha256
                );
            }
            Ok(other) => {
                println!("Unpack status for {}: {:?}", ws.root.display(), other);
            }
            Err(e) => {
                eprintln!("LivingPrism unpack error: {e}");
                return ExitCode::FAILURE;
            }
        }
        match ensure_first_run_settings(&root) {
            Ok(true) => println!("Initialized hardware-tailored first-run settings in {}", root.display()),
            Ok(false) => println!("Preserved existing settings in {}", root.display()),
            Err(e) => {
                eprintln!("LivingPrism first-run settings error: {e}");
                return ExitCode::FAILURE;
            }
        }
        let _ = backfill_missing_sync_interval(&root);
        let _ = migrate_legacy_managed_settings(&root);
        return ExitCode::SUCCESS;
    }

    if args.setup_runtimes {
        let specs = detect_system_specs(&root);
        let include_dlss = args.all_upscalers || specs.gpu.vendor == GpuVendor::Nvidia;
        let include_xess = args.all_upscalers || specs.gpu.vendor == GpuVendor::Intel;
        let cancel = AtomicBool::new(false);
        let mut last_stage = String::new();
        match download_missing_official_runtimes_ext(
            &root,
            specs.gpu.vendor,
            include_dlss,
            include_xess,
            &cancel,
            |en, _, _, _| {
                if en != last_stage {
                    println!("{en}");
                    last_stage = en.to_string();
                }
            },
        ) {
            Ok(rep) => {
                println!(
                    "Runtime setup complete ({} installed, {} already present):",
                    rep.installed_files.len(),
                    rep.skipped_existing
                );
                for (path, bytes) in rep.installed_files {
                    println!("  INSTALLED {} ({} bytes)", path.display(), bytes);
                }
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("LivingPrism runtime setup failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    if args.check {
        let ws = WorkspacePaths::from_root(&root);
        let specs = detect_system_specs(&root);
        let mem_commit = detect_memory_commit_info();
        let tdr = probe_tdr_status();
        let health = inspect_health_with_hardware(
            &root,
            specs.gpu.vendor,
            specs.gpu.vram_mb,
            specs.ram_total_mb,
            &mem_commit,
            true,
        );
        let addons = inspect_addons(&root);
        let tweaks = inspect_engine_tweaks(&root);
        let cache_stats = inspect_shader_cache(&root);
        let amdnr = inspect_amdnr(&root);
        let active_save = inspect_workspace_saves(&ws);
        let save_backups = list_save_backups(&ws);
        let locked_backups = save_backups.iter().filter(|b| b.locked).count();
        let ext_saves = discover_external_saves(&ws, health.game_dir.as_deref());
        let rec = recommend(&specs, Preset::Balanced, &amdnr);
        let bundle_info = std::env::current_exe()
            .ok()
            .and_then(|p| inspect_embedded_bundle(&p).ok().flatten());
        println!("LivingPrism v2.4.1 — Read-Only Diagnostic Check");
        println!(
            "Workspace:   {} ({:?})",
            root.display(),
            health.workspace_mode
        );
        match bundle_info {
            Some(t) => println!(
                "Bundle:      LPBN01 embedded (entries={}, zip_bytes={}, sha256={})",
                t.entry_count,
                t.payload_len,
                t.sha256_hex()
            ),
            None => println!("Bundle:      none (stub executable)"),
        }
        println!(
            "GPU:         {} [{}] ({} MB VRAM, PCI {:04X}:{:04X}, Driver {})",
            specs.gpu.name,
            specs.gpu.arch.badge_label(),
            specs.gpu.vram_mb,
            specs.gpu.vendor_id,
            specs.gpu.device_id,
            specs.gpu.driver_version
        );
        println!(
            "CPU:         {} ({} threads, X3D={})",
            specs.cpu.brand, specs.cpu.logical_cores, specs.cpu.is_x3d
        );
        println!(
            "RAM/Display: {} MB RAM | Pagefile {} MB (Commit {} MB, LowPagefile={}) | {}x{} @ {} Hz | Disk Free: {} MB",
            specs.ram_total_mb,
            mem_commit.pagefile_mb,
            mem_commit.commit_limit_mb,
            mem_commit.low_pagefile_warning,
            specs.display.width,
            specs.display.height,
            specs.display.refresh_hz,
            specs.disk.free_mb
        );
        if let Some(adv) = health.pagefile_advisory {
            println!("PagefileAdv: {}", adv.message(false));
        } else if let Some(warn) = mem_commit.warning_banner(false) {
            println!("PagefileWarn: {warn}");
        }
        println!(
            "TDR Guard:   {} (TdrDelay={}s, TdrDdiDelay={}s, TdrLevel={:?})",
            tdr.status_pill(false),
            tdr.effective_delay_secs(),
            tdr.effective_ddi_delay_secs(),
            tdr.tdr_level
        );
        if specs.gpu.vendor == GpuVendor::Nvidia {
            let nv_mb = ws.engine_exe().and_then(|exe| probe_nvidia_shader_heap_mb(&exe));
            let auto_cap = nvidia_resident_cap_fallback_mb(
                specs.gpu.vendor,
                nv_mb,
                specs.gpu.vram_mb,
            );
            println!(
                "NVIDIA Heap: {} MiB (auto_resident_cap={})",
                nv_mb.map(|v| v.to_string()).unwrap_or_else(|| "unverified".to_string()),
                auto_cap.unwrap_or("off")
            );
            if let Some(dx_summary) = health.nvidia_dxcache.summary_line(false) {
                println!("DXCache:     {dx_summary}");
            }
        }
        println!(
            "Health:      engine={} ({}) shaders={}({}) agility={} fsr={} dlss={}({}) xess={}({}) game_dir_valid={} backups={}",
            health.has_engine,
            health.engine_name.as_deref().unwrap_or("none"),
            health.has_shaders,
            health.shader_count,
            health.has_agility_sdk,
            health.has_fsr_runtime,
            health.has_dlss_runtime,
            health.has_dlss_complete,
            health.has_xess_runtime,
            health.has_xess_complete,
            health.game_dir_valid,
            health.backup_count
        );
        println!(
            "Addons:      LivingVice={:?} ArabicVice=(installed={}, enabled={}, font={}, pack=v{}:{}) HijaziSubs={}",
            addons.living_vice,
            addons.arabic_vice_installed,
            addons.arabic_vice_enabled,
            addons.arabic_vice_font,
            addons.arabic_pack.version,
            addons.arabic_pack.label_count,
            addons.hijazi_subs_present
        );
        println!(
            "Experience:  custom_loading={} prewarm={} cached_pipelines={} cache_size={} cache_cap={}",
            tweaks.custom_loading_screen,
            tweaks.prewarm_mode,
            tweaks.cached_warm_pipelines,
            format_gb_short(cache_stats.total_bytes),
            tweaks.shader_cache_cap.as_config_str()
        );
        println!(
            "Saves:       active_files={} external_detected={} rolling_backups={} (locked={})",
            active_save.as_ref().map(|s| s.file_count).unwrap_or(0),
            ext_saves.len(),
            save_backups.len(),
            locked_backups
        );
        println!(
            "AMDNR:       installed={} fsr_rr={} mochi={} (dll_only={}) dani_rr={} (partial={}) dxgi_safe={} mode={:?}",
            amdnr.is_installed(),
            amdnr.has_fsr_rr,
            amdnr.has_mochi_nr,
            amdnr.has_mochi_dll_only,
            amdnr.has_dani_rr,
            amdnr.has_dani_partial,
            amdnr.dxgi_spoofing_safe,
            amdnr.current_mode
        );
        if let Some(warn) = amdnr.incomplete_warning(false) {
            println!("AMDNR Warn:  {warn}");
        }
        println!(
            "Profile:     {} ({:?}) {}",
            rec.console_profile.label(),
            rec.preset,
            rec.verified_profile_en.as_deref().unwrap_or("Standard")
        );
        return ExitCode::SUCCESS;
    }

    if args.snapshot_en.is_some() || args.snapshot_ar.is_some() {
        if let Some(en_path) = &args.snapshot_en {
            if let Err(e) = render_snapshot_png_tab(&root, Lang::En, args.tab, en_path) {
                eprintln!("Snapshot EN failed: {e}");
                return ExitCode::FAILURE;
            }
            println!("Saved EN snapshot: {}", en_path.display());
        }
        if let Some(ar_path) = &args.snapshot_ar {
            if let Err(e) = render_snapshot_png_tab(&root, Lang::Ar, args.tab, ar_path) {
                eprintln!("Snapshot AR failed: {e}");
                return ExitCode::FAILURE;
            }
            println!("Saved AR snapshot: {}", ar_path.display());
        }
        return ExitCode::SUCCESS;
    }

    // L2 Interactive GUI Single-Instance Guard: acquired strictly AFTER all headless CLI modes
    // (`--check`, `--unpack-only`, `--setup-runtimes`, `--uninstall`, `--snapshot-*`, `--screenshot`,
    // `--version`, `--help`) and strictly BEFORE `ensure_bundle_extracted` so two concurrent GUI
    // launches can never race on first-run bundle extraction!
    let gui_mutex = match NamedMutexGuard::try_acquire_detailed(LAUNCHER_GUI_MUTEX_NAME) {
        Ok(MutexAcquireOutcome::Acquired(guard)) => Some(guard),
        Ok(MutexAcquireOutcome::AlreadyExists | MutexAcquireOutcome::AccessDenied) => {
            let _ = focus_existing_window_by_class(MAIN_WINDOW_CLASS_NAME);
            return ExitCode::SUCCESS;
        }
        Err(_) => None,
    };

    // Silently delete any stale `<LivingPrism.exe>.old` (and stray `.new`) strictly AFTER
    // acquiring `LAUNCHER_GUI_MUTEX_NAME` so `--check` remains read-only and a second launch
    // can never delete `LivingPrism.exe.new` mid-update.
    if gui_mutex.is_some()
        && let Ok(cur_exe) = std::env::current_exe()
    {
        let _ = cleanup_stale_old_exe(&cur_exe);
    }

    // Automatic first-run self-extraction in Managed mode (`%LOCALAPPDATA%\LivingPrism\`).
    // Portable mode (`bin\LivingPrismEngine.exe` beside `LivingPrism.exe`) skips cleanly in 0 ms!
    let ws = WorkspacePaths::from_root(&root);
    if ws.mode == WorkspaceMode::ManagedLocalAppData
        && let Ok(cur_exe) = std::env::current_exe()
    {
        match ensure_bundle_extracted(&cur_exe, &ws, false, |_, _, _, _| {}) {
            Ok(ExtractReport::Extracted { .. }) => {
                let _ = sync_arabic_vice_subtitles(&root);
                let _ = ensure_first_run_settings(&root);
                let _ = backfill_missing_sync_interval(&root);
                let _ = migrate_legacy_managed_settings(&root);
            }
            Ok(ExtractReport::AlreadyUpToDate) => {
                let _ = ensure_first_run_settings(&root);
                let _ = backfill_missing_sync_interval(&root);
                let _ = migrate_legacy_managed_settings(&root);
            }
            Ok(ExtractReport::NoEmbeddedBundle | ExtractReport::SkippedPortable) => {
                let _ = backfill_missing_sync_interval(&root);
                let _ = migrate_legacy_managed_settings(&root);
            }
            Err(e) => {
                show_error_dialog(
                    "LivingPrism v2.4.1 — Extraction Failed",
                    &format!(
                        "Failed verifying or extracting the embedded LivingPrism runtime into:\n{}\n\nDetails: {e}",
                        ws.root.display()
                    ),
                );
                return ExitCode::FAILURE;
            }
        }
    } else {
        let _ = backfill_missing_sync_interval(&root);
        let _ = migrate_legacy_managed_settings(&root);
    }

    if let Err(e) = run_gui_with_guard_and_args(root, args.tab, gui_mutex, cli_root_abs) {
        attach_parent_console_if_available();
        eprintln!("LivingPrism GUI error: {e}");
        let _ = unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(format!("LivingPrism GUI failed to start:\n\n{e}")),
                w!("LivingPrism v2.4.1"),
                MB_OK | MB_ICONERROR,
            )
        };
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
