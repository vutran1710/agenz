//! Built-in checkpoint stores.
//!
//! * [`MemoryStore`]: process lifetime, the default.
//! * [`SqliteStore`]: one SQLite file (WAL mode), shareable by many processes on one
//!   machine.
//!
//! Both implement [`CheckpointStore`] with compare-and-set on the checkpoint version.
//! [`open_uri`] builds a store from a `checkpoints` URI (`memory`, `sqlite`,
//! `sqlite:///abs.db`, `sqlite://rel.db`, `sqlite::memory:`).

mod memory;
mod sqlite;

use std::sync::Arc;

use agenz_model::{Checkpoint, StoreError};
use agenz_ports::CheckpointStore;

pub use memory::MemoryStore;
pub use sqlite::SqliteStore;

/// The sqlite file used when none is named: `agenz.db` in the working directory.
pub const DEFAULT_SQLITE_FILE: &str = "agenz.db";

/// Open a store from a `checkpoints` URI.
///
/// | URI | Store |
/// |---|---|
/// | `memory`, `memory://` | [`MemoryStore`] |
/// | `sqlite`, `sqlite://` | [`SqliteStore`] on [`DEFAULT_SQLITE_FILE`], created if missing |
/// | `sqlite:///abs/path.db` | [`SqliteStore`] on `/abs/path.db` |
/// | `sqlite://rel/path.db` | [`SqliteStore`] on `rel/path.db` (relative to the working directory) |
/// | `sqlite::memory:` | [`SqliteStore`] in memory (tests) |
pub fn open_uri(uri: &str) -> Result<Arc<dyn CheckpointStore>, StoreError> {
    let uri = uri.trim();
    match uri {
        "memory" | "memory://" => return Ok(Arc::new(MemoryStore::new())),
        "sqlite::memory:" | "sqlite://:memory:" => return Ok(Arc::new(SqliteStore::open_in_memory()?)),
        "sqlite" | "sqlite:" | "sqlite://" => return Ok(Arc::new(SqliteStore::open(DEFAULT_SQLITE_FILE)?)),
        _ => {}
    }
    if let Some(path) = uri.strip_prefix("sqlite://") {
        if path == "/" {
            return Err(StoreError::Io(format!("checkpoint store URI `{uri}` has no file path")));
        }
        return Ok(Arc::new(SqliteStore::open(path)?));
    }
    Err(StoreError::Io(format!(
        "unknown checkpoint store URI `{uri}`: expected `memory`, `sqlite`, `sqlite:///abs/path.db`, `sqlite://rel/path.db` or `sqlite::memory:`"
    )))
}

/// The version a checkpoint saved with `expected` must carry.
fn check_next_version(cp: &Checkpoint, expected: Option<u64>) -> Result<(), StoreError> {
    let want = match expected {
        None => 1,
        Some(v) => v.checked_add(1).ok_or_else(|| StoreError::Corrupt("checkpoint version overflow".into()))?,
    };
    if cp.version != want {
        return Err(StoreError::Corrupt(format!(
            "checkpoint of run {} has version {}, but saving over version {} requires version {want}",
            cp.run_id,
            cp.version,
            expected.map_or_else(|| "none".to_string(), |v| v.to_string()),
        )));
    }
    Ok(())
}
