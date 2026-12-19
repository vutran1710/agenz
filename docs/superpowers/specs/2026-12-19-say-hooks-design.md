# Telling and asking inline: `say` as a hook, `ask` as one value (0.4.0)

## Why

Every step in a graph should do real work. Telling someone something is a side effect
of work, not work: in 0.3.0 each message is a step of its own (`say: customer` plus
`message:`), so the refund-desk demo has three steps that only talk, and its graph has
9 nodes for 5 jobs. The person who asks or is told, and the words, belong together in
one value.

Goal: the demo is 5 steps (classify, ask the customer in a cycle, a tool in code, ask
the bill leader, an inline command tool), and still tells the customer every outcome.

Non-goals: new channels, new answer shapes, changes to the pipeline (D-72).

## Decided with the user

- `say` is a hook, not a step: it can sit on any step and on any edge.
- On a step it fires before the action (once the step has its input) or after the
  step finishes: `say_before:` and `say:`.
- `say` and `ask` take one inline value, a map `{ person: words }`.
- The dedicated `say` step (`say: x` + `message:`) goes. Breaking, so this is 0.4.0.

## Approaches considered

- Call form `say: customer("words")`: reads like a call, but YAML breaks on `: ` in a
  plain value, so most messages would need the whole value quoted. Rejected.
- Map form `say: { customer: "words" }`: plain YAML, several people in one map. Chosen.
- Hooks as `before:` / `after:` blocks: room for other hooks later, but two words where
  one does for the common case. Rejected for `say:` / `say_before:`.

## The language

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
    say: { customer: "Refunded {{ $refund.amount }} USD. Reference {{ $refund.refund_id }}." }
```

### `ask:` on an ask step

- `ask: { person: question }` replaces `ask: person` + `question:`. The question is a
  template, as before. `question:` is gone: using it is a load error that shows the new
  form.
- Several people: `ask: { admin: "…", mod: "…" }` replaces `ask: [admin, mod]`; each
  gets their own words. `need:` works as before.
- Everything else on an ask step is unchanged: `choices`, `pick`, `min`, `max`,
  `allow_other`, `timeout`, `default`, the answer shapes, the ask key (the step name).
- `confirm:` on a tool: `confirm: admin` stays (default question); the long form
  becomes `confirm: { admin: "Refund {{ $amount }}?" }`.
- `extract`'s `ask: customer` stays a name: its question is fixed inside Agenz.
- The short form inside values, `ask.customer("Which draft?", $drafts)`, is unchanged.

### `say:` hooks

- Value: a map `{ person: message }`, one or more people, each message a template. Every
  person must be declared under `ask:` (or be the implicit `user`): `UnknownPerson`.
- On a step:
  - `say_before:` once the step has its input, before its action runs (for an ask
    step, before the question goes out). Its messages can read `$input` and earlier
    results.
  - `say:` after the step succeeds, before it routes. Its messages can also read the
    step's own result (`$<step>`).
- On an edge: a `next:` case target, an `on_error` step target and an `on_max` target
  take the long form `{ to: <step or end>, say: { … } }` (`on_max` also accepts `end`).
  A plain `next:` carries none: written as a map it means cases, and the step's own
  `say:` fires at the same moment. A message on an `on_error`/`on_max` edge goes as the
  target step starts (or as the run completes); if it fails, that step (or the run) fails. The messages
  go when the run takes that edge, after the step's own `say:`. They see what the
  step's `say:` sees.
- Order within a step: `say_before`, the action, `say`, the edge's `say`, then the
  next step. Within one map, people in the order written.
- A step whose action fails sends no `say:`; with `on_error: skip` the step's `say:` is
  not sent either, but an edge's `say:` is, if that edge is taken. An `on_error` step
  target's `say:` is sent.
- Hooks never change the step's result or what it passes on.
- A step may have only hooks and `next:` (no action): it passes its input on, like a
  routing step. This replaces the dedicated `say` step for the rare message that is not
  tied to work.
- Delivery is unchanged from 0.3.0 `say` (channels, `http` POST, plugins' `say`, the
  `said` event after delivery, mocked runs reach no channel). A message that fails to
  deliver fails the step; for `say:` and an edge's `say:` the action has already run
  and is not undone (a tool's effect stands), so the step's retry policy and `on_error`
  apply to the delivery only, not the action again.
- The `said` event gains `hook`: `before`, `after` or `edge`. Its message key is
  `<step>#<n>.<hook>.<person>` (with the branch suffix as before), the same across
  retries of one message.
