//! Official AMDNR compatibility detection and safe 3-way Ray Reconstruction mode switcher.
//!
//! Clean-Room GPLv3 hygiene: zero proprietary binaries are bundled; users install
//! AMDNR from the official GitHub Releases page.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{
    ConfigError, WorkspacePaths, atomic_write_bytes, backup_configs, patch_ini_text,
    read_config_text, read_config_text_or_empty_if_missing, read_ini_value,
    resolve_settings_ini_path,
};
use crate::uninstall::is_reparse_point;

pub const AMDNR_OFFICIAL_URL: &str = "https://github.com/3zwr1/AMDNR/releases";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmdnrMode {
    /// Standard native FSR upscaling + Mochi Neural Rendering (`upscaler = fsr`, `ray_reconstruction = off`).
    StandardFsrMochi,
    /// Native AMD FSR-RR 1.2.1 denoiser through AMDNR (`upscaler = dlss`, `ray_reconstruction = on`, `Dxgi = false`).
    FsrRayRegen,
    /// NeuralHub Dani-RR 0.9.0 through AMDNR (`ForceDlssRr = true`, `NeuralHubEnabled = true`, `Dxgi = false`).
    DaniRr,
}

impl AmdnrMode {
    pub fn label_en(self) -> &'static str {
        match self {
            Self::StandardFsrMochi => "FSR + Mochi",
            Self::FsrRayRegen => "FSR-RR 1.2.1",
            Self::DaniRr => "Dani-RR 0.9",
        }
    }

    pub fn sub_en(self) -> &'static str {
        match self {
            Self::StandardFsrMochi => "Standard",
            Self::FsrRayRegen => "Native AMD",
            Self::DaniRr => "NeuralHub",
        }
    }

    pub fn label_ar(self) -> &'static str {
        match self {
            Self::StandardFsrMochi => "FSR + Mochi",
            Self::FsrRayRegen => "FSR-RR 1.2.1",
            Self::DaniRr => "Dani-RR 0.9",
        }
    }

    pub fn sub_ar(self) -> &'static str {
        match self {
            Self::StandardFsrMochi => "قياسي",
            Self::FsrRayRegen => "أصلي AMD",
            Self::DaniRr => "نيورال هب",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmdnrStatus {
    pub has_d3d12_proxy: bool,
    pub has_optiscaler_ini: bool,
    pub has_fsr_rr: bool,
    pub has_mochi_nr: bool,
    pub has_mochi_dll_only: bool,
    pub has_dani_rr: bool,
    pub has_dani_partial: bool,
    pub dxgi_spoofing_safe: bool,
    pub current_mode: AmdnrMode,
}

impl AmdnrStatus {
    pub fn is_installed(&self) -> bool {
        self.has_d3d12_proxy && self.has_optiscaler_ini
    }

    pub fn has_any_rr_backend(&self) -> bool {
        self.has_fsr_rr || self.has_dani_rr
    }

    pub fn has_incomplete_components(&self) -> bool {
        self.has_mochi_dll_only || self.has_dani_partial
    }

    /// Bilingual summary of installed/incomplete AMDNR components (`FSR-RR`, `Mochi`, `Dani-RR`).
    pub fn summary_badge(&self, is_ar: bool) -> Option<String> {
        let mut parts: Vec<&'static str> = Vec::new();
        if self.has_fsr_rr {
            parts.push("FSR-RR 1.2.1");
        }
        if self.has_mochi_nr {
            parts.push(if is_ar { "Mochi (مكتمل)" } else { "Mochi (Complete)" });
        } else if self.has_mochi_dll_only {
            parts.push(if is_ar {
                "Mochi ناقص (مفقود \u{2066}dlssnr-amd\\\u{200E}\u{2069})"
            } else {
                "Mochi missing dlssnr-amd\\"
            });
        }
        if self.has_dani_rr {
            parts.push("Dani-RR 0.9");
        } else if self.has_dani_partial {
            parts.push(if is_ar {
                "Dani-RR ناقص"
            } else {
                "Dani-RR incomplete"
            });
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" · "))
        }
    }

    /// Concise actionable bilingual warning when Mochi or Dani-RR is partially installed.
    pub fn incomplete_warning(&self, is_ar: bool) -> Option<&'static str> {
        if self.has_mochi_dll_only {
            Some(if is_ar {
                "ملفات Mochi ناقصة — أعد استيراد مجلد AMDNR الكامل (مجلد \u{2066}dlssnr-amd\\\u{200E}\u{2069} مفقود)."
            } else {
                "Mochi files incomplete — re-import full AMDNR folder (missing dlssnr-amd\\)."
            })
        } else if self.has_dani_partial {
            Some(if is_ar {
                "ملفات Dani-RR 0.9 ناقصة — أعد استيراد مجلد AMDNR الكامل (ينقص \u{2066}neuralhub_host.dll\u{2069} أو \u{2066}nvngx_dlssd.dll\u{2069})."
            } else {
                "Dani-RR 0.9 files incomplete — re-import full AMDNR folder (missing neuralhub_host.dll or nvngx_dlssd.dll)."
            })
        } else {
            None
        }
    }
}

