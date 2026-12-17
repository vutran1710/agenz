// Type definitions for `agenz`, the TypeScript binding of Agenz.
//
// This file is the public API. The implementation is `src-ts/` (compiled to `dist/`);
// `src-ts/api-check.ts` fails the build when the two drift apart.
//
// Field names are camelCase. Data inside them (agent inputs and outputs, state values,
// answers, JSON Schemas, model parameters) is passed through unchanged.

// ---------------------------------------------------------------- JSON

/** Any JSON value. */
export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

/** A JSON Schema document. */
export type JsonSchema = { [key: string]: Json };

// ---------------------------------------------------------------- Results

/** `running` is only seen through `get()` of a run in flight. */
export type RunStatus = "running" | "paused" | "completed" | "failed" | "stopped";

export type RunErrorKind =
  | "eval"
  | "host"
  | "gateway"
  | "timeout"
  | "limit"
  | "cancelled"
  | "invalid_output"
  | "invalid_answer"
  | "state"
  | "store"
  | "internal";

/** Why a run failed (`RunResult.error`). */
export interface RunError {
  kind: RunErrorKind;
  message: string;
  /** The failing step, when there is one. */
  step?: string;
}

/** Token counts and cost, when the gateway reports them. */
export interface Usage {
  inputTokens: number;
  outputTokens: number;
  costUsd?: number;
}

export interface RunMeta {
  /** Steps executed. */
  steps: number;
  /** Executions per step id. */
  visits: Record<string, number>;
  /** Active execution time, excluding pauses. */
  activeTimeMs: number;
  usage: Usage;
  /** `max_steps`, `loop:<step>`, `timeout:<step>`, `timeout:run`, `timeout:wall`, `cancelled`, or null. */
  stoppedBy: string | null;
}

/** What every way of running an agent ends in. */
export interface RunResult<Output extends object = Record<string, unknown>> {
  runId: string;
  agent: string;
  status: RunStatus;
  /** `completed` only: exactly the declared outputs, type-checked. */
  output?: Output;
  /** `stopped` only: the declared outputs computable from the current state. */
  partial?: Partial<Output>;
  /** `paused` only (empty otherwise): the outstanding asks. */
  pending: AskRequest[];
  /** `failed` only. */
  error?: RunError;
  meta: RunMeta;
}

// ---------------------------------------------------------------- Human input

/** One offered choice of an ask. */
export interface Choice {
  /** The value to answer with. For a payload variant this is the variant name; answer `{ [variant]: { ...payload } }`. */
  value: Json;
  label: string;
  description?: string;
  /** JSON Schema of the payload form, for sum variants with payload fields. */
  form?: JsonSchema;
}

/** What a human hook receives, and what a paused run reports as pending. */
export interface AskRequest {
  askId: string;
  /** The key to answer by in `resume`: the ask id, plus `#<branch>` inside a parallel or map branch. */
  key: string;
  runId: string;
  step: string;
  branch?: number;
  hook: string;
  /** The rendered question. */
  question: string;
  choices: Choice[];
  select: "one" | "many";
  min: number;
  max?: number;
  /** Whether a free-text answer is allowed (`{ custom: "..." }`). */
  custom: boolean;
  /** JSON Schema of a valid answer. */
  answerSchema: JsonSchema;
  /** When the ask times out (unix ms), if it has a timeout. */
  deadlineMs?: number;
}

/**
 * An answer to an ask: a choice value (`"Approve"`), a payload variant
 * (`{ Partial: { amount: 40 } }`), a custom answer (`{ custom: "text" }`) or, for
 * `select: many`, a list or `{ picked: [...], custom?: "text" }`.
 */
export type Answer = Json;

/** Answers for `resume`, by ask key (or bare ask id when unambiguous). */
export type Answers = Record<string, Answer>;

declare const deferBrand: unique symbol;

/** The type of the `Defer` sentinel. */
export interface Defer {
  readonly [deferBrand]: "Defer";
}

/**
 * Return `Defer` from a human hook to pause the run; answer later with `resume`. A
 * unique frozen object (compared by identity), shared by every copy of the package.
 */
export declare const Defer: Defer;

// ---------------------------------------------------------------- Events

