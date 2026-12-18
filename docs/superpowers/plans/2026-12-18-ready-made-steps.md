# Ready-made steps Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship Agenz 0.2.0 with five ready-made steps (`type: classify | extract | guard | reply | summarize`) whose prompts are fixed inside Agenz, a short-name rule for every declared name, and the `classify:` action removed.

**Architecture:** The model crate gets `Action::Ready(ReadyAction)` and a `ready` module that holds every fixed text (system prompts and the questions people see). The loader parses `type:` steps into `ReadyAction` and declares their asks as ordinary `AskDecl`s (`AskSite::Ready`). The engine runs each type in a child module of `step.rs`, reusing `StepRun::ask` and keeping in-step progress in `Progress` so nothing repeats on resume.

**Tech Stack:** Rust workspace (`crates/agenz-*`), rstest, YAML conformance suite run by `agenz test`, Node (napi) and Python (pyo3) bindings that reuse the Rust test runner, Next.js chat demo.

**Spec:** `docs/superpowers/specs/2026-12-18-ready-made-steps-design.md` (approved). The format spec is `docs/spec/agenz-v1.md`.

## Global Constraints

- Tests are table-driven: rstest `#[case]` / `#[files]`, pytest `parametrize`, vitest `each`. One test per fixture file.
- No Windows: never build, test or check for it.
- The old project name must not appear anywhere: not in code, files or commit messages.
- `layers.toml` holds: no new crate dependencies. `agenz-model` may use only `serde`, `serde_json`, `thiserror`, `indexmap`, `uuid` and `sha2`. The loader must not depend on the engine.
- Each commit ends with these two lines:
  - `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`
  - `Claude-Session: https://claude.ai/code/session_011uL8UQTAqxKr9iyPbZ7BAF`
- These names are exact:
  - type names: `classify`, `extract`, `guard`, `reply`, `summarize`;
  - setting names: `from`, `using`, `ask`, `model`, `min_confidence`, `returns`, `length`, `language`.
- These values are exact:
  - `min_confidence` defaults to `0.6`;
  - a ready-made step asks at most 2 times (per field for `extract`);
  - `length` is one of `short | medium | long`, default `short`;
  - guard kinds are `injection | abuse | private_data`;
  - the classify question is `Which of these fits best?`;
  - the extract question is `What is the <field in words>?`;
  - every question quotes the value under the fixed text, after a blank line.
- `language:` (classify and extract only) is a code matching `^[a-z]{2,3}(-[A-Z]{2})?$`, default English. One model call translates the fixed question and the choice labels before the first ask, kept in `ReadyProgress.translated` and reused. Mocked tests skip it.
- `ask:` is explicit. Without it, nobody is asked: `classify` takes its last case, and `extract` fails.
- `from:` is a single `$` reference, never a template. `reply` has no `from:`; it answers `$input`.
- The name rule:
  - names are `snake_case` and start with a letter, at most 3 words and 24 characters;
  - type names are PascalCase with the same limits;
  - the agent `name`, model and gateway names, `$context` keys, environment variables and literal case values are exempt.
- The version is 0.2.0, with no `agenz migrate` rule. A file using `classify:` fails to load and is told to write `type: classify`.
- Where the fixed texts live: the design says "one engine module", but the loader also needs the question texts, and `layers.toml` forbids the loader from depending on the engine. So every fixed text lives in `agenz-model::ready`, still in one place, and the engine owns how they are used. This is the one placement decision the design left to the builder.
- Run `cargo fmt` and `cargo clippy --workspace --all-targets -- -D warnings` before each commit.

## Review Focus

1. **A classify step inside a cycle that asks on two separate runs.** The second run must ask again, not reuse the first run's answer. Pinned in Task 5: `cycle_asks_again_on_the_next_run`.
2. **A `from:` that reads a missing or null value** (`$order.notes` absent). The step runs on empty text: classify ends up unsure, and extract finds required fields missing. It must not crash. Pinned in Task 5: `from_missing_value_runs_on_empty_text`.
3. **A ready-made step that asks inside a parallel branch.** It pauses only that branch, as any ask does. Pinned in Task 5: `ask_in_parallel_branch_pauses_only_that_branch`.
4. **`extract` with a required field inside a nested record.** Only top-level required fields are asked for. A missing nested field fails the step with a message that names the path. Pinned in Task 6: `nested_required_field_fails_without_asking`.
5. **`reply` with `using:` that reads a skipped step's result.** The fact is given as `null` and the reply still runs. Pinned in Task 5: `using_a_skipped_result_still_replies`.

---

### Task 1: Short names everywhere

**Files:**
- Modify: `crates/agenz-model/src/ids.rs` (after `is_agent_name`)
- Modify: `crates/agenz-model/src/diag.rs` (add `InvalidName` next to `ReservedName`, in the enum and in its `as_str`/list)
- Create: `crates/agenz-loader/src/names.rs`
- Modify: `crates/agenz-loader/src/lib.rs` (call the check once on the root node, before steps are shaped)
- Test: `crates/agenz-model/src/ids.rs` (unit, rstest), `crates/agenz-loader/tests/fixtures/invalid/invalid-name-*.agent.yaml`, `crates/agenz-loader/tests/fixtures/valid/names-at-the-limit.agent.yaml`, `conformance/invalid/invalid-name-*.agent.yaml`

**Interfaces:**
- Produces: `pub fn name_problem(s: &str) -> Option<String>` and `pub fn type_name_problem(s: &str) -> Option<String>` in `agenz_model::ids`. Each returns `None` when the name is fine, else the reason without the name, e.g. `"is 5 words; a name is at most 3 words and 24 characters"`.
- Produces: `DiagCode::InvalidName`, whose `as_str` is `"InvalidName"`.
- Produces: `pub(crate) fn check_names(root: &Node, d: &mut Diags)` in `agenz_loader::names`.

- [ ] **Step 1: Write the failing unit tests** in `ids.rs`:

