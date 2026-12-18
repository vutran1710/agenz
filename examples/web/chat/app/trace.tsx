"use client";

import type { RunEvent } from "agenz";
import { useEffect, useRef, useState, type ReactNode } from "react";

import { DOT, type Graph } from "./graph";

const short = (v: unknown) => (typeof v === "string" ? v : JSON.stringify(v));

/** Where a run has been, from its events: each step's state, the edges taken, the edge being taken. */
function progress(events: RunEvent[]) {
  const state: Record<string, string> = {};
  const taken = new Set<string>();
  let last = "";
  let flowing = "";
  for (const e of events) {
    if (e.type === "step_started") {
      if (last && last !== e.step) taken.add((flowing = `${last}>${e.step}`));
      [state[e.step], last] = ["active", e.step];
    }
    if (e.type === "step_ended") state[e.step] = "done";
    if (e.type === "ask_pending") state[e.request.step] = "waiting";
    if (e.type === "run_ended") {
      const { status, meta } = e.result;
      // A cycle's bound (`max_runs:<step>`) ends the run from that step, by its `on_max` edge.
      if (status === "stopped" && meta.stoppedBy?.startsWith("max_runs:")) last = meta.stoppedBy.slice(9);
      if (status === "completed" || status === "stopped") {
        state.end = "done";
        taken.add(`${last}>end`);
      }
      if (status === "failed") state[last] = "failed";
      if (status !== "paused") flowing = "";
    }
  }
  return { state, taken, flowing };
}

/** The agent's graph, with the step the run is on lit up. */
function Flow({ graph, run }: { graph: Graph; run: ReturnType<typeof progress> }) {
  return (
    <div className="rounded-box bg-neutral px-2 py-3">
    <svg viewBox={`0 0 ${graph.width} ${graph.height}`} className="flow mx-auto max-h-[48vh] w-full" role="img" aria-label="The agent's steps">
      <defs>
        {["idle", "taken", "flowing"].map((m) => (
          <marker key={m} id={`arrow-${m}`} viewBox="0 0 10 10" refX="9" refY="5" markerUnits="userSpaceOnUse" markerWidth="9" markerHeight="9" orient="auto-start-reverse">
            <path d="M0,0 L10,5 L0,10 z" className={`arrow ${m}`} />
          </marker>
        ))}
      </defs>
      {graph.edges.map((e) => {
        const id = `${e.from}>${e.to}`;
        const cls = id === run.flowing ? "flowing" : run.taken.has(id) ? "taken" : "idle";
        return (
          <g key={id + e.label} className={`edge ${cls} ${e.dashed ? "dashed" : ""}`}>
            <path d={e.d} markerEnd={`url(#arrow-${cls})`} />
            {e.label && (
              <text x={e.lx} y={e.ly} textAnchor="middle" dominantBaseline="middle">
                {e.label.split("\n").map((line, i, all) => (
                  <tspan key={line} x={e.lx} dy={i === 0 ? `${-(all.length - 1) * 0.6}em` : "1.2em"}>{line}</tspan>
                ))}
              </text>
            )}
          </g>
        );
      })}
      {graph.nodes.map((n) => {
        const state = run.state[n.id] ?? "";
        return (
          <g key={n.id} className={`node ${state} ${n.id === "end" ? "end" : ""}`} transform={`translate(${n.x},${n.y})`}>
            {(state === "active" || state === "waiting") && <circle r={DOT} className="pulse" />}
            <circle r={DOT} className="dot" />
            <text y={DOT + 12} textAnchor="middle" dominantBaseline="middle" className="name">{n.id}</text>
            {n.kind && <text y={DOT + 25} textAnchor="middle" dominantBaseline="middle" className="kind">{n.kind}</text>}
          </g>
        );
      })}
    </svg>
    </div>
  );
}

/** Which step each line of the agent file belongs to: the `  name:` blocks under `steps:`. */
function stepOfLine(lines: string[]) {
  let inSteps = false;
  let step: string | undefined;
  return lines.map((line) => {
    if (/^\S/.test(line)) [inSteps, step] = [line.startsWith("steps:"), undefined];
    else if (inSteps && /^ {2}\w/.test(line)) step = line.trim().split(":")[0];
    return inSteps && line.trim() ? step : undefined;
  });
}

