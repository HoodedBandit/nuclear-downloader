use crate::app_error::AppError;
use crate::models::{
    AppStateResyncRequired, OperationSnapshot, QueueItemRecord, StateDelta, StateDeltaValue,
};
use crate::state::estimate_inspection_allocation;
use std::collections::VecDeque;
use std::mem::size_of_val;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

pub(crate) const MAX_OUTBOX_BATCHES: usize = 256;
pub(crate) const MAX_OUTBOX_DELTAS: usize = 4_096;
pub(crate) const MAX_OUTBOX_ESTIMATED_BYTES: usize = 16 * 1024 * 1024;

// The commit receipt and the single reader observe one immutable batch.
// Sharing the Vec also keeps its original backing allocation in place.
pub(crate) type DeltaBatch = Arc<Vec<StateDelta>>;

#[derive(Debug, Clone)]
pub(crate) enum StatePublication {
    Deltas(DeltaBatch),
    ResyncRequired(AppStateResyncRequired),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StateOutboxStats {
    pub(crate) queued_batches: usize,
    pub(crate) queued_deltas: usize,
    pub(crate) estimated_bytes: usize,
    pub(crate) coalesced_resyncs: u64,
}

#[derive(Clone)]
pub(crate) struct StateOutbox {
    inner: Arc<StateOutboxInner>,
}

struct StateOutboxInner {
    queue: Mutex<OutboxQueue>,
    available: Notify,
    reader_claimed: AtomicBool,
}

#[derive(Default)]
struct OutboxQueue {
    items: VecDeque<QueuedBatch>,
    resync_pending: bool,
    delta_count: usize,
    estimated_bytes: usize,
    coalesced_resyncs: u64,
    high_water_sequence: u64,
}

struct QueuedBatch {
    deltas: DeltaBatch,
    estimated_bytes: usize,
}

impl OutboxQueue {
    // An authoritative snapshot supersedes all undelivered deltas. Move the
    // old batches out so their last references can drop outside the lock.
    fn coalesce(&mut self) -> VecDeque<QueuedBatch> {
        self.resync_pending = true;
        self.delta_count = 0;
        self.estimated_bytes = 0;
        self.coalesced_resyncs = self.coalesced_resyncs.saturating_add(1);
        std::mem::take(&mut self.items)
    }
}

pub(crate) struct StateOutboxReader {
    outbox: StateOutbox,
}

impl StateOutbox {
    pub(crate) fn new(initial_sequence: u64) -> Self {
        Self {
            inner: Arc::new(StateOutboxInner {
                queue: Mutex::new(OutboxQueue {
                    high_water_sequence: initial_sequence,
                    ..OutboxQueue::default()
                }),
                available: Notify::new(),
                reader_claimed: AtomicBool::new(false),
            }),
        }
    }

    pub(crate) fn take_reader(&self) -> Result<StateOutboxReader, AppError> {
        if self
            .inner
            .reader_claimed
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(AppError::busy(
                "The application state publisher is already running.",
            ));
        }
        Ok(StateOutboxReader {
            outbox: self.clone(),
        })
    }

    fn lock_queue(&self) -> MutexGuard<'_, OutboxQueue> {
        self.inner.queue.lock().unwrap_or_else(|poisoned| {
            // Durable state lives in the store. Discard possibly inconsistent
            // accounting and tell the consumer to read a fresh snapshot.
            let mut queue = poisoned.into_inner();
            queue.coalesce();
            self.inner.queue.clear_poison();
            self.inner.available.notify_one();
            queue
        })
    }

    pub(crate) fn enqueue(&self, deltas: Vec<StateDelta>, latest_sequence: u64) -> DeltaBatch {
        let deltas = Arc::new(deltas);
        if deltas.is_empty() {
            return deltas;
        }
        if deltas.len() > MAX_OUTBOX_DELTAS {
            self.require_resync(latest_sequence);
            return deltas;
        }
        let storage = ARC_COUNTERS
            + size_of::<Vec<StateDelta>>()
            + deltas.capacity() * size_of::<StateDelta>();
        let estimated_bytes = deltas
            .iter()
            .map(estimate_delta_bytes)
            .fold(storage, usize::saturating_add);
        let mut queue = self.lock_queue();
        queue.high_water_sequence = queue.high_water_sequence.max(latest_sequence);
        if queue.resync_pending
            || queue.items.len() >= MAX_OUTBOX_BATCHES
            || queue.delta_count + deltas.len() > MAX_OUTBOX_DELTAS
            || queue.estimated_bytes.saturating_add(estimated_bytes) > MAX_OUTBOX_ESTIMATED_BYTES
        {
            let discarded = queue.coalesce();
            drop(queue);
            drop(discarded);
        } else {
            queue.delta_count += deltas.len();
            queue.estimated_bytes += estimated_bytes;
            queue.items.push_back(QueuedBatch {
                deltas: Arc::clone(&deltas),
                estimated_bytes,
            });
            drop(queue);
        }
        self.inner.available.notify_one();
        deltas
    }

    pub(crate) fn require_resync(&self, latest_sequence: u64) {
        let mut queue = self.lock_queue();
        queue.high_water_sequence = queue.high_water_sequence.max(latest_sequence);
        let discarded = queue.coalesce();
        drop(queue);
        self.inner.available.notify_one();
        drop(discarded);
    }

    pub(crate) fn stats(&self) -> StateOutboxStats {
        let queue = self.lock_queue();
        StateOutboxStats {
            queued_batches: queue.items.len() + usize::from(queue.resync_pending),
            queued_deltas: queue.delta_count,
            estimated_bytes: queue.estimated_bytes,
            coalesced_resyncs: queue.coalesced_resyncs,
        }
    }

    fn pop(&self) -> Option<StatePublication> {
        let mut queue = self.lock_queue();
        if std::mem::take(&mut queue.resync_pending) {
            return Some(StatePublication::ResyncRequired(AppStateResyncRequired {
                latest_sequence: queue.high_water_sequence,
            }));
        }
        let batch = queue.items.pop_front()?;
        queue.delta_count -= batch.deltas.len();
        queue.estimated_bytes -= batch.estimated_bytes;
        Some(StatePublication::Deltas(batch.deltas))
    }
}

