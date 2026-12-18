// Smoke-test the `agenz` package as installed, outside the repo's test suite.
// The release workflow runs it on every platform: against the freshly built addon,
// then against the packed tarballs installed into an empty project.
//
//   node scripts/release/smoke_node.mjs path/to/refund-desk.agent.yaml [package]
//
// `package` defaults to `agenz`, resolved from the current directory; pass a
// path (e.g. bindings/node) to load a package folder. Two agent instances on one sqlite
// store stand in for two processes: one runs to the approval ask, the other resumes; a
// duplicate resume is refused; the refund runs once.

import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";

const [agentFile, spec = "agenz"] = process.argv.slice(2);
if (!agentFile) {
  console.error("usage: node smoke_node.mjs <agent.yaml> [package]");
  process.exit(2);
}
const require = createRequire(path.join(process.cwd(), "noop.js"));
const target = existsSync(spec) ? path.resolve(spec) : spec;
const pkg = require(target);
const { agent, AgentError } = pkg;

const tmp = mkdtempSync(path.join(os.tmpdir(), "agenz-smoke-"));
const db = path.join(tmp, "runs.db");
const refunds = [];

async function build() {
  const a = await agent(path.resolve(agentFile), { checkpoints: `sqlite://${db}` });
  a.tool("lookup_order", () => ({ status: "paid", amount: 40 }));
  a.tool("issue_refund", (_input, ctx) => {
    refunds.push(ctx.runId);
    return { refund_id: "R-1" };
  });
  a.llm("demo_model", () => "We are on it.");
  a.check();
  return a;
}

try {
  const [first, second] = [await build(), await build()];

  const paused = await first.run("I was charged twice", { context: { order_id: "A-1" } });
  assert.equal(paused.status, "paused");
  const key = paused.pending[0].key;
  assert.equal(key, "decide");

  const done = await second.resume(paused.runId, { [key]: "approve" });
  assert.equal(done.status, "completed");
  assert.deepEqual(done.output, { reply: "We are on it.", refunded: true });
  assert.deepEqual(refunds, [paused.runId]);

  await assert.rejects(first.resume(paused.runId, { [key]: "approve" }), (e) => e instanceof AgentError && e.code === "NotPaused");
  assert.equal((await first.get(paused.runId)).status, "completed");

  const events = [];
  for await (const ev of second.stream("hi", { context: { order_id: "A-2" } })) events.push(ev.type);
  assert.equal(events[0], "run_started");
  assert.equal(events.at(-1), "run_ended");

  const version = require(path.join(path.dirname(require.resolve(target)), "package.json")).version;
  console.log(`agenz ${version} ok on ${process.platform}-${process.arch}`);
} finally {
  // The agents keep the sqlite file open until the process exits, and Windows will not
  // delete an open file: leave the temp folder to the OS there.
  try {
    rmSync(tmp, { recursive: true, force: true });
  } catch {}
}
