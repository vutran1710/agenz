//! A2A v1.0: Agent Card and the JSON-RPC methods SendMessage, SendStreamingMessage,
//! GetTask and CancelTask.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use rstest::rstest;
use serde_json::{Value, json};

fn message(parts: Value) -> Value {
    json!({"message": {"messageId": "m-1", "role": "ROLE_USER", "parts": parts}})
}

fn reply(task_id: &str, parts: Value) -> Value {
    json!({"message": {"messageId": "m-2", "role": "ROLE_USER", "taskId": task_id, "parts": parts}})
}

#[tokio::test]
async fn agent_card() {
    let h = harness(&["greet"], "public_url: https://agents.example.com/\n").await;
    let r = h.get("/a2a/greet/.well-known/agent-card.json").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("cache-control"), Some("max-age=300"));
    let c = r.json();
    assert_eq!(c["name"], "greet");
    assert_eq!(c["description"], "Says hello");
    assert_eq!(c["version"], "1.2.0");
    let iface = &c["supportedInterfaces"][0];
    assert_eq!(iface["url"], "https://agents.example.com/a2a/greet");
    assert_eq!(iface["protocolBinding"], "JSONRPC");
    assert_eq!(iface["protocolVersion"], "1.0");
    assert_eq!(c["capabilities"]["streaming"], true);
    assert_eq!(c["capabilities"]["pushNotifications"], false);
    assert!(c["skills"][0]["id"].is_string());
    assert_eq!(c["defaultInputModes"][0], "text/plain", "text in");
    assert_eq!(c["defaultOutputModes"], json!(["application/json", "text/plain"]), "JSON or text out");
    assert!(!c.to_string().contains("inputSchema"), "{c}");
    assert!(c["securitySchemes"]["apiKey"].is_object());
}

#[tokio::test]
async fn send_message_completes() {
    let h = harness(&["greet", "echo"], "").await;
    let v = h.a2a("greet", "SendMessage", message(json!([{"text": "Lin"}]))).await;
    let t = &v["result"]["task"];
    assert_eq!(t["status"]["state"], "TASK_STATE_COMPLETED", "{v}");
    assert_eq!(t["artifacts"][0]["artifactId"], "output");
    assert_eq!(t["artifacts"][0]["parts"][0], json!({"text": "hello Lin", "mediaType": "text/plain"}), "text out");
    assert_eq!(t["contextId"], t["id"], "a new task gets its own context");

    // Text parts are the input; a data part is the context; JSON comes back as data.
    let v = h
        .a2a("echo", "SendMessage", message(json!([{"text": "a"}, {"data": {"customer_id": "c1"}}, {"text": "b"}])))
        .await;
    let part = &v["result"]["task"]["artifacts"][0]["parts"][0];
    assert_eq!(part["data"], json!({"text": "a\nb", "context": {"customer_id": "c1"}}), "{v}");
    assert_eq!(part["mediaType"], "application/json");
}

#[tokio::test]
async fn input_required_then_answer_then_get() {
    let h = harness(&["approve"], "").await;
    let mut first = message(json!([{"text": "chair"}]));
    first["message"]["contextId"] = json!("ctx-7");
    let v = h.a2a("approve", "SendMessage", first).await;
    let t = &v["result"]["task"];
    assert_eq!(t["status"]["state"], "TASK_STATE_INPUT_REQUIRED", "{v}");
    assert_eq!(t["contextId"], "ctx-7");
    let parts = &t["status"]["message"]["parts"];
    assert_eq!(parts[0]["text"], "Approve chair?");
    assert_eq!(parts[1]["data"]["key"], "review");
    assert_eq!(parts[1]["data"]["to"], "lead");
    let task_id = t["id"].as_str().unwrap().to_string();

    // GetTask while waiting.
    let g = h.a2a("approve", "GetTask", json!({"id": task_id})).await;
    assert_eq!(g["result"]["status"]["state"], "TASK_STATE_INPUT_REQUIRED");
    assert_eq!(g["result"]["contextId"], "ctx-7");

    // A wrong answer is invalid params; the task is still waiting.
    let bad = h.a2a("approve", "SendMessage", reply(&task_id, json!([{"data": {"review": "maybe"}}]))).await;
    assert_eq!(bad["error"]["code"], -32602, "{bad}");

    let done = h
        .a2a("approve", "SendMessage", reply(&task_id, json!([{"data": {"review": {"reject": {"reason": "ugly"}}}}])))
        .await;
    let t = &done["result"]["task"];
    assert_eq!(t["status"]["state"], "TASK_STATE_COMPLETED", "{done}");
    assert_eq!(t["id"], task_id.as_str());
    assert_eq!(t["contextId"], "ctx-7");
    assert_eq!(t["artifacts"][0]["parts"][0]["data"]["status"], "rejected: ugly");

    let g = h.a2a("approve", "GetTask", json!({"id": task_id})).await;
    assert_eq!(g["result"]["status"]["state"], "TASK_STATE_COMPLETED");

    // A completed task takes no more messages and cannot be cancelled.
    let again = h.a2a("approve", "SendMessage", reply(&task_id, json!([{"text": "approve"}]))).await;
    assert_eq!(again["error"]["code"], -32004, "{again}");
    let c = h.a2a("approve", "CancelTask", json!({"id": task_id})).await;
    assert_eq!(c["error"]["code"], -32002, "{c}");
}

