# Agenz v1 specification
2026-12-17 · @Vu
## Overview
Agenz is an in-process agent runtime: one Rust core executes agents declared in YAML, and thin bindings expose it to host languages. Every possible path of an agent is readable in its file; the LLM decides only inside declared bounds.
### Goals for v1
- One agent file format, identical behavior in every host language.
- Bounded by construction: every loop, step and run has a limit; unbounded cycles fail to load.
- Typed state with algebraic reducers, so merges and parallel writes are checked at load time.
- Pluggable LLM gateways (Cloudflare AI Gateway, OpenRouter, OpenAI-compatible, Anthropic, host-defined).
- Human input as a first-class, typed, pausable operation.
- Testable without real LLM calls.
### In scope
- Rust crates for the core, CLI `agenz`, and standalone server `agenz serve` (REST, AG-UI and A2A over SSE).
- Bindings: Python (`agenz` on PyPI, PyO3) and TypeScript (`agenz` on npm, napi-rs).
- Step kinds: `llm`, `classify`, `match`, `tool`, `custom`, `parallel`, `map`, `end`, plus implicit `ask(...)`.
- Checkpoint stores: `memory` and `sqlite` built in; others through the host.
### Out of scope for v1
- `agent_swarm` (the name is reserved in the API).
- Agent registry, sealed or remote steps, marketplace.
- Go, Java, .NET bindings and framework adapters (FastAPI, Express).
- Nested `parallel` beyond one level; `vector_search` step.
### Terms
| Term | Meaning |
| Agent file | A YAML document with `kind: agent` |
| Program | The validated, compiled form of an agent file |
| Host | The application embedding Agenz; supplies tools and custom steps, and may answer for the people an agent asks |
| Run | One execution of a program, identified by a `RunId` (UUID v7) |
| Checkpoint | Serialized run state sufficient to resume in another process |
## File format
An agent is one YAML 1.2 document, conventionally named `<name>.agenz.yaml`. Unknown top-level keys are a load error.
```yaml
agenz: 1                 # spec version, required
kind: agent                # default: agent
name: support-answer       # required, [a-z0-9-]+
version: 1.0.0             # optional, semver

inputs:  { message: string, customer_id: string }
outputs: { reply: string }

types: { ... }             # sum types and records
state: { ... }             # typed fields with reducers

gateways: { ... }
models: { ... }

limits: { ... }
checkpoints: { ... }       # optional; memory by default; host may override
prompts: ./prompts         # optional; <step>.md files instead of inline prompts
humans: { ... }            # people asked by name with ask:<name>(...); optional

requires:
  tools: { ... }           # tool contracts the host must satisfy

entry: route               # optional if steps has exactly one step
steps: { ... }             # ordered map, step id -> step
```
### Rules
- `agenz` must equal `1`. Any other value fails with a clear version message.
- Identifiers (step ids, field names, type names, aliases) match `[A-Za-z_][A-Za-z0-9_]*`. Type names and variant names start uppercase by convention; this is not enforced.
- `entry` may be omitted only when `steps` has exactly one entry.
- A step with no `next` and no `cases` continues to `end`.
- Defaults keep small agents small: a single `llm` step with one model alias needs no `entry`, `next`, `limits` or `state`.
### Minimal valid agent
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
With no `gateways` block, the gateway names `openrouter`, `anthropic` and `openai` resolve to built-in defaults that read `OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY` and `OPENAI_API_KEY`.
## Type system and state
State is a record of typed fields. Each field’s declared type fixes both its value shape and its reducer, the lawful operation that combines writes. There is no untyped state.
### Value types
| Syntax | Meaning |
| `bool`, `int`, `number`, `string`, `json` | Scalars; `json` is any JSON value, unchecked |
| `T?` | Optional |
| `{ a: T, b: U }` | Inline record |
| `Name` | A declared record or sum type |
### Declared types
```yaml
types:
  Message: { role: string, text: string }    # record
  Route: billing | tech | other              # sum type, unit variants
  Decision:                                  # sum type with payloads
    | Approve
    | Reject   { reason: string }
    | Escalate { to: string }
```
Sum-type values serialize as `"Approve"` for unit variants and `{"Reject": {"reason": "..."}}` for payload variants. Records serialize as JSON objects.
### State fields and reducers
A state field’s type is a reducer type wrapping a value type. A bare value type `T` means `last<T>`.
| Field type | Value | Combine | Identity | Commutative | Idempotent |
| `list<T>` | array | append | `[]` | no | no |
| `set<T>` | array, unique, canonical order | union | `[]` | yes | yes |
| `sum<N>` | `int` or `number` | `+` | `0` | yes | no |
| `max<N>` | `int` or `number` | max | unset | yes | yes |
| `min<N>` | `int` or `number` | min | unset | yes | yes |
| `last<T>` | `T` | right wins | unset | no | yes |
| `map<K, R>` | object | per key with `R` | `{}` | as `R` | as `R` |
- `K` in `map<K, R>` must be `string` or a unit-only sum type. `R` must be a reducer type.
- Fields with an identity start at it. Fields without one start unset; reading an unset field is an `EvalError::Missing` unless the field type is optional.
- A step’s `output: $field` writes through the field’s reducer. A write is never a raw assignment except for `last<T>`, whose reducer is assignment.
- `set<T>` equality uses canonical JSON (sorted keys, normalized numbers).
### Laws are enforced, not documented
- Parallel writes: two branches of one `parallel` or `map` may write the same field only if its reducer is commutative. Otherwise the load fails with `NonCommutativeParallel`.
- Retries: a step whose model or tool is retried after a partial write may re-apply that write only to idempotent fields. Non-idempotent writes are buffered and applied once, after the step succeeds.
### Reserved names
State fields may not be named `input`, `run` or `env`.
## Expressions and templates
One reference syntax, `$name`, works everywhere a value is read: conditions, step inputs, outputs and prompt templates.
### References
| Reference | Resolves to |
| `$field` | State field `field` |
| `$field.a.b` | Nested access into a record or sum-type payload |
| `$input.x` | Run input `x` |
| `$run.visits.<step>`, `$run.steps`, `$run.caller`, `$run.id` | Run metadata |
| `$env.X` | Environment variable `X`, resolved at load for config, at run for expressions |
Expressions (CEL)
- Expression positions (`when:`, `on:`, `over:`, step `input:` values that are not literals) are CEL.
- Before compiling, the loader rewrites each `$name` to a CEL identifier. `$input`, `$run` and `$env` become CEL variables of the same name; every state field becomes a top-level variable.
- Expressions compile once at load and are type-checked against the `TypeEnv`. A reference to an unknown field, or a type mismatch, fails `validate`.
- Sum-type tests use the built-in `is(value, "Variant")`. Payload fields are reachable as `$decision.reason` only inside a `match` case for that variant.
- No user-defined functions in v1. CEL standard functions (`size`, `contains`, `startsWith`, `matches`, `has`, timestamps, durations) are available.
```yaml
when: $critique.pass && $run.visits.check < 3
when: $order.total > 100 && $customer.tier in ["gold", "vip"]
```
Templates (minijinja)
- String values in `prompt:`, `system:`, `ask(...)` questions and config strings are minijinja templates when they contain `{{`.
- Inside templates the same `$name` references are available.
- Templates are compiled at load; unknown references fail `validate`.
- Non-string values render as compact JSON unless a filter is applied (`| yaml`, `| bullet`, `| json`).
```yaml
prompt: "Answer {{ $question }} using:\n{{ $docs | bullet }}"
base_url: "https://{{ $env.LLM_HOST }}/v1"
```
### Config values
A config value that is exactly `$env.X` is replaced by the variable’s value at load. A missing variable is a load error unless a default is given: `$env.X ?? "fallback"`.
## Steps
Every step has a `type` and the common fields below; the rest depends on the type. Eight step types exist in v1.
### Common fields
| Field | Type | Default | Notes |
| `type` | step type | required |  |
| `timeout` | duration | `limits.timeout.step` | Covers retries |
| `on_timeout` | `fail` | `end` | step id | `limits.on_timeout` |  |
| `loop` | `{ max_visits, on_limit }` | none | Required on at least one step of every cycle |
| `next` | see Control flow | `end` | Not on `match`, `classify` or `end` |
### Step types
| Type | Purpose | Key fields |
| `llm` | One model call, optional tool use and structured output | `model`, `system`, `prompt`, `input`, `tools`, `response`, `output` |
| `classify` | Pick one variant of a sum type | `model`, `input`, `classes`, `min_confidence`, `on_low_confidence`, `output`, `cases` |
| `match` | Branch exhaustively on a value | `on`, `cases` |
| `tool` | Call one host tool directly | `tool`, `input`, `output` |
| `custom` | Run a host handler that returns state writes | `handler` |
| `parallel` | Run fixed branches concurrently | `branches`, `join`, `on_error` |
| `map` | Run one body per list item concurrently | `over`, `as`, `do`, `max_concurrency`, `on_error`, `output` |
| `end` | Finish the run and produce outputs | `output` |
#### `llm`
```yaml
answer:
  type: llm
  model: smart                 # alias from models:
  system: "Answer only from the documents."
  prompt: "{{ $question }}\n\n{{ $docs | bullet }}"
  tools: [lookup_order]        # optional; host tools the model may call
  max_tool_rounds: 5           # default 5
  response: { pass: bool, notes: string }   # optional structured output
  output: $answer
  next: critique
```
- With `response`, the adapter must report `json_schema` capability; the reply is parsed and type-checked against `response`.
- Without `response`, the output is the final assistant text, typed `string`.
#### Prompt files
Long prompts can live next to the agent instead of inside it:
```yaml
prompts: ./prompts          # relative to this file
steps:
  answer: { type: llm, model: smart, output: $answer, next: critique }   # prompts/answer.md
```
```
prompts/
  answer.md                 # the prompt of step `answer`
  answer.system.md          # its system prompt (optional)
  critique.md
```
- `<step>.md` is the `prompt` of the `llm` step with that id, and `<step>.system.md` its `system`. Step ids are unique, so files never collide between steps.
- A step takes each of `prompt` and `system` either inline or from its file, never both (`PromptConflict`). Steps may mix: an inline `prompt` with a `system` file is fine.
- The files are templates like inline prompts, type-checked when the agent loads; an error names the file. Their text is part of the agent's digest, so editing a prompt is a new agent version.
- A `.md` file that matches no `llm` step is reported (`UnusedPromptFile`, a warning). `README.md` is ignored, and so are files that do not end in `.md`.
- Agents loaded from a string resolve `prompts:` against the working directory.
- Tool calls inside an `llm` step run through the host and count toward the step’s `timeout`, not toward `max_steps`.
#### `classify`
```yaml
route:
  type: classify
  model: fast
  input: $message
  classes: Route                # sum type with unit variants
  descriptions:
    billing: "Charges, refunds, invoices"
    tech:    "Bugs, errors, how-to"
    other:   "Anything else"
  min_confidence: 0.7
  on_low_confidence: clarify
  output: $route
  cases:
    billing: billing_flow
    tech:    tech_flow
    other:   fallback
```
- `classes` must name a sum type whose variants are all unit variants. Every variant needs a description and a case.
- Confidence comes from the model’s structured reply (`{ class, confidence }`). Below `min_confidence`, control goes to `on_low_confidence` and `output` is not written.
#### `match`
```yaml
decide:
  type: match
  on: $decision
  cases:
    Approve:  issue_refund
    Reject:   reply_rejection      # $decision.reason in scope
    Escalate: { call: notify_human, then: done }
```
- `on` may be a sum type, `bool` (cases `true` and `false`), a unit-only sum type, or an `ask(...)` with `select: one`.
- Cases must be exhaustive. A `_` case is allowed and covers all remaining variants; `validate` warns when `_` hides variants added later.
- There is no separate `branch` step: boolean conditions use `match` on a `bool` expression.
#### `tool`
```yaml
refund:
  type: tool
  tool: issue_refund
  input: { invoice_id: $invoice.id, amount: $invoice.amount }
  output: $refund
```
The tool must appear in `requires.tools`; its input and output are checked against the declared contract.
#### `custom`
```yaml
enrich:
  type: custom
  handler: load_customer
  next: route
```
The host handler receives a read-only state view and returns a list of field writes, each applied through its reducer and type-checked.
parallel and map are specified under Control flow.
#### `end`
```yaml
done:
  type: end
  output: { reply: $answer }
```
`output` must produce exactly the agent’s declared `outputs`. With a single declared output whose name matches a state field, `output` may be omitted.
## Control flow
Control moves along `next` edges and `match` or `classify` cases. Every cycle is bounded, and every subroutine returns.
### Targets
A `next` value or a case value is one of:
| Form | Meaning |
| `step_id` | Go to that step |
| `end` | Finish the run (implicit `end` step with default output) |
| `return` | Return to the innermost caller’s `then` |
| `{ call: target, then: step_id }` | Push `then`, go to `target` |
### Call and return
- `call` pushes the `then` step onto the run’s call stack; `return` pops it. `$run.caller` is the step that issued the call.
- Every path from a call target must reach `return` or `end`. A call target that can fall into `end` is allowed: the run ends.
- `return` with an empty call stack is a load error when it is statically reachable from `entry` without a call.
- Call depth is limited to 16.
### Loops
```yaml
check:
  type: match
  on: $critique.pass
  cases:
    true:  done
    false: answer
  loop:
    max_visits: 3
    on_limit: escalate
```
- `$run.visits.<step>` counts executions of a step in the run, including the current one.
- When a step with `loop` would run for the `max_visits + 1`th time, control goes to its `on_limit` instead.
- At load, every strongly connected component of the step graph must contain at least one step with `loop.max_visits`. Otherwise `UnboundedCycle`.
- `limits.max_steps` caps all step executions in a run, as a backstop.
### Parallel
```yaml
enrich:
  type: parallel
  branches: [customer_lookup, order_lookup, { call: sentiment }]
  join: all                # all | first | { at_least: n }
  on_error: fail_fast      # fail_fast | collect
  timeout: 20s
  next: answer
```
- Each branch runs from its target until it reaches `return` or a step with no `next`. Branch targets must not reach `end`.
- Each branch reads a snapshot of state taken at the fork. Writes are buffered per branch and merged at the join with each field’s reducer, in branch order.
- `join: all` waits for every branch. `first` continues after the first success and cancels the rest. `at_least: n` continues after `n` successes and cancels the rest.
- `fail_fast` cancels the others on the first failure and fails the step. `collect` waits for all and writes `list<Result<T, Error>>` to the step’s `output`.
- Nested `parallel` or `map` inside a branch is a load error in v1.
### Map
```yaml
summarize_docs:
  type: map
  over: $docs                  # list<Doc>
  as: $doc                     # branch-local binding
  do: { call: summarize_one }
  max_concurrency: 5           # default 4
  output: $summaries           # list<Summary>, input order
  next: answer
```
- Each body produces one result value; how the body declares it is an open question (see Implementation plan).
- Results are collected by index, so `output` keeps input order regardless of completion order.
- Other state writes from bodies follow the same reducer rules as `parallel`.
- An empty list completes immediately with `[]`.
### Counting
Each step execution inside a branch counts toward `max_steps` and that step’s `loop` limit. Timeouts apply per step; the `parallel` or `map` step’s own `timeout` caps the whole group.
## Human input
Asking a person is an expression, `ask(...)`, usable wherever a value is expected. The engine compiles each `ask` into an implicit pause point.

