//! Windows system preflight diagnostics, GPU TDR Guard (`HKLM\...\GraphicsDrivers`),
//! single-instance GUI mutex, and engine duplicate-launch guard for `LivingPrism v2.4.0`.
//!
//! SAFETY GUARANTEES:
//! - Registry probing is strictly READ-ONLY (`KEY_READ`); the registry is NEVER mutated
//!   unless the user explicitly clicks the elevated UAC toggle button.
//! - Elevated PowerShell invocations resolve `<System32>\WindowsPowerShell\v1.0\powershell.exe`
//!   strictly via `GetSystemDirectoryW` and reject symlink/reparse targets (CWE-427).
//! - Named Win32 mutexes are created with `bInitialOwner = false` so the OS automatically
//!   releases the object upon `CloseHandle` or process termination (zero stale locks,
//!   safe to transfer across threads).

use std::ffi::OsString;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, GlobalFree, HANDLE, HGLOBAL,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_QWORD, REG_VALUE_TYPE, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemDirectoryW};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, IsWindowVisible, SW_HIDE, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::runner::ElevatedProcessHandle;
use crate::uninstall::is_link_reparse_point;

/// Registry subkey under `HKLM` controlling Windows WDDM GPU Timeout Detection and Recovery (TDR).
pub const TDR_REG_SUBKEY: &str = r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers";
/// Recommended shader-compilation-safe TDR timeout in seconds.
pub const TDR_PROTECTED_DELAY_SECS: u32 = 10;
/// Windows default `TdrDelay` when unset.
pub const TDR_DEFAULT_DELAY_SECS: u32 = 2;
/// Windows default `TdrDdiDelay` when unset.
pub const TDR_DEFAULT_DDI_DELAY_SECS: u32 = 5;

/// Named Win32 mutex guarding against duplicate interactive LivingPrism GUI windows.
/// Headless CLI modes (`--check`, `--unpack-only`, `--snapshot-*`, etc.) NEVER acquire this.
pub const LAUNCHER_GUI_MUTEX_NAME: &str = r"Local\LivingPrism_Launcher_SingleInstance";

/// Named Win32 mutex guarding against double-launching two `LivingPrismEngine.exe` instances.
pub const ENGINE_LAUNCH_MUTEX_NAME: &str = r"Local\LivingPrism_Engine_Launch_Guard";

/// HRESULT encoding of Win32 `ERROR_CANCELLED` (`1223`) returned when user declines UAC.
pub const HRESULT_ERROR_CANCELLED: u32 = 0x8007_04C7;
/// HRESULT encoding of Win32 `ERROR_ACCESS_DENIED` (`5`).
pub const HRESULT_ERROR_ACCESS_DENIED: u32 = 0x8007_0005;

/// Outcome of an elevated UAC helper launch (`ShellExecuteExW("runas")`).
pub enum ElevatedLaunchOutcome {
    Started(Option<ElevatedProcessHandle>),
    UserCancelled,
}

/// Returns `true` strictly when a Win32 error represents user UAC cancellation (`ERROR_CANCELLED` = 1223).
pub fn is_uac_cancelled_error(err: &windows::core::Error) -> bool {
    (err.code().0 as u32) == HRESULT_ERROR_CANCELLED
}

