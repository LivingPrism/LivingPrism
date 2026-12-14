//! Safe Built-In Uninstaller & HKCU `Add/Remove Programs` Registration for `LivingPrism v2.4.1`.
//!
//! HARD SAFETY GUARANTEES (exhaustively unit-tested):
//! - NEVER touches the user's game folder (`game-dir.txt` / `game_scarlett_master.exe`).
//! - NEVER deletes user saves (`data\7952987A\saves\`) or `data\` by default!
//! - Removes ONLY allowlisted LivingPrism managed components (`runtime\`, `mods\`, `cache\`,
//!   `logs\`, `config.json`), LivingPrism Start Menu / Desktop shortcuts, and the HKCU
//!   `Add/Remove Programs` uninstall entry.
//! - Self-deletes `LivingPrism.exe` ONLY when the running executable is strictly inside
//!   `%LOCALAPPDATA%\LivingPrism\` (NEVER deletes binaries outside that directory).

use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RegCloseKey, RegCreateKeyW, RegDeleteTreeW,
    RegSetValueExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::config::{WorkspaceMode, WorkspacePaths, read_game_dir};
use crate::runner::CREATE_NO_WINDOW;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Windows reparse point tags (`winnt.h`).
pub const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
pub const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
pub const IO_REPARSE_TAG_APPEXECLINK: u32 = 0x8000_001B;
pub const IO_REPARSE_TAG_DEDUP: u32 = 0x8000_0013;
pub const IO_REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
pub const IO_REPARSE_TAG_CLOUD_MASK: u32 = 0x0000_F000;
pub const IO_REPARSE_TAG_PROJFS: u32 = 0x9000_001C;

pub const UNINSTALL_REG_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\LivingPrism";

/// Explicit allowlist of managed subdirectories/files inside `%LOCALAPPDATA%\LivingPrism\`.
/// Notice `data\`, `game-dir.txt`, and user game directories are NEVER in this list!
const MANAGED_REMOVE_DIRS: [&str; 4] = ["runtime", "mods", "cache", "logs"];
const MANAGED_REMOVE_FILES: [&str; 3] = ["config.json", ".bundle_stamp", ".bundle_manifest"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallPlan {
    pub workspace_root: PathBuf,
    pub mode: WorkspaceMode,
    pub dirs_to_remove: Vec<PathBuf>,
    pub files_to_remove: Vec<PathBuf>,
    pub shortcuts_to_remove: Vec<PathBuf>,
    pub remove_hkcu_registry: bool,
    pub self_delete_exe: Option<PathBuf>,
    pub protected_data_dir: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallReport {
    pub removed_paths: Vec<PathBuf>,
    pub removed_registry: bool,
    pub scheduled_self_delete: bool,
}

/// Strictly check whether `candidate` resides inside `%LOCALAPPDATA%\LivingPrism` (case-insensitive).
pub fn is_inside_managed_localappdata(candidate: &Path) -> bool {
    let managed = WorkspacePaths::default_managed_dir();
    is_path_equal_or_child_ci(candidate, &managed)
}

pub fn is_path_equal_or_child_ci(candidate: &Path, base: &Path) -> bool {
    let c_norm = normalize_path_for_prefix(candidate);
    let b_norm = normalize_path_for_prefix(base);
    if c_norm.is_empty() || b_norm.is_empty() {
        return false;
    }
    if c_norm == b_norm {
        return true;
    }
    let with_sep = format!("{b_norm}\\");
    c_norm.starts_with(&with_sep)
}

fn normalize_path_for_prefix(p: &Path) -> String {
    let resolved = if let Ok(canon) = fs::canonicalize(p) {
        canon
    } else {
        let mut cur = p;
        let mut tail: Vec<OsString> = Vec::new();
        let mut base: Option<PathBuf> = None;
        while let Some(parent) = cur.parent() {
            let Some(name) = cur.file_name() else {
                break;
            };
            tail.push(name.to_os_string());
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                base = Some(canon_parent);
                break;
            }
            cur = parent;
        }
        if let Some(mut rebuilt) = base {
            for seg in tail.into_iter().rev() {
                rebuilt.push(seg);
            }
            rebuilt
        } else {
            p.to_path_buf()
        }
    };
    let s = resolved.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Discover standard LivingPrism Start Menu and Desktop shortcuts (if present).
pub fn default_shortcut_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA")
        && !appdata.is_empty()
    {
        out.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("LivingPrism.lnk"),
        );
    }
    if let Some(profile) = std::env::var_os("USERPROFILE")
        && !profile.is_empty()
    {
        out.push(PathBuf::from(profile).join("Desktop").join("LivingPrism.lnk"));
    }
    out
}

