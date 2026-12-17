// POST /v1/bind and /v1/bind/confirm, with the Durable Object counters.

import { env as workerEnv } from "cloudflare:workers";
import { beforeAll, describe, expect, it } from "vitest";
import { fromUtf8 } from "../src/bytes";
import { CTX_BINDING, confirmMessage, renewMessage, signedBytes } from "../src/canonical";
import { p256Sign } from "../src/crypto";
import { handle } from "../src/handlers";
import type { Signed } from "../src/objects";
import {
  type KeyPair,
  T0,
  TOPIC_IOS,
  TOPIC_MAC,
  apnsError,
  b64url,
  fakeApns,
  flipS,
  gateway,
  newPair,
  post,
  randomToken,
  testDeps,
  testEnv,
  unb64url,
} from "./helpers";

let host: KeyPair;
let ipCounter = 0;
const freshIp = () => `198.51.100.${++ipCounter}`;

beforeAll(async () => {
  host = await newPair();
});

interface Challenge {
  c: string;
  t: number;
}

async function bind(
  body: Record<string, unknown>,
  opts: { now?: number; ip?: string; fetch?: typeof fetch; prefilter?: RateLimit } = {},
) {
  const apns = fakeApns();
  const deps = testDeps({
    now: () => opts.now ?? T0,
    fetch: opts.fetch ?? apns.fetch,
    ...(opts.prefilter ? { prefilter: opts.prefilter } : {}),
  });
  const res = await handle(
    post("/v1/bind", body, { "cf-connecting-ip": opts.ip ?? freshIp() }),
    await testEnv(),
    deps,
  );
  const call = apns.calls[0];
  const challenge = call ? ((call.payload as { denrei: { bind: Challenge } }).denrei.bind as Challenge) : undefined;
  return { res, apns, challenge, deps };
}

async function confirm(fields: Record<string, unknown>, now = T0 + 5) {
  return handle(post("/v1/bind/confirm", fields), await testEnv(), testDeps({ now: () => now }));
}

async function confirmSig(owner: KeyPair, c: string): Promise<string> {
  return b64url(await p256Sign(owner.priv, confirmMessage(unb64url(c)!)));
}

/** Runs a whole binding for a new token and returns it. */
async function getBinding(owner: KeyPair, token = randomToken(), app = "mac"): Promise<Signed> {
  const { challenge } = await bind({ token, app, owner: owner.raw });
  const res = await confirm({ token, app, owner: owner.raw, ...challenge, sig: await confirmSig(owner, challenge!.c) });
  expect(res.status).toBe(200);
  return ((await res.json()) as { binding: Signed }).binding;
}

