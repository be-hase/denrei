// The APNs provider token and the request APNs receives.

import { describe, expect, it } from "vitest";
import { APNS_HOSTS, TOKEN_REUSE, providerToken, sendApns, uuid } from "../src/apns";
import { fromUtf8, utf8 } from "../src/bytes";
import { p256Verify } from "../src/crypto";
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

describe("provider token refreshes", () => {
  const plan = { pushType: "background", priority: 5, topic: "t", payload: {} } as const;
  const send = { token: "ab".repeat(32), plan, payload: "{}", expiration: 2000 };

  it("are shared by requests that need one at the same time", async () => {
    const { creds: c } = await creds("KEYE");
    const jwts = await Promise.all([1, 2, 3].map(() => providerToken(c, 1000)));
    expect(new Set(jwts).size).toBe(1);
    const apns = fakeApns();
    await Promise.all([1, 2, 3].map(() => sendApns(apns.fetch, "sandbox", c, 1000, send)));
    expect(new Set(apns.calls.map((x) => x.headers.authorization)).size).toBe(1);
  });

  it("leave a replacement alone when an older token fails late", async () => {
    const { creds: c } = await creds("KEYF");
    const old = await providerToken(c, 1000);
    // A request sent with the old token is slow to fail.
    let release!: (r: Response) => void;
    const slow = (() => new Promise<Response>((r) => (release = r))) as unknown as typeof fetch;
    const late = sendApns(slow, "sandbox", c, 1000, send);
    await new Promise((r) => setTimeout(r, 0));
    // Meanwhile the cached token is replaced after 50 minutes.
    const replacement = await providerToken(c, 1000 + TOKEN_REUSE);
    expect(replacement).not.toBe(old);
    release(apnsError(403, "ExpiredProviderToken"));
    expect(await late).toMatchObject({ ok: false, reason: "ExpiredProviderToken" });
    expect(await providerToken(c, 1000 + TOKEN_REUSE + 1)).toBe(replacement);
  });
});

describe("APNs request", () => {
  it("goes to the deployment's environment with the plan's headers", async () => {
    const { creds: c } = await creds("KEYD");
    const apns = fakeApns();
    const plan = { pushType: "alert", priority: 10, topic: "com.example.denrei", payload: { aps: {} } } as const;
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
      "apns-topic": "com.example.denrei",
      "apns-expiration": "1600",
      "apns-collapse-id": "turn:x",
      "apns-id": "11111111-1111-1111-1111-111111111111",
      "content-type": "application/json",
    });
    expect(call.body).toBe('{"aps":{}}');
  });
});

