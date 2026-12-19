// The exact APNs request of each kind (docs/spec/04-transport.md#requests).

import { describe, expect, it } from "vitest";
import { Refusal } from "../src/errors";
import type { App, PushRequest, Purpose } from "../src/objects";
import { readRequest } from "../src/objects";
import { challengePlan, checkCombination, planPush } from "../src/payloads";

const topics = { ios: "com.example.denrei", mac: "com.example.denrei.mac" };
const common = { address_sig: "sig", id: "AAAAAAAAAAAAAAAAAAAAAA", expires: 1000 };
const FROM = "ykbjkeoztnf3kcbggijz4qhgjm";

function plan(app: App, req: Record<string, unknown>) {
  const r = readRequest({ ...common, ...req });
  checkCombination(app, "peer", r);
  const p = planPush(app, r, topics);
  return { ...p, json: JSON.stringify(p.payload) };
}

describe("APNs payloads", () => {
  it("urgent sealed to the Mac app: an alert that macOS doesn't show", () => {
    const p = plan("mac", { kind: "sealed", urgent: true, from: FROM, payload: "c2VhbGVk" });
    expect(p.pushType).toBe("alert");
    expect(p.priority).toBe(10);
    expect(p.topic).toBe("com.example.denrei.mac");
    expect(p.json).toBe(
      '{"aps":{"alert":{"title":"denrei","body":"A device is connecting"},"content-available":1},' +
        '"denrei":{"v":1,"f":"ykbjkeoztnf3kcbggijz4qhgjm","s":"c2VhbGVk"}}',
    );
  });

  it("urgent sealed to the iOS app: a mutable alert that also wakes the app", () => {
    const p = plan("ios", { kind: "sealed", urgent: true, from: FROM, payload: "c2VhbGVk" });
    expect([p.pushType, p.priority, p.topic]).toEqual(["alert", 10, "com.example.denrei"]);
    expect(p.json).toBe(
      '{"aps":{"alert":{"title":"denrei","loc-key":"Your Mac answered"},' +
        '"content-available":1,"mutable-content":1},' +
        '"denrei":{"v":1,"f":"ykbjkeoztnf3kcbggijz4qhgjm","s":"c2VhbGVk"}}',
    );
  });

  it("sealed, not urgent: a background push to either app", () => {
    for (const app of ["mac", "ios"] as const) {
      const p = plan(app, { kind: "sealed", urgent: false, from: FROM, payload: "c2VhbGVk" });
      expect([p.pushType, p.priority]).toEqual(["background", 5]);
      expect(p.topic).toBe(app === "mac" ? topics.mac : topics.ios);
      expect(p.json).toBe(
        '{"aps":{"content-available":1},"denrei":{"v":1,"f":"ykbjkeoztnf3kcbggijz4qhgjm","s":"c2VhbGVk"}}',
      );
    }
  });

  it("alert: a generic text, also as a key of the app's catalog, with the given thread, level and priority, and no category", () => {
    const p = plan("ios", {
      kind: "alert",
      from: FROM,
      alert: { thread: "abcdefghijklmnopqrstuvwxyz", level: "time-sensitive", priority: 10 },
      payload: "c2VhbGVk",
    });
    expect([p.pushType, p.priority, p.topic]).toEqual(["alert", 10, "com.example.denrei"]);
    expect(p.json).toBe(
      '{"aps":{"alert":{"title":"denrei","loc-key":"New activity"},"mutable-content":1,' +
        '"thread-id":"abcdefghijklmnopqrstuvwxyz","interruption-level":"time-sensitive"},' +
        '"denrei":{"v":1,"f":"ykbjkeoztnf3kcbggijz4qhgjm","s":"c2VhbGVk"}}',
    );
    expect(p.json).not.toContain("category");
    const passive = plan("ios", {
      kind: "alert",
      from: FROM,
      alert: { thread: "t", level: "passive", priority: 5 },
      payload: "c2VhbGVk",
    });
    expect(passive.priority).toBe(5);
    expect(passive.json).toContain('"interruption-level":"passive"');
  });

  it("background: content-available and nothing else", () => {
    const p = plan("ios", { kind: "background" });
    expect([p.pushType, p.priority, p.topic]).toEqual(["background", 5, "com.example.denrei"]);
    expect(p.json).toBe('{"aps":{"content-available":1}}');
  });

  it("liveactivity start: attributes, an alert, and the request for an update token", () => {
    const p = plan("ios-start", {
      kind: "liveactivity",
      payload: {
        event: "start",
        timestamp: 900,
        "content-state": { state: "needs-you", since: 880 },
        "attributes-type": "SessionAttributes",
        attributes: { label: "Session 1", ref: "cmVm" },
        alert: { title: "Claude", body: { "loc-key": "%@ needs you", "loc-args": ["Session 1"] } },
        stale: 2000,
        priority: 10,
        "input-push-token": true,
      },
    });
    expect([p.pushType, p.priority, p.topic]).toEqual([
      "liveactivity",
      10,
      "com.example.denrei.push-type.liveactivity",
    ]);
    expect(p.json).toBe(
      '{"aps":{"timestamp":900,"event":"start","content-state":{"state":"needs-you","since":880},' +
        '"stale-date":2000,"attributes-type":"SessionAttributes","attributes":{"label":"Session 1","ref":"cmVm"},' +
        '"alert":{"title":"Claude","body":{"loc-key":"%@ needs you","loc-args":["Session 1"]}},"input-push-token":1}}',
    );
  });

  it("liveactivity update and end", () => {
    const u = plan("ios-liveactivity", {
      kind: "liveactivity",
      payload: { event: "update", timestamp: 901, "content-state": { state: "running" }, stale: 3000, relevance: 75 },
    });
    expect([u.pushType, u.priority, u.topic]).toEqual([
      "liveactivity",
      5,
      "com.example.denrei.push-type.liveactivity",
    ]);
    expect(u.json).toBe(
      '{"aps":{"timestamp":901,"event":"update","content-state":{"state":"running"},"stale-date":3000,"relevance-score":75}}',
    );
    const e = plan("ios-liveactivity", {
      kind: "liveactivity",
      payload: { event: "end", timestamp: 902, "content-state": { state: "idle" }, dismiss: 4000 },
    });
    expect(e.json).toBe(
      '{"aps":{"timestamp":902,"event":"end","content-state":{"state":"idle"},"dismissal-date":4000}}',
    );
  });

  it("the bind challenge", () => {
    const c = new Uint8Array(32).fill(0xab);
    const p = challengePlan("com.example.denrei.mac", c, 1765700000);
    expect([p.pushType, p.priority, p.topic]).toEqual(["background", 5, "com.example.denrei.mac"]);
    expect(JSON.stringify(p.payload)).toBe(
      '{"aps":{"content-available":1},"denrei":{"v":1,"bind":{"c":"q6urq6urq6urq6urq6urq6urq6urq6urq6urq6urq6s","t":1765700000}}}',
    );
  });
});

