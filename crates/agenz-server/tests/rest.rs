//! The native REST API: agents, runs (sync, async, stream, detach), events with replay,
//! resume, cancel, admission control, ops routes and problem responses.

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use common::*;
use rstest::rstest;
use serde_json::{Value, json};

#[tokio::test]
async fn lists_and_describes_agents() {
    let h = harness(&["greet", "approve"], "").await;
    assert_eq!(h.server.agents(), ["approve", "greet"]);

    let list = h.get("/v1/agents").await.json();
    let names: Vec<&str> = list["agents"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["approve", "greet"]);
    assert_eq!(list["agents"][1]["version"], "1.2.0");
    assert_eq!(list["agents"][1]["description"], "Says hello");
    assert!(list["agents"][1]["digest"].is_string());

    let d = h.get("/v1/agents/greet").await.json();
    assert_eq!(d["input_schema"]["type"], "string", "a run's input is text");
    assert!(d.get("output_schema").is_none(), "the output is any JSON: {d}");
    assert_eq!(d["can_pause"], false);
    assert_eq!(d["asks"], json!({}));
    assert_eq!(d["people"], json!([{"name": "user", "channel": "pause"}]), "the implicit person");

    let d = h.get("/v1/agents/approve").await.json();
    assert_eq!(d["can_pause"], true);
    let ask = &d["asks"]["review"];
    assert_eq!(ask["site"], "step");
    assert_eq!(ask["people"], json!(["lead"]));
    assert_eq!(ask["pick"], "one");
    assert!(ask["answer_schema"].is_object(), "{d}");
    assert_eq!(d["people"], json!([{"name": "lead", "channel": "pause"}]));
}

#[tokio::test]
async fn sync_run_returns_the_result() {
    let h = harness(&["greet"], "").await;
    let r = h.run("greet", "Ada").await;
    assert_eq!(r["status"], "completed");
    assert_eq!(r["output"], "hello Ada", "the output is the last step's result, here text");
    assert_eq!(r["agent"], "greet");
    let got = h.get(&format!("/v1/runs/{}", r["run_id"].as_str().unwrap())).await.json();
    assert_eq!(got["output"], r["output"]);
    assert_eq!(got["meta"]["steps"], 1);
}

#[rstest]
#[case::input_and_context(json!({"input": "hi", "context": {"customer_id": "c1", "tier": 2}}), json!({"text": "hi", "context": {"customer_id": "c1", "tier": 2}}))]
#[case::input_only(json!({"input": "hi"}), json!({"text": "hi", "context": {}}))]
#[case::input_defaults_to_empty(json!({"context": {"a": 1}}), json!({"text": "", "context": {"a": 1}}))]
#[case::empty_body(json!({}), json!({"text": "", "context": {}}))]
#[tokio::test]
async fn run_requests(#[case] body: Value, #[case] output: Value) {
    let h = harness(&["echo"], "").await;
    let r = h.post("/v1/agents/echo/runs", body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["output"], output);
}

#[tokio::test]
async fn async_run_then_long_poll() {
    let h = harness(&["ship"], "").await;
    let r = h.post("/v1/agents/ship/runs?async=true", json!({"input": "hold-1"})).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let id = r.json()["run_id"].as_str().unwrap().to_string();
    assert_eq!(r.header("location"), Some(format!("/v1/runs/{id}").as_str()));

    let running = h.get(&format!("/v1/runs/{id}?wait=50ms")).await.json();
    assert_eq!(running["status"], "running");

    let tools = h.tools.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        tools.release(1);
    });
    let done = h.get(&format!("/v1/runs/{id}?wait=10s")).await.json();
    assert_eq!(done["status"], "completed");
    assert_eq!(done["output"], json!({"id": "r-hold-1"}));
}

