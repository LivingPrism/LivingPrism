//! Safe NVIDIA `DXCache` bloat rotation and stale `.old` cleanup for `LivingPrism`.
//!
//! Adapted from Kelvaroq (`0.3.1-test.46`, `GPL-3.0-or-later`) with LivingPrism's strict
//! fail-closed NTFS reparse-point safety guarantees:
//! - Strictly a 0-I/O no-op on AMD, Intel, and non-NVIDIA GPUs.
//! - Scans ONLY top-level regular files in `%LOCALAPPDATA%\NVIDIA\DXCache` matching the exact
//!   `LivingPrismEngine` executable stem/prefix — NEVER touches other games' NVIDIA caches,
//!   NEVER touches `.dxcache-shm` shared memory, and NEVER touches saves or subdirectories.
//! - RAM-tiered thresholds:
//!     * `<= 16 GiB` (or unknown) -> `8 GiB`
//!     * `<= 32 GiB`              -> `16 GiB`
//!     * `> 32 GiB`               -> `32 GiB`
//! - Never runs while `LivingPrismEngine.exe` / `larp.exe` is active.
//! - Never hard-deletes active cache files: safely rotates oversized files to `<name>.old`
//!   (falling back to `<name>.old2`..`<name>.old99` if `.old` already exists) and refreshes
//!   the rotated file's mtime so it is retained for 7 days before automatic pruning on a
//!   subsequent check.

use std::fs::{self, OpenOptions};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cache_prune::format_gb_short;
use crate::diagnostics::is_engine_process_running;
use crate::hardware::GpuVendor;
use crate::uninstall::is_link_reparse_point;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

pub const GIB_BYTES: u64 = 1024 * 1024 * 1024;
pub const DXCACHE_THRESHOLD_16G_BYTES: u64 = 8 * GIB_BYTES;
pub const DXCACHE_THRESHOLD_32G_BYTES: u64 = 16 * GIB_BYTES;
pub const DXCACHE_THRESHOLD_OVER_32G_BYTES: u64 = 32 * GIB_BYTES;
pub const DXCACHE_OLD_RETENTION_DAYS: u64 = 7;
pub const DXCACHE_OLD_RETENTION_SECS: u64 = DXCACHE_OLD_RETENTION_DAYS * 24 * 60 * 60;

const SIXTEEN_GIB_MB: u64 = 16 * 1024;
const THIRTY_TWO_GIB_MB: u64 = 32 * 1024;
const ENGINE_STEM_LOWER: &str = "livingprismengine";

/// Resolve the default Windows NVIDIA DirectX shader cache directory
/// (`%LOCALAPPDATA%\NVIDIA\DXCache`).
pub fn default_nvidia_dxcache_dir() -> Option<PathBuf> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        return Some(PathBuf::from(local).join("NVIDIA").join("DXCache"));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE")
        && !profile.is_empty()
    {
        return Some(
            PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("NVIDIA")
                .join("DXCache"),
        );
    }
    None
}

/// System-RAM-tiered per-file NVIDIA `DXCache` rotation threshold in bytes:
/// - `<= 16 GiB` (or unknown `0`) -> `8 GiB`
/// - `<= 32 GiB`                  -> `16 GiB`
/// - `> 32 GiB`                   -> `32 GiB`
pub fn dxcache_threshold_bytes(ram_total_mb: u64) -> u64 {
    if ram_total_mb <= SIXTEEN_GIB_MB {
        DXCACHE_THRESHOLD_16G_BYTES
    } else if ram_total_mb <= THIRTY_TWO_GIB_MB {
        DXCACHE_THRESHOLD_32G_BYTES
    } else {
        DXCACHE_THRESHOLD_OVER_32G_BYTES
    }
}

/// System-RAM-tiered per-file NVIDIA `DXCache` rotation threshold in whole GiB (`8`, `16`, `32`).
pub fn dxcache_threshold_gb(ram_total_mb: u64) -> u64 {
    dxcache_threshold_bytes(ram_total_mb) / GIB_BYTES
}

