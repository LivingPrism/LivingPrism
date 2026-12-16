//! Real Win32/DXGI/CPUID hardware detection and pure GPU classification.

use std::path::Path;

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, CreateDXGIFactory2, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIDevice,
    IDXGIFactory1, IDXGIFactory6,
};
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::core::{Interface, PCWSTR};

pub const VENDOR_AMD: u32 = 0x1002;
pub const VENDOR_NVIDIA: u32 = 0x10DE;
pub const VENDOR_INTEL: u32 = 0x8086;

/// GPU hardware vendor parsed from PCI VendorId.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVendor {
    Amd,
    Nvidia,
    Intel,
    Other(u32),
}

impl GpuVendor {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Amd => "AMD",
            Self::Nvidia => "NVIDIA",
            Self::Intel => "Intel",
            Self::Other(_) => "Other",
        }
    }
}

/// GPU microarchitecture family used by the Smart Recommender and UI badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuArch {
    Rdna4,
    Rdna35,
    Rdna3,
    Rdna2,
    Rdna1Unsupported,
    AmdLegacyUnsupported,
    Blackwell,
    Ada,
    Ampere,
    Turing,
    NvidiaOlderUnsupported,
    ArcBattlemage,
    ArcAlchemist,
    IntelIntegratedUnsupported,
    Unknown,
}

