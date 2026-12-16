//! Smart Save Auto-Detection, Ironclad Atomic-Safe Save Importer, and Rolling 10-Slot
//! Lockable Save Backup Manager for `LivingPrism v2.4.0`.
//!
//! HARD SAFETY GUARANTEES:
//! - Strictly copies ONLY the `data\7952987A\saves\` subtree — NEVER touches `settings.ini`,
//!   `menu_style.ini`, or copies crash dumps (`*.dmp`) / logs.
//! - Source directory is strictly READ-ONLY (never moved, modified, or deleted).
//! - Refuses all Windows symlinks, NTFS junctions, AppExecLinks, and unknown non-cloud reparse
//!   points (`is_link_reparse_point`), while allowing Windows 11 OneDrive Cloud Files folders
//!   (`IO_REPARSE_TAG_CLOUD_*` `0x9000001A..=0x9000F01A`).
//! - Destination & backup paths strictly refuse overlapping the read-only game directory (`game_dir`),
//!   while manual read-only import allows reading an old launcher's saves stored inside `game_dir`.
//! - Mandatory verified pre-import backup of existing LivingPrism saves into
//!   `_livingprism_backups\saves_pre_import_<unix_ts>\` BEFORE swapping staged saves into place,
//!   with automatic rollback on swap failure.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO, MessageBoxW,
};
use windows::core::HSTRING;

use crate::bundle::{Sha256Hasher, hex_encode_32};
use crate::config::{BACKUP_DIR_NAME, WorkspacePaths, atomic_write_bytes};
use crate::uninstall::{
    is_link_reparse_point, is_path_equal_or_child_ci, normalize_for_reparse_query,
};

pub const SAVE_TITLE_ID: &str = "7952987A";
pub const SAVE_PROFILE_DIR: &str = "0009000000000001";
pub const SAVE_CONTAINER_GUID: &str = "00000000-0000-0000-0000-00007952987a";
pub const SAVE_BACKUPS_DIR_NAME: &str = "save-backups";
pub const SAVE_BACKUP_LOCK_FILE: &str = ".locked";
pub const SAVE_BACKUP_HASH_FILE: &str = ".content_sha256";
pub const MAX_UNLOCKED_SAVE_BACKUPS: usize = 10;

const MAX_SCAN_DEPTH: usize = 6;
const MAX_SAVE_FILES: usize = 512;
const MAX_IMPORT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_RESOLVE_UP_LEVELS: usize = 4;
const MAX_RESOLVE_BFS_DEPTH: usize = 4;
const MAX_RESOLVE_BFS_DIRS: usize = 256;

static SAVE_BACKUP_SEQ: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveSummary {
    pub saves_dir: PathBuf,
    pub file_count: usize,
    pub total_bytes: u64,
    pub newest_mtime: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedSave {
    pub source_label: String,
    pub saves_dir: PathBuf,
    pub summary: SaveSummary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub files_copied: usize,
    pub total_bytes: u64,
    pub backup_dir: Option<PathBuf>,
    pub source_label: String,
}

/// Canonical saves path for a LivingPrism workspace (`<data_dir>\7952987A\saves`).
pub fn workspace_saves_dir(ws: &WorkspacePaths) -> PathBuf {
    ws.data_dir.join(SAVE_TITLE_ID).join("saves")
}

/// Inspect active saves in the current workspace (strictly read-only).
pub fn inspect_workspace_saves(ws: &WorkspacePaths) -> Option<SaveSummary> {
    inspect_saves_dir(&workspace_saves_dir(ws))
}

fn is_ignored_save_file(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.ends_with(".bak")
        || low.ends_with(".tmp")
        || low.ends_with(".dmp")
        || low.ends_with(".log")
        || matches!(
            low.as_str(),
            "settings.ini"
                | "menu_style.ini"
                | "desktop.ini"
                | "thumbs.db"
                | ".locked"
                | ".content_sha256"
        )
}

fn is_non_reparse_dir(path: &Path) -> bool {
    let norm = normalize_for_reparse_query(path);
    !is_link_reparse_point(&norm) && fs::symlink_metadata(&norm).is_ok_and(|m| m.is_dir())
}

fn is_non_reparse_file(path: &Path) -> bool {
    let norm = normalize_for_reparse_query(path);
    !is_link_reparse_point(&norm) && fs::symlink_metadata(&norm).is_ok_and(|m| m.is_file())
}

fn overlaps_game_dir(candidate: &Path, game_dir: Option<&Path>) -> bool {
    game_dir.is_some_and(|gd| {
        is_path_equal_or_child_ci(candidate, gd) || is_path_equal_or_child_ci(gd, candidate)
    })
}

/// Fail-closed check: returns `true` if `dir` is an unsafe link/reparse point (including a
/// dangling symlink!), fails `read_dir`, or contains any entry.
/// Returns `false` ONLY when `dir` does not exist or is a regular readable empty directory.
pub fn dir_has_any_entries(dir: &Path) -> bool {
    let norm = normalize_for_reparse_query(dir);
    if is_link_reparse_point(&norm) {
        return true;
    }
    if !norm.exists() {
        return false;
    }
    match fs::read_dir(&norm) {
        Ok(mut rd) => rd.next().is_some(),
        Err(_) => true,
    }
}

struct CollectedSaves {
    files: Vec<PathBuf>,
    total_bytes: u64,
    newest_mtime: SystemTime,
}

/// Collect relative paths of all regular, non-link, non-empty save files inside `saves_dir`.
///
/// Distinguishes:
/// - `Ok(Some(collected))` — valid save tree with 1..=512 regular non-empty save files
/// - `Ok(None)` — clean regular directory with 0 valid save files (no errors encountered)
/// - `Err(reason)` — link/reparse point, unreadable directory, depth > 6, or > 512 files (fail-closed!)
fn collect_save_files(saves_dir: &Path) -> Result<Option<CollectedSaves>, String> {
    let norm = normalize_for_reparse_query(saves_dir);
    if is_link_reparse_point(&norm) {
        return Err(format!(
            "Refusing symlink/reparse point: {}",
            saves_dir.display()
        ));
    }
    match fs::symlink_metadata(&norm) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(format!("Expected directory: {}", saves_dir.display()));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "Failed inspecting {}: {e}",
                saves_dir.display()
            ));
        }
    }

    let mut files: Vec<PathBuf> = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut newest: Option<SystemTime> = None;

    fn walk(
        base: &Path,
        cur: &Path,
        depth: usize,
        files: &mut Vec<PathBuf>,
        total_bytes: &mut u64,
        newest: &mut Option<SystemTime>,
    ) -> Result<(), String> {
        if depth > MAX_SCAN_DEPTH {
            return Err(format!(
                "Directory exceeds max save scan depth ({MAX_SCAN_DEPTH}): {}",
                cur.display()
            ));
        }
        let entries = fs::read_dir(cur)
            .map_err(|e| format!("Failed reading {}: {e}", cur.display()))?;
        for entry_res in entries {
            let entry =
                entry_res.map_err(|e| format!("Failed reading entry in {}: {e}", cur.display()))?;
            let p = entry.path();
            if is_link_reparse_point(&p) {
                return Err(format!(
                    "Refusing symlink/reparse point inside save tree: {}",
                    p.display()
                ));
            }
            let meta = fs::symlink_metadata(&p)
                .map_err(|e| format!("Failed reading metadata for {}: {e}", p.display()))?;
            if meta.is_dir() {
                walk(base, &p, depth + 1, files, total_bytes, newest)?;
            } else if meta.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_ignored_save_file(&name) {
                    continue;
                }
                let len = meta.len();
                if len == 0 {
                    continue;
                }
                if files.len() >= MAX_SAVE_FILES {
                    return Err(format!(
                        "Save tree exceeds safety limit ({MAX_SAVE_FILES} files)"
                    ));
                }
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                let rel = p
                    .strip_prefix(base)
                    .map_err(|_| "Failed computing relative save path".to_string())?
                    .to_path_buf();
                *total_bytes = total_bytes.saturating_add(len);
                *newest = Some(match *newest {
                    Some(prev) if prev >= mtime => prev,
                    _ => mtime,
                });
                files.push(rel);
            }
        }
        Ok(())
    }

    walk(&norm, &norm, 0, &mut files, &mut total_bytes, &mut newest)?;
    if files.is_empty() {
        return Ok(None);
    }
    Ok(Some(CollectedSaves {
        files,
        total_bytes,
        newest_mtime: newest.unwrap_or(UNIX_EPOCH),
    }))
}