#[tokio::test]
async fn sse_stream_in_order_then_replay() {
    let h = harness(&["ship"], "").await;
    let r = h.post("/v1/agents/ship/runs?stream=true", json!({"input": "o1"})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), Some("text/event-stream"));
    let events = r.sse();
    assert_eq!(
        kinds(&events),
        ["run_started", "step_started", "tool_called", "state_updated", "step_ended", "run_ended"]
    );
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e.id.as_deref(), Some((i + 1).to_string().as_str()), "SSE ids are the per-run seq");
        assert_eq!(e.data["seq"], i as u64 + 1);
        assert_eq!(e.data["type"], e.event.clone().unwrap());
    }
    assert_eq!(events[2].data["input"], json!({"order": "o1"}));
    assert_eq!(events[2].data["output"], json!({"id": "r-o1"}));
    assert_eq!(events[3].data["field"], "receipt");
    let run_id = events[0].data["run_id"].as_str().unwrap().to_string();
    assert_eq!(events[5].data["result"]["status"], "completed");

    // Last-Event-ID replays everything after that id.
    let mut req = request("GET", &format!("/v1/runs/{run_id}/events"), Some(KEY), None);
    req.headers_mut().insert("last-event-id", "3".parse().unwrap());
    let replay = send(&h.router, req).await.sse();
    assert_eq!(kinds(&replay), ["state_updated", "step_ended", "run_ended"]);
    assert_eq!(replay[0].id.as_deref(), Some("4"));

    let all = h.get(&format!("/v1/runs/{run_id}/events")).await.sse();
    assert_eq!(all.len(), 6);
    let tail = h.get(&format!("/v1/runs/{run_id}/events?after=6")).await.sse();
    assert!(tail.is_empty());
}

/// A person with an `http` channel in the agent file: the server posts the question and
/// the run continues with the answer, without pausing.
#[tokio::test]
async fn a_person_reached_over_http_answers_without_a_pause() {
    let h = harness(&["reviewed"], "").await;
    let r = h.run("reviewed", "laptop").await;
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["output"], json!({"status": "approved", "decision": "approve"}));
    let asked = h.tools.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["to"], "reviewer");
    assert_eq!(asked[0]["key"], "review");
    assert_eq!(asked[0]["question"], "Approve laptop?");

    // The description names who the agent may ask, without the channel's URL or headers.
    let d = h.get("/v1/agents/reviewed").await.json();
    assert_eq!(d["people"], json!([{ "name": "reviewer", "channel": "http" }]));
    assert!(!d.to_string().contains("X-Token"), "{d}");
}

/// `provide.people` answers for a person the agent declares `pause`: the server config
/// plays the app, whose code wins over the person's channel.
#[tokio::test]
async fn provide_people_answers_over_http() {
    let tools = Tools::start().await;
    let extra = format!("provide:\n  people:\n    lead: {{ http: {{ url: \"{}\" }} }}\n", tools.url("/review"));
    let h = harness_with(tools, &["approve"], &extra).await;
    let r = h.run("approve", "a lamp").await;
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["output"]["status"], "approved");
    assert_eq!(h.tools.asked.lock().unwrap()[0]["to"], "lead");
}

#[tokio::test]
async fn pause_resume_continues_numbering() {
    let h = harness(&["approve"], "").await;
    let r = h.run("approve", "laptop").await;
    assert_eq!(r["status"], "paused");
    let pending = &r["pending"][0];
    assert_eq!(pending["key"], "review");
    assert_eq!(pending["question"], "Approve laptop?");
    assert_eq!(pending["to"], "lead");
    assert_eq!(pending["kind"]["type"], "ask");
    assert!(pending["answer_schema"].is_object());
    let id = r["run_id"].as_str().unwrap().to_string();
    assert!(h.tools.asked.lock().unwrap().is_empty(), "a `pause` person is not sent anything");

    let first = h.get(&format!("/v1/runs/{id}/events")).await.sse();
    assert_eq!(first.last().unwrap().event.as_deref(), Some("run_ended"));

    let done = h
        .post(&format!("/v1/runs/{id}/resume"), json!({"answers": {"review": {"reject": {"reason": "too pricey"}}}}))
        .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.text());
    assert_eq!(done.json()["output"]["status"], "rejected: too pricey");

    let all = h.get(&format!("/v1/runs/{id}/events")).await.sse();
    let ids: Vec<u64> = all.iter().map(|e| e.id.as_ref().unwrap().parse().unwrap()).collect();
    assert_eq!(ids, (1..=all.len() as u64).collect::<Vec<_>>(), "numbering continues across the resume");
    assert_eq!(all.iter().filter(|e| e.event.as_deref() == Some("run_ended")).count(), 2);
}

