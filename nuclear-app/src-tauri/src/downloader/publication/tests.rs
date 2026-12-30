use super::super::validation::MAX_ACTIONABLE_FIELD_BYTES;
use super::{
    build_staging_dir, cleanup_abandoned_download_stages, cleanup_staging_dir,
    final_output_record_path, publish_staged_output, reset_staging_dir, resolve_staged_output,
    STAGING_MARKER_NAME,
};
use crate::app_paths::STAGING_ROOT_NAME;
use std::path::PathBuf;

fn temp_stage() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nuclear-final-output-record-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&path).unwrap();
    path
}

#[test]
fn simultaneous_downloads_share_a_new_staging_root() {
    let output = temp_stage();
    let mut errors = Vec::new();
    for round in 0..4 {
        let destination = output.join(round.to_string());
        std::fs::create_dir(&destination).unwrap();
        let barrier = std::sync::Barrier::new(32);
        let results = std::thread::scope(|scope| {
            let workers = (0..32)
                .map(|_| {
                    let destination = &destination;
                    let barrier = &barrier;
                    scope.spawn(move || {
                        let id = uuid::Uuid::new_v4().to_string();
                        let stage = build_staging_dir(destination, &id);
                        barrier.wait();
                        reset_staging_dir(&stage, destination, &id)?;
                        super::verify_staging_marker(&stage, &id)
                    })
                })
                .collect::<Vec<_>>();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        errors.extend(results.into_iter().filter_map(Result::err));
    }
    std::fs::remove_dir_all(output).unwrap();
    assert!(
        errors.is_empty(),
        "Simultaneous staging failures: {errors:?}"
    );
}

fn write_record(stage: &std::path::Path, path: &std::path::Path) {
    let record = serde_json::json!({
        "schema_version": 1,
        "filepath": path.to_string_lossy(),
    });
    std::fs::write(final_output_record_path(stage), format!("{record}\n")).unwrap();
}

fn selected_media() -> crate::models::MediaSelection {
    crate::models::MediaSelection {
        entry_id: "selected-id".into(),
        extractor_key: "Youtube".into(),
        playlist_index: 3,
    }
}

fn write_selected_record(
    stage: &std::path::Path,
    path: &std::path::Path,
    id: &str,
    extractor_key: &str,
) {
    let record = serde_json::json!({
        "schema_version": 1,
        "filepath": path.to_string_lossy(),
        "id": id,
        "extractor_key": extractor_key,
    });
    std::fs::write(final_output_record_path(stage), format!("{record}\n")).unwrap();
}

#[test]
fn machine_record_resolves_the_exact_staged_output() {
    let stage = temp_stage();
    let media = stage.join("chosen.mp4");
    std::fs::write(&media, b"media").unwrap();
    std::fs::write(stage.join("other.txt"), b"not media").unwrap();
    write_record(&stage, &media);
    let path = final_output_record_path(&stage);
    let mut record = std::fs::read(&path).unwrap();
    record.resize(super::MAX_FINAL_OUTPUT_RECORD_BYTES as usize, b' ');
    std::fs::write(&path, record).unwrap();
    assert_eq!(
        resolve_staged_output(&stage, None, None).unwrap(),
        media.canonicalize().unwrap()
    );
    assert_eq!(
        super::TEST_FINAL_OUTPUT_RECORD_READ_BYTES.with(std::cell::Cell::get),
        super::MAX_FINAL_OUTPUT_RECORD_BYTES as usize
    );
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn malformed_present_record_never_uses_fallback() {
    let stage = temp_stage();
    std::fs::write(stage.join("only.mp4"), b"media").unwrap();
    let path = final_output_record_path(&stage);
    for (bytes, reason) in [
        (b"not json\n".as_slice(), "malformed"),
        (b"\xff", "UTF-8"),
        (b"\n \r\n", "empty"),
        (br#"{"schema_version":2,"filepath":"x"}"#, "schema version"),
        (br#"{"schema_version":1,"filepath":" "}"#, "filepath"),
        (
            br#"{"schema_version":1,"filepath":"x","other":1}"#,
            "malformed",
        ),
    ] {
        std::fs::write(&path, bytes).unwrap();
        let error = resolve_staged_output(&stage, None, None).unwrap_err();
        assert_eq!(error.code, "staging_output_record_invalid");
        assert!(error.message.contains(reason), "{error:?}");
    }
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn stale_small_record_metadata_never_allows_an_unbounded_read() {
    let stage = temp_stage();
    let record_path = final_output_record_path(&stage);
    std::fs::write(&record_path, b"{}\n").unwrap();
    let stale_small_metadata = std::fs::symlink_metadata(&record_path).unwrap();
    let oversized = vec![b' '; super::MAX_FINAL_OUTPUT_RECORD_BYTES as usize + 17];
    std::fs::write(&record_path, &oversized).unwrap();
    super::TEST_FINAL_OUTPUT_RECORD_READ_BYTES.with(|bytes| bytes.set(0));

    let error =
        super::resolve_recorded_output(&record_path, &stale_small_metadata, &stage, None, None)
            .unwrap_err();
    let observed = super::TEST_FINAL_OUTPUT_RECORD_READ_BYTES.with(std::cell::Cell::get);

    assert_eq!(error.code, "staging_output_record_invalid");
    assert!(
        observed <= super::MAX_FINAL_OUTPUT_RECORD_BYTES as usize + 1,
        "record reader consumed {observed} bytes before rejecting its fixed budget"
    );
    assert_eq!(std::fs::read(&record_path).unwrap(), oversized);
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn multiple_machine_records_are_rejected_as_ambiguous_authority() {
    let stage = temp_stage();
    let media = stage.join("chosen.mp4");
    std::fs::write(&media, b"media").unwrap();
    let line = serde_json::json!({
        "schema_version": 1,
        "filepath": media.to_string_lossy(),
    });
    std::fs::write(
        final_output_record_path(&stage),
        format!("{line}\n{line}\n"),
    )
    .unwrap();

    let error = resolve_staged_output(&stage, None, None).unwrap_err();

    assert_eq!(error.code, "staging_output_record_invalid");
    assert!(error.message.contains("multiple entries"));
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn absent_record_accepts_exactly_one_media_candidate() {
    let stage = temp_stage();
    let media = stage.join("only.MkV");
    std::fs::create_dir(stage.join("not-media.mp4")).unwrap();
    std::fs::write(&media, b"media").unwrap();
    std::fs::write(stage.join("sidecar.info.json"), b"{}").unwrap();

    assert_eq!(
        resolve_staged_output(&stage, None, None).unwrap(),
        media.canonicalize().unwrap()
    );
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn absent_record_rejects_multiple_media_candidates_without_mtime_selection() {
    let stage = temp_stage();
    std::fs::write(stage.join("older.mp4"), b"older").unwrap();
    std::fs::write(stage.join("newer.mkv"), b"newer").unwrap();

    let error = resolve_staged_output(&stage, None, None).unwrap_err();

    assert_eq!(error.code, "staging_output_ambiguous");
    assert!(error.message.contains("2 staged media files"));
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn recorded_output_outside_stage_is_rejected() {
    let stage = temp_stage();
    let outside = stage.parent().unwrap().join(format!(
        "nuclear-outside-output-{}.mp4",
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&outside, b"outside").unwrap();
    write_record(&stage, &outside);

    let error = resolve_staged_output(&stage, None, None).unwrap_err();

    assert_eq!(error.code, "path_escape");
    let _ = std::fs::remove_file(outside);
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn flat_media_expected_id_requires_matching_machine_record() {
    let stage = temp_stage();
    let media = stage.join("flat.mp4");
    std::fs::write(&media, b"media").unwrap();
    write_selected_record(&stage, &media, "flat-id", "Youtube");

    assert_eq!(
        resolve_staged_output(&stage, None, Some("flat-id")).unwrap(),
        media.canonicalize().unwrap()
    );
    assert!(media.is_file());
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn flat_media_expected_id_rejects_wrong_or_missing_record_id_before_publication() {
    for id in [Some("wrong-id"), None] {
        let stage = temp_stage();
        let media = stage.join("flat.mp4");
        std::fs::write(&media, b"media").unwrap();
        let mut record = serde_json::json!({
            "schema_version": 1,
            "filepath": media.to_string_lossy(),
            "extractor_key": "Youtube",
        });
        if let Some(id) = id {
            record["id"] = id.into();
        }
        std::fs::write(final_output_record_path(&stage), format!("{record}\n")).unwrap();

        let error = resolve_staged_output(&stage, None, Some("flat-id")).unwrap_err();
        assert_eq!(error.code, "staging_output_identity_mismatch");
        assert!(media.is_file(), "identity rejection moved the staged file");
        let _ = std::fs::remove_dir_all(stage);
    }
}

#[test]
fn flat_media_expected_id_rejects_absent_record_without_legacy_fallback() {
    let stage = temp_stage();
    let media = stage.join("flat.mp4");
    std::fs::write(&media, b"media").unwrap();

    let error = resolve_staged_output(&stage, None, Some("flat-id")).unwrap_err();

    assert_eq!(error.code, "staging_output_record_invalid");
    assert!(error.message.contains("without an output identity record"));
    assert!(media.is_file(), "identity rejection moved the staged file");
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn selected_media_requires_matching_record_identity() {
    let stage = temp_stage();
    let media = stage.join("selected.mp4");
    std::fs::write(&media, b"media").unwrap();
    write_selected_record(&stage, &media, "selected-id", "Youtube");

    assert_eq!(
        resolve_staged_output(&stage, Some(&selected_media()), Some("selected-id")).unwrap(),
        media.canonicalize().unwrap()
    );
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn selected_media_rejects_missing_or_mismatched_identity() {
    for (id, extractor_key) in [
        (None, None),
        (Some("other-id"), Some("Youtube")),
        (Some("selected-id"), Some("Vimeo")),
    ] {
        let stage = temp_stage();
        let media = stage.join("selected.mp4");
        std::fs::write(&media, b"media").unwrap();
        let mut record = serde_json::json!({
            "schema_version": 1,
            "filepath": media.to_string_lossy(),
        });
        if let Some(id) = id {
            record["id"] = id.into();
        }
        if let Some(extractor_key) = extractor_key {
            record["extractor_key"] = extractor_key.into();
        }
        std::fs::write(final_output_record_path(&stage), format!("{record}\n")).unwrap();

        let error = resolve_staged_output(&stage, Some(&selected_media()), Some("selected-id"))
            .unwrap_err();
        assert_eq!(error.code, "staging_output_identity_mismatch");
        let _ = std::fs::remove_dir_all(stage);
    }
}

#[test]
fn selected_media_rejects_missing_record_without_fallback() {
    let stage = temp_stage();
    std::fs::write(stage.join("only.mp4"), b"media").unwrap();

    let error =
        resolve_staged_output(&stage, Some(&selected_media()), Some("selected-id")).unwrap_err();

    assert_eq!(error.code, "staging_output_record_invalid");
    assert!(error.message.contains("without an output identity record"));
    let _ = std::fs::remove_dir_all(stage);
}

#[test]
fn selected_media_rejects_multiple_matching_records() {
    let stage = temp_stage();
    let media = stage.join("selected.mp4");
    std::fs::write(&media, b"media").unwrap();
    let line = serde_json::json!({
        "schema_version": 1,
        "filepath": media.to_string_lossy(),
        "id": "selected-id",
        "extractor_key": "Youtube",
    });
    std::fs::write(
        final_output_record_path(&stage),
        format!("{line}\n{line}\n"),
    )
    .unwrap();

    let error =
        resolve_staged_output(&stage, Some(&selected_media()), Some("selected-id")).unwrap_err();

    assert_eq!(error.code, "staging_output_record_invalid");
    assert!(error.message.contains("multiple entries"));
    let _ = std::fs::remove_dir_all(stage);
}

#[tokio::test]
async fn empty_output_cannot_be_published_as_a_success() {
    let root = temp_stage();
    let staged = root.join("media.mp4");
    let desired = root.join("Clip.mp4");
    std::fs::write(&staged, []).unwrap();

    let error = publish_staged_output(&staged, &desired, None)
        .await
        .unwrap_err();
    assert!(error.contains("empty"));
    assert!(staged.exists());
    assert!(!desired.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn publication_preserves_the_stage_and_respects_a_removed_destination() {
    let root = temp_stage();
    let staged = root.join("staged.mp4");
    let removed = root.join("removed");
    let desired = removed.join("Clip.mp4");
    std::fs::write(&staged, b"staged").unwrap();
    let job = crate::downloader::process::DownloadJob::default();
    job.cancel();
    let error = publish_staged_output(&staged, &desired, Some(&job))
        .await
        .unwrap_err();
    assert!(error.contains("cancelled"));
    assert!(!removed.exists());
    assert!(publish_staged_output(&staged, &desired, None)
        .await
        .is_err());
    assert!(!removed.exists());
    let invalid = root.join("truncated.mp4\0ignored");
    assert!(publish_staged_output(&staged, &invalid, None)
        .await
        .is_err());
    assert!(!root.join("truncated.mp4").exists());
    assert_eq!(std::fs::read(staged).unwrap(), b"staged");
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn publishing_never_overwrites_and_adds_a_suffix() {
    let root = std::env::temp_dir().join(format!("nuclear-publish-test-{}", uuid::Uuid::new_v4()));
    let staging_dir = root.join("staging");
    let output_dir = root.join("output");
    std::fs::create_dir_all(&staging_dir).unwrap();
    std::fs::create_dir_all(&output_dir).unwrap();

    // Use the same canonical output root as start_download. On Windows it
    // carries the extended path prefix required beyond MAX_PATH.
    let output_dir = PathBuf::from(
        crate::downloader::validate_output_directory(output_dir.to_str().unwrap())
            .await
            .unwrap(),
    );
    let staged = staging_dir.join("media.mp4");
    for stem in ["Clip".to_string(), format!("{} [id]", "📼".repeat(117))] {
        let desired = output_dir.join(format!("{stem}.mp4"));
        std::fs::write(&staged, b"new bytes").unwrap();
        std::fs::write(&desired, b"old bytes").unwrap();

        let published = publish_staged_output(&staged, &desired, None)
            .await
            .unwrap();
        assert_eq!(published, output_dir.join(format!("{stem} (2).mp4")));
        assert_eq!(std::fs::read(&desired).unwrap(), b"old bytes");
        assert_eq!(std::fs::read(&published).unwrap(), b"new bytes");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(windows)]
#[tokio::test]
async fn publication_survives_a_brief_scanner_lock() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let root = temp_stage();
    let staged = root.join("staged.mp4");
    let desired = root.join("Clip.mp4");
    std::fs::write(&desired, b"old").unwrap();

    // Block first the read/write open, then only the final move.
    let block_move = FILE_SHARE_READ | FILE_SHARE_WRITE;
    for (share, cancel) in [
        (FILE_SHARE_READ, false),
        (block_move, false),
        (block_move, true),
    ] {
        let job = crate::downloader::process::DownloadJob::default();
        std::fs::write(&staged, b"new").unwrap();
        let scanner = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(share)
            .open(&staged)
            .unwrap();
        let (result, ()) = tokio::join!(
            publish_staged_output(&staged, &desired, Some(&job)),
            async {
                tokio::time::sleep(std::time::Duration::from_millis(45)).await;
                if cancel {
                    job.cancel();
                }
                drop(scanner);
            }
        );
        assert_eq!(std::fs::read(&desired).unwrap(), b"old");
        if cancel {
            assert!(result.unwrap_err().contains("cancelled"));
            assert_eq!(std::fs::read(&staged).unwrap(), b"new");
            assert!(!root.join("Clip (2).mp4").exists());
            continue;
        }
        let output = result.unwrap();
        assert_eq!(output, root.join("Clip (2).mp4"));
        assert_eq!(std::fs::read(&output).unwrap(), b"new");
        std::fs::remove_file(output).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn concurrent_publication_allocates_distinct_names() {
    let root = std::env::temp_dir().join(format!(
        "nuclear-concurrent-publish-test-{}",
        uuid::Uuid::new_v4()
    ));
    let staging_dir = root.join("staging");
    let output_dir = root.join("output");
    std::fs::create_dir_all(&staging_dir).unwrap();
    std::fs::create_dir_all(&output_dir).unwrap();

    let first_staged = staging_dir.join("first.mp4");
    let second_staged = staging_dir.join("second.mp4");
    let desired = output_dir.join("Clip.mp4");
    let publish_pair = async |expected: [&str; 2]| {
        std::fs::write(&first_staged, b"first").unwrap();
        std::fs::write(&second_staged, b"second").unwrap();
        let (first, second) = tokio::join!(
            publish_staged_output(&first_staged, &desired, None),
            publish_staged_output(&second_staged, &desired, None),
        );
        let mut published = [first.unwrap(), second.unwrap()];
        published.sort();
        assert_eq!(published, expected.map(|file| output_dir.join(file)));
        let mut contents = published.map(|path| std::fs::read(path).unwrap());
        contents.sort();
        assert_eq!(contents, [b"first".to_vec(), b"second".to_vec()]);
    };
    publish_pair(["Clip (2).mp4", "Clip.mp4"]).await;

    // Keep a hole in a dense run and a directory in a numbered slot.
    for index in (3..=11).chain([14]) {
        std::fs::write(output_dir.join(format!("Clip ({index}).mp4")), b"old").unwrap();
    }
    std::fs::create_dir(output_dir.join("Clip (12).mp4")).unwrap();
    publish_pair(["Clip (13).mp4", "Clip (15).mp4"]).await;
    assert_eq!(
        std::fs::read(output_dir.join("Clip (14).mp4")).unwrap(),
        b"old"
    );
    assert!(output_dir.join("Clip (12).mp4").is_dir());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn publication_rejects_a_path_that_terminal_metadata_cannot_store() {
    let root = temp_stage();
    let staged = root.join("staged.mp4");
    std::fs::write(&staged, b"staged").unwrap();
    let desired = PathBuf::from("x".repeat(MAX_ACTIONABLE_FIELD_BYTES + 1));

    let error = publish_staged_output(&staged, &desired, None)
        .await
        .unwrap_err();

    assert!(error.contains("4 KiB metadata limit"), "{error}");
    assert!(staged.is_file());
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn cancellation_cleanup_survives_a_slow_closing_partial_file() {
    use std::os::windows::fs::OpenOptionsExt;

    let output = temp_stage();
    let id = uuid::Uuid::new_v4().to_string();
    let stage = build_staging_dir(&output, &id);
    reset_staging_dir(&stage, &output, &id).unwrap();
    let partial = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(stage.join("media.mp4.part"))
        .unwrap();
    let close = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(45));
        drop(partial);
    });
    let result = cleanup_staging_dir(&stage, &output, &id);
    close.join().unwrap();
    let removed = !stage.exists();
    std::fs::remove_dir_all(output).unwrap();
    result.unwrap();
    assert!(removed);
}

#[cfg(windows)]
#[tokio::test]
async fn cleanup_on_a_shared_destination_skips_another_live_download() {
    let output = temp_stage();
    let root = output.to_str().unwrap().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let running = tokio_util::sync::CancellationToken::new();
    let live = super::DownloadStage::new(output.clone(), &id);
    let part = live.directory.join("active.part");
    for _ in 0..2 {
        live.reset().await.unwrap();
        std::fs::write(&part, b"running").unwrap();
        assert!(
            cleanup_abandoned_download_stages(std::slice::from_ref(&root), &running).is_empty()
        );
        assert!(part.is_file(), "another app removed a live stage");
    }
    // Process termination closes the ownership handle. Startup can now recover it.
    drop(live);
    let shutdown = running.child_token();
    shutdown.cancel();
    assert!(cleanup_abandoned_download_stages(std::slice::from_ref(&root), &shutdown).is_empty());
    assert!(part.exists());
    assert!(cleanup_abandoned_download_stages(&[root], &running).is_empty());
    assert!(!part.exists());
    std::fs::remove_dir_all(output).unwrap();
}

#[test]
fn abandoned_stage_cleanup_deletes_only_marker_owned_uuid_directories() {
    let output =
        std::env::temp_dir().join(format!("nuclear-stage-cleanup-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&output).unwrap();
    let valid_id = uuid::Uuid::new_v4().to_string();
    let valid = build_staging_dir(&output, &valid_id);
    reset_staging_dir(&valid, &output, &valid_id).unwrap();
    std::fs::write(valid.join("partial.bin"), b"owned").unwrap();
    let unowned = output
        .join(STAGING_ROOT_NAME)
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&unowned).unwrap();
    std::fs::write(unowned.join("user-file.txt"), b"preserve").unwrap();

    // A valid stage owned by the other profile may be in active use, even
    // when the two applications share their Downloads folder.
    let other_root = if cfg!(feature = "local-preview") {
        ".nuclear-downloader-staging"
    } else {
        ".nuclear-downloader-preview-staging"
    };
    let other_id = uuid::Uuid::new_v4().to_string();
    let other = output.join(other_root).join(&other_id);
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join(STAGING_MARKER_NAME),
        serde_json::to_vec(&serde_json::json!({
            "owner": "nuclear-downloader", "schemaVersion": 1, "operationId": other_id
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(other.join("active.part"), b"active").unwrap();

    let failures = cleanup_abandoned_download_stages(
        &[output.to_string_lossy().into_owned()],
        &tokio_util::sync::CancellationToken::new(),
    );

    assert!(failures.is_empty());
    assert!(!valid.exists());
    assert!(unowned.join("user-file.txt").is_file());
    assert_eq!(std::fs::read(other.join("active.part")).unwrap(), b"active");
    let _ = std::fs::remove_dir_all(output);
}

#[test]
fn active_stage_cleanup_refuses_a_wrong_operation_marker() {
    let output =
        std::env::temp_dir().join(format!("nuclear-stage-marker-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&output).unwrap();
    let operation_id = uuid::Uuid::new_v4().to_string();
    let stage = build_staging_dir(&output, &operation_id);
    reset_staging_dir(&stage, &output, &operation_id).unwrap();
    std::fs::write(stage.join("keep.txt"), b"preserve").unwrap();
    let wrong_marker = serde_json::json!({
        "schemaVersion": 1,
        "owner": "nuclear-downloader",
        "operationId": uuid::Uuid::new_v4().to_string(),
    });
    std::fs::write(
        stage.join(STAGING_MARKER_NAME),
        serde_json::to_vec(&wrong_marker).unwrap(),
    )
    .unwrap();

    assert!(cleanup_staging_dir(&stage, &output, &operation_id).is_err());
    assert!(stage.join("keep.txt").is_file());
    // Ambiguous ownership must never authorize deletion, even when the
    // last of two owner fields matches our expected value.
    let ambiguous = format!(
        r#"{{"schemaVersion":1,"owner":"other","owner":"nuclear-downloader","operationId":"{operation_id}"}}"#
    );
    std::fs::write(stage.join(STAGING_MARKER_NAME), ambiguous).unwrap();
    assert!(cleanup_staging_dir(&stage, &output, &operation_id).is_err());
    assert_eq!(std::fs::read(stage.join("keep.txt")).unwrap(), b"preserve");
    let _ = std::fs::remove_dir_all(output);
}

#[cfg(windows)]
#[test]
fn marker_initialization_failure_removes_the_empty_new_stage() {
    let output = std::env::temp_dir().join(format!(
        "nuclear-stage-marker-init-failure-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&output).unwrap();
    let operation_id = uuid::Uuid::new_v4().to_string();
    let stage = build_staging_dir(&output, &operation_id);
    super::TEST_MARKER_INITIALIZATION_FAILURE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|_| Err("forced marker failure".to_string())));
    });

    let error = reset_staging_dir(&stage, &output, &operation_id).unwrap_err();

    assert!(error.contains("forced marker failure"));
    assert!(
        !stage.exists(),
        "failed initialization left a blocking stage"
    );

    reset_staging_dir(&stage, &output, &operation_id).unwrap();
    assert!(stage.join(STAGING_MARKER_NAME).is_file());
    let _ = std::fs::remove_dir_all(output);
}

#[cfg(windows)]
#[test]
fn partial_marker_failure_removes_only_the_handle_owned_stage() {
    let output = std::env::temp_dir().join(format!(
        "nuclear-stage-partial-marker-failure-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&output).unwrap();
    let operation_id = uuid::Uuid::new_v4().to_string();
    let stage = build_staging_dir(&output, &operation_id);
    super::TEST_PARTIAL_MARKER_WRITE_FAILURE.with(|failure| failure.set(true));

    let error = reset_staging_dir(&stage, &output, &operation_id).unwrap_err();

    assert!(error.contains("forced partial marker write failure"));
    assert!(
        !stage.exists(),
        "owned partial marker and stage were not rolled back"
    );
    reset_staging_dir(&stage, &output, &operation_id).unwrap();
    assert!(stage.join(STAGING_MARKER_NAME).is_file());
    let _ = std::fs::remove_dir_all(output);
}

#[test]
fn marker_initialization_rollback_preserves_unexpected_content() {
    let output = std::env::temp_dir().join(format!(
        "nuclear-stage-marker-rollback-preserve-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&output).unwrap();
    let operation_id = uuid::Uuid::new_v4().to_string();
    let stage = build_staging_dir(&output, &operation_id);
    super::TEST_MARKER_INITIALIZATION_FAILURE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|stage| {
            std::fs::write(stage.join("unexpected.txt"), b"preserve me").unwrap();
            Err("forced marker failure with unexpected content".to_string())
        }));
    });

    let error = reset_staging_dir(&stage, &output, &operation_id).unwrap_err();

    assert!(error.contains("forced marker failure with unexpected content"));
    assert!(error.contains("incomplete staging folder was preserved"));
    assert_eq!(
        std::fs::read(stage.join("unexpected.txt")).unwrap(),
        b"preserve me"
    );
    let _ = std::fs::remove_dir_all(output);
}

#[test]
fn oversized_staging_marker_is_rejected_without_removing_input() {
    let output = std::env::temp_dir().join(format!(
        "nuclear-stage-oversized-marker-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&output).unwrap();
    let operation_id = uuid::Uuid::new_v4().to_string();
    let stage = build_staging_dir(&output, &operation_id);
    reset_staging_dir(&stage, &output, &operation_id).unwrap();
    let marker_path = stage.join(STAGING_MARKER_NAME);
    let mut marker = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 1,
        "owner": "nuclear-downloader",
        "operationId": operation_id,
    }))
    .unwrap();
    marker.resize(64 * 1024, b' ');
    std::fs::write(&marker_path, &marker).unwrap();

    assert!(super::verify_staging_marker(&stage, &operation_id).is_err());
    assert_eq!(std::fs::read(&marker_path).unwrap(), marker);

    let _ = std::fs::remove_dir_all(output);
}

#[cfg(windows)]
#[test]
fn active_stage_reset_refuses_a_reparse_staging_root() {
    let base = std::env::temp_dir().join(format!("nuclear-stage-reparse-{}", uuid::Uuid::new_v4()));
    let output = base.join("output");
    let target = base.join("outside");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let root = output.join(STAGING_ROOT_NAME);
    crate::windows_file::test_directory_link(&target, &root);
    let operation_id = uuid::Uuid::new_v4().to_string();
    let stage = root.join(&operation_id);

    assert!(reset_staging_dir(&stage, &output, &operation_id).is_err());
    assert!(target.read_dir().unwrap().next().is_none());

    let _ = std::fs::remove_dir(&root);
    let _ = std::fs::remove_dir_all(base);
}

#[cfg(windows)]
#[test]
fn private_stage_uses_actual_destination_volume_and_falls_back_if_unknown() {
    let output = temp_stage();
    let private = temp_stage();
    let canonical = output.canonicalize().unwrap();
    assert_eq!(
        super::choose_parent(&canonical, Some(private.clone())),
        private
    );
    assert_eq!(super::choose_parent(&output, None), output);
    std::fs::remove_dir(private).unwrap();
    std::fs::remove_dir(output).unwrap();
}

#[cfg(windows)]
#[test]
fn retire_only_after_last_job_and_after_abandoned_recovery() {
    let output = temp_stage();
    let root = output.join(STAGING_ROOT_NAME);
    let jobs = (0..3)
        .map(|_| {
            let id = uuid::Uuid::new_v4().to_string();
            let stage = build_staging_dir(&output, &id);
            reset_staging_dir(&stage, &output, &id).unwrap();
            (id, stage)
        })
        .collect::<Vec<_>>();
    for (i, (id, stage)) in jobs.iter().enumerate() {
        cleanup_staging_dir(stage, &output, id).unwrap();
        assert_eq!(root.exists(), i + 1 < jobs.len());
    }
    let (id, stage) = &jobs[0];
    reset_staging_dir(stage, &output, id).unwrap();
    std::fs::write(stage.join("part"), b"crash").unwrap();
    super::test_cleanup_abandoned_stages(&output).unwrap();
    assert!(!root.exists());
    std::fs::remove_dir(output).unwrap();
}

#[cfg(windows)]
#[test]
fn never_claim_existing_parent_or_remove_unrelated_files() {
    for preexisting in [true, false] {
        let output = temp_stage();
        let root = output.join(STAGING_ROOT_NAME);
        if preexisting {
            std::fs::create_dir(&root).unwrap();
        }
        let id = uuid::Uuid::new_v4().to_string();
        let stage = build_staging_dir(&output, &id);
        reset_staging_dir(&stage, &output, &id).unwrap();
        if !preexisting {
            std::fs::write(root.join("mine.txt"), b"preserve").unwrap();
        }
        cleanup_staging_dir(&stage, &output, &id).unwrap();
        super::test_cleanup_abandoned_stages(&output).unwrap();
        assert!(root.is_dir());
        if preexisting {
            assert!(root.read_dir().unwrap().next().is_none());
        } else {
            assert_eq!(std::fs::read(root.join("mine.txt")).unwrap(), b"preserve");
        }
        std::fs::remove_dir_all(output).unwrap();
    }
}

#[cfg(windows)]
#[test]
fn concurrent_stage_creation_and_last_cleanup_do_not_race() {
    let output = temp_stage();
    std::thread::scope(|scope| {
        for _ in 0..12 {
            scope.spawn(|| {
                for _ in 0..4 {
                    let id = uuid::Uuid::new_v4().to_string();
                    let stage = build_staging_dir(&output, &id);
                    reset_staging_dir(&stage, &output, &id).unwrap();
                    std::fs::write(stage.join("part"), b"active").unwrap();
                    cleanup_staging_dir(&stage, &output, &id).unwrap();
                }
            });
        }
    });
    assert!(!output.join(STAGING_ROOT_NAME).exists());
    std::fs::remove_dir(output).unwrap();
}