describe("POST /v1/bind", () => {
  it("pushes a challenge as a quiet background push", async () => {
    const token = randomToken();
    const { res, apns, challenge } = await bind({ token, app: "mac", owner: host.raw });
    expect(res.status).toBe(202);
    expect(await res.json()).toEqual({ ok: true });
    const call = apns.calls[0]!;
    expect(call.url).toBe(`https://api.sandbox.push.apple.com/3/device/${token}`);
    expect(call.headers["apns-push-type"]).toBe("background");
    expect(call.headers["apns-priority"]).toBe("5");
    expect(call.headers["apns-topic"]).toBe(TOPIC_MAC);
    // Delivered now or never: APNs doesn't store it in place of a pending notification.
    expect(call.headers["apns-expiration"]).toBe("0");
    expect(challenge!.t).toBe(T0);
    expect(unb64url(challenge!.c)).toHaveLength(32);
    expect(Object.keys(call.payload as object)).toEqual(["aps", "denrei"]);
  });

  it("uses the iOS topic for the iOS app", async () => {
    const { apns } = await bind({ token: randomToken(), app: "ios", owner: host.raw });
    expect(apns.calls[0]!.headers["apns-topic"]).toBe(TOPIC_IOS);
  });

  it("refuses Live Activity tokens, which can't receive a challenge", async () => {
    for (const app of ["ios-liveactivity", "ios-start"]) {
      const { res, apns } = await bind({ token: randomToken(), app, owner: host.raw });
      expect(res.status).toBe(400);
      expect(apns.calls).toHaveLength(0);
    }
  });

  it("refuses malformed requests", async () => {
    const notOnCurve = b64url(new Uint8Array([4, ...new Uint8Array(64).fill(1)]));
    for (const body of [
      { token: "ABCD".repeat(16), app: "mac", owner: host.raw },
      { token: randomToken(), app: "watch", owner: host.raw },
      { token: randomToken(), app: "mac", owner: "AAAA" },
      { token: randomToken(), app: "mac", owner: notOnCurve },
    ]) {
      expect((await bind(body)).res.status, JSON.stringify(body)).toBe(400);
    }
  });

  it("doesn't tell a stranger what APNs says about the token", async () => {
    for (const [status, reason] of [
      [410, "Unregistered"],
      [400, "BadDeviceToken"],
      [400, "DeviceTokenNotForTopic"],
      [429, "TooManyRequests"],
    ] as const) {
      const token = randomToken();
      const apns = fakeApns(() => apnsError(status, reason));
      const { res, deps } = await bind({ token, app: "mac", owner: host.raw }, { fetch: apns.fetch });
      expect(res.status).toBe(202);
      expect(await res.json()).toEqual({ ok: true });
      // The reason is logged, the token isn't.
      expect(deps.logs[0]).toMatchObject({ status: 202, apns: status, apnsReason: reason });
      expect(JSON.stringify(deps.logs)).not.toContain(token);
    }
  });

  it("answers 502 when APNs itself fails or refuses the gateway", async () => {
    // Only answers about the token are hidden. The rest are the gateway's own problem.
    for (const [status, reason] of [
      [500, "InternalServerError"],
      [503, "ServiceUnavailable"],
      [403, "InvalidProviderToken"],
      [429, "TooManyProviderTokenUpdates"],
      [400, "BadTopic"],
    ] as const) {
      const apns = fakeApns(() => apnsError(status, reason));
      const { res } = await bind({ token: randomToken(), app: "mac", owner: host.raw }, { fetch: apns.fetch });
      expect(res.status).toBe(502);
      expect(await res.json()).toEqual({ error: "APNs" });
    }
  });

  it("refuses more than 5 unauthenticated binds a minute from one IP before the counters", async () => {
    const ip = freshIp();
    const prefilter = workerEnv.BIND_IP_LIMITER;
    for (let i = 0; i < 5; i++) {
      expect((await bind({ token: randomToken(), app: "mac", owner: host.raw }, { ip, prefilter })).res.status).toBe(202);
    }
    const { res, apns } = await bind({ token: randomToken(), app: "mac", owner: host.raw }, { ip, prefilter });
    expect(res.status).toBe(429);
    expect(res.headers.get("retry-after")).toBe("60");
    expect(apns.calls).toHaveLength(0);
  });

  it("allows 3 challenges per token per hour", async () => {
    const token = randomToken();
    const body = { token, app: "mac", owner: host.raw };
    for (let i = 0; i < 3; i++) expect((await bind(body, { now: T0 + i })).res.status).toBe(202);
    const { res, apns } = await bind(body, { now: T0 + 10 });
    expect(res.status).toBe(429);
    expect(res.headers.get("retry-after")).toBe(String(3600 - 10));
    expect(apns.calls).toHaveLength(0);
    // Also for another owner: the count is per token.
    const other = await newPair();
    expect((await bind({ ...body, owner: other.raw }, { now: T0 + 20 })).res.status).toBe(429);
    // The window slides.
    expect((await bind(body, { now: T0 + 3600 })).res.status).toBe(202);
  });

  it("allows 20 challenges per client IP per hour, without using up the token's", async () => {
    const ip = freshIp();
    for (let i = 0; i < 20; i++) {
      expect((await bind({ token: randomToken(), app: "mac", owner: host.raw }, { ip })).res.status).toBe(202);
    }
    const token = randomToken();
    expect((await bind({ token, app: "mac", owner: host.raw }, { ip })).res.status).toBe(429);
    for (let i = 0; i < 3; i++) {
      expect((await bind({ token, app: "mac", owner: host.raw })).res.status).toBe(202);
    }
  });

  it("counts an IPv6 client by its /64", async () => {
    for (let i = 0; i < 20; i++) {
      const ip = `2001:db8:77:${ipCounter}::${i.toString(16)}`;
      expect((await bind({ token: randomToken(), app: "mac", owner: host.raw }, { ip })).res.status).toBe(202);
    }
    const ip = `2001:db8:77:${ipCounter}:ffff::1`;
    expect((await bind({ token: randomToken(), app: "mac", owner: host.raw }, { ip })).res.status).toBe(429);
    ipCounter++;
  });
});

