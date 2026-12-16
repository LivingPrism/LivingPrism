//! Comprehensive 100% offline unit & integration tests for the LivingPrism Free 1-Click
//! GitHub Auto-Updater (`launcher/src/updater.rs`).

use std::cmp::Ordering;
use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};

use living_prism::bundle::sha256_hex;
use living_prism::config::{WorkspaceMode, WorkspacePaths};
use living_prism::diagnostics::NamedMutexGuard;
use living_prism::runtime_dl::crc32;
use living_prism::updater::{
    CURRENT_RELEASE_TAG, UpdateCheckResult, absolutize_path, apply_verified_zip,
    apply_verified_zip_and_swap, apply_verified_zip_and_swap_with_mutex,
    apply_verified_zip_with_progress, check_for_update_from_json, cleanup_stale_old_exe,
    compare_release_tags, find_expected_sha256, format_release_size_mb, is_allowed_update_host,
    is_blocking_game_process_name, is_newer_release, new_exe_path_for, old_exe_path_for,
    parse_github_releases_json, parse_release_tag, parse_sha256sums, resolve_relaunch_root,
    swap_executable_in_place, validate_allowed_https_url, validate_release_page_url,
};

static UPD_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct UpdaterSandbox {
    path: PathBuf,
}

impl UpdaterSandbox {
    fn new(name: &str) -> Self {
        let seq = UPD_TEST_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let base = std::env::var_os("LIVINGPRISM_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("livingprism_updater_ut"));
        let path = base.join(format!("{name}_{}_{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create updater test sandbox");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create sandbox parent dir");
        }
        fs::write(&full, bytes).expect("write sandbox fixture");
        full
    }
}

impl Drop for UpdaterSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Build a valid minimal x86_64 Windows PE binary (`MZ` + `e_lfanew=0x40` + `PE\0\0` + `0x8664`)
/// with a distinct trailing tag so tests can verify exact content updates.
fn make_pe64(tag: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; 0x80 + tag.len()];
    buf[0..2].copy_from_slice(b"MZ");
    buf[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
    buf[0x40..0x44].copy_from_slice(b"PE\0\0");
    buf[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
    buf[0x80..].copy_from_slice(tag);
    buf
}

/// Build a valid multi-entry Stored (Method 0) ZIP archive in memory with exact CRC-32s.
fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = Vec::new();
    let mut central_dir = Vec::new();

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let lfh_off = zip.len() as u32;
        let len_u32 = data.len() as u32;
        let name_len_u16 = name_bytes.len() as u16;

        // Local File Header
        zip.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // Method 0: Stored
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&len_u32.to_le_bytes());
        zip.extend_from_slice(&len_u32.to_le_bytes());
        zip.extend_from_slice(&name_len_u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name_bytes);
        zip.extend_from_slice(data);

        // Central Directory File Header
        central_dir.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // Method 0: Stored
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&len_u32.to_le_bytes());
        central_dir.extend_from_slice(&len_u32.to_le_bytes());
        central_dir.extend_from_slice(&name_len_u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u32.to_le_bytes());
        central_dir.extend_from_slice(&lfh_off.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_off = zip.len() as u32;
    let cd_size = central_dir.len() as u32;
    let count = entries.len() as u16;
    zip.extend_from_slice(&central_dir);

    // End of Central Directory Record
    zip.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&cd_size.to_le_bytes());
    zip.extend_from_slice(&cd_off.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}

// ============================================================================
// 1. Semver + Pre-Release Comparator (`compare_release_tags`)
// ============================================================================

#[test]
fn compare_release_tags_handles_betas_rcs_stable_equal_and_invalid() {
    assert!(parse_release_tag(CURRENT_RELEASE_TAG).is_some());
    if let Some(expected) = option_env!("LIVINGPRISM_RELEASE_TAG").filter(|s| !s.is_empty()) {
        assert_eq!(CURRENT_RELEASE_TAG, expected);
    } else {
        assert_eq!(CURRENT_RELEASE_TAG, "v1.0.1");
    }
    assert!(
        !is_newer_release(CURRENT_RELEASE_TAG, CURRENT_RELEASE_TAG),
        "compiled release tag must never report itself as an available update"
    );

    // Strict total ordering across beta.8 < beta.9 < beta.10 < rc.1 < 1.0.0 < 1.0.1-beta.1 < 1.0.1
    let ordered = [
        "v1.0.0-alpha.1",
        "v1.0.0-beta.8",
        "v1.0.0-beta.9",
        "v1.0.0-beta.10",
        "v1.0.0-rc.1",
        "v1.0.0-rc.2",
        "v1.0.0",
        "v1.0.1-beta.1",
        "v1.0.1",
        "v1.1.0-beta.1",
        "v2.0.0",
    ];
    for i in 0..ordered.len() {
        assert_eq!(compare_release_tags(ordered[i], ordered[i]), Ordering::Equal);
        assert!(!is_newer_release(ordered[i], ordered[i]));
        for j in (i + 1)..ordered.len() {
            assert_eq!(
                compare_release_tags(ordered[i], ordered[j]),
                Ordering::Less,
                "expected {} < {}",
                ordered[i],
                ordered[j]
            );
            assert_eq!(
                compare_release_tags(ordered[j], ordered[i]),
                Ordering::Greater,
                "expected {} > {}",
                ordered[j],
                ordered[i]
            );
            assert!(is_newer_release(ordered[i], ordered[j]));
            assert!(!is_newer_release(ordered[j], ordered[i]));
        }
    }

    // Equal tags with case/prefix variants
    assert_eq!(
        compare_release_tags("v1.0.0-beta.8", "V1.0.0-BETA.8"),
        Ordering::Equal
    );
    assert_eq!(
        compare_release_tags("v1.0.0-beta.8", "1.0.0-beta.8"),
        Ordering::Equal
    );

    // Invalid tags fail closed (never claim newer!)
    let invalids = [
        "",
        "   ",
        "not-a-tag",
        "v1.0",
        "v1.0.0.0",
        "v1.0.0-beta",
        "v1.0.0-beta.abc",
        "v1.0.0-nightly.1",
        "v1.0.0+build123",
        "vv1.0.0",
    ];
    for bad in invalids {
        assert!(parse_release_tag(bad).is_none(), "should reject {bad:?}");
        assert_eq!(compare_release_tags("v1.0.0-beta.8", bad), Ordering::Equal);
        assert_eq!(compare_release_tags(bad, "v1.0.0-beta.9"), Ordering::Equal);
        assert!(!is_newer_release("v1.0.0-beta.8", bad));
        assert!(!is_newer_release(bad, "v1.0.0-beta.9"));
    }
}

// ============================================================================
// 2. GitHub Releases JSON Parsing
// ============================================================================

