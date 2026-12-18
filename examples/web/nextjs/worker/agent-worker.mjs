// The Agenz worker process. lib/agent-worker.ts starts it with `child_process.fork`;
// it owns the agent and the app's callbacks and serves the Next server over IPC.
//
// Parent -> worker:  { id, op, args }
//   op: ping | run | resume | get | wait | stream | cancel
// Worker -> parent:  { id, type: "ack" }                      the request arrived
//                    { id, type: "event", event }             stream only, in order
//                    { id, type: "result", value, pid }       the reply (last message)
//                    { id, type: "error", error, pid }        error: { code, message, details }

import { errorToJson, openAgent } from "./host.mjs";

if (typeof process.send !== "function") {
  console.error("agent-worker.mjs: start me with child_process.fork (no IPC channel)");
  process.exit(1);
}

// The parent is gone (exited, crashed or was killed): so are we.
process.on("disconnect", () => process.exit(0));

const ready = openAgent();
ready.catch((e) => {
  console.error("agent-worker: cannot open the agent:", e);
  process.exit(1);
});

/** In-flight streams by request id, for `cancel`. */
const streams = new Map();

function send(message) {
  try {
    process.send(message);
  } catch {
    // The channel closed; the "disconnect" handler ends the process.
  }
}

/** The customer's message is the run's text; the order id is a fact the app knows. */
const asRun = ({ order_id, message }) => [message, { context: { order_id } }];

const ops = {
  ping: async (a) => ({ pid: process.pid, agent: a.name }),
  run: (a, { input }) => a.run(...asRun(input)),
  resume: (a, { runId, answers }) => a.resume(runId, answers),
  get: (a, { runId }) => a.get(runId),
  wait: (a, { runId, timeoutMs }) => a.wait(runId, timeoutMs == null ? {} : { timeout: timeoutMs / 1000 }),
  async stream(a, { input }, id) {
    const events = a.stream(...asRun(input));
    streams.set(id, events);
    try {
      for await (const event of events) send({ id, type: "event", event });
      return await events.result();
    } finally {
      streams.delete(id);
    }
  },
  async cancel(_a, { streamId }) {
    const s = streams.get(streamId);
    s?.cancel();
    return { cancelled: Boolean(s) };
  },
};

process.on("message", async (message) => {
  const { id, op, args = {} } = message ?? {};
  if (typeof id !== "number") return;
  send({ id, type: "ack" });
  try {
    const fn = ops[op];
    if (!fn) throw new Error(`unknown op ${String(op)}`);
    const value = await fn(await ready, args, id);
    send({ id, type: "result", value: value ?? null, pid: process.pid });
  } catch (e) {
    send({ id, type: "error", error: errorToJson(e), pid: process.pid });
  }
});
