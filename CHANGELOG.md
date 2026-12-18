# Changelog

All notable changes to Agenz. Versions follow [Semantic Versioning](https://semver.org);
the Python package, the npm packages and the Rust crates share one version.

## Unreleased

## 0.1.0

The first release of Agenz v1, as specified in
[`docs/spec/agenz-v1.md`](docs/spec/agenz-v1.md).

- **Agent file format v1.** Typed state with reducers and sum types; `$` expressions and
  templates; step kinds `llm`, `classify`, `match`, `tool`, `custom`, `parallel`, `map`
  and `end`; call and return; bounded loops; limits and timeouts; questions for people,
  `ask(...)` for the run's caller and `ask:<name>(...)` for people declared under
  `humans:` (answered in code with `ask(name, fn)`, through a channel, or by pausing the
  run); channels: `http` built in (`url` plus `requests`-style extras, retried) and
  plugins for any other kind, written in Python, TypeScript or Rust; prompts inline or in a `prompts:` directory of
  `<step>.md` files; checkpoints in memory (the default) or sqlite (`agenz.db` unless a
  path is given); and every validation rule, reported together when a file is loaded.
- **Rust.** The engine on Tokio, the facade crate `agenz`, and model gateways for
  OpenAI-compatible APIs, Anthropic, OpenRouter and Cloudflare AI Gateway, with retries
  and fallbacks.
- **CLI.** `agenz`, with `validate`, `graph`, `run`, `resume`, `test`, `schema`,
  `codegen` and `serve`. Mocked tests run on a virtual clock. OpenTelemetry traces are
  exported over OTLP.
- **Server.** `agenz serve`: REST with server-sent events, AG-UI 1.0 and A2A v1.0.
  Also API key and JWT auth, admission control, Prometheus metrics, and tools as HTTP
  calls or MCP servers from configuration.
- **Python.** `pip install agenz`: a PyO3 binding with an asyncio API.
- **Node.js.** `npm install agenz`: a napi-rs binding with a TypeScript API.
  (`agenz` on npm is an unrelated package.)
- **Several processes on one store.** Resuming a run first claims its checkpoint, so when
  several processes resume the same pause, exactly one does and the others get
  `NotPaused`. Example apps for FastAPI, Next.js and axum show it working, and CI tests
  them.
