import type { Env as GatewayEnv } from "../src/config";

declare global {
  namespace Cloudflare {
    interface Env extends GatewayEnv {}
  }
}