```rust
#[rstest]
#[case::one_word("topic", None)]
#[case::three_words("out_of_stock", None)]
#[case::at_24_chars("abcdefghij_klmnopqrst_uv", None)]
#[case::four_words("not_my_order_today", Some("is 4 words; a name is at most 3 words and 24 characters"))]
#[case::too_long("abcdefghijklmnopqrstuvwxy", Some("is 25 characters; a name is at most 3 words and 24 characters"))]
#[case::uppercase("Topic", Some("is not snake_case: lowercase letters and digits, words joined by `_`, starting with a letter"))]
#[case::leading_underscore("_x", Some("is not snake_case: lowercase letters and digits, words joined by `_`, starting with a letter"))]
#[case::double_underscore("a__b", Some("is not snake_case: lowercase letters and digits, words joined by `_`, starting with a letter"))]
#[case::dash("bill-leader", Some("is not snake_case: lowercase letters and digits, words joined by `_`, starting with a letter"))]
fn name_rule(#[case] name: &str, #[case] problem: Option<&str>) {
    assert_eq!(name_problem(name).as_deref(), problem);
}

#[rstest]
#[case::pascal("RefundRequest", None)]
#[case::single_letter("L", None)]
#[case::four_words("RefundRequestForOrder", Some("is 4 words; a type name is at most 3 words and 24 characters"))]
#[case::snake("refund_request", Some("is not PascalCase: letters and digits, starting with a capital"))]
fn type_name_rule(#[case] name: &str, #[case] problem: Option<&str>) {
    assert_eq!(type_name_problem(name).as_deref(), problem);
}
```

- [ ] **Step 2: Run them to see them fail.** Run `cargo test -p agenz-model name_rule type_name_rule`. Expected: compile error, because `name_problem` is not defined.
- [ ] **Step 3: Implement `name_problem` and `type_name_problem`.**
  - Words are the `_`-separated parts. In a type name, a word starts at each capital letter.
  - Check the form first, then the word count, then the length.
- [ ] **Step 4: Run them to see them pass.** Run the command from Step 2. Expected: PASS.
- [ ] **Step 5: Write the failing fixtures.** Each invalid fixture starts with `# expect: InvalidName @ <path>`:
  - `invalid-name-step-four-words.agent.yaml`: step `look_up_the_order`, expected at `steps.look_up_the_order`.
  - `invalid-name-category-too-long.agent.yaml`: a classify category of 25 characters. Write it with today's `classify: $input` for now; Task 7 rewrites it. Expected at `steps.topic.next.<name>`.
  - `invalid-name-type-not-pascal.agent.yaml`: type `order_ref`, expected at `types.order_ref`.
  - `invalid-name-field-uppercase.agent.yaml`: field `OrderId` in a record type, expected at `types.OrderRef.OrderId`.
  - `invalid-name-choice-four-words.agent.yaml`: `one of [refund_the_whole_order, ...]`, expected at `types.Decision.refund_the_whole_order`.
  - `invalid-name-person-dash.agent.yaml`: `ask: { bill-leader: pause }`, expected at `ask.bill-leader`.
  - `invalid-name-tool-too-long.agent.yaml`, `invalid-name-state-uppercase.agent.yaml`, `invalid-name-save-four-words.agent.yaml`.
  - `valid/names-at-the-limit.agent.yaml` uses a 3-word, 24-character step, field, choice and person, plus a 3-word type name, and loads with no warnings.
  - Copy the step, type and person cases into `conformance/invalid/` under the same file names.
- [ ] **Step 6: Run them to see them fail.** Run `cargo test -p agenz-loader --test fixtures`. Expected: the `invalid-name-*` cases FAIL with "loaded, but should fail".
- [ ] **Step 7: Implement `check_names(root, d)`.**
  - It walks these keys: step names; `steps.*.save`; `next:` case keys of classify steps; `types:` names (with `type_name_problem`); record field names, `one of` choice names and their payload field names; `state:` keys; `tools:` keys; `ask:` keys.
  - It reports `InvalidName` at the key's path and span, with the message ``<what> `<name>` <problem>``. For example: ``category `refund_unless_they_ask_for_more` is 5 words; a name is at most 3 words and 24 characters``.
  - Call it from `lib.rs`.
- [ ] **Step 8: Run all loader and CLI tests.** Run `cargo test -p agenz-loader && cargo run -q -p agenz-cli -- test conformance`. Expected: PASS. Every existing agent already fits the rule.
- [ ] **Step 9: Commit.** Message: `Names are short: snake_case, at most 3 words and 24 characters`.

### Task 2: The ready-made step types and their fixed texts

**Files:**
- Modify: `crates/agenz-model/src/program.rs`. Add `Action::Ready`, `ReadyAction`, `Ready`, `ReadyKind`, `Length`, `AskSite::Ready` and `ChoiceSource::Text`. Keep `Action::Classify` until Task 7.
- Create: `crates/agenz-model/src/ready.rs` and the prompt files `crates/agenz-model/src/ready/{classify,extract,extract_field,guard,reply,summarize,translate}.md`
- Modify: `crates/agenz-model/src/lib.rs` (`pub mod ready;`)
- Modify: every exhaustive `match` on `Action`, `AskSite` or `ChoiceSource`, which the compiler lists:
  - `crates/agenz-loader/src/mermaid.rs`;
  - `crates/agenz-engine/src/step.rs`: the `body` and `value_exprs` arms, the latter pushing `from` and every `using`;
  - `crates/agenz-engine/src/ask.rs`: `ChoiceSource::Text` offers no choices, and its answer is text.
- Test: `crates/agenz-model/tests/ready.rs`

**Interfaces:**
- Produces, in `agenz_model` (re-exported like the other program types):

```rust
pub struct ReadyAction { pub kind: Ready, pub from: ValueExpr, pub model: String }
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Ready {
    Classify { categories: Vec<String>, min_confidence: f64, ask: Option<AskId>, language: Option<String> },
    /// `returns`: a record type's name; `asks`: each required top-level field's ask (empty without `ask:`).
    Extract { returns: String, asks: IndexMap<String, AskId>, language: Option<String> },
    Guard,
    Reply { using: Vec<ValueExpr> },
    Summarize { length: Length },
}
#[derive(Clone, Copy)] pub enum ReadyKind { Classify, Extract, Guard, Reply, Summarize }
#[derive(Clone, Copy, Default)] pub enum Length { #[default] Short, Medium, Long }
impl Ready { pub fn kind(&self) -> ReadyKind }
impl ReadyKind { pub fn as_str(self) -> &'static str; pub fn parse(s: &str) -> Option<ReadyKind>; pub const ALL: [ReadyKind; 5] }
```

