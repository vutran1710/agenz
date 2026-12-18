import dagre from "@dagrejs/dagre";
import { parse } from "yaml";

/** A step, placed by dagre: (x, y) is its dot's centre. */
export type GraphNode = { id: string; kind: string; x: number; y: number };
/** A `next:` edge; cases that lead to the same step share one edge and one label. */
export type GraphEdge = { from: string; to: string; label?: string; dashed?: boolean };
export type Graph = { nodes: GraphNode[]; edges: GraphEdge[] };

type Step = Record<string, unknown> & { next?: unknown; max_runs?: number; on_max?: string };
const ACTIONS = ["ask", "tool", "prompt", "run", "return"];
const targets = (t: unknown): string[] =>
  Array.isArray(t) ? t.flatMap(targets) : t && typeof t === "object" ? targets((t as { to: unknown }).to) : [String(t)];

/**
 * The agent file as a graph: a node per step and an `end` node, an edge per `next:`
 * target (by default the next step written), laid out left to right by dagre.
 */
export function graphOf(yaml: string): Graph {
  const steps: Record<string, Step> = parse(yaml).steps;
  const names = [...Object.keys(steps), "end"];
  const edges: GraphEdge[] = [];
  const kinds: Record<string, string> = { end: "" };

  names.slice(0, -1).forEach((name, i) => {
    const s = steps[name];
    // A ready-made step's kind is its `type:` (`ask:` on it is a setting, not the action).
    const action = typeof s.type === "string" ? s.type : (ACTIONS.find((a) => a in s) ?? "route");
    // Under the dot: who an ask asks, a tool's name, or the step's kind.
    kinds[name] = action === "ask" ? `ask ${s.ask}` : action === "tool" ? String(s.tool) : action;
    const next = s.next ?? (action === "return" ? "end" : names[i + 1]);
    const cases: [string | undefined, unknown][] =
      next && typeof next === "object" && !Array.isArray(next) ? Object.entries(next) : [[undefined, next]];
    for (const [label, t] of cases)
      for (const to of targets(t)) {
        const same = edges.find((e) => e.from === name && e.to === to && !e.dashed);
        if (same && label && !s.max_runs) same.label = same.label ? `${same.label}, ${label}` : label;
        else if (!same) edges.push({ from: name, to, label: s.max_runs ? `max ${s.max_runs} runs` : label });
      }
    if (s.on_max) edges.push({ from: name, to: s.on_max === "fail" || s.on_max === "stop" ? "end" : s.on_max, label: `then ${s.on_max}`, dashed: true });
  });

  // Each step takes the room of its name and kind under the dot.
  const g = new dagre.graphlib.Graph({ multigraph: true });
  g.setGraph({ rankdir: "LR", nodesep: 14, ranksep: 22 });
  g.setDefaultEdgeLabel(() => ({}));
  for (const n of names) g.setNode(n, { width: 84, height: 44 });
  edges.forEach((e, i) => g.setEdge(e.from, e.to, {}, String(i)));
  dagre.layout(g);

  return { nodes: names.map((id) => ({ id, kind: kinds[id], x: g.node(id).x, y: g.node(id).y })), edges };
}
