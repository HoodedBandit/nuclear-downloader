use super::*;
use crate::state::OutputEdit;

#[tokio::test]
async fn outputs_are_independent_and_survive_restart() {
    let root = std::env::temp_dir().join(format!("nuclear-direct-{}", uuid::Uuid::new_v4()));
    let open = || StateStore::open_at(root.join("queue.dpapi"), root.join("logs")).unwrap();
    let store = open();
    let (item, _) = add_item(&store, 0).await;
    let ids = store
        .edit_outputs(std::slice::from_ref(&item.id), OutputEdit::Duplicate)
        .await
        .unwrap();
    assert_ne!(ids[0], item.id);
    let copy = store.queue_item(&ids[0]).unwrap();
    assert_eq!(copy.format, "mp3");
    assert_eq!(copy.source_url, item.source_url);
    assert_eq!(copy.source_media_id, item.source_media_id);
    assert_eq!(copy.state, QueueItemState::Inert);
    assert!(copy.published_output.is_none() && copy.latest_operation_id.is_none());
    store
        .edit_outputs(&ids, OutputEdit::Format("flac".into()))
        .await
        .unwrap();
    store
        .edit_outputs(&ids, OutputEdit::Folder(root.to_string_lossy().to_string()))
        .await
        .unwrap();
    drop(store);
    let restored = open().snapshot().unwrap();
    assert_eq!(restored.queue.len(), 2);
    assert_eq!(restored.queue[0].format, item.format);
    assert_eq!(restored.queue[1].format, "flac");
    assert_ne!(restored.queue[0].output_dir, restored.queue[1].output_dir);
}

#[tokio::test]
async fn persistence_failure_rolls_back_output_changes() {
    for change in [OutputEdit::Duplicate, OutputEdit::Format("mkv".into())] {
        let store = test_store();
        let ids = [
            add_item(&store, 1).await.0.id,
            add_item(&store, 2).await.0.id,
        ];
        let before = store.snapshot().unwrap();
        store.fail_next_persistence_for_test();
        assert!(store.edit_outputs(&ids, change).await.is_err());
        let after = store.snapshot().unwrap();
        assert_eq!(after.queue.len(), before.queue.len());
        for (a, b) in before.queue.iter().zip(&after.queue) {
            assert_eq!(
                (&a.id, &a.format, &a.quality),
                (&b.id, &b.format, &b.quality)
            );
        }
    }
}

#[tokio::test]
async fn stale_or_active_batch_changes_nothing() {
    let store = test_store();
    let (a, _) = add_item(&store, 1).await;
    let (b, _) = add_item(&store, 2).await;
    store
        .enqueue(std::slice::from_ref(&b.id), QueuePriority::Normal)
        .await
        .unwrap();
    let before = store.snapshot().unwrap();
    for ids in [
        vec![],
        vec![a.id.clone(), b.id.clone()],
        vec![a.id.clone(), a.id.clone()],
        vec![a.id.clone(), "missing".into()],
    ] {
        for edit in [OutputEdit::Format("mkv".into()), OutputEdit::Duplicate] {
            assert!(store.edit_outputs(&ids, edit).await.is_err());
        }
    }
    let after = store.snapshot().unwrap();
    assert_eq!(before.latest_sequence, after.latest_sequence);
    assert_eq!(before.queue.len(), after.queue.len());
    assert_eq!(a.format, after.queue[0].format);
}

#[tokio::test]
async fn validates_batch_fields_and_heights() {
    let store = test_store();
    let ids = [
        add_item(&store, 1).await.0.id,
        add_item(&store, 2).await.0.id,
    ];
    for change in [
        OutputEdit::Format("bogus".into()),
        OutputEdit::Quality("30p".into()),
        OutputEdit::Quality("480p".into()),
        OutputEdit::Folder("".into()),
    ] {
        assert!(store.edit_outputs(&ids, change).await.is_err());
    }
    for f in ["mp4", "webm", "mkv", "mp3", "aac", "flac", "opus", "wav"] {
        store
            .edit_outputs(&ids, OutputEdit::Format(f.into()))
            .await
            .unwrap();
        for id in &ids {
            assert_eq!(store.queue_item(id).unwrap().format, f)
        }
    }
    assert!(store
        .edit_outputs(&ids, OutputEdit::Quality("960p".into()))
        .await
        .is_err());
    store
        .edit_outputs(&ids, OutputEdit::Format("mp4".into()))
        .await
        .unwrap();
    store
        .edit_outputs(&ids, OutputEdit::Quality("960p".into()))
        .await
        .unwrap();
    for id in &ids {
        assert_eq!(store.queue_item(id).unwrap().quality, "960p")
    }
}

#[tokio::test]
async fn silent_video_cannot_create_audio_output() {
    let store = test_store();
    let mut source = video(3);
    source.has_audio = false;
    let (op, _) = store
        .begin_operation(crate::models::OperationKind::Inspection, None)
        .await
        .unwrap();
    store
        .complete_inspection(&op.id, UrlInspection::Video { video: source })
        .await
        .unwrap();
    let ids = [store.add_queue_item(input(op.id)).await.unwrap().0.id];
    assert!(store
        .edit_outputs(&ids, OutputEdit::Format("mp3".into()))
        .await
        .is_err());
    let copy = store
        .edit_outputs(&ids, OutputEdit::Duplicate)
        .await
        .unwrap();
    assert!(["mkv", "mp4"].contains(&store.queue_item(&copy[0]).unwrap().format.as_str()));
}
