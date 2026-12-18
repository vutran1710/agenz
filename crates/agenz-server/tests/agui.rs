//! AG-UI 1.0 over SSE: runs, interrupts (`RUN_FINISHED.outcome`) and resume via
//! `RunAgentInput.resume`.

mod common;

use axum::http::StatusCode;
use common::*;
use rstest::rstest;
use serde_json::{Value, json};

fn run_input(run: &str, extra: Value) -> Value {
    let mut v = json!({"threadId": "thread-1", "runId": run, "state": {}, "messages": [], "tools": [], "context": [], "forwardedProps": {}});
    v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    v
}

fn said(text: &str) -> Value {
    json!({"messages": [{"id": "m1", "role": "user", "content": text}]})
}

#[tokio::test]
async fn completed_run_stream() {
    let h = harness(&["ship"], "").await;
    let r = h.post("/agui/ship", run_input("ui-1", said("o9"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("text/event-stream"));
    let ev = r.sse();
    assert_eq!(
        agui_types(&ev),
        [
            "RUN_STARTED",
            "STEP_STARTED",
            "TOOL_CALL_START",
            "TOOL_CALL_ARGS",
            "TOOL_CALL_END",
            "TOOL_CALL_RESULT",
            "STATE_DELTA",
            "STEP_FINISHED",
            "RUN_FINISHED"
        ]
    );
    assert_eq!(ev[0].data["threadId"], "thread-1");
    assert_eq!(ev[0].data["runId"], "ui-1");
    assert_eq!(ev[2].data["toolCallName"], "ship_order");
    assert_eq!(serde_json::from_str::<Value>(ev[3].data["delta"].as_str().unwrap()).unwrap(), json!({"order": "o9"}));
    assert_eq!(ev[2].data["toolCallId"], ev[5].data["toolCallId"]);
    assert_eq!(ev[6].data["delta"][0]["path"], "/receipt");
    let fin = &ev[8].data;
    assert_eq!(fin["outcome"]["type"], "success");
    assert_eq!(fin["result"], json!({"id": "r-o9"}));
    assert!(ev.iter().all(|e| e.id.is_none() && e.event.is_none()), "AG-UI events are data-only");
}

/// `$input` is the latest user message; `$context` is `forwardedProps.context`.
#[rstest]
#[case::latest_user_message(
    json!({"messages": [
        {"id": "1", "role": "user", "content": "first"},
        {"id": "2", "role": "assistant", "content": "ok"},
        {"id": "3", "role": "user", "content": [{"type": "text", "text": "second"}]}
    ]}),
    json!({"text": "second", "context": {}})
)]
#[case::forwarded_context(
    json!({"messages": [{"id": "1", "role": "user", "content": "hi"}], "forwardedProps": {"context": {"customer_id": "c1"}}}),
    json!({"text": "hi", "context": {"customer_id": "c1"}})
)]
#[case::no_messages(json!({}), json!({"text": "", "context": {}}))]
#[tokio::test]
async fn run_input_mapping(#[case] extra: Value, #[case] output: Value) {
    let h = harness(&["echo"], "").await;
    let ev = h.post("/agui/echo", run_input("ui-1", extra)).await.sse();
    let fin = ev.last().unwrap();
    assert_eq!(fin.data["type"], "RUN_FINISHED", "{ev:?}");
    assert_eq!(fin.data["result"], output);
}

#[tokio::test]
async fn text_output() {
    let h = harness(&["greet"], "").await;
    let ev = h.post("/agui/greet", run_input("ui-1", said("Grace"))).await.sse();
    assert_eq!(ev.last().unwrap().data["result"], "hello Grace");
}

