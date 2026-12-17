# 03 — Third-party libraries

Versions are the latest on crates.io / npm / PyPI on 2026-12-17. Every crate's row is its
allowlist in `layers.toml`; `scripts/check_layers.py` fails CI on anything else.

## Workspace baseline

The spec allows `serde` in `agenz-model` and nothing in the facade. In practice every
crate that handles values must name `serde_json::Value` and derive `Serialize`, so the
following are the **baseline**, allowed in every crate (D-16 in 05-decisions):

| Crate | Version | Why |
|---|---|---|
| `serde` (+derive) | 1 | Plain-data (de)serialization |
| `serde_json` | 1 | The one runtime value type |
| `thiserror` | 2 | Error enums |
| `indexmap` (+serde) | 2 | Ordered maps: steps, fields, cases keep file order |

## Per crate

| Crate | Allowed third-party (beyond baseline) | Notes |
|---|---|---|
| `agenz-model` | `uuid` 1 (v7, serde), `sha2` 0.10 | Digest lives with `Program` |
| `agenz-ports` | `async-trait` 0.1, `futures` 0.3, `tokio-util` 0.7 | `CancellationToken`, `BoxStream` |
| `agenz-expr` | `minijinja` 3, `regex` 1 | CEL is implemented in-house (see below) |
| `agenz-loader` | `saphyr` 0.4 | YAML 1.2 with source markers |
| `agenz-engine` | `tokio` 1, `futures`, `tokio-util`, `async-trait`, `tracing` 0.1, `rand` 0.9 | `rand` for backoff jitter |
| `agenz-gateways` | `reqwest` 0.13 (rustls, json, stream), `eventsource-stream` 0.2, `futures`, `async-trait`, `tokio`, `tracing` | |
| `agenz-tools` | `reqwest`, `rmcp` 3 (client, streamable-http client), `futures`, `async-trait`, `tokio`, `tracing` | |
| `agenz-stores` | `rusqlite` 0.44 (bundled), `tokio`, `async-trait`, `futures` | |
| `agenz` (facade) | `tokio`, `futures`, `tokio-util`, `async-trait`, `glob` 0.3, `regex`, `tracing` | Facade re-exports what delivery needs, so delivery crates never name inner crates |
| `agenz-cli` | `clap` 4, `tokio`, `tracing-subscriber` 0.3, `opentelemetry` 0.33, `opentelemetry_sdk`, `opentelemetry-otlp`, `tracing-opentelemetry` 0.34 | OTel export behind `--features otel` (default on) |
| `agenz-server` | `axum` 0.8, `tower` 0.5, `tower-http` 0.7, `tokio`, `tokio-stream`, `futures`, `jsonwebtoken` 12, `reqwest` (JWKS), `tracing`, `async-stream` | Prometheus text rendered in-house |
| `agenz-py` | `pyo3` 0.30 (abi3-py310), `pyo3-async-runtimes` 0.30 (tokio-runtime), `tokio`, `futures`, `pythonize` | Built with `maturin` |
| `agenz-node` | `napi` 3 (async, serde-json, tokio_rt), `napi-derive` 3, `napi-build` 2, `tokio`, `futures` | Built with `@napi-rs/cli` 3 |
| `agenz-testkit` | `tokio`, `async-trait`, `futures`, `tokio-util` | dev-only |

## Notable choices and rejected options

**CEL: in-house subset, not `cel` 0.16 / `cel-interpreter` 0.10.** The spec requires that
expressions are type-checked at load against the agent's `TypeEnv` (declared records,
sum types, reducer value types, narrowing of sum payloads inside match cases). Neither Rust
CEL crate has a checker; both only parse and interpret dynamically, and `cel` pulls an
ANTLR runtime. The subset we need (literals, `$` references, member/index access, unary,
arithmetic, comparison, `in`, `&&`/`||`/`!`, ternary, list/map literals, macros `has`,
`all`, `exists`, `exists_one`, `map`, `filter`, functions `size`, `contains`,
`startsWith`, `endsWith`, `matches`, `int`, `double`, `string`, `duration`, `timestamp`,
plus Agenz's `is(v, "Variant")` and `??`) is ~2k lines with the checker, and lets the
lexer read `$name` natively instead of the spec's rewrite step. Semantics follow cel-spec;
divergences are listed in 05-decisions (D-6).

**YAML: `saphyr` 0.4**, the maintained YAML 1.2 successor of `yaml-rust`/`yaml-rust2`. Its
`MarkedYamlOwned` nodes carry spans, which every diagnostic needs. `serde_yaml` is
deprecated; `serde-saphyr` loses spans for hand-written validation.

**Templates: `minijinja` 3** as the spec says. `$name` is rewritten to `__name`; a custom
formatter renders non-strings as compact JSON; filters `json`, `yaml`, `bullet` are
registered; `undeclared_variables` drives the unknown-reference check.

**HTTP: `reqwest` 0.13 with rustls** (no OpenSSL on any platform, which keeps wheels and
npm binaries portable). SSE parsing via `eventsource-stream`.

**SQLite: `rusqlite` bundled**, WAL mode, calls in `spawn_blocking`. `sqlx` rejected:
compile-time query checking needs a database at build and brings a large async stack for
one table.

**MCP: `rmcp` 3** (official Rust SDK), client + Streamable HTTP transport only.

**Server: `axum` 0.8 + `tower-http`** (limits, tracing, CORS, compression off for SSE).
JWT via `jsonwebtoken` with JWKS fetched from the issuer's OIDC discovery document.

**Bindings:** PyO3 0.30 with `pyo3-async-runtimes` (asyncio ↔ Tokio), abi3 wheels for
CPython ≥ 3.10 built by `maturin`; napi-rs 3 with `ThreadsafeFunction` for host callbacks
returning promises, Node ≥ 18 (N-API 8).

**Tracing:** `tracing` spans in the engine (no OTel types in core crates); delivery crates
install `tracing-opentelemetry` with an OTLP exporter when `OTEL_EXPORTER_OTLP_ENDPOINT` is
set.

## Tooling (not linked)

`maturin` ≥ 1.9, `@napi-rs/cli` 3, `cargo-semver-checks`, `cargo-modules`, `cargo-depgraph`,
`import-linter` (Python wrapper), `dependency-cruiser` (TS wrapper), `pytest` +
`pytest-asyncio`, `vitest`.
