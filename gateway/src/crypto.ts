// Signatures and keys: P-256 ECDSA for owners and senders, Ed25519 for the gateway's
// bindings, and the keys derived from the gateway key.

import { concat, equalBytes, unb64, utf8 } from "./bytes";
import { BIND_KEY_SALT } from "./canonical";

const P256 = { name: "ECDSA", namedCurve: "P-256" } as const;
const ECDSA_SHA256 = { name: "ECDSA", hash: "SHA-256" } as const;

/**
 * Imports a P-256 public key: the 65-byte SEC1 uncompressed point. Returns null for
 * anything else, including points not on the curve.
 */
export async function p256PublicKey(raw: Uint8Array): Promise<CryptoKey | null> {
  if (raw.length !== 65 || raw[0] !== 0x04) return null;
  try {
    return await crypto.subtle.importKey("raw", raw, P256, false, ["verify"]);
  } catch {
    return null;
  }
}

/**
 * Checks a P-256 ECDSA signature over SHA-256 of `message`, given as 64 bytes `r || s`.
 * Either form of `s` is accepted (docs/spec/06-security.md#keys): WebCrypto applies no
 * low-S rule.
 */
export async function p256Verify(
  key: CryptoKey,
  message: Uint8Array,
  sig: Uint8Array,
): Promise<boolean> {
  if (sig.length !== 64) return false;
  try {
    return await crypto.subtle.verify(ECDSA_SHA256, key, sig, message);
  } catch {
    return false;
  }
}

/** Signs with a P-256 key; the result is 64 bytes `r || s`. */
export async function p256Sign(key: CryptoKey, message: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.sign(ECDSA_SHA256, key, message));
}

/** Parses a PKCS#8 key given as PEM or as base64 DER. */
export function pkcs8Der(text: string): Uint8Array | null {
  const body = text.replace(/-----(BEGIN|END) [A-Z ]+-----/g, "");
  return unb64(body);
}

/** The fixed DER prefix of an Ed25519 PKCS#8 key without a public key (RFC 8410). */
const ED25519_PKCS8_PREFIX = new Uint8Array([
  0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
]);

/** The PKCS#8 form of a 32-byte Ed25519 seed. */
export function ed25519Pkcs8(seed: Uint8Array): Uint8Array {
  if (seed.length !== 32) throw new RangeError("an Ed25519 seed is 32 bytes");
  return concat(ED25519_PKCS8_PREFIX, seed);
}

export interface GatewayKey {
  /** The Ed25519 public key, 32 bytes. */
  readonly publicKey: Uint8Array;
  /** `K_bind` as an HMAC-SHA-256 key. */
  readonly bindKey: CryptoKey;
  /** A separate HMAC key for naming rate-limit counters, so they don't hold raw tokens or IPs. */
  readonly limitKey: CryptoKey;
  sign(message: Uint8Array): Promise<Uint8Array>;
  verify(message: Uint8Array, sig: Uint8Array): Promise<boolean>;
}

/** `HKDF-SHA-256(salt, ikm = seed, info = "", 32)`. */
export async function deriveKey(salt: string, seed: Uint8Array): Promise<Uint8Array> {
  const ikm = await crypto.subtle.importKey("raw", seed, "HKDF", false, ["deriveBits"]);
  const bits = await crypto.subtle.deriveBits(
    { name: "HKDF", hash: "SHA-256", salt: utf8(salt), info: new Uint8Array(0) },
    ikm,
    256,
  );
  return new Uint8Array(bits);
}

export async function hmacKey(raw: Uint8Array): Promise<CryptoKey> {
  return crypto.subtle.importKey("raw", raw, { name: "HMAC", hash: "SHA-256" }, false, [
    "sign",
    "verify",
  ]);
}

export async function hmac(key: CryptoKey, message: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.sign("HMAC", key, message));
}

/** Compares a MAC in constant time. */
export async function hmacVerify(
  key: CryptoKey,
  message: Uint8Array,
  mac: Uint8Array,
): Promise<boolean> {
  if (mac.length !== 32) return false;
  return crypto.subtle.verify("HMAC", key, mac, message);
}

/**
 * Loads `GATEWAY_KEY`: an Ed25519 private key in PKCS#8, as base64 DER or PEM. The 32-byte
 * seed inside it is the input of `K_bind`.
 */
export async function loadGatewayKey(text: string): Promise<GatewayKey> {
  const der = pkcs8Der(text);
  if (
    der === null ||
    der.length !== 48 ||
    !equalBytes(der.subarray(0, ED25519_PKCS8_PREFIX.length), ED25519_PKCS8_PREFIX)
  ) {
    throw new Error("GATEWAY_KEY is not an Ed25519 private key in PKCS#8");
  }
  return gatewayKeyFromSeed(der.subarray(16));
}

export async function gatewayKeyFromSeed(seed: Uint8Array): Promise<GatewayKey> {
  const priv = await crypto.subtle.importKey("pkcs8", ed25519Pkcs8(seed), "Ed25519", true, [
    "sign",
  ]);
  const jwk = (await crypto.subtle.exportKey("jwk", priv)) as JsonWebKey;
  const publicKey = unb64(jwk.x!.replace(/-/g, "+").replace(/_/g, "/"))!;
  const pub = await crypto.subtle.importKey("raw", publicKey, "Ed25519", false, ["verify"]);
  const bindKey = await hmacKey(await deriveKey(BIND_KEY_SALT, seed));
  const limitKey = await hmacKey(await deriveKey("denrei-limit-key/1", seed));
  return {
    publicKey,
    bindKey,
    limitKey,
    async sign(message) {
      return new Uint8Array(await crypto.subtle.sign("Ed25519", priv, message));
    },
    async verify(message, sig) {
      if (sig.length !== 64) return false;
      try {
        return await crypto.subtle.verify("Ed25519", pub, sig, message);
      } catch {
        return false;
      }
    },
  };
}
