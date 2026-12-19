use std::sync::Arc;

use agenz_model::program::Pick;
use agenz_model::{
    AgentRef, AskId, AskKind, AskRequest, Branch, Checkpoint, Choice, Digest, ErrorKind, Hook, MAIN_THREAD, RunError,
    RunId, RunMeta, RunResult, RunStatus, SayRequest, StepId, StoreError, Thread, ThreadStatus, Usage, Write, json,
};
use agenz_ports::{CheckpointStore, RunFilter};
use agenz_stores::{DEFAULT_SQLITE_FILE, MemoryStore, SqliteStore, open_uri};
use indexmap::IndexMap;
use rstest::rstest;

/// A checkpoint that exercises every part of the format: a main thread waiting on two
/// branches (one delivered with writes, one paused on an ask with progress), answers,
/// usage and a stored result.
fn checkpoint(agent: &str, version: u64, status: RunStatus, updated_at_ms: u64) -> Checkpoint {
    let run_id = RunId::new();
    let ask = AskRequest {
        ask_id: AskId::new("review"),
        key: "review".into(),
        run_id,
        step: StepId::new("review"),
        to: "review_queue".into(),
        kind: AskKind::Ask,
        question: "Approve the refund of $40?".into(),
        choices: vec![
            Choice { value: json!("approve"), label: "approve".into(), description: None, form: None },
            Choice {
                value: json!("partial"),
                label: "partial".into(),
                description: Some("Refund part of it".into()),
                form: Some(json!({"type": "object", "properties": {"amount": {"type": "number"}}})),
            },
        ],
        pick: Pick::One,
        min: 0,
        max: None,
        allow_other: true,
        answer_schema: json!({"oneOf": [{"const": "approve"}, {"type": "object"}]}),
        deadline_ms: Some(1_900_000_000_000),
    };
    let mut state = IndexMap::new();
    state.insert("customer".to_string(), json!({"id": "c1", "tier": "gold", "tags": ["vip", "eu"]}));
    state.insert("attempts".to_string(), json!(2));
    let mut runs = IndexMap::new();
    runs.insert("classify".to_string(), 1);
    runs.insert("review".to_string(), 3);
    let branch = |index: u32, start: &str, writes: Vec<Write>| Branch {
        metas: IndexMap::new(),
        parent: MAIN_THREAD,
        fork: StepId::new("dispatch"),
        start: StepId::new(start),
        group: 4,
        index,
        join: StepId::new("finish"),
        state: state.clone(),
        writes,
        may_write: vec!["notes".into()],
        detached: index == 1,
    };
    let threads = vec![
        Thread {
            input_meta: Some(agenz_model::Meta::with_confidence(0.4)),
            last_meta: None,
            id: MAIN_THREAD,
            status: ThreadStatus::Waiting,
            at: Some(StepId::new("finish")),
            last: Some(json!({"label": "refund"})),
            input: Some(json!({"order_id": "A-1"})),
            branch: None,
            progress: None,
            error: None,
            stopped_by: None,
            carry: vec![],
            failed: None,
        },
        Thread {
            input_meta: None,
            last_meta: None,
            id: 1,
            status: ThreadStatus::Delivered,
            at: Some(StepId::new("finish")),
            last: Some(json!("ok")),
            input: None,
            branch: Some(branch(0, "lookup", vec![Write::new("notes", json!(["checked"]))])),
            progress: None,
            error: None,
            stopped_by: None,
            carry: vec![],
            failed: None,
        },
        Thread {
            input_meta: None,
            last_meta: None,
            id: 2,
            status: ThreadStatus::Paused,
            at: Some(StepId::new("review")),
            last: None,
            input: Some(json!("the box was crushed")),
            branch: Some(branch(1, "review", vec![])),
            progress: Some(json!({"asks": ["review"], "messages": [{"role": "user", "text": "hi"}]})),
            error: Some(RunError::new(ErrorKind::Host, "flaky").in_step(&StepId::new("lookup"))),
            stopped_by: Some("timeout:lookup".into()),
            carry: vec![SayRequest {
                key: "lookup#1.edge.lead".into(),
                run_id: RunId::new(),
                step: StepId::new("lookup"),
                to: "lead".into(),
                message: "Looking up failed; reviewing.".into(),
                metadata: Some(json!({"order": "A-1"})),
                hook: Hook::Edge,
            }],
            failed: Some(RunError::new(ErrorKind::Host, "card declined").in_step(&StepId::new("pay"))),
        },
    ];
    let mut answers = IndexMap::new();
    answers.insert("route".to_string(), json!({"partial": {"amount": 40}}));
    let mut ask_deadlines = IndexMap::new();
    ask_deadlines.insert("review".to_string(), 1_900_000_000_000u64);
    let result = status.is_terminal().then(|| RunResult {
        output_meta: Some(agenz_model::Meta::with_confidence(0.7)),
        run_id,
        agent: agent.to_string(),
        status,
        output: Some(json!({"reply": "done"})),
        partial: None,
        pending: vec![],
        error: None,
        meta: RunMeta {
            steps: 7,
            runs: runs.clone(),
            active_time_ms: 1234,
            usage: Usage { input_tokens: 100, output_tokens: 50, cost_usd: Some(0.0125) },
            stopped_by: None,
        },
    });
    let mut metas = IndexMap::new();
    metas.insert("classify".to_string(), agenz_model::Meta::with_confidence(0.9));
    Checkpoint {
        metas,
        schema_version: agenz_model::checkpoint::CHECKPOINT_SCHEMA_VERSION,
        agent: AgentRef {
            name: agent.to_string(),
            version: Some("1.2.0".into()),
            digest: Digest("sha256:0123456789abcdef".into()),
        },
        run_id,
        version,
        status,
        input: "refund order 123".into(),
        context: json!({"customer_id": "c1"}).as_object().unwrap().clone(),
        state,
        threads,
        runs,
        on_max_taken: [("poll".to_string(), 2)].into_iter().collect(),
        ended_by: Some("max_runs:poll".into()),
        steps_executed: 7,
        active_time_ms: 1234,
        started_at_ms: 1_700_000_000_000,
        updated_at_ms,
        pending: vec![ask],
        answers,
        usage: Usage { input_tokens: 100, output_tokens: 50, cost_usd: Some(0.0125) },
        ask_deadlines,
        result,
    }
}

