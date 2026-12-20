# 04. Transport

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0012](../adr/0012-webrtc-with-str0m.md)

This document defines how frames get between a device and the Mac, and the push gateway that sets up the internet path.

Devices and the daemon exchange **frames**. A frame carries either a channel handshake message or an encrypted record ([05-protocol](05-protocol.md), [06-security](06-security.md)). Frames travel only over direct paths between the device and the Mac:

1. **Local**: a TCP connection on the same network. The device finds the daemon with Bonjour. This covers Personal Hotspot and a shared Wi-Fi.
2. **Internet**: a WebRTC data channel, set up with ICE and STUN. The two sides exchange their connection details as push notifications through the push gateway.

No server carries frames. There is no relay and no TURN. When neither path works, the device can't reach the Mac, and the app says so ([Choosing a path](#choosing-a-path)).

The channel's encryption doesn't depend on the path. Every path carries the same handshake and records.

## Local path

The local path is a TCP connection to the daemon on the same network. It needs no server, and it is the path the app tries first.

### Discovery

Discovery lets a device find the daemon on the local network without the network learning which denrei host it is.

**Listener.**
- The daemon listens on TCP on all interfaces (one dual-stack socket). `[transport] local = false` turns the local path off ([09-setup-and-operations](09-setup-and-operations.md#configuration)).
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

**What a tag hides.** The tag hides only which denrei host this is. The Mac's host name in the service's target record and its IP address are visible on the network, as for any Bonjour service. Anyone on the network can copy a tag and announce it.

**Discovery is a hint.** A device treats a discovered service as a candidate. When the TCP connection or the handshake fails, it tries the next candidate, and the first such failure also starts the internet attempt ([Choosing a path](#choosing-a-path)). Only the handshake authenticates the host.

**Discovery key replacement.** When a device is revoked, the daemon replaces `discovery_key`, with a higher epoch.
- Connected devices get the new key at once (`host`, [05-protocol](05-protocol.md#hello)).
- Other devices get it as a quiet `host.address` push and in their next `welcome`.
- A device keeps the key with the highest epoch it has received, whatever order the messages arrive in ([05-protocol](05-protocol.md#hello)).
- Until a device has the new key, it finds the host at its last known address (below) or over the internet path.

**Last known address.** A device remembers the last address (IP address and port) at which it reached the host over the local path. The internet path has no such address.
- From 2 s after it starts browsing, or from when browsing ends if that comes first, the address goes ahead of tag candidates that haven't been tried yet. A candidate already being tried finishes first.
- If the try fails while Local Network access is denied (as it is while the user hasn't answered the prompt), the device tries it once more when access is granted or browsing ends.
- Only the handshake authenticates the host at this address too.

**Permissions.**
- On iOS, the app declares `_denrei._tcp` in `NSBonjourServices` and a purpose string in `NSLocalNetworkUsageDescription`. It asks for local network access the first time it looks for a host.
- On macOS, the Mac app declares the same keys. The system may ask for the permission when the daemon first announces or accepts connections.
- A refused registration shows in the daemon's log, as a tag that is not announced, retried every minute. `denrei doctor` checks only that the local path listens on a port; the Mac app shows that port ("Local network: on (port N)").

**Networks.** With Personal Hotspot, the Mac joins the iPhone's network, and Bonjour usually works on it as on any Wi-Fi ([Q16](../open-questions.md#q16-bonjour-on-personal-hotspot-and-home-wi-fi)). Some Wi-Fi networks (public ones, many offices) isolate their clients. There the local path fails and the internet path is used.

### Framing

Framing delimits frames on a TCP connection. Each frame is `u32 length (big-endian) || payload`, with a payload of at most 512 KiB.

A connection carries one channel. The first frame from the device is one of:
- the handshake's `m1` ([06-security](06-security.md#channel-handshake));
- `r1`, to resume a channel on this connection ([06-security](06-security.md#channel-resumption)).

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

The internet path connects a device and the Mac on different networks with a WebRTC data channel. The two sides exchange their connection details through the push gateway; frames never pass through a server.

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
- **No trickling.** Each side gathers for at most 2 s, then sends all its candidates in one push. An attempt therefore takes one offer and one answer, plus resends when a push goes unanswered.
- **No SDP.** Both ends are denrei, so the signaling messages carry only what differs between attempts: the ICE username fragment and password, the DTLS certificate fingerprint (SHA-256) and the candidates, in a compact form ([05-protocol](05-protocol.md#signaling-messages)). Each side applies the peer's values directly to its session.
- **No mDNS names.** Candidates carry IP addresses; host candidates are never hidden behind mDNS names.
- **Binding to identities.** The fingerprints are inside the signed, sealed messages, so the data channel is bound to the identities of both sides. The channel handshake runs on top as usual.

#### Candidate classes

These rules limit which addresses a signaling message can make either side send to. A device and a Mac on the same network use the local path. Signaling never carries their private addresses; ICE can still use one as a peer-reflexive address once it has sent an authenticated check (below).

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
- Gathering waits for a mapping that is still being asked for, within its 2 s limit. A mapping that only comes after gathering ended isn't signaled, and a gateway found only after the limit isn't asked.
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

Signaling is the exchange of the two sides' ICE details as sealed pushes, and the rules that tie an attempt to the peer that asked for it.

```
device                         gateway               Mac app ─ daemon
  │ gather candidates (≤ 2 s)
  │ rtc.offer, sealed to the host ──▶ push "sealed" ──▶ hands it to the daemon
  │                                                     the daemon checks it, gathers (≤ 2 s)
  │ ◀── push "sealed" ◀── rtc.answer, sealed to the device
  │ ICE checks, DTLS, data channel "denrei/1" opens
  │ channel handshake (m1, m2, m3) on the data channel ──────────────▶
```

The offer and the answer are sealed messages ([06-security](06-security.md#sealed-messages)), with the contents described in [05-protocol](05-protocol.md#signaling-messages). Each attempt has a random 16-byte `attempt` id and an expiry: 5 minutes ahead for a device attempt, 60 s for a pairing attempt. APNs can hold a push to the Mac app for minutes ([Delivery](#delivery-and-what-the-app-shows)), so a device's offer lasts long enough to be answered when it arrives late. The offer's push lasts at most 480 s, less when the Mac's push address or its binding expires sooner.

#### Offer limits

- The daemon ignores offers that are expired, already seen, or from a device that isn't paired. One from a device revoked at the Mac has the daemon push its `unpaired` again ([05-protocol](05-protocol.md#sealed-one-shot-messages)).
- The daemon answers at most 4 offers per device per minute; offers beyond it are dropped without an answer. A repeated offer doesn't count: it gets the cached answer again at most once every 5 s, so repeats that APNs held and delivers in one batch get one answer. After the gateway refused the answer, a repeat (which may bring a newer address) gets it again at once, and counts against the limit.
- The daemon keeps at most 8 attempts open at once, in both modes, open channels included. An offer beyond that gets `rtc.reject` with `busy`.
- The device keeps at most 8 attempts waiting for an answer. An attempt leaves that count when its answer arrives or it closes.

#### Attempt binding

Each side keys an attempt by the authenticated peer, the mode and the attempt id.
- The peer is the device that signed the offer, or, for a `pair.offer`, the device named by its `sign_key`.
- The mode is `device` or `pairing`.
- The remote `ice` is applied exactly once.

**Repeated offers.**
- A later offer for the same attempt, with a new message `id` and the same `ice`, gets the cached answer again, within the [offer limits](#offer-limits); one that comes before the answer is ready gets none, since the answer is on its way. The cached answer goes out as a new message with a fresh `id` and the original `expires`. The attempt keeps its sockets, credentials and deadline.
- A later offer with a different `ice` is dropped.
- An answer the gateway refuses doesn't end the attempt. The attempt lives until its deadline, so a repeated offer (which may carry a newer `reply`) can still get the answer.

**Answers.** The device applies an `rtc.answer` only if it is signed by the pinned host (during pairing, the host key from the QR code) and names an attempt the device has pending with that host. Other answers are dropped. A `rtc.reject` must also fit the attempt's mode: `busy` for either mode, `revoked` for a device attempt, `pairing_closed` for a pairing attempt.

**The first frame.** On the data channel, `m1` must match the attempt; otherwise the attempt closes.
- In device mode, its `device_id` must be the offer's device, still paired in the enrollment the offer was taken in. A later pairing with the same key doesn't inherit the attempt.
- In pairing mode, the pairing handshake must use the `pair.offer`'s keys.
- A device-mode attempt may carry `r1` instead, to resume a channel of the offer's device in that same enrollment ([06-security](06-security.md#channel-resumption)). A pairing attempt can't.

**Revocation.** Revoking a device closes its open and pending attempts. A pending one (its channel not open yet) gets `rtc.reject` with `revoked`. It goes to the address the attempt's answer reached, or, if no answer was delivered, to the device's address when the offer arrived. The revocation drops the device's addresses, so apart from the `unpaired` pushes that tell it it was removed ([06-security](06-security.md#unpairing)), this is the last push the device gets.

**Finished attempts.** Attempt ids that are done (opened, failed or closed) are kept until their expiry, and messages for them are dropped.

**Retries.** While no answer has come and the attempt's deadline holds, the device sends the same attempt again: the same attempt id, `ice` and `expires`, with a new message `id`.
- The first resend goes out about 15 s after the offer, then after 10 s, doubling each time. The device stops resending when 4 s or less are left.
- Once the attempt has failed or its deadline has passed, a retry is a new attempt.
- For pairing over the internet, any new attempt also needs a new ticket, whether or not the old one is still open ([05-protocol](05-protocol.md#signaling-messages)).

**The winner** is the first channel to finish its handshake, on either path ([Choosing a path](#choosing-a-path)). Once one does, the device closes its other attempts to that host. Opening a data channel alone decides nothing. A resumption is decided by the host's `r4`.

**Pairing** shares one ticket between the paths, and only the daemon knows which path's `m3` consumed it: the other path's handshake then fails at the daemon.
- So in pairing mode the device keeps its other attempts until the daemon's first message arrives on the finished channel: `pair.host`, which the daemon sends within about 1 s of `pair` (the device waits up to 5 s for it) ([05-protocol](05-protocol.md#pairing-messages)). It proves the daemon awarded the ticket to that path.
- In device mode nothing is shared, and the end of the handshake decides.

#### Deadlines

Each attempt has one deadline on the monotonic clock: `open_by`, by which its data channel must open. `denrei-rtc` takes deadlines only as relative times.

| Side | `open_by` |
| --- | --- |
| Device | The attempt's expiry, 5 minutes after it begins (60 s for a pairing attempt). When the answer arrives, it becomes the earlier of that and 10 s after the answer |
| Daemon | The offer's expiry, converted once when the offer arrives: `now + (expires - wall clock now)`, at least 1 s and at most 60 s |

- **Late answers.** An answer that arrives with less than 3 s left before the expiry isn't applied, and the device closes that attempt. In device mode it starts a new one. In pairing mode the ticket is spent, and the pairing fails as unanswered.
- **STUN keepalive.** While the device waits for the answer, `denrei-rtc` refreshes every server-reflexive mapping it advertised. Every 10 s it sends a STUN Binding request through the same socket, to the same STUN server address, that produced the mapping.
- **Handshake.** After the channel opens, the daemon gives the handshake the same deadline as on the local path ([Limits](#limits)). It must finish within 5 s of `open`, so a peer that opens the data channel and sends nothing gives up its attempt's slot.

#### Delivery and what the app shows

- **Push delivery is best effort.** APNs may delay or drop a push, so the internet path is best effort too. The timeouts here are starting values, to be tuned from measurements ([Q14](../open-questions.md#q14-push-delivery-for-signaling)).
- **Pushes to the Mac can wait.** On the Macs measured, macOS lists the Mac app's push topic as nonwaking, as it does other third-party apps' topics, whether or not the app may show notifications. APNs holds such pushes and delivers them in batches: often at once, sometimes minutes later ([Q14](../open-questions.md#q14-push-delivery-for-signaling)).
- **A lost answer.** The daemon's side of an attempt must open its data channel within a minute of the offer's arrival, or it closes, and later repeats of that attempt are dropped. So when the answer never reaches the device, the device waits until its attempt expires. In device mode it then starts a new one while it still wants the Mac; a new pairing attempt needs a new ticket.
- **Waiting for the answer.** The app shows "Connecting…" with "Asking the Mac over the internet…". After 15 s without an answer, it adds that the Mac didn't answer yet (the Mac app isn't running, the Mac is asleep or offline, or a push was delayed) and keeps trying.
- **No answer.** When `open_by` passes without an answer, the attempt fails: the app reports that the Mac didn't answer and retries with [backoff](#connection-lifecycle-device). A late answer to an earlier attempt that is still open is used, within the deadlines above.
- **No direct path.** After an answer, if the channel doesn't open by `open_by`, the app reports that this network can't connect directly, and suggests Personal Hotspot or the same Wi-Fi.

### denrei-rtc

The internet path is implemented once, in the Rust crate `denrei-rtc` in the daemon workspace ([ADR-0012](../adr/0012-webrtc-with-str0m.md)).
- The daemon uses it as a crate.
- The iOS app links it as a static library behind a C ABI, and DenreiKit wraps each open attempt as a `FrameTransport`.
- `denrei-rtc` owns everything below frames: the UDP sockets, candidate gathering, port mapping, str0m, fragmentation and the attempt timers.
- The callers own signaling (sealing, pushes, attempt binding and the limits in [Signaling](#signaling)) and the channel on top.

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
- **End.** Gathering ends when every socket is done and no port mapping or gateway lookup is pending, or 2 s after the attempt starts on the thread, whichever comes first.
  - A socket is done when it has an answer, when it is dropped, or when it has no server: its family has no literal server and every resolution for it has finished without an address.
  - Completion is judged only once every socket has its literal servers, so a socket without servers can't end gathering before another socket's first request.
- **Order.** `ice.c` first lists one candidate per address family the side has: the server-reflexive one if there is one (the router's mapping before the STUN server's), otherwise the best global host one. Then come the others by priority, highest first. A sender that must shrink the push therefore drops candidates from the end ([05-protocol](05-protocol.md#signaling-messages)).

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

## Choosing a path

The device picks a path each time it connects. It prefers the local path but never waits long for it, and it lets the two paths race once both are under way.

When the app comes to the foreground or needs to reconnect:

1. It browses for the host's tags. If a service with one of them is found within 1 s, it connects locally.
2. Otherwise, or as soon as a local candidate fails, it starts an internet attempt, and keeps browsing. The internet path is used only when the device holds a usable push address for the host and its own enrollment with the host ([05-protocol](05-protocol.md#sealed-one-shot-messages)), and never for a host whose latest `welcome` said it uses the local network only (`host.internet`, [05-protocol](05-protocol.md#handshake)). If the host appears locally meanwhile, the device also connects locally. Both paths stay eligible until one finishes its handshake: a local candidate appearing doesn't cancel the internet attempt, and neither does a data channel opening.
3. The first channel to finish its handshake is used, and the other path's attempts are closed. During pairing, the device waits for the daemon's first message on that channel (`pair.host`) before it closes the other path ([Signaling](#signaling)).

A network change or a broken connection starts over at step 1, resuming the channel on whichever path connects first ([Connection lifecycle](#connection-lifecycle-device)).

The daemon accepts channels from both paths at any time. A device may have several channels at once (the app and an extension).

## Connection lifecycle (device)

This section describes how the app keeps a channel across backgrounding, network changes and outages.

```
app foreground ─▶ choose a path ─▶ resume the channel ─────────────────▶ live
                                  └▶ (or) handshake ─▶ hello ─▶ welcome ─▶ live
                                                                         │
app background ─▶ app.state, send the outbox (≤ 5 s, beginBackgroundTask) ─▶ let the transport go, keep the channel
               └▶ (a Mac kept connected, while the continued processing task runs) app.state, send the outbox ─▶ live
```

- **Which hosts.** In the foreground the app connects only to the hosts it needs ([07-ios-app](07-ios-app.md#lifecycle)). These are the only paired host, one just paired, the one whose screens are open, and those the user opened or connected to, until they close the connection. So is a host the user sent something that waits for a channel, such as an outbox command younger than 10 minutes. The hosts the user opened or connected to stay connected in the background too (below); the others' connections go when the app goes to the background. It tries again after a failure only while it still needs the host; a kept channel stays to be resumed by the next connection.
- **Background.** When the app leaves the foreground, each channel it closes tells the host (`app.state`), sends the outbox and reads its results, within 5 s, under a background task. Then it lets its transport go and keeps the channel to be resumed when the app comes back. The hosts the user opened or connected to are the exception: while an iOS continued processing task keeps the app running, their channels stay live, with `app.state` telling the host the app isn't in the foreground ([07-ios-app](07-ios-app.md#lifecycle)). When that task ends, they go as the others did.
- **Channel resumption.** Within 10 minutes of losing its transport, a channel moves to a new one without a handshake. The app sends `r1` in place of `m1` on the new connection or data channel, and both sides send again what the other hasn't acknowledged ([06-security](06-security.md#channel-resumption)). Nothing is lost and no `hello` is needed. The daemon enforces the 10 minutes.
- **Moving to the local path.** While the app uses the internet path, it browses for the host every 30 s. When the host appears, the app connects locally and resumes the channel there, then lets the internet attempt close. The daemon lets the old transport go before it sends `r4`, and writes nothing more on it.
- **Losing the local network.** A network change lets the transport go, and the next connection resumes the channel on whichever path connects first.
- **Fast resume.** When the channel can't be resumed (the host refused, or the app lost it), the app makes a new one. It keeps its last sequence numbers per session. After the handshake it sends `hello` with them, and the daemon replies with the missing events, then streams live ([05-protocol](05-protocol.md#hello)).
- **Device outbox.** The outbox holds commands made while the app can't send them: decisions and replies from notification actions, instructions shared from other apps, and a Live Activity's Stop. The app's own composer is disabled while the host isn't connected.
  - It is a file in the App Group container, shared with the extensions, of at most 200 entries and 2 MiB.
  - Each command has a `command_id` and a creation time. Commands are sent in order after reconnecting.
  - A command sent as a push stays in the outbox as "Sent, not confirmed yet" until a channel shows its result.
  - A command older than 10 minutes is no longer sent on its own, since the daemon would refuse it as `stale`. The app shows it as "Not sent", and lets the user discard it or, within 6 days of the user's action, send it again with a new creation time. A command the daemon already ran returns its result instead of running again ([05-protocol](05-protocol.md#results)).
- **Host unreachable.** The app shows the host's state and the reason of the last attempt ("Not connected", "Connecting…", "Not connected: …"). Sending from the app is disabled; notification actions still go to the outbox.
- **Backoff.** Retries use exponential backoff with jitter (75 % to 125 %).
  - 0.5 s to 30 s for tries on the local path.
  - 5 s to 60 s after a try that sent an internet offer, because each costs two pushes.
  - A connection that worked resets the backoff, and a gateway's `Retry-After` lengthens it.
  - In the foreground, and in the background while hosts are kept connected, a network change (`NWPathMonitor`) triggers an immediate retry.

## Relay

The relay carries sealed messages between a host and the senders it granted, through the gateway ([ADR-0017](../adr/0017-signaling-through-a-relay.md)). It forwards each message at once and keeps none: the gateway has one Durable Object per host (`HostRoom`, named by the host signing key), which holds the host daemon's WebSocket and, in memory, the request ids it has seen and its rate-limit counts.

```
device                    gateway (HostRoom of the host)              daemon
  │                              │ ◀── GET /v1/host?key=… (WebSocket) ──│
  │                              │ ── challenge {nonce} ──────────────▶ │
  │                              │ ◀── auth {sig} ───────────────────── │  proved: ready
  │ POST /v1/relay {grant, request} ─▶ checks; forwards ──── message ──▶ │
  │ ◀── 200 {reply} ──────────── │ ◀──────────────────────── reply ──── │
```

**The host's connection.** The daemon opens `GET /v1/host?key=<host signing key>` as a WebSocket.
- The object sends `{"t": "challenge", "nonce": "<32 bytes>"}`. The daemon answers `{"t": "auth", "sig": Sign(host, "denrei-relay-host/1" || lp(origin) || nonce)}`, with `origin` the gateway's host name (`gateway.example`, with a port if the URL has one) and `lp` as in [Canonical forms](#canonical-forms). A proof that doesn't check out, or comes after 10 s, closes the connection (code 4003). At most 4 connections wait for their proof at once; a newer one closes the oldest (4008).
- A proved connection gets `{"t": "ready"}`. It replaces any other proved connection of the host, which closes with code 4001: a daemon that sees 4001 doesn't connect again for 5 minutes, so two daemons with one host key don't take turns.
- The daemon sends the text `ping` every 30 s, and the gateway answers `pong` without waking the object. A host whose last ping (or proof) is more than 75 s old counts as offline. The daemon reconnects when a `pong` doesn't come within 10 s, after a network change and after the Mac wakes, with backoff from 1 s to 60 s and jitter.

**Grants.** A grant is the host's permission for one sender key to send to it:

```json
{"v": 1, "host": "<host signing key>", "sender": "<sender's signing key>", "purpose": "peer | pair", "expires": 1797908400}
```

It travels as `{"body": "<base64url of the JSON text>", "sig": Sign(host, "denrei-relay-grant/1" || body)}`. Keys are base64url of the 65-byte SEC1 point.

**Requests.** A sender sends `POST /v1/relay` with `{"grant": …, "request": …}`, at most 8 KiB. The request is `{"v": 1, "id": "<16 random bytes>", "t": <Unix time>, "grant": "<the grant's sig>", "message": "<sealed message, base64url, at most 6 KiB>"}`, signed like the grant by the grant's sender, with `"denrei-relay-request/1"`.

The Worker checks, before the host's object learns of the request:

1. the grant's signature, by the key it names as `host`, and that it hasn't expired;
2. the request's signature, by the grant's `sender`;
3. that the request names this grant, and that its `t` is within 60 s of the gateway's clock.

The host's object then checks that it hasn't seen the request's `id` (it keeps ids for 130 s, at most 2048), that the sender has made no more than 30 requests in the last minute, and that fewer than 16 requests wait for a reply. It forwards `{"t": "message", "id", "purpose", "message"}` to the host's connection, and waits up to 10 s for `{"t": "reply", "id", "message": "<sealed>" | null}`.

| Status | Body | Meaning |
| --- | --- | --- |
| 200 | `{"reply": "<sealed>"}` or `{"reply": null}` | The host took the message, and replied with a sealed message or with none |
| 503 | `{"error": "offline"}` | No proved connection of the host, or its last ping is too old; also when the connection ends while the request waits |
| 504 | `{"error": "no reply"}` | The host didn't reply within 10 s |
| 409 | `{"error": "replayed"}` | The request's `id` was seen |
| 429 | `{"error": "rate limited", "retry_after": s}` | A budget is spent; `retry-after` says when to try again |
| 400, 403 | `{"error": …}` | Malformed, or a signature or time that doesn't check out |

The counters live in memory: when the object is evicted (after it hibernates, say), they start again. The per-IP limit of the Worker (`CLIENT_IP_LIMITER`, 600 requests a minute) applies to relay requests too.

## Push gateway

A daemon configured for the local network only (`transport.internet = false`, [09-setup-and-operations](09-setup-and-operations.md#connecting)) has no internet path and never calls the gateway: what this section and the internet path's describe doesn't happen for it.

The push gateway lets a sender push to an app's APNs token without holding the APNs key, and only with the recipient's consent. It is a Cloudflare Worker ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)).
- It keeps no state except counters for rate limits, and signs what it needs to remember.
- The official builds use the project's gateway, whose URL is built into the apps. Self-built apps use their own deployment of `gateway/`.
- One deployment serves one APNs environment. The project runs a production gateway for release builds and a sandbox gateway for development builds; each build knows which one it uses.

**Configuration** ([gateway/README.md](../../gateway/README.md)):

| Kind | Name | Meaning |
| --- | --- | --- |
| Secret | `APNS_KEY_P8`, `APNS_KEY_ID`, `APNS_TEAM_ID` | The APNs authentication key, its id and the team id |
| Secret | `GATEWAY_KEY` | An Ed25519 private key (PKCS#8). It signs bindings, and `K_bind` and the rate-limit key are derived from it |
| Variable | `TOPIC_IOS`, `TOPIC_MAC` | The iOS app's and the Mac app's bundle IDs |
| Variable | `APNS_ENVIRONMENT` | `sandbox` or `production` |
| Rate limit | `PUSH_LIMITER` | 30 pushes a minute per token |
| Rate limit | `BIND_IP_LIMITER` | 5 unauthenticated bind requests a minute per client address |
| Rate limit | `CLIENT_IP_LIMITER` | 600 requests a minute per client address, on every `POST` endpoint |
| Durable Object | `BindLimiter` | The bind challenge, renewal and child-binding counters |

The variables are set per deployment mode in `gateway/modes.ts` (`sandbox`, `production`, and the local `test` and `development` modes); a self-built deployment changes them there.

### Bindings

A binding is the gateway's signed statement that an app receives pushes at an APNs token. Before anyone can push to a token, the app that owns the token proves this and gets a **binding**:

1. **Bind request.** The app sends `POST /v1/bind` with its token, `app` (`ios` or `mac`; Live Activity tokens get [child bindings](#bindings) instead) and its owner key: the device signing key for the iOS app, the host signing key for the Mac app. For the Mac app, the daemon signs and sends the request.
2. **Limits.** Before sending anything, the gateway applies its limits for binding:
   - At most 3 unauthenticated challenges per token per hour, and 20 per client IP address (for IPv6, per /64). These are counted in Durable Objects: one per token, named by an HMAC of the environment, topic and token, and one per client address. Cloudflare's rate-limit bindings count per location and only over short windows, so they can't hold these.
   - In front of the counters, the rate-limit binding `BIND_IP_LIMITER` refuses more than 5 unauthenticated requests a minute from one client address (per /64 for IPv6), so that traffic never reaches them.
   - A renewal request signed by the owner of an unexpired binding for the same token, app and owner has its own budget, 6 per token per hour. Strangers who know the token therefore can't use up the owner's renewals. The gateway counts each renewal once and refuses it when it comes again while its `t` is fresh. The counter checks that freshness again by its own clock, and keeps its record of a renewal a little past it, so a renewal can't count twice at the end of its window.
3. **Challenge.** The gateway then pushes a challenge to the token as a `background` push (priority 5, nothing visible): `c = HMAC-SHA-256(K_bind, "denrei-bind/1" || env || topic || token || app || owner || t)`.
   - `t` is the current Unix time, and `K_bind` a secret derived from `GATEWAY_KEY`. The bytes, with the fields length-prefixed, are in [Canonical forms](#canonical-forms).
   - The push carries `c` and `t`.
   - It has `apns-expiration: 0`: APNs delivers it now or never and doesn't store it. A stranger's challenges therefore can't displace a notification that APNs is holding for an offline device (it keeps one per app).
4. **Confirmation.** The app sends `POST /v1/bind/confirm` with the same fields, `t`, `c`, and `Sign(owner, "denrei-bind-confirm/1" || c)`.
   - The gateway recomputes `c`, checks that `t` is less than 10 minutes old (and at most 60 s ahead, see [clock differences](#canonical-forms)), and checks the signature.
   - It returns the binding `{"token", "app", "env", "topic", "owner", "issued", "expires"}`, signed with `GATEWAY_KEY`. Confirming the same challenge again returns an equal binding.
   - Background pushes can be slow, so the app retries a binding that hasn't completed, with backoff.

**Child bindings.** Live Activity tokens (`ios-liveactivity` for one activity, `ios-start` for push-to-start) can't receive a challenge. They are **bearer capabilities**: whoever knows such a token can address that app's Live Activities.
- The app gets their bindings with `POST /v1/bind/child` ([Canonical forms](#canonical-forms)), naming its own `ios` binding in a request signed by the same owner.
- The gateway checks the parent binding and issues a **child binding** for the same owner. It expires no later than the parent.
- Only `liveactivity` pushes of the matching event can use it: `start` for `ios-start`, `update` and `end` for `ios-liveactivity`.
- At most 60 child bindings are issued per parent token an hour, in the parent token's counter.
- The app asks for a new child binding when the token changes and after it renews the parent.
- Live Activity content is minimal by design ([ADR-0008](../adr/0008-minimal-live-activity-content.md)). Its **Stop** goes to the host and session the app recorded for the activity, but names the turn from the content shown, which isn't verified ([06-security](06-security.md#sealed-messages), [08-notifications](08-notifications.md#live-activities)).

**Lifetime.** A binding is valid for 400 days. The Mac app and the iOS app renew it once fewer than 30 days remain: at start, and at least once a day while running. A new token needs a new binding.

### Push addresses

A push address is a recipient's signed consent for one peer to push to it. A recipient lets a peer push to it by giving that peer a **push address**:

```json
{
  "v": 1,
  "binding": {"body": "...", "sig": "<gateway signature>"},
  "sender": "<the peer's signing public key, base64url>",
  "purpose": "peer | pair",
  "gen": 7,
  "expires": 1768300000
}
```

The address travels as `{"body": "<base64url of the JSON text>", "sig": "<base64url>"}`, with `sig = Sign(owner, "denrei-push-address/1" || body)`, where `owner` is the binding's owner.

**Generations.** `gen` counts the addresses an owner has issued.
- A receiver keeps, per **slot**, the address with the highest `gen`, and ignores older ones, so a replayed or reordered update can't roll it back. A slot is the owner, the binding's `app`, and for Live Activities the activity id.
- Pairing again doesn't reset this. The host keeps each slot's highest `gen` and `410` marks, and a held address the pairing doesn't renew can't be used any more.

**Lifetimes.** An address expires no later than its binding.

| Address | Lifetime |
| --- | --- |
| The Mac app's addresses for devices | 30 days. This bounds how long a revoked device can still make the Mac app receive pushes |
| A device's addresses for a host (`ios`, `ios-start`, and a Live Activity's) | 30 days. This bounds how long a Mac the device has forgotten can still push to it |

**Renewal.**
- An owner issues a new address when its token or binding changes, and when the current one has less than a third of its lifetime left (unless a new one wouldn't last longer, as when the binding ends first).
- An address that lasts longer than a new one would counts as due: one an earlier version issued for up to 400 days is replaced at the next chance. The 30-day bound holds only once the new one has reached the host, which then keeps only the newest. Until then the host holds the old one, and an address keeps its own expiry: the old one, and any copy of it taken before, stays valid at the gateway until it expires (up to 400 days) or the device's APNs token changes.
- The Mac app also issues new ones when the discovery key is replaced, so `host.address` carries the new key and its epoch to each device until it is acknowledged.
- The device also issues a new address for a host when its own expires before the Mac app's address for the device does, at most once a day (clocks may differ). The Mac app renews its address while it can still push it to the device, so the device's address has to outlast the Mac app's; with both at 30 days, a new `host.address` normally brings a new device address back (not within a day of the device's last one, which then still outlasts the Mac app's next renewal by about 10 days).
- **When the device renews.**
  - **Check times.** The app checks its addresses at these times, so a device whose app isn't opened still renews:
    - when it becomes active, and every 5 minutes while it is;
    - when it is launched (also in the background);
    - after a verified sealed push from a paired host that wakes it (for that host: a `host.address`, say);
    - in a background app refresh (`BGAppRefreshTask`). The app asks for one when it goes to the background and before and after each run: a day ahead, or an hour while an address waits for its acknowledgement or is due (its binding changed, say, after a challenge confirmed in the background).
  - iOS decides when a background refresh runs, and runs it less for an app that is rarely used; Low Power Mode, or Background App Refresh turned off for the app, delays or stops it. Quiet pushes that wake the app are rationed the same way, and none reach an app the user has force-quit until it is opened again.
  - A device whose app doesn't run for 30 days can't renew: its address at the host expires, and the host can't push to it until the app runs again and sends a new one (over a channel, or as a push while it holds a valid address of the Mac app's).
  - The app's Settings warn when Background App Refresh is off ([07-ios-app](07-ios-app.md#settings)). `denrei status` on the Mac names each paired device whose address has expired, expires within 5 days or was marked unusable (a `410`, or a pairing that didn't renew it), with no newer one.
  - The Notification Service Extension doesn't renew. It can't wake the app, and issuing addresses there would need the app's registration (with its generation counter, in the app's own container) and the device signing key in a second process at the same time as the app, which could hand out a generation twice. Alerts (`alert` pushes) therefore don't renew; quiet sealed pushes from the host (`host.address`) do.
- **Forget.** Forgetting a host on the device stops renewal for it at once.
  - The app drops its records of the addresses it issued to that host, and issues and sends nothing more to it but its `unpaired`, also from a run already under way (a request already handed to the gateway may still arrive). A Mac that takes the `unpaired` revokes the device, which drops the addresses ([06-security](06-security.md#unpairing)).
  - A forgotten Mac that never takes the `unpaired` keeps the last address it received until that expires: at most 30 days later once a 30-day address has replaced any longer one an earlier version issued. A Mac forgotten before that replacement reached it keeps the older address until its own expiry (up to 400 days).
  - Revoking the device on the Mac stops the Mac's pushes to it at once, whatever address it holds ([06-security](06-security.md#revocation)).
- **Delivery.** The owner sends the address over a channel (`welcome` for the host, `push.addresses` for the device) or, without a channel, as a quiet sealed push (`host.address`, `push.addresses`).
- **Acknowledgement.** The receiver acknowledges each new address with the slot and `gen`:
  - the device acknowledges the host's with `address.ack` over a channel;
  - the daemon acknowledges a channel `push.addresses` in its result (`data.acks`);
  - an address received as a push is acknowledged with `address.ack` as a sealed push.

  It acknowledges again when it receives a generation it already has, so a lost acknowledgement doesn't stall renewal.
- **Resending.** The owner keeps the latest generation pending and resends it with backoff over any route that still works until it is acknowledged, also after the address it replaces has expired. Over a channel it is offered again every 5 minutes; a push needs a valid address for the receiver.

**`410`.** A `410` from the gateway concerns only the address that request used. The sender stops using that address and waits for a newer one. It keeps the address's `gen`, so the same address arriving again doesn't revive it.

**Recovery.** If both sides' addresses have become unusable, the internet path can't recover by itself. One connection over the local path (Personal Hotspot) exchanges new ones; otherwise the device pairs again ([09-setup-and-operations](09-setup-and-operations.md#failure-behavior)).

**Pairing addresses.** A pairing address (`purpose: "pair"`) lets the device push before it is paired. Its `sender` is a key derived from the ticket secret ([06-security](06-security.md#pairing)), it expires with the ticket, and the gateway allows only `sealed` pushes with it.

### Requests

A push request asks the gateway to deliver one push, on the strength of an address and the sender's signature. It is `POST /v1/push` with a JSON body of at most 8 KiB:

```json
{
  "address": {"body": "...", "sig": "..."},
  "request": {"body": "<base64url of the JSON text>", "sig": "<Sign(sender, \"denrei-push-request/1\" || body)>"}
}
```

The request body:

| Field | Meaning |
| --- | --- |
| `address_sig` | The `sig` of the address it is used with, so a request can't be moved to another address |
| `id` | A random 16-byte id, for the gateway's logs and errors; the gateway also sends it as the `apns-id`. Recipients rely on the ids inside sealed messages instead, which the gateway can't change |
| `kind` | `sealed`, `alert`, `background` or `liveactivity` (below) |
| `urgent` | For `sealed`: true for signaling and commands, which someone is waiting for; false for address updates |
| `from` | For `sealed` and `alert`: the sender's id (`host_id` or `device_id`), which the recipient needs to open the sealed message |
| `expires` | Unix time, at most 600 s ahead (660 s by the gateway's clock, see [clock differences](#canonical-forms)). Also the APNs expiration, which the gateway caps at 600 s ahead. The apps set 480 s ahead, and up to 540 s for a Live Activity push whose timestamp runs a little ahead |
| `collapse` | Optional APNs collapse id (`apns-collapse-id`), 1 to 64 printable ASCII bytes |
| `alert` | For `alert`: `thread` (1 to 64 bytes), `level` (`passive`, `active` or `time-sensitive`), `priority` (5 or 10) |
| `payload` | For `sealed` and `alert`: a sealed message, base64url. For `liveactivity`, an object (below) |

A `liveactivity` payload:

| Field | Meaning |
| --- | --- |
| `event` | `start`, `update` or `end` |
| `timestamp` | Unix time the content was made |
| `content-state` | A JSON object, passed on as it is |
| `priority` | 5 (the default) or 10 |
| `stale` | Optional, not for `end`: Unix time the content goes stale |
| `relevance` | Optional, not for `end`: an integer from 0 to 100, which iOS uses to order several activities |
| `dismiss` | Optional, `end` only: Unix time the ended activity leaves the lock screen |
| `alert` | `{"title", "body"}`: required for `start`, optional for `update`, not for `end`. Each is a text, or `{"loc-key", "loc-args"?}` (a key of the iOS app's catalog, 1 to 128 bytes, whose only formats are `%@`, or `%n$@` numbered from 1 without gaps, and one string for each, at most 8), which iOS words in the app's language |
| `attributes-type`, `attributes` | `start` only, required: the activity type's name (an identifier of at most 64 characters) and its attributes (a JSON object) |
| `input-push-token` | Optional, `start` only: `true` to have iOS hand the started activity's update token to the app |

**Checks.** After the client address limit (below), which comes first for every `POST`, the gateway checks, in order:
1. the binding's signature (its own key), its validity, and that its environment and topic are this deployment's;
2. the address signature against the binding's owner, and the address's expiry;
3. the request signature against the address's `sender`;
4. `address_sig`;
5. the request's expiry;
6. that the binding's `app`, the address's `purpose` and `kind` fit together.

Then it builds the APNs request itself, checks its size, and only then counts the push against the token's rate limit.

| `kind` | To | APNs request |
| --- | --- | --- |
| `sealed`, urgent | Mac app | `alert` push, priority 10, with `content-available: 1` and a fixed text ("A device is connecting"). The Mac app never asks for permission to show notifications, so macOS doesn't display it; the app receives it in `application(_:didReceiveRemoteNotification:)` while it runs. Whether this delivery is prompt and reliable for a menu bar app that isn't frontmost is still open ([Q14](../open-questions.md#q14-push-delivery-for-signaling)); if it isn't, these become `background` pushes |
| `sealed`, urgent | iOS app | `alert` push, priority 10, `content-available: 1` and `mutable-content`, with a fixed text ("Your Mac answered"). `content-available` makes iOS hand it to the app in `application(_:didReceiveRemoteNotification:fetchCompletionHandler:)` whether or not the app may show notifications. The app in the foreground doesn't present it. If the app went to the background meanwhile, the Notification Service Extension replaces the text with "Open denrei to connect" |
| `sealed`, not urgent | Mac app or iOS app | `background` push, priority 5, `content-available: 1` |
| `alert` | iOS app | `alert` push with a fixed generic text ("New activity"), `mutable-content`, and the given thread, level and priority. No category: the Notification Service Extension sets it after it has verified the content ([08-notifications](08-notifications.md#actions)) |
| `background` | iOS app | `background` push, priority 5, `content-available: 1` and no other payload (refresh). The app has the Remote notifications background mode |
| `liveactivity` | iOS app's Live Activity tokens | `liveactivity` push to the topic `<TOPIC_IOS>.push-type.liveactivity`, with the payload's priority. The `aps` dictionary has `timestamp`, `event`, `content-state`, `stale-date`, `relevance-score`, `dismissal-date`, `alert`, `attributes-type`, `attributes` and `input-push-token: 1` from the payload's fields, each only when given |

Every alert the gateway builds has the title "denrei". To the iOS app, its fixed text goes as `loc-key` in place of `body` (the same English, a key of the app's catalog), so that iOS shows it in the app's language; a key the catalog lacks is shown as it is, in English. The APNs payload carries `"denrei": {"v": 1, "f": from, "s": payload}` for `sealed` and `alert`. The exact payloads of each kind, including the fields ActivityKit requires (`timestamp`, `event`, `attributes-type` and the `alert` for `start`, and `input-push-token` where the app wants a token for a remotely started activity), are fixed in the gateway's tests.

**Sizes.** The sender checks both budgets before sending: the final APNs payload must fit 4 KB, and the request body 8 KiB. The gateway builds the payload the same way for every request of a kind, so the sender can compute it. The gateway refuses larger ones with `413`. Messages that can't fit go over a channel instead ([05-protocol](05-protocol.md#signaling-messages)).

**Responses.** Errors carry `{"error": "<reason>"}`.

| Status | Meaning |
| --- | --- |
| `200 {"ok": true}` | Pushed |
| `400` | Malformed |
| `403` | A signature, an expiry or a combination doesn't check out |
| `410 {"error": "Unregistered"}` | APNs reports the token as no longer valid (`410`, or `400 BadDeviceToken`). The sender drops the address ([Push addresses](#push-addresses)) |
| `413` | The body or the APNs payload is too large |
| `429` with `Retry-After` | The client address's limit, the token's push limit, or a bind limit, is reached |
| `502 {"error": "APNs", "reason"}` | APNs failed |
| `500` | The deployment is misconfigured, or an internal error |

Every `POST` endpoint takes a body of at most 8 KiB. Unknown paths get `404`, and wrong methods `405`.

**Rate limit.** 30 pushes per minute per token. Cloudflare's rate-limit binding counts per location, so the limit is approximate; APNs throttles excessive pushes to one device on its own as well.

**Client address limit.** Before it reads the body or checks any signature, the gateway counts every `POST` (`/v1/bind`, `/v1/bind/confirm`, `/v1/bind/child` and `/v1/push`) against its client address.

- **Limit.** The rate-limit binding `CLIENT_IP_LIMITER` allows 600 a minute, per address for IPv4 and per /64 for IPv6, named by an HMAC as the bind counters are. Beyond it the gateway answers `429` with `Retry-After: 60`.
- **What counts.** Every such request counts, also those a later check or limit refuses.
- **Why.** A push can otherwise cost an Ed25519 and two P-256 verifications, and a child binding or a renewal an Ed25519 and a P-256 one, so one address can't make the gateway verify signatures at will.
- **Headroom.** The limit leaves wide headroom for one household. Behind one address there is typically a Mac and a few phones, whose ordinary use (two pushes per internet connection plus resends, coalesced alerts, Live Activity updates at most every 15 s per activity besides state changes) stays far below 100 a minute. The Mac's pushes to each token also stop at 30 a minute; a Mac sending to 4 phones with 4 tokens each (the app, push-to-start and two Live Activities) stays under 600 even with every token at that limit.
- **Precision.** Cloudflare's binding counts per location, so this limit is approximate too.

`GET /v1/healthz` answers `ok`.

### Canonical forms

This section fixes what is signed or MACed, byte for byte. The vectors cover each ([05-protocol](05-protocol.md#test-vectors)).

**Encodings.**
- **Signed objects.** Bindings, push addresses and push requests travel as `{"body": B, "sig": S}`. `B` is the base64url text (no padding) of a UTF-8 JSON object, and `S` the base64url signature.
  - The signature covers the ASCII bytes of `B` as sent, after a context string. Receivers never re-encode `B`.
  - A receiver verifies before it decodes `B`, except where the key that verifies it is inside: a push address names its owner in the binding it carries. There it decodes `B` first, bounded by the size of what carries it (at most 8 KiB for a push request), and checks its form, so a malformed address is refused as malformed. It acts on nothing: no field of `B` counts until `S` verifies with the owner's key.
  - Fields a reader doesn't know are ignored.
- **Keys and tokens in bodies.** Public keys are base64url of the 65-byte SEC1 uncompressed point. APNs tokens are lowercase hex. Times are Unix seconds.
- **Length-prefixed strings.** `lp(x)` is the length of the UTF-8 bytes of `x` as a 2-byte big-endian number, then the bytes. `u64(t)` is `t` as 8 bytes big-endian.
- `Sign` is P-256 ECDSA with SHA-256, 64 bytes `r || s` ([06-security](06-security.md#keys)).

**Clock differences.** The gateway allows a sender's clock to be up to 60 s off its own.
- A `t` (of a confirmation, a renewal or a child binding) counts as fresh while it is at most 60 s ahead of the gateway's clock and less than 10 minutes behind it.
- A push request's `expires` may be up to 660 s ahead. The APNs expiration the gateway sets is still at most 600 s ahead by its own clock.

**Bindings.** `S = Ed25519(GATEWAY_KEY, "denrei-binding/1" || B)`.
- The body is `{"v": 1, "token", "app", "env", "topic", "owner", "issued", "expires"}`, with `issued` the challenge's `t` and `expires = issued + 400 days`. Confirming the same challenge again therefore returns the same bytes.
- `topic` is `TOPIC_MAC` for `mac` and `TOPIC_IOS` for the other apps.
- Only the gateway checks this signature. The apps read the body for `expires` and pass the binding on as received.

**Challenges.**
- `K_bind = HKDF-SHA-256(salt = "denrei-bind-key/1", ikm = the 32-byte Ed25519 seed of GATEWAY_KEY, info = "", 32)`.
- `c = HMAC-SHA-256(K_bind, "denrei-bind/1" || lp(env) || lp(topic) || lp(token) || lp(app) || lp(owner) || u64(t))`, with `owner` as the base64url text.
- The challenge push is `{"aps": {"content-available": 1}, "denrei": {"v": 1, "bind": {"c": "<base64url>", "t": t}}}`.

**Bind requests.**
- `POST /v1/bind` takes `{"token", "app", "owner"}` and answers `202 {"ok": true}` once the challenge is sent.
- Without a renewal, it answers `202` whatever APNs says about the token, so it can't be used to learn whether a token is valid. Only an answer that isn't about the token (an APNs failure, or a refusal of the gateway's own credentials such as `TooManyProviderTokenUpdates`) gives `502`.
- A renewal adds `"renew": {"binding": {...}, "t": t, "sig": Sign(owner, "denrei-bind-renew/1" || lp(binding.sig) || u64(t))}`. `binding` is an unexpired binding of this deployment for the same token, app and owner, and `t` is less than 10 minutes old. A renewal gets APNs's answer about the token (`410` or `502`).
- `POST /v1/bind/confirm` takes `{"token", "app", "owner", "t", "c", "sig"}`, with `sig = Sign(owner, "denrei-bind-confirm/1" || c)` over the 32 raw bytes of `c`. It answers `200 {"binding": {...}}`.

**Child bindings.** `POST /v1/bind/child` takes `{"token", "app", "parent": {...}, "t", "sig"}`:
- `app` is `ios-liveactivity` or `ios-start`;
- `parent` is the app's `ios` binding as received;
- `t` is less than 10 minutes old (and at most 60 s ahead);
- `sig = Sign(owner, "denrei-bind-child/1" || lp(parent.sig) || lp(app) || lp(token) || u64(t))`, `owner` being the parent's.

The gateway checks the parent's signature, that it is an `ios` binding of this deployment that hasn't expired, `t` and `sig`. It answers `200 {"binding": {...}}` with the body `{"v": 1, "token", "app", "env", "topic", "owner", "issued", "expires"}`: `env`, `topic` and `owner` the parent's, `issued = t` and `expires = min(t + 400 days, parent's expires)`. The same request returns the same bytes. Nothing is sent to the token.

**Push addresses.** `S = Sign(owner, "denrei-push-address/1" || B)`, with the body shown in [Push addresses](#push-addresses) (`binding` is the binding object as received).

**Push requests.** `S = Sign(sender, "denrei-push-request/1" || B)`, with the fields in [Requests](#requests). Absent optional fields are left out, not `null`.

### What the gateway checks, and what it can do

This section states what the gateway's checks guarantee and what a compromised gateway could still do.

- **What a push needs.** A push needs a binding, which only the token's app can get, and an address its owner signed for the sender. Knowing a token isn't enough to push to it, and a leaked address is useless without the sender's key.
- **A compromised gateway.** The gateway holds the APNs key.
  - **What it can do.** Whoever controls it can push anything to any token it has seen, without a binding, including visible alerts with its own text and Live Activity states. It can drop, delay or replay pushes.
  - **What it can't.** It can't read sealed payloads or forge them: they are signed inside by the sender's identity key, and the apps act on verified content, except for the turn a Live Activity's **Stop** names, which comes from the plaintext content ([Bindings](#bindings)).
  - **Replays.** Receivers reject replays by the `id` inside sealed messages, the `attempt` id and `command_id`, and by time windows ([06-security](06-security.md#sealed-messages)).
- **Replayed requests.** Whoever can read a request between a sender and the gateway (which takes access to its TLS connection) can send that push request again until it expires. The gateway keeps no state per push to stop this. Receivers drop the repeats as above, and the token's rate limit bounds them. The APNs expiration is the request's `expires`, but at most 600 s ahead and no later than the address and the binding.

## Limits and costs

This section states what the design costs to run and where it stops working.

- Conversations take only direct paths, so their volume costs nothing beyond the owner's own network.
- The gateway handles two pushes per internet connection (more when an offer or answer is resent, or an address in an offer is acknowledged), and one per notification or Live Activity update, plus a binding now and then. With the daemon's coalescing and limits ([08-notifications](08-notifications.md#rate-limits)), one active user typically causes a few hundred requests a day; the count follows how often they connect and how many notifications they get.
- If the gateway or APNs is down, internet connections and notifications don't work. Local connections do.
- The client address limit and the bind limits stop one client address, not traffic spread over many. Such traffic still gets its signatures checked, up to about 600 requests a minute from each address (per Cloudflare location), and can make the gateway create a counter, write it and send a silent challenge for each fresh, well-formed token. That costs the deployment's Durable Object and Worker quota (and the challenged apps nothing visible). The answer then is a rate-limiting rule in front of the `POST` endpoints at Cloudflare's edge.
