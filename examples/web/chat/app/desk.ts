import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { mkdir, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

import { agent, LoadError, type Agent, type Diagnostic } from "agenz";
import { parse } from "yaml";

const ORDERS: Record<string, { status: string; amount: number }> = {
  "A-1": { status: "paid", amount: 40 },
  "A-2": { status: "shipped", amount: 99 },
  "A-3": { status: "paid", amount: 15.5 },
};

/** The agent file as shipped: the page starts from it. */
export const SHIPPED = readFileSync(path.join(process.cwd(), "refund-desk.agent.yaml"), "utf8");

/** Every `command:` in a file: a tool that runs a program on this machine. */
function commands(yaml: string): string[] {
  const found: string[] = [];
  const walk = (v: unknown) => {
    if (Array.isArray(v)) return v.forEach(walk);
    if (!v || typeof v !== "object") return;
    for (const [k, x] of Object.entries(v)) k === "command" ? found.push(JSON.stringify(x)) : walk(x);
  };
  try {
    walk(parse(yaml));
  } catch {
    // Not YAML: the loader says why.
  }
  return found;
}
const SHIPPED_COMMANDS = new Set(commands(SHIPPED));

/**
 * The agents loaded from edited files, by file and key. A run that pauses waits in its
 * agent's memory and is resumed by a later request on the same file.
 */
const desks = new Map<string, Promise<Agent>>();

/** Load an agent file as typed in the page. Throws LoadError with the file's diagnostics. */
async function load(yaml: string, key: string): Promise<Agent> {
  // The page can change everything but what the server runs: only the shipped command.
  const added = commands(yaml).find((c) => !SHIPPED_COMMANDS.has(c));
  if (added) {
    const message = "this demo runs only the command issue_refund ships with; edit the rest of the file freely";
    throw new LoadError(message, null, [{ code: "DemoCommand", level: "error", message, path: "tools" }]);
  }
  const hash = createHash("sha256").update(yaml).digest("hex").slice(0, 16);
  const dir = path.join(os.tmpdir(), "agenz-chat-demo", hash);
  await mkdir(dir, { recursive: true });
  const file = path.join(dir, "refund-desk.agent.yaml");
  await writeFile(file, yaml);
  return agent(file, {
    env: { OPENROUTER_API_KEY: key }, // the only variable the agent sees
    // The tool the agent file leaves to the app; issue_refund runs from the file itself.
    tools: { lookup_order: ({ order_id }) => ORDERS[order_id] ?? { status: "unknown", amount: 0 } },
  });
}

export function refundDesk(yaml: string, key: string): Promise<Agent> {
  const id = `${createHash("sha256").update(yaml).digest("hex")}:${key}`;
  if (!desks.has(id)) {
    const desk = load(yaml, key);
    desk.catch(() => desks.delete(id));
    desks.set(id, desk);
  }
  return desks.get(id)!;
}

/** What is wrong with an agent file: none when it loads. */
export async function check(yaml: string): Promise<Diagnostic[]> {
  try {
    return (await load(yaml, "check")).warnings;
  } catch (e) {
    if (e instanceof LoadError) return e.diagnostics;
    throw e;
  }
}
