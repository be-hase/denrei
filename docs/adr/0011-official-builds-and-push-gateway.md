# ADR-0011: Official builds and a push gateway that carries no content

- Status: Accepted
- Date: 2026-12-15
- Supersedes: [ADR-0004](0004-relay-first-transport.md) (who runs which service)

## Context

People should be able to install rca without an Apple Developer Program membership, without building the iOS app, and without a Cloudflare account. That means official builds of the iOS app (App Store or TestFlight) and of the Mac app (notarized).

An official build has one APNs key, owned by the project. Sending a push needs that key. It can't be put inside the apps, because anyone could take it out and push to every user. So a server must hold the key and send pushes on behalf of the apps. That server is run by the project, so it must be cheap and must learn as little as possible.

## Decision

- A **push gateway**: a Cloudflare Worker that holds the APNs key and forwards pushes to APNs. The project runs it for the official builds. It keeps no state except rate-limit counters, stores no messages, and has no accounts.
- A push needs a **push address** issued by its recipient. The address names the recipient's APNs token and the one public key that may push to it, and is signed by the recipient's identity key. The sender signs each request. The gateway checks both signatures, builds the APNs request from a fixed set of push kinds, and applies a rate limit per recipient. Details are in [04-transport](../spec/04-transport.md#push-gateway).
- Push content is sealed for the recipient ([06-security](../spec/06-security.md#sealed-messages)), except Live Activity updates, which are minimal by design ([ADR-0008](0008-minimal-live-activity-content.md)).
- Building the apps yourself stays possible: with your own bundle IDs and APNs key, you deploy your own copy of the gateway and point your builds at it.

## Consequences

- Installing rca needs no developer account and no cloud account. The host is the owner's Mac; the only service involved is the gateway, which sees no content.
- The gateway sees metadata: APNs tokens and public keys in push addresses (which links a host to its devices), the time and size of each push, and the sender's IP address. It can drop or delay pushes, which can delay a connection or a notification but can't change or forge them. Apple sees the same for APNs.
- Cost grows with the number of users, but each user causes a few short requests per connection and per notification. It is expected to stay within Cloudflare's free or entry plan for a long time.
- The gateway is a single point of failure for the internet path and for notifications. Local connections don't need it.
- A leaked push address is useless without the sender's key. The gateway can't revoke an address. A recipient ignores pushes from a peer it no longer trusts (they are sealed and signed by that peer), and the rate limit bounds the noise.
