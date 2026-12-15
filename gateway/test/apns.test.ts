// The APNs provider token and the request APNs receives.

import { env as workerEnv } from "cloudflare:workers";
import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { APNS_HOSTS, TOKEN_REUSE, providerToken, sendApns, uuid } from "../src/apns";
import { fromUtf8, utf8 } from "../src/bytes";
import { p256Verify } from "../src/crypto";
import { BindLimiter, ipPrefix } from "../src/limits";
import { apnsError, apnsKey, fakeApns, unb64url } from "./helpers";

async function creds(keyId: string) {
  const { pem, pub } = await apnsKey();
  return { creds: { keyP8: pem, keyId, teamId: "TEAMID1234" }, pub };
}

describe("provider token", () => {
  it("is an ES256 JWT with kid, iss and iat", async () => {
    const { creds: c, pub } = await creds("KEYA");
    const jwt = await providerToken(c, 1000);
    const [h, p, s] = jwt.split(".") as [string, string, string];
    expect(JSON.parse(fromUtf8(unb64url(h)!))).toEqual({ alg: "ES256", kid: "KEYA" });
    expect(JSON.parse(fromUtf8(unb64url(p)!))).toEqual({ iss: "TEAMID1234", iat: 1000 });
    expect(await p256Verify(pub, utf8(`${h}.${p}`), unb64url(s)!)).toBe(true);
  });

  it("is reused for 50 minutes", async () => {
    const { creds: c } = await creds("KEYB");
    const first = await providerToken(c, 1000);
    expect(await providerToken(c, 1000 + TOKEN_REUSE - 1)).toBe(first);
    const second = await providerToken(c, 1000 + TOKEN_REUSE);
    expect(second).not.toBe(first);
    expect(JSON.parse(fromUtf8(unb64url(second.split(".")[1]!)!)).iat).toBe(1000 + TOKEN_REUSE);
  });

  it("is made again after APNs refuses it", async () => {
    const { creds: c } = await creds("KEYC");
    const plan = { pushType: "background", priority: 5, topic: "t", payload: {} } as const;
    const send = { token: "ab".repeat(32), plan, payload: "{}", expiration: 2000 };
    const apns = fakeApns(() => apnsError(403, "ExpiredProviderToken"));
    const r = await sendApns(apns.fetch, "sandbox", c, 1000, send);
    expect(r).toEqual({ ok: false, status: 403, reason: "ExpiredProviderToken", unregistered: false });
    const ok = fakeApns();
    await sendApns(ok.fetch, "sandbox", c, 1001, send);
    expect(ok.calls[0]!.headers.authorization).not.toBe(apns.calls[0]!.headers.authorization);
    expect(JSON.parse(fromUtf8(unb64url(ok.calls[0]!.headers.authorization!.split(".")[1]!)!)).iat).toBe(1001);
  });
});

describe("APNs request", () => {
  it("goes to the deployment's environment with the plan's headers", async () => {
    const { creds: c } = await creds("KEYD");
    const apns = fakeApns();
    const plan = { pushType: "alert", priority: 10, topic: "com.example.rca", payload: { aps: {} } } as const;
    await sendApns(apns.fetch, "production", c, 1000, {
      token: "cd".repeat(32),
      plan,
      payload: '{"aps":{}}',
      expiration: 1600,
      collapseId: "turn:x",
      apnsId: uuid(new Uint8Array(16).fill(0x11)),
    });
    const call = apns.calls[0]!;
    expect(call.url).toBe(`${APNS_HOSTS.production}/3/device/${"cd".repeat(32)}`);
    expect(call.url.startsWith("https://api.push.apple.com/")).toBe(true);
    expect(call.headers).toMatchObject({
      "apns-push-type": "alert",
      "apns-priority": "10",
      "apns-topic": "com.example.rca",
      "apns-expiration": "1600",
      "apns-collapse-id": "turn:x",
      "apns-id": "11111111-1111-1111-1111-111111111111",
      "content-type": "application/json",
    });
    expect(call.body).toBe('{"aps":{}}');
  });
});

describe("bind counters", () => {
  it("count in a sliding window and clear themselves", async () => {
    const ns = workerEnv.BIND_LIMITER;
    const stub = ns.get(ns.idFromName("test:window"));
    expect(await stub.take("b", 2, 100, 1000)).toEqual({ ok: true, retryAfter: 0 });
    expect(await stub.take("b", 2, 100, 1050)).toEqual({ ok: true, retryAfter: 0 });
    expect(await stub.take("b", 2, 100, 1060)).toEqual({ ok: false, retryAfter: 40 });
    expect(await stub.take("other", 2, 100, 1060)).toEqual({ ok: true, retryAfter: 0 });
    expect(await stub.take("b", 2, 100, 1100)).toEqual({ ok: true, retryAfter: 0 });

    expect(await runDurableObjectAlarm(stub)).toBe(true);
    const keys = await runInDurableObject(stub, async (_: BindLimiter, state) => [...(await state.storage.list()).keys()]);
    expect(keys).toEqual([]);
  });

  it("count an IPv6 client by its /64", () => {
    expect(ipPrefix("192.0.2.1")).toBe("192.0.2.1");
    expect(ipPrefix("2001:db8::1")).toBe("2001:db8:0:0::/64");
    expect(ipPrefix("2001:0DB8:0000:0001:aaaa:bbbb:cccc:dddd")).toBe("2001:db8:0:1::/64");
    expect(ipPrefix("2001:db8:0:1::")).toBe("2001:db8:0:1::/64");
    expect(ipPrefix("::1")).toBe("0:0:0:0::/64");
    expect(ipPrefix("not:an::ip::")).toBe("not:an::ip::");
  });
});
