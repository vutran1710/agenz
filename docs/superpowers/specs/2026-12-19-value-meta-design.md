# `_meta` and confidence on every value

Status: draft, for approval. Date: 2026-12-19.

## Intent

Every value a step passes on or saves carries metadata, read as `$x._meta`, and `_meta.confidence` is
always there. A step that gathers several results, for example a join after parallel branches, can then
look at how sure each result is and either go on or send the batch to a person for review first.

The user's words: "Any arbitrary answer has confidence, so `$input._meta.confidence` should always
present. `_meta` should always present, ignored during validation if applied." And: "a step producing an
input could add metadata, eg confidence."

## Goals

- `$x._meta` resolves for every value reference: `$input`, `$run.input`, `$<step>`, `$<field>`, and paths
  into them (`$order.amount._meta` is the `_meta` of `$order`).
- `_meta.confidence` is always a number in `[0, 1]`.
- Model steps rate their own answer in the same call. There is no extra call and no setting (decision:
  option 1, "same call").
- A step's confidence combines its own rating with the confidence of what it read, by `min` (default),
  `max`, `avg` or a CEL expression the author writes in `meta: { confidence: … }`.
- A step can add its own metadata fields with `meta:`.
- Schema checks never see `_meta`. A `_meta` object that a tool or handler returns at the top of its
  result is taken as that value's metadata and removed before any check.

## Non-goals (decided later, not now)

- Splitting one value into lanes, or one lane per ask in a message.
- Lineage in `_meta` (`from`, a parent, ids) and a run-wide map of the hierarchy in `$context._meta`.
  The user: "'From' require new field which im not ready."
- A new review or gather step kind. Gathering uses what exists: `match:`, `check:`, `next:` cases.
- Showing confidence in the chat demo.

## Anti-goals

- `_meta` never changes a value. It is never rendered into a prompt by `{{ $x }}`, never in what a
  tool receives, and never in a mocked or returned value.
- No knob for how confidence is computed. The engine owns it.
- No extra model call, and no repair loop just for a missing rating.

## Decisions

### Where confidence comes from

A step's confidence combines two things: its **own** rating, and the confidence of the values it
**read**. The author picks how they combine, with `meta: { confidence: … }`. The default is `min`.

| Step or value | Own rating |
| --- | --- |
| The run's input (`$run.input`, the first `$input`) | 1.0 |
| A person's answer (an `ask` step, an ask tool, an inline `ask.<person>(…)`) | 1.0 |
| An ask's `default:` after a timeout | 0: nobody answered, which is what review is for *(my call)* |
| A model step (prompt steps, `extract`, `reply`, `summarize`, `guard`, `classify`) | the model's rating of its answer, from the same call |
| A tool or handler result whose top level has `_meta.confidence` | that number |
| Any other `tool`, `run` or `return` result, an expression value | 1.0 |
| The empty result of a step skipped by `on_error: skip`, or a branch result read empty under `wait: first` | 0, and nothing is combined |

How they combine, set per step:

```yaml
summary:
  type: summarize
  meta: { confidence: min }       # min (default), max or avg of own and every value read
gather:
  wait: all
  meta: { confidence: "avg([$billing._meta.confidence, $history._meta.confidence])" }
```

- `min`, `max` and `avg` take the step's own rating together with the confidence of every value it read.
  With `min`, the default, doubt is never lost along the way: a `summarize` after an `extract` rated 0.3
  is at most 0.3.
- Anything else is a CEL expression, written like a `with:` value. It reads whatever it names, including
  the step's own rating as `$<step>._meta.confidence` (the rating before combining), and may use the new
  list helpers `min`, `max` and `avg`.
- **What "read" means** *(my call)*: every `$` reference in the step's prompt, `with:`, `from:` or
  expression that holds a value when the step runs, plus `$input` when the step works on it by
  default. Empty and missing values don't count, so `first_of($fast_answer, $smart_answer)` reads only
  the one that arrived. A reference on the untaken side of a condition still counts, which errs low,
  never high. This stays a compile-time list (`expr_roots`, `template_roots`) plus a presence check.
- **Mixed cases** *(my calls)*:
  - A tool behind `confirm:` is a tool like any other: the person approved the call, not its result. A
    declined call's own rating is 1.0, because a person said no.
  - A `with:` that holds an inline ask reads the answer (1.0) along with its other values.
  - `extract` that asked a person for missing fields keeps the model's rating as its own.
- `classify` already returns `{ class, confidence }`. Its confidence is now kept, on `$topic._meta`.
- A step that passes on what it received (routing steps, `classify`, `guard`, hook-only steps, skipped
  steps) passes the received value on with its `_meta` unchanged. Its own result (`$topic`) has its own
  `_meta`.