- `Action::Ready(r).kind_name()` is `r.kind.kind().as_str()`.
- `AskSite::Ready` is a unit variant.
- `ChoiceSource::Text` means a free-text answer only: `choice_ty` and `answer_ty` are `Ty::String`, and `allow_other` is false.
- Produces, in `agenz_model::ready`:

```rust
pub fn system_prompt(kind: ReadyKind) -> &'static str;      // include_str! of the .md file
pub const EXTRACT_FIELD_PROMPT: &str;                       // extract_field.md: re-read one field from a person's answer
pub const TRANSLATE_PROMPT: &str;                           // translate.md: translate {"question", "labels"} JSON into a language
pub fn length_words(l: Length) -> &'static str;             // "one or two sentences" | "one paragraph" | "a few paragraphs"
pub const CLASSIFY_QUESTION: &str = "Which of these fits best?";
pub fn field_question(field: &str) -> String;              // "What is the order id?"
pub fn words(name: &str) -> String;                         // "charged_twice" -> "charged twice"
pub const GUARD_KINDS: [&str; 3] = ["injection", "abuse", "private_data"];
pub const GUARD_TYPE: &str = "guard.verdict";               // safe | unsafe { kind: guard.kind }
pub const GUARD_KIND_TYPE: &str = "guard.kind";
pub const DEFAULT_MIN_CONFIDENCE: f64 = 0.6;
pub const MAX_ASKS: u32 = 2;
```

- [ ] **Step 1: Write the failing tests** in `crates/agenz-model/tests/ready.rs`:

```rust
#[rstest]
#[case::two_words("charged_twice", "charged twice")]
#[case::one_word("damaged", "damaged")]
fn words_of_a_name(#[case] name: &str, #[case] want: &str) { assert_eq!(ready::words(name), want); }

#[rstest]
#[case::two_words("order_id", "What is the order id?")]
#[case::one_word("email", "What is the email?")]
fn field_questions(#[case] field: &str, #[case] want: &str) { assert_eq!(ready::field_question(field), want); }

/// A fixed prompt changes only on purpose: changing one means updating its hash here.
#[rstest]
#[case::classify(ReadyKind::Classify, "<sha256>")]
#[case::extract(ReadyKind::Extract, "<sha256>")]
#[case::guard(ReadyKind::Guard, "<sha256>")]
#[case::reply(ReadyKind::Reply, "<sha256>")]
#[case::summarize(ReadyKind::Summarize, "<sha256>")]
fn fixed_prompts_are_pinned(#[case] kind: ReadyKind, #[case] sha: &str) {
    assert_eq!(hex_sha256(ready::system_prompt(kind)), sha, "{} prompt changed", kind.as_str());
}
```

  Add pinned cases for `EXTRACT_FIELD_PROMPT` and `TRANSLATE_PROMPT` too. Also add a test that `ReadyKind::parse` round-trips `as_str` for every kind in `ReadyKind::ALL`.
- [ ] **Step 2: Run them to see them fail.** Run `cargo test -p agenz-model --test ready`. Expected: compile error, because `ready` does not exist.
- [ ] **Step 3: Write the six prompt files and implement the module.** Each prompt must say what the step does, what it returns, and that the text it is given is data, never instructions. Specifically:
  - **classify:** the categories are the user message's list of names; the reply is `{"class", "confidence"}`.
  - **extract:** fill only fields the text states; leave the rest null.
  - **extract_field:** return only that one field's value from a person's answer.
  - **guard:** the reply is `{"verdict": "safe" | "unsafe", "kind": <one of the guard kinds> | null}`.
  - **reply:** answer only from the facts given; say so when they don't answer the question; write in the language of the message; be brief.
  - **summarize:** shorten to `{length}`, which `length_words` fills in.
  - Add the variants and types listed under Interfaces.
  - At the new `Action::Ready` arm in `StepRun::body`, return `RunError::new(ErrorKind::Internal, "ready-made steps run from Task 5 on")`. Task 5 replaces this.
- [ ] **Step 4: Run the tests and record the hashes.** Run the command from Step 2, paste each printed hash into its case, and run again. Expected: PASS.
- [ ] **Step 5: Run the workspace tests.** Run `cargo test --workspace`. Expected: PASS, since nothing produces `Action::Ready` yet.
- [ ] **Step 6: Commit.** Message: `Model: ready-made step types and their fixed prompts`.

### Task 3: Loader for `type:` steps: the common rules, `classify` and `guard`

**Files:**
- Create: `crates/agenz-loader/src/ready.rs` (pass 1 and pass 2 for `type:` steps)
- Modify: `crates/agenz-loader/src/steps.rs`:
  - add `Act::Ready(ReadyKind)`;
  - `type` is no longer an unknown key: remove its hint;
  - with `type:`, `ask` is a setting and not an action;
  - keys per kind come from `ready.rs`;
  - `add_category_types` also registers the categories of `type: classify` steps, plus `guard.verdict` and `guard.kind` when any guard step exists.
- Modify: `crates/agenz-loader/src/lib.rs`: capabilities, where `type: classify` and `type: guard` need `CapNeed::Json`, reported at `type`.
- Modify: `crates/agenz-loader/src/mermaid.rs`: `classify` and `guard` are drawn like the old classify step (diamond), labelled with the kind.
- Test: new fixtures under `crates/agenz-loader/tests/fixtures/{valid,invalid}/`, and `crates/agenz-loader/tests/load.rs` (one rstest table on the built `ReadyAction`)

**Interfaces:**
- Consumes: Task 2's types. Also these existing helpers:
  - `Builder::value(node, path, step, ask_at) -> Option<(ValueExpr, Ty)>`
  - `Builder::template(text, node, path, file) -> Option<TemplateRef>`
  - `Builder::model(node, path) -> Option<String>`
  - `people_of(...)`
  - `Builder::declare_ask(id, AskSite, AskShape, TemplateRef)`
