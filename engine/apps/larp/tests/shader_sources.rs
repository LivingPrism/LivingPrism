#[path = "../build_support/shader_sources.rs"]
mod shader_sources;

#[test]
fn missing_replacement_sources_are_an_error() {
    let root = std::env::temp_dir().join(format!(
        "larp-build-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("temporary test directory");
    let missing = root.join("missing-replacement-sources");
    let error = shader_sources::source_files(&missing).unwrap_err();
    let _ = std::fs::remove_dir_all(&root);
    assert!(error.contains("cannot read replacement shader sources"));
    assert!(error.contains(&*missing.to_string_lossy()));
}

#[test]
fn an_error_while_listing_is_an_error() {
    let sources = std::path::Path::new("shaders/replace");
    let entries = vec![
        Ok(sources.join("0123456789abcdef.compute.views")),
        Err(std::io::Error::other("injected read error")),
        Ok(sources.join("fedcba9876543210.pixel.hlsl")),
    ];
    let error = shader_sources::collect_paths(sources, entries.into_iter()).unwrap_err();
    assert!(error.contains("cannot enumerate replacement shader sources"));
    assert!(error.contains("injected read error"));
}

#[test]
fn a_full_listing_keeps_every_path() {
    let sources = std::path::Path::new("shaders/replace");
    let paths = vec![
        sources.join("0123456789abcdef.compute.views"),
        sources.join("fedcba9876543210.pixel.hlsl"),
    ];
    let listed = shader_sources::collect_paths(sources, paths.clone().into_iter().map(Ok)).unwrap();
    assert_eq!(listed, paths);
}

#[test]
fn a_define_is_found_through_quoted_includes_and_nowhere_else() {
    use std::path::{Path, PathBuf};
    let dir = Path::new("shaders/replace");
    let files = [
        (dir.join("counts.hlsli"), "#ifdef LARP_RT_COUNTS\nRWByteAddressBuffer c : register(u252, space1);\n#endif\n"),
        (dir.join("outer.hlsli"), "  #include \"counts.hlsli\"\n"),
        (dir.join("loop.hlsli"), "#include \"loop.hlsli\"\n"),
        (dir.join("plain.hlsli"), "float f;\n"),
    ];
    let reads: std::cell::RefCell<Vec<PathBuf>> = std::cell::RefCell::default();
    let mut read = |path: &Path| {
        reads.borrow_mut().push(path.to_owned());
        files.iter().find(|(p, _)| p == path).map(|(_, text)| (*text).to_owned())
    };
    let needle = "LARP_RT_COUNTS";
    assert!(shader_sources::mentions("#ifdef LARP_RT_COUNTS\n#endif\n", dir, needle, &mut read));
    assert!(shader_sources::mentions("#include \"counts.hlsli\"\nvoid main() {}\n", dir, needle, &mut read));
    // Two levels down.
    assert!(shader_sources::mentions("#include \"outer.hlsli\"\n", dir, needle, &mut read));
    // An include of itself is read once, and a file that does not read holds nothing.
    reads.borrow_mut().clear();
    assert!(!shader_sources::mentions(
        "#include \"loop.hlsli\"\n#include \"missing.hlsli\"\n#include \"plain.hlsli\"\n",
        dir,
        needle,
        &mut read
    ));
    assert_eq!(*reads.borrow(), vec![dir.join("loop.hlsli"), dir.join("missing.hlsli"), dir.join("plain.hlsli")]);
    // A system include (<...>) is not one of ours.
    assert!(!shader_sources::mentions("#include <counts.hlsli>\n", dir, needle, &mut read));
}

#[test]
fn view_heap_layout_is_found_through_transitive_includes_and_ignores_comments() {
    use std::path::Path;
    let dir = Path::new("shaders/replace");
    let files = [
        (
            dir.join("view_heap_layout.hlsli"),
            "#ifndef LARP_VIEW_HEAP_SIZE\n#define LARP_VIEW_HEAP_SIZE 1000000u\n#endif\n",
        ),
        (dir.join("inner.hlsli"), "#include \"view_heap_layout.hlsli\"\n"),
        (dir.join("outer.hlsli"), "#include \"inner.hlsli\"\n"),
    ];
    let mut read = |path: &Path| {
        files.iter().find(|(p, _)| p == path).map(|(_, text)| (*text).to_owned())
    };
    let needle = "LARP_VIEW_HEAP_SIZE";
    assert!(shader_sources::mentions("#include \"view_heap_layout.hlsli\"\n", dir, needle, &mut read));
    assert!(shader_sources::mentions("#include \"inner.hlsli\"\n", dir, needle, &mut read));
    assert!(shader_sources::mentions("#include \"outer.hlsli\"\n", dir, needle, &mut read));
    assert!(!shader_sources::mentions(
        "// mentions \"view_heap_layout.hlsli\" in a comment\nvoid main() {}\n",
        dir,
        needle,
        &mut read
    ));
}

/// CI guard: every non-compute replacement `.hlsl` in `engine/shaders/replace/`
/// that reads `b0` (`space0` user data) must EITHER:
/// 1. Have verified `nvidia-uz/` (and `nvidia-uz/heap-2097152/` when using
///    `LARP_VIEW_HEAP_SIZE`) DXIL builds whose bitcode passes
///    `larp_shader::emit::verify_nvidia_user_zero_dxil` (dynamic `USER_ZERO`
///    indexing with zero constant non-zero `b0` loads), OR
/// 2. Be listed in `larp_gpu::shader_replace::NVIDIA_RETIRED_GRAPHICS` so
///    NVIDIA drivers 566-621 never read stale root-constant rows.
#[test]
fn every_non_compute_b0_replacement_has_verified_user_zero_or_is_nvidia_retired() {
    use std::path::{Path, PathBuf};

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let replace_dir = repo.join("shaders").join("replace");
    let out_dir = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("target"))
        .join("shader-replace");
    let uz_dir = out_dir.join("nvidia-uz");
    let files = shader_sources::source_files(&replace_dir).expect("replacement shader directory");
    let mut read = |path: &Path| std::fs::read_to_string(path).ok();

    let mut checked = 0usize;
    let mut verified_uz = 0usize;
    let mut retired_count = 0usize;
    let mut unguarded = Vec::new();
    for path in files {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".hlsl") else {
            continue;
        };
        let Some((hash, stage)) = stem.split_once('.') else {
            continue;
        };
        if stage == "compute" {
            continue;
        }
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let reads_b0 = shader_sources::mentions(&source, &replace_dir, "register(b0, space0)", &mut read)
            || shader_sources::mentions(&source, &replace_dir, "register(b0)", &mut read);
        if !reads_b0 {
            continue;
        }
        checked += 1;

        let is_retired = larp_gpu::shader_replace::NVIDIA_RETIRED_GRAPHICS
            .iter()
            .any(|&(h, s)| h == hash && s == stage);
        if is_retired {
            retired_count += 1;
            continue;
        }

        let uses_layout =
            shader_sources::mentions(&source, &replace_dir, "LARP_VIEW_HEAP_SIZE", &mut read);
        let variants: Vec<PathBuf> = if uses_layout {
            vec![
                uz_dir.join(format!("{stem}.dxil")),
                uz_dir.join("heap-2097152").join(format!("{stem}.dxil")),
            ]
        } else {
            vec![uz_dir.join(format!("{stem}.dxil"))]
        };

        let mut all_ok = true;
        for dxil_path in &variants {
            let Ok(bytes) = std::fs::read(dxil_path) else {
                unguarded.push(format!("{stem}: missing {}", dxil_path.display()));
                all_ok = false;
                continue;
            };
            match larp_shader::emit::verify_nvidia_user_zero_dxil(&bytes) {
                Ok(r) if r.b0_bound && r.user_zero_loads >= 1 && r.dynamic_b0_loads >= 1 => {}
                Ok(r) => {
                    unguarded.push(format!("{stem} ({}): incomplete USER_ZERO {r:?}", dxil_path.display()));
                    all_ok = false;
                }
                Err(why) => {
                    unguarded.push(format!("{stem} ({}): {why}", dxil_path.display()));
                    all_ok = false;
                }
            }
        }
        if all_ok {
            verified_uz += 1;
        }
    }

    assert!(
        checked >= 24,
        "expected at least 24 non-compute b0 replacements in {}, found {checked}",
        replace_dir.display()
    );
    assert!(
        verified_uz >= 24,
        "expected all 24 unlocked graphics replacements to have verified nvidia-uz USER_ZERO builds, got {verified_uz}"
    );
    assert_eq!(
        verified_uz + retired_count,
        checked,
        "non-compute replacement shader(s) lack verified USER_ZERO nvidia-uz builds and are not in NVIDIA_RETIRED_GRAPHICS: {unguarded:?}"
    );
    assert!(
        unguarded.is_empty(),
        "non-compute replacement shader(s) lack verified USER_ZERO nvidia-uz builds and are not in NVIDIA_RETIRED_GRAPHICS: {unguarded:?}"
    );
}