impl GpuArch {
    pub fn badge_label(self) -> &'static str {
        match self {
            Self::Rdna4 => "RDNA 4",
            Self::Rdna35 => "RDNA 3.5",
            Self::Rdna3 => "RDNA 3",
            Self::Rdna2 => "RDNA 2",
            Self::Rdna1Unsupported => "RDNA 1 (UNSUPPORTED)",
            Self::AmdLegacyUnsupported => "AMD Legacy (UNSUPPORTED)",
            Self::Blackwell => "RTX 50 Blackwell",
            Self::Ada => "RTX 40 Ada",
            Self::Ampere => "RTX 30 Ampere",
            Self::Turing => "RTX 20 Turing",
            Self::NvidiaOlderUnsupported => "Pre-RTX (UNSUPPORTED)",
            Self::ArcBattlemage => "Arc Battlemage",
            Self::ArcAlchemist => "Arc Alchemist",
            Self::IntelIntegratedUnsupported => "Intel iGPU (UNSUPPORTED)",
            Self::Unknown => "Unknown GPU",
        }
    }

    pub fn is_supported(self) -> bool {
        !matches!(
            self,
            Self::Rdna1Unsupported
                | Self::AmdLegacyUnsupported
                | Self::NvidiaOlderUnsupported
                | Self::IntelIntegratedUnsupported
        )
    }

    pub fn is_handheld_apu(self) -> bool {
        matches!(self, Self::Rdna35)
    }

    pub fn supports_native_dlss_rr(self) -> bool {
        matches!(self, Self::Blackwell | Self::Ada | Self::Ampere | Self::Turing)
    }

    pub fn supports_amdnr_rr(self) -> bool {
        matches!(self, Self::Rdna4 | Self::Rdna35 | Self::Rdna3 | Self::Rdna2)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInfo {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub vendor: GpuVendor,
    pub arch: GpuArch,
    pub vram_mb: u64,
    pub shared_mb: u64,
    pub driver_version: String,
}

impl GpuInfo {
    /// True for AMD handheld / laptop UMA integrated APUs (RDNA 3.5 Strix/Krackan,
    /// RDNA 3 Phoenix/Hawk Point 780M/760M/740M, RDNA 2 Rembrandt/Van Gogh 680M/660M)
    /// where desktop-only ACE async compute defaults must stay off.
    pub fn is_amd_uma_apu(&self) -> bool {
        if self.vendor != GpuVendor::Amd {
            return false;
        }
        if self.arch.is_handheld_apu() {
            return true;
        }
        if matches!(
            self.device_id,
            0x15BF | 0x15C8 | 0x1900 | 0x1681 | 0x163F | 0x164D
        ) {
            return true;
        }
        let lower = self.name.to_ascii_lowercase();
        ["780m", "760m", "740m", "680m", "660m"]
            .iter()
            .any(|needle| lower.contains(needle))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuInfo {
    pub brand: String,
    pub logical_cores: usize,
    pub is_x3d: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskInfo {
    pub free_mb: u64,
    pub total_mb: u64,
    pub low_space_warning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemSpecs {
    pub gpu: GpuInfo,
    pub cpu: CpuInfo,
    pub ram_total_mb: u64,
    pub display: DisplayInfo,
    pub disk: DiskInfo,
}

/// Pure, deterministic GPU vendor & architecture classifier.
///
/// Uses both PCI Vendor/Device IDs and adapter marketing name so every SKU
/// (desktop, laptop, handheld APU) classifies cleanly without driver quirks.
pub fn classify_gpu(vendor_id: u32, device_id: u32, name: &str) -> (GpuVendor, GpuArch) {
    let lower = name.to_ascii_lowercase();
    match vendor_id {
        VENDOR_AMD => (GpuVendor::Amd, classify_amd(device_id, &lower)),
        VENDOR_NVIDIA => (GpuVendor::Nvidia, classify_nvidia(device_id, &lower)),
        VENDOR_INTEL => (GpuVendor::Intel, classify_intel(device_id, &lower)),
        other => {
            // Fallback heuristic if vendor_id was missing/zero in synthetic tests.
            if lower.contains("radeon") || lower.contains("amd") {
                (GpuVendor::Amd, classify_amd(device_id, &lower))
            } else if lower.contains("geforce") || lower.contains("nvidia") || lower.contains("rtx")
            {
                (GpuVendor::Nvidia, classify_nvidia(device_id, &lower))
            } else if lower.contains("intel") && lower.contains("arc") {
                (GpuVendor::Intel, classify_intel(device_id, &lower))
            } else {
                (GpuVendor::Other(other), GpuArch::Unknown)
            }
        }
    }
}

fn classify_amd(device_id: u32, lower: &str) -> GpuArch {
    // RDNA 4 (Navi 48 / Navi 44 — RX 9070 XT, RX 9070, RX 9060 XT, W9000/R9000)
    if (0x7550..=0x755F).contains(&device_id)
        || (0x7590..=0x759F).contains(&device_id)
        || contains_any(
            lower,
            &[
                "9070", "9060", "9080", "9090", "rx 90", "rdna 4", "rdna4", "w9000", "r9700",
            ],
        )
    {
        return GpuArch::Rdna4;
    }

    // RDNA 3.5 (Strix Point / Strix Halo / Krackan handhelds & APUs: 890M, 880M, 860M, 8060S, 8050S)
    if matches!(device_id, 0x150E | 0x1586 | 0x1114)
        || contains_any(
            lower,
            &[
                "890m", "880m", "860m", "840m", "8060s", "8050s", "8040s", "rdna 3.5", "strix",
            ],
        )
    {
        return GpuArch::Rdna35;
    }

    // RDNA 3 (Navi 31/32/33 + Phoenix/Hawk Point 780M/760M/740M)
    if (0x7440..=0x748F).contains(&device_id)
        || (0x74A0..=0x74BF).contains(&device_id)
        || matches!(device_id, 0x15BF | 0x15C8 | 0x1900)
        || contains_any(
            lower,
            &[
                "7900", "7800", "7700", "7600", "780m", "760m", "740m", "rx 7", "rdna 3", "rdna3",
                "w7900", "w7800", "w7700", "w7600", "w7500",
            ],
        )
    {
        return GpuArch::Rdna3;
    }

    // RDNA 2 (Navi 21/22/23/24 + Rembrandt 680M/660M + Van Gogh Steam Deck)
    if (0x73A0..=0x73FF).contains(&device_id)
        || matches!(device_id, 0x1681 | 0x163F | 0x164D)
        || contains_any(
            lower,
            &[
                "6950", "6900", "6800", "6750", "6700", "6650", "6600", "6500", "6400", "680m",
                "660m", "rx 6", "rdna 2", "rdna2", "w6800", "w6600",
            ],
        )
    {
        return GpuArch::Rdna2;
    }

    // RDNA 1 (Navi 10/12/14 — RX 5700/5600/5500/5300: lacks DXR 1.1 hardware ray tracing)
    if (0x7310..=0x734F).contains(&device_id)
        || contains_any(
            lower,
            &[
                "5700", "5600", "5500", "5300", "rx 5000", "rdna 1", "rdna1",
            ],
        )
    {
        return GpuArch::Rdna1Unsupported;
    }

    GpuArch::AmdLegacyUnsupported
}

fn classify_nvidia(device_id: u32, lower: &str) -> GpuArch {
    // Reject GTX / pre-RTX cards explicitly before checking device ID ranges (GTX 16xx shares Turing silicon without RT cores).
    if contains_any(lower, &["gtx ", "gt ", "quadro p", "quadro m", "titan x", "titan v"]) {
        return GpuArch::NvidiaOlderUnsupported;
    }

    // Blackwell (RTX 50 series: GB202/203/205/206/207)
    if (0x2B00..=0x2FFF).contains(&device_id)
        || contains_any(
            lower,
            &[
                "rtx 50", "5090", "5080", "5070", "5060", "5050", "blackwell", "rtx pro 6000",
            ],
        )
    {
        return GpuArch::Blackwell;
    }

    // Ada Lovelace (RTX 40 series: AD102/103/104/106/107)
    if (0x2680..=0x28FF).contains(&device_id)
        || contains_any(
            lower,
            &["rtx 40", "4090", "4080", "4070", "4060", "4050", "ada generation"],
        )
    {
        return GpuArch::Ada;
    }

    // Ampere (RTX 30 series: GA102/104/106/107)
    if (0x2200..=0x25FF).contains(&device_id)
        || contains_any(
            lower,
            &["rtx 30", "3090", "3080", "3070", "3060", "3050", "rtx a"],
        )
    {
        return GpuArch::Ampere;
    }

    // Turing (RTX 20 series: TU102/104/106)
    if (0x1E00..=0x1FFF).contains(&device_id)
        || contains_any(lower, &["rtx 20", "2080", "2070", "2060", "titan rtx", "quadro rtx"])
    {
        return GpuArch::Turing;
    }

    GpuArch::NvidiaOlderUnsupported
}

fn classify_intel(device_id: u32, lower: &str) -> GpuArch {
    // Battlemage (Arc B580 / B570 / B770 / B750)
    if (0xE200..=0xE2FF).contains(&device_id)
        || contains_any(lower, &["b580", "b570", "b770", "b750", "battlemage", "arc b"])
    {
        return GpuArch::ArcBattlemage;
    }

    // Alchemist (Arc A770 / A750 / A580 / A380 / A310 / Arc mobile)
    if (0x5690..=0x56C1).contains(&device_id)
        || contains_any(
            lower,
            &[
                "a770", "a750", "a580", "a380", "a310", "a730m", "a550m", "arc a", "arc(tm)",
                "arc graphics",
            ],
        )
    {
        return GpuArch::ArcAlchemist;
    }

    GpuArch::IntelIntegratedUnsupported
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Detect real host hardware using DXGI, CPUID, and Win32 system APIs.
pub fn detect_system_specs(disk_probe_path: &Path) -> SystemSpecs {
    SystemSpecs {
        gpu: detect_primary_gpu(),
        cpu: detect_cpu(),
        ram_total_mb: detect_ram_mb(),
        display: detect_primary_display(),
        disk: detect_disk_space(disk_probe_path),
    }
}

/// Enumerate DXGI adapters preferring `DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE`
/// with fallback to `EnumAdapters1`, skipping software WARP adapters.
pub fn detect_primary_gpu() -> GpuInfo {
    if let Some(info) = enumerate_dxgi_high_perf() {
        return info;
    }
    if let Some(info) = enumerate_dxgi_legacy() {
        return info;
    }
    GpuInfo {
        name: "Unknown DirectX Adapter".to_string(),
        vendor_id: 0,
        device_id: 0,
        vendor: GpuVendor::Other(0),
        arch: GpuArch::Unknown,
        vram_mb: 0,
        shared_mb: 0,
        driver_version: "Unknown".to_string(),
    }
}

fn enumerate_dxgi_high_perf() -> Option<GpuInfo> {
    let factory: IDXGIFactory6 =
        unsafe { CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) }.ok()?;
    let mut index = 0u32;
    let mut fallback_sw: Option<GpuInfo> = None;
    loop {
        let adapter: IDXGIAdapter1 = match unsafe {
            factory.EnumAdapterByGpuPreference(index, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
        } {
            Ok(a) => a,
            Err(_) => break,
        };
        index += 1;
        if let Some((info, is_sw)) = inspect_adapter(&adapter) {
            if !is_sw {
                return Some(info);
            }
            if fallback_sw.is_none() {
                fallback_sw = Some(info);
            }
        }
    }
    fallback_sw
}

fn enumerate_dxgi_legacy() -> Option<GpuInfo> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
    let mut index = 0u32;
    let mut best: Option<GpuInfo> = None;
    loop {
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(index) } {
            Ok(a) => a,
            Err(_) => break,
        };
        index += 1;
        if let Some((info, is_sw)) = inspect_adapter(&adapter) {
            if is_sw {
                continue;
            }
            let replace = match &best {
                None => true,
                Some(prev) => info.vram_mb > prev.vram_mb,
            };
            if replace {
                best = Some(info);
            }
        }
    }
    best
}

fn inspect_adapter(adapter: &IDXGIAdapter1) -> Option<(GpuInfo, bool)> {
    let desc: DXGI_ADAPTER_DESC1 = unsafe { adapter.GetDesc1() }.ok()?;
    let is_software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
    let nul_pos = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..nul_pos])
        .trim()
        .to_string();
    let vendor_id = desc.VendorId;
    let device_id = desc.DeviceId;
    let (vendor, arch) = classify_gpu(vendor_id, device_id, &name);
    let vram_mb = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
    let shared_mb = (desc.SharedSystemMemory as u64) / (1024 * 1024);
    let driver_version = query_adapter_driver_version(adapter).unwrap_or_else(|| "Unknown".into());
    Some((
        GpuInfo {
            name,
            vendor_id,
            device_id,
            vendor,
            arch,
            vram_mb,
            shared_mb,
            driver_version,
        },
        is_software,
    ))
}

fn query_adapter_driver_version(adapter: &IDXGIAdapter1) -> Option<String> {
    let raw: i64 = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }.ok()?;
    let v = raw as u64;
    if v == 0 {
        return None;
    }
    let a = (v >> 48) & 0xFFFF;
    let b = (v >> 32) & 0xFFFF;
    let c = (v >> 16) & 0xFFFF;
    let d = v & 0xFFFF;
    Some(format!("{a}.{b}.{c}.{d}"))
}

/// Detect CPU brand string via x86_64 CPUID leaves `0x8000_0002..=0x8000_0004`.
pub fn detect_cpu() -> CpuInfo {
    let brand = read_cpuid_brand().unwrap_or_else(|| "Unknown x86_64 CPU".to_string());
    let is_x3d = brand.to_ascii_uppercase().contains("X3D");
    let logical_cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    CpuInfo {
        brand,
        logical_cores,
        is_x3d,
    }
}

#[cfg(target_arch = "x86_64")]
fn read_cpuid_brand() -> Option<String> {
    use core::arch::x86_64::__cpuid;
    let max_ext = __cpuid(0x8000_0000).eax;
    if max_ext < 0x8000_0004 {
        return None;
    }
    let mut bytes = [0u8; 48];
    for (idx, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004].iter().enumerate() {
        let res = __cpuid(*leaf);
        let offset = idx * 16;
        bytes[offset..offset + 4].copy_from_slice(&res.eax.to_le_bytes());
        bytes[offset + 4..offset + 8].copy_from_slice(&res.ebx.to_le_bytes());
        bytes[offset + 8..offset + 12].copy_from_slice(&res.ecx.to_le_bytes());
        bytes[offset + 12..offset + 16].copy_from_slice(&res.edx.to_le_bytes());
    }
    let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let raw = String::from_utf8_lossy(&bytes[..nul]);
    // Collapse multiple consecutive spaces often padded by CPU vendors.
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn read_cpuid_brand() -> Option<String> {
    None
}

/// Baseline Windows virtual memory commit floor (`26 GiB`) added to adapter VRAM for the
/// non-blocking pagefile preflight advisory (`26 GiB + adapter_vram`).
pub const COMMIT_PREFLIGHT_BASE_GIB: u64 = 26;
/// Baseline Windows virtual memory commit floor in MiB (`26 * 1024 = 26,624 MiB`).
pub const COMMIT_PREFLIGHT_BASE_MB: u64 = COMMIT_PREFLIGHT_BASE_GIB * 1024;

/// Minimum recommended Windows total commit limit (`ullTotalPageFile`) in MiB:
/// `26 GiB + adapter_vram_mb`.
pub fn recommended_commit_limit_mb(adapter_vram_mb: u64) -> u64 {
    COMMIT_PREFLIGHT_BASE_MB.saturating_add(adapter_vram_mb)
}

/// Non-blocking virtual memory / pagefile advisory emitted when Windows total commit limit
/// (`ullTotalPageFile`) is below `26 GiB + adapter_vram`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagefilePreflightAdvisory {
    pub commit_limit_mb: u64,
    pub recommended_commit_mb: u64,
    pub adapter_vram_mb: u64,
    pub phys_total_mb: u64,
    pub pagefile_mb: u64,
}

impl PagefilePreflightAdvisory {
    /// Full bilingual diagnostic message for `--check` and health summaries.
    pub fn message(&self, is_ar: bool) -> String {
        let cur_gb = self.commit_limit_mb as f64 / 1024.0;
        let need_gb = self.recommended_commit_mb as f64 / 1024.0;
        if is_ar {
            format!(
                "حد الذاكرة الافتراضية في ويندوز ({cur_gb:.1} غيغا) أقل من الموصى به ({need_gb:.1} غيغا = 26 غيغا + VRAM) — أبقِ ملف الصفحة بإدارة النظام تلقائياً لمنع كراش نفاد الذاكرة أثناء اللعب"
            )
        } else {
            format!(
                "Windows virtual memory commit limit ({cur_gb:.1} GB) is below recommended {need_gb:.1} GB (26 GB + VRAM) — keep Windows paging file system-managed to prevent mid-game OOM crashes"
            )
        }
    }

    /// Compact non-blocking bilingual advisory banner sized for the Play-tab Hero strip.
    pub fn short_banner(&self, is_ar: bool) -> String {
        let cur_gb = self.commit_limit_mb as f64 / 1024.0;
        let need_gb = self.recommended_commit_mb as f64 / 1024.0;
        if is_ar {
            format!(
                "الذاكرة الافتراضية ({cur_gb:.1} غيغا < {need_gb:.1} غيغا) — أبقِ ملف الصفحة بإدارة النظام لمنع كراش OOM"
            )
        } else {
            format!(
                "Virtual memory low ({cur_gb:.1} / {need_gb:.1} GB) — keep Windows pagefile system-managed to prevent mid-game OOM"
            )
        }
    }
}

/// Host physical RAM vs Windows commit limit / pagefile snapshot (`GlobalMemoryStatusEx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryCommitInfo {
    pub phys_total_mb: u64,
    pub commit_limit_mb: u64,
    pub pagefile_mb: u64,
    pub low_pagefile_warning: bool,
}

