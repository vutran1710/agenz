# Ready-made steps — design

Date: 2026-12-18. Ships in Agenz 0.2.0.

> **Changed in 0.3.0:** classify no longer asks anyone. It decides by the model alone, and
> below `min_confidence` the result is the last case; `ask:` and `language:` are extract
> only. See D-71 in `docs/design/05-decisions.md`. The classify ask below is history.

## Why

Building the chat demo, an Agenz author (Claude) wired a classify step wrong. A "try again" loop sent
the customer's picked answer (`damaged`) back through the classifier, concatenated with the
off-topic message that started the run, and the model turned it away again. The engine did what
the file said. The format made the wrong design the obvious one: a hand-written clarify step, a
loop back, and a template that glued texts together, plus a category description that quietly
acted as an instruction.

The owner's conclusion: if the author of the runtime can get it wrong, an ordinary user will. The
most common jobs should be **ready-made steps**: the author names the type and says where each
result goes. The prompt is written once, inside Agenz, and tested there. Nothing about it can be
steered from the agent file.

## Goals

- An ordinary author gets the common jobs right by writing `type:` and `next:` (or one or two
  settings), with no prompt to write and no loop to wire.
- When a ready-made step cannot do its job, it asks the person named in `ask:` instead of guessing,
  the same way in every type. Without `ask:`, it takes its stated fallback.
- A ready-made step is one step, under the author's name for it, everywhere the author looks:
  traces, events, `agenz graph`, checkpoints, test mocks, error messages.
- Nothing an author writes can act as an instruction to the model inside a ready-made step.

## Non-goals (0.2.0)

- Ready-made types defined by apps or plugins. Only Agenz ships them.
- A `judge` type (its criteria would be instruction text). Authors use a prompt step that returns
  `{ ok, reason }`.
- Non-model classifiers (embeddings, rules): still the spec's open question 4.
- `agenz migrate` rules for the removed `classify:` action. Old files fail to load with a message
  that says what to write instead.

## Anti-goals (failure even if it works)

- An author can steer a ready-made step with prose: an instruction, a description, a long name.
- Hidden or generated steps show up where the author looks (`topic.ask` in a trace, a test, an
  error).
- A resumed run repeats a model call it already made, and so can take a different path.
- A ready-made step guesses where it should have asked.

## Decisions made with the owner

1. **Ready-made steps are written `type: <name>`.** Plain steps keep their action keys (`prompt`,
   `tool`, `ask`, `run`, `return`). `type:` means "this step comes wired".
2. **The prompts are bare:** fixed inside Agenz. A ready-made step takes data and settings only. It
   refuses `prompt:`, `system:`, descriptions and any key not in its list. Changing a fixed prompt
   is an Agenz release.
3. **The starter set:** `classify`, `extract`, `guard`, `reply`, `summarize`.
4. **Classify categories are names only**: no descriptions.
5. **Names are short, everywhere** (rule below).
6. **The `classify:` action is removed.** One classifier, the ready-made one. Custom sorting is a
   prompt step that `returns:` a `one of` type, routed by `next:` cases, which already works.
7. **Built into the engine** (approach A below).
8. **Version 0.2.0**, no migrate rule.
9. **`ask:` is explicit.** Without it, nobody is asked: a classify step can sit mid-graph, sorting
   something no person wrote. The people model doesn't change (`user` exists only when the agent
   has no `ask:` block, as today).

## Approaches considered

- **A. Built into the engine (chosen).** Each type is its own kind of step, executed by the engine.
  The fixed prompts live in one engine module. Asking reuses the ask machinery that tool
  `confirm:` already uses, and in-step progress is kept the way a prompt step keeps its conversation
  across a pause. To everything outside the engine, a ready-made step is one ordinary step.
- **B. Expanded at load into plain steps.** The engine stays unchanged, but hidden steps (a prompt,
  an ask, a loop) would appear in events, the graph, error messages and test mocks. Rejected:
  authors would debug steps they never wrote.
- **C. A standard library of agent files called as sub-agents.** The prompts would be readable
  files, but this needs sub-agent calls and asks passed through them, which don't exist. Readable
  files also invite copying and editing, against decision 2. Rejected.

## The format

### A ready-made step

```yaml
steps:
  screen:
    type: guard
    next: { safe: topic, unsafe: refuse }
  topic:
    type: classify
    next:
      charged_twice: order
      never_arrived: order
      damaged: order
      off_topic: refuse
```

- `type:` is one of `classify`, `extract`, `guard`, `reply`, `summarize`. An unknown type is a load
  error with a "did you mean".
- A step with `type:` has no action key. `prompt`, `tool`, `run`, `return`, `system`, `classify`
  or `description` on it is a load error. On a ready-made step, `ask:` is the setting below, not
  the `ask` action.
- Fields any step may have (`next`, `match`, `save`, `wait`, `max_runs`, `on_max`, `check`,
  `timeout`, `on_error`) work as on any step, unless a type says otherwise.

