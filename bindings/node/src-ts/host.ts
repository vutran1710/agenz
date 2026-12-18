// Layer 3: the host callback table of one agent, and the dispatcher the core calls it
// through (see src/bridge.rs for the protocol).
//
// Each call gets its own AbortController; the core sends `abort` for a call it cancels
// (step timeout, run cancellation, a failing sibling branch) and the controller aborts
// the call's `ctx.signal`. Callback results and throws travel back as a JSON envelope;
// the dispatcher never throws and never leaves a call unanswered.

import type * as Api from "../index.js";
import { fromChatResponse, toAskRequest, toChatRequest, toPerson, toSayRequest, toStateView } from "./convert.js";
import { errorMessage } from "./errors.js";
import { native } from "./native.js";

class DeferSentinel {
  toString(): string {
    return "Defer";
  }
}

/**
 * The `Defer` sentinel: a frozen object compared by identity. (Not a symbol: TypeScript
 * widens a `unique symbol` returned from an async handler to `symbol`.) The global
 * registry keeps it identical across copies of the package.
 */
const registry = globalThis as { [key: symbol]: unknown };
const DEFER_KEY = Symbol.for("agenz.Defer");
export const Defer = (registry[DEFER_KEY] ??= Object.freeze(new DeferSentinel())) as Api.Defer;

/**
 * `handler`: a `run:` handler; the payload is `{ input, state }`.
 * `person`: a question to the person named by the call's `name`; the payload is the request.
 * `channel`: a question through the plugin serving the channel kind `name`; the payload
 * is `{ person, request }`.
 * `channel_say`: a `say:` message through that plugin's optional `say`; same payload.
 */
type Kind = "tool" | "handler" | "person" | "llm" | "channel" | "channel_say";

interface WireContext {
  runId: string;
  step: string;
  branch: number | null;
  attempt: number;
  deadlineMs: number | null;
  traceparent: string | null;
}

interface CallMessage {
  op: "call";
  id: number;
  kind: Kind;
  name: string;
  payload: any;
  ctx: WireContext;
}

interface AbortMessage {
  op: "abort";
  id: number;
}

function makeContext(w: WireContext, signal: AbortSignal): Api.CallContext {
  const ctx: Api.CallContext = { runId: w.runId, step: w.step, attempt: w.attempt, signal };
  if (w.branch != null) ctx.branch = w.branch;
  if (w.deadlineMs != null) ctx.deadlineMs = w.deadlineMs;
  if (w.traceparent != null) ctx.traceparent = w.traceparent;
  return Object.freeze(ctx);
}

export function deepFreeze<T>(v: T): T {
  if (v && typeof v === "object" && !Object.isFrozen(v)) {
    Object.freeze(v);
    for (const x of Object.values(v)) deepFreeze(x);
  }
  return v;
}

function ok(value: unknown): string {
  if (value === Defer) throw new TypeError("only person handlers and channels may return Defer");
  try {
    return JSON.stringify({ ok: true, value: value === undefined ? null : value });
  } catch (e) {
    throw new TypeError(`the result is not JSON-serializable: ${errorMessage(e)}`);
  }
}

const DEFERRED = JSON.stringify({ ok: true, defer: true });

function failure(e: unknown): string {
  const out: { ok: false; error: string; status?: number; retryAfterMs?: number } = { ok: false, error: errorMessage(e) };
  if (e && typeof e === "object") {
    const o = e as { status?: unknown; statusCode?: unknown; retryAfterMs?: unknown };
    const status = typeof o.status === "number" ? o.status : typeof o.statusCode === "number" ? o.statusCode : undefined;
    if (status !== undefined && Number.isInteger(status) && status > 0) out.status = status;
    if (typeof o.retryAfterMs === "number" && o.retryAfterMs >= 0) out.retryAfterMs = Math.round(o.retryAfterMs);
  }
  return JSON.stringify(out);
}

function cancelledReason(): Error {
  return new DOMException("cancelled by Agenz (step timeout, run cancellation or a failing branch)", "AbortError");
}

/** Whether `v` looks like a Promise (or any thenable). */
function isThenable(v: unknown): v is PromiseLike<unknown> {
  return (typeof v === "object" || typeof v === "function") && v !== null && typeof (v as { then?: unknown }).then === "function";
}

/**
 * Run `plugin.check` on `person`: undefined when it accepts the person, else the message
 * to fail the seal with (the core prefixes it with `ask.<name>.<kind>: `).
 */
function runCheck(kind: string, plugin: Api.Channel, person: Api.Person): string | undefined {
  if (plugin.check === undefined) return undefined;
  let result: unknown;
  try {
    result = plugin.check(person);
  } catch (e) {
    return errorMessage(e);
  }
  if (isThenable(result)) {
    // Nobody awaits it: keep a rejection from going unhandled.
    Promise.resolve(result).catch(() => undefined);
    return `the check of channel \`${kind}\` returned a Promise: check must be synchronous`;
  }
  return undefined;
}

