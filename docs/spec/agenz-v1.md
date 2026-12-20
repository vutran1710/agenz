# Agenz v1 specification
2026-12-17 · @Vu
## Overview
Agenz runs agents written as one YAML file, made for the agents customers talk to. A file starts at five lines and grows only as far as the agent needs, and every path the agent can take is in it. One Rust engine runs every agent the same way, embedded in an app or as a server.
### Goals for v1
- A working agent in five lines; every other field is optional and has a default.
- Plain words, no type theory. Steps run in the order written unless a step says where to go.
- Bounded: every step and run has a time limit, and every run a step limit.
- Declared: the file lists every tool the agent may call and every person it may ask or tell.
- One engine, the same behavior in every language and in server mode.
- Testable without model calls.
### Scope
v1 is the engine, the `agenz` CLI, `agenz serve`, and Python (PyO3) and TypeScript (napi-rs) bindings, with everything this spec describes. Not in v1: `agent_swarm` (the name is reserved in the API); agent registry, sealed or remote steps, marketplace; Go, Java and .NET bindings and framework adapters; parallel nesting beyond one level; a `vector_search` step.
### Terms
| Term | Meaning |
| Agent file | A YAML document describing one agent: `name`, a model and `steps` |
| Program | The validated, compiled form of an agent file |
| Host | The app embedding Agenz; it provides the tools, handlers and people declared as `{}` |
| Run | One execution of a program, identified by a `RunId` (UUID v7) |
| Checkpoint | Run state that can be resumed in another process |

## Agent file
An agent is one YAML file, plus an optional `prompts/` folder beside it. Only `name`, a model and `steps` are required.
```yaml
name: hello
model: anthropic/claude-haiku-5-5
steps:
  greet:
    prompt: "Say hi to {{ $input }}"
```
### Top-level fields
| Field | Default | Purpose |
| `name` | required | Lowercase letters, digits, dashes |
| `version` | none | The agent's own version (semver), shown in traces |
| `description` | none | One line about the agent |
| `prompts` | `./prompts` if it exists | A prompt folder, or prompt texts by step name |
| `model` / `models` | one is required | One model for all steps, or named models |
| `gateways` | OpenRouter, Anthropic, OpenAI from env keys | Where model calls go |
| `state` | inferred | How repeated writes to a field combine |
| `types` | none | Every record and choice shape, by name |
| `tools` | none | Every tool the agent may call |
| `ask` | one person, `user` | Every person or group the agent may ask or tell |
| `limits` | see Limits | Step, time and wait limits |
| `checkpoints` | `memory` | Where paused runs are saved |
| `trace_content` | `false` | Record prompts and state on trace spans |
| `steps` | required | Named steps, run in the order written by default |

### Rules
- No format-version field: a file is read as the current format, and `agenz migrate` rewrites older ones. A `# yaml-language-server: $schema=...` comment gives editors completion.
- No `inputs`, `outputs` or `entry`. A run takes one piece of text (`$run.input`) plus facts the app passes as `$context.<key>`. It starts at the first step. Its output is the result of the last step that ran; end with `return:` to shape it.
- Unknown keys are a load error, with a "did you mean".
### Four levels
Users meet features only when they need them; docs and `agenz init` follow this order.

| Level | Adds |
| 1. Prompt | `model`, one prompt step |
| 2. Steps and tools | several steps, `tools`, `$` references, `reply`, `summarize` |
| 3. Decisions | `classify`, `guard`, `extract`, `ask`, matching in `next:` |
| 4. Advanced | parallel `next: [a, b]`, `wait`, cycles, `state`, `types`, custom gateways |

A new feature may not change the Level 1 example or add a required field; breaking this takes an explicit decision. `agenz init <name>` writes a Level 1 agent with every optional field commented out and explained.
## Values and state
Users write plain type words; the engine maps them to algebraic types and lawful reducers.
### Type words
| Write | Meaning |
| `text`, `number`, `yes/no` | A string, a number (integer or decimal), a boolean |
| `{ a: text, b: number }` | A record |
| `list of T` | An ordered list |
| `one of [a, b, c]` | One of fixed choices |
| `one of:` with `- name: { fields }` items | A choice that can carry fields |
| `T?` | May be missing |
| A name from `types:` | That shape |

No inline types: every record or choice shape is defined once, by name, under `types:`. `returns:`, `input:` and `choices:` take a type word (`text`, `yes/no`, `list of text`) or a type name, so it's `list of Finding`, never `list of { … }`. Inside `types:`, a definition may use braces for its own fields and a choice's fields.
### State fields
A step's result is saved under its name (`$invoice`), or under `save: x`. Only steps change state. A field keeps the latest value unless `state:` says how writes combine:

| Write | Repeated writes | Reducer | Parallel writes |
| any type (default) | The latest replaces | `last` | not allowed |
| `list of T` | Appended | `append` | merged in input order |
| `unique list of T` | Added, duplicates ignored | `union` | allowed |
| `total` | Added up | `sum` | allowed |
| `highest` / `lowest` | The max / min is kept | `max` / `min` | allowed |

- Parallel branches buffer their writes and merge them at the join in branch or input order, so every run gives the same result.
- Two parallel branches may not write a `last` field: “`answer` is written by two parallel steps and would keep only one. Use `list of text` to keep both.”
- Saving a list into a list field adds each item.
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
A choice value is `approve` or `{ partial: { amount: 40 } }`. In `next:` cases `approve` and `partial` match those choices, and the picked choice's fields are then `$refund.partial.amount`. In expressions `$refund.partial` is true when that choice was picked.

Steps and state fields may not be named `input`, `context`, `run`, `env`, `result` or `end`.
## Expressions, templates and prompts
One reference syntax, `$name`, works wherever a value is read: `match:`, `with:`, `check:` and prompts.

| Reference | Resolves to |
| `$input` | What this step received (see What each step receives) |
| `$output` | This step's own result, once its action is done: in `say:`, `match:`, a case's `say:`, `split:` and `meta:`. Typed as the result; elsewhere a load error |
| `$run.input` | What the user typed, from any step |
| `$context.key` | A fact passed by the app or server; a missing key reads as empty |
| `$field`, `$field.a.b` | A state field, and paths into it |
| `$run.id`, `$run.steps`, `$run.runs.<step>` | Run metadata |
| `$env.X` | An environment variable |
| `$x._meta`, `$x._meta.confidence` | What the step that made a value tells about it (see Metadata and confidence) |

