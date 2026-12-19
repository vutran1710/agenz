# Agenz v1 specification
2026-12-17 · @Vu
## Overview
Agenz is the simplest declarative agent builder: one YAML file, readable top to bottom, that starts at five lines and grows only as far as the agent needs. Underneath, one Rust engine runs every agent identically, embedded in an app or as a server, and every possible path is visible in the file. The product name is a placeholder until a final name is chosen.
### Goals for v1
- Simplest first: a working agent in five lines; every other field optional, with a default.
- Plain words for users: no type theory; named steps run in the order written unless a step says where to go next.
- Bounded by construction: every loop, step and run has a limit; unbounded loops fail to load.
- Safe by declaration: the file lists every tool the agent can call and every person it can ask.
- One engine, identical behavior in every language and in server mode.
- Testable without real model calls.
### In scope
- Rust crates for the engine, the CLI `agenz`, and the standalone server `agenz serve` (REST, AG-UI and A2A over SSE).
- Bindings: Python (PyO3) and TypeScript (napi-rs).
- Steps as a flat graph of named steps: `prompt`, `tool`, `ask`, `run`, `return`, and ready-made steps (`type: classify`, `extract`, `guard`, `reply`, `summarize`), with matching `next:` and parallel `next: [a, b]`.
- Tools by `command`, `http`, `mcp` or the app; people by `http`, `pause`, `cli` or the app, and by channel plugins (Slack, e-mail, chat apps) the app registers.
- Checkpoint stores: `memory` and `sqlite` built in; others through the app.
### Out of scope for v1
- `agent_swarm` (the name is reserved in the API).
- Agent registry, sealed or remote steps, marketplace.
- Go, Java, .NET bindings and framework adapters (FastAPI, Express).
- Nested `parallel` beyond one level; `vector_search` step.
### Terms
| Term | Meaning |
| Agent file | A YAML document describing one agent: `name`, a model and `steps` |
| Program | The validated, compiled form of an agent file |
| Host | The application embedding Agenz; provides the tools, handlers and people declared as {} |
| Run | One execution of a program, identified by a `RunId` (UUID v7) |
| Checkpoint | Serialized run state sufficient to resume in another process |
## Agent file
An agent is one YAML file, plus an optional `prompts/` folder beside it. Only `name` and one model call are required; every other field is optional and has a default.
### Smallest valid agent
```yaml
name: hello
model: anthropic/claude-haiku-5-5
steps:
  greet:
    prompt: "Say hi to {{ $input }}"
```
### Top-level fields
| Field | Required | Default | Purpose |
| `name` | yes |  | Lowercase letters, digits, dashes |
| `version` | no | none | The agent’s own version (semver); shown in traces |
| `description` | no | none | One line about the agent |
| `prompts` | no | `./prompts` if it exists | Prompt folder, or a map of prompt texts by step name |
| `model` / `models` | one of them |  | One model for all steps, or named models |
| `gateways` | no | OpenRouter, Anthropic, OpenAI from env keys | Where model calls go |
| `state` | no | inferred from step names and `save:` | How repeated writes to a field combine |
| `types` | no | none | Every record and choice shape, by name; used by `returns:`, `input:` and `choices:` |
| `tools` | no | none | Every tool the agent may call |
| `ask` | no | one person, `user` | Every person or group the agent may ask |
| `limits` | no | see Limits | Step, time and wait limits |
| `checkpoints` | no | `memory` | Where paused runs are saved |
| `steps` | yes |  | Named steps: a graph, run in the order written by default |
### Rules
- There is no format-version field. A file is read as the current format; `agenz migrate` rewrites older files when the format changes. Editors can get completion from a `# yaml-language-server: $schema=...` comment.
- There is no `inputs` field. A run's input is always one piece of text, `$run.input`, and each step receives one value, `$input`: what the user typed for the first step, otherwise what the step before it passed on (see What each step receives). Facts the app already knows (user id, email) are passed as context and read as `$context.<key>`.
- There is no `outputs` field. A run’s output is the result of the last step that ran; end with `return:` to shape it.
- There is no `entry` field. A run always starts at the first step.
- Unknown keys are a load error, with a “did you mean” suggestion.
### Four levels
Users meet features only when they need them. Docs and `agenz init` follow this order.
| Level | Adds | Example |
| 1. Prompt | `model`, one prompt step | A summarizer |
| 2. Steps and tools | several named steps, `tools`, `$` references, `type: reply` and `type: summarize` | Look up an invoice, then reply |
| 3. Decisions | `type: classify`, `type: guard`, `type: extract`, `ask`, matching in `next:` | Route a ticket, get approval |
| 4. Advanced | parallel `next: [a, b]`, `wait`, cycles, `state`, `types`, custom gateways | A research pipeline |
### Simplicity budget
A new feature may not change the Level 1 example or add a required field anywhere. A proposal that breaks this rule needs an explicit decision to break it.
### agenz init
`agenz init <name>` writes a Level 1 agent with every optional field present but commented out, each with a one-line explanation. The full reference file in the repository lists every field with its default.
## Values and state
Users write plain type words; the engine maps them to algebraic types and lawful reducers internally. Nobody needs to know the algebra to use it, and the engine still enforces it.
### Type words
| Write | Meaning | Engine type |
| `text` | Any string | `string` |
| `number` | Integer or decimal | `number` |
| `yes/no` | Boolean | `bool` |
| `{ a: text, b: number }` | A record | record |
| `list of T` | Ordered list | `list<T>` |
| `one of [a, b, c]` | One of fixed choices | sum type, unit variants |
| `one of:` with `- name: { fields }` items | A choice that can carry fields | sum type with payloads |
| `T?` | May be missing | optional |
| A name from `types:` | That shape | named type |
No inline types. Every record or choice shape is defined once, by name, under `types:`. `returns:`, `input:` and `choices:` take only a type word (`text`, `yes/no`, `list of text`) or a type name; `list of` follows the same rule, so it’s `list of Finding`, never `list of { … }`. Inside `types:`, a definition may use braces for its own fields and for a choice’s fields.
### State fields
Every step’s result is saved under the step’s name (`$invoice`), or under `save: x` when the step sets it. Steps are the only thing that changes state. By default a field keeps the latest value written. Declare it under `state:` only to combine writes differently:
| Write | Repeated writes | Engine reducer | Parallel writes |
| `text`, `number`, any type (default) | Latest value replaces | `last` | not allowed |
| `list of T` | Each value is appended | `append` | allowed; merged in input order |
| `unique list of T` | New values added, duplicates ignored | `union` | allowed |
| `total` | Numbers are added | `sum` | allowed |
| `highest` / `lowest` | Keeps the max / min | `max` / `min` | allowed |
- Parallel branches buffer their writes and merge them at the join, in branch or input order, so results are the same on every run.
- A field that keeps only the latest value cannot be written by two parallel branches. The load fails with a plain message: “`answer` is written by two parallel steps and would keep only one. Use `list of text` to keep both.”
- Saving a list into a list field adds each item, so a step that returns `list of Finding` with `save: findings` appends all of them.
### Types
```yaml
types:
  Review: { ok: yes/no, notes: text }
  Refund:
    one of:
      - approve
      - partial: { amount: number }
      - reject: { reason: text }
```
A choice value is written `approve` or `{ partial: { amount: 40 } }`. In `next:` cases, `approve` and `partial` match those choices, and the picked choice’s fields are then available as `$refund.partial.amount`. In expressions, `$refund.partial` is true when that choice was picked.
### Reserved names
State fields and steps may not be named `input`, `context`, `run`, `env`, `result` or `end`.
## Expressions, templates and prompts
One reference syntax, `$name`, works everywhere a value is read: `match:`, `with:`, `check:` and prompts.
### References
| Reference | Resolves to |
| `$input` | What this step received: what the user typed for the first step, otherwise what the step before it passed on |
| `$run.input` | What the user typed, from any step |
| `$context.key` | A fact passed by the app or server; missing keys read as empty |
| `$field`, `$field.a.b` | A state field, and paths into it |
| `$run.id`, `$run.steps`, `$run.runs.<step>` | Run metadata |
| `$env.X` | An environment variable |
### Conditions
- `match:`, `check:` and values in `with:` use CEL underneath, with `$` references rewritten before compiling.
- Plain-word operators are accepted and preferred: `not`, `and`, `or`. They avoid YAML quoting problems (`!$x` at the start of a value is a YAML error).
- Helpers: `has($context.email)` (value present), `first_of($a, $b)` (the first value present), `size($list)`, `contains`, `startsWith`, `matches`.
- Expressions compile at load. A `$` reference to a name that is neither a step, a saved field nor declared state fails `validate`. Paths inside untyped values (tool results) are checked when the step runs.
### Templates
Prompt text and string values use minijinja: `{{ $x }}`, `{% if $x %}…{% endif %}`, `{% for x in $list %}…{% endfor %}`, filters such as `truncate(2000)`. Non-text values render as compact JSON.
### Prompts
A step’s own `prompt:` is always the instruction text itself, never a file path. A step with no action and no `match:` is a prompt step whose text is found by its name:
```yaml
prompts: ./prompts          # a folder (default: ./prompts if it exists), or…
# prompts:                  # …inline texts keyed by step name; not both
#   draft: "Write a report on {{ $input }}"

steps:
  plan:                     # text from prompts/plan.md
    returns: Plan
  review:
    prompt: "Review: {{ $plan }}"   # inline instruction
```
| File | Used for |
| `prompts/_system.md` | System prompt for every prompt step |
| `prompts/<step>.md` | Prompt for the step with that name |
| `prompts/<step>.system.md` | System prompt for that step only |
| `prompts/partials/*.md` | Shared text, pulled in with `{% include "partials/x.md" %}` |
- A step with no action, no `match:` and no prompt found is a load error naming both fixes.
- Prompt files contain text only; model, `returns` and other settings stay in the YAML.
- Prompt files are part of the agent: they count toward its digest, so editing one makes stale checkpoints incompatible, as editing the YAML does.
### Config values
A config value that is exactly `$env.X` is replaced at load; a missing variable is a load error. Inside strings use `{{ $env.X }}`.
## Steps
`steps` is a map from step name to step: a graph written as an adjacency list. There is no nesting. Each step does one thing, then names where the run goes next.
```yaml
steps:
  topic:
    type: classify                   # a ready-made step: sorts $input
    next:                            # the cases are the categories
      billing: [invoice, history]    # parallel
      tech: reply
      other: reply
  invoice:
    tool: lookup_invoice
    with: { customer_id: $context.customer_id }
    next: decide
  history:
    tool: search_docs
    with: { query: "refunds for {{ $context.customer_id }}" }
    next: decide
  decide:                            # reads both results, so it waits for both
    ask:
      billing_lead: "Refund {{ $invoice.amount }}?"
    choices: yes/no
    next: reply
  reply:
    prompt: "Answer: {{ $run.input }}"
```
### Step names
- The key is the step’s name. Names are unique within the agent; duplicate keys are a load error, never silently merged.
- Step order is the order written. The loader preserves it; the first step is where a run starts.
- The name is used everywhere: as the default `save:` field (`$invoice`), for prompt files (`prompts/invoice.md`), in `next:`, in tests, traces, ask ids and `agenz graph`.
- Names are short. Every name an agent declares (steps, state and `save:` fields, type fields, choices, classify categories, tools and people) is `snake_case`: lowercase letters and digits, words joined by `_`, starting with a letter, at most 3 words and 24 characters. Type names follow the same limits in PascalCase (`RefundRequest`). The agent's `name`, model and gateway names, `$context` keys and literal values in `next:` cases are not covered. A longer name is a load error (`InvalidName`) that says the limit.
### Actions: one per step
| Key | Does | Key fields |
| `prompt` | Calls the model with this instruction | `system`, `model`, `tools`, `max_tool_rounds`, `returns` |
| none | Calls the model with the step’s text from `prompts:` | as `prompt` |
| `tool` | Calls a declared tool | `with` |
| `ask` | Asks declared people, each with their question: `ask: { billing_lead: "Refund?" }` | `choices`, `pick`, `allow_other`, `timeout`, `default` |
| `run` | Calls a handler in the app, or an HTTP endpoint in server mode | `with` |
| `return` | Ends the run with this value as output | a value or record |
A step with `type:` is a ready-made step instead: see Ready-made steps. A step with no action and a `match:` is a routing step: it only decides where to go. A step with no action but `say:` hooks only tells people something and passes on what it received (Telling people). A step with no action, no `match:`, no hooks and no prompt found is a load error.
### What each step receives
Steps form a pipeline: each step receives one value, `$input`, and passes one value on to the step after it.
- A step's output is passed on whole, once the step has ended; streamed tokens are events for watchers, never a step's input.
- The first step receives what the user typed. What the user typed stays readable anywhere as `$run.input`.
- A step that only decides passes on what it received: a routing step (`match:` alone), `type: classify` and `type: guard`. Their decision is their result (`$topic`, `$screen`) and picks the edge, but the step after a guard sorts the message, not the verdict.
- A step with only `say:` hooks passes on what it received. Hooks never change what a step passes on.
- An `ask` step passes on the answer; an answer in the person's own words (`allow_other`) is passed on as the text itself, while `$<step>` keeps `{other: …}`.
- Every other step passes on its result.
- A step skipped by `on_error: skip` passes on what it received; an `on_error:` step receives what the failing step received.
- Each branch of `next: [a, b]` receives what the forking step passed on. A join has no single previous step, so it receives nothing, and so does every step it passes that on to (a routing step, a step with only hooks, `classify`, `guard`, `on_error: skip`, an `on_error:` step). Reading `$input` in any of them is a load error (`JoinInput`): read the branches by name (`$a`, `$b`).
- Defaults use it: a ready-made step works on `$input` unless `from:` says otherwise, and a `tool` step with no `with:` sends `$input` when the tool's `input:` has a required field. A tool whose input has no required field is sent `{}`.
- `$input` is typed: after `type: extract` it is the record, so `$input.order_id` is checked at load. When the steps that lead into a step pass on different types, `$input` there is untyped.
```yaml
steps:
  screen:
    type: guard                       # receives the message, passes it on
    next:
      safe: order
      unsafe: { to: end, say: { user: "I can't help with that." } }
  order:
    type: extract                     # fills Order from the message
    returns: Order
    next: lookup
  lookup:
    tool: find_order                  # no `with:`: sent the Order
```
### Fields any step may have
| Field | Default | Purpose |
| `next` | the next step written | Where to go after this step; see Flow |
| `match` | the step’s own result | The value `next:` cases are matched against |
| `save` | the step name | Field that receives the result |
| `wait` | `all` | For results from parallel branches: `all`, `first`, or a list of step names to wait for |
| `check` | none | Validates values before the step runs, e.g. `$invoice.amount: number > 0` |
| `timeout` | `limits.step_timeout` | Time limit, retries included |
| `on_error` | `fail` | `fail`, `skip` (continue to `next` with an empty result), a step name, or `{ to: step, say: { … } }` |
| `say_before`, `say` | none | Tell people something once the step has its input, or after it succeeds: `{ person: message }` (Telling people) |
### Prompt steps
```yaml
review:
  prompt: "Is this reply correct and polite? {{ $reply }}"
  system: Be strict.
  model: fast                     # with named models
  tools: [lookup_invoice]         # the model may call these itself
  returns: Review                 # a type name; structured output, validated; default text
```
- `tools:` may also give the model people to ask or tell: `ask.customer` (or `ask`, the model naming who) and `say.customer` (or `say`). See The ask and say tools.
- With `returns:`, the engine checks the model's final answer against the type, not the prompt. An answer that does not fit is shown back to the model with what is wrong, and it is asked again, twice at most; then the step fails (`InvalidOutput`). The same holds for the answers of `classify`, `extract` and `guard`. There is no setting for it, and mocked answers are never asked again.
Tool results are untyped. They are saved as returned. Data is validated where it is used: by the next tool’s declared `input`, by `check:`, or by `returns:`. Reading a missing path is a step error with a clear message.
### Output
The run’s output is the result of the last step that ran. A `return` step ends the run with exactly its value. `validate` warns when different ends produce results of different shapes, and when a run can end right after a tool with `confirm:`.
## Ready-made steps
A ready-made step does a common job with a prompt that is fixed inside Agenz: the author names the job with `type:` and gives no instructions. `agenz explain <file> <step>` prints the exact prompt and questions.
```yaml
steps:
  screen:
    type: guard
    next: { safe: topic, unsafe: refuse }
  topic:
    type: classify                   # unsure counts as the last case
    next:
      charged_twice: order
      never_arrived: order
      damaged: order
      off_topic: refuse
```
- `type:` is one of `classify`, `extract`, `guard`, `reply`, `summarize`. An unknown type is a load error with a “did you mean”.
- A ready-made step has no action key: `prompt`, `system`, `tool`, `run`, `return` or `classify` on it is a load error. On a ready-made step, `ask:` is the setting below, not the `ask` action.
- Fields any step may have (`next`, `match`, `save`, `wait`, `check`, `timeout`, `on_error`, `say_before`, `say`) work as on any step; a `classify` step has no `match:`, since its cases are its categories.
### Settings
| Setting | Types | Meaning | Default |
| `from:` | all | The one value the step works on: a single `$` reference, no template. Non-text values reach the model as compact JSON; a missing one as empty text, except on `guard`, where a missing path fails the step | `$input`, what the step received |
| `using:` | reply | The facts the reply may use: a `$` reference or a list of them | none |
| `ask:` | extract | Who is asked for a required field the value doesn't give: a declared person | nobody: the step fails |
| `language:` | extract | The language of the question a person sees: a code such as `vi`, `fr`, `pt-BR` | English |
| `model:` | all | A name from `models:`, as on a prompt step | the agent's model |
| `min_confidence:` | classify | Below this, the model counts as unsure and the result is the last case | `0.6` |
| `returns:` | extract (required) | The record type to fill | none |
| `length:` | summarize | `short`, `medium` or `long` | `short` |
### The types
**`classify`** sorts the value into one of its `next:` cases.
- The cases are the categories, names only; `_` is not allowed. A case's target is a step, `end`, a parallel list, or `{ to: … }`. The model sees only the value and the category names.
- Result: the category name (`$topic` is `"damaged"`).
- The model decides alone, in one call. Below `min_confidence`, the result is the last case. An unsure message is usually a vague one, not an off-topic one: make the last case `unclear` and route it to a step that asks for what is missing, and keep a separate case (`off_topic`) for what the agent does not handle.
- It never asks: `ask:` and `language:` on a classify step are load errors.

