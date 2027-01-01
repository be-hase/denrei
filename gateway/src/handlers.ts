// The gateway's endpoints (docs/spec/04-transport.md#relay).

import { fromUtf8, unb64url } from "./bytes";
import { type Config, type Env, loadConfig, loadNotify } from "./config";
import { p256PublicKey } from "./crypto";
import { Refusal, forbidden, malformed, tooLarge } from "./errors";
import { type ClientLimits, NOTIFY_LIMIT, clientLimits, counterName, ipKey } from "./limits";
import { type NotifyConfig, NotSetUp, checkNotify, deliver } from "./notify";
import { checkRelay, roomName } from "./relay";
import type { HostRoom } from "./room";

/** The largest request body: a relay request's 6 KiB message, base64url again in the signed body. */
export const MAX_BODY = 12 * 1024;

export interface Deps {
  /** Unix time in seconds. */
  now(): number;
  /** Every POST and host connection per client IP, before anything of it is checked. */
  clientLimits: ClientLimits;
  log(entry: Record<string, unknown>): void;
  /** Asks APNs and Google. */
  fetch: typeof fetch;
  /** The hosts' relay objects. */
  rooms: DurableObjectNamespace<HostRoom>;
}

export function defaultDeps(env: Env, rooms: DurableObjectNamespace<HostRoom>): Deps {
  return {
    rooms,
    now: () => Math.floor(Date.now() / 1000),
    clientLimits: clientLimits(env.CLIENT_IP_LIMITER),
    log: (entry) => console.log(JSON.stringify(entry)),
    fetch: (...args) => fetch(...args),
  };
}

function json(status: number, value: unknown, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json", ...headers },
  });
}

/** Reads a request body of at most `max` bytes, as UTF-8. */
async function readBody(req: Request, max = MAX_BODY): Promise<string> {
  const over = `request body over ${max / 1024} KiB`;
  const declared = req.headers.get("content-length");
  if (declared !== null && Number(declared) > max) throw tooLarge(over);
  if (req.body === null) return "";
  const reader = req.body.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > max) {
      await reader.cancel();
      throw tooLarge(over);
    }
    chunks.push(value);
  }
  const all = new Uint8Array(size);
  let at = 0;
  for (const c of chunks) {
    all.set(c, at);
    at += c.byteLength;
  }
  try {
    return fromUtf8(all);
  } catch {
    throw malformed("request body: not UTF-8");
  }
}

/** Logged facts about one request; never keys, grants, addresses, tokens or messages. */
type Facts = Record<string, unknown>;

export async function handle(req: Request, env: Env, deps: Deps): Promise<Response> {
  const path = new URL(req.url).pathname;
  const facts: Facts = { path };
  const routes: Record<string, (cfg: Config) => Promise<Response>> = {
    "/v1/relay": async () => relay(await readBody(req), deps),
    "/v1/notify": async (cfg) => notify(await readBody(req), env, cfg, deps, facts),
  };

  if (path === "/v1/healthz") {
    if (req.method !== "GET" && req.method !== "HEAD") return json(405, { error: "method" });
    return new Response("ok", { headers: { "content-type": "text/plain" } });
  }
  if (path === "/v1/host") return answer(facts, deps, () => hostSocket(req, env, deps, facts));
  const route = routes[path];
  if (route === undefined) return json(404, { error: "not found" });
  if (req.method !== "POST") return json(405, { error: "method" }, { allow: "POST" });

  return answer(facts, deps, async () => {
    // Every POST counts against its client IP's limit first, so a request beyond it is
    // refused before its body is read or any signature is checked.
    const cfg = await counted(req, env, deps, facts);
    return route(cfg);
  });
}