interface EventEnvelope {
  /** Event schema version. */
  v: number;
  /** Per-run sequence number. */
  seq: number;
  runId: string;
}

export interface RunStartedEvent extends EventEnvelope {
  type: "run_started";
  agent: string;
}

export interface StepStartedEvent extends EventEnvelope {
  type: "step_started";
  step: string;
  branch?: number;
}

export interface TokenEvent extends EventEnvelope {
  type: "token";
  step: string;
  branch?: number;
  text: string;
}

export interface ToolCalledEvent extends EventEnvelope {
  type: "tool_called";
  step: string;
  branch?: number;
  tool: string;
  callId: string;
  input: Json;
  output?: Json;
  error?: string;
}

export interface StateUpdatedEvent extends EventEnvelope {
  type: "state_updated";
  field: string;
  value: Json;
}

export interface AskPendingEvent extends EventEnvelope {
  type: "ask_pending";
  request: AskRequest;
}

export interface StepEndedEvent extends EventEnvelope {
  type: "step_ended";
  step: string;
  branch?: number;
  durationMs: number;
}

export interface RunEndedEvent extends EventEnvelope {
  type: "run_ended";
  result: RunResult;
}

/** A run event. The last event of a run is `run_ended`. */
export type RunEvent =
  | RunStartedEvent
  | StepStartedEvent
  | TokenEvent
  | ToolCalledEvent
  | StateUpdatedEvent
  | AskPendingEvent
  | StepEndedEvent
  | RunEndedEvent;

export type RunEventType = RunEvent["type"];

/**
 * The events of one run. Iterate it with `for await`; breaking out of the loop (or an
 * aborted `signal`) cancels the run.
 */
export interface RunEventStream extends AsyncIterableIterator<RunEvent> {
  readonly runId: string;
  /** Cancel the run; the stream then ends with `run_ended` (status `stopped`). */
  cancel(): void;
  /** Consume the remaining events and return the run's result. */
  result(): Promise<RunResult>;
}

// ---------------------------------------------------------------- Models (custom adapters)

export type Role = "system" | "user" | "assistant" | "tool";

export type Part =
  | { type: "text"; text: string }
  | { type: "tool_call"; id: string; name: string; arguments: Json }
  | { type: "tool_result"; callId: string; content: Json; isError: boolean };

export interface Message {
  role: Role;
  parts: Part[];
}

export interface ToolSpec {
  name: string;
  description?: string;
  /** JSON Schema of the arguments. */
  inputSchema: JsonSchema;
}

export interface ResponseFormat {
  name: string;
  schema: JsonSchema;
}

/** The normalized model call a custom adapter (`adapter: custom` gateway) receives. */
export interface ChatRequest {
  model: string;
  messages: Message[];
  tools: ToolSpec[];
  /** Structured output: the reply must match `schema`. */
  responseFormat?: ResponseFormat;
  /** Provider parameters (`temperature`, `max_tokens`, ...), passed through. */
  params: Record<string, Json>;
  /** Whether the caller wants tokens streamed. */
  stream: boolean;
}

export type Finish = "stop" | "tool_calls" | "length" | "content_filter" | { other: string };

/** What a custom adapter returns. A plain string is a text reply. */
export interface ChatResponse {
  message: Message;
  usage?: Usage;
  /** Defaults to `tool_calls` when the message has tool calls, else `stop`. */
  finish?: Finish;
  model?: string;
}

// ---------------------------------------------------------------- Host callbacks

/** What every host callback receives besides its input. */
export interface CallContext {
  runId: string;
  step: string;
  /** Branch index inside a `parallel` or `map`. */
  branch?: number;
  /** Model attempt number (1-based) for custom adapters; 1 elsewhere. */
  attempt: number;
  /** When the operation must finish (unix ms). Hooks have none: waiting for a person is not timed here. */
  deadlineMs?: number;
  /** Aborted when the engine cancels the call: step timeout, run cancellation, a failing sibling branch. */
  signal: AbortSignal;
  /** W3C `traceparent` of the callback's span, when tracing is on. */
  traceparent?: string;
}

/** A `custom` step's read-only view: state fields, then run inputs of the same name (D-21). */
export type StateView = Readonly<Record<string, Json>>;