/// Strip a valid rotated suffix (`.old` or `.old2`..`.old99`, ASCII case-insensitive)
/// returning the base filename prior to `.old*`.
fn strip_old_suffix(file_name: &str) -> Option<&str> {
    let low = file_name.to_ascii_lowercase();
    let idx = low.rfind(".old")?;
    let tail = &low[idx + 4..];
    if tail.is_empty() {
        return Some(&file_name[..idx]);
    }
    // Only `.old2`..`.old99` (no `.old0`, `.old1`, leading zeros, or >= 100).
    if tail.len() > 2 || !tail.bytes().all(|b| b.is_ascii_digit()) || tail.starts_with('0') {
        return None;
    }
    let num: u32 = tail.parse().ok()?;
    if (2..=99).contains(&num) {
        Some(&file_name[..idx])
    } else {
        None
    }
}

/// Strictly match active `%LOCALAPPDATA%\NVIDIA\DXCache` filenames belonging to
/// `LivingPrismEngine` (exact engine executable stem/prefix followed by `_`, `-`, or `.`).
///
/// Rejects:
/// - Any other game's cache or unowned `<hash>.nvph` files
/// - NVIDIA shared-memory files (`*.dxcache-shm`, `*.shm`)
/// - Already-rotated `*.old` / `*.old<N>` files (matched by [`is_engine_dxcache_rotated_file`])
/// - Path separators, traversal (`..`), hidden dot-files, and non-cache binaries/configs/saves
pub fn is_engine_dxcache_file(file_name: &str) -> bool {
    if file_name.is_empty()
        || file_name.starts_with('.')
        || file_name.contains(['/', '\\', '\0'])
        || file_name.contains("..")
    {
        return false;
    }
    if strip_old_suffix(file_name).is_some() {
        return false;
    }

    let low = file_name.to_ascii_lowercase();
    for forbidden_ext in [
        ".dxcache-shm",
        ".shm",
        ".lock",
        ".tmp",
        ".exe",
        ".dll",
        ".pdb",
        ".ini",
        ".json",
        ".txt",
        ".log",
        ".sav",
        ".ps1",
        ".cmd",
        ".bat",
        ".lnk",
    ] {
        if low.ends_with(forbidden_ext) {
            return false;
        }
    }

    let Some(rest) = low.strip_prefix(ENGINE_STEM_LOWER) else {
        return false;
    };

    // Exact stem delimiter check (`LivingPrismEngine_...`, `LivingPrismEngine-...`,
    // `LivingPrismEngine.nvph`, `LivingPrismEngine.exe_...`, etc.).
    let after_delim = if let Some(after_exe) = rest.strip_prefix(".exe") {
        let Some(first) = after_exe.as_bytes().first().copied() else {
            return false;
        };
        if !matches!(first, b'_' | b'-' | b'.') {
            return false;
        }
        &after_exe[1..]
    } else {
        let Some(first) = rest.as_bytes().first().copied() else {
            return false;
        };
        if !matches!(first, b'_' | b'-' | b'.') {
            return false;
        }
        &rest[1..]
    };

    !after_delim.is_empty()
}

/// Strictly match rotated `LivingPrismEngine` DXCache backup files (`<engine_cache>.old`
/// or `<engine_cache>.old2`..`.old99`). Never matches other games' `.old` files.
pub fn is_engine_dxcache_rotated_file(file_name: &str) -> bool {
    let Some(base) = strip_old_suffix(file_name) else {
        return false;
    };
    is_engine_dxcache_file(base)
}

/// Read-only inspection summary of `LivingPrismEngine` files inside `%LOCALAPPDATA%\NVIDIA\DXCache`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NvidiaDxCacheStats {
    /// `true` strictly on NVIDIA GPUs; `false` on AMD/Intel/Other.
    pub applicable: bool,
    pub threshold_bytes: u64,
    pub active_files: usize,
    pub active_bytes: u64,
    pub largest_active_bytes: u64,
    pub oversized_files: usize,
    pub oversized_bytes: u64,
    pub rotated_old_files: usize,
    pub rotated_old_bytes: u64,
    pub stale_old_files: usize,
}

impl NvidiaDxCacheStats {
    pub fn threshold_gb(&self) -> u64 {
        self.threshold_bytes / GIB_BYTES
    }

    pub fn needs_rotation(&self) -> bool {
        self.applicable && self.oversized_files > 0
    }

    pub fn needs_maintenance(&self) -> bool {
        self.applicable && (self.oversized_files > 0 || self.stale_old_files > 0)
    }

