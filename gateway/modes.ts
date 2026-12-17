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
  /**
   * Whether Workers Logs take the Worker's logs, kept by Cloudflare and streamed by
   * `cf observability tail`. Off for production, which keeps no request logs
   * (docs/spec/09-setup-and-operations.md#privacy).
   */
  logs: boolean;
}

export const deployments: Record<string, Deployment> = {
  sandbox: {
    name: "denrei-gateway-sandbox",
    apnsEnvironment: "sandbox",
    pushNamespace: "4701",
    bindNamespace: "4711",
    logs: true,
  },
  production: {
    name: "denrei-gateway-production",
    apnsEnvironment: "production",
    pushNamespace: "4702",
    bindNamespace: "4712",
    logs: false,
  },
};

const local: Deployment = {
  name: "denrei-gateway-dev",
  apnsEnvironment: "sandbox",
  pushNamespace: "4700",
  bindNamespace: "4710",
  logs: false,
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