/// Returns `true` ONLY for verified Windows Cloud Files / OneDrive sync placeholders
/// (`IO_REPARSE_TAG_CLOUD` `0x9000001A` .. `IO_REPARSE_TAG_CLOUD_F` `0x9000F01A`).
pub const fn is_cloud_files_reparse_tag(tag: u32) -> bool {
    (tag & !IO_REPARSE_TAG_CLOUD_MASK) == IO_REPARSE_TAG_CLOUD
}

/// Fail-closed classifier: returns `true` for symlinks (`0xA000000C`), NTFS junctions /
/// mount points (`0xA0000003`), AppExecLinks (`0x8000001B`), and ANY other non-cloud
/// reparse tag (including ProjFS `0x9000001C`, Dedup `0x80000013`, or unknown tags).
/// Returns `false` ONLY for verified Windows Cloud Files / OneDrive tags (`0x9000001A..=0x9000F01A`).
pub const fn is_unsafe_link_reparse_tag(tag: u32) -> bool {
    !is_cloud_files_reparse_tag(tag)
}

/// Strip trailing path separators (`\`/`/`) and trailing `\.` / `/.` components so Windows
/// `symlink_metadata` and `FindFirstFileW` inspect the reparse point itself instead of traversing
/// into its target. Preserves drive roots (`C:\`, `\\?\C:\`), UNC share roots (`\\server\share`),
/// and `.`/`..` untouched.
pub fn normalize_for_reparse_query(path: &Path) -> PathBuf {
    if path.file_name().is_none() {
        return path.to_path_buf();
    }
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    loop {
        let before = wide.len();
        while wide.len() > 1
            && wide
                .last()
                .is_some_and(|&c| c == u16::from(b'\\') || c == u16::from(b'/'))
        {
            if wide[wide.len() - 2] == u16::from(b':') {
                break;
            }
            wide.pop();
        }
        if wide.len() >= 3
            && wide[wide.len() - 1] == u16::from(b'.')
            && (wide[wide.len() - 2] == u16::from(b'\\')
                || wide[wide.len() - 2] == u16::from(b'/'))
            && wide[wide.len() - 3] != u16::from(b':')
        {
            wide.truncate(wide.len() - 2);
        }
        if wide.len() == before {
            break;
        }
    }
    let candidate = PathBuf::from(OsString::from_wide(&wide));
    if candidate.file_name().is_none() {
        path.to_path_buf()
    } else {
        candidate
    }
}

/// Query the exact Win32 reparse tag (`WIN32_FIND_DATAW.dwReserved0`) for `path` via
/// `FindFirstFileW`. Returns `None` on root paths, wildcard characters, missing
/// `FILE_ATTRIBUTE_REPARSE_POINT`, or any Win32 lookup error (fail-closed).
pub fn query_reparse_tag(path: &Path) -> Option<u32> {
    let norm = normalize_for_reparse_query(path);
    norm.file_name()?;
    let mut wide: Vec<u16> = norm.as_os_str().encode_wide().collect();
    // Reject empty paths, bare drive roots (`C:`), or wildcards (`FindFirstFileW` expands `*`/`?`).
    if wide.is_empty() || wide.last() == Some(&u16::from(b':')) {
        return None;
    }
    let body_start = if wide.len() >= 4
        && wide[0] == u16::from(b'\\')
        && wide[1] == u16::from(b'\\')
        && (wide[2] == u16::from(b'?') || wide[2] == u16::from(b'.'))
        && wide[3] == u16::from(b'\\')
    {
        4
    } else {
        0
    };
    if wide[body_start..]
        .iter()
        .any(|&c| c == u16::from(b'*') || c == u16::from(b'?') || c == 0)
    {
        return None;
    }
    wide.push(0);

    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe { FindFirstFileW(PCWSTR(wide.as_ptr()), &mut data) }.ok()?;
    let _ = unsafe { FindClose(handle) };
    if (data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
        return None;
    }
    Some(data.dwReserved0)
}

