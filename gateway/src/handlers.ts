// The gateway's endpoints (docs/spec/04-transport.md#push-gateway).

import { type ApnsResult, sendApns, uuid } from "./apns";
import { b64url, fromUtf8, unb64url, utf8 } from "./bytes";
import {
  BINDING_LIFETIME,
  CTX_ADDRESS,
  CTX_BINDING,
  CTX_REQUEST,
  challengeInput,
  childMessage,
  confirmMessage,
  renewMessage,
  signedBytes,
} from "./canonical";
import { type Config, type Env, loadConfig } from "./config";
import { hmac, hmacVerify, p256PublicKey, p256Verify } from "./crypto";
import { Refusal, forbidden, malformed, tooLarge } from "./errors";
import {
  type BindLimiter,
  type BindLimits,
  type ClientLimits,
  type PushLimits,
  bindLimits,
  clientLimits,
  ipKey,
  pushLimits,
  renewalKey,
  tokenKey,
} from "./limits";
import {
  type App,
  type BindingBody,
  CHALLENGE_APPS,
  CHILD_APPS,
  type Signed,
  bindingJson,
  decodeBody,
  parseJson,
  readAddress,
  readApp,
  readBinding,
  readKey,
  readRequest,
  readSigned,
  readToken,
} from "./objects";
import { type ApnsPlan, MAX_PAYLOAD, bindingTopic, challengePlan, checkCombination, planPush } from "./payloads";
import { checkRelay, roomName } from "./relay";
import type { HostRoom } from "./room";

/** The largest request body, in bytes. */
export const MAX_BODY = 8 * 1024;
/** The largest relay request body: a 6 KiB message, base64url again in the signed body. */
export const MAX_RELAY_BODY = 12 * 1024;
/** How long a challenge, and a renewal's `t`, stay valid: less than 10 minutes. */
export const CHALLENGE_LIFETIME = 600;
/** How far ahead a push request's `expires` may be. */
export const MAX_EXPIRY = 600;
/**
 * Clock difference tolerated between the gateway and the apps, in seconds, for times that
 * should be in the past or at most a fixed time ahead.
 */
export const CLOCK_SKEW = 60;

export interface Deps {
  /** Unix time in seconds. */
  now(): number;
  /** Fetches from APNs. */
  fetch: typeof fetch;
  bindLimits: BindLimits;
  pushLimits: PushLimits;
  /** Every POST per client IP, before its body is read. */
  clientLimits: ClientLimits;
  log(entry: Record<string, unknown>): void;
  /** The hosts' relay objects. */
  rooms: DurableObjectNamespace<HostRoom>;
}

