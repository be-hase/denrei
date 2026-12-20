// The client addresses the IP limit counts.

import { describe, expect, it } from "vitest";
import { ipPrefix } from "../src/limits";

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
