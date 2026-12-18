# Agenz v1 conformance suite

Spec-by-example for `docs/spec/agenz-v1.md` as resolved by `docs/design/05-decisions.md`.
Test files and invalid fixtures use the formats in `docs/design/06-test-format.md`.

```
conformance/
  agents/    NN-topic.agenz.yaml               45 valid agents, one or two features each
  tests/     NN-topic-<case>.agenz-test.yaml   105 tests; every agent has at least one
  invalid/   <code>-<case>.agenz.yaml          58 agents that must fail to load (or warn)
```

Run it with `agenz test conformance/`. Every `llm` and `classify` step is mocked. The gateways
are literal `openai_compatible` entries on `localhost` and are never called. The exception is
`01-minimal`, which uses the built-in `openrouter` gateway; its test sets `OPENROUTER_API_KEY`
through `env:`.

## Invalid fixtures

- Each `# expect: <Code> @ <path>` line must match a diagnostic exactly, by code and by YAML path.
  Other diagnostics, such as cascades, are allowed. A fixture whose expectations are all warnings
  must load.
- Fixtures are checked as `agenz validate` does: the loader, then the options of built-in
  channels (`http`), as creating the agent would (`parse-human-http-unknown-option`).
- **A line without `@ <path>`** (`# expect: Parse`) matches that code at any path. YAML syntax errors
  carry no path, because the parser reports only a position. This extends 06-test-format.md.
- `# skip: <reason>` on its own line: the runner reports the fixture as skipped. It is used only by
  `missing-capability`, which depends on the `openai_compatible` capability table knowing that
  `gpt-3.5-turbo-instruct` has neither tools nor json_schema.
- Fixtures are validated like `agenz validate`:
  - environment variables come from the process, and a missing one is an error
    (`unknown-field-missing-env` needs `AGENZ_CONFORMANCE_UNSET_KEY` unset);
  - capability tables are on (`unknown-model-caps` needs `mystery-model-x` to be unknown).

### Diagnostic path conventions (aligned with `agenz-loader`)

| Diagnostic | Path |
|---|---|
| Reference errors | The referencing key: `steps.a.next`, `steps.r.cases.tech`, `steps.a.next.then`, `steps.c.loop.on_limit`, `steps.f.tool`, `steps.r.model`, `models.m.gateway` |
| Expression and template errors | The value's key: `steps.a.on`, `steps.a.prompt`, `steps.e.output.k`, `steps.t.input` |
| Declarations | `types.T`, `state.f`, `gateways.g.config.api_key` |
| Exhaustiveness | `steps.m.cases` |
| WildcardHidesVariants | `steps.m.cases._` |
| Unknown keys | The key itself: `author`, `steps.s.when` |
| Other structural Parse errors | The step |
| UnboundedCycle | The cycle's first step in file order |
| MissingReturn | The step whose `next` makes the call |
| ReturnWithoutCall | The step whose `next` is `return` |
| BranchReachesEnd | The branch step whose `next` leads to `end` |
| NestedParallel | The nested `parallel`/`map` step |
| OutputsMismatch (explicit end) | `steps.e.output` for a missing key, `steps.e.output.k` for an extra key |
| OutputsMismatch (implicit end) | The step after which the run can end implicitly |
| Ask options | The field holding the `ask(...)` |
| MissingCapability | The step |
| UnknownModelCaps | `models.<alias>` (only when a step needs tools or structured output) |
| PausableWithMemoryStore | `checkpoints` |
| NonCommutativeParallel | The `parallel`/`map` step (see Open points) |

## YAML errata in the spec

The spec's own examples contain two forms that are not valid YAML 1.2. The loader accepts the
following spellings instead, and the suite uses them.

1. **`ask(...)` with named arguments.** `on: ask("How?", RefundChoice, custom: true)` is a syntax
   error, because a plain scalar cannot contain `": "`. Write one of:
   - `'ask("How?", RefundChoice, custom: true)'` (quoted);
   - `custom:true` (no space after the colon);
   - `custom=true`.

   Inside flow mappings, always quote the whole ask. Asks without named arguments need no quotes.
   - Fixture: `invalid/parse-unquoted-ask-named-args`.
   - Agents: the quoted form in 37, `custom:true` in 35, `via=mock` in 38.
2. **Sum types with payloads.** The bare `| Approve` lines are a syntax error. Write either form:
   - a block literal: `Decision: |`, then `| Approve` / `| Reject { reason: string }` lines (the
     leading `|` is optional);
   - a quoted one-line string: `"Approve | Reject { reason: string }"`.

   Unit-only sums such as `Route: billing | tech | other` are fine unquoted.
   - Fixture: `invalid/parse-sum-type-bare-bars`.
   - Agents: the block form in 05, the one-line form in 34.

