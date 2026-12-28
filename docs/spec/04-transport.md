# 04. Transport

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0012](../adr/0012-webrtc-with-str0m.md), [0015](../adr/0015-local-network-only.md), [0017](../adr/0017-signaling-through-a-relay.md), [0018](../adr/0018-reaching-a-mac-through-another-mac.md)

This document defines how frames get between a device and the Mac, and the relay gateway that sets up the internet path.

Devices and the daemon exchange **frames**. A frame carries either a channel handshake message or an encrypted record ([05-protocol](05-protocol.md), [06-security](06-security.md)). Frames travel over direct paths between the device and the Mac:

1. **Local**: a TCP connection on the same network. The device finds the daemon with Bonjour. This covers Personal Hotspot and a shared Wi-Fi.
2. **Internet**: a WebRTC data channel, set up with ICE and STUN. The two sides exchange their connection details as sealed messages through the gateway's relay ([Relay](#relay)).

No server carries frames. The relay carries only short sealed messages, never a channel, and there is no TURN. A channel may pass through a hub, one of the owner's own Macs, which relays its frames unread to a Mac on its network ([Through a hub](#through-a-hub)). When neither path works, the device can't reach the Mac, and the app says so ([Choosing a path](#choosing-a-path)).

The channel's encryption doesn't depend on the path. Every path carries the same handshake and records.

## Local path

The local path is a TCP connection to the daemon on the same network. It needs no server, and it is the path the app tries first.

### Discovery

Discovery lets a device find the daemon on the local network without the network learning which Denrei host it is.

**Listener.**
- The daemon listens on TCP on all interfaces (one dual-stack socket). `[transport] local = false` turns the local path off ([08-setup-and-operations](08-setup-and-operations.md#configuration)).
- **Local peers only.** At accept, before reading anything and before the connection counts toward the [limits](#limits), the daemon closes a connection whose peer isn't on the local network.
  - **Which peers are local.** The decision is by the connection's source address. A peer is local when it is loopback, link-local, or inside the prefix of one of the Mac's own addresses on an interface that is up and isn't point-to-point (as tunnels and many VPN interfaces are).
  - **Prefixes.** An IPv4-mapped IPv6 address counts as its IPv4 address. IPv4 prefixes keep their netmask. An IPv6 prefix other than a link-local one counts as a /64 at the longest, so an address given alone (a /128 from DHCPv6) still takes in its /64. The prefixes are read again at an accept once they are 250 ms old.
  - **Logging.** Connections closed this way are logged at `debug`, at most one line every 10 s.
- `[transport] listen_port` sets the port. The default, 0, lets the system choose one. The daemon then remembers the port and listens on it again after a restart when it is free; otherwise it takes a new one.
- A fixed `listen_port` that can't be bound leaves the daemon without a local path. It logs the error and keeps running.
- The daemon registers the Bonjour service `_denrei._tcp` with the system's mDNS responder.

**Tags.** The service instance name is a **tag** that only paired devices can recognize. A tag is the first 10 bytes of an HMAC-SHA-256, as lowercase base32 without padding (16 characters):

| Tag | Formula | Announced |
| --- | --- | --- |
| Host | `base32(HMAC-SHA-256(discovery_key, "denrei-local/1" \|\| day)[0..10])` | Always. Today's tag, and also yesterday's during the first hour of the day (UTC) |
| Pairing | `base32(HMAC-SHA-256(T, "denrei-local-pair/1")[0..10])` | While a pairing ticket is open: until it is claimed, closed or expires |

- `day` is the number of days since 1970-01-01 in UTC, as a decimal string.
- `discovery_key` is a random 32-byte secret of the host. Devices receive it at pairing and in `welcome` ([05-protocol](05-protocol.md#hello)).
- A device looks for today's and yesterday's host tags, so a device with a slightly wrong clock still finds the host. It compares names without regard to case.
- The daemon checks which tags it should announce every 30 s, and at once when the discovery key, a pairing ticket or the list of paired devices changes. A new day's tag can therefore appear up to 30 s late.
- The TXT record is `v=1`, nothing else.
- **Name conflicts.** A tag that another service already uses is not renamed, because a renamed tag is no tag. The daemon drops it, logs it ("a Bonjour tag is not announced"), and tries again a minute later. Devices then find the host over the internet path.

**What a tag hides.** The tag hides only which Denrei host this is. The Mac's host name in the service's target record and its IP address are visible on the network, as for any Bonjour service. Anyone on the network can copy a tag and announce it.

**Discovery is a hint.** A device treats a discovered service as a candidate. When the TCP connection or the handshake fails, it tries the next candidate, and the first such failure also starts the internet attempt ([Choosing a path](#choosing-a-path)). Only the handshake authenticates the host.

**Discovery key replacement.** When a device is revoked, the daemon replaces `discovery_key`, with a higher epoch.
- Connected devices get the new key at once (`host`, [05-protocol](05-protocol.md#hello)).
- Other devices get it in their next `welcome`.
- A device keeps the key with the highest epoch it has received, whatever order the messages arrive in ([05-protocol](05-protocol.md#hello)).
- Until a device has the new key, it finds the host at its last known address (below) or over the internet path.

**Last known address.** A device remembers the last address (IP address and port) at which it reached the host over the local path. The internet path has no such address.
- From 2 s after it starts browsing, or from when browsing ends if that comes first, the address goes ahead of tag candidates that haven't been tried yet. A candidate already being tried finishes first.
- If the try fails while Local Network access is denied (as it is while the user hasn't answered the prompt), the device tries it once more when access is granted or browsing ends.
- Only the handshake authenticates the host at this address too.

**Permissions.**
- On iOS, the app declares `_denrei._tcp` in `NSBonjourServices` and a purpose string in `NSLocalNetworkUsageDescription`. It asks for local network access the first time it looks for a host.
- On macOS, the Mac app declares the same keys. The system may ask for the permission when the daemon first announces or accepts connections.
- A refused registration shows in the daemon's log, as a tag that is not announced, retried every minute. `denrei doctor` checks only that the local path listens on a port; the Mac app shows that port in its menu, under **About Denrei**.

**Networks.** With Personal Hotspot, the Mac joins the iPhone's network, and Bonjour usually works on it as on any Wi-Fi ([Q16](../open-questions.md#q16-bonjour-on-personal-hotspot-and-home-wi-fi)). Some Wi-Fi networks (public ones, many offices) isolate their clients. There the local path fails and the internet path is used.

### Framing

Framing delimits frames on a TCP connection. Each frame is `u32 length (big-endian) || payload`, with a payload of at most 512 KiB.

A connection carries one channel. The first frame from the device is one of:
- the handshake's `m1` ([06-security](06-security.md#channel-handshake));
- `r1`, to resume a channel on this connection ([06-security](06-security.md#channel-resumption)).

Another Mac may send a notification for the hub to pass on instead, which is the only frame of its connection ([Through a hub to the gateway](#through-a-hub-to-the-gateway)).

After `r1`, the daemon may answer with an `abort` that leaves the connection open: for a resumption version it doesn't support, or a channel it doesn't know. The device may then send `m1` on the same connection, within the same 5 s handshake limit ([Limits](#limits)). Every other refusal of `r1` closes the connection. A connection takes at most one `r1`.

### Limits

These limits bound what a connection costs the daemon before and after it is authenticated.

| Limit | Value |
| --- | --- |
| Connections that haven't finished the handshake | At most 16. Further connections are closed at once |
| Time to finish the handshake | 5 s from accepting the connection. A channel resumption counts as a handshake until `r3` is verified |
| Keepalive | A side that has sent nothing for 20 s sends an empty record (an acknowledgement) |
| Silence | A side that hears nothing for 45 s closes the connection. The channel itself can still be resumed ([06-security](06-security.md#channel-resumption)) |
| Stalled sends (device) | A device whose records wait because the transport's send queue is filling up closes the connection when the transport writes nothing for 45 s |
| Stalled writes (daemon) | A frame the daemon can't write within 20 s closes the connection |
| Daemon send queue | 256 frames per connection |

**Pairing.** A pairing handshake is accepted only while a ticket is open. The ticket is used up only when a handshake proves knowledge of `T` (a valid `m3`). A connection that fails before that therefore doesn't block the real device. The timeouts after the handshake are in [06-security](06-security.md#pairing).

## Internet path

The internet path connects a device and the Mac on different networks with a WebRTC data channel. The two sides exchange their connection details through the gateway's relay; frames never pass through a server.

### ICE

This section defines how an attempt is set up, which addresses it may send to, and how frames travel on the data channel.

#### Sessions

Each attempt is one str0m session on each side, set up through str0m's direct API, with no SDP ([ADR-0012](../adr/0012-webrtc-with-str0m.md)). Both sides run the same code, [`denrei-rtc`](#denrei-rtc).

- **ICE roles.** The device starts as the ICE controlling agent and the daemon as the controlled one.
- **DTLS and SCTP roles.** These are set by the attempt's direction, apart from the ICE roles. The device is the DTLS client (it starts DTLS as the active side) and the SCTP client. The daemon is the DTLS and SCTP server.
  - When ICE resolves a role conflict and switches an agent's ICE role (RFC 8445, 7.3.1.1), the DTLS and SCTP roles stay as they are.
  - Besides the test with complementary roles, a test starts both sides as controlling and checks that the channel still opens, with the device as the DTLS and SCTP client.
- **Data channel.** The session has one data channel, `denrei/1`, negotiated out of band with SCTP stream id 0, reliable and ordered. Neither side opens it in band.
- **SCTP limits.** The send and receive limits are both 65536 bytes, on both sides.
  - The receive limit is set explicitly (`RtcConfig::set_sctp_max_message_size(65536)`).
  - The send limit is the value the direct API applies when no SDP names the peer's limit: 65536 in the pinned str0m. A test asserts it. SCTP refuses a larger message without sending it.
- **Randomness.** No str0m default is used for values a peer must not predict.
  - `denrei-rtc` generates each attempt's ICE username fragment (8 characters) and password (24 characters) from the operating system's random source, and sets them explicitly.
  - The gatherer's STUN transaction ids come from the same source.
  - So do str0m's own random values (its ICE transaction ids and role tie-breaker), through a vendored patch ([ADR-0012](../adr/0012-webrtc-with-str0m.md)).
  - The checks don't depend on unpredictable transaction ids anyway. Every ICE check and response carries `MESSAGE-INTEGRITY` keyed by the attempt's password, so a predicted id can't produce a response that str0m accepts.
- **Certificates.** Each attempt generates a fresh, self-signed ECDSA P-256 certificate on each side (a second vendored patch). The SHA-256 fingerprint of the peer's certificate must equal the one in the peer's signaling message, or the attempt fails with `fingerprint`. The check is never turned off.
- **ICE before DTLS.** Neither side sends DTLS or data to an address that hasn't answered an authenticated check from that address, or takes DTLS from one.
  - ICE checks use the attempt's credentials from the signed, sealed messages (STUN short-term credentials with `MESSAGE-INTEGRITY`). str0m answers only checks that carry them.
  - str0m sends DTLS only on a nominated pair whose checks succeeded both ways.
  - str0m matches a Binding response by transaction id and integrity alone. `denrei-rtc` therefore also checks the response's addresses before str0m sees it ([tuple check](#bounds)), and lets DTLS in only from addresses that completed an authenticated check ([DTLS sources](#bounds)).

#### Servers and signaled values

- **ICE servers.** `stun:stun.cloudflare.com:3478` by default. The daemon's `[transport] stun` sets the list; an empty list turns STUN off, which leaves host candidates and, while `[transport] port_mapping` is on, the router's mapping ([Port mapping](#port-mapping)). The app uses the default. There is no TURN.
- **No trickling.** Each side gathers for at most 2 s, and usually much less ([Gathering](#gathering)), then sends all its candidates in one message. An attempt therefore takes one offer and one answer, plus resends when a relay request gets no answer ([Signaling](#signaling)).
- **No SDP.** Both ends are Denrei, so the signaling messages carry only what differs between attempts: the ICE username fragment and password, the DTLS certificate fingerprint (SHA-256) and the candidates, in a compact form ([05-protocol](05-protocol.md#signaling-messages)). Each side applies the peer's values directly to its session.
- **No mDNS names.** Candidates carry IP addresses; host candidates are never hidden behind mDNS names.
- **Binding to identities.** The fingerprints are inside the signed, sealed messages, so the data channel is bound to the identities of both sides. The channel handshake runs on top as usual.

#### Candidate classes

These rules limit which addresses a signaling message can make either side send to. A device and a Mac on the same network use the local path. Their candidates never carry private addresses; ICE can still use one as a peer-reflexive address once it has sent an authenticated check (below). The one private address in signaling is an offer's `forward` to a hub, sealed to the hub, which connects to it over TCP and never as an ICE candidate ([Through a hub](#through-a-hub)).

| Class | Rule |
| --- | --- |
| Signaled | Host candidates whose address is global unicast, and server-reflexive candidates whose mapped address is global unicast. Nothing else is signaled or accepted from a signaling message |
| Received | Each side checks the candidates it receives against the signaled classes and drops the others before passing any to str0m. An `ice` with more than 8 candidates is refused as a whole ([05-protocol](05-protocol.md#signaling-messages)). Candidates are added in the order received until the next one would make the attempt's candidate pairs exceed 16; it and the rest are left out |
| Peer-reflexive | Accepted only as str0m learns them, from the source address of an authenticated check. The answer to such a check goes back to the address that sent it |

**Not global unicast** means any of these: private (10/8, 172.16/12, 192.168/16), unique local (fc00::/7), loopback, link-local, shared address space (100.64/10, as carriers use for their NAT), multicast, broadcast, unspecified, or any other block of IANA's IPv4 and IPv6 Special-Purpose Address Registries, whatever the registry's "Globally Reachable" column says. The reachable blocks hold anycast service addresses (PCP, TURN, AS112, AMT), never a host's own address, so a candidate there is never a real peer.

**Destinations outside the signaled classes.** `denrei-rtc` sends str0m's datagrams to such an address (for example on the same LAN) only if that address has sent this attempt an authenticated Binding request, that is, only to a peer-reflexive address. Other datagrams from str0m to such addresses are dropped.

- **What the check proves.** The request's integrity proves that the sender knows the attempt's ICE password, not that the source address is its own. A peer that forges a private source address, where the networks between let such a datagram through, can make the other side send STUN to that address, within the [budget](#bounds) ([06-security](06-security.md#threats-and-mitigations), T16).
- **Port mapping.** The daemon's own port-mapping requests go to the default gateway, which is a private address ([Port mapping](#port-mapping)).

#### Bounds

`denrei-rtc` enforces these bounds itself, at the datagram layer below str0m, rather than trusting candidate admission alone: it sees every datagram str0m emits before it is sent. Each bound has its own tests.

- **Pacing.** str0m's check pacing is set explicitly to its defaults: retransmits after 250 ms, doubling up to 3 s, and at most 9 retransmits. A pair that never answers therefore costs at most 10 Binding requests before it fails.
- **Pairs.** Per attempt, `denrei-rtc` counts the distinct (local socket, remote address) tuples that str0m's transmits use, peer-reflexive ones included. A transmit that would make a 17th is dropped, and the attempt closes with `protocol`.
- **Outbound budget.** Each instance keeps a rolling budget per destination IP address, across all its attempts: at most 1,280 datagrams toward any one address in any 60 s, about 130 KB of STUN.
  - It covers every datagram str0m emits, including Binding responses, not only Binding requests, and the port-mapping requests except the final delete ([Port mapping](#port-mapping)).
  - The window slides exactly. The budget keeps the send time of each datagram it counted in the last minute, read from the clock as the datagram goes out, so no burst at a window's edge can double it.
  - Datagrams beyond it are dropped silently, as if lost. The budget holds however attempts come and go.
  - Once an attempt's channel is open, its DTLS records (datagrams whose first byte is 20 to 63) are outside the budget. str0m sends DTLS only on a pair it nominated after authenticated checks, so the exemption follows a renomination by itself, and SCTP bounds the traffic. STUN datagrams always stay under the budget, before and after open.
- **Tuple check.** For each Binding request str0m sends, `denrei-rtc` records the transaction id with the destination address and the socket. A Binding response whose source address isn't that destination, or that arrives on another socket, is dropped before it reaches str0m (RFC 8445, 7.2.5.2.1).
- **DTLS sources.** Until the handshake ends, DTLS alerts are plaintext and unauthenticated. Without this rule, any host that can reach a socket could end a pending attempt with one.
  - A received STUN message reaches str0m only if str0m's ICE agent accepts it (`Rtc::accepts`). `accepts` takes any STUN from the nominated remote address without checking it, so before such a message can validate its source, `denrei-rtc` checks it itself.
  - A Binding request must carry a valid `MESSAGE-INTEGRITY` keyed by the attempt's own password, and a Binding success response one keyed by the peer's. Either must end with a valid `FINGERPRINT`.
  - Only a message that passes this check validates its (socket, source address) tuple. One that fails it still reaches str0m if str0m accepts it, but validates nothing. Every other datagram, DTLS included, reaches str0m only from a validated tuple, and is dropped silently otherwise.

#### Messages

The data channel carries frame payloads without the TCP length prefix. A frame is split into messages of `u8 flags || bytes`, each at most 65536 bytes with the flags byte included.

| Flag bit | Meaning |
| --- | --- |
| 0 | More messages of this frame follow |
| 1 | First message of a frame |
| 2 to 7 | Reserved, zero |

- A sender sends the messages of one frame before starting the next.
- The receiver reassembles one frame at a time and rejects frames above 512 KiB.
- Any of the following closes the attempt with `protocol`:
  - a message without bit 1 while no frame is under way;
  - a message with bit 1 while one is (another frame interleaved into it);
  - a set reserved bit;
  - a frame left unfinished for 10 s.
- The data channel's send queue is bounded ([Sending](#denrei-rtc)).

The daemon also asks the Mac's router for a port mapping, and signals the mapped address ([Port mapping](#port-mapping)).

### Port mapping

A Mac behind a home router's NAT is reachable from the internet only through a mapping the router keeps open. A STUN server's answer shows the mapping the router made for one destination, and a router whose mappings depend on the destination doesn't let the device's packets in through it. So the daemon also asks the router itself for a mapping, with PCP (RFC 6887), or NAT-PMP (RFC 6886) for a router that only knows that ([Q15](../open-questions.md#q15-how-often-the-internet-path-connects)).

**When.**
- Port mapping is on by default on the daemon; `[transport] port_mapping = false` turns it off. `denrei-rtc` leaves it off unless its configuration sets it, and the app doesn't, so the device never asks.
- An attempt asks for one socket: the first of its IPv4 sockets whose address is private (10/8, 172.16/12, 192.168/16) and belongs to the default route, when the default gateway's address is private too.
- Nothing is asked otherwise. A Mac with a global address, or on a network whose gateway isn't a private address, sends nothing.
- The default gateway is read from the routing table (a routing socket on macOS and iOS) on a thread of its own, so the instance's worker never waits for it. Gathering waits for the answer as it does for a mapping.

**Requests.** They go from that socket to the gateway's port 5351, so the answers come back on it, and the mapping is for that socket's own address and port.
- PCP: a `MAP` request for UDP from the socket's address and port, suggesting the same external port and any external address, for 7200 s, with a 12-byte nonce from the operating system's random source.
- **NAT-PMP fallback.** A router that answers the PCP request, while the first mapping is still being asked for, with either of these is asked again at once with NAT-PMP (the external address request and the UDP mapping request). The mapping holds once both are answered.
  - PCP's `UNSUPP_VERSION`. It counts only in a whole answer to the request, like any PCP answer (below), and with a version other than PCP's 2.
  - NAT-PMP's "unsupported version" (at least 8 bytes, result 1, with opcode 0 or 128, or 129 as some routers send). This form has no nonce, so only its source, the gateway's address and port, vouches for it, as for every NAT-PMP answer.
- **Retransmits.** A request is sent again after 250 ms and 500 ms. With no answer 1 s after the third, the router counts as not mapping.
- **Budget.** Each request but the final delete counts against the [outbound budget](#bounds). A request that can't be sent counts as lost. It says nothing about the socket, whose health ICE's own sends judge.

**Answers.** An answer counts only if it comes from the gateway's port 5351 on that socket, and:

| Protocol | An answer must |
| --- | --- |
| PCP | Be a whole MAP response, whatever its result: 60 to 1100 bytes in whole 4-byte words, with the response opcode of `MAP`, and the request's nonce, protocol and internal port. Anything else, a header alone included, is ignored as if it never came |
| NAT-PMP | Carry the request's internal port |

A refusal, a zero port or lifetime, an unspecified external address, or a PCP address that isn't IPv4 means no mapping. Other datagrams from the gateway go on as any other datagram would.

**Signaling.**
- Gathering waits for a mapping that is still being asked for, within its limits (2 s, and 300 ms after the first server-reflexive candidate). A mapping that only comes after gathering ended isn't signaled, and a gateway found only after the limit isn't asked.
- The mapped address is signaled as a server-reflexive candidate whose base is the socket. It goes ahead of the STUN server's mapping when the two differ, since it holds for any peer.
- It passes through the [candidate classes](#candidate-classes) like any other. A router that is itself behind a carrier's NAT maps to a shared address (100.64/10), which isn't signaled.
- When the mapping lapses, or the router maps the socket to another address, the old address leaves str0m's candidates (unless the STUN server reported the same one).

**Renewal.**
- A first grant shorter than 60 s isn't used.
- A mapping is renewed at half the lifetime the router granted, asking for the external address and port it granted. This holds for a renewal's grant too, however short, though at least 1 s after its answer.
- The lifetime counts from the answer that granted it. With NAT-PMP, that is the mapping request's answer, whenever the external address's answer comes; a grant that has lapsed by then isn't used.
- A NAT-PMP renewal needs only the mapping request's answer. The external address last answered stands until another usable one comes, and a failed address answer is ignored.
- A renewal that isn't answered is tried again after half the time left, at least 4 s and at most 30 s later, until the mapping expires at the end of the lifetime granted.
- A refused renewal leaves the mapping as it is until then, and it isn't asked for again. A late grant answering an earlier request doesn't change that.

**Deletion.** When the attempt closes, the instance's shutdown included, the mapping is deleted with a request for lifetime 0 (with no suggested external address or port).
- This goes out whenever a request was sent, answered or not, since an answer can be lost after the router mapped.
- A socket dropped after errors can't send it, so its mapping lapses at the end of its lifetime.

**Status.** An open attempt's path shows the mapping, after the STUN server's mapping when there is one: `host 192.168.1.20:50000 (srflx 203.0.113.7:61000) (mapped 203.0.113.7:50000) -> srflx ...`.

**UPnP IGD** isn't used. It takes SSDP multicast discovery, then HTTP and SOAP toward a URL the answering device chooses. That is a larger surface than the two fixed-format UDP exchanges, for routers that mostly also speak NAT-PMP or PCP.

**Tests** never ask the real router. A fake PCP and NAT-PMP server on loopback stands in for it, and the end-to-end scripts turn port mapping off. Kani proofs cover the handling of router answers ([06-security](06-security.md#fuzzing)).

### Signaling

Signaling is the exchange of the two sides' ICE details as sealed messages through the relay, and the rules that tie an attempt to the peer that asked for it.

```
device                         gateway (relay)                 daemon
  │ gather candidates (≤ 2 s)
  │ rtc.offer, sealed to the host ─▶ POST /v1/relay ─▶ message ─▶ checks it, gathers (≤ 2 s)
  │ ◀── 200 {reply} ◀──────────────────────────── reply: rtc.answer, sealed to the device
  │ ICE checks, DTLS, data channel "denrei/1" opens
  │ channel handshake (m1, m2, m3) on the data channel ──────────────▶
```

The offer is the message of a relay request, and the answer comes back as the reply to that same request ([Relay](#relay)). A paired device sends under its own grant (`peer`); a device pairing over the internet sends under the pairing link's grant (`pair`, [06-security](06-security.md#pairing)). The offer and the answer are sealed messages ([06-security](06-security.md#sealed-messages)), with the contents described in [05-protocol](05-protocol.md#signaling-messages). Each attempt has a random 16-byte `attempt` id and an expiry 60 s ahead, in both modes: the offer's `expires`, which the answer carries too.

#### Offer limits

- The daemon ignores offers that are expired, already seen, or from a device that isn't paired, and replies nothing. An offer from a device whose latest enrollment was revoked gets the reply `unpaired` ([05-protocol](05-protocol.md#sealed-one-shot-messages)).
- The daemon takes at most 4 new attempts per device per minute; offers beyond it get no reply. A repeated offer doesn't count.
- The daemon keeps at most 8 attempts open at once, in both modes, open channels included. An offer beyond that gets `rtc.reject` with `busy`.
- The device keeps at most 8 attempts open at once.
- The relay bounds each sender as well ([Relay](#relay)).

#### Attempt binding

Each side keys an attempt by the authenticated peer, the mode and the attempt id.
- The peer is the device that signed the offer, or, for a `pair.offer`, the device named by its `sign_key`.
- The mode is `device` or `pairing`.
- The remote `ice` is applied exactly once.

**Answers within the relay's wait.** The daemon holds an offer's reply for up to 6 s while it gathers ([Relay](#relay) gives it 8 s to reply).
- When the answer is ready in time, the reply carries it.
- Otherwise the reply is empty, and the attempt goes on gathering. The device sends the same offer again 500 ms later, and that repeat gets the answer once it is ready.

**Repeated offers.**
- A later offer for the same attempt, with a new message `id` and the same `ice`, gets the attempt's answer, within the same 6 s. The answer goes out as a new message with a fresh `id` and the attempt's `expires`. The attempt keeps its sockets, credentials and deadline.
- A later offer with a different `ice` is dropped. So is a repeat after the attempt opened, failed or was revoked, and a repeat from another enrollment of the device than the one that started the attempt.

**Answers.** The device applies an `rtc.answer` only if it is signed by the pinned host (during pairing, the host key from the pairing link) and names the attempt it was sent for. Other replies are dropped. An `rtc.reject` must also fit the attempt's mode: `busy` for either mode, `pairing_closed` for a pairing attempt.

**The first frame.** On the data channel, `m1` must match the attempt; otherwise the attempt closes.
- In device mode, its `device_id` must be the offer's device, still paired in the enrollment the offer was taken in. A later pairing with the same key doesn't inherit the attempt.
- In pairing mode, the pairing handshake must use the `pair.offer`'s keys.
- A device-mode attempt may carry `r1` instead, to resume a channel of the offer's device in that same enrollment ([06-security](06-security.md#channel-resumption)). A pairing attempt can't.

**Revocation.** Revoking a device closes its open and pending attempts at once. Its next relay request gets the reply `unpaired`, which tells it that the Mac removed it ([06-security](06-security.md#unpairing)).

**Finished attempts.** Attempt ids that are done (opened, failed or closed) are kept until their expiry, and messages for them are dropped.

**Sending again.** While no answer has come and the attempt's deadline holds, the device sends the same attempt again: the same attempt id, `ice` and `expires`, in a new message with a new `id`, in a new relay request.
- After an empty reply, or `504`: 500 ms later.
- After a request that failed on the way (the network, an answer that can't be read, a `5xx` other than `503` and `504`): after 1 s, doubling up to 8 s, with jitter (75 % to 125 %).
- After `409`: at once, with a new request id.
- After `429`: once `retry_after` has passed. The pause holds for every offer to that host, across attempts and reconnections. When it would reach past the attempt's deadline, the attempt ends at once.
- `503` (the Mac isn't connected to the relay) ends the attempt at once, and so does any other refusal (`400`, `403`, `413`).
- The device stops sending when an answer could no longer be applied (less than 4 s left). Once the attempt has failed or its deadline has passed, a retry is a new attempt.
- An offer too large for a relay request loses candidates from the end until it fits.

**Pairing over the internet.** A pairing link allows one internet attempt.
- An attempt that ended with `503` (nothing was forwarded) leaves the link usable.
- Once an offer may have reached the Mac (a reply came, or a request got `504`, failed on the way, or was given up on its way), the link's ticket counts as spent on the internet path: a failed attempt, or a deadline passed, needs a new link ([05-protocol](05-protocol.md#signaling-messages)).
- A pairing given up after its offer went out (the pairing screen closed, the app locked) keeps its attempt until its deadline, and the next pairing with the same link sends that same attempt again.

**The winner** is the first channel to finish its handshake, on either path ([Choosing a path](#choosing-a-path)). Once one does, the device closes its other attempts to that host. Opening a data channel alone decides nothing. A resumption is decided by the host's `r4`.

**Pairing** shares one ticket between the paths, and only the daemon knows which path's `m3` consumed it: the other path's handshake then fails at the daemon.
- So in pairing mode the device keeps its other attempts until the daemon's first message arrives on the finished channel: `pair.host`, which the daemon sends within about 1 s of `pair` (the device waits up to 5 s for it) ([05-protocol](05-protocol.md#pairing-messages)). It proves the daemon awarded the ticket to that path.
- In device mode nothing is shared, and the end of the handshake decides.

#### Deadlines

Each attempt has one deadline on the monotonic clock: `open_by`, by which its data channel must open. `denrei-rtc` takes deadlines only as relative times.

| Side | `open_by` |
| --- | --- |
| Device | The attempt's expiry, 60 s after it begins. When the answer arrives, it becomes the earlier of that and 10 s after the answer |
| Daemon | The offer's expiry, converted once when the offer arrives: `now + (expires - wall clock now)`, at least 1 s and at most 60 s |

- **Late answers.** An answer that arrives with less than 3 s left before the expiry isn't applied, and the device closes that attempt. In device mode it starts a new one. In pairing mode the ticket is spent, and the pairing fails as unanswered.
- **STUN keepalive.** While the device waits for the answer, `denrei-rtc` refreshes every server-reflexive mapping it advertised. Every 10 s it sends a STUN Binding request through the same socket, to the same STUN server address, that produced the mapping.
- **Handshake.** After the channel opens, the daemon gives the handshake the same deadline as on the local path ([Limits](#limits)). It must finish within 5 s of `open`, so a peer that opens the data channel and sends nothing gives up its attempt's slot.

#### Delivery and what the app shows

- **The relay answers at once.** A request reaches the Mac within the gateway's round trip, or the gateway says why not, so the app knows within seconds whether the Mac is reachable over the internet.
- **Mac not connected.** A `503` means that the Mac's daemon isn't connected to the relay (the Mac app isn't running, the Mac is asleep or offline, or the Mac uses the local network only). The attempt ends at once, and the app says that the Mac isn't reachable over the internet, and to check that Denrei for Mac is running and the Mac is awake.
- **Waiting for the answer.** The app shows "Connecting…" with "Asking the Mac over the internet…". Once 15 s have passed without an answer (checked as each request comes back, and a request can take up to 20 s), it adds that the Mac didn't answer yet and may be busy finding a way to connect, and keeps trying.
- **No answer.** When the attempt can no longer use an answer, it fails: the app reports that the Mac didn't answer over the internet (or the last refusal, when no offer may have reached the Mac) and retries with [backoff](#connection-lifecycle-device).
- **No direct path.** After an answer, if the channel doesn't open by `open_by`, the app reports that this network can't connect directly, and suggests Personal Hotspot or the same Wi-Fi.

### denrei-rtc

The internet path is implemented once, in the Rust crate `denrei-rtc` in the daemon workspace ([ADR-0012](../adr/0012-webrtc-with-str0m.md)).
- The daemon uses it as a crate.
- The iOS app links it as a static library behind a C ABI, and DenreiKit wraps each open attempt as a `FrameTransport`.
- `denrei-rtc` owns everything below frames: the UDP sockets, candidate gathering, port mapping, str0m, fragmentation and the attempt timers.
- The callers own signaling (sealing, the relay, attempt binding and the limits in [Signaling](#signaling)) and the channel on top.

#### API

The API's unit is an attempt, and it carries frames, not datagrams.

| Call | What it does |
| --- | --- |
| `begin(role, open_within)` | Starts an attempt as `device` or `host`, and returns its handle at once, before any event for it. It binds the attempt's sockets and starts gathering. `open_within` is relative; `denrei-rtc` turns it into the attempt's `open_by` once, on the monotonic clock, when the call is made. The attempt closes with `not_connected` if its channel isn't open by then |
| `apply_remote(attempt, ice, open_within)` | Refuses an `ice` that breaks the limits in [05-protocol](05-protocol.md#signaling-messages). Otherwise it sets the peer's credentials, fingerprint and candidates (filtered as in [Candidate classes](#candidate-classes)), and starts ICE, DTLS and SCTP. `open_within` is converted in the same way, and can only make `open_by` earlier. A second call for the same attempt is refused. The daemon applies an offer's `ice` as soon as it begins the attempt, before its own gathering ends |
| `send(attempt, frame)` | Queues one frame payload (at most 512 KiB) on an open attempt. It is refused before the channel opens. A frame that doesn't fit the send queue closes the attempt with `send_queue_full` |
| `consumed(attempt, n)` | Tells `denrei-rtc` that the caller has taken the next `n` frames delivered on the attempt ([Sending](#sending)) |
| `close(attempt)` | Closes the attempt and its sockets |
| `set_interfaces(names)` | Sets the interfaces to use, in order, for later attempts ([Interfaces](#interfaces)) |

| Event | Meaning |
| --- | --- |
| `gathered(ice)` | Gathering has ended. `ice` is the compact object for the offer or answer ([05-protocol](05-protocol.md#signaling-messages)), as JSON |
| `open(path)` | The data channel is open. `path` names the selected candidate pair (types and addresses), for status and diagnostics, in the form shown in [Port mapping](#port-mapping) |
| `frame(bytes)` | One reassembled frame payload, in order |
| `written(n)` | The first `n` frames queued on the attempt have been handed to SCTP whole. The callers' `flush` waits on it. A frame SCTP took is reported before a `closed` that follows in the same step |
| `closed(reason, detail)` | The attempt ended. Nothing follows for it |
| `released` | The instance stopped ([C ABI](#c-abi)). It names no attempt and is the instance's last event |

Close reasons:

| Reason | Cause |
| --- | --- |
| `not_connected` | `open_by` passed before the channel opened. The detail says which: the peer's candidates never arrived; no candidate pair answered; a pair answered but DTLS or SCTP didn't finish; or the two sides had no address family in common, naming the families each side had (IPv4, IPv6, both or none) |
| `fingerprint` | The peer's certificate doesn't match |
| `disconnected` | ICE lost the path after the channel opened and didn't get it back within 10 s |
| `peer_closed` | The peer closed the channel |
| `protocol` | A message or frame breaks the rules in [ICE](#ice) |
| `flooding` | The peer sent more than the caller has consumed ([Sending](#sending)) |
| `send_queue_full` | A frame didn't fit the send queue |
| `no_candidates` | No usable local socket |
| `internal` | A panic, or DTLS couldn't be started |
| `local` | `close`, or the instance's shutdown |

#### Thread

One thread per `denrei-rtc` instance runs every attempt. It waits on all the attempts' sockets and a wake-up handle (kqueue), and on the earliest timer. Calls are non-blocking and may come from any thread.

- **Command queue.** Most calls post a command to the thread. The queue holds at most 1,024 commands; a call that finds it full fails with `busy` and changes nothing.
- **Acknowledgements.** `consumed` doesn't use the queue. It adds to a counter on the attempt, which the thread applies before it counts each new frame. An acknowledgement therefore never waits behind commands or socket reads, and can't be refused with `busy`.
- **Cutoff.** The instance's `closing` flag lives under the command queue's lock. A call checks it and enqueues under that one lock, and shutdown sets it under the same lock, so each command is either admitted before the cutoff or refused with `closed`. Commands admitted before the cutoff are still processed during shutdown, as part of it: every attempt ends with exactly one `closed` event (`local`), so no admitted command is lost without its attempt's `closed`.
- **Close and shutdown.** `close` and shutdown don't use the queue, so they work when it is full. They set a flag on the attempt or the instance and wake the thread. The thread acts on the flags before it takes the next command and before each socket's batch of reads, so revocation always reaches the attempts it closes. Each step of an attempt also looks at both flags before its deadlines, so an explicit close that comes while a deadline passes ends the attempt with `local`.
- **Publication.** No event ever names an attempt id the caller wasn't given.
  - `begin` makes the attempt known to calls and to shutdown in the same step as admitting its command, under the queue's lock.
  - After it has handed the id to its caller (for the C ABI, written it to `out_attempt`), it sets the attempt's `published` flag and wakes the thread. The thread holds every event for an attempt, in order, until it sees that flag, however long `begin` takes to return.
  - A refused `begin` leaves nothing behind.
  - The Rust API has the same handoff. `begin_with` takes a closure that receives the id before any event for it can reach the sink, for a caller that routes events by id on another thread; plain `begin` publishes as it returns.
  - If the handoff panics instead (a caller's `begin_with` closure that unwinds), a drop guard abandons the attempt: it closes with `local`, none of its events is delivered, and shutdown doesn't wait for it.
  - After a panic, the thread sets the poisoned flag under the queue's lock too, so every attempt is either admitted before it, and then closes with `internal`, or refused.
- **Delivery.** Rust callers get events on a channel or through a sink (`Rtc::with_sink`, which the daemon uses). C callers get them through a callback on the `denrei-rtc` thread, which copies what it needs and returns at once. A sink or callback that panics is caught on the thread.

#### Sockets

Each attempt binds one UDP socket per local address it uses, on a port the system chooses. The socket is bound to that address and to its interface (`IP_BOUND_IF`, `IPV6_BOUND_IF`), so its packets leave through that interface even when another interface has the default route.

- Its address is a local host candidate (signaled only if global, see [Candidate classes](#candidate-classes)) and the base of the server-reflexive candidate found through it.
- **Why one socket per address.** str0m pairs a received datagram by its destination address and sends from a given source address. With one socket per address, the receiving socket names the destination, and the transmit's source names the socket. One wildcard socket would instead need the destination of every datagram (`IP_RECVDSTADDR`, `IPV6_RECVPKTINFO`) and a source address on every send, and it couldn't pick the interface.
- Sockets live as long as their attempt. A network change starts a new attempt rather than rebinding.

**Send errors** are handled per destination and per socket:

| Error | Effect |
| --- | --- |
| `EHOSTUNREACH`, `ENETUNREACH`, `EADDRNOTAVAIL` on a send to one address, or `EPERM` when Local Network access is denied for it | Marks only the pairs toward that destination as failed; the socket carries on with its other pairs. The socket stops sending to that destination, except for one try a second, and every datagram meant for it still counts as a failed send. A send that succeeds clears the mark |
| `ENOBUFS`, `EWOULDBLOCK`, `EINTR` | Transient: a failed send that marks nothing |
| A failed bind, `EBADF`, `ENOTCONN` and other errors not tied to a destination, including receive errors | Drops the socket from the attempt, with its candidates. The other sockets carry on |

- **Dropping a destination.** After 5 failed sends in a row toward a marked destination, and once no live socket of its family can reach it, str0m is told to drop the destination and every pair toward it (`invalidate_candidate`). ICE then moves on to other pairs instead of waiting for those checks to time out.
  - The destination is matched by address, whatever its candidate came from: `denrei-rtc` records every remote address str0m sends to, and peer-reflexive candidates str0m learned are dropped the same way as signaled ones.
  - str0m then refuses to learn that address again from a later check.
- **Dropping a socket.** A socket with 5 failed sends in a row toward every destination it has tried is dropped too, for example on a cellular interface without service, where every destination fails.
- The attempt closes with `no_candidates` only when no socket is left.

#### Interfaces

**Addresses used.** Interfaces that are up, with IPv4 addresses other than loopback and link-local, and IPv6 global unicast addresses. A private IPv4 address still yields a server-reflexive candidate.
- Deprecated IPv6 addresses aren't told apart. Reading the flag takes an ioctl whose argument layout the platform doesn't publish in a stable form, and a deprecated address still works for new traffic while it is valid.
- At most 4 addresses are used, at most one per address family per interface, in the order below.

**Which interfaces.**
- With no list of interfaces, these are left out by name: tunnels and VPNs (`utun*`, `ipsec*`, `gif*`, `stf*`), peer-to-peer Wi-Fi (`awdl*`, `llw*`), bridges (`bridge*`, for Internet Sharing and virtual machines) and `anpi*`. The interface of the default route comes first. This is the daemon's case.
- A list of interfaces (the configuration's `interfaces`, or `set_interfaces`) means "only these, in this order", and the names above are not excluded.
- On iOS, the app passes the interface names in the order `NWPathMonitor` reports them, the one in use first. It sets them on the running instance and in the configuration of any instance it creates later.

#### Gathering

Gathering finds each socket's server-reflexive candidate, and ends in the `gathered` event.

- **Host candidates** are ready at once.
- **Resolution.** STUN server names are resolved per path. For each socket, the name is resolved through its interface (`DNSServiceGetAddrInfo` with the interface index), on a helper thread because resolution blocks.
  - An IPv6-only path gets the addresses its network synthesizes for an IPv4-only server (NAT64).
  - A STUN server given as an IPv4 literal is resolved the same way on an IPv6-only path, which yields a synthesized address where the network offers one.
  - The peer's IPv4 candidates aren't synthesized.
- **Requests.** Every socket sends a Binding request to every server address of its family, all at once, and retransmits after 250 ms, 500 ms and 1 s.
- **Answers.** The first valid answer on a socket gives its server-reflexive candidate. A valid answer:
  - matches a transaction id the gatherer sent;
  - comes from that server's address;
  - carries `XOR-MAPPED-ADDRESS`;
  - maps to an address of a signaled class, of the socket's own family, with a port other than 0.

  A mapped address equal to the host address adds nothing. Answers to the gatherer's transactions, and the router's answers ([Port mapping](#port-mapping)), are consumed there; every other datagram goes to str0m.
- **End.** Gathering ends when every socket is done and no port mapping or gateway lookup is pending, 300 ms after the first server-reflexive candidate (a STUN server's answer that maps to an address other than the socket's, or the router's mapping), or 2 s after the attempt starts on the thread, whichever comes first.
  - The 300 ms bound keeps a side from waiting out the retransmits of what doesn't answer, most often a router that doesn't map. It also leaves out what answers slowly: another interface's server-reflexive candidate (cellular next to Wi-Fi, say), or a router's mapping that comes later. Such a mapping isn't signaled, as one after the 2 s limit isn't ([Port mapping](#port-mapping)).
  - A socket is done when it has an answer, when it is dropped, or when it has no server: its family has no literal server and every resolution for it has finished without an address.
  - Completion is judged only once every socket has its literal servers, so a socket without servers can't end gathering before another socket's first request.
- **Order.** `ice.c` first lists one candidate per address family the side has: the server-reflexive one if there is one (the router's mapping before the STUN server's), otherwise the best global host one. Then come the others by priority, highest first. A sender that must shrink the offer therefore drops candidates from the end ([05-protocol](05-protocol.md#signaling-messages)).

#### Driving str0m

- Each received datagram is passed to str0m with the receiving socket's address as its destination.
- Then str0m's output is drained (transmits sent, events handled) until it returns a timeout, before the next datagram or timer is handled. Several inputs without draining in between overflow str0m's DTLS receive queue.
- A transmit goes out of the socket whose address is its source.
- Time comes from the monotonic clock.

#### Timers

str0m has no "failed" ICE state, so `denrei-rtc` enforces the deadlines itself:

| Timer | Value |
| --- | --- |
| `open_by` | See [Deadlines](#deadlines) |
| STUN keepalive | Every 10 s while the device waits for the answer |
| Lost path | 10 s for a lost path to come back after the channel opened, else `disconnected` |
| Unfinished frame | 10 s, else `protocol` |

The deadlines hold at the time of processing.
- Before each step of an attempt (a datagram, a command, a timer) and before each str0m event, `denrei-rtc` checks them against the current time. A datagram read after `open_by` can't open the channel, and a path that comes back after the 10 s can't clear the limit.
- For the events that would open the channel, clear the limit or finish a frame (the channel opening, ICE connected, a data channel message), and for a gatherer answer before its mapping is applied, the clock is read again at that point, not taken from the start of the step. What remains is the few microseconds between that check and the action.

The channel's handshake deadline, keepalive and silence limit run on top, as on the local path ([Limits](#limits)).

#### Sending

`denrei-rtc` splits each frame into messages and reassembles received ones ([Messages](#messages)). Both directions are bounded.

- **Send queue.** It holds at most 256 frames that SCTP hasn't taken yet, as many as the daemon's queue on a local connection.
- **Cap and threshold.** SCTP's buffered amount is capped at 512 KiB (`RtcConfig::set_sctp_max_buffered_amount`), and the data channel's buffered-amount-low threshold is set to 256 KiB.
  - They are set together, with this invariant: the cap minus the threshold is at least 65,537 bytes, one maximum message with a byte to spare.
  - Then SCTP refuses a message only while the buffered amount is above the threshold, so a refusal is always followed by a crossing below it.
  - A unit test checks the invariant on the configured values.
- **Handing frames to SCTP.** A frame is handed to SCTP one message at a time.
  - When SCTP refuses a message, the frame keeps its offset.
  - When str0m reports that the buffered amount fell below the threshold, `denrei-rtc` retries the pending messages from that offset, with room for a maximum-size message.
  - `written(n)` advances only when a frame's last message is accepted.
- **Received frames** are bounded per attempt by what the caller hasn't consumed yet: every frame delivered (`frame`) and not yet acknowledged with `consumed`, at most 256 frames or 4 MiB.
  - A peer that goes past either closes the attempt with `flooding`.
  - The daemon's tokio wrapper and DenreiKit's Swift wrapper call `consumed` once the frame is in the channel layer's own bounded queue, so the bound holds across the handoff.
  - The channel's acknowledgements keep a well-behaved peer far below it.

#### Known failures

These are outcomes the app reports, not errors in `denrei-rtc`:

| Situation | What happens | What the app says |
| --- | --- | --- |
| Both sides behind NATs with endpoint-dependent mapping ("symmetric") | STUN succeeds, but no pair answers: `not_connected` | This network can't connect directly |
| An IPv6-only path on one side and an IPv4-only peer | No address family in common, since the peer's IPv4 candidates aren't synthesized: `not_connected` with that detail | The same |
| Local Network access denied for Denrei for Mac | The daemon's sends fail, so it gets no STUN reply or router mapping; without a global address of its own, it answers with no candidate. Checks from the device may still come through and open the channel, through NATs that let them | When none opens, "this network can't connect directly". The Mac's menu and `denrei status` say that the Mac found no address ([The host's connection](#the-hosts-connection)) |
| Local Network access denied on the iPhone | Checks to addresses on the iPhone's own network fail, and the other pairs carry on | When none opens, usually the same. It says instead that Local Network access is off only when the local search reports the denial and the internet attempt ends without a more specific failure (no answer, or closed) |

#### C ABI

The iOS app reaches `denrei-rtc` through a C ABI with the API above:

| Function | Notes |
| --- | --- |
| `denrei_rtc_new(config, config_len, callback, context)` | Returns an instance id, or 0 when the configuration is malformed, the callback is null or the thread can't start |
| `denrei_rtc_begin` | Writes the attempt's id to `out_attempt` synchronously, before any event for it |
| `denrei_rtc_apply_remote`, `denrei_rtc_send`, `denrei_rtc_consumed`, `denrei_rtc_close` | As in [API](#api) |
| `denrei_rtc_set_interfaces` | Takes the names as a JSON array |
| `denrei_rtc_free` | Ends the instance ([Instance lifetime](#c-abi)) |

**Configuration.** `config` is JSON; an empty buffer means `{}`, and an unknown key makes `denrei_rtc_new` fail.

| Key | Meaning | Default |
| --- | --- | --- |
| `stun` | STUN servers, as `stun:host[:port]` (port 3478 by default) | `["stun:stun.cloudflare.com:3478"]` |
| `interfaces` | The interfaces to use, in order ([Interfaces](#interfaces)) | None: every usable interface |
| `port_mapping` | Whether to ask for a [port mapping](#port-mapping) | `false` |

A build with the test-only `e2e-unsignaled-classes` feature also takes `e2e_allow_unsignaled_classes`, which lets end-to-end tests run on loopback. Release builds refuse it like any unknown key.

- **Time.** Deadlines are relative milliseconds (`uint32_t`), converted to the monotonic clock once, during the call.
- **Handles.** Instances and attempts are `uint64_t` ids, never pointers, and never reused within the process.
- **Buffers.** Every input buffer (`config`, `ice`, frames, interface names) is copied before the call returns. An event passed to the callback has the instance, the attempt, the kind, a reason code, a value (the count of `written`), and bytes that are valid only during the call.
- **Results.** Calls return `DENREI_RTC_OK` (0) or one of:

  | Code | Value | Meaning |
  | --- | --- | --- |
  | `DENREI_RTC_CLOSED` | -1 | The instance is closing or freed, or the attempt is closed or unknown |
  | `DENREI_RTC_BUSY` | -2 | The command queue is full; nothing changed |
  | `DENREI_RTC_INVALID` | -3 | An argument breaks a limit: a malformed `ice`, a frame above 512 KiB, a null pointer, an unknown role |
  | `DENREI_RTC_REFUSED` | -4 | The call doesn't fit the attempt's state: a second `apply_remote`, `send` before open |
  | `DENREI_RTC_POISONED` | -5 | A panic stopped the instance |

- **Header.** `daemon/crates/denrei-rtc/include/denrei_rtc.h` declares the ABI, and a test checks it against the Rust definitions.

**Instance lifetime.** A process-wide table, `Mutex<HashMap<u64, Arc<Shared>>>`, maps instance ids to their shared state: the command queue with its `closing` flag, the wake-up handle, the poisoned flag and each attempt's flags. The worker thread owns the attempts themselves.
- Every ABI call looks the id up and clones the `Arc` under the table lock, then releases the lock. An id that isn't in the table gets `DENREI_RTC_CLOSED`.
- `denrei_rtc_free` sets `closing` and wakes the worker, then removes the entry from the table, both under the table lock, and returns at once. A call that still holds the `Arc` is refused from the same moment as one that no longer finds the entry: there is one cutoff.
- A call that races `denrei_rtc_free` is either admitted before the cutoff, and runs as usual, or returns `DENREI_RTC_CLOSED`, whether it holds the `Arc` or finds no entry. A call whose arguments are invalid may return `DENREI_RTC_INVALID` instead, since some calls check their arguments first.
- No pointer argument of a call is dereferenced after that call returns, so there is nothing to use after free. The callback's `context` is the exception: it is passed to the callback until `released`, and the caller keeps it valid until then.
- The memory goes when the worker and the last running call drop their `Arc`s.
- The worker sees `closing`, closes every attempt (`local`), stops, and delivers `released`, once. `released` is the last event of the instance, and the callback context is retained until then.
- A call on an attempt id that is closed, or unknown to the instance, also returns `DENREI_RTC_CLOSED`.
- `denrei_rtc_free` is meant to be called from outside the callback. Called from it, it still returns at once, and the worker stops after the callback returns.

**Swift side.** DenreiKit's wrapper owns the instance and serializes teardown on its own queue, though safety doesn't depend on it. It calls `denrei_rtc_consumed` as described in [Sending](#sending), and releases its context only on `released`. When `begin` fails, it replaces the instance once and tries again.

**Panics.** They are caught at every ABI entry and in the worker loop. A panic in the worker, for example while applying an `ice` after `denrei_rtc_apply_remote` returned, closes every attempt with `internal` and poisons the instance: later calls return an error, and only `denrei_rtc_free` still acts. Nothing unwinds into Swift. The daemon and the app use a new instance for later attempts.

## Through a hub

A hub is a Mac that relays a channel to another Mac on its own network, for a device that can reach the hub over the internet path but can't reach the other Mac ([ADR-0018](../adr/0018-reaching-a-mac-through-another-mac.md)). The case it serves is a Mac set to the local network only ([08-setup-and-operations](08-setup-and-operations.md#connecting)), with a Mac of the same owner beside it that runs the internet path.

```
device ── internet path (data channel) ──▶ hub ── local path (TCP) ──▶ target
   └──────────── channel handshake and records, end to end ────────────┘
```

- **Off by default.** Denrei for Mac turns the role on from its menu (**Settings > Hub for Macs on This Network**, shown only while the internet path runs or the role is on), and starts its daemon with `--hub`, or `--no-hub` while it is off, so the menu decides over the configuration; a daemon on its own takes `transport.hub = true`. Offers reach a hub only through its relay connection: without one, it relays no new channel, and the channels it relays go on. The hub's `welcome` says the role is on (`host.hub`, [05-protocol](05-protocol.md#hello)).
- **The offer.** The device sends the hub an `rtc.offer` with `forward`, an address of the target on the hub's network (below), under the hub's grant and sealed to the hub, as any of its offers ([05-protocol](05-protocol.md#signaling-messages)). The hub takes it as an attempt of its own: it counts toward the limits on attempts and offers ([Signaling](#signaling)), and its answer goes back the same way.
- **What the hub forwards to.** Only an address that is local by the listener's rule ([Discovery](#discovery)), and only through a prefix of one of the hub's own interfaces: loopback and link-local addresses, an address with a zone, and the hub's own addresses, are refused. The port is any but 0. An offer to any other address gets no reply. Each TCP connection to the address checks it again against the interfaces as they are then, and is bound to the interface whose prefix (the longest, if several do) takes it in, and sent to the address directly, without routing: no route, a VPN's or a gateway's, carries it elsewhere.
- **Checking the target first.** While it gathers, the hub opens a TCP connection to the address, within 2 s, and closes it at once. If it can't, it rejects the offer with `unreachable` and closes the attempt. The device then reports that the Mac isn't reachable through the hub. The answer goes out only after the check passed: a repeat of the offer meanwhile gets none.
- **Relaying.** When the data channel opens, the hub connects to the address again, within 2 s, and relays frames both ways unchanged: each frame reassembled from the data channel ([Messages](#messages)) goes out on TCP with its length prefix ([Framing](#framing)), and each frame from TCP goes out on the data channel. Frames are at most 512 KiB either way. The hub never reads them: the device and the target run the channel handshake and the records end to end, the device pinning the target's host key ([06-security](06-security.md#channel-handshake)). The target sees a local connection from the hub, and applies its own limits to it, the 5 s handshake limit among them.
- **Flow.** Once 128 frames wait for SCTP, the hub stops reading from TCP, past the few frames it already holds, and reports a frame from the data channel consumed once TCP has taken it, so each side's pace holds the other back.
- **Ending.** The relayed channel ends when either side ends: the attempt closing closes the TCP connection at once, and TCP closing closes the attempt. It also ends when either side has sent nothing for 45 s, the [silence](#limits) limit, which each side's keepalives keep from coming. A channel resumed later goes through the hub again, or on a path of its own.
- **Status.** The hub's log names a relayed attempt by its device and the target's address. `denrei status` counts it among the attempts open.

The device learns which Mac can serve as a hub for which ([07-ios-app](07-ios-app.md#hosts)):

- A Mac whose latest `welcome` says `host.hub` is a hub.
- A Mac's addresses, for this, are its own addresses from its latest `welcome` (`host.addrs`), or, when it sends none, the device's last known address of it. The address of a Bonjour connection is often the Mac's IPv6 link-local address, which is of no use to a hub; `host.addrs` never has one.
- A local-only Mac (`host.internet` false) is linked to a hub when an address of the one and an address of the other fall in the same prefix: the same /24 for IPv4, the same /64 for IPv6. The offer's `forward` is the first such address of the target. The link follows the addresses: it is made and lost as they change. With more than one hub in the prefix, the device takes the first in its list of Macs. The user can turn the link off for each Mac.
- The internet path to a linked Mac goes through its hub ([Choosing a path](#choosing-a-path)). The device needs the hub's grant and enrollment, as for any offer to the hub.
- A `revoked` or `unpaired` answer from the hub means the hub removed the device. The device says so for the target without forgetting the target, which hasn't removed it.

## Choosing a path

The device picks a path each time it connects. It prefers the local path but never waits long for it, and it lets the two paths race once both are under way.

When the app comes to the foreground or needs to reconnect:

1. It browses for the host's tags. If a service with one of them is found within 1 s, it connects locally.
2. Otherwise, or as soon as a local candidate fails, it starts an internet attempt, and keeps browsing. When the latest network report (`NWPathMonitor`) lists only cellular interfaces, no Mac can be on that network, and the internet attempt starts at once instead of after 1 s, alongside the browsing. A local candidate found before that start still holds it back until it fails, as in any other case. The report can be a moment late (the first try after coming to the foreground uses the one from before), so this only moves when the internet attempt starts; both paths stay eligible either way. The internet path is used only when the device holds a usable grant from the host ([Relay](#relay)) and its own enrollment with the host ([05-protocol](05-protocol.md#sealed-one-shot-messages)), and never directly to a host whose latest `welcome` said it uses the local network only (`host.internet`, [05-protocol](05-protocol.md#hello)): for such a host linked to a hub, the internet attempt goes through the hub instead ([Through a hub](#through-a-hub)). If the host appears locally meanwhile, the device also connects locally. Both paths stay eligible until one finishes its handshake: a local candidate appearing doesn't cancel the internet attempt, and neither does a data channel opening.
3. The first channel to finish its handshake is used, and the other path's attempts are closed. During pairing, the device waits for the daemon's first message on that channel (`pair.host`) before it closes the other path ([Signaling](#signaling)).

A network change or a broken connection starts over at step 1, resuming the channel on whichever path connects first ([Connection lifecycle](#connection-lifecycle-device)).

The daemon accepts channels from both paths at any time. A device may have several channels at once, such as one on each path while they race.

## Connection lifecycle (device)

This section describes how the app keeps a channel across backgrounding, network changes and outages.

```
app foreground ─▶ choose a path ─▶ resume the channel ─────────────────▶ live
                                  └▶ (or) handshake ─▶ hello ─▶ welcome ─▶ live
                                                                         │
app background ─▶ send the outbox (≤ 5 s, beginBackgroundTask) ─▶ let the transport go, keep the channel
```

- **Which hosts.** In the foreground the app connects only to the hosts it needs ([07-ios-app](07-ios-app.md#lifecycle)). These are the only paired host, one just paired, the one whose screens are open, and those the user opened or connected to, until they close the connection. So is a host the user sent something that waits for a channel, such as an outbox command younger than 10 minutes. Every connection goes when the app goes to the background (below), and those still needed connect again when it comes back. It tries again after a failure only while it still needs the host; a kept channel stays to be resumed by the next connection.
- **Background.** When the app leaves the foreground, each channel it closes sends the outbox and reads its results, within 5 s, under a background task. Then it lets its transport go and keeps the channel to be resumed when the app comes back ([ADR-0019](../adr/0019-letting-connections-go-in-the-background.md)).
- **Channel resumption.** Within 10 minutes of losing its transport, a channel moves to a new one without a handshake. The app sends `r1` in place of `m1` on the new connection or data channel, and both sides send again what the other hasn't acknowledged ([06-security](06-security.md#channel-resumption)). Nothing is lost and no `hello` is needed. The daemon enforces the 10 minutes.
- **Moving to the local path.** While the app uses the internet path, it browses for the host every 30 s. When the host appears, the app connects locally and resumes the channel there, then lets the internet attempt close. The daemon lets the old transport go before it sends `r4`, and writes nothing more on it.
- **Losing the local network.** A network change lets the transport go, and the next connection resumes the channel on whichever path connects first.
- **Fast resume.** When the channel can't be resumed (the host refused, or the app lost it), the app makes a new one. It keeps its last sequence numbers per session. After the handshake it sends `hello` with them, and the daemon replies with the missing events, then streams live ([05-protocol](05-protocol.md#hello)).
- **Device outbox.** The outbox holds commands made while the app can't send them: instructions shared from other apps. The app's own composer is disabled while the host isn't connected.
  - It is a file in the App Group container, shared with the extensions, of at most 200 entries and 2 MiB.
  - Each command has a `command_id` and a creation time. Commands are sent in order after reconnecting.
  - A command sent on a channel that ended before its result came stays in the outbox as "Sent, not confirmed yet" until a channel shows its result.
  - A command older than 10 minutes is no longer sent on its own, since the daemon would refuse it as `stale`. The app shows it as "Not sent", and lets the user discard it or, within 6 days of the user's action, send it again with a new creation time. A command the daemon already ran returns its result instead of running again ([05-protocol](05-protocol.md#results)).
- **Host unreachable.** The app shows the host's state and the reason of the last attempt ("Not connected", "Connecting…", "Not connected: …"). Sending from the app is disabled; instructions shared from other apps still go to the outbox.
- **Backoff.** Retries use exponential backoff with jitter (75 % to 125 %).
  - 0.5 s to 30 s for tries on the local path.
  - 5 s to 60 s after a try that sent an internet offer, because each costs the Mac a gathering.
  - A connection that worked resets the backoff, and a gateway's `Retry-After` lengthens it.
  - In the foreground, a network change (`NWPathMonitor`) triggers an immediate retry.

## Relay

The relay carries short sealed messages between a host and the senders it granted, through the gateway ([ADR-0017](../adr/0017-signaling-through-a-relay.md)). Devices use it to send their offers for the internet path, their pairing offers and their unpairing, and get the Mac's reply in the answer to the same request. The daemon also takes a sealed command (`cmd`) this way, and replies with its `result`. It forwards each message at once and keeps none. It never carries a channel.

The gateway is a Cloudflare Worker ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)). It has one Durable Object per host (`HostRoom`, named by the host signing key), which holds the host daemon's WebSocket and, in memory, the request ids it has seen and its counters.

```
device                    gateway (HostRoom of the host)              daemon
  │                              │ ◀── GET /v1/host?key=… (WebSocket) ──│
  │                              │ ── challenge {nonce} ──────────────▶ │
  │                              │ ◀── auth {sig} ───────────────────── │  proved: ready
  │ POST /v1/relay {grant, request} ─▶ checks; forwards ──── message ──▶ │
  │ ◀── 200 {reply} ──────────── │ ◀──────────────────────── reply ──── │
```

- The official builds use the project's gateway, whose URL is built into the apps. The project runs one for release builds and one for development builds. Self-built apps use their own deployment of `gateway/` ([Configuration](#configuration)).
- A daemon configured for the local network only (`transport.internet = false`, [08-setup-and-operations](08-setup-and-operations.md#connecting)) has no relay connection and never calls the gateway. Its `welcome` tells the devices (`host.internet`), and they don't use the relay for it ([05-protocol](05-protocol.md#hello)). A daemon without a gateway URL has no relay connection either, and gives no grants, so its devices don't use the relay for it.

### The host's connection

The daemon keeps one WebSocket open to its host's object, for as long as it runs, at `GET /v1/host?key=<host signing key>`. The Worker checks only that `key` is a P-256 public key (else `400`) and that the request is a WebSocket upgrade (else `426`).

- **Proof.** The object sends `{"t": "challenge", "nonce": "<32 random bytes>"}`. The daemon answers `{"t": "auth", "sig": Sign(host, "denrei-relay-host/1" || lp(origin) || nonce)}`, with `origin` the gateway's host name, with its port when that isn't the default (`gateway.example`, `127.0.0.1:8787`), and `lp` as in [Canonical forms](#canonical-forms).
  - A proof that doesn't check out, or comes more than 10 s after the connection opened, closes the connection (code 4003). A connection still unproved after 10 s is closed when it next sends or when a request reaches the object.
  - At most 4 connections wait for their proof at once; a newer one closes the oldest (4008). Anyone can open a connection for any key, but only the key's holder can prove it.
  - A message that isn't a JSON object of at most 16,384 characters closes the connection (4000).
- **Replaced connections.** A proved connection gets `{"t": "ready"}`. It replaces any other proved connection of the host, which closes with code 4001. A daemon closed with 4001 doesn't connect again for 5 minutes, so two daemons with one host key don't replace each other back and forth at once.
- **Liveness.** The daemon sends the text `ping` every 30 s, and the gateway answers `pong` without waking the object, which stays hibernated. A host whose last ping (or proof) is more than 75 s old counts as offline.
- **Reconnecting.** The daemon connects again when the connection ends, when a `pong` doesn't come within 10 s, and when a write to the gateway doesn't finish within 10 s. It waits 1 s, doubling up to 60 s, plus up to a quarter more at random, so that hosts don't all come back at once; a connection that proved the key starts the wait over. Connecting, and each step of the proof, take at most 15 s.
- **Status.** `denrei status` shows the relay's state: off (no gateway, or the local network only), connecting (with the reason the last try ended), or connected since a time. The Mac app's menu says, in its first line, whether the internet path is ready, connecting, reconnecting or off. While the relay is connected and the latest answer the daemon gathered has no candidate (no STUN reply, no router mapping and no global address of its own), `denrei status` and `denrei doctor` say so, and the menu says that this Mac found no address for devices, and offers **Turn On Denrei in Privacy & Security > Local Network…**, which opens Privacy & Security (System Settings has no link to the Local Network pane itself). On a Mac, Local Network access is the usual cause: until Denrei for Mac may use the local network, the daemon's UDP sends fail. The answer still goes, since the device's own checks may come through. The next answer with a candidate clears it.

### Grants

A grant is the host's permission for one sender key to send to it through the relay:

```json
{"v": 1, "host": "<host signing key>", "sender": "<sender's signing key>", "purpose": "peer", "expires": 1797908400}
```

It travels as a signed object, `Sign(host, "denrei-relay-grant/1" || body)` ([Canonical forms](#canonical-forms)). Keys are base64url of the 65-byte SEC1 point.

| Grant | `sender` | `purpose` | Lifetime | Given in |
| --- | --- | --- | --- | --- |
| A paired device's | The device signing key | `peer` | 90 days from issue | `paired`, and again in every `welcome` (`host.grant`, [05-protocol](05-protocol.md#hello)) |
| A pairing link's | The pairing relay key, derived from the ticket `T` ([06-security](06-security.md#pairing)) | `pair` | Until the ticket expires | The pairing link (`g`) |

- The daemon issues grants only while it runs its relay connection, and pairing links carry one only while pairing over the internet is on.
- A device keeps a grant only if it is signed by the host's pinned key, names the device's own key and `peer`, hasn't expired, and lasts longer than the one it holds. Every connection renews it, so a device that connects at least once in 90 days keeps it.
- The device uses no grant while the host's latest `welcome` said it uses the local network only.
- The gateway can't tell which grants are live: a grant stays valid until it expires. A revoked device's grant still gets its requests forwarded. The daemon acknowledges a new `unpaired` of that device with `unpaired.ack`, answers nothing to a repeated one, and answers anything else with `unpaired` ([06-security](06-security.md#unpairing)).

### Requests

A sender sends `POST /v1/relay` with a JSON body of at most 12 KiB:

```json
{
  "grant": {"body": "...", "sig": "..."},
  "request": {"body": "<base64url of the JSON text>", "sig": "<Sign(sender, \"denrei-relay-request/1\" || body)>"}
}
```

The request's body:

| Field | Value |
| --- | --- |
| `v` | 1 |
| `id` | 16 random bytes, base64url. A request is taken once |
| `t` | Unix time, seconds |
| `grant` | The `sig` of the grant it is sent under |
| `message` | The message, base64url, at most 6 KiB of text. From a device, `b64url(device_id (16 bytes) || sealed message)`, the message sealed to the host ([05-protocol](05-protocol.md#sealed-one-shot-messages)) |

**The Worker's checks.** Before the host's object learns of the request, the Worker checks, in order:

1. the client address limit (below), before the body is read;
2. the body's size and form;
3. the grant's signature, by the key the grant names as `host`, and that it hasn't expired;
4. the request's signature, by the grant's `sender`, before the request's body is read;
5. that the request names this grant, and that its `t` is within 60 s of the gateway's clock.

**The object's checks.** The host's object then, in order:

1. refuses an `id` it has seen (`409`). It keeps ids for 130 s, past the end of the window in which `t` is fresh, and at most 2,048;
2. refuses when 2,048 ids are kept or 16 requests wait for a reply (`429`, retry after 5 s);
3. refuses when the sender has 4 requests waiting (`429`, retry after 1 s), so one sender can't take every place;
4. refuses when the sender has made 30 requests in the current minute (`429`, retry after 60 s);
5. answers `503` when the host has no current connection: none proved, or its last ping too old.

Only then does it remember the `id`, send `{"t": "message", "id", "purpose", "sender", "message"}` on the host's connection, and wait up to 10 s for `{"t": "reply", "id", "message": "<sealed>" | null}` on that same connection. A reply on another connection, or for an id nobody waits for, is ignored.

**Answers.**

| Status | Body | Meaning |
| --- | --- | --- |
| 200 | `{"reply": "<base64url>"}` or `{"reply": null}` | The host took the message, and replied with a sealed message or with none |
| 503 | `{"error": "offline"}` | The host isn't connected. Nothing was forwarded (also when the send to the host's socket failed at once) |
| 504 | `{"error": "no reply"}` | The message was forwarded, and no reply came within 10 s, or the connection closed or was replaced while the request waited. The message may have reached the host |
| 409 | `{"error": "replayed"}` | The request's `id` was seen |
| 429 | `{"error": "rate limited", "retry_after": s}` | A limit is reached; the `Retry-After` header says the same. The client address limit answers `{"error": "rate limited"}` with `Retry-After: 60` |
| 400 | `{"error": <reason>}` | Malformed: not JSON, a field missing or of the wrong form, a key that isn't a P-256 point, a `message` over 6 KiB |
| 403 | `{"error": <reason>}` | A signature that doesn't check out, an expired grant, a request for another grant, or a `t` that isn't fresh |
| 413 | `{"error": <reason>}` | The body is over 12 KiB |
| 500 | `{"error": "misconfigured"}` | The deployment's `LIMIT_KEY` is missing or too short |

Other paths answer `404`, and other methods `405`. `GET` and `HEAD /v1/healthz` answer `ok`.

**The host's side.** The daemon handles each message in a task of its own, at most 16 at once; one beyond that gets an empty reply at once. A message not handled within 8 s of its arrival gets an empty reply, and its work goes on: a command runs to its end, and an attempt keeps its answer for a repeat. A reply still queued 10 s after its message arrived goes unsent, since the gateway no longer waits for it, and the write of one is bounded by the time left, plus 1 s. A reply is at most 8 KiB of text. Under a `peer` grant, the daemon takes only messages from the paired device whose signing key is the grant's `sender`; what it takes and replies is in [05-protocol](05-protocol.md#sealed-one-shot-messages). Under a `pair` grant, it takes only a `pair.offer` for the open ticket, while pairing over the internet is on, from a sender that is that ticket's pairing relay key ([Signaling](#signaling)).

**Client address limit.** Every `POST` to `/v1/relay` or `/v1/notify` counts against its client address before the gateway reads the body or checks any signature.
- **Limit.** The rate-limit binding `CLIENT_IP_LIMITER` allows 600 a minute, per address for IPv4 and per /64 for IPv6 (an IPv4 address written as IPv6 counts as the same 128 bits). Beyond it the gateway answers `429` with `Retry-After: 60`. Cloudflare's rate-limit binding counts per location, so the limit is approximate.
- **Counter names.** The counters are named by `hex(HMAC-SHA-256(LIMIT_KEY, "denrei-limit-ip/1" || lp(address or /64)))`, so they hold no addresses.
- **Why.** A request costs the gateway two P-256 verifications, so one address can't make it verify signatures at will. The limit leaves wide headroom for a household behind one address; the per-sender limits of the host's object stop a single sender long before it.

**State.** The object stores nothing. The host's socket survives hibernation with its attachment (its claimed key, its challenge, its state); the seen ids, the waiting requests and the counters live in memory, and start again when the object is evicted.

### Canonical forms

These are the exact bytes that are signed or MACed.

- **Signed objects.** Grants, relay requests, notification addresses and notification requests travel as `{"body": B, "sig": S}`. `B` is the base64url text (no padding) of a UTF-8 JSON object, and `S` the base64url signature over a context string and the ASCII bytes of `B`: `S = Sign(key, ctx || B)`. Receivers read the fields from the decoded `B`, not from a re-encoding, so no canonical JSON is needed.
  - A receiver verifies before it decodes `B`, except where the key that verifies it is inside: a grant names its `host`, a notification address its `device`. There it decodes `B` first, bounded by the size of the request.
  - Signatures are P-256 ECDSA with SHA-256, 64 bytes `r || s` ([06-security](06-security.md#keys)).
- **Keys in bodies.** Public keys are base64url of the 65-byte SEC1 uncompressed point. Times are Unix seconds. Absent optional fields are left out, not `null`.
- **`lp(x)`.** The UTF-8 bytes of `x` after their length, as 2 bytes big-endian.

| Object | Signer | Bytes signed |
| --- | --- | --- |
| Grant | The host | `"denrei-relay-grant/1" \|\| B` |
| Relay request | The grant's `sender` | `"denrei-relay-request/1" \|\| B` |
| Host proof | The host | `"denrei-relay-host/1" \|\| lp(origin) \|\| nonce` (32 bytes) |
| Notification address | The device | `"denrei-notify-address/1" \|\| B` |
| Notification request | The host the address names | `"denrei-notify-request/1" \|\| B` |
| Client address counter | `LIMIT_KEY` (HMAC-SHA-256) | `"denrei-limit-ip/1" \|\| lp(address or /64)` |

**Clock differences.** The gateway allows a sender's clock to be up to 60 s off its own: a request's `t` is fresh while it is at most 60 s ahead of or behind the gateway's clock. A grant's `expires` is compared with the gateway's clock as it is.

### Configuration

A deployment is configured in `gateway/cloudflare.config.ts` and `gateway/modes.ts` ([gateway/README.md](../../gateway/README.md)):

| Kind | Name | Value |
| --- | --- | --- |
| Secret | `LIMIT_KEY` | At least 32 random bytes, base64url: the key of the client address, host and token counters |
| Secret | `NOTIFY_KEY` | The notification key: a P-256 private key, 32 bytes, base64url. The apps have its public key built in. Without it, or without the APNs secrets, `/v1/notify` answers `500` and the relay works as ever |
| Secret | `APNS_KEY`, `APNS_KEY_ID`, `APNS_TEAM_ID` | The APNs signing key (PKCS#8 PEM), its id and the team's |
| Secret | `NOTIFY_APPS` | The bundle identifiers of the deployment's apps, separated by commas. Not secret in itself: it is given with the secrets so that the repository names no deployment's apps |
| Rate limit | `NOTIFY_LIMITER` | 60 notifications a minute, counted for each host and for each token |
| Rate limit | `CLIENT_IP_LIMITER` | 600 requests a minute per client address, `/v1/relay` and `/v1/notify` together |
| Durable Object | `HostRoom` | One per host: its relay connection. Stores nothing |

- **Modes.** `sandbox` serves development builds and `production` release builds. `test` (the tests) and `development` (`cf dev`) get a local Worker. Any other mode is refused, so a typo can't pick a deployment.
- **Logs.** The gateway logs one line per relay request, per notification and per host connection request: its path and status, and the reason when the Worker itself refuses it (the host object's answers, such as `409`, `429`, `503` and `504`, log only their status) or APNs doesn't take it. Health checks and other paths aren't logged, nor are keys, grants, addresses, tokens or messages. Only `sandbox` keeps them, in Workers Logs; `production` keeps no request logs and no traces ([08-setup-and-operations](08-setup-and-operations.md#privacy)).
- **Gateway URL.** The daemon takes the gateway from `relay.gateway` in its config ([08-setup-and-operations](08-setup-and-operations.md#configuration)) or from the Mac app, which gives only an `https` URL to a public host name.

### What the gateway checks, and what it can do

This section states what the gateway's checks guarantee and what a compromised gateway could still do.

- **What a request needs.** A request needs a grant the host signed for the sender's key, and the sender's signature. Knowing a host key isn't enough to reach the host, and a leaked grant is useless without the sender's key.
- **What it sees.** The gateway sees when a host is connected and from which address, and when each sender sends to it, how much, and from which address. It can't read the messages or the replies: they are sealed end to end ([06-security](06-security.md#sealed-messages)).
- **A compromised gateway.** Whoever controls the gateway can drop, delay or replay messages and replies, and forward messages without the checks above.
  - **What it can't.** It can't read sealed messages or forge them: they are signed inside by the sender's identity key, and both ends act only on verified content. It can't prove a host key on the host's behalf, so it can't impersonate a Mac to a device: a reply is opened with the Mac's pinned key.
  - **Replays.** Receivers reject replays by the `id` inside sealed messages, the `attempt` id and `command_id`, and by time windows ([06-security](06-security.md#sealed-messages)).
- **Replayed requests.** Whoever can read a request between a sender and the gateway (which takes access to its TLS connection) can't send it again: the object refuses an `id` it has seen, and a `t` older than 60 s. A gateway whose object was evicted forgets its ids, and the receivers' own checks remain.

## Notifications

A Mac tells a device when work stands still until its user does something, connected or not: the app shows none for the session on its screen ([ADR-0034](../adr/0034-notifications-when-work-waits-for-the-user.md)). It sends one signed request to the gateway, which hands it to the push service (APNs). A Mac set to the local network only sends the request through a hub.

```
Mac ── POST /v1/notify {address, request} ──▶ gateway ──▶ APNs ──▶ device
local-only Mac ── one frame over TCP ──▶ hub ── POST /v1/notify ──▶ gateway …
```

### Notification addresses

An address is a device's permission for one Mac to notify it. The device makes one for each Mac and gives it with [`notify.set`](05-protocol.md#notifyset). It travels as a signed object, `Sign(device, "denrei-notify-address/1" || body)`:

| Field | Value |
| --- | --- |
| `v` | 1 |
| `device` | The device signing key |
| `host` | The host signing key of the one Mac that may use it |
| `enrollment` | The device's enrollment with that Mac |
| `service` | `apns` |
| `app` | The app's bundle identifier |
| `env` | The APNs environment of the token: `development` or `production` |
| `token` | The APNs token, sealed to the gateway's notification key, base64url: HPKE as for [sealed messages](06-security.md#sealed-messages), `info = "denrei-notify-token/1" || lp(device)` |
| `hubs` | The hubs that may pass a request on, at most 4: each `{"host": <the hub's host signing key>, "enrollment": <the device's enrollment there>}`. Absent when there are none |
| `expires` | Unix time in seconds, 30 days from when it was made. A reader takes at most a day more |

- Only the gateway can open the token. Its `info` names the device's key, so it opens only in an address signed by that device: a token taken over into another address is of no use.
- The device makes a new address at every connection. The Mac keeps the latest one, and drops it when the device is revoked or paired again, turns notifications off, or when the gateway says that the token is gone. An answer about an address that a newer one has replaced meanwhile drops nothing.

### Notification requests

The Mac sends `POST /v1/notify` over HTTPS, checked against the root certificates the Mac trusts, on a connection of its own, through no proxy and following no redirect, with a JSON body of at most 12 KiB, `{"address": <signed>, "request": <signed>}`. The request is `Sign(host, "denrei-notify-request/1" || body)`:

| Field | Value |
| --- | --- |
| `v` | 1 |
| `id` | 16 random bytes, base64url. A further try is a request of its own |
| `t` | Unix time, seconds |
| `address` | SHA-256 of the address's `body` text, base64url |
| `replaces` | 16 bytes, base64url: a later notification with the same value takes the place of this one on the device. The Mac derives it with a secret of its own, so it tells the gateway nothing about the session |
| `message` | What the notification says, sealed to the device ([below](#what-a-notification-says)), base64url, at most 3 KiB of text |

**Checks.** The gateway checks, in order, and keeps nothing. So it takes a request again within its 5 minutes. Only the Mac and its hub, a Mac of the same user's, ever hold one:

1. the client address limit it shares with the relay ([Requests](#requests)), before the body is read;
2. the body's size and form;
3. the address's signature, by the `device` it names, and that it hasn't expired and doesn't last too long;
4. the request's signature, by the `host` the address names, that it names this address, and that its `t` is at most 5 minutes behind and 60 s ahead of the gateway's clock;
5. that `app` is one of the deployment's apps;
6. at most 60 requests a minute from the host;
7. that the token opens, and at most 60 requests a minute to it.

**What it sends.** The gateway builds the payload itself: a fixed text (the app's "Something needs you in Denrei"), the default sound, `mutable-content`, the host's id and the `message`. APNs keeps it for a day for a device that is off, and only the latest one of the same `replaces`.

| Status | Body | Meaning |
| --- | --- | --- |
| 200 | `{"sent": true}` | APNs took it |
| 410 | `{"error": "gone"}` | The token is no longer good, or not for this app. The Mac drops the address |
| 503 | `{"error": "push service", "retry_after": s}` | APNs doesn't answer, or asks to wait |
| 429 | `{"error": "rate limited"}` | A limit is reached |
| 400, 403, 413 | `{"error": <reason>}` | As for the [relay](#requests) |
| 500 | `{"error": "misconfigured"}` | A secret of the deployment is missing, or APNs refuses the deployment's key |

### What a notification says

The content is JSON, sealed to the device's notification key and signed inside by the host, as a [sealed message](06-security.md#sealed-messages) with `info = "denrei-notify/1" || host_id || device_id`:

```json
{"event": "<16 random bytes, base64url>", "t": 1765700000, "enrollment": 1765600000000, "s": "claude:6f1e…", "reason": "approval", "title": "Fix the login tests"}
```

`event` names what happened and `t` when (Unix time, seconds). Both are the same in every try, since the answer to an earlier try may have been lost after the device got it. `reason` is `approval`, `question`, `failed`, `undelivered` or `done` ([03-session-lifecycle](03-session-lifecycle.md#notifications)). `title` is the session's title, cut to 512 bytes; it is left out when there is none. The app writes the text for the reason, in its own language. An app shows the fixed text for a `reason` it doesn't know.

### Through a hub to the gateway

A Mac set to the local network only hands its request to a [hub](#through-a-hub) that the address names.

- **Where the hub is.** The device gives the Mac each hub's id, box key and addresses with `notify.set`. The Mac connects only to an address that is private, and lies in a prefix of one of its own interfaces, through that interface, as a hub checks what it forwards to. It tries at most 4 addresses for a notification.
- **The request.** The Mac sends one frame ([Framing](#framing)) in the place of `m1`: `0x09 || enc || ciphertext`, HPKE to the hub's box key with `info = "denrei-notify-hub/1" || hub_id` and an empty `aad`. The plaintext is the JSON body it would send to the gateway. A frame is at most 12 KiB.
- **The answer.** The hub answers with one frame, `0x0a || nonce (12) || ciphertext`, and closes the connection: AES-256-GCM under the key that the HPKE context exports for `"denrei-notify-hub-reply/1"` (32 bytes). The nonce is random, since the same frame sent again leads to the same key. The plaintext is `{"outcome": "sent" | "gone" | "later" | "refused", "retry_after"?: s}`; `retry_after` comes with `later` when the gateway asks to wait. Only the hub the request was sealed to can make it.
- **What the hub checks.** It takes the frame only while it has the hub's role and a gateway. It opens the frame, checks both signatures and the times as the gateway does, that the address names this hub, and that its `device` is paired with the hub in the enrollment it names. Then, in one step and before it passes the request on, it looks for the `id` among those it has taken and adds it, and refuses one it has seen, so that someone who recorded a frame on the network can't have it sent again; it keeps them in memory for 7 minutes, at most 1,024, and with that many kept it answers `later`. It also answers `later` to a request whose `t` is at most 60 s after the daemon started, or before that: it may have taken that one before, and the Mac's next try is a new request. What doesn't pass is answered with `refused`; a frame that doesn't open gets no answer.
- **Limits.** The connection counts toward those that haven't finished a handshake ([Limits](#limits)), and the frame has the same 5 s to arrive. A hub passes on at most 4 at once; one more is answered with `later`. It waits at most 10 s for the gateway, and the Mac at most 15 s for the hub.

### Tries

A request that failed in a way that may pass (no network, no hub, `later`, `429`, `503`) is tried again after 5, 15, 45 and 90 s, and then each 90 s, until 5 minutes after the event, and no sooner than the gateway's `retry_after` asks. A hub that doesn't answer or doesn't take the request is followed by the next one in the same try, unless it passes on a `retry_after`. A device's notifications go one at a time. Before each try, and each further hub, the Mac looks whether the notification still holds and the device, in the same pairing, still wants it, and signs a new request. After that it lets the notification go: what needs the user still shows in the app.

## Limits and costs

This section states what the design costs to run and where it stops working.

- Conversations take only direct paths, so their volume costs nothing beyond the owner's own network.
- Each Mac keeps one WebSocket to the gateway. Its pings are answered without waking its object, so an idle Mac costs the gateway a connection and nothing per minute.
- The gateway handles one relay request per internet attempt, more when an offer is sent again (while the Mac gathers, or after a request failed), and one per unpairing try. The count follows how often devices connect over the internet.
- If the gateway is down, internet connections don't work. Local connections do.
- The client address limit stops one client address, not traffic spread over many. Such traffic still gets its signatures checked, up to about 600 requests a minute from each address (per Cloudflare location), which costs the deployment's Worker quota. Without a grant such traffic never reaches a host's object. The answer then is a rate-limiting rule in front of `POST /v1/relay` at Cloudflare's edge.
