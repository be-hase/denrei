// `POST /v1/notify`, against the vectors' `notify` section and an APNs of the tests' own.

import { describe, expect, it } from "vitest";
import { TOKEN_REUSE } from "../src/apns";
import { concat } from "../src/bytes";
import { p256Verify } from "../src/crypto";
import { handle } from "../src/handlers";
import { CTX_ADDRESS, CTX_REQUEST, KEPT, MAX_MESSAGE, REQUEST_AGE, REQUEST_AHEAD, hostId, payload } from "../src/notify";
import { type KeyPair, apnsPair, b64url, importPair, newPair, post, testDeps, testEnv, unb64url, utf8, vectors } from "./helpers";

const N = vectors.notify;
const key = (label: string) => vectors.keys.find((k) => k.label === label)!;
const address = JSON.parse(N.address_json) as Record<string, unknown>;
const request = JSON.parse(N.request_json) as Record<string, unknown>;

interface Sent {
  url: string;
  headers: Headers;
  body: { aps: unknown; denrei: { host: string; message: string } };
}

/** An APNs that answers as told, and what it got. */
function apns(status = 200, reason?: string, headers: Record<string, string> = {}) {
  const sent: Sent[] = [];
  const fetcher = (async (url: string, init: RequestInit) => {
    sent.push({ url, headers: new Headers(init.headers), body: JSON.parse(init.body as string) });
    return new Response(reason === undefined ? null : JSON.stringify({ reason }), { status, headers });
  }) as unknown as typeof fetch;
  return { sent, fetch: fetcher };
}

async function signed(by: KeyPair, context: string, value: unknown) {
  const body = b64url(utf8(JSON.stringify(value)));
  const bytes = concat(utf8(context), utf8(body));
  const s = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, by.priv, bytes);
  return { body, sig: b64url(new Uint8Array(s)) };
}

const pair = (label: string) => importPair(key(label).secret, key(label).public);
const hash = async (text: string) => b64url(new Uint8Array(await crypto.subtle.digest("SHA-256", utf8(text))));

/** The vectors' request with changes, signed anew. */
async function made(a: Record<string, unknown> = {}, r: Record<string, unknown> = {}, host?: KeyPair, device?: KeyPair) {
  const signedAddress = await signed(device ?? (await pair("device")), CTX_ADDRESS, { ...address, ...a });
  const body = { ...request, address: await hash(signedAddress.body), ...r };
  return { address: signedAddress, request: await signed(host ?? (await pair("host")), CTX_REQUEST, body) };
}

async function send(body: unknown, over: { apns?: ReturnType<typeof apns>; now?: number; env?: Record<string, unknown> } = {}) {
  const service = over.apns ?? apns();
  const deps = testDeps({ now: () => over.now ?? N.now, fetch: service.fetch });
  const res = await handle(post("/v1/notify", body), await testEnv(over.env), deps);
  return { status: res.status, body: await res.json(), headers: res.headers, sent: service.sent, logs: deps.logs };
}