describe("POST /v1/bind/confirm", () => {
  it("signs the binding, and the same one again", async () => {
    const token = randomToken();
    const { challenge } = await bind({ token, app: "mac", owner: host.raw });
    const fields = { token, app: "mac", owner: host.raw, ...challenge, sig: await confirmSig(host, challenge!.c) };
    const res = await confirm(fields);
    expect(res.status).toBe(200);
    const { binding } = (await res.json()) as { binding: Signed };
    expect(JSON.parse(fromUtf8(unb64url(binding.body)!))).toEqual({
      v: 1,
      token,
      app: "mac",
      env: "sandbox",
      topic: TOPIC_MAC,
      owner: host.raw,
      issued: T0,
      expires: T0 + 400 * 86_400,
    });
    const g = await gateway();
    expect(await g.verify(signedBytes(CTX_BINDING, binding.body), unb64url(binding.sig)!)).toBe(true);
    const again = await confirm(fields, T0 + 300);
    expect(await again.json()).toEqual({ binding });
  });

  it("refuses a challenge 10 minutes old, a wrong c, and a wrong signature", async () => {
    const token = randomToken();
    const { challenge } = await bind({ token, app: "mac", owner: host.raw });
    const sig = await confirmSig(host, challenge!.c);
    const fields = { token, app: "mac", owner: host.raw, ...challenge, sig };
    expect((await confirm(fields, T0 + 599)).status).toBe(200);
    expect((await confirm(fields, T0 + 600)).status).toBe(403);
    expect((await confirm(fields, T0 - 61)).status).toBe(403);

    const other = await newPair();
    expect((await confirm({ ...fields, sig: await confirmSig(other, challenge!.c) })).status).toBe(403);
    expect((await confirm({ ...fields, owner: other.raw, sig: await confirmSig(other, challenge!.c) })).status).toBe(403);
    expect((await confirm({ ...fields, app: "ios" })).status).toBe(403);
    expect((await confirm({ ...fields, t: T0 + 1 })).status).toBe(403);
    const wrongC = b64url(new Uint8Array(32));
    expect((await confirm({ ...fields, c: wrongC, sig: await confirmSig(host, wrongC) })).status).toBe(403);
    expect((await confirm({ ...fields, c: "AAAA" })).status).toBe(400);
  });
});

