# ADR-0004: Relay first, WebRTC as an upgrade

- Status: Superseded by [ADR-0009](0009-direct-connections-only.md) and [ADR-0011](0011-official-builds-and-push-gateway.md)
- Date: 2026-12-14

This decision was replaced before it was built: content travels only over direct connections ([ADR-0009](0009-direct-connections-only.md)), and the project runs a push gateway for official builds instead of each owner running a relay ([ADR-0011](0011-official-builds-and-push-gateway.md)). It is kept as the record of the alternative.

## Context

The phone connects from cellular networks (carrier-grade NAT), Personal Hotspot and office Wi-Fi. A direct WebRTC connection using STUN only fails on some of these: symmetric NATs, or blocked UDP. On the other hand, the traffic is small (chat text, diffs, downscaled images), and the content can be end-to-end encrypted no matter which path it takes. iOS suspends apps in the background, so reconnecting quickly matters more than throughput.

## Decision

- The host and the devices connect to a relay that the owner deploys on Cloudflare: a Worker, and one Durable Object per host using the WebSocket Hibernation API. It forwards opaque frames and stores no messages.
- All content is end-to-end encrypted between device and daemon ([ADR-0005](0005-p256-identities-and-e2e.md)), so the relay is untrusted for content.
- Once the relay path is up, a WebRTC data channel is attempted, with signaling inside the encrypted channel. The channel moves to it when it works and falls back when it doesn't, in a late milestone.
- The same relay sends APNs pushes.

## Consequences

- Connections work on any network that allows HTTPS, with no TURN server.
- Each reconnect costs one round trip to Cloudflare. The channel's state can be resumed.
- The owner needs a Cloudflare account. The relay sees metadata (ids, timing, sizes).
- There is no shared relay operated by the project. Every owner deploys their own relay (and builds the app with their own Apple Developer account, since the relay holds the APNs key for that build). The project has no running costs, and nobody's traffic or push keys go through anyone else's account. Usage by one person fits in Cloudflare's free or entry plan.
- Direct connections are an optimization, not a requirement, so they can come late.
