# `say:` — tell a person something, without asking

## Why

An agent can ask a declared person a question (`ask:`), but it cannot tell someone
something: a refusal to the customer, a note to the bill leader that a refund went out.
Today the only way to get words to a person is the run's output, which reaches only
whoever started the run. The user asked for the counterpart of asking, to a specific
role, generic and not a question, and for a run to be able to end on it or not. They
left the name to me: `say`, which pairs with `ask` and implies no answer.

## The step

```yaml
ask:
  customer: pause
  bill_leader: pause
steps:
  refuse:
    say: customer
    message: I can only help with refunds for an order.
  paid:
    say: bill_leader
    message: "Refunded {{ $order.amount }} USD for order {{ $context.order_id }}."
```

- `say:` names a person declared under `ask:` (or the implicit `user`), like `ask:`.
- `message:` is required: a template, rendered when the step runs.
- The step never waits and never pauses.
- Result: the message as text, saved under the step's name like any result. A run that
  ends on a `say` step has the message as its output; a run can end on one or not.
- It passes on what it received (it only delivers), so a pipeline continues past it.

## Delivery

- Always: a `said` event `{ step, branch?, to, message }` in the run's event stream, so
  an app streaming the run (a chat UI) shows it.
- Then by the person's channel:
  - `http`: one POST of `{ "type": "say", "run_id", "step", "to", "message" }` with the
    channel's extras and retries; a 2xx delivers it, anything else fails the step
    (`on_error:` decides);
  - a channel plugin: its `say(person, message)` if it has one (optional; a plugin
    without it delivers nothing more);
  - `pause`, `{}`, `cli` and the implicit `user`: the event is the delivery (`agenz run`
    prints every event, so a `cli` person sees it in the terminal).
- AG-UI: a `CUSTOM` event named `agenz.said` with `{ step, to, message }`. Not an
  assistant text message: the AG-UI client is whoever started the run, and a message for
  `bill_leader` is not the assistant speaking to the customer. The app decides what to
  show.
- Every delivery carries a key, `<step>#<n>` (and `.<branch>` in a branch), the same on
  every retry of one message, so the `http` channel's `Idempotency-Key` tells a retry
  from the next message of a cycle.
- Mocked tests (`agenz test`): channels are never called; the event is still emitted.

## Not in this change

- An answer, a timeout or a default: that is `ask:`.
- A person handler (`@agent.person(...)`) for `say`: the app reads the event.

## Release

With the pipeline change in 0.3.0.
