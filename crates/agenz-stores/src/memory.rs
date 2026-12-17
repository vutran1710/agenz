//! The in-process store.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use agenz_model::{Checkpoint, RunId, StoreError};
use agenz_ports::{CheckpointStore, RunFilter, RunSummary, async_trait};

use crate::check_next_version;

/// Checkpoints in a map, for the life of the process. Compare-and-set on `version`.
#[derive(Debug, Default)]
pub struct MemoryStore {
    runs: Mutex<HashMap<RunId, Checkpoint>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many runs are stored.
    pub fn len(&self) -> usize {
        self.runs().len()
    }

    pub fn is_empty(&self) -> bool {
        self.runs().is_empty()
    }

    fn runs(&self) -> MutexGuard<'_, HashMap<RunId, Checkpoint>> {
        // A panic while holding the lock cannot leave a half-written entry (every
        // mutation is a single insert or retain), so a poisoned map is still sound.
        self.runs.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[async_trait]
impl CheckpointStore for MemoryStore {
    async fn load(&self, run: RunId) -> Result<Option<Checkpoint>, StoreError> {
        Ok(self.runs().get(&run).cloned())
    }

    async fn save(&self, cp: &Checkpoint, expected: Option<u64>) -> Result<(), StoreError> {
        let mut runs = self.runs();
        let actual = runs.get(&cp.run_id).map(|c| c.version);
        if actual != expected {
            return Err(StoreError::Conflict { expected, actual });
        }
        check_next_version(cp, expected)?;
        runs.insert(cp.run_id, cp.clone());
        Ok(())
    }

    async fn purge(&self, before_ms: u64) -> Result<u64, StoreError> {
        let mut runs = self.runs();
        let before = runs.len();
        runs.retain(|_, c| !(c.status.is_terminal() && c.updated_at_ms < before_ms));
        Ok((before - runs.len()) as u64)
    }

    async fn list(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError> {
        let runs = self.runs();
        let mut out: Vec<RunSummary> = runs
            .values()
            .filter(|c| filter.agent.as_deref().is_none_or(|a| a == c.agent.name))
            .filter(|c| filter.status.is_none_or(|s| s == c.status))
            .map(|c| RunSummary {
                run_id: c.run_id,
                agent: c.agent.name.clone(),
                status: c.status,
                version: c.version,
                updated_at_ms: c.updated_at_ms,
            })
            .collect();
        // Newest first; run ids (UUID v7) break ties deterministically.
        out.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms).then(b.run_id.cmp(&a.run_id)));
        if let Some(l) = filter.limit {
            out.truncate(l as usize);
        }
        Ok(out)
    }
}
