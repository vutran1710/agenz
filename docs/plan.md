# Agenz v1 — detailed implementation plan

Inputs: the v1 spec (Claude Doc), [design/01-architecture](design/01-architecture.md),
[02-core-types](design/02-core-types.md), [03-dependencies](design/03-dependencies.md),
[04-protocols](design/04-protocols.md), [05-decisions](design/05-decisions.md).

The spec's milestones are kept, but ordered so that the shared contracts (model, ports)
land first and the adapters, which depend only on those contracts, are built in parallel
with the loader and engine.

## Phase 0 — Workspace and guard rails

| # | Task | Done when |
|---|---|---|
| 0.1 | Cargo workspace, 14 crates under `crates/` and `bindings/`, shared `[workspace.dependencies]`, `rust-version = 1.85`, edition 2024 | `cargo check --workspace` passes |
| 0.2 | `layers.toml` (layers, allowed internal edges, per-crate third-party allowlists) and `scripts/check_layers.py` over `cargo metadata` | Script passes; a deliberate bad edge makes it fail |
| 0.3 | CI workflow: fmt, clippy `-D warnings`, test, layer check, conformance, bindings | Workflow file present |

## Phase 1 — Contracts (spec M1, part)

| # | Task | Tests |
|---|---|---|
| 1.1 | `agenz-model`: ids, durations, canonical JSON, `Ty`/`TypeTable::conform`/`assignable`, `FieldType` laws and `combine`, JSON Schema rendering, `Program`, chat, ask, events, results, checkpoints, patches, errors, diagnostics | Unit tests per reducer law (identity, commutativity, idempotence by property-style table tests), conform/normalize cases, duration parsing, serde round-trips of every public type |
| 1.2 | `agenz-ports`: `Cx`, `Host`, `LlmAdapter`, `CheckpointStore`, `Clock` | Compiles; object-safe (`Arc<dyn …>`) |
| 1.3 | `agenz-testkit`: `ScriptedLlm` (queued responses / errors, records requests), `RecordingHost` (tool/handler/hook closures), `MemoryStore`-like fake, `FakeClock` | Used by engine tests |
| 1.4 | `schema/agenz-v1.schema.json` (JSON Schema 2020-12 of the file format) | Every conformance agent validates against it |

## Phase 2 — Expressions (spec M2, part)

| # | Task | Tests |
|---|---|---|
| 2.1 | Lexer + Pratt parser for the CEL subset with `$ref` tokens and `??` | Parser golden tests incl. precedence, errors with spans |
| 2.2 | `ask(...)` extraction: positional question/choices, named args | Round-trip tests, AskId assignment |
| 2.3 | Type checker over `TypeEnv`: references, member access, narrowing, operators, macros, functions, `is` | Positive/negative tables (unknown field, mismatch, payload outside case) |
| 2.4 | Evaluator over `serde_json::Value`: errors as `EvalError`, overflow checks, regex cache | cel-spec-derived cases for the subset |
| 2.5 | Templates: `$` rewrite, formatter, filters `json`/`yaml`/`bullet`, undeclared-variable check | Rendering goldens; unknown ref fails |

## Phase 3 — Loader and validator (spec M2)

| # | Task | Tests |
|---|---|---|
| 3.1 | YAML → spanned tree (saphyr marked nodes), YAML paths, duplicate-key detection | |
| 3.2 | Raw document model; unknown keys; `agenz: 1` check; defaults (entry, implicit end, D-10) | |
| 3.3 | Type syntax parser and resolution; recursion check; reducer validation | `UnknownType`, `InvalidReducer`, `ReservedName` |
| 3.4 | `$env` config substitution with `??` defaults via injected lookup | |
| 3.5 | Step parsing for 8 kinds; targets; asks → `AskDecl` | `UnknownStep`, `AskOptionsInvalid`, `MissingHook` |
| 3.6 | Graph analyses: SCCs, reachability, call/return contexts, branch regions | `UnboundedCycle`, `MissingReturn`, `ReturnWithoutCall`, `NestedParallel`, `BranchReachesEnd`, `UnreachableStep` |
| 3.7 | Dataflow: narrowing and map bindings per step | `UnknownField`, `TypeMismatch` |
| 3.8 | Typing of every expression/template/input/output/contract; write compatibility; exhaustiveness; parallel writes | `TypeMismatch`, `NonExhaustiveMatch`, `WildcardHidesVariants`, `NonCommutativeParallel`, `OutputsMismatch` |
| 3.9 | Capabilities via an injected `CapsLookup`; store warning | `MissingCapability`, `UnknownModelCaps`, `PausableWithMemoryStore` |
| 3.10 | Digest; Mermaid graph | Golden Mermaid output |

