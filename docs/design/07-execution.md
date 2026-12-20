# 07 · Execution semantics

How the engine runs a compiled `Program` (`crates/agenz-model/src/program.rs`). The
spec (`docs/spec/agenz-v1.md`, "Steps", "Flow", "Asking people", "Limits and
timeouts", "Checkpoints and resume") says what a user sees; this file fixes the details
it leaves open. Decisions with a number are in `05-decisions.md`.

## Run input and scope

A run starts with `RunInput { input: String, context: Map }`. State starts empty. The
main thread (thread 0) starts at the first step written.

Names an expression or template can read:

| Name | Value |
| --- | --- |
| `$input` | What this step received (below) |
| `$run.input` | The run's input text, what the user typed |
| `$context.k` | `context["k"]`; a missing key reads as null |
| `$field`, `$field.a.b` | A state field as this thread sees it; an unset field reads as null, a missing path is a step error (below) |
| `$run.id`, `$run.steps`, `$run.runs.<step>` | Run id, step runs so far, runs of one step |
| `$env.X` | Environment variable (also resolved at load when a config value is exactly `$env.X`) |
| `$_` | Inside a `check:` rule: the value checked |

**Missing paths.** Reading a key that a value does not have (`$invoice.amount` when
the tool returned `{"id": "inv_1"}`), or a key of null or of a non-object, is a step
error of kind `eval` that names the step and the path; the step's `on_error` decides.
Three things never fail: `has(...)` (false), `first_of(...)` (skips it), and a choice
that was not picked (`$refund.partial` is false/null). In `check:` a missing value fails
the check (kind `check`). In templates, printing a missing path is the same step error,
while testing one in `{% if %}` is false; an unset field prints as empty text.

**What a step receives (D-72).** Each thread carries `input`, the value its next step
receives (`Thread.input`, kept in checkpoints, so a resumed step receives the same
value). The main thread starts with the run's text. When a step completes, the thread's
`input` becomes what that step passes on, whole, once the step has ended (streamed
tokens are only events): its input for a routing step, a step with only hooks, `classify`
and `guard`; the text for an own-words answer (`{"other": "..."}`) to an `ask`
with `allow_other`; its result for every other step. `on_error: skip` and an
`on_error:` target keep the step's input. A fork hands its output to every
branch; a join receives `null`, so neither it nor a step it passes that on to reads
`$input` (`JoinInput`, checked at load). The main thread starts with the run's text; a
thread saved before 0.3.0 has no `input` and reads the run's text. The loader types
`$input` per step from the steps that lead into it (`flow_in.rs`): the type they pass on
when they agree, otherwise untyped.

A choice value is `"approve"` (a choice without fields) or `{"partial": {"amount": 40}}`.
`$refund.partial` is the choice's fields when that choice was picked (`true` for a
choice without fields) and null/`false` otherwise, so it works as a condition and as a
path (`$refund.partial.amount`).

## Threads

A run is a set of threads (`Checkpoint.threads`). Each has a status, the step it runs
next (`at`), the result of the last step it ran (`last`), and engine-owned `progress`
for work done inside the current step.

`next: [a, b]` (a `Target::Parallel`, or a case whose target is a list) is a **fork**:

1. One branch thread starts per target, in order. Each gets `Branch { parent, fork,
   group, index, join, state, writes, may_write }`: `state` is a snapshot of the
   forking thread's view, `writes` its own buffered writes, `may_write` the fields the
   loader found it can write before the join.
2. The forking thread moves to the **join**, the step every branch reaches
   (the loader computes it: the nearest common post-dominator of the targets; no join
   is `UnjoinedBranches`). It waits there by the join's own `wait:`.
3. A branch thread runs its chain of steps on its own state. It stops when it reaches
   the join: status `Delivered`, nothing more runs on it. The join runs once, on the
   forking thread.

`split: { step: value }` is a fork too (`Target::Parallel` with `with`, one
`SplitInput` per branch). When the step follows it, each value is evaluated on the state
after the step's save, with `$output` bound to the result; a null value drops its branch
(and its `may_write`) before the fork, so the join never waits for it. Each branch
thread starts with its value as `input` and that value's `_meta` as `input_meta` (the
one root it reads, or the least sure of several). With every value null, no branch
starts and the forking thread goes straight to the join.

A branch may fork once more (one level; deeper is `NestingTooDeep`); the inner group's
join must come before the outer join (else `UnjoinedBranches`).

### Waiting

Before a thread T runs step S, it looks at T's **unmerged children**: branch threads
whose `parent` is T that have not been merged yet. The relevant ones are those whose
`may_write` meets `S.reads`. By `S.wait`:

- `all`: wait until every relevant child has delivered (or failed).
- `first`: wait until one relevant child has delivered. The others are marked
  `detached`, and the fields only they may write read as null for S (even if an
  earlier loop iteration left a value).
- `[steps]`: wait until the children that can run those steps have delivered; the other
  relevant children are `detached`.

