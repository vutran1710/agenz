# 06 — Test files and conformance fixtures

Extends the spec's "CLI and testing" section with what it leaves open. `agenz test`
and the binding conformance runners implement exactly this.

## Test file (`*.test.yaml`)

```yaml
agent: ../agents/support.agent.yaml     # path relative to this file (a folder means its agent.yaml)
name: escalates when no source           # optional; defaults to the file stem
input: "I was charged twice"             # $input; default ""
context: { customer_id: c1 }             # $context; default {}
live: false                              # true: prompt and ready-made steps without a mock call real models,
                                         # and $env also reads the process environment
env: { REGION: eu }                      # optional environment for $env lookups

mock:
  steps:                                 # step -> the model's answer (prompt text / returns value / ready-made result)
    topic: billing
    reply: "Sorry about that."
  sequences:                             # step -> answers for successive runs of the step (last repeats)
    review: [{ ok: false, notes: "a" }, { ok: true, notes: "b" }]
  confidence:                            # classify step -> confidence of the mocked category (default 1.0):
    topic: [0.4, 0.9]                    # one value, or one per run of the step (the last repeats)
  calls:                                 # prompt step -> tool calls the model makes before answering
    reply: [{ tool: lookup_invoice, input: { customer_id: c1 } }]   # one round, or a list of rounds:
    answer: [[{ tool: find_order, input: { id: A1 } }], [{ tool: find_order, input: { id: A2 } }]]
  tools:                                 # tool -> result (every call)
    lookup_invoice: { id: inv_1, amount: 40, status: paid }
  tool_sequences:                        # tool -> results for successive calls (last repeats)
    poll: [{ done: false }, { done: true }]
  tool_errors:                           # tool -> error message (the call fails)
    search_docs: "upstream down"
  handlers:                              # `run:` handler -> its result
    log_conversation: { logged: true }
  delays:                                # step or tool -> added latency (real time; keep small)
    lookup_invoice: 200ms
  people:                                # ask key -> answer; a key not listed pauses the run
    refund: { partial: { amount: 20 } }
    full_refund.confirm: yes

expect:
  status: completed                      # completed | paused | failed | stopped
  ran: [topic, refund, reply]            # in order, not necessarily adjacent
  not_ran: [full_refund]
  runs: { reply: 3 }                     # runs per step
  steps: 7                               # all step runs (meta.steps)
  stopped_by: null                       # exact: max_steps, max_runs:<step>, max_tool_rounds:<step>, timeout:<step>, timeout, wait_timeout, cancelled
  output: { reply: { contains: "sorry" } }
  partial: { any: true }
  state: { tags: [refund] }              # the fields listed
  pending: [refund]                      # ask keys pending (status paused), in order; an item
                                         # may be an object matched partially against the
                                         # request: { key: topic, question: { contains: "fits" } }
  error: { kind: check, step: full_refund }   # fields of RunError listed
  events: [run_started, step_started, ask_pending, run_ended]   # in order, not necessarily adjacent
  said:                                  # every message told in this phase, in order, each
    - { to: customer, hook: after, message: { contains: "Refunded" } }   # matched partially

then:                                    # optional resume phases, in order
  - people: { refund: approve }
    expect: { status: completed }
```

### Rules

* A `prompt` or ready-made step reached without a mock (`mock.steps` / `mock.sequences`)
  fails the test, unless `live: true`.
* Mocked answers are checked exactly like real ones: against `returns:`, a classify
  step's categories, the ask's choices.
* A ready-made step's mock is its model's answer: a category for `classify`, the record
  for `extract`, `safe` or `{ unsafe: { kind } }` for `guard`, text for `reply` and
  `summarize`. A classify step makes one model call per run, so a `confidence:` list is
  read one per run, like `sequences`. In a mocked test a person's answer to an extract
  question is the field's value as given, and `language:` is skipped (questions stay in
  English). Extract ask keys: `<step>.<field>`, then `<step>.<field>.2`.
* `calls` makes the mocked model ask for those tool calls in its first round, or, as a
  list of lists, one list per round; the calls go through the tool's `confirm:` and
  their mocks; then `steps` is the final answer. More rounds than `max_tool_rounds`
  test the step's limit (and its `on_max_tool_rounds:`).
  A call may name a people tool (`{ tool: ask_customer, input: { question, choices } }`,
  `say_customer`): an ask call is answered from `mock.people` by `<step>.ask.<n>`.
* A mocked answer that does not fit `returns:` (or a classify category) fails the step
  at once: the engine's repair turns are for real models only.
* Every ask is answered from `mock.people` by its key (see `07-execution.md`): an answer
  there is used at once, otherwise the ask pauses the run. Channels are never called.
  `then[*].people` answers through `resume`.
* Tools, handlers and custom gateways not mocked fail the step (`not registered`),
  whatever their runner (`command`, `http` and `mcp` are never started).
* Each test runs with a fresh `memory` store; tests run in parallel.

### Matchers

A value in `output`, `partial`, `state` or `error` is compared exactly (canonical JSON,
so `1 == 1.0` and key order is ignored), except a single-key object whose key is a
matcher:

| Matcher | Passes when |
|---|---|
| `{ contains: x }` | string contains `x`; list contains an element equal to `x`; object has key `x` |
| `{ matches: "re" }` | string matches the regex |
| `{ size: n }` | string length, list length or object size is `n` |
| `{ any: true }` | value is present (any value, including null) |
| `{ equals: v }` | exact comparison (escape hatch for objects with a matcher-like key) |

`state` compares only the fields listed; an object in `output` compares only the keys
listed. Lists compare element-wise (matchers allowed inside).

## Invalid fixtures

An agent file (`*.agent.yaml`, or `agent.yaml` in a folder) whose first lines are
expectation comments must fail to load:

```yaml
# expect: UnknownStep @ steps.a.next
# expect: UnreachableStep @ steps.b          (warnings may be listed too)
name: bad
...
```

`@ <path>` is the YAML path of the diagnostic (`steps.refund.next.approve`,
`tools.issue_refund.confirm`, `prompts`). The fixture passes when every expected
`(code, path)` appears in the loader's diagnostics; other diagnostics are allowed. A
fixture whose expectations are all warnings must load successfully. `agenz test` runs
every such file it finds beside the test files.

## Conformance layout

```
conformance/
  agents/NN-topic.agent.yaml           one agent per file
  agents/NN-topic/agent.yaml           when it has a prompts/ folder
  agents/NN-topic/prompts/*.md
  tests/NN-topic-case.test.yaml        one test per file
  invalid/<code>-<case>.agent.yaml     one failing agent per file
```

## Mocks for `agenz run --mocks <file>`

The same `mock:` block as a test file, as the whole document.