/** A `custom` step's writes: `{ field: value }` (each through the field's reducer), or a list of `{ field, value }`. */
export type StateWrites = Record<string, unknown> | Array<{ field: string; value: unknown }> | null | undefined | void;

/** A tool. Its result must match the tool's declared output contract. Sync or async. */
export type ToolFn<Input = any, Output = unknown> = (input: Input, ctx: CallContext) => Output | Promise<Output>;

/** A `custom` step handler. Sync or async. */
export type StepFn = (state: StateView, ctx: CallContext) => StateWrites | Promise<StateWrites>;

/** A human hook: answer now, or return `Defer` to pause the run. Sync or async. */
export type HumanFn = (request: AskRequest, ctx: CallContext) => Answer | Defer | Promise<Answer | Defer>;

/**
 * A custom model adapter. Throw to fail the attempt: an error with a numeric `status`
 * maps like an HTTP status (429 and 5xx are retried, honoring `retryAfterMs`); any other
 * error counts as a connection error and is retried by the model's retry policy.
 */
export type LlmFn = (request: ChatRequest, ctx: CallContext) => ChatResponse | string | Promise<ChatResponse | string>;

// ---------------------------------------------------------------- Agents

export interface AgentOptions {
  /** Checkpoint store URI: `memory`, `sqlite:///abs/path.db`, `sqlite://rel/path.db`, `sqlite::memory:`. Default: the file's `checkpoints` block. */
  checkpoints?: string;
  /** Environment for `$env.X`. When given, only these variables are visible; default: the process environment. */
  env?: Record<string, string>;
  /** How often `wait` polls the store (default 500 ms). */
  pollIntervalMs?: number;
  /** Register up front; the agent is then checked (sealed) immediately (D-20). */
  tools?: Record<string, ToolFn>;
  handlers?: Record<string, StepFn>;
  hooks?: Record<string, HumanFn>;
  llms?: Record<string, LlmFn>;
}

export interface RunOptions {
  /** Aborting it cancels the run, which ends `stopped` (`meta.stoppedBy: "cancelled"`). */
  signal?: AbortSignal;
}

export interface ResumeOptions extends RunOptions {
  /** Resume a checkpoint written by a changed agent file when it is still compatible. */
  allowUpgrade?: boolean;
}

export interface WaitOptions {
  /** Give up after this long and return the latest result. Default: no limit. */
  timeoutMs?: number;
}

/** The callbacks an agent file needs. */
export interface Requirements {
  tools: string[];
  handlers: string[];
  hooks: string[];
  adapters: string[];
}

export interface Span {
  line: number;
  col: number;
  offset: number;
  len: number;
}

/** A load-time finding. */
export interface Diagnostic {
  code: string;
  level: "error" | "warning";
  message: string;
  /** YAML path, e.g. `steps.route.cases.tech`. */
  path: string;
  span?: Span | null;
}

/**
 * A loaded agent. Register its callbacks, then run it. Registration closes when the
 * agent is sealed: by `check()`, or by the first `run`, `stream`, `resume` or
 * `streamResume` (D-20).
 */
export interface Agent {
  readonly name: string;
  /** Absolute path of the agent file. */
  readonly path: string;
  readonly version?: string;
  readonly description?: string;
  readonly requirements: Requirements;
  /** Load warnings. */
  readonly warnings: Diagnostic[];
  /** Whether registration is closed. */
  readonly sealed: boolean;

  /** Register a tool (`tool` steps and tool calls of `llm` steps). */
  tool<Input = any, Output = unknown>(name: string, fn: ToolFn<Input, Output>): this;
  /** Register a `custom` step handler. */
  step(name: string, fn: StepFn): this;
  /** Register a human hook (`via:` / `human_hook`). `cli`, `mock`, `defer` and `webhook` are reserved (D-23). */
  human(name: string, fn: HumanFn): this;
  /** Register a custom model adapter (`adapter: custom`, `handler: <name>`). */
  llm(name: string, fn: LlmFn): this;

  /** Seal the agent: throws `RegistrationError` listing every missing callback. Idempotent. */
  check(): void;

