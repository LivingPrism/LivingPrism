//! Official Runtime Downloader & Importer using native Win32 `WinHTTP` (zero OpenSSL/curl bloat)
//! and a self-contained, zero-dependency, bounds-checked pure-Rust ZIP / RFC 1951 DEFLATE extractor.
//!
//! Supported actions:
//! - Microsoft Direct3D 12 Agility SDK (`1.620.2`) official NuGet package -> `D3D12\D3D12Core.dll`.
//! - Official AMDNR local folder import (copies only recognized AMDNR runtime files, creates a
//!   backup, and enforces `[Spoofing] Dxgi = false`).
//! - Official AMDNR latest release URL discovery (never bundles proprietary binaries).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_URL,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpQueryOption,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::amdnr::{AMDNR_OFFICIAL_URL, AmdnrStatus, inspect_amdnr};
use crate::config::{
    WorkspacePaths, atomic_write_bytes, backup_configs, patch_ini_text, read_config_text,
    read_ini_value,
};
use crate::hardware::GpuVendor;
use crate::uninstall::{is_path_equal_or_child_ci, is_reparse_point};

pub const AGILITY_SDK_VERSION: &str = "1.620.2";
pub const AGILITY_SDK_URL: &str =
    "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.d3d12/1.620.2/microsoft.direct3d.d3d12.1.620.2.nupkg";
pub const AGILITY_SDK_ZIP_ENTRY: &str = "build/native/bin/x64/D3D12Core.dll";

pub const FSR_SDK_VERSION: &str = "2.4.0";
pub const FSR_RUNTIME_FILES: [(&str, &str); 3] = [
    (
        "amd_fidelityfx_loader_dx12.dll",
        "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_loader_dx12.dll",
    ),
    (
        "amd_fidelityfx_upscaler_dx12.dll",
        "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_upscaler_dx12.dll",
    ),
    (
        "amd_fidelityfx_framegeneration_dx12.dll",
        "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_framegeneration_dx12.dll",
    ),
];

pub const DLSS_SDK_VERSION: &str = "310.9.16";
pub const DLSS_RUNTIME_FILES: [(&str, &str); 3] = [
    (
        "nvngx_dlss.dll",
        "https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlss.dll",
    ),
    (
        "nvngx_dlssd.dll",
        "https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlssd.dll",
    ),
    (
        "nvngx_dlssg.dll",
        "https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlssg.dll",
    ),
];

pub const XESS_SDK_VERSION: &str = "3.0.2";
pub const XESS_SDK_ZIP_URL: &str =
    "https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip";
/// Exact pinned FIPS-180-4 SHA-256 of the official `intel/xess` `v3.0.2` release archive
/// (`XeSS_SDK_3.0.2.zip`, `76,839,749` bytes).
pub const XESS_SDK_ZIP_SHA256: &str =
    "88b8a373f30e33f3558a77a93e634f11b8132fc3047ea1a8edeead32b8471990";
/// Official Intel XeSS `v3.0.2` DLLs extracted from `XeSS_SDK_3.0.2.zip`:
/// `(dest_filename, zip_entry_path, required)`.
pub const XESS_SDK_ZIP_ENTRIES: [(&str, &str, bool); 4] = [
    ("libxess.dll", "bin/libxess.dll", true),
    ("libxess_fg.dll", "bin/libxess_fg.dll", true),
    ("libxell.dll", "bin/libxell.dll", true),
    ("libxess_dx11.dll", "bin/libxess_dx11.dll", false),
];
/// Exact pinned FIPS-180-4 SHA-256 digests of the 4 official Intel XeSS `v3.0.2` signed DLLs.
pub const XESS_SDK_DLL_SHA256S: [(&str, &str); 4] = [
    (
        "libxess.dll",
        "251659dd84a3e84de67c886a4186e01f3eca49b00641906fe38bb6b807e5d5b7",
    ),
    (
        "libxess_fg.dll",
        "ec5e0c65e075570c6ede72618bb666d0be0c2e10b2ea9762c0fe8cb8e375ab27",
    ),
    (
        "libxell.dll",
        "d2030dcd694fda8f2ec7e044b13e6db8f0b56d4ba9113a5efad334e3f3ded8c7",
    ),
    (
        "libxess_dx11.dll",
        "c7cfe86f0c9d94e4fb3696d3cd5035e2bbb6a8b1b0572f8b7395a4cdfd0c625e",
    ),
];
/// Official pinned raw URLs matching `intel/xess` tag `v3.0.2` (`bin/`).
pub const XESS_RUNTIME_FILES: [(&str, &str); 4] = [
    (
        "libxess.dll",
        "https://raw.githubusercontent.com/intel/xess/v3.0.2/bin/libxess.dll",
    ),
    (
        "libxess_fg.dll",
        "https://raw.githubusercontent.com/intel/xess/v3.0.2/bin/libxess_fg.dll",
    ),
    (
        "libxell.dll",
        "https://raw.githubusercontent.com/intel/xess/v3.0.2/bin/libxell.dll",
    ),
    (
        "libxess_dx11.dll",
        "https://raw.githubusercontent.com/intel/xess/v3.0.2/bin/libxess_dx11.dll",
    ),
];
/// Minimum byte floor for real official Intel XeSS `v3.0.2` signed DLLs (smallest is `libxess_dx11.dll` at ~152 KiB).
pub const XESS_MIN_OFFICIAL_DLL_BYTES: usize = 100 * 1024;

pub const AMDNR_LATEST_API_URL: &str =
    "https://api.github.com/repos/3zwr1/AMDNR/releases/latest";

const MAX_DOWNLOAD_BYTES: usize = 160 * 1024 * 1024;
const MAX_ZIP_ENTRY_BYTES: usize = 128 * 1024 * 1024;
const MAX_ZIP_TOTAL_BYTES: usize = 512 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 16_384;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeSetupReport {
    pub installed_files: Vec<(PathBuf, u64)>,
    pub skipped_existing: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadState {
    Idle,
    Running {
        stage_en: String,
        stage_ar: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Completed {
        msg_en: String,
        msg_ar: String,
        warning: bool,
    },
    Cancelled,
    Failed(String),
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHttpsUrl {
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

/// Strictly parse an `https://` URL (refuses plain `http://` or malformed URLs).
pub fn parse_https_url(url: &str) -> Result<ParsedHttpsUrl, String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "Refusing non-HTTPS download URL".to_string())?;
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() || authority.contains('@') || authority.contains(' ') {
        return Err("Malformed HTTPS URL authority".to_string());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => {
            let port: u16 = p.parse().map_err(|_| "Invalid HTTPS port".to_string())?;
            (h.to_string(), port)
        }
        _ => (authority.to_string(), 443),
    };
    if host.is_empty() {
        return Err("Empty HTTPS host".to_string());
    }
    Ok(ParsedHttpsUrl {
        host,
        port,
        path_and_query,
    })
}

/// Stream an HTTPS resource via native Win32 `WinHTTP` with live progress & immediate cancellation.
/// Refuses HTTPS -> HTTP downgrades and enforces a 160 MiB memory ceiling.
pub fn https_download_bytes(
    url: &str,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<u8>, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".to_string());
    }
    let parsed = parse_https_url(url)?;

    let session_raw = unsafe {
        WinHttpOpen(
            w!("LivingPrism/2.4.1"),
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

    let _ = unsafe { WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000) };
    let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP.to_ne_bytes();
    unsafe {
        WinHttpSetOption(
            Some(session.0 as *const _),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy),
        )
    }
    .map_err(|e| format!("Failed enforcing HTTPS redirect policy on session: {e}"))?;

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
            Some(&redirect_policy),
        )
    }
    .map_err(|e| format!("Failed enforcing HTTPS redirect policy on request: {e}"))?;

    unsafe { WinHttpSendRequest(request.0, None, None, 0, 0, 0) }
        .map_err(|e| format!("Network request failed: {e}"))?;
    unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }
        .map_err(|e| format!("Failed receiving HTTPS response: {e}"))?;

    // Verify final post-redirect URL strictly remained HTTPS.
    let final_url = query_final_request_url(request.0)?;
    if !final_url
        .as_bytes()
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
    {
        return Err("Refusing non-HTTPS redirected URL".to_string());
    }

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

    if !(200..300).contains(&status_code) {
        return Err(format!("Server returned HTTP {status_code}"));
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
        let cl_usize = usize::try_from(content_len)
            .map_err(|_| format!("Download exceeds addressable limit ({content_len} bytes)"))?;
        if cl_usize > MAX_DOWNLOAD_BYTES {
            return Err(format!(
                "Download exceeds safety limit ({content_len} bytes)"
            ));
        }
        Some(content_len)
    } else {
        None
    };

    on_progress(0, total_bytes);
    let mut body = Vec::with_capacity(
        total_bytes
            .and_then(|n| usize::try_from(n).ok())
            .map(|n| n.min(8 * 1024 * 1024))
            .unwrap_or(256 * 1024),
    );
    let mut buf = [0u8; 32 * 1024];

    loop {
        if cancel.load(Ordering::Acquire) {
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
        let new_len = body
            .len()
            .checked_add(read_now as usize)
            .ok_or_else(|| "Download size overflow".to_string())?;
        if new_len > MAX_DOWNLOAD_BYTES {
            return Err("Download exceeded 160 MiB safety limit".to_string());
        }
        body.extend_from_slice(&buf[..read_now as usize]);
        on_progress(body.len() as u64, total_bytes);
    }

    if let Some(expected) = total_bytes
        && (body.len() as u64) != expected
    {
        return Err(format!(
            "Incomplete HTTPS download (received {} of {expected} bytes)",
            body.len()
        ));
    }

    Ok(body)
}

fn query_final_request_url(request: *mut core::ffi::c_void) -> Result<String, String> {
    let mut byte_len: u32 = 0;
    let _ = unsafe { WinHttpQueryOption(request, WINHTTP_OPTION_URL, None, &mut byte_len) };
    if !(2..=16_384).contains(&byte_len) {
        return Err("Failed querying final HTTPS redirect URL".to_string());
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
    let nul_pos = trimmed.iter().position(|&c| c == 0).unwrap_or(trimmed.len());
    String::from_utf16(&trimmed[..nul_pos]).map_err(|_| "Invalid UTF-16 final URL".to_string())
}

/// Download official Microsoft Direct3D 12 Agility SDK (`1.620.2`) from NuGet,
/// verify ZIP CRC-32 + PE `"MZ"` signature, and atomically install `D3D12\D3D12Core.dll`.
pub fn download_and_install_agility_sdk(
    root: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<PathBuf, String> {
    let ws = WorkspacePaths::from_root(root);
    if is_reparse_point(&ws.root) {
        return Err(format!(
            "Refusing to install runtime into symlink/reparse point workspace: {}",
            ws.root.display()
        ));
    }
    let nupkg = https_download_bytes(AGILITY_SDK_URL, cancel, |dl, total| {
        on_progress(
            &format!("Downloading D3D12 Agility SDK {AGILITY_SDK_VERSION}..."),
            &format!("جارٍ تنزيل D3D12 Agility SDK {AGILITY_SDK_VERSION}..."),
            dl,
            total,
        );
    })?;

    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".to_string());
    }
    on_progress(
        "Extracting & verifying D3D12Core.dll...",
        "جارٍ استخراج والتحقق من D3D12Core.dll...",
        nupkg.len() as u64,
        Some(nupkg.len() as u64),
    );

    install_agility_sdk_from_zip_bytes(&ws.runtime_dir, &nupkg)
}

/// Validate that downloaded runtime DLL bytes have a PE `"MZ"` signature and plausible minimum size.
pub fn validate_pe_dll_bytes(name: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 1024 || &bytes[0..2] != b"MZ" {
        return Err(format!(
            "Downloaded {name} failed PE (MZ) integrity verification ({} bytes)",
            bytes.len()
        ));
    }
    Ok(())
}

/// Strictly validate an x86_64 Windows PE DLL (`MZ` header + `PE\0\0` NT signature + `AMD64`
/// machine `0x8664` + minimum size floor) and return its lowercase FIPS-180-4 SHA-256 hex digest.
pub fn validate_pe64_dll_bytes(
    name: &str,
    bytes: &[u8],
    min_bytes: usize,
) -> Result<String, String> {
    let floor = min_bytes.max(1024);
    if bytes.len() < floor || &bytes[0..2] != b"MZ" {
        return Err(format!(
            "{name} failed PE (MZ) / size sanity check ({} bytes < {floor})",
            bytes.len()
        ));
    }
    if bytes.len() < 0x40 {
        return Err(format!("{name} DOS header truncated"));
    }
    let pe_off =
        u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    let coff_end = pe_off
        .checked_add(6)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| format!("{name} has out-of-bounds PE header offset ({pe_off})"))?;
    if &bytes[pe_off..pe_off + 4] != b"PE\0\0" {
        return Err(format!("{name} is missing a valid PE\\0\\0 signature"));
    }
    let machine = u16::from_le_bytes([bytes[pe_off + 4], bytes[coff_end - 1]]);
    if machine != 0x8664 {
        return Err(format!(
            "{name} is not a 64-bit x86_64 PE binary (machine={machine:#06X})"
        ));
    }
    let digest = crate::bundle::sha256_hex(bytes);
    if digest.bytes().all(|b| b == b'0') {
        return Err(format!("{name} produced invalid zero SHA-256 digest"));
    }
    Ok(digest)
}