/// Inspect a `saves` directory (strictly read-only, refusing reparse points, depth <= 6, <= 512 files).
/// Returns `None` if 0 valid non-empty save files are found or if inspection fails closed.
pub fn inspect_saves_dir(saves_dir: &Path) -> Option<SaveSummary> {
    let collected = collect_save_files(saves_dir).ok()??;
    Some(SaveSummary {
        saves_dir: saves_dir.to_path_buf(),
        file_count: collected.files.len(),
        total_bytes: collected.total_bytes,
        newest_mtime: collected.newest_mtime,
    })
}

/// Match Xbox/larp versioned save slot names (`v465`, `v1`, `v465.bin`, `v465.sav`, `v465.dat`).
/// Strictly rejects non-save extensions such as `v1.pdf`, `v2.mp4`, or `v2025.zip`.
pub fn is_version_slot_name(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    let (stem, ext_ok) = match low.split_once('.') {
        None => (low.as_str(), true),
        Some((s, ext)) => (s, matches!(ext, "bin" | "sav" | "dat")),
    };
    ext_ok
        && stem.starts_with('v')
        && (2..=6).contains(&stem.len())
        && stem[1..].bytes().all(|b| b.is_ascii_digit())
}

fn is_inner_save_segment(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low == SAVE_PROFILE_DIR
        || low == SAVE_CONTAINER_GUID
        || low.starts_with("sarc")
        || low.starts_with("player~")
        || low.starts_with("settingsprofile")
        || is_version_slot_name(&low)
}

fn has_direct_save_slot_entry(dir: &Path, allow_version_files: bool) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with("sarc")
            || name.starts_with("player~")
            || name.starts_with("settingsprofile")
        {
            return true;
        }
        allow_version_files && is_version_slot_name(&name) && is_non_reparse_file(&e.path())
    })
}

fn is_bfs_skipped_dir(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.starts_with(BACKUP_DIR_NAME)
        || low.starts_with("_backup_saves")
        || low == SAVE_BACKUPS_DIR_NAME
        || low.starts_with("blobs")
        || matches!(
            low.as_str(),
            ".git"
                | "target"
                | "cache"
                | "shaders"
                | "shader-replace"
                | "node_modules"
                | "$recycle.bin"
                | "system volume information"
                | "windows"
                | "program files"
                | "program files (x86)"
                | "programdata"
        )
}

fn check_chain_no_reparse(base: &Path, rels: &[&str]) -> Option<PathBuf> {
    if !is_non_reparse_dir(base) {
        return None;
    }
    let mut cur = base.to_path_buf();
    for seg in rels {
        cur.push(seg);
        if !is_non_reparse_dir(&cur) {
            return None;
        }
    }
    Some(cur)
}

/// Walk upward up to 4 parent levels when the user selected an inner save directory
/// (e.g. `0009000000000001`, `00000000-0000-0000-0000-00007952987a`, `Player~...`, `SARC...`, `v465`).
///
/// ONLY promotes to an ancestor actually named `"saves"` (case-insensitive). If no `"saves"`
/// ancestor exists, stops at `0009000000000001` (or `00000000-0000-0000-0000-00007952987a`) —
/// NEVER promoting an arbitrary parent folder such as `Desktop` or `Downloads`!
fn resolve_saves_upward(picked: &Path) -> Option<PathBuf> {
    resolve_saves_upward_with(picked, is_non_reparse_dir, |p| {
        inspect_saves_dir(p).is_some()
    })
}

fn resolve_saves_upward_with(
    picked: &Path,
    is_valid_dir: impl Fn(&Path) -> bool,
    has_valid_saves: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let picked_name = picked.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let picked_low = picked_name.to_ascii_lowercase();
    if picked_low == "saves" {
        return None;
    }
    let picked_is_inner = is_inner_save_segment(picked_name);

    let mut profile_anc: Option<PathBuf> = if picked_low == SAVE_PROFILE_DIR {
        Some(picked.to_path_buf())
    } else {
        None
    };
    let mut container_anc: Option<PathBuf> = if picked_low == SAVE_CONTAINER_GUID {
        Some(picked.to_path_buf())
    } else {
        None
    };

    let mut cur = picked.parent();
    for _ in 0..MAX_RESOLVE_UP_LEVELS {
        let Some(anc) = cur else {
            break;
        };
        if !is_valid_dir(anc) {
            break;
        }
        let anc_name = anc.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let anc_low = anc_name.to_ascii_lowercase();

        if anc_low == SAVE_PROFILE_DIR && profile_anc.is_none() {
            profile_anc = Some(anc.to_path_buf());
        } else if anc_low == SAVE_CONTAINER_GUID && container_anc.is_none() {
            container_anc = Some(anc.to_path_buf());
        }

        if anc_low == "saves"
            && (picked_is_inner
                || profile_anc.is_some()
                || container_anc.is_some()
                || has_valid_saves(picked))
            && has_valid_saves(anc)
        {
            return Some(anc.to_path_buf());
        }

        cur = anc.parent();
    }

    if let Some(prof) = profile_anc
        && has_valid_saves(&prof)
    {
        return Some(prof);
    }
    if let Some(cont) = container_anc
        && has_valid_saves(&cont)
    {
        return Some(cont);
    }
    None
}

/// Flexibly resolve a user-picked folder to a validated `saves` directory (strictly READ-ONLY):
/// - Direct standard layouts under `picked`: `data\7952987A\saves`, `7952987A\saves`, `saves`
/// - Upward walk (up to 4 levels) when clicking inside `0009000000000001`, `00000000-...`,
///   `Player~*`, `SARC*`, `SettingsProfile*`, or `v465` (never promoting arbitrary parents like `Desktop`)
/// - Direct profile/container child (`picked\0009000000000001` or `picked\00000000-...`) or loose
///   save folder (`SARC*`/`Player~*`/`SettingsProfile*`/`v465`)
/// - Bounded downward BFS (up to 4 levels deep, capped at 256 directories) prioritizing Title-ID
///   verified `data\7952987A\saves` and choosing newest `mtime` among equal-priority matches
///
/// Allows Windows 11 OneDrive Cloud Files folders (`IO_REPARSE_TAG_CLOUD_*`) and read-only import
/// even if an old launcher sits inside `game_dir`, while strictly refusing symlinks, NTFS junctions,
/// AppExecLinks, and unknown non-cloud reparse points (including trailing `\` / `\.` bypasses).
pub fn resolve_saves_dir(picked: &Path, _game_dir: Option<&Path>) -> Option<PathBuf> {
    let picked = normalize_for_reparse_query(picked);
    if !is_non_reparse_dir(&picked) {
        return None;
    }

    // 1. Direct standard nested candidates under `picked`.
    let nested_candidates: [&[&str]; 6] = [
        &["data", SAVE_TITLE_ID, "saves"],
        &[SAVE_TITLE_ID, "saves"],
        &["runtime", "data", SAVE_TITLE_ID, "saves"],
        &["user", "data", SAVE_TITLE_ID, "saves"],
        &["userdata", SAVE_TITLE_ID, "saves"],
        &["saves"],
    ];
    for rels in nested_candidates {
        if let Some(cand) = check_chain_no_reparse(&picked, rels)
            && inspect_saves_dir(&cand).is_some()
        {
            return Some(cand);
        }
    }

    // 2. If `picked` itself is named `saves` and holds valid saves, keep it directly.
    if picked
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("saves"))
        && inspect_saves_dir(&picked).is_some()
    {
        return Some(picked);
    }

    // 3. Upward walk (up to 4 levels) when the player clicked inside the save profile/slot tree.
    //    NEVER promotes to an arbitrary non-`"saves"` parent (such as Desktop or Downloads).
    if let Some(anc) = resolve_saves_upward(&picked) {
        return Some(anc);
    }

    // 4. Direct child profile/container markers (resolve strictly to the child, NEVER to an
    //    arbitrary parent like `Desktop`!), or loose `SARC*` / `Player~*` / `SettingsProfile*` / `v465` folder.
    let direct_profile = picked.join(SAVE_PROFILE_DIR);
    if is_non_reparse_dir(&direct_profile) && inspect_saves_dir(&direct_profile).is_some() {
        return Some(direct_profile);
    }
    let direct_container = picked.join(SAVE_CONTAINER_GUID);
    if is_non_reparse_dir(&direct_container) && inspect_saves_dir(&direct_container).is_some() {
        return Some(direct_container);
    }
    let picked_name_low = picked
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if (picked_name_low.starts_with("player~")
        || picked_name_low.starts_with("sarc")
        || picked_name_low.starts_with("settingsprofile")
        || has_direct_save_slot_entry(&picked, true))
        && inspect_saves_dir(&picked).is_some()
    {
        return Some(picked);
    }

    // 5. Bounded downward BFS up to 4 levels deep (capped at 256 visited dirs so picking `C:\` never hangs).
    //    All candidates — including Priority 4 (`data\7952987A\saves`) — pass through `consider()`
    //    so newest `mtime` always wins among equal-priority matches.
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    queue.push_back((picked, 0));
    let mut visited: usize = 1;
    let mut best: Option<(u8, SystemTime, PathBuf)> = None;

    let mut consider = |priority: u8, cand: PathBuf, summary: SaveSummary| {
        let replace = match &best {
            None => true,
            Some((bp, bm, _)) => priority > *bp || (priority == *bp && summary.newest_mtime > *bm),
        };
        if replace {
            best = Some((priority, summary.newest_mtime, cand));
        }
    };

    while let Some((dir, depth)) = queue.pop_front() {
        if depth > 0 {
            let mut matched_title_chain = false;
            for rels in [&["data", SAVE_TITLE_ID, "saves"][..], &[SAVE_TITLE_ID, "saves"][..]] {
                if let Some(cand) = check_chain_no_reparse(&dir, rels)
                    && let Some(sum) = inspect_saves_dir(&cand)
                {
                    consider(4, cand, sum);
                    matched_title_chain = true;
                    break;
                }
            }
            if matched_title_chain {
                continue;
            }

            let dir_name_low = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let dir_is_saves = dir_name_low == "saves";
            let child_profile = dir.join(SAVE_PROFILE_DIR);
            let child_container = dir.join(SAVE_CONTAINER_GUID);
            let has_child_profile = is_non_reparse_dir(&child_profile);
            let has_child_container = is_non_reparse_dir(&child_container);

            if dir_is_saves && (has_child_profile || has_child_container) {
                if let Some(sum) = inspect_saves_dir(&dir) {
                    consider(3, dir, sum);
                    continue;
                }
            } else if has_child_profile {
                // Non-"saves" parent: resolve strictly to `0009000000000001` child, NEVER the parent!
                if let Some(sum) = inspect_saves_dir(&child_profile) {
                    consider(2, child_profile, sum);
                    continue;
                }
            } else if has_child_container {
                // Non-"saves" parent: resolve strictly to container GUID child, NEVER the parent!
                if let Some(sum) = inspect_saves_dir(&child_container) {
                    consider(2, child_container, sum);
                    continue;
                }
            } else if dir_name_low == SAVE_PROFILE_DIR || dir_name_low == SAVE_CONTAINER_GUID {
                if let Some(sum) = inspect_saves_dir(&dir) {
                    consider(2, dir, sum);
                    continue;
                }
            } else if (dir_is_saves || has_direct_save_slot_entry(&dir, false))
                && let Some(sum) = inspect_saves_dir(&dir)
            {
                consider(1, dir, sum);
                continue;
            }
        }

        if depth >= MAX_RESOLVE_BFS_DEPTH || visited >= MAX_RESOLVE_BFS_DIRS {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<(String, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if is_bfs_skipped_dir(&name) {
                    return None;
                }
                let p = e.path();
                if !is_non_reparse_dir(&p) {
                    return None;
                }
                Some((name.to_ascii_lowercase(), p))
            })
            .collect();
        children.sort_by(|a, b| a.0.cmp(&b.0));

        for (_, child) in children {
            if visited >= MAX_RESOLVE_BFS_DIRS {
                break;
            }
            visited += 1;
            queue.push_back((child, depth + 1));
        }
    }

    best.map(|(_, _, p)| p)
}

