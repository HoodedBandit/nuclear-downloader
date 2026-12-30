use super::*;
use crate::models::{
    MediaSelection, OperationKind, PlaylistAdmissionInput, PlaylistEntry, PlaylistInfo,
    UrlInspection, VideoInfo,
};
use crate::services::test_support::started_backend;
use std::path::{Path, PathBuf};

#[tokio::test]
async fn access_update_validates_replacement_instead_of_the_obsolete_cookie_file() {
    let (backend, root) = started_backend("access-refresh").await;
    let output = root.join("output");
    std::fs::create_dir_all(&output).unwrap();
    let input = completed_playlist_input(&backend, &output, "access-refresh").await;
    let receipt = playlist_receipt(
        add_inspection_result_to_queue(backend.clone(), input)
            .await
            .unwrap(),
    );
    let id = &receipt.item_ids[0];
    let missing_file = UpdateQueueItemInput {
        cookie_config: Some(Some(crate::models::CookieConfig {
            enabled: true,
            mode: "file".into(),
            browser: "firefox".into(),
            cookie_file: Some(
                root.join("deleted-cookies.txt")
                    .to_string_lossy()
                    .into_owned(),
            ),
        })),
        ..Default::default()
    };
    backend
        .state_store
        .update_queue_item(id, missing_file.clone())
        .await
        .unwrap();
    update_queue_item(
        backend.clone(),
        id.clone(),
        UpdateQueueItemInput {
            filename_override: Some(Some("Renamed without credentials".into())),
            ..Default::default()
        },
    )
    .await
    .expect("an unrelated rename must not require the expired cookie file");
    let repaired = root.join("repaired");
    let result =
        update_queue_output_directory(backend.clone(), repaired.to_string_lossy().into_owned())
            .await
            .unwrap();
    assert!(result.updated_item_ids.contains(id));
    assert_eq!(
        backend.state_store.queue_item(id).unwrap().output_dir,
        downloader::validate_output_directory(&result.output_dir)
            .await
            .unwrap()
    );
    update_queue_item(
        backend.clone(),
        id.clone(),
        UpdateQueueItemInput {
            cookie_config: Some(None),
            compat_config_path: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(backend
        .state_store
        .queue_item(id)
        .unwrap()
        .cookie_config
        .is_none());
    assert!(update_queue_item(backend.clone(), id.clone(), missing_file)
        .await
        .is_err());
    assert!(backend
        .state_store
        .queue_item(id)
        .unwrap()
        .cookie_config
        .is_none());
    backend.download_manager.begin_shutdown().await;
    drop(backend);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn cancelled_audio_preparation_can_update_access_and_retry_inspection() {
    let (backend, root) = started_backend("audio-preparation-retry").await;
    let mut input = completed_playlist_input(&backend, &root.join("output"), "audio-retry").await;
    input.format = "mp3".into();
    // Changing inspection settings makes this entry require a fresh metadata read.
    input.cookie_config = Some(crate::models::CookieConfig {
        enabled: true,
        mode: "browser".into(),
        browser: "firefox".into(),
        cookie_file: None,
    });
    let receipt = playlist_receipt(
        add_inspection_result_to_queue(backend.clone(), input)
            .await
            .unwrap(),
    );
    let id = &receipt.item_ids[0];
    let store = &backend.state_store;
    let work = store.take_next_preparation().await.unwrap();
    assert!(!work.queue_item.has_audio);
    store
        .finalize_operation(
            &work.operation_id,
            crate::models::OperationState::Cancelled,
            None,
        )
        .await
        .unwrap();
    backend.download_manager.finish(&work.operation_id).await;
    update_queue_item(
        backend.clone(),
        id.clone(),
        UpdateQueueItemInput {
            cookie_config: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    enqueue_queue_items(backend.clone(), vec![id.clone()], QueuePriority::Front)
        .await
        .unwrap();
    let retry = store.take_next_preparation().await.unwrap();
    assert_eq!(retry.queue_item.id, *id);
    assert_eq!(retry.queue_item.format, "mp3");
    assert!(retry.queue_item.cookie_config.is_none());
    backend.download_manager.finish(&retry.operation_id).await;
    backend.download_manager.begin_shutdown().await;
    drop(backend);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn filename_only_service_update_preserves_the_waiting_destination() {
    let (backend, root) = started_backend("queued-rename").await;
    let output = root.join("output");
    std::fs::create_dir_all(&output).unwrap();
    let input = completed_playlist_input(&backend, &output, "queued-rename").await;
    let receipt = playlist_receipt(
        add_inspection_result_to_queue(backend.clone(), input)
            .await
            .unwrap(),
    );
    let id = &receipt.item_ids[0];
    let before = backend.state_store.queue_item(id).unwrap();
    std::fs::remove_dir(&output).unwrap();
    backend
        .state_store
        .enqueue(
            std::slice::from_ref(id),
            crate::models::QueuePriority::Normal,
        )
        .await
        .unwrap();
    update_queue_item(
        backend.clone(),
        id.clone(),
        UpdateQueueItemInput {
            filename_override: Some(Some("Waiting service rename".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // A folder edit queued just before the worker claims this row may
    // arrive too late. Neither command should create the rejected path.
    let single = root.join("rejected-single");
    let batch = root.join("rejected-batch");
    let patch = UpdateQueueItemInput {
        output_dir: Some(single.to_string_lossy().into_owned()),
        ..Default::default()
    };
    assert_eq!(
        update_queue_item(backend.clone(), id.clone(), patch)
            .await
            .unwrap_err()
            .code,
        "queue_item_active"
    );
    assert_eq!(
        edit_outputs(
            backend.clone(),
            vec![id.clone()],
            crate::state::OutputEdit::Folder(batch.to_string_lossy().into_owned())
        )
        .await
        .unwrap_err()
        .code,
        "queue_item_active"
    );
    assert_eq!((single.exists(), batch.exists()), (false, false));
    let after = backend.state_store.queue_item(id).unwrap();
    assert_eq!(after.output_dir, before.output_dir);
    assert!(
        !output.exists(),
        "renaming must not re-create the destination"
    );
    assert_eq!(
        after.filename_override.as_deref(),
        Some("Waiting service rename")
    );
    backend.download_manager.begin_shutdown().await;
    drop(backend);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn playlist_reserves_only_fresh_metadata_work() {
    let (backend, root) = started_backend("playlist-slots").await;
    let input = completed_playlist_input(&backend, &root.join("output"), "slots").await;
    let manager = &backend.download_manager;
    let ids = (0..1_000)
        .map(|index| format!("busy-{index}"))
        .collect::<Vec<_>>();
    manager
        .begin_job_admission(ids.len())
        .await
        .unwrap()
        .publish(&ids)
        .await
        .unwrap();
    let mut pending = input.clone();
    pending.cookie_config = Some(crate::models::CookieConfig {
        enabled: true,
        mode: "browser".into(),
        browser: "firefox".into(),
        cookie_file: None,
    });
    backend.state_store.reset_save_attempts_for_test();
    let error = add_inspection_result_to_queue(backend.clone(), pending)
        .await
        .unwrap_err();
    assert_eq!(error.code, "busy");
    assert_eq!(backend.state_store.save_attempts_for_test(), 0);

    // This request can reuse verified metadata and needs no worker slot.
    let result = add_inspection_result_to_queue(backend.clone(), input).await;
    let active = manager.active_count().await;
    manager.finish_jobs(ids.iter().map(String::as_str)).await;
    manager.begin_shutdown().await;
    drop(backend);
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(active, ids.len());
    assert_eq!(playlist_receipt(result.unwrap()).item_ids.len(), 1);
}

#[tokio::test]
async fn overlapping_download_commands_reuse_active_attempts_in_request_order() {
    let (backend, root) = started_backend("double-download").await;
    let input = completed_playlist_input(&backend, &root.join("out"), "start").await;
    let ids = playlist_receipt(
        add_inspection_result_to_queue(backend.clone(), input)
            .await
            .unwrap(),
    )
    .item_ids;
    let copy = backend
        .state_store
        .edit_outputs(&ids, crate::state::OutputEdit::Duplicate)
        .await
        .unwrap();
    let all = vec![copy[0].clone(), ids[0].clone()];
    let store = &backend.state_store;
    let manager = &backend.download_manager;
    store.reset_save_attempts_for_test();

    // Double-click an individual row, then click Download All before
    // the renderer has received either of the queue updates.
    let start = || enqueue_queue_items(backend.clone(), ids.clone(), QueuePriority::Front);
    let (first, second) = tokio::join!(start(), start());
    let initial = first.unwrap().remove(0).operation_id;
    assert_eq!(second.unwrap()[0].operation_id, initial);
    assert_eq!(store.save_attempts_for_test(), 1);

    // One remaining slot admits the new row. A full pool still allows replay.
    let busy: Vec<_> = (0..998).map(|i| format!("busy-{i}")).collect();
    manager
        .begin_job_admission(busy.len())
        .await
        .unwrap()
        .publish(&busy)
        .await
        .unwrap();
    let mixed = enqueue_queue_items(backend.clone(), all.clone(), QueuePriority::Normal)
        .await
        .unwrap();
    assert_eq!(mixed.len(), 2);
    assert_eq!(mixed[1].operation_id, initial);
    let added = &mixed[0].operation_id;
    assert_eq!(
        store.pending_operation_ids(),
        [initial.clone(), added.clone()]
    );
    let work = store.take_next_pending().await.unwrap();
    store
        .set_operation_state(
            &work.operation_id,
            crate::models::OperationState::Running,
            None,
        )
        .await
        .unwrap();
    let replay = enqueue_queue_items(backend.clone(), all, QueuePriority::Normal)
        .await
        .unwrap();
    assert_eq!(&replay[0].operation_id, added);
    assert_eq!(replay[1].operation_id, initial);
    assert_eq!(store.save_attempts_for_test(), 2);
    assert_eq!(manager.active_count().await, 1000);
    manager.finish_jobs(busy.iter().map(String::as_str)).await;
    assert_eq!(
        store.pending_operation_ids().as_slice(),
        std::slice::from_ref(added)
    );
    assert!(enqueue_queue_items(
        backend.clone(),
        vec![ids[0].clone(), ids[0].clone()],
        QueuePriority::Normal
    )
    .await
    .is_err());
    store.request_cancellation(&initial).await.unwrap();
    assert!(start().await.is_err());
    manager
        .finish_jobs([initial.as_str(), added.as_str()].into_iter())
        .await;
    manager.begin_shutdown().await;
    drop(backend);
    std::fs::remove_dir_all(root).unwrap();
}

async fn completed_playlist_input(
    backend: &Backend,
    output_dir: &Path,
    request_id: &str,
) -> AddQueueItemInput {
    let (parent, _) = backend
        .state_store
        .begin_operation(OperationKind::Inspection, None)
        .await
        .unwrap();
    let selection = MediaSelection {
        entry_id: "receipt-video".into(),
        extractor_key: "Youtube".into(),
        playlist_index: 1,
    };
    let url = "https://example.com/watch?v=receipt-video".to_string();
    backend
        .state_store
        .complete_inspection(
            &parent.id,
            UrlInspection::Playlist {
                playlist: PlaylistInfo {
                    title: "Receipt playlist".into(),
                    channel: None,
                    entry_count: 1,
                    truncated: false,
                    entries: vec![PlaylistEntry {
                        id: "receipt-video".into(),
                        title: Some("Receipt video".into()),
                        duration: Some(10.0),
                        url: url.clone(),
                        thumbnail: None,
                        selection: Some(selection.clone()),
                        video: Some(Box::new(VideoInfo {
                            id: "receipt-video".into(),
                            title: "Receipt video".into(),
                            duration: Some(10.0),
                            channel: None,
                            thumbnail: None,
                            url,
                            available_qualities: vec!["720p".into()],
                            has_audio: true,
                            selection: Some(selection),
                        })),
                    }],
                    inspection_settings_fingerprint: Some(
                        crate::models::inspection_settings_fingerprint(None, None),
                    ),
                },
            },
        )
        .await
        .unwrap();
    AddQueueItemInput {
        inspection_operation_id: parent.id,
        format: "mp4".into(),
        quality: "720p".into(),
        output_dir: output_dir.to_string_lossy().into_owned(),
        cookie_config: None,
        filename_override: None,
        compat_config_path: None,
        playlist: Some(PlaylistAdmissionInput {
            request_id: request_id.into(),
            entry_indices: vec![0],
        }),
    }
}

fn playlist_receipt(result: AddQueueItemResult) -> crate::models::PlaylistAdmissionResult {
    match result {
        AddQueueItemResult::Playlist(receipt) => receipt,
        AddQueueItemResult::Single(_) => panic!("expected playlist admission receipt"),
    }
}

fn noncanonical_output(root: &Path) -> (PathBuf, PathBuf) {
    let parent = root.join("output-parent");
    std::fs::create_dir_all(parent.join("alias")).unwrap();
    (
        parent.join("alias").join("..").join("output"),
        parent.join("output"),
    )
}

#[tokio::test]
async fn playlist_replay_uses_raw_fingerprint_before_revalidating_deleted_output() {
    let (backend, root) = started_backend("playlist-raw-replay").await;
    let (raw_output, canonical_output) = noncanonical_output(&root);
    let input = completed_playlist_input(&backend, &raw_output, "raw-replay").await;

    // A stale single-video command must not create the destination or
    // consume the playlist before its real admission.
    let mut stale = input.clone();
    stale.playlist = None;
    let error = add_inspection_result_to_queue(backend.clone(), stale)
        .await
        .unwrap_err();
    assert_eq!(error.code, "inspection_result_kind");
    assert!(!canonical_output.exists());

    let mut invalid = input.clone();
    invalid.playlist.as_mut().unwrap().entry_indices = vec![1];
    let mut unavailable = input.clone();
    unavailable.compat_config_path = Some(root.join("missing.conf").to_string_lossy().into_owned());
    for rejected in [invalid, unavailable] {
        assert!(add_inspection_result_to_queue(backend.clone(), rejected)
            .await
            .is_err());
        assert!(!canonical_output.exists());
    }

    let first = playlist_receipt(
        add_inspection_result_to_queue(backend.clone(), input.clone())
            .await
            .unwrap(),
    );
    let item = backend.state_store.queue_item(&first.item_ids[0]).unwrap();
    assert_eq!(
        display_output_directory(item.output_dir),
        display_output_directory(
            std::fs::canonicalize(&canonical_output)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        )
    );

    std::fs::remove_dir(&canonical_output).unwrap();
    std::fs::write(
        &canonical_output,
        b"the former output directory is unavailable",
    )
    .unwrap();
    backend.state_store.reset_save_attempts_for_test();
    let replay = playlist_receipt(
        add_inspection_result_to_queue(backend.clone(), input)
            .await
            .expect("a durable receipt must replay without touching the output directory"),
    );
    assert_eq!(replay.item_ids, first.item_ids);
    assert_eq!(backend.state_store.save_attempts_for_test(), 0);

    backend.download_manager.begin_shutdown().await;
    drop(backend);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn playlist_reused_request_id_checks_raw_payload_before_output_filesystem() {
    let (backend, root) = started_backend("playlist-raw-conflict").await;
    let (raw_output, _) = noncanonical_output(&root);
    let input = completed_playlist_input(&backend, &raw_output, "raw-conflict").await;
    add_inspection_result_to_queue(backend.clone(), input.clone())
        .await
        .unwrap();

    let unavailable = root.join("unavailable-output");
    std::fs::write(&unavailable, b"not a directory").unwrap();
    let mut changed = input;
    changed.output_dir = unavailable.to_string_lossy().into_owned();
    backend.state_store.reset_save_attempts_for_test();
    let error = add_inspection_result_to_queue(backend.clone(), changed)
        .await
        .expect_err("the reused request ID has a different raw payload");
    assert_eq!(error.code, "playlist_request_conflict");
    assert_eq!(backend.state_store.save_attempts_for_test(), 0);

    backend.download_manager.begin_shutdown().await;
    drop(backend);
    std::fs::remove_dir_all(root).unwrap();
}
