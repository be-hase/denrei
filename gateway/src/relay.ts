// The relay: a host's daemon keeps a WebSocket open to the host's Durable Object, and
// senders it granted reach it through that object (docs/spec/04-transport.md#relay).
// This file has the Worker's side: the checks that need no state, and the routing.

import { b64url, concat, unb64url, utf8 } from "./bytes";
import { lp } from "./canonical";
import { p256PublicKey, p256Verify } from "./crypto";
import { forbidden, malformed } from "./errors";
import { decodeBody, parseJson, readSigned, type Signed } from "./objects";

export const CTX_GRANT = "denrei-relay-grant/1";
export const CTX_RELAY_REQUEST = "denrei-relay-request/1";
export const CTX_HOST_AUTH = "denrei-relay-host/1";

/** How far a relay request's `t` may be from the gateway's clock, in seconds. */
export const REQUEST_WINDOW = 60;
/** The largest sealed message a relay request carries, as base64url text. */
export const MAX_MESSAGE = 6 * 1024;

export type Purpose = "peer" | "pair";

/** A grant: the host's signed permission for one sender key to send to it. */
export interface Grant {
  v: 1;
  /** The host signing key, base64url of the SEC1 point. */
  host: string;
  /** The sender's signing key, base64url of the SEC1 point. */
  sender: string;
  purpose: Purpose;
  expires: number;
}

/** A relay request's body, signed by the grant's sender. */
export interface RelayRequest {
  v: 1;
  /** 16 random bytes, base64url: a request is taken once. */
  id: string;
  /** Unix time, seconds. */
  t: number;
  /** The `sig` of the grant it uses. */
  grant: string;
  /** The sealed message, base64url. */
  message: string;
}

/** A checked request, ready for the host's object. */
export interface Relayed {
  host: string;
  sender: string;
  purpose: Purpose;
  id: string;
  message: string;
}

function isUnixTime(x: unknown): x is number {
  return typeof x === "number" && Number.isSafeInteger(x) && x >= 0;
}

/** A P-256 key given as base64url SEC1 text, or a refusal naming `what`. */
async function key(text: unknown, what: string): Promise<CryptoKey> {
  if (typeof text !== "string") throw malformed(`${what}: not a string`);
  const raw = unb64url(text);
  const k = raw === null ? null : await p256PublicKey(raw);
  if (k === null) throw malformed(`${what}: not a P-256 public key`);
  return k;
}

function sig(text: string, what: string): Uint8Array {
  const raw = unb64url(text);
  if (raw === null || raw.length !== 64) throw malformed(`${what}: not a 64-byte signature`);
  return raw;
}

export function readGrant(o: Record<string, unknown>): Grant {
  if (o.v !== 1) throw malformed("grant.v: not 1");
  if (typeof o.host !== "string" || typeof o.sender !== "string") throw malformed("grant: host and sender");
  if (o.purpose !== "peer" && o.purpose !== "pair") throw malformed("grant.purpose: peer or pair");
  if (!isUnixTime(o.expires)) throw malformed("grant.expires: not a Unix time");
  return { v: 1, host: o.host, sender: o.sender, purpose: o.purpose, expires: o.expires };
}

export function readRelayRequest(o: Record<string, unknown>): RelayRequest {
  if (o.v !== 1) throw malformed("request.v: not 1");
  const id = typeof o.id === "string" ? unb64url(o.id) : null;
  if (id === null || id.length !== 16) throw malformed("request.id: not 16 bytes");
  if (!isUnixTime(o.t)) throw malformed("request.t: not a Unix time");
  if (typeof o.grant !== "string") throw malformed("request.grant: not a string");
  if (typeof o.message !== "string" || o.message.length === 0 || unb64url(o.message) === null) {
    throw malformed("request.message: not base64url");
  }
  if (o.message.length > MAX_MESSAGE) throw malformed("request.message: too large");
  return { v: 1, id: o.id as string, t: o.t, grant: o.grant, message: o.message };
}

/**
 * Checks a `POST /v1/relay` body: the grant is the host's, unexpired, the request is the
 * grant's sender's, names that grant and is fresh. What needs state (whether the id was seen,
 * the budgets, whether the host is connected) is the host object's.
 */
export async function checkRelay(text: string, now: number): Promise<Relayed> {
  const outer = parseJson(text, "relay");
  const grantSigned: Signed = readSigned(outer.grant, "grant");
  const requestSigned: Signed = readSigned(outer.request, "request");
  const grant = readGrant(decodeBody(grantSigned, "grant"));
  const host = await key(grant.host, "grant.host");
  if (!(await p256Verify(host, concat(utf8(CTX_GRANT), utf8(grantSigned.body)), sig(grantSigned.sig, "grant.sig")))) {
    throw forbidden("grant signature");
  }
  if (now >= grant.expires) throw forbidden("grant expired");
  const sender = await key(grant.sender, "grant.sender");
  if (
    !(await p256Verify(
      sender,
      concat(utf8(CTX_RELAY_REQUEST), utf8(requestSigned.body)),
      sig(requestSigned.sig, "request.sig"),
    ))
  ) {
    throw forbidden("request signature");
  }
  const request = readRelayRequest(decodeBody(requestSigned, "request"));
  if (request.grant !== grantSigned.sig) throw forbidden("request for another grant");
  if (Math.abs(request.t - now) > REQUEST_WINDOW) throw forbidden("request not fresh");
  return { host: grant.host, sender: grant.sender, purpose: grant.purpose, id: request.id, message: request.message };
}

/** What the host signs to prove its key on a relay connection. */
export function hostAuthMessage(origin: string, nonce: Uint8Array): Uint8Array {
  return concat(utf8(CTX_HOST_AUTH), lp(origin), nonce);
}

/** Checks a host's proof of its key for a connection's challenge. */
export async function checkHostAuth(hostKey: string, origin: string, nonce: Uint8Array, proof: string): Promise<boolean> {
  let k: CryptoKey;
  try {
    k = await key(hostKey, "key");
  } catch {
    return false;
  }
  const s = unb64url(proof);
  if (s === null || s.length !== 64) return false;
  return p256Verify(k, hostAuthMessage(origin, nonce), s);
}

/** The name of a host's object: the host key's text, which `idFromName` hashes. */
export function roomName(hostKey: string): string {
  return hostKey;
}

export function randomId(bytes: number): string {
  return b64url(crypto.getRandomValues(new Uint8Array(bytes)));
}
