# 01 — High-level module architecture

Source of truth: *Agenz v1 specification* (Claude Doc, rev 24). This document turns the
spec's "Architecture and dependency rules" section into concrete crates, modules and
runtime flows. Where the spec is silent or ambiguous, the resolution is recorded in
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

Dependency rules are the spec's seven rules, enforced by `layers.toml` +
`scripts/check_layers.py` (over `cargo metadata`) in CI. `agenz-server` is a delivery
crate; the CLI binary links it for `agenz serve` — a delivery → delivery edge that
`layers.toml` allows explicitly (see 05-decisions D-17).

## 2. Modules inside each crate

Modules are listed top (may import below) to bottom. No module cycles (`cargo-modules`).

**agenz-model**
`ids` (RunId v7, StepId, AskId, Digest) · `duration` (`500ms`…`7d`) · `json` (canonical JSON,
number helpers) · `types` (`Ty`, `TypeDef`, `TypeTable`, type-checking a JSON value against a
`Ty`) · `reducer` (`FieldType`, laws, `combine`) · `schema` (`Ty` → JSON Schema) ·
`program` (`Program`, `Step`, `StepKind`, `Target`, `ValueExpr`, limits, gateways, models,
tool contracts, ask declarations) · `chat` (`ChatRequest`, `ChatResponse`, `Message`, `Part`,
`Caps`, `Usage`) · `ask` (`AskRequest`, `Choice`, `SelectMode`, answers) · `event`
(`Event`, `EventEnvelope`) · `result` (`RunStatus`, `RunResult`, `RunMeta`, `StopReason`) ·
`checkpoint` (`Checkpoint`, `Cursor`, `ForkState`, `BranchState`) · `patch` (`StatePatch`,
`Write`) · `error` (`ErrorKind`, `RunError`, `EvalError`, `HostError`, `GatewayError`,
`StoreError`) · `diag` (`Diagnostic`, `DiagCode`, `Level`, `Span`).

**agenz-ports**
`cx` (`Cx`, `TraceContext`, cancellation helpers) · `llm` (`LlmAdapter`, `TokenSink`) ·
`host` (`Host`, `HumanReply`, `Registry`, `StateView`) · `store` (`CheckpointStore`,
`RunSummary`) · `clock` (`Clock`, `SystemClock`).

**agenz-expr**
`lexer` → `ast` → `parser` (CEL subset with native `$ref` tokens) → `ask` (extracts
`ask(...)` calls from expression text before CEL parsing) → `check` (type checker against
`TypeEnv`, flow narrowing for sum-type payloads) → `eval` (evaluator over
`serde_json::Value`, stdlib functions) → `template` (minijinja env, `$` rewrite, filters
`json`/`yaml`/`bullet`, undeclared-variable check) → `compiled` (`Compiled` table:
`ExprId` → checked AST, `TemplateId` → template).

**agenz-loader**
`yaml` (saphyr marked tree → `Node` with path + span) → `raw` (raw document model, unknown
key detection) → `types` (type syntax parser `list<T>`, `map<K,R>`, `T?`, sum/record
declarations; resolution; recursion check) → `env` (`$env.X` / `??` config substitution
through an injected env lookup) → `steps` (step parsing per kind, targets) → `graph`
(step graph, SCCs, reachability, call/return analysis, branch regions) → `flow`
(narrowing + map-binding dataflow) → `typing` (expressions, templates, inputs, outputs,
tool contracts, write compatibility) → `rules` (one function per `DiagCode`) → `digest`
→ `mermaid` → `lib` (`load(source, LoadOptions) -> Result<Loaded, LoadErrors>`).

**agenz-engine**
`state` (typed state store, apply writes through reducers, branch overlays) → `scope`
(builds the evaluation scope: state, `$input`, `$run`, `$env`, branch locals) → `limits`
(step/run/wall deadlines, max_steps, visit counting) → `llm` (prompt assembly, tool-use
loop, structured output parsing, retry + fallback + Retry-After) → `ask` (ask phase,
putting each ask to whoever answers it, answer validation) → `steps/*` (one module per step kind) → `fork`
(`parallel`/`map`: JoinSet, semaphore, snapshots, buffered writes, joins, per-branch
pause) → `run` (main loop, cursor, call stack, checkpoints, events, spans) → `api`
(`Engine`, `RunOptions`, `start`/`resume`/`cancel`/`get`/`wait`).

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