    /// Concise bilingual diagnostics summary (`None` on AMD/Intel/Other GPUs).
    pub fn summary_line(&self, is_ar: bool) -> Option<String> {
        if !self.applicable {
            return None;
        }
        let cap_gb = self.threshold_gb();
        if self.oversized_files > 0 {
            let sz = format_gb_short(self.oversized_bytes);
            Some(if is_ar {
                format!(
                    "كاش NVIDIA DXCache: \u{2066}{sz}\u{2069} يتجاوز حد \u{2066}{cap_gb} GB\u{2069} ({} ملف) — اضغط إصلاح DXCache",
                    self.oversized_files
                )
            } else {
                format!(
                    "NVIDIA DXCache: {sz} exceeds {cap_gb} GB cap ({} file(s)) — rotate via Repair DXCache",
                    self.oversized_files
                )
            })
        } else if self.active_files > 0 || self.rotated_old_files > 0 {
            let sz = format_gb_short(self.active_bytes);
            Some(if is_ar {
                format!(
                    "كاش NVIDIA DXCache: \u{2066}{sz} / {cap_gb} GB\u{2069} ({} نشط · {} مؤرشف)",
                    self.active_files, self.rotated_old_files
                )
            } else {
                format!(
                    "NVIDIA DXCache: {sz} / {cap_gb} GB cap ({} active · {} rotated)",
                    self.active_files, self.rotated_old_files
                )
            })
        } else {
            Some(if is_ar {
                format!("كاش NVIDIA DXCache: \u{2066}0.00 GB / {cap_gb} GB\u{2069} (سليم)")
            } else {
                format!("NVIDIA DXCache: 0.00 GB / {cap_gb} GB cap (clean)")
            })
        }
    }

    /// Compact inline label for the Runtime & About header strip (`None` on non-NVIDIA).
    pub fn compact_label(&self, is_ar: bool) -> Option<String> {
        if !self.applicable {
            return None;
        }
        let cap_gb = self.threshold_gb();
        if self.oversized_files > 0 {
            let sz = format_gb_short(self.largest_active_bytes);
            Some(if is_ar {
                format!("\u{2066}DXCache: {sz} > {cap_gb} GB\u{2069} (ممتلئ)")
            } else {
                format!("DXCache: {sz} > {cap_gb} GB (oversized)")
            })
        } else {
            let sz = format_gb_short(self.active_bytes);
            Some(if is_ar {
                format!("\u{2066}DXCache: {sz} / {cap_gb} GB\u{2069}")
            } else {
                format!("DXCache: {sz} / {cap_gb} GB")
            })
        }
    }
}

/// Outcome of a safe NVIDIA `DXCache` rotation & 7-day `.old` cleanup pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NvidiaDxCacheRepairReport {
    pub skipped_non_nvidia: bool,
    pub skipped_engine_running: bool,
    pub skipped_unsafe_dir: bool,
    pub threshold_bytes: u64,
    /// `(original_name, rotated_name, size_bytes)` for each rotated active cache file.
    pub rotated_files: Vec<(String, String, u64)>,
    pub rotated_bytes: u64,
    /// `(pruned_name, size_bytes)` for each `.old*` file older than 7 days removed.
    pub pruned_old_files: Vec<(String, u64)>,
    pub pruned_old_bytes: u64,
    pub failed_files: usize,
}

impl NvidiaDxCacheRepairReport {
    pub fn changed(&self) -> bool {
        !self.rotated_files.is_empty() || !self.pruned_old_files.is_empty()
    }
}

fn is_stale_old_file(mtime: SystemTime, now: SystemTime) -> bool {
    now.duration_since(mtime)
        .is_ok_and(|age| age >= Duration::from_secs(DXCACHE_OLD_RETENTION_SECS))
}

