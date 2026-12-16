//! Free 1-Click GitHub Auto-Updater for `LivingPrism` (`v1.0.0-beta.8+`).
//!
//! ZERO new external crates (100% pure Rust + native Win32 `WinHTTP` + `ToolHelp32`).
//!
//! HARD SECURITY & DATA-PROTECTION INVARIANTS:
//! - Background check is strictly READ-ONLY metadata fetch (NEVER auto-downloads binaries!).
//! - Strict HTTPS-only host allowlist (`api.github.com`, `github.com`,
//!   `objects.githubusercontent.com`, `release-assets.githubusercontent.com`) enforced BEFORE
//!   every TCP/TLS connection and on every manual redirect hop (TLS 1.2 / 1.3 only, port 443 only).
//! - Mandatory `SHA256SUMS.txt` FIPS-180-4 SHA-256 verification of the release ZIP (and any
//!   listed per-binary hashes) before touching a single workspace file; hard abort & temp cleanup
//!   on even a 1-bit mismatch.
//! - Refuses to update while `LivingPrismEngine.exe`, `larp.exe`, or `game_scarlett_master.exe`
//!   is running, and refuses any Windows symlink/junction/reparse point along workspace or target.
//! - Extracts ONLY strict allowlisted release files (`bin/LivingPrismEngine.exe`,
//!   `bin/shader-replace/<...>`, `mods/ArabicVice.dll`, Create-If-Missing
//!   `mods/ArabicVice/ArabicVice.ini`, `CREDITS.md`, `LICENSE`, and `LivingPrism.exe` -> `.new`).
//! - NEVER touches `saves\`, `data\`, `cache\`, `game-dir.txt`, `user.ps1`,
//!   `mods\ArabicVice\arabic_pack.bin`, `mods\LivingVice.asi`, `mods\ViceHook.dll`,
//!   `bin\fsr\`, `bin\dlss\`, `bin\xess\`, `bin\D3D12\D3D12Core.dll`, or `bin\OptiScaler.ini`.
//! - Safe Windows in-place self-swap (`LivingPrism.exe` -> `.old`, `.new` -> `LivingPrism.exe`)
//!   with automatic rollback on rename failure and silent `.old` cleanup on next startup.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
    WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_OPTION_URL,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpQueryOption, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::bundle::{Sha256Hasher, hex_encode_32, sha256_hex};
use crate::config::WorkspacePaths;
use crate::diagnostics::{ENGINE_LAUNCH_MUTEX_NAME, NamedMutexGuard};
use crate::runtime_dl::{
    ParsedHttpsUrl, for_each_zip_entry, parse_https_url, validate_zip_entry_path,
};
use crate::uninstall::is_reparse_point;

/// Current LivingPrism release tag compiled into this launcher binary.
/// Automatically injected from `LIVINGPRISM_RELEASE_TAG` by CI on tag builds
/// so released binaries can never drift behind their own GitHub release tag.
pub const CURRENT_RELEASE_TAG: &str = match option_env!("LIVINGPRISM_RELEASE_TAG") {
    Some(tag) if !tag.is_empty() => tag,
    _ => "v1.0.1",
};

/// Read-only GitHub Releases API endpoint (includes pre-releases; newest 5 releases).
pub const GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/LivingPrism/LivingPrism/releases?per_page=5";

/// Canonical GitHub Releases web page prefix for Release Notes links.
pub const GITHUB_RELEASES_WEB_URL: &str = "https://github.com/LivingPrism/LivingPrism/releases";

/// HTTP User-Agent required by the GitHub REST API.
pub const UPDATER_USER_AGENT: &str = "LivingPrism-Updater/1.0";

/// Staging directory inside `ws.root` for verified update downloads (deleted automatically).
pub const UPDATE_STAGING_DIR_NAME: &str = ".update_staging";

/// Strict exact-match HTTPS host allowlist for all updater network requests & redirects.
pub const ALLOWED_UPDATE_HOSTS: [&str; 4] = [
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

const MAX_API_JSON_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SHA256SUMS_BYTES: u64 = 256 * 1024;
const MAX_UPDATE_ZIP_BYTES: u64 = 256 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 5;
const MAX_JSON_DEPTH: usize = 32;
const RENAME_RETRY_MS: [u64; 5] = [25, 50, 100, 150, 200];
const CLEANUP_RETRY_MS: [u64; 5] = [25, 45, 75, 100, 150];

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

// ============================================================================
// Semver + Pre-Release Tag Parsing & Comparison
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PreRelease {
    Alpha(u64),
    Beta(u64),
    Rc(u64),
    Stable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleaseVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: PreRelease,
}

/// Strictly parse a LivingPrism release tag (`vMAJOR.MINOR.PATCH` with optional
/// `-alpha.N`, `-beta.N`, or `-rc.N`). Returns `None` on malformed/unsupported tags.
pub fn parse_release_tag(raw: &str) -> Option<ReleaseVersion> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);

    let (core, pre_opt) = match body.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (body, None),
    };

    let mut parts = core.split('.');
    let major = parse_ascii_u64(parts.next()?)?;
    let minor = parse_ascii_u64(parts.next()?)?;
    let patch = parse_ascii_u64(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }

    let pre = match pre_opt {
        None => PreRelease::Stable,
        Some(pre_str) => {
            let (kind, num_str) = pre_str.split_once('.')?;
            let num = parse_ascii_u64(num_str)?;
            if kind.eq_ignore_ascii_case("alpha") {
                PreRelease::Alpha(num)
            } else if kind.eq_ignore_ascii_case("beta") {
                PreRelease::Beta(num)
            } else if kind.eq_ignore_ascii_case("rc") {
                PreRelease::Rc(num)
            } else {
                return None;
            }
        }
    };

    Some(ReleaseVersion {
        major,
        minor,
        patch,
        pre,
    })
}

