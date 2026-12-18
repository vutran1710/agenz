// Layer 4: the public `Agent` (registration, sealing, runs, streams) and `agent()`.

import * as path from "node:path";
import { fileURLToPath } from "node:url";

import type * as Api from "../index.js";
import { toDiagnostics, toEvent, toPerson, toRunResult } from "./convert.js";
import { AgentError, sync, toJson, wait } from "./errors.js";
import { CallbackTable, deepFreeze } from "./host.js";
import { native, type NativeAgent, type NativeCancelToken, type NativeRunStream } from "./native.js";

/**
 * A native cancellation token for one run, cancelled when `signal` aborts (at once if
 * it already has). Call `unlink` once the run is over.
 */
function linkedToken(signal: AbortSignal | undefined): { token: NativeCancelToken; unlink: () => void } {
  const token = new native.CancelToken();
  if (!signal) return { token, unlink: () => {} };
  if (signal.aborted) {
    token.cancel();
    return { token, unlink: () => {} };
  }
  const onAbort = () => token.cancel();
  signal.addEventListener("abort", onAbort, { once: true });
  return { token, unlink: () => signal.removeEventListener("abort", onAbort) };
}

function result<O extends object>(json: string): Api.RunResult<O> {
  return toRunResult(JSON.parse(json)) as Api.RunResult<O>;
}

function maybeResult(json: string | null): Api.RunResult | null {
  return json === null ? null : result(json);
}

/** The events of one run, as an async iterator over the native stream. */
class EventStream implements Api.RunEventStream {
  readonly runId: string;
  private readonly events: AsyncGenerator<Api.RunEvent, void, undefined>;
  private final: Api.RunResult | undefined;

  /** `unlink` detaches the run's AbortSignal once the stream is over. */
  constructor(
    private readonly stream: NativeRunStream,
    unlink: () => void,
  ) {
    this.runId = stream.runId;
    this.events = this.pump(unlink);
  }

  private async *pump(unlink: () => void): AsyncGenerator<Api.RunEvent, void, undefined> {
    let ended = false;
    try {
      for (;;) {
        const raw = await wait(() => this.stream.next());
        if (raw === null) break;
        const ev = toEvent(JSON.parse(raw));
        if (ev.type === "run_ended") {
          ended = true;
          this.final = ev.result;
        }
        yield ev;
      }
      if (!ended) {
        // No `run_ended`: the run could not start (e.g. an unknown run id); throw why.
        this.final = result(await wait(() => this.stream.result()));
        ended = true;
      }
    } finally {
      unlink();
      if (!ended) {
        // The consumer stopped early (break, return or throw): stop the run and let it
        // wind down before the loop exits.
        this.stream.cancel();
        await this.stream.result().catch(() => undefined);
      }
    }
  }

  next(): Promise<IteratorResult<Api.RunEvent>> {
    return this.events.next();
  }

  return(value?: unknown): Promise<IteratorResult<Api.RunEvent>> {
    return this.events.return(value as undefined);
  }

  throw(e?: unknown): Promise<IteratorResult<Api.RunEvent>> {
    return this.events.throw(e);
  }

  [Symbol.asyncIterator](): this {
    return this;
  }

  cancel(): void {
    this.stream.cancel();
  }

  async result(): Promise<Api.RunResult> {
    for (;;) {
      const r = await this.events.next();
      if (r.done) break;
    }
    if (!this.final) throw new AgentError("Internal", `run ${this.runId} ended without a result`);
    return this.final;
  }
}

function checkName(what: string, name: unknown, fn: unknown): asserts name is string {
  if (typeof name !== "string" || name.length === 0) throw new TypeError(`${what} name must be a non-empty string`);
  if (typeof fn !== "function") throw new TypeError(`${what} \`${name}\` must be a function`);
}

/** A channel kind: the key under a person's name in `humans:`. */
const KIND = /^[A-Za-z_][A-Za-z0-9_]*$/;

/** What `channel(plugin)` or `channel(kind, ask)` registers, checked. */
function toChannel(plugin: unknown, ask: unknown): Api.Channel {
  if (typeof plugin === "string") {
    if (typeof ask !== "function") throw new TypeError(`channel \`${plugin}\`: channel(kind, ask) needs an ask function`);
    plugin = { kind: plugin, ask };
  } else if (ask !== undefined) {
    throw new TypeError("channel(plugin) takes the plugin alone; channel(kind, ask) takes the kind first");
  }
  if (typeof plugin !== "object" || plugin === null) {
    throw new TypeError("a channel is a plugin object { kind, ask, check? }, or channel(kind, ask)");
  }
  const p = plugin as Partial<Api.Channel>;
  if (typeof p.kind !== "string" || !KIND.test(p.kind)) {
    throw new TypeError(`a channel kind must be an identifier (letters, digits and _), not ${String(p.kind)}`);
  }
  if (typeof p.ask !== "function") throw new TypeError(`channel \`${p.kind}\`: ask must be a function`);
  if (p.check !== undefined && typeof p.check !== "function") {
    throw new TypeError(`channel \`${p.kind}\`: check must be a function`);
  }
  return p as Api.Channel;
}

class AgentImpl implements Api.Agent {
  readonly name: string;
  readonly path: string;
  readonly version?: string;
  readonly description?: string;
  readonly requirements: Api.Requirements;
  readonly warnings: Api.Diagnostic[];
  private readonly table = new CallbackTable();
  private readonly native: NativeAgent;

