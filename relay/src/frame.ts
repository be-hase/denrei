// Relay framing (docs/spec/04-transport.md#framing-over-the-relay).
//
//   u8  kind   1 = data (opaque to the relay), 2 = control (JSON)
//   u8  flags  bit 0: the peer is pairing
//   16B peer   on the daemon's connection: the device connection the frame is for or from
//   ... payload

export const KIND_DATA = 1;
export const KIND_CONTROL = 2;
export const FLAG_PAIRING = 1;
export const MAX_PAYLOAD = 512 * 1024;
export const HEADER = 18;
export const NO_PEER = new Uint8Array(16);

export interface Frame {
  kind: number;
  flags: number;
  peer: Uint8Array;
  payload: Uint8Array;
}

export function encode(f: Frame): Uint8Array {
  const out = new Uint8Array(HEADER + f.payload.length);
  out[0] = f.kind;
  out[1] = f.flags;
  out.set(f.peer, 2);
  out.set(f.payload, HEADER);
  return out;
}

export function decode(bytes: Uint8Array): Frame | null {
  if (bytes.length < HEADER || bytes.length - HEADER > MAX_PAYLOAD) return null;
  if (bytes[0] !== KIND_DATA && bytes[0] !== KIND_CONTROL) return null;
  return {
    kind: bytes[0],
    flags: bytes[1],
    peer: bytes.slice(2, HEADER),
    payload: bytes.subarray(HEADER),
  };
}

/** Control messages; binary values are base64url and ids lowercase base32. */
export type Control =
  | { t: "challenge"; c: string }
  | { t: "auth"; key?: string; sig: string }
  | { t: "pair_auth"; hash: string }
  | { t: "ready"; peer?: string }
  | { t: "peer"; peer: string; device?: string; online: boolean; pairing: boolean; ticket?: string }
  | { t: "host"; online: boolean }
  | { t: "devices"; list: string; sig: string }
  | { t: "pair_open"; hash: string; ttl: number }
  | { t: "pair_close"; hash?: string }
  | { t: "kick"; peer: string }
  | { t: "error"; code: string; peer?: string; message?: string }
  | { t: "ack"; what?: string; version?: number; digest?: string };

export function control(msg: Control, peer: Uint8Array = NO_PEER): Uint8Array {
  return encode({ kind: KIND_CONTROL, flags: 0, peer, payload: new TextEncoder().encode(JSON.stringify(msg)) });
}

export function parseControl(payload: Uint8Array): Record<string, unknown> | null {
  try {
    const v: unknown = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(payload));
    return v && typeof v === "object" && !Array.isArray(v) && typeof (v as { t?: unknown }).t === "string"
      ? (v as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}
