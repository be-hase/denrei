// rca relay: a Cloudflare Worker that forwards end-to-end encrypted frames between one
// host's daemon and its devices. See docs/spec/04-transport.md.

import { decodeId } from "./crypto";
import type { Env } from "./room";

export { HostRoom } from "./room";

const ROUTES: [RegExp, "host" | "device" | "pair"][] = [
  [/^\/v1\/hosts\/([a-z2-7]{26})\/connect$/, "host"],
  [/^\/v1\/hosts\/([a-z2-7]{26})\/devices\/([a-z2-7]{26})\/connect$/, "device"],
  [/^\/v1\/hosts\/([a-z2-7]{26})\/pair$/, "pair"],
];

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/v1/healthz") return new Response("ok\n");
    if (request.method !== "GET") return new Response("method not allowed\n", { status: 405 });
    for (const [re, role] of ROUTES) {
      const m = re.exec(url.pathname);
      if (!m) continue;
      const [host, device] = [m[1], m[2]];
      if (!decodeId(host) || (device !== undefined && !decodeId(device))) break;
      // Fail closed: a relay serves only the hosts it is configured for ("*" for any,
      // meant for local development).
      const allowed = (env.RCA_HOSTS ?? "").split(",").map((s) => s.trim()).filter(Boolean);
      if (allowed.length === 0) return new Response("relay not configured: set RCA_HOSTS\n", { status: 403 });
      if (!allowed.includes("*") && !allowed.includes(host)) return new Response("unknown host\n", { status: 403 });
      const target = new URL("https://room/connect");
      target.searchParams.set("role", role);
      target.searchParams.set("host", host);
      if (device) target.searchParams.set("device", device);
      const stub = env.HOST_ROOM.get(env.HOST_ROOM.idFromName(host));
      return stub.fetch(new Request(target, request));
    }
    return new Response("not found\n", { status: 404 });
  },
} satisfies ExportedHandler<Env>;
