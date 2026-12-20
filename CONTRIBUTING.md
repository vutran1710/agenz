# Contributing to Agenz

## Repository layout

```
crates/
  agenz-model     domain: ids, types + reducer laws, Program, events, errors
  agenz-ports     traits the engine calls out through (LlmAdapter, Host, CheckpointStore, Clock) + Cx
  agenz-expr      `$` expressions (typed CEL subset) and templates (minijinja)
  agenz-loader    YAML -> validated Program, all validation rules, Mermaid
  agenz-engine    execution on Tokio: steps, cycles, limits, asks, parallel branches, checkpoints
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

Run the conformance suite and the example tests through the CLI:

```bash
cargo build -p agenz-cli
target/debug/agenz test conformance/ examples/
```

The bindings build and test as described in
[`bindings/python/DEVELOPMENT.md`](bindings/python/DEVELOPMENT.md) and
[`bindings/node/DEVELOPMENT.md`](bindings/node/DEVELOPMENT.md).

## Pull requests

- Keep a change to one concern, with tests: table-driven where several inputs share one
  check, and a conformance fixture when the change is about the agent file.
- A change to the agent file language updates [the spec](docs/spec/agenz-v1.md), the JSON
  Schema (`crates/agenz/schema/`, copied to `schema/`) and [`CHANGELOG.md`](CHANGELOG.md).
- CI runs fmt, clippy, the Rust, Python and Node tests, the conformance suite and the
  layer check; all must pass.

Releases are described in [`docs/releasing.md`](docs/releasing.md).