/// A person declared `{}` that `provide:` does not name: their questions pause the run.
#[tokio::test]
async fn an_app_person_pauses_without_provide() {
    let h = harness(&["hand-off"], "").await;
    let r = h.run("hand-off", "the vase").await;
    assert_eq!(r["status"], "paused", "{r}");
    assert_eq!(r["pending"][0]["to"], "customer");
    assert_eq!(r["pending"][0]["question"], "Gift wrap the vase?");
    let id = r["run_id"].as_str().unwrap();
    let done = h.post(&format!("/v1/runs/{id}/resume"), json!({"answers": {"wrap": "yes"}})).await;
    assert_eq!(done.json()["output"], true, "{}", done.text());
}

#[tokio::test]
async fn resume_streams_only_the_new_invocation() {
    let h = harness(&["approve"], "").await;
    let r = h.run("approve", "x").await;
    let id = r["run_id"].as_str().unwrap();
    let before = h.get(&format!("/v1/runs/{id}/events")).await.sse().len();
    let s = h.post(&format!("/v1/runs/{id}/resume?stream=true"), json!({"answers": {"review": "approve"}})).await;
    let events = s.sse();
    assert_eq!(events[0].id.as_deref(), Some((before + 1).to_string().as_str()));
    assert_eq!(events.last().unwrap().data["result"]["output"]["status"], "approved");
}

#[rstest]
#[case::not_a_choice(json!({"answers": {"review": "maybe"}}), 400, "invalid-answer")]
#[case::missing_field(json!({"answers": {"review": {"reject": {}}}}), 400, "invalid-answer")]
#[case::empty_answers(json!({"answers": {}}), 400, "bad-request")]
#[case::no_answers(json!({"input": "x"}), 400, "bad-request")]
#[tokio::test]
async fn bad_resumes_are_problems(#[case] body: Value, #[case] status: u16, #[case] slug: &str) {
    let h = harness(&["approve"], "").await;
    let r = h.run("approve", "x").await;
    let id = r["run_id"].as_str().unwrap();
    h.post(&format!("/v1/runs/{id}/resume"), body).await.assert_problem(status, slug);
    // The run is still paused and resumable.
    assert_eq!(h.get(&format!("/v1/runs/{id}")).await.json()["status"], "paused");
}

#[tokio::test]
async fn resume_of_a_completed_run_conflicts() {
    let h = harness(&["greet"], "").await;
    let r = h.run("greet", "x").await;
    let id = r["run_id"].as_str().unwrap();
    let p = h
        .post(&format!("/v1/runs/{id}/resume"), json!({"answers": {"k": 1}}))
        .await
        .assert_problem(409, "run-not-paused");
    assert!(p["detail"].as_str().unwrap().contains("completed"), "{p}");
}

#[tokio::test]
async fn cancel_a_paused_run() {
    let h = harness(&["approve"], "").await;
    let r = h.run("approve", "x").await;
    let id = r["run_id"].as_str().unwrap();
    let c = h.post(&format!("/v1/runs/{id}/cancel"), json!({})).await;
    assert_eq!(c.status, StatusCode::OK, "{}", c.text());
    assert_eq!(c.json()["status"], "stopped");
    assert_eq!(c.json()["meta"]["stopped_by"], "cancelled");
    assert_eq!(h.get(&format!("/v1/runs/{id}")).await.json()["status"], "stopped");
    let events = h.get(&format!("/v1/runs/{id}/events")).await.sse();
    assert_eq!(events.last().unwrap().data["result"]["status"], "stopped");
    // Cancelling again: the run already ended.
    h.post(&format!("/v1/runs/{id}/cancel"), json!({})).await.assert_problem(409, "run-ended");
    h.post(&format!("/v1/runs/{id}/resume"), json!({"answers": {"review": "approve"}}))
        .await
        .assert_problem(409, "run-not-paused");
}

#[tokio::test]
async fn cancel_a_running_run() {
    let h = harness(&["ship"], "").await;
    let id = h.start_async("ship", "hold-c").await;
    h.wait_status(&id, "running").await;
    let c = h.post(&format!("/v1/runs/{id}/cancel"), json!({})).await;
    assert_eq!(c.status, StatusCode::OK, "{}", c.text());
    assert_eq!(c.json()["status"], "stopped");
    h.tools.release(1);
}

