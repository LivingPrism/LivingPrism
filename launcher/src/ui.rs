//! Editorial Matte Charcoal + Warm Gold Native Win32 / Direct2D / DirectWrite UI (`v2.4.1`)
//! with Custom Borderless Integrated Titlebar + Geometric Gold Logo, 4-Tab Sidebar Navigation
//! (mirrored Right in Arabic RTL), 0%-Idle-CPU Micro-Animations, Scrollable AAA PC Graphics,
//! Official WinHTTP Runtime Downloader, Safe Built-In Uninstaller, and Headless WIC Snapshotter.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, GENERIC_WRITE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_END_CLOSED, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DEBUG_LEVEL_NONE, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory,
    ID2D1Factory, ID2D1LinearGradientBrush, ID2D1PathGeometry, ID2D1RadialGradientBrush,
    ID2D1RenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_READING_DIRECTION_LEFT_TO_RIGHT, DWRITE_READING_DIRECTION_RIGHT_TO_LEFT,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, HDC, InvalidateRect, PAINTSTRUCT,
    ScreenToClient, SelectObject, SetDIBitsToDevice, UpdateWindow,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICImagingFactory, WICBitmapCacheOnLoad,
    WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWL_EXSTYLE, GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
    HICON, HTCAPTION, HTCLIENT, IDC_ARROW, IDC_HAND, IDYES, IMAGE_ICON, IsWindowVisible, KillTimer,
    LR_DEFAULTCOLOR, LR_SHARED, LWA_ALPHA, LoadCursorW, LoadIconW, LoadImageW, MB_ICONERROR,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MSG, MessageBoxW, PM_REMOVE,
    PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassExW, SIZE_MINIMIZED, SM_CXMAXTRACK,
    SM_CXSCREEN, SM_CYMAXTRACK,
    SM_CYSCREEN, SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SendNotifyMessageW, SetCursor,
    SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_CREATE,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCMOUSEMOVE, WM_PAINT, WM_PRINTCLIENT,
    WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CLIPCHILDREN, WS_EX_LAYERED,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};
use windows::core::{HSTRING, PCWSTR, w};
use windows_numerics::Vector2;

use crate::amdnr::{AMDNR_OFFICIAL_URL, AmdnrStatus, inspect_amdnr};
use crate::cache_prune::{
    PruneReport, ShaderCacheCap, ShaderCacheStats, format_gb_short, inspect_shader_cache,
    prune_shader_cache_if_needed,
};
use crate::config::{
    AddonState, AddonsStatus, EngineTweaksStatus, HealthReport, WorkspaceMode, WorkspacePaths,
    cycle_arabic_vice_font, inspect_addons, inspect_engine_tweaks, inspect_health_with_hardware,
    rollback_latest, set_prewarm_mode, set_shader_cache_cap, toggle_arabic_vice,
    toggle_custom_loading_screen, toggle_living_vice, write_game_dir,
};
use crate::diagnostics::{
    CrashSeverity, ENGINE_LAUNCH_MUTEX_NAME, ElevatedLaunchOutcome, LAUNCHER_GUI_MUTEX_NAME,
    LastSessionTriage, LogLineLevel, MutexAcquireOutcome, NamedMutexGuard, RecentLogTail,
    SupportBundleContext, TdrProtectionState, TdrStatus, build_support_bundle_zip,
    copy_text_to_clipboard, focus_existing_window_by_class, is_engine_process_running,
    launch_tdr_guard_elevated, probe_tdr_status, read_recent_engine_log, scan_last_session_triage,
};
use crate::graphics::{GraphicsSettingId, GraphicsSettings, apply_graphics_settings};
use crate::hardware::{
    GpuVendor, MemoryCommitInfo, SystemSpecs, detect_memory_commit_info, detect_system_specs,
};
use crate::nvidia_dxcache::{
    NvidiaDxCacheRepairReport, NvidiaDxCacheStats, inspect_nvidia_dxcache, maintain_nvidia_dxcache,
};
use crate::recommender::{
    ConsoleProfile, Preset, Recommendation, apply_recommendation, recommend,
};
use crate::runner::{
    ElevatedProcessHandle, LaunchContext, NVIDIA_RECOMMENDED_SHADER_HEAP_MB,
    NvidiaHeapPrelaunchAction, clear_nvidia_heap_prompt_declined, decide_nvidia_heap_prelaunch,
    finalize_game_logs, is_nvidia_heap_prompt_declined, launch_nvidia_shader_heap_2048_elevated,
    mark_nvidia_heap_prompt_declined, nvidia_resident_cap_fallback_mb, open_logs_folder,
    open_report_or_logs, open_url, pick_folder_dialog, probe_nvidia_shader_heap_mb,
    reveal_file_in_explorer, spawn_game_launcher_with_context,
};
use crate::runtime_dl::{
    AGILITY_SDK_VERSION, DLSS_SDK_VERSION, DownloadState, FSR_SDK_VERSION, XESS_SDK_VERSION,
    download_and_install_agility_sdk, download_and_install_dlss_runtime,
    download_and_install_fsr_runtime, download_and_install_xess_runtime,
    download_missing_official_runtimes, fetch_latest_amdnr_release_url,
    import_amdnr_from_folder_with_progress,
};
use crate::saves::{
    DetectedSave, SaveBackupReason, SaveBackupSlot, SaveSummary, confirm_save_import_dialog,
    confirm_save_restore_dialog, create_rolling_save_backup, dir_has_any_entries,
    discover_external_saves, format_bytes_short, format_mtime_short, import_saves_from,
    infer_source_label, inspect_saves_dir, inspect_workspace_saves, list_save_backups,
    resolve_saves_dir, restore_save_backup, toggle_save_backup_lock, workspace_saves_dir,
};
use crate::uninstall::{
    build_uninstall_plan, confirm_uninstall_dialog, default_shortcut_paths, execute_uninstall_plan,
    is_path_equal_or_child_ci, register_hkcu_uninstall_if_managed,
};
use crate::updater::{
    ApplyUpdateReport, CURRENT_RELEASE_TAG, ReleaseInfo, UpdateCheckResult, apply_release_update,
    check_for_github_update, format_release_size_mb, is_any_game_or_engine_process_running,
    resolve_relaunch_root, spawn_relaunched_launcher,
};

pub const LOGICAL_W: f32 = 1080.0;
pub const LOGICAL_H: f32 = 680.0;
pub const TITLEBAR_H: f32 = 38.0;
const SIDEBAR_W: f32 = 208.0;

// Scrollable Graphics viewport geometry (DIP).
const GFX_VIEW_TOP: f32 = 152.0;
const GFX_VIEW_BOTTOM: f32 = 648.0;
const GFX_VIEW_H: f32 = GFX_VIEW_BOTTOM - GFX_VIEW_TOP;
const GFX_ROW_H: f32 = 42.0;
const GFX_CONTENT_H: f32 = 636.0;
pub const GFX_MAX_SCROLL: f32 = GFX_CONTENT_H - GFX_VIEW_H;

pub const MAIN_WINDOW_CLASS_NAME: PCWSTR = w!("LivingPrismMainWindowClass");

const WM_APP_GAME_EXITED: u32 = WM_APP + 101;
const WM_APP_DL_PROGRESS: u32 = WM_APP + 102;
const WM_APP_NV_HEAP_PROBED: u32 = WM_APP + 103;
const WM_APP_TDR_PROBED: u32 = WM_APP + 104;
const WM_APP_CACHE_STATS: u32 = WM_APP + 105;
const WM_APP_CACHE_PRUNED: u32 = WM_APP + 106;
const WM_APP_NV_HEAP_LAUNCH_READY: u32 = WM_APP + 107;
const WM_APP_UPDATE_CHECKED: u32 = WM_APP + 108;
const WM_APP_UPDATE_PROGRESS: u32 = WM_APP + 109;
const WM_APP_UPDATE_DONE: u32 = WM_APP + 110;
const WM_APP_NV_DXCACHE_REPAIRED: u32 = WM_APP + 111;
const TIMER_ANIM_ID: usize = 1;
const TIMER_ANIM_MS: u32 = 16;

const STARTUP_FADE_SECS: f32 = 0.24;
const STARTUP_TOTAL_SECS: f32 = 0.38;
const TAB_ANIM_SECS: f32 = 0.18;

const GWL_USERDATA_IDX: windows::Win32::UI::WindowsAndMessaging::WINDOW_LONG_PTR_INDEX =
    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA;

/// Smooth cubic ease-out curve (`0.0 -> 1.0`, clamped).
pub fn ease_out_cubic(t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    let inv = 1.0 - c;
    1.0 - inv * inv * inv
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Ar,
}

impl Lang {
    pub fn toggle(self) -> Self {
        match self {
            Self::En => Self::Ar,
            Self::Ar => Self::En,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Play,
    Graphics,
    Mods,
    Runtime,
}

impl ActiveTab {
    const fn nav_y(self) -> f32 {
        match self {
            Self::Play => 56.0,
            Self::Graphics => 102.0,
            Self::Mods => 148.0,
            Self::Runtime => 194.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    // Custom integrated titlebar window controls
    BtnWinMin,
    BtnWinClose,
    // Sidebar navigation & utilities
    NavPlay,
    NavGraphics,
    NavMods,
    NavRuntime,
    BtnLang,
    BtnOpenLogs,
    BtnRollback,
    // Play tab
    BtnFixNvidiaHeap,
    BtnProfileSeriesX,
    BtnProfileSeriesS,
    BtnPlay,
    BtnOpenCrashReport,
    BtnDismissCrashBanner,
    BtnPresetMaxFps,
    BtnPresetBalanced,
    BtnPresetUltraRr,
    BtnApplySmart,
    // Graphics tab (AAA PC Settings)
    BtnGfxPresetMaxFps,
    BtnGfxPresetBalanced,
    BtnGfxPresetUltraRr,
    BtnGfxRecommended,
    BtnGfxRollback,
    BtnGfxApply,
    BtnGetAmdnr,
    GfxStepPrev(GraphicsSettingId),
    GfxStepNext(GraphicsSettingId),
    // Mods & Arabic tab
    BtnToggleLivingVice,
    BtnToggleArabicVice,
    BtnCycleFont,
    BtnToggleCustomLoading,
    BtnPrewarmSmart,
    BtnPrewarmFull,
    BtnImportSaveBrowse,
    BtnImportSaveLatest,
    BtnSaveBackupPrev,
    BtnSaveBackupNext,
    BtnSaveBackupToggleLock,
    BtnSaveBackupRestore,
    BtnBrowseGameDir,
    // Runtime & About tab
    BtnSetupMissingRuntimes,
    BtnDownloadAgilitySdk,
    BtnDownloadFsr,
    BtnDownloadDlss,
    BtnDownloadXess,
    BtnNvidiaHeap2048,
    BtnCancelDownload,
    BtnImportAmdnr,
    BtnFetchAmdnrRelease,
    BtnToggleTdrGuard,
    BtnCacheCapOff,
    BtnCacheCap10,
    BtnCacheCap15,
    BtnCacheCap20,
    BtnPruneCacheNow,
    BtnRepairNvidiaDxCache,
    BtnExportSupportZip,
    BtnCopyDiagSummary,
    BtnJournalOpenLogs,
    BtnUninstall,
    // Auto-Updater controls
    BtnCheckUpdates,
    BtnUpdateNow,
    BtnUpdateReleaseNotes,
    BtnCancelUpdate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
struct Toast {
    kind: ToastKind,
    text: String,
}

#[derive(Debug, Clone, Copy)]
struct HitBox {
    id: ControlId,
    rect: D2D_RECT_F,
    enabled: bool,
}

/// Visual animation snapshot passed into the renderer (static settled state for offscreen PNGs).
#[derive(Debug, Clone, Copy)]
struct RenderAnim {
    nav_y: f32,
    slide_y: f32,
    fade_dim: f32,
    sweep_x: Option<f32>,
}

impl RenderAnim {
    fn settled(tab: ActiveTab) -> Self {
        Self {
            nav_y: tab.nav_y(),
            slide_y: 0.0,
            fade_dim: 0.0,
            sweep_x: None,
        }
    }
}

/// Lightweight timer-driven animation controller; strictly kills its Win32 timer once done (`0%` idle CPU).
struct AnimState {
    startup_start: Option<Instant>,
    layered_active: bool,
    nav_y_from: f32,
    nav_y_to: f32,
    nav_y_current: f32,
    tab_start: Option<Instant>,
    timer_active: bool,
}

impl AnimState {
    fn new(initial_tab: ActiveTab, start_fade: bool) -> Self {
        let y = initial_tab.nav_y();
        Self {
            startup_start: if start_fade { Some(Instant::now()) } else { None },
            layered_active: start_fade,
            nav_y_from: y,
            nav_y_to: y,
            nav_y_current: y,
            tab_start: None,
            timer_active: false,
        }
    }

    fn trigger_tab(&mut self, next_tab: ActiveTab) {
        self.nav_y_from = self.nav_y_current;
        self.nav_y_to = next_tab.nav_y();
        self.tab_start = Some(Instant::now());
    }

    fn is_running(&self) -> bool {
        self.startup_start.is_some() || self.tab_start.is_some()
    }

    /// Immediately settle all in-flight animations to their final resting pose.
    /// Returns `(had_timer, had_layered)` so callers can release Win32 timer & layered style outside `with_app`.
    fn settle(&mut self, tab: ActiveTab) -> (bool, bool) {
        let had_timer = self.timer_active;
        let had_layered = self.layered_active;
        let y = tab.nav_y();
        self.startup_start = None;
        self.tab_start = None;
        self.layered_active = false;
        self.timer_active = false;
        self.nav_y_from = y;
        self.nav_y_to = y;
        self.nav_y_current = y;
        (had_timer, had_layered)
    }

    /// Advance animation state at `now`. Returns `(layered_alpha_opt, drop_layered, stop_timer)`.
    fn tick(&mut self, now: Instant) -> (Option<u8>, bool, bool) {
        let mut set_alpha: Option<u8> = None;
        let mut drop_layered = false;

        if let Some(st) = self.startup_start {
            let secs = now.saturating_duration_since(st).as_secs_f32();
            if self.layered_active {
                if secs >= STARTUP_FADE_SECS {
                    set_alpha = Some(255);
                    drop_layered = true;
                    self.layered_active = false;
                } else {
                    let e = ease_out_cubic(secs / STARTUP_FADE_SECS);
                    set_alpha = Some((e * 255.0).round().clamp(0.0, 255.0) as u8);
                }
            }
            if secs >= STARTUP_TOTAL_SECS {
                self.startup_start = None;
            }
        }

        if let Some(tt) = self.tab_start {
            let secs = now.saturating_duration_since(tt).as_secs_f32();
            let e = ease_out_cubic(secs / TAB_ANIM_SECS);
            self.nav_y_current = self.nav_y_from + (self.nav_y_to - self.nav_y_from) * e;
            if secs >= TAB_ANIM_SECS {
                self.nav_y_current = self.nav_y_to;
                self.tab_start = None;
            }
        }

        let stop_timer = self.timer_active && !self.is_running();
        if stop_timer {
            self.timer_active = false;
        }
        (set_alpha, drop_layered, stop_timer)
    }

    fn current_render_anim(&self, tab: ActiveTab) -> RenderAnim {
        let now = Instant::now();
        let mut slide_y = 0.0f32;
        let mut fade_dim = 0.0f32;
        let mut sweep_x: Option<f32> = None;

        if let Some(st) = self.startup_start {
            let t = (now.saturating_duration_since(st).as_secs_f32() / STARTUP_TOTAL_SECS)
                .clamp(0.0, 1.0);
            let e = ease_out_cubic(t);
            slide_y = 10.0 * (1.0 - e);
            if t < 0.98 {
                sweep_x = Some(LOGICAL_W * e);
            }
        }

        if let Some(tt) = self.tab_start {
            let t = (now.saturating_duration_since(tt).as_secs_f32() / TAB_ANIM_SECS)
                .clamp(0.0, 1.0);
            let e = ease_out_cubic(t);
            slide_y = slide_y.max(8.0 * (1.0 - e));
            fade_dim = 0.24 * (1.0 - e);
        }

        let nav_y = if self.tab_start.is_some() {
            self.nav_y_current
        } else {
            tab.nav_y()
        };

        RenderAnim {
            nav_y,
            slide_y,
            fade_dim,
            sweep_x,
        }
    }
}

/// UI state for the free read-only GitHub release check and explicit opt-in 1-click updater.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateUiState {
    Idle,
    Checking,
    UpToDate,
    Available(Box<ReleaseInfo>),
    Updating {
        release: Box<ReleaseInfo>,
        stage_en: String,
        stage_ar: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    CheckFailed(String),
    ApplyFailed {
        release: Box<ReleaseInfo>,
        error: String,
    },
}

/// Pure application UI state shared by the live window and offscreen WIC renderer.
pub struct UiState {
    pub workspace: WorkspacePaths,
    pub root: PathBuf,
    pub lang: Lang,
    pub active_tab: ActiveTab,
    pub specs: SystemSpecs,
    pub mem_commit: MemoryCommitInfo,
    pub tdr: TdrStatus,
    pub cache_stats: ShaderCacheStats,
    pub health: HealthReport,
    pub addons: AddonsStatus,
    pub tweaks: EngineTweaksStatus,
    pub active_save: Option<SaveSummary>,
    pub external_saves: Vec<DetectedSave>,
    pub save_backups: Vec<SaveBackupSlot>,
    pub selected_save_backup: usize,
    pub amdnr: AmdnrStatus,
    pub nv_shader_heap_mb: Option<u32>,
    pub nv_heap_probe_done: bool,
    pub nv_heap_prompt_declined: bool,
    pub nv_heap_launch_pending: bool,
    pub nv_heap_probe_count: Arc<AtomicUsize>,
    pub cache_pruning: bool,
    pub dxcache_repairing: bool,
    pub preset: Preset,
    pub recommendation: Recommendation,
    pub console_profile: ConsoleProfile,
    pub gfx: GraphicsSettings,
    pub gfx_dirty: bool,
    pub gfx_scroll: f32,
    pub download: DownloadState,
    pub update: UpdateUiState,
    pub update_committing: Arc<AtomicBool>,
    pub game_running: bool,
    pub last_triage: LastSessionTriage,
    pub crash_banner_dismissed: bool,
    pub recent_log: RecentLogTail,
    hovered: Option<ControlId>,
    toast: Option<Toast>,
}

impl UiState {
    pub fn load_read_only(root: PathBuf, lang: Lang) -> Self {
        Self::load_read_only_with_tab(root, lang, ActiveTab::Play)
    }

    pub fn load_read_only_with_tab(root: PathBuf, lang: Lang, active_tab: ActiveTab) -> Self {
        Self::load_read_only_with_options(root, lang, active_tab, true)
    }

    /// Load launcher state read-only. Interactive GUI passes `probe_cache_sync = false` and runs
    /// shader cache size scanning strictly off-thread (`WM_APP_CACHE_STATS`) so startup never stalls.
    pub fn load_read_only_with_options(
        root: PathBuf,
        lang: Lang,
        active_tab: ActiveTab,
        probe_cache_sync: bool,
    ) -> Self {
        let workspace = WorkspacePaths::from_root(&root);
        let specs = detect_system_specs(&root);
        let mem_commit = detect_memory_commit_info();
        let tdr = probe_tdr_status();
        let cache_stats = if probe_cache_sync {
            inspect_shader_cache(&root)
        } else {
            ShaderCacheStats::default()
        };
        let health = inspect_health_with_hardware(
            &root,
            specs.gpu.vendor,
            specs.gpu.vram_mb,
            specs.ram_total_mb,
            &mem_commit,
            probe_cache_sync,
        );
        let addons = inspect_addons(&root);
        let tweaks = inspect_engine_tweaks(&root);
        let active_save = inspect_workspace_saves(&workspace);
        let external_saves = discover_external_saves(&workspace, health.game_dir.as_deref());
        let save_backups = list_save_backups(&workspace);
        let amdnr = inspect_amdnr(&root);
        let preset = Preset::Balanced;
        let recommendation = recommend(&specs, preset, &amdnr);
        let console_profile = recommendation.console_profile;
        let gfx = GraphicsSettings::load_read_only(&root, &specs, &amdnr);
        let nv_heap_probe_done = specs.gpu.vendor != GpuVendor::Nvidia || !health.has_engine;
        let nv_heap_prompt_declined =
            specs.gpu.vendor == GpuVendor::Nvidia && is_nvidia_heap_prompt_declined(&root);
        let last_triage = scan_last_session_triage(&root);
        let recent_log = read_recent_engine_log(&root, 12);
        Self {
            workspace,
            root,
            lang,
            active_tab,
            specs,
            mem_commit,
            tdr,
            cache_stats,
            health,
            addons,
            tweaks,
            active_save,
            external_saves,
            save_backups,
            selected_save_backup: 0,
            amdnr,
            // Always initialized non-blocking (`None`); live GUI probes off-thread via `WM_APP_NV_HEAP_PROBED`.
            nv_shader_heap_mb: None,
            nv_heap_probe_done,
            nv_heap_prompt_declined,
            nv_heap_launch_pending: false,
            nv_heap_probe_count: Arc::new(AtomicUsize::new(0)),
            cache_pruning: false,
            dxcache_repairing: false,
            preset,
            recommendation,
            console_profile,
            gfx,
            gfx_dirty: false,
            gfx_scroll: 0.0,
            download: DownloadState::Idle,
            update: UpdateUiState::Idle,
            update_committing: Arc::new(AtomicBool::new(false)),
            game_running: false,
            last_triage,
            crash_banner_dismissed: false,
            recent_log,
            hovered: None,
            toast: None,
        }
    }

    /// True when the Play-tab Hero strip should surface the 1-click NVIDIA 2048 MB Shader Heap banner.
    pub fn needs_nvidia_heap_banner(&self) -> bool {
        self.specs.gpu.vendor == GpuVendor::Nvidia
            && self.health.has_engine
            && self
                .health
                .missing_required_runtimes(self.specs.gpu.vendor)
                .is_empty()
            && self
                .nv_shader_heap_mb
                .is_none_or(|mb| mb < NVIDIA_RECOMMENDED_SHADER_HEAP_MB)
    }

    /// Deterministic pre-launch decision for the one-time NVIDIA 2048 MiB shader-heap setup prompt.
    pub fn nvidia_heap_prelaunch_action(&self) -> NvidiaHeapPrelaunchAction {
        decide_nvidia_heap_prelaunch(
            self.specs.gpu.vendor,
            self.nv_shader_heap_mb,
            self.nv_heap_prompt_declined,
        )
    }

    fn refresh_from_disk(&mut self) {
        self.workspace = WorkspacePaths::from_root(&self.root);
        self.mem_commit = detect_memory_commit_info();
        self.tdr = probe_tdr_status();
        let prev_dxcache = self.health.nvidia_dxcache;
        self.health = inspect_health_with_hardware(
            &self.root,
            self.specs.gpu.vendor,
            self.specs.gpu.vram_mb,
            self.specs.ram_total_mb,
            &self.mem_commit,
            false,
        );
        if self.specs.gpu.vendor == GpuVendor::Nvidia && prev_dxcache.applicable {
            self.health.nvidia_dxcache = prev_dxcache;
        }
        self.addons = inspect_addons(&self.root);
        self.tweaks = inspect_engine_tweaks(&self.root);
        self.active_save = inspect_workspace_saves(&self.workspace);
        self.external_saves = discover_external_saves(&self.workspace, self.health.game_dir.as_deref());
        self.save_backups = list_save_backups(&self.workspace);
        if self.save_backups.is_empty() {
            self.selected_save_backup = 0;
        } else {
            self.selected_save_backup = self
                .selected_save_backup
                .min(self.save_backups.len().saturating_sub(1));
        }
        self.amdnr = inspect_amdnr(&self.root);
        if self.specs.gpu.vendor == GpuVendor::Nvidia
            && is_nvidia_heap_prompt_declined(&self.root)
        {
            self.nv_heap_prompt_declined = true;
        }
        self.recommendation = recommend(&self.specs, self.preset, &self.amdnr);
        self.gfx = GraphicsSettings::load_read_only(&self.root, &self.specs, &self.amdnr);
        self.gfx_dirty = false;
        let prev_src = self.last_triage.source_file.clone();
        self.last_triage = scan_last_session_triage(&self.root);
        if self.last_triage.source_file != prev_src {
            self.crash_banner_dismissed = false;
        }
        self.recent_log = read_recent_engine_log(&self.root, 12);
    }

    /// Build a clean, privacy-safe plain-text diagnostic report for the 1-click "Copy Summary" button.
    pub fn format_diagnostic_summary(&self) -> String {
        let vram_gb = (self.specs.gpu.vram_mb + 512) / 1024;
        let ram_gb = (self.specs.ram_total_mb + 512) / 1024;
        let commit_gb = self.mem_commit.commit_limit_mb as f64 / 1024.0;
        let diff_n = self.gfx.diff_from_recommended(&self.specs, &self.amdnr).len();
        let mut out = String::new();
        out.push_str(&format!(
            "LivingPrism Launcher v2.4.1 ({CURRENT_RELEASE_TAG})\r\n"
        ));
        out.push_str(&format!(
            "GPU: {} ({vram_gb} GB · {} · Driver {})\r\n",
            self.specs.gpu.name,
            self.specs.gpu.arch.badge_label(),
            self.specs.gpu.driver_version
        ));
        out.push_str(&format!(
            "CPU: {} ({} threads) | RAM: {ram_gb} GB | Commit Limit: {commit_gb:.1} GB\r\n",
            self.specs.cpu.brand, self.specs.cpu.logical_cores
        ));
        out.push_str(&format!(
            "TDR: {} | Shader Cache: {} | Modified Graphics Settings: {diff_n}\r\n",
            self.tdr.status_pill(false),
            format_gb_short(self.cache_stats.total_bytes),
        ));
        if self.gfx.anisotropy != crate::graphics::AnisotropyChoice::Auto
            || self.gfx.sun_leaf_alpha
            || self.gfx.rt_specular_full
        {
            out.push_str(&format!(
                "Enhancements: AF={} | RT Sun Leaf={} | RT Specular Full={}\r\n",
                self.gfx.anisotropy.label(false),
                if self.gfx.sun_leaf_alpha { "On" } else { "Off" },
                if self.gfx.rt_specular_full { "Full" } else { "Auto" },
            ));
        }
        if let Some(dx) = self.health.nvidia_dxcache.summary_line(false) {
            out.push_str(&format!("{dx}\r\n"));
        }
        out.push_str(&format!(
            "Last Session Triage: [{}] {}\r\n",
            self.last_triage.badge_label(false),
            self.last_triage.headline(false),
        ));
        if let Some(src) = &self.recent_log.source_name {
            out.push_str(&format!("--- Recent Engine Log ({src}) ---\r\n"));
            for entry in &self.recent_log.entries {
                out.push_str(&entry.text);
                out.push_str("\r\n");
            }
        }
        crate::diagnostics::redact_current_user(&out)
    }

    fn select_preset(&mut self, preset: Preset) {
        self.preset = preset;
        self.recommendation = recommend(&self.specs, self.preset, &self.amdnr);
        self.console_profile = self.recommendation.console_profile;
    }

    fn toggle_lang_with_hint(&mut self) {
        self.lang = self.lang.toggle();
        self.hovered = None;
        self.toast = None;
        if self.lang == Lang::Ar
            && self.addons.arabic_vice_installed
            && !self.addons.arabic_vice_enabled
        {
            self.toast = Some(Toast {
                kind: ToastKind::Warning,
                text: "تم تحويل واجهة اللانشر للعربية — لتعريب اللعبة نفسها فعّل ArabicVice من تبويب (المودات والإضافات)."
                    .to_string(),
            });
        }
    }

    fn stage_graphics_preset(&mut self, preset: Preset) {
        self.select_preset(preset);
        self.gfx = GraphicsSettings::from_preset(&self.specs, preset, &self.amdnr);
        self.gfx_dirty = true;
    }

    /// Apply a raw Win32 `WM_MOUSEWHEEL` delta (120 per notch) when on the Graphics tab.
    pub fn apply_wheel_delta(&mut self, wheel_delta: i16) -> bool {
        if self.active_tab != ActiveTab::Graphics {
            return false;
        }
        let next = clamp_gfx_scroll(self.gfx_scroll - (f32::from(wheel_delta) / 120.0) * 46.0);
        if (next - self.gfx_scroll).abs() > 0.01 {
            self.gfx_scroll = next;
            self.hovered = None;
            true
        } else {
            false
        }
    }

    fn is_downloading(&self) -> bool {
        matches!(self.download, DownloadState::Running { .. })
    }

    pub fn is_updating(&self) -> bool {
        matches!(self.update, UpdateUiState::Updating { .. })
    }

    pub fn is_update_committing(&self) -> bool {
        self.update_committing.load(Ordering::SeqCst)
    }

    fn is_checking_updates(&self) -> bool {
        matches!(self.update, UpdateUiState::Checking)
    }

    fn available_release(&self) -> Option<&ReleaseInfo> {
        match &self.update {
            UpdateUiState::Available(r)
            | UpdateUiState::Updating { release: r, .. }
            | UpdateUiState::ApplyFailed { release: r, .. } => Some(r.as_ref()),
            _ => None,
        }
    }

    fn can_start_update(&self) -> bool {
        !self.game_running
            && !self.is_downloading()
            && !self.is_updating()
            && !self.cache_pruning
            && !self.dxcache_repairing
            && !self.nv_heap_launch_pending
            && self.nv_heap_probe_count.load(Ordering::Acquire) == 0
    }

    fn hit_boxes(&self) -> Vec<HitBox> {
        let l = self.lang;
        let has_rb = self.health.backup_count > 0;
        let upd_busy = self.is_updating();
        let mut boxes = vec![
            // Custom integrated titlebar buttons
            hb(ControlId::BtnWinMin, win_min_rect(l), true),
            hb(ControlId::BtnWinClose, win_close_rect(l), true),
            // Sidebar 4-tab navigation (always active)
            hb(ControlId::NavPlay, mr(l, 0.0, 56.0, SIDEBAR_W, 42.0), true),
            hb(ControlId::NavGraphics, mr(l, 0.0, 102.0, SIDEBAR_W, 42.0), true),
            hb(ControlId::NavMods, mr(l, 0.0, 148.0, SIDEBAR_W, 42.0), true),
            hb(ControlId::NavRuntime, mr(l, 0.0, 194.0, SIDEBAR_W, 42.0), true),
            // Sidebar auto-updater check button
            hb(
                ControlId::BtnCheckUpdates,
                mr(l, 16.0, 446.0, 176.0, 32.0),
                !self.is_checking_updates() && !upd_busy,
            ),
            // Sidebar bottom utilities
            hb(ControlId::BtnLang, mr(l, 16.0, 508.0, 176.0, 32.0), true),
            hb(ControlId::BtnOpenLogs, mr(l, 16.0, 544.0, 176.0, 32.0), true),
            hb(
                ControlId::BtnRollback,
                mr(l, 16.0, 580.0, 176.0, 32.0),
                has_rb && !upd_busy,
            ),
        ];

        match self.active_tab {
            ActiveTab::Play => {
                let dl_busy = self.is_downloading();
                let missing_rt = self.health.missing_required_runtimes(self.specs.gpu.vendor);
                match &self.update {
                    UpdateUiState::Available(_) | UpdateUiState::ApplyFailed { .. } => {
                        boxes.push(hb(
                            ControlId::BtnUpdateNow,
                            mr(l, 750.0, 80.0, 138.0, 26.0),
                            self.can_start_update(),
                        ));
                        boxes.push(hb(
                            ControlId::BtnUpdateReleaseNotes,
                            mr(l, 896.0, 80.0, 138.0, 26.0),
                            true,
                        ));
                    }
                    UpdateUiState::Updating { .. } => {
                        boxes.push(hb(
                            ControlId::BtnCancelUpdate,
                            mr(l, 964.0, 80.0, 70.0, 26.0),
                            !self.is_update_committing(),
                        ));
                    }
                    _ => {}
                }
                if dl_busy {
                    boxes.push(hb(
                        ControlId::BtnCancelDownload,
                        mr(l, 566.0, 178.0, 94.0, 26.0),
                        true,
                    ));
                } else if !missing_rt.is_empty() {
                    boxes.push(hb(
                        ControlId::BtnSetupMissingRuntimes,
                        mr(l, 244.0, 178.0, 176.0, 26.0),
                        !self.game_running && !upd_busy,
                    ));
                } else if self.needs_nvidia_heap_banner() {
                    boxes.push(hb(
                        ControlId::BtnFixNvidiaHeap,
                        mr(l, 244.0, 178.0, 194.0, 26.0),
                        !self.game_running && !self.nv_heap_launch_pending && !upd_busy,
                    ));
                }
                boxes.push(hb(
                    ControlId::BtnProfileSeriesX,
                    mr(l, 677.0, 159.0, 79.0, 40.0),
                    !self.game_running && !self.nv_heap_launch_pending && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnProfileSeriesS,
                    mr(l, 758.0, 159.0, 79.0, 40.0),
                    !self.game_running && !self.nv_heap_launch_pending && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnPlay,
                    mr(l, 852.0, 152.0, 192.0, 52.0),
                    !self.game_running
                        && !dl_busy
                        && !upd_busy
                        && !self.cache_pruning
                        && !self.dxcache_repairing
                        && !self.nv_heap_launch_pending
                        && self.health.can_launch(),
                ));
                if self.last_triage.is_incident() && !self.crash_banner_dismissed {
                    boxes.push(hb(
                        ControlId::BtnOpenCrashReport,
                        mr(l, 796.0, 233.0, 142.0, 24.0),
                        true,
                    ));
                    boxes.push(hb(
                        ControlId::BtnDismissCrashBanner,
                        mr(l, 946.0, 233.0, 88.0, 24.0),
                        true,
                    ));
                }
                boxes.push(hb(ControlId::BtnApplySmart, mr(l, 924.0, 356.0, 120.0, 28.0), true));
                boxes.push(hb(ControlId::BtnPresetMaxFps, mr(l, 244.0, 392.0, 258.0, 74.0), true));
                boxes.push(hb(ControlId::BtnPresetBalanced, mr(l, 515.0, 392.0, 258.0, 74.0), true));
                boxes.push(hb(ControlId::BtnPresetUltraRr, mr(l, 786.0, 392.0, 258.0, 74.0), true));
            }
            ActiveTab::Graphics => {
                boxes.push(hb(
                    ControlId::BtnGfxRollback,
                    mr(l, 758.0, 55.0, 124.0, 32.0),
                    has_rb && !upd_busy,
                ));
                boxes.push(hb(ControlId::BtnGfxApply, mr(l, 890.0, 55.0, 154.0, 32.0), true));
                boxes.push(hb(ControlId::BtnGfxPresetMaxFps, mr(l, 314.0, 100.0, 110.0, 32.0), true));
                boxes.push(hb(ControlId::BtnGfxPresetBalanced, mr(l, 432.0, 100.0, 110.0, 32.0), true));
                boxes.push(hb(ControlId::BtnGfxPresetUltraRr, mr(l, 550.0, 100.0, 110.0, 32.0), true));
                boxes.push(hb(ControlId::BtnGfxRecommended, mr(l, 672.0, 100.0, 122.0, 32.0), true));
                boxes.push(hb(ControlId::BtnGetAmdnr, mr(l, 894.0, 100.0, 150.0, 32.0), true));

                let scroll = self.gfx_scroll;
                for (idx, id) in GraphicsSettingId::DISPLAY_PERF.iter().copied().enumerate() {
                    push_stepper_hitboxes(
                        &mut boxes,
                        l,
                        id,
                        idx,
                        24.0,
                        scroll,
                        GraphicsSettings::is_enabled(id, &self.specs, &self.amdnr),
                    );
                }
                push_enhancements_hitboxes(&mut boxes, l, 226.0, scroll);
                for (idx, id) in GraphicsSettingId::VISUAL_QUALITY.iter().copied().enumerate() {
                    push_stepper_hitboxes(
                        &mut boxes,
                        l,
                        id,
                        idx,
                        328.0,
                        scroll,
                        GraphicsSettings::is_enabled(id, &self.specs, &self.amdnr),
                    );
                }
            }
            ActiveTab::Mods => {
                boxes.push(hb(
                    ControlId::BtnToggleLivingVice,
                    mr(l, 944.0, 110.0, 84.0, 28.0),
                    self.addons.living_vice != AddonState::NotInstalled && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnCycleFont,
                    mr(l, 808.0, 160.0, 124.0, 28.0),
                    self.addons.arabic_vice_installed && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnToggleArabicVice,
                    mr(l, 944.0, 160.0, 84.0, 28.0),
                    self.addons.arabic_vice_installed && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnToggleCustomLoading,
                    mr(l, 944.0, 230.0, 84.0, 28.0),
                    true,
                ));
                boxes.push(hb(
                    ControlId::BtnPrewarmSmart,
                    mr(l, 722.0, 282.0, 148.0, 28.0),
                    true,
                ));
                boxes.push(hb(
                    ControlId::BtnPrewarmFull,
                    mr(l, 878.0, 282.0, 150.0, 28.0),
                    true,
                ));
                boxes.push(hb(
                    ControlId::BtnImportSaveBrowse,
                    mr(l, 890.0, 359.0, 138.0, 28.0),
                    !self.game_running && !upd_busy,
                ));
                if !self.external_saves.is_empty() {
                    boxes.push(hb(
                        ControlId::BtnImportSaveLatest,
                        mr(l, 890.0, 413.0, 138.0, 28.0),
                        !self.game_running && !upd_busy,
                    ));
                }
                let has_bk = !self.save_backups.is_empty();
                let multi_bk = self.save_backups.len() > 1;
                boxes.push(hb(
                    ControlId::BtnSaveBackupPrev,
                    mr(l, 262.0, 481.0, 28.0, 28.0),
                    multi_bk && !self.game_running && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnSaveBackupNext,
                    mr(l, 744.0, 481.0, 28.0, 28.0),
                    multi_bk && !self.game_running && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnSaveBackupToggleLock,
                    mr(l, 782.0, 481.0, 114.0, 28.0),
                    has_bk && !self.game_running && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnSaveBackupRestore,
                    mr(l, 904.0, 481.0, 124.0, 28.0),
                    has_bk && !self.game_running && !upd_busy,
                ));
                boxes.push(hb(ControlId::BtnBrowseGameDir, mr(l, 928.0, 574.0, 100.0, 34.0), true));
            }
            ActiveTab::Runtime => {
                let dl_busy = self.is_downloading();
                let has_missing = !self
                    .health
                    .missing_required_runtimes(self.specs.gpu.vendor)
                    .is_empty();
                match &self.update {
                    UpdateUiState::Available(_) | UpdateUiState::ApplyFailed { .. } => {
                        boxes.push(hb(
                            ControlId::BtnUpdateNow,
                            mr(l, 760.0, 44.0, 138.0, 24.0),
                            self.can_start_update(),
                        ));
                        boxes.push(hb(
                            ControlId::BtnUpdateReleaseNotes,
                            mr(l, 906.0, 44.0, 138.0, 24.0),
                            true,
                        ));
                    }
                    UpdateUiState::Updating { .. } => {
                        boxes.push(hb(
                            ControlId::BtnCancelUpdate,
                            mr(l, 964.0, 44.0, 80.0, 24.0),
                            !self.is_update_committing(),
                        ));
                    }
                    _ => {}
                }
                if dl_busy {
                    boxes.push(hb(
                        ControlId::BtnCancelDownload,
                        mr(l, 884.0, 77.0, 160.0, 22.0),
                        true,
                    ));
                } else {
                    boxes.push(hb(
                        ControlId::BtnSetupMissingRuntimes,
                        mr(l, 884.0, 77.0, 160.0, 22.0),
                        has_missing && !self.game_running && !upd_busy,
                    ));
                }
                boxes.push(hb(
                    ControlId::BtnDownloadAgilitySdk,
                    mr(l, 916.0, 139.0, 112.0, 23.0),
                    !dl_busy && !upd_busy && !self.game_running,
                ));
                boxes.push(hb(
                    ControlId::BtnDownloadFsr,
                    mr(l, 916.0, 172.0, 112.0, 23.0),
                    !dl_busy && !upd_busy && !self.game_running,
                ));
                boxes.push(hb(
                    ControlId::BtnDownloadDlss,
                    mr(l, 916.0, 205.0, 112.0, 23.0),
                    !dl_busy && !upd_busy && !self.game_running,
                ));
                boxes.push(hb(
                    ControlId::BtnDownloadXess,
                    mr(l, 916.0, 238.0, 112.0, 23.0),
                    !dl_busy && !upd_busy && !self.game_running,
                ));
                if self.specs.gpu.vendor == GpuVendor::Amd {
                    boxes.push(hb(
                        ControlId::BtnImportAmdnr,
                        mr(l, 774.0, 172.0, 132.0, 23.0),
                        !dl_busy && !upd_busy && !self.game_running && !self.cache_pruning,
                    ));
                    boxes.push(hb(
                        ControlId::BtnFetchAmdnrRelease,
                        mr(l, 774.0, 205.0, 132.0, 23.0),
                        true,
                    ));
                } else if self.specs.gpu.vendor == GpuVendor::Nvidia {
                    boxes.push(hb(
                        ControlId::BtnNvidiaHeap2048,
                        mr(l, 738.0, 205.0, 168.0, 23.0),
                        self.health.has_engine
                            && !self.game_running
                            && !self.nv_heap_launch_pending
                            && !upd_busy,
                    ));
                }
                // System Health & Maintenance (L1 TDR Guard + L3 Shader Cache Pruner + NVIDIA DXCache Repair)
                if self.specs.gpu.vendor == GpuVendor::Nvidia {
                    boxes.push(hb(
                        ControlId::BtnRepairNvidiaDxCache,
                        mr(l, 854.0, 292.0, 190.0, 20.0),
                        !self.game_running
                            && !self.cache_pruning
                            && !self.dxcache_repairing
                            && !self.nv_heap_launch_pending
                            && !upd_busy,
                    ));
                }
                boxes.push(hb(
                    ControlId::BtnToggleTdrGuard,
                    mr(l, 846.0, 323.0, 182.0, 25.0),
                    !self.game_running && !upd_busy && self.tdr.can_toggle(),
                ));
                boxes.push(hb(
                    ControlId::BtnCacheCapOff,
                    mr(l, 662.0, 362.0, 54.0, 24.0),
                    !self.game_running && !self.cache_pruning && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnCacheCap10,
                    mr(l, 722.0, 362.0, 56.0, 24.0),
                    !self.game_running && !self.cache_pruning && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnCacheCap15,
                    mr(l, 784.0, 362.0, 56.0, 24.0),
                    !self.game_running && !self.cache_pruning && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnCacheCap20,
                    mr(l, 846.0, 362.0, 56.0, 24.0),
                    !self.game_running && !self.cache_pruning && !upd_busy,
                ));
                boxes.push(hb(
                    ControlId::BtnPruneCacheNow,
                    mr(l, 910.0, 362.0, 118.0, 24.0),
                    !self.game_running
                        && !self.cache_pruning
                        && !upd_busy
                        && self.tweaks.shader_cache_cap != ShaderCacheCap::Off,
                ));
                // Built-In Recent Engine Log / Journal Viewer actions
                boxes.push(hb(
                    ControlId::BtnExportSupportZip,
                    mr(l, 676.0, 400.0, 112.0, 22.0),
                    true,
                ));
                boxes.push(hb(
                    ControlId::BtnCopyDiagSummary,
                    mr(l, 794.0, 400.0, 142.0, 22.0),
                    true,
                ));
                boxes.push(hb(
                    ControlId::BtnJournalOpenLogs,
                    mr(l, 942.0, 400.0, 102.0, 22.0),
                    true,
                ));
                boxes.push(hb(
                    ControlId::BtnUninstall,
                    mr(l, 898.0, 628.0, 130.0, 26.0),
                    !self.game_running
                        && !dl_busy
                        && !upd_busy
                        && !self.cache_pruning
                        && !self.dxcache_repairing
                        && !self.nv_heap_launch_pending,
                ));
            }
        }
        boxes
    }
}

fn push_stepper_hitboxes(
    boxes: &mut Vec<HitBox>,
    lang: Lang,
    id: GraphicsSettingId,
    idx: usize,
    section_vy: f32,
    scroll: f32,
    enabled: bool,
) {
    let col = idx % 2;
    let row = idx / 2;
    let cell_x = if col == 0 { 244.0 } else { 644.0 };
    let row_y = GFX_VIEW_TOP + section_vy + (row as f32) * GFX_ROW_H - scroll;
    let btn_y = row_y + 6.0;
    let btn_h = 30.0;
    if btn_y + btn_h <= GFX_VIEW_TOP || btn_y >= GFX_VIEW_BOTTOM {
        return;
    }
    let clipped_top = btn_y.max(GFX_VIEW_TOP);
    let clipped_bottom = (btn_y + btn_h).min(GFX_VIEW_BOTTOM);
    let clipped_h = clipped_bottom - clipped_top;
    if clipped_h < 6.0 {
        return;
    }
    let prev_r = mr(lang, cell_x + 184.0, clipped_top, 30.0, clipped_h);
    let next_r = mr(lang, cell_x + 348.0, clipped_top, 30.0, clipped_h);
    boxes.push(hb(ControlId::GfxStepPrev(id), prev_r, enabled));
    boxes.push(hb(ControlId::GfxStepNext(id), next_r, enabled));
}

fn push_enhancements_hitboxes(
    boxes: &mut Vec<HitBox>,
    lang: Lang,
    section_vy: f32,
    scroll: f32,
) {
    let panel_y = GFX_VIEW_TOP + section_vy - scroll;
    let btn_y = panel_y + 30.0;
    let btn_h = 28.0;
    if btn_y + btn_h <= GFX_VIEW_TOP || btn_y >= GFX_VIEW_BOTTOM {
        return;
    }
    let clipped_top = btn_y.max(GFX_VIEW_TOP);
    let clipped_bottom = (btn_y + btn_h).min(GFX_VIEW_BOTTOM);
    let clipped_h = clipped_bottom - clipped_top;
    if clipped_h < 6.0 {
        return;
    }
    for (idx, id) in GraphicsSettingId::ENHANCEMENTS.iter().copied().enumerate() {
        let cell_x = 244.0 + (idx as f32) * 263.0;
        let prev_r = mr(lang, cell_x + 14.0, clipped_top, 30.0, clipped_h);
        let next_r = mr(lang, cell_x + 218.0, clipped_top, 30.0, clipped_h);
        boxes.push(hb(ControlId::GfxStepPrev(id), prev_r, true));
        boxes.push(hb(ControlId::GfxStepNext(id), next_r, true));
    }
}

pub fn clamp_gfx_scroll(val: f32) -> f32 {
    val.clamp(0.0, GFX_MAX_SCROLL)
}

fn win_min_rect(lang: Lang) -> D2D_RECT_F {
    mr(lang, LOGICAL_W - 88.0, 0.0, 44.0, TITLEBAR_H)
}

fn win_close_rect(lang: Lang) -> D2D_RECT_F {
    mr(lang, LOGICAL_W - 44.0, 0.0, 44.0, TITLEBAR_H)
}

/// Classify a logical DIP point `(x, y)` for Win32 `WM_NCHITTEST`:
/// returns `HTCAPTION` (`2`) on the integrated titlebar drag strip outside window buttons,
/// and `HTCLIENT` (`1`) on Minimize/Close buttons and all content below the titlebar.
pub fn classify_nchittest(lang: Lang, x: f32, y: f32) -> u32 {
    if (0.0..TITLEBAR_H).contains(&y) {
        if pt_in_rect(x, y, win_min_rect(lang)) || pt_in_rect(x, y, win_close_rect(lang)) {
            HTCLIENT
        } else {
            HTCAPTION
        }
    } else {
        HTCLIENT
    }
}

fn hb(id: ControlId, rect: D2D_RECT_F, enabled: bool) -> HitBox {
    HitBox { id, rect, enabled }
}

/// Mirror logical LTR `(x, y, w, h)` horizontally when rendering Arabic RTL.
fn mr(lang: Lang, x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    match lang {
        Lang::En => D2D_RECT_F {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
        Lang::Ar => D2D_RECT_F {
            left: LOGICAL_W - (x + w),
            top: y,
            right: LOGICAL_W - x,
            bottom: y + h,
        },
    }
}

fn pt_in_rect(x: f32, y: f32, r: D2D_RECT_F) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

// ============================================================================
// Color Palette — Warm Obsidian + Solar Gold (#E5A93C) + Prism Cyan/Emerald
// Disciplined studio-grade luxury: crisp contrast, tactile depth, zero clutter.
// ============================================================================

const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: (r as f32) / 255.0,
        g: (g as f32) / 255.0,
        b: (b as f32) / 255.0,
        a,
    }
}

const C_BG: D2D1_COLOR_F = rgba(16, 17, 20, 1.0); // #101114 Warm Obsidian Canvas
const C_SIDEBAR: D2D1_COLOR_F = rgba(12, 13, 16, 1.0); // #0C0D10 Sidebar & Titlebar Chrome
const C_HERO: D2D1_COLOR_F = rgba(20, 23, 29, 1.0); // #14171D Elevated Hero Deck
const C_PANEL: D2D1_COLOR_F = rgba(23, 26, 33, 1.0); // #171A21 Architectural Card Surface
const C_PANEL_DIM: D2D1_COLOR_F = rgba(19, 22, 28, 1.0); // #13161C Matte Inset / Telemetry Tile
const C_TERMINAL: D2D1_COLOR_F = rgba(13, 15, 20, 1.0); // #0D0F14 Deep Journal Terminal Well
const C_HOVER: D2D1_COLOR_F = rgba(31, 35, 44, 1.0); // #1F232C Tactile Hover
const C_WIN_MIN_HOVER: D2D1_COLOR_F = rgba(31, 34, 42, 1.0); // #1F222A
const C_WIN_CLOSE_HOVER: D2D1_COLOR_F = rgba(200, 62, 62, 1.0); // #C83E3E Muted Crimson
const C_DANGER_BG: D2D1_COLOR_F = rgba(38, 22, 24, 1.0);
const C_DANGER_BORDER: D2D1_COLOR_F = rgba(156, 62, 68, 1.0);
const C_ACTIVE_BG: D2D1_COLOR_F = rgba(31, 28, 22, 1.0); // Warm Obsidian-Gold Active
const C_BORDER: D2D1_COLOR_F = rgba(38, 42, 52, 1.0); // #262A34 Crisp 1px Hairline
const C_BORDER_STRONG: D2D1_COLOR_F = rgba(54, 60, 74, 1.0); // #363C4A Architectural Edge
const C_SIDEBAR_BORDER: D2D1_COLOR_F = rgba(35, 38, 46, 1.0); // #23262E
const C_SHEEN: D2D1_COLOR_F = rgba(255, 255, 255, 0.055); // Subtle Top-Edge Specular Sheen

const C_GOLD: D2D1_COLOR_F = rgba(229, 169, 60, 1.0); // #E5A93C Solar Gold Accent
const C_GOLD_HOVER: D2D1_COLOR_F = rgba(242, 190, 92, 1.0); // #F2BE5C Luminous Gold
const C_GOLD_MID: D2D1_COLOR_F = rgba(196, 138, 36, 1.0); // #C48A24 Deep Gold Facet
const C_GOLD_SHADOW: D2D1_COLOR_F = rgba(158, 109, 24, 1.0); // #9E6D18 Shadow Gold Facet
const C_GOLD_INK: D2D1_COLOR_F = rgba(13, 14, 16, 1.0); // #0D0E10 Obsidian Ink on Gold
const C_GOLD_SUBTLE_BG: D2D1_COLOR_F = rgba(36, 30, 20, 1.0); // Warm Gold Tint

const C_CYAN: D2D1_COLOR_F = rgba(90, 212, 216, 1.0); // #5AD4D8 Refined Prism Cyan
const C_CYAN_SOFT: D2D1_COLOR_F = rgba(90, 212, 216, 0.11);
const C_OK_SOFT: D2D1_COLOR_F = rgba(74, 222, 128, 0.11);
const C_OK_BORDER: D2D1_COLOR_F = rgba(74, 222, 128, 0.42);
const C_WARN_SOFT: D2D1_COLOR_F = rgba(229, 169, 60, 0.12);
const C_ERR_SOFT: D2D1_COLOR_F = rgba(248, 113, 113, 0.13);

const C_DOT_OK: D2D1_COLOR_F = rgba(74, 222, 128, 1.0); // #4ADE80 Emerald Healthy
const C_DOT_WARN: D2D1_COLOR_F = rgba(229, 169, 60, 1.0); // Solar Gold Warning
const C_DOT_ERR: D2D1_COLOR_F = rgba(248, 113, 113, 1.0); // #F87171 Crimson Error
const C_DOT_OFF: D2D1_COLOR_F = rgba(75, 80, 92, 1.0); // #4B505C Inactive

const C_TEXT: D2D1_COLOR_F = rgba(240, 242, 245, 1.0); // #F0F2F5 Primary Ink
const C_TEXT_LABEL: D2D1_COLOR_F = rgba(190, 196, 208, 1.0); // #BEC4D0 Setting Label
const C_TEXT_SEC: D2D1_COLOR_F = rgba(145, 151, 166, 1.0); // #9197A6 Secondary Ink
const C_TEXT_MUTED: D2D1_COLOR_F = rgba(94, 100, 114, 1.0); // #5E6472 Muted Metadata
const C_WHITE: D2D1_COLOR_F = rgba(255, 255, 255, 1.0);

/// Bitmask of 45°-chamfered corners matching architectural bevel language (mirrored in RTL).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChamferCorners(u8);

impl ChamferCorners {
    const TOP_LEFT: Self = Self(1);
    const TOP_RIGHT: Self = Self(2);
    const BOTTOM_RIGHT: Self = Self(4);
    const BOTTOM_LEFT: Self = Self(8);

    const fn has(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Mirror chamfered corners horizontally for Arabic RTL so every architectural bevel stays symmetrical.
    const fn mirror_rtl(self, lang: Lang) -> Self {
        match lang {
            Lang::En => self,
            Lang::Ar => {
                let mut out = 0u8;
                if self.has(Self::TOP_LEFT) {
                    out |= Self::TOP_RIGHT.0;
                }
                if self.has(Self::TOP_RIGHT) {
                    out |= Self::TOP_LEFT.0;
                }
                if self.has(Self::BOTTOM_LEFT) {
                    out |= Self::BOTTOM_RIGHT.0;
                }
                if self.has(Self::BOTTOM_RIGHT) {
                    out |= Self::BOTTOM_LEFT.0;
                }
                Self(out)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlayCtaVisual {
    Ready,
    Running,
    Busy,
    NeedsSetup,
}

// ============================================================================
// Direct2D + DirectWrite Editorial Scene Renderer
// ============================================================================

struct Canvas<'a> {
    rt: &'a ID2D1RenderTarget,
    d2d: &'a ID2D1Factory,
    dw: &'a IDWriteFactory,
    lang: Lang,
}

#[derive(Clone, Copy)]
struct FlatStyle {
    bg: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    fg: D2D1_COLOR_F,
}

const fn flat(bg: D2D1_COLOR_F, border: D2D1_COLOR_F, fg: D2D1_COLOR_F) -> FlatStyle {
    FlatStyle { bg, border, fg }
}

impl<'a> Canvas<'a> {
    fn brush(&self, color: D2D1_COLOR_F) -> Option<ID2D1SolidColorBrush> {
        unsafe { self.rt.CreateSolidColorBrush(&color, None) }.ok()
    }

    fn fill_rect(&self, rect: D2D_RECT_F, color: D2D1_COLOR_F) {
        if let Some(b) = self.brush(color) {
            unsafe { self.rt.FillRectangle(&rect, &b) };
        }
    }

    fn fill_round_rect(&self, rect: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        if let Some(b) = self.brush(color) {
            let rr = D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            };
            unsafe { self.rt.FillRoundedRectangle(&rr, &b) };
        }
    }

    fn stroke_round_rect(&self, rect: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F, width: f32) {
        if let Some(b) = self.brush(color) {
            let rr = D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            };
            unsafe { self.rt.DrawRoundedRectangle(&rr, &b, width, None) };
        }
    }

    fn fill_quad(&self, pts: [(f32, f32); 4], color: D2D1_COLOR_F) {
        let Ok(geo) = (unsafe { self.d2d.CreatePathGeometry() }) else {
            return;
        };
        let Ok(sink) = (unsafe { geo.Open() }) else {
            return;
        };
        unsafe {
            sink.BeginFigure(
                Vector2 {
                    X: pts[0].0,
                    Y: pts[0].1,
                },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            let rest = [
                Vector2 {
                    X: pts[1].0,
                    Y: pts[1].1,
                },
                Vector2 {
                    X: pts[2].0,
                    Y: pts[2].1,
                },
                Vector2 {
                    X: pts[3].0,
                    Y: pts[3].1,
                },
            ];
            sink.AddLines(&rest);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_ok()
                && let Some(b) = self.brush(color)
            {
                self.rt.FillGeometry(&geo, &b, None);
            }
        }
    }

    fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, color: D2D1_COLOR_F, width: f32) {
        if let Some(b) = self.brush(color) {
            unsafe {
                self.rt.DrawLine(
                    Vector2 { X: x1, Y: y1 },
                    Vector2 { X: x2, Y: y2 },
                    &b,
                    width,
                    None,
                );
            }
        }
    }

    fn hline(&self, x: f32, y: f32, w: f32, color: D2D1_COLOR_F) {
        let r = mr(self.lang, x, y, w, 1.0);
        self.draw_line(r.left, y + 0.5, r.right, y + 0.5, color, 1.0);
    }

    fn vline(&self, x: f32, y: f32, h: f32, color: D2D1_COLOR_F) {
        let r = mr(self.lang, x, y, 1.0, h);
        let px = match self.lang {
            Lang::En => r.left + 0.5,
            Lang::Ar => r.right - 0.5,
        };
        self.draw_line(px, y, px, y + h, color, 1.0);
    }

    /// Subtle `6px` status dot (ONLY semantic indicator — zero bubbly pills).
    fn dot(&self, cx: f32, cy: f32, color: D2D1_COLOR_F) {
        let mapped_x = match self.lang {
            Lang::En => cx,
            Lang::Ar => LOGICAL_W - cx,
        };
        if let Some(b) = self.brush(color) {
            let e = D2D1_ELLIPSE {
                point: Vector2 { X: mapped_x, Y: cy },
                radiusX: 3.0,
                radiusY: 3.0,
            };
            unsafe { self.rt.FillEllipse(&e, &b) };
        }
    }

    fn linear_gradient_brush(
        &self,
        start: (f32, f32),
        end: (f32, f32),
        stops: &[(f32, D2D1_COLOR_F)],
    ) -> Option<ID2D1LinearGradientBrush> {
        let d2d_stops: Vec<D2D1_GRADIENT_STOP> = stops
            .iter()
            .map(|&(position, color)| D2D1_GRADIENT_STOP { position, color })
            .collect();
        let coll = unsafe {
            self.rt
                .CreateGradientStopCollection(&d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
        }
        .ok()?;
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 {
                X: start.0,
                Y: start.1,
            },
            endPoint: Vector2 { X: end.0, Y: end.1 },
        };
        unsafe { self.rt.CreateLinearGradientBrush(&props, None, &coll) }.ok()
    }

    fn radial_gradient_brush(
        &self,
        center: (f32, f32),
        radius_x: f32,
        radius_y: f32,
        stops: &[(f32, D2D1_COLOR_F)],
    ) -> Option<ID2D1RadialGradientBrush> {
        let d2d_stops: Vec<D2D1_GRADIENT_STOP> = stops
            .iter()
            .map(|&(position, color)| D2D1_GRADIENT_STOP { position, color })
            .collect();
        let coll = unsafe {
            self.rt
                .CreateGradientStopCollection(&d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
        }
        .ok()?;
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: Vector2 {
                X: center.0,
                Y: center.1,
            },
            gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
            radiusX: radius_x,
            radiusY: radius_y,
        };
        unsafe { self.rt.CreateRadialGradientBrush(&props, None, &coll) }.ok()
    }

    /// Build a pixel-crisp 45°-chamfered `ID2D1PathGeometry` with per-corner bevels (RTL-mirrored).
    fn build_chamfer_path(
        &self,
        rect: D2D_RECT_F,
        cut: f32,
        corners: ChamferCorners,
        inset: f32,
    ) -> Option<ID2D1PathGeometry> {
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w <= 1.0 || h <= 1.0 {
            return None;
        }
        let mirrored = corners.mirror_rtl(self.lang);
        let c = cut.max(0.0).min(w.min(h) * 0.45);
        let l = rect.left + inset;
        let t = rect.top + inset;
        let r = rect.right - inset;
        let b = rect.bottom - inset;
        let k = inset * 0.4142;
        let at = |corner: ChamferCorners| -> f32 {
            if mirrored.has(corner) && c > 0.0 {
                (c - k).max(0.0)
            } else {
                0.0
            }
        };
        let tl = at(ChamferCorners::TOP_LEFT);
        let tr = at(ChamferCorners::TOP_RIGHT);
        let br = at(ChamferCorners::BOTTOM_RIGHT);
        let bl = at(ChamferCorners::BOTTOM_LEFT);

        let geo = unsafe { self.d2d.CreatePathGeometry() }.ok()?;
        let sink = unsafe { geo.Open() }.ok()?;
        let mut pts = Vec::with_capacity(8);
        pts.push(Vector2 { X: r - tr, Y: t });
        if tr > 0.0 {
            pts.push(Vector2 { X: r, Y: t + tr });
        }
        pts.push(Vector2 { X: r, Y: b - br });
        if br > 0.0 {
            pts.push(Vector2 { X: r - br, Y: b });
        }
        pts.push(Vector2 { X: l + bl, Y: b });
        if bl > 0.0 {
            pts.push(Vector2 { X: l, Y: b - bl });
        }
        pts.push(Vector2 { X: l, Y: t + tl });
        unsafe {
            sink.BeginFigure(Vector2 { X: l + tl, Y: t }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLines(&pts);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close().ok()?;
        }
        Some(geo)
    }

    fn fill_chamfered_rect(
        &self,
        rect: D2D_RECT_F,
        cut: f32,
        corners: ChamferCorners,
        color: D2D1_COLOR_F,
    ) {
        if let (Some(geo), Some(b)) = (
            self.build_chamfer_path(rect, cut, corners, 0.0),
            self.brush(color),
        ) {
            unsafe { self.rt.FillGeometry(&geo, &b, None) };
        }
    }

    fn stroke_chamfered_rect(
        &self,
        rect: D2D_RECT_F,
        cut: f32,
        corners: ChamferCorners,
        color: D2D1_COLOR_F,
        width: f32,
    ) {
        if let (Some(geo), Some(b)) = (
            self.build_chamfer_path(rect, cut, corners, width * 0.5),
            self.brush(color),
        ) {
            unsafe { self.rt.DrawGeometry(&geo, &b, width, None) };
        }
    }

    fn fill_chamfered_linear_gradient(
        &self,
        rect: D2D_RECT_F,
        cut: f32,
        corners: ChamferCorners,
        start: (f32, f32),
        end: (f32, f32),
        stops: &[(f32, D2D1_COLOR_F)],
    ) {
        if let (Some(geo), Some(brush)) = (
            self.build_chamfer_path(rect, cut, corners, 0.0),
            self.linear_gradient_brush(start, end, stops),
        ) {
            unsafe { self.rt.FillGeometry(&geo, &brush, None) };
        }
    }

    /// Architectural chamfered surface with subtle 1px top-edge inner highlight sheen.
    #[allow(clippy::too_many_arguments)]
    fn draw_chamfered_panel(
        &self,
        rect: D2D_RECT_F,
        cut: f32,
        corners: ChamferCorners,
        bg: D2D1_COLOR_F,
        border: D2D1_COLOR_F,
        border_w: f32,
        top_sheen: bool,
    ) {
        self.fill_chamfered_rect(rect, cut, corners, bg);
        if top_sheen {
            let mirrored = corners.mirror_rtl(self.lang);
            let tl = if mirrored.has(ChamferCorners::TOP_LEFT) {
                cut
            } else {
                0.0
            };
            let tr = if mirrored.has(ChamferCorners::TOP_RIGHT) {
                cut
            } else {
                0.0
            };
            let x1 = rect.left + tl + 1.0;
            let x2 = rect.right - tr - 1.0;
            if x2 > x1 {
                self.draw_line(x1, rect.top + 1.5, x2, rect.top + 1.5, C_SHEEN, 1.0);
            }
        }
        self.stroke_chamfered_rect(rect, cut, corners, border, border_w);
    }

    /// Ambient warm-obsidian radial spotlight centered in the upper hero region, fading smoothly
    /// to 0.0 well before the bottom-outer corner (keeping #101114 canvas pure).
    fn draw_obsidian_radial_backdrop(&self, rect: D2D_RECT_F) {
        let cx = match self.lang {
            Lang::En => rect.left + (rect.right - rect.left) * 0.28,
            Lang::Ar => rect.right - (rect.right - rect.left) * 0.28,
        };
        let cy = rect.top + 86.0;
        if let Some(brush) = self.radial_gradient_brush(
            (cx, cy),
            440.0,
            240.0,
            &[
                (0.0, rgba(229, 169, 60, 0.055)),
                (0.48, rgba(90, 212, 216, 0.022)),
                (1.0, rgba(16, 17, 20, 0.0)),
            ],
        ) {
            unsafe { self.rt.FillRectangle(&rect, &brush) };
        }
    }

    /// Signature 1.5px LivingPrism hairline top accent rule (`Solar Gold -> Prism Cyan`, RTL-aware).
    fn draw_prism_accent_rule(&self, x: f32, y: f32, w: f32) {
        let r = mr(self.lang, x, y, w, 1.5);
        let (start, end) = match self.lang {
            Lang::En => ((r.left, r.top), (r.right, r.top)),
            Lang::Ar => ((r.right, r.top), (r.left, r.top)),
        };
        if let Some(brush) = self.linear_gradient_brush(
            start,
            end,
            &[
                (0.0, rgba(229, 169, 60, 0.92)),
                (0.36, rgba(229, 169, 60, 0.45)),
                (0.72, rgba(90, 212, 216, 0.48)),
                (1.0, rgba(90, 212, 216, 0.06)),
            ],
        ) {
            unsafe { self.rt.FillRectangle(&r, &brush) };
        }
    }

    /// Architectural slanted kicker bar (`3px` slanted parallelogram) paired with section heading.
    fn draw_section_kicker(&self, x: f32, y: f32, w: f32, h: f32, title: &str, accent: D2D1_COLOR_F) {
        let bar_h = 10.0;
        let bar_w = 4.0;
        let slant = 3.0;
        let by = y + (h - bar_h) * 0.5;
        let bar_box = mr(self.lang, x, by, bar_w + slant, bar_h);
        let pts = match self.lang {
            Lang::En => [
                (bar_box.left + slant, bar_box.top),
                (bar_box.right, bar_box.top),
                (bar_box.right - slant, bar_box.bottom),
                (bar_box.left, bar_box.bottom),
            ],
            Lang::Ar => [
                (bar_box.left, bar_box.top),
                (bar_box.right - slant, bar_box.top),
                (bar_box.right, bar_box.bottom),
                (bar_box.left + slant, bar_box.bottom),
            ],
        };
        self.fill_quad(pts, accent);
        self.draw_text(
            title,
            mr(self.lang, x + 13.0, y, (w - 13.0).max(20.0), h),
            10.2,
            DWRITE_FONT_WEIGHT_BOLD,
            C_TEXT_SEC,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    }

    /// Compact architectural chamfered telemetry badge pill.
    #[allow(clippy::too_many_arguments)]
    fn draw_status_badge(
        &self,
        rect: D2D_RECT_F,
        text: &str,
        fg: D2D1_COLOR_F,
        bg: D2D1_COLOR_F,
        border: D2D1_COLOR_F,
        font_size: f32,
        force_ltr: bool,
    ) {
        self.fill_chamfered_rect(rect, 5.0, ChamferCorners::TOP_RIGHT, bg);
        self.stroke_chamfered_rect(rect, 5.0, ChamferCorners::TOP_RIGHT, border, 1.0);
        self.draw_text(
            text,
            rect,
            font_size,
            DWRITE_FONT_WEIGHT_BOLD,
            fg,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            force_ltr,
        );
    }

    /// Elevated 45°-chamfered hero PLAY CTA button with Solar Gold specular gradient and state feedback.
    fn draw_play_cta_button(
        &self,
        rect: D2D_RECT_F,
        label: &str,
        sublabel: &str,
        visual: PlayCtaVisual,
        hovered: bool,
    ) {
        let cut = 11.0;
        let corner = ChamferCorners::BOTTOM_RIGHT;

        match visual {
            PlayCtaVisual::Ready => {
                // Subtle warm drop-halo underneath the chamfered CTA
                let halo = D2D_RECT_F {
                    left: rect.left + 2.0,
                    top: rect.top + 4.0,
                    right: rect.right - 2.0,
                    bottom: rect.bottom + 3.0,
                };
                self.fill_chamfered_rect(
                    halo,
                    cut,
                    corner,
                    rgba(229, 169, 60, if hovered { 0.24 } else { 0.14 }),
                );
                let top_c = if hovered {
                    rgba(250, 206, 114, 1.0)
                } else {
                    C_GOLD_HOVER
                };
                let mid_c = if hovered { C_GOLD_HOVER } else { C_GOLD };
                let bot_c = if hovered { C_GOLD } else { C_GOLD_MID };
                self.fill_chamfered_linear_gradient(
                    rect,
                    cut,
                    corner,
                    (rect.left, rect.top),
                    (rect.right, rect.bottom),
                    &[(0.0, top_c), (0.55, mid_c), (1.0, bot_c)],
                );
                // Specular top sheen
                self.draw_line(
                    rect.left + 1.0,
                    rect.top + 1.0,
                    rect.right - 1.0,
                    rect.top + 1.0,
                    rgba(255, 255, 255, 0.34),
                    1.0,
                );
                self.stroke_chamfered_rect(rect, cut, corner, rgba(255, 224, 148, 0.45), 1.0);
            }
            PlayCtaVisual::Running => {
                self.fill_chamfered_linear_gradient(
                    rect,
                    cut,
                    corner,
                    (rect.left, rect.top),
                    (rect.left, rect.bottom),
                    &[(0.0, rgba(25, 56, 42, 1.0)), (1.0, rgba(18, 40, 30, 1.0))],
                );
                self.stroke_chamfered_rect(rect, cut, corner, C_DOT_OK, 1.2);
            }
            PlayCtaVisual::Busy => {
                self.fill_chamfered_linear_gradient(
                    rect,
                    cut,
                    corner,
                    (rect.left, rect.top),
                    (rect.left, rect.bottom),
                    &[(0.0, rgba(44, 36, 22, 1.0)), (1.0, rgba(30, 25, 16, 1.0))],
                );
                self.stroke_chamfered_rect(rect, cut, corner, C_GOLD, 1.2);
            }
            PlayCtaVisual::NeedsSetup => {
                self.fill_chamfered_linear_gradient(
                    rect,
                    cut,
                    corner,
                    (rect.left, rect.top),
                    (rect.left, rect.bottom),
                    &[(0.0, rgba(27, 30, 38, 1.0)), (1.0, rgba(20, 22, 28, 1.0))],
                );
                self.draw_line(
                    rect.left + 1.0,
                    rect.top + 1.0,
                    rect.right - 1.0,
                    rect.top + 1.0,
                    C_SHEEN,
                    1.0,
                );
                self.stroke_chamfered_rect(rect, cut, corner, C_BORDER_STRONG, 1.0);
            }
        }

        let (main_fg, sub_fg, badge_bg) = match visual {
            PlayCtaVisual::Ready => (C_GOLD_INK, rgba(24, 20, 14, 0.78), rgba(13, 14, 16, 0.14)),
            PlayCtaVisual::Running => (C_DOT_OK, rgba(180, 240, 205, 0.85), rgba(74, 222, 128, 0.16)),
            PlayCtaVisual::Busy => (C_GOLD, rgba(229, 169, 60, 0.80), rgba(229, 169, 60, 0.14)),
            PlayCtaVisual::NeedsSetup => (C_TEXT_SEC, C_TEXT_MUTED, rgba(255, 255, 255, 0.04)),
        };

        // Crisp square icon tile on leading edge (left in EN, right in AR)
        let tile_sz = 30.0;
        let tile_y = rect.top + (rect.bottom - rect.top - tile_sz) * 0.5;
        let tile_rect = match self.lang {
            Lang::En => D2D_RECT_F {
                left: rect.left + 12.0,
                top: tile_y,
                right: rect.left + 12.0 + tile_sz,
                bottom: tile_y + tile_sz,
            },
            Lang::Ar => D2D_RECT_F {
                left: rect.right - 12.0 - tile_sz,
                top: tile_y,
                right: rect.right - 12.0,
                bottom: tile_y + tile_sz,
            },
        };
        self.fill_rect(tile_rect, badge_bg);
        let glyph = match (visual, self.lang) {
            (PlayCtaVisual::Running, _) => "●",
            (PlayCtaVisual::Busy, _) => "◌",
            (_, Lang::Ar) => "◀",
            (_, Lang::En) => "▶",
        };
        self.draw_text(
            glyph,
            tile_rect,
            12.0,
            DWRITE_FONT_WEIGHT_BOLD,
            main_fg,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            true,
        );

        let text_left = match self.lang {
            Lang::En => tile_rect.right + 10.0,
            Lang::Ar => rect.left + 14.0,
        };
        let text_right = match self.lang {
            Lang::En => rect.right - 14.0,
            Lang::Ar => tile_rect.left - 10.0,
        };
        let lbl_rect = D2D_RECT_F {
            left: text_left,
            top: rect.top + 7.0,
            right: text_right,
            bottom: rect.top + 30.0,
        };
        let sub_rect = D2D_RECT_F {
            left: text_left,
            top: rect.top + 29.0,
            right: text_right,
            bottom: rect.bottom - 6.0,
        };
        self.draw_text(
            label,
            lbl_rect,
            14.2,
            DWRITE_FONT_WEIGHT_BOLD,
            main_fg,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
        self.draw_text(
            sublabel,
            sub_rect,
            9.4,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            sub_fg,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    }

    fn flat_button(
        &self,
        rect: D2D_RECT_F,
        text: &str,
        style: FlatStyle,
        font_size: f32,
        hovered: bool,
        enabled: bool,
    ) {
        let bg = if !enabled {
            rgba(19, 21, 26, 0.72)
        } else if hovered {
            C_HOVER
        } else {
            style.bg
        };
        let border = if !enabled {
            rgba(38, 42, 52, 0.55)
        } else if hovered {
            C_GOLD
        } else {
            style.border
        };
        let fg = if enabled { style.fg } else { C_TEXT_MUTED };
        let h = rect.bottom - rect.top;
        let cut = if h >= 28.0 { 5.0 } else { 4.0 };
        self.fill_chamfered_rect(rect, cut, ChamferCorners::BOTTOM_RIGHT, bg);
        if enabled {
            self.draw_line(
                rect.left + 1.0,
                rect.top + 1.0,
                rect.right - 1.0,
                rect.top + 1.0,
                rgba(255, 255, 255, if hovered { 0.07 } else { 0.035 }),
                1.0,
            );
        }
        self.stroke_chamfered_rect(rect, cut, ChamferCorners::BOTTOM_RIGHT, border, 1.0);
        self.draw_text(
            text,
            rect,
            font_size,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            fg,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    }

    fn solid_gold_button(
        &self,
        rect: D2D_RECT_F,
        text: &str,
        font_size: f32,
        hovered: bool,
        enabled: bool,
    ) {
        let cut = 7.0;
        if enabled {
            let c_top = if hovered {
                rgba(250, 206, 114, 1.0)
            } else {
                C_GOLD_HOVER
            };
            let c_bot = if hovered { C_GOLD } else { C_GOLD_MID };
            self.fill_chamfered_linear_gradient(
                rect,
                cut,
                ChamferCorners::BOTTOM_RIGHT,
                (rect.left, rect.top),
                (rect.right, rect.bottom),
                &[(0.0, c_top), (1.0, c_bot)],
            );
            self.draw_line(
                rect.left + 1.0,
                rect.top + 1.0,
                rect.right - 1.0,
                rect.top + 1.0,
                rgba(255, 255, 255, 0.28),
                1.0,
            );
        } else {
            self.fill_chamfered_rect(rect, cut, ChamferCorners::BOTTOM_RIGHT, C_PANEL);
            self.stroke_chamfered_rect(rect, cut, ChamferCorners::BOTTOM_RIGHT, C_BORDER, 1.0);
        }
        self.draw_text(
            text,
            rect,
            font_size,
            DWRITE_FONT_WEIGHT_BOLD,
            if enabled { C_GOLD_INK } else { C_TEXT_MUTED },
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_mono_text(
        &self,
        text: &str,
        rect: D2D_RECT_F,
        font_size: f32,
        weight: DWRITE_FONT_WEIGHT,
        color: D2D1_COLOR_F,
        h_align: DWRITE_TEXT_ALIGNMENT,
        v_align: DWRITE_PARAGRAPH_ALIGNMENT,
    ) {
        let w = (rect.right - rect.left).max(1.0);
        let h = (rect.bottom - rect.top).max(1.0);
        let Ok(format) = (unsafe {
            self.dw.CreateTextFormat(
                w!("Consolas"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                w!("en-US"),
            )
        }) else {
            return;
        };
        let _ = unsafe { format.SetReadingDirection(DWRITE_READING_DIRECTION_LEFT_TO_RIGHT) };
        let _ = unsafe { format.SetTextAlignment(h_align) };
        let _ = unsafe { format.SetParagraphAlignment(v_align) };
        let _ = unsafe { format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP) };
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        if let Ok(ellipsis) = unsafe { self.dw.CreateEllipsisTrimmingSign(&format) } {
            let _ = unsafe { format.SetTrimming(&trimming, Some(&ellipsis)) };
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        if let (Ok(layout), Some(brush)) = (
            unsafe { self.dw.CreateTextLayout(&wide, &format, w, h) },
            self.brush(color),
        ) {
            let _ = unsafe { layout.SetReadingDirection(DWRITE_READING_DIRECTION_LEFT_TO_RIGHT) };
            unsafe {
                self.rt.DrawTextLayout(
                    Vector2 {
                        X: rect.left,
                        Y: rect.top,
                    },
                    &layout,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_layout(
        &self,
        text: &str,
        width: f32,
        height: f32,
        font_size: f32,
        weight: DWRITE_FONT_WEIGHT,
        h_align: DWRITE_TEXT_ALIGNMENT,
        v_align: DWRITE_PARAGRAPH_ALIGNMENT,
        wrap: bool,
        force_ltr: bool,
    ) -> Option<IDWriteTextLayout> {
        let locale = if !force_ltr && self.lang == Lang::Ar {
            w!("ar-SA")
        } else {
            w!("en-US")
        };
        let format: IDWriteTextFormat = unsafe {
            self.dw.CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                locale,
            )
        }
        .ok()?;
        let reading = if !force_ltr && self.lang == Lang::Ar {
            DWRITE_READING_DIRECTION_RIGHT_TO_LEFT
        } else {
            DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
        };
        let _ = unsafe { format.SetReadingDirection(reading) };
        let _ = unsafe { format.SetTextAlignment(h_align) };
        let _ = unsafe { format.SetParagraphAlignment(v_align) };
        let _ = unsafe {
            format.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            })
        };
        if !wrap {
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            if let Ok(ellipsis) = unsafe { self.dw.CreateEllipsisTrimmingSign(&format) } {
                let _ = unsafe { format.SetTrimming(&trimming, Some(&ellipsis)) };
            }
        }

        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe {
            self.dw
                .CreateTextLayout(&wide, &format, width.max(1.0), height.max(1.0))
        }
        .ok()?;
        let _ = unsafe { layout.SetReadingDirection(reading) };
        Some(layout)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        text: &str,
        rect: D2D_RECT_F,
        font_size: f32,
        weight: DWRITE_FONT_WEIGHT,
        color: D2D1_COLOR_F,
        h_align: DWRITE_TEXT_ALIGNMENT,
        v_align: DWRITE_PARAGRAPH_ALIGNMENT,
        wrap: bool,
        force_ltr: bool,
    ) {
        let w = (rect.right - rect.left).max(1.0);
        let h = (rect.bottom - rect.top).max(1.0);
        if let (Some(layout), Some(brush)) = (
            self.make_layout(text, w, h, font_size, weight, h_align, v_align, wrap, force_ltr),
            self.brush(color),
        ) {
            unsafe {
                self.rt.DrawTextLayout(
                    Vector2 {
                        X: rect.left,
                        Y: rect.top,
                    },
                    &layout,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                );
            }
        }
    }
}

/// Render the editorial `LivingPrism v2.4.1` interface onto any `ID2D1RenderTarget` (settled state).
pub fn render_scene(
    rt: &ID2D1RenderTarget,
    d2d: &ID2D1Factory,
    dw: &IDWriteFactory,
    state: &UiState,
    offscreen: bool,
) {
    render_scene_animated(
        rt,
        d2d,
        dw,
        state,
        offscreen,
        RenderAnim::settled(state.active_tab),
    );
}

fn render_scene_animated(
    rt: &ID2D1RenderTarget,
    d2d: &ID2D1Factory,
    dw: &IDWriteFactory,
    state: &UiState,
    offscreen: bool,
    anim: RenderAnim,
) {
    unsafe {
        rt.SetTextAntialiasMode(if offscreen {
            D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE
        } else {
            D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE
        });
        rt.Clear(Some(&C_BG));
    }

    let c = Canvas {
        rt,
        d2d,
        dw,
        lang: state.lang,
    };

    draw_sidebar(&c, state, anim.nav_y);

    // Subtle vertical slide-in on startup / tab change using D2D transform (zero offscreen layer cost).
    let content_clip = mr(state.lang, SIDEBAR_W, TITLEBAR_H, LOGICAL_W - SIDEBAR_W, LOGICAL_H - TITLEBAR_H);
    c.draw_obsidian_radial_backdrop(content_clip);

    let has_slide = anim.slide_y.abs() > 0.05;
    if has_slide {
        unsafe {
            rt.PushAxisAlignedClip(&content_clip, D2D1_ANTIALIAS_MODE_ALIASED);
            rt.SetTransform(&windows_numerics::Matrix3x2::translation(0.0, anim.slide_y));
        }
    }

    match state.active_tab {
        ActiveTab::Play => draw_play_tab(&c, state),
        ActiveTab::Graphics => draw_graphics_tab(&c, state),
        ActiveTab::Mods => draw_mods_tab(&c, state),
        ActiveTab::Runtime => draw_runtime_tab(&c, state),
    }

    if has_slide {
        unsafe {
            rt.SetTransform(&windows_numerics::Matrix3x2::identity());
            rt.PopAxisAlignedClip();
        }
    }

    // Crisp 1.5px LivingPrism top accent hairline (`Gold -> Cyan` gradient) along content top edge.
    c.draw_prism_accent_rule(SIDEBAR_W, TITLEBAR_H, LOGICAL_W - SIDEBAR_W);

    if anim.fade_dim > 0.005 {
        c.fill_rect(content_clip, rgba(16, 17, 20, anim.fade_dim));
    }

    // Integrated borderless titlebar drawn on top so nothing ever clips into chrome.
    draw_titlebar(&c, state, anim.sweep_x);

    if let Some(toast) = &state.toast {
        draw_toast(&c, state.lang, toast);
    }

    // Crisp 1px outer frame border.
    c.stroke_round_rect(
        D2D_RECT_F {
            left: 0.5,
            top: 0.5,
            right: LOGICAL_W - 0.5,
            bottom: LOGICAL_H - 0.5,
        },
        0.0,
        C_SIDEBAR_BORDER,
        1.0,
    );
}

// ============================================================================
// Custom Integrated Borderless Titlebar + Geometric Gold Logo
// ============================================================================

fn draw_titlebar(c: &Canvas<'_>, state: &UiState, sweep_x: Option<f32>) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;

    c.fill_rect(
        D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: LOGICAL_W,
            bottom: TITLEBAR_H,
        },
        C_SIDEBAR,
    );
    c.hline(0.0, TITLEBAR_H - 1.0, LOGICAL_W, C_SIDEBAR_BORDER);

    // Subtle startup Gold Prism accent sweep along the titlebar hairline (fades cleanly to 0).
    if let Some(sx) = sweep_x {
        let progress = (sx / LOGICAL_W).clamp(0.0, 1.0);
        let alpha = (1.0 - progress).clamp(0.0, 1.0) * 0.85;
        let seg_w = 180.0;
        let x1 = (sx - seg_w).max(0.0);
        let x2 = sx.min(LOGICAL_W);
        if x2 > x1 && alpha > 0.02 {
            c.draw_line(
                x1,
                TITLEBAR_H - 0.5,
                x2,
                TITLEBAR_H - 0.5,
                rgba(229, 169, 60, alpha),
                1.5,
            );
        }
    }

    draw_livingprism_logo(c, mr(l, 16.0, 8.0, 22.0, 22.0));

    let brand_align = if is_ar {
        DWRITE_TEXT_ALIGNMENT_TRAILING
    } else {
        DWRITE_TEXT_ALIGNMENT_LEADING
    };
    c.draw_text(
        "LIVINGPRISM",
        mr(l, 46.0, 0.0, 84.0, TITLEBAR_H),
        12.0,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT,
        brand_align,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );
    c.draw_text(
        "2.4.1",
        mr(l, 132.0, 0.0, 38.0, TITLEBAR_H),
        10.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_GOLD,
        brand_align,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );

    // Flat Minimize button (—)
    let min_rect = win_min_rect(l);
    let min_hover = state.hovered == Some(ControlId::BtnWinMin);
    if min_hover {
        c.fill_rect(
            D2D_RECT_F {
                left: min_rect.left,
                top: 1.0,
                right: min_rect.right,
                bottom: TITLEBAR_H - 1.0,
            },
            C_WIN_MIN_HOVER,
        );
    }
    let min_cx = (min_rect.left + min_rect.right) * 0.5;
    let min_cy = TITLEBAR_H * 0.5;
    c.draw_line(
        min_cx - 5.0,
        min_cy,
        min_cx + 5.0,
        min_cy,
        if min_hover { C_TEXT } else { C_TEXT_SEC },
        1.25,
    );

    // Flat Close button (✕)
    let close_rect = win_close_rect(l);
    let close_hover = state.hovered == Some(ControlId::BtnWinClose);
    if close_hover {
        c.fill_rect(
            D2D_RECT_F {
                left: close_rect.left,
                top: 1.0,
                right: close_rect.right - 1.0,
                bottom: TITLEBAR_H - 1.0,
            },
            C_WIN_CLOSE_HOVER,
        );
    }
    let ccx = (close_rect.left + close_rect.right) * 0.5;
    let ccy = TITLEBAR_H * 0.5;
    let x_col = if close_hover { C_WHITE } else { C_TEXT_SEC };
    c.draw_line(ccx - 4.5, ccy - 4.5, ccx + 4.5, ccy + 4.5, x_col, 1.25);
    c.draw_line(ccx + 4.5, ccy - 4.5, ccx - 4.5, ccy + 4.5, x_col, 1.25);
}

fn draw_livingprism_logo(c: &Canvas<'_>, rect: D2D_RECT_F) {
    c.fill_round_rect(rect, 4.5, rgba(20, 22, 27, 1.0));
    c.stroke_round_rect(rect, 4.5, rgba(44, 48, 58, 1.0), 1.0);

    let cx = (rect.left + rect.right) * 0.5;
    let cy = (rect.top + rect.bottom) * 0.5;
    let r_out = 7.4;
    let r_in = 3.5;

    c.fill_quad(
        [
            (cx, cy - r_out),
            (cx - r_out, cy),
            (cx - r_in, cy),
            (cx, cy - r_in),
        ],
        C_GOLD_HOVER,
    );
    c.fill_quad(
        [
            (cx, cy - r_out),
            (cx + r_out, cy),
            (cx + r_in, cy),
            (cx, cy - r_in),
        ],
        C_GOLD,
    );
    c.fill_quad(
        [
            (cx - r_out, cy),
            (cx, cy + r_out),
            (cx, cy + r_in),
            (cx - r_in, cy),
        ],
        C_GOLD_MID,
    );
    c.fill_quad(
        [
            (cx + r_out, cy),
            (cx, cy + r_out),
            (cx, cy + r_in),
            (cx + r_in, cy),
        ],
        C_GOLD_SHADOW,
    );
}

// ============================================================================
// Left Sidebar Navigation (Mirrored Right in Arabic RTL)
// ============================================================================

fn draw_sidebar(c: &Canvas<'_>, state: &UiState, nav_indicator_y: f32) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;

    c.fill_rect(
        mr(l, 0.0, TITLEBAR_H, SIDEBAR_W, LOGICAL_H - TITLEBAR_H),
        C_SIDEBAR,
    );
    c.vline(
        SIDEBAR_W - 1.0,
        TITLEBAR_H,
        LOGICAL_H - TITLEBAR_H,
        C_SIDEBAR_BORDER,
    );

    let nav_items = [
        (
            ActiveTab::Play,
            ControlId::NavPlay,
            ActiveTab::Play.nav_y(),
            if is_ar { "التشغيل" } else { "Play" },
        ),
        (
            ActiveTab::Graphics,
            ControlId::NavGraphics,
            ActiveTab::Graphics.nav_y(),
            if is_ar { "الرسوميات" } else { "Graphics" },
        ),
        (
            ActiveTab::Mods,
            ControlId::NavMods,
            ActiveTab::Mods.nav_y(),
            if is_ar {
                "المودات والتعريب"
            } else {
                "Mods & Arabic"
            },
        ),
        (
            ActiveTab::Runtime,
            ControlId::NavRuntime,
            ActiveTab::Runtime.nav_y(),
            if is_ar {
                "المحرك وحول"
            } else {
                "Runtime & About"
            },
        ),
    ];

    for (tab, cid, y, label) in nav_items {
        let active = state.active_tab == tab;
        let hovered = state.hovered == Some(cid);
        let row = mr(l, 0.0, y, SIDEBAR_W - 1.0, 42.0);
        if active {
            c.fill_rect(row, C_PANEL);
        } else if hovered {
            c.fill_rect(row, rgba(19, 21, 26, 1.0));
        }

        c.draw_text(
            label,
            mr(l, 24.0, y, SIDEBAR_W - 36.0, 42.0),
            12.5,
            if active {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            },
            if active {
                C_TEXT
            } else if hovered {
                rgba(208, 212, 220, 1.0)
            } else {
                C_TEXT_SEC
            },
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    }

    // Smoothly gliding Warm Gold 3px active indicator bar
    c.fill_rect(mr(l, 0.0, nav_indicator_y, 3.0, 42.0), C_GOLD);

    // Compact Auto-Updater status + Check for Updates button (safely below y=340 & above y=496)
    let (upd_dot, upd_status_txt, upd_col, upd_force_ltr) = match &state.update {
        UpdateUiState::Idle => (None, CURRENT_RELEASE_TAG.to_string(), C_TEXT_MUTED, true),
        UpdateUiState::Checking => (
            Some(C_GOLD),
            if is_ar {
                "جاري الفحص...".to_string()
            } else {
                "Checking...".to_string()
            },
            C_GOLD,
            false,
        ),
        UpdateUiState::UpToDate => (
            Some(C_DOT_OK),
            if is_ar {
                format!("\u{2066}{CURRENT_RELEASE_TAG}\u{2069} \u{200F}·\u{200F} محدث")
            } else {
                format!("{CURRENT_RELEASE_TAG} · Up to date")
            },
            C_DOT_OK,
            !is_ar,
        ),
        UpdateUiState::Available(rel) => (
            Some(C_GOLD),
            if is_ar {
                format!("تحديث: \u{2066}{}\u{2069}", rel.tag_name)
            } else {
                format!("Update: {}", rel.tag_name)
            },
            C_GOLD,
            !is_ar,
        ),
        UpdateUiState::Updating { release, .. } => (
            Some(C_GOLD),
            if is_ar {
                format!("جارٍ تحديث \u{2066}{}\u{2069}...", release.tag_name)
            } else {
                format!("Updating {}...", release.tag_name)
            },
            C_GOLD,
            !is_ar,
        ),
        UpdateUiState::CheckFailed(_) => (
            Some(C_DOT_ERR),
            if is_ar {
                "تعذّر الفحص".to_string()
            } else {
                "Check failed".to_string()
            },
            C_DOT_ERR,
            false,
        ),
        UpdateUiState::ApplyFailed { release, .. } => (
            Some(C_DOT_ERR),
            if is_ar {
                format!("فشل تحديث \u{2066}{}\u{2069}", release.tag_name)
            } else {
                format!("Failed ({})", release.tag_name)
            },
            C_DOT_ERR,
            !is_ar,
        ),
    };
    let upd_align = if is_ar && upd_force_ltr {
        DWRITE_TEXT_ALIGNMENT_TRAILING
    } else {
        DWRITE_TEXT_ALIGNMENT_LEADING
    };
    if let Some(dot_col) = upd_dot {
        c.dot(23.0, 431.0, dot_col);
        c.draw_text(
            &upd_status_txt,
            mr(l, 32.0, 422.0, 160.0, 18.0),
            9.6,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            upd_col,
            upd_align,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            upd_force_ltr,
        );
    } else {
        c.draw_text(
            &upd_status_txt,
            mr(l, 20.0, 422.0, 172.0, 18.0),
            9.6,
            DWRITE_FONT_WEIGHT_NORMAL,
            upd_col,
            upd_align,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            upd_force_ltr,
        );
    }

    let has_avail = matches!(
        state.update,
        UpdateUiState::Available(_) | UpdateUiState::ApplyFailed { .. }
    );
    let jump_to_banner = has_avail
        && state.active_tab != ActiveTab::Play
        && state.active_tab != ActiveTab::Runtime;
    let upd_btn_lbl = if state.is_checking_updates() {
        if is_ar { "جاري الفحص..." } else { "Checking..." }
    } else if state.is_updating() {
        if is_ar { "جارٍ التحديث..." } else { "Updating..." }
    } else if jump_to_banner {
        if is_ar { "عرض التحديث" } else { "View Update" }
    } else if is_ar {
        "فحص التحديثات"
    } else {
        "Check for Updates"
    };
    let upd_btn_style = if jump_to_banner || state.is_updating() {
        flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
    } else {
        flat(C_PANEL, C_BORDER, C_TEXT_SEC)
    };
    c.flat_button(
        mr(l, 16.0, 446.0, 176.0, 32.0),
        upd_btn_lbl,
        upd_btn_style,
        10.6,
        state.hovered == Some(ControlId::BtnCheckUpdates),
        !state.is_checking_updates() && !state.is_updating(),
    );

    // Bottom utility divider + 3 clean utility buttons
    c.hline(20.0, 496.0, SIDEBAR_W - 40.0, C_SIDEBAR_BORDER);

    let lang_txt = if is_ar { "English" } else { "العربية" };
    draw_sidebar_utility(
        c,
        mr(l, 16.0, 508.0, 176.0, 32.0),
        lang_txt,
        C_TEXT,
        state.hovered == Some(ControlId::BtnLang),
        true,
    );

    let logs_txt = if is_ar { "ملفات اللوق" } else { "Open Logs" };
    draw_sidebar_utility(
        c,
        mr(l, 16.0, 544.0, 176.0, 32.0),
        logs_txt,
        C_TEXT_SEC,
        state.hovered == Some(ControlId::BtnOpenLogs),
        true,
    );

    let has_rb = state.health.backup_count > 0 && !state.is_updating();
    let rb_txt = if is_ar {
        format!("تراجع ({})", state.health.backup_count)
    } else {
        format!("Rollback ({})", state.health.backup_count)
    };
    draw_sidebar_utility(
        c,
        mr(l, 16.0, 580.0, 176.0, 32.0),
        &rb_txt,
        if has_rb { C_GOLD } else { C_TEXT_MUTED },
        state.hovered == Some(ControlId::BtnRollback),
        has_rb,
    );

    // Compact 2-line respectful upstream credits & GPLv3 footer
    let foot_align = if is_ar {
        DWRITE_TEXT_ALIGNMENT_TRAILING
    } else {
        DWRITE_TEXT_ALIGNMENT_LEADING
    };
    c.draw_text(
        "LarpCity · VIctory · Kelvaroq · XEL",
        mr(l, 20.0, 628.0, SIDEBAR_W - 32.0, 16.0),
        8.8,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_MUTED,
        foot_align,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );
    c.draw_text(
        "AMDNR Project · GPL-3.0",
        mr(l, 20.0, 645.0, SIDEBAR_W - 32.0, 16.0),
        8.8,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_MUTED,
        foot_align,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );
}

fn draw_sidebar_utility(
    c: &Canvas<'_>,
    rect: D2D_RECT_F,
    label: &str,
    fg: D2D1_COLOR_F,
    hovered: bool,
    enabled: bool,
) {
    if hovered && enabled {
        c.fill_round_rect(rect, 4.0, C_PANEL);
    }
    let text_rect = D2D_RECT_F {
        left: rect.left + 8.0,
        top: rect.top,
        right: rect.right - 8.0,
        bottom: rect.bottom,
    };
    c.draw_text(
        label,
        text_rect,
        11.5,
        DWRITE_FONT_WEIGHT_NORMAL,
        if enabled { fg } else { C_TEXT_MUTED },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
}

// ============================================================================
// Tab 1 — Play (Studio Command Deck + Crash Triage + Readiness Tiles + Presets)
// ============================================================================

fn draw_play_tab(c: &Canvas<'_>, state: &UiState) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;
    let specs = &state.specs;

    // 1. Architectural Hero Command Deck (`y = 38..216`, height `178px`)
    let hero_rect = mr(l, SIDEBAR_W, TITLEBAR_H, LOGICAL_W - SIDEBAR_W, 178.0);
    c.fill_rect(hero_rect, C_HERO);
    c.draw_obsidian_radial_backdrop(hero_rect);
    c.hline(SIDEBAR_W, 216.0, LOGICAL_W - SIDEBAR_W, C_BORDER);

    // Eyebrow with slanted Solar Gold architectural bar
    let eyebrow = if is_ar {
        state
            .recommendation
            .verified_profile_ar
            .as_deref()
            .unwrap_or("محرك LIVINGPRISM v2.4.1")
    } else {
        state
            .recommendation
            .verified_profile_en
            .as_deref()
            .unwrap_or("LIVINGPRISM v2.4.1")
    };
    let eb_box = mr(l, 244.0, 54.0, 7.0, 10.0);
    let eb_pts = match l {
        Lang::En => [
            (eb_box.left + 3.0, eb_box.top),
            (eb_box.right, eb_box.top),
            (eb_box.right - 3.0, eb_box.bottom),
            (eb_box.left, eb_box.bottom),
        ],
        Lang::Ar => [
            (eb_box.left, eb_box.top),
            (eb_box.right - 3.0, eb_box.top),
            (eb_box.right, eb_box.bottom),
            (eb_box.left + 3.0, eb_box.bottom),
        ],
    };
    c.fill_quad(eb_pts, C_GOLD);
    c.draw_text(
        eyebrow,
        mr(l, 257.0, 50.0, 466.0, 18.0),
        10.2,
        DWRITE_FONT_WEIGHT_BOLD,
        C_GOLD,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );

    // Hero Display Title (`28pt Bold`)
    c.draw_text(
        if is_ar {
            "محرك LivingPrism"
        } else {
            "LivingPrism Engine"
        },
        mr(l, 244.0, 70.0, 480.0, 38.0),
        28.0,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );

    // Sleek non-intrusive Update Banner / Card (shown ONLY when a newer GitHub release is available or active)
    draw_play_update_card(c, state);

    // Crisp single-line system signature
    let vram_gb = (specs.gpu.vram_mb + 512) / 1024;
    let ram_gb = (specs.ram_total_mb + 512) / 1024;
    let short_gpu = compact_gpu_name(&specs.gpu.name);
    let short_cpu = compact_cpu_short(&specs.cpu.brand);
    let meta = if is_ar {
        format!(
            "\u{2066}{short_gpu}\u{2069} ({vram_gb} غيغابايت) \u{200F}·\u{200F} \u{2066}{short_cpu}\u{2069} \u{200F}·\u{200F} {ram_gb} غيغابايت رام \u{200F}·\u{200F} \u{2066}{}p {}Hz\u{2069}",
            specs.display.height, specs.display.refresh_hz
        )
    } else {
        format!(
            "{short_gpu} ({vram_gb} GB) · {short_cpu} · {ram_gb} GB RAM · {}p {}Hz",
            specs.display.height, specs.display.refresh_hz
        )
    };
    c.draw_text(
        &meta,
        mr(l, 244.0, 111.0, 620.0, 19.0),
        11.2,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        !is_ar,
    );

    // Conditional non-blocking advisory line (`y = 132..149`) when GPU unsupported, low pagefile, low disk, or NVIDIA DXCache bloat
    if !specs.gpu.arch.is_supported() {
        c.dot(248.0, 140.0, C_DOT_ERR);
        let msg = if is_ar {
            "هذه البطاقة لا تدعم DXR 1.1 العتادي المطلوب للتشغيل"
        } else {
            "GPU lacks required hardware DXR 1.1 support"
        };
        c.draw_text(
            msg,
            mr(l, 260.0, 131.0, 600.0, 18.0),
            10.2,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            C_DOT_ERR,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    } else if let Some(pf_warn) = state.mem_commit.advisory_banner(specs.gpu.vram_mb, is_ar) {
        c.dot(248.0, 140.0, C_DOT_WARN);
        c.draw_text(
            &pf_warn,
            mr(l, 260.0, 131.0, 770.0, 18.0),
            10.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            C_GOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    } else if specs.disk.low_space_warning {
        c.dot(248.0, 140.0, C_DOT_WARN);
        let free_gb = specs.disk.free_mb as f64 / 1024.0;
        let msg = if is_ar {
            format!("{free_gb:.1} غيغابايت متاحة — يُنصح بإبقاء 10+ غيغابايت لكاش الشيدرات")
        } else {
            format!("{free_gb:.1} GB free — keep 10+ GB free for shader cache")
        };
        c.draw_text(
            &msg,
            mr(l, 260.0, 131.0, 600.0, 18.0),
            10.2,
            DWRITE_FONT_WEIGHT_NORMAL,
            C_GOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    } else if specs.gpu.vendor == GpuVendor::Nvidia
        && state.health.nvidia_dxcache.needs_rotation()
        && let Some(dx_warn) = state.health.nvidia_dxcache.summary_line(is_ar)
    {
        c.dot(248.0, 140.0, C_DOT_WARN);
        c.draw_text(
            &dx_warn,
            mr(l, 260.0, 131.0, 770.0, 18.0),
            10.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            C_GOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    }

    // Launch readiness line (`y = 154..172`)
    let ready = state.health.can_launch();
    c.dot(248.0, 163.0, if ready { C_DOT_OK } else { C_DOT_ERR });
    let ready_txt = if state.game_running {
        if is_ar {
            "اللعبة قيد التشغيل"
        } else {
            "Game running"
        }
    } else if ready {
        if is_ar {
            "جاهز للتشغيل · جميع الملفات متحققة"
        } else {
            "Ready to launch · Runtime & game files verified"
        }
    } else if !state.health.has_engine {
        if is_ar {
            "ملفات المحرك مفقودة — راجع تبويب المحرك وحول"
        } else {
            "Engine missing — check Runtime & About"
        }
    } else if is_ar {
        "حدد مجلد اللعبة في تبويب المودات للتشغيل"
    } else {
        "Configure game folder in Mods & Arabic to launch"
    };
    c.draw_text(
        ready_txt,
        mr(l, 260.0, 154.0, 408.0, 18.0),
        10.8,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        if ready { C_TEXT_LABEL } else { C_DOT_ERR },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );

    // Contextual helper strip (`y = 178..204`)
    let missing_rt = state
        .health
        .missing_required_runtimes(state.specs.gpu.vendor);
    if let DownloadState::Running {
        stage_en,
        stage_ar,
        downloaded_bytes,
        total_bytes,
    } = &state.download
    {
        let stage = if is_ar { stage_ar } else { stage_en };
        let ratio = match total_bytes {
            Some(tot) if *tot > 0 => (*downloaded_bytes as f32 / *tot as f32).clamp(0.05, 1.0),
            _ => 0.35,
        };
        c.draw_text(
            stage,
            mr(l, 244.0, 177.0, 314.0, 15.0),
            9.6,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            C_GOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
        c.fill_rect(mr(l, 244.0, 196.0, 314.0, 5.0), C_BG);
        c.fill_rect(mr(l, 244.0, 196.0, 314.0 * ratio, 5.0), C_GOLD);
        c.flat_button(
            mr(l, 566.0, 178.0, 94.0, 26.0),
            if is_ar { "إلغاء" } else { "Cancel" },
            flat(C_DANGER_BG, C_DANGER_BORDER, C_DOT_ERR),
            10.2,
            state.hovered == Some(ControlId::BtnCancelDownload),
            true,
        );
    } else if !missing_rt.is_empty() {
        c.flat_button(
            mr(l, 244.0, 178.0, 176.0, 26.0),
            if is_ar {
                "تجهيز المكتبات تلقائياً"
            } else {
                "Setup Runtimes"
            },
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
            10.2,
            state.hovered == Some(ControlId::BtnSetupMissingRuntimes),
            !state.game_running && !state.is_updating(),
        );
        let tags = missing_rt.join(" · ");
        let miss_txt = if is_ar {
            format!("ناقص: {tags}")
        } else {
            format!("Missing: {tags}")
        };
        c.draw_text(
            &miss_txt,
            mr(l, 428.0, 181.0, 236.0, 20.0),
            10.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            C_GOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    } else if state.needs_nvidia_heap_banner() {
        c.flat_button(
            mr(l, 244.0, 178.0, 194.0, 26.0),
            if is_ar {
                "رفع ذاكرة الشيدر (2048 MB)"
            } else {
                "Fix NVIDIA Heap (2048 MB)"
            },
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
            10.0,
            state.hovered == Some(ControlId::BtnFixNvidiaHeap),
            !state.game_running && !state.nv_heap_launch_pending && !state.is_updating(),
        );
        let warn_txt = if let Some(cap_mb) = nvidia_resident_cap_fallback_mb(
            state.specs.gpu.vendor,
            state.nv_shader_heap_mb,
            state.specs.gpu.vram_mb,
        ) {
            match state.nv_shader_heap_mb {
                Some(mb) => {
                    if is_ar {
                        format!("ذاكرة {mb} MB · حد {cap_mb} MB تلقائي")
                    } else {
                        format!("{mb} MB heap · Auto {cap_mb} MB cap active")
                    }
                }
                None => {
                    if is_ar {
                        format!("ذاكرة 512 MB · حد {cap_mb} MB تلقائي")
                    } else {
                        format!("512 MB default · Auto {cap_mb} MB cap active")
                    }
                }
            }
        } else if let Some(mb) = state.nv_shader_heap_mb {
            if is_ar {
                format!("ذاكرة {mb} MB — ارفعها إلى 2048 MB")
            } else {
                format!("{mb} MB heap — raise to 2048 MB")
            }
        } else if is_ar {
            "512 MB الافتراضي يسبب كراش".to_string()
        } else {
            "512 MB default causes crashes".to_string()
        };
        c.draw_text(
            &warn_txt,
            mr(l, 446.0, 181.0, 220.0, 20.0),
            9.8,
            DWRITE_FONT_WEIGHT_NORMAL,
            C_GOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    } else if state.active_save.is_none()
        && let Some(top_ext) = state.external_saves.first()
    {
        c.dot(248.0, 190.0, C_GOLD);
        let hint = if is_ar {
            format!(
                "تم رصد تخزينة خارجية ({}) — استوردها من المودات والتعريب",
                top_ext.source_label
            )
        } else {
            format!(
                "External save detected ({}) — import in Mods & Arabic",
                top_ext.source_label
            )
        };
        c.draw_text(
            &hint,
            mr(l, 260.0, 180.0, 405.0, 20.0),
            10.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            C_GOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    }

    // Architectural Console Profile Segmented Control (Series X | Series S) (`674..840`, `156..202`)
    let seg_outer = mr(l, 674.0, 156.0, 166.0, 46.0);
    c.draw_chamfered_panel(
        seg_outer,
        6.0,
        ChamferCorners::TOP_RIGHT,
        C_BG,
        C_BORDER_STRONG,
        1.0,
        false,
    );
    for (prof, cid, x) in [
        (ConsoleProfile::SeriesX, ControlId::BtnProfileSeriesX, 677.0f32),
        (ConsoleProfile::SeriesS, ControlId::BtnProfileSeriesS, 758.0f32),
    ] {
        let r = mr(l, x, 159.0, 79.0, 40.0);
        let active = state.console_profile == prof;
        let hovered = !state.game_running
            && !state.nv_heap_launch_pending
            && !state.is_updating()
            && state.hovered == Some(cid);
        if active {
            c.fill_chamfered_rect(r, 4.0, ChamferCorners::TOP_RIGHT, C_ACTIVE_BG);
            c.stroke_chamfered_rect(r, 4.0, ChamferCorners::TOP_RIGHT, C_GOLD, 1.0);
        } else if hovered {
            c.fill_rect(r, C_HOVER);
        }
        c.draw_text(
            prof.label(),
            r,
            11.4,
            if active {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            },
            if active { C_TEXT } else { C_TEXT_SEC },
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            true,
        );
    }

    // Elevated 45°-Chamfered Primary PLAY CTA Button (`852..1044`, `152..204`)
    let play_rect = mr(l, 852.0, 152.0, 192.0, 52.0);
    let busy = state.is_downloading()
        || state.is_updating()
        || state.cache_pruning
        || state.dxcache_repairing
        || state.nv_heap_launch_pending;
    let can_play = !state.game_running && !busy && ready;
    let cta_visual = if state.game_running {
        PlayCtaVisual::Running
    } else if busy {
        PlayCtaVisual::Busy
    } else if ready {
        PlayCtaVisual::Ready
    } else {
        PlayCtaVisual::NeedsSetup
    };
    let (play_lbl, play_sub) = match cta_visual {
        PlayCtaVisual::Ready => (
            if is_ar { "تشغيل" } else { "PLAY" },
            if is_ar {
                match state.console_profile {
                    ConsoleProfile::SeriesX => "جاهز · Series X",
                    ConsoleProfile::SeriesS => "جاهز · Series S",
                }
            } else {
                match state.console_profile {
                    ConsoleProfile::SeriesX => "Ready · Series X",
                    ConsoleProfile::SeriesS => "Ready · Series S",
                }
            },
        ),
        PlayCtaVisual::Running => (
            if is_ar { "قيد التشغيل" } else { "RUNNING" },
            if is_ar { "الجلسة نشطة" } else { "Session active" },
        ),
        PlayCtaVisual::Busy => (
            if is_ar { "جارٍ التجهيز" } else { "PREPARING" },
            if is_ar { "يرجى الانتظار" } else { "Please wait" },
        ),
        PlayCtaVisual::NeedsSetup => (
            if is_ar { "تشغيل" } else { "PLAY" },
            if is_ar { "يلزم تحديد اللعبة" } else { "Setup required" },
        ),
    };
    c.draw_play_cta_button(
        play_rect,
        play_lbl,
        play_sub,
        cta_visual,
        can_play && state.hovered == Some(ControlId::BtnPlay),
    );

    // 2. Actionable Last-Session / Crash Triage Strip (`y = 226..264`, height `38px`)
    draw_play_crash_triage_strip(c, state);

    // 3. Hardware & System Readiness Telemetry Strip (4 compact chamfered tiles, `y = 274..346`)
    draw_play_readiness_tiles(c, state);

    // 4. Performance Preset Section (`y = 356..466`)
    c.draw_section_kicker(
        244.0,
        360.0,
        320.0,
        20.0,
        if is_ar {
            "ملف الأداء"
        } else {
            "PERFORMANCE PRESET"
        },
        C_GOLD,
    );
    c.flat_button(
        mr(l, 924.0, 356.0, 120.0, 28.0),
        if is_ar { "تطبيق" } else { "Apply" },
        flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
        11.2,
        state.hovered == Some(ControlId::BtnApplySmart),
        true,
    );

    let presets = [
        (Preset::MaxFps, ControlId::BtnPresetMaxFps, 244.0f32),
        (Preset::Balanced, ControlId::BtnPresetBalanced, 515.0f32),
        (Preset::UltraRr, ControlId::BtnPresetUltraRr, 786.0f32),
    ];
    for (preset, cid, x) in presets {
        let rect = mr(l, x, 392.0, 258.0, 74.0);
        let selected = state.preset == preset;
        let hovered = state.hovered == Some(cid);
        if selected {
            c.fill_chamfered_linear_gradient(
                rect,
                10.0,
                ChamferCorners::TOP_RIGHT,
                (rect.left, rect.top),
                (rect.left, rect.bottom),
                &[(0.0, rgba(40, 34, 22, 1.0)), (1.0, rgba(24, 22, 19, 1.0))],
            );
            c.stroke_chamfered_rect(rect, 10.0, ChamferCorners::TOP_RIGHT, C_GOLD, 1.4);
            // Crisp top accent bar on selected preset
            c.fill_rect(mr(l, x + 1.0, 392.0, 56.0, 2.5), C_GOLD);
        } else {
            let bg = if hovered { C_HOVER } else { C_PANEL };
            let border = if hovered { C_BORDER_STRONG } else { C_BORDER };
            c.draw_chamfered_panel(
                rect,
                10.0,
                ChamferCorners::TOP_RIGHT,
                bg,
                border,
                1.0,
                true,
            );
        }

        let title = preset_editorial_title(preset, is_ar);
        c.draw_text(
            title,
            mr(l, x + 16.0, 404.0, 134.0, 20.0),
            13.2,
            DWRITE_FONT_WEIGHT_BOLD,
            C_TEXT,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );

        if preset == Preset::Balanced {
            c.draw_status_badge(
                mr(l, x + 152.0, 405.0, 88.0, 18.0),
                if is_ar { "موصى به" } else { "RECOMMENDED" },
                C_GOLD,
                C_WARN_SOFT,
                rgba(229, 169, 60, 0.45),
                8.4,
                false,
            );
        }

        let spec_line = preset_factual_summary(specs, preset, &state.amdnr, is_ar);
        c.draw_text(
            &spec_line,
            mr(l, x + 16.0, 432.0, 226.0, 22.0),
            10.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            if selected { C_TEXT_LABEL } else { C_TEXT_SEC },
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    }

    // 5. Compact Runtime & Addons Summary (`y = 478..646`)
    c.draw_section_kicker(
        244.0,
        478.0,
        320.0,
        18.0,
        if is_ar {
            "ملخص التشغيل"
        } else {
            "RUNTIME SUMMARY"
        },
        C_CYAN,
    );

    let table_rect = mr(l, 244.0, 502.0, 800.0, 144.0);
    c.draw_chamfered_panel(
        table_rect,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );

    let ws_tag = state.health.workspace_mode.label(is_ar);
    let eng_val = if state.health.has_engine {
        match (
            state.health.play_log.last_fps.or(state.last_triage.last_fps),
            state
                .health
                .play_log
                .last_vram_used_mb
                .or(state.last_triage.last_vram_used_mb),
        ) {
            (Some(fps), Some(vram)) => {
                let vgb = vram as f32 / 1024.0;
                if is_ar {
                    format!("جاهز ({ws_tag})  ·  آخر جلسة {fps:.0} إطار/ث  ·  {vgb:.1} غيغابايت")
                } else {
                    format!("Ready ({ws_tag})  ·  Last {fps:.0} FPS / {vgb:.1} GB VRAM")
                }
            }
            _ => {
                if is_ar {
                    format!("جاهز · {ws_tag}")
                } else {
                    format!("Ready · {ws_tag}")
                }
            }
        }
    } else if is_ar {
        "غير مثبّت".to_string()
    } else {
        "Not installed".to_string()
    };

    let rr_base = state
        .gfx
        .ray_reconstruction
        .label(specs, &state.amdnr, is_ar);
    let rr_val = if specs.gpu.vendor == GpuVendor::Amd && state.amdnr.has_mochi_dll_only {
        if is_ar {
            format!("\u{2066}{rr_base}\u{2069} \u{200F}·\u{200F} ملفات Mochi ناقصة (مفقود \u{2066}dlssnr-amd\\\u{200E}\u{2069})")
        } else {
            format!("{rr_base} · Mochi incomplete (missing dlssnr-amd\\)")
        }
    } else if specs.gpu.vendor == GpuVendor::Amd && state.amdnr.has_dani_partial {
        if is_ar {
            format!("\u{2066}{rr_base}\u{2069} \u{200F}·\u{200F} ملفات Dani-RR ناقصة")
        } else {
            format!("{rr_base} · Dani-RR incomplete")
        }
    } else {
        rr_base.to_string()
    };

    let lv_s = match state.addons.living_vice {
        AddonState::Enabled => {
            if is_ar { "مفعّل" } else { "ON" }
        }
        AddonState::Disabled => {
            if is_ar { "معطّل" } else { "OFF" }
        }
        AddonState::NotInstalled => {
            if is_ar { "غير متوفر" } else { "N/A" }
        }
    };
    let av_s = if !state.addons.arabic_vice_installed {
        if is_ar { "غير متوفر" } else { "N/A" }.to_string()
    } else if state.addons.arabic_vice_enabled {
        if is_ar {
            format!("مفعّل ({})", state.addons.arabic_vice_font)
        } else {
            format!("ON ({})", state.addons.arabic_vice_font)
        }
    } else if is_ar {
        "معطّل".to_string()
    } else {
        "OFF".to_string()
    };
    let pack_s = if state.addons.arabic_pack.present {
        if state.addons.arabic_pack.version >= 2 {
            if is_ar { " \u{200F}·\u{200F} \u{2066}AVPK v2\u{2069}" } else { " · AVPK v2" }
        } else if is_ar {
            " \u{200F}·\u{200F} \u{2066}AVPK v1\u{2069}"
        } else {
            " · AVPK v1"
        }
    } else {
        ""
    };
    let addons_val = if is_ar {
        format!(
            "\u{2066}LivingVice\u{2069}: {lv_s} \u{200F}·\u{200F} \u{2066}ArabicVice\u{2069}: {av_s}{pack_s}"
        )
    } else {
        format!("LivingVice {lv_s} · ArabicVice {av_s}{pack_s}")
    };

    let gd_val = state
        .health
        .game_dir
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| {
            if is_ar {
                "غير محدد".to_string()
            } else {
                "Not set".to_string()
            }
        });

    draw_summary_row(
        c,
        502.0,
        if is_ar { "المحرك" } else { "Engine" },
        &eng_val,
        Some(if state.health.has_engine {
            C_DOT_OK
        } else {
            C_DOT_ERR
        }),
        false,
    );
    c.hline(244.0, 538.0, 800.0, C_BORDER);

    draw_summary_row(
        c,
        538.0,
        if is_ar {
            "تنقية تتبع الأشعة"
        } else {
            "Ray Reconstruction"
        },
        &rr_val,
        Some(if state.amdnr.is_installed() {
            if !state.amdnr.dxgi_spoofing_safe {
                C_DOT_ERR
            } else if state.amdnr.has_incomplete_components() {
                C_DOT_WARN
            } else {
                C_DOT_OK
            }
        } else if state.amdnr.has_incomplete_components() {
            C_DOT_WARN
        } else {
            C_DOT_OFF
        }),
        state.amdnr.is_installed() && !(is_ar && state.amdnr.has_incomplete_components()),
    );
    c.hline(244.0, 574.0, 800.0, C_BORDER);

    draw_summary_row(
        c,
        574.0,
        if is_ar { "الإضافات" } else { "Addons" },
        &addons_val,
        None,
        !is_ar,
    );
    c.hline(244.0, 610.0, 800.0, C_BORDER);

    draw_summary_row(
        c,
        610.0,
        if is_ar { "مجلد اللعبة" } else { "Game Folder" },
        &gd_val,
        Some(if state.health.game_dir_valid {
            C_DOT_OK
        } else {
            C_DOT_ERR
        }),
        state.health.game_dir.is_some(),
    );
}

fn draw_play_crash_triage_strip(c: &Canvas<'_>, state: &UiState) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;
    let strip = mr(l, 244.0, 226.0, 800.0, 38.0);
    let show_incident = state.last_triage.is_incident() && !state.crash_banner_dismissed;

    if show_incident {
        let is_crit = state.last_triage.severity == CrashSeverity::Critical;
        let (bg, border, accent, badge_bg) = if is_crit {
            (rgba(36, 20, 23, 1.0), C_DANGER_BORDER, C_DOT_ERR, C_ERR_SOFT)
        } else {
            (rgba(34, 28, 18, 1.0), C_GOLD, C_GOLD, C_WARN_SOFT)
        };
        c.draw_chamfered_panel(strip, 8.0, ChamferCorners::TOP_RIGHT, bg, border, 1.0, true);
        c.fill_rect(mr(l, 244.0, 226.0, 3.0, 38.0), accent);

        c.draw_status_badge(
            mr(l, 256.0, 235.0, 88.0, 20.0),
            state.last_triage.badge_label(is_ar),
            accent,
            badge_bg,
            border,
            8.8,
            !is_ar,
        );
        let headline = state.last_triage.headline(is_ar);
        c.draw_text(
            &headline,
            mr(l, 354.0, 227.0, 434.0, 36.0),
            10.2,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            C_TEXT,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
        c.flat_button(
            mr(l, 796.0, 233.0, 142.0, 24.0),
            if is_ar {
                "فتح التقرير / اللوق"
            } else {
                "Open Crash Report"
            },
            flat(
                if is_crit { C_DANGER_BG } else { C_GOLD_SUBTLE_BG },
                border,
                accent,
            ),
            9.8,
            state.hovered == Some(ControlId::BtnOpenCrashReport),
            true,
        );
        c.flat_button(
            mr(l, 946.0, 233.0, 88.0, 24.0),
            if is_ar { "إخفاء" } else { "Dismiss" },
            flat(C_PANEL, C_BORDER, C_TEXT_SEC),
            9.8,
            state.hovered == Some(ControlId::BtnDismissCrashBanner),
            true,
        );
    } else {
        // Calm obsidian-emerald ready/clean status bar (never noisy!)
        let is_clean = state.last_triage.severity == CrashSeverity::Clean;
        let accent = if is_clean { C_DOT_OK } else { C_CYAN };
        let badge_bg = if is_clean { C_OK_SOFT } else { C_CYAN_SOFT };
        let badge_border = if is_clean {
            C_OK_BORDER
        } else {
            rgba(90, 212, 216, 0.38)
        };
        c.draw_chamfered_panel(
            strip,
            8.0,
            ChamferCorners::TOP_RIGHT,
            rgba(18, 22, 26, 1.0),
            rgba(36, 48, 46, 1.0),
            1.0,
            true,
        );
        c.fill_rect(mr(l, 244.0, 226.0, 3.0, 38.0), accent);
        c.draw_status_badge(
            mr(l, 256.0, 235.0, 72.0, 20.0),
            if state.crash_banner_dismissed {
                if is_ar { "جاهز" } else { "READY" }
            } else {
                state.last_triage.badge_label(is_ar)
            },
            accent,
            badge_bg,
            badge_border,
            8.8,
            !is_ar,
        );
        let headline = if state.crash_banner_dismissed {
            if is_ar {
                "جاهز للتشغيل · يمكنك مراجعة سجل المحرك الكامل من تبويب المحرك وحول"
            } else {
                "Ready to launch · Full session logs remain available in Runtime & About"
            }
            .to_string()
        } else {
            state.last_triage.headline(is_ar)
        };
        c.draw_text(
            &headline,
            mr(l, 338.0, 227.0, 530.0, 36.0),
            10.2,
            DWRITE_FONT_WEIGHT_NORMAL,
            C_TEXT_LABEL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
        let right_meta = if is_ar {
            format!(
                "\u{2066}{}\u{2069} شيدر \u{200F}·\u{200F} {}",
                state.health.shader_count,
                state.health.workspace_mode.label(true)
            )
        } else {
            format!(
                "{} shaders · {}",
                state.health.shader_count,
                state.health.workspace_mode.label(false)
            )
        };
        c.draw_text(
            &right_meta,
            mr(l, 872.0, 227.0, 158.0, 36.0),
            9.6,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            C_TEXT_MUTED,
            if is_ar {
                DWRITE_TEXT_ALIGNMENT_LEADING
            } else {
                DWRITE_TEXT_ALIGNMENT_TRAILING
            },
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            !is_ar,
        );
    }
}

fn draw_play_readiness_tiles(c: &Canvas<'_>, state: &UiState) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;
    let specs = &state.specs;
    let y = 274.0;
    let h = 72.0;
    let w = 191.0;

    // Tile 1: GPU & VRAM Tier
    let vram_gb = (specs.gpu.vram_mb + 512) / 1024;
    let tier_lbl = if !specs.gpu.arch.is_supported() {
        if is_ar { "غير مدعوم" } else { "Unsupported" }
    } else if specs.gpu.vram_mb >= 14_000 {
        if is_ar { "فئة ألترا" } else { "Ultra Tier" }
    } else if specs.gpu.vram_mb >= 10_000 {
        if is_ar { "فئة عالية" } else { "High Tier" }
    } else {
        if is_ar { "فئة متوازنة" } else { "Balanced Tier" }
    };
    let t1_val = compact_gpu_name(&specs.gpu.name);
    let t1_sub = if is_ar {
        format!(
            "\u{202A}{vram_gb} GB\u{202C} \u{200F}·\u{200F} \u{202A}{}\u{202C} \u{200F}·\u{200F} {tier_lbl}",
            specs.gpu.arch.badge_label()
        )
    } else {
        format!("{vram_gb} GB · {} · {tier_lbl}", specs.gpu.arch.badge_label())
    };
    let t1_dot = if specs.gpu.arch.is_supported() {
        C_DOT_OK
    } else {
        C_DOT_ERR
    };
    draw_telemetry_tile(
        c,
        244.0,
        y,
        w,
        h,
        if is_ar { "البطاقة والذاكرة" } else { "GPU & VRAM TIER" },
        &t1_val,
        &t1_sub,
        t1_dot,
        true,
        !is_ar,
    );

    // Tile 2: Pagefile / Commit Headroom
    let commit_gb = state.mem_commit.commit_limit_mb as f64 / 1024.0;
    let need_gb = crate::hardware::recommended_commit_limit_mb(specs.gpu.vram_mb) as f64 / 1024.0;
    let pf_low = state.health.pagefile_advisory.is_some() || state.mem_commit.low_pagefile_warning;
    let (t2_val, t2_sub, t2_dot) = if state.mem_commit.commit_limit_mb == 0 {
        (
            if is_ar { "تلقائي" } else { "System-Managed" }.to_string(),
            if is_ar { "فحص الذاكرة الافتراضية" } else { "Virtual memory preflight" }.to_string(),
            C_DOT_OFF,
        )
    } else if pf_low {
        (
            if is_ar {
                format!("\u{2066}{commit_gb:.1} GB\u{2069} منخفض")
            } else {
                format!("{commit_gb:.1} GB Commit")
            },
            if is_ar {
                format!("الموصى به فوق \u{2066}{need_gb:.0} GB\u{2069}")
            } else {
                format!("Rec ≥ {need_gb:.0} GB · Advisory")
            },
            C_DOT_WARN,
        )
    } else {
        (
            if is_ar {
                format!("\u{2066}{commit_gb:.1} GB\u{2069} متاحة")
            } else {
                format!("{commit_gb:.1} GB Commit")
            },
            if is_ar {
                format!("سليم (فوق \u{2066}{need_gb:.0} GB\u{2069})")
            } else {
                format!("Headroom OK (≥ {need_gb:.0} GB)")
            },
            C_DOT_OK,
        )
    };
    draw_telemetry_tile(
        c,
        447.0,
        y,
        w,
        h,
        if is_ar {
            "الذاكرة الافتراضية"
        } else {
            "PAGEFILE HEADROOM"
        },
        &t2_val,
        &t2_sub,
        t2_dot,
        !is_ar,
        !is_ar,
    );

    // Tile 3: NVIDIA DXCache Health (NVIDIA-only) or calm Shader Cache status on AMD/Intel
    let (t3_kicker, t3_val, t3_sub, t3_dot, t3_val_ltr) = if specs.gpu.vendor == GpuVendor::Nvidia {
        let dx = state.health.nvidia_dxcache;
        let cap_gb = dx.threshold_gb();
        let sz = format_gb_short(if dx.needs_rotation() {
            dx.largest_active_bytes
        } else {
            dx.active_bytes
        });
        if dx.needs_rotation() {
            (
                if is_ar { "كاش NVIDIA DXCache" } else { "NVIDIA DXCACHE" },
                format!("{sz} > {cap_gb} GB"),
                if is_ar {
                    "يُنصح بالتدوير من المحرك"
                } else {
                    "Oversized · Repair in Runtime"
                }
                .to_string(),
                C_DOT_WARN,
                true,
            )
        } else {
            (
                if is_ar { "كاش NVIDIA DXCache" } else { "NVIDIA DXCACHE" },
                format!("{sz} / {cap_gb} GB"),
                if is_ar {
                    "سليم ضمن الحد الآمن"
                } else {
                    "Clean · Auto-cap healthy"
                }
                .to_string(),
                C_DOT_OK,
                true,
            )
        }
    } else {
        let cap = state.tweaks.shader_cache_cap;
        let over = state.cache_stats.exceeds_cap(cap);
        let sz = format_gb_short(state.cache_stats.total_bytes);
        let cap_lbl = cap.label(is_ar);
        (
            if is_ar { "كاش الشيدرز" } else { "SHADER CACHE" },
            if is_ar {
                format!("\u{2066}{sz}\u{2069} · سليم")
            } else {
                format!("{sz} · Healthy")
            },
            if is_ar {
                format!("الحد التلقائي: {cap_lbl}")
            } else {
                format!("Auto-Cap: {cap_lbl} · Protected")
            },
            if over { C_DOT_WARN } else { C_DOT_OK },
            !is_ar,
        )
    };
    draw_telemetry_tile(
        c,
        650.0,
        y,
        w,
        h,
        t3_kicker,
        &t3_val,
        &t3_sub,
        t3_dot,
        t3_val_ltr,
        false,
    );

    // Tile 4: Active Graphics Pipeline (Upscaler / FG / RR / Low Latency)
    let up_lbl = state.gfx.upscaler.label(is_ar);
    let fg_lbl = match state.gfx.frame_generation {
        crate::graphics::FrameGenChoice::Off => {
            if is_ar { "بدون FG" } else { "FG Off" }
        }
        crate::graphics::FrameGenChoice::X2 => "FG 2x",
        crate::graphics::FrameGenChoice::X3 => "FG 3x",
        crate::graphics::FrameGenChoice::X4 => "FG 4x",
    };
    let t4_val = format!("{up_lbl} · {fg_lbl}");
    let q_lbl = state.gfx.upscaler_quality.label(is_ar);
    let extra_tag = match state.gfx.ray_reconstruction {
        crate::graphics::RayReconChoice::FsrRr121 => "FSR-RR",
        crate::graphics::RayReconChoice::DaniRr09 => "Dani-RR",
        crate::graphics::RayReconChoice::DlssRr => "DLSS-RR",
        crate::graphics::RayReconChoice::Off => {
            if specs.gpu.vendor == GpuVendor::Amd && state.amdnr.is_installed() {
                "Mochi"
            } else if !matches!(state.gfx.low_latency, crate::graphics::LowLatencyChoice::Off) {
                state.gfx.low_latency.label(is_ar)
            } else {
                state.gfx.resolution.label(is_ar)
            }
        }
    };
    let t4_sub = if is_ar {
        let extra_has_ar = extra_tag
            .chars()
            .any(|ch| ('\u{0600}'..='\u{06FF}').contains(&ch));
        if extra_has_ar {
            format!("{q_lbl} \u{200F}·\u{200F} {extra_tag}")
        } else {
            format!("{q_lbl} \u{200F}·\u{200F} \u{202A}{extra_tag}\u{202C}")
        }
    } else {
        format!("{q_lbl} · {extra_tag}")
    };
    let t4_dot = if !matches!(
        state.gfx.ray_reconstruction,
        crate::graphics::RayReconChoice::Off
    ) {
        C_GOLD
    } else if !matches!(
        state.gfx.frame_generation,
        crate::graphics::FrameGenChoice::Off
    ) {
        C_CYAN
    } else {
        C_DOT_OK
    };
    draw_telemetry_tile(
        c,
        853.0,
        y,
        w,
        h,
        if is_ar { "مسار الرسوميات" } else { "ACTIVE PIPELINE" },
        &t4_val,
        &t4_sub,
        t4_dot,
        !is_ar,
        !is_ar,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_telemetry_tile(
    c: &Canvas<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    kicker: &str,
    value: &str,
    sub: &str,
    dot_color: D2D1_COLOR_F,
    force_val_ltr: bool,
    force_sub_ltr: bool,
) {
    let l = c.lang;
    let is_ar = l == Lang::Ar;
    let rect = mr(l, x, y, w, h);
    c.draw_chamfered_panel(
        rect,
        8.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );
    c.dot(x + 15.0, y + 16.0, dot_color);
    c.draw_text(
        kicker,
        mr(l, x + 24.0, y + 8.0, w - 34.0, 15.0),
        8.6,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT_MUTED,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let val_align = if is_ar && force_val_ltr {
        DWRITE_TEXT_ALIGNMENT_TRAILING
    } else {
        DWRITE_TEXT_ALIGNMENT_LEADING
    };
    c.draw_text(
        value,
        mr(l, x + 12.0, y + 26.0, w - 24.0, 21.0),
        12.0,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT,
        val_align,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        force_val_ltr,
    );
    let sub_align = if is_ar && force_sub_ltr {
        DWRITE_TEXT_ALIGNMENT_TRAILING
    } else {
        DWRITE_TEXT_ALIGNMENT_LEADING
    };
    c.draw_text(
        sub,
        mr(l, x + 12.0, y + 48.0, w - 24.0, 16.0),
        9.4,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        sub_align,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        force_sub_ltr,
    );
}

fn format_update_progress_metrics(downloaded_bytes: u64, total_bytes: Option<u64>) -> String {
    match total_bytes {
        Some(tot) if tot > 1024 * 1024 => {
            let dl_mb = (downloaded_bytes as f64) / (1024.0 * 1024.0);
            let tot_mb = (tot as f64) / (1024.0 * 1024.0);
            let pct = ((downloaded_bytes as f64 / tot as f64) * 100.0).min(100.0);
            format!("{dl_mb:.1} / {tot_mb:.1} MB · {pct:.0}%")
        }
        Some(tot) if tot > 0 => {
            let pct = ((downloaded_bytes as f64 / tot as f64) * 100.0).min(100.0);
            format!("{pct:.0}%")
        }
        None if downloaded_bytes > 0 => {
            let dl_mb = (downloaded_bytes as f64) / (1024.0 * 1024.0);
            format!("{dl_mb:.1} MB")
        }
        _ => String::new(),
    }
}

fn draw_play_update_card(c: &Canvas<'_>, state: &UiState) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;
    match &state.update {
        UpdateUiState::Available(rel) | UpdateUiState::ApplyFailed { release: rel, .. } => {
            let is_failed = matches!(state.update, UpdateUiState::ApplyFailed { .. });
            let card = mr(l, 738.0, 46.0, 306.0, 68.0);
            c.draw_chamfered_panel(
                card,
                8.0,
                ChamferCorners::TOP_RIGHT,
                C_ACTIVE_BG,
                if is_failed { C_DANGER_BORDER } else { C_GOLD },
                1.0,
                true,
            );
            c.fill_rect(
                mr(l, 738.0, 46.0, 3.0, 68.0),
                if is_failed { C_DOT_ERR } else { C_GOLD },
            );

            let title = if is_failed {
                if is_ar {
                    format!("فشل التحديث (\u{2066}{}\u{2069})", rel.tag_name)
                } else {
                    format!("Update Failed ({})", rel.tag_name)
                }
            } else if is_ar {
                format!("تحديث متاح: \u{2066}{}\u{2069}", rel.tag_name)
            } else {
                format!("Update Available: {}", rel.tag_name)
            };
            c.draw_text(
                &title,
                mr(l, 750.0, 52.0, 224.0, 18.0),
                10.4,
                DWRITE_FONT_WEIGHT_BOLD,
                if is_failed { C_DOT_ERR } else { C_GOLD },
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                false,
            );

            let size_lbl = format_release_size_mb(rel.zip_size);
            if !size_lbl.is_empty() {
                c.draw_text(
                    &size_lbl,
                    mr(l, 976.0, 52.0, 58.0, 18.0),
                    9.6,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    C_TEXT_SEC,
                    if is_ar {
                        DWRITE_TEXT_ALIGNMENT_LEADING
                    } else {
                        DWRITE_TEXT_ALIGNMENT_TRAILING
                    },
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    false,
                    true,
                );
            }

            let can_upd = state.can_start_update();
            c.solid_gold_button(
                mr(l, 750.0, 80.0, 138.0, 26.0),
                if is_ar { "تحديث الآن" } else { "Update Now" },
                10.4,
                can_upd && state.hovered == Some(ControlId::BtnUpdateNow),
                can_upd,
            );
            c.flat_button(
                mr(l, 896.0, 80.0, 138.0, 26.0),
                if is_ar {
                    "تفاصيل التحديث"
                } else {
                    "Release Notes"
                },
                flat(C_PANEL, C_BORDER, C_TEXT),
                10.2,
                state.hovered == Some(ControlId::BtnUpdateReleaseNotes),
                true,
            );
        }
        UpdateUiState::Updating {
            stage_en,
            stage_ar,
            downloaded_bytes,
            total_bytes,
            ..
        } => {
            let card = mr(l, 738.0, 46.0, 306.0, 68.0);
            c.draw_chamfered_panel(
                card,
                8.0,
                ChamferCorners::TOP_RIGHT,
                C_ACTIVE_BG,
                C_GOLD,
                1.0,
                true,
            );
            c.fill_rect(mr(l, 738.0, 46.0, 3.0, 68.0), C_GOLD);

            let stage = if is_ar { stage_ar } else { stage_en };
            c.draw_text(
                stage,
                mr(l, 750.0, 50.0, 284.0, 16.0),
                9.6,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                C_GOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                false,
            );
            let metrics_txt = format_update_progress_metrics(*downloaded_bytes, *total_bytes);
            if !metrics_txt.is_empty() {
                c.draw_text(
                    &metrics_txt,
                    mr(l, 750.0, 68.0, 206.0, 16.0),
                    9.0,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    C_TEXT_SEC,
                    if is_ar {
                        DWRITE_TEXT_ALIGNMENT_TRAILING
                    } else {
                        DWRITE_TEXT_ALIGNMENT_LEADING
                    },
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    false,
                    true,
                );
            }
            let ratio = match total_bytes {
                Some(tot) if *tot > 0 => (*downloaded_bytes as f32 / *tot as f32).clamp(0.05, 1.0),
                _ => 0.35,
            };
            c.fill_rect(mr(l, 750.0, 91.0, 206.0, 5.0), C_BG);
            c.fill_rect(mr(l, 750.0, 91.0, 206.0 * ratio, 5.0), C_GOLD);
            c.flat_button(
                mr(l, 964.0, 80.0, 70.0, 26.0),
                if is_ar { "إلغاء" } else { "Cancel" },
                flat(C_DANGER_BG, C_DANGER_BORDER, C_DOT_ERR),
                9.8,
                state.hovered == Some(ControlId::BtnCancelUpdate),
                !state.is_update_committing(),
            );
        }
        _ => {}
    }
}

fn draw_summary_row(
    c: &Canvas<'_>,
    y: f32,
    label: &str,
    value: &str,
    dot_color: Option<D2D1_COLOR_F>,
    force_val_ltr: bool,
) {
    let l = c.lang;
    let is_ar = l == Lang::Ar;
    let h = 36.0;

    c.draw_text(
        label,
        mr(l, 260.0, y, 210.0, h),
        11.5,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );

    if let Some(col) = dot_color {
        c.dot(1024.0, y + h * 0.5, col);
    }

    let val_w = if dot_color.is_some() { 526.0 } else { 544.0 };
    let val_align = if is_ar && force_val_ltr {
        DWRITE_TEXT_ALIGNMENT_LEADING
    } else {
        DWRITE_TEXT_ALIGNMENT_TRAILING
    };
    c.draw_text(
        value,
        mr(l, 480.0, y, val_w, h),
        11.5,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        val_align,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        force_val_ltr,
    );
}

// ============================================================================
// Tab 2 — Graphics (Full AAA PC-Game Graphics Settings, Zero Emulator Jargon!)
// ============================================================================

fn draw_graphics_tab(c: &Canvas<'_>, state: &UiState) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;
    let specs = &state.specs;
    let rec_baseline = GraphicsSettings::recommended_baseline(specs, &state.amdnr);
    let diff_ids = state
        .gfx
        .diff_from_baseline(&rec_baseline, specs, &state.amdnr);
    let diff_count = diff_ids.len();

    c.draw_text(
        if is_ar { "الرسوميات" } else { "Graphics" },
        mr(l, 244.0, 54.0, 128.0, 34.0),
        20.0,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );

    // "Modified from Recommended" architectural diff counter badge pill
    let diff_pill_rect = mr(l, 376.0, 59.0, 228.0, 24.0);
    if diff_count == 0 {
        c.draw_status_badge(
            diff_pill_rect,
            if is_ar {
                "✓ مطابق للمقترح"
            } else {
                "✓ Matches Recommended"
            },
            C_DOT_OK,
            C_OK_SOFT,
            C_OK_BORDER,
            9.6,
            false,
        );
    } else {
        let diff_lbl = if is_ar {
            format!("{diff_count} إعداد معدّل عن المقترح")
        } else if diff_count == 1 {
            "1 modified from recommended".to_string()
        } else {
            format!("{diff_count} modified from recommended")
        };
        c.draw_status_badge(
            diff_pill_rect,
            &diff_lbl,
            C_GOLD,
            C_WARN_SOFT,
            rgba(229, 169, 60, 0.52),
            9.6,
            false,
        );
    }

    let has_rb = state.health.backup_count > 0 && !state.is_updating();
    let rb_txt = if is_ar {
        format!("تراجع ({})", state.health.backup_count)
    } else {
        format!("Rollback ({})", state.health.backup_count)
    };
    c.flat_button(
        mr(l, 758.0, 55.0, 124.0, 32.0),
        &rb_txt,
        flat(C_PANEL, C_BORDER, if has_rb { C_TEXT } else { C_TEXT_MUTED }),
        11.2,
        state.hovered == Some(ControlId::BtnGfxRollback),
        has_rb,
    );

    let apply_rect = mr(l, 890.0, 55.0, 154.0, 32.0);
    let apply_lbl = if is_ar {
        if state.gfx_dirty {
            "حفظ التغييرات •"
        } else {
            "حفظ التغييرات"
        }
    } else if state.gfx_dirty {
        "Apply Changes •"
    } else {
        "Apply Changes"
    };
    if state.gfx_dirty {
        c.solid_gold_button(
            apply_rect,
            apply_lbl,
            11.5,
            state.hovered == Some(ControlId::BtnGfxApply),
            true,
        );
    } else {
        c.flat_button(
            apply_rect,
            apply_lbl,
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
            11.5,
            state.hovered == Some(ControlId::BtnGfxApply),
            true,
        );
    }

    c.draw_text(
        if is_ar { "الإعداد" } else { "PRESET" },
        mr(l, 244.0, 100.0, 62.0, 32.0),
        10.2,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    for (preset, cid, x) in [
        (Preset::MaxFps, ControlId::BtnGfxPresetMaxFps, 314.0f32),
        (Preset::Balanced, ControlId::BtnGfxPresetBalanced, 432.0f32),
        (Preset::UltraRr, ControlId::BtnGfxPresetUltraRr, 550.0f32),
    ] {
        let active = state.preset == preset;
        let style = if active {
            flat(C_ACTIVE_BG, C_GOLD, C_TEXT)
        } else {
            flat(C_PANEL, C_BORDER, C_TEXT_SEC)
        };
        c.flat_button(
            mr(l, x, 100.0, 110.0, 32.0),
            preset_editorial_title(preset, is_ar),
            style,
            11.2,
            state.hovered == Some(cid),
            true,
        );
    }
    let rec_btn_style = if diff_count > 0 {
        flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
    } else {
        flat(C_PANEL, C_BORDER, C_TEXT_SEC)
    };
    c.flat_button(
        mr(l, 672.0, 100.0, 122.0, 32.0),
        if is_ar { "الموصى به" } else { "Recommended" },
        rec_btn_style,
        11.0,
        state.hovered == Some(ControlId::BtnGfxRecommended),
        true,
    );
    c.flat_button(
        mr(l, 894.0, 100.0, 150.0, 32.0),
        if is_ar {
            "إصدارات AMDNR ↗"
        } else {
            "AMDNR Releases ↗"
        },
        flat(C_PANEL, C_BORDER, C_TEXT_SEC),
        10.5,
        state.hovered == Some(ControlId::BtnGetAmdnr),
        true,
    );

    c.hline(244.0, 146.0, 800.0, C_BORDER);

    let clip_rect = mr(l, 240.0, GFX_VIEW_TOP, 808.0, GFX_VIEW_H);
    unsafe {
        c.rt.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_ALIASED);
    }

    let scroll = state.gfx_scroll;

    let sec1_hdr_y = GFX_VIEW_TOP + 2.0 - scroll;
    c.draw_section_kicker(
        244.0,
        sec1_hdr_y,
        360.0,
        18.0,
        if is_ar {
            "العرض والأداء"
        } else {
            "DISPLAY & PERFORMANCE"
        },
        C_GOLD,
    );
    draw_graphics_grid(
        c,
        state,
        &rec_baseline,
        &GraphicsSettingId::DISPLAY_PERF,
        GFX_VIEW_TOP + 24.0 - scroll,
    );

    let enh_hdr_y = GFX_VIEW_TOP + 204.0 - scroll;
    c.draw_section_kicker(
        244.0,
        enh_hdr_y,
        480.0,
        18.0,
        if is_ar {
            "تحسينات بصرية (فوق الكونسل)"
        } else {
            "ENHANCEMENTS · ABOVE CONSOLE"
        },
        C_GOLD,
    );
    draw_enhancements_bar(c, state, &rec_baseline, GFX_VIEW_TOP + 226.0 - scroll);

    let sec2_hdr_y = GFX_VIEW_TOP + 304.0 - scroll;
    c.draw_section_kicker(
        244.0,
        sec2_hdr_y,
        360.0,
        18.0,
        if is_ar {
            "جودة الرسوميات"
        } else {
            "VISUAL QUALITY"
        },
        C_CYAN,
    );
    draw_graphics_grid(
        c,
        state,
        &rec_baseline,
        &GraphicsSettingId::VISUAL_QUALITY,
        GFX_VIEW_TOP + 328.0 - scroll,
    );

    let hw_y = GFX_VIEW_TOP + 592.0 - scroll;
    let hw_box = mr(l, 244.0, hw_y, 788.0, 34.0);
    c.draw_chamfered_panel(
        hw_box,
        8.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );
    let vram_gb = (specs.gpu.vram_mb + 512) / 1024;
    let ram_gb = (specs.ram_total_mb + 512) / 1024;
    let disk_gb = specs.disk.free_mb as f64 / 1024.0;
    let hw_summary = if is_ar {
        format!(
            "\u{2066}{}\u{2069} ({vram_gb} غيغابايت \u{200F}·\u{200F} \u{2066}{}\u{2069}) \u{200F}·\u{200F} التعريف \u{2066}{}\u{2069} \u{200F}·\u{200F} \u{2066}{}\u{2069} \u{200F}·\u{200F} {ram_gb} غيغابايت رام \u{200F}·\u{200F} {disk_gb:.1} غيغابايت متاحة",
            compact_gpu_name(&specs.gpu.name),
            specs.gpu.arch.badge_label(),
            specs.gpu.driver_version,
            compact_cpu_short(&specs.cpu.brand),
        )
    } else {
        format!(
            "{} ({vram_gb} GB · {}) · Driver {} · {} · {ram_gb} GB RAM · {disk_gb:.1} GB Free",
            compact_gpu_name(&specs.gpu.name),
            specs.gpu.arch.badge_label(),
            specs.gpu.driver_version,
            compact_cpu_short(&specs.cpu.brand),
        )
    };
    c.draw_text(
        &hw_summary,
        mr(l, 258.0, hw_y, 760.0, 34.0),
        10.2,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_MUTED,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        !is_ar,
    );

    unsafe {
        c.rt.PopAxisAlignedClip();
    }

    if GFX_MAX_SCROLL > 0.5 {
        let track_y = GFX_VIEW_TOP + 6.0;
        let track_h = GFX_VIEW_H - 12.0;
        let thumb_h = (track_h * (GFX_VIEW_H / GFX_CONTENT_H)).max(36.0);
        let ratio = (state.gfx_scroll / GFX_MAX_SCROLL).clamp(0.0, 1.0);
        let thumb_y = track_y + (track_h - thumb_h) * ratio;
        c.fill_rect(mr(l, 1040.0, track_y, 4.0, track_h), rgba(24, 27, 34, 1.0));
        c.fill_rect(
            mr(l, 1040.0, thumb_y, 4.0, thumb_h),
            if state.gfx_scroll > 0.5 {
                C_GOLD
            } else {
                rgba(72, 78, 94, 1.0)
            },
        );
    }
}

fn draw_graphics_grid(
    c: &Canvas<'_>,
    state: &UiState,
    rec_baseline: &GraphicsSettings,
    items: &[GraphicsSettingId],
    top_y: f32,
) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;
    let rows = items.len().div_ceil(2);
    let total_h = (rows as f32) * GFX_ROW_H;

    let grid_box = mr(l, 244.0, top_y, 788.0, total_h);
    c.draw_chamfered_panel(
        grid_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );

    c.vline(638.0, top_y, total_h, C_BORDER);
    for r in 1..rows {
        c.hline(244.0, top_y + (r as f32) * GFX_ROW_H, 788.0, C_BORDER);
    }

    for (idx, &id) in items.iter().enumerate() {
        let col = idx % 2;
        let row = idx / 2;
        let cell_x = if col == 0 { 244.0 } else { 644.0 };
        let row_y = top_y + (row as f32) * GFX_ROW_H;
        let enabled = GraphicsSettings::is_enabled(id, &state.specs, &state.amdnr);
        let is_modified = enabled && state.gfx.is_setting_modified_from(id, rec_baseline);

        // Subtle Solar Gold leading accent pip on settings modified from Recommended
        if is_modified {
            c.fill_rect(mr(l, cell_x + 4.0, row_y + 12.0, 2.5, 18.0), C_GOLD);
        }

        c.draw_text(
            id.title(is_ar),
            mr(l, cell_x + 14.0, row_y, 164.0, GFX_ROW_H),
            11.5,
            if is_modified {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            },
            if !enabled {
                C_TEXT_MUTED
            } else if is_modified {
                C_TEXT
            } else {
                C_TEXT_LABEL
            },
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );

        let box_r = mr(l, cell_x + 184.0, row_y + 6.0, 194.0, 30.0);
        let stepper_border = if is_modified {
            rgba(229, 169, 60, 0.42)
        } else {
            C_BORDER
        };
        c.fill_chamfered_rect(box_r, 4.0, ChamferCorners::BOTTOM_RIGHT, C_BG);
        c.stroke_chamfered_rect(box_r, 4.0, ChamferCorners::BOTTOM_RIGHT, stepper_border, 1.0);

        let prev_r = mr(l, cell_x + 184.0, row_y + 6.0, 30.0, 30.0);
        let next_r = mr(l, cell_x + 348.0, row_y + 6.0, 30.0, 30.0);
        let prev_hov = enabled && state.hovered == Some(ControlId::GfxStepPrev(id));
        let next_hov = enabled && state.hovered == Some(ControlId::GfxStepNext(id));

        if prev_hov {
            c.fill_rect(prev_r, C_HOVER);
        }
        if next_hov {
            c.fill_rect(next_r, C_HOVER);
        }

        let (prev_glyph, next_glyph) = if is_ar { ("›", "‹") } else { ("‹", "›") };
        c.draw_text(
            prev_glyph,
            prev_r,
            14.0,
            DWRITE_FONT_WEIGHT_BOLD,
            if !enabled {
                rgba(60, 64, 74, 1.0)
            } else if prev_hov {
                C_GOLD
            } else {
                C_TEXT_SEC
            },
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            true,
        );
        c.draw_text(
            next_glyph,
            next_r,
            14.0,
            DWRITE_FONT_WEIGHT_BOLD,
            if !enabled {
                rgba(60, 64, 74, 1.0)
            } else if next_hov {
                C_GOLD
            } else {
                C_TEXT_SEC
            },
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            true,
        );

        let val_str = state
            .gfx
            .value_label(id, &state.specs, &state.amdnr, is_ar);
        let has_arabic = val_str.chars().any(|ch| ('\u{0600}'..='\u{06FF}').contains(&ch));
        let accent_val = enabled
            && ((matches!(id, GraphicsSettingId::RayReconstruction)
                && !matches!(
                    state.gfx.ray_reconstruction,
                    crate::graphics::RayReconChoice::Off
                ))
                || is_modified);
        let val_color = if !enabled {
            C_TEXT_MUTED
        } else if accent_val {
            C_GOLD
        } else {
            C_TEXT
        };
        c.draw_text(
            val_str,
            mr(l, cell_x + 214.0, row_y + 6.0, 134.0, 30.0),
            11.2,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            val_color,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            !has_arabic,
        );
    }
}

fn draw_enhancements_bar(
    c: &Canvas<'_>,
    state: &UiState,
    rec_baseline: &GraphicsSettings,
    top_y: f32,
) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;
    let bar_h = 66.0;

    let bar_box = mr(l, 244.0, top_y, 788.0, bar_h);
    c.draw_chamfered_panel(
        bar_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );
    c.vline(506.0, top_y, bar_h, C_BORDER);
    c.vline(769.0, top_y, bar_h, C_BORDER);

    for (idx, &id) in GraphicsSettingId::ENHANCEMENTS.iter().enumerate() {
        let cell_x = 244.0 + (idx as f32) * 263.0;
        let is_modified = state.gfx.is_setting_modified_from(id, rec_baseline);

        if is_modified {
            c.fill_rect(mr(l, cell_x + 4.0, top_y + 10.0, 2.5, 46.0), C_GOLD);
        }

        c.draw_text(
            id.title(is_ar),
            mr(l, cell_x + 14.0, top_y + 6.0, 234.0, 20.0),
            10.8,
            if is_modified {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            },
            if is_modified { C_TEXT } else { C_TEXT_LABEL },
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );

        let box_r = mr(l, cell_x + 14.0, top_y + 30.0, 234.0, 28.0);
        let stepper_border = if is_modified {
            rgba(229, 169, 60, 0.48)
        } else {
            C_BORDER
        };
        c.fill_chamfered_rect(box_r, 4.0, ChamferCorners::BOTTOM_RIGHT, C_BG);
        c.stroke_chamfered_rect(box_r, 4.0, ChamferCorners::BOTTOM_RIGHT, stepper_border, 1.0);

        let prev_r = mr(l, cell_x + 14.0, top_y + 30.0, 30.0, 28.0);
        let next_r = mr(l, cell_x + 218.0, top_y + 30.0, 30.0, 28.0);
        let prev_hov = state.hovered == Some(ControlId::GfxStepPrev(id));
        let next_hov = state.hovered == Some(ControlId::GfxStepNext(id));

        if prev_hov {
            c.fill_rect(prev_r, C_HOVER);
        }
        if next_hov {
            c.fill_rect(next_r, C_HOVER);
        }

        let (prev_glyph, next_glyph) = if is_ar { ("›", "‹") } else { ("‹", "›") };
        c.draw_text(
            prev_glyph,
            prev_r,
            13.5,
            DWRITE_FONT_WEIGHT_BOLD,
            if prev_hov { C_GOLD } else { C_TEXT_SEC },
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            true,
        );
        c.draw_text(
            next_glyph,
            next_r,
            13.5,
            DWRITE_FONT_WEIGHT_BOLD,
            if next_hov { C_GOLD } else { C_TEXT_SEC },
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            true,
        );

        let val_str = state
            .gfx
            .value_label(id, &state.specs, &state.amdnr, is_ar);
        let has_arabic = val_str.chars().any(|ch| ('\u{0600}'..='\u{06FF}').contains(&ch));
        c.draw_text(
            val_str,
            mr(l, cell_x + 44.0, top_y + 30.0, 174.0, 28.0),
            11.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            if is_modified { C_GOLD } else { C_TEXT },
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            !has_arabic,
        );
    }
}

// ============================================================================
// Tab 3 — Mods & Arabic (Addons + Offline Arabic Pack + v4.8 Switches + Game Dir)
// ============================================================================

fn draw_mods_tab(c: &Canvas<'_>, state: &UiState) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;
    let upd_busy = state.is_updating();

    c.draw_text(
        if is_ar {
            "المودات والتعريب"
        } else {
            "Mods & Arabic"
        },
        mr(l, 244.0, 46.0, 480.0, 28.0),
        19.5,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    c.hline(244.0, 78.0, 800.0, C_BORDER);

    // 1. Addons & Offline Arabic Pack (`84..198`)
    c.draw_section_kicker(
        244.0,
        83.0,
        280.0,
        15.0,
        if is_ar {
            "الإضافات والتعريب"
        } else {
            "ADDONS & LOCALIZATION"
        },
        C_GOLD,
    );

    let addons_box = mr(l, 244.0, 100.0, 800.0, 98.0);
    c.draw_chamfered_panel(
        addons_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );
    c.hline(244.0, 149.0, 800.0, C_BORDER);

    // Row 1: LivingVice (`100..149`)
    c.draw_text(
        "LivingVice",
        mr(l, 262.0, 106.0, 320.0, 18.0),
        12.5,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT,
        if is_ar {
            DWRITE_TEXT_ALIGNMENT_TRAILING
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        },
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );
    c.draw_text(
        if is_ar {
            "تحسينات الواقعية وتفاصيل العالم"
        } else {
            "World & realism gameplay enhancements"
        },
        mr(l, 262.0, 126.0, 620.0, 16.0),
        10.4,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let (lv_lbl, lv_style, lv_en) = match state.addons.living_vice {
        AddonState::Enabled => (
            if is_ar { "مفعّل" } else { "ON" },
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
            true,
        ),
        AddonState::Disabled => (
            if is_ar { "متوقف" } else { "OFF" },
            flat(C_PANEL, C_BORDER, C_TEXT_SEC),
            true,
        ),
        AddonState::NotInstalled => (
            if is_ar { "غير مثبّت" } else { "N/A" },
            flat(C_PANEL, C_BORDER, C_TEXT_MUTED),
            false,
        ),
    };
    c.flat_button(
        mr(l, 944.0, 110.0, 84.0, 28.0),
        lv_lbl,
        lv_style,
        11.2,
        state.hovered == Some(ControlId::BtnToggleLivingVice),
        lv_en && !upd_busy,
    );

    // Row 2: ArabicVice + Offline Arabic Pack status (`149..198`)
    c.draw_text(
        "ArabicVice",
        mr(l, 262.0, 155.0, 120.0, 18.0),
        12.5,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT,
        if is_ar {
            DWRITE_TEXT_ALIGNMENT_TRAILING
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        },
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );
    let (pack_badge, missing_pack_warn) = arabic_vice_pack_badge(&state.addons, is_ar);
    let pack_col = if missing_pack_warn {
        C_DOT_ERR
    } else if state.addons.arabic_pack.present {
        C_GOLD
    } else {
        C_TEXT_MUTED
    };
    c.draw_text(
        &pack_badge,
        mr(l, 390.0, 156.0, 402.0, 16.0),
        10.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        pack_col,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let av_desc = if state.addons.hijazi_subs_present {
        if is_ar {
            "تعريب القوائم والخطوط · حماية ترجمة HijaziSubs مفعّلة"
        } else {
            "Offline Arabic pack & menus · HijaziSubs subtitle guard active"
        }
    } else if is_ar {
        "حزمة التعريب المحلية والخطوط العربية"
    } else {
        "Offline Arabic pack & native menu localization"
    };
    c.draw_text(
        av_desc,
        mr(l, 262.0, 175.0, 520.0, 16.0),
        10.4,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let font_lbl = if is_ar {
        format!("الخط: {}", state.addons.arabic_vice_font)
    } else {
        format!("Font: {}", state.addons.arabic_vice_font)
    };
    c.flat_button(
        mr(l, 808.0, 160.0, 124.0, 28.0),
        &font_lbl,
        flat(C_PANEL, C_BORDER, C_TEXT),
        10.8,
        state.hovered == Some(ControlId::BtnCycleFont),
        state.addons.arabic_vice_installed && !upd_busy,
    );
    let (av_lbl, av_style) = if !state.addons.arabic_vice_installed {
        (
            if is_ar { "غير مثبّت" } else { "N/A" },
            flat(C_PANEL, C_BORDER, C_TEXT_MUTED),
        )
    } else if state.addons.arabic_vice_enabled {
        (
            if is_ar { "مفعّل" } else { "ON" },
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
        )
    } else {
        (
            if is_ar { "متوقف" } else { "OFF" },
            flat(C_PANEL, C_BORDER, C_TEXT_SEC),
        )
    };
    c.flat_button(
        mr(l, 944.0, 160.0, 84.0, 28.0),
        av_lbl,
        av_style,
        11.2,
        state.hovered == Some(ControlId::BtnToggleArabicVice),
        state.addons.arabic_vice_installed && !upd_busy,
    );

    // 2. LivingPrism Engine Experience (`204..324`)
    c.draw_section_kicker(
        244.0,
        203.0,
        320.0,
        15.0,
        if is_ar {
            "تجربة محرك LivingPrism"
        } else {
            "ENGINE EXPERIENCE"
        },
        C_CYAN,
    );

    let exp_box = mr(l, 244.0, 220.0, 800.0, 104.0);
    c.draw_chamfered_panel(
        exp_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );
    c.hline(244.0, 268.0, 800.0, C_BORDER);

    draw_toggle_row(
        c,
        220.0,
        if is_ar {
            "شاشة التحميل المخصّصة"
        } else {
            "Custom Loading Screen"
        },
        if is_ar {
            "عرض لوحات LivingPrism الفنية أثناء تحميل اللعبة"
        } else {
            "LivingPrism artwork slideshow & subtle attribution pill during load"
        },
        state.tweaks.custom_loading_screen,
        state.hovered == Some(ControlId::BtnToggleCustomLoading),
    );

    // Row 2: Shader Prewarm (`smart` default vs `full` zero-stutter) (`268..324`)
    let is_full_prewarm = state.tweaks.prewarm_mode.eq_ignore_ascii_case("full");
    c.draw_text(
        if is_ar { "تجهيز الشيدرز" } else { "Shader Prewarm" },
        mr(l, 262.0, 274.0, 134.0, 18.0),
        12.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let cached_cnt = format_u64_commas(state.tweaks.cached_warm_pipelines);
    let cached_hint = if is_ar {
        format!("البايبلاينز المخزّنة: {cached_cnt}")
    } else {
        format!("Cached pipelines: {cached_cnt}")
    };
    c.draw_text(
        &cached_hint,
        mr(l, 404.0, 275.0, 308.0, 16.0),
        10.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        if state.tweaks.cached_warm_pipelines > 0 {
            C_GOLD
        } else {
            C_TEXT_MUTED
        },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let prewarm_desc = match (is_full_prewarm, is_ar) {
        (false, false) => {
            "Prewarms 100% of unique shaders (~3 min once), finishes rest silently in background."
        }
        (false, true) => {
            "يجهّز 100% من الشيدرز الفريدة (~3 د مرة واحدة) ويكمل الباقي بهدوء بالخلفية."
        }
        (true, false) => {
            "Compiles all ~83k pipelines upfront once (~4-5 min) for zero stutter."
        }
        (true, true) => {
            "يبني كل ~83 ألف بايبلاين مسبقاً مرة واحدة (~4-5 د) بدون أي تقطيع."
        }
    };
    c.draw_text(
        prewarm_desc,
        mr(l, 262.0, 294.0, 450.0, 24.0),
        9.6,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        true,
        false,
    );
    let smart_style = if !is_full_prewarm {
        flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
    } else {
        flat(C_PANEL, C_BORDER, C_TEXT_SEC)
    };
    let full_style = if is_full_prewarm {
        flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
    } else {
        flat(C_PANEL, C_BORDER, C_TEXT_SEC)
    };
    c.flat_button(
        mr(l, 722.0, 282.0, 148.0, 28.0),
        if is_ar { "سريع + خلفية" } else { "Fast + BG Warm" },
        smart_style,
        10.3,
        state.hovered == Some(ControlId::BtnPrewarmSmart),
        true,
    );
    c.flat_button(
        mr(l, 878.0, 282.0, 150.0, 28.0),
        if is_ar { "كامل (بدون تقطيع)" } else { "Full (Zero Stutter)" },
        full_style,
        10.3,
        state.hovered == Some(ControlId::BtnPrewarmFull),
        true,
    );

    // 3. Saves, Import & Rolling 10-Slot Auto Backups (`330..518`)
    c.draw_section_kicker(
        244.0,
        329.0,
        380.0,
        15.0,
        if is_ar {
            "التخزينات والنسخ التلقائية"
        } else {
            "SAVES & ROLLING BACKUPS"
        },
        C_GOLD,
    );

    let saves_box = mr(l, 244.0, 346.0, 800.0, 172.0);
    c.draw_chamfered_panel(
        saves_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );
    c.hline(244.0, 400.0, 800.0, C_BORDER);
    c.hline(244.0, 454.0, 800.0, C_BORDER);

    // Saves Row 1: Current Active Workspace Save + Manual Import Folder (`346..400`)
    let has_active_save = state.active_save.is_some();
    c.dot(266.0, 373.0, if has_active_save { C_DOT_OK } else { C_DOT_OFF });
    let (active_title, active_sub) = if let Some(s) = &state.active_save {
        let when = format_mtime_short(s.newest_mtime);
        let size = format_bytes_short(s.total_bytes);
        let cnt = s.file_count;
        if is_ar {
            (
                format!("التخزينات الحالية: {cnt} ملف ({size})"),
                format!("آخر تعديل: {when}  ·  يُحفظ احتياطياً تلقائياً قبل التشغيل وبعد الإغلاق"),
            )
        } else {
            (
                format!("Active Save: {when} · {cnt} files ({size})"),
                "Stored in data\\7952987A\\saves · Auto-snapshotted pre-launch & post-exit"
                    .to_string(),
            )
        }
    } else if is_ar {
        (
            "لا توجد تخزينات حالياً في مساحة العمل".to_string(),
            "استورد تخزينتك من لانشر سابق أو ابدأ لعبة جديدة".to_string(),
        )
    } else {
        (
            "No saves yet in this workspace".to_string(),
            "Import saves from a previous launcher or start a fresh playthrough".to_string(),
        )
    };
    c.draw_text(
        &active_title,
        mr(l, 278.0, 353.0, 598.0, 18.0),
        11.8,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    c.draw_text(
        &active_sub,
        mr(l, 278.0, 373.0, 598.0, 16.0),
        10.0,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    c.flat_button(
        mr(l, 890.0, 359.0, 138.0, 28.0),
        if is_ar { "استيراد مجلد..." } else { "Import Folder..." },
        flat(C_PANEL, C_BORDER, C_TEXT),
        10.6,
        state.hovered == Some(ControlId::BtnImportSaveBrowse),
        !state.game_running && !state.is_updating(),
    );

    // Saves Row 2: Smart Auto-Detected Latest External Save (`400..454`)
    if let Some(top) = state.external_saves.first() {
        let when = format_mtime_short(top.summary.newest_mtime);
        let size = format_bytes_short(top.summary.total_bytes);
        let cnt = top.summary.file_count;
        let more = state.external_saves.len().saturating_sub(1);
        c.dot(266.0, 427.0, C_GOLD);
        let det_title = if is_ar {
            format!("تم رصد أحدث تخزينة: {} · {when}", top.source_label)
        } else {
            format!("Detected latest save: {} · {when}", top.source_label)
        };
        let det_sub = if is_ar {
            if more > 0 {
                format!("{cnt} ملف ({size}) · +{more} مصادر أخرى · لن يتم تعديل المصدر أو settings.ini")
            } else {
                format!("{cnt} ملف ({size}) · نسخ التخزينات فقط دون تعديل المصدر أو settings.ini")
            }
        } else if more > 0 {
            format!("{cnt} files ({size}) · +{more} other source(s) · Source & settings.ini untouched")
        } else {
            format!("{cnt} files ({size}) · Copies saves only; source & settings.ini untouched")
        };
        c.draw_text(
            &det_title,
            mr(l, 278.0, 407.0, 598.0, 18.0),
            11.3,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            C_GOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
        c.draw_text(
            &det_sub,
            mr(l, 278.0, 427.0, 598.0, 16.0),
            10.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            C_TEXT_SEC,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
        c.flat_button(
            mr(l, 890.0, 413.0, 138.0, 28.0),
            if is_ar { "استيراد الأحدث" } else { "Import Latest" },
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
            10.6,
            state.hovered == Some(ControlId::BtnImportSaveLatest),
            !state.game_running && !state.is_updating(),
        );
    } else {
        c.dot(266.0, 427.0, C_DOT_OFF);
        c.draw_text(
            if is_ar {
                "لم يتم رصد تخزينات خارجية تلقائياً — استخدم «استيراد مجلد...» لاختيار لانشر قديم أو مجلد saves."
            } else {
                "No external saves auto-detected — click Import Folder... to select any old launcher or saves folder."
            },
            mr(l, 278.0, 416.0, 742.0, 22.0),
            10.2,
            DWRITE_FONT_WEIGHT_NORMAL,
            C_TEXT_MUTED,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    }

    // Saves Row 3: Rolling 10-Slot Lockable Auto Save Backups (`454..518`)
    let unlocked_cnt = state.save_backups.iter().filter(|b| !b.locked).count();
    let locked_cnt = state.save_backups.iter().filter(|b| b.locked).count();
    let bk_hdr = if is_ar {
        format!("النسخ الاحتياطية التلقائية ({unlocked_cnt}/10 متجددة · {locked_cnt} مقفلة)")
    } else {
        format!("Rolling Save Backups ({unlocked_cnt}/10 unlocked · {locked_cnt} locked milestones)")
    };
    c.draw_text(
        &bk_hdr,
        mr(l, 262.0, 459.0, 760.0, 16.0),
        10.2,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        if state.save_backups.is_empty() {
            C_TEXT_MUTED
        } else {
            C_TEXT_SEC
        },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );

    let has_bk = !state.save_backups.is_empty();
    let multi_bk = state.save_backups.len() > 1;
    let selected_slot = state
        .save_backups
        .get(state.selected_save_backup)
        .or_else(|| state.save_backups.first());

    c.flat_button(
        mr(l, 262.0, 481.0, 28.0, 28.0),
        if is_ar { "›" } else { "‹" },
        flat(C_PANEL, C_BORDER, C_TEXT),
        13.0,
        state.hovered == Some(ControlId::BtnSaveBackupPrev),
        multi_bk && !state.game_running && !state.is_updating(),
    );

    let slot_pill = mr(l, 294.0, 481.0, 446.0, 28.0);
    c.fill_round_rect(slot_pill, 4.0, C_BG);
    c.stroke_round_rect(
        slot_pill,
        4.0,
        if selected_slot.is_some_and(|s| s.locked) {
            C_GOLD
        } else {
            C_BORDER
        },
        1.0,
    );
    let slot_text = if let Some(slot) = selected_slot {
        let idx1 = state.selected_save_backup.min(state.save_backups.len() - 1) + 1;
        let tot = state.save_backups.len();
        let when = format_mtime_short(slot.created_mtime);
        let size = format_bytes_short(slot.total_bytes);
        let reason = SaveBackupReason::label_from_slug(&slot.reason, is_ar);
        let lock_tag = if slot.locked {
            if is_ar { " · مقفل" } else { " · LOCKED" }
        } else {
            ""
        };
        if is_ar {
            format!(
                "\u{2066}{idx1}/{tot}\u{2069} \u{200F}·\u{200F} \u{2066}{when}\u{2069} \u{200F}·\u{200F} {reason} \u{200F}·\u{200F} {} ملف (\u{2066}{size}\u{2069}){lock_tag}",
                slot.file_count
            )
        } else {
            format!("{idx1}/{tot} · {when} · {reason} · {} files ({size}){lock_tag}", slot.file_count)
        }
    } else if is_ar {
        "لا توجد نسخ تلقائية بعد — تُنشأ تلقائياً قبل التشغيل وبعد الخروج".to_string()
    } else {
        "No snapshots yet — created automatically on Play & Clean Exit".to_string()
    };
    c.draw_text(
        &slot_text,
        D2D_RECT_F {
            left: slot_pill.left + 10.0,
            top: slot_pill.top,
            right: slot_pill.right - 10.0,
            bottom: slot_pill.bottom,
        },
        10.2,
        if selected_slot.is_some_and(|s| s.locked) {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        },
        if selected_slot.is_some_and(|s| s.locked) {
            C_GOLD
        } else if has_bk {
            C_TEXT
        } else {
            C_TEXT_MUTED
        },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );

    c.flat_button(
        mr(l, 744.0, 481.0, 28.0, 28.0),
        if is_ar { "‹" } else { "›" },
        flat(C_PANEL, C_BORDER, C_TEXT),
        13.0,
        state.hovered == Some(ControlId::BtnSaveBackupNext),
        multi_bk && !state.game_running && !state.is_updating(),
    );

    let is_locked = selected_slot.is_some_and(|s| s.locked);
    c.flat_button(
        mr(l, 782.0, 481.0, 114.0, 28.0),
        if is_locked {
            if is_ar { "فك القفل" } else { "Unlock" }
        } else if is_ar {
            "قفل النسخة"
        } else {
            "Lock Milestone"
        },
        if is_locked {
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
        } else {
            flat(C_PANEL, C_BORDER, C_TEXT)
        },
        10.2,
        state.hovered == Some(ControlId::BtnSaveBackupToggleLock),
        has_bk && !state.game_running && !state.is_updating(),
    );
    c.flat_button(
        mr(l, 904.0, 481.0, 124.0, 28.0),
        if is_ar { "استرجاع النسخة" } else { "Restore Backup" },
        if has_bk {
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
        } else {
            flat(C_PANEL, C_BORDER, C_TEXT_MUTED)
        },
        10.2,
        state.hovered == Some(ControlId::BtnSaveBackupRestore),
        has_bk && !state.game_running && !state.is_updating(),
    );

    // 4. Game Directory (Read-Only) (`524..622`)
    c.draw_section_kicker(
        244.0,
        523.0,
        360.0,
        15.0,
        if is_ar {
            "مجلد اللعبة (قراءة فقط)"
        } else {
            "GAME DIRECTORY (READ-ONLY)"
        },
        C_CYAN,
    );

    let gd_box = mr(l, 244.0, 540.0, 800.0, 82.0);
    c.draw_chamfered_panel(
        gd_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );

    let gd_ok = state.health.game_dir_valid;
    c.dot(266.0, 558.0, if gd_ok { C_DOT_OK } else { C_DOT_ERR });
    c.draw_text(
        if gd_ok {
            if is_ar {
                "تم التحقق من مجلد اللعبة بنجاح"
            } else {
                "Game installation verified"
            }
        } else if is_ar {
            "مجلد اللعبة غير صالح — اختر المجلد الرئيسي للعبة"
        } else {
            "Game folder not verified — select the main game folder"
        },
        mr(l, 278.0, 548.0, 560.0, 20.0),
        10.8,
        DWRITE_FONT_WEIGHT_NORMAL,
        if gd_ok { C_TEXT_SEC } else { C_DOT_ERR },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );

    let path_rect = mr(l, 260.0, 574.0, 656.0, 34.0);
    c.fill_round_rect(path_rect, 4.0, C_BG);
    c.stroke_round_rect(path_rect, 4.0, C_BORDER, 1.0);
    let path_str = state
        .health
        .game_dir
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| {
            if is_ar {
                "لم يتم تحديد مجلد اللعبة".to_string()
            } else {
                "Not configured".to_string()
            }
        });
    let has_path = state.health.game_dir.is_some();
    c.draw_text(
        &path_str,
        D2D_RECT_F {
            left: path_rect.left + 12.0,
            top: path_rect.top,
            right: path_rect.right - 12.0,
            bottom: path_rect.bottom,
        },
        11.2,
        DWRITE_FONT_WEIGHT_NORMAL,
        if has_path { C_TEXT } else { C_TEXT_MUTED },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        has_path,
    );

    c.flat_button(
        mr(l, 928.0, 574.0, 100.0, 34.0),
        if is_ar { "استعراض..." } else { "Browse..." },
        flat(C_PANEL, C_BORDER, C_TEXT),
        11.0,
        state.hovered == Some(ControlId::BtnBrowseGameDir),
        true,
    );
}

fn draw_toggle_row(
    c: &Canvas<'_>,
    y: f32,
    title: &str,
    desc: &str,
    on: bool,
    hovered: bool,
) {
    let l = c.lang;
    let is_ar = l == Lang::Ar;
    c.draw_text(
        title,
        mr(l, 262.0, y + 6.0, 580.0, 18.0),
        12.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    c.draw_text(
        desc,
        mr(l, 262.0, y + 25.0, 620.0, 16.0),
        10.0,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let (lbl, style) = if on {
        (
            if is_ar { "مفعّل" } else { "ON" },
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
        )
    } else {
        (
            if is_ar { "متوقف" } else { "OFF" },
            flat(C_PANEL, C_BORDER, C_TEXT_SEC),
        )
    };
    c.flat_button(mr(l, 944.0, y + 10.0, 84.0, 28.0), lbl, style, 11.0, hovered, true);
}

// ============================================================================
// Tab 4 — Runtime & About (Official WinHTTP Downloader, System Health Tools, Credits, Uninstall)
// ============================================================================

fn draw_runtime_tab(c: &Canvas<'_>, state: &UiState) {
    let l = state.lang;
    let is_ar = l == Lang::Ar;
    let dl_busy = state.is_downloading();
    let upd_busy = state.is_updating();
    let missing_rt = state
        .health
        .missing_required_runtimes(state.specs.gpu.vendor);

    c.draw_text(
        if is_ar {
            "المحرك وحول"
        } else {
            "Runtime & About"
        },
        mr(l, 244.0, 44.0, 290.0, 24.0),
        19.0,
        DWRITE_FONT_WEIGHT_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    match &state.update {
        UpdateUiState::Available(rel) | UpdateUiState::ApplyFailed { release: rel, .. } => {
            let is_failed = matches!(state.update, UpdateUiState::ApplyFailed { .. });
            let size_lbl = format_release_size_mb(rel.zip_size);
            let tag_line = if is_failed {
                if is_ar {
                    format!("فشل التحديث (\u{2066}{}\u{2069})", rel.tag_name)
                } else {
                    format!("Update Failed ({})", rel.tag_name)
                }
            } else if is_ar {
                if size_lbl.is_empty() {
                    format!("تحديث متاح: \u{2066}{}\u{2069}", rel.tag_name)
                } else {
                    format!("تحديث متاح: \u{2066}{} ({size_lbl})\u{2069}", rel.tag_name)
                }
            } else if size_lbl.is_empty() {
                format!("Update: {}", rel.tag_name)
            } else {
                format!("Update: {} ({size_lbl})", rel.tag_name)
            };
            c.draw_text(
                &tag_line,
                mr(l, 540.0, 44.0, 212.0, 24.0),
                10.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                if is_failed { C_DOT_ERR } else { C_GOLD },
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                false,
            );
            let can_upd = state.can_start_update();
            c.solid_gold_button(
                mr(l, 760.0, 44.0, 138.0, 24.0),
                if is_ar { "تحديث الآن" } else { "Update Now" },
                10.2,
                can_upd && state.hovered == Some(ControlId::BtnUpdateNow),
                can_upd,
            );
            c.flat_button(
                mr(l, 906.0, 44.0, 138.0, 24.0),
                if is_ar {
                    "تفاصيل التحديث"
                } else {
                    "Release Notes"
                },
                flat(C_PANEL, C_BORDER, C_TEXT),
                10.0,
                state.hovered == Some(ControlId::BtnUpdateReleaseNotes),
                true,
            );
        }
        UpdateUiState::Updating {
            stage_en,
            stage_ar,
            downloaded_bytes,
            total_bytes,
            ..
        } => {
            let stage = if is_ar { stage_ar } else { stage_en };
            let metrics_txt = format_update_progress_metrics(*downloaded_bytes, *total_bytes);
            let stage_w = if metrics_txt.is_empty() { 412.0 } else { 272.0 };
            c.draw_text(
                stage,
                mr(l, 544.0, 42.0, stage_w, 15.0),
                9.4,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                C_GOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                false,
            );
            if !metrics_txt.is_empty() {
                c.draw_text(
                    &metrics_txt,
                    mr(l, 820.0, 42.0, 136.0, 15.0),
                    9.0,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    C_TEXT_SEC,
                    if is_ar {
                        DWRITE_TEXT_ALIGNMENT_LEADING
                    } else {
                        DWRITE_TEXT_ALIGNMENT_TRAILING
                    },
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    false,
                    true,
                );
            }
            let ratio = match total_bytes {
                Some(tot) if *tot > 0 => (*downloaded_bytes as f32 / *tot as f32).clamp(0.05, 1.0),
                _ => 0.35,
            };
            c.fill_rect(mr(l, 544.0, 60.0, 412.0, 4.0), C_BG);
            c.fill_rect(mr(l, 544.0, 60.0, 412.0 * ratio, 4.0), C_GOLD);
            c.flat_button(
                mr(l, 964.0, 44.0, 80.0, 24.0),
                if is_ar { "إلغاء" } else { "Cancel" },
                flat(C_DANGER_BG, C_DANGER_BORDER, C_DOT_ERR),
                9.8,
                state.hovered == Some(ControlId::BtnCancelUpdate),
                !state.is_update_committing(),
            );
        }
        _ => {}
    }
    c.hline(244.0, 72.0, 800.0, C_BORDER);

    // 1. Runtime Components & Official Downloader (`77..286`)
    c.draw_section_kicker(
        244.0,
        79.0,
        460.0,
        18.0,
        if is_ar {
            "مكوّنات المحرك والتنزيل الرسمي"
        } else {
            "RUNTIME COMPONENTS & OFFICIAL DOWNLOADER"
        },
        C_GOLD,
    );
    if dl_busy {
        c.flat_button(
            mr(l, 884.0, 77.0, 160.0, 22.0),
            if is_ar { "إلغاء العملية" } else { "Cancel" },
            flat(C_DANGER_BG, C_DANGER_BORDER, C_DOT_ERR),
            9.8,
            state.hovered == Some(ControlId::BtnCancelDownload),
            true,
        );
    } else {
        let has_missing = !missing_rt.is_empty();
        let setup_lbl = if has_missing {
            if is_ar { "تجهيز الناقص تلقائياً" } else { "Setup All Missing" }
        } else if is_ar {
            "جميع المكتبات جاهزة"
        } else {
            "All Runtimes Ready"
        };
        let setup_style = if has_missing {
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
        } else {
            flat(C_PANEL, C_BORDER, C_TEXT_MUTED)
        };
        c.flat_button(
            mr(l, 884.0, 77.0, 160.0, 22.0),
            setup_lbl,
            setup_style,
            9.8,
            state.hovered == Some(ControlId::BtnSetupMissingRuntimes),
            has_missing && !state.game_running && !upd_busy,
        );
    }

    let rt_box = mr(l, 244.0, 101.0, 800.0, 185.0);
    c.draw_chamfered_panel(
        rt_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );
    c.hline(244.0, 134.0, 800.0, C_BORDER);
    c.hline(244.0, 167.0, 800.0, C_BORDER);
    c.hline(244.0, 200.0, 800.0, C_BORDER);
    c.hline(244.0, 233.0, 800.0, C_BORDER);
    c.hline(244.0, 266.0, 800.0, C_BORDER);

    // Row 1: LivingPrism Engine + Shader Pack (`101..134`)
    c.dot(264.0, 117.5, if state.health.has_engine { C_DOT_OK } else { C_DOT_ERR });
    c.draw_text(
        if is_ar {
            "محرك LivingPrism والشيدرات"
        } else {
            "LivingPrism Engine & Shaders"
        },
        mr(l, 276.0, 103.0, 380.0, 15.0),
        11.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let eng_sub = if state.health.has_engine {
        let sh = state.health.shader_count;
        if is_ar {
            format!("مثبّت · {sh} ملف شيدر · {}", state.health.workspace_mode.label(true))
        } else {
            format!("Installed · {sh} shaders · {}", state.health.workspace_mode.label(false))
        }
    } else if is_ar {
        "مفقود — استخدم نسخة LivingPrism المدمجة أو ضع ملفات المحرك في runtime".to_string()
    } else {
        "Missing — launch packed LivingPrism or place engine binaries in runtime\\".to_string()
    };
    c.draw_text(
        &eng_sub,
        mr(l, 276.0, 118.0, 620.0, 14.0),
        9.4,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );

    // Row 2: Direct3D 12 Agility SDK 1.620.2 (`134..167`)
    let sdk_ok = state.health.has_agility_sdk;
    c.dot(264.0, 150.5, if sdk_ok { C_DOT_OK } else { C_DOT_WARN });
    c.draw_text(
        &format!("Direct3D 12 Agility SDK ({AGILITY_SDK_VERSION})"),
        mr(l, 276.0, 136.0, 440.0, 15.0),
        11.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        if is_ar {
            DWRITE_TEXT_ALIGNMENT_TRAILING
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        },
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );
    let sdk_sub = if sdk_ok {
        if is_ar {
            "مثبّت (D3D12Core.dll) · حزمة Microsoft NuGet v3 الرسمية"
        } else {
            "Installed (D3D12Core.dll) · Official Microsoft NuGet v3 package"
        }
    } else if is_ar {
        "مفقود · تنزيل رسمي مباشر من Microsoft NuGet v3"
    } else {
        "Missing · Direct 1-click download from official Microsoft NuGet v3"
    };
    c.draw_text(
        sdk_sub,
        mr(l, 276.0, 151.0, 620.0, 14.0),
        9.4,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    c.flat_button(
        mr(l, 916.0, 139.0, 112.0, 23.0),
        if sdk_ok {
            if is_ar { "تحديث D3D12" } else { "D3D12" }
        } else if is_ar {
            "تنزيل D3D12"
        } else {
            "Get D3D12"
        },
        if sdk_ok {
            flat(C_PANEL, C_BORDER, C_TEXT)
        } else {
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
        },
        9.8,
        state.hovered == Some(ControlId::BtnDownloadAgilitySdk),
        !dl_busy && !upd_busy && !state.game_running,
    );

    // Row 3: AMD FidelityFX FSR 2.4.0 (+ Import AMDNR on AMD) (`167..200`)
    let fsr_ok = state.health.has_fsr_runtime;
    let amdnr_incomplete = state.amdnr.has_incomplete_components();
    c.dot(
        264.0,
        183.5,
        if fsr_ok && !amdnr_incomplete {
            C_DOT_OK
        } else {
            C_DOT_WARN
        },
    );
    c.draw_text(
        &format!("AMD FidelityFX FSR ({FSR_SDK_VERSION})"),
        mr(l, 276.0, 169.0, 440.0, 15.0),
        11.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        if is_ar {
            DWRITE_TEXT_ALIGNMENT_TRAILING
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        },
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );
    let fsr_sub = if let Some(badge) = state.amdnr.summary_badge(is_ar) {
        if fsr_ok {
            if is_ar {
                format!("مثبّت (3/3) · AMDNR: {badge}")
            } else {
                format!("Installed (3/3) · AMDNR: {badge}")
            }
        } else if is_ar {
            format!("FSR مفقود · AMDNR: {badge}")
        } else {
            format!("FSR missing · AMDNR: {badge}")
        }
    } else if fsr_ok {
        if is_ar {
            "مثبّت (3/3 مكتبات) · AMD GPUOpen الرسمي".to_string()
        } else {
            "Installed (3/3 DLLs) · Official AMD GPUOpen signed binaries".to_string()
        }
    } else if is_ar {
        "مفقود · تنزيل مباشر من AMD GPUOpen الرسمي (loader · upscaler · FG)".to_string()
    } else {
        "Missing · Official AMD GPUOpen signed DLLs (loader · upscaler · FG)".to_string()
    };
    c.draw_text(
        &fsr_sub,
        mr(l, 276.0, 184.0, 486.0, 14.0),
        9.4,
        if amdnr_incomplete {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        },
        if amdnr_incomplete { C_GOLD } else { C_TEXT_SEC },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    if state.specs.gpu.vendor == GpuVendor::Amd {
        c.flat_button(
            mr(l, 774.0, 172.0, 132.0, 23.0),
            if is_ar { "استيراد AMDNR..." } else { "Import AMDNR..." },
            if amdnr_incomplete {
                flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
            } else {
                flat(C_PANEL, C_BORDER, C_TEXT)
            },
            9.8,
            state.hovered == Some(ControlId::BtnImportAmdnr),
            !dl_busy && !upd_busy && !state.game_running && !state.cache_pruning,
        );
    }
    c.flat_button(
        mr(l, 916.0, 172.0, 112.0, 23.0),
        if fsr_ok { "FSR 2.4" } else if is_ar { "تنزيل FSR" } else { "Get FSR 2.4" },
        if fsr_ok {
            flat(C_PANEL, C_BORDER, C_TEXT)
        } else {
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
        },
        9.8,
        state.hovered == Some(ControlId::BtnDownloadFsr),
        !dl_busy && !upd_busy && !state.game_running,
    );

    // Row 4: NVIDIA DLSS 310.9.16 (+ NVIDIA Heap 2048 MB on NVIDIA, or Get AMDNR on AMD) (`200..233`)
    let dlss_ok = state.health.has_dlss_complete;
    let dlss_dot = if dlss_ok {
        C_DOT_OK
    } else if state.specs.gpu.vendor == GpuVendor::Nvidia {
        C_DOT_WARN
    } else {
        C_DOT_OFF
    };
    c.dot(264.0, 216.5, dlss_dot);
    c.draw_text(
        &format!("NVIDIA DLSS ({DLSS_SDK_VERSION})"),
        mr(l, 276.0, 202.0, 440.0, 15.0),
        11.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        if is_ar {
            DWRITE_TEXT_ALIGNMENT_TRAILING
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        },
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );
    let dlss_sub = if dlss_ok {
        if is_ar {
            "مثبّت (3/3 مكتبات: DLSS · RR · FG) · NVIDIA الرسمي"
        } else {
            "Installed (3/3 DLLs: DLSS · RR · FG) · Official NVIDIA release"
        }
    } else if state.specs.gpu.vendor == GpuVendor::Nvidia {
        if is_ar {
            "مفقود · مطلوب لبطاقات RTX (DLSS · RR · FG + هامش 2048 MB)"
        } else {
            "Missing · Required for RTX GPUs (DLSS · RR · FG + 2048 MB Heap)"
        }
    } else if is_ar {
        "اختياري على بطاقات AMD/Intel · تنزيل رسمي من NVIDIA عند الحاجة"
    } else {
        "Optional on AMD/Intel GPUs · Official NVIDIA download if needed"
    };
    c.draw_text(
        dlss_sub,
        mr(l, 276.0, 217.0, 454.0, 14.0),
        9.4,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    if state.specs.gpu.vendor == GpuVendor::Nvidia {
        let heap_low = state.nv_shader_heap_mb.is_none_or(|mb| mb < 2048);
        c.flat_button(
            mr(l, 738.0, 205.0, 168.0, 23.0),
            if is_ar { "هامش NVIDIA 2048 MB" } else { "NVIDIA Heap 2048 MB" },
            if heap_low {
                flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
            } else {
                flat(C_PANEL, C_BORDER, C_GOLD)
            },
            9.6,
            state.hovered == Some(ControlId::BtnNvidiaHeap2048),
            state.health.has_engine
                && !state.game_running
                && !state.nv_heap_launch_pending
                && !upd_busy,
        );
    } else if state.specs.gpu.vendor == GpuVendor::Amd {
        c.flat_button(
            mr(l, 774.0, 205.0, 132.0, 23.0),
            if is_ar { "إصدارات AMDNR ↗" } else { "Get AMDNR ↗" },
            flat(C_PANEL, C_BORDER, C_GOLD),
            9.8,
            state.hovered == Some(ControlId::BtnFetchAmdnrRelease),
            true,
        );
    }
    let dlss_need = !dlss_ok && state.specs.gpu.vendor == GpuVendor::Nvidia;
    c.flat_button(
        mr(l, 916.0, 205.0, 112.0, 23.0),
        if dlss_ok { "DLSS 310" } else if is_ar { "تنزيل DLSS" } else { "Get DLSS" },
        if dlss_need {
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
        } else {
            flat(C_PANEL, C_BORDER, C_TEXT)
        },
        9.8,
        state.hovered == Some(ControlId::BtnDownloadDlss),
        !dl_busy && !upd_busy && !state.game_running,
    );

    // Row 5: L4 Intel XeSS 3.0.2 (XeSR · XeFG · XeLL) (`233..266`)
    let xess_ok = state.health.has_xess_runtime;
    let xess_dot = if xess_ok {
        C_DOT_OK
    } else if state.specs.gpu.vendor == GpuVendor::Intel {
        C_DOT_WARN
    } else {
        C_DOT_OFF
    };
    c.dot(264.0, 249.5, xess_dot);
    c.draw_text(
        &format!("Intel XeSS ({XESS_SDK_VERSION} · XeSR · XeFG · XeLL)"),
        mr(l, 276.0, 235.0, 560.0, 15.0),
        11.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        if is_ar {
            DWRITE_TEXT_ALIGNMENT_TRAILING
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        },
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        true,
    );
    let xess_rel = match state.health.workspace_mode {
        WorkspaceMode::Portable => "bin\\xess",
        WorkspaceMode::ManagedLocalAppData => "runtime\\xess",
    };
    let xess_sub = if state.health.has_xess_complete {
        if is_ar {
            format!("مثبّت (4/4 مكتبات في \u{2066}{xess_rel}\u{2069}) · أرشيف Intel GitHub الرسمي")
        } else {
            format!("Installed (4/4 DLLs in {xess_rel}) · Official Intel GitHub release")
        }
    } else if xess_ok {
        if is_ar {
            "مثبّت (3/3 مكتبات DX12: XeSR · XeFG · XeLL) · Intel الرسمي".to_string()
        } else {
            "Installed (3/3 DX12 DLLs: XeSR · XeFG · XeLL) · Official Intel release".to_string()
        }
    } else if is_ar {
        "اختياري (مطلوب لـ XeSS FG / بطاقات Intel) · تنزيل أرشيف Intel XeSS 3.0.2 الرسمي".to_string()
    } else {
        "Optional (for XeSS FG / Intel Arc) · Official Intel XeSS 3.0.2 GitHub release".to_string()
    };
    c.draw_text(
        &xess_sub,
        mr(l, 276.0, 250.0, 620.0, 14.0),
        9.4,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let xess_need = !xess_ok && state.specs.gpu.vendor == GpuVendor::Intel;
    c.flat_button(
        mr(l, 916.0, 238.0, 112.0, 23.0),
        if xess_ok { "XeSS 3.0" } else if is_ar { "تنزيل XeSS" } else { "Get XeSS" },
        if xess_need {
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
        } else {
            flat(C_PANEL, C_BORDER, C_TEXT)
        },
        9.8,
        state.hovered == Some(ControlId::BtnDownloadXess),
        !dl_busy && !upd_busy && !state.game_running,
    );

    // Row 6: Compact WinHTTP Download Progress / Verification Footer (`266..286`)
    match &state.download {
        DownloadState::Running {
            stage_en,
            stage_ar,
            downloaded_bytes,
            total_bytes,
        } => {
            let stage = if is_ar { stage_ar } else { stage_en };
            let dl_mb = (*downloaded_bytes as f64) / (1024.0 * 1024.0);
            let prog_txt = match total_bytes {
                Some(tot) if *tot > 0 => {
                    let tot_mb = (*tot as f64) / (1024.0 * 1024.0);
                    let pct = ((*downloaded_bytes as f64 / *tot as f64) * 100.0).min(100.0);
                    format!("{stage} ({dl_mb:.1}/{tot_mb:.1} MB · {pct:.0}%)")
                }
                _ => format!("{stage} ({dl_mb:.1} MB)"),
            };
            c.draw_text(
                &prog_txt,
                mr(l, 260.0, 267.0, 480.0, 18.0),
                9.2,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                C_GOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                false,
            );
            let bar_bg = mr(l, 748.0, 274.0, 280.0, 4.0);
            c.fill_rect(bar_bg, C_BG);
            let ratio = match total_bytes {
                Some(tot) if *tot > 0 => (*downloaded_bytes as f32 / *tot as f32).clamp(0.05, 1.0),
                _ => 0.35,
            };
            c.fill_rect(mr(l, 748.0, 274.0, 280.0 * ratio, 4.0), C_GOLD);
        }
        DownloadState::Completed {
            msg_en,
            msg_ar,
            warning,
        } => {
            let dot_col = if *warning { C_DOT_WARN } else { C_DOT_OK };
            let txt_col = if *warning { C_GOLD } else { C_DOT_OK };
            c.dot(264.0, 276.0, dot_col);
            c.draw_text(
                if is_ar { msg_ar } else { msg_en },
                mr(l, 276.0, 267.0, 750.0, 18.0),
                9.4,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                txt_col,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                false,
            );
        }
        DownloadState::Cancelled => {
            c.dot(264.0, 276.0, C_GOLD);
            c.draw_text(
                if is_ar {
                    "تم إلغاء العملية."
                } else {
                    "Operation cancelled."
                },
                mr(l, 276.0, 267.0, 750.0, 18.0),
                9.4,
                DWRITE_FONT_WEIGHT_NORMAL,
                C_GOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                false,
            );
        }
        DownloadState::Failed(err) => {
            let err_txt = if is_ar {
                format!("فشلت العملية: {err}")
            } else {
                err.clone()
            };
            c.dot(264.0, 276.0, C_DOT_ERR);
            c.draw_text(
                &err_txt,
                mr(l, 276.0, 267.0, 750.0, 18.0),
                9.4,
                DWRITE_FONT_WEIGHT_NORMAL,
                C_DOT_ERR,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                false,
            );
        }
        DownloadState::Idle => {
            if let Some(warn) = state.amdnr.incomplete_warning(is_ar) {
                c.dot(264.0, 276.0, C_DOT_WARN);
                c.draw_text(
                    warn,
                    mr(l, 276.0, 267.0, 750.0, 18.0),
                    9.4,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    C_GOLD,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    false,
                    false,
                );
            } else {
                c.draw_text(
                    if is_ar {
                        "التنزيل الرسمي يستخدم Windows WinHTTP عبر HTTPS فقط مع التحقق من CRC-32 و PE و SHA-256."
                    } else {
                        "Official downloads use native Windows WinHTTP over HTTPS with CRC-32, PE64 & SHA-256 checks."
                    },
                    mr(l, 260.0, 267.0, 766.0, 18.0),
                    9.2,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    C_TEXT_MUTED,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    false,
                    false,
                );
            }
        }
    }

    // 2. System Health & Maintenance Tools (L1 TDR Guard + L3 Shader Cache Cap/Pruner + NVIDIA DXCache) (`293..394`)
    c.draw_section_kicker(
        244.0,
        294.0,
        320.0,
        16.0,
        if is_ar {
            "صحة النظام وصيانة الشيدرز"
        } else {
            "SYSTEM HEALTH & MAINTENANCE"
        },
        C_GOLD,
    );
    if state.specs.gpu.vendor == GpuVendor::Nvidia {
        let dx_stats = state.health.nvidia_dxcache;
        if let Some(dx_lbl) = dx_stats.compact_label(is_ar) {
            c.draw_text(
                &dx_lbl,
                mr(l, 566.0, 294.0, 280.0, 16.0),
                9.4,
                if dx_stats.needs_rotation() {
                    DWRITE_FONT_WEIGHT_SEMI_BOLD
                } else {
                    DWRITE_FONT_WEIGHT_NORMAL
                },
                if dx_stats.needs_rotation() {
                    C_GOLD
                } else {
                    C_TEXT_SEC
                },
                if is_ar {
                    DWRITE_TEXT_ALIGNMENT_LEADING
                } else {
                    DWRITE_TEXT_ALIGNMENT_TRAILING
                },
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                false,
            );
        }
        let repair_lbl = if state.dxcache_repairing {
            if is_ar {
                "جارٍ إصلاح DXCache..."
            } else {
                "Repairing DXCache..."
            }
        } else if dx_stats.needs_rotation() {
            if is_ar {
                "إصلاح DXCache"
            } else {
                "Repair DXCache"
            }
        } else if is_ar {
            "إصلاح كاش NVIDIA"
        } else {
            "Repair NVIDIA DXCache"
        };
        let repair_style = if dx_stats.needs_maintenance() && !state.dxcache_repairing {
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
        } else {
            flat(C_PANEL, C_BORDER, C_TEXT)
        };
        c.flat_button(
            mr(l, 854.0, 292.0, 190.0, 20.0),
            repair_lbl,
            repair_style,
            9.4,
            state.hovered == Some(ControlId::BtnRepairNvidiaDxCache),
            !state.game_running
                && !state.cache_pruning
                && !state.dxcache_repairing
                && !state.nv_heap_launch_pending
                && !upd_busy,
        );
    }

    let tools_box = mr(l, 244.0, 316.0, 800.0, 78.0);
    c.draw_chamfered_panel(
        tools_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );
    c.hline(244.0, 355.0, 800.0, C_BORDER);

    // Tools Row 1: L1 Windows TDR Guard (`316..355`)
    let tdr_state = state.tdr.state();
    let tdr_ok = state.tdr.is_protected();
    let tdr_can_toggle = state.tdr.can_toggle();
    let tdr_dot = match tdr_state {
        TdrProtectionState::Protected | TdrProtectionState::Disabled => C_DOT_OK,
        TdrProtectionState::Unknown => C_DOT_OFF,
        TdrProtectionState::Default | TdrProtectionState::Custom(_) => C_DOT_WARN,
    };
    c.dot(264.0, 335.5, tdr_dot);
    c.draw_text(
        if is_ar { "حماية GPU TDR" } else { "Windows TDR Guard" },
        mr(l, 276.0, 320.0, 168.0, 16.0),
        11.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let tdr_pill = state.tdr.status_pill(is_ar);
    c.draw_text(
        &tdr_pill,
        mr(l, 450.0, 320.0, 220.0, 16.0),
        9.8,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        if tdr_ok {
            C_DOT_OK
        } else if tdr_state == TdrProtectionState::Unknown {
            C_TEXT_MUTED
        } else {
            C_GOLD
        },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let tdr_sub = state.tdr.detail_line(is_ar);
    c.draw_text(
        &tdr_sub,
        mr(l, 276.0, 336.0, 560.0, 15.0),
        9.4,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let (tdr_btn_lbl, tdr_btn_style) = match tdr_state {
        TdrProtectionState::Disabled => (
            if is_ar { "TdrLevel=0 (يدوي)" } else { "TdrLevel=0 (Manual)" },
            flat(C_PANEL, C_BORDER, C_TEXT_MUTED),
        ),
        TdrProtectionState::Unknown => (
            if is_ar { "غير متاح" } else { "Unavailable" },
            flat(C_PANEL, C_BORDER, C_TEXT_MUTED),
        ),
        TdrProtectionState::Protected => (
            if is_ar { "استعادة الافتراضي (UAC)" } else { "Restore Default (UAC)" },
            flat(C_PANEL, C_BORDER, C_TEXT),
        ),
        TdrProtectionState::Default | TdrProtectionState::Custom(_) => (
            if is_ar { "تفعيل حماية 10ث (UAC)" } else { "Set 10s TDR Guard (UAC)" },
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
        ),
    };
    c.flat_button(
        mr(l, 846.0, 323.0, 182.0, 25.0),
        tdr_btn_lbl,
        tdr_btn_style,
        9.8,
        state.hovered == Some(ControlId::BtnToggleTdrGuard),
        !state.game_running && !upd_busy && tdr_can_toggle,
    );

    // Tools Row 2: L3 Shader Cache Cap & Auto-Pruner (`355..394`)
    let cap = state.tweaks.shader_cache_cap;
    let over_cap = state.cache_stats.exceeds_cap(cap);
    c.dot(264.0, 374.5, if over_cap { C_DOT_WARN } else { C_DOT_OK });
    let cache_sz = format_gb_short(state.cache_stats.total_bytes);
    let cache_title = if is_ar {
        format!("كاش الشيدرز: \u{2066}{cache_sz}\u{2069}")
    } else {
        format!("Shader Cache: {cache_sz}")
    };
    c.draw_text(
        &cache_title,
        mr(l, 276.0, 359.0, 376.0, 16.0),
        11.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        if over_cap { C_GOLD } else { C_TEXT },
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    c.draw_text(
        if is_ar {
            "يحذف أقدم الملفات المؤقتة فقط · يحمي warm-manifest والتخزينات دائماً"
        } else {
            "Prunes oldest loose cache only · Warm manifest & saves always protected"
        },
        mr(l, 276.0, 375.0, 376.0, 15.0),
        9.2,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    for (opt, cid, x, w) in [
        (ShaderCacheCap::Off, ControlId::BtnCacheCapOff, 662.0f32, 54.0f32),
        (ShaderCacheCap::Gb10, ControlId::BtnCacheCap10, 722.0, 56.0),
        (ShaderCacheCap::Gb15, ControlId::BtnCacheCap15, 784.0, 56.0),
        (ShaderCacheCap::Gb20, ControlId::BtnCacheCap20, 846.0, 56.0),
    ] {
        let sel = cap == opt;
        c.flat_button(
            mr(l, x, 362.0, w, 24.0),
            opt.label(is_ar),
            if sel {
                flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
            } else {
                flat(C_PANEL, C_BORDER, C_TEXT_SEC)
            },
            9.6,
            state.hovered == Some(cid),
            !state.game_running && !state.cache_pruning && !upd_busy,
        );
    }
    c.flat_button(
        mr(l, 910.0, 362.0, 118.0, 24.0),
        if state.cache_pruning {
            if is_ar { "جارٍ التنظيف..." } else { "Pruning..." }
        } else if is_ar {
            "تنظيف الآن"
        } else {
            "Prune Now"
        },
        if over_cap && !state.cache_pruning {
            flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD)
        } else {
            flat(C_PANEL, C_BORDER, C_TEXT)
        },
        9.6,
        state.hovered == Some(ControlId::BtnPruneCacheNow),
        !state.game_running && !state.cache_pruning && !upd_busy && cap != ShaderCacheCap::Off,
    );

    // 3. Built-In Live Engine Log / Journal Viewer Card (`400..556`)
    c.draw_section_kicker(
        244.0,
        403.0,
        264.0,
        16.0,
        if is_ar {
            "سجل المحرك الأخير"
        } else {
            "RECENT ENGINE LOG / JOURNAL"
        },
        C_CYAN,
    );
    if let Some(src) = &state.recent_log.source_name {
        c.draw_status_badge(
            mr(l, 514.0, 402.0, 152.0, 18.0),
            src,
            C_CYAN,
            C_CYAN_SOFT,
            rgba(90, 212, 216, 0.35),
            8.6,
            true,
        );
    }
    c.flat_button(
        mr(l, 676.0, 400.0, 112.0, 22.0),
        if is_ar { "حزمة دعم" } else { "Export ZIP" },
        flat(C_GOLD_SUBTLE_BG, C_GOLD, C_GOLD),
        9.4,
        state.hovered == Some(ControlId::BtnExportSupportZip),
        true,
    );
    c.flat_button(
        mr(l, 794.0, 400.0, 142.0, 22.0),
        if is_ar {
            "نسخ التشخيص"
        } else {
            "Copy Summary"
        },
        flat(C_PANEL, C_BORDER, C_CYAN),
        9.4,
        state.hovered == Some(ControlId::BtnCopyDiagSummary),
        true,
    );
    c.flat_button(
        mr(l, 942.0, 400.0, 102.0, 22.0),
        if is_ar { "فتح اللوق" } else { "Open Logs" },
        flat(C_PANEL, C_BORDER, C_TEXT_SEC),
        9.4,
        state.hovered == Some(ControlId::BtnJournalOpenLogs),
        true,
    );

    let journal_box = mr(l, 244.0, 426.0, 800.0, 130.0);
    c.draw_chamfered_panel(
        journal_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_TERMINAL,
        C_BORDER,
        1.0,
        true,
    );
    c.fill_rect(mr(l, 244.0, 426.0, 2.5, 130.0), rgba(90, 212, 216, 0.55));

    if state.recent_log.entries.is_empty() {
        c.draw_text(
            if is_ar {
                "لا توجد سجلات محرك حتى الآن — ستظهر آخر سطور play.log هنا تلقائياً بعد أول تشغيل."
            } else {
                "No engine logs recorded yet — recent play.log entries will appear here automatically after launch."
            },
            mr(l, 260.0, 426.0, 768.0, 130.0),
            10.2,
            DWRITE_FONT_WEIGHT_NORMAL,
            C_TEXT_MUTED,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
            false,
        );
    } else {
        let max_visible = 10usize;
        let skip = state.recent_log.entries.len().saturating_sub(max_visible);
        let pitch = 12.0;
        let start_y = 431.0;
        for (idx, entry) in state.recent_log.entries.iter().skip(skip).enumerate() {
            let line_col = match entry.level {
                LogLineLevel::Error => C_DOT_ERR,
                LogLineLevel::Warn => C_GOLD,
                LogLineLevel::Info => rgba(168, 178, 194, 1.0),
            };
            let line_rect = D2D_RECT_F {
                left: journal_box.left + 12.0,
                top: start_y + (idx as f32) * pitch,
                right: journal_box.right - 14.0,
                bottom: start_y + ((idx + 1) as f32) * pitch,
            };
            c.draw_mono_text(
                &entry.text,
                line_rect,
                8.8,
                DWRITE_FONT_WEIGHT_NORMAL,
                line_col,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
        }
    }

    // 4. About, GPLv3 Credits & Safe Built-In Uninstaller (`563..661`)
    c.draw_section_kicker(
        244.0,
        563.0,
        360.0,
        15.0,
        if is_ar {
            "حول LivingPrism وإلغاء التثبيت"
        } else {
            "ABOUT, CREDITS & UNINSTALL"
        },
        C_GOLD,
    );

    let about_box = mr(l, 244.0, 581.0, 800.0, 80.0);
    c.draw_chamfered_panel(
        about_box,
        10.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL_DIM,
        C_BORDER,
        1.0,
        true,
    );
    c.hline(244.0, 602.0, 800.0, C_BORDER);
    c.hline(244.0, 623.0, 800.0, C_BORDER);

    // About Row 1: Workspace (`581..602`)
    let ws_val = format!(
        "{} · {}",
        state.health.workspace_mode.label(is_ar),
        state.root.display()
    );
    draw_about_row(
        c,
        581.0,
        21.0,
        if is_ar { "مساحة العمل" } else { "Workspace" },
        &ws_val,
        true,
    );

    // About Row 2: Respectful Upstream GPL-3.0 Community Credits & License (`602..623`)
    draw_about_row(
        c,
        602.0,
        21.0,
        if is_ar {
            "الشكر والترخيص"
        } else {
            "Credits & License"
        },
        "LarpCity · VIctory · Darner · XCL · Kelvaroq · XEL · AMDNR · XeSS · GPL-3.0",
        true,
    );

    // About Row 3: Safe Built-In Uninstaller (`623..661`)
    c.draw_text(
        if is_ar {
            "إلغاء تثبيت LivingPrism"
        } else {
            "Uninstall LivingPrism"
        },
        mr(l, 262.0, 626.0, 420.0, 16.0),
        11.0,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    c.draw_text(
        if is_ar {
            "ملفات اللعبة وتخزيناتك (مجلد data و save-backups) لن يتم المساس بها نهائياً."
        } else {
            "Game files, Saves (data\\) & save-backups\\ will NOT be touched."
        },
        mr(l, 262.0, 642.0, 610.0, 15.0),
        9.4,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    c.flat_button(
        mr(l, 898.0, 628.0, 130.0, 26.0),
        if is_ar {
            "إلغاء التثبيت..."
        } else {
            "Uninstall..."
        },
        flat(C_DANGER_BG, C_DANGER_BORDER, C_DOT_ERR),
        10.2,
        state.hovered == Some(ControlId::BtnUninstall),
        !state.game_running
            && !dl_busy
            && !upd_busy
            && !state.cache_pruning
            && !state.dxcache_repairing
            && !state.nv_heap_launch_pending,
    );
}

fn draw_about_row(
    c: &Canvas<'_>,
    y: f32,
    h: f32,
    label: &str,
    value: &str,
    force_val_ltr: bool,
) {
    let l = c.lang;
    let is_ar = l == Lang::Ar;
    c.draw_text(
        label,
        mr(l, 262.0, y, 160.0, h),
        10.2,
        DWRITE_FONT_WEIGHT_NORMAL,
        C_TEXT_SEC,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
    let val_align = if is_ar && force_val_ltr {
        DWRITE_TEXT_ALIGNMENT_LEADING
    } else {
        DWRITE_TEXT_ALIGNMENT_TRAILING
    };
    c.draw_text(
        value,
        mr(l, 430.0, y, 598.0, h),
        10.2,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        val_align,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        force_val_ltr,
    );
}

fn draw_toast(c: &Canvas<'_>, lang: Lang, toast: &Toast) {
    let accent = match toast.kind {
        ToastKind::Success => C_DOT_OK,
        ToastKind::Warning => C_GOLD,
        ToastKind::Error => C_DOT_ERR,
    };
    let rect = mr(lang, 244.0, 636.0, 800.0, 32.0);
    c.draw_chamfered_panel(
        rect,
        7.0,
        ChamferCorners::TOP_RIGHT,
        C_PANEL,
        C_BORDER_STRONG,
        1.0,
        true,
    );
    c.fill_rect(mr(lang, 244.0, 636.0, 3.0, 32.0), accent);
    c.draw_text(
        &toast.text,
        mr(lang, 258.0, 636.0, 774.0, 32.0),
        10.6,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        C_TEXT,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
        false,
    );
}

// ============================================================================
// Compact Editorial Formatting Helpers
// ============================================================================

fn preset_editorial_title(preset: Preset, is_ar: bool) -> &'static str {
    match (preset, is_ar) {
        (Preset::MaxFps, false) => "Performance",
        (Preset::Balanced, false) => "Balanced",
        (Preset::UltraRr, false) => "Ultra + RR",
        (Preset::MaxFps, true) => "الأداء",
        (Preset::Balanced, true) => "متوازن",
        (Preset::UltraRr, true) => "ألترا + RR",
    }
}

pub fn preset_factual_summary(
    specs: &SystemSpecs,
    preset: Preset,
    amdnr: &AmdnrStatus,
    is_ar: bool,
) -> String {
    let rec = recommend(specs, preset, amdnr);
    let find = |sec: &str, key: &str| -> &str {
        rec.settings_ini
            .iter()
            .rev()
            .find(|(s, k, _)| s.eq_ignore_ascii_case(sec) && k.eq_ignore_ascii_case(key))
            .map(|(_, _, v)| v.as_str())
            .unwrap_or("")
    };
    let upscaler = find("picture", "upscaler").to_ascii_uppercase();
    let mode = title_case_mode(find("picture", "upscaler_mode"), is_ar);
    let rr_on = find("picture", "ray_reconstruction").eq_ignore_ascii_case("on");
    let latency = if find("picture", "reflex").eq_ignore_ascii_case("on") {
        " · Reflex"
    } else if find("picture", "antilag2").eq_ignore_ascii_case("on") {
        " · Anti-Lag 2"
    } else {
        ""
    };
    if rr_on {
        if specs.gpu.vendor == GpuVendor::Amd {
            let rr_name = rec
                .amdnr_mode
                .map(|m| m.label_en())
                .unwrap_or("FSR-RR");
            if is_ar {
                format!("{rr_name} · {mode} · إضاءة عالية")
            } else {
                format!("{rr_name} · {mode} · High GI")
            }
        } else {
            format!("DLSS-RR · {mode} · Reflex")
        }
    } else {
        let tier = match preset {
            Preset::MaxFps => if is_ar { "سريع" } else { "Fast" },
            Preset::Balanced => if is_ar { "عالي" } else { "High" },
            Preset::UltraRr => if is_ar { "ألترا" } else { "Ultra" },
        };
        format!("{upscaler} {mode} · {tier}{latency}")
    }
}

pub fn title_case_mode(raw: &str, is_ar: bool) -> &'static str {
    match (raw.trim().to_ascii_lowercase().as_str(), is_ar) {
        ("ultra quality", false) => "Ultra Quality",
        ("ultra quality", true) => "فائق الجودة",
        ("quality", false) => "Quality",
        ("quality", true) => "جودة",
        ("balanced", false) => "Balanced",
        ("balanced", true) => "متوازن",
        ("performance", false) => "Performance",
        ("performance", true) => "أداء",
        ("ultra performance", false) => "Ultra Performance",
        ("ultra performance", true) => "أداء فائق",
        ("native", false) => "Native",
        ("native", true) => "أصلي",
        (_, true) => "جودة",
        (_, false) => "Quality",
    }
}

fn format_u64_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn compact_gpu_name(name: &str) -> String {
    name.replace("AMD Radeon(TM) ", "")
        .replace("AMD Radeon ", "")
        .replace("NVIDIA GeForce ", "")
        .replace("Intel(R) ", "")
        .replace("(TM)", "")
        .trim()
        .to_string()
}

fn compact_cpu_short(brand: &str) -> String {
    let mut s = brand
        .replace("AMD ", "")
        .replace("Intel(R) Core(TM) ", "")
        .replace("Intel(R) ", "")
        .replace(" 8-Core Processor", "")
        .replace(" 12-Core Processor", "")
        .replace(" 16-Core Processor", "")
        .replace(" 6-Core Processor", "")
        .replace(" Processor", "")
        .trim()
        .to_string();
    if s.chars().count() > 22 {
        s = s.chars().take(22).collect();
    }
    s
}

pub fn compact_cpu_name(brand: &str, threads: usize, is_x3d: bool) -> String {
    let s = compact_cpu_short(brand);
    if is_x3d {
        format!("{s} ({threads}T)")
    } else {
        format!("{s} · {threads}T")
    }
}

// ============================================================================
// Headless WIC Offscreen PNG Snapshot Renderer (STRICTLY READ-ONLY on root!)
// ============================================================================

pub fn render_snapshot_png(root: &Path, lang: Lang, out_png: &Path) -> Result<(), String> {
    render_snapshot_png_tab(root, lang, ActiveTab::Play, out_png)
}

pub fn render_snapshot_png_tab(
    root: &Path,
    lang: Lang,
    tab: ActiveTab,
    out_png: &Path,
) -> Result<(), String> {
    if let Some(parent) = out_png.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating output dir {}: {e}", parent.display()))?;
    }

    let hr_com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let uninit = hr_com.is_ok();

    let result = (|| -> Result<(), String> {
        let state = UiState::load_read_only_with_tab(root.to_path_buf(), lang, tab);

        let wic: IWICImagingFactory = unsafe {
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| format!("WIC factory failed: {e}"))?;

        let width = LOGICAL_W as u32;
        let height = LOGICAL_H as u32;
        let bitmap: IWICBitmap = unsafe {
            wic.CreateBitmap(
                width,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )
        }
        .map_err(|e| format!("WIC CreateBitmap failed: {e}"))?;

        let opts = D2D1_FACTORY_OPTIONS {
            debugLevel: D2D1_DEBUG_LEVEL_NONE,
        };
        let d2d: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&opts)) }
                .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;

        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
            .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let rt: ID2D1RenderTarget = unsafe { d2d.CreateWicBitmapRenderTarget(&bitmap, &rt_props) }
            .map_err(|e| format!("CreateWicBitmapRenderTarget failed: {e}"))?;

        unsafe {
            rt.BeginDraw();
            render_scene(&rt, &d2d, &dw, &state, true);
            rt.EndDraw(None, None)
                .map_err(|e| format!("Direct2D EndDraw failed: {e}"))?;
        }

        let stream = unsafe { wic.CreateStream() }
            .map_err(|e| format!("WIC CreateStream failed: {e}"))?;
        let h_out = HSTRING::from(out_png.as_os_str());
        unsafe { stream.InitializeFromFilename(&h_out, GENERIC_WRITE.0) }
            .map_err(|e| format!("WIC InitializeFromFilename failed: {e}"))?;

        let encoder = unsafe { wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()) }
            .map_err(|e| format!("WIC CreateEncoder failed: {e}"))?;
        unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }
            .map_err(|e| format!("WIC encoder.Initialize failed: {e}"))?;

        let mut frame = None;
        let mut bag = None;
        unsafe { encoder.CreateNewFrame(&mut frame, &mut bag) }
            .map_err(|e| format!("WIC CreateNewFrame failed: {e}"))?;
        let frame = frame.ok_or_else(|| "WIC CreateNewFrame returned None".to_string())?;
        unsafe { frame.Initialize(bag.as_ref()) }
            .map_err(|e| format!("WIC frame.Initialize failed: {e}"))?;
        unsafe { frame.SetSize(width, height) }
            .map_err(|e| format!("WIC frame.SetSize failed: {e}"))?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        unsafe { frame.SetPixelFormat(&mut fmt) }
            .map_err(|e| format!("WIC frame.SetPixelFormat failed: {e}"))?;
        unsafe { frame.WriteSource(&bitmap, std::ptr::null()) }
            .map_err(|e| format!("WIC frame.WriteSource failed: {e}"))?;
        unsafe { frame.Commit() }.map_err(|e| format!("WIC frame.Commit failed: {e}"))?;
        unsafe { encoder.Commit() }.map_err(|e| format!("WIC encoder.Commit failed: {e}"))?;

        Ok(())
    })();

    if uninit {
        unsafe { CoUninitialize() };
    }
    result
}

// ============================================================================
// Live Native Win32 + Direct2D Application Window (Zero-VRAM CachedSurface)
// ============================================================================

struct CachedSurface {
    width: u32,
    height: u32,
    dpi: u32,
    bitmap: IWICBitmap,
    rt: ID2D1RenderTarget,
    pixels: Vec<u8>,
}

#[derive(Debug, Clone)]
enum RuntimeDownloadJob {
    SetupMissing {
        vendor: GpuVendor,
        include_dlss: bool,
    },
    AgilitySdk,
    FsrRuntime,
    DlssRuntime,
    XessRuntime,
    ImportAmdnr(PathBuf),
}

/// Deferred Win32 / Shell / modal operations executed strictly AFTER `&mut AppWindow` is dropped
/// so synchronous window-message re-entrancy can NEVER create aliased `&mut AppWindow` references.
enum PostWindowOp {
    None,
    StartAnimTimer,
    BrowseGameDir(Option<PathBuf>),
    BrowseImportAmdnr,
    ImportSaveLatest,
    BrowseImportSave,
    RestoreSaveBackup(String),
    ApplyNvidiaHeap2048(PathBuf),
    PromptNvidiaHeapAndLaunch,
    ToggleTdrGuard(bool),
    OpenLogs(PathBuf),
    OpenCrashReport(PathBuf, Option<PathBuf>),
    RevealSupportZip(PathBuf, PathBuf),
    OpenUrl(String),
    OpenReleaseNotes(String),
    FetchAndOpenAmdnrRelease,
    ConfirmUninstall,
    Minimize,
    HideForGame,
    Restore,
    Close,
}

#[derive(Default)]
struct UpdateCheckSync {
    busy: bool,
    manual: bool,
}

struct NvHeapBusyGuard {
    active_count: Arc<AtomicUsize>,
}

impl NvHeapBusyGuard {
    fn acquire(active_count: Arc<AtomicUsize>) -> Self {
        active_count.fetch_add(1, Ordering::AcqRel);
        Self { active_count }
    }
}

impl Drop for NvHeapBusyGuard {
    fn drop(&mut self) {
        self.active_count.fetch_sub(1, Ordering::AcqRel);
    }
}

struct AppWindow {
    hwnd: HWND,
    live_hwnd: Arc<Mutex<Option<isize>>>,
    dpi: u32,
    tracking_mouse: bool,
    wic: IWICImagingFactory,
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    surface: Option<CachedSurface>,
    state: UiState,
    anim: AnimState,
    cli_root: Option<PathBuf>,
    pending_relaunch: Option<(PathBuf, Option<PathBuf>)>,
    exit_rx: Option<Receiver<i32>>,
    dl_state_shared: Arc<Mutex<DownloadState>>,
    dl_cancel: Arc<AtomicBool>,
    update_check_result: Arc<Mutex<Option<Result<UpdateCheckResult, String>>>>,
    update_check_sync: Arc<Mutex<UpdateCheckSync>>,
    update_check_cancel: Arc<AtomicBool>,
    update_progress_shared: Arc<Mutex<UpdateUiState>>,
    update_apply_result: Arc<Mutex<Option<Result<ApplyUpdateReport, String>>>>,
    update_apply_cancel: Arc<AtomicBool>,
    update_committing: Arc<AtomicBool>,
    update_apply_handle: Option<thread::JoinHandle<()>>,
    cache_stats_shared: Arc<Mutex<ShaderCacheStats>>,
    nv_dxcache_shared: Arc<Mutex<NvidiaDxCacheStats>>,
    cache_prune_result: Arc<Mutex<Option<Result<PruneReport, String>>>>,
    dxcache_repair_result: Arc<Mutex<Option<NvidiaDxCacheRepairReport>>>,
    cache_scan_busy: Arc<AtomicBool>,
    cache_scan_pending: Arc<AtomicBool>,
    cache_scan_gen: Arc<AtomicUsize>,
    cache_prune_busy: Arc<AtomicBool>,
    dxcache_repair_busy: Arc<AtomicBool>,
}

impl AppWindow {
    fn ensure_surface(&mut self, w: u32, h: u32) -> Option<&mut CachedSurface> {
        let w = w.max(1);
        let h = h.max(1);
        let needs_new = match &self.surface {
            Some(s) => s.width != w || s.height != h || s.dpi != self.dpi,
            None => true,
        };
        if needs_new {
            let bitmap = unsafe {
                self.wic.CreateBitmap(
                    w,
                    h,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapCacheOnLoad,
                )
            }
            .ok()?;
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi as f32,
                dpiY: self.dpi as f32,
                ..Default::default()
            };
            let rt = unsafe { self.d2d.CreateWicBitmapRenderTarget(&bitmap, &rt_props) }.ok()?;
            let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
            self.surface = Some(CachedSurface {
                width: w,
                height: h,
                dpi: self.dpi,
                bitmap,
                rt,
                pixels: vec![0u8; byte_len],
            });
        }
        self.surface.as_mut()
    }

    fn paint_to_hdc(&mut self, hdc: HDC) {
        if hdc.is_invalid() {
            return;
        }
        let mut rc = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut rc) };
        let w = rc.right.saturating_sub(rc.left).max(0) as u32;
        let h = rc.bottom.saturating_sub(rc.top).max(0) as u32;
        self.paint_to_hdc_sized(hdc, w, h);
    }

    fn paint_to_hdc_sized(&mut self, hdc: HDC, w: u32, h: u32) {
        if hdc.is_invalid() || w == 0 || h == 0 {
            return;
        }
        let Some(stride) = w.checked_mul(4) else {
            return;
        };
        let Ok(bi_w) = i32::try_from(w) else {
            return;
        };
        let Some(bi_h_neg) = i32::try_from(h).ok().and_then(i32::checked_neg) else {
            return;
        };
        let d2d = self.d2d.clone();
        let dw = self.dw.clone();
        let render_anim = self.anim.current_render_anim(self.state.active_tab);
        if self.ensure_surface(w, h).is_none() {
            return;
        }
        let Some(surf) = self.surface.as_mut() else {
            return;
        };
        unsafe {
            surf.rt.BeginDraw();
            render_scene_animated(&surf.rt, &d2d, &dw, &self.state, true, render_anim);
            if surf.rt.EndDraw(None, None).is_err() {
                self.surface = None;
                return;
            }
        }
        if unsafe {
            surf.bitmap
                .CopyPixels(std::ptr::null(), stride, &mut surf.pixels)
        }
        .is_err()
        {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bi_w,
                biHeight: bi_h_neg,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default()],
        };
        unsafe {
            let _ = SetDIBitsToDevice(
                hdc,
                0,
                0,
                w,
                h,
                0,
                0,
                0,
                h,
                surf.pixels.as_ptr() as *const core::ffi::c_void,
                &bmi,
                DIB_RGB_COLORS,
            );
        }
    }

    fn client_to_dip(&self, px_x: i32, px_y: i32) -> (f32, f32) {
        let scale = (self.dpi.max(96) as f32) / 96.0;
        ((px_x as f32) / scale, (px_y as f32) / scale)
    }

    fn hit_test_nc(&self, client_x: i32, client_y: i32) -> u32 {
        let (x, y) = self.client_to_dip(client_x, client_y);
        classify_nchittest(self.state.lang, x, y)
    }

    fn on_mouse_move(&mut self, px_x: i32, px_y: i32) -> (bool, bool) {
        let needs_track = !self.tracking_mouse;
        let (x, y) = self.client_to_dip(px_x, px_y);
        let next = self
            .state
            .hit_boxes()
            .into_iter()
            .find(|b| b.enabled && pt_in_rect(x, y, b.rect))
            .map(|b| b.id);
        let needs_inv = if next != self.state.hovered {
            self.state.hovered = next;
            true
        } else {
            false
        };
        (needs_track, needs_inv)
    }

    fn on_mouse_leave(&mut self) -> bool {
        self.tracking_mouse = false;
        self.state.hovered.take().is_some()
    }

    fn on_click(&mut self, px_x: i32, px_y: i32) -> (bool, PostWindowOp) {
        let (x, y) = self.client_to_dip(px_x, px_y);
        let hit = self
            .state
            .hit_boxes()
            .into_iter()
            .find(|b| b.enabled && pt_in_rect(x, y, b.rect))
            .map(|b| b.id);
        let Some(id) = hit else {
            return (false, PostWindowOp::None);
        };
        let op = self.handle_action(id);
        (true, op)
    }

    fn set_toast(&mut self, kind: ToastKind, en: impl Into<String>, ar: impl Into<String>) {
        let text = match self.state.lang {
            Lang::En => en.into(),
            Lang::Ar => ar.into(),
        };
        self.state.toast = Some(Toast { kind, text });
    }

    fn switch_tab(&mut self, tab: ActiveTab) -> PostWindowOp {
        if self.state.active_tab == tab {
            return PostWindowOp::None;
        }
        self.state.active_tab = tab;
        self.state.hovered = None;
        self.anim.trigger_tab(tab);
        if tab == ActiveTab::Runtime {
            self.trigger_async_cache_scan();
        }
        PostWindowOp::StartAnimTimer
    }

    fn trigger_async_cache_scan(&self) {
        spawn_cache_scan(
            self.state.root.clone(),
            self.state.specs.gpu.vendor,
            self.state.specs.ram_total_mb,
            Arc::clone(&self.live_hwnd),
            Arc::clone(&self.cache_stats_shared),
            Arc::clone(&self.nv_dxcache_shared),
            Arc::clone(&self.cache_scan_busy),
            Arc::clone(&self.cache_scan_pending),
            Arc::clone(&self.cache_scan_gen),
        );
    }

    /// Dekker `SeqCst` handshake with `CommittingGuard`: returns `true` when cancelling is safe
    /// (the apply worker is guaranteed to observe `cancel == true` before touching disk), or
    /// `false` if the worker has already entered Phase 2 commit / self-swap (showing a wait toast).
    fn request_update_cancel_if_not_committing(&mut self) -> bool {
        if self.update_committing.load(Ordering::SeqCst) {
            self.set_toast(
                ToastKind::Warning,
                "Finishing update commit — please wait...",
                "جارٍ إتمام التحديث — يُرجى الانتظار...",
            );
            return false;
        }
        self.update_apply_cancel.store(true, Ordering::SeqCst);
        if self.state.is_updating() && self.update_committing.load(Ordering::SeqCst) {
            self.set_toast(
                ToastKind::Warning,
                "Finishing update commit — please wait...",
                "جارٍ إتمام التحديث — يُرجى الانتظار...",
            );
            return false;
        }
        true
    }

    fn handle_action(&mut self, id: ControlId) -> PostWindowOp {
        match id {
            ControlId::BtnWinMin => {
                self.state.hovered = None;
                PostWindowOp::Minimize
            }
            ControlId::BtnWinClose => {
                self.state.hovered = None;
                if !self.request_update_cancel_if_not_committing() {
                    return PostWindowOp::None;
                }
                self.dl_cancel.store(true, Ordering::Release);
                self.update_check_cancel.store(true, Ordering::Release);
                PostWindowOp::Close
            }
            ControlId::NavPlay => self.switch_tab(ActiveTab::Play),
            ControlId::NavGraphics => self.switch_tab(ActiveTab::Graphics),
            ControlId::NavMods => self.switch_tab(ActiveTab::Mods),
            ControlId::NavRuntime => self.switch_tab(ActiveTab::Runtime),
            ControlId::BtnLang => {
                self.state.toggle_lang_with_hint();
                PostWindowOp::None
            }
            ControlId::BtnOpenLogs | ControlId::BtnJournalOpenLogs => {
                PostWindowOp::OpenLogs(self.state.root.clone())
            }
            ControlId::BtnOpenCrashReport => PostWindowOp::OpenCrashReport(
                self.state.root.clone(),
                self.state.last_triage.source_file.clone(),
            ),
            ControlId::BtnDismissCrashBanner => {
                self.state.crash_banner_dismissed = true;
                PostWindowOp::None
            }
            ControlId::BtnExportSupportZip => {
                let ctx = SupportBundleContext {
                    specs: &self.state.specs,
                    mem_commit: &self.state.mem_commit,
                    tdr: &self.state.tdr,
                    health: &self.state.health,
                    amdnr: &self.state.amdnr,
                    gfx: &self.state.gfx,
                    cache_stats: &self.state.cache_stats,
                    last_triage: &self.state.last_triage,
                };
                match build_support_bundle_zip(&self.state.root, &ctx) {
                    Ok(zip_path) => {
                        let fname = zip_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("LivingPrism-Support.zip")
                            .to_string();
                        self.set_toast(
                            ToastKind::Success,
                            format!("Support bundle saved: {fname}"),
                            format!("تم حفظ حزمة الدعم: \u{2066}{fname}\u{2069}"),
                        );
                        PostWindowOp::RevealSupportZip(self.state.root.clone(), zip_path)
                    }
                    Err(e) => {
                        self.set_toast(
                            ToastKind::Error,
                            format!("Could not export support bundle: {e}"),
                            format!("تعذّر حفظ حزمة الدعم: {e}"),
                        );
                        PostWindowOp::None
                    }
                }
            }
            ControlId::BtnCopyDiagSummary => {
                let summary = self.state.format_diagnostic_summary();
                match copy_text_to_clipboard(&summary) {
                    Ok(()) => self.set_toast(
                        ToastKind::Success,
                        "Diagnostic summary & recent engine log copied to clipboard.",
                        "تم نسخ ملخص التشخيص وآخر سجل للمحرك إلى الحافظة.",
                    ),
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        format!("Could not copy to clipboard: {e}"),
                        format!("تعذّر النسخ إلى الحافظة: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnRollback | ControlId::BtnGfxRollback => {
                if self.state.is_updating() {
                    return PostWindowOp::None;
                }
                match rollback_latest(&self.state.root) {
                    Ok(rep) => {
                        self.state.refresh_from_disk();
                        let n = rep.restored_files.len();
                        self.set_toast(
                            ToastKind::Success,
                            format!("Restored {n} file(s) from backup {}.", rep.backup_id),
                            format!("تم استرجاع {n} ملف(ات) من النسخة {}.", rep.backup_id),
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("فشل الاسترجاع: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnPresetMaxFps => {
                self.state.select_preset(Preset::MaxFps);
                PostWindowOp::None
            }
            ControlId::BtnPresetBalanced => {
                self.state.select_preset(Preset::Balanced);
                PostWindowOp::None
            }
            ControlId::BtnPresetUltraRr => {
                self.state.select_preset(Preset::UltraRr);
                PostWindowOp::None
            }
            ControlId::BtnApplySmart => {
                match apply_recommendation(
                    &self.state.root,
                    &self.state.recommendation,
                    &self.state.amdnr,
                ) {
                    Ok(rep) => {
                        self.state.refresh_from_disk();
                        let n = rep.updated_files.len();
                        self.set_toast(
                            ToastKind::Success,
                            format!("Preset applied ({n} files updated, backup saved)."),
                            format!("تم تطبيق الإعدادات ({n} ملفات مع نسخة احتياطية)."),
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("فشل تطبيق الإعدادات: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnGfxPresetMaxFps => {
                self.state.stage_graphics_preset(Preset::MaxFps);
                PostWindowOp::None
            }
            ControlId::BtnGfxPresetBalanced | ControlId::BtnGfxRecommended => {
                self.state.stage_graphics_preset(Preset::Balanced);
                PostWindowOp::None
            }
            ControlId::BtnGfxPresetUltraRr => {
                self.state.stage_graphics_preset(Preset::UltraRr);
                PostWindowOp::None
            }
            ControlId::GfxStepPrev(setting) => {
                if self
                    .state
                    .gfx
                    .step(setting, -1, &self.state.specs, &self.state.amdnr)
                {
                    self.state.gfx_dirty = true;
                }
                PostWindowOp::None
            }
            ControlId::GfxStepNext(setting) => {
                if self
                    .state
                    .gfx
                    .step(setting, 1, &self.state.specs, &self.state.amdnr)
                {
                    self.state.gfx_dirty = true;
                }
                PostWindowOp::None
            }
            ControlId::BtnGfxApply => {
                match apply_graphics_settings(
                    &self.state.root,
                    &self.state.gfx,
                    &self.state.specs,
                    &self.state.amdnr,
                ) {
                    Ok(rep) => {
                        self.state.refresh_from_disk();
                        let n = rep.updated_files.len();
                        self.set_toast(
                            ToastKind::Success,
                            format!("Graphics settings saved ({n} files updated, backup created)."),
                            format!("تم حفظ إعدادات الرسوميات ({n} ملفات مع نسخة احتياطية)."),
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("فشل حفظ الرسوميات: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnGetAmdnr => PostWindowOp::OpenUrl(AMDNR_OFFICIAL_URL.to_string()),
            ControlId::BtnToggleLivingVice => {
                if self.state.is_updating() {
                    return PostWindowOp::None;
                }
                match toggle_living_vice(&self.state.root) {
                    Ok(next) => {
                        self.state.refresh_from_disk();
                        let on = next == AddonState::Enabled;
                        self.set_toast(
                            ToastKind::Success,
                            if on {
                                "LivingVice enabled."
                            } else {
                                "LivingVice disabled."
                            },
                            if on {
                                "تم تفعيل LivingVice."
                            } else {
                                "تم إيقاف LivingVice."
                            },
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("تعذّر تبديل LivingVice: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnToggleArabicVice => {
                if self.state.is_updating() {
                    return PostWindowOp::None;
                }
                match toggle_arabic_vice(&self.state.root) {
                    Ok(on) => {
                        self.state.refresh_from_disk();
                        let guard = self.state.addons.hijazi_subs_present;
                        self.set_toast(
                            ToastKind::Success,
                            if on && guard {
                                "ArabicVice enabled (HijaziSubs guard active)."
                            } else if on {
                                "ArabicVice enabled (backup saved)."
                            } else {
                                "ArabicVice disabled (backup saved)."
                            },
                            if on && guard {
                                "تم تفعيل ArabicVice (حماية HijaziSubs نشطة)."
                            } else if on {
                                "تم تفعيل ArabicVice (مع حفظ نسخة احتياطية)."
                            } else {
                                "تم إيقاف ArabicVice (مع حفظ نسخة احتياطية)."
                            },
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("تعذّر تبديل ArabicVice: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnCycleFont => {
                if self.state.is_updating() {
                    return PostWindowOp::None;
                }
                match cycle_arabic_vice_font(&self.state.root) {
                    Ok(font) => {
                        self.state.refresh_from_disk();
                        self.set_toast(
                            ToastKind::Success,
                            format!("ArabicVice font set to {font}."),
                            format!("تم تغيير خط ArabicVice إلى {font}."),
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("تعذّر تغيير الخط: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnToggleCustomLoading => {
                match toggle_custom_loading_screen(&self.state.root) {
                    Ok(on) => {
                        self.state.refresh_from_disk();
                        self.set_toast(
                            ToastKind::Success,
                            if on {
                                "Custom Loading Screen enabled."
                            } else {
                                "Custom Loading Screen disabled."
                            },
                            if on {
                                "تم تفعيل شاشة التحميل المخصّصة."
                            } else {
                                "تم إيقاف شاشة التحميل المخصّصة."
                            },
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("تعذّر حفظ الإعداد: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnPrewarmSmart => {
                match set_prewarm_mode(&self.state.root, "smart") {
                    Ok(_) => {
                        self.state.refresh_from_disk();
                        self.set_toast(
                            ToastKind::Success,
                            "Shader Prewarm set to Fast + BG Warm (smart).",
                            "تم ضبط تجهيز الشيدرز على: سريع + خلفية (smart).",
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("تعذّر حفظ وضع تجهيز الشيدرز: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnPrewarmFull => {
                match set_prewarm_mode(&self.state.root, "full") {
                    Ok(_) => {
                        self.state.refresh_from_disk();
                        self.set_toast(
                            ToastKind::Success,
                            "Shader Prewarm set to Full (Zero Stutter).",
                            "تم ضبط تجهيز الشيدرز على: كامل بدون تقطيع (full).",
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("تعذّر حفظ وضع تجهيز الشيدرز: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnImportSaveBrowse => PostWindowOp::BrowseImportSave,
            ControlId::BtnImportSaveLatest => PostWindowOp::ImportSaveLatest,
            ControlId::BtnSaveBackupPrev => {
                if !self.state.save_backups.is_empty() {
                    let len = self.state.save_backups.len();
                    self.state.selected_save_backup =
                        (self.state.selected_save_backup + len - 1) % len;
                }
                PostWindowOp::None
            }
            ControlId::BtnSaveBackupNext => {
                if !self.state.save_backups.is_empty() {
                    let len = self.state.save_backups.len();
                    self.state.selected_save_backup = (self.state.selected_save_backup + 1) % len;
                }
                PostWindowOp::None
            }
            ControlId::BtnSaveBackupToggleLock => {
                if let Some(slot) = self
                    .state
                    .save_backups
                    .get(self.state.selected_save_backup)
                    .cloned()
                {
                    match toggle_save_backup_lock(&self.state.workspace, &slot.id) {
                        Ok(locked) => {
                            self.state.refresh_from_disk();
                            self.set_toast(
                                ToastKind::Success,
                                if locked {
                                    "Backup milestone locked (protected from auto-pruning)."
                                } else {
                                    "Backup unlocked (returns to 10-slot rolling window)."
                                },
                                if locked {
                                    "تم قفل النسخة الاحتياطية (محمية من الحذف التلقائي)."
                                } else {
                                    "تم فك قفل النسخة (عادت للنافذة المتجددة 10 خانات)."
                                },
                            );
                        }
                        Err(e) => self.set_toast(
                            ToastKind::Error,
                            e.clone(),
                            format!("تعذّر تبديل قفل النسخة: {e}"),
                        ),
                    }
                }
                PostWindowOp::None
            }
            ControlId::BtnSaveBackupRestore => {
                if let Some(slot) = self
                    .state
                    .save_backups
                    .get(self.state.selected_save_backup)
                    .cloned()
                {
                    PostWindowOp::RestoreSaveBackup(slot.id)
                } else {
                    PostWindowOp::None
                }
            }
            ControlId::BtnBrowseGameDir => {
                PostWindowOp::BrowseGameDir(self.state.health.game_dir.clone())
            }
            ControlId::BtnSetupMissingRuntimes => {
                if self.state.is_updating() {
                    return PostWindowOp::None;
                }
                let vendor = self.state.specs.gpu.vendor;
                self.start_runtime_download_job(RuntimeDownloadJob::SetupMissing {
                    vendor,
                    include_dlss: vendor == GpuVendor::Nvidia,
                });
                PostWindowOp::None
            }
            ControlId::BtnDownloadAgilitySdk => {
                if self.state.is_updating() {
                    return PostWindowOp::None;
                }
                self.start_runtime_download_job(RuntimeDownloadJob::AgilitySdk);
                PostWindowOp::None
            }
            ControlId::BtnDownloadFsr => {
                if self.state.is_updating() {
                    return PostWindowOp::None;
                }
                self.start_runtime_download_job(RuntimeDownloadJob::FsrRuntime);
                PostWindowOp::None
            }
            ControlId::BtnDownloadDlss => {
                if self.state.is_updating() {
                    return PostWindowOp::None;
                }
                self.start_runtime_download_job(RuntimeDownloadJob::DlssRuntime);
                PostWindowOp::None
            }
            ControlId::BtnDownloadXess => {
                if self.state.is_updating() {
                    return PostWindowOp::None;
                }
                self.start_runtime_download_job(RuntimeDownloadJob::XessRuntime);
                PostWindowOp::None
            }
            ControlId::BtnFixNvidiaHeap | ControlId::BtnNvidiaHeap2048 => {
                if self.state.nv_heap_launch_pending || self.state.is_updating() {
                    return PostWindowOp::None;
                }
                PostWindowOp::ApplyNvidiaHeap2048(self.state.root.clone())
            }
            ControlId::BtnCancelDownload => {
                self.dl_cancel.store(true, Ordering::Release);
                PostWindowOp::None
            }
            ControlId::BtnImportAmdnr => {
                if self.state.is_updating()
                    || self.state.is_downloading()
                    || self.state.game_running
                    || self.state.cache_pruning
                {
                    return PostWindowOp::None;
                }
                PostWindowOp::BrowseImportAmdnr
            }
            ControlId::BtnFetchAmdnrRelease => PostWindowOp::FetchAndOpenAmdnrRelease,
            ControlId::BtnToggleTdrGuard => {
                if self.state.is_updating() || !self.state.tdr.can_toggle() {
                    return PostWindowOp::None;
                }
                let enable_10s = !self.state.tdr.is_protected();
                PostWindowOp::ToggleTdrGuard(enable_10s)
            }
            ControlId::BtnCacheCapOff
            | ControlId::BtnCacheCap10
            | ControlId::BtnCacheCap15
            | ControlId::BtnCacheCap20 => {
                if self.state.is_updating() || self.state.cache_pruning {
                    return PostWindowOp::None;
                }
                let next_cap = match id {
                    ControlId::BtnCacheCap10 => ShaderCacheCap::Gb10,
                    ControlId::BtnCacheCap15 => ShaderCacheCap::Gb15,
                    ControlId::BtnCacheCap20 => ShaderCacheCap::Gb20,
                    _ => ShaderCacheCap::Off,
                };
                match set_shader_cache_cap(&self.state.root, next_cap) {
                    Ok(saved) => {
                        self.state.refresh_from_disk();
                        self.set_toast(
                            ToastKind::Success,
                            format!(
                                "Shader cache auto-prune cap set to {}.",
                                saved.label(false)
                            ),
                            format!(
                                "تم ضبط حد كاش الشيدرز التلقائي على {}.",
                                saved.label(true)
                            ),
                        );
                    }
                    Err(e) => self.set_toast(
                        ToastKind::Error,
                        e.to_string(),
                        format!("تعذّر حفظ حد كاش الشيدرز: {e}"),
                    ),
                }
                PostWindowOp::None
            }
            ControlId::BtnPruneCacheNow => {
                if self.state.is_updating()
                    || self.state.cache_pruning
                    || self.cache_prune_busy.load(Ordering::Acquire)
                {
                    return PostWindowOp::None;
                }
                if is_engine_process_running() {
                    self.set_toast(
                        ToastKind::Warning,
                        "Close LivingPrism Engine before pruning shader cache.",
                        "أغلق محرك LivingPrism قبل تنظيف كاش الشيدرز.",
                    );
                } else {
                    let cap = self.state.tweaks.shader_cache_cap;
                    if cap != ShaderCacheCap::Off {
                        self.state.cache_pruning = true;
                        self.set_toast(
                            ToastKind::Success,
                            "Pruning oldest loose shader cache files...",
                            "جارٍ تنظيف أقدم ملفات كاش الشيدرز المؤقتة...",
                        );
                        spawn_cache_prune(
                            self.state.root.clone(),
                            cap,
                            Arc::clone(&self.live_hwnd),
                            Arc::clone(&self.cache_prune_result),
                            Arc::clone(&self.cache_prune_busy),
                        );
                    }
                }
                PostWindowOp::None
            }
            ControlId::BtnRepairNvidiaDxCache => {
                if self.state.specs.gpu.vendor != GpuVendor::Nvidia
                    || self.state.is_updating()
                    || self.state.cache_pruning
                    || self.state.dxcache_repairing
                    || self.state.nv_heap_launch_pending
                    || self.dxcache_repair_busy.load(Ordering::Acquire)
                {
                    return PostWindowOp::None;
                }
                if is_engine_process_running() {
                    self.set_toast(
                        ToastKind::Warning,
                        "Close LivingPrism Engine before repairing NVIDIA DXCache.",
                        "أغلق محرك LivingPrism قبل إصلاح كاش NVIDIA DXCache.",
                    );
                } else {
                    self.state.dxcache_repairing = true;
                    self.set_toast(
                        ToastKind::Success,
                        "Checking NVIDIA DXCache for bloated or stale engine files...",
                        "جارٍ فحص كاش NVIDIA DXCache وتدوير الملفات المتضخمة...",
                    );
                    spawn_nvidia_dxcache_repair(
                        self.state.specs.gpu.vendor,
                        self.state.specs.ram_total_mb,
                        Arc::clone(&self.live_hwnd),
                        Arc::clone(&self.dxcache_repair_result),
                        Arc::clone(&self.dxcache_repair_busy),
                    );
                }
                PostWindowOp::None
            }
            ControlId::BtnUninstall => {
                if self.state.nv_heap_launch_pending || self.state.is_updating() {
                    return PostWindowOp::None;
                }
                if self.state.cache_pruning
                    || self.cache_prune_busy.load(Ordering::Acquire)
                    || self.state.dxcache_repairing
                    || self.dxcache_repair_busy.load(Ordering::Acquire)
                {
                    self.set_toast(
                        ToastKind::Warning,
                        "Wait for shader cache maintenance to finish first.",
                        "انتظر اكتمال صيانة كاش الشيدرز أولاً.",
                    );
                    return PostWindowOp::None;
                }
                PostWindowOp::ConfirmUninstall
            }
            ControlId::BtnCheckUpdates => {
                if self.state.is_checking_updates() || self.state.is_updating() {
                    return PostWindowOp::None;
                }
                let has_avail = matches!(
                    self.state.update,
                    UpdateUiState::Available(_) | UpdateUiState::ApplyFailed { .. }
                );
                if has_avail
                    && self.state.active_tab != ActiveTab::Play
                    && self.state.active_tab != ActiveTab::Runtime
                {
                    return self.switch_tab(ActiveTab::Play);
                }
                self.trigger_update_check(true);
                PostWindowOp::None
            }
            ControlId::BtnUpdateNow => {
                if let Some(rel) = self.state.available_release().cloned() {
                    self.start_update_apply(rel);
                }
                PostWindowOp::None
            }
            ControlId::BtnUpdateReleaseNotes => {
                if let Some(rel) = self.state.available_release() {
                    PostWindowOp::OpenReleaseNotes(rel.html_url.clone())
                } else {
                    PostWindowOp::None
                }
            }
            ControlId::BtnCancelUpdate => {
                if !self.request_update_cancel_if_not_committing() {
                    return PostWindowOp::None;
                }
                if let UpdateUiState::Updating {
                    stage_en, stage_ar, ..
                } = &mut self.state.update
                {
                    *stage_en = "Cancelling...".to_string();
                    *stage_ar = "جارٍ الإلغاء...".to_string();
                }
                PostWindowOp::None
            }
            ControlId::BtnProfileSeriesX => {
                self.state.console_profile = ConsoleProfile::SeriesX;
                PostWindowOp::None
            }
            ControlId::BtnProfileSeriesS => {
                self.state.console_profile = ConsoleProfile::SeriesS;
                PostWindowOp::None
            }
            ControlId::BtnPlay => {
                if self.state.is_downloading()
                    || self.state.is_updating()
                    || self.state.nv_heap_launch_pending
                {
                    return PostWindowOp::None;
                }
                if self.state.cache_pruning
                    || self.cache_prune_busy.load(Ordering::Acquire)
                    || self.state.dxcache_repairing
                    || self.dxcache_repair_busy.load(Ordering::Acquire)
                {
                    self.set_toast(
                        ToastKind::Warning,
                        "Wait for shader cache maintenance to finish first.",
                        "انتظر اكتمال صيانة كاش الشيدرز أولاً.",
                    );
                    return PostWindowOp::None;
                }
                self.launch_game()
            }
        }
    }

    fn start_runtime_download_job(&mut self, job: RuntimeDownloadJob) {
        if self.state.is_downloading() || self.state.is_updating() {
            return;
        }
        self.dl_cancel.store(false, Ordering::Release);
        let (init_en, init_ar) = match &job {
            RuntimeDownloadJob::SetupMissing { .. } => (
                "Preparing official runtime setup...".to_string(),
                "جارٍ تجهيز المكتبات الرسمية الناقصة...".to_string(),
            ),
            RuntimeDownloadJob::AgilitySdk => (
                format!("Connecting to Microsoft NuGet ({AGILITY_SDK_VERSION})..."),
                format!("جارٍ الاتصال بـ Microsoft NuGet ({AGILITY_SDK_VERSION})..."),
            ),
            RuntimeDownloadJob::FsrRuntime => (
                format!("Connecting to AMD GPUOpen FSR {FSR_SDK_VERSION}..."),
                format!("جارٍ الاتصال بـ AMD GPUOpen FSR {FSR_SDK_VERSION}..."),
            ),
            RuntimeDownloadJob::DlssRuntime => (
                format!("Connecting to NVIDIA DLSS {DLSS_SDK_VERSION}..."),
                format!("جارٍ الاتصال بـ NVIDIA DLSS {DLSS_SDK_VERSION}..."),
            ),
            RuntimeDownloadJob::XessRuntime => (
                format!("Connecting to Intel XeSS {XESS_SDK_VERSION} (GitHub)..."),
                format!("جارٍ الاتصال بـ Intel XeSS {XESS_SDK_VERSION} (GitHub)..."),
            ),
            RuntimeDownloadJob::ImportAmdnr(_) => (
                "Scanning AMDNR release folder...".to_string(),
                "جارٍ فحص ملفات مجلد AMDNR...".to_string(),
            ),
        };
        let init_state = DownloadState::Running {
            stage_en: init_en,
            stage_ar: init_ar,
            downloaded_bytes: 0,
            total_bytes: None,
        };
        self.state.download = init_state.clone();
        *self.dl_state_shared.lock().unwrap_or_else(|e| e.into_inner()) = init_state;

        let root = self.state.root.clone();
        let cancel = Arc::clone(&self.dl_cancel);
        let shared = Arc::clone(&self.dl_state_shared);
        let live_hwnd = Arc::clone(&self.live_hwnd);

        let spawned = thread::Builder::new()
            .name("livingprism-dl".to_string())
            .spawn(move || {
                let notify = || {
                    if let Some(raw) = *live_hwnd.lock().unwrap_or_else(|e| e.into_inner()) {
                        let hwnd = HWND(raw as *mut core::ffi::c_void);
                        let _ = unsafe {
                            PostMessageW(Some(hwnd), WM_APP_DL_PROGRESS, WPARAM(0), LPARAM(0))
                        };
                    }
                };
                let mut last_tick = Instant::now();
                let mut on_prog = |en: &str, ar: &str, dl: u64, tot: Option<u64>| {
                    *shared.lock().unwrap_or_else(|e| e.into_inner()) = DownloadState::Running {
                        stage_en: en.to_string(),
                        stage_ar: ar.to_string(),
                        downloaded_bytes: dl,
                        total_bytes: tot,
                    };
                    if last_tick.elapsed() >= Duration::from_millis(60) || dl == 0 {
                        last_tick = Instant::now();
                        notify();
                    }
                };

                let outcome: Result<(String, String, bool), String> = match job {
                    RuntimeDownloadJob::SetupMissing {
                        vendor,
                        include_dlss,
                    } => download_missing_official_runtimes(
                        &root,
                        vendor,
                        include_dlss,
                        &cancel,
                        &mut on_prog,
                    )
                    .map(|rep| {
                        let n = rep.installed_files.len();
                        (
                            format!("Official runtimes ready ({n} installed)."),
                            format!("اكتمل تجهيز المكتبات الرسمية (تم تثبيت {n} ملف)."),
                            false,
                        )
                    }),
                    RuntimeDownloadJob::AgilitySdk => {
                        download_and_install_agility_sdk(&root, &cancel, &mut on_prog).map(|dst| {
                            (
                                format!(
                                    "Installed D3D12 Agility SDK {AGILITY_SDK_VERSION} -> {}",
                                    dst.display()
                                ),
                                format!(
                                    "تم تثبيت D3D12 Agility SDK {AGILITY_SDK_VERSION} بنجاح."
                                ),
                                false,
                            )
                        })
                    }
                    RuntimeDownloadJob::FsrRuntime => {
                        download_and_install_fsr_runtime(&root, true, &cancel, &mut on_prog).map(
                            |rep| {
                                let n = rep.installed_files.len();
                                (
                                    format!("Installed AMD FSR {FSR_SDK_VERSION} ({n} DLLs)."),
                                    format!("تم تثبيت AMD FSR {FSR_SDK_VERSION} ({n} ملفات)."),
                                    false,
                                )
                            },
                        )
                    }
                    RuntimeDownloadJob::DlssRuntime => {
                        download_and_install_dlss_runtime(&root, true, &cancel, &mut on_prog).map(
                            |rep| {
                                let n = rep.installed_files.len();
                                (
                                    format!("Installed NVIDIA DLSS {DLSS_SDK_VERSION} ({n} DLLs)."),
                                    format!("تم تثبيت NVIDIA DLSS {DLSS_SDK_VERSION} ({n} ملفات)."),
                                    false,
                                )
                            },
                        )
                    }
                    RuntimeDownloadJob::XessRuntime => {
                        let xess_rel = match WorkspacePaths::from_root(&root).mode {
                            WorkspaceMode::Portable => "bin\\xess",
                            WorkspaceMode::ManagedLocalAppData => "runtime\\xess",
                        };
                        download_and_install_xess_runtime(&root, true, &cancel, &mut on_prog).map(
                            |rep| {
                                let n = rep.installed_files.len();
                                (
                                    format!(
                                        "Installed Intel XeSS {XESS_SDK_VERSION} ({n} DLLs -> {xess_rel})."
                                    ),
                                    format!(
                                        "تم تثبيت Intel XeSS {XESS_SDK_VERSION} ({n} ملفات في {xess_rel})."
                                    ),
                                    false,
                                )
                            },
                        )
                    }
                    RuntimeDownloadJob::ImportAmdnr(src_dir) => {
                        import_amdnr_from_folder_with_progress(&root, &src_dir, &cancel, &mut on_prog)
                            .map(|rep| {
                                let n = rep.files_copied;
                                let mb = (rep.total_bytes as f64) / (1024.0 * 1024.0);
                                if let Some(warn_en) = rep.status.incomplete_warning(false) {
                                    let warn_ar = rep.status.incomplete_warning(true).unwrap_or(warn_en);
                                    (
                                        format!("Imported {n} files ({mb:.0} MB, Dxgi=false) — {warn_en}"),
                                        format!("تم استيراد {n} ملف ({mb:.0} MB، Dxgi=false) — {warn_ar}"),
                                        true,
                                    )
                                } else {
                                    let badge_en = rep
                                        .status
                                        .summary_badge(false)
                                        .unwrap_or_else(|| "AMDNR".to_string());
                                    let badge_ar = rep
                                        .status
                                        .summary_badge(true)
                                        .unwrap_or_else(|| "AMDNR".to_string());
                                    (
                                        format!("Imported {n} AMDNR files ({mb:.0} MB · {badge_en} · Dxgi=false)."),
                                        format!("تم استيراد {n} ملف AMDNR ({mb:.0} MB · {badge_ar} · Dxgi=false)."),
                                        false,
                                    )
                                }
                            })
                    }
                };

                let final_state = match outcome {
                    Ok((msg_en, msg_ar, warning)) => DownloadState::Completed {
                        msg_en,
                        msg_ar,
                        warning,
                    },
                    Err(e) if cancel.load(Ordering::Acquire) || e == "Cancelled" => {
                        DownloadState::Cancelled
                    }
                    Err(e) => DownloadState::Failed(e),
                };
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = final_state;
                notify();
            });

        if let Err(e) = spawned {
            let err_en = format!("Failed starting download thread: {e}");
            let err_ar = format!("تعذّر بدء خيط التنزيل: {e}");
            self.state.download = DownloadState::Failed(err_en.clone());
            self.set_toast(ToastKind::Error, err_en, err_ar);
        }
    }

    fn on_download_progress(&mut self) {
        let next = self
            .dl_state_shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let finished = !matches!(next, DownloadState::Running { .. });
        self.state.download = next.clone();
        if finished {
            self.state.refresh_from_disk();
            if self.state.specs.gpu.vendor == GpuVendor::Nvidia
                && let Some(exe) = self.state.workspace.engine_exe()
            {
                let busy_guard =
                    NvHeapBusyGuard::acquire(Arc::clone(&self.state.nv_heap_probe_count));
                spawn_nvidia_heap_probe(
                    exe,
                    Arc::clone(&self.live_hwnd),
                    None,
                    false,
                    false,
                    busy_guard,
                );
            }
            match next {
                DownloadState::Completed {
                    msg_en,
                    msg_ar,
                    warning,
                } => {
                    let kind = if warning {
                        ToastKind::Warning
                    } else {
                        ToastKind::Success
                    };
                    self.set_toast(kind, msg_en, msg_ar);
                }
                DownloadState::Cancelled => {
                    self.set_toast(
                        ToastKind::Warning,
                        "Operation cancelled.",
                        "تم إلغاء العملية.",
                    );
                }
                DownloadState::Failed(err) => {
                    self.set_toast(
                        ToastKind::Error,
                        err.clone(),
                        format!("فشلت العملية: {err}"),
                    );
                }
                _ => {}
            }
        }
    }

    fn apply_selected_game_dir(&mut self, dir: &Path) {
        match write_game_dir(&self.state.root, dir) {
            Ok(()) => {
                self.state.refresh_from_disk();
                self.set_toast(
                    ToastKind::Success,
                    format!("Game folder saved: {}", dir.display()),
                    format!("تم حفظ مجلد اللعبة: {}", dir.display()),
                );
            }
            Err(e) => self.set_toast(
                ToastKind::Error,
                e.to_string(),
                format!("تعذّر حفظ مجلد اللعبة: {e}"),
            ),
        }
    }

    fn apply_imported_amdnr(&mut self, dir: &Path) {
        if is_engine_process_running() {
            self.set_toast(
                ToastKind::Warning,
                "Close LivingPrism Engine before importing AMDNR.",
                "أغلق محرك LivingPrism قبل استيراد AMDNR.",
            );
            return;
        }
        self.start_runtime_download_job(RuntimeDownloadJob::ImportAmdnr(dir.to_path_buf()));
    }

    fn finish_open_logs(&mut self, res: Result<(), String>) {
        match res {
            Ok(()) => self.set_toast(
                ToastKind::Success,
                "Opened logs folder.",
                "تم فتح مجلد السجلات.",
            ),
            Err(e) => self.set_toast(
                ToastKind::Error,
                e.clone(),
                format!("تعذّر فتح مجلد السجلات: {e}"),
            ),
        }
    }

    fn finish_open_url(&mut self, res: Result<(), String>) {
        match res {
            Ok(()) => self.set_toast(
                ToastKind::Success,
                "Opened AMDNR Releases.",
                "تم فتح صفحة إصدارات AMDNR.",
            ),
            Err(e) => self.set_toast(
                ToastKind::Error,
                e.clone(),
                format!("تعذّر فتح الرابط: {e}"),
            ),
        }
    }

    fn finish_open_release_notes(&mut self, res: Result<(), String>) {
        match res {
            Ok(()) => self.set_toast(
                ToastKind::Success,
                "Opened Release Notes.",
                "تم فتح صفحة تفاصيل التحديث.",
            ),
            Err(e) => self.set_toast(
                ToastKind::Error,
                e.clone(),
                format!("تعذّر فتح تفاصيل التحديث: {e}"),
            ),
        }
    }

    fn trigger_update_check(&mut self, manual: bool) {
        if self.state.is_updating() {
            return;
        }
        let already_busy = {
            let mut sync = self
                .update_check_sync
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if sync.busy {
                if manual {
                    sync.manual = true;
                }
                true
            } else {
                sync.busy = true;
                sync.manual = manual;
                false
            }
        };
        if already_busy {
            if manual {
                self.state.update = UpdateUiState::Checking;
            }
            return;
        }
        self.update_check_cancel.store(false, Ordering::Release);
        if manual {
            self.state.update = UpdateUiState::Checking;
        }
        let delay_ms = if manual { 0 } else { 500 };
        spawn_update_check(
            Arc::clone(&self.live_hwnd),
            Arc::clone(&self.update_check_result),
            Arc::clone(&self.update_check_sync),
            Arc::clone(&self.update_check_cancel),
            delay_ms,
        );
    }

    fn on_update_checked(&mut self) {
        let outcome = self
            .update_check_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let manual = {
            let mut sync = self
                .update_check_sync
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let m = sync.manual;
            sync.manual = false;
            sync.busy = false;
            m
        };
        let Some(outcome) = outcome else {
            return;
        };
        if self.state.is_updating() {
            return;
        }
        match outcome {
            Ok(UpdateCheckResult::UpdateAvailable(rel)) => {
                let tag = rel.tag_name.clone();
                let size_s = format_release_size_mb(rel.zip_size);
                self.state.update = UpdateUiState::Available(Box::new(rel));
                if manual {
                    self.set_toast(
                        ToastKind::Success,
                        if size_s.is_empty() {
                            format!("Update available: {tag} — click Update Now.")
                        } else {
                            format!("Update available: {tag} ({size_s}) — click Update Now.")
                        },
                        if size_s.is_empty() {
                            format!("يتوفر تحديث جديد: {tag} — اضغط «تحديث الآن».")
                        } else {
                            format!("يتوفر تحديث جديد: {tag} ({size_s}) — اضغط «تحديث الآن».")
                        },
                    );
                }
            }
            Ok(UpdateCheckResult::UpToDate { .. }) => {
                self.state.update = UpdateUiState::UpToDate;
                if manual {
                    self.set_toast(
                        ToastKind::Success,
                        format!("LivingPrism {CURRENT_RELEASE_TAG} is up to date."),
                        format!("LivingPrism {CURRENT_RELEASE_TAG} محدّث لآخر إصدار."),
                    );
                }
            }
            Err(e) => {
                // Startup background checks fail silently so offline users are NEVER nagged.
                if manual {
                    self.state.update = UpdateUiState::CheckFailed(e.clone());
                    self.set_toast(
                        ToastKind::Warning,
                        format!("Could not check for updates: {e}"),
                        format!("تعذّر فحص التحديثات: {e}"),
                    );
                } else if matches!(self.state.update, UpdateUiState::Checking) {
                    self.state.update = UpdateUiState::Idle;
                }
            }
        }
    }

    fn start_update_apply(&mut self, release: ReleaseInfo) {
        if !self.state.can_start_update() {
            return;
        }
        if is_any_game_or_engine_process_running() {
            self.set_toast(
                ToastKind::Warning,
                "Close LivingPrism Engine and the game before updating.",
                "أغلق اللعبة ومحرك LivingPrism قبل التحديث.",
            );
            return;
        }
        let cur_exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                self.set_toast(
                    ToastKind::Error,
                    format!("Failed locating LivingPrism.exe: {e}"),
                    format!("تعذّر تحديد مسار LivingPrism.exe: {e}"),
                );
                return;
            }
        };

        if let Some(prev) = self.update_apply_handle.take() {
            let _ = prev.join();
        }

        // Dedicated per-job cancellation token (strictly separate from `update_check_cancel`).
        let cancel = Arc::new(AtomicBool::new(false));
        self.update_apply_cancel = Arc::clone(&cancel);
        self.update_committing.store(false, Ordering::SeqCst);

        let init_state = UpdateUiState::Updating {
            release: Box::new(release.clone()),
            stage_en: format!("Preparing update {}...", release.tag_name),
            stage_ar: format!("جارٍ تجهيز تحديث {}...", release.tag_name),
            downloaded_bytes: 0,
            total_bytes: (release.zip_size > 0).then_some(release.zip_size),
        };
        self.state.update = init_state.clone();
        *self
            .update_progress_shared
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = init_state;
        *self
            .update_apply_result
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;

        let ws = self.state.workspace.clone();
        let committing = Arc::clone(&self.update_committing);
        let prog_shared = Arc::clone(&self.update_progress_shared);
        let res_slot = Arc::clone(&self.update_apply_result);
        let live_hwnd = Arc::clone(&self.live_hwnd);
        let rel_for_thread = release.clone();

        let spawned = thread::Builder::new()
            .name("livingprism-upd-apply".to_string())
            .spawn(move || {
                let post_msg = |msg: u32| {
                    let guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(raw) = *guard {
                        let target = HWND(raw as *mut core::ffi::c_void);
                        let _ = unsafe { PostMessageW(Some(target), msg, WPARAM(0), LPARAM(0)) };
                    }
                };

                let mut last_tick = Instant::now();
                let mut last_stage = String::new();
                let mut was_committing = false;
                let committing_for_prog = Arc::clone(&committing);
                let mut on_prog = |en: &str, ar: &str, dl: u64, tot: Option<u64>| {
                    let stage_changed = en != last_stage;
                    let now_committing = committing_for_prog.load(Ordering::SeqCst);
                    let entered_commit = !was_committing && now_committing;
                    *prog_shared.lock().unwrap_or_else(|e| e.into_inner()) =
                        UpdateUiState::Updating {
                            release: Box::new(rel_for_thread.clone()),
                            stage_en: en.to_string(),
                            stage_ar: ar.to_string(),
                            downloaded_bytes: dl,
                            total_bytes: tot,
                        };
                    if last_tick.elapsed() >= Duration::from_millis(60)
                        || dl == 0
                        || stage_changed
                        || entered_commit
                    {
                        last_tick = Instant::now();
                        last_stage.clear();
                        last_stage.push_str(en);
                        was_committing = now_committing;
                        post_msg(WM_APP_UPDATE_PROGRESS);
                    }
                };

                let outcome = apply_release_update(
                    &ws,
                    &cur_exe,
                    &rel_for_thread,
                    &cancel,
                    &committing,
                    &mut on_prog,
                );
                *res_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
                post_msg(WM_APP_UPDATE_DONE);
            });

        match spawned {
            Ok(handle) => {
                self.update_apply_handle = Some(handle);
            }
            Err(e) => {
                let err_s = format!("Failed starting updater thread: {e}");
                self.state.update = UpdateUiState::ApplyFailed {
                    release: Box::new(release),
                    error: err_s.clone(),
                };
                self.set_toast(ToastKind::Error, err_s, format!("تعذّر بدء خيط التحديث: {e}"));
            }
        }
    }

    fn on_update_progress(&mut self) {
        if !self.state.is_updating() {
            return;
        }
        if self.update_apply_cancel.load(Ordering::SeqCst)
            && !self.update_committing.load(Ordering::SeqCst)
        {
            return;
        }
        let next = self
            .update_progress_shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if matches!(next, UpdateUiState::Updating { .. }) {
            self.state.update = next;
        }
    }

    /// Handle completion of `apply_release_update`. Returns `true` when the launcher
    /// successfully self-swapped and should now close and relaunch the updated binary.
    fn on_update_done(&mut self) -> bool {
        let Some(outcome) = self
            .update_apply_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return false;
        };
        let active_release = self.state.available_release().cloned();
        match outcome {
            Ok(report) => {
                let relaunch_root = resolve_relaunch_root(
                    self.cli_root.as_deref(),
                    &self.state.workspace,
                    &report.target_exe_path,
                );
                self.pending_relaunch = Some((report.target_exe_path, relaunch_root));
                true
            }
            Err(e) if e == "Cancelled" => {
                if let Some(rel) = active_release {
                    self.state.update = UpdateUiState::Available(Box::new(rel));
                } else {
                    self.state.update = UpdateUiState::Idle;
                }
                self.set_toast(ToastKind::Warning, "Update cancelled.", "تم إلغاء التحديث.");
                false
            }
            Err(e) => {
                if let Some(rel) = active_release {
                    self.state.update = UpdateUiState::ApplyFailed {
                        release: Box::new(rel),
                        error: e.clone(),
                    };
                } else {
                    self.state.update = UpdateUiState::CheckFailed(e.clone());
                }
                self.set_toast(
                    ToastKind::Error,
                    e.clone(),
                    format!("فشل تطبيق التحديث: {e}"),
                );
                false
            }
        }
    }

    fn launch_game(&mut self) -> PostWindowOp {
        if self.state.is_updating() || self.state.is_downloading() {
            return PostWindowOp::None;
        }
        if self.state.nv_heap_launch_pending {
            return PostWindowOp::None;
        }
        if self.state.cache_pruning
            || self.cache_prune_busy.load(Ordering::Acquire)
            || self.state.dxcache_repairing
            || self.dxcache_repair_busy.load(Ordering::Acquire)
        {
            self.set_toast(
                ToastKind::Warning,
                "Wait for shader cache maintenance to finish first.",
                "انتظر اكتمال صيانة كاش الشيدرز أولاً.",
            );
            return PostWindowOp::None;
        }
        // L2 Duplicate-Launch Guard: prevent double-launching two engine instances.
        if is_engine_process_running() {
            self.set_toast(
                ToastKind::Warning,
                "LivingPrism Engine is already running — close it first to protect saves and caches.",
                "محرك LivingPrism قيد التشغيل بالفعل — أغلقه أولاً لحماية التخزينات والكاش.",
            );
            return PostWindowOp::None;
        }

        // L6 NVIDIA 2048 MiB Shader-Heap Auto-Probe & One-Time UAC Offer (AMD/Intel: 100% no-op).
        // Checked strictly BEFORE acquiring ENGINE_LAUNCH_MUTEX_NAME so modal prompt / UAC never
        // holds the launch mutex, and never nags again once applied or declined.
        if self.state.specs.gpu.vendor == GpuVendor::Nvidia {
            if !self.state.nv_heap_probe_done {
                if let Some(exe) = self.state.workspace.engine_exe() {
                    self.state.nv_shader_heap_mb = probe_nvidia_shader_heap_mb(&exe);
                }
                self.state.nv_heap_probe_done = true;
            }
            if matches!(
                self.state.nvidia_heap_prelaunch_action(),
                NvidiaHeapPrelaunchAction::OfferOneTimeUacSetup { .. }
            ) && self.state.workspace.engine_exe().is_some()
            {
                return PostWindowOp::PromptNvidiaHeapAndLaunch;
            }
        }

        let engine_guard = match NamedMutexGuard::try_acquire(ENGINE_LAUNCH_MUTEX_NAME) {
            Ok(Some(g)) => g,
            Ok(None) => {
                self.set_toast(
                    ToastKind::Warning,
                    "Another LivingPrism launch is already active — duplicate launch blocked.",
                    "يوجد تشغيل آخر نشط لـ LivingPrism — تم منع التشغيل المزدوج لحماية التخزينات.",
                );
                return PostWindowOp::None;
            }
            Err(e) => {
                self.set_toast(
                    ToastKind::Error,
                    e.clone(),
                    format!("تعذّر تهيئة حارس التشغيل: {e}"),
                );
                return PostWindowOp::None;
            }
        };

        // L3 Automatic oldest-first shader cache auto-prune before engine opens cache files.
        if self.state.tweaks.shader_cache_cap != ShaderCacheCap::Off {
            let _ = prune_shader_cache_if_needed(&self.state.root, self.state.tweaks.shader_cache_cap);
        }

        // Safe NVIDIA DXCache bloat rotation & 7-day .old cleanup (strictly no-op on AMD/Intel).
        if self.state.specs.gpu.vendor == GpuVendor::Nvidia {
            let _ = maintain_nvidia_dxcache(
                self.state.specs.gpu.vendor,
                self.state.specs.ram_total_mb,
            );
        }

        // L5 Automatic rolling pre-launch save backup (deduplicated by content SHA-256).
        let _ = create_rolling_save_backup(
            &self.state.workspace,
            SaveBackupReason::PreLaunch,
            self.state.health.game_dir.as_deref(),
        );

        let launch_ctx = LaunchContext {
            launcher_is_ar: self.state.lang == Lang::Ar,
            gpu_vendor: self.state.specs.gpu.vendor,
            gpu_vram_mb: self.state.specs.gpu.vram_mb,
            nv_shader_heap_mb: self.state.nv_shader_heap_mb,
        };
        match spawn_game_launcher_with_context(
            &self.state.root,
            self.state.console_profile,
            launch_ctx,
        ) {
            Ok(mut spawned) => {
                let (tx, rx) = mpsc::channel::<i32>();
                let live_hwnd = Arc::clone(&self.live_hwnd);
                let ws_for_exit = self.state.workspace.clone();
                let gd_for_exit = self.state.health.game_dir.clone();
                let spawn_waiter = thread::Builder::new()
                    .name("livingprism-wait".to_string())
                    .spawn(move || {
                        let _keep_engine_guard = engine_guard;
                        let code = spawned
                            .child
                            .wait()
                            .ok()
                            .and_then(|s| s.code())
                            .unwrap_or(-1);
                        finalize_game_logs(&spawned.log_path, &spawned.err_log_path);
                        // L5 Automatic post-exit rolling save backup on clean exit (deduplicated).
                        if code == 0 {
                            let _ = create_rolling_save_backup(
                                &ws_for_exit,
                                SaveBackupReason::PostExit,
                                gd_for_exit.as_deref(),
                            );
                        }
                        drop(_keep_engine_guard);
                        let _ = tx.send(code);

                        let raw_opt = *live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(raw) = raw_opt {
                            let hwnd = HWND(raw as *mut core::ffi::c_void);
                            let mut posted = false;
                            for _ in 0..5 {
                                if unsafe {
                                    PostMessageW(
                                        Some(hwnd),
                                        WM_APP_GAME_EXITED,
                                        WPARAM(0),
                                        LPARAM(0),
                                    )
                                }
                                .is_ok()
                                {
                                    posted = true;
                                    break;
                                }
                                thread::sleep(Duration::from_millis(50));
                            }
                            if !posted {
                                let _ = unsafe {
                                    SendNotifyMessageW(
                                        hwnd,
                                        WM_APP_GAME_EXITED,
                                        WPARAM(0),
                                        LPARAM(0),
                                    )
                                };
                                let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
                            }
                        }
                    });

                match spawn_waiter {
                    Ok(_) => {
                        self.state.game_running = true;
                        self.state.hovered = None;
                        self.exit_rx = Some(rx);
                        self.set_toast(
                            ToastKind::Success,
                            format!("Launching {}...", self.state.console_profile.label()),
                            format!("جارٍ تشغيل {}...", self.state.console_profile.label()),
                        );
                        PostWindowOp::HideForGame
                    }
                    Err(e) => {
                        self.state.game_running = false;
                        self.exit_rx = None;
                        self.set_toast(
                            ToastKind::Warning,
                            format!("Game launched, but wait monitor failed: {e}"),
                            format!("تم تشغيل اللعبة، لكن تعذّر إنشاء مراقب الإغلاق: {e}"),
                        );
                        PostWindowOp::None
                    }
                }
            }
            Err(e) => {
                drop(engine_guard);
                self.set_toast(
                    ToastKind::Error,
                    e.clone(),
                    format!("فشل تشغيل اللعبة: {e}"),
                );
                PostWindowOp::None
            }
        }
    }

    fn on_game_exited(&mut self) -> PostWindowOp {
        self.state.game_running = false;
        let code = self
            .exit_rx
            .take()
            .and_then(|rx| rx.try_recv().ok())
            .unwrap_or(0);
        self.state.refresh_from_disk();
        self.trigger_async_cache_scan();
        if code == 0 {
            self.set_toast(
                ToastKind::Success,
                "Game exited cleanly (code 0).",
                "انتهت جلسة اللعب بنجاح (رمز الخروج 0).",
            );
        } else {
            self.set_toast(
                ToastKind::Warning,
                format!("Game exited with code {code} — check Open Logs."),
                format!("خرجت اللعبة برمز {code} — راجع ملفات اللوق."),
            );
        }
        PostWindowOp::Restore
    }
}

fn load_app_icons(hinstance: windows::Win32::Foundation::HMODULE) -> (HICON, HICON) {
    let res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
    let flags = LR_DEFAULTCOLOR | LR_SHARED;
    let big = unsafe { LoadImageW(Some(hinstance.into()), res_id, IMAGE_ICON, 32, 32, flags) }
        .ok()
        .map(|h| HICON(h.0))
        .or_else(|| unsafe { LoadIconW(Some(hinstance.into()), res_id) }.ok())
        .unwrap_or_default();

    let small = unsafe { LoadImageW(Some(hinstance.into()), res_id, IMAGE_ICON, 16, 16, flags) }
        .ok()
        .map(|h| HICON(h.0))
        .unwrap_or(big);

    (big, small)
}

fn register_main_window_class(hinstance: windows::Win32::Foundation::HMODULE) -> PCWSTR {
    let class_name = MAIN_WINDOW_CLASS_NAME;
    let (h_icon, h_icon_sm) = load_app_icons(hinstance);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        hIcon: h_icon,
        hIconSm: h_icon_sm,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
    class_name
}

fn apply_borderless_dwm_chrome(hwnd: HWND) {
    let dark: i32 = 1;
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        )
    };
    let corner = DWMWCP_ROUND;
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&corner) as u32,
        )
    };
    let border_bgr = COLORREF(0x0030_2825);
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_bgr as *const COLORREF as *const core::ffi::c_void,
            std::mem::size_of::<COLORREF>() as u32,
        )
    };
    let shadow_margins = MARGINS {
        cxLeftWidth: 0,
        cxRightWidth: 0,
        cyTopHeight: 0,
        cyBottomHeight: 1,
    };
    let _ = unsafe { DwmExtendFrameIntoClientArea(hwnd, &shadow_margins) };
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        )
    };
}

/// Regression smoke test exercising the real live borderless window (`WM_NCCALCSIZE`,
/// `WM_NCHITTEST`, `WM_MOUSEWHEEL`, `WM_APP_GAME_EXITED` hide/restore, `CachedSurface` +
/// `WM_PRINTCLIENT` + `WM_DPICHANGED`) across ALL 4 tabs in `Lang::En` / `Lang::Ar`.
pub fn smoke_test_live_cached_surface_paint(root: &Path, lang: Lang) -> Result<(), String> {
    let hr_init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let uninit = hr_init.is_ok();

    let res = (|| -> Result<(), String> {
        let wic: IWICImagingFactory = unsafe {
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| format!("WIC factory failed: {e}"))?;
        let d2d: ID2D1Factory = unsafe {
            D2D1CreateFactory(
                D2D1_FACTORY_TYPE_SINGLE_THREADED,
                Some(&D2D1_FACTORY_OPTIONS {
                    debugLevel: D2D1_DEBUG_LEVEL_NONE,
                }),
            )
        }
        .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
            .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;

        let state = UiState::load_read_only(root.to_path_buf(), lang);
        let update_committing = Arc::clone(&state.update_committing);
        let style: WINDOW_STYLE =
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let hinstance = unsafe { GetModuleHandleW(None) }
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        let class_name = register_main_window_class(hinstance);

        let mut app = AppWindow {
            hwnd: HWND::default(),
            live_hwnd: Arc::new(Mutex::new(None)),
            dpi: 96,
            tracking_mouse: false,
            wic,
            d2d,
            dw,
            surface: None,
            anim: AnimState::new(state.active_tab, false),
            state,
            cli_root: None,
            pending_relaunch: None,
            exit_rx: None,
            dl_state_shared: Arc::new(Mutex::new(DownloadState::Idle)),
            dl_cancel: Arc::new(AtomicBool::new(false)),
            update_check_result: Arc::new(Mutex::new(None)),
            update_check_sync: Arc::new(Mutex::new(UpdateCheckSync::default())),
            update_check_cancel: Arc::new(AtomicBool::new(false)),
            update_progress_shared: Arc::new(Mutex::new(UpdateUiState::Idle)),
            update_apply_result: Arc::new(Mutex::new(None)),
            update_apply_cancel: Arc::new(AtomicBool::new(false)),
            update_committing,
            update_apply_handle: None,
            cache_stats_shared: Arc::new(Mutex::new(ShaderCacheStats::default())),
            nv_dxcache_shared: Arc::new(Mutex::new(NvidiaDxCacheStats::default())),
            cache_prune_result: Arc::new(Mutex::new(None)),
            dxcache_repair_result: Arc::new(Mutex::new(None)),
            cache_scan_busy: Arc::new(AtomicBool::new(false)),
            cache_scan_pending: Arc::new(AtomicBool::new(false)),
            cache_scan_gen: Arc::new(AtomicUsize::new(0)),
            cache_prune_busy: Arc::new(AtomicBool::new(false)),
            dxcache_repair_busy: Arc::new(AtomicBool::new(false)),
        };
        let app_ptr: *mut AppWindow = &mut app;

        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                class_name,
                w!("LivingPrism Surface Smoke"),
                style,
                0,
                0,
                LOGICAL_W as i32,
                LOGICAL_H as i32,
                None,
                None,
                Some(hinstance.into()),
                Some(app_ptr as *const core::ffi::c_void),
            )
        }
        .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

        let check_res = (|| -> Result<(), String> {
            apply_borderless_dwm_chrome(hwnd);

            let rc96 = RECT {
                left: 0,
                top: 0,
                right: LOGICAL_W as i32,
                bottom: LOGICAL_H as i32,
            };
            let _ = unsafe {
                SendMessageW(
                    hwnd,
                    WM_DPICHANGED,
                    Some(WPARAM((96usize << 16) | 96usize)),
                    Some(LPARAM(&rc96 as *const RECT as isize)),
                )
            };

            let mut client_rc = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut client_rc) };
            let cw = client_rc.right.saturating_sub(client_rc.left);
            let ch = client_rc.bottom.saturating_sub(client_rc.top);
            // Windows clamps non-minimized top-level windows to SM_CXMAXTRACK/SM_CYMAXTRACK
            // (e.g., 1044x788 on a 1024x768 headless VM display).
            let max_track_w = unsafe { GetSystemMetrics(SM_CXMAXTRACK) };
            let max_track_h = unsafe { GetSystemMetrics(SM_CYMAXTRACK) };
            let expected_w = if max_track_w > 0 {
                (LOGICAL_W as i32).min(max_track_w)
            } else {
                LOGICAL_W as i32
            };
            let expected_h = if max_track_h > 0 {
                (LOGICAL_H as i32).min(max_track_h)
            } else {
                LOGICAL_H as i32
            };
            if cw != expected_w || ch != expected_h {
                return Err(format!(
                    "Expected borderless client {expected_w}x{expected_h}, got {cw}x{ch}",
                ));
            }

            let nc_res =
                unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, Some(WPARAM(1)), Some(LPARAM(0))) };
            if nc_res.0 != 0 {
                return Err(format!("Expected WM_NCCALCSIZE=0, got {}", nc_res.0));
            }

            let mut win_rc = RECT::default();
            let _ = unsafe { GetWindowRect(hwnd, &mut win_rc) };
            let make_lparam = |lx: i32, ly: i32| -> LPARAM {
                let sx = (win_rc.left + lx) as i16 as u16 as isize;
                let sy = (win_rc.top + ly) as i16 as u16 as isize;
                LPARAM((sy << 16) | sx)
            };
            let drag_ht = unsafe {
                SendMessageW(hwnd, WM_NCHITTEST, Some(WPARAM(0)), Some(make_lparam(400, 18)))
            };
            if drag_ht.0 as u32 != HTCAPTION {
                return Err(format!(
                    "Expected HTCAPTION ({HTCAPTION}) on titlebar drag zone, got {}",
                    drag_ht.0
                ));
            }
            let close_x = match lang {
                Lang::En => (LOGICAL_W as i32) - 20,
                Lang::Ar => 20,
            };
            let close_ht = unsafe {
                SendMessageW(
                    hwnd,
                    WM_NCHITTEST,
                    Some(WPARAM(0)),
                    Some(make_lparam(close_x, 18)),
                )
            };
            if close_ht.0 as u32 != HTCLIENT {
                return Err(format!(
                    "Expected HTCLIENT ({HTCLIENT}) on Close button, got {}",
                    close_ht.0
                ));
            }
            let body_ht = unsafe {
                SendMessageW(
                    hwnd,
                    WM_NCHITTEST,
                    Some(WPARAM(0)),
                    Some(make_lparam(400, 120)),
                )
            };
            if body_ht.0 as u32 != HTCLIENT {
                return Err(format!(
                    "Expected HTCLIENT ({HTCLIENT}) on body, got {}",
                    body_ht.0
                ));
            }

            // Null HDC & 0x0 no-op checks
            let _ = unsafe { SendMessageW(hwnd, WM_PRINTCLIENT, Some(WPARAM(0)), Some(LPARAM(0))) };
            let probe_dc = unsafe { CreateCompatibleDC(None) };
            let _ = unsafe {
                with_app(hwnd, |a| {
                    a.paint_to_hdc(HDC::default());
                    a.paint_to_hdc_sized(probe_dc, 0, 0);
                })
            };
            if !probe_dc.is_invalid() {
                let _ = unsafe { DeleteDC(probe_dc) };
            }

            // Wheel clamping on Graphics tab
            let _ = unsafe {
                with_app(hwnd, |a| {
                    a.state.active_tab = ActiveTab::Graphics;
                    a.state.gfx_scroll = 0.0;
                })
            };
            for _ in 0..10 {
                let delta_down = (-120i16) as u16 as usize;
                let _ = unsafe {
                    SendMessageW(
                        hwnd,
                        WM_MOUSEWHEEL,
                        Some(WPARAM(delta_down << 16)),
                        Some(LPARAM(0)),
                    )
                };
            }
            let scroll_max = unsafe { with_app(hwnd, |a| a.state.gfx_scroll) }.unwrap_or(-1.0);
            if (scroll_max - GFX_MAX_SCROLL).abs() > 0.1 {
                return Err(format!(
                    "Expected scroll clamped to {GFX_MAX_SCROLL}, got {scroll_max}"
                ));
            }
            for _ in 0..10 {
                let delta_up = (120i16) as u16 as usize;
                let _ = unsafe {
                    SendMessageW(
                        hwnd,
                        WM_MOUSEWHEEL,
                        Some(WPARAM(delta_up << 16)),
                        Some(LPARAM(0)),
                    )
                };
            }
            let scroll_zero = unsafe { with_app(hwnd, |a| a.state.gfx_scroll) }.unwrap_or(-1.0);
            if scroll_zero.abs() > 0.1 {
                return Err(format!("Expected scroll clamped to 0.0, got {scroll_zero}"));
            }

            // Verify ALL 4 tabs at 96 DPI via real WM_PRINTCLIENT
            let w96 = cw as u32;
            let h96 = ch as u32;
            for tab in [
                ActiveTab::Play,
                ActiveTab::Graphics,
                ActiveTab::Mods,
                ActiveTab::Runtime,
            ] {
                let _ = unsafe {
                    with_app(hwnd, |a| {
                        a.state.active_tab = tab;
                    })
                };
                let pixels = render_hwnd_into_dib(hwnd, w96, h96)?;
                verify_editorial_charcoal_dib(
                    &pixels,
                    w96,
                    h96,
                    lang,
                    true,
                    &format!("96 DPI {tab:?}"),
                )?;
            }

            let surf96 = unsafe {
                with_app(hwnd, |a| {
                    a.surface.as_ref().map(|s| (s.width, s.height, s.dpi))
                })
            }
            .flatten()
            .ok_or_else(|| "CachedSurface missing after 96 DPI WM_PRINTCLIENT".to_string())?;
            if surf96 != (w96, h96, 96) {
                return Err(format!("Expected 96 DPI surface ({w96},{h96},96), got {surf96:?}"));
            }

            // DPI change 96 -> 144
            let _ = unsafe {
                with_app(hwnd, |a| {
                    a.state.active_tab = ActiveTab::Play;
                })
            };
            let w144 = (LOGICAL_W * 1.5).round() as u32;
            let h144 = (LOGICAL_H * 1.5).round() as u32;
            let rc144 = RECT {
                left: 0,
                top: 0,
                right: w144 as i32,
                bottom: h144 as i32,
            };
            let _ = unsafe {
                SendMessageW(
                    hwnd,
                    WM_DPICHANGED,
                    Some(WPARAM((144usize << 16) | 144usize)),
                    Some(LPARAM(&rc144 as *const RECT as isize)),
                )
            };
            let dpi_after = unsafe { with_app(hwnd, |a| (a.dpi, a.surface.is_none())) }
                .ok_or_else(|| "AppWindow missing after WM_DPICHANGED".to_string())?;
            if dpi_after != (144, true) {
                return Err(format!(
                    "Expected dpi=144 and invalidated surface after WM_DPICHANGED, got {dpi_after:?}"
                ));
            }
            let pixels_144 = render_sized_into_dib(hwnd, w144, h144)?;
            verify_editorial_charcoal_dib(&pixels_144, w144, h144, lang, true, "144 DPI Play")?;
            let surf144 = unsafe {
                with_app(hwnd, |a| {
                    a.surface.as_ref().map(|s| (s.width, s.height, s.dpi))
                })
            }
            .flatten()
            .ok_or_else(|| "CachedSurface missing after 144 DPI paint".to_string())?;
            if surf144 != (w144, h144, 144) {
                return Err(format!(
                    "Expected 144 DPI surface ({w144},{h144},144), got {surf144:?}"
                ));
            }

            // Verify Hidden -> WM_APP_GAME_EXITED -> Restored (`IsWindowVisible`) lifecycle.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                return Err("Window should be hidden after SW_HIDE".to_string());
            }
            let _ = unsafe {
                with_app(hwnd, |a| {
                    a.state.game_running = true;
                })
            };
            let _ = unsafe {
                SendMessageW(hwnd, WM_APP_GAME_EXITED, Some(WPARAM(0)), Some(LPARAM(0)))
            };
            let restored_visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
            let still_running =
                unsafe { with_app(hwnd, |a| a.state.game_running) }.unwrap_or(true);
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            if !restored_visible || still_running {
                return Err(format!(
                    "Expected restored visible window and game_running=false after WM_APP_GAME_EXITED, got visible={restored_visible}, running={still_running}"
                ));
            }
            Ok(())
        })();

        let _ = unsafe { DestroyWindow(hwnd) };
        let mut qmsg = MSG::default();
        while unsafe { PeekMessageW(&mut qmsg, None, 0, 0, PM_REMOVE) }.as_bool() {}

        check_res
    })();

    if uninit {
        unsafe { CoUninitialize() };
    }
    res
}

fn render_hwnd_into_dib(hwnd: HWND, w: u32, h: u32) -> Result<Vec<u8>, String> {
    with_memory_dib(w, h, |dc| {
        let _ = unsafe {
            SendMessageW(
                hwnd,
                WM_PRINTCLIENT,
                Some(WPARAM(dc.0 as usize)),
                Some(LPARAM(0)),
            )
        };
    })
}

fn render_sized_into_dib(hwnd: HWND, w: u32, h: u32) -> Result<Vec<u8>, String> {
    with_memory_dib(w, h, |dc| {
        let _ = unsafe { with_app(hwnd, |a| a.paint_to_hdc_sized(dc, w, h)) };
    })
}

fn with_memory_dib(w: u32, h: u32, paint: impl FnOnce(HDC)) -> Result<Vec<u8>, String> {
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return Err("CreateCompatibleDC failed".to_string());
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: i32::try_from(w).map_err(|_| "width overflow".to_string())?,
            biHeight: i32::try_from(h)
                .ok()
                .and_then(i32::checked_neg)
                .ok_or_else(|| "height overflow".to_string())?,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [Default::default()],
    };
    let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let dib = unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }
        .map_err(|e| {
            let _ = unsafe { DeleteDC(dc) };
            format!("CreateDIBSection failed: {e}")
        })?;
    let old = unsafe { SelectObject(dc, dib.into()) };
    let byte_len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "DIB byte length overflow".to_string())?;

    let slice = unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u8, byte_len) };
    slice.fill(0xFF);

    paint(dc);
    let out = slice.to_vec();

    unsafe {
        SelectObject(dc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(dc);
    }
    Ok(out)
}

fn verify_editorial_charcoal_dib(
    pixels: &[u8],
    w: u32,
    h: u32,
    lang: Lang,
    expect_gold: bool,
    tag: &str,
) -> Result<(), String> {
    let stride = (w as usize) * 4;
    let tb_off = 12 * stride + ((w as usize) / 2) * 4;
    let (tb_b, tb_g, tb_r) = (pixels[tb_off], pixels[tb_off + 1], pixels[tb_off + 2]);
    if tb_r.abs_diff(0x0C) > 6 || tb_g.abs_diff(0x0D) > 6 || tb_b.abs_diff(0x10) > 6 {
        return Err(format!(
            "{tag}: titlebar pixel ({tb_r:#04X},{tb_g:#04X},{tb_b:#04X}) does not match #0C0D10"
        ));
    }

    let canvas_x = match lang {
        Lang::En => (w as usize).saturating_sub(12),
        Lang::Ar => 12usize,
    };
    let off = ((h as usize).saturating_sub(12)) * stride + canvas_x * 4;
    let (b, g, r) = (pixels[off], pixels[off + 1], pixels[off + 2]);
    if r == 0xFF && g == 0xFF && b == 0xFF {
        return Err(format!("{tag}: rendered DIB is blank white (0xFFFFFF)"));
    }
    if r.abs_diff(0x10) > 6 || g.abs_diff(0x11) > 6 || b.abs_diff(0x14) > 6 {
        return Err(format!(
            "{tag}: canvas pixel ({r:#04X},{g:#04X},{b:#04X}) does not match matte charcoal #101114"
        ));
    }

    let sb_x = match lang {
        Lang::En => 12usize,
        Lang::Ar => (w as usize).saturating_sub(12),
    };
    let sb_off = ((h as usize) / 2) * stride + sb_x * 4;
    let (sb_b, sb_g, sb_r) = (pixels[sb_off], pixels[sb_off + 1], pixels[sb_off + 2]);
    if sb_r.abs_diff(0x0C) > 6 || sb_g.abs_diff(0x0D) > 6 || sb_b.abs_diff(0x10) > 6 {
        return Err(format!(
            "{tag}: sidebar pixel ({sb_r:#04X},{sb_g:#04X},{sb_b:#04X}) does not match #0C0D10"
        ));
    }

    let mut distinct = HashSet::<u32>::new();
    let mut non_bg_pixels = 0usize;
    let mut gold_pixels = 0usize;
    let mut white_pixels = 0usize;
    let (chunks, _) = pixels.as_chunks::<64>();
    for chunk in chunks {
        let pb = chunk[0];
        let pg = chunk[1];
        let pr = chunk[2];
        if pr == 0xFF && pg == 0xFF && pb == 0xFF {
            white_pixels += 1;
        }
        if pr.abs_diff(0xE5) <= 28 && pg.abs_diff(0xA9) <= 28 && pb.abs_diff(0x3C) <= 28 {
            gold_pixels += 1;
        }
        if pr.abs_diff(0x10) > 10 || pg.abs_diff(0x11) > 10 || pb.abs_diff(0x14) > 10 {
            non_bg_pixels += 1;
        }
        let quantized = ((u32::from(pr) >> 4) << 8)
            | ((u32::from(pg) >> 4) << 4)
            | (u32::from(pb) >> 4);
        distinct.insert(quantized);
    }
    if white_pixels > chunks.len() / 2 {
        return Err(format!(
            "{tag}: buffer appears mostly blank white ({white_pixels}/{})",
            chunks.len()
        ));
    }
    if non_bg_pixels < 300 || distinct.len() < 8 {
        return Err(format!(
            "{tag}: insufficient UI detail (non_bg={non_bg_pixels}, distinct_buckets={})",
            distinct.len()
        ));
    }
    if expect_gold && gold_pixels == 0 {
        return Err(format!("{tag}: Warm Gold accent (#E5A93C) not detected"));
    }
    Ok(())
}

/// Launch the interactive native borderless Win32/Direct2D `LivingPrism v2.4.1` window.
/// Acquires the GUI single-instance mutex when invoked directly; `main.rs` acquires the mutex
/// earlier (before bundle extraction) and calls `run_gui_with_guard`.
pub fn run_gui(root: PathBuf, initial_tab: ActiveTab) -> Result<(), String> {
    let gui_mutex = match NamedMutexGuard::try_acquire_detailed(LAUNCHER_GUI_MUTEX_NAME) {
        Ok(MutexAcquireOutcome::Acquired(guard)) => Some(guard),
        Ok(MutexAcquireOutcome::AlreadyExists | MutexAcquireOutcome::AccessDenied) => {
            let _ = focus_existing_window_by_class(MAIN_WINDOW_CLASS_NAME);
            return Ok(());
        }
        Err(_) => None,
    };
    run_gui_with_guard(root, initial_tab, gui_mutex)
}

/// Launch the interactive native borderless Win32/Direct2D `LivingPrism v2.4.1` window while
/// keeping a caller-acquired `NamedMutexGuard` alive for the entire GUI session.
pub fn run_gui_with_guard(
    root: PathBuf,
    initial_tab: ActiveTab,
    gui_single_instance: Option<NamedMutexGuard>,
) -> Result<(), String> {
    run_gui_with_guard_and_args(root, initial_tab, gui_single_instance, None)
}

/// Same as `run_gui_with_guard`, forwarding an optional explicit `--root` CLI argument so
/// self-swapping auto-updates relaunch cleanly into the exact same workspace after releasing
/// the single-instance GUI mutex.
pub fn run_gui_with_guard_and_args(
    root: PathBuf,
    initial_tab: ActiveTab,
    gui_single_instance: Option<NamedMutexGuard>,
    explicit_cli_root: Option<PathBuf>,
) -> Result<(), String> {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let hr_com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let uninit = hr_com.is_ok();

    let result = (|| -> Result<Option<(PathBuf, Option<PathBuf>)>, String> {
        let wic: IWICImagingFactory = unsafe {
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| format!("WIC factory failed: {e}"))?;

        let opts = D2D1_FACTORY_OPTIONS {
            debugLevel: D2D1_DEBUG_LEVEL_NONE,
        };
        let d2d: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&opts)) }
                .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
            .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;

        let state = UiState::load_read_only_with_options(root, Lang::En, initial_tab, false);
        // Register HKCU Add/Remove Programs ONLY when installed inside %LOCALAPPDATA%\LivingPrism.
        register_hkcu_uninstall_if_managed(&state.workspace);

        let dpi = unsafe { GetDpiForSystem() }.max(96);
        let scale = (dpi as f32) / 96.0;

        // Create hidden first (no WS_VISIBLE) so alpha=0 + DWM chrome apply BEFORE the window paints (zero flash).
        let style: WINDOW_STYLE =
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let ex_style: WINDOW_EX_STYLE = WS_EX_LAYERED;
        let win_w = (LOGICAL_W * scale).round() as i32;
        let win_h = (LOGICAL_H * scale).round() as i32;
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let pos_x = ((screen_w - win_w) / 2).max(20);
        let pos_y = ((screen_h - win_h) / 2).max(20);

        let hinstance = unsafe { GetModuleHandleW(None) }
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        let class_name = register_main_window_class(hinstance);

        let update_committing = Arc::clone(&state.update_committing);
        let mut app = AppWindow {
            hwnd: HWND::default(),
            live_hwnd: Arc::new(Mutex::new(None)),
            dpi,
            tracking_mouse: false,
            wic,
            d2d,
            dw,
            surface: None,
            anim: AnimState::new(state.active_tab, true),
            state,
            cli_root: explicit_cli_root,
            pending_relaunch: None,
            exit_rx: None,
            dl_state_shared: Arc::new(Mutex::new(DownloadState::Idle)),
            dl_cancel: Arc::new(AtomicBool::new(false)),
            update_check_result: Arc::new(Mutex::new(None)),
            update_check_sync: Arc::new(Mutex::new(UpdateCheckSync::default())),
            update_check_cancel: Arc::new(AtomicBool::new(false)),
            update_progress_shared: Arc::new(Mutex::new(UpdateUiState::Idle)),
            update_apply_result: Arc::new(Mutex::new(None)),
            update_apply_cancel: Arc::new(AtomicBool::new(false)),
            update_committing,
            update_apply_handle: None,
            cache_stats_shared: Arc::new(Mutex::new(ShaderCacheStats::default())),
            nv_dxcache_shared: Arc::new(Mutex::new(NvidiaDxCacheStats::default())),
            cache_prune_result: Arc::new(Mutex::new(None)),
            dxcache_repair_result: Arc::new(Mutex::new(None)),
            cache_scan_busy: Arc::new(AtomicBool::new(false)),
            cache_scan_pending: Arc::new(AtomicBool::new(false)),
            cache_scan_gen: Arc::new(AtomicUsize::new(0)),
            cache_prune_busy: Arc::new(AtomicBool::new(false)),
            dxcache_repair_busy: Arc::new(AtomicBool::new(false)),
        };
        let app_ptr: *mut AppWindow = &mut app;

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class_name,
                w!("LivingPrism v2.4.1"),
                style,
                pos_x,
                pos_y,
                win_w,
                win_h,
                None,
                None,
                Some(hinstance.into()),
                Some(app_ptr as *const core::ffi::c_void),
            )
        }
        .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

        let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA) };
        apply_borderless_dwm_chrome(hwnd);

        let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
        let _ = unsafe { UpdateWindow(hwnd) };
        ensure_anim_timer_started(hwnd);

        // Non-blocking startup probe of NVIDIA driver shader-heap size (`512`/`1024`/`2048` MiB).
        if app.state.specs.gpu.vendor == GpuVendor::Nvidia
            && let Some(exe) = app.state.workspace.engine_exe()
        {
            let busy_guard = NvHeapBusyGuard::acquire(Arc::clone(&app.state.nv_heap_probe_count));
            spawn_nvidia_heap_probe(exe, Arc::clone(&app.live_hwnd), None, false, false, busy_guard);
        }
        // Non-blocking startup shader cache size scan (`WM_APP_CACHE_STATS`).
        app.trigger_async_cache_scan();
        // Lightweight, non-blocking read-only GitHub release check (silent on offline/network error).
        app.trigger_update_check(false);

        let mut msg = MSG::default();
        loop {
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if ret.0 <= 0 {
                break;
            }
            let _ = unsafe { TranslateMessage(&msg) };
            unsafe { DispatchMessageW(&msg) };
        }
        // Ensure `ExitProcess` can NEVER kill an active Phase-2 disk commit / self-swap or
        // staging cleanup before relaunch!
        if let Some(handle) = app.update_apply_handle.take()
            && (app.update_committing.load(Ordering::SeqCst) || app.pending_relaunch.is_some())
        {
            let _ = handle.join();
        }
        Ok(app.pending_relaunch.take())
    })();

    if uninit {
        unsafe { CoUninitialize() };
    }

    // Release GUI single-instance mutex BEFORE spawning the newly updated LivingPrism.exe so
    // the relaunched process acquires `LAUNCHER_GUI_MUTEX_NAME` with zero race condition!
    drop(gui_single_instance);
    if let Ok(Some((exe_path, cli_root))) = &result {
        spawn_relaunched_launcher(exe_path, cli_root.as_deref())?;
    }
    result.map(|_| ())
}

fn clear_layered_style(hwnd: HWND) {
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if (ex & (WS_EX_LAYERED.0 as isize)) != 0 {
        let cleared = ex & !(WS_EX_LAYERED.0 as isize);
        unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, cleared) };
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
            )
        };
    }
}

/// Immediately stop any active animation timer, drop `WS_EX_LAYERED`, and settle `AnimState`
/// so hidden/minimized windows or failed `SetTimer` calls stay at `0.0%` idle CPU and visible.
fn stop_and_settle_anim(hwnd: HWND) {
    let settled = unsafe { with_app(hwnd, |app| app.anim.settle(app.state.active_tab)) };
    if let Some((had_timer, had_layered)) = settled {
        if had_timer {
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_ANIM_ID) };
        }
        if had_layered {
            clear_layered_style(hwnd);
        }
    }
}

fn ensure_anim_timer_started(hwnd: HWND) {
    let should_start = unsafe {
        with_app(hwnd, |app| {
            if app.anim.is_running() && !app.anim.timer_active {
                app.anim.timer_active = true;
                true
            } else {
                false
            }
        })
    }
    .unwrap_or(false);
    if should_start {
        let timer_id = unsafe { SetTimer(Some(hwnd), TIMER_ANIM_ID, TIMER_ANIM_MS, None) };
        if timer_id == 0 {
            // SetTimer failed: immediately drop WS_EX_LAYERED and settle so window is never stuck alpha=0!
            stop_and_settle_anim(hwnd);
            clear_layered_style(hwnd);
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
    }
}

/// Borrow `AppWindow` exclusively for the duration of `f` (dropped immediately before returning).
/// Callers MUST NOT invoke any message-dispatching / re-entrant Win32 API inside `f`.
unsafe fn with_app<R>(hwnd: HWND, f: impl FnOnce(&mut AppWindow) -> R) -> Option<R> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWL_USERDATA_IDX) } as *mut AppWindow;
    let app = unsafe { ptr.as_mut() }?;
    Some(f(app))
}

/// Non-blocking background thread that optionally waits on an elevated `nv-profile --mb 2048`
/// process handle (in 250ms slices, capped at 120s, respecting window teardown) and probes the
/// active NVIDIA driver shader-heap size, posting `WM_APP_NV_HEAP_PROBED` while holding `live_hwnd`.
/// `notify_on_success` controls whether reaching `>= 2048` MiB emits a toast (`true` ONLY for
/// explicit user clicks on `Fix NVIDIA Heap`, `false` for silent startup/post-download probes).
fn spawn_nvidia_heap_probe(
    exe: PathBuf,
    live_hwnd: Arc<Mutex<Option<isize>>>,
    wait_proc: Option<ElevatedProcessHandle>,
    fallback_delay_if_no_handle: bool,
    notify_on_success: bool,
    busy_guard: NvHeapBusyGuard,
) {
    let _ = thread::Builder::new()
        .name("livingprism-nv-heap".to_string())
        .spawn(move || {
            let busy_guard = busy_guard;
            if let Some(proc_handle) = wait_proc {
                // Wait up to 120s in 250ms slices for the elevated UAC helper to finish.
                for _ in 0..480 {
                    if live_hwnd
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_none()
                    {
                        return;
                    }
                    if proc_handle.wait_slice(250) {
                        break;
                    }
                }
            } else if fallback_delay_if_no_handle {
                thread::sleep(Duration::from_millis(1500));
            }

            if live_hwnd
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
            {
                return;
            }

            let mb = probe_nvidia_shader_heap_mb(&exe);
            // Release busy guard BEFORE posting WM_APP_NV_HEAP_PROBED so UI repaint sees idle.
            drop(busy_guard);
            // ALWAYS post WM_APP_NV_HEAP_PROBED (`0` == None) so `nv_heap_probe_done` becomes true.
            // Hold `live_hwnd` lock across `PostMessageW` so `WM_DESTROY` cannot race us.
            let guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(raw) = *guard {
                let target_hwnd = HWND(raw as *mut core::ffi::c_void);
                let _ = unsafe {
                    PostMessageW(
                        Some(target_hwnd),
                        WM_APP_NV_HEAP_PROBED,
                        WPARAM(mb.unwrap_or(0) as usize),
                        LPARAM(usize::from(notify_on_success) as isize),
                    )
                };
            }
        });
}

/// Non-blocking background worker for pre-launch NVIDIA 2048 MiB shader-heap setup:
/// waits up to 15 seconds (in 100 ms teardown-aware slices) for the elevated
/// `nv-profile --mb 2048` process to exit, re-probes the active driver heap size off the
/// Win32 UI thread, and posts `WM_APP_NV_HEAP_LAUNCH_READY` back to `hwnd` so the UI never freezes.
fn spawn_nvidia_heap_probe_and_launch(
    exe: PathBuf,
    live_hwnd: Arc<Mutex<Option<isize>>>,
    wait_proc: Option<ElevatedProcessHandle>,
) -> bool {
    thread::Builder::new()
        .name("livingprism-nv-heap-launch".to_string())
        .spawn(move || {
            if let Some(proc_handle) = wait_proc {
                for _ in 0..150 {
                    if live_hwnd
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_none()
                    {
                        return;
                    }
                    if proc_handle.wait_slice(100) {
                        break;
                    }
                }
            } else {
                for _ in 0..5 {
                    if live_hwnd
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_none()
                    {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }

            if live_hwnd
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
            {
                return;
            }

            let verified_mb = probe_nvidia_shader_heap_mb(&exe);
            let guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(raw) = *guard {
                let target_hwnd = HWND(raw as *mut core::ffi::c_void);
                let _ = unsafe {
                    PostMessageW(
                        Some(target_hwnd),
                        WM_APP_NV_HEAP_LAUNCH_READY,
                        WPARAM(verified_mb.unwrap_or(0) as usize),
                        LPARAM(0),
                    )
                };
            }
        })
        .is_ok()
}

/// Non-blocking background shader cache size scanner with generation-tagged results and
/// coalesced re-scan (`pending`) so a scan requested during/after pruning is never dropped
/// and stale pre-prune results can never overwrite fresher post-prune numbers.
#[allow(clippy::too_many_arguments)]
fn spawn_cache_scan(
    root: PathBuf,
    vendor: GpuVendor,
    ram_total_mb: u64,
    live_hwnd: Arc<Mutex<Option<isize>>>,
    shared: Arc<Mutex<ShaderCacheStats>>,
    nv_shared: Arc<Mutex<NvidiaDxCacheStats>>,
    busy: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    scan_gen: Arc<AtomicUsize>,
) {
    scan_gen.fetch_add(1, Ordering::SeqCst);
    pending.store(true, Ordering::SeqCst);
    if busy.swap(true, Ordering::SeqCst) {
        return;
    }
    let busy_thread = Arc::clone(&busy);
    let pending_thread = Arc::clone(&pending);
    let gen_thread = Arc::clone(&scan_gen);
    let spawned = thread::Builder::new()
        .name("livingprism-cache-scan".to_string())
        .spawn(move || {
            loop {
                pending_thread.store(false, Ordering::SeqCst);
                let run_gen = gen_thread.load(Ordering::SeqCst);
                let stats = inspect_shader_cache(&root);
                let nv_stats = inspect_nvidia_dxcache(vendor, ram_total_mb);
                if gen_thread.load(Ordering::SeqCst) == run_gen {
                    *shared.lock().unwrap_or_else(|e| e.into_inner()) = stats;
                    *nv_shared.lock().unwrap_or_else(|e| e.into_inner()) = nv_stats;
                    let guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(raw) = *guard {
                        let target_hwnd = HWND(raw as *mut core::ffi::c_void);
                        let _ = unsafe {
                            PostMessageW(
                                Some(target_hwnd),
                                WM_APP_CACHE_STATS,
                                WPARAM(run_gen),
                                LPARAM(0),
                            )
                        };
                    }
                }
                if !pending_thread.load(Ordering::SeqCst) {
                    busy_thread.store(false, Ordering::SeqCst);
                    if !pending_thread.load(Ordering::SeqCst)
                        || busy_thread.swap(true, Ordering::SeqCst)
                    {
                        break;
                    }
                }
            }
        });
    if spawned.is_err() {
        pending.store(false, Ordering::SeqCst);
        busy.store(false, Ordering::SeqCst);
    }
}

/// Non-blocking background NVIDIA `DXCache` safe rotation & 7-day `.old` pruner
/// posting `WM_APP_NV_DXCACHE_REPAIRED` on completion (strictly a no-op on AMD/Intel).
fn spawn_nvidia_dxcache_repair(
    vendor: GpuVendor,
    ram_total_mb: u64,
    live_hwnd: Arc<Mutex<Option<isize>>>,
    result_slot: Arc<Mutex<Option<NvidiaDxCacheRepairReport>>>,
    busy: Arc<AtomicBool>,
) {
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let live_hwnd_thread = Arc::clone(&live_hwnd);
    let result_slot_thread = Arc::clone(&result_slot);
    let busy_thread = Arc::clone(&busy);
    let spawned = thread::Builder::new()
        .name("livingprism-nv-dxcache-repair".to_string())
        .spawn(move || {
            let report = maintain_nvidia_dxcache(vendor, ram_total_mb);
            *result_slot_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
            busy_thread.store(false, Ordering::Release);
            let guard = live_hwnd_thread.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(raw) = *guard {
                let target_hwnd = HWND(raw as *mut core::ffi::c_void);
                let _ = unsafe {
                    PostMessageW(
                        Some(target_hwnd),
                        WM_APP_NV_DXCACHE_REPAIRED,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
            }
        });
    if spawned.is_err() {
        *result_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(NvidiaDxCacheRepairReport {
            failed_files: 1,
            ..Default::default()
        });
        busy.store(false, Ordering::Release);
        let guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(raw) = *guard {
            let target_hwnd = HWND(raw as *mut core::ffi::c_void);
            let _ = unsafe {
                PostMessageW(
                    Some(target_hwnd),
                    WM_APP_NV_DXCACHE_REPAIRED,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }
}

/// Non-blocking background shader cache pruner posting `WM_APP_CACHE_PRUNED` on completion.
fn spawn_cache_prune(
    root: PathBuf,
    cap: ShaderCacheCap,
    live_hwnd: Arc<Mutex<Option<isize>>>,
    result_slot: Arc<Mutex<Option<Result<PruneReport, String>>>>,
    busy: Arc<AtomicBool>,
) {
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let live_hwnd_thread = Arc::clone(&live_hwnd);
    let result_slot_thread = Arc::clone(&result_slot);
    let busy_thread = Arc::clone(&busy);
    let spawned = thread::Builder::new()
        .name("livingprism-cache-prune".to_string())
        .spawn(move || {
            let res = if is_engine_process_running() {
                Err("Close LivingPrism Engine before pruning shader cache.".to_string())
            } else {
                prune_shader_cache_if_needed(&root, cap)
            };
            *result_slot_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
            busy_thread.store(false, Ordering::Release);
            let guard = live_hwnd_thread.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(raw) = *guard {
                let target_hwnd = HWND(raw as *mut core::ffi::c_void);
                let _ = unsafe {
                    PostMessageW(Some(target_hwnd), WM_APP_CACHE_PRUNED, WPARAM(0), LPARAM(0))
                };
            }
        });
    if spawned.is_err() {
        *result_slot.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Err("Failed starting shader cache prune thread.".to_string()));
        busy.store(false, Ordering::Release);
        let guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(raw) = *guard {
            let target_hwnd = HWND(raw as *mut core::ffi::c_void);
            let _ = unsafe {
                PostMessageW(Some(target_hwnd), WM_APP_CACHE_PRUNED, WPARAM(0), LPARAM(0))
            };
        }
    }
}

/// Non-blocking waiter for an elevated TDR registry toggle; notifies `WM_APP_TDR_PROBED` once done.
fn spawn_tdr_probe(
    live_hwnd: Arc<Mutex<Option<isize>>>,
    wait_proc: Option<ElevatedProcessHandle>,
    enable_10s: bool,
) {
    let _ = thread::Builder::new()
        .name("livingprism-tdr".to_string())
        .spawn(move || {
            if let Some(proc_handle) = wait_proc {
                for _ in 0..120 {
                    if live_hwnd
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_none()
                    {
                        return;
                    }
                    if proc_handle.wait_slice(250) {
                        break;
                    }
                }
            } else {
                thread::sleep(Duration::from_millis(800));
            }
            let guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(raw) = *guard {
                let target_hwnd = HWND(raw as *mut core::ffi::c_void);
                let _ = unsafe {
                    PostMessageW(
                        Some(target_hwnd),
                        WM_APP_TDR_PROBED,
                        WPARAM(usize::from(enable_10s)),
                        LPARAM(0),
                    )
                };
            }
        });
}

/// Non-blocking read-only background check against GitHub Releases API; notifies
/// `WM_APP_UPDATE_CHECKED` so the UI thread atomically consumes `(busy, manual)` under one mutex.
/// NEVER downloads binaries automatically.
fn spawn_update_check(
    live_hwnd: Arc<Mutex<Option<isize>>>,
    result_slot: Arc<Mutex<Option<Result<UpdateCheckResult, String>>>>,
    sync: Arc<Mutex<UpdateCheckSync>>,
    cancel: Arc<AtomicBool>,
    startup_delay_ms: u64,
) {
    let live_hwnd_thread = Arc::clone(&live_hwnd);
    let result_slot_thread = Arc::clone(&result_slot);
    let sync_thread = Arc::clone(&sync);
    let spawned = thread::Builder::new()
        .name("livingprism-upd-chk".to_string())
        .spawn(move || {
            let clear_sync = || {
                let mut s = sync_thread.lock().unwrap_or_else(|e| e.into_inner());
                s.busy = false;
                s.manual = false;
            };
            if startup_delay_ms > 0 {
                let slices = startup_delay_ms.div_ceil(100);
                for _ in 0..slices {
                    if sync_thread.lock().unwrap_or_else(|e| e.into_inner()).manual {
                        break;
                    }
                    if cancel.load(Ordering::Acquire)
                        || live_hwnd_thread
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .is_none()
                    {
                        clear_sync();
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
            if cancel.load(Ordering::Acquire)
                || live_hwnd_thread
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_none()
            {
                clear_sync();
                return;
            }
            let outcome = check_for_github_update(&cancel);
            *result_slot_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);

            let guard = live_hwnd_thread.lock().unwrap_or_else(|e| e.into_inner());
            let posted = if let Some(raw) = *guard {
                let target_hwnd = HWND(raw as *mut core::ffi::c_void);
                unsafe {
                    PostMessageW(Some(target_hwnd), WM_APP_UPDATE_CHECKED, WPARAM(0), LPARAM(0))
                }
                .is_ok()
            } else {
                false
            };
            if !posted {
                clear_sync();
            }
        });
    if spawned.is_err() {
        *result_slot.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Err("Failed starting update check thread.".to_string()));
        let guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
        let posted = if let Some(raw) = *guard {
            let target_hwnd = HWND(raw as *mut core::ffi::c_void);
            unsafe { PostMessageW(Some(target_hwnd), WM_APP_UPDATE_CHECKED, WPARAM(0), LPARAM(0)) }
                .is_ok()
        } else {
            false
        };
        if !posted {
            let mut s = sync.lock().unwrap_or_else(|e| e.into_inner());
            s.busy = false;
            s.manual = false;
        }
    }
}

/// One-time bilingual pre-launch prompt offering to configure NVIDIA's 2048 MiB driver shader
/// heap (`0x001ABC0F`) for `LivingPrismEngine.exe` and `larp.exe` via UAC (`nv-profile --mb 2048`).
fn confirm_nvidia_heap_prelaunch_dialog(
    owner: HWND,
    is_ar: bool,
    current_mb: Option<u32>,
    fallback_cap_mb: Option<&str>,
) -> bool {
    let cur_en = match current_mb {
        Some(mb) => format!("{mb} MiB"),
        None => "512 MiB (driver default)".to_string(),
    };
    let cur_ar = match current_mb {
        Some(mb) => format!("{mb} MiB"),
        None => "512 MiB (افتراضي التعريف)".to_string(),
    };
    let no_line_en = match fallback_cap_mb {
        Some(cap) => format!(
            "• No — Remember this choice (don't ask again) and launch with the safe {cap} MiB fallback cap."
        ),
        None => "• No — Remember this choice (don't ask again) and launch with the current shader heap."
            .to_string(),
    };
    let no_line_ar = match fallback_cap_mb {
        Some(cap) => format!(
            "• لا — حفظ اختيارك وعدم السؤال مجدداً، والتشغيل الآن مع الحماية التلقائية ({cap} MiB)."
        ),
        None => "• لا — حفظ اختيارك وعدم السؤال مجدداً، والتشغيل بالإعداد الحالي.".to_string(),
    };
    let (title, body) = if is_ar {
        (
            "إعداد ذاكرة شيدر NVIDIA (2048 MiB) — LivingPrism",
            format!(
                "ملف تعريف NVIDIA الحالي لـ LivingPrismEngine.exe يعمل على {cur_ar}.\n\
                 رفع ذاكرة الشيدر إلى 2048 MiB لمرة واحدة يمنع تقطّع الشيدر وكراش 0x887A0005 بأعلى FPS.\n\n\
                 هل تريد تطبيق ملف NVIDIA 2048 MiB الآن (طلب مسؤول UAC لمرة واحدة)؟\n\n\
                 • نعم — تطبيق 2048 MiB مرة واحدة ثم تشغيل اللعبة فوراً.\n\
                 {no_line_ar}"
            ),
        )
    } else {
        (
            "NVIDIA Shader Heap Setup (2048 MiB) — LivingPrism",
            format!(
                "LivingPrismEngine.exe is currently using NVIDIA's {cur_en} shader heap.\n\
                 Raising the NVIDIA driver profile to 2048 MiB once prevents shader-heap thrash and 0x887A0005 crashes at full FPS.\n\n\
                 Apply the one-time 2048 MiB NVIDIA profile now (Administrator UAC prompt)?\n\n\
                 • Yes — Configure 2048 MiB once, then launch the game.\n\
                 {no_line_en}"
            ),
        )
    };
    let h_title = HSTRING::from(title);
    let h_body = HSTRING::from(body);
    let res = unsafe {
        MessageBoxW(
            if owner.0.is_null() { None } else { Some(owner) },
            &h_body,
            &h_title,
            MB_YESNO | MB_ICONINFORMATION,
        )
    };
    res == IDYES
}

unsafe fn execute_post_op(hwnd: HWND, op: PostWindowOp) {
    match op {
        PostWindowOp::None => {}
        PostWindowOp::StartAnimTimer => {
            ensure_anim_timer_started(hwnd);
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
        PostWindowOp::BrowseGameDir(initial) => {
            let is_ar = unsafe { with_app(hwnd, |app| app.state.lang == Lang::Ar) }.unwrap_or(false);
            let title = if is_ar {
                "اختر مجلد تثبيت اللعبة"
            } else {
                "Select Game Installation Folder"
            };
            if let Some(dir) = pick_folder_dialog(hwnd, initial.as_deref(), title) {
                let _ = unsafe { with_app(hwnd, |app| app.apply_selected_game_dir(&dir)) };
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
        }
        PostWindowOp::BrowseImportAmdnr => {
            if is_engine_process_running() {
                let _ = unsafe {
                    with_app(hwnd, |app| {
                        app.set_toast(
                            ToastKind::Warning,
                            "Close LivingPrism Engine before importing AMDNR.",
                            "أغلق محرك LivingPrism قبل استيراد AMDNR.",
                        );
                    })
                };
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                return;
            }
            let is_ar = unsafe { with_app(hwnd, |app| app.state.lang == Lang::Ar) }.unwrap_or(false);
            let title = if is_ar {
                "اختر مجلد إصدار AMDNR"
            } else {
                "Select AMDNR Release Folder"
            };
            if let Some(dir) = pick_folder_dialog(hwnd, None, title) {
                let _ = unsafe { with_app(hwnd, |app| app.apply_imported_amdnr(&dir)) };
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
        }
        PostWindowOp::ImportSaveLatest => {
            let snap = unsafe {
                with_app(hwnd, |app| {
                    (
                        app.state.lang == Lang::Ar,
                        app.state.workspace.clone(),
                        app.state.health.game_dir.clone(),
                        app.state.active_save.is_some()
                            || dir_has_any_entries(&workspace_saves_dir(&app.state.workspace)),
                        app.state.external_saves.first().cloned(),
                    )
                })
            };
            if let Some((is_ar, ws, game_dir, has_existing, Some(top))) = snap {
                if is_engine_process_running() {
                    let _ = unsafe {
                        with_app(hwnd, |app| {
                            app.set_toast(
                                ToastKind::Warning,
                                "Close LivingPrism Engine before importing saves.",
                                "أغلق محرك LivingPrism قبل استيراد التخزينات.",
                            );
                        })
                    };
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                    return;
                }
                let proceed = !has_existing
                    || confirm_save_import_dialog(hwnd, is_ar, &top.source_label, &top.summary);
                if proceed {
                    if unsafe { with_app(hwnd, |_| ()) }.is_none() {
                        return;
                    }
                    if is_engine_process_running() {
                        let _ = unsafe {
                            with_app(hwnd, |app| {
                                app.set_toast(
                                    ToastKind::Warning,
                                    "Close LivingPrism Engine before importing saves.",
                                    "أغلق محرك LivingPrism قبل استيراد التخزينات.",
                                );
                            })
                        };
                        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                        return;
                    }
                    let res = import_saves_from(&ws, &top.saves_dir, game_dir.as_deref());
                    let mut err_dialog: Option<String> = None;
                    let alive = unsafe {
                        with_app(hwnd, |app| match res {
                            Ok(rep) => {
                                app.state.refresh_from_disk();
                                let n = rep.files_copied;
                                let src = rep.source_label;
                                if rep.backup_dir.is_some() {
                                    app.set_toast(
                                        ToastKind::Success,
                                        format!(
                                            "Imported {n} save files from {src} (backup saved)."
                                        ),
                                        format!(
                                            "تم استيراد {n} ملف تخزينة من {src} وحفظ نسخة احتياطية."
                                        ),
                                    );
                                } else {
                                    app.set_toast(
                                        ToastKind::Success,
                                        format!("Imported {n} save files from {src}."),
                                        format!("تم استيراد {n} ملف تخزينة من {src}."),
                                    );
                                }
                            }
                            Err(e) => {
                                app.set_toast(
                                    ToastKind::Error,
                                    e.clone(),
                                    format!("فشل استيراد التخزينة: {e}"),
                                );
                                err_dialog = Some(e);
                            }
                        })
                    }
                    .is_some();
                    if !alive {
                        return;
                    }
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                    if let Some(e) = err_dialog {
                        let (mb_title, mb_body) = if is_ar {
                            (
                                "فشل استيراد التخزينة — LivingPrism",
                                format!("تعذّر استيراد التخزينة:\n\n{e}"),
                            )
                        } else {
                            (
                                "Save Import Failed — LivingPrism",
                                format!("Could not import saves:\n\n{e}"),
                            )
                        };
                        let h_title = HSTRING::from(mb_title);
                        let h_body = HSTRING::from(mb_body);
                        let _ = unsafe {
                            MessageBoxW(Some(hwnd), &h_body, &h_title, MB_OK | MB_ICONERROR)
                        };
                    }
                }
            }
        }
        PostWindowOp::BrowseImportSave => {
            let snap = unsafe {
                with_app(hwnd, |app| {
                    (
                        app.state.lang == Lang::Ar,
                        app.state.workspace.clone(),
                        app.state.health.game_dir.clone(),
                        app.state.active_save.is_some()
                            || dir_has_any_entries(&workspace_saves_dir(&app.state.workspace)),
                    )
                })
            };
            if let Some((is_ar, ws, game_dir, has_existing)) = snap {
                let title = if is_ar {
                    "اختر مجلد التخزينة أو اللانشر القديم"
                } else {
                    "Select Save / Old Launcher Folder"
                };
                if let Some(picked) = pick_folder_dialog(hwnd, None, title) {
                    if unsafe { with_app(hwnd, |_| ()) }.is_none() {
                        return;
                    }
                    let resolved = resolve_saves_dir(&picked, game_dir.as_deref())
                        .and_then(|sdir| inspect_saves_dir(&sdir).map(|sum| (sdir, sum)));
                    let Some((sdir, summary)) = resolved else {
                        let alive = unsafe {
                            with_app(hwnd, |app| {
                                app.set_toast(
                                    ToastKind::Error,
                                    "No valid saves found in selected folder.",
                                    "لم يتم العثور على ملفات تخزينة صالحة في المجلد المختار.",
                                );
                            })
                        }
                        .is_some();
                        if !alive {
                            return;
                        }
                        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                        let (mb_title, mb_body) = if is_ar {
                            (
                                "لم يتم العثور على تخزينة — LivingPrism",
                                format!(
                                    "لم يتم العثور على ملفات تخزينة صالحة داخل المجلد المختار:\n{}\n\n\
                                     اختر أحد المجلدات التالية:\n\
                                     • مجلد اللانشر القديم (مثل Larp أو VODKA أو Legend)\n\
                                     • مجلد data\\7952987A\\saves\n\
                                     • مجلد البروفايل 0009000000000001",
                                    picked.display()
                                ),
                            )
                        } else {
                            (
                                "No Valid Saves Found — LivingPrism",
                                format!(
                                    "No valid save files were found inside the selected folder:\n{}\n\n\
                                     Please select one of the following:\n\
                                     • Your old launcher folder (e.g. Larp, VODKA, or Legend)\n\
                                     • The data\\7952987A\\saves folder\n\
                                     • The profile folder 0009000000000001",
                                    picked.display()
                                ),
                            )
                        };
                        let h_title = HSTRING::from(mb_title);
                        let h_body = HSTRING::from(mb_body);
                        let _ = unsafe {
                            MessageBoxW(Some(hwnd), &h_body, &h_title, MB_OK | MB_ICONWARNING)
                        };
                        return;
                    };
                    let own_saves = workspace_saves_dir(&ws);
                    if is_path_equal_or_child_ci(&sdir, &own_saves)
                        || is_path_equal_or_child_ci(&own_saves, &sdir)
                    {
                        let alive = unsafe {
                            with_app(hwnd, |app| {
                                app.set_toast(
                                    ToastKind::Warning,
                                    "Selected folder is already this workspace's active saves folder.",
                                    "المجلد المختار هو بالفعل مجلد التخزينات النشط في مساحة العمل.",
                                );
                            })
                        }
                        .is_some();
                        if !alive {
                            return;
                        }
                        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                        let (mb_title, mb_body) = if is_ar {
                            (
                                "نفس مجلد التخزينات — LivingPrism",
                                format!(
                                    "المجلد المختار هو بالفعل مجلد التخزينات النشط حالياً في LivingPrism:\n{}",
                                    sdir.display()
                                ),
                            )
                        } else {
                            (
                                "Already Active Saves Folder — LivingPrism",
                                format!(
                                    "The selected folder is already this workspace's active saves folder:\n{}",
                                    sdir.display()
                                ),
                            )
                        };
                        let h_title = HSTRING::from(mb_title);
                        let h_body = HSTRING::from(mb_body);
                        let _ = unsafe {
                            MessageBoxW(
                                Some(hwnd),
                                &h_body,
                                &h_title,
                                MB_OK | MB_ICONINFORMATION,
                            )
                        };
                        return;
                    }
                    let label = infer_source_label(&picked, &sdir);
                    let proceed =
                        !has_existing || confirm_save_import_dialog(hwnd, is_ar, &label, &summary);
                    if proceed {
                        if unsafe { with_app(hwnd, |_| ()) }.is_none() {
                            return;
                        }
                        if is_engine_process_running() {
                            let _ = unsafe {
                                with_app(hwnd, |app| {
                                    app.set_toast(
                                        ToastKind::Warning,
                                        "Close LivingPrism Engine before importing saves.",
                                        "أغلق محرك LivingPrism قبل استيراد التخزينات.",
                                    );
                                })
                            };
                            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                            return;
                        }
                        let res = import_saves_from(&ws, &picked, game_dir.as_deref());
                        let mut err_dialog: Option<String> = None;
                        let alive = unsafe {
                            with_app(hwnd, |app| match res {
                                Ok(rep) => {
                                    app.state.refresh_from_disk();
                                    let n = rep.files_copied;
                                    let src = rep.source_label;
                                    if rep.backup_dir.is_some() {
                                        app.set_toast(
                                            ToastKind::Success,
                                            format!(
                                                "Imported {n} save files from {src} (backup saved)."
                                            ),
                                            format!(
                                                "تم استيراد {n} ملف تخزينة من {src} وحفظ نسخة احتياطية."
                                            ),
                                        );
                                    } else {
                                        app.set_toast(
                                            ToastKind::Success,
                                            format!("Imported {n} save files from {src}."),
                                            format!("تم استيراد {n} ملف تخزينة من {src}."),
                                        );
                                    }
                                }
                                Err(e) => {
                                    app.set_toast(
                                        ToastKind::Error,
                                        e.clone(),
                                        format!("فشل استيراد التخزينة: {e}"),
                                    );
                                    err_dialog = Some(e);
                                }
                            })
                        }
                        .is_some();
                        if !alive {
                            return;
                        }
                        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                        if let Some(e) = err_dialog {
                            let (mb_title, mb_body) = if is_ar {
                                (
                                    "فشل استيراد التخزينة — LivingPrism",
                                    format!("تعذّر استيراد التخزينة من:\n{}\n\nالسبب: {e}", picked.display()),
                                )
                            } else {
                                (
                                    "Save Import Failed — LivingPrism",
                                    format!("Could not import saves from:\n{}\n\nDetails: {e}", picked.display()),
                                )
                            };
                            let h_title = HSTRING::from(mb_title);
                            let h_body = HSTRING::from(mb_body);
                            let _ = unsafe {
                                MessageBoxW(Some(hwnd), &h_body, &h_title, MB_OK | MB_ICONERROR)
                            };
                        }
                    }
                }
            }
        }
        PostWindowOp::RestoreSaveBackup(slot_id) => {
            let snap = unsafe {
                with_app(hwnd, |app| {
                    let slot = app
                        .state
                        .save_backups
                        .iter()
                        .find(|s| s.id == slot_id)
                        .cloned();
                    (
                        app.state.lang == Lang::Ar,
                        app.state.workspace.clone(),
                        app.state.health.game_dir.clone(),
                        slot,
                    )
                })
            };
            if let Some((is_ar, ws, game_dir, Some(slot))) = snap {
                if is_engine_process_running() {
                    let _ = unsafe {
                        with_app(hwnd, |app| {
                            app.set_toast(
                                ToastKind::Warning,
                                "Close LivingPrism Engine before restoring a save backup.",
                                "أغلق محرك LivingPrism قبل استرجاع نسخة التخزينة.",
                            );
                        })
                    };
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                    return;
                }
                if confirm_save_restore_dialog(hwnd, is_ar, &slot) {
                    if is_engine_process_running() {
                        let _ = unsafe {
                            with_app(hwnd, |app| {
                                app.set_toast(
                                    ToastKind::Warning,
                                    "Close LivingPrism Engine before restoring a save backup.",
                                    "أغلق محرك LivingPrism قبل استرجاع نسخة التخزينة.",
                                );
                            })
                        };
                        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                        return;
                    }
                    let res = restore_save_backup(&ws, &slot.id, game_dir.as_deref());
                    let _ = unsafe {
                        with_app(hwnd, |app| match res {
                            Ok(rep) => {
                                app.state.refresh_from_disk();
                                let n = rep.files_restored;
                                app.set_toast(
                                    ToastKind::Success,
                                    format!("Restored {n} save file(s) safely (pre-restore snapshot saved)."),
                                    format!("تم استرجاع {n} ملف تخزينة بأمان (مع حفظ لقطة أمان مسبقة)."),
                                );
                            }
                            Err(e) => app.set_toast(
                                ToastKind::Error,
                                e.clone(),
                                format!("فشل استرجاع النسخة: {e}"),
                            ),
                        })
                    };
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
            }
        }
        PostWindowOp::ApplyNvidiaHeap2048(root) => {
            let busy_guard_opt = unsafe {
                with_app(hwnd, |app| {
                    if app.state.is_updating() {
                        return None;
                    }
                    Some(NvHeapBusyGuard::acquire(Arc::clone(
                        &app.state.nv_heap_probe_count,
                    )))
                })
            }
            .flatten();
            let Some(busy_guard) = busy_guard_opt else {
                return;
            };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };

            let res = launch_nvidia_shader_heap_2048_elevated(&root);
            let mut proc_handle_opt: Option<ElevatedProcessHandle> = None;
            let probe_ctx = unsafe {
                with_app(hwnd, |app| match res {
                    Ok(ElevatedLaunchOutcome::Started(proc_opt)) => {
                        proc_handle_opt = proc_opt;
                        app.set_toast(
                            ToastKind::Success,
                            "Launched NVIDIA 2048 MB Shader Heap profile setup.",
                            "تم تشغيل إعداد NVIDIA 2048 MB Shader Heap بنجاح.",
                        );
                        app.state
                            .workspace
                            .engine_exe()
                            .map(|exe| (exe, Arc::clone(&app.live_hwnd)))
                    }
                    Ok(ElevatedLaunchOutcome::UserCancelled) => {
                        let _ = mark_nvidia_heap_prompt_declined(&root);
                        app.state.nv_heap_prompt_declined = true;
                        if let Some(cap_mb) = nvidia_resident_cap_fallback_mb(
                            app.state.specs.gpu.vendor,
                            app.state.nv_shader_heap_mb,
                            app.state.specs.gpu.vram_mb,
                        ) {
                            app.set_toast(
                                ToastKind::Warning,
                                format!(
                                    "UAC declined — automatic safe fallback (LARP_MAX_RESIDENT_MB={cap_mb}) stays active."
                                ),
                                format!(
                                    "تم إلغاء صلاحيات المسؤول — الحماية التلقائية (LARP_MAX_RESIDENT_MB={cap_mb}) نشطة لمنع الكراش."
                                ),
                            );
                        } else {
                            app.set_toast(
                                ToastKind::Warning,
                                "UAC prompt cancelled — NVIDIA profile was not modified.",
                                "تم إلغاء طلب الصلاحيات — لم يتم تعديل ملف NVIDIA.",
                            );
                        }
                        None
                    }
                    Err(e) => {
                        app.set_toast(
                            ToastKind::Error,
                            e.clone(),
                            format!("تعذّر تطبيق NVIDIA Shader Heap: {e}"),
                        );
                        None
                    }
                })
            }
            .flatten();

            if let Some((exe, live_hwnd)) = probe_ctx {
                spawn_nvidia_heap_probe(exe, live_hwnd, proc_handle_opt, true, true, busy_guard);
            } else {
                drop(busy_guard);
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
        PostWindowOp::PromptNvidiaHeapAndLaunch => {
            // Atomically claim the pending-launch slot so double-clicks / concurrent launches
            // cannot stack while the dialog or off-thread UAC waiter is in flight.
            let snap = unsafe {
                with_app(hwnd, |app| {
                    if app.state.nv_heap_launch_pending {
                        return None;
                    }
                    app.state.nv_heap_launch_pending = true;
                    Some((
                        app.state.root.clone(),
                        app.state.lang == Lang::Ar,
                        app.state.specs.gpu.vendor,
                        app.state.specs.gpu.vram_mb,
                        app.state.nv_shader_heap_mb,
                        app.state.workspace.engine_exe(),
                        Arc::clone(&app.live_hwnd),
                    ))
                })
            }
            .flatten();
            let Some((root, is_ar, gpu_vendor, gpu_vram_mb, current_mb, exe_opt, live_hwnd)) = snap
            else {
                return;
            };
            let fallback_cap =
                nvidia_resident_cap_fallback_mb(gpu_vendor, current_mb, gpu_vram_mb);
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };

            if let Some(exe) = exe_opt {
                let accepted =
                    confirm_nvidia_heap_prelaunch_dialog(hwnd, is_ar, current_mb, fallback_cap);
                if accepted {
                    match launch_nvidia_shader_heap_2048_elevated(&root) {
                        Ok(ElevatedLaunchOutcome::Started(proc_opt)) => {
                            let _ = unsafe {
                                with_app(hwnd, |app| {
                                    app.set_toast(
                                        ToastKind::Success,
                                        "Applying NVIDIA 2048 MB Shader Heap — launching once complete...",
                                        "جارٍ تطبيق ذاكرة شيدر NVIDIA 2048 MB — سيبدأ التشغيل فور الاكتمال...",
                                    );
                                })
                            };
                            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                            // Offload elevated process wait + DRS re-probe strictly off the Win32 UI thread;
                            // completion arrives asynchronously via `WM_APP_NV_HEAP_LAUNCH_READY`.
                            if spawn_nvidia_heap_probe_and_launch(exe, live_hwnd, proc_opt) {
                                return;
                            }
                            let _ = unsafe {
                                with_app(hwnd, |app| {
                                    app.state.nv_heap_launch_pending = false;
                                    app.state.nv_heap_prompt_declined = true;
                                    app.set_toast(
                                        ToastKind::Warning,
                                        "Could not start NVIDIA heap monitor — launching with safe fallback.",
                                        "تعذّر بدء مراقب ذاكرة الشيدر — التشغيل مع الحماية التلقائية.",
                                    );
                                })
                            };
                        }
                        Ok(ElevatedLaunchOutcome::UserCancelled) => {
                            let _ = mark_nvidia_heap_prompt_declined(&root);
                            let _ = unsafe {
                                with_app(hwnd, |app| {
                                    app.state.nv_heap_launch_pending = false;
                                    app.state.nv_heap_prompt_declined = true;
                                    if let Some(cap_mb) = fallback_cap {
                                        app.set_toast(
                                            ToastKind::Warning,
                                            format!(
                                                "UAC declined — launching with safe LARP_MAX_RESIDENT_MB={cap_mb} fallback."
                                            ),
                                            format!(
                                                "تم إلغاء صلاحيات المسؤول — التشغيل مع الحماية التلقائية (LARP_MAX_RESIDENT_MB={cap_mb})."
                                            ),
                                        );
                                    } else {
                                        app.set_toast(
                                            ToastKind::Warning,
                                            "UAC declined — launching with current NVIDIA shader heap.",
                                            "تم إلغاء صلاحيات المسؤول — التشغيل بذاكرة شيدر NVIDIA الحالية.",
                                        );
                                    }
                                })
                            };
                        }
                        Err(e) => {
                            let _ = unsafe {
                                with_app(hwnd, |app| {
                                    app.state.nv_heap_launch_pending = false;
                                    app.state.nv_heap_prompt_declined = true;
                                    app.set_toast(
                                        ToastKind::Warning,
                                        format!("NVIDIA heap setup skipped ({e}) — launching with safe fallback."),
                                        format!("تم تخطي إعداد ذاكرة الشيدر ({e}) — التشغيل مع الحماية التلقائية."),
                                    );
                                })
                            };
                        }
                    }
                } else {
                    let _ = mark_nvidia_heap_prompt_declined(&root);
                    let _ = unsafe {
                        with_app(hwnd, |app| {
                            app.state.nv_heap_launch_pending = false;
                            app.state.nv_heap_prompt_declined = true;
                            if let Some(cap_mb) = fallback_cap {
                                app.set_toast(
                                    ToastKind::Warning,
                                    format!(
                                        "Skipped 2048 MB NVIDIA heap setup — safe LARP_MAX_RESIDENT_MB={cap_mb} fallback active."
                                    ),
                                    format!(
                                        "تم تخطي رفع ذاكرة الشيدر — الحماية التلقائية (LARP_MAX_RESIDENT_MB={cap_mb}) نشطة."
                                    ),
                                );
                            } else {
                                app.set_toast(
                                    ToastKind::Warning,
                                    "Skipped 2048 MB NVIDIA heap setup — launching with current shader heap.",
                                    "تم تخطي رفع ذاكرة الشيدر — التشغيل بذاكرة الشيدر الحالية.",
                                );
                            }
                        })
                    };
                }
            } else {
                let _ = unsafe {
                    with_app(hwnd, |app| {
                        app.state.nv_heap_launch_pending = false;
                    })
                };
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            let next_op = unsafe { with_app(hwnd, AppWindow::launch_game) };
            if let Some(op) = next_op
                && !matches!(op, PostWindowOp::PromptNvidiaHeapAndLaunch)
            {
                unsafe { execute_post_op(hwnd, op) };
            }
        }
        PostWindowOp::ToggleTdrGuard(enable_10s) => {
            let res = launch_tdr_guard_elevated(enable_10s);
            let mut proc_handle_opt: Option<ElevatedProcessHandle> = None;
            let live_opt = unsafe {
                with_app(hwnd, |app| match res {
                    Ok(ElevatedLaunchOutcome::Started(proc_opt)) => {
                        proc_handle_opt = proc_opt;
                        app.set_toast(
                            ToastKind::Success,
                            if enable_10s {
                                "Applying 10s Windows TDR Guard (reboot required)..."
                            } else {
                                "Restoring default Windows TDR settings (reboot required)..."
                            },
                            if enable_10s {
                                "جارٍ تفعيل حماية TDR 10 ثوانٍ (يتطلب إعادة تشغيل ويندوز)..."
                            } else {
                                "جارٍ استعادة إعدادات TDR الافتراضية (يتطلب إعادة تشغيل ويندوز)..."
                            },
                        );
                        Some(Arc::clone(&app.live_hwnd))
                    }
                    Ok(ElevatedLaunchOutcome::UserCancelled) => {
                        app.set_toast(
                            ToastKind::Warning,
                            "UAC prompt cancelled — Windows TDR registry was not modified.",
                            "تم إلغاء طلب الصلاحيات — لم يتم تعديل سجل Windows TDR.",
                        );
                        None
                    }
                    Err(e) => {
                        app.set_toast(
                            ToastKind::Error,
                            e.clone(),
                            format!("تعذّر تعديل سجل Windows TDR: {e}"),
                        );
                        None
                    }
                })
            }
            .flatten();
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            if let Some(live_hwnd) = live_opt {
                spawn_tdr_probe(live_hwnd, proc_handle_opt, enable_10s);
            }
        }
        PostWindowOp::OpenLogs(root) => {
            let res = open_logs_folder(&root);
            let _ = unsafe { with_app(hwnd, |app| app.finish_open_logs(res)) };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
        PostWindowOp::OpenCrashReport(root, report) => {
            let res = open_report_or_logs(&root, report.as_deref());
            let _ = unsafe { with_app(hwnd, |app| app.finish_open_logs(res)) };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
        PostWindowOp::RevealSupportZip(root, zip_path) => {
            if let Err(e) = reveal_file_in_explorer(&root, &zip_path) {
                let _ = unsafe {
                    with_app(hwnd, |app| {
                        app.set_toast(
                            ToastKind::Warning,
                            format!("Support bundle saved (could not open Explorer: {e})"),
                            format!("تم حفظ حزمة الدعم (تعذّر فتح المستكشف: {e})"),
                        );
                    })
                };
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
        PostWindowOp::OpenUrl(url) => {
            let res = open_url(&url);
            let _ = unsafe { with_app(hwnd, |app| app.finish_open_url(res)) };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
        PostWindowOp::OpenReleaseNotes(url) => {
            let res = if crate::updater::validate_release_page_url(&url) {
                open_url(&url)
            } else {
                Err("Refusing non-LivingPrism release notes URL".to_string())
            };
            let _ = unsafe { with_app(hwnd, |app| app.finish_open_release_notes(res)) };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
        PostWindowOp::FetchAndOpenAmdnrRelease => {
            let cancel_opt = unsafe {
                with_app(hwnd, |app| {
                    app.set_toast(
                        ToastKind::Success,
                        "Opening latest official AMDNR release...",
                        "جاري فتح أحدث إصدار رسمي من AMDNR...",
                    );
                    Arc::clone(&app.dl_cancel)
                })
            };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            let cancel = cancel_opt.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
            let spawned = std::thread::Builder::new()
                .name("livingprism-rel".to_string())
                .spawn(move || {
                    struct StaComGuard(bool);
                    impl Drop for StaComGuard {
                        fn drop(&mut self) {
                            if self.0 {
                                unsafe { CoUninitialize() };
                            }
                        }
                    }
                    let hr = unsafe {
                        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                    };
                    let _com = StaComGuard(hr.is_ok());
                    let url = fetch_latest_amdnr_release_url(&cancel);
                    if !cancel.load(Ordering::Acquire) {
                        let _ = open_url(&url);
                    }
                });
            if spawned.is_err() {
                let res = open_url(AMDNR_OFFICIAL_URL);
                let _ = unsafe { with_app(hwnd, |app| app.finish_open_url(res)) };
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
        }
        PostWindowOp::ConfirmUninstall => {
            let snapshot = unsafe {
                with_app(hwnd, |app| {
                    (app.state.lang == Lang::Ar, app.state.workspace.clone())
                })
            };
            if let Some((is_ar, ws)) = snapshot {
                let cur_exe = std::env::current_exe().ok();
                let managed_root = WorkspacePaths::default_managed_dir();
                let shortcuts = default_shortcut_paths();
                let plan = build_uninstall_plan(
                    &ws,
                    cur_exe.as_deref(),
                    &managed_root,
                    &shortcuts,
                );
                if confirm_uninstall_dialog(hwnd, is_ar, &plan) {
                    match execute_uninstall_plan(&plan, true) {
                        Ok(rep) => {
                            if rep.scheduled_self_delete {
                                let _ = unsafe { DestroyWindow(hwnd) };
                                return;
                            }
                            let n = rep.removed_paths.len();
                            let _ = unsafe {
                                with_app(hwnd, |app| {
                                    app.state.refresh_from_disk();
                                    app.set_toast(
                                        ToastKind::Success,
                                        format!(
                                            "Uninstall complete ({n} item(s) removed). Game files & Saves untouched."
                                        ),
                                        format!(
                                            "اكتمل إلغاء التثبيت (إزالة {n} عنصر). ملفات اللعبة والتخزينات لم تُمس."
                                        ),
                                    );
                                })
                            };
                            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                        }
                        Err(e) => {
                            let _ = unsafe {
                                with_app(hwnd, |app| {
                                    app.set_toast(
                                        ToastKind::Error,
                                        e.clone(),
                                        format!("فشل إلغاء التثبيت: {e}"),
                                    )
                                })
                            };
                            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                        }
                    }
                }
            }
        }
        PostWindowOp::Minimize => {
            stop_and_settle_anim(hwnd);
            let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        }
        PostWindowOp::HideForGame => {
            stop_and_settle_anim(hwnd);
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        PostWindowOp::Restore => {
            let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
            let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
            let _ = unsafe { SetForegroundWindow(hwnd) };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
        PostWindowOp::Close => {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }

    if msg == WM_NCCALCSIZE && wparam.0 != 0 {
        return LRESULT(0);
    }

    if msg == WM_CREATE {
        let cs = lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
        let mut initial_resize: Option<(i32, i32)> = None;
        if let Some(cs_ref) = unsafe { cs.as_ref() } {
            let ptr = cs_ref.lpCreateParams as *mut AppWindow;
            let cur_dpi = unsafe { GetDpiForWindow(hwnd) };
            if let Some(app) = unsafe { ptr.as_mut() } {
                app.hwnd = hwnd;
                *app.live_hwnd.lock().unwrap_or_else(|e| e.into_inner()) = Some(hwnd.0 as isize);
                if cur_dpi >= 96 && cur_dpi != app.dpi {
                    app.dpi = cur_dpi;
                    let scale = (cur_dpi as f32) / 96.0;
                    initial_resize = Some((
                        (LOGICAL_W * scale).round() as i32,
                        (LOGICAL_H * scale).round() as i32,
                    ));
                }
            }
            unsafe { SetWindowLongPtrW(hwnd, GWL_USERDATA_IDX, ptr as isize) };
            if let Some((rw, rh)) = initial_resize {
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        rw,
                        rh,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
            }
        }
        return LRESULT(0);
    }

    match msg {
        WM_TIMER => {
            if wparam.0 == TIMER_ANIM_ID {
                let tick_res =
                    unsafe { with_app(hwnd, |app| app.anim.tick(Instant::now())) };
                if let Some((alpha_opt, drop_layered, stop_timer)) = tick_res {
                    if let Some(alpha) = alpha_opt {
                        let _ = unsafe {
                            SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA)
                        };
                    }
                    if drop_layered {
                        clear_layered_style(hwnd);
                    }
                    if stop_timer {
                        let _ = unsafe { KillTimer(Some(hwnd), TIMER_ANIM_ID) };
                    }
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
            if let Some(ht) = unsafe { with_app(hwnd, |app| app.hit_test_nc(pt.x, pt.y)) } {
                LRESULT(ht as isize)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_NCMOUSEMOVE => {
            if let Some(needs_inv) = unsafe { with_app(hwnd, AppWindow::on_mouse_leave) }
                && needs_inv
            {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
            if let Some(needs_inv) =
                unsafe { with_app(hwnd, |app| app.state.apply_wheel_delta(delta)) }
            {
                if needs_inv {
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_PAINT => {
            if wparam.0 != 0 {
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                if unsafe { with_app(hwnd, |app| app.paint_to_hdc(hdc)) }.is_some() {
                    return LRESULT(0);
                }
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            if unsafe { GetWindowLongPtrW(hwnd, GWL_USERDATA_IDX) } == 0 {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let _ = unsafe { with_app(hwnd, |app| app.paint_to_hdc(hdc)) };
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_PRINTCLIENT => {
            let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
            if unsafe { with_app(hwnd, |app| app.paint_to_hdc(hdc)) }.is_some() {
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_SIZE => {
            if (wparam.0 as u32) == SIZE_MINIMIZED {
                stop_and_settle_anim(hwnd);
            }
            if unsafe {
                with_app(hwnd, |app| {
                    app.surface = None;
                })
            }
            .is_some()
            {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if unsafe {
                with_app(hwnd, |app| {
                    if new_dpi >= 96 {
                        app.dpi = new_dpi;
                        app.surface = None;
                    }
                })
            }
            .is_none()
            {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let suggested = lparam.0 as *const RECT;
            if let Some(r) = unsafe { suggested.as_ref() } {
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right.saturating_sub(r.left),
                        r.bottom.saturating_sub(r.top),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let Some((needs_track, needs_inv)) =
                (unsafe { with_app(hwnd, |app| app.on_mouse_move(x, y)) })
            else {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            };
            if needs_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                    let _ = unsafe {
                        with_app(hwnd, |app| {
                            app.tracking_mouse = true;
                        })
                    };
                }
            }
            if needs_inv {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let Some(needs_inv) = (unsafe { with_app(hwnd, AppWindow::on_mouse_leave) }) else {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            };
            if needs_inv {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_client = (lparam.0 & 0xFFFF) as u32 == HTCLIENT;
            if hit_client
                && let Some(is_hovered) =
                    (unsafe { with_app(hwnd, |app| app.state.hovered.is_some()) })
            {
                let cursor_id = if is_hovered { IDC_HAND } else { IDC_ARROW };
                if let Ok(cur) = unsafe { LoadCursorW(None, cursor_id) } {
                    unsafe { SetCursor(Some(cur)) };
                    return LRESULT(1);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let Some((needs_inv, op)) = (unsafe { with_app(hwnd, |app| app.on_click(x, y)) })
            else {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            };
            if needs_inv {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            unsafe { execute_post_op(hwnd, op) };
            LRESULT(0)
        }
        WM_APP_GAME_EXITED => {
            let Some(op) = (unsafe { with_app(hwnd, AppWindow::on_game_exited) }) else {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            };
            unsafe { execute_post_op(hwnd, op) };
            LRESULT(0)
        }
        WM_APP_DL_PROGRESS => {
            let _ = unsafe { with_app(hwnd, AppWindow::on_download_progress) };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_APP_UPDATE_CHECKED => {
            let _ = unsafe { with_app(hwnd, AppWindow::on_update_checked) };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_APP_UPDATE_PROGRESS => {
            let _ = unsafe { with_app(hwnd, AppWindow::on_update_progress) };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_APP_UPDATE_DONE => {
            let should_relaunch_close =
                unsafe { with_app(hwnd, AppWindow::on_update_done) }.unwrap_or(false);
            if should_relaunch_close {
                let _ = unsafe { DestroyWindow(hwnd) };
            } else {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_APP_NV_HEAP_PROBED => {
            let mb_opt = if wparam.0 == 0 {
                None
            } else {
                Some(wparam.0 as u32)
            };
            let notify_toast = lparam.0 != 0;
            let _ = unsafe {
                with_app(hwnd, |app| {
                    app.state.nv_heap_probe_done = true;
                    app.state.nv_shader_heap_mb = mb_opt;
                    if let Some(mb) = mb_opt
                        && mb >= NVIDIA_RECOMMENDED_SHADER_HEAP_MB
                    {
                        app.state.nv_heap_prompt_declined = false;
                        clear_nvidia_heap_prompt_declined(&app.state.root);
                        if notify_toast {
                            app.set_toast(
                                ToastKind::Success,
                                format!("NVIDIA Shader Heap verified at {mb} MB."),
                                format!("تم تأكيد ذاكرة الشيدر لـ NVIDIA على {mb} MB."),
                            );
                        }
                    }
                })
            };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_APP_NV_HEAP_LAUNCH_READY => {
            let verified_mb = if wparam.0 == 0 {
                None
            } else {
                Some(wparam.0 as u32)
            };
            let applied = verified_mb.is_some_and(|mb| mb >= NVIDIA_RECOMMENDED_SHADER_HEAP_MB);
            let next_op = unsafe {
                with_app(hwnd, |app| {
                    app.state.nv_heap_launch_pending = false;
                    app.state.nv_heap_probe_done = true;
                    app.state.nv_shader_heap_mb = verified_mb;
                    if applied {
                        app.state.nv_heap_prompt_declined = false;
                        clear_nvidia_heap_prompt_declined(&app.state.root);
                        app.set_toast(
                            ToastKind::Success,
                            format!(
                                "NVIDIA Shader Heap set to {} MB — launching...",
                                verified_mb.unwrap_or(NVIDIA_RECOMMENDED_SHADER_HEAP_MB)
                            ),
                            format!(
                                "تم رفع ذاكرة الشيدر لـ NVIDIA إلى {} MB — جارٍ التشغيل...",
                                verified_mb.unwrap_or(NVIDIA_RECOMMENDED_SHADER_HEAP_MB)
                            ),
                        );
                    } else {
                        app.state.nv_heap_prompt_declined = true;
                        app.set_toast(
                            ToastKind::Warning,
                            "NVIDIA profile did not verify at 2048 MB — launching with safe fallback.",
                            "لم يتم تأكيد 2048 MB بعد — جارٍ التشغيل مع الحماية التلقائية.",
                        );
                    }
                    app.launch_game()
                })
            };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            if let Some(op) = next_op
                && !matches!(op, PostWindowOp::PromptNvidiaHeapAndLaunch)
            {
                unsafe { execute_post_op(hwnd, op) };
            }
            LRESULT(0)
        }
        WM_APP_TDR_PROBED => {
            let requested_enable = wparam.0 != 0;
            let _ = unsafe {
                with_app(hwnd, |app| {
                    app.state.tdr = probe_tdr_status();
                    if requested_enable && app.state.tdr.is_protected() {
                        app.set_toast(
                            ToastKind::Success,
                            "Windows TDR Guard set to 10s — reboot Windows to apply.",
                            "تم ضبط حماية Windows TDR على 10 ثوانٍ — أعد تشغيل ويندوز للتفعيل.",
                        );
                    } else if !requested_enable
                        && app.state.tdr.probe_ok
                        && !app.state.tdr.is_protected()
                    {
                        app.set_toast(
                            ToastKind::Success,
                            "Windows TDR restored to default (2s) — reboot Windows to apply.",
                            "تمت استعادة Windows TDR للافتراضي (2 ث) — أعد تشغيل ويندوز للتفعيل.",
                        );
                    } else {
                        app.set_toast(
                            ToastKind::Error,
                            "Windows TDR registry update did not take effect — check permissions.",
                            "لم يتم تطبيق تحديث سجل Windows TDR — تحقق من صلاحيات المسؤول.",
                        );
                    }
                })
            };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_APP_CACHE_STATS => {
            let msg_gen = wparam.0;
            let _ = unsafe {
                with_app(hwnd, |app| {
                    if msg_gen == app.cache_scan_gen.load(Ordering::SeqCst) {
                        app.state.cache_stats = *app
                            .cache_stats_shared
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        app.state.health.nvidia_dxcache = *app
                            .nv_dxcache_shared
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                    }
                })
            };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_APP_NV_DXCACHE_REPAIRED => {
            let _ = unsafe {
                with_app(hwnd, |app| {
                    app.state.dxcache_repairing = false;
                    let rep_opt = app
                        .dxcache_repair_result
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    app.cache_scan_gen.fetch_add(1, Ordering::SeqCst);
                    app.trigger_async_cache_scan();
                    if let Some(rep) = rep_opt {
                        if rep.skipped_engine_running {
                            app.set_toast(
                                ToastKind::Warning,
                                "Close LivingPrism Engine before repairing NVIDIA DXCache.",
                                "أغلق محرك LivingPrism قبل إصلاح كاش NVIDIA DXCache.",
                            );
                        } else if rep.skipped_unsafe_dir {
                            app.set_toast(
                                ToastKind::Warning,
                                "Skipped NVIDIA DXCache repair on unsafe symlink/reparse directory.",
                                "تم تخطي إصلاح كاش NVIDIA DXCache بسبب رابط نظام غير آمن.",
                            );
                        } else if rep.changed() {
                            let rot_n = rep.rotated_files.len();
                            let prn_n = rep.pruned_old_files.len();
                            let rot_sz = format_gb_short(rep.rotated_bytes);
                            let prn_sz = format_gb_short(rep.pruned_old_bytes);
                            app.set_toast(
                                ToastKind::Success,
                                format!(
                                    "NVIDIA DXCache repaired: rotated {rot_n} oversized file(s) ({rot_sz} -> .old), pruned {prn_n} expired .old ({prn_sz})."
                                ),
                                format!(
                                    "تم إصلاح NVIDIA DXCache: تدوير {rot_n} ملف متضخم ({rot_sz} -> .old) وحذف {prn_n} ملف .old قديم ({prn_sz})."
                                ),
                            );
                        } else if rep.failed_files > 0 {
                            app.set_toast(
                                ToastKind::Warning,
                                "NVIDIA DXCache file is currently in use by driver — close games and retry.",
                                "ملف NVIDIA DXCache قيد الاستخدام من التعريف — أغلق الألعاب وحاول مجدداً.",
                            );
                        } else {
                            let cap_gb = rep.threshold_bytes / (1024 * 1024 * 1024);
                            app.set_toast(
                                ToastKind::Success,
                                format!(
                                    "NVIDIA DXCache is healthy (within {cap_gb} GB cap) — nothing to rotate."
                                ),
                                format!(
                                    "كاش NVIDIA DXCache سليم (ضمن حد {cap_gb} GB) — لا يوجد ما يحتاج تدوير."
                                ),
                            );
                        }
                    }
                })
            };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_APP_CACHE_PRUNED => {
            let _ = unsafe {
                with_app(hwnd, |app| {
                    app.state.cache_pruning = false;
                    let res = app
                        .cache_prune_result
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    if let Some(outcome) = res {
                        match outcome {
                            Ok(rep) => {
                                // Invalidate any older in-flight pre-prune WM_APP_CACHE_STATS
                                // before recording post-prune sizes and queuing a fresh rescan.
                                app.cache_scan_gen.fetch_add(1, Ordering::SeqCst);
                                app.state.cache_stats.total_bytes = rep.after_bytes;
                                app.state.cache_stats.protected_bytes = rep.protected_bytes;
                                app.trigger_async_cache_scan();
                                if rep.deleted_files == 0 {
                                    app.set_toast(
                                        ToastKind::Success,
                                        format!(
                                            "Shader cache ({}) is already within cap.",
                                            format_gb_short(rep.after_bytes)
                                        ),
                                        format!(
                                            "كاش الشيدرز ({}) ضمن الحد المسموح بالفعل.",
                                            format_gb_short(rep.after_bytes)
                                        ),
                                    );
                                } else {
                                    app.set_toast(
                                        ToastKind::Success,
                                        format!(
                                            "Pruned {} old cache file(s), freed {} (now {}).",
                                            rep.deleted_files,
                                            format_gb_short(rep.freed_bytes),
                                            format_gb_short(rep.after_bytes)
                                        ),
                                        format!(
                                            "تم حذف {} ملف كاش قديم وتوفير {} (الحجم الآن {}).",
                                            rep.deleted_files,
                                            format_gb_short(rep.freed_bytes),
                                            format_gb_short(rep.after_bytes)
                                        ),
                                    );
                                }
                            }
                            Err(e) => {
                                app.set_toast(
                                    ToastKind::Error,
                                    e.clone(),
                                    format!("تعذّر تنظيف كاش الشيدرز: {e}"),
                                );
                            }
                        }
                    }
                })
            };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_CLOSE => {
            let blocked = unsafe {
                with_app(hwnd, |app| {
                    if !app.request_update_cancel_if_not_committing() {
                        true
                    } else {
                        app.dl_cancel.store(true, Ordering::Release);
                        app.update_check_cancel.store(true, Ordering::Release);
                        false
                    }
                })
            }
            .unwrap_or(false);
            if blocked {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                return LRESULT(0);
            }
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            let had_timer = unsafe {
                with_app(hwnd, |app| {
                    app.dl_cancel.store(true, Ordering::Release);
                    app.update_check_cancel.store(true, Ordering::Release);
                    app.update_apply_cancel.store(true, Ordering::SeqCst);
                    *app.live_hwnd.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    let t = app.anim.timer_active;
                    app.anim.timer_active = false;
                    t
                })
            }
            .unwrap_or(false);
            if had_timer {
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_ANIM_ID) };
            }
            unsafe {
                SetWindowLongPtrW(hwnd, GWL_USERDATA_IDX, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            unsafe { SetWindowLongPtrW(hwnd, GWL_USERDATA_IDX, 0) };
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Format the Mods-tab `ArabicVice` pack badge and whether it represents a missing-pack warning.
/// When `ArabicVice` is installed (`ArabicVice.dll` / `.disabled` + `ArabicVice.ini`) but
/// `arabic_pack.bin` is absent, surfaces an explicit bilingual warning so players never think
/// in-game Arabic localization is active when the pack file is missing.
fn arabic_vice_pack_badge(addons: &AddonsStatus, is_ar: bool) -> (String, bool) {
    if addons.arabic_vice_installed && !addons.arabic_pack.present {
        let msg = if is_ar {
            "حزمة التعريب (arabic_pack.bin) غير موجودة".to_string()
        } else {
            "Arabic pack missing (arabic_pack.bin)".to_string()
        };
        (msg, true)
    } else {
        (addons.arabic_pack.badge(is_ar), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r2_p1_1_cache_pruning_gates_play_uninstall_and_cache_controls() {
        let tmp = std::env::temp_dir().join(format!(
            "livingprism_ui_prune_gate_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("runtime")).unwrap();
        let mut st = UiState::load_read_only_with_options(tmp.clone(), Lang::En, ActiveTab::Play, false);
        st.health.has_engine = true;
        st.health.game_dir_valid = true;
        st.game_running = false;
        st.cache_pruning = false;

        let play_enabled = |s: &UiState| {
            s.hit_boxes()
                .into_iter()
                .find(|b| b.id == ControlId::BtnPlay)
                .map(|b| b.enabled)
                .unwrap_or(false)
        };
        assert!(play_enabled(&st), "BtnPlay must be enabled when idle and ready");
        st.cache_pruning = true;
        assert!(!play_enabled(&st), "BtnPlay must be disabled while cache_pruning is active");

        st.active_tab = ActiveTab::Runtime;
        st.specs.gpu.vendor = GpuVendor::Amd;
        let find_enabled = |s: &UiState, id: ControlId| {
            s.hit_boxes()
                .into_iter()
                .find(|b| b.id == id)
                .map(|b| b.enabled)
                .unwrap_or(false)
        };
        assert!(!find_enabled(&st, ControlId::BtnUninstall), "BtnUninstall must be disabled while cache_pruning");
        assert!(!find_enabled(&st, ControlId::BtnImportAmdnr), "BtnImportAmdnr must be disabled while cache_pruning");
        assert!(!find_enabled(&st, ControlId::BtnCacheCapOff));
        assert!(!find_enabled(&st, ControlId::BtnCacheCap10));
        assert!(!find_enabled(&st, ControlId::BtnPruneCacheNow));

        st.cache_pruning = false;
        assert!(find_enabled(&st, ControlId::BtnUninstall), "BtnUninstall must re-enable once pruning finishes");
        assert!(find_enabled(&st, ControlId::BtnImportAmdnr), "BtnImportAmdnr must re-enable once pruning finishes");
        assert!(find_enabled(&st, ControlId::BtnCacheCap10));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn p2_4_nv_heap_launch_pending_gates_play_heap_buttons_and_uninstall() {
        let tmp = std::env::temp_dir().join(format!(
            "livingprism_ui_nv_pending_gate_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("runtime")).unwrap();
        let mut st =
            UiState::load_read_only_with_options(tmp.clone(), Lang::En, ActiveTab::Play, false);
        st.specs.gpu.vendor = GpuVendor::Nvidia;
        st.health.has_engine = true;
        st.health.has_agility_sdk = true;
        st.health.has_fsr_runtime = true;
        st.health.has_dlss_runtime = true;
        st.health.has_dlss_complete = true;
        st.health.game_dir_valid = true;
        st.nv_shader_heap_mb = Some(512);
        st.game_running = false;
        st.cache_pruning = false;
        st.nv_heap_launch_pending = false;

        let find_enabled = |s: &UiState, id: ControlId| {
            s.hit_boxes()
                .into_iter()
                .find(|b| b.id == id)
                .map(|b| b.enabled)
                .unwrap_or(false)
        };

        assert!(find_enabled(&st, ControlId::BtnPlay));
        assert!(find_enabled(&st, ControlId::BtnFixNvidiaHeap));
        assert!(find_enabled(&st, ControlId::BtnProfileSeriesX));
        assert!(find_enabled(&st, ControlId::BtnProfileSeriesS));

        st.nv_heap_launch_pending = true;
        assert!(!find_enabled(&st, ControlId::BtnPlay), "BtnPlay must be disabled while nv_heap_launch_pending");
        assert!(!find_enabled(&st, ControlId::BtnFixNvidiaHeap), "BtnFixNvidiaHeap must be disabled while pending");
        assert!(!find_enabled(&st, ControlId::BtnProfileSeriesX));
        assert!(!find_enabled(&st, ControlId::BtnProfileSeriesS));

        st.active_tab = ActiveTab::Runtime;
        assert!(!find_enabled(&st, ControlId::BtnNvidiaHeap2048), "BtnNvidiaHeap2048 must be disabled while pending");
        assert!(!find_enabled(&st, ControlId::BtnUninstall), "BtnUninstall must be disabled while pending");

        st.nv_heap_launch_pending = false;
        assert!(find_enabled(&st, ControlId::BtnNvidiaHeap2048));
        assert!(find_enabled(&st, ControlId::BtnUninstall));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn updater_buttons_enforce_mutual_exclusion_with_game_and_runtime_downloads() {
        let tmp = std::env::temp_dir().join(format!(
            "livingprism_ui_updater_gate_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("runtime")).unwrap();
        let mut st =
            UiState::load_read_only_with_options(tmp.clone(), Lang::En, ActiveTab::Play, false);
        st.health.has_engine = true;
        st.health.game_dir_valid = true;

        let rel = ReleaseInfo {
            tag_name: "v1.0.0-beta.9".to_string(),
            prerelease: true,
            html_url: "https://github.com/LivingPrism/LivingPrism/releases/tag/v1.0.0-beta.9"
                .to_string(),
            summary: "Performance & stability fixes".to_string(),
            zip_asset_name: "LivingPrism-v1.0.0-beta.9-win64.zip".to_string(),
            zip_download_url: "https://github.com/LivingPrism/LivingPrism/releases/download/v1.0.0-beta.9/LivingPrism-v1.0.0-beta.9-win64.zip".to_string(),
            zip_size: 22 * 1024 * 1024,
            sha256sums_url: "https://github.com/LivingPrism/LivingPrism/releases/download/v1.0.0-beta.9/SHA256SUMS.txt".to_string(),
        };
        st.update = UpdateUiState::Available(Box::new(rel.clone()));

        let find_enabled = |s: &UiState, id: ControlId| {
            s.hit_boxes()
                .into_iter()
                .find(|b| b.id == id)
                .map(|b| b.enabled)
                .unwrap_or(false)
        };

        // Idle: Update Now & Release Notes both enabled on Play tab and Runtime tab.
        assert!(find_enabled(&st, ControlId::BtnUpdateNow));
        assert!(find_enabled(&st, ControlId::BtnUpdateReleaseNotes));
        assert!(find_enabled(&st, ControlId::BtnCheckUpdates));

        // While game is running: Update Now MUST be disabled, Release Notes stays enabled.
        st.game_running = true;
        assert!(!find_enabled(&st, ControlId::BtnUpdateNow));
        assert!(find_enabled(&st, ControlId::BtnUpdateReleaseNotes));
        st.game_running = false;

        // While Setup Runtimes is active: Update Now MUST be disabled.
        st.download = DownloadState::Running {
            stage_en: "Downloading...".to_string(),
            stage_ar: "جارٍ التنزيل...".to_string(),
            downloaded_bytes: 1024,
            total_bytes: Some(4096),
        };
        assert!(!find_enabled(&st, ControlId::BtnUpdateNow));
        st.download = DownloadState::Idle;
        assert!(find_enabled(&st, ControlId::BtnUpdateNow));

        // While Updating is active: Play, Check Updates, Setup Runtimes, Uninstall, and Mods controls MUST be disabled!
        st.addons.living_vice = AddonState::Enabled;
        st.addons.arabic_vice_installed = true;
        st.addons.arabic_vice_enabled = true;
        st.active_tab = ActiveTab::Mods;
        assert!(find_enabled(&st, ControlId::BtnToggleLivingVice));
        assert!(find_enabled(&st, ControlId::BtnCycleFont));
        assert!(find_enabled(&st, ControlId::BtnToggleArabicVice));

        // While nv_heap_probe_count > 0 (including overlapping probes): Update Now MUST be disabled!
        st.active_tab = ActiveTab::Play;
        let g1 = NvHeapBusyGuard::acquire(Arc::clone(&st.nv_heap_probe_count));
        let g2 = NvHeapBusyGuard::acquire(Arc::clone(&st.nv_heap_probe_count));
        assert!(!find_enabled(&st, ControlId::BtnUpdateNow));
        drop(g1);
        assert!(
            !find_enabled(&st, ControlId::BtnUpdateNow),
            "Update Now must stay disabled until all overlapping NvHeapBusyGuards drop"
        );
        drop(g2);
        assert!(find_enabled(&st, ControlId::BtnUpdateNow));
        st.nv_heap_probe_count.store(1, Ordering::Release);
        assert!(!find_enabled(&st, ControlId::BtnUpdateNow));
        st.nv_heap_probe_count.store(0, Ordering::Release);
        assert!(find_enabled(&st, ControlId::BtnUpdateNow));

        st.update = UpdateUiState::Updating {
            release: Box::new(rel),
            stage_en: "Downloading v1.0.0-beta.9...".to_string(),
            stage_ar: "جارٍ تنزيل v1.0.0-beta.9...".to_string(),
            downloaded_bytes: 512,
            total_bytes: Some(1024),
        };
        assert!(!find_enabled(&st, ControlId::BtnPlay));
        assert!(!find_enabled(&st, ControlId::BtnCheckUpdates));
        assert!(find_enabled(&st, ControlId::BtnCancelUpdate));

        // While update_committing is active: BtnCancelUpdate MUST be disabled on Play & Runtime tabs!
        st.update_committing.store(true, Ordering::Release);
        assert!(!find_enabled(&st, ControlId::BtnCancelUpdate));
        st.active_tab = ActiveTab::Runtime;
        assert!(!find_enabled(&st, ControlId::BtnCancelUpdate));
        st.update_committing.store(false, Ordering::Release);
        assert!(!find_enabled(&st, ControlId::BtnUninstall));
        assert!(!find_enabled(&st, ControlId::BtnDownloadAgilitySdk));
        assert!(!find_enabled(&st, ControlId::BtnDownloadFsr));
        assert!(find_enabled(&st, ControlId::BtnCancelUpdate));

        // Mods tab controls MUST be disabled while Updating!
        st.active_tab = ActiveTab::Mods;
        assert!(!find_enabled(&st, ControlId::BtnToggleLivingVice));
        assert!(!find_enabled(&st, ControlId::BtnCycleFont));
        assert!(!find_enabled(&st, ControlId::BtnToggleArabicVice));

        // Dedicated MB/% formatter produces clean non-truncated metrics.
        assert_eq!(
            format_update_progress_metrics(12 * 1024 * 1024, Some(24 * 1024 * 1024)),
            "12.0 / 24.0 MB · 50%"
        );
        assert_eq!(format_update_progress_metrics(3, Some(6)), "50%");
        assert_eq!(format_update_progress_metrics(0, None), "");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn arabic_lang_toggle_toast_and_missing_pack_warning_badge() {
        let tmp = std::env::temp_dir().join(format!(
            "livingprism_ui_arabic_hints_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("runtime")).unwrap();
        let mut st =
            UiState::load_read_only_with_options(tmp.clone(), Lang::En, ActiveTab::Mods, false);

        // 1. ArabicVice installed & OFF -> switching UI to Arabic shows informative Arabic toast
        //    WITHOUT silently auto-enabling ArabicVice.
        st.addons.arabic_vice_installed = true;
        st.addons.arabic_vice_enabled = false;
        st.addons.arabic_pack.present = false;
        st.toggle_lang_with_hint();
        assert_eq!(st.lang, Lang::Ar);
        assert!(
            !st.addons.arabic_vice_enabled,
            "BtnLang must NEVER silently auto-enable ArabicVice"
        );
        let toast = st
            .toast
            .as_ref()
            .expect("switching to Arabic while ArabicVice is OFF must show hint toast");
        assert_eq!(toast.kind, ToastKind::Warning);
        assert_eq!(
            toast.text,
            "تم تحويل واجهة اللانشر للعربية — لتعريب اللعبة نفسها فعّل ArabicVice من تبويب (المودات والإضافات)."
        );

        // Switching back to English clears toast cleanly.
        st.toggle_lang_with_hint();
        assert_eq!(st.lang, Lang::En);
        assert!(st.toast.is_none());

        // 2. When ArabicVice is already enabled, switching to Arabic shows no redundant warning toast.
        st.addons.arabic_vice_enabled = true;
        st.toggle_lang_with_hint();
        assert_eq!(st.lang, Lang::Ar);
        assert!(st.toast.is_none());
        st.toggle_lang_with_hint();
        assert_eq!(st.lang, Lang::En);

        // 3. When ArabicVice is NOT installed, switching to Arabic shows no toast.
        st.addons.arabic_vice_installed = false;
        st.addons.arabic_vice_enabled = false;
        st.toggle_lang_with_hint();
        assert_eq!(st.lang, Lang::Ar);
        assert!(st.toast.is_none());

        // 4. Mods tab badge warns explicitly when ArabicVice is installed without arabic_pack.bin.
        st.addons.arabic_vice_installed = true;
        st.addons.arabic_pack.present = false;
        let (en_msg, en_warn) = arabic_vice_pack_badge(&st.addons, false);
        let (ar_msg, ar_warn) = arabic_vice_pack_badge(&st.addons, true);
        assert!(en_warn);
        assert!(ar_warn);
        assert_eq!(en_msg, "Arabic pack missing (arabic_pack.bin)");
        assert_eq!(ar_msg, "حزمة التعريب (arabic_pack.bin) غير موجودة");

        // When arabic_pack.bin IS present, normal AVPK badge is returned without warning.
        st.addons.arabic_pack.present = true;
        st.addons.arabic_pack.version = 2;
        st.addons.arabic_pack.label_count = 123_456;
        let (ok_en, ok_warn_en) = arabic_vice_pack_badge(&st.addons, false);
        let (ok_ar, ok_warn_ar) = arabic_vice_pack_badge(&st.addons, true);
        assert!(!ok_warn_en);
        assert!(!ok_warn_ar);
        assert!(ok_en.contains("AVPK v2"));
        assert!(ok_ar.contains("AVPK v2"));

        // When ArabicVice is not installed at all, neutral "Not Installed" badge without warning.
        st.addons.arabic_vice_installed = false;
        st.addons.arabic_pack.present = false;
        let (ni_en, ni_warn) = arabic_vice_pack_badge(&st.addons, false);
        assert!(!ni_warn);
        assert_eq!(ni_en, "Not Installed");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn nvidia_dxcache_repair_button_is_nvidia_only_and_pagefile_advisory_is_non_blocking() {
        let tmp = std::env::temp_dir().join(format!(
            "livingprism_ui_nv_dxcache_pf_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("runtime")).unwrap();
        let mut st =
            UiState::load_read_only_with_options(tmp.clone(), Lang::En, ActiveTab::Runtime, false);
        st.health.has_engine = true;
        st.health.game_dir_valid = true;

        let find_box = |s: &UiState, id: ControlId| {
            s.hit_boxes().into_iter().find(|b| b.id == id)
        };

        // 1. AMD & Intel MUST NOT expose BtnRepairNvidiaDxCache at all.
        for vendor in [GpuVendor::Amd, GpuVendor::Intel, GpuVendor::Other(0)] {
            st.specs.gpu.vendor = vendor;
            assert!(
                find_box(&st, ControlId::BtnRepairNvidiaDxCache).is_none(),
                "BtnRepairNvidiaDxCache must not appear on {vendor:?}"
            );
        }

        // 2. NVIDIA exposes BtnRepairNvidiaDxCache and enforces mutual exclusion while repairing.
        st.specs.gpu.vendor = GpuVendor::Nvidia;
        assert!(
            find_box(&st, ControlId::BtnRepairNvidiaDxCache)
                .is_some_and(|b| b.enabled),
            "BtnRepairNvidiaDxCache must be present & enabled on NVIDIA when idle"
        );
        st.dxcache_repairing = true;
        assert!(
            find_box(&st, ControlId::BtnRepairNvidiaDxCache)
                .is_some_and(|b| !b.enabled),
            "BtnRepairNvidiaDxCache must disable while dxcache_repairing"
        );
        assert!(
            find_box(&st, ControlId::BtnUninstall).is_some_and(|b| !b.enabled),
            "BtnUninstall must disable while dxcache_repairing"
        );
        st.active_tab = ActiveTab::Play;
        assert!(
            find_box(&st, ControlId::BtnPlay).is_some_and(|b| !b.enabled),
            "BtnPlay must disable while dxcache_repairing"
        );
        st.dxcache_repairing = false;

        // 3. Low virtual memory commit (< 26 GiB + VRAM) is strictly non-blocking for BtnPlay.
        st.specs.gpu.vram_mb = 16_384;
        st.mem_commit = crate::hardware::evaluate_memory_commit(
            16 * 1024 * 1024 * 1024,
            32 * 1024 * 1024 * 1024,
        );
        assert!(st.mem_commit.pagefile_preflight_advisory(st.specs.gpu.vram_mb).is_some());
        assert!(
            find_box(&st, ControlId::BtnPlay).is_some_and(|b| b.enabled),
            "Pagefile preflight advisory must remain strictly non-blocking for BtnPlay"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn luxury_ui_crash_triage_banner_and_runtime_journal_controls() {
        let tmp = std::env::temp_dir().join(format!(
            "livingprism_ui_triage_journal_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("runtime")).unwrap();
        std::fs::create_dir_all(tmp.join("logs")).unwrap();
        std::fs::write(
            tmp.join("logs").join("play.log"),
            "2026-12-16T15:24:33.000000Z ERROR larp_gpu::host: DXGI_ERROR_DEVICE_REMOVED (0x887A0005)\n",
        )
        .unwrap();

        let mut st =
            UiState::load_read_only_with_options(tmp.clone(), Lang::En, ActiveTab::Play, false);
        assert!(st.last_triage.is_incident());
        assert_eq!(st.last_triage.severity, CrashSeverity::Critical);
        assert!(!st.recent_log.entries.is_empty());

        let has_btn = |s: &UiState, id: ControlId| {
            s.hit_boxes().into_iter().any(|b| b.id == id && b.enabled)
        };
        assert!(has_btn(&st, ControlId::BtnOpenCrashReport));
        assert!(has_btn(&st, ControlId::BtnDismissCrashBanner));

        // Dismissing hides crash banner action buttons cleanly.
        st.crash_banner_dismissed = true;
        assert!(!has_btn(&st, ControlId::BtnOpenCrashReport));
        assert!(!has_btn(&st, ControlId::BtnDismissCrashBanner));

        // Runtime tab exposes Export ZIP, Copy Summary & Open Logs journal actions + summary contains key diagnostics.
        st.active_tab = ActiveTab::Runtime;
        assert!(has_btn(&st, ControlId::BtnExportSupportZip));
        assert!(has_btn(&st, ControlId::BtnCopyDiagSummary));
        assert!(has_btn(&st, ControlId::BtnJournalOpenLogs));
        let summary = st.format_diagnostic_summary();
        assert!(summary.contains("LivingPrism Launcher"));
        assert!(summary.contains("GPU TDR"));
        assert!(summary.contains("play.log"));

        // Graphics tab exposes the 3 above-console visual enhancement steppers in both EN & AR.
        st.active_tab = ActiveTab::Graphics;
        for lang in [Lang::En, Lang::Ar] {
            st.lang = lang;
            for id in GraphicsSettingId::ENHANCEMENTS {
                assert!(
                    has_btn(&st, ControlId::GfxStepPrev(id)),
                    "missing GfxStepPrev({id:?}) in {lang:?}"
                );
                assert!(
                    has_btn(&st, ControlId::GfxStepNext(id)),
                    "missing GfxStepNext({id:?}) in {lang:?}"
                );
            }
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn p2_5_format_diagnostic_summary_redacts_user_paths_and_current_username() {
        let tmp = std::env::temp_dir().join(format!(
            "livingprism_ui_diag_redact_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("runtime")).unwrap();
        std::fs::create_dir_all(tmp.join("logs")).unwrap();

        let cur_user = std::env::var("USERNAME").unwrap_or_default();
        let cur_user_trimmed = cur_user.trim();
        let mut play_log = String::from(
            "2026-12-16T15:24:33.000000Z  INFO larp_gpu::host: opened C:\\Users\\Alice\\AppData\\Local\\LivingPrism\\logs\\play.log\n",
        );
        if !cur_user_trimmed.is_empty() {
            play_log.push_str(&format!(
                "2026-12-16T15:24:34.000000Z  INFO larp_gpu::host: profile C:\\Users\\{cur_user_trimmed}\\Documents\\save.dat\n"
            ));
            play_log.push_str(&format!(
                "2026-12-16T15:24:35.000000Z  INFO larp_gpu::host: account user={cur_user_trimmed}\n"
            ));
        }
        std::fs::write(tmp.join("logs").join("play.log"), &play_log).unwrap();

        let mut st =
            UiState::load_read_only_with_options(tmp.clone(), Lang::En, ActiveTab::Runtime, false);
        st.specs.gpu.name = "Test Radeon GPU".to_string();
        st.specs.gpu.driver_version = "32.0.1.0".to_string();
        st.specs.cpu.brand = "Test Ryzen CPU".to_string();

        let summary = st.format_diagnostic_summary();
        assert!(
            summary.contains(r"C:\Users\<USER>\AppData\Local\LivingPrism\logs\play.log"),
            "C:\\Users\\Alice\\... must be redacted to C:\\Users\\<USER>\\...: {summary}"
        );
        assert!(
            !summary.contains("Alice"),
            "username 'Alice' must never remain unredacted in diagnostic summary: {summary}"
        );

        let low_user = cur_user_trimmed.to_ascii_lowercase();
        let is_system_or_placeholder = matches!(
            low_user.as_str(),
            "public" | "default" | "default user" | "all users" | "<user>" | "user"
        );
        if !cur_user_trimmed.is_empty() && !is_system_or_placeholder {
            assert!(
                summary.contains(r"C:\Users\<USER>\Documents\save.dat"),
                "current user profile path must be redacted to C:\\Users\\<USER>\\...: {summary}"
            );
            assert!(
                !summary
                    .to_ascii_lowercase()
                    .contains(&format!(r"\users\{low_user}\")),
                "current USERNAME profile path leaked into diagnostic summary: {summary}"
            );
            if cur_user_trimmed.len() >= 3 {
                assert!(
                    summary.contains("user=<USER>"),
                    "current USERNAME token must be redacted to <USER>: {summary}"
                );
                assert!(
                    !summary.to_ascii_lowercase().contains(&low_user),
                    "current USERNAME {cur_user_trimmed:?} leaked into diagnostic summary: {summary}"
                );
            }
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