A third pitfall: inside a flow mapping `{ ... }`, a type containing a comma (`map<string, int>`)
must be quoted or written in block style (`invalid/parse-flow-mapping-comma-type`).

## Coverage matrix

Each agent's tests share its `NN-` prefix.

| Feature | Agents |
|---|---|
| `llm`: prompt and system, structured `response`, a model reply of the wrong type or missing a field | 01, 02 |
| `llm` with `tools`, `max_tool_rounds`, model params, retry and fallback (only the mocked final value) | 03 |
| `classify`: routing, low confidence, confidence equal to the threshold | 04 |
| `match` on a sum with payloads; payload narrowing; `is()` | 05 |
| `match` on `bool` | 06, 20 |
| `match` on a unit-only sum, with `output:` | 07, 23 |
| `match` with a `_` wildcard | 08 |
| `tool`: success, `tool_errors`, invalid output, unregistered tool | 09 |
| `custom`: patches, missing handler, patch with a type error | 10, 13 |
| `end`: explicit, `next: end`, no `next`, implicit `{result: …}` (D-10) | 11, 12, 13, 16 |
| Reducers: list, set, `sum<int>`, `sum<number>`, max, min, last, bare T | 13, 14, 43 |
| Reducers: `map<string, R>` and `map<UnitSum, R>` | 13, 27 |
| Reducers: identities and the D-12 write shapes | 13, 14, 43 |
| Parallel merges of commutative fields | 27, 30, 39 |
| Run-time non-commutative branch write (`state`) | 27 |
| `mock.sequences` (the last value repeats) | 14, 17, 18 |
| call/return, nested calls, `$run.caller` | 15 |
| A called step without `next` ends the run | 16 |
| Loops: `on_limit` to a step, to `end` (stopped, partial), `fail` (the default) | 17, 18, 19 |
| `$run.visits.<step>`, `$run.steps` | 14, 20 |
| `limits.max_steps` with `on_limit: end` or a step | 21, 22 |
| Step `timeout` with `on_timeout` to a step, `end`, `fail` | 23 |
| `limits.timeout.step` default, `limits.on_timeout` | 24 |
| `limits.timeout.run` | 25 |
| `parallel`: join all, fail_fast, a `{call}` branch, group timeout | 26 |
| `parallel`: branch snapshot isolation | 28 |
| `parallel`: join first, join `at_least` | 29, 30 |
| `parallel`: `on_error: collect` (`Ok`/`Err` values) | 31 |
| `map`: result order, empty list, a `{call}` body | 32 |
| `map`: `max_concurrency`, group timeout | 33 |
| `ask`: sum-type choices with payloads, pause and resume via `then:` | 34 |
| `ask` with `custom: true` (D-14) | 35 |
| `ask:<name>`: dynamic list choices, an ask in tool input, a person with an `http` channel (never called by the runner) | 36 |
| `ask`: `select: many` with min and max, several asks in one step | 37 |
| Two asks in one expression (`.ask`, `.ask.2`, D-16): the caller and `ask:<name>`, `name=value` arguments | 38 |
| Asks inside map branches (`#<branch>`, D-15) | 39 |
| CEL: operators, `in`, `size`, `contains`, `startsWith`, `matches`, `all`/`exists`/`map`/`filter`, `has`, ternary, `??` | 40 |
| Templates: interpolation, `json`/`yaml`/`bullet`, non-strings as compact JSON, `$$` | 41 |
| `$env` via the test's `env:` (including a load-time gateway key), a missing env var | 42 |
| Unset fields, `??`, reading Missing → `eval` | 43 |
| `expect.events` (`tool_called`, `state_updated`, `ask_pending`) | 44, 01, 09, 26, 34, 36, 39 |
| Every validation code in the spec's table | `invalid/` (file names start with the code) |

## Behaviors the suite pins that the spec and decisions leave open

Implementers: these are choices. Check them and push back where you disagree.

**Counting and limits**

1. Explicit `end` steps count in `meta.steps` and in visits. The implicit end does not.
2. The `parallel`/`map` step itself is one step execution, and so is every step inside its
   branches.
3. `$run.steps` includes the step being executed.
4. A step skipped by `loop.on_limit` does not execute. Its visits stay at `max_visits`, and it is
   not counted in `steps`.
5. `stopped_by` is set whenever a limit or timeout ends the run (status `stopped` or `failed`). It is
   null on completion, including after an `on_limit` or `on_timeout` jump to a step.
6. `limits.on_limit: <step>` runs that step even past `max_steps`. The next execution after it fails
   with `limit` (D-19).
7. `partial` comes from state fields named like the outputs. Reducer identities count, so an untouched
   list reads as `[]`.

**Errors**