fn bump(cp: &Checkpoint, status: RunStatus, updated_at_ms: u64) -> Checkpoint {
    let mut next = cp.clone();
    next.version += 1;
    next.status = status;
    next.updated_at_ms = updated_at_ms;
    next.threads.truncate(1);
    next.threads[0].status = ThreadStatus::Running;
    next
}

/// Opens a fresh store; the contract tests run once per kind.
type Open = fn() -> Arc<dyn CheckpointStore>;

fn memory() -> Arc<dyn CheckpointStore> {
    Arc::new(MemoryStore::new())
}

fn sqlite() -> Arc<dyn CheckpointStore> {
    Arc::new(SqliteStore::open_in_memory().unwrap())
}

#[rstest]
#[tokio::test]
async fn cas_create_update_conflict(#[values(memory, sqlite)] open: Open) {
    let store = open();
    let cp1 = checkpoint("support", 1, RunStatus::Running, 1_000);

    // Create.
    store.save(&cp1, None).await.unwrap_or_else(|e| panic!("create: {e}"));
    assert_eq!(store.load(cp1.run_id).await.unwrap().unwrap(), cp1);

    // Duplicate create conflicts and reports the stored version.
    let err = store.save(&cp1, None).await.unwrap_err();
    assert_eq!(err, StoreError::Conflict { expected: None, actual: Some(1) });

    // Update from the stored version.
    let cp2 = bump(&cp1, RunStatus::Paused, 2_000);
    store.save(&cp2, Some(1)).await.unwrap_or_else(|e| panic!("update: {e}"));
    assert_eq!(store.load(cp1.run_id).await.unwrap().unwrap(), cp2);

    // A stale writer (still at version 1) loses.
    let stale = bump(&cp1, RunStatus::Completed, 3_000);
    let err = store.save(&stale, Some(1)).await.unwrap_err();
    assert_eq!(err, StoreError::Conflict { expected: Some(1), actual: Some(2) });
    assert_eq!(store.load(cp1.run_id).await.unwrap().unwrap(), cp2, "stale write must not land");

    // Updating a run that does not exist conflicts with `actual: None`.
    let ghost = checkpoint("support", 5, RunStatus::Running, 1_000);
    let err = store.save(&ghost, Some(4)).await.unwrap_err();
    assert_eq!(err, StoreError::Conflict { expected: Some(4), actual: None });
    assert!(store.load(ghost.run_id).await.unwrap().is_none());

    // A checkpoint whose version does not follow `expected` is refused.
    let mut skip = bump(&cp2, RunStatus::Running, 4_000);
    skip.version = 9;
    assert!(matches!(store.save(&skip, Some(2)).await, Err(StoreError::Corrupt(_))));
    let fresh = checkpoint("support", 3, RunStatus::Running, 1_000);
    assert!(matches!(store.save(&fresh, None).await, Err(StoreError::Corrupt(_))));

    // Unknown runs load as None.
    assert!(store.load(RunId::new()).await.unwrap().is_none());
}

