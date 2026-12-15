// The bind counters (the Durable Object) and their pre-filter.

import { env as workerEnv } from "cloudflare:workers";
import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { type BindLimiter, bindLimits, ipPrefix } from "../src/limits";
import { counters } from "./helpers";

let n = 0;
const stubFor = (prefix: string) => {
  const ns = counters();
  return ns.get(ns.idFromName(`${prefix}:test-${++n}-${Math.random()}`));
};

async function stored(stub: DurableObjectStub<BindLimiter>) {
  return runInDurableObject(stub, async (_: BindLimiter, state) => ({
    keys: [...state.storage.kv.list()].map(([k]) => k),
    alarm: await state.storage.getAlarm(),
  }));
}

describe("bind counters", () => {
  it("allow 3 challenges per token in a sliding hour", async () => {
    const token = stubFor("token");
    for (const t of [1000, 1001, 1002]) expect(await token.challenge(t)).toEqual({ ok: true, retryAfter: 0 });
    expect(await token.challenge(1010)).toEqual({ ok: false, retryAfter: 3590 });
    expect((await token.challenge(4600)).ok).toBe(true);
  });

  it("check the IP's budget and the token's in one call, and stop at the IP's", async () => {
    const tokenName = `t-${Math.random()}`;
    const ip = stubFor("ip");
    for (let i = 0; i < 20; i++) expect((await ip.challengeFromIp(`${tokenName}-${i}`, 1000)).ok).toBe(true);
    const refused = await ip.challengeFromIp(tokenName, 1001);
    expect(refused).toEqual({ ok: false, retryAfter: 3599 });
    // The refused request never reached the token's object.
    const ns = counters();
    const token = ns.get(ns.idFromName(`token:${tokenName}`));
    expect((await stored(token)).keys).toEqual([]);
    // The token's budget is counted through the IP's object.
    const ip2 = stubFor("ip");
    for (let i = 0; i < 3; i++) expect((await ip2.challengeFromIp(tokenName, 1000 + i)).ok).toBe(true);
    expect((await ip2.challengeFromIp(tokenName, 1010)).ok).toBe(false);
  });

  it("refuse a repeated renewal without counting it", async () => {
    const token = stubFor("token");
    expect(await token.renewal("r1", 1600, 1000)).toEqual({ ok: true, retryAfter: 0, replay: false });
    for (let i = 0; i < 10; i++) {
      expect(await token.renewal("r1", 1600, 1001 + i)).toEqual({ ok: false, retryAfter: 0, replay: true });
    }
    for (let i = 2; i <= 6; i++) expect((await token.renewal(`r${i}`, 1600, 1100)).ok).toBe(true);
    expect(await token.renewal("r7", 1600, 1100)).toMatchObject({ ok: false, replay: false });
    // Once a renewal is stale, it is forgotten (and refused earlier, as not fresh).
    expect((await token.renewal("r1", 1600, 1600)).replay).toBe(false);
  });

  it("store only hit times, write nothing when they refuse, and schedule one alarm", async () => {
    const token = stubFor("token");
    await token.challenge(1000);
    const first = await stored(token);
    expect(first.keys).toEqual(["c"]);
    expect(first.alarm).not.toBeNull();
    await token.challenge(1001);
    await token.challenge(1002);
    expect((await stored(token)).alarm).toBe(first.alarm);
    const before = await runInDurableObject(token, (_: BindLimiter, s) => s.storage.kv.get("c"));
    await token.challenge(1003);
    expect(await runInDurableObject(token, (_: BindLimiter, s) => s.storage.kv.get("c"))).toEqual(before);
  });

  it("delete everything once the hits have passed, or run again for the rest", async () => {
    const old = stubFor("token");
    await old.challenge(1000);
    await old.renewal("r", 1600, 1000);
    expect(await runDurableObjectAlarm(old)).toBe(true);
    expect(await stored(old)).toEqual({ keys: [], alarm: null });

    const recent = stubFor("token");
    const now = Math.floor(Date.now() / 1000);
    await recent.challenge(now);
    expect(await runDurableObjectAlarm(recent)).toBe(true);
    const after = await stored(recent);
    expect(after.keys).toEqual(["c"]);
    expect(after.alarm).toBe((now + 3600) * 1000);
  });
});

describe("bind pre-filter", () => {
  it("refuses an IP over 5 a minute before any Durable Object call", async () => {
    let calls = 0;
    const ns = counters();
    const counting = new Proxy(ns, {
      get(target, prop) {
        if (prop === "get") calls++;
        return Reflect.get(target, prop).bind(target);
      },
    }) as typeof ns;
    const limits = bindLimits(counting, workerEnv.BIND_IP_LIMITER);
    const ip = `ip-${Math.random()}`;
    for (let i = 0; i < 5; i++) expect((await limits.challenge(`t-${Math.random()}`, ip, 1000)).ok).toBe(true);
    expect(calls).toBe(5);
    expect(await limits.challenge(`t-${Math.random()}`, ip, 1000)).toEqual({ ok: false, retryAfter: 60 });
    expect(calls).toBe(5);
  });
});

describe("client addresses", () => {
  it("count an IPv6 client by its /64", () => {
    expect(ipPrefix("192.0.2.1")).toBe("192.0.2.1");
    expect(ipPrefix("2001:db8::1")).toBe("2001:db8:0:0::/64");
    expect(ipPrefix("2001:0DB8:0000:0001:aaaa:bbbb:cccc:dddd")).toBe("2001:db8:0:1::/64");
    expect(ipPrefix("2001:db8:0:1::")).toBe("2001:db8:0:1::/64");
    expect(ipPrefix("::1")).toBe("0:0:0:0::/64");
    expect(ipPrefix("not:an::ip::")).toBe("not:an::ip::");
  });
});