/// Stricter Title-ID-verified resolver used ONLY by automatic external save discovery to prevent
/// cross-game false positives (never accepts generic `<cand>\saves\` lacking title profile markers).
fn resolve_auto_discovered_saves_dir(cand: &Path, game_dir: Option<&Path>) -> Option<PathBuf> {
    if !is_non_reparse_dir(cand) || overlaps_game_dir(cand, game_dir) {
        return None;
    }

    // Title-ID verified paths: `<cand>\data\7952987A\saves`, `<cand>\7952987A\saves`,
    // plus nested runner layouts (`runtime\data\...`, `user\data\...`, `userdata\...`).
    for rels in [
        &["data", SAVE_TITLE_ID, "saves"][..],
        &[SAVE_TITLE_ID, "saves"][..],
        &["runtime", "data", SAVE_TITLE_ID, "saves"][..],
        &["user", "data", SAVE_TITLE_ID, "saves"][..],
        &["userdata", SAVE_TITLE_ID, "saves"][..],
    ] {
        if let Some(sdir) = check_chain_no_reparse(cand, rels)
            && !overlaps_game_dir(&sdir, game_dir)
            && inspect_saves_dir(&sdir).is_some()
        {
            return Some(sdir);
        }
    }

    // `<cand>\saves` accepted ONLY when it contains the title's save profile/container marker.
    if let Some(sdir) = check_chain_no_reparse(cand, &["saves"])
        && !overlaps_game_dir(&sdir, game_dir)
        && (is_non_reparse_dir(&sdir.join(SAVE_PROFILE_DIR))
            || is_non_reparse_dir(&sdir.join(SAVE_CONTAINER_GUID)))
        && inspect_saves_dir(&sdir).is_some()
    {
        return Some(sdir);
    }

    None
}

fn is_excluded_scan_folder(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.starts_with(BACKUP_DIR_NAME)
        || low.starts_with("_backup_saves")
        || low == SAVE_BACKUPS_DIR_NAME
        || low == ".git"
        || low == "target"
}

fn matches_known_appdata_launcher(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.starts_with("larp")
        || low.starts_with("vodka")
        || low.starts_with("legend")
        || low.starts_with("victory")
        || low.starts_with("kelvaroq")
        || low.starts_with("xsemu")
        || low.starts_with("livingprism")
}

/// Produce a clean human-friendly source name (`Larp`, `VODKA`, `Legend`, `VIctory`, `Kelvaroq`, `XSEmu`, or folder name).
pub fn infer_source_label(picked_or_root: &Path, resolved_saves: &Path) -> String {
    // Walk upward from `resolved_saves` skipping `saves`, `7952987A`, `data`, and runner subdirs.
    let mut cur = Some(resolved_saves);
    let mut best_name: Option<String> = None;
    while let Some(p) = cur {
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            let low = name.to_ascii_lowercase();
            if low != "saves"
                && low != "7952987a"
                && low != "data"
                && low != "runtime"
                && low != "user"
                && low != "userdata"
                && low != SAVE_PROFILE_DIR
                && low != SAVE_CONTAINER_GUID
            {
                best_name = Some(name.to_string());
                break;
            }
        }
        cur = p.parent();
    }

    let raw = best_name.unwrap_or_else(|| {
        picked_or_root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("External")
            .to_string()
    });
    let low = raw.to_ascii_lowercase();
    if low == "larp" || low.starts_with("larp-") || low.starts_with("larp_") || low.starts_with("larp ") {
        if low == "larp" {
            "Larp".to_string()
        } else {
            raw
        }
    } else if low.starts_with("vodka") {
        if low == "vodka" {
            "VODKA".to_string()
        } else {
            raw
        }
    } else if low.starts_with("legend") {
        if low == "legend" {
            "Legend".to_string()
        } else {
            raw
        }
    } else if low.starts_with("victory") {
        if low == "victory" {
            "VIctory".to_string()
        } else {
            raw
        }
    } else if low.starts_with("kelvaroq") {
        if low == "kelvaroq" {
            "Kelvaroq".to_string()
        } else {
            raw
        }
    } else if low.starts_with("xsemu") {
        if low == "xsemu" {
            "XSEmu".to_string()
        } else if low == "xsemulauncher" {
            "XSEmuLauncher".to_string()
        } else {
            raw
        }
    } else {
        raw
    }
}

fn canonical_key(p: &Path) -> String {
    let resolved = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = resolved.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Fast, bounded read-only auto-discovery of external saves across:
/// - Sibling folders of `ws.root` (1-level parent scan: `..\Larp`, `..\VODKA*`, `..\Legend*`, `..\VIctory*`, etc.)
/// - Sibling folders of `game_dir` (1-level parent scan)
/// - Targeted `%LOCALAPPDATA%` & `%APPDATA%` launcher folders (`Larp*`, `VODKA*`, `Legend*`, `VIctory*`)
///
/// Excludes `ws.root`'s own saves, `_livingprism_backups`, `_backup_saves*`, and `game_dir`.
/// Sorted newest `mtime` first.
pub fn discover_external_saves(
    ws: &WorkspacePaths,
    game_dir: Option<&Path>,
) -> Vec<DetectedSave> {
    let mut appdata_roots = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        appdata_roots.push(PathBuf::from(local));
    }
    if let Some(roaming) = std::env::var_os("APPDATA")
        && !roaming.is_empty()
    {
        appdata_roots.push(PathBuf::from(roaming));
    }
    discover_external_saves_with_roots(ws, game_dir, &appdata_roots)
}