**`extract`** fills `returns:`, a record type, from the value.
- The model sees the value and the type's field names and types. Optional fields it can't fill stay empty.
- For each required top-level field it can't fill, in field order, the step asks the `ask:` person “What is the <field in words>?” (`What is the order id?`), free text, with the value quoted under it. The model reads that one field from the answer. After 2 answers that don't fit, or without `ask:`, the step fails naming the field, and `on_error:` decides. A required field missing inside a nested record fails the step without asking.
- Result: the filled record, validated against the type.

**`guard`** decides whether the value is safe to act on: prompt injection or attempts to change the agent's rules, abuse, and requests for someone else's private data.
- Result: `safe`, or `{ unsafe: { kind: injection | abuse | private_data } }`, so `next:` has the cases `safe` and `unsafe`, and `$screen.unsafe.kind` says why. It never asks.
- Empty text is `safe` without a model call. A model verdict that is neither `safe` nor `unsafe` with a known kind fails the step: nothing passes as safe by default.

**`reply`** answers its value (`from:`, default `$input`), using only the `using:` facts, briefly, in the language the message is written in. The model gets the facts first and the message as one JSON string, so a message cannot pose as facts. When the facts don't answer it, it says so rather than inventing. Result: text; tokens stream as `token` events. It never asks.