### How a model step rates itself (same call)

- **Typed answers** (`returns:`, `extract`, `guard`, `classify`): the response format is
  `{ "answer": <the type>, "confidence": number 0..1 }` (the own rating), unwrapped by the engine. The existing answer
  check and repair (two tries, then `InvalidOutput`) covers the whole format, so a missing confidence is
  repaired like any other bad answer.
- **Free text** (prompt steps without `returns:`, `reply`, `summarize`): the engine's system text asks the
  model to end with one last line `confidence: <0..1>`. The engine strips that line from the result.
  Token events hold back any text after the last newline that could still be that line, so the stream
  never shows it.
- A free-text reply without a readable last line gets confidence 0.5, with no retry. A missing rating
  means the model did not say, and 0.5 is neither trust nor alarm. *(Builder's note: my call.)*
- With tool calls, only the final answer is rated.
- `agenz explain` shows the added instruction and format, as it shows every fixed prompt.

### `meta:` on a step

```yaml
lookup:
  tool: find_order
  meta: { source: crm, confidence: "$lookup.found ? 0.9 : 0.3" }
```

- A map of names to values, written like `with:` values (CEL), evaluated after the action, reading the
  step's own result by its name. The fields are merged into the result's `_meta`.
- `confidence` is `min`, `max`, `avg` or an expression (above). An expression must give a number in
  `[0, 1]`, checked at load where the type is known and when the step runs otherwise (a step error).
- `meta:` is one of the fields any step may have. On a step that passes its input on, it applies to the
  step's own result, not to the passed-on value.

### Reading it

- `$x._meta` is a record: `confidence` (number) plus whatever `meta:` or a tool added. It type-checks at
  load: `$x._meta.confidence` is a number, and other fields are untyped.
- A type field can't be named `_meta`: names already start with a letter (`InvalidName`), so nothing new
  is needed there.
- A record written in the file (`return:`, `with:`) with a `_meta` key is a load error
  (`ReservedField`): use `meta:`. Only tool and handler results, which come from outside, may carry a
  top-level `_meta`, and it is lifted off before any check.
- `._meta` after a reference always means metadata. `$context.<key>._meta` is 1.0: facts the app passed.
- A state field keeps the `_meta` of its last write. A field with any other reducer (append, union, sum,
  highest, lowest, …) keeps the lowest confidence of all its writes, plus the other fields of the last
  write: a combined value is only as sure as its least sure part *(my call)*.
- Example, a join that sends doubtful results to review:

```yaml
gather:
  wait: all
  match: min([$billing._meta.confidence, $history._meta.confidence]) >= 0.7
  next: { true: answer, false: review }
```

### Outside the engine

- `RunResult` gets `output_meta`, the output's `_meta`, in Rust, Python, Node and the server's responses.
- The `step_ended` event gets `meta`, the step's result's `_meta`.
- Checkpoints store metadata next to each value: per state field, and for a thread's `input` and `last`.
  Old checkpoints without it load with confidence 1.0 and nothing else.
- Test files: `mock.confidence` (today classify only) now applies to any model step, default 1.0.
  A new `expect.meta:` checks metadata by step name, plus `output` for the run's output, with the
  existing matchers: `meta: { topic: { confidence: 0.4 }, output: { source: crm } }`. Mocked ratings are
  exact, so no numeric comparison matcher is needed *(my call)*.

## Approaches considered

1. **A side channel (chosen).** The engine stores `_meta` next to each value and `$x._meta` reads it.
   Values stay exactly as they are, so text stays text and nothing that renders or sends values changes.
2. **`_meta` as a real key inside every value.** That only works for records: text, numbers and lists
   would have to be wrapped, which changes every template, tool input and output. Rejected.
3. **Metadata per step only (`$run.meta.<step>`).** Simpler to store, but `$input._meta` would not work
   and a value would lose its metadata when passed on. That is against the user's requirement.

## Release and docs

- Ships as 0.5.0. It is additive, except that a `_meta` key in a record written in the file is refused.
- Update the spec (`docs/spec/agenz-v1.md` and the Claude Doc copy), the site's docs and the conformance
  fixtures (valid ones, plus invalid `ReservedField` and `meta.confidence` out of range).

## Left to the builder

- Names inside the engine and the checkpoint layout.
- The exact instruction wording for the rating, provided `agenz explain` shows it.
- How expressions resolve `_meta` (a virtual field in the scope or a rewrite at compile time).