#[tokio::test]
async fn admission_full_is_429_with_retry_after() {
    let h = harness(
        &["ship"],
        "limits: { max_concurrent_runs: 1, per_agent_concurrent_runs: 1, max_queued_runs: 1, retry_after: 7s }\n",
    )
    .await;
    let running = h.start_async("ship", "hold-a").await;
    h.wait_status(&running, "running").await;
    let queued = h.start_async("ship", "hold-b").await;
    let q = h.get(&format!("/v1/runs/{queued}")).await.json();
    assert_eq!(q["status"], "running", "a queued run reports running");

    let r = h.post("/v1/agents/ship/runs", json!({"input": "c"})).await;
    r.assert_problem(429, "too-many-runs");
    assert_eq!(r.header("retry-after"), Some("7"));

    let metrics = h.get("/metrics").await.text();
    assert!(metrics.contains("agenz_runs_rejected_total{agent=\"ship\"} 1"), "{metrics}");
    assert!(metrics.contains("agenz_runs_queued{agent=\"ship\"} 1"), "{metrics}");

    h.tools.release(2);
    for id in [running, queued] {
        assert_eq!(h.get(&format!("/v1/runs/{id}?wait=10s")).await.json()["status"], "completed");
    }
    // Slots free again.
    assert_eq!(h.run("ship", "d").await["status"], "completed");
}

#[rstest]
#[case::global_limit("limits: { max_concurrent_runs: 1, max_queued_runs: 0 }\n")]
#[case::per_agent_limit("limits: { per_agent_concurrent_runs: 1, max_queued_runs: 0 }\n")]
#[tokio::test]
async fn either_limit_rejects(#[case] limits: &str) {
    let h = harness(&["ship"], limits).await;
    let id = h.start_async("ship", "hold-x").await;
    h.wait_status(&id, "running").await;
    h.post("/v1/agents/ship/runs?async=true", json!({"input": "y"})).await.assert_problem(429, "too-many-runs");
    h.tools.release(1);
}

#[tokio::test]
async fn disconnect_cancels_unless_detached() {
    let h = harness(&["ship"], "").await;
    // A sync run whose client goes away is cancelled.
    let req = request("POST", "/v1/agents/ship/runs", Some(KEY), Some(&json!({"input": "hold-1"})));
    let fut = send(&h.router, req);
    let _ = tokio::time::timeout(Duration::from_millis(200), fut).await;
    let runs = h.get("/metrics").await.text();
    assert!(runs.contains("agenz_runs_cancelled_total"), "{runs}");

    // A detached one keeps going.
    let req = request("POST", "/v1/agents/ship/runs?detach=true", Some(KEY), Some(&json!({"input": "hold-2"})));
    let _ = tokio::time::timeout(Duration::from_millis(200), send(&h.router, req)).await;
    h.tools.release(2);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let m = h.get("/metrics").await.text();
    assert!(m.contains("agenz_runs_ended_total{agent=\"ship\",status=\"completed\"} 1"), "{m}");
    assert!(m.contains("agenz_runs_ended_total{agent=\"ship\",status=\"stopped\"} 1"), "{m}");
}

#[rstest]
#[case::object_input("/v1/agents/greet/runs", json!({"input": {"name": "x"}}), 400, "invalid-input")]
#[case::number_input("/v1/agents/greet/runs", json!({"input": 3}), 400, "invalid-input")]
#[case::list_input("/v1/agents/greet/runs", json!({"input": ["a"]}), 400, "invalid-input")]
#[case::context_not_an_object("/v1/agents/greet/runs", json!({"input": "x", "context": "c1"}), 400, "invalid-input")]
#[case::unknown_field("/v1/agents/greet/runs", json!({"name": "x"}), 400, "bad-request")]
#[case::body_not_an_object("/v1/agents/greet/runs", json!("x"), 400, "bad-request")]
#[case::unknown_agent("/v1/agents/nope/runs", json!({"input": "x"}), 404, "agent-not-found")]
#[case::unknown_run("/v1/runs/0190b4a1-0000-7000-8000-000000000000/cancel", json!({}), 404, "run-not-found")]
#[case::bad_run_id("/v1/runs/not-a-uuid/resume", json!({"answers": {"a": 1}}), 404, "run-not-found")]
#[tokio::test]
async fn request_problems(#[case] uri: &str, #[case] body: Value, #[case] status: u16, #[case] slug: &str) {
    let h = harness(&["greet"], "").await;
    h.post(uri, body).await.assert_problem(status, slug);
}