#[rstest]
#[tokio::test]
async fn checkpoint_roundtrip_is_lossless(
    #[values(memory, sqlite)] open: Open,
    #[values(RunStatus::Paused, RunStatus::Completed)] status: RunStatus,
) {
    let store = open();
    let cp = checkpoint("support", 1, status, 42);
    store.save(&cp, None).await.unwrap();
    let back = store.load(cp.run_id).await.unwrap().expect("stored");
    assert_eq!(back, cp);
    // Byte-for-byte the same JSON, including key order of IndexMaps.
    assert_eq!(serde_json::to_string(&back).unwrap(), serde_json::to_string(&cp).unwrap());
}

#[rstest]
#[tokio::test]
async fn purge_deletes_only_old_terminal_runs(#[values(memory, sqlite)] open: Open) {
    let store = open();
    let old_done = checkpoint("a", 1, RunStatus::Completed, 100);
    let old_failed = checkpoint("a", 1, RunStatus::Failed, 200);
    let old_stopped = checkpoint("a", 1, RunStatus::Stopped, 300);
    let old_paused = checkpoint("a", 1, RunStatus::Paused, 100);
    let old_running = checkpoint("a", 1, RunStatus::Running, 100);
    let new_done = checkpoint("a", 1, RunStatus::Completed, 1_000);
    let edge = checkpoint("a", 1, RunStatus::Completed, 500);
    for cp in [&old_done, &old_failed, &old_stopped, &old_paused, &old_running, &new_done, &edge] {
        store.save(cp, None).await.unwrap();
    }
    let n = store.purge(500).await.unwrap();
    assert_eq!(n, 3);
    for gone in [&old_done, &old_failed, &old_stopped] {
        assert!(store.load(gone.run_id).await.unwrap().is_none());
    }
    for kept in [&old_paused, &old_running, &new_done, &edge] {
        assert!(store.load(kept.run_id).await.unwrap().is_some());
    }
    assert_eq!(store.purge(500).await.unwrap(), 0);
    assert_eq!(store.purge(u64::MAX).await.unwrap(), 2);
}