fn parse_ascii_u64(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

/// Compare two release tags (`current` vs `latest`) using semver + pre-release precedence:
/// `v1.0.0-beta.8 < v1.0.0-beta.9 < v1.0.0-beta.10 < v1.0.0-rc.1 < v1.0.0`.
///
/// Fails closed to `Ordering::Equal` if either tag is invalid so malformed tags can never
/// trigger false updates.
pub fn compare_release_tags(current: &str, latest: &str) -> Ordering {
    match (parse_release_tag(current), parse_release_tag(latest)) {
        (Some(c), Some(l)) => c.cmp(&l),
        _ => Ordering::Equal,
    }
}

/// Returns `true` strictly when BOTH tags are valid and `latest > current`.
pub fn is_newer_release(current: &str, latest: &str) -> bool {
    matches!(
        (parse_release_tag(current), parse_release_tag(latest)),
        (Some(c), Some(l)) if l > c
    )
}

// ============================================================================
// Strict HTTPS Host Allowlist & Release URL Validation
// ============================================================================

/// Returns `true` strictly for exact matches against the 4 allowlisted GitHub HTTPS hosts.
/// Never allows subdomains or suffix tricks (e.g. `github.com.evil.com`).
pub fn is_allowed_update_host(host: &str) -> bool {
    ALLOWED_UPDATE_HOSTS
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

fn has_forbidden_url_traversal(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("..")
        || low.contains("%2e")
        || low.contains("%2f")
        || low.contains("%5c")
}

fn url_path_only(path_and_query: &str) -> &str {
    path_and_query
        .split_once('?')
        .map_or(path_and_query, |(p, _)| p)
}

fn parse_base_allowlisted_https_url(url: &str) -> Result<ParsedHttpsUrl, String> {
    if url.is_empty()
        || url.contains('\\')
        || url.contains('#')
        || !url.bytes().all(|b| (0x21..=0x7E).contains(&b))
    {
        return Err("Refusing malformed updater URL".to_string());
    }
    let parsed = parse_https_url(url)?;
    if parsed.port != 443 {
        return Err(format!(
            "Refusing non-standard HTTPS port ({}) in updater URL",
            parsed.port
        ));
    }
    if !is_allowed_update_host(&parsed.host) {
        return Err(format!(
            "Refusing non-allowlisted update host: {}",
            parsed.host
        ));
    }
    let path_only = url_path_only(&parsed.path_and_query);
    if has_forbidden_url_traversal(path_only) {
        return Err("Refusing path traversal or encoded separator in updater URL".to_string());
    }
    Ok(parsed)
}

/// Strictly validate an updater URL: MUST be `https://`, port `443`, ASCII printable without
/// whitespace/backslashes/userinfo/fragments/traversal (`..`, `%2e`, `%2f`, `%5c`), host in
/// `ALLOWED_UPDATE_HOSTS`, and repo-scoped for `github.com` (`/LivingPrism/LivingPrism/releases/download/...`)
/// and `api.github.com` (`/repos/LivingPrism/LivingPrism/releases...`).
pub fn validate_allowed_https_url(url: &str) -> Result<ParsedHttpsUrl, String> {
    let parsed = parse_base_allowlisted_https_url(url)?;
    let path_only = url_path_only(&parsed.path_and_query);
    if parsed.host.eq_ignore_ascii_case("github.com") {
        if has_forbidden_url_traversal(&parsed.path_and_query) {
            return Err("Refusing path traversal or encoded separator in GitHub URL".to_string());
        }
        const DOWNLOAD_PREFIX: &str = "/LivingPrism/LivingPrism/releases/download/";
        if !path_only.starts_with(DOWNLOAD_PREFIX) || path_only.len() <= DOWNLOAD_PREFIX.len() {
            return Err(format!(
                "Refusing non-LivingPrism GitHub download path: {}",
                parsed.path_and_query
            ));
        }
    } else if parsed.host.eq_ignore_ascii_case("api.github.com") {
        if has_forbidden_url_traversal(&parsed.path_and_query) {
            return Err(
                "Refusing path traversal or encoded separator in GitHub API URL".to_string(),
            );
        }
        if path_only != "/repos/LivingPrism/LivingPrism/releases"
            && !path_only.starts_with("/repos/LivingPrism/LivingPrism/releases/")
        {
            return Err(format!(
                "Refusing non-LivingPrism GitHub API path: {}",
                parsed.path_and_query
            ));
        }
    } else if let Some((_, query)) = parsed.path_and_query.split_once('?') {
        // Signed CDN redirects (`objects.githubusercontent.com`, `release-assets.githubusercontent.com`)
        // may legitimately carry `%2F` inside base64 SAS `sig=` query values, while path traversal and
        // `%2e` / `%5c` / `..` remain strictly forbidden everywhere.
        let q_low = query.to_ascii_lowercase();
        if q_low.contains("..") || q_low.contains("%2e") || q_low.contains("%5c") {
            return Err("Refusing traversal or encoded separator in CDN URL query".to_string());
        }
    }
    Ok(parsed)
}

/// Validate a GitHub Release Notes `html_url` strictly belongs to `LivingPrism/LivingPrism`
/// and contains no traversal or percent-encoded path separators.
pub fn validate_release_page_url(url: &str) -> bool {
    let Ok(parsed) = parse_base_allowlisted_https_url(url) else {
        return false;
    };
    if !parsed.host.eq_ignore_ascii_case("github.com")
        || has_forbidden_url_traversal(&parsed.path_and_query)
    {
        return false;
    }
    let path_only = url_path_only(&parsed.path_and_query);
    path_only == "/LivingPrism/LivingPrism/releases"
        || path_only.starts_with("/LivingPrism/LivingPrism/releases/")
}

// ============================================================================
// Release Metadata Types & Minimal Pure-Rust RFC-8259 JSON Parser
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub prerelease: bool,
    pub html_url: String,
    pub summary: String,
    pub zip_asset_name: String,
    pub zip_download_url: String,
    pub zip_size: u64,
    pub sha256sums_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpdateAvailable(ReleaseInfo),
    UpToDate {
        current_tag: String,
        latest_tag: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyUpdateReport {
    pub tag_name: Option<String>,
    pub zip_sha256: String,
    pub updated_files: Vec<PathBuf>,
    pub preserved_configs: usize,
    pub skipped_unlisted_entries: usize,
    pub target_exe_path: PathBuf,
    pub staged_exe_path: PathBuf,
    pub swapped_old_exe: Option<PathBuf>,
}

/// Format an asset byte size concisely (e.g. `~22 MB`, `~1.4 MB`, `< 1 MB`).
pub fn format_release_size_mb(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes == 0 {
        return String::new();
    }
    let mb = (bytes as f64) / MIB;
    if mb < 1.0 {
        "< 1 MB".to_string()
    } else if mb < 10.0 {
        format!("~{mb:.1} MB")
    } else {
        format!("~{:.0} MB", mb.round())
    }
}

#[derive(Debug)]
enum JsonValue {
    Null,
    Bool(bool),
    Uint(u64),
    OtherNumber,
    Str(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Uint(n) => Some(*n),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object()?
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        let trimmed = input.strip_prefix('\u{FEFF}').unwrap_or(input);
        Self {
            bytes: trimmed.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_root(&mut self) -> Result<JsonValue, String> {
        let val = self.parse_value(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err("Unexpected trailing data in JSON payload".to_string());
        }
        Ok(val)
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded safety limit".to_string());
        }
        self.skip_ws();
        let b = self
            .peek()
            .ok_or_else(|| "Unexpected end of JSON input".to_string())?;
        match b {
            b'{' => self.parse_object(depth + 1),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string().map(JsonValue::Str),
            b't' => self.consume_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.consume_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.consume_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(format!("Unexpected JSON token byte 0x{b:02X}")),
        }
    }

    fn consume_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, String> {
        let end = self.pos + lit.len();
        if self.bytes.get(self.pos..end) == Some(lit) {
            self.pos = end;
            Ok(val)
        } else {
            Err("Invalid JSON literal".to_string())
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err("Expected string key in JSON object".to_string());
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("Expected ':' after JSON object key".to_string());
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err("Expected ',' or '}' in JSON object".to_string()),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            let val = self.parse_value(depth)?;
            items.push(val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err("Expected ',' or ']' in JSON array".to_string()),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1; // opening '"'
        let mut out = String::new();
        let mut chunk_start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                let slice = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                    .map_err(|_| "Invalid UTF-8 in JSON string".to_string())?;
                out.push_str(slice);
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                return Err("Unescaped control character in JSON string".to_string());
            }
            if b == b'\\' {
                let slice = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                    .map_err(|_| "Invalid UTF-8 in JSON string".to_string())?;
                out.push_str(slice);
                self.pos += 1;
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| "Truncated escape in JSON string".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex_u16()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate must be followed by \uXXXX low surrogate.
                            if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                return Err("Unpaired UTF-16 high surrogate in JSON".to_string());
                            }
                            self.pos += 2;
                            let low = self.parse_hex_u16()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("Invalid UTF-16 low surrogate in JSON".to_string());
                            }
                            let cp = 0x1_0000
                                + ((u32::from(code) - 0xD800) << 10)
                                + (u32::from(low) - 0xDC00);
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| "Invalid surrogate scalar in JSON".to_string())?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err("Unexpected UTF-16 low surrogate in JSON".to_string());
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| "Invalid unicode escape in JSON".to_string())?;
                            out.push(ch);
                        }
                    }
                    _ => return Err("Invalid escape sequence in JSON string".to_string()),
                }
                chunk_start = self.pos;
            } else {
                self.pos += 1;
            }
        }
        Err("Unterminated JSON string".to_string())
    }

    fn parse_hex_u16(&mut self) -> Result<u16, String> {
        let hex = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "Truncated \\uXXXX escape in JSON".to_string())?;
        let s = std::str::from_utf8(hex)
            .map_err(|_| "Non-ASCII \\uXXXX escape in JSON".to_string())?;
        let val = u16::from_str_radix(s, 16)
            .map_err(|_| "Invalid hex digits in \\uXXXX escape".to_string())?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        let mut is_uint = true;
        if self.peek() == Some(b'-') {
            is_uint = false;
            self.pos += 1;
        }
        let digits_start = self.pos;
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return Err("Invalid JSON number".to_string()),
        }
        if self.pos == digits_start {
            return Err("Invalid JSON number".to_string());
        }
        if self.peek() == Some(b'.') {
            is_uint = false;
            self.pos += 1;
            let frac_start = self.pos;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err("Invalid JSON fractional number".to_string());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_uint = false;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err("Invalid JSON exponent".to_string());
            }
        }
        if is_uint
            && let Ok(s) = std::str::from_utf8(&self.bytes[start..self.pos])
            && let Ok(n) = s.parse::<u64>()
        {
            Ok(JsonValue::Uint(n))
        } else {
            Ok(JsonValue::OtherNumber)
        }
    }
}

