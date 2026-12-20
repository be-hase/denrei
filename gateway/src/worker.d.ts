// Types of `ctx.exports`: the Worker's own exports, with HostRoom as a Durable Object.

declare global {
  namespace Cloudflare {
    interface GlobalProps {
      mainModule: typeof import("./index");
      durableNamespaces: "HostRoom";
    }
  }
}

export {};
