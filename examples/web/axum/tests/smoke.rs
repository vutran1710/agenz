//! Smoke tests: each test starts two processes of the app on one sqlite file and drives
//! them over HTTP, as a load balancer would.

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

struct Instance {
    child: Child,
    base: String,
}

/// Two app processes sharing one runs database, in a temp dir removed on drop.
struct Cluster {
    nodes: Vec<Instance>,
    http: reqwest::Client,
    refunds: PathBuf,
    _dir: tempfile::TempDir,
}

async fn spawn(db: &std::path::Path) -> Instance {
    let mut child = Command::new(env!("CARGO_BIN_EXE_refund-desk-axum"))
        .env("ADDR", "127.0.0.1:0")
        .env("RUNS_DB", db)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("start the app");
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let first = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
        .await
        .expect("the app starts within 30s")
        .unwrap()
        .expect("a listening line");
    let base = first.strip_prefix("listening on ").expect("listening line").to_string();
    Instance { child, base }
}

async fn cluster() -> Cluster {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.db");
    let a = spawn(&db).await;
    let b = spawn(&db).await;
    Cluster { nodes: vec![a, b], http: reqwest::Client::new(), refunds: dir.path().join("refunds.log"), _dir: dir }
}

impl Cluster {
    fn url(&self, node: usize, path: &str) -> String {
        format!("{}{}", self.nodes[node % self.nodes.len()].base, path)
    }
    fn pid(&self, node: usize) -> u32 {
        self.nodes[node % self.nodes.len()].child.id().unwrap()
    }
    async fn post(&self, node: usize, path: &str, body: Value) -> (StatusCode, Value) {
        let r = self.http.post(self.url(node, path)).json(&body).send().await.unwrap();
        (r.status(), r.json().await.unwrap())
    }
    async fn get(&self, node: usize, path: &str) -> (StatusCode, Value) {
        let r = self.http.get(self.url(node, path)).send().await.unwrap();
        (r.status(), r.json().await.unwrap())
    }
    /// Start a run on `node`; it pauses at the approval ask.
    async fn start(&self, node: usize, order: &str) -> String {
        let (s, v) = self.post(node, "/runs", json!({ "order_id": order, "message": "I was charged twice" })).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["result"]["status"], "paused", "{v}");
        assert_eq!(v["result"]["pending"][0]["key"], "decide.on.ask", "{v}");
        assert_eq!(v["pid"], self.pid(node));
        v["result"]["run_id"].as_str().unwrap().to_string()
    }
    async fn resume(&self, node: usize, run: &str, answer: Value) -> (StatusCode, Value) {
        self.post(node, &format!("/runs/{run}/resume"), json!({ "answers": { "decide.on.ask": answer } })).await
    }
    /// `run_id order pid` lines appended by `issue_refund`.
    fn refunds(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(&self.refunds)
            .unwrap_or_default()
            .lines()
            .map(|l| l.split(' ').map(String::from).collect())
            .collect()
    }
}

#[rstest]
#[case::on_the_same_instance(0)]
#[case::on_another_instance(1)]
#[tokio::test]
async fn a_pause_is_resumed_by_any_instance(#[case] resume_on: usize) {
    let c = cluster().await;
    assert_ne!(c.pid(0), c.pid(1));
    let run = c.start(0, "A-1").await;

    let (s, v) = c.resume(resume_on, &run, json!("Approve")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["pid"], c.pid(resume_on));
    assert_eq!(v["result"]["status"], "completed");
    assert_eq!(v["result"]["output"]["refunded"], true);
    assert_eq!(v["result"]["output"]["reply"], "Sorry about the double charge. We are looking into a refund.");

    // The refund ran once, in the process that resumed.
    assert_eq!(c.refunds(), vec![vec![run.clone(), "A-1".into(), c.pid(resume_on).to_string()]]);
    // Both processes read the finished run from the store.
    for node in 0..2 {
        let (s, v) = c.get(node, &format!("/runs/{run}")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["result"]["status"], "completed", "node {node}: {v}");
    }
}

