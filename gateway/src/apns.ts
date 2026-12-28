// Sending to APNs, authenticated with an ES256 provider token.

import { b64url, hex, utf8 } from "./bytes";
import { p256Sign } from "./crypto";

export type Environment = "development" | "production";

const HOSTS: Record<Environment, string> = {
  development: "https://api.sandbox.push.apple.com",
  production: "https://api.push.apple.com",
};

/**
 * How long a provider token is used, in seconds. APNs refuses one older than an hour, and
 * refuses new ones that come more often than every 20 minutes.
 */
export const TOKEN_REUSE = 50 * 60;
/** How long APNs may take to answer, in ms: a hub waits 10 s for the gateway. */
const TIMEOUT = 8_000;

export interface ApnsKey {
  key: CryptoKey;
  keyId: string;
  teamId: string;
}

export interface Push {
  env: Environment;
  /** The bundle identifier. */
  topic: string;
  token: Uint8Array;
  collapseId: string;
  /** Unix time, seconds: until when APNs keeps it for a device that is off. */
  expiration: number;
  payload: unknown;
}

/** What became of a push, with APNs and with FCM. */
export type PushResult =
  | { is: "sent" }
  /** The token is no longer good, or not for this app. */
  | { is: "gone"; reason: string }
  | { is: "later"; reason: string; retryAfter: number }
  /** The service refuses the gateway's key, or the request. */
  | { is: "refused"; reason: string };

/** The provider token in use, and the key it is by. Requests that need a new one share it. */
let current: { by: ApnsKey; iat: number; jwt: Promise<string> } | undefined;

async function makeToken(by: ApnsKey, iat: number): Promise<string> {
  const part = (v: unknown) => b64url(utf8(JSON.stringify(v)));
  const input = `${part({ alg: "ES256", kid: by.keyId })}.${part({ iss: by.teamId, iat })}`;
  return `${input}.${b64url(await p256Sign(by.key, utf8(input)))}`;
}

export function providerToken(by: ApnsKey, now: number): Promise<string> {
  if (current?.by !== by || now - current.iat >= TOKEN_REUSE || now < current.iat) {
    const made = { by, iat: now, jwt: makeToken(by, now) };
    current = made;
    made.jwt.catch(() => {
      if (current === made) current = undefined;
    });
  }
  return current.jwt;
}

/** Waits as APNs asks, within a minute and a half: the Mac gives up after 5 minutes. */
function retryAfter(res: Response): number {
  const asked = Number(res.headers.get("retry-after"));
  return Number.isFinite(asked) && asked > 0 ? Math.min(Math.ceil(asked), 90) : 15;
}

export async function sendApns(fetcher: typeof fetch, by: ApnsKey, now: number, push: Push): Promise<PushResult> {
  const jwt = await providerToken(by, now);
  let res: Response;
  let reason = "";
  try {
    res = await fetcher(`${HOSTS[push.env]}/3/device/${hex(push.token)}`, {
      method: "POST",
      headers: {
        authorization: `bearer ${jwt}`,
        "apns-push-type": "alert",
        "apns-priority": "10",
        "apns-topic": push.topic,
        "apns-collapse-id": push.collapseId,
        "apns-expiration": String(push.expiration),
        "content-type": "application/json",
      },
      body: JSON.stringify(push.payload),
      signal: AbortSignal.timeout(TIMEOUT),
    });
    const text = await res.text();
    if (res.status === 200) return { is: "sent" };
    const body: unknown = text === "" ? null : JSON.parse(text);
    if (typeof body === "object" && body !== null && "reason" in body) reason = String(body.reason);
  } catch {
    return { is: "later", reason: "unreachable", retryAfter: 15 };
  }
  const why = `${res.status} ${reason}`.trim();
  if (res.status === 410 || reason === "BadDeviceToken" || reason === "DeviceTokenNotForTopic") return { is: "gone", reason: why };
  if (reason === "ExpiredProviderToken") {
    // The next request makes a new one.
    if (current !== undefined && (await current.jwt) === jwt) current = undefined;
    return { is: "later", reason: why, retryAfter: 5 };
  }
  if (res.status === 429 || res.status >= 500) return { is: "later", reason: why, retryAfter: retryAfter(res) };
  return { is: "refused", reason: why };
}
