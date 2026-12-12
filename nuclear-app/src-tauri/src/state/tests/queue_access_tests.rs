use super::*;
use crate::models::CookieConfig;

fn browser_access(browser: &str) -> UpdateQueueItemInput {
    UpdateQueueItemInput {
        cookie_config: Some(Some(CookieConfig {
            enabled: true,
            mode: "browser".into(),
            browser: browser.into(),
            cookie_file: None,
        })),
        compat_config_path: Some(Some("compat.conf".into())),
        ..Default::default()
    }
}

#[tokio::test]
async fn retry_claim_receives_new_access_settings_without_changing_identity_or_filename() {
    let store = test_store();
    let (item, _) = add_item(&store, 1).await;
    store
        .update_queue_item(&item.id, browser_access("chrome"))
        .await
        .unwrap();
    let (work, _) = store
        .enqueue(std::slice::from_ref(&item.id), QueuePriority::Normal)
        .await
        .unwrap();
    let claimed = store.take_next_pending().await.unwrap();
    assert_eq!(
        claimed.queue_item.cookie_config.as_ref().unwrap().browser,
        "chrome"
    );
    store
        .finalize_operation(
            &work[0].operation_id,
            OperationState::Failed,
            Some(AppError::new(
                "cookie_decryption_failed",
                "Cannot decrypt cookies",
            )),
        )
        .await
        .unwrap();
    store
        .update_queue_item(&item.id, browser_access("firefox"))
        .await
        .unwrap();
    let updated = store.queue_item(&item.id).unwrap();
    assert_eq!(
        updated.latest_operation_id.as_deref(),
        Some(work[0].operation_id.as_str())
    );
    assert_eq!(updated.filename_override, item.filename_override);
    assert_eq!(updated.source_url, item.source_url);
    store
        .enqueue(std::slice::from_ref(&item.id), QueuePriority::Front)
        .await
        .unwrap();
    let retried = store.take_next_pending().await.unwrap();
    assert_eq!(
        retried.queue_item.cookie_config.as_ref().unwrap().browser,
        "firefox"
    );
    assert_ne!(retried.operation_id, claimed.operation_id);
}

#[tokio::test]
async fn cleared_access_survives_restart_and_failed_persistence_preserves_old_settings() {
    let root =
        std::env::temp_dir().join(format!("nuclear-access-restart-{}", uuid::Uuid::new_v4()));
    let journal = root.join("journal.dpapi");
    let diagnostics = root.join("diagnostics");
    let store = StateStore::open_at(journal.clone(), diagnostics.clone()).unwrap();
    let (item, _) = add_item(&store, 1).await;
    store
        .update_queue_item(&item.id, browser_access("chrome"))
        .await
        .unwrap();
    let clear = UpdateQueueItemInput {
        cookie_config: Some(None),
        compat_config_path: Some(None),
        ..Default::default()
    };
    store.fail_next_persistence_for_test();
    assert!(store
        .update_queue_item(&item.id, clear.clone())
        .await
        .is_err());
    assert_eq!(
        store
            .queue_item(&item.id)
            .unwrap()
            .cookie_config
            .unwrap()
            .browser,
        "chrome"
    );
    store.update_queue_item(&item.id, clear).await.unwrap();
    drop(store);
    let reopened = StateStore::open_at(journal, diagnostics).unwrap();
    let item = reopened.queue_item(&item.id).unwrap();
    assert!(item.cookie_config.is_none());
    assert!(item.compat_config_path.is_none());
    drop(reopened);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn queued_and_claimed_items_reject_access_updates_even_with_a_filename() {
    let store = test_store();
    let (item, _) = add_item(&store, 1).await;
    store
        .enqueue(std::slice::from_ref(&item.id), QueuePriority::Normal)
        .await
        .unwrap();
    let patch = UpdateQueueItemInput {
        filename_override: Some(Some("Mixed edit".into())),
        ..browser_access("firefox")
    };
    assert!(store
        .update_queue_item(&item.id, patch.clone())
        .await
        .is_err());
    store.take_next_pending().await.unwrap();
    assert!(store.update_queue_item(&item.id, patch).await.is_err());
    let unchanged = store.queue_item(&item.id).unwrap();
    assert!(unchanged.cookie_config.is_none());
    assert!(unchanged.filename_override.is_none());
}

#[tokio::test]
async fn pending_cancellation_assigns_one_finalizer_before_next_claim() {
    let store = test_store();
    let (first, _) = add_item(&store, 1).await;
    let (second, _) = add_item(&store, 2).await;
    let (jobs, _) = store
        .enqueue(&[first.id, second.id], QueuePriority::Normal)
        .await
        .unwrap();
    let id = &jobs[0].operation_id;
    assert!(store.mark_cancelling(id, true).await.unwrap().1);
    assert!(!store.mark_cancelling(id, true).await.unwrap().1);
    let next = store.take_next_pending().await.unwrap();
    assert_eq!(next.operation_id, jobs[1].operation_id);
    assert!(
        !store
            .mark_cancelling(&next.operation_id, true)
            .await
            .unwrap()
            .1
    );
    store
        .finalize_operation(id, OperationState::Cancelled, None)
        .await
        .unwrap();
    assert_eq!(store.operation_state(id), Some(OperationState::Cancelled));
}

#[tokio::test]
async fn saturated_webm_staging_preserves_webm_order_without_blocking_other_formats() {
    let store = test_store();
    let mut ids = vec![];
    for index in 1..=7 {
        let (item, _) = add_item(&store, index).await;
        if index < 7 {
            store
                .update_queue_item(
                    &item.id,
                    UpdateQueueItemInput {
                        format: Some("webm".into()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        ids.push(item.id);
    }
    store.enqueue(&ids, QueuePriority::Normal).await.unwrap();
    assert_eq!(
        store.take_transfer(false).await.unwrap().queue_item.id,
        ids[6]
    );
    assert!(store.take_transfer(false).await.is_none());
    for id in &ids[..6] {
        assert_eq!(&store.take_transfer(true).await.unwrap().queue_item.id, id);
    }
}