A plain `ask(...)` asks the run's **caller**: whoever started the run, or resumes it. It needs no setup: the run pauses, the question comes back to the caller with the paused result (and as an `ask_pending` event on a stream), and the caller answers with `resume`. Other people are declared under `humans:` and asked by name, `ask:<name>(...)`.
### People
```yaml
humans:
  admin:
    http: https://ops.example.com/agenz/asks     # a URL is enough
  finance:
    http:                                         # or the URL plus extras
      url: https://finance.example.com/asks
      headers: { Authorization: "Bearer {{ $env.FIN_TOKEN }}" }
      timeout: 30                                 # seconds, per attempt
      retry: { attempts: 3, backoff: exponential }
  oncall:
    slack: { channel: "#ops", token: $env.SLACK_TOKEN }   # a channel plugin
  moderator:                                      # no channel: answered in code, or the run pauses
```
- `humans.<name>` is an identifier; `caller` is reserved. A person has at most one channel: the single key under their name names its kind, and what follows is its config.
- The config is the channel's own business: the file format only resolves `$env` in it (resolved values stay out of the digest, checkpoints and every API) and requires `http` to have a `url`. The channel checks the rest when the agent is created.
- `http` is built in. Other kinds (`slack`, `telegram`, `whatsapp`, `email`, a ticket queue, ...) are channel plugins the host registers, written in Python, TypeScript or Rust. An agent that declares a kind nobody registered fails its registration check (`missing channels`), unless something else answers that person: a handler in code, mocked answers, or the CLI’s terminal.
#### The `http` channel
`http: <url>`, or `url` plus optional extras named like the keyword arguments of Python’s `requests`:
| Extra | Default | Notes |
| `method` | `POST` | The body is always the `AskRequest` as JSON (so `data`, `json` and `files` are not taken) |
| `params` | none | Added to the URL’s query string |
| `headers` | none | Values may use `$env` |
| `cookies` | none | Sent as one `Cookie` header |
| `auth` | none | `[user, password]`: basic auth; other schemes go in `headers` |
| `timeout` | `5m` | One delivery attempt: seconds, a duration like `30s`, or `[connect, read]`; never past the ask’s own `timeout` |
| `allow_redirects` | `true` | |
| `verify` | `true` | `false`, or the path of a CA bundle |
| `cert` | none | Client certificate: a PEM path, or `[cert, key]` paths |
| `proxies` | none | `{ http: url, https: url, all: url }` |
| `retry` | `{ attempts: 3, backoff: exponential }` | Agenz’s own: retries after the first attempt, as for models |