#[test]
fn github_releases_json_parser_skips_drafts_incomplete_assets_and_picks_newest() {
    let json = r####"[
      {
        "tag_name": "v9.9.9",
        "draft": true,
        "prerelease": false,
        "html_url": "https://github.com/LivingPrism/LivingPrism/releases/tag/v9.9.9",
        "body": "Secret draft release",
        "assets": [
          {
            "name": "LivingPrism-v9.9.9-win64.zip",
            "size": 25000000,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v9.9.9/LivingPrism-v9.9.9-win64.zip"
          },
          {
            "name": "SHA256SUMS.txt",
            "size": 512,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v9.9.9/SHA256SUMS.txt"
          }
        ]
      },
      {
        "tag_name": "v1.0.0-beta.11",
        "draft": false,
        "prerelease": true,
        "html_url": "https://github.com/LivingPrism/LivingPrism/releases/tag/v1.0.0-beta.11",
        "body": "Missing SHA256SUMS.txt so must be skipped!",
        "assets": [
          {
            "name": "LivingPrism-v1.0.0-beta.11-win64.zip",
            "size": 23000000,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v1.0.0-beta.11/LivingPrism-v1.0.0-beta.11-win64.zip"
          }
        ]
      },
      {
        "tag_name": "v1.0.0-beta.9",
        "draft": false,
        "prerelease": true,
        "html_url": "https://github.com/LivingPrism/LivingPrism/releases/tag/v1.0.0-beta.9",
        "body": "### Highlights\n- Faster prewarm\n- Fake embedded JSON \"tag_name\": \"v99.0.0\"",
        "assets": [
          {
            "name": "LivingPrism-v1.0.0-beta.9-win64.zip",
            "size": 23068672,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v1.0.0-beta.9/LivingPrism-v1.0.0-beta.9-win64.zip"
          },
          {
            "name": "SHA256SUMS.txt",
            "size": 420,
            "browser_download_url": "https://objects.githubusercontent.com/github-production-release-asset/SHA256SUMS.txt"
          }
        ]
      },
      {
        "tag_name": "v1.0.0-beta.10",
        "draft": false,
        "prerelease": true,
        "html_url": "https://github.com/LivingPrism/LivingPrism/releases/tag/v1.0.0-beta.10",
        "body": "### Highlights\r\n- **Zero-stutter DX12**: +8% FPS on RDNA 3/4\r\n- Updated `ArabicVice.dll`",
        "assets": [
          {
            "name": "LivingPrism-v1.0.0-beta.10-win64.zip",
            "size": 24117248,
            "browser_download_url": "https://release-assets.githubusercontent.com/LivingPrism-v1.0.0-beta.10-win64.zip"
          },
          {
            "name": "SHA256SUMS.txt",
            "size": 450,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v1.0.0-beta.10/SHA256SUMS.txt"
          }
        ]
      },
      {
        "tag_name": "v1.0.0-beta.12",
        "draft": false,
        "prerelease": true,
        "html_url": "https://github.com/LivingPrism/LivingPrism/releases/tag/v1.0.0-beta.12",
        "body": "Hijacked evil host asset must be rejected",
        "assets": [
          {
            "name": "LivingPrism-v1.0.0-beta.12-win64.zip",
            "size": 22000000,
            "browser_download_url": "https://github.com.evil.com/LivingPrism-v1.0.0-beta.12-win64.zip"
          },
          {
            "name": "SHA256SUMS.txt",
            "size": 400,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v1.0.0-beta.12/SHA256SUMS.txt"
          }
        ]
      }
    ]"####;

    let newest = parse_github_releases_json(json)
        .expect("parse releases JSON")
        .expect("must select v1.0.0-beta.10");
    assert_eq!(newest.tag_name, "v1.0.0-beta.10");
    assert!(newest.prerelease);
    assert_eq!(
        newest.html_url,
        "https://github.com/LivingPrism/LivingPrism/releases/tag/v1.0.0-beta.10"
    );
    assert_eq!(newest.zip_asset_name, "LivingPrism-v1.0.0-beta.10-win64.zip");
    assert_eq!(
        newest.zip_download_url,
        "https://release-assets.githubusercontent.com/LivingPrism-v1.0.0-beta.10-win64.zip"
    );
    assert_eq!(newest.zip_size, 24_117_248);
    assert_eq!(format_release_size_mb(newest.zip_size), "~23 MB");
    assert!(newest.summary.contains("Zero-stutter DX12"));

    // Against current beta.8 -> UpdateAvailable(beta.10)
    match check_for_update_from_json("v1.0.0-beta.8", json).expect("check update") {
        UpdateCheckResult::UpdateAvailable(rel) => assert_eq!(rel.tag_name, "v1.0.0-beta.10"),
        other => panic!("expected UpdateAvailable, got {other:?}"),
    }

    // Against beta.10 or stable 1.0.0 -> UpToDate
    assert!(matches!(
        check_for_update_from_json("v1.0.0-beta.10", json).expect("check up to date"),
        UpdateCheckResult::UpToDate { .. }
    ));
    assert!(matches!(
        check_for_update_from_json("v1.0.0", json).expect("check newer local"),
        UpdateCheckResult::UpToDate { .. }
    ));
}

// ============================================================================
// 3. Strict HTTPS Host Allowlist & Release URL Validation
// ============================================================================