Acceptance: one negative fixture per validation code, each asserting code, path and line.

## Phase 4 — Sequential engine (spec M3)

| # | Task | Tests (all with testkit fakes, `tokio::time::pause`) |
|---|---|---|
| 4.1 | State store: identities, reducers, typed writes, unset reads | |
| 4.2 | Run loop: cursor, `next`, `end`, implicit end, call/return stack (depth 16) | call/return, depth overflow |
| 4.3 | Steps: `llm` (prompt, tool loop, structured output), `classify` (confidence, low-confidence route), `match`, `tool` (contract checks), `custom` (patch), `end` | one test per kind |
| 4.4 | Loops and limits: visits, `loop.on_limit`, `max_steps` + `on_limit`, step/run/wall timeouts, `on_timeout`, `stopped_by`, partial outputs | each stop reason |
| 4.5 | Retry/fallback/Retry-After within step deadline; usage accumulation | scripted 429/5xx/timeouts |
| 4.6 | Events and tracing spans; mocks for `llm`/`classify` | event order snapshot |
| 4.7 | Cancellation with 5 s grace | |

## Phase 5 — Adapters (spec M4, M5 part) — parallel with phases 2–4

| # | Task | Tests |
|---|---|---|
| 5.1 | `agenz-gateways`: wire mapping for OpenAI Chat Completions and Anthropic Messages (request, response, tool calls, structured output, streaming, usage, errors → `GatewayError` with Retry-After); presets `openrouter`, `cloudflare_ai_gateway`; caps tables | Local mock HTTP server tests (axum in dev-deps) for each adapter incl. SSE |
| 5.2 | `agenz-stores`: `memory` and `sqlite` (WAL, CAS, purge, list) | Conflict test with two writers; cross-connection resume |
| 5.3 | `agenz-tools`: config model; HTTP tools/handlers; MCP tools (rmcp); `defer` and `webhook` hooks | Mock HTTP server; MCP against an rmcp test server |

## Phase 6 — Human input and persistence (spec M5)

| # | Task | Tests |
|---|---|---|
| 6.1 | Ask phase, `AskRequest` (choices, forms, answer schema, deadline), hooks, `Defer` | |
| 6.2 | `resume` with answer validation, `cancel`, digest checks, `allow_upgrade` compatibility | |
| 6.3 | Ask timeouts and `default` | |

## Phase 7 — Concurrency (spec M6)

| # | Task | Tests |
|---|---|---|
| 7.1 | Fork cursor; branches as JoinSet child tasks; semaphore | |
| 7.2 | Snapshots + buffered writes + ordered merge; runtime non-commutative guard for `custom` | |
| 7.3 | Joins `all`/`first`/`at_least`; `fail_fast`/`collect`; group timeout | |
| 7.4 | Per-branch pause and resume; map result ordering; empty list | |

## Phase 8 — Facade and CLI

| # | Task |
|---|---|
| 8.1 | Facade: file reading, env, `AgentBuilder`, checkpoints URI, built-in hooks, custom-adapter bridge, registration check, `Agent` API (`run`, `stream`, `resume`, `cancel`, `get`, `wait`), retention purge |
| 8.2 | Test runner: test-file model, mocks, matchers (`exact`, `contains`, `matches`, `size`, `any`), `visited`/`not_visited`/`visits`/`state`, parallel execution, `live: true` |
| 8.3 | CLI: `validate` (+`--json`), `run` (+`--mocks`, `cli` hook), `graph`, `test`, `resume`, `schema`, `codegen --lang py|ts`, `serve` |

## Phase 9 — Conformance suite (spec M1) — written in parallel from phase 1