#[rstest]
#[tokio::test]
async fn list_filters_and_orders(#[values(memory, sqlite)] open: Open) {
    let store = open();
    let a1 = checkpoint("alpha", 1, RunStatus::Paused, 100);
    let a2 = checkpoint("alpha", 1, RunStatus::Completed, 300);
    let a3 = checkpoint("alpha", 1, RunStatus::Paused, 200);
    let b1 = checkpoint("beta", 1, RunStatus::Paused, 400);
    for cp in [&a1, &a2, &a3, &b1] {
        store.save(cp, None).await.unwrap();
    }

    let all = store.list(&RunFilter::default()).await.unwrap();
    let ids: Vec<_> = all.iter().map(|s| s.run_id).collect();
    assert_eq!(ids, vec![b1.run_id, a2.run_id, a3.run_id, a1.run_id], "newest first");
    assert_eq!(all[0].agent, "beta");
    assert_eq!(all[0].status, RunStatus::Paused);
    assert_eq!(all[0].version, 1);
    assert_eq!(all[0].updated_at_ms, 400);

    let alpha = store.list(&RunFilter { agent: Some("alpha".into()), ..Default::default() }).await.unwrap();
    assert_eq!(alpha.iter().map(|s| s.run_id).collect::<Vec<_>>(), vec![a2.run_id, a3.run_id, a1.run_id]);

    let paused_alpha = store
        .list(&RunFilter { agent: Some("alpha".into()), status: Some(RunStatus::Paused), limit: None })
        .await
        .unwrap();
    assert_eq!(paused_alpha.iter().map(|s| s.run_id).collect::<Vec<_>>(), vec![a3.run_id, a1.run_id]);

    let paused_top =
        store.list(&RunFilter { agent: None, status: Some(RunStatus::Paused), limit: Some(2) }).await.unwrap();
    assert_eq!(paused_top.iter().map(|s| s.run_id).collect::<Vec<_>>(), vec![b1.run_id, a3.run_id]);

    let none = store.list(&RunFilter { agent: Some("gamma".into()), ..Default::default() }).await.unwrap();
    assert!(none.is_empty());
    let zero = store.list(&RunFilter { limit: Some(0), ..Default::default() }).await.unwrap();
    assert!(zero.is_empty());

    // `list` reflects updates.
    let a1b = bump(&a1, RunStatus::Completed, 500);
    store.save(&a1b, Some(1)).await.unwrap();
    let top = store.list(&RunFilter { limit: Some(1), ..Default::default() }).await.unwrap();
    assert_eq!((top[0].run_id, top[0].version, top[0].status), (a1.run_id, 2, RunStatus::Completed));
}

#[rstest]
#[tokio::test]
async fn watch_is_not_supported(#[values(memory, sqlite)] open: Open) {
    assert!(open().watch(RunId::new()).is_none());
}

#[tokio::test]
async fn two_sqlite_stores_share_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.db");
    let writer = SqliteStore::open(&path).unwrap();
    let reader = SqliteStore::open(&path).unwrap();

    // One saves, the other loads.
    let cp = checkpoint("support", 1, RunStatus::Paused, 1_000);
    writer.save(&cp, None).await.unwrap();
    assert_eq!(reader.load(cp.run_id).await.unwrap().unwrap(), cp);

    // The reader resumes and saves; the writer sees it.
    let resumed = bump(&cp, RunStatus::Running, 2_000);
    reader.save(&resumed, Some(1)).await.unwrap();
    assert_eq!(writer.load(cp.run_id).await.unwrap().unwrap(), resumed);
    assert_eq!(writer.list(&RunFilter::default()).await.unwrap()[0].version, 2);

    // Concurrent CAS from both "processes" on the same version: exactly one wins.
    for round in 0..20u64 {
        let current = writer.load(cp.run_id).await.unwrap().unwrap();
        let base = current.version;
        let a = bump(&current, RunStatus::Running, 3_000 + round);
        let b = bump(&current, RunStatus::Paused, 3_000 + round);
        let (w, r) = (writer.clone(), reader.clone());
        let ta = tokio::spawn(async move { w.save(&a, Some(base)).await });
        let tb = tokio::spawn(async move { r.save(&b, Some(base)).await });
        let (ra, rb) = (ta.await.unwrap(), tb.await.unwrap());
        let wins = [&ra, &rb].iter().filter(|r| r.is_ok()).count();
        assert_eq!(wins, 1, "round {round}: {ra:?} {rb:?}");
        let loser = if ra.is_ok() { rb } else { ra };
        assert_eq!(loser.unwrap_err(), StoreError::Conflict { expected: Some(base), actual: Some(base + 1) });
        assert_eq!(reader.load(cp.run_id).await.unwrap().unwrap().version, base + 1);
    }

    // Concurrent creates of the same run: exactly one wins.
    let fresh = checkpoint("support", 1, RunStatus::Running, 9_000);
    let (w, r, f1, f2) = (writer.clone(), reader.clone(), fresh.clone(), fresh.clone());
    let (ra, rb) = tokio::join!(
        tokio::spawn(async move { w.save(&f1, None).await }),
        tokio::spawn(async move { r.save(&f2, None).await }),
    );
    let results = [ra.unwrap(), rb.unwrap()];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{results:?}");
    assert!(results.contains(&Err(StoreError::Conflict { expected: None, actual: Some(1) })));

    // The file is in WAL mode and survives reopening.
    drop((writer, reader));
    let again = SqliteStore::open(&path).unwrap();
    assert_eq!(again.list(&RunFilter::default()).await.unwrap().len(), 2);
    let mode: String = rusqlite_connection(&path).query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "wal");
}

