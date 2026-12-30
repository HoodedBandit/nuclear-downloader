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
    // A legacy row can resolve the matching completed operation. A modern
    // row must still work after that history is actually dismissed.
    let saved_output = store
        .lock()
        .unwrap()
        .queue
        .get_mut(&item.id)
        .unwrap()
        .published_output
        .take()
        .unwrap();
    assert_eq!(store.published_path(&item.id).unwrap(), output);
    store
        .lock()
        .unwrap()
        .queue
        .get_mut(&item.id)
        .unwrap()
        .published_output = Some(saved_output);
    store
        .dismiss_operation(&work[0].operation_id)
        .await
        .unwrap();
    assert!(store.snapshot().unwrap().operations.is_empty());
    let expected = output.clone();
    let caller = std::thread::current().id();
    crate::services::queue::reveal_download(&store, &item.id, move |path| {
        assert_ne!(std::thread::current().id(), caller);
        assert_eq!(path, expected);
        Ok(())
    })
    .await
    .unwrap();
    std::fs::remove_file(&output).unwrap();
    let error = crate::services::queue::reveal_download(&store, &item.id, |_| {
        panic!("must not launch Explorer for a missing file")
    })
    .await
    .unwrap_err();
    assert_eq!(error.code, "output_missing");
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
