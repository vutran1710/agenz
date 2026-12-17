// The host side of refund-desk.agenz.yaml: its tools and its `custom` model, and how
// to open the agent on the shared sqlite store. Used by the worker process
// (agent-worker.mjs) and by scripts/resume-run.mjs, which resumes runs from yet another
// process. Plain Node ESM, not bundled by Next.

import { appendFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { agent, AgentError } from "agenz";

export const AGENT_FILE = path.resolve(
  process.env.AGENZ_AGENT_FILE ?? fileURLToPath(new URL("../../agents/refund-desk.agenz.yaml", import.meta.url)),
);

/** The sqlite file every process shares (`AGENZ_RUNS_DB`, default `./runs.db`). */
export function dbPath() {
  return path.resolve(process.env.AGENZ_RUNS_DB ?? "runs.db");
}

/** One JSON line per refund issued, next to the db, so tests can count side effects. */
export function ledgerPath(db = dbPath()) {
  return `${db}-refunds.jsonl`;
}

const ORDERS = {
  "A-1": { status: "paid", amount: 40 },
  "A-2": { status: "shipped", amount: 99 },
  "A-3": { status: "paid", amount: 15.5 },
};

/** The `demo_model` reply: deterministic, built from the prompt the `draft` step renders. */
function demoModel(request) {
  const prompt = request.messages
    .flatMap((m) => m.parts)
    .filter((p) => p.type === "text")
    .map((p) => p.text)
    .join("\n");
  const m = /Order (\S+) is (\S+) \(([\d.]+) USD\)/.exec(prompt);
  if (!m) return "Thank you for your message. We will look into it.";
  const [, orderId, status, amount] = m;
  return `Thank you for writing about order ${orderId} (${status}, ${amount} USD). We are looking into it.`;
}

/** Register the callbacks refund-desk needs; `issue_refund` appends to `ledger`. */
export function registerHost(a, ledger) {
  a.tool("lookup_order", ({ order_id }) => {
    const order = ORDERS[order_id];
    if (!order) throw new Error(`unknown order ${order_id}`);
    return order;
  });
  a.tool("issue_refund", ({ order_id, amount }, ctx) => {
    const refund_id = `RF-${ctx.runId.slice(-12)}`;
    const line = { refund_id, order_id, amount, run_id: ctx.runId, pid: process.pid, at: new Date().toISOString() };
    appendFileSync(ledger, `${JSON.stringify(line)}\n`);
    return { refund_id };
  });
  a.llm("demo_model", (request) => demoModel(request));
  return a;
}

/** Open refund-desk on the shared store with its callbacks registered, and seal it. */
export async function openAgent(db = dbPath()) {
  const a = await agent(AGENT_FILE, { checkpoints: `sqlite://${db}`, pollIntervalMs: 100 });
  registerHost(a, ledgerPath(db));
  a.check();
  return a;
}

/**
 * A plain object for an error, keeping its AgentError `code`. When two processes resume
 * the same paused run, `resume` claims the checkpoint with a compare-and-set before any
 * step runs; the loser rejects with code `NotPaused` and executes nothing.
 */
export function errorToJson(e) {
  if (e instanceof AgentError) {
    return { name: e.name, code: e.code, message: e.message, details: e.details ?? {} };
  }
  const message = e instanceof Error ? e.message : String(e);
  return { name: e instanceof Error ? e.name : "Error", code: "Internal", message, details: {} };
}
