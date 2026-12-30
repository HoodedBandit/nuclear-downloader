pub(crate) mod commands;
pub(crate) mod downloads;
pub(crate) mod inspection;
mod maintenance;
pub(crate) mod operations;
pub(crate) mod preparation;
pub(crate) mod queue;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod updates;

use crate::cancellation::CancellationRequests;
use crate::lifecycle::DownloadManager;
use crate::state::StateStore;
use std::sync::Arc;

// Workflow services compose these independent owners. Neither state nor the
// lifecycle coordinator reaches into the other to complete an operation.
#[derive(Clone)]
pub(crate) struct Backend {
    pub(crate) download_manager: DownloadManager,
    pub(crate) state_store: StateStore,
    pub(crate) recent_health: Arc<updates::RecentHealth>,
    pub(crate) cancellations: Arc<CancellationRequests>,
}

impl Backend {
    pub(crate) fn new(download_manager: DownloadManager, state_store: StateStore) -> Self {
        Self {
            download_manager,
            state_store,
            recent_health: Arc::default(),
            cancellations: Arc::default(),
        }
    }
}
