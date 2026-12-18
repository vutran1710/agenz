# Conformance suite

Fixtures every Agenz runner must pass: the `agenz` CLI and the Python and TypeScript
bindings. YAML only, no code. The test format is `docs/design/06-test-format.md`; the
expected runtime behavior is `docs/design/07-execution.md`.

```
agenz test conformance
```

## Layout

```
agents/NN-topic.agent.yaml        one agent per file
agents/NN-topic/agent.yaml        an agent with a prompts/ folder (03, 47, 48)
agents/NN-topic/prompts/*.md
tests/NN-topic-case.test.yaml     one test per file; NN is the agent's number
invalid/<code>-<case>.agent.yaml  one agent per file that must fail to load
invalid/<code>-<case>/agent.yaml  the same, when the case needs prompt files
```

`<code>` is the diagnostic code in kebab case (`UnknownStep` → `unknown-step`).
Agents 47 and 48 are appendices A and B of the spec, copied verbatim. Every test sets
`env: { OPENROUTER_API_KEY: test }` (plus `ANTHROPIC_API_KEY` and `SLACK_BOT_TOKEN` for
48), because default gateway keys and `$env.X` config values are resolved at load.

## Invalid fixtures

The first lines are `# expect: Code @ path`. The fixture passes when every expected
`(code, path)` is among the loader's diagnostics; other diagnostics may appear too. A
fixture that expects only warnings must load.

Where the diagnostic points:

| Diagnostic | Path |
|---|---|
| Unknown or removed key (`Parse`) | the key itself: `descripton`, `steps.review.retuns` |
| Value of the wrong form (`Parse`) | its key: `steps.review.returns`, `limits.on_limit` |
| A name that is not known | the key that holds it: `steps.a.next`, `steps.a.on_max`, `steps.a.wait`, `steps.a.tool`, `steps.a.ask`, `tools.t.confirm`, `models.m.via` |
| A case | `steps.a.next.<case>` |
| A `$` reference | the deepest key holding it: `steps.a.prompt`, `steps.a.with.amount` |
| `DuplicateStep`, `StepKind`, `ReservedName` on a step, `UnreachableStep`, `FallthroughAfterBranch`, `EndsOnConfirmedTool`, `MixedOutput` | `steps.<name>` (`MixedOutput`: the second end, in file order) |
| `UnboundedCycle` | the cycle's first step, in file order |
| `NonExhaustiveMatch` | `steps.<name>.next` |
| `NestingTooDeep`, `ParallelOverwrite`, `UnjoinedBranches` | the fork: `steps.<name>.next`, or `steps.<name>.next.<case>` for a case fork |
| `UnresolvableRead` | `steps.<name>.wait` |
| `AskOptions` | `steps.<name>.min`, `.max` or `.default` |
| `MissingCapability` | `steps.<name>.returns` |
| `PausableWithMemoryStore` | `checkpoints` |
| `UnknownModelCaps` | `models.<name>` |
| `UnusedPromptFile` | `prompts` |

## What the tests pin

Where the documents leave room, these fixtures assume:

- A step that fails is counted in `runs` (07 counts it before its action) but is never
  listed in `ran`.
- `runs` and `steps` in a `then:` phase are the run's totals so far. `ran` and `not_ran`
  hold in either reading: whole run, or this phase only.
- An answer given through `resume` answers one ask. When the same key is asked again (the
  editor in 48 after `revise`), the run pauses again.
- `$run.steps` counts the step that is running.
- After a routing step, `next: end` ends the run with the last result before it.