describe("live activity payload validation", () => {
  const la = (payload: Record<string, unknown>) => () =>
    readRequest({ ...common, kind: "liveactivity", payload });
  const base = { timestamp: 1, "content-state": {} };

  it("needs an event, a timestamp and a content state", () => {
    expect(la({ ...base, event: "pause" })).toThrow(Refusal);
    expect(la({ event: "update", "content-state": {} })).toThrow(Refusal);
    expect(la({ event: "update", timestamp: 1 })).toThrow(Refusal);
    expect(la({ ...base, event: "update", "content-state": [] })).toThrow(Refusal);
    expect(la({ ...base, event: "update" })).not.toThrow();
  });

  it("needs attributes and an alert for start, and only there", () => {
    const start = { ...base, event: "start", "attributes-type": "A", attributes: {}, alert: { title: "t", body: "b" } };
    expect(la(start)).not.toThrow();
    expect(la({ ...start, alert: undefined })).toThrow(Refusal);
    expect(la({ ...start, attributes: undefined })).toThrow(Refusal);
    expect(la({ ...start, "attributes-type": "not a type" })).toThrow(Refusal);
    expect(la({ ...base, event: "update", attributes: {} })).toThrow(Refusal);
    expect(la({ ...base, event: "update", "input-push-token": true })).toThrow(Refusal);
    expect(la({ ...base, event: "end", alert: { title: "t", body: "b" } })).toThrow(Refusal);
  });

  it("takes an alert text as a text or as a key of the app's catalog with its arguments", () => {
    const start = { ...base, event: "start", "attributes-type": "A", attributes: {} };
    const alert = (body: unknown) => la({ ...start, alert: { title: "t", body } });
    expect(alert({ "loc-key": "k" })).not.toThrow();
    expect(alert({ "loc-key": "%@ k", "loc-args": ["a"] })).not.toThrow();
    expect(alert({ "loc-key": "" })).toThrow(Refusal);
    expect(alert({ "loc-key": "k".repeat(129) })).toThrow(Refusal);
    expect(alert({ "loc-key": "k", "loc-args": [1] })).toThrow(Refusal);
    expect(alert({ "loc-key": "k", "loc-args": Array(9).fill("a") })).toThrow(Refusal);
    expect(alert({ "loc-key": "k", other: 1 })).toThrow(Refusal);
    expect(alert({ "loc-args": ["a"] })).toThrow(Refusal);
    // One argument for each the key takes, in a format iOS reads only from them.
    expect(alert({ "loc-key": "%@ needs you" })).toThrow(Refusal);
    expect(alert({ "loc-key": "%@ needs you", "loc-args": ["a", "b"] })).toThrow(Refusal);
    expect(alert({ "loc-key": "k", "loc-args": ["a"] })).toThrow(Refusal);
    expect(alert({ "loc-key": "%2$@ then %1$@", "loc-args": ["a", "b"] })).not.toThrow();
    expect(alert({ "loc-key": "%2$@ alone", "loc-args": ["a"] })).toThrow(Refusal);
    expect(alert({ "loc-key": "%2$@ alone", "loc-args": ["a", "b"] })).toThrow(Refusal);
    expect(alert({ "loc-key": "%1$@, %1$@", "loc-args": ["a"] })).not.toThrow();
    expect(alert({ "loc-key": "k", "loc-args": null })).toThrow(Refusal);
    expect(alert({ "loc-key": "100%% %@", "loc-args": ["a"] })).not.toThrow();
    expect(alert({ "loc-key": "%d items", "loc-args": ["1"] })).toThrow(Refusal);
    expect(alert({ "loc-key": "%@ and %1$@", "loc-args": ["a"] })).toThrow(Refusal);
    expect(alert({ "loc-key": "50% off" })).toThrow(Refusal);
    expect(alert(["k"])).toThrow(Refusal);
    expect(alert(1)).toThrow(Refusal);
  });

  it("takes a stale date before the end and a dismissal date at the end", () => {
    expect(la({ ...base, event: "end", stale: 5 })).toThrow(Refusal);
    expect(la({ ...base, event: "update", dismiss: 5 })).toThrow(Refusal);
    expect(la({ ...base, event: "update", priority: 7 })).toThrow(Refusal);
  });

  it("takes a relevance score from 0 to 100 before the end", () => {
    for (const r of [0, 50, 100]) expect(la({ ...base, event: "update", relevance: r })).not.toThrow();
    for (const r of [-1, 101, 1.5, "5", null]) expect(la({ ...base, event: "update", relevance: r })).toThrow(Refusal);
    expect(la({ ...base, event: "end", relevance: 5 })).toThrow(Refusal);
  });
});

