#[cfg(all(windows, feature = "local-preview"))]
mod media;

use super::*;
use sha2::{Digest, Sha256};
use std::fs;
use zip::write::SimpleFileOptions;

fn release_with_assets(assets: Vec<(&str, u64)>) -> GitHubRelease {
    GitHubRelease {
        tag_name: "v0.8.1".into(),
        body: None,
        published_at: None,
        assets: assets
            .into_iter()
            .map(|(name, size)| GitHubReleaseAsset {
                name: name.into(),
                browser_download_url: format!("https://example.com/{name}"),
                size,
            })
            .collect(),
    }
}

#[test]
fn runtime_versions_require_three_numeric_components() {
    for valid in ["2026.06.09", "1.0.0"] {
        assert!(validate_runtime_version(valid).is_ok());
    }
    for invalid in [
        "2026.06",
        "2026.06.09.1",
        "v2026.06.09",
        "2026.06.beta",
        "+1.2.3",
        "1.2.",
        "1.2.18446744073709551616",
        "２０２６.０６.０９",
    ] {
        assert!(
            validate_runtime_version(invalid).is_err(),
            "accepted {invalid}"
        );
        assert!(
            RuntimeTransaction::new(uuid::Uuid::new_v4().to_string(), invalid.into(), false)
                .is_err(),
            "accepted invalid transaction version {invalid}"
        );
    }
}

#[test]
fn stale_ytdlp_detection_uses_recommended_baseline() {
    assert!(is_ytdlp_stale("2026.07.04", MIN_RECOMMENDED_YTDLP_VERSION));
    assert!(!is_ytdlp_stale("2026.08.19", MIN_RECOMMENDED_YTDLP_VERSION));
    assert!(!is_ytdlp_stale("2026.09.01", MIN_RECOMMENDED_YTDLP_VERSION));
}

#[test]
fn version_probe_args_match_tool_cli_contracts() {
    assert_eq!(tool_version_args("yt-dlp"), &["--version"]);
    assert_eq!(tool_version_args("deno"), &["--version"]);
    assert_eq!(tool_version_args("ffmpeg"), &["-version"]);
    assert_eq!(tool_version_args("ffprobe"), &["-version"]);
}

#[test]
fn deno_absence_degrades_instead_of_blocking_downloads() {
    use DownloaderRuntimeState::{Ready, ReadyWithWarnings, RepairRequired};
    let mut tools: Vec<_> = REQUIRED_TOOLS
        .iter()
        .map(|spec| crate::models::DownloaderToolStatus {
            name: spec.name.to_owned(),
            required: spec.required,
            available: true,
            version: Some(MIN_RECOMMENDED_YTDLP_VERSION.into()),
            source: "bundled".into(),
            path: None,
            error: None,
        })
        .collect();
    assert_eq!(health::evaluate_tools(&tools, false).0, Ready);
    assert_eq!(health::evaluate_tools(&tools, true).0, RepairRequired);
    let deno = tools.iter_mut().find(|tool| tool.name == "deno").unwrap();
    assert!(!deno.required);
    deno.available = false;
    assert_eq!(health::evaluate_tools(&tools, false).0, ReadyWithWarnings);
    tools
        .iter_mut()
        .find(|tool| tool.name == "ffmpeg")
        .unwrap()
        .available = false;
    let (state, message) = health::evaluate_tools(&tools, false);
    assert_eq!(state, RepairRequired);
    assert!(message.contains("ffmpeg") && !message.contains("deno"));
}

#[test]
fn signed_descriptor_selects_one_exact_runtime_archive() {
    let mut release = release_with_assets(vec![
        ("nuclear-downloader-runtime-windows-x64.json", 100),
        ("nuclear-downloader-runtime-windows-x64.json.sig", 100),
        ("nuclear-downloader-runtime-2026.06.09-windows-x64.zip", 123),
        (
            "nuclear-downloader-runtime-2026.06.09-windows-x64.zip.sha256",
            100,
        ),
    ]);
    let (descriptor, signature) = select_runtime_descriptor_assets(&release).unwrap();
    assert!(descriptor.name.ends_with(".json"));
    assert!(signature.name.ends_with(".json.sig"));
    let selected = select_runtime_archive(
        &release,
        SignedRuntimeDescriptor {
            schema_version: 1,
            key_id: "key-1".into(),
            runtime_version: "2026.06.09".into(),
            platform: "windows-x64".into(),
            archive_name: "nuclear-downloader-runtime-2026.06.09-windows-x64.zip".into(),
            compressed_size: 123,
            sha256: "a".repeat(64),
            manifest_sha256: "b".repeat(64),
        },
        b"descriptor".to_vec(),
        b"signature".to_vec(),
    )
    .unwrap();
    assert_eq!(selected.version, "2026.06.09");
    assert!(selected.archive_name.ends_with(".zip"));

    release.assets[0].browser_download_url =
        "https://user:password@example.com/runtime.json".into();
    assert!(select_runtime_descriptor_assets(&release).is_err());
    assert_eq!(selected.archive_sha256, "a".repeat(64));
}

#[test]
fn runtime_descriptor_is_strict_and_binds_exact_archive_name() {
    let valid = br#"{"schemaVersion":1,"keyId":"release-key-1","runtimeVersion":"2026.06.09","platform":"windows-x64","archiveName":"nuclear-downloader-runtime-2026.06.09-windows-x64.zip","compressedSize":123,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","manifestSha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}"#;
    let descriptor = parse_runtime_descriptor(valid).unwrap();
    assert_eq!(descriptor.runtime_version, "2026.06.09");

    let wrong_name = br#"{"schemaVersion":1,"keyId":"release-key-1","runtimeVersion":"2026.06.09","platform":"windows-x64","archiveName":"other.zip","compressedSize":123,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","manifestSha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}"#;
    assert!(parse_runtime_descriptor(wrong_name).is_err());
    let unknown_field = br#"{"schemaVersion":1,"keyId":"release-key-1","runtimeVersion":"2026.06.09","platform":"windows-x64","archiveName":"nuclear-downloader-runtime-2026.06.09-windows-x64.zip","compressedSize":123,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","manifestSha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","extra":true}"#;
    assert!(parse_runtime_descriptor(unknown_field).is_err());
}

fn stored_runtime_zip(root: &Path, entries: &[&str]) -> PathBuf {
    let archive = root.join(format!("{}.zip", uuid::Uuid::new_v4()));
    let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for &name in entries {
        if name.ends_with('/') {
            zip.add_directory(name, options).unwrap();
        } else {
            zip.start_file(name, options).unwrap();
            zip.write_all(b"{}").unwrap();
        }
    }
    zip.finish().unwrap();
    archive
}

