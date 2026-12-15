//! Static hygiene and DXIL validation checks on `shaders/replace/`:
//! - No replacement shader or include may use `[noinline]` (Golden Rule).
//! - Structured Wave 1 replacements (`191ecaed66eea3b1.compute.hlsl`,
//!   `7c649c422f6208e4.pixel.hlsl`, `456f02b52910aabc.pixel.hlsl`) use
//!   `view_heap_layout.hlsli` with no hardcoded 1M view-heap sentinels, and both
//!   their 1M and 2M (`heap-2097152`) DXILs validate cleanly with `dxil.dll`.
//! - Consolidated RayQuery shaders declare zero `static RayQuery<` globals and
//!   validate cleanly across both heap layouts.

use std::path::{Path, PathBuf};

fn shader_replace_out_dir(repo: &Path) -> PathBuf {
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("shader-replace"))
        .filter(|d| d.is_dir())
    {
        return dir;
    }
    repo.join("target").join("shader-replace")
}

#[test]
fn replacement_shaders_never_use_noinline_and_wave1_structured_use_view_heap_layout() {
    let replace_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("shaders")
        .join("replace");
    assert!(
        replace_dir.is_dir(),
        "expected replacement shader dir at {}",
        replace_dir.display()
    );

    for structured in [
        "191ecaed66eea3b1.compute.hlsl",
        "456f02b52910aabc.pixel.hlsl",
        "7c649c422f6208e4.pixel.hlsl",
    ] {
        let path = replace_dir.join(structured);
        assert!(path.is_file(), "expected structured replacement {}", path.display());
        let text = std::fs::read_to_string(&path).expect("read structured shader");
        assert!(
            text.contains("#include \"view_heap_layout.hlsli\""),
            "{structured} must include view_heap_layout.hlsli for 1M + 2M dual-heap support"
        );
        for sentinel in ["999999u", "606783u"] {
            assert!(
                !text.contains(sentinel),
                "{structured} must not hardcode 1M heap sentinel {sentinel}"
            );
        }
    }

    let mut checked = 0usize;
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&replace_dir).expect("read shaders/replace") {
        let path = entry.expect("dir entry").path();
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !matches!(ext, "hlsl" | "hlsli" | "h") {
            continue;
        }
        checked += 1;
        let text = std::fs::read_to_string(&path).expect("read shader file");
        for (idx, line) in text.lines().enumerate() {
            if line.to_ascii_lowercase().contains("[noinline]") {
                offenders.push(format!("{}:{}", path.display(), idx + 1));
            }
        }
    }
    assert!(checked > 0, "expected at least one replacement shader file");
    assert!(
        offenders.is_empty(),
        "[noinline] is forbidden in shaders/replace/: {offenders:?}"
    );
}

#[test]
fn wave1_rebuilt_replacement_dxils_validate_with_dxil_dll() {
    use larp_shader::dxbc::{Container, FourCC};
    use larp_shader::emit::validator::Validator;

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let out_dir = shader_replace_out_dir(&repo);
    if !out_dir.is_dir() {
        return;
    }
    let Ok(mut validator) = Validator::load(Validator::default_path().as_deref()) else {
        return;
    };
    let hashes = [
        "191ecaed66eea3b1.compute.dxil",
        "456f02b52910aabc.pixel.dxil",
        "7c649c422f6208e4.pixel.dxil",
        "32ed072b9f845048.compute.dxil",
        "6871d6e4b3ac9a10.compute.dxil",
        "926c46bab3b86bd6.compute.dxil",
        "a10179ab7eda0dc3.compute.dxil",
        "c4183d3cbee28e8e.compute.dxil",
        "b96880482a17f632.compute.dxil",
        "07fb4c723c4241ed.compute.dxil",
    ];
    let mut validated = 0usize;
    for sub in ["", "heap-2097152"] {
        let dir = if sub.is_empty() {
            out_dir.clone()
        } else {
            out_dir.join(sub)
        };
        for file in hashes {
            let path = dir.join(file);
            assert!(path.is_file(), "missing rebuilt DXIL {}", path.display());
            let mut bytes = std::fs::read(&path).expect("read rebuilt DXIL");
            let parsed = Container::parse(&bytes)
                .unwrap_or_else(|e| panic!("invalid DXBC container {}: {e}", path.display()));
            assert!(
                parsed.part(FourCC::DXIL).is_some(),
                "missing DXIL part in {}",
                path.display()
            );
            assert!(
                parsed.part(FourCC::RTS0).is_none(),
                "replacement {} must not embed a root signature (RTS0)",
                path.display()
            );
            validator
                .validate(&mut bytes)
                .unwrap_or_else(|e| panic!("dxil.dll validation failed for {}: {e}", path.display()));
            validated += 1;
        }
    }
    assert_eq!(validated, hashes.len() * 2);
}