#[test]
fn strict_https_host_allowlist_permits_only_four_github_hosts() {
    for allowed in [
        "api.github.com",
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "API.GITHUB.COM",
    ] {
        assert!(is_allowed_update_host(allowed), "should allow {allowed}");
    }

    for valid_url in [
        "https://api.github.com/repos/LivingPrism/LivingPrism/releases?per_page=5",
        "https://API.GITHUB.COM/repos/LivingPrism/LivingPrism/releases/latest",
        "https://github.com/LivingPrism/LivingPrism/releases/download/v1.0.0-beta.9/LivingPrism-v1.0.0-beta.9-win64.zip",
        "https://objects.githubusercontent.com/github-production-release-asset-2e65be/123/abc?sig=AbCd%2FEfG%3D",
        "https://release-assets.githubusercontent.com/github-production-release-asset/123?sig=123%2F456",
    ] {
        assert!(
            validate_allowed_https_url(valid_url).is_ok(),
            "should allow {valid_url}"
        );
    }

    for rejected_url in [
        "http://github.com/LivingPrism/LivingPrism/releases/download/v1/a.zip",
        "http://api.github.com/repos/LivingPrism/LivingPrism/releases",
        "https://github.com.evil.com/LivingPrism/LivingPrism/releases/download/v1/a.zip",
        "https://evilgithub.com/LivingPrism/LivingPrism/releases/download/v1/a.zip",
        "https://api.github.com.attacker.org/repos/LivingPrism/LivingPrism/releases",
        "https://objects.githubusercontent.com.evil.com/asset.zip",
        "https://raw.githubusercontent.com/LivingPrism/LivingPrism/main/x",
        "https://evil.example/LivingPrism-v1.0.0-beta.9-win64.zip",
        "https://github.com:8443/LivingPrism/LivingPrism/releases/download/v1/a.zip",
        "https://user@github.com/LivingPrism/LivingPrism/releases/download/v1/a.zip",
        "https://github.com/LivingPrism/LivingPrism/releases/download/v1/a.zip#frag",
        "https://github.com/LivingPrism\\evil",
        "https://github.com/LivingPrism bad",
        // P1-5: Cross-repo & non-download github.com / api.github.com paths MUST be rejected!
        "https://github.com/OtherUser/EvilRepo/releases/download/v1.0.0/evil.zip",
        "https://github.com/LivingPrism/LivingPrism/releases/tag/v1.0.0-beta.9",
        "https://github.com/LivingPrism/LivingPrism/releases/download/",
        "https://api.github.com/repos/OtherUser/EvilRepo/releases",
        "https://api.github.com/repos/LivingPrism/LivingPrism/releases-evil",
        // P1-5: Path traversal & percent-encoded separator bypasses MUST be rejected!
        "https://github.com/LivingPrism/LivingPrism/releases/download/../../OtherUser/Evil/a.zip",
        "https://github.com/LivingPrism/LivingPrism/releases/download/%2e%2e/Evil/a.zip",
        "https://github.com/LivingPrism/LivingPrism/releases/download/%2E%2E/Evil/a.zip",
        "https://github.com/LivingPrism/LivingPrism/releases/download/v1%2f..%2fevil.zip",
        "https://github.com/LivingPrism/LivingPrism/releases/download/v1%5cevil.zip",
        "https://api.github.com/repos/LivingPrism/LivingPrism/releases/../../OtherUser/Evil",
        "https://api.github.com/repos/LivingPrism/LivingPrism/releases/%2e%2e/Evil",
        "https://objects.githubusercontent.com/asset/../../evil",
        "https://objects.githubusercontent.com/asset/%2e%2e/evil",
        "https://objects.githubusercontent.com/asset/a%2Fb",
        "https://objects.githubusercontent.com/asset/a%5Cb",
        "https://release-assets.githubusercontent.com/asset/123?x=..",
        "https://release-assets.githubusercontent.com/asset/123?x=%2e",
        "https://release-assets.githubusercontent.com/asset/123?x=%5c",
        "",
    ] {
        assert!(
            validate_allowed_https_url(rejected_url).is_err(),
            "must reject {rejected_url}"
        );
    }

    assert!(validate_release_page_url(
        "https://github.com/LivingPrism/LivingPrism/releases"
    ));
    assert!(validate_release_page_url(
        "https://github.com/LivingPrism/LivingPrism/releases/tag/v1.0.0-beta.9"
    ));
    for bad_page in [
        "https://github.com/OtherUser/EvilRepo/releases/tag/v1.0.0-beta.9",
        "https://objects.githubusercontent.com/LivingPrism/LivingPrism/releases/tag/v1",
        "https://github.com/LivingPrism/LivingPrism/releases/../../OtherUser/Evil",
        "https://github.com/LivingPrism/LivingPrism/releases/%2e%2e/Evil",
        "https://github.com/LivingPrism/LivingPrism/releases/%2E%2E/Evil",
        "https://github.com/LivingPrism/LivingPrism/releases/tag/v1%2fEvil",
        "https://github.com/LivingPrism/LivingPrism/releases/tag/v1%5CEvil",
        "https://github.com/LivingPrism/LivingPrism/releases-evil",
    ] {
        assert!(
            !validate_release_page_url(bad_page),
            "must reject release page URL {bad_page}"
        );
    }
}

// ============================================================================
// 4. SHA256SUMS.txt Parser & SHA-256 Mismatch Hard Abort
// ============================================================================

#[test]
fn sha256sums_parser_and_mismatch_hard_abort_leave_workspace_untouched() {
    let sb = UpdaterSandbox::new("sha_mismatch_abort");
    let ws_root = sb.path().join("Portable");
    let exe_path = ws_root.join("LivingPrism.exe");

    let old_engine = make_pe64(b"OLD_ENGINE_V8");
    let old_launcher = make_pe64(b"OLD_LAUNCHER_V8");
    sb.write(r"Portable\bin\LivingPrismEngine.exe", &old_engine);
    sb.write(r"Portable\LivingPrism.exe", &old_launcher);

    let new_engine = make_pe64(b"NEW_ENGINE_V9");
    let new_launcher = make_pe64(b"NEW_LAUNCHER_V9");
    let zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &new_engine),
        ("LivingPrism.exe", &new_launcher),
    ]);
    let real_zip_sha = sha256_hex(&zip);
    let real_eng_sha = sha256_hex(&new_engine);
    let real_exe_sha = sha256_hex(&new_launcher);

    // Valid SHA256SUMS.txt parsing (two-space, star-binary, ./ prefix, uppercase, BOM, comments)
    let sums_text = format!(
        "\u{FEFF}# LivingPrism checksums\r\n\
         {}  LivingPrism-v1.0.0-beta.9-win64.zip\r\n\
         {} *./bin/LivingPrismEngine.exe\r\n\
         {}  LivingPrism.exe\r\n",
        real_zip_sha.to_ascii_uppercase(),
        real_eng_sha,
        real_exe_sha
    );
    let parsed = parse_sha256sums(&sums_text).expect("parse valid SHA256SUMS.txt");
    assert_eq!(parsed.len(), 3);
    assert_eq!(
        find_expected_sha256(&sums_text, "LivingPrism-v1.0.0-beta.9-win64.zip").unwrap(),
        real_zip_sha
    );
    assert_eq!(
        find_expected_sha256(&sums_text, "bin/LivingPrismEngine.exe").unwrap(),
        real_eng_sha
    );

    // Malformed / conflicting / zero / missing SHA256SUMS rejections
    assert!(parse_sha256sums("").is_err());
    assert!(parse_sha256sums("deadbeef  LivingPrism-v1.0.0-beta.9-win64.zip\n").is_err());
    assert!(parse_sha256sums(&format!("{}  file.zip\n", "0".repeat(64))).is_err());
    assert!(
        parse_sha256sums(&format!(
            "{}  dup.zip\n{}  dup.zip\n",
            "a".repeat(64),
            "b".repeat(64)
        ))
        .is_err()
    );
    assert!(find_expected_sha256(&sums_text, "NonExistent.zip").is_err());

    // 1-bit flip in expected ZIP SHA-256 -> HARD ABORT, ZERO files modified!
    let mut flipped_sha = real_zip_sha.clone();
    let replacement_char = if flipped_sha.starts_with('a') { "b" } else { "a" };
    flipped_sha.replace_range(0..1, replacement_char);

    let ws = WorkspacePaths::from_root(&ws_root);
    let err = apply_verified_zip(&ws, &exe_path, &zip, &flipped_sha, &[])
        .expect_err("1-bit SHA-256 mismatch must hard abort");
    assert!(err.contains("SHA-256"), "unexpected error: {err}");
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        old_engine
    );
    assert_eq!(fs::read(&exe_path).unwrap(), old_launcher);
    assert!(!new_exe_path_for(&exe_path).exists());

    // Per-binary SHA-256 mismatch (even when outer ZIP SHA matches!) -> HARD ABORT, ZERO files modified!
    let bad_entry_sha = "f".repeat(64);
    let err2 = apply_verified_zip(
        &ws,
        &exe_path,
        &zip,
        &real_zip_sha,
        &[("bin/LivingPrismEngine.exe".to_string(), bad_entry_sha)],
    )
    .expect_err("per-binary SHA-256 mismatch must hard abort");
    assert!(err2.contains("SHA-256"), "unexpected error: {err2}");
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        old_engine
    );
    assert!(!new_exe_path_for(&exe_path).exists());
}

// ============================================================================
// 5. Verified Allowlisted ZIP Update + Hard Protection of User Data (Portable & Managed)
// ============================================================================