impl MemoryCommitInfo {
    /// Clear bilingual warning banner when physical RAM `<= 16 GiB` and pagefile `< 16 GiB`.
    pub fn warning_banner(&self, is_ar: bool) -> Option<String> {
        if !self.low_pagefile_warning {
            return None;
        }
        let ram_gb = (self.phys_total_mb + 512) / 1024;
        let pf_gb = self.pagefile_mb as f64 / 1024.0;
        Some(if is_ar {
            format!(
                "ملف الصفحة صغير ({pf_gb:.1} غيغا / رام {ram_gb} غيغا) — قد يفشل بناء الشيدرز (STATUS_COMMITMENT_LIMIT)"
            )
        } else {
            format!(
                "Low pagefile ({pf_gb:.1} GB / {ram_gb} GB RAM) — shader compilation may fail (STATUS_COMMITMENT_LIMIT)"
            )
        })
    }

    /// Non-blocking preflight advisory when Windows total commit limit (`ullTotalPageFile`)
    /// is below `26 GiB + adapter_vram_mb`.
    pub fn pagefile_preflight_advisory(
        &self,
        adapter_vram_mb: u64,
    ) -> Option<PagefilePreflightAdvisory> {
        evaluate_pagefile_preflight(self, adapter_vram_mb)
    }