fn ensure_non_reparse_subdir(parent: &Path, child: &str) -> Result<PathBuf, String> {
    if is_reparse_point(parent) {
        return Err(format!(
            "Refusing to install runtime into symlink/reparse point: {}",
            parent.display()
        ));
    }
    let dir = parent.join(child);
    if is_reparse_point(&dir) {
        return Err(format!(
            "Refusing to install runtime into symlink/reparse point: {}",
            dir.display()
        ));
    }
    Ok(dir)
}

fn is_installed_dll(path: &Path) -> bool {
    !is_reparse_point(path)
        && fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() >= 1024)
}

/// Pure, testable extractor: extract `build/native/bin/x64/D3D12Core.dll` from a NuGet `.nupkg`
/// ZIP payload, verify CRC-32 + PE `"MZ"` header, and write atomically to `<runtime_dir>\D3D12\D3D12Core.dll`.
pub fn install_agility_sdk_from_zip_bytes(
    runtime_dir: &Path,
    zip_bytes: &[u8],
) -> Result<PathBuf, String> {
    let dll_bytes = extract_zip_entry(zip_bytes, AGILITY_SDK_ZIP_ENTRY)?;
    if dll_bytes.len() < 64 || &dll_bytes[0..2] != b"MZ" {
        return Err("Extracted D3D12Core.dll is missing a valid PE (MZ) header".to_string());
    }
    let dst_dir = ensure_non_reparse_subdir(runtime_dir, "D3D12")?;
    let dst = dst_dir.join("D3D12Core.dll");
    if is_reparse_point(&dst) {
        return Err(format!("Refusing reparse-point target: {}", dst.display()));
    }
    atomic_write_bytes(&dst, &dll_bytes).map_err(|e| e.to_string())?;
    Ok(dst)
}

/// Download official AMD FidelityFX SDK `v2.4.0` signed DX12 DLLs into `<runtime_dir>\fsr\`.
/// Skips DLLs already present on disk unless `force == true`.
pub fn download_and_install_fsr_runtime(
    root: &Path,
    force: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<RuntimeSetupReport, String> {
    download_dll_set(
        root,
        "fsr",
        "AMD FSR",
        FSR_SDK_VERSION,
        &FSR_RUNTIME_FILES,
        force,
        cancel,
        &mut on_progress,
    )
}

/// Download official NVIDIA DLSS `v310.9.16` signed DLLs into `<runtime_dir>\dlss\`.
/// Skips DLLs already present on disk unless `force == true`.
pub fn download_and_install_dlss_runtime(
    root: &Path,
    force: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<RuntimeSetupReport, String> {
    download_dll_set(
        root,
        "dlss",
        "NVIDIA DLSS",
        DLSS_SDK_VERSION,
        &DLSS_RUNTIME_FILES,
        force,
        cancel,
        &mut on_progress,
    )
}

/// Pure, testable Intel XeSS `v3.0.2` archive extractor (`libxess.dll`, `libxess_fg.dll`,
/// `libxell.dll`, and optional `libxess_dx11.dll`) with ZIP CRC-32 + PE64 + size + SHA-256
/// validation BEFORE writing, and atomic rollback on any write failure.
pub fn install_xess_sdk_from_zip_bytes(
    runtime_dir: &Path,
    zip_bytes: &[u8],
) -> Result<RuntimeSetupReport, String> {
    install_xess_sdk_from_zip_bytes_verified(runtime_dir, zip_bytes, 1024, None, None)
}

/// Same as `install_xess_sdk_from_zip_bytes` with explicit per-DLL minimum size floor and optional
/// pinned FIPS-180-4 SHA-256 digests for the archive (`expected_zip_sha256`) and extracted DLLs
/// (`expected_dll_sha256s`). Live official downloads ALWAYS enforce `XESS_SDK_ZIP_SHA256` and
/// `XESS_SDK_DLL_SHA256S`.
pub fn install_xess_sdk_from_zip_bytes_verified(
    runtime_dir: &Path,
    zip_bytes: &[u8],
    min_dll_bytes: usize,
    expected_zip_sha256: Option<&str>,
    expected_dll_sha256s: Option<&[(&str, &str)]>,
) -> Result<RuntimeSetupReport, String> {
    let dst_dir = ensure_non_reparse_subdir(runtime_dir, "xess")?;

    if let Some(exp_zip) = expected_zip_sha256 {
        let actual_zip = crate::bundle::sha256_hex(zip_bytes);
        if !actual_zip.eq_ignore_ascii_case(exp_zip) {
            return Err(format!(
                "Intel XeSS {XESS_SDK_VERSION} archive SHA-256 mismatch (expected {exp_zip}, got {actual_zip})"
            ));
        }
    }

    // Phase 1: Extract & strictly validate ALL DLLs in memory before modifying disk.
    let mut staged: Vec<(&'static str, Vec<u8>)> = Vec::with_capacity(XESS_SDK_ZIP_ENTRIES.len());
    for &(file_name, zip_entry, required) in &XESS_SDK_ZIP_ENTRIES {
        match extract_zip_entry(zip_bytes, zip_entry) {
            Ok(bytes) => {
                let actual_sha = validate_pe64_dll_bytes(file_name, &bytes, min_dll_bytes)?;
                if let Some(expected_map) = expected_dll_sha256s {
                    let exp = expected_map
                        .iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case(file_name))
                        .map(|(_, h)| *h)
                        .ok_or_else(|| {
                            format!(
                                "Missing pinned SHA-256 digest entry for Intel XeSS {file_name}"
                            )
                        })?;
                    if !actual_sha.eq_ignore_ascii_case(exp) {
                        return Err(format!(
                            "Intel XeSS {file_name} SHA-256 mismatch (expected {exp}, got {actual_sha})"
                        ));
                    }
                }
                staged.push((file_name, bytes));
            }
            Err(e) if !required && e.contains("not found inside ZIP") => {
                // Optional DX11 helper DLL absent from archive — skip cleanly.
            }
            Err(e) => {
                return Err(format!(
                    "Intel XeSS {XESS_SDK_VERSION} archive verification failed for {file_name}: {e}"
                ));
            }
        }
    }

    // Phase 2: Pre-check target reparse safety & snapshot existing files for clean rollback.
    let mut backups: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::with_capacity(staged.len());
    for &(file_name, _) in &staged {
        let dst = dst_dir.join(file_name);
        if is_reparse_point(&dst) {
            return Err(format!("Refusing reparse-point target: {}", dst.display()));
        }
        let prev = if dst.is_file() {
            Some(
                fs::read(&dst)
                    .map_err(|e| format!("Failed snapshotting existing {}: {e}", dst.display()))?,
            )
        } else {
            None
        };
        backups.push((dst, prev));
    }

    // Phase 3: Atomic writes with full rollback on any failure.
    let mut report = RuntimeSetupReport::default();
    for (written_count, ((file_name, bytes), (dst, _))) in
        staged.iter().zip(backups.iter()).enumerate()
    {
        if let Err(e) = atomic_write_bytes(dst, bytes) {
            for (rb_dst, prev_opt) in backups.iter().take(written_count) {
                match prev_opt {
                    Some(prev_bytes) => {
                        let _ = atomic_write_bytes(rb_dst, prev_bytes);
                    }
                    None => {
                        let _ = fs::remove_file(rb_dst);
                    }
                }
            }
            return Err(format!(
                "Failed installing Intel XeSS {file_name} (rolled back safely): {e}"
            ));
        }
        report
            .installed_files
            .push((dst.clone(), bytes.len() as u64));
    }

    Ok(report)
}

/// Download the official Intel XeSS `v3.0.2` GitHub Release archive (`XeSS_SDK_3.0.2.zip`),
/// verify ZIP CRC-32 + x86_64 PE headers + 100 KiB size floor + SHA-256, and atomically
/// extract `libxess.dll`, `libxess_fg.dll`, `libxell.dll`, and `libxess_dx11.dll` into `<runtime_dir>\xess\`.
pub fn download_and_install_xess_runtime(
    root: &Path,
    force: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<RuntimeSetupReport, String> {
    let ws = WorkspacePaths::from_root(root);
    if is_reparse_point(&ws.root) {
        return Err(format!(
            "Refusing to install runtime into symlink/reparse point workspace: {}",
            ws.root.display()
        ));
    }
    let xess_dir = ensure_non_reparse_subdir(&ws.runtime_dir, "xess")?;
    if !force
        && XESS_SDK_ZIP_ENTRIES
            .iter()
            .filter(|(_, _, req)| *req)
            .all(|(name, _, _)| is_installed_dll(&xess_dir.join(name)))
    {
        return Ok(RuntimeSetupReport {
            installed_files: Vec::new(),
            skipped_existing: XESS_SDK_ZIP_ENTRIES
                .iter()
                .filter(|(name, _, _)| is_installed_dll(&xess_dir.join(name)))
                .count(),
        });
    }

    let zip_bytes = https_download_bytes(XESS_SDK_ZIP_URL, cancel, |dl, total| {
        on_progress(
            &format!("Downloading Intel XeSS SDK {XESS_SDK_VERSION} (XeSR · XeFG · XeLL)..."),
            &format!("جارٍ تنزيل Intel XeSS SDK {XESS_SDK_VERSION} (XeSR · XeFG · XeLL)..."),
            dl,
            total,
        );
    })?;
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".to_string());
    }
    on_progress(
        &format!("Extracting & verifying Intel XeSS {XESS_SDK_VERSION} DLLs..."),
        &format!("جارٍ استخراج والتحقق من مكتبات Intel XeSS {XESS_SDK_VERSION}..."),
        zip_bytes.len() as u64,
        Some(zip_bytes.len() as u64),
    );

    install_xess_sdk_from_zip_bytes_verified(
        &ws.runtime_dir,
        &zip_bytes,
        XESS_MIN_OFFICIAL_DLL_BYTES,
        Some(XESS_SDK_ZIP_SHA256),
        Some(&XESS_SDK_DLL_SHA256S),
    )
}

#[allow(clippy::too_many_arguments)]
fn download_dll_set(
    root: &Path,
    subdir: &str,
    label: &str,
    version: &str,
    entries: &[(&str, &str)],
    force: bool,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<RuntimeSetupReport, String> {
    let ws = WorkspacePaths::from_root(root);
    if is_reparse_point(&ws.root) {
        return Err(format!(
            "Refusing to install runtime into symlink/reparse point workspace: {}",
            ws.root.display()
        ));
    }
    let target_dir = ensure_non_reparse_subdir(&ws.runtime_dir, subdir)?;
    let mut report = RuntimeSetupReport::default();

    let mut todo: Vec<(&str, &str)> = Vec::new();
    for &(name, url) in entries {
        let dst = target_dir.join(name);
        if !force && is_installed_dll(&dst) {
            report.skipped_existing += 1;
        } else {
            todo.push((name, url));
        }
    }

    let total_steps = todo.len();
    for (idx, (name, url)) in todo.into_iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".to_string());
        }
        let step = idx + 1;
        let bytes = https_download_bytes(url, cancel, |dl, total| {
            on_progress(
                &format!("[{step}/{total_steps}] Downloading {label} {version} ({name})..."),
                &format!("[{step}/{total_steps}] جارٍ تنزيل {label} {version} ({name})..."),
                dl,
                total,
            );
        })?;
        validate_pe_dll_bytes(name, &bytes)?;
        let dst = target_dir.join(name);
        if is_reparse_point(&dst) {
            return Err(format!("Refusing reparse-point target: {}", dst.display()));
        }
        atomic_write_bytes(&dst, &bytes).map_err(|e| e.to_string())?;
        report.installed_files.push((dst, bytes.len() as u64));
    }

    Ok(report)
}

/// Unified 1-click official runtime orchestrator: downloads ONLY missing official components
/// (`D3D12 Agility SDK 1.620.2`, all 3 `AMD FidelityFX FSR 2.4.0` DLLs, `NVIDIA DLSS 310.9.16`
/// on NVIDIA GPUs or when `include_dlss` is `true`, and `Intel XeSS 3.0.2` on Intel GPUs).
pub fn download_missing_official_runtimes(
    root: &Path,
    vendor: GpuVendor,
    include_dlss: bool,
    cancel: &AtomicBool,
    on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<RuntimeSetupReport, String> {
    download_missing_official_runtimes_ext(
        root,
        vendor,
        include_dlss,
        vendor == GpuVendor::Intel,
        cancel,
        on_progress,
    )
}

/// Extended official runtime orchestrator with explicit `include_xess` control (`--all-upscalers`).
pub fn download_missing_official_runtimes_ext(
    root: &Path,
    vendor: GpuVendor,
    include_dlss: bool,
    include_xess: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<RuntimeSetupReport, String> {
    enum Task {
        AgilitySdk,
        XessSdk,
        Dll {
            subdir: &'static str,
            label: &'static str,
            name: &'static str,
            url: &'static str,
        },
    }

    let ws = WorkspacePaths::from_root(root);
    if is_reparse_point(&ws.root) {
        return Err(format!(
            "Refusing to install runtime into symlink/reparse point workspace: {}",
            ws.root.display()
        ));
    }
    let mut report = RuntimeSetupReport::default();
    let mut tasks: Vec<Task> = Vec::new();

    let d3d12_dst = ws.runtime_dir.join("D3D12").join("D3D12Core.dll");
    if is_installed_dll(&d3d12_dst) {
        report.skipped_existing += 1;
    } else {
        tasks.push(Task::AgilitySdk);
    }

    for &(name, url) in &FSR_RUNTIME_FILES {
        let dst = ws.runtime_dir.join("fsr").join(name);
        if is_installed_dll(&dst) {
            report.skipped_existing += 1;
        } else {
            tasks.push(Task::Dll {
                subdir: "fsr",
                label: "AMD FSR 2.4.0",
                name,
                url,
            });
        }
    }

    if include_dlss || vendor == GpuVendor::Nvidia {
        for &(name, url) in &DLSS_RUNTIME_FILES {
            let dst = ws.runtime_dir.join("dlss").join(name);
            if is_installed_dll(&dst) {
                report.skipped_existing += 1;
            } else {
                tasks.push(Task::Dll {
                    subdir: "dlss",
                    label: "NVIDIA DLSS 310.9.16",
                    name,
                    url,
                });
            }
        }
    }

    if include_xess || vendor == GpuVendor::Intel {
        let xess_dir = ws.runtime_dir.join("xess");
        let core_ready = XESS_SDK_ZIP_ENTRIES
            .iter()
            .filter(|(_, _, req)| *req)
            .all(|(name, _, _)| is_installed_dll(&xess_dir.join(name)));
        if core_ready {
            report.skipped_existing += 3;
        } else {
            tasks.push(Task::XessSdk);
        }
    }

    // Pre-flight reparse-point verification across all queued target subdirs & files
    // BEFORE initiating any HTTPS download.
    let mut need_d3d12 = false;
    let mut need_fsr = false;
    let mut need_dlss = false;
    let mut need_xess = false;
    for task in &tasks {
        match task {
            Task::AgilitySdk => need_d3d12 = true,
            Task::XessSdk => need_xess = true,
            Task::Dll { subdir, name, .. } => {
                if *subdir == "fsr" {
                    need_fsr = true;
                } else if *subdir == "dlss" {
                    need_dlss = true;
                }
                let dst = ws.runtime_dir.join(subdir).join(name);
                if is_reparse_point(&dst) {
                    return Err(format!("Refusing reparse-point target: {}", dst.display()));
                }
            }
        }
    }
    if need_d3d12 {
        let dir = ensure_non_reparse_subdir(&ws.runtime_dir, "D3D12")?;
        let dst = dir.join("D3D12Core.dll");
        if is_reparse_point(&dst) {
            return Err(format!("Refusing reparse-point target: {}", dst.display()));
        }
    }
    if need_fsr {
        let _ = ensure_non_reparse_subdir(&ws.runtime_dir, "fsr")?;
    }
    if need_dlss {
        let _ = ensure_non_reparse_subdir(&ws.runtime_dir, "dlss")?;
    }
    if need_xess {
        let dir = ensure_non_reparse_subdir(&ws.runtime_dir, "xess")?;
        for &(name, _, _) in &XESS_SDK_ZIP_ENTRIES {
            let dst = dir.join(name);
            if is_reparse_point(&dst) {
                return Err(format!("Refusing reparse-point target: {}", dst.display()));
            }
        }
    }

    let total_steps = tasks.len();
    for (idx, task) in tasks.into_iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".to_string());
        }
        let step = idx + 1;
        match task {
            Task::AgilitySdk => {
                let nupkg = https_download_bytes(AGILITY_SDK_URL, cancel, |dl, total| {
                    on_progress(
                        &format!("[{step}/{total_steps}] Downloading D3D12 Agility SDK {AGILITY_SDK_VERSION}..."),
                        &format!("[{step}/{total_steps}] جارٍ تنزيل D3D12 Agility SDK {AGILITY_SDK_VERSION}..."),
                        dl,
                        total,
                    );
                })?;
                if cancel.load(Ordering::Acquire) {
                    return Err("Cancelled".to_string());
                }
                on_progress(
                    &format!("[{step}/{total_steps}] Extracting D3D12Core.dll..."),
                    &format!("[{step}/{total_steps}] جارٍ استخراج D3D12Core.dll..."),
                    nupkg.len() as u64,
                    Some(nupkg.len() as u64),
                );
                let dst = install_agility_sdk_from_zip_bytes(&ws.runtime_dir, &nupkg)?;
                let sz = fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
                report.installed_files.push((dst, sz));
            }
            Task::XessSdk => {
                let zip_bytes = https_download_bytes(XESS_SDK_ZIP_URL, cancel, |dl, total| {
                    on_progress(
                        &format!("[{step}/{total_steps}] Downloading Intel XeSS SDK {XESS_SDK_VERSION}..."),
                        &format!("[{step}/{total_steps}] جارٍ تنزيل Intel XeSS SDK {XESS_SDK_VERSION}..."),
                        dl,
                        total,
                    );
                })?;
                if cancel.load(Ordering::Acquire) {
                    return Err("Cancelled".to_string());
                }
                on_progress(
                    &format!("[{step}/{total_steps}] Extracting Intel XeSS {XESS_SDK_VERSION} DLLs..."),
                    &format!("[{step}/{total_steps}] جارٍ استخراج مكتبات Intel XeSS {XESS_SDK_VERSION}..."),
                    zip_bytes.len() as u64,
                    Some(zip_bytes.len() as u64),
                );
                let xess_rep = install_xess_sdk_from_zip_bytes_verified(
                    &ws.runtime_dir,
                    &zip_bytes,
                    XESS_MIN_OFFICIAL_DLL_BYTES,
                    Some(XESS_SDK_ZIP_SHA256),
                    Some(&XESS_SDK_DLL_SHA256S),
                )?;
                report.installed_files.extend(xess_rep.installed_files);
            }
            Task::Dll {
                subdir,
                label,
                name,
                url,
            } => {
                let target_dir = ensure_non_reparse_subdir(&ws.runtime_dir, subdir)?;
                let bytes = https_download_bytes(url, cancel, |dl, total| {
                    on_progress(
                        &format!("[{step}/{total_steps}] Downloading {label} ({name})..."),
                        &format!("[{step}/{total_steps}] جارٍ تنزيل {label} ({name})..."),
                        dl,
                        total,
                    );
                })?;
                validate_pe_dll_bytes(name, &bytes)?;
                let dst = target_dir.join(name);
                if is_reparse_point(&dst) {
                    return Err(format!("Refusing reparse-point target: {}", dst.display()));
                }
                atomic_write_bytes(&dst, &bytes).map_err(|e| e.to_string())?;
                report.installed_files.push((dst, bytes.len() as u64));
            }
        }
    }

    Ok(report)
}

/// Resolve the latest official AMDNR GitHub Release HTML URL via WinHTTP,
/// falling back cleanly to `AMDNR_OFFICIAL_URL` if offline or rate-limited.
pub fn fetch_latest_amdnr_release_url(cancel: &AtomicBool) -> String {
    let Ok(bytes) = https_download_bytes(AMDNR_LATEST_API_URL, cancel, |_, _| {}) else {
        return AMDNR_OFFICIAL_URL.to_string();
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return AMDNR_OFFICIAL_URL.to_string();
    };
    extract_github_html_url(text).unwrap_or_else(|| AMDNR_OFFICIAL_URL.to_string())
}

pub fn extract_github_html_url(json: &str) -> Option<String> {
    const EXACT_BASE: &str = "https://github.com/3zwr1/AMDNR/releases";
    const PREFIX_SLASH: &str = "https://github.com/3zwr1/AMDNR/releases/";
    let marker = "\"html_url\"";
    let mut search = json;
    while let Some(pos) = search.find(marker) {
        let rest = search[pos + marker.len()..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let after_q = after_colon.trim_start().strip_prefix('"')?;
            if let Some(end) = after_q.find('"') {
                let candidate = &after_q[..end];
                let valid_boundary =
                    candidate == EXACT_BASE || candidate.starts_with(PREFIX_SLASH);
                let safe_chars = candidate
                    .bytes()
                    .all(|b| b > 0x20 && b < 0x7F && b != b'\\');
                if valid_boundary && safe_chars {
                    return Some(candidate.to_string());
                }
            }
        }
        search = &search[pos + marker.len()..];
    }
    None
}

/// Recognized AMDNR root-level payload files (matched case-insensitively).
/// Root `lmxxf*.dll` / `lmxxf*.pak` payloads and `OptiScaler.dll` (mapped to `d3d12.dll` when
/// `d3d12.dll` is absent in official AMDNR release archives) are handled dynamically.
const AMDNR_IMPORT_ROOT_FILES: [&str; 8] = [
    "d3d12.dll",
    "OptiScaler.ini",
    "MochizukiNrRuntime.dll",
    "AMDNRFinalImageFlow.dll",
    "MOCHI-README.txt",
    "MOCHI-SOURCE.txt",
    "NR-RESOLUTION-NOTES.txt",
    "SOURCE-AVAILABILITY.txt",
];

/// Recognized AMDNR runtime subdirectories imported recursively (matched case-insensitively).
const AMDNR_IMPORT_SUBDIRS: [&str; 9] = [
    "dlssnr-amd",
    "AMDNR-Runtimes",
    "AMDNR-NeuralHub-090",
    "AMDNR-NeuralHub-080",
    "AMDNR-SR-WrongGPU",
    "AMDNR-SR-E",
    "FSR4Fast",
    "OptiScaler",
    "Licenses",
];

const MAX_AMDNR_IMPORT_DEPTH: usize = 12;
const MAX_AMDNR_IMPORT_FILES: usize = 20_000;
const STREAM_COPY_BUF_BYTES: usize = 256 * 1024;
const DEFENDER_RENAME_RETRY_MS: [u64; 5] = [25, 50, 100, 150, 200];

static COPY_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmdnrImportReport {
    pub files_copied: usize,
    pub total_bytes: u64,
    pub skipped_entries: usize,
    pub status: AmdnrStatus,
}

/// Convert long Windows paths (`>= 240` UTF-16 units) to extended-length `\\?\` syntax
/// (or `\\?\UNC\...` for UNC paths) so deeply nested `dlssnr-amd\...` or `OptiScaler\custom\...`
/// paths never fail with Windows `MAX_PATH` (`260`) errors even when `LongPathsEnabled` is off.
pub fn to_win_long_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\?\") || raw.starts_with(r"\\.\") {
        return path.to_path_buf();
    }
    if raw.encode_utf16().count() < 240 {
        return path.to_path_buf();
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        return path.to_path_buf();
    };
    if abs
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return path.to_path_buf();
    }
    let norm = abs.to_string_lossy().replace('/', "\\");
    if let Some(unc_rest) = norm.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{unc_rest}"))
    } else {
        PathBuf::from(format!(r"\\?\{norm}"))
    }
}

