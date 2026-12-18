# Changelog

All notable changes to Agenz. Versions follow [Semantic Versioning](https://semver.org);
the Python package, the npm packages and the Rust crates share one version.

## Unreleased

## 0.1.1

- `command` tools find programs by name when the app passes its own `env`
  (`agent(path, { env: { KEY: ... } })`): a program gets the process's `PATH` when the
  agent's environment has none. Before, `command: [node, ...]` failed with "cannot
  start `node`".

## 0.1.0

The first release of Agenz v1, as specified in
[`docs/spec/agenz-v1.md`](docs/spec/agenz-v1.md).

- **Agent file format v1.** An agent is a `*.agent.yaml` file, or a folder with
  `agent.yaml`. A run takes text (`$input`) plus optional facts from the app
  (`$context`) and returns its last step's result. Steps run in the order written; each
  does one thing (`prompt`, `classify`, `tool`, `ask`, `run` for a handler in the app,
  `return`, or a `match:` that only routes) and keeps its result under its own name, or
  under `save:`. `next:` picks the next step, branches with `next: [a, b]`, and joins
  with `wait:`. Shapes are named under `types:`; state fields under `state:` have
  reducers. `$` expressions and `{{ }}` templates are checked when the file loads.
  People are listed under `ask:` (`http` with a `url` and `requests`-style extras,
  retried; `pause`; answered in code; or a plugin kind written in Python, TypeScript or
  Rust); a file without `ask:` can ask its `user`. Prompts are inline or in a `prompts/`
  folder of `<step>.md` files. Tools come from the app, a command, an HTTP endpoint or
  an MCP server. Checkpoints are in memory by default, or sqlite (`agenz.db` unless a
  path is given). Every validation rule is reported together when a file loads.
- **Rust.** The engine on Tokio, the facade crate `agenz`, and model gateways for
  OpenAI-compatible APIs, Anthropic, OpenRouter and Cloudflare AI Gateway, with retries
  and fallbacks.
- **CLI.** `agenz`, with `init`, `validate`, `graph`, `run`, `resume`, `test`, `schema`,
  `codegen`, `migrate` and `serve`. Tests are `*.test.yaml` files. Mocked tests run on a virtual clock. OpenTelemetry traces are
  exported over OTLP.
- **Server.** `agenz serve`: REST with server-sent events, AG-UI 1.0 and A2A v1.0.
  Also API key and JWT auth, admission control, Prometheus metrics, and tools as HTTP
  calls or MCP servers from configuration.
- **Python.** `pip install agenz`: a PyO3 binding with an asyncio API.
- **Node.js.** `npm install agenz`: a napi-rs binding with a TypeScript API, prebuilt for
  macOS (arm64, x64) and Linux glibc (x64, arm64). Windows is not supported on npm.
- **Several processes on one store.** Resuming a run first claims its checkpoint, so when
  several processes resume the same pause, exactly one does and the others get
  `NotPaused`. Example apps for FastAPI, Next.js and axum show it working, and CI tests
  them.
