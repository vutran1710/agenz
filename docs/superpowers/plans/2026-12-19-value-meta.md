# `_meta` and Confidence on Every Value: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every value a step passes on or saves carries `_meta` with an always-present `confidence`. It can be read as `$x._meta` and is combined per step by `min` (default), `max`, `avg` or a CEL expression. Ships as 0.5.0.

**Architecture:** Metadata is a side channel stored next to each value, never inside it:
- a `metas` map beside `state`, in the checkpoint and in each branch;
- `input_meta` and `last_meta` on each thread;
- `meta` on each `Write`.

The expression crate reads it through a new `Scope::meta` method. Each step computes its *own* rating:
- model steps: the model's self-rating from the same call;
- people: 1.0;
- tools: a lifted `_meta`, or 1.0.

That rating is then combined with the confidence of the values the step *read*, which the loader computes as `Step::reads`.

**Tech Stack:** Rust workspace (`agenz-model`, `agenz-expr`, `agenz-loader`, `agenz-engine`, `agenz` testing), PyO3 and napi-rs bindings, rstest, pytest, vitest.

**Spec:** `docs/superpowers/specs/2026-12-19-value-meta-design.md`. The language spec it extends is `docs/spec/agenz-v1.md`.

## Global Constraints

- `_meta.confidence` is always a number in `[0, 1]`. `_meta` never appears inside a value: not when rendered by `{{ $x }}`, not in tool input, not in mocked or returned values.
- No extra model call, and no knob for how ratings are made. Only `meta: { confidence: … }` combines them.
- Default combine is `min` over the step's own rating and the confidence of every value it read.
- Own ratings:

  | Source | Own rating |
  | --- | --- |
  | Run input, a person's answer, a declined `confirm:` | 1.0 |
  | An ask's `default:` after a timeout | 0 |
  | A skipped step's empty result, a branch result read empty under `wait: first` | 0 (not combined) |
  | A free-text reply without a readable rating line | 0.5 |
  | Tool, `run`, `return`, expression with no lifted `_meta` | 1.0 |
  | `$context.<key>` | 1.0 |

- "Read" means every `$` root in the step's prompt, `system`, `with:`, `from:` or action expression (`return:`), plus `$input` when a ready-made step or a `tool` without `with:` works on it by default. Only roots holding a non-null value when the step runs count. `match:`, `check:`, `say` and `meta:` itself do not count.
- Steps that pass their input on (routing, `classify`, `guard`, hook-only, skipped) pass the received value's `_meta` on unchanged. Their own result keeps its own `_meta`.
- A `_meta` key in a record written in the file (`return:`, `with:`) is load error `ReservedField`. A literal `meta.confidence` outside `[0, 1]` or of a non-number type is load error `InvalidMeta`. A runtime value outside `[0, 1]` is a step error.
- Tests are parameterized and table-driven (rstest `#[case]`, pytest `parametrize`, vitest `each`), with one conformance test per fixture file.
- Never commit `.claude/` or `.superpowers/`. Commit trailers:

  ```
  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>
  Claude-Session: https://claude.ai/code/session_011uL8UQTAqxKr9iyPbZ7BAF
  ```

- Clippy runs on rustc 1.100.1: `cargo +1.100.1 clippy --workspace --exclude agenz-py --exclude agenz-node --all-targets -- -D warnings`.

## Review Focus

1. A rating line inside a streamed reply that gets split across tokens (`"conf"`, `"idence: 0."`, `"8"`): no token event may show any part of it. A reply whose last line merely starts with "Confidence" but isn't a rating must still reach the stream in full. Pinned in Task 5.
2. A resumed run, paused at an ask and loaded from a checkpoint written by 0.4.0 (no `metas`, no `input_meta`): it must load, and every value reads confidence 1.0. Pinned in Task 1 and Task 4.
3. Parallel branches writing state: their `_meta` must merge at the join in the same order as the values, and a `wait: first` branch read empty must read confidence 0. Pinned in Task 4.
4. A tool returning a top-level `_meta` that is not an object, or whose `confidence` is a string or 1.5: the step fails with a clear message. It must never panic or silently read 1.0. Pinned in Task 4.
5. A loop pass (topic → clarify → topic): the second pass's `$topic._meta` is the second rating, not the first. Pinned in Task 4.

---

### Task 1: Metadata types in `agenz-model`

