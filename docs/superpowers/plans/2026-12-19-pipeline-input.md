# Pipeline input Implementation Plan

> **For agentic workers:** executed natively (superpowers:executing-plans), TDD per task.

**Goal:** each step receives the previous step's output as `$input`; the first step receives
what the user typed, readable anywhere as `$run.input`.

**Spec:** `docs/superpowers/specs/2026-12-19-pipeline-input-design.md`

## Global Constraints

- Table-driven tests (rstest `#[case]`), one test per fixture file.
- No Windows. No trace of the old project name. Commit trailers as in the session.
- Ships as 0.3.0 (npm `agenz`, PyPI `agenz`): it changes what `$input` means in existing
  agent files and adds variants to public enums, a breaking change under semver for 0.x.

## Tasks

1. **agenz-expr:** `TypeEnv.input: Ty` (default text) is what `$input` type-checks as;
   `Scope::run_input()`; `$run.input` (text) in type env, eval and templates.
2. **agenz-model:** `Thread.input: Option<Value>` (serde default); `DiagCode::JoinInput`.
3. **agenz-loader:**
   - pre-pass `flow_in::input_types(srcs, shapes, types) -> Vec<Ty>` over raw `next:`,
     default next, `on_error:` and `on_max:` edges; deciders (classify, guard, route) pass
     their input type on; asks with `allow_other` pass untyped; the first step gets text;
   - `Pass2::step` sets `env.input`; `Reads.input` records a `$input` read, written or
     implicit (ready `from:` default, reply, tool `with:` default);
   - tool with no `with:` and a declared `input:` sends `$input`, checked against it;
   - `reply` takes `from:`;
   - `JoinInput` after graph analysis for a parallel join that reads `$input`.
4. **agenz-engine:** thread input carried in `StepJob` and `ThreadScope`; on completion
   the thread's input becomes what the step passes on (deciders: their input; ask: the
   answer, own words as text; others: their result); `on_error: skip` and `goto` keep it;
   a fork gives each branch the forking thread's input; a run starts with the run's text.
5. **Repo agents:** a one-off script rewrites `$input` to `$run.input`, and adds
   `from: $run.input` to ready-made steps, in every step whose input is no longer the
   run's text, so behaviour is unchanged. Then all suites.
6. **Docs:** spec (rules, references, ready-made settings, a new "Input" section under
   Steps), `07-execution.md`, decision D-72, CHANGELOG, schema descriptions, `agenz init`,
   site, Claude Doc copy of the spec.
7. **Demo:** `clarify` → `topic` loop, `recheck` gone, approval reads `$topic`; its tests.
8. **Review, release:** fresh whole-branch review; fixes test-first; bump to 0.3.0; CI;
   `gh release create v0.3.0`; verify both registries; smoke-test installs.

## Review Focus

- A `$input` path checked at load against a type that a cycle or `on_error: skip` widens.
- A paused run resumed: the thread's input must survive the checkpoint.
- Parallel branches each get the fork's output; the join cannot read `$input`.
- Own-words answer flowing as text while `$step` keeps `{ other: … }`.
- Existing agents keep their behaviour after the rewrite (tests, examples, live).