8. Error kinds:

   | Kind | Cause |
   |---|---|
   | `limit` | A loop or `max_steps` failure |
   | `timeout` | A step timeout with `on_timeout: fail` |
   | `host` | A tool error, or an unregistered tool or handler |
   | `invalid_output` | A mocked value or tool output that fails its type |
   | `eval` | Reading an unset field, or a missing `$env` at run time |
   | `state` | A patch type error, a bad map key, or a non-commutative write from two branches at run time |

9. A collect `Err` carries `step` = the failing step inside the branch.

**Asks**

10. The test runner answers every ask from `answers:`, to the caller or to a declared person;
    `http` channels are never called.
11. On resume, the step re-runs its ask phase. Earlier answers hold. All asks of a step's ask phase
    are requested before the run pauses.
12. `pending` order: the source order of the asks, then the branch index.

**Branches**

13. Branch indices are 0-based: the map item index, or the position in `branches`.
14. Writes from branches cancelled by `join: first` or `at_least` are discarded.

**Evaluation and rendering**

15. A `match` `output:` field is narrowed in case targets like an `on` field (D-8 with D-9).
16. `$run.caller` is the step that issued the innermost active call.
17. D-5 precedence: `ask(` or a `$ref` outside `{{ }}` is an expression; `{{` is a template;
    anything else is a literal; `$$` gives `$`.
18. Template rules:
    - `| json` is compact and quotes strings.
    - `| bullet` gives one `- item` per line, strings unquoted, no trailing newline (a trailing
      newline is tolerated).
    - `| yaml` gives block YAML.
    - null renders as `null`.
    - The fixtures write record keys alphabetically, because rendered objects use sorted keys.
19. A classify confidence equal to `min_confidence` is not low.

**Events**

20. Order inside a step: `step_started`, then `tool_called`, then `state_updated` (one per field
    write), then `step_ended`.
21. A failed tool call still emits `tool_called`. A paused run ends its stream with `run_ended`.

**Test runner**

22. `mock.delays` is keyed by tool name for tool steps, by step id for llm steps.
23. A test's `env` also applies to load-time `$env` resolution in gateway config.
24. The YAML 1.2 bool keys `true:`/`false:` are accepted as case names.

**Loader decisions (from the loader author, reflected in the agents and fixtures)**

25. A step with no `next` ends the run in the main flow and inside a `call`. Inside a parallel
    branch or a map body, it finishes the branch.
26. `{ call: X }` without `then` is allowed only as a parallel branch or a map `do:`; elsewhere it is
    `MissingReturn`. So is a `{ call: X, then: Y }` where `X` never reaches `return`.
27. A `return` reachable from the entry outside any call is `ReturnWithoutCall`.
28. These are `UnknownField`: undeclared model aliases, gateways or tools, and a missing `$env.X` in
    config without a `??` default.
29. Structural problems are `Parse`:
    - unknown keys, `when:` included;
    - wrong node kinds and bad enum values;
    - `on_timeout`/`on_limit` targeting the step itself;
    - `min_confidence` without `on_low_confidence` (and the reverse);
    - a classify variant without a description.
30. A `match` on `ask(..., custom: true)` needs a `custom` case (or `_`). Its `output:` field must
    accept a variant or `{custom: …}` (e.g. `json`).
31. A map binding (`as: $doc`) is visible only in steps reached exclusively inside that map body.
32. `entry` is required whenever `steps` has more than one entry.

## Open points with the current loader

- **NonCommutativeParallel path.** `non-commutative-parallel` and `non-commutative-map` expect
  `steps.gather` and `steps.each`. The loader reports `steps.<group>.output`, which names a key that
  is absent in both fixtures. It would also point at the group's own `output:` when there is one.
- **Top-level `description`.** The loader accepts it (`Program.description`). The spec's key list,
  "Unknown top-level keys are a load error", does not include it, and the schema follows the spec.
  `parse-unknown-key` uses `author` so that it holds either way.
- **`match` on `string`/`int`/`json` with `_`.** The loader accepts it. The spec lists only sum
  types, `bool`, unit-only sums and `ask`. No fixture pins either behavior.
  `type-mismatch-match-on` matches on a record instead.

## Not covered

- Real tool rounds inside an `llm` step. A mock yields only the final value, so `tool_called` events
  from model tool use are untested.
- At run time:
  - `ask` `timeout` and `default` (only validated statically);
  - invalid answers on resume (`invalid_answer`);
  - asks inside `parallel` branches (only `map` is covered).
- The call depth limit (16).
- Gateway behavior: retry and fallback, `token` events and streaming, the effect of
  `trace_content`.
- Wall timeout, cancellation, `$run.id`.
- `sqlite` checkpoints, `allow_upgrade`, `live: true`.
- `MissingCapability`: the fixture exists but is skipped, pending capability tables.
