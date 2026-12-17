// The gateway against protocol/vectors/denrei-1.json (the `push` section).

import { describe, expect, it } from "vitest";
import { fromUtf8, hex } from "../src/bytes";
import {
  CTX_ADDRESS,
  CTX_BINDING,
  CTX_REQUEST,
  challengeInput,
  confirmMessage,
  childMessage,
  renewMessage,
  signedBytes,
} from "../src/canonical";
import { deriveKey, hmac, hmacKey, loadGatewayKey, p256PublicKey, p256Verify } from "../src/crypto";
import { handle } from "../src/handlers";
import { TEXT_MAC_CONNECTING, TITLE } from "../src/payloads";
import {
  DEVICE_ID,
  GATEWAY_KEY,
  T0,
  V,
  b64url,
  devicePair,
  fakeApns,
  flipS,
  gateway,
  post,
  testDeps,
  testEnv,
  unb64url,
  unhex,
  utf8,
} from "./helpers";

const ch = V.challenge;

async function verifyP256(pubB64: string, message: Uint8Array, sig: string): Promise<boolean> {
  const key = await p256PublicKey(unb64url(pubB64)!);
  expect(key).not.toBeNull();
  return p256Verify(key!, message, unb64url(sig)!);
}

describe("push vectors", () => {
  it("derive K_bind from the gateway seed", async () => {
    const k = await deriveKey("denrei-bind-key/1", unhex(V.gateway_seed));
    expect(hex(k)).toBe(V.k_bind);
    expect(hex((await gateway()).publicKey)).toBe(V.gateway_public);
  });

  it("load GATEWAY_KEY as base64 PKCS#8 or PEM", async () => {
    for (const text of [GATEWAY_KEY, `-----BEGIN PRIVATE KEY-----\n${GATEWAY_KEY}\n-----END PRIVATE KEY-----\n`]) {
      expect(hex((await loadGatewayKey(text)).publicKey)).toBe(V.gateway_public);
    }
    await expect(loadGatewayKey("AAAA")).rejects.toThrow();
    await expect(loadGatewayKey(V.gateway_seed)).rejects.toThrow();
  });

  it("recompute the challenge input and c", async () => {
    const input = challengeInput(ch.env, ch.topic, ch.token, ch.app, ch.owner, ch.t);
    expect(hex(input)).toBe(ch.input);
    const c = await hmac(await hmacKey(unhex(V.k_bind)), input);
    expect(hex(c)).toBe(ch.c);
    // The gateway's own K_bind gives the same c.
    expect(hex(await hmac((await gateway()).bindKey, input))).toBe(ch.c);
    expect(hex(confirmMessage(c))).toBe(ch.confirm_message);
  });

  it("verify confirm_sig, in both forms of s", async () => {
    const msg = unhex(ch.confirm_message);
    expect(await verifyP256(ch.owner, msg, ch.confirm_sig)).toBe(true);
    expect(await verifyP256(ch.owner, msg, flipS(ch.confirm_sig))).toBe(true);
    expect(await verifyP256(ch.owner, utf8("other"), ch.confirm_sig)).toBe(false);
  });

  it("reproduce the binding byte for byte", async () => {
    const body = JSON.parse(V.binding_json) as Record<string, unknown>;
    expect(fromUtf8(unb64url(V.binding.body)!)).toBe(V.binding_json);
    const g = await gateway();
    const sig = await g.sign(signedBytes(CTX_BINDING, V.binding.body));
    expect(b64url(sig)).toBe(V.binding.sig);
    expect(await g.verify(signedBytes(CTX_BINDING, V.binding.body), sig)).toBe(true);
    expect(body.issued).toBe(ch.t);
    expect(body.expires).toBe(ch.t + 400 * 86_400);
  });

  it("issue the vectors' binding from /v1/bind/confirm", async () => {
    const res = await handle(
      post("/v1/bind/confirm", {
        token: ch.token,
        app: ch.app,
        owner: ch.owner,
        t: ch.t,
        c: b64url(unhex(ch.c)),
        sig: ch.confirm_sig,
      }),
      await testEnv(),
      testDeps({ now: () => T0 + 30 }),
    );
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ binding: V.binding });
  });

  it("verify the renewal", async () => {
    const msg = renewMessage(V.binding.sig, V.renew.t);
    expect(hex(msg)).toBe(V.renew.message);
    expect(await verifyP256(ch.owner, msg, V.renew.sig)).toBe(true);
  });

  it("verify the child binding request", async () => {
    const c = V.child;
    const msg = childMessage(c.parent.sig, c.app, c.token, c.t);
    expect(hex(msg)).toBe(c.message);
    const parent = JSON.parse(fromUtf8(unb64url(c.parent.body)!)) as { owner: string };
    expect(await verifyP256(parent.owner, msg, c.sig)).toBe(true);
  });

  it("verify the addresses", async () => {
    expect(fromUtf8(unb64url(V.address.body)!)).toBe(V.address_json);
    expect(await verifyP256(ch.owner, signedBytes(CTX_ADDRESS, V.address.body), V.address.sig)).toBe(true);
    expect(await verifyP256(ch.owner, signedBytes(CTX_ADDRESS, V.pair_address.body), V.pair_address.sig)).toBe(true);
    const pair = JSON.parse(fromUtf8(unb64url(V.pair_address.body)!)) as { sender: string; purpose: string };
    expect(pair.purpose).toBe("pair");
    expect(hex(unb64url(pair.sender)!)).toBe(V.pair_push.public);
  });

  it("verify the request", async () => {
    const address = JSON.parse(V.address_json) as { sender: string };
    expect(fromUtf8(unb64url(V.push.request.body)!)).toBe(V.request_json);
    expect(await verifyP256(address.sender, signedBytes(CTX_REQUEST, V.push.request.body), V.push.request.sig)).toBe(
      true,
    );
    // The device's key from the keys section is the sender.
    const device = await devicePair();
    expect(device.raw).toBe(address.sender);
  });

  it("accept the push object as a valid request", async () => {
    const apns = fakeApns();
    const res = await handle(post("/v1/push", V.push), await testEnv(), testDeps({ fetch: apns.fetch }));
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ ok: true });
    expect(apns.calls).toHaveLength(1);
    const call = apns.calls[0]!;
    const request = JSON.parse(V.request_json) as { expires: number; payload: string };
    const binding = JSON.parse(V.binding_json) as { token: string };
    expect(call.url).toBe(`https://api.sandbox.push.apple.com/3/device/${binding.token}`);
    expect(call.headers["apns-push-type"]).toBe("alert");
    expect(call.headers["apns-priority"]).toBe("10");
    expect(call.headers["apns-topic"]).toBe(ch.topic);
    expect(call.headers["apns-expiration"]).toBe(String(request.expires));
    expect(call.headers["apns-id"]).toBe("0450628c-0ebe-4eea-40e3-fc80fc90164e");
    expect(call.body).toBe(
      JSON.stringify({
        aps: { alert: { title: TITLE, body: TEXT_MAC_CONNECTING }, "content-available": 1 },
        denrei: { v: 1, f: DEVICE_ID, s: request.payload },
      }),
    );
  });

  it("accept the push object with the other form of s", async () => {
    const push = { ...V.push, request: { ...V.push.request, sig: flipS(V.push.request.sig) } };
    const res = await handle(post("/v1/push", push), await testEnv(), testDeps());
    expect(res.status).toBe(200);
  });

  it("refuse the push object once the request has expired", async () => {
    const request = JSON.parse(V.request_json) as { expires: number };
    const res = await handle(
      post("/v1/push", V.push),
      await testEnv(),
      testDeps({ now: () => request.expires }),
    );
    expect(res.status).toBe(403);
  });

  it("refuse the pairing address for the device's key", async () => {
    // A request signed by the device doesn't verify against the pairing address's sender.
    const device = await devicePair();
    expect(device.raw).not.toBe(b64url(unhex(V.pair_push.public)));
    const res = await handle(
      post("/v1/push", { address: V.pair_address, request: V.push.request }),
      await testEnv(),
      testDeps(),
    );
    expect(res.status).toBe(403);
  });
});
