use super::*;

#[tokio::test]
async fn queue_output_survives_restart_and_reveal_without_attempt_history() {
    let root = std::env::temp_dir().join(format!("nuclear-output-{}", uuid::Uuid::new_v4()));
    let journal = root.join("journal.dpapi");
    let diagnostics = root.join("diagnostics");
    let store = StateStore::open_at(journal.clone(), diagnostics.clone()).unwrap();
    let (item, _) = add_item(&store, 1).await;
    let output = root.join("published.mp4");
    std::fs::write(&output, b"local fixture").unwrap();
    let (work, _) = store
        .enqueue(std::slice::from_ref(&item.id), QueuePriority::Normal)
        .await
        .unwrap();
    store
        .finalize_download(
            &work[0].operation_id,
            super::super::DownloadTerminalOutcome::Completed {
                filename: Some(output.to_string_lossy().into_owned()),
            },
        )
        .await
        .unwrap();
    drop(store);
    let store = StateStore::open_at(journal, diagnostics).unwrap();
    let mut snapshot = store.snapshot().unwrap();
    snapshot.operations.clear();
    snapshot.queue[0].latest_operation_id = None;
    assert_eq!(
        crate::appearance::published_file(&snapshot, &item.id).unwrap(),
        output
    );
    std::fs::remove_file(&output).unwrap();
    assert_eq!(
        crate::appearance::published_file(&snapshot, &item.id)
            .unwrap_err()
            .code,
        "output_missing"
    );
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn starting_a_new_attempt_clears_the_previous_output() {
    let store = test_store();
    let (item, _) = add_item(&store, 1).await;
    let (work, _) = store
        .enqueue(std::slice::from_ref(&item.id), QueuePriority::Normal)
        .await
        .unwrap();
    store
        .finalize_download(
            &work[0].operation_id,
            super::super::DownloadTerminalOutcome::Completed {
                filename: Some("C:\\Downloads\\old.mp4".into()),
            },
        )
        .await
        .unwrap();
    assert!(store
        .queue_item(&item.id)
        .unwrap()
        .published_output
        .is_some());
    store
        .enqueue(std::slice::from_ref(&item.id), QueuePriority::Normal)
        .await
        .unwrap();
    assert!(store
        .queue_item(&item.id)
        .unwrap()
        .published_output
        .is_none());
}