30+ agents in `conformance/agents/` with tests in `conformance/tests/` covering every step
type, reducer, limit, validation code and event; negative fixtures in
`conformance/invalid/` with expected diagnostics. `agenz test conformance/` must pass.

## Phase 10 — Bindings (spec M7)

| # | Task |
|---|---|
| 10.1 | Python: PyO3 module (`Agent` class, host bridge with asyncio, sync callbacks on blocking pool, cancellation → task cancel, `Defer`, `run_sync`, `agent_swarm` NotImplemented); wrapper package with decorators; type stubs; pytest suite incl. conformance runner |
| 10.2 | TypeScript: napi-rs addon (ThreadsafeFunction host bridge, AbortSignal mapping), TS wrapper with `agent()`, `Defer`, async iterator `stream`; `index.d.ts`; vitest suite incl. conformance runner |
| 10.3 | OpenTelemetry export wiring in CLI/server/bindings |

## Phase 11 — Server (spec M8)

| # | Task |
|---|---|
| 11.1 | Server config, agent registry (globs), `requires` check against configured tools |
| 11.2 | Run supervisor: tasks, per-run event ring buffer with sequence ids, 10-minute retention after end, detach/cancel on disconnect |
| 11.3 | REST routes + SSE + `Last-Event-ID`; long-poll `wait`; RFC 9457 errors; OpenAPI 3.1 document |
| 11.4 | AG-UI mapping (pure) + route |
| 11.5 | A2A v1.0 mapping (pure) + JSON-RPC route + Agent Cards |
| 11.6 | Auth (API keys scoped to agents, JWT via JWKS), body limits, admission control (429 + Retry-After), metrics, health, graceful shutdown |
| 11.7 | Load test script: 256 concurrent runs against a mock gateway |

## Order of execution and ownership

```
Phase 0,1 ─► 2 ─► 3 ─► 4 ─► 6 ─► 7 ─► 8 ───────────► integration
     │                                  │
     ├─► 5.1 gateways ──────────────────┤
     ├─► 5.2 stores, 5.3 tools ─────────┤
     ├─► 9 conformance suite ───────────┤
     │                                  └─► 10 bindings, 11 server ─► integration
```

The core path (contracts, expressions, loader, engine, facade, CLI) is written by one
author for consistency. Adapters, the conformance suite, the server and the bindings are
built in parallel against the published contracts and the facade API.

## Definition of done for v1

* `cargo test --workspace`, clippy, fmt and the layer check pass.
* `agenz test conformance/` passes 100%; the Python and TypeScript bindings run the same
  suite and pass.
* `agenz serve` passes its integration tests for REST, SSE replay, AG-UI and A2A.

## The spec's milestones (M1–M8, moved from the spec)

1. Spec and suite: JSON Schema, the reference file, 30+ conformance agents with tests, `agenz schema`, `agenz init`.
2. Loader and validator: YAML 1.2 with duplicate-key errors, the step graph, type words, prompt resolution, CEL, patterns, every validation rule, `validate`, `graph`.
3. Sequential engine: `prompt`, `tool`, `classify`, `run`, `return`, matching, cycles, limits, reducers, `memory`, `agenz test`.
4. Gateways: `openrouter`, `anthropic`, `openai`, `cloudflare`; retry, fallback, streaming, usage.
5. Tools and people: `command`, `http`, `mcp`, `confirm`, asks over `http`, `pause`, `cli`; pause and resume; `sqlite`; digests.
6. Concurrency: parallel branches, consumer-side `wait`, ordered merge, one level of nesting, per-branch pause.
7. Bindings and tracing: Python, TypeScript, callbacks, cancellation, OpenTelemetry, `get`, `wait`, `codegen`.
8. Server: REST + SSE, AG-UI, A2A, `provide:`, auth, admission control, shutdown, OpenAPI, a load test at 256 runs.

## Open questions (moved from the spec)

1. ~~Final product name~~: settled, Agenz.
2. Whether checkpoints after every step stay always-on for `sqlite`, or become
   configurable for throughput.
3. Exact Cloudflare AI Gateway and OpenRouter config fields, confirmed against current docs.
4. Whether `classify` should also accept non-model classifiers (embeddings, rules) in v1
   or later.