    /// Unified non-blocking bilingual advisory banner preferring the `26 GiB + VRAM`
    /// system-managed pagefile advisory and falling back to [`Self::warning_banner`].
    pub fn advisory_banner(&self, adapter_vram_mb: u64, is_ar: bool) -> Option<String> {
        if let Some(adv) = self.pagefile_preflight_advisory(adapter_vram_mb) {
            return Some(adv.short_banner(is_ar));
        }
        self.warning_banner(is_ar)
    }
}

/// Pure, deterministic non-blocking virtual memory / pagefile preflight check.
/// Returns `Some(PagefilePreflightAdvisory)` when `mem.commit_limit_mb < 26 GiB + adapter_vram_mb`
/// (ignoring zero/failed `GlobalMemoryStatusEx` probes to avoid false positives).
pub fn evaluate_pagefile_preflight(
    mem: &MemoryCommitInfo,
    adapter_vram_mb: u64,
) -> Option<PagefilePreflightAdvisory> {
    if mem.phys_total_mb == 0 || mem.commit_limit_mb == 0 {
        return None;
    }
    let recommended_commit_mb = recommended_commit_limit_mb(adapter_vram_mb);
    if mem.commit_limit_mb < recommended_commit_mb {
        Some(PagefilePreflightAdvisory {
            commit_limit_mb: mem.commit_limit_mb,
            recommended_commit_mb,
            adapter_vram_mb,
            phys_total_mb: mem.phys_total_mb,
            pagefile_mb: mem.pagefile_mb,
        })
    } else {
        None
    }
}

