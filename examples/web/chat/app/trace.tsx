"use client";

import { yaml as yamlLanguage } from "@codemirror/lang-yaml";
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { lintGutter, setDiagnostics } from "@codemirror/lint";
import { tags } from "@lezer/highlight";
import CodeMirror, { Decoration, EditorView, StateEffect, StateField, type Range, type ReactCodeMirrorRef } from "@uiw/react-codemirror";
import type { Diagnostic, RunEvent } from "agenz";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";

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
            <text y={DOT + 15} textAnchor="middle" dominantBaseline="middle" className="name">{n.id}</text>
            {n.kind.split("\n").map((line, i) => (
              <text key={i} y={DOT + 30 + i * 13} textAnchor="middle" dominantBaseline="middle" className="kind">{line}</text>
            ))}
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

// The agent file's colours: keys black, text dark red, comments grey.
const colours = HighlightStyle.define([
  { tag: [tags.propertyName, tags.definition(tags.propertyName)], color: "#000", fontWeight: "600" },
  { tag: [tags.string, tags.special(tags.string), tags.content], color: "#861316" },
  { tag: [tags.number, tags.bool, tags.null, tags.keyword], color: "#5c0b0f" },
  { tag: tags.comment, color: "#8a8a8a" },
  { tag: [tags.punctuation, tags.separator, tags.squareBracket, tags.brace], color: "#6b6b6b" },
]);
const look = EditorView.theme({
  "&": { fontSize: "0.78rem", backgroundColor: "transparent", height: "100%" },
  ".cm-scroller": { fontFamily: "var(--font-mono)", lineHeight: "1.6" },
  ".cm-gutters": { backgroundColor: "transparent", border: "none", color: "#9a9a9a" },
  "&.cm-focused": { outline: "none" },
});

// Each step's lines in the step's state (.line.active, .waiting, .done, .failed).
const setStates = StateEffect.define<Range<Decoration>[]>();
const stepStates = StateField.define({
  create: () => Decoration.none,
  update: (lines, tr) => tr.effects.reduce((d, e) => (e.is(setStates) ? Decoration.set(e.value, true) : d), lines.map(tr.changes)),
  provide: (f) => EditorView.decorations.from(f),
});
const extensions = [yamlLanguage(), syntaxHighlighting(colours), stepStates, look, EditorView.lineWrapping, lintGutter()];

/** The agent file as you edit it, and what saving it does. */
export type Editing = {
  draft: string;
  setDraft: (yaml: string) => void;
  /** No run going: the file can change. */
  open: boolean;
  /** The draft differs from the file the chat runs. */
  unsaved: boolean;
  /** The file the chat runs differs from the one the demo ships. */
  changed: boolean;
  saving: boolean;
  /** What the last save found wrong with the draft. */
  diagnostics: Diagnostic[];
  save: () => void;
  reset: () => void;
};

/** Where in the file a diagnostic points: its span, else the line its path starts on. */
function placed(doc: EditorView["state"]["doc"], d: Diagnostic) {
  const lineOf = (n: number) => doc.line(Math.min(Math.max(n, 1), doc.lines));
  if (d.span) {
    const from = lineOf(d.span.line).from + d.span.col - 1;
    return { from, to: Math.min(from + Math.max(d.span.len, 1), doc.length) };
  }
  const top = d.path.split(".")[0];
  const at = doc.toString().split("\n").findIndex((l) => l.startsWith(`${top}:`));
  const line = lineOf(at + 1);
  return { from: line.from, to: line.to };
}

