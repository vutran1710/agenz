// Tests load the built package through Node's own `require`, exactly as a user would
// (`npm run build` first): ../index.js -> dist/ -> native/agenz.<platform>.node.

import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";

const require = createRequire(import.meta.url);

export const sdk: typeof import("../index.js") = require("../index.js");

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "agenz-node-"));

/** A fresh temporary directory. */
export function tempDir(): string {
  return fs.mkdtempSync(path.join(dir, "case-"));
}

/** Write an agent file into the temporary directory and return its path. */
export function writeAgent(name: string, yaml: string): string {
  const p = path.join(dir, `${name}.agenz.yaml`);
  fs.writeFileSync(p, yaml);
  return p;
}

export function deferred<T = void>(): { promise: Promise<T>; resolve: (v: T) => void } {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => (resolve = r));
  return { promise, resolve };
}

export const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

/** Resolves when `signal` aborts (or after `ms`, with "late"). */
export function abortedOrLate(signal: AbortSignal, ms: number): Promise<"aborted" | "late"> {
  return new Promise((resolve) => {
    const t = setTimeout(() => resolve("late"), ms);
    signal.addEventListener("abort", () => {
      clearTimeout(t);
      resolve("aborted");
    });
  });
}
