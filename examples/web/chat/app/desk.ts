import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";

import { agent, LoadError, type Agent, type Diagnostic } from "agenz";
import { initialize, render } from "mermaid";
import { parse, YAMLParseError } from "yaml";

const ORDERS: Record<string, { status: string; amount: number }> = {
  "A-1": { status: "paid", amount: 40 },
  "A-2": { status: "shipped", amount: 99 },
  "A-3": { status: "paid", amount: 15.5 },
};

/** The agent file as shipped: the page starts from it. */
export const SHIPPED = readFileSync(path.join(process.cwd(), "refund-desk.agent.yaml"), "utf8");

/** Parts of the file that run programs, reach addresses or read and write files: they stay as shipped. */
const PINNED = ["tools", "ask", "gateways", "checkpoints"];
/** Parts the page may change freely. `prompts` only as texts, never a folder. */
const FREE = new Set(["name", "version", "description", "model", "models", "types", "prompts", "state", "limits", "steps"]);
/** Keys that reach outside the agent; none may appear in the parts you edit. */
const OUTSIDE = new Set(["command", "http", "mcp", "url", "server", "cwd", "env", "path", "file", "via"]);

const parseYaml = (yaml: string) => parse(yaml) as Record<string, unknown> | null;
const SHIPPED_DOC = parseYaml(SHIPPED) ?? {};

/**
 * Why the page may not run this file, if it may not: it fails closed, so a file this
 * check cannot read is refused rather than passed on.
 */
function refused(yaml: string): Diagnostic | undefined {
  const no = (path: string, message: string): Diagnostic => ({ code: "DemoLimit", level: "error", message, path });
  let doc: Record<string, unknown> | null;
  try {
    doc = parseYaml(yaml);
  } catch (e) {
    const at = e instanceof YAMLParseError ? e.linePos?.[0] : undefined;
    const message = `invalid YAML: ${(e as Error).message.split("\n")[0]}`;
    return { code: "Parse", level: "error", message, path: "", span: at && { line: at.line, col: at.col, offset: 0, len: 1 } };
  }
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return no("", "an agent file is a map of keys: name, model, steps, …");
  for (const key of PINNED)
    if (!isDeepStrictEqual(doc[key], SHIPPED_DOC[key])) return no(key, `this demo keeps \`${key}:\` as shipped; edit the other parts freely`);
  for (const key of Object.keys(doc))
    if (!PINNED.includes(key) && !FREE.has(key)) return no(key, `this demo doesn't let you set \`${key}:\``);
  if (doc.prompts !== undefined && (typeof doc.prompts !== "object" || Array.isArray(doc.prompts)))
    return no("prompts", "in this demo, `prompts:` holds the texts themselves, not a folder");
  const reach = (v: unknown, at: string): string | undefined => {
    if (Array.isArray(v)) return v.map((x, i) => reach(x, `${at}.${i}`)).find(Boolean);
    if (!v || typeof v !== "object") return;
    for (const [k, x] of Object.entries(v)) {
      if (OUTSIDE.has(k)) return `${at}.${k}`;
      const found = reach(x, `${at}.${k}`);
      if (found) return found;
    }
  };
  for (const key of FREE) {
    const found = reach(doc[key], key);
    if (found) return no(found, `this demo doesn't let you set \`${found.split(".").at(-1)}:\`; it reaches outside the agent`);
  }
}

/** Where edited files go: a folder only this process made, readable only by you. */
let folder: Promise<string> | undefined;
const files = () => (folder ??= mkdtemp(path.join(os.tmpdir(), "agenz-chat-demo-")));

/**
 * The agents loaded from edited files, by file and key. A run that pauses waits in its
 * agent's memory and is resumed by a later request on the same file.
 */
const desks = new Map<string, Promise<Agent>>();