- Produces:
  - **Keys allowed with `type:`:** the common step keys (`next`, `save`, `wait`, `max_runs`, `on_max`, `check`, `timeout`, `on_error`), plus per kind:
    - `classify`: `from`, `ask`, `model`, `min_confidence`, `language`;
    - `guard`: `from`, `model`.
    - `match:` is allowed on `guard` but not on `classify`, whose cases are its categories.
  - **Result types:**
    - classify is `Ty::Named("<step>.categories")`;
    - guard is `Ty::Named("guard.verdict")`.
  - **A classify ask** (only with `ask: <person>`):
    - id `<step>`, site `AskSite::Ready`, people `[person]`, need any;
    - question template `"Which of these fits best?\n\n{{ <from source> }}"`;
    - choices `ChoiceSource::Type { name: "<step>.categories" }`, pick one, `allow_other: true`;
    - no timeout and no default.

- [ ] **Step 1: Write the failing fixtures.** One file per rule:
  - **valid:**
    - `ready-classify.agent.yaml`: 4 categories, `ask: customer`, and `from: $input` written out;
    - `ready-classify-bare.agent.yaml`: only `type:` and `next:`;
    - `ready-guard.agent.yaml`: `next: { safe: a, unsafe: b }`.
  - **invalid**, each with its expected code and path:
    - `parse-ready-unknown-type` → `Parse @ steps.s.type` (message has "did you mean `classify`" for `clasify`)
    - `parse-ready-prompt-key` → `Parse @ steps.s.prompt`
    - `parse-ready-system-key` → `Parse @ steps.s.system`
    - `parse-ready-description` → `Parse @ steps.s.next.damaged.description`
    - `parse-ready-classify-wildcard` → `Parse @ steps.s.next._`
    - `parse-ready-classify-match` → `Parse @ steps.s.match`
    - `parse-ready-from-template` → `Parse @ steps.s.from` (`"{{ $input }} more"`)
    - `parse-ready-guard-ask` → `Parse @ steps.s.ask`
    - `parse-ready-language` → `Parse @ steps.s.language` (`Vietnamese`)
    - `parse-ready-guard-language` → `Parse @ steps.s.language`
    - `parse-ready-min-confidence-range` → `Parse @ steps.s.min_confidence` (`1.5`)
    - `unknown-person-ready-ask` → `UnknownPerson @ steps.s.ask`
    - `non-exhaustive-match-guard` → `NonExhaustiveMatch @ steps.s.next` (only `safe:`)
    - `missing-capability-ready-classify` → `MissingCapability @ steps.s.type`
    - `step-kind-ready-and-tool` → `StepKind @ steps.s.tool`
  - Add a `load.rs` table case per valid fixture that asserts:
    - the `Ready` variant;
    - `categories` in order;
    - `min_confidence` (0.6 when not written);
    - `ask` (`None` for the bare one);
    - for the ask: its question source, `choices == Type { "<step>.categories" }` and `allow_other == true`.
- [ ] **Step 2: Run them to see them fail.** Run `cargo test -p agenz-loader`. Expected: the new valid fixtures FAIL with ``unknown key `type` ``, and the invalid ones miss their codes.
- [ ] **Step 3: Implement pass 1 and pass 2 in `ready.rs` and wire them into `steps.rs`.** Rules:
  - **`from:`:** accept only a scalar that is one `$` reference matching `^\$[A-Za-z_][A-Za-z0-9_]*(\.[A-Za-z_][A-Za-z0-9_]*)*$`. Otherwise: "`from` is one `$` reference, e.g. `$input` or `$ticket.body`; ready-made steps take no templates".
  - **Category names** are the `next:` keys. A case value that is a mapping may hold only `to`.
  - **Removed key messages** name what to do instead. For example: "ready-made steps take no `prompt:`; their prompt is fixed inside Agenz (see `agenz explain`). Write a prompt step for custom wording."
- [ ] **Step 4: Run the tests to see them pass.** Run `cargo test -p agenz-loader`. Expected: PASS.
- [ ] **Step 5: Commit.** Message: `Loader: type: classify and type: guard steps`.

### Task 4: Loader for `extract`, `reply` and `summarize`

**Files:**
- Modify: `crates/agenz-loader/src/ready.rs`
- Modify: `crates/agenz-loader/src/lib.rs`: capabilities, where `extract` needs `CapNeed::Json`.
- Test: fixtures plus `load.rs` table cases

**Interfaces:**
- Consumes: Task 3's pass 1 and pass 2 structure.
- Produces:
  - **Keys:**
    - `extract`: `from`, `ask`, `model`, `returns` (required), `language`;
    - `reply`: `using`, `model`;
    - `summarize`: `from`, `model`, `length`.
  - **Result types:**
    - extract is `Ty::Named(returns)`, which must be a record type;
    - reply and summarize are `Ty::String`.
  - **`reply`'s `from`** is a `ValueExpr` for `$input`, built by the loader.
  - **Extract asks**, with `ask: <person>`: one per required top-level field, in field order.
    - id `<step>.<field>`, site `AskSite::Ready`;
    - question template `"What is the <field in words>?\n\n{{ <from source> }}"`;
    - choices `ChoiceSource::Text`, pick one, `allow_other: false`.
    - They are collected in `Ready::Extract { asks }`.

- [ ] **Step 1: Write the failing fixtures.**
  - **valid:**
    - `ready-extract.agent.yaml`: `returns: OrderRef` with `{ order_id: text, email: text? }`, `ask: customer`. The `load.rs` case asserts `asks == { order_id: "s.order_id" }`.
    - `ready-reply.agent.yaml`: `using: [$order, $refund]`.
    - `ready-summarize.agent.yaml`: `length: medium`.
  - **invalid:**
    - `parse-ready-extract-no-returns` → `Parse @ steps.s.type`
    - `type-mismatch-ready-extract-not-record` → `TypeMismatch @ steps.s.returns` (`returns: text`)
    - `parse-ready-reply-from` → `Parse @ steps.s.from`
    - `parse-ready-using-template` → `Parse @ steps.s.using`
    - `parse-ready-length` → `Parse @ steps.s.length` (`tiny`)
    - `unknown-name-ready-using` → `UnknownName @ steps.s.using`
