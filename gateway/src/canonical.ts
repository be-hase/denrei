// The byte strings that are signed or MACed (docs/spec/04-transport.md#canonical-forms).

import { concat, utf8 } from "./bytes";

export const CTX_BINDING = "denrei-binding/1";
export const CTX_ADDRESS = "denrei-push-address/1";
export const CTX_REQUEST = "denrei-push-request/1";
export const CTX_BIND = "denrei-bind/1";
export const CTX_BIND_CONFIRM = "denrei-bind-confirm/1";
export const CTX_BIND_RENEW = "denrei-bind-renew/1";
export const CTX_BIND_CHILD = "denrei-bind-child/1";
export const BIND_KEY_SALT = "denrei-bind-key/1";

/** A binding is valid for 400 days. */
export const BINDING_LIFETIME = 400 * 86_400;

/** `lp(x)`: the UTF-8 length of `x` as 2 bytes big-endian, then the bytes. */
export function lp(x: string): Uint8Array {
  const b = utf8(x);
  if (b.length > 0xffff) throw new RangeError("lp: longer than 65535 bytes");
  return concat(new Uint8Array([b.length >> 8, b.length & 0xff]), b);
}

/** `u64(t)`: `t` as 8 bytes big-endian. */
export function u64(t: number): Uint8Array {
  if (!Number.isSafeInteger(t) || t < 0) throw new RangeError("u64: not a non-negative integer");
  const out = new Uint8Array(8);
  new DataView(out.buffer).setBigUint64(0, BigInt(t));
  return out;
}

/** What a signature over a signed object covers: the context, then the body text as sent. */
export function signedBytes(context: string, body: string): Uint8Array {
  return concat(utf8(context), utf8(body));
}

/** The input of the bind challenge's HMAC. `owner` is the base64url text of the key. */
export function challengeInput(
  env: string,
  topic: string,
  token: string,
  app: string,
  owner: string,
  t: number,
): Uint8Array {
  return concat(utf8(CTX_BIND), lp(env), lp(topic), lp(token), lp(app), lp(owner), u64(t));
}

/** What the owner signs to confirm a challenge: the context, then the 32 raw bytes of `c`. */
export function confirmMessage(c: Uint8Array): Uint8Array {
  return concat(utf8(CTX_BIND_CONFIRM), c);
}

/**
 * What the owner signs to get a child binding for a Live Activity token; `parentSig` is the
 * parent binding's `sig` text.
 */
export function childMessage(parentSig: string, app: string, token: string, t: number): Uint8Array {
  return concat(utf8(CTX_BIND_CHILD), lp(parentSig), lp(app), lp(token), u64(t));
}

/** What the owner signs to renew a binding; `bindingSig` is the binding's `sig` text. */
export function renewMessage(bindingSig: string, t: number): Uint8Array {
  return concat(utf8(CTX_BIND_RENEW), lp(bindingSig), u64(t));
}