**Files:**
- Create: `crates/agenz-model/src/meta.rs`. Export it from `crates/agenz-model/src/lib.rs`.
- Modify:
  - `crates/agenz-model/src/patch.rs`: `Write`
  - `crates/agenz-model/src/checkpoint.rs`: `Checkpoint`, `Thread`, `Branch`
  - `crates/agenz-model/src/result.rs`: `RunResult`
  - `crates/agenz-model/src/event.rs`: `Event::StepEnded`
  - `crates/agenz-model/src/program.rs`: `Step`
- Test: unit tests in `meta.rs`, plus `crates/agenz-model/tests/ready.rs` style tests as needed.

**Interfaces:**
- Produces:
  - `pub struct Meta { pub confidence: f64, #[serde(flatten)] pub extra: serde_json::Map<String, Value> }`, deriving `Clone, Debug, PartialEq, Serialize, Deserialize`. `Default` is confidence 1.0 and no extras.
  - Methods:
    - `Meta::certain() -> Meta` (1.0)
    - `Meta::empty() -> Meta` (0.0)
    - `Meta::with_confidence(c: f64) -> Meta`
    - `Meta::to_value(&self) -> Value` (an object with `confidence` first)
  - `pub fn lift_meta(v: &mut Value) -> Result<Option<Meta>, String>`: removes a top-level `_meta` key from an object and returns it as `Meta`. A missing `confidence` means 1.0.
    - Err when `_meta` is not an object: "`_meta` must be an object".
    - Err when `confidence` is not a number in [0, 1]: "`_meta.confidence` must be a number from 0 to 1, got …".
  - `pub enum Combine { Min, Max, Avg, Expr(ExprId) }`, default `Min`.
  - `pub struct MetaSpec { pub confidence: Combine, pub extra: IndexMap<String, ValueExpr> }`, default `Min` and empty.
  - `Step` gets `pub meta: MetaSpec` and `pub reads: Vec<String>` (roots; `"input"`, `"run.input"` and `"context"` spelled exactly so), both `#[serde(default)]`.
  - `Write` gets `#[serde(default, skip_serializing_if = "Option::is_none")] pub meta: Option<Meta>`. `Write::new` leaves it `None`, and `Write::with_meta(field, value, meta)` sets it.
  - `Checkpoint` gets `#[serde(default)] pub metas: IndexMap<String, Meta>`.
  - `Branch` gets `#[serde(default)] pub metas: IndexMap<String, Meta>`.
  - `Thread` gets `#[serde(default, skip_serializing_if = "Option::is_none")] pub input_meta: Option<Meta>` and the same for `last_meta`.
  - `RunResult` gets `#[serde(default, skip_serializing_if = "Option::is_none")] pub output_meta: Option<Meta>`.
  - `Event::StepEnded` gets `#[serde(default, skip_serializing_if = "Option::is_none")] meta: Option<Meta>`.

- [ ] **Step 1: Write failing tests** in `meta.rs`:
  - `lift_meta_cases`, a table:
    - `{"a":1,"_meta":{"confidence":0.4,"source":"crm"}}` → value `{"a":1}`, meta 0.4 with `source`
    - `{"a":1}` → unchanged, `None`
    - `"text"` → `None`
    - `{"_meta":{}}` → `{}`, meta 1.0
    - `{"_meta":3}` → Err containing "must be an object"
    - `{"_meta":{"confidence":1.5}}` → Err containing "from 0 to 1"
    - `{"_meta":{"confidence":"high"}}` → Err
  - `meta_serde`: `Meta::with_confidence(0.8)` plus an extra `source: crm` serializes to `{"confidence":0.8,"source":"crm"}` and round-trips.
  - `old_checkpoint_loads`: deserialize a 0.4.0-shaped checkpoint JSON (copy one from `crates/agenz-stores/tests/stores.rs`, without the new keys). `metas` is empty, `input_meta` is `None`, and it serializes without the new keys.
- [ ] **Step 2: Run** `cargo test -q -p agenz-model meta`. Expected: FAIL (unresolved `meta` module).
- [ ] **Step 3: Implement** the types above. Fix every construction site the new fields break: `cargo build --workspace --exclude agenz-py --exclude agenz-node --all-targets`, adding `..Default::default()` or the new field with its default.
- [ ] **Step 4: Run** `cargo test -q -p agenz-model` and `cargo build -q --workspace --exclude agenz-py --exclude agenz-node --all-targets`. Expected: PASS, clean build.
- [ ] **Step 5: Commit** "Model: Meta, MetaSpec and metadata slots in writes, checkpoints, results and events".