#[tokio::test]
async fn sqlite_rejects_corrupt_bodies() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.db");
    let store = SqliteStore::open(&path).unwrap();
    let cp = checkpoint("support", 1, RunStatus::Paused, 1_000);
    store.save(&cp, None).await.unwrap();
    {
        let conn = rusqlite_connection(&path);
        conn.execute("UPDATE runs SET body = '{not json'", []).unwrap();
    }
    assert!(matches!(store.load(cp.run_id).await, Err(StoreError::Corrupt(_))));
}

fn rusqlite_connection(path: &std::path::Path) -> rusqlite::Connection {
    let c = rusqlite::Connection::open(path).unwrap();
    c.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    c
}

#[rstest]
#[case::memory("memory")]
#[case::memory_scheme("memory://")]
#[case::sqlite_in_memory("sqlite::memory:")]
#[tokio::test]
async fn open_uri_in_memory_forms(#[case] uri: &str) {
    let store = open_uri(uri).unwrap_or_else(|e| panic!("{uri}: {e}"));
    let cp = checkpoint("x", 1, RunStatus::Paused, 1);
    store.save(&cp, None).await.unwrap();
    assert_eq!(store.load(cp.run_id).await.unwrap().unwrap(), cp, "{uri}");
}

#[tokio::test]
async fn open_uri_absolute_sqlite_path() {
    let dir = tempfile::tempdir().unwrap();

    // Absolute path: sqlite:///abs/path.db
    let abs = dir.path().join("abs.db");
    let uri = format!("sqlite://{}", abs.display());
    assert!(uri.starts_with("sqlite:///"));
    let store = open_uri(&uri).unwrap();
    let cp = checkpoint("x", 1, RunStatus::Paused, 1);
    store.save(&cp, None).await.unwrap();
    assert!(abs.exists());
    // A second store on the same URI sees the run.
    assert_eq!(open_uri(&uri).unwrap().load(cp.run_id).await.unwrap().unwrap(), cp);
}

/// Paths resolved against the working directory. The working directory is
/// process-wide, so these run one after another in a single test; no other test in this
/// binary depends on it.
#[tokio::test]
async fn open_uri_relative_sqlite_paths() {
    let cases = [
        ("sqlite://rel/path.db", "rel/path.db"),
        // A missing parent directory is created.
        ("sqlite://new/nested/runs.db", "new/nested/runs.db"),
        // No path: agenz.db, created.
        ("sqlite", DEFAULT_SQLITE_FILE),
        ("sqlite://", DEFAULT_SQLITE_FILE),
    ];
    for (uri, file) in cases {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_current_dir(dir.path()).unwrap();
        let store = open_uri(uri).unwrap_or_else(|e| panic!("{uri}: {e}"));
        store.save(&checkpoint("x", 1, RunStatus::Paused, 1), None).await.unwrap();
        assert!(dir.path().join(file).exists(), "{uri} must create {file}");
    }
}

#[rstest]
#[case::file("a.db")]
#[case::missing_directory("missing/a.db")]
#[case::missing_directories("missing/twice/a.db")]
#[tokio::test]
async fn sqlite_open_creates_the_file(#[case] rel: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(rel);
    let store = SqliteStore::open(&path).unwrap();
    store.save(&checkpoint("x", 1, RunStatus::Paused, 1), None).await.unwrap();
    assert!(path.exists());
}

#[rstest]
#[case::empty("")]
#[case::unknown_scheme("postgres://db")]
#[case::sqlite_root_only("sqlite:///")]
#[case::bare_word("redis")]
fn open_uri_rejects(#[case] bad: &str) {
    assert!(matches!(open_uri(bad), Err(StoreError::Io(_))), "{bad:?} must be rejected");
}