impl StateOutboxReader {
    pub(crate) async fn recv(&self) -> StatePublication {
        loop {
            let available = self.outbox.inner.available.notified();
            tokio::pin!(available);
            available.as_mut().enable();
            if let Some(publication) = self.outbox.pop() {
                return publication;
            }
            available.await;
        }
    }

    pub(crate) fn stats(&self) -> StateOutboxStats {
        self.outbox.stats()
    }

    pub(crate) fn try_recv(&self) -> Option<StatePublication> {
        self.outbox.pop()
    }

    pub(crate) fn require_resync(&self, latest_sequence: u64) {
        self.outbox.require_resync(latest_sequence);
    }
}

impl Drop for StateOutboxReader {
    fn drop(&mut self) {
        self.outbox
            .inner
            .reader_claimed
            .store(false, Ordering::SeqCst);
    }
}

// The batch allocation includes the inline delta variants. Count only
// their retained allocations here, using capacity even for short strings.
fn estimate_delta_bytes(delta: &StateDelta) -> usize {
    match &delta.delta {
        StateDeltaValue::QueueItemUpserted(item) => estimate_queue_item_bytes(item),
        StateDeltaValue::QueueItemsRemoved(ids) => string_list_bytes(ids),
        StateDeltaValue::OperationUpserted(operation) => estimate_operation_bytes(operation),
        StateDeltaValue::OperationRemoved(id) => id.capacity(),
        StateDeltaValue::RuntimeReadinessChanged(_)
        | StateDeltaValue::MaintenanceChanged { .. } => 0,
        StateDeltaValue::PersistenceHealthChanged(health) => {
            health.error.as_ref().map_or(0, error_bytes)
        }
    }
}

fn string_list_bytes(strings: &Vec<String>) -> usize {
    strings.capacity() * size_of::<String>() + strings.iter().map(String::capacity).sum::<usize>()
}

fn error_bytes(error: &AppError) -> usize {
    error.code.capacity()
        + error.summary.capacity()
        + error.detail.as_ref().map_or(0, String::capacity)
        + error.correlation_id.capacity()
}

// Count the full allocation of a shared revision conservatively. It can
// outlive the originating state and become owned solely by the outbox.
const ARC_COUNTERS: usize = 2 * size_of::<usize>();

fn estimate_queue_item_bytes(item: &QueueItemRecord) -> usize {
    size_of_val(item)
        + ARC_COUNTERS
        + item.id.capacity()
        + item.source_url.capacity()
        + item.source_media_id.as_ref().map_or(0, String::capacity)
        + item.title.capacity()
        + string_list_bytes(&item.available_qualities)
        + item
            .published_output
            .as_ref()
            .map_or(0, |output| output.path.capacity())
        + item.format.capacity()
        + item.quality.capacity()
        + item.output_dir.capacity()
        + item.filename_override.as_ref().map_or(0, String::capacity)
        + item.compat_config_path.as_ref().map_or(0, String::capacity)
        + item.selection.as_ref().map_or(0, |selection| {
            selection.entry_id.capacity() + selection.extractor_key.capacity()
        })
        + item
            .preparation_operation_id
            .as_ref()
            .map_or(0, String::capacity)
        + item
            .latest_operation_id
            .as_ref()
            .map_or(0, String::capacity)
        + item.cookie_config.as_ref().map_or(0, |cookie| {
            cookie.mode.capacity()
                + cookie.browser.capacity()
                + cookie.cookie_file.as_ref().map_or(0, String::capacity)
        })
}

fn estimate_operation_bytes(operation: &OperationSnapshot) -> usize {
    size_of_val(operation)
        + ARC_COUNTERS
        + operation.id.capacity()
        + operation.queue_item_id.as_ref().map_or(0, String::capacity)
        + operation.phase.as_ref().map_or(0, String::capacity)
        + operation.correlation_id.capacity()
        + operation.error.as_ref().map_or(0, error_bytes)
        + operation
            .intended_terminal_outcome
            .as_deref()
            .map_or(0, |intended| {
                size_of_val(intended) + intended.error.as_ref().map_or(0, error_bytes)
            })
        + operation
            .inspection_result
            .as_deref()
            .map_or(0, estimate_inspection_allocation)
        + operation
            .published_output
            .as_ref()
            .map_or(0, |output| output.path.capacity())
        + operation.playlist_admission.as_ref().map_or(0, |receipt| {
            receipt.request_id.capacity()
                + receipt.fingerprint.capacity()
                + string_list_bytes(&receipt.item_ids)
        })
}

#[cfg(test)]
mod tests;