#[test]
fn apply_verified_zip_updates_allowlisted_files_and_protects_all_user_data_and_runtimes() {
    let sb = UpdaterSandbox::new("apply_verified_portable");
    let ws_root = sb.path().join("Portable");
    let exe_path = ws_root.join("LivingPrism.exe");

    // Existing install files (to be updated)
    sb.write(r"Portable\LivingPrism.exe", &make_pe64(b"LAUNCHER_V8"));
    sb.write(r"Portable\bin\LivingPrismEngine.exe", &make_pe64(b"ENGINE_V8"));
    sb.write(r"Portable\bin\shader-replace\nvidia-uz\test.dxil", b"OLD_DXIL");
    sb.write(r"Portable\mods\ArabicVice.dll", &make_pe64(b"AV_V8"));

    // SACRED user files & official SDK runtimes that MUST NEVER BE TOUCHED!
    let sacred_files: &[(&str, &[u8])] = &[
        (r"saves\slot0.sav", b"PLAYER_SAVE_ROOT_100H"),
        (r"data\7952987A\settings.ini", b"[picture]\r\nupscaler = fsr\r\n"),
        (r"data\7952987A\saves\slot0.sav", b"PLAYER_SAVE_DATA_100H"),
        (r"cache\pipelines\warm-manifest-v1.bin", b"WARM_CACHE_MANIFEST"),
        (r"game-dir.txt", b"C:\\Games\\GTA6\r\n"),
        (r"user.ps1", b"$env:MY_CUSTOM_SETTING = 'keep'\r\n"),
        (r"mods\ArabicVice\arabic_pack.bin", b"AVPK_CUSTOM_PACK_BYTES"),
        (r"mods\ArabicVice\ArabicVice.ini", b"[Font]\r\nFontName = Segoe UI\r\n"),
        (r"mods\LivingVice.asi", b"LIVING_VICE_MOD_BYTES"),
        (r"mods\ViceHook.dll", b"VICE_HOOK_BYTES"),
        (r"bin\fsr\amd_fidelityfx_dx12.dll", b"FSR_OFFICIAL_DLL"),
        (r"bin\dlss\nvngx_dlss.dll", b"DLSS_OFFICIAL_DLL"),
        (r"bin\xess\libxess.dll", b"XESS_OFFICIAL_DLL"),
        (r"bin\D3D12\D3D12Core.dll", b"AGILITY_SDK_D3D12_SUB"),
        (r"bin\D3D12Core.dll", b"AGILITY_SDK_D3D12_ROOT"),
    ];
    for &(rel, bytes) in sacred_files {
        sb.write(&format!("Portable\\{rel}"), bytes);
    }

    // Craft verified ZIP containing allowlisted updates PLUS every forbidden path to prove hard blocking!
    let new_engine = make_pe64(b"ENGINE_V9");
    let new_launcher = make_pe64(b"LAUNCHER_V9");
    let new_av = make_pe64(b"AV_V9");
    let new_dxil = b"NEW_NVIDIA_UZ_DXIL_V9";
    let zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &new_engine),
        ("bin/shader-replace/nvidia-uz/test.dxil", new_dxil),
        ("mods/ArabicVice.dll", &new_av),
        ("mods/ArabicVice/ArabicVice.ini", b"[Font]\r\nFontName = OVERWRITTEN\r\n"),
        ("CREDITS.md", b"# Credits v9\n"),
        ("LICENSE", b"GPL-3.0-or-later\n"),
        ("LivingPrism.exe", &new_launcher),
        // Non-allowlisted / forbidden entries inside ZIP MUST BE IGNORED:
        ("saves/slot0.sav", b"WIPED_SAVE"),
        ("data/7952987A/settings.ini", b"WIPED_SETTINGS"),
        ("data/7952987A/saves/slot0.sav", b"WIPED_DATA_SAVE"),
        ("cache/pipelines/warm-manifest-v1.bin", b"WIPED_CACHE"),
        ("game-dir.txt", b"WIPED_GAME_DIR"),
        ("user.ps1", b"WIPED_PS1"),
        ("mods/ArabicVice/arabic_pack.bin", b"WIPED_PACK"),
        ("mods/LivingVice.asi", b"WIPED_LV"),
        ("mods/ViceHook.dll", b"WIPED_VH"),
        ("bin/fsr/amd_fidelityfx_dx12.dll", b"WIPED_FSR"),
        ("bin/dlss/nvngx_dlss.dll", b"WIPED_DLSS"),
        ("bin/xess/libxess.dll", b"WIPED_XESS"),
        ("bin/D3D12/D3D12Core.dll", b"WIPED_D3D12_SUB"),
        ("bin/D3D12Core.dll", b"WIPED_D3D12_ROOT"),
    ]);
    let zip_sha = sha256_hex(&zip);
    let per_entry = [
        ("bin/LivingPrismEngine.exe".to_string(), sha256_hex(&new_engine)),
        ("mods/ArabicVice.dll".to_string(), sha256_hex(&new_av)),
        ("LivingPrism.exe".to_string(), sha256_hex(&new_launcher)),
    ];

    let ws = WorkspacePaths::from_root(&ws_root);
    assert_eq!(ws.mode, WorkspaceMode::Portable);

    let report = apply_verified_zip(&ws, &exe_path, &zip, &zip_sha, &per_entry)
        .expect("apply verified update ZIP");
    assert_eq!(report.preserved_configs, 1, "existing ArabicVice.ini must be preserved");
    assert_eq!(report.skipped_unlisted_entries, 14, "all 14 protected entries must be skipped");
    assert_eq!(report.staged_exe_path, new_exe_path_for(&exe_path));

    // Verify allowlisted targets updated cleanly:
    assert_eq!(fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(), new_engine);
    assert_eq!(
        fs::read(ws_root.join(r"bin\shader-replace\nvidia-uz\test.dxil")).unwrap(),
        new_dxil
    );
    assert_eq!(fs::read(ws_root.join(r"mods\ArabicVice.dll")).unwrap(), new_av);
    assert_eq!(fs::read(ws_root.join("CREDITS.md")).unwrap(), b"# Credits v9\n");
    assert_eq!(fs::read(ws_root.join("LICENSE")).unwrap(), b"GPL-3.0-or-later\n");
    assert_eq!(fs::read(&report.staged_exe_path).unwrap(), new_launcher);

    // Verify ALL 15 sacred user files & official SDK DLLs are 100% BYTE-IDENTICAL UNTOUCHED!
    for &(rel, expected) in sacred_files {
        assert_eq!(
            fs::read(ws_root.join(rel)).unwrap(),
            expected,
            "sacred file '{rel}' was unexpectedly modified!"
        );
    }
}

