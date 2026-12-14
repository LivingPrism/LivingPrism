//! Zero-Overhead Appended PE Overlay Self-Extractor (`LPBN01`) & Pure-Rust FIPS-180-4 SHA-256
//! for `LivingPrism v2.4.0`.
//!
//! Binary layout when packed into a standalone `LivingPrism.exe`:
//! `[PE executable stub][ZIP archive payload][64-byte LPBN01 EOF trailer]`
//!
//! Because Windows' PE loader maps only PE sections and ignores appended overlay bytes,
//! launching `LivingPrism.exe` uses 0 KB extra RAM until first-run extraction occurs.
//!
//! HARD SECURITY & DATA-PROTECTION INVARIANTS:
//! - Full FIPS-180-4 SHA-256 verification of the entire embedded ZIP payload before extraction.
//! - Per-entry ZIP CRC-32 verification + strict path validation (no `/`, `\`, `:`, `..`, NUL).
//! - Strict allowlist mapping (`runtime/...`, `mods/...`, `controls.ini`, `CREDITS.txt`, `LICENSE`,
//!   and seed `cache/pipelines/drawn-pipelines.txt` + `cache/pipelines/quad-pipelines.txt`):
//!   embedded bundles can NEVER write into `data\`, `saves\`, `user.ps1`, `game-dir.txt`, or arbitrary `cache\`.
//! - User configs & pipeline seeds (`ArabicVice.ini`, `LivingVice.ini`, `controls.ini`,
//!   `cache/pipelines/drawn-pipelines.txt`, `cache/pipelines/quad-pipelines.txt`) are strictly Create-If-Missing.
//! - Portable mode (`bin\LivingPrismEngine.exe` / `bin\larp.exe` beside `LivingPrism.exe`) skips
//!   extraction cleanly unless explicitly forced (`--unpack-only`).
//! - Refuses any Windows symlink/junction/reparse point along `ws.root` or any target ancestor.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::amdnr::inspect_amdnr;
use crate::config::{
    WorkspaceMode, WorkspacePaths, atomic_write_bytes, resolve_settings_ini_path,
};
use crate::hardware::detect_system_specs;
use crate::recommender::{Preset, apply_recommendation, recommend};
use crate::runtime_dl::{for_each_zip_entry, validate_zip_entry_path};
use crate::uninstall::is_reparse_point;

pub const BUNDLE_MAGIC: [u8; 8] = *b"LPBN01\0\0";
pub const BUNDLE_TRAILER_LEN: u64 = 64;
pub const BUNDLE_STAMP_FILE: &str = ".bundle_stamp";
pub const BUNDLE_MANIFEST_FILE: &str = ".bundle_manifest";

const MAX_BUNDLE_PAYLOAD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_BUNDLE_ENTRIES: u64 = 16_384;

// ============================================================================
// Pure-Rust FIPS-180-4 SHA-256 (Zero External Dependencies, Zero Unsafe)
// ============================================================================

const SHA256_H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
    0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
    0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
    0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
    0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
    0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
    0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
    0xc671_78f2,
];

pub struct Sha256Hasher {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256Hasher {
    pub fn new() -> Self {
        Self {
            state: SHA256_H0,
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);

        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }

        let (blocks, remainder) = data.as_chunks::<64>();
        for block in blocks {
            Self::compress(&mut self.state, block);
        }