### 3.1 The run loop (sequential part)

```
loop:
  check run deadlines (active, wall), cancellation, max_steps
  match cursor
    At { step, stack }:
      if step.loop and visits[step] == max_visits → follow loop.on_limit
      visits[step] += 1; steps_executed += 1
      ask phase: for each ask in the step (declaration order):
          answered? use it : save checkpoint, ask `to` (caller or a declared person) → Answer | Defer
          any Defer → save checkpoint (status paused, pending asks) → return Paused
      execute step under min(step deadline, run deadline) with Cx
          → StepOutcome { value, writes, next }
      apply writes through reducers (type-checked), emit state_updated
      clear this step's answers; follow `next` (step | end | return | call)
      checkpoint (non-memory stores)
    Fork { .. }: run/continue the fork (3.2)
  terminal → build RunResult, save terminal checkpoint, emit run_ended
```

Every side effect of a step happens after its asks are answered, so re-executing a step
on resume is safe (asks are evaluated first, from stored answers).

### 3.2 Parallel and map

A fork is a cursor state, not a Rust stack frame, so it can be checkpointed:

```
Fork { step, stack, kind, snapshot, branches: [BranchState { status, at, stack,
       writes (buffered), locals (map `as` binding), answers, result, error }] }
```

* Branches run as child tasks in a `JoinSet`, bounded by a semaphore
  (`max_concurrency`, default 4 for map, unbounded for parallel).
* A branch reads `snapshot ⊕ own buffered writes`; it never sees siblings.
* A branch ends on `return` with an empty branch stack or on a step without `next`.
* Join policies (`all`, `first`, `at_least n`) and error policies (`fail_fast`,
  `collect`) decide when to cancel siblings; cancellation is via child
  `CancellationToken`s.
* A branch that hits an unanswered `ask` with `Defer` becomes `Paused`; the join waits.
  When every branch is either finished or paused (≥1 paused) the run pauses with all
  pending asks; on resume only paused branches continue.
* On join, buffered writes are merged into state in branch order through reducers; the
  group's results (body/branch result values) are written to `output` in input order.

### 3.3 Model calls

`llm`/`classify` steps → model alias → ordered targets `[primary, fallback...]`. For each
target: up to `retry.attempts + 1` attempts with per-attempt timeout; retry on timeout,
429, 5xx, connection errors; honor `Retry-After` (capped by remaining step time);
exponential or fixed backoff. All within the step deadline. Tool calls requested by the
model go through `Host::call_tool` with contract checks, for up to `max_tool_rounds`.
Usage accumulates into run meta and span attributes.

### 3.4 Resume, get and wait across processes

Every pause and terminal status is persisted. `resume` loads the checkpoint, verifies the
program digest (or `allow_upgrade` compatibility), validates answers against the pending
`AskRequest`s, then re-enters the run loop at the cursor; `save` is compare-and-set on
`version`, so two workers cannot resume one run. `get` reads the stored `RunResult`;
`wait` polls the store (500 ms default) or uses `CheckpointStore::watch` when available.

## 4. Concurrency model

* Embedded: the binding owns one multi-threaded Tokio runtime per process; each run is a
  task. Host callbacks are bridged: Python via `pyo3-async-runtimes` (asyncio), Node via
  napi `ThreadsafeFunction` returning promises. Sync callbacks run on the blocking pool.
  The GIL is never held while the core awaits.
* Server: one multi-threaded runtime; each run one task; admission control by a global
  and a per-agent semaphore plus a bounded queue (429 + `Retry-After` when full).
* Blocking I/O (SQLite) runs in `spawn_blocking`. CEL evaluation stays on worker threads.

## 5. Error and diagnostics model

* Load time: `LoadErrors { diagnostics: Vec<Diagnostic> }` — every failure at once, each
  with `code`, `level`, `message`, YAML `path` (e.g. `steps.route.cases.tech`) and `span`
  (line, column, byte offset, length).
* Registration (facade): `RegistrationError { missing_tools, missing_handlers,
  missing_adapters, unknown_humans, signature_conflicts }`.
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
conformance/tests/         *.agenz-test.yaml
examples/                  example agents
docs/design/               this design
docs/plan.md               implementation plan
scripts/check_layers.py    layer + allowlist check
.github/workflows/ci.yml
```