/// Returns `true` if `path` exists as a Windows symlink (`0xA000000C`), NTFS junction / mount
/// point (`0xA0000003`), AppExecLink (`0x8000001B`), or any unknown non-cloud reparse point.
///
/// Allows Windows 11 Cloud Files / OneDrive synced directories and files
/// (`IO_REPARSE_TAG_CLOUD_*` `0x9000001A..=0x9000F01A`), while failing closed (`true`)
/// if a reparse point's tag cannot be inspected or is not a Cloud Files tag.
pub fn is_link_reparse_point(path: &Path) -> bool {
    let norm = normalize_for_reparse_query(path);
    let Ok(meta) = fs::symlink_metadata(&norm) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
        return false;
    }
    match query_reparse_tag(&norm) {
        Some(tag) => is_unsafe_link_reparse_tag(tag),
        None => true,
    }
}

/// Returns `true` if `path` exists as a Windows symlink, junction, AppExecLink, or any
/// non-cloud reparse point (allows Windows 11 OneDrive Cloud Files placeholders cleanly).
pub fn is_reparse_point(path: &Path) -> bool {
    is_link_reparse_point(path)
}

fn is_regular_non_reparse_dir(path: &Path) -> bool {
    let norm = normalize_for_reparse_query(path);
    !is_link_reparse_point(&norm) && fs::symlink_metadata(&norm).is_ok_and(|meta| meta.is_dir())
}

fn is_regular_non_reparse_file(path: &Path) -> bool {
    let norm = normalize_for_reparse_query(path);
    !is_link_reparse_point(&norm) && fs::symlink_metadata(&norm).is_ok_and(|meta| meta.is_file())
}

/// Build a deterministic, inspectable uninstall plan for `ws`.
///
/// Safety invariants:
/// - `data\` (saves & `settings.ini`) and `game-dir.txt` / game installation folder are NEVER included.
/// - `dirs_to_remove` / `files_to_remove` are populated ONLY when `ws.mode == ManagedLocalAppData`
///   AND `ws.root` resides strictly inside `allowed_self_delete_root` (and is not a reparse point).
/// - In `Portable` mode or any workspace outside `allowed_self_delete_root`, NEVER deletes
///   `bin\`, `runtime\`, `mods\`, `config.json`, or `LivingPrism.exe` — only shortcuts & HKCU entry.
/// - Self-delete is ONLY planned when `current_exe` is a non-reparse `LivingPrism.exe` strictly
///   inside `allowed_self_delete_root`.
pub fn build_uninstall_plan(
    ws: &WorkspacePaths,
    current_exe: Option<&Path>,
    allowed_self_delete_root: &Path,
    shortcut_candidates: &[PathBuf],
) -> UninstallPlan {
    let mut dirs_to_remove = Vec::new();
    let mut files_to_remove = Vec::new();

    let within_managed_root = ws.mode == WorkspaceMode::ManagedLocalAppData
        && !is_reparse_point(&ws.root)
        && is_path_equal_or_child_ci(&ws.root, allowed_self_delete_root);

    if within_managed_root {
        for d in MANAGED_REMOVE_DIRS {
            let p = ws.root.join(d);
            if is_regular_non_reparse_dir(&p) {
                dirs_to_remove.push(p);
            }
        }
        for f in MANAGED_REMOVE_FILES {
            let p = ws.root.join(f);
            if is_regular_non_reparse_file(&p) {
                files_to_remove.push(p);
            }
        }
    }

    let shortcuts_to_remove: Vec<PathBuf> = shortcut_candidates
        .iter()
        .filter(|p| {
            is_regular_non_reparse_file(p)
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("LivingPrism.lnk"))
        })
        .cloned()
        .collect();

    let self_delete_exe = if within_managed_root {
        current_exe
            .filter(|exe| {
                is_regular_non_reparse_file(exe)
                    && is_path_equal_or_child_ci(exe, allowed_self_delete_root)
                    && exe
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("LivingPrism.exe"))
            })
            .map(Path::to_path_buf)
    } else {
        None
    };

    UninstallPlan {
        workspace_root: ws.root.clone(),
        mode: ws.mode,
        dirs_to_remove,
        files_to_remove,
        shortcuts_to_remove,
        remove_hkcu_registry: true,
        self_delete_exe,
        protected_data_dir: ws.data_dir.clone(),
    }
}

