// Notifications: a host's request to notify a device, checked, and handed to APNs or FCM
// (docs/spec/04-transport.md#notifications).

import type { ApnsKey, Environment, PushResult } from "./apns";
import { sendApns } from "./apns";
import { b64url, concat, lp, unb64url, utf8 } from "./bytes";
import { hpkeOpen, p256PublicKey, p256Verify } from "./crypto";
import { Refusal, forbidden, malformed } from "./errors";
import type { FcmKey } from "./fcm";
import { sendFcm } from "./fcm";
import { decodeBody, parseJson, readSigned } from "./objects";
import { isUnixTime, key, sig } from "./relay";

export const CTX_ADDRESS = "denrei-notify-address/1";
export const CTX_REQUEST = "denrei-notify-request/1";
export const CTX_TOKEN = "denrei-notify-token/1";

/** The furthest ahead an address may expire, in seconds: 30 days, and one for clocks. */
export const MAX_AHEAD = 31 * 86_400;
/** How old a request may be, and how far ahead of the gateway's clock, in seconds. */
export const REQUEST_AGE = 300;
export const REQUEST_AHEAD = 60;
/** The largest sealed message, as base64url text: APNs and FCM take 4,096 bytes in all. */
export const MAX_MESSAGE = 3 * 1024;
const MAX_TOKEN = 512;
const MAX_HUBS = 4;
/** How long the service keeps a notification for a device that is off, in seconds. */
export const KEPT = 86_400;

/** What a deployment needs to send notifications. */
export interface NotifyConfig {
  /** The key that device tokens are sealed to. */
  key: CryptoKey;
  /** What each service needs, or why it can't be used. */
  apns: ApnsKey | NotSetUp;
  fcm: FcmKey | NotSetUp;
  /** The bundle identifiers and package names of the deployment's apps. */
  apps: string[];
}

/** Who delivers, and with APNs in which environment. */
export type Service = { name: "apns"; env: Environment } | { name: "fcm" };

/** A checked request. */
export interface Notification {
  /** The host signing key, base64url of the SEC1 point. */
  host: string;
  /** The device signing key, the same. */
  device: string;
  app: string;
  service: Service;
  /** The token, sealed. */
  token: Uint8Array;
  replaces: string;
  message: string;
}

/** 16 bytes, as base64url. */
function id(v: unknown, what: string): string {
  const raw = typeof v === "string" ? unb64url(v) : null;
  if (raw === null || raw.length !== 16) throw malformed(`${what}: not 16 bytes`);
  return v as string;
}

interface Address {
  device: string;
  host: string;
  app: string;
  service: Service;
  token: Uint8Array;
  expires: number;
}

function readService({ service, env }: Record<string, unknown>): Service {
  if (service === "apns") {
    if (env !== "development" && env !== "production") throw malformed("address.env: development or production");
    return { name: service, env };
  }
  if (service !== "fcm") throw malformed("address.service: not apns or fcm");
  if (env !== undefined) throw malformed("address.env: only with apns");
  return { name: service };
}

function readAddress(o: Record<string, unknown>): Address {
  if (o.v !== 1) throw malformed("address.v: not 1");
  const { device, host, app } = o;
  if (typeof device !== "string" || typeof host !== "string") throw malformed("address: device and host");
  if (!Number.isSafeInteger(o.enrollment)) throw malformed("address.enrollment: not an integer");
  const service = readService(o);
  if (typeof app !== "string" || app === "") throw malformed("address.app: not a string");
  const token = typeof o.token === "string" ? unb64url(o.token) : null;
  if (token === null || token.length > MAX_TOKEN + 65 + 16) throw malformed("address.token");
  if (o.hubs !== undefined && (!Array.isArray(o.hubs) || o.hubs.length > MAX_HUBS)) throw malformed("address.hubs");
  if (!isUnixTime(o.expires)) throw malformed("address.expires: not a Unix time");
  return { device, host, app, service, token, expires: o.expires };
}

interface Request {
  t: number;
  address: string;
  replaces: string;
  message: string;
}

function readRequest(o: Record<string, unknown>): Request {
  if (o.v !== 1) throw malformed("request.v: not 1");
  id(o.id, "request.id");
  if (!isUnixTime(o.t)) throw malformed("request.t: not a Unix time");
  if (typeof o.address !== "string") throw malformed("request.address: not a string");
  const replaces = id(o.replaces, "request.replaces");
  if (typeof o.message !== "string" || o.message === "" || unb64url(o.message) === null) {
    throw malformed("request.message: not base64url");
  }
  if (o.message.length > MAX_MESSAGE) throw malformed("request.message: too large");
  return { t: o.t, address: o.address, replaces, message: o.message };
}

