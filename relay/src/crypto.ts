// Identities and encodings shared with the daemon and the app (docs/spec/06-security.md#keys).

const BASE32 = "abcdefghijklmnopqrstuvwxyz234567";

export function concat(...parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let o = 0;
  for (const p of parts) {
    out.set(p, o);
    o += p.length;
  }
  return out;
}

export const utf8 = (s: string): Uint8Array => new TextEncoder().encode(s);

export function equal(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a[i] ^ b[i];
  return d === 0;
}

/** Lowercase base32 without padding. */
export function encodeId(bytes: Uint8Array): string {
  let out = "";
  let bits = 0;
  let value = 0;
  for (const b of bytes) {
    value = (value << 8) | b;
    bits += 8;
    while (bits >= 5) {
      out += BASE32[(value >>> (bits - 5)) & 31];
      bits -= 5;
    }
  }
  if (bits > 0) out += BASE32[(value << (5 - bits)) & 31];
  return out;
}

/** Decodes a 16-byte id; null if it isn't one. */
export function decodeId(s: string): Uint8Array | null {
  if (s.length !== 26) return null;
  const out = new Uint8Array(16);
  let bits = 0;
  let value = 0;
  let o = 0;
  for (const c of s) {
    const v = BASE32.indexOf(c);
    if (v < 0) return null;
    value = ((value << 5) | v) & 0xffff;
    bits += 5;
    if (bits >= 8) {
      if (o < 16) out[o] = (value >>> (bits - 8)) & 0xff;
      o++;
      bits -= 8;
    }
  }
  // 26 chars carry 130 bits: the last 2 must be zero, so each id has one spelling.
  if (o !== 16 || (value & ((1 << bits) - 1)) !== 0) return null;
  return out;
}

export function b64(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function unb64(s: string): Uint8Array | null {
  if (!/^[A-Za-z0-9_-]*$/.test(s) || s.length % 4 === 1) return null;
  try {
    const bin = atob(s.replace(/-/g, "+").replace(/_/g, "/"));
    const out = Uint8Array.from(bin, (c) => c.charCodeAt(0));
    return b64(out) === s ? out : null;
  } catch {
    return null;
  }
}

export function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export function unhex(s: string): Uint8Array {
  return Uint8Array.from(s.match(/../g) ?? [], (h) => parseInt(h, 16));
}

export async function sha256(...parts: Uint8Array[]): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", concat(...parts)));
}

/** Compressed SEC1 form of an uncompressed P-256 point. */
function compress(pub: Uint8Array): Uint8Array {
  const out = new Uint8Array(33);
  out[0] = 2 | (pub[64] & 1);
  out.set(pub.subarray(1, 33), 1);
  return out;
}

/** Host and device ids: the first 16 bytes of SHA-256 over the compressed key. */
export async function idOf(pub: Uint8Array): Promise<Uint8Array> {
  return (await sha256(compress(pub))).subarray(0, 16);
}

/** Imports a 65-byte uncompressed P-256 key; null if it isn't a valid point. */
export async function importKey(pub: Uint8Array): Promise<CryptoKey | null> {
  if (pub.length !== 65 || pub[0] !== 4) return null;
  try {
    return await crypto.subtle.importKey("raw", pub, { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
  } catch {
    return null;
  }
}

/** ECDSA P-256 / SHA-256 over `msg`, signature as raw r || s. */
export async function verify(key: CryptoKey, msg: Uint8Array, sig: Uint8Array): Promise<boolean> {
  if (sig.length !== 64) return false;
  try {
    return await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, sig, msg);
  } catch {
    return false;
  }
}

export function relayAuthMessage(hostId: Uint8Array, clientId: Uint8Array, challenge: Uint8Array): Uint8Array {
  return concat(utf8("rca-relay-auth-v1"), hostId, clientId, challenge);
}

export function deviceListMessage(hostId: Uint8Array, list: string): Uint8Array {
  return concat(utf8("rca-devices/1"), hostId, utf8(list));
}
