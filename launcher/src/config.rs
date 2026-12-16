//! Lossless INI/PS1 configuration engine, automatic timestamped backups,
//! multi-step 1-click rollback, addons management, and read-only system health inspection.

use std::fmt;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::GetLocalTime;

pub const BACKUP_DIR_NAME: &str = "_livingprism_backups";
pub const MANIFEST_ACTIVE: &str = "manifest.tsv";
pub const MANIFEST_RESTORED: &str = "manifest.restored.tsv";
pub const PS1_BLOCK_START: &str = "# >>> LivingPrism Managed Settings >>>";
pub const PS1_BLOCK_END: &str = "# <<< LivingPrism Managed Settings <<<";
pub const PS1_MIGRATION_STAMP_V100: &str = "# lp-migrated: v1.0.0";
pub const PS1_MIGRATION_STAMP_V102: &str = "# lp-migrated: v1.0.2";
pub const ARABIC_VICE_FONTS: [&str; 3] = ["Tahoma", "Segoe UI", "Arial"];

/// Retired LivingPrism-managed `user.ps1` env vars that are always stripped from inside
/// the LivingPrism managed block when not explicitly requested.
pub const RETIRED_MANAGED_PS1_KEYS: [&str; 4] = [
    "LARP_HOST_FLOAT",
    "LARP_TRUE_ASYNC_COMPUTE",
    "LARP_UI_THEME",
    "LARP_DARK_TITLE",
];

/// Recommender/preset-owned `user.ps1` env vars. When a preset/recommender update is applied
/// via `patch_user_ps1`, any previously managed key in this set that the newly applied preset
/// intentionally omits (e.g. `LARP_ALIAS_SHARE` / `LARP_PACK_COPIES` after a GPU upgrade or
/// vendor switch) is cleanly stripped from inside the managed block while preserving
/// independent experience toggles (`LARP_CUSTOM_LOADING`, `LARP_PREWARM_MODE`,
/// `LP_SHADER_CACHE_CAP_GB`) and all lines outside the managed block.
pub const RECOMMENDER_MANAGED_PS1_KEYS: [&str; 14] = [
    "LARP_AUTO_FPS",
    "LARP_DSTORAGE_STAGING_MB",
    "LARP_KEPT_MIPS_MB",
    "LARP_DISPLAY_MODE",
    "LARP_PROMPTS",
    "LARP_DS_TRIGGERS",
    "LARP_PACK_COPIES",
    "LARP_ALIAS_SHARE",
    "LARP_MFG_UNLOCKER",
    "LARP_DLSS_PRESET",
    "LARP_CVV",
    "LARP_ANISOTROPY",
    "LARP_SUN_LEAF_ALPHA",
    "LARP_RT_SPECULAR_FULL",
];

fn is_retired_managed_ps1_key(name: &str) -> bool {
    RETIRED_MANAGED_PS1_KEYS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(name))
}

fn is_recommender_managed_ps1_key(name: &str) -> bool {
    RECOMMENDER_MANAGED_PS1_KEYS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(name))
}

static BACKUP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum ConfigError {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    InvalidEncoding {
        path: PathBuf,
        detail: String,
    },
    InvalidGameDir(PathBuf),
    NotInstalled(&'static str),
    NoBackupsAvailable,
    CorruptManifest(PathBuf),
    UnsafePath(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "I/O error at {}: {source}", path.display()),
            Self::InvalidEncoding { path, detail } => write!(
                f,
                "Refusing to overwrite non-UTF-8/corrupt config {}: {detail}",
                path.display()
            ),
            Self::InvalidGameDir(p) => write!(
                f,
                "Folder does not contain game_scarlett_master.exe: {}",
                p.display()
            ),
            Self::NotInstalled(what) => write!(f, "{what} is not installed in this runtime folder"),
            Self::NoBackupsAvailable => write!(f, "No LivingPrism backups found to roll back"),
            Self::CorruptManifest(p) => write!(f, "Invalid backup manifest: {}", p.display()),
            Self::UnsafePath(p) => write!(f, "Refusing unsafe relative path in manifest: {p}"),
        }
    }
}

impl std::error::Error for ConfigError {}

fn io_err(path: impl Into<PathBuf>, source: io::Error) -> ConfigError {
    ConfigError::Io {
        path: path.into(),
        source,
    }
}

/// Read an existing config file, decoding UTF-8, UTF-16 LE (`FF FE`), or UTF-16 BE (`FE FF`).
/// Fails closed with `ConfigError::InvalidEncoding` on malformed byte sequences so existing
/// user configurations can NEVER be silently wiped.
pub fn read_config_text(path: &Path) -> Result<String, ConfigError> {
    let bytes = fs::read(path).map_err(|e| io_err(path, e))?;
    decode_config_bytes(path, &bytes)
}

/// Read a config file or return `Ok(String::new())` ONLY when `ErrorKind::NotFound`.
/// All other I/O errors (permission denied, lock, invalid encoding) fail closed.
pub fn read_config_text_or_empty_if_missing(path: &Path) -> Result<String, ConfigError> {
    match fs::read(path) {
        Ok(bytes) => decode_config_bytes(path, &bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(io_err(path, e)),
    }
}

fn decode_config_bytes(path: &Path, bytes: &[u8]) -> Result<String, ConfigError> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let payload = &bytes[2..];
        if !payload.len().is_multiple_of(2) {
            return Err(ConfigError::InvalidEncoding {
                path: path.to_path_buf(),
                detail: "odd byte length after UTF-16 LE BOM".to_string(),
            });
        }
        let (pairs, _) = payload.as_chunks::<2>();
        let units: Vec<u16> = pairs
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        return String::from_utf16(&units).map_err(|e| ConfigError::InvalidEncoding {
            path: path.to_path_buf(),
            detail: format!("invalid UTF-16 LE sequence: {e}"),
        });
    }

    if bytes.starts_with(&[0xFE, 0xFF]) {
        let payload = &bytes[2..];
        if !payload.len().is_multiple_of(2) {
            return Err(ConfigError::InvalidEncoding {
                path: path.to_path_buf(),
                detail: "odd byte length after UTF-16 BE BOM".to_string(),
            });
        }
        let (pairs, _) = payload.as_chunks::<2>();
        let units: Vec<u16> = pairs
            .iter()
            .map(|&pair| u16::from_be_bytes(pair))
            .collect();
        return String::from_utf16(&units).map_err(|e| ConfigError::InvalidEncoding {
            path: path.to_path_buf(),
            detail: format!("invalid UTF-16 BE sequence: {e}"),
        });
    }

    String::from_utf8(bytes.to_vec()).map_err(|e| ConfigError::InvalidEncoding {
        path: path.to_path_buf(),
        detail: format!("invalid UTF-8 at byte {}", e.utf8_error().valid_up_to()),
    })
}

/// Workspace layout mode: Portable (`bin\`) or Installed Managed (`%LOCALAPPDATA%\LivingPrism\runtime\`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceMode {
    Portable,
    ManagedLocalAppData,
}

impl WorkspaceMode {
    pub fn label(self, is_ar: bool) -> &'static str {
        match (self, is_ar) {
            (Self::Portable, false) => "Portable",
            (Self::ManagedLocalAppData, false) => "Managed (%LOCALAPPDATA%)",
            (Self::Portable, true) => "محمول",
            (Self::ManagedLocalAppData, true) => "مثبّت",
        }
    }
}

/// Resolved directory paths supporting BOTH seamless Portable mode (`bin\`)
/// and organized `%LOCALAPPDATA%\LivingPrism\` Managed mode (`runtime\`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePaths {
    pub mode: WorkspaceMode,
    pub root: PathBuf,
    pub runtime_dir: PathBuf,
    pub mods_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub data_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub config_json: PathBuf,
}

impl WorkspacePaths {
    /// Locate the default managed install directory `%LOCALAPPDATA%\LivingPrism`.
    pub fn default_managed_dir() -> PathBuf {
        if let Some(local) = std::env::var_os("LOCALAPPDATA")
            && !local.is_empty()
        {
            return PathBuf::from(local).join("LivingPrism");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("LivingPrism");
        }
        PathBuf::from("LivingPrism")
    }

    /// Resolve layout from an explicit root directory.
    /// Uses Portable (`bin\`) when `bin\` holds the engine or `runtime\` does not exist;
    /// uses Managed (`runtime\`) when `runtime\` exists (and `bin\` does not hold the engine)
    /// or when `root` is inside `%LOCALAPPDATA%\LivingPrism`.
    pub fn from_root(root: &Path) -> Self {
        let bin_dir = root.join("bin");
        let rt_dir = root.join("runtime");
        let is_managed_dir = is_same_path_ci(root, &Self::default_managed_dir());
        let mode = if has_engine_in(&bin_dir) {
            WorkspaceMode::Portable
        } else if has_engine_in(&rt_dir) || rt_dir.is_dir() || (is_managed_dir && !bin_dir.is_dir())
        {
            WorkspaceMode::ManagedLocalAppData
        } else {
            WorkspaceMode::Portable
        };
        let runtime_dir = match mode {
            WorkspaceMode::Portable => bin_dir,
            WorkspaceMode::ManagedLocalAppData => rt_dir,
        };
        Self {
            mode,
            root: root.to_path_buf(),
            runtime_dir,
            mods_dir: root.join("mods"),
            cache_dir: root.join("cache"),
            data_dir: root.join("data"),
            logs_dir: root.join("logs"),
            config_json: root.join("config.json"),
        }
    }

