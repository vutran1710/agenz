// Layer 2: error classes, and the conversion of the addon's JSON-message errors.

import type * as Api from "../index.js";

export class AgentError extends Error {
  readonly code: Api.AgentErrorCode;
  readonly details: Record<string, unknown>;

  constructor(code: Api.AgentErrorCode, message: string, details: Record<string, unknown> = {}) {
    super(message);
    this.name = "AgentError";
    this.code = code;
    this.details = details;
  }
}

export class LoadError extends AgentError {
  readonly origin: string | null;
  readonly diagnostics: Api.Diagnostic[];

  constructor(message: string, origin: string | null, diagnostics: Api.Diagnostic[]) {
    super("Load", message, {});
    this.name = "LoadError";
    this.origin = origin;
    this.diagnostics = diagnostics;
  }
}

export class RegistrationError extends AgentError {
  readonly agent: string;
  readonly missingTools: string[];
  readonly missingHandlers: string[];
  readonly missingGateways: string[];
  readonly missingPeople: string[];
  readonly missingChannels: string[];
  readonly unknownPeople: string[];

  constructor(message: string, fields: Api.RegistrationErrorFields) {
    super("Registration", message, {});
    this.name = "RegistrationError";
    this.agent = fields.agent;
    this.missingTools = fields.missingTools ?? [];
    this.missingHandlers = fields.missingHandlers ?? [];
    this.missingGateways = fields.missingGateways ?? [];
    this.missingPeople = fields.missingPeople ?? [];
    this.missingChannels = fields.missingChannels ?? [];
    this.unknownPeople = fields.unknownPeople ?? [];
  }
}

interface WireRegistration {
  agent: string;
  missing_tools: string[];
  missing_handlers: string[];
  missing_gateways: string[];
  missing_people: string[];
  missing_channels: string[];
  unknown_people: string[];
}

interface WireError {
  agenz: 1;
  code: Api.AgentErrorCode;
  message: string;
  origin?: string | null;
  diagnostics?: Api.Diagnostic[];
  registration?: WireRegistration;
  [key: string]: unknown;
}

function parseWire(e: unknown): WireError | undefined {
  if (!(e instanceof Error) || !e.message.startsWith("{")) return undefined;
  try {
    const v = JSON.parse(e.message) as Partial<WireError>;
    return v && v.agenz === 1 && typeof v.code === "string" ? (v as WireError) : undefined;
  } catch {
    return undefined;
  }
}

/** The public error for an error thrown by the addon (other errors are returned as is). */
export function convertError(e: unknown): unknown {
  const w = parseWire(e);
  if (!w) return e;
  const { agenz: _v, code, message, origin, diagnostics, registration, ...details } = w;
  switch (code) {
    case "Load":
      return new LoadError(message, origin ?? null, diagnostics ?? []);
    case "Registration": {
      const r = registration;
      return new RegistrationError(message, {
        agent: r?.agent ?? "",
        missingTools: r?.missing_tools,
        missingHandlers: r?.missing_handlers,
        missingGateways: r?.missing_gateways,
        missingPeople: r?.missing_people,
        missingChannels: r?.missing_channels,
        unknownPeople: r?.unknown_people,
      });
    }
    default:
      return new AgentError(code, message, details);
  }
}

/** Call into the addon synchronously, converting its errors. */
export function sync<T>(f: () => T): T {
  try {
    return f();
  } catch (e) {
    throw convertError(e);
  }
}

/** Await a call into the addon, converting its errors. */
export async function wait<T>(f: () => Promise<T>): Promise<T> {
  try {
    return await f();
  } catch (e) {
    throw convertError(e);
  }
}

/** `JSON.stringify` for values going into the core; failures are `InvalidInput`. */
export function toJson(value: unknown, what: string): string {
  try {
    const s = JSON.stringify(value);
    return s === undefined ? "null" : s;
  } catch (e) {
    throw new AgentError("InvalidInput", `${what} is not JSON-serializable: ${errorMessage(e)}`);
  }
}

export function errorMessage(e: unknown): string {
  if (e instanceof Error) return e.message || e.name;
  try {
    return typeof e === "string" ? e : String(e);
  } catch {
    return "unknown error";
  }
}
