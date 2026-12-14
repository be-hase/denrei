import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  b64,
  decodeId,
  deviceListMessage,
  encodeId,
  hex,
  idOf,
  importKey,
  relayAuthMessage,
  unb64,
  unhex,
  verify,
} from "../src/crypto";
import { decode, encode } from "../src/frame";

const vectors = JSON.parse(readFileSync(new URL("../../protocol/vectors/rca-1.json", import.meta.url), "utf8"));
const key = (label: string) => vectors.keys.find((k: { label: string }) => k.label === label);

describe("ids", () => {
  it("derives and encodes ids like the daemon", async () => {
    for (const k of vectors.keys) {
      const id = await idOf(unhex(k.public));
      expect(hex(id)).toBe(k.id_hex);
      expect(encodeId(id)).toBe(k.id);
      expect(hex(decodeId(k.id)!)).toBe(k.id_hex);
    }
  });

  it("rejects malformed ids", () => {
    expect(decodeId("")).toBeNull();
    expect(decodeId("a".repeat(25))).toBeNull();
    expect(decodeId("A".repeat(26))).toBeNull();
    // Non-zero trailing bits: a second spelling of the same id.
    const id = key("host").id as string;
    const last = "abcdefghijklmnopqrstuvwxyz234567".indexOf(id[25]);
    expect(decodeId(id.slice(0, 25) + "abcdefghijklmnopqrstuvwxyz234567"[last | 1])).toBeNull();
  });

  it("round-trips base64url and rejects other spellings", () => {
    const bytes = unhex("fbff00");
    expect(b64(bytes)).toBe("-_8A");
    expect(hex(unb64("-_8A")!)).toBe("fbff00");
    expect(unb64("+/8A")).toBeNull();
    expect(hex(unb64("-_8")!)).toBe("fbff");
    expect(unb64("-_9")).toBeNull();
  });
});

describe("relay signatures", () => {
  const r = vectors.relay;
  const host = key("host");
  const device = key("device");

  it("verifies auth signatures", async () => {
    const challenge = unhex(r.challenge);
    const hostKey = (await importKey(unhex(host.public)))!;
    const deviceKey = (await importKey(unhex(device.public)))!;
    const hostMsg = relayAuthMessage(unhex(host.id_hex), unhex(host.id_hex), challenge);
    const deviceMsg = relayAuthMessage(unhex(host.id_hex), unhex(device.id_hex), challenge);
    expect(hex(hostMsg)).toBe(r.host_auth_message);
    expect(hex(deviceMsg)).toBe(r.device_auth_message);
    expect(await verify(hostKey, hostMsg, unhex(r.host_auth_sig))).toBe(true);
    expect(await verify(deviceKey, deviceMsg, unhex(r.device_auth_sig))).toBe(true);
    expect(await verify(deviceKey, hostMsg, unhex(r.host_auth_sig))).toBe(false);
  });

  it("verifies the device list signature", async () => {
    const hostKey = (await importKey(unhex(host.public)))!;
    const msg = deviceListMessage(unhex(host.id_hex), r.device_list);
    expect(hex(msg)).toBe(r.device_list_message);
    expect(await verify(hostKey, msg, unhex(r.device_list_sig))).toBe(true);
    expect(await verify(hostKey, deviceListMessage(unhex(host.id_hex), r.device_list + " "), unhex(r.device_list_sig))).toBe(false);
  });

  it("rejects invalid keys", async () => {
    expect(await importKey(new Uint8Array(65))).toBeNull();
    expect(await importKey(unhex(host.public).subarray(0, 64))).toBeNull();
  });
});

describe("frames", () => {
  it("encodes like the daemon", () => {
    for (const f of vectors.relay.frames) {
      const frame = { kind: f.kind, flags: f.flags, peer: unhex(f.peer), payload: unhex(f.payload) };
      expect(hex(encode(frame))).toBe(f.frame);
      const back = decode(unhex(f.frame))!;
      expect(back.kind).toBe(f.kind);
      expect(back.flags).toBe(f.flags);
      expect(hex(back.peer)).toBe(f.peer);
      expect(hex(back.payload)).toBe(f.payload);
    }
  });

  it("rejects the invalid frames", () => {
    for (const f of vectors.relay.invalid_frames) expect(decode(unhex(f))).toBeNull();
  });

  it("rejects short and oversized frames", () => {
    expect(decode(new Uint8Array(17))).toBeNull();
    expect(decode(new Uint8Array(18 + 512 * 1024 + 1))).toBeNull();
  });
});