fn summarize_release_body(body: &str) -> String {
    let mut picked: Vec<String> = Vec::new();
    for raw_line in body.lines() {
        let line = raw_line
            .trim()
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '•'])
            .trim();
        if line.is_empty()
            || line.eq_ignore_ascii_case("highlights")
            || line.eq_ignore_ascii_case("how to update")
            || line.eq_ignore_ascii_case("credits")
        {
            continue;
        }
        let cleaned = line.replace("**", "").replace('`', "");
        if !cleaned.is_empty() {
            picked.push(cleaned);
            if picked.len() >= 2 {
                break;
            }
        }
    }
    let joined = picked.join(" · ");
    let mut out = String::new();
    for (idx, ch) in joined.chars().enumerate() {
        if idx >= 180 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Parse the GitHub Releases API JSON array (`GET /repos/LivingPrism/LivingPrism/releases?per_page=5`)
/// and return the newest non-draft release (including pre-releases) that ships BOTH:
/// - `LivingPrism-<tag>-win64.zip` (valid allowlisted HTTPS URL + size > 0)
/// - `SHA256SUMS.txt` (valid allowlisted HTTPS URL)
pub fn parse_github_releases_json(json: &str) -> Result<Option<ReleaseInfo>, String> {
    let root = JsonParser::new(json).parse_root()?;
    let releases = root
        .as_array()
        .ok_or_else(|| "GitHub releases response is not a JSON array".to_string())?;

    let mut best: Option<(ReleaseVersion, ReleaseInfo)> = None;

    for item in releases {
        if item.as_object().is_none() {
            continue;
        }
        if item.get("draft").and_then(JsonValue::as_bool).unwrap_or(true) {
            continue;
        }
        let Some(tag_name) = item.get("tag_name").and_then(JsonValue::as_str) else {
            continue;
        };
        let Some(ver) = parse_release_tag(tag_name) else {
            continue;
        };
        let prerelease = item
            .get("prerelease")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let Some(html_url) = item.get("html_url").and_then(JsonValue::as_str) else {
            continue;
        };
        if !validate_release_page_url(html_url) {
            continue;
        }
        let Some(assets) = item.get("assets").and_then(JsonValue::as_array) else {
            continue;
        };

        let expected_zip_name = format!("LivingPrism-{tag_name}-win64.zip");
        let mut zip_asset: Option<(String, String, u64)> = None;
        let mut sums_url: Option<String> = None;

        for asset in assets {
            let Some(name) = asset.get("name").and_then(JsonValue::as_str) else {
                continue;
            };
            let Some(dl_url) = asset
                .get("browser_download_url")
                .and_then(JsonValue::as_str)
            else {
                continue;
            };
            if validate_allowed_https_url(dl_url).is_err() {
                continue;
            }
            if name.eq_ignore_ascii_case(&expected_zip_name) {
                let size = asset.get("size").and_then(JsonValue::as_u64).unwrap_or(0);
                if size > 0 && size <= MAX_UPDATE_ZIP_BYTES {
                    zip_asset = Some((name.to_string(), dl_url.to_string(), size));
                }
            } else if name.eq_ignore_ascii_case("SHA256SUMS.txt") {
                sums_url = Some(dl_url.to_string());
            }
        }

        let (Some((zip_asset_name, zip_download_url, zip_size)), Some(sha256sums_url)) =
            (zip_asset, sums_url)
        else {
            continue;
        };

        let summary = item
            .get("body")
            .and_then(JsonValue::as_str)
            .map(summarize_release_body)
            .unwrap_or_default();

        let cand = ReleaseInfo {
            tag_name: tag_name.to_string(),
            prerelease,
            html_url: html_url.to_string(),
            summary,
            zip_asset_name,
            zip_download_url,
            zip_size,
            sha256sums_url,
        };

        let replace = match &best {
            None => true,
            Some((best_ver, _)) => ver > *best_ver,
        };
        if replace {
            best = Some((ver, cand));
        }
    }

    Ok(best.map(|(_, info)| info))
}

/// Evaluate an offline GitHub Releases JSON payload against `current_tag`.
pub fn check_for_update_from_json(
    current_tag: &str,
    json: &str,
) -> Result<UpdateCheckResult, String> {
    let newest = parse_github_releases_json(json)?;
    if let Some(rel) = newest {
        if is_newer_release(current_tag, &rel.tag_name) {
            return Ok(UpdateCheckResult::UpdateAvailable(rel));
        }
        return Ok(UpdateCheckResult::UpToDate {
            current_tag: current_tag.to_string(),
            latest_tag: Some(rel.tag_name),
        });
    }
    Ok(UpdateCheckResult::UpToDate {
        current_tag: current_tag.to_string(),
        latest_tag: None,
    })
}

// ============================================================================
// SHA256SUMS.txt Parser
// ============================================================================

fn is_valid_sha256_hex(hex: &str) -> bool {
    hex.len() == 64
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
        && !hex.bytes().all(|b| b == b'0')
}

fn normalize_sums_name(raw: &str) -> String {
    let mut s = raw.trim().trim_start_matches('*').trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s
}

/// Parse a standard `SHA256SUMS.txt` manifest (`<64-hex>  <filename>` or `<64-hex> *<filename>`).
/// Refuses malformed lines and conflicting duplicate hashes for the same filename.
pub fn parse_sha256sums(text: &str) -> Result<Vec<(String, String)>, String> {
    let body = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen: HashMap<String, String> = HashMap::new();

    for (line_no, raw_line) in body.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(ws_pos) = trimmed
            .as_bytes()
            .iter()
            .position(u8::is_ascii_whitespace)
        else {
            return Err(format!(
                "Malformed SHA256SUMS.txt at line {}: missing filename",
                line_no + 1
            ));
        };
        let hash_raw = &trimmed[..ws_pos];
        if !is_valid_sha256_hex(hash_raw) {
            return Err(format!(
                "Malformed SHA256SUMS.txt at line {}: invalid SHA-256 digest",
                line_no + 1
            ));
        }
        let name = normalize_sums_name(&trimmed[ws_pos..]);
        if name.is_empty() {
            return Err(format!(
                "Malformed SHA256SUMS.txt at line {}: empty filename",
                line_no + 1
            ));
        }
        let hash_low = hash_raw.to_ascii_lowercase();
        let key = name.to_ascii_lowercase();
        if let Some(prev) = seen.get(&key) {
            if prev != &hash_low {
                return Err(format!(
                    "Conflicting duplicate SHA-256 entries for '{name}' in SHA256SUMS.txt"
                ));
            }
            continue;
        }
        seen.insert(key, hash_low.clone());
        out.push((name, hash_low));
    }

    if out.is_empty() {
        return Err("SHA256SUMS.txt contains no valid checksums".to_string());
    }
    Ok(out)
}

/// Look up the expected lowercase 64-hex SHA-256 digest for `target_name` inside `SHA256SUMS.txt`.
pub fn find_expected_sha256(sums_text: &str, target_name: &str) -> Result<String, String> {
    let entries = parse_sha256sums(sums_text)?;
    let target_norm = normalize_sums_name(target_name).to_ascii_lowercase();
    entries
        .into_iter()
        .find(|(name, _)| name.to_ascii_lowercase() == target_norm)
        .map(|(_, hash)| hash)
        .ok_or_else(|| format!("Missing SHA-256 entry for '{target_name}' in SHA256SUMS.txt"))
}

// ============================================================================
// Game / Engine Process Detection (ToolHelp32)
// ============================================================================

/// Pure case-insensitive check matching any running engine or game executable that must block
/// in-place binary updates.
pub fn is_blocking_game_process_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("LivingPrismEngine.exe")
        || trimmed.eq_ignore_ascii_case("larp.exe")
        || trimmed.eq_ignore_ascii_case("game_scarlett_master.exe")
}

struct OwnedSnapshot(HANDLE);

impl Drop for OwnedSnapshot {
    fn drop(&mut self) {
        if !self.0.is_invalid() && self.0 != INVALID_HANDLE_VALUE {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Fast read-only ToolHelp32 scan returning `true` if `LivingPrismEngine.exe`, `larp.exe`,
/// or `game_scarlett_master.exe` is currently running.
pub fn is_any_game_or_engine_process_running() -> bool {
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
        if is_blocking_game_process_name(&name) {
            return true;
        }
        if unsafe { Process32NextW(snap.0, &mut entry) }.is_err() {
            break;
        }
    }
    false
}

// ============================================================================
// Strict Allowlisted Native WinHTTP HTTPS Client (TLS 1.2/1.3, Manual Redirect)
// ============================================================================

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

struct HttpRequestConfig<'a> {
    url: &'a str,
    api_headers: Option<&'a str>,
    timeouts_ms: (i32, i32, i32, i32),
    max_bytes: u64,
}

fn resolve_redirect_url(current_host: &str, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.is_empty() {
        return Err("Empty HTTP redirect Location header".to_string());
    }
    let resolved = if loc.starts_with('/') && !loc.starts_with("//") {
        format!("https://{current_host}{loc}")
    } else {
        loc.to_string()
    };
    let _ = validate_allowed_https_url(&resolved)?;
    Ok(resolved)
}

fn query_winhttp_location_header(request: *mut core::ffi::c_void) -> Result<String, String> {
    let mut byte_len: u32 = 0;
    let mut idx_probe: u32 = 0;
    let _ = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            None,
            &mut byte_len,
            &mut idx_probe,
        )
    };
    if !(2..=16_384).contains(&byte_len) {
        return Err("Missing or oversized HTTP redirect Location header".to_string());
    }
    let mut wide = vec![0u16; (byte_len as usize).div_ceil(2)];
    let mut actual_bytes = (wide.len() * 2) as u32;
    let mut idx_read: u32 = 0;
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(wide.as_mut_ptr().cast()),
            &mut actual_bytes,
            &mut idx_read,
        )
    }
    .map_err(|e| format!("Failed reading redirect Location header: {e}"))?;
    let unit_count = ((actual_bytes as usize) / 2).min(wide.len());
    let trimmed = &wide[..unit_count];
    let nul_pos = trimmed
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(trimmed.len());
    String::from_utf16(&trimmed[..nul_pos])
        .map_err(|_| "Invalid UTF-16 redirect Location header".to_string())
}

fn query_winhttp_final_url(request: *mut core::ffi::c_void) -> Result<String, String> {
    let mut byte_len: u32 = 0;
    let _ = unsafe { WinHttpQueryOption(request, WINHTTP_OPTION_URL, None, &mut byte_len) };
    if !(2..=16_384).contains(&byte_len) {
        return Err("Failed querying final HTTPS URL".to_string());
    }
    let mut wide = vec![0u16; (byte_len as usize).div_ceil(2)];
    let mut actual_bytes = (wide.len() * 2) as u32;
    unsafe {
        WinHttpQueryOption(
            request,
            WINHTTP_OPTION_URL,
            Some(wide.as_mut_ptr().cast()),
            &mut actual_bytes,
        )
    }
    .map_err(|e| format!("Failed reading final HTTPS URL: {e}"))?;
    let unit_count = ((actual_bytes as usize) / 2).min(wide.len());
    let trimmed = &wide[..unit_count];
    let nul_pos = trimmed
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(trimmed.len());
    String::from_utf16(&trimmed[..nul_pos]).map_err(|_| "Invalid UTF-16 final URL".to_string())
}