#[test]
fn apply_verified_zip_managed_single_file_layout_updates_runtime_and_respects_disabled_arabicvice() {
    let sb = UpdaterSandbox::new("apply_verified_managed");
    let managed_root = sb.path().join("ManagedLocalAppData");
    let desktop_exe = sb.path().join("Desktop").join("LivingPrism.exe");

    // Managed workspace (`runtime\` layout) with ArabicVice toggled OFF (`.disabled`) & no ArabicVice.ini yet
    sb.write(
        r"ManagedLocalAppData\runtime\LivingPrismEngine.exe",
        &make_pe64(b"ENGINE_V8"),
    );
    sb.write(
        r"ManagedLocalAppData\mods\ArabicVice.dll.disabled",
        &make_pe64(b"AV_DISABLED_V8"),
    );
    sb.write(
        r"ManagedLocalAppData\data\7952987A\saves\slot0.sav",
        b"MANAGED_SAVE",
    );
    sb.write(r"Desktop\LivingPrism.exe", &make_pe64(b"SFX_LAUNCHER_V8"));

    let new_engine = make_pe64(b"ENGINE_V9");
    let new_launcher = make_pe64(b"PORTABLE_LAUNCHER_V9");
    let new_av = make_pe64(b"AV_V9");
    let default_ini = b"[General]\r\nEnabled = 1\r\n";
    let zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &new_engine),
        ("bin/shader-replace/nvidia-uz/s1.dxil", b"DXIL_S1"),
        ("mods/ArabicVice.dll", &new_av),
        ("mods/ArabicVice/ArabicVice.ini", default_ini),
        ("LivingPrism.exe", &new_launcher),
    ]);
    let zip_sha = sha256_hex(&zip);

    let ws = WorkspacePaths::from_root(&managed_root);
    assert_eq!(ws.mode, WorkspaceMode::ManagedLocalAppData);

    let report = apply_verified_zip(&ws, &desktop_exe, &zip, &zip_sha, &[])
        .expect("managed single-file update");
    assert_eq!(report.preserved_configs, 0);

    // Engine & shaders go to `runtime\`, NOT `bin\`!
    assert_eq!(
        fs::read(managed_root.join(r"runtime\LivingPrismEngine.exe")).unwrap(),
        new_engine
    );
    assert_eq!(
        fs::read(managed_root.join(r"runtime\shader-replace\nvidia-uz\s1.dxil")).unwrap(),
        b"DXIL_S1"
    );
    assert!(!managed_root.join("bin").exists());

    // Disabled ArabicVice stays `.disabled` (updated in-place without turning it back ON!).
    assert!(!managed_root.join(r"mods\ArabicVice.dll").exists());
    assert_eq!(
        fs::read(managed_root.join(r"mods\ArabicVice.dll.disabled")).unwrap(),
        new_av
    );
    // Missing ArabicVice.ini is created cleanly.
    assert_eq!(
        fs::read(managed_root.join(r"mods\ArabicVice\ArabicVice.ini")).unwrap(),
        default_ini
    );
    // New launcher staged right beside Desktop\LivingPrism.exe!
    assert_eq!(
        report.staged_exe_path,
        sb.path().join(r"Desktop\LivingPrism.exe.new")
    );
    assert_eq!(fs::read(&report.staged_exe_path).unwrap(), new_launcher);
    // Save untouched!
    assert_eq!(
        fs::read(managed_root.join(r"data\7952987A\saves\slot0.sav")).unwrap(),
        b"MANAGED_SAVE"
    );

    // Self-swap Desktop\LivingPrism.exe cleanly
    let old_exe = swap_executable_in_place(&desktop_exe, &report.staged_exe_path)
        .expect("self-swap desktop launcher");
    assert_eq!(fs::read(&desktop_exe).unwrap(), new_launcher);
    assert_eq!(fs::read(&old_exe).unwrap(), make_pe64(b"SFX_LAUNCHER_V8"));
    assert!(!report.staged_exe_path.exists());
    // Note: Desktop\bin\LivingPrismEngine.exe does NOT exist, so Desktop\LivingPrism.exe
    // continues resolving %LOCALAPPDATA%\LivingPrism cleanly on next launch!
    assert!(!sb.path().join(r"Desktop\bin").exists());
}

#[test]
fn apply_verified_zip_rejects_path_traversal_non_pe_and_ntfs_junction() {
    let sb = UpdaterSandbox::new("apply_security_rejects");
    let ws_root = sb.path().join("Portable");
    let exe_path = ws_root.join("LivingPrism.exe");
    sb.write(r"Portable\bin\LivingPrismEngine.exe", &make_pe64(b"ENG_OLD"));
    sb.write(r"Portable\LivingPrism.exe", &make_pe64(b"EXE_OLD"));
    let ws = WorkspacePaths::from_root(&ws_root);

    // 1. Path traversal inside ZIP must be refused before any write
    let trav_zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &make_pe64(b"ENG_NEW")),
        ("LivingPrism.exe", &make_pe64(b"EXE_NEW")),
        ("../escape.txt", b"EVIL"),
    ]);
    assert!(apply_verified_zip(&ws, &exe_path, &trav_zip, &sha256_hex(&trav_zip), &[]).is_err());
    assert!(!sb.path().join("escape.txt").exists());
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        make_pe64(b"ENG_OLD")
    );

    // 2. Non-PE LivingPrism.exe (e.g. HTML error page) must be rejected before any write
    let bad_pe_zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &make_pe64(b"ENG_NEW")),
        ("LivingPrism.exe", b"<html>502 Bad Gateway</html>"),
    ]);
    assert!(
        apply_verified_zip(&ws, &exe_path, &bad_pe_zip, &sha256_hex(&bad_pe_zip), &[]).is_err()
    );
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        make_pe64(b"ENG_OLD")
    );

    // 3. NTFS junction on `bin\shader-replace` must be refused before writing outside workspace
    let outside = sb.path().join("OutsideSecret");
    fs::create_dir_all(&outside).unwrap();
    let junc = ws_root.join(r"bin\shader-replace");
    let status = std::process::Command::new("cmd.exe")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .status()
        .expect("mklink /J");
    if status.success() {
        let valid_zip = build_stored_zip(&[
            ("bin/LivingPrismEngine.exe", &make_pe64(b"ENG_NEW")),
            ("bin/shader-replace/a.dxil", b"DXIL"),
            ("LivingPrism.exe", &make_pe64(b"EXE_NEW")),
        ]);
        let err = apply_verified_zip(&ws, &exe_path, &valid_zip, &sha256_hex(&valid_zip), &[])
            .expect_err("junction target must be refused");
        assert!(
            err.to_ascii_lowercase().contains("reparse")
                || err.to_ascii_lowercase().contains("symlink"),
            "unexpected error: {err}"
        );
        assert!(!outside.join("a.dxil").exists());
        let _ = fs::remove_dir(&junc);
    }
}

// ============================================================================
// 6. Self-Swap, Stale `.old` Cleanup, and Process Blocking Guard
// ============================================================================

