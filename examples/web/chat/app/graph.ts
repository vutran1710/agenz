import { parse } from "yaml";

/** A step, placed: (x, y) is its centre. */
export type GraphNode = { id: string; kind: string; x: number; y: number };
/** A `next:` edge: `d` is its SVG path, (lx, ly) where its label goes; cases that lead to
 * the same step share one edge, their names one per line. */
export type GraphEdge = { from: string; to: string; label?: string; dashed?: boolean; d: string; lx: number; ly: number };
export type Graph = { nodes: GraphNode[]; edges: GraphEdge[]; width: number; height: number };

export const NODE_W = 132; // room for a step's name beside its dot
const NODE_H = 42;
/** A step's dot: edges start and end on it. */
export const DOT = 7;
const ROW = 58;
const GAP = 40;
const SIDE = 76; // room for cycles on the left and long edges on the right

type Step = Record<string, unknown> & { next?: unknown; max_runs?: number; on_max?: string };
const ACTIONS = ["ask", "tool", "prompt", "run", "return"];
const targets = (t: unknown): string[] =>
  Array.isArray(t) ? t.flatMap(targets) : t && typeof t === "object" ? targets((t as { to: unknown }).to) : [String(t)];

/**
 * The agent file drawn as its graph: a node per step and an `end` node, an edge per
 * `next:` target (by default the next step written), rows by distance from the first step.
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
    kinds[name] = action === "ask" || action === "tool" ? `${action} ${s[action]}` : action;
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

  // Rows: an edge back to an earlier step is a cycle and does not push its target down.
  const back = (e: { from: string; to: string }) => names.indexOf(e.to) <= names.indexOf(e.from);
  const row: Record<string, number> = { [names[0]]: 0 };
  for (const n of names) for (const e of raw) if (e.from === n && !back(e)) row[e.to] = Math.max(row[e.to] ?? 0, (row[n] ?? 0) + 1);

  const rows = Object.groupBy(names, (n) => row[n] ?? 0);
  const widest = Math.max(...Object.values(rows).map((r) => r!.length));
  const width = widest * NODE_W + (widest - 1) * GAP + 2 * SIDE;
  const centre = width / 2;
  const nodes: GraphNode[] = Object.entries(rows).flatMap(([r, ns]) =>
    ns!.map((id, j) => ({
      id,
      kind: kinds[id],
      x: centre + (j - (ns!.length - 1) / 2) * (NODE_W + GAP),
      y: 24 + NODE_H / 2 + Number(r) * ROW,
    })),
  );
  const at = Object.fromEntries(nodes.map((n) => [n.id, n]));

  const edges = raw.map((e) => {
    const [a, b] = [at[e.from], at[e.to]];
    if (back(e)) {
      // A cycle: out of the left side, up, and into the left side of the earlier step.
      const [x1, x2] = [a.x - DOT, b.x - DOT];
      const bx = Math.min(x1, x2) - SIDE / 2 - 8;
      return { ...e, d: `M${x1},${a.y} C${bx},${a.y} ${bx},${b.y} ${x2},${b.y}`, lx: bx + 4, ly: (a.y + b.y) / 2 };
    }
    const [y1, y2] = [a.y + DOT, b.y - DOT - 2];
    if (b.y - a.y > ROW) {
      // Skips a row: bow out to the side, past the steps in between.
      const side = a.x < centre ? -1 : 1;
      const bx = centre + side * (NODE_W / 2 + SIDE / 2 + 12);
      const my = (y1 + y2) / 2;
      return { ...e, d: `M${a.x},${y1} C${a.x},${y1 + 40} ${bx},${y1 + 20} ${bx},${my} S${b.x},${y2 - 40} ${b.x},${y2}`, lx: bx, ly: my };
    }
    const my = (y1 + y2) / 2;
    return { ...e, d: `M${a.x},${y1} C${a.x},${my} ${b.x},${my} ${b.x},${y2}`, lx: (a.x + b.x) / 2, ly: my };
  });

  return { nodes, edges, width, height: 48 + NODE_H + Math.max(...nodes.map((n) => row[n.id] ?? 0)) * ROW };
}