/// Deterministic, sandbox-testable discovery entrypoint allowing tests to supply isolated
/// `appdata_roots` without touching the real host user profile.
pub fn discover_external_saves_with_roots(
    ws: &WorkspacePaths,
    game_dir: Option<&Path>,
    appdata_roots: &[PathBuf],
) -> Vec<DetectedSave> {
    let own_saves = workspace_saves_dir(ws);
    let own_saves_key = canonical_key(&own_saves);
    let appdata_keys: HashSet<String> = appdata_roots.iter().map(|p| canonical_key(p)).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut results: Vec<DetectedSave> = Vec::new();

    let mut candidate_roots: Vec<PathBuf> = Vec::new();

    // 1. Sibling directories of `ws.root` (1-level scan) — SKIP if `ws.root.parent()` is an
    //    AppData root because Loop #3 already scans `appdata_roots` with `matches_known_appdata_launcher`.
    if let Some(parent) = ws.root.parent()
        && !appdata_keys.contains(&canonical_key(parent))
        && is_non_reparse_dir(parent)
        && let Ok(entries) = fs::read_dir(parent)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_excluded_scan_folder(&name) || !is_non_reparse_dir(&p) {
                continue;
            }
            if is_path_equal_or_child_ci(&p, &ws.root) || is_path_equal_or_child_ci(&ws.root, &p) {
                continue;
            }
            candidate_roots.push(p);
        }
    }

    // 2. Sibling directories of `game_dir` (never scan inside the read-only `game_dir` itself!)
    if let Some(gd) = game_dir
        && let Some(gd_parent) = gd.parent()
        && !appdata_keys.contains(&canonical_key(gd_parent))
        && is_non_reparse_dir(gd_parent)
        && let Ok(entries) = fs::read_dir(gd_parent)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_excluded_scan_folder(&name) || !is_non_reparse_dir(&p) {
                continue;
            }
            if overlaps_game_dir(&p, Some(gd)) || is_path_equal_or_child_ci(&p, &ws.root) {
                continue;
            }
            candidate_roots.push(p);
        }
    }

    // 3. Targeted `%LOCALAPPDATA%` / `%APPDATA%` launcher folders
    for base in appdata_roots {
        if !is_non_reparse_dir(base) {
            continue;
        }
        if let Ok(entries) = fs::read_dir(base) {
            for entry in entries.flatten() {
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_excluded_scan_folder(&name)
                    || !matches_known_appdata_launcher(&name)
                    || !is_non_reparse_dir(&p)
                {
                    continue;
                }
                if is_path_equal_or_child_ci(&p, &ws.root) {
                    continue;
                }
                candidate_roots.push(p);
            }
        }
    }

    for cand in candidate_roots {
        // Strict Title-ID / profile-marker resolver prevents cross-game false positives.
        let Some(saves_dir) = resolve_auto_discovered_saves_dir(&cand, game_dir) else {
            continue;
        };
        let key = canonical_key(&saves_dir);
        if key == own_saves_key
            || is_path_equal_or_child_ci(&saves_dir, &own_saves)
            || is_path_equal_or_child_ci(&own_saves, &saves_dir)
            || !seen.insert(key)
        {
            continue;
        }
        let Some(summary) = inspect_saves_dir(&saves_dir) else {
            continue;
        };
        let source_label = infer_source_label(&cand, &saves_dir);
        results.push(DetectedSave {
            source_label,
            saves_dir,
            summary,
        });
    }

    results.sort_by(|a, b| {
        b.summary
            .newest_mtime
            .cmp(&a.summary.newest_mtime)
            .then_with(|| b.summary.file_count.cmp(&a.summary.file_count))
            .then_with(|| a.source_label.cmp(&b.source_label))
    });
    results
}

fn copy_save_tree(src_root: &Path, dst_root: &Path) -> Result<(usize, u64), String> {
    let collected = collect_save_files(src_root)?
        .ok_or_else(|| format!("No valid save files found in {}", src_root.display()))?;
    if collected.total_bytes > MAX_IMPORT_BYTES {
        return Err(format!(
            "Save folder exceeds safety limit ({} MB > 512 MB)",
            collected.total_bytes / (1024 * 1024)
        ));
    }

    fs::create_dir_all(dst_root)
        .map_err(|e| format!("Failed creating {}: {e}", dst_root.display()))?;

    let mut copied = 0usize;
    let mut copied_bytes = 0u64;
    for rel in collected.files {
        let src = src_root.join(&rel);
        if !is_non_reparse_file(&src) {
            return Err(format!(
                "Refusing symlink/reparse point during save copy: {}",
                src.display()
            ));
        }
        let dst = dst_root.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
        }
        let n = fs::copy(&src, &dst).map_err(|e| {
            format!(
                "Failed copying save file {} -> {}: {e}",
                src.display(),
                dst.display()
            )
        })?;
        copied += 1;
        copied_bytes = copied_bytes.saturating_add(n);
    }

    Ok((copied, copied_bytes))
}

/// Resilient Windows directory rename retrying up to 8 x 35 ms on transient AV/indexer locks
/// (`ERROR_ACCESS_DENIED = 5`, `ERROR_SHARING_VIOLATION = 32`, `PermissionDenied`).
fn rename_dir_with_retry(from: &Path, to: &Path) -> Result<(), io::Error> {
    const MAX_ATTEMPTS: usize = 8;
    for attempt in 0..MAX_ATTEMPTS {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let transient = e.kind() == io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(5) | Some(32));
                if transient && attempt + 1 < MAX_ATTEMPTS {
                    thread::sleep(Duration::from_millis(35));
                    continue;
                }
                return Err(e);
            }
        }
    }
    fs::rename(from, to)
}

fn next_pre_import_backup_dir(ws: &WorkspacePaths) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seq = SAVE_BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = ws.root.join(BACKUP_DIR_NAME);
    let first = base.join(format!("saves_pre_import_{ts}"));
    if !first.exists() {
        first
    } else {
        base.join(format!("saves_pre_import_{ts}_{seq}"))
    }
}

/// Compute the canonical destination subdirectory inside `stage_dir` based on `src_saves`'s
/// structure so imported saves ALWAYS land under valid GTA VI layout:
/// `data\7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\...`.
fn compute_stage_target(stage_dir: &Path, src_saves: &Path) -> PathBuf {
    if is_non_reparse_dir(&src_saves.join(SAVE_PROFILE_DIR)) {
        return stage_dir.to_path_buf();
    }

    let folder_name = src_saves.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let folder_low = folder_name.to_ascii_lowercase();

    if folder_low == SAVE_PROFILE_DIR
        || is_non_reparse_dir(&src_saves.join(SAVE_CONTAINER_GUID))
    {
        return stage_dir.join(SAVE_PROFILE_DIR);
    }

    if folder_low == SAVE_CONTAINER_GUID {
        return stage_dir.join(SAVE_PROFILE_DIR).join(SAVE_CONTAINER_GUID);
    }

    if folder_low.starts_with("player~")
        || folder_low.starts_with("sarc")
        || folder_low.starts_with("settingsprofile")
    {
        return stage_dir
            .join(SAVE_PROFILE_DIR)
            .join(SAVE_CONTAINER_GUID)
            .join(folder_name);
    }

    if has_direct_save_slot_entry(src_saves, true) {
        return stage_dir.join(SAVE_PROFILE_DIR).join(SAVE_CONTAINER_GUID);
    }

    stage_dir.to_path_buf()
}

