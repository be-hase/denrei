# ADR-0015: A local network only mode for a Mac

- Status: Accepted, amended by [ADR-0017](0017-signaling-through-a-relay.md) (with no pushes, the mode keeps the Mac off the relay instead of off the push binding), [ADR-0018](0018-reaching-a-mac-through-another-mac.md) (another Mac on the network may relay the channel, when its owner turns that on) and [ADR-0034](0034-notifications-when-work-waits-for-the-user.md) (a hub may send the Mac's notifications)
- Date: 2026-12-20

## Context

A Mac reaches the internet for denrei in several ways besides the channel itself: the push gateway (the binding for the Mac app's APNs token, alerts, Live Activity updates, signaling answers), STUN lookups, and port mapping requests to the router. Some Macs shouldn't: a work Mac behind a VPN that offers the internet path no usable candidates, or whose owner's policy keeps it from outside services. Such a Mac works over the local network (its Wi-Fi, or the iPhone's Personal Hotspot), but meanwhile the app keeps trying the internet path to it and the daemon keeps calling the gateway.

Other ways were considered:

- **Relaying through another Mac** on the same network, which would reach the internet in its place. It would carry the work Mac's traffic past its network's controls, which the owner of that network may not allow, and it adds a role to the daemon.
- **A setting in the iOS app for each Mac.** It would stop the app's attempts, but not the Mac's own calls to the gateway.

## Decision

- **The Mac decides.** `transport.internet = false` in the daemon's configuration turns off everything of the daemon's that reaches the internet: the push service (so no binding, alerts or Live Activity updates), and with it the internet path (no STUN lookups, no port mapping, no answers). The daemon gives devices no push address, and quietly takes the Mac app's token and pushes without using them ([08-setup-and-operations](../spec/08-setup-and-operations.md#connecting)).
- **The Mac tells its devices.** `welcome` says `"internet": false` (an additive field: absent means true). The app keeps what the latest `welcome` says, and while it is false doesn't use the Mac app's address: it neither tries the internet path to that Mac nor sends it pushes ([05-protocol](../spec/05-protocol.md#hello)).
- **One switch, not several.** A Mac that may not reach the gateway gains nothing from an internet path, which needs the gateway for signaling, and the reverse. So the mode doesn't keep pushes without the internet path, or the internet path without pushes.

## Consequences

- A local-only Mac sends no notifications. Its devices see its events only while a channel is open: in the foreground, or kept connected in the background ([ADR-0014](0014-staying-connected-in-the-background.md)), where the app gets the events but iOS shows no alert for them.
- The first connection after the switch is turned on can still try the internet path, until the app gets a `welcome` from the Mac; that attempt goes unanswered.
- The Mac app's menu says "Local network only", and `denrei doctor` doesn't warn about the internet path.
- The Mac app itself still registers with APNs (Apple's service, not the gateway) and checks for its updates, as any Mac app does; neither carries denrei's traffic.
- Devices that saw `"internet": false` keep to the local network after the switch is turned back on, until they get a `welcome` from the Mac there. Older apps, which don't know the field, keep trying the internet path; those attempts go unanswered.