#[rstest]
#[case::not_json("POST", "/v1/agents/greet/runs", "{not json", 400, "invalid-json")]
#[case::too_large("POST", "/v1/agents/greet/runs", "big", 413, "body-too-large")]
#[case::bad_wait("GET", "/v1/runs/0190b4a1-0000-7000-8000-000000000000?wait=soon", "", 400, "bad-request")]
#[case::no_route("GET", "/v2/nothing", "", 404, "not-found")]
#[case::wrong_method("DELETE", "/v1/agents", "", 405, "method-not-allowed")]
#[tokio::test]
async fn raw_request_problems(
    #[case] method: &str,
    #[case] uri: &str,
    #[case] body: &str,
    #[case] status: u16,
    #[case] slug: &str,
) {
    let h = harness(&["greet"], "limits: { max_body_bytes: 64 }\n").await;
    let body = if body == "big" { format!("{{\"input\": \"{}\"}}", "x".repeat(200)) } else { body.to_string() };
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {KEY}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body))
        .unwrap();
    send(&h.router, req).await.assert_problem(status, slug);
}

#[tokio::test]
async fn ops_routes() {
    let h = harness(&["greet"], "").await;
    for path in ["/healthz", "/readyz"] {
        let r = h.call("GET", path, None, None).await;
        assert_eq!(r.status, StatusCode::OK, "{path} needs no key");
    }
    h.run("greet", "m").await;
    let m = h.get("/metrics").await;
    assert!(m.header("content-type").unwrap().starts_with("text/plain"));
    let m = m.text();
    for needle in [
        "agenz_runs_started_total{agent=\"greet\"} 1",
        "agenz_runs_ended_total{agent=\"greet\",status=\"completed\"} 1",
        "agenz_run_duration_seconds_count{agent=\"greet\"} 1",
        "agenz_http_requests_total{method=\"POST\",route=\"/v1/agents/{agent}/runs\",status=\"200\"} 1",
        "agenz_runs_active",
    ] {
        assert!(m.contains(needle), "missing `{needle}` in\n{m}");
    }
    let api = h.get("/openapi.json").await.json();
    assert_eq!(api["openapi"], "3.1.0");
    for p in ["/v1/agents", "/v1/agents/{agent}/runs", "/v1/runs/{run_id}/events", "/v1/runs/{run_id}/resume"] {
        assert!(api["paths"][p].is_object(), "{p} missing");
    }
}

#[tokio::test]
async fn protocol_toggles_remove_routes() {
    let h = harness(&["greet"], "protocols: { agui: false, a2a: false }\n").await;
    assert_eq!(h.post("/agui/greet", json!({})).await.status, StatusCode::NOT_FOUND);
    assert_eq!(h.post("/a2a/greet", json!({})).await.status, StatusCode::NOT_FOUND);
    assert_eq!(h.get("/v1/agents").await.status, StatusCode::OK);
}

#[tokio::test]
async fn graceful_shutdown_cancels_after_grace() {
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &["ship"], &tools, "shutdown_grace: 200ms\n");
    let server = agenz_server::build(agenz_server::ServerConfig::from_file(&path).unwrap()).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(server.serve_with_listener(listener, async move {
        let _ = rx.await;
    }));
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let r: Value = client
        .post(format!("{base}/v1/agents/ship/runs?async=true"))
        .bearer_auth(KEY)
        .json(&json!({"input": "hold-forever"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = r["run_id"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = std::time::Instant::now();
    tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), serving).await.expect("shutdown finished").unwrap().unwrap();
    assert!(started.elapsed() >= Duration::from_millis(200), "waited for the grace period");
    assert!(client.get(format!("{base}/healthz")).send().await.is_err(), "no longer accepting");
    drop(id);
    tools.release(1);
}