    /// Auto-discover workspace: `--root` override -> Portable beside exe / parent / CWD ->
    /// Managed `%LOCALAPPDATA%\LivingPrism\`.
    pub fn discover(cli_root: Option<&Path>) -> Self {
        if let Some(root) = cli_root {
            return Self::from_root(root);
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            if has_engine_in(&dir.join("bin")) || has_engine_in(&dir.join("runtime")) {
                return Self::from_root(dir);
            }
            if let Some(parent) = dir.parent()
                && (has_engine_in(&parent.join("bin")) || has_engine_in(&parent.join("runtime")))
            {
                return Self::from_root(parent);
            }
            if let Ok(cwd) = std::env::current_dir()
                && (has_engine_in(&cwd.join("bin")) || has_engine_in(&cwd.join("runtime")))
            {
                return Self::from_root(&cwd);
            }
        }
        let managed = Self::default_managed_dir();
        Self {
            mode: WorkspaceMode::ManagedLocalAppData,
            runtime_dir: managed.join("runtime"),
            mods_dir: managed.join("mods"),
            cache_dir: managed.join("cache"),
            data_dir: managed.join("data"),
            logs_dir: managed.join("logs"),
            config_json: managed.join("config.json"),
            root: managed,
        }
    }

    pub fn engine_exe(&self) -> Option<PathBuf> {
        find_engine_exe(&self.runtime_dir)
    }

    pub fn optiscaler_ini(&self) -> PathBuf {
        self.runtime_dir.join("OptiScaler.ini")
    }
}

/// Return `LivingPrismEngine.exe` if present, else `larp.exe` inside `runtime_dir`.
pub fn find_engine_exe(runtime_dir: &Path) -> Option<PathBuf> {
    let branded = runtime_dir.join("LivingPrismEngine.exe");
    if branded.is_file() {
        return Some(branded);
    }
    let legacy = runtime_dir.join("larp.exe");
    if legacy.is_file() {
        return Some(legacy);
    }
    None
}

pub fn has_engine_in(dir: &Path) -> bool {
    find_engine_exe(dir).is_some()
}

fn is_same_path_ci(a: &Path, b: &Path) -> bool {
    let na = a.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let nb = b.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    !na.is_empty() && na == nb
}

/// Discover runtime root (supports Portable mode beside exe AND Managed `%LOCALAPPDATA%\LivingPrism\`).
pub fn discover_runtime_root(cli_root: Option<&Path>) -> PathBuf {
    WorkspacePaths::discover(cli_root).root
}

/// Locate the active `settings.ini` inside the runtime root.
/// Prefers `data\<TitleId>\settings.ini` (e.g. `data\7952987A\settings.ini`),
/// then `<root>\settings.ini`, defaulting to `data\7952987A\settings.ini`.
pub fn resolve_settings_ini_path(root: &Path) -> PathBuf {
    let data_dir = root.join("data");
    if let Ok(entries) = fs::read_dir(&data_dir) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.is_dir() {
                    let ini = p.join("settings.ini");
                    if ini.is_file() {
                        return Some(ini);
                    }
                }
                None
            })
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return first;
        }
    }
    let root_ini = root.join("settings.ini");
    if root_ini.is_file() {
        return root_ini;
    }
    data_dir.join("7952987A").join("settings.ini")
}

/// Strictly read-only validation of a game folder (`game_scarlett_master.exe` must exist).
pub fn validate_game_dir(dir: &Path) -> bool {
    dir.join("game_scarlett_master.exe").is_file()
}

/// Read `game-dir.txt` (or `config.json` fallback) first non-empty path, strictly read-only.
pub fn read_game_dir(root: &Path) -> Option<PathBuf> {
    let path = root.join("game-dir.txt");
    if let Ok(raw) = read_config_text(&path)
        && let Some(first) = raw.trim_start_matches('\u{FEFF}').lines().next()
    {
        let trimmed = first.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    read_config_json_string(&root.join("config.json"), "game_dir").map(PathBuf::from)
}

/// Validate `dir` read-only and atomically write `<root>\game-dir.txt`
/// (and sync `config.json` when in Managed workspace mode). NEVER writes inside `dir`.
pub fn write_game_dir(root: &Path, dir: &Path) -> Result<(), ConfigError> {
    if !validate_game_dir(dir) {
        return Err(ConfigError::InvalidGameDir(dir.to_path_buf()));
    }
    let path = root.join("game-dir.txt");
    let content = format!("{}\r\n", dir.display());
    atomic_write_bytes(&path, content.as_bytes())?;

    let ws = WorkspacePaths::from_root(root);
    if ws.mode == WorkspaceMode::ManagedLocalAppData || ws.config_json.is_file() {
        let _ = write_workspace_config_json(&ws, Some(dir));
    }
    Ok(())
}

fn read_config_json_string(path: &Path, field: &str) -> Option<String> {
    let raw = read_config_text(path).ok()?;
    let needle = format!("\"{field}\"");
    let pos = raw.find(&needle)?;
    let rest = raw[pos + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return if out.is_empty() { None } else { Some(out) },
            '\\' => {
                if let Some(esc) = chars.next() {
                    match esc {
                        '\\' => out.push('\\'),
                        '"' => out.push('"'),
                        '/' => out.push('/'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        other => out.push(other),
                    }
                }
            }
            other => out.push(other),
        }
    }
    None
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Write a clean, minimal `config.json` inside a managed LivingPrism workspace.
pub fn write_workspace_config_json(
    ws: &WorkspacePaths,
    game_dir: Option<&Path>,
) -> Result<(), ConfigError> {
    let gd = game_dir
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let mode_str = match ws.mode {
        WorkspaceMode::Portable => "portable",
        WorkspaceMode::ManagedLocalAppData => "managed",
    };
    let json = format!(
        "{{\r\n  \"version\": \"2.4.1\",\r\n  \"mode\": \"{mode_str}\",\r\n  \"game_dir\": \"{}\"\r\n}}\r\n",
        json_escape(&gd)
    );
    atomic_write_bytes(&ws.config_json, json.as_bytes())
}

/// Atomically write bytes to `path` via a same-directory temporary file + rename.
pub fn atomic_write_bytes(path: &Path, data: &[u8]) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    let seq = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp_path = path.with_file_name(format!(
        ".{file_name}.livingprism.{}.{seq}.tmp",
        std::process::id()
    ));

    let write_result = (|| -> io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(io_err(&tmp_path, e));
    }

    if !crate::uninstall::is_reparse_point(path)
        && let Ok(meta) = fs::symlink_metadata(path)
        && meta.is_file()
        && meta.permissions().readonly()
    {
        let mut perms = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(io_err(path, e));
    }
    Ok(())
}

/// Returns `true` strictly for valid `larp` `[picture] upscaler_sharpening` enum values:
/// `default`, `off`, `0.1`, `0.2`, `0.3`, `0.4`, `0.5`, `0.6`, `0.7`, `0.8`, `0.9`, `1`.
pub fn is_valid_upscaler_sharpening(raw: &str) -> bool {
    matches!(
        raw.trim(),
        "default"
            | "off"
            | "0.1"
            | "0.2"
            | "0.3"
            | "0.4"
            | "0.5"
            | "0.6"
            | "0.7"
            | "0.8"
            | "0.9"
            | "1"
    )
}

/// Sanitize any `[picture] upscaler_sharpening` string into a strictly valid `larp` enum value
/// (`default`, `off`, `0.1`..=`0.9`, `1`), snapping invalid decimals such as `0.15 -> 0.2`,
/// `0.25 -> 0.3`, `1.0 -> 1`, `0.0 -> off`, and non-numeric garbage to `default`.
pub fn sanitize_upscaler_sharpening(raw: &str) -> &'static str {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "" | "default" => "default",
        "off" | "false" | "none" => "off",
        "0.1" => "0.1",
        "0.2" => "0.2",
        "0.3" => "0.3",
        "0.4" => "0.4",
        "0.5" => "0.5",
        "0.6" => "0.6",
        "0.7" => "0.7",
        "0.8" => "0.8",
        "0.9" => "0.9",
        "1" | "1.0" => "1",
        other => {
            if let Ok(v) = other.parse::<f64>()
                && v.is_finite()
            {
                if v <= 0.0 {
                    return "off";
                }
                let tenths = (v * 10.0).round();
                if tenths <= 0.0 {
                    return "off";
                }
                match (tenths.clamp(1.0, 10.0)) as u32 {
                    1 => "0.1",
                    2 => "0.2",
                    3 => "0.3",
                    4 => "0.4",
                    5 => "0.5",
                    6 => "0.6",
                    7 => "0.7",
                    8 => "0.8",
                    9 => "0.9",
                    _ => "1",
                }
            } else {
                "default"
            }
        }
    }
}

/// Read the effective (last-line-wins) value of `key` inside `[section]`,
/// scanning across duplicate `[section]` blocks and stripping inline `;`/`#` comments.
pub fn read_ini_value(content: &str, section: &str, key: &str) -> Option<String> {
    let text = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut current_section = "";
    let mut last_match: Option<String> = None;
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Some(sec) = parse_section_header(trimmed) {
            current_section = sec;
            continue;
        }
        if !current_section.eq_ignore_ascii_case(section) {
            continue;
        }
        if let Some((k, rest)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            last_match = Some(strip_inline_comment(rest).trim().to_string());
        }
    }
    last_match
}

/// Lossless, section-aware INI patcher.
///
/// Updates **every** matching occurrence of `key` across **all** matching `[section]` blocks
/// (preserving original key casing, spacing around `=`, inline comments, unrelated keys,
/// blank lines, BOM, and CRLF/LF line endings). Inserts missing keys at the end of the last
/// matching `[section]` block or appends missing sections cleanly.
pub fn patch_ini_text(original: &str, updates: &[(&str, &str, &str)]) -> String {
    let (has_bom, body) = match original.strip_prefix('\u{FEFF}') {
        Some(rest) => (true, rest),
        None => (false, original),
    };
    let eol = detect_eol(body);
    let trailing_newline = body.ends_with('\n') || body.is_empty();

    let mut lines: Vec<String> = if body.is_empty() {
        Vec::new()
    } else {
        body.split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
            .collect()
    };
    if trailing_newline && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }

    for &(section, key, new_val) in updates {
        apply_single_ini_update(&mut lines, section, key, new_val);
    }

    let mut out = String::with_capacity(original.len() + 128);
    if has_bom {
        out.push('\u{FEFF}');
    }
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push_str(eol);
        }
        out.push_str(line);
    }
    if !lines.is_empty() && trailing_newline {
        out.push_str(eol);
    }
    out
}

