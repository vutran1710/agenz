# 01 — High-level module architecture

Source of truth: *Agenz v1 specification* (`docs/spec/agenz-v1.md`). This document holds
the crates, their dependency rules, modules and runtime flows. Where the spec is silent or ambiguous, the resolution is recorded in
[05-decisions.md](05-decisions.md).

## 1. Crate map

```
                         ┌──────────────────────── Delivery ────────────────────────┐
                         │  agenz-cli    agenz-server    agenz-py   agenz-node │
                         └───────────────────────────┬──────────────────────────────┘
                                                     │ (facade only)
                         ┌──────────────────────── Facade ──────────────────────────┐
                         │                         agenz                           │
                         └───┬──────────┬──────────────┬───────────┬──────────┬─────┘
             Application     │          │   Adapters   │           │          │
              ┌──────────────▼──┐  ┌────▼─────────┐  ┌─▼────────┐ ┌▼───────┐ ┌▼───────┐
              │ agenz-loader  │  │agenz-engine│  │ gateways │ │ tools  │ │ stores │
              └───────┬─────────┘  └──┬───────┬───┘  └────┬─────┘ └───┬────┘ └───┬────┘
                Core  │               │       │           │           │          │
              ┌───────▼───────────────▼┐  ┌───▼───────────▼───────────▼──────────▼┐
              │      agenz-expr      │  │             agenz-ports              │
              └───────────┬────────────┘  └──────────────────┬────────────────────┘
                Domain    └──────────────┬───────────────────┘
                                ┌────────▼────────┐
                                │  agenz-model  │      agenz-testkit (dev-only: model, ports)
                                └─────────────────┘
```