  /** Run to completion, pause, failure or stop. */
  run<Output extends object = Record<string, unknown>>(input?: Record<string, unknown>, options?: RunOptions): Promise<RunResult<Output>>;
  /** Run and stream the events; the last is `run_ended`. */
  stream(input?: Record<string, unknown>, options?: RunOptions): RunEventStream;
  /** Answer pending asks and continue a paused run. */
  resume<Output extends object = Record<string, unknown>>(runId: string, answers: Answers, options?: ResumeOptions): Promise<RunResult<Output>>;
  /** Resume and stream the events. */
  streamResume(runId: string, answers: Answers, options?: ResumeOptions): RunEventStream;
  /**
   * Cancel a run. One running in this process stops at its next await point and this
   * resolves with its final result; a paused run is stopped in the store. Null when the
   * run is unknown.
   */
  cancel(runId: string): Promise<RunResult | null>;
  /** The latest stored result, from any process; null when unknown. */
  get(runId: string): Promise<RunResult | null>;
  /**
   * Wait until the run reaches a terminal status (or `timeoutMs` passes) and return its
   * latest result. Runs started by this agent object are awaited directly, even before
   * their first checkpoint; others are polled from the store. Null when unknown.
   */
  wait(runId: string, options?: WaitOptions): Promise<RunResult | null>;
}

/**
 * Load an agent file. Rejects with `LoadError` when the file is invalid. With `tools`,
 * `handlers`, `hooks` or `llms` in the options, registers them and checks immediately
 * (rejecting with `RegistrationError`).
 */
export declare function agent(path: string | URL, options?: AgentOptions): Promise<Agent>;

/** Reserved for v2: always throws `AgentError` (code `NotImplemented`). */
export declare function agentSwarm(...args: unknown[]): never;

// ---------------------------------------------------------------- Errors

export type AgentErrorCode =
  | "Io"
  | "Load"
  | "Registration"
  | "Config"
  | "Sealed"
  | "InvalidInput"
  | "InvalidRunId"
  | "UnknownRun"
  | "NotPaused"
  | "InvalidAnswer"
  | "IncompatibleCheckpoint"
  | "WrongAgent"
  | "Store"
  | "NotImplemented"
  | "Internal";

/**
 * Errors creating or using an agent. Failures during a run are not thrown: they are
 * reported in `RunResult.error`.
 */
export declare class AgentError extends Error {
  readonly code: AgentErrorCode;
  /** Details by code: `key` (InvalidAnswer), `runId` and `status` (NotPaused, UnknownRun, WrongAgent). */
  readonly details: Record<string, unknown>;
  constructor(code: AgentErrorCode, message: string, details?: Record<string, unknown>);
}

/** The agent file failed to load. */
export declare class LoadError extends AgentError {
  readonly origin: string | null;
  readonly diagnostics: Diagnostic[];
  constructor(message: string, origin: string | null, diagnostics: Diagnostic[]);
}

/** Callbacks the agent needs that are not registered (or use a reserved hook name). */
export declare class RegistrationError extends AgentError {
  readonly agent: string;
  readonly missingTools: string[];
  readonly missingHandlers: string[];
  readonly missingHooks: string[];
  readonly missingAdapters: string[];
  /** Hooks registered under a built-in name (`cli`, `mock`, `defer`, `webhook`). */
  readonly reservedHooks: string[];
  constructor(message: string, fields: RegistrationErrorFields);
}

export interface RegistrationErrorFields {
  agent: string;
  missingTools?: string[];
  missingHandlers?: string[];
  missingHooks?: string[];
  missingAdapters?: string[];
  reservedHooks?: string[];
}

// ---------------------------------------------------------------- Testing

/** Outcome of one conformance test (a `*.agenz-test.yaml` file or an invalid fixture). */
export interface TestReport {
  name: string;
  file: string;
  outcome: "passed" | "failed" | "skipped";
  /** Why it failed (empty when it passed). */
  failures: string[];
  durationMs: number;
}

/**
 * Run Agenz test files (format: docs/design/06-test-format.md) found under `paths`,
 * at most `jobs` at a time (default: the number of CPUs).
 */
export declare function runTests(paths: string[], jobs?: number): Promise<TestReport[]>;

// Only the declarations marked `export` are public.
export {};