fn is_safe_import_segment(seg: &str) -> bool {
    !seg.contains('/') && is_safe_zip_segment(seg)
}

fn is_amdnr_protected_root_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "livingprismengine.exe"
            | "livingprism.exe"
            | "larp.exe"
            | "settings.ini"
            | "user.ps1"
            | "options.ini"
            | "game-dir.txt"
            | "config.json"
            | "mods"
            | "saves"
            | "save-backups"
            | "cache"
            | "data"
            | "logs"
            | "shader-replace"
            | "d3d12"
            | "fsr"
            | "dlss"
            | "xess"
    )
}

fn is_amdnr_skipped_file(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.is_empty()
        || low.ends_with(".log")
        || low.ends_with(".jsonl")
        || low.ends_with(".marker")
        || low.ends_with(".tmp")
        || low.ends_with(".bak")
        || low.contains(".prev")
        || low.starts_with(".amdnr-anr-backup")
        || low == "desktop.ini"
        || low == "thumbs.db"
}

fn is_amdnr_skipped_dir(top_subdir: &str, parent_is_data: bool, dir_name: &str) -> bool {
    let low = dir_name.to_ascii_lowercase();
    if low.starts_with(".amdnr-anr-backup")
        || low == "amdnr_backup"
        || low == ".git"
        || low == "__pycache__"
    {
        return true;
    }
    // Skip runtime-generated NeuralHub GPU/weight shader cache (`AMDNR-NeuralHub-*\data\cache\`).
    if top_subdir
        .to_ascii_lowercase()
        .starts_with("amdnr-neuralhub-")
        && parent_is_data
        && low == "cache"
    {
        return true;
    }
    false
}

fn is_recognized_amdnr_root_file(name: &str) -> bool {
    if is_amdnr_protected_root_name(name) || is_amdnr_skipped_file(name) {
        return false;
    }
    if AMDNR_IMPORT_ROOT_FILES
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(name))
    {
        return true;
    }
    let low = name.to_ascii_lowercase();
    low.starts_with("lmxxf") && (low.ends_with(".dll") || low.ends_with(".pak"))
}

fn is_recognized_amdnr_subdir(name: &str) -> bool {
    !is_amdnr_protected_root_name(name)
        && AMDNR_IMPORT_SUBDIRS
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(name))
}

fn is_regular_non_reparse_file_path(path: &Path) -> bool {
    let p = to_win_long_path(path);
    !is_reparse_point(&p) && fs::symlink_metadata(&p).is_ok_and(|m| m.is_file())
}

fn is_regular_non_reparse_dir_path(path: &Path) -> bool {
    let p = to_win_long_path(path);
    !is_reparse_point(&p) && fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir())
}

fn has_amdnr_anchor(dir: &Path) -> bool {
    if !is_regular_non_reparse_dir_path(dir) {
        return false;
    }
    is_regular_non_reparse_file_path(&dir.join("d3d12.dll"))
        || is_regular_non_reparse_file_path(&dir.join("OptiScaler.dll"))
        || is_regular_non_reparse_file_path(&dir.join("OptiScaler.ini"))
        || is_regular_non_reparse_file_path(&dir.join("MochizukiNrRuntime.dll"))
        || is_regular_non_reparse_file_path(&dir.join("LmxxfNrRuntime.dll"))
        || is_regular_non_reparse_dir_path(&dir.join("dlssnr-amd"))
}