/// Pure, deterministic Windows pagefile preflight evaluator.
/// Flags `low_pagefile_warning = true` when physical RAM `<= 16 GiB` (`16,384 MiB`) and
/// pagefile (`ullTotalPageFile - ullTotalPhys`) `< 16 GiB`.
pub fn evaluate_memory_commit(total_phys_bytes: u64, total_pagefile_bytes: u64) -> MemoryCommitInfo {
    const SIXTEEN_GIB_MB: u64 = 16 * 1024;
    let phys_total_mb = total_phys_bytes / (1024 * 1024);
    let commit_limit_mb = total_pagefile_bytes / (1024 * 1024);
    let pagefile_mb = total_pagefile_bytes.saturating_sub(total_phys_bytes) / (1024 * 1024);
    let low_pagefile_warning =
        phys_total_mb > 0 && phys_total_mb <= SIXTEEN_GIB_MB && pagefile_mb < SIXTEEN_GIB_MB;
    MemoryCommitInfo {
        phys_total_mb,
        commit_limit_mb,
        pagefile_mb,
        low_pagefile_warning,
    }
}

/// Query physical memory and Windows commit limit (`GlobalMemoryStatusEx`).
pub fn detect_memory_commit_info() -> MemoryCommitInfo {
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
        evaluate_memory_commit(status.ullTotalPhys, status.ullTotalPageFile)
    } else {
        MemoryCommitInfo::default()
    }
}