### Task 2: `_meta` and list helpers in expressions

**Files:**
- Modify:
  - `crates/agenz-expr/src/eval.rs`: `Scope`, `Select`, `call`
  - `crates/agenz-expr/src/check.rs`: typing of `._meta`, `min`/`max`/`avg`
  - `crates/agenz-expr/src/lib.rs`: the `FUNCTIONS` list near line 178; template rendering of `._meta` paths
  - `crates/agenz-expr/src/template.rs`: `rewrite`
- Test: `crates/agenz-expr/src/tests.rs`

**Interfaces:**
- Consumes: nothing from Task 1 (the expr crate stays independent of `Meta`; metadata is a `Value` here).
- Produces:
  - `Scope::meta(&self, root: &str) -> Value`. It has a default body returning `{"confidence": 1.0}`, so existing `Scope` impls compile. `root` is the reference's root: a field name, `"input"`, `"run.input"` or `"context"`.
  - `$x._meta`, `$x.a.b._meta` and `$run.input._meta` evaluate to `scope.meta(<root>)`. `$context.k._meta` evaluates to `scope.meta("context")`.
  - Type check: `._meta` on any reference is a builtin named type `META`, where `.confidence` is a number and any other field is untyped (`Ty::Json`). Register it beside the existing `ENV`/`RUNS` builtins.
  - New CEL functions `min(list)`, `max(list)`, `avg(list)`: a list of numbers to a number. An empty list is an `EvalError::Function` ("`avg` of an empty list"). They type-check only on `list of number` or untyped values.
  - Templates: `{{ $x._meta.confidence }}` renders the number. `rewrite` maps a `$<root>…._meta` path to a context variable that `render` fills from `scope.meta(root)`.

- [ ] **Step 1: Write failing tests** (rstest tables) in `tests.rs`, with a test scope whose `meta("order")` returns `{"confidence":0.3,"source":"crm"}` and whose `meta("input")` returns 0.9:
  - `meta_reads`:
    - `$order._meta.confidence` → 0.3
    - `$order.amount._meta.confidence` → 0.3
    - `$order._meta.source` → "crm"
    - `$input._meta.confidence` → 0.9
    - `$run.input._meta.confidence` → 1.0 (default)
    - `$order._meta.confidence >= 0.5` → false
  - `meta_types`: `check_expr("$order._meta.confidence + 1")` gives a number. `check_expr("$order._meta.confidence.x")` gives a diag.
  - `list_helpers`:
    - `min([0.4, 0.9])` → 0.4
    - `max([0.4, 0.9])` → 0.9
    - `avg([0.4, 0.8])` → 0.6 (within 1e-9)
    - `avg([])` → `Function` error
    - `min(["a"])` → a type diag
  - `meta_in_template`: `"{{ $order._meta.confidence }}"` renders "0.3", and `"{{ $order }}"` renders the value with no `_meta`.
- [ ] **Step 2: Run** `cargo test -q -p agenz-expr`. Expected: the new cases FAIL.
- [ ] **Step 3: Implement.**
  - Eval: in `Kind::Select(inner, field)`, when `field == "_meta"`, walk `inner` down to its `Kind::Ref` to find the root, then return `scope.meta(root)`. `run` followed by `input` gives `"run.input"`, and `context` followed by anything gives `"context"`.
  - Check and templates: as in Interfaces.
- [ ] **Step 4: Run** `cargo test -q -p agenz-expr`. Expected: PASS.
- [ ] **Step 5: Commit** "Expressions: `$x._meta` and min/max/avg".

### Task 3: Loader: `meta:`, `reads`, `ReservedField`, `InvalidMeta`

**Files:**
- Modify:
  - `crates/agenz-loader/src/steps.rs` and `crates/agenz-loader/src/steps/*.rs`: parse `meta:` as a field any step may have, compute `reads`, refuse `_meta` keys
  - `crates/agenz-model/src/diag.rs`/`error.rs`: the `ReservedField` and `InvalidMeta` codes
  - `schema/agenz-v1.schema.json`: the `meta` step property
- Create: these conformance fixtures:
  - `conformance/invalid/meta-key-in-return.agent.yaml` (`ReservedField`)
  - `conformance/invalid/meta-confidence-range.agent.yaml` (`meta: { confidence: 1.5 }` → `InvalidMeta`)
  - `conformance/invalid/meta-confidence-text.agent.yaml` (`confidence: "high"`, a text literal → `InvalidMeta`)

  Follow the format of the existing invalid fixtures, including the expected-code comment or header they use.