/// Resolve an AMDNR source folder supporting:
/// 1) `source_dir` directly containing AMDNR files (`d3d12.dll` / `OptiScaler.dll` / `OptiScaler.ini` / `MochizukiNrRuntime.dll` / `LmxxfNrRuntime.dll` / `dlssnr-amd\`),
/// 2) `source_dir\bin\`, or
/// 3) a unique nested release subfolder (e.g. `AMDNR-v0.3.5.8.30\` or `AMDNR-v0.3.5.8.30\bin\`).
///
/// Refuses symlink/junction/reparse-point roots fail-closed.
fn resolve_amdnr_source_dir(source_dir: &Path) -> Result<PathBuf, String> {
    let src_lp = to_win_long_path(source_dir);
    if is_reparse_point(&src_lp) {
        return Err(format!(
            "Refusing symlink/reparse point source folder: {}",
            source_dir.display()
        ));
    }
    if !fs::symlink_metadata(&src_lp).is_ok_and(|m| m.is_dir()) {
        return Err(format!("Folder does not exist: {}", source_dir.display()));
    }

    if has_amdnr_anchor(source_dir) {
        return Ok(source_dir.to_path_buf());
    }
    let direct_bin = source_dir.join("bin");
    if has_amdnr_anchor(&direct_bin) {
        return Ok(direct_bin);
    }

    let mut nested_candidates: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(&src_lp) {
        for entry in entries.flatten() {
            let sub = entry.path();
            if !is_regular_non_reparse_dir_path(&sub) {
                continue;
            }
            if has_amdnr_anchor(&sub) {
                nested_candidates.push(sub);
            } else {
                let sub_bin = sub.join("bin");
                if has_amdnr_anchor(&sub_bin) {
                    nested_candidates.push(sub_bin);
                }
            }
        }
    }

    match nested_candidates.len() {
        1 => Ok(nested_candidates.remove(0)),
        n if n > 1 => Err(
            "Multiple AMDNR subfolders found — please select the specific AMDNR folder directly"
                .to_string(),
        ),
        _ => Err(
            "Selected folder does not contain AMDNR files (expected d3d12.dll, OptiScaler.dll, OptiScaler.ini, MochizukiNrRuntime.dll, LmxxfNrRuntime.dll, or dlssnr-amd\\)"
                .to_string(),
        ),
    }
}

struct PlannedCopy {
    src: PathBuf,
    rel: PathBuf,
    size: u64,
    is_root_optiscaler_ini: bool,
}

#[allow(clippy::too_many_arguments)]
fn collect_amdnr_subdir_files(
    top_subdir: &str,
    src_dir: &Path,
    rel_dir: &Path,
    depth: usize,
    parent_is_data: bool,
    cancel: &AtomicBool,
    plan: &mut Vec<PlannedCopy>,
    total_bytes: &mut u64,
    skipped_entries: &mut usize,
) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".to_string());
    }
    if depth > MAX_AMDNR_IMPORT_DEPTH {
        return Err(format!(
            "AMDNR folder exceeds maximum recursion depth ({MAX_AMDNR_IMPORT_DEPTH}): {}",
            src_dir.display()
        ));
    }
    let src_dir_lp = to_win_long_path(src_dir);
    if is_reparse_point(&src_dir_lp) {
        *skipped_entries = skipped_entries.saturating_add(1);
        return Ok(());
    }

    let entries = fs::read_dir(&src_dir_lp)
        .map_err(|e| format!("Failed reading {}: {e}", src_dir.display()))?;
    for entry_res in entries {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".to_string());
        }
        let entry = entry_res
            .map_err(|e| format!("Failed reading directory entry in {}: {e}", src_dir.display()))?;
        let path = entry.path();
        let path_lp = to_win_long_path(&path);
        if is_reparse_point(&path_lp) {
            *skipped_entries = skipped_entries.saturating_add(1);
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            *skipped_entries = skipped_entries.saturating_add(1);
            continue;
        };
        if !is_safe_import_segment(name) {
            *skipped_entries = skipped_entries.saturating_add(1);
            continue;
        }
        let meta = fs::symlink_metadata(&path_lp)
            .map_err(|e| format!("Failed inspecting {}: {e}", path.display()))?;
        if meta.is_dir() {
            if is_amdnr_skipped_dir(top_subdir, parent_is_data, name) {
                *skipped_entries = skipped_entries.saturating_add(1);
                continue;
            }
            let next_rel = rel_dir.join(name);
            let child_is_data = depth == 1 && name.eq_ignore_ascii_case("data");
            collect_amdnr_subdir_files(
                top_subdir,
                &path,
                &next_rel,
                depth + 1,
                child_is_data,
                cancel,
                plan,
                total_bytes,
                skipped_entries,
            )?;
        } else if meta.is_file() {
            if is_amdnr_skipped_file(name) {
                *skipped_entries = skipped_entries.saturating_add(1);
                continue;
            }
            if plan.len() >= MAX_AMDNR_IMPORT_FILES {
                return Err(format!(
                    "AMDNR folder exceeds safety cap ({MAX_AMDNR_IMPORT_FILES} files)"
                ));
            }
            let size = meta.len();
            *total_bytes = total_bytes.saturating_add(size);
            plan.push(PlannedCopy {
                src: path,
                rel: rel_dir.join(name),
                size,
                is_root_optiscaler_ini: false,
            });
        }
    }
    Ok(())
}

fn ensure_safe_dst_dir(
    runtime_dir: &Path,
    dst_dir: &Path,
    verified_dirs: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    if verified_dirs.contains(dst_dir) {
        return Ok(());
    }
    let rel = dst_dir.strip_prefix(runtime_dir).map_err(|_| {
        format!(
            "Refusing destination outside runtime directory: {}",
            dst_dir.display()
        )
    })?;
    let mut cur = runtime_dir.to_path_buf();
    let cur_lp = to_win_long_path(&cur);
    if is_reparse_point(&cur_lp) {
        return Err(format!(
            "Refusing symlink/reparse point runtime directory: {}",
            cur.display()
        ));
    }
    fs::create_dir_all(&cur_lp)
        .map_err(|e| format!("Failed creating {}: {e}", cur.display()))?;
    verified_dirs.insert(cur.clone());

    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return Err(format!(
                "Refusing non-normal destination path component: {}",
                dst_dir.display()
            ));
        };
        cur.push(seg);
        let seg_lp = to_win_long_path(&cur);
        if is_reparse_point(&seg_lp) {
            return Err(format!(
                "Refusing symlink/reparse point target directory: {}",
                cur.display()
            ));
        }
        match fs::symlink_metadata(&seg_lp) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "Refusing non-directory obstacle at destination: {}",
                    cur.display()
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&seg_lp)
                    .map_err(|err| format!("Failed creating {}: {err}", cur.display()))?;
            }
            Err(e) => {
                return Err(format!("Failed inspecting {}: {e}", cur.display()));
            }
        }
        verified_dirs.insert(cur.clone());
    }
    Ok(())
}

fn normalize_win_path_str(p: &Path) -> String {
    let s = p.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped.replace('/', "\\").trim_end_matches('\\').to_string()
}

/// If a path setting inside an imported `OptiScaler.ini` points inside `effective_src`
/// (e.g. imported from another installed game folder), relocate it cleanly into `dst_rt`.
/// Leaves `auto` and all unrelated paths untouched.
fn relocate_optiscaler_lib_path(val: &str, effective_src: &Path, dst_rt: &Path) -> Option<String> {
    let trimmed = val.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return None;
    }
    let val_norm = trimmed.replace('/', "\\");
    let val_clean = val_norm.trim_end_matches('\\');
    let val_low = val_clean.to_ascii_lowercase();

    let mut src_variants = vec![normalize_win_path_str(effective_src)];
    if let Ok(canon) = fs::canonicalize(effective_src) {
        let c_norm = normalize_win_path_str(&canon);
        if !src_variants
            .iter()
            .any(|v| v.eq_ignore_ascii_case(&c_norm))
        {
            src_variants.push(c_norm);
        }
    }

    for src_norm in src_variants {
        if src_norm.is_empty() {
            continue;
        }
        let src_low = src_norm.to_ascii_lowercase();
        if val_low == src_low {
            return Some(dst_rt.display().to_string());
        }
        let prefix = format!("{src_low}\\");
        if val_low.starts_with(&prefix) {
            let suffix = &val_clean[src_norm.len() + 1..];
            if !suffix.is_empty()
                && Path::new(suffix)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
            {
                return Some(dst_rt.join(suffix).display().to_string());
            }
        }
    }
    None
}

const OPTISCALER_RELOCATABLE_PATH_KEYS: [(&str, &str); 6] = [
    ("Libraries", "NvngxPath"),
    ("Libraries", "NvngxDlssPath"),
    ("Libraries", "NvngxFeaturePath"),
    ("Libraries", "FfxDx12Path"),
    ("DlssNr", "AmdRuntimePath"),
    ("Plugins", "Path"),
];

fn patch_imported_optiscaler_ini(
    raw_text: &str,
    effective_src: &Path,
    dst_rt: &Path,
) -> String {
    let mut relocated: Vec<(&'static str, &'static str, String)> = Vec::new();
    for (section, key) in OPTISCALER_RELOCATABLE_PATH_KEYS {
        if let Some(cur) = read_ini_value(raw_text, section, key)
            && let Some(new_val) = relocate_optiscaler_lib_path(&cur, effective_src, dst_rt)
        {
            relocated.push((section, key, new_val));
        }
    }
    let mut updates: Vec<(&str, &str, &str)> = Vec::with_capacity(relocated.len() + 1);
    for (sec, k, v) in &relocated {
        updates.push((*sec, *k, v.as_str()));
    }
    // HARD SAFETY INVARIANT: ALWAYS lock `[Spoofing] Dxgi = false` on imported OptiScaler.ini.
    updates.push(("Spoofing", "Dxgi", "false"));
    patch_ini_text(raw_text, &updates)
}

fn clear_readonly_if_regular(path: &Path) {
    let p = to_win_long_path(path);
    if !is_reparse_point(&p)
        && let Ok(meta) = fs::symlink_metadata(&p)
        && meta.is_file()
        && meta.permissions().readonly()
    {
        let mut perms = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = fs::set_permissions(&p, perms);
    }
}

fn is_transient_win_lock_err(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(5 | 32))
}

/// Bounded retry around `fs::rename` (25 / 50 / 100 / 150 / 200 ms) so transient Windows Defender
/// scan locks on newly written `.dll` / `.pak` temp files never abort an AMDNR import.
fn rename_with_defender_retry(
    tmp_lp: &Path,
    dst_lp: &Path,
    dst_display: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut attempt = 0usize;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".to_string());
        }
        if is_reparse_point(dst_lp) {
            return Err(format!("Refusing reparse-point target: {}", dst_display.display()));
        }
        clear_readonly_if_regular(dst_lp);
        match fs::rename(tmp_lp, dst_lp) {
            Ok(()) => return Ok(()),
            Err(e)
                if is_transient_win_lock_err(&e)
                    && attempt < DEFENDER_RENAME_RETRY_MS.len() =>
            {
                let delay = DEFENDER_RENAME_RETRY_MS[attempt];
                attempt += 1;
                thread::sleep(Duration::from_millis(delay));
            }
            Err(e) => {
                return Err(format!("Failed replacing {}: {e}", dst_display.display()));
            }
        }
    }
}

/// Stream-copy `src` into `dst` atomically via a short sibling `.tmp` file (`create_new(true)`) +
/// Defender-retry rename using a reusable 256 KiB buffer (low RAM even on 795 MB `LmxxfNrRuntime.pak`
/// or 266 MB `nvngx_dlssnr.dll`), supporting long `\\?\` paths, immediate cancellation, and live progress.
fn atomic_copy_file_streaming(
    src: &Path,
    dst: &Path,
    buf: &mut [u8],
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(u64),
) -> Result<u64, String> {
    let src_lp = to_win_long_path(src);
    let dst_lp = to_win_long_path(dst);
    if is_reparse_point(&src_lp) {
        return Err(format!("Refusing reparse-point source: {}", src.display()));
    }
    if is_reparse_point(&dst_lp) {
        return Err(format!("Refusing reparse-point target: {}", dst.display()));
    }
    let parent = dst
        .parent()
        .ok_or_else(|| format!("Destination missing parent: {}", dst.display()))?;
    let seq = COPY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".lp.{}.{seq}.tmp", std::process::id()));
    let tmp_lp = to_win_long_path(&tmp_path);
    if is_reparse_point(&tmp_lp) {
        return Err(format!(
            "Refusing reparse-point temp target: {}",
            tmp_path.display()
        ));
    }

    let mut written: u64 = 0;
    let copy_res = (|| -> Result<(), String> {
        let mut reader =
            File::open(&src_lp).map_err(|e| format!("Failed opening {}: {e}", src.display()))?;
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_lp)
            .map_err(|e| format!("Failed creating temp {}: {e}", tmp_path.display()))?;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("Cancelled".to_string());
            }
            let n = reader
                .read(buf)
                .map_err(|e| format!("Failed reading {}: {e}", src.display()))?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("Failed writing {}: {e}", dst.display()))?;
            written = written.saturating_add(n as u64);
            on_chunk(n as u64);
        }
        writer
            .flush()
            .map_err(|e| format!("Failed flushing {}: {e}", tmp_path.display()))?;
        Ok(())
    })();

    if let Err(e) = copy_res {
        let _ = fs::remove_file(&tmp_lp);
        return Err(e);
    }

    if let Err(e) = rename_with_defender_retry(&tmp_lp, &dst_lp, dst, cancel) {
        let _ = fs::remove_file(&tmp_lp);
        return Err(e);
    }
    Ok(written)
}

