// Signatures and MACs: P-256 ECDSA for hosts, senders and the APNs provider token,
// RSA for the service account of FCM,
// HMAC-SHA-256 for naming counters. And what is sealed to the gateway: HPKE.

import { Aes256Gcm, CipherSuite, DhkemP256HkdfSha256, HkdfSha256 } from "@hpke/core";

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

export async function hmacKey(raw: Uint8Array): Promise<CryptoKey> {
  return crypto.subtle.importKey("raw", raw, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
}

export async function hmac(key: CryptoKey, message: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.sign("HMAC", key, message));
}

const pemBytes = (pem: string) =>
  Uint8Array.from(atob(pem.replace(/-----(BEGIN|END) [A-Z ]+-----|\s/g, "")), (c) => c.charCodeAt(0));

/** Imports the key that signs APNs provider tokens: a PKCS#8 key in PEM, Apple's `.p8` file. */
export async function p256SigningKey(pem: string): Promise<CryptoKey> {
  return crypto.subtle.importKey("pkcs8", pemBytes(pem), P256, false, ["sign"]);
}

const RS256 = { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" } as const;

/** Imports a Google service account's key: RSA, PKCS#8 in PEM. */
export async function rsaSigningKey(pem: string): Promise<CryptoKey> {
  return crypto.subtle.importKey("pkcs8", pemBytes(pem), RS256, false, ["sign"]);
}

export async function rsaSign(key: CryptoKey, message: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.sign(RS256.name, key, message));
}

export async function p256Sign(key: CryptoKey, message: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.sign(ECDSA_SHA256, key, message));
}

/** The suite of everything that is sealed (docs/spec/06-security.md#sealed-messages). */
const suite = new CipherSuite({ kem: new DhkemP256HkdfSha256(), kdf: new HkdfSha256(), aead: new Aes256Gcm() });

/** Imports a P-256 private key for `hpkeOpen`: the 32-byte scalar. */
export async function hpkePrivateKey(raw: Uint8Array): Promise<CryptoKey> {
  return suite.kem.deserializePrivateKey(raw);
}

/** Opens `enc (65) || ciphertext`, sealed in HPKE's base mode under `info`. Null when it doesn't open. */
export async function hpkeOpen(key: CryptoKey, info: Uint8Array, sealed: Uint8Array): Promise<Uint8Array | null> {
  if (sealed.length < 65 + 16 || sealed[0] !== 0x04) return null;
  try {
    const opened = await suite.open({ recipientKey: key, enc: sealed.slice(0, 65), info }, sealed.slice(65));
    return new Uint8Array(opened);
  } catch {
    return null;
  }
}
