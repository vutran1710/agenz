// Build-time check: every value the public typings (../index.d.ts) declare exists in
// the implementation with a compatible type. Never called.

import type * as Api from "../index.js";
import type * as Impl from "./index.js";

export function assertPublicApi(impl: typeof Impl): typeof Api {
  return impl;
}