/// Query total physical memory in MiB via `GlobalMemoryStatusEx`.
pub fn detect_ram_mb() -> u64 {
    detect_memory_commit_info().phys_total_mb
}

/// Query primary display current mode (resolution + refresh rate Hz).
pub fn detect_primary_display() -> DisplayInfo {
    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm) }
        .as_bool();
    if ok && dm.dmPelsWidth > 0 && dm.dmPelsHeight > 0 {
        DisplayInfo {
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            refresh_hz: dm.dmDisplayFrequency.max(60),
        }
    } else {
        DisplayInfo {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
        }
    }
}

/// Query free and total disk space in MiB on the volume holding `probe_path`.
/// Flags `low_space_warning = true` when free space is below 10 GiB (DirectStorage requirement).
pub fn detect_disk_space(probe_path: &Path) -> DiskInfo {
    let target = existing_ancestor(probe_path)
        .unwrap_or_else(|| Path::new(".").to_path_buf());
    let wide: Vec<u16> = target
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail = 0u64;
    let mut total_bytes = 0u64;
    let mut total_free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_avail),
            Some(&mut total_bytes),
            Some(&mut total_free),
        )
    }
    .is_ok();
    if ok {
        let free_mb = free_avail / (1024 * 1024);
        let total_mb = total_bytes / (1024 * 1024);
        DiskInfo {
            free_mb,
            total_mb,
            low_space_warning: free_mb < 10 * 1024,
        }
    } else {
        DiskInfo {
            free_mb: 0,
            total_mb: 0,
            low_space_warning: true,
        }
    }
}

fn existing_ancestor(path: &Path) -> Option<std::path::PathBuf> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if p.exists() {
            return Some(p.to_path_buf());
        }
        cur = p.parent();
    }
    None
}