fn apply_single_ini_update(lines: &mut Vec<String>, section: &str, key: &str, new_val: &str) {
    let mut in_target_section = false;
    let mut last_section_start: Option<usize> = None;
    let mut last_section_end: usize = lines.len();
    let mut updated_any = false;

    for idx in 0..lines.len() {
        let trimmed = lines[idx].trim();
        if let Some(sec) = parse_section_header(trimmed) {
            if in_target_section {
                last_section_end = idx;
            }
            if sec.eq_ignore_ascii_case(section) {
                in_target_section = true;
                last_section_start = Some(idx);
                last_section_end = lines.len();
            } else {
                in_target_section = false;
            }
            continue;
        }
        if !in_target_section {
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Some(eq_pos) = lines[idx].find('=') {
            let lhs = &lines[idx][..eq_pos];
            if lhs.trim().eq_ignore_ascii_case(key) {
                let rhs = &lines[idx][eq_pos + 1..];
                let rhs_leading_ws = &rhs[..rhs.len() - rhs.trim_start().len()];
                let inline_comment = extract_inline_comment(rhs);
                let mut updated = format!("{lhs}={rhs_leading_ws}{new_val}");
                if !inline_comment.is_empty() {
                    updated.push_str(inline_comment);
                }
                lines[idx] = updated;
                updated_any = true;
            }
        }
    }

    if updated_any {
        return;
    }

    if let Some(start) = last_section_start {
        // Insert immediately after the last non-blank line inside the last matching section.
        let mut insert_at = last_section_end;
        while insert_at > start + 1 && lines[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }
        lines.insert(insert_at, format!("{key} = {new_val}"));
    } else {
        if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(format!("[{section}]"));
        lines.push(format!("{key} = {new_val}"));
    }
}

fn parse_section_header(trimmed: &str) -> Option<&str> {
    if !trimmed.starts_with('[') {
        return None;
    }
    let close = trimmed.find(']')?;
    let trailing = trimmed[close + 1..].trim();
    if !trailing.is_empty() && !trailing.starts_with(';') && !trailing.starts_with('#') {
        return None;
    }
    Some(trimmed[1..close].trim())
}

fn strip_inline_comment(rhs: &str) -> &str {
    let mut in_quotes = false;
    let bytes = rhs.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes
            && (b == b';' || b == b'#')
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
        {
            return &rhs[..i];
        }
    }
    rhs
}

fn extract_inline_comment(rhs: &str) -> &str {
    let val_part = strip_inline_comment(rhs);
    let comment_part = &rhs[val_part.len()..];
    if comment_part.is_empty() {
        return "";
    }
    let val_trimmed_end = val_part.trim_end().len();
    &rhs[val_trimmed_end..]
}

fn detect_eol(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Lossless, idempotent `user.ps1` updater.
///
/// Updates standalone active `$env:VAR = ...` lines in-place (preserving comments, while
/// skipping semicolon-chained commands so user code is never truncated), removes properly
/// terminated previous managed blocks (never deleting user lines if a start marker is
/// orphaned), and places remaining variables inside a delimited LivingPrism managed block.
pub fn patch_user_ps1(original: &str, vars: &[(&str, &str)]) -> String {
    let (has_bom, body) = match original.strip_prefix('\u{FEFF}') {
        Some(rest) => (true, rest),
        None => (false, original),
    };
    let eol = if body.is_empty() { "\r\n" } else { detect_eol(body) };

    let raw_lines: Vec<&str> = if body.is_empty() {
        Vec::new()
    } else {
        let mut v: Vec<&str> = body
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        if body.ends_with('\n') && v.last().is_some_and(|l| l.is_empty()) {
            v.pop();
        }
        v
    };

    // Extract lines from properly terminated LivingPrism managed blocks so partial updates
    // (like single toggles) preserve existing managed variables instead of wiping them.
    // An orphaned start marker drops ONLY that marker line so subsequent user lines are NEVER lost.
    let mut outside: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut existing_managed: Vec<String> = Vec::new();
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let trimmed = raw_lines[idx].trim();
        if trimmed == PS1_BLOCK_START {
            if let Some(rel_end) = raw_lines[idx + 1..]
                .iter()
                .position(|l| l.trim() == PS1_BLOCK_END)
            {
                for m_line in &raw_lines[idx + 1..idx + 1 + rel_end] {
                    if !m_line.trim().is_empty() {
                        existing_managed.push((*m_line).to_string());
                    }
                }
                idx += rel_end + 2;
                continue;
            }
            // Orphaned start marker: drop only this marker line and keep user code after it.
            idx += 1;
            continue;
        }
        if trimmed == PS1_BLOCK_END {
            // Orphaned end marker: drop cleanly.
            idx += 1;
            continue;
        }
        outside.push(raw_lines[idx].to_string());
        idx += 1;
    }

    // Track which variables were updated in-place outside the managed block.
    let mut handled: Vec<bool> = vec![false; vars.len()];
    let mut handled_outside_keys: Vec<&str> = Vec::new();
    for line in &mut outside {
        if let Some((var_name, prefix, trailing_comment)) = parse_ps1_env_assignment(line) {
            for (v_idx, &(k, v)) in vars.iter().enumerate() {
                if var_name.eq_ignore_ascii_case(k) {
                    let escaped = v.replace('\'', "''");
                    let mut updated = format!("{prefix}$env:{k} = '{escaped}'");
                    if !trailing_comment.is_empty() {
                        updated.push_str(&trailing_comment);
                    }
                    *line = updated;
                    handled[v_idx] = true;
                    handled_outside_keys.push(k);
                    break;
                }
            }
        }
    }

    // Merge previously managed lines with the requested updates (preserving untouched managed vars).
    // - Always strip retired managed keys (`LARP_HOST_FLOAT`, `LARP_TRUE_ASYNC_COMPUTE`,
    //   `LARP_UI_THEME`, `LARP_DARK_TITLE`) inside the managed block unless explicitly requested.
    // - When applying a preset/recommender update, also strip any previously recommender-managed
    //   key that the new preset intentionally omits (e.g. `LARP_ALIAS_SHARE` / `LARP_PACK_COPIES`
    //   when upgrading from an 8 GB GPU to a 16 GB / different-vendor GPU).
    // - Never touch lines outside `# >>> LivingPrism Managed Settings >>> ... # <<< LivingPrism Managed Settings <<<`.
    let is_recommender_update = vars
        .iter()
        .any(|(k, _)| is_recommender_managed_ps1_key(k));
    let mut merged_managed: Vec<String> = Vec::with_capacity(existing_managed.len() + vars.len() + 2);
    let mut saw_v100_stamp = false;
    let mut saw_v102_stamp = false;
    for line in existing_managed {
        if line.trim() == PS1_MIGRATION_STAMP_V100 {
            if !saw_v100_stamp {
                merged_managed.push(PS1_MIGRATION_STAMP_V100.to_string());
                saw_v100_stamp = true;
            }
            continue;
        }
        if line.trim() == PS1_MIGRATION_STAMP_V102 {
            if !saw_v102_stamp {
                merged_managed.push(PS1_MIGRATION_STAMP_V102.to_string());
                saw_v102_stamp = true;
            }
            continue;
        }
        if let Some((var_name, _, _)) = parse_ps1_env_assignment(&line) {
            if handled_outside_keys
                .iter()
                .any(|k| k.eq_ignore_ascii_case(&var_name))
            {
                continue;
            }
            let in_requested_vars = vars.iter().any(|(k, _)| k.eq_ignore_ascii_case(&var_name));
            if is_retired_managed_ps1_key(&var_name) && !in_requested_vars {
                continue;
            }
            if is_recommender_update
                && is_recommender_managed_ps1_key(&var_name)
                && !in_requested_vars
            {
                continue;
            }
            if let Some((v_idx, &(k, v))) = vars
                .iter()
                .enumerate()
                .find(|(_, (k, _))| k.eq_ignore_ascii_case(&var_name))
            {
                if !handled[v_idx] {
                    let escaped = v.replace('\'', "''");
                    merged_managed.push(format!("$env:{k} = '{escaped}'"));
                    handled[v_idx] = true;
                }
                continue;
            }
        }
        merged_managed.push(line);
    }

    for (i, &(k, v)) in vars.iter().enumerate() {
        if !handled[i] {
            let escaped = v.replace('\'', "''");
            merged_managed.push(format!("$env:{k} = '{escaped}'"));
        }
    }

    if !merged_managed.is_empty() {
        if !saw_v100_stamp {
            merged_managed.insert(0, PS1_MIGRATION_STAMP_V100.to_string());
        }
        if !saw_v102_stamp {
            let insert_at = merged_managed
                .iter()
                .position(|l| l.trim() == PS1_MIGRATION_STAMP_V100)
                .map_or(0, |p| p + 1);
            merged_managed.insert(insert_at, PS1_MIGRATION_STAMP_V102.to_string());
        }
    }

    // Trim excess trailing blank lines before appending the managed block.
    while outside.last().is_some_and(|l| l.trim().is_empty()) {
        outside.pop();
    }

    if !merged_managed.is_empty() {
        if !outside.is_empty() {
            outside.push(String::new());
        }
        outside.push(PS1_BLOCK_START.to_string());
        outside.extend(merged_managed);
        outside.push(PS1_BLOCK_END.to_string());
    }

    let mut out = String::with_capacity(original.len() + 256);
    if has_bom {
        out.push('\u{FEFF}');
    }
    for (i, line) in outside.iter().enumerate() {
        if i > 0 {
            out.push_str(eol);
        }
        out.push_str(line);
    }
    if !outside.is_empty() {
        out.push_str(eol);
    }
    out
}

