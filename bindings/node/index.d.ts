// Type definitions for `agenz`, the TypeScript binding of Agenz.
//
// This file is the public API. The implementation is `src-ts/` (compiled to `dist/`);
// `src-ts/api-check.ts` fails the build when the two drift apart.
//
// Field names are camelCase. Data inside them (context, results, state values, answers,
// JSON Schemas, model parameters) is passed through unchanged.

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
  | "check"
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
  /** Step runs, all loops included. */
  steps: number;
  /** Runs per step (`$run.runs.<step>`). */
  runs: Record<string, number>;
  /** Working time; waiting for people excluded. */
  activeTimeMs: number;
  usage: Usage;
  /**
   * The limit that stopped (or failed) the run: `max_steps`, `timeout:<step>`,
   * `timeout`, `wait_timeout`, `cancelled`; or `max_runs:<step>` when a completed run
   * ended at that step's run limit. Null otherwise.
   */
  stoppedBy: string | null;
}

/**
 * What a step tells about its result, beside it (`_meta`): how sure it is (`confidence`,
 * from 0 to 1), and any other facts it added.
 */
export interface Meta {
  confidence: number;
  [key: string]: Json;
}

/** What every way of running an agent ends in. */
export interface RunResult<Output = Json> {
  runId: string;
  agent: string;
  status: RunStatus;
  /** `completed` only: the result of the last step that ran, or a `return` step's value. */
  output?: Output;
  /** `stopped` only: the current result when a limit stopped the run. */
  partial?: Json;
  /** `paused` only (empty otherwise): the open questions. */
  pending: AskRequest[];
  /** `failed` only. */
  error?: RunError;
  meta: RunMeta;
  /** With `output`: its `_meta` (how sure the last step is of it, and what it added). */
  outputMeta?: Meta;
}

// ---------------------------------------------------------------- Asking people

/** One offered choice of an ask. */
export interface Choice {
  /** The value to answer with. For a choice that carries fields this is its name; answer `{ [name]: { ...fields } }`. */
  value: Json;
  label: string;
  description?: string;
  /** JSON Schema of the fields to fill in, for a choice that carries fields. */
  form?: JsonSchema;
}

/** What a question is: an ask, or a confirmation before a tool call (`confirm:`). */
export type AskKind =
  | { type: "ask" }
  /** Answer `yes` to make the call, `no` to skip it. */
  | { type: "confirm"; tool: string; input: Json };

/** What a person handler or channel receives, and what a paused run reports as pending. */
export interface AskRequest {
  /** The ask's declaration. */
  askId: string;
  /**
   * The key to answer by in `resume`: the step name for an `ask:` step (`refund`);
   * `<step>.<path>` for an inline `ask.<person>(...)` (`send.with.body`); `<step>.confirm`
   * for a tool confirmation (`<step>.confirm.<n>` for the n-th confirmed call of a prompt
   * step); `<key>@<person>` when several people are asked.
   */
  key: string;
  runId: string;
  step: string;
  /** Who is asked: a name from the agent's `ask:` block, or `user`. */
  to: string;
  kind: AskKind;
  /** The rendered question. */
  question: string;
  choices: Choice[];
  pick: "one" | "many";
  min: number;
  max?: number;
  /** Whether a free-text answer is allowed (`{ other: "..." }`). */
  allowOther: boolean;
  /** JSON Schema of a valid answer. */
  answerSchema: JsonSchema;
  /** When the ask times out (unix ms), if it has a timeout. */
  deadlineMs?: number;
}

/**
 * An answer to an ask: a choice (`"approve"`), a choice with fields
 * (`{ partial: { amount: 40 } }`), free text (`{ other: "text" }`, with `allowOther`),
 * `"yes"`/`"no"` (or `true`/`false`) for yes/no, or for `pick: many`
 * `{ picked: [...], other?: "text" }`.
 */
export type Answer = Json;

/** Answers for `resume`, by ask key. */
export type Answers = Record<string, Answer>;

declare const deferBrand: unique symbol;

/** The type of the `Defer` sentinel. */
export interface Defer {
  readonly [deferBrand]: "Defer";
}

/**
 * Return `Defer` from a person handler or a channel's `ask` to pause the run; answer later
 * with `resume`. A unique frozen object (compared by identity), shared by every copy of
 * the package.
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

/**
 * When a message is told: `before` (`say_before:`), `after` (`say:`), `edge` (a case's or
 * `on_error`'s `say:`), or `tool` (a prompt's model called its say tool).
 */
export type SayHook = "before" | "after" | "edge" | "tool";

