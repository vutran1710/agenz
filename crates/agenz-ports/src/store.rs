use agenz_model::{Checkpoint, RunId, RunStatus, StoreError};
use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};

/// Filter for [`CheckpointStore::list`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunFilter {
    pub agent: Option<String>,
    pub status: Option<RunStatus>,
    pub limit: Option<u32>,
}

/// A row of [`CheckpointStore::list`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: RunId,
    pub agent: String,
    pub status: RunStatus,
    pub version: u64,
    pub updated_at_ms: u64,
}

/// Where checkpoints live.
#[async_trait]
pub trait CheckpointStore: Send + Sync {
    /// The latest checkpoint of a run.
    async fn load(&self, run: RunId) -> Result<Option<Checkpoint>, StoreError>;

    /// Compare-and-set: store `cp` only if the stored version equals `expected`
    /// (`None` = the run must not exist yet). `cp.version` is the new version and must
    /// be `expected + 1` (or 1). Fails with [`StoreError::Conflict`] otherwise.
    async fn save(&self, cp: &Checkpoint, expected: Option<u64>) -> Result<(), StoreError>;

    /// Delete terminal runs last updated before `before_ms` (unix ms). Returns how many.
    async fn purge(&self, before_ms: u64) -> Result<u64, StoreError>;

    /// List runs, newest first.
    async fn list(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError>;

    /// Notify on every save of `run`, if the store can. `None` means callers poll.
    fn watch(&self, _run: RunId) -> Option<BoxStream<'static, Checkpoint>> {
        None
    }
}
