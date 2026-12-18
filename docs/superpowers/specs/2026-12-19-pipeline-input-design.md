# Steps as a pipeline: each step's input is the previous step's output

## Why

A step should receive something, the way a stage in a pipeline does, instead of every
step reaching back to the run's first message. Today `$input` is always what the user
typed, so a step that must work on what came before has to name it, and a step reached
from two places needs `first_of(...)`. In the refund demo, `topic` could not loop back
from `clarify` (it would sort the first message again), so the demo grew a second
classify step, `recheck`.

The model the user asked for is source and sink: what a step gives is what the next
step gets.

## The rule

- **Every step receives one value, implicitly.** The first step receives what the user
  typed. Every other step receives what the step that ran before it passed on.
- **`$input` is that value**, in any template, `with:`, `check:` or `match:` of the step.
- **`$run.input` is what the user typed**, readable anywhere (new).
- **What a step passes on:**
  - a step that only decides passes on what it received, unchanged. These are `guard`,
    `classify` and a routing step (no action, only `match:`). Its decision is its result,
    `$screen` / `$topic`, and picks the edge, so `screen → topic` sorts the message, not
    the word `safe`;
  - an `ask` passes on the answer. An answer in the person's own words (`other`) passes on
    as plain text. `$clarify` still holds `{ other: … }`, so routing on `other` is unchanged;
  - a step skipped by `on_error: skip` passes on what it received;
  - every other step passes on its result.
- **Implicit use, no reference written:**
  - a ready-made step works on `$input` (the `from:` default stays "`$input`", which now
    means what arrived); `from:` still overrides;
  - a `tool` step with no `with:` sends `$input` when the tool declares an `input:` type;
    a tool with no `input:` gets nothing, as today;
  - `reply` answers `$input`, and may now take `from:` (`from: $run.input` after a lookup).
- **A prompt is a template, so it places its input itself:** `prompt: "Say hi to
  {{ $input }}"`. Nothing is appended behind the author's back.
- **Parallel branches:** each branch receives what the forking step passed on. A step
  where branches join has no single previous step: reading `$input` there, written or
  implicit, is a load error that says to name the branches' results (`$a`, `$b`).
- **The output of a run** is still the result of the last step that ran.

## What does not change

- The Level 1 example (`prompt: "Say hi to {{ $input }}"`) reads the same and means the
  same: the first step's input is what the user typed.
- `$name` references, `save:`, state, `next:` and matching.
- Test files: `input:` is what the user typed.

## Loader

- The type of `$input` at a step is what its incoming steps pass on. When they agree,
  `$input` has that type and paths into it are checked at load; when they differ, it is
  untyped and checked when the step runs.
- A tool step relying on the `with:` default is checked against the tool's `input:` on
  every incoming path where the type is known.
- `JoinInput` (new diagnostic): `$input` read at a step where parallel branches join.

## Engine

- Each thread carries its current input. A step's `$input` is the thread's input when the
  step starts; when the step ends, the thread's input becomes what the step passes on.
- A branch starts with its parent thread's input at the fork.
- Checkpoints store each thread's input, so a resumed run continues with the same value.

## Existing agents

`$input` used after the first step to mean the first message becomes `$run.input`:
conformance, examples, live tests, fixtures, docs, `agenz init`, the site. No migration
tool (as with ready-made steps).

## The demo

`clarify` goes back to `topic` for every answer: a button's choice name or the
customer's own words is what `topic` sorts next. `recheck` and `first_of` go.
`clarify` gets `max_runs: 1, on_max: refuse`, so a second unclear message is refused, and
the graph has its cycle again. The approval question reads `$topic`.

## Approaches considered

- **Pipeline, `$input` is what arrived (chosen).** One meaning per step, no new name in
  templates; the first message stays reachable as `$run.input`.
- **Keep `$input` as the first message and add `$in` for what arrived.** Nothing existing
  changes, but two near-identical names, and the pipeline would be a second layer instead
  of the model.
- **`first_of` in `from:`.** Fixes the demo only; a step still reaches back by name.

## Calls I made (for review)

- Steps that only decide pass their input through, and their decision stays `$name`.
- Own-words answers pass on as plain text.
- `on_error: skip` passes on what the step received.
- A prompt step does not get its input appended; it uses `{{ $input }}`.
- `reply` may take `from:`.
- The demo's `clarify` sends every answer back through `topic`, at the cost of one model
  call when a button is picked.

## Release

Part of 0.2.1 (unpublished). Spec, design docs (`07-execution.md`, a new decision in
`05-decisions.md`), schema descriptions, CHANGELOG and the Claude Doc copy of the spec
change with it.