/// Safely import a full official AMDNR release folder (root binaries including `OptiScaler.dll` ->
/// `d3d12.dll` mapping + `LmxxfNrRuntime.dll`/`.pak` + recursive `dlssnr-amd\`, `AMDNR-Runtimes\`,
/// `AMDNR-NeuralHub-090\`, `AMDNR-NeuralHub-080\`, `AMDNR-SR-WrongGPU\`, `AMDNR-SR-E\`,
/// `FSR4Fast\`, `OptiScaler\`, `Licenses\`) into `workspace.runtime_dir` with live progress,
/// streaming low-RAM atomic copy, long-path `\\?\` support, reparse-point rejection, noise filtering,
/// automatic config backup, and `[Spoofing] Dxgi = false` strictly locked.
pub fn import_amdnr_from_folder_with_progress(
    root: &Path,
    source_dir: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str, &str, u64, Option<u64>),
) -> Result<AmdnrImportReport, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".to_string());
    }

    let ws = WorkspacePaths::from_root(root);
    if is_reparse_point(&ws.root) || is_reparse_point(&ws.runtime_dir) {
        return Err(format!(
            "Refusing AMDNR import into symlink/reparse point workspace: {}",
            ws.runtime_dir.display()
        ));
    }

    let effective_src = resolve_amdnr_source_dir(source_dir)?;
    let effective_src_lp = to_win_long_path(&effective_src);
    if is_reparse_point(&effective_src_lp) {
        return Err(format!(
            "Refusing symlink/reparse point source folder: {}",
            effective_src.display()
        ));
    }
    if is_path_equal_or_child_ci(&effective_src, &ws.runtime_dir)
        || is_path_equal_or_child_ci(&ws.runtime_dir, &effective_src)
    {
        return Err(
            "Selected folder overlaps the active LivingPrism runtime folder — select an external AMDNR folder"
                .to_string(),
        );
    }

    on_progress(
        "Scanning AMDNR release folder...",
        "جارٍ فحص ملفات مجلد AMDNR...",
        0,
        None,
    );

    // Official AMDNR release archives ship `OptiScaler.dll` (not `d3d12.dll`).
    // Prefer an explicit `d3d12.dll` if present; otherwise map `OptiScaler.dll -> d3d12.dll`.
    let has_src_d3d12 = is_regular_non_reparse_file_path(&effective_src.join("d3d12.dll"));

    let mut plan: Vec<PlannedCopy> = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut skipped_entries: usize = 0;

    let root_entries = fs::read_dir(&effective_src_lp)
        .map_err(|e| format!("Failed reading {}: {e}", effective_src.display()))?;
    for entry_res in root_entries {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".to_string());
        }
        let entry = entry_res.map_err(|e| {
            format!(
                "Failed reading directory entry in {}: {e}",
                effective_src.display()
            )
        })?;
        let path = entry.path();
        let path_lp = to_win_long_path(&path);
        if is_reparse_point(&path_lp) {
            skipped_entries = skipped_entries.saturating_add(1);
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            skipped_entries = skipped_entries.saturating_add(1);
            continue;
        };
        if !is_safe_import_segment(name) {
            skipped_entries = skipped_entries.saturating_add(1);
            continue;
        }
        let meta = fs::symlink_metadata(&path_lp)
            .map_err(|e| format!("Failed inspecting {}: {e}", path.display()))?;
        if meta.is_file() {
            let is_opti_dll = name.eq_ignore_ascii_case("OptiScaler.dll");
            let mapped_root = if is_opti_dll {
                if has_src_d3d12 {
                    None
                } else {
                    Some(("d3d12.dll", false))
                }
            } else if is_recognized_amdnr_root_file(name) {
                let is_opti_ini = name.eq_ignore_ascii_case("OptiScaler.ini");
                let rel_name = if is_opti_ini {
                    "OptiScaler.ini"
                } else if name.eq_ignore_ascii_case("d3d12.dll") {
                    "d3d12.dll"
                } else {
                    name
                };
                Some((rel_name, is_opti_ini))
            } else {
                None
            };

            if let Some((rel_name, is_opti_ini)) = mapped_root {
                if plan.len() >= MAX_AMDNR_IMPORT_FILES {
                    return Err(format!(
                        "AMDNR folder exceeds safety cap ({MAX_AMDNR_IMPORT_FILES} files)"
                    ));
                }
                let size = meta.len();
                total_bytes = total_bytes.saturating_add(size);
                plan.push(PlannedCopy {
                    src: path,
                    rel: PathBuf::from(rel_name),
                    size,
                    is_root_optiscaler_ini: is_opti_ini,
                });
            } else {
                skipped_entries = skipped_entries.saturating_add(1);
            }
        } else if meta.is_dir() {
            if is_recognized_amdnr_subdir(name) {
                collect_amdnr_subdir_files(
                    name,
                    &path,
                    Path::new(name),
                    1,
                    false,
                    cancel,
                    &mut plan,
                    &mut total_bytes,
                    &mut skipped_entries,
                )?;
            } else {
                skipped_entries = skipped_entries.saturating_add(1);
            }
        }
    }

    if plan.is_empty() {
        return Err("No recognized AMDNR files were found to import".to_string());
    }

    // Deterministic order sorted by relative destination path.
    plan.sort_by(|a, b| a.rel.cmp(&b.rel));

    // Create config backup BEFORE mutating anything inside `workspace.runtime_dir`.
    let _backup = backup_configs(root).map_err(|e| e.to_string())?;

    let mut verified_dirs: HashSet<PathBuf> = HashSet::new();
    let mut copy_buf = vec![0u8; STREAM_COPY_BUF_BYTES];
    let total_files = plan.len();
    let mut copied_files: usize = 0;
    let mut copied_bytes: u64 = 0;
    let mut wrote_opti_ini = false;

    for (idx, item) in plan.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".to_string());
        }
        let dst = ws.runtime_dir.join(&item.rel);
        if let Some(parent) = dst.parent() {
            ensure_safe_dst_dir(&ws.runtime_dir, parent, &mut verified_dirs)?;
        }
        if is_reparse_point(&to_win_long_path(&dst)) {
            return Err(format!(
                "Refusing to overwrite symlink/reparse point target: {}",
                dst.display()
            ));
        }

        let step = idx + 1;
        let display_rel = item.rel.to_string_lossy();
        on_progress(
            &format!("Importing AMDNR [{step}/{total_files}] {display_rel}"),
            &format!("جارٍ استيراد AMDNR [{step}/{total_files}] {display_rel}"),
            copied_bytes,
            Some(total_bytes),
        );

        if item.is_root_optiscaler_ini {
            let text = read_config_text(&item.src).map_err(|e| e.to_string())?;
            let safe = patch_imported_optiscaler_ini(&text, &effective_src, &ws.runtime_dir);
            clear_readonly_if_regular(&dst);
            atomic_write_bytes(&dst, safe.as_bytes()).map_err(|e| e.to_string())?;
            copied_bytes = copied_bytes.saturating_add(item.size);
            wrote_opti_ini = true;
        } else {
            let stage_en = format!("Importing AMDNR [{step}/{total_files}] {display_rel}");
            let stage_ar = format!("جارٍ استيراد AMDNR [{step}/{total_files}] {display_rel}");
            atomic_copy_file_streaming(&item.src, &dst, &mut copy_buf, cancel, |chunk| {
                copied_bytes = copied_bytes.saturating_add(chunk);
                on_progress(&stage_en, &stage_ar, copied_bytes, Some(total_bytes));
            })?;
        }
        copied_files = copied_files.saturating_add(1);
    }

    // HARD SAFETY INVARIANT: ensure any pre-existing `OptiScaler.ini` also locks `[Spoofing] Dxgi = false`.
    let opti_path = ws.optiscaler_ini();
    if !wrote_opti_ini && is_regular_non_reparse_file_path(&opti_path) {
        let text = read_config_text(&opti_path).map_err(|e| e.to_string())?;
        let safe = patch_ini_text(&text, &[("Spoofing", "Dxgi", "false")]);
        clear_readonly_if_regular(&opti_path);
        atomic_write_bytes(&opti_path, safe.as_bytes()).map_err(|e| e.to_string())?;
    }

    let status = inspect_amdnr(root);
    Ok(AmdnrImportReport {
        files_copied: copied_files,
        total_bytes: copied_bytes,
        skipped_entries,
        status,
    })
}

/// Safely import official AMDNR files from a local user-selected folder into `workspace.runtime_dir`.
/// Recursively imports all recognized AMDNR root binaries & subdirectories (`dlssnr-amd\`,
/// `AMDNR-Runtimes\`, `AMDNR-NeuralHub-090\`, `OptiScaler\`, `FSR4Fast\`, etc.), skips runtime
/// logs/backups/caches/reparse points, creates a backup first, and ALWAYS locks `[Spoofing] Dxgi = false`.
pub fn import_amdnr_from_folder(root: &Path, source_dir: &Path) -> Result<usize, String> {
    let cancel = AtomicBool::new(false);
    let report =
        import_amdnr_from_folder_with_progress(root, source_dir, &cancel, |_, _, _, _| {})?;
    Ok(report.files_copied)
}

// ============================================================================
// Pure-Rust Zero-Dependency ZIP + RFC 1951 DEFLATE Extractor (CRC-32 verified)
// ============================================================================

fn is_windows_reserved_device_name(stem: &str) -> bool {
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_safe_zip_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." || seg.ends_with('.') || seg.ends_with(' ') {
        return false;
    }
    if seg.bytes().any(|b| {
        b < 0x20 || matches!(b, b'<' | b'>' | b'"' | b'|' | b'?' | b'*' | b'\\' | b':')
    }) {
        return false;
    }
    let stem = seg.split('.').next().unwrap_or(seg);
    !is_windows_reserved_device_name(stem)
}

/// Strictly validate a ZIP entry path for multi-entry extraction:
/// rejects leading `/`, any `\`, drive letters (`:`), control bytes (`< 0x20`), Windows-invalid
/// chars (`< > " | ? *`), trailing `.` / space, Windows reserved device names (`CON`, `NUL`, ...),
/// `..`, `.`, or empty segments.
pub fn validate_zip_entry_path(raw: &str) -> Result<Option<&str>, String> {
    if raw.is_empty()
        || raw.contains('\0')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.starts_with('/')
    {
        return Err(format!("Refusing unsafe ZIP entry path: {raw:?}"));
    }
    if let Some(dir_part) = raw.strip_suffix('/') {
        if dir_part.is_empty() || !dir_part.split('/').all(is_safe_zip_segment) {
            return Err(format!("Refusing unsafe ZIP directory path: {raw:?}"));
        }
        return Ok(None);
    }
    if !raw.split('/').all(is_safe_zip_segment) {
        return Err(format!("Refusing unsafe ZIP entry path: {raw:?}"));
    }
    Ok(Some(raw))
}

fn decode_zip_entry(
    zip: &[u8],
    method: u16,
    expected_crc: u32,
    comp_size: usize,
    uncomp_size: usize,
    local_hdr_off: usize,
) -> Result<Vec<u8>, String> {
    if uncomp_size > MAX_ZIP_ENTRY_BYTES {
        return Err(format!(
            "ZIP entry exceeds 128 MiB safety cap ({uncomp_size} bytes)"
        ));
    }
    let lfh_end = local_hdr_off
        .checked_add(30)
        .ok_or_else(|| "ZIP local header offset overflow".to_string())?;
    if lfh_end > zip.len() || read_u32_le(zip, local_hdr_off)? != 0x0403_4B50 {
        return Err("Corrupt ZIP local file header".to_string());
    }
    let l_name_len = read_u16_le(zip, local_hdr_off + 26)? as usize;
    let l_extra_len = read_u16_le(zip, local_hdr_off + 28)? as usize;
    let data_start = lfh_end
        .checked_add(l_name_len)
        .and_then(|v| v.checked_add(l_extra_len))
        .ok_or_else(|| "ZIP local header overflow".to_string())?;
    let data_end = data_start
        .checked_add(comp_size)
        .filter(|&e| e <= zip.len())
        .ok_or_else(|| "ZIP compressed payload out of bounds".to_string())?;
    let payload = &zip[data_start..data_end];

    let decoded = match method {
        0 => {
            if comp_size != uncomp_size {
                return Err(format!(
                    "Stored ZIP entry size mismatch (comp={comp_size}, uncomp={uncomp_size})"
                ));
            }
            payload.to_vec()
        }
        8 => inflate_raw(payload, uncomp_size)?,
        other => return Err(format!("Unsupported ZIP compression method {other}")),
    };
    if decoded.len() != uncomp_size {
        return Err(format!(
            "ZIP entry size mismatch (expected {uncomp_size}, got {})",
            decoded.len()
        ));
    }
    let actual_crc = crc32(&decoded);
    if actual_crc != expected_crc {
        return Err(format!(
            "ZIP CRC-32 mismatch (expected {expected_crc:#010X}, got {actual_crc:#010X})"
        ));
    }
    Ok(decoded)
}