fn parse_ps1_env_assignment(line: &str) -> Option<(String, String, String)> {
    let leading_ws_len = line.len() - line.trim_start().len();
    let trimmed = &line[leading_ws_len..];
    if trimmed.starts_with('#') || !trimmed.to_ascii_lowercase().starts_with("$env:") {
        return None;
    }
    let after_env = &trimmed[5..];
    let eq_pos = after_env.find('=')?;
    let var_name = after_env[..eq_pos].trim();
    if var_name.is_empty()
        || !var_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let rhs = &after_env[eq_pos + 1..];
    // Preserve semicolon-chained commands untouched (managed block at bottom overrides cleanly).
    if has_unquoted_semicolon_before_comment(rhs) {
        return None;
    }
    let comment = extract_ps1_comment(rhs).to_string();
    Some((
        var_name.to_string(),
        line[..leading_ws_len].to_string(),
        comment,
    ))
}

fn parse_ps1_env_assignment_with_value(line: &str) -> Option<(String, String, String, String)> {
    let leading_ws_len = line.len() - line.trim_start().len();
    let trimmed = &line[leading_ws_len..];
    if trimmed.starts_with('#') || !trimmed.to_ascii_lowercase().starts_with("$env:") {
        return None;
    }
    let after_env = &trimmed[5..];
    let eq_pos = after_env.find('=')?;
    let var_name = after_env[..eq_pos].trim();
    if var_name.is_empty()
        || !var_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let rhs = &after_env[eq_pos + 1..];
    if has_unquoted_semicolon_before_comment(rhs) {
        return None;
    }
    let comment = extract_ps1_comment(rhs);
    let val_part = rhs[..rhs.len() - comment.len()].trim();
    let unquoted = if val_part.len() >= 2 && val_part.starts_with('\'') && val_part.ends_with('\'')
    {
        val_part[1..val_part.len() - 1].replace("''", "'")
    } else if val_part.len() >= 2 && val_part.starts_with('"') && val_part.ends_with('"') {
        val_part[1..val_part.len() - 1].to_string()
    } else {
        val_part.to_string()
    };
    Some((
        var_name.to_string(),
        line[..leading_ws_len].to_string(),
        unquoted,
        comment.to_string(),
    ))
}

fn has_unquoted_semicolon_before_comment(rhs: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    for b in rhs.bytes() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double => return false,
            b';' if !in_single && !in_double => return true,
            _ => {}
        }
    }
    false
}

fn extract_ps1_comment(rhs: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = rhs.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if b == b'#' && !in_single && !in_double {
            let before = rhs[..i].trim_end().len();
            return &rhs[before..];
        }
    }
    ""
}

/// Read the effective (last-assignment-wins) `$env:VAR = ...` value from a PowerShell script.
pub fn read_ps1_env_value(content: &str, var_name: &str) -> Option<String> {
    let text = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut last_match: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || !trimmed.to_ascii_lowercase().starts_with("$env:") {
            continue;
        }
        let after_env = &trimmed[5..];
        let Some((lhs, rhs)) = after_env.split_once('=') else {
            continue;
        };
        if !lhs.trim().eq_ignore_ascii_case(var_name) {
            continue;
        }
        if has_unquoted_semicolon_before_comment(rhs) {
            continue;
        }
        let comment = extract_ps1_comment(rhs);
        let val_part = rhs[..rhs.len() - comment.len()].trim();
        let unquoted = if val_part.len() >= 2
            && val_part.starts_with('\'')
            && val_part.ends_with('\'')
        {
            val_part[1..val_part.len() - 1].replace("''", "'")
        } else if val_part.len() >= 2 && val_part.starts_with('"') && val_part.ends_with('"') {
            val_part[1..val_part.len() - 1].to_string()
        } else {
            val_part.to_string()
        };
        last_match = Some(unquoted);
    }
    last_match
}

// ============================================================================
// Automatic Timestamped Backups & Multi-Step 1-Click Rollback
// ============================================================================

#[derive(Debug, Clone)]
pub struct BackupEntry {
    pub id: String,
    pub dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct RollbackReport {
    pub backup_id: String,
    pub restored_files: Vec<PathBuf>,
}

fn current_backup_stamp() -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    let seq = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed) % 1000;
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}_{:03}_{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds, seq
    )
}

/// Create an automatic timestamped backup of all mutable config files inside
/// `<root>\_livingprism_backups\<timestamp>\` with a manifest mapping exact relative paths.
pub fn backup_configs(root: &Path) -> Result<PathBuf, ConfigError> {
    let backups_root = root.join(BACKUP_DIR_NAME);
    let stamp = current_backup_stamp();
    let backup_dir = backups_root.join(&stamp);
    fs::create_dir_all(&backup_dir).map_err(|e| io_err(&backup_dir, e))?;

    let settings_abs = resolve_settings_ini_path(root);
    let settings_rel = settings_abs
        .strip_prefix(root)
        .unwrap_or_else(|_| Path::new("settings.ini"))
        .to_path_buf();

    let ws = WorkspacePaths::from_root(root);
    let opti_rel = ws
        .optiscaler_ini()
        .strip_prefix(root)
        .unwrap_or_else(|_| Path::new("bin\\OptiScaler.ini"))
        .to_path_buf();

    let candidates: Vec<(&str, PathBuf)> = vec![
        ("settings.ini", settings_rel),
        ("user.ps1", PathBuf::from("user.ps1")),
        ("OptiScaler.ini", opti_rel),
        ("options.ini", PathBuf::from("options.ini")),
        (
            "ArabicVice.ini",
            PathBuf::from("mods").join("ArabicVice").join("ArabicVice.ini"),
        ),
    ];

    let mut manifest = String::from("# LivingPrism backup manifest v1\n");
    for (slot, rel_path) in candidates {
        let src = root.join(&rel_path);
        let rel_str = rel_path.to_string_lossy().replace('\\', "/");
        if src.is_file() {
            let bytes = fs::read(&src).map_err(|e| io_err(&src, e))?;
            let dst = backup_dir.join(slot);
            atomic_write_bytes(&dst, &bytes)?;
            manifest.push_str(&format!("FILE\t{slot}\t{rel_str}\n"));
        } else {
            manifest.push_str(&format!("ABSENT\t{slot}\t{rel_str}\n"));
        }
    }

    let manifest_path = backup_dir.join(MANIFEST_ACTIVE);
    atomic_write_bytes(&manifest_path, manifest.as_bytes())?;
    Ok(backup_dir)
}

/// List available un-restored backups sorted newest-first.
pub fn list_backups(root: &Path) -> Vec<BackupEntry> {
    let backups_root = root.join(BACKUP_DIR_NAME);
    let Ok(entries) = fs::read_dir(&backups_root) else {
        return Vec::new();
    };
    let mut list: Vec<BackupEntry> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.is_dir() && path.join(MANIFEST_ACTIVE).is_file() {
                let id = e.file_name().to_string_lossy().to_string();
                Some(BackupEntry { id, dir: path })
            } else {
                None
            }
        })
        .collect();
    list.sort_by(|a, b| b.id.cmp(&a.id));
    list
}

/// Restore exact original bytes from the newest active backup in `_livingprism_backups\`,
/// then non-destructively mark its manifest as restored (`manifest.restored.tsv`) so repeated
/// clicks walk cleanly backward through backup history while preserving all backup files on disk.
pub fn rollback_latest(root: &Path) -> Result<RollbackReport, ConfigError> {
    let backups = list_backups(root);
    let latest = backups.first().ok_or(ConfigError::NoBackupsAvailable)?;
    let manifest_path = latest.dir.join(MANIFEST_ACTIVE);
    let manifest = read_config_text(&manifest_path)?;

    let mut restored_files = Vec::new();
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(3, '\t');
        let kind = parts
            .next()
            .ok_or_else(|| ConfigError::CorruptManifest(manifest_path.clone()))?;
        let slot = parts
            .next()
            .ok_or_else(|| ConfigError::CorruptManifest(manifest_path.clone()))?;
        let rel = parts
            .next()
            .ok_or_else(|| ConfigError::CorruptManifest(manifest_path.clone()))?;

        let rel_path = validate_safe_relative(rel)?;
        let dst = root.join(&rel_path);
        match kind {
            "FILE" => {
                let safe_slot = validate_safe_relative(slot)?;
                let src = latest.dir.join(safe_slot);
                let bytes = fs::read(&src).map_err(|e| io_err(&src, e))?;
                atomic_write_bytes(&dst, &bytes)?;
                restored_files.push(dst);
            }
            "ABSENT" => {
                if dst.is_file() {
                    fs::remove_file(&dst).map_err(|e| io_err(&dst, e))?;
                    restored_files.push(dst);
                }
            }
            _ => return Err(ConfigError::CorruptManifest(manifest_path.clone())),
        }
    }

    // Mark this backup step as consumed without deleting any archived config files.
    let restored_manifest = latest.dir.join(MANIFEST_RESTORED);
    fs::rename(&manifest_path, &restored_manifest).map_err(|e| io_err(&manifest_path, e))?;

    Ok(RollbackReport {
        backup_id: latest.id.clone(),
        restored_files,
    })
}

fn validate_safe_relative(raw: &str) -> Result<PathBuf, ConfigError> {
    let p = Path::new(raw);
    if p.is_absolute() {
        return Err(ConfigError::UnsafePath(raw.to_string()));
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            _ => return Err(ConfigError::UnsafePath(raw.to_string())),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(ConfigError::UnsafePath(raw.to_string()));
    }
    Ok(clean)
}

// ============================================================================
// Addons & Localization Manager (LivingVice, ArabicVice, HijaziSubs guard)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddonState {
    Enabled,
    Disabled,
    NotInstalled,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArabicPackStatus {
    pub present: bool,
    pub version: u32,
    pub label_count: u32,
    pub subtitle_count: u32,
    pub size_bytes: u64,
}