The step waits for the answer in the response: a 2xx with `{"answer": <value>}`. A timed-out attempt, 408, 429, 5xx and connection errors are retried with backoff, each attempt carrying the same `Idempotency-Key: <run_id>/<ask key>` header; any other status, or a 2xx without `answer`, fails the step. When every attempt timed out, or the ask’s own `timeout` passed while waiting, the ask has timed out (below).
#### Channel plugins
A plugin has a `kind` (the key it serves), an optional `check(person)` and `ask(person, request)`:
- `person` is `{name, channel, config}`: who is asked, the kind, and their config with `$env` resolved.
- `check` runs once per person of that kind when the agent is created, and is synchronous. Raising (or returning an error, in Rust) fails creating the agent, reported at `humans.<name>.<kind>`.
- `ask` returns the answer, or delivers the question and returns `Defer` when the answer comes back later (a reply in a chat thread, a webhook), through `resume`. It is called like an ask handler (sync or async, with the call context), and an error fails the step.
- Registering a kind twice keeps the last; registering `http` replaces the built-in.
```python
class SlackChannel:                       # a plugin package exports a class like this
    kind = "slack"
    def __init__(self, client): self.client = client
    def check(self, person):
        if not person.config.get("channel", "").startswith("#"):
            raise ValueError("`channel` must start with #")
    async def ask(self, person, request):
        # Keep run_id and key with the message: the reply handler resumes with them.
        await self.client.post(person.config["channel"], request.question,
                               ref=f"{request.run_id}/{request.key}")
        return Defer()                    # resume(run_id, {key: reply}) brings the answer

desk.add_channel(SlackChannel(client))    # or agent(..., channels=[...])

@desk.channel("telegram")                 # inline: a function is the plugin's `ask`
async def telegram(person, request): ...
```
```ts
desk.channel({ kind: "slack", check(person) { ... }, async ask(person, request) { ...; return Defer; } });
desk.channel("telegram", async (person, request) => ...);   // or agent(file, { channels: [...] })
```
In Rust a plugin implements `HumanChannel` (`agenz-ports`) and is registered with `AgentBuilder::channel`. `agenz serve` and `agenz run` load no plugins: the server refuses an agent that uses a plugin kind, and the CLI asks those people in the terminal.
### Who answers
An ask goes, in order, to:
1. Code: a handler the host registers for that person, `ask("caller", fn)` for a plain `ask(...)` or `ask("admin", fn)` for `ask:admin(...)` (`@agent.ask("admin")` in Python). It wins over the person’s channel. It returns an answer or `Defer`.
2. The person’s channel, if declared.
3. Nobody: the run pauses (`Defer`), and the pending request names who it is for (`to`).

