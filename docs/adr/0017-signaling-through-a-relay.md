# ADR-0017: Signaling through a relay the Mac stays connected to, and no push notifications

- Status: Accepted, amended by [ADR-0034](0034-notifications-when-work-waits-for-the-user.md) (the gateway sends notifications to devices)
- Date: 2026-12-20
- Supersedes: [ADR-0008](0008-minimal-live-activity-content.md); [ADR-0009](0009-direct-connections-only.md) and [ADR-0011](0011-official-builds-and-push-gateway.md) where they put signaling and notifications in pushes
- Amends: [ADR-0015](0015-local-network-only.md) (the mode keeps the Mac off the relay)

## Context

The internet path needs signaling: the device's offer has to reach the Mac, and the Mac's answer has to come back. It went through APNs, by a push gateway that holds the APNs key ([ADR-0011](0011-official-builds-and-push-gateway.md)). Pushes to the Mac app are the slow part: macOS treats a third-party app's push topic as nonwaking, and APNs holds such pushes and delivers them in batches, often at once and sometimes minutes later ([Q14](../open-questions.md#q14-push-delivery-for-signaling)). Connecting over the internet could therefore take minutes, and the app couldn't tell a Mac that is asleep from a push that is late.

The pushes also carried notifications: alerts with actions, and Live Activity updates. Their cost is large: bindings of APNs tokens, push addresses with generations and renewal, a Notification Service Extension, background refreshes, and a gateway that signs APNs requests. Their use has turned out small. Agents mostly run in modes that ask for no approval, an approval waits for devices for days ([ADR-0016](0016-approvals-wait-until-the-user-is-at-the-mac.md)), and comparable tools that send no notifications at all serve their users well.

A Mac that keeps a connection open to a server is visible to software that watches a network. That matters for a work Mac, which has the local network only mode for it ([ADR-0015](0015-local-network-only.md)), and not for one's own.

## Decision

- **The Mac stays connected to the gateway.** The daemon keeps a WebSocket open to the gateway, which keeps one Durable Object per host, named by the host id. The daemon proves the host key on connecting, by signing a fresh challenge. The connection carries only sealed messages: the channel stays on the direct paths ([ADR-0009](0009-direct-connections-only.md)).
- **Sealed messages keep their form; only their carrier changes.** What a device sent as a sealed push (an offer, a pairing offer, an unpairing, a command from the outbox) it sends to the host's object in a **relay request**, signed by the sender and carrying a **grant**. The object forwards it to the Mac at once, and returns the Mac's sealed reply, if any (an answer, a rejection, an acknowledgement), as the answer to the request. With no Mac connected, it answers at once that the Mac is offline.
- **Grants replace push addresses.** A grant is the host's signed permission for one sender key to send to it: a paired device's key, bound to its enrollment, or a pairing ticket's key. The host gives a device a new grant in `paired` and `welcome`; a pairing link carries one for its ticket. Grants are long-lived and have no generations, since the daemon, not the gateway, decides what a sender may do: a revoked device's requests reach the Mac only to be refused.
- **No push notifications.** The apps register no APNs tokens, the gateway holds no APNs key, and there are no alerts, notification actions or Live Activities. What a device learns from a Mac, it learns on a channel or in a reply. A Mac can't reach a device on its own: a device it removed learns of it in the reply to its next request, or at its next connection.
- **The gateway stays without stored state.** It stores no messages and keeps no records. The host's object holds the connection, and the rate-limit counters, in memory.

## Consequences

- Connecting over the internet takes about one round trip to the gateway and ICE: a second or two. When the Mac isn't connected (asleep, offline, the daemon not running), the app says so at once.
- The internet path needs only the daemon: the Mac app's APNs registration has no part in it.
- The gateway learns when each host is connected, from which address, and when its devices try to connect, as it learned the time of each push before. It sees no content: every message it forwards is sealed.
- A Mac kept connected sends a WebSocket ping every 30 s; the gateway answers it without waking the host's object, so an idle host costs little.
- Nothing tells the user that a turn finished or that an approval waits while the app is closed. They see it when they open the app, or while the app is kept connected in the background ([ADR-0014](0014-staying-connected-in-the-background.md)).
- The protocol loses its push messages (`host.address`, `push.addresses`, `address.ack`, the host's `unpaired`), and the gateway its bind and push endpoints. Devices and Macs on versions with pushes and ones without can't use the internet path with each other; the local path is unaffected.
