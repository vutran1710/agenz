//! Building the server from a config: agent discovery, what `provide:` must supply,
//! `allow_commands`, channel kinds, stores.

mod common;

use agenz_server::{ServerConfig, ServerError, build};
use common::*;
use rstest::rstest;
use serde_json::json;

/// Build a server from agent sources written next to a harness config.
async fn build_with(agents: &[(&str, &str)], extra: &str) -> Result<agenz_server::Server, ServerError> {
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &[], &tools, extra);
    for (name, src) in agents {
        write_agent(&dir, name, src, &tools);
    }
    build(ServerConfig::from_file(&path)?).await
}

#[tokio::test]
async fn missing_tool_refuses_to_start() {
    let Err(e) = try_harness(&["greet", "needs-tool"], "").await else { panic!("built") };
    let ServerError::Agents(problems) = &e else { panic!("{e}") };
    assert_eq!(problems.len(), 1, "{e}");
    assert!(problems[0].path.ends_with("needs-tool.agent.yaml"));
    assert!(e.to_string().contains("missing_tool"), "{e}");
}

const COMMAND_TOOL: &str = "name: cmd\ntools:\n  word_count:\n    command: [wc, -w]\nsteps:\n  count:\n    tool: word_count\n    with: { text: $input }\n";
const MCP_COMMAND_TOOL: &str = "name: mcp-cmd\ntools:\n  search:\n    mcp: { command: [my-mcp-server], tool: search }\nsteps:\n  s:\n    tool: search\n    with: { q: $input }\n";
const NEEDS_HANDLER: &str = "name: needs-handler\nsteps:\n  log:\n    run: log_it\n    with: { text: $input }\n";
const PLUGIN_PERSON: &str = "name: slack-ask\nask:\n  ops:\n    slack: { channel: \"#ops\" }\nsteps:\n  ok:\n    ask: ops\n    question: Ship it?\n    choices: yes/no\n";
const CUSTOM_GATEWAY: &str = "name: own-model\ngateways:\n  internal:\n    type: custom\nmodels:\n  own: { use: mine, via: internal }\nsteps:\n  answer:\n    prompt: \"{{ $input }}\"\n";

/// What an agent needs that `agenz serve` cannot give it fails startup, naming it.
#[rstest]
#[case::command_tool(COMMAND_TOOL, "", &["commands are not allowed here", "allow_commands", "word_count"])]
#[case::mcp_command(MCP_COMMAND_TOOL, "", &["allow_commands", "search"])]
#[case::missing_handler(NEEDS_HANDLER, "", &["handlers", "provide.handlers", "log_it"])]
#[case::plugin_channel(PLUGIN_PERSON, "", &["channel plugins", "ops (slack)"])]
#[case::plugin_channel_even_if_provided(PLUGIN_PERSON, "provide:\n  people:\n    ops: pause\n", &["ops (slack)"])]
#[case::custom_gateway(CUSTOM_GATEWAY, "", &["gateways", "internal"])]
#[tokio::test]
async fn refused_agents(#[case] src: &str, #[case] extra: &str, #[case] needles: &[&str]) {
    let Err(e) = build_with(&[("agent", src)], extra).await else { panic!("built") };
    let msg = e.to_string();
    for n in needles {
        assert!(msg.contains(n), "`{n}` not in: {msg}");
    }
}

/// `allow_commands: true` lets an agent run local programs.
#[tokio::test]
async fn allow_commands_serves_a_command_tool() {
    let server = build_with(&[("cmd", COMMAND_TOOL)], "allow_commands: true\n").await.unwrap();
    assert_eq!(server.agents(), ["cmd"]);
}

/// `provide.handlers` maps a handler to an HTTP endpoint, posted `{input, state,
/// context, run_id}`; its response body is the step's result.
#[tokio::test]
async fn provided_handler_over_http() {
    let tools = Tools::start().await;
    let extra =
        format!("provide:\n  handlers:\n    find_order: {{ http: {{ url: \"{}\" }} }}\n", tools.url("/handler"));
    let h = harness_with(tools, &["lookup"], &extra).await;
    let r = h.post("/v1/agents/lookup/runs", json!({"input": "o1", "context": {"tenant": "t1"}})).await.json();
    assert_eq!(r["status"], "completed", "{r}");
    let got = &r["output"]["got"];
    assert_eq!(got["input"], json!({"order": "o1"}));
    assert_eq!(got["context"], json!({"tenant": "t1"}));
    assert_eq!(got["run_id"], r["run_id"]);
}

