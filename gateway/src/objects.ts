// The gateway's objects: signed objects, bindings, push addresses and push requests,
// parsed and validated (docs/spec/04-transport.md#push-gateway).

import { fromUtf8, unb64url, utf8 } from "./bytes";
import { malformed } from "./errors";

export type App = "ios" | "ios-liveactivity" | "ios-start" | "mac";
export const APPS: readonly App[] = ["ios", "ios-liveactivity", "ios-start", "mac"];
/** Apps that can receive a challenge, and so get a binding from `/v1/bind`. */
export const CHALLENGE_APPS: readonly App[] = ["ios", "mac"];
/** Live Activity tokens, which get a child binding of an `ios` binding from `/v1/bind/child`. */
export const CHILD_APPS: readonly App[] = ["ios-liveactivity", "ios-start"];

export type Environment = "sandbox" | "production";
export type Purpose = "peer" | "pair";
export type Kind = "sealed" | "alert" | "background" | "liveactivity";
export type Level = "passive" | "active" | "time-sensitive";
export type Priority = 5 | 10;
export type LiveActivityEvent = "start" | "update" | "end";

/** A signed object as it travels: `body` is base64url of a JSON text. */
export interface Signed {
  body: string;
  sig: string;
}

export interface BindingBody {
  v: 1;
  token: string;
  app: App;
  env: string;
  topic: string;
  owner: string;
  issued: number;
  expires: number;
}

export interface AddressBody {
  v: 1;
  binding: Signed;
  sender: string;
  purpose: Purpose;
  gen: number;
  expires: number;
}

export interface AlertOptions {
  thread: string;
  level: Level;
  priority: Priority;
}

/** The request payload of a `liveactivity` push, in the gateway's own field names. */
export interface LiveActivityPayload {
  event: LiveActivityEvent;
  timestamp: number;
  contentState: Record<string, unknown>;
  priority: Priority;
  /** Unix time after which iOS shows the activity as stale (`start`, `update`). */
  stale?: number;
  /** Unix time when iOS removes an ended activity (`end`). */
  dismiss?: number;
  /** 0 to 100: how iOS orders several activities (`start`, `update`). */
  relevance?: number;
  /** `start` only. */
  attributesType?: string;
  attributes?: Record<string, unknown>;
  /** Required for `start`, optional for `update`. */
  alert?: { title: AlertText; body: AlertText };
  /** `start` only: whether iOS should hand the app an update token for the started activity. */
  inputPushToken?: boolean;
}

/** A Live Activity alert's title or body: a text, or a key the app's catalog localizes. */
export type AlertText = string | { "loc-key": string; "loc-args"?: string[] };

interface RequestCommon {
  address_sig: string;
  id: string;
  expires: number;
  collapse?: string;
}

export type PushRequest =
  | (RequestCommon & { kind: "sealed"; urgent: boolean; from: string; payload: string })
  | (RequestCommon & {
      kind: "alert";
      from: string;
      alert: AlertOptions;
      payload: string;
    })
  | (RequestCommon & { kind: "background" })
  | (RequestCommon & { kind: "liveactivity"; payload: LiveActivityPayload });

const TOKEN = /^(?:[0-9a-f]{2}){16,256}$/;
const ID = /^[a-z2-7]{26}$/;
const B64URL = /^[A-Za-z0-9_-]+$/;

type Obj = Record<string, unknown>;