- Test: `crates/agenz-loader/tests/load.rs` and the fixtures runner (`crates/agenz-loader/tests/fixtures.rs`, `crates/agenz/tests/conformance.rs`).

**Interfaces:**
- Consumes: `MetaSpec`, `Combine` and `Step.reads` from Task 1. Expression compiling via `Compiler::expr` and roots via `Compiler::expr_roots` / `template_roots` from `agenz-expr`.
- Produces: every `Step` has `meta` (defaulting to `Min` with no extras) and `reads`:
  - deduplicated roots in first-seen order, from `prompt`, `system`, `with:`, `from:` and `return:`;
  - plus `"input"` when the step's default input applies (ready-made steps without `from:`, and a `tool` step without `with:` whose tool input has a required field, as `docs/spec/agenz-v1.md` "What each step receives" says);
  - `$run.input` recorded as `"run.input"`, and any `$context.*` as `"context"`;
  - `$env` never counted.

- [ ] **Step 1: Write failing tests** in `load.rs`, as an rstest table `meta_and_reads`:
  - `meta: { confidence: avg }` → `Combine::Avg`
  - no `meta:` → `Min`
  - `meta: { confidence: "min([$a._meta.confidence, 0.5])", source: crm }` → `Expr` plus extra `source`
  - a prompt `"Sum {{ $order }} for {{ $run.input }}"` → reads `["order", "run.input"]`
  - `type: summarize` with no `from:` → reads `["input"]`
  - `return: { total: "$a + $b" }` → reads `["a", "b"]`

  Then run the three new invalid fixtures through the existing fixtures test, which asserts their codes.
- [ ] **Step 2: Run** `cargo test -q -p agenz-loader` and `cargo test -q -p agenz --test conformance`. Expected: new cases FAIL.
- [ ] **Step 3: Implement.**
  - `meta.confidence`: the bare words `min`, `max` and `avg`; otherwise an expression whose checked type is a number or untyped. A number literal outside [0, 1], or a text or other non-number literal, is `InvalidMeta` with the message "`meta.confidence` is `min`, `max`, `avg` or an expression giving a number from 0 to 1".
  - Other `meta:` keys compile like `with:` values.
  - `_meta` in a written `return:`/`with:` record is `ReservedField`: "`_meta` is set by the engine; use `meta:` on the step".
  - Add `meta` to the "did you mean" field list.
- [ ] **Step 4: Run** the same two commands, plus `cargo test -q -p agenz-loader --test spec_examples`. Expected: PASS.
- [ ] **Step 5: Commit** "Loader: `meta:` on steps, what each step reads, ReservedField and InvalidMeta".

### Task 4: Engine: storing, passing and combining metadata

**Files:**
- Create: `crates/agenz-engine/src/meta.rs`, for combining.
- Modify:
  - `crates/agenz-engine/src/scope.rs`: `ThreadScope` gets `metas: &IndexMap<String, Meta>` and `input_meta: &Meta`; implement `Scope::meta`
  - `crates/agenz-engine/src/step.rs`: a `own: Mutex<Option<f64>>` slot on the step run; `Body::Done` and `Outcome::Done` carry `meta: Meta`; tool, `run` and inline results go through `lift_meta`
  - `crates/agenz-engine/src/driver.rs`: `complete_step`, `apply_writes`, `passes_on` (now returns `(Value, Meta)`), branch merge, the skip and `wait: first` paths, `output_meta` on the result, `meta` on `StepEnded`
  - `crates/agenz-engine/src/state.rs`: apply a write's meta into a `metas` map beside the values
  - `crates/agenz-engine/src/ask.rs`: a timeout default has own rating 0
- Create: `crates/agenz-engine/tests/engine/meta.rs`, registered in `tests/engine/main.rs`.

