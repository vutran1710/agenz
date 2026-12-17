// The Next server's handle on the Agenz worker process (worker/agent-worker.mjs).
//
// One worker per Next server process. Its state lives on `globalThis`, because Next may
// evaluate this module more than once: on every hot reload in `next dev`, and once per
// route bundle in a build. The worker is started on first use, started again on the
// next request after it dies, and killed when this process exits (it also exits by
// itself when its IPC channel closes).
//
// A request the worker never acknowledged (it died first) is sent again to the new
// worker; nothing ran yet, so that is safe for every op. A request it acknowledged fails
// with code `WorkerDied`.

import { fork, type ChildProcess } from "node:child_process";
import path from "node:path";

import type { RunEvent, RunResult } from "agenz";

/** An error from the worker, with the AgentError `code` it carried across IPC. */
export class WorkerError extends Error {
  readonly code: string;
  readonly details: Record<string, unknown>;

  constructor(code: string, message: string, details: Record<string, unknown> = {}) {
    super(message);
    this.name = "WorkerError";
    this.code = code;
    this.details = details;
  }
}

type Op = "ping" | "run" | "resume" | "get" | "wait" | "stream" | "cancel";

interface Request {
  op: Op;
  args: Record<string, unknown>;
  child: ChildProcess | null;
  accepted: boolean;
  sends: number;
  resolve: (reply: { value: unknown; workerPid: number }) => void;
  reject: (e: WorkerError) => void;
  onEvent?: (event: RunEvent) => void;
}

type WorkerMessage =
  | { id: number; type: "ack" }
  | { id: number; type: "event"; event: RunEvent }
  | { id: number; type: "result"; value: unknown; pid: number }
  | { id: number; type: "error"; error: { code: string; message: string; details?: Record<string, unknown> }; pid: number };

interface State {
  child: ChildProcess | null;
  requests: Map<number, Request>;
  nextId: number;
  /** Every worker pid started by this process, oldest first. */
  started: number[];
  exitHook: boolean;
}

const KEY = Symbol.for("agenz.nextjs.agentWorker");
const holder = globalThis as typeof globalThis & { [KEY]?: State };
const MAX_SENDS = 3;

function state(): State {
  return (holder[KEY] ??= { child: null, requests: new Map(), nextId: 1, started: [], exitHook: false });
}

/** A plain Node script, run as is: never bundled (hence `turbopackIgnore`). */
function workerScript(): string {
  return path.resolve(
    /* turbopackIgnore: true */ process.env.AGENZ_WORKER_SCRIPT ?? path.join(process.cwd(), "worker", "agent-worker.mjs"),
  );
}

function alive(child: ChildProcess | null): boolean {
  return child !== null && child.connected && child.exitCode === null && child.signalCode === null;
}

function onMessage(s: State, m: WorkerMessage): void {
  const r = s.requests.get(m.id);
  if (!r) return;
  switch (m.type) {
    case "ack":
      r.accepted = true;
      return;
    case "event":
      r.onEvent?.(m.event);
      return;
    case "result":
      s.requests.delete(m.id);
      r.resolve({ value: m.value, workerPid: m.pid });
      return;
    case "error":
      s.requests.delete(m.id);
      r.reject(new WorkerError(m.error.code, m.error.message, { ...m.error.details, workerPid: m.pid }));
  }
}

function onExit(s: State, child: ChildProcess, why: string): void {
  if (s.child === child) s.child = null;
  for (const [id, r] of s.requests) {
    if (r.child !== child) continue;
    if (!r.accepted && r.sends < MAX_SENDS) {
      dispatch(s, id, r);
    } else {
      s.requests.delete(id);
      r.reject(new WorkerError("WorkerDied", `the agent worker (pid ${child.pid}) ${why} while handling ${r.op}`));
    }
  }
}