describe("a notification", () => {
  it("goes to APNs as the vectors have it", async () => {
    const r = await send(N.body);
    expect([r.status, r.body]).toEqual([200, { sent: true }]);
    const [push] = r.sent;
    expect(push!.url).toBe(`https://api.sandbox.push.apple.com/3/device/${N.token}`);
    expect(Object.fromEntries(push!.headers)).toMatchObject({
      "apns-push-type": "alert",
      "apns-priority": "10",
      "apns-topic": "app.example",
      "apns-collapse-id": request.replaces,
      "apns-expiration": String(N.now + KEPT),
    });
    expect(push!.body).toEqual({
      aps: { alert: { "loc-key": "Something needs you in Denrei" }, sound: "default", "mutable-content": 1 },
      denrei: { host: N.host_id, message: N.content.message },
    });
    // The provider token is the key's, for the team.
    const [head, claims, sig] = push!.headers.get("authorization")!.replace("bearer ", "").split(".") as [string, string, string];
    const read = (part: string) => JSON.parse(new TextDecoder().decode(unb64url(part)!));
    expect(read(head)).toEqual({ alg: "ES256", kid: "KEY1234567" });
    expect(read(claims)).toEqual({ iss: "TEAM123456", iat: N.now });
    expect(await p256Verify((await apnsPair()).pub, utf8(`${head}.${claims}`), unb64url(sig)!)).toBe(true);
  });

  it("goes to the production APNs for a token of it", async () => {
    const r = await send(await made({ env: "production" }));
    expect(r.status).toBe(200);
    expect(new URL(r.sent[0]!.url).host).toBe("api.push.apple.com");
  });

  it("fits what APNs takes with the largest message", async () => {
    const text = JSON.stringify(await payload({ host: address.host as string, message: "A".repeat(MAX_MESSAGE) }));
    expect(utf8(text).length).toBeLessThanOrEqual(4096);
  });

  it("names the host by its id", async () => {
    expect(await hostId(address.host as string)).toBe(N.host_id);
    expect(await hostId(address.device as string)).toBe(key("device").id);
  });

  it("uses a provider token again for a while", async () => {
    const service = apns();
    const later = async (seconds: number) => {
      const now = N.now + 10_000 + seconds;
      await send(await made({ expires: now + 1000 }, { t: now }), { apns: service, now });
      return service.sent.at(-1)!.headers.get("authorization");
    };
    const first = await later(0);
    expect(await later(TOKEN_REUSE - 1)).toBe(first);
    expect(await later(TOKEN_REUSE)).not.toBe(first);
  });
});

describe("what isn't sent", () => {
  it("a request that is too old, or from the future", async () => {
    expect((await send(N.body, { now: N.now + REQUEST_AGE })).status).toBe(200);
    expect((await send(N.body, { now: N.now - REQUEST_AHEAD })).status).toBe(200);
    for (const now of [N.now + REQUEST_AGE + 1, N.now - REQUEST_AHEAD - 1]) {
      const r = await send(N.body, { now });
      expect([r.status, r.body, r.sent.length]).toEqual([403, { error: "request not fresh" }, 0]);
    }
  });

  it("an address that is over or lasts too long", async () => {
    for (const expires of [N.now, N.now + 31 * 86_400 + 1]) {
      expect((await send(await made({ expires }))).body).toEqual({ error: "address expired" });
    }
  });

  it("one by another host, of another device, or for another address", async () => {
    const other = await newPair();
    expect((await send(await made({}, {}, other))).body).toEqual({ error: "request signature" });
    expect((await send(await made({}, {}, undefined, other))).body).toEqual({ error: "address signature" });
    const [a, b] = [await made(), await made({ enrollment: 5 })];
    expect((await send({ address: b.address, request: a.request })).body).toEqual({ error: "request for another address" });
  });

  it("a token taken over into an address of another device", async () => {
    const thief = await newPair();
    const r = await send(await made({ device: thief.raw }, {}, undefined, thief));
    expect([r.status, r.body, r.sent.length]).toEqual([403, { error: "address token" }, 0]);
  });

  it("one for an app of someone else's", async () => {
    expect((await send(await made({ app: "app.stranger" }))).body).toEqual({ error: "app" });
  });

  it("what isn't well-formed", async () => {
    const bad = [
      await made({ v: 2 }),
      await made({ service: "fcm" }),
      await made({ service: "web" }),
      await made({ env: undefined }),
      await made({ env: "sandbox" }),
      await made({ enrollment: "1" }),
      await made({ hubs: [1, 2, 3, 4, 5] }),
      await made({ token: "?" }),
      await made({}, { v: 2 }),
      await made({}, { id: "AAAA" }),
      await made({}, { replaces: "AAAA" }),
      await made({}, { message: "A".repeat(MAX_MESSAGE + 4) }),
      await made({}, { message: "" }),
      { address: N.body.address },
      "{",
    ];
    for (const body of bad) expect((await send(body)).status, JSON.stringify(body).slice(0, 80)).toBe(400);
    expect((await send(JSON.stringify(N.body) + " ".repeat(12 * 1024))).status).toBe(413);
  });

  it("more than its limits let through, by host and then by token", async () => {
    for (const full of [1, 2]) {
      const names: string[] = [];
      const limit = async ({ key: name }: { key: string }) => ({ success: names.push(name) < full });
      const r = await send(N.body, { env: { NOTIFY_LIMITER: { limit } } });
      expect([r.status, r.headers.get("retry-after"), r.sent.length]).toEqual([429, "60", 0]);
      expect(names.length).toBe(full);
      // A counter's name says nothing of what it counts.
      for (const name of names) expect(name).toMatch(/^[0-9a-f]{64}$/);
      expect(new Set(names).size).toBe(full);
    }
  });
});