/// An input-required task is answered by ask key, wrapped in `answers`, or, with one
/// ask pending, by the bare answer.
#[rstest]
#[case::text(json!([{"text": "approve"}]), "approved")]
#[case::keyed(json!([{"data": {"review": "approve"}}]), "approved")]
#[case::wrapped(json!([{"data": {"answers": {"review": {"reject": {"reason": "no"}}}}}]), "rejected: no")]
#[case::bare_value(json!([{"data": {"reject": {"reason": "late"}}}]), "rejected: late")]
#[tokio::test]
async fn answers_to_an_input_required_task(#[case] parts: Value, #[case] status: &str) {
    let h = harness(&["approve"], "").await;
    let v = h.a2a("approve", "SendMessage", message(json!([{"text": "x"}]))).await;
    let id = v["result"]["task"]["id"].as_str().unwrap().to_string();
    let done = h.a2a("approve", "SendMessage", reply(&id, parts)).await;
    assert_eq!(done["result"]["task"]["artifacts"][0]["parts"][0]["data"]["status"], status, "{done}");
}

#[tokio::test]
async fn cancel_task() {
    let h = harness(&["approve"], "").await;
    let v = h.a2a("approve", "SendMessage", message(json!([{"text": "x"}]))).await;
    let id = v["result"]["task"]["id"].as_str().unwrap().to_string();
    let c = h.a2a("approve", "CancelTask", json!({"id": id})).await;
    assert_eq!(c["result"]["status"]["state"], "TASK_STATE_CANCELED", "{c}");
    let g = h.a2a("approve", "GetTask", json!({"id": id})).await;
    assert_eq!(g["result"]["status"]["state"], "TASK_STATE_CANCELED");
}

#[tokio::test]
async fn return_immediately_then_poll() {
    let h = harness(&["ship"], "").await;
    let mut p = message(json!([{"text": "hold-q"}]));
    p["configuration"] = json!({"returnImmediately": true});
    let v = h.a2a("ship", "SendMessage", p).await;
    let t = &v["result"]["task"];
    assert!(matches!(t["status"]["state"].as_str(), Some("TASK_STATE_SUBMITTED" | "TASK_STATE_WORKING")), "{v}");
    let id = t["id"].as_str().unwrap().to_string();
    h.tools.release(1);
    for _ in 0..200 {
        let g = h.a2a("ship", "GetTask", json!({"id": id})).await;
        if g["result"]["status"]["state"] == "TASK_STATE_COMPLETED" {
            assert_eq!(g["result"]["artifacts"][0]["parts"][0]["data"]["id"], "r-hold-q");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("task never completed");
}

#[tokio::test]
async fn streaming_message() {
    let h = harness(&["approve"], "").await;
    let body = json!({"jsonrpc": "2.0", "id": "s1", "method": "SendStreamingMessage", "params": message(json!([{"text": "x"}]))});
    let r = h.post("/a2a/approve", body).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), Some("text/event-stream"));
    let ev = r.sse();
    assert!(ev.iter().all(|e| e.data["jsonrpc"] == "2.0" && e.data["id"] == "s1"));
    assert!(ev[0].data["result"]["task"]["id"].is_string(), "the first event is the task: {:?}", ev[0].data);
    let last = &ev.last().unwrap().data["result"]["statusUpdate"];
    assert_eq!(last["status"]["state"], "TASK_STATE_INPUT_REQUIRED", "{ev:?}");
    let id = last["taskId"].as_str().unwrap().to_string();

    let body = json!({"jsonrpc": "2.0", "id": "s2", "method": "SendStreamingMessage", "params": reply(&id, json!([{"text": "approve"}]))});
    let ev = h.post("/a2a/approve", body).await.sse();
    let kinds: Vec<&str> =
        ev.iter().map(|e| e.data["result"].as_object().unwrap().keys().next().unwrap().as_str()).collect();
    assert_eq!(kinds.first(), Some(&"task"));
    assert!(kinds.contains(&"artifactUpdate"), "{kinds:?}");
    let last = &ev.last().unwrap().data["result"]["statusUpdate"]["status"]["state"];
    assert_eq!(last, "TASK_STATE_COMPLETED");
}

