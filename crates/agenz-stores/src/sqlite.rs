//! The SQLite store: one table, WAL mode, compare-and-set inside a transaction.
//!
//! ```sql
//! runs(run_id TEXT PRIMARY KEY, agent TEXT, status TEXT, version INTEGER,
//!      updated_at INTEGER, body TEXT /* the checkpoint as JSON */)
//! ```
//!
//! Every database call runs on Tokio's blocking pool. One connection sits behind a
//! mutex: correctness over throughput. Several processes may open the same file; WAL
//! mode plus `BEGIN IMMEDIATE` and a busy timeout serialize their writers, and the
//! version check inside the write transaction makes `save` a true compare-and-set.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::{Checkpoint, RunId, RunStatus, StoreError};
use agenz_ports::{CheckpointStore, RunFilter, RunSummary, async_trait};
use rusqlite::types::ToSql;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::check_next_version;

/// How long a writer waits for another connection's lock before failing.
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS runs (
    run_id     TEXT PRIMARY KEY,
    agent      TEXT NOT NULL,
    status     TEXT NOT NULL,
    version    INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    body       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS runs_status_updated_at ON runs (status, updated_at);
";

/// Checkpoints in a SQLite file. Cheap to clone (the connection is shared).
#[derive(Clone, Debug)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteStore {
    /// Open the database file at `path`, creating it (and any missing parent
    /// directories) when it does not exist.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty() && !d.exists()) {
            std::fs::create_dir_all(dir)
                .map_err(|e| StoreError::Io(format!("cannot create the directory `{}`: {e}", dir.display())))?;
        }
        let conn = Connection::open(path).map_err(|e| StoreError::Io(format!("open `{}`: {e}", path.display())))?;
        Self::init(conn, true)
    }

    /// A private in-memory database (tests).
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory().map_err(io)?;
        Self::init(conn, false)
    }

    fn init(conn: Connection, wal: bool) -> Result<Self, StoreError> {
        conn.busy_timeout(BUSY_TIMEOUT).map_err(io)?;
        if wal {
            let mode: String =
                conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0)).map_err(io)?;
            if !mode.eq_ignore_ascii_case("wal") {
                return Err(StoreError::Io(format!("could not enable WAL mode (journal_mode is `{mode}`)")));
            }
            // Durable at checkpoint boundaries; safe with WAL.
            conn.pragma_update(None, "synchronous", "NORMAL").map_err(io)?;
        }
        conn.execute_batch(SCHEMA).map_err(io)?;
        Ok(SqliteStore { conn: Arc::new(Mutex::new(conn)) })
    }

    /// Run `f` with the connection on the blocking pool.
    async fn with_conn<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            // A panic inside `f` rolls back its transaction on unwind, so the
            // connection is still consistent after poisoning.
            let mut guard = conn.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut guard)
        })
        .await
        .map_err(|e| StoreError::Io(format!("store task failed: {e}")))?
    }
}

fn io(e: rusqlite::Error) -> StoreError {
    StoreError::Io(e.to_string())
}

fn to_i64(v: u64, what: &str) -> Result<i64, StoreError> {
    i64::try_from(v).map_err(|_| StoreError::Io(format!("{what} {v} does not fit in SQLite INTEGER")))
}

fn from_i64(v: i64, what: &str) -> Result<u64, StoreError> {
    u64::try_from(v).map_err(|_| StoreError::Corrupt(format!("negative {what} {v}")))
}

fn parse_status(s: &str) -> Result<RunStatus, StoreError> {
    serde_json::from_value(serde_json::Value::String(s.to_string()))
        .map_err(|_| StoreError::Corrupt(format!("unknown run status `{s}`")))
}

fn stored_version(tx: &Connection, run_id: &str) -> Result<Option<u64>, StoreError> {
    tx.query_row("SELECT version FROM runs WHERE run_id = ?1", [run_id], |r| r.get::<_, i64>(0))
        .optional()
        .map_err(io)?
        .map(|v| from_i64(v, "version"))
        .transpose()
}

