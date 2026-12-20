// Test helpers: the protocol vectors, keys, signed objects, and a mocked APNs.

import { env as workerEnv, exports as workerExports } from "cloudflare:workers";
import vectors from "../../protocol/vectors/denrei-1.json";
import { b64url, concat, unb64url, unhex, utf8 } from "../src/bytes";
import { CTX_ADDRESS, CTX_BINDING, CTX_REQUEST, signedBytes } from "../src/canonical";
import type { Env } from "../src/config";
import { type GatewayKey, ed25519Pkcs8, gatewayKeyFromSeed, p256Sign } from "../src/crypto";
import type { Deps } from "../src/handlers";
import { type BindLimits, type ClientLimits, type PushLimits, bindLimits } from "../src/limits";
import type { Signed } from "../src/objects";

export { vectors };
export const V = vectors.push;

export const TOPIC_IOS = "example.denrei";
/** The topic in the vectors' binding. */
export const TOPIC_MAC = "example.denrei.mac";
/** The time of the vectors' challenge. */
export const T0 = V.challenge.t;

export function b64std(bytes: Uint8Array): string {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin);
}

export const GATEWAY_KEY = b64std(ed25519Pkcs8(unhex(V.gateway_seed)));

let gatewayKey: Promise<GatewayKey> | undefined;
export function gateway(): Promise<GatewayKey> {
  gatewayKey ??= gatewayKeyFromSeed(unhex(V.gateway_seed));
  return gatewayKey;
}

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

const byLabel = (label: string) => vectors.keys.find((k) => k.label === label)!;
export const hostPair = () => importPair(byLabel("host").secret, byLabel("host").public);
export const devicePair = () => importPair(byLabel("device").secret, byLabel("device").public);
export const pairPushPair = () => importPair(V.pair_push.secret, V.pair_push.public);
export const DEVICE_ID = byLabel("device").id;
export const HOST_ID = byLabel("host").id;

/** An APNs key (.p8 PEM) made for the test run, and its public key. */
export async function apnsKey(): Promise<{ pem: string; pub: CryptoKey }> {
  const k = (await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, [
    "sign",
    "verify",
  ])) as CryptoKeyPair;
  const der = new Uint8Array((await crypto.subtle.exportKey("pkcs8", k.privateKey)) as ArrayBuffer);
  const lines = b64std(der).match(/.{1,64}/g)!.join("\n");
  return { pem: `-----BEGIN PRIVATE KEY-----\n${lines}\n-----END PRIVATE KEY-----\n`, pub: k.publicKey };
}

const apns = apnsKey();
export const apnsPublicKey = async () => (await apns).pub;

export async function testEnv(overrides: Partial<Env> = {}): Promise<Env> {
  return {
    APNS_KEY_P8: (await apns).pem,
    APNS_KEY_ID: "KEYID12345",
    APNS_TEAM_ID: "TEAMID1234",
    GATEWAY_KEY,
    TOPIC_IOS,
    TOPIC_MAC,
    APNS_ENVIRONMENT: "sandbox",
    PUSH_LIMITER: workerEnv.PUSH_LIMITER,
    BIND_IP_LIMITER: workerEnv.BIND_IP_LIMITER,
    CLIENT_IP_LIMITER: workerEnv.CLIENT_IP_LIMITER,
    ...overrides,
  };
}

export interface ApnsCall {
  url: string;
  headers: Record<string, string>;
  body: string;
  payload: unknown;
}

/** A fake APNs: records each request and answers with `respond`. */
export function fakeApns(respond: (call: ApnsCall) => Response = () => new Response(null, { status: 200 })) {
  const calls: ApnsCall[] = [];
  const fetcher = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const headers: Record<string, string> = {};
    new Headers(init?.headers).forEach((v, k) => (headers[k] = v));
    const body = String(init?.body ?? "");
    const call = { url: String(input), headers, body, payload: JSON.parse(body) };
    calls.push(call);
    return respond(call);
  }) as typeof fetch;
  return { calls, fetch: fetcher };
}

export function apnsError(status: number, reason: string): Response {
  return new Response(JSON.stringify({ reason }), { status });
}

/** In-memory push limits: `limit` pushes per token. */
export function memoryPushLimits(limit = 30): PushLimits & { counts: Map<string, number> } {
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

/** A pre-filter that lets everything through, so tests reach the Durable Object counters. */
export const openPrefilter: RateLimit = { limit: async () => ({ success: true }) };

export function testDeps(
  over: Partial<Deps> & { prefilter?: RateLimit } = {},
): Deps & { logs: Record<string, unknown>[] } {
  const logs: Record<string, unknown>[] = [];
  const limits: BindLimits = bindLimits(workerExports.BindLimiter, over.prefilter ?? openPrefilter);
  return {
    now: () => T0 + 1,
    fetch: fakeApns().fetch,
    bindLimits: limits,
    pushLimits: memoryPushLimits(),
    clientLimits: openClientLimits,
    log: (e) => logs.push(e),
    rooms: workerExports.HostRoom,
    ...over,
    logs,
  };
}

/** The Durable Object namespace of the bind counters. */
export const counters = () => workerExports.BindLimiter;

export function post(path: string, body: unknown, headers: Record<string, string> = {}): Request {
  return new Request(`https://gateway.example${path}`, {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
}

export async function sealP256(key: CryptoKey, context: string, value: unknown): Promise<Signed> {
  const body = b64url(utf8(JSON.stringify(value)));
  return { body, sig: b64url(await p256Sign(key, signedBytes(context, body))) };
}

export interface BindingFields {
  token: string;
  app: string;
  env?: string;
  topic: string;
  owner: string;
  issued?: number;
  expires?: number;
}

/** Signs a binding with the vectors' gateway key, as `/v1/bind/confirm` would. */
export async function issueBinding(f: BindingFields): Promise<Signed> {
  const issued = f.issued ?? T0;
  const value = {
    v: 1,
    token: f.token,
    app: f.app,
    env: f.env ?? "sandbox",
    topic: f.topic,
    owner: f.owner,
    issued,
    expires: f.expires ?? issued + 400 * 86_400,
  };
  const body = b64url(utf8(JSON.stringify(value)));
  const g = await gateway();
  return { body, sig: b64url(await g.sign(signedBytes(CTX_BINDING, body))) };
}

export function issueAddress(
  owner: KeyPair,
  binding: Signed,
  sender: string,
  purpose = "peer",
  expires = T0 + 30 * 86_400,
  gen = 1,
): Promise<Signed> {
  return sealP256(owner.priv, CTX_ADDRESS, { v: 1, binding, sender, purpose, gen, expires });
}

export async function pushBody(sender: KeyPair, address: Signed, request: Record<string, unknown>) {
  return { address, request: await sealP256(sender.priv, CTX_REQUEST, { address_sig: address.sig, ...request }) };
}

export const randomId = () => b64url(crypto.getRandomValues(new Uint8Array(16)));
export const randomToken = () =>
  Array.from(crypto.getRandomValues(new Uint8Array(32)), (b) => b.toString(16).padStart(2, "0")).join("");

/** The other form of `s` for a P-256 signature: `n - s`. */
export function flipS(sig: string): string {
  const n = BigInt("0xffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
  const raw = unb64url(sig)!;
  const s = BigInt(`0x${Array.from(raw.subarray(32), (b) => b.toString(16).padStart(2, "0")).join("")}`);
  const flipped = (n - s).toString(16).padStart(64, "0");
  return b64url(concat(raw.subarray(0, 32), unhex(flipped)));
}

export { b64url, unb64url, unhex, utf8 };
