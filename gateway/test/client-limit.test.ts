// The limit on every POST per client IP, which runs before the body is read or any signature
// is checked.

import { env as workerEnv } from "cloudflare:workers";
import { beforeAll, describe, expect, it } from "vitest";
import { exports as workerExports } from "cloudflare:workers";
import { type Deps, defaultDeps, handle } from "../src/handlers";
import { CLIENT_IP_LIMIT, clientLimits } from "../src/limits";
import {
  DEVICE_ID,
  type KeyPair,
  T0,
  TOPIC_IOS,
  TOPIC_MAC,
  b64url,
  counters,
  fakeApns,
  issueAddress,
  issueBinding,
  memoryClientLimits,
  newPair,
  post,
  pushBody,
  randomId,
  randomToken,
  testDeps,
  testEnv,
} from "./helpers";

const NOW = T0 + 100;

let host: KeyPair;
let device: KeyPair;

beforeAll(async () => {
  host = await newPair();
  device = await newPair();
});

/** A fresh client address of its own /64. */
const freshIp = () => {
  const r = crypto.getRandomValues(new Uint16Array(2));
  return `2001:db8:${r[0]!.toString(16)}:${r[1]!.toString(16)}::1`;
};

/** A push from `device` to a Mac app binding owned by `host`, which the gateway accepts. */
async function goodPush() {
  const binding = await issueBinding({ token: randomToken(), app: "mac", topic: TOPIC_MAC, owner: host.raw });
  const address = await issueAddress(host, binding, device.raw);
  return pushBody(device, address, {
    id: randomId(),
    kind: "sealed",
    urgent: true,
    from: DEVICE_ID,
    expires: NOW + 600,
    payload: "c2VhbGVk",
  });
}

/** The same push with its request signature broken: the gateway answers 403. */
async function badPush() {
  const body = await goodPush();
  return { ...body, request: { ...body.request, sig: b64url(new Uint8Array(64)) } };
}

/** A child binding request whose signature doesn't check: 403 once its parent has checked. */
async function badChild() {
  const parent = await issueBinding({ token: randomToken(), app: "ios", topic: TOPIC_IOS, owner: device.raw });
  return { token: randomToken(), app: "ios-liveactivity", parent, t: NOW - 10, sig: b64url(new Uint8Array(64)) };
}

/** A confirmation of a challenge the gateway never sent: 403. */
function badConfirm() {
  const zeros = (n: number) => b64url(new Uint8Array(n));
  return { token: randomToken(), app: "mac", owner: host.raw, t: NOW - 10, c: zeros(32), sig: zeros(64) };
}

async function send(deps: Deps, path: string, body: unknown, ip: string) {
  return handle(post(path, body, { "cf-connecting-ip": ip }), await testEnv(), deps);
}