#[test]
fn self_swap_and_startup_stale_old_cleanup_work_cleanly() {
    let sb = UpdaterSandbox::new("self_swap_cleanup");
    let exe = sb.write("LivingPrism.exe", &make_pe64(b"V8_RUNNING"));
    let old = old_exe_path_for(&exe);
    let staged = new_exe_path_for(&exe);

    // Pre-existing stale `.old` from an earlier update is replaced cleanly during swap.
    sb.write("LivingPrism.exe.old", &make_pe64(b"V7_ANCIENT"));
    sb.write("LivingPrism.exe.new", &make_pe64(b"V9_NEW"));

    let returned_old = swap_executable_in_place(&exe, &staged).expect("swap executable");
    assert_eq!(returned_old, old);
    assert_eq!(fs::read(&exe).unwrap(), make_pe64(b"V9_NEW"));
    assert_eq!(fs::read(&old).unwrap(), make_pe64(b"V8_RUNNING"));
    assert!(!staged.exists());

    // Mark `.old` read-only and create a stray `.new` to prove startup cleanup removes both.
    let mut perms = fs::metadata(&old).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&old, perms).unwrap();
    sb.write("LivingPrism.exe.new", b"STRAY_NEW");

    assert!(cleanup_stale_old_exe(&exe), "must report .old removed");
    assert!(!old.exists(), ".old must be deleted on startup");
    assert!(!staged.exists(), "stray .new must be deleted on startup");
    assert_eq!(fs::read(&exe).unwrap(), make_pe64(b"V9_NEW"));

    // Second call is a fast no-op returning false.
    assert!(!cleanup_stale_old_exe(&exe));

    // Swap refuses non-PE staged file without touching current LivingPrism.exe!
    sb.write("LivingPrism.exe.new", b"NOT_A_PE_BINARY");
    assert!(swap_executable_in_place(&exe, &staged).is_err());
    assert_eq!(fs::read(&exe).unwrap(), make_pe64(b"V9_NEW"));

    // Process blocker names
    assert!(is_blocking_game_process_name("LivingPrismEngine.exe"));
    assert!(is_blocking_game_process_name("livingprismengine.exe"));
    assert!(is_blocking_game_process_name("larp.exe"));
    assert!(is_blocking_game_process_name("game_scarlett_master.exe"));
    assert!(is_blocking_game_process_name("GAME_SCARLETT_MASTER.EXE"));
    assert!(!is_blocking_game_process_name("LivingPrism.exe"));
    assert!(!is_blocking_game_process_name("notepad.exe"));
}

// ============================================================================
// 7. Beta 8 Review Hardening: Rollback, Post-Hash Cancel, Guards, & Security
// ============================================================================

#[test]
fn draft_missing_or_non_bool_fails_closed_and_cross_repo_assets_rejected() {
    let json = r####"[
      {
        "tag_name": "v2.0.0",
        "prerelease": false,
        "html_url": "https://github.com/LivingPrism/LivingPrism/releases/tag/v2.0.0",
        "assets": [
          {
            "name": "LivingPrism-v2.0.0-win64.zip",
            "size": 24000000,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v2.0.0/LivingPrism-v2.0.0-win64.zip"
          },
          {
            "name": "SHA256SUMS.txt",
            "size": 512,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v2.0.0/SHA256SUMS.txt"
          }
        ]
      },
      {
        "tag_name": "v2.1.0",
        "draft": "false",
        "prerelease": false,
        "html_url": "https://github.com/LivingPrism/LivingPrism/releases/tag/v2.1.0",
        "assets": [
          {
            "name": "LivingPrism-v2.1.0-win64.zip",
            "size": 24000000,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v2.1.0/LivingPrism-v2.1.0-win64.zip"
          },
          {
            "name": "SHA256SUMS.txt",
            "size": 512,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v2.1.0/SHA256SUMS.txt"
          }
        ]
      },
      {
        "tag_name": "v2.2.0",
        "draft": false,
        "prerelease": false,
        "html_url": "https://github.com/LivingPrism/LivingPrism/releases/tag/v2.2.0",
        "assets": [
          {
            "name": "LivingPrism-v2.2.0-win64.zip",
            "size": 24000000,
            "browser_download_url": "https://github.com/OtherUser/EvilRepo/releases/download/v2.2.0/LivingPrism-v2.2.0-win64.zip"
          },
          {
            "name": "SHA256SUMS.txt",
            "size": 512,
            "browser_download_url": "https://github.com/LivingPrism/LivingPrism/releases/download/v2.2.0/SHA256SUMS.txt"
          }
        ]
      }
    ]"####;
    let parsed = parse_github_releases_json(json).expect("valid json");
    assert!(
        parsed.is_none(),
        "missing draft, non-bool draft, and cross-repo assets must all fail closed: got {parsed:?}"
    );
}

#[test]
fn invalid_or_conflicting_optional_entry_sha256s_fail_closed() {
    let sb = UpdaterSandbox::new("bad_entry_sha_list");
    let ws_root = sb.path().join("Portable");
    let exe_path = ws_root.join("LivingPrism.exe");
    let old_engine = make_pe64(b"ENG_V8");
    let old_exe = make_pe64(b"EXE_V8");
    sb.write(r"Portable\bin\LivingPrismEngine.exe", &old_engine);
    sb.write(r"Portable\LivingPrism.exe", &old_exe);

    let new_engine = make_pe64(b"ENG_V9");
    let new_exe = make_pe64(b"EXE_V9");
    let zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &new_engine),
        ("LivingPrism.exe", &new_exe),
    ]);
    let zip_sha = sha256_hex(&zip);
    let ws = WorkspacePaths::from_root(&ws_root);

    // Invalid hex digest must return Err instead of silently skipping verification.
    let err1 = apply_verified_zip(
        &ws,
        &exe_path,
        &zip,
        &zip_sha,
        &[("bin/LivingPrismEngine.exe".to_string(), "not-a-sha".to_string())],
    )
    .expect_err("invalid per-entry SHA-256 must fail closed");
    assert!(err1.contains("Invalid per-entry SHA-256"), "err1={err1}");

    // Conflicting duplicate hashes for the same normalized path must return Err.
    let err2 = apply_verified_zip(
        &ws,
        &exe_path,
        &zip,
        &zip_sha,
        &[
            ("bin/LivingPrismEngine.exe".to_string(), "a".repeat(64)),
            ("./bin\\LivingPrismEngine.exe".to_string(), "b".repeat(64)),
        ],
    )
    .expect_err("conflicting duplicate per-entry hashes must fail closed");
    assert!(err2.contains("Conflicting"), "err2={err2}");

    // Workspace untouched!
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        old_engine
    );
    assert!(!new_exe_path_for(&exe_path).exists());
}

#[test]
fn post_hash_cancel_aborts_before_phase2_and_committing_guard_resets() {
    let sb = UpdaterSandbox::new("post_hash_cancel");
    let ws_root = sb.path().join("Portable");
    let exe_path = ws_root.join("LivingPrism.exe");
    let old_engine = make_pe64(b"ENG_V8");
    let old_exe = make_pe64(b"EXE_V8");
    sb.write(r"Portable\bin\LivingPrismEngine.exe", &old_engine);
    sb.write(r"Portable\LivingPrism.exe", &old_exe);

    let new_engine = make_pe64(b"ENG_V9");
    let new_exe = make_pe64(b"EXE_V9");
    let zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &new_engine),
        ("LivingPrism.exe", &new_exe),
    ]);
    let zip_sha = sha256_hex(&zip);
    let ws = WorkspacePaths::from_root(&ws_root);

    // 1. Pre-cancelled token aborts before Phase 2 with exact "Cancelled", zero disk writes,
    //    and committing stays false.
    let cancel = AtomicBool::new(true);
    let committing = AtomicBool::new(false);
    let mut saw_progress = false;
    let err = apply_verified_zip_with_progress(
        &ws,
        &exe_path,
        &zip,
        &zip_sha,
        &[],
        &cancel,
        &committing,
        |_, _, _, _| {
            saw_progress = true;
        },
    )
    .expect_err("cancelled update must abort");
    assert_eq!(err, "Cancelled");
    assert!(!saw_progress, "Phase 2 must not start when cancelled");
    assert!(!committing.load(AtomicOrdering::Acquire));
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        old_engine
    );
    assert!(!new_exe_path_for(&exe_path).exists());

    // 2. When not cancelled, `committing` MUST be true during Phase 2 progress callbacks
    //    (with `LivingPrism.exe` staged FIRST!) and reset to `false` automatically on return.
    let cancel2 = AtomicBool::new(false);
    let committing2 = AtomicBool::new(false);
    let mut stages = Vec::new();
    let mut saw_committing_true = false;
    let report = apply_verified_zip_with_progress(
        &ws,
        &exe_path,
        &zip,
        &zip_sha,
        &[],
        &cancel2,
        &committing2,
        |en, _, _, _| {
            if committing2.load(AtomicOrdering::Acquire) {
                saw_committing_true = true;
            }
            stages.push(en.to_string());
        },
    )
    .expect("uncancelled apply succeeds");
    assert!(saw_committing_true, "committing must be true during Phase 2");
    assert!(
        !committing2.load(AtomicOrdering::Acquire),
        "RAII CommittingGuard must reset committing to false on exit"
    );
    assert!(
        stages
            .first()
            .is_some_and(|s| s.contains("LivingPrism.exe")),
        "LivingPrism.exe.new must be staged FIRST in Phase 2, got stages={stages:?}"
    );
    assert_eq!(report.updated_files.first(), Some(&new_exe_path_for(&exe_path)));
}