fn https_stream_allowlisted(
    cfg: &HttpRequestConfig<'_>,
    cancel: &AtomicBool,
    sink: &mut impl Write,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<u64, String> {
    if cancel.load(AtomicOrdering::Acquire) {
        return Err("Cancelled".to_string());
    }

    let h_ua = HSTRING::from(UPDATER_USER_AGENT);
    let session_raw = unsafe {
        WinHttpOpen(
            &h_ua,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session_raw.is_null() {
        return Err("WinHttpOpen failed".to_string());
    }
    let session = WinHttpHandle(session_raw);

    let (t_res, t_con, t_snd, t_rcv) = cfg.timeouts_ms;
    let _ = unsafe { WinHttpSetTimeouts(session.0, t_res, t_con, t_snd, t_rcv) };

    // Enforce TLS 1.2 / 1.3 only (falling back cleanly to TLS 1.2 on older Windows 10 builds).
    let tls_12_13 =
        (WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3).to_ne_bytes();
    if unsafe {
        WinHttpSetOption(
            Some(session.0 as *const _),
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            Some(&tls_12_13),
        )
    }
    .is_err()
    {
        let tls_12 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2.to_ne_bytes();
        unsafe {
            WinHttpSetOption(
                Some(session.0 as *const _),
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                Some(&tls_12),
            )
        }
        .map_err(|e| format!("Failed enforcing TLS 1.2 on session: {e}"))?;
    }

    // Disable automatic WinHTTP redirects so EVERY hop is validated against `ALLOWED_UPDATE_HOSTS`
    // BEFORE a TCP/TLS connection is ever opened!
    let no_redirect = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
    unsafe {
        WinHttpSetOption(
            Some(session.0 as *const _),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&no_redirect),
        )
    }
    .map_err(|e| format!("Failed disabling automatic redirects on session: {e}"))?;

    let mut current_url = cfg.url.to_string();
    for hop in 0..=MAX_REDIRECT_HOPS {
        if cancel.load(AtomicOrdering::Acquire) {
            return Err("Cancelled".to_string());
        }
        let parsed = validate_allowed_https_url(&current_url)?;

        let h_host = HSTRING::from(parsed.host.as_str());
        let connect_raw = unsafe { WinHttpConnect(session.0, &h_host, parsed.port, 0) };
        if connect_raw.is_null() {
            return Err(format!("Failed connecting to {}", parsed.host));
        }
        let connect = WinHttpHandle(connect_raw);

        let h_path = HSTRING::from(parsed.path_and_query.as_str());
        let request_raw = unsafe {
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                &h_path,
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if request_raw.is_null() {
            return Err("WinHttpOpenRequest failed".to_string());
        }
        let request = WinHttpHandle(request_raw);

        unsafe {
            WinHttpSetOption(
                Some(request.0 as *const _),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&no_redirect),
            )
        }
        .map_err(|e| format!("Failed disabling automatic redirects on request: {e}"))?;

        let extra_wide: Option<Vec<u16>> = if parsed.host.eq_ignore_ascii_case("api.github.com") {
            cfg.api_headers.map(|h| h.encode_utf16().collect())
        } else {
            None
        };

        unsafe { WinHttpSendRequest(request.0, extra_wide.as_deref(), None, 0, 0, 0) }
            .map_err(|e| format!("Network request failed: {e}"))?;
        unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }
            .map_err(|e| format!("Failed receiving HTTPS response: {e}"))?;

        // Defense-in-depth: re-verify the active request URL remained HTTPS + allowlisted.
        let final_url = query_winhttp_final_url(request.0)?;
        let _ = validate_allowed_https_url(&final_url)?;

        let mut status_code: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        let mut header_idx: u32 = 0;
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status_code as *mut u32).cast()),
                &mut status_len,
                &mut header_idx,
            )
        }
        .map_err(|e| format!("Failed reading HTTP status: {e}"))?;

        if matches!(status_code, 301 | 302 | 303 | 307 | 308) {
            if hop >= MAX_REDIRECT_HOPS {
                return Err("Too many HTTPS redirects while contacting GitHub".to_string());
            }
            let loc = query_winhttp_location_header(request.0)?;
            current_url = resolve_redirect_url(&parsed.host, &loc)?;
            continue;
        }

        if !(200..300).contains(&status_code) {
            return Err(format!("GitHub returned HTTP {status_code}"));
        }

        let mut content_len: u64 = 0;
        let mut cl_size: u32 = std::mem::size_of::<u64>() as u32;
        let mut cl_idx: u32 = 0;
        let total_bytes = if unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
                PCWSTR::null(),
                Some((&mut content_len as *mut u64).cast()),
                &mut cl_size,
                &mut cl_idx,
            )
        }
        .is_ok()
            && content_len > 0
        {
            if content_len > cfg.max_bytes {
                return Err(format!(
                    "Download exceeds safety limit ({content_len} > {} bytes)",
                    cfg.max_bytes
                ));
            }
            Some(content_len)
        } else {
            None
        };

        on_progress(0, total_bytes);
        let mut written: u64 = 0;
        let mut buf = [0u8; 32 * 1024];

        loop {
            if cancel.load(AtomicOrdering::Acquire) {
                return Err("Cancelled".to_string());
            }
            let mut avail: u32 = 0;
            unsafe { WinHttpQueryDataAvailable(request.0, &mut avail) }
                .map_err(|e| format!("Network read error: {e}"))?;
            if avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(buf.len()) as u32;
            let mut read_now: u32 = 0;
            unsafe { WinHttpReadData(request.0, buf.as_mut_ptr().cast(), to_read, &mut read_now) }
                .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
            if read_now == 0 {
                break;
            }
            let next_total = written
                .checked_add(u64::from(read_now))
                .ok_or_else(|| "Download size overflow".to_string())?;
            if next_total > cfg.max_bytes {
                return Err(format!(
                    "Download exceeded safety limit ({} bytes)",
                    cfg.max_bytes
                ));
            }
            sink.write_all(&buf[..read_now as usize])
                .map_err(|e| format!("Failed writing downloaded data: {e}"))?;
            written = next_total;
            on_progress(written, total_bytes);
        }

        if let Some(expected) = total_bytes
            && written != expected
        {
            return Err(format!(
                "Incomplete HTTPS download (received {written} of {expected} bytes)"
            ));
        }

        return Ok(written);
    }

    Err("Too many HTTPS redirects".to_string())
}

/// Lightweight, read-only background check against the free GitHub Releases API.
/// Uses short timeouts (`5s` resolve/connect, `10s` receive) and NEVER downloads release binaries.
pub fn check_for_github_update(cancel: &AtomicBool) -> Result<UpdateCheckResult, String> {
    let mut body = Vec::with_capacity(16 * 1024);
    let cfg = HttpRequestConfig {
        url: GITHUB_RELEASES_API_URL,
        api_headers: Some(
            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n",
        ),
        timeouts_ms: (5_000, 5_000, 8_000, 10_000),
        max_bytes: MAX_API_JSON_BYTES,
    };
    https_stream_allowlisted(&cfg, cancel, &mut body, |_, _| {})?;
    let json = std::str::from_utf8(&body)
        .map_err(|_| "GitHub releases API returned non-UTF-8 response".to_string())?;
    check_for_update_from_json(CURRENT_RELEASE_TAG, json)
}

// ============================================================================
// Cryptographically Verified Allowlisted ZIP Update Application
// ============================================================================

/// Compute the sibling `.old` executable path (`LivingPrism.exe` -> `LivingPrism.exe.old`).
pub fn old_exe_path_for(exe_path: &Path) -> PathBuf {
    append_exe_suffix(exe_path, ".old")
}

/// Compute the sibling `.new` staged executable path (`LivingPrism.exe` -> `LivingPrism.exe.new`).
pub fn new_exe_path_for(exe_path: &Path) -> PathBuf {
    append_exe_suffix(exe_path, ".new")
}

fn append_exe_suffix(exe_path: &Path, suffix: &str) -> PathBuf {
    let mut name = exe_path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("LivingPrism.exe"));
    name.push(suffix);
    exe_path.with_file_name(name)
}

fn verify_no_reparse_ancestors(root: &Path, dst: &Path) -> Result<(), String> {
    if is_reparse_point(root) {
        return Err(format!(
            "Refusing update inside symlink/reparse point workspace: {}",
            root.display()
        ));
    }
    let rel = dst.strip_prefix(root).map_err(|_| {
        format!(
            "Refusing update target escaping workspace root: {}",
            dst.display()
        )
    })?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if is_reparse_point(&cur) {
            return Err(format!(
                "Refusing update through symlink/reparse point: {}",
                cur.display()
            ));
        }
    }
    Ok(())
}

