// denrei push gateway: a Cloudflare Worker that forwards APNs pushes for bound tokens
// (docs/spec/04-transport.md#push-gateway).

import type { Env } from "./config";
import { defaultDeps, handle } from "./handlers";

export { BindLimiter } from "./limits";
export { HostRoom } from "./room";

export default {
  fetch(req, env, ctx) {
    return handle(req, env, defaultDeps(env, ctx.exports.BindLimiter, ctx.exports.HostRoom));
  },
} satisfies ExportedHandler<Env>;