**Interfaces:**
- Consumes: Task 1 types, Task 2 `Scope::meta`, Task 3 `Step.meta` and `Step.reads`.
- Produces:
  - `pub(crate) fn combine(c: &Combine, own: f64, reads: &[f64]) -> f64`. `Min`/`Max`/`Avg` operate over `[own] ++ reads`. `Expr` is evaluated by the caller in a scope where `$<step>._meta.confidence` is `own`, and its result must be a number in [0, 1], else a step error "`meta.confidence` gave …".
  - `pub(crate) fn merge_field_meta(reducer_is_last: bool, old: Option<&Meta>, new: &Meta) -> Meta`. For `last` it is `new`. Otherwise it is the lower confidence of the two, with `new`'s extras.
  - A step's result meta is built in three parts:
    1. Own rating: classify's confidence, or the model's rating (from Task 5; until then `MockReply::confidence_at` for mocked model steps), or a lifted tool or handler `_meta`, or 1.0.
    2. Combined with `reads`: the confidences of roots whose value is present and non-null.
    3. Then the `meta:` extras, evaluated after the action.
- [ ] **Step 1: Write failing tests** in `tests/engine/meta.rs`, one rstest table `confidence_flows`, each case an agent built with the `common.rs` builders and the expected confidence of named values. Read them through a final `return: { c: "$x._meta.confidence" }` or `output_meta`:
  1. A mocked `classify` rated 0.4 → `$topic._meta.confidence` 0.4, and the next step's `$input._meta.confidence` 1.0 (passed-on input).
  2. A tool with no `with:` after classify → 1.0. A tool returning `{"ok":true,"_meta":{"confidence":0.3}}` → 0.3, and `$lookup` has no `_meta` key.
  3. `return: { a: "$lookup.ok" }` after case 2 → 0.3 (min of reads).
  4. The same with `meta: { confidence: max }` and a second read at 0.9 → 0.9. With `avg` → 0.6. With `"0.25"` → 0.25.
  5. An ask answered by a person → 1.0. An ask timing out to `default:` → 0.
  6. `on_error: skip` → `$failing._meta.confidence` 0.
  7. Parallel `next: [a, b]` with `a` rated 0.2 and `b` 0.8, joined by `return: { c: "min([$a._meta.confidence, $b._meta.confidence])" }` → 0.2. Under `wait: first`, the masked branch reads 0.
  8. A loop pass: classify rated `[0.4, 0.9]` across two runs → the second pass reads 0.9.
  9. An appending state field written at 0.7 then 0.4 → 0.4. A `last` field → 0.4 when the last write is 0.4, and 0.7 when the order is reversed.
  10. A tool returning `{"_meta": 5}` → the run fails with a message containing "must be an object".
  11. `meta: { confidence: "1.5" }` evaluated at runtime (through an untyped value) → step error containing "`meta.confidence` gave".

  Also add `resume_old_checkpoint`: a paused checkpoint with the new keys stripped resumes, and its values read 1.0. Also add `step_ended_carries_meta`: the event for case 1's classify has `meta.confidence` 0.4.
- [ ] **Step 2: Run** `cargo test -q -p agenz-engine --test engine meta`. Expected: FAIL.
- [ ] **Step 3: Implement** as in Interfaces.
  - Keep `metas` keyed exactly like `state`. Branch snapshots copy `metas` too, and merges apply `Write::meta` in the same order as values.
  - `Thread.input_meta` is `None` for the main thread's first step, and that reads as `Meta::certain()`.
- [ ] **Step 4: Run** `cargo test -q -p agenz-engine -p agenz` and `target/debug/agenz test conformance/` (after `cargo build -q -p agenz-cli`). Expected: PASS, and all 251+ conformance tests still pass.
- [ ] **Step 5: Commit** "Engine: metadata on every value, combined by min, max, avg or an expression".

### Task 5: Model steps rate themselves in the same call

**Files:**
- Create: `crates/agenz-engine/src/rating.rs`, for the trailer filter and parsing.
- Modify:
  - `crates/agenz-model/src/ready.rs` or a new `crates/agenz-model/src/rating.rs`: the fixed instruction texts, shared with `agenz explain`
  - `crates/agenz-engine/src/llm.rs`: `response_format` wraps typed answers
  - `crates/agenz-engine/src/step.rs`: `final_value` unwraps; the prompt system text adds the free-text instruction; `token_sink` filters
  - `crates/agenz-engine/src/step/ready.rs`: `extract`, `guard`, `reply` and `summarize` rate; `text_reply` strips
  - `crates/agenz-cli/src/explain.rs`: show the added instruction and format
- Test:
  - `rating.rs` unit tables
  - `crates/agenz-engine/tests/engine/llm.rs` with `ScriptedLlm`
  - `crates/agenz-cli/tests/cli.rs` explain cases