describe("client IP limit", () => {
  it("lets requests under the limit reach their checks", async () => {
    const apns = fakeApns();
    const deps = testDeps({ now: () => NOW, fetch: apns.fetch, clientLimits: memoryClientLimits(4) });
    const ip = freshIp();
    expect((await send(deps, "/v1/push", await goodPush(), ip)).status).toBe(200);
    expect((await send(deps, "/v1/push", await badPush(), ip)).status).toBe(403);
    expect((await send(deps, "/v1/bind/confirm", badConfirm(), ip)).status).toBe(403);
    expect((await send(deps, "/v1/bind/child", await badChild(), ip)).status).toBe(403);
    expect(apns.calls).toHaveLength(1);
  });

  it("refuses requests over the limit with 429 before reading or checking them", async () => {
    const apns = fakeApns();
    const deps = testDeps({ now: () => NOW, fetch: apns.fetch, clientLimits: memoryClientLimits(1) });
    const ip = freshIp();
    expect((await send(deps, "/v1/push", await badPush(), ip)).status).toBe(403);

    const over: [string, unknown][] = [
      ["/v1/push", await badPush()],
      ["/v1/push", await goodPush()],
      ["/v1/bind/confirm", badConfirm()],
      ["/v1/bind/child", await badChild()],
      // A renewal, whose binding signature would be checked before any bind counter.
      [
        "/v1/bind",
        { token: randomToken(), app: "mac", owner: host.raw, renew: { binding: { body: "e30", sig: "AA" }, t: NOW, sig: "AA" } },
      ],
      // Not even JSON: the body isn't parsed.
      ["/v1/push", "{"],
    ];
    for (const [path, body] of over) {
      const res = await send(deps, path, body, ip);
      expect(res.status, path).toBe(429);
      expect(res.headers.get("retry-after")).toBe("60");
      expect(await res.json()).toEqual({ error: "rate limited" });
    }
    expect(deps.logs.at(-1)).toMatchObject({ path: "/v1/push", status: 429, reason: "rate limited" });
    expect(apns.calls).toHaveLength(0);

    // The body isn't even read: a stream that fails when read still gets 429.
    const unreadable = new ReadableStream({
      pull() {
        throw new Error("read");
      },
    });
    const req = new Request("https://gateway.example/v1/push", {
      method: "POST",
      headers: { "cf-connecting-ip": ip },
      body: unreadable,
    });
    expect((await handle(req, await testEnv(), deps)).status).toBe(429);

    // Another client still gets through.
    expect((await send(deps, "/v1/push", await badPush(), freshIp())).status).toBe(403);
  });

  it("counts an IPv6 client by its /64, and an IPv4 client by its address", async () => {
    const deps = testDeps({ now: () => NOW, clientLimits: memoryClientLimits(2) });
    const r = crypto.getRandomValues(new Uint16Array(1))[0]!.toString(16);
    expect((await send(deps, "/v1/push", "{}", `2001:db8:5:${r}::1`)).status).toBe(400);
    expect((await send(deps, "/v1/push", "{}", `2001:DB8:5:${r}:ffff:ffff:ffff:2`)).status).toBe(400);
    expect((await send(deps, "/v1/push", "{}", `2001:db8:5:${r}:1::3`)).status).toBe(429);
    expect((await send(deps, "/v1/push", "{}", `2001:db8:5:${r}::10.0.0.1`)).status).toBe(429);
    // The next /64 has a budget of its own.
    expect((await send(deps, "/v1/push", "{}", `2001:db8:6:${r}::1`)).status).toBe(400);

    const v4 = `198.18.${r.length}.${Number.parseInt(r, 16) % 250}`;
    const next = `198.18.${r.length}.${(Number.parseInt(r, 16) % 250) + 1}`;
    for (let i = 0; i < 2; i++) expect((await send(deps, "/v1/push", "{}", v4)).status).toBe(400);
    expect((await send(deps, "/v1/push", "{}", v4)).status).toBe(429);
    expect((await send(deps, "/v1/push", "{}", next)).status).toBe(400);
  });
});

/**
 * Runs `f` again until one run falls within one minute of the wall clock: the local
 * rate-limit binding counts in windows aligned to it.
 */
async function withinOneWindow<T>(f: () => Promise<T>): Promise<T> {
  for (let i = 0; i < 3; i++) {
    const start = Math.floor(Date.now() / 60_000);
    const out = await f();
    if (Math.floor(Date.now() / 60_000) === start) return out;
  }
  throw new Error("no run fell within one window");
}

describe("CLIENT_IP_LIMITER", () => {
  it("allows 600 requests a minute per client IP", async () => {
    const limits = clientLimits(workerEnv.CLIENT_IP_LIMITER);
    const { first, over, other } = await withinOneWindow(async () => {
      const key = `ip-${Math.random()}`;
      const first = [];
      for (let i = 0; i < CLIENT_IP_LIMIT.limit; i++) first.push((await limits.take(key)).ok);
      return { first, over: await limits.take(key), other: await limits.take(`${key}-other`) };
    });
    expect(CLIENT_IP_LIMIT).toEqual({ limit: 600, period: 60 });
    expect(first.every((ok) => ok)).toBe(true);
    expect(over).toEqual({ ok: false, retryAfter: 60 });
    expect(other.ok).toBe(true);
  }, 60_000);

  it("is what the deployed Worker counts, ahead of the signature checks", async () => {
    const env = await testEnv();
    const deps: Deps = { ...defaultDeps(env, counters(), workerExports.HostRoom), now: () => NOW, log: () => {} };
    const bad = await badPush();
    const statuses = await withinOneWindow(async () => {
      const ip = freshIp();
      const before = [];
      for (let i = 0; i < CLIENT_IP_LIMIT.limit; i++) {
        before.push((await handle(post("/v1/push", "{}", { "cf-connecting-ip": ip }), env, deps)).status);
      }
      const res = await handle(post("/v1/push", bad, { "cf-connecting-ip": ip }), env, deps);
      return { before, after: res.status, retryAfter: res.headers.get("retry-after") };
    });
    expect(statuses.before.every((s) => s === 400)).toBe(true);
    expect(statuses.after).toBe(429);
    expect(statuses.retryAfter).toBe("60");
  }, 60_000);
});