#[tokio::test]
async fn interrupt_then_resume() {
    let h = harness(&["approve"], "").await;
    let r = h.post("/agui/approve", run_input("ui-1", said("a desk"))).await;
    let ev = r.sse();
    let types = agui_types(&ev);
    assert_eq!(types.first().map(String::as_str), Some("RUN_STARTED"));
    assert_eq!(types.last().map(String::as_str), Some("RUN_FINISHED"));
    let outcome = &ev.last().unwrap().data["outcome"];
    assert_eq!(outcome["type"], "interrupt", "{outcome}");
    let interrupt = &outcome["interrupts"][0];
    assert_eq!(interrupt["message"], "Approve a desk?");
    assert_eq!(interrupt["reason"], "agenz.ask");
    assert!(interrupt["responseSchema"].is_object());
    assert_eq!(interrupt["metadata"]["agenz"]["to"], "lead");
    let id = interrupt["id"].as_str().unwrap().to_string();
    let run_id = id.split('/').next().unwrap().to_string();
    assert!(id.ends_with("/review"), "{id}");
    assert_eq!(h.get(&format!("/v1/runs/{run_id}")).await.json()["status"], "paused");

    // A wrong answer is a problem, not a stream.
    let bad = h
        .post(
            "/agui/approve",
            run_input("ui-2", json!({"resume": [{"interruptId": id, "status": "resolved", "payload": "maybe"}]})),
        )
        .await;
    bad.assert_problem(400, "invalid-answer");

    let r = h
        .post(
            "/agui/approve",
            run_input("ui-3", json!({"resume": [{"interruptId": id, "status": "resolved", "payload": "approve"}]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let ev = r.sse();
    let fin = ev.last().unwrap();
    assert_eq!(fin.data["type"], "RUN_FINISHED");
    assert_eq!(fin.data["runId"], "ui-3");
    assert_eq!(fin.data["outcome"]["type"], "success");
    assert_eq!(fin.data["result"]["status"], "approved");
}

#[tokio::test]
async fn cancelled_interrupt_cancels_the_run() {
    let h = harness(&["approve"], "").await;
    let ev = h.post("/agui/approve", run_input("ui-1", said("x"))).await.sse();
    let id = ev.last().unwrap().data["outcome"]["interrupts"][0]["id"].as_str().unwrap().to_string();
    let r = h
        .post("/agui/approve", run_input("ui-2", json!({"resume": [{"interruptId": id, "status": "cancelled"}]})))
        .await;
    let ev = r.sse();
    assert_eq!(agui_types(&ev), ["RUN_STARTED", "RUN_FINISHED"], "every AG-UI run opens with RUN_STARTED");
    assert_eq!(ev[1].data["outcome"]["type"], "cancelled");
    let run_id = id.split('/').next().unwrap();
    assert_eq!(h.get(&format!("/v1/runs/{run_id}")).await.json()["status"], "stopped");
}

#[rstest]
#[case::not_an_agui_body(json!({"input": "x"}), 400, "bad-request")]
#[case::context_not_an_object(run_input("r", json!({"forwardedProps": {"context": 3}})), 400, "bad-request")]
#[case::messages_not_a_list(run_input("r", json!({"messages": {"role": "user"}})), 400, "bad-request")]
#[case::unknown_run(run_input("r", json!({"resume": [{"interruptId": "0190b4a1-0000-7000-8000-000000000000/k", "status": "resolved", "payload": 1}]})), 404, "run-not-found")]
#[case::major_version(run_input("r", json!({"protocolVersion": "2.0.0"})), 400, "bad-request")]
#[tokio::test]
async fn errors_before_the_stream_are_problems(#[case] body: Value, #[case] status: u16, #[case] slug: &str) {
    let h = harness(&["greet"], "").await;
    h.post("/agui/greet", body).await.assert_problem(status, slug);
}

#[tokio::test]
async fn interrupt_of_another_agent_is_unknown() {
    let h = harness(&["approve", "greet"], "").await;
    let ev = h.post("/agui/approve", run_input("ui-1", said("x"))).await.sse();
    let id = ev.last().unwrap().data["outcome"]["interrupts"][0]["id"].as_str().unwrap().to_string();
    let r = h
        .post(
            "/agui/greet",
            run_input("ui-2", json!({"resume": [{"interruptId": id, "status": "resolved", "payload": "approve"}]})),
        )
        .await;
    r.assert_problem(404, "run-not-found");
}
