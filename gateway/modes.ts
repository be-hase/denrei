// The gateway's modes, for cloudflare.config.ts: `sandbox` serves development builds and
// `production` serves release builds, the official apps' gateways. `test` (the tests) and
// `development` (`cf dev`) get a local Worker. Any other mode is refused, so a typo can't
// pick a Worker.

export interface Deployment {
  name: string;
  /** The rate-limit namespace ID: any integer unique among your account's rate limiters. */
  clientNamespace: string;
  /** The same, for the notifications' limiter. */
  notifyNamespace: string;
  /**
   * Whether Workers Logs take the Worker's logs, kept by Cloudflare and streamed by
   * `cf observability tail`. Off for production, which keeps no request logs
   * (docs/spec/08-setup-and-operations.md#privacy).
   */
  logs: boolean;
}

export const deployments: Record<string, Deployment> = {
  sandbox: { name: "denrei-gateway-sandbox", clientNamespace: "4721", notifyNamespace: "4724", logs: true },
  production: { name: "denrei-gateway", clientNamespace: "4722", notifyNamespace: "4725", logs: false },
};

const local: Deployment = {
  name: "denrei-gateway-dev",
  clientNamespace: "4720",
  notifyNamespace: "4723",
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
