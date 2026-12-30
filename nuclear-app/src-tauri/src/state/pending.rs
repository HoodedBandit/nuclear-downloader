use super::data::StateData;
use super::reducers::{
    ensure_operation_capacity, next_delta, pending_download_index, queue_operation,
};
use super::{QueuedDownload, StateStore, MAX_ACTIVE_OPERATIONS};
use crate::app_error::AppError;
use crate::journal::now_ms;
use crate::models::SharedRecord;
use crate::models::{
    OperationKind, OperationState, QueueItemState, QueuePreparation, QueuePriority, StateDelta,
    StateDeltaValue,
};
use crate::outbox::DeltaBatch;
use std::collections::{HashSet, VecDeque};

// Registration and rollback must only see newly created attempts. A fast
// second command can also reference operations already in the worker pool.
#[derive(Default)]
pub(crate) struct EnqueueBatch {
    pub created: Vec<QueuedDownload>,
    // (input position, existing operation ID) in ascending request order.
    pub reused: Vec<(usize, String)>,
}

impl StateStore {
    #[cfg(test)]
    pub async fn enqueue(
        &self,
        ids: &[String],
        priority: QueuePriority,
    ) -> Result<(Vec<QueuedDownload>, DeltaBatch), AppError> {
        let (batch, deltas) = self
            .enqueue_available(ids, priority, MAX_ACTIVE_OPERATIONS)
            .await?;
        Ok((batch.created, deltas))
    }

    pub(crate) async fn enqueue_available(
        &self,
        ids: &[String],
        priority: QueuePriority,
        capacity: usize,
    ) -> Result<(EnqueueBatch, DeltaBatch), AppError> {
        validate_priority(priority, ids.len())?;
        let mutation = self.inner.mutation_gate.clone().lock_owned().await;
        // The same mutation gate covers validation, candidate creation and commit.
        let mut batch = EnqueueBatch::default();
        let fresh = {
            let state = self.lock()?;
            new_attempts(&state, ids, &mut batch.reused)?
        };
        if fresh.len() > capacity {
            return Err(AppError::busy(
                "The operation queue is limited to 1,000 items.",
            ));
        }
        if fresh.is_empty() {
            return Ok((batch, DeltaBatch::default()));
        }

        let (mut state, mut deltas, retention_now) = self.durable_candidate()?;
        batch.created = append_attempts(&mut state, &mut deltas, &fresh, priority, now_ms())?;
        let deltas = self
            .commit_candidate(state, mutation, retention_now, deltas)
            .await?;
        self.inner.pending_notify.notify_waiters();
        self.inner.preparation_notify.notify_waiters();
        Ok((batch, deltas))
    }