impl ArabicPackStatus {
    pub fn badge(&self, is_ar: bool) -> String {
        if !self.present {
            return if is_ar {
                "غير مثبّت".to_string()
            } else {
                "Not Installed".to_string()
            };
        }
        let ver = if self.version >= 2 { "AVPK v2" } else { "AVPK v1" };
        let total = self.label_count.saturating_add(self.subtitle_count);
        if total > 0 {
            let formatted = format_u32_grouped(total);
            if is_ar {
                format!("{ver} · By LivingPrism · {formatted} نص")
            } else {
                format!("{ver} · By LivingPrism · {formatted} entries")
            }
        } else {
            format!("{ver} · By LivingPrism")
        }
    }
}

fn format_u32_grouped(n: u32) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Read-only inspection of `mods\ArabicVice\arabic_pack.bin` (`AVPK` v1/v2 binary header).
/// - `AVPK v1`: `[0..4]="AVPK", [4..8]=1, [8..12]=label_count, [12..16]=subtitle_count` (min 24 bytes)
/// - `AVPK v2`: `[0..4]="AVPK", [4..8]=2, [8..12]=flags, [12..16]=reserved, [16..20]=label_count, [20..24]=subtitle_count` (min 0x70 bytes)
pub fn inspect_arabic_pack(mods_dir: &Path) -> ArabicPackStatus {
    let active_pack = mods_dir.join("ArabicVice").join("arabic_pack.bin");
    let disabled_pack = mods_dir.join("ArabicVice").join("arabic_pack.bin.disabled");
    let pack_path = if active_pack.is_file() {
        active_pack
    } else if disabled_pack.is_file() {
        disabled_pack
    } else {
        return ArabicPackStatus::default();
    };
    let Ok(mut f) = fs::File::open(&pack_path) else {
        return ArabicPackStatus::default();
    };
    let size_bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut hdr = [0u8; 16];
    if f.read_exact(&mut hdr).is_err() || &hdr[0..4] != b"AVPK" {
        return ArabicPackStatus::default();
    }
    let version = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let valid_version_and_size =
        (version == 1 && size_bytes >= 24) || (version == 2 && size_bytes >= 0x70);
    if !valid_version_and_size {
        return ArabicPackStatus::default();
    }
    let (label_count, subtitle_count) = if version == 2 {
        let mut ext = [0u8; 8];
        if f.read_exact(&mut ext).is_err() {
            return ArabicPackStatus::default();
        }
        (
            u32::from_le_bytes([ext[0], ext[1], ext[2], ext[3]]),
            u32::from_le_bytes([ext[4], ext[5], ext[6], ext[7]]),
        )
    } else {
        (
            u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]),
            u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]),
        )
    };
    ArabicPackStatus {
        present: true,
        version,
        label_count,
        subtitle_count,
        size_bytes,
    }
}

/// `LivingPrism` engine presentation & shader prewarm switches stored in `user.ps1`.
/// Note: The LivingPrism Matte Charcoal & Warm Gold theme is locked 100% ON by default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineTweaksStatus {
    /// `LARP_CUSTOM_LOADING` (default ON when unset or `'1'`).
    pub custom_loading_screen: bool,
    /// `LARP_PREWARM_MODE`: `"smart"` (default — Fast + BG Warm) or `"full"` (Full, Zero Stutter).
    pub prewarm_mode: String,
    /// Cached warm pipeline entries in `cache\pipelines\warm-manifest-v1.bin` (`0` if absent/short).
    pub cached_warm_pipelines: u64,
    /// `LP_SHADER_CACHE_CAP_GB`: `"off"` (default), `"10"`, `"15"`, or `"20"`.
    pub shader_cache_cap: crate::cache_prune::ShaderCacheCap,
}

/// Normalize a shader prewarm mode value into the canonical engine enum (`"smart"` or `"full"`).
pub fn normalize_prewarm_mode(raw: &str) -> &'static str {
    if raw.trim().eq_ignore_ascii_case("full") {
        "full"
    } else {
        "smart"
    }
}

fn read_warm_manifest_entry(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    if crate::uninstall::is_link_reparse_point(path) {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() < 40 {
        return None;
    }
    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
    Some((mtime, (meta.len() - 40) / 32))
}

/// Lightweight read-only counter for cached warm pipelines written by `LivingPrismEngine`.
/// Scans direct child directories of `cache\pipelines` starting with `"blobs-"` (bounded `<= 64`,
/// skipping symlink/junction reparse points) for `<blobs-*>\warm-manifest-v1.bin` and selects the
/// most recently modified manifest (tie-breaking by largest `(len - 40) / 32`). Falls back to
/// top-level `cache\pipelines\warm-manifest-v1.bin` when no `blobs-*` manifest exists.
/// Refuses symlink/junction reparse points fail-closed.
pub fn count_cached_warm_pipelines(root: &Path) -> u64 {
    let ws = WorkspacePaths::from_root(root);
    let pipelines_dir = ws.cache_dir.join("pipelines");
    if crate::uninstall::is_link_reparse_point(&ws.cache_dir)
        || crate::uninstall::is_link_reparse_point(&pipelines_dir)
    {
        return 0;
    }

    let mut best: Option<(std::time::SystemTime, u64)> = None;
    if let Ok(entries) = fs::read_dir(&pipelines_dir) {
        let mut scanned_blobs = 0usize;
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().to_ascii_lowercase().starts_with("blobs-") {
                continue;
            }
            let sub_dir = entry.path();
            if crate::uninstall::is_link_reparse_point(&sub_dir) {
                continue;
            }
            if !fs::symlink_metadata(&sub_dir)
                .map(|m| m.is_dir())
                .unwrap_or(false)
            {
                continue;
            }
            scanned_blobs += 1;
            if scanned_blobs > 64 {
                break;
            }
            let manifest = sub_dir.join("warm-manifest-v1.bin");
            if let Some(cand) = read_warm_manifest_entry(&manifest) {
                let replace = match best {
                    None => true,
                    Some((best_mtime, best_count)) => {
                        cand.0 > best_mtime || (cand.0 == best_mtime && cand.1 > best_count)
                    }
                };
                if replace {
                    best = Some(cand);
                }
            }
        }
    }

    if let Some((_, count)) = best {
        return count;
    }

    read_warm_manifest_entry(&pipelines_dir.join("warm-manifest-v1.bin"))
        .map(|(_, count)| count)
        .unwrap_or(0)
}

pub fn inspect_engine_tweaks(root: &Path) -> EngineTweaksStatus {
    let text = read_config_text_or_empty_if_missing(&root.join("user.ps1")).unwrap_or_default();
    let custom_loading_screen = match read_ps1_env_value(&text, "LARP_CUSTOM_LOADING") {
        None => true,
        Some(v) => {
            let low = v.trim().to_ascii_lowercase();
            !matches!(low.as_str(), "0" | "off" | "false" | "no")
        }
    };
    let prewarm_mode = read_ps1_env_value(&text, "LARP_PREWARM_MODE")
        .map(|v| normalize_prewarm_mode(&v))
        .unwrap_or("smart")
        .to_string();
    let cached_warm_pipelines = count_cached_warm_pipelines(root);
    let shader_cache_cap = read_ps1_env_value(&text, "LP_SHADER_CACHE_CAP_GB")
        .map(|v| crate::cache_prune::ShaderCacheCap::from_config_str(&v))
        .unwrap_or_default();
    EngineTweaksStatus {
        custom_loading_screen,
        prewarm_mode,
        cached_warm_pipelines,
        shader_cache_cap,
    }
}

pub fn toggle_custom_loading_screen(root: &Path) -> Result<bool, ConfigError> {
    let cur = inspect_engine_tweaks(root).custom_loading_screen;
    let next = !cur;
    set_user_ps1_var(root, "LARP_CUSTOM_LOADING", if next { "1" } else { "0" })?;
    Ok(next)
}

/// Set `$env:LARP_PREWARM_MODE` (`"smart"` or `"full"`) losslessly in `user.ps1` with automatic backup.
pub fn set_prewarm_mode(root: &Path, mode: &str) -> Result<String, ConfigError> {
    let normalized = normalize_prewarm_mode(mode);
    set_user_ps1_var(root, "LARP_PREWARM_MODE", normalized)?;
    Ok(normalized.to_string())
}

/// Persist `$env:LP_SHADER_CACHE_CAP_GB` (`"off"`, `"10"`, `"15"`, `"20"`) losslessly in `user.ps1`.
pub fn set_shader_cache_cap(
    root: &Path,
    cap: crate::cache_prune::ShaderCacheCap,
) -> Result<crate::cache_prune::ShaderCacheCap, ConfigError> {
    set_user_ps1_var(root, "LP_SHADER_CACHE_CAP_GB", cap.as_config_str())?;
    Ok(cap)
}