/// Iterate and extract every file entry from a ZIP archive (Method 0 Stored & Method 8 DEFLATE),
/// enforcing strict path validation, CRC-32 verification, per-entry (128 MiB) & total (512 MiB)
/// safety ceilings, and max 16,384 entries. Returns the number of extracted file entries.
pub fn for_each_zip_entry(
    zip: &[u8],
    mut f: impl FnMut(&str, Vec<u8>) -> Result<(), String>,
) -> Result<usize, String> {
    let eocd_pos = find_eocd(zip).ok_or_else(|| "Invalid ZIP archive (missing EOCD)".to_string())?;

    let cd_size = read_u32_le(zip, eocd_pos + 12)? as usize;
    let cd_offset = read_u32_le(zip, eocd_pos + 16)? as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= zip.len())
        .ok_or_else(|| "Corrupt ZIP central directory bounds".to_string())?;

    let mut pos = cd_offset;
    let mut count: usize = 0;
    let mut total_uncomp: usize = 0;
    let mut seen_paths: HashSet<String> = HashSet::new();

    while pos + 46 <= cd_end {
        if read_u32_le(zip, pos)? != 0x0201_4B50 {
            return Err("Corrupt ZIP central directory header".to_string());
        }
        let flags = read_u16_le(zip, pos + 8)?;
        let method = read_u16_le(zip, pos + 10)?;
        let expected_crc = read_u32_le(zip, pos + 16)?;
        let comp_u32 = read_u32_le(zip, pos + 20)?;
        let uncomp_u32 = read_u32_le(zip, pos + 24)?;
        let name_len = read_u16_le(zip, pos + 28)? as usize;
        let extra_len = read_u16_le(zip, pos + 30)? as usize;
        let comment_len = read_u16_le(zip, pos + 32)? as usize;
        let ext_attrs = read_u32_le(zip, pos + 38)?;
        let local_hdr_u32 = read_u32_le(zip, pos + 42)?;
        if (flags & 0x0001) != 0 {
            return Err("Encrypted ZIP entries are not supported".to_string());
        }
        if ((ext_attrs >> 16) & 0o170000) == 0o120000 {
            return Err("Refusing symbolic-link entry inside ZIP archive".to_string());
        }
        if comp_u32 == u32::MAX || uncomp_u32 == u32::MAX || local_hdr_u32 == u32::MAX {
            return Err("ZIP64 entries are not supported".to_string());
        }
        let comp_size = comp_u32 as usize;
        let uncomp_size = uncomp_u32 as usize;
        let local_hdr_off = local_hdr_u32 as usize;

        let name_start = pos + 46;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|&e| e <= cd_end)
            .ok_or_else(|| "ZIP filename out of bounds".to_string())?;
        let raw_name = std::str::from_utf8(&zip[name_start..name_end])
            .map_err(|_| "Non-UTF-8 ZIP entry path".to_string())?;

        let next_pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| "ZIP central directory overflow".to_string())?;

        if let Some(valid_path) = validate_zip_entry_path(raw_name)? {
            if !seen_paths.insert(valid_path.to_ascii_lowercase()) {
                return Err(format!("Duplicate ZIP entry path: {valid_path}"));
            }
            count = count.saturating_add(1);
            if count > MAX_ZIP_ENTRIES {
                return Err(format!("ZIP exceeds entry safety cap ({MAX_ZIP_ENTRIES})"));
            }
            total_uncomp = total_uncomp
                .checked_add(uncomp_size)
                .filter(|&t| t <= MAX_ZIP_TOTAL_BYTES)
                .ok_or_else(|| "ZIP exceeds total uncompressed safety cap (512 MiB)".to_string())?;
            let decoded = decode_zip_entry(
                zip,
                method,
                expected_crc,
                comp_size,
                uncomp_size,
                local_hdr_off,
            )?;
            f(valid_path, decoded)?;
        }

        pos = next_pos;
    }

    if pos != cd_end {
        return Err("Corrupt trailing bytes in ZIP central directory".to_string());
    }
    Ok(count)
}

/// Extract a single file entry (case-insensitive, `/` or `\` normalized) from a ZIP buffer,
/// supporting Method 0 (Stored) and Method 8 (DEFLATE) with strict CRC-32 & bounds checks.
pub fn extract_zip_entry(zip: &[u8], target_path: &str) -> Result<Vec<u8>, String> {
    let target_norm = target_path.replace('\\', "/").to_ascii_lowercase();
    let eocd_pos = find_eocd(zip).ok_or_else(|| "Invalid ZIP archive (missing EOCD)".to_string())?;

    let cd_size = read_u32_le(zip, eocd_pos + 12)? as usize;
    let cd_offset = read_u32_le(zip, eocd_pos + 16)? as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= zip.len())
        .ok_or_else(|| "Corrupt ZIP central directory bounds".to_string())?;

    let mut pos = cd_offset;
    while pos + 46 <= cd_end {
        if read_u32_le(zip, pos)? != 0x0201_4B50 {
            return Err("Corrupt ZIP central directory header".to_string());
        }
        let flags = read_u16_le(zip, pos + 8)?;
        let method = read_u16_le(zip, pos + 10)?;
        let expected_crc = read_u32_le(zip, pos + 16)?;
        let comp_u32 = read_u32_le(zip, pos + 20)?;
        let uncomp_u32 = read_u32_le(zip, pos + 24)?;
        let name_len = read_u16_le(zip, pos + 28)? as usize;
        let extra_len = read_u16_le(zip, pos + 30)? as usize;
        let comment_len = read_u16_le(zip, pos + 32)? as usize;
        let ext_attrs = read_u32_le(zip, pos + 38)?;
        let local_hdr_u32 = read_u32_le(zip, pos + 42)?;
        if (flags & 0x0001) != 0 {
            return Err("Encrypted ZIP entries are not supported".to_string());
        }
        if ((ext_attrs >> 16) & 0o170000) == 0o120000 {
            return Err("Refusing symbolic-link entry inside ZIP archive".to_string());
        }
        if comp_u32 == u32::MAX || uncomp_u32 == u32::MAX || local_hdr_u32 == u32::MAX {
            return Err("ZIP64 entries are not supported".to_string());
        }
        let comp_size = comp_u32 as usize;
        let uncomp_size = uncomp_u32 as usize;
        let local_hdr_off = local_hdr_u32 as usize;

        let name_start = pos + 46;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|&e| e <= cd_end)
            .ok_or_else(|| "ZIP filename out of bounds".to_string())?;
        let name = std::str::from_utf8(&zip[name_start..name_end])
            .unwrap_or("")
            .replace('\\', "/");

        let next_pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| "ZIP central directory overflow".to_string())?;

        if name.to_ascii_lowercase() == target_norm {
            if validate_zip_entry_path(&name)?.is_none() {
                return Err("Refusing directory entry as target ZIP file".to_string());
            }
            return decode_zip_entry(
                zip,
                method,
                expected_crc,
                comp_size,
                uncomp_size,
                local_hdr_off,
            );
        }
        pos = next_pos;
    }

    Err(format!("Entry '{target_path}' not found inside ZIP package"))
}

fn find_eocd(zip: &[u8]) -> Option<usize> {
    if zip.len() < 22 {
        return None;
    }
    let min_pos = zip.len().saturating_sub(22 + 65_535);
    let mut i = zip.len() - 22;
    loop {
        if zip[i..i + 4] == [0x50, 0x4B, 0x05, 0x06] {
            let comment_len = u16::from_le_bytes([zip[i + 20], zip[i + 21]]) as usize;
            if i + 22 + comment_len == zip.len() {
                return Some(i);
            }
        }
        if i == min_pos {
            break;
        }
        i -= 1;
    }
    None
}

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, String> {
    let end = off
        .checked_add(2)
        .ok_or_else(|| "Offset overflow reading u16".to_string())?;
    let slice = buf
        .get(off..end)
        .ok_or_else(|| "Unexpected EOF reading u16".to_string())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| "Offset overflow reading u32".to_string())?;
    let slice = buf
        .get(off..end)
        .ok_or_else(|| "Unexpected EOF reading u32".to_string())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

// ---- RFC 1951 Raw DEFLATE Inflate ----

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_count: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn ensure(&mut self, n: u32) -> Result<(), String> {
        while self.bit_count < n {
            let b = *self
                .data
                .get(self.pos)
                .ok_or_else(|| "Unexpected EOF in DEFLATE stream".to_string())?;
            self.pos += 1;
            self.bit_buf |= u64::from(b) << self.bit_count;
            self.bit_count += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let val = (self.bit_buf & ((1u64 << n) - 1)) as u32;
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop_bits = self.bit_count % 8;
        self.bit_buf >>= drop_bits;
        self.bit_count -= drop_bits;
    }

    fn read_aligned_u16(&mut self) -> Result<u16, String> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }

    fn read_aligned_bytes(&mut self, count: usize, out: &mut Vec<u8>) -> Result<(), String> {
        for _ in 0..count {
            out.push(self.read_bits(8)? as u8);
        }
        Ok(())
    }
}

struct HuffmanTree {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffmanTree {
    fn from_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len as usize >= counts.len() {
                return Err("Invalid Huffman code length".to_string());
            }
            if len > 0 {
                counts[len as usize] = counts[len as usize]
                    .checked_add(1)
                    .ok_or_else(|| "Huffman symbol overflow".to_string())?;
            }
        }
        let mut left: i32 = 1;
        for &c in &counts[1..] {
            left = (left << 1) - i32::from(c);
            if left < 0 {
                return Err("Oversubscribed Huffman tree in DEFLATE stream".to_string());
            }
        }
        let mut offsets = [0usize; 16];
        let mut total = 0usize;
        for bits in 1..16 {
            offsets[bits] = total;
            total += counts[bits] as usize;
        }
        let mut symbols = vec![0u16; total];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize];
                symbols[idx] = sym as u16;
                offsets[len as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: usize = 0;
        for len in 1..16 {
            code |= br.read_bits(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code >= first && code - first < count {
                let pos = index + (code - first) as usize;
                return self
                    .symbols
                    .get(pos)
                    .copied()
                    .ok_or_else(|| "Invalid Huffman symbol index".to_string());
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("Invalid Huffman code in DEFLATE stream".to_string())
    }
}

const LEN_BASE: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

pub fn inflate_raw(input: &[u8], expected_len: usize) -> Result<Vec<u8>, String> {
    let mut br = BitReader::new(input);
    let mut out = Vec::with_capacity(expected_len.min(16 * 1024 * 1024));

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                br.align_byte();
                let len = br.read_aligned_u16()?;
                let nlen = br.read_aligned_u16()?;
                if len != !nlen {
                    return Err("Corrupt stored DEFLATE block length".to_string());
                }
                if out.len().saturating_add(len as usize) > MAX_ZIP_ENTRY_BYTES {
                    return Err("DEFLATE output exceeded safety limit".to_string());
                }
                br.read_aligned_bytes(len as usize, &mut out)?;
            }
            1 => {
                let mut lit_lens = [0u8; 288];
                lit_lens[..144].fill(8);
                lit_lens[144..256].fill(9);
                lit_lens[256..280].fill(7);
                lit_lens[280..288].fill(8);
                let dist_lens = [5u8; 32];
                let lit_tree = HuffmanTree::from_lengths(&lit_lens)?;
                let dist_tree = HuffmanTree::from_lengths(&dist_lens)?;
                inflate_huffman_block(&mut br, &lit_tree, &dist_tree, &mut out)?;
            }
            2 => {
                let hlit = br.read_bits(5)? as usize + 257;
                let hdist = br.read_bits(5)? as usize + 1;
                let hclen = br.read_bits(4)? as usize + 4;
                if hlit > 286 || hdist > 32 {
                    return Err("Invalid dynamic Huffman header counts".to_string());
                }
                let mut cl_lens = [0u8; 19];
                for &slot in &CL_ORDER[..hclen] {
                    cl_lens[slot] = br.read_bits(3)? as u8;
                }
                let cl_tree = HuffmanTree::from_lengths(&cl_lens)?;
                let total = hlit + hdist;
                let mut lengths = Vec::with_capacity(total);
                while lengths.len() < total {
                    let sym = cl_tree.decode(&mut br)?;
                    match sym {
                        0..=15 => lengths.push(sym as u8),
                        16 => {
                            let prev = *lengths
                                .last()
                                .ok_or_else(|| "DEFLATE repeat without prior length".to_string())?;
                            let rep = br.read_bits(2)? as usize + 3;
                            lengths.extend(std::iter::repeat_n(prev, rep));
                        }
                        17 => {
                            let rep = br.read_bits(3)? as usize + 3;
                            lengths.extend(std::iter::repeat_n(0u8, rep));
                        }
                        18 => {
                            let rep = br.read_bits(7)? as usize + 11;
                            lengths.extend(std::iter::repeat_n(0u8, rep));
                        }
                        _ => return Err("Invalid code-length symbol".to_string()),
                    }
                    if lengths.len() > total {
                        return Err("Dynamic Huffman lengths overflow".to_string());
                    }
                }
                let lit_tree = HuffmanTree::from_lengths(&lengths[..hlit])?;
                let dist_tree = HuffmanTree::from_lengths(&lengths[hlit..total])?;
                inflate_huffman_block(&mut br, &lit_tree, &dist_tree, &mut out)?;
            }
            _ => return Err("Invalid DEFLATE block type 3".to_string()),
        }
        if bfinal != 0 {
            break;
        }
    }
    Ok(out)
}