#[test]
fn runtime_zip_rejects_excessive_depth() {
    let root = unique_test_root("runtime-zip-depth");
    fs::create_dir_all(&root).unwrap();
    let archive = stored_runtime_zip(&root, &["one/two/three/four/five.exe"]);
    let staging = root.join("extracted");
    let error = extract_runtime_zip(&archive, &staging, &|| Ok(())).unwrap_err();
    assert!(error.to_string().contains("depth"));
    assert!(!staging.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn runtime_zip_observes_typed_cancellation() {
    let root = unique_test_root("runtime-zip-cancelled");
    fs::create_dir_all(&root).unwrap();
    let archive = stored_runtime_zip(&root, &["runtime-manifest.json"]);
    let staging = root.join("extracted");
    let error =
        extract_runtime_zip(&archive, &staging, &|| Err(UpdateRunError::Cancelled)).unwrap_err();
    assert!(matches!(error, UpdateRunError::Cancelled));
    assert!(!staging.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn runtime_zip_rejects_extreme_compression_ratio() {
    let root = unique_test_root("runtime-zip-ratio");
    fs::create_dir_all(&root).unwrap();
    let archive_path = root.join("runtime.zip");
    let file = File::create(&archive_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file(
        "payload.exe",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    zip.write_all(&vec![0_u8; 1024 * 1024]).unwrap();
    zip.finish().unwrap();

    let error =
        extract_runtime_zip(&archive_path, &root.join("extracted"), &|| Ok(())).unwrap_err();
    assert!(error.to_string().contains("compression-ratio"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn runtime_zip_rejects_case_collisions_and_file_directory_conflicts() {
    let root = unique_test_root("runtime-zip-collisions");
    fs::create_dir_all(&root).unwrap();

    for (first, second, message) in [
        (
            "TOOLS/tool.exe",
            "tools/TOOL.exe",
            "duplicate or case-colliding",
        ),
        ("tools", "tools/tool.exe", "file/directory path conflict"),
        ("tools/tool.exe", "TOOLS", "file/directory path conflict"),
    ] {
        let archive = stored_runtime_zip(&root, &["runtime-manifest.json", first, second]);
        let staging = root.join("extracted");
        let error = extract_runtime_zip(&archive, &staging, &|| Ok(())).unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
        assert!(!staging.exists());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn runtime_zip_requires_one_exact_root_manifest_and_new_staging() {
    let root = unique_test_root("runtime-zip-manifest");
    fs::create_dir_all(&root).unwrap();
    for entries in [
        &["runtime-manifest.json/", "nested/runtime-manifest.json"][..],
        &["nested/runtime-manifest.json"],
        &["runtime-manifest.json", "nested/runtime-manifest.json"],
    ] {
        let archive = stored_runtime_zip(&root, entries);
        let staging = root.join("invalid");
        let error = extract_runtime_zip(&archive, &staging, &|| Ok(())).unwrap_err();
        assert!(error
            .to_string()
            .contains("exactly one root runtime-manifest.json"));
        assert!(!staging.exists());
    }
    let valid_archive =
        stored_runtime_zip(&root, &["runtime-manifest.json", "bin/", "bin/tool.exe"]);
    let extracted = extract_runtime_zip(&valid_archive, &root.join("fresh"), &|| Ok(())).unwrap();
    assert_eq!(fs::read(extracted.join("bin/tool.exe")).unwrap(), b"{}");
    let staging = root.join("existing-staging");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("sentinel.txt"), b"keep").unwrap();
    let error = extract_runtime_zip(&valid_archive, &staging, &|| Ok(())).unwrap_err();
    assert!(error.to_string().contains("refusing to overwrite"));
    assert_eq!(fs::read(staging.join("sentinel.txt")).unwrap(), b"keep");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn runtime_paths_reject_windows_reserved_device_stems() {
    for reserved in [
        "CON",
        "con.txt",
        "PRN.exe",
        "AUX",
        "NUL.json",
        "COM1.exe",
        "com9.data",
        "LPT1",
        "lpt9.exe",
    ] {
        assert!(
            normalize_runtime_archive_path(Path::new(reserved)).is_err(),
            "accepted {reserved}"
        );
        assert!(
            validate_relative_manifest_path(reserved).is_err(),
            "accepted manifest path {reserved}"
        );
    }
    for allowed in ["console.exe", "com0.exe", "com10.exe", "lpt0.exe"] {
        assert!(normalize_runtime_archive_path(Path::new(allowed)).is_ok());
    }
}

#[test]
fn abandoned_runtime_cleanup_requires_uuid_and_owner_marker() {
    let root = unique_test_root("runtime-cleanup");
    let updates = root.join(".updates");
    let owned = updates.join("550e8400-e29b-41d4-a716-446655440000");
    let unowned = updates.join("not-owned");
    let protected_id = "620a3711-0dae-460a-b57b-8fc263848ccc";
    let protected = updates.join(protected_id.to_ascii_uppercase());
    for directory in [&owned, &protected, &unowned] {
        fs::create_dir_all(directory).unwrap();
        fs::write(
            directory.join(RUNTIME_UPDATE_OWNER_MARKER),
            b"schemaVersion=1\n",
        )
        .unwrap();
        fs::write(directory.join("data.bin"), b"keep").unwrap();
    }
    let protected_ids = std::collections::HashSet::from([protected_id.to_owned()]);
    cleanup_abandoned_runtime_updates_at(&updates, &protected_ids).unwrap();
    assert_eq!(fs::read(protected.join("data.bin")).unwrap(), b"keep");
    assert!(!owned.exists());
    assert!(unowned.exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn oversized_runtime_update_owner_marker_is_not_owned() {
    let root = unique_test_root("runtime-update-marker-bounded");
    fs::create_dir_all(&root).unwrap();
    let marker = root.join(RUNTIME_UPDATE_OWNER_MARKER);
    fs::write(&marker, b"schemaVersion=1\n").unwrap();
    assert!(workspace::runtime_update_work_root_is_owned(&root));

    fs::write(&marker, b"schemaVersion=1\nextra").unwrap();
    assert!(!workspace::runtime_update_work_root_is_owned(&root));
    assert_eq!(fs::read(&marker).unwrap(), b"schemaVersion=1\nextra");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn abandoned_runtime_cleanup_preserves_oversized_marker_and_continues() {
    let root = unique_test_root("runtime-cleanup-oversized-marker");
    let updates = root.join(".updates");
    let oversized = updates.join("550e8400-e29b-41d4-a716-446655440000");
    let owned = updates.join("550e8400-e29b-41d4-a716-446655440001");
    fs::create_dir_all(&oversized).unwrap();
    fs::create_dir_all(&owned).unwrap();
    fs::write(
        oversized.join(RUNTIME_UPDATE_OWNER_MARKER),
        b"schemaVersion=1\nextra",
    )
    .unwrap();
    fs::write(
        owned.join(RUNTIME_UPDATE_OWNER_MARKER),
        b"schemaVersion=1\n",
    )
    .unwrap();

    cleanup_abandoned_runtime_updates_at(&updates, &std::collections::HashSet::new()).unwrap();
    assert!(oversized.exists());
    assert!(!owned.exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn removal_refuses_and_preserves_oversized_runtime_update_marker() {
    let root = unique_test_root("runtime-remove-oversized-marker");
    let work = root.join("550e8400-e29b-41d4-a716-446655440000");
    fs::create_dir_all(&work).unwrap();
    fs::write(
        work.join(RUNTIME_UPDATE_OWNER_MARKER),
        b"schemaVersion=1\nextra",
    )
    .unwrap();

    let error = workspace::remove_owned_runtime_update_dir(&work).unwrap_err();
    assert!(error.contains("exact ownership marker"));
    assert!(work.exists());
    assert_eq!(
        fs::read(work.join(RUNTIME_UPDATE_OWNER_MARKER)).unwrap(),
        b"schemaVersion=1\nextra"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn managed_runtime_integrity_is_verified_before_trust() {
    let root = unique_test_root("runtime-integrity");
    let runtime_dir = write_test_runtime_tree(&root, "2026.06.09", false, true);
    assert!(discover_managed_runtime_at(&root, true).unwrap().is_some());

    fs::write(runtime_dir.join("yt-dlp.exe"), b"tampered").unwrap();
    let error = discover_managed_runtime_at(&root, true).unwrap_err();
    assert!(error.contains("checksum mismatch"));
    fs::write(runtime_dir.join("yt-dlp.exe"), []).unwrap();
    assert!(discover_managed_runtime_at(&root, false).is_err());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn marker_owned_runtime_requires_signed_auth_contract() {
    let root = unique_test_root("runtime-auth-required");
    write_test_runtime_tree(&root, "2026.06.09", true, true);
    let error = discover_managed_runtime_at(&root, true).unwrap_err();
    assert!(error.contains("installed runtime descriptor"));

    let dir = root.join("2026.06.09");
    let marker = dir.join(manifest::RUNTIME_INSTALL_OWNER_MARKER);
    fs::write(&marker, b"incomplete").unwrap();
    assert!(discover_managed_runtime_at(&root, false).is_err());
    fs::remove_file(marker).unwrap();
    for name in [RUNTIME_AUTH_DESCRIPTOR, RUNTIME_AUTH_SIGNATURE] {
        fs::write(dir.join(name), b"incomplete").unwrap();
        assert!(discover_managed_runtime_at(&root, false).is_err());
        fs::remove_file(dir.join(name)).unwrap();
    }
    let _ = fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn runtime_tool_lease_denies_mutation_and_rehashes_before_use() {
    let root = unique_test_root("runtime-tool-lease");
    fs::create_dir_all(&root).unwrap();
    let path = root.join("yt-dlp.exe");
    let replacement = root.join("replacement.exe");
    fs::write(&path, b"trusted-runtime-tool").unwrap();
    fs::write(&replacement, b"malicious-runtime!!").unwrap();
    let hash = format!("{:x}", Sha256::digest(b"trusted-runtime-tool"));

    let lease = open_verified_tool_file(&path, Some(&hash)).unwrap();
    assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
    assert!(fs::rename(&replacement, &path).is_err());
    drop(lease);

    fs::write(&path, b"tampered-runtime-tool").unwrap();
    assert!(open_verified_tool_file(&path, Some(&hash)).is_err());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn marker_owned_runtime_requires_current_pointer() {
    let root = unique_test_root("runtime-pointer-required");
    write_test_runtime_tree(&root, "2026.06.09", true, false);
    let error = discover_managed_runtime_at(&root, true).unwrap_err();
    assert!(error.contains("current.json is missing"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn managed_runtime_pointer_rejects_content_beyond_its_read_limit() {
    let root = unique_test_root("runtime-pointer-bounded");
    write_test_runtime_tree(&root, "2026.06.09", false, true);
    fs::write(
        root.join(RUNTIME_CURRENT_POINTER),
        vec![b'x'; manifest::RUNTIME_MANIFEST_LIMIT as usize + 1],
    )
    .unwrap();

    let error = discover_managed_runtime_at(&root, true).unwrap_err();
    assert!(error.contains("managed runtime pointer") && error.contains("no larger than 64 KiB"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn runtime_manifest_rejects_content_beyond_its_read_limit() {
    let root = unique_test_root("runtime-manifest-bounded");
    let runtime_dir = write_test_runtime_tree(&root, "2026.06.09", false, false);
    fs::write(
        runtime_dir.join("runtime-manifest.json"),
        vec![b'x'; manifest::RUNTIME_MANIFEST_LIMIT as usize + 1],
    )
    .unwrap();

    let error = validate_manifest_at(&runtime_dir, false).unwrap_err();
    assert!(error.contains("no larger than 64 KiB"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn regular_runtime_file_reader_rejects_content_beyond_limit() {
    let root = unique_test_root("runtime-regular-file-bounded");
    fs::create_dir_all(&root).unwrap();
    let path = root.join("descriptor.json");
    fs::write(&path, b"12345").unwrap();

    let error = manifest::read_regular_bounded_file(&path, 4, "fixture descriptor").unwrap_err();
    assert!(error.contains("no larger than 4 bytes"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn installed_runtime_owner_marker_rejects_oversized_content_without_mutation() {
    let root = unique_test_root("runtime-install-marker-bounded");
    let version = "2026.06.09";
    let runtime_dir = write_test_runtime_tree(&root, version, true, false);
    assert!(installed_runtime_is_owned(&runtime_dir, version).unwrap());
    let marker = runtime_dir.join(manifest::RUNTIME_INSTALL_OWNER_MARKER);
    let oversized = format!("schemaVersion=1\nruntimeVersion={version}\nextra");
    fs::write(&marker, oversized.as_bytes()).unwrap();

    assert!(!installed_runtime_is_owned(&runtime_dir, version).unwrap());
    let damaged = discover_managed_runtime_at(&root, false);
    assert_eq!(fs::read(&marker).unwrap(), oversized.as_bytes());
    assert!(damaged.is_err(), "damaged install was treated as legacy");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn unmarked_legacy_runtime_has_a_bounded_migration_path() {
    let root = unique_test_root("runtime-legacy-migration");
    for version in ["2026.6.8", "2026.06.09", "2026.5.30"] {
        write_test_runtime_tree(&root, version, false, false);
    }
    let discovered = discover_managed_runtime_at(&root, true)
        .unwrap()
        .expect("legacy runtime");
    assert_eq!(discovered.1.runtime_version, "2026.06.09");
    let _ = fs::remove_dir_all(root);
}

fn unique_test_root(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "nuclear-{label}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn write_test_runtime_tree(
    root: &Path,
    version: &str,
    write_marker: bool,
    write_pointer: bool,
) -> PathBuf {
    let runtime_dir = root.join(version);
    fs::create_dir_all(&runtime_dir).unwrap();
    let mut manifest_tools = Vec::new();
    for tool in ["yt-dlp", "ffmpeg", "ffprobe"] {
        let bytes = format!("{tool}-fixture");
        fs::write(runtime_dir.join(format!("{tool}.exe")), bytes.as_bytes()).unwrap();
        manifest_tools.push(format!(
            r#"{{"name":"{tool}","version":"1.0.0","path":"{tool}.exe","sha256":"{:x}"}}"#,
            Sha256::digest(bytes.as_bytes())
        ));
    }
    fs::write(
            runtime_dir.join("runtime-manifest.json"),
            format!(
                r#"{{"schemaVersion":1,"runtimeVersion":"{version}","platform":"windows-x64","tools":[{}]}}"#,
                manifest_tools.join(",")
            ),
        )
        .unwrap();
    if write_marker {
        write_runtime_install_marker(&runtime_dir, version).unwrap();
    }
    if write_pointer {
        fs::write(
            root.join(RUNTIME_CURRENT_POINTER),
            serde_json::to_vec(&RuntimeCurrentPointer {
                schema_version: 1,
                runtime_version: version.to_string(),
            })
            .unwrap(),
        )
        .unwrap();
    }
    runtime_dir
}

const PHASE4_FIXTURE_VERSION: &str = test_support::FIXTURE_VERSION;
const PHASE4_FIXTURE_DESCRIPTOR: &str = test_support::FIXTURE_DESCRIPTOR;
const PHASE4_FIXTURE_SIGNATURE: &str = test_support::FIXTURE_SIGNATURE;

fn verify_phase4_fixture_signature(
    key_id: &str,
    bytes: &[u8],
    signature_bytes: &[u8],
) -> Result<(), String> {
    test_support::verify_fixture_signature(key_id, bytes, signature_bytes)
}

fn write_phase4_signed_runtime_fixture(root: &Path) -> PathBuf {
    test_support::write_fixture(root).unwrap()
}

#[test]
fn validates_runtime_manifest_and_tool_hashes() {
    let root = std::env::temp_dir().join(format!(
        "nuclear-runtime-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();

    let tools = ["yt-dlp", "ffmpeg", "ffprobe", "deno"];
    let mut manifest_tools = Vec::new();
    for tool in tools {
        let path = root.join(format!("{tool}.exe"));
        fs::write(&path, tool.as_bytes()).unwrap();
        let hash = format!("{:x}", Sha256::digest(tool.as_bytes()));
        manifest_tools.push(format!(
            r#"{{"name":"{tool}","version":"1.0.0","path":"{tool}.exe","sha256":"{hash}"}}"#
        ));
    }

    fs::write(
            root.join("runtime-manifest.json"),
            format!(
                r#"{{"schemaVersion":1,"runtimeVersion":"2026.06.09","platform":"windows-x64","tools":[{}]}}"#,
                manifest_tools.join(",")
            ),
        )
        .unwrap();

    let manifest = validate_manifest_at(&root, true).unwrap();
    assert_eq!(manifest.runtime_version, "2026.06.09");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn runtime_manifest_allows_optional_deno_to_be_absent() {
    let root = std::env::temp_dir().join(format!(
        "nuclear-runtime-no-deno-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();

    let mut manifest_tools = Vec::new();
    for tool in ["yt-dlp", "ffmpeg", "ffprobe"] {
        let path = root.join(format!("{tool}.exe"));
        fs::write(&path, tool.as_bytes()).unwrap();
        let hash = format!("{:x}", Sha256::digest(tool.as_bytes()));
        manifest_tools.push(format!(
            r#"{{"name":"{tool}","version":"1.0.0","path":"{tool}.exe","sha256":"{hash}"}}"#
        ));
    }
    fs::write(
            root.join("runtime-manifest.json"),
            format!(
                r#"{{"schemaVersion":1,"runtimeVersion":"2026.06.09","platform":"windows-x64","tools":[{}]}}"#,
                manifest_tools.join(",")
            ),
        )
        .unwrap();

    assert!(validate_manifest_at(&root, true).is_ok());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn runtime_manifest_rejects_missing_schema_version() {
    let root = unique_test_root("runtime-no-schema");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("runtime-manifest.json"),
        r#"{"runtimeVersion":"2026.06.09","platform":"windows-x64","tools":[]}"#,
    )
    .unwrap();
    let error = validate_manifest_at(&root, false).unwrap_err();
    assert!(error.contains("schema version 0"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn runtime_manifest_rejects_unknown_manifest_and_tool_fields() {
    let unknown_manifest = r#"{"schemaVersion":1,"runtimeVersion":"2026.06.09","platform":"windows-x64","tools":[],"unexpected":true}"#;
    assert!(serde_json::from_str::<RuntimeManifest>(unknown_manifest).is_err());

    let unknown_tool = r#"{"schemaVersion":1,"runtimeVersion":"2026.06.09","platform":"windows-x64","tools":[{"name":"yt-dlp","version":"1.0.0","path":"yt-dlp.exe","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","unexpected":true}]}"#;
    assert!(serde_json::from_str::<RuntimeManifest>(unknown_tool).is_err());
}

#[cfg(windows)]
#[test]
fn runtime_manifest_rejects_a_reparse_runtime_root() {
    let root = unique_test_root("runtime-reparse-root");
    let actual = root.join("actual");
    let linked = root.join("linked");
    fs::create_dir_all(&actual).unwrap();
    crate::windows_file::test_directory_link(&actual, &linked);
    let error = validate_manifest_at(&linked, false).unwrap_err();
    assert!(error.contains("reparse point"));
    fs::remove_dir(&actual).unwrap();
    let broken = ensure_no_reparse_components(&linked.join("missing"));
    fs::remove_dir(&linked).unwrap();
    assert!(broken.unwrap_err().contains("reparse point"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn atomic_runtime_promotion_restores_existing_destination_on_publish_failure() {
    let root = unique_test_root("runtime-promote-failure");
    fs::create_dir_all(&root).unwrap();
    let mut transaction = RuntimeTransaction::new(
        uuid::Uuid::new_v4().to_string(),
        "2026.06.09".to_string(),
        true,
    )
    .unwrap();
    let paths = transaction.paths(&root);
    fs::create_dir_all(&paths.final_dir).unwrap();
    fs::write(paths.final_dir.join("marker.txt"), "original").unwrap();

    let result = promote_runtime_atomically(&root, &mut transaction);

    assert!(result.is_err());
    assert_eq!(
        fs::read_to_string(paths.final_dir.join("marker.txt")).unwrap(),
        "original"
    );
    assert!(!paths.backup.exists());
    assert!(runtime_transaction::load(&root).unwrap().is_none());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn runtime_retention_preserves_manual_copies_and_unfinished_transactions() {
    let root = unique_test_root("runtime-retention");
    let previous = write_test_runtime_tree(&root, "2.0.0", true, false);
    let old = write_test_runtime_tree(&root, "1.0.0", true, false);
    let active = write_test_runtime_tree(&root, "3.0.0", true, true);
    let copy = |name: &str| {
        let source = write_test_runtime_tree(&root, "1.1.0", true, false);
        let path = root.join(name);
        fs::rename(source, &path).unwrap();
        path
    };
    let manual = copy(".backup-my-runtime");
    let mismatch = copy(&format!(".backup-1.2.0-{}", uuid::Uuid::new_v4()));
    let transaction = runtime_transaction::RuntimeTransaction::new(
        uuid::Uuid::new_v4().to_string(),
        "1.1.0".into(),
        true,
    )
    .unwrap();
    let backup = transaction.paths(&root).backup;
    copy(backup.file_name().unwrap().to_str().unwrap());
    runtime_transaction::store(&root, &transaction).unwrap();
    promotion::prune_runtime_versions(&root, "3.0.0").unwrap();
    assert!(manual.exists() && mismatch.exists());
    assert!(backup.exists() && old.exists());

    runtime_transaction::clear(&root).unwrap();
    promotion::prune_runtime_versions(&root, "3.0.0").unwrap();
    assert!(manual.exists() && mismatch.exists());
    assert!(active.exists() && previous.exists());
    assert!(!backup.exists() && !old.exists());
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn verified_candidate_publication_uses_the_transaction_and_refreshes_its_cache() {
    let root = unique_test_root("runtime-publisher-entry");
    let managed_root = root.join("managed");
    let id = uuid::Uuid::new_v4();
    let workspace = UpdateWorkspace::create(managed_root.clone(), id).unwrap();
    let update_id = workspace.id.clone();
    let work_root = workspace.path.clone();
    assert!(UpdateWorkspace::create(managed_root.clone(), id).is_err());
    assert!(workspace::runtime_update_work_root_is_owned(&work_root));
    let fixture_dir = write_phase4_signed_runtime_fixture(&work_root);
    let candidate_dir = work_root.join("extracted");
    fs::rename(&fixture_dir, &candidate_dir).unwrap();
    fs::remove_file(work_root.join(RUNTIME_CURRENT_POINTER)).unwrap();
    let cache = RuntimeCache::new();
    let lifecycle = crate::lifecycle::LifecycleCoordinator::new(1, 1, 1);
    let (_tracked, context) = lifecycle
        .register_update(
            update_id.clone(),
            crate::models::OperationKind::RuntimeUpdate,
        )
        .unwrap();

    // Exercise the same preparation as a downloaded archive, starting with
    // the unpacked manifest and tools, before any install records exist.
    let descriptor = parse_runtime_descriptor(PHASE4_FIXTURE_DESCRIPTOR.as_bytes()).unwrap();
    let release = release_with_assets(vec![(&descriptor.archive_name, descriptor.compressed_size)]);
    let selection = select_runtime_archive(
        &release,
        descriptor,
        PHASE4_FIXTURE_DESCRIPTOR.as_bytes().to_vec(),
        PHASE4_FIXTURE_SIGNATURE.as_bytes().to_vec(),
    )
    .unwrap();
    for name in [
        RUNTIME_AUTH_DESCRIPTOR,
        RUNTIME_AUTH_SIGNATURE,
        manifest::RUNTIME_INSTALL_OWNER_MARKER,
    ] {
        fs::remove_file(candidate_dir.join(name)).unwrap();
    }
    let tool = candidate_dir.join("yt-dlp.exe");
    let original = fs::read(&tool).unwrap();
    fs::write(&tool, b"partial").unwrap();
    let prepare = || {
        prepare_extracted_runtime(
            &candidate_dir,
            &selection,
            &context,
            verify_phase4_fixture_signature,
        )
    };
    assert!(prepare().is_err());
    assert!(!candidate_dir
        .join(manifest::RUNTIME_INSTALL_OWNER_MARKER)
        .exists());
    assert!(!candidate_dir.join(RUNTIME_AUTH_DESCRIPTOR).exists());
    fs::write(&tool, original).unwrap();
    prepare().unwrap();

    let outcome = publish_verified_candidate_with_cache(
        RuntimePublicationRequest {
            managed_root: managed_root.clone(),
            candidate_dir,
            update_id,
            runtime_version: PHASE4_FIXTURE_VERSION.to_string(),
            bundled_root: None,
            signature_verifier: verify_phase4_fixture_signature,
        },
        &context,
        &cache,
    )
    .await
    .unwrap();

    assert_eq!(outcome.installed_version, PHASE4_FIXTURE_VERSION);
    assert!(outcome.warnings.is_empty());
    assert!(runtime_transaction::load(&managed_root).unwrap().is_none());
    workspace.finish().unwrap();
    assert!(!work_root.exists());
    let cached = cache.get_initialized().unwrap().unwrap();
    assert_eq!(
        cached.runtime_version.as_deref(),
        Some(PHASE4_FIXTURE_VERSION)
    );
    drop(cached);
    cache.begin_mutation().await.publish(Ok(None));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn locked_runtime_pointer_rolls_back_and_immediately_restores_verified_tools() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    let root = unique_test_root("runtime-pointer-locked");
    let workspace = UpdateWorkspace::create(root.clone(), uuid::Uuid::new_v4()).unwrap();
    let original = write_phase4_signed_runtime_fixture(&root);
    fs::write(original.join("previous"), b"keep").unwrap();
    let candidate = workspace.path.join("extracted");
    fs::rename(
        write_phase4_signed_runtime_fixture(&workspace.path),
        &candidate,
    )
    .unwrap();
    let cache = RuntimeCache::new();
    drop(
        initialize_runtime_cache_at(
            &cache,
            root.clone(),
            None,
            verify_phase4_fixture_signature,
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap(),
    );
    let coordinator = crate::lifecycle::LifecycleCoordinator::new(1, 1, 1);
    let (_tracked, context) = coordinator
        .register_update(
            workspace.id.clone(),
            crate::models::OperationKind::RuntimeUpdate,
        )
        .unwrap();
    let publish = || {
        publish_verified_candidate_with_cache(
            RuntimePublicationRequest {
                managed_root: root.clone(),
                candidate_dir: candidate.clone(),
                update_id: workspace.id.clone(),
                runtime_version: PHASE4_FIXTURE_VERSION.into(),
                bundled_root: None,
                signature_verifier: verify_phase4_fixture_signature,
            },
            &context,
            &cache,
        )
    };
    let pending =
        RuntimeTransaction::new(uuid::Uuid::new_v4().to_string(), "1.0.1".into(), false).unwrap();
    runtime_transaction::store(&root, &pending).unwrap();
    assert!(matches!(publish().await, Err(UpdateRunError::Failed(_))));
    assert_eq!(runtime_transaction::load(&root).unwrap(), Some(pending));
    runtime_transaction::clear(&root).unwrap();

    let reader = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(root.join(RUNTIME_CURRENT_POINTER))
        .unwrap();
    let result = publish().await;
    drop(reader);
    assert!(
        matches!(result, Err(UpdateRunError::Failed(ref e)) if e.summary.contains("runtime pointer"))
    );
    assert_eq!(fs::read(original.join("previous")).unwrap(), b"keep");
    assert!(candidate.is_dir());
    assert!(runtime_transaction::load(&root).unwrap().is_none());
    let lease = resolve_tool_lease_from_cache("yt-dlp", &cache, false)
        .unwrap()
        .unwrap();
    assert_eq!(
        lease.path().canonicalize().unwrap(),
        original.join("yt-dlp.exe").canonicalize().unwrap()
    );
    drop(lease);

    assert!(publish().await.unwrap().warnings.is_empty());
    assert!(!original.join("previous").exists());
    assert!(!candidate.exists());
    assert!(runtime_transaction::load(&root).unwrap().is_none());
    workspace.finish().unwrap();
    cache.begin_mutation().await.publish(Ok(None));
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn cancellation_while_waiting_for_cache_does_not_publish_a_transaction_record() {
    let root = unique_test_root("runtime-publisher-cancel-before-record");
    let managed_root = root.join("managed");
    fs::create_dir_all(&managed_root).unwrap();
    let update_id = uuid::Uuid::new_v4().to_string();
    let cache = RuntimeCache::new();
    let held = cache
        .get_or_initialize(|| async {
            Ok(Some(VerifiedRuntimeSnapshot {
                runtime_dir: None,
                runtime_version: None,
                source: "test".into(),
                tools: HashMap::new(),
            }))
        })
        .await
        .unwrap()
        .unwrap();
    let lifecycle = crate::lifecycle::LifecycleCoordinator::new(1, 1, 1);
    let (_tracked, context) = lifecycle
        .register_update(
            update_id.clone(),
            crate::models::OperationKind::RuntimeUpdate,
        )
        .unwrap();
    let publication = publish_verified_candidate_with_cache(
        RuntimePublicationRequest {
            managed_root: managed_root.clone(),
            candidate_dir: managed_root
                .join(".updates")
                .join(&update_id)
                .join("extracted"),
            update_id: update_id.clone(),
            runtime_version: PHASE4_FIXTURE_VERSION.to_string(),
            bundled_root: None,
            signature_verifier: verify_phase4_fixture_signature,
        },
        &context,
        &cache,
    );
    tokio::pin!(publication);

    assert!(
        tokio::time::timeout(Duration::from_millis(50), publication.as_mut())
            .await
            .is_err()
    );
    assert!(runtime_transaction::load(&managed_root).unwrap().is_none());
    assert_eq!(
        lifecycle.cancel_update(&update_id).unwrap(),
        crate::lifecycle::UpdateCancellation::Requested
    );
    assert!(matches!(publication.await, Err(UpdateRunError::Cancelled)));
    assert!(context.child_cancellation_token().is_cancelled());
    assert!(runtime_transaction::load(&managed_root).unwrap().is_none());

    drop(held);
    cache.begin_mutation().await.publish(Ok(None));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn corrupted_marker_owned_same_version_is_authorized_for_repair() {
    let root = unique_test_root("runtime-same-version-repair");
    let version = "2026.06.09";
    let runtime_dir = write_test_runtime_tree(&root, version, true, false);
    fs::write(runtime_dir.join("yt-dlp.exe"), b"corrupted").unwrap();

    assert!(validate_manifest_at(&runtime_dir, true).is_err());
    assert!(authorize_runtime_replacement(&runtime_dir, version).unwrap());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn unowned_same_version_directory_is_preserved() {
    let root = unique_test_root("runtime-unowned-preserved");
    let runtime_dir = root.join("2026.06.09");
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::write(runtime_dir.join("sentinel.txt"), b"keep").unwrap();

    assert!(authorize_runtime_replacement(&runtime_dir, "2026.06.09").is_err());
    assert_eq!(fs::read(runtime_dir.join("sentinel.txt")).unwrap(), b"keep");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn runtime_publication_rollback_restores_previous_directory() {
    let root = unique_test_root("runtime-publication-rollback");
    let final_dir = root.join("2026.06.09");
    let candidate_dir = root.join("candidate");
    let backup_dir = root.join("backup");
    fs::create_dir_all(&final_dir).unwrap();
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(final_dir.join("payload.txt"), "new").unwrap();
    fs::write(backup_dir.join("payload.txt"), "previous").unwrap();

    rollback_runtime_promotion(&candidate_dir, &final_dir, &backup_dir, true).unwrap();

    assert_eq!(
        fs::read_to_string(final_dir.join("payload.txt")).unwrap(),
        "previous"
    );
    assert_eq!(
        fs::read_to_string(candidate_dir.join("payload.txt")).unwrap(),
        "new"
    );
    assert!(!backup_dir.exists());
    let _ = fs::remove_dir_all(root);
}

fn write_recovery_fixture(path: &Path, version: &str, payload: &str) {
    fs::create_dir_all(path).unwrap();
    fs::write(path.join("valid"), b"yes").unwrap();
    fs::write(path.join("payload.txt"), payload).unwrap();
    write_runtime_install_marker(path, version).unwrap();
}

fn recovery_fixture_is_valid(path: &Path, version: &str) -> bool {
    installed_runtime_is_owned(path, version).ok() == Some(true)
        && fs::read(path.join("valid")).ok().as_deref() == Some(b"yes")
}

#[test]
fn recovery_is_idempotent_after_every_durable_checkpoint() {
    for checkpoint in [
        RuntimeTransactionCheckpoint::CandidateVerified,
        RuntimeTransactionCheckpoint::OldMoved,
        RuntimeTransactionCheckpoint::NewPublished,
        RuntimeTransactionCheckpoint::CurrentPointerCommitted,
        RuntimeTransactionCheckpoint::BackupCleaned,
    ] {
        let root = unique_test_root("runtime-checkpoint-recovery");
        fs::create_dir_all(&root).unwrap();
        let mut transaction = RuntimeTransaction::new(
            uuid::Uuid::new_v4().to_string(),
            "2026.06.09".to_string(),
            true,
        )
        .unwrap();
        transaction.set_checkpoint(checkpoint);
        let paths = transaction.paths(&root);
        fs::create_dir_all(&paths.work_root).unwrap();
        fs::write(
            paths.work_root.join(RUNTIME_UPDATE_OWNER_MARKER),
            b"schemaVersion=1\n",
        )
        .unwrap();
        match checkpoint {
            RuntimeTransactionCheckpoint::CandidateVerified => {
                write_recovery_fixture(&paths.final_dir, &transaction.runtime_version, "previous");
                write_recovery_fixture(&paths.candidate, &transaction.runtime_version, "candidate");
            }
            RuntimeTransactionCheckpoint::OldMoved => {
                write_recovery_fixture(&paths.backup, &transaction.runtime_version, "previous");
                write_recovery_fixture(&paths.candidate, &transaction.runtime_version, "candidate");
            }
            RuntimeTransactionCheckpoint::NewPublished
            | RuntimeTransactionCheckpoint::CurrentPointerCommitted => {
                write_recovery_fixture(&paths.backup, &transaction.runtime_version, "previous");
                write_recovery_fixture(&paths.final_dir, &transaction.runtime_version, "candidate");
            }
            RuntimeTransactionCheckpoint::BackupCleaned => {
                write_recovery_fixture(&paths.final_dir, &transaction.runtime_version, "candidate");
            }
        }
        if checkpoint == RuntimeTransactionCheckpoint::CurrentPointerCommitted
            || checkpoint == RuntimeTransactionCheckpoint::BackupCleaned
        {
            fs::write(
                root.join(RUNTIME_CURRENT_POINTER),
                serde_json::to_vec(&RuntimeCurrentPointer {
                    schema_version: 1,
                    runtime_version: transaction.runtime_version.clone(),
                })
                .unwrap(),
            )
            .unwrap();
        }
        runtime_transaction::store(&root, &transaction).unwrap();

        let validations = std::cell::Cell::new(0);
        let validate = |path: &Path, version: &str| {
            validations.set(validations.get() + 1);
            recovery_fixture_is_valid(path, version)
        };
        recover_runtime_update_transaction_at(&root, &validate).unwrap();
        recover_runtime_update_transaction_at(&root, &validate).unwrap();
        let expected = match checkpoint {
            RuntimeTransactionCheckpoint::CandidateVerified
            | RuntimeTransactionCheckpoint::OldMoved => 2,
            _ => 1,
        };
        assert_eq!(validations.get(), expected, "{checkpoint:?}");

        assert_eq!(
            fs::read_to_string(paths.final_dir.join("payload.txt")).unwrap(),
            "candidate"
        );
        assert!(!paths.backup.exists());
        assert!(runtime_transaction::load(&root).unwrap().is_none());
        let pointer: RuntimeCurrentPointer =
            serde_json::from_slice(&fs::read(root.join(RUNTIME_CURRENT_POINTER)).unwrap()).unwrap();
        assert_eq!(pointer.runtime_version, transaction.runtime_version);
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn recovery_preserves_a_committed_runtime_when_unexpected_staging_reappears() {
    let root = unique_test_root("runtime-recovery-conflict");
    let mut transaction =
        RuntimeTransaction::new(uuid::Uuid::new_v4().to_string(), "2026.06.09".into(), true)
            .unwrap();
    transaction.set_checkpoint(RuntimeTransactionCheckpoint::CurrentPointerCommitted);
    let paths = transaction.paths(&root);
    fs::create_dir_all(&paths.candidate).unwrap();
    fs::write(paths.candidate.join("unrelated"), "keep").unwrap();
    write_recovery_fixture(&paths.backup, &transaction.runtime_version, "previous");
    write_recovery_fixture(&paths.final_dir, &transaction.runtime_version, "committed");
    promotion::write_current_pointer(&root, &transaction.runtime_version).unwrap();
    runtime_transaction::store(&root, &transaction).unwrap();
    let result = recover_runtime_update_transaction_at(&root, &recovery_fixture_is_valid);
    assert_eq!(
        fs::read_to_string(paths.final_dir.join("payload.txt")).unwrap(),
        "committed"
    );
    assert_eq!(
        fs::read_to_string(paths.backup.join("payload.txt")).unwrap(),
        "previous"
    );
    assert_eq!(
        fs::read_to_string(paths.candidate.join("unrelated")).unwrap(),
        "keep"
    );
    assert!(result.is_err());
    assert!(runtime_transaction::protected_update_ids(&root)
        .unwrap()
        .contains(&transaction.update_id));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn recovery_restores_a_verified_backup_and_retains_the_damaged_installation() {
    let root = unique_test_root("runtime-recovery-backup");
    let mut transaction =
        RuntimeTransaction::new(uuid::Uuid::new_v4().to_string(), "2026.06.09".into(), true)
            .unwrap();
    transaction.set_checkpoint(RuntimeTransactionCheckpoint::NewPublished);
    let paths = transaction.paths(&root);
    let version = &transaction.runtime_version;
    write_recovery_fixture(&paths.backup, version, "previous");
    write_recovery_fixture(&paths.final_dir, version, "damaged");
    fs::remove_file(paths.final_dir.join("valid")).unwrap();
    runtime_transaction::store(&root, &transaction).unwrap();

    recover_runtime_update_transaction_at(&root, &recovery_fixture_is_valid).unwrap();
    let quarantine = root.join(format!(
        ".runtime-quarantine-{version}-{}",
        transaction.update_id
    ));
    assert_eq!(
        fs::read_to_string(quarantine.join("payload.txt")).unwrap(),
        "damaged"
    );
    assert_eq!(
        fs::read_to_string(paths.final_dir.join("payload.txt")).unwrap(),
        "previous"
    );
    assert!(runtime_transaction::load(&root).unwrap().is_none());
    assert!(root.join(RUNTIME_CURRENT_POINTER).is_file());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn recovery_resumes_after_rollback_succeeds_but_journal_clear_fails() {
    let root = unique_test_root("runtime-rollback-journal-retained");
    fs::create_dir_all(&root).unwrap();
    let mut transaction = RuntimeTransaction::new(
        uuid::Uuid::new_v4().to_string(),
        "2026.06.09".to_string(),
        true,
    )
    .unwrap();
    transaction.set_checkpoint(RuntimeTransactionCheckpoint::OldMoved);
    let paths = transaction.paths(&root);
    fs::create_dir_all(&paths.work_root).unwrap();
    fs::write(
        paths.work_root.join(RUNTIME_UPDATE_OWNER_MARKER),
        b"schemaVersion=1\n",
    )
    .unwrap();
    write_recovery_fixture(&paths.final_dir, &transaction.runtime_version, "previous");
    write_recovery_fixture(&paths.candidate, &transaction.runtime_version, "candidate");
    runtime_transaction::store(&root, &transaction).unwrap();

    recover_runtime_update_transaction_at(&root, &recovery_fixture_is_valid).unwrap();

    assert_eq!(
        fs::read_to_string(paths.final_dir.join("payload.txt")).unwrap(),
        "candidate"
    );
    assert!(runtime_transaction::load(&root).unwrap().is_none());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn quarantined_transaction_remains_fail_closed_and_preserves_unowned_directory() {
    let root = unique_test_root("runtime-quarantine-preservation");
    fs::create_dir_all(&root).unwrap();
    let transaction = RuntimeTransaction::new(
        uuid::Uuid::new_v4().to_string(),
        "2026.06.09".to_string(),
        false,
    )
    .unwrap();
    let paths = transaction.paths(&root);
    fs::create_dir_all(&paths.work_root).unwrap();
    fs::write(
        paths.work_root.join(RUNTIME_UPDATE_OWNER_MARKER),
        b"schemaVersion=1\n",
    )
    .unwrap();
    write_recovery_fixture(&paths.candidate, &transaction.runtime_version, "candidate");
    fs::create_dir_all(&paths.final_dir).unwrap();
    fs::write(paths.final_dir.join("sentinel.txt"), b"keep").unwrap();
    runtime_transaction::store(&root, &transaction).unwrap();

    assert!(recover_runtime_update_transaction_at(&root, &recovery_fixture_is_valid).is_err());
    assert!(recover_runtime_update_transaction_at(&root, &recovery_fixture_is_valid).is_err());
    assert_eq!(
        fs::read(paths.final_dir.join("sentinel.txt")).unwrap(),
        b"keep"
    );
    assert!(paths.candidate.exists());
    let _ = fs::remove_dir_all(root);
}

#[tokio::test]
async fn verified_runtime_cache_waits_for_leases_and_blocks_reacquisition() {
    let root = unique_test_root("runtime-cache-mutation");
    fs::create_dir_all(&root).unwrap();
    write_phase4_signed_runtime_fixture(&root);
    let cache = RuntimeCache::new();
    reset_runtime_hash_counters_for_root(&root);
    let health_snapshot =
        initialize_test_runtime_cache_at(&cache, root.clone(), verify_phase4_fixture_signature)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(runtime_hash_counters_for_root(&root).total_invocations, 5);
    let lease = resolve_tool_lease_from_cache("yt-dlp", &cache, false)
        .unwrap()
        .unwrap();

    let diagnostic = lease.diagnostic_summary("yt-dlp");
    assert!(diagnostic.contains(PHASE4_FIXTURE_VERSION));
    assert!(!diagnostic.contains(&root.to_string_lossy().to_string()));
    let safe = crate::app_error::AppError::new("fixture", "Failure").with_detail(&diagnostic);
    assert_eq!(safe.detail.as_deref(), Some(diagnostic.as_str()));

    let mutation = {
        let mutation = cache.begin_mutation();
        tokio::pin!(mutation);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut mutation)
                .await
                .is_err()
        );
        drop(health_snapshot);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut mutation)
                .await
                .is_err(),
            "a returned runtime lease must keep mutation blocked"
        );
        drop(lease);
        mutation.await
    };

    let blocked_error = resolve_tool_lease_from_cache("yt-dlp", &cache, false).unwrap_err();
    assert!(blocked_error.contains("temporarily unavailable"));

    let refreshed = build_verified_runtime_snapshot_async(
        root.clone(),
        None,
        verify_phase4_fixture_signature,
        CancellationToken::new(),
    )
    .await;
    mutation.publish(refreshed);
    let lease = resolve_tool_lease_from_cache("yt-dlp", &cache, false)
        .unwrap()
        .expect("resolution should resume after cache publication");
    assert_eq!(
        lease.runtime_version.as_deref(),
        Some(PHASE4_FIXTURE_VERSION)
    );
    drop(lease);
    assert_eq!(runtime_hash_counters_for_root(&root).total_invocations, 10);

    drop(cache);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn explicit_root_runtime_harness_reuses_leases_and_refreshes() {
    let root = unique_test_root("runtime-explicit-harness");
    let harness = test_support::VerifiedRuntimeHarness::create_at(root.clone()).unwrap();
    harness.reset_counts();
    harness.initialize().await.unwrap();
    let initialized = harness.counts();
    assert_eq!(initialized.hash_invocations, 5);
    assert!(initialized.hash_bytes > 0);
    assert_eq!(initialized.resolution_calls, 0);
    assert_eq!(initialized.successful_resolutions, 0);

    let lease = harness.resolve("yt-dlp").unwrap().unwrap();
    assert!(lease.path().starts_with(&root));
    let mutation = {
        let mutation = harness.begin_mutation();
        tokio::pin!(mutation);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut mutation)
                .await
                .is_err()
        );
        drop(lease);
        tokio::time::timeout(Duration::from_secs(1), mutation)
            .await
            .expect("explicit-root harness mutation should acquire after lease release")
    };
    mutation.refresh().await.unwrap();
    let refreshed = harness.counts();
    assert_eq!(refreshed.hash_invocations, 10);
    assert_eq!(refreshed.resolution_calls, 1);
    assert_eq!(refreshed.successful_resolutions, 1);

    let lease = harness.resolve("ffmpeg").unwrap().unwrap();
    assert!(lease.path().starts_with(&root));
    drop(lease);
    drop(harness);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn corrupt_managed_runtime_is_cached_as_repair_condition() {
    let root = unique_test_root("runtime-cache-corrupt");
    fs::create_dir_all(&root).unwrap();
    let runtime_dir = write_phase4_signed_runtime_fixture(&root);
    let path = runtime_dir.join("runtime-manifest.json");
    let original = fs::read(&path).unwrap();
    let mut changed = original.clone();
    changed.push(b' ');
    fs::write(&path, changed).unwrap();
    reset_runtime_hash_counters_for_root(&root);
    let error =
        discover_managed_runtime_at_with_verifier(&root, true, verify_phase4_fixture_signature)
            .unwrap_err();
    assert!(error.contains("integrity validation"));
    let counts = runtime_hash_counters_for_root(&root);
    assert_eq!(counts.manifest_invocations, 1);
    assert_eq!(
        counts.tool_invocations, 0,
        "hashes must follow signed manifest verification"
    );
    fs::write(path, original).unwrap();

    fs::write(runtime_dir.join("yt-dlp.exe"), b"corrupt").unwrap();
    let cache = RuntimeCache::new();
    reset_runtime_hash_counters_for_root(&root);

    let first = match initialize_test_runtime_cache_at(
        &cache,
        root.clone(),
        verify_phase4_fixture_signature,
    )
    .await
    {
        Ok(_) => panic!("corrupt runtime must not initialize the cache"),
        Err(error) => error,
    };
    assert!(first.contains("integrity validation"));
    let after_first = runtime_hash_counters_for_root(&root);
    assert!(after_first.total_invocations > 0);

    let second = match initialize_test_runtime_cache_at(
        &cache,
        root.clone(),
        verify_phase4_fixture_signature,
    )
    .await
    {
        Ok(_) => panic!("cached corruption must remain a repair condition"),
        Err(error) => error,
    };
    assert_eq!(second, first);
    assert_eq!(
        runtime_hash_counters_for_root(&root).total_invocations,
        after_first.total_invocations
    );

    drop(cache);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn verified_snapshot_allows_optional_deno_to_resolve_as_absent() {
    let root = unique_test_root("runtime-cache-optional-deno");
    fs::create_dir_all(&root).unwrap();
    let path = root.join("yt-dlp.exe");
    let bytes = b"verified-required-tool";
    fs::write(&path, bytes).unwrap();
    let hash = format!("{:x}", Sha256::digest(bytes));
    let file = open_verified_tool_file(&path, Some(&hash)).unwrap();
    let snapshot = VerifiedRuntimeSnapshot {
        runtime_dir: Some(root.clone()),
        runtime_version: Some("2026.09.08".into()),
        source: "managed".into(),
        tools: HashMap::from([(
            "yt-dlp".into(),
            VerifiedRuntimeTool {
                path,
                version: "test".into(),
                _file: file,
            },
        )]),
    };
    let cache = RuntimeCache::new();
    drop(
        cache
            .get_or_initialize(move || async move { Ok(Some(snapshot)) })
            .await
            .unwrap(),
    );

    assert!(resolve_tool_lease_from_cache("deno", &cache, false)
        .unwrap()
        .is_none());
    let required = resolve_tool_lease_from_cache("yt-dlp", &cache, false)
        .unwrap()
        .expect("required tool should remain resolvable");
    drop(required);

    drop(cache);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn bundled_snapshot_verifies_pinned_sidecars_once() {
    let root = unique_test_root("runtime-cache-bundled");
    fs::create_dir_all(&root).unwrap();
    let sidecars = REQUIRED_TOOLS
        .iter()
        .map(|tool| {
            let bytes = format!("{}-bundled-fixture", tool.name);
            fs::write(root.join(tool_exe_name(tool.name)), bytes.as_bytes()).unwrap();
            serde_json::json!({
                "name": tool.name,
                "sourceUrl": format!("https://example.invalid/{}.exe", tool.name),
                "version": "1.0.0",
                "license": "MIT",
                "architecture": "x86_64-pc-windows-msvc",
                "filename": format!("{}-x86_64-pc-windows-msvc.exe", tool.name),
                "sha256": format!("{:x}", Sha256::digest(bytes.as_bytes())),
            })
        })
        .collect::<Vec<_>>();
    let lock = serde_json::json!({
        "schemaVersion": 1,
        "platform": "windows-x86_64",
        "sidecars": sidecars,
    });
    reset_runtime_hash_counters_for_root(&root);

    let lock = serde_json::to_string(&lock).unwrap();
    let check = |token: &CancellationToken| {
        build_verified_bundled_snapshot_from_lock_at(Some(&root), &lock, token)
    };
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(check(&cancelled).unwrap_err().contains("cancelled"));
    assert_eq!(runtime_hash_counters_for_root(&root).tool_invocations, 0);
    let snapshot = check(&CancellationToken::new()).unwrap().unwrap();
    assert_eq!(snapshot.source, "bundled");
    assert_eq!(snapshot.runtime_version, None);
    assert_eq!(snapshot.tools.len(), REQUIRED_TOOLS.len());
    assert_eq!(
        runtime_hash_counters_for_root(&root).manifest_invocations,
        0
    );
    assert_eq!(
        runtime_hash_counters_for_root(&root).tool_invocations,
        REQUIRED_TOOLS.len() as u64
    );

    drop(snapshot);
    let changed = root.join(tool_exe_name("ffprobe"));
    fs::write(&changed, b"unexpected content").unwrap();
    assert!(check(&CancellationToken::new())
        .unwrap_err()
        .contains("integrity"));
    // The failed group must release every lease, including successful peers.
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
#[ignore = "Requires all four pinned sidecars in the Cargo profile directory"]
fn verify_real_bundled_runtime() {
    let test = std::env::current_exe().unwrap();
    let root = test.parent().unwrap().parent().unwrap();
    let started = std::time::Instant::now();
    let snapshot =
        verified::build_verified_bundled_snapshot_at(Some(root), &CancellationToken::new())
            .unwrap()
            .expect("pinned sidecars must be staged by the build");
    let elapsed = started.elapsed();
    let mut bytes = 0;
    for spec in REQUIRED_TOOLS {
        let tool = &snapshot.tools[spec.name];
        assert_eq!(tool.path, root.join(tool_exe_name(spec.name)));
        bytes += tool._file.metadata().unwrap().len();
    }
    assert_eq!(snapshot.tools.len(), REQUIRED_TOOLS.len());
    println!(
        "Verified {bytes} bundled bytes in {} us",
        elapsed.as_micros()
    );
}

#[test]
fn embedded_bundled_sidecar_lock_is_strictly_valid() {
    let lock: BundledSidecarLock = serde_json::from_str(BUNDLED_SIDECAR_LOCK).unwrap();
    validate_bundled_sidecar_lock(&lock).unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn cached_runtime_tool_lease_pins_verified_file_identity() {
    let root = unique_test_root("runtime-cache-identity-lease");
    fs::create_dir_all(&root).unwrap();
    let runtime_dir = write_phase4_signed_runtime_fixture(&root);
    let cache = RuntimeCache::new();
    let snapshot =
        initialize_test_runtime_cache_at(&cache, root.clone(), verify_phase4_fixture_signature)
            .await
            .unwrap()
            .unwrap();
    let leases: Vec<_> = REQUIRED_TOOLS
        .iter()
        .cycle()
        .take(32)
        .map(|tool| {
            resolve_tool_lease_from_cache(tool.name, &cache, false)
                .unwrap()
                .unwrap()
        })
        .collect();
    drop(snapshot);

    let original = runtime_dir.join("yt-dlp.exe");
    let moved = runtime_dir.join("yt-dlp.moved.exe");
    let mutation = {
        let mutation = cache.begin_mutation();
        tokio::pin!(mutation);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut mutation)
                .await
                .is_err(),
            "a returned tool lease must keep cache mutation pending"
        );
        assert!(fs::rename(&original, &moved).is_err());
        drop(leases);
        tokio::time::timeout(Duration::from_secs(1), mutation)
            .await
            .expect("cache mutation should acquire after the tool lease is released")
    };
    fs::rename(&original, &moved).unwrap();
    fs::rename(&moved, &original).unwrap();
    let refreshed = build_verified_runtime_snapshot_async(
        root.clone(),
        None,
        verify_phase4_fixture_signature,
        CancellationToken::new(),
    )
    .await;
    mutation.publish(refreshed);

    drop(cache);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "Phase 4 performance evidence; run explicitly with --ignored --exact"]
async fn phase4_hash_baseline() {
    const OPERATIONS: u64 = 100;
    let root = unique_test_root("phase4-runtime-hash");
    fs::create_dir_all(&root).unwrap();
    write_phase4_signed_runtime_fixture(&root);
    verify_phase4_fixture_signature(
        "phase4-fixture-key",
        PHASE4_FIXTURE_DESCRIPTOR.as_bytes(),
        PHASE4_FIXTURE_SIGNATURE.as_bytes(),
    )
    .unwrap();

    let label = std::env::var("NUCLEAR_PERF_LABEL").unwrap_or_else(|_| "baseline".into());
    assert!(matches!(label.as_str(), "baseline" | "after"));
    reset_runtime_hash_counters();

    if label == "baseline" {
        let health_runtime =
            discover_managed_runtime_at_with_verifier(&root, true, verify_phase4_fixture_signature)
                .unwrap()
                .expect("signed fixture runtime should be discoverable");
        assert_eq!(health_runtime.1.runtime_version, PHASE4_FIXTURE_VERSION);
        for _ in 0..2 {
            for tool in REQUIRED_TOOLS {
                let lease = resolve_tool_lease_uncached_at(
                    tool.name,
                    &root,
                    verify_phase4_fixture_signature,
                )
                .unwrap()
                .expect("health tool should resolve from the signed fixture");
                assert_eq!(lease.source, "managed");
                drop(lease);
            }
        }
        for _ in 0..OPERATIONS {
            for tool in REQUIRED_TOOLS {
                let lease = resolve_tool_lease_uncached_at(
                    tool.name,
                    &root,
                    verify_phase4_fixture_signature,
                )
                .unwrap()
                .expect("operation tool should resolve from the signed fixture");
                assert_eq!(
                    lease.runtime_version.as_deref(),
                    Some(PHASE4_FIXTURE_VERSION)
                );
                drop(lease);
            }
        }
    } else {
        let cache = RuntimeCache::new();
        let health_snapshot =
            initialize_test_runtime_cache_at(&cache, root.clone(), verify_phase4_fixture_signature)
                .await
                .unwrap()
                .expect("signed fixture runtime should initialize the verified cache");
        assert_eq!(
            health_snapshot.runtime_version.as_deref(),
            Some(PHASE4_FIXTURE_VERSION)
        );
        for _ in 0..2 {
            for tool in REQUIRED_TOOLS {
                let lease = resolve_tool_lease_from_cache(tool.name, &cache, false)
                    .unwrap()
                    .expect("health tool should resolve from the verified cache");
                assert_eq!(lease.source, "managed");
                drop(lease);
            }
        }
        for _ in 0..OPERATIONS {
            for tool in REQUIRED_TOOLS {
                let lease = resolve_tool_lease_from_cache(tool.name, &cache, false)
                    .unwrap()
                    .expect("operation tool should resolve from the verified cache");
                assert_eq!(
                    lease.runtime_version.as_deref(),
                    Some(PHASE4_FIXTURE_VERSION)
                );
                drop(lease);
            }
        }
        drop(health_snapshot);
    }

    let counters = runtime_hash_counters();
    let actual_profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let profile = std::env::var("NUCLEAR_PERF_PROFILE").unwrap_or_else(|_| actual_profile.into());
    assert_eq!(
        profile, actual_profile,
        "performance profile label must be exact"
    );
    assert_eq!(counters.resolution_calls, 408);
    assert_eq!(counters.successful_resolutions, 408);
    if label == "baseline" {
        assert_eq!(counters.manifest_invocations, 409);
        assert_eq!(counters.tool_invocations, 412);
        assert_eq!(counters.total_invocations, 821);
    } else {
        assert_eq!(counters.manifest_invocations, 1);
        assert_eq!(counters.tool_invocations, 4);
        assert_eq!(counters.total_invocations, 5);
    }

    let evidence = serde_json::json!({
        "schemaVersion": 1,
        "label": label,
        "profile": profile,
        "benchmark": "runtime_hash",
        "recordedAtUnixMs": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64,
        "workload": {
            "healthValidations": 1,
            "operations": OPERATIONS,
            "toolNames": REQUIRED_TOOLS.iter().map(|tool| tool.name).collect::<Vec<_>>(),
        },
        "metrics": {
            "hashes": {
                "totalInvocations": counters.total_invocations,
                "totalBytes": counters.total_bytes,
                "manifestInvocations": counters.manifest_invocations,
                "manifestBytes": counters.manifest_bytes,
                "toolInvocations": counters.tool_invocations,
                "toolBytes": counters.tool_bytes,
            },
            "leases": {
                "resolutionCalls": counters.resolution_calls,
                "successfulResolutions": counters.successful_resolutions,
            },
        },
    });
    let evidence_line = serde_json::to_string(&evidence).unwrap();
    println!("PHASE4_PERF_JSON={evidence_line}");
    if let Some(path) = std::env::var_os("NUCLEAR_PERF_EVIDENCE_PATH") {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .unwrap();
        file.write_all(evidence_line.as_bytes()).unwrap();
        file.write_all(b"\n").unwrap();
        file.sync_all().unwrap();
    }

    fs::remove_dir_all(root).unwrap();
}