/** `to` was told something; nothing is answered. */
export interface SaidEvent extends EventEnvelope {
  type: "said";
  step: string;
  branch?: number;
  to: string;
  message: string;
  metadata?: unknown;
  hook: SayHook;
}

export interface StepEndedEvent extends EventEnvelope {
  type: "step_ended";
  step: string;
  branch?: number;
  durationMs: number;
  /** The `_meta` of the step's result, when it has one. */
  meta?: Meta;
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
  | SaidEvent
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

// ---------------------------------------------------------------- Models (custom gateways)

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

/** The normalized model call the model behind a `type: custom` gateway receives. */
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

/** What the model behind a custom gateway returns. A plain string is a text reply. */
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
  /** Model attempt number (1-based) for custom gateways; 1 elsewhere. */
  attempt: number;
  /** When the operation must finish (unix ms): the step's deadline, or for a question the ask's `timeout`. */
  deadlineMs?: number;
  /** Aborted when the engine cancels the call: step timeout, run cancellation, a failing sibling branch. */
  signal: AbortSignal;
  /** W3C `traceparent` of the callback's span, when tracing is on. */
  traceparent?: string;
}

/** The read-only view of the run a `run:` handler receives beside its input. Frozen. */
export interface StateView {
  /** The state fields set so far (a parallel branch sees its own). */
  readonly state: Readonly<Record<string, Json>>;
  /** `$input`: the run's text. */
  readonly input: string;
  /** `$context`: the facts the app passed. */
  readonly context: Readonly<Record<string, Json>>;
  readonly runId: string;
}

/**
 * A tool the agent file declares `{}`. It gets the call's input (checked against the
 * tool's `input:` type, when it has one) and returns the tool's result, saved as
 * returned. Sync or async.
 */
export type ToolFn<Input = any, Output = unknown> = (input: Input, ctx: CallContext) => Output | Promise<Output>;

/** What the app says about a tool: shown to the model when the agent file gives none. */
export interface ToolOptions {
  description?: string;
  /** JSON Schema of the arguments. */
  inputSchema?: JsonSchema;
}

/**
 * A `run:` handler. It gets the step's `with:` value (`{}` without one) and a read-only
 * view of the run; its return value is the step's result, saved like any other
 * (`undefined` is null). Sync or async.
 */
export type HandlerFn<Input = any, Output = unknown> = (
  input: Input,
  state: StateView,
  ctx: CallContext,
) => Output | Promise<Output>;

/**
 * A person handler: answers the questions put to one person (see `Agent.person`).
 * Answer now, or return `Defer` to pause the run. Sync or async.
 */
export type PersonFn = (request: AskRequest, ctx: CallContext) => Answer | Defer | Promise<Answer | Defer>;

/**
 * The model behind a `type: custom` gateway. Throw to fail the attempt: an error with a
 * numeric `status` maps like an HTTP status (429 and 5xx are retried, honoring
 * `retryAfterMs`); any other error counts as a connection error and is retried by the
 * model's `retries`.
 */
export type LlmFn = (request: ChatRequest, ctx: CallContext) => ChatResponse | string | Promise<ChatResponse | string>;

// ---------------------------------------------------------------- Channel plugins

/**
 * A person as a channel plugin sees them: from `ask.<name>.<kind>: <config>` in the
 * agent file.
 */
export interface Person {
  /** Their name in the `ask:` block. */
  name: string;
  /** The channel kind: the key under their name, e.g. `slack`. */
  channel: string;
  /**
   * The channel's config as written, with `$env` resolved: it may hold secrets. The
   * plugin defines its shape; `http: <url>` arrives as `{ url }`.
   */
  config: any;
}

/**
 * A channel's `ask`: put the question to `person`. Return the answer, or `Defer` once the
 * question is delivered and the answer will come back later (a webhook, a chat reply)
 * through `resume`. Throw to fail the step. Sync or async.
 */
export type ChannelAskFn = (person: Person, request: AskRequest, ctx: CallContext) => Answer | Defer | Promise<Answer | Defer>;

/** What a `say:` step tells a person: nothing comes back. */
export interface SayRequest {
  /**
   * `<step>#<n>.<hook>.<person>`: the step, how many times it has run, the hook and who is
   * told; the same on every delivery attempt.
   */
  key: string;
  runId: string;
  step: string;
  /** Who is told: a name from the agent's `ask:` block, or `user`. */
  to: string;
  message: string;
  /** Data sent along with the message (`say: { lead: { message, metadata } }`). */
  metadata?: unknown;
  hook: SayHook;
}

export type ChannelSayFn = (person: Person, request: SayRequest, ctx: CallContext) => void | Promise<void>;

