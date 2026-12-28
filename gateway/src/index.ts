// denrei gateway: a Cloudflare Worker that relays devices' sealed requests to the hosts that
// granted them, and hands hosts' notifications to APNs (docs/spec/04-transport.md).

import type { Env } from "./config";
import { defaultDeps, handle } from "./handlers";

export { HostRoom } from "./room";

export default {
  fetch(req, env, ctx) {
    return handle(req, env, defaultDeps(env, ctx.exports.HostRoom));
  },
} satisfies ExportedHandler<Env>;