**Interfaces:**
- Consumes: Task 4's own-rating slot (`own: Mutex<Option<f64>>`).
- Produces:
  - `pub const RATE_TEXT: &str`, the free-text instruction. It says to end the reply with one last line `confidence: <a number from 0 to 1>` for how sure the answer is.
  - `pub const RATE_TYPED: &str`, a one-sentence note added to a typed step's system text: "Also give `confidence`: a number from 0 to 1 for how sure you are of the answer."
  - Typed response format: `{ "type": "object", "properties": { "answer": <schema of the type>, "confidence": { "type": "number", "minimum": 0, "maximum": 1 } }, "required": ["answer", "confidence"], "additionalProperties": false }`, named as today.
  - `pub(crate) fn split_rating(text: &str) -> (String, Option<f64>)`. The last non-empty line is matched case-insensitively against `^\s*confidence\s*:\s*([01](?:\.\d+)?|\.\d+)\s*$`. A match is stripped (along with the newline before it) and its number returned; a number outside [0, 1] or no match returns the text unchanged and `None`.
  - `pub(crate) struct TrailerFilter`:
    - `push(&mut self, chunk: &str) -> String`: the text safe to emit now. It holds back everything after the last `\n` while that tail could still become a rating line (it is a case-insensitive prefix of `"confidence:"` or matches the full pattern so far).
    - `finish(self, full: &str) -> String`: what is left to emit once the reply ends. That is empty when the held text was the rating line, else the held text.
- [ ] **Step 1: Write failing tests.**
  - `rating.rs` `split_cases`:
    - `"Hi\nconfidence: 0.8"` → ("Hi", 0.8)
    - `"Hi\nConfidence:0.75 "` → ("Hi", 0.75)
    - `"Hi"` → ("Hi", None)
    - `"Hi\nconfidence: 1.5"` → unchanged, None
    - `"Confidence is key"` → unchanged, None
    - `"a\nconfidence: 0.2\n\n"` → ("a", 0.2)
  - `filter_cases`: chunk lists in, the emitted concatenation out:
    - `["Hel","lo\nconf","idence: 0.","8"]` → "Hello"
    - `["Hi\nConfidence is ","key"]` → "Hi\nConfidence is key"
    - `["a\n","b"]` → "a\nb"
  - `llm.rs` live cases with `ScriptedLlm`:
    - A free-text prompt step whose model streams `"Done.\nconfidence: 0.6"` → output "Done.", `output_meta.confidence` 0.6, and no `Token` event contains "confidence".
    - The same reply without the line → confidence 0.5.
    - A `returns: Review` step answered `{"answer":{"ok":true},"confidence":0.7}` → output `{"ok":true}`, 0.7.
    - A typed answer missing `confidence` gets the repair prompt, and the second answer's 0.9 is used.
    - The request's response format has the `answer`/`confidence` wrapper.
  - `cli.rs` explain: `agenz explain <agent> <summarize step>` output contains the `RATE_TEXT` sentence.
- [ ] **Step 2: Run** `cargo test -q -p agenz-engine rating` and `cargo test -q -p agenz-engine --test engine llm`. Expected: FAIL.
- [ ] **Step 3: Implement.**
  - The rating goes into Task 4's own-rating slot.
  - `classify` keeps its current format, since it already has `confidence`.
  - Mocked model steps use `MockReply::confidence_at(call)` and never see a wrapper or trailer.
  - With tool calls, only the final answer is rated: the instruction is part of the system text for every call, and only the final message is parsed.
- [ ] **Step 4: Run** `cargo test -q -p agenz-engine -p agenz -p agenz-cli` and `target/debug/agenz test conformance/`. Expected: PASS.
- [ ] **Step 5: Commit** "Model steps rate their answer in the same call".

### Task 6: Test files, bindings and server

**Files:**
- Modify:
  - `crates/agenz/src/testing.rs`: the `mock.confidence` doc says "any model step", and `check_expect` gets `"meta"`
  - `bindings/python/python/agenz/_types.py`: a `Meta` dataclass, `RunResult.output_meta`, `StepEnded.meta`
  - `bindings/python/python/agenz/_native.pyi`, if it lists these
  - `bindings/node/index.d.ts`: `Meta`, `RunResult.outputMeta`, the `step_ended` event's `meta`
  - `bindings/node/src/bridge.rs`, if fields are mapped by hand