fn set_user_ps1_var(root: &Path, var: &str, val: &str) -> Result<(), ConfigError> {
    let ps1_path = root.join("user.ps1");
    let orig = read_config_text_or_empty_if_missing(&ps1_path)?;
    let _backup = backup_configs(root)?;
    let patched = patch_user_ps1(&orig, &[(var, val)]);
    atomic_write_bytes(&ps1_path, patched.as_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddonsStatus {
    pub living_vice: AddonState,
    pub arabic_vice_installed: bool,
    pub arabic_vice_enabled: bool,
    pub arabic_vice_font: String,
    pub arabic_vice_translate_subtitles: bool,
    pub hijazi_subs_present: bool,
    pub arabic_pack: ArabicPackStatus,
}

/// Inspect addons strictly read-only.
/// NEVER opens, reads, or touches anything inside `mods\HijaziSubs\`.
pub fn inspect_addons(root: &Path) -> AddonsStatus {
    let mods = root.join("mods");
    let lv_on = mods.join("LivingVice.asi").is_file();
    let lv_off = mods.join("LivingVice.asi.disabled").is_file();
    let living_vice = if lv_on {
        AddonState::Enabled
    } else if lv_off {
        AddonState::Disabled
    } else {
        AddonState::NotInstalled
    };

    let av_dll_active = mods.join("ArabicVice.dll").is_file();
    let av_dll_disabled = mods.join("ArabicVice.dll.disabled").is_file();
    let av_ini_path = mods.join("ArabicVice").join("ArabicVice.ini");
    let av_ini_exists = av_ini_path.is_file();
    let arabic_vice_installed = (av_dll_active || av_dll_disabled) && av_ini_exists;

    let (arabic_vice_enabled, arabic_vice_font, arabic_vice_translate_subtitles) =
        if let Ok(content) = read_config_text(&av_ini_path) {
            let ini_enabled = read_ini_value(&content, "General", "Enabled")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let font = read_ini_value(&content, "Font", "FontName")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "Tahoma".to_string());
            let subs = read_ini_value(&content, "General", "TranslateSubtitles")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            // Active ONLY when mods\ArabicVice.dll is actually present AND Enabled = 1.
            (av_dll_active && ini_enabled, font, subs)
        } else {
            (false, "Tahoma".to_string(), false)
        };

    // Only check existence of HijaziSubs.asi; NEVER read anything inside mods\HijaziSubs\.
    let hijazi_subs_present = mods.join("HijaziSubs.asi").is_file();
    let arabic_pack = inspect_arabic_pack(&mods);

    AddonsStatus {
        living_vice,
        arabic_vice_installed,
        arabic_vice_enabled,
        arabic_vice_font,
        arabic_vice_translate_subtitles,
        hijazi_subs_present,
        arabic_pack,
    }
}

/// Clean non-destructive LivingVice toggle via rename (NEVER deletes!).
pub fn toggle_living_vice(root: &Path) -> Result<AddonState, ConfigError> {
    let mods = root.join("mods");
    let active = mods.join("LivingVice.asi");
    let disabled = mods.join("LivingVice.asi.disabled");

    if active.is_file() {
        fs::rename(&active, &disabled).map_err(|e| io_err(&active, e))?;
        Ok(AddonState::Disabled)
    } else if disabled.is_file() {
        fs::rename(&disabled, &active).map_err(|e| io_err(&disabled, e))?;
        Ok(AddonState::Enabled)
    } else {
        Err(ConfigError::NotInstalled("LivingVice"))
    }
}

/// Toggle `ArabicVice` cleanly with ZERO Arabic/English mixup:
/// - Turning OFF deactivates `mods\ArabicVice.dll` (-> `.disabled`) AND
///   `mods\ArabicVice\arabic_pack.bin` (-> `.disabled`) and sets `Enabled/TranslateMenus/TranslateSubtitles = 0`,
///   so the engine NEVER loads `ArabicVice.dll` or any Arabic strings.
/// - Turning ON restores `mods\ArabicVice.dll` & `arabic_pack.bin`, sets `Enabled = 1`, `TranslateMenus = 1`,
///   and applies the `HijaziSubs.asi` subtitle collision guard.
pub fn toggle_arabic_vice(root: &Path) -> Result<bool, ConfigError> {
    let status = inspect_addons(root);
    if !status.arabic_vice_installed {
        return Err(ConfigError::NotInstalled("ArabicVice"));
    }
    let mods = root.join("mods");
    let av_dir = mods.join("ArabicVice");
    let dll_on = mods.join("ArabicVice.dll");
    let dll_off = mods.join("ArabicVice.dll.disabled");
    let pack_on = av_dir.join("arabic_pack.bin");
    let pack_off = av_dir.join("arabic_pack.bin.disabled");

    for p in [&mods, &av_dir, &dll_on, &dll_off, &pack_on, &pack_off] {
        if crate::uninstall::is_link_reparse_point(p) {
            return Err(ConfigError::UnsafePath(p.display().to_string()));
        }
    }

    let next_enabled = !status.arabic_vice_enabled;
    if next_enabled {
        if !dll_on.is_file() && dll_off.is_file() {
            fs::rename(&dll_off, &dll_on).map_err(|e| io_err(&dll_off, e))?;
        }
        if !pack_on.is_file() && pack_off.is_file() {
            fs::rename(&pack_off, &pack_on).map_err(|e| io_err(&pack_off, e))?;
        }
        patch_arabic_vice_ini(root, Some(true), None, status.hijazi_subs_present)?;
    } else {
        patch_arabic_vice_ini(root, Some(false), None, status.hijazi_subs_present)?;
        if dll_on.is_file() {
            if dll_off.is_file() {
                fs::remove_file(&dll_off).map_err(|e| io_err(&dll_off, e))?;
            }
            fs::rename(&dll_on, &dll_off).map_err(|e| io_err(&dll_on, e))?;
        }
        if pack_on.is_file() {
            if pack_off.is_file() {
                fs::remove_file(&pack_off).map_err(|e| io_err(&pack_off, e))?;
            }
            fs::rename(&pack_on, &pack_off).map_err(|e| io_err(&pack_on, e))?;
        }
    }
    Ok(next_enabled)
}

/// Cycle `ArabicVice` `[Font] FontName` among Tahoma / Segoe UI / Arial with backup & HijaziSubs guard.
pub fn cycle_arabic_vice_font(root: &Path) -> Result<String, ConfigError> {
    let status = inspect_addons(root);
    if !status.arabic_vice_installed {
        return Err(ConfigError::NotInstalled("ArabicVice"));
    }
    let cur_idx = ARABIC_VICE_FONTS
        .iter()
        .position(|f| f.eq_ignore_ascii_case(&status.arabic_vice_font))
        .unwrap_or(0);
    let next_font = ARABIC_VICE_FONTS[(cur_idx + 1) % ARABIC_VICE_FONTS.len()];
    patch_arabic_vice_ini(root, None, Some(next_font), status.hijazi_subs_present)?;
    Ok(next_font.to_string())
}

fn patch_arabic_vice_ini(
    root: &Path,
    enabled: Option<bool>,
    font_name: Option<&str>,
    hijazi_subs_present: bool,
) -> Result<(), ConfigError> {
    let ini_path = root.join("mods").join("ArabicVice").join("ArabicVice.ini");
    let original = read_config_text(&ini_path)?;
    let _backup = backup_configs(root)?;

    let mut updates: Vec<(&str, &str, &str)> = Vec::new();
    if let Some(en) = enabled {
        updates.push(("General", "Enabled", if en { "1" } else { "0" }));
        updates.push(("General", "TranslateMenus", if en { "1" } else { "0" }));
        updates.push((
            "General",
            "TranslateSubtitles",
            if en && !hijazi_subs_present { "1" } else { "0" },
        ));
    } else {
        // Font cycle / non-toggle update: enforce HijaziSubs collision guard while preserving enabled state.
        let currently_enabled = read_ini_value(&original, "General", "Enabled")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        updates.push((
            "General",
            "TranslateSubtitles",
            if currently_enabled && !hijazi_subs_present {
                "1"
            } else {
                "0"
            },
        ));
    }
    if let Some(font) = font_name {
        updates.push(("Font", "FontName", font));
    }

    let patched = patch_ini_text(&original, &updates);
    atomic_write_bytes(&ini_path, patched.as_bytes())
}

/// Reconcile `mods\ArabicVice\ArabicVice.ini` `[General] TranslateSubtitles` with the presence
/// or absence of `mods\HijaziSubs.asi`:
/// - `HijaziSubs.asi` present -> `"0"` (never double-hook subtitles)
/// - `HijaziSubs.asi` absent  -> `"1"` (enable native `ArabicVice` subtitles & speaker RTL)
///
/// Fails closed with `ConfigError::UnsafePath` if `mods`, `mods\ArabicVice`, or `ArabicVice.ini`
/// is a link reparse point. Returns `Ok(false)` without touching disk if `ArabicVice.ini` does
/// not exist or `TranslateSubtitles` already equals the desired value. Otherwise patches ONLY
/// `[General] TranslateSubtitles` losslessly (preserving `Enabled`, `FontName`, and comments)
/// via `patch_ini_text` + `atomic_write_bytes` and returns `Ok(true)`.
pub fn sync_arabic_vice_subtitles(root: &Path) -> Result<bool, ConfigError> {
    let mods = root.join("mods");
    let av_dir = mods.join("ArabicVice");
    let ini_path = av_dir.join("ArabicVice.ini");

    if crate::uninstall::is_link_reparse_point(&mods) {
        return Err(ConfigError::UnsafePath(mods.display().to_string()));
    }
    if crate::uninstall::is_link_reparse_point(&av_dir) {
        return Err(ConfigError::UnsafePath(av_dir.display().to_string()));
    }
    if crate::uninstall::is_link_reparse_point(&ini_path) {
        return Err(ConfigError::UnsafePath(ini_path.display().to_string()));
    }
    if !ini_path.is_file() {
        return Ok(false);
    }

    let orig = read_config_text(&ini_path)?;
    let arabic_active = mods.join("ArabicVice.dll").is_file()
        && read_ini_value(&orig, "General", "Enabled")
            .map(|v| {
                let t = v.trim();
                t == "1" || t.eq_ignore_ascii_case("true")
            })
            .unwrap_or(false);
    let hijazi_subs_present = mods.join("HijaziSubs.asi").is_file();
    let desired = if arabic_active && !hijazi_subs_present {
        "1"
    } else {
        "0"
    };

    if read_ini_value(&orig, "General", "TranslateSubtitles").as_deref() == Some(desired) {
        return Ok(false);
    }

    let patched = patch_ini_text(&orig, &[("General", "TranslateSubtitles", desired)]);
    atomic_write_bytes(&ini_path, patched.as_bytes())?;
    Ok(true)
}

/// Returns `true` when `[picture] sync_interval` is missing, empty, `"default"`, or `"2"`
/// (Xbox's 24/30 FPS half-refresh lock) and should be normalized to `"1"`.
/// Strictly returns `false` for explicit `"0"` (VSync OFF) or `"1"` (full-rate VSync)
/// or any other explicit non-lock value.
pub fn sync_interval_needs_normalization(current: Option<&str>) -> bool {
    match current.map(str::trim) {
        None | Some("") => true,
        Some(v) => v.eq_ignore_ascii_case("default") || v == "2",
    }
}

/// Upgrade backfill & normalization for `settings.ini` `[picture] sync_interval`:
///
/// If an active `settings.ini` already exists and `[picture] sync_interval` is missing,
/// `"default"`, or `"2"` (Xbox's half-refresh 24/30 FPS lock / frame-time oscillations),
/// losslessly writes `sync_interval = 1` via `patch_ini_text` + `atomic_write_bytes`.
///
/// Safety invariants:
/// - Never creates a missing `settings.ini` (returns `Ok(false)` so first-run detection stays intact).
/// - Strictly preserves explicit `sync_interval = 0` (VSync OFF) and `sync_interval = 1`.
/// - Fails closed with `ConfigError::UnsafePath` if `root`, `data`, or any component leading to
///   `settings.ini` is a link reparse point (symlink / junction).
/// - Fails closed with `ConfigError::InvalidEncoding` on non-UTF-8/corrupt files without touching disk.
/// - Strictly idempotent: returns `Ok(true)` only when `sync_interval = 1` was written, else `Ok(false)`.
pub fn backfill_missing_sync_interval(root: &Path) -> Result<bool, ConfigError> {
    if crate::uninstall::is_link_reparse_point(root) {
        return Err(ConfigError::UnsafePath(root.display().to_string()));
    }
    let data_dir = root.join("data");
    if crate::uninstall::is_link_reparse_point(&data_dir) {
        return Err(ConfigError::UnsafePath(data_dir.display().to_string()));
    }

    let settings_path = resolve_settings_ini_path(root);
    let rel = settings_path
        .strip_prefix(root)
        .map_err(|_| ConfigError::UnsafePath(settings_path.display().to_string()))?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if crate::uninstall::is_link_reparse_point(&cur) {
            return Err(ConfigError::UnsafePath(cur.display().to_string()));
        }
    }

    if !settings_path.is_file() {
        return Ok(false);
    }

    let orig = read_config_text(&settings_path)?;
    let existing = read_ini_value(&orig, "picture", "sync_interval");
    if !sync_interval_needs_normalization(existing.as_deref()) {
        return Ok(false);
    }

    let patched = patch_ini_text(&orig, &[("picture", "sync_interval", "1")]);
    atomic_write_bytes(&settings_path, patched.as_bytes())?;
    Ok(true)
}

