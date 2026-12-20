# `split:` — start several steps in parallel, each with its own message

## Why

One customer message often holds several requests ("A-1 arrived broken, and I was
charged twice for A-2"). A step should be able to start several steps at once, each
with its own part of the message, so they run in parallel and their contexts never mix.
Today `next: [a, b]` gives every branch the same value: what the forking step passed on.

## Decided (by the user, 2026-12-20)

- The author decides, in the file (not the model at run time): typed output makes each
  branch's message checkable at load.
- Its own field, `split:`, not a form of `next:`.

## Design

```yaml
types:
  Requests: { billing: text?, shipping: text? }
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

- `split:` is a map `{ step: value }`, in place of `next:` (both on one step is a load
  error, and so is an empty map). Its targets start in parallel once the step has saved
  its result, in the order written.
- Each value is any value position (an expression, a template, a literal, a record):
  evaluated after the step's own save, so `$output` (the step's own result) is
  readable. It becomes that branch's `$input`, typed at load (an optional type without its
  `?`, since a null value skips the branch); its `_meta` is the value's, as for `from:`.
- A value that is null skips its branch: no thread starts, so the join does not wait
  for it, and what only it would write reads empty (`has($billing)` is false).
- Everything else is a parallel group as with `next: [a, b]`: the join is found the
  same way, `wait:`, merging, `ParallelOverwrite`, `UnjoinedBranches`, `JoinInput` and
  one level of nesting all apply; the join receives nothing as `$input`.
- `agenz graph` draws one edge per target labelled with its value; `agenz explain`
  lists them. The schema gains `split`.

## `$output` (decided by the user, 2026-12-20)

- `$output` is the current step's result, typed as the step's result type. It is
  readable wherever the step's result exists: `split:`, `say:`, `match:`, the `say:` on
  `next:` cases and `on_*` edges, `meta:`. In `prompt:`, `with:`, `say_before:` and other
  places before the action it is a load error (`UnknownName`-style message: "`$output` is
  the step's result; it exists only after the action").
- The step's name still works (`$sort_asks`); later steps must use the name.
- `output` becomes a reserved name (steps, fields).

## Implementation shape (builder's call, noted)

`split:` loads as `Next::To { target: Target::Parallel { branches, join, may_write,
with } }`, `with` holding one value per branch (empty for `next: [a, b]`), so every
analysis of parallel groups applies unchanged. At the fork the engine evaluates each
value; a null skips that branch.

## Approaches considered

- `next:` items `{ to: billing, with: … }`: one form for both; the user wanted its own
  field.
- The model starts steps as it would call tools (`calls: [billing, shipping]`): the
  branches are decided at run time and are not checkable at load; not chosen.

## Not now

- One lane per item of a list (the number of branches known only at run time).
- A per-branch input on a single edge or a case (`with:` there), which D-74 dropped.