### Conditions
- `match:`, `check:` and values in `with:` are CEL, with `$` references rewritten before compiling.
- Write `not`, `and`, `or`: they avoid YAML quoting problems (`!$x` at the start of a value is a YAML error).
- Helpers: `has($x)` (present), `first_of($a, $b)` (first present), `size`, `contains`, `startsWith`, `matches`, and `min`, `max`, `avg` of a list of numbers.
- Expressions compile at load: a reference to a name that is no step, saved field or declared state fails `validate`. Paths inside untyped values (tool results) are checked when the step runs.
### Templates
Prompt text and string values use minijinja: `{{ $x }}`, `{% if $x %}…{% endif %}`, `{% for x in $list %}…{% endfor %}`, filters such as `truncate(2000)`. Non-text values render as compact JSON.

A config value that is exactly `$env.X` is replaced at load, and a missing variable is a load error. Inside strings, write `{{ $env.X }}`.
### Prompts
A step's `prompt:` is always the instruction itself, never a path. A step with no action and no `match:` is a prompt step whose text is found by its name:
```yaml
prompts: ./prompts          # a folder (default: ./prompts if it exists), or texts by step name; not both
steps:
  plan:                     # text from prompts/plan.md
    returns: Plan
  review:
    prompt: "Review: {{ $plan }}"
```

| File | Used for |
| `prompts/_system.md` | System prompt for every prompt step |
| `prompts/<step>.md` | That step's prompt |
| `prompts/<step>.system.md` | That step's system prompt |
| `prompts/partials/*.md` | Shared text, `{% include "partials/x.md" %}` |

- No action, no `match:` and no prompt found is a load error that names both fixes.
- Prompt files hold text only; settings stay in the YAML. They count toward the agent's digest, so editing one makes old checkpoints incompatible.
## Steps
`steps` maps names to steps: a graph written as an adjacency list, with no nesting. Each step does one thing, then names where the run goes.
```yaml
steps:
  topic:
    type: classify
    next:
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
    ask: { billing_lead: "Refund {{ $invoice.amount }}?" }
    choices: yes/no
    next: reply
  reply:
    prompt: "Answer: {{ $run.input }}"
```
### Step names
- Names are unique; a duplicate key is a load error, never merged. The order written is kept, and the first step is where a run starts.
- The name is the default `save:` field, the prompt file, the target in `next:`, and the id in tests, traces, asks and `agenz graph`.
- Every declared name (steps, fields, type fields, choices, categories, tools, people) is `snake_case`: lowercase letters and digits joined by `_`, starting with a letter, at most 3 words and 24 characters. Type names have the same limits in PascalCase (`RefundRequest`). Not covered: the agent's `name`, model and gateway names, `$context` keys and literal case values. A longer name fails with `InvalidName`.
### Actions
A step has at most one action:

| Key | Does | Fields |
| `prompt` | Calls the model with this instruction | `system`, `model`, `tools`, `max_tool_rounds`, `on_max_tool_rounds`, `returns` |
| none | Calls the model with the step's text from `prompts:` | as `prompt` |
| `tool` | Calls a declared tool | `with` |
| `ask` | Asks declared people, each their question | `choices`, `pick`, `allow_other`, `timeout`, `default` |
| `run` | Calls an app handler, or an HTTP endpoint in server mode | `with` |
| `return` | Ends the run with this value | a value or record |

A step with `type:` is a ready-made step. A step with no action but `match:` only routes. A step with no action but `say:` hooks only tells people something. Anything else without an action and without a prompt is a load error.
### What each step receives
Steps form a pipeline: each step receives one value, `$input`, and passes one value on.
- The output is passed on whole, once the step has ended. Streamed tokens are events for watchers, never input.
- The first step receives what the user typed, which stays readable everywhere as `$run.input`.
- A step that only decides passes on what it received: routing steps, `classify` and `guard`. Their decision is their result (`$topic`) and picks the edge.
- A step with only hooks passes on what it received; hooks never change what a step passes on.
- An `ask` step passes on the answer. An own-words answer is passed on as the text, while `$<step>` keeps `{other: …}`.
- Every other step passes on its result.
- A step skipped by `on_error: skip` passes on what it received; an `on_error:` target receives what the failing step received.
- An `on_max_tool_rounds:` target receives the prompt step's work so far: `{ input, calls: [{ tool, with, result }] }` (Prompt steps).
- Each branch of `next: [a, b]` receives what the fork passed on; each branch of `split:` receives its own value. A join receives nothing, and so do the steps after it that pass their input on. Reading `$input` in any of them is a load error (`JoinInput`): read the branches by name.
- Defaults read it: a ready-made step works on `$input` unless `from:` says otherwise, and a `tool` step without `with:` sends `$input` when the tool's input has a required field (otherwise `{}`).
- `$input` is typed where it can be: after `extract` it is the record, so `$input.order_id` is checked at load. Where incoming types differ, it is untyped.
### Metadata and confidence
Every value has `_meta` beside it: how sure the step that made it is (`confidence`, from 0 to 1) and any facts it added. It is never part of the value, so types and `returns:` ignore it; `$x._meta.confidence` is always there.
- A step's own rating: a model step's, from the same call (a typed answer comes as `{answer, confidence}`; free text ends with a line `confidence: <0..1>`, which is stripped and never streamed; without one, 0.5). A tool or handler result's top-level `_meta`, which is lifted off the result. A person's answer: 1. A timed-out ask's `default`: 0.
- A step is as sure as the least sure value it read, its own rating included. "Read" is every `$` reference in its prompt, `with:`, `from:` or action that holds a value, plus `$input` when it works on it by default. `match:`, `check:` and hooks don't count.
- `meta: { confidence: … }` combines otherwise: `min` (the default), `max`, `avg`, a number, or an expression giving a number from 0 to 1. The expression may read the step's own result, with `$<step>._meta.confidence` its rating before combining. Other keys of `meta:` add facts.
- A step that passes on what it received passes its `_meta` on too. A skipped step's empty result, and a branch read empty under `wait: first`, have confidence 0.
- A field keeps the `_meta` of its last write; a list, sum or other reducer keeps the lowest confidence of its writes.
```yaml
gather:                                    # after parallel branches
  match: min([$billing._meta.confidence, $history._meta.confidence]) >= 0.7
  next: { yes: reply, no: review }         # unsure: a person looks first
```
### Fields any step may have
| Field | Default | Purpose |
| `next` | the next step written | Where to go; see Flow |
| `split` | none | In place of `next:`: start steps in parallel, each with its own value; see Splitting a message |
| `match` | the step's result | The value `next:` cases match |
| `save` | the step name | The field that gets the result |
| `wait` | `all` | For parallel results: `all`, `first`, or step names |
| `check` | none | Checks values before the step runs: `$invoice.amount: number > 0` |
| `timeout` | `limits.step_timeout` | Time limit, retries included |
| `on_error` | `fail` | `fail`, `skip` (go on with an empty result), a step, or `{ to: step, say: { … } }` |
| `max_runs` | `limits.max_runs` (5) | Runs of this step per run |
| `on_max` | `end` | Where the run goes instead of running the step past `max_runs`: `end`, a step, or `{ to: …, say: { … } }` |
| `say_before`, `say` | none | Tell people something before the action or after success (Telling people) |
| `meta` | `{ confidence: min }` | How the result's confidence combines, and facts to add (Metadata and confidence) |

