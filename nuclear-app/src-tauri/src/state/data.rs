use crate::app_error::AppError;
use crate::journal::PersistentJournal;
use crate::models::SharedRecord;
use crate::models::{
    MediaSelection, OperationSnapshot, PendingAppUpdateRecovery, PersistenceHealth, PlaylistEntry,
    QueueItemRecord, RuntimeReadiness, UrlInspection, VideoInfo, APP_SCHEMA_VERSION,
};
use indexmap::IndexMap;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

pub(super) const MAX_RETAINED_INSPECTION_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub(super) struct InspectionRetentionBudget {
    retained: HashMap<usize, (Weak<UrlInspection>, usize)>,
}

impl InspectionRetentionBudget {
    pub(super) fn retain(
        &mut self,
        inspection: UrlInspection,
    ) -> Result<Arc<UrlInspection>, AppError> {
        self.retained
            .retain(|_, (inspection, _)| inspection.strong_count() != 0);
        let retained_bytes = self
            .retained
            .values()
            .map(|(_, bytes)| *bytes)
            .sum::<usize>();
        let bytes = estimate_inspection_allocation(&inspection);
        if retained_bytes.saturating_add(bytes) > MAX_RETAINED_INSPECTION_BYTES {
            return Err(AppError::new(
                "inspection_retention_limit",
                "Completed inspection results reached the 16 MiB retention limit. Add or dismiss earlier results, then retry.",
            )
            .retryable(true));
        }
        let inspection = Arc::new(inspection);
        self.retained.insert(
            Arc::as_ptr(&inspection) as usize,
            (Arc::downgrade(&inspection), bytes),
        );
        Ok(inspection)
    }
}

#[derive(Clone)]
pub(super) struct StateData {
    pub(super) sequence: u64,
    // Snapshots and journal records use insertion order. Worker priority
    // stays independent in the pending deques below.
    pub(super) queue: IndexMap<String, SharedRecord<QueueItemRecord>>,
    pub(super) operations: IndexMap<String, SharedRecord<OperationSnapshot>>,
    pub(super) pending_downloads: VecDeque<String>,
    pub(super) pending_preparations: VecDeque<String>,
    pub(super) runtime_readiness: RuntimeReadiness,
    pub(super) maintenance_active: bool,
    pub(super) draining: bool,
    pub(super) maintenance_owner: Option<String>,
    pub(super) persistence_health: PersistenceHealth,
    pub(super) pending_app_update: Option<PendingAppUpdateRecovery>,
}

impl StateData {
    pub(super) fn persistence_journal(&self) -> PersistentJournal {
        PersistentJournal {
            schema_version: APP_SCHEMA_VERSION,
            revision: self.sequence,
            queue: self
                .queue
                .values()
                .cloned()
                .map(|mut item| {
                    // Preparation links have a separate field on disk. Leave
                    // ordinary downloads completely shared with live state.
                    if item.preparation == Some(crate::models::QueuePreparation::Pending)
                        && item
                            .latest_operation_id
                            .as_ref()
                            .and_then(|id| self.operations.get(id))
                            .is_some_and(|operation| {
                                operation.kind == crate::models::OperationKind::Inspection
                                    && operation.queue_item_id.as_ref() == Some(&item.id)
                            })
                    {
                        item.preparation_operation_id = item.latest_operation_id.take();
                    }
                    item
                })
                .collect(),
            operations: self
                .operations
                .values()
                .cloned()
                .map(|mut operation| {
                    if operation.inspection_result.is_some() {
                        operation.inspection_result = None;
                    }
                    operation
                })
                .collect(),
            pending_app_update: self.pending_app_update.clone(),
        }
    }
}

// Keep the existing conservative fixed allowance for each nested video.
// Measure the stored capacities, since cloning can discard spare capacity.
const INSPECTION_BASE: usize = size_of::<UrlInspection>() + 2 * size_of::<usize>();

fn selection_bytes(selection: &MediaSelection) -> usize {
    selection
        .entry_id
        .capacity()
        .saturating_add(selection.extractor_key.capacity())
}

fn estimate_video_allocation(video: &VideoInfo) -> usize {
    [
        video.id.capacity(),
        video.title.capacity(),
        video.channel.as_ref().map_or(0, String::capacity),
        video.thumbnail.as_ref().map_or(0, String::capacity),
        video.url.capacity(),
        video.selection.as_ref().map_or(0, selection_bytes),
        video
            .available_qualities
            .capacity()
            .saturating_mul(size_of::<String>()),
        video
            .available_qualities
            .iter()
            .map(String::capacity)
            .fold(0usize, usize::saturating_add),
    ]
    .into_iter()
    .fold(INSPECTION_BASE, usize::saturating_add)
}

pub(crate) fn estimate_inspection_allocation(inspection: &UrlInspection) -> usize {
    match inspection {
        UrlInspection::Video { video } => estimate_video_allocation(video),
        UrlInspection::Playlist { playlist } => {
            let base = [
                playlist.title.capacity(),
                playlist.channel.as_ref().map_or(0, String::capacity),
                playlist
                    .inspection_settings_fingerprint
                    .as_ref()
                    .map_or(0, String::capacity),
                playlist
                    .entries
                    .capacity()
                    .saturating_mul(size_of::<PlaylistEntry>()),
            ]
            .into_iter()
            .fold(INSPECTION_BASE, usize::saturating_add);
            playlist.entries.iter().fold(base, |total, entry| {
                [
                    entry.id.capacity(),
                    entry.title.as_ref().map_or(0, String::capacity),
                    entry.url.capacity(),
                    entry.thumbnail.as_ref().map_or(0, String::capacity),
                    entry.selection.as_ref().map_or(0, selection_bytes),
                    entry.video.as_deref().map_or(0, estimate_video_allocation),
                ]
                .into_iter()
                .fold(total, usize::saturating_add)
            })
        }
    }
}