#[async_trait]
impl CheckpointStore for SqliteStore {
    async fn load(&self, run: RunId) -> Result<Option<Checkpoint>, StoreError> {
        let key = run.to_string();
        let row = self
            .with_conn(move |c| {
                c.query_row("SELECT version, body FROM runs WHERE run_id = ?1", [&key], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .optional()
                .map_err(io)
            })
            .await?;
        let Some((version, body)) = row else { return Ok(None) };
        let cp: Checkpoint = serde_json::from_str(&body).map_err(|e| StoreError::Corrupt(format!("run {run}: {e}")))?;
        if cp.run_id != run || cp.version != from_i64(version, "version")? {
            return Err(StoreError::Corrupt(format!(
                "run {run}: stored row (version {version}) does not match its body (run {}, version {})",
                cp.run_id, cp.version
            )));
        }
        Ok(Some(cp))
    }

    async fn save(&self, cp: &Checkpoint, expected: Option<u64>) -> Result<(), StoreError> {
        check_next_version(cp, expected)?;
        let body = serde_json::to_string(cp).map_err(|e| StoreError::Io(format!("serialize checkpoint: {e}")))?;
        let run_id = cp.run_id.to_string();
        let agent = cp.agent.name.clone();
        let status = cp.status.as_str();
        let version = to_i64(cp.version, "version")?;
        let updated_at = to_i64(cp.updated_at_ms, "updated_at_ms")?;
        let expected_i = expected.map(|e| to_i64(e, "version")).transpose()?;

        self.with_conn(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(io)?;
            let changed = match expected_i {
                None => tx
                    .execute(
                        "INSERT INTO runs (run_id, agent, status, version, updated_at, body)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                         ON CONFLICT (run_id) DO NOTHING",
                        params![run_id, agent, status, version, updated_at, body],
                    )
                    .map_err(io)?,
                Some(exp) => tx
                    .execute(
                        "UPDATE runs SET agent = ?2, status = ?3, version = ?4, updated_at = ?5, body = ?6
                         WHERE run_id = ?1 AND version = ?7",
                        params![run_id, agent, status, version, updated_at, body, exp],
                    )
                    .map_err(io)?,
            };
            if changed != 1 {
                let actual = stored_version(&tx, &run_id)?;
                // Dropping `tx` rolls back (nothing was written anyway).
                return Err(StoreError::Conflict { expected, actual });
            }
            tx.commit().map_err(io)
        })
        .await
    }

    async fn purge(&self, before_ms: u64) -> Result<u64, StoreError> {
        // Clamp: anything beyond i64::MAX means "everything terminal".
        let before = i64::try_from(before_ms).unwrap_or(i64::MAX);
        self.with_conn(move |c| {
            let n = c
                .execute(
                    "DELETE FROM runs WHERE status IN ('completed', 'failed', 'stopped') AND updated_at < ?1",
                    [before],
                )
                .map_err(io)?;
            Ok(n as u64)
        })
        .await
    }

    async fn list(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError> {
        let agent = filter.agent.clone();
        let status = filter.status.map(RunStatus::as_str);
        let limit = filter.limit.map_or(-1, i64::from);
        let rows = self
            .with_conn(move |c| {
                let mut sql = String::from("SELECT run_id, agent, status, version, updated_at FROM runs");
                let mut args: Vec<Box<dyn ToSql + Send>> = Vec::new();
                let mut conds: Vec<String> = Vec::new();
                if let Some(a) = agent {
                    args.push(Box::new(a));
                    conds.push(format!("agent = ?{}", args.len()));
                }
                if let Some(s) = status {
                    args.push(Box::new(s));
                    conds.push(format!("status = ?{}", args.len()));
                }
                if !conds.is_empty() {
                    sql.push_str(" WHERE ");
                    sql.push_str(&conds.join(" AND "));
                }
                args.push(Box::new(limit));
                sql.push_str(&format!(" ORDER BY updated_at DESC, run_id DESC LIMIT ?{}", args.len()));

                let mut stmt = c.prepare(&sql).map_err(io)?;
                let params: Vec<&dyn ToSql> = args.iter().map(|b| b.as_ref() as &dyn ToSql).collect();
                let rows = stmt
                    .query_map(params.as_slice(), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    })
                    .map_err(io)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(io)?;
                Ok(rows)
            })
            .await?;

        rows.into_iter()
            .map(|(run_id, agent, status, version, updated_at)| {
                Ok(RunSummary {
                    run_id: RunId::parse(&run_id).map_err(StoreError::Corrupt)?,
                    agent,
                    status: parse_status(&status)?,
                    version: from_i64(version, "version")?,
                    updated_at_ms: from_i64(updated_at, "updated_at")?,
                })
            })
            .collect()
    }
}