/** One row per event; a model's tokens join into one row. */
function eventRows(events: RunEvent[]) {
  const rows: { type: string; text: string }[] = [];
  for (const e of events) {
    if (e.type === "token" && rows.at(-1)?.type === "token") rows.at(-1)!.text += e.text;
    else
      rows.push({
        type: e.type,
        text:
          e.type === "token" ? e.text
          : e.type === "run_started" ? `run ${e.runId.slice(-8)}`
          : e.type === "step_started" ? e.step
          : e.type === "tool_called" ? `${e.tool}(${short(e.input)}) → ${short(e.output ?? e.error)}`
          : e.type === "state_updated" ? `$${e.field} = ${short(e.value)}`
          : e.type === "ask_pending" ? `${e.request.to}: ${e.request.question}`
          : e.type === "step_ended" ? `${e.step} in ${e.durationMs} ms`
          : `${e.result.status}${e.result.error ? `: ${e.result.error.message}` : ""}`,
      });
  }
  return rows;
}

/** A person the agent asks outside the chat: their tab's name, the question waiting (if any), and what the tab shows. */
export type Inbox = { name: string; waiting?: string; body: ReactNode };

/** The right column: the graph, then the agent file, the raw events, or a person's questions. */
export function Trace({ yaml, graph, events, inbox }: { yaml: string; graph: Graph; events: RunEvent[]; inbox: Inbox }) {
  const [view, setView] = useState<"yaml" | "events" | "inbox">("yaml");
  const run = progress(events);
  const lines = yaml.split("\n");
  const owners = stepOfLine(lines);
  const current = Object.keys(run.state).findLast((s) => run.state[s] === "active" || run.state[s] === "waiting");

  // On every step change, scroll the agent file to that step; keep the newest event in view.
  const currentLine = useRef<HTMLSpanElement>(null);
  const lastEvent = useRef<HTMLLIElement>(null);
  useEffect(() => {
    currentLine.current?.scrollIntoView({ block: "center", behavior: "smooth" });
  }, [current, view]);
  useEffect(() => {
    lastEvent.current?.scrollIntoView({ block: "nearest" });
  }, [events.length, view]);
  // A question for the person opens their tab; once it is answered, back to the agent file.
  useEffect(() => {
    setView((v) => (inbox.waiting ? "inbox" : v === "inbox" ? "yaml" : v));
  }, [inbox.waiting]);
  const tabs = [["yaml", "refund-desk.agent.yaml"], ["events", `events (${events.length})`], ["inbox", inbox.name]] as const;

  return (
    <section className="flex min-h-0 flex-1 flex-col gap-3 bg-base-200 p-6">
      <Flow graph={graph} run={run} />
      <div role="tablist" className="tabs tabs-box tabs-sm w-full flex-nowrap bg-base-300">
        {tabs.map(([v, text]) => (
          <button key={v} role="tab" className={`tab flex-auto whitespace-nowrap font-mono ${view === v ? "tab-active" : ""}`} onClick={() => setView(v)}>
            {text}
            {v === "inbox" && inbox.waiting && <span className="ml-2 inline-block size-2 animate-pulse rounded-full bg-primary" />}
          </button>
        ))}
      </div>
      <div className={`min-h-0 flex-1 overflow-y-auto rounded-box bg-base-100 p-3 ${view === "inbox" ? "" : "font-mono text-[0.78rem] leading-relaxed"}`}>
        {view === "inbox" ? (
          inbox.body
        ) : view === "yaml" ? (
          <pre className="whitespace-pre-wrap">
            {lines.map((line, i) => (
              <span
                key={i}
                ref={owners[i] && owners[i] === current && owners[i - 1] !== current ? currentLine : undefined}
                className={`line ${owners[i] ? (run.state[owners[i]] ?? "") : ""}`}
              >
                {line || " "}
                {"\n"}
              </span>
            ))}
          </pre>
        ) : (
          <ol>
            {eventRows(events).map((row, i) => (
              <li key={i} className={`event ${row.type}`}>
                <span className="inline-block min-w-32 opacity-60">{row.type}</span> {row.text}
              </li>
            ))}
            <li ref={lastEvent} />
          </ol>
        )}
      </div>
    </section>
  );
}
