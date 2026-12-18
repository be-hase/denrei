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

/** Sets the object's clock, which renewals go by, to a fixed time. */
async function setClock(stub: DurableObjectStub<BindLimiter>, t: number) {
  await runInDurableObject(stub, (inst: BindLimiter) => {
    (inst as unknown as { clock: () => number }).clock = () => t;
  });
}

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
    await setClock(token, 1100);
    const counted = { ok: true, retryAfter: 0, replay: false, stale: false };
    expect(await token.renewal("r1", 1000)).toEqual(counted);
    for (let i = 0; i < 10; i++) {
      expect(await token.renewal("r1", 1000)).toEqual({ ok: false, retryAfter: 0, replay: true, stale: false });
    }
    for (let i = 2; i <= 6; i++) expect((await token.renewal(`r${i}`, 1000)).ok).toBe(true);
    expect(await token.renewal("r7", 1000)).toMatchObject({ ok: false, replay: false, stale: false });
  });

  it("check a renewal's freshness by their own clock", async () => {
    const token = stubFor("token");
    await setClock(token, 2000);
    const stale = { ok: false, retryAfter: 0, replay: false, stale: true };
    expect(await token.renewal("old", 2000 - 600)).toEqual(stale);
    expect(await token.renewal("ahead", 2000 + 61)).toEqual(stale);
    expect((await token.renewal("edge", 2000 - 599)).ok).toBe(true);
    expect((await token.renewal("soon", 2000 + 60)).ok).toBe(true);
    // Refused renewals weren't counted: 4 more fit in the budget of 6.
    for (let i = 0; i < 4; i++) expect((await token.renewal(`n${i}`, 2000)).ok).toBe(true);
    expect((await token.renewal("n4", 2000)).ok).toBe(false);
  });

  it("can't count a renewal twice around its deadline", async () => {
    const token = stubFor("token");
    // Counted 1 s before its t goes stale.
    await setClock(token, 1000 + 599);
    expect((await token.renewal("r", 1000)).ok).toBe(true);
    // The cleanup runs after the deadline; the marker outlives it by 2 minutes.
    await setClock(token, 1000 + 600 + 60);
    await runInDurableObject(token, (inst: BindLimiter) => inst.alarm());
    const seen = await runInDurableObject(token, (_: BindLimiter, s) => s.storage.kv.get("s"));
    expect(seen).toEqual([[expect.any(String), 1000 + 600 + 120]]);
    // A Worker that still thought t fresh can't get it counted again: it is stale here.
    expect(await token.renewal("r", 1000)).toMatchObject({ ok: false, stale: true });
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
    await setClock(old, 1100);
    await old.renewal("r", 1000);
    await setClock(old, 1100 + 3600);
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
    // A dotted IPv4 tail is the same 128 bits.
    expect(ipPrefix("2001:db8:0:1::192.0.2.1")).toBe("2001:db8:0:1::/64");
    expect(ipPrefix("::ffff:192.0.2.1")).toBe("0:0:0:0::/64");
    expect(ipPrefix("1:2:3:4:5:6:192.0.2.1")).toBe("1:2:3:4::/64");
    expect(ipPrefix("2001:db8::1.2.3")).toBe("2001:db8::1.2.3");
    expect(ipPrefix("2001:db8::1.2.3.256")).toBe("2001:db8::1.2.3.256");
    // Too many groups, or a `::` that stands for none, are left as they are.
    expect(ipPrefix("1:2:3:4:5:6:7::8:9")).toBe("1:2:3:4:5:6:7::8:9");
    expect(ipPrefix("1:2:3:4:5:6:7::192.0.2.1")).toBe("1:2:3:4:5:6:7::192.0.2.1");
    expect(ipPrefix("1:2:3:4::5:6:7:8")).toBe("1:2:3:4::5:6:7:8");
    expect(ipPrefix("1:2:3:4:5:6:7::")).toBe("1:2:3:4::/64");
  });
});
