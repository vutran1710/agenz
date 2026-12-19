# A way out at a prompt step's tool-round limit (`on_max_tool_rounds`)

## Why

A prompt step whose model keeps calling tools fails at `max_tool_rounds` with a
`limit` error. The only way on is `on_error`, whose target sees the state from before
the step: everything the model read is lost. A team's answer step read records for 6
rounds, never called `reply`, failed, and the turn settled as `no_reply`. `on_max`
does not help: it counts how often a step starts, and that step started once.

## Decided (by the user)

- An explicit exit, set per step, that is an edge in the graph (not one more round in
  the same step, and nothing implicit).
- Spelled like `max_runs` / `on_max`: `max_tool_rounds` gets `on_max_tool_rounds`.

## Design

```yaml
answer:
  prompt: Answer the customer's question from the order records.
  tools: [find_order, read_policy, reply]
  max_tool_rounds: 6
  on_max_tool_rounds: write        # or end, or { to: write, say: { customer: "…" } }
  next: save
write:
  prompt: "Reply to the customer from what was found: {{ $input.calls }}"
  tools: [reply]
  next: save
```

- Only on `prompt` steps (a prompt key, like `max_tool_rounds`); elsewhere it is an
  unknown key.
- Not written: the step fails at the limit as before (`limit` error, `on_error`).
- Written: when the model asks for tool calls in round `max_tool_rounds + 1`, those
  calls are not made and the step ends without a result (`$answer` stays unset,
  nothing is saved, the run's last result is unchanged). The run takes the edge;
  `on_error` does not apply.
- The target receives the step's work so far as one whole value:
  `{ input: <what the step received>, calls: [{ tool, with, result }, …] }`, every
  call of the finished rounds in order (people tools included; a failed call's result
  is the error the model saw). Its confidence is the step's input's.
- Targets and rules as `on_max`: `end`, a step, or `{ to, say }`. To the end on the
  main thread: the run completes and `meta.stopped_by` is `max_tool_rounds:<step>`.
  In a parallel branch `end` is `UnjoinedBranches`; the branch's own join delivers.
- The edge's messages read what the target receives (`$input` is the work) and go as
  the target starts (or as the run completes, for `end`); key
  `<step>#<n>.on_max_tool_rounds.<person>`, hook `edge`.
- It is an edge everywhere edges matter: `NoExit`, joins, `$input` types (the target's
  `$input` is the work record), reachability, `agenz graph` (dotted, "after N tool
  rounds"), `agenz explain`.
- Test format: `mock.calls.<step>` may be a list of rounds (a list of lists); a flat
  list stays one round.

## Approaches considered

- **Exit to a step (chosen):** visible in the graph; the target sends the reads to the
  model again.
- One last round in the same step with only some tools: no re-sending, but not an
  edge, so the graph does not show it.
- Implicit last round chosen by the engine: no YAML, but the engine cannot tell which
  of the agent's own tools finish the turn.
