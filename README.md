# Agenz

Agenz runs agents written as YAML inside your application. Each agent file declares:
- typed state with reducers;
- steps (`llm`, `classify`, `match`, `tool`, `custom`, `parallel`, `map`, `end`);
- bounded loops, limits and timeouts;
- human input through `ask(...)`.

A Rust core loads and validates the file, then executes it on Tokio. Python and
TypeScript bindings, a CLI and an HTTP server (REST + SSE, AG-UI, A2A v1.0) sit on top of
the same engine, so an agent behaves the same embedded or served.

```yaml
agenz: 1
name: hello
models:
  default: { gateway: openrouter, model: anthropic/claude-haiku-5-5 }
steps:
  greet:
    type: llm
    prompt: "Say hi to {{ $input.name }}"
```

- Specification: [`docs/spec/agenz-v1.md`](docs/spec/agenz-v1.md)
- Design: [`docs/design/`](docs/design) — architecture, core types, dependencies,
  protocols, decisions (D-1…), test format
- Plan: [`docs/plan.md`](docs/plan.md)

## Command line

```bash
cargo install --path crates/agenz-cli     # installs `agenz`

agenz validate agent.agenz.yaml          # every validation rule; --json for tools
agenz graph agent.agenz.yaml             # Mermaid flowchart
agenz test conformance/ examples/          # test files + invalid fixtures, in parallel
agenz run agent.agenz.yaml -i name=Ada --mocks mocks.yaml
agenz resume <run_id> --agent agent.agenz.yaml --answer 'decide.on.ask="Approve"'
agenz codegen agent.agenz.yaml --lang py|ts   # Pydantic models / TS types + typed wrapper
agenz schema                               # JSON Schema for editor support
agenz serve --config server.agenz.yaml   # REST + SSE, AG-UI, A2A
```

Set `AGENZ_LOG=debug` for logs. When `OTEL_EXPORTER_OTLP_ENDPOINT` is set, spans for runs,
steps, model attempts and host callbacks are exported over OTLP/HTTP.

See [`examples/support`](examples/support) for an agent with tools, a critique loop and a
human decision, plus its tests and mocks.

## Embedding (Rust)

```rust
use agenz::{Agent, Checkpoints, HumanReply};
use serde_json::json;

let support = Agent::from_file("support.agenz.yaml")
    .checkpoints(Checkpoints::Uri("sqlite:///var/lib/app/runs.db".into()))
    .tool("lookup_invoice", |input, _cx| async move { Ok(json!({"amount": 40, "status": "paid"})) })
    .hook("review_queue", |req, _cx| async move { /* enqueue req */ Ok(HumanReply::Defer) })
    .build()?;                                     // fails listing every missing tool/handler/hook

let result = support.run(json!({"message": "refund order 123", "customer_id": "c1"})).await?;
// result.status: completed | paused | failed | stopped; result.output / pending / error / meta
let next = support.resume(result.run_id, answers).await?;
```

Python (`bindings/python`, PyO3 + maturin) and TypeScript (`bindings/node`, napi-rs) expose
the same operations: load, register, run, stream, resume, cancel, get and wait.

## Repository layout

```
crates/
  agenz-model     domain: ids, types + reducer laws, Program, events, errors
  agenz-ports     traits the engine calls out through (LlmAdapter, Host, CheckpointStore, Clock) + Cx
  agenz-expr      `$` expressions (typed CEL subset) and templates (minijinja)
  agenz-loader    YAML -> validated Program, all validation rules, Mermaid
  agenz-engine    execution on Tokio: steps, call/return, loops, limits, asks, forks, checkpoints
  agenz-gateways  OpenAI-compatible, Anthropic, OpenRouter, Cloudflare AI Gateway adapters
  agenz-tools     Host from configuration (HTTP, MCP, defer, webhook) for server mode
  agenz-stores    memory and sqlite checkpoint stores
  agenz           facade: AgentBuilder/Agent, host composition, test runner
  agenz-cli       the `agenz` command
  agenz-server    HTTP server: REST + SSE, AG-UI, A2A, auth, admission control
  agenz-testkit   fakes for every port (dev-only)
bindings/python     PyO3 binding + `agenz` Python package
bindings/node       napi-rs binding + `agenz` npm package
conformance/        agents, test files and invalid fixtures every binding must pass
schema/             JSON Schema of the agent file format
layers.toml         crate layers and dependency allowlists (scripts/check_layers.py)
```

Dependencies point down the layers only, delivery crates use only the facade, and each crate
may use only its allowlisted third-party crates. CI checks all of this
(`python3 scripts/check_layers.py`).

## Development

```bash
cargo test                               # core crates, conformance suite included
cargo clippy --workspace --all-targets --exclude agenz-py --exclude agenz-node
python3 scripts/check_layers.py
```

Binding builds and tests are described in `bindings/python/README.md` and
`bindings/node/README.md`.