- `agenz explain <file> <step>` lists the step's hooks and its edges' hooks.

### Removed

- The `say` action (`say: person` + `message:`), and `message:`. Using them is a load
  error that shows the hook form. No migration tool (as in 0.3.0).

## The demo (5 steps)

```yaml
steps:
  topic:
    type: classify
    min_confidence: 0.5
    next:
      charged_twice: order
      never_arrived: order
      damaged: order
      unclear: clarify
      off_topic: { to: end, say: { customer: "I can only help with refunds for this order. Tell me what went wrong with it: charged twice, never arrived, or damaged." } }
  clarify:
    ask: { customer: What went wrong with this order? }
    choices: Problem
    allow_other: true
    max_runs: 1
    on_max: { to: end, say: { customer: "…same refusal…" } }
    next: topic
  order:
    tool: lookup_order
    with: { order_id: $context.order_id }
    next: approval
  approval:
    ask: { bill_leader: "Refund {{ $order.amount }} USD for order {{ $context.order_id }} ({{ $order.status }})? Problem: {{ $topic | replace('_', ' ') }}." }
    choices: Decision
    next:
      approve: refund
      reject: { to: end, say: { customer: "No refund: {{ $approval.reject.reason }}" } }
  refund:
    tool: issue_refund
    with: { order_id: $context.order_id, amount: $order.amount }
    say: { customer: "Refunded {{ $refund.amount }} USD. Reference {{ $refund.refund_id }}." }
```

The chat shows the customer's `said` messages as the desk's replies.

## Left to the builder

- Where the hook fields live in the program model and how the loader checks them.
- Exact load-error wording for the removed forms (each shows the new form).
- Updating conformance fixtures, examples, bindings' types, docs, the spec copy in
  Claude Docs, CHANGELOG with upgrade notes, and releasing 0.4.0.

## Addendum (2026-12-19, later): edge inputs, the conversation, no `max_runs`

Decided with the user after the design above:

- **An edge can say what its target receives:** `unclear: clarify($in)`. Any target in
  `next:` (plain or a case) may be written `step(<expr>)`; the target's `$input` is that
  value instead of the step's output. Without it, the target receives the step's output,
  as before.
- **`$in` is another name for `$input`.** Both work.
- **The conversation travels in the value, and the engine puts it there.** The engine
  already sees every question asked and every answer given. When an ask step passes its
  output on, the engine embeds the slice of the conversation that led to it (what the
  step received, the question, the answer), shortened when long. So after a tapped
  `damaged`, `topic` sees "I have a delivery issue / What went wrong? / damaged", not
  "damaged" alone. Nothing to write in the agent file. The ask's saved result
  (`$clarify`) stays the answer.
- **A model-written ask:** a step with `prompt:` and `choices:` asks a question the
  model writes from the prompt and the conversation. (Open: how it names who is asked.)
- **`max_runs` and `on_max` are removed from the language.** A cycle needs no marked
  step; `limits.max_steps` bounds every run (the engine's backstop, as today).
  `UnboundedCycle` goes. `$run.runs.<step>` stays, for a `match:` that needs a count.
  This drops the `on_max` edge hook and `on_max: end` rulings above.

The user's sketch of the demo:

```yaml
  topic:
    type: classify
    min_confidence: 0.6
    next:
      charged_twice: order
      never_arrived: order
      damaged: order
      off_topic: refuse
      unclear: clarify($in)
  clarify:
    prompt: ask user to clarify their problems clearly with details
    choices: Problem
    allow_other: true
    next: topic
```