/**
 * A channel plugin: how questions reach the people declared with its `kind`. A plugin
 * package exports one of these (or a factory that returns one).
 */
export interface Channel {
  /**
   * The kind it serves: the key under a person's name in the `ask:` block (`slack`), an
   * identifier. `http` replaces the built-in channel; `pause` and `cli` cannot be
   * replaced.
   */
  readonly kind: string;
  /**
   * Check one person's config when the agent is sealed (`check()` or the first run),
   * once per person of this kind. Throw to reject it: the seal fails with `AgentError`
   * code `Config`, `ask.<name>.<kind>: <message>`. Must be synchronous: a returned
   * Promise is an error.
   */
  check?(person: Person): void;
  /** Put a question to one of its people. */
  ask: ChannelAskFn;
  /**
   * Tell one of its people what a `say:` step says. Optional: without it the message
   * reaches only the run's `said` event. Throwing fails the step.
   */
  say?: ChannelSayFn;
}

// ---------------------------------------------------------------- Agents

export interface AgentOptions {
  /** Checkpoint store URI: `memory`, `sqlite:///abs/path.db`, `sqlite://rel/path.db`, `sqlite::memory:`. Default: the file's `checkpoints` block. */
  checkpoints?: string;
  /**
   * Environment for `$env.X`. When given, only these variables are visible; default: the
   * process environment. `command` tools still get the process's `PATH` when this has none.
   */
  env?: Record<string, string>;
  /** How often `wait` polls the store (default 500 ms). */
  pollIntervalMs?: number;
  /** Register up front; the agent is then checked (sealed) immediately (D-20). */
  tools?: Record<string, ToolFn>;
  /** `run:` handlers (see `Agent.handler`). */
  handlers?: Record<string, HandlerFn>;
  /** Person handlers, by the name in the `ask:` block, or `user` (see `Agent.person`). */
  people?: Record<string, PersonFn>;
  /** The models behind `type: custom` gateways, by gateway name (see `Agent.llm`). */
  llms?: Record<string, LlmFn>;
  /** Channel plugins (see `Agent.channel`). */
  channels?: Channel[];
}

export interface RunOptions {
  /** Facts the app already knows, read as `$context.<key>` (a missing key reads as empty). */
  context?: Record<string, Json>;
  /** Aborting it cancels the run, which ends `stopped` (`meta.stoppedBy: "cancelled"`). */
  signal?: AbortSignal;
}

export interface ResumeOptions {
  /** Aborting it cancels the run, which ends `stopped` (`meta.stoppedBy: "cancelled"`). */
  signal?: AbortSignal;
  /** Resume a checkpoint written by a changed agent file when it is still compatible. */
  allowUpgrade?: boolean;
}

export interface WaitOptions {
  /** Give up after this many seconds (fractions allowed) and return the latest result. Default: no limit. */
  timeout?: number;
}

/** What the agent file needs from the app: the registration check fails without them. */
export interface Requirements {
  /** Tools declared `{}` (`Agent.tool`), in file order. */
  tools: string[];
  /** `run:` handlers (`Agent.handler`). */
  handlers: string[];
  /** People declared `{}`: the app delivers their questions (`Agent.person`). */
  people: string[];
  /** Gateways of `type: custom` (`Agent.llm`). */
  gateways: string[];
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
  /**
   * Everyone the agent may ask, in file order: the names in its `ask:` block, or `user`
   * when it has none. The names `person` may register.
   */
  readonly people: string[];
  /** Load warnings. */
  readonly warnings: Diagnostic[];
  /** Whether registration is closed. */
  readonly sealed: boolean;
  /** The agent's flow as a Mermaid flowchart (`flowchart TD …`): steps, cases and joins. */
  graph(): string;

  /**
   * Provide a tool the agent file declares `{}` (`tool` steps and the tool calls of
   * prompt steps). `options` describe it to the model when the file does not.
   */
  tool<Input = any, Output = unknown>(name: string, fn: ToolFn<Input, Output>, options?: ToolOptions): this;
  /** Provide a `run:` handler: its return value is the step's result. */
  handler<Input = any, Output = unknown>(name: string, fn: HandlerFn<Input, Output>): this;
  /**
   * Answer the questions put to `name` in code: a person in the agent's `ask:` block, or
   * `user` when it has none. Return an answer, or `Defer` to pause the run. A handler
   * wins over the person's channel. A person declared `{}` needs one (else
   * `RegistrationError.missingPeople`); without one, anyone else is asked through their
   * channel, or the run pauses until `resume` brings the answer. A handler for a name
   * the agent does not declare fails the check (`RegistrationError.unknownPeople`).
   */
  person(name: string, fn: PersonFn): this;
  /** Provide the model behind a `type: custom` gateway. */
  llm(gateway: string, fn: LlmFn): this;
  /**
   * Register a channel plugin: questions to the people declared with `ask.<name>.<kind>`
   * go through it, unless a `person(name, fn)` handler answers for them. Registering a
   * kind again replaces the earlier plugin; `http` replaces the built-in channel.
   */
  channel(plugin: Channel): this;
  /** Register a channel plugin from its kind and `ask` alone (no `check`). */
  channel(kind: string, ask: ChannelAskFn): this;