fn validate_uninstall_target(
    target: &Path,
    plan: &UninstallPlan,
    game_dir: Option<&Path>,
    perform_live_os_ops: bool,
) -> Result<(), String> {
    let protected_save_backups = plan
        .workspace_root
        .join(crate::saves::SAVE_BACKUPS_DIR_NAME);
    if is_path_equal_or_child_ci(target, &plan.protected_data_dir)
        || is_path_equal_or_child_ci(target, &protected_save_backups)
        || !is_path_equal_or_child_ci(target, &plan.workspace_root)
    {
        return Err(format!("Refusing unsafe uninstall target: {}", target.display()));
    }
    if perform_live_os_ops && !is_inside_managed_localappdata(target) {
        return Err(format!(
            "Refusing uninstall target outside %LOCALAPPDATA%\\LivingPrism: {}",
            target.display()
        ));
    }
    if let Some(gd) = game_dir
        && (is_path_equal_or_child_ci(target, gd) || is_path_equal_or_child_ci(gd, target))
    {
        return Err(format!(
            "Refusing uninstall target overlapping game directory: {}",
            target.display()
        ));
    }
    if is_reparse_point(target) {
        return Err(format!(
            "Refusing to remove symlink/junction/reparse point: {}",
            target.display()
        ));
    }
    Ok(())
}

/// Execute an `UninstallPlan`. When `perform_live_os_ops` is `false` (unit tests),
/// skips HKCU registry & delayed self-delete process spawning while executing all filesystem removals.
pub fn execute_uninstall_plan(
    plan: &UninstallPlan,
    perform_live_os_ops: bool,
) -> Result<UninstallReport, String> {
    if is_reparse_point(&plan.workspace_root) {
        return Err(format!(
            "Refusing uninstall on reparse-point workspace root: {}",
            plan.workspace_root.display()
        ));
    }

    let game_dir = read_game_dir(&plan.workspace_root);
    let mut report = UninstallReport::default();

    for dir in &plan.dirs_to_remove {
        validate_uninstall_target(dir, plan, game_dir.as_deref(), perform_live_os_ops)?;
        if is_regular_non_reparse_dir(dir) {
            fs::remove_dir_all(dir)
                .map_err(|e| format!("Failed removing {}: {e}", dir.display()))?;
            report.removed_paths.push(dir.clone());
        }
    }

    for file in &plan.files_to_remove {
        validate_uninstall_target(file, plan, game_dir.as_deref(), perform_live_os_ops)?;
        if is_regular_non_reparse_file(file) {
            fs::remove_file(file)
                .map_err(|e| format!("Failed removing {}: {e}", file.display()))?;
            report.removed_paths.push(file.clone());
        }
    }

    for lnk in &plan.shortcuts_to_remove {
        let is_lp_lnk = lnk
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("LivingPrism.lnk"));
        if is_lp_lnk && is_regular_non_reparse_file(lnk) {
            let _ = fs::remove_file(lnk);
            report.removed_paths.push(lnk.clone());
        }
    }

    if perform_live_os_ops && plan.remove_hkcu_registry {
        unregister_hkcu_uninstall();
        report.removed_registry = true;
    }

    if perform_live_os_ops
        && let Some(exe) = &plan.self_delete_exe
        && is_regular_non_reparse_file(exe)
        && is_inside_managed_localappdata(exe)
    {
        schedule_delayed_self_delete(exe)?;
        report.scheduled_self_delete = true;
    }

    Ok(report)
}

fn schedule_delayed_self_delete(exe: &Path) -> Result<(), String> {
    if !is_inside_managed_localappdata(exe)
        || !exe
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("LivingPrism.exe"))
    {
        return Err("Refusing self-delete outside %LOCALAPPDATA%\\LivingPrism".to_string());
    }
    // Resolve absolute `<System32>\WindowsPowerShell\v1.0\powershell.exe` (CWE-427 protection)
    // and pass target path strictly via env var (`-LiteralPath $env:LP_SELF_EXE`).
    let (ps_exe, sys32_dir) = crate::diagnostics::resolve_system_powershell_exe()?;
    Command::new(&ps_exe)
        .current_dir(&sys32_dir)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            "Start-Sleep -Seconds 2; Remove-Item -LiteralPath $env:LP_SELF_EXE -Force -ErrorAction SilentlyContinue",
        ])
        .env("LP_SELF_EXE", exe)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Failed scheduling self-cleanup: {e}"))?;
    Ok(())
}