### Settings

| Setting | Types | Meaning | Default |
|---|---|---|---|
| `from:` | classify, extract, guard, summarize | The one value the step works on: a single `$` reference, no template. Non-text values are given to the model as compact JSON. | `$input` |
| `using:` | reply | The facts the reply may use: a `$` reference or a list of them | none |
| `ask:` | classify, extract | Who is asked when the step is stuck: a declared person (or `user` when the agent declares none) | nobody: classify takes its last case, extract fails |
| `language:` | classify, extract | The language of the question and choice labels a person sees: a code such as `vi`, `fr`, `pt-BR` | English |
| `model:` | all | A name from `models:`, as on a prompt step | the agent's model |
| `min_confidence:` | classify | Below this, the model counts as unsure | `0.6` |
| `returns:` | extract (required) | The record type to fill | — |
| `length:` | summarize | `short`, `medium` or `long` | `short` |

`from:` takes a single reference on purpose: no templates means nothing to glue together.

### The types

**`classify`** sorts the value into one of its `next:` cases.
- The cases are the categories. Each case is a name, and its target is a step, `end`, or a
  parallel list. `_` is not allowed: every category is named. The model sees only the value and
  the category names.
- Result: the category name (`$topic` is `"damaged"`).
- When the model's confidence is below `min_confidence`, the step asks the `ask:` person a fixed
  question, "Which of these fits best?". Every category is a choice, labelled with its name in
  words (`charged twice`), including the last one, and `allow_other` is on.
  - A pick is the result. The model does not run again.
  - An answer in their own words (`{ other: text }`) is sorted again, that text alone. A confident
    result is the answer; if still unsure, the person is asked again.
  - After 2 asks without a result, the step's result is the last case.
