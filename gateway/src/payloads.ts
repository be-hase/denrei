// What the gateway sends to APNs for each kind of push. Pure functions: the exact payloads
// are fixed in test/payloads.test.ts (docs/spec/04-transport.md#requests).

import { b64url } from "./bytes";
import { forbidden } from "./errors";
import type { App, Kind, PushRequest, Priority, Purpose } from "./objects";

export type PushType = "alert" | "background" | "liveactivity";

export interface Topics {
  /** The iOS app's bundle ID. */
  ios: string;
  /** The Mac app's bundle ID. */
  mac: string;
}

export interface ApnsPlan {
  pushType: PushType;
  priority: Priority;
  topic: string;
  payload: Record<string, unknown>;
}

/** The largest APNs payload, in bytes of its JSON text. */
export const MAX_PAYLOAD = 4096;

export const TITLE = "denrei";
/** Urgent sealed push to the Mac app. The app never shows notifications, so macOS doesn't. */
export const TEXT_MAC_CONNECTING = "A device is connecting";
/** Urgent sealed push to the iOS app; the Notification Service Extension may replace it. */
export const TEXT_MAC_ANSWERED = "Your Mac answered";
/** Alert push; the Notification Service Extension replaces it with the verified content. */
export const TEXT_NEW_ACTIVITY = "New activity";
// The iOS texts go as `loc-key`, in place of a `body`, so that iOS shows them in the app's
// language. Each text is its own key in the app's catalog; iOS shows a key the catalog lacks as
// it is, the English.

/** The topic a binding of `app` carries. */
export function bindingTopic(app: App, topics: Topics): string {
  return app === "mac" ? topics.mac : topics.ios;
}

/** The kinds each app's bindings may receive. */
const KINDS: Record<App, readonly Kind[]> = {
  mac: ["sealed"],
  ios: ["sealed", "alert", "background"],
  "ios-liveactivity": ["liveactivity"],
  "ios-start": ["liveactivity"],
};

/**
 * Checks that the binding's app, the address's purpose and the request's kind fit together.
 * Throws 403 otherwise.
 */
export function checkCombination(app: App, purpose: Purpose, req: PushRequest): void {
  if (purpose === "pair" && req.kind !== "sealed") {
    throw forbidden("a pairing address allows only sealed pushes");
  }
  if (!KINDS[app].includes(req.kind)) {
    throw forbidden(`a binding for ${app} doesn't take ${req.kind} pushes`);
  }
  if (req.kind === "liveactivity") {
    const event = req.payload.event;
    const ok = app === "ios-start" ? event === "start" : event === "update" || event === "end";
    if (!ok) throw forbidden(`a binding for ${app} doesn't take ${event} events`);
  }
}

function denrei(from: string, sealed: string) {
  return { v: 1, f: from, s: sealed };
}

/** Builds the APNs request for a request that passed `checkCombination`. */
export function planPush(app: App, req: PushRequest, topics: Topics): ApnsPlan {
  const topic = bindingTopic(app, topics);
  switch (req.kind) {
    case "sealed":
      if (!req.urgent) {
        return {
          pushType: "background",
          priority: 5,
          topic,
          payload: { aps: { "content-available": 1 }, denrei: denrei(req.from, req.payload) },
        };
      }
      if (app === "mac") {
        return {
          pushType: "alert",
          priority: 10,
          topic,
          payload: {
            aps: { alert: { title: TITLE, body: TEXT_MAC_CONNECTING }, "content-available": 1 },
            denrei: denrei(req.from, req.payload),
          },
        };
      }
      return {
        pushType: "alert",
        priority: 10,
        topic,
        payload: {
          // content-available so that the app receives it whether or not it may show notifications.
          aps: {
            alert: { title: TITLE, "loc-key": TEXT_MAC_ANSWERED },
            "content-available": 1,
            "mutable-content": 1,
          },
          denrei: denrei(req.from, req.payload),
        },
      };
    case "alert":
      return {
        pushType: "alert",
        priority: req.alert.priority,
        topic,
        payload: {
          aps: {
            alert: { title: TITLE, "loc-key": TEXT_NEW_ACTIVITY },
            "mutable-content": 1,
            "thread-id": req.alert.thread,
            "interruption-level": req.alert.level,
          },
          denrei: denrei(req.from, req.payload),
        },
      };
    case "background":
      return { pushType: "background", priority: 5, topic, payload: { aps: { "content-available": 1 } } };
    case "liveactivity": {
      const p = req.payload;
      const aps: Record<string, unknown> = {
        timestamp: p.timestamp,
        event: p.event,
        "content-state": p.contentState,
      };
      if (p.stale !== undefined) aps["stale-date"] = p.stale;
      if (p.relevance !== undefined) aps["relevance-score"] = p.relevance;
      if (p.dismiss !== undefined) aps["dismissal-date"] = p.dismiss;
      if (p.attributesType !== undefined) aps["attributes-type"] = p.attributesType;
      if (p.attributes !== undefined) aps.attributes = p.attributes;
      if (p.alert !== undefined) aps.alert = { title: p.alert.title, body: p.alert.body };
      if (p.inputPushToken) aps["input-push-token"] = 1;
      return {
        pushType: "liveactivity",
        priority: p.priority,
        topic: `${topics.ios}.push-type.liveactivity`,
        payload: { aps },
      };
    }
  }
}

/** The challenge push of `/v1/bind`: a background push, priority 5. */
export function challengePlan(topic: string, c: Uint8Array, t: number): ApnsPlan {
  return {
    pushType: "background",
    priority: 5,
    topic,
    payload: { aps: { "content-available": 1 }, denrei: { v: 1, bind: { c: b64url(c), t } } },
  };
}