/// Validate a minimal x86_64 Windows PE binary (`MZ` + `PE\0\0` + `AMD64` `0x8664`).
fn validate_pe64_binary(label: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 0x46 || &bytes[0..2] != b"MZ" {
        return Err(format!(
            "Update payload '{label}' is missing a valid PE (MZ) header ({} bytes)",
            bytes.len()
        ));
    }
    let pe_off =
        u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    let coff_end = pe_off
        .checked_add(6)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| format!("Update payload '{label}' has out-of-bounds PE header offset"))?;
    if &bytes[pe_off..pe_off + 4] != b"PE\0\0" {
        return Err(format!(
            "Update payload '{label}' is missing a valid PE\\0\\0 signature"
        ));
    }
    let machine = u16::from_le_bytes([bytes[pe_off + 4], bytes[coff_end - 1]]);
    if machine != 0x8664 {
        return Err(format!(
            "Update payload '{label}' is not an x86_64 PE binary (machine={machine:#06X})"
        ));
    }
    Ok(())
}

enum UpdateEntryKind {
    EngineExe,
    ShaderReplace(String),
    ArabicViceDll,
    ArabicViceIniCreateIfMissing,
    RootDoc(&'static str),
    LauncherExeNew,
}

fn classify_update_entry(valid_path: &str) -> Option<UpdateEntryKind> {
    let low = valid_path.to_ascii_lowercase();
    if low == "bin/livingprismengine.exe" {
        return Some(UpdateEntryKind::EngineExe);
    }
    if let Some(rest) = valid_path
        .get(.."bin/shader-replace/".len())
        .filter(|p| p.eq_ignore_ascii_case("bin/shader-replace/"))
        .map(|_| &valid_path["bin/shader-replace/".len()..])
        && !rest.is_empty()
    {
        return Some(UpdateEntryKind::ShaderReplace(rest.to_string()));
    }
    if low == "mods/arabicvice.dll" {
        return Some(UpdateEntryKind::ArabicViceDll);
    }
    if low == "mods/arabicvice/arabicvice.ini" {
        return Some(UpdateEntryKind::ArabicViceIniCreateIfMissing);
    }
    if low == "credits.md" {
        return Some(UpdateEntryKind::RootDoc("CREDITS.md"));
    }
    if low == "license" {
        return Some(UpdateEntryKind::RootDoc("LICENSE"));
    }
    if low == "livingprism.exe" {
        return Some(UpdateEntryKind::LauncherExeNew);
    }
    None
}

struct PlannedWrite {
    entry_path: String,
    dst: PathBuf,
    create_if_missing: bool,
    is_launcher_exe: bool,
    data: Vec<u8>,
}

struct RollbackEntry {
    path: PathBuf,
    prior: Option<Vec<u8>>,
    is_staged_exe: bool,
}

struct CommittingGuard<'a>(&'a AtomicBool);

impl<'a> CommittingGuard<'a> {
    fn enter(flag: &'a AtomicBool) -> Self {
        flag.store(true, AtomicOrdering::SeqCst);
        Self(flag)
    }
}

impl Drop for CommittingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, AtomicOrdering::SeqCst);
    }
}

fn rollback_phase2(entries: &[RollbackEntry], staged_exe_path: &Path) -> Vec<String> {
    let mut errs = Vec::new();
    for entry in entries.iter().rev() {
        if entry.is_staged_exe {
            continue;
        }
        match &entry.prior {
            Some(orig_bytes) => {
                if let Err(e) = atomic_write_bytes_with_retry(&entry.path, orig_bytes) {
                    errs.push(format!("restore {}: {e}", entry.path.display()));
                }
            }
            None => {
                if !is_reparse_point(&entry.path) && fs::symlink_metadata(&entry.path).is_ok() {
                    clear_readonly_if_regular_file(&entry.path);
                    if let Err(e) = remove_file_with_retry(&entry.path)
                        && e.kind() != io::ErrorKind::NotFound
                    {
                        errs.push(format!("remove {}: {e}", entry.path.display()));
                    }
                }
            }
        }
    }
    if !is_reparse_point(staged_exe_path) && fs::symlink_metadata(staged_exe_path).is_ok() {
        clear_readonly_if_regular_file(staged_exe_path);
        if let Err(e) = remove_file_with_retry(staged_exe_path)
            && e.kind() != io::ErrorKind::NotFound
        {
            errs.push(format!("remove {}: {e}", staged_exe_path.display()));
        }
    }
    errs
}

/// Offline-testable, cryptographically verified allowlisted ZIP updater.
///
/// Verifies `zip_bytes` against `expected_zip_sha256` (and any matching entries in
/// `optional_entry_sha256s`), validates PE64 headers and reparse-point safety for EVERY target
/// BEFORE modifying disk, writes ONLY allowlisted files atomically, preserves `ArabicVice.ini`
/// if already present, stages the updated launcher to `<current_exe>.new`, and NEVER touches
/// `saves\`, `data\`, `cache\`, `game-dir.txt`, `user.ps1`, `arabic_pack.bin`, `LivingVice.asi`,
/// `ViceHook.dll`, `fsr\`, `dlss\`, `xess\`, or `D3D12Core.dll`.
pub fn apply_verified_zip(
    ws: &WorkspacePaths,
    current_exe: &Path,
    zip_bytes: &[u8],
    expected_zip_sha256: &str,
    optional_entry_sha256s: &[(String, String)],
) -> Result<ApplyUpdateReport, String> {
    let cancel = AtomicBool::new(false);
    let committing = AtomicBool::new(false);
    apply_verified_zip_with_progress(
        ws,
        current_exe,
        zip_bytes,
        expected_zip_sha256,
        optional_entry_sha256s,
        &cancel,
        &committing,
        |_, _, _, _| {},
    )
}