/// Resolve the exact Windows system PowerShell binary `<System32>\WindowsPowerShell\v1.0\powershell.exe`
/// via `GetSystemDirectoryW` (eliminating CWE-427 PATH/CWD binary hijacking) and verify it is a
/// regular non-reparse file. Returns `(powershell_exe, system32_dir)`.
pub fn resolve_system_powershell_exe() -> Result<(PathBuf, PathBuf), String> {
    let mut buf = vec![0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if len == 0 {
        return Err("GetSystemDirectoryW failed locating System32".to_string());
    }
    let wide = if len >= buf.len() {
        let mut big = vec![0u16; len + 1];
        let len2 = unsafe { GetSystemDirectoryW(Some(&mut big)) } as usize;
        if len2 == 0 || len2 >= big.len() {
            return Err("GetSystemDirectoryW failed on resized buffer".to_string());
        }
        big[..len2].to_vec()
    } else {
        buf[..len].to_vec()
    };
    let sys32 = PathBuf::from(OsString::from_wide(&wide));
    if !sys32.is_dir() || is_link_reparse_point(&sys32) {
        return Err(format!(
            "Refusing invalid or reparse System32 directory: {}",
            sys32.display()
        ));
    }
    let ps_exe = sys32
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    if !ps_exe.is_file() || is_link_reparse_point(&ps_exe) {
        return Err(format!(
            "System PowerShell binary missing or unsafe reparse point: {}",
            ps_exe.display()
        ));
    }
    Ok((ps_exe, sys32))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TdrProtectionState {
    /// Registry probe failed — state cannot be verified (never misrepresented as Default).
    Unknown,
    /// Windows default (`2s` `TdrDelay`).
    Default,
    /// Protected (`>= 10s` `TdrDelay`).
    Protected,
    /// Explicit non-default value between `1..10` seconds (excluding `2s`).
    Custom(u32),
    /// TDR explicitly disabled (`TdrLevel = 0`).
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TdrStatus {
    pub tdr_delay: Option<u32>,
    pub tdr_ddi_delay: Option<u32>,
    pub tdr_level: Option<u32>,
    pub probe_ok: bool,
}

impl TdrStatus {
    pub fn effective_delay_secs(&self) -> u32 {
        self.tdr_delay.unwrap_or(TDR_DEFAULT_DELAY_SECS)
    }

    pub fn effective_ddi_delay_secs(&self) -> u32 {
        self.tdr_ddi_delay.unwrap_or(TDR_DEFAULT_DDI_DELAY_SECS)
    }

    pub fn state(&self) -> TdrProtectionState {
        if !self.probe_ok {
            return TdrProtectionState::Unknown;
        }
        if self.tdr_level == Some(0) {
            return TdrProtectionState::Disabled;
        }
        let delay = self.effective_delay_secs();
        if delay >= TDR_PROTECTED_DELAY_SECS {
            TdrProtectionState::Protected
        } else if self.tdr_delay.is_none() || delay == TDR_DEFAULT_DELAY_SECS {
            TdrProtectionState::Default
        } else {
            TdrProtectionState::Custom(delay)
        }
    }

    pub fn is_protected(&self) -> bool {
        matches!(
            self.state(),
            TdrProtectionState::Protected | TdrProtectionState::Disabled
        )
    }

    /// Returns `false` when TDR is explicitly disabled (`TdrLevel=0`, which this tool never mutates)
    /// or when the registry probe failed (`Unknown`).
    pub fn can_toggle(&self) -> bool {
        !matches!(
            self.state(),
            TdrProtectionState::Disabled | TdrProtectionState::Unknown
        )
    }

    /// Concise bilingual status pill (`2s (Default)`, `10s (Protected)`, `Unknown`, etc.).
    pub fn status_pill(&self, is_ar: bool) -> String {
        match self.state() {
            TdrProtectionState::Unknown => {
                if is_ar {
                    "غير معروف (تعذّر الفحص)".to_string()
                } else {
                    "Unknown (Probe Failed)".to_string()
                }
            }
            TdrProtectionState::Default => {
                if is_ar {
                    "2 ث (افتراضي)".to_string()
                } else {
                    "2s (Default)".to_string()
                }
            }
            TdrProtectionState::Protected => {
                let s = self.effective_delay_secs();
                if is_ar {
                    format!("{s} ث (محمي)")
                } else {
                    format!("{s}s (Protected)")
                }
            }
            TdrProtectionState::Custom(s) => {
                if is_ar {
                    format!("{s} ث (مخصّص)")
                } else {
                    format!("{s}s (Custom)")
                }
            }
            TdrProtectionState::Disabled => {
                if is_ar {
                    "TDR معطّل (Level=0)".to_string()
                } else {
                    "TDR Off (Level=0)".to_string()
                }
            }
        }
    }

    /// Concise technical detail line for `--check` and UI subtitle.
    pub fn detail_line(&self, is_ar: bool) -> String {
        if !self.probe_ok {
            return if is_ar {
                "تعذّر قراءة HKLM GraphicsDrivers — الحالة غير مؤكدة".to_string()
            } else {
                "Could not read HKLM GraphicsDrivers registry — status unverified".to_string()
            };
        }
        if self.state() == TdrProtectionState::Disabled {
            return if is_ar {
                "\u{2066}TdrLevel=0\u{2069} (معطّل يدوياً) \u{200F}·\u{200F} LivingPrism لا يعدّل TdrLevel تلقائياً".to_string()
            } else {
                "TdrLevel=0 (manually disabled) · LivingPrism leaves TdrLevel untouched".to_string()
            };
        }
        let d = self.effective_delay_secs();
        let ddi = self.effective_ddi_delay_secs();
        if is_ar {
            format!(
                "\u{2066}TdrDelay={d}s\u{2069} \u{200F}·\u{200F} \u{2066}TdrDdiDelay={ddi}s\u{2069} \u{200F}·\u{200F} يتطلب إعادة تشغيل ويندوز عند التغيير"
            )
        } else {
            format!("TdrDelay={d}s · TdrDdiDelay={ddi}s · Reboot required to apply changes")
        }
    }
}

/// Pure parser for Windows registry `REG_DWORD` (or `REG_QWORD` <= `u32::MAX`) bytes.
pub fn parse_tdr_reg_value(reg_type: u32, data: &[u8]) -> Option<u32> {
    if reg_type == REG_DWORD.0 && data.len() >= 4 {
        Some(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
    } else if reg_type == REG_QWORD.0 && data.len() >= 8 {
        let v = u64::from_le_bytes([
            data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
        ]);
        u32::try_from(v).ok()
    } else {
        None
    }
}

struct OwnedRegKey(HKEY);

impl Drop for OwnedRegKey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

fn read_reg_u32(hkey: HKEY, name: PCWSTR) -> Option<u32> {
    let mut reg_type = REG_VALUE_TYPE(0);
    let mut buf = [0u8; 8];
    let mut len = buf.len() as u32;
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            name,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if err.0 != 0 {
        return None;
    }
    parse_tdr_reg_value(reg_type.0, &buf[..(len as usize).min(buf.len())])
}

/// Strictly read-only registry probe of `HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers`.
pub fn probe_tdr_status() -> TdrStatus {
    let subkey = HSTRING::from(TDR_REG_SUBKEY);
    let mut raw_key = HKEY::default();
    let err = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, &subkey, Some(0), KEY_READ, &mut raw_key) };
    if err.0 != 0 {
        return TdrStatus {
            probe_ok: false,
            ..Default::default()
        };
    }
    let key = OwnedRegKey(raw_key);
    TdrStatus {
        tdr_delay: read_reg_u32(key.0, w!("TdrDelay")),
        tdr_ddi_delay: read_reg_u32(key.0, w!("TdrDdiDelay")),
        tdr_level: read_reg_u32(key.0, w!("TdrLevel")),
        probe_ok: true,
    }
}

/// Build the exact, injection-free PowerShell command for setting `10s` TDR Guard
/// (`TdrDelay=10`, `TdrDdiDelay=10`) or restoring Windows default (removing those two DWORDs).
pub fn build_tdr_powershell_command(enable_10s: bool) -> String {
    if enable_10s {
        "Set-ItemProperty -LiteralPath 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers' -Name 'TdrDelay' -Type DWord -Value 10; Set-ItemProperty -LiteralPath 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers' -Name 'TdrDdiDelay' -Type DWord -Value 10".to_string()
    } else {
        "Remove-ItemProperty -LiteralPath 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers' -Name 'TdrDelay','TdrDdiDelay' -ErrorAction SilentlyContinue".to_string()
    }
}

/// Request UAC elevation via `ShellExecuteExW("runas")` using the verified absolute System32
/// PowerShell path to set `10s` TDR Guard or restore defaults.
/// Distinguishes user UAC cancellation (`ERROR_CANCELLED`) from real execution failures.
/// NEVER invoked automatically — ONLY on explicit user click.
pub fn launch_tdr_guard_elevated(enable_10s: bool) -> Result<ElevatedLaunchOutcome, String> {
    let (ps_exe, sys32_dir) = resolve_system_powershell_exe()?;
    let cmd = build_tdr_powershell_command(enable_10s);
    let params = format!(
        "-NoProfile -NonInteractive -WindowStyle Hidden -Command \"{cmd}\""
    );
    let h_file = HSTRING::from(ps_exe.as_os_str());
    let h_dir = HSTRING::from(sys32_dir.as_os_str());
    let h_params = HSTRING::from(params);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(h_file.as_ptr()),
        lpParameters: PCWSTR(h_params.as_ptr()),
        lpDirectory: PCWSTR(h_dir.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
        if is_uac_cancelled_error(&e) {
            return Ok(ElevatedLaunchOutcome::UserCancelled);
        }
        return Err(format!("Failed launching elevated TDR update ({e})"));
    }
    if sei.hProcess.is_invalid() {
        Ok(ElevatedLaunchOutcome::Started(None))
    } else {
        Ok(ElevatedLaunchOutcome::Started(Some(
            ElevatedProcessHandle::from_raw(sei.hProcess),
        )))
    }
}

// ============================================================================
// L2 — Win32 Named Mutex Single-Instance & Engine Duplicate-Launch Guard
// ============================================================================

/// Detailed acquisition outcome distinguishing `AlreadyExists` vs `AccessDenied` (e.g., an
/// elevated instance owning the named mutex with a stricter DACL).
pub enum MutexAcquireOutcome {
    Acquired(NamedMutexGuard),
    AlreadyExists,
    AccessDenied,
}

/// RAII Win32 named mutex presence lock (`bInitialOwner = false`).
/// Keeping the kernel `HANDLE` open guarantees concurrent calls to `try_acquire` with the same
/// name receive `Ok(None)`; dropping the guard (or process exit/crash) releases the name cleanly.
pub struct NamedMutexGuard(HANDLE);

// SAFETY: Created with `bInitialOwner = false` (no thread-affinity lock ownership); only
// `CloseHandle` runs on drop, which is valid from any thread in the owning process.
unsafe impl Send for NamedMutexGuard {}

impl NamedMutexGuard {
    /// Try to acquire a Win32 named mutex with explicit distinction between `AlreadyExists` and `AccessDenied`.
    pub fn try_acquire_detailed(name: &str) -> Result<MutexAcquireOutcome, String> {
        if name.trim().is_empty() {
            return Err("Empty Win32 mutex name".to_string());
        }
        let h_name = HSTRING::from(name);
        let handle = match unsafe { CreateMutexW(None, false, &h_name) } {
            Ok(h) => h,
            Err(e) if (e.code().0 as u32) == HRESULT_ERROR_ACCESS_DENIED => {
                return Ok(MutexAcquireOutcome::AccessDenied);
            }
            Err(e) => return Err(format!("CreateMutexW({name}) failed: {e}")),
        };
        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_ALREADY_EXISTS {
            let _ = unsafe { CloseHandle(handle) };
            return Ok(MutexAcquireOutcome::AlreadyExists);
        }
        Ok(MutexAcquireOutcome::Acquired(Self(handle)))
    }

    /// Try to acquire a unique session-wide Win32 named mutex.
    /// Returns `Ok(Some(guard))` if we are the first holder, or `Ok(None)` if already held.
    pub fn try_acquire(name: &str) -> Result<Option<Self>, String> {
        match Self::try_acquire_detailed(name)? {
            MutexAcquireOutcome::Acquired(g) => Ok(Some(g)),
            MutexAcquireOutcome::AlreadyExists | MutexAcquireOutcome::AccessDenied => Ok(None),
        }
    }
}

impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Pure case-insensitive check matching LivingPrism / larp engine executable names.
pub fn is_engine_exe_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("LivingPrismEngine.exe")
        || trimmed.eq_ignore_ascii_case("larp.exe")
}

struct OwnedSnapshot(HANDLE);

impl Drop for OwnedSnapshot {
    fn drop(&mut self) {
        if !self.0.is_invalid() && self.0 != INVALID_HANDLE_VALUE {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Fast read-only ToolHelp32 scan returning `true` if `LivingPrismEngine.exe` or `larp.exe`
/// is currently running on the system.
pub fn is_engine_process_running() -> bool {
    let Ok(snap_raw) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return false;
    };
    if snap_raw == INVALID_HANDLE_VALUE {
        return false;
    }
    let snap = OwnedSnapshot(snap_raw);
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snap.0, &mut entry) }.is_err() {
        return false;
    }
    loop {
        let nul = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..nul]);
        if is_engine_exe_name(&name) {
            return true;
        }
        if unsafe { Process32NextW(snap.0, &mut entry) }.is_err() {
            break;
        }
    }
    false
}

/// Locate an already-running LivingPrism GUI window by class name.
/// Restores & focuses it ONLY when it is currently visible or minimized (`IsWindowVisible || IsIconic`);
/// NEVER unhides a window intentionally hidden (`SW_HIDE`) while the game is running!
/// Returns `true` if an existing LivingPrism window was found.
pub fn focus_existing_window_by_class(class_name: PCWSTR) -> bool {
    if let Ok(hwnd) = unsafe { FindWindowW(class_name, PCWSTR::null()) }
        && !hwnd.0.is_null()
    {
        let is_visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        let is_iconic = unsafe { IsIconic(hwnd) }.as_bool();
        if is_visible || is_iconic {
            if is_iconic {
                let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
            }
            let _ = unsafe { SetForegroundWindow(hwnd) };
        }
        return true;
    }
    false
}

// ============================================================================
// L3 — Read-Only Last-Session Crash Triage Scanner & Recent Engine Log Tail
// ============================================================================

/// Severity tier for the Play-tab Last-Session / Crash Triage Strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrashSeverity {
    #[default]
    NoSessionYet,
    Clean,
    Warning,
    Critical,
}

/// Specific machine-classified cause of a last-session incident (or clean state).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrashCause {
    #[default]
    None,
    AutoDredArmed,
    GpuTdr,
    OutOfMemory,
    WatchdogStall,
    EnginePanic,
    CrashReport,
    ErrorLines,
}

/// Read-only triage snapshot of the most recent LivingPrism session logs & crash artifacts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LastSessionTriage {
    pub severity: CrashSeverity,
    pub cause: CrashCause,
    pub source_file: Option<PathBuf>,
    pub source_name: Option<String>,
    pub detail_snippet: Option<String>,
    pub last_fps: Option<f32>,
    pub last_vram_used_mb: Option<u32>,
    pub log_count: usize,
}

impl LastSessionTriage {
    pub fn is_incident(&self) -> bool {
        matches!(self.severity, CrashSeverity::Warning | CrashSeverity::Critical)
    }

