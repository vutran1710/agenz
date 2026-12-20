# 05 — Decisions: spec gaps, ambiguities and open questions

Each entry says what the spec leaves open and what v1 does. Entries marked **(review)**
are judgment calls the spec owner should confirm; the rest follow directly from the spec's
intent.

## Spec open questions

**D-1 Map/parallel body result (open question 1).** A body's result is the *step value* of
the step that finishes the body (the one that `return`s or has no `next`). Every step kind
has a step value: `llm` → reply text or parsed `response`; `classify` → the variant;
`match` → the matched value; `tool` → tool output; `custom` → `null`; `parallel`/`map` →
their result list. The finishing step needs no `output:`. Why not `output: $field` by
convention: every field written inside a map body is written by every branch, so it must
be commutative — a `last<T>` result field would fail `NonCommutativeParallel`. Why not
`result: $field`: same problem. **(review)**

**D-2 Per-step checkpoints (open question 2).** Always on for non-memory stores in v1, as
the spec says. The engine has a `persist_every_step` option (default true) so that making
it configurable later is a YAML change only.

**D-3 Cloudflare / OpenRouter fields (open question 3).** Pinned in 04-protocols from the
providers' current docs.

**D-4 Non-LLM classifiers (open question 4).** Deferred to v2; `classify` is LLM-only and
requires the `json_schema` capability.

## Language

**D-5 Literal vs expression in value positions.** In `input:` leaves, `end.output` leaves and
`ask` default values, a string is a CEL expression if it contains a `$` reference
(`$` followed by a letter or `_`) or an `ask(` call; a template if it contains `{{`;
otherwise a literal. `$$` escapes a literal dollar. `when:`/`on:`/`over:` are always CEL.

**D-6 CEL subset divergences.** (a) `$name` is a native token, no rewrite. (b) `int` and
`number` mix in arithmetic and comparison (result `number`), since LLM JSON does not
distinguish `1` and `1.0`. (c) `a ?? b` (extension): `b` when `a` is null, unset or
missing. (d) `is(v, "Variant")` built-in. (e) No `uint`, `bytes`, protobuf messages or
`type()`.

**D-7 `when:`.** The spec lists `when:` as an expression position but no v1 field uses
it; it is a reserved key (load error `Parse` if used). Conditions use `match` on a `bool`.
**(review)**

**D-8 `match` may have `output:`.** Needed so the answer of `match on: ask(...)`
(e.g. the `Partial` payload filled by a person) can be stored and read by the case target.
Optional; it writes the matched value through the field's reducer.

**D-9 Payload narrowing.** `$decision.reason` type-checks only where a forward dataflow
analysis proves `$decision` is the `Reject` variant on every path: entering a `match` case
narrows its `on` field; any step that may write the field (an `output:` to it, a `custom`
step, a fork writing it) kills the narrowing; joins intersect.

**D-10 Implicit outputs.** If `outputs` is omitted, the agent's output is
`{ result: <step value of the last executed step> }` typed `json`, so the minimal `hello`
agent returns its greeting. If `outputs` is declared, an implicit `end` (no `next`) uses
the state fields of the same names; a missing one is `OutputsMismatch`. **(review)**

**D-11 `llm` prompt composition.** User message = rendered `prompt`; if `input` is also
set its value is appended after a blank line (strings as-is, others as compact JSON); with
only `input`, the input is the message. `system` becomes the system message.

**D-12 Write shapes for collections.** `list<T>` and `set<T>` accept one `T` (append/add)
or a `list<T>` (extend/union). Statically decided from the writer's type; dynamically for
`custom` patches (array ⇒ extend). Documented because the spec only says "append".

**D-13 Unset reads.** Reading an unset non-optional field is `EvalError::Missing` at run
time; v1 has no definite-assignment analysis. `$run.visits.<step>` of an unvisited step
is `0`. `$env.X` in expressions is `string`; missing ⇒ `Missing` (use `??`).

## Human input

**D-14 Custom answers.** With `custom: true`, a custom answer is `{"custom": "<text>"}` for
`select: one`, and `{"picked": [...], "custom": "<text>"}` for `select: many`. A sum type
used with `custom: true` must not have a variant named `custom` (`AskOptionsInvalid`).

**D-15 Answers inside forks.** Pending asks have a `key`: the `AskId`, plus `#<branch>` when
raised inside a `parallel`/`map` branch (`summarize.input.text.ask#3`). `resume` accepts
the bare `AskId` when it is unambiguous.