/** The configuration, once the request is counted against its client IP's limit and within it. */
async function counted(req: Request, env: Env, deps: Deps, facts: Facts): Promise<Config> {
  let cfg: Config;
  try {
    cfg = await loadConfig(env);
  } catch (e) {
    facts.config = e instanceof Error ? e.message : String(e);
    throw new Refusal(500, "misconfigured");
  }
  const ip = await ipKey(cfg.limitKey, req.headers.get("cf-connecting-ip") ?? "unknown");
  const verdict = await deps.clientLimits.take(ip);
  if (!verdict.ok) throw new Refusal(429, "rate limited", verdict.retryAfter);
  return cfg;
}

/** What `f` answers, or the answer to what it refuses; logged with `facts`. */
async function answer(facts: Facts, deps: Deps, f: () => Promise<Response>): Promise<Response> {
  let res: Response;
  try {
    res = await f();
  } catch (e) {
    if (e instanceof Refusal) {
      facts.reason = e.reason;
      const headers: Record<string, string> =
        e.retryAfter !== undefined ? { "retry-after": String(e.retryAfter) } : {};
      res = json(e.status, { error: e.reason }, headers);
    } else {
      facts.reason = e instanceof Error ? e.message : String(e);
      res = json(500, { error: "internal" });
    }
  }
  facts.status = res.status;
  deps.log(facts);
  return res;
}

/**
 * `GET /v1/host?key=…`: the host's daemon opens its relay connection. The host object
 * challenges it for the key; only the client's limit and the key's form are checked here.
 */
async function hostSocket(req: Request, env: Env, deps: Deps, facts: Facts): Promise<Response> {
  if (req.method !== "GET") return json(405, { error: "method" }, { allow: "GET" });
  if (req.headers.get("upgrade")?.toLowerCase() !== "websocket") return json(426, { error: "expected a WebSocket" });
  // Counted with the POSTs, before the key is looked at: each connection can wake a host's object.
  await counted(req, env, deps, facts);
  const key = new URL(req.url).searchParams.get("key");
  const raw = key === null ? null : unb64url(key);
  if (key === null || raw === null || (await p256PublicKey(raw)) === null) return json(400, { error: "key" });
  return deps.rooms.get(deps.rooms.idFromName(roomName(key))).fetch(req);
}

/** `POST /v1/relay`: a granted sender's sealed message, forwarded to its host. */
async function relay(text: string, deps: Deps): Promise<Response> {
  const r = await checkRelay(text, deps.now());
  const answer = await deps.rooms.get(deps.rooms.idFromName(roomName(r.host))).relay(r);
  const retry = answer.body.retry_after;
  return json(answer.status, answer.body, typeof retry === "number" ? { "retry-after": String(retry) } : {});
}

/** `POST /v1/notify`: a host's request to notify a device that gave it its address. */
async function notify(text: string, env: Env, cfg: Config, deps: Deps, facts: Facts): Promise<Response> {
  let config: NotifyConfig;
  try {
    config = await loadNotify(env);
  } catch (e) {
    facts.config = e instanceof Error ? e.message : String(e);
    throw new Refusal(500, "misconfigured");
  }
  const now = deps.now();
  const n = await checkNotify(text, now);
  if (!config.apps.includes(n.app)) throw forbidden("app");
  const take = async (what: "host" | "token", value: string) => {
    const { success } = await env.NOTIFY_LIMITER.limit({ key: await counterName(cfg.limitKey, what, value) });
    if (!success) throw new Refusal(429, "rate limited", NOTIFY_LIMIT.period);
  };
  await take("host", n.host);
  facts.service = n.service.name;
  const r = await deliver(n, config, now, deps.fetch, (token) => take("token", token)).catch((e: unknown) => {
    if (!(e instanceof NotSetUp)) throw e;
    facts.config = e.message;
    throw new Refusal(500, "misconfigured");
  });
  switch (r.is) {
    case "sent":
      return json(200, { sent: true });
    case "gone":
      facts.push = r.reason;
      return json(410, { error: "gone" });
    case "later":
      facts.push = r.reason;
      return json(503, { error: "push service", retry_after: r.retryAfter }, { "retry-after": String(r.retryAfter) });
    case "refused":
      facts.push = r.reason;
      throw new Refusal(500, "misconfigured");
  }
}
