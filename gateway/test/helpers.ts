// Test helpers: the protocol vectors, keys, the test environment and requests.

import { env as workerEnv, exports as workerExports } from "cloudflare:workers";
import vectors from "../../protocol/vectors/denrei-1.json";
import { b64url, concat, unb64url, unhex, utf8 } from "../src/bytes";
import type { Env } from "../src/config";
import type { Deps } from "../src/handlers";
import type { ClientLimits } from "../src/limits";

export { vectors };

/** A LIMIT_KEY for the tests: 32 bytes, base64url. */
export const LIMIT_KEY = b64url(new Uint8Array(32).fill(7));

export interface KeyPair {
  priv: CryptoKey;
  pub: CryptoKey;
  /** base64url of the SEC1 uncompressed point. */
  raw: string;
}

/** Imports a P-256 key pair from the vectors' hex secret and public point. */
export async function importPair(secretHex: string, publicHex: string): Promise<KeyPair> {
  const point = unhex(publicHex);
  const jwk = {
    kty: "EC",
    crv: "P-256",
    d: b64url(unhex(secretHex)),
    x: b64url(point.subarray(1, 33)),
    y: b64url(point.subarray(33, 65)),
  };
  const priv = await crypto.subtle.importKey("jwk", jwk, { name: "ECDSA", namedCurve: "P-256" }, false, ["sign"]);
  const pub = await crypto.subtle.importKey("raw", point, { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
  return { priv, pub, raw: b64url(point) };
}

export async function newPair(): Promise<KeyPair> {
  const k = (await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, [
    "sign",
    "verify",
  ])) as CryptoKeyPair;
  const raw = new Uint8Array((await crypto.subtle.exportKey("raw", k.publicKey)) as ArrayBuffer);
  return { priv: k.privateKey, pub: k.publicKey, raw: b64url(raw) };
}

let apns: { pem: string; pub: CryptoKey } | undefined;

/** An APNs signing key made for the tests, as Apple's file has it, and what checks it. */
export async function apnsPair(): Promise<{ pem: string; pub: CryptoKey }> {
  if (apns === undefined) {
    const k = (await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"])) as CryptoKeyPair;
    const der = new Uint8Array((await crypto.subtle.exportKey("pkcs8", k.privateKey)) as ArrayBuffer);
    const lines = btoa(String.fromCharCode(...der)).match(/.{1,64}/g)!;
    apns = { pem: `-----BEGIN PRIVATE KEY-----\n${lines.join("\n")}\n-----END PRIVATE KEY-----\n`, pub: k.publicKey };
  }
  return apns;
}

let fcm: { json: string; pub: CryptoKey } | undefined;

/** A service account made for the tests, as Google's file has it, and what checks its key. */
export async function fcmAccount(): Promise<{ json: string; pub: CryptoKey }> {
  if (fcm === undefined) {
    const kind = { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256", modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]) };
    const k = (await crypto.subtle.generateKey(kind, true, ["sign", "verify"])) as CryptoKeyPair;
    const der = new Uint8Array((await crypto.subtle.exportKey("pkcs8", k.privateKey)) as ArrayBuffer);
    const pem = `-----BEGIN PRIVATE KEY-----\n${btoa(String.fromCharCode(...der))}\n-----END PRIVATE KEY-----\n`;
    const account = { type: "service_account", project_id: "app-1", client_email: "send@app-1.example", private_key: pem };
    fcm = { json: JSON.stringify(account), pub: k.publicKey };
  }
  return fcm;
}

const apnsKey = async () => (await apnsPair()).pem;

export async function testEnv(overrides: Partial<Env> = {}): Promise<Env> {
  return {
    LIMIT_KEY,
    NOTIFY_KEY: b64url(unhex(vectors.notify.gateway_secret)),
    APNS_KEY: await apnsKey(),
    APNS_KEY_ID: "KEY1234567",
    APNS_TEAM_ID: "TEAM123456",
    FCM_KEY: (await fcmAccount()).json,
    NOTIFY_APPS: "app.other, app.example",
    CLIENT_IP_LIMITER: workerEnv.CLIENT_IP_LIMITER,
    NOTIFY_LIMITER: { limit: async () => ({ success: true }) } as RateLimit,
    ...overrides,
  };
}

/** In-memory client limits: `limit` requests per client IP key. */
export function memoryClientLimits(limit: number): ClientLimits & { counts: Map<string, number> } {
  const counts = new Map<string, number>();
  return {
    counts,
    async take(key) {
      const n = (counts.get(key) ?? 0) + 1;
      counts.set(key, n);
      return n > limit ? { ok: false, retryAfter: 60 } : { ok: true, retryAfter: 0 };
    },
  };
}

/** Client limits that let everything through, so tests can send many requests from one IP. */
export const openClientLimits: ClientLimits = { take: async () => ({ ok: true, retryAfter: 0 }) };

export function testDeps(over: Partial<Deps> = {}): Deps & { logs: Record<string, unknown>[] } {
  const logs: Record<string, unknown>[] = [];
  return {
    now: () => Math.floor(Date.now() / 1000),
    clientLimits: openClientLimits,
    log: (e) => logs.push(e),
    rooms: workerExports.HostRoom,
    fetch: async () => {
      throw new Error("no requests in this test");
    },
    ...over,
    logs,
  };
}

export function post(path: string, body: unknown, headers: Record<string, string> = {}): Request {
  return new Request(`https://gateway.example${path}`, {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
}

/** The other form of `s` for a P-256 signature: `n - s`. */
export function flipS(sig: string): string {
  const n = BigInt("0xffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
  const raw = unb64url(sig)!;
  const s = BigInt(`0x${Array.from(raw.subarray(32), (b) => b.toString(16).padStart(2, "0")).join("")}`);
  const flipped = (n - s).toString(16).padStart(64, "0");
  return b64url(concat(raw.subarray(0, 32), unhex(flipped)));
}

export { b64url, unb64url, unhex, utf8 };