        if !remainder.is_empty() {
            self.buf[..remainder.len()].copy_from_slice(remainder);
            self.buf_len = remainder.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let final_block = self.buf;
        Self::compress(&mut self.state, &final_block);

        let mut out = [0u8; 32];
        for (i, &word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let off = i * 4;
            *word = u32::from_be_bytes([
                block[off],
                block[off + 1],
                block[off + 2],
                block[off + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

/// Compute FIPS-180-4 SHA-256 digest of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256Hasher::new();
    h.update(data);
    h.finalize()
}

/// Format a 32-byte digest as lowercase 64-character hex.
pub fn hex_encode_32(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Compute lowercase 64-character hex SHA-256 of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode_32(&sha256(data))
}

// ============================================================================
// LPBN01 Trailer & Appended Overlay Packaging / Extraction
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleTrailer {
    pub payload_offset: u64,
    pub payload_len: u64,
    pub payload_sha256: [u8; 32],
    pub entry_count: u64,
}

impl BundleTrailer {
    pub fn sha256_hex(&self) -> String {
        hex_encode_32(&self.payload_sha256)
    }

    pub fn to_bytes(&self) -> [u8; 64] {
        let mut out = [0u8; 64];
        out[0..8].copy_from_slice(&BUNDLE_MAGIC);
        out[8..16].copy_from_slice(&self.payload_offset.to_le_bytes());
        out[16..24].copy_from_slice(&self.payload_len.to_le_bytes());
        out[24..56].copy_from_slice(&self.payload_sha256);
        out[56..64].copy_from_slice(&self.entry_count.to_le_bytes());
        out
    }

    pub fn parse(raw: &[u8; 64], file_len: u64) -> Result<Option<Self>, String> {
        if raw[0..8] != BUNDLE_MAGIC {
            return Ok(None);
        }
        let payload_offset = u64::from_le_bytes(raw[8..16].try_into().unwrap());
        let payload_len = u64::from_le_bytes(raw[16..24].try_into().unwrap());
        let mut payload_sha256 = [0u8; 32];
        payload_sha256.copy_from_slice(&raw[24..56]);
        let entry_count = u64::from_le_bytes(raw[56..64].try_into().unwrap());

        if payload_offset < 64 {
            return Err("Corrupt LPBN01 trailer: invalid stub offset".to_string());
        }
        if payload_len == 0 || payload_len > MAX_BUNDLE_PAYLOAD_BYTES {
            return Err(format!(
                "Corrupt LPBN01 trailer: payload length out of bounds ({payload_len} bytes)"
            ));
        }
        let expected_file_len = payload_offset
            .checked_add(payload_len)
            .and_then(|v| v.checked_add(BUNDLE_TRAILER_LEN));
        if expected_file_len != Some(file_len) {
            return Err(format!(
                "Corrupt LPBN01 trailer: size mismatch (offset={payload_offset}, len={payload_len}, file={file_len})"
            ));
        }
        if entry_count == 0 || entry_count > MAX_BUNDLE_ENTRIES {
            return Err(format!(
                "Corrupt LPBN01 trailer: invalid entry count ({entry_count})"
            ));
        }

        Ok(Some(Self {
            payload_offset,
            payload_len,
            payload_sha256,
            entry_count,
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractReport {
    NoEmbeddedBundle,
    SkippedPortable,
    AlreadyUpToDate,
    Extracted {
        extracted_files: usize,
        preserved_configs: usize,
        sha256: String,
    },
}

/// Instant `0.05 ms` check of the last 64 bytes of `exe_path` for an embedded `LPBN01` bundle trailer.
pub fn inspect_embedded_bundle(exe_path: &Path) -> Result<Option<BundleTrailer>, String> {
    let mut f =
        File::open(exe_path).map_err(|e| format!("Failed opening {}: {e}", exe_path.display()))?;
    let file_len = f
        .metadata()
        .map_err(|e| format!("Failed reading metadata for {}: {e}", exe_path.display()))?
        .len();
    if file_len < BUNDLE_TRAILER_LEN {
        return Ok(None);
    }
    f.seek(SeekFrom::End(-(BUNDLE_TRAILER_LEN as i64)))
        .map_err(|e| format!("Failed seeking bundle trailer: {e}"))?;
    let mut raw = [0u8; 64];
    f.read_exact(&mut raw)
        .map_err(|e| format!("Failed reading bundle trailer: {e}"))?;
    BundleTrailer::parse(&raw, file_len)
}

/// Strictly map an allowlisted bundle ZIP entry path to its destination inside `ws`,
/// plus whether the entry is a user config that must NEVER overwrite an existing file.
fn map_bundle_entry_dest(ws: &WorkspacePaths, entry_path: &str) -> Result<(PathBuf, bool), String> {
    let valid = validate_zip_entry_path(entry_path)?
        .ok_or_else(|| format!("Unexpected directory entry: {entry_path}"))?;
    let low = valid.to_ascii_lowercase();

    let create_if_missing = matches!(
        low.as_str(),
        "mods/arabicvice/arabicvice.ini"
            | "mods/livingvice.ini"
            | "controls.ini"
            | "cache/pipelines/drawn-pipelines.txt"
            | "cache/pipelines/quad-pipelines.txt"
    );

    if let Some(rest) = valid.strip_prefix("runtime/") {
        return Ok((ws.runtime_dir.join(rest.replace('/', "\\")), create_if_missing));
    }
    if let Some(rest) = valid.strip_prefix("mods/") {
        return Ok((ws.mods_dir.join(rest.replace('/', "\\")), create_if_missing));
    }
    if low == "cache/pipelines/drawn-pipelines.txt" {
        return Ok((
            ws.cache_dir.join("pipelines").join("drawn-pipelines.txt"),
            true,
        ));
    }
    if low == "cache/pipelines/quad-pipelines.txt" {
        return Ok((
            ws.cache_dir.join("pipelines").join("quad-pipelines.txt"),
            true,
        ));
    }
    if matches!(low.as_str(), "controls.ini" | "credits.txt" | "license") {
        return Ok((ws.root.join(valid), create_if_missing));
    }

    Err(format!(
        "Refusing non-allowlisted bundle entry path (cannot write outside runtime/ or mods/): {valid}"
    ))
}

fn verify_no_reparse_ancestors(root: &Path, dst: &Path) -> Result<(), String> {
    if is_reparse_point(root) {
        return Err(format!(
            "Refusing extraction into symlink/reparse point workspace: {}",
            root.display()
        ));
    }
    let rel = dst.strip_prefix(root).map_err(|_| {
        format!(
            "Refusing destination escaping workspace root: {}",
            dst.display()
        )
    })?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if is_reparse_point(&cur) {
            return Err(format!(
                "Refusing extraction through symlink/reparse point: {}",
                cur.display()
            ));
        }
    }
    Ok(())
}

/// Pack a `LivingPrism.exe` stub + validated ZIP payload into a self-extracting `LPBN01` executable.
/// Strips any pre-existing `LPBN01` overlay from `stub_bytes`, self-validates every ZIP entry's
/// CRC-32, compression, and allowlisted path mapping, and appends the 64-byte `LPBN01` trailer.
pub fn append_bundle_to_stub(
    stub_bytes: &[u8],
    zip_bytes: &[u8],
) -> Result<(Vec<u8>, BundleTrailer), String> {
    if stub_bytes.len() < 64 || &stub_bytes[0..2] != b"MZ" {
        return Err("Stub executable is missing a valid PE (MZ) header".to_string());
    }
    if zip_bytes.is_empty() || (zip_bytes.len() as u64) > MAX_BUNDLE_PAYLOAD_BYTES {
        return Err(format!(
            "Bundle ZIP size out of bounds ({} bytes)",
            zip_bytes.len()
        ));
    }

    // Strip any previous LPBN01 overlay cleanly so re-packing an already packed binary is idempotent.
    let clean_stub: &[u8] = if stub_bytes.len() as u64 >= BUNDLE_TRAILER_LEN {
        let tail: [u8; 64] = stub_bytes[stub_bytes.len() - 64..].try_into().unwrap();
        if let Some(prev) = BundleTrailer::parse(&tail, stub_bytes.len() as u64)? {
            let off = usize::try_from(prev.payload_offset)
                .map_err(|_| "Previous bundle offset overflow".to_string())?;
            &stub_bytes[..off]
        } else {
            stub_bytes
        }
    } else {
        stub_bytes
    };

    // Self-validate every ZIP entry (CRC-32, DEFLATE, path safety, and target mapping allowlist).
    let dummy_ws = WorkspacePaths {
        mode: WorkspaceMode::ManagedLocalAppData,
        root: PathBuf::from("lp_validate"),
        runtime_dir: PathBuf::from("lp_validate").join("runtime"),
        mods_dir: PathBuf::from("lp_validate").join("mods"),
        cache_dir: PathBuf::from("lp_validate").join("cache"),
        data_dir: PathBuf::from("lp_validate").join("data"),
        logs_dir: PathBuf::from("lp_validate").join("logs"),
        config_json: PathBuf::from("lp_validate").join("config.json"),
    };
    let entry_count = for_each_zip_entry(zip_bytes, |entry_path, _bytes| {
        let _ = map_bundle_entry_dest(&dummy_ws, entry_path)?;
        Ok(())
    })?;
    if entry_count == 0 {
        return Err("Refusing to pack an empty ZIP bundle (0 entries)".to_string());
    }

    let trailer = BundleTrailer {
        payload_offset: clean_stub.len() as u64,
        payload_len: zip_bytes.len() as u64,
        payload_sha256: sha256(zip_bytes),
        entry_count: entry_count as u64,
    };

    let total_len = clean_stub
        .len()
        .checked_add(zip_bytes.len())
        .and_then(|v| v.checked_add(BUNDLE_TRAILER_LEN as usize))
        .ok_or_else(|| "Packed executable size overflow".to_string())?;
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(clean_stub);
    out.extend_from_slice(zip_bytes);
    out.extend_from_slice(&trailer.to_bytes());
    Ok((out, trailer))
}

fn dir_has_any_regular_file(dir: &Path, depth: usize) -> bool {
    if depth > 4 || is_reparse_point(dir) {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if is_reparse_point(&p) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_file() && meta.len() > 0 {
            return true;
        }
        if meta.is_dir() && dir_has_any_regular_file(&p, depth + 1) {
            return true;
        }
    }
    false
}

/// Verify that `.bundle_manifest` exists, is not a reparse point, lists at least one file,
/// and every listed extracted non-config file is still present on disk (accepting
/// `mods\LivingVice.asi.disabled` when `mods\LivingVice.asi` was toggled off by the user).
fn bundle_manifest_intact(ws: &WorkspacePaths, manifest_path: &Path) -> bool {
    if is_reparse_point(&ws.root) || is_reparse_point(manifest_path) {
        return false;
    }
    if !dir_has_any_regular_file(&ws.runtime_dir.join("shader-replace"), 0) {
        return false;
    }
    let Ok(text) = fs::read_to_string(manifest_path) else {
        return false;
    };
    let mut count = 0usize;
    for raw_line in text.lines() {
        let rel = raw_line.trim();
        if rel.is_empty() {
            continue;
        }
        let norm_fwd = rel.replace('\\', "/");
        if validate_zip_entry_path(&norm_fwd).ok().flatten().is_none() {
            return false;
        }
        let target = ws.root.join(rel);
        let disabled_alt = if norm_fwd.eq_ignore_ascii_case("mods/livingvice.asi") {
            Some(ws.mods_dir.join("LivingVice.asi.disabled"))
        } else if norm_fwd.eq_ignore_ascii_case("mods/arabicvice.dll") {
            Some(ws.mods_dir.join("ArabicVice.dll.disabled"))
        } else if norm_fwd.eq_ignore_ascii_case("mods/arabicvice/arabic_pack.bin") {
            Some(ws.mods_dir.join("ArabicVice").join("arabic_pack.bin.disabled"))
        } else {
            None
        };
        let present = if let Some(disabled) = disabled_alt {
            (!is_reparse_point(&target) && target.is_file())
                || (!is_reparse_point(&disabled) && disabled.is_file())
        } else {
            !is_reparse_point(&target) && target.is_file()
        };
        if !present {
            return false;
        }
        count += 1;
    }
    count > 0
}

/// Extract an embedded `LPBN01` bundle from `exe_path` into `ws` with full SHA-256 & CRC-32
/// verification, `.bundle_stamp` + `.bundle_manifest` self-healing cache, Portable-mode
/// protection, `LivingVice.asi.disabled` preservation, and user-config preservation.
pub fn ensure_bundle_extracted(
    exe_path: &Path,
    ws: &WorkspacePaths,
    force: bool,
    mut on_progress: impl FnMut(&str, &str, usize, usize),
) -> Result<ExtractReport, String> {
    let Some(trailer) = inspect_embedded_bundle(exe_path)? else {
        return Ok(ExtractReport::NoEmbeddedBundle);
    };

    // Portable safety guard: NEVER overwrite a portable install unless explicitly forced (`--unpack-only`).
    if ws.mode == WorkspaceMode::Portable && !force {
        return Ok(ExtractReport::SkippedPortable);
    }

    let expected_hex = trailer.sha256_hex();
    let stamp_path = ws.root.join(BUNDLE_STAMP_FILE);
    let manifest_path = ws.root.join(BUNDLE_MANIFEST_FILE);
    if !force
        && let Ok(stamp) = fs::read_to_string(&stamp_path)
        && stamp.trim().eq_ignore_ascii_case(&expected_hex)
        && ws.engine_exe().is_some()
        && bundle_manifest_intact(ws, &manifest_path)
    {
        return Ok(ExtractReport::AlreadyUpToDate);
    }

    if is_reparse_point(&ws.root)
        || is_reparse_point(&stamp_path)
        || is_reparse_point(&manifest_path)
    {
        return Err(format!(
            "Refusing extraction: workspace, stamp, or manifest is a symlink/reparse point ({})",
            ws.root.display()
        ));
    }

    on_progress(
        "Verifying embedded LivingPrism bundle SHA-256...",
        "جارٍ التحقق من سلامة حزمة LivingPrism (SHA-256)...",
        0,
        trailer.entry_count as usize,
    );

    let payload_len = usize::try_from(trailer.payload_len)
        .map_err(|_| "Embedded bundle length exceeds addressable memory".to_string())?;
    let mut f =
        File::open(exe_path).map_err(|e| format!("Failed opening {}: {e}", exe_path.display()))?;
    f.seek(SeekFrom::Start(trailer.payload_offset))
        .map_err(|e| format!("Failed seeking to embedded bundle payload: {e}"))?;
    let mut zip_bytes = vec![0u8; payload_len];
    f.read_exact(&mut zip_bytes)
        .map_err(|e| format!("Failed reading embedded bundle payload: {e}"))?;

    let actual_sha = sha256(&zip_bytes);
    if actual_sha != trailer.payload_sha256 {
        return Err(format!(
            "Embedded bundle SHA-256 verification FAILED (expected {}, got {})",
            expected_hex,
            hex_encode_32(&actual_sha)
        ));
    }

    fs::create_dir_all(&ws.root)
        .map_err(|e| format!("Failed creating workspace {}: {e}", ws.root.display()))?;
    if is_reparse_point(&ws.root) {
        return Err(format!(
            "Refusing extraction: workspace is a symlink/reparse point ({})",
            ws.root.display()
        ));
    }

    let total_entries = trailer.entry_count as usize;
    let mut extracted_files = 0usize;
    let mut preserved_configs = 0usize;
    let mut seen_entries = 0usize;
    let mut manifest_entries: Vec<String> = Vec::new();

    let actual_count = for_each_zip_entry(&zip_bytes, |entry_path, data| {
        seen_entries += 1;
        let (canonical_dst, create_if_missing) = map_bundle_entry_dest(ws, entry_path)?;
        let disabled_candidate = if entry_path.eq_ignore_ascii_case("mods/livingvice.asi") {
            Some(ws.mods_dir.join("LivingVice.asi.disabled"))
        } else if entry_path.eq_ignore_ascii_case("mods/arabicvice.dll") {
            Some(ws.mods_dir.join("ArabicVice.dll.disabled"))
        } else if entry_path.eq_ignore_ascii_case("mods/arabicvice/arabic_pack.bin") {
            Some(ws.mods_dir.join("ArabicVice").join("arabic_pack.bin.disabled"))
        } else {
            None
        };
        let dst = if let Some(disabled_path) = disabled_candidate {
            if is_reparse_point(&disabled_path) {
                return Err(format!(
                    "Refusing extraction: symlink/reparse point at {}",
                    disabled_path.display()
                ));
            }
            if !canonical_dst.exists() && disabled_path.is_file() {
                disabled_path
            } else {
                canonical_dst.clone()
            }
        } else {
            canonical_dst.clone()
        };
        verify_no_reparse_ancestors(&ws.root, &dst)?;

        on_progress(
            &format!("Extracting [{seen_entries}/{total_entries}] {entry_path}"),
            &format!("استخراج [{seen_entries}/{total_entries}] {entry_path}"),
            seen_entries,
            total_entries,
        );

        if create_if_missing && dst.exists() {
            preserved_configs += 1;
            return Ok(());
        }

        atomic_write_bytes(&dst, &data).map_err(|e| e.to_string())?;
        if !create_if_missing
            && let Ok(rel) = canonical_dst.strip_prefix(&ws.root)
        {
            manifest_entries.push(rel.to_string_lossy().replace('/', "\\"));
        }
        extracted_files += 1;
        Ok(())
    })?;

    if actual_count as u64 != trailer.entry_count {
        return Err(format!(
            "Embedded bundle entry count mismatch (expected {}, extracted {actual_count})",
            trailer.entry_count
        ));
    }

    manifest_entries.sort();
    manifest_entries.dedup();
    let manifest_body = if manifest_entries.is_empty() {
        String::new()
    } else {
        format!("{}\n", manifest_entries.join("\n"))
    };
    verify_no_reparse_ancestors(&ws.root, &manifest_path)?;
    atomic_write_bytes(&manifest_path, manifest_body.as_bytes()).map_err(|e| e.to_string())?;

    verify_no_reparse_ancestors(&ws.root, &stamp_path)?;
    atomic_write_bytes(&stamp_path, format!("{expected_hex}\n").as_bytes())
        .map_err(|e| e.to_string())?;

    Ok(ExtractReport::Extracted {
        extracted_files,
        preserved_configs,
        sha256: expected_hex,
    })
}

/// First-run smart hardware auto-preset: runs ONLY on a brand-new install where NO
/// `settings.ini` exists yet (checking `resolve_settings_ini_path(root)` across all
/// `data\<TitleId>\settings.ini` directories, `data\7952987A\settings.ini`, and `<root>\settings.ini`).
/// Returns `Ok(true)` if initial settings were created, `Ok(false)` if pre-existing settings were preserved.
pub fn ensure_first_run_settings(root: &Path) -> Result<bool, String> {
    let resolved = resolve_settings_ini_path(root);
    let primary = root.join("data").join("7952987A").join("settings.ini");
    let legacy = root.join("settings.ini");
    if resolved.exists() || primary.exists() || legacy.exists() {
        return Ok(false);
    }

    let specs = detect_system_specs(root);
    let amdnr = inspect_amdnr(root);
    let rec = recommend(&specs, Preset::Balanced, &amdnr);
    apply_recommendation(root, &rec, &amdnr).map_err(|e| e.to_string())?;
    let _ = crate::config::sync_arabic_vice_subtitles(root);
    Ok(true)
}
