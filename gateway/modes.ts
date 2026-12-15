// The gateway's modes, for cloudflare.config.ts. One deployment serves one APNs environment:
// `sandbox` for development builds, `production` for release builds. `test` (the tests) and
// `development` (`cf dev`) get a local Worker on the sandbox. Any other mode is refused, so a
// typo can't pick a Worker.

export interface Deployment {
  name: string;
  apnsEnvironment: "sandbox" | "production";
  /** Rate-limit namespace IDs: any integers unique among your account's rate limiters. */
  pushNamespace: string;
  bindNamespace: string;
}

export const deployments: Record<string, Deployment> = {
  sandbox: {
    name: "rca-gateway-sandbox",
    apnsEnvironment: "sandbox",
    pushNamespace: "4701",
    bindNamespace: "4711",
  },
  production: {
    name: "rca-gateway-production",
    apnsEnvironment: "production",
    pushNamespace: "4702",
    bindNamespace: "4712",
  },
};

const local: Deployment = {
  name: "rca-gateway-dev",
  apnsEnvironment: "sandbox",
  pushNamespace: "4700",
  bindNamespace: "4710",
};

const modes: Record<string, Deployment> = { ...deployments, test: local, development: local };

/** The deployment of a mode; throws for a mode that isn't one of them. */
export function deploymentFor(mode: string | undefined): Deployment {
  const d = mode !== undefined && Object.hasOwn(modes, mode) ? modes[mode] : undefined;
  if (d === undefined) {
    throw new Error(
      `unknown mode ${JSON.stringify(mode)}: pass --mode with one of ${Object.keys(modes).join(", ")}`,
    );
  }
  return d;
}
