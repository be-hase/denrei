// Types of `ctx.exports`: the Worker's own exports, with BindLimiter as a Durable Object.

declare global {
  namespace Cloudflare {
    interface GlobalProps {
      mainModule: typeof import("./index");
      durableNamespaces: "BindLimiter" | "HostRoom";
    }
  }
}

export {};