export function defaultDeps(
  env: Env,
  counters: DurableObjectNamespace<BindLimiter>,
  rooms: DurableObjectNamespace<HostRoom>,
): Deps {
  return {
    rooms,
    now: () => Math.floor(Date.now() / 1000),
    fetch: (input, init) => fetch(input, init),
    bindLimits: bindLimits(counters, env.BIND_IP_LIMITER),
    pushLimits: pushLimits(env.PUSH_LIMITER),
    clientLimits: clientLimits(env.CLIENT_IP_LIMITER),
    log: (entry) => console.log(JSON.stringify(entry)),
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

/** Logged facts about one request; never tokens, keys or payloads. */
type Facts = Record<string, unknown>;

export async function handle(req: Request, env: Env, deps: Deps): Promise<Response> {
  const path = new URL(req.url).pathname;
  const facts: Facts = { path };
  const routes: Record<string, (cfg: Config, ip: string) => Promise<Response>> = {
    "/v1/bind": async (cfg, ip) => bind(await readBody(req), ip, cfg, deps, facts),
    "/v1/bind/confirm": async (cfg) => confirm(await readBody(req), cfg, deps),
    "/v1/bind/child": async (cfg) => child(await readBody(req), cfg, deps),
    "/v1/push": async (cfg) => push(await readBody(req), cfg, deps, facts),
    "/v1/relay": async () => relay(await readBody(req, MAX_RELAY_BODY), deps),
  };

  if (path === "/v1/healthz") {
    if (req.method !== "GET" && req.method !== "HEAD") return json(405, { error: "method" });
    return new Response("ok", { headers: { "content-type": "text/plain" } });
  }
  if (path === "/v1/host") return hostSocket(req, deps, facts);
  const route = routes[path];
  if (route === undefined) return json(404, { error: "not found" });
  if (req.method !== "POST") return json(405, { error: "method" }, { allow: "POST" });

  let res: Response;
  try {
    let cfg: Config;
    try {
      cfg = await loadConfig(env);
    } catch (e) {
      facts.config = e instanceof Error ? e.message : String(e);
      throw new Refusal(500, "misconfigured");
    }
    // Every POST counts against its client IP's limit first, so a request beyond it is
    // refused before its body is read or any signature is checked.
    const ip = await ipKey(cfg.gateway.limitKey, req.headers.get("cf-connecting-ip") ?? "unknown");
    const verdict = await deps.clientLimits.take(ip);
    if (!verdict.ok) throw new Refusal(429, "rate limited", verdict.retryAfter);
    res = await route(cfg, ip);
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

/** Turns an APNs result into the gateway's response. */
function answer(result: ApnsResult, ok: Response, facts: Facts): Response {
  if (result.ok) return ok;
  facts.apns = result.status;
  facts.apnsReason = result.reason;
  if (result.unregistered) return json(410, { error: "Unregistered" });
  return json(502, { error: "APNs", reason: result.reason });
}

/** APNs answers that are about the token, which a stranger mustn't learn from a bind. */
function aboutTheToken(r: { status: number; reason: string }): boolean {
  if (r.status === 410) return true;
  if (r.status === 400) return r.reason === "BadDeviceToken" || r.reason === "DeviceTokenNotForTopic";
  // Too many pushes to this token; TooManyProviderTokenUpdates is about the gateway.
  if (r.status === 429) return r.reason === "TooManyRequests";
  return false;
}

/**
 * The answer to an unauthenticated bind, which mustn't tell a stranger whether a token is
 * valid: `202` when APNs's answer is about the token, `502` for anything else (no answer,
 * a `5xx`, or a problem with the gateway's own request or credentials). The APNs reason
 * goes to the logs.
 */
function answerChallenge(result: ApnsResult, ok: Response, facts: Facts): Response {
  if (result.ok) return ok;
  facts.apns = result.status;
  facts.apnsReason = result.reason;
  return aboutTheToken(result) ? ok : json(502, { error: "APNs" });
}

function deliver(
  cfg: Config,
  deps: Deps,
  token: string,
  plan: ApnsPlan,
  expiration: number,
  options: { collapseId?: string; apnsId?: string } = {},
): Promise<ApnsResult> {
  const payload = JSON.stringify(plan.payload);
  if (utf8(payload).length > MAX_PAYLOAD) throw tooLarge("APNs payload over 4096 bytes");
  return sendApns(deps.fetch, cfg.environment, cfg.apns, deps.now(), {
    token,
    plan,
    payload,
    expiration,
    ...options,
  });
}

async function ownerKey(owner: string, what: string): Promise<CryptoKey> {
  const key = await p256PublicKey(unb64url(owner)!);
  if (key === null) throw malformed(`${what}: not a P-256 public key`);
  return key;
}

function sigBytes(s: string, what: string): Uint8Array {
  const sig = unb64url(s);
  if (sig === null) throw malformed(`${what}: not base64url`);
  return sig;
}

/** Checks the gateway's own signature on a binding, then reads it. */
async function openBinding(cfg: Config, b: Signed): Promise<BindingBody> {
  const sig = sigBytes(b.sig, "binding.sig");
  if (!(await cfg.gateway.verify(signedBytes(CTX_BINDING, b.body), sig))) {
    throw forbidden("binding signature");
  }
  return readBinding(decodeBody(b, "binding"));
}

/** Whether `t`, a time that should have just passed, is fresh. */
function fresh(t: number, now: number): boolean {
  return t <= now + CLOCK_SKEW && now - t < CHALLENGE_LIFETIME;
}

interface BindFields {
  token: string;
  app: App;
  owner: string;
  key: CryptoKey;
  env: string;
  topic: string;
}

async function bindFields(o: Record<string, unknown>, cfg: Config, what: string): Promise<BindFields> {
  const token = readToken(o, what);
  const app = readApp(o, what);
  if (!CHALLENGE_APPS.includes(app)) {
    throw malformed(`${what}.app: Live Activity tokens can't receive a challenge`);
  }
  const owner = readKey(o, "owner", what);
  return {
    token,
    app,
    owner,
    key: await ownerKey(owner, `${what}.owner`),
    env: cfg.environment,
    topic: bindingTopic(app, cfg.topics),
  };
}

/** Checks a renewal and returns the message its owner signed. */
async function checkRenewal(
  v: unknown,
  f: BindFields,
  cfg: Config,
  now: number,
): Promise<{ message: Uint8Array; t: number }> {
  if (typeof v !== "object" || v === null || Array.isArray(v)) throw malformed("renew: not an object");
  const r = v as Record<string, unknown>;
  const signed = readSigned(r.binding, "renew.binding");
  const t = r.t;
  if (typeof t !== "number" || !Number.isSafeInteger(t) || t < 0) throw malformed("renew.t: not a Unix time");
  if (typeof r.sig !== "string") throw malformed("renew.sig: not a string");
  const sig = sigBytes(r.sig, "renew.sig");

  const b = await openBinding(cfg, signed);
  if (
    b.token !== f.token ||
    b.app !== f.app ||
    b.owner !== f.owner ||
    b.env !== f.env ||
    b.topic !== f.topic
  ) {
    throw forbidden("renew.binding: for another token, app or owner");
  }
  if (now >= b.expires) throw forbidden("renew.binding: expired");
  if (!fresh(t, now)) throw forbidden("renew.t: not fresh");
  const message = renewMessage(signed.sig, t);
  if (!(await p256Verify(f.key, message, sig))) throw forbidden("renew signature");
  return { message, t };
}

/** `POST /v1/bind`: pushes a challenge to the token. `ip` names the client IP's counters. */
async function bind(text: string, ip: string, cfg: Config, deps: Deps, facts: Facts): Promise<Response> {
  const o = parseJson(text, "bind");
  const f = await bindFields(o, cfg, "bind");
  const now = deps.now();
  const tk = await tokenKey(cfg.gateway.limitKey, f.env, f.topic, f.token);

  const renewal = o.renew === undefined ? undefined : await checkRenewal(o.renew, f, cfg, now);
  if (renewal !== undefined) {
    facts.renewal = true;
    // The renewal is named by the message its owner signed, not by the signature, which
    // has two valid forms.
    const key = await renewalKey(cfg.gateway.limitKey, renewal.message);
    const verdict = await deps.bindLimits.renewal(tk, key, renewal.t);
    if (verdict.stale) throw forbidden("renew.t: not fresh");
    if (verdict.replay) throw forbidden("renewal already used");
    if (!verdict.ok) throw new Refusal(429, "rate limited", verdict.retryAfter);
  } else {
    const verdict = await deps.bindLimits.challenge(tk, ip, now);
    if (!verdict.ok) throw new Refusal(429, "rate limited", verdict.retryAfter);
  }

  const t = now;
  const c = await hmac(cfg.gateway.bindKey, challengeInput(f.env, f.topic, f.token, f.app, f.owner, t));
  // Expiration 0: APNs delivers the challenge now or never, and doesn't store it, so it
  // can't displace a notification stored for an offline device. The app retries.
  const result = await deliver(cfg, deps, f.token, challengePlan(f.topic, c, t), 0);
  const ok = json(202, { ok: true });
  return renewal !== undefined ? answer(result, ok, facts) : answerChallenge(result, ok, facts);
}

/** `POST /v1/bind/confirm`: checks the answer to a challenge and signs the binding. */
async function confirm(text: string, cfg: Config, deps: Deps): Promise<Response> {
  const w = "confirm";
  const o = parseJson(text, w);
  const f = await bindFields(o, cfg, w);
  const t = o.t;
  if (typeof t !== "number" || !Number.isSafeInteger(t) || t < 0) throw malformed("confirm.t: not a Unix time");
  if (typeof o.c !== "string") throw malformed("confirm.c: not a string");
  const c = unb64url(o.c);
  if (c === null || c.length !== 32) throw malformed("confirm.c: not 32 bytes");
  if (typeof o.sig !== "string") throw malformed("confirm.sig: not a string");
  const sig = sigBytes(o.sig, "confirm.sig");

  const now = deps.now();
  if (!fresh(t, now)) throw forbidden("challenge expired");
  if (!(await hmacVerify(cfg.gateway.bindKey, challengeInput(f.env, f.topic, f.token, f.app, f.owner, t), c))) {
    throw forbidden("challenge");
  }
  if (!(await p256Verify(f.key, confirmMessage(c), sig))) throw forbidden("confirm signature");

  const body = b64url(
    utf8(
      bindingJson({
        v: 1,
        token: f.token,
        app: f.app,
        env: f.env,
        topic: f.topic,
        owner: f.owner,
        issued: t,
        expires: t + BINDING_LIFETIME,
      }),
    ),
  );
  const bsig = b64url(await cfg.gateway.sign(signedBytes(CTX_BINDING, body)));
  return json(200, { binding: { body, sig: bsig } });
}

/** Signs a binding body with the gateway's key. */
async function signBinding(cfg: Config, b: BindingBody): Promise<Signed> {
  const body = b64url(utf8(bindingJson(b)));
  return { body, sig: b64url(await cfg.gateway.sign(signedBytes(CTX_BINDING, body))) };
}

/**
 * `POST /v1/bind/child`: a binding for a Live Activity token, which can't receive a
 * challenge, under the app's own `ios` binding and signed for by its owner. Nothing is sent
 * to the token, and the same request gives the same binding.
 */
async function child(text: string, cfg: Config, deps: Deps): Promise<Response> {
  const w = "child";
  const o = parseJson(text, w);
  const token = readToken(o, w);
  const app = readApp(o, w);
  if (!CHILD_APPS.includes(app)) throw malformed(`${w}.app: not a Live Activity token`);
  const signed = readSigned(o.parent, `${w}.parent`);
  const t = o.t;
  if (typeof t !== "number" || !Number.isSafeInteger(t) || t < 0) throw malformed(`${w}.t: not a Unix time`);
  if (typeof o.sig !== "string") throw malformed(`${w}.sig: not a string`);
  const sig = sigBytes(o.sig, `${w}.sig`);

  const now = deps.now();
  const parent = await openBinding(cfg, signed);
  if (parent.app !== "ios") throw forbidden("child.parent: not an ios binding");
  if (parent.env !== cfg.environment || parent.topic !== bindingTopic("ios", cfg.topics)) {
    throw forbidden("child.parent: for another deployment");
  }
  if (now >= parent.expires) throw forbidden("child.parent: expired");
  if (!fresh(t, now)) throw forbidden("child.t: not fresh");
  const owner = await ownerKey(parent.owner, "child.parent.owner");
  if (!(await p256Verify(owner, childMessage(signed.sig, app, token, t), sig))) {
    throw forbidden("child signature");
  }

  const tk = await tokenKey(cfg.gateway.limitKey, parent.env, parent.topic, parent.token);
  const verdict = await deps.bindLimits.child(tk);
  if (!verdict.ok) throw new Refusal(429, "rate limited", verdict.retryAfter);

  const binding = await signBinding(cfg, {
    v: 1,
    token,
    app,
    env: parent.env,
    topic: parent.topic,
    owner: parent.owner,
    issued: t,
    expires: Math.min(t + BINDING_LIFETIME, parent.expires),
  });
  return json(200, { binding });
}

/** `POST /v1/push`: checks the binding, the address and the request, then sends to APNs. */
async function push(text: string, cfg: Config, deps: Deps, facts: Facts): Promise<Response> {
  const outer = parseJson(text, "push");
  const address = readSigned(outer.address, "address");
  const request = readSigned(outer.request, "request");
  const a = readAddress(decodeBody(address, "address"));
  const now = deps.now();

  // 1. The binding: the gateway's own signature, and its validity for this deployment.
  const b = await openBinding(cfg, a.binding);
  if (b.env !== cfg.environment || b.topic !== bindingTopic(b.app, cfg.topics)) {
    throw forbidden("binding for another deployment");
  }
  if (now >= b.expires) throw forbidden("binding expired");

  // 2. The address: signed by the binding's owner, and not expired.
  const owner = await p256PublicKey(unb64url(b.owner)!);
  if (owner === null) throw forbidden("binding.owner: not a P-256 public key");
  if (!(await p256Verify(owner, signedBytes(CTX_ADDRESS, address.body), sigBytes(address.sig, "address.sig")))) {
    throw forbidden("address signature");
  }
  if (now >= a.expires) throw forbidden("address expired");

  // 3. The request: signed by the address's sender.
  const sender = await ownerKey(a.sender, "address.sender");
  if (!(await p256Verify(sender, signedBytes(CTX_REQUEST, request.body), sigBytes(request.sig, "request.sig")))) {
    throw forbidden("request signature");
  }
  const r = readRequest(decodeBody(request, "request"));
  facts.id = r.id;
  facts.kind = r.kind;

  // 4. The request names this address.
  if (r.address_sig !== address.sig) throw forbidden("request for another address");

  // 5. The request's expiry: not past, and at most 600 s ahead.
  if (now >= r.expires) throw forbidden("request expired");
  if (r.expires > now + MAX_EXPIRY + CLOCK_SKEW) throw forbidden("request expires too late");

  // 6. The binding's app, the address's purpose and the kind fit together.
  checkCombination(b.app, a.purpose, r);

  const plan = planPush(b.app, r, cfg.topics);
  const payload = JSON.stringify(plan.payload);
  if (utf8(payload).length > MAX_PAYLOAD) throw tooLarge("APNs payload over 4096 bytes");

  const verdict = await deps.pushLimits.take(await tokenKey(cfg.gateway.limitKey, b.env, b.topic, b.token));
  if (!verdict.ok) throw new Refusal(429, "rate limited", verdict.retryAfter);

  const options: { collapseId?: string; apnsId: string } = { apnsId: uuid(unb64url(r.id)!) };
  if (r.collapse !== undefined) options.collapseId = r.collapse;
  // APNs stores the push no longer than 600 s, the address or the binding allow.
  const expiration = Math.min(r.expires, now + MAX_EXPIRY, a.expires, b.expires);
  const result = await deliver(cfg, deps, b.token, plan, expiration, options);
  return answer(result, json(200, { ok: true }), facts);
}

/**
 * `GET /v1/host?key=…`: the host's daemon opens its relay connection. The host object
 * challenges it for the key; only the key's form is checked here.
 */
async function hostSocket(req: Request, deps: Deps, facts: Facts): Promise<Response> {
  let res: Response;
  const key = new URL(req.url).searchParams.get("key");
  const raw = key === null ? null : unb64url(key);
  if (req.method !== "GET") res = json(405, { error: "method" }, { allow: "GET" });
  else if (req.headers.get("upgrade")?.toLowerCase() !== "websocket") res = json(426, { error: "expected a WebSocket" });
  else if (key === null || raw === null || (await p256PublicKey(raw)) === null) res = json(400, { error: "key" });
  else res = await deps.rooms.get(deps.rooms.idFromName(roomName(key))).fetch(req);
  facts.status = res.status;
  deps.log(facts);
  return res;
}

/** `POST /v1/relay`: a granted sender's sealed message, forwarded to its host. */
async function relay(text: string, deps: Deps): Promise<Response> {
  const r = await checkRelay(text, deps.now());
  const answer = await deps.rooms.get(deps.rooms.idFromName(roomName(r.host))).relay(r);
  const retry = answer.body.retry_after;
  return json(answer.status, answer.body, typeof retry === "number" ? { "retry-after": String(retry) } : {});
}