function isObj(v: unknown): v is Obj {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function obj(v: unknown, what: string): Obj {
  if (!isObj(v)) throw malformed(`${what}: not an object`);
  return v;
}

function str(o: Obj, key: string, what: string): string {
  const v = o[key];
  if (typeof v !== "string") throw malformed(`${what}.${key}: not a string`);
  return v;
}

function time(o: Obj, key: string, what: string): number {
  const v = o[key];
  if (typeof v !== "number" || !Number.isSafeInteger(v) || v < 0) {
    throw malformed(`${what}.${key}: not a Unix time`);
  }
  return v;
}

function optional<T>(o: Obj, key: string, read: (o: Obj, key: string) => T): T | undefined {
  return o[key] === undefined ? undefined : read(o, key);
}

/** Parses a JSON text received as a request body. */
export function parseJson(text: string, what: string): Obj {
  let v: unknown;
  try {
    v = JSON.parse(text);
  } catch {
    throw malformed(`${what}: not JSON`);
  }
  return obj(v, what);
}

export function readSigned(v: unknown, what: string): Signed {
  const o = obj(v, what);
  const body = str(o, "body", what);
  const sig = str(o, "sig", what);
  if (unb64url(body) === null || body.length === 0) throw malformed(`${what}.body: not base64url`);
  if (unb64url(sig) === null) throw malformed(`${what}.sig: not base64url`);
  return { body, sig };
}

/** Decodes the JSON object in a signed body. Callers check the signature first. */
export function decodeBody(s: Signed, what: string): Obj {
  const bytes = unb64url(s.body);
  if (bytes === null) throw malformed(`${what}.body: not base64url`);
  let text: string;
  try {
    text = fromUtf8(bytes);
  } catch {
    throw malformed(`${what}.body: not UTF-8`);
  }
  return parseJson(text, what);
}

export function readToken(o: Obj, what: string): string {
  const token = str(o, "token", what);
  if (!TOKEN.test(token)) throw malformed(`${what}.token: not a lowercase hex APNs token`);
  return token;
}

export function readApp(o: Obj, what: string): App {
  const app = str(o, "app", what);
  if (!(APPS as readonly string[]).includes(app)) throw malformed(`${what}.app: unknown`);
  return app as App;
}

/** A public key in a body: base64url of a 65-byte SEC1 point. Checked further on import. */
export function readKey(o: Obj, key: string, what: string): string {
  const v = str(o, key, what);
  const raw = unb64url(v);
  if (raw === null || raw.length !== 65) throw malformed(`${what}.${key}: not a public key`);
  return v;
}

export function readBinding(o: Obj): BindingBody {
  const w = "binding";
  if (o.v !== 1) throw malformed("binding.v: unsupported");
  return {
    v: 1,
    token: readToken(o, w),
    app: readApp(o, w),
    env: str(o, "env", w),
    topic: str(o, "topic", w),
    owner: readKey(o, "owner", w),
    issued: time(o, "issued", w),
    expires: time(o, "expires", w),
  };
}

export function readAddress(o: Obj): AddressBody {
  const w = "address";
  if (o.v !== 1) throw malformed("address.v: unsupported");
  const purpose = str(o, "purpose", w);
  if (purpose !== "peer" && purpose !== "pair") throw malformed("address.purpose: unknown");
  return {
    v: 1,
    binding: readSigned(o.binding, "address.binding"),
    sender: readKey(o, "sender", w),
    purpose,
    gen: time(o, "gen", w),
    expires: time(o, "expires", w),
  };
}

/** The binding body as the gateway signs it: these fields, in this order. */
export function bindingJson(b: BindingBody): string {
  return JSON.stringify({
    v: 1,
    token: b.token,
    app: b.app,
    env: b.env,
    topic: b.topic,
    owner: b.owner,
    issued: b.issued,
    expires: b.expires,
  });
}

function readSealedPayload(o: Obj, w: string): string {
  const p = str(o, "payload", w);
  if (!B64URL.test(p) || unb64url(p) === null) throw malformed(`${w}.payload: not base64url`);
  return p;
}

function readFrom(o: Obj, w: string): string {
  const from = str(o, "from", w);
  if (!ID.test(from)) throw malformed(`${w}.from: not an id`);
  return from;
}

function readPriority(v: unknown, what: string): Priority {
  if (v !== 5 && v !== 10) throw malformed(`${what}: not 5 or 10`);
  return v;
}

function readAlertOptions(v: unknown): AlertOptions {
  const w = "request.alert";
  const o = obj(v, w);
  const thread = str(o, "thread", w);
  if (thread.length === 0 || utf8(thread).length > 64) throw malformed(`${w}.thread: 1 to 64 bytes`);
  const level = str(o, "level", w);
  if (level !== "passive" && level !== "active" && level !== "time-sensitive") {
    throw malformed(`${w}.level: unknown`);
  }
  return { thread, level, priority: readPriority(o.priority, `${w}.priority`) };
}

/** A text, or `{"loc-key", "loc-args"}` (ActivityKit's form for localized alerts). */
function readAlertText(o: Obj, key: string, what: string): AlertText {
  const v = o[key];
  if (typeof v === "string") return v;
  const w = `${what}.${key}`;
  if (!isObj(v)) throw malformed(`${w}: not a string or an object`);
  for (const k of Object.keys(v)) {
    if (k !== "loc-key" && k !== "loc-args") throw malformed(`${w}.${k}: unknown`);
  }
  const locKey = str(v, "loc-key", w);
  if (locKey.length === 0 || utf8(locKey).length > 128) throw malformed(`${w}.loc-key: 1 to 128 bytes`);
  const wanted = locArgCount(locKey);
  if (wanted === undefined) throw malformed(`${w}.loc-key: a format other than %@ and %n$@`);
  const args = v["loc-args"] === undefined ? [] : v["loc-args"];
  if (!Array.isArray(args) || args.length > 8 || !args.every((a) => typeof a === "string")) {
    throw malformed(`${w}.loc-args: not at most 8 strings`);
  }
  if (args.length !== wanted) throw malformed(`${w}.loc-args: not one for each argument of loc-key`);
  return args.length === 0 ? { "loc-key": locKey } : { "loc-key": locKey, "loc-args": args as string[] };
}

/** How many arguments a `loc-key` takes: its `%@`, or its `%n$@` (n from 1 to 8, each from 1
 * up used; the two not mixed). `undefined` for any other format, which iOS would read past the
 * arguments. */
function locArgCount(key: string): number | undefined {
  let plain = 0;
  const used = new Set<number>();
  for (const m of key.matchAll(/%(%|@|([1-8])\$@)?/g)) {
    if (m[1] === undefined) return undefined;
    if (m[1] === "@") plain += 1;
    else if (m[2] !== undefined) used.add(Number(m[2]));
  }
  if (plain > 0 && used.size > 0) return undefined;
  if (used.size > 0 && Math.max(...used) !== used.size) return undefined;
  return plain + used.size;
}

function readLiveActivity(v: unknown): LiveActivityPayload {
  const w = "request.payload";
  const o = obj(v, w);
  const event = str(o, "event", w);
  if (event !== "start" && event !== "update" && event !== "end") {
    throw malformed(`${w}.event: unknown`);
  }
  const out: LiveActivityPayload = {
    event,
    timestamp: time(o, "timestamp", w),
    contentState: obj(o["content-state"], `${w}.content-state`),
    priority: o.priority === undefined ? 5 : readPriority(o.priority, `${w}.priority`),
  };
  const stale = optional(o, "stale", (o, k) => time(o, k, w));
  const dismiss = optional(o, "dismiss", (o, k) => time(o, k, w));
  const relevance = optional(o, "relevance", (o, k) => {
    const r = o[k];
    if (typeof r !== "number" || !Number.isInteger(r) || r < 0 || r > 100) {
      throw malformed(`${w}.${k}: not an integer from 0 to 100`);
    }
    return r;
  });
  const alert =
    o.alert === undefined
      ? undefined
      : (() => {
          const a = obj(o.alert, `${w}.alert`);
          return { title: readAlertText(a, "title", `${w}.alert`), body: readAlertText(a, "body", `${w}.alert`) };
        })();
  const isStart = event === "start";
  const onlyFor = (key: string, allowed: boolean) => {
    if (o[key] !== undefined && !allowed) throw malformed(`${w}.${key}: not for ${event}`);
  };
  onlyFor("stale", event !== "end");
  onlyFor("dismiss", event === "end");
  onlyFor("relevance", event !== "end");
  onlyFor("alert", event !== "end");
  onlyFor("attributes-type", isStart);
  onlyFor("attributes", isStart);
  onlyFor("input-push-token", isStart);
  if (stale !== undefined) out.stale = stale;
  if (dismiss !== undefined) out.dismiss = dismiss;
  if (relevance !== undefined) out.relevance = relevance;
  if (alert !== undefined) out.alert = alert;
  if (isStart) {
    const type = str(o, "attributes-type", w);
    if (!/^[A-Za-z_][A-Za-z0-9_]{0,63}$/.test(type)) throw malformed(`${w}.attributes-type: not a type name`);
    out.attributesType = type;
    out.attributes = obj(o.attributes, `${w}.attributes`);
    if (alert === undefined) throw malformed(`${w}.alert: required for start`);
    const ipt = o["input-push-token"];
    if (ipt !== undefined && typeof ipt !== "boolean") {
      throw malformed(`${w}.input-push-token: not a boolean`);
    }
    if (ipt === true) out.inputPushToken = true;
  }
  return out;
}

/** Reads a request body, after its signature was checked. */
export function readRequest(o: Obj): PushRequest {
  const w = "request";
  const address_sig = str(o, "address_sig", w);
  const id = str(o, "id", w);
  const idBytes = unb64url(id);
  if (idBytes === null || idBytes.length !== 16) throw malformed("request.id: not 16 bytes");
  const common: RequestCommon = { address_sig, id, expires: time(o, "expires", w) };
  if (o.collapse !== undefined) {
    const collapse = str(o, "collapse", w);
    // Sent as an HTTP header, so printable ASCII.
    if (collapse.length === 0 || collapse.length > 64 || !/^[\x20-\x7e]+$/.test(collapse)) {
      throw malformed("request.collapse: 1 to 64 printable ASCII bytes");
    }
    common.collapse = collapse;
  }
  const kind = str(o, "kind", w);
  switch (kind) {
    case "sealed": {
      if (typeof o.urgent !== "boolean") throw malformed("request.urgent: not a boolean");
      return {
        ...common,
        kind,
        urgent: o.urgent,
        from: readFrom(o, w),
        payload: readSealedPayload(o, w),
      };
    }
    case "alert":
      return {
        ...common,
        kind,
        from: readFrom(o, w),
        alert: readAlertOptions(o.alert),
        payload: readSealedPayload(o, w),
      };
    case "background":
      return { ...common, kind };
    case "liveactivity":
      return { ...common, kind, payload: readLiveActivity(o.payload) };
    default:
      throw malformed("request.kind: unknown");
  }
}
