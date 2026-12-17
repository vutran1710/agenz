//! Building the server from a config: agent discovery, requirement checks, stores.

mod common;

use agenz_server::{ServerConfig, ServerError, build};
use common::*;
use rstest::rstest;
use serde_json::json;

#[tokio::test]
async fn missing_tool_refuses_to_start() {
    let Err(e) = try_harness(&["greet", "needs-tool"], "").await else { panic!("built") };
    let ServerError::Agents(problems) = &e else { panic!("{e}") };
    assert_eq!(problems.len(), 1, "{e}");
    assert!(problems[0].path.ends_with("needs-tool.agenz.yaml"));
    assert!(e.to_string().contains("missing_tool"), "{e}");
}

#[tokio::test]
async fn missing_hook_does_not_refuse() {
    // approve uses the human hook `review_queue`; without a webhook it is deferred.
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &["approve"], &tools, "");
    let src = std::fs::read_to_string(&path).unwrap();
    let src = src[..src.find("hooks:").unwrap()].to_string();
    let cfg = ServerConfig::from_yaml(&src, dir.path(), &|_| None).unwrap();
    let server = build(cfg).await.unwrap();
    let r = send(
        &server.router(),
        request("POST", "/v1/agents/approve/runs", Some(KEY), Some(&json!({"input": {"item": "x"}}))),
    )
    .await;
    assert_eq!(r.json()["status"], "paused");
    assert!(tools.hooks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn duplicate_agent_names_are_an_error() {
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &["greet"], &tools, "");
    std::fs::write(dir.path().join("agents/copy.agenz.yaml"), GREET).unwrap();
    let e = build(ServerConfig::from_file(&path).unwrap()).await.err().unwrap().to_string();
    assert!(e.contains("agent name `greet` is already served from"), "{e}");
}

#[tokio::test]
async fn agent_globs_skip_the_server_config_itself() {
    // Agents next to `server.agenz.yaml`, matched by `*.agenz.yaml`.
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &["greet"], &tools, "");
    std::fs::rename(dir.path().join("agents/greet.agenz.yaml"), dir.path().join("greet.agenz.yaml")).unwrap();
    let src = std::fs::read_to_string(&path).unwrap().replace("agents/*.agenz.yaml", "\"*.agenz.yaml\"");
    std::fs::write(&path, src).unwrap();
    let server = build(ServerConfig::from_file(&path).unwrap()).await.unwrap();
    assert_eq!(server.agents(), vec!["greet".to_string()]);
}

#[rstest]
#[case::no_match("agents: [{ path: nothing/*.yaml }]\n", "matched no agent files")]
#[case::broken_agent("agents: [{ path: broken.agenz.yaml }]\n", "broken.agenz.yaml")]
#[tokio::test]
async fn agent_discovery_errors(#[case] agents: &str, #[case] needle: &str) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("broken.agenz.yaml"), "agenz: 1\nname: broken\nsteps: 3\n").unwrap();
    let cfg = ServerConfig::from_yaml(agents, dir.path(), &|_| None).unwrap();
    let e = build(cfg).await.err().unwrap().to_string();
    assert!(e.contains(needle), "{e}");
}

#[tokio::test]
async fn sqlite_store_survives_a_restart() {
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &["approve"], &tools, "checkpoints: { store: sqlite, path: data/runs.db }\n");
    let id = {
        let server = build(ServerConfig::from_file(&path).unwrap()).await.unwrap();
        let r = send(
            &server.router(),
            request("POST", "/v1/agents/approve/runs", Some(KEY), Some(&json!({"input": {"item": "x"}}))),
        )
        .await;
        r.json()["run_id"].as_str().unwrap().to_string()
    };
    assert!(dir.path().join("data/runs.db").exists());
    let server = build(ServerConfig::from_file(&path).unwrap()).await.unwrap();
    let router = server.router();
    let got = send(&router, request("GET", &format!("/v1/runs/{id}"), Some(KEY), None)).await.json();
    assert_eq!(got["status"], "paused");
    // Events from before the restart are gone, but the state is summarised.
    let ev = send(&router, request("GET", &format!("/v1/runs/{id}/events"), Some(KEY), None)).await.sse();
    assert_eq!(kinds(&ev), ["run_ended"]);
    let r = send(
        &router,
        request(
            "POST",
            &format!("/v1/runs/{id}/resume"),
            Some(KEY),
            Some(&json!({"answers": {"review.on.ask": "Approve"}})),
        ),
    )
    .await;
    assert_eq!(r.json()["output"]["status"], "approved", "{}", r.text());
}

#[test]
fn example_config_parses() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/server.agenz.yaml");
    let src = std::fs::read_to_string(&path).unwrap();
    let env = |k: &str| matches!(k, "AGENZ_API_KEYS" | "ORDERS_AUTH").then(|| format!("{k}-value"));
    let cfg = ServerConfig::from_yaml(&src, path.parent().unwrap(), &env).unwrap();
    assert_eq!(cfg.listen, "0.0.0.0:8080");
    assert_eq!(cfg.agents.len(), 2);
    assert_eq!(cfg.limits.max_concurrent_runs, 256);
    assert_eq!(cfg.auth.unwrap().api_keys.keys[0].key, "AGENZ_API_KEYS-value");
}
