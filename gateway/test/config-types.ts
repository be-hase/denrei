// Type check only (tsc): the bindings that cloudflare.config.ts declares are the Env that the
// Worker reads, with the same names.

import type { InferEnv, UnwrapConfig } from "cf/config";
import type config from "../cloudflare.config.ts";
import type { Env } from "../src/config";

type Declared = InferEnv<UnwrapConfig<typeof config>["worker"]>;
type SameKeys = [keyof Declared] extends [keyof Env] ? ([keyof Env] extends [keyof Declared] ? true : false) : false;

export const declaredIsEnv = (d: Declared): Env => d;
export const sameKeys: SameKeys = true;