describe("what APNs answers", () => {
  it("a token that is no longer good", async () => {
    for (const [status, reason] of [
      [410, "Unregistered"],
      [400, "BadDeviceToken"],
      [400, "DeviceTokenNotForTopic"],
    ] as const) {
      const r = await send(N.body, { apns: apns(status, reason) });
      expect([r.status, r.body]).toEqual([410, { error: "gone" }]);
      expect(r.logs[0]!.push).toBe(`${status} ${reason}`);
    }
  });

  it("not now", async () => {
    const busy = await send(N.body, { apns: apns(503, "ServiceUnavailable", { "retry-after": "20" }) });
    expect([busy.status, busy.body, busy.headers.get("retry-after")]).toEqual([
      503,
      { error: "push service", retry_after: 20 },
      "20",
    ]);
    expect(busy.logs[0]).toMatchObject({ path: "/v1/notify", status: 503, service: "apns", push: "503 ServiceUnavailable" });
    for (const service of [apns(429, "TooManyRequests"), apns(502), { sent: [], fetch: (() => Promise.reject(new Error("net"))) as typeof fetch }]) {
      expect((await send(N.body, { apns: service })).status).toBe(503);
    }
  });

  it("an expired provider token, which is made anew", async () => {
    const now = N.now + 100;
    const expired = apns(403, "ExpiredProviderToken");
    expect((await send(N.body, { apns: expired, now })).status).toBe(503);
    const next = apns();
    await send(N.body, { apns: next, now: now + 1 });
    expect(next.sent[0]!.headers.get("authorization")).not.toBe(expired.sent[0]!.headers.get("authorization"));
  });

  it("that the gateway's key is refused", async () => {
    const r = await send(N.body, { apns: apns(403, "InvalidProviderToken") });
    expect([r.status, r.body]).toEqual([500, { error: "misconfigured" }]);
    expect(r.logs[0]).toMatchObject({ push: "403 InvalidProviderToken" });
  });
});

describe("a deployment that isn't set up", () => {
  it("answers 500, and says in the log which value is missing or wrong, never the value", async () => {
    const cases: [Record<string, string>, string][] = [
      [{ NOTIFY_KEY: "" }, "missing configuration: NOTIFY_KEY"],
      [{ APNS_KEY: "", APNS_TEAM_ID: "" }, "missing configuration: APNS_KEY, APNS_TEAM_ID"],
      [{ NOTIFY_KEY: "unset", NOTIFY_APPS: "unset" }, "missing configuration: NOTIFY_KEY, NOTIFY_APPS"],
      [{ NOTIFY_KEY: "c2VjcmV0" }, "NOTIFY_KEY is not 32 bytes in base64url"],
      [{ NOTIFY_KEY: b64url(new Uint8Array(32)) }, "NOTIFY_KEY is not a P-256 private key"],
      [{ APNS_KEY: "secret" }, "APNS_KEY is not a PKCS#8 key"],
    ];
    for (const [env, message] of cases) {
      const r = await send(N.body, { env });
      expect([r.status, r.body]).toEqual([500, { error: "misconfigured" }]);
      expect(r.logs[0]!.config).toBe(message);
      expect(JSON.stringify(r.logs)).not.toContain("secret");
    }
  });
});