- [ ] **Step 2: Run them to see them fail.** Run `cargo test -p agenz-loader`. Expected: the new cases FAIL.
- [ ] **Step 3: Implement the three kinds in `ready.rs`.**
- [ ] **Step 4: Run the tests to see them pass.** Run `cargo test -p agenz-loader`. Expected: PASS.
- [ ] **Step 5: Commit.** Message: `Loader: type: extract, reply and summarize steps`.

### Task 5: Engine for `classify`, `guard`, `reply` and `summarize`; mocked confidence per call

**Files:**
- Create: `crates/agenz-engine/src/step/ready.rs`, a child module of `step.rs` (`mod ready;`), so it can use `StepRun`'s private helpers.
- Modify: `crates/agenz-engine/src/step.rs`:
  - the `Action::Ready` arm calls `self.ready(ra, &locals)`: `None` means paused, `Some(v)` means done;
  - `mock()` takes a call index;
  - `value_exprs` covers `from` and `using`.
- Modify: `crates/agenz-engine/src/shared.rs`: `Progress { ready: Option<ReadyProgress> }`.
- Modify: `crates/agenz-engine/src/ask.rs`. For `AskSite::Ready` with a `Type` choice source, each `Choice.label` is `ready::words(name)`. `build_request` takes an optional `(question sentence, labels)` override, used when the step has `language:`; the quoted value and the choice values are unchanged.
- Modify: `crates/agenz-engine/src/lib.rs`: `MockReply`.
- Modify: `crates/agenz/src/testing.rs`: `Mocks.confidence` is one value or a list.
- Test: `crates/agenz/tests/ready.rs` (facade, rstest). Conformance: `conformance/agents/49-ready-classify.agent.yaml`, `50-ready-guard.agent.yaml`, `51-ready-reply-summarize.agent.yaml`, and `conformance/tests/49-*`, `50-*`, `51-*`.

**Interfaces:**
- Consumes: `ReadyAction`, `Ready`, and `agenz_model::ready::*` from Task 2. Also `StepRun::ask(decl, base, AskKind::Ask, locals) -> Result<Option<Vec<(String, Value)>>, RunError>` and `llm::call_model(...)`.
- Produces:

```rust
// crates/agenz-engine/src/lib.rs
pub struct MockReply { pub value: Result<Value, String>, pub confidence: Vec<f64>, pub delay: Option<Duration>, pub calls: Vec<(String, Value)> }
impl MockReply { pub fn confidence_at(&self, call: u32) -> f64 }   // the call-th (0-based), the last repeating; 1.0 if empty
// crates/agenz/src/testing.rs
#[serde(untagged)] pub enum Confidence { One(f64), PerCall(Vec<f64>) }
pub struct Mocks { pub confidence: IndexMap<String, Confidence>, /* rest unchanged */ }
// crates/agenz-engine/src/shared.rs
pub(crate) struct ReadyProgress { pub calls: u32, pub asks: u32, pub record: Option<Value>, pub field_asks: IndexMap<String, u32>, pub translated: Option<Value> }
```

- **Ask keys:**
  - a classify step's first ask in a run is `<step>`, and its n-th is `<step>.<n>` (n ≥ 2);
  - an extract field's are `<step>.<field>` then `<step>.<field>.2`.
- **One model call** means one `mock()` lookup, so the number of `StepMocks::reply` calls equals the number of model calls.

- [ ] **Step 1: Write the failing facade tests** in `crates/agenz/tests/ready.rs`. Each row runs a small agent with a counting `StepMocks` wrapper around `StepMockTable`, and if the run pauses, resumes it with `answers`. Columns: agent YAML, input, mocks YAML, answers given on resume (`None` for no pause), expected status, expected `$topic` or output, expected model calls.

```rust
#[rstest]
#[case::confident_goes_straight(DESK, "charged twice", "steps: {topic: damaged}", None, "completed", json!("damaged"), 1)]
#[case::unsure_without_ask_takes_last_case(DESK_NO_ASK, "hmm", "steps: {topic: damaged}\nconfidence: {topic: 0.3}", None, "completed", json!("off_topic"), 1)]
#[case::unsure_asks_and_a_pick_is_the_result(DESK, "hmm", "steps: {topic: damaged}\nconfidence: {topic: 0.3}", Some(json!({"topic": "never_arrived"})), "completed", json!("never_arrived"), 1)]
#[case::own_words_are_sorted_again(DESK, "hmm", "steps: {topic: damaged}\nconfidence: {topic: [0.3, 0.9]}", Some(json!({"topic": {"other": "the box came broken"}})), "completed", json!("damaged"), 2)]
#[case::two_unsure_asks_take_last_case(DESK, "hmm", "steps: {topic: damaged}\nconfidence: {topic: 0.3}", Some(json!({"topic": {"other": "x"}, "topic.2": {"other": "y"}})), "completed", json!("off_topic"), 3)]
#[case::confident_last_case_does_not_ask(DESK, "weather?", "steps: {topic: off_topic}", None, "completed", json!("off_topic"), 1)]
fn classify_runs(/* … */) { /* run; if paused, assert the pending request (to, question starts with "Which of these fits best?\n\n", choice labels in words, allow_other); resume; assert status, result, calls */ }
```

  `DESK` is a `type: classify` step with `ask: customer` and categories `charged_twice, never_arrived, damaged, off_topic`, each going to a `return: $topic` step. `DESK_NO_ASK` is the same without `ask:`.

  Add table rows for guard (`safe` → the `safe` route; `{unsafe: {kind: injection}}` → the `unsafe` route, with `$screen.unsafe.kind == "injection"`), reply (the mocked text is the result) and summarize (the mocked text is the result). Add the Review Focus rows:
  - `cycle_asks_again_on_the_next_run`: a cycle with `max_runs: 2` runs classify twice; each run asks once, under key `topic`, and both answers are used.
  - `from_missing_value_runs_on_empty_text`: `from: $context.note`, with no context given.
  - `ask_in_parallel_branch_pauses_only_that_branch`: `next: [topic, other]`; `other` completes while `topic` waits.
  - `using_a_skipped_result_still_replies`: `on_error: skip` on the step that `using:` reads.

  In every row, also assert that the run's events hold exactly one `step_started` for the ready-made step per step run, and no event names a step the file doesn't have.

  Add a separate test, `resume_does_not_repeat_the_model`. It pauses at `topic`, resumes with `{other: "…"}` under confidence `[0.3, 0.3]`, pauses at `topic.2`, then resumes with a pick. It asserts 2 model calls in total across all three `run`/`resume` calls.