/// Pure text transformation for [`migrate_legacy_managed_settings`].
/// Returns `Some(updated)` only when at least one change was made inside a properly
/// terminated LivingPrism managed block; otherwise returns `None`.
fn migrate_legacy_managed_settings_text(original: &str) -> Option<String> {
    let (has_bom, body) = match original.strip_prefix('\u{FEFF}') {
        Some(rest) => (true, rest),
        None => (false, original),
    };
    if body.is_empty() {
        return None;
    }
    let eol = detect_eol(body);
    let trailing_newline = body.ends_with('\n');

    let mut raw_lines: Vec<&str> = body
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    if trailing_newline && raw_lines.last().is_some_and(|l| l.is_empty()) {
        raw_lines.pop();
    }

    // First pass: detect properly terminated managed blocks and whether `# lp-migrated: v1.0.0`
    // and `# lp-migrated: v1.0.2` are already stamped inside any managed block.
    let mut has_managed_block = false;
    let mut already_v100_migrated = false;
    let mut already_v102_migrated = false;
    let mut scan = 0usize;
    while scan < raw_lines.len() {
        if raw_lines[scan].trim() == PS1_BLOCK_START
            && let Some(rel_end) = raw_lines[scan + 1..]
                .iter()
                .position(|l| l.trim() == PS1_BLOCK_END)
        {
            has_managed_block = true;
            let block = &raw_lines[scan + 1..scan + 1 + rel_end];
            if block.iter().any(|l| l.trim() == PS1_MIGRATION_STAMP_V100) {
                already_v100_migrated = true;
            }
            if block.iter().any(|l| l.trim() == PS1_MIGRATION_STAMP_V102) {
                already_v102_migrated = true;
            }
            scan += rel_end + 2;
            continue;
        }
        scan += 1;
    }

    if !has_managed_block {
        return None;
    }

    // Second pass: rebuild verbatim outside managed blocks, migrating strictly inside
    // properly terminated managed blocks.
    let mut out_lines: Vec<String> = Vec::with_capacity(raw_lines.len() + 2);
    let mut changed = false;
    let mut stamped_v100_in_output = false;
    let mut stamped_v102_in_output = false;
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        if raw_lines[idx].trim() == PS1_BLOCK_START
            && let Some(rel_end) = raw_lines[idx + 1..]
                .iter()
                .position(|l| l.trim() == PS1_BLOCK_END)
        {
            out_lines.push(raw_lines[idx].to_string());
            if !already_v100_migrated && !stamped_v100_in_output {
                out_lines.push(PS1_MIGRATION_STAMP_V100.to_string());
                stamped_v100_in_output = true;
                changed = true;
            }
            if !already_v102_migrated && !stamped_v102_in_output {
                out_lines.push(PS1_MIGRATION_STAMP_V102.to_string());
                stamped_v102_in_output = true;
                changed = true;
            }
            for &m_line in &raw_lines[idx + 1..idx + 1 + rel_end] {
                if m_line.trim() == PS1_MIGRATION_STAMP_V100 {
                    if !stamped_v100_in_output {
                        out_lines.push(m_line.to_string());
                        stamped_v100_in_output = true;
                    } else {
                        changed = true;
                    }
                    continue;
                }
                if m_line.trim() == PS1_MIGRATION_STAMP_V102 {
                    if !stamped_v102_in_output {
                        out_lines.push(m_line.to_string());
                        stamped_v102_in_output = true;
                    } else {
                        changed = true;
                    }
                    continue;
                }
                if let Some((var_name, prefix, value, trailing_comment)) =
                    parse_ps1_env_assignment_with_value(m_line)
                {
                    if is_retired_managed_ps1_key(&var_name) {
                        changed = true;
                        continue;
                    }
                    if !already_v100_migrated
                        && var_name.eq_ignore_ascii_case("LARP_DLSS_PRESET")
                        && value.trim().eq_ignore_ascii_case("M")
                    {
                        out_lines.push(format!("{prefix}$env:{var_name} = 'K'{trailing_comment}"));
                        changed = true;
                        continue;
                    }
                    if !already_v102_migrated
                        && var_name.eq_ignore_ascii_case("LARP_PACK_COPIES")
                    {
                        changed = true;
                        continue;
                    }
                }
                out_lines.push(m_line.to_string());
            }
            out_lines.push(raw_lines[idx + 1 + rel_end].to_string());
            idx += rel_end + 2;
            continue;
        }
        out_lines.push(raw_lines[idx].to_string());
        idx += 1;
    }

    if !changed {
        return None;
    }

    let mut out = String::with_capacity(original.len() + 64);
    if has_bom {
        out.push('\u{FEFF}');
    }
    for (i, line) in out_lines.iter().enumerate() {
        if i > 0 {
            out.push_str(eol);
        }
        out.push_str(line);
    }
    if !out_lines.is_empty() && trailing_newline {
        out.push_str(eol);
    }
    Some(out)
}

/// Safe, idempotent, version-stamped v1.0.0 startup/launch migration for `user.ps1` managed blocks:
///
/// - Strips retired managed keys (`LARP_HOST_FLOAT`, `LARP_TRUE_ASYNC_COMPUTE`, `LARP_UI_THEME`,
///   `LARP_DARK_TITLE`) strictly inside `# >>> LivingPrism Managed Settings >>> ... # <<< LivingPrism Managed Settings <<<`.
/// - One-shot migrates managed-block `LARP_DLSS_PRESET = 'M'` -> `'K'` and stamps
///   `# lp-migrated: v1.0.0` inside the managed block so any later explicit user opt-in back to
///   `'M'` is strictly preserved.
/// - Never touches lines outside the managed block, never alters hand-written `user.ps1` files
///   without a properly terminated managed block, and never creates a missing `user.ps1`.
/// - Fails closed with `ConfigError::UnsafePath` on link reparse points (symlinks/junctions)
///   and `ConfigError::InvalidEncoding` on non-UTF-8/corrupt files without touching disk.
pub fn migrate_legacy_managed_settings(root: &Path) -> Result<bool, ConfigError> {
    if crate::uninstall::is_link_reparse_point(root) {
        return Err(ConfigError::UnsafePath(root.display().to_string()));
    }
    let ps1_path = root.join("user.ps1");
    if crate::uninstall::is_link_reparse_point(&ps1_path) {
        return Err(ConfigError::UnsafePath(ps1_path.display().to_string()));
    }
    if !ps1_path.is_file() {
        return Ok(false);
    }

    let orig = read_config_text(&ps1_path)?;
    let Some(patched) = migrate_legacy_managed_settings_text(&orig) else {
        return Ok(false);
    };

    atomic_write_bytes(&ps1_path, patched.as_bytes())?;
    Ok(true)
}