async function sha256(text: string): Promise<string> {
  return b64url(new Uint8Array(await crypto.subtle.digest("SHA-256", utf8(text))));
}

/**
 * Checks a `POST /v1/notify` body: the address is the device's and still good, and the request
 * is by the host the address names, for this address, and fresh.
 */
export async function checkNotify(text: string, now: number): Promise<Notification> {
  const outer = parseJson(text, "notify");
  const addressSigned = readSigned(outer.address, "address");
  const requestSigned = readSigned(outer.request, "request");
  const address = readAddress(decodeBody(addressSigned, "address"));
  const device = await key(address.device, "address.device");
  const addressBytes = concat(utf8(CTX_ADDRESS), utf8(addressSigned.body));
  if (!(await p256Verify(device, addressBytes, sig(addressSigned.sig, "address.sig")))) throw forbidden("address signature");
  if (address.expires <= now || address.expires > now + MAX_AHEAD) throw forbidden("address expired");
  const host = await key(address.host, "address.host");
  const requestBytes = concat(utf8(CTX_REQUEST), utf8(requestSigned.body));
  if (!(await p256Verify(host, requestBytes, sig(requestSigned.sig, "request.sig")))) throw forbidden("request signature");
  const request = readRequest(decodeBody(requestSigned, "request"));
  if (request.address !== (await sha256(addressSigned.body))) throw forbidden("request for another address");
  if (request.t > now + REQUEST_AHEAD || now > request.t + REQUEST_AGE) throw forbidden("request not fresh");
  const { device: deviceKey, host: hostKey, app, service, token } = address;
  return { host: hostKey, device: deviceKey, app, service, token, replaces: request.replaces, message: request.message };
}

/** The id of a host: the first 16 bytes of SHA-256 over its compressed key, in base32. */
export async function hostId(hostKey: string): Promise<string> {
  const raw = unb64url(hostKey);
  if (raw === null || (await p256PublicKey(raw)) === null) throw malformed("host: not a P-256 public key");
  const compressed = concat(new Uint8Array([raw[64]! % 2 === 0 ? 2 : 3]), raw.subarray(1, 33));
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", compressed)).subarray(0, 16);
  const letters = "abcdefghijklmnopqrstuvwxyz234567";
  const bits = Array.from(digest, (b) => b.toString(2).padStart(8, "0")).join("");
  return bits.match(/.{1,5}/g)!.map((five) => letters[parseInt(five.padEnd(5, "0"), 2)]).join("");
}

/**
 * What APNs gets. The text is one of the app's, in the device's language; the app's extension
 * puts what the message says in its place, when it opens.
 */
export async function payload(n: Pick<Notification, "host" | "message">): Promise<unknown> {
  return {
    aps: {
      alert: { "loc-key": "Something needs you in Denrei" },
      sound: "default",
      "mutable-content": 1,
    },
    denrei: { host: await hostId(n.host), message: n.message },
  };
}

/** What FCM hands to the app, which writes the text. FCM itself shows and replaces nothing. */
export async function data(n: Pick<Notification, "host" | "message" | "replaces">): Promise<Record<string, string>> {
  return { host: await hostId(n.host), message: n.message, replaces: n.replaces };
}

/** A service of the deployment that isn't set up. The message names what is missing, no value. */
export class NotSetUp extends Error {}

/** Opens the token, asks `mayTake` whether it is within its limit, and sends. */
export async function deliver(
  n: Notification,
  cfg: NotifyConfig,
  now: number,
  fetcher: typeof fetch,
  mayTake: (token: string) => Promise<void>,
): Promise<PushResult> {
  const open = async () => {
    const token = await hpkeOpen(cfg.key, concat(utf8(CTX_TOKEN), lp(n.device)), n.token);
    if (token === null || token.length === 0) throw new Refusal(403, "address token");
    await mayTake(b64url(token));
    return token;
  };
  if (n.service.name === "fcm") {
    if (cfg.fcm instanceof NotSetUp) throw cfg.fcm;
    // An installation id is plain ASCII; FCM refuses what isn't one.
    const fid = new TextDecoder().decode(await open());
    return sendFcm(fetcher, cfg.fcm, now, { fid, app: n.app, ttl: KEPT, data: await data(n) });
  }
  if (cfg.apns instanceof NotSetUp) throw cfg.apns;
  return sendApns(fetcher, cfg.apns, now, {
    env: n.service.env,
    topic: n.app,
    token: await open(),
    collapseId: n.replaces,
    expiration: now + KEPT,
    payload: await payload(n),
  });
}