  constructor(file: string, options: Api.AgentOptions) {
    const { checkpoints, env, pollIntervalMs } = options;
    const config = toJson({ checkpoints, env, pollIntervalMs }, "options");
    this.path = file;
    this.native = sync(() => new native.NativeAgent(file, config, this.table.dispatch));
    const info = JSON.parse(this.native.info());
    this.name = info.name;
    if (info.version != null) this.version = info.version;
    if (info.description != null) this.description = info.description;
    this.requirements = info.requirements;
    this.warnings = toDiagnostics(info.warnings);
  }

  get sealed(): boolean {
    return this.native.sealed;
  }

  /** Throws `Sealed` once registration is closed. */
  private open(what: string): void {
    if (this.native.sealed) {
      throw new AgentError(
        "Sealed",
        `agent \`${this.name}\` is sealed: register ${what}s before check() and the first run, stream or resume`,
      );
    }
  }

  private register<F>(table: Map<string, F>, what: string, name: string, fn: F): this {
    checkName(what, name, fn);
    this.open(what);
    table.set(name, fn);
    return this;
  }

  tool<Input = any, Output = unknown>(name: string, fn: Api.ToolFn<Input, Output>): this {
    return this.register(this.table.tools, "tool", name, fn as Api.ToolFn);
  }

  step(name: string, fn: Api.StepFn): this {
    return this.register(this.table.handlers, "handler", name, fn);
  }

  ask(name: string, fn: Api.AskFn): this {
    return this.register(this.table.humans, "ask handler", name, fn);
  }

  llm(name: string, fn: Api.LlmFn): this {
    return this.register(this.table.llms, "custom adapter", name, fn);
  }

  channel(plugin: Api.Channel | string, ask?: Api.ChannelAskFn): this {
    const p = toChannel(plugin, ask);
    this.open("channel");
    this.table.channels.set(p.kind, p);
    return this;
  }

  check(): void {
    if (this.native.sealed) return;
    // Plugins' checks run here, in JavaScript; the core reports what they reject.
    const registry = this.table.registry(() => this.people());
    sync(() => this.native.seal(registry));
  }

  /** The people declared with a channel, as plugins see them. */
  private people(): Api.Person[] {
    return (JSON.parse(this.native.people()) as Record<string, unknown>[]).map((w) => deepFreeze(toPerson(w)));
  }

  async run<Output extends object = Record<string, unknown>>(
    input?: Record<string, unknown>,
    options: Api.RunOptions = {},
  ): Promise<Api.RunResult<Output>> {
    this.check();
    const json = toJson(input ?? {}, "input");
    const { token, unlink } = linkedToken(options.signal);
    try {
      return result<Output>(await wait(() => this.native.run(json, token)));
    } finally {
      unlink();
    }
  }

  stream(input?: Record<string, unknown>, options: Api.RunOptions = {}): Api.RunEventStream {
    this.check();
    const json = toJson(input ?? {}, "input");
    return this.events(options.signal, (token) => this.native.stream(json, token));
  }

  async resume<Output extends object = Record<string, unknown>>(
    runId: string,
    answers: Api.Answers,
    options: Api.ResumeOptions = {},
  ): Promise<Api.RunResult<Output>> {
    this.check();
    const json = toJson(answers ?? {}, "answers");
    const { token, unlink } = linkedToken(options.signal);
    try {
      return result<Output>(await wait(() => this.native.resume(runId, json, token, Boolean(options.allowUpgrade))));
    } finally {
      unlink();
    }
  }

  streamResume(runId: string, answers: Api.Answers, options: Api.ResumeOptions = {}): Api.RunEventStream {
    this.check();
    const json = toJson(answers ?? {}, "answers");
    const upgrade = Boolean(options.allowUpgrade);
    return this.events(options.signal, (token) => this.native.streamResume(runId, json, token, upgrade));
  }

  /** Open a native stream with a token linked to `signal`. */
  private events(signal: AbortSignal | undefined, open: (token: NativeCancelToken) => NativeRunStream): EventStream {
    const { token, unlink } = linkedToken(signal);
    try {
      return new EventStream(sync(() => open(token)), unlink);
    } catch (e) {
      unlink();
      throw e;
    }
  }

  async cancel(runId: string): Promise<Api.RunResult | null> {
    return maybeResult(await wait(() => this.native.cancel(runId)));
  }

  async get(runId: string): Promise<Api.RunResult | null> {
    return maybeResult(await wait(() => this.native.get(runId)));
  }

  async wait(runId: string, options: Api.WaitOptions = {}): Promise<Api.RunResult | null> {
    const timeoutMs = options.timeoutMs ?? Number.POSITIVE_INFINITY;
    return maybeResult(await wait(() => this.native.wait(runId, timeoutMs)));
  }
}

export async function agent(file: string | URL, options: Api.AgentOptions = {}): Promise<Api.Agent> {
  const p = typeof file === "string" ? path.resolve(file) : fileURLToPath(file);
  const a = new AgentImpl(p, options);
  const { tools, handlers, humans, llms, channels } = options;
  if (channels !== undefined && !Array.isArray(channels)) throw new TypeError("`channels` must be a list of channel plugins");
  for (const [name, fn] of Object.entries(tools ?? {})) a.tool(name, fn);
  for (const [name, fn] of Object.entries(handlers ?? {})) a.step(name, fn);
  for (const [name, fn] of Object.entries(humans ?? {})) a.ask(name, fn);
  for (const [name, fn] of Object.entries(llms ?? {})) a.llm(name, fn);
  for (const plugin of channels ?? []) a.channel(plugin);
  // D-20: registering up front checks immediately.
  if (tools || handlers || humans || llms || channels) a.check();
  return a;
}

export function agentSwarm(..._args: unknown[]): never {
  sync(() => native.agentSwarm());
  throw new AgentError("NotImplemented", "agent_swarm is not implemented in v1");
}