/** A registered tool and what the app says about it. */
export interface ToolEntry {
  fn: Api.ToolFn;
  options: Api.ToolOptions;
}

/** The callbacks registered on one agent. */
export class CallbackTable {
  readonly tools = new Map<string, ToolEntry>();
  readonly handlers = new Map<string, Api.HandlerFn>();
  /** Person handlers, by the name of the person they answer for (an `ask:` name, or `user`). */
  readonly people = new Map<string, Api.PersonFn>();
  /** The models behind custom gateways, by gateway name. */
  readonly llms = new Map<string, Api.LlmFn>();
  /** Channel plugins, by the kind they serve. */
  readonly channels = new Map<string, Api.Channel>();
  private readonly inflight = new Map<number, AbortController>();

  /**
   * The registered names, for `NativeAgent.seal`, with each channel plugin's `check`
   * verdicts on the people of its kind (`people` lists everyone with a channel).
   */
  registry(people: () => Api.Person[]): string {
    const everyone = this.channels.size > 0 ? people() : [];
    const channels = [...this.channels].map(([kind, plugin]) => {
      const rejected: Record<string, string> = {};
      for (const person of everyone) {
        if (person.channel !== kind) continue;
        const message = runCheck(kind, plugin, person);
        if (message !== undefined) rejected[person.name] = message;
      }
      return { kind, rejected };
    });
    const tools = [...this.tools].map(([name, { options }]) => ({
      name,
      description: options.description,
      inputSchema: options.inputSchema,
    }));
    return JSON.stringify({
      tools,
      handlers: [...this.handlers.keys()],
      people: [...this.people.keys()],
      gateways: [...this.llms.keys()],
      channels,
    });
  }

  /** Given to the addon; runs on the JavaScript thread. Never throws. */
  readonly dispatch = (message: string): void => {
    let m: CallMessage | AbortMessage;
    try {
      m = JSON.parse(message) as CallMessage | AbortMessage;
    } catch {
      return;
    }
    if (m.op === "abort") {
      this.inflight.get(m.id)?.abort(cancelledReason());
      return;
    }
    const call = m;
    const controller = new AbortController();
    this.inflight.set(call.id, controller);
    void this.invoke(call, controller.signal).then((envelope) => {
      this.inflight.delete(call.id);
      try {
        native.completeCall(call.id, envelope);
      } catch {
        // The addon is unloading; nobody waits for the answer.
      }
    });
  };

  private async invoke(m: CallMessage, signal: AbortSignal): Promise<string> {
    try {
      const ctx = makeContext(m.ctx, signal);
      switch (m.kind) {
        case "tool": {
          const { fn } = this.lookup(this.tools, "tool", m.name);
          return ok(await fn(m.payload, ctx));
        }
        case "handler": {
          const fn = this.lookup(this.handlers, "handler", m.name);
          const state = deepFreeze(toStateView(m.payload?.state));
          return ok(await fn(m.payload?.input ?? {}, state, ctx));
        }
        case "person": {
          const fn = this.lookup(this.people, "person handler", m.name);
          const answer = await fn(toAskRequest(m.payload), ctx);
          if (answer === Defer) return DEFERRED;
          if (answer === undefined) {
            throw new TypeError(`person handler \`${m.name}\` returned undefined: return an answer or Defer`);
          }
          return ok(answer);
        }
        case "llm": {
          const fn = this.lookup(this.llms, "custom gateway", m.name);
          return ok(fromChatResponse(await fn(toChatRequest(m.payload), ctx)));
        }
        case "channel": {
          const plugin = this.lookup(this.channels, "channel", m.name);
          // A method call: a plugin may be a class instance.
          const person = deepFreeze(toPerson(m.payload.person));
          const answer = await plugin.ask(person, toAskRequest(m.payload.request), ctx);
          if (answer === Defer) return DEFERRED;
          if (answer === undefined) {
            throw new TypeError(`channel \`${m.name}\` returned undefined: return an answer or Defer`);
          }
          return ok(answer);
        }
        case "channel_say": {
          const plugin = this.lookup(this.channels, "channel", m.name);
          if (typeof plugin.say === "function") {
            const person = deepFreeze(toPerson(m.payload.person));
            await plugin.say(person, toSayRequest(m.payload.request), ctx);
          }
          return ok(null);
        }
        default:
          throw new TypeError(`unknown callback kind \`${String((m as { kind: unknown }).kind)}\``);
      }
    } catch (e) {
      return failure(e);
    }
  }

  private lookup<F>(table: Map<string, F>, what: string, name: string): F {
    const fn = table.get(name);
    if (!fn) throw new Error(`${what} \`${name}\` is not registered`);
    return fn;
  }
}