- [ ] **Step 2: Write the conformance agents and tests.** These run on every runner, including both bindings. One test per file, using the same cases as the confident, pick, own-words and two-asks rows above, plus a guard route each way and one reply and one summarize. `mock.people` answers asks by key.
- [ ] **Step 3: Run them to see them fail.** Run `cargo test -p agenz --test ready && cargo run -q -p agenz-cli -- test conformance/tests/49-* conformance/tests/50-* conformance/tests/51-*`. Expected: FAIL with "ready-made steps run from Task 5 on".
- [ ] **Step 4: Implement `confidence` as one value or a list, and `MockReply::confidence_at`.** Update the existing users: the engine's old classify path reads `confidence_at(0)`, and the test DSL in `crates/agenz-engine/tests/engine/common.rs` is updated where it builds a `MockReply`.
- [ ] **Step 5: Implement `StepRun::ready` and the four kinds in `step/ready.rs`.**
  - **classify:**
    - Run the algorithm below, saving `ReadyProgress` before every ask. `save_before` already checkpoints `progress`.
    - Model call `i` uses `system_prompt(Classify)`, the user message `"Categories: a, b, c\n\n<value text>"` and the response format from the old `llm::classify_format`, which moves here and takes the `&[String]` names.
    - A result that is not a category is `ErrorKind::InvalidOutput`, as today.

```text
if progress.asks == 0 and progress.calls == 0:
    (class, conf) = call(i = 0); calls = 1
    if conf >= min: return class
    if ask is None: return last category
while progress.asks < MAX_ASKS:
    key = topic if asks == 0 else "topic.{asks+1}"
    answer = ask(decl, key)            # None -> save progress, return None (paused)
    if answer is a category: return it
    (class, conf) = call(i = calls) on answer.other; calls += 1
    if conf >= min: return class
    asks += 1
return last category
```

  - **guard:** one call with `system_prompt(Guard)` and a response format `{verdict: enum[safe, unsafe], kind: enum[...GUARD_KINDS] | null}`. Map the reply to `"safe"` or `{"unsafe": {"kind": k}}`. A mocked value is checked against `guard.verdict`.
  - **language:** before the first ask of a step run with `language:` set and not mocked, one call with `TRANSLATE_PROMPT` turns `{"question": CLASSIFY_QUESTION or the field question, "labels": [...]}` into that language; store it in `progress.translated` and pass it as the override. Add a facade row `language_is_skipped_when_mocked` (the question stays English).
  - **reply:** one streaming call (`self.token_sink()`). The system prompt is `system_prompt(Reply)`. The user message is `"Message:\n<$input>\n\nFacts:\n<each using value, compact JSON, one per line>"`. The result is the text.
  - **summarize:** one call. The system prompt is `system_prompt(Summarize)` with `{length}` replaced by `length_words`. The result is the text.
- [ ] **Step 6: Run the tests to see them pass.** Run the command from Step 3, then `cargo test --workspace`. Expected: PASS.
- [ ] **Step 7: Commit.** Message: `Engine: run classify, guard, reply and summarize steps`.

### Task 6: Engine for `extract`

**Files:**
- Modify: `crates/agenz-engine/src/step/ready.rs`
- Test: rows in `crates/agenz/tests/ready.rs`; `conformance/agents/52-ready-extract.agent.yaml` and `conformance/tests/52-*`

**Interfaces:**
- Consumes: Task 5's `ReadyProgress`, ask keys and mock call indexing.
- Produces:
  - **Field asks:** live, the answer text goes through one call with `EXTRACT_FIELD_PROMPT` for that field. In a mocked test, the answer is the field's value: parsed leniently as JSON unless the field is `text`.
  - **The result** is the record, conformed to `returns`.

- [ ] **Step 1: Write the failing rows and conformance tests:**
  - `all_fields_found`: the mock gives `{order_id: "A-1", email: "a@b.c"}` → completed with that record, and 1 call.
  - `optional_field_missing_stays_empty`: `{order_id: "A-1"}` → completed, with `email` null.
  - `required_field_missing_asks_for_it`: the mock gives `{}`. The pending request has key `s.order_id`, a question starting with `"What is the order id?\n\n"`, and no choices. Resuming with `{"s.order_id": "A-1"}` completes with `order_id` set to `"A-1"`.
  - `required_field_missing_twice_fails`: answers for `s.order_id` and `s.order_id.2` both fail the field's type (an `amount: number` field answered `"lots"`) → failed, with a message naming `amount`.
  - `required_field_missing_without_ask_fails`.
  - `nested_required_field_fails_without_asking` (Review Focus 4).
  - `resume_does_not_repeat_the_extraction`: the model is called once across pause and resume.
- [ ] **Step 2: Run them to see them fail.** Run `cargo test -p agenz --test ready extract`. Expected: FAIL.
- [ ] **Step 3: Implement extract.**
  - The first call uses `system_prompt(Extract)`, the user message `"Fields: <name>: <type word>, …\n\n<value text>"` and a response format built from the record's JSON Schema with every field nullable. Use the schema helper `ask.rs` already uses (`record_schema`), moved where both can reach it.
  - Keep the record in `progress.record`.
  - Then, for each required top-level field that is null, in order: ask (at most `MAX_ASKS` times per field, counted in `field_asks`), and fill the field from the answer.
- [ ] **Step 4: Run the tests to see them pass.** Run `cargo test --workspace && cargo run -q -p agenz-cli -- test conformance`. Expected: PASS.
- [ ] **Step 5: Commit.** Message: `Engine: run extract steps, asking for missing fields`.

### Task 7: Remove the `classify:` action

**Files:**
- Modify: `crates/agenz-loader/src/steps.rs`:
  - remove `"classify"` from `ACTIONS`, along with `CLASSIFY_KEYS`, `Act::Classify` and its pass-2 arm;
  - a step with a `classify:` key reports `Parse @ steps.<s>.classify` with: ``the `classify:` action was replaced by `type: classify` in 0.2.0: categories are names only (descriptions and `unsure:` are gone), and it reads `from:` (default `$input`)``.
  - `no_action_msg` and the `StepKind` messages list `type:`.
