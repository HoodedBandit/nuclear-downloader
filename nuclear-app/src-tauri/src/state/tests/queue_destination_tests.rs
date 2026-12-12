use super::*;

#[tokio::test]
async fn destination_change_includes_retryable_states_and_survives_restart() {
    let root = std::env::temp_dir().join(format!("nuclear-folder-{}", uuid::Uuid::new_v4()));
    let journal = root.join("journal.dpapi");
    let diagnostics = root.join("diagnostics");
    let store = StateStore::open_at(journal.clone(), diagnostics.clone()).unwrap();
    let mut eligible = Vec::new();
    for (index, outcome) in [
        OperationState::Failed,
        OperationState::Cancelled,
        OperationState::Interrupted,
        OperationState::Completed,
    ]
    .into_iter()
    .enumerate()
    {
        let (item, _) = add_item(&store, index).await;
        let (work, _) = store
            .enqueue(std::slice::from_ref(&item.id), QueuePriority::Normal)
            .await
            .unwrap();
        store.take_next_pending().await.unwrap();
        store
            .finalize_operation(&work[0].operation_id, outcome, None)
            .await
            .unwrap();
        if outcome != OperationState::Completed {
            eligible.push(item.id);
        }
    }
    assert_eq!(
        store
            .update_queue_output_directory("C:\\Recovered".into())
            .await
            .unwrap(),
        eligible
    );
    drop(store);
    let store = StateStore::open_at(journal, diagnostics).unwrap();
    for id in eligible {
        assert_eq!(store.queue_item(&id).unwrap().output_dir, "C:\\Recovered");
    }
    assert_ne!(
        store.snapshot().unwrap().queue.last().unwrap().output_dir,
        "C:\\Recovered"
    );
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn destination_change_is_atomic_and_excludes_submitted_items() {
    let store = test_store();
    let (ready, _) = add_item(&store, 1).await;
    let (waiting, _) = add_item(&store, 2).await;
    store
        .enqueue(std::slice::from_ref(&waiting.id), QueuePriority::Normal)
        .await
        .unwrap();
    let before = store.snapshot().unwrap();
    store.fail_next_persistence_for_test();
    assert!(store
        .update_queue_output_directory("C:\\New".into())
        .await
        .is_err());
    assert_eq!(
        store.queue_item(&ready.id).unwrap().output_dir,
        ready.output_dir
    );
    let ids = store
        .update_queue_output_directory("C:\\New".into())
        .await
        .unwrap();
    assert_eq!(ids, vec![ready.id.clone()]);
    assert_eq!(store.queue_item(&ready.id).unwrap().output_dir, "C:\\New");
    assert_eq!(
        store
            .take_next_pending()
            .await
            .unwrap()
            .queue_item
            .output_dir,
        waiting.output_dir
    );
    assert_eq!(
        store
            .snapshot()
            .unwrap()
            .queue
            .iter()
            .map(|i| &i.id)
            .collect::<Vec<_>>(),
        before.queue.iter().map(|i| &i.id).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn admission_waits_for_the_destination_commit() {
    let store = test_store();
    let (item, _) = add_item(&store, 1).await;
    let pause = store.pause_next_commit_for_test();
    let changing_store = store.clone();
    let changing = tokio::spawn(async move {
        changing_store
            .update_queue_output_directory("C:\\New".into())
            .await
    });
    pause.wait_entered().await;
    let submitting_store = store.clone();
    let submitting = tokio::spawn(async move {
        submitting_store
            .enqueue(&[item.id], QueuePriority::Normal)
            .await
    });
    tokio::task::yield_now().await;
    assert!(!submitting.is_finished());
    pause.release();
    changing.await.unwrap().unwrap();
    submitting.await.unwrap().unwrap();
    assert_eq!(
        store
            .take_next_pending()
            .await
            .unwrap()
            .queue_item
            .output_dir,
        "C:\\New"
    );
}
