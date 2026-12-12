use super::reducers::{next_delta, validate_actionable_field};
use super::StateStore;
use crate::app_error::AppError;
use crate::journal::now_ms;
use crate::models::{
    OperationKind, QueueDefault, QueueItemRecord, QueueItemState, QueuePreparation, StateDeltaValue,
};
use std::collections::HashSet;

impl StateStore {
    pub async fn update_queue_output_directory(
        &self,
        output_dir: String,
    ) -> Result<Vec<String>, AppError> {
        validate_actionable_field("output folder", &output_dir)?;
        self.edit_queue_items(|item| {
            let preparing = item.preparation == Some(QueuePreparation::Pending);
            if (!item.state.is_editable() && !preparing)
                || item.state == QueueItemState::Completed
                || item.output_dir == output_dir
            {
                return false;
            }
            item.output_dir.clone_from(&output_dir);
            true
        })
        .await
    }

    pub async fn apply_queue_default(&self, setting: QueueDefault) -> Result<(), AppError> {
        match &setting {
            QueueDefault::Quality(value) if !crate::downloader::is_allowed_quality(value) => {
                return Err(AppError::invalid("Unsupported quality selection."))
            }
            QueueDefault::Format(value) if !crate::downloader::is_allowed_format(value) => {
                return Err(AppError::invalid("Unsupported output format."))
            }
            _ => {}
        }
        self.edit_queue_items(|item| {
            if item.state != QueueItemState::Inert || item.preparation.is_some() {
                return false;
            }
            let (field, value) = match &setting {
                QueueDefault::Quality(value) => (&mut item.quality, value.as_str()),
                QueueDefault::Format(format) => {
                    let value = if !item.has_audio
                        && crate::downloader::AUDIO_FORMATS.contains(&format.as_str())
                    {
                        "mp4"
                    } else {
                        format.as_str()
                    };
                    (&mut item.format, value)
                }
            };
            if field == value {
                return false;
            }
            value.clone_into(field);
            true
        })
        .await?;
        Ok(())
    }

    async fn edit_queue_items(
        &self,
        edit: impl Fn(&mut QueueItemRecord) -> bool,
    ) -> Result<Vec<String>, AppError> {
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        let (mut state, mut deltas, retention_now) = self.durable_candidate()?;
        let downloading_items: HashSet<_> = state
            .operations
            .values()
            .filter(|operation| {
                operation.kind == OperationKind::Download && !operation.state.is_terminal()
            })
            .filter_map(|operation| operation.queue_item_id.clone())
            .collect();
        let mut updated = Vec::new();
        for id in state.queue_order.clone() {
            let Some(item) = state.queue.get_mut(&id) else {
                continue;
            };
            if downloading_items.contains(&id) || !edit(item) {
                continue;
            }
            item.updated_at_ms = now_ms();
            let record = item.snapshot();
            deltas.push(next_delta(
                &mut state,
                StateDeltaValue::QueueItemUpserted(record),
            ));
            updated.push(id);
        }
        if !deltas.is_empty() {
            self.commit_candidate(state, mutation, retention_now, deltas)
                .await?;
        }
        Ok(updated)
    }
}