So with no host code at all, every ask to someone without a channel pauses the run.
### Syntax
```
ask(question, choices, select: one|many, min: n, max: n,
    custom: bool, timeout: duration, default: value)
ask:<name>(question, choices, ...)
```
| Argument | Type | Default | Notes |
| `question` | template string | required | Rendered with current state |
| `choices` | sum type name, or `list<T>` expression | required | Static variants or dynamic list from state |
| `select` | `one` | `many` | `one` |  |
| `min`, `max` | int | `0`, unbounded | Only with `select: many` |
| `custom` | bool | `false` | Allows a free-text answer |
| `timeout` | duration | none | Wall time waiting for the person |
| `default` | answer value | none | Used on timeout; otherwise `on_timeout` of the enclosing step |

`<name>` must be declared under `humans:` (`UnknownHuman` otherwise), and is written right after the colon, with no space.
### Answer types
| `select` | Answer type | Shape |
| `one` | `One<T> = Picked(T) | Custom(string)` | Exactly one pick, or one custom answer |
| `many` | `Many<T> = { picked: set<T>, custom: string? }` | A subset, optionally plus a custom answer |
Without `custom: true`, `One<T>` reduces to `T` and `Many<T>` to `set<T>`.
### Examples
```yaml
handle:
  type: match
  on: ask:admin("How to handle this refund?", RefundChoice, custom: true)
  cases:
    Approve: issue_refund
    Partial: issue_partial      # payload fields filled by the person
    Reject:  reply_rejection
    custom:  log_and_escalate

send:
  type: tool
  tool: send_email
  input:
    body: ask("Which draft?", $drafts)

tag:
  type: tool
  tool: add_labels
  input:
    labels: ask:moderator("Labels?", $suggested, select: many, min: 1, max: 3, custom: true)
```
### Semantics
- Each `ask` gets a stable `AskId` from its position: `<step>.<field path>.ask`, for example `send.input.body.ask`.
- When reached, the engine renders the question, builds an `AskRequest` (who it is `to`, choices, select rules, answer JSON Schema, deadline) and puts it to whoever answers it, as above.
- An answer is validated and used immediately. `Defer` checkpoints the run and returns `RunStatus::Paused` with the pending request.
- `resume(run_id, answers)` validates each answer: picks must come from the offered choices, counts must respect `min`/`max`, payload fields must type-check, and `custom` must be allowed. Any pending ask may be answered through `resume`, whoever it was for.
- Waiting time does not count toward `limits.timeout.run` or the step timeout; it counts toward `limits.timeout.wall` and the ask’s own `timeout`.
- An `ask` inside a `parallel` or `map` branch pauses only that branch. The join waits.
- Sum-type variants with payload fields are presented as forms; unit variants as plain choices. The `answer_schema` lets hosts render either without knowing the agent.
### Where asks are answered
| Context | Behavior |
| Embedded (Python, Node, Rust) | Handlers in code, then channels; otherwise the run pauses |
| `agenz run` | Answers from `--mocks`, then channels, then a prompt in the terminal (also for a channel kind the CLI has no plugin for) |
| `agenz test` | Answers from the test file’s `answers:` only; channels are never called |
| `agenz serve` | Channels (`http`; a plugin kind refuses startup); otherwise the run pauses and the ask appears on REST, AG-UI and A2A |
## Limits and timeouts
Every run, step and model attempt has an effective time limit; nothing can hang or loop forever.
```yaml
limits:
  max_steps: 50            # default 100
  on_limit: fail           # fail | end | <step_id>
  timeout:
    run: 5m                # active execution time; default 10m
    step: 60s              # default per step; default 60s
    wall: 7d               # including paused time; default 30d
  on_timeout: fail         # default for steps without their own
```
### Precedence
| Level | Applies to | Set by |
| Model attempt | One LLM call, before retry | `models.<alias>.timeout` |
| Step | All attempts and tool calls of one step | `steps.<id>.timeout`, else `limits.timeout.step` |
| Group | A whole `parallel` or `map` | That step’s `timeout` |
| Ask | Waiting for a person | `ask(..., timeout:)` |
| Run (active) | Sum of execution time, excluding pauses | `limits.timeout.run` |
| Run (wall) | Start to finish, including pauses | `limits.timeout.wall` |
### Behavior on limit
- `fail`: the run ends with `RunStatus::Failed` and the reason.
- `end`: the run ends with `RunStatus::Stopped`; current state is returned and `outputs` are returned as result.partial, not as result.output.
- `<step_id>`: control jumps there. The target must not be the step that timed out.
- On any timeout, the engine cancels the in-flight operation. Host callbacks receive cancellation through `Cx.cancel` and must stop promptly; a callback still running 5 s after cancel is abandoned and its result discarded.
### Stop reasons
`result.meta.stopped_by` is one of `max_steps`, `loop:<step>`, `timeout:<step>`, `timeout:run`, `timeout:wall`, `cancelled`, or null.
Durations are written as `500ms`, `30s`, `5m`, `2h`, `7d`.
## Models and gateways
Steps name a model alias; aliases name a gateway and a model; gateways name an adapter. Switching providers is a YAML change.
```yaml
gateways:
  cf:
    adapter: cloudflare_ai_gateway
    config:
      account_id: $env.CF_ACCOUNT_ID
      gateway_id: support-prod
      provider: anthropic
      api_key: $env.ANTHROPIC_API_KEY
  openrouter:
    adapter: openrouter
    config: { api_key: $env.OPENROUTER_API_KEY }
  local:
    adapter: openai_compatible
    config: { base_url: "http://localhost:8000/v1" }
  internal:
    adapter: custom
    handler: company_llm_proxy

models:
  smart:
    gateway: cf
    model: claude-sonnet-5-5
    params: { temperature: 0.2, max_tokens: 2048 }
    timeout: 45s
    retry: { attempts: 2, backoff: exponential }
    fallback:
      - { gateway: openrouter, model: anthropic/claude-sonnet-5-5 }
  fast:
    gateway: openrouter
    model: anthropic/claude-haiku-5-5
```
### Built-in adapters
| Adapter | Wire format | Required config |
| `openai_compatible` | OpenAI Chat Completions | `base_url`; `api_key` optional |
| `anthropic` | Anthropic Messages | `api_key` |
| `openrouter` | OpenAI-compatible preset | `api_key` |
| `cloudflare_ai_gateway` | Routes to an upstream provider | `account_id`, `gateway_id`, `provider`, provider key |
| `custom` | Host function | `handler` |
Exact endpoint fields for Cloudflare and OpenRouter are to be confirmed against their current docs during implementation.
### Normalized request and response
All adapters map one shape: `ChatRequest { model, messages, tools, response_format, params }` and `ChatResponse { message, usage, finish }`. Messages hold parts: text, tool call, tool result.
### Capabilities
Each adapter reports `Caps { tools, json_schema, vision, streaming }` per model. At load, a step using `response` requires `json_schema`, and a step with `tools` requires `tools`. Unknown models are assumed capable, with a warning.
### Retry and fallback
1. Try the primary target up to `retry.attempts + 1` times. Retry on timeout, 429, 5xx and connection errors; never on 4xx other than 429.
2. Honor `Retry-After` when present, capped at the remaining step time.
3. On exhaustion, try each `fallback` target in order with the same retry policy.
4. All of it runs within the step’s `timeout`.
### Usage
Token counts and cost, when the gateway reports them, accumulate into `result.meta.usage` and appear on trace spans.
## Host interface
The host supplies all side-effecting code through one Rust trait, `Host`, so each language binding implements a single callback table. The YAML declares what it needs; the host registers it; the loader checks the match.
### Declaring tool contracts
```yaml
requires:
  tools:
    lookup_invoice:
      description: "Fetch an invoice by id"
      input:  { invoice_id: string }
      output: { amount: number, status: string }
    issue_refund:
      input:  { invoice_id: string, amount: number }
      output: { refund_id: string }
      side_effects: true
```
Handlers (`custom` steps) and custom adapters are collected from their uses; they need no separate declaration. People are declared under `humans:`; answering for them is optional.
### The trait
| Method | Called for | Returns |
| `call_tool(name, input, cx)` | `tool` steps and tool calls inside `llm` | JSON matching the output contract |
| `run_custom(handler, state_view, cx)` | `custom` steps | `StatePatch`: list of field writes |
| `ask_human(request, cx)` | `ask(...)`, `ask:<name>(...)`; `request.to` names who is asked | `Answer(value)` or `Defer` |
| `custom_llm(handler, request, cx)` | `adapter: custom` gateways | `ChatResponse` |
### Context Cx
Every callback receives `run_id`, `step`, `deadline`, a cancellation token and trace context. Bindings map the token to the host’s idiom: `asyncio` task cancellation in Python, `AbortSignal` in TypeScript.
### Registration check
Creating an agent (`agent("file.yaml")`) fails with a list of every missing tool, handler and custom adapter, every channel kind with no registered plugin (unless the person is answered in code), and every person the host answers for that the agent does not declare (a likely typo; `caller` is always allowed). A channel’s `check` rejecting a person’s config fails it too. A registered tool whose declared Python or TypeScript signature conflicts with the contract fails too, where the binding can introspect it.
### Validation of host results
- Tool outputs are checked against the contract. A mismatch is `HostError::InvalidOutput` and fails the step.
- `StatePatch` writes must name declared fields and type-check; each goes through its reducer.
- Human answers are checked as described in Human input.
### Threading
The core runs on a Tokio runtime owned by the binding. Host callbacks may be sync or async; sync callbacks run on a blocking pool. Bindings must not hold the host language’s global lock while the core awaits.
## Checkpoints and resume
A checkpoint holds everything needed to resume a run in another process. Two stores are built in, `memory` and `sqlite`; any other store implements `CheckpointStore` in the host.
### Configuration
```yaml
checkpoints:
  store: sqlite              # memory (the default) | sqlite | host
  path: $env.AGENZ_DB      # sqlite only; default agenz.db, created if missing
  retention: 30d             # delete completed runs after
```
- Without `checkpoints:`, runs are kept in memory. A paused run can be resumed by the same process, which is enough for a demo, a test or a single request handler.
- `sqlite` without `path` uses `agenz.db` in the working directory (next to the config file for `agenz serve`). A missing file and its missing directories are created.
- The host may override it: `agent("a.yaml", checkpoints="sqlite:///runs.db")`, `checkpoints="sqlite"` (that is, `agenz.db`) or `checkpoints=MyStore()`.
### When the engine saves
- Before putting an `ask(...)` to anyone, and again on `Defer`.
- After every step when the store is not `memory` (configurable later; always-on in v1).
- On terminal status.
### Contents
| Field | Purpose |
| `schema_version` | Checkpoint format version, starting at 1 |
| `agent` | Name, version, digest of the program |
| `run_id`, `version` | Identity and optimistic-concurrency counter |
| `input`, `state` | Run input and typed state |
| `cursor` | Current step, call stack, and per-branch cursors and buffered writes for an open fork |
| `visits`, `steps_executed` | Loop and step counters |
| `active_time`, `started_at` | For run and wall timeouts |
| `pending` | Outstanding `AskRequest`s, with branch index |
### Concurrency
`save(cp, expected_version)` is compare-and-set. If the stored version differs, it fails with `Conflict`, so two workers cannot resume the same run.
### Compatibility
Resuming checks the program digest. A mismatch fails with `IncompatibleCheckpoint`, unless the host passes `allow_upgrade=True` and the new program’s state types, step ids on the cursor and pending ask ids are all still valid.
### Built-in stores
| Store | Durability | Concurrency | Notes |
| `memory` | Process lifetime | One process | Default. `validate` warns if the agent can pause |
| `sqlite` | File | Many processes, one machine | WAL mode; one table `runs(run_id PK, agent, status, version, updated_at, body JSON)` |
## Runtime API, bindings and events
Every binding exposes the same five operations on an agent: load, register, run, stream, resume. Names follow each language’s conventions; semantics are identical.
### Python
```python
from agenz import agent, Defer

support = agent("support.agenz.yaml")      # runs in memory; checkpoints="sqlite" to share

@support.tool("lookup_invoice")
async def lookup_invoice(invoice_id: str) -> dict: ...

@support.step("load_customer")
async def load_customer(state) -> dict:      # field -> value writes
    return {"customer": await db.customer(state["customer_id"])}

@support.ask("review_queue")                 # answers ask:review_queue(...)
async def review(req):
    await queue.push(req.run_id, req.question, req.answer_schema)
    return Defer()

result = await support.run(message="refund order 123", customer_id="c1")
result.status          # "completed" | "paused" | "failed" | "stopped"
result.output          # dict of declared outputs, when completed
result.pending         # list of AskRequest, when paused
result.meta            # steps, visits, active_time, usage, stopped_by

async for ev in support.stream(message="..."):
    ...

await support.resume(run_id, {"handle.on.ask": {"Partial": {"amount": 40}}})
await support.cancel(run_id)
```
`agent(...)` also has a synchronous twin, `support.run_sync(...)`, for scripts.
### TypeScript
```ts
import { agent, Defer } from "agenz";

const support = await agent("support.agenz.yaml");   // runs in memory; { checkpoints: "sqlite" } to share
support.tool("lookup_invoice", async ({ invoice_id }) => ({ ... }));
support.ask("review_queue", async (req) => { await queue.push(req); return Defer; });

const result = await support.run({ message: "refund order 123", customer_id: "c1" });
for await (const ev of support.stream({ message: "..." })) { ... }
await support.resume(runId, { "handle.on.ask": { Partial: { amount: 40 } } });
```
`agent_swarm` is exported in both bindings and raises `NotImplemented` in v1.
### Collecting the output
Every way of running an agent ends in the same `RunResult`; the host reads the output from it.
| Field | Set when | Contents |
| `status` | always | `completed`, `paused`, `failed`, `stopped` |
| `output` | `completed` only | Exactly the declared `outputs`, type-checked |
| `partial` | `stopped` only | Declared outputs that could be computed from current state; missing ones absent |
| `pending` | `paused` only | Outstanding `AskRequest`s |
| `error` | `failed` only | Error kind, message, failing step |
| `meta` | always | Steps, visits, active time, usage, `stopped_by` |
Ways to obtain it:
| Call | Returns |
| `await agent.run(...)` | `RunResult` when the run completes, pauses, fails or stops |
| `agent.stream(...)` | Events; the last is `run_ended` carrying the `RunResult` |
| `await agent.resume(run_id, answers)` | The next `RunResult`, possibly `paused` again |
| `await agent.get(run_id)` | The latest stored `RunResult`, from any process; `None` if unknown |
| `await agent.wait(run_id, timeout=...)` | Blocks until the run reaches a terminal status, then returns its `RunResult` |
- `get` and `wait` read from the checkpoint store, so a run started in one process can be collected in another after someone resumes it there.
- `wait` polls the store in v1 (every 500 ms, configurable). Stores may implement `CheckpointStore::watch` to notify instead; `sqlite` does not in v1.
- Terminal results are kept until `checkpoints.retention` expires; after that `get` returns `None`.
### Typed outputs
`agenz codegen <file> --lang py|ts` generates host types from the agent’s `inputs`, `outputs`, declared types and tool contracts: Pydantic models for Python, interfaces for TypeScript. A generated wrapper makes `run` take typed inputs and `result.output` return the typed model, and gives each tool registration a typed signature. Without codegen, inputs and outputs are plain dicts or objects.
### Event stream
Events are a stable, versioned JSON schema shared by all bindings.
| Event | Fields |
| `run_started` | `run_id` |
| `step_started` | `step`, `branch?` |
| `token` | `step`, `text` |
| `tool_called` | `step`, `tool` |
| `state_updated` | `field` |
| `ask_pending` | `request` |
| `step_ended` | `step`, `duration_ms` |
| `run_ended` | `result` |
### Tracing
The core emits OpenTelemetry spans: one per run, one per step, one per model attempt and one per host callback. Attributes include `agenz.agent`, `agenz.step`, `agenz.run_id`, model, gateway and token usage. Prompts and state values are not recorded unless `trace_content: true` is set on the agent.
## Server mode
`agenz serve` runs agents as a standalone HTTP server on a Tokio multi-threaded runtime. It exposes a native REST API, AG-UI over SSE for user interfaces, and A2A v1.0 for other agents. The same engine runs underneath, so an agent behaves identically embedded or served.
### Why these protocols
| Protocol | For | Why |
| Native REST + SSE | Backends calling Agenz directly | Full fidelity: typed outputs, `get`, `wait`, resume by `AskId` |
| AG-UI | Chat and app frontends | Open, event-based agent-to-UI protocol over SSE: typed run, text, tool-call and state events; supported by Microsoft Agent Framework and Amazon Bedrock AgentCore |
| A2A v1.0 | Other agents and agent platforms | Linux Foundation standard for agent-to-agent tasks; JSON-RPC with SSE streaming; v1.0 frozen March 2026; its `input-required` task state maps to a paused `ask` |
Sources: AG-UI repository, Bedrock AgentCore AG-UI support, A2A specification overview, A2A one-year announcement.
MCP server mode (exposing each agent as an MCP tool) is deferred to v2.
### Running it
```bash
agenz serve --config server.agenz.yaml
```
```yaml
# server.agenz.yaml
listen: 0.0.0.0:8080
agents:
  - path: ./agents/*.agenz.yaml       # each agent served under its name
checkpoints: { store: sqlite, path: /data/runs.db }
auth:
  api_keys: $env.AGENZ_API_KEYS       # comma-separated; or
  jwt: { issuer: "https://auth.example.com", audience: agenz }
limits:
  max_concurrent_runs: 256              # server-wide
  per_agent_concurrent_runs: 64
  max_queued_runs: 1024
protocols: { rest: true, agui: true, a2a: true }
tools: { ... }                          # see Tools in server mode
```
### Native REST API
| Method and path | Does |
| `GET /v1/agents` | List served agents with name, version, digest |
| `GET /v1/agents/{agent}` | Input, output and answer JSON Schemas |
| `POST /v1/agents/{agent}/runs` | Start a run. Returns `RunResult` when it ends, or `202` with `run_id` if `?async=true` |
| `POST /v1/agents/{agent}/runs?stream=true` | Start a run and stream events as SSE |
| `GET /v1/runs/{run_id}` | Latest `RunResult` (same as `get`) |
| `GET /v1/runs/{run_id}?wait=30s` | Long-poll until terminal or timeout (same as `wait`) |
| `GET /v1/runs/{run_id}/events` | SSE event stream; resumable with `Last-Event-ID` |
| `POST /v1/runs/{run_id}/resume` | Body `{ answers: { <ask_id>: <value> } }` |
| `POST /v1/runs/{run_id}/cancel` | Cancel a running or paused run |
| `GET /healthz`, `GET /readyz`, `GET /metrics` | Liveness, readiness, Prometheus metrics |
The server publishes an OpenAPI 3.1 document at `/openapi.json`. Errors use RFC 9457 problem details.
### Native SSE stream
Each event is one SSE message: `id` is a per-run sequence number, `event` is the event type from the Runtime API section, and `data` is its JSON. Events are kept per run until it ends plus 10 minutes, so a client that reconnects with `Last-Event-ID` misses nothing.
### AG-UI
`POST /agui/{agent}` accepts AG-UI run input and answers with an AG-UI event stream over SSE.
| Agenz event | AG-UI event |
| `run_started` | `RUN_STARTED` |
| `step_started` / `step_ended` | `STEP_STARTED` / `STEP_FINISHED` |
| `token` | `TEXT_MESSAGE_START`, `TEXT_MESSAGE_CONTENT`, `TEXT_MESSAGE_END` |
| `tool_called` | `TOOL_CALL_START`, `TOOL_CALL_ARGS`, `TOOL_CALL_END`, then the tool result |
| `state_updated` | `STATE_DELTA` (JSON Patch of the changed field) |
| `ask_pending` | AG-UI interrupt carrying the `AskRequest`; the client answers on the next run input |
| `run_ended` | `RUN_FINISHED` with the output, or `RUN_ERROR` |
Exact AG-UI event and interrupt payloads are pinned to a specific AG-UI release during implementation.
### A2A
- Each agent publishes an Agent Card at `/a2a/{agent}/.well-known/agent-card.json`, generated from its name, version, inputs and outputs.
- `POST /a2a/{agent}` implements the A2A v1.0 JSON-RPC binding: send a message, stream a message, get a task, cancel a task.
- Mapping: run = task; `run_id` = task id; `paused` = `input-required` with the `AskRequest` as a data part; `completed`, `failed`, `stopped` and cancel map to A2A terminal states; outputs are a data artifact.
- Method and field names follow the A2A v1.0 specification exactly; conformance is tested against the official A2A SDK test suite where available.
### Tools in server mode
There is no in-process host code in server mode, so the `Host` trait is implemented by `agenz-tools` from configuration:
```yaml
tools:
  lookup_invoice:
    http: { method: POST, url: "https://billing.internal/lookup", timeout: 5s }
  issue_refund:
    http: { method: POST, url: "https://billing.internal/refund", headers: { Authorization: $env.BILLING_TOKEN } }
  search_docs:
    mcp: { server: "https://docs-mcp.internal/mcp", tool: search }
handlers:
  load_customer:
    http: { method: POST, url: "https://crm.internal/agenz/load_customer" }
```
- `http` tools POST the tool input as JSON and expect the output contract as JSON. Custom handlers receive the state view and return a `StatePatch`.
- `mcp` tools call a tool on a remote MCP server over Streamable HTTP.
- People are declared in each agent file (`humans:`). An ask to someone with an `http` channel is posted there; every other ask pauses the run and appears on the REST, AG-UI and A2A surfaces, with `to` saying who it is for.
- The server refuses to start if any served agent’s `requires` cannot be satisfied.
### Concurrency on Tokio
- One multi-threaded Tokio runtime; worker threads default to the CPU count.
- Each run is one Tokio task. `parallel` branches and `map` bodies are child tasks in a `JoinSet`, bounded by `max_concurrency` with a semaphore.
- Admission control: a server-wide and a per-agent semaphore. When both the run slots and the queue are full, new runs get `429` with `Retry-After`.
- Blocking work never runs on worker threads: SQLite calls use `spawn_blocking`; CEL evaluation stays on workers because it is bounded and fast.
- Cancellation: client disconnect from a non-async run cancels it unless `?detach=true`. Cancel propagates through `Cx` to gateways and tool calls.
- Graceful shutdown on SIGTERM: stop accepting, let running steps finish up to `shutdown_grace` (default 30s), checkpoint, then exit. Paused runs survive restarts with the `sqlite` store.
- v1 is single-node. Running several replicas needs a shared checkpoint store, which arrives with a Postgres store in v2.
### Security
- Every route except health checks requires an API key or a JWT bearer token. Keys can be scoped to agents.
- TLS is expected at a reverse proxy in v1; native TLS is optional through a feature flag.
- Request bodies are capped (default 1 MiB) and validated against the agent’s input schema before a run starts.
## Validation rules
Loading runs every check below and reports all failures at once, each with a code, a YAML path and a source span. Errors block loading; warnings do not.
| Code | Level | Rule |
| `Parse` | error | YAML parses, top-level keys known, `agenz: 1` |
| `UnknownStep` | error | Every `next`, case, `call`, `then`, `on_limit`, `on_timeout` and branch target exists |
| `UnknownField` | error | Every `$name` refers to a declared field, input or reserved namespace |
| `UnknownType` | error | Every type name resolves; no recursive type without indirection through `list`, `set`, `map` or `?` |
| `ReservedName` | error | No state field named `input`, `run` or `env` |
| `TypeMismatch` | error | Expressions, templates, step inputs, outputs and tool contracts type-check |
| `InvalidReducer` | error | `sum`, `max`, `min` wrap numbers; `map` keys are `string` or unit-only sum types |
| `NonExhaustiveMatch` | error | `match` and `classify` cases cover every variant, `true`/`false`, and `custom` when allowed |
| `UnboundedCycle` | error | Every cycle contains a step with `loop.max_visits` |
| `MissingReturn` | error | Every path from a `call` target reaches `return` or `end` |
| `ReturnWithoutCall` | error | `return` is not reachable from `entry` without an enclosing `call` |
| `NonCommutativeParallel` | error | Fields written by two or more branches have commutative reducers |
| `NestedParallel` | error | No `parallel` or `map` inside a branch |
| `BranchReachesEnd` | error | Parallel branches and map bodies do not reach `end` |
| `MissingCapability` | error | `response` needs `json_schema`; `tools` needs tool support |
| `AskOptionsInvalid` | error | `min`/`max` only with `select: many`; `min` ≤ `max`; `default` is a valid answer |
| `UnknownHuman` | error | Every `ask:<name>(...)` names a person declared under `humans:` |
| `PromptConflict` | error | A step's `prompt` (or `system`) is inline or in its `prompts:` file, not both |
| `OutputsMismatch` | error | Every `end` produces exactly the declared `outputs` |
| `UnreachableStep` | warning | Every step is reachable from `entry` |
| `WildcardHidesVariants` | warning | A `_` case covers variants that could be listed |
| `PausableWithMemoryStore` | warning | The file pins `checkpoints.store: memory` and the agent can pause (no warning without a `checkpoints:` block: the host chooses the store) |
| `UnknownModelCaps` | warning | Capabilities unknown for a model; assumed capable |
| `UnusedPromptFile` | warning | A `.md` file in the `prompts:` directory matches no `llm` step |
Host registration (missing tools, handlers and custom adapters; answers for undeclared people) is checked when the agent is created in the host, not by `agenz validate`, which cannot see the host.
## CLI and testing
The `agenz` binary validates, runs, draws and tests agents without any host code. Tools the CLI cannot supply are mocked; asks are mocked or prompted.
### Commands
| Command | Does |
| `agenz validate <file>` | Runs all validation rules; exit 1 on any error; `--json` for machine output |
| `agenz run <file> --input k=v ...` | Runs the agent; asks are answered in the terminal (or by `http` channels); tools must be mocked with `--mocks <file>` |
| `agenz graph <file>` | Prints a Mermaid flowchart of steps, cases, calls and loop limits |
| `agenz test <dir or file>` | Runs YAML test cases; exit 1 on any failure |
| `agenz resume <run_id> --answer <ask_id>=<json>` | Resumes a paused run from a sqlite store |
| `agenz schema` | Prints the JSON Schema of the agent file format, for editor support |
### Test files
```yaml
# tests/escalates.agenz-test.yaml
agent: ../support.agenz.yaml
input: { message: "unknown thing", customer_id: "c1" }

mock:
  steps:                         # replaces a step's model output
    route: other
    answer: "I don't know"
    critique: { pass: false, notes: "no source" }
  tools:
    lookup_invoice: { amount: 40, status: paid }
  answers:                       # replies to ask(), by AskId
    handle.on.ask: Reject { reason: "duplicate" }

expect:
  status: completed
  visited: [route, fallback]     # subset, in order
  not_visited: [issue_refund]
  visits: { check: 3 }
  stopped_by: null
  output: { reply: { contains: "sorry" } }
  state:
    tags: ["needs_review"]
```
### Rules
- Any `llm` or `classify` step without a mock in a test is an error, unless the test sets `live: true`.
- A mocked step’s value is type-checked like a real result.
- Matchers: exact value, `contains`, `matches` (regex), `size`, `any`.
- Tests run in parallel; each uses a fresh `memory` store.
### Conformance suite
The repository holds a conformance suite of agents plus test files covering every step type, reducer, limit, validation code and event. Every binding runs the same suite in CI. A binding release requires 100% pass.
## Architecture and dependency rules
Agenz is a Cargo workspace of single-purpose crates in five layers. Every dependency points down a layer, and no crate knows about anything above it. CI checks the import graph on every change, so the layering is enforced, not just documented.
<embed {'id': '.35837', 'h': 'd63577f1', 'caption': 'crate layers · 12 crates, 5 layers', 'ref': 'node/46dcd30a-9f31'}>
Arrows mean “depends on”. Boxes omit the `agenz-` prefix. Any crate may also use `agenz-model`, and `agenz-testkit` is test-only; those are not drawn. The engine talks to the outside world only through the traits in `agenz-ports`, which gateways, tools and stores implement.
### Crates
| Crate | Layer | Single responsibility | May depend on | Third-party allowed |
| `agenz-model` | Domain | Plain data: ids, types and reducer laws, `Program`, events, errors | none | serde, indexmap, thiserror, uuid |
| `agenz-ports` | Core | Traits the engine calls out through (`LlmAdapter`, `Host`, `CheckpointStore`, `Clock`) and the `Cx` context | model | async-trait, futures, tokio-util |
| `agenz-expr` | Core | Compile and evaluate `$` expressions (CEL) and templates (minijinja) | model | CEL interpreter, minijinja |
| `agenz-loader` | Application | YAML text to validated `Program`: parse, resolve types, compile expressions, run validation rules | model, expr | YAML parser |
| `agenz-engine` | Application | Execute a `Program` on Tokio: scheduling, reducers, limits, timeouts, pause and resume | model, ports, expr | tokio, futures, tracing |
| `agenz-gateways` | Adapters | Implement `LlmAdapter` for each built-in provider | model, ports | HTTP client, SSE parser |
| `agenz-tools` | Adapters | Implement `Host` from configuration: HTTP tools and handlers, MCP tools; asks to people over `http` channels | model, ports | HTTP client, MCP client |
| `agenz-stores` | Adapters | Implement `CheckpointStore` for memory and sqlite | model, ports | SQLite driver |
| `agenz` | Facade | Wire loader, engine and default adapters; the public Rust API | all crates above | none |
| `agenz-cli` | Delivery | Command-line interface | agenz | CLI argument parser |
| `agenz-server` | Delivery | HTTP server: REST, SSE, AG-UI and A2A mapping, auth, admission control | agenz | axum, tower, tokio |
| `agenz-py` | Delivery | Python binding | agenz | pyo3 |
| `agenz-node` | Delivery | TypeScript binding | agenz | napi |
| `agenz-testkit` | Test support | Fakes for every port, used in tests only | model, ports | none |
Inside `agenz-server`, modules are layered the same way: `routes` (HTTP) → `protocols` (`rest`, `agui`, `a2a`, each a pure mapping from engine events and results to wire messages) → the facade. Protocol modules never import each other or `routes`.
### Rules
1. Dependencies point down the layers only. There are no cycles between crates or between modules inside a crate.
2. Crates in the same layer never depend on each other: loader and engine are independent, and so are gateways and stores.
3. I/O happens only in adapters and delivery. The engine and loader do no network, file or database access; the loader receives source text, and the facade reads files.
4. Delivery crates depend only on the facade, never on inner crates.
5. `agenz-testkit` appears only under `[dev-dependencies]`.
6. Each crate has one reason to change. A module that takes on a second responsibility is split, and a crate that does is split into two crates.
7. Each crate may use only the third-party crates in its row. Adding one is a reviewed change to the allowlist.
### Enforcement in CI
| Check | Tool | Fails when |
| Crate layers | `layers.toml` plus a script over `cargo metadata` | An internal edge is not allowed, or a third-party crate is not on its crate’s allowlist |
| Graph review | cargo-depgraph, rendered to SVG on each PR | Never fails; reviewers see every change to the graph |
| Module cycles | cargo-modules dependency check, run per crate | A module cycle exists inside a crate |
| Python wrapper layers | import-linter layers contract | Python wrapper modules import against the layering |
| TypeScript wrapper layers | dependency-cruiser rules | TS wrapper modules import against the layering |
| Public API stability | cargo-semver-checks on model, ports and facade | A breaking API change ships without a major version bump |
The existing type sketch has one cycle: `host` and `adapters` import `Cx` from `runtime`, which imports both. Moving `Cx` into `agenz-ports` removes it.
## Implementation plan
Build in seven milestones, each ending with the conformance tests for what it adds passing. The spec and the conformance suite come first, so every later piece is built against tests.
1. Spec and suite: JSON Schema for the file format; 30 or more conformance agents with test files; `agenz schema`.
2. Loader and validator: YAML to `Program`; type resolution; CEL compile with `$` rewrite; minijinja compile; every validation rule; `agenz validate` and `agenz graph`.
3. Sequential engine: `llm`, `classify`, `match`, `tool`, `custom`, `end`; call/return; loops; limits and timeouts; reducers; `memory` store; `agenz test` with mocks.
4. Gateways: normalized request and response; `openai_compatible`, `anthropic`, `openrouter`, `cloudflare_ai_gateway`; retry and fallback; streaming; usage.
5. Human input and persistence: `ask(...)` and `ask:<name>(...)` compilation; `humans:` and `http` channels; `Defer`, `resume`, `cancel`; `sqlite` store; compare-and-set; digest checks.
6. Concurrency: `parallel` and `map` as Tokio child tasks; snapshots, buffered writes and reducer merge; join modes; per-branch pause.
7. Bindings and tracing: Python (PyO3, maturin) and TypeScript (napi-rs); host trait bridges; cancellation mapping; OpenTelemetry; `get` and `wait`; `agenz codegen` for Python and TypeScript; both bindings pass the full suite.
8. Server: `agenz-tools` (HTTP, MCP, `http` humans); `agenz serve` with REST and SSE, AG-UI, A2A v1.0; auth; admission control; graceful shutdown; OpenAPI; load test at 256 concurrent runs.
### Crate layout
Crates, layers and dependency rules are defined in Architecture and dependency rules. Milestone 2 begins by creating the workspace and the CI layer checks, so every later milestone lands inside enforced boundaries.
A type sketch of `agenz-core` exists (ids, types, expressions, program, adapters, host, checkpoint, runtime, errors) and compiles; milestone 2 splits it into the crates above.
### Open questions
1. How a `map` body declares its result: `next: return` with a `result: $field` key, or the step’s `output` field by convention.
2. Whether checkpoints after every step stay always-on for `sqlite`, or become configurable for throughput.
3. Exact Cloudflare AI Gateway and OpenRouter config fields, confirmed against current docs.
4. Whether `classify` should also accept non-LLM classifiers (embeddings, rules) in v1 or later.