#[test]
fn phase2_rolls_back_all_files_when_executable_swap_fails() {
    let sb = UpdaterSandbox::new("phase2_swap_rollback");
    let ws_root = sb.path().join("Portable");
    let exe_path = ws_root.join("LivingPrism.exe");

    let old_engine = make_pe64(b"ENGINE_V8_ORIG");
    let old_launcher = make_pe64(b"LAUNCHER_V8_ORIG");
    let old_av = make_pe64(b"AV_V8_ORIG");
    let old_dxil = b"OLD_DXIL_BYTES";
    let old_credits = b"# Old Credits v8\n";
    sb.write(r"Portable\bin\LivingPrismEngine.exe", &old_engine);
    sb.write(r"Portable\bin\shader-replace\nvidia-uz\test.dxil", old_dxil);
    sb.write(r"Portable\mods\ArabicVice.dll", &old_av);
    sb.write(r"Portable\CREDITS.md", old_credits);
    sb.write(r"Portable\LivingPrism.exe", &old_launcher);
    // Note: `mods\ArabicVice\ArabicVice.ini` does NOT exist yet so Phase 2 creates it as a new file!

    // Block `swap_executable_in_place` step 1 by creating a directory at `LivingPrism.exe.old`
    // (regular directory -> not a reparse point, so Phase 2 writes all files and then swap fails!).
    let old_exe_dir = old_exe_path_for(&exe_path);
    fs::create_dir_all(&old_exe_dir).expect("create blocking .old dir");

    let new_engine = make_pe64(b"ENGINE_V9_NEW");
    let new_launcher = make_pe64(b"LAUNCHER_V9_NEW");
    let new_av = make_pe64(b"AV_V9_NEW");
    let zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &new_engine),
        ("bin/shader-replace/nvidia-uz/test.dxil", b"NEW_DXIL_V9"),
        ("mods/ArabicVice.dll", &new_av),
        ("mods/ArabicVice/ArabicVice.ini", b"[Font]\r\nFontName=Tahoma\r\n"),
        ("CREDITS.md", b"# New Credits v9\n"),
        ("LivingPrism.exe", &new_launcher),
    ]);
    let zip_sha = sha256_hex(&zip);
    let ws = WorkspacePaths::from_root(&ws_root);
    let cancel = AtomicBool::new(false);
    let committing = AtomicBool::new(false);

    let err = apply_verified_zip_and_swap(
        &ws,
        &exe_path,
        &zip,
        &zip_sha,
        &[],
        &cancel,
        &committing,
    )
    .expect_err("swap failure must propagate error and roll back Phase 2");
    assert!(
        err.contains("Failed removing previous backup launcher"),
        "unexpected swap error: {err}"
    );
    assert!(
        !committing.load(AtomicOrdering::Acquire),
        "committing must reset to false after rollback"
    );

    // Every pre-existing file MUST be restored to its exact original V8 bytes!
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        old_engine,
        "LivingPrismEngine.exe must roll back on swap failure"
    );
    assert_eq!(
        fs::read(ws_root.join(r"bin\shader-replace\nvidia-uz\test.dxil")).unwrap(),
        old_dxil,
        "shader-replace DXIL must roll back on swap failure"
    );
    assert_eq!(
        fs::read(ws_root.join(r"mods\ArabicVice.dll")).unwrap(),
        old_av,
        "ArabicVice.dll must roll back on swap failure"
    );
    assert_eq!(
        fs::read(ws_root.join("CREDITS.md")).unwrap(),
        old_credits,
        "CREDITS.md must roll back on swap failure"
    );
    assert_eq!(
        fs::read(&exe_path).unwrap(),
        old_launcher,
        "LivingPrism.exe must stay intact on swap failure"
    );
    // Newly created files AND `LivingPrism.exe.new` MUST be deleted!
    assert!(
        !ws_root.join(r"mods\ArabicVice\ArabicVice.ini").exists(),
        "newly created ArabicVice.ini must be removed on Phase-2 rollback"
    );
    assert!(
        !new_exe_path_for(&exe_path).exists(),
        "staged LivingPrism.exe.new must be removed on swap failure rollback"
    );
}

#[test]
fn swap_step3_failure_rolls_back_current_exe_and_checks_result() {
    let sb = UpdaterSandbox::new("swap_step3_rollback");
    let orig = make_pe64(b"V8_ORIG");
    let staged_bytes = make_pe64(b"V9_STAGED");
    let exe = sb.write("LivingPrism.exe", &orig);
    let staged = sb.write("LivingPrism.exe.new", &staged_bytes);

    // Open `LivingPrism.exe.new` with `FILE_SHARE_READ` ONLY (no `FILE_SHARE_DELETE`):
    // `fs::read(staged)` succeeds and step 2 (`exe -> .old`) succeeds, while step 3
    // (`staged -> exe`) fails with ERROR_SHARING_VIOLATION so rollback restores `exe`!
    const FILE_SHARE_READ: u32 = 1;
    let _lock = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&staged)
        .expect("lock staged .new without delete share");

    let err = swap_executable_in_place(&exe, &staged)
        .expect_err("locked staged .new must fail step 3");
    assert!(
        err.contains("(rolled back cleanly)"),
        "successful rollback must report clean rollback: {err}"
    );
    assert_eq!(
        fs::read(&exe).unwrap(),
        orig,
        "original LivingPrism.exe must be restored after step 3 failure"
    );
    assert!(
        !old_exe_path_for(&exe).exists(),
        ".old must have been moved back to LivingPrism.exe"
    );
}