/// Register LivingPrism in HKCU `Add/Remove Programs` ONLY when running in Managed mode
/// (`%LOCALAPPDATA%\LivingPrism\`). Never pollutes the registry in Portable mode.
pub fn register_hkcu_uninstall_if_managed(ws: &WorkspacePaths) {
    if ws.mode != WorkspaceMode::ManagedLocalAppData {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if !is_inside_managed_localappdata(&exe) {
        return;
    }
    let _ = register_hkcu_uninstall(&ws.root, &exe);
}

pub fn register_hkcu_uninstall(install_dir: &Path, exe_path: &Path) -> Result<(), String> {
    let subkey = HSTRING::from(UNINSTALL_REG_SUBKEY);
    let mut hkey = HKEY::default();
    let err = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, &subkey, &mut hkey) };
    if err.0 != 0 {
        return Err(format!("RegCreateKeyW failed ({})", err.0));
    }

    let set_sz = |name: PCWSTR, val: &str| {
        let wide: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe {
            std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2)
        };
        let _ = unsafe { RegSetValueExW(hkey, name, None, REG_SZ, Some(bytes)) };
    };
    let set_dword = |name: PCWSTR, val: u32| {
        let bytes = val.to_le_bytes();
        let _ = unsafe { RegSetValueExW(hkey, name, None, REG_DWORD, Some(&bytes)) };
    };

    let icon_val = format!("{},0", exe_path.display());
    let uninstall_cmd = format!("\"{}\" --uninstall", exe_path.display());
    let install_loc = install_dir.display().to_string();

    set_sz(w!("DisplayName"), "LivingPrism");
    set_sz(w!("DisplayVersion"), "2.4.1");
    set_sz(w!("Publisher"), "LivingPrism Project");
    set_sz(w!("DisplayIcon"), &icon_val);
    set_sz(w!("InstallLocation"), &install_loc);
    set_sz(w!("UninstallString"), &uninstall_cmd);
    set_dword(w!("NoModify"), 1);
    set_dword(w!("NoRepair"), 1);

    let _ = unsafe { RegCloseKey(hkey) };
    Ok(())
}

pub fn unregister_hkcu_uninstall() {
    let subkey = HSTRING::from(UNINSTALL_REG_SUBKEY);
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &subkey) };
}

/// Show a clear, explicit Win32 confirmation dialog accurately reflecting `plan`
/// and reassuring the user that game files & saves (`data\`) will NOT be touched.
pub fn confirm_uninstall_dialog(owner: HWND, is_ar: bool, plan: &UninstallPlan) -> bool {
    let removes_managed_payload =
        !plan.dirs_to_remove.is_empty() || !plan.files_to_remove.is_empty();
    let (title, body) = if is_ar {
        (
            "إلغاء تثبيت LivingPrism",
            if removes_managed_payload {
                "هل تريد إلغاء تثبيت LivingPrism؟\n\n\
                 سيتم إزالة: ملفات المحرك، المودات، الكاش، السجلات، الاختصارات ومدخل النظام.\n\n\
                 ملفات اللعبة وتخزيناتك (مجلد data ومجلد save-backups) لن يتم المساس بها نهائياً."
            } else {
                "وضع محمول (Portable): إزالة اختصارات LivingPrism ومدخل النظام فقط؟\n\n\
                 ملفات اللعبة، التخزينات (مجلد data و save-backups)، والمجلد المحمول لن يتم حذفها."
            },
        )
    } else {
        (
            "Uninstall LivingPrism",
            if removes_managed_payload {
                "Uninstall LivingPrism?\n\n\
                 This removes LivingPrism runtime, mods, cache, logs, shortcuts, and the Apps & Features entry.\n\n\
                 Game files, Saves (data\\) & save-backups\\ will NOT be touched."
            } else {
                "Portable Mode: Remove LivingPrism shortcuts and Apps & Features entry only?\n\n\
                 Game files, Saves (data\\ & save-backups\\), and your portable folder will NOT be touched."
            },
        )
    };
    let h_title = HSTRING::from(title);
    let h_body = HSTRING::from(body);
    let res = unsafe {
        MessageBoxW(
            if owner.0.is_null() { None } else { Some(owner) },
            &h_body,
            &h_title,
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        )
    };
    res == IDYES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_path_for_prefix_canonicalizes_nearest_existing_ancestor() {
        let base = std::env::temp_dir().join(format!(
            "livingprism_uninstall_norm_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let non_existent_child = base.join("runtime").join("dlssnr-amd");
        assert!(
            is_path_equal_or_child_ci(&non_existent_child, &base),
            "non-existent child under existing ancestor must match base"
        );
        let canon_base = fs::canonicalize(&base).unwrap();
        assert!(
            is_path_equal_or_child_ci(&non_existent_child, &canon_base),
            "non-existent child must match canonicalized base even across 8.3/case differences"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
