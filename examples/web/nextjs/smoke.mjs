#!/usr/bin/env node
// Smoke test: Agenz's Node binding behind Next.js, run by a worker process, with runs
// shared between processes through the sqlite checkpoint store.
//
//   node smoke.mjs                 next build, next start on a free port, run the checks
//   node smoke.mjs --skip-build    reuse the existing .next build
//
// Prints one PASS/FAIL line per check and exits non-zero if any fails. Everything it
// starts is stopped, and its temp directory (the sqlite db) is removed.

import { execFileSync, spawn, spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const NEXT_BIN = path.join(HERE, "node_modules", "next", "dist", "bin", "next");
const RESUME_SCRIPT = path.join(HERE, "scripts", "resume-run.mjs");
const ASK = "decide.on.ask";
const APPROVE = { [ASK]: "Approve" };
const skipBuild = process.argv.includes("--skip-build");

const tmp = mkdtempSync(path.join(os.tmpdir(), "agenz-nextjs-smoke-"));
const db = path.join(tmp, "runs.db");
const ledger = `${db}-refunds.jsonl`; // written by worker/host.mjs
const env = { ...process.env, AGENZ_RUNS_DB: db, NEXT_TELEMETRY_DISABLED: "1" };

// ---------------------------------------------------------------- helpers

const results = [];

async function check(label, title, fn) {
  try {
    const value = await fn();
    results.push({ label, ok: true });
    console.log(`PASS (${label}) ${title}`);
    return value;
  } catch (e) {
    results.push({ label, ok: false });
    console.log(`FAIL (${label}) ${title}\n       ${e instanceof Error ? e.message : e}`);
    return undefined;
  }
}

function assert(cond, message) {
  if (!cond) throw new Error(message);
}

const show = (v) => JSON.stringify(v);

function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code === "EPERM";
  }
}

function parentPid(pid) {
  return Number(execFileSync("ps", ["-o", "ppid=", "-p", String(pid)]).toString().trim());
}

async function waitDead(pid, ms = 5000) {
  const until = Date.now() + ms;
  while (alive(pid)) {
    if (Date.now() > until) return false;
    await sleep(50);
  }
  return true;
}

function freePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
  });
}

let base = "";

async function http(method, url, body) {
  const res = await fetch(base + url, {
    method,
    headers: body === undefined ? {} : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(60_000),
  });
  const text = await res.text();
  let json;
  try {
    json = JSON.parse(text);
  } catch {
    json = undefined;
  }
  return { status: res.status, body: json, text, headers: res.headers };
}

/** POST /api/runs; must pause at the refund question. Returns `{ nextPid, workerPid, result }`. */
async function startRun(order_id, message) {
  const r = await http("POST", "/api/runs", { order_id, message });
  assert(r.status === 200, `POST /api/runs: ${r.status} ${r.text}`);
  const { result } = r.body;
  assert(result.status === "paused", `run did not pause: ${show(result)}`);
  assert(result.pending.length === 1 && result.pending[0].key === ASK, `pending is not [${ASK}]: ${show(result.pending)}`);
  return r.body;
}

const resume = (runId, answers) => http("POST", `/api/runs/${runId}/resume`, { answers });

/** Refund ledger lines (one per `issue_refund` call) for a run. */
function refunds(runId) {
  let text = "";
  try {
    text = readFileSync(ledger, "utf8");
  } catch (e) {
    if (e.code !== "ENOENT") throw e;
  }
  return text
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l))
    .filter((l) => l.run_id === runId);
}

/**
 * Resume `runId` from a separate Node process (scripts/resume-run.mjs) on the same db.
 * With `onGo`, the process opens the agent, reports ready, and resumes on `go()`.
 */
function resumeElsewhere(runId, answers = APPROVE, { onGo = false } = {}) {
  const args = [RESUME_SCRIPT, runId, JSON.stringify(answers), ...(onGo ? ["--on-go"] : [])];
  const child = spawn(process.execPath, args, { cwd: HERE, env, stdio: ["pipe", "pipe", "pipe"] });
  let out = "";
  let err = "";
  let onReady;
  const ready = new Promise((resolve) => (onReady = resolve));
  child.stdout.on("data", (d) => {
    out += d;
    if (out.includes('"ready":true')) onReady();
  });
  child.stderr.on("data", (d) => (err += d));
  const done = new Promise((resolve) => {
    child.on("close", (code) => {
      const lines = out.split("\n").filter(Boolean);
      let json;
      try {
        json = JSON.parse(lines.at(-1) ?? "null");
      } catch {
        json = undefined;
      }
      resolve({ code, json, out, err });
    });
  });
  const timer = setTimeout(() => child.kill("SIGKILL"), 60_000);
  done.finally(() => clearTimeout(timer));
  if (!onGo) child.stdin.end();
  return { pid: child.pid, ready, done, go: () => child.stdin.end("go\n") };
}

