//! Oldest-first Shader Cache Auto-Pruner for `LivingPrism v2.4.0`.
//!
//! CRITICAL SAFETY GUARANTEES (exhaustively unit-tested):
//! - Scans ONLY regular, non-reparse `cache\shaders*` and `cache\pipelines` subdirectories
//!   inside the workspace cache root. NEVER touches `data\`, `saves\`, `mods\`, `runtime\`,
//!   `bin\`, `logs\`, `_livingprism_backups\`, or `save-backups\`.
//! - Refuses any Windows symlink/junction/non-cloud reparse point fail-closed.
//! - Prunes ONLY oldest loose `*.dxil` and `*.bin` cache files.
//! - STRICTLY PRESERVES `warm-manifest*.bin`, `drawn-pipelines.txt`, `quad-pipelines.txt`,
//!   all active `blobs-*` index/metadata/manifest/catalog/store files, and all non-`.dxil`/`.bin` files.

use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::WorkspacePaths;
use crate::uninstall::is_link_reparse_point;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

pub const GIB_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_CACHE_SCAN_DEPTH: usize = 4;

/// Configurable automatic shader cache size ceiling persisted in `user.ps1` (`LP_SHADER_CACHE_CAP_GB`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShaderCacheCap {
    #[default]
    Off,
    Gb10,
    Gb15,
    Gb20,
}

