# 06 — Test files and conformance fixtures

Extends the spec's "CLI and testing" section with what it leaves open. `agenz test`
and the binding conformance runners implement exactly this.

## Test file (`*.agenz-test.yaml`)

```yaml
agent: ../agents/support.agenz.yaml   # path relative to this file
name: escalates when no source           # optional; defaults to the file stem
input: { message: "unknown thing", customer_id: "c1" }
live: false                              # true: llm/classify steps without a mock call real models
env: { REGION: eu }                      # optional environment for $env lookups

mock:
  steps:                                 # step id -> model output (llm reply / response object / classify variant)
    route: other
    answer: "I don't know"
    critique: { pass: false, notes: "no source" }
  sequences:                             # step id -> outputs for successive visits (last repeats)
    critique: [{ pass: false, notes: "a" }, { pass: true, notes: "b" }]
  confidence:                            # classify step -> confidence of the mocked variant (default 1.0)
    route: 0.4
  tools:                                 # tool -> output (every call)
    lookup_invoice: { amount: 40, status: paid }
  tool_sequences:                        # tool -> outputs for successive calls (last repeats)
    poll: [{ done: false }, { done: true }]
  tool_errors:                           # tool -> error message (the call fails)
    flaky: "upstream down"
  handlers:                              # custom handler -> state patch ({ field: value })
    load_customer: { customer: { id: c1, tier: gold } }
  delays:                                # step or tool -> added latency (real time; keep small)
    slow_tool: 200ms
  answers:                               # ask key -> answer, whoever is asked; absent key => Defer
    handle.on.ask: { Reject: { reason: duplicate } }

expect:
  status: completed                      # completed | paused | failed | stopped
  visited: [route, fallback]             # subsequence of the execution order
  not_visited: [issue_refund]
  visits: { check: 3 }
  steps: 7                               # total step executions (meta.steps)
  stopped_by: null                       # exact; e.g. "loop:check", "timeout:run"
  output: { reply: { contains: "sorry" } }
  partial: { reply: { any: true } }
  state: { tags: ["needs_review"] }      # subset of state fields
  pending: [handle.on.ask]               # ask keys pending (status paused)
  error: { kind: timeout, step: slow }   # subset of RunError
  events: [run_started, step_started, ask_pending, run_ended]   # subsequence of event types

then:                                    # optional resume phases, in order
  - answers: { handle.on.ask: Approve }
    expect: { status: completed }
```

### Rules

* Every `llm` and `classify` step reached without a mock (`mock.steps` / `mock.sequences`) fails
  the test, unless `live: true`.
* Mocked step values are type-checked exactly like real model results.
* Every ask, to the caller or to a declared person, is answered from `mock.answers` only: an answer
  there is returned immediately, otherwise the ask defers (the run pauses). `http` channels are never
  called. Answers given in `then[*].answers` are applied with `resume`.
* Tools, handlers and custom adapters not mocked fail the step with `HostError::NotRegistered`.
* Each test runs with a fresh `memory` store; tests run in parallel.

### Matchers

A value in `output`, `partial`, `state` or `error` is compared exactly (canonical JSON, so `1 == 1.0`
and key order is ignored), except a single-key object whose key is a matcher:

| Matcher | Passes when |
|---|---|
| `{ contains: x }` | string contains `x`; list contains an element equal to `x`; object has key `x` |
| `{ matches: "re" }` | string matches the regex |
| `{ size: n }` | string length, list length or object size is `n` |
| `{ any: true }` | value is present (any value, including null) |
| `{ equals: v }` | exact comparison (escape hatch for objects with a matcher-like key) |

`state` and `output` compare only the keys listed. Lists compare element-wise (matchers allowed
inside).

## Invalid fixtures (`conformance/invalid/*.agenz.yaml`)

Agents that must fail to load. Each starts with one or more expectation comments:

```yaml
# expect: UnknownStep @ steps.a.next
# expect: UnreachableStep @ steps.b          (warnings may be listed too)
agenz: 1
...
```

`@ <path>` is the YAML path of the diagnostic. The fixture passes when every expected
`(code, path)` appears in the loader's diagnostics; other diagnostics are allowed. A fixture whose
expectations are all warnings must load successfully.

## Mocks for `agenz run --mocks <file>`

The same `mock:` block as a test file, as the whole document.