function parseSse(text) {
  return text
    .split("\n\n")
    .filter((block) => block.trim())
    .map((block) => {
      const ev = {};
      for (const line of block.split("\n")) {
        const i = line.indexOf(":");
        if (i <= 0) continue;
        ev[line.slice(0, i)] = line.slice(i + 1).trimStart();
      }
      return { event: ev.event, id: ev.id, data: ev.data === undefined ? undefined : JSON.parse(ev.data) };
    });
}

// ---------------------------------------------------------------- server

let server = null;
let serverLog = "";
const workersSeen = new Set();

function stopEverything() {
  if (server && server.exitCode === null && server.signalCode === null) server.kill("SIGKILL");
  for (const pid of workersSeen) if (alive(pid)) process.kill(pid, "SIGKILL");
}

process.on("SIGINT", () => {
  stopEverything();
  rmSync(tmp, { recursive: true, force: true });
  process.exit(130);
});

function serverExited() {
  return new Promise((resolve) => {
    if (server.exitCode !== null || server.signalCode !== null) resolve();
    else server.once("exit", () => resolve());
  });
}

async function startServer() {
  const port = await freePort();
  base = `http://127.0.0.1:${port}`;
  server = spawn(process.execPath, [NEXT_BIN, "start", "-p", String(port), "-H", "127.0.0.1"], {
    cwd: HERE,
    env,
    stdio: ["ignore", "pipe", "pipe"],
  });
  server.stdout.on("data", (d) => (serverLog += d));
  server.stderr.on("data", (d) => (serverLog += d));
  const until = Date.now() + 60_000;
  for (;;) {
    if (server.exitCode !== null || server.signalCode !== null) throw new Error("next start exited");
    try {
      const r = await http("GET", "/api/health");
      if (r.status === 200) return r.body;
    } catch {
      // not listening yet
    }
    if (Date.now() > until) throw new Error("no healthy /api/health within 60 s");
    await sleep(250);
  }
}

// ---------------------------------------------------------------- checks

