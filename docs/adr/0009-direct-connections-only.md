# ADR-0009: Direct connections only, with signaling through push notifications

- Status: Accepted, amended by [ADR-0017](0017-signaling-through-a-relay.md) (signaling goes through the relay, not pushes) and [ADR-0018](0018-reaching-a-mac-through-another-mac.md) (a channel may pass through the owner's own Mac, which relays it unread)
- Date: 2026-12-15
- Supersedes: [ADR-0004](0004-relay-first-transport.md)

## Context

The channel between a device and the daemon is end-to-end encrypted ([ADR-0005](0005-p256-identities-and-e2e.md)), so a server that forwards it can't read it. Even so, a server that forwards every byte sees when, how much and how often the owner works with their agents, and every conversation depends on it. The goal is that the conversation itself never passes through anyone's server, encrypted or not. Only notifications, which must go through Apple anyway, carry short encrypted excerpts.

The phone and the Mac meet in three kinds of places:

- On the same network: the Mac uses the iPhone's Personal Hotspot, or both are on the same Wi-Fi. A direct TCP connection works, unless the Wi-Fi isolates its clients.
- Across the internet: the phone is on a cellular network and the Mac is at home or at the office, both behind NAT. A WebRTC data channel with STUN usually gets through. It fails when both NATs are symmetric or UDP is blocked. Only a TURN server, which forwards all traffic, would fix that.
- Neither side can be reached from outside, so the two sides need a way to exchange their addresses (signaling) before they can connect. Apple Push Notification service reaches the iPhone app and a Mac app, and the owner needs it anyway for notifications.

## Decision

- Content travels only over direct paths. There is no relay and no TURN.
  - **Local**: the daemon listens on TCP and announces itself with Bonjour. The device finds it on the same network (Wi-Fi or Personal Hotspot) and connects. No server is involved.
  - **Internet**: a WebRTC data channel, with ICE using public STUN (`stun:stun.cloudflare.com:3478` by default) and no TURN.
- Signaling for the internet path goes through push notifications: the device pushes a sealed offer to the Mac app, and the daemon pushes a sealed answer back. Pushes are sent through a small push gateway that holds the APNs key ([ADR-0011](0011-official-builds-and-push-gateway.md)).
- The channel handshake runs on top of every path, so the encryption and authentication of the channel don't depend on the path.
- When no path works, the app says so and suggests Personal Hotspot or the same Wi-Fi. It doesn't fall back to any server.

## Consequences

- The channel never passes through a server. The gateway and APNs carry only pushes: sealed signaling; notifications and the actions taken on them, which hold short end-to-end encrypted excerpts (a command to approve, a reply); and the minimal plaintext of Live Activities ([ADR-0008](0008-minimal-live-activity-content.md)).
- From some networks (symmetric NAT on both sides, blocked UDP), the Mac can't be reached over the internet. Personal Hotspot usually works, because it puts the phone and the Mac on the same network ([Q16](../open-questions.md#q16-bonjour-on-personal-hotspot-and-home-wi-fi)).
- Connecting over the internet costs two pushes and ICE, usually a few seconds; a local connection is immediate. Push delivery is best effort, so an attempt can time out, and is then retried ([Q14](../open-questions.md#q14-push-delivery-for-signaling)).
- The internet path needs the Mac app, which receives the pushes ([ADR-0010](0010-mac-app-runs-the-daemon.md)). The daemon alone offers only the local path.
- STUN reveals each side's public IP address and the time of the request to the STUN server. It doesn't learn who talks to whom or anything of the content.
- Port mapping on the Mac's router (NAT-PMP, PCP, UPnP) can raise the success rate of the internet path later. It is not needed for the first version. (It came in M12, with PCP and NAT-PMP and without UPnP: [04-transport](../spec/04-transport.md#port-mapping), [Q15](../open-questions.md#q15-how-often-the-internet-path-connects).)