/// Same as `apply_verified_zip` with live bilingual progress reporting, cancellation support
/// up until Phase 2 commit, and an RAII `committing` flag raised strictly across disk writes.
#[allow(clippy::too_many_arguments)]
pub fn apply_verified_zip_with_progress(
    ws: &WorkspacePaths,
    current_exe: &Path,
    zip_bytes: &[u8],
    expected_zip_sha256: &str,
    optional_entry_sha256s: &[(String, String)],
    cancel: &AtomicBool,
    committing: &AtomicBool,
    on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<ApplyUpdateReport, String> {
    apply_verified_zip_commit_inner(
        ws,
        current_exe,
        zip_bytes,
        expected_zip_sha256,
        optional_entry_sha256s,
        cancel,
        committing,
        None,
        false,
        false,
        on_progress,
    )
}

/// Offline-testable end-to-end verified ZIP apply + in-place executable self-swap with full
/// Phase-2 atomic rollback if either Phase 2 OR `swap_executable_in_place` fails.
pub fn apply_verified_zip_and_swap(
    ws: &WorkspacePaths,
    current_exe: &Path,
    zip_bytes: &[u8],
    expected_zip_sha256: &str,
    optional_entry_sha256s: &[(String, String)],
    cancel: &AtomicBool,
    committing: &AtomicBool,
) -> Result<ApplyUpdateReport, String> {
    apply_verified_zip_commit_inner(
        ws,
        current_exe,
        zip_bytes,
        expected_zip_sha256,
        optional_entry_sha256s,
        cancel,
        committing,
        None,
        false,
        true,
        |_, _, _, _| {},
    )
}

/// Offline-testable verified ZIP apply + in-place executable self-swap that acquires a named
/// Win32 launch mutex across Phase 2 + swap (matching live `apply_release_update`'s
/// `ENGINE_LAUNCH_MUTEX_NAME` exclusion without colliding with live user gameplay in tests).
#[allow(clippy::too_many_arguments)]
pub fn apply_verified_zip_and_swap_with_mutex(
    ws: &WorkspacePaths,
    current_exe: &Path,
    zip_bytes: &[u8],
    expected_zip_sha256: &str,
    optional_entry_sha256s: &[(String, String)],
    cancel: &AtomicBool,
    committing: &AtomicBool,
    mutex_name: &str,
    check_running_processes: bool,
) -> Result<ApplyUpdateReport, String> {
    apply_verified_zip_commit_inner(
        ws,
        current_exe,
        zip_bytes,
        expected_zip_sha256,
        optional_entry_sha256s,
        cancel,
        committing,
        Some(mutex_name),
        check_running_processes,
        true,
        |_, _, _, _| {},
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_verified_zip_commit_inner(
    ws: &WorkspacePaths,
    current_exe: &Path,
    zip_bytes: &[u8],
    expected_zip_sha256: &str,
    optional_entry_sha256s: &[(String, String)],
    cancel: &AtomicBool,
    committing: &AtomicBool,
    engine_guard_mutex_name: Option<&str>,
    check_running_processes: bool,
    perform_swap: bool,
    mut on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<ApplyUpdateReport, String> {
    if cancel.load(AtomicOrdering::Acquire) {
        return Err("Cancelled".to_string());
    }
    if !is_valid_sha256_hex(expected_zip_sha256) {
        return Err("Invalid expected ZIP SHA-256 digest".to_string());
    }
    let actual_zip_sha = sha256_hex(zip_bytes);
    if !actual_zip_sha.eq_ignore_ascii_case(expected_zip_sha256) {
        return Err(format!(
            "Release archive SHA-256 verification FAILED (expected {}, got {actual_zip_sha})",
            expected_zip_sha256.to_ascii_lowercase()
        ));
    }

    // Pre-flight reparse safety checks on workspace roots and executable target/siblings.
    if is_reparse_point(&ws.root)
        || is_reparse_point(&ws.runtime_dir)
        || is_reparse_point(&ws.mods_dir)
        || is_reparse_point(current_exe)
    {
        return Err(
            "Refusing update: workspace directory or launcher executable is a symlink/reparse point"
                .to_string(),
        );
    }
    let exe_dir = current_exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            format!(
                "Cannot determine parent directory for {}",
                current_exe.display()
            )
        })?;
    if is_reparse_point(exe_dir) {
        return Err(format!(
            "Refusing update: launcher directory is a symlink/reparse point: {}",
            exe_dir.display()
        ));
    }
    let staged_exe_path = new_exe_path_for(current_exe);
    if is_reparse_point(&staged_exe_path) {
        return Err(format!(
            "Refusing update: staged launcher path is a symlink/reparse point: {}",
            staged_exe_path.display()
        ));
    }
    let old_exe_path = old_exe_path_for(current_exe);
    if is_reparse_point(&old_exe_path) {
        return Err(format!(
            "Refusing update: backup launcher path is a symlink/reparse point: {}",
            old_exe_path.display()
        ));
    }

    let mut per_entry_map: HashMap<String, String> =
        HashMap::with_capacity(optional_entry_sha256s.len());
    for (k, h) in optional_entry_sha256s {
        let norm_name = normalize_sums_name(k).to_ascii_lowercase();
        if norm_name.is_empty() {
            return Err("Invalid empty filename in per-entry SHA-256 list".to_string());
        }
        if !is_valid_sha256_hex(h) {
            return Err(format!("Invalid per-entry SHA-256 digest for '{k}'"));
        }
        let hash_low = h.to_ascii_lowercase();
        if let Some(prev) = per_entry_map.get(&norm_name) {
            if prev != &hash_low {
                return Err(format!(
                    "Conflicting duplicate per-entry SHA-256 digests for '{k}'"
                ));
            }
            continue;
        }
        per_entry_map.insert(norm_name, hash_low);
    }

    // Phase 1: Inspect, decompress, validate CRC-32 + PE64 + optional per-binary SHA-256 +
    // reparse ancestors entirely in memory BEFORE writing ANY file to disk.
    let mut planned: Vec<PlannedWrite> = Vec::new();
    let mut has_engine = false;
    let mut has_launcher = false;
    let mut skipped_unlisted_entries: usize = 0;

    for_each_zip_entry(zip_bytes, |entry_path, data| {
        if cancel.load(AtomicOrdering::Acquire) {
            return Err("Cancelled".to_string());
        }
        let Some(valid_path) = validate_zip_entry_path(entry_path)? else {
            return Ok(());
        };
        let Some(kind) = classify_update_entry(valid_path) else {
            skipped_unlisted_entries = skipped_unlisted_entries.saturating_add(1);
            return Ok(());
        };

        let norm_key = valid_path.to_ascii_lowercase();
        if let Some(exp_entry_sha) = per_entry_map.get(&norm_key) {
            let actual_entry_sha = sha256_hex(&data);
            if !actual_entry_sha.eq_ignore_ascii_case(exp_entry_sha) {
                return Err(format!(
                    "SHA-256 verification FAILED for '{valid_path}' (expected {exp_entry_sha}, got {actual_entry_sha})"
                ));
            }
        }

        match kind {
            UpdateEntryKind::EngineExe => {
                validate_pe64_binary(valid_path, &data)?;
                let dst = ws.runtime_dir.join("LivingPrismEngine.exe");
                verify_no_reparse_ancestors(&ws.root, &dst)?;
                has_engine = true;
                planned.push(PlannedWrite {
                    entry_path: valid_path.to_string(),
                    dst,
                    create_if_missing: false,
                    is_launcher_exe: false,
                    data,
                });
            }
            UpdateEntryKind::ShaderReplace(rel) => {
                let dst = ws
                    .runtime_dir
                    .join("shader-replace")
                    .join(rel.replace('/', "\\"));
                verify_no_reparse_ancestors(&ws.root, &dst)?;
                planned.push(PlannedWrite {
                    entry_path: valid_path.to_string(),
                    dst,
                    create_if_missing: false,
                    is_launcher_exe: false,
                    data,
                });
            }
            UpdateEntryKind::ArabicViceDll => {
                validate_pe64_binary(valid_path, &data)?;
                let active_dst = ws.mods_dir.join("ArabicVice.dll");
                let disabled_dst = ws.mods_dir.join("ArabicVice.dll.disabled");
                verify_no_reparse_ancestors(&ws.root, &active_dst)?;
                verify_no_reparse_ancestors(&ws.root, &disabled_dst)?;
                // Preserve user's OFF toggle if ArabicVice.dll was renamed to .disabled.
                let dst = if !active_dst.exists() && disabled_dst.is_file() {
                    disabled_dst
                } else {
                    active_dst
                };
                planned.push(PlannedWrite {
                    entry_path: valid_path.to_string(),
                    dst,
                    create_if_missing: false,
                    is_launcher_exe: false,
                    data,
                });
            }
            UpdateEntryKind::ArabicViceIniCreateIfMissing => {
                let dst = ws.mods_dir.join("ArabicVice").join("ArabicVice.ini");
                verify_no_reparse_ancestors(&ws.root, &dst)?;
                planned.push(PlannedWrite {
                    entry_path: valid_path.to_string(),
                    dst,
                    create_if_missing: true,
                    is_launcher_exe: false,
                    data,
                });
            }
            UpdateEntryKind::RootDoc(file_name) => {
                let dst = ws.root.join(file_name);
                verify_no_reparse_ancestors(&ws.root, &dst)?;
                planned.push(PlannedWrite {
                    entry_path: valid_path.to_string(),
                    dst,
                    create_if_missing: false,
                    is_launcher_exe: false,
                    data,
                });
            }
            UpdateEntryKind::LauncherExeNew => {
                validate_pe64_binary(valid_path, &data)?;
                has_launcher = true;
                planned.push(PlannedWrite {
                    entry_path: valid_path.to_string(),
                    dst: staged_exe_path.clone(),
                    create_if_missing: false,
                    is_launcher_exe: true,
                    data,
                });
            }
        }
        Ok(())
    })?;

    if !has_engine {
        return Err(
            "Release archive is missing required 'bin/LivingPrismEngine.exe' payload".to_string(),
        );
    }
    if !has_launcher {
        return Err("Release archive is missing required 'LivingPrism.exe' payload".to_string());
    }

    // Stage `LivingPrism.exe.new` FIRST so a read-only/inaccessible launcher directory fails
    // before modifying any file inside `runtime\` or `mods\`.
    planned.sort_by_key(|item| !item.is_launcher_exe);

    // Final cancellation check immediately before acquiring guards and entering Phase 2 commit.
    if cancel.load(AtomicOrdering::Acquire) {
        return Err("Cancelled".to_string());
    }

    let _engine_guard = if let Some(mutex_name) = engine_guard_mutex_name {
        let guard = match NamedMutexGuard::try_acquire(mutex_name) {
            Ok(Some(g)) => g,
            Ok(None) => {
                return Err(
                    "Close LivingPrism Engine and the game before applying an update.".to_string(),
                );
            }
            Err(e) => {
                return Err(format!(
                    "Failed acquiring engine launch guard before update: {e}"
                ));
            }
        };
        if check_running_processes && is_any_game_or_engine_process_running() {
            return Err(
                "Close LivingPrism Engine and the game before applying an update.".to_string(),
            );
        }
        if cancel.load(AtomicOrdering::Acquire) {
            return Err("Cancelled".to_string());
        }
        Some(guard)
    } else {
        None
    };

    // Enter atomic commit window: RAII guard keeps `committing == true` across all Phase 2
    // writes and executable self-swap, resetting to `false` automatically on every exit path.
    let _committing_guard = CommittingGuard::enter(committing);
    // Dekker SeqCst re-check: guarantees either the UI sees `committing == true` or this worker
    // sees `cancel == true` and aborts cleanly before modifying a single file on disk.
    if cancel.load(AtomicOrdering::SeqCst) {
        return Err("Cancelled".to_string());
    }

    // Phase 2: Snapshot existing targets and atomically write every validated entry (with
    // Windows Defender transient-lock retry). Any failure rolls back ALL prior Phase 2 writes!
    let total = planned.len() as u64;
    let mut updated_files: Vec<PathBuf> = Vec::with_capacity(planned.len());
    let mut rollback_log: Vec<RollbackEntry> = Vec::with_capacity(planned.len());
    let mut preserved_configs: usize = 0;

    for (idx, item) in planned.into_iter().enumerate() {
        let step = (idx + 1) as u64;
        on_progress(
            &format!("Installing [{step}/{total}] {}...", item.entry_path),
            &format!("جارٍ التثبيت [{step}/{total}] {}...", item.entry_path),
            step,
            Some(total),
        );
        if item.create_if_missing && item.dst.exists() {
            preserved_configs = preserved_configs.saturating_add(1);
            continue;
        }
        let prior = if fs::symlink_metadata(&item.dst).is_ok() {
            if is_reparse_point(&item.dst) {
                let rb_errs = rollback_phase2(&rollback_log, &staged_exe_path);
                let mut msg = format!(
                    "Refusing update: target became a symlink/reparse point: {}",
                    item.dst.display()
                );
                if !rb_errs.is_empty() {
                    msg.push_str(&format!(" (rollback errors: {})", rb_errs.join("; ")));
                }
                return Err(msg);
            }
            match fs::read(&item.dst) {
                Ok(bytes) => Some(bytes),
                Err(e) => {
                    let rb_errs = rollback_phase2(&rollback_log, &staged_exe_path);
                    let mut msg = format!(
                        "Failed snapshotting {} before update: {e}",
                        item.dst.display()
                    );
                    if !rb_errs.is_empty() {
                        msg.push_str(&format!(" (rollback errors: {})", rb_errs.join("; ")));
                    }
                    return Err(msg);
                }
            }
        } else {
            None
        };

        if let Err(e) = atomic_write_bytes_with_retry(&item.dst, &item.data) {
            let rb_errs = rollback_phase2(&rollback_log, &staged_exe_path);
            let mut msg = e;
            if !rb_errs.is_empty() {
                msg.push_str(&format!(" (rollback errors: {})", rb_errs.join("; ")));
            }
            return Err(msg);
        }

        rollback_log.push(RollbackEntry {
            path: item.dst.clone(),
            prior,
            is_staged_exe: item.is_launcher_exe,
        });
        updated_files.push(item.dst);
    }

    let swapped_old_exe = if perform_swap {
        on_progress(
            "Applying launcher update & restarting...",
            "جارٍ تطبيق تحديث اللانشر وإعادة التشغيل...",
            100,
            Some(100),
        );
        match swap_executable_in_place(current_exe, &staged_exe_path) {
            Ok(old_exe) => Some(old_exe),
            Err(swap_err) => {
                let rb_errs = rollback_phase2(&rollback_log, &staged_exe_path);
                if rb_errs.is_empty() {
                    return Err(swap_err);
                }
                return Err(format!(
                    "{swap_err} (Phase-2 rollback errors: {})",
                    rb_errs.join("; ")
                ));
            }
        }
    } else {
        None
    };

    Ok(ApplyUpdateReport {
        tag_name: None,
        zip_sha256: actual_zip_sha,
        updated_files,
        preserved_configs,
        skipped_unlisted_entries,
        target_exe_path: current_exe.to_path_buf(),
        staged_exe_path,
        swapped_old_exe,
    })
}

// ============================================================================
// Self-Swap Running Executable, Relaunch & Startup Cleanup
// ============================================================================

fn is_transient_win_lock(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

fn clear_readonly_if_regular_file(path: &Path) {
    if !is_reparse_point(path)
        && let Ok(meta) = fs::symlink_metadata(path)
        && meta.is_file()
        && meta.permissions().readonly()
    {
        let mut perms = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }
}

fn retry_on_win_lock<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut attempt = 0usize;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if is_transient_win_lock(&e) && attempt < RENAME_RETRY_MS.len() => {
                thread::sleep(Duration::from_millis(RENAME_RETRY_MS[attempt]));
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

fn rename_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
    retry_on_win_lock(|| fs::rename(src, dst))
}

fn remove_file_with_retry(path: &Path) -> io::Result<()> {
    retry_on_win_lock(|| fs::remove_file(path))
}

fn atomic_write_bytes_with_retry(dst: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating directory {}: {e}", parent.display()))?;
    }
    let seq = STAGING_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("update");
    let tmp_path = dst.with_file_name(format!(
        ".{file_name}.livingprism-upd.{}.{seq}.tmp",
        std::process::id()
    ));

    let write_res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = remove_file_with_retry(&tmp_path);
        return Err(format!(
            "Failed writing temporary update file {}: {e}",
            tmp_path.display()
        ));
    }

    clear_readonly_if_regular_file(dst);
    if let Err(e) = rename_with_retry(&tmp_path, dst) {
        let _ = remove_file_with_retry(&tmp_path);
        return Err(format!("Failed replacing {}: {e}", dst.display()));
    }
    Ok(())
}

/// Safely self-swap the running `LivingPrism.exe` on Windows:
/// 1. Delete any stale `<current_exe>.old` (with Defender transient-lock retry).
/// 2. Rename `<current_exe>` -> `<current_exe>.old` (Windows allows renaming a running `.exe`).
/// 3. Rename `<staged_new_exe>` -> `<current_exe>`.
///    If step 3 fails, rolls back `<current_exe>.old` -> `<current_exe>` and verifies rollback!
pub fn swap_executable_in_place(
    current_exe: &Path,
    staged_new_exe: &Path,
) -> Result<PathBuf, String> {
    let old_exe = old_exe_path_for(current_exe);
    let parent = current_exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "Current executable has no parent directory".to_string())?;

    if is_reparse_point(parent)
        || is_reparse_point(current_exe)
        || is_reparse_point(staged_new_exe)
        || is_reparse_point(&old_exe)
    {
        return Err(
            "Refusing executable swap: symlink/reparse point detected on launcher path".to_string(),
        );
    }

    let staged_bytes = fs::read(staged_new_exe).map_err(|e| {
        format!(
            "Failed reading staged launcher {}: {e}",
            staged_new_exe.display()
        )
    })?;
    if let Err(e) = validate_pe64_binary("LivingPrism.exe.new", &staged_bytes) {
        clear_readonly_if_regular_file(staged_new_exe);
        let _ = remove_file_with_retry(staged_new_exe);
        return Err(e);
    }

    if old_exe.exists() {
        clear_readonly_if_regular_file(&old_exe);
        if let Err(e) = remove_file_with_retry(&old_exe) {
            clear_readonly_if_regular_file(staged_new_exe);
            let _ = remove_file_with_retry(staged_new_exe);
            return Err(format!(
                "Failed removing previous backup launcher {}: {e}",
                old_exe.display()
            ));
        }
    }

    clear_readonly_if_regular_file(current_exe);
    if let Err(e) = rename_with_retry(current_exe, &old_exe) {
        clear_readonly_if_regular_file(staged_new_exe);
        let _ = remove_file_with_retry(staged_new_exe);
        return Err(format!(
            "Failed moving running launcher {} -> {}: {e}",
            current_exe.display(),
            old_exe.display()
        ));
    }

    if let Err(e) = rename_with_retry(staged_new_exe, current_exe) {
        // Atomic rollback: restore original launcher executable and explicitly verify Result!
        let rb_res = rename_with_retry(&old_exe, current_exe);
        clear_readonly_if_regular_file(staged_new_exe);
        let _ = remove_file_with_retry(staged_new_exe);
        return match rb_res {
            Ok(()) => Err(format!(
                "Failed promoting updated launcher into {} (rolled back cleanly): {e}",
                current_exe.display()
            )),
            Err(rb_err) => Err(format!(
                "CRITICAL: Failed promoting updated launcher into {} ({e}) AND failed rolling back {} -> {} ({rb_err}); rename {} back to {} manually",
                current_exe.display(),
                old_exe.display(),
                current_exe.display(),
                old_exe.display(),
                current_exe.display()
            )),
        };
    }

    Ok(old_exe)
}