- Create: conformance tests:
  - `conformance/tests/meta-flow.test.yaml`, with its agent in `conformance/agents/meta-flow.agent.yaml`: classify mocked at 0.4, a tool, a `return` with `meta: { confidence: avg }`
  - `conformance/tests/meta-default.test.yaml`: no `meta:`, `min`
- Test:
  - the conformance runner in all three languages (Rust `crates/agenz/tests/conformance.rs`, and the Python and Node test suites that run the same files)
  - one pytest and one vitest case each, reading `output_meta` / `outputMeta`

**Interfaces:**
- Consumes: `RunResult.output_meta` and `StepEnded.meta` from Task 1, filled by Task 4.
- Produces: `expect.meta: { <step>: { … }, output: { … } }`. Each step's entry is matched with the existing value matchers against the `meta` of that step's last `step_ended` event; `output` is matched against `output_meta`. A failure message reads `meta.<step>: expected …, got …`.

- [ ] **Step 1: Write failing tests.**
  - Add the two conformance tests, with `expect.meta: { topic: { confidence: 0.4 }, output: { confidence: … } }`, the exact numbers following Global Constraints.
  - Python `test_output_meta` (parametrized): `output_meta.confidence` equals the mocked rating.
  - Node `outputMeta` (`it.each`): the same.
- [ ] **Step 2: Run**:
  - `target/debug/agenz test conformance/`
  - the Python suite: `cd bindings/python && uv run pytest -q` (the way CI runs it, see `.github/workflows/ci.yml`)
  - the Node suite: `cd bindings/node && npm test`

  Expected: the new cases FAIL.
- [ ] **Step 3: Implement** as in Interfaces. Python and Node follow their existing field naming (snake_case and camelCase).
- [ ] **Step 4: Run** the same commands. Expected: PASS.
- [ ] **Step 5: Commit** "Test files check metadata; bindings expose output_meta".

### Task 7: Docs, spec copies and the 0.5.0 release

**Files:**
- Modify:
  - `docs/spec/agenz-v1.md`:
    - a short "Metadata and confidence" section after "What each step receives";
    - `meta` in "Fields any step may have";
    - `_meta` and the new helpers in "Expressions";
    - `ReservedField` and `InvalidMeta` in the error table;
    - `expect.meta` and `mock.confidence` in the test format;
    - `output_meta` and `step_ended.meta` in results and events
  - the site docs that the site build draws from the spec (it is built from `docs/spec/agenz-v1.md`, see `site/build.py`)
  - `CHANGELOG.md`: a `## 0.5.0` entry
  - the version bump in the same files as release commit `9e4c14c` (`git show --stat 9e4c14c`)
  - the Claude Doc copy of the spec (doc `9yXam1yN4PXdcFmNWYjbJu`): update its sections to match
- Test:
  - `uv run -q --no-project --with "markdown-it-py>=3,<5" python site/build.py /private/tmp/claude-501/s/598793742737/scratchpad/_site` builds
  - `cargo test -q -p agenz-loader --test spec_examples` passes (spec examples load)

- [ ] **Step 1:** Write the spec section and the other spec edits in the existing terse style: rules as bullets, one example (the `gather` review example from the design).
- [ ] **Step 2: Run** `cargo test -q -p agenz-loader --test spec_examples` and the site build. Expected: PASS.
- [ ] **Step 3:** Run the full gate:
  - `cargo test -q --no-fail-fast --workspace --exclude agenz-py --exclude agenz-node`
  - clippy, as in Global Constraints
  - `python3 scripts/check_layers.py`
  - `target/debug/agenz test conformance/`
  - the Python and Node suites

  Expected: all PASS.
- [ ] **Step 4: Commit** "Docs: _meta and confidence". Bump the version to 0.5.0 in the files `9e4c14c` touched and commit "Release v0.5.0".
- [ ] **Step 5: Release, only after the user's go-ahead in this session** (a publish is outward-facing).
  1. Push to `main`: `git push origin HEAD:main`.
  2. Wait for CI green.
  3. Run `gh release create v0.5.0 --title v0.5.0 --notes-file <0.5.0 changelog section>`. This triggers `release-npm.yml` and `release-pypi.yml`.
  4. Watch both runs.
  5. Smoke test from the registries in a scratch folder. Install `agenz@0.5.0` from npm and `agenz==0.5.0` from PyPI (`uv pip install --refresh`). Run one mocked agent from `conformance/agents/meta-flow.agent.yaml` and check that `output_meta.confidence` is present.
  6. Update the Claude Doc spec copy.
