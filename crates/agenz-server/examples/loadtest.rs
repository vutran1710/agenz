//! Load test: N concurrent runs against a real `agenz-server` over TCP.
//!
//! Everything runs in this process: a mock OpenAI-compatible gateway (fixed latency),
//! a mock HTTP tool, and the server itself on 127.0.0.1. Each run is an `llm` step
//! (structured reply) then a `tool` step, started with a sync `POST
//! /v1/agents/load/runs`. The client keeps `--concurrency` requests in flight until
//! `--runs` have finished, then reports latency percentiles and throughput.
//!
//! ```text
//! cargo run --release -p agenz-server --example loadtest -- --concurrency 256 --runs 2048 --latency-ms 50
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::post;
use serde_json::{Value, json};

const AGENT: &str = r#"
agenz: 1
name: load
inputs: { order: string }
outputs: { receipt: { id: string } }
state:
  plan: { order: string }
  receipt: { id: string }
gateways:
  mock:
    adapter: openai_compatible
    config: { base_url: "GATEWAY_URL" }
models:
  planner: { gateway: mock, model: mock-planner }
requires:
  tools:
    ship_order:
      input: { order: string }
      output: { id: string }
entry: plan
steps:
  plan:
    type: llm
    model: planner
    prompt: "Plan shipping for order {{ $input.order }}"
    response: { order: string }
    output: $plan
    next: ship
  ship:
    type: tool
    tool: ship_order
    input: { order: $plan.order }
    output: $receipt
"#;

struct Args {
    concurrency: usize,
    runs: usize,
    latency: Duration,
}

fn args() -> Args {
    let mut a = Args { concurrency: 256, runs: 2048, latency: Duration::from_millis(50) };
    let argv: Vec<String> = std::env::args().skip(1).collect();
    for pair in argv.chunks(2) {
        let v = pair.get(1).map(String::as_str).unwrap_or_default();
        match pair[0].as_str() {
            "--concurrency" => a.concurrency = v.parse().expect("--concurrency N"),
            "--runs" => a.runs = v.parse().expect("--runs N"),
            "--latency-ms" => a.latency = Duration::from_millis(v.parse().expect("--latency-ms N")),
            other => panic!("unknown flag {other}; flags: --concurrency N --runs N --latency-ms N"),
        }
    }
    a.runs = a.runs.max(a.concurrency);
    a
}

async fn spawn(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A chat-completions endpoint that waits `latency`, then answers with a structured reply.
async fn mock_gateway(latency: Duration, calls: Arc<AtomicU64>) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(_req): axum::Json<Value>| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(latency).await;
                axum::Json(json!({
                    "id": "chatcmpl-1", "object": "chat.completion", "model": "mock-planner",
                    "choices": [{"index": 0, "finish_reason": "stop",
                                 "message": {"role": "assistant", "content": "{\"order\": \"o-1\"}"}}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 6, "total_tokens": 18}
                }))
            }
        }),
    );
    format!("{}/v1", spawn(app).await)
}

async fn mock_tool() -> String {
    let app = Router::new().route(
        "/ship",
        post(|axum::Json(v): axum::Json<Value>| async move {
            axum::Json(json!({"id": format!("r-{}", v["order"].as_str().unwrap_or("?"))}))
        }),
    );
    format!("{}/ship", spawn(app).await)
}

fn pct(sorted: &[Duration], p: f64) -> Duration {
    let i = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
    sorted[i]
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

#[tokio::main]
async fn main() {
    let a = args();
    let calls = Arc::new(AtomicU64::new(0));
    let gateway = mock_gateway(a.latency, calls.clone()).await;
    let tool = mock_tool().await;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("load.agenz.yaml"), AGENT.replace("GATEWAY_URL", &gateway)).unwrap();
    let config = format!(
        "agents: [load.agenz.yaml]\nauth: {{ api_keys: [load-key] }}\nlimits: {{ max_concurrent_runs: 256, per_agent_concurrent_runs: 256, max_queued_runs: 4096 }}\ntools:\n  ship_order:\n    http: {{ url: \"{tool}\" }}\n"
    );
    let cfg = agenz_server::ServerConfig::from_yaml(&config, dir.path(), &|_| None).expect("config");
    let server = agenz_server::build(cfg).await.expect("server");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(server.serve_with_listener(listener, async move {
        let _ = stop_rx.await;
    }));

    let client = reqwest::Client::builder().pool_max_idle_per_host(a.concurrency).build().unwrap();
    let url = format!("{base}/v1/agents/load/runs");
    // Warm up connections and code paths.
    for _ in 0..8 {
        client.post(&url).bearer_auth("load-key").json(&json!({"input": {"order": "warm"}})).send().await.unwrap();
    }

    println!(
        "agenz-server load test: {} runs, {} concurrent, mock gateway latency {} (llm step + tool step per run)",
        a.runs,
        a.concurrency,
        ms(a.latency)
    );
    let next = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    let workers: Vec<_> = (0..a.concurrency)
        .map(|_| {
            let (client, url, next) = (client.clone(), url.clone(), next.clone());
            let total = a.runs as u64;
            tokio::spawn(async move {
                let mut lat = Vec::new();
                let mut errors = Vec::new();
                while next.fetch_add(1, Ordering::Relaxed) < total {
                    let t = Instant::now();
                    let r =
                        client.post(&url).bearer_auth("load-key").json(&json!({"input": {"order": "o"}})).send().await;
                    match r {
                        Ok(r) if r.status().is_success() => {
                            let v: Value = r.json().await.unwrap_or_default();
                            if v["status"] == "completed" {
                                lat.push(t.elapsed());
                            } else {
                                errors.push(format!("run {}: {}", v["status"], v["error"]));
                            }
                        }
                        Ok(r) => errors.push(format!("HTTP {}", r.status())),
                        Err(e) => errors.push(e.to_string()),
                    }
                }
                (lat, errors)
            })
        })
        .collect();
    let mut lat = Vec::new();
    let mut errors = Vec::new();
    for w in workers {
        let (l, e) = w.await.unwrap();
        lat.extend(l);
        errors.extend(e);
    }
    let wall = started.elapsed();
    lat.sort();

    let metrics =
        client.get(format!("{base}/metrics")).bearer_auth("load-key").send().await.unwrap().text().await.unwrap();
    let _ = stop_tx.send(());
    serving.await.unwrap().unwrap();

    println!("completed: {} ok, {} errors in {:.2} s", lat.len(), errors.len(), wall.as_secs_f64());
    if let Some(e) = errors.first() {
        println!("first error: {e}");
    }
    if !lat.is_empty() {
        println!("throughput: {:.0} runs/s", lat.len() as f64 / wall.as_secs_f64());
        println!(
            "latency: min {}  p50 {}  p90 {}  p99 {}  max {}",
            ms(lat[0]),
            ms(pct(&lat, 0.50)),
            ms(pct(&lat, 0.90)),
            ms(pct(&lat, 0.99)),
            ms(*lat.last().unwrap())
        );
        let p50 = pct(&lat, 0.50).saturating_sub(a.latency);
        println!("overhead over the gateway latency at p50: {}", ms(p50));
    }
    println!("gateway calls: {}", calls.load(Ordering::Relaxed));
    for line in metrics
        .lines()
        .filter(|l| l.starts_with("agenz_runs_rejected_total") || l.starts_with("agenz_runs_ended_total"))
    {
        println!("  {line}");
    }
    if !errors.is_empty() {
        std::process::exit(1);
    }
}