fn inflate_huffman_block(
    br: &mut BitReader<'_>,
    lit_tree: &HuffmanTree,
    dist_tree: &HuffmanTree,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    loop {
        let sym = lit_tree.decode(br)?;
        if sym < 256 {
            if out.len() >= MAX_ZIP_ENTRY_BYTES {
                return Err("DEFLATE output exceeded safety limit".to_string());
            }
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else {
            let len_idx = (sym as usize)
                .checked_sub(257)
                .filter(|&i| i < LEN_BASE.len())
                .ok_or_else(|| "Invalid DEFLATE length symbol".to_string())?;
            let length = LEN_BASE[len_idx] + br.read_bits(LEN_EXTRA[len_idx])? as usize;

            let dist_sym = dist_tree.decode(br)? as usize;
            if dist_sym >= DIST_BASE.len() {
                return Err("Invalid DEFLATE distance symbol".to_string());
            }
            let distance = DIST_BASE[dist_sym] + br.read_bits(DIST_EXTRA[dist_sym])? as usize;
            if distance == 0 || distance > out.len() {
                return Err("DEFLATE back-reference out of range".to_string());
            }
            if out.len().saturating_add(length) > MAX_ZIP_ENTRY_BYTES {
                return Err("DEFLATE output exceeded safety limit".to_string());
            }
            for _ in 0..length {
                let b = out[out.len() - distance];
                out.push(b);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    static UT_SEQ: AtomicU64 = AtomicU64::new(0);

    struct UtDir(PathBuf);

    impl UtDir {
        fn new(tag: &str) -> Self {
            let n = UT_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir()
                .join("livingprism_rtdl_ut")
                .join(format!("{tag}_{}_{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
            let full = self.0.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&full, data).unwrap();
            full
        }
    }

    impl Drop for UtDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn create_junction(link: &Path, target: &Path) -> bool {
        Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn full_recursive_amdnr_import_copies_mochi_neuralhub_optiscaler_and_skips_noise() {
        let dir = UtDir::new("full_amdnr_import");
        let src_outer = dir.0.join("AMDNR_Extract");
        let src = src_outer.join("AMDNR-v0.3.5.8.28");
        let dst_ws = dir.0.join("Workspace");
        fs::create_dir_all(dst_ws.join("runtime")).unwrap();

        // Pre-existing sacred LivingPrism files that MUST NEVER be overwritten
        dir.write(r"Workspace\runtime\LivingPrismEngine.exe", b"SACRED_ENGINE");
        dir.write(r"Workspace\runtime\settings.ini", b"SACRED_SETTINGS");
        dir.write(r"Workspace\mods\LivingVice.asi", b"SACRED_MOD");
        dir.write(r"Workspace\data\7952987A\saves\slot01.sav", b"SACRED_SAVE");
        dir.write(r"Workspace\cache\pipelines\drawn-pipelines.txt", b"SACRED_CACHE");

        // Build complete AMDNR release fixture inside single nested release subfolder
        let opti_ini = format!(
            "[Spoofing]\r\nDxgi = true\r\n\r\n[Libraries]\r\nNvngxPath = {}\\AMDNR-NeuralHub-090\\neuralhub_host.dll\r\nNvngxDlssPath = {}\\AMDNR-NeuralHub-090\\data\r\nNvngxFeaturePath = {}\\AMDNR-NeuralHub-090\\data\r\nFfxDx12Path = auto\r\n",
            src.display(),
            src.display(),
            src.display(),
        );
        let write_src = |rel: &str, data: &[u8]| {
            let p = src.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        };

        // Root payloads
        write_src("d3d12.dll", b"PROXY_D3D12");
        write_src("OptiScaler.ini", opti_ini.as_bytes());
        write_src("MochizukiNrRuntime.dll", b"MOCHI_DLL");
        write_src("AMDNRFinalImageFlow.dll", b"FINAL_IMAGE");
        write_src("MOCHI-README.txt", b"MOCHI_README");
        write_src("MOCHI-SOURCE.txt", b"MOCHI_SOURCE");
        write_src("NR-RESOLUTION-NOTES.txt", b"NR_NOTES");
        write_src("SOURCE-AVAILABILITY.txt", b"SRC_AVAIL");
        write_src("lmxxf_runtime.dll", b"LMXXF_DLL");

        // Full recursive subdirs
        write_src(r"dlssnr-amd\CC_SILVER_AARDWOLD.bin", b"WEIGHTS_AARDWOLD");
        write_src(r"dlssnr-amd\CC_SMALL_FP8.bin", b"WEIGHTS_FP8");
        write_src(r"dlssnr-amd\aco\rdna3\d3d12_outer.nra", b"ACO_RDNA3");
        write_src(r"dlssnr-amd\shaders\wilsjo2\wilsjo2_os.spv", b"SPV_WILSJO2");
        write_src(r"AMDNR-Runtimes\mochizuki\nr-profile.ini", b"[Mochi]\r\nMode=2\r\n");
        write_src(r"AMDNR-Runtimes\neuralhub090\nr-profile.ini", b"[NH]\r\nEnabled=1\r\n");
        write_src(r"AMDNR-NeuralHub-090\neuralhub_host.dll", b"NH_HOST");
        write_src(r"AMDNR-NeuralHub-090\amdnr-binding.json", b"{}");
        write_src(r"AMDNR-NeuralHub-090\neuralhub.ini", b"[RayReconstruction]\r\nProvider=DLSS-RR\r\n");
        write_src(r"AMDNR-NeuralHub-090\settings.ini", b"[Overlay]\r\nEnabled=false\r\n");
        write_src(r"AMDNR-NeuralHub-090\data\nvngx_dlssd.dll", b"DLSSD");
        write_src(r"AMDNR-NeuralHub-090\data\nvngx_dlssnr.dll", b"DLSSNR_BIG");
        write_src(r"AMDNR-NeuralHub-090\data\nvngx_dlss.dll", b"DLSS");
        write_src(r"AMDNR-NeuralHub-090\data\nvngx_dlssg.dll", b"DLSSG");
        write_src(r"AMDNR-NeuralHub-090\data\index.ini", b"[rr]\r\nFile=nvngx_dlssd.dll\r\n");
        write_src(r"AMDNR-NeuralHub-090\ffx\amd_fidelityfx_upscaler_dx12.dll", b"NH_FFX");
        write_src(r"AMDNR-NeuralHub-080\neuralhub_host.dll", b"NH080_HOST");
        write_src(r"AMDNR-SR-WrongGPU\wronggpu_runtime.dll", b"WRONGGPU");
        write_src(r"AMDNR-SR-E\sr_e_helper.dll", b"SR_E");
        write_src(r"FSR4Fast\desktop-r3\exact\amd_fidelityfx_upscaler_dx12.dll", b"FSR4FAST");
        write_src(r"OptiScaler\amd_fidelityfx_denoiser_dx12.dll", b"FSR_RR");
        write_src(r"OptiScaler\D3D12_OptiScaler\D3D12Core.dll", b"OPTI_D3D12");
        write_src(r"OptiScaler\custom\Apex Neural Rendering FG\dlssg\anr-vkloader.dll", b"ANR_FG");
        write_src(r"Licenses\AMDNR_NOTICE.txt", b"NOTICE");

        // Runtime noise, backups, and protected collisions that MUST be skipped!
        write_src("LivingPrismEngine.exe", b"EVIL_ENGINE");
        write_src("settings.ini", b"EVIL_SETTINGS");
        write_src("OptiScaler.log", b"LOG");
        write_src("optiscaler_running_LivingPrismEngine.exe.marker", b"MARKER");
        write_src("larp.exe.prev2", b"PREV");
        write_src("unrelated_junk.exe", b"JUNK");
        write_src(r"mods\Evil.asi", b"EVIL_MOD");
        write_src(r"AMDNR_backup\d3d12.dll", b"BACKUP");
        write_src(r"AMDNR-NeuralHub-090\dlssnr_on_amd.log", b"NH_LOG");
        write_src(r"AMDNR-NeuralHub-090\data\cache\rr-deadbeef.bin", b"STALE_CACHE");
        write_src(r"AMDNR-SR-WrongGPU\wronggpu-diagnostics.jsonl", b"JSONL");
        write_src(r"OptiScaler\.amdnr-anr-backup-abc123\dlssg\old.dll", b"ANR_BAK");
        write_src(r"OptiScaler\custom\.amdnr-anr-backup-def456\old.bin", b"ANR_BAK2");

        // Source NTFS junction inside `dlssnr-amd\` must be skipped cleanly
        let outside = dir.0.join("OutsideSecret");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.bin"), b"SECRET").unwrap();
        let junc_in_src = src.join(r"dlssnr-amd\LinkedOutside");
        let junc_created = create_junction(&junc_in_src, &outside);

        let cancel = AtomicBool::new(false);
        let mut progress_calls = 0usize;
        let report = import_amdnr_from_folder_with_progress(
            &dst_ws,
            &src_outer,
            &cancel,
            |_, _, _, _| {
                progress_calls += 1;
            },
        )
        .expect("full recursive AMDNR import");

        assert!(progress_calls >= 33);
        assert_eq!(report.files_copied, 33);
        assert!(report.status.is_installed());
        assert!(report.status.has_fsr_rr);
        assert!(report.status.has_mochi_nr);
        assert!(!report.status.has_mochi_dll_only);
        assert!(report.status.has_dani_rr);
        assert!(!report.status.has_dani_partial);
        assert!(report.status.dxgi_spoofing_safe);

        let rt = dst_ws.join("runtime");
        // Verify full Mochi + NeuralHub + OptiScaler + FinalImage + FSR4Fast + WrongGPU tree
        for must_exist in [
            r"d3d12.dll",
            r"OptiScaler.ini",
            r"MochizukiNrRuntime.dll",
            r"AMDNRFinalImageFlow.dll",
            r"lmxxf_runtime.dll",
            r"MOCHI-README.txt",
            r"dlssnr-amd\CC_SILVER_AARDWOLD.bin",
            r"dlssnr-amd\CC_SMALL_FP8.bin",
            r"dlssnr-amd\aco\rdna3\d3d12_outer.nra",
            r"dlssnr-amd\shaders\wilsjo2\wilsjo2_os.spv",
            r"AMDNR-Runtimes\mochizuki\nr-profile.ini",
            r"AMDNR-Runtimes\neuralhub090\nr-profile.ini",
            r"AMDNR-NeuralHub-090\neuralhub_host.dll",
            r"AMDNR-NeuralHub-090\amdnr-binding.json",
            r"AMDNR-NeuralHub-090\neuralhub.ini",
            r"AMDNR-NeuralHub-090\settings.ini",
            r"AMDNR-NeuralHub-090\data\nvngx_dlssd.dll",
            r"AMDNR-NeuralHub-090\data\nvngx_dlssnr.dll",
            r"AMDNR-NeuralHub-090\data\nvngx_dlss.dll",
            r"AMDNR-NeuralHub-090\data\nvngx_dlssg.dll",
            r"AMDNR-NeuralHub-090\data\index.ini",
            r"AMDNR-NeuralHub-090\ffx\amd_fidelityfx_upscaler_dx12.dll",
            r"AMDNR-NeuralHub-080\neuralhub_host.dll",
            r"AMDNR-SR-WrongGPU\wronggpu_runtime.dll",
            r"AMDNR-SR-E\sr_e_helper.dll",
            r"FSR4Fast\desktop-r3\exact\amd_fidelityfx_upscaler_dx12.dll",
            r"OptiScaler\amd_fidelityfx_denoiser_dx12.dll",
            r"OptiScaler\D3D12_OptiScaler\D3D12Core.dll",
            r"OptiScaler\custom\Apex Neural Rendering FG\dlssg\anr-vkloader.dll",
            r"Licenses\AMDNR_NOTICE.txt",
        ] {
            assert!(rt.join(must_exist).is_file(), "missing imported {must_exist}");
        }

        // Verify ALL noise / backups / caches / junctions were skipped
        for must_skip in [
            r"OptiScaler.log",
            r"optiscaler_running_LivingPrismEngine.exe.marker",
            r"larp.exe.prev2",
            r"unrelated_junk.exe",
            r"AMDNR_backup\d3d12.dll",
            r"AMDNR-NeuralHub-090\dlssnr_on_amd.log",
            r"AMDNR-NeuralHub-090\data\cache\rr-deadbeef.bin",
            r"AMDNR-SR-WrongGPU\wronggpu-diagnostics.jsonl",
            r"OptiScaler\.amdnr-anr-backup-abc123\dlssg\old.dll",
            r"OptiScaler\custom\.amdnr-anr-backup-def456\old.bin",
        ] {
            assert!(!rt.join(must_skip).exists(), "noise file should have been skipped: {must_skip}");
        }
        if junc_created {
            assert!(
                !rt.join(r"dlssnr-amd\LinkedOutside\secret.bin").exists(),
                "source NTFS junction must be skipped"
            );
        }

        // Verify sacred workspace files untouched
        assert_eq!(fs::read(rt.join("LivingPrismEngine.exe")).unwrap(), b"SACRED_ENGINE");
        assert_eq!(fs::read(rt.join("settings.ini")).unwrap(), b"SACRED_SETTINGS");
        assert_eq!(fs::read(dst_ws.join(r"mods\LivingVice.asi")).unwrap(), b"SACRED_MOD");
        assert!(!dst_ws.join(r"mods\Evil.asi").exists());
        assert_eq!(
            fs::read(dst_ws.join(r"data\7952987A\saves\slot01.sav")).unwrap(),
            b"SACRED_SAVE"
        );
        assert_eq!(
            fs::read(dst_ws.join(r"cache\pipelines\drawn-pipelines.txt")).unwrap(),
            b"SACRED_CACHE"
        );

        // Verify `[Spoofing] Dxgi = false` AND `[Libraries]` absolute path relocation
        let opti_after = fs::read_to_string(rt.join("OptiScaler.ini")).unwrap();
        assert_eq!(
            read_ini_value(&opti_after, "Spoofing", "Dxgi").as_deref(),
            Some("false")
        );
        assert_eq!(
            read_ini_value(&opti_after, "Libraries", "NvngxPath").as_deref(),
            Some(rt.join(r"AMDNR-NeuralHub-090\neuralhub_host.dll").to_string_lossy().as_ref())
        );
        assert_eq!(
            read_ini_value(&opti_after, "Libraries", "NvngxDlssPath").as_deref(),
            Some(rt.join(r"AMDNR-NeuralHub-090\data").to_string_lossy().as_ref())
        );
        assert_eq!(
            read_ini_value(&opti_after, "Libraries", "FfxDx12Path").as_deref(),
            Some("auto")
        );

        // Self-import onto active runtime dir must be refused cleanly
        assert!(import_amdnr_from_folder(&dst_ws, &rt).is_err());
    }

    #[test]
    fn amdnr_import_refuses_destination_junction_and_excessive_depth() {
        let dir = UtDir::new("amdnr_safety");
        let src = dir.0.join("src");
        let dst_ws = dir.0.join("ws");
        let outside = dir.0.join("outside");
        fs::create_dir_all(src.join("dlssnr-amd")).unwrap();
        fs::create_dir_all(dst_ws.join("runtime")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(src.join("d3d12.dll"), b"PROXY").unwrap();
        fs::write(src.join(r"dlssnr-amd\CC_SILVER_AARDWOLD.bin"), b"WEIGHTS").unwrap();

        let dst_junc = dst_ws.join(r"runtime\dlssnr-amd");
        if create_junction(&dst_junc, &outside) {
            let err = import_amdnr_from_folder(&dst_ws, &src).unwrap_err();
            assert!(
                err.to_ascii_lowercase().contains("reparse")
                    || err.to_ascii_lowercase().contains("symlink"),
                "unexpected error: {err}"
            );
            assert!(!outside.join("CC_SILVER_AARDWOLD.bin").exists());
        }

        // Excessive nesting depth > MAX_AMDNR_IMPORT_DEPTH fails closed
        let deep_src = dir.0.join("deep_src");
        let mut p = deep_src.join("dlssnr-amd");
        for i in 0..=MAX_AMDNR_IMPORT_DEPTH + 1 {
            p.push(format!("d{i}"));
        }
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("bomb.spv"), b"X").unwrap();
        let clean_ws = dir.0.join("clean_ws");
        fs::create_dir_all(clean_ws.join("runtime")).unwrap();
        let depth_err = import_amdnr_from_folder(&clean_ws, &deep_src).unwrap_err();
        assert!(depth_err.contains("recursion depth"), "got: {depth_err}");
    }

    #[test]
    fn amdnr_import_mid_stream_cancellation_leaves_zero_tmp_files() {
        let dir = UtDir::new("amdnr_cancel");
        let src = dir.0.join("src");
        let dst_ws = dir.0.join("ws");
        fs::create_dir_all(src.join("dlssnr-amd")).unwrap();
        fs::create_dir_all(dst_ws.join("runtime")).unwrap();
        fs::write(src.join("d3d12.dll"), vec![0x5Au8; 600 * 1024]).unwrap();
        fs::write(src.join(r"dlssnr-amd\CC_SILVER_AARDWOLD.bin"), vec![0xA5u8; 600 * 1024])
            .unwrap();

        let cancel = AtomicBool::new(false);
        let err = import_amdnr_from_folder_with_progress(&dst_ws, &src, &cancel, |_, _, dl, _| {
            if dl > 0 {
                cancel.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
        assert_eq!(err, "Cancelled");

        // Verify zero `.tmp` files remain in `runtime\` or `runtime\dlssnr-amd\`
        for check_dir in [dst_ws.join("runtime"), dst_ws.join(r"runtime\dlssnr-amd")] {
            if let Ok(rd) = fs::read_dir(&check_dir) {
                for entry in rd.flatten() {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    assert!(
                        !name.ends_with(".tmp"),
                        "leftover temp file after cancel: {}",
                        entry.path().display()
                    );
                }
            }
        }
    }

    #[test]
    fn official_amdnr_release_maps_optiscaler_dll_to_d3d12_dll() {
        let dir = UtDir::new("amdnr_optiscaler_dll");
        let src = dir.0.join("AMDNR-v0.3.5.8.30");
        let dst_ws = dir.0.join("Workspace");
        fs::create_dir_all(src.join(r"dlssnr-amd\aco\int4\records")).unwrap();
        fs::create_dir_all(dst_ws.join("runtime")).unwrap();

        // Official release ZIP ships `OptiScaler.dll`, NOT `d3d12.dll`!
        fs::write(src.join("OptiScaler.dll"), b"OFFICIAL_OPTISCALER_PROXY").unwrap();
        fs::write(src.join("OptiScaler.ini"), b"[Spoofing]\r\nDxgi = true\r\n").unwrap();
        fs::write(src.join("MochizukiNrRuntime.dll"), b"MOCHI_010").unwrap();
        fs::write(src.join(r"dlssnr-amd\aco\int4\records\r0.nrp"), b"NRP_DATA").unwrap();

        let cancel = AtomicBool::new(false);
        let rep = import_amdnr_from_folder_with_progress(&dst_ws, &src, &cancel, |_, _, _, _| {})
            .expect("import official OptiScaler.dll release");
        let rt = dst_ws.join("runtime");
        assert_eq!(rep.files_copied, 4);
        assert!(rt.join("d3d12.dll").is_file(), "OptiScaler.dll must map to d3d12.dll");
        assert_eq!(
            fs::read(rt.join("d3d12.dll")).unwrap(),
            b"OFFICIAL_OPTISCALER_PROXY"
        );
        assert!(
            !rt.join("OptiScaler.dll").exists(),
            "OptiScaler.dll should be mapped to d3d12.dll without duplicate"
        );
        assert!(rep.status.is_installed());
        assert!(rep.status.has_mochi_nr);
        assert!(!rep.status.has_mochi_dll_only);
        assert!(rep.status.dxgi_spoofing_safe);

        // When BOTH `d3d12.dll` AND `OptiScaler.dll` exist, prefer `d3d12.dll` and skip `OptiScaler.dll`.
        fs::write(src.join("d3d12.dll"), b"EXPLICIT_D3D12_PROXY").unwrap();
        let rep2 = import_amdnr_from_folder_with_progress(&dst_ws, &src, &cancel, |_, _, _, _| {})
            .expect("import preferring explicit d3d12.dll");
        assert_eq!(rep2.files_copied, 4);
        assert_eq!(
            fs::read(rt.join("d3d12.dll")).unwrap(),
            b"EXPLICIT_D3D12_PROXY"
        );
        assert!(!rt.join("OptiScaler.dll").exists());
    }

    #[test]
    fn lmxxf_component_imports_both_dll_and_pak() {
        let dir = UtDir::new("amdnr_lmxxf_pkg");
        let src_outer = dir.0.join("Extract");
        let src = src_outer.join("AMDNR-lmxxf-0.4.6.2");
        let dst_ws = dir.0.join("Workspace");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(dst_ws.join("runtime")).unwrap();

        fs::write(src.join("LmxxfNrRuntime.dll"), b"LMXXF_DLL").unwrap();
        fs::write(src.join("LmxxfNrRuntime.pak"), b"LMXXF_PAK_PAYLOAD").unwrap();

        let copied = import_amdnr_from_folder(&dst_ws, &src_outer)
            .expect("import extracted AMDNR-lmxxf component folder");
        assert_eq!(copied, 2);
        let rt = dst_ws.join("runtime");
        assert_eq!(fs::read(rt.join("LmxxfNrRuntime.dll")).unwrap(), b"LMXXF_DLL");
        assert_eq!(
            fs::read(rt.join("LmxxfNrRuntime.pak")).unwrap(),
            b"LMXXF_PAK_PAYLOAD"
        );
    }

    #[test]
    fn relocates_all_six_optiscaler_paths_overwrites_readonly_and_formats_long_paths() {
        let dir = UtDir::new("amdnr_p2_reloc_ro");
        let src = dir.0.join("OldGameBin");
        let dst_ws = dir.0.join("Workspace");
        let rt = dst_ws.join("runtime");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&rt).unwrap();

        // Pre-existing read-only OptiScaler.ini & d3d12.dll plus protected runtime subdirs
        let existing_ini = rt.join("OptiScaler.ini");
        let existing_dll = rt.join("d3d12.dll");
        fs::write(&existing_ini, b"[Spoofing]\r\nDxgi = true\r\n").unwrap();
        fs::write(&existing_dll, b"OLD_RO_DLL").unwrap();
        for ro in [&existing_ini, &existing_dll] {
            let mut perms = fs::metadata(ro).unwrap().permissions();
            perms.set_readonly(true);
            fs::set_permissions(ro, perms).unwrap();
        }
        fs::create_dir_all(rt.join("shader-replace")).unwrap();
        fs::write(rt.join(r"shader-replace\keep.dxil"), b"SACRED_SHADERS").unwrap();

        // Source contains all 6 relocatable paths + protected dirs that must NOT be copied
        let ini_body = format!(
            "[Spoofing]\r\nDxgi = true\r\n\
             [Libraries]\r\n\
             NvngxPath = {s}\\AMDNR-NeuralHub-090\\neuralhub_host.dll\r\n\
             NvngxDlssPath = {s}\\AMDNR-NeuralHub-090\\data\r\n\
             NvngxFeaturePath = {s}\\AMDNR-NeuralHub-090\\data\r\n\
             FfxDx12Path = {s}\\OptiScaler\\amd_fidelityfx_dx12.dll\r\n\
             [DlssNr]\r\n\
             AmdRuntimePath = {s}\\dlssnr-amd\r\n\
             [Plugins]\r\n\
             Path = {s}\\OptiScaler\\plugins\r\n",
            s = src.display()
        );
        fs::write(src.join("OptiScaler.dll"), b"NEW_PROXY").unwrap();
        fs::write(src.join("OptiScaler.ini"), ini_body.as_bytes()).unwrap();
        fs::create_dir_all(src.join("shader-replace")).unwrap();
        fs::write(src.join(r"shader-replace\keep.dxil"), b"EVIL_OVERWRITE").unwrap();
        fs::create_dir_all(src.join("D3D12")).unwrap();
        fs::write(src.join(r"D3D12\D3D12Core.dll"), b"EVIL_D3D12").unwrap();

        let copied = import_amdnr_from_folder(&dst_ws, &src).expect("import over readonly targets");
        assert_eq!(copied, 2);
        assert_eq!(fs::read(&existing_dll).unwrap(), b"NEW_PROXY");
        assert_eq!(
            fs::read(rt.join(r"shader-replace\keep.dxil")).unwrap(),
            b"SACRED_SHADERS"
        );
        assert!(!rt.join(r"D3D12\D3D12Core.dll").exists());

        let patched = fs::read_to_string(&existing_ini).unwrap();
        assert_eq!(read_ini_value(&patched, "Spoofing", "Dxgi").as_deref(), Some("false"));
        assert_eq!(
            read_ini_value(&patched, "Libraries", "NvngxPath").as_deref(),
            Some(rt.join(r"AMDNR-NeuralHub-090\neuralhub_host.dll").to_string_lossy().as_ref())
        );
        assert_eq!(
            read_ini_value(&patched, "Libraries", "NvngxDlssPath").as_deref(),
            Some(rt.join(r"AMDNR-NeuralHub-090\data").to_string_lossy().as_ref())
        );
        assert_eq!(
            read_ini_value(&patched, "Libraries", "NvngxFeaturePath").as_deref(),
            Some(rt.join(r"AMDNR-NeuralHub-090\data").to_string_lossy().as_ref())
        );
        assert_eq!(
            read_ini_value(&patched, "Libraries", "FfxDx12Path").as_deref(),
            Some(rt.join(r"OptiScaler\amd_fidelityfx_dx12.dll").to_string_lossy().as_ref())
        );
        assert_eq!(
            read_ini_value(&patched, "DlssNr", "AmdRuntimePath").as_deref(),
            Some(rt.join("dlssnr-amd").to_string_lossy().as_ref())
        );
        assert_eq!(
            read_ini_value(&patched, "Plugins", "Path").as_deref(),
            Some(rt.join(r"OptiScaler\plugins").to_string_lossy().as_ref())
        );

        // Extended-length `\\?\` helper check for deep paths >= 240 chars
        let long_drive = PathBuf::from(format!(r"C:\Users\Player\{}\pack.nrx", "a".repeat(240)));
        assert!(
            to_win_long_path(&long_drive)
                .to_string_lossy()
                .starts_with(r"\\?\C:\Users\Player\")
        );
        let long_unc = PathBuf::from(format!(r"\\server\share\{}\pack.nrx", "b".repeat(240)));
        assert!(
            to_win_long_path(&long_unc)
                .to_string_lossy()
                .starts_with(r"\\?\UNC\server\share\")
        );
    }
}