A child S does not read never blocks S ("results nobody reads block nothing"). It keeps
running and merges when it delivers. A later step that reads its fields waits for it by
that step's own `wait:`.

### Merging

When T is about to run a step (after waiting), every delivered child merges into T's
state, in `(group, index)` order: its `writes` replay through T's reducers. A child
that delivered late merges at T's next step. A branch's writes never reach a sibling.

### Failure

A branch step that fails with `on_error: fail` fails the branch (status `Failed`, with
the error). A step waiting on a failed branch fails with that error (and its own
`on_error` decides). `on_error: skip` in a branch delivers an empty result for that
step and the branch carries on.

### The end of the run

The run ends when the main thread reaches `end`, a `return`, or the end of the last
step. The output is the `return` value, else the main thread's `last`. Before the run
completes, the engine waits for every live child that is not detached and merges it
(a failure there fails the run); detached children still running are cancelled.
Branch threads never end the run: a branch path that can reach `end` or `return`
before the join is `UnjoinedBranches` at load.

### Re-entry

A fork step that runs again (a cycle) starts a new `group`. Steps that read its fields
wait for the new group's branches, never use the old group's values (the old group has
merged by then: the join waited for it, or the run waited at the cycle's next read).

## One step

For thread T at step S:

1. **Wait** for children (above). Then merge delivered children.
2. **Limits.** `runs[S]` already at S's `max_runs` (its own, else `limits.max_runs`)
   → S does not run: a waited-on branch that failed fails the thread with its error;
   otherwise the thread takes S's `on_max` (a target past its own limit takes its own
   `on_max`; a chain that comes back fails, `Limit`). To a step: that step's `$input` is
   S's, the edge's messages carried. To the end: in a branch the thread fails (`Limit`);
   if an `on_error` edge brought the thread to S (`Thread.failed`) the run fails with that
   error; else the main thread ends, `Checkpoint.ended_by = max_runs:S`, its messages told
   as the run completes. Both set `stopped_by: max_runs:S`.
   `steps_executed + 1 > max_steps` → `on_limit` (`stopped_by: max_steps`).
   Working time past `limits.timeout` →
   `on_limit` (`stopped_by: timeout`). Then count the run: `runs[S] += 1`,
   `steps_executed += 1`, emit `step_started`.
   Then deliver what the thread carries (`Thread.carry`): the `say:` of the
   `on_error:` or `on_max:` edge that brought it here, each message once (`Progress.said`).
3. **Checks.** Each `check:` in order: the value must have the type, and `cond` (with
   `$_` bound) must be true. A failure is a step error of kind `Check`.
