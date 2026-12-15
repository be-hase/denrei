// Sending to APNs with token-based authentication (an ES256 provider token).

import { b64url, utf8 } from "./bytes";
import { p256Sign, pkcs8Der } from "./crypto";
import type { Environment } from "./objects";
import type { ApnsPlan } from "./payloads";

export const APNS_HOSTS: Record<Environment, string> = {
  sandbox: "https://api.sandbox.push.apple.com",
  production: "https://api.push.apple.com",
};

/**
 * How long a provider token is reused, in seconds. APNs refuses tokens older than an hour,
 * and refuses refreshes more often than every 20 minutes.
 */
export const TOKEN_REUSE = 50 * 60;

export interface ApnsCredentials {
  keyP8: string;
  keyId: string;
  teamId: string;
}

export interface ApnsSend {
  token: string;
  plan: ApnsPlan;
  /** The JSON text of `plan.payload`, as measured against the size limit. */
  payload: string;
  /** Unix time; also the APNs expiration. */
  expiration: number;
  collapseId?: string;
  /** A UUID for APNs's logs. */
  apnsId?: string;
}

export type ApnsResult =
  | { ok: true }
  | { ok: false; status: number; reason: string; unregistered: boolean };

interface CachedToken {
  /** Shared by every request that needs a token while it is being made. */
  jwt: Promise<string>;
  /** The token, once made. */
  value?: string;
  iat: number;
}

/** Imported keys and provider tokens, per credentials, for the isolate's lifetime. */
const keys = new Map<string, Promise<CryptoKey>>();
const tokens = new Map<string, CachedToken>();

function cacheKey(c: ApnsCredentials): string {
  return `${c.teamId}\n${c.keyId}\n${c.keyP8}`;
}

async function signingKey(c: ApnsCredentials): Promise<CryptoKey> {
  const k = cacheKey(c);
  let key = keys.get(k);
  if (key === undefined) {
    const der = pkcs8Der(c.keyP8);
    if (der === null) throw new Error("APNS_KEY_P8 is not a PKCS#8 key");
    key = crypto.subtle.importKey("pkcs8", der, { name: "ECDSA", namedCurve: "P-256" }, false, [
      "sign",
    ]);
    keys.set(k, key);
    key.catch(() => keys.delete(k));
  }
  return key;
}

async function makeToken(c: ApnsCredentials, iat: number): Promise<string> {
  const header = b64url(utf8(JSON.stringify({ alg: "ES256", kid: c.keyId })));
  const claims = b64url(utf8(JSON.stringify({ iss: c.teamId, iat })));
  const input = `${header}.${claims}`;
  const sig = await p256Sign(await signingKey(c), utf8(input));
  return `${input}.${b64url(sig)}`;
}

/**
 * The provider token: a JWT with `alg` ES256, `kid`, `iss` (the team) and `iat`. Requests
 * that need a new one at the same time share one refresh.
 */
export function providerToken(c: ApnsCredentials, now: number): Promise<string> {
  const k = cacheKey(c);
  const cached = tokens.get(k);
  if (cached !== undefined && now - cached.iat < TOKEN_REUSE && now >= cached.iat) {
    return cached.jwt;
  }
  const entry: CachedToken = { jwt: makeToken(c, now), iat: now };
  tokens.set(k, entry);
  entry.jwt.then(
    (v) => {
      entry.value = v;
    },
    () => {
      if (tokens.get(k) === entry) tokens.delete(k);
    },
  );
  return entry.jwt;
}

/**
 * Drops the cached provider token if it is `jwt`, so the next request makes a new one. A
 * late failure of an older token leaves its replacement alone.
 */
export function dropProviderToken(c: ApnsCredentials, jwt: string): void {
  const k = cacheKey(c);
  if (tokens.get(k)?.value === jwt) tokens.delete(k);
}

export async function sendApns(
  fetcher: typeof fetch,
  env: Environment,
  creds: ApnsCredentials,
  now: number,
  send: ApnsSend,
): Promise<ApnsResult> {
  const jwt = await providerToken(creds, now);
  const headers: Record<string, string> = {
    authorization: `bearer ${jwt}`,
    "apns-push-type": send.plan.pushType,
    "apns-priority": String(send.plan.priority),
    "apns-topic": send.plan.topic,
    "apns-expiration": String(send.expiration),
    "content-type": "application/json",
  };
  if (send.collapseId !== undefined) headers["apns-collapse-id"] = send.collapseId;
  if (send.apnsId !== undefined) headers["apns-id"] = send.apnsId;

  let res: Response;
  try {
    res = await fetcher(`${APNS_HOSTS[env]}/3/device/${send.token}`, {
      method: "POST",
      headers,
      body: send.payload,
    });
  } catch {
    return { ok: false, status: 0, reason: "unreachable", unregistered: false };
  }
  if (res.status === 200) {
    await res.body?.cancel();
    return { ok: true };
  }
  let reason = "";
  try {
    const body = (await res.json()) as { reason?: unknown };
    if (typeof body.reason === "string") reason = body.reason;
  } catch {
    // No JSON body.
  }
  if (reason === "ExpiredProviderToken" || reason === "InvalidProviderToken") {
    dropProviderToken(creds, jwt);
  }
  const unregistered = res.status === 410 || (res.status === 400 && reason === "BadDeviceToken");
  return { ok: false, status: res.status, reason, unregistered };
}

/** Formats 16 bytes as a UUID, for `apns-id`. */
export function uuid(bytes: Uint8Array): string {
  const h = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}
