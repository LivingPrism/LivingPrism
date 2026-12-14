use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/livingprism.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let rc_path = manifest_dir.join("assets").join("app.rc");
    let ico_path = manifest_dir.join("assets").join("livingprism.ico");
    if !rc_path.is_file() || !ico_path.is_file() {
        panic!("Missing icon resources: {} / {}", rc_path.display(), ico_path.display());
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("livingprism.res");

    let rc_exe = find_rc_exe().expect(
        "Windows SDK rc.exe not found in PATH, WindowsSdkDir, or Windows Kits; required to embed livingprism.ico",
    );

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .unwrap_or_else(|e| panic!("Failed to invoke {}: {e}", rc_exe.display()));

    if !status.success() {
        panic!("rc.exe failed with status {status}");
    }

    println!("cargo:rustc-link-arg-bin=LivingPrism={}", res_path.display());
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let cand = dir.join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    let mut kit_roots: Vec<PathBuf> = Vec::new();
    if let Ok(sdk_dir) = env::var("WindowsSdkDir")
        && !sdk_dir.trim().is_empty()
    {
        kit_roots.push(PathBuf::from(sdk_dir));
    }
    if let Ok(pf86) = env::var("ProgramFiles(x86)")
        && !pf86.trim().is_empty()
    {
        kit_roots.push(PathBuf::from(pf86).join("Windows Kits").join("10"));
    }
    kit_roots.push(PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10"));

    for root in kit_roots {
        if let Some(found) = find_rc_in_kit_bin(&root.join("bin")) {
            return Some(found);
        }
    }

    None
}

fn find_rc_in_kit_bin(kits_bin: &Path) -> Option<PathBuf> {
    if let Ok(entries) = fs::read_dir(kits_bin) {
        let mut versions: Vec<((u32, u32, u32, u32), PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.is_dir() {
                    return None;
                }
                let name = e.file_name();
                let ver = parse_sdk_version(&name.to_string_lossy())?;
                Some((ver, p))
            })
            .collect();
        versions.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, ver_dir) in versions {
            let cand = ver_dir.join("x64").join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    // Flat bin\x64\rc.exe fallback (older Windows 10 SDK layouts).
    let flat = kits_bin.join("x64").join("rc.exe");
    if flat.is_file() {
        return Some(flat);
    }
    None
}

fn parse_sdk_version(s: &str) -> Option<(u32, u32, u32, u32)> {
    let mut parts = s.split('.');
    let a = parts.next()?.parse().ok()?;
    let b = parts.next()?.parse().ok()?;
    let c = parts.next()?.parse().ok()?;
    let d = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((a, b, c, d))
}