function start(s: State): ChildProcess {
  const child = fork(/* turbopackIgnore: true */ workerScript(), [], {
    cwd: process.cwd(),
    env: process.env,
    execArgv: [], // not the server's flags (--inspect and the like)
    stdio: ["ignore", "inherit", "inherit", "ipc"],
  });
  s.child = child;
  if (child.pid !== undefined) s.started.push(child.pid);
  let gone = false;
  const exited = (why: string) => {
    if (gone) return;
    gone = true;
    onExit(s, child, why);
  };
  child.on("message", (m) => onMessage(s, m as WorkerMessage));
  child.on("exit", (code, signal) => exited(signal ? `was killed by ${signal}` : `exited with code ${code}`));
  child.on("error", (e) => {
    if (!alive(child)) exited(`failed (${e.message})`);
  });
  // The worker never keeps this process alive on its own.
  child.unref();
  (child as unknown as { channel?: { unref(): void } }).channel?.unref();
  if (!s.exitHook) {
    s.exitHook = true;
    process.once("exit", () => {
      const current = state().child;
      if (current && alive(current)) current.kill("SIGTERM");
    });
  }
  return child;
}

function dispatch(s: State, id: number, r: Request): void {
  const child = s.child && alive(s.child) ? s.child : start(s);
  r.child = child;
  r.accepted = false;
  r.sends += 1;
  // A send fails only when the channel is broken: make sure that worker is gone, and its
  // exit sends this request again to a new one.
  try {
    child.send({ id, op: r.op, args: r.args }, (err) => {
      if (err) child.kill("SIGKILL");
    });
  } catch {
    child.kill("SIGKILL");
  }
}

function request(op: Op, args: Record<string, unknown>, onEvent?: (e: RunEvent) => void) {
  const s = state();
  const id = s.nextId++;
  const reply = new Promise<{ value: unknown; workerPid: number }>((resolve, reject) => {
    const r: Request = { op, args, child: null, accepted: false, sends: 0, resolve, reject, onEvent };
    s.requests.set(id, r);
    dispatch(s, id, r);
  });
  return { id, reply };
}

/** What the worker answered, and the pid of the worker that answered it. */
export interface Reply<T> {
  value: T;
  workerPid: number;
}

/** Send one request/response op to the worker. Rejects with `WorkerError`. */
export async function call<T>(op: Exclude<Op, "stream">, args: Record<string, unknown> = {}): Promise<Reply<T>> {
  const { value, workerPid } = await request(op, args).reply;
  return { value: value as T, workerPid };
}

/** A run streamed by the worker: its events in order, then the end of the iteration. */
export interface StreamedRun extends AsyncIterable<RunEvent> {
  /** The worker the stream was sent to. */
  readonly workerPid: number | undefined;
  /** The final result, once the stream is over. */
  readonly result: Promise<RunResult>;
  /** Cancel the run (it ends `stopped`). */
  cancel(): void;
}

/** Start a run in the worker and stream its events. */
export function streamRun(input: Record<string, unknown>): StreamedRun {
  const queue: RunEvent[] = [];
  let wake: (() => void) | null = null;
  let finished = false;
  let failure: unknown = null;
  const notify = () => {
    wake?.();
    wake = null;
  };
  const { id, reply } = request("stream", { input }, (event) => {
    queue.push(event);
    notify();
  });
  const result = reply.then(
    ({ value }) => value as RunResult,
    (e) => {
      failure = e;
      throw e;
    },
  );
  result.catch(() => undefined).finally(() => {
    finished = true;
    notify();
  });
  const child = state().requests.get(id)?.child ?? null;
  return {
    workerPid: child?.pid,
    result,
    cancel() {
      if (!finished) void call("cancel", { streamId: id }).catch(() => undefined);
    },
    async *[Symbol.asyncIterator]() {
      for (;;) {
        if (queue.length > 0) {
          yield queue.shift()!;
          continue;
        }
        if (finished) {
          if (failure) throw failure;
          return;
        }
        await new Promise<void>((r) => (wake = r));
      }
    },
  };
}

/** Pids of the worker processes this server started, oldest first. */
export function startedWorkers(): number[] {
  return [...state().started];
}