/// Silently delete `<exe_path>.old` (and any stray `<exe_path>.new` leftover) on launcher startup.
/// Returns `true` if a stale `.old` binary was removed. Zero overhead when `.old` does not exist.
pub fn cleanup_stale_old_exe(exe_path: &Path) -> bool {
    let mut removed_old = false;
    let old_exe = old_exe_path_for(exe_path);
    if !is_reparse_point(&old_exe)
        && fs::symlink_metadata(&old_exe).is_ok_and(|m| m.is_file())
    {
        clear_readonly_if_regular_file(&old_exe);
        let mut attempt = 0usize;
        loop {
            match fs::remove_file(&old_exe) {
                Ok(()) => {
                    removed_old = true;
                    break;
                }
                Err(e) if is_transient_win_lock(&e) && attempt < CLEANUP_RETRY_MS.len() => {
                    thread::sleep(Duration::from_millis(CLEANUP_RETRY_MS[attempt]));
                    attempt += 1;
                }
                Err(_) => break,
            }
        }
    }

    let stray_new = new_exe_path_for(exe_path);
    if !is_reparse_point(&stray_new)
        && fs::symlink_metadata(&stray_new).is_ok_and(|m| m.is_file())
    {
        clear_readonly_if_regular_file(&stray_new);
        let _ = fs::remove_file(&stray_new);
    }

    removed_old
}

/// Convert a possibly-relative path into an absolute path without resolving symlinks or adding
/// `\\?\` verbatim prefixes.
pub fn absolutize_path(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else if let Ok(cwd) = std::env::current_dir() {
            cwd.join(path)
        } else {
            path.to_path_buf()
        }
    })
}