  /**
   * Seal the agent: throws `RegistrationError` listing everything missing and every
   * unknown person, or `AgentError` (`Config`) when a channel rejects a person's config.
   * Idempotent.
   */
  check(): void;

  /**
   * Run on `input` (`$input`, default `""`) to completion, pause, failure or stop. Pass
   * facts the app knows as `context` (`$context`).
   */
  run<Output = Json>(input?: string, options?: RunOptions): Promise<RunResult<Output>>;
  /** Run and stream the events; the last is `run_ended`. */
  stream(input?: string, options?: RunOptions): RunEventStream;
  /** Answer pending questions, by ask key, and continue a paused run. */
  resume<Output = Json>(runId: string, answers: Answers, options?: ResumeOptions): Promise<RunResult<Output>>;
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
   * Wait until the run reaches a terminal status (or `timeout` seconds pass) and return
   * its latest result. Runs started by this agent object are awaited directly, even
   * before their first checkpoint; others are polled from the store. Null when unknown.
   */
  wait(runId: string, options?: WaitOptions): Promise<RunResult | null>;
}

/**
 * Load an agent file (`*.agent.yaml`, or a folder's `agent.yaml`). Rejects with
 * `LoadError` when the file is invalid. With `tools`, `handlers`, `people`, `llms` or
 * `channels` in the options, registers them and checks immediately (rejecting with
 * `RegistrationError`).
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
  /** Details by code: `key` (InvalidAnswer), `runId` (UnknownRun, NotPaused, WrongAgent), `status` (NotPaused), `agent` (WrongAgent). */
  readonly details: Record<string, unknown>;
  constructor(code: AgentErrorCode, message: string, details?: Record<string, unknown>);
}

/** The agent file failed to load. */
export declare class LoadError extends AgentError {
  readonly origin: string | null;
  readonly diagnostics: Diagnostic[];
  constructor(message: string, origin: string | null, diagnostics: Diagnostic[]);
}

/**
 * What the agent needs that the app does not provide: callbacks, handlers for people
 * declared `{}`, channels for its people, or handlers for people it does not declare.
 */
export declare class RegistrationError extends AgentError {
  readonly agent: string;
  /** Tools declared `{}` with no implementation (`Agent.tool`). */
  readonly missingTools: string[];
  /** `run:` handlers with no implementation (`Agent.handler`). */
  readonly missingHandlers: string[];
  /** `type: custom` gateways with no implementation (`Agent.llm`). */
  readonly missingGateways: string[];
  /** People declared `{}` with no handler (`Agent.person`). */
  readonly missingPeople: string[];
  /**
   * People whose channel kind (`slack`, ...) nothing serves, as `"name (kind)"`, unless
   * a person handler answers for them. `http` is built in; other kinds need a channel
   * plugin (`Agent.channel`).
   */
  readonly missingChannels: string[];
  /** Person handlers for names that are neither `user` nor in the `ask:` block (most likely a typo). */
  readonly unknownPeople: string[];
  constructor(message: string, fields: RegistrationErrorFields);
}

export interface RegistrationErrorFields {
  agent: string;
  missingTools?: string[];
  missingHandlers?: string[];
  missingGateways?: string[];
  missingPeople?: string[];
  missingChannels?: string[];
  unknownPeople?: string[];
}

// ---------------------------------------------------------------- Testing

/** Outcome of one conformance test (a `*.test.yaml` file or an invalid fixture). */
export interface TestReport {
  name: string;
  file: string;
  outcome: "passed" | "failed" | "skipped";
  /** Why it failed (empty when it passed). */
  failures: string[];
  durationMs: number;
}

/**
 * Run Agenz test files (`*.test.yaml`, format: docs/design/06-test-format.md) and
 * invalid fixtures (agent files starting with `# expect:` lines) found under `paths`, at
 * most `jobs` at a time (default: the number of CPUs).
 */
export declare function runTests(paths: string[], jobs?: number): Promise<TestReport[]>;

// Only the declarations marked `export` are public.
export {};
