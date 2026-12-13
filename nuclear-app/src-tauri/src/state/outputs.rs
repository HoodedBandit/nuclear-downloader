use super::reducers::{next_delta, validate_actionable_field};
use super::{StateStore, MAX_QUEUE_ITEMS};
use crate::app_error::AppError;
use crate::downloader;
use crate::journal::now_ms;
use crate::models::{QueueItemRecord, QueueItemState, StateDeltaValue};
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
                OutputEdit::Folder(downloader::validate_output_directory(&path)?)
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
            .filter_map(|op| op.queue_item_id.clone())
            .collect();
        let now = now_ms();
        let mut changed = Vec::new();
        for id in ids {
            let mut item = state
                .queue
                .get(id)
                .ok_or_else(|| AppError::not_found("queue item"))?
                .snapshot();
            if !item.state.is_editable()
                || busy.contains(id)
                || item.preparation.is_some()
                || (!duplicate && item.state == QueueItemState::Completed)
            {
                return Err(AppError::new(
                    "queue_item_active",
                    "The selection changed. Choose prepared files and try again.",
                ));
            }
            apply_output(&mut item, &change, now)?;
            if duplicate {
                state.queue_order.push(item.id.clone());
            }
            item.updated_at_ms = now;
            changed.push(item.id.clone());
            state.queue.insert(item.id.clone(), item.clone().into());
            deltas.push(next_delta(
                &mut state,
                StateDeltaValue::QueueItemUpserted(item),
            ));
        }
        self.commit_candidate(state, mutation, retention_now, deltas)
            .await?;
        Ok(changed)
    }
}

fn apply_output(item: &mut QueueItemRecord, change: &OutputEdit, now: u64) -> Result<(), AppError> {
    match change {
        OutputEdit::Format(format) => {
            if !item.has_audio && downloader::AUDIO_FORMATS.contains(&format.as_str()) {
                return Err(AppError::invalid("A selected file has no audio track."));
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
            item.quality.clone_from(quality);
        }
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
    Ok(())
}
