// The limit on every POST and host connection per client IP, which runs before the body is read or
// any signature is checked.

import { env as workerEnv, exports as workerExports } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import { type Deps, defaultDeps, handle } from "../src/handlers";
import { CLIENT_IP_LIMIT, clientLimits } from "../src/limits";
import { b64url, memoryClientLimits, newPair, post, testDeps, testEnv, vectors } from "./helpers";

/** A fresh client address of its own /64. */
const freshIp = () => {
  const r = crypto.getRandomValues(new Uint16Array(2));
  return `2001:db8:${r[0]!.toString(16)}:${r[1]!.toString(16)}::1`;
};

/** The vectors' relay request with its grant signature broken: the gateway answers 403. */
const badRelay = () => ({ ...vectors.relay.body, grant: { ...vectors.relay.body.grant, sig: b64url(new Uint8Array(64)) } });

async function send(deps: Deps, body: unknown, ip: string) {
  return handle(post("/v1/relay", body, { "cf-connecting-ip": ip }), await testEnv(), deps);
}

describe("client IP limit", () => {
  it("lets requests under the limit reach their checks", async () => {
    const deps = testDeps({ clientLimits: memoryClientLimits(2) });
    const ip = freshIp();
    expect((await send(deps, badRelay(), ip)).status).toBe(403);
    expect((await send(deps, "{}", ip)).status).toBe(400);
  });

  it("refuses requests over the limit with 429 before reading or checking them", async () => {
    const deps = testDeps({ clientLimits: memoryClientLimits(1) });
    const ip = freshIp();
    expect((await send(deps, badRelay(), ip)).status).toBe(403);
    for (const body of [badRelay(), vectors.relay.body, "{"]) {
      const res = await send(deps, body, ip);
      expect(res.status).toBe(429);
      expect(res.headers.get("retry-after")).toBe("60");
      expect(await res.json()).toEqual({ error: "rate limited" });
    }
    expect(deps.logs.at(-1)).toMatchObject({ path: "/v1/relay", status: 429, reason: "rate limited" });

    // The body isn't even read: a stream that fails when read still gets 429.
    const unreadable = new ReadableStream({
      pull() {
        throw new Error("read");
      },
    });
    const req = new Request("https://gateway.example/v1/relay", {
      method: "POST",
      headers: { "cf-connecting-ip": ip },
      body: unreadable,
    });
    expect((await handle(req, await testEnv(), deps)).status).toBe(429);

    // Another client still gets through.
    expect((await send(deps, badRelay(), freshIp())).status).toBe(403);
  });

  it("counts a host's connection too, before its key is looked at", async () => {
    const deps = testDeps({ clientLimits: memoryClientLimits(3) });
    const ip = freshIp();
    const connect = async (key: string, from = ip, headers: Record<string, string> = { upgrade: "websocket" }) =>
      handle(new Request(`https://gateway.example/v1/host?key=${key}`, { headers: { ...headers, "cf-connecting-ip": from } }), await testEnv(), deps);
    const host = (await newPair()).raw;
    // What isn't a connection doesn't count.
    expect((await connect(host, ip, {})).status).toBe(426);
    const first = await connect(host);
    expect(first.status).toBe(101);
    first.webSocket!.accept();
    first.webSocket!.close();
    expect((await connect("no-key")).status).toBe(400);
    // One limit for both.
    expect((await send(deps, "{}", ip)).status).toBe(400);
    for (const key of [host, "no-key"]) {
      const res = await connect(key);
      expect(res.status).toBe(429);
      expect(res.headers.get("retry-after")).toBe("60");
    }
    expect(deps.logs.at(-1)).toMatchObject({ path: "/v1/host", status: 429, reason: "rate limited" });
    expect((await send(deps, "{}", ip)).status).toBe(429);

    const other = await connect(host, freshIp());
    expect(other.status).toBe(101);
    other.webSocket!.accept();
    other.webSocket!.close();
  });

  it("counts an IPv6 client by its /64, and an IPv4 client by its address", async () => {
    const deps = testDeps({ clientLimits: memoryClientLimits(2) });
    const r = crypto.getRandomValues(new Uint16Array(1))[0]!.toString(16);
    expect((await send(deps, "{}", `2001:db8:5:${r}::1`)).status).toBe(400);
    expect((await send(deps, "{}", `2001:DB8:5:${r}:ffff:ffff:ffff:2`)).status).toBe(400);
    expect((await send(deps, "{}", `2001:db8:5:${r}:1::3`)).status).toBe(429);
    expect((await send(deps, "{}", `2001:db8:5:${r}::10.0.0.1`)).status).toBe(429);
    // The next /64 has a budget of its own.
    expect((await send(deps, "{}", `2001:db8:6:${r}::1`)).status).toBe(400);

    const v4 = `198.18.${r.length}.${Number.parseInt(r, 16) % 250}`;
    const next = `198.18.${r.length}.${(Number.parseInt(r, 16) % 250) + 1}`;
    for (let i = 0; i < 2; i++) expect((await send(deps, "{}", v4)).status).toBe(400);
    expect((await send(deps, "{}", v4)).status).toBe(429);
    expect((await send(deps, "{}", next)).status).toBe(400);
  });

  it("needs a LIMIT_KEY of at least 32 bytes", async () => {
    const deps = testDeps();
    for (const LIMIT_KEY of ["", "short", b64url(new Uint8Array(31)), "not base64url!"]) {
      const res = await handle(post("/v1/relay", "{}"), await testEnv({ LIMIT_KEY }), deps);
      expect(res.status, LIMIT_KEY).toBe(500);
      expect(await res.json()).toEqual({ error: "misconfigured" });
    }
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
    const deps: Deps = { ...defaultDeps(env, workerExports.HostRoom), log: () => {} };
    const bad = badRelay();
    const statuses = await withinOneWindow(async () => {
      const ip = freshIp();
      const before = [];
      for (let i = 0; i < CLIENT_IP_LIMIT.limit; i++) {
        before.push((await handle(post("/v1/relay", "{}", { "cf-connecting-ip": ip }), env, deps)).status);
      }
      const res = await handle(post("/v1/relay", bad, { "cf-connecting-ip": ip }), env, deps);
      return { before, after: res.status, retryAfter: res.headers.get("retry-after") };
    });
    expect(statuses.before.every((s) => s === 400)).toBe(true);
    expect(statuses.after).toBe(429);
    expect(statuses.retryAfter).toBe("60");
  }, 60_000);
});