describe("renewals", () => {
  // The counters check a renewal's freshness by their own clock, so renewals here are signed
  // for the real time. The bindings come from challenges at T0 and are valid until T0 + 400 days.
  const R = Math.floor(Date.now() / 1000);

  async function renewal(owner: KeyPair, binding: Signed, t: number) {
    return { binding, t, sig: b64url(await p256Sign(owner.priv, renewMessage(binding.sig, t))) };
  }

  it("have their own budget of 6 per hour, which strangers can't use up", async () => {
    const token = randomToken();
    const binding = await getBinding(host, token);
    // The challenge that made the binding was one of 3; strangers take the rest.
    for (let i = 0; i < 2; i++) {
      expect((await bind({ token, app: "mac", owner: (await newPair()).raw })).res.status).toBe(202);
    }
    expect((await bind({ token, app: "mac", owner: host.raw })).res.status).toBe(429);

    const body = { token, app: "mac", owner: host.raw };
    for (let i = 0; i < 6; i++) {
      const { res, challenge } = await bind({ ...body, renew: await renewal(host, binding, R + i) }, { now: R + i + 1 });
      expect(res.status).toBe(202);
      // The renewal's challenge confirms like any other.
      const c = await confirm({ ...body, ...challenge, sig: await confirmSig(host, challenge!.c) }, R + i + 2);
      expect(c.status).toBe(200);
    }
    const { res } = await bind({ ...body, renew: await renewal(host, binding, R + 10) }, { now: R + 10 });
    expect(res.status).toBe(429);
  });

  it("count once: a repeated renewal is refused, in either form of its signature", async () => {
    const token = randomToken();
    const binding = await getBinding(host, token);
    const body = { token, app: "mac", owner: host.raw };
    const r = await renewal(host, binding, R - 100);
    expect((await bind({ ...body, renew: r }, { now: R - 100 })).res.status).toBe(202);
    for (const again of [r, { ...r, sig: flipS(r.sig) }]) {
      const { res, apns } = await bind({ ...body, renew: again }, { now: R - 99 });
      expect(res.status).toBe(403);
      expect(await res.json()).toEqual({ error: "renewal already used" });
      expect(apns.calls).toHaveLength(0);
    }
    // The replays used up nothing: 5 more renewals fit in the hour.
    for (let i = 0; i < 5; i++) {
      expect((await bind({ ...body, renew: await renewal(host, binding, R - 200 + i) }, { now: R - 190 })).res.status).toBe(202);
    }
    expect((await bind({ ...body, renew: await renewal(host, binding, R - 50) }, { now: R - 50 })).res.status).toBe(429);
  });

  it("are refused when the counter's clock says t is stale, even if the Worker's doesn't", async () => {
    const token = randomToken();
    const binding = await getBinding(host, token);
    // The Worker's clock is at T0 + 100, where t = T0 + 100 is fresh; the counter's isn't.
    const { res, apns } = await bind(
      { token, app: "mac", owner: host.raw, renew: await renewal(host, binding, T0 + 100) },
      { now: T0 + 100 },
    );
    expect(res.status).toBe(403);
    expect(await res.json()).toEqual({ error: "renew.t: not fresh" });
    expect(apns.calls).toHaveLength(0);
  });

  it("get the real answer from APNs", async () => {
    const token = randomToken();
    const binding = await getBinding(host, token);
    const apns = fakeApns(() => apnsError(410, "Unregistered"));
    const { res } = await bind(
      { token, app: "mac", owner: host.raw, renew: await renewal(host, binding, R - 100) },
      { now: R - 100, fetch: apns.fetch },
    );
    expect(res.status).toBe(410);
    expect(await res.json()).toEqual({ error: "Unregistered" });
  });

  it("must be signed by the owner, fresh, and for the same token, app and owner", async () => {
    const token = randomToken();
    const binding = await getBinding(host, token);
    const body = { token, app: "mac", owner: host.raw };
    const now = R - 100;
    const other = await newPair();

    const ok = await bind({ ...body, renew: await renewal(host, binding, now) }, { now });
    expect(ok.res.status).toBe(202);
    const cases: [Record<string, unknown>, number][] = [
      [{ ...body, renew: await renewal(other, binding, now) }, 403],
      [{ ...body, owner: other.raw, renew: await renewal(other, binding, now) }, 403],
      [{ ...body, renew: await renewal(host, binding, now - 600) }, 403],
      [{ ...body, renew: await renewal(host, binding, now + 61) }, 403],
      [{ ...body, renew: { ...(await renewal(host, binding, now)), t: now - 1 } }, 403],
      [{ ...body, renew: await renewal(host, { body: binding.body, sig: b64url(new Uint8Array(64)) }, now) }, 403],
      [{ ...body, renew: await renewal(host, await getBinding(host), now) }, 403],
      [{ ...body, renew: "yes" }, 400],
      [{ ...body, renew: { binding, t: now } }, 400],
    ];
    for (const [b, status] of cases) {
      expect((await bind(b, { now })).res.status).toBe(status);
    }
    // An expired binding can't be renewed: the app binds again.
    const expired = await bind({ ...body, renew: await renewal(host, binding, T0 + 400 * 86_400) }, { now: T0 + 400 * 86_400 });
    expect(expired.res.status).toBe(403);
  });
});