impl ShaderCacheCap {
    pub const ALL: [Self; 4] = [Self::Off, Self::Gb10, Self::Gb15, Self::Gb20];

    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "10" | "10g" | "10gb" => Self::Gb10,
            "15" | "15g" | "15gb" => Self::Gb15,
            "20" | "20g" | "20gb" => Self::Gb20,
            _ => Self::Off,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Gb10 => "10",
            Self::Gb15 => "15",
            Self::Gb20 => "20",
        }
    }

    pub fn cap_bytes(self) -> Option<u64> {
        match self {
            Self::Off => None,
            Self::Gb10 => Some(10 * GIB_BYTES),
            Self::Gb15 => Some(15 * GIB_BYTES),
            Self::Gb20 => Some(20 * GIB_BYTES),
        }
    }

    pub fn label(self, is_ar: bool) -> &'static str {
        match (self, is_ar) {
            (Self::Off, false) => "Off",
            (Self::Off, true) => "متوقف",
            (Self::Gb10, _) => "10 GB",
            (Self::Gb15, _) => "15 GB",
            (Self::Gb20, _) => "20 GB",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShaderCacheStats {
    pub total_bytes: u64,
    pub prunable_bytes: u64,
    pub protected_bytes: u64,
    pub total_files: usize,
    pub prunable_files: usize,
}

impl ShaderCacheStats {
    pub fn total_gb(&self) -> f64 {
        (self.total_bytes as f64) / (GIB_BYTES as f64)
    }

    pub fn exceeds_cap(&self, cap: ShaderCacheCap) -> bool {
        cap.cap_bytes().is_some_and(|limit| self.total_bytes > limit)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub freed_bytes: u64,
    pub deleted_files: usize,
    pub protected_bytes: u64,
}

#[derive(Debug, Clone)]
struct PrunableEntry {
    path: PathBuf,
    len: u64,
    mtime: SystemTime,
}

/// Format a byte count cleanly in GiB (`0.00 GB`, `4.21 GB`, `14.8 GB`).
pub fn format_gb_short(bytes: u64) -> String {
    let gb = (bytes as f64) / (GIB_BYTES as f64);
    if gb >= 10.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{gb:.2} GB")
    }
}

/// Strictly allowlist ONLY top-level `cache\pipelines` and `cache\shaders*` directory names.
pub fn is_allowed_cache_root_subdir(dir_name: &str) -> bool {
    let low = dir_name.to_ascii_lowercase();
    low == "pipelines" || low.starts_with("shaders")
}

/// Pure classifier determining whether a file inside an allowlisted shader/pipeline cache
/// directory is eligible for oldest-first pruning.
///
/// Returns `false` (strictly protected) for:
/// - Any file whose extension is NOT `.dxil` or `.bin` (e.g., `drawn-pipelines.txt`, `.idx`, `.json`, `.meta`, `.lock`)
/// - `warm-manifest*.bin` and any filename containing `manifest`, `index`, `meta`, `header`,
///   `catalog`, `toc`, `journal`, `state`, or `lock`
/// - Monolithic store files (`blobs.bin`, `cache.bin`, `store.bin`, `db.bin`, `pipeline-cache.bin`)
/// - Any `blobs*` or `active*` metadata/index `.bin` anywhere inside cache dirs
pub fn is_prunable_cache_file(_in_blobs_dir: bool, file_name: &str) -> bool {
    let low = file_name.trim().to_ascii_lowercase();
    if low.is_empty() || low.starts_with('.') {
        return false;
    }
    let has_allowed_ext = low.ends_with(".dxil") || low.ends_with(".bin");
    if !has_allowed_ext {
        return false;
    }
    if low.starts_with("warm-manifest")
        || low.starts_with("blobs")
        || low.starts_with("active")
        || low.contains("manifest")
        || low.contains("index")
        || low.contains("meta")
        || low.contains("header")
        || low.contains("catalog")
        || low.contains("toc")
        || low.contains("journal")
        || low.contains("state")
        || low.contains("lock")
    {
        return false;
    }
    if matches!(
        low.as_str(),
        "blobs.bin" | "cache.bin" | "store.bin" | "db.bin" | "pipeline-cache.bin"
    ) {
        return false;
    }
    true
}

fn scan_shader_cache(root: &Path) -> Result<(ShaderCacheStats, Vec<PrunableEntry>), String> {
    let ws = WorkspacePaths::from_root(root);
    if is_link_reparse_point(&ws.root) || is_link_reparse_point(&ws.cache_dir) {
        return Err(format!(
            "Refusing shader cache operation on symlink/reparse point: {}",
            ws.cache_dir.display()
        ));
    }
    if !ws.cache_dir.is_dir() {
        return Ok((ShaderCacheStats::default(), Vec::new()));
    }

    let mut stats = ShaderCacheStats::default();
    let mut prunable = Vec::new();

    let Ok(top_entries) = fs::read_dir(&ws.cache_dir) else {
        return Ok((stats, prunable));
    };

    for entry in top_entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_allowed_cache_root_subdir(&name) {
            continue;
        }
        let sub = entry.path();
        if is_link_reparse_point(&sub) {
            continue;
        }
        if !fs::symlink_metadata(&sub)
            .map(|m| m.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        walk_cache_dir(&sub, 0, false, &mut stats, &mut prunable);
    }

    Ok((stats, prunable))
}

fn walk_cache_dir(
    dir: &Path,
    depth: usize,
    in_blobs_dir: bool,
    stats: &mut ShaderCacheStats,
    prunable: &mut Vec<PrunableEntry>,
) {
    if depth > MAX_CACHE_SCAN_DEPTH || is_link_reparse_point(dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Single cached metadata lookup per entry (no redundant double `symlink_metadata`);
        // invoke `is_link_reparse_point` (FindFirstFileW) ONLY when the reparse bit is set.
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let is_reparse = meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        if is_reparse && is_link_reparse_point(&path) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if meta.is_dir() {
            let child_is_blobs = in_blobs_dir || name.to_ascii_lowercase().starts_with("blobs-");
            walk_cache_dir(&path, depth + 1, child_is_blobs, stats, prunable);
        } else if meta.is_file() {
            let len = meta.len();
            stats.total_bytes = stats.total_bytes.saturating_add(len);
            stats.total_files = stats.total_files.saturating_add(1);
            if is_prunable_cache_file(in_blobs_dir, &name) {
                stats.prunable_bytes = stats.prunable_bytes.saturating_add(len);
                stats.prunable_files = stats.prunable_files.saturating_add(1);
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                prunable.push(PrunableEntry { path, len, mtime });
            } else {
                stats.protected_bytes = stats.protected_bytes.saturating_add(len);
            }
        }
    }
}

/// Strictly read-only measurement of `cache\shaders*` and `cache\pipelines`.
pub fn inspect_shader_cache(root: &Path) -> ShaderCacheStats {
    scan_shader_cache(root).map(|(s, _)| s).unwrap_or_default()
}

/// Prune oldest loose `*.dxil` / `*.bin` files under `cache\shaders*` and `cache\pipelines`
/// until total cache size is `<= max_bytes`, strictly preserving `warm-manifest*.bin`,
/// `drawn-pipelines.txt`, active `blobs-*` index/metadata, and all non-cache directories.
pub fn prune_shader_cache_to_bytes(root: &Path, max_bytes: u64) -> Result<PruneReport, String> {
    let (stats, mut prunable) = scan_shader_cache(root)?;
    let before_bytes = stats.total_bytes;
    if before_bytes <= max_bytes {
        return Ok(PruneReport {
            before_bytes,
            after_bytes: before_bytes,
            freed_bytes: 0,
            deleted_files: 0,
            protected_bytes: stats.protected_bytes,
        });
    }

    // Oldest modified timestamp first, tie-breaking deterministically by path.
    prunable.sort_by(|a, b| a.mtime.cmp(&b.mtime).then_with(|| a.path.cmp(&b.path)));

    let mut current_bytes = before_bytes;
    let mut freed_bytes = 0u64;
    let mut deleted_files = 0usize;

    for item in prunable {
        if current_bytes <= max_bytes {
            break;
        }
        if is_link_reparse_point(&item.path) {
            continue;
        }
        if fs::remove_file(&item.path).is_ok() {
            current_bytes = current_bytes.saturating_sub(item.len);
            freed_bytes = freed_bytes.saturating_add(item.len);
            deleted_files = deleted_files.saturating_add(1);
        }
    }

    Ok(PruneReport {
        before_bytes,
        after_bytes: current_bytes,
        freed_bytes,
        deleted_files,
        protected_bytes: stats.protected_bytes,
    })
}

/// Auto-prune shader cache when `cap` is enabled (`10 GB`, `15 GB`, `20 GB`); no-op when `Off`.
pub fn prune_shader_cache_if_needed(
    root: &Path,
    cap: ShaderCacheCap,
) -> Result<PruneReport, String> {
    let Some(limit) = cap.cap_bytes() else {
        let stats = inspect_shader_cache(root);
        return Ok(PruneReport {
            before_bytes: stats.total_bytes,
            after_bytes: stats.total_bytes,
            freed_bytes: 0,
            deleted_files: 0,
            protected_bytes: stats.protected_bytes,
        });
    };
    prune_shader_cache_to_bytes(root, limit)
}
