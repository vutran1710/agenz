import { parse } from "yaml";

/** A step, placed: (x, y) is its centre. */
export type GraphNode = { id: string; kind: string; x: number; y: number };
/** A `next:` edge: `d` is its SVG path, (lx, ly) where its label goes; cases that lead to
 * the same step share one edge, their names one per line. */
export type GraphEdge = { from: string; to: string; label?: string; dashed?: boolean; d: string; lx: number; ly: number };
export type Graph = { nodes: GraphNode[]; edges: GraphEdge[]; width: number; height: number };

/** A step's dot: edges start and end on it. */
export const DOT = 9;
const COL = 86; // between columns: room for a step's name and kind under its dot
const LANE = 84; // between steps in one column
const PAD_X = 46;
const TOP = 48; // room above the steps for edges that skip columns
const BOTTOM = 96; // room below for names, and for cycles and skipping edges

type Step = Record<string, unknown> & { next?: unknown; max_runs?: number; on_max?: string };
const ACTIONS = ["ask", "say", "tool", "prompt", "run", "return"];
const targets = (t: unknown): string[] =>
  Array.isArray(t) ? t.flatMap(targets) : t && typeof t === "object" ? targets((t as { to: unknown }).to) : [String(t)];

/**
 * The agent file drawn as its graph: a node per step and an `end` node, an edge per
 * `next:` target (by default the next step written), left to right: columns by distance
 * from the first step.
 */
export function graphOf(yaml: string): Graph {
  const steps: Record<string, Step> = parse(yaml).steps;
  const names = [...Object.keys(steps), "end"];
  const raw: Omit<GraphEdge, "d" | "lx" | "ly">[] = [];
  const kinds: Record<string, string> = { end: "" };

  names.slice(0, -1).forEach((name, i) => {
    const s = steps[name];
    // A ready-made step's kind is its `type:` (`ask:` on it is a setting, not the action).
    const action = typeof s.type === "string" ? s.type : (ACTIONS.find((a) => a in s) ?? "route");
    // Under the dot: who an ask asks or a say tells (on its own line), a tool's name, or the step's kind.
    kinds[name] =
      action === "ask" || action === "say" ? `${action}\n${s[action]}` : action === "tool" ? String(s.tool) : action;
    const next = s.next ?? (action === "return" ? "end" : names[i + 1]);
    const cases: [string | undefined, unknown][] =
      next && typeof next === "object" && !Array.isArray(next) ? Object.entries(next) : [[undefined, next]];
    for (const [label, t] of cases)
      for (const to of targets(t)) {
        const same = raw.find((e) => e.from === name && e.to === to && !e.dashed);
        if (same && label && !s.max_runs) same.label = same.label ? `${same.label}\n${label}` : label;
        else if (!same) raw.push({ from: name, to, label: s.max_runs ? `max ${s.max_runs} runs` : label });
      }
    if (s.on_max) raw.push({ from: name, to: s.on_max === "fail" || s.on_max === "stop" ? "end" : s.on_max, label: `then ${s.on_max}`, dashed: true });
  });

  // Columns: an edge back to an earlier step is a cycle and does not push its target on.
  const back = (e: { from: string; to: string }) => names.indexOf(e.to) <= names.indexOf(e.from);
  const col: Record<string, number> = { [names[0]]: 0 };
  for (const n of names) for (const e of raw) if (e.from === n && !back(e)) col[e.to] = Math.max(col[e.to] ?? 0, (col[n] ?? 0) + 1);

  const cols = Object.groupBy(names, (n) => col[n] ?? 0);
  const widest = Math.max(...Object.values(cols).map((c) => c!.length));
  const span = (widest - 1) * LANE;
  const middle = TOP + span / 2;
  const nodes: GraphNode[] = Object.entries(cols).flatMap(([c, ns]) =>
    ns!.map((id, j) => ({ id, kind: kinds[id], x: PAD_X + Number(c) * COL, y: middle + (j - (ns!.length - 1) / 2) * LANE })),
  );
  const at = Object.fromEntries(nodes.map((n) => [n.id, n]));
  const [above, below] = [TOP - 26, TOP + span + 52];

  const edges = raw.map((e) => {
    const [a, b] = [at[e.from], at[e.to]];
    if (back(e)) {
      // A cycle: out of the bottom, under the steps between, into the bottom of the earlier step.
      const low = below + 8;
      return { ...e, d: `M${a.x},${a.y + DOT} C${a.x},${low} ${b.x},${low} ${b.x},${b.y + DOT + 2}`, lx: (a.x + b.x) / 2, ly: low - 6 };
    }
    const [x1, x2] = [a.x + DOT, b.x - DOT - 2];
    if (b.x - a.x > COL) {
      // Skips a column: bow above or below the steps in between, on the side of its target.
      const by = b.y > middle || (b.y === middle && a.y > middle) ? below : above;
      const mx = (x1 + x2) / 2;
      return { ...e, d: `M${x1},${a.y} C${x1 + 40},${a.y} ${x1 + 30},${by} ${mx},${by} S${x2 - 40},${b.y} ${x2},${b.y}`, lx: mx, ly: by };
    }
    const mx = (x1 + x2) / 2;
    return { ...e, d: `M${x1},${a.y} C${mx},${a.y} ${mx},${b.y} ${x2},${b.y}`, lx: mx, ly: (a.y + b.y) / 2 };
  });

  return { nodes, edges, width: 2 * PAD_X + Math.max(...nodes.map((n) => n.x - PAD_X)), height: TOP + span + BOTTOM };
}