- Without `ask:`, an unsure result is the last case (0.1.1's behaviour).
- The person's own words are not kept: the result is the category, so `next:` matches it. A later
  step that needs to show why can show the category (`Problem: {{ $topic }}`). *(My call.)*
- It never asks when the model is confident, including when it confidently picks the last case. A
  clearly off-topic message gets the clear rejection, and a catch-all like `other: reply` keeps its
  meaning.

**`extract`** fills `returns:`, a record type, from the value.
- The model sees the value, and the type's field names and types.
- Optional fields it can't fill stay empty.
- For each required field it can't fill, in field order, it asks the `ask:` person "What is the
  <field in words>?" (`What is the order id?`), with free text only. The answer is extracted into
  that field by the model, which extracts only that field from it. After 2 asks for one field, or without `ask:`, the step fails with a plain message
  naming the field, and `on_error:` decides.
- Result: the filled record, validated against the type.

**`guard`** decides whether the value is safe to act on.
- It looks for prompt injection or attempts to change the agent's rules, abuse, and requests for
  someone else's private data.
- Result: `safe`, or `{ unsafe: { kind: injection | abuse | private_data } }`, so `next:` has the
  cases `safe` and `unsafe`, and `$screen.unsafe.kind` says why.
- It never asks.

**`reply`** writes the message to the person who started the run.
- It answers `$input`, using only the `using:` facts, in the language `$input` is written in,
  briefly. If the facts don't answer it, it says so rather than inventing.
- Result: text. Tokens stream as `token` events, like a prompt step's.
- It never asks.

**`summarize`** shortens the value: `short` is one or two sentences, `medium` a paragraph, `long`
a few paragraphs. Result: text. It never asks.

### Short names

Every name an agent declares follows one rule: step names, state fields, `save:` fields, type field
names, choice names, classify categories, tools and people.
- `snake_case`: lowercase letters and digits, words joined by `_`, starting with a letter.
- At most 3 words and 24 characters.
- Type names follow the same limits in PascalCase (`RefundRequest`).
- Not covered: the agent's own `name` (it keeps its rule), model and gateway names, `$context`
  keys, environment variables, and literal values in `next:` cases (`"gold"`, `3`).
- A violation is a load error that names the thing and says the limit, e.g.: ``category
  `refund_unless_they_ask_for_more` is 5 words; a name is at most 3 words and 24 characters``.

Every name in the repo's agent files already fits; the longest is `refund_request`, at 14 characters.

### The removed classifier

A step with `classify:` fails to load: ``the `classify:` action was replaced by `type: classify`
in 0.2.0: categories are names only (descriptions and `unsure:` are gone), and it reads `from:`
(default `$input`)``.

## How the engine runs them

- **One step.** A ready-made step emits `step_started`/`step_ended` under its own name. It is
  counted once toward `max_steps`, and its result is saved under its name (or `save:`).
- **What the person sees.** The questions are fixed, but the person asked may not have written the
  value (`from: $ticket.body`, or `ask: billing_lead`), and the engine can't know who did. So the
  question always quotes the value under the fixed text. This needs no new request field.
  *(My call.)*
- **Language.** With `language:`, one model call translates the fixed question and the choice
  labels before the first ask. It is kept in the step's progress, so later asks and resumes reuse
  it. Answer values stay the category names, and the quoted value is shown as written. Mocked tests
  skip the call and use English. *(Owner asked for it; the mechanics are my call.)*
- **Asks** use the existing machinery: the request names the step, `to:` is the `ask:` person,
  and `kind` is `ask`. For the first ask in a step run, the key is the step name (`topic`); for
  later ones, the builder picks a scheme consistent with existing keys (`<step>.confirm.<n>`).
  Answers are checked against the request's answer schema like any ask.
- **Nothing is repeated on resume.** A paused ready-made step keeps what it already learned (the
  model's results, the answers, how many asks it made) in its step progress, the same way a prompt
  step keeps its conversation, so the resumed step continues from where it paused.
- **The fixed prompts** live together in one engine module, one per type. Each is plain text the
  builder writes. The model's reply is constrained with a response format where the gateway
  supports it, as `classify` does today.
- **Program digest.** Ready-made steps are part of the program, so old checkpoints don't resume on
  0.2.0 (`IncompatibleCheckpoint`), as for any format change.

## Tools around them

- **`agenz explain <file> <step>`** prints what a ready-made step will do: its type, its settings
  with their defaults filled in, and the exact fixed prompt and questions. For a plain step it
  prints the step's action and fields.
- **`agenz graph`** shows a ready-made step like any step, labelled with its type (`topic` /
  `classify`). The demo's live graph does the same.
- **`agenz test`** mocks a ready-made step by its name:
  - `mock.steps` gives the model's result (`topic: damaged`, `topic: { class: damaged,
    confidence: 0.3 }`, `screen: { unsafe: { kind: injection } }`, a record for `extract`, text
    for `reply` and `summarize`);
  - a step that calls the model more than once in one run (classify sorting a person's own words)
    takes `mock.confidence` as a list read per call, the last one repeating, the way
    `mock.tool_sequences` is read per call. `mock.steps: { topic: damaged }` with
    `mock.confidence: { topic: [0.3, 0.9] }` is unsure first, then sure. *(My call.)*
  - the model never runs in a mocked test, so an answer to an `extract` field question
    (`mock.people`) is taken as the field's value. *(My call.)*
  - `mock.people` answers its asks by step name;
  - like prompt steps, a ready-made step without a mock is an error unless the test sets
    `live: true`.
- **`agenz schema`** and **`agenz init`** include `type:` and the settings. The init template
  shows one ready-made step, commented out.
- **`agenz codegen`** types each ready-made step's result: a union of category names for
  `classify`, the `one of` shape for `guard`, the record for `extract`, text for the rest.
- **Bindings:** no new API. The Python and TypeScript docs, `.pyi` and `.d.ts` comments, and
  examples that use `classify:` are updated.

## Testing

- The user wants table-driven tests (rstest, pytest parametrize, vitest each), one test per fixture
  file.
- **Loader:** valid and invalid fixtures for every type and setting, every refused key, the
  removed `classify:` action, and the name rule (each kind of name, and the limits of 3 words and
  24 characters).
- **Engine:** mocked tests per type: the confident path; classify unsure → pick; unsure → own words
  → confident; unsure twice → last case; no `ask:`; extract missing field → asked → filled;
  missing twice → fails; pause and resume at each ask with no repeated model call (count the mock's
  calls).
- **Fixed prompts:** snapshot tests pin each prompt's exact text, so a change is visible in review.
  A small live test set per type (`live: true`) checks behaviour against a real model. It runs by
  hand before a release, not in CI, which has no model key.
- **Conformance suite:** the 11 agents and invalid fixtures using `classify:` are rewritten, and
  new conformance agents cover each type.

## Docs and rollout

- `docs/spec/agenz-v1.md`: a "Ready-made steps" section after Steps; the `classify` row leaves the
  actions table; the name rule goes under Step names; the Four levels table lists ready-made steps
  (classify at Level 3); the examples are updated. The owner's Claude Doc spec is theirs to edit;
  the changed sections are offered to them, not written there.
- README, site docs, `examples/support`, bindings READMEs: updated to `type: classify`.
- **Chat demo (`examples/web/chat`):** uses `type: guard` then `type: classify` with names only
  (`charged_twice`, `never_arrived`, `damaged`, `off_topic`) and `ask: customer`. The hand-written `clarify` step and
  its loop go away. The demo keeps its inline tool and its tool provided in code.
- **Release:** `CHANGELOG.md` gets a 0.2.0 entry that lists the removed `classify:` action and the
  name rule as breaking changes. The version goes to 0.2.0 through `scripts/set_version.py`, and
  the GitHub release publishes to npm and PyPI as before.

## Left to the builder

- The fixed prompts' wording, within the behaviour above.
- The key scheme for a step's second and later asks.
- Where the type and settings live in `agenz-model` and the loader.
- The exact load-error wording, as long as it names the thing and says what to write instead.
- The live test cases per type.
