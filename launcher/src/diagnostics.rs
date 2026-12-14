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
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_QWORD, REG_VALUE_TYPE, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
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