/// Ironclad atomic-safe save importer:
/// 1. Validates `src_saves = resolve_saves_dir(picked_src, game_dir)` (refuses self/overlap/reparse/empty).
/// 2. Verifies destination & backup roots are non-reparse and do not overlap `game_dir`.
/// 3. If `<ws>\data\7952987A\saves` is non-empty, requires full verified pre-import backup into
///    `<ws>\_livingprism_backups\saves_pre_import_<unix_ts>\` (failing closed if uninspectable).
/// 4. Stages a strictly read-only copy of `src_saves` into a unique PID+timestamp staging directory.
/// 5. Atomically swaps staged dir into `<ws>\data\7952987A\saves` with Windows lock retries and
///    automatic rollback on error (never modifies `settings.ini`, `menu_style.ini`, or source).
pub fn import_saves_from(
    ws: &WorkspacePaths,
    picked_src: &Path,
    game_dir: Option<&Path>,
) -> Result<ImportReport, String> {
    let src_saves = resolve_saves_dir(picked_src, game_dir).ok_or_else(|| {
        "No valid save files found in the selected folder (expected data\\7952987A\\saves or saves\\)."
            .to_string()
    })?;

    let dst_title = ws.data_dir.join(SAVE_TITLE_ID);
    let dst_saves = dst_title.join("saves");
    let backups_root = ws.root.join(BACKUP_DIR_NAME);

    if is_link_reparse_point(&ws.root)
        || is_link_reparse_point(&ws.data_dir)
        || is_link_reparse_point(&dst_title)
        || is_link_reparse_point(&dst_saves)
        || is_link_reparse_point(&backups_root)
    {
        return Err(
            "Refusing save import: destination or backup path contains a symlink or reparse point."
                .to_string(),
        );
    }

    if overlaps_game_dir(&dst_saves, game_dir) || overlaps_game_dir(&backups_root, game_dir) {
        return Err(
            "Refusing save import: destination or backup path overlaps the read-only game directory."
                .to_string(),
        );
    }

    if is_path_equal_or_child_ci(&src_saves, &dst_saves)
        || is_path_equal_or_child_ci(&dst_saves, &src_saves)
    {
        return Err("Selected save folder is already this workspace's active saves folder."
            .to_string());
    }

    let src_collected = collect_save_files(&src_saves)?
        .ok_or_else(|| "Selected save folder contains 0 valid save files.".to_string())?;
    if src_collected.total_bytes > MAX_IMPORT_BYTES {
        return Err("Selected save folder exceeds the 512 MB safety limit.".to_string());
    }

    let source_label = infer_source_label(picked_src, &src_saves);

    // Step 1: Mandatory fail-closed pre-import backup if `dst_saves` contains ANY entries.
    // Never run unbacked-up removal on a non-empty `saves\` directory!
    let backup_dir = if dst_saves.exists() && dir_has_any_entries(&dst_saves) {
        let existing = match collect_save_files(&dst_saves) {
            Ok(Some(c)) => c,
            Ok(None) => {
                return Err(
                    "Refusing save import: existing saves folder is non-empty with unrecognized files; back it up manually before replacing."
                        .to_string(),
                );
            }
            Err(e) => {
                return Err(format!(
                    "Refusing save import: existing saves could not be safely inspected for backup ({e})."
                ));
            }
        };
        let bdir = next_pre_import_backup_dir(ws);
        let (b_count, _) = copy_save_tree(&dst_saves, &bdir)
            .map_err(|e| format!("Pre-import backup failed (import aborted safely): {e}"))?;
        if b_count != existing.files.len() {
            return Err(format!(
                "Pre-import backup verification mismatch ({b_count} vs {}); import aborted safely.",
                existing.files.len()
            ));
        }
        Some(bdir)
    } else {
        None
    };

    // Step 2: Stage source save files into a unique PID+timestamp directory inside `<data>\7952987A\`.
    fs::create_dir_all(&dst_title)
        .map_err(|e| format!("Failed creating {}: {e}", dst_title.display()))?;
    let pid = std::process::id();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seq = SAVE_BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir = dst_title.join(format!("saves.lp_import_{pid}_{ts}_{seq}"));
    let old_tmp_dir = dst_title.join(format!("saves.lp_old_{pid}_{ts}_{seq}"));

    if is_link_reparse_point(&stage_dir) || is_link_reparse_point(&old_tmp_dir) {
        return Err("Refusing save import: staging path is a reparse point.".to_string());
    }
    if stage_dir.exists() {
        fs::remove_dir_all(&stage_dir)
            .map_err(|e| format!("Failed clearing stale staging dir: {e}"))?;
    }
    if old_tmp_dir.exists() {
        fs::remove_dir_all(&old_tmp_dir)
            .map_err(|e| format!("Failed clearing stale swap dir: {e}"))?;
    }

    let stage_target = compute_stage_target(&stage_dir, &src_saves);
    let (copied, total_bytes) = match copy_save_tree(&src_saves, &stage_target) {
        Ok(res) => res,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(e);
        }
    };
    if copied == 0 {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err("No save files were staged; import aborted.".to_string());
    }

    // Step 3: Resilient atomic-safe swap into `dst_saves` with retry + automatic rollback on failure.
    let had_dst = dst_saves.exists();
    if had_dst
        && let Err(e) = rename_dir_with_retry(&dst_saves, &old_tmp_dir)
    {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!(
            "Failed preparing active saves for swap (existing saves untouched): {e}"
        ));
    }

    if let Err(e) = rename_dir_with_retry(&stage_dir, &dst_saves) {
        // Roll back immediately with retry so active saves are NEVER lost!
        let restored = if had_dst && old_tmp_dir.exists() {
            rename_dir_with_retry(&old_tmp_dir, &dst_saves).is_ok()
        } else {
            true
        };
        let _ = fs::remove_dir_all(&stage_dir);
        if restored {
            return Err(format!(
                "Failed swapping imported saves into place (previous saves restored): {e}"
            ));
        }
        let recovery_hint = backup_dir
            .as_ref()
            .map(|b| format!(" Your verified backup is safe at: {}", b.display()))
            .unwrap_or_default();
        return Err(format!(
            "Failed swapping imported saves and automatic rollback also failed ({e}).{recovery_hint}"
        ));
    }

    if old_tmp_dir.exists() {
        let _ = fs::remove_dir_all(&old_tmp_dir);
    }

    Ok(ImportReport {
        files_copied: copied,
        total_bytes,
        backup_dir,
        source_label,
    })
}

