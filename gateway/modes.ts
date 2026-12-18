// The gateway's modes, for cloudflare.config.ts. One deployment serves one APNs environment:
// `sandbox` for development builds, `production` for release builds. Both are the official
// apps' gateways, with their bundle IDs; a self-built app puts its own here. `test` (the tests) and
// `development` (`cf dev`) get a local Worker on the sandbox. Any other mode is refused, so a
// typo can't pick a Worker.

export interface Deployment {
  name: string;
  apnsEnvironment: "sandbox" | "production";
  /** The bundle IDs of the iOS app and the Mac app: the APNs topics it sends to. */
  topicIos: string;
  topicMac: string;
  /** Rate-limit namespace IDs: any integers unique among your account's rate limiters. */
  pushNamespace: string;
  bindNamespace: string;
  clientNamespace: string;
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
    topicIos: "io.github.be-hase.denrei",
    topicMac: "io.github.be-hase.denrei.mac",
    pushNamespace: "4701",
    bindNamespace: "4711",
    clientNamespace: "4721",
    logs: true,
  },
  production: {
    name: "denrei-gateway-production",
    apnsEnvironment: "production",
    topicIos: "io.github.be-hase.denrei",
    topicMac: "io.github.be-hase.denrei.mac",
    pushNamespace: "4702",
    bindNamespace: "4712",
    clientNamespace: "4722",
    logs: false,
  },
};

const local: Deployment = {
  name: "denrei-gateway-dev",
  apnsEnvironment: "sandbox",
  // Examples: the local Worker sends nothing to APNs.
  topicIos: "com.example.denrei",
  topicMac: "com.example.denrei.mac",
  pushNamespace: "4700",
  bindNamespace: "4710",
  clientNamespace: "4720",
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