**D-16 Multiple asks in one field** get ids `…ask`, `…ask.2`, `…ask.3` in source order.
Asks are evaluated in a step's *ask phase*, before any side effect, so a step re-executes
safely on resume. Ask questions are rendered from state, not from other asks' answers.

**D-17 Test-file answers** use JSON-shaped YAML: `handle.on.ask: { Reject: { reason: duplicate } }`
or `"Approve"` for unit variants (the spec's `Reject { reason: "duplicate" }` is not valid
YAML in block context).

## Limits

**D-18 Run/wall timeouts** follow `limits.on_timeout` for `fail`/`end`; a step-id target is
treated as `fail` (no active time is left to run it).

**D-19 `limits.on_limit: <step>`** jumps once; hitting `max_steps` again fails the run.
`loop.on_limit` defaults to `fail`.

## Host and bindings

**D-20 Registration check timing.** Python decorators (`@support.tool`) register *after*
`agent(...)` returns, so the check runs when the agent is sealed: on the first
`run`/`stream`/`resume`, or explicitly with `agent.check()`. `agent(..., tools={...},
handlers={...}, humans={...})` registers up front and checks immediately. **(review)**

**D-21 `StateView`** holds state fields and run inputs; bindings expose it as a read-only
mapping that looks up state first, then inputs (so `state["customer_id"]` works for an
input, as in the spec's example).

**D-22 Events carry values.** `state_updated.value` and `tool_called.input/output` are
included because AG-UI's `STATE_DELTA` and tool-call events need them. OpenTelemetry spans
stay content-free unless `trace_content: true`.

**D-23 Built-in hooks** `cli`, `mock`, `defer` and `webhook` are resolved by the facade
before host hooks; a host may not register these names. *Superseded by D-55: there are no
hooks.*

## Architecture

**D-24 Baseline dependencies.** `serde`, `serde_json`, `thiserror`, `indexmap` are allowed in
every crate (the spec's "Any crate may also use agenz-model" implies its vocabulary
types). Tokio/futures/async-trait are allowed in the facade and delivery crates because the
facade's API is async and bindings own the runtime. Recorded in `layers.toml`. **(review)**

**D-25 `agenz serve`.** The `agenz` binary (agenz-cli) links `agenz-server` as a
library. That is the only delivery → delivery edge and it is listed explicitly in
`layers.toml`.

**D-26 Server hooks.** Served agents resolve every hook to `defer` unless the server config
maps it to a `webhook` (`hooks: { review_queue: { webhook: { url } } }`). Missing tools or
handlers refuse startup; missing hooks do not. *Superseded by D-55: people and their
channels are declared in the agent file; the server config has no `hooks` or `human_hook`.*

**D-27 Unknown model capabilities.** Each adapter has a small table of known model
families; OpenRouter's `/models` metadata is used when reachable at startup. Unknown models
are assumed capable with an `UnknownModelCaps` warning.

## Decided during implementation

These came up while building the loader, engine, facade, CLI and conformance suite. The
conformance suite (`conformance/README.md`, "Behaviors the suite pins") tests each of them.

### Control flow and validation

**D-28 Where `return`, `end` and a missing `next` go.** Each step runs in one context.

| Context | `return` | `end` / `next: end` | no `next` |
|---|---|---|---|
| main flow | `ReturnWithoutCall` (load error) | ends the run | ends the run |
| inside a `call` | continues at `then` | ends the run | ends the run |
| parallel branch / map body | finishes the branch | `BranchReachesEnd` (load error) | finishes the branch |
| `{call: X}` used as the branch itself | finishes the branch | `BranchReachesEnd` | finishes the branch |
| a `call` made inside a branch | continues at `then` | `BranchReachesEnd` | finishes the branch |

**D-29 `MissingReturn`.** `{call: X}` without `then` is allowed only as a parallel branch
or a map `do:`. Elsewhere it is `MissingReturn`. So is `{call: X, then: Y}` where `X` can
never reach `return`. The diagnostic sits on the step whose `next` makes the call.

**D-30 Which codes cover structural and name problems.**
- `UnknownField`: undeclared model aliases, gateways or tools, and a config `$env.X`
  without `?? default` when the variable is unset.
- `Parse`: unknown keys (`when:` included), wrong node kinds, bad enum values,
  `on_timeout`/`on_limit` targeting the step itself, `min_confidence` without
  `on_low_confidence` (or the reverse), and a classify variant without a description.
- `ReservedName`: step ids `end` and `return`.

**D-31 Top-level `description`.** Accepted as an extension, because A2A Agent Cards and
`GET /v1/agents` need a description. The spec's key list does not include it, and the JSON
Schema follows the spec. **(review)**

**D-32 Default model.** A step may omit `model` when the file declares exactly one alias,
or an alias named `default`.

**D-33 Built-in gateways.** `openrouter`, `anthropic` and `openai` resolve leniently: a
missing API key does not fail the load. The facade installs an adapter that fails each call
with a configuration error naming the variable, so agents whose model steps are all mocked
still run.

**D-34 Map bindings and narrowing.**
- A map binding (`as: $doc`) is visible only in steps reached exclusively inside that map
  body (an intersection over contexts).
- Narrowing (D-9) also applies to a `match` step's `output:` field in its case targets.
- Narrowing is killed by writes, by `custom` steps and by forks, and reset across `then`
  edges.

**D-35 D-5 precedence, restated.** A string is an expression when it contains `ask(`, or a
`$name` reference outside `{{ }}`. Otherwise it is a template when it contains `{{`, and a
literal otherwise. So `ask("Send to {{ $input.email }}?", $drafts)` is an expression whose
question is a template.

**D-50 Unset fields in templates.** In a template, an unset state field is *undefined*, as
in Jinja: `{% if $critique %}…{% endif %}` and `$critique is defined` work before the
field is first written. Printing it or reading a member still fails with `eval` ("`$critique`
is not set"). Expressions keep D-13: reading an unset non-optional field is an error, and
`??` provides a default.

### Counting, limits and timeouts

**D-36 Step accounting.**
- An explicit `end` step counts in `meta.steps` and in visits. The implicit end does not.
- A `parallel`/`map` step counts once, plus every step its branches run.
- `$run.steps` includes the step being executed.
- A step skipped by `loop.on_limit` does not execute and is not counted. Its visits stay
  at `max_visits`.

**D-37 D-19, made precise.** When `max_steps` is reached and `limits.on_limit` names a
step, only that step may run past the limit. The next execution fails with `limit` and
`stopped_by: max_steps`.

**D-38 `stopped_by`.** Set whenever a limit or timeout ends the run, whether it ends
`stopped` or `failed`. The values are `max_steps`, `loop:<step>`, `timeout:<step>`,
`timeout:run`, `timeout:wall` and `cancelled`. It is null on completion, including after an
`on_limit` or `on_timeout` jump to a step. Cancelling a run stops it (`stopped`,
`cancelled`), and its `partial` comes from state.

**D-39 Fork limits.**
- A fork's group timeout is its explicit step `timeout` only, not `limits.timeout.step`.
- Inside a branch, a loop limit or step timeout whose action is `end` or `fail` fails the
  branch (a branch cannot end the run). A jump to a step stays inside the branch.
- `max_steps` hit inside a branch fails the branch.
- The group and run deadlines belong to the fork. A branch that reaches either stops as
  cancelled, whichever timer fires first, and the fork applies the group's `on_timeout`
  (or the run timeout). Only a branch step's own timeout is handled inside the branch.

**D-51 Cancellation reaches the step, then a grace period.**
- Each step's `Cx.cancel` is a child of its enclosing flow's token: the run's token, or a
  fork's for a branch. So `join: first`/`at_least`, `fail_fast` and group timeouts cancel
  the steps still running in other branches; they do not wait for them.
- On any timeout or cancellation, `Cx.cancel` fires and the step gets `abandon_after`
  (5 s) to stop. Then it is dropped and its result discarded (spec: Limits and timeouts).

**D-40 Error kinds.**

| Kind | Cause |
|---|---|
| `limit` | Loop or `max_steps` failures; too many tool rounds; call depth over 16; `at_least` not reached |
| `timeout` | Step, run or wall timeouts whose action is `fail` |
| `host` | A tool or handler failure, or an unregistered one; a failed ask to a person (a handler error, or an `http` channel refusing) |
| `invalid_output` | A model or tool result, or a mocked value, that fails its type; a model reply that is not JSON |
| `eval` | Reading an unset field; a missing `$env` at run time; `match` with no case |
| `state` | A patch that names an unknown field or fails its type; a bad map key; two branches writing a non-commutative field |
| `gateway` | A model call that failed after retries and fallbacks |

### Human input

**D-41 Ask phase.**
- Every ask of a step is requested (put to whoever answers it) before the run pauses. `pending` is in
  the asks' source order, then branch index.
- On resume, the step re-runs its ask phase. Answers already given hold, and unanswered
  asks are put to their person again.
- An ask's deadline is fixed when it is first requested and stored in the checkpoint.
- Once the deadline has passed, `default` is used if there is one. Otherwise the step's
  `on_timeout` applies.
- `Engine::tick` continues a paused run without answers, e.g. from a scheduler that checks
  deadlines.

**D-42 Resume validation.** All answers are validated before any is applied. An unknown key
or an invalid answer rejects the whole resume (`InvalidAnswer`), and the run stays paused.

### Forks

**D-43 Joins.**
- Writes from succeeded branches merge in branch order. Writes from failed or cancelled
  branches (`join: first`/`at_least` cancel the rest) are discarded.
- A run-time write by two branches to a non-commutative field (possible through `custom`
  patches) fails with `state`.
- The run pauses when every branch has either finished or paused. On resume only the
  paused branches run again.

### Models

**D-44 Retry and fallback.**
- Each target (the primary, then each fallback) gets `retry.attempts + 1` attempts.
- A non-retryable error (4xx other than 408/429) ends that target early. Any error except
  cancellation moves on to the next fallback.
- Each attempt's timeout is the smaller of the model `timeout` and the step time left.
- Backoff is `250ms · 2^n` plus up to 25% jitter (`exponential`), or 500 ms (`fixed`).
  `Retry-After` is honored, capped by the step time left.

**D-45 Tool use and structured output.**
- A tool error, an unknown tool or invalid arguments go back to the model as an
  `is_error` tool result, and still emit `tool_called`.
- More than `max_tool_rounds` rounds fails the step with `limit`.
- Structured replies are parsed leniently: code fences are stripped, then the outermost
  `{…}`/`[…]` is tried. The result is type-checked.
- `type: classify` asks for `{class, confidence}`. A confidence equal to `min_confidence`
  is not low.

### Events

**D-46 Order within a step.** `step_started`, then `token`/`tool_called`, then one
`state_updated` per changed field, then `step_ended`. Branch writes are buffered, so their
`state_updated` events come at the join. A paused run's stream ends with `run_ended`
carrying the `paused` result.

### Facade, CLI and tests

**D-47 Facade wiring.**
- Checkpoints come from the agent's `checkpoints` block unless the host overrides them.
- `store: host` requires `Checkpoints::Store`.
- `persist_every_step` is on unless the store is `memory`.
- Hosts compose in order: registered closures, then hosts in the order added, then
  `HttpHumans` for the people with an `http` channel (D-55).
- `Agent::cancel` cancels an in-process run through its token and returns its final
  result; a paused run is stopped in the store.
- The facade tracks the runs executing in-process. `wait` and `cancel` see them before their
  first checkpoint (on a memory store, that is the whole run); `get` reads the store only.
- The registration check reports answers registered for people the agent does not
  declare (`unknown_humans`, D-55); `caller` is always allowed.

**D-48 CLI.**
- `agenz run` checks registration against the `--mocks` host and fails up front listing
  unmocked tools and handlers.
- Asks use mocked answers first (`answer_first`), then `http` channels, then a terminal
  prompt (`fallback_humans`) that names the person when it is not the caller. Without a
  TTY, or on an empty line, the ask defers.
- `agenz resume` needs `--agent <file>` (a checkpoint stores the agent's name, not its
  path) and a persistent store.
- Exit codes: 0 completed or paused, 1 failed, stopped or invalid, 2 usage error.

**D-49 Test runner.**
- The environment is hermetic: only the test's `env:`, for load-time config and `$env`
  alike.
- Every ask is answered from the test's `answers:` only (`answer_all`); `http` channels are
  never called.
- `visited`/`not_visited` look at all phases so far; `events` looks at the current phase
  only; `state` is read from the stored checkpoint.
- Invalid fixtures may use `# expect: Code` without a path (any path matches) and
  `# skip: reason`.
- Mocked tests (`live: false`) run on their own current-thread runtime with a paused
  clock: mock delays and every engine deadline are virtual, so timing tests are exact on
  any machine. Live tests keep real time.

**D-52. Resuming claims the pause.** `resume`, and `cancel` of a paused run, first save
the checkpoint as `running` with `expected_version` = the paused version, before any step
executes. A worker that loses the compare-and-set gets `NotPaused` (with the run's
current status, or "taken by another worker" if it paused again meanwhile) and runs
nothing. Without the claim, two workers would both execute the resumed steps, side
effects included, and the CAS would only reject the loser's first save. The claim costs
one write per resume. A worker that dies after claiming leaves the run `running`; a host
can collect it with `list` and cancel or re-drive it.
Within one process the facade also refuses a resume of a run it is executing right now
(`NotPaused`, status `running`) without touching the store, so the running call keeps
its in-flight entry and stays reachable by `cancel` and `wait`.

**D-53. Package names.** The Node binding is published as `agenz` on npm, with prebuilt
addons in `agenz-<platform>` packages that npm installs as optional dependencies; the
Python package is `agenz` on PyPI; the CLI is `agenz`; the Rust crates are `agenz` and
`agenz-*`.

**D-54. Web framework smoke tests.** `examples/web` holds one agent and three host apps
that prove the deployment modes promised for sqlite checkpoints ("many processes, one
machine"):
- FastAPI, as uvicorn workers plus spawned job processes;
- Next.js, with the agent in a forked worker process and reads in the server process;
- axum, as several server processes.

Each app's smoke test races resumes across processes and checks the side effect runs
once. CI runs all three.

**D-55. People instead of hooks.** Asking a person should be as simple as answering the
query giver. A plain `ask(...)` asks the run's caller and needs no setup: the run pauses
and the caller answers with `resume`. Other people are declared in the agent file and
asked by name:
```yaml
humans:
  admin:
    http: { url: $env.OPS_URL, headers: { Authorization: "Bearer {{ $env.OPS_TOKEN }}" } }
  moderator:
```
`ask:admin(...)`, `ask:moderator(...)`. (The channel model and the `http` options were
refined in D-56.) This replaces `human_hook`, `via:`, the built-in
hooks (D-23) and the server's `hooks`/`human_hook` (D-26), which now fail to load with a
pointer to the new form.
- Who answers, in order: a handler the host registers for the person (`caller` for a
  plain ask); the person's `http` channel; otherwise the run pauses. The pending request's
  `to` says who it is for, and `resume` accepts the answer whoever it was for.
- `http` channel: POST the `AskRequest`, **wait** for `{"answer": ...}` in the response,
  and retry a failed delivery (timed-out attempt, 408, 429, 5xx, connection error) with the
  same `Idempotency-Key: <run_id>/<ask key>`. Defaults: `timeout: 5m` per attempt,
  `retry: { attempts: 3, backoff: exponential }`. The wait never runs past the ask's
  `timeout`. Running out of attempts on timeouts is an ask timeout (`default`, else
  `on_timeout`); any other failure fails the step. The user chose "post, then wait, with
  retries" over "notify, then pause".
- `caller` is reserved. `ask:<name>` must name a declared person (`UnknownHuman`); the
  name follows the colon with no space, so `ask : x` stays ordinary CEL.
- URLs and headers keep their `$env` source in the digest and are never serialized
  resolved, so rotating a token does not invalidate checkpoints or leak through
  `GET /v1/agents/{agent}`, which lists only `{name, channel}` (the kind) per person.
- Without host code every ask pauses, so nothing is required at registration time. The
  check instead reports handlers registered for undeclared people (`unknown_humans`), the
  likely typo.

**D-56. Channels are plugins; `http` options follow `requests`.**
- A person has at most one channel: `humans.<name>.<kind>: <config>`. The config is opaque
  to the file format (`Channel { kind, config_src, config }`), which only resolves `$env`
  and requires `http` to have a `url`. The channel checks the rest when the agent is
  built (`HumanChannel::check`), so a bad option fails `agent(...)`, `agenz run` and
  `agenz serve` at startup, not mid-run.
- `http` is built in. Its config is `url` (`http: <url>` is a shorthand) plus optional
  extras named like the keyword arguments of Python's `requests`, as the user asked
  ("think of python request framework"): `method`, `params`, `headers`, `cookies`, `auth`,
  `timeout`, `allow_redirects`, `verify`, `cert`, `proxies`, and Agenz's `retry`.
  `data`, `json` and `files` are refused: the body is always the question. Unknown
  extras are errors, as `requests` rejects unknown keyword arguments. Connection
  options (`allow_redirects`, `verify`, `cert`, `proxies`, a connect timeout) give that
  person a client of their own, built once.
- Other kinds (Slack, Telegram, WhatsApp, e-mail, ...) are `HumanChannel` plugins the
  host registers with `AgentBuilder::channel`; registering `http` replaces the built-in.
  A kind nobody registered is a registration error (`missing_channels`, `name (kind)`)
  unless something else answers that person: a handler in code, `answer_all` (tests) or
  a `fallback` (the CLI's terminal). The server has no plugins yet, so such an agent
  refuses startup.
- Plugins can be written in each binding's language: a binding wraps the user's
  `{kind, check?, ask}` (a Python object or decorated function, a JS object or function) in
  a `HumanChannel` and registers it with `AgentBuilder::channel`, so precedence,
  `missing_channels` and check errors behave the same in every language. The person is
  passed as `HumanDecl::plugin_view()` (`{name, channel, config}`, config resolved);
  `check` is synchronous, since it runs while the agent is built. The facade prefixes a
  check error with `humans.<name>.<kind>` so plugins return a bare message.
- Answering in code is `ask(name, fn)`: `@agent.ask("admin")` in Python,
  `agent.ask("admin", fn)` in Node, `.ask("admin", f)` in Rust (renamed from `human`,
  to read like `ask:admin(...)`). The `humans={name: fn}` option keeps its name, like the
  YAML block.

**D-57. Prompt files.** `prompts: <dir>` (relative to the agent file; to the working
directory for an agent loaded from a string) holds `<step>.md` (an `llm` step's `prompt`)
and `<step>.system.md` (its `system`). Step ids are unique, so files never collide between
steps; within a step, inline and file are exclusive (`PromptConflict`). Files are templates,
type-checked at load like inline prompts, with errors naming the file; their text is in the
digest. A `.md` file matching no `llm` step is `UnusedPromptFile` (a warning; `README.md` is
ignored). The loader stays free of I/O: the facade passes `LoadOptions::prompts`, a reader.

**D-58. Memory by default; sqlite without a path.** Without `checkpoints:` runs are kept
in memory, which is enough for one process (a demo, a test, a request handler), and the
quick-start samples no longer pass a store. `PausableWithMemoryStore` now fires only when
the file pins `store: memory` itself; `agenz serve` with a memory store logs its own
warning instead. `store: sqlite` without `path` (and the URIs `sqlite`, `sqlite://`) uses
`agenz.db` in the working directory (next to the config for the server), creating the
file and any missing directories.

## The redesigned agent format (spec of 2026-12-18)

The spec was rewritten around a plain-words YAML: no format version, no `inputs`,
`outputs` or `entry`, steps without `type:`, people in an `ask:` block. Earlier
decisions that name the old syntax (`agenz: 1`, `inputs`, `type: llm|match|parallel|map`,
`call`/`return` subroutines, `humans:`, `ask:name(...)`, `on_timeout`) describe the
previous format and are superseded where they conflict with D-59 to D-66.

**D-59. One format, no converter.** The new format is the only one the loader reads.
Nothing was published, so every agent, test, example and doc was rewritten by hand.
`agenz migrate` exists for future format changes and reports current files as up to
date. Agent files are `*.agent.yaml` (or `agent.yaml` in a folder); tests are
`*.test.yaml`.

**D-60. Slack and e-mail are plugins.** The spec lists `slack` and `email` as built-in
channels; per the user's choice they stay out of the core and ship as channel plugins
(D-56). Built in: `http`, `{}` (the app), `pause`, `cli`. The spec copy says so.

**D-61. `person` in code.** Answering a person in code is `@agent.person("admin")` in
Python, `agent.person("admin", fn)` in Node and `.person("admin", f)` in Rust, as in the
spec (it replaces `ask`, D-56). A person declared `{}` needs one; the implicit `user`
pauses without one.

**D-62. Threads, joins and waits.** The engine runs a set of threads
(`07-execution.md`). A fork's join is the nearest common post-dominator of its targets;
none is `UnjoinedBranches` (an addition to the spec's codes), and so is a branch that
can end the run before the join. A step waits for unmerged child branches that may
write what it reads, by its `wait:`; with `first` or a list the others are detached. The
run waits for branches still running when it ends unless they were detached, which are
cancelled: `wait: first` keeps its latency benefit, and side effects nobody declined
still finish.

**D-63. Ask keys.** Asks are answered by key: the step name; `step.<path>` for an
inline `ask.<person>(...)`; `step.confirm` (a
tool step) or `step.confirm.<n>` (the n-th confirmed call of a prompt step); `key@person`
when several people are asked. A declined confirmation gives the call's result
`{"declined": true, "by": person}`.

**D-64. The `http` channel may pause.** The user chose "post, then wait, with retries";
the new spec says the receiver answers through resume. Both hold: a 2xx with
`{"answer": ...}` answers at once, any other 2xx pauses the run until resume.

**D-65. `PromptsBoth` covers one step's text.** Besides a `prompts:` that is both a
folder and a map, a step whose text (or system prompt) is given inline and in
`prompts:` is `PromptsBoth`. `UnusedPromptFile` stays as a warning (an addition).

**D-66. `stopped_by` on failed runs.** `stopped_by` names the limit whether the run
stopped (`on_limit: stop`) or failed because of it, so a failed run says
which timeout or bound ended it. A step timeout that fails the run is `timeout:<step>`.

**D-67. No `for_each`, no `set:`, no inline types.** The user removed them from the spec
(2026-12-18). Steps are the only thing that changes state, through `save:`; saving a list
into a list field adds each item, so per-item work is one step that returns a list
(`returns: list of Finding`, `save: findings`). `returns:`, tool `input:` and ask
`choices:` take a type word or a type name; every record and choice shape is defined
once under `types:`. `choices:` is a type name or `yes/no`; the inline
`ask.<person>("q", $list)` still takes its choices from a `$` expression.

**D-68. A missing path is a step error.** As the spec says: reading a key a value does
not have (`$invoice.amount` on a tool result without `amount`) fails the step with an
`eval` error naming the path, and `on_error` decides. An unset field and a missing
`$context` key read as empty; `has()` and `first_of()` probe without failing; a choice
not picked reads as false; a missing value in `check:` fails the check; in templates an
`{% if %}` test of a missing path is false and printing one fails. The user agreed
(2026-12-18); it replaces the "reads as null" rule first written in 07-execution.md.

**D-69. Ready-made steps (0.2.0).** `type: classify | extract | guard | reply | summarize`
replaces the `classify:` action. Their prompts are fixed inside Agenz (`agenz-model::ready`,
pinned by hash in `crates/agenz-model/tests/ready.rs`); the author names the job and its
settings, never the instructions, and `agenz explain` prints the prompt. Categories are
names only. `ask:` is explicit: without it nobody is asked, so a classify step mid-graph
never surprises a person; an unsure classify takes its last case and a missing extract field
fails the step. Each model call is one mock lookup; `mock.confidence` takes one value per
call. A paused ready-made step keeps its model results, answers and ask counts in its
progress (`ReadyProgress`), so a resume repeats no model call. Names are short (D-70). The
owner decided (2026-12-18); see `docs/superpowers/specs/2026-12-18-ready-made-steps-design.md`.

**D-70. Short names.** Every name an agent declares is `snake_case` (type names
PascalCase), at most 3 words and 24 characters (`InvalidName`). The agent's `name`, model
and gateway names, `$context` keys and literal case values are not covered. The owner
decided (2026-12-18).

**D-71. Classify never asks (0.3.0).** Classification is the model's own reasoning, never a
person picking from a list. `type: classify` makes one model call; below `min_confidence`
the result is the last case: an `unclear` case that asks for what is missing, kept apart from
the off-topic case (an unsure message is usually vague, not off topic). `ask:` and `language:` on a classify step are load errors; `extract`
keeps both. A `mock.confidence` list is read one per run of the step, like `sequences`.
This replaces D-69's classify ask. The owner decided (2026-12-19).

**D-72. Steps form a pipeline (0.3.0).** Each step receives one value, `$input`: the
run's text for the first step, otherwise what the step before it passed on; the run's text
is `$run.input` anywhere. Deciders (routing steps, `classify`, `guard`) and `say` pass
their input through; an `ask` passes on the answer (an own-words answer as its text);
every other step passes on its result. A ready-made step's `from:` and a tool's missing
`with:` default to `$input` (a tool whose input has no required field gets `{}`), and
`reply` takes `from:`. A join, and any step it passes its empty input on to, reads no
`$input` (`JoinInput`). So a clarify step loops straight back to `classify` with the person's
answer, with no second classify step or `first_of`. Agents in the repo that read the
text after their first step now read `$run.input`; there is no migration tool. The owner
decided (2026-12-19: "output of prev step become input of next step").

**D-73. `say:` tells a person something (0.3.0).** The counterpart of `ask:`: `say:
<person>` with a `message:` template, never waiting. Its result is the message; it passes
on its input. Delivery is the person's channel (`http` POST, a plugin's optional
`say`), then a `said` event once delivered; `pause`, `{}`, `cli` and `user` get the event only; mocked runs
reach no channel. AG-UI gets a `CUSTOM` event, not assistant text, because the person told
may not be the one watching. The owner asked for telling a specific role, not a question,
and left the name to us (2026-12-19). The `say` step is replaced by hooks in 0.4.0 (D-74).

**D-74. `say` is a hook; ask and say are calls; no `max_runs` (0.4.0).** Every step should
do real work, so telling someone is a hook, not a step: `say_before:` (once the step has
its input), `say:` (after it succeeds), and `say:` on a case or `on_error:` edge written
`{ to, say }`. The value is `{ person: message }` or `{ person: { message, metadata } }`.
An ask is `ask(who, question, choices?)` and a say is `say(who, message, metadata?)`:
an `ask:` step writes `ask: { person: question }` (`question:` and the list form are
gone), and a prompt step may give its model `tools: [ask.customer]` / `[ask]` and
`[say.customer]` / `[say]`, so a clarifying question is a prompt whose model asks and
whose reply goes on to the next step. `max_runs` and `on_max` are removed: `limits.max_steps`
bounds every run, and a cycle that should end sooner routes on `$run.runs.<step>`; so
`UnboundedCycle` goes. A step's output reaches the next step whole, once it has ended.
Typed output (`returns:` and the ready-made steps' answers) is checked by the engine; an
answer that does not fit goes back to the model with what is wrong, twice at most, with
no setting. Considered and dropped: the call form `say: customer("…")` (YAML breaks on
`: `), `before:`/`after:` blocks, ask hooks (an ask blocks, so it is a step or a tool),
edge inputs (`clarify($in)`) and an engine-kept conversation. The owner decided
(2026-12-19: "say can be trigger in a step that do stuff", "ask is a tool, question is
how model write it", "remove max-run and on max", "input->output must be whole &
complete", "typed output must be validated by schema engine").

**D-75. Every loop ends by itself: `max_runs` and `on_max` again (0.5.0).** Replaces
D-74's removal. Each step runs at most `limits.max_runs` (5) times per run, or its own
`max_runs:`. A step that would run once more takes `on_max:` instead: `end` by default,
a step, or `{ to, say }`. Ending there completes the run with the last result,
`stopped_by: max_runs:<step>`; but a loop that keeps failing (an `on_error` edge back to
the step) fails there with its last error, and in a branch the end is no way out (the
branch fails; written `on_max: end` there is `UnjoinedBranches`). A loop with no written
way out is the warning `NoExit`, and analysis gives its first step the default edge to
the end, so joins in it are found. The owner decided (2026-12-19: "when max rounds limit
is hit, always fall to the exit point of the graph", "or per-step config the out step";
default 5; NoExit a warning; the names `max_runs`/`on_max`).

**D-76. A way out at a prompt step's tool-round limit: `on_max_tool_rounds` (0.5.1).**
`max_runs` counts how often a step starts; a prompt step whose model keeps calling tools
starts once and fails at `max_tool_rounds`, and its `on_error` target sees the state
from before it, so what the model read is lost. A prompt step may now write
`on_max_tool_rounds:` (`end`, a step, or `{ to, say }`): the calls of the round past the
limit are not made, the step ends without a result, and the target receives the work so
far, `{ input, calls: [{ tool, with, result }] }`, typed at load. Not written, the step
fails as before. It is an edge like `on_max` everywhere: graph checks, `NoExit`, joins,
`agenz graph`, `agenz explain`. Considered and dropped: one more round in the same step
with fewer tools (not an edge, so not in the graph) and an implicit last round chosen by
the engine (it cannot tell which of the agent's tools finish a turn). The owner decided
(2026-12-20: "have an explicit exit for it, configure per step"; the edge to a step).

**D-77. `split:` gives each parallel branch its own value; `$output` (0.6.0).** One
customer message often holds several requests, and each should run on its own part.
`next: [a, b]` gives every branch the same value, so a step may now write
`split: { step: value }` in place of `next:`. The author decides the branches in the
file, not the model at run time, because a typed result makes each branch's value
checkable at load. A null value skips its branch. `$output` names the step's own result
once its action is done (in `say:`, `match:`, a case's `say:`, `split:` and `meta:`), so
a split need not repeat the step's name; it pairs with `$input`, and `output` is now a
reserved name. Not done: one branch per item of a list (the number of branches known
only at run time), and a value on a single edge or case (D-74 dropped those).