/** Load an agent file as typed in the page. Throws LoadError with the file's diagnostics. */
async function load(yaml: string, key: string): Promise<Agent> {
  // The page changes the agent, never what the server runs or reaches: see `refused`.
  const no = refused(yaml);
  if (no) throw new LoadError(no.message, null, [no]);
  const dir = path.join(await files(), createHash("sha256").update(yaml).digest("hex").slice(0, 16));
  await mkdir(dir, { recursive: true, mode: 0o700 });
  const file = path.join(dir, "refund-desk.agent.yaml");
  await writeFile(file, yaml, { mode: 0o600 });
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

// Mermaid lays the graph out and routes its edges, left to right with curves; each step
// is drawn as a dot, its name and kind under it, as the page always drew them.
initialize({
  theme: "neo-dark",
  look: "neo",
  themeVariables: { fontSize: "20px" },
  flowchart: { curve: "basis", nodeSpacing: 90, rankSpacing: 60, padding: 4, diagramPadding: 30 },
});

const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/**
 * `agent.graph()` (the Mermaid flowchart `agenz graph` prints) as dots: each step a
 * small circle (`end` a framed one), left to right, no start pill, one edge per pair
 * of steps (cases joined), "tells …" on its own line. `labels`: each node's lines (its
 * name, then its kind), drawn under its dot.
 */
export function asDots(text: string): { text: string; labels: Map<string, string[]> } {
  const labels = new Map<string, string[]>([["end_", ["end"]]]);
  const out: string[] = [];
  const seen = new Map<string, number>();
  for (const raw of text.replace(/^flowchart TD/, "flowchart LR").split("\n")) {
    if (/^\s*start\b/.test(raw)) continue;
    const line = raw.replace(/end_\(\(end\)\)/g, "end_");
    const node = line.match(/^(\s*)(s_\w+)\W*"(.*)"\W*$/);
    if (node) {
      const [name, ...rest] = node[3].split("<br/>");
      labels.set(node[2], [name, rest.map((r) => r.replace(/<\/?i>/g, "")).join(", ")].filter(Boolean));
      out.push(`${node[1]}${node[2]}@{ shape: sm-circ }`);
      continue;
    }
    const edge = line.match(/^\s*(\S+) -->\|"(.*)"\| (\S+)$/);
    const at = edge ? seen.get(`${edge[1]}>${edge[3]}`) : undefined;
    if (edge && at !== undefined) {
      out[at] = out[at].replace(/\|"(.*)"\|/, (_: string, cases: string) => `|"${cases}<br/>${edge[2]}"|`);
      continue;
    }
    if (edge) seen.set(`${edge[1]}>${edge[3]}`, out.length);
    out.push(line);
  }
  out.splice(1, 0, "  end_@{ shape: fr-circ }");
  return { text: out.join("\n").replace(/ \(tells (\w+)\)"/g, '<br/>tells $1"'), labels };
}

/**
 * The agent's graph as an SVG. Each step is a node `data-id="s_<step>"` holding its dot,
 * a `.pulse` ring and its `.name` and `.kind`; each edge `data-ast="e:s_<from>>s_<to>"`,
 * its cases a `.edgeLabel` of the same `data-id`. The page marks them as the run goes.
 */
let drawn = 0;
async function draw(desk: Agent): Promise<string> {
  const { text, labels } = asDots(desk.graph());
  const { svg } = await render(`graph-${++drawn}`, text);
  return svg.replace(/(<g class="node[^"]*" data-id="(\w+)"[^>]*>)([\s\S]*?)(<\/g>)/g, (_, open, id, body, close) => {
    const lines = (labels.get(id) ?? []).map(
      (l, i) => `<text class="${i ? "kind" : "name"}" text-anchor="middle" y="${30 + i * 20}">${esc(l)}</text>`,
    );
    return `${open}<circle class="pulse" r="10"/>${body.replace(/r="7"/, 'r="10"')}${lines.join("")}${close}`;
  });
}

/** What is wrong with an agent file (none when it loads), and its graph when it does. */
export async function check(yaml: string): Promise<{ diagnostics: Diagnostic[]; graph?: string }> {
  try {
    const desk = await load(yaml, "check");
    return { diagnostics: desk.warnings, graph: await draw(desk) };
  } catch (e) {
    if (e instanceof LoadError) return { diagnostics: e.diagnostics };
    throw e;
  }
}