/** The agent file: YAML colours, folding, each step's lines in its state, what saving found. */
function AgentFile({ edit, owners, state, current }: { edit: Editing; owners: (string | undefined)[]; state: Record<string, string>; current?: string }) {
  const editor = useRef<ReactCodeMirrorRef>(null);
  useEffect(() => {
    const view = editor.current?.view;
    if (!view) return;
    const found = edit.diagnostics.map((d) => ({ ...placed(view.state.doc, d), severity: d.level, message: d.message, source: d.code }));
    view.dispatch(setDiagnostics(view.state, found));
  }, [edit.diagnostics]);
  const states = JSON.stringify(state);
  useEffect(() => {
    const view = editor.current?.view;
    if (!view) return;
    const line = (i: number) => view.state.doc.line(i + 1).from;
    const marks = owners.flatMap((o, i) => (o && state[o] ? [Decoration.line({ class: `line ${state[o]}` }).range(line(i))] : []));
    view.dispatch({ effects: setStates.of(marks) });
  }, [states]); // eslint-disable-line react-hooks/exhaustive-deps
  // On every step change, scroll the file to that step.
  useEffect(() => {
    const view = editor.current?.view;
    const first = current ? owners.indexOf(current) : -1;
    if (view && first >= 0) view.dispatch({ effects: EditorView.scrollIntoView(view.state.doc.line(first + 1).from, { y: "center" }) });
  }, [current, owners]);
  return (
    <CodeMirror
      ref={editor}
      value={edit.draft}
      onChange={edit.setDraft}
      editable={edit.open}
      readOnly={!edit.open}
      theme="light"
      height="100%"
      className="h-full"
      extensions={extensions}
      basicSetup={{ lineNumbers: false, foldGutter: true, highlightActiveLine: false, highlightActiveLineGutter: false, highlightSelectionMatches: false }}
    />
  );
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
          : e.type === "said" ? `→ ${e.to}: ${e.message}`
          : e.type === "step_ended" ? `${e.step} in ${e.durationMs} ms`
          : `${e.result.status}${e.result.error ? `: ${e.result.error.message}` : ""}`,
      });
  }
  return rows;
}

/** A person the agent asks outside the chat: their tab's name, the question waiting (if any), and what the tab shows. */
export type Inbox = { name: string; waiting?: string; body: ReactNode };

/** The right column: the graph, then the agent file, the raw events, or a person's questions. */
/** Under the file: what the chat runs, what saving found, and the buttons. */
function SaveBar({ edit }: { edit: Editing }) {
  const errors = edit.diagnostics.filter((d) => d.level === "error");
  const status =
    !edit.open ? "Locked while a run is going. Finish or answer it to edit."
    : errors.length ? `${errors.length} error${errors.length > 1 ? "s" : ""}: ${errors[0].message}. The chat waits for a file that loads.`
    : edit.unsaved ? "Unsaved. Save (⌘S) to check the file and chat with it."
    : edit.changed ? "Saved. The chat runs your version."
    : "Edit the agent, then save (⌘S) to chat with your version.";
  return (
    <div className="flex items-center gap-2 border-t border-base-300 px-3 pt-2">
      <p className={`min-w-0 flex-1 truncate text-sm ${errors.length ? "text-error" : "opacity-70"}`} title={status}>{status}</p>
      {(edit.changed || edit.unsaved) && <button className="btn btn-ghost btn-xs" disabled={!edit.open} onClick={edit.reset}>Reset</button>}
      <button className="btn btn-primary btn-xs" disabled={!edit.open || !edit.unsaved || edit.saving} onClick={edit.save}>
        {edit.saving ? <span className="loading loading-spinner loading-xs" /> : "Save"}
      </button>
    </div>
  );
}

export function Trace({ edit, graph, events, inbox }: { edit: Editing; graph: Graph; events: RunEvent[]; inbox: Inbox }) {
  const yaml = edit.draft;
  const [view, setView] = useState<"yaml" | "events" | "inbox">("yaml");
  const run = progress(events);
  const owners = useMemo(() => stepOfLine(yaml.split("\n")), [yaml]);
  const current = Object.keys(run.state).findLast((s) => run.state[s] === "active" || run.state[s] === "waiting");

  // Keep the newest event in view.
  const lastEvent = useRef<HTMLLIElement>(null);
  useEffect(() => {
    lastEvent.current?.scrollIntoView({ block: "nearest" });
  }, [events.length, view]);
  // A question for the person opens their tab; once it is answered, back to the agent file.
  useEffect(() => {
    setView((v) => (inbox.waiting ? "inbox" : v === "inbox" ? "yaml" : v));
  }, [inbox.waiting]);
  const tabs = [["yaml", `refund-desk.agent.yaml${edit.unsaved ? " •" : ""}`], ["events", `events (${events.length})`], ["inbox", inbox.name]] as const;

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
      <div className={`min-h-0 flex-1 rounded-box bg-base-100 ${view === "yaml" ? "flex flex-col overflow-hidden py-2" : "overflow-y-auto p-3"} ${view === "events" ? "font-mono text-[0.78rem] leading-relaxed" : ""}`}>
        {view === "inbox" ? (
          inbox.body
        ) : view === "yaml" ? (
          <>
            <div className="min-h-0 flex-1">
              <AgentFile edit={edit} owners={owners} state={run.state} current={current} />
            </div>
            <SaveBar edit={edit} />
          </>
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
