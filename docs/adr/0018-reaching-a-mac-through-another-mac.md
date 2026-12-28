# ADR-0018: Reaching a local-only Mac through another Mac on its network

- Status: Accepted, amended by [ADR-0034](0034-notifications-when-work-waits-for-the-user.md) (a hub also passes on notifications)
- Date: 2026-12-21
- Amends: [ADR-0009](0009-direct-connections-only.md) (a channel may pass through the user's own Mac, which relays its frames unread) and [ADR-0015](0015-local-network-only.md) (relaying through another Mac, set aside there, becomes a setting of that other Mac)

## Context

A Mac set to the local network only ([ADR-0015](0015-local-network-only.md)) never reaches the internet for denrei: no relay connection, no STUN, no internet path. Its devices reach it on its own network only, which suits a work Mac whose network or policy keeps it off outside services. Away from that network, the device can't reach it at all.

The same owner often has another Mac on that network, a personal one, that does run the internet path. That Mac can reach the work Mac over the local network, and devices can reach it over the internet. ADR-0015 set aside relaying through it, because the work Mac's traffic would then leave its network past that network's controls, and because it adds a role to the daemon. The owner who has both Macs is the one to weigh the first, and the second turns out small: the frames on both paths are the same, so a Mac in the middle only moves them from one transport to the other.

## Decision

- **A hub.** A Mac may act as a hub for the other Macs on its network. It is off by default. denrei for Mac turns it on from its menu (**Hub for Macs on This Network**); a daemon on its own takes `transport.hub = true`. A hub needs its internet path: offers reach it only through its relay connection.
- **The device asks the hub.** To reach a Mac through a hub, the device sends the hub an `rtc.offer` with `forward`: the target's address on the hub's network. The offer goes under the hub's grant, sealed to the hub, as any offer to it would; only the hub's paired devices can send one. The hub answers only while it is a hub, only for an address that is local to it by the listener's rule (inside the prefix of one of its own interfaces, neither loopback nor link-local), and only once a TCP connection to that address succeeds, bound to the interface whose prefix takes it in. An offer to any other address gets no reply; one whose address doesn't answer is rejected (`unreachable`).
- **Frames pass unread.** When the data channel opens, the hub connects to the address and moves frames both ways unchanged: data channel messages on one side, TCP framing on the other. The device and the target run the channel handshake and the records end to end: the device pins the target's host key, and the target authenticates the device as on any local connection. The target sees a connection from the hub's local address, which its listener accepts as local. Nothing changes on the target, which can stay local-only.
- **The device learns its hubs.** A `welcome` says when the Mac is a hub (`host.hub`). A `welcome` also lists the Mac's own addresses on its local path (`host.addrs`). The device links a local-only Mac to a hub when an address of each falls in the same prefix (a /24 for IPv4, a /64 for IPv6), with the address it last reached a Mac at standing in for a Mac that lists none. The user can turn that off for each Mac.
- **The path.** For a local-only Mac linked to a hub, the device's internet attempt goes through the hub, at the time and in the race that an internet attempt to the Mac would ([04-transport](../spec/04-transport.md#choosing-a-path)).

## Consequences

- The work Mac's channel leaves its network through the hub, encrypted end to end. The hub sees what any network between the two would: when the channel runs, the sizes and timing of its frames, the handshake's clear fields (the device's id among them), and the target's address. It can't read or change the records, or pose as either end. That the traffic passes the work network's controls is the owner's choice, made by turning the hub on.
- The hub can be asked only for addresses on its own network, and only by its paired devices: it isn't an open proxy. A paired device can still have it try a TCP connection to any port on that network, and learn from `unreachable` whether one answered; the device is its owner's. Its limits apply (attempts open at once, offers per minute), and a relayed attempt counts toward them.
- The target must be at an address its latest `welcome` listed, or, for a Mac that lists none, where the device last reached it. A Mac that took a new address is reached through the hub again after the device has connected to it on its network once more.
- A hub that has gone, or turned its role off, rejects the offers or doesn't answer them; the device then says that the Mac isn't reachable from this network, as before.
- The channel never passes through a server, and there is still no TURN. The hub is one of the owner's own Macs, with the owner's own pairings.