    /// Short architectural status pill label (`GPU TDR`, `AUTO-DRED`, `CLEAN`, `READY`, etc.).
    pub fn badge_label(&self, is_ar: bool) -> &'static str {
        match (self.cause, self.severity, is_ar) {
            (CrashCause::AutoDredArmed, _, false) => "AUTO-DRED",
            (CrashCause::AutoDredArmed, _, true) => "تتبّع DRED",
            (CrashCause::GpuTdr, _, false) => "GPU TDR",
            (CrashCause::GpuTdr, _, true) => "إعادة ضبط GPU",
            (CrashCause::OutOfMemory, _, false) => "OOM",
            (CrashCause::OutOfMemory, _, true) => "نفاد الذاكرة",
            (CrashCause::WatchdogStall, _, false) => "WATCHDOG",
            (CrashCause::WatchdogStall, _, true) => "توقف مؤقت",
            (CrashCause::EnginePanic, _, false) => "CRASH",
            (CrashCause::EnginePanic, _, true) => "كراش المحرك",
            (CrashCause::CrashReport, _, false) => "CRASH",
            (CrashCause::CrashReport, _, true) => "تقرير كراش",
            (CrashCause::ErrorLines, _, false) => "ERRORS",
            (CrashCause::ErrorLines, _, true) => "أخطاء سجل",
            (CrashCause::None, CrashSeverity::Clean, false) => "CLEAN",
            (CrashCause::None, CrashSeverity::Clean, true) => "سليم",
            _ if is_ar => "جاهز",
            _ => "READY",
        }
    }

    /// Concise single-line human-readable triage summary for the Play-tab Command Deck strip.
    pub fn headline(&self, is_ar: bool) -> String {
        match self.cause {
            CrashCause::AutoDredArmed => {
                if is_ar {
                    "توقف كرت الشاشة بالجلسة الأخيرة — تتبّع Auto-DRED مفعّل تلقائياً للتشغيل القادم"
                        .to_string()
                } else {
                    "Last session lost GPU — Auto-DRED breadcrumbs armed for next launch".to_string()
                }
            }
            CrashCause::GpuTdr => {
                if is_ar {
                    "رُصد انقطاع كرت الشاشة (GPU TDR / Device Removed) — راجع التقرير أو فعّل حماية TDR"
                        .to_string()
                } else {
                    "GPU TDR / Device Removed detected — open crash report or enable 10s TDR Guard"
                        .to_string()
                }
            }
            CrashCause::OutOfMemory => {
                if is_ar {
                    "رُصد نفاد الذاكرة (OOM / Commit Limit) — أبقِ ملف الصفحة بإدارة النظام"
                        .to_string()
                } else {
                    "Out-of-memory / commit limit hit — keep Windows pagefile system-managed"
                        .to_string()
                }
            }
            CrashCause::WatchdogStall => {
                if is_ar {
                    "رُصد توقف إطار طويل (Watchdog Stall) في سجل الجلسة الأخيرة".to_string()
                } else {
                    "Frame watchdog stall recorded in last session — inspect stall report".to_string()
                }
            }
            CrashCause::EnginePanic => {
                if is_ar {
                    "أُغلق المحرك بشكل غير متوقع (Panic / Fatal) — راجع سجل الجلسة".to_string()
                } else {
                    "Engine exited unexpectedly (panic / fatal) — inspect session log".to_string()
                }
            }
            CrashCause::CrashReport => {
                if let Some(name) = &self.source_name {
                    if is_ar {
                        format!("تم تسجيل تقرير كراش (\u{2066}{name}\u{2069}) — راجع التفاصيل")
                    } else {
                        format!("Crash report recorded ({name}) — inspect report before relaunch")
                    }
                } else if is_ar {
                    "تم تسجيل تقرير كراش في الجلسة الأخيرة".to_string()
                } else {
                    "Crash report recorded from previous session".to_string()
                }
            }
            CrashCause::ErrorLines => {
                if is_ar {
                    "رُصدت رسائل خطأ في سجل الجلسة الأخيرة — اضغط لفتح السجل".to_string()
                } else {
                    "Error lines logged in last session — open logs to review".to_string()
                }
            }
            CrashCause::None => match self.severity {
                CrashSeverity::Clean => match (self.last_fps, self.last_vram_used_mb) {
                    (Some(fps), Some(vram)) => {
                        let vgb = f64::from(vram) / 1024.0;
                        if is_ar {
                            format!(
                                "الجلسة الأخيرة سليمة \u{200F}·\u{200F} \u{2066}{fps:.0} FPS\u{2069} \u{200F}·\u{200F} \u{2066}{vgb:.1} GB VRAM\u{2069} \u{200F}·\u{200F} لا توجد كراشات"
                            )
                        } else {
                            format!(
                                "Last session clean · {fps:.0} FPS · {vgb:.1} GB VRAM · Zero crash reports"
                            )
                        }
                    }
                    _ => {
                        if is_ar {
                            "الجلسة الأخيرة سليمة · لا توجد تقارير كراش أو توقفات".to_string()
                        } else {
                            "Last session clean · Zero crash reports or GPU resets".to_string()
                        }
                    }
                },
                _ => {
                    if is_ar {
                        "جاهز للجلسة الأولى · أنظمة الفحص والتشخيص المسبق نشطة".to_string()
                    } else {
                        "Ready for first session · Preflight telemetry & crash watch armed".to_string()
                    }
                }
            },
        }
    }
}

fn read_tail_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    if is_link_reparse_point(path) {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let len = meta.len();
    if len > max_bytes {
        let _ = file.seek(SeekFrom::Start(len - max_bytes));
    }
    let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn file_mtime(path: &Path) -> SystemTime {
    fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn strip_ansi_escapes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for c2 in chars.by_ref() {
                    if ('@'..='~').contains(&c2) {
                        break;
                    }
                }
            }
            continue;
        }
        if !ch.is_control() || ch == '\t' {
            out.push(ch);
        }
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn classify_text_incident(text: &str) -> Option<(CrashSeverity, CrashCause, Option<String>)> {
    let mut best_severity = CrashSeverity::Clean;
    let mut best_cause = CrashCause::None;
    let mut best_snippet: Option<String> = None;

    for raw in text.lines() {
        let line = strip_ansi_escapes(raw).trim().to_string();
        if line.is_empty() {
            continue;
        }
        let low = line.to_ascii_lowercase();
        let (sev, cause) = if low.contains("dxgi_error_device_removed")
            || low.contains("dxgi_error_device_hung")
            || low.contains("dxgi_error_device_reset")
            || low.contains("0x887a0005")
            || low.contains("0x887a0006")
            || low.contains("0x887a0007")
            || low.contains("device hung")
            || low.contains("device removed")
            || low.contains("dred page fault")
            || low.contains("gpu tdr")
        {
            (CrashSeverity::Critical, CrashCause::GpuTdr)
        } else if low.contains("status_commitment_limit")
            || low.contains("e_outofmemory")
            || low.contains("out of memory")
            || low.contains("memory allocation failed")
        {
            (CrashSeverity::Critical, CrashCause::OutOfMemory)
        } else if low.contains("panicked at")
            || low.contains(" fatal ")
            || low.starts_with("fatal:")
            || low.contains("access violation")
            || low.contains("0xc0000005")
        {
            (CrashSeverity::Critical, CrashCause::EnginePanic)
        } else if low.starts_with("stall:") || low.contains("watchdog") {
            (CrashSeverity::Warning, CrashCause::WatchdogStall)
        } else if line.contains(" ERROR ") || low.starts_with("error:") {
            (CrashSeverity::Warning, CrashCause::ErrorLines)
        } else {
            continue;
        };

        let priority = |c: CrashCause| match c {
            CrashCause::GpuTdr => 5,
            CrashCause::OutOfMemory => 4,
            CrashCause::EnginePanic => 3,
            CrashCause::WatchdogStall => 2,
            CrashCause::ErrorLines => 1,
            _ => 0,
        };
        if priority(cause) >= priority(best_cause) {
            best_severity = sev;
            best_cause = cause;
            best_snippet = Some(truncate_chars(&line, 96));
        }
    }

    if best_cause == CrashCause::None {
        None
    } else {
        Some((best_severity, best_cause, best_snippet))
    }
}

