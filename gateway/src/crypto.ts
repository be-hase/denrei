// Signatures and MACs: P-256 ECDSA for hosts and senders, HMAC-SHA-256 for naming counters.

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
