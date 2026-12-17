// JSON helpers for the route handlers, and the HTTP status of each error code.

import { AgentError } from "agenz";

import { WorkerError } from "./agent-worker";

const STATUS: Record<string, number> = {
  InvalidInput: 400,
  InvalidAnswer: 400,
  BadRequest: 400,
  UnknownRun: 404,
  InvalidRunId: 404, // a malformed id names no run
  NotPaused: 409, // includes losing a resume race: the winner claimed the run first
  WrongAgent: 409,
  IncompatibleCheckpoint: 409,
  Store: 503,
  WorkerDied: 503,
};

export function json(body: unknown, status = 200): Response {
  return Response.json(body, { status, headers: { "cache-control": "no-store" } });
}

/** An error response: `{ error: { code, message, details }, nextPid }` with the code's status. */
export function errorResponse(e: unknown, extra: Record<string, unknown> = {}): Response {
  const known = e instanceof WorkerError || e instanceof AgentError;
  const code = known ? e.code : "Internal";
  const message = e instanceof Error ? e.message : String(e);
  const details = known ? e.details : {};
  if (!known) console.error(e);
  return json({ error: { code, message, details }, nextPid: process.pid, ...extra }, STATUS[code] ?? 500);
}

export class BadRequest extends WorkerError {
  constructor(message: string) {
    super("BadRequest", message);
  }
}

/** The request body as a JSON object, or BadRequest. */
export async function body(req: Request): Promise<Record<string, unknown>> {
  let v: unknown;
  try {
    v = await req.json();
  } catch {
    throw new BadRequest("the body must be JSON");
  }
  if (!v || typeof v !== "object" || Array.isArray(v)) throw new BadRequest("the body must be a JSON object");
  return v as Record<string, unknown>;
}

/** `{ order_id, message }` from a run request body. */
export async function runInput(req: Request): Promise<{ order_id: string; message: string }> {
  const { order_id, message } = await body(req);
  if (typeof order_id !== "string" || typeof message !== "string") {
    throw new BadRequest("expected { order_id: string, message: string }");
  }
  return { order_id, message };
}