#[tokio::test]
async fn a_rejected_refund_ends_without_the_side_effect() {
    let c = cluster().await;
    let run = c.start(1, "B-7").await;
    let (s, v) = c.resume(0, &run, json!({ "Reject": { "reason": "already shipped" } })).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["result"]["output"], json!({ "reply": "Sorry, no refund: already shipped", "refunded": false }));
    assert!(c.refunds().is_empty());
}

/// Concurrent resumes of one pause, spread over both processes: one wins, the rest get
/// 409, and the refund happens once.
#[rstest]
#[tokio::test]
async fn one_pause_is_resumed_once(#[values(2, 8)] resumers: usize) {
    let c = cluster().await;
    let run = c.start(0, "A-2").await;
    let attempts = (0..resumers).map(|i| c.resume(i, &run, json!("Approve")));
    let results = futures::future::join_all(attempts).await;

    let ok: Vec<_> = results.iter().filter(|(s, _)| *s == StatusCode::OK).collect();
    assert_eq!(ok.len(), 1, "{results:?}");
    assert_eq!(ok[0].1["result"]["status"], "completed");
    for (s, v) in results.iter().filter(|(s, _)| *s != StatusCode::OK) {
        assert_eq!(*s, StatusCode::CONFLICT, "{v}");
    }
    assert_eq!(c.refunds().len(), 1, "{:?}", c.refunds());
}

/// A run started on the runtime in one process is seen paused by the other, and a
/// `wait` blocked in one process returns when the other resumes the run to its end.
#[tokio::test]
async fn a_background_run_is_collected_by_another_instance() {
    let c = cluster().await;
    let (s, v) = c.post(0, "/jobs", json!({ "order_id": "A-3", "message": "hello" })).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let run = v["run_id"].as_str().unwrap().to_string();

    // `get` is `null` (404) until the first checkpoint lands, then `paused`.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (s, v) = c.get(1, &format!("/runs/{run}")).await;
        if s == StatusCode::OK && v["result"]["status"] == "paused" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "never paused: {s} {v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let started = tokio::time::Instant::now();
    let path = format!("/runs/{run}?wait=30");
    let waiting = c.get(0, &path);
    let resuming = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.resume(1, &run, json!("Approve")).await
    };
    let ((ws, wv), (rs, rv)) = tokio::join!(waiting, resuming);
    assert_eq!(rs, StatusCode::OK, "{rv}");
    assert_eq!(ws, StatusCode::OK, "{wv}");
    assert_eq!(wv["result"]["status"], "completed", "{wv}");
    assert_eq!(wv["pid"], c.pid(0));
    assert!(started.elapsed() < Duration::from_secs(10), "wait returned when the run ended, not at its timeout");
}

/// Many runs at once on the multi-threaded runtime, each resumed by the other process.
#[tokio::test]
async fn many_concurrent_runs_across_instances() {
    const N: usize = 40;
    let c = cluster().await;
    let c = &c;
    let runs = futures::future::join_all((0..N).map(|i| async move { (i, c.start(i, &format!("A-{i}")).await) })).await;
    let done = futures::future::join_all(runs.iter().map(|(i, run)| c.resume(i + 1, run, json!("Approve")))).await;
    for (s, v) in &done {
        assert_eq!(*s, StatusCode::OK, "{v}");
        assert_eq!(v["result"]["status"], "completed");
    }
    let refunds = c.refunds();
    assert_eq!(refunds.len(), N);
    let distinct: HashSet<_> = refunds.iter().map(|l| l[0].clone()).collect();
    assert_eq!(distinct.len(), N, "each run refunded once");
    let pids: HashSet<_> = refunds.iter().map(|l| l[2].clone()).collect();
    assert_eq!(pids.len(), 2, "both processes resumed runs");
}