fn collect_regular_files(dir: &Path) -> Vec<(PathBuf, String, SystemTime, u64)> {
    if is_link_reparse_point(dir) || !dir.is_dir() {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if is_link_reparse_point(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        out.push((path, name, mtime, meta.len()));
    }
    out
}

/// Strictly read-only, bounded scan of `<root>/logs/`, `<root>/data/`, and `<root>` for
/// previous-session crash reports, Auto-DRED markers, GPU TDRs, OOMs, and watchdog stalls.
pub fn scan_last_session_triage(root: &Path) -> LastSessionTriage {
    let logs_dir = root.join("logs");
    let data_dir = root.join("data");

    let log_files = collect_regular_files(&logs_dir);
    let data_files = collect_regular_files(&data_dir);
    let root_files = collect_regular_files(root);
    let log_count = log_files.len();

    // 1. Check explicit Auto-DRED next-session marker (`dred-next-session.txt`).
    for candidate in [
        logs_dir.join("dred-next-session.txt"),
        data_dir.join("dred-next-session.txt"),
        root.join("dred-next-session.txt"),
    ] {
        if !is_link_reparse_point(&candidate)
            && fs::symlink_metadata(&candidate).is_ok_and(|m| m.is_file())
        {
            let snippet = read_tail_bounded(&candidate, 4096)
                .and_then(|t| t.lines().next().map(|l| truncate_chars(l.trim(), 96)));
            let name = candidate
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            return LastSessionTriage {
                severity: CrashSeverity::Critical,
                cause: CrashCause::AutoDredArmed,
                source_file: Some(candidate),
                source_name: name,
                detail_snippet: snippet,
                last_fps: None,
                last_vram_used_mb: None,
                log_count,
            };
        }
    }

    // 2. Locate newest crash / DRED artifact across logs/, data/, root/.
    let mut newest_crash: Option<(PathBuf, String, SystemTime)> = None;
    for (path, name, mtime, len) in log_files
        .iter()
        .chain(data_files.iter())
        .chain(root_files.iter())
    {
        if *len == 0 {
            continue;
        }
        let low = name.to_ascii_lowercase();
        let is_crash_file = (low.starts_with("crash-") || low.starts_with("dred-"))
            && (low.ends_with(".txt") || low.ends_with(".log"));
        if is_crash_file
            && newest_crash
                .as_ref()
                .is_none_or(|(_, _, prev_t)| *mtime > *prev_t)
        {
            newest_crash = Some((path.clone(), name.clone(), *mtime));
        }
    }

    // 3. Locate newest primary play log (`logs/play.log` preferred, else newest `play*.log` / `*.log`).
    let newest_play_log: Option<(PathBuf, String, SystemTime)> = log_files
        .iter()
        .find(|(_, name, _, len)| name.eq_ignore_ascii_case("play.log") && *len > 0)
        .map(|(p, n, t, _)| (p.clone(), n.clone(), *t))
        .or_else(|| {
            log_files
                .iter()
                .filter(|(_, name, _, len)| {
                    *len > 0 && name.to_ascii_lowercase().starts_with("play") && name.to_ascii_lowercase().ends_with(".log")
                })
                .max_by_key(|(_, _, t, _)| *t)
                .map(|(p, n, t, _)| (p.clone(), n.clone(), *t))
        })
        .or_else(|| {
            log_files
                .iter()
                .filter(|(_, name, _, len)| *len > 0 && name.to_ascii_lowercase().ends_with(".log"))
                .max_by_key(|(_, _, t, _)| *t)
                .map(|(p, n, t, _)| (p.clone(), n.clone(), *t))
        });

    let play_mtime = newest_play_log.as_ref().map(|(_, _, t)| *t);

    // If a crash/DRED file exists and is at least as recent as the newest play log (within 60s), flag Critical.
    if let Some((crash_path, crash_name, crash_mtime)) = newest_crash {
        let crash_is_latest = match play_mtime {
            None => true,
            Some(pt) => crash_mtime + Duration::from_secs(60) >= pt,
        };
        if crash_is_latest {
            let text = read_tail_bounded(&crash_path, 64 * 1024).unwrap_or_default();
            let (sev, cause, snippet) = classify_text_incident(&text).unwrap_or_else(|| {
                let is_dred = crash_name.to_ascii_lowercase().starts_with("dred-");
                let first = text
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .map(|l| truncate_chars(strip_ansi_escapes(l).trim(), 96));
                (
                    CrashSeverity::Critical,
                    if is_dred {
                        CrashCause::GpuTdr
                    } else {
                        CrashCause::CrashReport
                    },
                    first,
                )
            });
            return LastSessionTriage {
                severity: sev,
                cause,
                source_file: Some(crash_path),
                source_name: Some(crash_name),
                detail_snippet: snippet,
                last_fps: None,
                last_vram_used_mb: None,
                log_count,
            };
        }
    }

    // 4. Inspect newest play log tail for fatal/TDR/OOM/watchdog/error lines + FPS/VRAM metrics.
    let mut play_fps = None;
    let mut play_vram = None;
    if let Some((play_path, play_name, p_mtime)) = newest_play_log {
        if let Some(text) = read_tail_bounded(&play_path, 64 * 1024) {
            let parsed = crate::config::parse_play_log_text(&text);
            play_fps = parsed.last_fps;
            play_vram = parsed.last_vram_used_mb;
            if let Some((sev, cause, snippet)) = classify_text_incident(&text) {
                return LastSessionTriage {
                    severity: sev,
                    cause,
                    source_file: Some(play_path),
                    source_name: Some(play_name),
                    detail_snippet: snippet,
                    last_fps: play_fps,
                    last_vram_used_mb: play_vram,
                    log_count,
                };
            }
        }
        // Check if stalls.log is strictly newer than the clean play log.
        if let Some((stall_path, stall_name, stall_mtime)) = find_stalls_log(&logs_dir, &data_dir)
            && stall_mtime > p_mtime
        {
            let snippet = read_tail_bounded(&stall_path, 16 * 1024).and_then(|t| {
                t.lines()
                    .rev()
                    .find(|l| l.to_ascii_lowercase().starts_with("stall:"))
                    .map(|l| truncate_chars(l.trim(), 96))
            });
            return LastSessionTriage {
                severity: CrashSeverity::Warning,
                cause: CrashCause::WatchdogStall,
                source_file: Some(stall_path),
                source_name: Some(stall_name),
                detail_snippet: snippet,
                last_fps: play_fps,
                last_vram_used_mb: play_vram,
                log_count,
            };
        }
        return LastSessionTriage {
            severity: CrashSeverity::Clean,
            cause: CrashCause::None,
            source_file: Some(play_path),
            source_name: Some(play_name),
            detail_snippet: None,
            last_fps: play_fps,
            last_vram_used_mb: play_vram,
            log_count,
        };
    }

    // 5. Fallback: if no play log exists at all, check if stalls.log recorded a stall.
    if let Some((stall_path, stall_name, _)) = find_stalls_log(&logs_dir, &data_dir) {
        let snippet = read_tail_bounded(&stall_path, 16 * 1024).and_then(|t| {
            t.lines()
                .rev()
                .find(|l| l.to_ascii_lowercase().starts_with("stall:"))
                .map(|l| truncate_chars(l.trim(), 96))
        });
        return LastSessionTriage {
            severity: CrashSeverity::Warning,
            cause: CrashCause::WatchdogStall,
            source_file: Some(stall_path),
            source_name: Some(stall_name),
            detail_snippet: snippet,
            last_fps: None,
            last_vram_used_mb: None,
            log_count,
        };
    }

    LastSessionTriage {
        severity: CrashSeverity::NoSessionYet,
        cause: CrashCause::None,
        source_file: None,
        source_name: None,
        detail_snippet: None,
        last_fps: None,
        last_vram_used_mb: None,
        log_count,
    }
}

fn find_stalls_log(logs_dir: &Path, data_dir: &Path) -> Option<(PathBuf, String, SystemTime)> {
    let candidates = [logs_dir.join("stalls.log"), data_dir.join("stalls.log")];
    let mut best: Option<(PathBuf, String, SystemTime)> = None;
    for p in candidates {
        if is_link_reparse_point(&p) {
            continue;
        }
        if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() > 0) {
            let t = file_mtime(&p);
            if best.as_ref().is_none_or(|(_, _, prev)| t > *prev) {
                best = Some((p, "stalls.log".to_string(), t));
            }
        }
    }
    best
}

/// Visual severity classification for a single line in the Built-In Engine Log / Journal Viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLineLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTailEntry {
    pub level: LogLineLevel,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentLogTail {
    pub source_name: Option<String>,
    pub source_path: Option<PathBuf>,
    pub entries: Vec<LogTailEntry>,
    pub total_log_files: usize,
}

/// Condense verbose RFC-3339 tracing prefixes (`2026-12-16T15:24:33.273201Z  INFO larp_gpu::cardmem: ...`)
/// into crisp journal lines (`15:24:33 [INFO] cardmem: ...`) while preserving plain log lines intact.
pub fn format_log_tail_line(raw: &str, max_chars: usize) -> Option<LogTailEntry> {
    let clean = strip_ansi_escapes(raw);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return None;
    }

    let low = trimmed.to_ascii_lowercase();
    let level = if trimmed.contains(" ERROR ")
        || low.starts_with("error:")
        || low.contains("panicked at")
        || low.contains("dxgi_error_device")
        || low.contains("0x887a000")
        || low.contains(" fatal ")
        || low.starts_with("fatal:")
    {
        LogLineLevel::Error
    } else if trimmed.contains(" WARN ")
        || low.starts_with("warn:")
        || low.starts_with("stall:")
        || low.contains("watchdog")
    {
        LogLineLevel::Warn
    } else {
        LogLineLevel::Info
    };

    let formatted = condense_tracing_prefix(trimmed).unwrap_or_else(|| trimmed.to_string());
    Some(LogTailEntry {
        level,
        text: truncate_chars(&formatted, max_chars),
    })
}

fn condense_tracing_prefix(line: &str) -> Option<String> {
    // Match `YYYY-MM-DDTHH:MM:SS...Z  LEVEL target: message`
    let bytes = line.as_bytes();
    if bytes.len() < 24 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let time_hhmmss = &line[11..19];
    let rest_after_ts = line.split_once('Z')?.1.trim_start();
    let (lvl_raw, rest_after_lvl) = rest_after_ts.split_once(char::is_whitespace)?;
    let lvl = match lvl_raw {
        "INFO" | "WARN" | "ERROR" | "DEBUG" | "TRACE" => lvl_raw,
        _ => return None,
    };
    let body = rest_after_lvl.trim_start();
    let compact_body = if let Some((target, msg)) = body.split_once(": ") {
        let short_target = target.rsplit_once("::").map_or(target, |(_, tail)| tail);
        format!("{short_target}: {}", msg.trim_start())
    } else {
        body.to_string()
    };
    Some(format!("{time_hhmmss} [{lvl}] {compact_body}"))
}