// ============================================================================
// System Health Inspector & play.log tail parser
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayLogSummary {
    pub log_exists: bool,
    pub last_fps: Option<f32>,
    pub last_vram_used_mb: Option<u32>,
    pub last_vram_budget_mb: Option<u32>,
    pub error_count: usize,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HealthReport {
    pub workspace_mode: WorkspaceMode,
    pub runtime_dir: PathBuf,
    pub engine_name: Option<String>,
    pub has_engine: bool,
    pub has_shaders: bool,
    pub shader_count: usize,
    pub has_agility_sdk: bool,
    pub has_fsr_runtime: bool,
    pub has_dlss_runtime: bool,
    pub has_dlss_complete: bool,
    pub has_xess_runtime: bool,
    pub has_xess_complete: bool,
    pub has_series_x_cmd: bool,
    pub has_series_s_cmd: bool,
    pub game_dir: Option<PathBuf>,
    pub game_dir_valid: bool,
    pub backup_count: usize,
    pub play_log: PlayLogSummary,
    /// Non-blocking virtual memory / pagefile preflight advisory (`commit < 26 GiB + adapter_vram`).
    pub pagefile_advisory: Option<crate::hardware::PagefilePreflightAdvisory>,
    /// Read-only NVIDIA `DXCache` stats (`applicable == false` / 0-I/O no-op on AMD/Intel).
    pub nvidia_dxcache: crate::nvidia_dxcache::NvidiaDxCacheStats,
}

impl HealthReport {
    pub fn can_launch(&self) -> bool {
        self.has_engine && self.game_dir_valid
    }

    /// Return short tags (`"D3D12"`, `"FSR"`, and on NVIDIA `"DLSS"`) for required third-party
    /// official runtimes currently missing from `<runtime_dir>`.
    pub fn missing_required_runtimes(&self, vendor: crate::hardware::GpuVendor) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if !self.has_agility_sdk {
            missing.push("D3D12");
        }
        if !self.has_fsr_runtime {
            missing.push("FSR");
        }
        if vendor == crate::hardware::GpuVendor::Nvidia && !self.has_dlss_complete {
            missing.push("DLSS");
        }
        if vendor == crate::hardware::GpuVendor::Intel && !self.has_xess_runtime {
            missing.push("XeSS");
        }
        missing
    }
}

const FSR_HEALTH_DLLS: [&str; 3] = [
    "amd_fidelityfx_loader_dx12.dll",
    "amd_fidelityfx_upscaler_dx12.dll",
    "amd_fidelityfx_framegeneration_dx12.dll",
];

const DLSS_HEALTH_DLLS: [&str; 3] = ["nvngx_dlss.dll", "nvngx_dlssd.dll", "nvngx_dlssg.dll"];
const XESS_CORE_DLLS: [&str; 3] = ["libxess.dll", "libxess_fg.dll", "libxell.dll"];
const XESS_ALL_DLLS: [&str; 4] = [
    "libxess.dll",
    "libxess_fg.dll",
    "libxell.dll",
    "libxess_dx11.dll",
];

fn is_real_nonempty_file(path: &Path) -> bool {
    !crate::uninstall::is_reparse_point(path)
        && fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn has_all_files(dir: &Path, names: &[&str]) -> bool {
    !crate::uninstall::is_reparse_point(dir)
        && names
            .iter()
            .all(|name| is_real_nonempty_file(&dir.join(name)))
}

/// Strictly read-only runtime health audit supporting both Portable (`bin\`) and Managed (`runtime\`).
pub fn inspect_health(root: &Path) -> HealthReport {
    let ws = WorkspacePaths::from_root(root);
    let rt = &ws.runtime_dir;
    let safe_rt = !crate::uninstall::is_reparse_point(&ws.root)
        && !crate::uninstall::is_reparse_point(rt);
    let engine_exe = if safe_rt {
        find_engine_exe(rt).filter(|p| is_real_nonempty_file(p))
    } else {
        None
    };
    let has_engine = engine_exe.is_some();
    let engine_name = engine_exe
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    let shader_dir = rt.join("shader-replace");
    let has_shaders = safe_rt && !crate::uninstall::is_reparse_point(&shader_dir) && shader_dir.is_dir();
    let shader_count = if has_shaders {
        fs::read_dir(&shader_dir)
            .map(|rd| rd.flatten().count())
            .unwrap_or(0)
    } else {
        0
    };
    let d3d12_dir = rt.join("D3D12");
    let has_agility_sdk = safe_rt
        && !crate::uninstall::is_reparse_point(&d3d12_dir)
        && is_real_nonempty_file(&d3d12_dir.join("D3D12Core.dll"));
    let has_fsr_runtime = safe_rt && has_all_files(&rt.join("fsr"), &FSR_HEALTH_DLLS);
    let dlss_dir = rt.join("dlss");
    let has_dlss_runtime = safe_rt
        && !crate::uninstall::is_reparse_point(&dlss_dir)
        && is_real_nonempty_file(&dlss_dir.join("nvngx_dlss.dll"));
    let has_dlss_complete = safe_rt && has_all_files(&dlss_dir, &DLSS_HEALTH_DLLS);
    let xess_dir = rt.join("xess");
    let has_xess_runtime = safe_rt && has_all_files(&xess_dir, &XESS_CORE_DLLS);
    let has_xess_complete = safe_rt && has_all_files(&xess_dir, &XESS_ALL_DLLS);
    let has_series_x_cmd = root.join("series-x.cmd").is_file();
    let has_series_s_cmd = root.join("series-s.cmd").is_file();
    let game_dir = read_game_dir(root);
    let game_dir_valid = game_dir.as_deref().is_some_and(validate_game_dir);
    let backup_count = list_backups(root).len();
    let play_log = parse_play_log_tail(&ws.logs_dir.join("play.log"));

    HealthReport {
        workspace_mode: ws.mode,
        runtime_dir: ws.runtime_dir,
        engine_name,
        has_engine,
        has_shaders,
        shader_count,
        has_agility_sdk,
        has_fsr_runtime,
        has_dlss_runtime,
        has_dlss_complete,
        has_xess_runtime,
        has_xess_complete,
        has_series_x_cmd,
        has_series_s_cmd,
        game_dir,
        game_dir_valid,
        backup_count,
        play_log,
        pagefile_advisory: None,
        nvidia_dxcache: crate::nvidia_dxcache::NvidiaDxCacheStats::default(),
    }
}

/// Strictly read-only runtime + hardware preflight health audit:
/// - Evaluates the non-blocking virtual memory / pagefile advisory (`ullTotalPageFile < 26 GiB + adapter_vram`).
/// - When `scan_nvidia_dxcache` is `true` and `vendor == GpuVendor::Nvidia`, inspects
///   `LivingPrismEngine` entries inside `%LOCALAPPDATA%\NVIDIA\DXCache` (strictly 0-I/O no-op on AMD/Intel).
pub fn inspect_health_with_hardware(
    root: &Path,
    vendor: crate::hardware::GpuVendor,
    adapter_vram_mb: u64,
    ram_total_mb: u64,
    mem_commit: &crate::hardware::MemoryCommitInfo,
    scan_nvidia_dxcache: bool,
) -> HealthReport {
    let mut report = inspect_health(root);
    report.pagefile_advisory =
        crate::hardware::evaluate_pagefile_preflight(mem_commit, adapter_vram_mb);
    report.nvidia_dxcache = if scan_nvidia_dxcache {
        crate::nvidia_dxcache::inspect_nvidia_dxcache(vendor, ram_total_mb)
    } else {
        crate::nvidia_dxcache::NvidiaDxCacheStats {
            applicable: vendor == crate::hardware::GpuVendor::Nvidia,
            threshold_bytes: if vendor == crate::hardware::GpuVendor::Nvidia {
                crate::nvidia_dxcache::dxcache_threshold_bytes(ram_total_mb)
            } else {
                0
            },
            ..Default::default()
        }
    };
    report
}

/// Parse the last 64 KiB of `logs\play.log` for recent FPS, VRAM usage, and error indicators.
pub fn parse_play_log_tail(log_path: &Path) -> PlayLogSummary {
    let Ok(mut file) = fs::File::open(log_path) else {
        return PlayLogSummary::default();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let tail_bytes: u64 = 64 * 1024;
    if len > tail_bytes {
        let _ = file.seek(SeekFrom::Start(len - tail_bytes));
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return PlayLogSummary {
            log_exists: true,
            ..Default::default()
        };
    }
    let text = String::from_utf8_lossy(&buf);
    parse_play_log_text(&text)
}

pub fn parse_play_log_text(text: &str) -> PlayLogSummary {
    let mut summary = PlayLogSummary {
        log_exists: true,
        ..Default::default()
    };

    for line in text.lines() {
        if let Some(fps) = extract_fps_from_log_line(line) {
            summary.last_fps = Some(fps);
        }
        if let Some((used, budget)) = extract_vram_from_log_line(line) {
            summary.last_vram_used_mb = Some(used);
            summary.last_vram_budget_mb = Some(budget);
        }
        let lower = line.to_ascii_lowercase();
        if line.contains(" ERROR ")
            || lower.contains("panicked at")
            || lower.contains("dxgi_error_device_removed")
            || lower.contains("device hung")
        {
            summary.error_count += 1;
            summary.last_error = Some(line.trim().chars().take(120).collect());
        }
    }
    summary
}

fn extract_fps_from_log_line(line: &str) -> Option<f32> {
    let marker = " fps";
    let idx = line.find(marker)?;
    let before = line[..idx].trim_end();
    let token = before.rsplit_once(|c: char| c.is_whitespace() || c == ':')?.1;
    let fps: f32 = token.parse().ok()?;
    if fps.is_finite() && fps > 0.0 && fps < 1000.0 {
        Some(fps)
    } else {
        None
    }
}

fn extract_vram_from_log_line(line: &str) -> Option<(u32, u32)> {
    let used_marker = "in use ";
    let u_pos = line.find(used_marker)?;
    let after_u = &line[u_pos + used_marker.len()..];
    let used_str = after_u.split_whitespace().next()?;
    let used: u32 = used_str.trim_end_matches(',').parse().ok()?;

    let budget_marker = "budget of ";
    let budget = if let Some(b_pos) = after_u.find(budget_marker) {
        let after_b = &after_u[b_pos + budget_marker.len()..];
        after_b
            .split_whitespace()
            .next()
            .and_then(|s| s.trim_end_matches(',').parse().ok())
            .unwrap_or(0)
    } else {
        0
    };
    Some((used, budget))
}