#[test]
fn apply_refuses_when_engine_launch_mutex_is_held() {
    let sb = UpdaterSandbox::new("engine_mutex_blocks_update");
    let ws_root = sb.path().join("Portable");
    let exe_path = ws_root.join("LivingPrism.exe");
    let old_engine = make_pe64(b"ENG_V8");
    let old_exe = make_pe64(b"EXE_V8");
    sb.write(r"Portable\bin\LivingPrismEngine.exe", &old_engine);
    sb.write(r"Portable\LivingPrism.exe", &old_exe);

    let new_engine = make_pe64(b"ENG_V9");
    let new_exe = make_pe64(b"EXE_V9");
    let zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &new_engine),
        ("LivingPrism.exe", &new_exe),
    ]);
    let zip_sha = sha256_hex(&zip);
    let ws = WorkspacePaths::from_root(&ws_root);
    let cancel = AtomicBool::new(false);
    let committing = AtomicBool::new(false);

    // Use a per-test unique Win32 named mutex (and disable global process scan) so this test is
    // 100% deterministic even while the user is playing the game live on the host machine.
    let test_mutex = format!(
        r"Local\LivingPrism_Updater_MutexTest_{}",
        std::process::id()
    );
    let held = NamedMutexGuard::try_acquire(&test_mutex)
        .expect("acquire test launch mutex")
        .expect("test launch mutex should be free");
    let err = apply_verified_zip_and_swap_with_mutex(
        &ws,
        &exe_path,
        &zip,
        &zip_sha,
        &[],
        &cancel,
        &committing,
        &test_mutex,
        false,
    )
    .expect_err("held launch mutex must block update commit");
    assert_eq!(
        err,
        "Close LivingPrism Engine and the game before applying an update."
    );
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        old_engine
    );
    assert!(!new_exe_path_for(&exe_path).exists());

    drop(held);

    let report = apply_verified_zip_and_swap_with_mutex(
        &ws,
        &exe_path,
        &zip,
        &zip_sha,
        &[],
        &cancel,
        &committing,
        &test_mutex,
        false,
    )
    .expect("update commit must succeed once launch mutex is released");
    assert!(report.swapped_old_exe.is_some());
    assert_eq!(fs::read(&exe_path).unwrap(), new_exe);
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        new_engine
    );
}

#[test]
fn resolve_relaunch_root_handles_relative_cli_root_and_cwd_portable_workspace() {
    let sb = UpdaterSandbox::new("relaunch_root_resolve");
    let exe_dir = sb.path().join("LauncherDir");
    let exe_path = exe_dir.join("LivingPrism.exe");
    let cwd_ws_dir = sb.path().join("OtherPortableWs");
    sb.write(r"OtherPortableWs\bin\LivingPrismEngine.exe", &make_pe64(b"ENG"));
    sb.write(r"LauncherDir\LivingPrism.exe", &make_pe64(b"EXE"));

    // 1. Explicit relative `--root` is absolutized.
    let ws_cwd = WorkspacePaths::from_root(&cwd_ws_dir);
    let rel_cli = Path::new("relative_ws_arg");
    let resolved_cli = resolve_relaunch_root(Some(rel_cli), &ws_cwd, &exe_path)
        .expect("explicit --root must be preserved");
    assert!(resolved_cli.is_absolute(), "relaunch root must be absolute: {resolved_cli:?}");
    assert_eq!(resolved_cli, absolutize_path(rel_cli));

    // 2. CWD-discovered Portable workspace (neither exe_dir nor exe_dir.parent()) forwards --root!
    assert_eq!(ws_cwd.mode, WorkspaceMode::Portable);
    let resolved_cwd = resolve_relaunch_root(None, &ws_cwd, &exe_path)
        .expect("CWD-discovered portable workspace must forward --root");
    assert_eq!(resolved_cwd, absolutize_path(&cwd_ws_dir));

    // 3. Portable workspace in `exe_dir` or `exe_dir.parent()` does NOT need --root.
    sb.write(r"LauncherDir\bin\LivingPrismEngine.exe", &make_pe64(b"ENG"));
    let ws_beside = WorkspacePaths::from_root(&exe_dir);
    assert_eq!(resolve_relaunch_root(None, &ws_beside, &exe_path), None);

    let ws_parent = WorkspacePaths::from_root(sb.path());
    assert_eq!(resolve_relaunch_root(None, &ws_parent, &exe_path), None);

    // 4. Managed workspace does NOT forward --root.
    let managed_dir = sb.path().join("ManagedWs");
    sb.write(r"ManagedWs\runtime\LivingPrismEngine.exe", &make_pe64(b"ENG"));
    let ws_managed = WorkspacePaths::from_root(&managed_dir);
    assert_eq!(ws_managed.mode, WorkspaceMode::ManagedLocalAppData);
    assert_eq!(resolve_relaunch_root(None, &ws_managed, &exe_path), None);
}

#[test]
fn phase1_rejects_old_exe_reparse_point_and_phase2_failure_rolls_back_prior_writes() {
    let sb = UpdaterSandbox::new("old_reparse_and_phase2_rb");
    let ws_root = sb.path().join("Portable");
    let exe_path = ws_root.join("LivingPrism.exe");
    let old_engine = make_pe64(b"ENG_ORIG");
    let old_exe = make_pe64(b"EXE_ORIG");
    sb.write(r"Portable\bin\LivingPrismEngine.exe", &old_engine);
    sb.write(r"Portable\LivingPrism.exe", &old_exe);

    let new_engine = make_pe64(b"ENG_NEW");
    let new_exe = make_pe64(b"EXE_NEW");
    let zip = build_stored_zip(&[
        ("bin/LivingPrismEngine.exe", &new_engine),
        ("CREDITS.md", b"# Credits V9\n"),
        ("LivingPrism.exe", &new_exe),
    ]);
    let zip_sha = sha256_hex(&zip);
    let ws = WorkspacePaths::from_root(&ws_root);

    // 1. NTFS junction at `LivingPrism.exe.old` MUST be rejected in Phase 1 before any write!
    let outside = sb.path().join("OutsideTarget");
    fs::create_dir_all(&outside).unwrap();
    let old_junc = old_exe_path_for(&exe_path);
    let status = std::process::Command::new("cmd.exe")
        .args([
            "/C",
            "mklink",
            "/J",
            &old_junc.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .status()
        .expect("mklink /J on .old");
    if status.success() {
        let err = apply_verified_zip(&ws, &exe_path, &zip, &zip_sha, &[])
            .expect_err("junction on LivingPrism.exe.old must be rejected in Phase 1");
        assert!(
            err.to_ascii_lowercase().contains("reparse")
                || err.to_ascii_lowercase().contains("symlink"),
            "unexpected error: {err}"
        );
        assert_eq!(
            fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
            old_engine
        );
        assert!(!new_exe_path_for(&exe_path).exists());
        let _ = fs::remove_dir(&old_junc);
    }

    // 2. Phase 2 failure mid-commit (make `CREDITS.md` a directory so snapshotting/replacing fails
    //    AFTER `LivingPrism.exe.new` and `bin\LivingPrismEngine.exe` were written) MUST roll back
    //    `bin\LivingPrismEngine.exe` AND delete `LivingPrism.exe.new`!
    fs::create_dir_all(ws_root.join("CREDITS.md")).expect("blocking CREDITS.md dir");
    let err2 = apply_verified_zip(&ws, &exe_path, &zip, &zip_sha, &[])
        .expect_err("Phase-2 failure on CREDITS.md directory must roll back");
    assert!(
        err2.contains("CREDITS.md"),
        "expected error mentioning CREDITS.md, got: {err2}"
    );
    assert_eq!(
        fs::read(ws_root.join(r"bin\LivingPrismEngine.exe")).unwrap(),
        old_engine,
        "LivingPrismEngine.exe must roll back on Phase-2 failure"
    );
    assert!(
        !new_exe_path_for(&exe_path).exists(),
        "LivingPrism.exe.new must be deleted on Phase-2 rollback"
    );
}