#[rstest]
#[case::unknown_method("Frobnicate", json!({}), -32601)]
#[case::v0_3_method("message/send", json!({}), -32601)]
#[case::unsupported_list("ListTasks", json!({}), -32004)]
#[case::push_config("CreateTaskPushNotificationConfig", json!({}), -32003)]
#[case::extended_card("GetExtendedAgentCard", json!({}), -32007)]
#[case::get_unknown_task("GetTask", json!({"id": "0190b4a1-0000-7000-8000-000000000000"}), -32001)]
#[case::get_without_id("GetTask", json!({}), -32602)]
#[case::cancel_unknown_task("CancelTask", json!({"id": "nope"}), -32001)]
#[case::send_without_message("SendMessage", json!({}), -32602)]
#[case::send_without_parts("SendMessage", message(json!([])), -32602)]
#[case::send_to_unknown_task("SendMessage", reply("0190b4a1-0000-7000-8000-000000000000", json!([{"text": "x"}])), -32001)]
#[tokio::test]
async fn rpc_errors(#[case] method: &str, #[case] params: Value, #[case] code: i64) {
    let h = harness(&["greet"], "").await;
    let v = h.a2a("greet", method, params).await;
    assert_eq!(v["error"]["code"], code, "{v}");
    assert!(v["error"]["message"].is_string());
    assert!(v.get("result").is_none());
}

#[rstest]
#[case::missing_header(None, -32009)]
#[case::old_version(Some("0.3"), -32009)]
#[case::current(Some("1.0"), 0)]
#[tokio::test]
async fn version_header(#[case] version: Option<&str>, #[case] code: i64) {
    let h = harness(&["greet"], "").await;
    let mut b = Request::builder().method("POST").uri("/a2a/greet").header("authorization", format!("Bearer {KEY}"));
    if let Some(v) = version {
        b = b.header("a2a-version", v);
    }
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "SendMessage", "params": message(json!([{"text": "x"}]))});
    let v = send(&h.router, b.body(Body::from(body.to_string())).unwrap()).await.json();
    assert_eq!(v["error"]["code"].as_i64().unwrap_or(0), code, "{v}");
}

#[tokio::test]
async fn malformed_json_rpc() {
    let h = harness(&["greet"], "").await;
    let req = Request::builder()
        .method("POST")
        .uri("/a2a/greet")
        .header("authorization", format!("Bearer {KEY}"))
        .header("a2a-version", "1.0")
        .body(Body::from("{oops"))
        .unwrap();
    let v = send(&h.router, req).await.json();
    assert_eq!(v["error"]["code"], -32700);
    assert_eq!(v["id"], Value::Null);
}

#[tokio::test]
async fn overload_is_429_with_rpc_error() {
    let h = harness(&["ship"], "limits: { max_concurrent_runs: 1, max_queued_runs: 0 }\n").await;
    let id = h.start_async("ship", "hold-1").await;
    h.wait_status(&id, "running").await;
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "SendMessage", "params": message(json!([{"text": "x"}]))});
    let r = h.post("/a2a/ship", body).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.header("retry-after").is_some());
    assert_eq!(r.json()["error"]["code"], -32000);
    h.tools.release(1);
}