4. **Action**, bounded by S's `timeout` or `limits.step_timeout` (asks' waiting time
   excluded). There is no per-item step: a step runs its action once. First, the
   `say_before:` messages go, in the order written, keyed `<step>#<n>.before.<person>`.
   - `prompt`: system (`PromptAction.system`), user message (rendered prompt), model
     (`models[model]` with retries, timeout per attempt and `fallback`), tools the
     model may call (each call goes through the tool's `confirm:` first), up to
     `max_tool_rounds` rounds. A model that asks for calls in one more round fails the
     step (`Limit`); with `on_max_tool_rounds:` those calls are not made and the step
     ends as `Outcome::RoundsOut` with its work, `{ input, calls: [{ tool, with,
     result }] }` built from the conversation, which becomes the thread's `$input`
     (its `_meta` the step's input's); the thread takes the edge (its messages render
     with that `$input`, keyed `.on_max_tool_rounds`, told as the target starts or as
     the run completes). No result is saved and `on_error` does not apply. The people tools (`ask.<p>`, `say.<p>`, bare `ask`/`say`)
     are tools too: an ask call pauses the step under `<step>.ask.<n>` and its answer is
     the call's result; a say call tells the person (hook `tool`) and gives
     `delivered`. A call with bad input gives an error result. With `returns:` the
     reply is structured output checked against the type; without, text. A final
     answer that does not fit goes back to the model with the problem (`llm::REPAIRS`,
     2 times at most), then fails the step (`InvalidOutput`). The ready-made steps'
     structured answers are checked and repaired the same way.
   - `tool`: render `with:` (`{}` when absent), check it against the tool's `input:`
     (file first, else the app's registration), ask the tool's `confirm:` person,
     call it with the tool's `timeout` and `retries`. The result is saved as returned.
   - ready-made (`type:`): the fixed prompt for its kind, on the `from:` value (a
     missing one is empty text). `classify` picks a category in one model call; below
     `min_confidence` the result is the last case, and it never asks. `extract` fills its record and asks
     for each missing required top-level field (`<step>.<field>`), failing after 2 asks
     or with nobody to ask. `guard` gives `safe` or `{unsafe: {kind}}`; `reply` and
     `summarize` give text. Progress (`ReadyProgress`: calls, the record, the
     extract asks, the translation) is checkpointed, so a resume repeats no model call.
   - `ask`: below.
   - `run`: `Host::run_handler(name, with, StateView, cx)`; its value is the result.
   - `return`: the value is the run's output; the run ends (main thread only).
   - `route`: no action, no result.
5. **Errors.** A failed action (error or timeout) goes to `on_error`: `fail` fails the
   thread (main: the run, with `stopped_by: timeout:S` for a timeout); `skip` gives an
   empty (null) result: nothing is saved and `next` is followed as usual; a step name
   goes there. Written `{ to, say }`, its messages ride on the thread (`carry`) and go
   as that step starts. A failed step sends no `say:`.
6. **Save.** Steps are the only thing that changes state: the result is written to
   `save` through its reducer (append for `list of`, union for `unique list of`, and
   so on; saving a list into a list field adds each item). Writes on a branch thread
   go to its `state` and `writes`. T's `last` becomes the result (steps without a
   result leave it). Then the `say:` messages go (keyed `<step>#<n>.after.<person>`);
   they can read the result. A failed delivery, or the step's time running out while
   one is being told, is not undone into a failed action: the result stays saved (the
   step keeps it as `acted`), and `on_error` decides (`fail`, `skip` as decided, or the
   step, which receives what this one received). A `return:` step is handled the same.
7. **Next.** `Default` → the next step written, or the end. `To` → its target. `Cases`
   → evaluate `match_on` (or the result), take the first case whose pattern matches,
   go to its target; a case written `{ to, say }` first tells its people (keyed
   `<step>#<n>.edge.<person>`). The step itself takes the case and tells it, so the
   message matches the route; a step failed with `on_error: skip` does the same for
   its null result. An `on_error: { to, say }` edge is keyed
   `<step>#<n>.on_error.<person>` and told as its target starts. No case matching at run time (an
   untyped value) is a step error. `end` on the main thread ends the run.

Every write emits `state_updated`; every step ends with `step_ended`.

## Asks

Every ask has a **key**, which `resume` answers by:

| Ask | Key |
| --- | --- |
| `ask:` step | the step name: `refund` |
| inline `ask.<person>(...)` | the step name plus the value's path: `send.with.body` |
| a tool step's `confirm:` | `full_refund.confirm` |
| the n-th confirmed call a prompt step's model makes (1-based) | `reply.confirm.2` |
| the n-th ask call a prompt step's model makes (`tools: [ask.<p>]`, 1-based) | `clarify.ask.1` |
| one person of several (`ask: { a: …, b: … }`) | the key plus `@person`: `refund@admin` |

To ask: render the question; build the `AskRequest` (choices, JSON Schema of a valid
answer, deadline from the ask's `timeout`); **save a checkpoint**; then deliver it
through `Host::ask_person` (the facade routes: a person handler, else the channel).
An answer is checked and used at once. `Defer` pauses the thread (status `Paused`).

When no thread can move and at least one is paused, the run pauses: checkpoint, then
return `paused` with every pending request. `resume(run_id, {key: answer})` checks each
answer against its request (choices offered, `min`/`max`, fields, `allow_other`) and
stores it in `answers`; the paused threads re-run their step, which takes the answer
instead of asking (`progress` keeps what the step did before the ask).

Answer shapes: `pick: one` → one choice, or `{"other": text}` with `allow_other`;
`pick: many` → `{"picked": [..], "other"?: text}`. `need: any` takes the first answer
and withdraws the other requests; `need: all` waits for all and gives
`{"<person>": answer, ...}`. A confirmation takes `yes`/`no` (`true`/`false`
accepted); `no` skips the call and the call's result is
`{"declined": true, "by": "<person>"}`.

Timeouts: an ask's `timeout` runs from its first delivery. On expiry its `default` is
the answer; without one the step fails with `Timeout` and `on_error` decides. Waiting
time counts toward `limits.wait_timeout`, never toward working time.

## Checkpoints

Saved: before an ask is delivered, when the run pauses, after every step when the store
is not `memory`, and at the end. `save` is compare-and-set on `version`; `Conflict`
means another worker owns the run (`resume` reports `NotPaused`).

## Limits and `stopped_by`

| Limit | On exceeding | `stopped_by` |
| --- | --- | --- |
| `max_runs` of step S | S's `on_max` (the end by default: the run completes) | `max_runs:S` when it ends or fails the run |
| `max_tool_rounds` of prompt step S | S's `on_max_tool_rounds` if written, else a `Limit` step error (`on_error`) | `max_tool_rounds:S` when its edge ends the run |
| `max_steps` | `on_limit` (`fail` / `stop`) | `max_steps` |
| step timeout | `on_error` | `timeout:S` when it fails the run |
| `limits.timeout` (working time) | `on_limit` | `timeout` |
| `limits.wait_timeout` (since start) | `on_limit`, checked when a run resumes or is read | `wait_timeout` |
| `cancel` | the run stops | `cancelled` |

`stopped_by` is set on stopped and failed runs alike when a limit caused the end, and on
a completed run that ended at a step's `max_runs`.
`partial` (stopped runs) is the main thread's `last`.