**`summarize`** shortens the value: `short` is one or two sentences, `medium` a paragraph, `long` a few paragraphs. Result: text (empty text gives empty text, without a model call). It never asks.
### What the engine does
- A ready-made step is one step: `step_started` and `step_ended` under its own name, counted once toward `max_steps`, its result saved under its name (or `save:`).
- Asks use the ordinary machinery: the request names the step, `to:` is the `ask:` person and `kind` is `ask`. An extract step's asks are keyed `<step>.<field>`, then `<step>.<field>.2`.
- With `language:`, one model call translates the fixed question before the first ask. The quoted value is shown as written. Mocked tests skip the translation and ask in English.
- A paused ready-made step keeps what it learned (the model's results, the answers, how many asks it made) in its checkpoint, so a resumed step repeats no model call.
- The model's reply is constrained with a response format where the gateway supports it, so `classify`, `extract` and `guard` need models with structured output (`MissingCapability` otherwise).
## Flow
After a step, the run follows its `next:`. Without `next:`, it goes to the next step in the order written, and after the last step the run ends. Simple agents therefore need no `next:` at all.
### Forms of next
| Form | Means |
| `next: reply` | Go to one step |
| `next: [a, b]` | Run `a` and `b` in parallel |
| `next: end` | End the run; the output is this step’s result |
| `next:` a map of cases | Match a value and go where its case says |
### Matching
```yaml
editor:
  ask: { editor: "Publish this report?" }
  choices: EditorDecision        # defined under types:
  next:                         # matches the step's own result
    approve: publish
    revise: draft               # $editor.revise.notes is available in draft
    reject: rejected

review:                         # routing step: no action
  match: [$fact_check.ok, $style_check.ok]
  next:
    "no, _": research    # research reads $fact_check.gaps
    "yes, no": draft
    "yes, yes": editor
```
| Pattern | Matches |
| A choice name (`approve`) | That choice of a `one of` result, or that `type: classify` category |
| `other` | A free-text answer, when the ask has `allow_other` |
| `yes` / `no` | A yes/no value; `true` / `false` are accepted too |
| A literal (`"gold"`, `3`) | That exact value |
| `_` | Anything; the fallback |
| `"a, b"` | Several values at once, when `match:` is a list |
- Cases are tried top to bottom; the first match wins.
- Matching must be exhaustive: every possible value is covered, or there is a `_`. A missing case fails `validate` and names it.
- A case’s target is a step, `end`, or a parallel list `[a, b]`; written `{ to: step, say: { … } }`, it also tells people something when the run takes it (Telling people). On a `type: classify` step the cases are the categories.
- `match:` defaults to the step’s own result. Set it to match anything else: `match: $review.ok`, `match: has($context.email)`.
- YAML 1.1 parsers read `yes:` and `no:` keys as booleans. The engine uses a YAML 1.2 parser, and accepts either form.
### Parallel branches
- `next: [a, b]` (or a case target list) starts parallel branches. Each branch runs its own chain of steps with a snapshot of state, and delivers its results when it finishes. Nothing is cancelled because another branch finished first.
- The consumer decides how long to wait. A step that reads results from parallel branches waits according to its own `wait:`:
  - `all` (default): until every result it reads exists.
  - `first`: until any one of them exists. The others read as empty; `has($x)` tells which arrived, and `first_of($a, $b)` picks whichever did.
  - a list of step names: until those exist, whatever else is still running.
- A step reached by several branches runs once, not once per branch.
- Results nobody reads block nothing. Those branches keep running, and their writes merge when they finish.
- A branch that fails makes every step waiting on its result fail too, unless the failed step had `on_error: skip`, which delivers an empty result.
- Writes from parallel branches merge in branch order. A field that keeps only the latest value cannot be written by two branches (Values and state).
- `validate` checks that what a step waits for can actually arrive on every path that reaches it, so a step never waits forever.
- Parallel branches may nest one level: a branch may start its own parallel branches.
```yaml
fast_answer:
  prompt: "Answer briefly: {{ $run.input }}"
  model: fast
  next: reply
smart_answer:
  prompt: "Answer carefully: {{ $run.input }}"
  model: smart
  next: reply
reply:
  wait: first                   # use whichever answer is ready first
  return: { answer: first_of($fast_answer, $smart_answer) }
```
### Cycles
Any edge back to an earlier step makes a cycle. A cycle needs no marked step: `limits.max_steps` bounds every run, loops included, and `limits.on_limit` decides whether reaching it fails or stops the run. To leave a cycle sooner, route on `$run.runs.<step>`, how many times a step has run so far:
```yaml
review:
  prompt: "Is this reply correct and polite? {{ $reply }}"
  returns: Review
  match: [$review.ok, $run.runs.reply < 3]
  next:
    "yes, _": send
    "no, yes": reply            # rewrite: three replies at most
    "no, no": send
```
### What agenz graph shows
The file already is the graph. `agenz graph` draws it as a Mermaid flowchart: the default edges, case labels, parallel groups and joins, and whom each step and edge tells. Agents give the same text from code: `agent.graph()`.
## Asking people
People are declared like tools: a top-level `ask:` block names each person or group and how to reach them, and steps can only ask someone listed there.
### Declaring who can be asked
```yaml
ask:
  admin:
    http: { url: https://ops.internal/approvals }   # POSTs the question
  mod:
    slack: { channel: "#moderation", token: $env.SLACK_BOT_TOKEN }   # a channel plugin
  billing_lead:
    email: billing-leads@example.com                # a channel plugin
  customer: {}                                      # the app delivers it
  anyone: pause                                     # pause; answer via API, AG-UI or A2A
  me: cli                                           # ask in the terminal
```
Without an `ask:` block there is one implicit person, `user`: the terminal when run from the CLI, a paused run in the server, the app’s registered handler when embedded.
| Channel | Delivers | Answer comes back through |
| `http` | POST of the question and answer schema | The response (`{"answer": …}`), or the resume API, called by the receiver |
| `{}` | The app’s registered handler | The app calls `resume`, or answers inline |
| `pause` | Nothing; the run pauses | REST resume, AG-UI interrupt reply, A2A message |
| `cli` | A terminal prompt | The terminal |
| any other kind (`slack`, `email`, …) | A channel plugin the app registers | The plugin: its answer, or the resume API |
`http`, `{}`, `pause` and `cli` are built in. Every other kind is a channel plugin (below). An agent that uses a kind nobody registered fails to start, unless code answers that person.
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
| `retry` | `{ attempts: 3, backoff: exponential }` | Retries after the first attempt, as for models |

A 2xx response with `{"answer": <value>}` answers at once. Any other 2xx means the receiver took the question: the run pauses, and the receiver answers through the resume API. A timed-out attempt, 408, 429, 5xx and connection errors are retried with backoff, each attempt carrying the same `Idempotency-Key: <run_id>/<ask key>` header; any other status fails the step.
#### Channel plugins
A plugin has a `kind` (the key it serves), an optional `check(person)` and `ask(person, request)`:
- `person` is `{name, channel, config}`: who is asked, the kind, and their config with `$env` resolved.
- `check` runs once per person of that kind when the agent is created, and is synchronous. Raising (or returning an error, in Rust) fails creating the agent, reported at `ask.<name>.<kind>`.
- `ask` returns the answer, or delivers the question and returns `Defer` when the answer comes back later (a reply in a chat thread, a webhook), through `resume`. It is called like a person handler (sync or async, with the call context), and an error fails the step.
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

support.add_channel(SlackChannel(client))  # or agent(..., channels=[...])

@support.channel("telegram")              # inline: a function is the plugin's `ask`
async def telegram(person, request): ...
```
```ts
support.channel({ kind: "slack", check(person) { ... }, async ask(person, request) { ...; return Defer; } });
support.channel("telegram", async (person, request) => ...);   // or agent(file, { channels: [...] })
```
In Rust a plugin implements `HumanChannel` (`agenz-ports`) and is registered with `AgentBuilder::channel`. `agenz serve` and `agenz run` load no plugins: the server refuses an agent that uses a plugin kind, and the CLI asks those people in the terminal.
#### Who answers
An ask goes, in order, to:
1. Code: a handler the app registers for that person (`@support.person("admin")`). It wins over the person’s channel, and returns an answer or `Defer`.
2. The person’s channel.
3. Nobody: the run pauses, and the pending request names who it is for (`to`).

A person declared `{}` needs a handler: without one the agent fails to start. The implicit `user` has no channel, so without a handler its questions pause the run (the CLI asks in the terminal).
### Asking in a step
```yaml
refund:
  ask:
    billing_lead: "Refund {{ $invoice.amount }} for invoice {{ $invoice.id }}?"
  choices: Refund               # a type name, or yes/no
  pick: one                     # one (default) | many
  min: 1                        # only with pick: many
  max: 3                        # only with pick: many
  allow_other: true             # optional free-text answer; default false
  timeout: 24h                  # optional
  default: reject               # optional; used on timeout
  next:
    approve: full_refund
    partial: partial_refund
    reject: reply
    other: reply                # required when allow_other is true
```
- `ask:` maps each person to their question, a template. `question:` is gone: it is a load error that shows this form.
- Answer shape: `pick: one` gives one choice, or `{ other: text }` when `allow_other` is set. `pick: many` gives `{ picked: […], other: text? }`.
- Several people: `ask: { admin: "…", mod: "…" }`, each with their own words, and `need: any` (first answer wins, default) or `need: all` (every one must answer; the result is a record keyed by person).
- Short form inside any value: `with: { body: ask.customer("Which draft?", $drafts) }`.
- Timeout without default: the step fails, and `on_error` decides.
### Confirming tool calls
```yaml
tools:
  issue_refund:
    confirm: admin                          # default question names the tool and arguments
    # confirm: { admin: "Refund {{ $amount }}?" }
```
The person is asked before every call. A “no” skips the call, and the step’s result says it was declined.
### The ask and say tools
An ask is `ask(who, question, choices?)`. An `ask:` step writes all three in the file. A prompt step can instead let its model write the question, as a tool:
```yaml
clarify:
  prompt: |
    You can't tell what went wrong with the order. Ask the customer for details,
    then reply with their problem in one sentence.
  tools: [ask.customer]           # or [ask]: the model also picks who
  next: topic
```
- `ask.customer` gives the model a tool `ask_customer` with input `{ question, choices?, pick?, allow_other? }`; bare `ask` gives `ask` with a `who` among the declared people. `choices` are the answers to pick from (none: a free-text answer), `pick` is `one` (default) or `many`, and `allow_other` lets the person answer in their own words besides the choices (default no).
- A call pauses the step as a tool's `confirm:` does: the request is keyed `<step>.ask.<n>` (the step's n-th ask call; its ask id is `<step>.ask`), goes to the person's channel, and the answer is checked as an `ask:` step's is. The answer is the call's result, and the model goes on from there. Its final reply is the step's result, and the next step's `$input`.
- A call with a missing question, an unknown person or a bad option goes back to the model as an error result.
- `say.customer` gives `say_customer` with input `{ message, metadata? }` (bare `say` adds `who`). The person is told as a `say:` hook tells them (`hook` is `tool`); the call's result is `delivered`, and the run does not pause.
- Mocked runs answer a tool's ask from `mock.people` by its key (`clarify.ask.1`) or its ask id (`clarify.ask`).
### What the engine does
- Each ask is identified by its step name (an ask tool's call by `<step>.ask.<n>`), used for checkpoints, tracing and `resume`.
- The engine renders the question, builds a request with the choices and a JSON Schema of valid answers, and hands it to the channel.
- If the answer is not immediate, the run is checkpointed and returns `paused` with the pending request.
- `resume` checks the answer against the schema: picks must come from the offered choices, counts must respect `min` and `max`, fields must match, and free text needs `allow_other`.
- Waiting time counts toward `limits.wait_timeout` and the ask’s own `timeout`, not toward working time.
- An ask inside a parallel branch pauses only that branch; steps that read that branch’s results wait for it.
### Telling people
`say` tells people declared under `ask:` (or `user`) something and goes on at once; nothing is answered. It is a hook: it rides on a step that does work, or on an edge, never a step of its own.
```yaml
steps:
  approval:
    ask: { bill_leader: "Refund {{ $order.amount }} USD for order {{ $context.order_id }}?" }
    choices: Decision
    next:
      approve: refund
      reject: { to: end, say: { customer: "No refund: {{ $approval.reject.reason }}" } }
  refund:
    tool: issue_refund
    with: { order_id: $context.order_id, amount: $order.amount }
    say_before: { customer: "Refunding {{ $order.amount }} USD now." }
    say:
      customer: "Refunded {{ $refund.amount }} USD. Reference {{ $refund.refund_id }}."
      bill_leader: { message: "Refunded order {{ $context.order_id }}.", metadata: { refund_id: $refund.refund_id } }
```
- The value maps each person to a message, a template; or to `{ message, metadata }`, where `metadata` is any value (it may read results) sent with the message. Every person must be declared: `UnknownPerson`.
- `say_before:` goes once the step has its input, before its action (for an `ask:` step, before the question goes out). `say:` goes after the step succeeds, and its messages can read the step's own result (`$refund`). A case target or an `on_error:` target written `{ to: step, say: { … } }` tells as the run takes that edge, after the step's own `say:`; an `on_error:` edge's messages go as the target step starts. An `on_error:` edge is taken when the step failed, so its messages see the state before the step: reading what the step would have saved is a load error.
- Order within a step: `say_before:`, the action, `say:`, the edge's `say:`, then the next step. Within one map, people in the order written.
- A step whose action fails sends no `say:`; with `on_error: skip` neither, but the case it then takes (for its null result, even one that ends the run) still tells. Hooks never change a step's result or what it passes on.
- A message after the action that is not delivered (its channel fails, or the step's `timeout` runs out while it is being told) keeps the action's result, saved; then `on_error` decides: `fail` fails the run, `skip` goes on as decided without the message, a step goes there with its edge's `say:`, receiving what the step received. A `return:` step is no exception. If an `on_error:` edge's own message cannot be rendered, the run fails with the step's error, that message's error noted in it.
- A step with only hooks (no action) passes on what it received, for the rare message tied to no work. `say: x` with `message:` is gone: it is a load error that shows the hook form.
- Delivery: the person's channel, then a `said` event in the run's stream once the message is delivered. `http` POSTs `{ "type": "say", "key", "run_id", "step", "to", "message", "metadata", "hook" }` with the channel's extras and retries (`Idempotency-Key: <run_id>/<key>`), and a status that is not 2xx fails the step; a channel plugin's optional `say(person, request)` gets the person and the request, and an error fails the step. For `say:` and an edge's `say:` the action has already run and is not undone. A message that fails to deliver emits no `said` event. For `pause`, `{}`, `cli` and the implicit `user` the event is the delivery: `agenz run` prints it, and an app shows it from the stream.
- `hook` is `before`, `after`, `edge` or `tool`. `key` is `<step>#<n>.<hook>.<person>` (`<step>#<n>.<branch>.<hook>.<person>` in a branch; a say tool's is `<step>#<n>.tool.<k>.<person>`; an `on_error:` edge's is `<step>#<n>.on_error.<person>`, its `hook` still `edge`): the same on every retry of one message, different for the next message of a cycle.
- `agenz explain <file> <step>` lists a step's hooks and its edges' hooks.
- Mocked runs (`agenz test`) reach no channel; the `said` event is still emitted, and a test can expect it with `said:`.
## Limits and timeouts
Every run, step and model call has a time limit, and every run has a step limit that covers its loops, so nothing can hang or loop forever. All values have defaults.
```yaml
limits:
  max_steps: 100        # step runs per run, all loops included
  timeout: 10m          # working time per run; waiting for people excluded
  step_timeout: 60s     # per step, retries included
  wait_timeout: 30d     # total time including waiting for people
  on_limit: fail        # fail | stop (return the current result)
```
### Which limit applies
| Limit | Covers | Set by |
| Model attempt | One model call, before a retry | `models.<name>.timeout` |
| Tool call | One tool call | `tools.<name>.timeout` |
| Step | All attempts and tool calls of one step | the step’s `timeout`, else `limits.step_timeout` |
| Parallel group | Parallel branches, from the split until their results are read | that step’s `timeout` |
| Waiting for a person | One ask | the ask’s `timeout` |
| Run, working | All execution time | `limits.timeout` |
| Run, total | Start to finish, waits included | `limits.wait_timeout` |
| Run, steps | All step runs | `limits.max_steps` |
### On a limit
- A step timeout is a step error: the step’s `on_error` decides (`fail`, `skip`, or a step name).
- A run limit follows `limits.on_limit`: `fail` ends the run as failed; `stop` ends it as stopped and returns the current result as `partial`.
- On any timeout the engine cancels the work in progress. App callbacks get a cancellation signal; one still running 5 seconds later is abandoned and its result ignored.
`result.meta.stopped_by` is one of `max_steps`, `timeout:<id>`, `timeout`, `wait_timeout`, `cancelled`, or empty.
Durations are written `500ms`, `30s`, `5m`, `2h`, `7d`.
## Models and gateways
Most agents need one line: `model:`. Named models and gateways are there for agents that use several models or route calls through a gateway; switching providers is a YAML change either way.
### Short form
```yaml
model: anthropic/claude-haiku-5-5     # via OpenRouter, using OPENROUTER_API_KEY
```
### Named models
```yaml
models:
  fast:
    use: anthropic/claude-haiku-5-5
  smart:
    use: claude-sonnet-5-5
    via: cf                     # gateway name; default openrouter
    temperature: 0.2
    max_tokens: 2048
    timeout: 45s                # per attempt; default 60s
    retries: 2                  # default 2
    fallback: [fast]            # tried in order when this model fails
```
With named models, a step picks one with `model: smart`; steps without `model:` use the first one listed.
### Gateways
```yaml
gateways:
  cf:
    type: cloudflare
    account_id: $env.CF_ACCOUNT_ID
    gateway_id: support-prod
    provider: anthropic
    api_key: $env.ANTHROPIC_API_KEY
  local:
    type: openai
    url: http://localhost:8000/v1
  internal:
    type: custom                # the app registers a handler with this name
```
| `type` | Wire format | Needs |
| `openrouter` | OpenAI-compatible preset | `api_key` (default `$env.OPENROUTER_API_KEY`) |
| `anthropic` | Anthropic Messages | `api_key` (default `$env.ANTHROPIC_API_KEY`) |
| `openai` | OpenAI Chat Completions, or any compatible server | `url`, `api_key` optional |
| `cloudflare` | Cloudflare AI Gateway, in front of a provider | `account_id`, `gateway_id`, `provider`, the provider’s key |
| `custom` | App-provided function | a registered handler |
Without a `gateways:` block, `openrouter`, `anthropic` and `openai` exist with their default keys. Exact Cloudflare and OpenRouter fields are pinned to their current docs during implementation.
### Engine behavior
- All gateways map one internal request and response shape: messages with text, tool calls and tool results; tools; structured-output schema; settings.
- Each gateway reports per model whether it supports tools and structured output. A step with `returns:` or `tools:` on a model that lacks support fails to load. Unknown models are assumed capable, with a warning.
- Retries happen on timeouts, rate limits (429), server errors and dropped connections, never on other client errors. `Retry-After` is honored within the step’s time limit. After the retries, each `fallback` model is tried in order.
- Token counts and cost, when reported, add up into `result.meta.usage` and appear on trace spans.
## Tools and the app
The `tools:` block is the complete list of what an agent can call. A tool either says how it runs, or is provided by the app that embeds the agent.
### Declaring tools
```yaml
tools:
  lookup_invoice:
    description: Find the latest invoice for a customer   # shown to the model
    input: InvoiceLookup            # optional; a type name; validates arguments
    command: [./bin/invoice, lookup]
    cwd: ./tools                    # optional; default: the agent's folder
    env: [BILLING_DB_URL]           # optional; env vars passed through
    timeout: 10s                    # optional
  issue_refund:
    input: RefundRequest
    http: { url: https://billing.internal/refunds, headers: { Authorization: "Bearer {{ $env.BILLING_TOKEN }}" } }
    confirm: admin                  # ask a person before every call
  search_docs:
    mcp: { server: https://docs.internal/mcp, tool: search }
    retries: 2                      # tools are not retried by default
  send_email: {}                    # provided by the app
```
| Runs by | Behavior |
| `command` | Starts the program with no shell. The input goes in as JSON on stdin; stdout is the result (JSON when it parses, otherwise text). A non-zero exit is a tool error with stderr as the message. Only listed `env` variables are passed, plus `PATH` (the agent environment's, else the process's), so programs are found by name. |
| `http` | Sends the input as a JSON body (default `POST`). A 2xx response body is the result; anything else is a tool error. |
| `mcp` | Calls a tool on an MCP server, over HTTP or started locally with `command`. |
| nothing (`{}`) | The app provides it. |
- Allowlist: a tool the app registers but the file does not list is refused. A listed tool with no runner that the app does not provide fails the load.
- Descriptions and inputs: values in the file win. Otherwise they come from the app’s registration (docstring, type hints), or the server config. With neither, the model sees only the name and arguments are not checked.
- Results are untyped. They are saved as returned; see Steps for where data is checked.
- No retries by default. `retries:` opts in, for calls that are safe to repeat.
- Commands in server mode are refused unless the server config sets `allow_commands: true`.
### What the app provides
The engine reaches everything outside itself through one Rust trait, `Host`, so each language binding implements one callback table:
| Callback | Used for |
| `call_tool(name, input, cx)` | Tools declared as `{}` |
| `run_handler(name, input, state, cx)` | `run:` steps; returns a value, saved like any step result |
| `ask(person, request, cx)` | `ask:` people declared as `{}`; returns an answer or “defer” |
| `custom_llm(name, request, cx)` | Gateways of `type: custom` |
Every callback receives `cx`: run id, step, deadline, a cancellation signal and trace context. Bindings map cancellation to the language’s own idiom (`asyncio` cancellation in Python, `AbortSignal` in TypeScript). Callbacks may be sync or async; sync ones run on a blocking pool, and bindings never hold the language’s global lock while the engine waits.
## Checkpoints and resume
A checkpoint holds everything needed to resume a run in another process. Two stores are built in, `memory` and `sqlite`; any other store implements `CheckpointStore` in the host.
### Configuration
```yaml
checkpoints: sqlite           # short form: memory (default) | sqlite

checkpoints:                  # long form
  store: sqlite
  path: $env.AGENZ_DB       # default ./agenz.db
  keep: 30d                   # delete finished runs after
```
The host may override it: `agent("a.yaml", checkpoints="sqlite:///runs.db")` or `checkpoints=MyStore()`.
### When the engine saves
- Before a question goes to a person’s channel, and again when the run pauses.
- After every step when the store is not `memory` (configurable later; always-on in v1).
- On terminal status.
### Contents
| Field | Purpose |
| `schema_version` | Checkpoint format version, starting at 1 |
| `agent` | Name, version, digest of the program |
| `run_id`, `version` | Identity and optimistic-concurrency counter |
| `input`, `context`, `state` | Run input, context and typed state |
| `threads` | The main flow and each running parallel branch: its step, work done inside the step, and a branch’s snapshot and buffered writes |
| `runs`, `steps_executed` | Loop and step counters |
| `active_time`, `started_at` | For run and wait timeouts |
| `pending` | Outstanding `AskRequest`s, by ask id |
### Concurrency
`save(cp, expected_version)` is compare-and-set. If the stored version differs, it fails with `Conflict`, so two workers cannot resume the same run.
### Compatibility
Resuming checks the program digest. A mismatch fails with `IncompatibleCheckpoint`, unless the host passes `allow_upgrade=True` and the new program’s state types, the steps its threads are at and pending asks are all still valid.
### Built-in stores
| Store | Durability | Concurrency | Notes |
| `memory` | Process lifetime | One process | Default. `validate` warns if the agent can pause |
| `sqlite` | File | Many processes, one machine | WAL mode; one table `runs(run_id PK, agent, status, version, updated_at, body JSON)` |
## Runtime API, bindings and events
Every binding exposes the same operations on an agent: load, register, run, stream, resume, get, wait, cancel. A run takes text in and gives the last step’s result out.
### Python
```python
from agenz import agent, Defer

support = agent("support.agent.yaml", checkpoints="sqlite:///runs.db")

@support.tool("send_email")
async def send_email(to: str, body: str) -> dict:
    """Email the customer."""          # becomes the tool description
    ...

@support.handler("log_conversation")
async def log_conversation(input, state): ...

@support.person("customer")
async def ask_customer(req):
    await chat.send(req.run_id, req.question, req.answer_schema)
    return Defer()                       # pause; answer later with resume

result = await support.run("I was charged twice",
                           context={"customer_id": "c1", "email": "a@b.com"})
result.status      # completed | paused | failed | stopped
result.output      # the last step's result, when completed
result.partial     # the current result, when stopped by a limit
result.pending     # open questions, when paused
result.meta        # steps, runs per step, working time, usage, stopped_by

async for ev in support.stream("..."): ...
await support.resume(run_id, {"refund": "approve"})
await support.get(run_id)                 # latest result, from any process
await support.wait(run_id, timeout=30)    # until finished
await support.cancel(run_id)
```
`support.run_sync(...)` is the blocking twin, for scripts.
### TypeScript
```ts
import { agent, Defer } from "agenz";

const support = await agent("support.agent.yaml", { checkpoints: "sqlite:///runs.db" });
support.tool("send_email", async ({ to, body }) => ({ sent: true }));
support.person("customer", async (req) => { await chat.send(req); return Defer; });

const result = await support.run("I was charged twice", { context: { customer_id: "c1" } });
for await (const ev of support.stream("...")) { /* ... */ }
await support.resume(runId, { "refund": "approve" });
```
`agent_swarm` is exported in both bindings and raises “not implemented” in v1.
### Result fields
| Field | Set when | Contents |
| `status` | always | `completed`, `paused`, `failed`, `stopped` |
| `output` | `completed` | The last step’s result |
| `partial` | `stopped` | The current result at the limit |
| `pending` | `paused` | Open questions, each with its ask id and answer schema |
| `error` | `failed` | Error kind, message, failing step |
| `meta` | always | Steps, runs per step, working time, usage, `stopped_by` |
- `get` and `wait` read from the checkpoint store, so a run started in one process can be collected in another after a webhook resumes it. `wait` polls every 500 ms in v1; a store may implement change notification later.
- Finished results stay available until `checkpoints.keep` expires.
### Typed results (optional)
`agenz codegen <file> --lang py|ts` generates types from the file: each `returns:` shape, `types:`, tool inputs, and the possible final results (a union when paths end differently). The generated wrapper gives typed tool registration and a typed `result.output`.
### Event stream
Events are a stable, versioned JSON schema shared by all bindings.
| Event | Fields |
| `run_started` | `run_id` |
| `step_started` | `step`, `branch?` |
| `token` | `step`, `text` |
| `tool_called` | `step`, `tool` |
| `state_updated` | `field` |
| `ask_pending` | `request` |
| `said` | `step`, `branch?`, `to`, `message`, `metadata?`, `hook` (`before`, `after`, `edge` or `tool`) |
| `step_ended` | `step`, `duration_ms` |
| `run_ended` | `result` |
### Tracing
The core emits OpenTelemetry spans: one per run, one per step, one per model attempt and one per host callback. Attributes include `agenz.agent`, `agenz.step`, `agenz.run_id`, model, gateway and token usage. Prompts and state values are not recorded unless `trace_content: true` is set on the agent.
## Server mode
`agenz serve` runs agents as a standalone HTTP server on a Tokio multi-threaded runtime. It exposes a native REST API, AG-UI over SSE for user interfaces, and A2A v1.0 for other agents. The same engine runs underneath, so an agent behaves identically embedded or served.
### Why these protocols
| Protocol | For | Why |
| Native REST + SSE | Backends calling Agenz directly | Full fidelity: typed results, `get`, `wait`, resume by `AskId` |
| AG-UI | Chat and app frontends | Open, event-based agent-to-UI protocol over SSE: typed run, text, tool-call and state events; supported by Microsoft Agent Framework and Amazon Bedrock AgentCore |
| A2A v1.0 | Other agents and agent platforms | Linux Foundation standard for agent-to-agent tasks; JSON-RPC with SSE streaming; v1.0 frozen March 2026; its `input-required` task state maps to a paused `ask` |
Sources: AG-UI repository, Bedrock AgentCore AG-UI support, A2A specification overview, A2A one-year announcement.
MCP server mode (exposing each agent as an MCP tool) is deferred to v2.
### Running it
```bash
agenz serve --config server.yaml
```
```yaml
# server.yaml
listen: 0.0.0.0:8080
agents: [./agents/*/agent.yaml]       # each served under its name
checkpoints: { store: sqlite, path: /data/runs.db }
auth:
  api_keys: $env.AGENZ_API_KEYS      # comma-separated; or
  jwt: { issuer: "https://auth.example.com", audience: agenz }
context_from_token: [sub, email]       # JWT claims passed as $context
limits:
  max_concurrent_runs: 256
  per_agent_concurrent_runs: 64
  max_queued_runs: 1024
protocols: { rest: true, agui: true, a2a: true }
allow_commands: false                  # command: tools refused unless true
provide:                               # for tools, handlers and people declared as {}
  tools:
    send_email: { http: { url: https://mail.internal/send } }
  handlers:
    log_conversation: { http: { url: https://crm.internal/log } }
  people:
    customer: pause
```
A run request is `{ "input": "<text>", "context": { ... } }`. Context from the request is merged with `context_from_token`; token claims win.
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
| `said` | `CUSTOM` named `agenz.said` with `{ step, to, message, hook, metadata? }`: the message is for `to`, who may not be the one watching, so the app decides whether to show it |
| `run_ended` | `RUN_FINISHED` with the output, or `RUN_ERROR` |
Exact AG-UI event and interrupt payloads are pinned to a specific AG-UI release during implementation.
### A2A
- Each agent publishes an Agent Card at `/a2a/{agent}/.well-known/agent-card.json`, generated from its name, version and description.
- `POST /a2a/{agent}` implements the A2A v1.0 JSON-RPC binding: send a message, stream a message, get a task, cancel a task.
- Mapping: run = task; `run_id` = task id; `paused` = `input-required` with the `AskRequest` as a data part; `completed`, `failed`, `stopped` and cancel map to A2A terminal states; the output is a data artifact.
- Method and field names follow the A2A v1.0 specification exactly; conformance is tested against the official A2A SDK test suite where available.
### Tools and people in server mode
- Tools with `command`, `http` or `mcp` in the agent file run as declared. `command` tools need `allow_commands: true`.
- Tools, `run:` handlers and people declared as `{}` have no app to provide them, so the server config’s `provide:` block supplies them as HTTP endpoints or MCP tools. The server refuses to start if anything an agent declares is still missing.
- People declared with `http`, `pause` or `cli` work as declared (`cli` pauses: a server has no terminal). People declared as `{}` default to `pause` unless `provide:` says otherwise. Plugin kinds need an embedding app; the server refuses agents that use them.
### Concurrency on Tokio
- One multi-threaded Tokio runtime; worker threads default to the CPU count.
- Each run is one Tokio task. Parallel branches are child tasks in a `JoinSet`, bounded by a semaphore.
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
Loading runs every check below and reports all failures at once. Each message is in plain words, names the line, and suggests a fix. Errors block loading; warnings do not.
| Code | Level | Rule |
| `Parse` | error | Valid YAML; no unknown keys (with a “did you mean”) |
| `DuplicateStep` | error | Step names are unique; duplicate keys are never merged |
| `StepKind` | error | Each step has at most one action, or a `type:`; a step without one has a `match:` or a prompt in `prompts:` |
| `InvalidName` | error | Declared names are `snake_case` (type names PascalCase), at most 3 words and 24 characters |
| `PromptsBoth` | error | `prompts:` is a folder or a map, not both; a step’s text (or system prompt) comes from one place, its own field or `prompts:` |
| `UnknownStep` | error | Every `next`, case target and `on_error` names a step (or `end`) |
| `UnknownName` | error | Every `$` reference is a step result, saved or declared field, or `input`, `context`, `run`, `env` |
| `ReservedName` | error | No step or field named `input`, `context`, `run`, `env`, `result` or `end` |
| `UnknownTool` | error | Steps and prompt `tools:` use only tools in `tools:` |
| `UnknownPerson` | error | `ask:`, `say:`, `say_before:`, `confirm:` and the `ask.<person>` / `say.<person>` tools use only people in `ask:` (or the implicit `user`) |
| `NonExhaustiveMatch` | error | `next:` cases cover every possible value, or include `_`; names the missing case |
| `UnresolvableRead` | error | Every value a step reads is written on every path that reaches it, so a step never waits for a result that cannot arrive |
| `NestingTooDeep` | error | Parallel groups nest at most one level |
| `ParallelOverwrite` | error | Branches never both write a field that keeps only the latest value |
| `UnjoinedBranches` | error | The branches of `next: [a, b]` meet at a step (the join) before the run can end; a nested group meets before the outer join |
| `JoinInput` | error | A step where parallel branches meet, or a step it passes its (empty) input on to, does not read `$input` (written, or as a ready-made step's default `from:` or a tool's default `with:`) |
| `TypeMismatch` | error | `returns`, `types`, tool `input` shapes and match patterns type-check where types are known |
| `AskOptions` | error | `min`/`max` only with `pick: many`; `default` is a valid answer |
| `MissingCapability` | error | `returns:` and `tools:` only on models that support them |
| `UnreachableStep` | warning | Every step can be reached from the first |
| `MixedOutput` | warning | Ends of the graph produce results of different shapes |
| `EndsOnConfirmedTool` | warning | A run can end right after a tool with `confirm:` |
| `FallthroughAfterBranch` | warning | A step reached only from a case falls through to the next step written; add `next:` to be explicit |
| `PausableWithMemoryStore` | warning | The agent can pause but checkpoints are `memory` |
| `UnknownModelCaps` | warning | A model’s capabilities are unknown and assumed |
| `UnusedPromptFile` | warning | A file in the prompts folder matches no step |
Whether the app provides every `{}` tool, handler and person is checked when the app loads the agent, or when the server starts, since `agenz validate` cannot see the app.
## CLI and testing
The `agenz` binary validates, runs, draws and tests agents without any host code. Tools and people the CLI cannot supply are mocked or prompted.
### Commands
| Command | Does |
| `agenz init <name>` | Writes a Level 1 agent with every optional field commented out and explained |
| `agenz validate <file>` | Runs every validation rule; exit 1 on any error; `--json` for machine output |
| `agenz run <file> "<text>" [--context k=v]` | Runs it; people are asked in the terminal; `{}` tools must be mocked with `--mocks <file>` |
| `agenz graph <file>` | Prints the compiled step graph as a Mermaid flowchart, loops and limits included |
| `agenz explain <file> <step>` | Shows what a step does; for a ready-made step, its settings, its fixed prompt and its questions |
| `agenz test <dir or file>` | Runs test files; exit 1 on any failure |
| `agenz resume <run_id> --answer <ask id>=<json>` | Resumes a paused run from a sqlite store |
| `agenz serve --config server.yaml` | Starts server mode |
| `agenz codegen <file> --lang py|ts` | Generates typed wrappers |
| `agenz migrate <file>` | Rewrites a file written for an older format |
| `agenz schema` | Prints the JSON Schema of the agent file, for editors |
### Test files
```yaml
# tests/escalates.test.yaml
agent: ../agent.yaml
input: "I was charged twice"
context: { customer_id: c1, email: a@b.com }

mock:
  steps:                      # by step name: replaces the model's answer
    topic: billing
    review: { ok: false, notes: "too long" }
  tools:
    lookup_invoice: { id: inv_1, amount: 40, status: paid }
    send_email: { sent: true }
  confidence:                 # a classify step's confidence: one value, or one per run of the step
    topic: [0.4, 0.9]         # default 1.0; the last repeats
  people:                     # answers, by ask key (the step name; `<step>.<field>` for extract)
    refund: { reject: { reason: duplicate } }

expect:
  status: completed
  ran: [topic, refund, reply] # in order, not necessarily adjacent
  not_ran: [full_refund]
  runs: { reply: 3 }
  stopped_by: null
  output: { reply: { contains: "sorry" } }
```
### Rules
- A step that calls a model (a prompt or ready-made step) without a mock is an error, unless the test sets `live: true`.
- Steps and people are named by step name.
- A mocked value is checked like a real one: against `returns:`, a classify step’s `next:` cases or the ask’s choices.
- A ready-made step's mock is its model's answer: a category for `classify` (with `confidence:`), the record for `extract` (missing required fields are then asked for, and a person's answer is the field's value), `safe` or `{ unsafe: { kind: … } }` for `guard`, text for `reply` and `summarize`.
- Matchers: exact value, `contains`, `matches` (regex), `size`, `any`.
- Tests run in parallel, each with a fresh `memory` store.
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
| `agenz-tools` | Adapters | Implement `Host` from configuration: command, HTTP and MCP tools; HTTP handlers; `http`, `pause` and `cli` people | model, ports | HTTP client, MCP client |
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
1. Spec and suite: JSON Schema for the agent file; the reference file; 30 or more conformance agents with test files; `agenz schema` and `agenz init`.
2. Loader and validator: order-preserving YAML 1.2 parsing with duplicate-key errors; named steps to the internal graph (default edges, cases, parallel groups, joins, cycles); plain type words to internal types; prompt resolution by step name; CEL with `$` and `not`/`and`/`or`; match patterns; every validation rule with plain messages; `agenz validate` and `agenz graph`.
3. Sequential engine: `prompt`, `tool`, `classify`, `run`, `return`; matching `next:`; cycles; limits and timeouts; reducers; `memory` store; `agenz test` with mocks.
4. Gateways: `openrouter`, `anthropic`, `openai`, `cloudflare`; retry and fallback; streaming; usage.
5. Tools and people: `command`, `http`, `mcp` tools; `confirm`; `ask` with `http`, `pause`, `cli`; pause and resume; `sqlite` store; digest checks.
6. Concurrency: parallel branches as Tokio tasks; consumer-side `wait`; buffered writes and ordered merge; one level of nesting; per-branch pause.
7. Bindings and tracing: Python and TypeScript; app callbacks; cancellation; OpenTelemetry; `get` and `wait`; `agenz codegen`; both bindings pass the full suite.
8. Server: `agenz serve` with REST and SSE, AG-UI, A2A v1.0; `provide:`; `http`, `pause` and `cli` people; auth; admission control; graceful shutdown; OpenAPI; load test at 256 concurrent runs.
### Crate layout
Crates, layers and dependency rules are defined in Architecture and dependency rules. Milestone 2 begins by creating the workspace and the CI layer checks, so every later milestone lands inside enforced boundaries.
A type sketch of `agenz-core` exists (ids, types, expressions, program, adapters, host, checkpoint, runtime, errors) and compiles; milestone 2 splits it into the crates above.
### Open questions
1. Final product name; Trellis is the current favorite. It changes the CLI, packages and file names throughout this spec.
2. Whether checkpoints after every step stay always-on for `sqlite`, or become configurable for throughput.
3. Exact Cloudflare AI Gateway and OpenRouter config fields, confirmed against current docs.
4. Whether `classify` should also accept non-model classifiers (embeddings, rules) in v1 or later.
## Appendix: examples
Two complete agents in the current syntax. Both parse as YAML; neither has been run, since the engine does not exist yet.
### A. Support agent: every field, with defaults
A support agent that classifies a message, looks up billing data in parallel, asks a person about refunds, and drafts a reply in a bounded review cycle. Every optional field is marked with its default.
```yaml
name: support                      # required — lowercase, letters/digits/dashes
version: 1.0.0                     # optional — YOUR agent's version (semver)
description: Answers customer support questions   # optional

# Input: one piece of text. Each step receives $input: the text for the first
# step, otherwise what the step before passed on; $run.input is the text anywhere.
# App-known facts: $context.<key>.
# Output: whatever the last step that ran produced (see `done`).

prompts: ./prompts                 # optional — a folder; default ./prompts if it exists
#   prompts/_system.md             system prompt for every prompt step
#   prompts/<step>.md              prompt for the step with that name
#   prompts/<step>.system.md       system prompt for that step only

model: anthropic/claude-haiku-5-5  # uses OPENROUTER_API_KEY by default
# models:                          # long form, replaces `model`
#   fast: { use: anthropic/claude-haiku-5-5 }
#   smart: { use: claude-sonnet-5-5, via: cf, retries: 2, fallback: [fast] }
# gateways:
#   cf: { type: cloudflare, account_id: $env.CF_ACCOUNT_ID, gateway_id: support-prod,
#         provider: anthropic, api_key: $env.ANTHROPIC_API_KEY }

state:                             # optional — only to change how writes combine
  messages: list of text           # keeps adding
  tags: unique list of text        # keeps adding, no duplicates
  cost: total                      # adds numbers up
  best_score: highest              # keeps the highest number (also: lowest)

types:
  Review: { ok: yes/no, notes: text }
  InvoiceLookup: { customer_id: text }
  RefundRequest: { invoice_id: text, amount: number }
  Refund:
    one of:
      - approve
      - partial: { amount: number }
      - reject: { reason: text }

tools:                             # every tool the agent may call
  lookup_invoice:
    description: Find the latest invoice for a customer
    input: InvoiceLookup           # optional — validates arguments
    command: [./bin/invoice, lookup]   # JSON on stdin, result on stdout; no shell
    env: [BILLING_DB_URL]          # optional — env vars passed through
    timeout: 10s                   # optional
  issue_refund:
    input: RefundRequest
    http:
      url: https://billing.internal/refunds
      headers: { Authorization: "Bearer {{ $env.BILLING_TOKEN }}" }
    confirm: admin                 # ask a person before every call
  search_docs:
    mcp: { server: https://docs.internal/mcp, tool: search }
  send_email: {}                   # provided by the app

ask:                               # everyone the agent may ask
  admin:
    http: { url: https://ops.internal/approvals }
  billing_lead:
    email: billing-leads@example.com
  customer: {}                     # the app delivers it

limits:                            # optional — these are the defaults
  max_steps: 100
  timeout: 10m
  step_timeout: 60s
  wait_timeout: 30d
  on_limit: fail

checkpoints: sqlite                # optional — memory (default) | sqlite

steps:
  topic:                           # first step = entry point
    type: classify                 # a ready-made step: sorts $input
    min_confidence: 0.7            # optional — below it, the last case
    next:                          # the cases are the categories
      billing: [invoice, history]  # two lookups in parallel
      tech: tags
      other: reply

  invoice:
    tool: lookup_invoice
    with: { customer_id: $context.customer_id }
    next: refund

  history:
    tool: search_docs
    with: { query: "refund history {{ $context.customer_id }}" }
    on_error: skip
    next: refund

  refund:                          # reads both lookups' results, so it waits for both
    ask:
      billing_lead: |
        Refund {{ $invoice.amount }} for invoice {{ $invoice.id }}?
        Past refunds: {{ $history }}
    choices: Refund
    allow_other: true
    timeout: 24h
    default: reject
    next:
      approve: full_refund
      partial: partial_refund
      reject: reply
      other: reply

  full_refund:
    tool: issue_refund
    with: { invoice_id: $invoice.id, amount: $invoice.amount }
    check:
      $invoice.id: text
      $invoice.amount: number > 0
    next: reply

  partial_refund:
    tool: issue_refund
    with: { invoice_id: $invoice.id, amount: $refund.partial.amount }
    next: reply

  tags:
    prompt: "List 3 short tags for: {{ $input }}"
    returns: list of text

  tips:
    returns: list of text
    # one tip per tag
    prompt: "Give one help-center tip for each of these tags: {{ $tags }}"

  reply:
    prompt: |
      Customer asked: {{ $run.input }}
      Topic: {{ $topic }}
      {% if $tips %}Tips: {{ $tips }}{% endif %}
      {% if $refund %}Refund decision: {{ $refund }}{% endif %}
      {% if $review %}Fix this: {{ $review.notes }}{% endif %}
    system: Be brief and kind. Answer only what was asked.
    tools: [lookup_invoice]

  review:
    prompt: "Is this reply correct and polite? {{ $reply }}"
    returns: Review
    match: [$review.ok, $run.runs.reply < 3]
    next:
      "yes, _": log
      "no, yes": reply             # the cycle: three replies at most
      "no, no": log

  log:
    run: log_conversation          # app handler, or HTTP in server mode
    match: has($context.email)
    next:
      yes: send
      no: done

  send:
    tool: send_email
    with: { to: $context.email, body: $reply }

  done:
    return:
      reply: $reply
      topic: $topic
```
### B. Research report: cycles and parallel runs
Plans questions, researches them in parallel, drafts a report, runs two reviews in parallel, loops back on gaps or style problems, and asks an editor before publishing. Prompts live in `prompts/`, one file per step name.
```yaml
name: research-report
version: 0.1.0
description: Researches a topic, drafts a report, and publishes it after review

prompts: ./prompts                 # _system.md applies to every prompt step

models:
  fast:
    use: anthropic/claude-haiku-5-5
  smart:
    use: claude-sonnet-5-5
    via: anthropic
    fallback: [fast]

types:
  Plan: { questions: list of text }
  Finding: { question: text, answer: text, urls: list of text }
  FactCheck: { ok: yes/no, gaps: list of text }
  StyleCheck: { ok: yes/no, notes: text }
  EditorDecision:
    one of:
      - approve
      - revise: { notes: text }
      - reject: { reason: text }
  SearchQuery: { query: text }
  PageRequest: { url: text }

state:
  findings: list of Finding        # a list field: each research round appends
  cost: total

tools:
  web_search:
    description: Search the web and return the top results with URLs
    input: SearchQuery
    mcp: { server: https://search.internal/mcp, tool: search }
    retries: 2
  fetch_page:
    description: Download a page and return its readable text
    input: PageRequest
    command: [./bin/fetch-readable]
    timeout: 20s
    retries: 1
  publish: {}                      # provided by the app (writes to the CMS)

ask:
  editor:
    slack: { channel: "#research-editors", token: $env.SLACK_BOT_TOKEN }

limits:
  max_steps: 200
  timeout: 30m
  wait_timeout: 3d

checkpoints: sqlite

steps:
  plan:                            # prompts/plan.md
    model: smart
    returns: Plan

  research:                        # prompts/research.md: the plan's questions, later the gaps
    tools: [web_search, fetch_page]
    max_tool_rounds: 12
    model: fast
    returns: list of Finding
    save: findings                 # appends this round's answers

  draft:                           # prompts/draft.md
    model: smart
    next: [fact_check, style_check]   # two reviews in parallel

  fact_check:                      # prompts/fact_check.md
    model: smart
    returns: FactCheck
    next: review

  style_check:                     # prompts/style_check.md
    model: fast
    returns: StyleCheck
    next: review

  review:                          # routing step: reads both reviews, so it waits for both
    match: [$fact_check.ok, $style_check.ok, $run.runs.draft < 4]
    next:
      "yes, yes, _": editor
      "no, _, yes": research       # research reads $fact_check.gaps
      "yes, no, yes": draft
      "_, _, no": editor           # four drafts at most

  editor:
    ask:
      editor: |
        Report on "{{ $run.input }}" is ready ({{ size($findings) }} findings).
        {{ $draft | truncate(1500) }}
    choices: EditorDecision
    timeout: 48h
    default: reject
    next:
      approve: publish
      revise: draft
      reject: rejected

  publish:
    tool: publish
    with: { title: $run.input, body: $draft, sources: $findings }
    check:
      $draft: text

  published:
    return: { status: published, url: $publish.url }

  rejected:
    return: { status: rejected, reason: $editor.reject.reason }
```
### Prompt files
```markdown
<!-- prompts/_system.md -->
You are a careful research assistant. Prefer primary sources, cite URLs inline,
and say plainly when the sources do not answer something.

<!-- prompts/plan.md -->
Topic: {{ $input }}

List 3 to 6 specific questions a solid report on this topic must answer.
Each question should be answerable from public sources.

<!-- prompts/research.md -->
Research these questions:
{% for q in first_of($fact_check.gaps, $plan.questions) %}- {{ q }}
{% endfor %}

For each one, use web_search to find sources and fetch_page to read the most
promising ones. Answer in 3 to 5 sentences, citing the URLs you used inline.
Return one entry per question: the question, the answer and the URLs.

<!-- prompts/draft.md -->
Write a report on: {{ $run.input }}

Findings:
{% for f in $findings %}- {{ f.question }}: {{ f.answer }} (sources: {{ f.urls }})
{% endfor %}
{% if $style_check and not $style_check.ok %}Style fixes requested: {{ $style_check.notes }}{% endif %}
{% if $editor and $editor.revise %}Editor notes: {{ $editor.revise.notes }}{% endif %}

{% include "partials/report-format.md" %}

<!-- prompts/fact_check.md -->
Fact-check this report against the findings.

Report:
{{ $draft }}

Findings:
{% for f in $findings %}- {{ f.question }}: {{ f.answer }} (sources: {{ f.urls }})
{% endfor %}

List every claim the findings do not support, phrased as a question to research.

<!-- prompts/style_check.md -->
Review this report for clarity and tone. Flag jargon, long sentences and
anything a non-expert would not follow.

{{ $draft }}

{% include "partials/report-format.md" %}

<!-- prompts/partials/report-format.md -->
Format: a one-paragraph summary first, then one short section per question,
then a list of sources. Plain language, sentences under 25 words.
```