    pub fn pending_operation_ids(&self) -> Vec<String> {
        self.lock()
            .map(|state| {
                state
                    .pending_downloads
                    .iter()
                    .chain(state.pending_preparations.iter())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub async fn wait_pending_available(&self) {
        self.wait_transfer(true).await
    }

    pub(crate) async fn wait_transfer(&self, allow_webm: bool) {
        loop {
            let notified = self.inner.pending_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self
                .lock()
                .is_ok_and(|state| pending_download_index(&state, allow_webm).is_some())
            {
                return;
            }
            notified.await;
        }
    }

    #[cfg(test)]
    pub async fn take_next_pending(&self) -> Option<QueuedDownload> {
        self.take_transfer(true).await
    }

    pub(crate) async fn take_transfer(&self, allow_webm: bool) -> Option<QueuedDownload> {
        let _mutation = self.inner.mutation_gate.lock().await;
        let mut state = self.lock().ok()?;
        let index = pending_download_index(&state, allow_webm)?;
        let operation_id = state.pending_downloads.remove(index)?;
        let item = state
            .operations
            .get(&operation_id)?
            .queue_item_id
            .as_ref()?;
        Some(QueuedDownload {
            operation_id,
            queue_item: state.queue.get(item)?.share(),
        })
    }

    pub async fn wait_preparation_available(&self) {
        loop {
            let notified = self.inner.preparation_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.lock().is_ok_and(|state| preparation_available(&state)) {
                return;
            }
            notified.await;
        }
    }

    pub async fn take_next_preparation(&self) -> Option<QueuedDownload> {
        let _mutation = self.inner.mutation_gate.lock().await;
        let mut state = self.lock().ok()?;
        if state.draining {
            return None;
        }
        take_preparation(&mut state)
    }

    pub(crate) async fn release_pending(&self, ids: &[String]) -> Result<(), AppError> {
        let finished: HashSet<_> = ids.iter().collect();
        let _mutation = self.inner.mutation_gate.lock().await;
        let mut state = self.lock()?;
        state.pending_downloads.retain(|id| !finished.contains(id));
        state
            .pending_preparations
            .retain(|id| !finished.contains(id));
        Ok(())
    }

    #[cfg(test)]
    pub async fn cancel_pending(&self, operation_id: &str) -> bool {
        let _mutation = self.inner.mutation_gate.lock().await;
        let Ok(mut state) = self.lock() else {
            return false;
        };
        remove_operation(&mut state, operation_id)
    }
}

fn validate_priority(priority: QueuePriority, count: usize) -> Result<(), AppError> {
    if count == 0 || count > super::MAX_QUEUE_ITEMS {
        return Err(AppError::invalid("Select between 1 and 1,000 queue items."));
    }
    if priority == QueuePriority::Front && count != 1 {
        Err(AppError::invalid(
            "Front priority accepts exactly one queue item.",
        ))
    } else {
        Ok(())
    }
}

fn new_attempts<'a>(
    state: &StateData,
    ids: &'a [String],
    reused: &mut Vec<(usize, String)>,
) -> Result<Vec<&'a str>, AppError> {
    if state.maintenance_active || state.draining {
        return Err(AppError::busy(
            "New work is paused while maintenance or cancellation is active.",
        ));
    }
    let mut unique = HashSet::with_capacity(ids.len());
    let mut fresh = Vec::with_capacity(ids.len());
    for (index, id) in ids.iter().enumerate() {
        if !unique.insert(id) {
            return Err(AppError::invalid(
                "A queue item was requested more than once.",
            ));
        }
        let item = state
            .queue
            .get(id)
            .ok_or_else(|| AppError::not_found("queue item"))?;
        let operation = item
            .latest_operation_id
            .as_ref()
            .and_then(|id| state.operations.get(id))
            .filter(|operation| !operation.state.is_terminal());
        if operation.is_none() && item.state.is_editable() {
            fresh.push(id.as_str());
            continue;
        }
        // Reuse only the live owner of this row. An attempt winding down
        // cannot satisfy a request to start work.
        let owner = operation
            .filter(|op| {
                op.queue_item_id.as_ref() == Some(id)
                    && matches!(item.state, QueueItemState::Queued | QueueItemState::Running)
                    && matches!(
                        op.state,
                        OperationState::Queued | OperationState::Starting | OperationState::Running
                    )
                    && matches!(op.kind, OperationKind::Download | OperationKind::Inspection)
            })
            .ok_or_else(|| {
                AppError::new(
                    "queue_item_active",
                    "The current attempt is still stopping. Wait for it to finish before retrying.",
                )
                .retryable(true)
            })?;
        reused.push((index, owner.id.clone()));
    }
    ensure_operation_capacity(state, fresh.len(), MAX_ACTIVE_OPERATIONS)?;
    Ok(fresh)
}

fn append_attempts(
    state: &mut StateData,
    deltas: &mut Vec<StateDelta>,
    ids: &[&str],
    priority: QueuePriority,
    now: u64,
) -> Result<Vec<QueuedDownload>, AppError> {
    let mut work = Vec::with_capacity(ids.len());
    state.operations.reserve(ids.len());
    deltas.reserve(ids.len() * 2);
    for &id in ids {
        let operation_id = uuid::Uuid::new_v4().to_string();
        let item = state
            .queue
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("queue item"))?;
        item.state = QueueItemState::Queued;
        item.latest_operation_id = Some(operation_id.clone());
        item.published_output = None;
        item.updated_at_ms = now;
        let item = item.share();
        deltas.push(next_delta(
            state,
            StateDeltaValue::QueueItemUpserted(item.clone()),
        ));
        let is_preparation = item.preparation == Some(QueuePreparation::Pending);
        let kind = if is_preparation {
            OperationKind::Inspection
        } else {
            OperationKind::Download
        };
        queue_operation(
            state,
            deltas,
            operation_id.clone(),
            kind,
            Some(id.to_owned()),
            now,
        );
        push_pending(state, operation_id.clone(), is_preparation, priority);
        work.push(QueuedDownload {
            operation_id,
            queue_item: item,
        });
    }
    Ok(work)
}

fn push_pending(state: &mut StateData, id: String, preparation: bool, priority: QueuePriority) {
    let pending = if preparation {
        &mut state.pending_preparations
    } else {
        &mut state.pending_downloads
    };
    if priority == QueuePriority::Front {
        pending.push_front(id);
    } else {
        pending.push_back(id);
    }
}

fn preparation_available(state: &StateData) -> bool {
    if state.draining {
        return false;
    }
    state.pending_preparations.iter().any(|id| {
        state.operations.get(id).is_some_and(|operation| {
            operation.state == OperationState::Queued
                && operation
                    .queue_item_id
                    .as_ref()
                    .is_some_and(|id| state.queue.contains_key(id))
        })
    })
}

fn take_preparation(state: &mut StateData) -> Option<QueuedDownload> {
    loop {
        let operation_id = state.pending_preparations.pop_front()?;
        let Some(operation) = state.operations.get(&operation_id) else {
            continue;
        };
        if operation.state != OperationState::Queued || operation.kind != OperationKind::Inspection
        {
            continue;
        }
        let Some(queue_item_id) = operation.queue_item_id.as_ref() else {
            continue;
        };
        let Some(queue_item) = state.queue.get(queue_item_id).map(SharedRecord::share) else {
            continue;
        };
        return Some(QueuedDownload {
            operation_id,
            queue_item,
        });
    }
}

fn remove_pending(pending: &mut VecDeque<String>, operation_id: &str) -> bool {
    let before = pending.len();
    pending.retain(|candidate| candidate != operation_id);
    before != pending.len()
}

pub(super) fn remove_operation(state: &mut StateData, id: &str) -> bool {
    remove_pending(&mut state.pending_downloads, id)
        | remove_pending(&mut state.pending_preparations, id)
}