| Crate | Layer | Responsibility (one reason to change) |
|---|---|---|
| `agenz-model` | Domain | Plain data: ids, durations, value types, reducer laws, `Program`, `Checkpoint`, events, `RunResult`, `AskRequest`, errors, diagnostics, JSON Schema rendering of types |
| `agenz-ports` | Core | Traits the engine calls out through (`LlmAdapter`, `Host`, `CheckpointStore`, `Clock`) and the `Cx` context |
| `agenz-expr` | Core | `$`-expression language (CEL subset: lexer, parser, type checker, evaluator) and minijinja templates |
| `agenz-loader` | Application | YAML text → validated `Program` + compiled expressions; all validation rules; Mermaid graph |
| `agenz-engine` | Application | Execute a `Program` on Tokio: scheduling, reducers, limits, timeouts, retries/fallback, pause/resume, events, tracing spans |
| `agenz-gateways` | Adapters | `LlmAdapter` for `openai_compatible`, `anthropic`, `openrouter`, `cloudflare_ai_gateway` |
| `agenz-tools` | Adapters | `Host`s over HTTP: tools/handlers from configuration, MCP tools, `HttpHumans`, the built-in `http` channel (POST the question, wait, retry) |
| `agenz-stores` | Adapters | `CheckpointStore` for `memory` and `sqlite` |
| `agenz` | Facade | Read files, resolve env, wire loader + engine + adapters, registration check, test runner, public Rust API |
| `agenz-cli` | Delivery | `agenz validate/run/graph/test/resume/schema/codegen/serve` |
| `agenz-server` | Delivery | `agenz serve`: REST + SSE, AG-UI, A2A, auth, admission control (library used by the CLI's `serve`) |
| `agenz-py` | Delivery | PyO3 extension module + thin Python wrapper package |
| `agenz-node` | Delivery | napi-rs addon + thin TypeScript wrapper package |
| `agenz-testkit` | Test support | Fakes for every port: scripted LLM, recording host, fake clock, in-memory store |

### Dependency rules

1. Dependencies point down the layers only. There are no cycles between crates or between
   modules inside a crate.
2. Crates in the same layer never depend on each other: loader and engine are independent,
   and so are gateways and stores.
3. I/O happens only in adapters and delivery. The engine and loader do no network, file or
   database access; the loader receives source text, and the facade reads files.
4. Delivery crates depend only on the facade, never on inner crates.
5. `agenz-testkit` appears only under `[dev-dependencies]`.
6. Each crate has one reason to change. A module that takes on a second responsibility is
   split, and a crate that does is split into two crates.
7. Each crate may use only the third-party crates on its allowlist
   ([03-dependencies.md](03-dependencies.md)). Adding one is a reviewed change.

Inside `agenz-server`, modules are layered the same way: `routes` (HTTP) → `protocols`
(`rest`, `agui`, `a2a`, each a pure mapping from engine events and results to wire
messages) → the facade. Protocol modules never import each other or `routes`.

| CI check | Tool | Fails when |
|---|---|---|
| Crate layers | `layers.toml` + `scripts/check_layers.py` over `cargo metadata` | An internal edge is not allowed, or a third-party crate is not on its allowlist |
| Graph review | cargo-depgraph, rendered to SVG on each PR | Never; reviewers see every change to the graph |
| Module cycles | cargo-modules, per crate | A module cycle exists inside a crate |
| Python wrapper layers | import-linter | Wrapper modules import against the layering |
| TypeScript wrapper layers | dependency-cruiser | Wrapper modules import against the layering |
| Public API stability | cargo-semver-checks on model, ports and facade | A breaking change ships without a major version bump |

The seven rules are enforced by `layers.toml` + `scripts/check_layers.py` in CI. `agenz-server` is a delivery
crate; the CLI binary links it for `agenz serve` — a delivery → delivery edge that
`layers.toml` allows explicitly (see 05-decisions D-17).

## 2. Modules inside each crate

Modules are listed top (may import below) to bottom. No module cycles (`cargo-modules`).

**agenz-model**
`ids` (RunId v7, StepId, AskId, Digest) · `duration` (`500ms`…`7d`) · `json` (canonical JSON,
number helpers) · `types` (`Ty`, `TypeDef`, `TypeTable`, type-checking a JSON value against a
`Ty`) · `reducer` (`FieldType`, laws, `combine`) · `schema` (`Ty` → JSON Schema) ·
`program` (`Program`, `Step`, `Action`, `Next`, `Target`, `Wait`, `OnError`, people and
channels, tools, gateways, models, limits) · `chat` (`ChatRequest`, `ChatResponse`, `Message`,
`Part`, `Caps`, `Usage`) · `ask` (`AskRequest`, `AskKind`, `Choice`, `Pick`, answers) · `event`
(`Event`, `EventEnvelope`) · `result` (`RunStatus`, `RunResult`, `RunMeta`, `StopReason`) ·
`checkpoint` (`Checkpoint`, `Thread`, `Branch`) · `patch` (state writes) · `error`
(`ErrorKind`, `RunError`, `EvalError`, `HostError`, `GatewayError`, `StoreError`) · `diag`
(`Diagnostic`, `DiagCode`, `Level`, `Span`).

**agenz-ports**
`cx` (`Cx`, `TraceContext`, cancellation helpers) · `llm` (`LlmAdapter`, `TokenSink`) ·
`host` (`Host`, `HumanReply`, `Registry`, `StateView`) · `channel` (`HumanChannel`, the
plugin interface for people) · `store` (`CheckpointStore`, `RunSummary`) · `clock`
(`Clock`, `SystemClock`).

**agenz-expr**
`lexer` → `ast` → `parser` (CEL subset with native `$ref` tokens) → `ask` (extracts inline
`ask.<person>(...)` calls from expression text before parsing) → `check` (type checker
against the scope's types) → `eval` (evaluator over `serde_json::Value`, built-in
functions; a missing path is `EvalError::Missing`, D-68) → `time` (RFC 3339 timestamps) →
`template` (minijinja environment, `$` rewrite, filters, undeclared-name check).

**agenz-loader**
`yaml` (saphyr marked tree → `Node` with path + span) → `env` (`$env.X` substitution in
config through an injected lookup) → `types` (type words `text`, `list of T`, `T?`, names
from `types:`; the `types:` and `state:` blocks) → `decls` (gateways, models, people under
`ask:`, tools, limits, checkpoints) → `prompts` (the `prompts:` folder or map) → `steps`
(each step's action, result type, `save:`, asks, values and `next:`) → `graph`
(reachability, cycles, joins, what each branch may write, how runs end) → `diags`
(diagnostics with positions) → `mermaid` → `lib` (`load(source, LoadOptions) ->
Result<Loaded, LoadErrors>`).

**agenz-engine** (semantics: `07-execution.md`)
`state` (writes through each field's reducer) → `scope` (what `$name` resolves to for one
thread's step: state, `$input`, `$context`, `$run`, `$env`) → `llm` (prompt assembly,
tool-use loop, structured output, classification, retries and fallback) → `ask` (building
`AskRequest`s, checking answers) → `step` (one step's action on one thread, as a task,
under the step's timeout) → `flow` (where a thread goes after a step: `next:` targets and
cases) → `driver` (owns the checkpoint and moves the threads: starts branches, waits,
merges, pauses, checkpoints, events) → `lib` (`Engine`, `RunOptions`,
`start`/`resume`/`cancel`/`get`/`wait`).

**agenz (facade)**
`env` (process env lookup) · `files` (read agent files, globbing for the server) ·
`host` (`FnHost` callback table; `ChannelHost`, people reached through a channel plugin;
`CompositeHost`, which sends each ask to `answer_all`, then `answer_first`, then the layer
answering for that person (code, then channels), then `fallback`, else defers) · `files`
(the `prompts:` directory) · `adapters` (gateway resolution: built-ins + `custom` → `Host`) ·
`stores` (`checkpoints` URI parsing: `memory`, `sqlite:///path`, host store) ·
`agent` (`Agent`, `AgentBuilder`, registration check) · `testing` (test-file model,
mocks, matchers, parallel runner) · `codegen` input model re-export.

**agenz-server** (spec-mandated internal layering)
`routes` (axum routers, auth middleware, admission control, SSE plumbing) → `protocols`
(`rest`, `agui`, `a2a` — each a pure mapping from engine events/results to wire
messages; never import each other or `routes`) → facade. Plus `config` (server YAML),
`registry` (served agents), `runs` (run supervisor: tasks, event buffers with replay,
detach/cancel), `metrics`.

**agenz-cli**
`cmd/{validate,run,graph,test,resume,schema,codegen,serve}` · `terminal` (asks answered in the terminal) ·
`mocks` (`--mocks` file → host) · `codegen/{python,typescript}` · `output` (human/JSON).

## 3. Runtime data flow

```
            text ─────────► loader ─────────► Loaded { Arc<Program>, Arc<Compiled>, warnings }
 file path ─► facade(read)                         │
                                                  ▼
 host callbacks (py/ts/rust/config) ──► facade: Agent::build ── registration check
 gateways (built-in + custom)  ───────►        │ wires ports
 checkpoint store ────────────────────►        ▼
                                          engine::Engine
   run(input) ─────────────────────────►  run loop ──► LlmAdapter / Host / CheckpointStore (ports)
   stream(input) ◄────────── events ───┘     │
   resume(run_id, answers)  ───────────►     ▼
   get / wait ─────────────────────────► CheckpointStore ──► RunResult
```

### 3.1 Threads and steps

`07-execution.md` is the full description; in short:

* A run is a set of threads. Thread 0 is the main flow; `next: [a, b]` starts one thread
  per target. A thread moves through named steps, one at a time.
* Before a step runs, its thread waits for the branches whose results the step reads
  (`wait: all` by default, or `first`), and merges what they delivered.
* The step's own asks come first: answered from stored answers, by a handler, a channel
  or a plugin, or the run pauses with every pending ask. Side effects happen only after
  the asks are answered, so running a step again on resume is safe.
* The action runs under `min(step timeout, run deadline)`. Its result is saved under the
  step's name (or `save:`) through the field's reducer, and the thread follows `next:`.
* The run ends when the main thread reaches the end; branches still running past it are
  cancelled after a grace period. The result is the last step's result.
* A checkpoint (`Checkpoint { threads, branches, state, answers, runs }`) is saved at
  every pause and at the end, and after each step for durable stores.

### 3.3 Model calls

`prompt` steps (and ready-made steps) → model name → ordered targets `[primary, fallback...]`. For each
target: up to `retry.attempts + 1` attempts with per-attempt timeout; retry on timeout,
429, 5xx, connection errors; honor `Retry-After` (capped by remaining step time);
exponential or fixed backoff. All within the step deadline. Tool calls requested by the
model go through `Host::call_tool` with contract checks, for up to `max_tool_rounds`.
Usage accumulates into run meta and span attributes.

### 3.4 Resume, get and wait across processes

Every pause and terminal status is persisted. `resume` loads the checkpoint, verifies the
program digest (or `allow_upgrade` compatibility), validates answers against the pending
`AskRequest`s (keyed by step name), then moves the paused threads on; `save` is compare-and-set on
`version`, so two workers cannot resume one run. `get` reads the stored `RunResult`;
`wait` polls the store (500 ms default) or uses `CheckpointStore::watch` when available.

## 4. Concurrency model

* Embedded: the binding owns one multi-threaded Tokio runtime per process; each run is a
  task. Host callbacks are bridged: Python via `pyo3-async-runtimes` (asyncio), Node via
  napi `ThreadsafeFunction` returning promises. Sync callbacks run on the blocking pool.
  The GIL is never held while the core awaits.
* Server: one multi-threaded runtime; each run one task; admission control by a global
  and a per-agent semaphore plus a bounded queue (429 + `Retry-After` when full).
* Blocking I/O (SQLite) runs in `spawn_blocking`. CEL evaluation stays on worker threads
  because it is bounded and fast.
* Worker threads default to the CPU count. Parallel branches are child tasks in a
  `JoinSet`, bounded by a semaphore. Cancellation propagates through `Cx` to gateways and
  tool calls.
* Graceful shutdown on SIGTERM: stop accepting, let running steps finish up to
  `shutdown_grace` (default 30s), checkpoint, exit. v1 is single-node; several replicas
  need a shared store, which arrives with a Postgres store in v2.

## 5. Error and diagnostics model

* Load time: `LoadErrors { diagnostics: Vec<Diagnostic> }` — every failure at once, each
  with `code`, `level`, `message`, YAML `path` (e.g. `steps.route.next.tech`) and `span`
  (line, column, byte offset, length).
* Registration (facade): `RegistrationError { missing_tools, missing_handlers,
  missing_gateways, missing_people, missing_channels, unknown_people }`.
* Run time: a failed run carries `RunError { kind, message, step }`; `kind` is one of
  `eval`, `host`, `gateway`, `timeout`, `limit`, `cancelled`, `invalid_output`,
  `invalid_answer`, `store`, `internal`.

## 6. Repository layout

```
Cargo.toml                 workspace
layers.toml                crate layers + third-party allowlists
crates/agenz-model … agenz-testkit
bindings/python/           maturin project (agenz-py crate + python/agenz package)
bindings/node/             napi-rs project (agenz-node crate + TS wrapper, index.d.ts)
schema/agenz-v1.schema.json   JSON Schema of the agent file format (a copy of
                                crates/agenz/schema/, which the crate embeds)
conformance/agents/        conformance agents
conformance/tests/         *.test.yaml
examples/                  example agents
docs/design/               this design
docs/plan.md               implementation plan
scripts/check_layers.py    layer + allowlist check
.github/workflows/ci.yml
```