describe("combinations", () => {
  const sealed = readRequest({ ...common, kind: "sealed", urgent: true, from: FROM, payload: "AA" });
  const alert = readRequest({
    ...common,
    kind: "alert",
    from: FROM,
    alert: { thread: "t", level: "active", priority: 10 },
    payload: "AA",
  });
  const background = readRequest({ ...common, kind: "background" });
  const la = (event: string): PushRequest =>
    readRequest({
      ...common,
      kind: "liveactivity",
      payload:
        event === "start"
          ? { event, timestamp: 1, "content-state": {}, "attributes-type": "A", attributes: {}, alert: { title: "t", body: "b" } }
          : { event, timestamp: 1, "content-state": {} },
    });

  const cases: [App, Purpose, PushRequest, boolean][] = [
    ["mac", "peer", sealed, true],
    ["mac", "pair", sealed, true],
    ["mac", "peer", alert, false],
    ["mac", "peer", background, false],
    ["mac", "peer", la("update"), false],
    ["ios", "peer", sealed, true],
    ["ios", "peer", alert, true],
    ["ios", "peer", background, true],
    ["ios", "pair", alert, false],
    ["ios", "pair", background, false],
    ["ios", "peer", la("update"), false],
    ["ios-start", "peer", la("start"), true],
    ["ios-start", "peer", la("update"), false],
    ["ios-start", "peer", sealed, false],
    ["ios-liveactivity", "peer", la("update"), true],
    ["ios-liveactivity", "peer", la("end"), true],
    ["ios-liveactivity", "peer", la("start"), false],
    ["ios-liveactivity", "peer", alert, false],
    ["ios-liveactivity", "pair", la("update"), false],
  ];

  it.each(cases)("%s with a %s address", (app, purpose, req, ok) => {
    const check = () => checkCombination(app, purpose, req);
    if (ok) expect(check).not.toThrow();
    else expect(check).toThrow(expect.objectContaining({ status: 403 }));
  });
});
