import dagre from "@dagrejs/dagre";
import { parse } from "yaml";

/** A step's box: as wide as its label, its dot at the top, centred. */
export const [W, H, DOT] = [80, 62, 9];

type Point = { x: number; y: number };
/** A step, placed by dagre: (x, y) is its box's top left corner. */
export type GraphNode = { id: string; kind: string; x: number; y: number };
/** A `next:` edge, cases that lead to the same step sharing one; `points` is dagre's route. */
export type GraphEdge = { from: string; to: string; label?: string; dashed?: boolean; points: Point[] };
/** What the view frames: every step and every edge's route. */
export type Bounds = { x: number; y: number; width: number; height: number };
export type Graph = { nodes: GraphNode[]; edges: GraphEdge[]; bounds: Bounds };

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
  const edges: Omit<GraphEdge, "points">[] = [];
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

  // dagre places each step and routes every edge around the others. To dagre a step is a
  // box centred on its dot, tall enough for the name and kind under it (the half above
  // is room for edges); a route then starts and ends on the dots.
  const g = new dagre.graphlib.Graph({ multigraph: true });
  g.setGraph({ rankdir: "LR", nodesep: 4, ranksep: 18, edgesep: 14 });
  g.setDefaultEdgeLabel(() => ({}));
  for (const n of names) g.setNode(n, { width: W, height: 2 * (H - DOT) });
  edges.forEach((e, i) => g.setEdge(e.from, e.to, {}, String(i)));
  dagre.layout(g);

  const dot = (id: string) => g.node(id);
  const nodes = names.map((id) => ({ id, kind: kinds[id], x: g.node(id).x - W / 2, y: g.node(id).y - DOT }));
  const routed = edges.map((e, i) => {
    const route = g.edge({ v: e.from, w: e.to, name: String(i) }).points ?? [];
    const [a, b] = [dot(e.from), dot(e.to)];
    return { ...e, points: [{ x: a.x + DOT, y: a.y }, ...route.slice(1, -1), { x: b.x - DOT - 2, y: b.y }] };
  });
  const xs = [...nodes.flatMap((n) => [n.x, n.x + W]), ...routed.flatMap((e) => e.points.map((p) => p.x))];
  const ys = [...nodes.flatMap((n) => [n.y, n.y + H]), ...routed.flatMap((e) => e.points.map((p) => p.y))];
  const [x, y] = [Math.min(...xs), Math.min(...ys)];
  return { nodes, edges: routed, bounds: { x, y, width: Math.max(...xs) - x, height: Math.max(...ys) - y } };
}
