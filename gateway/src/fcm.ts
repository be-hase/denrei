// Sending to Android devices through Firebase Cloud Messaging (HTTP v1), as a Google service
// account whose key signs for an access token.

import type { PushResult } from "./apns";
import { b64url, utf8 } from "./bytes";
import { rsaSign } from "./crypto";

const TOKEN_URL = "https://oauth2.googleapis.com/token";
const SCOPE = "https://www.googleapis.com/auth/firebase.messaging";
/** An access token lasts an hour; it is used for 50 minutes. In seconds. */
export const ACCESS_REUSE = 50 * 60;
/** How long Google may take for both requests, in ms: a hub waits 10 s for the gateway. */
const TIMEOUT = 8_000;
/** The longest wait asked for, in seconds: the Mac gives up after 5 minutes. */
const MAX_WAIT = 90;

export interface FcmKey {
  key: CryptoKey;
  /** The service account. */
  email: string;
  project: string;
}

export interface FcmPush {
  /** The app's Firebase installation id. */
  fid: string;
  /** The package name. */
  app: string;
  /** How long FCM keeps it for a device that is off, in seconds. */
  ttl: number;
  data: Record<string, string>;
}

/**
 * The access token in use, and the key it is by. Kept once it is here: a Worker's requests can't
 * wait for each other's fetches, so two that need a new one each ask.
 */
let current: { by: FcmKey; at: number; token: string } | undefined;

/** Google said no to the service account; anything else may pass. */
class Denied extends Error {}

async function askToken(fetcher: typeof fetch, by: FcmKey, now: number, signal: AbortSignal): Promise<string> {
  const part = (v: unknown) => b64url(utf8(JSON.stringify(v)));
  const claims = { iss: by.email, scope: SCOPE, aud: TOKEN_URL, iat: now, exp: now + 3600 };
  const input = `${part({ alg: "RS256", typ: "JWT" })}.${part(claims)}`;
  const assertion = `${input}.${b64url(await rsaSign(by.key, utf8(input)))}`;
  const res = await fetcher(TOKEN_URL, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({ grant_type: "urn:ietf:params:oauth:grant-type:jwt-bearer", assertion }).toString(),
    signal,
  });
  if (res.status !== 200) {
    await res.body?.cancel();
    if (res.status === 429 || res.status >= 500) throw new Error();
    throw new Denied(`access token ${res.status}`);
  }
  const body = (await res.json()) as { access_token?: unknown } | null;
  if (typeof body?.access_token !== "string") throw new Error();
  return body.access_token;
}

async function accessToken(fetcher: typeof fetch, by: FcmKey, now: number, signal: AbortSignal): Promise<string> {
  if (current?.by !== by || now - current.at >= ACCESS_REUSE || now < current.at) {
    current = { by, at: now, token: await askToken(fetcher, by, now, signal) };
  }
  return current.token;
}

/** FCM's own code in an error, or Google's general one. */
function codeOf(body: unknown): string {
  const error = (body as { error?: { status?: unknown; details?: unknown } } | null)?.error;
  const details = Array.isArray(error?.details) ? (error.details as ({ errorCode?: unknown } | null)[]) : [];
  const own = details.map((d) => d?.errorCode).find((c) => typeof c === "string");
  return String(own ?? error?.status ?? "");
}

export async function sendFcm(fetcher: typeof fetch, by: FcmKey, now: number, push: FcmPush): Promise<PushResult> {
  const signal = AbortSignal.timeout(TIMEOUT);
  let res: Response;
  let token: string;
  let code = "";
  try {
    token = await accessToken(fetcher, by, now, signal);
    res = await fetcher(`https://fcm.googleapis.com/v1/projects/${by.project}/messages:send`, {
      method: "POST",
      headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
      // Data alone: the app opens it and shows the notification itself.
      body: JSON.stringify({
        message: {
          fid: push.fid,
          android: { priority: "HIGH", ttl: `${push.ttl}s`, restricted_package_name: push.app },
          data: push.data,
        },
      }),
      signal,
    });
    if (res.status === 200) {
      await res.body?.cancel();
      return { is: "sent" };
    }
    code = codeOf(await res.json().catch(() => null));
  } catch (e) {
    if (e instanceof Denied) return { is: "refused", reason: e.message };
    return { is: "later", reason: "unreachable", retryAfter: 15 };
  }
  const why = `${res.status} ${code}`.trim();
  if (code === "UNREGISTERED" || code === "SENDER_ID_MISMATCH") return { is: "gone", reason: why };
  if (res.status === 401) {
    // The next request asks for a new one.
    if (current?.token === token) current = undefined;
    return { is: "later", reason: why, retryAfter: 5 };
  }
  if (res.status === 429 || res.status >= 500) {
    const asked = Number(res.headers.get("retry-after"));
    // Over its quota, FCM wants a minute at least.
    const least = res.status === 429 ? 60 : 15;
    const wait = Number.isFinite(asked) && asked > 0 ? Math.ceil(asked) : least;
    return { is: "later", reason: why, retryAfter: Math.min(wait, MAX_WAIT) };
  }
  return { is: "refused", reason: why };
}
