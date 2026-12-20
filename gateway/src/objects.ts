// Signed objects as they travel, and the JSON they carry, parsed and checked
// (docs/spec/04-transport.md#relay).

import { fromUtf8, unb64url } from "./bytes";
import { malformed } from "./errors";

/** A signed object as it travels: `body` is base64url of a JSON text. */
export interface Signed {
  body: string;
  sig: string;
}

type Obj = Record<string, unknown>;

function obj(v: unknown, what: string): Obj {
  if (typeof v !== "object" || v === null || Array.isArray(v)) throw malformed(`${what}: not an object`);
  return v as Obj;
}

function str(o: Obj, key: string, what: string): string {
  const v = o[key];
  if (typeof v !== "string") throw malformed(`${what}.${key}: not a string`);
  return v;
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