/// Format byte size concisely (`14.2 MB`, `420 KB`, `950 B`).
pub fn format_bytes_short(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", (bytes as f64) / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", (bytes as f64) / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Convert a `SystemTime` into a concise local-time label like `12 Dec 16:40`.
pub fn format_mtime_short(t: SystemTime) -> String {
    let utc_secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let local_offset = current_local_utc_offset_secs();
    let local_secs = utc_secs.saturating_add(local_offset);
    let days = local_secs.div_euclid(86_400);
    let sod = local_secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let (_year, month, day) = civil_from_days(days);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon_str = MONTHS.get(month.saturating_sub(1) as usize).copied().unwrap_or("Jan");
    format!("{day:02} {mon_str} {hour:02}:{min:02}")
}

fn current_local_utc_offset_secs() -> i64 {
    let loc = unsafe { GetLocalTime() };
    let utc = unsafe { GetSystemTime() };
    let loc_s = systemtime_to_unix_approx(loc.wYear, loc.wMonth, loc.wDay, loc.wHour, loc.wMinute, loc.wSecond);
    let utc_s = systemtime_to_unix_approx(utc.wYear, utc.wMonth, utc.wDay, utc.wHour, utc.wMinute, utc.wSecond);
    // Round to nearest 60s to cancel any 1-second boundary tick between the two calls.
    ((loc_s - utc_s + 30).div_euclid(60)) * 60
}

fn systemtime_to_unix_approx(year: u16, month: u16, day: u16, h: u16, m: u16, s: u16) -> i64 {
    let days = days_from_civil(i64::from(year), u32::from(month), u32::from(day));
    days * 86_400 + i64::from(h) * 3600 + i64::from(m) * 60 + i64::from(s)
}

/// Howard Hinnant's civil-date algorithms (exact for all Gregorian dates).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m64 = u64::from(m);
    let doy = (153 * (if m64 > 2 { m64 - 3 } else { m64 + 9 }) + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

/// Clean Win32 confirmation dialog shown before overwriting existing LivingPrism saves.
pub fn confirm_save_import_dialog(
    owner: HWND,
    is_ar: bool,
    source_label: &str,
    summary: &SaveSummary,
) -> bool {
    let when = format_mtime_short(summary.newest_mtime);
    let size = format_bytes_short(summary.total_bytes);
    let count = summary.file_count;

    let (title, body) = if is_ar {
        (
            "استيراد التخزينة — LivingPrism",
            format!(
                "هل تريد استيراد التخزينة من «{source_label}»؟\n\n\
                 الملفات: {count} ملف ({size})\n\
                 آخر تعديل: {when}\n\n\
                 سيتم حفظ نسخة احتياطية من تخزيناتك الحالية تلقائياً في _livingprism_backups قبل الاستيراد.\n\
                 لن يتم تعديل إعداداتك (settings.ini) أو ملفات المصدر."
            ),
        )
    } else {
        (
            "Import Save — LivingPrism",
            format!(
                "Import saves from \"{source_label}\"?\n\n\
                 Files: {count} files ({size})\n\
                 Last modified: {when}\n\n\
                 Your current LivingPrism saves will be backed up automatically before importing.\n\
                 Your settings.ini and the original source folder will NOT be modified."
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
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        )
    };
    res == IDYES
}

// ============================================================================
// L5 — Automatic Rolling 10-Slot Save Backups (Pre-Launch & Post-Exit, Lockable)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveBackupReason {
    PreLaunch,
    PostExit,
    PreRestore,
    Manual,
}

impl SaveBackupReason {
    pub fn as_slug(self) -> &'static str {
        match self {
            Self::PreLaunch => "pre-launch",
            Self::PostExit => "post-exit",
            Self::PreRestore => "pre-restore",
            Self::Manual => "manual",
        }
    }

    pub fn label_from_slug(slug: &str, is_ar: bool) -> &'static str {
        match (slug.to_ascii_lowercase().as_str(), is_ar) {
            ("pre-launch", false) => "Pre-Launch",
            ("pre-launch", true) => "قبل التشغيل",
            ("post-exit", false) => "Post-Exit",
            ("post-exit", true) => "بعد الإغلاق",
            ("pre-restore", false) => "Pre-Restore",
            ("pre-restore", true) => "قبل الاسترجاع",
            ("manual", false) => "Manual",
            ("manual", true) => "يدوي",
            (_, false) => "Backup",
            (_, true) => "نسخة",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveBackupSlot {
    pub id: String,
    pub dir: PathBuf,
    pub reason: String,
    pub locked: bool,
    pub file_count: usize,
    pub total_bytes: u64,
    pub created_mtime: SystemTime,
    pub content_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollingBackupOutcome {
    NoSavesToBackup,
    UnchangedSkipped { latest_id: String },
    Created {
        slot: SaveBackupSlot,
        pruned_count: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreBackupReport {
    pub restored_slot_id: String,
    pub files_restored: usize,
    pub total_bytes: u64,
    pub safety_backup: RollingBackupOutcome,
}

/// Root directory for rolling save backups: `<ws.root>\save-backups`.
pub fn save_backups_root(ws: &WorkspacePaths) -> PathBuf {
    ws.root.join(SAVE_BACKUPS_DIR_NAME)
}

fn validate_safe_slot_id(slot_id: &str) -> Result<(), String> {
    if slot_id.is_empty()
        || slot_id.starts_with('.')
        || slot_id.contains('/')
        || slot_id.contains('\\')
        || slot_id.contains(':')
        || slot_id.contains("..")
        || slot_id.contains('\0')
    {
        return Err(format!("Refusing unsafe save backup slot ID: {slot_id:?}"));
    }
    Ok(())
}

/// Compute a deterministic FIPS-180-4 SHA-256 content digest across all valid save files in
/// `saves_dir` (sorted lowercase relative paths + exact file lengths + bytes).
/// Returns `Ok(None)` when no valid save files exist.
pub fn compute_save_tree_hash(saves_dir: &Path) -> Result<Option<String>, String> {
    let Some(mut collected) = collect_save_files(saves_dir)? else {
        return Ok(None);
    };
    collected.files.sort_by(|a, b| {
        let ka = a.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        let kb = b.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        ka.cmp(&kb)
    });

    let mut hasher = Sha256Hasher::new();
    for rel in &collected.files {
        let abs = saves_dir.join(rel);
        if !is_non_reparse_file(&abs) {
            return Err(format!(
                "Refusing symlink/reparse point while hashing save file: {}",
                abs.display()
            ));
        }
        let bytes = fs::read(&abs)
            .map_err(|e| format!("Failed reading save file {}: {e}", abs.display()))?;
        let norm_rel = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        hasher.update(norm_rel.as_bytes());
        hasher.update(&[0]);
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
        hasher.update(b"\n");
    }
    Ok(Some(hex_encode_32(&hasher.finalize())))
}

fn parse_reason_from_slot_id(id: &str) -> String {
    id.rsplit_once('_')
        .map(|(_, suffix)| suffix.to_string())
        .unwrap_or_else(|| "backup".to_string())
}

fn read_slot_hash(slot_dir: &Path) -> Option<String> {
    let p = slot_dir.join(SAVE_BACKUP_HASH_FILE);
    if !is_non_reparse_file(&p) {
        return None;
    }
    let raw = fs::read_to_string(&p).ok()?;
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

/// Strictly read-only listing of rolling save backup slots in `<ws.root>\save-backups\`,
/// sorted newest-first. Skips `.tmp_*` staging folders, empty folders, and reparse points.
pub fn list_save_backups(ws: &WorkspacePaths) -> Vec<SaveBackupSlot> {
    let backups_root = save_backups_root(ws);
    if is_link_reparse_point(&ws.root)
        || is_link_reparse_point(&backups_root)
        || !backups_root.is_dir()
    {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&backups_root) else {
        return Vec::new();
    };
    let mut slots = Vec::new();
    for entry in entries.flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        if id.starts_with('.') {
            continue;
        }
        let dir = entry.path();
        if !is_non_reparse_dir(&dir) {
            continue;
        }
        let Some(summary) = inspect_saves_dir(&dir) else {
            continue;
        };
        let locked = is_non_reparse_file(&dir.join(SAVE_BACKUP_LOCK_FILE));
        let content_sha256 = read_slot_hash(&dir);
        let created_mtime = fs::symlink_metadata(&dir)
            .and_then(|m| m.modified())
            .unwrap_or(summary.newest_mtime);
        let reason = parse_reason_from_slot_id(&id);
        slots.push(SaveBackupSlot {
            id,
            dir,
            reason,
            locked,
            file_count: summary.file_count,
            total_bytes: summary.total_bytes,
            created_mtime,
            content_sha256,
        });
    }
    slots.sort_by(|a, b| b.id.cmp(&a.id));
    slots
}

fn next_rolling_slot_id(backups_root: &Path, reason: SaveBackupReason) -> String {
    // Use UTC (`GetSystemTime`) so local DST fall-back can never invert chronological slot order.
    let st = unsafe { GetSystemTime() };
    let slug = reason.as_slug();
    loop {
        let seq = SAVE_BACKUP_SEQ.fetch_add(1, Ordering::Relaxed) % 10_000;
        let cand = format!(
            "{:04}{:02}{:02}_{:02}{:02}{:02}_{:04}_{slug}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, seq
        );
        if !backups_root.join(&cand).exists() {
            return cand;
        }
    }
}

/// Prune oldest **unlocked** rolling save backups beyond `max_unlocked` (default `10`).
/// Locked milestone backups (`.locked`) NEVER count toward the rolling limit and are NEVER deleted.
pub fn prune_unlocked_save_backups(ws: &WorkspacePaths, max_unlocked: usize) -> usize {
    prune_unlocked_save_backups_preserving(ws, max_unlocked, None)
}

/// Same as `prune_unlocked_save_backups`, additionally guaranteeing that `preserve_slot_id`
/// (e.g. an unlocked slot actively being restored during a `PreRestore` snapshot) is NEVER pruned.
pub fn prune_unlocked_save_backups_preserving(
    ws: &WorkspacePaths,
    max_unlocked: usize,
    preserve_slot_id: Option<&str>,
) -> usize {
    let backups_root = save_backups_root(ws);
    if is_link_reparse_point(&ws.root) || is_link_reparse_point(&backups_root) {
        return 0;
    }
    let slots = list_save_backups(ws);
    let total_unlocked = slots.iter().filter(|s| !s.locked).count();
    let excess = total_unlocked.saturating_sub(max_unlocked);
    if excess == 0 {
        return 0;
    }
    // `slots` is sorted newest-first, so iterating in reverse prunes strictly oldest-first
    // while keeping total unlocked slots within `max_unlocked` and never pruning `preserve_slot_id`.
    let mut pruned = 0usize;
    for slot in slots.iter().rev() {
        if pruned >= excess {
            break;
        }
        if slot.locked || preserve_slot_id.is_some_and(|keep| keep == slot.id) {
            continue;
        }
        // Final defense-in-depth checks right before removal.
        if is_link_reparse_point(&slot.dir) || slot.dir.join(SAVE_BACKUP_LOCK_FILE).exists() {
            continue;
        }
        if fs::remove_dir_all(&slot.dir).is_ok() {
            pruned += 1;
        }
    }
    pruned
}

/// Atomically snapshot active workspace saves (`data\7952987A\saves\`) into
/// `<ws.root>\save-backups\<timestamp>_<reason>\`.
///
/// - Skips creating a duplicate slot if the active save tree hash matches the latest backup.
/// - Stages into a hidden `.tmp_*` dir, writes `.content_sha256`, and renames atomically.
/// - Automatically prunes oldest unlocked backups beyond `MAX_UNLOCKED_SAVE_BACKUPS` (`10`),
///   strictly preserving all `.locked` milestone backups.
pub fn create_rolling_save_backup(
    ws: &WorkspacePaths,
    reason: SaveBackupReason,
    game_dir: Option<&Path>,
) -> Result<RollingBackupOutcome, String> {
    create_rolling_save_backup_preserving(ws, reason, game_dir, None)
}

fn create_rolling_save_backup_preserving(
    ws: &WorkspacePaths,
    reason: SaveBackupReason,
    game_dir: Option<&Path>,
    preserve_slot_id: Option<&str>,
) -> Result<RollingBackupOutcome, String> {
    let dst_title = ws.data_dir.join(SAVE_TITLE_ID);
    let active_saves = workspace_saves_dir(ws);
    let backups_root = save_backups_root(ws);

    if is_link_reparse_point(&ws.root)
        || is_link_reparse_point(&ws.data_dir)
        || is_link_reparse_point(&dst_title)
        || is_link_reparse_point(&active_saves)
        || is_link_reparse_point(&backups_root)
    {
        return Err(
            "Refusing save backup: workspace, saves, or save-backups path is a reparse point."
                .to_string(),
        );
    }
    if overlaps_game_dir(&backups_root, game_dir) {
        return Err(
            "Refusing save backup: save-backups directory overlaps the read-only game directory."
                .to_string(),
        );
    }

    let Some(active_hash) = compute_save_tree_hash(&active_saves)? else {
        return Ok(RollingBackupOutcome::NoSavesToBackup);
    };

    // Deduplicate against latest backup (whether locked or unlocked).
    let existing = list_save_backups(ws);
    if let Some(latest) = existing.first() {
        let latest_hash = match &latest.content_sha256 {
            Some(h) => Some(h.clone()),
            None => compute_save_tree_hash(&latest.dir).ok().flatten(),
        };
        if latest_hash.as_deref() == Some(active_hash.as_str()) {
            return Ok(RollingBackupOutcome::UnchangedSkipped {
                latest_id: latest.id.clone(),
            });
        }
    }

    fs::create_dir_all(&backups_root)
        .map_err(|e| format!("Failed creating {}: {e}", backups_root.display()))?;

    let pid = std::process::id();
    let seq = SAVE_BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = backups_root.join(format!(".tmp_{pid}_{seq}"));
    if is_link_reparse_point(&tmp_dir) {
        return Err("Refusing save backup: temporary staging path is a reparse point.".to_string());
    }
    if tmp_dir.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    let (copied_files, total_bytes) = match copy_save_tree(&active_saves, &tmp_dir) {
        Ok(res) => res,
        Err(e) => {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(format!("Rolling save backup failed: {e}"));
        }
    };

    if let Err(e) = atomic_write_bytes(&tmp_dir.join(SAVE_BACKUP_HASH_FILE), active_hash.as_bytes())
    {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(format!("Failed writing backup content hash: {e}"));
    }

    let slot_id = next_rolling_slot_id(&backups_root, reason);
    let final_dir = backups_root.join(&slot_id);
    if let Err(e) = rename_dir_with_retry(&tmp_dir, &final_dir) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(format!(
            "Failed committing rolling save backup {}: {e}",
            final_dir.display()
        ));
    }

    let pruned_count = prune_unlocked_save_backups_preserving(
        ws,
        MAX_UNLOCKED_SAVE_BACKUPS,
        preserve_slot_id,
    );
    let created_mtime = fs::symlink_metadata(&final_dir)
        .and_then(|m| m.modified())
        .unwrap_or_else(|_| SystemTime::now());
    let slot = SaveBackupSlot {
        id: slot_id,
        dir: final_dir,
        reason: reason.as_slug().to_string(),
        locked: false,
        file_count: copied_files,
        total_bytes,
        created_mtime,
        content_sha256: Some(active_hash),
    };
    Ok(RollingBackupOutcome::Created { slot, pruned_count })
}

/// Toggle `.locked` milestone protection on a rolling save backup slot.
/// Returns `Ok(true)` if now locked, `Ok(false)` if now unlocked.
pub fn toggle_save_backup_lock(ws: &WorkspacePaths, slot_id: &str) -> Result<bool, String> {
    validate_safe_slot_id(slot_id)?;
    let backups_root = save_backups_root(ws);
    if is_link_reparse_point(&ws.root) || is_link_reparse_point(&backups_root) {
        return Err("Refusing lock toggle on reparse-point backup root.".to_string());
    }
    let slot_dir = backups_root.join(slot_id);
    if !is_non_reparse_dir(&slot_dir) {
        return Err(format!("Save backup slot not found: {slot_id}"));
    }
    let lock_path = slot_dir.join(SAVE_BACKUP_LOCK_FILE);
    if is_link_reparse_point(&lock_path) {
        return Err("Refusing lock toggle on reparse-point .locked file.".to_string());
    }
    if lock_path.is_file() {
        fs::remove_file(&lock_path)
            .map_err(|e| format!("Failed unlocking backup {slot_id}: {e}"))?;
        Ok(false)
    } else {
        atomic_write_bytes(&lock_path, b"locked\n")
            .map_err(|e| format!("Failed locking backup {slot_id}: {e}"))?;
        Ok(true)
    }
}

/// Safely restore a rolling save backup slot into `data\7952987A\saves\`:
/// 1. Validates slot integrity & reparse safety.
/// 2. Takes a mandatory safety snapshot (`PreRestore`) of existing active saves BEFORE overwriting.
/// 3. Stages the backup into a unique directory and atomically swaps with rollback on error.
/// 4. Leaves the source backup slot completely intact.
pub fn restore_save_backup(
    ws: &WorkspacePaths,
    slot_id: &str,
    game_dir: Option<&Path>,
) -> Result<RestoreBackupReport, String> {
    validate_safe_slot_id(slot_id)?;
    let backups_root = save_backups_root(ws);
    let slot_dir = backups_root.join(slot_id);
    let dst_title = ws.data_dir.join(SAVE_TITLE_ID);
    let dst_saves = dst_title.join("saves");

    if is_link_reparse_point(&ws.root)
        || is_link_reparse_point(&ws.data_dir)
        || is_link_reparse_point(&dst_title)
        || is_link_reparse_point(&dst_saves)
        || is_link_reparse_point(&backups_root)
        || !is_non_reparse_dir(&slot_dir)
    {
        return Err(format!(
            "Refusing save restore: backup slot '{slot_id}' missing or reparse point detected."
        ));
    }
    if overlaps_game_dir(&dst_saves, game_dir) || overlaps_game_dir(&backups_root, game_dir) {
        return Err(
            "Refusing save restore: destination or backup path overlaps read-only game directory."
                .to_string(),
        );
    }

    let _slot_files = collect_save_files(&slot_dir)?
        .ok_or_else(|| format!("Backup slot '{slot_id}' contains 0 valid save files."))?;

    // Verify existing active saves are safely inspectable before staging anything.
    let needs_safety_snapshot = if dst_saves.exists() && dir_has_any_entries(&dst_saves) {
        match collect_save_files(&dst_saves) {
            Ok(Some(_)) => true,
            Ok(None) => {
                return Err(
                    "Refusing save restore: active saves folder is non-empty with unrecognized files; back it up manually first."
                        .to_string(),
                );
            }
            Err(e) => {
                return Err(format!(
                    "Refusing save restore: active saves could not be safely snapshotted ({e})."
                ));
            }
        }
    } else {
        false
    };

    // Stage the source backup slot FIRST (before PreRestore runs) so even if 10 unlocked slots
    // exist, the slot being restored is both already staged AND explicitly preserved from pruning.
    fs::create_dir_all(&dst_title)
        .map_err(|e| format!("Failed creating {}: {e}", dst_title.display()))?;
    let pid = std::process::id();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seq = SAVE_BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir = dst_title.join(format!("saves.lp_restore_{pid}_{ts}_{seq}"));
    let old_tmp_dir = dst_title.join(format!("saves.lp_old_{pid}_{ts}_{seq}"));
    if is_link_reparse_point(&stage_dir) || is_link_reparse_point(&old_tmp_dir) {
        return Err("Refusing save restore: staging path is a reparse point.".to_string());
    }
    if stage_dir.exists() {
        let _ = fs::remove_dir_all(&stage_dir);
    }
    if old_tmp_dir.exists() {
        let _ = fs::remove_dir_all(&old_tmp_dir);
    }

    let (copied, total_bytes) = match copy_save_tree(&slot_dir, &stage_dir) {
        Ok(res) => res,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(format!("Failed staging save restore: {e}"));
        }
    };

    // Mandatory pre-restore safety snapshot of current active saves, preserving `slot_id` intact.
    let safety_backup = if needs_safety_snapshot {
        match create_rolling_save_backup_preserving(
            ws,
            SaveBackupReason::PreRestore,
            game_dir,
            Some(slot_id),
        ) {
            Ok(outcome) => outcome,
            Err(e) => {
                let _ = fs::remove_dir_all(&stage_dir);
                return Err(format!(
                    "Pre-restore safety snapshot failed (restore aborted safely): {e}"
                ));
            }
        }
    } else {
        RollingBackupOutcome::NoSavesToBackup
    };

    let had_dst = dst_saves.exists();
    if had_dst
        && let Err(e) = rename_dir_with_retry(&dst_saves, &old_tmp_dir)
    {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!(
            "Failed preparing active saves for restore (existing saves untouched): {e}"
        ));
    }

    if let Err(e) = rename_dir_with_retry(&stage_dir, &dst_saves) {
        let restored = if had_dst && old_tmp_dir.exists() {
            rename_dir_with_retry(&old_tmp_dir, &dst_saves).is_ok()
        } else {
            true
        };
        let _ = fs::remove_dir_all(&stage_dir);
        if restored {
            return Err(format!(
                "Failed swapping restored saves into place (previous saves kept): {e}"
            ));
        }
        return Err(format!(
            "Failed swapping restored saves and rollback failed ({e}); safety snapshot is inside save-backups\\."
        ));
    }

    if old_tmp_dir.exists() {
        let _ = fs::remove_dir_all(&old_tmp_dir);
    }

    Ok(RestoreBackupReport {
        restored_slot_id: slot_id.to_string(),
        files_restored: copied,
        total_bytes,
        safety_backup,
    })
}

/// Clean bilingual Win32 confirmation dialog before restoring a rolling save backup.
pub fn confirm_save_restore_dialog(owner: HWND, is_ar: bool, slot: &SaveBackupSlot) -> bool {
    let when = format_mtime_short(slot.created_mtime);
    let size = format_bytes_short(slot.total_bytes);
    let reason = SaveBackupReason::label_from_slug(&slot.reason, is_ar);
    let count = slot.file_count;

    let (title, body) = if is_ar {
        (
            "استرجاع نسخة تخزينة — LivingPrism",
            format!(
                "هل تريد استرجاع هذه النسخة الاحتياطية؟\n\n\
                 النسخة: {when} ({reason})\n\
                 الملفات: {count} ملف ({size})\n\n\
                 سيتم حفظ لقطة أمان لتخزيناتك الحالية تلقائياً في save-backups قبل الاستبدال."
            ),
        )
    } else {
        (
            "Restore Save Backup — LivingPrism",
            format!(
                "Restore this save backup?\n\n\
                 Snapshot: {when} ({reason})\n\
                 Files: {count} files ({size})\n\n\
                 A safety snapshot of your current saves will be created automatically in save-backups\\ first."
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
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        )
    };
    res == IDYES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_saves_upward_preserves_profile_and_container_at_shallow_drive_roots() {
        // 1 level under drive root: `Z:\0009000000000001` hits `parent() == None` after 2 steps (< 4).
        let shallow_profile = Path::new(r"Z:\0009000000000001");
        assert_eq!(
            resolve_saves_upward_with(shallow_profile, |_| true, |_| true),
            Some(shallow_profile.to_path_buf()),
            "shallow profile at drive root must NOT be dropped when cur reaches None"
        );

        // 3 levels under drive root: `Z:\0009000000000001\00000000-...\Player~0001` hits None on step 4.
        let shallow_player = Path::new(
            r"Z:\0009000000000001\00000000-0000-0000-0000-00007952987a\Player~0001",
        );
        assert_eq!(
            resolve_saves_upward_with(shallow_player, |_| true, |_| true),
            Some(PathBuf::from(r"Z:\0009000000000001")),
            "shallow nested Player~0001 under drive root must resolve to profile_anc"
        );

        // 2 levels under drive root without profile dir: `Z:\00000000-...\v465` hits None on step 3.
        let shallow_container_v465 = Path::new(
            r"Z:\00000000-0000-0000-0000-00007952987a\v465",
        );
        assert_eq!(
            resolve_saves_upward_with(shallow_container_v465, |_| true, |_| true),
            Some(PathBuf::from(r"Z:\00000000-0000-0000-0000-00007952987a")),
            "shallow v465 under container GUID at drive root must resolve to container_anc"
        );

        // Shallow `Z:\saves\0009000000000001\00000000-...` still promotes cleanly to `Z:\saves`.
        let shallow_saves_cont = Path::new(
            r"Z:\saves\0009000000000001\00000000-0000-0000-0000-00007952987a",
        );
        assert_eq!(
            resolve_saves_upward_with(shallow_saves_cont, |_| true, |_| true),
            Some(PathBuf::from(r"Z:\saves")),
            "shallow path with actual `saves` ancestor must promote to `saves`"
        );
    }

    #[test]
    fn discovers_and_imports_kelvaroq_and_xsemu_saves_and_rejects_junctions() {
        let base = std::env::temp_dir().join(format!(
            "livingprism_saves_kelvaroq_xsemu_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let portable_parent = base.join("Runners");
        let appdata = base.join("FakeLocalAppData");
        let lp_root = portable_parent.join("LivingPrism");
        fs::create_dir_all(lp_root.join("runtime")).unwrap();
        fs::create_dir_all(&appdata).unwrap();

        let write_slot = |saves_dir: &Path, name: &str, data: &[u8]| {
            let slot_dir = saves_dir
                .join(SAVE_PROFILE_DIR)
                .join(SAVE_CONTAINER_GUID);
            fs::create_dir_all(&slot_dir).unwrap();
            fs::write(slot_dir.join(name), data).unwrap();
        };

        // 1. Sibling `<root>\..\Kelvaroq` (`data\7952987A\saves`) & `<root>\..\XSEmu` (`userdata\7952987A\saves`)
        write_slot(
            &portable_parent.join("Kelvaroq").join("data").join(SAVE_TITLE_ID).join("saves"),
            "SARC0001~kelv_sib",
            b"KELVAROQ_SIBLING_SAVE",
        );
        write_slot(
            &portable_parent.join("XSEmu").join("userdata").join(SAVE_TITLE_ID).join("saves"),
            "SARC0002~xsemu_sib",
            b"XSEMU_SIBLING_SAVE",
        );

        // 2. AppData `%LOCALAPPDATA%\Kelvaroq-App`, `%LOCALAPPDATA%\XSEmu`, `%LOCALAPPDATA%\XSEmuLauncher`
        write_slot(
            &appdata.join("kelvaroq-app").join("data").join(SAVE_TITLE_ID).join("saves"),
            "SARC0003~kelv_ad",
            b"KELVAROQ_APPDATA_SAVE",
        );
        write_slot(
            &appdata.join("XSEmuLauncher").join("runtime").join("data").join(SAVE_TITLE_ID).join("saves"),
            "SARC0004~xsemu_launcher",
            b"XSEMU_LAUNCHER_SAVE",
        );

        // 3. Malicious NTFS junction disguised as `%LOCALAPPDATA%\Kelvaroq-Evil` MUST be skipped!
        let outside = base.join("OutsideTarget");
        write_slot(
            &outside.join("data").join(SAVE_TITLE_ID).join("saves"),
            "SARC9999~junction",
            b"JUNCTION_TRAP",
        );
        let junc = appdata.join("Kelvaroq-Evil");
        let junc_ok = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status()
            .is_ok_and(|s| s.success());

        let ws = WorkspacePaths::from_root(&lp_root);
        let found = discover_external_saves_with_roots(&ws, None, std::slice::from_ref(&appdata));
        let labels: Vec<&str> = found.iter().map(|d| d.source_label.as_str()).collect();

        assert!(labels.contains(&"Kelvaroq"), "expected sibling Kelvaroq in {labels:?}");
        assert!(labels.contains(&"XSEmu"), "expected sibling XSEmu in {labels:?}");
        assert!(labels.contains(&"kelvaroq-app"), "expected AppData kelvaroq-app in {labels:?}");
        assert!(
            labels.contains(&"XSEmuLauncher"),
            "expected AppData XSEmuLauncher in {labels:?}"
        );
        if junc_ok {
            assert!(
                !labels.iter().any(|l| l.eq_ignore_ascii_case("Kelvaroq-Evil")),
                "junctioned Kelvaroq-Evil must NEVER be discovered: {labels:?}"
            );
            let _ = fs::remove_dir(&junc);
        }

        // 4. Import directly from XSEmuLauncher root and verify label & save file landing.
        let rep = import_saves_from(&ws, &appdata.join("XSEmuLauncher"), None)
            .expect("import from XSEmuLauncher");
        assert_eq!(rep.source_label, "XSEmuLauncher");
        assert_eq!(rep.files_copied, 1);
        let imported = workspace_saves_dir(&ws)
            .join(SAVE_PROFILE_DIR)
            .join(SAVE_CONTAINER_GUID)
            .join("SARC0004~xsemu_launcher");
        assert_eq!(fs::read(&imported).unwrap(), b"XSEMU_LAUNCHER_SAVE");

        let _ = fs::remove_dir_all(&base);
    }
}
