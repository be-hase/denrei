# ADR-0011: Official builds and a push gateway that carries no content

- Status: Accepted, amended by [ADR-0017](0017-signaling-through-a-relay.md) (the gateway relays sealed requests and sends no pushes) and [ADR-0034](0034-notifications-when-work-waits-for-the-user.md) (it sends notifications to devices)
- Date: 2026-12-15
- Supersedes: [ADR-0004](0004-relay-first-transport.md) (who runs which service)
- Amends: [ADR-0002](0002-native-ios-app.md) (who needs a developer account)

## Context

People should be able to install denrei without an Apple Developer Program membership, without building the iOS app, and without a Cloudflare account. That means official builds of the iOS app (App Store or TestFlight) and of the Mac app (notarized).

An official build has one APNs key, owned by the project. Sending a push needs that key. It can't be put inside the apps, because anyone could take it out and push to every user. So a server must hold the key and send pushes on behalf of the apps. That server is run by the project, so it must be cheap and must learn as little as possible.

## Decision

- A **push gateway**: a Cloudflare Worker that holds the APNs key and forwards pushes to APNs. The project runs it for the official builds. It keeps no state except rate-limit counters, stores no messages, and has no accounts.
- A token can be pushed to only after its app has proved that it receives pushes there: the gateway pushes a challenge to the token and, on the app's signed answer, signs a **binding** of the token to the app's identity key. The gateway keeps no record of it; it checks its own signature later.
- A push needs a **push address** issued by its recipient: the binding, the one public key that may push with it, a generation number and an expiry, signed by the recipient's identity key. The sender signs each request. The gateway checks all three signatures, builds the APNs request from a fixed set of push kinds, and applies a rate limit per recipient. ([ADR-0017](0017-signaling-through-a-relay.md) replaced pushes with the relay, [04-transport](../spec/04-transport.md#relay).)
- Push content is sealed for the recipient ([06-security](../spec/06-security.md#sealed-messages)), except Live Activity updates, which are minimal by design ([ADR-0008](0008-minimal-live-activity-content.md)).
- Building the apps yourself stays possible: with your own bundle IDs and APNs key, you deploy your own copy of the gateway and point your builds at it.

## Consequences

- Installing denrei needs no developer account and no cloud account. The host is the owner's Mac; the only service involved is the gateway, which sees no plaintext content except the minimal status of Live Activities.
- The gateway sees metadata: APNs tokens and public keys in push addresses (which links a host to its devices), the time and size of each push, and the sender's IP address. It can drop or delay pushes, which can delay a connection or a notification, but it can't change or forge their sealed content. Apple sees the same for APNs.
- Cost grows with the number of users, but each user causes a few short requests per connection and per notification. It is expected to stay within Cloudflare's free or entry plan.
- The gateway is a single point of failure for the internet path and for notifications. Local connections don't need it.
- Knowing an APNs token isn't enough to push to it, and a leaked push address is useless without the sender's key. The gateway can't revoke an address, so addresses expire: a recipient ignores pushes from a peer it no longer trusts (they are sealed and signed by that peer) until the peer's address runs out, and the rate limit bounds the noise.
- Whoever runs the gateway holds the APNs key, so they could push visible alerts with any text to tokens they have seen. They can't forge sealed content, and the apps act only on verified content, with one exception: the Live Activity's Stop button sends the turn number (`gen`) from the plaintext Live Activity content, which the gateway could change. A forged one can at most make the daemon refuse the stop, or stop the turn now running in that session rather than the one shown.
