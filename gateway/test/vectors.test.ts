// The gateway against protocol/vectors/denrei-1.json (the `relay` section).

import { describe, expect, it } from "vitest";
import { concat, fromUtf8, hex, utf8 } from "../src/bytes";
import { p256PublicKey, p256Verify } from "../src/crypto";
import { CTX_GRANT, CTX_RELAY_REQUEST, checkRelay, hostAuthMessage } from "../src/relay";
import { flipS, unb64url, unhex, vectors } from "./helpers";

const R = vectors.relay;
const key = (label: string) => vectors.keys.find((k) => k.label === label)!;
const request = JSON.parse(R.request_json) as { t: number; grant: string; message: string };
const grant = JSON.parse(R.grant_json) as { host: string; sender: string; expires: number };

async function verifyP256(pubB64: string, message: Uint8Array, sig: string): Promise<boolean> {
  const k = await p256PublicKey(unb64url(pubB64)!);
  expect(k).not.toBeNull();
  return p256Verify(k!, message, unb64url(sig)!);
}

describe("relay vectors", () => {
  it("have the host's grant for the device's key", async () => {
    expect(fromUtf8(unb64url(R.grant.body)!)).toBe(R.grant_json);
    expect(hex(unb64url(grant.host)!)).toBe(key("host").public);
    expect(hex(unb64url(grant.sender)!)).toBe(key("device").public);
    expect(await verifyP256(grant.host, concat(utf8(CTX_GRANT), utf8(R.grant.body)), R.grant.sig)).toBe(true);
  });

  it("have a pairing grant for the pairing relay key", async () => {
    expect(fromUtf8(unb64url(R.pair_grant.body)!)).toBe(R.pair_grant_json);
    const pair = JSON.parse(R.pair_grant_json) as { host: string; sender: string; purpose: string };
    expect(pair.purpose).toBe("pair");
    expect(hex(unb64url(pair.sender)!)).toBe(R.pair_relay.public);
    expect(await verifyP256(pair.host, concat(utf8(CTX_GRANT), utf8(R.pair_grant.body)), R.pair_grant.sig)).toBe(true);
  });

  it("have the device's request under that grant", async () => {
    expect(fromUtf8(unb64url(R.body.request.body)!)).toBe(R.request_json);
    expect(request.grant).toBe(R.grant.sig);
    expect(request.message).toBe(R.message);
    const bytes = concat(utf8(CTX_RELAY_REQUEST), utf8(R.body.request.body));
    expect(await verifyP256(grant.sender, bytes, R.body.request.sig)).toBe(true);
    expect(await verifyP256(grant.sender, bytes, flipS(R.body.request.sig))).toBe(true);
  });

  it("check out as a relay request while fresh, and not once the grant has expired", async () => {
    const body = JSON.stringify(R.body);
    expect(await checkRelay(body, request.t)).toEqual({
      host: grant.host,
      sender: grant.sender,
      purpose: "peer",
      id: JSON.parse(R.request_json).id,
      message: R.message,
    });
    await expect(checkRelay(body, request.t + 61)).rejects.toMatchObject({ status: 403, reason: "request not fresh" });
    await expect(checkRelay(body, grant.expires)).rejects.toMatchObject({ status: 403, reason: "grant expired" });
  });

  it("recompute the host's proof of its key", async () => {
    const a = R.host_auth;
    expect(hex(hostAuthMessage(a.origin, unhex(a.nonce)))).toBe(a.message);
    expect(await verifyP256(grant.host, unhex(a.message), a.sig)).toBe(true);
  });
});