/// Read-only inspection of `dir` using an explicit `threshold_bytes` (for deterministic testing).
/// Strictly a 0-I/O no-op on non-NVIDIA GPUs.
pub fn inspect_nvidia_dxcache_with_threshold_in(
    dir: &Path,
    vendor: GpuVendor,
    threshold_bytes: u64,
    now: SystemTime,
) -> NvidiaDxCacheStats {
    if vendor != GpuVendor::Nvidia {
        return NvidiaDxCacheStats::default();
    }
    let mut stats = NvidiaDxCacheStats {
        applicable: true,
        threshold_bytes,
        ..Default::default()
    };
    if is_link_reparse_point(dir) || !dir.is_dir() {
        return stats;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return stats;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let is_reparse = meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        if is_reparse && is_link_reparse_point(&path) {
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let len = meta.len();
        if is_engine_dxcache_file(&name) {
            stats.active_files = stats.active_files.saturating_add(1);
            stats.active_bytes = stats.active_bytes.saturating_add(len);
            if len > stats.largest_active_bytes {
                stats.largest_active_bytes = len;
            }
            if len > threshold_bytes {
                stats.oversized_files = stats.oversized_files.saturating_add(1);
                stats.oversized_bytes = stats.oversized_bytes.saturating_add(len);
            }
        } else if is_engine_dxcache_rotated_file(&name) {
            stats.rotated_old_files = stats.rotated_old_files.saturating_add(1);
            stats.rotated_old_bytes = stats.rotated_old_bytes.saturating_add(len);
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            if is_stale_old_file(mtime, now) {
                stats.stale_old_files = stats.stale_old_files.saturating_add(1);
            }
        }
    }

    stats
}

/// Read-only inspection of `dir` using RAM-tiered thresholds (`<=16G -> 8G`, `<=32G -> 16G`, `>32G -> 32G`).
/// Strictly a 0-I/O no-op on non-NVIDIA GPUs.
pub fn inspect_nvidia_dxcache_in(
    dir: &Path,
    vendor: GpuVendor,
    ram_total_mb: u64,
    now: SystemTime,
) -> NvidiaDxCacheStats {
    inspect_nvidia_dxcache_with_threshold_in(dir, vendor, dxcache_threshold_bytes(ram_total_mb), now)
}

/// Read-only inspection of `%LOCALAPPDATA%\NVIDIA\DXCache`.
/// Strictly a 0-I/O no-op on AMD/Intel/Other GPUs.
pub fn inspect_nvidia_dxcache(vendor: GpuVendor, ram_total_mb: u64) -> NvidiaDxCacheStats {
    if vendor != GpuVendor::Nvidia {
        return NvidiaDxCacheStats::default();
    }
    let Some(dir) = default_nvidia_dxcache_dir() else {
        return NvidiaDxCacheStats {
            applicable: true,
            threshold_bytes: dxcache_threshold_bytes(ram_total_mb),
            ..Default::default()
        };
    };
    inspect_nvidia_dxcache_in(&dir, vendor, ram_total_mb, SystemTime::now())
}

fn find_free_old_destination(dir: &Path, orig_name: &str) -> Option<(PathBuf, String)> {
    for n in 1u32..=99 {
        let candidate_name = if n == 1 {
            format!("{orig_name}.old")
        } else {
            format!("{orig_name}.old{n}")
        };
        let candidate_path = dir.join(&candidate_name);
        // Use `symlink_metadata` so even a dangling symlink at destination is never clobbered.
        if fs::symlink_metadata(&candidate_path).is_err() {
            return Some((candidate_path, candidate_name));
        }
    }
    None
}

/// Safely maintain `LivingPrismEngine` NVIDIA `DXCache` files inside `dir` with an explicit
/// `threshold_bytes` (for deterministic testing).
///
/// Safety guarantees:
/// - Strictly a 0-I/O no-op when `vendor != GpuVendor::Nvidia` or `engine_running == true`.
/// - Refuses symlink/junction `dir` fail-closed.
/// - Phase 1 prunes ONLY engine-owned `.old` / `.old<2..=99>` files older than 7 days.
/// - Phase 2 rotates ONLY engine-owned active files strictly exceeding `threshold_bytes`
///   to `<name>.old` (or `.old2`..`.old99`), NEVER hard-deleting active files, and updates
///   the rotated file's mtime to `now` so freshly rotated files are retained for 7 full days.
pub fn maintain_nvidia_dxcache_with_threshold_in(
    dir: &Path,
    vendor: GpuVendor,
    threshold_bytes: u64,
    engine_running: bool,
    now: SystemTime,
) -> NvidiaDxCacheRepairReport {
    if vendor != GpuVendor::Nvidia {
        return NvidiaDxCacheRepairReport {
            skipped_non_nvidia: true,
            ..Default::default()
        };
    }
    if engine_running {
        return NvidiaDxCacheRepairReport {
            skipped_engine_running: true,
            threshold_bytes,
            ..Default::default()
        };
    }
    if is_link_reparse_point(dir) {
        return NvidiaDxCacheRepairReport {
            skipped_unsafe_dir: true,
            threshold_bytes,
            ..Default::default()
        };
    }

    let mut report = NvidiaDxCacheRepairReport {
        threshold_bytes,
        ..Default::default()
    };
    if !dir.is_dir() {
        return report;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return report;
    };

    let mut stale_old: Vec<(PathBuf, String, u64)> = Vec::new();
    let mut oversized_active: Vec<(PathBuf, String, u64)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let is_reparse = meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        if is_reparse && is_link_reparse_point(&path) {
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let len = meta.len();
        if is_engine_dxcache_rotated_file(&name) {
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            if is_stale_old_file(mtime, now) {
                stale_old.push((path, name, len));
            }
        } else if is_engine_dxcache_file(&name) && len > threshold_bytes {
            oversized_active.push((path, name, len));
        }
    }

    stale_old.sort_by(|a, b| a.1.cmp(&b.1));
    oversized_active.sort_by(|a, b| a.1.cmp(&b.1));

    // Phase 1: Auto-prune engine `.old*` files older than 7 days BEFORE rotating active files
    // so a newly rotated file can never be deleted in the same maintenance pass.
    for (path, name, len) in stale_old {
        if is_link_reparse_point(&path) {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            report.pruned_old_bytes = report.pruned_old_bytes.saturating_add(len);
            report.pruned_old_files.push((name, len));
        } else {
            report.failed_files = report.failed_files.saturating_add(1);
        }
    }

    // Phase 2: Safely rotate oversized engine active files to `<name>.old` (never hard-delete).
    for (src_path, orig_name, len) in oversized_active {
        if is_link_reparse_point(&src_path) {
            continue;
        }
        let Some((dst_path, rotated_name)) = find_free_old_destination(dir, &orig_name) else {
            report.failed_files = report.failed_files.saturating_add(1);
            continue;
        };
        if fs::rename(&src_path, &dst_path).is_ok() {
            // Refresh mtime to rotation time so the 7-day retention window starts at rotation,
            // even if the active file had an older NTFS LastWriteTime.
            if let Ok(file) = OpenOptions::new().write(true).open(&dst_path) {
                let _ = file.set_modified(now);
            }
            report.rotated_bytes = report.rotated_bytes.saturating_add(len);
            report.rotated_files.push((orig_name, rotated_name, len));
        } else {
            report.failed_files = report.failed_files.saturating_add(1);
        }
    }

    report
}

/// Safely maintain `LivingPrismEngine` NVIDIA `DXCache` files inside `dir` using RAM-tiered thresholds.
pub fn maintain_nvidia_dxcache_in(
    dir: &Path,
    vendor: GpuVendor,
    ram_total_mb: u64,
    engine_running: bool,
    now: SystemTime,
) -> NvidiaDxCacheRepairReport {
    maintain_nvidia_dxcache_with_threshold_in(
        dir,
        vendor,
        dxcache_threshold_bytes(ram_total_mb),
        engine_running,
        now,
    )
}

/// Pre-launch & Repair entry point for `%LOCALAPPDATA%\NVIDIA\DXCache`.
/// Strictly a 0-I/O no-op on AMD/Intel/Other GPUs and whenever `LivingPrismEngine.exe` is running.
pub fn maintain_nvidia_dxcache(
    vendor: GpuVendor,
    ram_total_mb: u64,
) -> NvidiaDxCacheRepairReport {
    if vendor != GpuVendor::Nvidia {
        return NvidiaDxCacheRepairReport {
            skipped_non_nvidia: true,
            ..Default::default()
        };
    }
    let engine_running = is_engine_process_running();
    if engine_running {
        return NvidiaDxCacheRepairReport {
            skipped_engine_running: true,
            threshold_bytes: dxcache_threshold_bytes(ram_total_mb),
            ..Default::default()
        };
    }
    let Some(dir) = default_nvidia_dxcache_dir() else {
        return NvidiaDxCacheRepairReport {
            threshold_bytes: dxcache_threshold_bytes(ram_total_mb),
            ..Default::default()
        };
    };
    maintain_nvidia_dxcache_in(&dir, vendor, ram_total_mb, false, SystemTime::now())
}
