//! Offline test of real service calls, the worker pool, and the pinned tools.
//! Run alone. It initializes the process-wide verified cache, just like startup.
use super::*;
use crate::models::{
    AddQueueItemInput, AddQueueItemResult, BeginInspectionInput, OperationState,
    PlaylistAdmissionInput, QueueItemState, QueuePriority,
};
use crate::services::{downloads, inspection, preparation, queue, Backend};
use crate::state::{OutputEdit, StateStore};
use std::sync::Arc;
use tokio::process::{Child, Command};

async fn serve_fixture(root: &Path, name: &str, video: &str, audio: &str) -> (Child, String) {
    let media = root.join(name);
    let port = media.with_extension("port");
    let encoder = resolve_tool_lease("ffmpeg").unwrap().unwrap();
    let layout = if audio == "ac3" {
        "5.1(side)"
    } else {
        "stereo"
    };
    let status = Command::new(encoder.path())
        .args(["-v", "error", "-nostdin"])
        .args(["-f", "lavfi", "-i", "testsrc2=s=320x180:r=10:d=1"])
        .args(["-f", "lavfi", "-i"])
        .arg(format!("anullsrc=r=48000:cl={layout}:d=1"))
        .args(["-c:a", audio, "-c:v", video])
        .arg(&media)
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let mut server = Command::new("node.exe")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../e2e/fixtures/media-server.mjs"
        ))
        .args([&media, &port])
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    loop {
        if let Some(port) = fs::read_to_string(&port)
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
        {
            return (server, format!("http://127.0.0.1:{port}/fixture-video.mp4"));
        }
        assert!(server.try_wait().unwrap().is_none(), "fixture exited");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn verify_media(path: &Path, format: &str, from_vp8: bool, surround: bool) {
    assert_eq!(path.extension().unwrap(), format);
    let probe = resolve_tool_lease("ffprobe").unwrap().unwrap();
    let output = Command::new(probe.path())
        .args(["-v", "error", "-of", "json"])
        .args(["-show_entries", "stream=codec_name,channels,channel_layout"])
        .arg(path)
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let streams = info["streams"].as_array().unwrap();
    if surround {
        let audio = streams.iter().find(|s| s["codec_name"] == "opus").unwrap();
        assert_eq!(audio["channels"], 6);
        assert_eq!(audio["channel_layout"], "5.1");
    }
    let mut codecs: Vec<_> = streams
        .iter()
        .map(|s| s["codec_name"].as_str().unwrap())
        .collect();
    codecs.sort_unstable();
    let expected: &[&str] = match format {
        "mp4" if from_vp8 => &["h264", "opus"],
        "mp4" | "mkv" => &["aac", "h264"],
        "webm" => &["opus", "vp9"],
        "wav" => &["pcm_s16le"],
        other => &[other],
    };
    assert_eq!(codecs, expected, "{}", path.display());
    println!(
        "{format} {codecs:?} {} bytes",
        fs::metadata(path).unwrap().len()
    );
}

async fn expect_completed(store: &StateStore, operation_id: &str) {
    let result = store
        .wait_for_terminal(operation_id, Duration::from_secs(90))
        .await
        .unwrap();
    assert_eq!(
        result.state,
        OperationState::Completed,
        "{:?}",
        result.error
    );
}

async fn queue_fixture(
    backend: &Backend,
    url: String,
    output: &Path,
    playlist: Option<PlaylistAdmissionInput>,
    cookies: &crate::models::CookieConfig,
) -> AddQueueItemResult {
    let inspected = inspection::begin_inspection(
        backend.clone(),
        BeginInspectionInput {
            url,
            cookie_config: Some(cookies.clone()),
            compat_config_path: None,
            selection: None,
        },
    )
    .await
    .unwrap();
    expect_completed(&backend.state_store, &inspected.operation_id).await;
    queue::add_inspection_result_to_queue(
        backend.clone(),
        AddQueueItemInput {
            inspection_operation_id: inspected.operation_id,
            format: "mp4".into(),
            // The loopback server does not advertise the fixture height.
            quality: "180p".into(),
            output_dir: output.to_str().unwrap().into(),
            cookie_config: Some(cookies.clone()),
            compat_config_path: None,
            filename_override: None,
            playlist,
        },
    )
    .await
    .unwrap()
}

async fn another_output(backend: &Backend, id: &str, format: &str) -> String {
    let copy = queue::edit_outputs(backend.clone(), vec![id.to_owned()], OutputEdit::Duplicate)
        .await
        .unwrap();
    queue::edit_outputs(backend.clone(), copy, OutputEdit::Format(format.into()))
        .await
        .unwrap()
        .pop()
        .unwrap()
}

async fn check_rejected_transfers(backend: &Backend, id: &str, output: &Path, media: &Path) {
    let ids = vec![id.to_owned()];
    let quality = |height: &str| {
        queue::edit_outputs(
            backend.clone(),
            ids.clone(),
            OutputEdit::Quality(height.to_owned()),
        )
    };
    let original = fs::read(media).unwrap();
    // Keep the advertised Content-Length and video MIME type. A successful
    // HTTP transfer alone cannot prove that the server returned media.
    // The second response has valid stream metadata at the front but is
    // missing half of its media payload. ffprobe alone accepts this file.
    let longer = media.with_file_name("longer.mp4");
    let encoder = resolve_tool_lease("ffmpeg").unwrap().unwrap();
    let status = Command::new(encoder.path())
        .args(["-v", "error", "-nostdin", "-stream_loop", "1", "-i"])
        .arg(media)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&longer)
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let doubled = fs::read(longer).unwrap();
    assert!(doubled.len() > original.len());
    let junk = vec![b'x'; original.len()];
    for (limit, code, payload) in [
        ("best", "invalid_media", junk.as_slice()),
        ("best", "invalid_media", &doubled[..original.len()]),
        ("100p", "format_unavailable", &original),
    ] {
        fs::write(media, payload).unwrap();
        quality(limit).await.unwrap();
        let jobs = queue::enqueue_queue_items(backend.clone(), ids.clone(), QueuePriority::Normal)
            .await
            .unwrap();
        let failed = backend
            .state_store
            .wait_for_terminal(&jobs[0].operation_id, Duration::from_secs(30))
            .await
            .unwrap();
        fs::write(media, &original).unwrap();
        assert_eq!(failed.state, OperationState::Failed);
        let error = failed.error.unwrap();
        assert_eq!(error.code, code, "{error:?}");
        if limit == "100p" {
            assert!(
                error.summary.contains("180p") && error.summary.contains("100p"),
                "{error:?}"
            );
        }
        assert!(fs::read_dir(output)
            .unwrap()
            .all(|entry| entry.unwrap().path().is_dir()));
        println!("Rejected {code} without publication");
    }
    quality("180p").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Runs real pinned media tools and the Node loopback fixture. Run alone."]
async fn round_trip_all_outputs() {
    let root = std::env::temp_dir().join(format!("nuclear-roundtrip-{}", uuid::Uuid::new_v4()));
    let output = root.join("Media 50% 十二");
    fs::create_dir_all(&output).unwrap();
    let tools = std::env::current_exe().unwrap();
    initialize_runtime_cache_at(
        &VERIFIED_RUNTIME_CACHE,
        root.join("managed"),
        Some(tools.parent().unwrap().parent().unwrap().to_owned()),
        crate::updater::verify_release_signature_for_key,
        CancellationToken::new(),
    )
    .await
    .unwrap()
    .unwrap();
    let before = runtime_hash_counters();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(check_downloader_runtime_cancellable(cancelled)
        .await
        .is_err());
    let open = || StateStore::open_at(root.join("state.dpapi"), root.join("diagnostics")).unwrap();
    let manager = crate::lifecycle::create_download_manager();
    let backend = Backend::new(manager.clone(), open());
    let store = &backend.state_store;
    downloads::spawn_download_workers(Arc::new(|_| {}), store, &manager).unwrap();
    preparation::spawn_preparation_worker(store, &manager).unwrap();
    backend.recent_health.start_initial_check(&manager).unwrap();
    manager.spawn_startup(async { Ok(()) }, |_| {}).unwrap();
    let health = crate::services::updates::check_downloader_runtime(backend.clone(), true)
        .await
        .unwrap();
    assert_eq!(health.source, "bundled");
    let manual = crate::services::updates::check_downloader_runtime(backend.clone(), false)
        .await
        .unwrap();
    assert!(manual.tools.iter().all(|tool| tool.available));
    assert_eq!(manual.tools.len(), health.tools.len());
    assert_eq!(health.tools.len(), REQUIRED_TOOLS.len());
    assert!(health
        .tools
        .iter()
        .all(|tool| tool.available && tool.version.is_some()));
    assert_eq!(
        runtime_hash_counters(),
        before,
        "health should use the pinned snapshot directly"
    );
    let (mut server, url) = tokio::time::timeout(
        Duration::from_secs(30),
        serve_fixture(&root, "fixture.mp4", "libx264", "aac"),
    )
    .await
    .unwrap();
    // Inspect and download concurrently from one read-only export with a UTF-8 BOM.
    let export = root.join("read only 十二.txt");
    let data = b"\xef\xbb\xbf# Netscape HTTP Cookie File\n# Keep this comment\n.test.invalid\tTRUE\t/\tFALSE\t2147483647\ttest\tfixture\n";
    fs::write(&export, data).unwrap();
    let read_only = crate::file_checks::open_for_verification(&export).unwrap();
    let cookies = crate::models::CookieConfig {
        enabled: true,
        mode: "file".into(),
        cookie_file: Some(format!("  {}  ", export.display())),
        browser: "firefox".into(),
    };
    let page = url.replace("fixture-video.mp4", "generic-playlist.html");
    let AddQueueItemResult::Single(item) =
        queue_fixture(&backend, url, &output, None, &cookies).await
    else {
        panic!("expected one video")
    };
    check_rejected_transfers(&backend, &item.id, &output, &root.join("fixture.mp4")).await;
    let mut ids = vec![item.id.clone()];
    // The second MP4 must not replace the first, even if both finish at once.
    let mut formats = vec![
        "mp4", "mp4", "mkv", "webm", "mp3", "flac", "wav", "aac", "opus",
    ];
    for &format in &formats[1..] {
        ids.push(another_output(&backend, &item.id, format).await);
    }
    // The server advertises MP4 even for these WebM bytes. Trust the
    // probed container, encode VP8 and keep the compatible Opus audio.
    let (mut other, vp8_url) = tokio::time::timeout(
        Duration::from_secs(30),
        serve_fixture(&root, "other.webm", "libvpx", "libopus"),
    )
    .await
    .unwrap();
    let AddQueueItemResult::Single(vp8) =
        queue_fixture(&backend, vp8_url, &output, None, &cookies).await
    else {
        panic!("expected one VP8 source")
    };
    ids.push(vp8.id.clone());
    formats.push("mp4");
    let (mut ac3, surround_url) = tokio::time::timeout(
        Duration::from_secs(30),
        serve_fixture(&root, "surround.mp4", "libx264", "ac3"),
    )
    .await
    .unwrap();
    let AddQueueItemResult::Single(surround) =
        queue_fixture(&backend, surround_url, &output, None, &cookies).await
    else {
        panic!("expected one surround source")
    };
    let surround_ids = queue::edit_outputs(
        backend.clone(),
        vec![surround.id.clone()],
        OutputEdit::Format("opus".into()),
    )
    .await
    .unwrap();
    let webm_id = another_output(&backend, &surround.id, "webm").await;
    ids.extend(surround_ids);
    ids.push(webm_id.clone());
    formats.extend(["opus", "webm"]);
    let selection = PlaylistAdmissionInput {
        request_id: uuid::Uuid::new_v4().to_string(),
        entry_indices: vec![1],
    };
    let AddQueueItemResult::Playlist(clips) =
        queue_fixture(&backend, page, &output, Some(selection), &cookies).await
    else {
        panic!("expected embedded clips")
    };
    assert_eq!(clips.item_ids.len(), 1);
    ids.extend(clips.item_ids);
    formats.push("mp4");
    let jobs = queue::enqueue_queue_items(backend.clone(), ids, QueuePriority::Normal)
        .await
        .unwrap();
    assert_eq!(jobs.len(), formats.len());
    for job in jobs {
        expect_completed(store, &job.operation_id).await;
    }
    assert_eq!(fs::read(&export).unwrap(), data);
    drop(read_only);
    manager.begin_shutdown().await;
    manager
        .wait_for_shutdown_tasks(Duration::from_secs(15))
        .await
        .unwrap();
    server.kill().await.unwrap();
    other.kill().await.unwrap();
    ac3.kill().await.unwrap();
    drop(backend);
    let snapshot = open().snapshot().unwrap();
    assert_eq!(snapshot.queue.len(), formats.len());
    let selected = snapshot.queue.last().unwrap().selection.as_ref().unwrap();
    assert_eq!(selected.playlist_index, 2);
    assert_eq!(selected.extractor_key, "HTML5MediaEmbed");
    let destination = fs::canonicalize(&output).unwrap();
    let mut seen = std::collections::HashSet::new();
    for (row, format) in snapshot.queue.iter().zip(formats) {
        assert_eq!(row.state, QueueItemState::Completed);
        assert_eq!(row.format, format);
        let path = fs::canonicalize(&row.published_output.as_ref().unwrap().path).unwrap();
        assert_eq!(path.parent().unwrap(), destination);
        let from_vp8 = row.id == vp8.id;
        if format == "mp4" && !from_vp8 {
            assert_eq!(
                fs::read(&path).unwrap(),
                fs::read(root.join("fixture.mp4")).unwrap()
            );
        }
        tokio::time::timeout(
            Duration::from_secs(15),
            verify_media(
                &path,
                format,
                from_vp8,
                row.id == surround.id || row.id == webm_id,
            ),
        )
        .await
        .unwrap();
        assert!(seen.insert(path));
    }
    let stages = output.join(crate::app_paths::STAGING_ROOT_NAME);
    assert!(!stages.exists() || fs::read_dir(stages).unwrap().next().is_none());
    fs::remove_dir_all(root).unwrap();
}