/// Strictly read-only, bounded reader returning the last `max_lines` clean entries of the active
/// `logs/play.log` (or newest regular log under `root/logs/`, falling back to `data/stalls.log`).
pub fn read_recent_engine_log(root: &Path, max_lines: usize) -> RecentLogTail {
    let logs_dir = root.join("logs");
    let data_dir = root.join("data");
    let log_files = collect_regular_files(&logs_dir);
    let total_log_files = log_files.len();

    let chosen: Option<(PathBuf, String)> = log_files
        .iter()
        .find(|(_, name, _, len)| name.eq_ignore_ascii_case("play.log") && *len > 0)
        .map(|(p, n, _, _)| (p.clone(), n.clone()))
        .or_else(|| {
            log_files
                .iter()
                .filter(|(_, name, _, len)| {
                    *len > 0
                        && name.to_ascii_lowercase().starts_with("play")
                        && name.to_ascii_lowercase().ends_with(".log")
                })
                .max_by_key(|(_, _, t, _)| *t)
                .map(|(p, n, _, _)| (p.clone(), n.clone()))
        })
        .or_else(|| {
            log_files
                .iter()
                .filter(|(_, name, _, len)| {
                    let low = name.to_ascii_lowercase();
                    *len > 0 && (low.ends_with(".log") || low.starts_with("crash-") || low.starts_with("dred-"))
                })
                .max_by_key(|(_, _, t, _)| *t)
                .map(|(p, n, _, _)| (p.clone(), n.clone()))
        })
        .or_else(|| {
            find_stalls_log(&logs_dir, &data_dir).map(|(p, n, _)| (p, n))
        });

    let Some((path, name)) = chosen else {
        return RecentLogTail {
            source_name: None,
            source_path: None,
            entries: Vec::new(),
            total_log_files,
        };
    };

    let text = read_tail_bounded(&path, 32 * 1024).unwrap_or_default();
    let mut all_entries: Vec<LogTailEntry> = text
        .lines()
        .filter_map(|line| format_log_tail_line(line, 148))
        .collect();
    if all_entries.len() > max_lines {
        let keep_from = all_entries.len() - max_lines;
        all_entries.drain(0..keep_from);
    }

    RecentLogTail {
        source_name: Some(name),
        source_path: Some(path),
        entries: all_entries,
        total_log_files,
    }
}

/// Copy plain UTF-8 text into the Windows clipboard as `CF_UNICODETEXT` (`13`).
pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        OpenClipboard(None).map_err(|e| format!("OpenClipboard failed: {e}"))?;
        let res = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)
                .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                return Err("GlobalLock returned null".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(hmem);
            if let Err(e) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0))) {
                let _ = GlobalFree(Some(hmem));
                return Err(format!("SetClipboardData failed: {e}"));
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

// ============================================================================
// Phase-2 — One-Click Privacy-Sanitized Support Bundle ZIP
// ============================================================================

const SUPPORT_BUNDLE_LOG_TAIL_BYTES: u64 = 512 * 1024;
const SUPPORT_BUNDLE_INCIDENT_MAX_BYTES: u64 = 512 * 1024;
const SUPPORT_BUNDLE_SETTINGS_MAX_BYTES: u64 = 256 * 1024;
const SUPPORT_BUNDLE_MAX_INCIDENTS: usize = 3;

static SUPPORT_ZIP_SEQ: AtomicU32 = AtomicU32::new(0);

/// Read-only launcher context passed into [`build_support_bundle_zip`] to compose
/// a complete, privacy-sanitized `summary.txt` inside the exported support ZIP.
pub struct SupportBundleContext<'a> {
    pub specs: &'a crate::hardware::SystemSpecs,
    pub mem_commit: &'a crate::hardware::MemoryCommitInfo,
    pub tdr: &'a TdrStatus,
    pub health: &'a crate::config::HealthReport,
    pub amdnr: &'a crate::amdnr::AmdnrStatus,
    pub gfx: &'a crate::graphics::GraphicsSettings,
    pub cache_stats: &'a crate::cache_prune::ShaderCacheStats,
    pub last_triage: &'a LastSessionTriage,
}

fn is_system_profile_dir(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "public" | "default" | "default user" | "all users" | "<user>"
    )
}