#[tokio::test]
async fn duplicate_agent_names_are_an_error() {
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &["greet"], &tools, "");
    std::fs::write(dir.path().join("agents/copy.agent.yaml"), GREET).unwrap();
    let e = build(ServerConfig::from_file(&path).unwrap()).await.err().unwrap().to_string();
    assert!(e.contains("agent name `greet` is already served from"), "{e}");
}

/// `agents:` globs: a folder serves its `agent.yaml`; a wildcard matches only agent
/// files (`agent.yaml`, `*.agent.yaml`), never the server config itself.
#[rstest]
#[case::folders("[\"agents/*\"]", &["greet", "ship"])]
#[case::agent_files("[\"**/*.agent.yaml\"]", &["approve"])]
#[case::everything_yaml("[\"**/*.yaml\"]", &["approve", "greet", "ship"])]
#[case::literal_file("[agents/greet/agent.yaml, solo.agent.yaml]", &["approve", "greet"])]
#[tokio::test]
async fn agent_globs(#[case] globs: &str, #[case] want: &[&str]) {
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    for (folder, name) in [("greet", "greet"), ("ship", "ship")] {
        let d = dir.path().join("agents").join(folder);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("agent.yaml"), agent_src(name)).unwrap();
        std::fs::write(d.join("notes.yaml"), "not: an agent\n").unwrap();
    }
    std::fs::write(dir.path().join("solo.agent.yaml"), APPROVE).unwrap();
    let cfg = format!(
        "listen: 127.0.0.1:0\nagents: {globs}\nauth: {{ api_keys: [{KEY}] }}\nprovide:\n  tools:\n    ship_order: {{ http: {{ url: \"{}\" }} }}\n",
        tools.url("/ship")
    );
    let path = dir.path().join("server.agent.yaml");
    std::fs::write(&path, cfg).unwrap();
    let server = build(ServerConfig::from_file(&path).unwrap()).await.unwrap();
    let mut got = server.agents();
    got.sort();
    assert_eq!(got, want);
}

#[rstest]
#[case::no_match("agents: [\"nothing/*.yaml\"]\n", "matched no agent files")]
#[case::broken_agent("agents: [broken.agent.yaml]\n", "broken.agent.yaml")]
#[case::old_entry_form("agents: [{ path: \"*.agent.yaml\" }]\n", "string or a list of strings")]
#[case::old_tools_key("agents: [\"*.agent.yaml\"]\ntools: {}\n", "provide.tools")]
#[tokio::test]
async fn config_and_discovery_errors(#[case] cfg: &str, #[case] needle: &str) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("broken.agent.yaml"), "name: broken\nsteps: 3\n").unwrap();
    let e = match ServerConfig::from_yaml(cfg, dir.path(), &|_| None) {
        Ok(cfg) => build(cfg).await.err().unwrap().to_string(),
        Err(e) => e.to_string(),
    };
    assert!(e.contains(needle), "{e}");
}

#[rstest]
#[case::path_given("checkpoints: { store: sqlite, path: data/runs.db }\n", "data/runs.db")]
#[case::no_path_uses_agenz_db("checkpoints: sqlite\n", "agenz.db")]
#[tokio::test]
async fn sqlite_store_survives_a_restart(#[case] checkpoints: &str, #[case] file: &str) {
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &["approve"], &tools, checkpoints);
    let id = {
        let server = build(ServerConfig::from_file(&path).unwrap()).await.unwrap();
        let r =
            send(&server.router(), request("POST", "/v1/agents/approve/runs", Some(KEY), Some(&json!({"input": "x"}))))
                .await;
        r.json()["run_id"].as_str().unwrap().to_string()
    };
    assert!(dir.path().join(file).exists(), "{file}");
    let server = build(ServerConfig::from_file(&path).unwrap()).await.unwrap();
    let router = server.router();
    let got = send(&router, request("GET", &format!("/v1/runs/{id}"), Some(KEY), None)).await.json();
    assert_eq!(got["status"], "paused");
    // Events from before the restart are gone, but the state is summarised.
    let ev = send(&router, request("GET", &format!("/v1/runs/{id}/events"), Some(KEY), None)).await.sse();
    assert_eq!(kinds(&ev), ["run_ended"]);
    let r = send(
        &router,
        request("POST", &format!("/v1/runs/{id}/resume"), Some(KEY), Some(&json!({"answers": {"review": "approve"}}))),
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
    assert!(cfg.provide.tools.contains_key("create_ticket"));
    assert_eq!(cfg.context_from_token, ["sub"]);
}