### Prompt steps
```yaml
review:
  prompt: "Is this reply correct and polite? {{ $reply }}"
  system: Be strict.
  model: fast                     # with named models
  tools: [lookup_invoice]         # the model may call these
  returns: Review                 # a type name; default text
```
- `tools:` may also list `ask.customer` (or `ask`, the model naming who) and `say.customer` (or `say`): see The ask and say tools.
- The model calls tools for up to `max_tool_rounds` rounds (8 by default). Asking for calls in one more round fails the step (`limit`), unless the step has `on_max_tool_rounds:`, its way out there: `end`, a step, or `{ to: …, say: { … } }`. Those calls are not made, and the step ends without a result (nothing saved; `on_error` does not apply). The target receives the work so far, every call of the finished rounds in order with the result the model saw, and so does the edge's message:
```yaml
answer:
  prompt: "Answer from the order records: {{ $input }}"
  tools: [find_order, reply]
  max_tool_rounds: 6
  on_max_tool_rounds: write       # $input: { input, calls: [{ tool, with, result }] }
write:
  prompt: "Reply to the customer from what was found: {{ $input.calls }}"
  tools: [reply]
```
- Ending at `on_max_tool_rounds: end`, the run completes with the last result and `meta.stopped_by` is `max_tool_rounds:<step>`. In a parallel branch, `end` is `UnjoinedBranches`, as for `on_max`.
- With `returns:`, the engine checks the final answer against the type. An answer that doesn't fit goes back to the model with what is wrong, twice at most; then the step fails (`InvalidOutput`). The same holds for `classify`, `extract` and `guard`. There is no setting for it, and mocked answers are never sent back.
- Tool results are untyped and saved as returned. Data is checked where it is used: by a tool's `input`, by `check:` or by `returns:`. Reading a missing path is a step error.
- `validate` warns when the ends of the graph give results of different shapes, and when a run can end right after a tool with `confirm:`.
## Ready-made steps
A ready-made step does a common job with a prompt fixed inside Agenz: the author names the job with `type:` and writes no instructions. `agenz explain <file> <step>` prints its exact prompt and questions.
```yaml
steps:
  topic:
    type: classify                   # unsure counts as the last case
    next:
      charged_twice: order
      damaged: order
      off_topic: refuse
      unclear: clarify
```
- `type:` is `classify`, `extract`, `guard`, `reply` or `summarize`; anything else is a load error with a "did you mean".
- It has no action: `prompt`, `system`, `tool`, `run`, `return` or `classify` on it is a load error. On a ready-made step `ask:` is never the action; it is a setting, on `extract` only.
- The fields any step may have work as usual, except that `classify` has no `match:`.
### Settings
| Setting | Types | Meaning | Default |
| `from:` | all | The value worked on: one `$` reference, no template. Non-text reaches the model as JSON, a missing value as empty text (on `guard` a missing path fails the step) | `$input` |
| `using:` | reply | The facts it may use: a reference or a list | none |
| `ask:` | extract | Who is asked for a missing required field | nobody: the step fails |
| `language:` | extract | Language of that question (`vi`, `fr`, `pt-BR`) | English |
| `model:` | all | A name from `models:` | the agent's model |
| `min_confidence:` | classify | Below this, the result is the last case (a confidence outside 0 to 1 counts as 0) | `0.6` |
| `returns:` | extract | The record type to fill | required |
| `length:` | summarize | `short`, `medium` or `long` | `short` |

### The types
**`classify`** sorts the value into one of its `next:` cases.
- The cases are the categories, names only (no `_`). A case's target is a step, `end`, a parallel list or `{ to: … }`. The model sees only the value and the names.
- The result is the category name. The model decides alone in one call; below `min_confidence` the result is the last case. Unsure usually means vague, so make the last case `unclear` and route it to a step that asks; keep `off_topic` separate.
- It never asks: `ask:` and `language:` on it are load errors.

**`extract`** fills `returns:`, a record type, from the value.
- The model sees the value and the type's fields. Optional fields it can't fill stay empty.
- For each required top-level field it can't fill, in order, it asks the `ask:` person “What is the <field in words>?” in free text, with the value quoted under it, and reads that field from the answer. After 2 answers that don't fit, or without `ask:`, the step fails naming the field. A required field missing inside a nested record fails without asking.
- The result is the record, checked against the type.

**`guard`** decides whether the value is safe to act on: injection or attempts to change the agent's rules, abuse, and requests for someone else's private data.
- The result is `safe` or `{ unsafe: { kind: injection | abuse | private_data } }`. It never asks.
- Empty text is `safe` without a model call. Any other verdict fails the step: nothing passes as safe by default.

**`reply`** answers its value using only the `using:` facts, briefly, in the message's language. The facts come first and the message as one JSON string, so a message cannot pose as facts. When the facts don't answer it, it says so. The result is text, streamed as `token` events.

**`summarize`** shortens the value: `short` is one or two sentences, `medium` a paragraph, `long` a few. Empty text gives empty text without a model call.
### What the engine does
- A ready-made step is one step in events, `max_steps` and state.
- Its asks use the ordinary machinery: `to:` is the `ask:` person, `kind` is `ask`, keys are `<step>.<field>`, then `<step>.<field>.2`. With `language:`, one model call translates the question first (the quoted value is shown as written); mocked tests ask in English.
- A paused step keeps what it learned in its checkpoint, so resuming repeats no model call.
- `classify`, `extract` and `guard` constrain the reply with a response format, so they need models with structured output (`MissingCapability`).
## Flow
After a step the run follows its `next:`; without one it goes to the next step written, and after the last step it ends.