/// Redact `C:\Users\<name>\`, `<drive>:\Users\<name>\`, `/Users/<name>/`, escaped
/// `\\Users\\<name>\\`, and explicit username tokens (`%USERNAME%` / profile leaf)
/// into `<USER>` for privacy-safe support sharing.
pub fn redact_privacy_text(input: &str, usernames: &[&str]) -> String {
    // Pass 1: Redact `\Users\<name>`, `\\Users\\<name>`, `/Users/<name>` path segments.
    let bytes = input.as_bytes();
    let mut pass1 = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let sep_len = if bytes[i..].starts_with(b"\\\\") {
            2
        } else if bytes[i] == b'\\' || bytes[i] == b'/' {
            1
        } else {
            0
        };
        if sep_len > 0 {
            let after_sep = i + sep_len;
            if bytes
                .get(after_sep..after_sep + 5)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"users"))
            {
                let after_users = after_sep + 5;
                let sep2_len = if bytes.get(after_users..).is_some_and(|s| s.starts_with(b"\\\\")) {
                    2
                } else if bytes
                    .get(after_users)
                    .is_some_and(|&b| b == b'\\' || b == b'/')
                {
                    1
                } else {
                    0
                };
                if sep2_len > 0 {
                    let seg_start = after_users + sep2_len;
                    let mut seg_end = seg_start;
                    let mut first_space: Option<usize> = None;
                    let mut ended_with_sep = false;
                    while seg_end < bytes.len() {
                        let b = bytes[seg_end];
                        if b == b'\\' || b == b'/' {
                            ended_with_sep = true;
                            break;
                        }
                        if matches!(
                            b,
                            b'"' | b'\'' | b'\r' | b'\n' | b'\t' | b';' | b',' | b')' | b']' | b'>' | b'|'
                        ) {
                            break;
                        }
                        if b == b' ' && first_space.is_none() {
                            first_space = Some(seg_end);
                        }
                        seg_end += 1;
                    }
                    // Allow spaces inside a folder name ONLY when terminated by a path separator
                    // (e.g. `C:\Users\John Doe\AppData`); otherwise stop at the first space.
                    if !ended_with_sep && let Some(sp) = first_space {
                        seg_end = sp;
                    }
                    let seg = &input[seg_start..seg_end];
                    if !seg.is_empty() && !is_system_profile_dir(seg) {
                        pass1.push_str(&input[i..seg_start]);
                        pass1.push_str("<USER>");
                        i = seg_end;
                        continue;
                    }
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            pass1.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    // Pass 2: Redact explicit username tokens (case-insensitive whole-token boundary).
    let mut current = pass1;
    for raw_name in usernames {
        let name = raw_name.trim();
        if name.len() < 3 || is_system_profile_dir(name) {
            continue;
        }
        current = redact_token_ci(&current, name);
    }
    current
}

fn redact_token_ci(text: &str, token: &str) -> String {
    if token.is_empty() || text.len() < token.len() {
        return text.to_string();
    }
    let text_low = text.to_ascii_lowercase();
    let tok_low = token.to_ascii_lowercase();
    if text_low.len() != text.len() {
        // Fallback when Unicode case-folding changes byte length.
        return text.replace(token, "<USER>");
    }
    let bytes = text.as_bytes();
    let tok_len = tok_low.len();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(rel) = text_low[cursor..].find(&tok_low) {
        let start = cursor + rel;
        let end = start + tok_len;
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            out.push_str(&text[cursor..start]);
            out.push_str("<USER>");
            cursor = end;
        } else {
            let step = text[start..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&text[cursor..start + step]);
            cursor = start + step;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

/// Redact active `%USERNAME%`, `%USERPROFILE%` leaf name, and any `C:\Users\<name>\` paths.
pub fn redact_current_user(input: &str) -> String {
    let mut owned: Vec<String> = Vec::with_capacity(2);
    if let Ok(u) = std::env::var("USERNAME") {
        let trimmed = u.trim().to_string();
        if !trimmed.is_empty() {
            owned.push(trimmed);
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE")
        && let Some(leaf) = Path::new(&profile).file_name().and_then(|n| n.to_str())
    {
        let trimmed = leaf.trim().to_string();
        if !trimmed.is_empty()
            && !owned
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&trimmed))
        {
            owned.push(trimmed);
        }
    }
    let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
    redact_privacy_text(input, &refs)
}

fn current_dos_datetime() -> (u16, u16) {
    let st = unsafe { GetLocalTime() };
    let year = st.wYear.clamp(1980, 2107) - 1980;
    let month = st.wMonth.clamp(1, 12);
    let day = st.wDay.clamp(1, 31);
    let hour = st.wHour.min(23);
    let min = st.wMinute.min(59);
    let sec = (st.wSecond.min(59)) / 2;
    let dos_date = (year << 9) | (month << 5) | day;
    let dos_time = (hour << 11) | (min << 5) | sec;
    (dos_time, dos_date)
}

/// Pure-Rust, zero-dependency PKZIP 2.0 archive encoder (Stored method 0, CRC-32 verified,
/// UTF-8 entry flags `0x0800`, MS-DOS local timestamps). Compatible with Windows Explorer,
/// PowerShell `Expand-Archive`, 7-Zip, and `crate::runtime_dl::for_each_zip_entry`.
pub fn build_zip_archive(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, String> {
    if entries.len() > usize::from(u16::MAX) {
        return Err("ZIP entry count exceeds PKZIP 2.0 limit".to_string());
    }
    let (dos_time, dos_date) = current_dos_datetime();
    let est_size: usize = entries
        .iter()
        .map(|(name, data)| 30 + 46 + name.len() * 2 + data.len())
        .sum::<usize>()
        + 22;
    let mut out = Vec::with_capacity(est_size);
    let mut central_dir = Vec::with_capacity(entries.len() * 80);

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| format!("ZIP entry filename too long: {name}"))?;
        let data_len = u32::try_from(data.len())
            .map_err(|_| format!("ZIP entry exceeds 4 GiB PKZIP 2.0 limit: {name}"))?;
        let local_off = u32::try_from(out.len())
            .map_err(|_| "ZIP archive offset exceeds 4 GiB PKZIP 2.0 limit".to_string())?;
        let crc = crate::runtime_dl::crc32(data);

        // Local file header (30 bytes + name + data)
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        out.extend_from_slice(&0u16.to_le_bytes()); // compression method 0 (Stored)
        out.extend_from_slice(&dos_time.to_le_bytes());
        out.extend_from_slice(&dos_date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory file header (46 bytes + name)
        central_dir.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // compression method 0 (Stored)
        central_dir.extend_from_slice(&dos_time.to_le_bytes());
        central_dir.extend_from_slice(&dos_date.to_le_bytes());
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&data_len.to_le_bytes());
        central_dir.extend_from_slice(&data_len.to_le_bytes());
        central_dir.extend_from_slice(&name_len.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_off.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| "ZIP central directory offset overflow".to_string())?;
    let cd_size = u32::try_from(central_dir.len())
        .map_err(|_| "ZIP central directory size overflow".to_string())?;
    let count = entries.len() as u16;

    out.extend_from_slice(&central_dir);

    // End of Central Directory Record (22 bytes)
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    Ok(out)
}

fn sanitize_zip_leaf_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        "file.txt".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_support_summary(root: &Path, ctx: &SupportBundleContext<'_>) -> String {
    let vram_gb = (ctx.specs.gpu.vram_mb + 512) / 1024;
    let ram_gb = (ctx.specs.ram_total_mb + 512) / 1024;
    let pagefile_gb = ctx.mem_commit.pagefile_mb as f64 / 1024.0;
    let commit_gb = ctx.mem_commit.commit_limit_mb as f64 / 1024.0;
    let diff_n = ctx.gfx.diff_from_recommended(ctx.specs, ctx.amdnr).len();

    let mut out = String::with_capacity(2048);
    out.push_str(&format!(
        "LivingPrism Support Bundle Summary (Launcher v2.4.1 / {})\r\n",
        crate::updater::CURRENT_RELEASE_TAG
    ));
    out.push_str("====================================================================\r\n");
    out.push_str(&format!(
        "Workspace: {} ({:?})\r\n",
        root.display(),
        ctx.health.workspace_mode
    ));
    out.push_str(&format!(
        "GPU: {} [{}] ({} MB / ~{vram_gb} GB VRAM, Shared {} MB, PCI {:04X}:{:04X}, Driver {})\r\n",
        ctx.specs.gpu.name,
        ctx.specs.gpu.arch.badge_label(),
        ctx.specs.gpu.vram_mb,
        ctx.specs.gpu.shared_mb,
        ctx.specs.gpu.vendor_id,
        ctx.specs.gpu.device_id,
        ctx.specs.gpu.driver_version
    ));
    out.push_str(&format!(
        "CPU: {} ({} threads, X3D={})\r\n",
        ctx.specs.cpu.brand, ctx.specs.cpu.logical_cores, ctx.specs.cpu.is_x3d
    ));
    out.push_str(&format!(
        "Memory: {} MB RAM (~{ram_gb} GB) | Pagefile {:.1} GB | Commit Limit {:.1} GB (LowPagefile={})\r\n",
        ctx.specs.ram_total_mb, pagefile_gb, commit_gb, ctx.mem_commit.low_pagefile_warning
    ));
    if let Some(adv) = ctx.health.pagefile_advisory {
        out.push_str(&format!("Pagefile Advisory: {}\r\n", adv.message(false)));
    }
    out.push_str(&format!(
        "Display: {}x{} @ {} Hz | Disk Free: {} MB\r\n",
        ctx.specs.display.width,
        ctx.specs.display.height,
        ctx.specs.display.refresh_hz,
        ctx.specs.disk.free_mb
    ));
    out.push_str(&format!(
        "TDR Guard: {} (TdrDelay={}s, TdrDdiDelay={}s, TdrLevel={:?})\r\n",
        ctx.tdr.status_pill(false),
        ctx.tdr.effective_delay_secs(),
        ctx.tdr.effective_ddi_delay_secs(),
        ctx.tdr.tdr_level
    ));
    if let Some(dx) = ctx.health.nvidia_dxcache.summary_line(false) {
        out.push_str(&format!("NVIDIA DXCache: {dx}\r\n"));
    }
    out.push_str(&format!(
        "Shader Cache: {} ({} files)\r\n",
        crate::cache_prune::format_gb_short(ctx.cache_stats.total_bytes),
        ctx.cache_stats.total_files
    ));
    out.push_str(&format!(
        "Health: engine={} ({}) shaders={}({}) agility={} fsr={} dlss={}({}) xess={}({}) game_dir_valid={} backups={}\r\n",
        ctx.health.has_engine,
        ctx.health.engine_name.as_deref().unwrap_or("none"),
        ctx.health.has_shaders,
        ctx.health.shader_count,
        ctx.health.has_agility_sdk,
        ctx.health.has_fsr_runtime,
        ctx.health.has_dlss_runtime,
        ctx.health.has_dlss_complete,
        ctx.health.has_xess_runtime,
        ctx.health.has_xess_complete,
        ctx.health.game_dir_valid,
        ctx.health.backup_count
    ));
    out.push_str(&format!(
        "AMDNR: installed={} fsr_rr={} mochi={} dani_rr={} dxgi_safe={} mode={:?}\r\n",
        ctx.amdnr.is_installed(),
        ctx.amdnr.has_fsr_rr,
        ctx.amdnr.has_mochi_nr,
        ctx.amdnr.has_dani_rr,
        ctx.amdnr.dxgi_spoofing_safe,
        ctx.amdnr.current_mode
    ));
    out.push_str(&format!(
        "Graphics: res={} fps={} upscaler={}/{} fg={} af={} sun_leaf_alpha={} rt_specular_full={} (modified_from_recommended={diff_n})\r\n",
        ctx.gfx.resolution.as_ini(),
        ctx.gfx.frame_rate.as_ini(),
        ctx.gfx.upscaler.as_ini(),
        ctx.gfx.upscaler_quality.as_ini(),
        ctx.gfx.frame_generation.as_ini(),
        ctx.gfx.anisotropy.label(false),
        if ctx.gfx.sun_leaf_alpha { "on" } else { "off" },
        if ctx.gfx.rt_specular_full { "full" } else { "auto" },
    ));
    out.push_str(&format!(
        "Last Session Triage: [{}] severity={:?} cause={:?} {}\r\n",
        ctx.last_triage.badge_label(false),
        ctx.last_triage.severity,
        ctx.last_triage.cause,
        ctx.last_triage.headline(false),
    ));
    if let Some(fps) = ctx.last_triage.last_fps {
        out.push_str(&format!("Last Session FPS: {fps:.1}\r\n"));
    }
    if let Some(vram) = ctx.last_triage.last_vram_used_mb {
        out.push_str(&format!("Last Session VRAM Used: {vram} MB\r\n"));
    }
    if let Some(src) = &ctx.last_triage.source_name {
        out.push_str(&format!("Last Session Source: {src}\r\n"));
    }
    if let Some(snip) = &ctx.last_triage.detail_snippet {
        out.push_str(&format!("Last Session Snippet: {snip}\r\n"));
    }
    out
}

fn has_no_reparse_ancestors(root: &Path, target: &Path) -> bool {
    if is_link_reparse_point(root) {
        return false;
    }
    let Ok(rel) = target.strip_prefix(root) else {
        return false;
    };
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if is_link_reparse_point(&cur) {
            return false;
        }
    }
    true
}

/// Build a privacy-sanitized diagnostic support bundle ZIP atomically inside
/// `<root>\logs\LivingPrism-Support-YYYYMMDD-HHMMSS.zip`.
///
/// Strictly read-only collection (bounded size, skipping all symlinks/junctions):
/// - `summary.txt`: Hardware/GPU/VRAM/Driver/Pagefile/DXCache/TDR + last-session triage (redacted)
/// - Latest `play*.log` tail (last 512 KiB, redacted)
/// - Up to 3 newest `crash-*.txt` / `dred-*.txt` / `stalls.log` files (bounded 512 KiB each, redacted)
/// - `settings.ini` (if present, bounded 256 KiB, redacted)
pub fn build_support_bundle_zip(
    root: &Path,
    ctx: &SupportBundleContext<'_>,
) -> Result<PathBuf, String> {
    if is_link_reparse_point(root) {
        return Err(format!(
            "Refusing to build support bundle inside symlink/junction workspace: {}",
            root.display()
        ));
    }
    let logs_dir = root.join("logs");
    if is_link_reparse_point(&logs_dir) {
        return Err(format!(
            "Refusing to build support bundle inside symlink/junction logs folder: {}",
            logs_dir.display()
        ));
    }
    if logs_dir.exists() && !fs::symlink_metadata(&logs_dir).is_ok_and(|m| m.is_dir()) {
        return Err(format!(
            "Logs path exists and is not a directory: {}",
            logs_dir.display()
        ));
    }

    let mut owned_entries: Vec<(String, Vec<u8>)> = Vec::new();

    // 1. Privacy-redacted summary.txt
    let summary_text = redact_current_user(&format_support_summary(root, ctx));
    owned_entries.push(("summary.txt".to_string(), summary_text.into_bytes()));

    let data_dir = root.join("data");
    let log_files = collect_regular_files(&logs_dir);
    let data_files = collect_regular_files(&data_dir);
    let root_files = collect_regular_files(root);

    // 2. Latest `play*.log` tail (last 512 KiB, redacted)
    let latest_play = log_files
        .iter()
        .filter(|(_, name, _, len)| {
            let low = name.to_ascii_lowercase();
            *len > 0 && low.starts_with("play") && low.ends_with(".log")
        })
        .max_by(|(_, name_a, mtime_a, _), (_, name_b, mtime_b, _)| {
            mtime_a.cmp(mtime_b).then_with(|| {
                name_a
                    .eq_ignore_ascii_case("play.log")
                    .cmp(&name_b.eq_ignore_ascii_case("play.log"))
            })
        });
    if let Some((play_path, play_name, _, _)) = latest_play
        && let Some(raw_tail) = read_tail_bounded(play_path, SUPPORT_BUNDLE_LOG_TAIL_BYTES)
    {
        let redacted = redact_current_user(&raw_tail);
        let entry_name = format!("logs/{}", sanitize_zip_leaf_name(play_name));
        owned_entries.push((entry_name, redacted.into_bytes()));
    }

    // 3. Up to 3 newest `crash-*.txt` / `dred-*.txt` / `stalls.log` files (redacted)
    let mut incidents: Vec<(PathBuf, String, SystemTime, &'static str)> = Vec::new();
    for (source_tag, list) in [
        ("logs", &log_files),
        ("data", &data_files),
        ("root", &root_files),
    ] {
        for (path, name, mtime, len) in list {
            if *len == 0 {
                continue;
            }
            let low = name.to_ascii_lowercase();
            let is_incident_file = low == "stalls.log"
                || ((low.starts_with("crash-") || low.starts_with("dred-"))
                    && (low.ends_with(".txt") || low.ends_with(".log")));
            if is_incident_file {
                incidents.push((path.clone(), name.clone(), *mtime, source_tag));
            }
        }
    }
    incidents.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)));
    incidents.truncate(SUPPORT_BUNDLE_MAX_INCIDENTS);

    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (inc_path, inc_name, _, source_tag) in incidents {
        if let Some(raw_text) = read_tail_bounded(&inc_path, SUPPORT_BUNDLE_INCIDENT_MAX_BYTES) {
            let redacted = redact_current_user(&raw_text);
            let leaf = sanitize_zip_leaf_name(&inc_name);
            let mut candidate = format!("incidents/{leaf}");
            if !used_names.insert(candidate.to_ascii_lowercase()) {
                candidate = format!("incidents/{source_tag}_{leaf}");
                let mut n = 2u32;
                while !used_names.insert(candidate.to_ascii_lowercase()) {
                    candidate = format!("incidents/{source_tag}_{n}_{leaf}");
                    n += 1;
                }
            }
            owned_entries.push((candidate, redacted.into_bytes()));
        }
    }

    // 4. `settings.ini` (if present, reparse-safe, redacted)
    let settings_path = crate::config::resolve_settings_ini_path(root);
    if has_no_reparse_ancestors(root, &settings_path)
        && let Some(raw_ini) = read_tail_bounded(&settings_path, SUPPORT_BUNDLE_SETTINGS_MAX_BYTES)
    {
        let redacted = redact_current_user(&raw_ini);
        owned_entries.push(("settings.ini".to_string(), redacted.into_bytes()));
    }

    let entry_refs: Vec<(&str, &[u8])> = owned_entries
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    let zip_bytes = build_zip_archive(&entry_refs)?;

    fs::create_dir_all(&logs_dir)
        .map_err(|e| format!("Failed creating {}: {e}", logs_dir.display()))?;
    if is_link_reparse_point(&logs_dir) {
        return Err(format!(
            "Refusing to write support bundle into symlink/junction: {}",
            logs_dir.display()
        ));
    }

    let st = unsafe { GetLocalTime() };
    let base_name = format!(
        "LivingPrism-Support-{:04}{:02}{:02}-{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    let mut out_path = logs_dir.join(format!("{base_name}.zip"));
    if out_path.exists() {
        let seq = SUPPORT_ZIP_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        out_path = logs_dir.join(format!("{base_name}-{seq}.zip"));
    }
    if is_link_reparse_point(&out_path) {
        return Err(format!(
            "Refusing to overwrite symlink/junction support bundle path: {}",
            out_path.display()
        ));
    }

    crate::config::atomic_write_bytes(&out_path, &zip_bytes).map_err(|e| e.to_string())?;
    Ok(out_path)
}

#[cfg(test)]
mod triage_tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "livingprism_diag_{tag}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(p.join("logs")).unwrap();
        fs::create_dir_all(p.join("data")).unwrap();
        p
    }

    #[test]
    fn triage_scanner_detects_clean_tdr_oom_dred_and_watchdog() {
        // 1. Empty workspace -> NoSessionYet
        let d1 = temp_dir("empty");
        let t1 = scan_last_session_triage(&d1);
        assert_eq!(t1.severity, CrashSeverity::NoSessionYet);
        assert!(!t1.is_incident());
        let _ = fs::remove_dir_all(&d1);

        // 2. Clean play.log with FPS/VRAM metrics -> Clean
        let d2 = temp_dir("clean");
        fs::write(
            d2.join("logs").join("play.log"),
            "2026-12-16T15:24:33.054892Z  INFO larp_gpu::host: 48.6 fps, 20.6 ms/frame\n\
             2026-12-16T15:24:33.054901Z  INFO larp_gpu::host:   card memory, the system's count: the card's own in use 9674 MB of a budget of 15419 MB\n",
        )
        .unwrap();
        let t2 = scan_last_session_triage(&d2);
        assert_eq!(t2.severity, CrashSeverity::Clean);
        assert!(!t2.is_incident());
        assert_eq!(t2.last_vram_used_mb, Some(9674));
        assert!(t2.last_fps.is_some_and(|f| (f - 48.6).abs() < 0.2));
        let _ = fs::remove_dir_all(&d2);

        // 3. Auto-DRED armed marker takes highest priority
        let d3 = temp_dir("dred");
        fs::write(d3.join("logs").join("dred-next-session.txt"), "TDR at frame 912\n").unwrap();
        let t3 = scan_last_session_triage(&d3);
        assert_eq!(t3.severity, CrashSeverity::Critical);
        assert_eq!(t3.cause, CrashCause::AutoDredArmed);
        assert!(t3.is_incident());
        assert_eq!(t3.badge_label(false), "AUTO-DRED");
        let _ = fs::remove_dir_all(&d3);

        // 4. GPU TDR inside play.log -> Critical / GpuTdr
        let d4 = temp_dir("tdr");
        fs::write(
            d4.join("logs").join("play.log"),
            "2026-12-16T15:24:33.000000Z ERROR larp_gpu::host: present failed: DXGI_ERROR_DEVICE_REMOVED (0x887A0005)\n",
        )
        .unwrap();
        let t4 = scan_last_session_triage(&d4);
        assert_eq!(t4.severity, CrashSeverity::Critical);
        assert_eq!(t4.cause, CrashCause::GpuTdr);
        assert_eq!(t4.badge_label(false), "GPU TDR");
        let _ = fs::remove_dir_all(&d4);

        // 5. OOM inside crash-*.txt -> Critical / OutOfMemory
        let d5 = temp_dir("oom");
        fs::write(
            d5.join("logs").join("crash-20261216.txt"),
            "Fatal crash: STATUS_COMMITMENT_LIMIT out of memory allocating upload heap\n",
        )
        .unwrap();
        let t5 = scan_last_session_triage(&d5);
        assert_eq!(t5.severity, CrashSeverity::Critical);
        assert_eq!(t5.cause, CrashCause::OutOfMemory);
        assert_eq!(t5.badge_label(false), "OOM");
        let _ = fs::remove_dir_all(&d5);

        // 6. Watchdog stall in data/stalls.log when no newer clean play.log exists
        let d6 = temp_dir("stall");
        fs::write(
            d6.join("data").join("stalls.log"),
            "stall: no frame begun for 20 s (frame 9952)\n",
        )
        .unwrap();
        let t6 = scan_last_session_triage(&d6);
        assert_eq!(t6.severity, CrashSeverity::Warning);
        assert_eq!(t6.cause, CrashCause::WatchdogStall);
        assert_eq!(t6.badge_label(false), "WATCHDOG");
        let _ = fs::remove_dir_all(&d6);
    }

    #[test]
    fn recent_engine_log_tail_condenses_tracing_and_classifies_levels() {
        let d = temp_dir("tail");
        let mut content = String::new();
        for i in 1..=15 {
            content.push_str(&format!(
                "2026-12-16T15:24:{i:02}.123456Z  INFO larp_gpu::host: frame batch {i} ok\n"
            ));
        }
        content.push_str("2026-12-16T15:24:20.000000Z  WARN larp_gpu::cardmem: pressure level=1\n");
        content.push_str("2026-12-16T15:24:21.000000Z ERROR larp_gpu::host: \x1b[31mdevice hung\x1b[0m\n");
        fs::write(d.join("logs").join("play_v102_gold.log"), content).unwrap();

        let tail = read_recent_engine_log(&d, 10);
        assert_eq!(tail.source_name.as_deref(), Some("play_v102_gold.log"));
        assert_eq!(tail.entries.len(), 10);
        assert_eq!(tail.entries[8].level, LogLineLevel::Warn);
        assert!(tail.entries[8].text.starts_with("15:24:20 [WARN] cardmem:"));
        assert_eq!(tail.entries[9].level, LogLineLevel::Error);
        assert_eq!(tail.entries[9].text, "15:24:21 [ERROR] host: device hung");

        let _ = fs::remove_dir_all(&d);
    }

    fn sample_support_specs() -> crate::hardware::SystemSpecs {
        crate::hardware::SystemSpecs {
            gpu: crate::hardware::GpuInfo {
                name: "AMD Radeon RX 9070 XT".to_string(),
                vendor_id: crate::hardware::VENDOR_AMD,
                device_id: 0x7550,
                vendor: crate::hardware::GpuVendor::Amd,
                arch: crate::hardware::GpuArch::Rdna4,
                vram_mb: 16_384,
                shared_mb: 32_768,
                driver_version: "32.0.23001.1".to_string(),
            },
            cpu: crate::hardware::CpuInfo {
                brand: "AMD Ryzen 7 9800X3D".to_string(),
                logical_cores: 16,
                is_x3d: true,
            },
            ram_total_mb: 65_536,
            display: crate::hardware::DisplayInfo {
                width: 2560,
                height: 1440,
                refresh_hz: 240,
            },
            disk: crate::hardware::DiskInfo {
                free_mb: 300_000,
                total_mb: 1_000_000,
                low_space_warning: false,
            },
        }
    }

    #[test]
    fn privacy_redaction_sanitizes_user_paths_and_username_tokens() {
        let raw = "Workspace: C:\\Users\\SecretPlayer\\AppData\\Local\\LivingPrism\r\n\
                   JSON: C:\\\\Users\\\\SecretPlayer\\\\logs\\\\play.log\r\n\
                   POSIX: D:/Users/AnotherPerson/Games/GTA\r\n\
                   Account: DESKTOP-99\\SecretPlayer (SecretPlayer@local)\r\n\
                   Public: C:\\Users\\Public\\Documents\\keep.txt\r\n";
        let clean = redact_privacy_text(raw, &["SecretPlayer"]);
        assert!(!clean.contains("SecretPlayer"), "username leaked: {clean}");
        assert!(!clean.contains("AnotherPerson"), "path username leaked: {clean}");
        assert!(clean.contains("C:\\Users\\<USER>\\AppData\\Local\\LivingPrism"));
        assert!(clean.contains("C:\\\\Users\\\\<USER>\\\\logs\\\\play.log"));
        assert!(clean.contains("D:/Users/<USER>/Games/GTA"));
        assert!(clean.contains("DESKTOP-99\\<USER> (<USER>@local)"));
        assert!(clean.contains("C:\\Users\\Public\\Documents\\keep.txt"));
    }

    #[test]
    fn support_bundle_zip_bundles_redacted_files_caps_incidents_and_rejects_junctions() {
        let d = temp_dir("support_zip");
        let cur_user = std::env::var("USERNAME").unwrap_or_else(|_| "TestUser".to_string());

        // Write play.log (> 512 KiB) with active user path at tail so tail-bound + redaction are both verified.
        let mut big_log = "A".repeat(600 * 1024);
        big_log.push_str(&format!(
            "\n2026-12-16T15:24:33.054892Z  INFO larp_gpu::host: 61.5 fps, loaded C:\\Users\\{cur_user}\\Games\\x.bin user={cur_user}\n"
        ));
        fs::write(d.join("logs").join("play.log"), &big_log).unwrap();

        // Write 4 incident files — only the 3 newest should be bundled!
        for idx in 1..=4 {
            let p = d.join("logs").join(format!("crash-2026121{idx}.txt"));
            fs::write(
                &p,
                format!("Crash #{idx} at C:\\Users\\{cur_user}\\AppData\\Local\\LivingPrism\n"),
            )
            .unwrap();
            // Sleep 15ms only when needed? Instead set explicit mtimes? Just write distinct content
            // and verify count == 3.
        }
        fs::write(
            d.join("data").join("stalls.log"),
            format!("stall: frame 123 at C:\\Users\\{cur_user}\\cache\n"),
        )
        .unwrap();

        // Write settings.ini with a user path comment
        fs::create_dir_all(d.join("data").join("7952987A")).unwrap();
        fs::write(
            d.join("data").join("7952987A").join("settings.ini"),
            format!("[picture]\r\nupscaler = fsr ; C:\\Users\\{cur_user}\\opt\r\n"),
        )
        .unwrap();

        let specs = sample_support_specs();
        let mem_commit = crate::hardware::evaluate_memory_commit(
            64 * 1024 * 1024 * 1024,
            96 * 1024 * 1024 * 1024,
        );
        let tdr = TdrStatus {
            tdr_delay: Some(10),
            tdr_ddi_delay: Some(10),
            tdr_level: None,
            probe_ok: true,
        };
        let health = crate::config::inspect_health(&d);
        let amdnr = crate::amdnr::inspect_amdnr(&d);
        let mut gfx = crate::graphics::GraphicsSettings::recommended_baseline(&specs, &amdnr);
        gfx.anisotropy = crate::graphics::AnisotropyChoice::X16;
        let cache_stats = crate::cache_prune::ShaderCacheStats::default();
        let triage = scan_last_session_triage(&d);

        let ctx = SupportBundleContext {
            specs: &specs,
            mem_commit: &mem_commit,
            tdr: &tdr,
            health: &health,
            amdnr: &amdnr,
            gfx: &gfx,
            cache_stats: &cache_stats,
            last_triage: &triage,
        };

        let zip_path = build_support_bundle_zip(&d, &ctx).expect("build support bundle ZIP");
        assert!(zip_path.is_file());
        let zip_name = zip_path.file_name().unwrap().to_string_lossy();
        assert!(
            zip_name.starts_with("LivingPrism-Support-") && zip_name.ends_with(".zip"),
            "unexpected zip name: {zip_name}"
        );

        let zip_bytes = fs::read(&zip_path).unwrap();
        let mut extracted: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let count = crate::runtime_dl::for_each_zip_entry(&zip_bytes, |name, bytes| {
            extracted.insert(name.to_string(), String::from_utf8_lossy(&bytes).into_owned());
            Ok(())
        })
        .expect("ZIP must validate cleanly with CRC-32");

        // summary.txt + logs/play.log + 3 newest incidents + settings.ini = 6 entries
        assert_eq!(count, 6, "entries: {:?}", extracted.keys().collect::<Vec<_>>());
        assert!(extracted.contains_key("summary.txt"));
        assert!(extracted.contains_key("logs/play.log"));
        assert!(extracted.contains_key("settings.ini"));
        let incident_entries: Vec<&String> = extracted
            .keys()
            .filter(|k| k.starts_with("incidents/"))
            .collect();
        assert_eq!(incident_entries.len(), 3, "must cap incidents at 3 newest");

        // Verify play.log tail bounded (<= 512 KiB + small redaction delta) and redacted!
        let play_txt = &extracted["logs/play.log"];
        assert!(
            play_txt.len() <= (512 * 1024 + 4096),
            "play.log tail exceeded 512 KiB cap: {}",
            play_txt.len()
        );
        assert!(play_txt.contains("C:\\Users\\<USER>\\Games\\x.bin"));
        assert!(extracted["summary.txt"].contains("af=16x"));

        // Verify active username NEVER leaks in any bundled file!
        if cur_user.len() >= 3 && !is_system_profile_dir(&cur_user) {
            for (k, v) in &extracted {
                assert!(
                    !v.to_ascii_lowercase().contains(&cur_user.to_ascii_lowercase()),
                    "entry {k} leaked active USERNAME {cur_user:?}"
                );
            }
        }

        // Verify NTFS junction rejection on `<root>\logs`!
        let d_junc = temp_dir("support_zip_junc");
        let outside = d_junc.join("outside_target");
        fs::create_dir_all(&outside).unwrap();
        let junc_logs = d_junc.join("logs");
        fs::remove_dir_all(&junc_logs).unwrap();
        let made = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc_logs.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status()
            .is_ok_and(|s| s.success());
        if made {
            let err = build_support_bundle_zip(&d_junc, &ctx)
                .expect_err("must refuse junctioned logs directory");
            assert!(
                err.to_ascii_lowercase().contains("junction")
                    || err.to_ascii_lowercase().contains("symlink"),
                "unexpected error: {err}"
            );
            assert!(
                fs::read_dir(&outside).unwrap().next().is_none(),
                "must not write anything through junction"
            );
            let _ = fs::remove_dir(&junc_logs);
        }

        let _ = fs::remove_dir_all(&d);
        let _ = fs::remove_dir_all(&d_junc);
    }
}
