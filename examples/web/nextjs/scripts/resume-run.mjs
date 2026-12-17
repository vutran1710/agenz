// Resume a paused refund-desk run from a separate, short-lived Node process: no Next,
// no worker, only the same sqlite store. Prints one JSON line and exits.
//
//   AGENZ_RUNS_DB=/abs/runs.db node scripts/resume-run.mjs <runId> ['{"decide.on.ask":"Approve"}'] [--on-go]
//
// With --on-go it opens the agent, prints {"ready":true,...} and resumes when a line
// arrives on stdin, so a test can start two resumes at the same moment.

import { once } from "node:events";

import { errorToJson, openAgent } from "../worker/host.mjs";

const [runId, answersJson = '{"decide.on.ask":"Approve"}', flag] = process.argv.slice(2);
if (!runId) {
  console.error("usage: node scripts/resume-run.mjs <runId> [answers-json] [--on-go]");
  process.exit(2);
}

const agent = await openAgent();
if (flag === "--on-go") {
  console.log(JSON.stringify({ ready: true, pid: process.pid }));
  await once(process.stdin, "data");
  process.stdin.pause();
}

try {
  const result = await agent.resume(runId, JSON.parse(answersJson));
  console.log(JSON.stringify({ pid: process.pid, ok: true, result }));
} catch (e) {
  console.log(JSON.stringify({ pid: process.pid, ok: false, error: errorToJson(e) }));
}
