# Agenz

Agenz runs agents written as YAML inside your application. Each agent file declares:
- typed state with reducers;
- steps (`llm`, `classify`, `match`, `tool`, `custom`, `parallel`, `map`, `end`);
- bounded loops, limits and timeouts;
- questions for people: `ask(...)` asks whoever started the run, `ask:admin(...)` asks
  someone declared under `humans:`, reached through a channel (`http: <url>` built in;
  Slack and the like as plugins in Python, TypeScript or Rust), by your code (`ask("admin", fn)`), or by pausing the run;
- prompts inline, or as `<step>.md` files in a `prompts:` directory.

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

Website and docs: <https://vutran1710.github.io/agenz/>

```bash
pip install agenz             # Python 3.10+
npm install agenz       # Node.js 18+ (`agenz` on npm is an unrelated package)
cargo add agenz --git https://github.com/vutran1710/agenz
```

- Specification: [`docs/spec/agenz-v1.md`](docs/spec/agenz-v1.md)
- Design: [`docs/design/`](docs/design) — architecture, core types, dependencies,
  protocols, decisions (D-1…), test format
- Plan: [`docs/plan.md`](docs/plan.md)

## Command line

```bash
cargo install agenz-cli --git https://github.com/vutran1710/agenz   # installs `agenz`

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
use agenz::{Agent, HumanReply};
use serde_json::json;

let support = Agent::from_file("support.agenz.yaml")      // runs kept in memory by default
    .tool("lookup_invoice", |input, _cx| async move { Ok(json!({"amount": 40, "status": "paid"})) })
    // Optional: answer `ask:moderator(...)` here. Without it the run pauses on that ask.
    .ask("moderator", |req, _cx| async move { Ok(HumanReply::Answer(json!("Approve"))) })
    .build()?;                                     // fails listing every missing tool/handler

let result = support.run(json!({"message": "refund order 123", "customer_id": "c1"})).await?;
// result.status: completed | paused | failed | stopped; result.output / pending / error / meta
let next = support.resume(result.run_id, answers).await?;
```

Python (`bindings/python`, PyO3 + maturin) and TypeScript (`bindings/node`, napi-rs) expose
the same operations: load, register, run, stream, resume, cancel, get and wait.

## In a web app

Runs are kept in memory by default, which is enough for one process. With the sqlite
checkpoint store (`checkpoints: { store: sqlite }` in the file, or `checkpoints="sqlite"`
from the host; both mean `agenz.db`, created if missing), any number of processes share
runs: one starts a run,
another resumes it, and when two try to resume the same pause exactly one does. Each of
these apps runs the same agent, and CI runs its smoke test:

- [`examples/web/fastapi`](examples/web/fastapi): FastAPI with several uvicorn workers and
  runs started in separate processes
- [`examples/web/nextjs`](examples/web/nextjs): Next.js route handlers, with the agent in a
  worker process next to the server
- [`examples/web/axum`](examples/web/axum): axum, with several server processes on one
  database

## Repository layout

```
crates/
  agenz-model     domain: ids, types + reducer laws, Program, events, errors
  agenz-ports     traits the engine calls out through (LlmAdapter, Host, CheckpointStore, Clock) + Cx
  agenz-expr      `$` expressions (typed CEL subset) and templates (minijinja)
  agenz-loader    YAML -> validated Program, all validation rules, Mermaid
  agenz-engine    execution on Tokio: steps, call/return, loops, limits, asks, forks, checkpoints
  agenz-gateways  OpenAI-compatible, Anthropic, OpenRouter, Cloudflare AI Gateway adapters
  agenz-tools     Host from configuration (HTTP, MCP) for server mode; asks over `http` channels
  agenz-stores    memory and sqlite checkpoint stores
  agenz           facade: AgentBuilder/Agent, host composition, test runner
  agenz-cli       the `agenz` command
  agenz-server    HTTP server: REST + SSE, AG-UI, A2A, auth, admission control
  agenz-testkit   fakes for every port (dev-only)
bindings/python     PyO3 binding + `agenz` Python package
bindings/node       napi-rs binding + `agenz` npm package
conformance/        agents, test files and invalid fixtures every binding must pass
examples/           an agent with tests and mocks; web apps for FastAPI, Next.js and axum
schema/             JSON Schema of the agent file format (a copy of crates/agenz/schema)
site/               the website: landing page (its demo replays a run recorded by
                    record_demo.py), and build.py renders the docs from this repo
scripts/            layer check, set_version.py, release smoke tests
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
`bindings/node/README.md`. Publishing to PyPI and npm is described in
[`docs/releasing.md`](docs/releasing.md); changes are listed in [`CHANGELOG.md`](CHANGELOG.md).
