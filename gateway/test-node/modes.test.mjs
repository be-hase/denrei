// The modes of cloudflare.config.ts.

import { describe, expect, it } from "vitest";
import { deploymentFor } from "../modes.ts";

describe("modes", () => {
  it("pick one Worker each", () => {
    expect(deploymentFor("sandbox")).toMatchObject({ name: "rca-gateway-sandbox", apnsEnvironment: "sandbox" });
    expect(deploymentFor("production")).toMatchObject({ name: "rca-gateway-production", apnsEnvironment: "production" });
    expect(deploymentFor("test").name).toBe("rca-gateway-dev");
    expect(deploymentFor("development").name).toBe("rca-gateway-dev");
  });

  it("refuse any other mode, naming the valid ones", () => {
    for (const mode of ["prodution", "staging", "", undefined, "toString", "__proto__"]) {
      expect(() => deploymentFor(mode)).toThrow(/pass --mode with one of sandbox, production, test, development/);
    }
  });
});