#[test]
fn consolidated_rayquery_shaders_have_no_static_globals_and_validate_with_dxil_dll() {
    use larp_shader::dxbc::{Container, FourCC};
    use larp_shader::emit::validator::Validator;

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let src_dir = repo.join("shaders").join("replace");
    let out_dir = shader_replace_out_dir(&repo);
    let expected = [
        ("3592426e3e9142d8.compute", 1usize),
        ("b58eb3ca6ee46427.compute", 1usize),
        ("306e8053bb5c7b83.compute", 2usize),
        ("f22a76fcb967ee59.compute", 2usize),
        ("36f04a4ed0ad1d9b.compute", 2usize),
        ("a74a0746279f960d.compute", 1usize),
        ("aeb93e0888250bd3.compute", 1usize),
        ("be59cd593738e557.compute", 1usize),
    ];

    for (stem, want_locals) in expected {
        let src_path = src_dir.join(format!("{stem}.hlsl"));
        let text = std::fs::read_to_string(&src_path).expect("read consolidated HLSL");
        let mut static_rqs = 0usize;
        let mut local_rqs = 0usize;
        for line in text.lines() {
            let code = line.split("//").next().unwrap_or("");
            if code.contains("static RayQuery<") {
                static_rqs += 1;
            } else if code.contains("RayQuery<") {
                local_rqs += 1;
            }
        }
        assert_eq!(
            static_rqs, 0,
            "{stem}.hlsl must not declare static RayQuery globals (RDNA 4 post-reset scratch fault)"
        );
        assert_eq!(
            local_rqs, want_locals,
            "{stem}.hlsl expected {want_locals} local RayQuery decl(s), found {local_rqs}"
        );
    }

    if !out_dir.is_dir() {
        return;
    }
    let Ok(mut validator) = Validator::load(Validator::default_path().as_deref()) else {
        return;
    };
    let mut validated = 0usize;
    for sub in ["", "heap-2097152"] {
        let dir = if sub.is_empty() {
            out_dir.clone()
        } else {
            out_dir.join(sub)
        };
        for (stem, _) in expected {
            let path = dir.join(format!("{stem}.dxil"));
            assert!(path.is_file(), "missing consolidated DXIL {}", path.display());
            let mut bytes = std::fs::read(&path).expect("read consolidated DXIL");
            let parsed = Container::parse(&bytes)
                .unwrap_or_else(|e| panic!("invalid DXBC container {}: {e}", path.display()));
            assert!(
                parsed.part(FourCC::DXIL).is_some(),
                "missing DXIL part in {}",
                path.display()
            );
            assert!(
                parsed.part(FourCC::RTS0).is_none(),
                "replacement {} must not embed a root signature (RTS0)",
                path.display()
            );
            validator
                .validate(&mut bytes)
                .unwrap_or_else(|e| panic!("dxil.dll validation failed for {}: {e}", path.display()));
            validated += 1;
        }
    }
    assert_eq!(validated, 16);
}

#[test]
fn nvidia_user_zero_graphics_dxils_validate_and_use_dynamic_b0_indexing() {
    use larp_shader::dxbc::{Container, FourCC};
    use larp_shader::emit::validator::Validator;
    use larp_shader::emit::verify_nvidia_user_zero_dxil;

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let src_dir = repo.join("shaders").join("replace");
    let out_dir = shader_replace_out_dir(&repo);
    if !out_dir.is_dir() {
        return;
    }

    let mut graphics_stems: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(&src_dir).expect("read shaders/replace") {
        let path = entry.expect("dir entry").path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".hlsl") else {
            continue;
        };
        if !stem.ends_with(".compute") {
            graphics_stems.push(stem.to_owned());
        }
    }
    graphics_stems.sort();
    assert!(
        graphics_stems.len() >= 24,
        "expected at least 24 graphics replacement shaders, found {}",
        graphics_stems.len()
    );

    let uz_dir = out_dir.join("nvidia-uz");
    assert!(
        uz_dir.is_dir(),
        "missing {} directory alongside compiled shader replacements",
        uz_dir.display()
    );
    let mut validator = Validator::load(Validator::default_path().as_deref()).ok();
    let mut verified_uz = 0usize;
    let mut rejected_base = 0usize;

    for stem in &graphics_stems {
        for sub in ["", "heap-2097152"] {
            let uz_path = if sub.is_empty() {
                uz_dir.join(format!("{stem}.dxil"))
            } else {
                uz_dir.join(sub).join(format!("{stem}.dxil"))
            };
            assert!(uz_path.is_file(), "missing nvidia-uz DXIL {}", uz_path.display());
            let mut uz_bytes = std::fs::read(&uz_path).expect("read nvidia-uz DXIL");
            let parsed = Container::parse(&uz_bytes)
                .unwrap_or_else(|e| panic!("invalid DXBC container {}: {e}", uz_path.display()));
            assert!(parsed.part(FourCC::DXIL).is_some(), "missing DXIL part in {}", uz_path.display());
            assert!(parsed.part(FourCC::RTS0).is_none(), "RTS0 forbidden in {}", uz_path.display());
            if let Some(v) = validator.as_mut() {
                v.validate(&mut uz_bytes)
                    .unwrap_or_else(|e| panic!("dxil.dll validation failed for {}: {e}", uz_path.display()));
            }
            let report = verify_nvidia_user_zero_dxil(&uz_bytes)
                .unwrap_or_else(|e| panic!("USER_ZERO verification failed for {}: {e}", uz_path.display()));
            assert!(
                report.b0_bound && report.user_zero_loads >= 1 && report.dynamic_b0_loads >= 1,
                "expected dynamic USER_ZERO b0 loads in {}, got {report:?}",
                uz_path.display()
            );
            verified_uz += 1;

            // Negative proof: the base (AMD/Intel) graphics DXIL must be rejected by the
            // USER_ZERO verifier (zero false positives).
            let base_path = if sub.is_empty() {
                out_dir.join(format!("{stem}.dxil"))
            } else {
                out_dir.join(sub).join(format!("{stem}.dxil"))
            };
            assert!(base_path.is_file(), "missing base DXIL {}", base_path.display());
            let base_bytes = std::fs::read(&base_path).expect("read base DXIL");
            assert!(
                verify_nvidia_user_zero_dxil(&base_bytes).is_err(),
                "base non-USER_ZERO DXIL {} must be rejected by USER_ZERO verifier",
                base_path.display()
            );
            rejected_base += 1;
        }
    }
    assert_eq!(verified_uz, graphics_stems.len() * 2);
    assert_eq!(rejected_base, graphics_stems.len() * 2);
}
