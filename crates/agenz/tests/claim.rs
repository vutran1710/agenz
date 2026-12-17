//! Two workers sharing a checkpoint store cannot both resume one pause (D-52): the
//! first claims the checkpoint, the other gets `NotPaused` and executes nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agenz::model::{Checkpoint, RunId, StoreError};
use agenz::ports::{RunFilter, RunSummary};
use agenz::{AgentBuilder, AgentError, CheckpointStore, Checkpoints, EngineError, RunStatus};
use async_trait::async_trait;
use rstest::rstest;
use serde_json::{Map, Value, json};
use tokio::sync::Barrier;

/// Holds the next `n` loads until all of them have read the checkpoint, so the workers'
/// race is certain rather than likely. Later loads pass straight through.
struct LoadTogether {
    inner: Arc<dyn CheckpointStore>,
    held: std::sync::Mutex<usize>,
    barrier: Barrier,
}

#[async_trait]
impl CheckpointStore for LoadTogether {
    async fn load(&self, run: RunId) -> Result<Option<Checkpoint>, StoreError> {
        let cp = self.inner.load(run).await;
        let hold = {
            let mut n = self.held.lock().unwrap();
            let hold = *n > 0;
            *n = n.saturating_sub(1);
            hold
        };
        if hold {
            self.barrier.wait().await;
        }
        cp
    }
    async fn save(&self, cp: &Checkpoint, expected: Option<u64>) -> Result<(), StoreError> {
        self.inner.save(cp, expected).await
    }
    async fn purge(&self, before_ms: u64) -> Result<u64, StoreError> {
        self.inner.purge(before_ms).await
    }
    async fn list(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError> {
        self.inner.list(filter).await
    }
}

const REFUND: &str = r#"
agenz: 1
name: refund
outputs: { refunded: bool }
state: { ok: bool }
human_hook: defer
requires:
  tools:
    pay: { input: {}, output: bool, side_effects: true }
entry: confirm
steps:
  confirm:
    type: match
    on: 'ask("Refund?", [true, false])'
    output: $ok
    cases: { true: pay, false: done }
  pay:
    type: tool
    tool: pay
    input: {}
    next: done
  done:
    type: end
    output: { refunded: $ok }
"#;

/// One "process": its own agent instance and host, on the shared store.
fn worker(store: Checkpoints, paid: Arc<AtomicUsize>) -> agenz::Agent {
    AgentBuilder::from_source(REFUND, None)
        .env_map(std::iter::empty())
        .checkpoints(store)
        .tool("pay", move |_, _| {
            let paid = paid.clone();
            async move {
                paid.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
                Ok(json!(true))
            }
        })
        .build()
        .unwrap()
}

fn answer(v: bool) -> Map<String, Value> {
    json!({ "confirm.on.ask": v }).as_object().unwrap().clone()
}

#[derive(Clone, Copy, Debug)]
enum Store {
    Memory,
    Sqlite,
}

#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_one_worker_resumes_a_pause(
    #[values(Store::Memory, Store::Sqlite)] kind: Store,
    #[values(2, 8)] workers: usize,
) {
    let dir = tempfile::tempdir().unwrap();
    let base = match kind {
        Store::Memory => agenz::stores::open_uri("memory").unwrap(),
        Store::Sqlite => {
            agenz::stores::open_uri(&format!("sqlite://{}", dir.path().join("runs.db").display())).unwrap()
        }
    };
    let store = Arc::new(LoadTogether { inner: base, held: std::sync::Mutex::new(0), barrier: Barrier::new(workers) });
    let paid = Arc::new(AtomicUsize::new(0));
    let agents: Vec<_> = (0..workers).map(|_| worker(Checkpoints::Store(store.clone()), paid.clone())).collect();

    let paused = agents[0].run(Value::Null).await.unwrap();
    assert_eq!(paused.status, RunStatus::Paused);

    *store.held.lock().unwrap() = workers;
    let tasks: Vec<_> = agents
        .iter()
        .map(|a| {
            let a = a.clone();
            tokio::spawn(async move { a.resume(paused.run_id, answer(true)).await })
        })
        .collect();
    let mut won = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(r) => {
                assert_eq!(r.status, RunStatus::Completed, "{r:?}");
                won += 1;
            }
            Err(AgentError::Engine(EngineError::NotPaused { run_id, .. })) => assert_eq!(run_id, paused.run_id),
            Err(e) => panic!("unexpected error: {e:?}"),
        }
    }
    assert_eq!(won, 1, "exactly one worker resumes");
    assert_eq!(paid.load(Ordering::SeqCst), 1, "the side effect runs once");
    let done = agents[workers - 1].get(paused.run_id).await.unwrap().unwrap();
    assert_eq!(done.status, RunStatus::Completed);
}

#[rstest]
#[case::resume_then_cancel(true)]
#[case::cancel_then_resume(false)]
#[tokio::test]
async fn resume_and_cancel_of_one_pause_exclude_each_other(#[case] resume_first: bool) {
    let paid = Arc::new(AtomicUsize::new(0));
    let store = agenz::stores::open_uri("memory").unwrap();
    let a = worker(Checkpoints::Store(store.clone()), paid.clone());
    let b = worker(Checkpoints::Store(store), paid.clone());
    let paused = a.run(Value::Null).await.unwrap();
    if resume_first {
        assert_eq!(a.resume(paused.run_id, answer(false)).await.unwrap().status, RunStatus::Completed);
        let r = b.cancel(paused.run_id).await.unwrap().unwrap();
        assert_eq!(r.status, RunStatus::Completed, "cancel returns the finished result");
    } else {
        let r = b.cancel(paused.run_id).await.unwrap().unwrap();
        assert_eq!(r.status, RunStatus::Stopped);
        let err = a.resume(paused.run_id, answer(true)).await.unwrap_err();
        assert!(matches!(err, AgentError::Engine(EngineError::NotPaused { .. })), "{err:?}");
    }
    assert_eq!(paid.load(Ordering::SeqCst), 0);
}

/// A second resume of a run executing in this process is refused without touching the
/// store, and the first stays reachable by `cancel`.
#[tokio::test]
async fn a_duplicate_resume_in_one_process_leaves_the_run_cancellable() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let agent = AgentBuilder::from_source(REFUND, None)
        .env_map(std::iter::empty())
        .tool("pay", move |_, cx| {
            let signal = signal.clone();
            async move {
                signal.notify_one();
                cx.cancel.cancelled().await;
                Err(agenz::model::HostError::Cancelled)
            }
        })
        .build()
        .unwrap();
    let paused = agent.run(Value::Null).await.unwrap();
    let first = tokio::spawn({
        let agent = agent.clone();
        async move { agent.resume(paused.run_id, answer(true)).await }
    });
    entered.notified().await;

    let err = agent.resume(paused.run_id, answer(true)).await.unwrap_err();
    assert!(
        matches!(&err, AgentError::Engine(EngineError::NotPaused { status, .. }) if status == "running"),
        "{err:?}"
    );

    let stopped = agent.cancel(paused.run_id).await.unwrap().expect("the running resume's result");
    assert_eq!(stopped.status, RunStatus::Stopped, "{stopped:?}");
    assert_eq!(first.await.unwrap().unwrap().status, RunStatus::Stopped);
}