#[tokio::test]
async fn events_stream_as_server_sent_events() {
    let c = cluster().await;
    let r = c
        .http
        .post(c.url(0, "/runs/stream"))
        .json(&json!({ "order_id": "A-4", "message": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-type"], "text/event-stream");
    let body = r.text().await.unwrap();

    let mut events: Vec<(String, u64, Value)> = vec![];
    for block in body.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let field = |name: &str| block.lines().find_map(|l| l.strip_prefix(name)).map(str::trim).map(String::from);
        let (Some(kind), Some(id), Some(data)) = (field("event:"), field("id:"), field("data:")) else { continue };
        events.push((kind, id.parse().unwrap(), serde_json::from_str(&data).unwrap()));
    }
    let kinds: Vec<&str> = events.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(kinds.first(), Some(&"run_started"), "{kinds:?}");
    assert_eq!(kinds.last(), Some(&"run_ended"), "{kinds:?}");
    assert!(kinds.contains(&"ask_pending"), "{kinds:?}");
    let started: Vec<&str> =
        events.iter().filter(|e| e.0 == "step_started").map(|e| e.2["step"].as_str().unwrap()).collect();
    assert_eq!(started, ["lookup", "draft", "decide"]);
    assert!(events.windows(2).all(|w| w[0].1 < w[1].1), "ids increase");
    assert_eq!(events.last().unwrap().2["result"]["status"], "paused");
}

#[rstest]
#[case::not_a_choice(json!("Maybe"))]
#[case::missing_field(json!({ "Reject": {} }))]
#[case::wrong_type(json!(42))]
#[tokio::test]
async fn an_invalid_answer_is_rejected_and_the_run_stays_paused(#[case] answer: Value) {
    let c = cluster().await;
    let run = c.start(0, "A-5").await;
    let (s, v) = c.resume(1, &run, answer).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (_, v) = c.get(0, &format!("/runs/{run}")).await;
    assert_eq!(v["result"]["status"], "paused");
    assert!(c.refunds().is_empty());
}

#[rstest]
#[case::unknown_run("/runs/01a28505-f9de-73e9-9026-d1763cf5c44e", StatusCode::NOT_FOUND)]
#[case::malformed_run_id("/runs/nope", StatusCode::BAD_REQUEST)]
#[tokio::test]
async fn reading_a_missing_run(#[case] path: &str, #[case] expected: StatusCode) {
    let c = cluster().await;
    let (s, v) = c.get(0, path).await;
    assert_eq!(s, expected, "{v}");
}

#[rstest]
#[case::unknown_order(json!({ "order_id": "Z-1", "message": "hi" }), "completed_or_failed")]
#[case::missing_field(json!({ "order_id": "A-1" }), "rejected")]
#[tokio::test]
async fn starting_with_bad_input(#[case] body: Value, #[case] expect: &str) {
    let c = cluster().await;
    let r = c.http.post(c.url(0, "/runs")).json(&body).send().await.unwrap();
    match expect {
        // The tool fails inside the run: the run ends `failed`, the request succeeds.
        "completed_or_failed" => {
            assert_eq!(r.status(), StatusCode::OK);
            let v: Value = r.json().await.unwrap();
            assert_eq!(v["result"]["status"], "failed", "{v}");
            assert_eq!(v["result"]["error"]["step"], "lookup", "{v}");
        }
        // The request body does not deserialize: axum rejects it before Agenz.
        _ => assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn sigterm_shuts_down_cleanly() {
    let mut c = cluster().await;
    let pid = c.pid(0);
    let status = Command::new("kill").args(["-TERM", &pid.to_string()]).status().await.unwrap();
    assert!(status.success());
    let exit = tokio::time::timeout(Duration::from_secs(10), c.nodes[0].child.wait()).await.expect("exits").unwrap();
    assert!(exit.success(), "{exit:?}");
    // The other process keeps serving the shared runs.
    let run = c.start(1, "A-6").await;
    assert_eq!(c.resume(1, &run, json!("Approve")).await.0, StatusCode::OK);
}