| `next:` | Means |
| `reply` | Go to that step |
| `[a, b]` | Run `a` and `b` in parallel, each receiving what this step passes on |
| `end` | End the run with this step's result |
| a map of cases | Match a value and go where its case says |

### Matching
```yaml
editor:
  ask: { editor: "Publish this report?" }
  choices: EditorDecision
  next:                         # matches the step's own result
    approve: publish
    revise: draft               # $editor.revise.notes is available in draft
    reject: rejected
review:                         # routing step
  match: [$fact_check.ok, $style_check.ok]
  next:
    "no, _": research
    "yes, no": draft
    "yes, yes": editor
```

| Pattern | Matches |
| `approve` | That choice, or that `classify` category |
| `other` | An own-words answer, with `allow_other` |
| `yes` / `no` | A yes/no value (`true` / `false` too) |
| `"gold"`, `3` | That exact value |
| `_` | Anything |
| `"a, b"` | Several values, when `match:` is a list |

- Cases are tried top to bottom; the first match wins. They must cover every value or include `_`; `validate` names a missing case.
- A target is a step, `end` or `[a, b]`; `{ to: step, say: { … } }` also tells people when taken.
- `match:` defaults to the step's result: `match: $review.ok`, `match: has($context.email)`.
- `yes:` and `no:` keys are read with a YAML 1.2 parser; either form works.
### Parallel branches
- `next: [a, b]` starts branches. Each runs its own chain with a snapshot of state and delivers its results when done. Nothing is cancelled because another branch finished first.
- A step that reads branch results waits by its own `wait:`: `all` (default) until every result it reads exists; `first` until one does, the rest reading empty (`has($x)` tells which, `first_of` picks it); or a list of steps.
- A step reached by several branches runs once. Results nobody reads block nothing: those branches keep running, and their writes merge when they finish.
- A failed branch fails every step waiting on it, unless the failed step had `on_error: skip`.
- `validate` checks that what a step waits for can arrive on every path. Branches may nest one level.
```yaml
reply:
  wait: first                   # whichever answer is ready first
  return: { answer: first_of($fast_answer, $smart_answer) }
```
### Splitting a message
`split:` starts several steps in parallel, each with its own value as `$input`: one customer message holding several requests becomes one branch per request.
```yaml
types:
  Requests:
    billing: text?
    shipping: text?
steps:
  sort_asks:
    prompt: "Split the customer's message into its separate requests: {{ $input }}"
    returns: Requests
    split:
      billing: $output.billing
      shipping: $output.shipping
  billing:
    prompt: "Answer this billing question: {{ $input }}"
    next: reply
  shipping:
    prompt: "Answer this shipping question: {{ $input }}"
    next: reply
  reply:
    prompt: "Write one reply from: {{ $billing }} / {{ $shipping }}"
```
- `split:` maps at least two steps to the value each receives, read once the step's action is done (`$output` is its result). It takes the place of `next:`; writing both is a load error, and so is `split:` on a `return` step. A value cannot ask (no inline `ask.<person>(…)`).
- A branch's `$input` has the value's type, without `?`. A value that is a plain path into `$output` or `$input` is checked at load; anything else, `$<step>` included (the field may add up the step's results), is checked when it runs. Its `_meta` is the value's.
- A null value skips its branch: nothing waits for it, and what only it would write reads empty (`has($shipping)` is false). With every value null, the run goes straight to the join.
- Everything else is a parallel group: the join, `wait:`, merging, `JoinInput` and one level of nesting work as for `next: [a, b]`.
### Cycles
Any edge back to an earlier step makes a cycle. Each step runs at most `limits.max_runs` times per run (5 by default), or its own `max_runs:`. A step that would run once more does not run: the run takes its `on_max:` instead, the end by default, or a step. Ending there, the run completes with the last result and `meta.stopped_by` is `max_runs:<step>`, unless an `on_error:` edge brought the run back to that step: a loop that keeps failing fails there with its last error. In a parallel branch the end is no way out (`on_max: end` there is `UnjoinedBranches`), so the default fails that branch; an `on_max` to the branch's own join delivers the branch there. An `on_max` message reads what the step would have received as `$input`:
```yaml
clarify:
  prompt: "Ask what went wrong with the order: {{ $input }}"
  tools: [ask.customer]
  max_runs: 4
  on_max: { to: end, say: { customer: "I still can't tell what went wrong. A person will follow up." } }
  next: topic
```
To leave a loop on other grounds, route on `$run.runs.<step>`:
```yaml
review:
  prompt: "Is this reply correct and polite? {{ $reply }}"
  returns: Review
  match: [$review.ok, $run.runs.reply < 3]
  next:
    "yes, _": send
    "no, yes": reply            # three replies at most
    "no, no": send
```
`agenz graph` (and `agent.graph()`) draws the file as a Mermaid flowchart: default edges, cases, parallel groups, joins, a step's written `max_runs`/`on_max` and `on_max_tool_rounds`, and whom each step and edge tells.
## Asking people
People are declared like tools: a top-level `ask:` block names each person or group and how to reach them. Steps may ask or tell only someone listed there.
### Declaring who can be asked
```yaml
ask:
  admin:
    http: { url: https://ops.internal/approvals }   # POSTs the question
  mod:                                              # a channel plugin
    slack: { channel: "#moderation", token: $env.SLACK_BOT_TOKEN }
  customer: {}                                      # the app delivers it
  anyone: pause                                     # answered via API, AG-UI or A2A
  me: cli                                           # the terminal
```
Without `ask:` there is one person, `user`: the terminal in the CLI, a paused run in the server, the app's handler when embedded.

| Channel | Delivers | The answer comes back through |
| `http` | A POST of the question and answer schema | The response, or the resume API |
| `{}` | The app's handler | The handler, or `resume` |
| `pause` | Nothing; the run pauses | REST resume, AG-UI interrupt reply, A2A message |
| `cli` | A terminal prompt | The terminal |
| any other kind | A channel plugin the app registers | The plugin, or the resume API |

An agent that uses a kind nobody registered fails to start, unless code answers that person.
#### The `http` channel
`http: <url>`, or `url` plus extras named like Python `requests` arguments: `method` (`POST`; the body is always the `AskRequest` JSON, so `data`, `json` and `files` are not taken), `params` (added to the query string), `headers` (may use `$env`), `cookies` (one `Cookie` header), `auth` (`[user, password]` basic auth; other schemes go in `headers`), `timeout` (`5m` per attempt: seconds, a duration or `[connect, read]`; never past the ask's own), `allow_redirects` (`true`), `verify` (`true`, `false` or a CA bundle path), `cert` (a PEM path or `[cert, key]`), `proxies` (`{ http, https, all }`), `retry` (`{ attempts: 3, backoff: exponential }`, retries after the first attempt).

A 2xx with `{"answer": <value>}` answers at once; any other 2xx pauses the run until the receiver calls resume. Timeouts, 408, 429, 5xx and connection errors are retried with the same `Idempotency-Key: <run_id>/<ask key>`; any other status fails the step.
#### Channel plugins
A plugin has a `kind`, an optional `check(person)`, `ask(person, request)` and an optional `say(person, request)`. `person` is `{name, channel, config}` with `$env` resolved.
- `check` is synchronous and runs once per person when the agent is created; an error fails creation, reported at `ask.<name>.<kind>`.
- `ask` is called like a person handler (sync or async, with the call context). It returns the answer, or delivers the question and returns `Defer` to be answered later through `resume`; an error fails the step.
- Registering a kind twice keeps the last; registering `http` replaces the built-in.
Python registers one with `support.add_channel(obj)`, `@support.channel("telegram")` on an `ask` function, or `agent(..., channels=[...])`; TypeScript with `support.channel({ kind, check, ask })`, `support.channel(kind, fn)` or `agent(file, { channels })`; Rust with `AgentBuilder::channel` (a `HumanChannel`). `agenz serve` refuses agents that use plugin kinds; `agenz run` asks those people in the terminal.

An ask goes first to a handler the app registers for that person (`@support.person("admin")`), then the person's channel, else the run pauses with the request naming `to`. A person declared `{}` needs a handler, or the agent fails to start (the server defaults it to `pause`).
### Asking in a step
```yaml
refund:
  ask:
    billing_lead: "Refund {{ $invoice.amount }} for invoice {{ $invoice.id }}?"
  choices: Refund               # a type name, or yes/no
  pick: one                     # one (default) | many, with min and max
  allow_other: true             # also accept own words; default false
  timeout: 24h
  default: reject               # used on timeout
  next:
    approve: full_refund
    partial: partial_refund
    reject: reply
    other: reply                # required with allow_other
```
- `ask:` maps each person to their question, a template (the old `question:` key is a load error).
- `pick: one` gives a choice, or `{ other: text }`; `pick: many` gives `{ picked: […], other: text? }`.
- Several people: `need: any` (first answer wins, default) or `need: all` (a record keyed by person).
- Inside any value: `with: { body: ask.customer("Which draft?", $drafts) }`.
- A timeout without `default` fails the step; `on_error` decides.

A tool with `confirm: admin` (or `confirm: { admin: "Refund {{ $amount }}?" }`) asks before every call; the default question names the tool and its arguments. A “no” skips the call, and the result says it was declined.
### The ask and say tools
An ask is `ask(who, question, choices?)`. A prompt step can let its model write it:
```yaml
clarify:
  prompt: Ask the customer what went wrong, then state their problem in one sentence.
  tools: [ask.customer]           # or [ask]: the model also picks who
  next: topic
```
- `ask.customer` gives the model `ask_customer` with `{ question, choices?, pick?, allow_other? }`; bare `ask` adds `who`. No choices means a free-text answer; `pick` defaults to `one` and `allow_other` to no.
- A call pauses the step like `confirm:`, keyed `<step>.ask.<n>` (ask id `<step>.ask`). The checked answer is the call's result; the model's final reply is the step's result.
- A missing question, unknown person or bad option goes back to the model as an error.
- `say.customer` gives `say_customer` with `{ message, metadata? }` (bare `say` adds `who`). It tells as a `say:` hook does, with `hook: tool`; the result is `delivered` and nothing pauses.
- Mocked runs answer a tool's ask by its key (`clarify.ask.1`) or ask id.
### What the engine does
- It renders the question, builds a request with the choices and a JSON Schema of valid answers, and hands it to the channel. An answer that isn't immediate checkpoints the run, which returns `paused`.
- `resume` checks the answer: picks among the choices, counts within `min` and `max`, matching fields, free text only with `allow_other`.
- Waiting counts toward `limits.wait_timeout` and the ask's `timeout`, not working time. An ask in a branch pauses only that branch.
### Telling people
`say` tells declared people (or `user`) something and goes on at once. It is a hook on a step that does work, or on an edge.
```yaml
approval:
  ask: { bill_leader: "Refund {{ $order.amount }} USD?" }
  choices: Decision
  next:
    approve: refund
    reject: { to: end, say: { customer: "No refund: {{ $approval.reject.reason }}" } }
refund:
  tool: issue_refund
  say_before: { customer: "Refunding {{ $order.amount }} USD now." }
  say:
    customer: "Refunded. Reference {{ $refund.refund_id }}."
    bill_leader: { message: "Refunded {{ $context.order_id }}.", metadata: { refund_id: $refund.refund_id } }
```
- Each person maps to a message template, or `{ message, metadata }` with any value as metadata. Unknown people fail with `UnknownPerson`.
- Order: `say_before:` once the step has its input (before an `ask:` question goes out); the action; `say:`, which can read the step's result; the edge's `say:`; the next step. People go in the order written.
- An `on_error:` edge's messages go as its target starts and see the state before the failed step; reading what that step would have saved is a load error. An `on_max:` edge's messages go the same way (as the run completes, for `end`), and see what the limited step would have received; one that cannot be told fails the run. An `on_max_tool_rounds:` edge's messages go the same way and see the work its target receives.
- A failed action sends no `say:`. With `on_error: skip` neither, but the case then taken still tells.
- An after-message that is not delivered (the channel fails, or the step times out while telling) keeps the action's result; then `on_error` decides: `fail` fails the run, `skip` goes on without it, a step goes there with its edge's `say:`. `return:` steps too. If an `on_error:` edge's own message can't render, the run fails with the step's error, noting it.
- The old `say: x` with `message:` is a load error that shows the hook form.
- Delivery goes to the person's channel, then a `said` event follows. `http` POSTs `{ "type": "say", "key", "run_id", "step", "to", "message", "metadata", "hook" }` with the channel's extras and retries (`Idempotency-Key: <run_id>/<key>`); a non-2xx fails the step. A plugin's `say` errors fail it too. The action is never undone, and an undelivered message emits no `said`. For `pause`, `{}`, `cli` and `user`, the event is the delivery.
- `hook` is `before`, `after`, `edge` or `tool`. `key` is `<step>#<n>.<hook>.<person>`, with `.<branch>` before the hook in a branch; `.tool.<k>` (a say tool) or `.on_error`, `.on_max` or `.on_max_tool_rounds` (that edge, hook `edge`) replaces `.<hook>`. It is the same on every retry and new for each pass of a cycle.
- Mocked runs reach no channel but still emit `said`; tests can expect it with `said:`.
## Limits and timeouts
Every run, step and model call has a time limit, and every run a step limit. All have defaults.
```yaml
limits:
  max_steps: 100        # step runs per run, loops included
  max_runs: 5           # runs of any one step per run; past it, the step's on_max
  timeout: 10m          # working time per run, waiting excluded
  step_timeout: 60s     # per step, retries included
  wait_timeout: 30d     # total time, waiting included
  on_limit: fail        # fail | stop (return the current result)
```

| Limit | Covers | Set by |
| Model attempt | One model call | `models.<name>.timeout` |
| Tool call | One tool call | `tools.<name>.timeout` |
| Step | All attempts and calls of a step | its `timeout`, else `limits.step_timeout` |
| Parallel group | From the split until its results are read | that step's `timeout` |
| Ask | Waiting for one answer | the ask's `timeout` |
| Run | Working time / total time / step runs | `timeout` / `wait_timeout` / `max_steps` |

- A step timeout is a step error, handled by `on_error`. A run limit follows `on_limit`: `fail` (status `failed`), or `stop` (status `stopped`, the current result as `partial`).
- On any timeout, work in progress is cancelled. App callbacks get a cancellation signal; one still running 5 seconds later is abandoned and its result ignored.
- `result.meta.stopped_by` is `max_steps`, `timeout:<id>`, `timeout`, `wait_timeout`, `cancelled` or empty; a run that completed at a step's run limit has `max_runs:<step>`, and at a prompt step's tool-round limit `max_tool_rounds:<step>`.
- Durations: `500ms`, `30s`, `5m`, `2h`, `7d`.
## Models and gateways
Most agents need one line, `model: anthropic/claude-haiku-5-5` (through OpenRouter with `OPENROUTER_API_KEY`). Switching providers is a YAML change.
```yaml
models:
  fast: { use: anthropic/claude-haiku-5-5 }
  smart:
    use: claude-sonnet-5-5
    via: cf                     # gateway; default openrouter
    temperature: 0.2
    max_tokens: 2048
    timeout: 45s                # per attempt; default 60s
    retries: 2                  # default 2
    fallback: [fast]
gateways:
  cf: { type: cloudflare, account_id: $env.CF_ACCOUNT_ID, gateway_id: support-prod,
        provider: anthropic, api_key: $env.ANTHROPIC_API_KEY }
  local: { type: openai, url: http://localhost:8000/v1 }
  internal: { type: custom }    # the app registers a handler with this name
```
A step picks a named model with `model: smart`; without one it uses the first listed.

| `type` | Wire format | Needs |
| `openrouter` | OpenAI-compatible | `api_key` (default `$env.OPENROUTER_API_KEY`) |
| `anthropic` | Anthropic Messages | `api_key` (default `$env.ANTHROPIC_API_KEY`) |
| `openai` | OpenAI Chat Completions or compatible | `url`; `api_key` optional |
| `cloudflare` | Cloudflare AI Gateway | `account_id`, `gateway_id`, `provider`, the provider's key |
| `custom` | An app function | a registered handler |

- Without `gateways:`, `openrouter`, `anthropic` and `openai` exist with their default keys.
- Each gateway reports whether a model supports tools and structured output; `returns:` or `tools:` on one that doesn't fails to load. Unknown models are assumed capable, with a warning.
- Timeouts, 429, 5xx and dropped connections are retried, other client errors never; `Retry-After` is honored within the step's limit. Then each `fallback` is tried in order.
- Token counts and cost add up in `result.meta.usage` and on trace spans.
## Tools and the app
`tools:` is the complete list of what an agent can call. A tool says how it runs, or the app provides it.
```yaml
tools:
  lookup_invoice:
    description: Find the latest invoice for a customer   # shown to the model
    input: InvoiceLookup            # a type name; checks arguments
    command: [./bin/invoice, lookup]
    cwd: ./tools                    # default: the agent's folder
    env: [BILLING_DB_URL]           # env vars passed through
    timeout: 10s
  issue_refund:
    input: RefundRequest
    http:
      url: https://billing.internal/refunds
      headers: { Authorization: "Bearer {{ $env.BILLING_TOKEN }}" }
    confirm: admin
  search_docs:
    mcp: { server: https://docs.internal/mcp, tool: search }
    retries: 2                      # no retries by default
  send_email: {}                    # provided by the app
```

| Runs by | Behavior |
| `command` | No shell. JSON input on stdin; stdout is the result (JSON if it parses, else text). A non-zero exit is an error with stderr. Only listed `env` is passed, plus `PATH` (the agent environment's, else the process's). Refused in server mode unless `allow_commands: true` |
| `http` | The input as a JSON body (default `POST`). A 2xx body is the result; anything else an error |
| `mcp` | A tool on an MCP server, over HTTP or started with `command` |
| `{}` | The app provides it |

- A tool the app registers but the file doesn't list is refused. A listed tool with no runner that the app doesn't provide fails the load.
- The file's description and input win; otherwise they come from the app's registration (docstring, type hints) or the server config. With neither, the model sees only the name and arguments are not checked.

The engine reaches the outside only through one trait, `Host`, so each binding implements one callback table: `call_tool(name, input, cx)` for `{}` tools, `run_handler(name, input, state, cx)` for `run:` steps, `ask(person, request, cx)` for `{}` people (an answer or defer) and `custom_llm(name, request, cx)` for custom gateways. `cx` carries the run id, step, deadline, a cancellation signal (asyncio cancellation, `AbortSignal`) and trace context. Callbacks may be sync (run on a blocking pool) or async; no binding holds the language's global lock while the engine waits.
## Checkpoints and resume
A checkpoint holds everything needed to resume a run in another process.
```yaml
checkpoints: sqlite           # memory (default) | sqlite, or:
checkpoints: { store: sqlite, path: $env.AGENZ_DB, keep: 30d }   # default ./agenz.db; delete finished runs after
```
The app may override it: `checkpoints="sqlite:///runs.db"` or `checkpoints=MyStore()` (any `CheckpointStore`).
- Saved before a question goes out, when the run pauses, after every step (unless `memory`) and at the end.
- A checkpoint holds `schema_version` (1); the agent's name, version and digest; `run_id` and `version`; `input`, `context` and `state`; `threads` (each flow's step, the work done inside it, and a branch's snapshot and buffered writes); `runs` and `steps_executed`; `active_time` and `started_at`; and `pending` asks by ask id.
- `save(cp, expected_version)` is compare-and-set: two workers can't resume the same run (`Conflict`).
- Resuming checks the digest. A mismatch fails with `IncompatibleCheckpoint`, unless `allow_upgrade=True` and the new program still accepts the state, positions and pending asks.
- `memory` lasts the process (`validate` warns if the agent can pause). `sqlite` serves many processes on one machine (WAL mode, one table `runs(run_id PK, agent, status, version, updated_at, body JSON)`).
## Runtime API and events
Every binding has the same operations: load, register, run, stream, resume, get, wait, cancel.
```python
from agenz import agent, Defer
support = agent("support.agent.yaml", checkpoints="sqlite:///runs.db")

@support.tool("send_email")
async def send_email(to: str, body: str) -> dict: ...   # the docstring is the description

@support.person("customer")
async def ask_customer(req):
    await chat.send(req.run_id, req.question, req.answer_schema)
    return Defer()                        # answer later with resume

result = await support.run("I was charged twice", context={"customer_id": "c1"})
await support.resume(result.run_id, {"refund": "approve"})
```
`@support.handler` registers `run:` handlers, `support.stream`, `get`, `wait` and `cancel` work by run id, and `run_sync` is the blocking twin. TypeScript is the same: `await agent(file, { checkpoints })`, `support.tool(name, fn)`, `support.person(name, fn)` returning `Defer`. `agent_swarm` is exported and raises “not implemented”.

| Result field | Set when | Contents |
| `run_id` | always | The run's id |
| `status` | always | `completed`, `paused`, `failed`, `stopped` |
| `output` | completed | The last step's result |
| `partial` | stopped | The current result at the limit |
| `pending` | paused | Open questions, each with its ask id and answer schema |
| `error` | failed | Kind, message, step |
| `meta` | always | Steps, runs per step, working time, usage, `stopped_by` |
| `output_meta` | completed | The output's `_meta`: `confidence` and any facts added |

- `get` and `wait` read the store, so another process can collect a run (`wait` polls every 500 ms). Results stay until `checkpoints.keep` expires.
- `agenz codegen <file> --lang py|ts` generates types for `returns:`, `types:`, tool inputs and the possible outputs, with a typed wrapper.

Events share one versioned JSON schema across bindings:

| Event | Fields |
| `run_started` | `run_id` |
| `step_started` / `step_ended` | `step`, `branch?` / `step`, `duration_ms`, `meta?` (the result's `_meta`) |
| `token` | `step`, `text` |
| `tool_called` | `step`, `tool` |
| `state_updated` | `field` |
| `ask_pending` | `request` |
| `said` | `step`, `branch?`, `to`, `message`, `metadata?`, `hook` |
| `run_ended` | `result` |

OpenTelemetry spans cover each run, step, model attempt and host callback, with `agenz.agent`, `agenz.step`, `agenz.run_id`, model, gateway and usage. Prompts and state are recorded only with `trace_content: true` on the agent.
## Server mode
`agenz serve --config server.yaml` serves agents over HTTP: a native REST API, AG-UI over SSE for interfaces, and A2A v1.0 for other agents. The engine is the same, so an agent behaves the same embedded or served. MCP server mode is deferred to v2.
```yaml
listen: 0.0.0.0:8080
agents: [./agents/*/agent.yaml]          # each served under its name
checkpoints: { store: sqlite, path: /data/runs.db }
auth:
  api_keys: $env.AGENZ_API_KEYS         # comma-separated; or
  jwt: { issuer: "https://auth.example.com", audience: agenz }
context_from_token: [sub, email]          # JWT claims passed as $context; they win over the request's
limits: { max_concurrent_runs: 256, per_agent_concurrent_runs: 64, max_queued_runs: 1024 }
protocols: { rest: true, agui: true, a2a: true }
allow_commands: false
provide:                                  # for tools, handlers and people declared as {}
  tools: { send_email: { http: { url: https://mail.internal/send } } }
  handlers: { log_conversation: { http: { url: https://crm.internal/log } } }
  people: { customer: pause }
```

| Route | Does |
| `GET /v1/agents`, `GET /v1/agents/{agent}` | List agents (name, version, digest); an agent's input, output and answer schemas |
| `POST /v1/agents/{agent}/runs` | Run `{ "input", "context" }` and return the `RunResult` when it ends; `?async=true` returns `202` with `run_id`, `?stream=true` streams SSE |
| `GET /v1/runs/{run_id}` | The latest result; `?wait=30s` long-polls |
| `GET /v1/runs/{run_id}/events` | SSE events, resumable with `Last-Event-ID` |
| `POST /v1/runs/{run_id}/resume` | `{ answers: { <ask_id>: <value> } }` |
| `POST /v1/runs/{run_id}/cancel` | Cancel a running or paused run |
| `GET /healthz`, `/readyz`, `/metrics`, `/openapi.json` | Health, Prometheus metrics, OpenAPI 3.1 |

- Errors are RFC 9457 problem details. SSE messages carry `id` (a per-run sequence number), the event type and its JSON; they are kept until 10 minutes after the run ends.
- **AG-UI**, `POST /agui/{agent}`: `run_started` → `RUN_STARTED`; step events → `STEP_STARTED` / `STEP_FINISHED`; `token` → `TEXT_MESSAGE_*`; `tool_called` → `TOOL_CALL_*` then the result; `state_updated` → `STATE_DELTA` (a JSON Patch of the field); `ask_pending` → an interrupt carrying the `AskRequest`, answered on the next run input; `said` → `CUSTOM` `agenz.said` with `{ step, to, message, hook, metadata? }` (the app decides whether to show it, since `to` may be someone else); `run_ended` → `RUN_FINISHED` or `RUN_ERROR`.
- **A2A**: an Agent Card at `/a2a/{agent}/.well-known/agent-card.json`, from the agent's name, version and description; `POST /a2a/{agent}` is the v1.0 JSON-RPC binding (send, stream, get, cancel), its names exactly as the A2A v1.0 specification has them. A run is a task whose id is the `run_id`, `paused` is `input-required` with the `AskRequest` as a data part, the other statuses are terminal states, and the output is a data artifact.
- Tools with a runner work as declared. `{}` tools, handlers and people come from `provide:`; `{}` people default to `pause`, `cli` pauses, and the server refuses to start while anything is missing or a plugin kind is used.
- Every route but health checks needs an API key (scopable to agents) or a JWT. Bodies are capped (default 1 MiB) and checked against the input schema. TLS belongs to a reverse proxy in v1; native TLS is an optional feature.
- When run slots and queue are full, new runs get `429` with `Retry-After`. A client that disconnects from a run started without `?async=true` cancels it unless `?detach=true`. On SIGTERM the server stops accepting, lets steps finish for `shutdown_grace` (30s), checkpoints and exits. v1 is single-node.
## Validation rules
Loading runs every check and reports every failure at once, in plain words with the line and a fix. Errors block loading; warnings don't.

| Code | Level | Rule |
| `Parse` | error | Valid YAML; no unknown keys (with a “did you mean”) |
| `DuplicateStep` | error | Step names are unique |
| `StepKind` | error | At most one action or a `type:`; otherwise a `match:`, hooks or a prompt |
| `InvalidName` | error | Declared names are `snake_case` (types PascalCase), ≤ 3 words and 24 characters |
| `PromptsBoth` | error | `prompts:` is a folder or a map, and a step's text and system prompt each come from one place |
| `UnknownStep` | error | Every `next`, case target and `on_error` names a step or `end` |
| `UnknownName` | error | Every `$` reference is a step, saved or declared field, or `input`, `context`, `run`, `env` |
| `ReservedName` | error | No step or field is named `input`, `output`, `context`, `run`, `env`, `result` or `end` |
| `ReservedField` | error | A `return:` or `with:` record has no `_meta` key |
| `InvalidMeta` | error | `meta.confidence` is `min`, `max`, `avg`, a number from 0 to 1, or a number expression |
| `UnknownTool` | error | Steps and `tools:` lists use only declared tools |
| `UnknownPerson` | error | `ask:`, `say:`, `say_before:`, `confirm:` and people tools use only declared people (or `user`) |
| `NonExhaustiveMatch` | error | Cases cover every value or include `_` |
| `UnresolvableRead` | error | Every value a step reads is written on every path to it |
| `NestingTooDeep` | error | Parallel groups nest at most one level |
| `ParallelOverwrite` | error | Branches never both write a `last` field |
| `UnjoinedBranches` | error | Branches meet at a join before the run ends; nested groups before the outer join |
| `NoExit` | warning | A loop has a written way out; one that ends only at a step's `max_runs` (and the default `on_max`) is likely a missing edge |
| `JoinInput` | error | A join, or a step it passes its empty input to, doesn't read `$input` (written or by default) |
| `TypeMismatch` | error | Types, tool inputs and patterns type-check where types are known |
| `AskOptions` | error | `min`/`max` only with `pick: many`; `default` is a valid answer |
| `MissingCapability` | error | `returns:` and `tools:` only on models that support them |
| `UnreachableStep` | warning | Every step can be reached from the first |
| `MixedOutput` | warning | The ends give results of different shapes |
| `EndsOnConfirmedTool` | warning | A run can end right after a tool with `confirm:` |
| `FallthroughAfterBranch` | warning | A step reached only from a case falls through; add `next:` |
| `PausableWithMemoryStore` | warning | The agent can pause but checkpoints are `memory` |
| `UnknownModelCaps` | warning | A model's capabilities are assumed |
| `UnusedPromptFile` | warning | A prompt file matches no step |

Whether the app provides every `{}` tool, handler and person is checked when the app loads the agent or the server starts.
## CLI and testing
| Command | Does |
| `agenz init <name>` | A Level 1 agent with every optional field explained |
| `agenz validate <file>` | Every rule; exit 1 on an error; `--json` |
| `agenz run <file> "<text>" [--context k=v] [--mocks <file>]` | Runs it; people are asked in the terminal; `{}` tools need mocks |
| `agenz graph <file>` | The Mermaid flowchart, loops and limits included |
| `agenz explain <file> <step>` | What a step does: settings, fixed prompt, questions, hooks |
| `agenz test <dir or file>` | Runs test files; exit 1 on a failure |
| `agenz resume <run_id> --answer <ask id>=<json>` | Resumes a run from a sqlite store |
| `agenz serve`, `codegen`, `migrate`, `schema` | Server mode, typed wrappers, format upgrades, the JSON Schema |
```yaml
# tests/escalates.test.yaml
agent: ../agent.yaml
input: "I was charged twice"
context: { customer_id: c1 }
mock:
  steps: { topic: billing, review: { ok: false, notes: "too long" } }   # the model's answer, by step
  tools: { lookup_invoice: { id: inv_1, amount: 40 } }
  confidence: { topic: [0.4, 0.9] }       # a model step's rating: one value, or one per run; default 1.0, the last repeats
  people: { refund: { reject: { reason: duplicate } } }   # by ask key
expect:
  status: completed
  ran: [topic, refund, reply]             # in order, not necessarily adjacent
  not_ran: [full_refund]
  runs: { reply: 3 }
  stopped_by: null
  said: [{ to: customer, message: { contains: "refund" } }]
  output: { reply: { contains: "sorry" } }
  meta: { topic: { confidence: 0.4 }, output: { confidence: 0.4 } }   # `_meta` of a step's last result, and of the output
```
- A model call without a mock is an error unless `live: true`.
- Mocks are checked like real values: against `returns:`, categories or choices. A ready-made step's mock is its model's answer: a category, the record (missing required fields are then asked for, and in a mocked run the answer is the field's value), `safe` or `{ unsafe: … }`, or text.
- Matchers: exact value, `contains`, `matches` (regex), `size`, `any`. Tests run in parallel, each with a fresh `memory` store.
- The conformance suite covers every step type, reducer, limit, validation code and event; every binding must pass all of it in CI.
## Example
```yaml
name: refund-desk
model: anthropic/claude-haiku-5-5
types:
  Decision: one of [approve, reject]
ask:
  customer: pause
  bill_leader: pause
steps:
  topic:
    type: classify
    next:
      refund: approval
      off_topic: { to: end, say: { customer: "I can only help with refunds." } }
  approval:
    ask: { bill_leader: "Refund it? They wrote: {{ $run.input }}" }
    choices: Decision
    next:
      approve: { to: end, say: { customer: "Your refund is on its way." } }
      reject: { to: end, say: { customer: "We can't refund this order." } }
```
Two complete agents live in the conformance suite: a support agent with every field and its default (`conformance/agents/47-support`), and a research report pipeline with parallel branches and a review cycle (`conformance/agents/48-research-report`).