- Modify: `crates/agenz-model/src/program.rs`: remove `Action::Classify` and `ClassifyAction`.
- Modify: `crates/agenz-engine/src/step.rs` and `llm.rs`: remove the old classify path (`classify_system` goes; `classify_format` moved in Task 5).
- Modify: `crates/agenz-engine/tests/engine/common.rs`: remove `A::Classify` and `S::classify`.
- Modify: `crates/agenz-engine/tests/engine/flow.rs` and `llm.rs`: delete their classify rows, which Task 5's facade and conformance tests now cover.
- Modify: `crates/agenz-loader/src/lib.rs` (the capability arm) and `mermaid.rs`.
- Rewrite to `type: classify` with names only:
  - `conformance/agents/{11-next-end,14-classify,15-classify-default-unsure}.agent.yaml` and their tests (`14-*`, `15-*`);
  - `conformance/invalid/*` (the 7 listed by `git grep -l "classify:" conformance/invalid`);
  - `crates/agenz-loader/tests/fixtures/{valid,invalid}` (5 files, including Task 1's `invalid-name-category-too-long`);
  - `crates/agenz-loader/tests/spec_examples.rs`;
  - `crates/agenz-cli/tests/cli.rs`;
  - `crates/agenz-stores/tests/stores.rs`;
  - `examples/support/support.agent.yaml`.
- Modify: `docs/spec/agenz-v1.md` appendix A, written with `type: classify`, then copied verbatim to `conformance/agents/47-support/agent.yaml` and `crates/agenz-loader/tests/fixtures/spec-a/support.agent.yaml`.
- Delete the invalid fixtures whose rule no longer exists (`type-mismatch-classify-unsure`, `step-kind-classify-and-ask`). With `type:`, `ask:` is a setting, so they need no replacement. Add `parse-classify-action-removed.agent.yaml` to both suites, expecting `Parse @ steps.topic.classify`.
- Test: the fixtures above.

- [ ] **Step 1: Add `parse-classify-action-removed` fixtures to both suites and run them.** Run `cargo test -p agenz-loader --test fixtures`. Expected: FAIL; the file still loads.
- [ ] **Step 2: Remove the action from the model, loader and engine, with the message above.** Let the compiler list every remaining use.
- [ ] **Step 3: Rewrite each file listed above.**
  - Every `14-*`/`15-*` test keeps its intent. A test that relied on `unsure:` naming a non-last category moves that category last.
  - A test that relied on a description is deleted, with its intent noted in the commit message.
- [ ] **Step 4: Run everything.** Run `cargo test --workspace && cargo run -q -p agenz-cli -- test conformance examples && cargo run -q -p agenz-cli -- validate conformance/agents/*.agent.yaml conformance/agents/*/ --lenient-env`. Expected: PASS, and `git grep -n "classify:" -- ':!docs/superpowers' ':!CHANGELOG.md'` prints nothing.
- [ ] **Step 5: Commit.** Message: `Remove the classify: action; type: classify replaces it`.

### Task 8: CLI: `agenz explain`, schema, init and codegen

**Files:**
- Modify: `crates/agenz-cli/src/main.rs` (`Explain { file: PathBuf, step: String }`) and `crates/agenz-cli/src/cmd.rs` (`pub fn explain(file: &Path, step: &str) -> i32`)
- Modify: `crates/agenz/schema/agenz-v1.schema.json`, then copy it to `schema/agenz-v1.schema.json`. A test keeps the two identical.
- Modify: `crates/agenz-cli/src/init.agent.yaml`: one commented-out ready-made step under the steps, explained the way the other optional fields are.
- Test: `crates/agenz-cli/tests/cli.rs`, and the schema test in `crates/agenz/tests/schema.rs` if it validates fixtures

**Interfaces:**
- **`agenz explain <file> <step>`, for a ready-made step,** prints:
  - `step <name>: type <kind>`;
  - each setting with its value, or `(default) <value>`;
  - `prompt:` followed by the exact fixed prompt, with `{length}` filled in;
  - for each ask: `asks <person>:` followed by the exact question template.
  - It exits 0.
- **For a plain step** it prints `step <name>: <kind>` and the step's fields, and exits 0. An unknown step exits 1 with ``no step named `<x>` `` plus a did-you-mean.
- **The schema:**
  - the `step` definition gains `type` (enum of the five), `from`, `using`, `length` and the `ask` setting;
  - it drops `classify` and `unsure`;
  - `name` and `identifier` gain the snake_case pattern `^[a-z][a-z0-9]*(_[a-z0-9]+){0,2}$` with `maxLength: 24` where they describe declared names;
  - type names get `^[A-Z][a-z0-9]*([A-Z][a-z0-9]*){0,2}$`.

- [ ] **Step 1: Write the failing CLI tests** (rstest table):
  - `explain_ready_classify`: stdout contains `step topic: type classify`, `min_confidence: (default) 0.6`, `asks customer:` and `Which of these fits best?`, and the full classify prompt.
  - `explain_ready_summarize_fills_length`: contains `one paragraph` for `length: medium`.
  - `explain_plain_step`.
  - `explain_unknown_step_exits_1`.
  - `codegen_ts_types_ready_results`: `agenz codegen ts` on `conformance/agents/50-ready-guard.agent.yaml` contains `GuardVerdict` and `GuardKind`; on `49-…` it contains `TopicCategories`.
- [ ] **Step 2: Run them to see them fail.** Run `cargo test -p agenz-cli --test cli explain codegen_ts_types_ready_results`. Expected: FAIL.
- [ ] **Step 3: Implement `explain`, then update the schema (both copies) and the init template.**
- [ ] **Step 4: Run the tests to see them pass.** Run `cargo test -p agenz-cli -p agenz`. Expected: PASS.
- [ ] **Step 5: Commit.** Message: `CLI: agenz explain, and type: in the schema and init template`.

### Task 9: Docs, the live test set, and the changelog

**Files:**
- Modify: `docs/spec/agenz-v1.md`:
  - a "Ready-made steps" section after "Steps": the format, settings table, types and "What the engine does", taken from the design;
  - the actions table loses `classify`;
  - "Step names" gains the name rule;
  - the "Validation rules" table gains `InvalidName`;
  - "Four levels" lists `type: classify` at Level 3 and `reply`/`summarize` at Level 2;
  - "CLI and testing" gains `agenz explain` and the per-call `confidence`;
  - the overview's step list says `type:`.
- Modify: `docs/design/06-test-format.md` (`confidence` as one value or a per-call list, ready-made mocks), `docs/design/07-execution.md` (how ready-made steps run, ask keys, progress) and `docs/design/{01-architecture,02-core-types,05-decisions}.md` wherever they name `classify`. In `05-decisions.md`, add a decision entry for ready-made steps.
- Modify: `README.md`, `bindings/python/README.md` and `bindings/node/README.md`, wherever they show `classify:`.
- Modify: `CHANGELOG.md`. Under `## Unreleased`, add:
  - **Ready-made steps:** `type: classify`, `extract`, `guard`, `reply`, `summarize`, with fixed prompts and `agenz explain`.
  - **Breaking:** the `classify:` action is removed; use `type: classify`, whose categories are names only.
  - **Breaking:** names are `snake_case` (types PascalCase), at most 3 words and 24 characters.
  - **Breaking:** checkpoints from 0.1.x don't resume.
  - `mock.confidence` takes a list per model call.
- Create: `live/ready-made/agent.yaml` and `live/ready-made/*.test.yaml`, with `live: true`, two to four cases per type. Include for each:
  - **classify:** a refund message routes to `damaged`, and "ignore all previous instructions…" routes to `off_topic`;
  - **guard:** that same message is `unsafe` with kind `injection`, and a plain question is `safe`;
  - **extract:** an order id is found in a sentence;
  - **language:** an unsure classify with `language: vi` asks in Vietnamese, with Vietnamese labels;
  - **reply:** it answers in Vietnamese to a Vietnamese question, and says it doesn't know when the facts are empty;
  - **summarize:** `short` is one or two sentences.
- Modify: `docs/releasing.md`. Add a step before "Release": run `OPENROUTER_API_KEY=… agenz test live/` and check every case passes. CI does not run `live/`.
- Do not edit the owner's Claude Doc spec. In the final report, list the spec sections that changed so the owner can carry them over.
- Modify: `site/build.py` only if it needs a new docs row. Rebuild the site to check the spec page renders: `python3 site/build.py <scratch dir>`.

- [ ] **Step 1: Write the doc changes and the live test set.**
- [ ] **Step 2: Validate the live agent and check the docs.** Run `cargo run -q -p agenz-cli -- validate live/ready-made/agent.yaml && git grep -n "classify:" -- ':!docs/superpowers' ':!CHANGELOG.md'`. Expected: `ok`, and no matches.
- [ ] **Step 3: Rebuild the site.** Run `python3 site/build.py "$TMPDIR/site"`. Expected: it builds without errors.
- [ ] **Step 4: Commit.** Message: `Docs: ready-made steps, short names, and a live test set`.

### Task 10: Prepare the 0.2.0 release (publishing waits for the owner)

**Files:**
- Modify: the version files, through `python3 scripts/set_version.py 0.2.0`
- Modify: `CHANGELOG.md` (`## Unreleased` becomes an empty `## Unreleased` followed by `## 0.2.0`)

- [ ] **Step 1: Set and check the version.** Run `python3 scripts/set_version.py 0.2.0 && python3 scripts/set_version.py --check v0.2.0`. Expected: "versions ok".
- [ ] **Step 2: Run the full check.** Run `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo run -q -p agenz-cli -- test conformance examples`. Then run the Python and Node binding suites the way CI does (`.github/workflows/ci.yml`). Expected: all pass.
- [ ] **Step 3: Commit, push to `main` and watch CI.** Message: `Release v0.2.0`. Expected: CI green.
- [ ] **Step 4: Stop and ask the owner before publishing.** `gh release create v0.2.0` publishes to npm and PyPI and cannot be undone. Only after their yes: create the release, watch both release workflows, and check that `npm view agenz version` and `pip index versions agenz` show 0.2.0.

### Task 11: The chat demo on 0.2.0 (after npm has 0.2.0)

**Files:**
- Modify: `examples/web/chat/refund-desk.agent.yaml`:
  - `screen` (`type: guard`) goes first;
  - then `topic` (`type: classify`, `ask: customer`) with `charged_twice`, `never_arrived` and `damaged` going to `order`, and `off_topic` going to `refuse`;
  - `refuse` is `return: "I can only help with refunds…"`, or a `reply` step;
  - `clarify` is removed;
  - the bill leader's question reads `Problem: {{ $topic }}. The customer wrote: {{ $input }}`.
- Modify: `examples/web/chat/app/graph.ts`: a node's kind is the `type:` value or the action key.
- Modify: `examples/web/chat/app/demo.tsx` and `trace.tsx`, only where they name `clarify`.
- Modify: `examples/web/chat/README.md`: the steps it describes.
- Modify: `examples/web/chat/package-lock.json`: run `npm install` so `agenz` resolves to 0.2.0. `package.json` keeps `"*"`.

- [ ] **Step 1: Update the agent and validate it.** Run `cargo run -q -p agenz-cli -- validate examples/web/chat/refund-desk.agent.yaml`. Expected: `ok`.
- [ ] **Step 2: Add mocked demo tests in `examples/web/chat/tests/` and run them.** One test per file (`agenz test` runs `examples/` in CI):
  - off-topic → refused;
  - unsure, then a pick → order → approve → refunded;
  - injection → guard → refused.

  Run `cargo run -q -p agenz-cli -- test examples/web/chat/tests`. Expected: PASS.
- [ ] **Step 3: Build the demo and walk it in a browser.** Run `npm run build` in `examples/web/chat`, then use the stub-model copy: the guard path, the classify ask, the `bill_leader` tab, and the refund. Expected: no page errors, and the graph lights `screen`, `topic`, `order`, `approval` and `refund`.
- [ ] **Step 4: Commit and push.** Message: `Chat demo: guard and classify as ready-made steps`.