async function main() {
  if (!skipBuild) {
    const b = spawnSync(process.execPath, [NEXT_BIN, "build"], { cwd: HERE, env, stdio: "inherit" });
    const ok = b.status === 0;
    results.push({ label: "build", ok });
    console.log(`${ok ? "PASS" : "FAIL"} (build) next build`);
    if (!ok) return;
  }

  const started = await check("start", "next start serves /api/health", startServer);
  if (!started) return;
  const nextPid = started.nextPid;
  const paused = []; // runs left paused, resumed after the worker is killed in (i)

  const health = await check("a", "the worker is a separate process, forked by the Next server", async () => {
    const r = await http("GET", "/api/health");
    assert(r.status === 200, `health: ${r.status} ${r.text}`);
    const { workerPid } = r.body;
    assert(r.body.nextPid === nextPid, `nextPid changed: ${show(r.body)}`);
    assert(Number.isInteger(nextPid) && Number.isInteger(workerPid), `pids: ${show(r.body)}`);
    assert(workerPid !== nextPid, `workerPid ${workerPid} equals nextPid`);
    assert(alive(nextPid) && alive(workerPid), `not both alive: ${show(r.body)}`);
    assert(parentPid(workerPid) === nextPid, `the worker's parent is ${parentPid(workerPid)}, not ${nextPid}`);
    workersSeen.add(workerPid);
    return r.body;
  });

  const approved = await check("b", "a run pauses at decide.on.ask in the worker; Approve completes it with refunded: true", async () => {
    const s = await startRun("A-1", "I was charged twice");
    assert(s.nextPid === nextPid && s.workerPid !== nextPid, `pids: ${show({ nextPid: s.nextPid, workerPid: s.workerPid })}`);
    if (health) assert(s.workerPid === health.workerPid, `ran in ${s.workerPid}, not the worker ${health.workerPid}`);
    assert(s.result.pending[0].question === "Refund 40 USD for order A-1?", `question: ${s.result.pending[0].question}`);
    const runId = s.result.runId;
    const r = await resume(runId, APPROVE);
    assert(r.status === 200, `resume: ${r.status} ${r.text}`);
    const { result } = r.body;
    assert(result.status === "completed" && result.output?.refunded === true, `not refunded: ${show(result)}`);
    assert(/order A-1 \(paid, 40 USD\)/.test(result.output.reply), `reply: ${result.output.reply}`);
    assert(refunds(runId).length === 1, `refunds: ${show(refunds(runId))}`);
    return { runId, result };
  });

  await check("c", "GET reads runs in the Next process: the same final result; wait on a paused run returns paused", async () => {
    assert(approved, "needs (b)");
    const g = await http("GET", `/api/runs/${approved.runId}`);
    assert(g.status === 200 && g.body.readBy === "next" && g.body.nextPid === nextPid, `GET: ${g.status} ${g.text}`);
    assert(g.body.workerPid === undefined, "the Next read went through the worker");
    assert(isDeepStrictEqual(g.body.result, approved.result), `differs: ${show(g.body.result)} vs ${show(approved.result)}`);
    const w = await http("GET", `/api/runs/${approved.runId}?via=worker`);
    assert(w.status === 200 && w.body.readBy === "worker", `GET via worker: ${w.status} ${w.text}`);
    assert(isDeepStrictEqual(w.body.result, approved.result), `worker read differs: ${show(w.body.result)}`);

    const fresh = await startRun("A-3", "Please refund");
    const runId = fresh.result.runId;
    const t0 = performance.now();
    const r = await http("GET", `/api/runs/${runId}?wait=1`);
    const ms = performance.now() - t0;
    assert(r.status === 200 && r.body.readBy === "next", `wait: ${r.status} ${r.text}`);
    assert(r.body.result.status === "paused" && r.body.result.pending[0]?.key === ASK, `wait: ${show(r.body.result)}`);
    assert(ms >= 950, `wait returned after ${Math.round(ms)} ms, before its 1 s`);
    const rw = await http("GET", `/api/runs/${runId}?via=worker&wait=0.3`);
    assert(rw.status === 200 && rw.body.result.status === "paused", `wait via worker: ${rw.status} ${rw.text}`);
    paused.push(runId);
  });

  await check("d", "Reject completes with the reject reply and no refund", async () => {
    const s = await startRun("A-2", "Refund please");
    const runId = s.result.runId;
    const r = await resume(runId, { [ASK]: { Reject: { reason: "already shipped" } } });
    assert(r.status === 200, `resume: ${r.status} ${r.text}`);
    const { result } = r.body;
    assert(result.status === "completed", `status: ${show(result)}`);
    assert(
      isDeepStrictEqual(result.output, { reply: "Sorry, no refund: already shipped", refunded: false }),
      `output: ${show(result.output)}`,
    );
    assert(refunds(runId).length === 0, `refunded anyway: ${show(refunds(runId))}`);
  });

  await check("e", "4 concurrent resumes of one paused run: exactly one completes, the rest 409, one refund", async () => {
    const s = await startRun("A-1", "Race me");
    const runId = s.result.runId;
    const rs = await Promise.all([1, 2, 3, 4].map(() => resume(runId, APPROVE)));
    const statuses = rs.map((r) => r.status);
    const won = rs.filter((r) => r.status === 200);
    const lost = rs.filter((r) => r.status === 409);
    assert(won.length === 1 && lost.length === 3, `statuses ${show(statuses)}: ${show(rs.map((r) => r.body))}`);
    assert(won[0].body.result.status === "completed" && won[0].body.result.output.refunded, `winner: ${show(won[0].body)}`);
    assert(lost.every((r) => r.body.error.code === "NotPaused"), `losers: ${show(lost.map((r) => r.body.error))}`);
    assert(refunds(runId).length === 1, `refunds: ${show(refunds(runId))}`);
    const g = await http("GET", `/api/runs/${runId}`);
    assert(g.body.result.status === "completed", `stored: ${show(g.body.result)}`);
  });

  const raceWinner = await check("e2", "a resume through Next races one from a separate process: exactly one wins, one refund", async () => {
    const s = await startRun("A-3", "Race across processes");
    const runId = s.result.runId;
    const other = resumeElsewhere(runId, APPROVE, { onGo: true });
    await Promise.race([other.ready, other.done]);
    const [viaNext] = await Promise.all([resume(runId, APPROVE), other.go()]);
    const elsewhere = await other.done;
    assert(elsewhere.code === 0 && elsewhere.json, `resume-run.mjs: code ${elsewhere.code} ${elsewhere.out} ${elsewhere.err}`);
    const nextWon = viaNext.status === 200 && viaNext.body.result.status === "completed";
    const otherWon = elsewhere.json.ok && elsewhere.json.result.status === "completed";
    assert(nextWon !== otherWon, `winners: next ${nextWon} (${viaNext.status}), other ${otherWon} (${show(elsewhere.json)})`);
    if (nextWon) assert(elsewhere.json.error?.code === "NotPaused", `other lost with ${show(elsewhere.json)}`);
    else assert(viaNext.status === 409 && viaNext.body.error.code === "NotPaused", `next lost with ${viaNext.status} ${viaNext.text}`);
    const lines = refunds(runId);
    assert(lines.length === 1, `refunds: ${show(lines)}`);
    const winnerPid = nextWon ? viaNext.body.workerPid : elsewhere.json.pid;
    assert(lines[0].pid === winnerPid, `refund issued by ${lines[0].pid}, winner ${winnerPid}`);
    return nextWon ? "the Next worker" : "the separate process";
  });
  if (raceWinner) console.log(`       winner: ${raceWinner}`);

  await check("f", "a separate Node process resumes a run the worker started; a wait in Next sees it complete", async () => {
    const s = await startRun("A-1", "Resume me elsewhere");
    const runId = s.result.runId;
    // A `wait` in the Next process, blocked on the paused run while another process resumes it.
    const t0 = performance.now();
    const waiting = http("GET", `/api/runs/${runId}?wait=20`).then((r) => ({ r, ms: performance.now() - t0 }));
    await sleep(300);
    const other = resumeElsewhere(runId);
    const { code, json, out, err } = await other.done;
    assert(code === 0 && json?.ok, `resume-run.mjs: code ${code} ${out} ${err}`);
    assert(json.result.status === "completed" && json.result.output.refunded === true, `result: ${show(json.result)}`);
    assert(json.pid !== nextPid && json.pid !== s.workerPid, `resumed in ${json.pid}: not a separate process`);
    const { r: w, ms } = await waiting;
    assert(w.status === 200 && w.body.result.status === "completed", `wait: ${w.status} ${w.text}`);
    assert(ms < 10_000, `the 20 s wait returned after ${Math.round(ms)} ms, not when the run completed`);
    const g = await http("GET", `/api/runs/${runId}`);
    assert(g.status === 200 && g.body.readBy === "next", `GET: ${g.status} ${g.text}`);
    assert(isDeepStrictEqual(g.body.result, json.result), `Next read ${show(g.body.result)}`);
    const lines = refunds(runId);
    assert(lines.length === 1 && lines[0].pid === json.pid, `refunds: ${show(lines)}`);
  });

  await check("g", "SSE relays the worker's events: run_started, step_started lookup/draft/decide, ask_pending, run_ended", async () => {
    const res = await fetch(`${base}/api/runs/stream`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ order_id: "A-2", message: "Stream it" }),
      signal: AbortSignal.timeout(60_000),
    });
    const text = await res.text();
    assert(res.status === 200, `stream: ${res.status} ${text}`);
    assert(res.headers.get("content-type")?.startsWith("text/event-stream"), `content-type ${res.headers.get("content-type")}`);
    assert(Number(res.headers.get("x-next-pid")) === nextPid, `x-next-pid ${res.headers.get("x-next-pid")}`);
    const workerPid = Number(res.headers.get("x-worker-pid"));
    assert(workerPid > 0 && workerPid !== nextPid, `x-worker-pid ${res.headers.get("x-worker-pid")}`);
    const events = parseSse(text);
    const types = events.map((e) => e.event);
    assert(types[0] === "run_started", `first event ${types[0]}`);
    assert(types.at(-1) === "run_ended", `last event ${types.at(-1)}`);
    assert(events.every((e) => e.data?.type === e.event), "an event's data.type differs from its SSE event name");
    const steps = events.filter((e) => e.event === "step_started").map((e) => e.data.step);
    for (const step of ["lookup", "draft", "decide"]) assert(steps.includes(step), `no step_started ${step}: ${show(steps)}`);
    const ask = events.find((e) => e.event === "ask_pending");
    assert(ask?.data.request.key === ASK, `ask_pending: ${show(ask)}`);
    const end = events.at(-1).data.result;
    assert(end.status === "paused", `run_ended ${show(end)}`);
    paused.push(end.runId);
  });

  await check("h", "an invalid answer is 400 and the run stays paused; unknown run 404; finished run 409", async () => {
    const s = await startRun("A-2", "Bad answers");
    const runId = s.result.runId;
    const bad = await resume(runId, { [ASK]: "Maybe" });
    assert(bad.status === 400 && bad.body.error.code === "InvalidAnswer", `"Maybe": ${bad.status} ${bad.text}`);
    const badKey = await resume(runId, { "no.such.ask": "Approve" });
    assert(badKey.status === 400 && badKey.body.error.code === "InvalidAnswer", `bad key: ${badKey.status} ${badKey.text}`);
    const g = await http("GET", `/api/runs/${runId}`);
    assert(g.body.result.status === "paused" && g.body.result.pending[0]?.key === ASK, `after: ${show(g.body.result)}`);
    const unknown = await resume(randomUUID(), APPROVE);
    assert(unknown.status === 404 && unknown.body.error.code === "UnknownRun", `unknown: ${unknown.status} ${unknown.text}`);
    const malformed = await resume("not-a-run-id", APPROVE);
    assert(malformed.status === 404, `malformed id: ${malformed.status} ${malformed.text}`);
    const unknownGet = await http("GET", `/api/runs/${randomUUID()}`);
    assert(unknownGet.status === 404, `GET unknown: ${unknownGet.status} ${unknownGet.text}`);
    if (approved) {
      const again = await resume(approved.runId, APPROVE);
      assert(again.status === 409 && again.body.error.code === "NotPaused", `finished run: ${again.status} ${again.text}`);
    }
    paused.push(runId);
  });

  await check("i", "after the worker is killed, the next request starts a new one and earlier paused runs resume", async () => {
    const before = await http("GET", "/api/health");
    const oldPid = before.body.workerPid;
    assert(paused.length > 0, "no paused runs left from earlier checks");
    process.kill(oldPid, "SIGKILL");
    assert(await waitDead(oldPid), `worker ${oldPid} survived SIGKILL`);
    const [first, ...rest] = paused;
    const r = await resume(first, APPROVE);
    assert(r.status === 200 && r.body.result.status === "completed", `first request after the kill: ${r.status} ${r.text}`);
    const newPid = r.body.workerPid;
    assert(newPid !== oldPid && alive(newPid), `worker ${newPid} (old ${oldPid})`);
    workersSeen.add(newPid);
    const after = await http("GET", "/api/health");
    assert(after.body.workerPid === newPid && after.body.nextPid === nextPid, `health after: ${show(after.body)}`);
    assert(parentPid(newPid) === nextPid, `the new worker's parent is ${parentPid(newPid)}`);
    for (const runId of rest) {
      const x = await resume(runId, APPROVE);
      assert(x.status === 200 && x.body.result.status === "completed", `resume ${runId}: ${x.status} ${x.text}`);
    }
    for (const runId of paused) assert(refunds(runId).length === 1, `refunds of ${runId}: ${show(refunds(runId))}`);
  });

  await check("stop", "SIGTERM stops next start and every worker it started; nothing is left running", async () => {
    const h = await http("GET", "/api/health");
    for (const pid of h.body.workersStarted ?? []) workersSeen.add(pid);
    server.kill("SIGTERM");
    const exited = await Promise.race([serverExited().then(() => true), sleep(15_000).then(() => false)]);
    assert(exited, "next start did not exit within 15 s of SIGTERM");
    assert(await waitDead(nextPid), `the Next server ${nextPid} is still running`);
    for (const pid of workersSeen) assert(await waitDead(pid), `worker ${pid} is still running`);
  });
}

try {
  await main();
} catch (e) {
  results.push({ label: "smoke", ok: false });
  console.log(`FAIL (smoke) ${e instanceof Error ? e.stack : e}`);
} finally {
  stopEverything();
  rmSync(tmp, { recursive: true, force: true });
}

const failed = results.filter((r) => !r.ok);
if (failed.length > 0 && serverLog) {
  console.log("\n--- next start output ---");
  console.log(serverLog.trimEnd());
  console.log("--- end ---");
}
console.log(`\n${results.length - failed.length} passed, ${failed.length} failed`);
process.exit(failed.length > 0 ? 1 : 0);
