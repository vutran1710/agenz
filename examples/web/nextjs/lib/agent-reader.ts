// A read-only refund-desk agent inside the Next server process itself: the addon is
// loaded here too, on the same sqlite store, with no callbacks registered. It never runs
// anything (it is never sealed); it only reads runs with `get` and `wait`, whichever
// process wrote them. Kept on `globalThis` like the worker (see agent-worker.ts).

import path from "node:path";

import { agent, type Agent } from "agenz";

const KEY = Symbol.for("agenz.nextjs.reader");
const holder = globalThis as typeof globalThis & { [KEY]?: Promise<Agent> };

// Runtime paths, the same the worker uses (worker/host.mjs); `turbopackIgnore` keeps
// Next from tracing them as build inputs.
export function agentFile(): string {
  return path.resolve(
    /* turbopackIgnore: true */ process.env.AGENZ_AGENT_FILE ??
      path.join(process.cwd(), "..", "agents", "refund-desk.agent.yaml"),
  );
}

export function dbPath(): string {
  return path.resolve(/* turbopackIgnore: true */ process.env.AGENZ_RUNS_DB ?? "runs.db");
}

export function reader(): Promise<Agent> {
  holder[KEY] ??= agent(agentFile(), { checkpoints: `sqlite://${dbPath()}`, pollIntervalMs: 100 }).catch((e) => {
    holder[KEY] = undefined;
    throw e;
  });
  return holder[KEY];
}