fn normalized_ci_path(path: &Path) -> String {
    let mut s = absolutize_path(path)
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

/// Determine the `--root <DIR>` argument (if any) to forward when relaunching after an update.
/// - Absolutizes any explicit CLI `--root` so relaunching with `current_dir(exe_dir)` never
///   loses a relative `--root`.
/// - When no `--root` was supplied, if the active workspace is a CWD-discovered Portable
///   workspace (neither `exe_dir` nor `exe_dir.parent()`), forwards its absolute path so
///   relaunch opens the exact same workspace.
pub fn resolve_relaunch_root(
    explicit_cli_root: Option<&Path>,
    ws: &WorkspacePaths,
    target_exe: &Path,
) -> Option<PathBuf> {
    if let Some(cli) = explicit_cli_root {
        return Some(absolutize_path(cli));
    }
    if ws.mode == crate::config::WorkspaceMode::Portable {
        let abs_ws = absolutize_path(&ws.root);
        let ws_norm = normalized_ci_path(&abs_ws);
        let abs_exe = absolutize_path(target_exe);
        let exe_dir = abs_exe.parent();
        let exe_parent = exe_dir.and_then(|d| d.parent());
        let matches_exe_dir = exe_dir.is_some_and(|d| normalized_ci_path(d) == ws_norm);
        let matches_exe_parent = exe_parent.is_some_and(|d| normalized_ci_path(d) == ws_norm);
        if !matches_exe_dir && !matches_exe_parent {
            return Some(abs_ws);
        }
    }
    None
}

/// Spawn the newly swapped `LivingPrism.exe` (passing `--root <DIR>` if originally supplied).
/// Callers MUST drop the GUI single-instance mutex BEFORE calling this so the relaunched
/// instance acquires it cleanly without racing!
pub fn spawn_relaunched_launcher(
    exe_path: &Path,
    explicit_cli_root: Option<&Path>,
) -> Result<(), String> {
    if is_reparse_point(exe_path) || !exe_path.is_file() {
        return Err(format!(
            "Refusing to relaunch invalid or reparse executable: {}",
            exe_path.display()
        ));
    }
    let mut cmd = Command::new(exe_path);
    if let Some(parent) = exe_path.parent()
        && !parent.as_os_str().is_empty()
        && !is_reparse_point(parent)
    {
        cmd.current_dir(parent);
    }
    if let Some(root) = explicit_cli_root {
        cmd.arg("--root").arg(root);
    }
    cmd.spawn()
        .map_err(|e| format!("Failed relaunching updated LivingPrism: {e}"))?;
    Ok(())
}

// ============================================================================
// End-to-End Live Release Update Orchestrator (User-Initiated ONLY)
// ============================================================================

struct StagingCleanupGuard {
    staging_dir: PathBuf,
    temp_file: Option<PathBuf>,
}

impl Drop for StagingCleanupGuard {
    fn drop(&mut self) {
        if let Some(f) = &self.temp_file
            && !is_reparse_point(f)
        {
            let _ = remove_file_with_retry(f);
        }
        if !is_reparse_point(&self.staging_dir) && self.staging_dir.is_dir() {
            let _ = fs::remove_dir(&self.staging_dir);
        }
    }
}

fn hash_file_sha256(path: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|e| format!("Failed opening staged ZIP for verification: {e}"))?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel.load(AtomicOrdering::Acquire) {
            return Err("Cancelled".to_string());
        }
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed reading staged ZIP for SHA-256: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_encode_32(&hasher.finalize()))
}

/// Download, cryptographically verify (`SHA256SUMS.txt` + FIPS-180-4 SHA-256), atomically apply
/// (with `ENGINE_LAUNCH_MUTEX_NAME` mutual exclusion and full Phase-2/Swap rollback), and
/// self-swap a GitHub Release update. Strictly user-initiated (NEVER called automatically!).
pub fn apply_release_update(
    ws: &WorkspacePaths,
    current_exe: &Path,
    release: &ReleaseInfo,
    cancel: &AtomicBool,
    committing: &AtomicBool,
    mut on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<ApplyUpdateReport, String> {
    if cancel.load(AtomicOrdering::Acquire) {
        return Err("Cancelled".to_string());
    }

    // Step 1: Refuse if engine or game is currently running.
    if is_any_game_or_engine_process_running() {
        return Err(
            "Close LivingPrism Engine and the game before applying an update.".to_string(),
        );
    }

    // Step 2: Refuse symlink/reparse points along workspace and current executable/siblings.
    let staging_dir = ws.root.join(UPDATE_STAGING_DIR_NAME);
    if is_reparse_point(&ws.root)
        || is_reparse_point(&ws.runtime_dir)
        || is_reparse_point(&ws.mods_dir)
        || is_reparse_point(&staging_dir)
        || is_reparse_point(current_exe)
        || current_exe.parent().is_some_and(is_reparse_point)
        || is_reparse_point(&new_exe_path_for(current_exe))
        || is_reparse_point(&old_exe_path_for(current_exe))
    {
        return Err(
            "Refusing update: symlink/reparse point detected in workspace or launcher path"
                .to_string(),
        );
    }

    let tag = &release.tag_name;

    // Step 3: Download & parse SHA256SUMS.txt from allowlisted GitHub host.
    on_progress(
        &format!("Downloading SHA256SUMS.txt for {tag}..."),
        &format!("جارٍ تنزيل ملف التحقق SHA256SUMS.txt للإصدار {tag}..."),
        0,
        None,
    );
    let mut sums_bytes = Vec::with_capacity(4096);
    let sums_cfg = HttpRequestConfig {
        url: &release.sha256sums_url,
        api_headers: None,
        timeouts_ms: (15_000, 15_000, 30_000, 30_000),
        max_bytes: MAX_SHA256SUMS_BYTES,
    };
    https_stream_allowlisted(&sums_cfg, cancel, &mut sums_bytes, |_, _| {})?;
    let sums_text = std::str::from_utf8(&sums_bytes)
        .map_err(|_| "SHA256SUMS.txt is not valid UTF-8".to_string())?;
    let all_sums = parse_sha256sums(sums_text)?;
    let expected_zip_sha = find_expected_sha256(sums_text, &release.zip_asset_name)?;

    // Step 4: Stream-download release ZIP into `ws.root\.update_staging\` (with RAII cleanup).
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("Failed creating staging dir {}: {e}", staging_dir.display()))?;
    if is_reparse_point(&staging_dir) {
        return Err(format!(
            "Refusing reparse-point staging directory: {}",
            staging_dir.display()
        ));
    }
    let seq = STAGING_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let tmp_zip_path = staging_dir.join(format!("update-{}-{seq}.zip.part", std::process::id()));
    let _cleanup_guard = StagingCleanupGuard {
        staging_dir: staging_dir.clone(),
        temp_file: Some(tmp_zip_path.clone()),
    };

    {
        let mut tmp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_zip_path)
            .map_err(|e| format!("Failed creating staging file: {e}"))?;

        let zip_cfg = HttpRequestConfig {
            url: &release.zip_download_url,
            api_headers: None,
            timeouts_ms: (15_000, 15_000, 30_000, 60_000),
            max_bytes: MAX_UPDATE_ZIP_BYTES,
        };
        let dl_en = format!("Downloading LivingPrism {tag}...");
        let dl_ar = format!("جارٍ تنزيل LivingPrism {tag}...");
        https_stream_allowlisted(&zip_cfg, cancel, &mut tmp_file, |dl, tot| {
            let eff_tot = tot.or((release.zip_size > 0).then_some(release.zip_size));
            on_progress(&dl_en, &dl_ar, dl, eff_tot);
        })?;
        tmp_file
            .flush()
            .and_then(|()| tmp_file.sync_all())
            .map_err(|e| format!("Failed flushing staged ZIP to disk: {e}"))?;
    }

    if cancel.load(AtomicOrdering::Acquire) {
        return Err("Cancelled".to_string());
    }

    // Step 5: Compute full FIPS-180-4 SHA-256 of the downloaded ZIP via Sha256Hasher.
    // Hard abort & RAII temp-file deletion on even a 1-bit mismatch!
    on_progress(
        &format!("Verifying SHA-256 integrity for {tag}..."),
        &format!("جارٍ التحقق من سلامة SHA-256 للإصدار {tag}..."),
        release.zip_size,
        (release.zip_size > 0).then_some(release.zip_size),
    );
    let actual_zip_sha = hash_file_sha256(&tmp_zip_path, cancel)?;
    if !actual_zip_sha.eq_ignore_ascii_case(&expected_zip_sha) {
        return Err(format!(
            "SHA-256 mismatch for {} — update aborted safely (expected {expected_zip_sha}, got {actual_zip_sha})",
            release.zip_asset_name
        ));
    }

    // Check cancellation right before reading verified ZIP into memory for Phase 1.
    if cancel.load(AtomicOrdering::Acquire) {
        return Err("Cancelled".to_string());
    }

    // Step 6 & 7: Validate in memory, acquire ENGINE_LAUNCH_MUTEX_NAME + re-check processes,
    // raise RAII `committing` flag, atomically write allowlisted entries, and self-swap
    // `LivingPrism.exe` (rolling back ALL Phase 2 writes on any Phase 2 or swap error).
    let zip_bytes =
        fs::read(&tmp_zip_path).map_err(|e| format!("Failed reading verified update ZIP: {e}"))?;
    let mut report = apply_verified_zip_commit_inner(
        ws,
        current_exe,
        &zip_bytes,
        &expected_zip_sha,
        &all_sums,
        cancel,
        committing,
        Some(ENGINE_LAUNCH_MUTEX_NAME),
        true,
        true,
        &mut on_progress,
    )?;
    report.tag_name = Some(release.tag_name.clone());

    // Step 8: `_cleanup_guard` removes temp file & empty `.update_staging\` cleanly on return!
    Ok(report)
}
