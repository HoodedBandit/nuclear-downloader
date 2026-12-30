use super::reducers::{upsert_queue_item, validate_actionable_field};
use super::{StateData, StateStore, MAX_QUEUE_ITEMS};
use crate::app_error::AppError;
use crate::downloader;
use crate::journal::now_ms;
use crate::models::{OperationKind, OperationState, QueueItemRecord, QueueItemState, SharedRecord};
use std::collections::HashSet;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum OutputEdit {
    Format(String),
    Quality(String),
    Folder(String),
    Duplicate,
}

impl StateStore {
    /// Resolve a completed output by queue ID without retaining a snapshot
    /// or checking the disk while the state is locked.
    pub(crate) fn published_path(&self, item_id: &str) -> Result<std::path::PathBuf, AppError> {
        let state = self.lock()?;
        let item = state.queue.get(item_id).ok_or_else(|| {
            AppError::new("item_missing", "This download is no longer in the queue.")
        })?;
        if item.state != QueueItemState::Completed {
            return Err(AppError::new(
                "output_unavailable",
                "This download has no completed output to show.",
            ));
        }
        item.published_output
            .as_ref()
            .or_else(|| {
                // Older journals recorded the path only on the last attempt.
                let operation = state.operations.get(item.latest_operation_id.as_ref()?)?;
                if operation.queue_item_id.as_deref() != Some(item_id)
                    || operation.state != OperationState::Completed
                    || operation.kind != OperationKind::Download
                {
                    return None;
                }
                operation.published_output.as_ref()
            })
            .map(|output| std::path::PathBuf::from(&output.path))
            .ok_or_else(|| {
                AppError::new(
                    "output_unavailable",
                    "This download has no recorded output file.",
                )
            })
    }

    /// Validate and edit the entire selection under one gate. A stale selection
    /// or a failed journal write must not leave a partially edited queue.
    pub(crate) async fn edit_outputs(
        &self,
        ids: &[String],
        change: OutputEdit,
    ) -> Result<Vec<String>, AppError> {
        if ids.is_empty()
            || ids.len() > MAX_QUEUE_ITEMS
            || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        {
            return Err(AppError::invalid("Select distinct queue items."));
        }
        let change = match change {
            OutputEdit::Folder(path) => {
                validate_actionable_field("output folder", &path)?;
                // Folder validation can create directories. Reject an already
                // stale selection before touching disk, then recheck below.
                {
                    let state = self.lock()?;
                    editable_outputs(&state, ids, false)?;
                }
                OutputEdit::Folder(downloader::validate_output_directory(&path).await?)
            }
            OutputEdit::Quality(ref value) if !downloader::is_allowed_quality(value) => {
                return Err(AppError::invalid("Unsupported quality selection."));
            }
            OutputEdit::Format(ref value) if !downloader::is_allowed_format(value) => {
                return Err(AppError::invalid("Unsupported output format."));
            }
            other => other,
        };
        let duplicate = matches!(change, OutputEdit::Duplicate);
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let (mut state, mut deltas, retention_now) = self.durable_candidate()?;
        let rows = editable_outputs(&state, ids, duplicate)?;
        let now = now_ms();
        // Mutate the isolated candidate. Nothing is visible until every
        // edit succeeds and the single journal write completes.
        let mut selected = Vec::with_capacity(rows.len());
        for mut item in rows {
            let modified = apply_output(&mut item, &change, now)?;
            selected.push(item.id.clone());
            if modified {
                item.updated_at_ms = now;
                deltas.push(upsert_queue_item(&mut state, item));
            }
        }
        if !deltas.is_empty() {
            self.commit_candidate(state, mutation, retention_now, deltas)
                .await?;
        }
        Ok(selected)
    }
}

fn editable_outputs(
    state: &StateData,
    ids: &[String],
    duplicate: bool,
) -> Result<Vec<SharedRecord<QueueItemRecord>>, AppError> {
    if duplicate && state.queue.len() + ids.len() > MAX_QUEUE_ITEMS {
        return Err(AppError::new(
            "queue_limit",
            format!("The queue is limited to {MAX_QUEUE_ITEMS} items."),
        ));
    }
    let busy: HashSet<_> = state
        .operations
        .values()
        .filter(|op| !op.state.is_terminal())
        .filter_map(|op| op.queue_item_id.as_deref())
        .collect();
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        let item = state
            .queue
            .get(id)
            .ok_or_else(|| AppError::not_found("queue item"))?;
        if !item.state.is_editable()
            || busy.contains(id.as_str())
            || item.preparation.is_some()
            || (!duplicate && item.state == QueueItemState::Completed)
        {
            return Err(AppError::new(
                "queue_item_active",
                "The selection changed. Choose prepared files and try again.",
            ));
        }
        rows.push(item.clone());
    }
    Ok(rows)
}

fn apply_output(
    item: &mut SharedRecord<QueueItemRecord>,
    change: &OutputEdit,
    now: u64,
) -> Result<bool, AppError> {
    match change {
        OutputEdit::Format(format) => {
            if !item.has_audio && downloader::AUDIO_FORMATS.contains(&format.as_str()) {
                return Err(AppError::invalid("A selected file has no audio track."));
            }
            if item.format == *format {
                return Ok(false);
            }
            item.format.clone_from(format);
        }
        OutputEdit::Quality(quality) => {
            if downloader::AUDIO_FORMATS.contains(&item.format.as_str()) {
                return Err(AppError::invalid(
                    "Choose a video format before setting a height.",
                ));
            }
            if quality != "best" {
                let cap = quality
                    .trim_end_matches('p')
                    .parse::<u32>()
                    .unwrap_or_default();
                if cap < 100
                    || (!item.available_qualities.is_empty()
                        && item
                            .available_qualities
                            .iter()
                            .filter_map(|q| q.trim_end_matches('p').parse::<u32>().ok())
                            .all(|h| h > cap))
                {
                    return Err(AppError::invalid(
                        "The height limit is below the smallest available resolution.",
                    ));
                }
            }
            if item.quality == *quality {
                return Ok(false);
            }
            item.quality.clone_from(quality);
        }
        OutputEdit::Folder(path) if item.output_dir == *path => return Ok(false),
        OutputEdit::Folder(path) => item.output_dir.clone_from(path),
        OutputEdit::Duplicate => {
            // Preserve inspected identity, multi-video selection and access.
            // An additional output never owns the source's attempts or files.
            item.id = uuid::Uuid::new_v4().to_string();
            item.format = if downloader::AUDIO_FORMATS.contains(&item.format.as_str()) {
                "mp4"
            } else if item.has_audio {
                "mp3"
            } else if item.format == "mkv" {
                "mp4"
            } else {
                "mkv"
            }
            .to_owned();
            item.state = QueueItemState::Inert;
            item.latest_operation_id = None;
            item.preparation_operation_id = None;
            item.published_output = None;
            item.created_at_ms = now;
        }
    }
    Ok(true)
}