fn is_real_nonempty_file(path: &Path) -> bool {
    !is_reparse_point(path) && fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn is_real_dir(path: &Path) -> bool {
    !is_reparse_point(path) && fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn is_mochi_payload_file_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.ends_with(".bin")
        || low.ends_with(".spv")
        || low.ends_with(".nra")
        || low.ends_with(".nrp")
        || low.ends_with(".delta")
        || low.ends_with(".iu4")
}

/// Bounded recursive walk across non-reparse `dlssnr-amd\` subdirectories for real Mochi payload
/// files (`.spv`, `.nra`, `.nrp`, `.bin`, `.delta`, `.iu4`).
fn walk_mochi_payload_dir(dir: &Path, depth: usize, visited: &mut usize) -> bool {
    const MAX_DEPTH: usize = 5;
    const MAX_VISITS: usize = 4096;
    if depth > MAX_DEPTH || *visited >= MAX_VISITS || !is_real_dir(dir) {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    let mut subdirs: Vec<PathBuf> = Vec::new();
    for entry in rd.flatten() {
        *visited += 1;
        if *visited > MAX_VISITS {
            return false;
        }
        let path = entry.path();
        if is_reparse_point(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_file() && meta.len() > 0 {
            if is_mochi_payload_file_name(&entry.file_name().to_string_lossy()) {
                return true;
            }
        } else if meta.is_dir() && depth < MAX_DEPTH {
            subdirs.push(path);
        }
    }
    for sub in subdirs {
        if *visited >= MAX_VISITS {
            return false;
        }
        if walk_mochi_payload_dir(&sub, depth + 1, visited) {
            return true;
        }
    }
    false
}

/// Returns `true` ONLY when `dlssnr-amd\` contains real non-empty Mochi payload files
/// (`.bin`, `.spv`, `.nra`, `.nrp`, `.delta`, `.iu4`), checking direct files first (`< 0.1 ms`
/// fast path) and then walking all non-reparse subdirectories boundedly (`depth <= 5`, `<= 4096`
/// entries). Returns `false` for empty directories, reparse points, or non-payload `.txt`/`.log`/`.tmp`.
pub fn dir_has_mochi_payload(dlssnr_dir: &Path) -> bool {
    if !is_real_dir(dlssnr_dir) {
        return false;
    }
    let mut visited = 0usize;
    walk_mochi_payload_dir(dlssnr_dir, 0, &mut visited)
}

/// Bounded shallow check for partial NeuralHub payload files (ignoring runtime `.log`/`.tmp` noise).
fn dir_has_partial_neuralhub_payload(dir: &Path, depth: usize) -> bool {
    if depth > 2 || !is_real_dir(dir) {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if is_reparse_point(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let low = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if meta.is_file() && meta.len() > 0 {
            if low.ends_with(".dll") || low.ends_with(".ini") || low.ends_with(".json") {
                return true;
            }
        } else if meta.is_dir()
            && low != "cache"
            && dir_has_partial_neuralhub_payload(&path, depth + 1)
        {
            return true;
        }
    }
    false
}

/// Strictly read-only inspection of installed AMDNR components and active mode
/// across either Portable (`bin\`) or Managed (`runtime\`) layouts.
pub fn inspect_amdnr(root: &Path) -> AmdnrStatus {
    let ws = WorkspacePaths::from_root(root);
    let rt = ws.runtime_dir;
    if is_reparse_point(&ws.root) || is_reparse_point(&rt) {
        return AmdnrStatus {
            has_d3d12_proxy: false,
            has_optiscaler_ini: false,
            has_fsr_rr: false,
            has_mochi_nr: false,
            has_mochi_dll_only: false,
            has_dani_rr: false,
            has_dani_partial: false,
            dxgi_spoofing_safe: true,
            current_mode: AmdnrMode::StandardFsrMochi,
        };
    }

    let has_d3d12_proxy = is_real_nonempty_file(&rt.join("d3d12.dll"));
    let opti_path = rt.join("OptiScaler.ini");
    let has_optiscaler_ini = is_real_nonempty_file(&opti_path);

    let opti_dir = rt.join("OptiScaler");
    let has_fsr_rr = is_real_dir(&opti_dir)
        && is_real_nonempty_file(&opti_dir.join("amd_fidelityfx_denoiser_dx12.dll"));

    // Mochi NR requires BOTH `MochizukiNrRuntime.dll` AND real `dlssnr-amd\` payload files.
    let has_mochi_dll = is_real_nonempty_file(&rt.join("MochizukiNrRuntime.dll"));
    let has_mochi_payload = dir_has_mochi_payload(&rt.join("dlssnr-amd"));
    let has_mochi_nr = has_mochi_dll && has_mochi_payload;
    let has_mochi_dll_only = has_mochi_dll && !has_mochi_payload;

    // NeuralHub Dani-RR 0.9.0 requires BOTH `neuralhub_host.dll` AND `data\nvngx_dlssd.dll`.
    let nh_dir = rt.join("AMDNR-NeuralHub-090");
    let nh_dir_ok = is_real_dir(&nh_dir);
    let has_nh_host = nh_dir_ok && is_real_nonempty_file(&nh_dir.join("neuralhub_host.dll"));
    let nh_data_dir = nh_dir.join("data");
    let has_nh_dlssd = nh_dir_ok
        && is_real_dir(&nh_data_dir)
        && is_real_nonempty_file(&nh_data_dir.join("nvngx_dlssd.dll"));
    let has_dani_rr = has_nh_host && has_nh_dlssd;
    let has_dani_partial = !has_dani_rr
        && (has_nh_host
            || has_nh_dlssd
            || (nh_dir_ok && dir_has_partial_neuralhub_payload(&nh_dir, 0)));

    let opti_text = if has_optiscaler_ini {
        read_config_text_or_empty_if_missing(&opti_path).unwrap_or_default()
    } else {
        String::new()
    };
    let settings_path = resolve_settings_ini_path(root);
    let settings_text = read_config_text_or_empty_if_missing(&settings_path).unwrap_or_default();

    let dxgi_val = read_ini_value(&opti_text, "Spoofing", "Dxgi");
    let dxgi_spoofing_safe = !dxgi_val
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");

    let current_mode = infer_amdnr_mode(&settings_text, &opti_text);

    AmdnrStatus {
        has_d3d12_proxy,
        has_optiscaler_ini,
        has_fsr_rr,
        has_mochi_nr,
        has_mochi_dll_only,
        has_dani_rr,
        has_dani_partial,
        dxgi_spoofing_safe,
        current_mode,
    }
}

pub fn infer_amdnr_mode(settings_text: &str, opti_text: &str) -> AmdnrMode {
    let upscaler = read_ini_value(settings_text, "picture", "upscaler")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let rr = read_ini_value(settings_text, "picture", "ray_reconstruction")
        .unwrap_or_default()
        .to_ascii_lowercase();

    if upscaler == "dlss" && (rr == "on" || rr == "true" || rr == "1") {
        let force_dlss_rr = read_ini_value(opti_text, "DLSSD", "ForceDlssRr")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let neural_hub = read_ini_value(opti_text, "DLSS", "NeuralHubEnabled")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if (force_dlss_rr == "true" || force_dlss_rr == "1")
            && (neural_hub == "true" || neural_hub == "1")
        {
            AmdnrMode::DaniRr
        } else {
            AmdnrMode::FsrRayRegen
        }
    } else {
        AmdnrMode::StandardFsrMochi
    }
}

pub type IniPatch = (&'static str, &'static str, &'static str);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmdnrPatchPlan {
    pub settings_ini: Vec<IniPatch>,
    pub optiscaler_ini: Vec<IniPatch>,
}

/// Pure patch plan returning `settings.ini` and `OptiScaler.ini` edits.
/// ALWAYS enforces `[Spoofing] Dxgi = false` on every mode.
pub fn patch_plan_for_mode(mode: AmdnrMode) -> AmdnrPatchPlan {
    match mode {
        AmdnrMode::StandardFsrMochi => AmdnrPatchPlan {
            settings_ini: vec![
                ("picture", "upscaler", "fsr"),
                ("picture", "ray_reconstruction", "off"),
            ],
            optiscaler_ini: vec![("Spoofing", "Dxgi", "false")],
        },
        AmdnrMode::FsrRayRegen => AmdnrPatchPlan {
            settings_ini: vec![
                ("picture", "upscaler", "dlss"),
                ("picture", "ray_reconstruction", "on"),
            ],
            optiscaler_ini: vec![
                ("Upscalers", "Dx12Upscaler", "ffx"),
                ("FSR-RR", "RrBackend", "auto"),
                ("DLSSD", "ForceDlssRr", "auto"),
                ("DLSS", "NeuralHubEnabled", "auto"),
                ("Spoofing", "Dxgi", "false"),
            ],
        },
        AmdnrMode::DaniRr => AmdnrPatchPlan {
            settings_ini: vec![
                ("picture", "upscaler", "dlss"),
                ("picture", "ray_reconstruction", "on"),
            ],
            optiscaler_ini: vec![
                ("Upscalers", "Dx12Upscaler", "ffx"),
                ("FSR-RR", "RrBackend", "auto"),
                ("DLSSD", "ForceDlssRr", "true"),
                ("DLSS", "NeuralHubEnabled", "true"),
                ("Spoofing", "Dxgi", "false"),
            ],
        },
    }
}

/// Safely apply an AMDNR mode with automatic backup first and `[Spoofing] Dxgi = false` enforced.
pub fn apply_amdnr_mode(root: &Path, mode: AmdnrMode) -> Result<PathBuf, ConfigError> {
    let ws = WorkspacePaths::from_root(root);
    let opti_path = ws.optiscaler_ini();
    if !opti_path.is_file() {
        return Err(ConfigError::NotInstalled("AMDNR (OptiScaler.ini)"));
    }

    // Fail closed BEFORE mutating or backing up if either config has unreadable/non-UTF-8 bytes.
    let opti_original = read_config_text(&opti_path)?;
    let settings_path = resolve_settings_ini_path(root);
    let settings_original = read_config_text_or_empty_if_missing(&settings_path)?;

    let backup_dir = backup_configs(root)?;
    let plan = patch_plan_for_mode(mode);

    let opti_patched = patch_ini_text(&opti_original, &plan.optiscaler_ini);
    atomic_write_bytes(&opti_path, opti_patched.as_bytes())?;

    let settings_patched = patch_ini_text(&settings_original, &plan.settings_ini);
    atomic_write_bytes(&settings_path, settings_patched.as_bytes())?;

    Ok(backup_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(tag: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir()
                .join("livingprism_amdnr_ut")
                .join(format!("{tag}_{}_{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn write(&self, rel: &str, data: &[u8]) {
            let full = self.0.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(full, data).unwrap();
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn mochi_dll_without_dlssnr_amd_reports_incomplete() {
        let dir = TempDirGuard::new("mochi_dll_only");
        dir.write(r"bin\d3d12.dll", b"proxy");
        dir.write(r"bin\OptiScaler.ini", b"[Spoofing]\r\nDxgi = false\r\n");
        dir.write(r"bin\MochizukiNrRuntime.dll", b"mochi_dll");

        let st = inspect_amdnr(&dir.0);
        assert!(st.is_installed());
        assert!(!st.has_mochi_nr);
        assert!(st.has_mochi_dll_only);
        assert!(st.has_incomplete_components());
        assert!(st.incomplete_warning(false).unwrap().contains("dlssnr-amd"));
        assert!(st.incomplete_warning(true).unwrap().contains("dlssnr-amd"));
        assert!(st.summary_badge(false).unwrap().contains("missing dlssnr-amd"));

        // Empty `dlssnr-amd\` or non-payload text file alone must still report incomplete.
        fs::create_dir_all(dir.0.join(r"bin\dlssnr-amd")).unwrap();
        dir.write(r"bin\dlssnr-amd\README.txt", b"not weights");
        let st2 = inspect_amdnr(&dir.0);
        assert!(!st2.has_mochi_nr);
        assert!(st2.has_mochi_dll_only);

        // Adding a real `.bin` weight file completes Mochi detection.
        dir.write(r"bin\dlssnr-amd\CC_SILVER_AARDWOLD.bin", b"WEIGHTS");
        let st3 = inspect_amdnr(&dir.0);
        assert!(st3.has_mochi_nr);
        assert!(!st3.has_mochi_dll_only);
        assert!(!st3.has_incomplete_components());
        assert!(st3.summary_badge(false).unwrap().contains("Mochi (Complete)"));
        assert!(st3.summary_badge(true).unwrap().contains("Mochi (مكتمل)"));
    }

    #[test]
    fn mochi_shaders_or_aco_payloads_complete_detection() {
        let dir_spv = TempDirGuard::new("mochi_spv");
        dir_spv.write(r"bin\MochizukiNrRuntime.dll", b"mochi_dll");
        dir_spv.write(r"bin\dlssnr-amd\shaders\wilsjo2\wilsjo2_os.spv", b"SPV");
        let st_spv = inspect_amdnr(&dir_spv.0);
        assert!(st_spv.has_mochi_nr);
        assert!(!st_spv.has_mochi_dll_only);

        let dir_aco = TempDirGuard::new("mochi_aco");
        dir_aco.write(r"bin\MochizukiNrRuntime.dll", b"mochi_dll");
        dir_aco.write(r"bin\dlssnr-amd\aco\rdna3\d3d12_outer.nra", b"NRA");
        let st_aco = inspect_amdnr(&dir_aco.0);
        assert!(st_aco.has_mochi_nr);
        assert!(!st_aco.has_mochi_dll_only);

        // Mochi 0.1.0 & AMDNR 0.3.5.8.30 layouts: `.nrp`, `.delta`, `.iu4`, optimized subdir shaders
        let dir_nrp = TempDirGuard::new("mochi_010_nrp");
        dir_nrp.write(r"bin\MochizukiNrRuntime.dll", b"mochi_dll");
        dir_nrp.write(r"bin\dlssnr-amd\aco\int4\records\r0.nrp", b"NRP_PAYLOAD");
        let st_nrp = inspect_amdnr(&dir_nrp.0);
        assert!(st_nrp.has_mochi_nr);
        assert!(!st_nrp.has_mochi_dll_only);

        let dir_delta = TempDirGuard::new("mochi_010_delta");
        dir_delta.write(r"bin\MochizukiNrRuntime.dll", b"mochi_dll");
        dir_delta.write(
            r"bin\dlssnr-amd\CC_SILVER_AARDWOLD_OPTIMIZED\weights.delta",
            b"DELTA",
        );
        let st_delta = inspect_amdnr(&dir_delta.0);
        assert!(st_delta.has_mochi_nr);
        assert!(!st_delta.has_mochi_dll_only);

        let dir_opt_spv = TempDirGuard::new("mochi_010_opt_spv");
        dir_opt_spv.write(r"bin\MochizukiNrRuntime.dll", b"mochi_dll");
        dir_opt_spv.write(
            r"bin\dlssnr-amd\CC_SILVER_AARDWOLD_OPTIMIZED\shaders\g_attn.spv",
            b"SPV",
        );
        let st_opt_spv = inspect_amdnr(&dir_opt_spv.0);
        assert!(st_opt_spv.has_mochi_nr);
        assert!(!st_opt_spv.has_mochi_dll_only);

        let dir_iu4 = TempDirGuard::new("mochi_010_iu4");
        dir_iu4.write(r"bin\MochizukiNrRuntime.dll", b"mochi_dll");
        dir_iu4.write(r"bin\dlssnr-amd\rdna2\model.iu4", b"IU4");
        let st_iu4 = inspect_amdnr(&dir_iu4.0);
        assert!(st_iu4.has_mochi_nr);
        assert!(!st_iu4.has_mochi_dll_only);

        // Non-payload `.log` / `.tmp` / `README.txt` inside nested dirs must still fail completeness!
        let dir_noise = TempDirGuard::new("mochi_noise_only");
        dir_noise.write(r"bin\MochizukiNrRuntime.dll", b"mochi_dll");
        dir_noise.write(r"bin\dlssnr-amd\CC_SILVER_AARDWOLD_OPTIMIZED\README.txt", b"TXT");
        dir_noise.write(r"bin\dlssnr-amd\aco\debug.log", b"LOG");
        dir_noise.write(r"bin\dlssnr-amd\temp.tmp", b"TMP");
        let st_noise = inspect_amdnr(&dir_noise.0);
        assert!(!st_noise.has_mochi_nr);
        assert!(st_noise.has_mochi_dll_only);
    }

    #[test]
    fn dani_rr_requires_both_neuralhub_host_and_dlssd() {
        let dir = TempDirGuard::new("dani_partial");
        dir.write(r"bin\d3d12.dll", b"proxy");
        dir.write(r"bin\OptiScaler.ini", b"[Spoofing]\r\nDxgi = false\r\n");
        // Missing neuralhub_host.dll (old broken importer behavior)
        dir.write(r"bin\AMDNR-NeuralHub-090\data\nvngx_dlssd.dll", b"dlssd");

        let st = inspect_amdnr(&dir.0);
        assert!(!st.has_dani_rr);
        assert!(st.has_dani_partial);
        assert!(st.has_incomplete_components());
        assert!(st.incomplete_warning(false).unwrap().contains("neuralhub_host.dll"));

        // Host only without data\nvngx_dlssd.dll
        let dir2 = TempDirGuard::new("dani_host_only");
        dir2.write(r"bin\AMDNR-NeuralHub-090\neuralhub_host.dll", b"host");
        let st2 = inspect_amdnr(&dir2.0);
        assert!(!st2.has_dani_rr);
        assert!(st2.has_dani_partial);

        // Adding neuralhub_host.dll completes Dani-RR 0.9.0
        dir.write(r"bin\AMDNR-NeuralHub-090\neuralhub_host.dll", b"host");
        let st3 = inspect_amdnr(&dir.0);
        assert!(st3.has_dani_rr);
        assert!(!st3.has_dani_partial);
        assert!(!st3.has_incomplete_components());
    }
}
